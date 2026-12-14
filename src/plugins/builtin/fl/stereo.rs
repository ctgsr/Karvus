// SPDX-License-Identifier: AGPL-3.0-or-later
//! Splay and Strike: engines compatible with FL Studio's Fruity Stereo Enhancer and Transient
//! Processor. Ported from LYNX SHARE (src/core/StereoFx.cpp, AGPL-3.0-or-later, © the LYNX
//! SHARE authors), exact clean-room rebuilds (FL runs them with denormals flushed to zero; Rust
//! keeps them, which only matters at levels below 1e-38).

use super::{i32_at, ENGINE_BLOCK};
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const TINY: f32 = 5.960_464_5e-8;

/// A per-block linear ramp of a gain toward its target, slope limited per sample.
#[derive(Clone, Copy, Default)]
struct Ramp {
    current: f32,
    target: f32,
}

impl Ramp {
    fn next(&mut self, n: usize, max_slope: f32) -> (f32, f32) {
        let start = self.current;
        let mut inc = self.target - start;
        if inc.to_bits() == 0 {
            return (start, inc);
        }
        self.current = self.target;
        inc /= n as f32;
        if inc.abs() > max_slope {
            inc = max_slope.copysign(inc);
            self.current = start + inc * n as f32;
            if self.current.abs() < TINY {
                self.current = 0.0;
                inc = -start / n as f32;
            }
        }
        (start, inc)
    }
}

/// The delay knob law: time in units of 10 µs, (1001^x - 1)·50 (0..500 ms).
fn delay_units(x: f64) -> f32 {
    let xf = x as f32;
    ((((xf as f64 * 1001f64.ln()).exp() - 1.0) as f32) as f64 * 50.0) as f32
}

// ------------------------------------------------------------------------------ Splay (Stereo Enhancer)

/// Pan, volume and separation as a 2×2 matrix, and a delay on one channel before or after it.
#[derive(Default)]
struct MatrixCore {
    max_slope: f32,
    rate_scale: f32,
    gains: [Ramp; 4], // L<-L, R<-R, L<-R, R<-L
    ring: Vec<f32>,
    ring_pos: usize,
    delay_right: bool,
    post: bool,
}

impl MatrixCore {
    fn prepare(&mut self, sr: f64) {
        let rate = sr.round().max(1.0);
        self.max_slope = ((44100.0 / rate) * 0.001) as f32;
        self.rate_scale = (rate / 100000.0) as f32;
        // the longest delay (0.5 s), so a delay change never allocates on the audio thread
        self.ring = Vec::with_capacity((50000.0 * self.rate_scale as f64).round() as usize + 2);
        for g in self.gains.iter_mut() {
            g.current = 0.0; // the plugin fades its matrix in when it is created
        }
    }
    fn set_delay(&mut self, units: f32, right: bool) {
        let samples = ((units * self.rate_scale) as f64).round().max(0.0) as usize;
        self.ring.clear();
        self.ring.resize(samples.min(self.ring.capacity()), 0.0);
        self.ring_pos = 0;
        self.delay_right = right;
    }
    fn effects(&mut self, x: &mut [f32], n: usize) {
        if self.ring.is_empty() {
            return;
        }
        let c = if self.delay_right { 1 } else { 0 };
        let len = self.ring.len();
        for i in 0..n {
            std::mem::swap(&mut x[2 * i + c], &mut self.ring[self.ring_pos]);
            self.ring_pos += 1;
            if self.ring_pos >= len {
                self.ring_pos = 0;
            }
        }
    }
    fn matrix(&mut self, x: &mut [f32], n: usize) {
        let mut c = [0.0f32; 4];
        let mut inc = [0.0f32; 4];
        let mut ramping = false;
        for k in 0..4 {
            (c[k], inc[k]) = self.gains[k].next(n, self.max_slope);
            ramping |= inc[k] != 0.0;
        }
        if !ramping && c[2] == 0.0 && c[3] == 0.0 {
            for i in 0..n {
                x[2 * i] *= c[0];
                x[2 * i + 1] *= c[1];
            }
            return;
        }
        for i in 0..n {
            let (l, r) = (x[2 * i], x[2 * i + 1]);
            x[2 * i] = l * c[0] + r * c[2];
            x[2 * i + 1] = r * c[1] + l * c[3];
            if ramping {
                for k in 0..4 {
                    c[k] += inc[k];
                }
            }
        }
    }
    fn block(&mut self, x: &mut [f32], n: usize) {
        if !self.post {
            self.effects(x, n);
        }
        self.matrix(x, n);
        if self.post {
            self.effects(x, n);
        }
    }
}

