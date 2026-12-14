// SPDX-License-Identifier: AGPL-3.0-or-later
//! Engines compatible with FL Studio's Fruity Fast Dist, Fruity Flangus and Fruity Flanger.
//! Ported from LYNX SHARE (src/core/FlangusFastDist.cpp, AGPL-3.0-or-later, © the LYNX
//! SHARE authors), exact clean-room rebuilds. LYNX runs some kernels in x87 80-bit floats;
//! here they run in f64 with the same rounding directions (differences near 1e-16).

use super::{copy_in, db_text, i32_at, ENGINE_BLOCK};
use crate::dsp::effects::{choice, text, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;
use std::sync::OnceLock;

/// FL's "L11" level law of a control 0..1 (float steps, the exp in double).
fn level_law(n: f32) -> f32 {
    if n == 1.0 {
        return 1.0;
    }
    ((((n * 2.397_895_34_f32) as f64).exp() - 1.0) * 0.1f32 as f64) as f32
}

fn states(d: &[u8], at: usize, n: usize) -> Option<Vec<f32>> {
    (0..n).map(|i| i32_at(d, at + 4 * i).map(|v| v as f32)).collect()
}

fn pct(v: f32, of: f32) -> String {
    format!("{}%", (100.0 * v / of).round() as i32)
}

// ------------------------------------------------------------------------------ Fast Dist

const FASTDIST_P: &[ParamDesc] = &[
    text("Pre amp", 64.0, 192.0, 128.0, |v| db_text(level_law(v * 0.0078125))),
    text("Threshold", 1.0, 10.0, 10.0, |v| format!("{v}")),
    choice("Type", &["A", "B"], 0.0),
    text("Mix", 0.0, 128.0, 128.0, |v| pct(v, 128.0)),
    text("Post gain", 0.0, 128.0, 128.0, |v| db_text(level_law(v * 0.0078125))),
];

pub static FASTDIST: Desc = Desc {
    id: "karvus.snapclip",
    name: "Snapclip",
    category: "Glitch",
    instrument: false,
    help: "Waveshaping distortion with two curve sets. Also plays the matching effect of imported .flp projects.",
    params: FASTDIST_P,
    meters: 0,
    scope: 0,
    new: || Box::new(FastDist),
};

/// FL's saved state: five i32 in control order.
pub fn fastdist_params(d: &[u8]) -> Option<Vec<f32>> {
    states(d, 0, 5)
}

const N: i64 = 8191;

/// FL's host waveshaper tables: [set][curve - 1][k], k = 0..=8192.
fn curves() -> &'static Vec<[[i16; 8193]; 10]> {
    static C: OnceLock<Vec<[[i16; 8193]; 10]>> = OnceLock::new();
    C.get_or_init(|| {
        let mut t = vec![[[0i16; 8193]; 10]; 2];
        let x10 = 10f64.ln() * 0.05;
        let c20 = 20.0 / 10f64.ln();
        for c in 1..=10 {
            let x8 = (11 - c) as f64 * 0.1;
            let x9 = (c - 1) as f64 * 1.6;
            let pw = (10 - c) as f64 * 0.02 + 0.8;
            for k in 0..8192 {
                let x = k as f64 / 8191.0;
                let mut d = if x != 0.0 { x.ln() * c20 } else { -10000.0 };
                if d >= -25.0 {
                    d = (d + 25.0) * x8 + -25.0;
                }
                if !(-x9 < d) {
                    d += x9;
                }
                t[0][c - 1][k] = ((d * x10).exp() * 32767.0).round_ties_even() as i16;
                let e = if x != 0.0 { x.ln() * c20 } else { -1000.0 };
                let p = if -e > 0.0 { (pw * (-e).ln()).exp() } else { 0.0 };
                t[1][c - 1][k] = ((-p * x10).exp() * 32767.0).round_ties_even() as i16;
            }
            for s in t.iter_mut() {
                s[c - 1][8192] = s[c - 1][8191];
            }
        }
        t
    })
}

