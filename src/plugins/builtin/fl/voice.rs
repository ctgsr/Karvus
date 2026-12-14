// SPDX-License-Identifier: AGPL-3.0-or-later
//! The channel voice processor FL Studio's own generators carry: five articulators (pan,
//! volume, cutoff, resonance, pitch: envelopes with tensions and LFOs, stepped once per
//! sequencer tick), the channel filter (fast LP, 12 dB LP / BP / HP / band stop, 24 dB LP,
//! SVF LP x1 / x2, Mod X / Y), the pan law, the gain ramps and the end fade. Ported from LYNX
//! SHARE (src/core/FlVoiceProcessor.h, AGPL-3.0-or-later, © the LYNX SHARE authors), a
//! clean-room rebuild; the x87 filters run in f64 here.
//!
//! The settings are FL's 364-byte channel snapshot: five 68-byte records, Mod X at 0x15c,
//! Mod Y at 0x160 and the filter type at 0x168. The Karvus devices show the volume envelope
//! and the filter as knobs (`ENV_P`), written over the snapshot before it is built.

use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use std::sync::OnceLock;

pub const SNAPSHOT: usize = 364;

/// The host's sine table: 16384 points of sin(2iπ/16384).
pub fn sine_table() -> &'static [f32; 16384] {
    static T: OnceLock<Box<[f32; 16384]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0.0f32; 16384]);
        for (i, v) in t.iter_mut().enumerate() {
            *v = ((2 * i) as f64 * std::f64::consts::PI / 16384.0).sin() as f32;
        }
        t
    })
}

struct LfoTables {
    tri: [f32; 16384],
    sqr: [f32; 16384],
}

fn lfo_tables() -> &'static LfoTables {
    static T: OnceLock<Box<LfoTables>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new(LfoTables { tri: [0.0; 16384], sqr: [0.0; 16384] });
        for i in 0..8192usize {
            t.tri[(i + 0x3000) & 0x3fff] = ((i << 2) as f64 / 16384.0 + -1.0) as f32;
        }
        for i in 8192..16384usize {
            t.tri[(i + 0x3000) & 0x3fff] = (1.0 - ((i - 0x2000) * 4) as f64 / 16384.0) as f32;
        }
        for i in 0..16384 {
            t.sqr[i] = if i < 8192 { 1.0 } else { -1.0 };
        }
        t
    })
}

fn lfo_table(shape: i32) -> &'static [f32; 16384] {
    match shape.clamp(0, 2) {
        0 => sine_table(),
        1 => &lfo_tables().tri,
        _ => &lfo_tables().sqr,
    }
}

/// Warm the shared tables on the UI thread.
pub fn warm() {
    sine_table();
    lfo_tables();
    end_table();
}

/// The pan law: gains for a pan -1..1 and a volume.
pub fn pan_law(pan: f32, vol: f32) -> (f32, f32) {
    let t = (1.0 + pan.clamp(-1.0, 1.0) as f64) * std::f64::consts::FRAC_PI_4;
    ((t.cos() * vol as f64) as f32, (t.sin() * vol as f64) as f32)
}

/// Per-sample step towards the target, limited; a limited ramp that would end below 2^-24
/// ends at 0. May change the target to where the ramp ends.
pub fn ramp_step(target: &mut f32, prev: f32, n: usize, limit: f32) -> f32 {
    let mut step = *target - prev;
    if step != 0.0 {
        step /= n as f32;
        if step.abs() > limit {
            step = limit.copysign(step);
            *target = prev + step * n as f32;
            if target.to_bits() & 0x7fff_ffff < 864_026_624 {
                *target = 0.0;
                step = -prev / n as f32;
            }
        }
    }
    step
}

/// A knob value as a number of ticks.
fn to_ticks(v: i32, e: f64) -> i32 {
    if v < 0x65 {
        return 0;
    }
    let x = (v as f64 * 1.52587890625e-05) as f32;
    let d = (x as f64 * 1001f64.ln()).exp();
    (((d - 1.0) as f32) as f64 * e).round_ties_even() as i32
}

#[derive(Clone, Copy, Default)]
struct Tension {
    v: f32,
    inv: f32,
    l: f32,
}

