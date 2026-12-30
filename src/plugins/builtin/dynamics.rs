//! Levels by frequency and by time: Multiband Compressor, Dynamic EQ, Punch Compressor,
//! Drum Bus, Pumper and Curve Shaper.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::limit::squeeze;
use crate::dsp::rt::split::Split;
use crate::dsp::rt::{db_to_gain, gain_to_db, ms_coef, saturate, sync_samples, Biquad, EnvFollower, Lfo, Smoother, Svf, SYNC_CHOICES};
use crate::plugins::MidiEvent;

// ---------------------------------------------------------------- multiband compressor

macro_rules! bands {
    ($($n:literal, $t:literal;)*) => {
        &[
            choice("Bands", &["3", "4", "5"], 1.0),
            log("Split 1", 40.0, 16_000.0, 120.0, "Hz"),
            log("Split 2", 40.0, 16_000.0, 800.0, "Hz"),
            log("Split 3", 40.0, 16_000.0, 4000.0, "Hz"),
            log("Split 4", 40.0, 16_000.0, 9000.0, "Hz"),
            log("Attack", 0.1, 200.0, 12.0, "ms"),
            log("Release", 10.0, 2000.0, 140.0, "ms"),
            $(
                lin(concat!("Band ", $n, " threshold"), -60.0, 0.0, $t, "dB"),
                lin(concat!("Band ", $n, " ratio"), 1.0, 20.0, 3.0, ":1"),
                lin(concat!("Band ", $n, " lift"), 0.0, 100.0, 0.0, "%"),
                lin(concat!("Band ", $n, " gain"), -24.0, 24.0, 0.0, "dB"),
                toggle(concat!("Band ", $n, " solo"), false),
            )*
            lin("Mix", 0.0, 100.0, 100.0, "%"),
            lin("Output", -24.0, 24.0, 0.0, "dB"),
        ]
    };
}
const MULTI_P: &[ParamDesc] = bands!["1", -26.0; "2", -26.0; "3", -28.0; "4", -30.0; "5", -34.0;];
const MOST: usize = 5;
effect!(MULTI: Multi, MULTI_P, "karvus.multiband", "Multiband Compressor", "Mixing", 5, "A compressor for each of three to five bands. Threshold and Ratio hold loud parts down, Lift brings quiet parts of the band up. Attack and Release are for the middle: the lows take longer, the highs less. With a sidechain the other track's bands do the pressing.");

#[derive(Default)]
struct Multi {
    split: [Split; 2],
    key: [Split; 2],
    dry: [Split; 2],
    env: [EnvFollower; MOST],
    g: [f32; MOST],
    set: [(f32, f32, f32, f32); MOST],
    heard: [bool; MOST],
    many: usize,
    least: [f32; MOST],
}

impl Fx for Multi {
    const REST: f32 = 2.0;
    fn reset(&mut self, _sr: f32) {}
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.many = 3 + p[0] as usize;
        // (in order, whatever the knobs say)
        let mut cuts = [p[1], p[2], p[3], p[4]];
        let n = self.many - 1;
        for k in 1..n {
            cuts[k] = cuts[k].max(cuts[k - 1] * 1.2);
        }
        for c in 0..2 {
            self.split[c].set(&cuts[..n], cx.sr);
            self.key[c].set(&cuts[..n], cx.sr);
            self.dry[c].set(&cuts[..n], cx.sr);
        }
        let any = (0..self.many).any(|k| p[7 + k * 5 + 4] > 0.5);
        for k in 0..MOST {
            let q = &p[7 + k * 5..12 + k * 5];
            self.set[k] = (q[0], q[1], q[2] / 100.0, db_to_gain(q[3]));
            self.heard[k] = !any || q[4] > 0.5;
            let slow = 2f32.powf(1.0 - 2.0 * k as f32 / (self.many - 1) as f32);
            self.env[k].set(cx.sr, p[5] * slow, p[6] * slow);
        }
        self.least = [0.0; MOST];
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let b = [self.split[0].next(x[0]), self.split[1].next(x[1])];
        let k = cx.key.map(|k| [self.key[0].next(k[0][i]), self.key[1].next(k[1][i])]);
        let by = k.unwrap_or(b);
        let mut y = [0.0; 2];
        for n in 0..self.many {
            let (threshold, ratio, lift, gain) = self.set[n];
            let loud = self.env[n].next(by[0][n].abs().max(by[1][n].abs()));
            let db = gain_to_db(loud);
            let mut change = squeeze(db, threshold, ratio, 6.0);
            if lift > 0.0 {
                // up towards the threshold, but not what is hardly there
                change += ((threshold - 6.0 - db).max(0.0) * 0.6 * lift).min(24.0) * ((db + 80.0) / 20.0).clamp(0.0, 1.0);
            }
            self.g[n] = change;
            self.least[n] = self.least[n].min(change);
            if self.heard[n] {
                let g = db_to_gain(change) * gain;
                y[0] += b[0][n] * g;
                y[1] += b[1][n] * g;
            }
        }
        y
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum())
    }
    fn end(&mut self, cx: &Cx) {
        for (k, v) in self.least.iter().enumerate() {
            cx.shared.peak_meter(k, -v);
        }
    }
}

