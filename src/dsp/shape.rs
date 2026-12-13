//! Sound shaping for one-shots and tuned samples: pitch-stacked copies, noise blur, resonance
//! suppression, oversampled saturation, and harmonic processing driven by a pitch track
//! (cleanup between harmonics, per-harmonic limiting, breathiness) plus a pitch-synced loop finder.

use super::fft::{hann, Fft, C32};
use super::pitch_detect::{analyze, DetectSettings, PitchTrack};
use super::resample::{resample_speed, Interp};
use super::stretch::Rng;
use crate::audio::AudioBuf;
use std::f32::consts::PI;

fn db(x: f32) -> f32 {
    10f32.powf(x / 20.0)
}

// ------------------------------------------------------------------ STFT

/// Frames of a Hann STFT; frame `k` is centred on sample `k * hop`.
pub(crate) fn stft(x: &[f32], n: usize, hop: usize) -> Vec<Vec<C32>> {
    let win = hann(n);
    let mut fft = Fft::new(n);
    let mut frame = vec![0.0f32; n];
    let mut out = Vec::new();
    let mut start = -(n as isize / 2);
    while start < x.len() as isize {
        for i in 0..n {
            let j = start + i as isize;
            frame[i] = if j >= 0 && (j as usize) < x.len() { x[j as usize] * win[i] } else { 0.0 };
        }
        let mut spec = vec![C32::new(0.0, 0.0); fft.bins()];
        fft.forward(&frame, &mut spec);
        out.push(spec);
        start += hop as isize;
    }
    out
}

/// Weighted overlap-add inverse of [`stft`], `len` samples long.
pub(crate) fn istft(frames: &mut [Vec<C32>], n: usize, hop: usize, len: usize) -> Vec<f32> {
    let win = hann(n);
    let mut fft = Fft::new(n);
    let mut ifr = vec![0.0f32; n];
    let mut out = vec![0.0f32; len + n];
    let mut norm = vec![0.0f32; len + n];
    let mut start = -(n as isize / 2);
    for spec in frames.iter_mut() {
        fft.inverse(spec, &mut ifr);
        for i in 0..n {
            let j = start + i as isize;
            if j >= 0 && (j as usize) < out.len() {
                out[j as usize] += ifr[i] * win[i];
                norm[j as usize] += win[i] * win[i];
            }
        }
        start += hop as isize;
    }
    let maxn = norm.iter().cloned().fold(0.0f32, f32::max);
    for (s, w) in out.iter_mut().zip(&norm) {
        *s /= w.max(maxn * 0.1).max(1e-6);
    }
    out.truncate(len);
    out
}

// ------------------------------------------------------------------ stack

/// Pitch offsets (cents) of the stacked voices: the original first, then the copies.
pub fn stack_offsets(copies: usize, interval: f32, exponential: bool, mirror: bool) -> Vec<f32> {
    let up: Vec<f32> = (1..=copies)
        .map(|k| {
            let o = if exponential { interval * 1.5f32.powi(k as i32 - 1) } else { interval * k as f32 };
            o.clamp(-3600.0, 3600.0)
        })
        .collect();
    let mut v = vec![0.0];
    if mirror {
        v.extend(up.iter().rev().map(|o| -o));
    }
    v.extend(up);
    v
}

/// Gains of the voices: 1 at the original pitch, falling with the distance in cents.
/// `taper`: 0 none, 1 linear, 2 exponential.
pub fn stack_gains(offsets: &[f32], taper: usize, amount: f32) -> Vec<f32> {
    let far = offsets.iter().fold(0.0f32, |m, o| m.max(o.abs()));
    offsets
        .iter()
        .map(|o| {
            if o.abs() < 1e-6 || taper == 0 || amount <= 0.0 || far <= 0.0 {
                return 1.0;
            }
            let d = o.abs() / far;
            if taper == 1 { (1.0 - d * amount).max(0.0) } else { (1.0 - amount).max(0.0).powf(d) }
        })
        .collect()
}

