//! Pitch-shifting algorithms. Every algorithm accepts a *ratio curve* (frequency ratio as a
//! function of input sample position) so the same code serves constant transposition and
//! autotune-style per-frame correction.

use super::fft::{hann, princarg, Fft, C32};
use super::pitch_detect::{analyze_kept, DetectSettings, PitchTrack};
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
    // (saved by name, and by index in effects: only append)
    /// Voice: the WORLD vocoder, natural formants, breath control.
    VoiceWorld,
    /// Voice: harmonics and breath made anew.
    VoiceHarmonics,
    /// Voice: the buzz moved through the same throat (linear prediction).
    VoiceFilter,
    /// Voice: Rubber Band on what has a pitch, consonants left as they are.
    VoiceClear,
    /// Voice, pitched while it plays: grains.
    LiveGrains,
    /// Voice, pitched while it plays: source + filter.
    LiveFilter,
    /// Signalsmith Stretch: smooth, with formants.
    Signalsmith,
    /// Bungee: quick.
    Bungee,
}

impl PitchAlgo {
    pub const ALL: [PitchAlgo; 16] = [
        PitchAlgo::Resample, PitchAlgo::StretchResample, PitchAlgo::Psola, PitchAlgo::Spectral,
        PitchAlgo::FrequencyShift, PitchAlgo::RubberBand, PitchAlgo::Harmonic, PitchAlgo::ZeroPadded,
        PitchAlgo::VoiceWorld, PitchAlgo::VoiceHarmonics, PitchAlgo::VoiceFilter, PitchAlgo::VoiceClear,
        PitchAlgo::LiveGrains, PitchAlgo::LiveFilter, PitchAlgo::Signalsmith, PitchAlgo::Bungee,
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
            PitchAlgo::VoiceWorld => "Voice: WORLD vocoder (natural formants)",
            PitchAlgo::VoiceHarmonics => "Voice: harmonics + breath",
            PitchAlgo::VoiceFilter => "Voice: source + filter (LPC)",
            PitchAlgo::VoiceClear => "Voice: keep consonants (Rubber Band)",
            PitchAlgo::LiveGrains => "Live voice: grains",
            PitchAlgo::LiveFilter => "Live voice: source + filter",
            PitchAlgo::Signalsmith => "Signalsmith (smooth, +formants)",
            PitchAlgo::Bungee => "Bungee (quick, anything)",
        }
    }
    pub fn from_index(i: usize) -> Self {
        Self::ALL[i.min(Self::ALL.len() - 1)]
    }
    /// Pitched while it plays, without rendering keys.
    pub fn live(self) -> Option<super::live::Engine> {
        match self {
            PitchAlgo::LiveGrains => Some(super::live::Engine::Grains),
            PitchAlgo::LiveFilter => Some(super::live::Engine::Filter),
            _ => None,
        }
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
    /// Voice engines: breath kept (0 none, 1 as it was, 2 twice).
    #[serde(default = "one")]
    pub breath: f32,
}

fn one() -> f32 {
    1.0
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
            breath: 1.0,
        }
    }
}

impl PitchParams {
    /// The sound changes even at its own pitch.
    pub fn reshapes(&self) -> bool {
        matches!(self.algo, PitchAlgo::VoiceWorld | PitchAlgo::VoiceHarmonics) && (self.breath - 1.0).abs() > 1e-6
    }
}

/// Constant shift by `ratio` (2.0 = one octave up).
pub fn shift_constant(buf: &AudioBuf, ratio: f64, p: &PitchParams) -> AudioBuf {
    if (ratio - 1.0).abs() < 1e-9 && p.formant_shift == 0.0 && !p.reshapes() {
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
        PitchAlgo::VoiceClear => {
            let o = crate::dsp::rubberband::RbOptions { preserve_formants: true, ..rb_opts(p) };
            super::voice::only_voiced(buf, crate::dsp::rubberband::process(buf, 1.0, ratio, &o))
        }
        _ => shift_curve(buf, &|_| ratio, p),
    }
}

pub fn rb_opts(p: &PitchParams) -> crate::dsp::rubberband::RbOptions {
    let mut o = p.stretch.rb.clone();
    o.preserve_formants |= p.preserve_formants;
    if p.formant_shift != 0.0 {
        o.formant_scale = 2f64.powf(p.formant_shift as f64 / 12.0);
    }
    o
}

