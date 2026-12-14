// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wrecker: a chain of four modules (distortion, filter, chorus or amp / cabinet) followed by a
//! soft clipper, compatible with FL Studio's Distructor. Ported from LYNX SHARE
//! (src/core/DistructorFx.cpp and src/core/NativeCabinets.cpp, AGPL-3.0-or-later, © the LYNX
//! SHARE authors), a clean-room rebuild written from the plugin's behaviour; its x87 routines run
//! in f64 here.
//!
//! Every module keeps FL's 49 integer controls (the 43 its engines read are parameters) plus its
//! type, algorithm, filter type, impulse, oversampling, DC and smoothing switches, so an FL state
//! maps onto the parameters one to one. All 18 distortion algorithms and 22 filter types are
//! ported. The amp / cabinet module convolves with LYNX's own synthetic cabinet impulses (FL's
//! impulse files are not used). Not ported: the chorus module (it runs Fruity Delay 3's engine),
//! which passes its input through the module's gains and mix.

use super::i32_at;
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;
use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::{Arc, OnceLock};

const MAX_BLOCK: usize = 512;
const MAX_OS: usize = 4;
const MAX_FRAMES: usize = MAX_BLOCK << MAX_OS;
const MODULES: usize = 4;
const TINY: f64 = 5.96046448e-08f32 as f64;

// ------------------------------------------------------------------------------ parameters

const ALGORITHMS: &[&str] = &[
    "Overdrive", "Fast distortion", "Soft clipper", "Tanh", "Exp tanh", "Tanh exp", "Tanh cubed", "Log", "Cube root tanh", "Sine root", "Biased tanh",
    "Sine fold", "Round", "Bit jam", "Wave folder", "Aperture", "Abrasive", "Crusher",
];
const FILTERS: &[&str] = &[
    "Low pass 6", "High pass 6", "Low pass 12", "High pass 12", "Band pass", "Low pass 24", "High pass 24", "Notch", "Low pass alt", "Band pass alt",
    "High pass alt", "Low pass 24 alt", "Peak", "Comb +", "Comb -", "Vowel", "Phaser 1", "Phaser 2", "Phaser 3", "Low shelf", "High shelf", "All pass",
];
const TYPES: &[&str] = &["Off", "Distortion", "Filter", "Chorus", "Amp / cab"];
const OVERSAMPLING: &[&str] = &["Off", "x2", "x4", "x8", "x16"];

fn impulse_text(v: f32) -> String {
    let i = v.round() as i32;
    match i {
        1..=19 => format!("Stereo cab {i}"),
        21..=26 => format!("Mono mic {}", i - 20),
        28..=37 => format!("Stereo model {}", i - 27),
        39..=58 => format!("Mono model {}", i - 38),
        _ => "(none)".into(),
    }
}
fn raw(v: f32) -> String {
    format!("{}", v.round() as i32)
}
fn pct10k(v: f32) -> String {
    format!("{:.0}%", v / 100.0)
}
fn gain5k(v: f32) -> String {
    super::db_text(v / 5000.0)
}

/// (FL control index, min, max, display) of the module controls exposed as parameters.
const CONTROLS: [(usize, f32, f32, fn(f32) -> String); 43] = [
    (0, 0.0, 10000.0, pct10k),
    (1, 0.0, 10000.0, pct10k),
    (2, 0.0, 10000.0, pct10k),
    (3, 0.0, 10000.0, pct10k),
    (4, 0.0, 10000.0, pct10k),
    (5, 0.0, 1.0, raw),
    (6, 0.0, 10000.0, raw),
    (7, 0.0, 10000.0, pct10k),
    (8, 0.0, 10000.0, pct10k),
    (9, 0.0, 10000.0, pct10k),
    (10, 0.0, 10000.0, raw),
    (11, 0.0, 10000.0, pct10k),
    (12, 0.0, 10000.0, pct10k),
    (13, 0.0, 10000.0, pct10k),
    (14, 0.0, 10000.0, pct10k),
    (15, 0.0, 1.0, raw),
    (16, 0.0, 128.0, raw),
    (17, 1.0, 10.0, raw),
    (18, 0.0, 128.0, raw),
    (19, 0.0, 128.0, raw),
    (20, 0.0, 1.0, raw),
    (21, 0.0, 128.0, raw),
    (22, 0.0, 128.0, raw),
    (23, 0.0, 1000.0, raw),
    (24, -1000.0, 1000.0, raw),
    (25, 0.0, 1000.0, raw),
    (26, -1000.0, 1000.0, raw),
    (27, 0.0, 1100.0, raw),
    (28, 0.0, 10000.0, raw),
    (29, 0.0, 10000.0, pct10k),
    (30, 0.0, 10000.0, pct10k),
    (31, 0.0, 10000.0, raw),
    (32, 0.0, 10000.0, raw),
    (33, 0.0, 1.0, raw),
    (34, 0.0, 10000.0, pct10k),
    (35, 0.0, 10000.0, pct10k),
    (36, 0.0, 10000.0, gain5k),
    (37, 0.0, 10000.0, pct10k),
    (38, 0.0, 10000.0, gain5k),
    (39, 0.0, 10000.0, pct10k),
    (40, 0.0, 10000.0, pct10k),
    (41, -1000.0, 1000.0, raw),
    (42, -1000.0, 1000.0, raw),
];

/// Module m's parameters start at `m * PER_MODULE`: type, algorithm, filter, impulse,
/// oversampling, remove DC, smooth, bypass, then the controls in `CONTROLS` order.
const SETUP: usize = 8;
const PER_MODULE: usize = SETUP + CONTROLS.len();
const CLIP: usize = MODULES * PER_MODULE;
const COUNT: usize = CLIP + 1;

/// The control defaults of a new module.
const MODULE_DEFAULTS: [i32; 49] = [
    0, 5000, 0, 10000, 0, 0, 500, 5000, 5000, 10000, 500, 5000, 5000, 10000, 2000, 0, 128, 10, 128, 128, 0, 100, 128, 500, 0, 1000, 0, 950, 2000, 5000,
    2000, 5000, 8400, 0, 0, 0, 5000, 10000, 5000, 10000, 0, 0, 0, 108, 2880, 1500, 1995, 0, 0,
];

macro_rules! names {
    ($m:literal) => {
        [
            concat!("M", $m, " type"),
            concat!("M", $m, " algorithm"),
            concat!("M", $m, " filter"),
            concat!("M", $m, " impulse"),
            concat!("M", $m, " oversampling"),
            concat!("M", $m, " remove DC"),
            concat!("M", $m, " smooth"),
            concat!("M", $m, " bypass"),
            concat!("M", $m, " overdrive preband"),
            concat!("M", $m, " overdrive color"),
            concat!("M", $m, " overdrive pre amp"),
            concat!("M", $m, " overdrive post"),
            concat!("M", $m, " overdrive filter"),
            concat!("M", $m, " overdrive x100"),
            concat!("M", $m, " fold pre amp"),
            concat!("M", $m, " fold crossover"),
            concat!("M", $m, " fold bias"),
            concat!("M", $m, " fold threshold"),
            concat!("M", $m, " aperture pre amp"),
            concat!("M", $m, " aperture crossover"),
            concat!("M", $m, " aperture bias"),
            concat!("M", $m, " aperture threshold"),
            concat!("M", $m, " aperture warp"),
            concat!("M", $m, " aperture mode"),
            concat!("M", $m, " fast pre amp"),
            concat!("M", $m, " fast curve"),
            concat!("M", $m, " fast post"),
            concat!("M", $m, " fast mix"),
            concat!("M", $m, " fast set"),
            concat!("M", $m, " clip threshold"),
            concat!("M", $m, " clip post"),
            concat!("M", $m, " shape drive"),
            concat!("M", $m, " shape bias"),
            concat!("M", $m, " shape wet"),
            concat!("M", $m, " shape dry"),
            concat!("M", $m, " shape low pass"),
            concat!("M", $m, " abrasive pre amp"),
            concat!("M", $m, " abrasive gate"),
            concat!("M", $m, " abrasive noise"),
            concat!("M", $m, " abrasive post"),
            concat!("M", $m, " abrasive noise freq"),
            concat!("M", $m, " abrasive noise filter"),
            concat!("M", $m, " crush rate"),
            concat!("M", $m, " crush bits"),
            concat!("M", $m, " in"),
            concat!("M", $m, " mix"),
            concat!("M", $m, " out"),
            concat!("M", $m, " cutoff"),
            concat!("M", $m, " resonance"),
            concat!("M", $m, " cab in spread"),
            concat!("M", $m, " cab out spread"),
        ]
    };
}

const NAMES: [[&str; PER_MODULE]; MODULES] = [names!(1), names!(2), names!(3), names!(4)];

static P: [ParamDesc; COUNT] = {
    let mut out = [toggle("Clipper", true); COUNT];
    let mut m = 0;
    while m < MODULES {
        let b = m * PER_MODULE;
        let n = &NAMES[m];
        out[b] = choice(n[0], TYPES, if m == 0 { 1.0 } else { 0.0 });
        out[b + 1] = choice(n[1], ALGORITHMS, 0.0);
        out[b + 2] = choice(n[2], FILTERS, 0.0);
        out[b + 3] = text(n[3], 0.0, 58.0, 1.0, impulse_text);
        out[b + 4] = choice(n[4], OVERSAMPLING, 0.0);
        out[b + 5] = toggle(n[5], true);
        out[b + 6] = toggle(n[6], true);
        out[b + 7] = toggle(n[7], false);
        let mut k = 0;
        while k < CONTROLS.len() {
            let (c, lo, hi, show) = CONTROLS[k];
            out[b + SETUP + k] = text(n[SETUP + k], lo, hi, MODULE_DEFAULTS[c] as f32, show);
            k += 1;
        }
        m += 1;
    }
    out[CLIP] = toggle("Clipper", true);
    out
};

pub static WRECKER: Desc = Desc {
    id: "karvus.wrecker",
    name: "Wrecker",
    category: "Glitch",
    instrument: false,
    help: "Four-slot distortion rack: each slot is a distortion (18 algorithms: overdrive, shapers, wave folders, noise, crusher), a filter (22 types: SVF, ladder, comb, vowel, phasers, shelves) or an amp cabinet, with oversampling, gain and mix, then a soft clipper. Also plays the matching effect of imported .flp projects.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Wrecker::new()),
};

/// FL's saved state: version (1..5), the module count, each module's own block (version, type,
/// algorithm, oversampling, DC / bypass bytes, filter type, smooth byte, impulse, 49 controls,
/// then a reserved int (v > 1) and the chorus mode (v ≥ 4)), then the clipper byte.
pub fn distructor_params(d: &[u8]) -> Option<Vec<f32>> {
    let version = i32_at(d, 0)?;
    let n = i32_at(d, 4)?;
    if !(1..=5).contains(&version) || !(0..=MODULES as i32).contains(&n) {
        return None;
    }
    let mut p: Vec<f32> = P.iter().map(|q| q.default).collect();
    p[0] = 0.0; // no module unless the state has one
    let mut o = 8;
    for m in 0..n as usize {
        let mv = i32_at(d, o)?;
        if !(1..=4).contains(&mv) {
            return None;
        }
        let need = 4 + 12 + 2 + 4 + 1 + 4 + 196 + if mv > 1 { 4 } else { 0 } + if mv >= 4 { 4 } else { 0 };
        if d.len() < o + need {
            return None;
        }
        let b = m * PER_MODULE;
        let at = |k: usize| i32_at(d, o + k).unwrap_or(0);
        p[b] = (at(4).clamp(0, 3) + 1) as f32;
        p[b + 1] = at(8).clamp(0, 17) as f32;
        p[b + 4] = at(12).clamp(0, 4) as f32;
        p[b + 5] = (d[o + 16] != 0) as i32 as f32;
        p[b + 7] = (d[o + 17] != 0) as i32 as f32;
        p[b + 2] = at(18).clamp(0, 21) as f32;
        p[b + 6] = (d[o + 22] != 0) as i32 as f32;
        p[b + 3] = at(23).clamp(0, 58) as f32;
        for (k, &(c, lo, hi, _)) in CONTROLS.iter().enumerate() {
            p[b + SETUP + k] = (at(27 + 4 * c) as f32).clamp(lo, hi);
        }
        o += need;
    }
    for m in n as usize..MODULES {
        p[m * PER_MODULE] = 0.0;
    }
    if o < d.len() {
        p[CLIP] = (d[o] != 0) as i32 as f32;
    }
    Some(p)
}

// ------------------------------------------------------------------------------ helpers

/// Delphi's Sign of a double (−0 counts as 0).
fn sgn(x: f64) -> f64 {
    if x == 0.0 {
        0.0
    } else if x.is_sign_negative() {
        -1.0
    } else {
        1.0
    }
}

/// The control law of the gains: v = raw/128; (11^v − 1)/10 (exactly 1 at v = 1).
fn gain_law(raw: i32) -> f32 {
    let v = raw as f32 * 0.0078125;
    if v == 1.0 {
        return 1.0;
    }
    (((v * 2.397_895_3f32) as f64).exp() - 1.0) as f32 * 0.1f32
}

/// Delphi's Int: toward zero.
fn d_int(x: f64) -> f64 {
    if x.abs() >= 4503599627370496.0 {
        x
    } else {
        x.trunc() + 0.0
    }
}

fn d_tanh(x: f64) -> f64 {
    let a = x.abs();
    let r = if a > 23.0 {
        1.0
    } else if a < 1.81458605194507e-05 {
        a - a * a * a * 0.3333333333333333
    } else if a < 0.34657359027997264 {
        let e = (a * 2.0).exp_m1();
        e / (e + 2.0)
    } else {
        1.0 - 2.0 / ((a * 2.0).exp() + 1.0)
    };
    if x < 0.0 {
        -r
    } else {
        r
    }
}

fn d_power(base: f64, e: f64) -> f64 {
    if e == 0.0 {
        return 1.0;
    }
    if e == e.trunc() && e.abs() < 2147483647.0 {
        let mut n = e.abs() as i64;
        let (mut r, mut b) = (1.0, base);
        while n != 0 {
            if n & 1 != 0 {
                r *= b;
            }
            b *= b;
            n >>= 1;
        }
        return if e < 0.0 { 1.0 / r } else { r };
    }
    (e * base.ln()).exp()
}

