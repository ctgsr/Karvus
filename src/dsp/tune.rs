//! Sample tuning: detect pitch, pick a target (fixed note like C5, nearest note, scale...),
//! then shift statically or flatten the contour (autotune-style) using any pitch algorithm.

use super::notes::{hz_to_midi, midi_to_hz, OctaveConvention, Scale};
use super::pitch::{shift_constant, shift_curve, PitchParams};
use super::pitch_detect::{analyze, DetectSettings, PitchTrack, Summary};
use crate::audio::AudioBuf;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    /// A specific MIDI note (e.g. 60 = FL "C5" / scientific "C4").
    Note(i32),
    /// Nearest note of a scale (chromatic = nearest semitone).
    NearestInScale(Scale, i32),
    /// Arbitrary frequency.
    Hz(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OctaveMode {
    /// Go to exactly the chosen note/octave.
    Exact,
    /// Same pitch class as target, octave closest to the source (smallest shift).
    Closest,
    /// Closest, but never shift up.
    ClosestBelow,
    /// Closest, but never shift down.
    ClosestAbove,
}

impl OctaveMode {
    pub const ALL: [OctaveMode; 4] =
        [OctaveMode::Exact, OctaveMode::Closest, OctaveMode::ClosestBelow, OctaveMode::ClosestAbove];
    pub fn label(self) -> &'static str {
        match self {
            OctaveMode::Exact => "Exact octave",
            OctaveMode::Closest => "Closest octave (smallest shift)",
            OctaveMode::ClosestBelow => "Closest octave, only shift down",
            OctaveMode::ClosestAbove => "Closest octave, only shift up",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Correction {
    /// One constant ratio for the whole sample (keeps vibrato/slides, like FL's pitch knob).
    Static,
    /// Per-frame correction toward the target (autotune / flatten).
    Flatten,
    /// Don't touch audio: just write the detected root note into the file.
    RootNoteOnly,
    /// Resynthesis with the WORLD vocoder at the target pitch (`TuneSettings::vocoder`).
    Vocoder,
}

#[derive(Clone, Debug)]
pub struct TuneSettings {
    pub a4: f64,
    pub convention: OctaveConvention,
    pub target: Target,
    pub octave_mode: OctaveMode,
    /// Extra fine offset applied to the target, in cents.
    pub cents_offset: f64,
    pub detect: DetectSettings,
    pub summary: Summary,
    /// Overrides detection when set.
    pub manual_source_hz: Option<f64>,
    pub correction: Correction,
    /// Flatten: 0 = no change, 1 = fully on target.
    pub strength: f64,
    /// Flatten: smoothing time of the correction (0 = instant/robotic "T-Pain").
    pub retune_ms: f64,
    /// Flatten: how much of the natural vibrato/wobble to keep (0..1).
    pub keep_vibrato: f64,
    pub pitch: PitchParams,
    /// Vocoder correction: engine, voicing, formants, breathiness. Its soft retune uses
    /// `strength`, `retune_ms` and `keep_vibrato`.
    pub vocoder: crate::dsp::world::Settings,
    /// Time stretch after tuning (1 = off).
    pub stretch: f64,
    pub stretch_params: crate::dsp::stretch::StretchParams,
    /// Low cut, cleanliness, harmonic limiter, normalize: run last.
    pub cleanup: crate::dsp::clean::Cleanup,
}

impl Default for TuneSettings {
    fn default() -> Self {
        Self {
            a4: 440.0,
            convention: OctaveConvention::FlStudio,
            target: Target::Note(60),
            octave_mode: OctaveMode::Exact,
            cents_offset: 0.0,
            detect: DetectSettings::default(),
            summary: Summary::Median,
            manual_source_hz: None,
            correction: Correction::Static,
            strength: 1.0,
            retune_ms: 30.0,
            keep_vibrato: 0.0,
            pitch: PitchParams::default(),
            vocoder: Default::default(),
            stretch: 1.0,
            stretch_params: crate::dsp::stretch::StretchParams { algo: crate::dsp::stretch::StretchAlgo::Wsola, ..Default::default() },
            cleanup: Default::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TuneAnalysis {
    pub track: PitchTrack,
    pub source_hz: Option<f64>,
    pub target_hz: Option<f64>,
    /// Constant ratio used for Static mode.
    pub ratio: f64,
    pub sample_rate: u32,
}

impl TuneAnalysis {
    pub fn shift_semitones(&self) -> f64 {
        12.0 * self.ratio.log2()
    }
}

impl TuneSettings {
    /// Target frequency for a given source frequency.
    pub fn target_for(&self, src_hz: f64) -> f64 {
        let src_midi = hz_to_midi(src_hz, self.a4);
        let mut t = match self.target {
            Target::Note(m) => m as f64,
            Target::NearestInScale(scale, root) => scale.snap(src_midi, root),
            Target::Hz(h) => hz_to_midi(h, self.a4),
        };
        if matches!(self.target, Target::Note(_) | Target::Hz(_)) {
            let d = src_midi - t;
            match self.octave_mode {
                OctaveMode::Exact => {}
                OctaveMode::Closest => t += 12.0 * (d / 12.0).round(),
                OctaveMode::ClosestBelow => t += 12.0 * (d / 12.0).floor(),
                OctaveMode::ClosestAbove => t += 12.0 * (d / 12.0).ceil(),
            }
        }
        midi_to_hz(t + self.cents_offset / 100.0, self.a4)
    }

    pub fn analyze(&self, buf: &AudioBuf) -> TuneAnalysis {
        let track = analyze(&buf.mono(), buf.sample_rate, &self.detect);
        let source = self.manual_source_hz.or_else(|| track.summary(self.summary).map(|h| h as f64));
        let target = source.map(|s| self.target_for(s));
        let ratio = match (source, target) {
            (Some(s), Some(t)) if s > 0.0 => t / s,
            _ => 1.0,
        };
        TuneAnalysis { track, source_hz: source, target_hz: target, ratio, sample_rate: buf.sample_rate }
    }

    /// Per-frame frequency ratios (one per pitch-track frame) for Flatten mode.
    pub fn flatten_curve(&self, a: &TuneAnalysis) -> Vec<f64> {
        let frames = &a.track.frames;
        let hop_ms = a.track.hop as f64 * 1000.0 / a.sample_rate.max(1) as f64;
        // log2 pitch per frame, gaps filled by neighbouring voiced values
        let mut lp: Vec<Option<f64>> = frames.iter().map(|f| f.hz.map(|h| (h as f64).log2())).collect();
        // manual source: offset whole contour so its median sits at the manual value
        if let (Some(man), Some(det)) = (self.manual_source_hz, a.track.summary(self.summary)) {
            let off = man.log2() - (det as f64).log2();
            for v in lp.iter_mut().flatten() {
                *v += off;
            }
        }
        // trend = smoothed contour (≈150 ms) to separate vibrato
        let trend = smooth_opt(&lp, (150.0 / hop_ms).max(1.0));
        let mut log_ratio: Vec<f64> = Vec::with_capacity(frames.len());
        let static_lr = a.ratio.log2();
        for i in 0..frames.len() {
            match (lp[i], trend[i]) {
                (Some(p), Some(tr)) => {
                    let vib = p - tr;
                    let basis = if self.keep_vibrato > 0.0 { tr } else { p };
                    let tgt = self.target_for(2f64.powf(basis)).log2();
                    let desired = tgt + vib * self.keep_vibrato;
                    let full = desired - p;
                    log_ratio.push(static_lr + (full - static_lr) * self.strength);
                }
                _ => log_ratio.push(f64::NAN),
            }
        }
        // fill unvoiced with nearest voiced correction (or static ratio)
        fill_nan(&mut log_ratio, static_lr);
        // retune speed: zero-phase one-pole smoothing
        let tau = (self.retune_ms / hop_ms).max(0.0);
        if tau > 0.0 {
            let a1 = (-1.0 / tau).exp();
            let mut y = log_ratio[0];
            for v in log_ratio.iter_mut() {
                y = a1 * y + (1.0 - a1) * *v;
                *v = y;
            }
            let mut y = *log_ratio.last().unwrap_or(&0.0);
            for v in log_ratio.iter_mut().rev() {
                y = a1 * y + (1.0 - a1) * *v;
                *v = y;
            }
        }
        log_ratio.into_iter().map(|l| 2f64.powf(l)).collect()
    }

    /// Apply tuning to `buf`. Returns the new buffer and the MIDI root note that should be
    /// written to the file's smpl chunk.
    /// Then time stretch and clean-up.
    pub fn apply(&self, buf: &AudioBuf, a: &TuneAnalysis) -> (AudioBuf, Option<(u8, f32)>) {
        let (mut out, root) = self.apply_pitch(buf, a);
        if self.correction == Correction::RootNoteOnly {
            return (out, root);
        }
        if (self.stretch - 1.0).abs() > 1e-6 {
            out = crate::dsp::stretch::stretch(&out, self.stretch, &self.stretch_params);
        }
        (self.cleanup.apply(&out), root)
    }

    fn apply_pitch(&self, buf: &AudioBuf, a: &TuneAnalysis) -> (AudioBuf, Option<(u8, f32)>) {
        let root_after = |hz: f64| {
            let m = hz_to_midi(hz, self.a4);
            let n = m.round();
            Some((n.clamp(0.0, 127.0) as u8, ((m - n) * 100.0) as f32))
        };
        match self.correction {
            Correction::RootNoteOnly => {
                let r = a.source_hz.and_then(root_after);
                (buf.clone(), r)
            }
            Correction::Static => {
                let out = shift_constant(buf, a.ratio, &self.pitch);
                (out, a.target_hz.and_then(root_after))
            }
            Correction::Vocoder => {
                let Some(t) = a.target_hz else { return (buf.clone(), None) };
                let mut v = self.vocoder.clone();
                v.amount = self.strength;
                v.retune_ms = self.retune_ms;
                v.vibrato = self.keep_vibrato;
                let out = super::memo::map(buf, |c| crate::dsp::world::tune(c, buf.sample_rate, t, &v).audio);
                (out, root_after(t))
            }
            Correction::Flatten => {
                let curve = self.flatten_curve(a);
                if curve.is_empty() {
                    return (buf.clone(), None);
                }
                let first = a.track.frames.first().map(|f| f.pos).unwrap_or(0);
                let hop = a.track.hop.max(1);
                let f = |pos: usize| -> f64 {
                    let x = (pos as f64 - first as f64) / hop as f64;
                    let i = x.floor().max(0.0) as usize;
                    if i + 1 >= curve.len() {
                        return *curve.last().unwrap();
                    }
                    let fr = x - i as f64;
                    curve[i] * (1.0 - fr) + curve[i + 1] * fr
                };
                let out = shift_curve(buf, &f, &self.pitch);
                (out, a.target_hz.and_then(root_after))
            }
        }
    }
}

fn smooth_opt(v: &[Option<f64>], radius: f64) -> Vec<Option<f64>> {
    let r = radius.round() as isize;
    (0..v.len() as isize)
        .map(|i| {
            v[i as usize]?;
            let (mut s, mut n) = (0.0, 0.0);
            for j in (i - r).max(0)..=(i + r).min(v.len() as isize - 1) {
                if let Some(x) = v[j as usize] {
                    s += x;
                    n += 1.0;
                }
            }
            Some(s / n)
        })
        .collect()
}

fn fill_nan(v: &mut [f64], default: f64) {
    let mut last = None;
    for x in v.iter_mut() {
        if x.is_nan() {
            if let Some(l) = last {
                *x = l;
            }
        } else {
            last = Some(*x);
        }
    }
    let mut next = None;
    for x in v.iter_mut().rev() {
        if x.is_nan() {
            *x = next.unwrap_or(default);
        } else {
            next = Some(*x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn target_octaves() {
        let mut s = TuneSettings::default();
        s.target = Target::Note(60);
        assert!((s.target_for(300.0) - 261.6256).abs() < 0.01);
        s.octave_mode = OctaveMode::Closest;
        assert!((s.target_for(500.0) - 523.2511).abs() < 0.01);
        s.target = Target::NearestInScale(Scale::Chromatic, 0);
        assert!((s.target_for(445.0) - 440.0).abs() < 0.01);
    }
}
