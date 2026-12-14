// SPDX-License-Identifier: AGPL-3.0-or-later
//! Poise, Sway and Bloodline: engines compatible with FL Studio's Fruity Balance, Fruity
//! PanOMatic and Fruity Blood Overdrive. Ported from LYNX SHARE (src/core/FruityBasicFx.cpp,
//! AGPL-3.0-or-later, © the LYNX SHARE authors), exact clean-room rebuilds.

use super::{copy_in, db_text, i32_at, matrix, pan_text, ramp, ramp_step, volume_gain, ENGINE_BLOCK};
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use std::sync::OnceLock;
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

// ------------------------------------------------------------------------------ Balance

const BALANCE_P: &[ParamDesc] = &[text("Balance", -128.0, 128.0, 0.0, |v| pan_text(v, 128.0)), text("Volume", 0.0, 320.0, 256.0, |v| db_text(volume_gain(v as i32)))];

pub static BALANCE: Desc = Desc {
    id: "karvus.poise",
    name: "Poise",
    category: "Mixing",
    instrument: false,
    help: "Balance and volume. Also plays the matching effect of imported .flp projects.",
    params: BALANCE_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Balance::default()),
};

/// Parameters from a saved state: 2 × i32 (balance, volume).
pub fn balance_params(d: &[u8]) -> Option<Vec<f32>> {
    Some(vec![i32_at(d, 0)? as f32, i32_at(d, 4)? as f32])
}

#[derive(Default)]
struct Balance {
    raw: Option<(i32, i32)>,
    step: f32,
    target: [f64; 4],
    cur: [f32; 4],
    rate: i32,
    ready: bool,
}

impl Balance {
    fn set(&mut self, pan: i32, vol: i32) {
        let (pan, vol) = (pan.clamp(-128, 128), vol.clamp(0, 320));
        if self.raw == Some((pan, vol)) {
            return;
        }
        self.raw = Some((pan, vol));
        let pi = std::f64::consts::PI;
        let a = ((pan + 128) as f32 * 0.00390625f32) as f64;
        let b = (pan as f32 * 0.0078125f32) as f64;
        let c190 = 1.0 / (0.785_398_163_397_448_3f64.cos() * 10.0);
        let k = (1.0 - ((a - 0.5).abs() * pi).sin() * 0.5) * c190;
        let r = vol as f64 / 320.0;
        let x = (r * 1.25) as f32;
        let gg = ((x as f64 * 11f64.ln()).exp() - 1.0) as f32;
        let g = gg as f64 * k;
        let angle = (b + 1.0) * 0.785_398_163_397_448_3;
        let (sn, cs) = (angle.sin(), angle.cos());
        self.target = [g * cs, g * sn, 0.0, 0.0];
        if a >= 0.5 {
            self.target[3] = self.target[1] - self.target[0];
        } else {
            self.target[2] = self.target[0] - self.target[1];
        }
    }

    fn flush(&mut self) {
        for k in 0..4 {
            self.cur[k] = self.target[k] as f32;
        }
    }

    fn run(&mut self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len();
        if n == 0 {
            return;
        }
        let mut start = [0.0; 4];
        let mut delta = [0.0; 4];
        for k in 0..4 {
            (start[k], delta[k]) = ramp(&mut self.cur[k], self.target[k] as f32, n, self.step);
        }
        matrix(l, r, start, delta);
    }
}

impl Dsp for Balance {
    fn reset(&mut self, sr: f32) {
        self.rate = sr.round() as i32;
        self.ready = false;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], mut output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        copy_in(input, &mut output);
        self.set(cx.p[0].round() as i32, cx.p[1].round() as i32);
        if !self.ready {
            self.step = ramp_step(self.rate) * 10.0;
            self.flush();
            self.ready = true;
        }
        let [l, r] = output;
        for (lc, rc) in l.chunks_mut(ENGINE_BLOCK).zip(r.chunks_mut(ENGINE_BLOCK)) {
            self.run(lc, rc);
        }
    }
}

// ------------------------------------------------------------------------------ Sway (PanOMatic)

/// The LFO period in seconds at 44.1 kHz for a speed control.
fn lfo_period_secs(speed: i32) -> f64 {
    let s = 65536 - speed;
    let x = ((s as f64 / 65536.0) as f32) as f64 * 50001f64.ln();
    let per = (((x.exp() - 1.0) as f32) * s as f32) * (2048.0 / 44100.0) as f32;
    (per as f64).round_ties_even() / 44100.0
}

