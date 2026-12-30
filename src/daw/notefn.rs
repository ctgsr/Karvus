//! Note tools for the piano roll: a table of functions with parameters (like the effect
//! tables), applied to the selected notes (or all). The piano roll previews them live.

use super::project::{KeyScale, Note};
use super::tempo::Tempo;
use super::{bend, noteshape, pulse};
use super::scales::NAMED;
use super::tuning::{key_row, max_row, scale_steps};
use crate::dsp::effects::{choice, lin, text, toggle, ParamDesc};
use crate::dsp::notes::Scale;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteFn {
    Quantize,
    Humanize,
    Strum,
    Flam,
    Arpeggiate,
    Chop,
    Velocity,
    Length,
    Reverse,
    Mirror,
    Meter,
    Swing,
    Stretch,
    ChangeScale,
    Lfo,
    Join,
    Repeat,
    Unison,
    Transform,
    Timing,
    Ramp,
    Polish,
    Bake,
    Steps,
    Voicing,
    Just,
    Glide,
    Oscillator,
}

/// What the LFO and ramps are written on.
const ON: &[&str] = &["Pitch", "Pressure", "Slide", "Pan"];
fn on(i: f64) -> Option<crate::plugins::Expr> {
    use crate::plugins::Expr;
    [None, Some(Expr::Pressure), Some(Expr::Slide), Some(Expr::Pan)][(i.round().max(0.0) as usize).min(3)]
}
/// How the pieces of the Chop tool follow each other: their lengths, in rate steps.
const RHYTHMS: [(&str, &[f64]); 6] = [("Even", &[1.0]), ("Dotted", &[1.5, 0.5]), ("Gallop", &[1.0, 0.5, 0.5]), ("3-3-2", &[1.5, 1.5, 1.0]), ("Short long", &[0.5, 1.5]), ("Triplet shuffle", &[4.0 / 3.0, 2.0 / 3.0])];
const RHYTHM_NAMES: &[&str] = &["Even", "Dotted", "Gallop", "3-3-2", "Short long", "Triplet shuffle"];

