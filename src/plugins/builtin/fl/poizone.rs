// SPDX-License-Identifier: AGPL-3.0-or-later
//! Viper: a two-oscillator virtual analog synth compatible with FL Studio's PoiZone. Ported
//! from LYNX SHARE (src/core/PoiZone.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a
//! clean-room rebuild. Per 64-sample chunk: parameter smoothers, the voice pool (unison,
//! poly / mono, glide modes, octaver, drift), two envelopes, a per-voice LFO, then the voices
//! at 8x oversampling (saw / pulse, hard sync, ring, noise, soft clip, a 4-pole filter, DC
//! blocker), the decimator, the 16-step gate, two 12 kHz shelves, a three-line chorus, a stereo
//! tape delay, the arpeggiator and the master gain. Voices render one at a time here (FL's SSE
//! path runs four lanes, with its own noise order); each instance has its own random numbers.

use crate::dsp::effects::{choice, ftext, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};

const VOICES: usize = 1024;
const CHUNK: usize = 64;
const FL_PARAMS: usize = 156;
const TINY: f32 = 9.999_999_7e-10;

fn fl(x: f32) -> f32 {
    if x < TINY && x > -TINY {
        0.0
    } else {
        x
    }
}

fn lcg(s: u32) -> u32 {
    s.wrapping_mul(0x0bb3_8435).wrapping_add(0x3619_636b)
}

fn powf32(a: f32, b: f32) -> f32 {
    (a as f64).powf(b as f64) as f32
}

fn clampf(x: f32, lo: f32, hi: f32) -> f32 {
    if x <= lo {
        lo
    } else if x >= hi {
        hi
    } else {
        x
    }
}

fn u01(r: u32) -> f32 {
    r as f32 * 2.328_306_4e-10
}

/// Truncation toward zero; out of range or NaN gives i32::MIN.
fn i32t(x: f64) -> i32 {
    if x.is_nan() || !(-2147483648.0..2147483648.0).contains(&x) {
        i32::MIN
    } else {
        x as i32
    }
}

// ------------------------------------------------------------------------------ parameters

/// How a device parameter maps to FL's float: as it is, a selector (index / scale), a
/// semitone value (-24..24), or a gate step on / off (FL: 1 lets the sound through).
#[derive(Clone, Copy)]
enum Map {
    Raw,
    Sel(f32),
    Semis,
    Step,
}

fn ms_text(lo: f32, hi: f32) -> impl Fn(f32) -> String {
    move |v| {
        let t = clampf(((v * v) * (v * v)) * (hi - lo) + lo, lo, hi);
        if t < 1000.0 {
            format!("{t:.0} ms")
        } else {
            format!("{:.2} s", t / 1000.0)
        }
    }
}

macro_rules! ms {
    ($lo:expr, $hi:expr) => {
        |v| ms_text($lo, $hi)(v)
    };
}

fn pct(v: f32) -> String {
    format!("{}%", (v * 100.0).round() as i32)
}

fn bip(v: f32) -> String {
    format!("{:+}%", ((v * 2.0 - 1.0) * 100.0).round() as i32)
}

const DIVS: &[&str] = &["1/2", "1", "2", "3", "4", "8", "16"];

/// FL index, mapping and the device parameter, in the order the panel shows them.
const TABLE: &[(usize, Map, ParamDesc)] = &[
    (0, Map::Raw, toggle("Osc A pulse", false)),
    (1, Map::Raw, ftext("Osc A width", 0.0, 1.0, 1.0, pct)),
    (4, Map::Raw, toggle("Osc B pulse", false)),
    (5, Map::Raw, ftext("Osc B width", 0.0, 1.0, 1.0, pct)),
    (6, Map::Semis, text("Osc B semitones", -24.0, 24.0, 0.0, |v| format!("{:+} st", v.round() as i32))),
    (7, Map::Raw, ftext("Osc B detune", 0.0, 1.0, 0.0, |v| format!("{:+.0} c", v * 50.0))),
    (8, Map::Raw, ftext("Osc balance", 0.0, 1.0, 0.0, |v| format!("A {} / B {}", ((1.0 - v) * 100.0).round(), (v * 100.0).round()))),
    (2, Map::Raw, toggle("Sync", false)),
    (3, Map::Raw, toggle("Ring mod", false)),
    (9, Map::Raw, ftext("Noise", 0.0, 1.0, 0.0, pct)),
    (18, Map::Raw, ftext("Cutoff", 0.0, 1.0, 1.0, pct)),
    (19, Map::Raw, ftext("Resonance", 0.0, 1.0, 0.0, pct)),
    (66, Map::Sel(2.0), choice("Filter mode", &["Low pass", "Band pass", "High pass"], 0.0)),
    (20, Map::Raw, ftext("Key tracking", 0.0, 1.0, 0.0, pct)),
    (21, Map::Raw, ftext("Velocity tracking", 0.0, 1.0, 0.0, pct)),
    (22, Map::Raw, ftext("Amp attack", 0.0, 1.0, 0.0, ms!(1.0, 5000.0))),
    (23, Map::Raw, ftext("Amp decay", 0.0, 1.0, 1.0, ms!(5.0, 20000.0))),
    (24, Map::Raw, ftext("Amp sustain", 0.0, 1.0, 1.0, pct)),
    (25, Map::Raw, ftext("Amp release", 0.0, 1.0, 0.0, ms!(15.0, 10000.0))),
    (10, Map::Raw, ftext("Mod env amount", 0.0, 1.0, 0.5, bip)),
    (65, Map::Sel(4.0), choice("Mod env to", &["Cutoff", "Pitch A", "Pitch A + B", "Width A", "Width A + B"], 0.0)),
    (11, Map::Raw, ftext("Mod env attack", 0.0, 1.0, 0.0, ms!(5.0, 50000.0))),
    (12, Map::Raw, ftext("Mod env decay", 0.0, 1.0, 1.0, ms!(5.0, 50000.0))),
    (13, Map::Raw, ftext("Mod env sustain", 0.0, 1.0, 1.0, pct)),
    (14, Map::Raw, ftext("Mod env release", 0.0, 1.0, 1.0, ms!(5.0, 50000.0))),
    (26, Map::Raw, ftext("LFO amount", 0.0, 1.0, 0.5, bip)),
    (67, Map::Sel(5.0), choice("LFO to", &["Cutoff", "Pitch A", "Pitch A + B", "Width A", "Width A + B", "Pan"], 0.0)),
    (68, Map::Sel(4.0), choice("LFO shape", &["Saw", "Square", "Triangle", "Sine", "Random"], 2.0)),
    (28, Map::Raw, ftext("LFO rate", 0.0, 1.0, 0.2, |v| format!("{:.2} Hz", clampf(v * v * v * v * v * 30.0, 0.0, 30.0)))),
    (80, Map::Raw, choice("LFO sync", &["Off", "1", "2", "3", "4", "8", "12", "16", "32", "64", "128"], 0.0)),
    (27, Map::Raw, toggle("LFO retrigger", false)),
    (43, Map::Raw, ftext("Mod wheel amount", 0.0, 1.0, 0.5, bip)),
    (71, Map::Sel(4.0), choice("Mod wheel to", &["Cutoff", "LFO amount", "Pitch A", "Width A", "Width A + B"], 0.0)),
    (157, Map::Raw, ftext("Mod wheel", 0.0, 1.0, 0.0, pct)),
    (158, Map::Raw, ftext("Pitch bend", 0.0, 1.0, 0.5, bip)),
    (78, Map::Raw, text("Bend range", 0.0, 23.0, 0.0, |v| format!("{} st", v.round() as i32 + 1))),
    (15, Map::Raw, ftext("Gain", 0.0, 1.0, 0.5, |v| format!("{:+.1} dB", 20.0 * ((v * 1.5) - 1.0)))),
    (17, Map::Semis, text("Transpose", -24.0, 24.0, 0.0, |v| format!("{:+} st", v.round() as i32))),
    (16, Map::Raw, ftext("Fine", 0.0, 1.0, 0.5, |v| format!("{:+.0} c", (v * 2.0 - 1.0) * 100.0))),
    (44, Map::Raw, toggle("Mono", false)),
    (76, Map::Raw, text("Polyphony", 0.0, 63.0, 12.0, |v| format!("{}", v.round() as i32 + 1))),
    (75, Map::Raw, choice("Unison", &["1", "2", "3", "4", "8", "12", "16"], 0.0)),
    (29, Map::Raw, ftext("Unison detune", 0.0, 1.0, 0.1, pct)),
    (30, Map::Raw, ftext("Unison pan", 0.0, 1.0, 0.0, pct)),
    (45, Map::Raw, toggle("Octaver", false)),
    (46, Map::Raw, ftext("Glide time", 0.0, 1.0, 0.0, |v| format!("{:.0} ms", clampf(v * v * v, 0.0, 1.0) * 2000.0))),
    (72, Map::Raw, toggle("Glide held", false)),
    (73, Map::Raw, toggle("Glide static", false)),
    (69, Map::Sel(4.0), choice("Arpeggiator", &["Off", "Up", "Down", "Up / down", "Random"], 0.0)),
    (70, Map::Sel(3.0), choice("Arp range", &["1 oct", "2 oct", "3 oct", "4 oct"], 0.0)),
    (77, Map::Raw, choice("Arp speed", DIVS, 1.0)),
    (47, Map::Raw, ftext("Gate mix", 0.0, 1.0, 0.0, pct)),
    (48, Map::Raw, ftext("Gate smooth", 0.0, 1.0, 0.0, pct)),
    (79, Map::Raw, choice("Gate speed", DIVS, 0.0)),
    (49, Map::Step, toggle("Gate 1", true)),
    (50, Map::Step, toggle("Gate 2", false)),
    (51, Map::Step, toggle("Gate 3", true)),
    (52, Map::Step, toggle("Gate 4", false)),
    (53, Map::Step, toggle("Gate 5", true)),
    (54, Map::Step, toggle("Gate 6", true)),
    (55, Map::Step, toggle("Gate 7", true)),
    (56, Map::Step, toggle("Gate 8", false)),
    (57, Map::Step, toggle("Gate 9", true)),
    (58, Map::Step, toggle("Gate 10", false)),
    (59, Map::Step, toggle("Gate 11", true)),
    (60, Map::Step, toggle("Gate 12", false)),
    (61, Map::Step, toggle("Gate 13", true)),
    (62, Map::Step, toggle("Gate 14", true)),
    (63, Map::Step, toggle("Gate 15", true)),
    (64, Map::Step, toggle("Gate 16", false)),
    (39, Map::Raw, toggle("Chorus", false)),
    (40, Map::Raw, ftext("Chorus rate", 0.0, 1.0, 0.5, |v| format!("{:.2} Hz", v * 5.0 + 0.1))),
    (41, Map::Raw, ftext("Chorus depth", 0.0, 1.0, 0.5, pct)),
    (42, Map::Raw, ftext("Chorus wet", 0.0, 1.0, 0.4, pct)),
    (31, Map::Raw, toggle("Delay", false)),
    (32, Map::Raw, ftext("Delay time L", 0.0, 1.0, 3.0 / 7.0, |v| format!("{}/16", (v * 7.0) as i32 + 1))),
    (33, Map::Raw, ftext("Delay time R", 0.0, 1.0, 3.0 / 7.0, |v| format!("{}/16", (v * 7.0) as i32 + 1))),
    (34, Map::Raw, ftext("Delay feedback", 0.0, 1.0, 0.5, pct)),
    (35, Map::Raw, ftext("Delay modulation", 0.0, 1.0, 0.3, pct)),
    (36, Map::Raw, ftext("Delay low cut", 0.0, 1.0, 0.0, |v| format!("{:.0} Hz", powf32(2.0, v * 10.0) * 10.0))),
    (37, Map::Raw, ftext("Delay high cut", 0.0, 1.0, 1.0, |v| format!("{:.0} Hz", powf32(2.0, v * 6.6) * 200.0))),
    (38, Map::Raw, ftext("Delay wet", 0.0, 1.0, 0.5, pct)),
];

