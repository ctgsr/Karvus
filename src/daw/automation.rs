//! Automation lanes and modulators (Bitwig style).
//!
//! Every target is a normalised 0..1 value: an automation lane (breakpoints over the song)
//! sets it, otherwise its static value does; each modulator routed to it then adds its output
//! times the route's amount (−1..1), and the sum is clamped to 0..1.
//!
//! A modulator (`Lfo`, kept as the name for old projects) is an LFO, an ADSR envelope, a step
//! sequence or a note expression (velocity, key, gate). LFOs and steps run free along the
//! song, or restart on every note of their source tracks (`Trigger::Note`), or play one
//! cycle per note and hold (`Trigger::Single`), with an optional delay and fade-in. The engine
//! keeps the note state (`NoteState`) and evaluates them with `Lfo::output`.
//!
//! The UI owns `Automation`; the engine gets an `AutoSnap` inside the project snapshot and
//! evaluates it at the start and end of every block (gains ramp across the block).

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// Highest linear gain of the volume targets (track, slot and master volume).
pub const VOL_MAX: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    MasterVolume,
    TrackVolume(u64),
    TrackPan(u64),
    /// (track, instrument slot)
    SlotVolume(u64, u64),
    SlotPan(u64, u64),
    /// A plugin parameter. `track` None = master FX; `plugin` is the slot id (instrument
    /// slot or FX slot).
    Param { track: Option<u64>, plugin: u64, index: u32 },
    /// A parameter of a track's video effect (`fx` is the effect's id in its track).
    VideoFx { track: u64, fx: u64, param: u32 },
    /// A parameter of a Karvus Sampler in a rack slot (`param`: index into `SParam::ALL`).
    Sampler { track: u64, slot: u64, param: u8 },
    /// Which version (save point) the patterns of a track play: 0 = what each clip says, then
    /// A to H in eighths. Lanes only: it is worked out when the snapshot is built.
    Version(u64),
}

impl Target {
    /// Map the ids inside (for saving/loading). None drops the target.
    pub fn map(self, track: &impl Fn(u64) -> Option<u64>, plugin: &impl Fn(Option<u64>, u64) -> Option<u64>) -> Option<Target> {
        Some(match self {
            Target::MasterVolume => Target::MasterVolume,
            Target::TrackVolume(t) => Target::TrackVolume(track(t)?),
            Target::TrackPan(t) => Target::TrackPan(track(t)?),
            Target::SlotVolume(t, s) => Target::SlotVolume(track(t)?, plugin(Some(t), s)?),
            Target::SlotPan(t, s) => Target::SlotPan(track(t)?, plugin(Some(t), s)?),
            Target::Param { track: t, plugin: p, index } => {
                let nt = match t {
                    Some(t) => Some(track(t)?),
                    None => None,
                };
                Target::Param { track: nt, plugin: plugin(t, p)?, index }
            }
            Target::VideoFx { track: t, fx, param } => Target::VideoFx { track: track(t)?, fx, param },
            Target::Sampler { track: t, slot, param } => Target::Sampler { track: track(t)?, slot: plugin(Some(t), slot)?, param },
            Target::Version(t) => Target::Version(track(t)?),
        })
    }
    pub fn track(self) -> Option<u64> {
        match self {
            Target::MasterVolume => None,
            Target::TrackVolume(t) | Target::TrackPan(t) | Target::Version(t) | Target::SlotVolume(t, _) | Target::SlotPan(t, _) => Some(t),
            Target::Param { track, .. } => track,
            Target::VideoFx { track, .. } | Target::Sampler { track, .. } => Some(track),
        }
    }
    /// Changes the picture, not the sound (the engine skips it).
    pub fn is_video(self) -> bool {
        matches!(self, Target::VideoFx { .. })
    }
    pub fn is_pan(self) -> bool {
        matches!(self, Target::TrackPan(_) | Target::SlotPan(..)) || matches!(self, Target::Sampler { param, .. } if SParam::of(param) == Some(SParam::Pan))
    }
}

/// The sampler's automatable parameters. Saved by their index in `ALL`: only append.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SParam {
    Volume,
    Pan,
    Pitch,
    Cutoff,
    Resonance,
    Attack,
    Decay,
    Sustain,
    Release,
    Start,
    VibratoDepth,
    VibratoRate,
    Glide,
    PitchEnv,
    FilterEnv,
    Detune,
    Drive,
    FmAmount,
    RingAmount,
    WarpDrive,
    Formant,
    WaveAmount,
}

impl SParam {
    pub const ALL: [SParam; 22] = [
        SParam::Volume,
        SParam::Pan,
        SParam::Pitch,
        SParam::Cutoff,
        SParam::Resonance,
        SParam::Attack,
        SParam::Decay,
        SParam::Sustain,
        SParam::Release,
        SParam::Start,
        SParam::VibratoDepth,
        SParam::VibratoRate,
        SParam::Glide,
        SParam::PitchEnv,
        SParam::FilterEnv,
        SParam::Detune,
        SParam::Drive,
        SParam::FmAmount,
        SParam::RingAmount,
        SParam::WarpDrive,
        SParam::Formant,
        SParam::WaveAmount,
    ];
    pub const COUNT: usize = 22;