/// Time signatures the Meter tool converts between.
pub const SIGS: &[&str] = &["2/4", "3/4", "4/4", "5/4", "6/4", "7/4", "3/8", "5/8", "6/8", "7/8", "9/8", "12/8"];
const ROOTS: &[&str] = &["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
/// `Scale::ALL` without Chromatic, then those of `NAMED`.
pub const USUAL: [&str; 11] = ["Major", "Natural minor", "Harmonic minor", "Pentatonic major", "Pentatonic minor", "Blues", "Dorian", "Phrygian", "Lydian", "Mixolydian", "Whole tone"];
pub static SCALES: &[&str] = &{
    let mut v = [""; USUAL.len() + NAMED.len()];
    let mut i = 0;
    while i < v.len() {
        v[i] = if i < USUAL.len() { USUAL[i] } else { NAMED[i - USUAL.len()].label };
        i += 1;
    }
    v
};

/// (numerator, denominator) of a `SIGS` entry.
pub fn sig(i: f32) -> (u32, u32) {
    let s = SIGS[(i.round().max(0.0) as usize).min(SIGS.len() - 1)];
    let (n, d) = s.split_once('/').unwrap_or(("4", "4"));
    (n.parse().unwrap_or(4), d.parse().unwrap_or(4))
}

/// The `SIGS` entry for a bar of `beats` quarter notes (4/4 when none fits).
pub fn sig_index(num: u32, den: u32) -> f32 {
    SIGS.iter().position(|s| *s == format!("{num}/{den}")).or_else(|| {
        let b = super::tempo::bar_beats(num, den);
        (0..SIGS.len()).find(|&i| (sig_bar(i as f32) - b).abs() < 1e-9)
    }).unwrap_or(2) as f32
}

fn sig_bar(i: f32) -> f64 {
    let (n, d) = sig(i);
    super::tempo::bar_beats(n, d)
}

fn beat_label(v: f32) -> String {
    if v < 0.5 { "last".into() } else { format!("{}", v.round() as i32) }
}

fn octave_label(v: f32) -> String {
    format!("{:+}", v.round() as i32).replace("+0", "0")
}

impl NoteFn {
    pub const ALL: [NoteFn; 28] = [
        Self::Quantize, Self::Humanize, Self::Strum, Self::Flam, Self::Arpeggiate, Self::Chop, Self::Velocity, Self::Length, Self::Reverse, Self::Mirror,
        Self::Meter, Self::Swing, Self::Stretch, Self::ChangeScale, Self::Lfo,
        Self::Join, Self::Repeat, Self::Unison, Self::Transform, Self::Timing, Self::Ramp, Self::Polish, Self::Bake, Self::Steps, Self::Voicing, Self::Just, Self::Glide, Self::Oscillator,
    ];

    /// The menu it is in.
    pub fn group(self) -> &'static str {
        match self {
            Self::Quantize | Self::Humanize | Self::Swing | Self::Stretch | Self::Meter | Self::Timing => "Time",
            Self::Strum | Self::Flam | Self::Arpeggiate | Self::Chop | Self::Velocity | Self::Length | Self::Join | Self::Repeat | Self::Unison | Self::Oscillator => "Notes",
            Self::Reverse | Self::Mirror | Self::ChangeScale | Self::Transform | Self::Voicing | Self::Just | Self::Glide => "Pitch and chords",
            Self::Lfo | Self::Ramp | Self::Polish | Self::Bake | Self::Steps => "Lines and curves",
        }
    }
    pub const GROUPS: [&'static str; 4] = ["Notes", "Time", "Pitch and chords", "Lines and curves"];

    /// Look a tool up by its name (case and spaces ignored; the first word is enough).
    pub fn from_name(name: &str) -> Option<NoteFn> {
        let norm = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
        let n = norm(name);
        Self::ALL.into_iter().find(|f| norm(f.name()) == n || norm(f.name().split(' ').next().unwrap_or("")) == n || norm(&format!("{f:?}")) == n)
    }

    /// Tools that change where notes are in time (and so the clip's length).
    pub fn moves_time(self) -> bool {
        matches!(self, Self::Meter | Self::Stretch)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Quantize => "Quantize",
            Self::Humanize => "Humanize",
            Self::Strum => "Strum",
            Self::Flam => "Flam",
            Self::Arpeggiate => "Arpeggiate",
            Self::Chop => "Chop",
            Self::Velocity => "Velocity",
            Self::Length => "Length (staccato / legato)",
            Self::Reverse => "Reverse",
            Self::Mirror => "Mirror pitches",
            Self::Meter => "Time signature (4/4 to 3/4…)",
            Self::Swing => "Swing / straighten",
            Self::Stretch => "Half / double time",
            Self::ChangeScale => "Change scale (major to minor…)",
            Self::Lfo => "LFO (pitch, pressure, slide, pan)",
            Self::Join => "Join",
            Self::Repeat => "Repeat",
            Self::Unison => "Unison",
            Self::Transform => "Transform pitches",
            Self::Timing => "Timing",
            Self::Ramp => "Ramp (pitch, pressure, slide, pan)",
            Self::Polish => "Polish a take",
            Self::Bake => "Bake vibrato",
            Self::Steps => "Steps (lines to plain notes)",
            Self::Voicing => "Voicing of chords",
            Self::Just => "Just intonation",
            Self::Glide => "Glide to the next chord",
            Self::Oscillator => "Oscillator (pulses at the pitch)",
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            Self::Quantize => "Pull note starts (and ends) toward the grid, with swing on every other step",
            Self::Humanize => "Small random shifts of timing, length and velocity (the same every time for the same seed)",
            Self::Strum => "Spread each chord's notes in time, like a strummed guitar",
            Self::Flam => "Add a quieter grace note just before each note",
            Self::Arpeggiate => "Turn held chords into arpeggios on a grid",
            Self::Chop => "Cut every note into repeats: stutters and retriggers",
            Self::Velocity => "Set, scale, or ramp velocities across the selection (crescendo / diminuendo)",
            Self::Length => "Scale note lengths (staccato), or stretch them up to the next note (legato), at most a beat or a bar if you like",
            Self::Reverse => "Play the notes backwards in time",
            Self::Mirror => "Flip pitches upside down around a centre key",
            Self::Meter => "Rewrite bars from one time signature to another: drop (or repeat) a beat of every bar, or squeeze / stretch whole bars. Bars count from the clip start",
            Self::Swing => "Move every other step later (swing, shuffle) or back (straighten a swung part): 50% is straight, 66% a triplet shuffle, 75% dotted",
            Self::Stretch => "Scale time: 200% is half-time, 50% double-time (from the first selected note, or the clip start)",
            Self::ChangeScale => "Move each note to the same degree of another scale or key: major to minor, C to A minor…; notes outside the first scale keep their offset",
            Self::Lfo => "Write waves into every note, on top of its pitch line or its pressure, slide or pan curve; speed and depth can change over the note",
            Self::Join => "Make one long note of notes that follow each other, gliding from pitch to pitch; in chords every voice goes on to the nearest note",
            Self::Repeat => "Play the selected notes again and again, some steps higher or lower each time if you like",
            Self::Unison => "Stack voices on every note, a little out of tune and spread to the sides",
            Self::Transform => "Widen or narrow the intervals, tilt the phrase up or down, move it, make the pitch lines deeper or flatter",
            Self::Timing => "Shift notes, lengthen or shorten them, speed the phrase up or slow it down towards its end",
            Self::Ramp => "A way from one value to another, over the whole phrase or over every note",
            Self::Polish => "Steady the pitch lines of sung or recorded notes: pull them to the note, calm the wobble, leave out points",
            Self::Bake => "Write vibrato into the pitch line as points, to edit it by hand",
            Self::Steps => "Play pitch lines as plain notes: one for every key they pass, or one for every step of the grid",
            Self::Voicing => "Lay chords out another way: inversions, dropped voices, open voicings, or as close as possible to the chord before",
            Self::Just => "Tune notes to pure ratios with the lowest note sounding under them, or with the key",
            Self::Glide => "Each voice of a chord slides to its note in the next one",
            Self::Oscillator => "Start the sound again so fast that the repeats become the pitch: hundreds of tiny notes a second, following slides and pitch lines. For the same sound on every key, turn off Keys in the sampler",
        }
    }

    pub fn params(self) -> &'static [ParamDesc] {
        match self {
            Self::Quantize => {
                const P: &[ParamDesc] = &[lin("Strength", 0.0, 100.0, 100.0, "%"), lin("Swing", 0.0, 100.0, 0.0, "%"), toggle("Ends too", false)];
                P
            }
            Self::Humanize => {
                const P: &[ParamDesc] = &[lin("Timing", 0.0, 50.0, 10.0, "ms"), lin("Length", 0.0, 50.0, 10.0, "%"), lin("Velocity", 0.0, 40.0, 10.0, ""), lin("Seed", 1.0, 99.0, 1.0, "")];
                P
            }
            Self::Strum => {
                const P: &[ParamDesc] = &[lin("Time", 1.0, 200.0, 30.0, "ms"), choice("Direction", &["Up", "Down", "Alternate"], 0.0), lin("Curve", -1.0, 1.0, 0.0, ""), toggle("Keep ends", true)];
                P
            }
            Self::Flam => {
                const P: &[ParamDesc] = &[lin("Before", 5.0, 120.0, 30.0, "ms"), lin("Velocity", 10.0, 100.0, 60.0, "%")];
                P
            }
            Self::Arpeggiate => {
                const P: &[ParamDesc] = &[choice("Rate", &["1/4", "1/8", "1/8T", "1/16", "1/16T", "1/32"], 3.0), choice("Pattern", &["Up", "Down", "Up and down", "Random", "As played"], 0.0), lin("Gate", 10.0, 100.0, 90.0, "%"), lin("Octaves", 1.0, 4.0, 1.0, ""), lin("Glide", 0.0, 100.0, 0.0, "%"), toggle("Keep the lines", false)];
                P
            }
            Self::Chop => {
                const P: &[ParamDesc] = &[choice("Rate", &["1/4", "1/8", "1/8T", "1/16", "1/16T", "1/32", "1/64"], 3.0), lin("Gate", 10.0, 100.0, 80.0, "%"), lin("Fade", -100.0, 100.0, 0.0, "%"), lin("Fade curve", -1.0, 1.0, 0.0, ""), lin("Speed at the end", 25.0, 400.0, 100.0, "%"), lin("Gate at the end", 10.0, 400.0, 100.0, "%"), choice("Rhythm", RHYTHM_NAMES, 0.0)];
                P
            }
            Self::Velocity => {
                const P: &[ParamDesc] = &[choice("Mode", &["Set", "Scale", "Ramp"], 2.0), lin("Value / from", 1.0, 127.0, 40.0, ""), lin("To", 1.0, 127.0, 120.0, ""), lin("Curve", -1.0, 1.0, 0.0, "")];
                P
            }
            Self::Length => {
                const P: &[ParamDesc] = &[choice("Mode", &["Scale", "Legato"], 0.0), lin("Amount", 5.0, 400.0, 50.0, "%"), choice("Legato longest", &["No limit", "1/2 beat", "1 beat", "2 beats", "1 bar (4 beats)"], 0.0)];
                P
            }
            Self::Reverse => {
                const P: &[ParamDesc] = &[toggle("Curves too", true)];
                P
            }
            Self::Join => {
                const P: &[ParamDesc] = &[lin("Longest gap", 0.0, 4.0, 0.5, "beats"), lin("Glide", 0.0, 1.0, 0.1, "beats")];
                P
            }
            Self::Repeat => {
                const P: &[ParamDesc] = &[lin("Times", 1.0, 32.0, 1.0, ""), lin("Steps each time", -24.0, 24.0, 0.0, "")];
                P
            }
            Self::Unison => {
                const P: &[ParamDesc] = &[lin("Voices", 2.0, 9.0, 3.0, ""), lin("Detune", 0.0, 100.0, 12.0, "cents"), lin("Width", 0.0, 100.0, 60.0, "%"), lin("Level", 10.0, 100.0, 80.0, "%")];
                P
            }
            Self::Transform => {
                const P: &[ParamDesc] = &[lin("Intervals", -200.0, 300.0, 100.0, "%"), lin("Tilt", -24.0, 24.0, 0.0, "st"), lin("Move", -48.0, 48.0, 0.0, "steps"), lin("Lines", 0.0, 300.0, 100.0, "%"), toggle("Stay in the key", false)];
                P
            }
            Self::Timing => {
                const P: &[ParamDesc] = &[lin("Shift", -200.0, 200.0, 0.0, "ms"), lin("Longer", -200.0, 200.0, 0.0, "ms"), lin("Speed up", -1.0, 1.0, 0.0, "")];
                P
            }
            Self::Ramp => {
                const P: &[ParamDesc] = &[choice("On", ON, 1.0), lin("From", -100.0, 100.0, 0.0, "%"), lin("To", -100.0, 100.0, 100.0, "%"), lin("Curve", -1.0, 1.0, 0.0, ""), choice("Over", &["The phrase", "Every note"], 0.0), lin("Pitch range", 0.1, 48.0, 12.0, "st")];
                P
            }
            Self::Polish => {
                const P: &[ParamDesc] = &[lin("Pull to the note", 0.0, 100.0, 80.0, "%"), lin("Wobble", 0.0, 200.0, 50.0, "%"), lin("Faster than", 20.0, 1000.0, 250.0, "ms"), lin("Simplify", 0.0, 50.0, 8.0, "cents")];
                P
            }
            Self::Bake => &[],
            Self::Steps => {
                const P: &[ParamDesc] = &[choice("A note for", &["Every key passed", "Every step"], 0.0), choice("Rate", &["1/4", "1/8", "1/8T", "1/16", "1/16T", "1/32", "1/64"], 3.0), lin("Shortest", 0.0, 500.0, 40.0, "ms"), toggle("In the key", true)];
                P
            }
            Self::Voicing => {
                const P: &[ParamDesc] = &[lin("Inversion", -4.0, 4.0, 0.0, ""), choice("Drop", &["None", "2nd from the top", "3rd from the top", "2nd and 4th"], 0.0), toggle("Open", false), toggle("Near the chord before", false)];
                P
            }
            Self::Just => {
                const P: &[ParamDesc] = &[choice("Ratios", &["Up to 5 (sweet thirds)", "Up to 7 (barbershop)", "Up to 11"], 0.0), choice("Over", &["The bass", "The key"], 0.0), lin("Amount", 0.0, 100.0, 100.0, "%")];
                P
            }
            Self::Glide => {
                const P: &[ParamDesc] = &[lin("Beats", 0.02, 8.0, 0.5, ""), lin("Curve", -1.0, 1.0, 0.0, ""), lin("Longest gap", 0.0, 4.0, 0.25, "beats")];
                P
            }
            Self::Oscillator => {
                const P: &[ParamDesc] = &[text("Octave", -6.0, 6.0, 0.0, octave_label), lin("A4", 300.0, 600.0, 440.0, "Hz"), lin("Pulse length", 1.0, 100.0, 100.0, "%")];
                P
            }
            Self::Mirror => {
                const P: &[ParamDesc] = &[toggle("Around the middle", true), lin("Centre key", 0.0, 127.0, 60.0, "")];
                P
            }
            Self::Meter => {
                const P: &[ParamDesc] = &[
                    choice("From", SIGS, 2.0),
                    choice("To", SIGS, 1.0),
                    choice("Mode", &["Drop / repeat a beat", "Squeeze / stretch bars"], 0.0),
                    text("Beat", 0.0, 16.0, 0.0, beat_label),
                    toggle("Set the song's signature", false),
                ];
                P
            }
            Self::Swing => {
                const P: &[ParamDesc] = &[choice("Rate", &["1/8", "1/16", "1/32"], 1.0), lin("From", 25.0, 80.0, 50.0, "%"), lin("To", 25.0, 80.0, 66.0, "%"), toggle("Move ends too", true)];
                P
            }
            Self::Stretch => {
                const P: &[ParamDesc] = &[lin("Amount", 25.0, 400.0, 200.0, "%"), toggle("Lengths too", true)];
                P
            }
            Self::ChangeScale => {
                const P: &[ParamDesc] = &[choice("From key", ROOTS, 0.0), choice("From scale", SCALES, 0.0), choice("To key", ROOTS, 0.0), choice("To scale", SCALES, 1.0)];
                P
            }
            Self::Lfo => {
                const P: &[ParamDesc] = &[
                    choice("On", ON, 0.0),
                    choice("Shape", &["Sine", "Triangle", "Saw up", "Saw down", "Square", "Random", "Pluck", "Drawn"], 0.0),
                    lin("Waves a beat", 0.1, 16.0, 2.0, ""),
                    lin("Speed at the end", 10.0, 400.0, 100.0, "%"),
                    lin("Depth", 0.0, 100.0, 50.0, "%"),
                    lin("Pitch range", 0.1, 24.0, 1.0, "st"),
                    lin("Depth at the start", 0.0, 100.0, 100.0, "%"),
                    lin("Depth at the end", 0.0, 100.0, 100.0, "%"),
                    lin("Middle", 0.0, 100.0, 50.0, "%"),
                    lin("Phase", 0.0, 100.0, 0.0, "%"),
                    lin("Seed", 1.0, 99.0, 1.0, ""),
                    // the drawn shape
                    lin("Point 1", -100.0, 100.0, 0.0, "%"),
                    lin("Point 2", -100.0, 100.0, 38.0, "%"),
                    lin("Point 3", -100.0, 100.0, 71.0, "%"),
                    lin("Point 4", -100.0, 100.0, 92.0, "%"),
                    lin("Point 5", -100.0, 100.0, 100.0, "%"),
                    lin("Point 6", -100.0, 100.0, 92.0, "%"),
                    lin("Point 7", -100.0, 100.0, 71.0, "%"),
                    lin("Point 8", -100.0, 100.0, 38.0, "%"),
                    lin("Point 9", -100.0, 100.0, 0.0, "%"),
                    lin("Point 10", -100.0, 100.0, -38.0, "%"),
                    lin("Point 11", -100.0, 100.0, -71.0, "%"),
                    lin("Point 12", -100.0, 100.0, -92.0, "%"),
                    lin("Point 13", -100.0, 100.0, -100.0, "%"),
                    lin("Point 14", -100.0, 100.0, -92.0, "%"),
                    lin("Point 15", -100.0, 100.0, -71.0, "%"),
                    lin("Point 16", -100.0, 100.0, -38.0, "%"),
                ];
                P
            }
        }
    }

    pub fn defaults(self) -> Vec<f32> {
        self.params().iter().map(|p| p.default).collect()
    }
}