/// A block-rate one-pole glide of two values: each sample d ← d·k, value = target + d.
#[derive(Clone, Copy, Default)]
struct Glide {
    target: [f32; 2],
    cur: [f32; 2],
    k: f32,
}

impl Glide {
    fn at_rest(&self) -> bool {
        self.target == [0.0; 2] && self.cur == [0.0; 2]
    }
    fn moving(&mut self) -> bool {
        let mv = (0..2).any(|c| !((self.cur[c] - self.target[c]).abs() < TINY as f32));
        if !mv {
            self.cur = self.target;
        }
        mv
    }
    fn ramp(&mut self, out: &mut [f32], n: usize) {
        let (mut dl, mut dr) = (self.cur[0] - self.target[0], self.cur[1] - self.target[1]);
        for i in 0..n {
            dl *= self.k;
            dr *= self.k;
            out[2 * i] = dl + self.target[0];
            out[2 * i + 1] = dr + self.target[1];
        }
        if n > 0 {
            self.cur = [dl + self.target[0], dr + self.target[1]];
        }
    }
    fn set(&mut self, l: f32, r: f32) {
        self.target = [l, r];
    }
}

// ------------------------------------------------------------------------------ oversampler

const AP: [f64; 6] = [0.14737711360104661, 0.039151597734460045, 0.48246854276970014, 0.30264684832849342, 0.88300502576937312, 0.6746159185469639];

/// One ×2 stage: two branches of three first-order all-passes, tiny outputs cleared per block.
#[derive(Clone, Copy, Default)]
struct HalfBand {
    o: [[f64; 2]; 6],
    s: [[f64; 2]; 6],
}

impl HalfBand {
    fn flush(&mut self) {
        for v in self.o.iter_mut().flatten() {
            if v.abs() < TINY {
                *v = 0.0;
            }
        }
    }
    fn sec(&mut self, j: usize, c: usize, x: f64, k: f64) -> f64 {
        let old = self.s[j][c];
        self.s[j][c] = x;
        self.o[j][c] = old + (x - self.o[j][c]) * k;
        self.o[j][c]
    }
    fn pair(&mut self, c: usize, x0: f64, x1: f64) -> (f64, f64) {
        let a1 = self.sec(0, c, x0, AP[0]);
        let b1 = self.sec(3, c, x1, AP[1]);
        let a2 = self.sec(1, c, a1, AP[2]);
        let b2 = self.sec(4, c, b1, AP[3]);
        let a3 = self.sec(2, c, a2, AP[4]);
        let b3 = self.sec(5, c, b2, AP[5]);
        (a3, b3)
    }
    /// n frames → 2n frames (interleaved).
    fn up(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        for i in 0..n {
            for c in 0..2 {
                let v = x[2 * i + c] as f64;
                let (a3, b3) = self.pair(c, v, v);
                y[4 * i + c] = b3 as f32;
                y[4 * i + 2 + c] = a3 as f32;
            }
        }
        self.flush();
    }
    /// 2n frames → n frames.
    fn down(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        for i in 0..n {
            for c in 0..2 {
                let (a3, b3) = self.pair(c, x[4 * i + c] as f64, x[4 * i + 2 + c] as f64);
                y[2 * i + c] = ((b3 + a3) * 0.5) as f32;
            }
        }
        self.flush();
    }
}

// ------------------------------------------------------------------------------ distortion parts

/// Overdrive's shaper: 65536 points of a half sine from −1 to 1.
fn half_sine() -> &'static [f32] {
    static T: OnceLock<Vec<f32>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = vec![0.0f32; 65536];
        for k in 0..0x8000 {
            let s = (k as f64 * std::f64::consts::PI / 65536.0).sin() as f32;
            t[0x8000 + k] = s;
            t[0x7fff - k] = -s;
        }
        t
    })
}

fn half_sine_at(t: &[f32], x: f32) -> f32 {
    let v = (x * 32767.0) as f64;
    let q: i64 = if v.abs() < 9.2233720368547758e18 { v as i64 } else { i64::MIN };
    let i = (q as u32).wrapping_add(0x8000) as i32;
    t[i.clamp(0, 0xffff) as usize]
}

/// FL's host waveshaper tables (the fast distortion's): [set][curve - 1][k], k = 0..=8192.
fn fast_curves() -> &'static Vec<[[i16; 8193]; 10]> {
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

/// The 2nd-order low pass of the shapes (double precision).
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    st: [f64; 8],
}

impl Biquad {
    fn low_pass(&mut self, s: f64, c: f64) {
        let alpha = s * 0.70710678118654746;
        let d = 1.0 / (alpha + 1.0);
        self.a1 = d * c * -2.0;
        self.a2 = d * (1.0 - alpha);
        self.b1 = d * (1.0 - c);
        self.b0 = self.b1 * 0.5;
        self.b2 = self.b0;
    }
    fn process(&mut self, x: &mut [f32], n: usize) {
        let st = &mut self.st;
        for i in 0..n {
            for c in 0..2 {
                let v = x[2 * i + c] as f64;
                let y = v * self.b0 + (((st[c] * self.b1 - st[6 + c] * self.a2) + st[2 + c] * self.b2) - st[4 + c] * self.a1);
                st[2 + c] = st[c];
                st[c] = v;
                st[6 + c] = st[4 + c];
                st[4 + c] = y;
                x[2 * i + c] = y as f32;
            }
        }
        for v in st.iter_mut() {
            if v.abs() < TINY {
                *v = 0.0;
            }
        }
    }
}

/// The abrasive noise: MT19937 seeded with 19650218, with the plugin's refill quirk.
struct Mt19937 {
    mt: [u32; 624],
    idx: usize,
}