// ---------------------------------------------------------------- dynamic eq

const SHAPES: &[&str] = &["Bell", "Low shelf", "High shelf"];
macro_rules! dyn_bands {
    ($($n:literal, $shape:literal, $hz:literal;)*) => {
        &[
            log("Attack", 0.1, 200.0, 5.0, "ms"),
            log("Release", 10.0, 2000.0, 120.0, "ms"),
            lin("Mix", 0.0, 100.0, 100.0, "%"),
            lin("Output", -24.0, 24.0, 0.0, "dB"),
            $(
                choice(concat!("Band ", $n, " shape"), SHAPES, $shape),
                log(concat!("Band ", $n, " frequency"), 20.0, 20_000.0, $hz, "Hz"),
                log(concat!("Band ", $n, " width"), 0.1, 4.0, 1.0, "oct"),
                lin(concat!("Band ", $n, " gain"), -24.0, 24.0, 0.0, "dB"),
                lin(concat!("Band ", $n, " when loud"), -24.0, 24.0, 0.0, "dB"),
                lin(concat!("Band ", $n, " threshold"), -80.0, 0.0, -30.0, "dB"),
            )*
        ]
    };
}
const DYN: usize = 6;
pub const DYN_FROM: usize = 4;
pub const DYN_EACH: usize = 6;
const DYN_P: &[ParamDesc] = dyn_bands!["1", 1.0, 100.0; "2", 0.0, 300.0; "3", 0.0, 900.0; "4", 0.0, 2500.0; "5", 0.0, 6000.0; "6", 2.0, 10_000.0;];
effect!(DYNEQ: DynEq, DYN_P, "karvus.dyneq", "Dynamic EQ", "Mixing", 6, "An equaliser whose bands move with the sound. Gain is there all the time; When loud is added as the band's own level goes over its threshold (all of it 12 dB above). Below 0 it takes harshness away only where it occurs. With a sidechain the other track moves the bands: room for a voice in a chord.");

#[derive(Default)]
struct DynEq {
    ear: [[Svf; 2]; DYN],
    filter: [[Svf; 2]; DYN],
    low: [[f32; 2]; DYN],
    k: [f32; DYN],
    env: [EnvFollower; DYN],
    g: [Smoother; DYN],
    set: [(usize, f32, f32, f32); DYN],
    now: [f32; DYN],
}

impl DynEq {
    fn on(&self, k: usize) -> bool {
        self.set[k].1 != 0.0 || self.set[k].2 != 0.0
    }
}

