// SPDX-License-Identifier: AGPL-3.0-or-later
//! Contour: a 7-band parametric EQ compatible with FL Studio's Fruity Parametric EQ 2. Ported
//! from LYNX SHARE (src/core/ParametricEqFl.cpp and ParametricEqLinear.cpp, AGPL-3.0-or-later,
//! © the LYNX SHARE authors), an exact clean-room rebuild of the plain and HQ (2× oversampled)
//! paths. The plugin's linear-phase mode and its alternative HQ design are not ported: such
//! states play through the HQ path (the same magnitude, minimum phase).

use super::{i32_at, ENGINE_BLOCK};
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const TWO_PI: f64 = 6.283185307179586;
const LN2: f64 = 0.69314718055994529;
const HALF_LN2: f64 = 0.34657359027997264;
const INV_SQRT2: f64 = 0.70710678118654746;
const FREQ_STEP: f64 = 0.00015206580024203624; // log2(1000) / 65536
const DB_TO_LN: f32 = 0.115_129_255;
const FLUSH: f64 = 5.9604644775390625e-08;

/// FL's UI type -> the internal design type.
const INTERNAL_TYPE: [i32; 8] = [0, 1, 2, 4, 3, 6, 7, 8];
const STEEP_CUT_Q: [[f32; 4]; 4] = [[1.0, 1.0, 1.0, 1.0], [1.983_401_66, 0.749_214_649, 1.0, 1.0], [2.643_039_94, 1.081_518_65, 0.694_244_742, 1.0], [3.576_451_54, 1.141_732_81, 1.044_710_76, 0.655_118_585]];
const STEEP_SHELF_S: [[f32; 4]; 4] = [[1.0, 1.0, 1.0, 1.0], [2.630_447_15, 0.615_644_455, 1.0, 1.0], [5.161_228_18, 1.109_271_05, 0.509_867_311, 1.0], [10.319_123_3, 1.514_435_29, 0.694_032_848, 0.552_996_695]];
const STEEP_PEAK_OFFSET: [[f32; 4]; 4] = [[0.0; 4], [-0.25, 0.25, 0.0, 0.0], [-0.475, 0.0, 0.475, 0.0], [-0.775, -0.3, 0.3, 0.775]];
const STEEP_PEAK_WIDTH: [[f32; 4]; 4] = [[1.0; 4], [1.0; 4], [1.0, 1.570_796_37, 1.0, 1.0], [1.0, 1.570_796_37, 1.570_796_37, 1.0]];
const STEEP_PEAK_GAIN: [f32; 4] = [0.5, 0.32125, 0.2442, 0.214445];
const STEEP_PEAK_SCALE: [f32; 4] = [1.0, 0.5, 1.0 / 3.0, 0.25];

const TYPES: &[&str] = &["Off", "Low pass", "Band pass", "High pass", "Notch", "Low shelf", "Peaking", "High shelf"];
const ORDERS: &[&str] = &["Steep 8", "Steep 6", "Steep 4", "2", "Gentle 4", "Gentle 6", "Gentle 8"];

fn freq_hz(raw: f32) -> f64 {
    20.0 * ((raw as f64) * FREQ_STEP * LN2).exp()
}
fn freq_text(v: f32) -> String {
    let f = freq_hz(v);
    if f >= 1000.0 {
        format!("{:.2} kHz", f / 1000.0)
    } else {
        format!("{f:.0} Hz")
    }
}
fn gain_text(v: f32) -> String {
    format!("{:+.1} dB", v / 100.0)
}
fn width_text(v: f32) -> String {
    format!("{:.0}%", v / 655.36)
}

macro_rules! band {
    ($n:literal) => {
        [
            text(concat!($n, " gain"), -1800.0, 1800.0, 0.0, gain_text),
            text(concat!($n, " freq"), 0.0, 65536.0, 0.0, freq_text),
            text(concat!($n, " width"), 0.0, 65536.0, 16384.0, width_text),
        ]
    };
}

