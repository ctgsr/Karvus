//! How a sampler plays its notes: stretching the sample to a length, glide between notes,
//! unison, small random differences, and envelopes for pitch and filter. Plain settings and
//! the maths behind them, shared by the audio engine and the video.

use crate::dsp::stretch::{StretchAlgo, StretchParams};
use serde::{Deserialize, Serialize};

fn sane(v: f64, lo: f64, hi: f64, or: f64) -> f64 {
    if v.is_finite() { v.clamp(lo, hi) } else { or }
}

// ------------------------------------------------------------------ stretch

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StretchMode {
    #[default]
    Off,
    /// `amount` times as long.
    Amount,
    /// `beats` long at the song's tempo.
    Beats,
    /// As long as each note.
    Note,
}

impl StretchMode {
    pub const ALL: [StretchMode; 4] = [StretchMode::Off, StretchMode::Amount, StretchMode::Beats, StretchMode::Note];
    pub fn label(self) -> &'static str {
        match self {
            StretchMode::Off => "Off",
            StretchMode::Amount => "By amount",
            StretchMode::Beats => "To beats",
            StretchMode::Note => "Fit the note",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            StretchMode::Off => "The sample keeps its own length",
            StretchMode::Amount => "Longer or shorter by a percentage",
            StretchMode::Beats => "The region (or the note's syllable) lasts a number of beats and follows the tempo",
            StretchMode::Note => "The region (or the note's syllable) lasts as long as each note. A new length takes a moment the first time",
        }
    }
}

/// Stretching the sample without changing its pitch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SampleStretch {
    pub mode: StretchMode,
    pub amount: f64,
    pub beats: f64,
    pub engine: StretchParams,
}

impl Default for SampleStretch {
    fn default() -> Self {
        Self { mode: StretchMode::Off, amount: 1.0, beats: 4.0, engine: StretchParams { algo: StretchAlgo::RubberBand, ..Default::default() } }
    }
}

/// Factors a sample can be stretched by.
pub const MIN_STRETCH: f64 = 0.05;
pub const MAX_STRETCH: f64 = 32.0;
/// No stretch makes a sound longer than this (seconds), unless it already is.
const LONGEST: f64 = 240.0;

/// `f` as the renders are kept by: steps of 1 / 10000 (0 = not stretched).
pub fn stretch_step(f: f64) -> u32 {
    (f * 10_000.0).round() as u32
}

impl SampleStretch {
    /// The factor of `By amount` (part of preparing the sample).
    pub fn fixed(&self) -> Option<f64> {
        (self.mode == StretchMode::Amount).then(|| sane(self.amount, MIN_STRETCH, MAX_STRETCH, 1.0)).filter(|f| (f - 1.0).abs() > 1e-6)
    }
    /// Each note may need its own length.
    pub fn per_note(&self) -> bool {
        matches!(self.mode, StretchMode::Beats | StretchMode::Note)
    }
    /// How many times longer the sound is made for a note `note` seconds long (0: not known)
    /// that plays `part` seconds of a sample `whole` seconds long. None: as it is.
    pub fn factor(&self, note: f64, spb: f64, part: f64, whole: f64) -> Option<f64> {
        let want = match self.mode {
            StretchMode::Beats => sane(self.beats, 0.01, 1024.0, 4.0) * spb,
            // (the engine passes lengths on in milliseconds)
            StretchMode::Note => (note * 1000.0).round() / 1000.0,
            _ => return None,
        };
        if !(want > 0.0 && part > 1e-6) {
            return None;
        }
        let most = (LONGEST / whole.max(1e-6)).clamp(1.0, MAX_STRETCH);
        Some((want / part).clamp(MIN_STRETCH, most))
    }
}

// ------------------------------------------------------------------ glide

/// Which notes glide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlideMode {
    #[default]
    Off,
    /// From the last note, however long ago.
    Always,
    /// From a note that still sounds, its release too.
    Sounding,
    /// Only while another key is held: overlapping notes.
    Overlap,
    /// A project from before there was a choice (`SamplerSettings::sync_interp` decides).
    Old,
}