/// Sampler-style delay stacking: pitched copies made by resampling (tape speed), all starting
/// at the first sample, summed with a taper. Output is as long as the longest voice (at most
/// twice the input).
pub fn stack(buf: &AudioBuf, copies: usize, interval: f32, exponential: bool, mirror: bool, taper: usize, amount: f32, gain_db: f32) -> AudioBuf {
    if copies == 0 || buf.is_empty() {
        return buf.clone();
    }
    let offs = stack_offsets(copies, interval, exponential, mirror);
    let gains = stack_gains(&offs, taper, amount);
    let g = db(gain_db);
    let cap = buf.len() * 2;
    buf.map_channels(|_, ch| {
        let voices: Vec<Vec<f32>> = offs
            .iter()
            .map(|c| if c.abs() < 1e-6 { ch.to_vec() } else { resample_speed(ch, 2f64.powf(*c as f64 / 1200.0), Interp::Sinc) })
            .collect();
        let len = voices.iter().map(|v| v.len()).max().unwrap_or(0).min(cap);
        let mut out = vec![0.0f32; len];
        for (v, vg) in voices.iter().zip(&gains) {
            for (o, s) in out.iter_mut().zip(v) {
                *o += s * vg;
            }
        }
        out.iter_mut().for_each(|s| *s *= g);
        out
    })
}

// ------------------------------------------------------------------ noise blur

