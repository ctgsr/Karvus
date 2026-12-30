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

// ------------------------------------------------------------------ warp

/// The most frequency modulation (index).
pub const MOST_FM: f64 = 12.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarpShape {
    #[default]
    Warm,
    Clip,
    Fold,
    Crush,
}

impl WarpShape {
    pub const ALL: [WarpShape; 4] = [WarpShape::Warm, WarpShape::Clip, WarpShape::Fold, WarpShape::Crush];
    pub fn label(self) -> &'static str {
        match self {
            WarpShape::Warm => "Warm",
            WarpShape::Clip => "Clip",
            WarpShape::Fold => "Fold",
            WarpShape::Crush => "Crush",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            WarpShape::Warm => "Rounds the peaks off",
            WarpShape::Clip => "Cuts the peaks off: hard and buzzy",
            WarpShape::Fold => "Folds the peaks back: metallic, moves with the level",
            WarpShape::Crush => "Fewer and fewer steps, like an old sampler",
        }
    }
}

/// What a modulator's wave looks like.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModWave {
    #[default]
    Sine,
    Triangle,
    Saw,
    Square,
}

/// What rounds off a jump of 1 at the start of a wave, `by` waves a sample.
#[inline]
fn blep(ph: f64, by: f64) -> f64 {
    if by <= 0.0 || by >= 0.5 {
        0.0
    } else if ph < by {
        let t = 1.0 - ph / by;
        -0.5 * t * t
    } else if ph > 1.0 - by {
        let t = 1.0 - (1.0 - ph) / by;
        0.5 * t * t
    } else {
        0.0
    }
}

impl ModWave {
    pub const ALL: [ModWave; 4] = [ModWave::Sine, ModWave::Triangle, ModWave::Saw, ModWave::Square];
    pub fn label(self) -> &'static str {
        match self {
            ModWave::Sine => "Sine",
            ModWave::Triangle => "Triangle",
            ModWave::Saw => "Saw",
            ModWave::Square => "Square",
        }
    }
    /// The wave at `ph` (0..1), -1..1, when it moves on `by` waves a sample.
    #[inline]
    pub fn at(self, ph: f64, by: f64) -> f64 {
        match self {
            ModWave::Sine => (std::f64::consts::TAU * ph).sin(),
            ModWave::Triangle => 1.0 - 4.0 * ((ph + 0.25).fract() - 0.5).abs(),
            ModWave::Saw => {
                let q = (ph + 0.5).fract();
                2.0 * q - 1.0 - 2.0 * blep(q, by)
            }
            ModWave::Square => (if ph < 0.5 { 1.0 } else { -1.0 }) + 2.0 * blep(ph, by) - 2.0 * blep((ph + 0.5).fract(), by),
        }
    }
    /// What makes it as loud as a level of 1.
    pub fn level(self) -> f32 {
        match self {
            ModWave::Sine => std::f32::consts::SQRT_2,
            ModWave::Triangle | ModWave::Saw => 1.732_050_8,
            ModWave::Square => 1.0,
        }
    }
}

/// The fastest a synced sample runs, times the note.
pub const MOST_SYNC: f64 = 16.0;

/// How each wave of a note reads its sample: the note leads, the sample follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaveShape {
    #[default]
    Sync,
    Reverse,
    Bend,
    Squeeze,
    Mirror,
    Stairs,
}

/// The places a voice reads at for one output sample, in waves from where it is, and how much
/// of each.
#[derive(Clone, Copy, Debug)]
pub struct Taps {
    n: usize,
    at: [f64; 3],
    much: [f32; 3],
}

impl Default for Taps {
    fn default() -> Self {
        Self::PLAIN
    }
}

impl Taps {
    /// The sample as it is.
    pub const PLAIN: Taps = Taps { n: 1, at: [0.0; 3], much: [1.0, 0.0, 0.0] };
    fn one(at: f64) -> Taps {
        Taps { at: [at, 0.0, 0.0], ..Self::PLAIN }
    }
    /// `at`, with `k` of `other` in its place.
    fn two(at: f64, other: f64, k: f64) -> Taps {
        if k <= 0.0 { Self::one(at) } else { Taps { n: 2, at: [at, other, 0.0], much: [1.0 - k as f32, k as f32, 0.0] } }
    }
    pub fn is_plain(&self) -> bool {
        self.n == 1 && self.at[0] == 0.0
    }
    /// Everything it reads, added up.
    #[inline]
    pub fn sum(&self, mut read: impl FnMut(f64) -> [f32; 2]) -> [f32; 2] {
        if self.is_plain() {
            return read(0.0);
        }
        let mut out = [0.0; 2];
        for (at, k) in self.at.iter().zip(self.much).take(self.n) {
            let x = read(*at);
            out = [out[0] + x[0] * k, out[1] + x[1] * k];
        }
        out
    }
}