impl Fx for DynEq {
    const REST: f32 = 2.0;
    fn reset(&mut self, sr: f32) {
        self.g.iter_mut().for_each(|g| g.reset(sr, 2.0));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        for k in 0..DYN {
            let q = &p[DYN_FROM + k * DYN_EACH..][..DYN_EACH];
            self.set[k] = (q[0] as usize, q[3], q[4], q[5]);
            // (an Svf's `res`: its damping is 1 / Q)
            let damp = (2f32.powf(q[2] / 2.0) - 2f32.powf(-q[2] / 2.0)).min(2.0);
            let res = (2.0 - damp) / 1.98;
            for c in 0..2 {
                self.filter[k][c].set(q[1], res, cx.sr);
                self.ear[k][c].set(q[1], res, cx.sr);
            }
            self.k[k] = 1.0 - (-std::f32::consts::TAU * q[1].min(cx.sr * 0.4) / cx.sr).exp();
            self.env[k].set(cx.sr, p[0], p[1]);
        }
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let by = cx.key.map_or(x, |k| [k[0][i], k[1][i]]);
        let mut y = x;
        for k in 0..DYN {
            if !self.on(k) {
                self.now[k] = 0.0;
                continue;
            }
            let (shape, gain, more, threshold) = self.set[k];
            let heard = [0, 1].map(|c| {
                let f = &mut self.ear[k][c];
                let damp = f.k();
                let o = f.next(by[c]);
                match shape {
                    0 => o.bp * damp,
                    1 => o.lp,
                    _ => o.hp,
                }
            });
            let loud = gain_to_db(self.env[k].next(heard[0].abs().max(heard[1].abs())));
            let over = ((loud - threshold) / 12.0).clamp(0.0, 1.0);
            let db = (gain + more * over).clamp(-24.0, 24.0);
            self.now[k] = db;
            let g = self.g[k].next(db_to_gain(db));
            for c in 0..2 {
                let part = if shape == 0 {
                    let f = &mut self.filter[k][c];
                    let damp = f.k();
                    // (as wide when it takes away as when it adds)
                    f.next(y[c]).bp * damp
                } else {
                    let l = &mut self.low[k][c];
                    *l += (y[c] - *l) * self.k[k];
                    if shape == 1 { *l } else { y[c] - *l }
                };
                y[c] += part * (g - 1.0);
            }
        }
        y
    }
    fn end(&mut self, cx: &Cx) {
        for (k, v) in self.now.iter().enumerate() {
            cx.shared.set_meter(k, *v);
        }
    }
}

// ---------------------------------------------------------------- punch compressor

const PUNCH_P: &[ParamDesc] = &[
    lin("Squeeze", 0.0, 100.0, 50.0, "%"),
    lin("Punch", 0.0, 100.0, 60.0, "%"),
    log("Hit length", 1.0, 80.0, 14.0, "ms"),
    log("Swell", 20.0, 1000.0, 160.0, "ms"),
    log("Deaf below", 20.0, 500.0, 60.0, "Hz"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(PUNCH: Punch, PUNCH_P, "karvus.punch", "Punch Compressor", "Mixing", 1, "Lets each hit through untouched, or a little louder, then clamps down and swells back up behind it. Squeeze sets itself to the level of the sound, so there is no threshold to look for. Deaf below keeps a kick from pressing everything else.");

#[derive(Default)]
struct Punch {
    ear: [Biquad; 2],
    fast: EnvFollower,
    mid: EnvFollower,
    slow: EnvFollower,
    set: [f32; 2],
    low: f32,
}

impl Fx for Punch {
    const REST: f32 = 4.0;
    fn reset(&mut self, _sr: f32) {}
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0] / 100.0, p[1] / 100.0];
        self.fast.set(cx.sr, 0.3, 30.0 + p[2]);
        self.mid.set(cx.sr, p[2], p[3]);
        self.slow.set(cx.sr, 500.0, 1200.0);
        self.ear.iter_mut().for_each(|b| b.c = biquad_coeffs(1, p[4], 0.7, 0.0, cx.sr));
        self.low = 0.0;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [squeeze, punch] = self.set;
        let loud = self.ear[0].next(x[0]).abs().max(self.ear[1].next(x[1]).abs());
        let (fast, mid) = (self.fast.next(loud) + 1e-6, self.mid.next(loud) + 1e-6);
        let usual = self.slow.next(loud) + 1e-5;
        // held down towards what is usual, once it has gone on for the length of a hit
        let over = gain_to_db(mid / usual).clamp(-24.0, 30.0);
        let down = -over * (0.75 * squeeze);
        let hit = gain_to_db(fast / mid).clamp(0.0, 12.0) * punch * 0.5;
        let db = down.min(9.0) + hit;
        self.low = self.low.min(db);
        x.map(|v| v * db_to_gain(db))
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.peak_meter(0, -self.low);
    }
}

// ---------------------------------------------------------------- drum bus