fn make_tension(t: i32) -> Tension {
    let sign = t.signum() as f32;
    let a = ((t as f32 * 0.0078125) as f64).abs();
    let d = ((a as f32) as f64 * 6347f64.ln()).exp();
    let mut r = Tension { v: (sign * (d - 1.0) as f32) * 0.1, ..Default::default() };
    if r.v != 0.0 {
        r.inv = (1.0 / (r.v as f64).abs()) as f32;
        r.l = ((r.v as f64).abs() + 1.0).ln() as f32;
    }
    r
}

fn shape(x: f32, t: &Tension) -> f32 {
    let mut d = x as f64;
    if t.v != 0.0 {
        d = if t.v > 0.0 { 1.0 - (((1.0 - d) * t.l as f64).exp() - 1.0) * t.inv as f64 } else { ((d * t.l as f64).exp() - 1.0) * t.inv as f64 };
    }
    d as f32
}

fn unshape(y: f32, t: &Tension) -> f32 {
    let mut d = y as f64;
    if t.v != 0.0 {
        d = if t.v > 0.0 { 1.0 - ((1.0 - d) * (t.v as f64).abs() + 1.0).ln() / t.l as f64 } else { (d * (t.v as f64).abs() + 1.0).ln() / t.l as f64 };
    }
    d as f32
}

/// One articulator's settings (a 17-int record).
#[derive(Clone, Copy)]
pub struct Rec {
    flags: i32,
    pub enabled: i32,
    attack_raw: i32,
    pub amount_raw: i32,
    pub lfo_amount_raw: i32,
    delay: i32,
    hold: i32,
    lfo_delay: i32,
    att: f32,
    sus: f32,
    dec: f32,
    rel: f32,
    pub amt: f32,
    lfo_fade: f32,
    pub lfo_amt: f32,
    lfo_inc: u32,
    global_phase: u32,
    table: &'static [f32; 16384],
    tens: [Tension; 3],
}

impl Default for Rec {
    fn default() -> Self {
        Self { flags: 0, enabled: 0, attack_raw: 0, amount_raw: 0, lfo_amount_raw: 0, delay: 0, hold: 0, lfo_delay: 0, att: 0.0, sus: 0.0, dec: 0.0, rel: 0.0, amt: 0.0, lfo_fade: 0.0, lfo_amt: 0.0, lfo_inc: 0, global_phase: 0, table: sine_table(), tens: [Tension::default(); 3] }
    }
}

impl Rec {
    fn build(&mut self, r: &[i32; 17], ppq: i32, tempo: f64) {
        self.flags = r[0];
        self.enabled = r[1];
        self.attack_raw = r[3];
        self.amount_raw = r[8];
        self.lfo_amount_raw = r[11];
        let d6 = (((ppq >> 2) as f64 / 48.0) * 24576.0) / 1000.0;
        let e = if self.flags & 1 != 0 { d6 } else { (d6 * tempo) / 120.0 };
        self.delay = to_ticks(r[2], e);
        self.att = (1.0 / (to_ticks(r[3], e) + 1) as f64) as f32;
        self.hold = to_ticks(r[4], e);
        self.dec = (-1.0 / (to_ticks(r[5], e) + 1) as f64) as f32;
        self.sus = r[6] as f32 * 0.0078125;
        self.rel = (-1.0 / (to_ticks(r[7], e) + 1) as f64) as f32;
        self.amt = r[8] as f32 * 0.0078125;
        for k in 0..3 {
            self.tens[k] = make_tension(r[14 + k]);
        }
        let e2 = if self.flags & 2 != 0 { d6 } else { (d6 * tempo) / 120.0 };
        self.lfo_delay = to_ticks(r[9], e2);
        self.lfo_fade = (1.0 / (to_ticks(r[10], e2) + 1) as f64) as f32;
        self.lfo_inc = (0x1_0000_0000u64 / to_ticks(r[12], e2).max(3) as u64) as u32;
        self.lfo_amt = r[11] as f32 * 0.0078125;
        self.table = lfo_table(r[13]);
    }
}

