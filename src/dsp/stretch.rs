//! Time-stretching algorithms. `factor` = output length / input length (2.0 = twice as long).

use super::fft::{hann, princarg, Fft, C32};
use super::resample::{resample_to_len, Interp};
use crate::audio::AudioBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StretchAlgo {
    /// Tape-style: changes pitch together with speed.
    Resample,
    /// Plain overlap-add: grainy/robotic, very "YTP".
    Ola,
    /// Waveform-similarity OLA: clean on drums, speech, monophonic material.
    Wsola,
    /// Classic phase vocoder: smooth, phasey/"underwater" on large factors.
    PhaseVocoder,
    /// Phase vocoder with identity phase-locking (Laroche-Dolson): less phasiness.
    PhaseLocked,
    /// Phase-locked PV that resets phases on transients: keeps drum hits punchy.
    PvTransient,
    /// PaulStretch: extreme smearing, ambient pads from anything.
    PaulStretch,
    /// Granular: overlapping randomized grains.
    Granular,
    /// Rubber Band Library (R3 finer / R2 faster engines). Pro quality.
    RubberBand,
    /// Pitch-synchronous OLA: two-period grains at the sound's own period, so pitched sounds
    /// keep their pitch and timbre exactly.
    Psola,
    // (saved by name, and by index in effects: only append)
    /// Fixed cycles repeated or skipped: the sound of early hardware samplers.
    Cyclic,
    /// Hits keep their speed and move; the tone between them is stretched.
    HitsTone,
    /// A phase vocoder with long frames for lows and short ones for highs.
    MultiRes,
    /// Cut at the hits: each piece keeps its speed, gaps are filled from its tail.
    Slices,
    /// Voice: the WORLD vocoder (pitch, throat and breath stretched apart).
    VoiceWorld,
    /// Voice: grains that follow the voice's changing pitch.
    VoiceGrains,
    /// Voice: the vowels stretch, consonants keep nearly their length.
    VoiceSpeech,
    /// Signalsmith Stretch: smooth, best near the own length.
    Signalsmith,
    /// Bungee: quick, steady on long stretches.
    Bungee,
}

impl StretchAlgo {
    pub const ALL: [StretchAlgo; 19] = [
        StretchAlgo::Resample, StretchAlgo::Ola, StretchAlgo::Wsola, StretchAlgo::PhaseVocoder,
        StretchAlgo::PhaseLocked, StretchAlgo::PvTransient, StretchAlgo::PaulStretch, StretchAlgo::Granular,
        StretchAlgo::RubberBand, StretchAlgo::Psola, StretchAlgo::Cyclic, StretchAlgo::HitsTone, StretchAlgo::MultiRes,
        StretchAlgo::Slices, StretchAlgo::VoiceWorld, StretchAlgo::VoiceGrains, StretchAlgo::VoiceSpeech,
        StretchAlgo::Signalsmith, StretchAlgo::Bungee,
    ];
    pub fn label(self) -> &'static str {
        match self {
            StretchAlgo::Resample => "Resample / varispeed (tape, changes pitch)",
            StretchAlgo::Ola => "OLA (grainy, robotic)",
            StretchAlgo::Wsola => "WSOLA (drums, speech, mono)",
            StretchAlgo::PhaseVocoder => "Phase vocoder (classic)",
            StretchAlgo::PhaseLocked => "Phase vocoder, phase-locked (cleaner)",
            StretchAlgo::PvTransient => "Phase vocoder + transient keep (punchy)",
            StretchAlgo::PaulStretch => "PaulStretch (extreme / ambient)",
            StretchAlgo::Granular => "Granular",
            StretchAlgo::RubberBand => "Rubber Band (studio quality)",
            StretchAlgo::Psola => "TD-PSOLA (pitched sounds, exact timbre)",
            StretchAlgo::Cyclic => "Cyclic (old hardware sampler)",
            StretchAlgo::HitsTone => "Hits + tone (drums stay sharp)",
            StretchAlgo::MultiRes => "Multi-resolution vocoder (full mixes)",
            StretchAlgo::Slices => "Slices (cut at the hits)",
            StretchAlgo::VoiceWorld => "Voice: WORLD vocoder",
            StretchAlgo::VoiceGrains => "Voice: grains that follow the pitch",
            StretchAlgo::VoiceSpeech => "Voice: keep consonants short",
            StretchAlgo::Signalsmith => "Signalsmith (smooth, small changes)",
            StretchAlgo::Bungee => "Bungee (quick, anything)",
        }
    }
    pub fn from_index(i: usize) -> Self {
        Self::ALL[i.min(Self::ALL.len() - 1)]
    }
}

