//! Pitch-shifting algorithms. Every algorithm accepts a *ratio curve* (frequency ratio as a
//! function of input sample position) so the same code serves constant transposition and
//! autotune-style per-frame correction.

use super::fft::{hann, princarg, Fft, C32};
use super::pitch_detect::{analyze, DetectSettings, PitchTrack};
use super::resample::{read, resample_speed, resample_varispeed, Interp};
use super::stretch::{stretch, StretchAlgo, StretchParams};
use crate::audio::AudioBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PitchAlgo {
    /// Speed up / slow down (length changes). The classic sampler/YTPMV sound.
    Resample,
    /// Time-stretch with any stretch algorithm, then resample: keeps length.
    StretchResample,
    /// Pitch-synchronous OLA: great on voices, keeps formants natural.
    Psola,
    /// Spectral bin shifting (phase vocoder), optional formant preservation.
    Spectral,
    /// Single-sideband frequency shift: inharmonic, metallic, robot-ish.
    FrequencyShift,
    /// Rubber Band Library pitch shifter (uses the stretch params' Rubber Band options).
    RubberBand,
    /// Spectral peaks moved as phase-locked blocks: sharp harmonics on pitched sounds.
    Harmonic,
    /// Zero-padded phase vocoder (Lanczos-resampled spectrum), unvoiced parts left alone.
    ZeroPadded,
}

