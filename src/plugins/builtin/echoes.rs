//! Echoes from lines and heads: Tape Delay, Multitap Delay, Pitch Delay, Floaty Delay and
//! Two-Head Delay.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::cloud::{pan, Cloud, Piece};
use crate::dsp::rt::shift::{Past, Splice};
use crate::dsp::rt::wear::Wobble;
use crate::dsp::rt::{db_to_gain, ms_coef, sane, saturate, sync_samples, Biquad, DelayLine, Smoother, SYNC_CHOICES};

/// Longest delay, seconds.
const MOST: f32 = 6.0;

// ---------------------------------------------------------------- tape delay

const HEADS: &[&str] = &["1", "2", "3", "1 + 2", "1 + 3", "2 + 3", "All"];
const ON: [[bool; 3]; 7] = [[true, false, false], [false, true, false], [false, false, true], [true, true, false], [true, false, true], [false, true, true], [true; 3]];
const TAPE_P: &[ParamDesc] = &[
    choice("Heads", HEADS, 2.0),
    choice("Sync", SYNC_CHOICES, 4.0),
    log("Time", 30.0, 2000.0, 420.0, "ms"),
    lin("Feedback", 0.0, 130.0, 45.0, "%"),
    lin("Drive", 0.0, 24.0, 6.0, "dB"),
    lin("Age", 0.0, 100.0, 35.0, "%"),
    lin("Wow", 0.0, 100.0, 25.0, "%"),
    lin("Spread", 0.0, 100.0, 40.0, "%"),
    log("Low cut", 20.0, 1000.0, 90.0, "Hz"),
    lin("Mix", 0.0, 100.0, 30.0, "%"),
];
effect!(TAPE: TapeDelay, TAPE_P, "karvus.tapedelay", "Tape Delay", "Space", 0, "An echo machine with three heads on a loop of tape; the time is that of the last head. Each repeat gets darker and rounder. Feedback above 100 % howls, but never beyond what the tape can hold. Changing the time speeds the motor up or down, and the pitch follows.");

#[derive(Default)]
struct TapeDelay {
    line: [DelayLine; 2],
    wobble: Wobble,
    late: f32,
    to: f32,
    motor: f32,
    top: [Biquad; 2],
    low: [Biquad; 2],
    fb: Smoother,
    set: [f32; 4],
    heads: usize,
}