const SWAY_P: &[ParamDesc] = &[
    text("Pan", 0.0, 256.0, 128.0, |v| pan_text(v - 128.0, 128.0)),
    text("Volume", 0.0, 320.0, 256.0, |v| db_text(volume_gain(v as i32))),
    choice("LFO shape", &["Sine", "Triangle", "Square"], 0.0),
    choice("LFO target", &["Off", "Pan", "Volume"], 0.0),
    text("LFO amount", 0.0, 128.0, 64.0, |v| format!("{}%", (v as f64 * 100.0 / 128.0).round() as i32)),
    text("LFO speed", 0.0, 55000.0, 27500.0, |v| format!("{:.2} s", lfo_period_secs(v as i32))),
];

pub static SWAY: Desc = Desc {
    id: "karvus.sway",
    name: "Sway",
    category: "Mixing",
    instrument: false,
    help: "Pan and volume with a free-running LFO (sine, triangle or square) on the pan or the volume. Also plays the matching effect of imported .flp projects.",
    params: SWAY_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Sway::default()),
};

/// FL's saved state: six i32 in control order.
pub fn panomatic_params(d: &[u8]) -> Option<Vec<f32>> {
    const HI: [i32; 6] = [256, 320, 2, 2, 128, 55000];
    (0..6).map(|i| i32_at(d, 4 * i).map(|v| v.clamp(0, HI[i]) as f32)).collect()
}

/// FL's host LFO tables: sine, triangle, square (16384 points each).
fn host_tables() -> &'static [[f32; 16384]; 3] {
    static T: OnceLock<Box<[[f32; 16384]; 3]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([[0.0f32; 16384]; 3]);
        let pi = std::f64::consts::PI;
        for i in 0..16384 {
            t[0][i] = ((2 * i) as f64 * pi / 16384.0).sin() as f32;
            t[2][i] = if i < 0x2000 { 1.0 } else { -1.0 };
        }
        for i in 0..0x2000 {
            t[1][(i + 0x3000) & 0x3fff] = ((i * 4) as f64 / 16384.0 + -1.0) as f32;
        }
        for i in 0x2000..0x4000 {
            t[1][(i + 0x3000) & 0x3fff] = (1.0 - ((i - 0x2000) * 4) as f64 / 16384.0) as f32;
        }
        t
    })
}

#[derive(Default)]
struct Sway {
    raw: [i32; 6],
    known: bool,
    pan: f32,
    vol: f32,
    amount: f32,
    step: f32,
    phase: u32,
    inc: u32,
    rate: i32,
    dirty: bool,
    cur: [f32; 4],
    target: [f32; 4],
    ready: bool,
}

impl Sway {
    fn set(&mut self, s: [i32; 6]) {
        let all = !self.known;
        let r = self.raw;
        if all || s[0] != r[0] {
            self.pan = (s[0] - 128) as f32 * 0.0078125;
        }
        if all || s[1] != r[1] {
            self.vol = volume_gain(s[1]);
        }
        if all || s[3] != r[3] || s[4] != r[4] {
            self.amount = s[4] as f32 * if s[3] == 1 { 0.0078125 } else { 0.00390625 };
        }
        if all || s[5] != r[5] {
            // the period in samples: (50001^(s/65536) - 1)·s·(2048/fs), s = 65536 - speed
            let sp = 65536 - s[5];
            let x = ((sp as f64 / 65536.0) as f32) as f64 * 50001f64.ln();
            let per = (((x.exp() - 1.0) as f32) * sp as f32) * (2048.0 / self.rate as f64) as f32;
            let samples = (per as f64).round_ties_even().max(2.0) as u64;
            self.inc = ((1u64 << 32) / samples) as u32;
        }
        if all || s != r {
            self.dirty = true;
        }
        self.raw = s;
        self.known = true;
    }

    fn gains(&mut self, p: f32, v: f32) {
        if p >= 0.0 {
            let a = 1.0 - p;
            self.target[3] = ((1.0 - a) * 0.5) * v;
            self.target[0] = a * v;
            self.target[1] = v - self.target[3];
            self.target[2] = 0.0;
        } else {
            let b = 1.0 + p;
            self.target[2] = ((1.0 - b) * 0.5) * v;
            self.target[1] = b * v;
            self.target[0] = v - self.target[2];
            self.target[3] = 0.0;
        }
        self.dirty = false;
    }