/// Beats per step of a rate choice.
fn rate(i: f32) -> f64 {
    [1.0, 0.5, 1.0 / 3.0, 0.25, 1.0 / 6.0, 0.125, 0.0625][(i.round() as usize).min(6)]
}

/// A deterministic random number in -1..1.
fn rnd(seed: u64, i: u64) -> f64 {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ i.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 29;
    (x >> 11) as f64 / (1u64 << 52) as f64 - 1.0
}

/// A curve over 0..1: 0 straight, + eases in (slow start), - eases out.
fn curve(t: f64, c: f64) -> f64 {
    if c.abs() < 1e-6 {
        t
    } else {
        t.clamp(0.0, 1.0).powf(2f64.powf(c * 2.0))
    }
}

/// A wave of the LFO tool (-1..1) after `x` waves.
fn wave(shape: usize, x: f64, seed: u64, drawn: &[f64; DRAWN]) -> f64 {
    let f = x.rem_euclid(1.0);
    match shape {
        0 => (f * std::f64::consts::TAU).sin(),
        1 => 1.0 - 4.0 * ((f + 0.25).rem_euclid(1.0) - 0.5).abs(),
        2 => 2.0 * f - 1.0,
        3 => 1.0 - 2.0 * f,
        4 => if f < 0.5 { 1.0 } else { -1.0 },
        5 => rnd(seed, x.floor() as i64 as u64),
        7 => {
            let (i, k) = ((f * DRAWN as f64) as usize % DRAWN, (f * DRAWN as f64).fract());
            drawn[i] + (drawn[(i + 1) % DRAWN] - drawn[i]) * k
        }
        _ => 2.0 * (-5.0 * f).exp() - 1.0,
    }
}

/// The curve that an LFO with settings `p` makes of `old` on `n`.
fn lfo_curve(n: &Note, p: &dyn Fn(usize) -> f64, old: &[bend::Point]) -> Vec<bend::Point> {
    use super::bend::Point;
    let on = on(p(0));
    let (shape, speed, end) = (p(1).round() as usize, p(2), p(3) / 100.0);
    // the scale of a full wave, and where the curve is without one
    let (scale, middle, tight) = match on {
        None => (p(5), 0.0, 3.0),
        Some(e) => {
            let (lo, hi) = e.range();
            ((hi - lo) as f64 / 2.0, lo as f64 + (hi - lo) as f64 * p(8) / 100.0, 1.0)
        }
    };
    let len = n.len.max(1e-6);
    // the speed goes evenly from the first to the last
    let waves = |t: f64| speed * (t + (end - 1.0) * t * t / (2.0 * len)) + p(9) / 100.0;
    let drawn: [f64; DRAWN] = std::array::from_fn(|i| p(LFO_DRAWN + i) / 100.0);
    let at = |t: f64, x: f64| {
        let depth = p(4) / 100.0 * (p(6) + (p(7) - p(6)) * t / len) / 100.0;
        let v = bend::value(old, t).map_or(middle, |v| v as f64) + wave(shape, x, p(10) as u64, &drawn) * depth * scale;
        Point { t, semis: on.map_or(v, |e| v.clamp(e.range().0 as f64, e.range().1 as f64)) as f32, curve: 0.0 }
    };
    let steps = ((waves(len) - waves(0.0)) * 32.0).ceil().clamp(16.0, (bend::MAX_POINTS / 2 - 1) as f64) as usize;
    let jumps = matches!(shape, 2..=6);
    let mut line: Vec<Point> = Vec::with_capacity(steps * 2);
    for i in 0..=steps {
        let t = len * i as f64 / steps as f64;
        let x = waves(t);
        if let Some(l) = line.last().map(|l| l.t).filter(|_| jumps) {
            // where the wave jumps between two steps, a point on each side of it
            let parts = if shape == 4 { 2.0 } else { 1.0 };
            let (a, edge) = (waves(l), (x * parts).floor() / parts);
            if edge > a && edge <= x {
                let te = l + (t - l) * (edge - a) / (x - a);
                let gap = ((t - l) * 0.02).min(1e-4);
                line.push(at((te - gap).max(l), edge - 1e-9));
                line.push(at(te, edge));
            }
        }
        if line.last().is_none_or(|l| l.t < t) {
            line.push(at(t, x));
        }
    }
    bend::simplify(&line, tight)
}