fn gauss(r: &mut Rng) -> f32 {
    let u1 = r.next_f32().max(1e-7);
    let u2 = r.next_f32();
    (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
}

/// White (0), pink (1) or brown (2) noise.
fn noise(r: &mut Rng, len: usize, colour: usize) -> Vec<f32> {
    let w: Vec<f32> = (0..len).map(|_| gauss(r)).collect();
    match colour {
        1 => {
            // a sum of one-pole low-passes approximating a -3 dB/octave slope
            let (mut b0, mut b1, mut b2) = (0.0f32, 0.0f32, 0.0f32);
            w.iter()
                .map(|x| {
                    b0 = 0.99765 * b0 + x * 0.0990460;
                    b1 = 0.96300 * b1 + x * 0.2965164;
                    b2 = 0.57000 * b2 + x * 1.0526913;
                    b0 + b1 + b2 + x * 0.1848
                })
                .collect()
        }
        2 => {
            let mut acc = 0.0f32;
            let mut c: Vec<f32> = w.iter().map(|x| { acc += x; acc }).collect();
            let mean = c.iter().sum::<f32>() / len.max(1) as f32;
            c.iter_mut().for_each(|s| *s -= mean);
            c
        }
        _ => w,
    }
}

/// RMS envelope (10 ms window), one value per sample.
fn rms_envelope(x: &[f32], sr: u32) -> Vec<f32> {
    let hop = 256usize;
    let half = ((sr as f32 * 0.005) as usize).max(1);
    let pts: Vec<f32> = (0..=x.len() / hop)
        .map(|k| {
            let c = k * hop;
            let (a, b) = (c.saturating_sub(half), (c + half).min(x.len()));
            if b <= a { 0.0 } else { (x[a..b].iter().map(|s| s * s).sum::<f32>() / (b - a) as f32).sqrt() }
        })
        .collect();
    (0..x.len())
        .map(|i| {
            let p = i as f32 / hop as f32;
            let k = p as usize;
            let f = p - k as f32;
            let a = pts[k.min(pts.len() - 1)];
            let b = pts[(k + 1).min(pts.len() - 1)];
            a + (b - a) * f
        })
        .collect()
}

/// Full linear convolution through one FFT.
fn convolve(a: &[f32], b: &[f32]) -> Vec<f32> {
    let n = a.len() + b.len() - 1;
    let size = n.next_power_of_two().max(2);
    let mut fft = Fft::new(size);
    let mut pa = vec![0.0f32; size];
    pa[..a.len()].copy_from_slice(a);
    let mut pb = vec![0.0f32; size];
    pb[..b.len()].copy_from_slice(b);
    let mut sa = vec![C32::new(0.0, 0.0); fft.bins()];
    let mut sb = sa.clone();
    fft.forward(&pa, &mut sa);
    fft.forward(&pb, &mut sb);
    for (x, y) in sa.iter_mut().zip(&sb) {
        *x *= y;
    }
    let mut out = vec![0.0f32; size];
    fft.inverse(&mut sa, &mut out);
    out.truncate(n);
    out
}

#[derive(Clone)]
pub struct BlurParams {
    /// 0 white, 1 pink, 2 brown.
    pub colour: usize,
    /// Wet level added on top of the dry sound (the wet is matched to the dry's loudness).
    pub blend: f32,
    pub tail_ms: f32,
    /// Level at the end of the tail.
    pub tail_db: f32,
    /// 0 mono noise, 1 fully decorrelated left / right.
    pub width: f32,
    /// 0 follows the sound's envelope, 1 a flat noise bed.
    pub smoothness: f32,
    /// Low-pass on the noise (Hz).
    pub tone_hz: f32,
    /// 0 = a new random noise each time.
    pub seed: u64,
    /// EQ bands shaping the noise.
    pub bands: Vec<super::shaper::Band>,
    /// An impulse response to convolve with instead of the generated noise.
    pub ir: Option<std::sync::Arc<AudioBuf>>,
}

/// Noise texture: the sound convolved with envelope-shaped coloured noise and added to the dry
/// signal. Always returns stereo.
pub fn noise_blur(buf: &AudioBuf, p: &BlurParams) -> AudioBuf {
    if buf.is_empty() || p.blend <= 0.0 {
        return buf.clone();
    }
    let sr = buf.sample_rate;
    let st = buf.with_channels(2);
    let (xl, xr) = (&st.channels[0], &st.channels[1]);
    let n = xl.len();
    let mono: Vec<f32> = xl.iter().zip(xr).map(|(a, b)| 0.5 * (a + b)).collect();
    let tail = (p.tail_ms.max(0.0) * sr as f32 / 1000.0) as usize;
    let mut env = rms_envelope(&mono, sr);
    if tail > 0 {
        let last = env.iter().rev().take(256).cloned().fold(0.0f32, f32::max).max(env.iter().cloned().fold(0.0, f32::max) * 0.05);
        let end = db(p.tail_db.min(-6.0));
        env.extend((0..tail).map(|i| last * end.powf(i as f32 / tail as f32)));
    }
    let mean = env.iter().sum::<f32>() / env.len().max(1) as f32;
    let shaped: Vec<f32> = env.iter().map(|e| e * (1.0 - p.smoothness) + mean * p.smoothness).collect();
    let seed = if p.seed == 0 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
    } else {
        p.seed
    };
    let make_ir = |seed: u64| {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut nz = noise(&mut r, n + tail, p.colour);
        if p.tone_hz < sr as f32 * 0.45 {
            let c = super::effects::biquad_coeffs(0, p.tone_hz, 0.707, 0.0, sr as f32);
            super::effects::biquad(&mut nz, c);
        }
        super::shaper::apply_bands(&mut nz, &p.bands, sr);
        let mut ir: Vec<f32> = nz.iter().zip(&shaped).map(|(a, b)| a * b).collect();
        let pk = ir.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        if pk > 1e-20 {
            ir.iter_mut().for_each(|s| *s /= pk);
        }
        ir
    };
    // a loaded impulse response (resampled, peak-normalised over both channels) replaces the noise
    let file_ir = p.ir.as_ref().filter(|b| !b.is_empty()).map(|b| {
        let speed = b.sample_rate as f64 / sr as f64;
        let st = b.with_channels(2);
        let mut ch: Vec<Vec<f32>> = st.channels.iter().map(|c| if (speed - 1.0).abs() < 1e-9 { c.clone() } else { super::resample::resample_speed(c, speed, super::resample::Interp::Sinc) }).collect();
        let pk = ch.iter().flatten().fold(0.0f32, |m, s| m.max(s.abs()));
        if pk > 1e-12 {
            ch.iter_mut().flatten().for_each(|s| *s /= pk);
        }
        ch
    });
    let (irl, irr, want) = match file_ir {
        Some(mut c) => {
            let r = c.pop().unwrap_or_default();
            let l = c.pop().unwrap_or_default();
            let w = n + l.len().max(r.len()).saturating_sub(1);
            (l, r, w)
        }
        None => (make_ir(seed), make_ir(seed.wrapping_add(1)), n + tail),
    };
    let mut wl = convolve(xl, &irl);
    let mut wr = convolve(xr, &irr);
    wl.resize(want, 0.0);
    wr.resize(want, 0.0);
    for i in 0..want {
        let (m, s) = (0.5 * (wl[i] + wr[i]), 0.5 * (wl[i] - wr[i]));
        wl[i] = m + p.width * s;
        wr[i] = m - p.width * s;
    }
    let ms = |v: &[f32]| v.iter().map(|s| s * s).sum::<f32>() / v.len().max(1) as f32;
    let dry = (0.5 * (ms(xl) + ms(xr))).sqrt();
    let wet = (0.5 * (ms(&wl) + ms(&wr))).sqrt();
    let k = if wet > 1e-10 { dry / wet * p.blend } else { 0.0 };
    let mk = |x: &[f32], w: &[f32]| -> Vec<f32> {
        (0..want).map(|i| (x.get(i).copied().unwrap_or(0.0) + w[i] * k).clamp(-1.0, 1.0)).collect()
    };
    AudioBuf::from_channels(vec![mk(xl, &wl), mk(xr, &wr)], sr)
}