const fn params() -> [ParamDesc; TABLE.len()] {
    let mut out = [TABLE[0].2; TABLE.len()];
    let mut i = 0;
    while i < TABLE.len() {
        out[i] = TABLE[i].2;
        i += 1;
    }
    out
}

static P: [ParamDesc; TABLE.len()] = params();

pub static VIPER: Desc = Desc {
    id: "karvus.viper",
    name: "Viper",
    category: "Synth",
    instrument: true,
    help: "Two-oscillator analog-style synth: saw / pulse with width, sync, ring mod and noise, a 4-pole filter, amp and mod envelopes, an LFO, unison, glide, an arpeggiator, a 16-step gate, chorus and tape delay. Also plays the matching instrument of imported .flp projects.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Viper::new()),
};

fn to_fl(m: Map, v: f32) -> f32 {
    match m {
        Map::Raw => v,
        Map::Sel(s) => v.round() / s,
        Map::Semis => (v.round() + 24.0) / 48.0,
        Map::Step => (v > 0.5) as i32 as f32,
    }
}

fn from_fl(m: Map, v: f32, d: &ParamDesc) -> f32 {
    let r = match m {
        Map::Raw => v,
        Map::Sel(s) => i32t((v * s + 0.0004) as f64).clamp(0, d.max as i32) as f32,
        Map::Semis => (-24 - i32t((v * -48.0) as f64)) as f32,
        Map::Step => (i32t(v as f64) != 0) as i32 as f32,
    };
    if r.is_finite() {
        r.clamp(d.min, d.max)
    } else {
        d.default
    }
}

/// FL's saved state: "SSLF", a size, "Ver3" / "Ver4" (or the demo tags), 156 floats.
pub fn poizone_params(s: &[u8]) -> Option<Vec<f32>> {
    if s.len() < 16 || &s[..4] != b"SSLF" {
        return None;
    }
    let tag = u32::from_le_bytes(s[8..12].try_into().ok()?);
    if ![0x5665_7234, 0x5665_7233, 0x5634_4445, 0x5633_4445].contains(&tag) {
        return None;
    }
    let n = ((s.len() - 12) / 4).min(FL_PARAMS);
    let mut fl = [0.0f32; 160];
    for (i, v) in fl.iter_mut().enumerate() {
        *v = Engine::default_param(i);
    }
    for (i, v) in fl.iter_mut().enumerate().take(n) {
        *v = f32::from_le_bytes(s[12 + 4 * i..16 + 4 * i].try_into().unwrap());
    }
    fl[157] = 0.0;
    fl[158] = 0.5;
    Some(TABLE.iter().map(|(i, m, d)| from_fl(*m, fl[*i], d)).collect())
}

// ------------------------------------------------------------------------------ envelope

#[derive(Clone, Copy)]
struct Env {
    rate: f64,
    peak: f64,
    rel_target: f64,
    start: f64,
    inc_a: f64,
    inc_d: f64,
    sus: f64,
    inc_r: f64,
    stage: i32,
    pos: f64,
    cur: f64,
    rel_from: f64,
    c_a: f64,
    c_d: f64,
    c_r: f64,
    done: bool,
}

impl Default for Env {
    fn default() -> Self {
        Self { rate: 0.0, peak: 0.0, rel_target: 0.0, start: 0.0, inc_a: 0.0, inc_d: 0.0, sus: 0.0, inc_r: 0.0, stage: 0, pos: 0.0, cur: 0.0, rel_from: 0.0, c_a: 0.0, c_d: 0.0, c_r: 0.0, done: true }
    }
}

impl Env {
    #[allow(clippy::too_many_arguments)]
    fn init(&mut self, a: f64, d: f64, s: f64, ca: f64, cd: f64, cr: f64, r: f64, pk: f64) {
        self.rate = r;
        self.peak = pk;
        self.rel_target = 0.0;
        self.start = if self.done { 0.0 } else { self.cur };
        let a = if a <= 0.001 { 0.001 } else { a };
        let d = if d <= 0.001 { 0.001 } else { d };
        self.c_a = ca;
        self.c_r = cr;
        self.done = false;
        self.stage = 0;
        self.sus = pk * s;
        self.pos = 0.0;
        self.c_d = cd;
        self.inc_a = 1.0 / (a * r);
        self.inc_d = 1.0 / (d * r);
        self.set_release(0.0);
    }

    fn set_release(&mut self, r: f64) {
        if self.stage != 2 {
            let r = if r <= 0.001 { 0.001 } else { r };
            self.inc_r = 1.0 / (r * self.rate);
        }
    }

    fn release(&mut self) {
        if self.stage != 2 {
            self.rel_from = self.cur;
            self.stage = 2;
            self.pos = 0.0;
        }
    }

    fn curve(t: f64, a: f64, b: f64, c: f64) -> f64 {
        let mut t = t;
        if c != 0.0 {
            let p = 10f64.powf(t * c);
            t = 1.0 - p * (1.0 - t);
        }
        (b - a) * t + a
    }

    fn tick(&mut self, n: usize) -> f32 {
        self.cur = 0.0;
        let mut v = 0.0;
        match self.stage {
            0 => {
                let t = n as f64 * self.inc_a + self.pos;
                self.pos = t;
                if t >= 1.0 {
                    v = self.peak;
                    self.cur = v;
                    self.stage = 1;
                    self.pos = 0.0;
                } else {
                    v = Self::curve(t, self.start, self.peak, self.c_a);
                    self.cur = v;
                }
            }
            1 => {
                let t = n as f64 * self.inc_d + self.pos;
                self.pos = t;
                if t >= 1.0 {
                    v = self.sus;
                    if v == 0.0 && self.rel_target == 0.0 {
                        self.stage = 2;
                        self.done = true;
                    }
                    self.cur = v;
                    self.pos = 1.0;
                } else {
                    v = Self::curve(t, self.peak, self.sus, self.c_d);
                    self.cur = v;
                }
            }
            2 => {
                let t = n as f64 * self.inc_r + self.pos;
                self.pos = t;
                if t >= 1.0 {
                    self.done = true;
                    v = self.rel_target;
                    self.cur = v;
                    self.pos = 1.0;
                } else {
                    v = Self::curve(t, self.rel_from, self.rel_target, self.c_r);
                    self.cur = v;
                }
            }
            _ => {}
        }
        if v < 0.0 {
            self.cur = 0.0;
            return 0.0;
        }
        v as f32
    }
}

#[derive(Clone, Copy)]
struct Lfo {
    rate: f64,
    phase: f64,
    rnd: f64,
    sync: f64,
    shape: i32,
    retrig: bool,
}

impl Default for Lfo {
    fn default() -> Self {
        Self { rate: 1.0, phase: 0.0, rnd: 0.0, sync: -1.0, shape: 2, retrig: false }
    }
}