    pub fn of(i: u8) -> Option<SParam> {
        Self::ALL.get(i as usize).copied()
    }
    pub fn index(self) -> u8 {
        Self::ALL.iter().position(|p| *p == self).unwrap_or(0) as u8
    }
    pub fn name(self) -> &'static str {
        match self {
            SParam::Volume => "Volume",
            SParam::Pan => "Pan",
            SParam::Pitch => "Pitch",
            SParam::Cutoff => "Filter cutoff",
            SParam::Resonance => "Filter resonance",
            SParam::Attack => "Attack",
            SParam::Decay => "Decay",
            SParam::Sustain => "Sustain",
            SParam::Release => "Release",
            SParam::Start => "Sample start",
            SParam::VibratoDepth => "Vibrato depth",
            SParam::VibratoRate => "Vibrato rate",
            SParam::Glide => "Glide",
            SParam::PitchEnv => "Pitch envelope",
            SParam::FilterEnv => "Filter envelope",
            SParam::Detune => "Unison detune",
            SParam::Drive => "Drive",
            SParam::FmAmount => "FM amount",
            SParam::RingAmount => "Ring mod mix",
            SParam::WarpDrive => "Note distortion",
            SParam::Formant => "Formant (live voices)",
            SParam::WaveAmount => "Sync / wave shape",
        }
    }
    /// Normalised 0..1 -> the parameter's own unit (dB, -1..1, semitones, Hz, ms, 0..1, cents).
    pub fn from_norm(self, n: f32) -> f64 {
        let n = n.clamp(0.0, 1.0) as f64;
        match self {
            SParam::Volume => -60.0 + n * 72.0,
            SParam::Pan => n * 2.0 - 1.0,
            SParam::Pitch => n * 48.0 - 24.0,
            SParam::Cutoff => 20.0 * 1000f64.powf(n),
            SParam::Resonance | SParam::Sustain | SParam::Start => n,
            SParam::Attack | SParam::Decay | SParam::Release => n * n * 5000.0,
            SParam::VibratoDepth => n * 1200.0,
            SParam::VibratoRate => 0.1 + n * n * 19.9,
            SParam::Glide => n * n * 2000.0,
            SParam::PitchEnv => n * 96.0 - 48.0,
            SParam::FilterEnv => n * 16.0 - 8.0,
            SParam::Detune => n * n * 200.0,
            SParam::Drive | SParam::RingAmount | SParam::WarpDrive | SParam::WaveAmount => n,
            SParam::FmAmount => n * n * super::voicing::MOST_FM,
            SParam::Formant => n * 48.0 - 24.0,
        }
    }
    pub fn to_norm(self, v: f64) -> f32 {
        let n = match self {
            SParam::Volume => (v + 60.0) / 72.0,
            SParam::Pan => (v + 1.0) * 0.5,
            SParam::Pitch => (v + 24.0) / 48.0,
            SParam::Cutoff => (v.max(20.0) / 20.0).ln() / 1000f64.ln(),
            SParam::Resonance | SParam::Sustain | SParam::Start => v,
            SParam::Attack | SParam::Decay | SParam::Release => (v.max(0.0) / 5000.0).sqrt(),
            SParam::VibratoDepth => v / 1200.0,
            SParam::VibratoRate => ((v - 0.1).max(0.0) / 19.9).sqrt(),
            SParam::Glide => (v.max(0.0) / 2000.0).sqrt(),
            SParam::PitchEnv => (v + 48.0) / 96.0,
            SParam::FilterEnv => (v + 8.0) / 16.0,
            SParam::Detune => (v.max(0.0) / 200.0).sqrt(),
            SParam::Drive | SParam::RingAmount | SParam::WarpDrive | SParam::WaveAmount => v,
            SParam::FmAmount => (v.max(0.0) / super::voicing::MOST_FM).sqrt(),
            SParam::Formant => (v + 24.0) / 48.0,
        };
        n.clamp(0.0, 1.0) as f32
    }
    /// The value the sampler's own settings give (what a lane starts from).
    pub fn base(self, s: &super::sampler::SamplerSettings) -> f64 {
        match self {
            SParam::Volume => s.volume_db,
            SParam::Pan => s.pan,
            SParam::Pitch => 0.0,
            SParam::Cutoff => s.filter.cutoff_hz,
            SParam::Resonance => s.filter.reso,
            SParam::Attack => s.attack_ms,
            SParam::Decay => s.decay_ms,
            SParam::Sustain => s.sustain,
            SParam::Release => s.release_ms,
            SParam::Start => 0.0,
            SParam::VibratoDepth => s.vibrato.depth_cents,
            SParam::VibratoRate => s.vibrato.rate_hz,
            SParam::Glide => s.glide_ms,
            SParam::PitchEnv => s.pitch_env.amount,
            SParam::FilterEnv => s.filter_env.amount,
            SParam::Detune => s.unison.detune_cents,
            SParam::Drive => s.drive,
            SParam::FmAmount => s.warp.fm,
            SParam::RingAmount => s.warp.ring,
            SParam::WarpDrive => s.warp.drive,
            SParam::WaveAmount => s.warp.wave_amount,
            SParam::Formant => s.pitch.formant_shift as f64,
        }
    }
    /// Set the sampler's own value (the inverse of `base`; Pitch and Start have none).
    pub fn set_base(self, s: &mut super::sampler::SamplerSettings, v: f64) {
        match self {
            SParam::Volume => s.volume_db = v,
            SParam::Pan => s.pan = v,
            SParam::Pitch | SParam::Start => {}
            SParam::Cutoff => s.filter.cutoff_hz = v,
            SParam::Resonance => s.filter.reso = v,
            SParam::Attack => s.attack_ms = v,
            SParam::Decay => s.decay_ms = v,
            SParam::Sustain => s.sustain = v,
            SParam::Release => s.release_ms = v,
            SParam::VibratoDepth => s.vibrato.depth_cents = v,
            SParam::VibratoRate => s.vibrato.rate_hz = v,
            SParam::Glide => s.glide_ms = v,
            SParam::PitchEnv => s.pitch_env.amount = v,
            SParam::FilterEnv => s.filter_env.amount = v,
            SParam::Detune => s.unison.detune_cents = v,
            SParam::Drive => s.drive = v,
            SParam::FmAmount => s.warp.fm = v,
            SParam::RingAmount => s.warp.ring = v,
            SParam::WarpDrive => s.warp.drive = v,
            SParam::WaveAmount => s.warp.wave_amount = v,
            SParam::Formant => s.pitch.formant_shift = v as f32,
        }
    }
    pub fn text(self, v: f64) -> String {
        match self {
            SParam::Volume => format!("{v:+.1} dB"),
            SParam::Pan => {
                if v.abs() < 0.01 { "C".into() } else if v < 0.0 { format!("L{:.0}", -v * 100.0) } else { format!("R{:.0}", v * 100.0) }
            }
            SParam::Pitch | SParam::PitchEnv | SParam::Formant => format!("{v:+.2} st"),
            SParam::FilterEnv => format!("{v:+.1} oct"),
            SParam::Detune => format!("{v:.0} c"),
            SParam::Cutoff => if v >= 1000.0 { format!("{:.2} kHz", v / 1000.0) } else { format!("{v:.0} Hz") },
            SParam::Resonance | SParam::Sustain | SParam::Start | SParam::Drive | SParam::RingAmount | SParam::WarpDrive | SParam::WaveAmount => format!("{:.0}%", v * 100.0),
            SParam::Attack | SParam::Decay | SParam::Release | SParam::Glide => format!("{v:.0} ms"),
            SParam::FmAmount => format!("{v:.2}"),
            SParam::VibratoDepth => format!("{v:.0} c"),
            SParam::VibratoRate => format!("{v:.2} Hz"),
        }
    }
}