#[derive(PartialEq, Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct StretchParams {
    pub algo: StretchAlgo,
    /// FFT size for spectral algorithms (power of two).
    pub fft_size: usize,
    /// Overlap factor (hop = size / overlap).
    pub overlap: usize,
    /// Window / grain length in ms for time-domain algorithms (OLA, WSOLA, granular).
    pub window_ms: f32,
    /// Granular: random position jitter 0..1. WSOLA: search tolerance 0..1.
    pub jitter: f32,
    /// Transient detection sensitivity 0..1 (PvTransient).
    pub transient: f32,
    pub interp: Interp,
    pub seed: u64,
    pub rb: crate::dsp::rubberband::RbOptions,
}

impl Default for StretchParams {
    fn default() -> Self {
        Self {
            algo: StretchAlgo::PhaseLocked,
            fft_size: 4096,
            overlap: 4,
            window_ms: 40.0,
            jitter: 0.3,
            transient: 0.5,
            interp: Interp::Sinc,
            seed: 1,
            rb: Default::default(),
        }
    }
}

pub fn stretch(buf: &AudioBuf, factor: f64, p: &StretchParams) -> AudioBuf {
    let factor = factor.clamp(0.01, 1000.0);
    let out_len = ((buf.len() as f64) * factor).round().max(1.0) as usize;
    if buf.is_empty() {
        return buf.clone();
    }
    if (factor - 1.0).abs() < 1e-9 && p.algo != StretchAlgo::PaulStretch {
        return buf.clone();
    }
    let sr = buf.sample_rate as f32;
    let mut out = match p.algo {
        StretchAlgo::Resample => buf.map_channels(|_, c| resample_to_len(c, out_len, p.interp)),
        StretchAlgo::Ola | StretchAlgo::Wsola => {
            let n = ((p.window_ms / 1000.0 * sr) as usize).max(64);
            let search = if p.algo == StretchAlgo::Wsola { ((n as f32 / 2.0) * p.jitter.clamp(0.05, 1.0)) as usize } else { 0 };
            wsola_map(buf, &|t| t as f64 / factor, n, search, out_len)
        }
        StretchAlgo::PhaseVocoder | StretchAlgo::PhaseLocked | StretchAlgo::PvTransient => {
            let mode = match p.algo {
                StretchAlgo::PhaseVocoder => PvMode::Plain,
                StretchAlgo::PhaseLocked => PvMode::Locked,
                _ => PvMode::Transient(p.transient),
            };
            buf.map_channels(|_, c| phase_vocoder(c, factor, p.fft_size, p.overlap.max(2), mode, out_len))
        }
        StretchAlgo::PaulStretch => {
            let n = p.fft_size.max(1024);
            let mut rng = Rng(p.seed);
            buf.map_channels(|_, c| paulstretch(c, factor, n, out_len, &mut rng))
        }
        StretchAlgo::Granular => {
            let g = ((p.window_ms / 1000.0 * sr) as usize).max(32);
            granular(buf, factor, g, p.overlap.max(2), p.jitter, out_len, p.seed)
        }
        StretchAlgo::RubberBand => crate::dsp::rubberband::process(buf, factor, 1.0, &p.rb),
        StretchAlgo::Signalsmith => crate::dsp::signalsmith::process(buf, factor, &|_| 1.0, Default::default()),
        StretchAlgo::Bungee => crate::dsp::bungee::process(buf, factor, &|_| 1.0),
        StretchAlgo::Psola => {
            let st = super::pitch_detect::DetectSettings { min_hz: 40.0, max_hz: 2000.0, ..Default::default() };
            let hz = super::pitch_detect::analyze(&buf.mono(), buf.sample_rate, &st).summary(super::pitch_detect::Summary::Median);
            let period = hz.map(|h| sr / h).unwrap_or(sr * 0.01).max(16.0);
            buf.map_channels(|_, c| td_psola(c, factor, period, out_len))
        }
        StretchAlgo::Cyclic => super::elastic::cyclic(buf, factor, (p.window_ms / 1000.0 * sr) as usize, out_len),
        StretchAlgo::HitsTone => super::elastic::hits_tone(buf, factor, p.fft_size, p.transient, out_len),
        StretchAlgo::MultiRes => super::elastic::multi_resolution(buf, factor, p.fft_size, p.transient, out_len),
        StretchAlgo::Slices => super::elastic::slices(buf, factor, &super::elastic::onsets(&buf.mono(), buf.sample_rate, p.transient), out_len),
        StretchAlgo::VoiceWorld => {
            let s = super::voice::Shape { formant: 0.0, breath: 1.0, harmonics: false };
            super::voice::world(buf, factor, &|_| 1.0, s).unwrap_or_else(|| super::voice::plain_stretch(buf, factor, out_len))
        }
        StretchAlgo::VoiceGrains => super::pitch::psola_stretch(buf, factor),
        StretchAlgo::VoiceSpeech => {
            let n = ((p.window_ms / 1000.0 * sr) as usize).max(64);
            super::voice::keep_consonants(buf, factor, n, n / 2, out_len)
        }
    };
    out.resize(out_len);
    out
}