/// Where a voice is in the waves of its note.
#[derive(Clone, Copy, Debug)]
pub struct Lead {
    /// In this wave, 0..1, and how far one output sample moves on.
    pub at: f64,
    pub by: f64,
    /// Waves so far.
    pub count: u32,
    /// Each wave starts at the same place of the sample (the oscillator).
    pub pulses: bool,
}

impl WaveShape {
    pub const ALL: [WaveShape; 6] = [WaveShape::Sync, WaveShape::Reverse, WaveShape::Bend, WaveShape::Squeeze, WaveShape::Mirror, WaveShape::Stairs];
    pub fn label(self) -> &'static str {
        match self {
            WaveShape::Sync => "Sync",
            WaveShape::Reverse => "Reversing sync",
            WaveShape::Bend => "Bend",
            WaveShape::Squeeze => "Squeeze",
            WaveShape::Mirror => "Mirror",
            WaveShape::Stairs => "Stairs",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            WaveShape::Sync => "Oscillator sync (hard): the sample runs faster and starts again with every wave of the note. Sweep the amount for the classic tearing sound",
            WaveShape::Reverse => "Oscillator sync (soft): the sample turns round with every wave instead of starting again. Hollow, at most amounts with an octave below",
            WaveShape::Bend => "Leans each wave to one side: brighter and thinner",
            WaveShape::Squeeze => "Squeezes each wave together and rests until the next, like the width of a pulse",
            WaveShape::Mirror => "Plays each wave forwards, then backwards",
            WaveShape::Stairs => "Holds each wave in fewer and fewer steps: gritty, but in tune",
        }
    }
    /// Has it jumps that `soft` can round?
    pub fn jumps(self) -> bool {
        matches!(self, WaveShape::Sync | WaveShape::Stairs)
    }

    /// Where to read, and how fast that moves (times the sample's own speed). `much` and `soft`: 0..1.
    pub fn taps(self, much: f64, soft: f64, l: Lead) -> (Taps, f64) {
        let (a, w) = (sane(much, 0.0, 1.0, 0.0), sane(l.at, 0.0, 1.0, 0.0));
        if a <= 0.0 {
            return (Taps::PLAIN, 1.0);
        }
        let soft = sane(soft, 0.0, 1.0, 0.0);
        // (shapes that are something else from the start come in over the first few percent)
        let dry = (1.0 - a * 20.0).max(0.0);
        // (how far the next wave starts from the start of this one)
        let next = if l.pulses { 0.0 } else { 1.0 };
        let turn = |m: f64, up: f64, down: f64| if w < m { up } else { down };
        match self {
            WaveShape::Sync => {
                let r = MOST_SYNC.powf(a);
                let main = (r - 1.0) * w;
                let over = 0.5 * soft;
                if over > 2.0 * l.by {
                    // the next wave comes in while this one ends
                    let u = ((w - 1.0 + over) / over).clamp(0.0, 1.0);
                    return (Taps::two(main, next - w + r * (w - 1.0), u * u * (3.0 - 2.0 * u)), r);
                }
                // the jump from the end of one wave to the start of the next
                let k = if l.pulses || (w < l.by && l.count == 0) { 0.0 } else { blep(w, l.by) } as f32;
                if k == 0.0 {
                    return (Taps::one(main), r);
                }
                let start = if k < 0.0 { -w } else { 1.0 - w };
                (Taps { n: 3, at: [main, start, start - 1.0 + r], much: [1.0, k, -k] }, r)
            }
            WaveShape::Reverse => {
                let r = MOST_SYNC.powf(a);
                let at = if l.count % 2 == 0 { (r - 1.0) * w } else { r * (1.0 - w) - w - next };
                (Taps::two(at, 0.0, dry), r)
            }
            WaveShape::Bend => {
                let m = 0.5 - 0.45 * a;
                (Taps::one(turn(m, 0.5 * w / m, 0.5 + 0.5 * (w - m) / (1.0 - m)) - w), turn(m, 0.5 / m, 0.5 / (1.0 - m)))
            }
            WaveShape::Squeeze => {
                let m = 1.0 - 0.95 * a;
                (Taps::one((w / m).min(1.0) - w), 1.0 / m)
            }
            WaveShape::Mirror => {
                let m = 1.0 - 0.5 * a;
                (Taps::two(turn(m, w / m, (1.0 - w) / (1.0 - m)) - w, 0.0, dry), turn(m, 1.0 / m, 1.0 / (1.0 - m)))
            }
            WaveShape::Stairs => {
                let n = 2f64.powf(7.0 - 6.0 * a);
                let (step, part) = ((w * n).floor(), (w * n).fract());
                let u = if soft > 0.0 { ((part - 1.0 + soft) / soft).clamp(0.0, 1.0) } else { 0.0 };
                (Taps::two(((step + u * u * (3.0 - 2.0 * u)) / n).min(1.0) - w, 0.0, dry), 1.0)
            }
        }
    }
}