fn enhancer_volume(raw: i32) -> f32 {
    let x = raw as f32 * 0.00390625;
    if x == 1.0 {
        return 1.0;
    }
    ((((x * 2.397_895_34_f32) as f64).exp() - 1.0) * 0.1f32 as f64) as f32
}

fn enhancer_delay_units(raw: i32) -> f32 {
    delay_units(raw.abs() as f64 * 0.001953125)
}

const SPLAY_P: &[ParamDesc] = &[
    text("Pan", -128.0, 128.0, 0.0, |v| super::pan_text(v, 128.0)),
    text("Volume", 0.0, 320.0, 256.0, |v| super::db_text(enhancer_volume(v as i32))),
    text("Separation", -96.0, 96.0, 0.0, |v| format!("{}%", v as i32 * 100 / 96)),
    text("Delay", -512.0, 512.0, 0.0, |v| {
        if v == 0.0 {
            "off".into()
        } else {
            format!("{} {:.1} ms", if v > 0.0 { "R" } else { "L" }, enhancer_delay_units(v as i32) / 100.0)
        }
    }),
    choice("Delay order", &["Before the mix", "After the mix"], 1.0),
    choice("Invert", &["None", "Left", "Right"], 0.0),
];

pub static SPLAY: Desc = Desc {
    id: "karvus.splay",
    name: "Splay",
    category: "Mixing",
    instrument: false,
    help: "Stereo width (positive separation narrows toward mono, negative widens), pan, volume, a short delay on one side for a wider image, and phase inversion. Also plays the matching effect of imported .flp projects.",
    params: SPLAY_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Splay::default()),
};

/// FL's saved state: six i32 in control order, no version.
pub fn enhancer_params(d: &[u8]) -> Option<Vec<f32>> {
    const LO: [i32; 6] = [-128, 0, -96, -512, 0, 0];
    const HI: [i32; 6] = [128, 320, 96, 512, 1, 2];
    (0..6).map(|i| i32_at(d, 4 * i).map(|v| (if i == 4 { (v > 0) as i32 } else { v }).clamp(LO[i], HI[i]) as f32)).collect()
}

#[derive(Default)]
struct Splay {
    core: MatrixCore,
    st: Option<[i32; 6]>,
    buf: Vec<f32>,
}

impl Splay {
    fn apply(&mut self, s: [i32; 6]) {
        let all = self.st.is_none();
        if all || self.st.map(|o| o[3]) != Some(s[3]) {
            self.core.set_delay(enhancer_delay_units(s[3]), s[3] > 0);
        }
        self.st = Some(s);
        self.core.post = s[4] > 0;
        let pan = s[0] as f32 * 0.0078125;
        let sep = s[2] as f32 * 0.0078125;
        let a = enhancer_volume(s[1]) * (1.0 - sep * 0.5);
        let mut c = [a, a, a * sep, a * sep];
        if pan < 0.0 {
            let f = pan + 1.0;
            c[1] *= f;
            c[3] *= f;
        } else {
            let f = 1.0 - pan;
            c[0] *= f;
            c[2] *= f;
        }
        if s[5] == 1 {
            c[0] = -c[0];
            c[2] = -c[2];
        } else if s[5] == 2 {
            c[1] = -c[1];
            c[3] = -c[3];
        }
        for k in 0..4 {
            self.core.gains[k].target = c[k];
        }
    }
}