impl Mt19937 {
    fn new() -> Self {
        let mut mt = [0u32; 624];
        mt[0] = 19650218;
        for i in 1..624 {
            mt[i] = (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(0x6c078965).wrapping_add(i as u32);
        }
        Self { mt, idx: 624 }
    }
    fn next(&mut self) -> u32 {
        if self.idx >= 624 {
            let mt = &mut self.mt;
            let mix = |mt: &mut [u32; 624], i: usize, far: u32| {
                let y = (mt[i] & 0x8000_0000) | (mt[i + 1] & 0x7fff_ffff);
                mt[i] = far ^ (y >> 1) ^ if y & 1 != 0 { 0x9908_b0df } else { 0 };
            };
            for i in 0..227 {
                let far = mt[i + 397];
                mix(mt, i, far);
            }
            // the second pass starts one element early, reading the position counter (624)
            mix(mt, 226, self.idx as u32);
            for i in 227..623 {
                let far = mt[i - 227];
                mix(mt, i, far);
            }
            let y = (mt[623] & 0x8000_0000) | (mt[0] & 0x7fff_ffff);
            mt[623] = mt[396] ^ (y >> 1) ^ if y & 1 != 0 { 0x9908_b0df } else { 0 };
            self.idx = 0;
        }
        let mut y = self.mt[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }
}

/// The trapezoidal state-variable filter (mode 0 low, 1 high, 2 band, 3 notch, 4 peak, 6 low
/// shelf, 7 high shelf, 8 all pass), one state per channel.
#[derive(Clone, Copy)]
struct Svf {
    pi_over_fs: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    m0: f32,
    m1: f32,
    m2: f32,
    ic1: [f32; 2],
    ic2: [f32; 2],
}

impl Default for Svf {
    fn default() -> Self {
        Self { pi_over_fs: (std::f64::consts::PI / 44100.0) as f32, a1: 0.0, a2: 0.0, a3: 0.0, m0: 0.0, m1: 0.0, m2: 0.0, ic1: [0.0; 2], ic2: [0.0; 2] }
    }
}

impl Svf {
    fn set_rate(&mut self, rate: f64) {
        self.pi_over_fs = (std::f64::consts::PI / rate) as f32;
    }
    fn coef(&mut self, g: f32, k: f32) {
        self.a1 = 1.0 / (g * (g + k) + 1.0);
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
    }
    fn design(&mut self, mode: i32, f: f32, k: f32, gain: f32) {
        let w = f * self.pi_over_fs;
        let tn = || (w as f64).tan() as f32;
        match mode {
            0 => {
                self.coef(tn(), k);
                (self.m0, self.m1, self.m2) = (0.0, 0.0, gain);
            }
            1 => {
                self.coef(tn(), k);
                (self.m0, self.m1, self.m2) = (gain, -k * gain, -gain);
            }
            2 => {
                self.coef(tn(), k);
                (self.m0, self.m1, self.m2) = (0.0, gain, 0.0);
            }
            3 => {
                self.coef(tn(), k);
                (self.m0, self.m1, self.m2) = (gain, -k * gain, 0.0);
            }
            4 => {
                self.coef(tn(), k);
                (self.m0, self.m1, self.m2) = (gain, -k * gain, gain * -2.0);
            }
            6 => {
                let a = d_power(10.0, (gain / 40.0) as f64) as f32;
                let g = (tn() as f64 / (a as f64).sqrt()) as f32;
                self.coef(g, k);
                (self.m0, self.m1, self.m2) = (1.0, k * (a - 1.0), a * a - 1.0);
            }
            7 => {
                let a = d_power(10.0, (gain / 40.0) as f64) as f32;
                let g = (tn() as f64 * (a as f64).sqrt()) as f32;
                self.coef(g, k);
                (self.m0, self.m1, self.m2) = (a * a, k * (1.0 - a) * a, 1.0 - a * a);
            }
            8 => {
                self.coef(tn(), k);
                (self.m0, self.m1, self.m2) = (1.0, (k as f64 * -2.0) as f32, 0.0);
            }
            _ => {}
        }
    }
    fn tick(&mut self, c: usize, x: f32) -> f32 {
        let v3 = x - self.ic2[c];
        let v1 = self.a1 * self.ic1[c] + self.a2 * v3;
        let v2 = (self.ic2[c] + self.a2 * self.ic1[c]) + self.a3 * v3;
        self.ic1[c] = v1 * 2.0 - self.ic1[c];
        self.ic2[c] = v2 * 2.0 - self.ic2[c];
        (self.m0 * x + self.m1 * v1) + self.m2 * v2
    }
}

/// The abrasive noise band pass (an SVF in band-pass mode on one channel).
struct NoiseSvf(Svf);

/// The crusher's sample-rate reducer.
#[derive(Clone, Copy)]
struct SampleHold {
    rate_scale: f32,
    count: [f32; 2],
    held: [f32; 2],
}

impl SampleHold {
    fn period(&self, rate: f32) -> f32 {
        let f = (rate as f64 * 127.0) as f32;
        let fd = f as f64;
        let r = ((((fd * 0.0002 * fd * fd) - fd * 0.0171 * fd) + fd * 0.7435 + 1.0) * self.rate_scale as f64) as f32;
        if (r as f64) < 1.0 {
            1.0
        } else {
            r
        }
    }
    fn tick(&mut self, x: f32, rate: f32, ch: usize) -> f32 {
        let p = self.period(rate);
        self.count[ch] = (self.count[ch] as f64 + 1.0) as f32;
        if p <= self.count[ch] {
            let q = (self.count[ch] / p) as f64;
            self.count[ch] -= (q as i64) as f32 * p;
            self.held[ch] = x;
        }
        self.held[ch]
    }
}

/// The soft clipper: |x| above thr bends into thr + (1 − thr)·(1 − 2^((thr − |x|)·log2 e/(1 − thr))).
fn soft_clip_block(y: &mut [f32], thr: f32) {
    let mut w = 1.0 - thr;
    if w <= 0.0 {
        w = 1.5258789e-05;
    }
    let c = 1.0 / w;
    let thr_bits = thr.to_bits() as i32;
    let (t, wd, cd) = (thr as f64, w as f64, c as f64);
    for v in y.iter_mut() {
        let xb = v.to_bits();
        let ab = xb & 0x7fff_ffff;
        if thr_bits < ab as i32 {
            let ax = f32::from_bits(ab) as f64;
            let e = (t - ax) * cd * std::f64::consts::LOG2_E;
            let r = (-e.exp2() + 1.0) * wd + t;
            *v = f32::from_bits((r as f32).to_bits() | (xb & 0x8000_0000));
        }
    }
}

// ------------------------------------------------------------------------------ distortion

struct Distortion {
    algo: i32,
    factor: i32,
    fs: f64,
    p: [i32; 36],
    bias: Glide,
    cross: Glide,
    pre: Glide,
    wet: Glide,
    dry: Glide,
    harmor_scale: bool,
    bitjam_levels: f32,
    bitjam_k: f32,
    bitjam_inv_k: f32,
    bo_l: [f32; 6],
    bo_r: [f32; 6],
    lp: [f32; 4],
    g294: f32,
    g298: f32,
    g29c: f32,
    g2b4: f32,
    c284: f32,
    c288: f32,
    c28c: f32,
    c290: f32,
    c2a0: f32,
    c2a4: f32,
    c2b8: f32,
    fd_dry: f32,
    fd_wet: f32,
    fd_pre: f32,
    sc_thr: f32,
    sc_post: f32,
    lp_on: bool,
    lp_freq: f32,
    lpf: [Biquad; 2],
    mt: Mt19937,
    nsvf: NoiseSvf,
    crush_rate: f32,
    crush_bits: f32,
    crush_levels: f32,
    hold: SampleHold,
    sr_half: f32,
    scratch: Vec<f32>,
    noise: Vec<f32>,
    b1c: Vec<f32>,
    b34: Vec<f32>,
}

impl Distortion {
    fn new() -> Self {
        let m = 2 * MAX_FRAMES;
        Self { scratch: vec![0.0; m], noise: vec![0.0; MAX_FRAMES], b1c: vec![0.0; m], b34: vec![0.0; m], ..Self::new_light() }
    }

    /// Back to a new instance's state, keeping the buffers.
    fn clear(&mut self) {
        let scratch = std::mem::take(&mut self.scratch);
        let noise = std::mem::take(&mut self.noise);
        let b1c = std::mem::take(&mut self.b1c);
        let b34 = std::mem::take(&mut self.b34);
        *self = Self { scratch, noise, b1c, b34, ..Self::new_light() };
    }

    /// `new` without the buffers (they are moved in by `clear`).
    fn new_light() -> Self {
        Self {
            algo: 0,
            factor: 1,
            fs: 44100.0,
            p: [0; 36],
            bias: Glide::default(),
            cross: Glide::default(),
            pre: Glide::default(),
            wet: Glide::default(),
            dry: Glide::default(),
            harmor_scale: false,
            bitjam_levels: 0.0,
            bitjam_k: 0.0,
            bitjam_inv_k: 0.0,
            bo_l: [0.0; 6],
            bo_r: [0.0; 6],
            lp: [0.0; 4],
            g294: 1.0,
            g298: 1.0,
            g29c: 1.0,
            g2b4: 0.0,
            c284: 0.0,
            c288: 0.0,
            c28c: 0.0,
            c290: 0.0,
            c2a0: 0.0,
            c2a4: 0.0,
            c2b8: 0.0,
            fd_dry: 0.0,
            fd_wet: 0.0,
            fd_pre: 0.0,
            sc_thr: 0.0,
            sc_post: 1.0,
            lp_on: false,
            lp_freq: 0.0,
            lpf: [Biquad::default(); 2],
            mt: Mt19937::new(),
            nsvf: NoiseSvf(Svf::default()),
            crush_rate: 0.0,
            crush_bits: 0.0,
            crush_levels: 1.0,
            hold: SampleHold { rate_scale: 1.0, count: [0.0; 2], held: [0.0; 2] },
            sr_half: 22045.59,
            scratch: Vec::new(),
            noise: Vec::new(),
            b1c: Vec::new(),
            b34: Vec::new(),
        }
    }

    fn set_rate(&mut self, rate: f64, f: i32) {
        self.fs = rate;
        self.factor = f;
        let k = (-4.605170185988091 / ((f * 15) as f64 * 0.001 * rate)).exp() as f32;
        for g in [&mut self.bias, &mut self.cross, &mut self.pre, &mut self.wet, &mut self.dry] {
            g.k = k;
        }
        self.sr_half = (rate * 0.4999) as f32;
        self.hold.rate_scale = ((rate * f as f64) as i32 as f64 / 44100.0) as f32;
        self.nsvf.0.set_rate((rate * f as f64) as f32 as f64);
        self.design_low_pass();
    }

    fn blood_update(&mut self) {
        let p = &self.p;
        let pb = (p[0] as f64 / 10000.0) as f32;
        let col = (p[1] as f64 / 10000.0) as f32;
        let pre_a = (p[2] as f64 / 10000.0) as f32;
        let post = (p[3] as f64 / 10000.0) as f32;
        let filt = (p[4] as f64 / 10000.0) as f32;
        let x100 = p[5] as f32;
        self.c284 = (pre_a * pre_a) * pre_a;
        self.c2b8 = ((col * col) * col) * 0.00025;
        let sw = if (x100 as f64) <= 0.5 { 25.0f32 } else { 2500.0 };
        self.c288 = (sw * self.c284 + 1.0) * 0.00025;
        self.c28c = (1.0 - pb) * 0.00025;
        self.c290 = (post * post) * 0.00025;
        self.c2a0 = filt * 0.7 + 0.2;
        self.c2a4 = 1.0 - self.c2a0;
    }

    fn fast_dist_update(&mut self) {
        self.fd_pre = gain_law(self.p[16]);
        let post = gain_law(self.p[18]);
        let mix = gain_law(self.p[19]);
        self.fd_wet = mix * post;
        self.fd_dry = (post - self.fd_wet) * self.fd_pre * post;
    }

    fn harmor_update(&mut self) {
        if self.algo < 3 || self.algo > 13 {
            return;
        }
        let sub = self.algo - 2;
        let p = self.p;
        let ln3 = 1.098_612_3f32;
        let mut fw = p[25] as f32 * 0.001;
        if fw != 1.0 {
            fw = (((fw * ln3) as f64).exp() - 1.0) as f32 * 0.5;
        }
        let fd = p[26] as f32 * 0.001;
        self.dry.set(fd, fd);
        let w = fw as f64 * (1.0 - (fd as f64).abs());
        self.harmor_scale = true;
        let (ln2, pi) = (std::f64::consts::LN_2, std::f64::consts::PI);
        let p23 = p[23] as f64;
        let (pre_v, wet_v): (f32, f32);
        match sub {
            7 => {
                let d6 = ((p23 * 0.002 - 1.0) * ln2).exp() * pi;
                pre_v = (d6 * d6) as f32;
                wet_v = (w / d6.sqrt()) as f32;
            }
            1 | 2 | 3 | 8 => {
                let d6 = (((p[23] as f32 * 0.01 - 4.0) as f64) * ln2).exp();
                pre_v = (d6 * pi) as f32;
                wet_v = (w / (d_tanh(d6) * pi)) as f32;
            }
            4 => {
                let d6 = (((p[23] as f32 * 0.01 - 2.0) as f64) * ln2).exp();
                let a = d_tanh(d6 * 4.0);
                pre_v = (d6 * pi) as f32;
                wet_v = (w / (a * a * a * pi)) as f32;
            }
            5 => {
                let d6 = ((p23 * 0.025 - 5.0) * ln2).exp();
                pre_v = d6 as f32;
                wet_v = (w / ((d6 + 1.0).ln() * (p[23] as f32 * 0.001 + 1.0) as f64)) as f32;
            }
            6 => {
                let d6 = ((p23 * 0.005 - 3.0) * ln2).exp();
                pre_v = (d6 * pi) as f32;
                wet_v = (w / (d_tanh(d6) * pi)) as f32;
            }
            9 => {
                let b = (p[24] as f64 * 0.004 * ln2).exp() as f32;
                self.bias.set(b, b);
                let d6 = ((7.0 - p23 * 0.007) * ln2).exp() * pi;
                pre_v = d6 as f32;
                wet_v = (w / (pre_v * b) as f64) as f32;
                self.harmor_scale = false;
            }
            10 => {
                let d6 = ((9.0 - p23 * 0.007) * ln2).exp();
                pre_v = d6 as f32;
                wet_v = (w / pre_v as f64) as f32;
            }
            _ => {
                self.bitjam_levels = ((p[24] as f64 * 0.02 * ln2).exp() * 1024.0) as f32;
                pre_v = self.bitjam_levels;
                let d6 = ((10.0 - p23 * 0.007) * ln2).exp();
                self.bitjam_k = (d6 / ((self.bitjam_levels + 1.0) as f64).ln()) as f32;
                self.bitjam_inv_k = 1.0 / self.bitjam_k;
                wet_v = (w / self.bitjam_levels as f64) as f32;
                self.harmor_scale = false;
            }
        }
        self.pre.set(pre_v, pre_v);
        self.wet.set(wet_v, wet_v);
        if !self.harmor_scale {
            return;
        }
        let f2 = (p[24] as f64 * 0.002) as f32;
        let f3 = if sub < 10 {
            if sub == 8 {
                (f2 * f2) * pre_v
            } else {
                ((f2 * f2) as f64 * 0.75) as f32
            }
        } else {
            f2 / pre_v
        };
        if (f2.to_bits() as i32) > 0 {
            self.bias.set(f3, f3);
        } else {
            self.bias.set(f3, -f3);
        }
        self.harmor_scale = sub != 8;
    }

    fn design_low_pass(&mut self) {
        let mut top = (self.sr_half * self.factor as f32) as f64;
        if self.factor == 1 {
            top -= 45.0;
        }
        if top < self.lp_freq as f64 {
            self.lp_freq = top as f32;
        }
        let w = self.lp_freq as f64 * ((std::f64::consts::TAU / self.fs) / self.factor as f64);
        let (s, c) = (w.sin(), w.cos());
        for b in &mut self.lpf {
            b.low_pass(s, c);
        }
    }

    fn set_param(&mut self, idx: usize, raw: i32) {
        if idx >= 36 {
            return;
        }
        self.p[idx] = raw;
        let v5000 = |r: i32| (r as f64 / 5000.0 - 1.0) as f32;
        let p = self.p;
        match idx {
            0..=5 => self.blood_update(),
            7 if self.algo == 14 => self.cross.set(v5000(p[7]), v5000(p[7])),
            8 if self.algo == 14 => self.bias.set(v5000(p[8]), v5000(p[8])),
            11 if self.algo == 15 => self.cross.set(v5000(p[11]), v5000(p[11])),
            12 if self.algo == 15 => self.bias.set(v5000(p[12]), v5000(p[12])),
            16 | 18 | 19 => self.fast_dist_update(),
            21 => self.sc_thr = p[21] as f32 * 0.0078125,
            22 => self.sc_post = gain_law(p[22]),
            23..=26 => self.harmor_update(),
            27 => {
                if p[27] == 1100 {
                    self.lp_on = false;
                    return;
                }
                if !self.lp_on {
                    self.lp_on = true;
                    for b in &mut self.lpf {
                        b.st = [0.0; 8];
                    }
                }
                let a = (((p[27] as f32 * 0.01) as f64) * std::f64::consts::LN_2).exp();
                let b = (0.057762265046662105f64 * -57.0).exp();
                self.lp_freq = (a * b * 440.0) as f32;
                self.design_low_pass();
            }
            34 => {
                let r = (p[34] as f64 / 10000.0) as f32;
                self.crush_rate = (r * r) * r;
            }
            35 => {
                let b = (p[35] as f64 / 10000.0) as f32;
                self.crush_bits = b * b;
                self.crush_levels = d_power(2.0, (1.0 - (self.crush_bits as f64).sqrt().sqrt()) * 14.0 + 2.0) as f32;
            }
            _ => {}
        }
    }

    fn set_algorithm(&mut self, a: i32) {
        if self.algo == 11 {
            self.bias.cur = [0.0; 2];
        }
        self.algo = a.clamp(0, 17);
        for i in 0..36 {
            self.set_param(i, self.p[i]);
        }
    }

    fn add_bias(&mut self, x: &mut [f32], n: usize) {
        let mut on = !self.bias.at_rest();
        if self.algo > 2 && self.algo < 14 {
            on = on && self.harmor_scale;
        }
        if !on {
            return;
        }
        self.bias.ramp(&mut self.scratch, n);
        for i in 0..2 * n {
            x[i] += self.scratch[i];
        }
    }

    fn add_cross(&mut self, x: &mut [f32], n: usize) {
        self.cross.ramp(&mut self.scratch, n);
        for i in 0..2 * n {
            x[i] += sgn(x[i] as f64) as f32 * self.scratch[i];
        }
    }

    /// dst = src·glide (zero when the glide rests at 0); `src` None = in place.
    fn mul_glide(g: &mut Glide, src: Option<&[f32]>, dst: &mut [f32], n: usize) {
        let s = |dst: &[f32], i: usize| src.map_or(dst[i], |s| s[i]);
        if g.moving() {
            let (mut dl, mut dr) = (g.cur[0] - g.target[0], g.cur[1] - g.target[1]);
            for i in 0..n {
                dl *= g.k;
                dr *= g.k;
                dst[2 * i] = s(dst, 2 * i) * (dl + g.target[0]);
                dst[2 * i + 1] = s(dst, 2 * i + 1) * (dr + g.target[1]);
            }
            if n > 0 {
                g.cur = [dl + g.target[0], dr + g.target[1]];
            }
        } else if g.target == [0.0; 2] {
            dst[..2 * n].fill(0.0);
        } else {
            for i in 0..n {
                dst[2 * i] = s(dst, 2 * i) * g.target[0];
                dst[2 * i + 1] = s(dst, 2 * i + 1) * g.target[1];
            }
        }
    }

    /// dst += src·glide.
    fn add_mul_glide(g: &mut Glide, src: &[f32], dst: &mut [f32], n: usize) {
        if g.moving() {
            let (mut dl, mut dr) = (g.cur[0] - g.target[0], g.cur[1] - g.target[1]);
            for i in 0..n {
                dl *= g.k;
                dr *= g.k;
                dst[2 * i] += src[2 * i] * (dl + g.target[0]);
                dst[2 * i + 1] += src[2 * i + 1] * (dr + g.target[1]);
            }
            if n > 0 {
                g.cur = [dl + g.target[0], dr + g.target[1]];
            }
        } else if g.target != [0.0; 2] {
            for i in 0..n {
                dst[2 * i] += src[2 * i] * g.target[0];
                dst[2 * i + 1] += src[2 * i + 1] * g.target[1];
            }
        }
    }

    fn blood(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        let sh = half_sine();
        let (k, clip) = (0.99975f32, 0.99995f32);
        let chan = |st: &mut [f32; 6], v: f32, g294: f32, g298: f32, g29c: f32, g2b4: f32| {
            st[0] += g2b4 * st[1];
            st[2] = (v - st[0]) - st[1];
            st[1] += g2b4 * st[2];
            st[3] += st[4] * 0.25;
            st[5] = ((((st[2] + st[0]) * g298 + st[1]) * g294) - st[3]) - st[4];
            st[4] += st[5] * 0.25;
            let o = ((half_sine_at(sh, st[3]) + half_sine_at(sh, st[4])) + half_sine_at(sh, st[5])) * g29c;
            o.clamp(-clip, clip)
        };
        for i in 0..n {
            self.g294 = self.g294 * k + self.c288;
            self.g298 = self.g298 * k + self.c28c;
            self.g29c = self.g29c * k + self.c290;
            self.g2b4 = self.g2b4 * k + self.c2b8;
            let (a, b, c, d) = (self.g294, self.g298, self.g29c, self.g2b4);
            let yl = chan(&mut self.bo_l, x[2 * i], a, b, c, d);
            self.lp[0] = yl * self.c2a4 + self.lp[0] * self.c2a0;
            self.lp[1] = self.lp[0] * self.c2a4 + self.lp[1] * self.c2a0;
            y[2 * i] = self.lp[1];
            let yr = chan(&mut self.bo_r, x[2 * i + 1], a, b, c, d);
            self.lp[2] = yr * self.c2a4 + self.lp[2] * self.c2a0;
            self.lp[3] = self.lp[2] * self.c2a4 + self.lp[3] * self.c2a0;
            y[2 * i + 1] = self.lp[3];
        }
    }

    fn fast_dist(&self, y: &mut [f32], n: usize) {
        let set = self.p[20].clamp(0, 1) as usize;
        let curve = self.p[17].clamp(1, 10) as usize;
        let t = &fast_curves()[set][curve - 1];
        let a = self.fd_pre as f64 * 8191.0;
        let w = self.fd_wet as f64 * 3.0517578125e-05;
        let d = self.fd_dry as f64;
        for v in y[..2 * n].iter_mut() {
            let x = *v as f64;
            let idx = (x * a).round_ties_even() as i64;
            let tv = if idx < 0 { -(t[(-idx).min(8191) as usize] as f64) } else { t[idx.min(8191) as usize] as f64 };
            *v = (x * d + tv * w) as f32;
        }
    }

    fn soft_clip(&self, y: &mut [f32], n: usize) {
        soft_clip_block(&mut y[..2 * n], self.sc_thr);
        if self.sc_post != 1.0 {
            for v in y[..2 * n].iter_mut() {
                *v *= self.sc_post;
            }
        }
    }

    fn harmor(&mut self, x: &mut [f32], y: &mut [f32], n: usize) {
        let m = 2 * n;
        let mut b34 = std::mem::take(&mut self.b34);
        let mut b1c = std::mem::take(&mut self.b1c);
        Self::mul_glide(&mut self.dry, Some(&*x), &mut b34, n);
        self.add_bias(x, n);
        Self::mul_glide(&mut self.pre, None, x, n);
        let sub = self.algo - 2;
        let ftanh = |v: f32| (v as f64).tanh() as f32;
        let fexp = |v: f32| (v as f64).exp() as f32;
        let sign1 = |v: f32| if v.is_sign_negative() { -1.0f32 } else { 1.0 };
        for i in 0..m {
            let v = x[i];
            b1c[i] = match sub {
                1 | 8 => ftanh(v),
                2 => fexp(ftanh(v)) + -1.0,
                3 => ftanh(fexp(v) + -1.0),
                4 => {
                    let t = ftanh(v);
                    (t * t) * t
                }
                5 => sign1(v) * ((v.abs() + 1.0) as f64).ln() as f32,
                6 => (ftanh((v * v) * v) as f64).cbrt() as f32,
                7 => sign1(v) * (((v.abs() as f64).sqrt() as f32) as f64).sin() as f32,
                9 => (v as f64).sin() as f32,
                10 => v.round_ties_even(),
                _ => {
                    let mut l = ((v.abs() + 1.0) as f64).ln() as f32;
                    l = (l * self.bitjam_k).round_ties_even();
                    l *= self.bitjam_inv_k;
                    sign1(v) * (l as f64).exp_m1() as f32
                }
            };
        }
        if sub == 8 {
            self.bias.ramp(&mut self.scratch, n);
            for i in 0..m {
                let mut s = x[i] + self.scratch[i];
                b1c[i] = ftanh(s) * b1c[i];
                s += self.scratch[i];
                b1c[i] = ftanh(s) * b1c[i];
            }
        }
        if sub == 9 {
            Self::add_mul_glide(&mut self.bias, x, &mut b1c, n);
        }
        Self::add_mul_glide(&mut self.wet, &b1c, &mut b34, n);
        if self.lp_on {
            for b in &mut self.lpf {
                b.process(&mut b34, n);
            }
        }
        y[..m].copy_from_slice(&b34[..m]);
        self.b34 = b34;
        self.b1c = b1c;
    }

    fn wave_folder(&self, x: &[f32], y: &mut [f32], n: usize) {
        let pre_a = self.p[6] as f64 / 500.0 + 1.0;
        let thr = (self.p[9] as f64 * 0.9 / 10000.0 + 0.1).abs();
        if thr <= 0.0 || thr > 1.0 || pre_a == 0.0 {
            y[..2 * n].fill(0.0);
            return;
        }
        for i in 0..2 * n {
            let d = x[i] as f64 * pre_a;
            let mut t = (d.abs() * 0.25) / thr;
            t -= d_int(t);
            t = if t >= 0.25 {
                if t >= 0.75 {
                    (t - 0.75) * 4.0 + -1.0
                } else {
                    1.0 - (t - 0.25) * 4.0
                }
            } else {
                t * 4.0
            };
            if d < 0.0 {
                t = -t;
            }
            y[i] = (t * thr) as f32;
        }
    }

    fn aperture(&self, x: &[f32], y: &mut [f32], n: usize) {
        let pre_a = self.p[10] as f64 / 500.0 + 1.0;
        let thr = (self.p[13] as f64 * 0.5 / 10000.0 + 0.5).abs();
        let warp = (self.p[14] * 2) as f64 / 10000.0 - 1.0;
        let fold_mode = self.p[15] == 0;
        if thr <= 0.0 || thr > 1.0 || pre_a == 0.0 {
            y[..2 * n].fill(0.0);
            return;
        }
        for i in 0..2 * n {
            let mut d = x[i] as f64 * pre_a;
            if fold_mode {
                if d.abs() > thr {
                    let q = d / thr;
                    d -= (q as i64) as f64 * thr;
                    d -= thr + warp;
                }
            } else {
                let s = thr + warp;
                let mut it = 0;
                while it < 8 {
                    if !(d.abs() > thr) {
                        break;
                    }
                    d = sgn(d) * (d.abs() - s);
                    it += 1;
                }
                if it == 8 && d.abs() > thr {
                    d = sgn(d) * thr;
                }
            }
            y[i] = d as f32;
        }
    }

    fn abrasive(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        let p = self.p;
        let wet_on = p[30] != 0;
        let pre_a = p[28] as f64 / 5000.0 + 1.0;
        let wet_g = p[30] as f64 / 10000.0;
        let gate = p[29] as f64 / 10000.0;
        let post = p[31] as f64 / 5000.0 + 1.0;
        if wet_on {
            for i in 0..n {
                self.noise[i] = (self.mt.next() as f64 * 4.656612874161595e-10 - 1.0) as f32;
            }
            if p[33] == 1 {
                let f = (d_power(2.0, p[32] as f64 / 1000.0) * 20.0) as f32;
                let svf = &mut self.nsvf.0;
                svf.coef(((f * svf.pi_over_fs) as f64).tan() as f32, (1.0 - 0.5f32 as f64 * 0.99) as f32);
                (svf.m0, svf.m1, svf.m2) = (0.0, 1.0, 0.0);
                for i in 0..n {
                    self.noise[i] = svf.tick(0, self.noise[i]);
                }
            }
        }
        for i in 0..n {
            let nz = if wet_on { self.noise[i] as f64 } else { 0.0 };
            for c in 0..2 {
                let xv = x[2 * i + c] as f64;
                let mut d = xv * pre_a;
                if wet_on {
                    let g = ((sgn(xv) as i64) * (gate < xv.abs()) as i64) as f64;
                    d = d * (1.0 - wet_g) + d * wet_g * g * nz;
                }
                d *= post;
                let a = d.abs().min(1.0);
                y[2 * i + c] = (sgn(d) * a) as f32;
            }
        }
    }

    fn crusher(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        for i in 0..n {
            for c in 0..2 {
                let mut v = x[2 * i + c];
                if 0.0 < self.crush_rate {
                    v = self.hold.tick(v, self.crush_rate, c);
                }
                if 0.0 < self.crush_bits {
                    v = d_int((v * self.crush_levels) as f64) as f32 / self.crush_levels;
                }
                y[2 * i + c] = v;
            }
        }
    }

    /// The selected algorithm, x → y (n interleaved frames; x may be modified).
    fn process(&mut self, x: &mut [f32], y: &mut [f32], n: usize) {
        y[..2 * n].copy_from_slice(&x[..2 * n]);
        match self.algo {
            0 => self.blood(x, y, n),
            1 => self.fast_dist(y, n),
            2 => self.soft_clip(y, n),
            14 => {
                self.add_bias(x, n);
                self.add_cross(x, n);
                self.wave_folder(x, y, n);
            }
            15 => {
                self.add_bias(x, n);
                self.add_cross(x, n);
                self.aperture(x, y, n);
            }
            16 => self.abrasive(x, y, n),
            17 => self.crusher(x, y, n),
            _ => self.harmor(x, y, n),
        }
    }
}

// ------------------------------------------------------------------------------ filter parts

/// The one-pole low / high pass.
#[derive(Clone, Copy, Default)]
struct OnePole {
    pi_over_fs: f32,
    b0: f32,
    b1: f32,
    a: f32,
    y: [f32; 2],
    x1: [f32; 2],
}

impl OnePole {
    fn set_rate(&mut self, rate: f64) {
        self.pi_over_fs = ((1.0 / rate) * std::f64::consts::PI) as f32;
    }
    fn design(&mut self, high: bool, f: f32) {
        let g = ((f * self.pi_over_fs) as f64).tan() as f32;
        let d = g + 1.0;
        if high {
            self.b0 = (1.0 / d as f64) as f32;
            self.b1 = -self.b0;
        } else {
            self.b0 = g / d;
            self.b1 = self.b0;
        }
        self.a = (-(g as f64 - 1.0) / d as f64) as f32;
    }
    fn tick(&mut self, c: usize, x: f32) -> f32 {
        let v = (x * self.b0 + self.x1[c] * self.b1) + self.y[c] * self.a;
        self.y[c] = v;
        self.x1[c] = x;
        v
    }
}

/// The comb filters' delay line: 16384 floats, linear interpolation.
struct CombLine {
    buf: Vec<f32>,
    w: usize,
}

impl CombLine {
    fn new() -> Self {
        Self { buf: vec![0.0; 16384], w: 0 }
    }
    fn read(&self, d: f32) -> f32 {
        let i = d as f64 as i32;
        let fr = d - i as f32;
        let a = self.buf[((self.w as i32 - i) & 16383) as usize];
        let b = self.buf[((self.w as i32 - i - 1) & 16383) as usize];
        let t = (b * fr) as f64;
        (a as f64 * (1.0 - fr as f64) + t) as f32
    }
    fn write(&mut self, v: f32) {
        self.buf[self.w] = v;
        self.w = (self.w + 1) & 16383;
    }
}

/// The "alt" filters: a ×4 oversampled state-variable loop with a soft clipper in its feedback.
#[derive(Clone, Copy, Default)]
struct AltSvf {
    inv_fs: f32,
    step: f32,
    res: f32,
    f: f32,
    f_cur: f32,
    drive: f32,
    clip_amt: f32,
    w_lp: f32,
    w_bp: f32,
    w_hp: f32,
    x1: [f32; 2],
    hp: [f32; 2],
    bp: [f32; 2],
    lp: [f32; 2],
}

impl AltSvf {
    fn new() -> Self {
        Self { step: 0.03125, drive: 4.0, w_lp: 1.0, w_bp: 1.0, w_hp: 1.0, ..Default::default() }
    }
    fn set_rate(&mut self, rate: f64) {
        self.inv_fs = (1.0 / rate as f32 as f64) as f32;
        self.step = 0.03125;
    }
    fn design(&mut self, freq: f32, r: f32, jump: bool) {
        self.res = (r as f64 * 0.5) as f32;
        self.f = (freq as f64 * 6.283 * self.inv_fs as f64 * 0.25) as f32;
        self.drive = (self.clip_amt as f64 * 4.0 + 4.0) as f32;
        if jump {
            self.f_cur = self.f;
        }
    }
    fn clip(x: f32) -> f32 {
        if (x as f64) > 2.0 {
            return 1.0;
        }
        if (x as f64) < -2.0 {
            return -1.0;
        }
        let y = (x as f64 * 0.5) as f32;
        (y as f64 * (2.0 - (y as f64).abs())) as f32
    }
    fn tick(&mut self, c: usize, x: f32) -> f32 {
        let g = self.f_cur;
        let xp = self.x1[c];
        let (d4, d7) = (xp as f64 * 0.75, x as f64 * 0.25);
        let (d5, d8) = (xp as f64 * 0.5, x as f64 * 0.5);
        let (d6, d9) = (xp as f64 * 0.25, x as f64 * 0.75);
        self.x1[c] = x;
        let (res, drive) = (self.res, self.drive);
        let (mut h, mut b, mut l) = (self.hp[c], self.bp[c], self.lp[c]);
        let mut sub = |inp: f32| {
            h = (inp - l) - b;
            let s = Self::clip(b * drive);
            h += res * s;
            b += g * h;
            l += g * b;
        };
        sub(xp);
        sub((d4 + d7) as f32);
        sub((d5 + d8) as f32);
        sub((d6 + d9) as f32);
        self.hp[c] = h;
        self.bp[c] = b;
        self.lp[c] = l;
        (l * self.w_lp + h * self.w_hp) + b * self.w_bp
    }
}

/// "Low pass 24 alt": a four-pole state-space low pass, its transition matrix squared twelve times.
#[derive(Clone, Copy)]
struct Ladder4 {
    fs: f64,
    m: [[f64; 4]; 5],
    s: [[f64; 4]; 2],
    dc: [f64; 2],
}

impl Ladder4 {
    fn new() -> Self {
        Self { fs: 44100.0, m: [[0.0; 4]; 5], s: [[0.0; 4]; 2], dc: [0.0; 2] }
    }
    fn design(&mut self, mut f: f32, r: f32) {
        if f as f64 > 20000.0 {
            f = 20000.0;
        }
        let a = ((f as f64 * 6.25) / (self.fs * 4096.0)).clamp(0.0, 1.0);
        let b = 1.0 - a;
        let q = -((r as f64 * 4.05) as f32) as f64;
        let mut m = [[0.0f64; 4]; 5];
        m[0][0] = b;
        m[3][0] = q * a;
        m[4][0] = a;
        m[0][1] = b * a;
        m[1][1] = b;
        m[3][1] = q * a * a;
        m[4][1] = a * a;
        m[0][2] = b * a * a;
        m[1][2] = b * a;
        m[2][2] = b;
        m[3][2] = q * a * a * a;
        m[4][2] = a * a * a;
        m[0][3] = b * a * a * a;
        m[1][3] = b * a * a;
        m[2][3] = b * a;
        m[3][3] = b + q * a * a * a * a;
        m[4][3] = a * a * a * a;
        for _ in 0..12 {
            let mut nm = [[0.0f64; 4]; 5];
            for j in 0..4 {
                for r2 in 0..4 {
                    nm[r2][j] = ((m[r2][0] * m[0][j] + m[r2][1] * m[1][j]) + m[r2][2] * m[2][j]) + m[r2][3] * m[3][j];
                }
                nm[4][j] = (((m[4][0] * m[0][j] + m[4][1] * m[1][j]) + m[4][2] * m[2][j]) + m[4][3] * m[3][j]) + m[4][j];
            }
            m = nm;
        }
        self.m = m;
    }
    fn tick(&mut self, c: usize, x: f32) -> f32 {
        let u = ((x + 0.35) * 0.2) as f64;
        let m = &self.m;
        let t = &mut self.s[c];
        let o = *t;
        for j in 0..4 {
            t[j] = (((o[0] * m[0][j] + o[1] * m[1][j]) + o[2] * m[2][j]) + o[3] * m[3][j]) + u * m[4][j];
        }
        let y = t[3] / 0.2f32 as f64;
        t[0] /= t[0] * t[0] + 1.0;
        self.dc[c] += (y - self.dc[c]) * 0.005;
        (y - self.dc[c]) as f32
    }
}

/// "Vowel": eight two-pole formant resonators per channel, blended between three vowel tables.
#[derive(Clone, Copy)]
struct Res {
    f: f32,
    q: f32,
    sr: f32,
    b0: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Res {
    const NEW: Res = Res { f: -1.0, q: -1.0, sr: -1.0, b0: 0.0, a1: 0.0, a2: 0.0, x1: 0.0, x2: 0.0, y1: 0.0, y2: 0.0 };
    fn design(&mut self, nf: f32, nq: f32, nsr: f32) {
        if nf == self.f && nq == self.q && nsr == self.sr {
            return;
        }
        self.f = nf;
        self.q = nq;
        self.sr = nsr;
        let w = (nf as f64 * 6.28318530717959) / nsr as f64;
        let (sn, cs) = (w.sin(), w.cos());
        self.b0 = (sn / 2.0) as f32;
        self.a1 = (cs * 2.0) as f32;
        self.a2 = (1.0 - sn / (nq as f64 * 2.0)) as f32;
        let d = sn / (nq as f64 * 2.0) + 1.0;
        self.b0 = (self.b0 as f64 / d) as f32;
        self.a1 = (self.a1 as f64 / d) as f32;
        self.a2 = (self.a2 as f64 / d) as f32;
    }
    fn tick(&mut self, x: f32) -> f32 {
        let (xo, yo) = (self.x2, self.y2);
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = (self.b0 * (x - xo) + self.a1 * self.y1) - self.a2 * yo;
        self.y1
    }
}

#[derive(Clone, Copy)]
struct Vowel {
    sr: f32,
    pos: f32,
    res: f32,
    l: [Res; 8],
    r: [Res; 8],
}

impl Vowel {
    const TABLES: [[f32; 8]; 3] = [
        [250.0, 700.0, 2500.0, 3500.0, 4200.0, 8500.0, 10000.0, 12000.0],
        [700.0, 1250.0, 2500.0, 3500.0, 4200.0, 8500.0, 10000.0, 12000.0],
        [250.0, 2500.0, 2700.0, 3500.0, 4200.0, 8500.0, 10000.0, 12000.0],
    ];
    fn new() -> Self {
        Self { sr: 44100.0, pos: 0.0, res: 0.0, l: [Res::NEW; 8], r: [Res::NEW; 8] }
    }
    fn tick(&mut self, lv: &mut f32, rv: &mut f32) {
        let scale = d_power(2.0, (self.res as f64 - 0.5) * 1.7) as f32;
        let q3 = self.pos as f64 * 3.0;
        let mut idx = q3 as i32;
        let fr = (q3 - idx as f64) as f32;
        if idx > 2 {
            idx = 0;
        }
        let (mut wa, mut wb, mut wc) = (0.0f32, 0.0f32, 0.0f32);
        match idx {
            0 => (wa, wb) = ((1.0 - fr as f64) as f32, fr),
            1 => (wb, wc) = ((1.0 - fr as f64) as f32, fr),
            2 => (wc, wa) = ((1.0 - fr as f64) as f32, fr),
            _ => {}
        }
        let (mut al, mut ar) = (0.0f32, 0.0f32);
        let t = &Self::TABLES;
        for i in 0..8 {
            let f = ((wa * t[0][i] + wb * t[1][i]) + wc * t[2][i]) * scale;
            self.l[i].design(f, 12.0, self.sr);
            self.r[i].design(f, 12.0, self.sr);
            let g = (1.0 - ((idx as f64 / 8.0) as f32) as f64) as f32;
            al += self.l[i].tick(*lv) * g;
            ar += self.r[i].tick(*rv) * g;
        }
        *lv = ((*lv as f64 * (1.0 - 1.0) + al as f64) * 0.5) as f32;
        *rv = ((*rv as f64 * (1.0 - 1.0) + ar as f64) * 0.5) as f32;
    }
}

/// "Phaser 1/2/3": all-pass SVF stages swept by a triangle LFO, a feedback tap, a blend and a
/// one-pole high pass, with three fixed presets.
#[derive(Clone, Copy)]
struct Phaser {
    sr: f32,
    mix: f32,
    rate_v: f32,
    cut: f32,
    fb: f32,
    res: f32,
    depth: f32,
    offset: f32,
    hp_v: f32,
    out_stage: usize,
    fb_stage: usize,
    sync: bool,
    inc: f32,
    phase: f32,
    fb_l: f32,
    fb_r: f32,
    st_l: [Svf; 6],
    st_r: [Svf; 6],
    hp_l: OnePole,
    hp_r: OnePole,
}

fn interp(t: &[f32], x: f32) -> f32 {
    let i = x as f64 as i32 as usize;
    let fr = x - i as f32;
    (t[i] as f64 * (1.0 - fr as f64) + (t[i + 1] * fr) as f64) as f32
}

impl Phaser {
    fn new() -> Self {
        let mut p = Self {
            sr: 44100.0,
            mix: 0.5,
            rate_v: 0.0,
            cut: 0.0,
            fb: 0.0,
            res: 0.0,
            depth: 0.0,
            offset: 0.0,
            hp_v: 0.0,
            out_stage: 0,
            fb_stage: 4,
            sync: false,
            inc: 0.0,
            phase: 0.0,
            fb_l: 0.0,
            fb_r: 0.0,
            st_l: [Svf::default(); 6],
            st_r: [Svf::default(); 6],
            hp_l: OnePole::default(),
            hp_r: OnePole::default(),
        };
        for (i, d) in [0.5f32, 0.5, 0.75, 0.5, 0.0].into_iter().enumerate() {
            p.set(i, d);
        }
        p.set_hp(300.0);
        p
    }
    fn set_rate(&mut self, rate: f64) {
        self.sr = rate as f32;
        self.set_rate_ctl(self.rate_v);
        for k in 0..6 {
            self.st_l[k].set_rate(self.sr as f64);
            self.st_r[k].set_rate(self.sr as f64);
        }
        self.hp_l.set_rate(self.sr as f64);
        self.hp_r.set_rate(self.sr as f64);
        self.set_hp(self.hp_v);
    }
    fn set_rate_ctl(&mut self, v: f32) {
        const RATES: [f32; 10] = [576.29, 26.96, 8.88, 4.0, 1.84, 0.88, 0.4, 0.147, 0.02, 1.0];
        self.rate_v = v;
        let per = interp(&RATES, (v as f64 * 7.99999) as f32);
        self.inc = (1.0 / (per * self.sr) as f64) as f32;
    }
    fn set_hp(&mut self, v: f32) {
        self.hp_v = v;
        let f = ((v * v * v * 990.0) as f64 + 10.0) as f32;
        self.hp_l.design(true, f);
        self.hp_r.design(true, f);
    }
    fn stages6(v: f32) -> i32 {
        ((v as f64).clamp(0.0, 1.0) * 6.0).round_ties_even() as i32
    }
    fn set(&mut self, i: usize, v: f32) {
        match i {
            0 => self.mix = v,
            1 => self.set_rate_ctl(v),
            2 => self.cut = v,
            3 => self.out_stage = ((Self::stages6(v) + 1).clamp(1, 6) - 1) as usize,
            4 => self.fb = (-0.728f32 as f64 + 0.728f32 as f64 * 2.0 * v as f64) as f32,
            5 => self.res = v,
            6 => self.depth = (v as f64 * 0.85) as f32,
            9 => self.offset = v,
            11 => self.set_hp(v),
            12 => self.sync = v as f64 >= 0.5,
            13 => self.fb_stage = Self::stages6(v).clamp(0, 5) as usize,
            _ => {}
        }
    }
    fn preset(&mut self, which: usize) {
        const P: [[f32; 14]; 3] = [
            [1.0, 0.0, 0.462, 0.436, 0.0, 0.5, 0.0, 0.0, 1.0, 0.0, 0.839, 0.19, 0.0, 0.63],
            [1.0, 0.0, 0.5065, 0.4166, 1.0, 0.5, 0.25, 0.0, 1.0, 0.0, 0.5, 0.19, 0.0, 0.459],
            [1.0, 0.0, 0.5, 1.0, 0.0, 0.5, 0.0, 0.0, 1.0, 0.0, 0.37, 0.0, 1.0, 1.0],
        ];
        for i in 0..14 {
            self.set(i, P[which][i]);
        }
    }
    fn stage(st: &mut [Svf; 6], fb_state: &mut f32, mut x: f32, n: usize, fb: f32, out_stage: usize, fb_stage: usize) -> f32 {
        let mut tap = 0.0;
        x += *fb_state * fb;
        for (k, s) in st.iter_mut().enumerate().take(n) {
            x = s.tick(0, x);
            if k == out_stage {
                tap = x;
            }
            if k == fb_stage {
                *fb_state = x;
            }
        }
        tap
    }
    fn sweep(&self, tri: f32) -> f32 {
        let c = (self.cut as f64 + (1.0 - self.cut as f64) * tri as f64 * self.depth as f64) as f32;
        let f = d_power(2.0, (((c as f64 * 0.925) as f32) * 10.020833) as f64) * 28.5;
        f.min(22000.0) as f32
    }
    fn tick(&mut self, l: &mut f32, r: &mut f32, bpm: f64) {
        const QS: [f32; 5] = [3.0, 1.6, 0.832, 0.5, 0.35];
        let q = interp(&QS, (self.res as f64 * 3.9999) as f32);
        if self.sync {
            let len = 1.0; // the synced length is never set by the module: 1/192 of a beat
            self.phase = (self.phase as f64 + 1.0 / ((1.0 / (bpm / 60.0)) * (len / 192.0) * self.sr as f64)) as f32;
        } else {
            self.phase += self.inc;
        }
        self.phase -= (self.phase as f64 as i64) as f32;
        let mut t = self.phase + self.offset;
        t -= (t as f64 as i64) as f32;
        let tri = if (t as f64) < 0.5 { (t as f64 * 2.0) as f32 } else { (2.0 - t as f64 * 2.0) as f32 };
        let n = 4usize.max(self.fb_stage + 1);
        let k = (1.0 / q as f64) as f32;
        let (fb, os, fs) = (self.fb, self.out_stage, self.fb_stage);
        for (side, v) in [l, r].into_iter().enumerate() {
            let f = self.sweep(tri);
            let st = if side == 0 { &mut self.st_l } else { &mut self.st_r };
            st[0].design(8, f, k, 1.0);
            let first = st[0];
            for s in st.iter_mut().take(n).skip(1) {
                (s.a1, s.a2, s.a3, s.m0, s.m1, s.m2) = (first.a1, first.a2, first.a3, first.m0, first.m1, first.m2);
            }
            let fbs = if side == 0 { &mut self.fb_l } else { &mut self.fb_r };
            let tap = Self::stage(st, fbs, *v, n, fb, os, fs);
            let w = (*v as f64 * (1.0 - self.mix as f64) + (tap * self.mix) as f64) as f32;
            *v = if side == 0 { self.hp_l.tick(0, w) } else { self.hp_r.tick(0, w) };
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Ent {
    on: bool,
    target: f32,
    cur: f32,
}

struct Filter {
    kind: i32,
    smooth: bool,
    fs: f64,
    par: [f32; 3],
    ent: [Ent; 3],
    smooth_k: f64,
    svf: Svf,
    svf_a: Svf,
    svf_b: Svf,
    one: OnePole,
    comb_l: CombLine,
    comb_r: CombLine,
    comb_cut: f32,
    comb_gain: f32,
    alt: AltSvf,
    ladder: Ladder4,
    vowel: Vowel,
    phasers: [Phaser; 3],
}

impl Filter {
    fn new() -> Self {
        Self {
            kind: 0,
            smooth: true,
            fs: 44100.0,
            par: [0.0, 0.5, 0.5],
            ent: [Ent::default(); 3],
            smooth_k: 0.0,
            svf: Svf::default(),
            svf_a: Svf::default(),
            svf_b: Svf::default(),
            one: OnePole::default(),
            comb_l: CombLine::new(),
            comb_r: CombLine::new(),
            comb_cut: 0.5,
            comb_gain: 0.0,
            alt: AltSvf::new(),
            ladder: Ladder4::new(),
            vowel: Vowel::new(),
            phasers: [Phaser::new(); 3],
        }
    }

    /// Back to a new instance's state, keeping the comb lines' memory.
    fn clear(&mut self) {
        self.kind = 0;
        self.smooth = true;
        self.par = [0.0, 0.5, 0.5];
        self.ent = [Ent::default(); 3];
        self.svf = Svf::default();
        self.svf_a = Svf::default();
        self.svf_b = Svf::default();
        self.one = OnePole::default();
        for c in [&mut self.comb_l, &mut self.comb_r] {
            c.buf.fill(0.0);
            c.w = 0;
        }
        self.comb_cut = 0.5;
        self.comb_gain = 0.0;
        self.alt = AltSvf::new();
        self.ladder = Ladder4::new();
        self.vowel = Vowel::new();
    }

    fn set_rate(&mut self, rate: f64) {
        self.fs = rate;
        self.smooth_k = 1.0 - d_power(1.0 - 0.9, 1.0 / (0.01 * rate));
        self.svf.set_rate(rate);
        self.svf_a.set_rate(rate);
        self.svf_b.set_rate(rate);
        self.one.set_rate(rate);
        self.alt.set_rate(rate);
        self.ladder.fs = rate;
        self.vowel.sr = rate as f32;
        for k in 0..3 {
            let mut ph = Phaser::new();
            ph.set_rate(44100.0);
            ph.preset(0);
            ph.set(6, 44100.0);
            ph.preset(k);
            ph.set_rate(rate);
            self.phasers[k] = ph;
        }
    }

    fn set_param(&mut self, i: usize, v: f32) {
        self.par[i] = v;
        let e = &mut self.ent[i];
        if e.on {
            e.target = v;
        } else {
            *e = Ent { on: true, target: v, cur: v };
        }
    }

    fn step_smoothers(&mut self) {
        for e in &mut self.ent {
            if e.on && e.cur != e.target {
                e.cur = (e.cur as f64 + (e.target - e.cur) as f64 * self.smooth_k) as f32;
                if ((e.cur - e.target) as f64).abs() < 0.0001 {
                    e.cur = e.target;
                }
            }
        }
    }

    fn freq(&self) -> f32 {
        let c = if self.smooth { self.ent[1].cur } else { self.par[1] };
        (d_power(2.0, (c * 10.0) as f64) * 20.0) as f32
    }

    fn res(&self) -> f32 {
        if self.smooth {
            self.ent[2].cur
        } else {
            self.par[2]
        }
    }

    /// One sample's coefficient update (after stepping the smoothers, when smoothing).
    fn design(&mut self) {
        let f = self.freq();
        let r = self.res();
        let damp = |r: f32| (1.0 - r as f64 * 0.99) as f32;
        let notch = |r: f32| (1.0 - r as f64 * 0.792) as f32;
        let gain = |r: f32| (r as f64 * 40.0 + -20.0) as f32;
        match self.kind {
            0 => self.one.design(false, f),
            1 => self.one.design(true, f),
            2 => self.svf.design(0, f, damp(r), 1.0),
            3 => self.svf.design(1, f, damp(r), 1.0),
            4 => self.svf.design(2, f, damp(r), 1.0),
            5 | 6 => {
                let q = ((1.0 / damp(r) as f64) as f32 as f64).sqrt() as f32;
                let k = (1.0 / q as f64) as f32;
                let mode = self.kind - 5;
                self.svf_a.design(mode, f, (k as f64 * 2.0) as f32, 1.0);
                self.svf_b.design(mode, f, (k as f64 * 2.0) as f32, 1.0);
            }
            7 => self.svf.design(3, f, notch(r), 1.0),
            8..=10 => self.alt.design(f, r, true),
            11 => self.ladder.design(f, r),
            12 => self.svf.design(4, f, damp(r), 1.0),
            13 | 14 => {
                let c = if self.smooth { self.ent[1].cur } else { self.par[1] };
                self.comb_cut = c;
                self.comb_gain = (r as f64 * 0.95) as f32;
            }
            15 => {
                self.vowel.pos = if self.smooth { self.ent[1].cur } else { self.par[1] };
                self.vowel.res = r;
            }
            16..=18 => {
                let c = if self.smooth { self.ent[1].cur } else { self.par[1] };
                let ph = &mut self.phasers[(self.kind - 16) as usize];
                ph.set(2, c);
                ph.set(5, r);
            }
            19 => self.svf.design(6, f, 1.0, gain(r)),
            20 => self.svf.design(7, f, 1.0, gain(r)),
            21 => self.svf.design(8, f, damp(r), 1.0),
            _ => {}
        }
    }

    fn process(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        y[..2 * n].copy_from_slice(&x[..2 * n]);
        if !(0..=21).contains(&self.kind) {
            return;
        }
        if (8..=10).contains(&self.kind) {
            let w = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]][(self.kind - 8) as usize];
            (self.alt.w_lp, self.alt.w_bp, self.alt.w_hp) = (w[0], w[1], w[2]);
        }
        if !self.smooth {
            self.design();
        }
        for i in 0..n {
            if self.smooth {
                self.step_smoothers();
                self.design();
            }
            let (l, r) = (x[2 * i], x[2 * i + 1]);
            let (ol, or) = match self.kind {
                0 | 1 => (self.one.tick(0, l), self.one.tick(1, r)),
                2..=4 | 7 | 12 | 19..=21 => (self.svf.tick(0, l), self.svf.tick(1, r)),
                5 | 6 => {
                    let a = self.svf_a.tick(0, l);
                    let b = self.svf_a.tick(1, r);
                    (self.svf_b.tick(0, a), self.svf_b.tick(1, b))
                }
                8..=10 => (self.alt.tick(0, l), self.alt.tick(1, r)),
                11 => (self.ladder.tick(0, l), self.ladder.tick(1, r)),
                13 | 14 => {
                    let d = (self.comb_cut as f64 * self.fs * 0.05f32 as f64 + 1.0) as f32;
                    let (mut l, mut r) = (l, r);
                    if self.kind == 14 {
                        l += self.comb_l.read(d) * self.comb_gain;
                        r += self.comb_r.read(d) * self.comb_gain;
                        self.comb_l.write(l);
                        self.comb_r.write(r);
                    } else {
                        self.comb_l.write(l);
                        self.comb_r.write(r);
                        l += self.comb_l.read(d) * self.comb_gain;
                        r += self.comb_r.read(d) * self.comb_gain;
                    }
                    (l, r)
                }
                15 => {
                    let (mut l, mut r) = (l, r);
                    self.vowel.tick(&mut l, &mut r);
                    (l, r)
                }
                _ => {
                    let (mut l, mut r) = (l, r);
                    self.phasers[(self.kind - 16) as usize].tick(&mut l, &mut r, 60.0);
                    (l, r)
                }
            };
            y[2 * i] = ol;
            y[2 * i + 1] = or;
        }
    }
}

// ------------------------------------------------------------------------------ amp / cabinet

const IR_LEN: usize = 2048;

/// LYNX's own cabinet impulses (textbook loudspeaker responses fitted to three numbers each):
/// family, microphone distance, channels, bass shelf dB, treble shelf dB, level.
const CAB_ROWS: [(usize, i32, i32, f64, f64, f64); 55] = [
    (1, 1, 2, -3.69, -30.00, 32.6042),
    (2, 1, 2, -11.19, -11.87, 15.2169),
    (3, 1, 2, -2.21, 2.81, 8.93861),
    (4, 1, 2, -5.97, -26.55, 30.2301),
    (0, 1, 2, 6.47, -6.32, 9.66818),
    (1, 1, 2, 15.78, 4.62, 1.34151),
    (2, 1, 2, 9.59, -0.63, 2.3084),
    (3, 1, 2, 9.58, -0.67, 3.55418),
    (4, 1, 2, 2.83, -6.37, 5.50842),
    (0, 1, 2, 10.33, 1.63, 2.42221),
    (1, 1, 2, 8.85, 1.68, 3.00338),
    (2, 1, 2, 4.45, -4.03, 4.33814),
    (3, 1, 2, 3.50, -4.29, 6.86293),
    (4, 1, 2, 8.50, 0.29, 2.6208),
    (0, 1, 2, 4.74, -2.81, 4.55958),
    (1, 1, 2, 1.27, -5.12, 7.04113),
    (2, 1, 2, 2.36, -5.08, 5.67399),
    (3, 1, 2, 1.34, -5.35, 8.24451),
    (4, 1, 2, -4.36, -10.78, 11.0835),
    (0, 0, 1, 13.62, 1.89, 1.61294),
    (0, 1, 1, 10.28, 1.53, 2.66555),
    (0, 2, 1, 9.98, 1.61, 2.68814),
    (0, 3, 1, 5.60, -0.49, 4.39201),
    (0, 4, 1, -1.61, -7.22, 8.37918),
    (0, 5, 1, -9.70, -14.45, 17.0215),
    (0, 0, 2, 5.69, -18.39, 26.4796),
    (2, 0, 2, 3.92, -7.50, 7.67049),
    (4, 0, 2, 5.98, -0.18, 3.67146),
    (1, 0, 2, -3.46, -10.52, 9.15507),
    (3, 0, 2, -3.19, -8.96, 17.4863),
    (0, 0, 2, -22.47, -10.75, 8.69237),
    (2, 0, 2, -4.63, -25.84, 26.3743),
    (4, 0, 2, -0.98, -30.00, 39.1933),
    (1, 0, 2, -9.30, -23.96, 39.3926),
    (3, 0, 2, -4.17, -30.00, 41.4716),
    (0, 0, 2, 18.81, 7.87, 1.55075),
    (1, 0, 2, 14.11, 5.72, 2.00864),
    (2, 0, 2, 11.85, -0.67, 2.63024),
    (3, 0, 2, 12.88, 3.51, 2.61272),
    (4, 0, 2, 16.70, 7.35, 1.29714),
    (0, 0, 2, 11.41, -4.99, 4.11132),
    (1, 0, 2, -2.03, -13.83, 8.92196),
    (2, 0, 2, 5.64, -6.62, 3.97701),
    (3, 0, 2, 10.47, -0.45, 4.95088),
    (4, 0, 2, 7.16, -2.98, 2.79506),
    (0, 0, 2, 4.19, -9.19, 6.00898),
    (1, 0, 2, 8.53, -1.27, 3.09717),
    (2, 0, 2, -3.49, -25.30, 14.3274),
    (3, 0, 2, -7.63, -21.21, 12.3534),
    (4, 0, 2, -4.28, -27.81, 19.6638),
    (0, 0, 2, 1.91, -21.05, 13.6201),
    (1, 0, 2, 5.13, -17.59, 8.89478),
    (2, 0, 2, -0.98, -24.40, 13.7908),
    (3, 0, 2, -3.36, -19.83, 13.0676),
    (4, 0, 2, -4.26, -30.00, 19.2704),
];

/// The output level of each table entry (the module's own table; 0 for the headings).
const CAB_LEVELS: [f32; 59] = [
    0.0, 0.026, 0.1, 0.08, 0.058, 0.086, 0.15, 0.136, 0.128, 0.1, 0.16, 0.128, 0.12, 0.1, 0.13, 0.12, 0.1, 0.12, 0.102, 0.1, 0.0, 0.158, 0.13, 0.13,
    0.11, 0.096, 0.088, 0.0, 0.026, 0.13, 0.12, 0.2, 0.07, 0.172, 0.068, 0.025, 0.056, 0.024, 0.0, 0.104, 0.12, 0.102, 0.138, 0.12, 0.08, 0.12, 0.136,
    0.108, 0.148, 0.124, 0.14, 0.08, 0.11, 0.056, 0.052, 0.076, 0.064, 0.092, 0.064,
];

/// The cabinet row of an impulse table entry (the headings at 0, 20, 27, 38 have none).
fn cab_row(impulse: i32) -> Option<usize> {
    match impulse {
        1..=19 => Some((impulse - 1) as usize),
        21..=26 => Some((19 + impulse - 21) as usize),
        28..=37 => Some((25 + impulse - 28) as usize),
        39..=58 => Some((35 + impulse - 39) as usize),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Bq {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Bq {
    /// RBJ cookbook: h high pass, l low pass, L low shelf, s high shelf, p peak.
    fn make(kind: u8, f0: f64, q: f64, db: f64) -> Bq {
        let fs = 44100.0;
        let a = 10f64.powf(db / 40.0);
        let w = std::f64::consts::TAU * f0 / fs;
        let (c, s) = (w.cos(), w.sin());
        let al = s / (2.0 * q);
        let (b, aa) = match kind {
            b'h' => ([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + al, -2.0 * c, 1.0 - al]),
            b'l' => ([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + al, -2.0 * c, 1.0 - al]),
            b'L' => {
                let sq = 2.0 * a.sqrt() * al;
                (
                    [a * ((a + 1.0) - (a - 1.0) * c + sq), 2.0 * a * ((a - 1.0) - (a + 1.0) * c), a * ((a + 1.0) - (a - 1.0) * c - sq)],
                    [(a + 1.0) + (a - 1.0) * c + sq, -2.0 * ((a - 1.0) + (a + 1.0) * c), (a + 1.0) + (a - 1.0) * c - sq],
                )
            }
            b's' => {
                let sq = 2.0 * a.sqrt() * al;
                (
                    [a * ((a + 1.0) + (a - 1.0) * c + sq), -2.0 * a * ((a - 1.0) + (a + 1.0) * c), a * ((a + 1.0) + (a - 1.0) * c - sq)],
                    [(a + 1.0) - (a - 1.0) * c + sq, 2.0 * ((a - 1.0) - (a + 1.0) * c), (a + 1.0) - (a - 1.0) * c - sq],
                )
            }
            _ => ([1.0 + al * a, -2.0 * c, 1.0 - al * a], [1.0 + al / a, -2.0 * c, 1.0 - al / a]),
        };
        Bq { b0: b[0] / aa[0], b1: b[1] / aa[0], b2: b[2] / aa[0], a1: aa[1] / aa[0], a2: aa[2] / aa[0] }
    }
    fn run(&self, x: &mut [f64]) {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for v in x.iter_mut() {
            let y = self.b0 * *v + self.b1 * x1 + self.b2 * x2 - self.a1 * y1 - self.a2 * y2;
            x2 = x1;
            x1 = *v;
            y2 = y1;
            y1 = y;
            *v = y;
        }
    }
}

/// One microphone of a cabinet row; side −1 / +1 = the left / right one of a stereo pair.
fn speaker(row: usize, side: i32) -> Vec<f32> {
    // (hp, hpQ, scoop, scoop dB, presence, presence dB, notch) of the five speaker families
    const FAMILIES: [[f64; 7]; 5] = [
        [95.0, 1.1, 500.0, -3.0, 2400.0, 4.0, 1.7],
        [80.0, 0.9, 650.0, -2.0, 2000.0, 3.0, 1.9],
        [75.0, 1.3, 420.0, -4.0, 2800.0, 5.0, 1.6],
        [120.0, 0.8, 800.0, -1.5, 1800.0, 3.0, 2.1],
        [70.0, 1.4, 350.0, -3.5, 3200.0, 4.5, 1.8],
    ];
    let (family, distance, _, low_db, shelf_db, scale) = CAB_ROWS[row];
    let f = FAMILIES[family % 5];
    let mut x = vec![0.0f64; IR_LEN];
    x[0] = 1.0;
    let notch = f[6] * f[4] * (1.0 + 0.06 * side as f64);
    for q in [
        Bq::make(b'h', f[0], f[1], 0.0),
        Bq::make(b'p', f[2], 0.9, f[3]),
        Bq::make(b'p', f[4], 1.4, f[5]),
        Bq::make(b'p', notch, 3.0, -8.0),
        Bq::make(b'L', 250.0, 0.7071, low_db),
        Bq::make(b's', 1500.0, 0.7071, shelf_db),
        Bq::make(b'l', 12000.0, 0.5412, 0.0),
        Bq::make(b'l', 12000.0, 1.3066, 0.0),
    ] {
        q.run(&mut x);
    }
    let mut y = x.clone();
    if distance > 0 {
        let dd = distance as f64;
        let ms = [1.1 + 2.2 * dd, 3.0 + 4.1 * dd, 5.5 + 6.3 * dd];
        let g = [0.08 * dd, 0.06 * dd, 0.045 * dd];
        for k in 0..3 {
            let d = (ms[k] * (1.0 + 0.11 * side as f64 * (k + 1) as f64) * 44100.0 / 1000.0).round() as usize;
            if d > 0 && d < IR_LEN {
                for i in d..IR_LEN {
                    y[i] += g[k] * x[i - d];
                }
            }
        }
    }
    const FADE: usize = 512;
    (0..IR_LEN)
        .map(|i| {
            let mut v = y[i] * scale;
            if i >= IR_LEN - FADE {
                v *= 0.5 + 0.5 * (std::f64::consts::PI * (i - (IR_LEN - FADE)) as f64 / (FADE - 1) as f64).cos();
            }
            v as f32
        })
        .collect()
}

/// Every cabinet impulse (left, right), made once.
fn cabinets() -> &'static Vec<(Vec<f32>, Vec<f32>)> {
    static C: OnceLock<Vec<(Vec<f32>, Vec<f32>)>> = OnceLock::new();
    C.get_or_init(|| {
        (0..CAB_ROWS.len())
            .map(|r| {
                if CAB_ROWS[r].2 > 1 {
                    (speaker(r, -1), speaker(r, 1))
                } else {
                    let m = speaker(r, 0);
                    (m.clone(), m)
                }
            })
            .collect()
    })
}

const PART: usize = 128;
const PARTS: usize = IR_LEN / PART;
const BINS: usize = PART + 1;

/// The spectra of every impulse's partitions 1.. (partition 0 runs directly), per channel.
fn cab_spectra() -> &'static Vec<[Vec<Complex<f32>>; 2]> {
    static S: OnceLock<Vec<[Vec<Complex<f32>>; 2]>> = OnceLock::new();
    S.get_or_init(|| {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(2 * PART);
        cabinets()
            .iter()
            .map(|(l, r)| {
                [l, r].map(|ir| {
                    let mut out = vec![Complex::default(); PARTS * BINS];
                    for k in 1..PARTS {
                        let mut buf = vec![0.0f32; 2 * PART];
                        buf[..PART].copy_from_slice(&ir[k * PART..(k + 1) * PART]);
                        fft.process(&mut buf, &mut out[k * BINS..(k + 1) * BINS]).ok();
                    }
                    out
                })
            })
            .collect()
    })
}

/// Zero-latency uniformly partitioned convolution: partition 0 directly, the others through a
/// frequency-domain delay line of overlap-save blocks.
struct Convolver {
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    row: Option<usize>,
    hist: [Vec<f32>; 2],
    blk: [Vec<f32>; 2],
    prev: [Vec<f32>; 2],
    fdl: [Vec<Complex<f32>>; 2],
    head: usize,
    tail: [Vec<f32>; 2],
    pos: usize,
    tmp: Vec<f32>,
    acc: Vec<Complex<f32>>,
    scratch_f: Vec<Complex<f32>>,
    scratch_i: Vec<Complex<f32>>,
}

impl Convolver {
    fn new() -> Self {
        let mut p = RealFftPlanner::<f32>::new();
        let fwd = p.plan_fft_forward(2 * PART);
        let inv = p.plan_fft_inverse(2 * PART);
        let (sf, si) = (fwd.make_scratch_vec(), inv.make_scratch_vec());
        cab_spectra();
        Self {
            fwd,
            inv,
            row: None,
            hist: [vec![0.0; 2 * PART], vec![0.0; 2 * PART]],
            blk: [vec![0.0; PART], vec![0.0; PART]],
            prev: [vec![0.0; PART], vec![0.0; PART]],
            fdl: [vec![Complex::default(); PARTS * BINS], vec![Complex::default(); PARTS * BINS]],
            head: 0,
            tail: [vec![0.0; PART], vec![0.0; PART]],
            pos: 0,
            tmp: vec![0.0; 2 * PART],
            acc: vec![Complex::default(); BINS],
            scratch_f: sf,
            scratch_i: si,
        }
    }
    fn clear(&mut self) {
        for c in 0..2 {
            self.hist[c].fill(0.0);
            self.blk[c].fill(0.0);
            self.prev[c].fill(0.0);
            self.fdl[c].fill(Complex::default());
            self.tail[c].fill(0.0);
        }
        self.head = 0;
        self.pos = 0;
    }
    fn tick(&mut self, x: [f32; 2]) -> [f32; 2] {
        let Some(row) = self.row else { return x };
        let ir = &cabinets()[row];
        let mut out = [0.0f32; 2];
        for c in 0..2 {
            let h = if c == 0 { &ir.0 } else { &ir.1 };
            // history doubled so the last PART inputs are contiguous
            let hp = self.pos;
            self.hist[c][hp] = x[c];
            self.hist[c][hp + PART] = x[c];
            let mut acc = 0.0f64;
            let base = hp + PART;
            for j in 0..PART {
                acc += h[j] as f64 * self.hist[c][base - j] as f64;
            }
            out[c] = (acc + self.tail[c][self.pos] as f64) as f32;
            self.blk[c][self.pos] = x[c];
        }
        self.pos += 1;
        if self.pos == PART {
            self.pos = 0;
            self.block(row);
        }
        out
    }
    /// A block is complete: its spectrum into the delay line, and the tail of the next block.
    fn block(&mut self, row: usize) {
        self.head = (self.head + 1) % PARTS;
        let spectra = &cab_spectra()[row];
        let scale = 1.0 / (2 * PART) as f32;
        for c in 0..2 {
            self.tmp[..PART].copy_from_slice(&self.prev[c]);
            self.tmp[PART..].copy_from_slice(&self.blk[c]);
            self.prev[c].copy_from_slice(&self.blk[c]);
            let at = self.head * BINS;
            self.fwd.process_with_scratch(&mut self.tmp, &mut self.fdl[c][at..at + BINS], &mut self.scratch_f).ok();
            self.acc.fill(Complex::default());
            for k in 1..PARTS {
                let j = (self.head + PARTS + 1 - k) % PARTS * BINS;
                let hk = &spectra[c][k * BINS..(k + 1) * BINS];
                for b in 0..BINS {
                    self.acc[b] += hk[b] * self.fdl[c][j + b];
                }
            }
            self.acc[0].im = 0.0;
            self.acc[PART].im = 0.0;
            self.inv.process_with_scratch(&mut self.acc, &mut self.tmp, &mut self.scratch_i).ok();
            for i in 0..PART {
                self.tail[c][i] = self.tmp[PART + i] * scale;
            }
        }
    }
}

/// FL's stereo gain matrix at centre pan with a separation (> 0 merges, < 0 separates).
fn gain_matrix(gain: f32, sep: f32) -> [f32; 4] {
    if sep == 0.0 {
        return [gain, gain, 0.0, 0.0];
    }
    if gain == 0.0 {
        return [0.0; 4];
    }
    let a = std::f64::consts::FRAC_PI_4;
    let g = (gain * std::f32::consts::SQRT_2) as f64;
    let (m0, m1) = ((a.cos() * g) as f32, (a.sin() * g) as f32);
    let k = if sep > 0.0 { ((sep as f64 * 5f64.ln()).exp() - 1.0) as f32 * 0.25 } else { sep };
    let f = k.min(1.0);
    [m0 * (1.0 - f * 0.5), m1 * (1.0 - f * 0.5), m0 * f * 0.5, m1 * f * 0.5]
}

fn ramp(cur: &mut f32, target: f32, n: usize, max_step: f32) -> (f32, f32) {
    let start = *cur;
    let mut inc = target - start;
    if inc != 0.0 {
        *cur = target;
        inc /= n as f32;
        if inc.abs() > max_step {
            inc = max_step.copysign(inc);
            *cur = start + inc * n as f32;
            if cur.abs() < TINY as f32 {
                *cur = 0.0;
                inc = -start / n as f32;
            }
        }
    }
    (start, inc)
}

/// dst (= or +=) src × matrix, ramped per sample in pairs.
fn apply_matrix(src: &[f32], dst: &mut [f32], n: usize, m0: [f32; 4], inc: [f32; 4], add: bool) {
    let put = |d: &mut f32, v: f32| *d = if add { v + *d } else { v };
    let mut m = m0;
    if inc == [0.0; 4] {
        if m[2] == 0.0 && m[3] == 0.0 {
            if m[0] == 0.0 && m[1] == 0.0 {
                if !add {
                    dst[..2 * n].fill(0.0);
                }
                return;
            }
            for i in 0..n {
                put(&mut dst[2 * i], src[2 * i] * m[0]);
                put(&mut dst[2 * i + 1], src[2 * i + 1] * m[1]);
            }
            return;
        }
        for i in 0..n {
            let (a, b) = (src[2 * i], src[2 * i + 1]);
            put(&mut dst[2 * i], a * m[0] + b * m[2]);
            put(&mut dst[2 * i + 1], b * m[1] + a * m[3]);
        }
        return;
    }
    let mut i = 0;
    while i + 1 < n {
        let m1: [f32; 4] = std::array::from_fn(|k| m[k] + inc[k]);
        let (a, b) = (src[2 * i], src[2 * i + 1]);
        put(&mut dst[2 * i], a * m[0] + b * m[2]);
        put(&mut dst[2 * i + 1], b * m[1] + a * m[3]);
        let (a, b) = (src[2 * i + 2], src[2 * i + 3]);
        put(&mut dst[2 * i + 2], a * m1[0] + b * m1[2]);
        put(&mut dst[2 * i + 3], b * m1[1] + a * m1[3]);
        m = std::array::from_fn(|k| m1[k] + inc[k]);
        i += 2;
    }
    if i < n {
        let (a, b) = (src[2 * i], src[2 * i + 1]);
        put(&mut dst[2 * i], a * m[0] + b * m[2]);
        put(&mut dst[2 * i + 1], b * m[1] + a * m[3]);
    }
}

struct Cab {
    level: f32,
    fs: f64,
    conv: Convolver,
    m_in: [f32; 4],
    m_out: [f32; 4],
    m_in_now: [f32; 4],
    m_out_now: [f32; 4],
    count: i64,
    buf: Vec<f32>,
}

impl Cab {
    fn new() -> Self {
        Self { level: 0.1, fs: 44100.0, conv: Convolver::new(), m_in: [0.0; 4], m_out: [0.0; 4], m_in_now: [0.0; 4], m_out_now: [0.0; 4], count: 0, buf: vec![0.0; 2 * MAX_BLOCK] }
    }
    fn setup(&mut self, rate: f64, impulse: i32, sep_in: i32, sep_out: i32) {
        self.fs = rate;
        self.conv.clear();
        self.conv.row = cab_row(impulse);
        let l = CAB_LEVELS[impulse.clamp(0, 58) as usize];
        self.level = if l > 0.0 { l } else { 0.1 };
        self.count = IR_LEN as i64;
        self.m_in_now = [0.0; 4];
        self.m_out_now = [0.0; 4];
        self.set_separation(sep_in, sep_out);
    }
    fn set_separation(&mut self, sep_in: i32, sep_out: i32) {
        self.m_in = gain_matrix(1.0, sep_in as f32 * 0.001);
        self.m_out = gain_matrix((44100.0 / self.fs) as f32, sep_out as f32 * 0.001);
    }
    fn process(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        if self.conv.row.is_none() {
            y[..2 * n].copy_from_slice(&x[..2 * n]);
            return;
        }
        let silent = x[..2 * n].iter().all(|v| v.abs() <= 9.99999997e-07);
        if !silent {
            self.count = IR_LEN as i64;
        } else {
            self.count -= n as i64;
        }
        if !(-(n as i64) < self.count) {
            self.count = 0;
            y[..2 * n].copy_from_slice(&x[..2 * n]);
            self.m_in_now = self.m_in;
            self.m_out_now = self.m_out;
            return;
        }
        let max_step = ((44100.0 / self.fs) * 0.001) as f32;
        let mut st = [0.0f32; 4];
        let mut inc = [0.0f32; 4];
        for k in 0..4 {
            (st[k], inc[k]) = ramp(&mut self.m_in_now[k], self.m_in[k], n, max_step);
        }
        let mut buf = std::mem::take(&mut self.buf);
        apply_matrix(x, &mut buf, n, st, inc, false);
        for i in 0..n {
            let o = self.conv.tick([buf[2 * i], buf[2 * i + 1]]);
            buf[2 * i] = o[0];
            buf[2 * i + 1] = o[1];
        }
        y[..2 * n].fill(0.0); // the dry path of this module is always at 0
        for k in 0..4 {
            (st[k], inc[k]) = ramp(&mut self.m_out_now[k], self.m_out[k], n, max_step);
        }
        apply_matrix(&buf, y, n, st, inc, true);
        for v in y[..2 * n].iter_mut() {
            *v *= self.level;
        }
        self.buf = buf;
    }
}

/// The DC blocker after a distortion module.
#[derive(Clone, Copy)]
struct DcBlocker {
    a: f32,
    b: f32,
    s: [f64; 2],
    v: [f64; 2],
}

impl DcBlocker {
    fn process(&mut self, y: &mut [f32], n: usize) {
        let (a, b) = (self.a as f64, self.b as f64);
        for c in 0..2 {
            let (mut s, mut v) = (self.s[c], self.v[c]);
            for i in 0..n {
                let x = y[2 * i + c] as f64;
                v += (x - s) * a;
                s += v;
                v *= b;
                y[2 * i + c] = (x - s) as f32;
            }
            let tiny = |z: f64| if z.abs() <= TINY { 0.0 } else { z };
            self.s[c] = tiny(s);
            self.v[c] = tiny(v);
        }
    }
}

// ------------------------------------------------------------------------------ module

/// The settings that rebuild a module when they change.
#[derive(Clone, Copy, PartialEq)]
struct Setup {
    kind: i32,
    algorithm: i32,
    filter: i32,
    impulse: i32,
    oversample: i32,
    smooth: bool,
}

struct Module {
    setup: Option<Setup>,
    remove_dc: bool,
    bypass: bool,
    p: [i32; 49],
    fs: f64,
    dist: Distortion,
    filt: Filter,
    cab: Cab,
    dc: DcBlocker,
    up: [HalfBand; MAX_OS],
    down: [HalfBand; MAX_OS],
    s1: Vec<f32>,
    s2: Vec<f32>,
    hi: Vec<f32>,
    tmp: Vec<f32>,
}

impl Module {
    fn new() -> Self {
        let m = 2 * MAX_FRAMES;
        Self {
            setup: None,
            remove_dc: true,
            bypass: false,
            p: MODULE_DEFAULTS,
            fs: 44100.0,
            dist: Distortion::new(),
            filt: Filter::new(),
            cab: Cab::new(),
            dc: DcBlocker { a: 0.0, b: 0.96, s: [0.0; 2], v: [0.0; 2] },
            up: [HalfBand::default(); MAX_OS],
            down: [HalfBand::default(); MAX_OS],
            s1: vec![0.0; m],
            s2: vec![0.0; m],
            hi: vec![0.0; m],
            tmp: vec![0.0; m],
        }
    }

    fn factor(&self) -> usize {
        1 << self.setup.map_or(0, |s| s.oversample)
    }

    fn overs(&self) -> bool {
        self.setup.is_some_and(|s| s.oversample > 0 && (s.kind == 0 || s.kind == 1))
    }

    /// A newly loaded state (smoothers start from rest).
    fn configure(&mut self, s: Setup) {
        self.setup = Some(s);
        self.up = [HalfBand::default(); MAX_OS];
        self.down = [HalfBand::default(); MAX_OS];
        self.dc = DcBlocker { a: ((44100.0 / self.fs) * 2.2834999999999997e-05) as f32, b: 0.96, s: [0.0; 2], v: [0.0; 2] };
        let f = self.factor();
        self.dist.clear();
        self.dist.set_rate(self.fs, f as i32);
        self.dist.p.copy_from_slice(&self.p[..36]);
        self.dist.set_algorithm(s.algorithm);
        self.filt.clear();
        self.filt.set_rate(self.fs * f as f64);
        self.filt.set_param(1, 0.5);
        self.filt.set_param(2, 0.5);
        self.filt.kind = s.filter;
        self.filt.smooth = s.smooth;
        self.filt.set_param(1, (self.p[39] as f64 / 10000.0) as f32);
        self.filt.set_param(2, (self.p[40] as f64 / 10000.0) as f32);
        if s.kind == 3 {
            self.cab.setup(self.fs, s.impulse, self.p[41], self.p[42]);
        }
    }

    /// A control moved on the running module.
    fn set_control(&mut self, c: usize, v: i32) {
        if self.p[c] == v {
            return;
        }
        self.p[c] = v;
        match c {
            0..=35 => self.dist.set_param(c, v),
            39 | 40 => self.filt.set_param(c - 38, (v as f64 / 10000.0) as f32),
            41 | 42 => self.cab.set_separation(self.p[41], self.p[42]),
            _ => {}
        }
    }

    fn process(&mut self, x: &mut [f32], n: usize) {
        let Some(s) = self.setup else { return };
        if self.bypass || n == 0 {
            return;
        }
        let gin = (self.p[36] as f64 / 5000.0) as f32;
        let mix = self.p[37] as f64 / 10000.0;
        let gout = (self.p[38] as f64 / 5000.0) as f32;
        let ovs = self.overs();
        let m = if ovs { n * self.factor() } else { n };
        let mut hi = std::mem::take(&mut self.hi);
        let mut tmp = std::mem::take(&mut self.tmp);
        let mut s1 = std::mem::take(&mut self.s1);
        let mut s2 = std::mem::take(&mut self.s2);
        if ovs {
            let k = s.oversample as usize;
            let mut cur = n;
            for st in 0..k {
                // the last stage lands in hi
                let to_hi = (k - 1 - st) % 2 == 0;
                if st == 0 {
                    let dst = if to_hi { &mut hi } else { &mut tmp };
                    self.up[st].up(x, dst, cur);
                } else if to_hi {
                    self.up[st].up(&tmp, &mut hi, cur);
                } else {
                    self.up[st].up(&hi, &mut tmp, cur);
                }
                cur *= 2;
            }
        }
        {
            let w: &mut [f32] = if ovs { &mut hi } else { &mut *x };
            for i in 0..2 * m {
                s1[i] = w[i] * gin;
            }
            s2[..2 * m].copy_from_slice(&s1[..2 * m]);
            match s.kind {
                0 => self.dist.process(&mut s1, w, m),
                1 => self.filt.process(&s1, w, m),
                3 => self.cab.process(&s1, w, m),
                _ => {} // the chorus is not ported: the input stays
            }
            let (dry_g, wet_g) = ((1.0 - mix) as f32, mix as f32);
            for i in 0..2 * m {
                let v = 0.0 + s2[i] * dry_g;
                w[i] = (w[i] * wet_g + v) * gout;
            }
        }
        if ovs {
            let k = s.oversample as usize;
            let mut cur = m;
            for st in 0..k {
                cur /= 2;
                if st + 1 == k {
                    let src = if st % 2 == 0 { &hi } else { &tmp };
                    self.down[st].down(src, x, cur);
                } else if st % 2 == 0 {
                    self.down[st].down(&hi, &mut tmp, cur);
                } else {
                    self.down[st].down(&tmp, &mut hi, cur);
                }
            }
        }
        if s.kind == 0 && self.remove_dc {
            self.dc.process(x, n);
        }
        self.hi = hi;
        self.tmp = tmp;
        self.s1 = s1;
        self.s2 = s2;
    }
}

// ------------------------------------------------------------------------------ the device

struct Wrecker {
    fs: f64,
    mods: Vec<Module>,
    lr: Vec<f32>,
}

impl Wrecker {
    fn new() -> Self {
        Self { fs: 44100.0, mods: (0..MODULES).map(|_| Module::new()).collect(), lr: vec![0.0; 2 * MAX_BLOCK] }
    }

    fn apply(&mut self, p: &[f32]) {
        let fs = self.fs;
        for (m, md) in self.mods.iter_mut().enumerate() {
            let b = m * PER_MODULE;
            let kind = p[b].round() as i32 - 1;
            md.remove_dc = p[b + 5] > 0.5;
            md.bypass = p[b + 7] > 0.5;
            if kind < 0 {
                md.setup = None;
                continue;
            }
            for (k, &(c, ..)) in CONTROLS.iter().enumerate() {
                let v = p[b + SETUP + k].round() as i32;
                if md.setup.is_some() {
                    md.set_control(c, v);
                } else {
                    md.p[c] = v;
                }
            }
            let s = Setup { kind, algorithm: p[b + 1].round() as i32, filter: p[b + 2].round() as i32, impulse: p[b + 3].round() as i32, oversample: p[b + 4].round() as i32, smooth: p[b + 6] > 0.5 };
            if md.setup != Some(s) || md.fs != fs {
                md.fs = fs;
                md.configure(s);
            }
        }
    }
}

impl Dsp for Wrecker {
    fn reset(&mut self, sr: f32) {
        self.fs = if sr > 0.0 { sr as f64 } else { 44100.0 };
        for m in &mut self.mods {
            m.setup = None; // rebuilt at the next block
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        self.apply(cx.p);
        let clip = cx.p[CLIP] > 0.5;
        let [l, r] = output;
        let n = l.len().min(r.len());
        let mut pos = 0;
        while pos < n {
            let m = MAX_BLOCK.min(n - pos);
            for i in 0..m {
                self.lr[2 * i] = input[0][pos + i];
                self.lr[2 * i + 1] = input[1][pos + i];
            }
            for md in &mut self.mods {
                md.process(&mut self.lr, m);
            }
            if clip {
                soft_clip_block(&mut self.lr[..2 * m], 0.78125);
            }
            for i in 0..m {
                l[pos + i] = self.lr[2 * i];
                r[pos + i] = self.lr[2 * i + 1];
            }
            pos += m;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(set: &[(&str, f32)], hz: f32, amp: f32) -> Vec<Vec<f32>> {
        let input = crate::plugins::builtin::tests::sine(hz, 1.0, amp, 48000);
        crate::plugins::builtin::tests::render("karvus.wrecker", set, &input).channels
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0f32, |m, v| {
            assert!(v.is_finite());
            m.max(v.abs())
        })
    }

    /// Every algorithm, filter type and cabinet runs finite and audible, with and without
    /// oversampling; the clipper holds a hot sine under 1.
    #[test]
    fn wrecker_modules() {
        for a in 0..18 {
            for os in [0.0, 2.0] {
                let out = run(&[("M1 algorithm", a as f32), ("M1 oversampling", os)], 220.0, 0.5);
                let pk = peak(&out[0]);
                assert!(pk > 0.005 && pk < 4.0, "algorithm {a} os {os}: peak {pk}");
            }
        }
        for f in 0..22 {
            let out = run(&[("M1 type", 2.0), ("M1 filter", f as f32), ("M1 cutoff", 7000.0)], 220.0, 0.5);
            let pk = peak(&out[1]);
            assert!(pk > 0.005 && pk < 4.0, "filter {f}: peak {pk}");
        }
        for imp in [1.0, 21.0, 30.0, 58.0] {
            let out = run(&[("M1 type", 4.0), ("M1 impulse", imp)], 220.0, 0.5);
            let pk = peak(&out[0][24000..]);
            assert!(pk > 0.005 && pk < 4.0, "impulse {imp}: peak {pk}");
        }
        let out = run(&[("M1 type", 0.0)], 220.0, 3.0);
        let pk = peak(&out[0]);
        assert!(pk <= 1.0 && pk > 0.78, "clipper peak {pk}");
        let out = run(&[("M1 type", 0.0), ("Clipper", 0.0)], 220.0, 0.5);
        assert!((peak(&out[0]) - 0.5).abs() < 1e-3, "an empty rack passes");
    }

    /// A low pass 12 at its lowest cutoff (20 Hz) takes a 2 kHz sine far down.
    #[test]
    fn wrecker_low_pass() {
        let out = run(&[("M1 type", 2.0), ("M1 filter", 2.0), ("M1 cutoff", 0.0), ("M1 resonance", 0.0), ("Clipper", 0.0)], 2000.0, 0.5);
        let pk = peak(&out[0][24000..]);
        assert!(pk < 0.01, "2 kHz through a 20 Hz low pass: {pk}");
    }

    /// The convolver matches a direct convolution with the impulse.
    #[test]
    fn convolver_is_exact() {
        let mut c = Convolver::new();
        c.row = Some(3);
        let ir = &cabinets()[3].0;
        let n = 3000;
        let x: Vec<f32> = (0..n).map(|i| ((i * 7919 % 113) as f32 / 113.0) - 0.5).collect();
        let y: Vec<f32> = x.iter().map(|&v| c.tick([v, v])[0]).collect();
        for i in (0..n).step_by(97) {
            let want: f64 = (0..=i.min(IR_LEN - 1)).map(|j| ir[j] as f64 * x[i - j] as f64).sum();
            assert!((y[i] as f64 - want).abs() < 1e-3 * (1.0 + want.abs()), "sample {i}: {} vs {want}", y[i]);
        }
    }

    /// An FL state with one filter module maps onto its parameters.
    #[test]
    fn wrecker_state() {
        let mut d = Vec::new();
        for v in [5i32, 1, 4, 1, 0, 2] {
            d.extend(v.to_le_bytes());
        }
        d.extend([1u8, 0]);
        d.extend(7i32.to_le_bytes());
        d.push(1);
        d.extend(5i32.to_le_bytes());
        let mut ctl = MODULE_DEFAULTS;
        ctl[39] = 2500;
        ctl[37] = 8000;
        for v in ctl {
            d.extend(v.to_le_bytes());
        }
        d.extend(0i32.to_le_bytes());
        d.extend(0i32.to_le_bytes());
        d.push(0);
        let (id, p) = super::super::from_state("Distructor", &d).unwrap();
        assert_eq!(id, "karvus.wrecker");
        assert_eq!(&p[..8], &[2.0, 0.0, 7.0, 5.0, 2.0, 1.0, 1.0, 0.0]);
        let at = |name: &str| p[P.iter().position(|q| q.name == name).unwrap()];
        assert_eq!(at("M1 cutoff"), 2500.0);
        assert_eq!(at("M1 mix"), 8000.0);
        assert_eq!(at("M2 type"), 0.0);
        assert_eq!(at("Clipper"), 0.0);
    }
}
