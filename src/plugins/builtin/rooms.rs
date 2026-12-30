//! Reverbs over one tank (`rt::tank`): Plate, Cathedral, Small Room, Shimmer, Endless Pad,
//! Cloud Reverb and Hybrid Room; and Gated Reverb, which has none.
//!
//! Endless Pad follows the idea of Galactic (Airwindows, Chris Johnson, MIT), Cloud Reverb that
//! of Cloud Seed (Ghost Note Audio, MIT); the code is Karvus's own.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::conv::{Convolver, Impulse};
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, ParamDesc};
use crate::dsp::rt::shift::{Past, Splice};
use crate::dsp::rt::tank::{rise, Build, Tank, Tune};
use crate::dsp::rt::{db_to_gain, saturate, sync_samples, Biquad, DelayLine, Diffuser, Noise, Smoother, SYNC_CHOICES};

/// Low and high cut, and width, on what a reverb gives.
#[derive(Default)]
struct Finish {
    cut: [[Biquad; 2]; 2],
    width: f32,
}

impl Finish {
    fn set(&mut self, low: f32, high: f32, width: f32, sr: f32) {
        for c in &mut self.cut {
            c[0].c = biquad_coeffs(1, low, 0.7, 0.0, sr);
            c[1].c = biquad_coeffs(0, high.min(sr * 0.45), 0.7, 0.0, sr);
        }
        self.width = width / 100.0;
    }
    #[inline]
    fn next(&mut self, y: [f32; 2]) -> [f32; 2] {
        let y = [0, 1].map(|c| self.cut[c].iter_mut().fold(y[c], |v, b| b.next(v)));
        let (m, s) = (0.5 * (y[0] + y[1]), 0.5 * (y[0] - y[1]) * self.width);
        [m + s, m - s]
    }
}

/// A delay before the reverb.
#[derive(Default)]
struct Before {
    line: [DelayLine; 2],
    late: Smoother,
    to: f32,
}

impl Before {
    fn reset(&mut self, most_ms: f32, sr: f32) {
        self.line.iter_mut().for_each(|l| l.resize((most_ms * 0.001 * sr) as usize + 8));
        self.late.reset(sr, 40.0);
    }
    #[inline]
    fn next(&mut self, x: [f32; 2]) -> [f32; 2] {
        let d = self.late.next(self.to) + 1.0;
        [0, 1].map(|c| {
            self.line[c].write(x[c]);
            self.line[c].read(d)
        })
    }
}

// ---------------------------------------------------------------- plate, cathedral, small room

