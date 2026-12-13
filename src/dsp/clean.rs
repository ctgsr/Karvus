//! Clean-up for tuned, pitched samples, run in this order after tuning:
//! 1. smart low cut: a zero-phase high-pass placed under the lowest fundamental;
//! 2. cleanliness: keeps narrow bands around each harmonic of the pitch and lets the space
//!    between them fall away, easing off toward the top (HF rollback) and never making the
//!    sound louder than it was (envelope guard);
//! 3. harmonic limiter: each harmonic held under its own ceiling (set relative to its peak
//!    level, from a harmonic analysis of the sound);
//! 4. normalize to -0.1 dBFS.

use super::fft::C32;
use super::pitch_detect::{analyze, DetectSettings, PitchTrack};
use super::shape::{istft, stft};
use crate::audio::AudioBuf;

/// Most harmonics analysed and limited.
pub const MAX_HARMONICS: usize = 20;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Cleanup {
    /// 0..100 %: 0 = off, 100 = right under the lowest fundamental.
    pub low_cut: f32,
    /// 0..100 %: how narrow the bands kept around each harmonic are.
    pub cleanliness: f32,
    pub limiter: bool,
    /// Per harmonic (1 = fundamental): ceiling relative to its peak level, dB (<= 0).
    pub offsets: Vec<f32>,
    /// 0..100: harder knee and faster release as it rises.
    pub limit_amount: f32,
    /// Peak-normalize to -0.1 dBFS.
    pub normalize: bool,
}

impl Default for Cleanup {
    fn default() -> Self {
        Self { low_cut: 0.0, cleanliness: 0.0, limiter: false, offsets: vec![0.0; MAX_HARMONICS], limit_amount: 50.0, normalize: false }
    }
}

impl Cleanup {
    pub fn active(&self) -> bool {
        self.low_cut > 0.0 || self.cleanliness > 0.0 || self.normalize || (self.limiter && self.offsets.iter().any(|o| *o < -0.01))
    }

    /// Runs every enabled stage.
    pub fn apply(&self, buf: &AudioBuf) -> AudioBuf {
        if !self.active() || buf.is_empty() {
            return buf.clone();
        }
        let track = track(&buf.mono(), buf.sample_rate);
        let mut out = buf.clone();
        if self.low_cut > 0.0 {
            out = smart_low_cut(&out, &track, self.low_cut);
        }
        if self.cleanliness > 0.0 {
            out = cleanliness(&out, &track, self.cleanliness);
        }
        if self.limiter && self.offsets.iter().any(|o| *o < -0.01) {
            if let Some(f0) = track.summary(super::pitch_detect::Summary::Median) {
                let pre = harmonic_analysis(&out.mono(), out.sample_rate, f0 as f64);
                out = harmonic_limit(&out, &pre, &self.offsets, self.limit_amount);
            }
        }
        if self.normalize {
            normalize(&mut out, -0.1);
        }
        out
    }
}

pub fn track(x: &[f32], sr: u32) -> PitchTrack {
    let st = DetectSettings { min_hz: 40.0, max_hz: 2000.0, ..Default::default() };
    analyze(x, sr, &st)
}

fn voiced_hz(track: &PitchTrack) -> Vec<f64> {
    let mut v: Vec<f64> = track.frames.iter().filter_map(|f| f.hz).map(|h| h as f64).collect();
    v.sort_by(|a, b| a.total_cmp(b));
    v
}

fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let x = p / 100.0 * (sorted.len() - 1) as f64;
    let i = x.floor() as usize;
    let j = (i + 1).min(sorted.len() - 1);
    Some(sorted[i] + (sorted[j] - sorted[i]) * (x - i as f64))
}

/// Peak-normalizes to `db` dBFS (silence is left alone).
pub fn normalize(buf: &mut AudioBuf, db: f32) {
    let peak = buf.channels.iter().flatten().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak > 0.0 {
        let g = 10f32.powf(db / 20.0) / peak;
        buf.channels.iter_mut().flatten().for_each(|s| *s *= g);
    }
}

// ------------------------------------------------------------------ low cut