/// FL's live kernel: index x·drive·8191 rounded to nearest, odd symmetry, no interpolation.
pub(crate) fn shaper_live(x: &mut [f32], table: &[i16; 8193], dry: f32, wet: f32, drive: f32) {
    let k = drive as f64 * N as f64;
    let w = wet as f64 * 3.0517578125e-05;
    let a = dry as f64;
    for s in x.iter_mut() {
        let xx = *s as f64;
        let v = xx * k;
        let j: i64 = if v.abs() >= 2147483648.0 { -2147483648 } else { v.round_ties_even() as i64 };
        let aj = j.abs().min(N) as usize;
        let t = if j < 0 { -(table[aj] as f64) } else { table[aj] as f64 };
        *s = (xx * a + t * w) as f32;
    }
}

struct FastDist;

impl Dsp for FastDist {
    fn reset(&mut self, _sr: f32) {
        curves(); // builds the tables off the audio thread
    }
    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], mut output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        copy_in(input, &mut output);
        let p = |i: usize| cx.p[i].round() as i32;
        let (pre, thr, ty, mix, post) = (p(0), p(1), p(2), p(3), p(4));
        let pre = level_law(pre as f32 * 0.0078125);
        let post = level_law(post as f32 * 0.0078125);
        let mix = level_law(mix as f32 * 0.0078125);
        let wet = mix * post;
        let dry = ((post - wet) * pre) * post; // post enters the dry path twice, as in FL
        let table = &curves()[ty.clamp(0, 1) as usize][(thr.clamp(1, 10) - 1) as usize];
        for ch in output.iter_mut() {
            shaper_live(ch, table, dry, wet, pre);
        }
    }
}

// ------------------------------------------------------------------------------ Flangus

const FLANGUS_P: &[ParamDesc] = &[
    text("Order", 1.0, 9.0, 4.0, |v| format!("{v}")),
    text("Depth", 0.0, 1024.0, 512.0, |v| format!("{:.1} ms", (11f64.powf(v as f64 / 1024.0) - 1.0) * 109.25 / 44.1)),
    text("Speed", 0.0, 1024.0, 768.0, |v| pct(v, 1024.0)),
    text("Delay", 0.0, 128.0, 8.0, |v| format!("{:.1} ms", (11f64.powf(v as f64 / 128.0) - 1.0) * 441.0 / 44.1)),
    text("Spread", 0.0, 128.0, 128.0, |v| pct(v, 128.0)),
    text("Cross", -128.0, 128.0, -32.0, |v| pct(v, 128.0)),
    text("Dry", -128.0, 128.0, 96.0, signed_gain_text),
    text("Wet", -128.0, 128.0, 96.0, signed_gain_text),
];

fn signed_gain_text(v: f32) -> String {
    let g = control_gain(v as i32);
    format!("{}{}", if g < 0.0 { "-" } else { "" }, db_text(g.abs()))
}

pub static FLANGUS: Desc = Desc {
    id: "karvus.swarm",
    name: "Swarm",
    category: "Modulation",
    instrument: false,
    help: "Multi-voice flanger / chorus. Also plays the matching effect of imported .flp projects.",
    params: FLANGUS_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Flangus::new()),
};

/// FL's saved state: eight i32 in control order.
pub fn flangus_params(d: &[u8]) -> Option<Vec<f32>> {
    states(d, 0, 8)
}

const SPREAD_FACTOR: [f32; 20] = [0.967, 1.039, 1.021, 0.1013, 0.977, 1.033, 0.997, 0.971, 1.061, 0.947, 1.031, 0.1009, 1.063, 0.953, 0.991, 1.049, 0.983, 1.051, 1.019, 1.069];
const MAX_ORDER: usize = 9;
const MAX_VOICES: usize = 2 * MAX_ORDER;
const FLANGUS_DEFAULTS: [i32; 8] = [4, 512, 768, 8, 128, -32, 96, 96];

#[derive(Clone, Copy, Default)]
struct Voice {
    d0: f32,
    gl: f32,
    gr: f32,
    center: f32,
    phase: u32,
    start: u32,
    rate: u32,
    ch: usize,
    s8: f32,
    s9: f32,
    s10: f32,
}