/// Where the points of the LFO's drawn shape are in its settings, and how many.
pub const LFO_DRAWN: usize = 11;
pub const DRAWN: usize = 16;

fn curve_on(n: &Note, params: &[f32]) -> Vec<bend::Point> {
    match on(params.first().copied().unwrap_or(0.0) as f64) {
        None => bend::line_of(n),
        Some(e) => n.bend.as_ref().map_or(Vec::new(), |b| b.curve(e).clone()),
    }
}

/// The LFOs in `n`'s curves that weren't edited since they were written.
pub fn lfos(n: &Note) -> Vec<bend::Made> {
    let Some(b) = &n.bend else { return Vec::new() };
    let same = |m: &&bend::Made| {
        let (now, then) = (curve_on(n, &m.params), lfo_curve(n, &setting(&m.params), &m.before));
        now.len() == then.len() && now.iter().zip(&then).all(|(a, b)| (a.t - b.t).abs() < 1e-6 && (a.semis - b.semis).abs() < 1e-4)
    };
    b.made.iter().filter(same).cloned().collect()
}

fn setting(params: &[f32]) -> impl Fn(usize) -> f64 + '_ {
    |i| params.get(i).copied().unwrap_or_else(|| NoteFn::Lfo.params()[i].default) as f64
}

/// Writes an LFO over the curve `before` of `n`, and remembers it.
pub fn write_lfo(n: &mut Note, params: &[f32], before: Vec<bend::Point>) {
    let line = lfo_curve(n, &setting(params), &before);
    n.bend = match on(params.first().copied().unwrap_or(0.0) as f64) {
        None => bend::with_line(n, line),
        Some(e) => bend::with_curve(n, e, line),
    };
    if let Some(b) = n.bend.as_mut().map(std::sync::Arc::make_mut) {
        b.made.retain(|m| m.params.first() != params.first());
        b.made.push(bend::Made { params: params.to_vec(), before });
    }
}

/// An LFO on `n`: in place of the one that is there, or on top of what was drawn.
fn lfo(n: &mut Note, params: &[f32]) {
    let before = lfos(n).into_iter().find(|m| m.params.first() == params.first()).map_or_else(|| curve_on(n, params), |m| m.before);
    write_lfo(n, params, before);
}

/// `apply` to the notes of a clip at `place` (its start and offset) in the song. Also says how
/// many notes there was no room to change.
pub fn apply_at(f: NoteFn, p: &[f32], notes: &[Note], grid: f64, tempo: &Tempo, place: (f64, f64), ks: &KeyScale) -> (Vec<Note>, usize) {
    match f {
        NoteFn::Oscillator => pulse::write(p, notes, pulse::Clock { tempo, zero: place.0 - place.1 }),
        _ => (apply(f, p, notes, grid, tempo.bpm(place.0) / 60.0, ks), 0),
    }
}