impl Dsp for Splay {
    fn reset(&mut self, sr: f32) {
        self.core.prepare(sr as f64);
        self.buf = vec![0.0; 2 * ENGINE_BLOCK];
        if let Some(s) = self.st.take() {
            self.apply(s);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [l, r] = output;
        if self.buf.is_empty() {
            l.copy_from_slice(&input[0][..l.len()]);
            r.copy_from_slice(&input[1][..r.len()]);
            return;
        }
        let mut s = [0i32; 6];
        for (i, v) in s.iter_mut().enumerate() {
            *v = cx.p[i].round() as i32;
        }
        if self.st != Some(s) {
            self.apply(s);
        }
        let mut off = 0;
        while off < l.len() {
            let m = (l.len() - off).min(ENGINE_BLOCK);
            for i in 0..m {
                self.buf[2 * i] = input[0][off + i];
                self.buf[2 * i + 1] = input[1][off + i];
            }
            self.core.block(&mut self.buf, m);
            for i in 0..m {
                l[off + i] = self.buf[2 * i];
                r[off + i] = self.buf[2 * i + 1];
            }
            off += m;
        }
    }
}

// ------------------------------------------------------------------------------ Strike (Transient Processor)

const TP_MAX: [i32; 9] = [160, 160, 160, 160, 2, 2, 160, 160, 1];

fn tp_x(v: f32, i: usize) -> f64 {
    ((v as f64 / TP_MAX[i] as f64) as f32) as f64
}

const STRIKE_P: &[ParamDesc] = &[
    text("Attack", 0.0, 160.0, 80.0, |v| format!("{:.1}%", tp_x(v, 0) * 200.0 - 100.0)),
    text("Drive", 0.0, 160.0, 0.0, |v| format!("{:.1}%", tp_x(v, 1) * 100.0)),
    text("Release", 0.0, 160.0, 80.0, |v| format!("{:.1}%", tp_x(v, 2) * 200.0 - 100.0)),
    text("Gain", 0.0, 160.0, 80.0, |v| format!("{:+.1} dB", (tp_x(v, 3) - 0.5) * 18.0)),
    choice("Attack shape", &["Sharp", "Mid", "Slow"], 1.0),
    choice("Release shape", &["Sharp", "Mid", "Slow"], 1.0),
    text("Split", 0.0, 160.0, 80.0, |v| {
        let x = tp_x(v, 6);
        format!("{:.0} Hz", x * x * 995.0 + 5.0)
    }),
    text("Split balance", 0.0, 160.0, 80.0, |v| {
        let x = tp_x(v, 7);
        format!("{}% dry / {}% wet", ((2.0 * (1.0 - x)).min(1.0) * 100.0) as i32, ((2.0 * x).min(1.0) * 100.0) as i32)
    }),
    toggle("On", true),
];

pub static STRIKE: Desc = Desc {
    id: "karvus.strike",
    name: "Strike",
    category: "Mixing",
    instrument: false,
    help: "Transient shaper: boosts or softens attacks and sustains above a split frequency, with drive and three detector shapes. Also plays the matching effect of imported .flp projects.",
    params: STRIKE_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Strike::default()),
};

/// FL's saved state: i32 version (< 2), then nine i32 in control order.
pub fn transient_params(d: &[u8]) -> Option<Vec<f32>> {
    if d.len() < 40 || i32_at(d, 0)? >= 2 {
        return None;
    }
    (0..9).map(|i| i32_at(d, 4 + 4 * i).map(|v| v.clamp(0, TP_MAX[i]) as f32)).collect()
}

#[derive(Clone, Copy)]
struct Pending {
    index: usize,
    target: f32,
}