/// Order-2 Butterworth high-pass run forwards and backwards (zero phase, 4th-order slope).
pub fn filtfilt_highpass(x: &[f32], sr: u32, cutoff: f64) -> Vec<f32> {
    if x.len() < 4 || cutoff <= 0.0 || cutoff >= sr as f64 / 2.0 {
        return x.to_vec();
    }
    let c = super::effects::biquad_coeffs(1, cutoff as f32, std::f32::consts::FRAC_1_SQRT_2, 0.0, sr as f32);
    // odd extension at both ends so the filter starts settled
    let pad = ((3.0 * sr as f64 / cutoff) as usize).clamp(9, x.len() - 1);
    let mut v = Vec::with_capacity(x.len() + 2 * pad);
    v.extend((1..=pad).rev().map(|i| 2.0 * x[0] - x[i]));
    v.extend_from_slice(x);
    let l = x.len() - 1;
    v.extend((1..=pad).map(|i| 2.0 * x[l] - x[l - i]));
    super::effects::biquad(&mut v, c);
    v.reverse();
    super::effects::biquad(&mut v, c);
    v.reverse();
    v[pad..pad + x.len()].to_vec()
}

/// The low cut's corner: `pct` of the way from 20 Hz to 85 % of the lowest fundamental (the 5th
/// percentile of the voiced pitch, 50 Hz when none).
pub fn low_cut_hz(track: &PitchTrack, pct: f32) -> f64 {
    let f0 = percentile(&voiced_hz(track), 5.0).unwrap_or(50.0);
    let top = 0.85 * f0;
    if top <= 20.0 {
        return 0.0;
    }
    20.0 + pct.clamp(0.0, 100.0) as f64 / 100.0 * (top - 20.0)
}

pub fn smart_low_cut(buf: &AudioBuf, track: &PitchTrack, pct: f32) -> AudioBuf {
    let hz = low_cut_hz(track, pct);
    if hz <= 0.0 {
        return buf.clone();
    }
    buf.map_channels(|_, c| filtfilt_highpass(c, buf.sample_rate, hz))
}

// ------------------------------------------------------------------ cleanliness

fn moving_average(x: &[f64], w: usize) -> Vec<f64> {
    let n = x.len();
    let mut pre = vec![0.0; n + 1];
    for i in 0..n {
        pre[i + 1] = pre[i] + x[i];
    }
    (0..n)
        .map(|i| {
            let a = i.saturating_sub(w / 2);
            let b = (i + w - w / 2).min(n);
            (pre[b] - pre[a]) / (b - a).max(1) as f64
        })
        .collect()
}

fn min_filter(x: &[f64], w: usize) -> Vec<f64> {
    let n = x.len();
    (0..n)
        .map(|i| {
            let a = i.saturating_sub(w / 2);
            let b = (i + w - w / 2).min(n);
            x[a..b].iter().cloned().fold(f64::INFINITY, f64::min)
        })
        .collect()
}

fn gauss_1d(x: &[f64], sigma: f64) -> Vec<f64> {
    if sigma <= 0.0 || x.is_empty() {
        return x.to_vec();
    }
    let r = (4.0 * sigma).ceil() as isize;
    let k: Vec<f64> = (-r..=r).map(|i| (-0.5 * (i as f64 / sigma).powi(2)).exp()).collect();
    let n = x.len() as isize;
    (0..n)
        .map(|i| {
            (-r..=r)
                .map(|j| {
                    let m = (i + j).rem_euclid(2 * n);
                    let idx = if m < n { m } else { 2 * n - 1 - m };
                    x[idx as usize] * k[(j + r) as usize]
                })
                .sum::<f64>()
        })
        .collect::<Vec<f64>>()
        .into_iter()
        .map(|v| v / k.iter().sum::<f64>())
        .collect()
}

/// Never louder than the input: the output's short-term RMS is held at or under the input's.
fn envelope_guard(input: &[f32], output: &mut [f32], sr: u32) {
    let w = ((0.005 * sr as f64) as usize).max(8);
    let rms = |v: &[f32]| -> Vec<f64> { moving_average(&v.iter().map(|s| (*s as f64).powi(2)).collect::<Vec<_>>(), w).into_iter().map(|e| e.sqrt()).collect() };
    let (a, b) = (rms(input), rms(output));
    let g: Vec<f64> = a.iter().zip(&b).map(|(i, o)| if *o > 1e-12 { (i / o).min(1.0) } else { 1.0 }).collect();
    let g = moving_average(&min_filter(&g, w), w);
    for (s, g) in output.iter_mut().zip(g) {
        *s *= g as f32;
    }
}

