//! Sounds taken for something else: Granular Cloud, Crossmod, Triple Comb, Tracking Ring Mod,
//! Wave Redraw, Note Glitch and Disperser.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, toggle, ParamDesc};
use crate::dsp::rt::cloud::{pan, Cloud, Piece, MOST};
use crate::dsp::rt::track::{lowest, Track, RANGES};
use crate::dsp::rt::{db_to_gain, sane, saturate, Biquad, DelayLine, Noise, Smoother};
use crate::plugins::MidiEvent;
use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

fn up(st: f32) -> f32 {
    2f32.powf(st / 12.0)
}
fn note_hz(n: f32) -> f32 {
    440.0 * up(n - 69.0)
}

// ---------------------------------------------------------------- granular cloud

const CLOUD_P: &[ParamDesc] = &[
    toggle("Freeze", false),
    log("Position", 1.0, 4000.0, 200.0, "ms"),
    log("Position varies", 0.0, 4000.0, 80.0, "ms"),
    log("Size", 5.0, 1000.0, 140.0, "ms"),
    log("Density", 1.0, 200.0, 30.0, "/s"),
    lin("Pitch", -24.0, 24.0, 0.0, "st"),
    lin("Pitch varies", 0.0, 24.0, 0.0, "st"),
    toggle("Octaves only", false),
    lin("Backwards", 0.0, 100.0, 0.0, "%"),
    lin("Softness", 0.0, 100.0, 100.0, "%"),
    lin("Spread", 0.0, 100.0, 70.0, "%"),
    lin("Feedback", 0.0, 95.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 60.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(CLOUD: Granular, CLOUD_P, "karvus.granularcloud", "Granular Cloud", "Glitch", 1, "Remembers the last seconds and plays them back as a cloud of grains. Freeze stops the memory, not the cloud: then Position is where in the held sound you are, and automating it scrubs through. Softness 0 cuts the grains hard.");

#[derive(Default)]
struct Granular {
    cloud: Cloud,
    noise: Noise,
    left: f32,
    cut: [Biquad; 2],
    gain: Smoother,
    set: [f32; 12],
    sr: f32,
}

impl Fx for Granular {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.noise = Noise(0xC10D_0077);
        self.cloud.resize((sr * 11.0) as usize);
        self.cut.iter_mut().for_each(|b| b.c = biquad_coeffs(1, 40.0, 0.7, 0.0, sr));
        self.gain.reset(sr, 30.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let ms = 0.001 * cx.sr;
        let size = p[3] * ms;
        let every = (cx.sr / p[4]).max(size / (MOST as f32 - 4.0));
        self.set = [p[0], p[1] * ms, p[2] * ms, size, every, p[5], p[6], p[7], p[8] / 100.0, 0.02 + 0.48 * p[9] / 100.0, p[10] / 100.0, p[11] / 100.0];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [freeze, at, wild, size, every, st, st_wild, octaves, backwards, edge, spread, fb] = self.set;
        self.left -= 1.0;
        if self.left <= 0.0 {
            let n = [0; 5].map(|_| self.noise.next());
            self.left += every * (1.0 + 0.4 * n[0]);
            let more = st_wild * n[1];
            let more = if octaves > 0.5 { (more / 12.0).round() * 12.0 } else { more };
            let rate = up(st + more) * if 0.5 + 0.5 * n[2] < backwards { -1.0 } else { 1.0 };
            let mut ago = at + wild * (0.5 + 0.5 * n[3]);
            if freeze > 0.5 {
                // (nothing new comes: a grain has to end before the held sound does)
                ago = ago.max(rate.max(0.0) * size + 64.0);
            }
            self.cloud.start(Piece { ago, rate, len: size, edge, gain: pan(n[4] * spread) });
        }
        let over = (size / every * (1.0 - edge)).max(1.0);
        let g = self.gain.next(1.0 / over.sqrt());
        let y = self.cloud.next().map(|v| v * g);
        if freeze < 0.5 {
            let back = [0, 1].map(|c| self.cut[c].next(y[c]));
            self.cloud.past.push([0, 1].map(|c| sane(if fb > 0.0 { saturate((x[c] + back[c] * fb) * 0.5) * 2.0 } else { x[c] })));
        }
        y
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.cloud.playing() as f32);
    }
}

// ---------------------------------------------------------------- crossmod

const KINDS: &[&str] = &["Ring", "Fold", "XOR", "Compare", "Louder wins", "Sign swap", "Dive"];
const CROSS_P: &[ParamDesc] = &[
    choice("Kind", KINDS, 0.0),
    choice("Against", &["An oscillator", "The sidechain", "Itself, late"], 0.0),
    lin("Amount", 0.0, 100.0, 60.0, "%"),
    log("Pitch", 10.0, 8000.0, 180.0, "Hz"),
    choice("Wave", &["Sine", "Triangle", "Saw", "Square"], 0.0),
    lin("Its level", -24.0, 24.0, 0.0, "dB"),
    log("Late", 0.1, 50.0, 7.0, "ms"),
    log("Tone", 500.0, 20_000.0, 20_000.0, "Hz"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(CROSS: Cross, CROSS_P, "karvus.crossmod", "Crossmod", "Glitch", 0, "Two sounds worked into one another: multiplied, folded, their bits mixed, one cutting the other. The second one is an oscillator, another track (choose it as the sidechain) or the sound itself a little later. XOR and Sign swap are the rude ones.");

#[derive(Default)]
struct Cross {
    phase: f32,
    line: [DelayLine; 2],
    cut: [Biquad; 2],
    set: [f32; 7],
}

/// Two samples into one.
fn cross(kind: usize, a: f32, b: f32, much: f32) -> f32 {
    let wet = match kind {
        0 => return a * (1.0 - much + much * b * 1.4),
        // pushed up by the other and folded back at the walls
        1 => {
            let v = a * (1.0 + 3.0 * much) + b * a.abs().sqrt() * 1.5 * much;
            return (v * PI * 0.5).sin() / (1.0 + much);
        }
        2 => {
            let bits = |v: f32| (v.clamp(-1.0, 1.0) * 32_767.0) as i32;
            // (as loud as the sound: silence stays silent)
            let mask = (b.clamp(-1.0, 1.0) * 32_767.0 * a.abs().min(1.0)) as i32;
            (bits(a) ^ mask) as f32 / 32_768.0
        }
        3 => if a > b.abs() * a.abs() * 1.6 { a } else { -a.abs() * 0.6 },
        4 => if b.abs() > a.abs() { b * a.abs().sqrt().min(1.0) } else { a },
        5 => if b >= 0.0 { a } else { -a },
        // the louder the other, the smaller
        _ => a * (1.0 - (b.abs() * 1.6).min(1.0)),
    };
    a + (wet - a) * much
}

impl Fx for Cross {
    fn reset(&mut self, sr: f32) {
        self.line.iter_mut().for_each(|l| l.resize((sr * 0.055) as usize));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0], p[1], p[2] / 100.0, p[3] / cx.sr, p[4], db_to_gain(p[5]), p[6] * 0.001 * cx.sr];
        self.cut.iter_mut().for_each(|b| b.c = if p[7] < 19_900.0 { biquad_coeffs(0, p[7].min(cx.sr * 0.45), 0.6, 0.0, cx.sr) } else { crate::dsp::rt::BYPASS });
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [kind, against, much, step, wave, level, late] = self.set;
        self.phase = (self.phase + step).fract();
        let t = self.phase;
        let osc = match wave as usize {
            0 => (t * TAU).sin(),
            1 => 1.0 - 4.0 * (t - 0.5).abs(),
            2 => 2.0 * t - 1.0,
            _ => if t < 0.5 { 1.0 } else { -1.0 },
        };
        [0, 1].map(|c| {
            self.line[c].write(x[c]);
            let b = match against as usize {
                0 => osc,
                1 => cx.key.map_or(0.0, |k| k[c][i]),
                _ => self.line[c].read(late + 1.0) * 1.5,
            };
            self.cut[c].next(cross(kind as usize, x[c], b * level, much))
        })
    }
}

// ---------------------------------------------------------------- triple comb

const COMB_P: &[ParamDesc] = &[
    toggle("Follow the pitch", false),
    int("Note", 24.0, 96.0, 48.0),
    choice("Range", RANGES, 1.0),
    lin("Feedback", -99.0, 99.0, 85.0, "%"),
    log("Damping", 500.0, 20_000.0, 7000.0, "Hz"),
    lin("Width", 0.0, 100.0, 60.0, "%"),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
    lin("Comb 1 tune", -24.0, 36.0, 0.0, "st"),
    lin("Comb 1 level", 0.0, 100.0, 100.0, "%"),
    lin("Comb 2 tune", -24.0, 36.0, 7.0, "st"),
    lin("Comb 2 level", 0.0, 100.0, 80.0, "%"),
    lin("Comb 3 tune", -24.0, 36.0, 12.0, "st"),
    lin("Comb 3 level", 0.0, 100.0, 60.0, "%"),
];
effect!(COMB: Comb, COMB_P, "karvus.triplecomb", "Triple Comb", "Glitch", 1, "Three tuned combs side by side: a sound sent through them hums their notes. Follow the pitch tunes them to what a voice or a single line sings, so that the three are always in harmony with it. Feedback below 0 is hollow and an octave lower.");

#[derive(Default)]
struct Comb {
    line: [[DelayLine; 3]; 2],
    dull: [[f32; 3]; 2],
    tune: [Smoother; 3],
    track: Track,
    base: f32,
    set: [f32; 4],
    combs: [(f32, f32); 3],
    follow: bool,
    sr: f32,
}

impl Fx for Comb {
    const REST: f32 = 10.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.line.iter_mut().flatten().for_each(|l| l.resize((sr / 7.0) as usize));
        self.tune.iter_mut().for_each(|t| t.reset(sr, 12.0));
        self.track.resize(sr);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.follow = p[0] > 0.5;
        self.track.set_lowest(lowest(p[2]));
        if !self.follow || self.base == 0.0 {
            self.base = note_hz(p[1]);
        }
        let k = 1.0 - (-TAU * p[4].min(cx.sr * 0.45) / cx.sr).exp();
        self.set = [p[3] / 100.0, k, p[5] / 100.0, 1.0 - (p[3] / 100.0).abs() * 0.8];
        for j in 0..3 {
            self.combs[j] = (up(p[8 + j * 2]), p[9 + j * 2] / 100.0);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [fb, k, width, even] = self.set;
        if self.follow {
            self.track.push(0.5 * (x[0] + x[1]));
            let hz = self.track.at(0.0);
            if hz > 0.0 {
                self.base = hz;
            }
        }
        let mut y = [0.0; 2];
        for j in 0..3 {
            let (by, level) = self.combs[j];
            let hz = self.tune[j].next(self.base * by).clamp(8.0, self.sr * 0.25);
            // (the damping is a little late by itself)
            let late = self.sr / hz - (1.0 - k) / k.max(0.05);
            let p = [-width, width * 0.6, 0.0][j];
            for c in 0..2 {
                let v = self.line[c][j].read(late.max(2.0));
                let d = &mut self.dull[c][j];
                *d += (v - *d) * k;
                let w = sane(x[c] + *d * fb);
                self.line[c][j].write(saturate(w * 0.4) * 2.5);
                y[c] += w * level * even * (1.0 + if c == 0 { -p } else { p });
            }
        }
        y.map(|v| v * 0.6)
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.base);
    }
}