/// The transient engine: a one-pole split, a detector driving a gain on the high band, a soft
/// saturator, in single precision; parameters glide every 8 samples.
#[derive(Clone, Copy)]
struct TransientEngine {
    queue: [Pending; 30],
    queued: usize,
    counter: i32,
    shown: [f32; 8],
    actual: [f32; 8],
    k: f32,
    inv: f32,
    fs: f32,
    lp: [f32; 3],
    hp: [f32; 3],
    lx1: [f32; 2],
    ly1: [f32; 2],
    hx1: [f32; 2],
    hy1: [f32; 2],
    gain: f32,
    g1: f32,
    g2: f32,
    drive: f32,
    drive_target: f32,
    attack_amt: f32,
    attack_target: f32,
    release_amt: f32,
    release_target: f32,
    out_scale: f32,
    out_scale_target: f32,
    out_unit: f32,
    attack_shape: f32,
    release_shape: f32,
    decay: f32,
    env_attack: f32,
    rel_base: f32,
    rel_range: f32,
    hold_decay: f32,
    peak_decay: f32,
    pk: f32,
    env: f32,
    hold: f32,
    slow: f32,
    peak: f32,
}

impl TransientEngine {
    fn new() -> Self {
        let mut e = Self {
            queue: [Pending { index: 0, target: 0.0 }; 30],
            queued: 0,
            counter: 0,
            shown: [0.5; 8],
            actual: [0.0; 8],
            k: 1e-5,
            inv: 0.0,
            fs: 44100.0,
            lp: [0.0; 3],
            hp: [0.0; 3],
            lx1: [0.0; 2],
            ly1: [0.0; 2],
            hx1: [0.0; 2],
            hy1: [0.0; 2],
            gain: 1.0,
            g1: 1.0,
            g2: 1.0,
            drive: 0.01,
            drive_target: 0.1,
            attack_amt: 0.0,
            attack_target: 0.0,
            release_amt: 0.0,
            release_target: 0.0,
            out_scale: 1.0,
            out_scale_target: 1.0,
            out_unit: 1.0,
            attack_shape: 1.0,
            release_shape: 1.0,
            decay: 0.0,
            env_attack: 0.0,
            rel_base: 0.0,
            rel_range: 0.0,
            hold_decay: 0.0,
            peak_decay: 0.0,
            pk: 0.0,
            env: 0.0,
            hold: 0.0,
            slow: 0.0,
            peak: 0.0,
        };
        e.detector_coefficients(44100.0);
        for i in 0..8 {
            e.apply(i, 0.5);
        }
        e
    }

    fn set_parameter(&mut self, i: usize, x: f32) {
        if i == 4 || i == 5 {
            self.apply(i, x);
        } else if i < 8 {
            if let Some(q) = self.queue[..self.queued].iter_mut().find(|q| q.index == i) {
                q.target = x;
            } else if self.queued < 30 {
                self.queue[self.queued] = Pending { index: i, target: x };
                self.queued += 1;
            }
        }
        if i < 8 {
            self.shown[i] = x;
        }
    }

    fn apply_all(&mut self) {
        for i in 0..8 {
            self.apply(i, self.shown[i]);
        }
    }

    fn set_sample_rate(&mut self, fs: f32) {
        self.k = 1.0 - 0.1f64.powf(200.0 / fs as f64) as f32;
        self.detector_coefficients(fs);
        self.inv = 1.0 / fs;
        self.actual[6] = self.shown[6];
        self.crossover(self.shown[6]);
    }

    fn detector_coefficients(&mut self, fs: f32) {
        self.fs = fs;
        let d = fs as f64;
        self.decay = 0.1f64.powf(5.0 / d) as f32;
        self.env_attack = 1.0 - 0.1f64.powf(1.0 / (self.attack_shape as f64 * 0.01 * d)) as f32;
        self.rel_range = 0.1f64.powf(1.0 / (self.release_shape as f64 * 0.02 * d)) as f32;
        self.rel_base = 1.0 - self.rel_range;
        self.hold_decay = 0.1f64.powf(1.0 / (self.release_shape as f64 * 0.1 * d)) as f32;
        self.peak_decay = 0.1f64.powf(1.0 / (fs * 4.0) as f64) as f32;
    }

    fn crossover(&mut self, v: f32) {
        let w = v * v * self.inv * 3125.884_8 + self.inv * 15.707_963_943_481_445;
        let t = (w as f64).tan() as f32;
        let d = 1.0 / (t + 1.0);
        self.hp = [d, -d, -((t - 1.0) * d)];
        self.lp = [d * t, d * t, -((t - 1.0) * d)];
    }