/// The framework's gain ramp: (start, step); the state jumps to the (possibly limited) target.
fn ramp2(state: &mut f32, target: f32, max_step: f32, n: usize) -> (f32, f32) {
    let start = *state;
    let mut step = target - start;
    if step.to_bits() == 0 {
        return (start, step);
    }
    *state = target;
    step /= n as f32;
    if step.abs() > max_step {
        step = max_step.copysign(step);
        *state = start + step * n as f32;
        if state.to_bits() & 0x7fff_ffff < 0x3380_0000 {
            *state = 0.0;
            step = -start / n as f32;
        }
    }
    (start, step)
}

/// Per-frame gains of the framework's SSE ramp: frame pairs step by 2s; frames past the last
/// multiple of 8 continue lane 0 by s.
fn ramp_gains(g: f32, s: f32, out: &mut [f32]) {
    let n = out.len();
    let s2 = s + s;
    let (mut a, mut b) = (g, g + s);
    let m = n / 8 * 8;
    let mut f = 0;
    while f < m {
        out[f] = a;
        out[f + 1] = b;
        a += s2;
        b += s2;
        f += 2;
    }
    for o in out.iter_mut().take(n).skip(m) {
        *o = a;
        a += s;
    }
}

fn control_gain(raw: i32) -> f32 {
    let x = raw as f32 * 0.0078125;
    let g = level_law(x.abs());
    let b = x.to_bits();
    let sign = if b << 1 == 0 {
        0.0
    } else if b >> 31 != 0 {
        -1.0
    } else {
        1.0
    };
    g * sign
}

struct Flangus {
    p: [i32; 8],
    fs: i32,
    block: i32,
    max_step: f32,
    spread: f32,
    last_spread: f32,
    size: i64,
    v: [Voice; MAX_VOICES],
    count: usize,
    dry: f32,
    wet: f32,
    dry_state: f32,
    wet_l: f32,
    wet_r: f32,
    line: Vec<f32>,
    cap: usize,
    w: usize,
    acc: Vec<f32>,
    g1: Vec<f32>,
    g2: Vec<f32>,
    buf: Vec<f32>,
    fresh: bool,
}

impl Flangus {
    fn new() -> Self {
        let mut f = Self {
            p: FLANGUS_DEFAULTS,
            fs: 44100,
            block: ENGINE_BLOCK as i32,
            max_step: 0.001,
            spread: 0.0,
            last_spread: 0.0,
            size: 0,
            v: [Voice::default(); MAX_VOICES],
            count: 0,
            dry: 0.0,
            wet: 0.0,
            dry_state: 0.0,
            wet_l: 0.0,
            wet_r: 0.0,
            line: Vec::new(),
            cap: 0,
            w: 0,
            acc: vec![0.0; 2 * ENGINE_BLOCK],
            g1: vec![0.0; ENGINE_BLOCK],
            g2: vec![0.0; ENGINE_BLOCK],
            buf: vec![0.0; 2 * ENGINE_BLOCK],
            fresh: true,
        };
        f.allocate(44100);
        for i in 0..8 {
            f.set_param(i, FLANGUS_DEFAULTS[i]);
        }
        f
    }

    fn allocate(&mut self, sr: i32) {
        let c = (7300.0 * sr as f64 / 44100.0).ceil() as usize + ENGINE_BLOCK + 64;
        if c > self.cap {
            self.cap = c;
            self.line = vec![0.0; 2 * c];
            self.w = 0;
        }
    }

    fn clear_line(&mut self) {
        self.line.fill(0.0);
        for u in self.v.iter_mut().take(self.count) {
            u.phase = u.start;
        }
    }