/// Keeps a Gaussian band around each harmonic of the local pitch, `bandwidth = 200 - 1.9 · pct`
/// Hz wide; unvoiced moments pass. Above a corner that rises from 2 kHz to Nyquist as `pct`
/// falls, the effect fades out toward Nyquist.
pub fn cleanliness(buf: &AudioBuf, track: &PitchTrack, pct: f32) -> AudioBuf {
    let sr = buf.sample_rate;
    let pct = pct.clamp(0.0, 100.0) as f64;
    if pct <= 0.0 || (buf.len() as f64) < 0.2 * sr as f64 {
        return buf.clone();
    }
    let Some(f0_low) = percentile(&voiced_hz(track), 5.0) else { return buf.clone() };
    let n = ((4.0 * sr as f64 / f0_low).log2().ceil().exp2() as usize).clamp(2048, 8192);
    let hop = n / 4;
    let bins = n / 2 + 1;
    let bin_hz = sr as f64 / n as f64;
    let bw = (200.0 - pct / 100.0 * 190.0).max(2.0 * bin_hz);
    let sigma = bw / 2.355;
    let nyq = sr as f64 / 2.0;
    let start = (nyq * (2000.0 / nyq).powf(pct / 100.0)).clamp(2000.0f64.min(nyq), nyq);
    let frames_n = buf.len() / hop + 1;
    let f0: Vec<Option<f64>> = (0..frames_n).map(|k| track.hz_at(k * hop).map(|h| h as f64)).collect();
    let voiced: Vec<f64> = f0.iter().map(|f| if f.is_some() { 1.0 } else { 0.0 }).collect();
    // mask per frame and bin, smoothed over 20 ms inside voiced runs
    let mut mask = vec![vec![0.0f64; bins]; frames_n];
    for (k, f) in f0.iter().enumerate() {
        if let Some(f0) = f {
            for (b, m) in mask[k].iter_mut().enumerate() {
                let f = b as f64 * bin_hz;
                let d = f - (f / f0).round() * f0;
                *m = (-0.5 * (d / sigma).powi(2)).exp();
            }
        }
    }
    let st = 0.020 * sr as f64 / hop as f64;
    let den = gauss_1d(&voiced, st);
    for b in 0..bins {
        let col: Vec<f64> = (0..frames_n).map(|k| mask[k][b] * voiced[k]).collect();
        let num = gauss_1d(&col, st);
        for k in 0..frames_n {
            let m = if den[k] > 1e-6 { num[k] / den[k] } else { 1.0 };
            let mut m = (den[k] * m + (1.0 - den[k])).clamp(0.0, 1.0);
            let f = b as f64 * bin_hz;
            if f > start && nyq > start {
                let fade = 1.0 - (f - start) / (nyq - start);
                m = m * fade + (1.0 - fade);
            }
            mask[k][b] = m;
        }
    }
    buf.map_channels(|_, ch| {
        let mut fr = stft(ch, n, hop);
        for (k, spec) in fr.iter_mut().enumerate() {
            let row = &mask[k.min(frames_n - 1)];
            for (c, m) in spec.iter_mut().zip(row) {
                *c *= *m as f32;
            }
        }
        let mut y = istft(&mut fr, n, hop, ch.len());
        envelope_guard(ch, &mut y, sr);
        y
    })
}

// ------------------------------------------------------------------ harmonics

/// Levels of each harmonic over the sound, and its average spectrum (for display).
#[derive(Clone, Debug, Default)]
pub struct Harmonics {
    pub f0: f64,
    /// dBFS per harmonic (index 0 = fundamental): loudest frame, and RMS over frames.
    pub peak_db: Vec<f32>,
    pub rms_db: Vec<f32>,
    /// Average magnitude spectrum, dBFS, `bin_hz` apart.
    pub spectrum_db: Vec<f32>,
    pub bin_hz: f64,
}

const HN: usize = 4096;
const HHOP: usize = 1024;

fn mag_scale() -> f32 {
    // a full-scale sine reads 0 dB through a Hann window
    2.0 / (HN as f32 * 0.5)
}

fn harmonic_bins(f0: f64, sr: u32) -> Vec<usize> {
    let nyq = sr as f64 / 2.0;
    let count = ((nyq / f0.max(1.0)) as usize).min(MAX_HARMONICS);
    (1..=count).map(|h| (h as f64 * f0 * HN as f64 / sr as f64).round() as usize).filter(|b| *b + 1 < HN / 2).collect()
}