    fn apply(&mut self, i: usize, x: f32) {
        self.actual[i] = x;
        match i {
            0 | 2 => {
                let u = ((x - 0.5) + x) - 0.5;
                let mut q = u * u;
                if !(u >= 0.0) {
                    q = -q;
                }
                if i == 0 {
                    self.attack_target = if q >= 0.0 { 0.400_000_006 } else { 0.600_000_024 } * q;
                } else {
                    self.release_target = if q >= 0.0 { q * 0.600_000_024 } else { q };
                }
            }
            1 => {
                self.drive_target = if x < 0.100_000_001_5 { x * 9.0 + 0.100_000_001_5 } else { 15f64.powf(((x - 0.100_000_001_5) * 1.111_111_04) as f64) as f32 };
            }
            3 => self.gain = 10f64.powf(((x - 0.5) * 0.900_000_036) as f64) as f32,
            4 | 5 => {
                let shape = if (x as f64) < 0.333 {
                    0.5
                } else if (x as f64) < 0.666 {
                    1.0
                } else {
                    2.0
                };
                if i == 4 {
                    self.attack_shape = shape;
                } else {
                    self.release_shape = shape;
                }
                self.detector_coefficients(self.fs);
            }
            6 => self.crossover(x),
            7 => {
                self.g1 = ((1.0 - x) + (1.0 - x)).min(1.0);
                self.g2 = (x + x).min(1.0);
            }
            _ => {}
        }
    }

    fn saturate(v: f32) -> f32 {
        if v < -3.0 {
            -1.0
        } else if v > 3.0 {
            1.0
        } else {
            ((v * v + 27.0) * v) / (v * 9.0 * v + 27.0)
        }
    }

    fn detector(&mut self, a: f32, b: f32) -> (f32, f32) {
        let d_scale = self.out_unit * self.out_scale_target - self.out_scale;
        let d_attack = self.attack_target - self.attack_amt;
        let d_release = self.release_target - self.release_amt;
        let d_drive = self.drive_target - self.drive;
        let m = (b.abs() + a.abs()) * 0.5;
        self.pk = if m > self.pk { m } else { self.pk * self.decay };
        self.env = if m > self.env { (m - self.env) * self.env_attack + self.env } else { self.env * self.decay };
        let mut r = 1.0f32;
        if self.env > 0.0 {
            r = self.pk / self.env;
            if r >= 1.0 {
                if self.attack_amt >= 0.0 {
                    r = if r > 10.0 { 6.599_999_9 } else { r * (0.960_000_04 - r * 0.003_000_000_03 * r) };
                }
            } else {
                r = 1.0;
            }
        }
        self.peak = if m >= self.peak { m } else { self.peak * self.peak_decay };
        self.hold = if m >= self.hold { m } else { self.hold * self.hold_decay };
        let x6 = self.hold - self.slow;
        let mut q = 1.0f32;
        if self.release_amt >= 0.0 && self.hold > 0.0 {
            let h = self.hold + 9.999_999_7e-5;
            q = (h - self.slow) / h;
        }
        q = (q * 3.0).max(0.0).min(1.0);
        self.slow += (q * self.rel_range + self.rel_base) * x6;
        let mut t = 1.0f32;
        if self.slow > 9.999_999_97e-7 {
            t = self.peak / self.slow;
            if t >= 1.0 {
                if self.release_amt >= 0.0 {
                    t = if t > 20.0 { 12.0 } else { t * 0.839_999_97 - (t * t) * (t * 0.000_600_000_03) };
                }
            } else {
                t = 1.0;
            }
        }
        let mut g = (t - 1.0) * self.release_amt + (r - 1.0) * self.attack_amt;
        g = if g >= 0.0 { g + 1.0 } else { 1.0 / (1.0 - g) };
        let oa = Self::saturate(self.drive * (a * g)) / self.drive * self.out_scale;
        let ob = Self::saturate(self.drive * (b * g)) / self.drive * self.out_scale;
        self.out_scale += d_scale;
        self.attack_amt += d_attack;
        self.release_amt += d_release;
        self.drive += d_drive;
        (oa, ob)
    }

    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        for i in 0..l.len() {
            self.counter += 1;
            if self.counter == 8 {
                self.counter = 0;
                let mut j = 0;
                while j < self.queued {
                    let Pending { index, target } = self.queue[j];
                    let cur = self.actual[index];
                    let next = cur + (target - cur) * self.k;
                    if (next - target).abs() < 9.999_999_7e-5 {
                        self.apply(index, target);
                        self.queue.copy_within(j + 1..self.queued, j);
                        self.queued -= 1;
                    } else {
                        self.apply(index, next);
                        j += 1;
                    }
                }
            }
            let (xl, xr) = (l[i], r[i]);
            let (lp, hp) = (self.lp, self.hp);
            let y_r = lp[0] * xr + lp[1] * self.lx1[1] + lp[2] * self.ly1[1];
            let y_l = lp[0] * xl + lp[1] * self.lx1[0] + lp[2] * self.ly1[0];
            self.lx1 = [xl, xr];
            self.ly1 = [y_l, y_r];
            let h_r = hp[0] * xr + hp[1] * self.hx1[1] + hp[2] * self.hy1[1];
            let h_l = hp[1] * self.hx1[0] + hp[0] * xl + hp[2] * self.hy1[0];
            self.hx1 = [xl, xr];
            self.hy1 = [h_l, h_r];
            let (pa, pb) = self.detector(h_l, h_r);
            l[i] = (self.g1 * y_l + self.g2 * pa) * self.gain;
            r[i] = (self.g1 * y_r + self.g2 * pb) * self.gain;
        }
    }
}