impl Fx for TapeDelay {
    const REST: f32 = MOST + 1.0;
    fn reset(&mut self, sr: f32) {
        self.line.iter_mut().for_each(|l| l.resize((sr * (MOST + 0.1)) as usize));
        self.wobble = Wobble::new(sr, 0x7A9E_DE1A);
        self.motor = 1.0 - ms_coef(sr, 130.0);
        self.fb.reset(sr, 20.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.heads = p[0] as usize;
        self.to = sync_samples(p[1] as usize, p[2], cx.transport, cx.sr).clamp(16.0, cx.sr * MOST);
        if self.late == 0.0 {
            self.late = self.to;
        }
        let age = p[5] / 100.0;
        self.set = [p[3] / 100.0, db_to_gain(p[4]), (p[6] / 100.0).powi(2) * 2.5, p[7] / 100.0];
        for c in 0..2 {
            self.top[c].c = biquad_coeffs(0, (11_000.0 * 0.16f32.powf(age)).min(cx.sr * 0.45), 0.6, 0.0, cx.sr);
            self.low[c].c = biquad_coeffs(1, p[8], 0.6, 0.0, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [fb, drive, wow, spread] = self.set;
        let d = (self.to - self.late) * self.motor;
        // (a motor has a top speed)
        self.late += d.clamp(-0.75, 0.75);
        let w = self.wobble.next(wow, wow * 0.05);
        let on = ON[self.heads];
        let many = on.iter().filter(|v| **v).count() as f32;
        let mut y = [0.0; 2];
        let mut back = [0.0; 2];
        for (k, on) in on.into_iter().enumerate().filter(|v| v.1) {
            let _ = on;
            let at = self.late * (k + 1) as f32 / 3.0 + w + 1.0;
            let side = pan([-1.0, 1.0, 0.0][k] * spread);
            for c in 0..2 {
                let v = self.line[c].read(at);
                y[c] += v * side[c];
                back[c] += v / many;
            }
        }
        let fb = self.fb.next(fb);
        for c in 0..2 {
            let v = self.low[c].next(self.top[c].next(back[c] * fb)) + x[c];
            // quiet sounds pass as they are, loud ones round off
            self.line[c].write(sane(saturate(v * drive) / drive));
        }
        y
    }
}

// ---------------------------------------------------------------- multitap

const GRID: &[&str] = &["1/32", "1/16", "1/16 triplet", "1/8", "1/8 triplet", "1/4"];
const GRID_BEATS: [f64; 6] = [0.125, 0.25, 1.0 / 6.0, 0.5, 1.0 / 3.0, 1.0];
macro_rules! taps {
    ($($n:literal, $at:literal, $level:literal, $pan:literal;)*) => {
        &[
            choice("Grid", GRID, 1.0),
            lin("Feedback", 0.0, 95.0, 20.0, "%"),
            lin("Swing", 0.0, 75.0, 0.0, "%"),
            lin("Mix", 0.0, 100.0, 35.0, "%"),
            $(
                lin(concat!("Tap ", $n, " step"), 0.0, 16.0, $at, ""),
                lin(concat!("Tap ", $n, " level"), 0.0, 100.0, $level, "%"),
                lin(concat!("Tap ", $n, " pan"), -100.0, 100.0, $pan, "%"),
                log(concat!("Tap ", $n, " tone"), 200.0, 20_000.0, 20_000.0, "Hz"),
            )*
        ]
    };
}
pub const TAPS: usize = 8;
/// Where the taps begin in the table, and how many values each has.
pub const TAP_FROM: usize = 4;
pub const TAP_EACH: usize = 4;
const MULTI_P: &[ParamDesc] = taps![
    "1", 3.0, 80.0, -60.0;
    "2", 6.0, 65.0, 60.0;
    "3", 8.0, 55.0, -30.0;
    "4", 11.0, 45.0, 30.0;
    "5", 14.0, 35.0, 0.0;
    "6", 16.0, 0.0, 0.0;
    "7", 16.0, 0.0, 0.0;
    "8", 16.0, 0.0, 0.0;
];
effect!(MULTI: Multi, MULTI_P, "karvus.multitap", "Multitap Delay", "Space", 0, "Eight echoes, each where you put it: drag the bars in the picture left and right for the time, up and down for the level. The grid follows the tempo. Feedback sends the last echo that sounds round again, so the pattern repeats.");

#[derive(Default)]
struct Multi {
    line: [DelayLine; 2],
    at: [Smoother; TAPS],
    level: [Smoother; TAPS],
    to: [(f32, f32, [f32; 2]); TAPS],
    tone: [[Biquad; 2]; TAPS],
    back: usize,
    fb: f32,
}

impl Fx for Multi {
    const REST: f32 = 17.0;
    fn reset(&mut self, sr: f32) {
        self.line.iter_mut().for_each(|l| l.resize((sr * 16.0) as usize));
        self.at.iter_mut().for_each(|s| s.reset(sr, 60.0));
        self.level.iter_mut().for_each(|s| s.reset(sr, 10.0));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let step = (GRID_BEATS[p[0] as usize] * 60.0 / cx.transport.bpm.max(1.0) * cx.sr as f64) as f32;
        self.fb = p[1] / 100.0;
        let mut last = -1.0;
        self.back = 0;
        for k in 0..TAPS {
            let q = &p[TAP_FROM + k * TAP_EACH..][..TAP_EACH];
            // every other step comes late
            let odd = 1.0 - (q[0].rem_euclid(2.0) - 1.0).abs();
            let at = (q[0] + odd * p[2] / 100.0 * 0.66) * step;
            self.to[k] = (at.clamp(1.0, cx.sr * 15.9), (q[1] / 100.0).powi(2), pan(q[2] / 100.0));
            if q[1] > 0.0 && at > last {
                (last, self.back) = (at, k);
            }
            let c = biquad_coeffs(0, q[3].min(cx.sr * 0.45), 0.7, 0.0, cx.sr);
            self.tone[k].iter_mut().for_each(|b| b.c = c);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let mut y = [0.0; 2];
        let mut back = [0.0; 2];
        for k in 0..TAPS {
            let (at, level, side) = self.to[k];
            let (at, level) = (self.at[k].next(at), self.level[k].next(level));
            if level < 1e-5 && k != self.back {
                continue;
            }
            for c in 0..2 {
                let v = self.tone[k][c].next(self.line[c].read(at + 1.0));
                y[c] += v * level * side[c];
                if k == self.back && level > 1e-5 {
                    back[c] = v;
                }
            }
        }
        for c in 0..2 {
            self.line[c].write(sane(x[c] + back[c] * self.fb));
        }
        y
    }
}

// ---------------------------------------------------------------- pitch delay

const PITCH_P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 3.0),
    log("Time", 20.0, 2000.0, 300.0, "ms"),
    lin("Shift", -24.0, 24.0, 12.0, "st"),
    lin("Fine", -100.0, 100.0, 0.0, "ct"),
    lin("Feedback", 0.0, 98.0, 55.0, "%"),
    toggle("Shift the first too", false),
    choice("Way", &["Straight", "Side to side", "Up and down"], 0.0),
    log("Tone", 500.0, 20_000.0, 9000.0, "Hz"),
    log("Low cut", 20.0, 1000.0, 60.0, "Hz"),
    lin("Mix", 0.0, 100.0, 35.0, "%"),
];
effect!(PITCH: PitchDelay, PITCH_P, "karvus.pitchdelay", "Pitch Delay", "Space", 0, "Each echo is shifted once more than the one before: stairs of octaves or fifths, or with a few cents a slow slide out of tune. Up and down shifts one side up and the other down.");

#[derive(Default)]
struct PitchDelay {
    line: [DelayLine; 2],
    late: Smoother,
    past: Past,
    head: [Splice; 2],
    tone: [[Biquad; 2]; 2],
    to: f32,
    fb: f32,
    ratio: [f32; 2],
    first: bool,
    cross: bool,
    range: f32,
    sr: f32,
}

impl Fx for PitchDelay {
    const REST: f32 = MOST + 1.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.range = sr * 0.045;
        self.line.iter_mut().for_each(|l| l.resize((sr * MOST) as usize));
        self.past.resize(Splice::room(self.range, sr));
        self.late.reset(sr, 80.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        // (the shifter itself takes about half its room)
        let own = self.range * 0.5 + Past::EDGE;
        self.to = (sync_samples(p[0] as usize, p[1], cx.transport, cx.sr) - own).clamp(1.0, cx.sr * MOST - 8.0);
        let st = p[2] + p[3] / 100.0;
        let r = 2f32.powf(st / 12.0);
        self.ratio = [r, if p[6] == 2.0 { 1.0 / r } else { r }];
        self.cross = p[6] == 1.0;
        self.fb = p[4] / 100.0;
        self.first = p[5] > 0.5;
        for c in 0..2 {
            self.tone[c][0].c = biquad_coeffs(0, p[7].min(cx.sr * 0.45), 0.6, 0.0, cx.sr);
            self.tone[c][1].c = biquad_coeffs(1, p[8], 0.6, 0.0, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let late = self.late.next(self.to);
        let y = [0, 1].map(|c| self.line[c].read(late + 1.0));
        self.past.push(y);
        let same = self.ratio[0] == self.ratio[1];
        let a = self.head[0].next(&self.past, self.ratio[0], 0.0, self.range, self.sr);
        let b = if same { a } else { self.head[1].next(&self.past, self.ratio[1], 0.0, self.range, self.sr) };
        let up = [0, 1].map(|c| self.tone[c].iter_mut().fold([a[0], b[1]][c], |v, f| f.next(v)));
        let own = self.range * 0.5 + Past::EDGE;
        // the plain first echo waits as long as the shifter does
        let plain = if self.first { up } else { [0, 1].map(|c| self.past.read(self.past.now() as f64 - own as f64)[c]) };
        let back = if self.cross { [up[1], up[0]] } else { up };
        let feed = if self.cross { [0.5 * (x[0] + x[1]), 0.0] } else { x };
        for c in 0..2 {
            self.line[c].write(sane(saturate((feed[c] + back[c] * self.fb) * 0.5) * 2.0));
        }
        plain
    }
}

// ---------------------------------------------------------------- floaty delay

const FLOAT_P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 4.0),
    log("Time", 30.0, 2000.0, 380.0, "ms"),
    lin("Play rate", -2.0, 2.0, 1.0, "x"),
    lin("Drift", 0.0, 100.0, 40.0, "%"),
    log("Drift rate", 0.05, 4.0, 0.4, "Hz"),
    lin("Feedback", 0.0, 100.0, 50.0, "%"),
    log("High cut", 500.0, 20_000.0, 7000.0, "Hz"),
    log("Low cut", 20.0, 1000.0, 120.0, "Hz"),
    lin("Width", 0.0, 100.0, 80.0, "%"),
    lin("Mix", 0.0, 100.0, 35.0, "%"),
];
effect!(FLOATY: Floaty, FLOAT_P, "karvus.floaty", "Floaty Delay", "Space", 0, "Four soft heads that wander around the echo's time, so repeats smear and sway like something under water. Play rate is how fast each head reads: 2 an octave up, 0.5 an octave down, below 0 backwards, 0 stands still.");

#[derive(Default)]
struct Floaty {
    cloud: Cloud,
    head: usize,
    left: f32,
    turn: [f32; 4],
    cut: [[Biquad; 2]; 2],
    to: f32,
    set: [f32; 5],
    sr: f32,
}

impl Fx for Floaty {
    const REST: f32 = MOST + 2.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.cloud.resize((sr * (MOST + 1.0)) as usize);
        self.turn = [0.0, 0.31, 0.57, 0.83];
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.to = sync_samples(p[0] as usize, p[1], cx.transport, cx.sr).clamp(64.0, cx.sr * MOST);
        self.set = [p[2], p[3] / 100.0, p[4], p[5] / 100.0, p[8] / 100.0];
        for c in 0..2 {
            self.cut[c][0].c = biquad_coeffs(0, p[6].min(cx.sr * 0.45), 0.6, 0.0, cx.sr);
            self.cut[c][1].c = biquad_coeffs(1, p[7], 0.6, 0.0, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [rate, drift, speed, fb, wide] = self.set;
        for (k, t) in self.turn.iter_mut().enumerate() {
            *t = (*t + speed * [1.0, 0.83, 1.19, 0.71][k] / self.sr).fract();
        }
        // pieces of half the echo's length, four over each other
        let len = (self.to * 0.8).clamp(self.sr * 0.03, self.sr * 0.6);
        self.left -= 1.0;
        if self.left <= 0.0 {
            self.left += len * 0.25;
            let k = self.head;
            self.head = (k + 1) % 4;
            let s = (self.turn[k] * std::f32::consts::TAU).sin();
            // (a wandering head reads a little faster or slower as well)
            let bend = 1.0 + s * drift * drift * 0.03;
            let ago = self.to + s * drift * drift * 0.02 * self.sr + (rate - 1.0) * len * 0.5;
            let side = pan([-1.0, 1.0, -0.35, 0.35][k] * wide);
            self.cloud.start(Piece { ago, rate: rate * bend, len, edge: 0.5, gain: side.map(|g| g * 0.6) });
        }
        let y = self.cloud.next();
        let back = [0, 1].map(|c| self.cut[c].iter_mut().fold(y[c], |v, f| f.next(v)));
        self.cloud.past.push([0, 1].map(|c| sane(saturate((x[c] + back[c] * fb) * 0.5) * 2.0)));
        y
    }
}

// ---------------------------------------------------------------- two-head delay

const TWO_P: &[ParamDesc] = &[
    choice("Loop sync", SYNC_CHOICES, 5.0),
    log("Loop", 20.0, 4000.0, 800.0, "ms"),
    toggle("Freeze", false),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
    lin("Head 1 speed", -24.0, 24.0, 0.0, "st"),
    toggle("Head 1 backwards", false),
    lin("Head 1 level", 0.0, 100.0, 80.0, "%"),
    lin("Head 1 feedback", 0.0, 100.0, 40.0, "%"),
    lin("Head 1 pan", -100.0, 100.0, -50.0, "%"),
    lin("Head 2 speed", -24.0, 24.0, 7.0, "st"),
    toggle("Head 2 backwards", false),
    lin("Head 2 level", 0.0, 100.0, 60.0, "%"),
    lin("Head 2 feedback", 0.0, 100.0, 20.0, "%"),
    lin("Head 2 pan", -100.0, 100.0, 50.0, "%"),
];
effect!(TWO: TwoHead, TWO_P, "karvus.twohead", "Two-Head Delay", "Space", 0, "A short loop that is always being recorded, and two heads that play it, each at its own speed and direction. They meet the recording again and again, which makes stutters, stairs and backwards swells. Freeze stops recording and leaves the loop to the heads.");

#[derive(Default)]
struct TwoHead {
    buf: [Vec<f32>; 2],
    w: usize,
    /// Each head: where it is, and where it was before it jumped with what is left of the fade.
    at: [f64; 2],
    old: [f64; 2],
    fade: [f32; 2],
    long: f64,
    fresh: bool,
    set: [(f64, f32, f32, [f32; 2]); 2],
    freeze: Smoother,
    hold: f32,
    step: f32,
}

impl TwoHead {
    #[inline]
    fn read(&self, at: f64) -> [f32; 2] {
        let n = self.long as usize;
        let i = at as usize % n;
        let t = (at - at.floor()) as f32;
        let get = |k: usize| [0, 1].map(|c| self.buf[c][k % n]);
        let (p, a, b, d) = (get(i + n - 1), get(i), get(i + 1), get(i + 2));
        [0, 1].map(|c| {
            let c1 = 0.5 * (b[c] - p[c]);
            let c2 = p[c] - 2.5 * a[c] + 2.0 * b[c] - 0.5 * d[c];
            let c3 = 0.5 * (d[c] - p[c]) + 1.5 * (a[c] - b[c]);
            ((c3 * t + c2) * t + c1) * t + a[c]
        })
    }
}

impl Fx for TwoHead {
    fn reset(&mut self, sr: f32) {
        let n = (sr * 8.0) as usize + 8;
        self.buf = [vec![0.0; n], vec![0.0; n]];
        self.freeze.reset(sr, 8.0);
        self.step = 1.0 / (0.008 * sr);
        self.fresh = true;
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let n = self.buf[0].len();
        self.long = (sync_samples(p[0] as usize, p[1], cx.transport, cx.sr) as f64).round().clamp(256.0, n as f64 - 8.0);
        self.w %= self.long as usize;
        for k in 0..2 {
            let q = &p[4 + k * 5..9 + k * 5];
            let speed = 2f64.powf(q[0] as f64 / 12.0) * if q[1] > 0.5 { -1.0 } else { 1.0 };
            self.set[k] = (speed, q[2] / 100.0, q[3] / 100.0, pan(q[4] / 100.0));
            if self.fresh {
                // half a loop and three quarters behind the recording
                self.at[k] = (self.long * [0.5, 0.25][k]).floor();
            }
            self.at[k] = self.at[k].rem_euclid(self.long);
            self.old[k] = self.old[k].rem_euclid(self.long);
        }
        self.fresh = false;
        self.hold = p[2];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let mut y = [0.0; 2];
        let mut back = [0.0; 2];
        let keep = self.freeze.next(self.hold);
        for k in 0..2 {
            let (speed, level, fb, side) = self.set[k];
            // about to meet the place where the recording is? Then over it, softly
            let gap = (self.at[k] - self.w as f64).rem_euclid(self.long);
            let meet = 2.0 + (speed - 1.0).abs() / self.step as f64;
            let near = if speed < 1.0 { gap < meet } else { gap > self.long - meet };
            if self.fade[k] <= 0.0 && near && speed != 1.0 && keep < 0.5 {
                self.old[k] = self.at[k];
                self.at[k] = (self.at[k] + if speed < 1.0 { -1.0 } else { 1.0 } * (2.0 * meet).min(self.long * 0.5)).rem_euclid(self.long);
                self.fade[k] = 1.0;
            }
            let mut v = self.read(self.at[k]);
            if self.fade[k] > 0.0 {
                let o = self.read(self.old[k]);
                let g = crate::dsp::rt::tank::rise(self.fade[k]);
                v = [0, 1].map(|c| v[c] + (o[c] - v[c]) * g);
                self.fade[k] -= self.step;
                self.old[k] = (self.old[k] + speed).rem_euclid(self.long);
            }
            self.at[k] = (self.at[k] + speed).rem_euclid(self.long);
            for c in 0..2 {
                y[c] += v[c] * level * side[c];
                back[c] += v[c] * fb;
            }
        }
        for c in 0..2 {
            let was = self.buf[c][self.w];
            let new = sane(saturate((x[c] + back[c]) * 0.5) * 2.0);
            self.buf[c][self.w] = new + (was - new) * keep;
        }
        self.w += 1;
        if self.w >= self.long as usize {
            self.w = 0;
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    fn click(secs: f32) -> AudioBuf {
        let mut x = AudioBuf::new(2, (secs * SR as f32) as usize, SR);
        x.channels.iter_mut().for_each(|c| c[100..148].fill(0.5));
        x
    }

    /// The loudest 10 ms after `from`, in seconds from the click.
    fn peak_at(c: &[f32], from: f32, to: f32) -> f32 {
        let (a, b) = ((from * 48_000.0) as usize, (to * 48_000.0) as usize);
        ((a..b.min(c.len())).max_by(|i, j| c[*i].abs().total_cmp(&c[*j].abs())).unwrap() as f32 - 124.0) / 48_000.0
    }

    #[test]
    fn heads_share_the_tape() {
        let set = [("Mix", 100.0), ("Feedback", 0.0), ("Wow", 0.0), ("Sync", 5.0)];
        // (half a bar is a second: heads at 1/3, 2/3 and 1)
        for (k, want) in [(0.0, 1.0 / 3.0), (1.0, 2.0 / 3.0), (2.0, 1.0)] {
            let y = render("karvus.tapedelay", &[&set[..], &[("Heads", k)]].concat(), &click(1.5));
            let at = peak_at(&y.channels[0], 0.05, 1.5);
            assert!((at - want).abs() < 0.002, "{k}: {at}");
        }
        // howls, but stays on the tape
        let y = render("karvus.tapedelay", &[("Feedback", 130.0), ("Mix", 100.0), ("Sync", 2.0), ("Low cut", 20.0)], &sine(300.0, 10.0, 0.3, SR));
        let last = rms(&y.channels[0][9 * 48_000..]);
        assert!(last > 0.1 && y.channels[0].iter().all(|v| v.abs() < 4.0), "{last}");
    }

    #[test]
    fn taps_are_where_they_are_put() {
        let mut set = vec![("Mix", 100.0), ("Feedback", 0.0), ("Grid", 1.0)];
        for (n, l) in [("Tap 2 level", 0.0), ("Tap 3 level", 0.0), ("Tap 4 level", 0.0), ("Tap 5 level", 0.0)] {
            set.push((n, l));
        }
        let y = render("karvus.multitap", &[&set[..], &[("Tap 1 step", 5.0), ("Tap 1 pan", -100.0)]].concat(), &click(2.0));
        assert!((peak_at(&y.channels[0], 0.01, 2.0) - 0.625).abs() < 0.001);
        assert!(rms(&y.channels[1]) < 1e-4);
        let y = render("karvus.multitap", &[&set[..], &[("Tap 1 step", 5.0), ("Swing", 50.0)]].concat(), &click(2.0));
        assert!(peak_at(&y.channels[0], 0.01, 2.0) > 0.65);
    }

    #[test]
    fn each_echo_climbs() {
        let mut x = sine(300.0, 2.0, 0.4, SR);
        x.channels.iter_mut().for_each(|c| c[9600..].fill(0.0));
        let y = render("karvus.pitchdelay", &[("Mix", 100.0), ("Sync", 5.0), ("Shift", 7.0), ("Feedback", 90.0)], &x);
        // (a second each) the first as it was; here half a bar is 1 s, so only it fits
        let part = |hz: f32, from: usize| tone_level(&y.channels[0][from..from + 9000], hz, SR);
        assert!(part(300.0, 48_300) > 0.2, "{}", part(300.0, 48_300));
        let y = render("karvus.pitchdelay", &[("Mix", 100.0), ("Sync", 4.0), ("Shift", 7.0), ("Feedback", 90.0)], &x);
        let part = |hz: f32, from: usize| tone_level(&y.channels[0][from..from + 7000], hz, SR);
        assert!(part(449.5, 49_000) > 0.1 && part(449.5, 49_000) > part(300.0, 49_000) * 3.0, "{} {}", part(449.5, 49_000), part(300.0, 49_000));
    }

    #[test]
    fn floating_heads_change_the_pitch() {
        let y = |rate: f32| render("karvus.floaty", &[("Mix", 100.0), ("Play rate", rate), ("Feedback", 0.0), ("Drift", 0.0)], &sine(400.0, 3.0, 0.3, SR));
        let has = |y: &AudioBuf, hz: f32| tone_level(&y.channels[0][48_000..], hz, SR);
        let (one, two) = (y(1.0), y(2.0));
        assert!(has(&one, 400.0) > 0.1 && has(&two, 800.0) > has(&two, 400.0) * 3.0, "{} {} {}", has(&one, 400.0), has(&two, 800.0), has(&two, 400.0));
    }

    #[test]
    fn two_heads_two_pitches() {
        let set = [("Mix", 100.0), ("Head 1 feedback", 0.0), ("Head 2 feedback", 0.0), ("Head 1 pan", -100.0), ("Head 2 pan", 100.0), ("Head 2 speed", 12.0)];
        let y = render("karvus.twohead", &set, &sine(300.0, 4.0, 0.3, SR));
        let has = |c: usize, hz: f32| tone_level(&y.channels[c][96_000..], hz, SR);
        assert!(has(0, 300.0) > 0.15 && has(1, 600.0) > has(1, 300.0) * 3.0, "{} {} {}", has(0, 300.0), has(1, 600.0), has(1, 300.0));
        // jumps are soft
        let step = y.channels[1][24_000..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.08, "{step}");
        // frozen, it goes on
        let mut x = sine(300.0, 4.0, 0.3, SR);
        x.channels.iter_mut().for_each(|c| c[48_000..].fill(0.0));
        assert!(rms(&render("karvus.twohead", &set, &x).channels[0][170_000..]) < 1e-3);
    }
}