/// Parameter layout: gain, frequency, width of each band (0..21), then the types (21..28),
/// orders (28..35, choice index = FL's order + 3), main level (35), HQ (36), band on (37..44).
const P: &[ParamDesc] = &{
    const B: [[ParamDesc; 3]; 7] = [band!("1"), band!("2"), band!("3"), band!("4"), band!("5"), band!("6"), band!("7")];
    const FREQ: [f32; 7] = [10423.0, 19116.0, 28421.0, 37115.0, 45808.0, 54114.0, 62152.0];
    const TYPE_DEF: [f32; 7] = [5.0, 6.0, 6.0, 6.0, 6.0, 6.0, 7.0];
    const TN: [&str; 7] = ["1 type", "2 type", "3 type", "4 type", "5 type", "6 type", "7 type"];
    const ON: [&str; 7] = ["1 on", "2 on", "3 on", "4 on", "5 on", "6 on", "7 on"];
    const ON_N: [&str; 7] = ["1 order", "2 order", "3 order", "4 order", "5 order", "6 order", "7 order"];
    let mut out = [toggle("", true); 44];
    let mut b = 0;
    while b < 7 {
        out[3 * b] = B[b][0];
        let mut f = B[b][1];
        f.default = FREQ[b];
        out[3 * b + 1] = f;
        out[3 * b + 2] = B[b][2];
        out[21 + b] = choice(TN[b], TYPES, TYPE_DEF[b]);
        out[28 + b] = choice(ON_N[b], ORDERS, 3.0);
        out[37 + b] = toggle(ON[b], true);
        b += 1;
    }
    out[35] = text("Main", -1800.0, 1800.0, 0.0, gain_text);
    out[36] = toggle("HQ", false);
    out
};

pub static CONTOUR: Desc = Desc {
    id: "karvus.contour",
    name: "Contour",
    category: "Mixing",
    instrument: false,
    help: "Seven-band parametric EQ: low / high pass, band pass, notch, shelves and peaking bands with steep or gentle slopes, and an HQ mode that runs the filters at twice the rate. Also plays the matching effect of imported .flp projects.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Contour::default()),
};

/// FL's saved state: version, 36 controls (gain, freq, width, type, order of each band, main),
/// the HQ flag at 0x124, and (v ≥ 4) options at 0x13D and the band mask at 0x13E.
pub fn peq2_params(d: &[u8]) -> Option<Vec<f32>> {
    if d.len() < 0x12D {
        return None;
    }
    let version = i32_at(d, 0)?;
    let c = |i: usize| i32_at(d, 4 + 4 * i).unwrap_or(0);
    let mut p = vec![0.0f32; 44];
    for b in 0..7 {
        p[3 * b] = c(b).clamp(-1800, 1800) as f32;
        p[3 * b + 1] = c(7 + b).clamp(0, 65536) as f32;
        p[3 * b + 2] = c(14 + b).clamp(0, 65536) as f32;
        p[21 + b] = c(21 + b).clamp(0, 7) as f32;
        p[28 + b] = (c(28 + b).clamp(-3, 3) + 3) as f32;
    }
    p[35] = c(35).clamp(-1800, 1800) as f32;
    p[36] = if i32_at(d, 0x124)? & 1 != 0 { 1.0 } else { 0.0 };
    // (v ≥ 4: the options byte at 0x13D holds linear phase, which plays through the HQ path)
    let mut mask = 0x7f;
    if version >= 4 && d.len() >= 0x142 {
        if d[0x13D] & 1 != 0 {
            p[36] = 1.0;
        }
        mask = i32_at(d, 0x13E)? & 0x7f;
    }
    for b in 0..7 {
        p[37 + b] = if mask & (1 << b) != 0 { 1.0 } else { 0.0 };
    }
    Some(p)
}

#[derive(Clone, Copy, Default)]
struct Stage {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    /// x1 L/R, x2 L/R, y1 L/R, y2 L/R
    s: [f64; 8],
}

#[derive(Clone, Copy, Default)]
struct Band {
    /// 0 = not processed, -1 = always, > 0 = frames left (a 0 dB peaking / shelf band)
    active: i32,
    stages: usize,
    stage: [Stage; 4],
}

/// The hyperbolic sine as the plugin's run-time library computes it.
fn sinh_rtl(x: f64) -> f64 {
    if x.abs() <= 1.0e-12 {
        return 0.0;
    }
    (x.exp() - (-x).exp()) / 2.0
}

/// Power(base, e) on floats for a non-integral exponent: exp(e · ln base).
fn power_f(base: f32, e: f32) -> f32 {
    if e == 0.0 {
        return 1.0;
    }
    if base == 0.0 {
        return if e > 0.0 { 0.0 } else { 1.0 };
    }
    (e as f64 * (base as f64).ln()).exp() as f32
}