// ---------------------------------------------------------------- tracking ring mod

const TRACK_P: &[ParamDesc] = &[
    choice("Range", RANGES, 1.0),
    lin("Ratio", 0.1, 8.0, 1.5, "x"),
    lin("Off by", -200.0, 200.0, 0.0, "Hz"),
    choice("Kind", &["Ring", "Tremolo", "Buzz"], 0.0),
    lin("Amount", 0.0, 100.0, 100.0, "%"),
    log("Glide", 1.0, 500.0, 15.0, "ms"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(TRACKING: Tracking, TRACK_P, "karvus.trackingring", "Tracking Ring Mod", "Glitch", 1, "A ring modulator that sings along: its oscillator is always the same number of times the sound's own pitch, so every note gets the same metal instead of falling out of tune. Whole ratios stay in harmony, 0.5 adds an octave below, Off by makes it beat.");

#[derive(Default)]
struct Tracking {
    track: Track,
    hz: f32,
    phase: f32,
    on: Smoother,
    set: [f32; 5],
    sr: f32,
}

impl Fx for Tracking {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.track.resize(sr);
        self.on.reset(sr, 10.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.track.set_lowest(lowest(p[0]));
        self.set = [p[1], p[2], p[3], p[4] / 100.0, (1.0 / (p[5] * 0.001 * cx.sr)).min(1.0)];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [ratio, off, kind, much, glide] = self.set;
        self.track.push(0.5 * (x[0] + x[1]));
        let sung = self.track.at(0.0);
        if sung > 0.0 {
            self.hz = if self.hz == 0.0 { sung } else { self.hz + (sung - self.hz) * glide };
        }
        let hz = (self.hz * ratio + off).clamp(-self.sr * 0.4, self.sr * 0.4);
        self.phase = (self.phase + hz / self.sr).rem_euclid(1.0);
        // (no pitch known yet: nothing to sing along to)
        let on = self.on.next(if self.hz > 0.0 { much } else { 0.0 });
        let s = (self.phase * TAU).sin();
        let g = match kind as usize {
            0 => 1.0 - on + on * s * 1.4,
            1 => 1.0 - on * (0.5 - 0.5 * s),
            _ => 1.0 - on + on * saturate(s * 6.0) * 1.05,
        };
        x.map(|v| v * g)
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.hz);
    }
}

// ---------------------------------------------------------------- wave redraw

const REDRAW_MS: f32 = 10.0;
const REDRAW_P: &[ParamDesc] = &[
    choice("Points", &["Evenly", "At the peaks", "At random"], 1.0),
    log("Points a second", 100.0, 20_000.0, 2500.0, ""),
    choice("Joined by", &["Lines", "Steps", "Curves", "Spikes", "Arches"], 0.0),
    lin("Misplaced", 0.0, 100.0, 0.0, "%"),
    lin("Levels", 0.0, 32.0, 0.0, ""),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(REDRAW: Redraw, REDRAW_P, "karvus.waveredraw", "Wave Redraw", "Glitch", 0, "Keeps only a few points of the wave and draws the rest again: with straight lines, steps, curves, spikes or arches. Few points give a coarse sketch of the sound. Taken at the peaks, the pitch survives almost anything.");

/// One side: the points taken, and the wave between two of them.
#[derive(Default)]
struct Pen {
    points: VecDeque<(i64, f32)>,
    a: (i64, f32),
    last: i64,
    was: [f32; 2],
    due: f32,
    noise: Noise,
}

#[derive(Default)]
struct Redraw {
    pen: [Pen; 2],
    now: i64,
    late: i64,
    set: [f32; 5],
}

impl Fx for Redraw {
    fn reset(&mut self, sr: f32) {
        self.late = (REDRAW_MS * 0.001 * sr) as i64;
        for (c, p) in self.pen.iter_mut().enumerate() {
            p.points = VecDeque::with_capacity(self.late as usize + 8);
            p.noise = Noise(0x9E4D_0001 + c as u32 * 13);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0], (cx.sr / p[1]).max(1.0), p[2], p[3] / 100.0, p[4].round()];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [take, gap, join, off, levels] = self.set;
        let (now, late) = (self.now, self.late);
        self.now += 1;
        [0, 1].map(|c| {
            let pen = &mut self.pen[c];
            let v = x[c];
            let since = (now - pen.last) as f32;
            let (at, value, yes) = match take as usize {
                0 => (now, v, since >= pen.due),
                // the sample before this one, if it was a top or a bottom
                1 => {
                    let [b, a] = pen.was;
                    (now - 1, a, (a - b) * (v - a) < 0.0 && since - 1.0 >= gap)
                }
                _ => (now, v, since >= pen.due),
            };
            pen.was = [pen.was[1], v];
            // (there must always be a next point by the time it is drawn)
            let must = since >= late as f32 - 1.0;
            if yes || must {
                let (at, value) = if yes { (at, value) } else { (now, v) };
                if at > pen.last {
                    let value = value * (1.0 + off * pen.noise.next()) + off * 0.3 * pen.noise.next() * value.abs();
                    let value = if levels >= 1.0 { (value * levels).round() / levels } else { value };
                    pen.points.push_back((at, value));
                    pen.last = at;
                    pen.due = match take as usize {
                        2 => gap * 4f32.powf(pen.noise.next()),
                        _ => gap,
                    }.clamp(1.0, late as f32 - 1.0);
                }
            }
            let t = now - late;
            while pen.points.front().is_some_and(|p| p.0 <= t) {
                if let Some(p) = pen.points.pop_front() {
                    pen.a = p;
                }
            }
            let Some(&(bt, b)) = pen.points.front() else { return pen.a.1 };
            let (at, a) = pen.a;
            let f = ((t - at) as f32 / (bt - at).max(1) as f32).clamp(0.0, 1.0);
            match join as usize {
                0 => a + (b - a) * f,
                1 => a,
                2 => a + (b - a) * (0.5 - 0.5 * (f * PI).cos()),
                3 => a * (1.0 - f).powi(6),
                // from one to the other over the outside
                _ => {
                    let line = a + (b - a) * f;
                    line + (f * PI).sin() * 0.5 * (a.abs() + b.abs()) * if a + b >= 0.0 { 1.0 } else { -1.0 } * 0.8
                }
            }
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.late as usize
    }
    fn most_latency(&self) -> usize {
        self.late as usize
    }
}

// ---------------------------------------------------------------- note glitch

pub const NOTE_GLITCH_ID: &str = "karvus.noteglitch";
const GLITCH_P: &[ParamDesc] = &[
    int("Octave", -8.0, 2.0, 0.0),
    lin("Smooth ends", 0.0, 100.0, 15.0, "%"),
    int("New piece after", 0.0, 64.0, 0.0),
    log("Attack", 0.2, 500.0, 2.0, "ms"),
    log("Release", 1.0, 2000.0, 20.0, "ms"),
    choice("Between notes", &["The sound", "Silence"], 0.0),
    toggle("Velocity", true),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(GLITCH: NoteGlitch, GLITCH_P, "karvus.noteglitch", "Note Glitch", "Glitch", 0, "A stutter you can play. Each note catches a piece of the sound where it starts, as short as one wave of that note, and repeats it, so the stutter sings the note. Lower octaves make longer pieces, down to audible repeats. The notes are the track's own, or another track's.");

#[derive(Default)]
struct NoteGlitch {
    past: [DelayLine; 2],
    piece: [Vec<f32>; 2],
    len: f32,
    at: f32,
    rounds: usize,
    before: usize,
    keys: Vec<(u8, f32)>,
    level: f32,
    on: f32,
    set: [f32; 7],
    sr: f32,
}

/// The longest piece, seconds.
const PIECE: f32 = 2.5;

impl NoteGlitch {
    /// Begins to catch a piece: it is heard as it comes, and repeated from then on.
    fn catch(&mut self, key: u8) {
        self.len = (self.sr / (note_hz(key as f32) * 2f32.powf(self.set[0]))).clamp(4.0, PIECE * self.sr);
        self.at = 0.0;
        self.fill(0.0);
    }
    /// What came before the piece, for its smooth ends (`ahead`: how much of it is there already).
    fn fill(&mut self, ahead: f32) {
        self.before = (self.len * 0.5) as usize + 2;
        for c in 0..2 {
            for k in 0..self.before {
                self.piece[c][k] = self.past[c].read((self.before - k) as f32 + ahead.floor());
            }
        }
        self.rounds = 0;
    }
}

impl Fx for NoteGlitch {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        let room = (PIECE * 1.5 * sr) as usize + 16;
        self.past.iter_mut().for_each(|p| p.resize(room));
        self.piece.iter_mut().for_each(|p| *p = vec![0.0; room]);
        self.keys = Vec::with_capacity(128);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let k = |ms: f32| 1.0 / (ms * 0.001 * cx.sr).max(1.0);
        self.set = [p[0], p[1] / 100.0 * 0.5, p[2], k(p[3]), k(p[4]), p[5], p[6]];
    }
    fn note(&mut self, e: &MidiEvent) {
        if e.is_note_on() {
            self.keys.retain(|k| k.0 != e.d1);
            if self.keys.len() < 128 {
                self.keys.push((e.d1, e.d2 as f32 / 127.0));
            }
            self.catch(e.d1);
        } else if e.status & 0xF0 == 0x80 || e.status & 0xF0 == 0x90 {
            let top = self.keys.last().map(|k| k.0);
            self.keys.retain(|k| k.0 != e.d1);
            // (back to the note held before)
            if let (Some(&(k, _)), true) = (self.keys.last(), top == Some(e.d1)) {
                self.catch(k);
            }
        }
        if let Some((_, v)) = self.keys.last() {
            self.level = if self.set[6] > 0.5 { 0.25 + 0.75 * v } else { 1.0 };
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [_, smooth, renew, attack, release, silence, _] = self.set;
        for c in 0..2 {
            self.past[c].write(x[c]);
        }
        self.on = if self.keys.is_empty() { (self.on - release).max(0.0) } else { (self.on + attack).min(1.0) };
        let around = if silence > 0.5 { 0.0 } else { 1.0 - self.on };
        if self.on <= 0.0 || self.len < 4.0 {
            return x.map(|v| v * around);
        }
        let from = self.before as f32;
        if self.rounds == 0 {
            // (two more, for reading between the last ones)
            let k = self.before + self.at as usize;
            for c in 0..2 {
                self.piece[c][k..k + 3].fill(x[c]);
            }
        }
        let edge = (self.len * smooth).max(1.0);
        let t = self.at;
        let read = |p: &[f32], at: f32| {
            let at = at.clamp(0.0, p.len() as f32 - 2.0);
            let k = at as usize;
            p[k] + (p[k + 1] - p[k]) * (at - k as f32)
        };
        let y = [0, 1].map(|c| {
            let v = read(&self.piece[c], from + t);
            let left = self.len - t;
            // (into what lay before its start)
            if left < edge {
                let f = left / edge;
                v * f + read(&self.piece[c], from - left) * (1.0 - f)
            } else {
                v
            }
        });
        self.at += 1.0;
        if self.at >= self.len {
            self.at -= self.len;
            self.rounds += 1;
            if renew >= 1.0 && self.rounds > renew as usize {
                self.fill(self.at);
            }
        }
        [0, 1].map(|c| y[c] * self.on * self.level + x[c] * around)
    }
}

// ---------------------------------------------------------------- disperser

const TURNS: usize = 64;
const DISPERSE_P: &[ParamDesc] = &[
    int("Amount", 0.0, TURNS as f32, 24.0),
    log("Frequency", 20.0, 16_000.0, 150.0, "Hz"),
    log("Pinch", 0.2, 12.0, 0.8, ""),
    lin("Spread", 0.0, 4.0, 0.0, "oct"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(DISPERSE: Disperse, DISPERSE_P, "karvus.disperser", "Disperser", "Glitch", 0, "Turns only the phase: nothing gets louder or quieter, but what lies around the frequency comes out later than the rest. A kick becomes a laser, a click a droplet, a bass gets a soft edge. More Amount, later; more Pinch, narrower. Mix in the dry sound and it becomes a phaser.");

#[derive(Default)]
struct Disperse {
    f: [Vec<Biquad>; 2],
    made: [f32; 4],
    many: usize,
}

impl Fx for Disperse {
    const REST: f32 = 4.0;
    fn reset(&mut self, _sr: f32) {
        self.f = [vec![Biquad::default(); TURNS], vec![Biquad::default(); TURNS]];
        self.made = [f32::NAN; 4];
    }
    fn prep(&mut self, cx: &Cx) {
        if self.made == cx.p[..4] {
            return;
        }
        self.made.copy_from_slice(&cx.p[..4]);
        let [many, hz, q, spread] = self.made;
        self.many = many as usize;
        for k in 0..TURNS {
            let at = if self.many > 1 { k as f32 / (self.many - 1) as f32 - 0.5 } else { 0.0 };
            let w = TAU * (hz * 2f32.powf(spread * at)).clamp(10.0, cx.sr * 0.45) / cx.sr;
            let alpha = w.sin() / (2.0 * q);
            let (a, b, d) = ((1.0 - alpha) / (1.0 + alpha), -2.0 * w.cos() / (1.0 + alpha), 1.0);
            for f in &mut self.f {
                if k < self.many {
                    f[k].c = (a, b, d, b, a);
                } else {
                    f[k].clear();
                }
            }
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        [0, 1].map(|c| self.f[c][..self.many].iter_mut().fold(x[c], |v, f| f.next(v)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_with, rms, sine, tone_level};
    use crate::audio::AudioBuf;
    use crate::dsp::rt::track::tests::voice;
    use crate::plugins::MidiEvent;

    const SR: u32 = 48_000;

    fn part(y: &AudioBuf, hz: f32) -> f32 {
        tone_level(&y.channels[0][24_000..], hz, SR)
    }

    #[test]
    fn grains_can_be_moved_and_held() {
        let x = sine(400.0, 3.0, 0.3, SR);
        let y = render("karvus.granularcloud", &[("Pitch", 12.0), ("Mix", 100.0), ("Position varies", 0.0)], &x);
        let up: f32 = (0..9).map(|k| part(&y, 784.0 + 4.0 * k as f32)).sum();
        let as_it_was: f32 = (0..9).map(|k| part(&y, 384.0 + 4.0 * k as f32)).sum();
        assert!(up > as_it_was * 4.0, "{up} {as_it_was}");
        // held from the start there is nothing in it
        let y = render("karvus.granularcloud", &[("Freeze", 1.0), ("Mix", 100.0)], &x);
        assert!(rms(&y.channels[0]) < 1e-6);
    }

    #[test]
    fn one_works_on_the_other() {
        let x = sine(1000.0, 1.0, 0.3, SR);
        let y = render("karvus.crossmod", &[("Amount", 100.0), ("Pitch", 300.0)], &x);
        assert!(part(&y, 700.0) > 0.15 && part(&y, 1300.0) > 0.15 && part(&y, 1000.0) < 0.01);
        // nothing in, nothing out, whatever the kind
        let quiet = AudioBuf::new(2, 9600, SR);
        for k in 0..super::KINDS.len() {
            let y = render("karvus.crossmod", &[("Kind", k as f32), ("Amount", 100.0)], &quiet);
            assert!(rms(&y.channels[0]) < 1e-4, "{}", super::KINDS[k]);
        }
    }

    #[test]
    fn combs_hum_their_notes() {
        let mut n = crate::dsp::rt::Noise(8);
        let mut x = AudioBuf::new(2, 96_000, SR);
        for i in 0..96_000 {
            let v = n.next() * 0.1;
            x.channels.iter_mut().for_each(|c| c[i] = v);
        }
        let set = [("Note", 57.0), ("Comb 2 level", 0.0), ("Comb 3 level", 0.0), ("Feedback", 97.0), ("Mix", 100.0), ("Damping", 20_000.0)];
        let y = render("karvus.triplecomb", &set, &x);
        // (noise: over a few near places)
        let near = |hz: f32| (0..7).map(|k| part(&y, hz * (0.994 + 0.002 * k as f32)).powi(2)).sum::<f32>().sqrt();
        assert!(near(220.0) > near(330.0) * 4.0 && near(440.0) > near(550.0) * 4.0, "{} {} {} {}", near(220.0), near(330.0), near(440.0), near(550.0));
    }

    #[test]
    fn it_sings_along() {
        // the same intervals for any note
        for hz in [150.0, 260.0] {
            let v = voice(SR as f32, 96_000, |_| hz);
            let x = AudioBuf { channels: vec![v.clone(), v], sample_rate: SR };
            let y = render("karvus.trackingring", &[("Ratio", 0.5)], &x);
            assert!(part(&y, hz * 0.5) > part(&x, hz * 0.5) * 10.0 + 0.01, "{hz}: {}", part(&y, hz * 0.5));
        }
    }

    #[test]
    fn points_keep_the_wave() {
        let x = sine(200.0, 1.0, 0.5, SR);
        for (set, least, most) in [
            // two points a wave, joined by curves: the wave
            (&[("Points", 1.0), ("Joined by", 2.0)][..], 0.49, 0.51),
            (&[("Points", 0.0), ("Points a second", 20_000.0)], 0.48, 0.51),
            (&[("Points", 1.0), ("Joined by", 0.0)], 0.38, 0.42),
        ] {
            let l = part(&render("karvus.waveredraw", set, &x), 200.0);
            assert!((least..most).contains(&l), "{set:?}: {l}");
        }
    }

    #[test]
    fn the_stutter_sings() {
        let mut n = crate::dsp::rt::Noise(5);
        let mut x = AudioBuf::new(2, 96_000, SR);
        for i in 0..96_000 {
            let v = n.next() * 0.3;
            x.channels.iter_mut().for_each(|c| c[i] = v);
        }
        let y = render_with("karvus.noteglitch", &[("Velocity", 0.0)], &x, &[MidiEvent::note_on(12_000, 69, 100), MidiEvent::note_off(80_000, 69)]);
        // it repeats exactly every 1/440 s, and only then
        let c = &y.channels[0];
        let like = |lag: f32, a: usize| {
            let (mut s, mut e) = (0.0, 0.0);
            for i in a..a + 4800 {
                let at = i as f32 - lag;
                let k = at as usize;
                let o = c[k] + (c[k + 1] - c[k]) * (at - k as f32);
                s += c[i] * o;
                e += c[i] * c[i];
            }
            s / e
        };
        assert!(like(109.09, 40_000) > 0.6, "{}", like(109.09, 40_000));
        assert!(like(109.09, 86_000) < 0.2 && like(109.09, 6000) < 0.2);
    }

    #[test]
    fn only_the_phase_is_turned() {
        let mut click = AudioBuf::new(2, 48_000, SR);
        click.channels.iter_mut().for_each(|c| c[100] = 0.8);
        let y = render("karvus.disperser", &[("Amount", 32.0), ("Frequency", 200.0)], &click);
        let energy = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>();
        assert!((energy(&y.channels[0]) / energy(&click.channels[0]) - 1.0).abs() < 0.01);
        // the lows come later than the highs
        let when = |hz: f32| {
            let mut b = [crate::dsp::rt::Biquad::new(crate::dsp::effects::biquad_coeffs(2, hz, 2.0, 0.0, 48_000.0)); 2];
            let v: Vec<f32> = y.channels[0].iter().map(|x| b.iter_mut().fold(*x, |v, b| b.next(v)).powi(2)).collect();
            v.iter().enumerate().map(|(i, e)| i as f32 * e).sum::<f32>() / v.iter().sum::<f32>()
        };
        assert!(when(200.0) > when(5000.0) + 1500.0, "{} {}", when(200.0), when(5000.0));
    }
}