impl GlideMode {
    pub const ALL: [GlideMode; 4] = [GlideMode::Off, GlideMode::Always, GlideMode::Sounding, GlideMode::Overlap];
    pub fn label(self) -> &'static str {
        match self {
            GlideMode::Off => "Off",
            GlideMode::Always => "Always",
            GlideMode::Sounding | GlideMode::Old => "While sounding",
            GlideMode::Overlap => "Overlapping notes",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            GlideMode::Off => "Notes start at their own pitch",
            GlideMode::Always => "Every note starts from the last note's pitch",
            GlideMode::Sounding | GlideMode::Old => "Notes glide while the last one can still be heard",
            GlideMode::Overlap => "Only notes that begin before the last one ends",
        }
    }
    /// What files without the setting get.
    pub fn old() -> Self {
        GlideMode::Old
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlideShape {
    /// Fast at first, then slower and slower; the time is how fast it settles.
    #[default]
    Smooth,
    /// Even in semitones, always the same time.
    EvenTime,
    /// Even in semitones; the time is for one octave, so far notes take longer.
    EvenSpeed,
}

impl GlideShape {
    pub const ALL: [GlideShape; 3] = [GlideShape::Smooth, GlideShape::EvenTime, GlideShape::EvenSpeed];
    pub fn label(self) -> &'static str {
        match self {
            GlideShape::Smooth => "Smooth",
            GlideShape::EvenTime => "Same time",
            GlideShape::EvenSpeed => "Same speed",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            GlideShape::Smooth => "Starts fast and settles gently",
            GlideShape::EvenTime => "A straight line that always takes the glide time",
            GlideShape::EvenSpeed => "The glide time is for an octave: near notes arrive sooner",
        }
    }
}

// ------------------------------------------------------------------ envelopes

/// An ADSR that moves the pitch (semitones) or the filter (octaves) by `amount`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModEnv {
    pub on: bool,
    pub amount: f64,
    pub attack_ms: f64,
    pub decay_ms: f64,
    pub sustain: f64,
    pub release_ms: f64,
}

impl Default for ModEnv {
    fn default() -> Self {
        Self { on: false, amount: 12.0, attack_ms: 0.0, decay_ms: 120.0, sustain: 0.0, release_ms: 80.0 }
    }
}

impl ModEnv {
    /// Level (0..1) `t` seconds into the note, while the key is held.
    fn held(&self, t: f64) -> f64 {
        let (a, d, s) = (self.attack_ms.max(0.0) * 1e-3, self.decay_ms.max(0.0) * 1e-3, self.sustain.clamp(0.0, 1.0));
        if t < a {
            t / a
        } else if t < a + d {
            // falls fast, then slower, as ears expect of a pitch or a filter
            let x = 1.0 - (t - a) / d;
            s + (1.0 - s) * x * x
        } else {
            s
        }
    }
    /// Level `t` seconds into a note let go at `off`.
    pub fn at(&self, t: f64, off: Option<f64>) -> f64 {
        let v = match off {
            Some(o) if t > o => {
                let r = self.release_ms.max(0.0) * 1e-3;
                let left = if r > 0.0 { (1.0 - (t - o) / r).max(0.0) } else { 0.0 };
                self.held(o) * left
            }
            _ => self.held(t),
        };
        if v.is_finite() { v } else { 0.0 }
    }
}

// ------------------------------------------------------------------ unison and chance

pub const MAX_UNISON: usize = 8;

/// Copies of each note, slightly out of tune and spread over the stereo field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unison {
    /// 1 = off.
    pub voices: usize,
    /// Between the lowest and the highest copy.
    pub detune_cents: f64,
    pub width: f64,
}

impl Default for Unison {
    fn default() -> Self {
        Self { voices: 1, detune_cents: 20.0, width: 0.7 }
    }
}

impl Unison {
    pub fn count(&self) -> usize {
        self.voices.clamp(1, MAX_UNISON)
    }
    /// (cents, pan -1..1) of copy `i`.
    pub fn copy(&self, i: usize, detune: f64) -> (f64, f64) {
        let n = self.count();
        if n < 2 {
            return (0.0, 0.0);
        }
        let x = i as f64 / (n - 1) as f64 * 2.0 - 1.0;
        // neighbours in pitch sit on opposite sides
        let side = if i % 2 == 0 { x } else { -x };
        (x * detune * 0.5, (side * self.width).clamp(-1.0, 1.0))
    }
}

/// Small differences between notes, so repeats don't sound copied.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chance {
    /// Up to this much sharp or flat.
    pub pitch_cents: f64,
    /// Up to this much later into the sample.
    pub start_ms: f64,
    /// Up to this much quieter.
    pub volume_db: f64,
    /// Up to this far left or right (0..1).
    pub pan: f64,
}

/// What `Chance` makes of one note.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Roll {
    pub cents: f64,
    pub start: f64,
    pub db: f64,
    pub pan: f64,
}