/// Time-domain PSOLA stretch: Hann grains two periods long, taken every `period / factor`
/// input samples and laid down every `period` output samples.
fn td_psola(x: &[f32], factor: f64, period: f32, out_len: usize) -> Vec<f32> {
    let p = period as f64;
    let half = p.round() as isize;
    let glen = (2 * half) as usize;
    let win = hann(glen);
    let mut out = vec![0.0f32; out_len + glen];
    let mut norm = vec![0.0f32; out_len + glen];
    let mut k = 0usize;
    loop {
        let t_out = k as f64 * p;
        if t_out as usize >= out_len + half as usize {
            break;
        }
        // (whole periods from where it goes, so that the waves of all grains line up: between
        // them the pitch would move with the length)
        let t_in = ((t_out / factor / p).round() * p).round() as isize;
        for (g, w) in win.iter().enumerate() {
            let src = t_in - half + g as isize;
            let dst = t_out.round() as isize - half + g as isize;
            if dst < 0 || dst as usize >= out.len() {
                continue;
            }
            let v = if src >= 0 && (src as usize) < x.len() { x[src as usize] } else { 0.0 };
            out[dst as usize] += v * w;
            norm[dst as usize] += w;
        }
        k += 1;
    }
    out.truncate(out_len);
    out.iter().zip(&norm).map(|(o, n)| if *n > 1e-3 { o / n } else { *o }).collect()
}

pub struct Rng(pub u64);
impl Rng {
    pub fn next_f32(&mut self) -> f32 {
        // xorshift64*
        let mut x = self.0.max(1);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        ((x.wrapping_mul(0x2545F4914F6CDD1D) >> 40) as f32) / (1u64 << 24) as f32
    }
    /// uniform in -1..1
    pub fn bi(&mut self) -> f32 {
        self.next_f32() * 2.0 - 1.0
    }
}

fn get(x: &[f32], i: isize) -> f32 {
    if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] }
}

