//! Note tools for the piano roll: a table of functions with parameters (like the effect
//! tables), applied to the selected notes (or all). The piano roll previews them live.

use super::project::Note;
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
}

/// Time signatures the Meter tool converts between.
pub const SIGS: &[&str] = &["2/4", "3/4", "4/4", "5/4", "6/4", "7/4", "3/8", "5/8", "6/8", "7/8", "9/8", "12/8"];
const ROOTS: &[&str] = &["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
/// `Scale::ALL` without Chromatic.
const SCALES: &[&str] = &["Major", "Natural minor", "Harmonic minor", "Pentatonic major", "Pentatonic minor", "Blues", "Dorian", "Phrygian", "Lydian", "Mixolydian", "Whole tone"];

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

impl NoteFn {
    pub const ALL: [NoteFn; 14] = [
        Self::Quantize, Self::Humanize, Self::Strum, Self::Flam, Self::Arpeggiate, Self::Chop, Self::Velocity, Self::Length, Self::Reverse, Self::Mirror,
        Self::Meter, Self::Swing, Self::Stretch, Self::ChangeScale,
    ];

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
                const P: &[ParamDesc] = &[choice("Rate", &["1/4", "1/8", "1/8T", "1/16", "1/16T", "1/32"], 3.0), choice("Pattern", &["Up", "Down", "Up and down", "Random", "As played"], 0.0), lin("Gate", 10.0, 100.0, 90.0, "%"), lin("Octaves", 1.0, 4.0, 1.0, "")];
                P
            }
            Self::Chop => {
                const P: &[ParamDesc] = &[choice("Rate", &["1/4", "1/8", "1/8T", "1/16", "1/16T", "1/32", "1/64"], 3.0), lin("Gate", 10.0, 100.0, 80.0, "%"), lin("Fade", -100.0, 100.0, 0.0, "%")];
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
            Self::Reverse => &[],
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

/// Apply `f` to the notes where `mask` is true (all of them when none is); returns the new
/// list (notes may be added or removed). `grid` is the piano roll snap in beats; `bps` the
/// beats per second (for ms values).
pub fn apply(f: NoteFn, p: &[f32], notes: &[Note], grid: f64, bps: f64) -> Vec<Note> {
    let p = |i: usize| p.get(i).copied().unwrap_or_else(|| f.params()[i].default) as f64;
    let any = notes.iter().any(|n| n.selected);
    let (mut work, keep): (Vec<Note>, Vec<Note>) = notes.iter().copied().partition(|n| !any || n.selected);
    let ms = |v: f64| v / 1000.0 * bps;
    let grid = if grid > 0.0 { grid } else { 0.25 };
    match f {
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
            let graces: Vec<Note> = work.iter().map(|n| Note { start: (n.start - before).max(0.0), len: before.min(n.len), vel: ((n.vel as f64 * vel).round() as u8).max(1), ..*n }).collect();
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
                            held.sort_by_key(|n| n.key);
                        }
                        // the held notes over the octaves
                        let seq: Vec<(u8, u8)> = (0..octaves).flat_map(|o| held.iter().map(move |n| ((n.key as i32 + 12 * o).clamp(0, 127) as u8, n.vel))).collect();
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
                        let (key, vel) = seq[i];
                        let base = held[0];
                        out.push(Note { start: t0.max(start), len: step * gate, key, vel, selected: base.selected, slide: false, ..Default::default() });
                        idx += 1;
                    }
                    k += 1;
                }
            }
            work = out;
        }
        NoteFn::Chop => {
            let (step, gate, fade) = (rate(p(0) as f32), p(1) / 100.0, p(2) / 100.0);
            let mut out = Vec::new();
            for n in &work {
                let count = ((n.len / step) - 1e-9).ceil().max(1.0) as usize;
                for i in 0..count {
                    let s = n.start + i as f64 * step;
                    let len = (step * gate).min(n.start + n.len - s);
                    if len <= 1e-6 {
                        continue;
                    }
                    // fade > 0: louder towards the end, < 0: dies away
                    let t = if count > 1 { i as f64 / (count - 1) as f64 } else { 0.0 };
                    let g = if fade >= 0.0 { 1.0 - fade * (1.0 - t) } else { 1.0 + fade * t };
                    out.push(Note { start: s, len, vel: ((n.vel as f64 * g).round() as u8).max(1), ..*n });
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
        NoteFn::Reverse => {
            let (t0, t1) = (work.iter().map(|n| n.start).fold(f64::MAX, f64::min), work.iter().map(|n| n.start + n.len).fold(f64::MIN, f64::max));
            for n in work.iter_mut() {
                n.start = t0 + (t1 - (n.start + n.len));
            }
        }
        NoteFn::Mirror => {
            let centre = if p(0) > 0.5 {
                let (lo, hi) = work.iter().fold((127u8, 0u8), |(lo, hi), n| (lo.min(n.key), hi.max(n.key)));
                (lo as f64 + hi as f64) / 2.0
            } else {
                p(1)
            };
            for n in work.iter_mut() {
                n.key = (2.0 * centre - n.key as f64).round().clamp(0.0, 127.0) as u8;
            }
        }
        NoteFn::Meter => {
            let mut out = Vec::new();
            for n in &work {
                for (start, len) in meter_map(p(0), p(1), p(2), p(3), n.start, n.len) {
                    out.push(Note { start, len, ..*n });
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
                    n.len = (n.len * k).max(1.0 / 64.0);
                }
            }
        }
        NoteFn::ChangeScale => {
            let scale = |i: f64| Scale::ALL[1 + (i.round().max(0.0) as usize).min(SCALES.len() - 1)].intervals();
            let (r1, s1, r2, s2) = (p(0).round() as i32, scale(p(1)), p(2).round() as i32, scale(p(3)));
            // the new root nearest the old one
            let shift = (r2 - r1 + 6).rem_euclid(12) - 6;
            for n in work.iter_mut() {
                let rel = n.key as i32 - r1;
                let (oct, pc) = (rel.div_euclid(12), rel.rem_euclid(12));
                let deg = s1.iter().rposition(|&i| i <= pc).unwrap_or(0);
                let off = pc - s1[deg];
                let d2 = if s1.len() == s2.len() { deg } else { ((deg * s2.len()) as f64 / s1.len() as f64).round() as usize % s2.len() };
                n.key = (r1 + shift + oct * 12 + s2[d2] + off).clamp(0, 127) as u8;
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
        let f = |k: NoteFn, p: &[f32], notes: &[Note]| apply(k, p, notes, 0.25, 2.0);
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
    fn meter_swing_stretch_and_scale() {
        let f = |k: NoteFn, p: &[f32], notes: &[Note]| apply(k, p, notes, 0.25, 2.0);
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