impl Lfo {
    fn tick(&mut self, fs: f64, tempo: f64, n: usize, rng3: &mut u32) -> f32 {
        let r = if self.sync > 0.0 { (0.066666666666666666 / self.sync) * tempo } else { self.rate };
        let old = self.phase;
        let mut p = (r / fs) * n as f64 + old;
        p -= i32t(p) as f64;
        self.phase = p;
        match self.shape {
            0 => p as f32,
            1 => {
                if p < 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
            2 => {
                let d = p + p;
                if d > 1.0 {
                    (2.0 - d) as f32
                } else {
                    d as f32
                }
            }
            3 => (p * std::f64::consts::TAU).cos() as f32,
            4 => {
                if p < old {
                    *rng3 = lcg(*rng3);
                    self.rnd = *rng3 as f64 * 2.3283064370807974e-10;
                }
                self.rnd as f32
            }
            _ => 0.0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    note: i32,
    uni_i: i32,
    uni_n: i32,
    drift: f32,
    vel: f32,
    grate: f32,
    gpos: f32,
    released: bool,
    counter: u32,
    p_a1: f32,
    p_a2: f32,
    p_b1: f32,
    p_b2: f32,
    inc_a: f32,
    lv_a: f32,
    dlv_a: f32,
    inc_b: f32,
    lv_b: f32,
    dlv_b: f32,
    xin: [f32; 4],
    y: [f32; 4],
    g: f32,
    k: f32,
    res: f32,
    m9c: f32,
    ma0: f32,
    ma4: f32,
    nlv: f32,
    dnlv: f32,
    amp: Env,
    eg: Env,
    g130: f32,
    d134: f32,
    g138: f32,
    d13c: f32,
    g140: f32,
    g144: f32,
    dc: f32,
    lfo: Lfo,
}

// ------------------------------------------------------------------------------ effects

#[derive(Clone, Copy)]
struct Shelf {
    c: [f32; 5],
    st: [f32; 4],
}

impl Shelf {
    fn new(fs: f32) -> Self {
        let (gain, f, bw) = (5.0f32, 12000.0f32, 0.99f32);
        let a = powf32(10.0, gain * 0.05);
        let w = (((f as f64 * 6.283185) / fs as f64) as f32).clamp(0.0, 3.0);
        let sn = (w as f64).sin() as f32;
        let sh = (((bw as f64 * 0.3465736) * w as f64) / sn as f64).sinh();
        let t = (sh + sh) as f32;
        let sq = a.sqrt() * t;
        let cs = (w as f64).cos() as f32;
        let beta = sn * sq;
        let (am, ap) = (a - 1.0, a + 1.0);
        let (x4, x2) = (am * cs, ap * cs);
        let (x3, x5) = (x4 + ap, ap - x4);
        let b0 = (beta + x3) * a;
        let b2 = (x3 - beta) * a;
        let a0 = x5 + beta;
        let b1 = ((x2 + am) * a) * -2.0;
        let a1 = (am - x2) * 2.0;
        let a2 = x5 - beta;
        let inv = 1.0 / a0;
        Self { c: [fl(inv * b0), fl(inv * b1), fl(inv * b2), fl(inv * a1), fl(inv * a2)], st: [0.0; 4] }
    }

    fn tick(&mut self, x: f32) -> f32 {
        let x = fl(x);
        let [x1, x2, y1, y2] = self.st;
        let c = self.c;
        let y = fl((((x1 * c[1]) + (x * c[0])) + (c[2] * x2) - (y1 * c[3])) - (c[4] * y2));
        self.st = [x, x1, y, y1];
        y
    }
}

#[derive(Clone, Copy, Default)]
struct Biq {
    hp: bool,
    f: f32,
    q: f32,
    fs: f32,
    b: f32,
    a1: f32,
    a2: f32,
    x2: f32,
    x1: f32,
    y2: f32,
    y1: f32,
}

impl Biq {
    fn new(hp: bool) -> Self {
        let mut b = Self { hp, ..Default::default() };
        b.set(100.0, 1.0, 44100.0);
        b
    }

    fn set(&mut self, f: f32, q: f32, fs: f32) {
        if f == self.f && q == self.q && fs == self.fs {
            return;
        }
        self.f = f;
        self.q = q;
        self.fs = fs;
        let w = ((f as f64 * std::f64::consts::TAU) / fs as f64) as f32;
        let (sn, cs) = ((w as f64).sin() as f32, (w as f64).cos() as f32);
        let r = 1.0 / (sn + q);
        let bb = if self.hp { (cs + 1.0) / ((sn / q) + 2.0) } else { (1.0 - cs) / ((sn / q) + 2.0) };
        self.b = fl(bb);
        self.a1 = fl((cs * r) * (q * -2.0));
        self.a2 = fl((q - sn) * r);
    }

    fn reset(&mut self) {
        self.x2 = 0.0;
        self.x1 = 0.0;
        self.y2 = 0.0;
        self.y1 = 0.0;
    }

    fn tick(&mut self, x: f32) -> f32 {
        let x = fl(x);
        let y = if self.hp { ((((x - (self.x1 + self.x1)) + self.x2) * self.b) - (self.y1 * self.a1)) - (self.a2 * self.y2) } else { (((((self.x1 + self.x1) + x) + self.x2) * self.b) - (self.y1 * self.a1)) - (self.a2 * self.y2) };
        let y = fl(y);
        self.x2 = self.x1;
        self.y2 = self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

#[derive(Default)]
struct TapeBuf {
    f: Vec<f32>,
    d: Vec<f64>,
    cnt: usize,
    ri: usize,
}

impl TapeBuf {
    fn alloc(&mut self, n: usize) {
        self.f = vec![0.0; n + 256];
        self.d = vec![0.0; n + 256];
    }

    fn clear(&mut self) {
        self.f.fill(0.0);
        self.d.fill(0.0);
        self.cnt = 0;
        self.ri = 0;
    }
}

/// A modulated tape line: writes at a varying speed, reads at a fixed one.
#[derive(Default)]
struct Tape {
    size: usize,
    lp: Biq,
    hp: Biq,
    bufs: [TapeBuf; 2],
    /// Which buffer is being written (the other is read).
    w: usize,
    phase0: f64,
    min_spd: f64,
    ph: f64,
    inc: f64,
    tgt48: f64,
    spd: f64,
    wpos: f64,
    lvl: f32,
    fb: f32,
    tgt_lvl: f32,
    depth: f32,
    lp_on: bool,
    hp_on: bool,
}

impl Tape {
    fn init(&mut self, sz: usize, p0: f64) {
        self.size = sz.max(4);
        self.bufs[0].alloc(self.size);
        self.bufs[1].alloc(self.size);
        self.w = 0;
        self.lp = Biq::new(false);
        self.hp = Biq::new(true);
        self.phase0 = p0;
        self.min_spd = 1.0 / self.size as f64;
        self.set_time(0.5);
        self.tgt_lvl = 1.0;
        self.fb = 0.0;
        self.set_lfo(0.0, 44100.0);
        self.lp.set(1000.0, 1.0, 44100.0);
        self.hp.set(1000.0, 1.0, 44100.0);
        self.depth = 0.0;
        self.lp_on = false;
        self.hp_on = false;
        self.reset();
    }

    fn set_time(&mut self, x: f64) {
        let x = x.clamp(0.0, 0.98999999999999999);
        let dd = 2.0 / self.size as f64;
        self.tgt48 = 1.0 / ((x * (1.0 - dd) + dd) * self.size as f64);
    }

    fn set_lfo(&mut self, r: f64, fs: f64) {
        self.inc = r.max(0.0) / fs;
    }

    fn set_depth(&mut self, v: f64) {
        self.depth = v.clamp(0.0, 1.0) as f32;
    }

    fn set_filter(b: &mut Biq, fr: f32, fs: f64) {
        let mut fr = fr.max(10.0);
        if fs * 0.47619049781574513 < fr as f64 {
            fr = (fs * 0.47619049781574513) as f32;
        }
        b.set(fr, 1.0, fs as f32);
    }

    fn reset(&mut self) {
        self.wpos = self.phase0;
        self.spd = self.tgt48;
        self.lvl = 0.0;
        self.ph = 0.0;
        self.bufs[0].clear();
        self.bufs[1].clear();
        self.lp.reset();
        self.hp.reset();
    }

    fn tick(&mut self, x: f32) -> f32 {
        let x = fl(x);
        let t = self.ph;
        let tri = if t >= 0.5 { 1.0 - (((t - 0.5) + t) - 0.5) } else { t + t };
        let nph = t + self.inc;
        let m = ((3.0 - (tri + tri)) * tri * (self.depth as f64 * tri) + 1.0).max(1.0);
        self.ph = nph;
        if nph >= 1.0 {
            self.ph = nph - i32t(nph) as f64;
        }
        let mut v = 0.0f32;
        {
            let r = &mut self.bufs[1 - self.w];
            while r.cnt != 0 {
                if r.ri >= r.cnt + 1 {
                    break;
                }
                let i = r.ri;
                let pos = r.d[i + 10];
                if self.wpos > pos {
                    r.ri += 1;
                    continue;
                }
                let (p0, p1) = (r.d[i + 9] as f32, pos as f32);
                let fr = if p0 < p1 { (self.wpos - p0 as f64) / (p1 - p0) as f64 } else { 0.0 };
                let df = r.f[i + 10] - r.f[i + 9];
                v = (df as f64 * fr + r.f[i + 9] as f64) as f32;
                if !(v >= TINY || v <= -TINY) {
                    v = 0.0;
                }
                break;
            }
        }
        if self.lp_on {
            v = self.lp.tick(v);
        }
        if self.hp_on {
            v = self.hp.tick(v);
        }
        let ret = v * self.lvl;
        let wv = (v * self.fb) + x;
        let sp = (m * self.spd).min(0.2).max(self.min_spd);
        self.wpos += sp;
        if self.wpos >= 1.0 {
            let (wi, ri) = (self.w, 1 - self.w);
            let c = self.bufs[ri].cnt;
            let (a, b) = self.bufs.split_at_mut(1);
            let (wb, rb) = if wi == 0 { (&mut a[0], &mut b[0]) } else { (&mut b[0], &mut a[0]) };
            for k in [9usize, 8, 7] {
                wb.f[k] = rb.f[k + c];
                wb.d[k] = rb.d[k + c] - 1.0;
            }
            wb.f[10 + wb.cnt] = wv;
            wb.d[10 + wb.cnt] = self.wpos;
            wb.ri = 0;
            self.w = ri;
            self.wpos -= 1.0;
            self.bufs[self.w].cnt = 0;
        }
        let wb = &mut self.bufs[self.w];
        wb.f[10 + wb.cnt] = wv;
        wb.d[10 + wb.cnt] = self.wpos;
        wb.cnt += 1;
        self.lvl = fl(((self.tgt_lvl - self.lvl) as f64 * 0.01 + self.lvl as f64) as f32);
        self.spd = (self.tgt48 - self.spd) * 0.005 + self.spd;
        ret
    }
}

#[derive(Default)]
struct Chorus {
    on: bool,
    rate: f32,
    depth: f32,
    wet: f32,
    fs: f64,
    has: bool,
    lines: [Tape; 3],
}

impl Chorus {
    fn set_rate(&mut self, r: f64) {
        self.fs = r;
        let d = r * 0.019999999552965164;
        self.lines[0].init((d * 1.1) as i64 as usize, 0.0);
        self.lines[1].init((d * 0.854) as i64 as usize, 0.467);
        self.lines[2].init(d as i64 as usize, 0.778);
        self.has = true;
        self.set_wet(self.wet);
        self.set_rate_param(self.rate);
        for t in &mut self.lines {
            t.set_depth(1.0);
        }
        self.reset();
    }

    fn reset(&mut self) {
        if self.has {
            for t in &mut self.lines {
                t.reset();
            }
        }
    }

    fn set_rate_param(&mut self, v: f32) {
        self.rate = v;
        let r = v as f64 * 5.0 + 0.1;
        if self.has {
            let fs = self.fs;
            self.lines[0].set_lfo(r * 0.896, fs);
            self.lines[1].set_lfo(r, fs);
            self.lines[2].set_lfo(r * 0.689, fs);
        }
    }

    fn set_depth(&mut self, v: f32) {
        self.depth = v;
        let d = v as f64 * v as f64 * v as f64;
        if self.has {
            for t in &mut self.lines {
                t.set_depth(d);
            }
        }
    }

    fn set_wet(&mut self, v: f32) {
        self.wet = v;
        if self.has {
            for t in &mut self.lines {
                t.tgt_lvl = v;
            }
        }
    }

    fn run(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.on {
            return;
        }
        for i in 0..l.len() {
            let m = r[i] + l[i];
            let d1 = self.lines[0].tick(m);
            let d3 = self.lines[2].tick(m);
            let d2 = self.lines[1].tick(m);
            l[i] += d2 + d1;
            r[i] += d2 + d3;
        }
    }
}

struct Delay {
    on: bool,
    has: bool,
    t_l: f32,
    t_r: f32,
    fbp: f32,
    modv: f32,
    wet: f32,
    lpf: f32,
    hpf: f32,
    tempo: f64,
    fs: f64,
    lines: [Tape; 2],
}

impl Default for Delay {
    fn default() -> Self {
        Self { on: false, has: false, t_l: 0.5, t_r: 0.5, fbp: 0.0, modv: 0.0, wet: 0.0, lpf: 1000.0, hpf: 10.0, tempo: 120.0, fs: 0.0, lines: Default::default() }
    }
}

impl Delay {
    fn set_rate(&mut self, r: f64) {
        self.fs = r;
        self.lines[0].init((r + r) as i64 as usize, 0.0);
        self.lines[1].init((r + r) as i64 as usize, 0.7);
        self.has = true;
        self.lines[0].set_lfo(1.0, r);
        self.lines[1].set_lfo(0.876, r);
        self.set_wet(self.wet);
        self.set_mod(self.modv);
        self.set_fb(self.fbp);
        self.set_time(0, self.t_l);
        self.set_time(1, self.t_r);
        for t in &mut self.lines {
            t.lp_on = true;
            t.lp.reset();
            t.hp_on = true;
            t.hp.reset();
            Tape::set_filter(&mut t.lp, self.lpf, r);
            Tape::set_filter(&mut t.hp, self.hpf, r);
        }
        self.reset();
    }

    fn reset(&mut self) {
        if self.has {
            for t in &mut self.lines {
                t.reset();
            }
        }
    }

    fn set_time(&mut self, ch: usize, v: f32) {
        if ch == 0 {
            self.t_l = v;
        } else {
            self.t_r = v;
        }
        if self.has {
            let x = 2.0 / ((0.26666666666666666 / (i32t(v as f64 * 7.0) as f64 + 1.0)) * self.tempo);
            self.lines[ch].set_time(x.clamp(0.0, 1.0));
        }
    }

    fn set_fb(&mut self, v: f32) {
        self.fbp = v;
        if self.has {
            for t in &mut self.lines {
                t.fb = (v as f64 * 0.84) as f32;
            }
        }
    }

    fn set_mod(&mut self, v: f32) {
        self.modv = v;
        if self.has {
            for t in &mut self.lines {
                t.set_depth(((v * v) as f64 * 0.01) as f32 as f64);
            }
        }
    }

    fn set_wet(&mut self, v: f32) {
        self.wet = v;
        if self.has {
            for t in &mut self.lines {
                t.tgt_lvl = v * v;
            }
        }
    }

    fn set_hpf(&mut self, v: f32) {
        self.hpf = powf32(2.0, v * 10.0) * 10.0;
        if self.has {
            for t in &mut self.lines {
                Tape::set_filter(&mut t.hp, self.hpf, self.fs);
            }
        }
    }

    fn set_lpf(&mut self, v: f32) {
        self.lpf = powf32(2.0, v * 6.599_999_9) * 200.0;
        if self.has {
            for t in &mut self.lines {
                Tape::set_filter(&mut t.lp, self.lpf, self.fs);
            }
        }
    }

    fn run(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.on {
            return;
        }
        for i in 0..l.len() {
            l[i] += self.lines[0].tick(l[i]);
            r[i] += self.lines[1].tick(r[i]);
        }
    }
}

struct Gate {
    mix: f32,
    smooth: f32,
    steps: [f32; 16],
    g: f32,
    div: f64,
    ph: f64,
    step: usize,
}

impl Gate {
    fn new() -> Self {
        let mut g = Self { mix: 0.0, smooth: 0.0, steps: [1.0; 16], g: 0.0, div: 0.5, ph: 0.0, step: 0 };
        g.set_smooth(0.0);
        g.reset();
        g
    }

    fn set_smooth(&mut self, v: f32) {
        let v = clampf(v, 0.0, 1.0);
        self.smooth = (((1.0 - v) * (1.0 - v)) * 0.01) + 0.0001;
    }

    fn reset(&mut self) {
        self.ph = 0.0;
        self.step = 0;
        self.g = 1.0 - self.steps[0] * self.mix;
    }
}

// ------------------------------------------------------------------------------ engine

struct Engine {
    rng1: u32,
    rng2: u32,
    rng3: u32,
    voices: Vec<Voice>,
    active: Vec<usize>,
    list_dirty: bool,
    fs: f64,
    fs8: f64,
    tempo: f64,
    ampc: f32,
    host_tl: [f32; 128],
    host_tr: [f32; 128],
    host_t: [f32; 128],
    pitch_ofs: f32,
    glide_t: f32,
    vel_curve: f32,
    pb_range: f32,
    drift_amt: f32,
    uni_detune: f32,
    uni_pan: f32,
    gain: f32,
    mw: f32,
    pb: f32,
    glide_mode: i32,
    poly: i32,
    max_voices: i32,
    npoly: i32,
    unison: i32,
    last_note: i32,
    octaver: bool,
    mono: bool,
    counter: u32,
    held: [i32; 128],
    vel_tab: [f32; 128],
    mg_l: f32,
    mg_r: f32,
    shape_a: f32,
    pw_a: f32,
    shape_b: f32,
    pw_b: f32,
    det_b: f32,
    bal: f32,
    noise: f32,
    egamt: f32,
    eg_a: f32,
    eg_d: f32,
    eg_s: f32,
    eg_r: f32,
    cut: f32,
    reso: f32,
    kbd: f32,
    veltrk: f32,
    amp_a: f32,
    amp_d: f32,
    amp_s: f32,
    amp_r: f32,
    lfoamt: f32,
    mwamt: f32,
    fine: f32,
    transp: f32,
    sem_b: i32,
    eg_dest: i32,
    fmode: i32,
    lfo_dest: i32,
    mw_dest: i32,
    sync_on: bool,
    ring: bool,
    lfo: Lfo,
    s_pw_a: f32,
    s_pw_b: f32,
    s_bal: f32,
    s_noise: f32,
    s_lfo_amt: f32,
    s_eg_amt: f32,
    s_mw_amt: f32,
    s_cut: f32,
    dec: [f32; 3],
    dst_l: [f32; 4],
    dst_r: [f32; 4],
    p: [f32; 160],
    sh_l: Shelf,
    sh_r: Shelf,
    chorus: Chorus,
    delay: Delay,
    gate: Gate,
    playing: bool,
    songpos: f64,
    arp_on: bool,
    arp_stopped: bool,
    arp_toggle: bool,
    arp_pending: bool,
    arp_mode: i32,
    arp_range: i32,
    arp_count: i32,
    arp_idx: i32,
    arp_dir: i32,
    arp_div: f64,
    arp_swing: f64,
    arp_phase: f64,
    arp_cur: [i32; 8],
    arp_note: [i32; 128],
    arp_vel: [f32; 128],
    buf_l: [f32; CHUNK * 8],
    buf_r: [f32; CHUNK * 8],
}

impl Engine {
    fn new() -> Box<Self> {
        let mut e = Box::new(Self {
            rng1: 22222,
            rng2: 2222,
            rng3: 2222,
            voices: vec![Voice::default(); VOICES + 1],
            active: Vec::with_capacity(VOICES + 1),
            list_dirty: true,
            fs: 44100.0,
            fs8: 352800.0,
            tempo: 120.0,
            ampc: 0.0,
            host_tl: [0.0; 128],
            host_tr: [0.0; 128],
            host_t: [0.0; 128],
            pitch_ofs: 0.0,
            glide_t: 1e-4,
            vel_curve: 1.0,
            pb_range: 0.0,
            drift_amt: 0.01,
            uni_detune: 0.1,
            uni_pan: 0.0,
            gain: 1.0,
            mw: 0.0,
            pb: 0.0,
            glide_mode: 1,
            poly: 0,
            max_voices: 64,
            npoly: 0,
            unison: 1,
            last_note: -1,
            octaver: false,
            mono: false,
            counter: 0,
            held: [0; 128],
            vel_tab: [0.0; 128],
            mg_l: 0.0,
            mg_r: 0.0,
            shape_a: 0.0,
            pw_a: 0.0,
            shape_b: 0.0,
            pw_b: 0.0,
            det_b: 0.0,
            bal: 0.0,
            noise: 0.0,
            egamt: 0.0,
            eg_a: 0.0,
            eg_d: 0.0,
            eg_s: 0.0,
            eg_r: 0.0,
            cut: 0.0,
            reso: 0.0,
            kbd: 0.0,
            veltrk: 0.0,
            amp_a: 0.0,
            amp_d: 0.0,
            amp_s: 0.0,
            amp_r: 0.0,
            lfoamt: 0.0,
            mwamt: 0.0,
            fine: 0.0,
            transp: 0.0,
            sem_b: 0,
            eg_dest: 0,
            fmode: 0,
            lfo_dest: 0,
            mw_dest: 0,
            sync_on: false,
            ring: false,
            lfo: Lfo::default(),
            s_pw_a: 0.0,
            s_pw_b: 0.0,
            s_bal: 0.0,
            s_noise: 0.0,
            s_lfo_amt: 0.0,
            s_eg_amt: 0.0,
            s_mw_amt: 0.0,
            s_cut: 0.0,
            dec: [0.0; 3],
            dst_l: [0.0; 4],
            dst_r: [0.0; 4],
            p: [0.0; 160],
            sh_l: Shelf::new(44100.0),
            sh_r: Shelf::new(44100.0),
            chorus: Chorus::default(),
            delay: Delay::default(),
            gate: Gate::new(),
            playing: false,
            songpos: 0.0,
            arp_on: false,
            arp_stopped: true,
            arp_toggle: false,
            arp_pending: true,
            arp_mode: 0,
            arp_range: 1,
            arp_count: 0,
            arp_idx: -2,
            arp_dir: 1,
            arp_div: 1.0,
            arp_swing: 0.0,
            arp_phase: 0.0,
            arp_cur: [-1; 8],
            arp_note: [-1; 128],
            arp_vel: [1.0; 128],
            buf_l: [0.0; CHUNK * 8],
            buf_r: [0.0; CHUNK * 8],
        });
        // every voice gets two random start phases
        for i in 0..e.voices.len() {
            e.rng1 = lcg(e.rng1);
            let a = clampf(u01(e.rng1), 0.0, 1.0);
            e.rng1 = lcg(e.rng1);
            let b = clampf(u01(e.rng1), 0.0, 1.0);
            let v = &mut e.voices[i];
            v.p_a1 = a;
            v.p_a2 = a;
            v.p_b1 = b;
            v.p_b2 = b;
            v.note = -1;
        }
        e.arp_reset();
        for i in 0x51..0x9b {
            e.set_param(i, -1.0);
        }
        for i in 0..0x51 {
            e.set_param(i, Self::default_param(i));
        }
        e
    }

    fn default_param(i: usize) -> f32 {
        match i {
            1 | 5 | 12 | 13 | 14 | 18 | 23 | 24 | 37 | 49 | 51 | 53 | 54 | 55 | 57 | 59 | 61 | 62 | 63 | 77 => 1.0,
            6 | 10 | 15 | 16 | 17 | 26 | 34 | 38 | 40 | 41 | 43 | 68 | 158 => 0.5,
            28 => 0.2,
            29 => 0.1,
            32 | 33 => 0.428_571_43,
            35 => 0.3,
            42 => 0.4,
            76 => 12.0,
            _ => 0.0,
        }
    }

    fn x4curve(v: f32, lo: f32, hi: f32) -> f32 {
        let t = (((v * v) * (v * v)) * (hi - lo)) + lo;
        clampf(t, lo, hi) * 0.001
    }

    fn sel(v: f32, scale: f32, bias: f32, hi: i32) -> i32 {
        i32t(((v * scale) + bias) as f64).clamp(0, hi)
    }

    fn set_param(&mut self, i: usize, v: f32) {
        if i < 160 {
            self.p[i] = v;
        }
        if (0x51..0x51 + 0x4a).contains(&i) {
            return;
        }
        match i {
            0 => self.shape_a = if v != 0.0 { 1.0 } else { 0.0 },
            1 => self.pw_a = v,
            2 => self.sync_on = v != 0.0,
            3 => self.ring = v != 0.0,
            4 => self.shape_b = if v != 0.0 { 1.0 } else { 0.0 },
            5 => self.pw_b = v,
            6 => self.sem_b = -24 - i32t((v * -48.0) as f64),
            7 => self.det_b = v * 0.5,
            8 => self.bal = v,
            9 => self.noise = v,
            10 => self.egamt = (v + v) - 1.0,
            11 => self.eg_a = Self::x4curve(v, 5.0, 50000.0),
            12 => self.eg_d = Self::x4curve(v, 5.0, 50000.0),
            13 => self.eg_s = v,
            14 => self.eg_r = Self::x4curve(v, 5.0, 50000.0),
            15 => self.gain = powf32(10.0, (v * 1.5) - 1.0),
            16 => {
                self.fine = (v + v) - 1.0;
                self.pitch_ofs = self.fine + self.transp;
            }
            17 => {
                self.transp = (-24 - i32t((v * -48.0) as f64)) as f32;
                self.pitch_ofs = self.transp + self.fine;
            }
            18 => self.cut = v,
            19 => self.reso = v,
            20 => self.kbd = v,
            21 => self.veltrk = v,
            22 => self.amp_a = Self::x4curve(v, 1.0, 5000.0),
            23 => self.amp_d = Self::x4curve(v, 5.0, 20000.0),
            24 => self.amp_s = clampf(v * v, 0.0, 1.0),
            25 => self.amp_r = Self::x4curve(v, 15.0, 10000.0),
            26 => self.lfoamt = (v + v) - 1.0,
            27 => self.lfo.retrig = v != 0.0,
            28 => {
                let t = clampf((((v * v) * v) * (v * v)) * 30.0, 0.0, 30.0);
                self.lfo.rate = (t as f64).max(0.0);
            }
            29 => self.uni_detune = v * 1.5,
            30 => self.uni_pan = clampf(v, 0.0, 1.0),
            31 => {
                self.delay.reset();
                self.delay.on = v != 0.0;
            }
            32 => self.delay.set_time(0, v),
            33 => self.delay.set_time(1, v),
            34 => self.delay.set_fb(v),
            35 => self.delay.set_mod(v),
            36 => self.delay.set_hpf(v),
            37 => self.delay.set_lpf(v),
            38 => self.delay.set_wet(v),
            39 => self.chorus.on = v != 0.0,
            40 => self.chorus.set_rate_param(v),
            41 => self.chorus.set_depth(v),
            42 => self.chorus.set_wet(v),
            43 => self.mwamt = (v + v) - 1.0,
            44 => self.set_mono(v != 0.0),
            45 => self.octaver = v != 0.0,
            46 => {
                let t = clampf((v * v) * v, 0.0, 1.0) * 2.0;
                self.glide_t = if (t as f64) < 0.0001 { 0.0001 } else { t };
            }
            47 => self.gate.mix = clampf(v, 0.0, 1.0),
            48 => self.gate.set_smooth(v),
            65 => self.eg_dest = Self::sel(v, 4.0, 0.000_399_999_99, 4),
            66 => self.fmode = Self::sel(v, 2.0, 0.000_199_999_99, 2),
            67 => self.lfo_dest = Self::sel(v, 5.0, 0.000_499_999_97, 5),
            68 => self.lfo.shape = Self::sel(v, 4.0, 0.000_399_999_99, 4),
            69 => {
                let m = Self::sel(v, 4.0, 0.000_399_999_99, 4);
                self.set_arp(m != 0, m - 1);
            }
            70 => self.arp_range = (Self::sel(v, 3.0, 0.000_299_999_99, 3) + 1).clamp(1, 4),
            71 => self.mw_dest = Self::sel(v, 4.0, 0.000_399_999_99, 4),
            72 | 73 => {
                let (a, b) = (self.p[72], self.p[73]);
                self.glide_mode = match (a == 0.0, b == 0.0) {
                    (true, true) => 0,
                    (true, false) => 2,
                    (false, true) => 1,
                    (false, false) => 3,
                };
            }
            75 => {
                let k = i32t(v as f64);
                if (0..=6).contains(&k) {
                    self.unison = [1, 2, 3, 4, 8, 12, 16][k as usize];
                }
            }
            76 => {
                let p = i32t(v as f64).wrapping_add(1);
                self.poly = if (1..=self.max_voices).contains(&p) { p } else { self.max_voices };
            }
            77 | 79 => {
                let k = i32t(v as f64);
                if (0..=6).contains(&k) {
                    let d = [0.5, 1.0, 2.0, 3.0, 4.0, 8.0, 16.0][k as usize];
                    if i == 77 {
                        self.arp_div = f64::max(d, 0.25);
                    } else {
                        self.gate.div = d;
                    }
                }
            }
            78 => self.pb_range = i32t(v as f64).wrapping_add(1) as f32,
            80 => {
                let d = [-1.0, 1.0, 2.0, 3.0, 4.0, 8.0, 12.0, 16.0, 32.0, 64.0, 128.0];
                self.lfo.sync = d[i32t(v as f64).clamp(0, 10) as usize];
            }
            157 => self.mw = v,
            158 => self.pb = (v + v) - 1.0,
            49..=64 => self.gate.steps[i - 49] = 1.0 - i32t(v as f64) as f32,
            _ => {}
        }
    }

    fn all_notes_off_raw(&mut self) {
        for k in 0..128 {
            self.note_off(k);
        }
    }

    fn set_mono(&mut self, m: bool) {
        if self.mono != m {
            self.mono = m;
            self.all_notes_off_raw();
        }
    }

    fn set_arp(&mut self, on: bool, mode: i32) {
        if self.arp_on != on {
            self.all_notes_off_raw();
            self.arp_on = on;
        }
        if on {
            self.arp_mode = mode.clamp(0, 3);
        }
    }

    fn kill_voice(v: &mut Voice) {
        v.g130 = 0.0;
        v.d134 = 0.0;
        v.g138 = 0.0;
        v.d13c = 0.0;
        v.g140 = 0.0;
        v.g144 = 0.0;
        v.dlv_a = 0.0;
        v.dlv_b = 0.0;
        v.dnlv = 0.0;
        v.amp.done = true;
        v.eg.done = true;
        v.note = -1;
    }

    fn reset_voice(v: &mut Voice) {
        v.xin = [0.0; 4];
        v.y = [0.0; 4];
        v.g = 0.0;
        v.k = 0.0;
        v.res = 0.0;
        v.m9c = 0.0;
        v.ma0 = 0.0;
        v.ma4 = 0.0;
        v.nlv = 0.0;
        v.inc_a = 0.0;
        v.lv_a = 0.0;
        v.inc_b = 0.0;
        v.lv_b = 0.0;
        Self::kill_voice(v);
    }

    /// The sample rate (allocates the effect lines: UI thread).
    fn set_rate(&mut self, r: f64) {
        self.fs = r;
        self.all_notes_off_raw();
        for v in &mut self.voices {
            Self::reset_voice(v);
            v.gpos = 48.0;
        }
        self.list_dirty = true;
        self.mg_l = self.master_gain(false);
        self.mg_r = self.master_gain(true);
        self.last_note = -1;
        self.arp_reset();
        self.arp_stopped = true;
        self.delay.set_rate(r);
        self.chorus.set_rate(r);
        self.sh_l = Shelf::new(r as f32);
        self.sh_r = Shelf::new(r as f32);
        self.fs8 = r * 8.0;
        self.ampc = (r * 6.8027210884353747e-08) as f32;
        let w = (r * 0.26179938779914941) / r;
        let (sn, cs) = (w.sin(), w.cos());
        let r1 = 1.0 / (sn + 2.0);
        self.dec = [fl(((1.0 - cs) / (sn * 0.5 + 2.0)) as f32), fl(((cs * -4.0) * r1) as f32), fl(((2.0 - sn) * r1) as f32)];
        self.lfo.phase = 0.0;
        self.s_pw_a = self.pw_a;
        self.s_pw_b = self.pw_b;
        self.s_bal = self.bal;
        self.s_noise = self.noise;
        self.s_lfo_amt = self.lfoamt;
        self.s_eg_amt = self.egamt;
        self.s_mw_amt = self.mwamt;
        self.s_cut = self.cut;
        self.dst_l = [0.0; 4];
        self.dst_r = [0.0; 4];
    }

    fn master_gain(&self, right: bool) -> f32 {
        let g = self.gain * 0.5;
        // the controller pan and the plugin's centre: f = 1
        let f = 1.0f32;
        if g <= 0.0 {
            return 0.0;
        }
        if !right && 1.0 < f {
            return g * (2.0 - f);
        }
        if right && f < 1.0 {
            return g * f;
        }
        g
    }

    fn max_alloc(&self) -> usize {
        let n = if self.npoly <= self.poly { self.npoly } else { self.poly };
        ((n * self.unison).max(0) as usize).min(VOICES)
    }

    fn note_on(&mut self, note: usize, vel7: i32) {
        let v = vel7 as f32 * 0.007_874_016;
        self.vel_tab[note] = v;
        if vel7 == 0 {
            self.note_off_raw(note);
            return;
        }
        self.held[note] = i32t((v * 127.0) as f64);
        if self.arp_on {
            self.arp_event();
            return;
        }
        self.voice_event(note, v);
    }

    fn note_off(&mut self, note: usize) {
        self.vel_tab[note] = 0.0;
        self.note_off_raw(note);
    }

    fn note_off_raw(&mut self, note: usize) {
        self.held[note] = 0;
        if self.arp_on {
            self.arp_event();
            return;
        }
        self.voice_event(note, 0.0);
    }

    fn voice_event(&mut self, note: usize, vel: f32) {
        self.held[note] = i32t((vel * 127.0) as f64);
        if self.poly == 0 {
            return;
        }
        if self.mono {
            self.mono_event(note as i32, vel);
        } else {
            self.poly_event(note as i32, vel);
        }
    }

    fn start_voice(&mut self, i: usize) {
        let (a, d, s, fs8, ea, ed, es) = (self.amp_a as f64, self.amp_d as f64, self.amp_s as f64, self.fs8, self.eg_a as f64, self.eg_d as f64, self.eg_s as f64);
        let lfo = self.lfo;
        let v = &mut self.voices[i];
        v.amp.init(a, d, s, 0.0, -2.5, -2.5, fs8, v.vel as f64);
        v.eg.done = true;
        v.eg.init(ea, ed, es, -2.0, -2.0, -2.0, fs8, 1.0);
        v.lfo = lfo;
        if v.lfo.retrig {
            v.lfo.phase = 0.0;
        }
        self.list_dirty = true;
    }

    fn release_voice(&mut self, i: usize) {
        let (ar, er) = (self.amp_r as f64, self.eg_r as f64);
        let v = &mut self.voices[i];
        v.amp.set_release(ar);
        v.eg.set_release(er);
        v.amp.release();
        v.eg.release();
    }

    fn drift_draw(&mut self) -> f32 {
        self.rng2 = lcg(self.rng2);
        u01(self.rng2) - 1.0
    }

    fn glide_rate(&self, note: i32, gpos: f32) -> f32 {
        if self.glide_mode == 0 || self.glide_mode == 1 {
            (12.0 / (self.fs * self.glide_t as f64)) as f32
        } else {
            (((note as f32 - gpos).abs() as f64) / (self.fs * self.glide_t as f64)) as f32
        }
    }

    fn poly_event(&mut self, note: i32, vel: f32) {
        if vel == 0.0 {
            for j in 0..VOICES {
                if self.voices[j].note == note {
                    self.voices[j].released = true;
                    self.release_voice(j);
                }
            }
            return;
        }
        let r = self.drift_draw();
        let frm = if self.last_note >= 0 { self.last_note } else { note };
        let mut from = frm as f32;
        if self.glide_mode == 1 || self.glide_mode == 3 {
            from = note as f32;
            let (mut best, mut bd) = (-1, 0x80);
            for k in 0..128i32 {
                if self.held[k as usize] != 0 && k != note && (note - k).abs() < bd {
                    bd = (note - k).abs();
                    best = k;
                }
            }
            if best >= 0 {
                from = best as f32;
            }
        }
        let lim = self.max_alloc();
        for u in 0..self.unison {
            let mut chosen = None;
            let (mut old_held, mut old_rel) = (0usize, 0usize);
            for j in 0..lim {
                let v = &self.voices[j];
                if v.note < 0 {
                    chosen = Some(j);
                    break;
                }
                if !v.released {
                    if v.counter < self.voices[old_held].counter {
                        old_held = j;
                    }
                } else if v.counter < self.voices[old_rel].counter {
                    old_rel = j;
                }
            }
            let j = chosen.unwrap_or(if self.voices[old_rel].released { old_rel } else { old_held });
            let counter = self.counter;
            self.counter = self.counter.wrapping_add(1);
            let (drift, vc, unison, glide_t) = ((r + r) * self.drift_amt, self.vel_curve, self.unison, self.glide_t);
            {
                let v = &mut self.voices[j];
                v.counter = counter;
                v.note = note;
                v.uni_i = u;
                v.uni_n = unison;
                v.drift = drift;
                v.vel = powf32(vel, vc);
                v.gpos = from;
                v.released = false;
                if (glide_t as f64) < 0.001 {
                    v.gpos = note as f32;
                }
            }
            self.voices[j].grate = self.glide_rate(note, self.voices[j].gpos);
            self.start_voice(j);
        }
        self.last_note = note;
    }

    fn mono_event(&mut self, note: i32, vel: f32) {
        if vel == 0.0 {
            let (mut best, mut bd) = (-1, 0x80);
            for k in 0..128i32 {
                if self.held[k as usize] != 0 && (note - k).abs() < bd {
                    bd = (note - k).abs();
                    best = k;
                }
            }
            for j in 0..VOICES {
                if self.voices[j].note != note {
                    continue;
                }
                if best >= 0 {
                    let c = self.counter;
                    self.counter = self.counter.wrapping_add(1);
                    let gr = (12.0 / (self.fs * self.glide_t as f64)) as f32;
                    let v = &mut self.voices[j];
                    v.counter = c;
                    v.note = best;
                    v.grate = gr;
                    self.last_note = best;
                } else {
                    self.voices[j].released = true;
                    self.release_voice(j);
                }
            }
            return;
        }
        let r = self.drift_draw();
        let frm = if self.last_note >= 0 { self.last_note } else { note };
        let mut from = frm as f32;
        let head = self.voices[0];
        if (self.glide_mode == 1 || self.glide_mode == 3) && (head.note < 0 || head.released) {
            from = note as f32;
        }
        for u in 0..self.unison {
            let j = u as usize;
            let was_off = self.voices[j].note < 0 || self.voices[j].released;
            let c = self.counter;
            self.counter = self.counter.wrapping_add(1);
            let (drift, unison) = ((r + r) * self.drift_amt, self.unison);
            {
                let v = &mut self.voices[j];
                v.counter = c;
                v.note = note;
                v.drift = drift;
                v.released = false;
                v.uni_i = u;
                v.uni_n = unison;
            }
            self.voices[j].grate = self.glide_rate(note, self.voices[j].gpos);
            if was_off {
                let (vc, glide_t) = (self.vel_curve, self.glide_t);
                let v = &mut self.voices[j];
                v.vel = powf32(vel, vc);
                v.gpos = from;
                if (glide_t as f64) < 0.001 {
                    v.gpos = note as f32;
                }
                self.start_voice(j);
            }
        }
        self.last_note = note;
    }

    fn arp_reset(&mut self) {
        self.arp_phase = 0.0;
        self.arp_toggle = false;
        self.arp_pending = true;
        self.arp_idx = -2;
        self.arp_dir = 1;
        self.arp_cur = [-1; 8];
    }

    fn arp_all_notes_off(&mut self) {
        for k in 0..8 {
            let c = self.arp_cur[k];
            if c >= 0 {
                self.voice_event(c as usize, 0.0);
                self.arp_cur[k] = -1;
            }
        }
    }

    fn arp_event(&mut self) {
        let mut keys = [0i32; 128];
        let mut n = 0;
        for k in 0..128 {
            if self.vel_tab[k] != 0.0 {
                keys[n] = k as i32;
                n += 1;
            }
        }
        if n == 0 {
            if !self.arp_stopped {
                self.arp_stopped = true;
                self.arp_all_notes_off();
                self.arp_reset();
            }
            return;
        }
        if self.arp_stopped {
            self.arp_stopped = false;
            self.arp_all_notes_off();
            self.arp_reset();
        }
        for i in 0..n {
            for o in 0..self.arp_range as usize {
                let idx = (i + o * n).min(127);
                self.arp_note[idx] = keys[i] + 12 * o as i32;
                self.arp_vel[idx] = self.vel_tab[keys[i] as usize];
            }
        }
        self.arp_count = (self.arp_range * n as i32).clamp(1, 128);
    }

    fn arp_tick(&mut self, n: usize) {
        if self.arp_stopped {
            return;
        }
        if self.arp_pending {
            self.arp_pending = false;
            let c = self.arp_count;
            match self.arp_mode {
                0 => {
                    if c <= self.arp_idx || self.arp_idx < 0 {
                        self.arp_idx = 0;
                    }
                }
                1 => {
                    if self.arp_idx < 0 {
                        self.arp_idx = c - 1;
                    }
                }
                2 => {
                    let mut i1 = self.arp_idx;
                    if i1 < -1 {
                        self.arp_idx = 0;
                        self.arp_dir = 1;
                        i1 = 0;
                    } else if i1 < 0 {
                        i1 = 1;
                        self.arp_idx = 1;
                        self.arp_dir = 1;
                    }
                    let i2 = c - 1;
                    if i2 < i1 {
                        i1 = c - 2;
                        self.arp_dir = 0;
                        self.arp_idx = i1;
                    }
                    if i1 < 0 {
                        self.arp_idx = 0;
                        i1 = 0;
                    }
                    if i2 < i1 {
                        self.arp_idx = i2;
                    }
                }
                _ => {
                    self.rng2 = lcg(self.rng2);
                    let mut i = i32t((u01(self.rng2) * c as f32) as f64);
                    self.arp_idx = i;
                    if i < 0 {
                        self.arp_idx = 0;
                        i = 0;
                    }
                    if c <= i {
                        self.arp_idx = c - 1;
                    }
                }
            }
            let (mut note, mut vl) = (-1, 1.0);
            if (0..128).contains(&self.arp_idx) {
                note = self.arp_note[self.arp_idx as usize];
                vl = self.arp_vel[self.arp_idx as usize];
            }
            for j in 0..8 {
                let nn = if j == 0 { note.min(0x7f) } else { -1 };
                if self.arp_cur[j] >= 0 {
                    self.voice_event(self.arp_cur[j] as usize, 0.0);
                }
                self.arp_cur[j] = nn;
                if nn >= 0 {
                    self.voice_event(nn as usize, vl);
                }
            }
            match self.arp_mode {
                0 => self.arp_idx += 1,
                1 => self.arp_idx -= 1,
                2 => self.arp_idx += if self.arp_dir != 0 { 1 } else { -1 },
                _ => {}
            }
        }
        let per = if !self.arp_toggle { self.arp_swing + 1.0 } else { 1.0 - self.arp_swing };
        let mut ph = n as f64 * (((0.066666666666666666 / self.arp_div) * self.tempo) / self.fs) + self.arp_phase;
        self.arp_phase = ph;
        if per <= ph {
            let mut t = self.arp_toggle;
            while per <= ph {
                t = !t;
                ph -= per;
            }
            self.arp_phase = ph;
            self.arp_pending = true;
            self.arp_toggle = t;
        }
    }

    fn pitch(&self, v: &Voice) -> f32 {
        let oct = if self.octaver && v.uni_i & 1 != 0 { 12.0 } else { 0.0 };
        let spread = if v.uni_n > 1 { ((v.uni_i as f32 * self.uni_detune) / (v.uni_n - 1) as f32) - self.uni_detune * 0.5 } else { 0.0 };
        let mut t = self.pitch_ofs + v.gpos;
        t += spread + self.host_t[v.note as usize];
        t += oct;
        t += v.drift;
        t += self.pb_range * self.pb;
        t
    }

    fn freq(&self, v: &Voice) -> f32 {
        let p = (self.pitch(v) - 57.0) * 0.083_333_336;
        (2f64.powf(p as f64) * 220.0) as f32
    }

    fn pan_gain(&self, v: &Voice, right: bool) -> f32 {
        let mut f = 0.0;
        if v.uni_n > 1 {
            f = v.uni_i as f32 / (v.uni_n - 1) as f32;
            f = (f + f) - 1.0;
        }
        f *= self.uni_pan;
        if right {
            (clampf(1.0 - f, 0.0, 1.0) * self.host_tr[v.note as usize]) * 0.5
        } else {
            (clampf(f + 1.0, 0.0, 1.0) * self.host_tl[v.note as usize]) * 0.5
        }
    }

    fn glide(v: &mut Voice, n: usize) {
        let t = v.note as f32;
        let mut g = v.gpos;
        if g < t {
            g += n as f32 * v.grate;
            v.gpos = g;
            if t < g {
                v.gpos = t;
                return;
            }
        }
        if g <= t {
            return;
        }
        g -= n as f32 * v.grate;
        v.gpos = g;
        if t <= g {
            return;
        }
        v.gpos = t;
    }

    fn phase2(p1: f32, pw: f32) -> f32 {
        let mut p2 = p1 - (0.98999999999999999 - pw as f64 * 0.48999999999999999) as f32;
        if p2 < 0.0 {
            p2 += 1.0;
        }
        p2
    }

    fn block(&mut self, i: usize, n8: usize) {
        let mut v = self.voices[i];
        Self::glide(&mut v, n8);
        if v.amp.done {
            Self::kill_voice(&mut v);
            self.voices[i] = v;
            self.list_dirty = true;
            return;
        }
        let egv = v.eg.tick(n8);
        v.lfo.rate = self.lfo.rate;
        v.lfo.shape = self.lfo.shape;
        v.lfo.sync = self.lfo.sync;
        let mut lv = v.lfo.tick(self.fs8, self.tempo as f32 as f64, n8, &mut self.rng3);
        if self.mw_dest == 1 {
            lv *= self.s_mw_amt * self.mw;
        }
        let av = v.amp.tick(n8) * 10.0;
        let mut pan = 0.5;
        if self.lfo_dest == 5 {
            pan = ((lv * self.s_lfo_amt) + 1.0) * 0.5;
        }
        let pan = clampf(pan, 0.0, 1.0);
        let inv = 1.0 / n8 as f32;
        let gl = self.pan_gain(&v, false);
        let d = (((gl * av) * pan) - v.g130) * inv;
        let gr = self.pan_gain(&v, true);
        let d2 = (((gr * av) * (1.0 - pan)) - v.g138) * inv;
        v.g130 = fl(v.g130);
        v.d134 = fl(d);
        v.g138 = fl(v.g138);
        v.d13c = fl(d2);
        v.g140 = fl(v.g140);
        v.g144 = fl(v.g144);
        let nl = v.nlv;
        v.dnlv = fl((self.s_noise - nl) * inv);
        v.nlv = fl(nl);
        self.osc_a(&mut v, n8, egv, lv);
        self.osc_b(&mut v, n8, egv, lv);
        self.filt(&mut v, egv, lv);
        self.voices[i] = v;
    }

    fn osc_a(&self, v: &mut Voice, n8: usize, egv: f32, lv: f32) {
        let mut f = self.freq(v);
        let mut pw = self.s_pw_a;
        if self.eg_dest == 1 || self.eg_dest == 2 {
            let x = ((i32t((self.s_eg_amt * 24.0) as f64) as f32) * egv) * 0.083_333_336;
            f = (2f64.powf(x as f64) * f as f64) as f32;
        }
        if self.eg_dest == 3 || self.eg_dest == 4 {
            pw += egv * self.s_eg_amt;
        }
        if self.lfo_dest == 1 || self.lfo_dest == 2 {
            let l = self.s_lfo_amt;
            let x = ((l * l) * (l * l)) * lv;
            let x = if l > 0.0 { x * 2.0 } else { x * -2.0 };
            f *= powf32(2.0, x);
        }
        if self.lfo_dest == 3 || self.lfo_dest == 4 {
            pw += lv * self.s_lfo_amt;
        }
        if self.mw_dest == 2 {
            let m = self.s_mw_amt;
            f *= powf32(2.0, (((m * m) * m) * self.mw) * 2.0);
        } else if self.mw_dest == 3 || self.mw_dest == 4 {
            pw += self.s_mw_amt * self.mw;
        }
        let mut f = f.max(0.0);
        let pw = clampf(pw, 0.0, 1.0);
        if f as f64 > self.fs8 * 0.5 {
            f = (self.fs8 * 0.5) as f32;
        }
        let inc = (f as f64 / self.fs8) as f32;
        let lv0 = v.lv_a;
        v.dlv_a = fl((((1.0 - self.s_bal) * (1.0 - self.s_noise)) - lv0) / n8 as f32);
        v.lv_a = fl(lv0);
        let p1 = v.p_a1;
        v.inc_a = fl(inc);
        v.p_a1 = fl(p1);
        v.p_a2 = fl(Self::phase2(p1, pw));
    }

    fn osc_b(&self, v: &mut Voice, n8: usize, egv: f32, lv: f32) {
        let x = ((self.sem_b as f32) + self.det_b) * 0.083_333_336;
        let mut f = (self.freq(v) as f64 * 2f64.powf(x as f64)) as f32;
        let mut pw = self.s_pw_b;
        if self.eg_dest == 2 {
            let y = ((i32t((self.s_eg_amt * 24.0) as f64) as f32) * egv) * 0.083_333_336;
            f = (2f64.powf(y as f64) * f as f64) as f32;
        } else if self.eg_dest == 4 {
            pw += egv * self.s_eg_amt;
        }
        if self.lfo_dest == 2 {
            let l = self.s_lfo_amt;
            let y = ((l * l) * (l * l)) * lv;
            let y = if l > 0.0 { y * 2.0 } else { y * -2.0 };
            f *= powf32(2.0, y);
        } else if self.lfo_dest == 4 {
            pw += lv * self.s_lfo_amt;
        }
        if self.mw_dest == 4 {
            pw += self.s_mw_amt * self.mw;
        }
        let mut f = f.max(0.0);
        let pw = clampf(pw, 0.0, 1.0);
        if f as f64 > self.fs8 * 0.5 {
            f = (self.fs8 * 0.5) as f32;
        }
        let inc = (f as f64 / self.fs8) as f32;
        let lv0 = v.lv_b;
        v.dlv_b = fl((((1.0 - self.s_noise) * self.s_bal) - lv0) / n8 as f32);
        v.lv_b = fl(lv0);
        let p1 = v.p_b1;
        v.inc_b = fl(inc);
        v.p_b1 = fl(p1);
        v.p_b2 = fl(Self::phase2(p1, pw));
    }

    fn filt(&self, v: &mut Voice, egv: f32, lv: f32) {
        let p = self.pitch(v);
        let mut x = ((p - 56.0) * self.kbd) as f64 * 0.0084;
        x += ((v.vel as f64 - 0.5) * self.veltrk as f64) * 0.5;
        let add = |x: f64, a: f32, m: f32| {
            let t = ((a * a) * m) as f64;
            if a > 0.0 {
                x + t
            } else {
                x - t
            }
        };
        if self.eg_dest == 0 {
            x = add(x, self.s_eg_amt, egv);
        }
        if self.lfo_dest == 0 {
            x = add(x, self.s_lfo_amt, lv);
        }
        if self.mw_dest == 0 {
            x = add(x, self.s_mw_amt, self.mw);
        }
        x = (self.s_cut as f64 * 1.1 + x).clamp(0.0, 0.91);
        let w = 2f64.powf(x * 10.0 + 6.0) / self.fs8;
        let kk = ((w * 3.6 - (w * 1.6) * w) - 1.0) as f32;
        v.k = kk;
        v.g = (kk + 1.0) * 0.5;
        let ex = (1.386249 - x * 1.5233505494505493).exp() + 1.0;
        let r = (self.reso as f64).clamp(0.0, 1.0);
        v.res = ((ex * r) * 2.05344) as f32;
        let (mut a11, mut a0, mut a1) = (0.0f32, 0.0f32, 0.0f32);
        match self.fmode {
            0 => a11 = 1.0,
            1 => a0 = 1.0,
            _ => a1 = 1.0,
        }
        a0 *= 3.0;
        v.ma4 = a1;
        v.ma0 = -a0;
        v.m9c = (a11 - a1) + a0;
    }

    /// One engine chunk (at most 64 samples).
    fn process(&mut self, out_l: &mut [f32], out_r: &mut [f32]) {
        let n = out_l.len();
        let c = 0.039_999_999;
        self.s_pw_a += (self.pw_a - self.s_pw_a) * c;
        self.s_pw_b += (self.pw_b - self.s_pw_b) * c;
        self.s_bal += (self.bal - self.s_bal) * c;
        self.s_noise += (self.noise - self.s_noise) * c;
        self.s_lfo_amt += (self.lfoamt - self.s_lfo_amt) * c;
        self.s_eg_amt += (self.egamt - self.s_eg_amt) * c;
        self.s_mw_amt += (self.mwamt - self.s_mw_amt) * c;
        self.s_cut += (self.cut - self.s_cut) * c;
        if self.list_dirty {
            self.active.clear();
            for j in 0..VOICES {
                if self.voices[j].note >= 0 {
                    self.active.push(j);
                }
            }
            self.list_dirty = false;
        }
        let n8 = n * 8;
        out_l.fill(0.0);
        out_r.fill(0.0);
        let cnt = self.active.len();
        if cnt > 0 {
            let mut first = true;
            for k in 0..cnt {
                let i = self.active[k];
                if self.voices[i].note < 0 {
                    continue;
                }
                self.block(i, n8);
                if self.voices[i].note < 0 {
                    continue;
                }
                self.render1(i, n8, first);
                first = false;
            }
            if first {
                self.buf_l[..n8].fill(0.0);
                self.buf_r[..n8].fill(0.0);
            }
            self.decimate(out_l, out_r);
        }
        self.run_gate(out_l, out_r, cnt);
        for i in 0..n {
            out_l[i] = self.sh_l.tick(out_l[i]);
            out_r[i] = self.sh_r.tick(out_r[i]);
        }
        self.delay.tempo = self.tempo;
        let (tl, tr) = (self.delay.t_l, self.delay.t_r);
        self.delay.set_time(0, tl);
        self.delay.set_time(1, tr);
        self.chorus.run(out_l, out_r);
        self.delay.run(out_l, out_r);
        if self.arp_on {
            self.arp_tick(n);
        }
        let (tl, tr) = (self.master_gain(false), self.master_gain(true));
        let kk = 0.004_999_999_9;
        for i in 0..n {
            out_l[i] *= self.mg_l;
            out_r[i] *= self.mg_r;
            self.mg_l += (tl - self.mg_l) * kk;
            self.mg_r += (tr - self.mg_r) * kk;
        }
        let (fs, tempo) = (self.fs, self.tempo);
        self.lfo.tick(fs, tempo, n, &mut self.rng3);
    }

    fn run_gate(&mut self, l: &mut [f32], r: &mut [f32], nvoices: usize) {
        let gt = &mut self.gate;
        if nvoices == 0 {
            gt.reset();
            return;
        }
        if self.playing {
            let d = (self.songpos * 4.0) / gt.div;
            let u = d as i64 as u32;
            gt.step = (u & 15) as usize;
            gt.ph = d - u as i32 as f64;
        }
        if 0.001 > gt.mix {
            return;
        }
        let mut inc = 1.0;
        if gt.div > 0.0 {
            inc = (0.066666666666666666 / gt.div) * self.tempo;
        }
        inc /= self.fs;
        for i in 0..l.len() {
            let p = inc + gt.ph;
            gt.ph = p;
            if p > 1.0 {
                gt.step = if gt.step + 1 > 15 { 0 } else { gt.step + 1 };
                gt.ph = p - 1.0;
            }
            let mut g = (((1.0 - gt.steps[gt.step] * gt.mix) - gt.g) * gt.smooth) + gt.g;
            gt.g = g;
            if g < 1e-6 && g > -1e-6 {
                gt.g = 0.0;
                g = 0.0;
            }
            l[i] *= g;
            r[i] *= gt.g;
        }
    }

    fn render1(&mut self, i: usize, n8: usize, first: bool) {
        let (ac, sh_a, sh_b, sync_on, ring) = (self.ampc, self.shape_a, self.shape_b, self.sync_on, self.ring);
        let mut r = self.rng1;
        let v = &mut self.voices[i];
        for s in 0..n8 {
            let (mut a1, mut a2, mut b1, mut b2) = (v.p_a1 - v.inc_a, v.p_a2 - v.inc_a, v.p_b1 - v.inc_b, v.p_b2 - v.inc_b);
            let nl = v.nlv;
            r = lcg(r);
            let nz = ((r as f64 * 2.3283064370807974e-10) as f32 - 0.125) * nl;
            if a1 < 0.0 {
                a1 += 1.0;
            }
            if a2 < 0.0 {
                a2 += 1.0;
            }
            let mut w = 0.0;
            if b1 < 0.0 {
                b1 += 1.0;
                w = 1.0;
            }
            if b2 < 0.0 {
                b2 += 1.0;
            }
            if sync_on {
                let t = a1 * w;
                a2 -= t;
                a1 -= t;
            }
            v.p_a1 = a1;
            v.p_a2 = a2;
            v.p_b1 = b1;
            v.p_b2 = b2;
            let b = b1 - b2 * sh_b;
            let mut a = a1 - a2 * sh_a;
            let xb = v.lv_b * b;
            if ring {
                a *= b;
            }
            let mut x = v.lv_a * a;
            x += xb;
            x += nz;
            x -= 0.419_999_99;
            x -= v.y[3] * v.res;
            if x < 0.0 {
                x /= ((x * x) * 3.0) + 1.0;
            }
            let (kk, gg) = (v.k, v.g);
            let y0 = ((x + v.xin[0]) * gg) - kk * v.y[0];
            v.xin[0] = x;
            v.y[0] = y0;
            let y1 = ((y0 + v.xin[1]) * gg) - kk * v.y[1];
            v.xin[1] = y0;
            v.y[1] = y1;
            let y2 = ((y1 + v.xin[2]) * gg) - kk * v.y[2];
            v.xin[2] = y1;
            v.y[2] = y2;
            let y3 = ((y2 + v.xin[3]) * gg) - kk * v.y[3];
            v.xin[3] = y2;
            v.y[3] = y3;
            let mut o = ((y2 * v.ma0) + (y3 * v.m9c)) + (x * v.ma4);
            let dcn = ((o - v.dc) * 9.999_999_7e-5) + v.dc;
            o -= dcn;
            v.dc = fl(dcn);
            v.g130 += v.d134;
            v.g138 += v.d13c;
            v.nlv = nl + v.dnlv;
            v.lv_a += v.dlv_a;
            v.lv_b += v.dlv_b;
            v.g140 += (v.g130 - v.g140) * ac;
            v.g144 += (v.g138 - v.g144) * ac;
            let (l, rr) = (o * v.g140, o * v.g144);
            if first {
                self.buf_l[s] = l;
                self.buf_r[s] = rr;
            } else {
                self.buf_l[s] += l;
                self.buf_r[s] += rr;
            }
        }
        self.rng1 = r;
    }

    fn decimate(&mut self, out_l: &mut [f32], out_r: &mut [f32]) {
        let [g, a1, a2] = self.dec;
        for ch in 0..2 {
            let (st, buf, out) = if ch == 0 { (&mut self.dst_l, &self.buf_l, &mut *out_l) } else { (&mut self.dst_r, &self.buf_r, &mut *out_r) };
            let [mut xo, mut xm, mut yo, mut yn] = *st;
            for i in 0..out.len() {
                for j in 0..8 {
                    let x = buf[i * 8 + j];
                    let y = ((((x + xo) + (xm + xm)) * g) - yn * a1) - yo * a2;
                    xo = xm;
                    xm = x;
                    yo = yn;
                    yn = y;
                }
                out[i] = yn;
                xo = fl(xo);
                xm = fl(xm);
                yo = fl(yo);
                yn = fl(yn);
            }
            *st = [xo, xm, yo, yn];
        }
    }
}

// ------------------------------------------------------------------------------ the device

/// FL's host side: note slots with their pitch offsets, the per-note level tables.
struct Viper {
    eng: Box<Engine>,
    on: [bool; 128],
    cents: [f32; 128],
    last: Vec<f32>,
    l: [f32; CHUNK],
    r: [f32; CHUNK],
}

impl Viper {
    fn new() -> Self {
        let mut v = Self { eng: Engine::new(), on: [false; 128], cents: [0.0; 128], last: vec![f32::NAN; P.len()], l: [0.0; CHUNK], r: [0.0; CHUNK] };
        v.eng.npoly = v.eng.max_voices;
        v.eng.set_rate(44100.0);
        v
    }

    /// The per-note tables: every note level at the centre pan law, its pitch offset.
    fn tables(&mut self) {
        let g = std::f64::consts::FRAC_1_SQRT_2 as f32;
        for i in 0..128 {
            self.eng.host_tl[i] = g;
            self.eng.host_tr[i] = g;
            self.eng.host_t[i] = self.cents[i] * 0.01;
        }
    }

    fn event(&mut self, e: &MidiEvent) {
        let k = e.d1.min(127) as usize;
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => {
                if self.on[k] {
                    self.eng.note_off(k);
                }
                self.on[k] = true;
                self.cents[k] = 0.0;
                self.tables();
                // FL's wrapper: the note level (11^(1.28·v) - 1)/10, then a MIDI velocity from it
                let iv = super::voice::velocity_level(e.d2 as f64 / 127.0);
                let x = iv * 10.0 + 1.0;
                let vel = (((x as f64).ln() as f32 * 0.328_458_73) * 127.0) as f64;
                self.eng.note_on(k, i32t(vel).clamp(0, 127));
            }
            0x80 | 0x90 => {
                if self.on[k] {
                    self.eng.note_off(k);
                }
            }
            0xb0 if e.d1 == 1 => self.eng.set_param(157, e.d2 as f32 / 127.0),
            0xb0 if e.d1 == 120 || e.d1 == 123 => self.eng.all_notes_off_raw(),
            0xe0 => {
                let v = ((e.d2 as i32) << 7 | e.d1 as i32) as f32 / 16383.0;
                self.eng.set_param(158, v);
            }
            _ if e.status == TUNING => {
                self.cents[k] = e.tuning as f32 / 100.0;
                self.tables();
            }
            _ => {}
        }
    }
}

impl Dsp for Viper {
    fn reset(&mut self, sr: f32) {
        let sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        if self.eng.fs as i32 != sr as i32 {
            self.eng.set_rate(sr);
        } else {
            self.eng.all_notes_off_raw();
        }
        self.on = [false; 128];
        self.tables();
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        for (k, (i, m, _)) in TABLE.iter().enumerate() {
            if cx.p[k] != self.last[k] {
                self.last[k] = cx.p[k];
                self.eng.set_param(*i, to_fl(*m, cx.p[k]));
            }
        }
        self.eng.tempo = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 120.0 };
        self.eng.playing = cx.transport.playing;
        let mut pos_beats = cx.transport.beat;
        let [l, r] = output;
        let n = l.len();
        let mut ev = 0;
        let mut pos = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            let len = (until - pos).min(CHUNK);
            if self.eng.playing {
                self.eng.songpos = pos_beats;
            }
            let (cl, cr) = (&mut self.l[..len], &mut self.r[..len]);
            self.eng.process(cl, cr);
            l[pos..pos + len].copy_from_slice(cl);
            r[pos..pos + len].copy_from_slice(cr);
            pos_beats += self.eng.tempo / 60.0 * len as f64 / self.eng.fs;
            pos += len;
        }
        while ev < events.len() {
            self.event(&events[ev]);
            ev += 1;
        }
        // note slots whose note ended and no voice still plays
        for k in 0..128 {
            if self.on[k] && self.eng.vel_tab[k] == 0.0 && !self.eng.voices[..VOICES].iter().any(|v| v.note == k as i32) {
                self.on[k] = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::plugins::MidiEvent;

    /// A note at the defaults sounds, stays finite and ends after its release; the 440 Hz key
    /// (69) is about 440 Hz with the filter open.
    #[test]
    fn viper_plays() {
        let mut p = crate::plugins::builtin::create("karvus.viper", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let zero = vec![0.0f32; 512];
        let mut y = Vec::new();
        for b in 0..200 {
            let ev = match b {
                0 => vec![MidiEvent { offset: 0, status: 0x90, d1: 69, d2: 100, tuning: 0 }],
                60 => vec![MidiEvent { offset: 0, status: 0x80, d1: 69, d2: 0, tuning: 0 }],
                _ => vec![],
            };
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            assert!(l.iter().chain(&r).all(|x| x.is_finite()));
            y.extend(l);
        }
        let s = &y[4800..28800];
        let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.05 && peak < 4.0, "peak {peak}");
        let ups = s.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
        let hz = ups / (s.len() as f64 / 48000.0);
        assert!((hz - 440.0).abs() < 10.0, "{hz} Hz");
        assert!(y[150 * 512..].iter().all(|x| x.abs() < 1e-3), "still sounding");
    }

    /// The 0..1 controls (oscillator balance, mixes, envelope times) take any value, not
    /// just their ends.
    #[test]
    fn continuous_controls() {
        let mut p = crate::plugins::builtin::create("karvus.viper", 48000.0).unwrap();
        let i = super::TABLE.iter().position(|(_, _, d)| d.name == "Osc balance").unwrap();
        p.set_param(i, 0.37);
        let v = p.param_info(i).unwrap().value;
        assert!((v - 0.37).abs() < 1e-3, "balance {v}");
        assert_eq!(p.param_info(i).unwrap().steps, 0);
        let semis = super::TABLE.iter().position(|(_, _, d)| d.name == "Osc B semitones").unwrap();
        assert_eq!(crate::plugins::builtin::from_norm(&super::TABLE[semis].2, 0.51), 0.0);
    }

    /// FL's defaults state maps onto the device's defaults.
    #[test]
    fn viper_state() {
        let mut s = b"SSLF\0\0\0\0Ver4".to_vec();
        s[8..12].copy_from_slice(&0x5665_7234u32.to_le_bytes());
        for i in 0..super::FL_PARAMS {
            let v = if (0x51..0x51 + 0x4a).contains(&i) { -1.0 } else { super::Engine::default_param(i) };
            s.extend(v.to_le_bytes());
        }
        let p = super::poizone_params(&s).unwrap();
        for (k, (_, _, d)) in super::TABLE.iter().enumerate() {
            assert!((p[k] - d.default).abs() < 1e-4, "{}: {} vs {}", d.name, p[k], d.default);
        }
    }
}