impl PitchAlgo {
    pub const ALL: [PitchAlgo; 8] = [
        PitchAlgo::Resample, PitchAlgo::StretchResample, PitchAlgo::Psola, PitchAlgo::Spectral,
        PitchAlgo::FrequencyShift, PitchAlgo::RubberBand, PitchAlgo::Harmonic, PitchAlgo::ZeroPadded,
    ];
    pub fn label(self) -> &'static str {
        match self {
            PitchAlgo::Resample => "Resample / varispeed (length changes)",
            PitchAlgo::StretchResample => "Stretch + resample (pick stretch algo)",
            PitchAlgo::Psola => "PSOLA (voices, natural formants)",
            PitchAlgo::Spectral => "Spectral / phase vocoder (+formants)",
            PitchAlgo::FrequencyShift => "Frequency shift (inharmonic)",
            PitchAlgo::RubberBand => "Rubber Band (studio quality)",
            PitchAlgo::Harmonic => "Harmonic shift (pitched sounds, sharp harmonics)",
            PitchAlgo::ZeroPadded => "Zero-padded vocoder (smooth, keeps noise)",
        }
    }
    pub fn from_index(i: usize) -> Self {
        Self::ALL[i.min(Self::ALL.len() - 1)]
    }
    pub fn supports_varying(self) -> bool {
        !matches!(self, PitchAlgo::StretchResample)
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PitchParams {
    pub algo: PitchAlgo,
    pub interp: Interp,
    pub stretch: StretchParams,
    /// Spectral: keep the spectral envelope (formants) in place.
    pub preserve_formants: bool,
    /// Extra formant shift in semitones (Spectral & PSOLA).
    pub formant_shift: f32,
    pub fft_size: usize,
    /// Pitch detection used by PSOLA (and by FrequencyShift to convert ratios to Hz).
    pub detect: DetectSettings,
}

impl Default for PitchParams {
    fn default() -> Self {
        Self {
            algo: PitchAlgo::Spectral,
            interp: Interp::Sinc,
            stretch: StretchParams { algo: StretchAlgo::PhaseLocked, ..Default::default() },
            preserve_formants: false,
            formant_shift: 0.0,
            fft_size: 2048,
            detect: DetectSettings::default(),
        }
    }
}

/// Constant shift by `ratio` (2.0 = one octave up).
pub fn shift_constant(buf: &AudioBuf, ratio: f64, p: &PitchParams) -> AudioBuf {
    if (ratio - 1.0).abs() < 1e-9 && p.formant_shift == 0.0 {
        return buf.clone();
    }
    match p.algo {
        PitchAlgo::Resample => buf.map_channels(|_, c| resample_speed(c, ratio, p.interp)),
        PitchAlgo::StretchResample => {
            let st = stretch(buf, ratio, &p.stretch);
            let len = buf.len();
            let mut out = st.map_channels(|_, c| resample_speed(c, ratio, p.interp));
            out.resize(len);
            out
        }
        PitchAlgo::RubberBand => crate::dsp::rubberband::process(buf, 1.0, ratio, &rb_opts(p)),
        _ => shift_curve(buf, &|_| ratio, p),
    }
}

fn rb_opts(p: &PitchParams) -> crate::dsp::rubberband::RbOptions {
    let mut o = p.stretch.rb.clone();
    o.preserve_formants |= p.preserve_formants;
    if p.formant_shift != 0.0 {
        o.formant_scale = 2f64.powf(p.formant_shift as f64 / 12.0);
    }
    o
}

/// Time-varying shift; `ratio_at(sample_pos)` gives the frequency ratio at an input position.
pub fn shift_curve(buf: &AudioBuf, ratio_at: &dyn Fn(usize) -> f64, p: &PitchParams) -> AudioBuf {
    match p.algo {
        PitchAlgo::Resample => {
            let mono_len = buf.len();
            buf.map_channels(|_, c| {
                resample_varispeed(c, p.interp, mono_len * 64, |pos| ratio_at(pos as usize))
            })
        }
        PitchAlgo::StretchResample => {
            // Not truly time-varying: use the average ratio.
            let n = buf.len().max(1);
            let step = (n / 64).max(1);
            let samples: Vec<f64> = (0..n).step_by(step).map(|i| ratio_at(i).ln()).collect();
            let avg = (samples.iter().sum::<f64>() / samples.len() as f64).exp();
            shift_constant(buf, avg, p)
        }
        PitchAlgo::Psola => {
            let track = analyze(&buf.mono(), buf.sample_rate, &p.detect);
            psola(buf, &track, ratio_at, p.formant_shift)
        }
        PitchAlgo::Spectral => buf.map_channels(|_, c| {
            spectral_shift(c, p.fft_size, ratio_at, p.preserve_formants, p.formant_shift)
        }),
        PitchAlgo::RubberBand => crate::dsp::rubberband::pitch_curve(buf, ratio_at, &rb_opts(p)),
        PitchAlgo::Harmonic => buf.map_channels(|_, c| super::harmonic::harmonic_shift(c, buf.sample_rate, ratio_at, p.preserve_formants)),
        PitchAlgo::ZeroPadded => buf.map_channels(|_, c| super::harmonic::zeropad_shift(c, buf.sample_rate, ratio_at, p.preserve_formants)),
        PitchAlgo::FrequencyShift => {
            // convert ratio to Hz offset using detected fundamental
            let track = analyze(&buf.mono(), buf.sample_rate, &p.detect);
            let f0 = track.summary(super::pitch_detect::Summary::Median).unwrap_or(261.63) as f64;
            let sr = buf.sample_rate as f64;
            buf.map_channels(|_, c| {
                freq_shift(c, sr, &|i| {
                    let local = track.hz_at(i).map(|h| h as f64).unwrap_or(f0);
                    local * (ratio_at(i) - 1.0)
                })
            })
        }
    }
}

// ---------------------------------------------------------------------------
// PSOLA
// ---------------------------------------------------------------------------

fn psola(buf: &AudioBuf, track: &PitchTrack, ratio_at: &dyn Fn(usize) -> f64, formant_shift: f32) -> AudioBuf {
    let len = buf.len();
    let sr = buf.sample_rate as f32;
    let unvoiced_period = (sr * 0.008) as usize;
    let mono = buf.mono();
    let period_at = |pos: usize| -> (usize, bool) {
        match track.hz_at(pos) {
            Some(h) => ((sr / h).round().max(16.0) as usize, true),
            None => (unvoiced_period, false),
        }
    };
    // Analysis marks: step by local period, snap to local energy peak for voiced parts.
    let mut marks: Vec<(usize, usize, bool)> = Vec::new(); // (pos, period, voiced)
    let mut m = 0usize;
    while m < len {
        let (p, voiced) = period_at(m);
        let mut pos = m;
        if voiced && !marks.is_empty() {
            let lo = m.saturating_sub(p / 5);
            let hi = (m + p / 5).min(len - 1);
            let mut best = m;
            let mut bv = f32::MIN;
            for i in lo..=hi {
                if mono[i].abs() > bv {
                    bv = mono[i].abs();
                    best = i;
                }
            }
            pos = best.max(marks.last().unwrap().0 + p / 2);
        }
        marks.push((pos, p, voiced));
        m = pos + p;
    }
    if marks.is_empty() {
        return buf.clone();
    }
    // grain stretch factor for formant shifting
    let fratio = 2f64.powf(formant_shift as f64 / 12.0);
    let mut out = AudioBuf::new(buf.num_channels(), len + 4096, buf.sample_rate);
    let mut norm = vec![0.0f32; len + 4096];
    let mut t = 0.0f64;
    let mut mi = 0usize;
    while (t as usize) < len {
        let ti = t as usize;
        while mi + 1 < marks.len() && (marks[mi + 1].0 as f64 - t).abs() <= (marks[mi].0 as f64 - t).abs() {
            mi += 1;
        }
        let (mpos, p, voiced) = marks[mi];
        let r = if voiced { ratio_at(ti).max(0.05) } else { 1.0 };
        let out_p = (p as f64 / r).max(4.0);
        // grain of 2 periods centered on the mark
        let half = p as f64 * if voiced { 1.0 } else { 1.0 };
        let glen_out = (2.0 * half / if voiced { fratio } else { 1.0 }).max(8.0) as usize;
        for g in 0..glen_out {
            let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * g as f64 / glen_out as f64).cos();
            let src = mpos as f64 - half + g as f64 * (2.0 * half / glen_out as f64);
            let dst = ti as isize - (glen_out / 2) as isize + g as isize;
            if dst < 0 || dst as usize >= norm.len() {
                continue;
            }
            for (ci, ch) in buf.channels.iter().enumerate() {
                out.channels[ci][dst as usize] += read(ch, src, Interp::Linear, 1.0) * w as f32;
            }
            norm[dst as usize] += w as f32;
        }
        t += if voiced { out_p } else { p as f64 };
    }
    for c in &mut out.channels {
        for (s, w) in c.iter_mut().zip(&norm) {
            *s /= w.max(0.35);
        }
    }
    out.resize(len);
    out
}

