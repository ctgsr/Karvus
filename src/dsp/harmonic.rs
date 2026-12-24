//! Two spectral pitch shifters for pitched sounds:
//! - `harmonic_shift` moves each spectral peak (valley to valley) to its new frequency as a
//!   block, measuring the peak's true frequency from its phase advance and keeping the bins
//!   around it phase-locked to it, so harmonics stay sharp; formants are kept with a
//!   pitch-adaptive cepstral envelope.
//! - `zeropad_shift` is a phase vocoder on a zero-padded STFT (1024-sample window in a 4096
//!   point FFT) that resamples magnitude and instantaneous frequency with a Lanczos kernel,
//!   keeps formants cepstrally and leaves unvoiced parts alone.
//!
//! Both finish with a short-term loudness match to the input.

use super::fft::{size, hann, Fft, C32};
use super::pitch_detect::{analyze_kept, DetectSettings, PitchTrack};
use std::f32::consts::PI;

const TAU: f32 = 2.0 * PI;

fn princarg(p: f32) -> f32 {
    p - TAU * ((p + PI) / TAU).floor()
}

/// Cepstral spectral envelope of `mag` (linear), keeping quefrencies up to `lifter` samples
/// with a Hamming taper and a floor 80 dB under the peak.
pub fn cepstral_envelope(fft: &mut Fft, mag: &[f32], lifter: f32) -> Vec<f32> {
    let n = fft.n;
    let peak = mag.iter().cloned().fold(0.0f32, f32::max).max(1e-12);
    let floor = peak * 1e-4;
    let mut spec: Vec<C32> = mag.iter().map(|m| C32::new(m.max(floor).ln(), 0.0)).collect();
    let mut ceps = vec![0.0f32; n];
    fft.inverse(&mut spec, &mut ceps);
    let l = lifter.clamp(2.0, n as f32 / 2.0 - 1.0);
    for (i, c) in ceps.iter_mut().enumerate() {
        let q = i.min(n - i) as f32;
        *c *= if q <= l { 0.54 + 0.46 * (PI * q / l).cos() } else { 0.0 };
    }
    let mut out = vec![C32::new(0.0, 0.0); fft.bins()];
    fft.forward(&ceps, &mut out);
    out.iter().map(|c| c.re.exp()).collect()
}

fn lerp(v: &[f32], x: f32) -> f32 {
    let n = v.len();
    if n == 0 {
        return 0.0;
    }
    let x = x.clamp(0.0, (n - 1) as f32);
    let i = x.floor() as usize;
    let j = (i + 1).min(n - 1);
    let f = x - i as f32;
    v[i] * (1.0 - f) + v[j] * f
}

fn match_loudness(orig: &[f32], y: &[f32], win: usize, hop: usize, gmax: f64) -> Vec<f32> {
    let o: Vec<f64> = orig.iter().map(|v| *v as f64).collect();
    let s: Vec<f64> = y.iter().map(|v| *v as f64).collect();
    super::world::match_rms(&o, &s, win, hop, gmax, 2.0).into_iter().map(|v| v as f32).collect()
}

/// Voicing per position: the pitch track's frame at `pos` is voiced.
pub fn track_for(x: &[f32], sr: u32) -> std::sync::Arc<PitchTrack> {
    let st = DetectSettings { min_hz: 50.0, max_hz: 2000.0, ..Default::default() };
    analyze_kept(x, sr, &st)
}

/// Peak-region (harmonic) pitch shift. `ratio_at(pos)` is the frequency ratio at an input
/// sample; unvoiced frames pass through.
pub fn harmonic_shift(x: &[f32], sr: u32, ratio_at: &(dyn Fn(usize) -> f64 + Sync), preserve_formants: bool) -> Vec<f32> {
    harmonic_shift_as(x, &track_for(x, sr), sr, ratio_at, preserve_formants)
}