    fn setup(&mut self) {
        let p = &self.p;
        let order = p[0].max(1);
        let depth = (p[1] as f64 * (1.0 / 1024.0)) as f32;
        let speed = (p[2] as f64 * (1.0 / 1024.0)) as f32;
        let delay = p[3] as f32 * 0.0078125;
        let cross = p[5] as f32 * 0.0078125;
        self.spread = p[4] as f32 * 0.0078125;
        let (ln11, ln101, ln1001) = (11f64.ln(), 101f64.ln(), 1001f64.ln());
        let dd = ((depth as f64 * ln11).exp() - 1.0) as f32 * (1092.5f32 / 10.0);
        let a = 1.0 - speed;
        let pp = ((a as f64 * ln101).exp() - 1.0) as f32;
        let r = (2147483648.0 / (pp as f64 * 75000.0 + 50000.0)) * 500.0;
        let b = ((delay as f64 * ln11).exp() - 1.0) as f32 * (4410.0f32 / 10.0);
        let wsp = ((self.spread as f64 * ln1001).exp() - 1.0) as f32 / 1000.0;
        let (bw, bw1) = (wsp as f64, (1.0 - wsp) as f64);
        let blend = |x: f64, y: f64| x * bw + y * bw1;

        let cnt = (2 * order as usize).min(MAX_VOICES);
        for i in self.count..cnt {
            self.v[i] = Voice::default();
        }
        self.count = cnt;
        let (mut mx, mut sum) = (0.0f32, 0.0f32);
        let fsr = (44100.0 / self.fs as f64) as f32;
        for i in 0..cnt {
            let u = &mut self.v[i];
            let fi;
            if i < order as usize {
                fi = i as f32;
                u.ch = 0;
                u.start = 0;
            } else {
                fi = (cnt - i - 1) as f32;
                u.ch = 1;
                u.start = 0x8000_0000;
            }
            let k = 1.0 - fi / order as f32;
            let rf = SPREAD_FACTOR[i % 20];
            let rr = blend((rf * rf) as f64, 1.0) as f32;
            u.gl = 1.0;
            u.gr = cross * k;
            if u.ch != 0 {
                std::mem::swap(&mut u.gl, &mut u.gr);
            }
            sum = (sum as f64 + (u.gl as f64).abs() + (u.gr as f64).abs()) as f32;
            u.d0 = dd * k + 10.0;
            let c0 = r / (dd + 10.0) as f64;
            let rate = blend(r * rr as f64 / u.d0 as f64, c0);
            u.center = blend(((b * k) * rr) as f64, b as f64) as f32;
            let q = ((k * wsp) * 2147483648.0f32) / 256.0;
            u.start = u.start.wrapping_add(((q as f64).round_ties_even() as i64 as u32) << 8);
            u.rate = (rate * fsr as f64).round_ties_even() as i64 as u32;
            u.d0 /= fsr;
            let mut d3 = u.center / fsr;
            if !(d3 > 8.0) {
                d3 = 8.0;
            }
            u.center = u.d0 + d3;
            let m = u.center + u.d0;
            if !(mx > m) {
                mx = m;
            }
            let ddd = ((u.d0 * 4.0) as f64).sqrt();
            u.s8 = (ddd / 2147483648.0) as f32;
            u.s9 = ddd as f32;
            u.s10 = (ddd / 2.0) as f32;
        }
        let gsum = (((1.0 - 1.0 / sum) as f64 * ln1001).exp() - 1.0) as f32 / 1000.0;
        let nm = (1.0 - gsum) * 1.0;
        for u in self.v.iter_mut().take(cnt) {
            u.gl *= nm;
            u.gr *= nm;
        }
        let maxd = (mx as f64).round_ties_even() as i64 + 8;
        let sz = (self.block as i64 + maxd.max(1)) * 8;
        let resized = sz != self.size;
        self.size = sz;
        if resized || self.spread != self.last_spread {
            self.clear_line();
            self.last_spread = self.spread;
        }
    }

    fn set_param(&mut self, i: usize, raw: i32) {
        self.p[i] = raw;
        match i {
            0..=5 => self.setup(),
            6 => self.dry = control_gain(raw),
            _ => self.wet = control_gain(raw),
        }
    }