/// The built channel settings.
#[derive(Clone, Copy)]
pub struct Settings {
    pub recs: [Rec; 5],
    pub mod_x: i32,
    pub mod_y: i32,
    pub kind: i32,
    has_global: bool,
    /// The rate ratio 44100/fs and the ramp limit 0.001·ratio (3x Osc's; 1 and 0.001 for
    /// generators that don't hand the library their rate).
    pub rate_ratio: f32,
    pub ramp_limit: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { recs: [Rec::default(); 5], mod_x: 256, mod_y: 0, kind: 0, has_global: false, rate_ratio: 1.0, ramp_limit: 0.001 }
    }
}

fn i32_at(s: &[u8], o: usize) -> i32 {
    i32::from_le_bytes(s[o..o + 4].try_into().unwrap())
}

impl Settings {
    pub fn set_rate(&mut self, fs: f64) {
        self.rate_ratio = (44100.0 / fs) as f32;
        self.ramp_limit = (self.rate_ratio as f64 * 0.001) as f32;
    }

    pub fn build(&mut self, s: &[u8; SNAPSHOT], ppq: i32, tempo: f64) {
        let keep = self.has_global;
        let phases: [u32; 5] = std::array::from_fn(|k| self.recs[k].global_phase);
        self.has_global = false;
        for k in 0..5 {
            let r: [i32; 17] = std::array::from_fn(|i| i32_at(s, 0x44 * k + 4 * i));
            self.recs[k].build(&r, ppq, tempo);
            self.has_global |= self.recs[k].flags & 0x20 != 0;
        }
        if keep {
            for k in 0..5 {
                self.recs[k].global_phase = phases[k];
            }
        }
        self.mod_x = i32_at(s, 0x15c);
        self.mod_y = i32_at(s, 0x160);
        self.kind = i32_at(s, 0x168);
    }

    /// A tick: the global LFOs advance.
    pub fn advance_global(&mut self) {
        for r in &mut self.recs {
            if r.flags & 0x20 != 0 {
                r.global_phase = r.global_phase.wrapping_add(r.lfo_inc);
            }
        }
    }

    pub fn reset_global(&mut self) {
        for r in &mut self.recs {
            r.global_phase = 0;
        }
    }
}

const DEFAULT_REC: [i32; 17] = [0, 0, 100, 20000, 20000, 30000, 50, 20000, 0, 100, 20000, 0, 32950, 0, 0, 0, 0];