impl Chance {
    /// The same `n`th note always gets the same roll, so renders repeat.
    pub fn roll(&self, n: u64, key: u8) -> Roll {
        let mut x = (n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((key as u64) << 32) ^ 0x1234_5678_9ABC_DEF1).max(1);
        let mut next = || {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
        };
        let r = [next(), next(), next(), next()];
        Roll {
            cents: (r[0] * 2.0 - 1.0) * sane(self.pitch_cents, 0.0, 1200.0, 0.0),
            start: r[1] * sane(self.start_ms, 0.0, 1000.0, 0.0) * 1e-3,
            db: -r[2] * sane(self.volume_db, 0.0, 60.0, 0.0),
            pan: (r[3] * 2.0 - 1.0) * sane(self.pan, 0.0, 1.0, 0.0),
        }
    }
}

// ------------------------------------------------------------------ channels

/// Which of the sample's channels play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Channels {
    #[default]
    Stereo,
    Mono,
    Left,
    Right,
    /// Left and right exchanged.
    Swap,
    /// What differs between them: often takes the voice out of a song.
    Sides,
}

impl Channels {
    pub const ALL: [Channels; 6] = [Channels::Stereo, Channels::Mono, Channels::Left, Channels::Right, Channels::Swap, Channels::Sides];
    pub fn label(self) -> &'static str {
        match self {
            Channels::Stereo => "Stereo",
            Channels::Mono => "Mono",
            Channels::Left => "Left only",
            Channels::Right => "Right only",
            Channels::Swap => "Swapped",
            Channels::Sides => "Sides only",
        }
    }
    pub fn apply(self, b: &mut crate::audio::AudioBuf) {
        if b.channels.len() < 2 || self == Channels::Stereo {
            return;
        }
        let mix = |b: &crate::audio::AudioBuf, g: f32| -> Vec<f32> { b.channels[0].iter().zip(&b.channels[1]).map(|(l, r)| 0.5 * (l + g * r)).collect() };
        match self {
            Channels::Stereo => {}
            Channels::Mono => b.channels = vec![mix(b, 1.0)],
            Channels::Sides => b.channels = vec![mix(b, -1.0)],
            Channels::Left => b.channels.truncate(1),
            Channels::Right => {
                b.channels.swap(0, 1);
                b.channels.truncate(1);
            }
            Channels::Swap => b.channels.swap(0, 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretch_factors() {
        let mut s = SampleStretch::default();
        assert_eq!(s.factor(1.0, 0.5, 1.0, 1.0), None);
        s.mode = StretchMode::Note;
        assert_eq!(s.factor(3.0, 0.5, 1.5, 3.0), Some(2.0));
        assert_eq!(s.factor(0.0, 0.5, 1.5, 3.0), None, "played live: no length known");
        s.mode = StretchMode::Beats;
        assert_eq!(s.factor(0.0, 0.5, 1.0, 1.0), Some(2.0));
        // wild values stay in bounds
        for (a, b) in [(f64::NAN, f64::INFINITY), (-1e9, 1e300), (1e300, -4.0)] {
            let w = SampleStretch { mode: StretchMode::Beats, amount: a, beats: b, ..Default::default() };
            let f = w.factor(1.0, 0.5, 1.0, 100.0).unwrap();
            assert!((MIN_STRETCH..=2.4).contains(&f), "{f}");
            let f = SampleStretch { mode: StretchMode::Amount, ..w }.fixed().unwrap_or(1.0);
            assert!((MIN_STRETCH..=MAX_STRETCH).contains(&f));
        }
    }

    #[test]
    fn mod_envelope() {
        let e = ModEnv { on: true, amount: 1.0, attack_ms: 100.0, decay_ms: 100.0, sustain: 0.5, release_ms: 100.0 };
        assert_eq!((e.at(0.0, None), e.at(0.1, None), e.at(0.3, None)), (0.0, 1.0, 0.5));
        assert!((e.at(0.35, Some(0.3)) - 0.25).abs() < 1e-9);
        assert_eq!(e.at(0.5, Some(0.3)), 0.0);
    }

    #[test]
    fn unison_and_chance() {
        let u = Unison { voices: 3, detune_cents: 20.0, width: 1.0 };
        assert_eq!([0, 1, 2].map(|i| u.copy(i, 20.0)), [(-10.0, -1.0), (0.0, -0.0), (10.0, 1.0)]);
        let c = Chance { pitch_cents: 10.0, start_ms: 5.0, volume_db: 3.0, pan: 0.2 };
        assert_eq!(c.roll(4, 60), c.roll(4, 60));
        assert_ne!(c.roll(4, 60), c.roll(5, 60));
        for n in 0..200 {
            let r = c.roll(n, 60);
            assert!(r.cents.abs() <= 10.0 && (0.0..=0.005).contains(&r.start) && (-3.0..=0.0).contains(&r.db) && r.pan.abs() <= 0.2);
        }
        assert_eq!(Chance::default().roll(9, 1), Roll { cents: 0.0, start: 0.0, db: -0.0, pan: 0.0 });
    }
}