    fn voices(&mut self, n: usize) {
        let cap = self.cap as i64;
        let reach = cap - n as i64 - 2;
        for vi in 0..self.count {
            let u = &mut self.v[vi];
            let (s8, s9, s10, ctr, gl, gr) = (u.s8 as f64, u.s9 as f64, u.s10 as f64, u.center as f64, u.gl as f64, u.gr as f64);
            for i in 0..n {
                let ph = u.phase as i32 as f64;
                u.phase = u.phase.wrapping_add(u.rate);
                let t = (ph * s8).abs() - s10;
                let d = t * (s9 - t.abs()) + ctr;
                let j = (d.trunc() as i64).clamp(0, reach);
                let fr = d - j as f64;
                let mut f0 = self.w as i64 + i as i64 - j;
                if f0 >= cap {
                    f0 -= cap;
                } else if f0 < 0 {
                    f0 += cap;
                }
                let f1 = if f0 > 0 { f0 - 1 } else { cap - 1 };
                let s0 = self.line[2 * f0 as usize + u.ch] as f64;
                let s1 = self.line[2 * f1 as usize + u.ch] as f64;
                let o = s0 + (s1 - s0) * fr;
                if vi == 0 {
                    self.acc[2 * i] = (o * gl) as f32;
                    self.acc[2 * i + 1] = (o * gr) as f32;
                } else {
                    self.acc[2 * i] = (o * gl + self.acc[2 * i] as f64) as f32;
                    self.acc[2 * i + 1] = (o * gr + self.acc[2 * i + 1] as f64) as f32;
                }
            }
        }
    }

    /// One engine call on `self.buf` (interleaved, in place), n <= ENGINE_BLOCK.
    fn render(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        for i in 0..n {
            let f = (self.w + i) % self.cap;
            self.line[2 * f] = self.buf[2 * i];
            self.line[2 * f + 1] = self.buf[2 * i + 1];
        }
        if self.count > 0 {
            self.voices(n);
        } else {
            self.acc[..2 * n].fill(0.0);
        }
        self.w = (self.w + n) % self.cap;

        // dry: the input × a ramped gain
        let (g0, st) = ramp2(&mut self.dry_state, self.dry, self.max_step, n);
        let out = &mut self.buf;
        if st.to_bits() == 0 {
            if g0.to_bits() == 0 {
                out[..2 * n].fill(0.0);
            } else if g0.to_bits() != 0x3f80_0000 {
                for x in out[..2 * n].iter_mut() {
                    *x *= g0;
                }
            }
        } else {
            ramp_gains(g0, st, &mut self.g1[..n]);
            for i in 0..n {
                out[2 * i] *= self.g1[i];
                out[2 * i + 1] *= self.g1[i];
            }
        }
        // wet: the voice sum × ramped gains, added
        let (l0, ls) = ramp2(&mut self.wet_l, self.wet, self.max_step, n);
        let (r0, rs) = ramp2(&mut self.wet_r, self.wet, self.max_step, n);
        if ls.to_bits() == 0 && rs.to_bits() == 0 {
            if l0.to_bits() != 0 || r0.to_bits() != 0 {
                if l0.to_bits() == 0x3f80_0000 && r0.to_bits() == 0x3f80_0000 {
                    for i in 0..2 * n {
                        out[i] += self.acc[i];
                    }
                } else {
                    for i in 0..n {
                        out[2 * i] = self.acc[2 * i] * l0 + out[2 * i];
                        out[2 * i + 1] = self.acc[2 * i + 1] * r0 + out[2 * i + 1];
                    }
                }
            }
        } else {
            ramp_gains(l0, ls, &mut self.g1[..n]);
            ramp_gains(r0, rs, &mut self.g2[..n]);
            for i in 0..n {
                out[2 * i] = self.acc[2 * i] * self.g1[i] + out[2 * i];
                out[2 * i + 1] = self.acc[2 * i + 1] * self.g2[i] + out[2 * i + 1];
            }
        }
    }
}

impl Dsp for Flangus {
    fn reset(&mut self, sr: f32) {
        let sr = (sr.round() as i32).max(1);
        self.allocate(sr);
        self.fs = sr;
        self.max_step = ((44100.0 / sr as f64) * 0.001) as f32;
        self.setup();
        self.fresh = true;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], mut output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        copy_in(input, &mut output);
        // control changes go through FL's ProcessParam in control order
        for i in 0..8 {
            let r = cx.p[i].round() as i32;
            if r != self.p[i] {
                self.set_param(i, r);
            }
        }
        if self.fresh {
            self.dry_state = self.dry;
            self.wet_l = self.wet;
            self.wet_r = self.wet;
            self.clear_line();
            self.fresh = false;
        }
        let [l, r] = output;
        let mut o = 0;
        while o < l.len() {
            let m = (l.len() - o).min(ENGINE_BLOCK);
            for i in 0..m {
                self.buf[2 * i] = l[o + i];
                self.buf[2 * i + 1] = r[o + i];
            }
            self.render(m);
            for i in 0..m {
                l[o + i] = self.buf[2 * i];
                r[o + i] = self.buf[2 * i + 1];
            }
            o += m;
        }
    }
}