// ------------------------------------------------------------------ resonance suppressor

#[derive(Clone)]
pub struct ResonanceParams {
    /// dB of cut per dB a bin sticks out above the spectral envelope (0..1).
    pub depth: f32,
    /// 1 narrow notches, 0 broad cuts.
    pub sharpness: f32,
    /// Excess (dB / 2) tolerated before cutting (0..10).
    pub selectivity: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub mix: f32,
    /// Output what was removed (boosted by `delta_gain_db`) instead of the result.
    pub delta: bool,
    pub delta_gain_db: f32,
    /// Detection weighting (Hz, dB), linear between points: + hears more there, - protects.
    /// Only steers the detector; never applied to the audio.
    pub sensitivity: Vec<(f32, f32)>,
}

/// The sensitivity curve at each bin of an `n`-point FFT.
pub fn sensitivity_db(nodes: &[(f32, f32)], n: usize, sr: f32) -> Vec<f32> {
    let bins = n / 2 + 1;
    if nodes.is_empty() {
        return vec![0.0; bins];
    }
    let mut s = nodes.to_vec();
    s.sort_by(|a, b| a.0.total_cmp(&b.0));
    (0..bins)
        .map(|k| {
            let f = k as f32 * sr / n as f32;
            let j = s.partition_point(|p| p.0 < f);
            if j == 0 {
                s[0].1
            } else if j >= s.len() {
                s[s.len() - 1].1
            } else {
                let (a, b) = (s[j - 1], s[j]);
                if b.0 - a.0 <= 0.0 { b.1 } else { a.1 + (b.1 - a.1) * (f - a.0) / (b.0 - a.0) }
            }
        })
        .collect()
}

fn median_filter(x: &[f32], k: usize, tmp: &mut Vec<f32>) -> Vec<f32> {
    let n = x.len() as isize;
    let h = (k / 2) as isize;
    let refl = |i: isize| -> usize {
        let m = i.rem_euclid(2 * n);
        (if m < n { m } else { 2 * n - 1 - m }) as usize
    };
    (0..n)
        .map(|i| {
            tmp.clear();
            tmp.extend((i - h..=i + h).map(|j| x[refl(j)]));
            let mid = tmp.len() / 2;
            *tmp.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1
        })
        .collect()
}