fn design_stage(st: &mut Stage, ty: i32, a: f64, alpha: f64, sn: f64, cs: f64) {
    if (1..=5).contains(&ty) {
        let d = 1.0 / (alpha + 1.0);
        st.a1 = d * cs * -2.0;
        st.a2 = d * (1.0 - alpha);
        match ty {
            1 => {
                st.b1 = d * (1.0 - cs);
                st.b0 = st.b1 * 0.5;
                st.b2 = st.b0;
            }
            2 => {
                st.b1 = 0.0;
                st.b0 = d * alpha;
                st.b2 = d * -alpha;
            }
            3 => {
                st.b1 = st.a1;
                st.b0 = d;
                st.b2 = d;
            }
            4 => {
                st.b1 = d * -(cs + 1.0);
                st.b0 = -st.b1 * 0.5;
                st.b2 = st.b0;
            }
            _ => {
                st.b1 = st.a1;
                st.b0 = st.a2;
                st.b2 = 1.0;
            }
        }
    } else if ty == 6 || ty == 8 {
        let k = (a - 1.0) * cs;
        let beta = alpha * sn;
        if ty == 6 {
            let d = 1.0 / (a + 1.0 + k + beta);
            st.a1 = d * ((a - 1.0) + (a + 1.0) * cs) * -2.0;
            st.a2 = d * ((a + 1.0 + k) - beta);
            st.b1 = d * a * 2.0 * ((a - 1.0) - (a + 1.0) * cs);
            st.b0 = d * a * (((a + 1.0) - k) + beta);
            st.b2 = d * a * (((a + 1.0) - k) - beta);
        } else {
            let d = 1.0 / (((a + 1.0) - k) + beta);
            st.a1 = d * ((a - 1.0) - (a + 1.0) * cs) * 2.0;
            st.a2 = d * (((a + 1.0) - k) - beta);
            st.b1 = d * a * -2.0 * ((a - 1.0) + (a + 1.0) * cs);
            st.b0 = d * a * (a + 1.0 + k + beta);
            st.b2 = d * a * ((a + 1.0 + k) - beta);
        }
    } else if ty == 7 {
        let d = 1.0 / (alpha / a + 1.0);
        st.a1 = d * cs * -2.0;
        st.a2 = d * (1.0 - alpha / a);
        st.b1 = st.a1;
        st.b0 = d * (alpha * a + 1.0);
        st.b2 = d * (1.0 - alpha * a);
    } else {
        st.b0 = 1.0;
        st.b1 = 0.0;
        st.b2 = 0.0;
        st.a1 = 0.0;
        st.a2 = 0.0;
    }
}

/// The controls of one band as FL holds them.
#[derive(Clone, Copy, PartialEq, Default)]
struct BandSet {
    gain: i32,
    freq: i32,
    width: i32,
    ty: i32,
    order: i32,
}