/// Normalised value of a gain (0..VOL_MAX).
pub fn vol_to_norm(g: f32) -> f32 {
    (g / VOL_MAX).clamp(0.0, 1.0)
}
pub fn norm_to_vol(n: f32) -> f32 {
    n.clamp(0.0, 1.0) * VOL_MAX
}
pub fn pan_to_norm(p: f32) -> f32 {
    ((p + 1.0) * 0.5).clamp(0.0, 1.0)
}
pub fn norm_to_pan(n: f32) -> f32 {
    n.clamp(0.0, 1.0) * 2.0 - 1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub beat: f64,
    pub value: f32,
    /// Shape of the segment to the next point: 0 straight, >0 slow start, <0 fast start.
    #[serde(default)]
    pub curve: f32,
    /// Easing of the segment to the next point (keyframe style); Auto uses `curve`.
    #[serde(default, skip_serializing_if = "is_auto")]
    pub ease: crate::video::model::Ease,
}

fn is_auto(e: &crate::video::model::Ease) -> bool {
    *e == crate::video::model::Ease::Auto
}

/// Bend 0..1 by a curve amount in −1..1.
pub fn bend(t: f32, curve: f32) -> f32 {
    let c = curve.clamp(-1.0, 1.0);
    if c >= 0.0 { t.powf(1.0 + 4.0 * c) } else { 1.0 - (1.0 - t).powf(1.0 - 4.0 * c) }
}