/// The defaults: neutral records, the volume one with flag 4 and release tension -101.
pub fn default_snapshot() -> [u8; SNAPSHOT] {
    let mut s = [0u8; SNAPSHOT];
    for k in 0..5 {
        let mut r = DEFAULT_REC;
        if k == 1 {
            r[0] = 4;
            r[16] = -101;
        }
        for (i, v) in r.iter().enumerate() {
            s[0x44 * k + 4 * i..0x44 * k + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    s[0x15c..0x160].copy_from_slice(&256i32.to_le_bytes());
    s
}

/// The snapshot of an imported channel: its records over the defaults, and its filter.
pub fn channel_snapshot(envelopes: &[Vec<u8>], filter: Option<(i32, i32, i32)>) -> [u8; SNAPSHOT] {
    let mut s = default_snapshot();
    for (k, e) in envelopes.iter().take(5).enumerate() {
        let n = e.len().min(0x44);
        s[0x44 * k..0x44 * k + n].copy_from_slice(&e[..n]);
    }
    let (x, y, t) = filter.unwrap_or((256, 0, 0));
    s[0x15c..0x160].copy_from_slice(&x.to_le_bytes());
    s[0x160..0x164].copy_from_slice(&y.to_le_bytes());
    s[0x168..0x16c].copy_from_slice(&t.to_le_bytes());
    s
}

// ------------------------------------------------------------------------------ the knobs

fn time_text(v: f32) -> String {
    // the time at 120 BPM in tempo-synced mode, from the tick law at 96 PPQ
    let ticks = to_ticks(v.round() as i32, ((24 as f64 / 48.0) * 24576.0) / 1000.0);
    let secs = ticks as f64 * 60.0 / (120.0 * 96.0);
    if secs < 1.0 {
        format!("{:.0} ms", secs * 1000.0)
    } else {
        format!("{secs:.2} s")
    }
}

pub const FILTER_TYPES: &[&str] = &["Fast LP", "LP", "Band pass", "HP", "Band stop", "LP x2", "SVF LP", "SVF LP x2"];

/// The volume envelope and the channel filter as knobs; `apply_knobs` writes them into the
/// snapshot (the volume record is record 1, at 0x44).
pub const ENV_P: [ParamDesc; 11] = [
    toggle("Envelope", false),
    text("Delay", 0.0, 65536.0, 100.0, time_text),
    text("Attack", 0.0, 65536.0, 20000.0, time_text),
    text("Hold", 0.0, 65536.0, 20000.0, time_text),
    text("Decay", 0.0, 65536.0, 30000.0, time_text),
    text("Sustain", 0.0, 128.0, 50.0, |v| format!("{}%", (v / 128.0 * 100.0).round() as i32)),
    text("Release", 0.0, 65536.0, 20000.0, time_text),
    choice("Filter", FILTER_TYPES, 0.0),
    text("Cutoff", 0.0, 256.0, 256.0, |v| format!("{}%", (v / 256.0 * 100.0).round() as i32)),
    text("Resonance", 0.0, 256.0, 0.0, |v| format!("{}%", (v / 256.0 * 100.0).round() as i32)),
    text("Ticks / beat", 24.0, 960.0, 96.0, |v| format!("{}", v.round() as i32)),
];

/// The knob values of a snapshot (for an import), in `ENV_P` order, with the project's PPQ.
pub fn knobs_of(s: &[u8; SNAPSHOT], ppq: i32) -> [f32; 11] {
    let r = |i: usize| i32_at(s, 0x44 + 4 * i) as f32;
    [r(1).min(1.0), r(2), r(3), r(4), r(5), r(6), r(7), i32_at(s, 0x168).clamp(0, 7) as f32, i32_at(s, 0x15c) as f32, i32_at(s, 0x160) as f32, ppq as f32]
}

/// The snapshot with the knobs (`ENV_P` values from `p`) written over it; returns the PPQ.
pub fn apply_knobs(s: &mut [u8; SNAPSHOT], p: &[f32]) -> i32 {
    let mut put = |o: usize, v: f32| s[o..o + 4].copy_from_slice(&(v.round() as i32).to_le_bytes());
    put(0x44 + 4, (p[0] > 0.5) as i32 as f32);
    for i in 2..=7 {
        put(0x44 + 4 * i, p[i - 1]);
    }
    put(0x168, p[7]);
    put(0x15c, p[8]);
    put(0x160, p[9]);
    (p[10].round() as i32).clamp(24, 960)
}

// ------------------------------------------------------------------------------ per voice

/// Per-voice articulator state.
#[derive(Clone, Copy, Default)]
pub struct Art {
    cnt: i32,
    pub state: i32,
    lfo_delay: i32,
    phase: u32,
    pos: f32,
    pub val: f32,
    fade: f32,
    pub lfo: f32,
}

impl Art {
    fn init(&mut self, s: &Rec) {
        self.cnt = 0;
        if s.delay < 1 || s.enabled == 0 {
            self.state = 1;
            if (s.flags & 4 == 0 || s.enabled != 0) && (s.enabled == 0 || s.attack_raw != 100) {
                self.pos = 0.0;
            } else {
                self.pos = 1.0;
                self.state = if s.hold < 1 { 3 } else { 2 };
            }
        } else {
            self.state = 0;
            self.pos = 0.0;
        }
        self.val = self.pos;
        self.lfo_delay = s.lfo_delay;
        self.phase = 0;
        self.fade = 0.0;
        self.lfo = 0.0;
    }

    fn step(&mut self, s: &Rec) {
        if s.enabled != 0 {
            match self.state {
                2 => {
                    self.cnt += 1;
                    if s.hold <= self.cnt {
                        self.state = 3;
                    }
                }
                0 => {
                    self.cnt += 1;
                    if s.delay <= self.cnt {
                        self.state = 1;
                    }
                }
                1 => {
                    self.pos += s.att;
                    if 1.0 <= self.pos {
                        self.pos = 1.0;
                        if s.hold < 1 {
                            self.state = 3;
                        } else {
                            self.cnt = 0;
                            self.state = 2;
                        }
                    }
                    self.val = shape(self.pos, &s.tens[0]);
                }
                3 => {
                    self.pos += s.dec;
                    self.val = shape(self.pos, &s.tens[1]);
                    if self.val <= s.sus {
                        self.val = s.sus;
                        self.pos = unshape(self.val, &s.tens[1]);
                        self.cnt = 0;
                        self.state = 4;
                    }
                }
                6 => {
                    self.pos += s.rel;
                    self.val = shape(self.pos, &s.tens[2]);
                }
                _ => {}
            }
            if self.state > 2 && self.val < 5.960_464_5e-8 {
                self.val = 0.0;
                self.state = 9;
            }
        }
        if self.lfo_delay == 0 {
            self.phase = if s.flags & 0x20 != 0 { s.global_phase } else { self.phase.wrapping_add(s.lfo_inc) };
            self.lfo = s.table[(self.phase >> 18) as usize];
            if self.fade != 1.0 {
                self.fade = (self.fade + s.lfo_fade).min(1.0);
                self.lfo *= self.fade;
            }
        } else {
            self.lfo_delay -= 1;
        }
    }

    /// The release stage starts from the current level.
    fn release(&mut self, s: &Rec) {
        if self.state < 7 {
            self.pos = unshape(self.val, &s.tens[2]);
            self.cnt = 0;
            self.state = 6;
        }
    }
}

const FILTER_KIND: [[i32; 2]; 8] = [[0, 0], [1, 0], [2, 0], [3, 0], [4, 0], [1, 1], [6, 0], [6, 1]];

fn ln601() -> f32 {
    601f64.ln() as f32
}

fn coef_fast(x: f32, y: f32, r: f32) -> (f32, f32) {
    let c = if !(0.0 < x) {
        0.0
    } else if !(x < 1.0) {
        1.0
    } else {
        let c = ((((x * ln601()) as f64).exp() - 1.0) * (1.0f32 / 600.0) as f64) as f32 * r;
        if !(1.0 > c) {
            1.0
        } else {
            c
        }
    };
    let q = if !(0.0 < y) {
        0.0
    } else {
        let y = y.min(1.0);
        let e = (((1.0 - y * 0.625) * ln601()) as f64).exp();
        1.0 - ((e - 1.0) * (1.0f32 / 600.0) as f64) as f32
    };
    (c, q)
}

fn coef_biquad(kind: i32, x: f32, y: f32, b: &mut [f32; 5], r: f32) -> (f32, f32) {
    let ln51 = 51f64.ln() as f32;
    let ln51r = (51f64.ln() * 80.0 / 128.0) as f32;
    let mut fc = (((((x * ln51) as f64).exp() - 1.0) * 0.0596f32 as f64 + 0.02) * r as f64) as f32;
    let lo = (r as f64 * 0.02) as f32;
    if lo > fc {
        fc = lo;
    } else if fc > 3.0 {
        fc = 3.0;
    }
    let fq = if 0.0 < y { (((((y.min(1.0)) * ln51r) as f64).exp() - 1.0) * 0.4f32 as f64 + 0.1) as f32 } else { 0.1 };
    let (s, co) = ((fc as f64).sin() as f32, (fc as f64).cos() as f32);
    let alpha = (s / (fq * 2.0)) as f64;
    let cs = co as f64;
    let d = 1.0 / (alpha + 1.0);
    let (a1, a2) = ((d * cs * -2.0) as f32, (d * (1.0 - alpha)) as f32);
    let (b0, b1, b2) = match kind {
        1 => {
            let b1 = (d * (1.0 - cs)) as f32;
            (b1 * 0.5, b1, b1 * 0.5)
        }
        2 => ((d * alpha) as f32, 0.0, (d * -alpha) as f32),
        3 => {
            let b1 = (d * -(cs + 1.0)) as f32;
            (-b1 * 0.5, b1, -b1 * 0.5)
        }
        _ => (d as f32, a1, d as f32),
    };
    *b = [b0, b1, b2, a1, a2];
    (fc, fq)
}

fn coef_svf(x: f32, y: f32, r: f32) -> (f32, f32) {
    let c = if !(0.0 < x) {
        0.0
    } else {
        let c = ((((x as f64) * 26f64.ln()).exp() - 1.0) as f32 * 0.04) * r;
        if !(1.0 > c) {
            1.0
        } else {
            c
        }
    };
    let q = if !(0.0 < y) {
        1.0
    } else if !(y < 1.0) {
        0.2
    } else {
        1.0 - y * 0.8
    };
    (c, q)
}

fn flush_small(v: &mut [f32]) {
    for x in v {
        if (x.to_bits() << 1) < (864_026_624u32 << 1) {
            *x = 0.0;
        }
    }
}

/// One-pole with feedback, the coefficient ramped per sample (interleaved stereo).
fn render_fast(st: &mut [f64; 4], damp: f32, x: &[f32], y: &mut [f32], c0: f32, dc: f32) {
    let [mut yl, mut yr, mut vl, mut vr] = *st;
    let (mut c, dcl, dm) = (c0 as f64, dc as f64, damp as f64);
    for i in 0..y.len() / 2 {
        vl += (x[2 * i] as f64 - yl) * c;
        yl += vl;
        vl *= dm;
        y[2 * i] = yl as f32;
        vr += (x[2 * i + 1] as f64 - yr) * c;
        yr += vr;
        vr *= dm;
        y[2 * i + 1] = yr as f32;
        c += dcl;
    }
    let fl = |v: f64| if v.abs() <= 5.960_464_5e-8 { 0.0 } else { v };
    *st = [fl(yl), fl(yr), fl(vl), fl(vr)];
}

/// Direct-form-I biquad; state x1L x1R x2L x2R y1L y1R y2L y2R.
fn render_biquad(st: &mut [f32; 16], b: &[f32; 5], x: Option<&[f32]>, y: &mut [f32]) {
    let [b0, b1, b2, a1, a2] = b.map(|v| v as f64);
    for i in 0..y.len() / 2 {
        for ch in 0..2 {
            let (x2, x1) = (st[2 + ch] as f64, st[ch] as f64);
            st[2 + ch] = st[ch];
            let mut acc = x1 * b1 + x2 * b2;
            let (y2, y1) = (st[6 + ch] as f64, st[4 + ch] as f64);
            st[6 + ch] = st[4 + ch];
            acc = acc - y1 * a1 - y2 * a2;
            let inp = match x {
                Some(x) => x[2 * i + ch],
                None => y[2 * i + ch],
            };
            st[ch] = inp;
            let out = (acc + inp as f64 * b0) as f32;
            st[4 + ch] = out;
            y[2 * i + ch] = out;
        }
    }
    flush_small(&mut st[..8]);
}

/// State-variable low-pass; state lowL lowR bandL bandR.
fn render_svf(st: &mut [f32; 16], fc: f32, fq: f32, x: Option<&[f32]>, y: &mut [f32]) {
    let (f, q) = (fc as f64, fq as f64);
    let (mut ll, mut lr, mut bl, mut br) = (st[0] as f64, st[1] as f64, st[2] as f64, st[3] as f64);
    for i in 0..y.len() / 2 {
        let (xl, xr) = match x {
            Some(x) => (x[2 * i], x[2 * i + 1]),
            None => (y[2 * i], y[2 * i + 1]),
        };
        ll += bl * f;
        bl += (-(bl * q + ll) + xl as f64) * f;
        y[2 * i] = ll as f32;
        lr += br * f;
        br += (-(br * q + lr) + xr as f64) * f;
        y[2 * i + 1] = lr as f32;
    }
    st[0] = ll as f32;
    st[1] = lr as f32;
    st[2] = bl as f32;
    st[3] = br as f32;
    flush_small(&mut st[..8]);
}

/// The per-voice processor.
#[derive(Clone, Copy, Default)]
pub struct Proc {
    pub arts: [Art; 5],
    /// 2 = the volume articulator starts above "attack" (gains start at their target).
    pub first: i32,
    gains_set: bool,
    pub released: bool,
    g_l: f32,
    g_r: f32,
    pub pan: f32,
    pub vol: f32,
    pub cut: f32,
    pub res: f32,
    pub pitch: f32,
    kind: i32,
    stage2: i32,
    active: bool,
    fc: f32,
    fq: f32,
    b: [f32; 5],
    fst: [f64; 4],
    st1: [f32; 16],
    st2: [f32; 16],
    end_pos: i32,
}

impl Proc {
    pub fn init(&mut self, s: &Settings) {
        *self = Self::default();
        for k in 0..5 {
            self.arts[k].init(&s.recs[k]);
        }
        self.first = if self.arts[1].state > 1 { 2 } else { 1 };
        self.vol = 1.0;
        let t = if (0..8).contains(&s.kind) { s.kind as usize } else { 0 };
        self.kind = FILTER_KIND[t][0];
        self.stage2 = FILTER_KIND[t][1];
        self.active = self.kind > 0;
        self.end_pos = -1;
    }

    /// A tick: the articulators step and give pan, volume, cutoff, resonance and pitch.
    pub fn control(&mut self, s: &Settings) {
        for k in 0..5 {
            self.arts[k].step(&s.recs[k]);
        }
        let (a, r) = (&self.arts, &s.recs);
        self.pan = (a[0].lfo * r[0].lfo_amt) * 2.0;
        self.vol = (a[1].val * ((a[1].lfo * r[1].lfo_amt) + 1.0)).max(0.0);
        self.cut = a[2].val * r[2].amt + a[2].lfo * r[2].lfo_amt;
        self.res = a[3].val * r[3].amt + a[3].lfo * r[3].lfo_amt;
        self.pitch = a[4].val * r[4].amount_raw as f32 + a[4].lfo * r[4].lfo_amount_raw as f32;
        if a[1].state == 9 && self.end_pos < 0 {
            self.end_pos = 0;
        }
    }

    /// Released with the end fade started (voice stealing).
    pub fn kill(&mut self) {
        self.released = true;
        if self.end_pos < 0 {
            self.end_pos = 0;
        }
    }

    /// Note off: volume, cutoff, resonance and pitch go to their release stage; with the volume
    /// envelope off the end fade starts at once.
    pub fn release(&mut self, s: &Settings) {
        self.released = true;
        for k in 1..5 {
            self.arts[k].release(&s.recs[k]);
        }
        if s.recs[1].enabled == 0 {
            self.kill();
        }
    }

    /// The channel filter on x (interleaved stereo) into y; may scale the target gains.
    fn filter(&mut self, s: &Settings, x: &[f32], y: &mut [f32], tl: &mut f32, tr: &mut f32) -> bool {
        let n = x.len() / 2;
        let old = self.fc;
        let cx = s.mod_x as f32 * 0.00390625 + self.cut;
        let cy = s.mod_y as f32 * 0.00390625 + self.res;
        match self.kind {
            0 => {
                (self.fc, self.fq) = coef_fast(cx, cy, s.rate_ratio);
                if self.fc.to_bits() != 0x3f80_0000 || self.fq.to_bits() != 0 {
                    self.active = true;
                }
            }
            1..=4 => (self.fc, self.fq) = coef_biquad(self.kind, cx, cy, &mut self.b, s.rate_ratio),
            6 => (self.fc, self.fq) = coef_svf(cx, cy, s.rate_ratio),
            _ => {}
        }
        if !self.active {
            return false;
        }
        match self.kind {
            0 => {
                let start = if self.first > 0 { self.fc } else { old };
                let step = ramp_step(&mut self.fc, start, n, s.ramp_limit);
                render_fast(&mut self.fst, self.fq, x, y, start, step);
            }
            1..=4 => {
                render_biquad(&mut self.st1, &self.b, Some(x), y);
                if self.stage2 != 0 {
                    render_biquad(&mut self.st2, &self.b, None, y);
                    let g = (1.0 - self.fq as f64 * (3.2 - self.fc as f64) * 0.046875) as f32;
                    *tl *= g;
                    *tr *= g;
                }
            }
            6 => {
                render_svf(&mut self.st1, self.fc, self.fq, Some(x), y);
                if self.stage2 != 0 {
                    render_svf(&mut self.st2, self.fc, self.fq + (1.0 - self.fq) * 0.25, None, y);
                }
            }
            _ => return false,
        }
        true
    }

    /// Pan-law gains from the note's volume / pan and the articulators, the filter (into
    /// `scratch`), the end fade and the ramped mix added into l / r. x and scratch hold n
    /// interleaved stereo frames. True when the end fade has finished.
    pub fn mix(&mut self, s: &Settings, x: &mut [f32], scratch: &mut [f32], final_vol: f32, final_pan: f32, l: &mut [f32], r: &mut [f32]) -> bool {
        let n = l.len();
        let (mut tl, mut tr) = pan_law(final_pan + self.pan, final_vol * self.vol);
        if !self.gains_set {
            self.g_l = 0.0;
            self.g_r = 0.0;
            self.gains_set = true;
        }
        if self.first > 1 {
            self.g_l = tl;
            self.g_r = tr;
        }
        let filtered = self.filter(s, &x[..2 * n], &mut scratch[..2 * n], &mut tl, &mut tr);
        let w: &mut [f32] = if filtered { &mut scratch[..2 * n] } else { &mut x[..2 * n] };
        let mut ended = false;
        if self.end_pos >= 0 {
            let tab = end_table();
            let len = tab.len() as i32;
            let k = (len - self.end_pos).clamp(0, n as i32) as usize;
            for j in 0..k {
                let t = tab[self.end_pos as usize + j];
                w[2 * j] *= t;
                w[2 * j + 1] *= t;
            }
            w[2 * k..].fill(0.0);
            self.end_pos += n as i32;
            if self.end_pos >= len {
                ended = true;
            }
        }
        let sl = ramp_step(&mut tl, self.g_l, n, s.ramp_limit);
        let sr = ramp_step(&mut tr, self.g_r, n, s.ramp_limit);
        let (mut a, mut b) = (self.g_l, self.g_r);
        if sl == 0.0 && sr == 0.0 {
            a = tl;
            b = tr;
        }
        for j in 0..n {
            l[j] += w[2 * j] * a;
            r[j] += w[2 * j + 1] * b;
            a += sl;
            b += sr;
        }
        self.g_l = tl;
        self.g_r = tr;
        self.first = 0;
        ended
    }
}

/// The end fade (10 ms at 44.1 kHz, 441 entries at every rate): 0.5·(1 + cos((i + 1)·π/442)).
fn end_table() -> &'static [f32; 441] {
    static T: OnceLock<[f32; 441]> = OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|i| (0.5 * (1.0 + ((i + 1) as f64 * std::f64::consts::PI / 442.0).cos())) as f32))
}