/// Dynamic spectral notcher: cuts bins that stick out above a smoothed spectral envelope,
/// smoothed over time (zero phase) with frequency-scaled attack / release.
pub fn suppress_resonances(buf: &AudioBuf, p: &ResonanceParams) -> AudioBuf {
    if buf.is_empty() || p.depth <= 0.0 {
        return if p.delta { AudioBuf::new(buf.num_channels(), buf.len(), buf.sample_rate) } else { buf.clone() };
    }
    let (n, hop) = (2048usize, 512usize);
    let sr = buf.sample_rate as f32;
    let bins = n / 2 + 1;
    buf.map_channels(|_, ch| {
        let mut frames = stft(ch, n, hop);
        let nf = frames.len();
        let sens = sensitivity_db(&p.sensitivity, n, sr);
        let mag_db: Vec<Vec<f32>> = frames.iter().map(|f| f.iter().zip(&sens).map(|(c, s)| 20.0 * (c.norm() + 1e-10).log10() + s).collect()).collect();
        let mut tmp = Vec::with_capacity(64);
        let mut gmean = vec![0.0f32; bins];
        for f in &mag_db {
            for (g, v) in gmean.iter_mut().zip(f) {
                *g += v / nf as f32;
            }
        }
        let glob = median_filter(&gmean, 51, &mut tmp);
        let spread = ((1.0 - p.sharpness.clamp(0.0, 1.0)) * 40.0) as usize + 1;
        let smooth = (spread / 3).max(3);
        let mut gains: Vec<Vec<f32>> = mag_db
            .iter()
            .map(|f| {
                let local = median_filter(f, 51, &mut tmp);
                let mut g: Vec<f32> = (0..bins)
                    .map(|k| {
                        let excess = (f[k] - local[k].max(glob[k])).max(0.0);
                        let above = (excess - p.selectivity * 2.0).max(0.0);
                        (-p.depth * above).max(-60.0)
                    })
                    .collect();
                if p.sharpness < 1.0 {
                    let h = (spread / 2) as isize;
                    let src = g.clone();
                    for k in 0..bins as isize {
                        g[k as usize] = (k - h..k - h + spread as isize)
                            .map(|j| src[j.clamp(0, bins as isize - 1) as usize])
                            .fold(0.0f32, f32::min);
                    }
                    let src = g.clone();
                    let h = (smooth / 2) as isize;
                    for k in 0..bins as isize {
                        g[k as usize] = (k - h..k - h + smooth as isize).map(|j| src[j.clamp(0, bins as isize - 1) as usize]).sum::<f32>() / smooth as f32;
                    }
                }
                g.iter().map(|d| db(*d).clamp(0.01, 1.0)).collect()
            })
            .collect();
        // zero-phase attack / release per bin, faster for high bins
        let fd = hop as f32 / sr;
        for k in 0..bins {
            let fs = ((k as f32 * sr / n as f32) / 1000.0).sqrt().clamp(0.25, 4.0);
            let ca = 1.0 - (-fd / (p.attack_ms.max(0.1) / 1000.0 / fs)).exp();
            let cr = 1.0 - (-fd / (p.release_ms.max(0.1) / 1000.0 / fs)).exp();
            let run = |order: &mut dyn Iterator<Item = usize>, src: &Vec<Vec<f32>>| -> Vec<f32> {
                let mut out = vec![0.0f32; nf];
                let mut y: Option<f32> = None;
                for t in order {
                    let x = src[t][k];
                    let v = match y {
                        None => x,
                        Some(prev) => {
                            let c = if x < prev { ca } else { cr };
                            c * x + (1.0 - c) * prev
                        }
                    };
                    out[t] = v;
                    y = Some(v);
                }
                out
            };
            let fwd = run(&mut (0..nf), &gains);
            let bwd = run(&mut (0..nf).rev(), &gains);
            for t in 0..nf {
                gains[t][k] = ((fwd[t] + bwd[t]) * 0.5).clamp(0.01, 1.0);
            }
        }
        for (f, g) in frames.iter_mut().zip(&gains) {
            for (c, gv) in f.iter_mut().zip(g) {
                *c *= gv;
            }
        }
        let wet = istft(&mut frames, n, hop, ch.len());
        if p.delta {
            ch.iter().zip(&wet).map(|(d, w)| ((d - w) * db(p.delta_gain_db)).clamp(-1.0, 1.0)).collect()
        } else {
            ch.iter().zip(&wet).map(|(d, w)| d * (1.0 - p.mix) + w * p.mix).collect()
        }
    })
}

// ------------------------------------------------------------------ saturation

/// Windowed-sinc low-pass for `factor`x oversampling, centred, unity DC gain.
fn os_filter(factor: usize) -> Vec<f32> {
    let half = 12 * factor;
    let fc = 0.5 / factor as f32 * 0.92;
    let mut h: Vec<f32> = (0..=2 * half)
        .map(|i| {
            let x = i as f32 - half as f32;
            let s = if x == 0.0 { 2.0 * fc } else { (2.0 * PI * fc * x).sin() / (PI * x) };
            let w = 0.42 - 0.5 * (2.0 * PI * i as f32 / (2 * half) as f32).cos() + 0.08 * (4.0 * PI * i as f32 / (2 * half) as f32).cos();
            s * w
        })
        .collect();
    let sum: f32 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h
}