// ------------------------------------------------------------------------------ Flanger

const FLANGER_MAX: [i32; 12] = [1024, 5000, 5000, 360, 5000, 1024, 100, 1024, 1024, 5000, 5000, 5000];
const FLANGER_DEFAULTS: [i32; 12] = [0, 2000, 2000, 118, 0, 0, 23, 0, 1024, 3500, 3000, 2500];

/// The plugin's curve of a normalised control: ((k + 1)·v) / (k·v + 1).
fn law(v: f32, k: f32) -> f32 {
    (((k as f64 + 1.0) * v as f64) / ((k * v) as f64 + 1.0)) as f32
}

fn flanger_x(i: usize, v: f32) -> f32 {
    (v as f64 / FLANGER_MAX[i] as f64) as f32
}

const FLANGER_P: &[ParamDesc] = &[
    text("Delay", 0.0, 1024.0, 0.0, |v| format!("{:.2} ms", law(flanger_x(0, v), -0.8) * 20.0)),
    text("Depth", 0.0, 5000.0, 2000.0, |v| format!("{:.2} ms", law(flanger_x(1, v), -0.8) * 20.0)),
    text("Rate", 0.0, 5000.0, 2000.0, |v| format!("{:.3} Hz", law(flanger_x(2, v), -0.9) * 5.0)),
    text("Phase", 0.0, 360.0, 118.0, |v| format!("{v}°")),
    text("Damp", 0.0, 5000.0, 0.0, |v| pct(v, 5000.0)),
    text("Shape", 0.0, 1024.0, 0.0, |v| pct(v, 1024.0)),
    text("Feed", 0.0, 100.0, 23.0, |v| pct(v, 100.0)),
    text("Invert feed", 0.0, 1024.0, 0.0, |v| if v > 512.0 { "on".into() } else { "off".into() }),
    text("Invert wet", 0.0, 1024.0, 1024.0, |v| if v > 512.0 { "on".into() } else { "off".into() }),
    text("Dry", 0.0, 5000.0, 3500.0, |v| pct(v, 5000.0)),
    text("Wet", 0.0, 5000.0, 3000.0, |v| pct(v, 5000.0)),
    text("Cross", 0.0, 5000.0, 2500.0, |v| pct(v, 5000.0)),
];

pub static FLANGER: Desc = Desc {
    id: "karvus.jetstream",
    name: "Jetstream",
    category: "Modulation",
    instrument: false,
    help: "Stereo flanger with feedback and damping. Also plays the matching effect of imported .flp projects.",
    params: FLANGER_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Flanger::new()),
};

/// FL's saved state: i32 version (< 2), then twelve i32 in control order.
pub fn flanger_params(d: &[u8]) -> Option<Vec<f32>> {
    if i32_at(d, 0)? >= 2 {
        return None;
    }
    states(d, 4, 12)
}

struct FlangerTables {
    tri: [i32; 4096],
    sine: [i32; 4096],
    dtri: [i32; 4096],
    dsine: [i32; 4096],
    frac: [f32; 4096],
}