const DRUM_P: &[ParamDesc] = &[
    lin("Drive", 0.0, 100.0, 20.0, "%"),
    lin("Crunch", 0.0, 100.0, 10.0, "%"),
    lin("Boom", 0.0, 100.0, 0.0, "%"),
    log("Boom tune", 30.0, 120.0, 52.0, "Hz"),
    log("Boom length", 50.0, 2000.0, 350.0, "ms"),
    lin("Hits", -100.0, 100.0, 15.0, "%"),
    lin("Tails", -100.0, 100.0, 0.0, "%"),
    lin("Glue", 0.0, 100.0, 20.0, "%"),
    log("Damp", 1000.0, 20_000.0, 20_000.0, "Hz"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(DRUM: Drum, DRUM_P, "karvus.drumbus", "Drum Bus", "Mixing", 0, "Everything a drum group needs in one place. Drive is for all of it, Crunch only for the upper half; Boom rings a tuned low note with every kick. Hits and Tails make the starts and the rest of each sound louder or quieter, Glue presses them together.");

#[derive(Default)]
struct Drum {
    split: [Split; 2],
    dry: [Split; 2],
    kick: [Biquad; 2],
    ring: Svf,
    env: [EnvFollower; 3],
    glue: EnvFollower,
    damp: [Biquad; 2],
    set: [f32; 6],
}

impl Fx for Drum {
    const REST: f32 = 4.0;
    fn reset(&mut self, sr: f32) {
        self.env[0].set(sr, 0.5, 25.0);
        self.env[1].set(sr, 18.0, 60.0);
        self.env[2].set(sr, 2.0, 400.0);
        self.glue.set(sr, 12.0, 130.0);
        self.kick.iter_mut().for_each(|b| b.c = biquad_coeffs(0, 110.0, 0.7, 0.0, sr));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        for c in 0..2 {
            self.split[c].set(&[700.0], cx.sr);
            self.dry[c].set(&[700.0], cx.sr);
            self.damp[c].c = if p[8] < 19_900.0 { biquad_coeffs(0, p[8].min(cx.sr * 0.45), 0.6, 0.0, cx.sr) } else { crate::dsp::rt::BYPASS };
        }
        // (rings 60 dB down in the length asked for)
        let q = p[3] * p[4] * 0.001 * std::f32::consts::PI / 6.9;
        self.ring.set(p[3], (2.0 - (1.0 / q.max(0.5))) / 1.98, cx.sr);
        self.set = [p[0], p[1], p[2], p[5], p[6], p[7]].map(|v| v / 100.0);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [drive, crunch, boom, hits, tails, glue] = self.set;
        let loud = x[0].abs().max(x[1].abs());
        let e = [0, 1, 2].map(|k| self.env[k].next(loud) + 1e-5);
        let hit = gain_to_db(e[0] / e[1]).clamp(0.0, 12.0) * hits;
        let tail = gain_to_db(e[2] / e[0]).clamp(0.0, 14.0) * tails;
        let pressed = self.glue.next(loud);
        let down = squeeze(gain_to_db(pressed), -24.0, 1.0 + 5.0 * glue, 10.0) + 6.0 * glue;
        let g = db_to_gain(hit + tail + down);
        let low = self.kick[0].next(x[0]) + self.kick[1].next(x[1]);
        // (only the ringing: the hit itself is there already)
        let ring = saturate(self.ring.next(low * 0.5).bp * 0.35 * boom * boom) * 1.2;
        let d = 1.0 + 7.0 * drive * drive;
        let c2 = 1.0 + 20.0 * crunch * crunch;
        [0, 1].map(|c| {
            let [lo, hi, ..] = self.split[c].next(x[c] * g);
            let hi = if crunch > 0.0 { hi + (saturate(hi * c2) / c2.powf(0.65) - hi) * (0.4 + 0.6 * crunch) } else { hi };
            let v = lo + hi;
            let v = if drive > 0.0 { saturate(v * d) / d.powf(0.7) } else { v };
            self.damp[c].next(v + ring)
        })
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum())
    }
}

// ---------------------------------------------------------------- pumper

pub const PUMPER_ID: &str = "karvus.pumper";
const PUMP_P: &[ParamDesc] = &[
    choice("Pump on", &["Every beat", "Notes"], 0.0),
    choice("Length", SYNC_CHOICES, 4.0),
    log("Free length", 30.0, 4000.0, 500.0, "ms"),
    lin("Depth", 0.0, 100.0, 80.0, "%"),
    lin("Hold", 0.0, 90.0, 8.0, "%"),
    lin("Curve", -100.0, 100.0, 20.0, "%"),
    log("Way down", 0.5, 50.0, 4.0, "ms"),
    log("Only below", 60.0, 20_000.0, 20_000.0, "Hz"),
    lin("Shift", -50.0, 50.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
effect!(PUMP: Pump, PUMP_P, "karvus.pumper", "Pumper", "Mixing", 1, "The breathing of a mix ducked by the kick, without a kick or a sidechain: the level drops on every beat and comes back up along a curve. Or it drops on each note of a track (its own, or the one chosen in Notes from). Only below ducks just the lows.");

#[derive(Default)]
struct Pump {
    clock: Lfo,
    since: f64,
    split: [Split; 2],
    dry: [Split; 2],
    cut: bool,
    g: f32,
    down: f32,
    up: f32,
    len: f32,
    set: [f32; 4],
    least: f32,
}

impl Fx for Pump {
    fn reset(&mut self, sr: f32) {
        (self.g, self.since) = (1.0, 1e12);
        self.up = 1.0 - ms_coef(sr, 1.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.len = sync_samples(p[1] as usize, p[2], cx.transport, cx.sr);
        self.set = [p[3] / 100.0, p[4] / 100.0, 2f32.powf(p[5] / 40.0), p[8] / 100.0];
        self.down = 1.0 - ms_coef(cx.sr, p[6] * 0.4);
        self.cut = p[7] < 19_900.0;
        for c in 0..2 {
            self.split[c].set(&[p[7].min(19_000.0)], cx.sr);
            self.dry[c].set(&[p[7].min(19_000.0)], cx.sr);
        }
        self.least = 1.0;
    }
    fn note(&mut self, e: &MidiEvent) {
        if e.is_note_on() {
            self.since = 0.0;
        }
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [depth, hold, bend, shift] = self.set;
        let t = if cx.p[0] < 0.5 {
            let ph = self.clock.advance(1000.0 / cx.p[2], cx.p[1] as usize, cx.transport, i, cx.sr) as f32;
            (self.clock_frac(ph) - shift).rem_euclid(1.0)
        } else {
            self.since += 1.0;
            (self.since / self.len as f64).min(1.0) as f32
        };
        let back = ((t - hold) / (1.0 - hold)).clamp(0.0, 1.0);
        let to = 1.0 - depth * (1.0 - back.powf(bend));
        self.g += (to - self.g) * if to < self.g { self.down } else { self.up };
        self.least = self.least.min(self.g);
        [0, 1].map(|c| {
            if self.cut {
                let [lo, hi, ..] = self.split[c].next(x[c]);
                lo * self.g + hi
            } else {
                x[c] * self.g
            }
        })
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        if self.cut { [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum()) } else { x }
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.g);
    }
}

impl Pump {
    fn clock_frac(&self, ph: f32) -> f32 {
        ph - ph.floor()
    }
}

// ---------------------------------------------------------------- curve shaper

pub const POINTS: usize = 16;
/// Where the drawn points begin in the table.
pub const POINTS_FROM: usize = 10;
macro_rules! points {
    ($($n:literal, $v:literal;)*) => {
        &[
            choice("Length", SYNC_CHOICES, 6.0),
            log("Free rate", 0.05, 20.0, 1.0, "Hz"),
            lin("Smooth", 0.0, 100.0, 60.0, "%"),
            lin("Volume", -100.0, 100.0, 100.0, "%"),
            lin("Low-pass", -100.0, 100.0, 0.0, "%"),
            lin("Pan", -100.0, 100.0, 0.0, "%"),
            lin("Drive", -100.0, 100.0, 0.0, "%"),
            lin("Width", -100.0, 100.0, 0.0, "%"),
            lin("Mix", 0.0, 100.0, 100.0, "%"),
            lin("Output", -24.0, 24.0, 0.0, "dB"),
            $(lin(concat!("Point ", $n), 0.0, 100.0, $v, "%"),)*
        ]
    };
}
const CURVE_P: &[ParamDesc] = points!["1", 100.0; "2", 70.0; "3", 40.0; "4", 10.0; "5", 100.0; "6", 70.0; "7", 40.0; "8", 10.0; "9", 100.0; "10", 70.0; "11", 40.0; "12", 10.0; "13", 100.0; "14", 40.0; "15", 100.0; "16", 40.0;];
effect!(CURVE: Curve, CURVE_P, "karvus.curveshaper", "Curve Shaper", "Modulation", 1, "Draw a curve over a sixteenth to four bars, and it moves the volume, a low-pass, the pan, a drive and the width at once, each as far as its knob says (below 0: turned over). Smooth 0 makes steps of it.");

#[derive(Default)]
struct Curve {
    clock: Lfo,
    pts: [f32; POINTS],
    set: [f32; 6],
    now: Smoother,
    filter: [[Svf; 2]; 2],
    tick: usize,
    v: f32,
}

impl Fx for Curve {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.now.reset(sr, 1.5);
        self.tick = 0;
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[2], p[3], p[4], p[5], p[6], p[7]].map(|v| v / 100.0);
        for (a, b) in self.pts.iter_mut().zip(&p[POINTS_FROM..]) {
            *a = b / 100.0;
        }
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [smooth, volume, low, pan, drive, width] = self.set;
        let ph = self.clock.advance(cx.p[1], cx.p[0] as usize, cx.transport, i, cx.sr);
        let at = (ph - ph.floor()) as f32 * POINTS as f32;
        let k = at as usize % POINTS;
        // a step that starts to move later, or at once
        let t = at - at.floor();
        let t = ((t - (1.0 - smooth)) / smooth.max(1e-3)).clamp(0.0, 1.0);
        let v = self.now.next(self.pts[k] + (self.pts[(k + 1) % POINTS] - self.pts[k]) * crate::dsp::rt::tank::rise(t));
        self.v = v;
        // each knob: how far it goes away from "nothing"
        let turn = |amount: f32| if amount >= 0.0 { amount * (1.0 - v) } else { -amount * v };
        let mut y = x;
        if low != 0.0 {
            if self.tick % 8 == 0 {
                let hz = 20_000.0 * (120.0f32 / 20_000.0).powf(turn(low));
                self.filter.iter_mut().flatten().for_each(|f| f.set(hz, 0.45, cx.sr));
            }
            self.tick = (self.tick + 1) % 8;
            y = [0, 1].map(|c| {
                let a = self.filter[c][0].next(y[c]).lp;
                self.filter[c][1].next(a).lp
            });
        }
        if drive != 0.0 {
            let d = 1.0 + 15.0 * turn(drive).powi(2);
            y = y.map(|v| saturate(v * d) / d.powf(0.6));
        }
        if width != 0.0 {
            let w = 1.0 - turn(width);
            let (m, s) = (0.5 * (y[0] + y[1]), 0.5 * (y[0] - y[1]) * w);
            y = [m + s, m - s];
        }
        if pan != 0.0 {
            let p = pan * (2.0 * v - 1.0);
            y = [y[0] * (1.0 - p.max(0.0)), y[1] * (1.0 + p.min(0.0))];
        }
        let g = 1.0 - turn(volume);
        y.map(|v| v * g)
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.v);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_with, rms, sine, tone_level};
    use crate::plugins::MidiEvent;

    const SR: u32 = 48_000;

    fn two(a: f32, la: f32, b: f32, lb: f32) -> crate::audio::AudioBuf {
        let mut x = sine(a, 2.0, la, SR);
        let y = sine(b, 2.0, lb, SR);
        x.channels.iter_mut().zip(&y.channels).for_each(|(x, y)| x.iter_mut().zip(y).for_each(|(x, y)| *x += y));
        x
    }

    #[test]
    fn bands_are_pressed_apart() {
        let x = two(60.0, 0.5, 2000.0, 0.01);
        let y = render("karvus.multiband", &[], &x);
        let c = |y: &crate::audio::AudioBuf, hz: f32| tone_level(&y.channels[0][48_000..], hz, SR);
        // -6 dB against a threshold of -26 at 3:1: about 13 dB down; the quiet tone stays
        let down = 20.0 * (c(&y, 60.0) / 0.5).log10();
        assert!((-15.0..-10.0).contains(&down), "{down}");
        assert!((c(&y, 2000.0) / 0.01 - 1.0).abs() < 0.1);
        let y = render("karvus.multiband", &[("Band 3 lift", 100.0)], &x);
        assert!(c(&y, 2000.0) > 0.01, "{}", c(&y, 2000.0));
        let y = render("karvus.multiband", &[("Band 1 solo", 1.0)], &x);
        assert!(c(&y, 2000.0) < 1e-4 && c(&y, 60.0) > 0.05);
    }

    #[test]
    fn bands_move_when_loud() {
        let g = |amp: f32, set: &[(&str, f32)]| 20.0 * (tone_level(&render("karvus.dyneq", set, &sine(900.0, 1.0, amp, SR)).channels[0], 900.0, SR) / amp).log10();
        let set = [("Band 3 when loud", -12.0), ("Band 3 threshold", -30.0)];
        assert!(g(0.01, &set).abs() < 0.3, "{}", g(0.01, &set));
        assert!((g(0.5, &set) + 12.0).abs() < 1.0, "{}", g(0.5, &set));
        assert!((g(0.5, &[("Band 3 gain", 6.0)]) - 6.0).abs() < 0.3);
        // shelves reach the ends
        let low = render("karvus.dyneq", &[("Band 1 gain", 12.0)], &sine(30.0, 1.0, 0.1, SR));
        assert!(tone_level(&low.channels[0], 30.0, SR) > 0.3);
    }

    /// Hits of 200 Hz that fade, four a second.
    fn hits() -> crate::audio::AudioBuf {
        let mut x = sine(200.0, 3.0, 0.6, SR);
        x.channels.iter_mut().for_each(|c| c.iter_mut().enumerate().for_each(|(i, v)| *v *= (-((i % 12_000) as f32) / 2500.0).exp()));
        x
    }

    #[test]
    fn hits_stand_out() {
        let shape = |id: &str, set: &[(&str, f32)]| {
            let y = render(id, set, &hits());
            let c = &y.channels[0][96_000..];
            (rms(&c[..500]), rms(&c[1500..3000]), rms(&c[8000..11_000]))
        };
        let plain = shape("karvus.punch", &[("Mix", 0.0)]);
        let punched = shape("karvus.punch", &[("Squeeze", 100.0), ("Swell", 40.0)]);
        // the hit louder, what follows it pressed, the rest swelling back up
        let by = (punched.0 / plain.0, punched.1 / plain.1, punched.2 / plain.2);
        assert!(by.0 > 1.0 && by.1 < by.0 * 0.8 && by.2 > by.1 * 1.3, "{by:?}");
        let bus = |h: f32, t: f32| shape("karvus.drumbus", &[("Hits", h), ("Tails", t), ("Drive", 0.0), ("Crunch", 0.0), ("Glue", 0.0)]);
        assert!(bus(100.0, 0.0).0 > bus(0.0, 0.0).0 * 1.2 && bus(0.0, -100.0).2 < bus(0.0, 0.0).2 * 0.7);
        let boom = render("karvus.drumbus", &[("Boom", 100.0)], &hits());
        assert!(tone_level(&boom.channels[0], 52.0, SR) > 2.0 * tone_level(&hits().channels[0], 52.0, SR));
    }

    #[test]
    fn it_pumps() {
        let x = sine(500.0, 2.0, 0.5, SR);
        let y = render("karvus.pumper", &[], &x);
        // (a beat is 24000 samples)
        let at = |y: &crate::audio::AudioBuf, k: usize| rms(&y.channels[0][k..k + 960]);
        assert!(at(&y, 24_000 + 1200) < at(&y, 47_000) * 0.4, "{} {}", at(&y, 25_200), at(&y, 47_000));
        let y = render_with("karvus.pumper", &[("Pump on", 1.0)], &x, &[MidiEvent::note_on(30_000, 60, 100)]);
        assert!((at(&y, 20_000) / 0.3535 - 1.0).abs() < 0.02 && at(&y, 31_000) < 0.15);
        let low = render("karvus.pumper", &[("Only below", 100.0)], &x);
        assert!((at(&low, 25_200) / 0.3535 - 1.0).abs() < 0.05);
    }

    #[test]
    fn a_drawn_curve_is_followed() {
        let x = sine(500.0, 4.0, 0.5, SR);
        let y = render("karvus.curveshaper", &[("Smooth", 0.0)], &x);
        // a bar is 96000 samples: each point 6000
        for (k, want) in [(0, 1.0), (1, 0.7), (2, 0.4), (3, 0.1)] {
            let g = rms(&y.channels[0][96_000 + k * 6000 + 1500..96_000 + k * 6000 + 5500]) / 0.3535;
            assert!((g - want).abs() < 0.03, "{k}: {g}");
        }
        let y = render("karvus.curveshaper", &[("Volume", 0.0), ("Pan", 100.0), ("Smooth", 0.0)], &x);
        let part = |c: usize, k: usize| rms(&y.channels[c][96_000 + k * 6000 + 1500..96_000 + k * 6000 + 5500]);
        assert!(part(0, 0) < 0.02 && part(1, 0) > 0.3 && part(0, 3) > 0.3 && part(1, 3) < 0.1);
    }
}