struct Strike {
    fs: f64,
    tail: i32,
    quiet: i32,
    fresh: bool,
    st: [i32; 9],
    engine: TransientEngine,
}

impl Default for Strike {
    fn default() -> Self {
        Self { fs: 44100.0, tail: 66238, quiet: 0, fresh: true, st: [80, 0, 80, 80, 1, 1, 80, 80, 1], engine: TransientEngine::new() }
    }
}

fn tp_unit(raw: i32, i: usize) -> f32 {
    (raw as f64 * (1.0 / TP_MAX[i] as f64)).clamp(0.0, 1.0) as f32
}

impl Dsp for Strike {
    fn reset(&mut self, sr: f32) {
        self.fs = if sr > 0.0 { sr as f64 } else { 44100.0 };
        self.tail = (self.fs.round() * 1.5).round() as i32 + 88;
        self.fresh = true;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let mut s = [0i32; 9];
        for (i, v) in s.iter_mut().enumerate() {
            *v = (cx.p[i].round() as i32).clamp(0, TP_MAX[i]);
        }
        if self.fresh {
            self.engine = TransientEngine::new();
            for i in 0..8 {
                self.engine.set_parameter(i, tp_unit(s[i], i));
            }
            self.engine.apply_all();
            self.engine.set_sample_rate(self.fs.round() as f32);
            self.quiet = 0;
            self.fresh = false;
        } else {
            for i in 0..8 {
                if s[i] != self.st[i] {
                    self.engine.set_parameter(i, tp_unit(s[i], i));
                }
            }
        }
        self.st = s;
        let [l, r] = output;
        l.copy_from_slice(&input[0][..l.len()]);
        r.copy_from_slice(&input[1][..r.len()]);
        for (lc, rc) in l.chunks_mut(ENGINE_BLOCK).zip(r.chunks_mut(ENGINE_BLOCK)) {
            let n = lc.len() as i32;
            // after 1.5 s (+88 samples) of input within ±1e-6 the input passes and the engine stops
            let silent = lc.iter().zip(rc.iter()).all(|(a, b)| a.abs() <= 9.999_999_97e-7 && b.abs() <= 9.999_999_97e-7);
            self.quiet = if silent { self.quiet - n } else { self.tail };
            if -n >= self.quiet {
                self.quiet = -0x3fff_ffff;
                continue;
            }
            if self.st[8] == 0 {
                continue;
            }
            self.engine.process(lc, rc);
        }
    }
}