fn flanger_tables() -> &'static FlangerTables {
    static T: OnceLock<Box<FlangerTables>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new(FlangerTables { tri: [0; 4096], sine: [0; 4096], dtri: [0; 4096], dsine: [0; 4096], frac: [0.0; 4096] });
        let mut d = 0.0f64;
        let st = 0.0009765625;
        let mut i = 0;
        while i < 1024 {
            t.tri[i] = (d * 32767.0) as i32;
            i += 1;
            d += st;
        }
        if d > 1.0 {
            d = 2.0 - d;
        }
        while i < 3072 {
            t.tri[i] = (d * 32767.0) as i32;
            i += 1;
            d -= st;
        }
        if d < -1.0 {
            d = -2.0 - d;
        }
        while i < 4096 {
            t.tri[i] = (d * 32767.0) as i32;
            i += 1;
            d += st;
        }
        for i in 0..4096 {
            t.sine[i] = (((i as f64 * 6.283185307) / 4096.0).sin() * 32767.0) as i32;
        }
        for i in 0..4095 {
            t.dtri[i] = t.tri[i + 1] - t.tri[i];
            t.dsine[i] = t.sine[i + 1] - t.sine[i];
        }
        t.dtri[4095] = t.tri[0] - t.tri[4095];
        t.dsine[4095] = t.sine[0] - t.sine[4095];
        for i in 0..4096 {
            t.frac[i] = (i as f64 / 4096.0) as f32;
        }
        t
    })
}

fn wrap32(v: i64) -> i32 {
    v as u64 as u32 as i32
}

struct Flanger {
    raw: [i32; 12],
    v: [f32; 12],
    fs: i32,
    lfo_fs: f32,
    pl: u32,
    pr: u32,
    rate: i32,
    tab: Box<[i32; 4096]>,
    dtab: Box<[i32; 4096]>,
    bl: Vec<f32>,
    br: Vec<f32>,
    mask: u32,
    w: u32,
    size: usize,
    d0: f32,
    d1: f32,
    fb: f32,
    lfo_rate: f32,
    fbl: f32,
    fbr: f32,
    damp: f32,
    dry: f32,
    wet: f32,
    cross: f32,
    c140: i32,
    c144: i32,
}

impl Flanger {
    fn new() -> Self {
        let mut f = Self {
            raw: FLANGER_DEFAULTS,
            v: [0.0; 12],
            fs: 44100,
            lfo_fs: 44100.0,
            pl: 0,
            pr: 0,
            rate: 0,
            tab: Box::new([0; 4096]),
            dtab: Box::new([0; 4096]),
            bl: Vec::new(),
            br: Vec::new(),
            mask: 0,
            w: 0,
            size: 0,
            d0: 0.0,
            d1: 0.0,
            fb: 0.0,
            lfo_rate: 0.0,
            fbl: 0.0,
            fbr: 0.0,
            damp: 0.0,
            dry: 0.0,
            wet: 0.0,
            cross: 0.0,
            c140: 0,
            c144: 0,
        };
        f.lfo_shape(0.0);
        f.resize(4410);
        f.rate_set(true);
        for i in 0..12 {
            f.set_param(i, FLANGER_DEFAULTS[i]);
        }
        f
    }

    fn lfo_set(&mut self, r: f32, phase: f32, reset: bool) {
        if reset {
            self.pl = 0;
        }
        self.rate = ((((r * 4096.0) / self.lfo_fs) * 4096.0) as f64).round_ties_even() as i64 as i32;
        self.pr = self.pl.wrapping_add(((phase * 16777216.0) as f64).round_ties_even() as i64 as u32);
    }

    fn lfo_shape(&mut self, s: f32) {
        let t = flanger_tables();
        let a = ((s * 4096.0) as f64).round_ties_even() as i64;
        let b = ((1.0 - s) as f64 * 4096.0).round_ties_even() as i64;
        for i in 0..4096 {
            self.tab[i] = wrap32(a * t.tri[i] as i64 + b * t.sine[i] as i64);
            self.dtab[i] = (wrap32(a * t.dtri[i] as i64 + b * t.dsine[i] as i64) as i64 >> 12) as i32;
        }
    }

    fn lfo_value(&self, p: u32) -> i32 {
        let i = ((p >> 12) & 0xfff) as usize;
        (wrap32(self.tab[i] as i64 + (p & 0xfff) as i64 * self.dtab[i] as i64) as i64 >> 12) as i32
    }

    fn resize(&mut self, frames: usize) {
        let mut b = 0;
        while frames > (1 << b) {
            b += 1;
        }
        if (1 << b) != self.size {
            self.size = 1 << b;
            self.mask = self.size as u32 - 1;
            self.bl = vec![0.0; self.size];
            self.br = vec![0.0; self.size];
            self.w = 0;
        }
    }