/// Apply `f` to the notes where `mask` is true (all of them when none is); returns the new
/// list (notes may be added or removed). `grid` is the piano roll snap in beats; `bps` the
/// beats per second (for ms values), `ks` the song's tuning.
pub fn apply(f: NoteFn, p: &[f32], notes: &[Note], grid: f64, bps: f64, ks: &KeyScale) -> Vec<Note> {
    let all_params: Vec<f32> = f.params().iter().enumerate().map(|(i, d)| p.get(i).copied().unwrap_or(d.default)).collect();
    let p = |i: usize| all_params[i] as f64;
    let any = notes.iter().any(|n| n.selected);
    let (mut work, keep): (Vec<Note>, Vec<Note>) = notes.iter().cloned().partition(|n| !any || n.selected);
    let ms = |v: f64| v / 1000.0 * bps;
    let grid = if grid > 0.0 { grid } else { 0.25 };
    match f {
        // (at one tempo: `apply_at` follows the song's)
        NoteFn::Oscillator => {
            let tempo = Tempo::new(bps * 60.0, 4, &Default::default());
            return pulse::write(&all_params, notes, pulse::Clock { tempo: &tempo, zero: 0.0 }).0;
        }
        NoteFn::Quantize => {
            let (strength, swing, ends) = (p(0) / 100.0, p(1) / 100.0, p(2) > 0.5);
            let q = |b: f64| {
                let k = (b / grid).round();
                // every other step moves later by up to half a step
                k * grid + if (k as i64).rem_euclid(2) == 1 { swing * grid * 0.5 } else { 0.0 }
            };
            for n in work.iter_mut() {
                let end = n.start + n.len;
                n.start = (n.start + (q(n.start) - n.start) * strength).max(0.0);
                n.len = if ends { ((end + (q(end) - end) * strength) - n.start).max(grid * 0.25) } else { (end - n.start).max(1.0 / 64.0) };
            }
        }
        NoteFn::Humanize => {
            let seed = p(3) as u64;
            for (i, n) in work.iter_mut().enumerate() {
                let i = i as u64 * 3;
                n.start = (n.start + rnd(seed, i) * ms(p(0))).max(0.0);
                n.len = (n.len * (1.0 + rnd(seed, i + 1) * p(1) / 100.0)).max(1.0 / 64.0);
                n.vel = (n.vel as f64 + rnd(seed, i + 2) * p(2)).round().clamp(1.0, 127.0) as u8;
            }
        }
        NoteFn::Strum => {
            let (time, dir, c, keep_ends) = (ms(p(0)), p(1).round() as usize, p(2), p(3) > 0.5);
            // chords: notes starting together (within a 64th)
            work.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
            let mut i = 0;
            let mut chord = 0;
            while i < work.len() {
                let mut j = i + 1;
                while j < work.len() && work[j].start - work[i].start < 1.0 / 64.0 {
                    j += 1;
                }
                let n = j - i;
                let down = dir == 1 || (dir == 2 && chord % 2 == 1);
                for k in 0..n {
                    let pos = if down { n - 1 - k } else { k };
                    let t = if n > 1 { curve(pos as f64 / (n - 1) as f64, c) } else { 0.0 };
                    let note = &mut work[i + k];
                    let end = note.start + note.len;
                    note.start += t * time;
                    note.len = if keep_ends { (end - note.start).max(1.0 / 64.0) } else { note.len };
                }
                chord += 1;
                i = j;
            }
        }
        NoteFn::Flam => {
            let (before, vel) = (ms(p(0)), p(1) / 100.0);
            let graces: Vec<Note> = work.iter().map(|n| Note { start: (n.start - before).max(0.0), len: before.min(n.len), vel: ((n.vel as f64 * vel).round() as u8).max(1), ..n.part(0.0, before.min(n.len)) }).collect();
            work.extend(graces);
        }
        NoteFn::Arpeggiate => {
            let (step, pat, gate, octaves) = (rate(p(0) as f32), p(1).round() as usize, p(2) / 100.0, p(3).round().max(1.0) as i32);
            let mut out = Vec::new();
            if let (Some(start), Some(end)) = (work.iter().map(|n| n.start).reduce(f64::min), work.iter().map(|n| n.start + n.len).reduce(f64::max)) {
                let mut k = (start / step + 1e-9).floor() as i64;
                let mut idx = 0u64;
                while (k as f64) * step < end - 1e-9 {
                    let t0 = k as f64 * step;
                    let mut held: Vec<&Note> = work.iter().filter(|n| n.start < t0 + step - 1e-9 && n.start + n.len > t0 + 1e-9).collect();
                    if !held.is_empty() {
                        if pat != 4 {
                            held.sort_by(|a, b| a.pitch().total_cmp(&b.pitch()));
                        }
                        // the held notes over the octaves
                        let seq: Vec<(i32, &Note)> = (0..octaves).flat_map(|o| held.iter().map(move |n| (o, *n))).collect();
                        let m = seq.len();
                        let i = match pat {
                            1 => m - 1 - (idx as usize % m),
                            2 if m > 1 => {
                                let period = 2 * m - 2;
                                let i = idx as usize % period;
                                if i < m { i } else { period - i }
                            }
                            3 => ((rnd(7, idx) + 1.0) * 0.5 * m as f64) as usize % m,
                            _ => idx as usize % m,
                        };
                        let (o, src) = seq[i];
                        let mut n = Note { start: t0.max(start), len: step * gate, key: src.key, tune: src.tune, vel: src.vel, selected: held[0].selected, slide: false, ..Default::default() };
                        if p(5) > 0.5 && src.bend.is_some() {
                            // the part of its line that would be heard now
                            n.bend = src.part((n.start - src.start).max(0.0), n.len).bend;
                        }
                        n.octave(o);
                        out.push(n);
                        idx += 1;
                    }
                    k += 1;
                }
            }
            if p(4) > 0.0 {
                // every step slides into the next over its last part
                let next: Vec<Option<f64>> = (0..out.len()).map(|i| out.get(i + 1).map(|m: &Note| m.pitch())).collect();
                for (n, to) in out.iter_mut().zip(next) {
                    if let Some(to) = to {
                        let from = n.len * (1.0 - p(4) / 100.0);
                        let line = bend::line_of(n);
                        let a = bend::Point { t: from, semis: bend::value(&line, from).unwrap_or(0.0), curve: 0.0 };
                        let b = bend::Point { t: n.len, semis: (to - n.pitch()) as f32, curve: 0.0 };
                        n.bend = bend::with_line(n, bend::redraw(&line, &[a, b]));
                    }
                }
            }
            work = out;
        }
        NoteFn::Chop => {
            let (step, gate, fade) = (rate(p(0) as f32), p(1) / 100.0, p(2) / 100.0);
            let (bow, end_speed, end_gate) = (p(3), p(4) / 100.0, p(5) / 100.0);
            let rhythm = RHYTHMS[(p(6).round().max(0.0) as usize).min(RHYTHMS.len() - 1)].1;
            let mut out = Vec::new();
            for n in &work {
                // where the pieces start; faster (or slower) towards the end
                let (mut at, mut cuts) = (0.0, Vec::new());
                while at < n.len - 1e-9 && cuts.len() < 4096 {
                    let speed = 1.0 + (end_speed - 1.0) * at / n.len;
                    let size = step * rhythm[cuts.len() % rhythm.len()] / speed;
                    cuts.push((at, size));
                    at += size;
                }
                if out.len() + cuts.len() > noteshape::MAX_NOTES {
                    out.push(n.clone());
                    continue;
                }
                let count = cuts.len();
                for (i, (at, size)) in cuts.into_iter().enumerate() {
                    let t = if count > 1 { i as f64 / (count - 1) as f64 } else { 0.0 };
                    let gate = (gate * (1.0 + (end_gate - 1.0) * t)).clamp(0.01, 1.0);
                    let len = (size * gate).min(n.len - at);
                    if len <= 1e-6 {
                        continue;
                    }
                    // fade > 0: louder towards the end, < 0: dies away
                    let t = curve(t, bow);
                    let g = if fade >= 0.0 { 1.0 - fade * (1.0 - t) } else { 1.0 + fade * t };
                    out.push(Note { vel: ((n.vel as f64 * g).round() as u8).max(1), ..n.part(at, len) });
                }
            }
            work = out;
        }
        NoteFn::Velocity => {
            let (mode, a, b, c) = (p(0).round() as usize, p(1), p(2), p(3));
            let (t0, t1) = (work.iter().map(|n| n.start).fold(f64::MAX, f64::min), work.iter().map(|n| n.start).fold(f64::MIN, f64::max));
            for n in work.iter_mut() {
                let v = match mode {
                    0 => a,
                    1 => n.vel as f64 * a / 64.0,
                    _ => {
                        let t = if t1 > t0 { (n.start - t0) / (t1 - t0) } else { 0.0 };
                        a + (b - a) * curve(t, c)
                    }
                };
                n.vel = v.round().clamp(1.0, 127.0) as u8;
            }
        }
        NoteFn::Length => {
            let (legato, amt) = (p(0) > 0.5, p(1) / 100.0);
            let cap = [f64::INFINITY, 0.5, 1.0, 2.0, 4.0][(p(2).round().max(0.0) as usize).min(4)];
            let starts: Vec<f64> = work.iter().map(|n| n.start).collect();
            for n in work.iter_mut() {
                if legato {
                    if let Some(next) = starts.iter().copied().filter(|s| *s > n.start + 1e-9).reduce(f64::min) {
                        // fill the gap, but no further than the longest (a longer note keeps its length up to the next one)
                        let fill = (next - n.start).min(cap.max(n.len));
                        n.len = (fill * amt.min(1.0)).max(1.0 / 64.0);
                    }
                } else {
                    n.len = (n.len * amt).max(1.0 / 64.0);
                }
            }
        }
        NoteFn::Lfo => {
            for n in work.iter_mut().filter(|n| !n.slide) {
                lfo(n, &all_params);
            }
        }
        NoteFn::Join => work = noteshape::join(work, p(0), p(1)),
        NoteFn::Repeat => work = noteshape::repeat(work, p(0).round() as usize, p(1).round() as i32, grid, ks),
        NoteFn::Unison => work = noteshape::unison(work, p(0).round() as usize, p(1), p(2) / 100.0, p(3) / 100.0),
        NoteFn::Transform => noteshape::transform(&mut work, &noteshape::Transform { pitch: p(0) / 100.0, tilt: p(1), steps: p(2).round(), lines: p(3) / 100.0, in_key: p(4) > 0.5 }, ks),
        NoteFn::Timing => noteshape::timing(&mut work, ms(p(0)), ms(p(1)), |x| curve(x, -p(2))),
        NoteFn::Ramp => {
            let on = on(p(0));
            let v = |x: f64| on.map_or(x / 100.0 * p(5), |e| (x / 100.0).clamp(e.range().0 as f64, e.range().1 as f64));
            noteshape::ramp(&mut work, on, v(p(1)), v(p(2)), p(4) > 0.5, |x| curve(x, p(3)));
        }
        NoteFn::Polish => work.iter_mut().for_each(|n| noteshape::polish(n, p(0) / 100.0, p(1) / 100.0, ms(p(2)), p(3))),
        NoteFn::Bake => work.iter_mut().for_each(|n| noteshape::bake_vibrato(n, bps)),
        NoteFn::Steps => work = work.iter().flat_map(|n| noteshape::steps(n, (p(0) > 0.5).then(|| rate(p(1) as f32)), ms(p(2)), p(3) > 0.5, bps, ks)).collect(),
        NoteFn::Voicing => {
            let drop: &[usize] = [&[][..], &[1], &[2], &[1, 3]][(p(1).round().max(0.0) as usize).min(3)];
            noteshape::voicing(&mut work, p(0).round() as i32, drop, p(2) > 0.5, p(3) > 0.5);
        }
        NoteFn::Glide => noteshape::glide(&mut work, p(0), p(1), p(2)),
        NoteFn::Just => noteshape::just(&mut work, p(0).round() as usize, p(1) > 0.5, p(2) / 100.0, ks),
        NoteFn::Reverse => {
            let (t0, t1) = (work.iter().map(|n| n.start).fold(f64::MAX, f64::min), work.iter().map(|n| n.start + n.len).fold(f64::MIN, f64::max));
            for n in work.iter_mut() {
                n.start = t0 + (t1 - (n.start + n.len));
                if p(0) > 0.5 {
                    n.bend = n.bend.take().and_then(|b| b.reversed(n.len).clean()).map(std::sync::Arc::new);
                }
            }
        }
        NoteFn::Mirror => {
            let centre = if p(0) > 0.5 {
                let (lo, hi) = work.iter().fold((127.0f64, 0.0f64), |(lo, hi), n| (lo.min(n.pitch()), hi.max(n.pitch())));
                (lo + hi) / 2.0
            } else {
                p(1).round()
            };
            for n in work.iter_mut() {
                n.set_pitch(2.0 * centre - n.pitch());
                if let Some(b) = n.bend.as_mut().map(std::sync::Arc::make_mut) {
                    b.points.iter_mut().for_each(|p| p.semis = -p.semis);
                }
            }
        }
        NoteFn::Meter => {
            let mut out = Vec::new();
            for n in &work {
                for (start, len) in meter_map(p(0), p(1), p(2), p(3), n.start, n.len) {
                    let mut m = n.clone();
                    m.start = start;
                    m.stretch_to(len);
                    out.push(m);
                }
            }
            work = out;
        }
        NoteFn::Swing => {
            let step = [0.5, 0.25, 0.125][(p(0).round().max(0.0) as usize).min(2)];
            let (from, to, ends) = (p(1) / 100.0, p(2) / 100.0, p(3) > 0.5);
            let warp = |t: f64| {
                let pair = 2.0 * step;
                let k = (t / pair + 1e-9).floor();
                let x = (t - k * pair).max(0.0);
                let (a, b) = (from * pair, to * pair);
                k * pair + if x < a { x * b / a } else { b + (x - a) * (pair - b) / (pair - a) }
            };
            for n in work.iter_mut() {
                let end = n.start + n.len;
                n.start = warp(n.start);
                if ends {
                    n.len = (warp(end) - n.start).max(1.0 / 64.0);
                }
            }
        }
        NoteFn::Stretch => {
            let (k, lens) = (p(0) / 100.0, p(1) > 0.5);
            let at = if any { work.iter().map(|n| n.start).fold(f64::MAX, f64::min) } else { 0.0 };
            for n in work.iter_mut() {
                n.start = at + (n.start - at) * k;
                if lens {
                    n.stretch_to((n.len * k).max(1.0 / 64.0));
                }
            }
        }
        NoteFn::ChangeScale => {
            let edo = ks.edo as i32;
            let scale = |i: f64| -> Vec<i32> {
                let i = (i.round().max(0.0) as usize).min(SCALES.len() - 1);
                let set = if i < USUAL.len() { scale_steps(Scale::ALL[1 + i], ks.edo) } else { NAMED[i - USUAL.len()].set(ks.edo) };
                set.iter().collect()
            };
            let (r1, s1, r2, s2) = (key_row(p(0).round() as i32, ks.edo), scale(p(1)), key_row(p(2).round() as i32, ks.edo), scale(p(3)));
            // the new root nearest the old one
            let shift = (r2 - r1 + edo / 2).rem_euclid(edo) - edo / 2;
            for n in work.iter_mut() {
                let at = ks.row_of(n);
                let rel = at.round() as i32 - r1;
                let (oct, pc) = (rel.div_euclid(edo), rel.rem_euclid(edo));
                let deg = s1.iter().rposition(|&i| i <= pc).unwrap_or(0);
                let off = pc - s1[deg];
                let d2 = if s1.len() == s2.len() { deg } else { ((deg * s2.len()) as f64 / s1.len() as f64).round() as usize % s2.len() };
                let to = (r1 + shift + oct * edo + s2[d2] + off).clamp(0, max_row(ks.edo));
                ks.set_row(n, to as f64 + at - at.round());
            }
        }
    }
    let mut all = keep;
    all.extend(work);
    all.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
    all
}