// ---------------------------------------------------------------------------
// Spectral (bin-shifting phase vocoder) with formant preservation
// ---------------------------------------------------------------------------

/// Cepstral spectral envelope of a magnitude spectrum.
fn envelope(fft: &mut Fft, mag: &[f32], lifter: usize) -> Vec<f32> {
    let n = fft.n;
    let mut spec: Vec<C32> = mag.iter().map(|m| C32::new((m + 1e-9).ln(), 0.0)).collect();
    let mut ceps = vec![0.0; n];
    fft.inverse(&mut spec, &mut ceps);
    for (i, c) in ceps.iter_mut().enumerate() {
        let q = i.min(n - i);
        if q > lifter {
            *c = 0.0;
        }
    }
    let mut out = vec![C32::new(0.0, 0.0); fft.bins()];
    fft.forward(&ceps, &mut out);
    out.iter().map(|c| c.re.exp()).collect()
}

pub fn spectral_shift(
    x: &[f32],
    n: usize,
    ratio_at: &dyn Fn(usize) -> f64,
    preserve_formants: bool,
    formant_shift: f32,
) -> Vec<f32> {
    let n = n.next_power_of_two().max(512);
    let overlap = 4;
    let hop = n / overlap;
    let win = hann(n);
    let mut fft = Fft::new(n);
    let mut efft = Fft::new(n);
    let bins = fft.bins();
    let mut spec = vec![C32::new(0.0, 0.0); bins];
    let mut prev_phase = vec![0.0f32; bins];
    let mut syn_phase = vec![0.0f32; bins];
    let mut frame = vec![0.0f32; n];
    let mut ifr = vec![0.0f32; n];
    let len = x.len();
    let mut out = vec![0.0f32; len + 2 * n];
    let mut norm = vec![0.0f32; len + 2 * n];
    let fratio = 2f32.powf(formant_shift / 12.0);
    let omega = |b: usize| 2.0 * std::f32::consts::PI * b as f32 / n as f32;
    let lifter = (n / 64).max(20);
    let mut center: isize = 0;
    while center < (len + n / 2) as isize {
        let start = center - (n / 2) as isize;
        for i in 0..n {
            frame[i] = get(x, start + i as isize) * win[i];
        }
        fft.forward(&frame, &mut spec);
        let r = ratio_at(center.max(0) as usize).clamp(0.05, 20.0) as f32;
        let mag: Vec<f32> = spec.iter().map(|c| c.norm()).collect();
        let phase: Vec<f32> = spec.iter().map(|c| c.arg()).collect();
        let use_env = preserve_formants || formant_shift != 0.0;
        let env = if use_env { envelope(&mut efft, &mag, lifter) } else { Vec::new() };
        let mut new_mag = vec![0.0f32; bins];
        let mut new_freq = vec![0.0f32; bins];
        for b in 0..bins {
            let dp = phase[b] - prev_phase[b] - omega(b) * hop as f32;
            let true_bin = b as f32 + princarg(dp) * n as f32 / (2.0 * std::f32::consts::PI * hop as f32);
            let tb = (b as f32 * r).round() as usize;
            if tb < bins {
                let m = if use_env { mag[b] / env[b].max(1e-9) } else { mag[b] };
                if m > new_mag[tb] {
                    new_freq[tb] = true_bin * r;
                }
                new_mag[tb] += m;
            }
        }
        if use_env {
            // re-apply envelope (unshifted, or shifted by formant ratio)
            let keep_shift = if preserve_formants { 1.0 } else { r };
            for b in 0..bins {
                let src = b as f32 / (fratio * keep_shift);
                let i = src.floor() as usize;
                let e = if i + 1 < bins {
                    let f = src - i as f32;
                    env[i] * (1.0 - f) + env[i + 1] * f
                } else {
                    env[bins - 1] * 1e-3
                };
                new_mag[b] *= e;
            }
        }
        for b in 0..bins {
            syn_phase[b] += 2.0 * std::f32::consts::PI * new_freq[b] * hop as f32 / n as f32;
            spec[b] = C32::from_polar(new_mag[b], syn_phase[b]);
        }
        fft.inverse(&mut spec, &mut ifr);
        for i in 0..n {
            let j = start + i as isize;
            if j >= 0 && (j as usize) < out.len() {
                out[j as usize] += ifr[i] * win[i];
                norm[j as usize] += win[i] * win[i];
            }
        }
        prev_phase.copy_from_slice(&phase);
        center += hop as isize;
    }
    let maxn = norm.iter().cloned().fold(0.0f32, f32::max);
    for (s, w) in out.iter_mut().zip(&norm) {
        *s /= w.max(maxn * 0.1).max(1e-6);
    }
    out.truncate(len);
    out
}