/// Oversampled waveshaper. `mode`: 0 soft (tanh), 1 hard clip, 2 tube (asymmetric).
/// `drive` 0..1 maps to a gain of 1..21.
pub fn saturate(buf: &AudioBuf, mode: usize, drive: f32, trim_db: f32, mix: f32, factor: usize) -> AudioBuf {
    let u = factor.max(1);
    let h = os_filter(u);
    let half = (h.len() / 2) as isize;
    let g = 1.0 + drive.clamp(0.0, 1.0) * 20.0;
    let trim = db(trim_db);
    let shape = |d: f32| match mode {
        1 => d.clamp(-1.0, 1.0),
        2 => {
            let c = d.clamp(-20.0, 20.0);
            if c > 0.0 { 1.0 - (-c).exp() } else { -0.8 * (1.0 - c.exp()) }
        }
        _ => d.tanh(),
    };
    buf.map_channels(|_, x| {
        let n = x.len();
        // upsample: zero-stuffed input through the filter (gain u), shaped
        let up: Vec<f32> = (0..n * u)
            .map(|i| {
                let mut acc = 0.0f32;
                // taps j with (i - j + half) divisible by u hit a real sample
                let first = (i as isize + half).rem_euclid(u as isize);
                let mut j = first;
                while (j as usize) < h.len() {
                    let src = i as isize + half - j;
                    if src >= 0 && (src as usize) < n * u {
                        acc += h[j as usize] * x[src as usize / u];
                    }
                    j += u as isize;
                }
                shape(acc * u as f32 * g)
            })
            .collect();
        (0..n)
            .map(|i| {
                let c = (i * u) as isize;
                let mut acc = 0.0f32;
                for (j, hv) in h.iter().enumerate() {
                    let src = c + half - j as isize;
                    if src >= 0 && (src as usize) < up.len() {
                        acc += hv * up[src as usize];
                    }
                }
                x[i] * (1.0 - mix) + acc * trim * mix
            })
            .collect()
    })
}

// ------------------------------------------------------------------ harmonic processing

fn pitch_track(x: &[f32], sr: u32) -> PitchTrack {
    let st = DetectSettings { min_hz: 40.0, max_hz: 2000.0, ..Default::default() };
    analyze(x, sr, &st)
}

// ------------------------------------------------------------------ loop finder

/// A loop found in a pitched sound, with the audio crossfaded so the jump is seamless.
pub struct FoundLoop {
    pub buf: AudioBuf,
    pub start: usize,
    pub end: usize,
    pub f0: f32,
}

/// The pitch period (samples) by autocorrelation over 20–50 % of the sound, searched within
/// ±20 % of the hint (`sr / 200` when the correlation is weak).
fn loop_period(x: &[f32], sr: u32, hint: f32) -> f32 {
    let n = x.len();
    let (a, b) = ((n as f32 * 0.2) as usize, (n as f32 * 0.5) as usize);
    let chunk = &x[a..b.min(a + 2000).max(a)];
    let fallback = sr as f32 / 200.0;
    let (lo, hi) = (((hint * 0.8) as usize).max(2), (hint * 1.2).ceil() as usize);
    if chunk.len() <= hi + 1 {
        return hint.max(2.0);
    }
    let ac = |lag: usize| chunk[..chunk.len() - lag].iter().zip(&chunk[lag..]).map(|(p, q)| p * q).sum::<f32>();
    let zero = ac(0);
    let best = (lo..=hi).map(|l| (l, ac(l))).max_by(|p, q| p.1.total_cmp(&q.1));
    match best {
        Some((l, v)) if zero > 0.0 && v >= 0.2 * zero => l as f32,
        _ => fallback,
    }
}

fn ncc(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len()) as f32;
    let (ma, mb) = (a.iter().sum::<f32>() / n, b.iter().sum::<f32>() / n);
    let (mut d, mut ea, mut eb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x - ma, y - mb);
        d += x * y;
        ea += x * x;
        eb += y * y;
    }
    d / (ea * eb).sqrt().max(1e-12)
}