/// Value of a breakpoint envelope at `beat` (points sorted by beat).
pub fn envelope(points: &[Point], beat: f64) -> Option<f32> {
    let first = points.first()?;
    if beat <= first.beat {
        return Some(first.value);
    }
    let i = points.partition_point(|p| p.beat <= beat);
    if i >= points.len() {
        return points.last().map(|p| p.value);
    }
    let (a, b) = (points[i - 1], points[i]);
    let span = b.beat - a.beat;
    let t = if span <= 0.0 { 1.0 } else { ((beat - a.beat) / span) as f32 };
    let k = match a.ease {
        crate::video::model::Ease::Auto => bend(t, a.curve),
        e => e.apply(t as f64, false) as f32,
    };
    Some(a.value + (b.value - a.value) * k)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lane {
    pub id: u64,
    pub target: Target,
    pub enabled: bool,
    pub points: Vec<Point>,
    /// Clips on the lane; while one plays, its pattern counts instead of `points`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<super::autoclip::AutoClip>,
}

impl Lane {
    pub fn sort(&mut self) {
        self.points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    #[default]
    Sine,
    Triangle,
    SawUp,
    SawDown,
    Square,
    /// Sample & hold: a new random value every cycle.
    Random,
    /// Random values joined by smooth curves.
    Smooth,
}

impl Shape {
    pub const ALL: [Shape; 7] = [Shape::Sine, Shape::Triangle, Shape::SawUp, Shape::SawDown, Shape::Square, Shape::Random, Shape::Smooth];
    pub fn label(self) -> &'static str {
        match self {
            Shape::Sine => "Sine",
            Shape::Triangle => "Triangle",
            Shape::SawUp => "Saw up",
            Shape::SawDown => "Saw down",
            Shape::Square => "Square",
            Shape::Random => "Random (S&H)",
            Shape::Smooth => "Smooth random",
        }
    }
}

/// Tempo-synced LFO periods, in beats.
pub const SYNC_RATES: [(f64, &str); 12] = [
    (0.125, "1/32"),
    (0.25, "1/16"),
    (1.0 / 3.0, "1/8T"),
    (0.5, "1/8"),
    (2.0 / 3.0, "1/4T"),
    (1.0, "1/4"),
    (2.0, "1/2"),
    (4.0, "1 bar"),
    (8.0, "2 bars"),
    (16.0, "4 bars"),
    (32.0, "8 bars"),
    (64.0, "16 bars"),
];

/// What a modulator is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Lfo,
    /// Attack / decay / sustain / release, opened by notes.
    Envelope,
    /// A sequence of values, one per step.
    Steps,
    /// A value from the last note: velocity, key or gate.
    Expression,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Lfo, Kind::Envelope, Kind::Steps, Kind::Expression];
    pub fn label(self) -> &'static str {
        match self {
            Kind::Lfo => "LFO",
            Kind::Envelope => "ADSR",
            Kind::Steps => "Steps",
            Kind::Expression => "Expression",
        }
    }
    /// Whether it needs notes at all.
    pub fn uses_notes(self, trigger: Trigger) -> bool {
        !matches!(self, Kind::Lfo | Kind::Steps) || trigger != Trigger::Free
    }
}

/// When an LFO or step sequence (re)starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trigger {
    /// Runs along the song (or free time); notes don't matter.
    #[default]
    Free,
    /// Restarts on every note.
    Note,
    /// Plays one cycle per note, then holds its last value.
    Single,
}

impl Trigger {
    pub const ALL: [Trigger; 3] = [Trigger::Free, Trigger::Note, Trigger::Single];
    pub fn label(self) -> &'static str {
        match self {
            Trigger::Free => "Free",
            Trigger::Note => "Retrigger",
            Trigger::Single => "Single",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expr {
    #[default]
    Velocity,
    /// The key, around middle C (C5 = 60): ±1 over five octaves.
    Key,
    /// 1 while a note is held.
    Gate,
}

impl Expr {
    pub const ALL: [Expr; 3] = [Expr::Velocity, Expr::Key, Expr::Gate];
    pub fn label(self) -> &'static str {
        match self {
            Expr::Velocity => "Velocity",
            Expr::Key => "Key",
            Expr::Gate => "Gate",
        }
    }
}

/// The notes a modulator hears, kept by the engine. Times are on the engine's clock (seconds
/// that always run, also while stopped).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NoteState {
    /// Last note-on.
    pub on: Option<f64>,
    /// When the last held note was released (None while held).
    pub off: Option<f64>,
    pub held: u32,
    /// Velocity 0..1 and key of the last note-on.
    pub vel: f32,
    pub key: u8,
    /// Envelope level when the last note started / the gate closed.
    pub start_level: f32,
    pub release_level: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub target: Target,
    /// −1..1 of the target's range.
    pub amount: f32,
    /// Centre value used for plugin parameters that have no automation lane.
    #[serde(default = "half")]
    pub base: f32,
}