    fn delays(&mut self) {
        self.d0 = law(self.v[0], -0.8) * 20.0;
        self.d1 = law(self.v[1], -0.8) * 20.0;
        self.c140 = (((self.d0 as f64 + self.d1 as f64 * 0.5) * self.fs as f64 * 4096.0) / 1000.0) as i64 as i32;
        self.c144 = ((self.d1 as f64 * 0.5 * self.fs as f64) / 1000.0) as i64 as i32;
    }

    fn rate_set(&mut self, reset: bool) {
        self.lfo_rate = law(self.v[2], -0.9) * 5.0;
        self.lfo_set(self.lfo_rate, self.v[3], reset);
    }

    fn set_param(&mut self, i: usize, r: i32) {
        self.raw[i] = r;
        let mut x = r as f64 * (1.0 / FLANGER_MAX[i] as f64);
        x = if !(0.0 <= x) { 0.0 } else { x.min(1.0) };
        self.v[i] = x as f32;
        match i {
            0 | 1 => self.delays(),
            2 | 3 => self.rate_set(false),
            4 => self.damp = (1.0 - self.v[4] as f64) as f32,
            5 => self.lfo_shape(self.v[5]),
            6 | 7 => self.fb = ((if self.v[7] > 0.5 { -self.v[6] } else { self.v[6] }) as f64 * 0.98) as f32,
            _ => {
                let inv = self.v[8] as f64 > 0.5;
                self.wet = if inv { -self.v[10] } else { self.v[10] };
                self.cross = if inv { -self.v[11] } else { self.v[11] };
                self.dry = self.v[9];
            }
        }
    }
}

impl Dsp for Flanger {
    fn reset(&mut self, sr: f32) {
        self.fs = (sr.round() as i32).max(1);
        self.resize((self.fs as f64 / 10.0).round_ties_even() as usize);
        self.lfo_fs = self.fs as f32;
        self.rate_set(false);
        self.delays();
        // FL's "enabled" notification: delay lines cleared, LFO restarted, feedback at 0
        self.bl.fill(0.0);
        self.br.fill(0.0);
        self.w = 0;
        self.rate_set(true);
        self.fbl = 0.0;
        self.fbr = 0.0;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        for i in 0..12 {
            let r = cx.p[i].round() as i32;
            if r != self.raw[i] {
                self.set_param(i, r);
            }
        }
        let fr = &flanger_tables().frac;
        let [ol, or] = output;
        for k in 0..ol.len() {
            let (il, ir) = (input[0][k], input[1][k]);
            let vl = self.lfo_value(self.pl);
            self.pl = self.pl.wrapping_add(self.rate as u32);
            let vr = self.lfo_value(self.pr);
            self.pr = self.pr.wrapping_add(self.rate as u32);
            let ul = ((wrap32(self.c144 as i64 * vl as i64) as i64 >> 3) + self.c140 as i64) as u64 as u32;
            let ur = ((wrap32(self.c144 as i64 * vr as i64) as i64 >> 3) + self.c140 as i64) as u64 as u32;
            let w = self.w as usize;
            self.bl[w] = il + self.fbl * self.fb;
            self.br[w] = ir + self.fbr * self.fb;
            let dl = self.w.wrapping_sub(ul >> 12);
            let dr = self.w.wrapping_sub(ur >> 12);
            let m = self.mask;
            let (s0, s1) = (self.bl[(dl & m) as usize], self.bl[(dl.wrapping_sub(1) & m) as usize]);
            let xl = s0 + (s1 - s0) * fr[(ul & 0xfff) as usize];
            let (s0, s1) = (self.br[(dr & m) as usize], self.br[(dr.wrapping_sub(1) & m) as usize]);
            let xr = s0 + (s1 - s0) * fr[(ur & 0xfff) as usize];
            self.w = (self.w + 1) & m;
            self.fbl += self.damp * (xl - self.fbl);
            self.fbr += self.damp * (xr - self.fbr);
            ol[k] = (self.fbl * self.wet + il * self.dry) + self.cross * self.fbr;
            or[k] = (self.fbr * self.wet + ir * self.dry) + self.cross * self.fbl;
        }
    }
}
