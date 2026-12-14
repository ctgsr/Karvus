// SPDX-License-Identifier: AGPL-3.0-or-later
//! An engine compatible with FL Studio's Fruity Reeverb 2. Ported from LYNX SHARE
//! (src/core/Reeverb2.cpp and PlateReverb.h, AGPL-3.0-or-later, © the LYNX SHARE authors),
//! an exact clean-room rebuild of the plugin and FL's shared plate reverb.

use super::{copy_in, i32_at, ENGINE_BLOCK};
use crate::dsp::effects::{text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const LINE_N: [i32; 12] = [142, 107, 379, 277, 672, 4453, 1800, 3720, 908, 4217, 2656, 3163];
const TAP_LN: [i32; 7] = [266, 2974, 1913, 2496, 1690, 187, 1566];
const TAP_RN: [i32; 7] = [353, 3627, 1728, 3173, 1811, 335, 621];
const ER_LN: [i32; 8] = [1102, 2904, 3784, 4873, 5878, 7470, 9062, 9263];
const ER_RN: [i32; 8] = [837, 1423, 2865, 3938, 5278, 5978, 7532, 9263];
const MOD_SIZE: usize = 4096;

/// FL's control ranges (low, high) and the two options.
const RANGES: [(i32, i32); 17] = [(19, 3000), (5, 221), (0, 384), (1, 100), (0, 100), (1, 200), (5, 221), (20, 300), (25, 2000), (-64, 64), (0, 160), (0, 160), (0, 160), (0, 2048), (0, 2048), (0, 1), (0, 1)];
const DEFAULTS: [i32; 15] = [75, 40, 0, 50, 100, 15, 40, 100, 500, 0, 128, 64, 64, 684, 0];

fn khz_off(v: f32) -> String {
    if v >= 221.0 {
        "off".into()
    } else {
        format!("{:.1} kHz", v / 10.0)
    }
}
fn pct128(v: f32) -> String {
    format!("{:.0}%", v / 1.28)
}
fn pct2048(v: f32) -> String {
    format!("{:.0}%", v / 20.48)
}

const P: &[ParamDesc] = &[
    text("Low cut", 19.0, 3000.0, 75.0, |v| if v < 20.0 { "off".into() } else { format!("{v} Hz") }),
    text("High cut", 5.0, 221.0, 40.0, khz_off),
    text("Predelay", 0.0, 384.0, 0.0, |v| format!("{} ms", (v * 1000.0 / 384.0) as i32)), // in beats: v / 48 of a beat
    text("Room size", 1.0, 100.0, 50.0, |v| format!("{v}")),
    text("Diffusion", 0.0, 100.0, 100.0, |v| format!("{v}")),
    text("Decay", 1.0, 200.0, 15.0, |v| format!("{:.1} s", v / 10.0)),
    text("High damping", 5.0, 221.0, 40.0, khz_off),
    text("Bass mult.", 20.0, 300.0, 100.0, |v| format!("x{:.2}", v / 100.0)),
    text("Crossover", 25.0, 2000.0, 500.0, |v| format!("{v} Hz")),
    text("Separation", -64.0, 64.0, 0.0, |v| format!("{v}")),
    text("Dry", 0.0, 160.0, 128.0, pct128),
    text("Early ref.", 0.0, 160.0, 64.0, pct128),
    text("Wet", 0.0, 160.0, 64.0, pct128),
    text("Mod speed", 0.0, 2048.0, 684.0, pct2048),
    text("Mod depth", 0.0, 2048.0, 0.0, pct2048),
    toggle("Predelay in beats", false),
    toggle("Mid / side input", false),
];

pub static REEVERB2: Desc = Desc {
    id: "karvus.plateau",
    name: "Plateau",
    category: "Space",
    instrument: false,
    help: "Plate reverb with early reflections, modulation and a bass multiplier. With Predelay in beats on, the predelay is in 1/48 beats (the knob shows its time at 120 BPM). Also plays the matching effect of imported .flp projects.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Reeverb2::default()),
};

/// FL's saved state: version 10001 (15 controls) or 10000 (13), then the tempo and mid / side
/// bytes; older states have 13 controls and no version.
pub fn reeverb2_params(d: &[u8]) -> Option<Vec<f32>> {
    let version = i32_at(d, 0)?;
    let (at, count) = match version {
        10000 => (4, 13),
        10001 => (4, 15),
        v if v < 10000 => (0, 13),
        _ => return None,
    };
    if d.len() < at + 4 * count + if version < 10000 { 1 } else { 2 } {
        return None;
    }
    let mut p: Vec<f32> = DEFAULTS.iter().map(|&v| v as f32).collect();
    for (k, v) in p.iter_mut().enumerate().take(count) {
        *v = i32_at(d, at + 4 * k)? as f32;
    }
    if count == 13 {
        p[13] = 684.0;
        p[14] = 0.0;
    }
    let opt = |i: usize| if version >= 10000 && d[at + 4 * count + i] != 0 { 1.0 } else { 0.0 };
    p.push(opt(0));
    p.push(opt(1));
    for (k, v) in p.iter_mut().enumerate() {
        *v = v.clamp(RANGES[k].0 as f32, RANGES[k].1 as f32);
    }
    Some(p)
}

/// (float) sin(ph · 2π) for the LFO: an odd polynomial, else the library sine when it could
/// round differently.
fn lfo_sine(ph: f32) -> f32 {
    let x = ph as f64 * 6.283185307179586;
    if !(0.0..6.283185307179586).contains(&x) {
        return x.sin() as f32;
    }
    let (pi, half) = (std::f64::consts::PI, std::f64::consts::FRAC_PI_2);
    let mut r = if x > pi { x - 6.283185307179586 } else { x };
    r = if r > half {
        pi - r
    } else if r < -half {
        -pi - r
    } else {
        r
    };
    let r2 = r * r;
    const C: [f64; 12] = [1.0, -1.0 / 6.0, 1.0 / 120.0, -1.0 / 5040.0, 1.0 / 362880.0, -1.0 / 39916800.0, 1.0 / 6227020800.0, -1.0 / 1307674368000.0, 1.0 / 355687428096000.0, -1.0 / 121645100408832000.0, 1.0 / 51090942171709440000.0, -1.0 / 25852016738884976640000.0];
    let mut q = C[11];
    for k in (0..11).rev() {
        q = q * r2 + C[k];
    }
    let v = q * r;
    let (lo, hi) = ((v - 1.0e-14) as f32, (v + 1.0e-14) as f32);
    if lo == hi {
        lo
    } else {
        x.sin() as f32
    }
}

fn power025(x: f64) -> f64 {
    (0.25 * x.ln()).exp()
}

/// FL's level law of a control (scale 1/128 for dry, 1/256 for early reflections and wet).
fn level_gain(v: i32, scale: f32) -> f32 {
    let x = v as f32 * scale;
    if x == 1.0 {
        return 1.0;
    }
    ((((x * 2.397_895_34_f32) as f64).exp() - 1.0) * 0.1f32 as f64) as f32
}

/// The output matrix (L += m0·L + m2·R, R += m1·R + m3·L) for a gain and stereo separation.
fn gain_matrix(gain: f32, sep: f32, mid_side: bool) -> [f32; 4] {
    let mut m = if sep == 0.0 {
        [gain, gain, 0.0, 0.0]
    } else if gain == 0.0 {
        [0.0; 4]
    } else {
        let a = std::f64::consts::FRAC_PI_4;
        let g = (gain * 1.414_213_54_f32) as f64;
        let mut m = [(a.cos() * g) as f32, (a.sin() * g) as f32, 0.0, 0.0];
        let mut k = sep;
        if sep > 0.0 {
            k = (((sep as f64 * 5f64.ln()).exp() - 1.0) as f32) * 0.25;
        }
        let (fa, fb) = ((0.0 + k).min(1.0), (0.0 + k).min(1.0));
        m[2] = m[0] * fa * 0.5;
        m[0] *= 1.0 - fa * 0.5;
        m[3] = m[1] * fb * 0.5;
        m[1] *= 1.0 - fb * 0.5;
        m
    };
    if mid_side {
        m[1] *= -1.0;
        m[3] *= -1.0;
    }
    m
}

#[derive(Clone, Copy, Default)]
struct Ramp {
    start: f32,
    inc: f32,
}

fn ramp(current: &mut f32, target: f32, n: usize) -> Ramp {
    const MAX_STEP: f32 = 0.001;
    let mut r = Ramp { start: *current, inc: target - *current };
    if r.inc != 0.0 {
        *current = target;
        r.inc /= n as f32;
        if r.inc.abs() > MAX_STEP {
            r.inc = MAX_STEP.copysign(r.inc);
            *current = r.start + r.inc * n as f32;
        }
    }
    r
}

/// dst += src × matrix (interleaved), the matrix ramped per sample in pairs.
fn add_matrix(src: &[f32], dst: &mut [f32], n: usize, m0: [f32; 4], rp: &[Ramp; 4]) {
    let ramping = rp.iter().any(|r| r.inc != 0.0);
    let mut m = m0;
    if !ramping {
        if m[2] == 0.0 && m[3] == 0.0 {
            if m[0] == 0.0 && m[1] == 0.0 {
                return;
            }
            for i in 0..n {
                dst[2 * i] = src[2 * i] * m[0] + dst[2 * i];
                dst[2 * i + 1] = src[2 * i + 1] * m[1] + dst[2 * i + 1];
            }
            return;
        }
        for i in 0..n {
            let (a, b) = (src[2 * i], src[2 * i + 1]);
            dst[2 * i] = a * m[0] + b * m[2] + dst[2 * i];
            dst[2 * i + 1] = b * m[1] + a * m[3] + dst[2 * i + 1];
        }
        return;
    }
    let mut i = 0;
    while i + 1 < n {
        let mut m1 = [0.0f32; 4];
        for k in 0..4 {
            m1[k] = m[k] + rp[k].inc;
        }
        let (a, b) = (src[2 * i], src[2 * i + 1]);
        dst[2 * i] = a * m[0] + b * m[2] + dst[2 * i];
        dst[2 * i + 1] = b * m[1] + a * m[3] + dst[2 * i + 1];
        let (a, b) = (src[2 * i + 2], src[2 * i + 3]);
        dst[2 * i + 2] = a * m1[0] + b * m1[2] + dst[2 * i + 2];
        dst[2 * i + 3] = b * m1[1] + a * m1[3] + dst[2 * i + 3];
        for k in 0..4 {
            m[k] = m1[k] + rp[k].inc;
        }
        i += 2;
    }
    if i < n {
        let (a, b) = (src[2 * i], src[2 * i + 1]);
        dst[2 * i] = a * m[0] + b * m[2] + dst[2 * i];
        dst[2 * i + 1] = b * m[1] + a * m[3] + dst[2 * i + 1];
    }
}

/// Resize a buffer within its reserved capacity (never allocates once `reset` reserved it).
fn fit(v: &mut Vec<f32>, n: usize) {
    let n = n.min(v.capacity()).max(1.min(v.capacity()));
    v.clear();
    v.resize(n, 0.0);
}

#[derive(Default)]
struct Reeverb2 {
    // the reverb object
    fs: i32,
    s_hc: f32,
    s_lc_h: f32,
    s_lc_x: f32,
    c_lc: f32,
    g: f32,
    c_t1: f32,
    c_t2: f32,
    c_in: f32,
    c_hc: f32,
    c_damp: f32,
    damp_a: f32,
    damp_b: f32,
    c44: f32,
    c48: f32,
    lf_a1: f32,
    lf_a2: f32,
    lf_b1: f32,
    lf_b2: f32,
    line: [Vec<f32>; 12],
    len: [i32; 12],
    pos: [i32; 12],
    pre: Vec<f32>,
    er: Vec<f32>,
    pre_p: i32,
    er_p: i32,
    er_size: i32,
    tl: [i32; 7],
    tr: [i32; 7],
    er_l: [i32; 8],
    er_r: [i32; 8],
    er_wl: [f32; 8],
    er_wr: [f32; 8],
    stored_room: i32,
    modl: [Vec<f32>; 2],
    mod_w: [usize; 2],
    mod_speed: f32,
    mod_depth: f32,
    lfo_phase: f32,
    mod_amount: f32,
    // the wrapper's fields
    low_cut: f32,
    high_cut: f32,
    damping: f32,
    decay: f32,
    bass: f32,
    xover: f32,
    predelay: i32,
    room: i32,
    diffusion: i32,
    speed_in: f32,
    depth_in: f32,
    dirty: bool,
    // the plugin
    set: [i32; 17],
    bpm: f32,
    dry: f32,
    dry_now: f32,
    m_er: [f32; 4],
    m_er_now: [f32; 4],
    m_wet: [f32; 4],
    m_wet_now: [f32; 4],
    mono: Vec<f32>,
    wet: Vec<f32>,
    er_buf: Vec<f32>,
    inter: Vec<f32>,
    ready: bool,
}

impl Reeverb2 {
    fn reinit(&mut self) {
        let fs = self.fs as i64;
        for k in 0..12 {
            self.pos[k] = 0;
            self.len[k] = (LINE_N[k] as i64 * fs / 20000) as i32;
            fit(&mut self.line[k], self.len[k].max(1) as usize);
        }
        self.pre_p = 0;
        self.er_p = 0;
        fit(&mut self.pre, self.predelay.max(1) as usize);
        let mut r = (self.fs as f64 * 0.3163265306122449).round_ties_even() as i32;
        let mut bits = 0;
        while r > 0 {
            r >>= 1;
            bits += 1;
        }
        self.er_size = 1 << (bits + 1);
        fit(&mut self.er, self.er_size as usize);
        for k in 0..7 {
            self.tl[k] = (TAP_LN[k] as i64 * fs / 20000) as i32;
            self.tr[k] = (TAP_RN[k] as i64 * fs / 20000) as i32;
        }
        self.clear();
    }

    fn clear(&mut self) {
        for b in self.line.iter_mut() {
            b.fill(0.0);
        }
        self.pre.fill(0.0);
        self.er.fill(0.0);
        self.s_hc = 0.0;
        self.s_lc_h = 0.0;
        self.s_lc_x = 0.0;
        self.damp_a = 0.0;
        self.damp_b = 0.0;
        self.lf_a1 = 0.0;
        self.lf_a2 = 0.0;
        self.lf_b1 = 0.0;
        self.lf_b2 = 0.0;
        for m in self.modl.iter_mut() {
            m.fill(0.0);
        }
    }

    fn update(&mut self) {
        self.mod_speed = self.speed_in;
        self.mod_depth = self.depth_in;
        let fs_f = self.fs as f32;
        let inv = (1.0 / self.fs as f64) as f32;
        let nyq = (fs_f as f64 * 0.5) as f32;
        let one_pole = |mut f: f32| -> f32 {
            if f == 0.0 {
                return 1.0;
            }
            if nyq <= f {
                f = nyq;
            }
            let y = (2.0 - (f as f64 * 628.3185307179587 * inv as f64).cos()) as f32;
            let s = ((y * y) as f64 - 1.0).sqrt();
            (1.0 - (y as f64 - s)) as f32
        };
        if self.low_cut == 0.0 {
            self.c_lc = 0.0;
        } else {
            let f = if nyq <= self.low_cut { nyq } else { self.low_cut };
            let t = (f as f64 * std::f64::consts::PI * inv as f64).tan() as f32;
            self.c_lc = ((t as f64 - 1.0) / (t as f64 + 1.0)) as f32;
        }
        self.c_hc = one_pole(self.high_cut);

        let rr = (self.fs as i64 * (self.room + 15) as i64 / 115) as i64;
        for k in 0..12 {
            // within the line's allocation (made for the full rate in `reinit`)
            let l = ((LINE_N[k] as i64 * rr / 20000) as i32).max(1).min(self.line[k].len().max(1) as i32);
            self.len[k] = l;
            self.pos[k] %= l;
        }
        for k in 0..7 {
            self.tl[k] = (TAP_LN[k] as i64 * rr / 20000) as i32;
            self.tr[k] = (TAP_RN[k] as i64 * rr / 20000) as i32;
        }
        if self.room != self.stored_room {
            self.stored_room = self.room;
            for k in 0..12 {
                let l = self.len[k] as usize;
                self.line[k][..l].fill(0.0);
            }
            self.er.fill(0.0);
        }

        let ln1e3 = 0.001f64.ln();
        let d = (self.diffusion as f64 * 0.01) as f32;
        let h = (inv as f64 * 0.5) as f32;
        let a0 = (self.len[0] + self.len[1]) as f32 * h;
        let a2 = (self.len[4] + self.len[8]) as f32 * h;
        let a3 = (self.len[6] + self.len[10]) as f32 * h;
        if d == 0.0 {
            self.c_in = 0.0;
            self.c_t1 = 0.0;
            self.c_t2 = 0.0;
        } else {
            self.c_in = (ln1e3 * a0 as f64 / (d as f64 * 0.07)).exp() as f32;
            self.c_t1 = (ln1e3 * a2 as f64 / (d as f64 * 0.35)).exp() as f32;
            self.c_t2 = (ln1e3 * a3 as f64 / (d as f64 * 0.51)).exp() as f32;
        }
        let sum = (self.len[5] + self.len[7] + self.len[9] + self.len[11]) as f32;
        self.g = power025((ln1e3 * sum as f64 / self.decay as f64).exp()) as f32;
        self.c_damp = one_pole(self.damping);
        let mut rho = power025((ln1e3 * sum as f64 / (self.decay * self.bass) as f64).exp()) as f32 / self.g;
        self.c48 = ((rho as f64 - 1.0) * 0.5) as f32;
        if rho as f64 > 1.0 {
            rho = 1.0;
        }
        let t = (self.xover as f64 * std::f64::consts::PI * inv as f64).tan() as f32;
        self.c44 = (t - rho) / (t + rho);

        let x6 = ((self.fs * (self.room + 3)) as f64 * 3.3022917905026087e-07) as f32;
        for k in 0..8 {
            // only the first tap of each side sounds (the plugin resets its numerator every pass)
            self.er_l[k] = ((ER_LN[k] as f32 * x6) as f64).round_ties_even() as i32;
            self.er_r[k] = ((ER_RN[k] as f32 * x6) as f64).round_ties_even() as i32;
            let m = if k == 0 { self.er_l[0].min(self.er_r[0]) as f32 } else { 0.0 };
            self.er_wl[k] = (m as f64 * 0.5 / self.er_l[k] as f64) as f32;
            self.er_wr[k] = (m as f64 * 0.36 / self.er_r[k] as f64) as f32;
        }
        self.dirty = false;
    }

    fn all_pass(&mut self, k: usize, x: f32, c: f32) -> f32 {
        let p = self.pos[k] as usize;
        let b = &mut self.line[k];
        let y = b[p] - c * x;
        b[p] = c * y + x;
        self.pos[k] = if p == 0 { self.len[k] - 1 } else { p as i32 - 1 };
        y
    }

    fn tap(&self, k: usize, off: i32) -> f32 {
        let mut i = off + self.pos[k];
        if i >= self.len[k] {
            i -= self.len[k];
        }
        self.line[k][i as usize]
    }

    fn mod_read(&self, k: usize, dly: f32) -> f32 {
        let b = &self.modl[k];
        let i = self.mod_w[k] as i32 - dly as i32;
        let fr = dly - (dly as i32) as f32;
        (1.0 - fr) * b[((i - 1) & (MOD_SIZE as i32 - 1)) as usize] + fr * b[((i - 2) & (MOD_SIZE as i32 - 1)) as usize]
    }

    fn mod_write(&mut self, k: usize, v: f32) {
        self.modl[k][self.mod_w[k]] = v;
        self.mod_w[k] = (self.mod_w[k] + 1) & (MOD_SIZE - 1);
    }

    /// The shared reverb's full process: mono in, wet (and early reflections) out, interleaved.
    fn reverb(&mut self, n: usize, er_on: bool) {
        if self.dirty {
            self.update();
        }
        let fs_f = self.fs as f32;
        let g = self.g;
        let t1 = 1.0 - g;
        let (w25, w60, w70, w20, w50) = (t1 * 0.25 + g, t1 * 0.6 + g, t1 * 0.7 + g, t1 * 0.2 + g, t1 * 0.5 + g);
        let target = self.mod_depth * 0.004_535_147_5_f32 * fs_f;
        let inc = (self.mod_speed * self.mod_speed * self.mod_speed * 9.899_999_62_f32 + 0.100_000_001_f32) / fs_f;
        let smooth = 1.0 - 0.01f32.powf((1.0 / (fs_f as f64 * 0.1)) as f32);
        let er_mask = self.er_size - 1;
        let pre_last = self.pre.len() as i32 - 1;
        let er_last = self.er_size - 1;
        let (k_hc, k_lc, k_in, k_t1, k_t2, k44, k48, k_damp) = (self.c_hc, self.c_lc, self.c_in, self.c_t1, self.c_t2, self.c44, self.c48, self.c_damp);

        for i in 0..n {
            // modulation: sine LFO on the phase before its advance, smoothed depth
            let ph = self.lfo_phase;
            let mut nx = ph + inc;
            nx -= (nx as i32) as f32;
            self.lfo_phase = nx;
            let diff = target - self.mod_amount;
            self.mod_amount = if (diff as f64).abs() < 0.01 { target } else { diff * smooth + self.mod_amount + 1.0e-30 };
            let s = if self.mod_amount != 0.0 { lfo_sine(ph) } else { 0.0 };
            let dly = self.mod_amount * ((s + 1.0) * 0.5);

            // input: high cut one-pole, low cut through a first-order all-pass
            let mut a = ((self.mono[i] + 1.0e-30) - self.s_hc) * k_hc + self.s_hc;
            self.s_hc = a;
            let hh = (a - self.s_lc_h) * k_lc + self.s_lc_x;
            self.s_lc_x = a;
            self.s_lc_h = hh;
            if k_lc != 0.0 {
                a = (a - hh) * 0.5 + 1.0e-30;
            }

            if er_on {
                let er = &self.er;
                let p = self.er_p;
                let e = |off: i32| er[((off + p) & er_mask) as usize];
                let (el, er_, wl, wr) = (&self.er_l, &self.er_r, &self.er_wl, &self.er_wr);
                self.er_buf[2 * i] = (((((e(el[0]) * wl[0] + e(el[1]) * wl[1]) - e(el[2]) * wl[2]) + e(el[3]) * wl[3]) + e(el[4]) * wl[4]) + e(el[5]) * wl[5]) + e(el[6]) * wl[6];
                self.er_buf[2 * i + 1] = ((((((e(er_[0]) * wr[0] - e(er_[1]) * wr[1]) + e(er_[2]) * wr[2]) + e(er_[3]) * wr[3]) - e(er_[4]) * wr[4]) + e(er_[5]) * wr[5]) + e(er_[6]) * wr[6]) - e(er_[7]) * wr[7];
            }

            // input diffusion; the early-reflection line takes the first diffuser's output
            let y0 = self.all_pass(0, a, k_in);
            let y1 = self.all_pass(1, y0, k_in);
            self.er[self.er_p as usize] = y0;
            self.er_p -= 1;
            if self.er_p < 0 {
                self.er_p = er_last;
            }
            let y2 = self.all_pass(2, y1, k_in);
            let y3 = self.all_pass(3, y2, k_in);
            let mut z = self.pre[self.pre_p as usize];
            self.pre[self.pre_p as usize] = y3;
            self.pre_p -= 1;
            if self.pre_p < 0 {
                self.pre_p = pre_last;
            }
            z += 1.0e-20;

            // tank, half A
            let u = self.line[11][self.pos[11] as usize] * g;
            let f = (u - self.lf_a2) * k44 + self.lf_a1;
            self.lf_a1 = u;
            self.lf_a2 = f;
            let v = ((((f + u) * k48 + u) + z) - self.damp_a) * k_damp + self.damp_a;
            self.damp_a = v;
            self.mod_write(0, v);
            let m = self.mod_read(0, dly);
            let w = self.all_pass(4, m, k_t1);
            let p5 = self.pos[5] as usize;
            let r = self.line[5][p5];
            self.line[5][p5] = w;
            self.pos[5] = if p5 == 0 { self.len[5] - 1 } else { p5 as i32 - 1 };
            let w = self.all_pass(6, r * g, k_t2);
            let p7 = self.pos[7] as usize;
            self.line[7][p7] = w;
            self.pos[7] = if p7 == 0 { self.len[7] - 1 } else { p7 as i32 - 1 };

            // tank, half B
            let u = self.line[7][self.pos[7] as usize] * g;
            let f = (u - self.lf_b2) * k44 + self.lf_b1;
            self.lf_b1 = u;
            self.lf_b2 = f;
            let v = ((((f + u) * k48 + u) + z) - self.damp_b) * k_damp + self.damp_b;
            self.damp_b = v;
            self.mod_write(1, v);
            let m = self.mod_read(1, dly);
            let w = self.all_pass(8, m, k_t1);
            let p9 = self.pos[9] as usize;
            let r = self.line[9][p9];
            self.line[9][p9] = w;
            self.pos[9] = if p9 == 0 { self.len[9] - 1 } else { p9 as i32 - 1 };
            let w = self.all_pass(10, r * g, k_t2);
            let p11 = self.pos[11] as usize;
            self.line[11][p11] = w;
            self.pos[11] = if p11 == 0 { self.len[11] - 1 } else { p11 as i32 - 1 };

            let (tl, tr) = (self.tl, self.tr);
            self.wet[2 * i] = ((((self.tap(9, tl[0]) - w25 * self.tap(9, tl[1])) - w70 * self.tap(10, tl[2])) - w20 * self.tap(11, tl[3])) + w60 * self.tap(5, tl[4]) + self.tap(6, tl[5])) + w50 * self.tap(7, tl[6]);
            self.wet[2 * i + 1] = (((((w25 * self.tap(5, tr[1]) + self.tap(5, tr[0])) - w70 * self.tap(6, tr[2])) - w20 * self.tap(7, tr[3])) - w60 * self.tap(9, tr[4])) + self.tap(10, tr[5])) + w50 * self.tap(11, tr[6]);
        }
    }

    /// The wrapper hands the controls to the reverb (a predelay change re-sizes and clears it).
    fn apply_reverb_params(&mut self) {
        let s = &self.set;
        let iv = s[2] * self.fs;
        let pd = if s[15] != 0 { (iv as f64 * 0.3125 / self.bpm as f64) as f32 } else { iv as f32 / 384.0 };
        let old = self.predelay;
        self.predelay = (pd as f64).round_ties_even() as i32;
        if self.predelay != old {
            self.reinit();
        }
        self.dirty = true;
        let s = &self.set;
        self.decay = (s[5] * self.fs) as f32 * 0.100_000_001;
        self.room = s[3];
        self.diffusion = s[4];
        self.bass = s[7] as f32 * 0.009_999_999_78;
        self.xover = s[8] as f32;
        self.low_cut = if s[0] != 19 { s[0] as f32 } else { 0.0 };
        self.high_cut = if s[1] != 221 { s[1] as f32 } else { 0.0 };
        self.damping = if s[6] != 221 { s[6] as f32 } else { 0.0 };
        self.speed_in = (s[13] as f64 / 2048.0) as f32;
        self.depth_in = (s[14] as f64 / 2048.0) as f32;
    }

    fn apply_gains(&mut self) {
        let s = &self.set;
        self.dry = level_gain(s[10], 0.0078125);
        let sep = s[9] as f32 * 0.015625;
        let ms = s[16] != 0;
        self.m_er = gain_matrix(level_gain(s[11], 0.00390625), sep, ms);
        self.m_wet = gain_matrix(level_gain(s[12], 0.00390625), sep, ms);
    }

    fn change(&mut self, s: [i32; 17], bpm: f32) {
        let old = self.set;
        let old_bpm = self.bpm;
        self.set = s;
        self.bpm = bpm;
        let rev = [0, 1, 2, 3, 4, 5, 6, 7, 8, 13, 14].iter().any(|&k| old[k] != s[k]) || old[15] != s[15] || (s[15] != 0 && old_bpm != bpm);
        if rev {
            self.apply_reverb_params();
        }
        self.apply_gains();
    }

    fn flush(&mut self) {
        self.dry_now = self.dry;
        self.m_er_now = self.m_er;
        self.m_wet_now = self.m_wet;
        self.clear();
    }

    /// The plugin's render on `self.inter` (interleaved stereo), in place.
    fn render(&mut self, n: usize) {
        let er_on = self.m_er.iter().chain(self.m_er_now.iter()).any(|&v| v != 0.0);
        let ms = self.set[16] != 0;
        for i in 0..n {
            let (l, r) = (self.inter[2 * i], self.inter[2 * i + 1]);
            self.mono[i] = if ms { l - r } else { l + r };
        }
        self.reverb(n, er_on);

        // dry: constant, or ramped in pairs of samples as the plugin's unrolled loop does
        let dr = ramp(&mut self.dry_now, self.dry, n);
        let io = &mut self.inter;
        if dr.inc == 0.0 {
            if dr.start == 0.0 {
                io[..2 * n].fill(0.0);
            } else if dr.start != 1.0 {
                for x in io[..2 * n].iter_mut() {
                    *x *= dr.start;
                }
            }
        } else {
            let (mut even, mut odd) = (dr.start + 0.0, dr.start + dr.inc);
            let inc2 = dr.inc + dr.inc;
            let mut i = 0;
            while i + 8 <= n {
                let mut j = 0;
                while j < 8 {
                    io[2 * (i + j)] *= even;
                    io[2 * (i + j) + 1] *= even;
                    io[2 * (i + j + 1)] *= odd;
                    io[2 * (i + j + 1) + 1] *= odd;
                    even += inc2;
                    odd += inc2;
                    j += 2;
                }
                i += 8;
            }
            while i < n {
                io[2 * i] *= even;
                io[2 * i + 1] *= even;
                even += dr.inc;
                i += 1;
            }
        }
        if er_on {
            let mut rp = [Ramp::default(); 4];
            let mut st = [0.0f32; 4];
            for k in 0..4 {
                rp[k] = ramp(&mut self.m_er_now[k], self.m_er[k], n);
                st[k] = rp[k].start;
            }
            add_matrix(&self.er_buf, &mut self.inter, n, st, &rp);
        }
        let mut rp = [Ramp::default(); 4];
        let mut st = [0.0f32; 4];
        for k in 0..4 {
            rp[k] = ramp(&mut self.m_wet_now[k], self.m_wet[k], n);
            st[k] = rp[k].start;
        }
        add_matrix(&self.wet, &mut self.inter, n, st, &rp);
    }
}

impl Dsp for Reeverb2 {
    fn reset(&mut self, sr: f32) {
        let fs = (sr.round() as i32).max(1);
        self.fs = fs;
        // everything the engine can ask for at this rate, reserved now (no allocation later)
        for k in 0..12 {
            self.line[k] = Vec::with_capacity(((LINE_N[k] as i64 * fs as i64 / 20000) as usize).max(1));
        }
        // predelay up to 2 s (tempo-synced at 60 BPM and above)
        self.pre = Vec::with_capacity(2 * fs as usize + 2);
        let mut r = (fs as f64 * 0.3163265306122449).round_ties_even() as i32;
        let mut bits = 0;
        while r > 0 {
            r >>= 1;
            bits += 1;
        }
        self.er = Vec::with_capacity(1 << (bits + 1));
        self.modl = [vec![0.0; MOD_SIZE], vec![0.0; MOD_SIZE]];
        self.mono = vec![0.0; ENGINE_BLOCK];
        self.wet = vec![0.0; 2 * ENGINE_BLOCK];
        self.er_buf = vec![0.0; 2 * ENGINE_BLOCK];
        self.inter = vec![0.0; 2 * ENGINE_BLOCK];
        self.ready = false;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], mut output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        copy_in(input, &mut output);
        if self.inter.is_empty() {
            return; // not activated
        }
        let mut s = [0i32; 17];
        for (k, v) in s.iter_mut().enumerate() {
            *v = (cx.p[k].round() as i32).clamp(RANGES[k].0, RANGES[k].1);
        }
        let bpm = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 120.0 } as f32;
        if !self.ready {
            // creation, state load, then FL's flush
            self.set = s;
            self.bpm = bpm;
            self.predelay = 1;
            self.stored_room = 0;
            self.lfo_phase = 0.0;
            self.mod_amount = 0.0;
            self.mod_w = [0, 0];
            self.reinit();
            self.apply_reverb_params();
            self.apply_gains();
            self.flush();
            self.ready = true;
        } else if s != self.set || bpm != self.bpm {
            self.change(s, bpm);
        }
        let [l, r] = output;
        for (lc, rc) in l.chunks_mut(ENGINE_BLOCK).zip(r.chunks_mut(ENGINE_BLOCK)) {
            let n = lc.len();
            for i in 0..n {
                self.inter[2 * i] = lc[i];
                self.inter[2 * i + 1] = rc[i];
            }
            self.render(n);
            for i in 0..n {
                lc[i] = self.inter[2 * i];
                rc[i] = self.inter[2 * i + 1];
            }
        }
    }
}