fn design_band(s: BandSet, rate: f64, band: &mut Band) {
    let t = INTERNAL_TYPE[s.ty.clamp(0, 7) as usize];
    let freq = (((s.freq as f32) as f64 * FREQ_STEP * LN2).exp() * 20.0) as f32;
    let order = s.order.clamp(-3, 3);
    let n = order.unsigned_abs() as usize;
    let steep = order < 0;
    let inv = (1.0 / (n + 1) as f64) as f32;
    let kbp = ((((DB_TO_LN * 3.0) as f64).exp() as f32 / ((DB_TO_LN * 6.0) as f64).exp() as f32) as f64 * ((n + 1) as f64).sqrt()) as f32;
    let knotch = 1.0 / kbp;
    band.stages = 0;
    if t < 1 {
        band.active = 0;
        return;
    }
    let w = s.width as f32 * 1.525_878_9e-5;
    let mut gain = 0.0f32;
    if t < 6 {
        band.active = -1;
    } else {
        gain = s.gain as f32 * 0.01;
        band.active = if gain == 0.0 { rate as i32 / 5 } else { -1 };
    }
    let wk = (1.0 / rate) * TWO_PI;
    band.stages = n + 1;
    for k in 0..=n {
        let (mut a, alpha, sn, cs);
        a = 0.0;
        if t == 2 || t == 3 {
            let om = (freq as f64 * wk).min(3.138451099395752);
            sn = om.sin();
            cs = om.cos();
            let bw = (w as f64 * 4.9 + 0.1) * (if t == 2 { kbp } else { knotch }) as f64;
            alpha = sn * sinh_rtl((HALF_LN2 * bw * om) / sn);
        } else if t == 1 || t == 4 {
            let om = (freq as f64 * wk).min(3.138451099395752);
            sn = om.sin();
            cs = om.cos();
            let mut q = (1.0f32 - w) as f64;
            q = q * q * q * 9.9 + 0.1;
            if n > 0 {
                q = power_f(q as f32, inv) as f64;
            }
            if steep {
                q *= STEEP_CUT_Q[n][k] as f64;
            }
            alpha = (sn * INV_SQRT2) / q;
        } else if t == 7 {
            let mut om = (freq as f64 * wk).min(2.1991147994995117);
            let mut bw = w as f64 * 4.9 + 0.1;
            let g;
            if n < 1 || !steep {
                g = gain as f64 * inv as f64 * 0.5;
            } else {
                let scale = STEEP_PEAK_SCALE[n] as f64;
                let shifted = freq as f64 * (STEEP_PEAK_OFFSET[n][k] as f64 * bw * scale * LN2).exp();
                bw = bw * scale * STEEP_PEAK_WIDTH[n][k] as f64;
                let gg = if n == 1 { STEEP_PEAK_GAIN[1] as f64 - (bw - 1.0) * 0.01 } else { STEEP_PEAK_GAIN[n] as f64 };
                g = gain as f64 * gg;
                om = ((shifted as f32) as f64 * wk).min(2.5132741928100586);
            }
            sn = om.sin();
            cs = om.cos();
            a = (((g as f32 * DB_TO_LN) as f64).exp() as f32) as f64;
            alpha = sn * sinh_rtl((HALF_LN2 * bw * om) / sn);
        } else {
            let om = (freq as f64 * wk).min(3.138451099395752);
            sn = om.sin();
            cs = om.cos();
            a = (((gain * inv * 0.5 * DB_TO_LN) as f64).exp() as f32) as f64;
            let mut ss = (1.0f32 - w) as f64 * 1.7192982456140353 + 0.3333333333333333;
            if steep {
                ss *= STEEP_SHELF_S[n][k] as f64;
            }
            alpha = a.sqrt() * ((a + 1.0 / a) * (1.0 / ss - 1.0) + 2.0).sqrt();
        }
        design_stage(&mut band.stage[k], t, a, alpha, sn, cs);
    }
}

fn run_stage(st: &mut Stage, io: &mut [f32]) {
    let [mut x1l, mut x1r, mut x2l, mut x2r, mut y1l, mut y1r, mut y2l, mut y2r] = st.s;
    let (b0, b1, b2, a1, a2) = (st.b0, st.b1, st.b2, st.a1, st.a2);
    for f in io.chunks_exact_mut(2) {
        let (xl, xr) = (f[0] as f64, f[1] as f64);
        let yl = xl * b0 + (((x1l * b1 - y2l * a2) + x2l * b2) - y1l * a1);
        let yr = xr * b0 + (((x1r * b1 - y2r * a2) + x2r * b2) - y1r * a1);
        x2l = x1l;
        x2r = x1r;
        x1l = xl;
        x1r = xr;
        y2l = y1l;
        y2r = y1r;
        y1l = yl;
        y1r = yr;
        f[0] = yl as f32;
        f[1] = yr as f32;
    }
    st.s = [x1l, x1r, x2l, x2r, y1l, y1r, y2l, y2r].map(|v| if v.abs() < FLUSH { 0.0 } else { v });
}

// 2:1 polyphase half-band: states per channel: outputs A1 A2 A3 B1 B2 B3 (L, R), then input delays
const HB_A: [f64; 3] = [0.14737711360104661, 0.48246854276970014, 0.88300502576937312];
const HB_B: [f64; 3] = [0.039151597734460045, 0.30264684832849342, 0.6746159185469639];

fn flush_half_band(s: &mut [f64; 24]) {
    for v in s.iter_mut().take(12) {
        if v.abs() < FLUSH {
            *v = 0.0;
        }
    }
}

fn upsample(s: &mut [f64; 24], inp: &[f32], out: &mut [f32], n: usize) {
    for i in 0..n {
        for c in 0..2 {
            let (o, d) = (c, 12 + c);
            let v = inp[2 * i + c] as f64;
            let a1 = s[d] + (v - s[o]) * HB_A[0];
            s[d] = v;
            s[o] = a1;
            let b1 = s[d + 6] + (v - s[o + 6]) * HB_B[0];
            s[d + 6] = v;
            s[o + 6] = b1;
            let a2 = s[d + 2] + (a1 - s[o + 2]) * HB_A[1];
            s[d + 2] = a1;
            s[o + 2] = a2;
            let b2 = s[d + 8] + (b1 - s[o + 8]) * HB_B[1];
            s[d + 8] = b1;
            s[o + 8] = b2;
            let a3 = s[d + 4] + (a2 - s[o + 4]) * HB_A[2];
            s[o + 4] = a3;
            let b3 = s[d + 10] + (b2 - s[o + 10]) * HB_B[2];
            s[o + 10] = b3;
            s[d + 4] = a2;
            s[d + 10] = b2;
            out[4 * i + c] = b3 as f32;
            out[4 * i + 2 + c] = a3 as f32;
        }
    }
    flush_half_band(s);
}