/// FL's note level for a velocity 0..1: (11^(1.28·v) - 1) / 10.
pub fn velocity_level(vel: f64) -> f32 {
    ((11f64.powf(1.28 * vel.clamp(0.0, 1.0)) - 1.0) / 10.0) as f32
}

/// Sequencer ticks for a generator: a tick boundary splits the render, and each tick steps the
/// articulators. While the song plays the ticks follow its position.
#[derive(Clone, Copy, Default)]
pub struct Ticks {
    phase: f64,
    fired: f64,
    last_beat: f64,
}

impl Ticks {
    /// Re-aligns to the song (at the start of a block); returns the ticks per sample.
    pub fn start(&mut self, bpm: f64, ppq: i32, sr: f64, beat: f64, playing: bool) -> f64 {
        if playing && beat != self.last_beat {
            self.phase = beat * ppq as f64;
        }
        self.last_beat = beat;
        bpm.max(1.0) * ppq as f64 / (60.0 * sr)
    }

    /// Before rendering from here: whether a tick falls now, and the samples to the next one.
    pub fn next(&mut self, per_sample: f64, first: bool) -> (bool, usize) {
        let mut tick = false;
        if (self.phase - self.phase.round()).abs() < 1e-9 {
            self.phase = self.phase.round();
            tick = true;
            self.fired = self.phase;
        } else if first && self.phase - self.phase.floor() < per_sample && self.phase.floor() != self.fired {
            tick = true;
            self.fired = self.phase.floor();
        }
        let next = self.phase.floor() + 1.0;
        let to_next = (((next - self.phase) / per_sample - 1e-9).ceil() as usize).max(1);
        (tick, to_next)
    }

    pub fn advance(&mut self, len: usize, to_next: usize, per_sample: f64) {
        self.phase = if len == to_next { self.phase.floor() + 1.0 } else { self.phase + len as f64 * per_sample };
    }
}

/// The `ENV_P` knobs as part of a device's parameter table (call from a const context).
pub const fn env_params<const N: usize, const M: usize>(own: [ParamDesc; N]) -> [ParamDesc; M] {
    let mut out = [ENV_P[0]; M];
    let mut i = 0;
    while i < N {
        out[i] = own[i];
        i += 1;
    }
    while i < M {
        out[i] = ENV_P[i - N];
        i += 1;
    }
    out
}