/// `harmonic_shift` with the pitch from elsewhere: for a part of a voice (its source without
/// the formants) that has too little left to tell.
pub fn harmonic_shift_as(x: &[f32], voice: &PitchTrack, sr: u32, ratio_at: &(dyn Fn(usize) -> f64 + Sync), preserve_formants: bool) -> Vec<f32> {
    let (n, hop) = (2048usize, 128usize);
    let len = x.len();
    if len < 256 {
        return x.to_vec();
    }
    let track = voice;
    let win = hann(n);
    let mut fft = Fft::new(n);
    let mut efft = Fft::new(n);
    let bins = fft.bins();
    let mut spec = vec![C32::new(0.0, 0.0); bins];
    let mut frame = vec![0.0f32; n];
    let mut ifr = vec![0.0f32; n];
    let mut out = vec![0.0f32; len + 2 * n];
    let mut norm = vec![0.0f32; len + 2 * n];
    // (angles are only worked out at the peaks: they cost more than the FFTs)
    let mut prev = vec![C32::new(0.0, 0.0); bins];
    let mut mag = vec![0.0f32; bins];
    let mut new_spec = vec![C32::new(0.0, 0.0); bins];
    let mut prev_peaks: Vec<(usize, f32)> = Vec::new(); // (dest bin, synthesis phase)
    let mut center: isize = 0;
    let bin_hz = sr as f32 / n as f32;
    while center < (len + n / 2) as isize {
        let start = center - (n / 2) as isize;
        for i in 0..n {
            let j = start + i as isize;
            frame[i] = if j >= 0 && (j as usize) < len { x[j as usize] * win[i] } else { 0.0 };
        }
        fft.forward(&frame, &mut spec);
        for (m, c) in mag.iter_mut().zip(&spec) {
            *m = size(c);
        }
        let pos = center.clamp(0, len as isize - 1) as usize;
        let f0 = track.hz_at(pos);
        let r = ratio_at(pos).clamp(0.05, 20.0) as f32;
        new_spec.fill(C32::new(0.0, 0.0));
        let mut peaks_now = Vec::new();
        if let (Some(f0), true) = (f0, (r - 1.0).abs() > 1e-4) {
            // true frequency (bins) of a bin from its phase advance
            let true_bin = |b: usize| {
                let expected = TAU * b as f32 * hop as f32 / n as f32;
                b as f32 + princarg(spec[b].arg() - prev[b].arg() - expected) * n as f32 / (TAU * hop as f32)
            };
            let env_ratio: Option<Vec<f32>> = preserve_formants.then(|| cepstral_envelope(&mut efft, &mag, sr as f32 / (2.5 * f0)));
            // peaks and their valley-to-valley regions
            let thresh = mag.iter().cloned().fold(0.0f32, f32::max) * 1e-5;
            let mut pk: Vec<usize> = (2..bins - 2).filter(|&b| mag[b] > thresh && mag[b] >= mag[b - 1] && mag[b] > mag[b + 1] && mag[b] >= mag[b - 2] && mag[b] > mag[b + 2]).collect();
            if pk.is_empty() {
                pk.push(mag.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap_or(0));
            }
            let mut bounds = vec![0usize];
            for w in pk.windows(2) {
                let (a, b) = (w[0], w[1]);
                let v = (a..=b).min_by(|i, j| mag[*i].total_cmp(&mag[*j])).unwrap_or(a);
                bounds.push(v);
            }
            bounds.push(bins);
            for (i, &p) in pk.iter().enumerate() {
                let (lo, hi) = (bounds[i], bounds[i + 1]);
                let pf = true_bin(p).max(0.0);
                let shift = ((r - 1.0) * pf).round() as isize;
                let dest_peak = p as isize + shift;
                if dest_peak < 0 || dest_peak as usize >= bins {
                    continue;
                }
                // the peak's synthesis phase: carried from the nearest peak of the last frame
                let adv = TAU * (pf * r) * hop as f32 / n as f32;
                let base = prev_peaks
                    .iter()
                    .min_by_key(|(b, _)| (*b as isize - dest_peak).unsigned_abs())
                    .filter(|(b, _)| (*b as isize - dest_peak).unsigned_abs() <= 3)
                    .map(|(_, ph)| ph + adv)
                    .unwrap_or(spec[p].arg());
                peaks_now.push((dest_peak as usize, base));
                // the whole region turns with its peak
                let turn = C32::from_polar(1.0, base) * spec[p].conj() / mag[p].max(1e-30);
                for b in lo..hi {
                    let d = b as isize + shift;
                    if d < 0 || d as usize >= bins {
                        continue;
                    }
                    let d = d as usize;
                    let mut g = 1.0;
                    if let Some(e) = &env_ratio {
                        g = (e[d] / e[b].max(1e-12)).clamp(1e-3, 15.85);
                    }
                    new_spec[d] += spec[b] * turn * g;
                }
            }
        } else {
            new_spec.copy_from_slice(&spec);
            // keep peaks' phases so the next voiced frame starts continuous
            peaks_now = (1..bins - 1).filter(|&b| mag[b] > mag[b - 1] && mag[b] >= mag[b + 1]).map(|b| (b, spec[b].arg())).collect();
        }
        let _ = bin_hz;
        prev.copy_from_slice(&spec);
        prev_peaks = peaks_now;
        fft.inverse(&mut new_spec, &mut ifr);
        for i in 0..n {
            let j = start + i as isize + n as isize;
            if j >= 0 && (j as usize) < out.len() {
                out[j as usize] += ifr[i] * win[i];
                norm[j as usize] += win[i] * win[i];
            }
        }
        center += hop as isize;
    }
    let y: Vec<f32> = (0..len).map(|i| out[i + n] / norm[i + n].max(1e-3)).collect();
    match_loudness(x, &y, 2048, 512, 8.0)
}