fn peak3(spec: &[C32], b: usize) -> f32 {
    (b.saturating_sub(1)..=(b + 1).min(spec.len() - 1)).map(|k| spec[k].norm()).fold(0.0, f32::max)
}

/// Analyses the harmonics of `f0` in `x`; keeps them up to the last within 60 dB of the first.
pub fn harmonic_analysis(x: &[f32], sr: u32, f0: f64) -> Harmonics {
    let fr = stft(x, HN, HHOP);
    let hb = harmonic_bins(f0, sr);
    let sc = mag_scale();
    let db = |v: f32| 20.0 * (v * sc).max(1e-10).log10();
    let mut peak_db = Vec::new();
    let mut rms_db = Vec::new();
    for &b in &hb {
        let lv: Vec<f32> = fr.iter().map(|s| peak3(s, b)).collect();
        peak_db.push(db(lv.iter().cloned().fold(0.0, f32::max)));
        rms_db.push(db((lv.iter().map(|v| v * v).sum::<f32>() / lv.len().max(1) as f32).sqrt()));
    }
    if let Some(&h1) = peak_db.first() {
        let keep = peak_db.iter().rposition(|p| *p >= h1 - 60.0).map(|i| i + 1).unwrap_or(1);
        peak_db.truncate(keep);
        rms_db.truncate(keep);
    }
    let bins = HN / 2 + 1;
    let mut avg = vec![0.0f32; bins];
    for s in &fr {
        for (a, c) in avg.iter_mut().zip(s) {
            *a += c.norm();
        }
    }
    let nf = fr.len().max(1) as f32;
    Harmonics { f0, peak_db, rms_db, spectrum_db: avg.iter().map(|a| db(a / nf)).collect(), bin_hz: sr as f64 / HN as f64 }
}

/// Knee width (dB) and release (ms) for a compression amount 0..100.
pub fn limiter_shape(amount: f32) -> (f32, f32) {
    let a = amount.clamp(0.0, 100.0);
    (12.0 - a * 12.0 / 100.0, 200.0 - a * 190.0 / 100.0)
}