fn downsample(s: &mut [f64; 24], inp: &[f32], out: &mut [f32], n: usize) {
    for i in 0..n {
        for c in 0..2 {
            let (o, d) = (c, 12 + c);
            let (e, od) = (inp[4 * i + c] as f64, inp[4 * i + 2 + c] as f64);
            let a1 = s[d] + (e - s[o]) * HB_A[0];
            s[d] = e;
            s[o] = a1;
            let b1 = s[d + 6] + (od - s[o + 6]) * HB_B[0];
            s[d + 6] = od;
            s[o + 6] = b1;
            let a2 = s[d + 2] + (a1 - s[o + 2]) * HB_A[1];
            s[d + 2] = a1;
            s[o + 2] = a2;
            let b2 = s[d + 8] + (b1 - s[o + 8]) * HB_B[1];
            s[d + 8] = b1;
            s[o + 8] = b2;
            let a3 = s[d + 4] + (a2 - s[o + 4]) * HB_A[2];
            s[d + 4] = a2;
            s[o + 4] = a3;
            let b3 = s[d + 10] + (b2 - s[o + 10]) * HB_B[2];
            s[d + 10] = b2;
            s[o + 10] = b3;
            out[2 * i + c] = ((b3 + a3) * 0.5) as f32;
        }
    }
    flush_half_band(s);
}

/// The main level with FL's glide: at most `max_step` per frame, in frame pairs.
fn main_level(io: &mut [f32], n: usize, target: f32, now: &mut f32, max_step: f32, snap: bool) {
    if snap {
        *now = target;
    }
    let g0 = *now;
    let mut step = target - g0;
    if step.to_bits() == 0 {
        if g0 == 0.0 {
            io[..2 * n].fill(0.0);
        } else if g0 != 1.0 {
            for x in io[..2 * n].iter_mut() {
                *x *= g0;
            }
        }
        return;
    }
    *now = target;
    step /= n as f32;
    if step.abs() > max_step {
        step = max_step.copysign(step);
        *now = g0 + step * n as f32;
        if now.to_bits() & 0x7fff_ffff < 0x3380_0000 {
            *now = 0.0;
            step = -g0 / n as f32;
        }
    }
    let (mut even, mut odd) = (g0 + 0.0, g0 + step);
    let step2 = step + step;
    let mut i = 0;
    for _ in 0..(n >> 3) {
        for _ in 0..4 {
            io[2 * i] *= even;
            io[2 * i + 1] *= even;
            io[2 * i + 2] *= odd;
            io[2 * i + 3] *= odd;
            even += step2;
            odd += step2;
            i += 2;
        }
    }
    while i < n {
        io[2 * i] *= even;
        io[2 * i + 1] *= even;
        even += step;
        i += 1;
    }
}

#[derive(Default)]
struct Contour {
    sr: f64,
    sets: [BandSet; 7],
    hq: bool,
    mask: u32,
    main: i32,
    configured: bool,
    silence_frames: i32,
    silence_count: i32,
    main_gain: f32,
    gain_now: f32,
    gain_snap: bool,
    bands: [Band; 7],
    up: [f64; 24],
    down: [f64; 24],
    buffer: Vec<f32>,
    wide: Vec<f32>,
}

impl Contour {
    fn rate(&self) -> f64 {
        if self.hq {
            self.sr * 2.0
        } else {
            self.sr
        }
    }

    fn clear_stages(band: &mut Band) {
        for st in band.stage.iter_mut() {
            st.s = [0.0; 8];
        }
    }