fn lanczos3(v: &[f32], x: f32) -> f32 {
    let i0 = x.floor() as isize;
    let mut acc = 0.0;
    let mut wsum = 0.0;
    for i in i0 - 2..=i0 + 3 {
        if i < 0 || i as usize >= v.len() {
            continue;
        }
        let d = x - i as f32;
        let w = if d.abs() < 1e-6 {
            1.0
        } else if d.abs() >= 3.0 {
            0.0
        } else {
            let a = PI * d;
            3.0 * a.sin() * (a / 3.0).sin() / (a * a)
        };
        acc += v[i as usize] * w;
        wsum += w;
    }
    if wsum.abs() > 1e-6 { acc / wsum } else { 0.0 }
}

/// `lanczos3` of many arrays at the same places: the weights once.
struct Lanczos {
    ratio: f32,
    /// First index and weights for each output bin (None: near an end, or past it).
    at: Vec<Option<(usize, [f32; 6])>>,
}

impl Lanczos {
    fn new(ratio: f32, bins: usize) -> Self {
        let at = (0..bins)
            .map(|k| {
                let x = k as f32 / ratio;
                let i0 = x.floor() as usize;
                if i0 < 2 || i0 + 3 >= bins {
                    return None;
                }
                let mut w = [0.0f32; 6];
                for (j, w) in w.iter_mut().enumerate() {
                    let d = x - (i0 + j - 2) as f32;
                    let a = PI * d;
                    *w = if d.abs() < 1e-6 { 1.0 } else if d.abs() >= 3.0 { 0.0 } else { 3.0 * a.sin() * (a / 3.0).sin() / (a * a) };
                }
                let sum: f32 = w.iter().sum();
                Some((i0 - 2, w.map(|v| v / sum)))
            })
            .collect();
        Self { ratio, at }
    }
    fn read(&self, v: &[f32], k: usize) -> f32 {
        match &self.at[k] {
            Some((i, w)) => v[*i..*i + 6].iter().zip(w).map(|(a, b)| a * b).sum(),
            None => lanczos3(v, k as f32 / self.ratio),
        }
    }
}