/// Holds harmonic h under `pre.peak_db[h] + offsets[h]` (soft knee, 1 ms attack); harmonics
/// whose offset is 0 are left alone.
pub fn harmonic_limit(buf: &AudioBuf, pre: &Harmonics, offsets: &[f32], amount: f32) -> AudioBuf {
    let sr = buf.sample_rate;
    let (knee, release) = limiter_shape(amount);
    let fps = sr as f32 / HHOP as f32;
    let coef = |ms: f32| (-1.0 / (ms / 1000.0 * fps)).exp();
    let (att, rel) = (coef(1.0), coef(release));
    let hb = harmonic_bins(pre.f0, sr);
    let sc = mag_scale();
    buf.map_channels(|_, ch| {
        let mut fr = stft(ch, HN, HHOP);
        for (h, &b) in hb.iter().enumerate().take(pre.peak_db.len()) {
            let off = offsets.get(h).copied().unwrap_or(0.0).min(0.0);
            if off > -0.01 {
                continue;
            }
            let ceiling = pre.peak_db[h] + off;
            let mut env = 0.0f32;
            for spec in fr.iter_mut() {
                let cur = 20.0 * (peak3(spec, b) * sc).max(1e-10).log10();
                let over = cur - ceiling;
                let gr = if over <= -knee / 2.0 {
                    0.0
                } else if knee > 0.0 && over < knee / 2.0 {
                    (over + knee / 2.0).powi(2) / (2.0 * knee)
                } else {
                    over
                };
                let c = if gr > env { att } else { rel };
                env = c * env + (1.0 - c) * gr;
                let g = 10f32.powf(-env / 20.0);
                for k in b.saturating_sub(1)..=(b + 1).min(spec.len() - 1) {
                    spec[k] *= g;
                }
            }
        }
        istft(&mut fr, HN, HHOP, ch.len())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::stretch::Rng;
    use std::f32::consts::PI;

    fn tone(hz: f32, secs: f32, sr: u32, amps: &[f32]) -> Vec<f32> {
        (0..(secs * sr as f32) as usize)
            .map(|i| {
                let t = i as f32 / sr as f32;
                amps.iter().enumerate().map(|(h, a)| a * (2.0 * PI * hz * (h + 1) as f32 * t).sin()).sum()
            })
            .collect()
    }

    #[test]
    fn cleanliness_removes_noise_between_harmonics_and_never_boosts() {
        let sr = 44100;
        let mut r = Rng(7);
        let clean = tone(220.0, 1.0, sr, &[0.4, 0.2, 0.1]);
        let noisy: Vec<f32> = clean.iter().map(|s| s + r.bi() * 0.05).collect();
        let b = AudioBuf::from_channels(vec![noisy.clone()], sr);
        let t = track(&noisy, sr);
        let o = cleanliness(&b, &t, 90.0);
        // level at a frequency, averaged over the middle of the sound
        let lvl = |v: &[f32], hz: f32| {
            let s = stft(v, 8192, 2048);
            let k = (hz * 8192.0 / sr as f32).round() as usize;
            let mid = &s[3..s.len() - 3];
            20.0 * (mid.iter().map(|f| (k - 2..=k + 2).map(|j| f[j].norm()).sum::<f32>()).sum::<f32>() / mid.len() as f32).log10()
        };
        let (y, n) = (&o.channels[0], &noisy);
        assert!(lvl(y, 330.0) < lvl(n, 330.0) - 10.0, "between harmonics: {} -> {}", lvl(n, 330.0), lvl(y, 330.0));
        assert!(lvl(y, 1650.0) < lvl(n, 1650.0) - 10.0);
        assert!(lvl(y, 220.0) > lvl(n, 220.0) - 4.0, "fundamental: {} -> {}", lvl(n, 220.0), lvl(y, 220.0));
        assert!(o.rms() <= b.rms() * 1.01);
        assert_eq!(cleanliness(&b, &t, 0.0).channels, b.channels);
    }

    #[test]
    fn low_cut_sits_under_the_fundamental() {
        let sr = 44100;
        let x = tone(200.0, 0.6, sr, &[0.5]);
        let t = track(&x, sr);
        let hz = low_cut_hz(&t, 100.0);
        assert!((hz - 170.0).abs() < 4.0, "{hz}");
        assert!((low_cut_hz(&t, 0.0) - 20.0).abs() < 1e-9);
        // a 30 Hz rumble under the tone is removed, the tone stays
        let rumble = tone(30.0, 0.6, sr, &[0.5]);
        let mix: Vec<f32> = x.iter().zip(&rumble).map(|(a, b)| a + b).collect();
        let b = AudioBuf::from_channels(vec![mix], sr);
        let o = smart_low_cut(&b, &t, 50.0);
        let corr = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / b.iter().map(|y| y * y).sum::<f32>();
        assert!(corr(&o.channels[0], &rumble) < 0.05);
        assert!(corr(&o.channels[0], &x) > 0.85);
    }

    #[test]
    fn analysis_and_limiter() {
        let sr = 44100;
        let x = tone(200.0, 1.0, sr, &[0.3, 0.3, 0.05]);
        let a = harmonic_analysis(&x, sr, 200.0);
        assert!((a.peak_db[0] - 20.0 * 0.3f32.log10()).abs() < 1.5, "{:?}", a.peak_db);
        assert!(a.peak_db[2] < a.peak_db[1] - 12.0);
        let b = AudioBuf::from_channels(vec![x.clone()], sr);
        let mut offsets = vec![0.0; MAX_HARMONICS];
        offsets[1] = -12.0;
        let o = harmonic_limit(&b, &a, &offsets, 100.0);
        let post = harmonic_analysis(&o.channels[0], sr, 200.0);
        assert!((post.peak_db[0] - a.peak_db[0]).abs() < 1.0, "fundamental kept");
        assert!(post.rms_db[1] < a.rms_db[1] - 9.0, "{:?} -> {:?}", a.rms_db, post.rms_db);
        assert_eq!(limiter_shape(50.0), (6.0, 105.0));
    }

    #[test]
    fn normalizes_to_the_ceiling() {
        let mut b = AudioBuf::from_channels(vec![vec![0.1, -0.25, 0.2]], 44100);
        normalize(&mut b, -0.1);
        assert!((b.channels[0][1] + 10f32.powf(-0.1 / 20.0)).abs() < 1e-6);
    }
}