    fn run(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        if n == 0 {
            return;
        }
        if self.raw[3] > 0 {
            self.phase = self.phase.wrapping_add((self.inc as u64 * n as u64) as u32);
            let l = host_tables()[self.raw[2].clamp(0, 2) as usize][(self.phase >> 18) as usize] * self.amount;
            if self.raw[3] == 1 {
                let mut p = l + self.pan;
                if !(-1.0 <= p) {
                    p = -1.0;
                } else if p > 1.0 {
                    p = 1.0;
                }
                self.gains(p, self.vol);
            } else {
                let mut v = l + self.vol;
                if !(0.0 <= v) {
                    v = 0.0;
                }
                self.gains(self.pan, v);
            }
        } else if self.dirty {
            self.gains(self.pan, self.vol);
        }
        let mut start = [0.0f32; 4];
        let mut delta = [0.0f32; 4];
        for k in 0..4 {
            (start[k], delta[k]) = ramp(&mut self.cur[k], self.target[k], n, self.step);
        }
        matrix(left, right, start, delta);
    }
}

impl Dsp for Sway {
    fn reset(&mut self, sr: f32) {
        host_tables();
        self.rate = (sr.round() as i32).max(1);
        self.step = ramp_step(self.rate);
        self.ready = false;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], mut output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        copy_in(input, &mut output);
        let mut s = [0i32; 6];
        for (i, v) in s.iter_mut().enumerate() {
            *v = cx.p[i].round() as i32;
        }
        if !self.ready {
            // a fresh engine at this rate, the state, one silent frame, then FL's flush
            let rate = self.rate;
            *self = Self { rate, step: ramp_step(rate), ..Self::default() };
            self.set(s);
            let (mut l, mut r) = ([0.0f32], [0.0f32]);
            self.run(&mut l, &mut r);
            self.cur = self.target;
            self.phase = 0;
            self.ready = true;
        } else {
            self.set(s);
        }
        let [l, r] = output;
        for (lc, rc) in l.chunks_mut(ENGINE_BLOCK).zip(r.chunks_mut(ENGINE_BLOCK)) {
            self.run(lc, rc);
        }
    }
}

// ------------------------------------------------------------------------------ Bloodline (Blood Overdrive)

fn pct10000(v: f32) -> String {
    format!("{:.0}%", v / 100.0)
}

const BLOOD_P: &[ParamDesc] = &[
    text("Pre band", 0.0, 10000.0, 0.0, pct10000),
    text("Colour", 0.0, 10000.0, 5000.0, pct10000),
    text("Pre amp", 0.0, 10000.0, 0.0, pct10000),
    toggle("x100", false),
    text("Post filter", 0.0, 10000.0, 0.0, pct10000),
    text("Post gain", 0.0, 10000.0, 10000.0, pct10000),
];

pub static BLOODLINE: Desc = Desc {
    id: "karvus.bloodline",
    name: "Bloodline",
    category: "Glitch",
    instrument: false,
    help: "Overdrive: a band filter before a three-stage sine shaper, a colour control, a x100 drive switch and a post low-pass. Also plays the matching effect of imported .flp projects.",
    params: BLOOD_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Bloodline::default()),
};

/// FL's saved state: i32 version (< 4), then six i32 in control order.
pub fn overdrive_params(d: &[u8]) -> Option<Vec<f32>> {
    if d.len() < 28 || i32_at(d, 0)? >= 4 {
        return None;
    }
    (0..6).map(|i| i32_at(d, 4 + 4 * i).map(|v| v.clamp(0, if i == 3 { 1 } else { 10000 }) as f32)).collect()
}

/// The shaper: 65536 points of a half sine from -1 to 1.
fn overdrive_table() -> &'static [f32; 65536] {
    static T: OnceLock<Box<[f32; 65536]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0.0f32; 65536]);
        for k in 0..0x8000 {
            let s = (k as f64 * std::f64::consts::PI / 65536.0).sin() as f32;
            t[0x8000 + k] = s;
            t[0x7fff - k] = -s;
        }
        t
    })
}

const K_SMOOTH: f32 = f32::from_bits(0x3f7f_ef9e);
const K_SMOOTH_IN: f32 = f32::from_bits(0x3983_126f);
const K_CLIP: f32 = f32::from_bits(0x3f7f_fcb9);

fn od_shape(t: &[f32; 65536], x: f32) -> f32 {
    let v = (x * 32767.0) as f64;
    let tr: i64 = if v.abs() < 9.2233720368547758e18 { v as i64 } else { i64::MIN };
    let i = (tr as u32).wrapping_add(0x8000) as i32;
    t[i.clamp(0, 0xffff) as usize]
}

#[derive(Default)]
struct Bloodline {
    raw: [i32; 6],
    p: [f32; 6],
    s158: f32,
    s15c: f32,
    s160: f32,
    s178: f32,
    c14c: f32,
    c150: f32,
    c154: f32,
    c17c: f32,
    c164: f32,
    c168: f32,
    l: [f32; 6],
    r: [f32; 6],
    lp: [f32; 4],
    rate: i32,
    ready: bool,
}