/// Zero-padded phase vocoder shift. Unvoiced parts keep the input (blended by a smoothed
/// voicing weight).
pub fn zeropad_shift(x: &[f32], sr: u32, ratio_at: &(dyn Fn(usize) -> f64 + Sync), preserve_formants: bool) -> Vec<f32> {
    let (w, n, hop) = (1024usize, 4096usize, 256usize);
    let len = x.len();
    if len < 256 {
        return x.to_vec();
    }
    let track = track_for(x, sr);
    let win = hann(w);
    let mut fft = Fft::new(n);
    let mut efft = Fft::new(n);
    let bins = fft.bins();
    let mut spec = vec![C32::new(0.0, 0.0); bins];
    let mut frame = vec![0.0f32; n];
    let mut ifr = vec![0.0f32; n];
    let mut prev_phase = vec![0.0f32; bins];
    let mut syn_phase = vec![0.0f32; bins];
    let mut out = vec![0.0f32; len + 2 * w];
    let mut norm = vec![0.0f32; len + 2 * w];
    let mut center: isize = 0;
    let mut weights = Lanczos::new(1.0, bins);
    while center < (len + w / 2) as isize {
        let start = center - (w / 2) as isize;
        frame.iter_mut().for_each(|v| *v = 0.0);
        for i in 0..w {
            let j = start + i as isize;
            frame[(i + n - w / 2) % n] = if j >= 0 && (j as usize) < len { x[j as usize] * win[i] } else { 0.0 };
        }
        fft.forward(&frame, &mut spec);
        let pos = center.clamp(0, len as isize - 1) as usize;
        let r = ratio_at(pos).clamp(0.05, 20.0) as f32;
        let mag: Vec<f32> = spec.iter().map(size).collect();
        let phase: Vec<f32> = spec.iter().map(|c| c.arg()).collect();
        // instantaneous frequency in bins
        let inst: Vec<f32> = (0..bins)
            .map(|b| {
                let expected = TAU * b as f32 * hop as f32 / n as f32;
                b as f32 + princarg(phase[b] - prev_phase[b] - expected) * n as f32 / (TAU * hop as f32)
            })
            .collect();
        let env = if preserve_formants {
            let f0 = track.hz_at(pos).unwrap_or(150.0);
            Some(cepstral_envelope(&mut efft, &mag, sr as f32 / (2.5 * f0)))
        } else {
            None
        };
        if weights.ratio != r {
            weights = Lanczos::new(r, bins);
        }
        for k in 0..bins {
            let src = k as f32 / r;
            let (m, f) = if src <= (bins - 1) as f32 { (weights.read(&mag, k).max(0.0), weights.read(&inst, k) * r) } else { (0.0, k as f32) };
            let m = match &env {
                Some(e) => m * (e[k] / lerp(e, src).max(1e-12)).clamp(1e-3, 15.85),
                None => m,
            };
            syn_phase[k] = princarg(syn_phase[k] + TAU * f * hop as f32 / n as f32);
            spec[k] = C32::from_polar(m, syn_phase[k]);
        }
        prev_phase.copy_from_slice(&phase);
        fft.inverse(&mut spec, &mut ifr);
        for i in 0..w {
            let j = start + i as isize + w as isize;
            if j >= 0 && (j as usize) < out.len() {
                out[j as usize] += ifr[(i + n - w / 2) % n] * win[i];
                norm[j as usize] += win[i] * win[i];
            }
        }
        center += hop as isize;
    }
    let shifted: Vec<f32> = (0..len).map(|i| out[i + w] / norm[i + w].max(1e-3)).collect();
    // voiced / unvoiced blend: sigmoid of the voicing smoothed over 10 ms
    let vraw: Vec<f64> = (0..len).step_by(64).map(|i| if track.hz_at(i).is_some() { 1.0 } else { 0.0 }).collect();
    let sigma = (0.010 * sr as f64 / 64.0).max(0.5);
    let r = (3.0 * sigma).ceil() as isize;
    let vs: Vec<f32> = (0..vraw.len() as isize)
        .map(|i| {
            let (mut s, mut ws) = (0.0, 0.0);
            for j in -r..=r {
                let k = (i + j).clamp(0, vraw.len() as isize - 1) as usize;
                let g = (-0.5 * (j as f64 / sigma).powi(2)).exp();
                s += vraw[k] * g;
                ws += g;
            }
            let v = (s / ws) as f32;
            1.0 / (1.0 + (-15.0 * (v - 0.5)).exp())
        })
        .collect();
    let y: Vec<f32> = (0..len)
        .map(|i| {
            let wv = lerp(&vs, i as f32 / 64.0);
            wv * shifted[i] + (1.0 - wv) * x[i]
        })
        .collect();
    match_loudness(x, &y, 2048, 512, 8.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::pitch_detect::{detect_hz, Summary};

    fn tone(sr: u32, hz: f32, secs: f32) -> Vec<f32> {
        (0..(sr as f32 * secs) as usize)
            .map(|i| {
                let t = i as f32 / sr as f32;
                (1..6).map(|h| (TAU * hz * h as f32 * t).sin() / h as f32).sum::<f32>() * 0.3
            })
            .collect()
    }

    #[test]
    fn both_shifters_hit_the_ratio() {
        let sr = 44100;
        let x = tone(sr, 220.0, 0.8);
        for (name, f) in [("harmonic", harmonic_shift as fn(&[f32], u32, &(dyn Fn(usize) -> f64 + Sync), bool) -> Vec<f32>), ("zeropad", zeropad_shift)] {
            for formants in [false, true] {
                let y = f(&x, sr, &|_| 2f64.powf(5.0 / 12.0), formants);
                assert_eq!(y.len(), x.len());
                assert!(y.iter().all(|v| v.is_finite()));
                let hz = detect_hz(&y[4410..y.len() - 4410], sr, &Default::default(), Summary::Median).unwrap();
                assert!((hz - 293.66).abs() < 3.0, "{name} {formants}: {hz}");
                let rms = |v: &[f32]| (v.iter().map(|s| s * s).sum::<f32>() / v.len() as f32).sqrt();
                assert!((rms(&y) / rms(&x) - 1.0).abs() < 0.3, "{name} {formants}: level {}", rms(&y) / rms(&x));
            }
        }
    }

    #[test]
    fn lanczos_is_exact_on_samples() {
        let v = [0.0, 1.0, 4.0, 9.0, 16.0];
        assert!((lanczos3(&v, 2.0) - 4.0).abs() < 1e-5);
    }
}