const PLATE_P: &[ParamDesc] = &[
    log("Decay", 0.3, 12.0, 1.8, "s"),
    log("Pre-delay", 0.0, 250.0, 0.0, "ms"),
    lin("Bright", 0.0, 100.0, 70.0, "%"),
    lin("Size", 50.0, 150.0, 100.0, "%"),
    lin("Movement", 0.0, 100.0, 25.0, "%"),
    log("Low cut", 20.0, 1000.0, 120.0, "Hz"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    lin("Mix", 0.0, 100.0, 25.0, "%"),
];
const HALL_P: &[ParamDesc] = &[
    log("Decay", 1.0, 30.0, 6.0, "s"),
    log("Pre-delay", 0.0, 250.0, 30.0, "ms"),
    lin("Bright", 0.0, 100.0, 35.0, "%"),
    lin("Size", 50.0, 150.0, 100.0, "%"),
    lin("Movement", 0.0, 100.0, 30.0, "%"),
    log("Low cut", 20.0, 1000.0, 60.0, "Hz"),
    lin("Width", 0.0, 200.0, 120.0, "%"),
    lin("Mix", 0.0, 100.0, 25.0, "%"),
];
const ROOM_P: &[ParamDesc] = &[
    log("Decay", 0.08, 2.0, 0.4, "s"),
    log("Pre-delay", 0.0, 250.0, 0.0, "ms"),
    lin("Bright", 0.0, 100.0, 55.0, "%"),
    lin("Size", 50.0, 150.0, 100.0, "%"),
    lin("Movement", 0.0, 100.0, 10.0, "%"),
    log("Low cut", 20.0, 1000.0, 80.0, "Hz"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    lin("Mix", 0.0, 100.0, 25.0, "%"),
];
effect!(PLATE: Plate, PLATE_P, "karvus.plate", "Plate", "Space", 0, "A steel plate that is shaken by the sound: dense and bright from the first moment, without the echoes of a room. For voices and snares.");
effect!(HALL: Hall, HALL_P, "karvus.cathedral", "Cathedral", "Space", 0, "A huge stone room. The tail grows for a moment before it fades, dark and slow, and stays long after the sound is over.");
effect!(ROOM: Room, ROOM_P, "karvus.smallroom", "Small Room", "Space", 0, "A real, small room around a dry recording: you hear the walls close by rather than a tail. Makes samples from different places sit together.");

const PLATE_B: Build = Build { lines: [13.7, 16.9, 19.3, 22.1, 25.7, 29.3, 31.9, 36.1], stages: &[2.3, 4.7, 8.9, 13.1], most_size: 1.5, most_depth: 0.6 };
const HALL_B: Build = Build { lines: [89.3, 101.9, 113.3, 127.1, 139.7, 151.3, 163.7, 179.9], stages: &[17.0, 37.0, 71.0, 113.0], most_size: 1.5, most_depth: 1.6 };
const ROOM_B: Build = Build { lines: [5.3, 6.7, 7.9, 9.1, 10.7, 12.1, 13.7, 15.7], stages: &[5.9, 11.3], most_size: 1.5, most_depth: 0.2 };
/// The first walls: ms, and how loud on each side.
const WALLS: [(f32, f32, f32); 7] = [(1.9, 0.7, 0.35), (3.1, 0.3, 0.65), (4.3, 0.5, 0.2), (6.1, 0.2, 0.5), (8.3, 0.4, 0.25), (10.9, 0.18, 0.38), (13.3, 0.25, 0.2)];

/// What the three have in common.
#[derive(Default)]
struct Body {
    before: Before,
    tank: Tank,
    finish: Finish,
}

impl Body {
    fn reset(&mut self, b: &Build, sr: f32) {
        self.before.reset(250.0, sr);
        self.tank = Tank::new(b, sr);
    }
    /// `high`: where the damping lies when dark and when bright.
    fn prep(&mut self, cx: &Cx, high: (f32, f32), depth: f32) {
        let p = cx.p;
        let bright = p[2] / 100.0;
        self.before.to = p[1] * 0.001 * cx.sr;
        self.tank.set(&Tune { decay: p[0], high: 0.15 + 0.7 * bright, damp: high.0 * (high.1 / high.0).powf(bright), size: p[3] / 100.0, depth: depth * p[4] / 100.0, rate: 0.35, dense: 1.0 });
        self.finish.set(p[5], 4000.0 * 5f32.powf(bright), p[6], cx.sr);
    }
}

#[derive(Default)]
struct Plate {
    body: Body,
    bend: [[Diffuser; 4]; 2],
}

impl Fx for Plate {
    const REST: f32 = 0.6;
    fn reset(&mut self, sr: f32) {
        self.body.reset(&PLATE_B, sr);
        for (c, side) in self.bend.iter_mut().enumerate() {
            for (d, ms) in side.iter_mut().zip([0.21, 0.37, 0.53, 0.83]) {
                d.resize(((ms + c as f32 * 0.03) * 0.001 * sr) as usize, 0.6);
            }
        }
    }
    fn prep(&mut self, cx: &Cx) {
        self.body.prep(cx, (1800.0, 9000.0), 0.6);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let x = self.body.before.next(x);
        // in metal the highs run ahead
        let x = [0, 1].map(|c| self.bend[c].iter_mut().fold(x[c], |v, d| d.next(v)));
        let y = self.body.tank.next(x);
        self.body.finish.next(y)
    }
}

#[derive(Default)]
struct Hall {
    body: Body,
}

impl Fx for Hall {
    const REST: f32 = 1.5;
    fn reset(&mut self, sr: f32) {
        self.body.reset(&HALL_B, sr);
    }
    fn prep(&mut self, cx: &Cx) {
        self.body.prep(cx, (900.0, 6000.0), 1.6);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let x = self.body.before.next(x);
        let y = self.body.tank.next(x);
        self.body.finish.next(y)
    }
}

#[derive(Default)]
struct Room {
    body: Body,
    walls: [DelayLine; 2],
    size: Smoother,
    to: f32,
    ms: f32,
}

impl Fx for Room {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.body.reset(&ROOM_B, sr);
        self.ms = sr * 0.001;
        self.size.reset(sr, 120.0);
        self.walls.iter_mut().for_each(|w| w.resize((sr * 0.025) as usize));
    }
    fn prep(&mut self, cx: &Cx) {
        self.to = cx.p[3] / 100.0;
        self.body.prep(cx, (2000.0, 8000.0), 0.2);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let x = self.body.before.next(x);
        let far = self.size.next(self.to) * self.ms;
        let mut early = [0.0; 2];
        for c in 0..2 {
            self.walls[c].write(x[c]);
            for (ms, near, other) in WALLS {
                let v = self.walls[c].read(ms * far + 1.0);
                early[c] += v * near;
                early[1 - c] += v * other;
            }
        }
        let y = self.body.tank.next([0, 1].map(|c| 0.5 * x[c] + 0.5 * early[c]));
        self.body.finish.next([0, 1].map(|c| early[c] * 0.55 + y[c] * 0.8))
    }
}

// ---------------------------------------------------------------- shimmer

const SHIMMER_P: &[ParamDesc] = &[
    log("Decay", 1.0, 40.0, 7.0, "s"),
    lin("Interval", -24.0, 24.0, 12.0, "st"),
    lin("Shimmer", 0.0, 100.0, 50.0, "%"),
    lin("Second interval", -24.0, 24.0, 7.0, "st"),
    lin("Second amount", 0.0, 100.0, 0.0, "%"),
    log("Tone", 500.0, 16_000.0, 5000.0, "Hz"),
    lin("Size", 50.0, 150.0, 100.0, "%"),
    log("Pre-delay", 0.0, 250.0, 20.0, "ms"),
    log("Low cut", 20.0, 1000.0, 150.0, "Hz"),
    lin("Mix", 0.0, 100.0, 35.0, "%"),
];
effect!(SHIMMER: Shimmer, SHIMMER_P, "karvus.shimmer", "Shimmer", "Space", 0, "A long reverb whose tail is shifted and sent through itself again, so each note climbs in a glowing ladder of octaves. Interval is how far each step goes, Shimmer how much climbs; a second interval builds chords. Tone keeps the top soft.");

#[derive(Default)]
struct Shimmer {
    before: Before,
    tank: Tank,
    finish: Finish,
    past: Past,
    head: [Splice; 2],
    tone: [Biquad; 2],
    low: [Biquad; 2],
    back: [f32; 2],
    set: [f32; 4],
    range: f32,
    sr: f32,
}

impl Fx for Shimmer {
    const REST: f32 = 2.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.before.reset(250.0, sr);
        self.tank = Tank::new(&Build { lines: [47.3, 55.9, 63.1, 71.9, 79.3, 87.7, 97.1, 107.9], stages: &[9.0, 19.0, 37.0], most_size: 1.5, most_depth: 1.5 }, sr);
        self.range = sr * 0.07;
        self.past.resize(Splice::room(self.range, sr));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.before.to = p[7] * 0.001 * cx.sr;
        self.tank.set(&Tune { decay: p[0], high: 0.6, damp: p[5], size: p[6] / 100.0, depth: 0.7, rate: 0.4, dense: 1.0 });
        self.finish.set(p[8], 18_000.0, 110.0, cx.sr);
        let up = |st: f32| 2f32.powf(st / 12.0);
        // (together below what the tank takes away, so it always fades)
        let (a, b) = (p[2] / 100.0, p[4] / 100.0);
        let most = 0.55 / (a + b).max(1.0);
        self.set = [up(p[1]), a * most, up(p[3]), b * most];
        for c in 0..2 {
            self.tone[c].c = biquad_coeffs(0, p[5].min(cx.sr * 0.45), 0.6, 0.0, cx.sr);
            self.low[c].c = biquad_coeffs(1, 90.0, 0.7, 0.0, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let x = self.before.next(x);
        let y = self.tank.next([x[0] + self.back[0], x[1] + self.back[1]]);
        self.past.push(y);
        let [r1, g1, r2, g2] = self.set;
        let mut up = [0.0; 2];
        for (h, (r, g)) in self.head.iter_mut().zip([(r1, g1), (r2, g2)]) {
            if g > 0.0 {
                let v = h.next(&self.past, r, 0.0, self.range, self.sr);
                up = [up[0] + v[0] * g, up[1] + v[1] * g];
            }
        }
        self.back = [0, 1].map(|c| saturate(self.low[c].next(self.tone[c].next(up[c]))));
        self.finish.next([0, 1].map(|c| y[c] + self.back[c] * 0.5))
    }
}

// ---------------------------------------------------------------- endless pad

const PAD_P: &[ParamDesc] = &[
    lin("Replace", 0.0, 100.0, 25.0, "%"),
    lin("Brightness", 0.0, 100.0, 50.0, "%"),
    lin("Detune", 0.0, 100.0, 40.0, "%"),
    lin("Size", 20.0, 300.0, 150.0, "%"),
    log("Low cut", 20.0, 1000.0, 100.0, "Hz"),
    lin("Width", 0.0, 200.0, 130.0, "%"),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
];
effect!(PAD: Pad, PAD_P, "karvus.endlesspad", "Endless Pad", "Space", 0, "Turns anything into a drifting pad. Replace is how quickly new sound pushes the old out: at 0 what is inside hangs forever and nothing new gets in. Detune lets the tail float around its pitch.");

#[derive(Default)]
struct Pad {
    tank: Tank,
    finish: Finish,
    drift: [DelayLine; 2],
    turn: f32,
    step: f32,
    far: f32,
    new: f32,
    gain: Smoother,
}

impl Fx for Pad {
    fn reset(&mut self, sr: f32) {
        self.tank = Tank::new(&Build { lines: [61.3, 73.1, 83.9, 97.3, 109.7, 127.3, 139.9, 157.1], stages: &[13.0, 29.0, 53.0], most_size: 3.0, most_depth: 4.0 }, sr);
        self.drift.iter_mut().for_each(|d| d.resize((sr * 0.03) as usize));
        self.gain.reset(sr, 60.0);
        self.step = 0.23 / sr;
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let (r, bright, detune) = (p[0] / 100.0, p[1] / 100.0, p[2] / 100.0);
        // 0: never; then from a minute and a half to one second
        let decay = if p[0] <= 0.0 { 1e6 } else { 90.0 * (1.0f32 / 90.0).powf(r) };
        // (what is held must not grow)
        self.new = if p[0] <= 0.0 { 0.0 } else { (0.35 + 0.65 * r).min(1.0) };
        self.tank.set(&Tune { decay, high: if p[0] <= 0.0 { 1.0 } else { 0.25 + 0.7 * bright }, damp: 1500.0 * 6f32.powf(bright), size: p[3] / 100.0, depth: 4.0 * detune * detune, rate: 0.17, dense: 1.0 });
        self.far = detune * 0.008 * cx.sr;
        self.finish.set(p[4], 3000.0 * 6f32.powf(bright), p[5], cx.sr);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        self.turn = (self.turn + self.step).fract();
        let new = self.gain.next(self.new);
        let y = self.tank.next([x[0] * new, x[1] * new]);
        let y = [0, 1].map(|c| {
            self.drift[c].write(y[c]);
            let s = ((self.turn + c as f32 * 0.25) * std::f32::consts::TAU).sin();
            self.drift[c].read(2.0 + self.far * (1.0 + s))
        });
        self.finish.next(y)
    }
}

// ---------------------------------------------------------------- cloud reverb

const TAPS: usize = 40;
const CLOUD_P: &[ParamDesc] = &[
    int("Taps", 0.0, TAPS as f32, 18.0),
    log("Tap length", 10.0, 800.0, 160.0, "ms"),
    lin("Tap shape", -100.0, 100.0, 50.0, "%"),
    lin("Taps level", -48.0, 12.0, -9.0, "dB"),
    lin("Diffusion", 0.0, 100.0, 80.0, "%"),
    log("Decay", 0.3, 40.0, 4.0, "s"),
    lin("Size", 30.0, 250.0, 100.0, "%"),
    log("Damping", 500.0, 18_000.0, 6000.0, "Hz"),
    lin("Movement", 0.0, 100.0, 50.0, "%"),
    log("Movement rate", 0.05, 5.0, 0.6, "Hz"),
    int("Seed", 0.0, 99.0, 1.0),
    log("Low cut", 20.0, 1000.0, 60.0, "Hz"),
    log("High cut", 1000.0, 20_000.0, 16_000.0, "Hz"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    lin("Mix", 0.0, 100.0, 30.0, "%"),
];
effect!(CLOUD: Clouds, CLOUD_P, "karvus.cloudreverb", "Cloud Reverb", "Space", 0, "A reverb in two parts: a spray of single echoes, then a moving tail grown from them. With few taps it is an odd echo, with many a wide cloud. Tap shape above 0 lets the echoes fade, below 0 they swell; each Seed scatters them differently.");

#[derive(Default)]
struct Clouds {
    line: [DelayLine; 2],
    taps: [Vec<(f32, f32)>; 2],
    count: usize,
    made: (f32, f32),
    long: Smoother,
    to: f32,
    level: f32,
    norm: f32,
    tank: Tank,
    finish: Finish,
}

impl Fx for Clouds {
    const REST: f32 = 2.5;
    fn reset(&mut self, sr: f32) {
        self.made = (-1.0, 0.0);
        self.taps = [vec![(0.0, 0.0); TAPS], vec![(0.0, 0.0); TAPS]];
        self.line.iter_mut().for_each(|l| l.resize((sr * 0.82) as usize));
        self.long.reset(sr, 120.0);
        self.tank = Tank::new(&Build { lines: [37.1, 47.9, 61.3, 71.7, 83.1, 97.7, 109.3, 127.9], stages: &[7.0, 17.0, 31.0, 59.0], most_size: 2.5, most_depth: 3.0 }, sr);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.count = p[0] as usize;
        if self.made != (p[10], p[2]) {
            self.made = (p[10], p[2]);
            for (c, side) in self.taps.iter_mut().enumerate() {
                let mut n = Noise(0x0C10_0D00 + p[10] as u32 * 2654 + c as u32 * 77_777);
                for (k, t) in side.iter_mut().enumerate() {
                    // (spread by thirds of a golden turn: any number of them covers the length)
                    let at = ((k as f32 + 1.0) * 0.618_034).fract() * 0.8 + 0.2 * (0.5 + 0.5 * n.next());
                    let shape = p[2] / 100.0;
                    let g = 10f32.powf(-1.5 * if shape >= 0.0 { shape * at } else { -shape * (1.0 - at) });
                    *t = (at, g * if n.next() > 0.0 { 1.0 } else { -1.0 });
                }
            }
        }
        let sum: f32 = self.taps[0][..self.count].iter().map(|t| t.1 * t.1).sum();
        self.norm = if self.count > 0 { 1.0 / sum.sqrt().max(1e-3) } else { 0.0 };
        self.to = p[1] * 0.001 * cx.sr;
        self.level = db_to_gain(p[3]);
        self.tank.set(&Tune { decay: p[5], high: 0.45, damp: p[7], size: p[6] / 100.0, depth: 3.0 * (p[8] / 100.0).powi(2), rate: p[9], dense: p[4] / 100.0 });
        self.finish.set(p[11], p[12], p[13], cx.sr);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let long = self.long.next(self.to);
        let taps = [0, 1].map(|c| {
            self.line[c].write(x[c]);
            let mut s = 0.0;
            for (at, g) in &self.taps[c][..self.count] {
                s += self.line[c].read(1.0 + at * long) * g;
            }
            s * self.norm
        });
        let feed = if self.count > 0 { taps } else { x };
        let y = self.tank.next(feed);
        self.finish.next([0, 1].map(|c| y[c] + taps[c] * self.level))
    }
}

// ---------------------------------------------------------------- hybrid room

const STARTS: &[&str] = &["Wooden room", "Bathroom", "Stairway", "Car", "Metal box", "Own file"];
pub const START: usize = 0;
pub const OWN: usize = 5;
const HYBRID_P: &[ParamDesc] = &[
    choice("Start", STARTS, 0.0),
    lin("Start level", -48.0, 12.0, 0.0, "dB"),
    lin("Tail level", -48.0, 12.0, -6.0, "dB"),
    log("Decay", 0.2, 20.0, 1.5, "s"),
    log("Tail delay", 0.0, 250.0, 30.0, "ms"),
    lin("Through the start", 0.0, 100.0, 60.0, "%"),
    lin("Bright", 0.0, 100.0, 50.0, "%"),
    log("Low cut", 20.0, 1000.0, 60.0, "Hz"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    lin("Mix", 0.0, 100.0, 30.0, "%"),
];
effect!(HYBRID: Hybrid, HYBRID_P, "karvus.hybridroom", "Hybrid Room", "Space", 0, "The first moments come from the recording of a place, the tail is worked out: real walls, with any length you like. Load an impulse of your own for the start (its first 0.3 seconds count). Through the start is how much of the place also colours the tail.");

/// A made-up impulse of a place: single echoes that get denser, and what the walls keep.
fn place(kind: usize, sr: f32) -> Impulse {
    // (length ms, echoes, dark Hz, ring Hz, how much it rings)
    let (ms, many, dark, ring, much) = [(70.0f32, 60, 4500.0f32, 190.0f32, 0.3f32), (120.0, 220, 11_000.0, 620.0, 0.25), (260.0, 160, 6000.0, 310.0, 0.3), (28.0, 50, 2600.0, 130.0, 0.6), (150.0, 130, 9000.0, 870.0, 0.8)][kind.min(4)];
    let n = (ms * 0.001 * sr) as usize;
    let channels: Vec<Vec<f32>> = (0..2)
        .map(|c| {
            let mut rnd = Noise(0x91AC_E000 + kind as u32 * 977 + c * 40_961);
            let mut x = vec![0.0f32; n];
            for k in 0..many {
                let t = ((k as f32 + 0.5 + 0.5 * rnd.next()) / many as f32).powf(0.7);
                let i = (t * (n - 1) as f32) as usize;
                x[i.min(n - 1)] += (rnd.next().signum()) * (0.5 + 0.5 * rnd.next().abs()) * 10f32.powf(-2.2 * t);
            }
            let mut low = Biquad::new(biquad_coeffs(0, dark.min(sr * 0.45), 0.6, 0.0, sr));
            let mut bell = Biquad::new(biquad_coeffs(2, ring * (1.0 + 0.03 * c as f32), 9.0, 0.0, sr));
            let mut bell2 = Biquad::new(biquad_coeffs(2, ring * 2.37, 9.0, 0.0, sr));
            for v in x.iter_mut() {
                let d = *v;
                *v = low.next(d) + (bell.next(d) + bell2.next(d)) * much * 2.0;
            }
            for (i, v) in x.iter_mut().enumerate() {
                *v *= rise((n - i) as f32 / (n as f32 * 0.3));
            }
            x
        })
        .collect();
    let e: f32 = channels.iter().map(|c| c.iter().map(|v| v * v).sum::<f32>()).fold(0.0, f32::max);
    let g = 1.0 / e.sqrt().max(1e-6);
    Impulse::new(&channels.iter().map(|c| c.iter().map(|v| v * g).collect()).collect::<Vec<_>>())
}

struct Hybrid {
    conv: [Convolver; 2],
    places: Vec<Impulse>,
    own: Option<Impulse>,
    kind: usize,
    before: Before,
    tank: Tank,
    finish: Finish,
    set: [f32; 3],
}

impl Default for Hybrid {
    fn default() -> Self {
        Self { conv: [Convolver::new(1), Convolver::new(1)], places: Vec::new(), own: None, kind: 0, before: Before::default(), tank: Tank::default(), finish: Finish::default(), set: [0.0; 3] }
    }
}

impl Fx for Hybrid {
    const REST: f32 = 1.0;
    fn reset(&mut self, sr: f32) {
        let most = ((sr * 0.3) as usize).max(super::amp::MOST);
        self.conv = [Convolver::new(most), Convolver::new(most)];
        self.places = (0..OWN).map(|k| place(k, sr)).collect();
        self.before.reset(250.0, sr);
        self.tank = Tank::new(&Build { lines: [31.7, 37.3, 43.1, 49.9, 57.1, 63.7, 71.3, 79.1], stages: &[6.0, 13.0, 27.0], most_size: 1.0, most_depth: 0.5 }, sr);
    }
    fn take(&mut self, mail: &mut Option<Box<dyn std::any::Any + Send>>) {
        if let Some(m) = mail.as_mut().and_then(|m| m.downcast_mut::<Impulse>()) {
            std::mem::swap(self.own.get_or_insert_with(Impulse::empty), m);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.kind = p[START] as usize;
        let level = |db: f32| if db <= -47.9 { 0.0 } else { db_to_gain(db) };
        self.set = [level(p[1]), level(p[2]), p[5] / 100.0];
        self.before.to = p[4] * 0.001 * cx.sr;
        let bright = p[6] / 100.0;
        self.tank.set(&Tune { decay: p[3], high: 0.2 + 0.6 * bright, damp: 1200.0 * 7f32.powf(bright), size: 1.0, depth: 0.25, rate: 0.5, dense: 1.0 });
        self.finish.set(p[7], 5000.0 * 4f32.powf(bright), p[8], cx.sr);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [start, tail, through] = self.set;
        // (without a file of one's own: the first place)
        let ir = if self.kind == OWN { self.own.as_ref().unwrap_or(&self.places[0]) } else { &self.places[self.kind] };
        let first = [0, 1].map(|c| self.conv[c].next(x[c], ir, c));
        let feed = self.before.next([0, 1].map(|c| x[c] + (first[c] - x[c]) * through));
        let y = self.tank.next(feed);
        self.finish.next([0, 1].map(|c| first[c] * start + y[c] * tail))
    }
}

// ---------------------------------------------------------------- gated reverb

const SHAPES: &[&str] = &["Gate", "Flat", "Reverse", "Swell"];
const BURST: usize = 48;
const GATED_P: &[ParamDesc] = &[
    choice("Shape", SHAPES, 0.0),
    choice("Sync", SYNC_CHOICES, 0.0),
    log("Length", 50.0, 2000.0, 320.0, "ms"),
    lin("Density", 0.0, 100.0, 85.0, "%"),
    log("Pre-delay", 0.0, 250.0, 0.0, "ms"),
    log("Tone", 500.0, 18_000.0, 7000.0, "Hz"),
    log("Low cut", 20.0, 1000.0, 120.0, "Hz"),
    lin("Width", 0.0, 200.0, 130.0, "%"),
    lin("Mix", 0.0, 100.0, 40.0, "%"),
];
effect!(GATED: Gated, GATED_P, "karvus.gatedreverb", "Gated Reverb", "Space", 0, "A burst of reverb with a hard end, the drum sound of the eighties. Reverse grows towards its end, Swell comes and goes. The length is the length, however loud the hit was; with Sync it ends on the beat.");

#[derive(Default)]
struct Gated {
    before: Before,
    diff: [[Diffuser; 4]; 2],
    line: [DelayLine; 2],
    taps: [Vec<(f32, f32)>; 2],
    long: Smoother,
    to: f32,
    shape: usize,
    made: usize,
    finish: Finish,
}

impl Fx for Gated {
    const REST: f32 = 3.0;
    fn reset(&mut self, sr: f32) {
        self.made = usize::MAX;
        self.taps = [vec![(0.0, 0.0); BURST], vec![(0.0, 0.0); BURST]];
        self.before.reset(250.0, sr);
        self.long.reset(sr, 120.0);
        self.line.iter_mut().for_each(|l| l.resize((sr * 2.05) as usize));
        for (c, side) in self.diff.iter_mut().enumerate() {
            for (d, ms) in side.iter_mut().zip([3.1, 5.3, 8.9, 13.7]) {
                d.resize(((ms + 0.4 * c as f32) * 0.001 * sr) as usize, 0.0);
            }
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.shape = p[0] as usize;
        if self.made != self.shape {
            self.made = self.shape;
            for (c, side) in self.taps.iter_mut().enumerate() {
                let mut n = Noise(0x6A7E_D000 + c as u32 * 31_337);
                let mut sum = 0.0;
                for (k, t) in side.iter_mut().enumerate() {
                    let at = (k as f32 + 0.5 + 0.45 * n.next()) / BURST as f32;
                    let g = match self.shape {
                        0 => 1.0 - 0.75 * at,
                        1 => 1.0,
                        2 => 0.02 + at * at,
                        _ => (at * std::f32::consts::PI).sin(),
                    };
                    sum += g * g;
                    *t = (at, g * if n.next() > 0.0 { 1.0 } else { -1.0 });
                }
                side.iter_mut().for_each(|t| t.1 /= sum.sqrt());
            }
        }
        self.to = sync_samples(p[1] as usize, p[2], cx.transport, cx.sr).min(cx.sr * 2.0);
        self.diff.iter_mut().flatten().for_each(|d| d.g = 0.72 * p[3] / 100.0);
        self.before.to = p[4] * 0.001 * cx.sr;
        self.finish.set(p[6], p[5], p[7], cx.sr);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let x = self.before.next(x);
        let long = self.long.next(self.to);
        let y = [0, 1].map(|c| {
            let v = self.diff[c].iter_mut().fold(x[c], |v, d| d.next(v));
            self.line[c].write(v);
            self.taps[c].iter().map(|(at, g)| self.line[c].read(1.0 + at * long) * g).sum::<f32>()
        });
        self.finish.next(y)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    fn burst(secs: f32) -> AudioBuf {
        let mut x = AudioBuf::new(2, (secs * SR as f32) as usize, SR);
        let mut n = crate::dsp::rt::Noise(11);
        for i in 0..960 {
            let v = n.next() * 0.5;
            (x.channels[0][i], x.channels[1][i]) = (v, v);
        }
        x
    }

    fn at(y: &AudioBuf, secs: f32) -> f32 {
        let a = (secs * SR as f32) as usize;
        rms(&y.channels[0][a..(a + 2400).min(y.len())])
    }

    #[test]
    fn rooms_differ_in_size() {
        // how long until each has faded by 40 dB from its loudest
        let len = |id: &str| {
            let y = render(id, &[("Mix", 100.0)], &burst(12.0));
            let l: Vec<f32> = (0..230).map(|k| at(&y, k as f32 * 0.05)).collect();
            let top = l.iter().fold(0.0f32, |a, b| a.max(*b));
            l.iter().rposition(|v| *v > top * 0.01).unwrap() as f32 * 0.05
        };
        let (room, plate, hall) = (len("karvus.smallroom"), len("karvus.plate"), len("karvus.cathedral"));
        assert!(room < 0.6 && plate > room * 2.0 && hall > plate * 2.0, "{room} {plate} {hall}");
    }

    #[test]
    fn a_shimmer_climbs() {
        let y = |v: f32| render("karvus.shimmer", &[("Mix", 100.0), ("Shimmer", v), ("Low cut", 20.0)], &sine(440.0, 3.0, 0.3, SR));
        let up = |y: &AudioBuf| tone_level(&y.channels[0], 880.0, SR) / tone_level(&y.channels[0], 440.0, SR);
        assert!(up(&y(100.0)) > 0.08 && up(&y(0.0)) < 0.01, "{} {}", up(&y(100.0)), up(&y(0.0)));
        // and still fades, with everything up
        let mut x = burst(20.0);
        x.channels.iter_mut().for_each(|c| c[960..].fill(0.0));
        let y = render("karvus.shimmer", &[("Mix", 100.0), ("Shimmer", 100.0), ("Second amount", 100.0), ("Decay", 5.0)], &x);
        assert!(at(&y, 19.0) < at(&y, 1.0) * 0.1, "{} {}", at(&y, 1.0), at(&y, 19.0));
    }

    #[test]
    fn a_pad_hangs_on() {
        let y = render("karvus.endlesspad", &[("Mix", 100.0), ("Replace", 10.0)], &burst(8.0));
        assert!(at(&y, 7.0) > at(&y, 1.0) * 0.4, "{} {}", at(&y, 1.0), at(&y, 7.0));
        let y = render("karvus.endlesspad", &[("Mix", 100.0), ("Replace", 100.0)], &burst(8.0));
        assert!(at(&y, 7.0) < at(&y, 0.3) * 0.01);
    }

    #[test]
    fn a_gate_ends_when_it_says() {
        for (k, name) in super::SHAPES.iter().enumerate() {
            let y = render("karvus.gatedreverb", &[("Mix", 100.0), ("Shape", k as f32), ("Length", 500.0), ("Density", 50.0)], &burst(1.5));
            assert!(at(&y, 0.75) < at(&y, 0.25) * 0.05, "{name}: {} {}", at(&y, 0.25), at(&y, 0.75));
            let (first, last) = (at(&y, 0.05), at(&y, 0.42));
            match k {
                0 => assert!(first > last * 1.5),
                2 => assert!(last > first * 3.0, "{first} {last}"),
                _ => {}
            }
        }
    }

    #[test]
    fn taps_come_first() {
        // single echoes, then the tail
        let y = render("karvus.cloudreverb", &[("Mix", 100.0), ("Taps", 5.0), ("Taps level", 0.0), ("Decay", 0.3)], &burst(2.0));
        assert!(at(&y, 0.1) > 1e-3 && at(&y, 1.8) < 1e-3);
        let other = render("karvus.cloudreverb", &[("Mix", 100.0), ("Taps", 5.0), ("Taps level", 0.0), ("Decay", 0.3), ("Seed", 2.0)], &burst(2.0));
        assert!(other.channels[0] != y.channels[0]);
    }

    #[test]
    fn a_place_then_a_tail() {
        for k in 0..5 {
            let only = |start: f32, tail: f32| render("karvus.hybridroom", &[("Mix", 100.0), ("Start", k as f32), ("Start level", start), ("Tail level", tail)], &burst(2.0));
            let (start, tail) = (only(0.0, -48.0), only(-48.0, 0.0));
            assert!(at(&start, 0.0) > 0.01 && at(&start, 0.4) < 1e-4, "{k}: {} {}", at(&start, 0.0), at(&start, 0.4));
            assert!(at(&tail, 0.4) > 1e-3, "{k}");
        }
    }
}