/// OLA/WSOLA, shared alignment over all channels (keeps stereo image intact); `at` gives the
/// input position of an output position.
pub(super) fn wsola_map(buf: &AudioBuf, at: &dyn Fn(usize) -> f64, n: usize, search: usize, out_len: usize) -> AudioBuf {
    let hs = n / 2;
    let win = hann(n);
    let mono = buf.mono();
    let mut out = AudioBuf::new(buf.num_channels(), out_len + n, buf.sample_rate);
    let mut norm = vec![0.0f32; out_len + n];
    let mut prev_in: isize = 0;
    let mut k = 0usize;
    loop {
        let out_pos = k * hs;
        if out_pos >= out_len {
            break;
        }
        let nominal = at(out_pos) as isize;
        let mut best = nominal;
        if search > 0 && k > 0 {
            // natural continuation of previous grain
            let natural = prev_in + hs as isize;
            let cmp_len = n / 2;
            let mut best_score = f32::MIN;
            let step = if search > 256 { 2 } else { 1 };
            let mut d = -(search as isize);
            while d <= search as isize {
                let cand = nominal + d;
                let mut s = 0.0f32;
                let mut e = 1e-9f32;
                for i in (0..cmp_len as isize).step_by(2) {
                    let a = get(&mono, natural + i);
                    let b = get(&mono, cand + i);
                    s += a * b;
                    e += b * b;
                }
                let score = s / e.sqrt();
                if score > best_score {
                    best_score = score;
                    best = cand;
                }
                d += step;
            }
        }
        for (ci, ch) in buf.channels.iter().enumerate() {
            let o = &mut out.channels[ci];
            for i in 0..n {
                o[out_pos + i] += get(ch, best + i as isize) * win[i];
            }
        }
        for i in 0..n {
            norm[out_pos + i] += win[i];
        }
        prev_in = best;
        k += 1;
    }
    for c in &mut out.channels {
        for (s, w) in c.iter_mut().zip(&norm) {
            if *w > 1e-3 {
                *s /= w;
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
pub(super) enum PvMode {
    Plain,
    Locked,
    Transient(f32),
}

pub(super) fn phase_vocoder(x: &[f32], factor: f64, n: usize, overlap: usize, mode: PvMode, out_len: usize) -> Vec<f32> {
    let n = n.next_power_of_two().max(256);
    let hs = n / overlap;
    let win = hann(n);
    let mut fft = Fft::new(n);
    let bins = fft.bins();
    let mut spec = vec![C32::new(0.0, 0.0); bins];
    let mut prev_phase = vec![0.0f32; bins];
    let mut syn_phase = vec![0.0f32; bins];
    let mut prev_mag = vec![0.0f32; bins];
    let mut frame = vec![0.0f32; n];
    let mut ifr = vec![0.0f32; n];
    let mut out = vec![0.0f32; out_len + 2 * n];
    let mut norm = vec![0.0f32; out_len + 2 * n];
    let mut prev_start: Option<isize> = None;
    let mut flux_avg = 0.0f32;
    let mut k = 0usize;
    let omega: Vec<f32> = (0..bins).map(|b| 2.0 * std::f32::consts::PI * b as f32 / n as f32).collect();
    loop {
        let out_center = k * hs;
        if out_center > out_len + n / 2 {
            break;
        }
        let in_center = (out_center as f64 / factor).round() as isize;
        let start = in_center - (n / 2) as isize;
        for i in 0..n {
            frame[i] = get(x, start + i as isize) * win[i];
        }
        fft.forward(&frame, &mut spec);
        let mag: Vec<f32> = spec.iter().map(|c| c.norm()).collect();
        let phase: Vec<f32> = spec.iter().map(|c| c.arg()).collect();

        let mut reset = prev_start.is_none();
        if let PvMode::Transient(sens) = mode {
            // spectral flux (positive differences) vs running average
            let flux: f32 = mag.iter().zip(&prev_mag).map(|(m, p)| (m - p).max(0.0)).sum::<f32>()
                / (mag.iter().sum::<f32>() + 1e-6);
            let thr = 1.0 + (1.0 - sens.clamp(0.0, 1.0)) * 4.0;
            if flux_avg > 0.0 && flux > flux_avg * thr && flux > 0.05 {
                reset = true;
            }
            flux_avg = 0.9 * flux_avg + 0.1 * flux;
        }

        if reset {
            syn_phase.copy_from_slice(&phase);
        } else {
            let dt = (start - prev_start.unwrap()) as f32;
            let mut inst = vec![0.0f32; bins];
            for b in 0..bins {
                inst[b] = if dt.abs() < 0.5 {
                    omega[b]
                } else {
                    omega[b] + princarg(phase[b] - prev_phase[b] - omega[b] * dt) / dt
                };
            }
            match mode {
                PvMode::Plain => {
                    for b in 0..bins {
                        syn_phase[b] += inst[b] * hs as f32;
                    }
                }
                PvMode::Locked | PvMode::Transient(_) => {
                    // find peaks, advance their phase, lock neighbouring bins to them
                    let mut peaks = Vec::new();
                    for b in 2..bins - 2 {
                        if mag[b] > mag[b - 1] && mag[b] >= mag[b + 1] && mag[b] > mag[b - 2] && mag[b] >= mag[b + 2] {
                            peaks.push(b);
                        }
                    }
                    if peaks.is_empty() {
                        for b in 0..bins {
                            syn_phase[b] += inst[b] * hs as f32;
                        }
                    } else {
                        let mut new_phase = vec![0.0f32; bins];
                        for &p in &peaks {
                            new_phase[p] = syn_phase[p] + inst[p] * hs as f32;
                        }
                        // region of influence: midpoint between peaks
                        let mut pi = 0;
                        for b in 0..bins {
                            while pi + 1 < peaks.len() && (b as isize - peaks[pi + 1] as isize).abs() < (b as isize - peaks[pi] as isize).abs() {
                                pi += 1;
                            }
                            let p = peaks[pi];
                            if b != p {
                                new_phase[b] = new_phase[p] + phase[b] - phase[p];
                            }
                        }
                        syn_phase.copy_from_slice(&new_phase);
                    }
                }
            }
        }
        for b in 0..bins {
            spec[b] = C32::from_polar(mag[b], syn_phase[b]);
        }
        fft.inverse(&mut spec, &mut ifr);
        let o0 = out_center as isize - (n / 2) as isize;
        for i in 0..n {
            let j = o0 + i as isize;
            if j >= 0 && (j as usize) < out.len() {
                out[j as usize] += ifr[i] * win[i];
                norm[j as usize] += win[i] * win[i];
            }
        }
        prev_phase.copy_from_slice(&phase);
        prev_mag.copy_from_slice(&mag);
        prev_start = Some(start);
        k += 1;
    }
    let maxn = norm.iter().cloned().fold(0.0f32, f32::max);
    for (s, w) in out.iter_mut().zip(&norm) {
        *s /= w.max(maxn * 0.1).max(1e-6);
    }
    out.truncate(out_len);
    out
}

fn paulstretch(x: &[f32], factor: f64, n: usize, out_len: usize, rng: &mut Rng) -> Vec<f32> {
    let n = n.next_power_of_two();
    let hs = n / 4;
    let win = hann(n);
    let mut fft = Fft::new(n);
    let bins = fft.bins();
    let mut spec = vec![C32::new(0.0, 0.0); bins];
    let mut frame = vec![0.0f32; n];
    let mut ifr = vec![0.0f32; n];
    let mut out = vec![0.0f32; out_len + 2 * n];
    let mut norm = vec![0.0f32; out_len + 2 * n];
    let mut k = 0usize;
    loop {
        let oc = k * hs;
        if oc > out_len + n / 2 {
            break;
        }
        let ic = (oc as f64 / factor) as isize;
        for i in 0..n {
            frame[i] = get(x, ic - (n / 2) as isize + i as isize) * win[i];
        }
        fft.forward(&frame, &mut spec);
        for c in spec.iter_mut() {
            let m = c.norm();
            *c = C32::from_polar(m, rng.next_f32() * 2.0 * std::f32::consts::PI);
        }
        fft.inverse(&mut spec, &mut ifr);
        let o0 = oc as isize - (n / 2) as isize;
        for i in 0..n {
            let j = o0 + i as isize;
            if j >= 0 && (j as usize) < out.len() {
                out[j as usize] += ifr[i] * win[i];
                norm[j as usize] += win[i] * win[i];
            }
        }
        k += 1;
    }
    let maxn = norm.iter().cloned().fold(0.0f32, f32::max);
    for (s, w) in out.iter_mut().zip(&norm) {
        *s /= w.max(maxn * 0.1).max(1e-6);
    }
    out.truncate(out_len);
    out
}

fn granular(buf: &AudioBuf, factor: f64, g: usize, density: usize, jitter: f32, out_len: usize, seed: u64) -> AudioBuf {
    let hop = (g / density).max(1);
    let win = hann(g);
    let mut rng = Rng(seed);
    let mut out = AudioBuf::new(buf.num_channels(), out_len + g, buf.sample_rate);
    let mut norm = vec![0.0f32; out_len + g];
    let mut t = 0usize;
    while t < out_len {
        let center = t as f64 / factor;
        let j = rng.bi() * jitter * g as f32;
        let src = (center + j as f64) as isize - (g / 2) as isize;
        for (ci, ch) in buf.channels.iter().enumerate() {
            let o = &mut out.channels[ci];
            for i in 0..g {
                o[t + i] += get(ch, src + i as isize) * win[i];
            }
        }
        for i in 0..g {
            norm[t + i] += win[i];
        }
        t += hop;
    }
    for c in &mut out.channels {
        for (s, w) in c.iter_mut().zip(&norm) {
            if *w > 1e-3 {
                *s /= w;
            }
        }
    }
    // remove the half-grain latency so the start lines up
    let shift = g / 2;
    for c in &mut out.channels {
        c.drain(0..shift.min(c.len()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lengths() {
        let x: Vec<f32> = (0..22050).map(|i| (i as f32 * 0.03).sin() * 0.5).collect();
        let b = AudioBuf::from_channels(vec![x.clone(), x], 44100);
        for algo in StretchAlgo::ALL {
            let p = StretchParams { algo, ..Default::default() };
            for f in [0.5, 1.5, 3.0] {
                let o = stretch(&b, f, &p);
                assert_eq!(o.len(), (22050.0 * f) as usize, "{:?}", algo);
                assert!(o.peak() > 0.1 && o.peak() < 2.0, "{:?} f={} peak={}", algo, f, o.peak());
            }
        }
    }
}

#[cfg(test)]
mod psola_tests {
    use super::*;

    /// Longer or shorter, a tone keeps its pitch and its level.
    #[test]
    fn td_psola_keeps_the_pitch() {
        let sr = 44100;
        for hz in [110.0f64, 220.0, 523.25] {
            let x: Vec<f32> = (0..sr * 2).map(|i| { let p = i as f64 * hz / sr as f64 * std::f64::consts::TAU; (p.sin() * 0.4 + (2.0 * p).sin() * 0.1) as f32 }).collect();
            let b = AudioBuf::from_channels(vec![x], sr as u32);
            for factor in [0.6, 1.3, 1.5, 2.0, 3.7] {
                let o = stretch(&b, factor, &StretchParams { algo: StretchAlgo::Psola, ..Default::default() });
                assert_eq!(o.len(), (b.len() as f64 * factor).round() as usize);
                let y = &o.channels[0][o.len() / 5..o.len() * 4 / 5];
                let up: Vec<usize> = (1..y.len()).filter(|&i| y[i - 1] <= 0.0 && y[i] > 0.0).collect();
                let got = (up.len() - 1) as f64 / (up[up.len() - 1] - up[0]) as f64 * sr as f64;
                let cents = 1200.0 * (got / hz).log2();
                assert!(cents.abs() < 6.0, "{hz} Hz, {factor} times as long: {cents:.1} cents off");
                let rms = (y.iter().map(|v| v * v).sum::<f32>() / y.len() as f32).sqrt();
                assert!((rms - 0.2915).abs() < 0.02, "{hz} Hz, {factor} times as long: level {rms}");
            }
        }
    }
}