fn half() -> f32 {
    0.5
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lfo {
    pub id: u64,
    pub name: String,
    pub enabled: bool,
    pub shape: Shape,
    /// Synced: one cycle every `beats` beats of the song. Free: `hz` cycles per second.
    pub sync: bool,
    pub beats: f64,
    pub hz: f32,
    /// Start phase, 0..1.
    pub phase: f32,
    /// Square: pulse width. Triangle: where the peak sits. 0..1.
    pub skew: f32,
    /// −1..1 output (centred on the target's value) or 0..1 (only adds).
    pub bipolar: bool,
    pub routes: Vec<Route>,
    pub kind: Kind,
    pub trigger: Trigger,
    /// Notes come from this track; None: from the tracks it modulates (any track when it
    /// only modulates the master).
    pub source: Option<u64>,
    /// After a note: silence for `delay`, then fade in over `fade` (beats when synced,
    /// seconds otherwise).
    pub delay: f32,
    pub fade: f32,
    /// Envelope, in seconds (sustain 0..1).
    pub attack: f32,
    pub decay: f32,
    pub sustain: f32,
    pub release: f32,
    /// Steps: values 0..1, one step every `beats` beats (or 1/`hz` s); `glide` 0..1 smooths
    /// between steps.
    pub steps: Vec<f32>,
    pub glide: f32,
    pub expr: Expr,
}

impl Default for Lfo {
    fn default() -> Self {
        Self {
            id: 0,
            name: "LFO".into(),
            enabled: true,
            shape: Shape::Sine,
            sync: true,
            beats: 1.0,
            hz: 1.0,
            phase: 0.0,
            skew: 0.5,
            bipolar: true,
            routes: Vec::new(),
            kind: Kind::Lfo,
            trigger: Trigger::Free,
            source: None,
            delay: 0.0,
            fade: 0.0,
            attack: 0.01,
            decay: 0.3,
            sustain: 0.6,
            release: 0.3,
            steps: vec![1.0, 0.25, 0.75, 0.0, 0.5, 0.25, 1.0, 0.5],
            glide: 0.0,
            expr: Expr::Velocity,
        }
    }
}

fn hash01(n: i64, seed: u64) -> f32 {
    let mut x = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seed.wrapping_mul(0xD1B5_4A32_D192_ED03);
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 29;
    (x >> 40) as f32 / (1u64 << 24) as f32
}

impl Lfo {
    /// Phase (cycles) at a song position in beats / free-running seconds.
    pub fn cycles(&self, beat: f64, secs: f64) -> f64 {
        (if self.sync { beat / self.beats.max(1e-3) } else { secs * self.hz as f64 }) + self.phase as f64
    }

    /// Raw shape value in 0..1 at `cycles`.
    pub fn shape_at(&self, cycles: f64) -> f32 {
        let ph = cycles.rem_euclid(1.0) as f32;
        let n = cycles.floor() as i64;
        let skew = self.skew.clamp(0.01, 0.99);
        match self.shape {
            Shape::Sine => 0.5 - 0.5 * (ph * std::f32::consts::TAU).cos(),
            Shape::Triangle => {
                if ph < skew { ph / skew } else { 1.0 - (ph - skew) / (1.0 - skew) }
            }
            Shape::SawUp => ph,
            Shape::SawDown => 1.0 - ph,
            Shape::Square => {
                if ph < skew { 1.0 } else { 0.0 }
            }
            Shape::Random => hash01(n, self.id),
            Shape::Smooth => {
                let (a, b) = (hash01(n, self.id), hash01(n + 1, self.id));
                let t = 0.5 - 0.5 * (ph * std::f32::consts::PI).cos();
                a + (b - a) * t
            }
        }
    }

    /// Step value 0..1 at `cycles` (counted in steps).
    pub fn step_at(&self, cycles: f64) -> f32 {
        let n = self.steps.len().max(1) as i64;
        if self.steps.is_empty() {
            return 0.0;
        }
        let k = cycles.floor() as i64;
        let a = self.steps[k.rem_euclid(n) as usize];
        let f = cycles.rem_euclid(1.0) as f32;
        let g = self.glide.clamp(0.0, 1.0);
        if g <= 0.0 || f < 1.0 - g {
            return a;
        }
        let b = self.steps[(k + 1).rem_euclid(n) as usize];
        let t = (f - (1.0 - g)) / g;
        a + (b - a) * (0.5 - 0.5 * (t * std::f32::consts::PI).cos())
    }

    /// The cyclic shape (LFO or steps) at `cycles`, 0..1.
    pub fn cyclic_at(&self, cycles: f64) -> f32 {
        if self.kind == Kind::Steps { self.step_at(cycles) } else { self.shape_at(cycles) }
    }

    fn to_out(&self, v: f32) -> f32 {
        if self.bipolar { v * 2.0 - 1.0 } else { v }
    }

    /// Free-running output at a song position: −1..1 when bipolar, 0..1 otherwise. Ignores notes.
    pub fn value(&self, beat: f64, secs: f64) -> f32 {
        self.to_out(self.cyclic_at(self.cycles(beat, secs)))
    }

    /// Seconds of `x` beats-or-seconds (beats when synced).
    fn secs_of(&self, x: f32, bpm: f64) -> f64 {
        if self.sync { x as f64 * 60.0 / bpm.max(1.0) } else { x as f64 }
    }

    /// Envelope level 0..1 at clock time `now`.
    pub fn env_level(&self, n: &NoteState, now: f64) -> f32 {
        let Some(on) = n.on else { return 0.0 };
        let (a, d, s, r) = (self.attack.max(0.0005) as f64, self.decay.max(0.0005) as f64, self.sustain.clamp(0.0, 1.0), self.release.max(0.0005) as f64);
        match n.off {
            Some(off) if n.held == 0 && off >= on => {
                let t = ((now - off) / r).clamp(0.0, 1.0) as f32;
                n.release_level * (1.0 - t) * (1.0 - t)
            }
            _ => {
                let t = (now - on).max(0.0);
                if t < a {
                    let x = (t / a) as f32;
                    n.start_level + (1.0 - n.start_level) * x
                } else {
                    let x = ((t - a) / d).min(1.0) as f32;
                    s + (1.0 - s) * (1.0 - x) * (1.0 - x)
                }
            }
        }
    }

    /// Cycle position (for the display) and output at clock time `now`, song position `beat` /
    /// free time `secs`, with the notes heard so far.
    pub fn output(&self, n: &NoteState, beat: f64, secs: f64, now: f64, bpm: f64) -> (f64, f32) {
        match self.kind {
            Kind::Envelope => (0.0, self.env_level(n, now)),
            Kind::Expression => (
                0.0,
                match self.expr {
                    Expr::Velocity => if n.on.is_some() { n.vel } else { 0.0 },
                    Expr::Key => if n.on.is_some() { ((n.key as f32 - 60.0) / 60.0).clamp(-1.0, 1.0) } else { 0.0 },
                    Expr::Gate => if n.held > 0 { 1.0 } else { 0.0 },
                },
            ),
            Kind::Lfo | Kind::Steps => {
                if self.trigger == Trigger::Free {
                    let c = self.cycles(beat, secs);
                    return (c, self.to_out(self.cyclic_at(c)));
                }
                let Some(on) = n.on else { return (self.phase as f64, 0.0) };
                let dt = (now - on).max(0.0) - self.secs_of(self.delay, bpm);
                if dt < 0.0 {
                    return (self.phase as f64, 0.0);
                }
                let rate = if self.sync { bpm / 60.0 / self.beats.max(1e-3) } else { self.hz as f64 };
                let mut c = dt * rate;
                if self.trigger == Trigger::Single {
                    let len = if self.kind == Kind::Steps { self.steps.len().max(1) as f64 } else { 1.0 };
                    c = c.min(len - 1e-6);
                }
                c += self.phase as f64;
                let fade = self.secs_of(self.fade, bpm);
                let g = if fade > 0.0 { (dt / fade).min(1.0) as f32 } else { 1.0 };
                (c, self.to_out(self.cyclic_at(c)) * g)
            }
        }
    }

    /// Track ids whose notes reach this modulator (empty: every track).
    pub fn note_sources(&self) -> Vec<u64> {
        if let Some(t) = self.source {
            return vec![t];
        }
        let mut v: Vec<u64> = self.routes.iter().filter_map(|r| r.target.track()).collect();
        v.sort_unstable();
        v.dedup();
        v
    }
}

/// Apply one note event (at clock time `t`) to a modulator's note state.
pub fn note_event(l: &Lfo, n: &mut NoteState, t: f64, on: bool, key: u8, vel: u8) {
    if on {
        n.start_level = if l.kind == Kind::Envelope { l.env_level(n, t) } else { 0.0 };
        n.on = Some(t);
        n.off = None;
        n.held += 1;
        n.vel = vel as f32 / 127.0;
        n.key = key;
    } else if n.held > 0 {
        if n.held == 1 {
            n.release_level = l.env_level(n, t);
            n.off = Some(t);
        }
        n.held -= 1;
    }
}

/// Clear held notes (all notes off), releasing the envelope.
pub fn notes_off(l: &Lfo, n: &mut NoteState, t: f64) {
    if n.held > 0 {
        n.release_level = l.env_level(n, t);
        n.off = Some(t);
        n.held = 0;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automation {
    pub lanes: Vec<Lane>,
    pub lfos: Vec<Lfo>,
    /// What the lanes' clips play.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<super::autoclip::AutoPattern>,
    pub next_id: u64,
    /// The engine's modulator outputs (shared with every snapshot).
    #[serde(skip)]
    pub out: OutHandle,
}

/// `Arc<ModOut>` that compares equal and clones as the same handle.
#[derive(Clone, Debug, Default)]
pub struct OutHandle(pub Arc<ModOut>);

impl PartialEq for OutHandle {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Automation {
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
    pub fn lane_for(&self, t: Target) -> Option<&Lane> {
        self.lanes.iter().find(|l| l.target == t)
    }
    /// Drop lanes and routes whose target matches `f` (a deleted track or plugin).
    pub fn forget(&mut self, f: impl Fn(Target) -> bool) {
        self.lanes.retain(|l| !f(l.target));
        for l in self.lfos.iter_mut() {
            l.routes.retain(|r| !f(r.target));
        }
    }
    /// Map ids for saving / loading; targets that don't map are dropped.
    pub fn map(&mut self, track: impl Fn(u64) -> Option<u64>, plugin: impl Fn(Option<u64>, u64) -> Option<u64>) {
        self.lanes.retain_mut(|l| match l.target.map(&track, &plugin) {
            Some(t) => {
                l.target = t;
                true
            }
            None => false,
        });
        for lfo in self.lfos.iter_mut() {
            lfo.source = lfo.source.and_then(&track);
            lfo.routes.retain_mut(|r| match r.target.map(&track, &plugin) {
                Some(t) => {
                    r.target = t;
                    true
                }
                None => false,
            });
        }
    }
}

/// One modulated target, ready for the engine.
#[derive(Clone, Debug)]
pub struct TargetSnap {
    pub target: Target,
    /// Value without automation / modulation.
    pub base: f32,
    pub lane: Option<super::autoclip::Curve>,
    /// What launched session clips play on it.
    pub launched: Vec<super::autoclip::CurveClip>,
    /// (index into `AutoSnap::lfos`, amount)
    pub mods: Vec<(usize, f32)>,
}

#[derive(Clone, Debug, Default)]
pub struct AutoSnap {
    pub targets: Vec<TargetSnap>,
    pub lfos: Vec<Lfo>,
    /// Per modulator: None when it ignores notes, else the tracks it hears (empty: all).
    pub sources: Vec<Option<Vec<u64>>>,
    /// Where the engine reports each modulator's output, for the displays.
    pub out: Arc<ModOut>,
}

/// Number of modulators whose output the displays can show.
pub const MOD_OUT: usize = 64;

/// Modulator outputs, written by the engine and read by the UI (lock-free).
pub struct ModOut {
    ids: [AtomicU64; MOD_OUT],
    vals: [AtomicU32; MOD_OUT],
    cycles: [AtomicU64; MOD_OUT],
}

impl Default for ModOut {
    fn default() -> Self {
        Self { ids: std::array::from_fn(|_| AtomicU64::new(0)), vals: std::array::from_fn(|_| AtomicU32::new(0)), cycles: std::array::from_fn(|_| AtomicU64::new(0)) }
    }
}

impl std::fmt::Debug for ModOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ModOut")
    }
}

impl ModOut {
    pub fn set(&self, slot: usize, id: u64, cycles: f64, v: f32) {
        if slot < MOD_OUT {
            self.ids[slot].store(id, Ordering::Relaxed);
            self.vals[slot].store(v.to_bits(), Ordering::Relaxed);
            self.cycles[slot].store(cycles.to_bits(), Ordering::Relaxed);
        }
    }
    /// (cycles, output) of modulator `id`, if the engine has run it.
    pub fn get(&self, id: u64) -> Option<(f64, f32)> {
        (0..MOD_OUT).find(|&i| self.ids[i].load(Ordering::Relaxed) == id).map(|i| (f64::from_bits(self.cycles[i].load(Ordering::Relaxed)), f32::from_bits(self.vals[i].load(Ordering::Relaxed))))
    }
}

impl AutoSnap {
    /// `base` gives the static value of a target (from the project); only targets `keep`
    /// accepts are included (the engine takes the sound ones, the video the picture ones).
    pub fn build(a: &Automation, out: Arc<ModOut>, base: impl Fn(Target) -> Option<f32>, keep: impl Fn(Target) -> bool) -> Self {
        let lfos: Vec<Lfo> = a
            .lfos
            .iter()
            .filter(|l| l.enabled && l.routes.iter().any(|r| keep(r.target)))
            .map(|l| Lfo { routes: l.routes.iter().filter(|r| keep(r.target)).cloned().collect(), ..l.clone() })
            .collect();
        let mut targets: Vec<TargetSnap> = Vec::new();
        let entry = |t: Target, fallback: f32, targets: &mut Vec<TargetSnap>| -> usize {
            if let Some(i) = targets.iter().position(|x| x.target == t) {
                return i;
            }
            targets.push(TargetSnap { target: t, base: base(t).unwrap_or(fallback), lane: None, launched: Vec::new(), mods: Vec::new() });
            targets.len() - 1
        };
        for l in a.lanes.iter().filter(|l| l.enabled && keep(l.target)) {
            let curve = a.curve(l);
            if curve.is_empty() {
                continue;
            }
            let i = entry(l.target, 0.5, &mut targets);
            targets[i].lane = Some(curve);
        }
        for (li, lfo) in lfos.iter().enumerate() {
            for r in &lfo.routes {
                if r.amount == 0.0 {
                    continue;
                }
                let i = entry(r.target, r.base, &mut targets);
                targets[i].mods.push((li, r.amount));
            }
        }
        let sources = lfos.iter().map(|l| if l.kind.uses_notes(l.trigger) { Some(l.note_sources()) } else { None }).collect();
        AutoSnap { targets, lfos, sources, out }
    }

    /// Value of target `i` at song beat `beat`, with the modulators' outputs `mods`.
    pub fn value_with(&self, i: usize, beat: f64, mods: &[f32]) -> f32 {
        let t = &self.targets[i];
        let mut v = t.launched.iter().rev().find(|c| c.start <= beat && beat < c.end).and_then(|c| c.at(beat)).or_else(|| t.lane.as_ref()?.at(beat)).unwrap_or(t.base);
        for (li, amt) in &t.mods {
            v += mods.get(*li).copied().unwrap_or(0.0) * amt;
        }
        v.clamp(0.0, 1.0)
    }

    /// Value of target `i` with free-running modulators (no notes).
    #[cfg(test)]
    pub fn value(&self, i: usize, beat: f64, secs: f64) -> f32 {
        let mods: Vec<f32> = self.lfos.iter().map(|l| l.value(beat, secs)).collect();
        self.value_with(i, beat, &mods)
    }

    pub fn index(&self, t: Target) -> Option<usize> {
        self.targets.iter().position(|x| x.target == t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_and_curves() {
        let p = vec![Point { beat: 0.0, value: 0.0, curve: 0.0, ease: Default::default() }, Point { beat: 4.0, value: 1.0, curve: 0.5, ease: Default::default() }, Point { beat: 8.0, value: 0.5, curve: 0.0, ease: Default::default() }];
        assert_eq!(envelope(&p, -1.0), Some(0.0));
        assert_eq!(envelope(&p, 2.0), Some(0.5));
        assert_eq!(envelope(&p, 6.0), Some(1.0 + (0.5 - 1.0) * bend(0.5, 0.5)));
        assert!(bend(0.5, 0.5) < 0.5 && bend(0.5, -0.5) > 0.5);
        assert_eq!(envelope(&p, 99.0), Some(0.5));
        assert_eq!(envelope(&[], 1.0), None);
    }

    /// Keyframe easing per segment: it shapes the segment, overshoots with Back, steps, and is
    /// saved (left out of the file when it is the curve).
    #[test]
    fn keyframe_easing() {
        use crate::video::model::Ease;
        let mk = |e| vec![Point { beat: 0.0, value: 0.2, curve: 0.0, ease: e }, Point { beat: 4.0, value: 0.8, curve: 0.0, ease: Ease::Auto }];
        assert!((envelope(&mk(Ease::Linear), 2.0).unwrap() - 0.5).abs() < 1e-6);
        assert!(envelope(&mk(Ease::In), 2.0).unwrap() < 0.35);
        assert!(envelope(&mk(Ease::Back), 3.2).unwrap() > 0.8, "past the next key");
        assert!((envelope(&mk(Ease::Steps), 1.5).unwrap() - 0.35).abs() < 1e-6);
        let j = serde_json::to_string(&mk(Ease::Bounce)).unwrap();
        assert!(j.contains("Bounce") && j.matches("ease").count() == 1, "{j}");
        let back: Vec<Point> = serde_json::from_str(&j).unwrap();
        assert_eq!(back, mk(Ease::Bounce));
    }

    #[test]
    fn lfo_shapes_and_sync() {
        let mut l = Lfo { shape: Shape::SawUp, sync: true, beats: 2.0, bipolar: false, ..Default::default() };
        assert!((l.value(1.0, 0.0) - 0.5).abs() < 1e-6, "half a cycle at beat 1 of 2");
        l.bipolar = true;
        assert!((l.value(1.0, 0.0)).abs() < 1e-6);
        l.shape = Shape::Square;
        l.skew = 0.25;
        assert_eq!(l.value(0.4, 0.0), 1.0);
        assert_eq!(l.value(0.6, 0.0), -1.0);
        l.sync = false;
        l.hz = 2.0;
        l.shape = Shape::Sine;
        l.bipolar = false;
        assert!((l.value(0.0, 0.25) - 1.0).abs() < 1e-5, "free running: peak half a cycle in");
        // S&H holds within a cycle
        l.shape = Shape::Random;
        assert_eq!(l.value(0.0, 0.05), l.value(0.0, 0.2));
    }

    #[test]
    fn snap_combines_lane_and_lfo() {
        let mut a = Automation::default();
        a.lanes.push(Lane { id: 1, target: Target::TrackVolume(7), enabled: true, clips: Vec::new(), points: vec![Point { beat: 0.0, value: 0.4, curve: 0.0, ease: Default::default() }] });
        let route = Route { target: Target::TrackVolume(7), amount: 0.5, base: 0.5 };
        a.lfos.push(Lfo { id: 2, shape: Shape::Square, skew: 0.5, routes: vec![route], ..Default::default() });
        let s = AutoSnap::build(&a, Default::default(), |_| Some(0.9), |_| true);
        let i = s.index(Target::TrackVolume(7)).unwrap();
        // square high (+1) in the first half of the cycle: 0.4 + 0.5
        assert!((s.value(i, 0.1, 0.0) - 0.9).abs() < 1e-6);
        assert!((s.value(i, 0.6, 0.0) - 0.0).abs() < 1e-6, "0.4 - 0.5 clamps to 0");
        // without the lane the static value is the centre
        a.lanes.clear();
        let s = AutoSnap::build(&a, Default::default(), |_| Some(0.3), |_| true);
        assert!((s.value(0, 0.1, 0.0) - 0.8).abs() < 1e-6);
    }

    #[test]
    fn triggers_steps_and_envelope() {
        let bpm = 120.0;
        // saw up, one cycle per beat (0.5 s), single shot: holds near the top after a cycle
        let l = Lfo { shape: Shape::SawUp, trigger: Trigger::Single, bipolar: false, ..Default::default() };
        let mut n = NoteState::default();
        assert_eq!(l.output(&n, 0.0, 0.0, 1.0, bpm).1, 0.0, "silent before any note");
        note_event(&l, &mut n, 10.0, true, 60, 100);
        assert!((l.output(&n, 0.0, 0.0, 10.25, bpm).1 - 0.5).abs() < 1e-3);
        assert!(l.output(&n, 0.0, 0.0, 12.0, bpm).1 > 0.99, "holds the end");
        // retrigger with a 1-beat delay and a 1-beat fade-in
        let l = Lfo { shape: Shape::Square, trigger: Trigger::Note, bipolar: false, delay: 1.0, fade: 1.0, ..Default::default() };
        assert_eq!(l.output(&n, 0.0, 0.0, 10.4, bpm).1, 0.0, "delayed");
        // 0.1 s after the delay: the square is high, faded in to 0.1 / 0.5
        assert!((l.output(&n, 0.0, 0.0, 10.6, bpm).1 - 0.2).abs() < 1e-3, "fading in");
        // steps: one per 1/16 (0.125 s), glide off
        let l = Lfo { kind: Kind::Steps, beats: 0.25, trigger: Trigger::Note, bipolar: false, steps: vec![0.0, 1.0, 0.5], ..Default::default() };
        let v: Vec<f32> = [10.05, 10.15, 10.3, 10.4].iter().map(|t| l.output(&n, 0.0, 0.0, *t, bpm).1).collect();
        assert_eq!(v, vec![0.0, 1.0, 0.5, 0.0]);
        // envelope: attack, sustain, release
        let l = Lfo { kind: Kind::Envelope, attack: 0.1, decay: 0.1, sustain: 0.5, release: 0.2, ..Default::default() };
        let mut n = NoteState::default();
        note_event(&l, &mut n, 1.0, true, 60, 100);
        assert!((l.env_level(&n, 1.05) - 0.5).abs() < 1e-3, "half way up");
        assert!((l.env_level(&n, 2.0) - 0.5).abs() < 1e-3, "sustain");
        note_event(&l, &mut n, 2.0, false, 60, 0);
        assert!(l.env_level(&n, 2.1) < 0.5 && l.env_level(&n, 2.3) == 0.0, "released");
    }
}