/// Finds a sustain loop: a template of `template` periods from the middle of the sustain
/// (20–80 % of the sound) is matched (zero-mean normalised correlation, quarter-period steps)
/// against every position at least `min_loop` periods away; the best match gives the loop,
/// whose end is then nudged within a period for the smoothest jump. A crossfade of `xfade`
/// periods (at most a seventh of the loop) blends the end into what precedes the start,
/// level-matched and equal power.
pub fn find_loop(buf: &AudioBuf, f0: Option<f32>, template: f32, min_loop: f32, xfade: f32) -> Option<FoundLoop> {
    let sr = buf.sample_rate;
    let x = buf.mono();
    let n = x.len();
    if n < 64 {
        return None;
    }
    let hint_hz = f0.or_else(|| pitch_track(&x, sr).summary(super::pitch_detect::Summary::Median))?;
    let period = loop_period(&x, sr, sr as f32 / hint_hz);
    let (s0, s1) = ((n as f32 * 0.2) as usize, (n as f32 * 0.8) as usize);
    let tl = ((template.max(1.0) * period) as usize).max(8);
    let centre = (s0 + s1) / 2 - tl / 2;
    if s1 <= s0 + tl || centre + tl > n {
        return None;
    }
    let tpl = &x[centre..centre + tl];
    let min_d = (min_loop.max(1.0) * period) as usize;
    let step = ((period / 4.0) as usize).max(1);
    let mut best: Option<(f32, usize)> = None;
    let mut pos = s0;
    while pos + tl <= s1 {
        if pos.abs_diff(centre) >= min_d {
            let c = ncc(&x[pos..pos + tl], tpl);
            if best.map(|(b, _)| c > b).unwrap_or(true) {
                best = Some((c, pos));
            }
        }
        pos += step;
    }
    let (_, pos) = best?;
    let (start, mut end) = if pos < centre { (pos, centre + tl) } else { (centre, pos + tl) };
    // nudge the end within a period so the jump end-1 -> start is smallest
    let p = period.ceil() as usize;
    let (lo, hi) = (end.saturating_sub(p).max(start + 2), (end + p).min(n));
    if lo < hi {
        end = (lo..=hi).min_by(|a, b| (x[a - 1] - x[start]).abs().total_cmp(&(x[b - 1] - x[start]).abs())).unwrap_or(end);
    }
    let len = end - start;
    let xl = ((xfade.max(0.0) * period) as usize).min(len / 7).min(start);
    let out = if xl < 16 {
        buf.clone()
    } else {
        buf.map_channels(|_, ch| {
            let mut o = ch.to_vec();
            let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
            let (re, rs) = (rms(&ch[end - xl..end]), rms(&ch[start - xl..start]));
            let g = if re > 1e-9 { (rs / re).min(2.0) } else { 1.0 };
            for i in 0..xl {
                let t = i as f32 / (xl - 1) as f32;
                let (ei, si) = (end - xl + i, start - xl + i);
                o[ei] = ch[ei] * g * (1.0 - t).sqrt() + ch[si] * t.sqrt();
            }
            o
        })
    };
    Some(FoundLoop { buf: out, start, end, f0: sr as f32 / period })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, secs: f32, sr: u32) -> Vec<f32> {
        (0..(secs * sr as f32) as usize).map(|i| (2.0 * PI * hz * i as f32 / sr as f32).sin() * 0.5).collect()
    }

    #[test]
    fn stack_voices_and_taper() {
        assert_eq!(stack_offsets(2, 400.0, false, true), vec![0.0, -800.0, -400.0, 400.0, 800.0]);
        assert_eq!(stack_offsets(4, 1200.0, false, false), vec![0.0, 1200.0, 2400.0, 3600.0, 3600.0]);
        let g = stack_gains(&[0.0, 600.0, 1200.0], 1, 1.0);
        assert_eq!(g, vec![1.0, 0.5, 0.0]);
        let b = AudioBuf::from_channels(vec![tone(220.0, 0.5, 44100)], 44100);
        // an octave down doubles the length (capped at twice the input)
        let o = stack(&b, 1, -1200.0, false, false, 0, 0.0, 0.0);
        assert!((o.len() as i64 - 2 * b.len() as i64).abs() < 4);
        // interval 0: copies add up exactly
        let o = stack(&b, 2, 0.0, false, false, 0, 0.0, 0.0);
        assert!((o.peak() - 3.0 * b.peak()).abs() < 1e-3);
    }

    #[test]
    fn blur_adds_a_stereo_tail() {
        let b = AudioBuf::from_channels(vec![tone(200.0, 0.2, 44100)], 44100);
        let p = BlurParams { colour: 1, blend: 0.5, tail_ms: 100.0, tail_db: -48.0, width: 1.0, smoothness: 0.3, tone_hz: 20000.0, seed: 3, bands: Vec::new(), ir: None };
        let o = noise_blur(&b, &p);
        assert_eq!(o.num_channels(), 2);
        assert_eq!(o.len(), b.len() + 4410);
        assert!(o.channels[0] != o.channels[1]);
        let none = noise_blur(&b, &BlurParams { blend: 0.0, ..p.clone() });
        assert_eq!(none.channels, b.channels);
        // the noise EQ changes the result; the same seed repeats it
        let eq = BlurParams { bands: vec![super::super::shaper::Band { freq: 2000.0, gain_db: 12.0, q: 1.0, kind: super::super::shaper::BandKind::Peak }], ..p.clone() };
        assert!(noise_blur(&b, &eq).channels != o.channels);
        assert_eq!(noise_blur(&b, &p).channels, o.channels);
        // an impulse response file replaces the noise: a single click gives the dry plus a copy
        let mut click = vec![0.0f32; 100];
        click[0] = 1.0;
        let ir = BlurParams { ir: Some(std::sync::Arc::new(AudioBuf::from_channels(vec![click], 44100))), width: 0.0, ..p.clone() };
        let o = noise_blur(&b, &ir);
        assert_eq!(o.len(), b.len() + 99);
        let r = o.channels[0][500] / b.channels[0][500];
        assert!((r - 1.5).abs() < 0.05, "{r}");
    }

    #[test]
    fn resonance_suppressor_cuts_a_whistle() {
        let sr = 44100;
        let mut r = Rng(42);
        let x: Vec<f32> = (0..13230).map(|i| r.bi() * 0.1 + 0.5 * (2.0 * PI * 3000.0 * i as f32 / sr as f32).sin()).collect();
        let b = AudioBuf::from_channels(vec![x.clone()], sr);
        let p = ResonanceParams { depth: 1.0, sharpness: 0.5, selectivity: 0.0, attack_ms: 5.0, release_ms: 50.0, mix: 1.0, delta: false, delta_gain_db: 12.0, sensitivity: Vec::new() };
        let o = suppress_resonances(&b, &p);
        let band = |v: &[f32]| {
            let s = stft(v, 4096, 4096);
            let k = (3000.0 * 4096.0 / sr as f32) as usize;
            s.iter().map(|f| f[k].norm()).sum::<f32>()
        };
        assert!(band(&o.channels[0]) < band(&x) * 0.5);
        // the sensitivity curve steers the detector: a boost at the whistle cuts it deeper
        let soft = ResonanceParams { depth: 0.2, selectivity: 10.0, ..p.clone() };
        let flat = suppress_resonances(&b, &soft);
        let boosted = suppress_resonances(&b, &ResonanceParams { sensitivity: vec![(2950.0, 0.0), (3000.0, 12.0), (3050.0, 0.0)], ..soft.clone() });
        assert!(band(&boosted.channels[0]) < band(&flat.channels[0]) * 0.8, "{} vs {}", band(&boosted.channels[0]), band(&flat.channels[0]));
        assert_eq!(sensitivity_db(&[(0.0, 0.0), (1000.0, 10.0)], 8, 4000.0), vec![0.0, 5.0, 10.0, 10.0, 10.0]);
        // nothing to do: untouched
        let o = suppress_resonances(&b, &ResonanceParams { depth: 0.0, ..p });
        assert_eq!(o.channels[0], x);
    }

    #[test]
    fn saturation_is_clean_when_mixed_out_and_bounded() {
        let b = AudioBuf::from_channels(vec![tone(440.0, 0.1, 44100)], 44100);
        for mode in 0..3 {
            let o = saturate(&b, mode, 1.0, 0.0, 1.0, 4);
            assert_eq!(o.len(), b.len());
            assert!(o.peak() <= 1.2, "mode {mode}: {}", o.peak());
            assert!(o.peak() > 0.7);
        }
        let o = saturate(&b, 0, 1.0, 0.0, 0.0, 2);
        assert_eq!(o.channels, b.channels);
    }

    #[test]
    fn loop_points_are_whole_periods() {
        let sr = 44100;
        let b = AudioBuf::from_channels(vec![tone(220.5, 1.0, sr)], sr);
        let l = find_loop(&b, Some(220.5), 6.0, 10.0, 2.0).expect("loop");
        assert!((l.f0 - 220.5).abs() < 2.0, "{}", l.f0);
        let periods = (l.end - l.start) as f32 / (sr as f32 / 220.5);
        assert!((periods - periods.round()).abs() < 0.05, "{periods}");
        assert!(l.end - l.start >= (10.0 * sr as f32 / 220.5) as usize);
    }

}