impl Bloodline {
    fn set(&mut self, s: [i32; 6]) {
        for (i, v) in s.iter().enumerate() {
            let d = *v as f64 * if i == 3 { 1.0 } else { 1.0 / 10000.0 };
            self.p[i] = d.clamp(0.0, 1.0) as f32;
        }
        self.raw = s;
        let [pb, col, pre, x100, filt, post] = self.p;
        let c148 = (pre * pre) * pre;
        self.c17c = ((col * col) * col) * K_SMOOTH_IN;
        let sw = if (x100 as f64) <= 0.5 { 25.0 } else { 2500.0 };
        self.c14c = (sw * c148 + 1.0) * K_SMOOTH_IN;
        self.c150 = (1.0 - pb) * K_SMOOTH_IN;
        self.c154 = (post * post) * K_SMOOTH_IN;
        self.c164 = filt * 0.7 + f32::from_bits(0x3e4c_cccd);
        self.c168 = 1.0 - self.c164;
    }

    fn smooth(&mut self) {
        self.s158 = self.s158 * K_SMOOTH + self.c14c;
        self.s15c = self.s15c * K_SMOOTH + self.c150;
        self.s160 = self.s160 * K_SMOOTH + self.c154;
        self.s178 = self.s178 * K_SMOOTH + self.c17c;
    }

    /// st: low, band, high (a state-variable filter), then the shaper's three taps.
    fn channel(&self, st: &mut [f32; 6], x: f32) -> f32 {
        let t = overdrive_table();
        st[0] += self.s178 * st[1];
        st[2] = (x - st[0]) - st[1];
        st[1] += self.s178 * st[2];
        st[3] += st[4] * 0.25;
        st[5] = ((((st[2] + st[0]) * self.s15c + st[1]) * self.s158) - st[3]) - st[4];
        st[4] += st[5] * 0.25;
        let y = ((od_shape(t, st[3]) + od_shape(t, st[4])) + od_shape(t, st[5])) * self.s160;
        y.clamp(-K_CLIP, K_CLIP)
    }
}

impl Dsp for Bloodline {
    fn reset(&mut self, sr: f32) {
        overdrive_table();
        self.rate = (sr.round() as i32).max(1);
        self.ready = false;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let mut s = [0i32; 6];
        for (i, v) in s.iter_mut().enumerate() {
            *v = cx.p[i].round() as i32;
        }
        if !self.ready {
            // FL's state load: the smoothers settle for one second of samples
            self.s158 = 1.0;
            self.s15c = 1.0;
            self.s160 = 1.0;
            self.s178 = 0.0;
            self.l = [0.0; 6];
            self.r = [0.0; 6];
            self.lp = [0.0; 4];
            self.set(s);
            for _ in 0..self.rate {
                self.smooth();
            }
            self.ready = true;
        } else if s != self.raw {
            self.set(s);
        }
        let [lo, ro] = output;
        for i in 0..lo.len() {
            self.smooth();
            let mut st = self.l;
            let yl = self.channel(&mut st, input[0][i]);
            self.l = st;
            self.lp[0] = yl * self.c168 + self.lp[0] * self.c164;
            self.lp[1] = self.lp[0] * self.c168 + self.lp[1] * self.c164;
            lo[i] = self.lp[1];
            let mut st = self.r;
            let yr = self.channel(&mut st, input[1][i]);
            self.r = st;
            self.lp[2] = yr * self.c168 + self.lp[2] * self.c164;
            self.lp[3] = self.lp[2] * self.c168 + self.lp[3] * self.c164;
            ro[i] = self.lp[3];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance_matches_fl_law() {
        // centred at 0 dB: unity on both sides
        let mut b = Balance { rate: 44100, ..Default::default() };
        b.set(0, 256);
        b.flush();
        assert!((b.target[0] - 1.0).abs() < 1e-6 && (b.target[1] - 1.0).abs() < 1e-6, "{:?}", b.target);
        // hard left: both sides go left at -3 dB
        b.set(-128, 256);
        let h = std::f64::consts::FRAC_1_SQRT_2;
        assert!(b.target[1].abs() < 1e-9 && (b.target[0] - h).abs() < 1e-6 && (b.target[2] - h).abs() < 1e-6, "{:?}", b.target);
        assert!((volume_gain(256) - 1.0).abs() < 1e-7);
        assert!(volume_gain(0).abs() < 1e-7);
    }
}