/// What Signalsmith does with the formants.
pub fn formants(p: &PitchParams) -> crate::dsp::signalsmith::Formants {
    crate::dsp::signalsmith::Formants { keep: p.preserve_formants || p.formant_shift != 0.0, by: 2f32.powf(p.formant_shift / 12.0) }
}

/// Time-varying shift; `ratio_at(sample_pos)` gives the frequency ratio at an input position.
pub fn shift_curve(buf: &AudioBuf, ratio_at: &(dyn Fn(usize) -> f64 + Sync), p: &PitchParams) -> AudioBuf {
    match p.algo {
        PitchAlgo::LiveGrains => super::live::shift(buf, super::live::Engine::Grains, ratio_at, p.formant_shift),
        PitchAlgo::LiveFilter => super::live::shift(buf, super::live::Engine::Filter, ratio_at, p.formant_shift),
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
            let track = analyze_kept(&buf.mono(), buf.sample_rate, &p.detect);
            psola(buf, &track, ratio_at, p.formant_shift, 1.0)
        }
        PitchAlgo::Spectral => super::memo::map(buf, |c| {
            spectral_shift(c, p.fft_size, ratio_at, p.preserve_formants, p.formant_shift)
        }),
        PitchAlgo::Signalsmith => crate::dsp::signalsmith::process(buf, 1.0, ratio_at, formants(p)),
        PitchAlgo::Bungee => crate::dsp::bungee::process(buf, 1.0, ratio_at),
        PitchAlgo::RubberBand => crate::dsp::rubberband::pitch_curve(buf, ratio_at, &rb_opts(p)),
        PitchAlgo::Harmonic => super::memo::map(buf, |c| super::harmonic::harmonic_shift(c, buf.sample_rate, ratio_at, p.preserve_formants)),
        PitchAlgo::ZeroPadded => super::memo::map(buf, |c| super::harmonic::zeropad_shift(c, buf.sample_rate, ratio_at, p.preserve_formants)),
        PitchAlgo::VoiceWorld | PitchAlgo::VoiceHarmonics => {
            let s = super::voice::Shape { formant: p.formant_shift, breath: p.breath, harmonics: p.algo == PitchAlgo::VoiceHarmonics };
            // (no voice in it: a plain shift that keeps the formants)
            super::voice::world(buf, 1.0, ratio_at, s).unwrap_or_else(|| super::memo::map(buf, |c| spectral_shift(c, p.fft_size, ratio_at, true, p.formant_shift)))
        }
        PitchAlgo::VoiceFilter => super::memo::map(buf, |c| super::voice::source_filter(c, buf.sample_rate, ratio_at, p.formant_shift)),
        PitchAlgo::VoiceClear => {
            let o = crate::dsp::rubberband::RbOptions { preserve_formants: true, ..rb_opts(p) };
            super::voice::only_voiced(buf, crate::dsp::rubberband::pitch_curve(buf, ratio_at, &o))
        }
        PitchAlgo::FrequencyShift => {
            // convert ratio to Hz offset using detected fundamental
            let track = analyze_kept(&buf.mono(), buf.sample_rate, &p.detect);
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

/// A stretch by pitch-synchronous grains that follow the voice's own pitch.
pub(super) fn psola_stretch(buf: &AudioBuf, factor: f64) -> AudioBuf {
    psola_both(buf, factor, 1.0)
}

/// The same with a shift by `ratio` at once.
pub fn psola_both(buf: &AudioBuf, factor: f64, ratio: f64) -> AudioBuf {
    let st = DetectSettings { min_hz: 50.0, max_hz: 1200.0, ..Default::default() };
    psola(buf, &analyze_kept(&buf.mono(), buf.sample_rate, &st), &|_| ratio, 0.0, factor)
}

/// `factor` times as long, at `ratio_at` (input position) times the pitch.
fn psola(buf: &AudioBuf, track: &PitchTrack, ratio_at: &(dyn Fn(usize) -> f64 + Sync), formant_shift: f32, factor: f64) -> AudioBuf {
    let len = buf.len();
    let out_len = if factor == 1.0 { len } else { (len as f64 * factor).round().max(1.0) as usize };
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
    let mut out = AudioBuf::new(buf.num_channels(), out_len + 4096, buf.sample_rate);
    let mut norm = vec![0.0f32; out_len + 4096];
    let mut t = 0.0f64;
    let mut mi = 0usize;
    // times the same grain was used before (noise repeated as it is would buzz)
    let mut again = 0usize;
    while (t as usize) < out_len {
        let ti = t as usize;
        let from = t / factor;
        while mi + 1 < marks.len() && (marks[mi + 1].0 as f64 - from).abs() <= (marks[mi].0 as f64 - from).abs() {
            mi += 1;
            again = 0;
        }
        let (mpos, p, voiced) = marks[mi];
        let r = if voiced { ratio_at((from as usize).min(len.max(1) - 1)).max(0.05) } else { 1.0 };
        let out_p = (p as f64 / r).max(4.0);
        // grain of 2 periods centered on the mark
        let half = p as f64 * if voiced { 1.0 } else { 1.0 };
        let glen_out = (2.0 * half / if voiced { fratio } else { 1.0 }).max(8.0) as usize;
        for g in 0..glen_out {
            let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * g as f64 / glen_out as f64).cos();
            let along = g as f64 * (2.0 * half / glen_out as f64);
            let src = if !voiced && again % 2 == 1 { mpos as f64 + half - along } else { mpos as f64 - half + along };
            let dst = ti as isize - (glen_out / 2) as isize + g as isize;
            if dst < 0 || dst as usize >= norm.len() {
                continue;
            }
            for (ci, ch) in buf.channels.iter().enumerate() {
                out.channels[ci][dst as usize] += read(ch, src, Interp::Linear, 1.0) * w as f32;
            }
            norm[dst as usize] += w as f32;
        }
        again += 1;
        t += if voiced { out_p } else { p as f64 };
    }
    for c in &mut out.channels {
        for (s, w) in c.iter_mut().zip(&norm) {
            *s /= w.max(0.35);
        }
    }
    out.resize(out_len);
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
    ratio_at: &(dyn Fn(usize) -> f64 + Sync),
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
        let mag: Vec<f32> = spec.iter().map(super::fft::size).collect();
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
pub fn freq_shift(x: &[f32], sr: f64, hz_at: &(dyn Fn(usize) -> f64 + Sync)) -> Vec<f32> {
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
    /// Silence, noise, stereo and scraps of sound go through every engine: finite, not louder
    /// than sound can be, and as long as they should be.
    #[test]
    fn odd_inputs() {
        use crate::dsp::stretch::{stretch, StretchAlgo, StretchParams};
        let mut rng = crate::dsp::stretch::Rng(3);
        let noise: Vec<f32> = (0..20000).map(|_| rng.bi() * 0.3).collect();
        let bufs = [
            AudioBuf::from_channels(vec![vec![0.0; 9000]], 44100),
            AudioBuf::from_channels(vec![noise.clone(), noise.iter().rev().copied().collect()], 48000),
            AudioBuf::from_channels(vec![noise[..10].to_vec()], 44100),
            AudioBuf::from_channels(vec![noise[..1500].to_vec()], 22050),
            AudioBuf::from_channels(vec![vec![0.5]], 44100),
        ];
        let ok = |b: &AudioBuf| b.channels.iter().flatten().all(|v| v.is_finite() && v.abs() < 8.0);
        for (i, b) in bufs.iter().enumerate() {
            for algo in PitchAlgo::ALL {
                for r in [0.03, 0.5, 1.0, 1.7, 12.0] {
                    let o = shift_constant(b, r, &PitchParams { algo, formant_shift: 3.0, breath: 2.0, ..Default::default() });
                    assert!(ok(&o), "{algo:?} {r} on {i}");
                    assert!(algo == PitchAlgo::Resample || o.len() == b.len(), "{algo:?} {r} on {i}: {}", o.len());
                }
            }
            for algo in StretchAlgo::ALL {
                for f in [0.05, 0.6, 7.0] {
                    let o = stretch(b, f, &StretchParams { algo, ..Default::default() });
                    assert!(ok(&o), "{algo:?} {f} on {i}");
                }
            }
        }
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