/// Changes to every note by itself, before the notes of a chord come together. The modulators
/// follow each note's pitch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteWarp {
    /// Frequency modulation (index, 0..`MOST_FM`) by `fm_wave` at `fm_ratio` times the note.
    pub fm: f64,
    pub fm_ratio: f64,
    pub fm_wave: ModWave,
    /// It falls away over each note in this time (0: it stays).
    pub fm_decay_ms: f64,
    /// Ring modulation (0..1, dry to wet) by `ring_wave` at `ring_ratio` times the note.
    pub ring: f64,
    pub ring_ratio: f64,
    pub ring_wave: ModWave,
    /// Distortion, 0..1.
    pub drive: f64,
    pub shape: WarpShape,
    /// How each wave reads the sample, how much of that (0: not at all) and how round its jumps
    /// are, 0..1. It falls away over each note in this time (0: it stays).
    pub wave: WaveShape,
    pub wave_amount: f64,
    pub wave_soft: f64,
    pub wave_decay_ms: f64,
}

impl Default for NoteWarp {
    fn default() -> Self {
        Self {
            fm: 0.0,
            fm_ratio: 1.0,
            fm_wave: ModWave::Sine,
            fm_decay_ms: 0.0,
            ring: 0.0,
            ring_ratio: 1.5,
            ring_wave: ModWave::Sine,
            drive: 0.0,
            shape: WarpShape::Warm,
            wave: WaveShape::Sync,
            wave_amount: 0.0,
            wave_soft: 0.0,
            wave_decay_ms: 0.0,
        }
    }
}

fn fallen(ms: f64, t: f64) -> f64 {
    if ms > 0.0 { (-3.0 * t * 1000.0 / ms).exp() } else { 1.0 }
}

impl NoteWarp {
    pub fn active(&self) -> bool {
        self.fm > 0.0 || self.ring > 0.0 || self.drive > 0.0 || self.wave_amount > 0.0
    }
    /// Modulator speeds, as times the note's own.
    pub fn ratios(&self) -> (f64, f64) {
        (sane(self.fm_ratio, 0.0, 32.0, 1.0), sane(self.ring_ratio, 0.0, 32.0, 1.0))
    }
    /// How much of the modulation is left `t` seconds into a note, and of the wave's shape.
    pub fn fall(&self, t: f64) -> f64 {
        fallen(self.fm_decay_ms, t)
    }
    pub fn wave_fall(&self, t: f64) -> f64 {
        fallen(self.wave_decay_ms, t)
    }
    /// One sample through the distortion at `drive` (0..1).
    #[inline]
    pub fn distort(&self, x: f32, drive: f32) -> f32 {
        let d = 1.0 + 30.0 * drive * drive;
        // (a sound at half level keeps about its level)
        let y = match self.shape {
            WarpShape::Warm => (d * x).tanh() * 0.5 / (0.5 * d).tanh(),
            WarpShape::Clip => (d * x).clamp(-1.0, 1.0) * 0.5 / (0.5 * d).min(1.0),
            WarpShape::Fold => (std::f32::consts::FRAC_PI_2 * d * x).sin() * 0.7,
            WarpShape::Crush => {
                let steps = 2f32.powf(9.0 - 8.0 * drive);
                (x * steps).round() / steps
            }
        };
        // (it comes in over the first few percent, so 0 is the sound itself)
        x + (y - x) * (drive * 20.0).min(1.0)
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
    fn waves_are_whole() {
        for s in WaveShape::ALL {
            for a in [0.02, 0.3, 0.7, 1.0] {
                // on a steady wave nothing jumps from one wave into the next, but where it should
                let sine = |x: f64| [(std::f64::consts::TAU * x).sin() as f32, 0.0];
                let y = |x: f64, soft: f64| {
                    let (count, at) = (x.floor() as u32, x.fract());
                    s.taps(a, soft, Lead { at, by: 1e-5, count, pulses: false }).0.sum(|t| sine(x + t))[0]
                };
                let soft = if s.jumps() { 1.0 } else { 0.0 };
                for k in 1..5 {
                    let (l, r) = (y(k as f64 - 1e-6, soft), y(k as f64 + 1e-6, soft));
                    assert!((l - r).abs() < 0.01, "{s:?} {a} at {k}: {l} {r}");
                }
            }
        }
        for w in ModWave::ALL {
            let y: Vec<f64> = (0..1000).map(|i| w.at(i as f64 / 1000.0, 0.01)).collect();
            let rms = (y.iter().map(|v| v * v).sum::<f64>() / 1000.0).sqrt();
            assert!((rms * w.level() as f64 - 1.0).abs() < 0.03 && y.iter().sum::<f64>().abs() < 5.0 && y.iter().all(|v| v.abs() <= 1.001), "{w:?} {rms}");
        }
    }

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