    fn set(&mut self, sets: [BandSet; 7], hq: bool, mask: u32, main: i32) {
        let rate_change = !self.configured || hq != self.hq;
        self.hq = hq;
        self.mask = mask;
        self.main = main;
        self.main_gain = ((main as f32 * 0.01 * DB_TO_LN) as f64).exp() as f32;
        let rate = self.rate();
        for b in 0..7 {
            let (old, new) = (self.sets[b], sets[b]);
            if self.configured && old == new && !rate_change {
                continue;
            }
            if !self.configured || old.ty != new.ty || old.order != new.order {
                Self::clear_stages(&mut self.bands[b]); // FL clears a band when its type or order changes
            }
            design_band(new, rate, &mut self.bands[b]);
        }
        self.sets = sets;
        if rate_change {
            self.up = [0.0; 24];
            self.down = [0.0; 24];
        }
        self.configured = true;
    }

    fn flush_filters(&mut self) {
        // FL's silence reset: bands still counting down (0 dB) lose their state; the resamplers are cleared
        for band in self.bands.iter_mut() {
            if band.active > 0 {
                Self::clear_stages(band);
            }
        }
        self.up = [0.0; 24];
        self.down = [0.0; 24];
        self.gain_snap = true;
    }

    /// One engine call on `self.buffer` (interleaved, in place), n ≤ ENGINE_BLOCK.
    fn block(&mut self, n: usize) {
        let silent = self.buffer[..2 * n].iter().all(|x| x.abs() <= 9.999_999_97e-7);
        if !silent {
            self.silence_count = self.silence_frames;
        } else {
            self.silence_count = self.silence_count.saturating_sub(n as i32);
        }
        if self.silence_count <= -(n as i32) {
            if self.silence_count > -0x3FFF_FFFF {
                self.flush_filters();
            }
            self.silence_count = 0xC000_0001u32 as i32;
            return; // passes the input unchanged
        }
        let max_step = (44100.0 / self.rate() * 0.001) as f32;
        main_level(&mut self.buffer, n, self.main_gain, &mut self.gain_now, max_step, self.gain_snap);
        self.gain_snap = false;
        let m = if self.hq {
            upsample(&mut self.up, &self.buffer, &mut self.wide, n);
            2 * n
        } else {
            n
        };
        let x: &mut [f32] = if self.hq { &mut self.wide[..2 * m] } else { &mut self.buffer[..2 * m] };
        for b in 0..7 {
            let band = &mut self.bands[b];
            if band.active == 0 || self.mask & (1 << b) == 0 {
                continue;
            }
            for k in 0..band.stages {
                run_stage(&mut band.stage[k], x);
            }
            if band.active > 0 {
                band.active -= m as i32;
                if band.active < 1 {
                    band.active = 0;
                    Self::clear_stages(band);
                }
            }
        }
        if self.hq {
            downsample(&mut self.down, &self.wide, &mut self.buffer, n);
        }
    }
}

impl Dsp for Contour {
    fn reset(&mut self, sr: f32) {
        self.sr = sr.max(1.0) as f64;
        self.silence_frames = self.sr as i32 / 5;
        self.buffer = vec![0.0; 2 * ENGINE_BLOCK];
        self.wide = vec![0.0; 4 * ENGINE_BLOCK];
        self.configured = false;
        self.silence_count = 0;
        self.gain_snap = true;
        self.up = [0.0; 24];
        self.down = [0.0; 24];
        for band in self.bands.iter_mut() {
            Self::clear_stages(band);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [l, r] = output;
        if self.buffer.is_empty() {
            l.copy_from_slice(&input[0][..l.len()]);
            r.copy_from_slice(&input[1][..r.len()]);
            return;
        }
        let p = |i: usize| cx.p[i].round() as i32;
        let mut sets = [BandSet::default(); 7];
        let mut mask = 0u32;
        for (b, s) in sets.iter_mut().enumerate() {
            *s = BandSet { gain: p(3 * b), freq: p(3 * b + 1), width: p(3 * b + 2), ty: p(21 + b), order: p(28 + b) - 3 };
            if cx.p[37 + b] >= 0.5 {
                mask |= 1 << b;
            }
        }
        let hq = cx.p[36] >= 0.5;
        let main = p(35);
        if !self.configured || sets != self.sets || hq != self.hq || mask != self.mask || main != self.main {
            self.set(sets, hq, mask, main);
        }
        let mut off = 0;
        while off < l.len() {
            let m = (l.len() - off).min(ENGINE_BLOCK);
            for i in 0..m {
                self.buffer[2 * i] = input[0][off + i];
                self.buffer[2 * i + 1] = input[1][off + i];
            }
            self.block(m);
            for i in 0..m {
                l[off + i] = self.buffer[2 * i];
                r[off + i] = self.buffer[2 * i + 1];
            }
            off += m;
        }
    }
}