// ---------------------------------------------------------------------------
// Frequency shifter (Hilbert / SSB)
// ---------------------------------------------------------------------------

/// Shift every frequency component by `hz_at(pos)` Hz (can be negative).
pub fn freq_shift(x: &[f32], sr: f64, hz_at: &dyn Fn(usize) -> f64) -> Vec<f32> {
    let analytic = hilbert(x);
    let mut ph = 0.0f64;
    let mut out = Vec::with_capacity(x.len());
    for (i, c) in analytic.iter().enumerate() {
        let (s, co) = (ph as f32).sin_cos();
        out.push(c.re * co - c.im * s);
        ph += 2.0 * std::f64::consts::PI * hz_at(i) / sr;
        if ph > 1e6 {
            ph = ph.rem_euclid(2.0 * std::f64::consts::PI);
        }
    }
    out
}

/// Analytic signal via one big FFT (fine for sample-length material).
pub fn hilbert(x: &[f32]) -> Vec<C32> {
    use rustfft::FftPlanner;
    let n = x.len().next_power_of_two().max(2);
    let mut p = FftPlanner::<f32>::new();
    let f = p.plan_fft_forward(n);
    let inv = p.plan_fft_inverse(n);
    let mut buf: Vec<rustfft::num_complex::Complex32> =
        (0..n).map(|i| rustfft::num_complex::Complex32::new(if i < x.len() { x[i] } else { 0.0 }, 0.0)).collect();
    f.process(&mut buf);
    for (i, c) in buf.iter_mut().enumerate() {
        if i == 0 || i == n / 2 {
        } else if i < n / 2 {
            *c *= 2.0;
        } else {
            *c = rustfft::num_complex::Complex32::new(0.0, 0.0);
        }
    }
    inv.process(&mut buf);
    let k = 1.0 / n as f32;
    buf.truncate(x.len());
    buf.into_iter().map(|c| C32::new(c.re * k, c.im * k)).collect()
}

fn get(x: &[f32], i: isize) -> f32 {
    if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::pitch_detect::{detect_hz, Summary};
    fn tone(hz: f32, sr: u32, secs: f32) -> Vec<f32> {
        (0..(sr as f32 * secs) as usize)
            .map(|i| {
                let p = 2.0 * std::f32::consts::PI * hz * i as f32 / sr as f32;
                0.5 * p.sin() + 0.25 * (2.0 * p).sin()
            })
            .collect()
    }
    #[test]
    fn shifts_land_on_target() {
        let sr = 44100;
        let b = AudioBuf::from_channels(vec![tone(200.0, sr, 1.0)], sr);
        let ratio = 261.63 / 200.0;
        for algo in PitchAlgo::ALL {
            if algo == PitchAlgo::FrequencyShift {
                continue; // inharmonic by design: fundamental moves, harmonics don't stay integer
            }
            let p = PitchParams { algo, ..Default::default() };
            let o = shift_constant(&b, ratio, &p);
            let hz = detect_hz(&o.channels[0][4096..o.len().saturating_sub(4096).max(8192)], sr, &DetectSettings::default(), Summary::Median).unwrap_or(0.0);
            let cents = 1200.0 * (hz as f64 / 261.63).log2();
            assert!(cents.abs() < 20.0, "{:?}: got {} Hz ({} cents)", algo, hz, cents);
        }
    }
}