/// The clip length after a tool that moves time (`None`: unchanged). `all` is true when the
/// tool works on every note (no selection).
pub fn new_len(f: NoteFn, p: &[f32], len: f64, all: bool) -> Option<f64> {
    let p = |i: usize| p.get(i).copied().unwrap_or_else(|| f.params()[i].default);
    match f {
        NoteFn::Meter => {
            let (fb, tb) = (sig_bar(p(0)), sig_bar(p(1)));
            Some(((len / fb - 1e-9).ceil().max(1.0) * tb).max(tb))
        }
        NoteFn::Stretch if all => Some((len * p(0) as f64 / 100.0).max(0.25)),
        _ => None,
    }
}

/// Where a point in time lands after a tool that moves time (bars counted from 0); used to
/// move whole clips along with their notes.
pub fn map_time(f: NoteFn, p: &[f32], t: f64) -> f64 {
    let p = |i: usize| p.get(i).copied().unwrap_or_else(|| f.params()[i].default) as f64;
    match f {
        NoteFn::Meter => meter_map(p(0), p(1), p(2), p(3), t, 0.0).first().map(|x| x.0).unwrap_or(t),
        NoteFn::Stretch => t * p(0) / 100.0,
        _ => t,
    }
}

/// A note (start, len) through the Meter tool: none (its beat was dropped), one, or more
/// (its beat repeats).
fn meter_map(from: f64, to: f64, mode: f64, beat: f64, start: f64, len: f64) -> Vec<(f64, f64)> {
    let ((_, fd), (_, td)) = (sig(from as f32), sig(to as f32));
    let (fb, tb) = (sig_bar(from as f32), sig_bar(to as f32));
    let bar = (start / fb + 1e-9).floor();
    let x = (start - bar * fb).max(0.0);
    if mode > 0.5 {
        let k = tb / fb;
        return vec![(bar * tb + x * k, (len * k).max(1.0 / 64.0))];
    }
    // drop or repeat whole beats (eighths when either signature counts them)
    let u = if fd == 8 || td == 8 { 0.5 } else { 1.0 };
    let (nf, nt) = ((fb / u).round() as usize, (tb / u).round() as usize);
    let pick = |n: usize| if beat < 0.5 { None } else { Some((beat.round() as usize).saturating_sub(1).min(n)) };
    let seq: Vec<usize> = if nt <= nf {
        let drop = nf - nt;
        let b = pick(nf - drop).unwrap_or(nf - drop);
        (0..nf).filter(|i| *i < b || *i >= b + drop).collect()
    } else {
        let b = pick(nf - 1).unwrap_or(nf - 1);
        (0..=b).chain(std::iter::repeat_n(b, nt - nf)).chain(b + 1..nf).collect()
    };
    let i = ((x / u + 1e-9).floor() as usize).min(nf - 1);
    let frac = x - i as f64 * u;
    let copies: Vec<usize> = seq.iter().enumerate().filter(|(_, s)| **s == i).map(|(j, _)| j).collect();
    let len = if copies.len() > 1 { len.min(u - frac).max(1.0 / 64.0) } else { len };
    copies.into_iter().map(|j| (bar * tb + j as f64 * u + frac, len)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(start: f64, len: f64, key: u8) -> Note {
        Note { start, len, key, vel: 100, selected: false, slide: false, ..Default::default() }
    }
    fn starts(v: &[Note]) -> Vec<(f64, u8)> {
        v.iter().map(|n| ((n.start * 1000.0).round() / 1000.0, n.key)).collect()
    }

    #[test]
    fn note_tools() {
        let f = |k: NoteFn, p: &[f32], notes: &[Note]| apply(k, p, notes, 0.25, 2.0, &KeyScale::default());
        // quantize: full strength, then swing pushes the off-step later
        let q = f(NoteFn::Quantize, &[100.0, 0.0, 0.0], &[n(0.06, 0.2, 60), n(0.27, 0.2, 62)]);
        assert_eq!(starts(&q), vec![(0.0, 60), (0.25, 62)]);
        let q = f(NoteFn::Quantize, &[100.0, 100.0, 0.0], &[n(0.26, 0.2, 62)]);
        assert_eq!(starts(&q), vec![(0.375, 62)]);
        let q = f(NoteFn::Quantize, &[50.0, 0.0, 0.0], &[n(0.1, 0.2, 60)]);
        assert_eq!(starts(&q), vec![(0.05, 60)]);
        // strum up: 30 ms at 2 beats/s = 0.06 beats over the chord, lowest first
        let chord = [n(1.0, 1.0, 60), n(1.0, 1.0, 64), n(1.0, 1.0, 67)];
        assert_eq!(starts(&f(NoteFn::Strum, &[30.0, 0.0, 0.0, 1.0], &chord)), vec![(1.0, 60), (1.03, 64), (1.06, 67)]);
        assert_eq!(starts(&f(NoteFn::Strum, &[30.0, 1.0, 0.0, 1.0], &chord)), vec![(1.0, 67), (1.03, 64), (1.06, 60)]);
        // arpeggiate a held chord in 16ths, up and down
        let a = f(NoteFn::Arpeggiate, &[3.0, 2.0, 90.0, 1.0], &chord);
        assert_eq!(a.iter().map(|n| n.key).collect::<Vec<_>>(), vec![60, 64, 67, 64]);
        // chop: a beat into 16ths that die away
        let c = f(NoteFn::Chop, &[3.0, 50.0, -100.0], &[n(0.0, 1.0, 60)]);
        assert_eq!(c.len(), 4);
        assert!(c[0].vel > c[3].vel && c.iter().all(|n| (n.len - 0.125).abs() < 1e-9));
        // flam adds a quiet grace note before
        let fl = f(NoteFn::Flam, &[30.0, 50.0], &[n(1.0, 0.5, 60)]);
        assert_eq!((starts(&fl), fl[0].vel), (vec![(0.94, 60), (1.0, 60)], 50));
        // velocity ramp (crescendo)
        let v = f(NoteFn::Velocity, &[2.0, 20.0, 120.0, 0.0], &[n(0.0, 0.1, 60), n(1.0, 0.1, 60), n(2.0, 0.1, 60)]);
        assert_eq!(v.iter().map(|n| n.vel).collect::<Vec<_>>(), vec![20, 70, 120]);
        // reverse and mirror
        assert_eq!(starts(&f(NoteFn::Reverse, &[], &[n(0.0, 1.0, 60), n(1.0, 0.5, 62)])), vec![(0.0, 62), (0.5, 60)]);
        assert_eq!(f(NoteFn::Mirror, &[1.0, 60.0], &[n(0.0, 1.0, 60), n(1.0, 1.0, 67)]).iter().map(|n| n.key).collect::<Vec<_>>(), vec![67, 60]);
        // only the selection changes
        let mut sel = [n(0.06, 0.2, 60), n(0.06, 0.2, 62)];
        sel[1].selected = true;
        assert_eq!(starts(&f(NoteFn::Quantize, &[100.0, 0.0, 0.0], &sel)), vec![(0.0, 62), (0.06, 60)]);
        // humanize is repeatable
        let h1 = f(NoteFn::Humanize, &[20.0, 10.0, 10.0, 3.0], &chord);
        assert_eq!(h1, f(NoteFn::Humanize, &[20.0, 10.0, 10.0, 3.0], &chord));
        assert_ne!(h1, chord.to_vec());
    }

    #[test]
    fn chops_arpeggios_and_reversed_lines() {
        let f = |k: NoteFn, p: &[f32], notes: &[Note]| apply(k, p, notes, 0.25, 2.0, &KeyScale::default());
        // 3-3-2 in eighths
        let c = f(NoteFn::Chop, &[1.0, 100.0, 0.0, 0.0, 100.0, 100.0, 3.0], &[n(0.0, 4.0, 60)]);
        assert_eq!(starts(&c).iter().map(|s| s.0).collect::<Vec<_>>(), [0.0, 0.75, 1.5, 2.0, 2.75, 3.5]);
        // faster and faster
        let c = f(NoteFn::Chop, &[0.0, 100.0, 0.0, 0.0, 400.0, 100.0, 0.0], &[n(0.0, 4.0, 60)]);
        assert!(c.len() > 6 && c.windows(2).all(|w| w[1].len <= w[0].len + 1e-9) && (c.iter().map(|n| n.len).sum::<f64>() - 4.0).abs() < 1e-9);
        // an arpeggio that glides: each step ends on the next one's pitch
        let a = f(NoteFn::Arpeggiate, &[3.0, 0.0, 100.0, 1.0, 50.0, 0.0], &[n(0.0, 1.0, 60), n(0.0, 1.0, 64)]);
        assert_eq!((a[0].bend.as_ref().unwrap().at(0.25, 0.0), a[0].bend.as_ref().unwrap().at(0.1, 0.0), a[1].bend.as_ref().unwrap().at(0.25, 0.0)), (4.0, 0.0, -4.0));
        // backwards, bow and all
        let mut x = n(0.0, 2.0, 60);
        x.bend = crate::daw::bend::with_line(&x, vec![crate::daw::bend::Point { t: 0.0, semis: 0.0, curve: 0.5 }, crate::daw::bend::Point { t: 2.0, semis: 4.0, curve: 0.0 }]);
        let r = f(NoteFn::Reverse, &[], std::slice::from_ref(&x));
        for t in [0.0, 0.3, 1.0, 1.7, 2.0] {
            assert!((r[0].bend.as_ref().unwrap().at(t, 0.0) - x.bend.as_ref().unwrap().at(2.0 - t, 0.0)).abs() < 1e-4);
        }
        // every tool copes with nothing, no length and slides
        for k in NoteFn::ALL {
            for notes in [vec![], vec![n(0.0, 0.0, 60)], vec![Note { slide: true, ..n(1.0, 1.0, 127) }, n(1.0, 1.0, 0)]] {
                assert!(f(k, &[], &notes).iter().all(|n| n.start.is_finite() && n.len.is_finite() && n.start >= 0.0), "{k:?}");
            }
        }
    }

    #[test]
    fn waves_on_notes() {
        use crate::daw::bend::{value, MAX_POINTS};
        use crate::plugins::Expr;
        let f = |p: &[f32], n: Note| apply(NoteFn::Lfo, p, &[n], 0.25, 2.0, &KeyScale::default()).remove(0);
        let d = NoteFn::Lfo.defaults();
        let with = |c: &[(usize, f32)]| {
            let mut p = d.clone();
            c.iter().for_each(|&(i, v)| p[i] = v);
            p
        };
        let note = Note { len: 4.0, key: 60, vel: 100, ..Default::default() };
        // the default: half a semitone up and down, twice a beat, on the pitch
        let b = f(&d, note.clone()).bend.unwrap();
        for (t, v) in [(0.0, 0.0), (0.125, 0.5), (0.375, -0.5), (3.625, 0.5)] {
            assert!((b.at(t, 0.0) - v).abs() < 0.04, "{t}: {}", b.at(t, 0.0));
        }
        assert!(b.points.len() < 140, "{}", b.points.len());
        // on a line that is there already
        let bent = Note { bend: crate::daw::bend::with_line(&note, vec![crate::daw::bend::Point { t: 0.0, semis: 5.0, curve: 0.0 }]), ..note.clone() };
        assert!((f(&d, bent).bend.unwrap().at(0.125, 0.0) - 5.5).abs() < 0.04);
        // a square on pan: full left to full right, with clean edges
        let b = f(&with(&[(0, 3.0), (1, 4.0), (2, 1.0), (4, 100.0)]), note.clone()).bend.unwrap();
        assert!(b.points.is_empty() && b.slide.is_empty());
        for (t, v) in [(0.2, 1.0), (0.49, 1.0), (0.51, -1.0), (0.99, -1.0), (1.01, 1.0)] {
            assert_eq!(value(&b.pan, t), Some(v), "{t}");
        }
        assert!(b.pan.len() <= 18, "{}", b.pan.len());
        // growing depth, pressure stays in range whatever the settings
        let b = f(&with(&[(0, 1.0), (4, 100.0), (6, 0.0), (8, 90.0)]), note.clone()).bend.unwrap();
        assert!((value(&b.pressure, 0.1).unwrap() - 0.9).abs() < 0.05 && b.curve(Expr::Pressure).iter().all(|p| (0.0..=1.0).contains(&p.semis)));
        // twice as fast at the end: 1.5 times the waves
        let saw = |end: f32| f(&with(&[(0, 2.0), (1, 2.0), (2, 1.0), (3, end), (4, 100.0)]), note.clone()).bend.unwrap().slide.windows(2).filter(|w| w[1].semis < w[0].semis - 0.5).count();
        assert_eq!((saw(100.0), saw(200.0)), (4, 6));
        // very long, very fast, or no length at all
        for (len, shape) in [(4000.0, 0.0), (4000.0, 5.0), (0.0, 4.0), (1e-9, 6.0)] {
            if let Some(b) = f(&with(&[(1, shape), (2, 16.0), (3, 400.0)]), Note { len, ..note.clone() }).bend {
                assert!(b.points.len() <= MAX_POINTS && b.points.iter().all(|p| p.t <= len.max(1e-6) && p.semis.is_finite()));
            }
        }
    }

    /// An LFO is still there to change, until its curve is edited by hand.
    #[test]
    fn lfos_stay_editable() {
        let f = |c: &[(usize, f32)], n: &Note| {
            let mut p = NoteFn::Lfo.defaults();
            c.iter().for_each(|&(i, v)| p[i] = v);
            apply(NoteFn::Lfo, &p, std::slice::from_ref(n), 0.25, 2.0, &KeyScale::default()).remove(0)
        };
        let a = f(&[], &n(0.0, 4.0, 60));
        let b = f(&[(4, 100.0)], &a);
        assert!((b.bend.as_ref().unwrap().at(0.125, 0.0) - 1.0).abs() < 0.05, "in its place, not on top");
        let b: Note = serde_json::from_str(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(lfos(&b)[0].params[4], 100.0);
        // longer: more waves, not slower ones
        let mut c = b.clone();
        c.stretch_to(8.0);
        assert!((c.bend.as_ref().unwrap().at(6.125, 0.0) - 1.0).abs() < 0.05 && lfos(&c).len() == 1);
        // a second one, on pan, leaves the first
        assert_eq!(lfos(&f(&[(0, 3.0)], &c)).len(), 2);
        // edited by hand: the next goes on top
        let mut e = b.clone();
        std::sync::Arc::make_mut(e.bend.as_mut().unwrap()).points[2].semis += 1.0;
        assert!(lfos(&e).is_empty());
        // a drawn wave
        let mut p = vec![(1, 7.0), (2, 1.0), (4, 100.0)];
        p.extend((0..DRAWN).map(|i| (LFO_DRAWN + i, if i == 4 { 100.0 } else { 0.0 })));
        let w = f(&p, &n(0.0, 2.0, 60)).bend.unwrap();
        assert!((w.at(0.25, 0.0) - 1.0).abs() < 0.03 && w.at(0.5, 0.0).abs() < 0.03 && (w.at(1.25, 0.0) - 1.0).abs() < 0.03);
    }

    #[test]
    fn change_scale_in_31() {
        let ks = KeyScale { edo: 31, ..Default::default() };
        let row = |r: f64| {
            let mut n = n(r, 1.0, 60);
            ks.set_row(&mut n, r);
            n
        };
        let chord = [row(155.0), row(165.0), row(173.0)];
        let rows = |v: Vec<Note>| v.iter().map(|n| ks.row_of(n) - 155.0).collect::<Vec<_>>();
        assert_eq!(rows(apply(NoteFn::ChangeScale, &[0.0, 0.0, 0.0, 1.0], &chord, 0.25, 2.0, &ks)), [0.0, 8.0, 18.0]);
        // to Mohajira: its third is a neutral one
        assert_eq!(rows(apply(NoteFn::ChangeScale, &[0.0, 0.0, 0.0, 11.0], &chord, 0.25, 2.0, &ks)), [0.0, 9.0, 18.0]);
        // upside down, exactly
        assert_eq!(rows(apply(NoteFn::Mirror, &[1.0, 60.0], &chord, 0.25, 2.0, &ks)), [18.0, 8.0, 0.0]);
    }

    #[test]
    fn meter_swing_stretch_and_scale() {
        let f = |k: NoteFn, p: &[f32], notes: &[Note]| apply(k, p, notes, 0.25, 2.0, &KeyScale::default());
        let s = |v: Vec<Note>| v.iter().map(|n| (n.start, n.len, n.key)).collect::<Vec<_>>();
        // one quarter note per beat over two 4/4 bars, keys 60..67
        let bars: Vec<Note> = (0..8).map(|i| n(i as f64, 1.0, 60 + i as u8)).collect();
        // 4/4 -> 3/4, dropping the last beat of every bar
        let m = f(NoteFn::Meter, &[2.0, 1.0, 0.0, 0.0, 0.0], &bars);
        assert_eq!(s(m), vec![(0.0, 1.0, 60), (1.0, 1.0, 61), (2.0, 1.0, 62), (3.0, 1.0, 64), (4.0, 1.0, 65), (5.0, 1.0, 66)]);
        // ... dropping beat 2 instead
        let m = f(NoteFn::Meter, &[2.0, 1.0, 0.0, 2.0, 0.0], &bars);
        assert_eq!(m.iter().map(|n| n.key).collect::<Vec<_>>(), vec![60, 62, 63, 64, 66, 67]);
        // ... squeezing each bar into three beats
        let m = f(NoteFn::Meter, &[2.0, 1.0, 1.0, 0.0, 0.0], &bars[..4]);
        assert_eq!(s(m), vec![(0.0, 0.75, 60), (0.75, 0.75, 61), (1.5, 0.75, 62), (2.25, 0.75, 63)]);
        // 3/4 -> 4/4 repeats the last beat
        let m = f(NoteFn::Meter, &[1.0, 2.0, 0.0, 0.0, 0.0], &bars[..3]);
        assert_eq!(m.iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), vec![(0.0, 60), (1.0, 61), (2.0, 62), (3.0, 62)]);
        // 4/4 -> 7/8 drops the last eighth
        let m = f(NoteFn::Meter, &[2.0, 9.0, 0.0, 0.0, 0.0], &[n(3.5, 0.5, 60), n(4.0, 0.5, 61)]);
        assert_eq!(s(m), vec![(3.5, 0.5, 61)]);
        assert_eq!(new_len(NoteFn::Meter, &[2.0, 1.0, 0.0, 0.0, 0.0], 8.0, true), Some(6.0));
        assert_eq!(map_time(NoteFn::Meter, &[2.0, 1.0, 0.0, 0.0, 0.0], 16.0), 12.0);
        assert_eq!(sig(sig_index(6, 8)), (6, 8));
        // swing: 16ths, straight -> triplet shuffle moves the off-steps to 2/3 of the pair
        let sixteenths: Vec<Note> = (0..4).map(|i| n(i as f64 * 0.25, 0.25, 60)).collect();
        let sw = f(NoteFn::Swing, &[1.0, 50.0, 200.0 / 3.0, 1.0], &sixteenths);
        let st: Vec<f64> = sw.iter().map(|n| (n.start * 1000.0).round() / 1000.0).collect();
        assert_eq!(st, vec![0.0, 0.333, 0.5, 0.833]);
        // and straightening it gives the grid back
        let back = f(NoteFn::Swing, &[1.0, 200.0 / 3.0, 50.0, 1.0], &sw);
        for (a, b) in back.iter().zip(&sixteenths) {
            assert!((a.start - b.start).abs() < 1e-9 && (a.len - b.len).abs() < 1e-9);
        }
        // half time
        assert_eq!(s(f(NoteFn::Stretch, &[200.0, 1.0], &[n(1.0, 0.5, 60)])), vec![(2.0, 1.0, 60)]);
        assert_eq!(new_len(NoteFn::Stretch, &[50.0, 1.0], 8.0, true), Some(4.0));
        // C major -> C minor: E -> Eb, B -> Bb, F# (outside) keeps its offset from F
        let keys = |v: Vec<Note>| v.iter().map(|n| n.key).collect::<Vec<_>>();
        assert_eq!(keys(f(NoteFn::ChangeScale, &[0.0, 0.0, 0.0, 1.0], &[n(0.0, 1.0, 60), n(1.0, 1.0, 64), n(2.0, 1.0, 71), n(3.0, 1.0, 66)])), vec![60, 63, 70, 66]);
        // C major -> A minor (the nearest A is below C): C -> A, E -> C
        assert_eq!(keys(f(NoteFn::ChangeScale, &[0.0, 0.0, 9.0, 1.0], &[n(0.0, 1.0, 60), n(1.0, 1.0, 64)])), vec![57, 60]);
        // legato at most a beat: the long gap is only filled to a beat
        let l = f(NoteFn::Length, &[1.0, 100.0, 2.0], &[n(0.0, 0.25, 60), n(0.5, 0.25, 62), n(4.0, 0.25, 64)]);
        assert_eq!(l.iter().map(|n| n.len).collect::<Vec<_>>(), vec![0.5, 1.0, 0.25]);
        assert_eq!(NoteFn::from_name("swing"), Some(NoteFn::Swing));
        assert_eq!(NoteFn::from_name("Meter"), Some(NoteFn::Meter));
    }
}
