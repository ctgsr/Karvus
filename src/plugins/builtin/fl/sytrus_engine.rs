// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lattice's engine, compatible with FL Studio's Sytrus. Ported from LYNX SHARE
//! (src/core/SytrusEngine.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild
//! written from the plugin's documented behaviour (no Image-Line code or data).
//!
//! One instance plays one patch (a parsed state, `sytrus_state`): 6 operators read 16 384-point
//! wavetables built from their harmonics and shape (noise, pluck, band limit, CENTER / DECLICK,
//! GLOBAL phase), the FM / RM matrix with its per-sample order, 62 articulators (envelopes,
//! LFOs, key / velocity / Mod X / Y / random / unison maps), unison (4 modes, sub layer, OSC
//! grouping), portamento, 3 filter units (13 types and a waveshaper), voice end and declick
//! ramps, and the post-voice chain (oversampling decimators, chorus, 3 delays, the reverb, the
//! 3-band EQ and the DC stage). The arithmetic follows LYNX's (f32 where it rounds to float32).
//!
//! It always uses the state's live quality settings (oversampling order, envelope accuracy and
//! 4 096-point band-limited tables), as FL plays a patch; FL's export settings are not used.
//! Voices are rendered one after the other (LYNX's lockstep batches give the same samples).

use super::sytrus_state::{op_int, ArtRaw, EnvRaw, StateRaw, UnitRaw, ART_BASE, ARTS, NUM_ARTS};
use rustfft::num_complex::Complex64 as Cd;
use std::sync::{Arc, OnceLock};

type U32 = u32;

#[inline]
fn ff(x: f64) -> f32 {
    x as f32
}
#[inline]
fn fd(x: f64) -> f64 {
    x as f32 as f64
}
/// Round half to even.
#[inline]
fn rne(x: f64) -> f64 {
    if !(x.abs() < 2251799813685248.0) {
        return x;
    }
    x.round_ties_even()
}
#[inline]
fn rnd(x: f64) -> i64 {
    rne(x) as i64
}
#[inline]
fn copysign(m: f64, s: f64) -> f64 {
    m.copysign(s)
}

const LN2_1200: f64 = std::f64::consts::LN_2 / 1200.0;
fn ln11() -> f32 {
    11f64.ln() as f32
}
fn ln1000001() -> f64 {
    1000001f64.ln()
}
const PI: f64 = std::f64::consts::PI;
const TINY: f32 = 5.960464477539063e-08;

/// The matrix / level curve sign(v)·(11^(|v|/full) − 1)/10, exactly ±1 at ±full.
fn g_curve(v: i32, full: i32) -> f32 {
    let av = v.unsigned_abs();
    let x = if full == 256 { av as f32 * ff(1.0 / 256.0) } else { ff(av as f64 / full as f64) };
    let g = if x == 1.0 { 1.0 } else { ff(((ff((x * ln11()) as f64) as f64).exp() - 1.0) * ff(0.1) as f64) };
    if v >= 0 {
        g
    } else {
        -g
    }
}

// ---------------------------------------------------------------------------------------------
// articulator curves: a point list prepared once per patch

#[derive(Clone, Copy, Default)]
struct CPt {
    dt: f64,
    y: f64,
    t: f64,
    mode: i32,
    sign: i32,
    k: f64,
    ilk: f64,
    l: f64,
    p4: f64,
    p5: f64,
    p6: f64,
    w: f64,
}

#[derive(Clone, Default)]
pub struct Curve {
    flags: i32,
    on: bool,
    decay: i32,
    loop_: i32,
    sus: i32,
    endpt: i32,
    offset: f64,
    clamp: bool,
    zeroloop: bool,
    pts: Vec<CPt>,
}

impl Curve {
    fn build(&mut self, e: &EnvRaw, off: f64, clamp_on: bool) {
        self.flags = e.flags;
        self.on = e.on != 0;
        self.decay = e.decay;
        self.loop_ = e.loop_;
        self.sus = e.sus;
        self.offset = off;
        self.clamp = clamp_on;
        self.pts = e
            .pts
            .iter()
            .map(|p| CPt { dt: fd(if p.dt > 0.0 { p.dt.max(0.0) } else { 0.0 }), y: fd(p.y), t: fd(p.t as f64), mode: p.fl[0] as i32, ..Default::default() })
            .collect();
        self.prepare();
    }

    fn count(p: &CPt) -> i64 {
        let a = fd(1.0 - p.t.abs() * 0.6);
        let mut n = rnd(fd((a * ln1000001()).exp() - 1.0) * 0.001);
        if p.mode == 3 && p.t >= 0.0 {
            n += 1;
        }
        n
    }

    fn prepare(&mut self) {
        let n = self.pts.len() as i32;
        self.endpt = self.sus;
        if self.endpt < 0 && self.loop_ >= 0 {
            self.endpt = n - 1;
        }
        let dd = self.decay.max(0);
        let ss = if self.sus >= 0 { self.sus } else { n - 1 };
        let ll = if self.loop_ >= 0 { self.loop_ } else { ss };
        let (mut a_sum, mut m_sum, mut r_sum) = (0.0f64, 0.0f64, 0.0f64);
        for i in 0..n {
            let dt = self.pts[i as usize].dt;
            if i <= dd {
                a_sum += dt;
            } else if i <= ll {
                m_sum += dt;
            }
            if i > ss {
                r_sum += dt;
            }
        }
        for i in 0..n {
            let p = &mut self.pts[i as usize];
            let t = p.t;
            p.sign = if t == 0.0 {
                0
            } else if t > 0.0 {
                1
            } else {
                -1
            };
            if i > 0 && (p.mode == 0 || p.mode == 1) {
                let e1 = ff((ff(t.abs()) as f64 * ln1000001()).exp() - 1.0);
                let sg: f32 = if t > 0.0 {
                    1.0
                } else if t < 0.0 {
                    -1.0
                } else {
                    0.0
                };
                p.k = (e1 * sg) as f64;
                if p.k != 0.0 {
                    p.ilk = fd(1.0 / p.k.abs());
                    p.l = fd((p.k.abs() + 1.0).ln());
                }
            } else if i > 0 && (3..=6).contains(&p.mode) {
                let cnt = Self::count(p);
                let sg: i64 = if t < 0.0 { -1 } else { 1 };
                match p.mode {
                    3 => {
                        p.p6 = fd(sg as f64 * 0.5);
                        p.p4 = (cnt + 1) as f64;
                        p.p5 = fd(1.0 / (p.p4 - sg as f64));
                    }
                    4 => {
                        p.p4 = (cnt + 1) as f64;
                        p.p5 = fd(1.0 / p.p4);
                    }
                    5 => {
                        p.p6 = fd(sg as f64 * 0.5);
                        p.p4 = ((cnt + 1) * 2) as f64;
                        p.p5 = fd(2.0 * PI);
                    }
                    _ => {
                        p.p4 = fd(cnt as f64 + 0.5);
                        p.p5 = fd(2.0 * PI);
                        if cnt == 0 && p.sign > 0 {
                            p.sign = 2;
                        }
                    }
                }
            } else if i > 0 && (p.mode == 7 || p.mode == 8) {
                p.p4 = t;
            } else if i > 0 && p.mode == 9 {
                p.p4 = t.abs();
            }
            if i > 0 && matches!(p.mode, 0 | 1 | 7 | 10 | 11 | 12 | 14) && t == 0.0 {
                p.sign = 2;
            }
        }
        // modulation weights
        let mut r = a_sum;
        for i in 0..n {
            let flags = self.flags;
            let p = &mut self.pts[i as usize];
            let mut w = 0.0;
            let rn;
            if i > dd {
                w = 1.0;
                if i > ss {
                    rn = r - p.dt;
                    w = if flags & 0x80 == 0 { rn / r_sum.max(1.52587890625e-05) } else { 1.0 };
                } else {
                    if i <= ll {
                        w = (r + p.dt) / m_sum.max(1.52587890625e-05);
                    }
                    rn = if i == ss { r_sum } else { r + p.dt };
                }
            } else if i == dd {
                rn = 0.0;
            } else {
                rn = r - p.dt;
                w = rn / a_sum.max(1.52587890625e-05);
            }
            p.w = fd(w);
            r = rn;
        }
        self.zeroloop = false;
        if self.endpt >= 0 && self.loop_ >= 0 {
            self.zeroloop = (self.cum(self.endpt) - self.cum(self.loop_)) <= 0.0;
        }
    }

    fn cum(&self, i: i32) -> f64 {
        let mut s = 0.0;
        for k in 0..=i.max(-1) {
            if k as usize >= self.pts.len() {
                break;
            }
            s += self.pts[k as usize].dt;
        }
        s
    }

    fn level_c(&self, i: i32, m: f64, clamp_on: bool) -> f64 {
        if i < 0 || i as usize >= self.pts.len() {
            return 0.0;
        }
        let p = &self.pts[i as usize];
        let mut v = p.y;
        if m != 0.0 {
            v += (ff(p.w) * ff(m)) as f64;
            if clamp_on {
                v = v.clamp(0.0, 1.0);
            }
        }
        v - self.offset
    }
    fn level(&self, i: i32, m: f64) -> f64 {
        self.level_c(i, m, self.clamp)
    }

    fn curve_k(p: &CPt, x: f64) -> f64 {
        if p.k == 0.0 {
            x
        } else if p.k > 0.0 {
            1.0 - (((1.0 - x) * p.l).exp() - 1.0) * p.ilk
        } else {
            ((x * p.l).exp() - 1.0) * p.ilk
        }
    }

    /// Fraction (0…1) of the segment ending at point i at phase ph.
    fn shape(&self, i: i32, ph: f64) -> f64 {
        let p = &self.pts[i as usize];
        let m = p.mode;
        if m == 2 {
            return 0.0;
        }
        if m == 0 {
            return Self::curve_k(p, ph);
        }
        if m == 1 {
            if ph < 0.5 {
                return Self::curve_k(p, ph * 2.0) * 0.5;
            }
            return 1.0 - Self::curve_k(p, (1.0 - ph) * 2.0) * 0.5;
        }
        if p.sign == 2 {
            return ph;
        }
        match m {
            3 => rnd(ph * p.p4 - p.p6) as f64 * p.p5,
            4 => {
                let x = ph * p.p4 - 0.5;
                let i2 = rnd(x - 0.5) as f64;
                let mut y = (x - i2) * 2.0 - 1.0;
                if p.sign < 0 {
                    let z = 1.0 - y.abs();
                    y = (1.0 - z * z * z) * if y < 0.0 { -1.0 } else { 1.0 };
                } else {
                    y = y * y * y;
                }
                (i2 + y * 0.5 + 1.0) * p.p5
            }
            5 => (rnd(ph * p.p4 - p.p6) & 1) as f64,
            6 => {
                if p.sign < 0 {
                    return (((ph * p.p4 + 0.75) * p.p5).sin() + 1.0) * 0.5;
                }
                let x = ph * p.p4 - 0.5;
                let i2 = rnd(x - 0.5) as f64;
                ((x - i2) * 2.0 - 1.0).abs()
            }
            7 => {
                let d = if p.sign > 0 { 1.0 - ph } else { ph };
                let d3 = d * d * d;
                ph - (d3 * d3 - d) * p.p4
            }
            8 => {
                if ph < 0.5 {
                    let x = ph * 2.0;
                    let d = if p.sign > 0 { 1.0 - x } else { x };
                    let d3 = d * d * d;
                    return (x - (d3 * d3 - d) * p.p4) * 0.5;
                }
                let x = (1.0 - ph) * 2.0;
                let d = if p.sign > 0 { 1.0 - x } else { x };
                let d3 = d * d * d;
                1.0 - (x - (d3 * d3 - d) * p.p4) * 0.5
            }
            9 => {
                let hp = fd(PI / 2.0);
                let d = if p.sign > 0 { (ph * hp).sin() } else { 1.0 - (ph * hp).cos() };
                ph - (ph - d) * p.p4
            }
            _ => ph,
        }
    }

    fn map_value(&self, x: f64) -> f64 {
        if self.pts.is_empty() {
            return 0.0 - self.offset;
        }
        let mut t0 = 0.0;
        for i in 1..self.pts.len() as i32 {
            let dt = self.pts[i as usize].dt;
            if x < t0 + dt && dt > 0.0 {
                let ph = (x - t0) / dt;
                let a = fd(self.level(i - 1, 0.0));
                let b = fd(self.level(i, 0.0) - a);
                return (ff(a) + ff(self.shape(i, ph)) * ff(b)) as f64;
            }
            t0 += dt;
        }
        fd(self.level(self.pts.len() as i32 - 1, 0.0))
    }

    fn is_default(&self) -> bool {
        if self.pts.is_empty() {
            return false;
        }
        if self.pts.iter().any(|p| p.y != self.pts[0].y) {
            return false;
        }
        self.pts[0].y == if self.offset == 0.5 { 0.5 } else { 1.0 }
    }
}

/// LFO oscillator.
#[derive(Clone, Copy, Default)]
struct LfoWave {
    k: f64,
    ik: f64,
    l: f64,
    uni: bool,
    p5: U32,
    p6: U32,
    p7: U32,
    s0: f64,
    s1: f64,
    start_phase: U32,
}

impl LfoWave {
    fn build(&mut self, tension: i32, skew: i32, pw: i32, unipolar: bool) {
        let a = (21f64.powf(tension.abs() as f64 / 128.0) - 1.0) * 0.05;
        let sg = tension.signum() as f64;
        let kk = fd((fd(a) * 9.999999843067494e17f64.ln()).exp() - 1.0) * sg;
        self.k = fd(kk);
        if self.k != 0.0 {
            self.ik = fd(1.0 / self.k.abs());
            self.l = fd((self.k.abs() + 1.0).ln());
        }
        let sk = fd(skew as f64 / 256.0);
        let pwf = fd(pw as f64 / 128.0);
        self.uni = unipolar;
        self.p7 = if 0.0078125 >= pwf { 0xFFFF_FFFF } else { rnd((ff(1.0 - pwf) * ff(4294967296.0) - 1.0f32) as f64) as U32 };
        let mut d = (fd((ff(1.0 - pwf) / 2.0f32) as f64) - sk * (1.0 - pwf.abs())) * 4294967296.0;
        let hi = self.p7.wrapping_sub(1);
        if d > hi as f64 {
            d = hi as f64;
        } else if d < 1.0 {
            d = 1.0;
        }
        self.p5 = rnd(d) as u64 as U32;
        if pwf < 0.0078125 {
            self.p6 = rnd(d + fd(pwf * 4294967296.0)) as u64 as U32;
            if self.p6 == 0 {
                self.p6 = 1;
            }
        } else {
            self.p6 = self.p5;
        }
        self.s0 = fd(2.0 / self.p6 as f64);
        self.s1 = fd(2.0 / self.p7.wrapping_sub(self.p5) as f64);
        self.start_phase = self.p5.wrapping_add(self.p7.wrapping_sub(self.p5) / 2).wrapping_add(1);
    }

    fn curve_k(&self, x: f64) -> f64 {
        if self.k == 0.0 {
            x
        } else if self.k > 0.0 {
            1.0 - (((1.0 - x) * self.l).exp() - 1.0) * self.ik
        } else {
            ((x * self.l).exp() - 1.0) * self.ik
        }
    }

    fn value(&self, u: U32) -> f64 {
        if u > self.p7 {
            return 1.0;
        }
        let v = if u < self.p6 {
            (1.0f32 - ff(u as f64 * self.s0)) as f64
        } else if u < self.p5 {
            return -1.0;
        } else {
            (ff(u.wrapping_sub(self.p5) as f64 * self.s1) - 1.0f32) as f64
        };
        if !self.uni {
            let r = self.curve_k(v.abs());
            return fd(r).copysign(v);
        }
        let x = fd((v + 1.0) * 0.5);
        fd(self.curve_k(x) * 2.0 - 1.0)
    }
}

// ---------------------------------------------------------------------------------------------
// FFT (radix 2, double): real forward / inverse with numpy's conventions

fn make_twiddles(n: usize, inverse: bool) -> Vec<Cd> {
    (0..n / 2)
        .map(|k| {
            let ang = 2.0 * PI * k as f64 / n as f64 * if inverse { 1.0 } else { -1.0 };
            Cd::new(ang.cos(), ang.sin())
        })
        .collect()
}

fn twiddles(n: usize, inverse: bool) -> &'static [Cd] {
    static T: OnceLock<[Vec<Cd>; 4]> = OnceLock::new();
    let t = T.get_or_init(|| [make_twiddles(4096, false), make_twiddles(4096, true), make_twiddles(16384, false), make_twiddles(16384, true)]);
    &t[(if n == 16384 { 2 } else { 0 }) + usize::from(inverse)]
}

fn fft(a: &mut [Cd], inverse: bool) {
    let n = a.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            a.swap(i, j);
        }
    }
    let w = twiddles(n, inverse);
    let mut len = 2;
    while len <= n {
        let step = n / len;
        let mut i = 0;
        while i < n {
            for k in 0..len / 2 {
                let u = a[i + k];
                let v = a[i + k + len / 2] * w[k * step];
                a[i + k] = u + v;
                a[i + k + len / 2] = u - v;
            }
            i += len;
        }
        len <<= 1;
    }
}

fn rfft(x: &[f64]) -> Vec<Cd> {
    let n = x.len();
    let mut a: Vec<Cd> = x.iter().map(|&v| Cd::new(v, 0.0)).collect();
    fft(&mut a, false);
    a.truncate(n / 2 + 1);
    a
}

/// Inverse real FFT into the caller's buffers (no allocation once they hold `n`).
fn irfft_into(x: &[Cd], n: usize, a: &mut Vec<Cd>, y: &mut Vec<f64>) {
    a.clear();
    a.resize(n, Cd::new(0.0, 0.0));
    a[0] = Cd::new(x[0].re, 0.0);
    for k in 1..n / 2 {
        a[k] = x[k];
        a[n - k] = x[k].conj();
    }
    a[n / 2] = Cd::new(x[n / 2].re, 0.0);
    fft(a, true);
    y.resize(n, 0.0);
    for i in 0..n {
        y[i] = a[i].re / n as f64;
    }
}

// ---------------------------------------------------------------------------------------------
// operator wavetable: 16 384 points + guard

const KN: usize = 16384;

#[derive(Clone, Copy)]
struct ShapeParams {
    m: f64,
    a0: f64,
    t: f64,
    p: f64,
}

fn shape_params(s: i32) -> ShapeParams {
    let x = s as f64 / 128.0;
    let mut r = ShapeParams { m: x, a0: 1.0, t: 0.0, p: 0.0 };
    if x > 1.0 {
        r.m = 1.0;
        if x <= 2.0 {
            r.a0 = 2.0 - x;
        } else {
            r.a0 = 0.0;
            if x <= 3.0 {
                r.t = x - 2.0;
            } else {
                r.t = 1.0;
                r.p = x - 3.0;
            }
        }
    }
    r
}

fn base_shape(phi: f64, s: &ShapeParams) -> f64 {
    if s.p > 0.0 {
        return if 1.0 - 0.75 * s.p <= phi { -1.0 } else { 1.0 };
    }
    let sn = if s.m < 1.0 { (PI * phi).sin() } else { 0.0 };
    if s.m <= 0.0 {
        return sn;
    }
    let mut u = phi + s.a0 / 2.0;
    if u > 2.0 {
        u -= 2.0;
    }
    let mut wf = if s.a0 < 2.0 { 1.0 - (u - s.a0) * (2.0 / (2.0 - s.a0)) } else { 0.0 };
    if s.t != 0.0 {
        wf = (if u >= 1.0 { -s.t } else { s.t }) + wf * (1.0 - s.t);
    }
    let wr = if s.a0 > 0.0 { (u / s.a0) * 2.0 - 1.0 } else { 0.0 };
    let w = if u >= s.a0 { wf } else { wr };
    sn * (1.0 - s.m) + w * s.m
}

struct TensionCurve {
    k: f64,
    kk: f64,
    l: f64,
}

impl TensionCurve {
    fn new(k: f64) -> Self {
        Self { k, kk: k.abs(), l: (k.abs() + 1.0).ln() }
    }
    fn at(&self, u: f64) -> f64 {
        if self.k == 0.0 {
            u
        } else if self.k > 0.0 {
            1.0 - (((1.0 - u) * self.l).exp() - 1.0) / self.kk
        } else {
            ((u * self.l).exp() - 1.0) / self.kk
        }
    }
}

fn op_floats(u: &UnitRaw, off: usize) -> [f32; 256] {
    let mut a = [0f32; 256];
    for (k, x) in a.iter_mut().enumerate() {
        let o = off + 4 * k;
        *x = f32::from_le_bytes([u.op[o], u.op[o + 1], u.op[o + 2], u.op[o + 3]]);
    }
    a
}

fn op_wave(u: &UnitRaw, gibbs: bool) -> Vec<f32> {
    let amps = op_floats(u, 0xc);
    let phs = op_floats(u, 0x40c);
    let (s, t, sk_i, sine, pre) = (op_int(u, 0x80c), op_int(u, 0x810), op_int(u, 0x814), op_int(u, 0x818), op_int(u, 0x81c));
    let (half, even, absol) = (u.op[0x820] != 0, u.op[0x821] != 0, u.op[0x822] != 0);
    let sp = shape_params(s);
    let mut out = vec![0f32; KN];
    let sk = sk_i > 0;
    let skew = TensionCurve::new(if sk { (1e9f64.ln() * ((sk_i as f64 / 128.0 * 21f64.ln()).exp() - 1.0) * 0.05).exp() - 1.0 } else { 0.0 });
    for k in 0..256 {
        let a = amps[k];
        if a == 0.0 {
            continue;
        }
        let mut step = 2.0 * (k + 1) as f64 / KN as f64;
        let mut per = 2.0;
        if half {
            step /= 2.0;
            per = 1.0;
        }
        let mut wrap = per;
        if even {
            wrap = per * 2.0;
            step *= 2.0;
        }
        let mut ph = (phs[k] * 2.0f32) as f64;
        let af = a as f64;
        for o in out.iter_mut() {
            while ph > wrap {
                ph -= wrap;
            }
            let mut q = ph;
            if sk {
                let c = skew.at((q - 1.0).abs());
                q = if q <= 1.0 { 1.0 - c } else { 1.0 + c };
            }
            let mut v = if ph <= per { base_shape(q, &sp) } else { 0.0 };
            if sine > 0 {
                v = (v * sine as f64 * 0.03681553890925539).sin();
            }
            *o = ff(*o as f64 + v * af);
            ph += step;
        }
    }
    let pk = out.iter().fold(0f32, |m, v| m.max(v.abs()));
    let mut o: Vec<f64> = if pk > TINY {
        let inv = 1.0f32 / pk;
        out.iter().map(|&v| (v * inv) as f64).collect()
    } else {
        out.iter().map(|&v| v as f64).collect()
    };
    if t != 0 {
        let aa = ((t.abs() as f64 / 128.0 * 21f64.ln()).exp() - 1.0) * 0.05;
        let tension = TensionCurve::new(((aa * 9.999999843067494e17f64.ln()).exp() - 1.0).copysign(t as f64));
        for v in o.iter_mut() {
            *v = tension.at(v.abs()).copysign(*v);
        }
    }
    if absol {
        for v in o.iter_mut() {
            *v = v.abs();
        }
    }
    let m = rnd(((0.35 * pre as f64 / 128.0 + 0.65) * 1e10f64.ln()).exp_m1_compat() * 1.6384e-6);
    if m <= (KN / 2) as i64 {
        let mut x = rfft(&o);
        for v in x.iter_mut().skip(m.max(0) as usize) {
            *v = Cd::new(0.0, 0.0);
        }
        if gibbs && m > 1 {
            let l = (m - 1) as f64;
            for j in 1..m as usize {
                let xx = j as f64 * PI / l;
                x[j] *= xx.sin() / xx;
            }
        }
        let (mut a, mut y) = (Vec::new(), Vec::new());
        irfft_into(&x, KN, &mut a, &mut y);
        o = y;
    }
    let mut tab = vec![0f32; KN + 1];
    for i in 0..KN {
        let mut v = ff(o[i]);
        if v.abs() < TINY {
            v = 0.0;
        }
        tab[i] = v;
    }
    tab[KN] = tab[0];
    tab
}

/// `exp(x) − 1` computed as LYNX does it (`std::exp (x) − 1`, not `expm1`).
trait ExpM1Compat {
    fn exp_m1_compat(self) -> f64;
}
impl ExpM1Compat for f64 {
    fn exp_m1_compat(self) -> f64 {
        self.exp() - 1.0
    }
}

/// The noise LCG s ← s·0x08088405 + 1 advanced n steps at once.
fn lcg_jump(s: U32, mut n: u64) -> U32 {
    let (mut a, mut c, mut aa, mut cc) = (0x0808_8405u32, 1u32, 1u32, 0u32);
    while n > 0 {
        if n & 1 != 0 {
            aa = aa.wrapping_mul(a);
            cc = cc.wrapping_mul(a).wrapping_add(c);
        }
        c = c.wrapping_mul(a).wrapping_add(c);
        a = a.wrapping_mul(a);
        n >>= 1;
    }
    aa.wrapping_mul(s).wrapping_add(cc)
}

/// The uniform generator of the pluck excitation (Intel IPP's ippsRandUniform_Direct_32f).
fn ipp_rand_uniform(out: &mut [f32], low: f32, high: f32, seed: U32) {
    const A: U32 = 69069;
    const C: U32 = 0x3c6e_f373;
    let n = out.len();
    let x0 = (high - low) as f64 * 2.3283064365387e-10;
    let x2 = (low + high) as f64 * 0.5;
    let s32 = |x: U32| x as i32 as f64;
    let mut r10 = seed;
    let mut eax: U32 = 0x436c_bae9;
    let mut r14 = r10.wrapping_mul(A).wrapping_add(C);
    let mut r12 = r14.wrapping_mul(A).wrapping_add(C);
    let mut r11: U32 = 0xffff_ffff;
    for k in 0..n / 2 {
        r12 = 0u32.wrapping_sub(r12).wrapping_add(r14).wrapping_add(r11);
        r11 = if r12 & 0x8000_0000 != 0 { 0xffff_ffff } else { 0 };
        let edi = r12.wrapping_sub(if r11 != 0 { 18 } else { 0 });
        eax = eax.wrapping_mul(A);
        let esi = eax.wrapping_add(C);
        let mut r8 = 0u32.wrapping_sub(r14).wrapping_add(r10).wrapping_add(r11);
        r11 = if r8 & 0x8000_0000 != 0 { 0xffff_ffff } else { 0 };
        r14 = edi;
        let v1 = edi.wrapping_add(eax).wrapping_add(C);
        let edi2 = esi.wrapping_mul(A);
        eax = edi2.wrapping_add(C);
        r8 = r8.wrapping_sub(if r11 != 0 { 18 } else { 0 });
        r12 = r10;
        r10 = r8;
        let v2 = r8.wrapping_add(edi2).wrapping_add(C);
        out[2 * k] = ff(s32(v1) * x0 + x2);
        out[2 * k + 1] = ff(s32(v2) * x0 + x2);
    }
    if n & 1 != 0 {
        let r14b = r14.wrapping_sub(r12).wrapping_add(r11);
        let r8b = r14b.wrapping_sub(if r14b & 0x8000_0000 != 0 { 18 } else { 0 });
        eax = eax.wrapping_mul(A);
        let v = r8b.wrapping_add(eax).wrapping_add(C);
        out[n - 1] = ff(s32(v) * x0 + x2);
    }
}

// ---------------------------------------------------------------------------------------------
// the immutable patch

#[derive(Clone, Default)]
struct ArtDef {
    unit: usize,
    index: usize,
    mode: i32,
    base: f64,
    file_env_depth: f64,
    env: Curve,
    lfo_curve: Curve,
    maps: [Curve; 6],
    map_default: [bool; 6],
    wave: LfoWave,
    knobs: [i32; 4],
    env_flags: i32,
    lfo_flags: i32,
    lfo_speed: i32,
    lfo_start: U32,
    lfo_on: bool,
}

/// A parsed patch with its wavetables, prepared curves and filter shapers (built on the UI thread).
pub struct Patch {
    s: StateRaw,
    wave: [Vec<f32>; 6],
    spectrum: [Vec<Cd>; 6],
    arts: Vec<ArtDef>,
    shaper: [Vec<f64>; 3],
    shaper_n: [i32; 3],
    ws_on: [bool; 3],
    ws_uni: [bool; 3],
    active_arts: Vec<usize>,
    gibbs: bool,
}

fn build_arts(p: &mut Patch) {
    p.arts = vec![ArtDef::default(); NUM_ARTS];
    for u in 0..10 {
        for k in 0..ARTS[u] {
            let a: &ArtRaw = &p.s.units[u].art[k];
            let d = &mut p.arts[ART_BASE[u] + k];
            d.unit = u;
            d.index = k;
            // arts 0, 3 additive everywhere, filter arts 2, 3, operator art 4
            let add = k == 0 || k == 3 || ((6..=8).contains(&u) && (k == 2 || k == 3)) || (u < 6 && k == 4);
            d.mode = i32::from(add);
            let off = if add { 0.5 } else { 0.0 };
            let clamp_on = !(u < 6 && k == 3);
            d.base = f32::from_bits(a.fl as u32) as f64;
            d.file_env_depth = a.envdepth as f64;
            d.env.build(&a.env, off, clamp_on);
            d.lfo_curve.build(&a.lfo, 0.5, true);
            d.lfo_curve.clamp = clamp_on;
            for m in 0..6 {
                d.maps[m].build(&a.maps[m], off, true);
                d.map_default[m] = d.maps[m].is_default();
            }
            d.wave.build(a.lfo_p[1], a.lfo_p[2], a.lfo_p[3], a.lfo.flags & 4 != 0);
            d.knobs = a.knobs;
            d.env_flags = a.env.flags;
            d.lfo_flags = a.lfo.flags;
            d.lfo_speed = a.lfo_p[0];
            d.lfo_start = d.wave.start_phase.wrapping_add(a.lfo5 as U32);
            d.lfo_on = a.lfo.on != 0 && !a.lfo.pts.is_empty();
            if d.env.pts.is_empty() {
                d.env.on = false;
            }
            if d.env.on || d.lfo_on || !d.map_default[2] || !d.map_default[3] {
                p.active_arts.push(ART_BASE[u] + k);
            }
        }
    }
}

/// The filter waveshaper table, rasterised with the map evaluator.
fn build_shaper(p: &mut Patch, k: usize) {
    let u = &p.s.units[6 + k];
    let on = u.f.get(0x28..0x2c).map_or(0, |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    p.ws_on[k] = on != 0;
    p.ws_uni[k] = u.fbits > 0;
    if !p.ws_on[k] {
        return;
    }
    let uni = p.ws_uni[k];
    let mut c = Curve::default();
    c.build(&u.shape, if uni { 0.5 } else { 0.0 }, true);
    let n = (if uni { 2 } else { 1 }) * 0x4000 - 1;
    let sc = (if uni { 2 } else { 1 }) * 0x8000 - 1;
    let dx = fd(1.0 / n as f64);
    let mut t = vec![0.0; n as usize + 2];
    for i in 0..=n {
        let v = c.map_value(i as f64 * dx);
        t[i as usize] = rnd((ff(v) * sc as f32) as f64).clamp(-32768, 32767) as f64;
    }
    t[n as usize + 1] = t[n as usize];
    p.shaper[k] = t;
    p.shaper_n[k] = n;
}

/// The patch for a parsed state: articulators, shapers and the wavetables of the operators that
/// can sound (one thread per table).
pub fn build_patch(s: StateRaw) -> Patch {
    let mut p = Patch {
        gibbs: s.b4f6 != 0,
        s,
        wave: Default::default(),
        spectrum: Default::default(),
        arts: Vec::new(),
        shaper: Default::default(),
        shaper_n: [0; 3],
        ws_on: [false; 3],
        ws_uni: [false; 3],
        active_arts: Vec::new(),
    };
    build_arts(&mut p);
    for k in 0..3 {
        build_shaper(&mut p, k);
    }
    let gibbs = p.gibbs;
    let s = &p.s;
    let built: Vec<(usize, Vec<f32>, Vec<Cd>)> = std::thread::scope(|sc| {
        let mut jobs = Vec::new();
        for u in 0..6 {
            let mut used = s.cell(0, u, 8) != 0 || s.cell(0, u, 7) != 0;
            for i in 0..6 {
                used = used || s.cell(0, i, u) != 0 || s.cell(1, i, u) != 0;
            }
            for f in 6..9 {
                used = used || s.cell(0, f, u) != 0;
            }
            let un = &s.units[u];
            // (plucked operators are excited at every note on, sounding or not)
            if !used && un.op[0x826] == 0 {
                continue;
            }
            jobs.push(sc.spawn(move || {
                let w = op_wave(un, gibbs);
                let spec = if un.op[0x827] != 0 && un.op[0x826] == 0 { rfft(&w[..KN].iter().map(|&v| v as f64).collect::<Vec<_>>()) } else { Vec::new() };
                (u, w, spec)
            }));
        }
        jobs.into_iter().map(|j| j.join().expect("wavetable thread")).collect()
    });
    for (u, w, spec) in built {
        p.wave[u] = w;
        p.spectrum[u] = spec;
    }
    p
}

// ---------------------------------------------------------------------------------------------
// per-voice articulator state

#[derive(Clone, Copy)]
struct EnvSt {
    ttime: f64,
    knobs: [f64; 4],
    out: f64,
    stage: i32,
    idx: i32,
    sub: i32,
    phase: f64,
    rate: f64,
    start: f64,
    delta: f64,
    md: f64,
    susmod: f64,
    hold: bool,
}

impl Default for EnvSt {
    fn default() -> Self {
        Self { ttime: 0.0, knobs: [1.0, 1.0, 0.0, 1.0], out: 0.0, stage: 9, idx: 0, sub: 9, phase: 0.0, rate: 0.0, start: 0.0, delta: 0.0, md: 0.0, susmod: 0.0, hold: false }
    }
}

impl EnvSt {
    fn setup(&mut self, tt: f64, k: [f64; 4]) {
        *self = EnvSt { ttime: tt, knobs: [fd(k[0]), fd(k[1]), fd(k[2]), fd(k[3])], ..Default::default() };
    }

    fn init(&mut self, c: &Curve) {
        if !c.on || c.pts.is_empty() {
            self.stage = 9;
            self.sub = 9;
            self.start = 0.0;
            self.delta = 0.0;
            self.out = 0.0;
            return;
        }
        self.idx = 0;
        self.md = 0.0;
        self.stage = if c.decay < 0 { 3 } else { 1 };
        if c.pts[0].dt == 0.0 {
            self.rate = 1.0;
            self.phase = 1.0;
        } else {
            self.rate = self.ttime / c.pts[0].dt;
            self.phase = 0.0;
        }
        self.sub = self.stage;
        self.start = fd(c.level(0, self.md));
        self.delta = 0.0;
        self.out = self.start;
        self.hold = c.zeroloop;
    }

    fn apply_knobs(&mut self, c: &Curve) {
        self.susmod = if c.sus < 0 { 0.0 } else { self.knobs[2] };
        self.hold = self.hold || self.knobs[1] <= 0.0;
        if self.stage >= 2 {
            self.md = self.susmod;
        }
        if c.on && !c.pts.is_empty() {
            self.out = fd(c.level(0, self.md));
        }
    }

    fn process(&mut self, c: &Curve, adv: f64) {
        let n = c.pts.len() as i32;
        if !(self.idx >= 0 && self.idx <= n - 1) {
            return;
        }
        self.phase += adv * self.rate;
        let mut guard = 0;
        while self.phase >= 1.0 && {
            guard += 1;
            guard < 100000
        } {
            if self.rate == 0.0 {
                self.phase = adv;
            } else {
                self.phase = (self.phase - 1.0) / self.rate;
            }
            self.start = fd(c.level(self.idx, self.md));
            let mut stop = false;
            if self.idx < c.endpt || c.endpt < 0 || self.stage > 5 {
                if c.decay >= 0 && self.idx >= c.decay && self.sub < 3 {
                    self.stage = self.stage.max(3);
                    self.sub = 3;
                    self.md = self.susmod;
                }
                if self.idx < n - 1 {
                    self.idx += 1;
                } else {
                    self.stage = 9;
                    stop = true;
                }
            } else if c.loop_ < 0 {
                stop = true;
            } else {
                self.sub = 4;
                self.idx = c.loop_ + 1;
                stop = self.hold;
            }
            self.delta = fd(c.level(self.idx, self.md) - self.start);
            if !stop {
                let ki = (if self.stage > 2 { 1 } else { 0 }) + if self.stage >= 6 && c.sus >= 0 { 2 } else { 0 };
                let dur = (if self.idx >= 0 && self.idx < n { fd(c.pts[self.idx as usize].dt) } else { 0.0 }) * self.knobs[ki];
                if dur <= 0.0 {
                    self.rate = 1.0;
                    self.phase += 1.0;
                } else {
                    self.rate = self.ttime / dur;
                    self.phase *= self.rate;
                }
            } else {
                self.phase = 0.0;
                self.rate = 0.0;
            }
        }
        if self.delta == 0.0 {
            self.out = self.start;
        } else {
            let fr = if self.idx >= 0 && self.idx < n { ff(c.shape(self.idx, self.phase)) } else { 0.0 };
            self.out = (ff(self.start) + fr * ff(self.delta)) as f64;
        }
    }

    fn release(&mut self, c: &Curve) {
        if self.stage >= 6 {
            return;
        }
        if c.sus >= 0 {
            self.idx = c.sus;
            let lv = c.level_c(self.idx, self.md, false);
            self.md = fd(self.md + (self.out - lv));
            self.phase = 1.0;
            self.sub = 6;
        }
        self.stage = 6;
        if self.rate == 0.0 {
            self.phase = 1.0;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct LfoSt {
    env: EnvSt,
    phase: U32,
    inc: i64,
    out: f64,
    on: bool,
}

impl LfoSt {
    fn process(&mut self, c: &Curve, wave: &LfoWave, adv: f64) {
        let e = &mut self.env;
        let mut adv2 = adv;
        if e.idx == 0 && e.stage < 9 && e.phase < 1.0 {
            let x = if e.rate != 0.0 { adv + (e.phase - 1.0) / e.rate } else { adv };
            adv2 = if x > 0.0 { x } else { 0.0 };
        }
        e.process(c, adv);
        if e.idx != 0 || e.stage > 8 || e.phase >= 1.0 {
            self.phase = self.phase.wrapping_add(rnd(adv2 * self.inc as f64) as U32);
            self.out = (ff(self.env.out) * ff(wave.value(self.phase))) as f64;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ArtSt {
    mode: i32,
    base: f64,
    envdepth: f64,
    lfodepth: f64,
    env: EnvSt,
    lfo: LfoSt,
    stat: f64,
    tabs: [f64; 2],
    ntabs: usize,
    out: f64,
    first: bool,
    rel_mult: f64,
}

impl ArtSt {
    fn combine(&self, a: f64, b: f64) -> f64 {
        if self.mode == 0 {
            (ff(a) * ff(b)) as f64
        } else {
            (ff(a) + ff(b)) as f64
        }
    }
    fn active(&self, d: &ArtDef) -> bool {
        d.env.on || self.lfo.on || self.ntabs > 0
    }
    fn finished(&self) -> bool {
        self.env.stage.min(self.lfo.env.stage) >= 9
    }

    fn tick(&mut self, d: &ArtDef) {
        let adv = if self.first { 0.0 } else { 1.0 };
        self.first = false;
        let mut o = self.stat;
        for i in 0..self.ntabs {
            o = self.combine(o, self.tabs[i]);
        }
        if d.env.on {
            self.env.process(&d.env, adv);
            if self.mode == 1 {
                o = (ff(o) + ff(self.env.out) * ff(self.envdepth)) as f64;
            } else {
                o = (ff(o) * ff(self.env.out) * ff(self.envdepth)) as f64;
            }
        }
        if self.lfo.on {
            self.lfo.process(&d.lfo_curve, &d.wave, adv);
            if self.mode == 1 {
                o = (ff(o) + ff(self.lfo.out) * ff(self.lfodepth)) as f64;
            } else {
                o = (ff(o) * (ff(self.lfo.out) * ff(self.lfodepth) * 2.0 + 1.0)) as f64;
            }
        }
        self.out = o;
    }

    fn release(&mut self, d: &ArtDef) {
        let rm = ff(self.rel_mult);
        self.env.knobs[3] = (ff(self.env.knobs[3]) * rm) as f64;
        self.lfo.env.knobs[3] = (ff(self.lfo.env.knobs[3]) * rm) as f64;
        self.env.release(&d.env);
        self.lfo.env.release(&d.lfo_curve);
    }
}

// ---------------------------------------------------------------------------------------------
// filter units 6…8

#[derive(Clone, Default)]
struct FiltDef {
    kind: i32,
    n: i32,
    nph: i32,
    flat: bool,
    os2: bool,
    alt: bool,
    k184: f64,
    qexp: f64,
    fmode: f64,
    gl: f64,
    gb: f64,
    gh: f64,
    p: [i32; 10],
    tab: Vec<f64>,
}

fn g11(x: f64) -> f64 {
    if x == 1.0 {
        1.0
    } else {
        (11f64.powf(x) - 1.0) / 10.0
    }
}

impl FiltDef {
    fn build(&mut self, u: &UnitRaw, fs: f64) {
        self.p = u.p;
        let hq = u.f.first().is_some_and(|&b| b != 0);
        self.flat = u.f.get(1).is_some_and(|&b| b != 0);
        self.kind = u.f.get(0x2c..0x30).map_or(3, |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let ratio = 44100.0 / fs;
        let mode = self.p[0].clamp(0, 5);
        self.n = mode - 1;
        self.os2 = (hq && fs <= 0x2b10f as f64) || (self.kind == 11 && fs <= 0x15887 as f64);
        self.k184 = fd(ratio * if self.os2 { 0.5 } else { 1.0 });
        let mut fm = fd(mode as f64);
        self.alt = false;
        self.qexp = 1.0;
        self.nph = 0;
        if self.kind < 0 || self.kind > 12 {
            self.n = -1;
        }
        if self.kind == 12 {
            self.nph = mode + if self.flat { 5 } else { 0 };
        } else {
            if self.n > 2 {
                self.alt = true;
                self.n -= 2;
            }
            self.qexp = if self.n >= 0 {
                if self.kind == 11 {
                    fd(1.0 / ((self.n as f64 / 4.0) + 1.0))
                } else {
                    fd(1.0 / (self.n + 1) as f64)
                }
            } else {
                1.0
            };
            if self.kind == 5 && fm != 0.0 {
                fm = fd(1.0 / fm);
            }
        }
        self.fmode = fd(fm * 0.34657359027997264);
        self.gl = fd(g11(fd(self.p[4] as f64 * 0.0078125)));
        self.gb = fd(g11(fd(self.p[5] as f64 * 0.0078125)));
        self.gh = fd(g11(fd(self.p[6] as f64 * 0.0078125)));
        self.tab.clear();
        if self.kind == 0 {
            let r = ratio / if self.os2 { 2.0 } else { 1.0 };
            for i in 0..4096 {
                let x = fd(1.0f64.min(fd((i as f64 * (1.0 / 2048.0) + 0.01) * 0.5)));
                let v = 2.0 * (fd(x.asin()) * r).sin();
                if v >= 1.175 {
                    self.tab.push(1.175);
                    break;
                }
                self.tab.push(fd(v));
            }
        }
    }
    fn alt_exp(&self) -> f64 {
        if self.n == 1 {
            0.5
        } else {
            0.75
        }
    }
}

#[derive(Clone, Copy)]
struct Coefs {
    f: [f64; 3],
    q0: f64,
    lime: [[f64; 2]; 3],
    biq: [[f64; 5]; 3],
    mango: [[f64; 4]; 3],
    ph_a: f64,
    ph_dep: f64,
}

impl Default for Coefs {
    fn default() -> Self {
        Self { f: [0.0; 3], q0: 1.0, lime: [[0.0; 2]; 3], biq: [[0.0; 5]; 3], mango: [[0.0; 4]; 3], ph_a: 0.0, ph_dep: 0.0 }
    }
}

fn biquad_coefs(code: i32, a: f64, alpha: f64, s: f64, c: f64, o: &mut [f64; 5]) {
    if (1..=5).contains(&code) {
        let k = 1.0 / (alpha + 1.0);
        let a1 = k * c * -2.0;
        let a2 = k * (1.0 - alpha);
        let (b0, b1, b2);
        match code {
            1 => {
                b1 = k * (1.0 - c);
                b0 = b1 * 0.5;
                b2 = b0;
            }
            2 => {
                b0 = k * alpha;
                b1 = 0.0;
                b2 = -k * alpha;
            }
            3 => {
                b0 = k;
                b1 = a1;
                b2 = k;
            }
            4 => {
                b1 = -k * (c + 1.0);
                b0 = -b1 * 0.5;
                b2 = b0;
            }
            _ => {
                b0 = a2;
                b1 = a1;
                b2 = 1.0;
            }
        }
        *o = [b0, b1, b2, a1, a2];
        return;
    }
    if code == 6 {
        let d2 = (a - 1.0) * c;
        let p3 = alpha * s;
        let k = 1.0 / (a + 1.0 + d2 + p3);
        o[3] = k * ((a - 1.0) + (a + 1.0) * c) * -2.0;
        o[4] = k * ((a + 1.0 + d2) - p3);
        o[1] = k * a * 2.0 * ((a - 1.0) - (a + 1.0) * c);
        o[0] = k * a * (((a + 1.0) - d2) + p3);
        o[2] = k * a * (((a + 1.0) - d2) - p3);
        return;
    }
    if code == 7 {
        let k = 1.0 / (alpha / a + 1.0);
        let a1 = k * c * -2.0;
        let a2 = k * (1.0 - alpha / a);
        *o = [k * (alpha * a + 1.0), a1, k * (1.0 - alpha * a), a1, a2];
        return;
    }
    let d2 = (a - 1.0) * c;
    let p3 = alpha * s;
    let k = 1.0 / (((a + 1.0) - d2) + p3);
    o[3] = k * ((a - 1.0) - (a + 1.0) * c) * 2.0;
    o[4] = k * (((a + 1.0) - d2) - p3);
    o[1] = k * a * -2.0 * ((a - 1.0) + (a + 1.0) * c);
    o[0] = k * a * (a + 1.0 + d2 + p3);
    o[2] = k * a * ((a + 1.0 + d2) - p3);
}

/// Coefficient laws per filter type.
fn filter_coefs(d: &FiltDef, c: f64, mut r: f64, gain_l: f64, cf: &mut Coefs) {
    let t = d.kind;
    let n = d.n;
    if (1..=10).contains(&t) && d.flat {
        r = r * (c + 1.0) * 0.5;
    }
    if t == 0 {
        let mut dd = if c > 0.0 { fd(26f64.powf(c) - 1.0) * 0.03959999978542328 } else { 0.0 };
        let mut q = if r <= 0.0 {
            1.0
        } else if r >= 1.0 {
            0.2
        } else {
            1.0 - r * 0.800000011920929
        };
        if d.flat {
            q *= q;
        }
        let mut i = n;
        while i >= 0 {
            let idx = rnd(dd * 2048.0).min(d.tab.len() as i64 - 1);
            cf.f[i as usize] = d.tab[idx.max(0) as usize];
            if d.alt {
                dd = dd.powf(d.alt_exp());
            }
            i -= 1;
        }
        cf.q0 = fd(q);
        return;
    }
    if t == 1 || t == 2 {
        let mut dd = 0.0;
        if c > 0.0 {
            dd = (fd(76f64.powf(c) - 1.0) * 0.01324).min(1.6);
        }
        let mut q = 1.0;
        if r > 0.0 {
            q = if r >= 1.0 { 50.0 } else { fd(1001f64.powf(fd(r)) - 1.0) * 0.049 + 1.0 };
        }
        if n > 0 {
            q = q.powf(d.qexp);
        }
        let sc = d.k184 * 1.5707963267948966;
        let mut i = n;
        while i >= 0 {
            let w = (dd + 0.007) * sc;
            let cw = w.min(1.2566370614359172).cos();
            let a = fd(2.0 - cw * 2.0);
            let tt = cw - 1.0;
            let mut b = fd(((-tt * tt * tt).sqrt() * 1.41421354) / (q * tt) + 1.0);
            if b < 0.1 {
                b = fd(0.1);
            }
            cf.lime[i as usize] = [a, b];
            if d.alt {
                dd = dd.powf(d.alt_exp());
            }
            i -= 1;
        }
        return;
    }
    if (3..=10).contains(&t) {
        let mut dd = 0.0;
        let off;
        if t == 3 {
            dd = if c > 0.0 { fd(1501f64.powf(c) - 1.0) * 0.0006646666442975402 } else { 0.0 };
            off = 0.003;
        } else {
            let lim = if t == 6 { 0.6001 } else { 1.0001 };
            if c > 0.0 {
                dd = (fd(1501f64.powf(c) - 1.0) * 0.00039993334212340415).min(lim);
            }
            off = 0.0001;
        }
        let (mut a, mut qq, mut q, mut s_a, mut kk, mut bw) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        if t == 3 || t == 6 || t == 7 {
            q = 0.1;
            if r > 0.0 {
                q = if r >= 1.0 { 50.0 } else { fd(2001f64.powf(fd(r)) - 1.0) * 0.024950001388788223 + 0.1 };
            }
            if n > 0 {
                q = q.powf(d.qexp);
            }
            qq = 0.5 / q;
        } else if t == 4 || t == 5 {
            q = 0.01;
            if r > 0.0 {
                q = if r >= 1.0 { 12.0 } else { fd(101f64.powf(fd(r)) - 1.0) * 0.11989999562501907 + 0.01 };
            }
        } else if t == 8 || t == 10 {
            let rr = 1.0 - r;
            let mut s = 0.1;
            if rr > 0.0 {
                s = if rr >= 1.0 { 1.0 } else { fd(3f64.powf(fd(rr)) - 1.0) * 0.44999998807907104 + 0.1 };
            }
            a = gain_l;
            if n > 0 {
                a = a.powf(d.qexp);
            }
            s_a = a.sqrt();
            kk = ((a + 1.0 / a) * (1.0 / s - 1.0) + 2.0).sqrt();
        } else {
            let rr = 1.0 - r;
            bw = 0.1;
            if rr > 0.0 {
                bw = if rr >= 1.0 { 100.0 } else { fd(2001f64.powf(fd(rr)) - 1.0) * 0.049949999898672104 + 0.1 };
            }
            a = gain_l;
            if n > 0 {
                a = a.powf(d.qexp);
            }
        }
        const BIQ: [i32; 11] = [0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        let sc = d.k184 * 6.283185307179586;
        let mut i = n;
        while i >= 0 {
            let w = ((dd + off) * sc).clamp(0.0, 2.849517146113191);
            let (s, cw) = (w.sin(), w.cos());
            let code = BIQ[t as usize];
            let o = &mut cf.biq[i as usize];
            if t == 3 || t == 6 || t == 7 {
                biquad_coefs(code, 0.0, s * qq, s, cw, o);
            } else if t == 4 || t == 5 {
                biquad_coefs(code, 0.0, s * ((q * d.fmode * w) / s).sinh(), s, cw, o);
            } else if t == 8 || t == 10 {
                biquad_coefs(code, a, s_a * kk, s, cw, o);
            } else {
                biquad_coefs(code, a, s / (bw * 2.0), s, cw, o);
            }
            if d.alt {
                dd = dd.powf(d.alt_exp());
            }
            i -= 1;
        }
        return;
    }
    if t == 11 {
        let mut dd = 0.0;
        if c > 0.0 {
            dd = (fd(201f64.powf(c) - 1.0) * 0.014949999749660492).min(3.0);
        }
        let g = gain_l;
        let drv = fd(251f64.powf(g) - 1.0) * 0.12;
        let inv = if drv >= 0.001 { 1.0 / drv } else { 0.0 };
        let mut res = 0.0;
        if r > 0.0 {
            res = fd(fd(drv).min(1.0)) * 0.6 + 1.9;
            if r < 1.0 {
                res *= r;
            }
        }
        if n > 0 {
            res = (res + 1.0).powf(d.qexp) - 1.0;
        }
        let sc = d.k184 * 0.5;
        let mut i = n;
        while i >= 0 {
            let w = ((dd + 0.01) * sc).min(0.65);
            let w2 = w * w;
            let mut coef = 1.0 - (-PI * (((w * 1.873 * w2 + w2 * 0.4955) - w * 0.649) + 0.9988) * w).exp();
            let mut fb = fd(-res * (w2 * -3.9364 + w * 1.8409 + 0.9968));
            let (k4, k58);
            if drv >= 0.001 {
                k58 = drv * 2.0;
                coef *= inv;
                let k = fd((inv * 4.0).tanh());
                if d.flat {
                    fb = fd(fb * k);
                }
                k4 = fd((1.0 / k) * 0.5 * (1.0 - fb));
            } else {
                k4 = fd((1.0 - fb) * 0.5);
                k58 = 0.0;
            }
            cf.mango[i as usize] = [coef, fb, k4, k58];
            if d.alt {
                dd = dd.powf(d.alt_exp());
            }
            i -= 1;
        }
        return;
    }
    // 12: the phaser
    let mut dd = 0.0;
    if c > 0.0 {
        dd = fd(151f64.powf(c) - 1.0) * 0.006666000001132488;
    }
    let mut dep = 0.0;
    if r > 0.0 {
        dep = if r >= 1.0 { 0.9 } else { fd((fd(r * 10.0) + 1.0).ln() / 11f64.ln()) * 0.9 };
    }
    let w = ((dd + 0.0001) * d.k184).min(1.0);
    let mut a = fd((1.0 - w) / (w + 1.0));
    if a.abs() < 5.960464477539063e-08 {
        a = 0.0;
    }
    cf.ph_a = a;
    cf.ph_dep = fd(dep);
}

#[derive(Clone, Copy)]
struct FiltState {
    svf: [[f32; 2]; 3],
    st: [[f64; 4]; 3],
    mg: [[f32; 5]; 3],
    ph: [f32; 32],
    phfb: f32,
    prev_set: bool,
    prev: [f64; 8],
    gprev_set: bool,
    gprev: [f32; 3],
    coefs_set: bool,
    last_c: f64,
    last_r: f64,
    last_gain: f64,
    coefs: Coefs,
}

impl Default for FiltState {
    fn default() -> Self {
        Self { svf: [[0.0; 2]; 3], st: [[0.0; 4]; 3], mg: [[0.0; 5]; 3], ph: [0.0; 32], phfb: 0.0, prev_set: false, prev: [0.0; 8], gprev_set: false, gprev: [0.0; 3], coefs_set: false, last_c: 0.0, last_r: 0.0, last_gain: 0.0, coefs: Coefs::default() }
    }
}

/// Scratch buffers for one filter call (2× oversampled length).
#[derive(Default)]
struct FiltScratch {
    y: Vec<f32>,
    ga: [Vec<f32>; 3],
}

fn lane_ramp(start: f32, inc: f32, n: usize, g: &mut [f32]) {
    let f4 = inc * 4.0;
    let mut lanes = [start + 0.0 * f4, start + 0.25 * f4, start + 0.5 * f4, start + 0.75 * f4];
    let full = (n >> 4) << 4;
    let mut j = 0;
    while j < full {
        for c in 0..4 {
            g[j + c] = lanes[c];
            lanes[c] += f4;
        }
        j += 4;
    }
    let mut v = lanes[0];
    for x in g.iter_mut().take(n).skip(full) {
        *x = v;
        v += inc;
    }
}

/// Start value, per-sample increment and the new "previous" value of a ramp to `target`.
fn ramp_out(prev: f32, target: f32, n: usize, maxstep: f32) -> (f32, f32, f32) {
    let start = prev;
    let mut inc = target - prev;
    let mut newprev = prev;
    if inc != 0.0 {
        newprev = target;
        inc /= n as f32;
        if inc.abs() > maxstep {
            inc = maxstep.copysign(inc);
            newprev = prev + inc * n as f32;
            if newprev.abs() < TINY {
                newprev = 0.0;
                inc = (-prev) / n as f32;
            }
        }
    }
    (start, inc, newprev)
}

/// One stage set over y in place, plain coefficients.
fn filter_run(d: &FiltDef, s: &mut FiltState, c: &Coefs, y: &mut [f32], gl: f32, gb: f32, gh: f32, ga: Option<&[Vec<f32>; 3]>) {
    let t = d.kind;
    let n = d.n;
    let nn = y.len();
    if t == 0 {
        // the stages sample by sample (stage i + 1 reads stage i's output of the same sample)
        let st = (n + 1) as usize;
        let (mut f, mut q, mut lo, mut bd) = ([0f32; 3], [0f32; 3], [0f32; 3], [0f32; 3]);
        let q0 = c.q0 as f32;
        for i in 0..st {
            f[i] = c.f[i] as f32;
            let mut qq = if i == 0 { q0 } else { 1.0 };
            if d.flat {
                qq = if i == 0 { (qq * d.k184 as f32) / f[i] } else { d.k184 as f32 / f[i] };
            }
            q[i] = qq;
            lo[i] = s.svf[i][0];
            bd[i] = s.svf[i][1];
        }
        for k in 0..nn {
            let mut v = y[k];
            for i in 0..st {
                lo[i] = bd[i] * f[i] + lo[i];
                let hi = v - (bd[i] * q[i] + lo[i]);
                bd[i] = hi * f[i] + bd[i];
                v = match ga {
                    None => (lo[i] * gl + bd[i] * gb) + hi * gh,
                    Some(g) => (lo[i] * g[0][k] + bd[i] * g[1][k]) + hi * g[2][k],
                };
            }
            y[k] = v;
        }
        for i in 0..st {
            s.svf[i] = [lo[i], bd[i]];
        }
        return;
    }
    if (3..=10).contains(&t) {
        for i in 0..=n as usize {
            let [b0, b1, b2, a1, a2] = c.biq[i];
            let [mut x1, mut x2, mut y1, mut y2] = s.st[i];
            for v in y.iter_mut() {
                let xv = *v as f64;
                let yv = xv * b0 + (((x1 * b1 - y2 * a2) + x2 * b2) - y1 * a1);
                *v = yv as f32;
                x2 = x1;
                x1 = xv;
                y2 = y1;
                y1 = yv;
            }
            s.st[i] = [x1, x2, y1, y2];
        }
        return;
    }
    if t == 11 {
        for i in 0..=n as usize {
            let g = c.mango[i][0] as f32;
            let fb = c.mango[i][1] as f32;
            let k4 = c.mango[i][2] as f32;
            let k58 = c.mango[i][3];
            let [mut s0, mut s2, mut s4, mut s6, mut s8] = s.mg[i];
            if k58 == 0.0 {
                for v in y.iter_mut() {
                    s0 = ((*v + s8 * fb) - s0) * g + s0;
                    s2 = (s0 - s2) * g + s2;
                    s4 = (s2 - s4) * g + s4;
                    let o6 = s6;
                    s6 = (s4 - s6) * g + s6;
                    s8 = s6 + o6;
                    *v = k4 * s8;
                }
            } else {
                let dr = k58 as f32;
                let sat = |v: f32| {
                    let a = v.abs();
                    let m = (3.0 + a) * a + 6.0;
                    (v * m) / (m * a + 12.0)
                };
                for v in y.iter_mut() {
                    let u = (*v + s8 * fb) * dr;
                    s0 = (sat(u) - sat(s0 * dr)) * g + s0;
                    s2 = (sat(s0 * dr) - sat(s2 * dr)) * g + s2;
                    s4 = (sat(s2 * dr) - sat(s4 * dr)) * g + s4;
                    let o6 = s6;
                    s6 = (sat(s4 * dr) - sat(o6 * dr)) * g + o6;
                    s8 = s6 + o6;
                    *v = k4 * s8;
                }
            }
            s.mg[i] = [s0, s2, s4, s6, s8];
        }
        return;
    }
    if t == 12 {
        let a = c.ph_a as f32;
        let dep = c.ph_dep as f32;
        let np = (2 * d.nph).min(32) as usize;
        let mut fbs = s.phfb;
        for v in y.iter_mut() {
            let mut x = fbs * dep + *v;
            for j in 0..np {
                let w = x * -a + s.ph[j];
                s.ph[j] = w * a + x;
                x = w;
            }
            *v = x;
            fbs = x;
        }
        s.phfb = fbs;
    }
}

/// One sub-block of a filter unit: x → out.
#[allow(clippy::too_many_arguments)]
fn filter_seg(d: &FiltDef, s: &mut FiltState, w: &mut FiltScratch, x: &[f32], cut: f64, res: f64, ga: [f64; 3], maxstep: f32, out: &mut [f32]) {
    let m = x.len();
    if d.n < 0 {
        out[..m].copy_from_slice(x);
        return;
    }
    let c = fd(fd(d.p[2] as f64 * 0.00390625) + cut);
    let r = fd(fd(d.p[3] as f64 * 0.00390625) + res);
    let mut gain_a = 0.0;
    if (8..=10).contains(&d.kind) {
        let x1 = ff(d.p[4] as f64 * ga[0]);
        let x2 = ff(x1 as f64 * 0.015625);
        let x3 = ff(8f64.powf(x2 as f64));
        gain_a = fd((x3 as f64 - 1.0) * 0.125 + 0.125);
    } else if d.kind == 11 {
        gain_a = fd(d.p[4] as f64 * 0.0078125 * ga[0]);
    }
    if !s.coefs_set || c != s.last_c || r != s.last_r || gain_a != s.last_gain {
        s.coefs = Coefs::default();
        filter_coefs(d, c, r, gain_a, &mut s.coefs);
        s.coefs_set = true;
        s.last_c = c;
        s.last_r = r;
        s.last_gain = gain_a;
    }
    let cf = s.coefs;
    let os = if d.os2 { 2 } else { 1 };
    let nn = m * os;
    let FiltScratch { y, ga: gbuf } = w;
    let y = &mut y[..nn];
    for k in 0..m {
        for j in 0..os {
            y[k * os + j] = x[k];
        }
    }
    let finish = |y: &[f32], out: &mut [f32]| {
        if d.os2 {
            for k in 0..m {
                out[k] = (y[2 * k] + y[2 * k + 1]) * 0.5;
            }
        } else {
            out[..m].copy_from_slice(&y[..m]);
        }
    };
    let plain_gains = || {
        let (mut gl, mut gb, mut gh) = (d.gl as f32, d.gb as f32, d.gh as f32);
        if d.kind == 0 && d.n > 0 {
            let pw = |v: f32| if v <= 0.0 { 0.0 } else { ff((v as f64).powf(d.qexp)) };
            gl = pw(gl);
            gb = pw(gb);
            gh = pw(gh);
        }
        (gl, gb, gh)
    };
    if d.kind > 2 {
        let (gl, gb, gh) = plain_gains();
        filter_run(d, s, &cf, y, gl, gb, gh, None);
        finish(y, out);
        return;
    }
    let mut use_ga = false;
    if d.kind == 0 {
        // Low / Band / High = unit gain × articulators 4 / 5 / 6, ramped over the sub-block
        let mut gt = [0f32; 3];
        let g0s = [d.gl, d.gb, d.gh];
        for j in 0..3 {
            let mut v = g0s[j] as f32 * ff(ga[j]);
            if d.n > 0 {
                v = if v <= 0.0 { 0.0 } else { ff((v as f64).powf(d.qexp)) };
            }
            gt[j] = v;
        }
        if !s.gprev_set {
            s.gprev_set = true;
            s.gprev = gt;
        }
        let mut anyramp = false;
        for j in 0..3 {
            let cur = s.gprev[j];
            let mut st = gt[j] - cur;
            let mut newp = cur;
            if st != 0.0 {
                newp = gt[j];
                st /= nn as f32;
                if (st as f64).abs() > maxstep as f64 {
                    st = maxstep.copysign(st);
                    newp = cur + st * nn as f32;
                    if newp.abs() < TINY {
                        newp = 0.0;
                        st = (-cur) / nn as f32;
                    }
                }
            }
            s.gprev[j] = newp;
            if st != 0.0 {
                anyramp = true;
            }
            let a = &mut gbuf[j][..nn];
            if j == 0 {
                lane_ramp(cur, st, nn, a);
            } else {
                let mut vv = cur;
                for q in a.iter_mut() {
                    *q = vv;
                    vv += st;
                }
            }
        }
        use_ga = anyramp || gt[0] != d.gl as f32 || gt[1] != d.gb as f32 || gt[2] != d.gh as f32;
    }
    let mut tgt = [0f64; 8];
    let mut nt = 0;
    if d.kind == 0 {
        for i in 0..=d.n as usize {
            tgt[nt] = cf.f[i];
            nt += 1;
        }
        tgt[nt] = cf.q0;
        nt += 1;
    } else {
        for i in 0..=d.n as usize {
            tgt[nt] = cf.lime[i][0];
            tgt[nt + 1] = cf.lime[i][1];
            nt += 2;
        }
    }
    if !s.prev_set {
        s.prev_set = true;
        s.prev[..nt].copy_from_slice(&tgt[..nt]);
    }
    let (mut start, mut steps) = ([0f64; 8], [0f64; 8]);
    let mut all_zero = true;
    for k in 0..nt {
        let cur = s.prev[k];
        start[k] = cur;
        let mut st = fd(tgt[k]) - cur;
        if st != 0.0 {
            s.prev[k] = tgt[k];
            st = fd(st / nn as f64);
            if st.abs() > maxstep as f64 {
                st = copysign(maxstep as f64, st);
                s.prev[k] = fd(cur + st * nn as f64);
            }
        }
        steps[k] = st;
        if st != 0.0 {
            all_zero = false;
        }
    }
    let gaopt = if use_ga { Some(&*gbuf) } else { None };
    if d.kind == 0 && all_zero {
        let (gl, gb, gh) = plain_gains();
        filter_run(d, s, &cf, y, gl, gb, gh, gaopt);
        finish(y, out);
        return;
    }
    // ramped kernels
    if d.kind == 0 {
        let (gl, gb, gh) = plain_gains();
        for i in 0..=d.n as usize {
            let mut f = start[i] as f32;
            let df = steps[i] as f32;
            let mut q = if i == 0 { start[nt - 1] as f32 } else { 1.0 };
            let dq = if i == 0 { steps[nt - 1] as f32 } else { 0.0 };
            let [mut lo, mut bd] = s.svf[i];
            for k in 0..nn {
                lo = bd * f + lo;
                let hi = y[k] - (bd * q + lo);
                bd = hi * f + bd;
                y[k] = match gaopt {
                    None => (lo * gl + bd * gb) + hi * gh,
                    Some(g) => (lo * g[0][k] + bd * g[1][k]) + hi * g[2][k],
                };
                q += dq;
                f += df;
            }
            s.svf[i] = [lo, bd];
        }
    } else {
        let lp = d.kind == 1;
        for i in 0..=d.n as usize {
            let (mut a, mut b) = (start[2 * i], start[2 * i + 1]);
            let (da, db) = (fd(steps[2 * i]), fd(steps[2 * i + 1]));
            let (mut yy, mut v) = (s.st[i][0], s.st[i][1]);
            for k in 0..nn {
                let xv = y[k] as f64;
                v += (xv - yy) * a;
                yy += v;
                v *= b;
                y[k] = if lp { yy as f32 } else { (xv - yy) as f32 };
                a += da;
                b += db;
            }
            s.st[i][0] = yy;
            s.st[i][1] = v;
        }
    }
    finish(y, out);
}

/// The filter waveshaper (nearest point, or linear between points when `interp`).
fn waveshape(x: &[f32], tab: &[f64], n: i32, uni: bool, pre: f32, interp: bool, sh: &mut [f32]) {
    let top = n as usize + 1;
    if uni {
        let a = ff(pre as f64 * n as f64 * 0.5);
        let b = ff(n as f64 * 0.5);
        for (k, &xv) in x.iter().enumerate() {
            let v = xv * a + b;
            if !interp {
                let idx = rne(v as f64).clamp(0.0, n as f64) as usize;
                sh[k] = ff(tab[idx] * 3.0517578125e-05);
                continue;
            }
            let f = (v as f64).clamp(0.0, n as f64);
            let i = f as usize;
            let fr = f - i as f64;
            sh[k] = ff((tab[i] + (tab[(i + 1).min(top)] - tab[i]) * fr) * 3.0517578125e-05);
        }
        return;
    }
    let pn = n as f32;
    for (k, &xv) in x.iter().enumerate() {
        let f = xv * pre * pn;
        let v = if interp {
            let af = (f as f64).abs().min(n as f64);
            let i = af as usize;
            let fr = af - i as f64;
            let v = tab[i] + (tab[(i + 1).min(top)] - tab[i]) * fr;
            if f < 0.0 {
                -v
            } else {
                v
            }
        } else {
            let r = rne(f as f64);
            let a = r.abs().min(n as f64) as usize;
            if r >= 0.0 {
                tab[a]
            } else {
                -tab[a]
            }
        };
        sh[k] = ff(v * 3.0517578125e-05);
    }
}

// ---------------------------------------------------------------------------------------------
// post-voice chain: stereo blocks of doubles

fn flush32(v: f64) -> f64 {
    let v = v as f32 as f64;
    if v.abs() < 5.960464477539063e-08 {
        0.0
    } else {
        v
    }
}

/// 2:1 polyphase IIR half-band decimator.
#[derive(Clone, Copy, Default)]
struct Decim2 {
    ya: [[f64; 3]; 2],
    yb: [[f64; 3]; 2],
    xa: [[f64; 3]; 2],
    xb: [[f64; 3]; 2],
}

impl Decim2 {
    const A: [f64; 3] = [0.1473771136010466, 0.48246854276970014, 0.8830050257693731];
    const B: [f64; 3] = [0.039151597734460045, 0.3026468483284934, 0.6746159185469639];

    fn process(&mut self, l: &mut [f64], r: &mut [f64], n2: usize) {
        self.process_ch(0, l, n2);
        self.process_ch(1, r, n2);
    }

    fn process_ch(&mut self, c: usize, x: &mut [f64], n2: usize) {
        let n = n2 / 2;
        let zero_state = self.ya[c].iter().chain(&self.yb[c]).chain(&self.xa[c]).chain(&self.xb[c]).all(|&v| v == 0.0);
        if zero_state && x[..n2].iter().all(|&v| v == 0.0) {
            x[..n].fill(0.0);
            return;
        }
        let [mut a0, mut a1, mut a2] = self.ya[c];
        let [mut b0, mut b1, mut b2] = self.yb[c];
        let [mut xa0, mut xa1, mut xa2] = self.xa[c];
        let [mut xb0, mut xb1, mut xb2] = self.xb[c];
        let (ca, cb) = (Self::A, Self::B);
        for i in 0..n {
            let mut a = x[2 * i] as f32 as f64;
            let mut b = x[2 * i + 1] as f32 as f64;
            let mut na = xa0 + (a - a0) * ca[0];
            xa0 = a;
            a0 = na;
            a = na;
            let mut nb = xb0 + (b - b0) * cb[0];
            xb0 = b;
            b0 = nb;
            b = nb;
            na = xa1 + (a - a1) * ca[1];
            xa1 = a;
            a1 = na;
            a = na;
            nb = xb1 + (b - b1) * cb[1];
            xb1 = b;
            b1 = nb;
            b = nb;
            na = xa2 + (a - a2) * ca[2];
            xa2 = a;
            a2 = na;
            a = na;
            nb = xb2 + (b - b2) * cb[2];
            xb2 = b;
            b2 = nb;
            b = nb;
            x[i] = ((b + a) * 0.5) as f32 as f64;
        }
        self.ya[c] = [flush32(a0), flush32(a1), flush32(a2)];
        self.yb[c] = [flush32(b0), flush32(b1), flush32(b2)];
        self.xa[c] = [xa0, xa1, xa2];
        self.xb[c] = [xb0, xb1, xb2];
    }
}

/// Block-linear parameter ramp with a slope limit.
#[derive(Clone, Copy, Default)]
struct Ramp {
    cur: f64,
    maxslope: f64,
}

impl Ramp {
    fn block(&mut self, target: f64, n: usize) -> (f64, f64) {
        let start = self.cur;
        let mut slope = (target - start) / n as f64;
        if slope != 0.0 {
            if slope.abs() > self.maxslope {
                slope = copysign(self.maxslope, slope);
            }
            self.cur = start + slope * n as f64;
            if slope != 0.0 && (target - start).abs() / n as f64 <= self.maxslope {
                self.cur = target;
            }
        }
        (start, slope)
    }
}

fn gcurve(x: f64) -> f64 {
    if x == 1.0 {
        1.0
    } else {
        (11f64.powf(x) - 1.0) / 10.0
    }
}

/// Longest delay line any effect may allocate, in seconds.
const MAX_FX_SECS: f64 = 20.0;
/// Most chorus voices (per side).
const MAX_CHORUS_VOICES: i32 = 64;

#[derive(Clone, Copy, Default)]
struct DelayRec {
    fb: i32,
    time: i32,
    off: i32,
    vol: i32,
    mode: i32,
    tempo: i32,
    serial: i32,
    on: i32,
}

#[derive(Default)]
struct Delay {
    mode: i32,
    d: usize,
    ol: usize,
    or: usize,
    size: usize,
    rpos: usize,
    zero_run: i64,
    fb: f64,
    gain: f64,
    to_fx: bool,
    bl: Vec<f64>,
    br: Vec<f64>,
    ramp: Ramp,
}

impl Delay {
    fn build(rec: &DelayRec, fxrate: f64, block: usize, bpm: f64, start_on_target: bool) -> Self {
        let d = if rec.tempo != 0 { rnd(rec.time as f64 * fxrate * 0.3125 / bpm) } else { rnd(rec.time as f64 * fxrate / 384.0) };
        // (saved states come from project files: keep the lines to MAX_FX_SECS)
        let max = (fxrate * MAX_FX_SECS) as i64;
        let d = d.clamp(1, max) as usize;
        let a = (1001f64.powf(rec.off.abs().min(512) as f64 / 512.0) - 1.0) * 50.0;
        let o = rnd(a * fxrate / 100000.0).clamp(0, max) as usize;
        let fb = rec.fb as f64 / 128.0;
        let v = rec.vol as f64 / 128.0;
        let gain = if v != 0.0 { copysign(gcurve(v.abs()), v) } else { 0.0 };
        let size = block + o + d;
        Self {
            mode: rec.mode,
            d,
            ol: if rec.off < 0 { o } else { 0 },
            or: if rec.off > 0 { o } else { 0 },
            size,
            rpos: 0,
            zero_run: 1 << 30,
            fb,
            gain,
            to_fx: false,
            bl: vec![0.0; size],
            br: vec![0.0; size],
            // a fresh unit's feedback ramp starts from 0.5
            ramp: Ramp { cur: if start_on_target { fb } else { 0.5 }, maxslope: 0.001 * 44100.0 / fxrate },
        }
    }

    fn write(&mut self, xl: &[f64], xr: &[f64], n: usize) {
        let w = (self.rpos + self.d) % self.size;
        for i in 0..n {
            if xl[i] != 0.0 || xr[i] != 0.0 {
                self.zero_run = 0;
            }
            self.bl[(w + self.ol + i) % self.size] += xl[i];
            self.br[(w + self.or + i) % self.size] += xr[i];
        }
    }

    fn process(&mut self, n: usize, ol: &mut [f64], or: &mut [f64]) {
        let (s0, slope) = self.ramp.block(self.fb, n);
        if self.zero_run >= self.size as i64 {
            self.rpos = (self.rpos + n) % self.size;
            return;
        }
        let mut r = self.rpos;
        for i in 0..n {
            let f = s0 + slope * i as f64;
            let (a, b) = (self.bl[r], self.br[r]);
            self.zero_run = if a == 0.0 && b == 0.0 { self.zero_run + 1 } else { 0 };
            self.bl[r] = 0.0;
            self.br[r] = 0.0;
            let w = (r + self.d) % self.size;
            let (yl, yr, fl, fr) = match self.mode {
                0 => (a, b, a, b),
                1 => (b, a, a, b),
                _ => (b, a, b, a),
            };
            self.bl[w] += fl * f;
            self.br[w] += fr * f;
            ol[i] += yl * self.gain;
            or[i] += yr * self.gain;
            r = (r + 1) % self.size;
        }
        self.rpos = r;
    }
}

#[derive(Clone, Copy, Default)]
struct Tap {
    ch: i32,
    gl: f32,
    gr: f32,
    phase: U32,
    inc: U32,
    p3: f32,
    p8: f32,
    p9: f32,
    p10: f32,
}

/// The effects unit (chorus).
#[derive(Default)]
struct Chorus {
    taps: Vec<Tap>,
    maxdelay: i32,
    hl: Vec<f64>,
    hr: Vec<f64>,
    mask: i64,
    wpos: i64,
    zero_run: i64,
}

impl Chorus {
    const TABLE: [f64; 20] = [0.967, 1.039, 1.021, 0.1013, 0.977, 1.033, 0.997, 0.971, 1.061, 0.947, 1.031, 0.1009, 1.063, 0.953, 0.991, 1.049, 0.983, 1.051, 1.019, 1.069];

    fn build(p: &[i32; 7], fxrate: f64, max_block: usize) -> Self {
        // (saved states come from project files: keep every value in its knob's range, so
        // nothing below turns infinite or sizes a huge buffer)
        let mut p = *p;
        p[1] = p[1].clamp(0, 1024);
        p[2] = p[2].clamp(0, 1024);
        for v in &mut p[3..] {
            *v = (*v).clamp(-128, 128);
        }
        let n = p[0].clamp(1, MAX_CHORUS_VOICES);
        let depth = ff(p[1] as f64 * 0.0009765625);
        let speed = ff(p[2] as f64 * 0.0009765625);
        let dly = ff(p[3] as f64 / 128.0);
        let spread = ff(p[4] as f64 / 128.0);
        let cross = ff(p[5] as f64 / 128.0);
        let vol = ff(p[6] as f64 / 128.0);
        let a = ff((11f64.powf(depth as f64) - 1.0) * (1092.5 / 10.0));
        let b = (2147483648.0 / (fd(101f64.powf((1.0f32 - speed) as f64) - 1.0) * 75000.0 + 50000.0)) * 500.0;
        let cc = ff((11f64.powf(dly as f64) - 1.0) * (4410.0 / 10.0));
        let s = ff(1001f64.powf(spread as f64) - 1.0) / 1000.0f32;
        let mix = |x: f64, y: f64| x * s as f64 + y * (1.0 - s as f64);
        let fsr = ff(44100.0 / fxrate);
        let mut taps = Vec::with_capacity(2 * n as usize);
        let (mut sumabs, mut mx) = (0f32, 0f32);
        for i in 0..2 * n {
            let mut t = Tap::default();
            let (f, mut ph): (f32, U32) = if i < n { (i as f32, 0) } else { ((2 * n - 1 - i) as f32, 0x8000_0000) };
            t.ch = i32::from(i >= n);
            let w = 1.0f32 - f / n as f32;
            let r = ff(Self::TABLE[(i % 20) as usize]);
            let dv = ff(mix((r * r) as f64, 1.0));
            let (mut gl, mut gr) = (1.0f32, cross * w);
            if t.ch != 0 {
                std::mem::swap(&mut gl, &mut gr);
            }
            sumabs = ff(sumabs as f64 + (gl as f64).abs() + (gr as f64).abs());
            let mut p0 = a * w + 10.0;
            let d11 = mix(b * dv as f64 / p0 as f64, b / (a + 10.0) as f64);
            let mut p3 = ff(mix(((cc * w) * dv) as f64, cc as f64));
            ph = ph.wrapping_add(((rnd((ff(((w * s) * 2147483648.0f32) as f64) / 256.0f32) as f64) as u64) << 8) as U32);
            t.inc = rnd(d11 * fsr as f64) as u64 as U32;
            p0 /= fsr;
            let mut t3 = p3 / fsr;
            if !(t3 > 8.0) {
                t3 = 8.0;
            }
            p3 = p0 + t3;
            if p3 + p0 > mx {
                mx = p3 + p0;
            }
            let q = ((p0 * 4.0) as f64).sqrt();
            t.gl = gl;
            t.gr = gr;
            t.phase = ph;
            t.p3 = p3;
            t.p8 = ff(q / 2147483648.0);
            t.p9 = ff(q);
            t.p10 = ff(q / 2.0);
            taps.push(t);
        }
        let norm = (1.0f32 - ff((ff(1001f64.powf((1.0f32 - 1.0f32 / sumabs) as f64) - 1.0) / 1000.0f32) as f64)) * vol;
        for t in taps.iter_mut() {
            t.gl *= norm;
            t.gr *= norm;
        }
        let mx = if mx.is_finite() { (mx as f64).clamp(0.0, fxrate * MAX_FX_SECS) } else { 0.0 };
        let maxdelay = rnd(mx) as i32 + 8;
        let mut size = 1usize;
        while size < maxdelay as usize + 8 + max_block {
            size <<= 1;
        }
        Self { taps, maxdelay, hl: vec![0.0; size], hr: vec![0.0; size], mask: size as i64 - 1, wpos: 0, zero_run: 1 << 30 }
    }

    fn process(&mut self, xl: &[f64], xr: &[f64], n: usize, yl: &mut [f64], yr: &mut [f64]) {
        let mask = self.mask;
        for i in 0..n {
            self.hl[((self.wpos + i as i64) & mask) as usize] = xl[i];
            self.hr[((self.wpos + i as i64) & mask) as usize] = xr[i];
            self.zero_run = if xl[i] == 0.0 && xr[i] == 0.0 { self.zero_run + 1 } else { 0 };
        }
        if self.zero_run >= n as i64 + self.maxdelay as i64 + 2 {
            self.advance(n);
            self.wpos = (self.wpos + n as i64) & mask;
            return;
        }
        for t in self.taps.iter_mut() {
            let mut ph = t.phase;
            let h = if t.ch != 0 { &self.hr } else { &self.hl };
            for i in 0..n {
                let sp = ph as i32;
                let mut v = ff(((sp as f32 * t.p8) as f64).abs() - t.p10 as f64);
                v = ff(v as f64 * (t.p9 as f64 - (v as f64).abs()) + t.p3 as f64);
                ph = ph.wrapping_add(t.inc);
                let k = v as i32;
                let base = self.wpos + i as i64 - k as i64;
                let a = h[(base & mask) as usize];
                let b = h[((base - 1) & mask) as usize];
                let smp = ff(a) + (v - k as f32) * ff(b - a);
                yl[i] += (smp * t.gl) as f64;
                yr[i] += (smp * t.gr) as f64;
            }
            t.phase = ph;
        }
        self.wpos = (self.wpos + n as i64) & mask;
    }

    fn advance(&mut self, n: usize) {
        for t in self.taps.iter_mut() {
            t.phase = t.phase.wrapping_add((t.inc as u64).wrapping_mul(n as u64) as U32);
        }
    }
}

/// 3-band EQ band.
#[derive(Clone, Copy, Default)]
struct EqBand {
    c: [f64; 5],
    st: [f64; 8],
    active: i64,
}

impl EqBand {
    fn build(&mut self, b: &[i32; 4], fxrate: f64) {
        let (level, freq, width, typ) = (b[0], b[1], b[2], b[3]);
        let kind = typ + 6;
        let gain_db = (level as f32 * ff(0.01)) as f64;
        let fr = fd(freq as f64 * 1.52587890625e-05);
        let mut hz = fd(fd(101f64.powf(fr) - 1.0) * 159.9 + 10.0);
        let w = fd(width as f64 * 1.52587890625e-05);
        let nyq = fd(fxrate * 0.4999);
        if hz > nyq {
            hz = nyq;
        }
        let om = hz * (6.283185307179586 / fxrate);
        let (sn, cs) = (om.sin(), om.cos());
        let a = 10f64.powf(fd(gain_db) * 0.025);
        let (b0, b1, b2, a1, a2);
        if kind == 7 {
            let q = fd(1001f64.powf(w) - 1.0);
            let al = sn / ((q * 0.0999 + 0.1) * 2.0);
            let d = 1.0 / (al / a + 1.0);
            a1 = d * cs * -2.0;
            a2 = d * (1.0 - al / a);
            b1 = a1;
            b0 = d * (al * a + 1.0);
            b2 = d * (1.0 - al * a);
        } else {
            let beta = ((a * a + 1.0) / (w * 1.9 + 0.1) - (a - 1.0) * (a - 1.0)).sqrt() * sn;
            let t = (a - 1.0) * cs;
            if kind == 6 {
                let d = 1.0 / (a + 1.0 + t + beta);
                a1 = d * ((a - 1.0) + (a + 1.0) * cs) * -2.0;
                a2 = d * ((a + 1.0 + t) - beta);
                b1 = d * a * 2.0 * ((a - 1.0) - (a + 1.0) * cs);
                b0 = d * a * ((a + 1.0 - t) + beta);
                b2 = d * a * ((a + 1.0 - t) - beta);
            } else {
                let d = 1.0 / ((a + 1.0 - t) + beta);
                a1 = d * ((a - 1.0) - (a + 1.0) * cs) * 2.0;
                a2 = d * ((a + 1.0 - t) - beta);
                b1 = d * a * -2.0 * ((a - 1.0) + (a + 1.0) * cs);
                b0 = d * a * (a + 1.0 + t + beta);
                b2 = d * a * ((a + 1.0 + t) - beta);
            }
        }
        self.c = [b0, b1, b2, a1, a2];
        self.active = if level != 0 { -1 } else { fxrate as i64 / 5 };
        self.st = [0.0; 8];
    }

    fn process(&mut self, l: &mut [f64], r: &mut [f64], n: usize) {
        if self.active == 0 {
            return;
        }
        let [b0, b1, b2, a1, a2] = self.c;
        for (k, x) in [l, r].into_iter().enumerate() {
            let (mut x1, mut x2, mut y1, mut y2) = (self.st[k], self.st[2 + k], self.st[4 + k], self.st[6 + k]);
            for v in x.iter_mut().take(n) {
                let xi = *v as f32 as f64;
                let yi = xi * b0 + ((x1 * b1 - y2 * a2) + x2 * b2) - y1 * a1;
                *v = yi as f32 as f64;
                x2 = x1;
                x1 = xi;
                y2 = y1;
                y1 = yi;
            }
            self.st[k] = x1;
            self.st[2 + k] = x2;
            self.st[4 + k] = y1;
            self.st[6 + k] = y2;
        }
        for v in self.st.iter_mut() {
            *v = flush32(*v);
        }
        if self.active > 0 {
            self.active -= n as i64;
            if self.active < 1 {
                self.active = 0;
                self.st = [0.0; 8];
            }
        }
    }
}

/// The plate reverb.
#[derive(Default)]
struct Reverb {
    wet: f64,
    c_lc: f64,
    c_hc: f64,
    c_damp: f64,
    c_in: f64,
    c_ap1: f64,
    c_ap2: f64,
    g: f64,
    c48: f64,
    c44: f64,
    l: [usize; 12],
    tl: [usize; 7],
    tr: [usize; 7],
    buf: [Vec<f64>; 12],
    pos: [usize; 12],
    pre: Vec<f64>,
    pp: usize,
    s: [f64; 9],
    quiet_in: i64,
    last_peak: f64,
    bypassed: bool,
    rate: i64,
}

impl Reverb {
    const LINES: [i64; 12] = [142, 107, 379, 277, 672, 4453, 1800, 3720, 908, 4217, 2656, 3163];
    const TAPS_L: [i64; 7] = [266, 2974, 1913, 2496, 1690, 187, 1566];
    const TAPS_R: [i64; 7] = [353, 3627, 1728, 3173, 1811, 335, 621];
    const COLOUR: [f64; 5] = [0.2, 0.6, 1.0, 1.5, 3.0];

    fn muldiv(a: i64, b: i64, c: i64) -> i64 {
        let q = a * b;
        if q >= 0 {
            q / c
        } else {
            -((-q) / c)
        }
    }

    fn build(rv: &[i32; 9], tempo: i32, fxrate: f64, bpm: f64) -> Self {
        let [lc_i, hc_i, pre_i, room, dif, dec, damp_i, col, wet_i] = *rv;
        let rate = fxrate as i64;
        let mut r = Reverb { rate, ..Default::default() };
        let lc = if lc_i == 19 { 0.0 } else { lc_i as f64 };
        let hc = if hc_i == 221 { 0.0 } else { hc_i as f64 };
        let damp = if damp_i == 221 { 0.0 } else { damp_i as f64 };
        // (saved states come from project files: bound the room and pre-delay sizes)
        let room = room.clamp(0, 1000);
        let pre_s = if tempo != 0 { rnd(pre_i as f64 * rate as f64 * 0.3125 / bpm) } else { rnd(pre_i as f64 * rate as f64 / 384.0) };
        let pre_s = pre_s.clamp(0, (fxrate * MAX_FX_SECS) as i64);
        let decay = fd(dec as f64 * rate as f64 / 10.0);
        r.wet = fd(wet_i as f64 * 0.00390625);
        let f17 = fd(1.0 / rate as f64);
        let half = fd(rate as f64 * 0.5);
        if lc == 0.0 {
            r.c_lc = 0.0;
        } else {
            let t = fd((lc.min(half) * PI * f17).tan());
            r.c_lc = fd((t - 1.0) / (t + 1.0));
        }
        let lp = |v: f64| {
            if v == 0.0 {
                return 1.0;
            }
            let x = fd(2.0 - (v.min(half) * 628.3185307179587 * f17).cos());
            fd(1.0 - (x - (x * x - 1.0).sqrt()))
        };
        r.c_hc = lp(hc);
        r.c_damp = lp(damp);
        let sc = Self::muldiv(rate, room as i64 + 15, 115);
        for i in 0..12 {
            r.l[i] = Self::muldiv(Self::LINES[i], sc, 20000).max(1) as usize;
        }
        for i in 0..7 {
            r.tl[i] = Self::muldiv(Self::TAPS_L[i], sc, 20000).max(0) as usize;
            r.tr[i] = Self::muldiv(Self::TAPS_R[i], sc, 20000).max(0) as usize;
        }
        let dv = fd(dif as f64 * 0.01);
        let f13 = fd(f17 * 0.5);
        if dv != 0.0 {
            let l = r.l;
            let e = |a: usize, b: usize, k: f64| fd((0.001f64.ln() * fd((a + b) as f64 * f13) / (dv * k)).exp());
            r.c_in = e(l[0], l[1], 0.07);
            r.c_ap1 = e(l[4], l[8], 0.35);
            r.c_ap2 = e(l[6], l[10], 0.51);
        }
        let ssum = (r.l[5] + r.l[7] + r.l[9] + r.l[11]) as f64;
        let ln001 = 0.001f64.ln();
        r.g = fd((ln001 * ssum / decay).exp().powf(0.25));
        let fc = if (0..=4).contains(&col) { Self::COLOUR[col as usize] } else { 1.0 };
        let mut r2 = fd(fd((ln001 * ssum / fd(decay * fc)).exp().powf(0.25)) / r.g);
        r.c48 = fd((r2 - 1.0) * 0.5);
        if r2 > 1.0 {
            r2 = 1.0;
        }
        let t = fd((500.0 * PI * f17).tan());
        r.c44 = fd((t - r2) / (t + r2));
        for i in 0..12 {
            r.buf[i] = vec![0.0; r.l[i]];
        }
        r.pre = vec![0.0; pre_s.max(1) as usize];
        // taps must stay inside their lines
        for i in 0..7 {
            r.tl[i] = r.tl[i].min(r.l[[9, 9, 10, 11, 5, 6, 7][i]] - 1);
            r.tr[i] = r.tr[i].min(r.l[[5, 5, 6, 7, 9, 10, 11][i]] - 1);
        }
        r
    }

    fn clear(&mut self) {
        for b in self.buf.iter_mut() {
            b.fill(0.0);
        }
        self.pre.fill(0.0);
        self.s = [0.0; 9];
    }

    fn ap(&mut self, i: usize, v: f64, c: f64) -> f64 {
        let p = self.pos[i];
        let w = self.buf[i][p] - c * v;
        self.buf[i][p] = c * w + v;
        self.pos[i] = if p > 0 { p - 1 } else { self.l[i] - 1 };
        w
    }
    fn dl(&mut self, i: usize, v: f64) -> f64 {
        let p = self.pos[i];
        let r = self.buf[i][p];
        self.buf[i][p] = v;
        self.pos[i] = if p > 0 { p - 1 } else { self.l[i] - 1 };
        r
    }
    fn tap(&self, i: usize, off: usize) -> f64 {
        let k = off + self.pos[i];
        self.buf[i][if k >= self.l[i] { k - self.l[i] } else { k }]
    }

    /// Adds wet·output to (ol, or).
    fn process(&mut self, xl: &[f64], xr: &[f64], n: usize, ol: &mut [f64], or: &mut [f64]) {
        let in_zero = (0..n).all(|s| xl[s] + xr[s] == 0.0);
        self.quiet_in = if in_zero { self.quiet_in + n as i64 } else { 0 };
        if !in_zero {
            self.bypassed = false;
        } else if !self.bypassed && self.quiet_in > 2 * self.rate && self.last_peak < 1e-9 {
            self.bypassed = true;
            self.clear();
        }
        if self.bypassed {
            return;
        }
        let mut peak = 0.0f64;
        let g = self.g;
        let t1 = 1.0 - g;
        let (w74, w6c, w78, w68, w70) = (t1 * 0.6 + g, t1 * 0.25 + g, t1 * 0.7 + g, t1 * 0.2 + g, t1 * 0.5 + g);
        let plen = self.pre.len();
        let [mut s10, mut s14, mut s18, mut s3c, mut s40, mut s4c, mut s50, mut s54, mut s58] = self.s;
        for s in 0..n {
            let x = xl[s] + xr[s];
            let mut a = ((x + 1e-30) - s10) * self.c_hc + s10;
            s10 = a;
            let h = (a - s14) * self.c_lc + s18;
            s18 = a;
            s14 = h;
            if self.c_lc != 0.0 {
                a = (a - h) * 0.5 + 1e-30;
            }
            for i in 0..4 {
                a = self.ap(i, a, self.c_in);
            }
            let z = self.pre[self.pp];
            self.pre[self.pp] = a;
            self.pp = if self.pp > 0 { self.pp - 1 } else { plen - 1 };
            // half 1
            let mut u = self.buf[11][self.pos[11]] * g;
            let mut f = (u - s50) * self.c44 + s4c;
            s4c = u;
            s50 = f;
            let mut v = (((f + u) * self.c48 + u + z) - s3c) * self.c_damp + s3c;
            s3c = v;
            let mut w = self.ap(4, v, self.c_ap1);
            let mut rr = self.dl(5, w) * g;
            let mut w2 = self.ap(6, rr, self.c_ap2);
            {
                let p = self.pos[7];
                self.buf[7][p] = w2;
                self.pos[7] = if p > 0 { p - 1 } else { self.l[7] - 1 };
            }
            // half 2
            u = self.buf[7][self.pos[7]] * g;
            f = (u - s58) * self.c44 + s54;
            s54 = u;
            s58 = f;
            v = (((f + u) * self.c48 + u + z) - s40) * self.c_damp + s40;
            s40 = v;
            w = self.ap(8, v, self.c_ap1);
            rr = self.dl(9, w) * g;
            w2 = self.ap(10, rr, self.c_ap2);
            {
                let p = self.pos[11];
                self.buf[11][p] = w2;
                self.pos[11] = if p > 0 { p - 1 } else { self.l[11] - 1 };
            }
            let (tl, tr) = (self.tl, self.tr);
            let out_l = (((self.tap(9, tl[0]) - w6c * self.tap(9, tl[1])) - w78 * self.tap(10, tl[2])) - w68 * self.tap(11, tl[3])) + w74 * self.tap(5, tl[4]) + self.tap(6, tl[5]) + w70 * self.tap(7, tl[6]);
            let out_r = ((((w6c * self.tap(5, tr[1]) + self.tap(5, tr[0])) - w78 * self.tap(6, tr[2])) - w68 * self.tap(7, tr[3])) - w74 * self.tap(9, tr[4])) + self.tap(10, tr[5]) + w70 * self.tap(11, tr[6]);
            ol[s] += out_l * self.wet;
            or[s] += out_r * self.wet;
            peak = peak.max((out_l * self.wet).abs() + (out_r * self.wet).abs());
        }
        self.s = [s10, s14, s18, s3c, s40, s4c, s50, s54, s58];
        self.last_peak = peak;
    }
}

#[derive(Clone, Copy, Default)]
struct DcBlock {
    a: f64,
    b: f64,
    st: [f64; 4],
}

impl DcBlock {
    fn build(fs: f64) -> Self {
        Self { a: fd(1.0070234999999998 / fs), b: fd(0.96), st: [0.0; 4] }
    }
    fn process(&mut self, l: &mut [f64], r: &mut [f64], n: usize) {
        for (c, x) in [l, r].into_iter().enumerate() {
            let (mut s, mut v) = (self.st[2 * c], self.st[2 * c + 1]);
            for y in x.iter_mut().take(n) {
                let xi = *y as f32 as f64;
                v += (xi - s) * self.a;
                s += v;
                v *= self.b;
                *y = (xi - s) as f32 as f64;
            }
            self.st[2 * c] = s;
            self.st[2 * c + 1] = v;
        }
    }
}

/// The post-voice part of a block: M/F at fs·2^order → FX at fs·2^min(order,2) → fs.
#[derive(Default)]
struct Post {
    order: usize,
    fo: usize,
    dec_m: Vec<Decim2>,
    dec_f: Vec<Decim2>,
    has_chorus: bool,
    chorus_to_fx: bool,
    has_reverb: bool,
    has_eq: bool,
    eqmode: i32,
    chorus: Chorus,
    delays: Vec<Delay>,
    reverb: Reverb,
    eq: [EqBand; 3],
    dc_on: bool,
    dc: DcBlock,
    tl: Vec<f64>,
    tr: Vec<f64>,
}

impl Post {
    fn build(s: &StateRaw, fs: f64, ord: usize, max_block: usize, bpm: f64) -> Self {
        let mut p = Post { order: ord, fo: ord.min(2), ..Default::default() };
        let fxrate = fs * (1 << p.fo) as f64;
        let fx_block = max_block * (1 << p.fo);
        p.dec_m = vec![Decim2::default(); ord];
        p.dec_f = vec![Decim2::default(); ord];
        let mut ch = [0i32; 7];
        for (i, c) in ch.iter_mut().enumerate() {
            *c = s.mget(181 + i as i32);
        }
        p.has_chorus = ch[0] >= 1;
        if p.has_chorus {
            p.chorus = Chorus::build(&ch, fxrate, fx_block);
        }
        let mut recs = [DelayRec::default(); 3];
        let mut last_on = -1;
        for k in 0..3 {
            let d = &s.delay[k];
            if d.len() < 23 {
                continue;
            }
            let v = |i: usize| i32::from_le_bytes([d[4 * i], d[4 * i + 1], d[4 * i + 2], d[4 * i + 3]]);
            recs[k] = DelayRec { fb: v(0), time: v(1), off: v(2), vol: v(3), mode: v(4), tempo: d[20] as i32, serial: d[21] as i32, on: d[22] as i32 };
            if recs[k].on != 0 {
                last_on = k as i32;
            }
        }
        p.has_reverb = s.rev.len() >= 37 && s.rev[36] != 0;
        let lim = if p.has_reverb { 3 } else { last_on };
        for k in 0..3 {
            if recs[k].on != 0 {
                // (FL's live playback: a fresh unit's feedback ramp starts from 0.5)
                let mut d = Delay::build(&recs[k], fxrate, fx_block, bpm, false);
                d.to_fx = recs[k].serial != 0 && (k as i32) < lim;
                p.delays.push(d);
            }
        }
        let send_track = s.mget(189);
        p.chorus_to_fx = last_on >= 0 || p.has_reverb || send_track != -1;
        if p.has_reverb {
            let mut rv = [0i32; 9];
            for (i, x) in rv.iter_mut().enumerate() {
                *x = i32::from_le_bytes([s.rev[4 * i], s.rev[4 * i + 1], s.rev[4 * i + 2], s.rev[4 * i + 3]]);
            }
            p.reverb = Reverb::build(&rv, if s.rev.len() > 37 { s.rev[37] as i32 } else { 0 }, fxrate, bpm);
        }
        p.eqmode = s.eqmode;
        p.has_eq = p.eqmode != 0;
        if p.has_eq {
            for k in 0..3.min(s.eq.len()) {
                p.eq[k].build(&s.eq[k], fxrate);
            }
        }
        p.dc_on = s.b4f5 != 0;
        p.dc = DcBlock::build(fs);
        p.tl = vec![0.0; fx_block];
        p.tr = vec![0.0; fx_block];
        p
    }

    fn chorus_ring(&self) -> i32 {
        if self.has_chorus {
            self.chorus.maxdelay
        } else {
            0
        }
    }

    fn eq_process(&mut self, l: &mut [f64], r: &mut [f64], n: usize) {
        for b in self.eq.iter_mut() {
            b.process(l, r, n);
        }
    }

    /// M, F: n·2^order samples (modified in place); output: the first n samples of M.
    fn process(&mut self, ml: &mut [f64], mr: &mut [f64], fl: &mut [f64], fr: &mut [f64], nv: usize, active: bool) {
        let mut len = nv;
        let mut k = self.order;
        while k > self.fo {
            k -= 1;
            self.dec_m[k].process(ml, mr, len);
            self.dec_f[k].process(fl, fr, len);
            len /= 2;
        }
        if self.has_eq && self.eqmode >= 2 {
            if self.eqmode == 3 {
                self.eq_process(fl, fr, len);
            } else {
                self.eq_process(ml, mr, len);
            }
        }
        if self.has_chorus {
            if active {
                self.tl[..len].fill(0.0);
                self.tr[..len].fill(0.0);
                self.chorus.process(fl, fr, len, &mut self.tl, &mut self.tr);
                for i in 0..len {
                    ml[i] += self.tl[i];
                    mr[i] += self.tr[i];
                }
                if self.chorus_to_fx {
                    for i in 0..len {
                        fl[i] += self.tl[i];
                        fr[i] += self.tr[i];
                    }
                }
            } else {
                self.chorus.advance(len);
            }
        }
        for d in self.delays.iter_mut() {
            if active {
                d.write(fl, fr, len);
            }
            if d.to_fx {
                d.process(len, fl, fr);
            } else {
                d.process(len, ml, mr);
            }
        }
        if self.has_reverb {
            self.reverb.process(fl, fr, len, ml, mr);
        }
        if self.has_eq && self.eqmode == 1 {
            self.eq_process(ml, mr, len);
        }
        let mut k = self.fo;
        while k > 0 {
            k -= 1;
            self.dec_m[k].process(ml, mr, len);
            len /= 2;
        }
        if self.dc_on {
            self.dc.process(ml, mr, len);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// voices

/// Output gains of an operator or filter unit (main bus and FX bus), with their ramps.
#[derive(Clone, Copy)]
struct Pan {
    out_gain: f32,
    fx_gain: f32,
    pan_cell: f32,
    l: f32,
    r: f32,
    pl: f32,
    pr: f32,
    fl: f32,
    fr: f32,
    pfl: f32,
    pfr: f32,
    ang_o: f64,
    cos_o: f64,
    sin_o: f64,
    ang_f: f64,
    cos_f: f64,
    sin_f: f64,
}

impl Default for Pan {
    fn default() -> Self {
        Self { out_gain: 0.0, fx_gain: 0.0, pan_cell: 0.0, l: 0.0, r: 0.0, pl: 0.0, pr: 0.0, fl: 0.0, fr: 0.0, pfl: 0.0, pfr: 0.0, ang_o: -9.0, cos_o: 0.0, sin_o: 0.0, ang_f: -9.0, cos_f: 0.0, sin_f: 0.0 }
    }
}

impl Pan {
    fn sounding(&self) -> bool {
        (self.out_gain != 0.0 && (self.pl != 0.0 || self.pr != 0.0)) || (self.fx_gain != 0.0 && (self.pfl != 0.0 || self.pfr != 0.0))
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Table {
    #[default]
    None,
    Full,
    Band(usize),
}

#[derive(Clone, Default)]
struct OpV {
    active: bool,
    persample: bool,
    noise_on: bool,
    pluck: bool,
    bandlimit: bool,
    dc: bool,
    global_phase: bool,
    pan: Pan,
    vol: f32,
    prange: f32,
    n10c: f32,
    n110: f32,
    n108: f32,
    k8d8: f64,
    k8d0: f32,
    startph: f32,
    nfm: usize,
    fm_t: [usize; 6],
    fm_amt: [f32; 6],
    nrm: usize,
    rm_t: [usize; 6],
    rm_a: [f32; 6],
    rm_b: [f32; 6],
    art: [f32; 6],
    md: f32,
    rmacc: f32,
    fmacc: f32,
    ptf: f32,
    ph_art: f32,
    fm_inc: f32,
    cur_vol: f32,
    vol_inc: f32,
    mod_inc: f32,
    freq: f32,
    fr: f32,
    inc: f32,
    phi: f64,
    table: Table,
    n: usize,
    attached: bool,
    dcs: f64,
    dcv: f64,
    dck1: f64,
    dck2: f64,
    dk_n: i32,
    dk_c: f32,
    dk_i: f32,
    dk_y: f32,
    ptf_art: f32,
    damp: f32,
    noise_amt: i32,
    // plucked string
    pbuf: Vec<f32>,
    plen: usize,
    pptr: usize,
    pa: f32,
    pb: f32,
    pb_cache: f32,
    p12c: f32,
    p148: f32,
    p16c: f32,
    p168: f32,
    pb_cache_set: bool,
    p15c: i64,
    p164: i64,
    p160: U32,
    p154: U32,
}

#[derive(Clone, Copy, Default)]
struct FiltV {
    active: bool,
    nin: usize,
    in_src: [usize; 7],
    in_g: [f32; 7],
    pan: Pan,
    vprev: f32,
    ws_prev: f32,
    ws_prev_set: bool,
    st: FiltState,
}

#[derive(Clone, Default)]
struct Voice {
    used: bool,
    state: i32,
    group: i64,
    age: i64,
    key: i32,
    fs: f64,
    vel: f32,
    relvel: f32,
    fvol: f32,
    fpan: f32,
    note_pan: f32,
    init_vol: f32,
    fcut: f64,
    fres: f64,
    pitch: f32,
    master: f32,
    base: f32,
    ramp_max: f32,
    pan_max: f32,
    uvol: f32,
    upan: f32,
    uphase: f32,
    udet: f32,
    envvar: f32,
    fxpan: f32,
    w34: f32,
    unison_x: f64,
    pitch_sub: bool,
    gpitch: bool,
    slot6: bool,
    has_porta_d: bool,
    has_porta_key: bool,
    porta_d: f32,
    porta_key: f32,
    tcnt: i32,
    tick: i32,
    grid_tcnt: i32,
    arts: Vec<ArtSt>,
    ops: [OpV; 6],
    filts: [FiltV; 3],
    slaves: [usize; 18],
    nslaves: usize,
    lcg: U32,
    lcg_owner: Option<usize>,
    noise_ops: u64,
    note_pitch: f32,
    /// Cents from the note's pitch (Karvus's per-key tuning events).
    tune: f32,
}

impl Voice {
    fn out(&self, u: usize, k: usize) -> f32 {
        self.arts[ART_BASE[u] + k].out as f32
    }
}

#[derive(Clone, Copy)]
struct Uni {
    pan: f32,
    vol: f32,
    det: f32,
    phase: f32,
    envvar: f32,
    x: f64,
    sub: bool,
}

impl Default for Uni {
    fn default() -> Self {
        Self { pan: 0.5, vol: 1.0, det: 1.0, phase: 0.0, envvar: 1.0 / 128.0, x: 0.5, sub: false }
    }
}

const UNI_DET: [[f64; 9]; 4] = [
    [0.877, 1.069, 0.929, 1.181, 1.031, 1.129, 0.887, 1.117, 0.977],
    [0.877, 1.069, 0.929, 1.181, 1.031, 1.129, 0.887, 1.117, 0.977],
    [1.0; 9],
    [0.890472, 1.076426, 0.911577, 1.102536, 1.034126, 1.166861, 0.853971, 1.206273, 1.0],
];
const UNI_ENV: [f64; 9] = [0.9877, 1.0069, 0.9929, 1.0181, 1.0031, 1.0129, 0.9887, 1.0117, 0.9977];

#[derive(Clone, Default)]
struct BandTable {
    op: i32,
    lo: i64,
    hi: i64,
    m: usize,
    users: i32,
    stamp: u64,
    t: Vec<f32>,
}

/// The main-block values the device can override (its parameters); `ov` holds them by index.
const OV_LEN: usize = 200;

struct NoteCtx {
    vel: f32,
    relvel: f32,
    fvol: f32,
    fpan: f32,
    porta: bool,
    porta_key: bool,
    porta_d: f32,
    porta_key_pitch: f32,
}

/// A note for the engine.
pub struct NoteParams {
    pub key: f32,
    pub cents: f32,
    pub velocity: f32,
    pub pan: f32,
}

/// The engine of one instance.
pub struct Engine {
    p: Option<Arc<Patch>>,
    ov: [i32; OV_LEN],
    porta_ov: i32,
    fs: f64,
    max_block: usize,
    order: usize,
    kk: usize,
    tick: i32,
    max_sub: usize,
    fsv: f64,
    bpm: f64,
    fdef: [FiltDef; 3],
    tt_env: [f64; NUM_ARTS],
    tt_lfo: [f64; NUM_ARTS],
    lfo_inc: [i64; NUM_ARTS],
    glfo_on: [bool; NUM_ARTS],
    glfo_phase: [U32; NUM_ARTS],
    noise: U32,
    randseed: U32,
    counter: i64,
    group_serial: i64,
    has_last_pitch: bool,
    last_pitch: f32,
    bend: f32,
    pool: Vec<Voice>,
    act: Vec<usize>,
    ob: [Vec<f32>; 6],
    acc: [Vec<f32>; 6],
    fbuf: [Vec<f32>; 3],
    xin: Vec<f32>,
    sh: Vec<f32>,
    gains: Vec<f32>,
    fw: FiltScratch,
    ml: Vec<f32>,
    mr: Vec<f32>,
    fl: Vec<f32>,
    fr: Vec<f32>,
    mdl: Vec<f64>,
    mdr: Vec<f64>,
    fdl: Vec<f64>,
    fdr: Vec<f64>,
    bands: Vec<BandTable>,
    band_stamp: u64,
    band_x: Vec<Cd>,
    band_a: Vec<Cd>,
    band_g: Vec<f64>,
    band_y: Vec<f64>,
    post: Post,
    fx_tail: i64,
    tail_len: i64,
    silent_out: i64,
}

/// The live table size of band-limited operators.
const NB: usize = 4096;
/// Plucked strings longer than this many samples are shortened (only below ~10 Hz at 88.2 kHz).
const PLUCK_MAX: usize = 8192;

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            p: None,
            ov: [i32::MIN; OV_LEN],
            porta_ov: i32::MIN,
            fs: 44100.0,
            max_block: 512,
            order: 0,
            kk: 1,
            tick: 96,
            max_sub: 96,
            fsv: 44100.0,
            bpm: 120.0,
            fdef: Default::default(),
            tt_env: [0.0; NUM_ARTS],
            tt_lfo: [0.0; NUM_ARTS],
            lfo_inc: [0; NUM_ARTS],
            glfo_on: [false; NUM_ARTS],
            glfo_phase: [0; NUM_ARTS],
            noise: 0,
            randseed: 0,
            counter: 0,
            group_serial: 0,
            has_last_pitch: false,
            last_pitch: 0.0,
            bend: 0.0,
            pool: Vec::new(),
            act: Vec::new(),
            ob: Default::default(),
            acc: Default::default(),
            fbuf: Default::default(),
            xin: Vec::new(),
            sh: Vec::new(),
            gains: Vec::new(),
            fw: FiltScratch::default(),
            ml: Vec::new(),
            mr: Vec::new(),
            fl: Vec::new(),
            fr: Vec::new(),
            mdl: Vec::new(),
            mdr: Vec::new(),
            fdl: Vec::new(),
            fdr: Vec::new(),
            bands: Vec::new(),
            band_stamp: 0,
            band_x: Vec::new(),
            band_a: Vec::new(),
            band_g: Vec::new(),
            band_y: Vec::new(),
            post: Post::default(),
            fx_tail: 0,
            tail_len: 0,
            silent_out: 0,
        }
    }

    // ------------------------------------------------------------------ configuration (UI thread)

    /// Sample rate and largest block (allocates).
    pub fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        self.fs = if sample_rate > 0.0 { sample_rate } else { 44100.0 };
        self.max_block = max_block.clamp(16, 8192);
        self.configure();
    }

    /// A new patch: every voice stops, the post chain is rebuilt (allocates).
    pub fn set_patch(&mut self, p: Arc<Patch>) {
        self.p = Some(p);
        self.act.clear();
        self.configure();
    }

    fn mval(&self, p: &Patch, i: i32) -> i32 {
        match self.ov.get(i as usize) {
            Some(&v) if i >= 0 && v != i32::MIN => v,
            _ => p.s.mget(i),
        }
    }

    fn porta_flag(&self, p: &Patch) -> i32 {
        if self.porta_ov != i32::MIN {
            self.porta_ov
        } else {
            p.s.b4f7at(1)
        }
    }

    fn tick_time(&self, tempo: bool) -> f64 {
        let ratio = self.tick as f64 / (self.fsv * 96.0 / 44100.0);
        let sec = ratio * 96.0 / 44100.0;
        if tempo {
            sec * self.bpm / 60.0
        } else {
            sec * 2.0
        }
    }

    fn compute_times(&mut self) {
        let Some(p) = self.p.clone() else { return };
        for i in 0..NUM_ARTS {
            let d = &p.arts[i];
            self.tt_env[i] = self.tick_time(d.env_flags & 1 != 0);
            self.tt_lfo[i] = self.tick_time(d.lfo_flags & 1 != 0);
            let mut r = (fd(d.lfo_speed as f64 / 65536.0) * 10001f64.ln()).exp() - 1.0;
            r = fd(r) * 6871947.6736 * self.tt_lfo[i];
            r = r.min(805306368.0);
            self.lfo_inc[i] = if d.lfo_flags & 8 != 0 { 0 } else { rnd(r) };
        }
    }

    pub fn set_tempo(&mut self, bpm: f64) {
        if bpm > 0.0 && bpm != self.bpm {
            self.bpm = bpm;
            self.compute_times();
        }
    }

    fn configure(&mut self) {
        let Some(p) = self.p.clone() else { return };
        let s = &p.s;
        self.order = s.mget(195).clamp(0, 4) as usize;
        self.kk = 1 << self.order;
        let tix = s.mget(193);
        let t0 = if tix == 1 { 8.0 } else { 96.0 };
        self.fsv = self.fs * self.kk as f64;
        self.tick = 4.max(4 * rnd(t0 * self.fsv / 44100.0 / 4.0) as i32);
        self.max_sub = self.tick as usize;
        for k in 0..3 {
            self.fdef[k].build(&s.units[6 + k], self.fsv);
        }
        self.compute_times();
        for i in 0..NUM_ARTS {
            let d = &p.arts[i];
            self.glfo_on[i] = d.lfo_on && d.lfo_flags & 2 != 0;
            self.glfo_phase[i] = 0xC000_0000; // the plugin-wide phase starts at ¾ cycle
        }
        let ms = self.max_sub + 4;
        for b in self.ob.iter_mut().chain(self.acc.iter_mut()).chain(self.fbuf.iter_mut()) {
            *b = vec![0.0; ms];
        }
        self.xin = vec![0.0; ms];
        self.sh = vec![0.0; ms];
        self.gains = vec![0.0; ms];
        self.fw.y = vec![0.0; 2 * self.max_sub + 8];
        for g in self.fw.ga.iter_mut() {
            *g = vec![0.0; 2 * self.max_sub + 8];
        }
        let nv = self.max_block * self.kk;
        self.ml = vec![0.0; nv];
        self.mr = vec![0.0; nv];
        self.fl = vec![0.0; nv];
        self.fr = vec![0.0; nv];
        self.mdl = vec![0.0; nv];
        self.mdr = vec![0.0; nv];
        self.fdl = vec![0.0; nv];
        self.fdr = vec![0.0; nv];
        self.post = Post::build(s, self.fs, self.order, self.max_block, self.bpm);
        self.silent_out = 0;
        let fo = self.post.fo;
        self.tail_len = (self.fs * self.kk as f64 * 100.0 / 44100.0) as i64 + (if self.post.has_chorus { self.post.chorus_ring() as i64 + (self.max_block * (1 << fo)) as i64 } else { 0 }) * self.kk as i64 / (1 << fo) as i64;
        self.fx_tail = 0;
        // voice pool: 16 note groups of the patch's unison size (×2 with the sub layer), at least 32 voices
        let per = s.mget(173).clamp(1, 9) * if s.mget(177) > 0 { 2 } else { 1 };
        let pool_size = (per * 16).clamp(32, 512) as usize;
        let proto = Voice { arts: vec![ArtSt::default(); NUM_ARTS], ..Default::default() };
        self.pool = (0..pool_size)
            .map(|_| {
                let mut v = proto.clone();
                for u in 0..6 {
                    if s.units[u].op[0x826] != 0 {
                        v.ops[u].pbuf = Vec::with_capacity(PLUCK_MAX);
                    }
                }
                v
            })
            .collect();
        self.act = Vec::with_capacity(pool_size);
        let _ = (twiddles(4096, true), twiddles(16384, true));
        self.band_x = Vec::with_capacity(NB / 2 + 1);
        self.band_g = Vec::with_capacity(NB / 2 + 1);
        self.band_a = Vec::with_capacity(NB);
        self.band_y = Vec::with_capacity(NB);
        self.bands = (0..64).map(|_| BandTable { op: -1, t: Vec::with_capacity(NB + 1), ..Default::default() }).collect();
        self.band_stamp = 0;
        self.counter = 0;
        self.noise = 0;
        self.has_last_pitch = false;
    }

    // ------------------------------------------------------------------ tables

    fn release_table(bands: &mut [BandTable], o: &mut OpV) {
        if let Table::Band(s) = o.table {
            bands[s].users -= 1;
        }
        o.table = Table::None;
    }

    /// A band-limited copy for an operator sounding at `fr` (None: use the full table).
    fn band_limited(&mut self, p: &Patch, u: usize, fr: f32, fs_voice: f64) -> Option<usize> {
        let fhz = 0.1f64.max((fr * fs_voice as f32) as f64);
        let inv = fd(1.0 / fhz);
        let nyq = if p.gibbs { 22050.0 } else { (fs_voice as f32 * 0.5) as f64 };
        let d = (nyq - 18000.0) * fd(0.25);
        let lo = ((d + 18000.0) * inv) as i64 + 1;
        let mut hi = ((d * 3.0 + 18000.0) * inv) as i64 + 1;
        let nb = NB;
        if lo > (nb / 2) as i64 || p.spectrum[u].is_empty() {
            return None;
        }
        hi = hi.min((nb / 2) as i64);
        for (i, b) in self.bands.iter_mut().enumerate() {
            if b.op == u as i32 && b.lo == lo && b.hi == hi && b.m == nb && !b.t.is_empty() {
                b.users += 1;
                self.band_stamp += 1;
                b.stamp = self.band_stamp;
                return Some(i);
            }
        }
        // reuse the oldest unused slot (none free: the full table)
        let mut pick: Option<usize> = None;
        for (i, b) in self.bands.iter().enumerate() {
            if b.users == 0 && pick.is_none_or(|k| b.stamp < self.bands[k].stamp) {
                pick = Some(i);
            }
        }
        let pick = pick?;
        self.band_stamp += 1;
        {
            let b = &mut self.bands[pick];
            b.op = u as i32;
            b.lo = lo;
            b.hi = hi;
            b.m = nb;
            b.users = 1;
            b.stamp = self.band_stamp;
        }
        let full = &p.spectrum[u];
        let scale = nb as f64 / 16384.0;
        self.band_x.clear();
        self.band_x.extend(full[..=nb / 2].iter().map(|c| c * scale));
        let g = &mut self.band_g;
        g.clear();
        g.resize(nb / 2 + 1, 0.0);
        for x in g.iter_mut().take(lo.min((nb / 2 + 1) as i64).max(0) as usize) {
            *x = 1.0;
        }
        if lo <= hi {
            let kk = hi - lo + 1;
            let step = ff(-1.0 / kk as f64);
            for i in 0..kk {
                g[(lo + i) as usize] = ((1.0f32 + step) + ff(step as f64 * i as f64)) as f64;
            }
        }
        if p.gibbs && hi > 0 {
            for k in 1..=hi {
                g[k as usize] *= ((hi as f64) * 0.3183098861837907) * (k as f64 * (PI / hi as f64)).sin() / k as f64;
            }
        }
        for k in 0..=nb / 2 {
            self.band_x[k] *= g[k];
        }
        irfft_into(&self.band_x, nb, &mut self.band_a, &mut self.band_y);
        let b = &mut self.bands[pick];
        b.t.clear();
        b.t.extend(self.band_y.iter().map(|&y| {
            let v = ff(y);
            if v.abs() < TINY {
                0.0
            } else {
                v
            }
        }));
        b.t.push(b.t[0]);
        Some(pick)
    }

    // ------------------------------------------------------------------ voice set-up

    fn arts_init(&self, p: &Patch, v: &mut Voice) {
        let s = &p.s;
        let ml = g_curve(self.mval(p, 1), 128);
        for i in 0..NUM_ARTS {
            let d = &p.arts[i];
            let a = &mut v.arts[i];
            a.mode = d.mode;
            a.base = d.base;
            a.envdepth = fd(d.file_env_depth);
            a.lfodepth = ml as f64;
            a.env.setup(self.tt_env[i], [d.knobs[0] as f64 / 128.0, d.knobs[1] as f64 / 128.0, d.knobs[2] as f64 / 128.0, d.knobs[3] as f64 / 128.0]);
            a.lfo.env.setup(self.tt_lfo[i], [1.0, 1.0, 0.0, 1.0]);
            a.lfo.inc = self.lfo_inc[i];
            a.lfo.on = d.lfo_on;
            a.lfo.out = 0.0;
            a.lfo.phase = if self.glfo_on[i] { self.glfo_phase[i] } else { d.lfo_start };
            if (6..=8).contains(&d.unit) && d.index == 2 {
                // cutoff depth from p1
                a.envdepth = (s.units[d.unit].p[1] as f32 * ff(1.0 / 128.0)) as f64;
                a.lfodepth = (ff(a.envdepth) * ml) as f64;
            }
            a.ntabs = 0;
            a.first = true;
            a.rel_mult = 1.0;
        }
    }

    /// The Mod X / Y map values of an articulator at the main page's Mod X / Y.
    fn art_tabs(&self, p: &Patch, d: &ArtDef, a: &mut ArtSt, fcut: f64, fres: f64) {
        a.ntabs = 0;
        let mxy = [self.mval(p, 190), self.mval(p, 191)];
        let fl = [fcut, fres];
        for j in 0..2 {
            if !d.map_default[2 + j] {
                let ix = rnd(mxy[j] as f64 + fl[j] * 256.0).clamp(0, 512);
                a.tabs[a.ntabs] = d.maps[2 + j].map_value(ix as f64 / 512.0);
                a.ntabs += 1;
            }
        }
    }

    fn note_on_value(a: &mut ArtSt, on: bool, pre: f64) {
        let mut val = a.base;
        if on {
            val = (ff(val) + ff(pre) * ff(a.envdepth)) as f64;
        }
        if a.lfo.on {
            if a.mode == 1 {
                val = (ff(val) + ff(a.lfo.out) * ff(a.lfodepth)) as f64;
            } else {
                val = (ff(val) * (ff(a.lfo.out) * ff(a.lfodepth) * 2.0 + 1.0)) as f64;
            }
        }
        let mut o = if !(on || a.lfo.on) { a.stat } else { a.combine(val, a.stat) };
        for i in 0..a.ntabs {
            o = a.combine(o, a.tabs[i]);
        }
        a.out = o;
    }

    #[allow(clippy::too_many_arguments)]
    fn art_note_on(&self, p: &Patch, d: &ArtDef, a: &mut ArtSt, fcut: f64, fres: f64, key: f64, vel: f64, unison_x: f64, unison_var: f64, rel_mult: f64, velflags: i32, rand: Option<f64>) {
        let m = &d.maps;
        a.stat = a.combine(m[0].map_value(key / 120.0), m[1].map_value(vel));
        if let Some(r) = rand {
            if !d.map_default[4] {
                a.stat = a.combine(a.stat, m[4].map_value(r));
            }
        }
        a.stat = a.combine(a.stat, m[5].map_value(unison_x));
        self.art_tabs(p, d, a, fcut, fres);
        let e = &mut a.env;
        e.init(&d.env);
        a.lfo.env.init(&d.lfo_curve);
        a.lfo.env.apply_knobs(&d.lfo_curve);
        a.lfo.out = 0.0;
        let mut pre = 0.0;
        let on = d.env.on && !d.env.pts.is_empty();
        if on {
            pre = a.env.out;
        }
        let glob = d.index == 1 || ((6..=8).contains(&d.unit) && (d.index == 2 || d.index == 3));
        let e = &mut a.env;
        if on && glob {
            let g0 = if d.index == 1 { 165 } else { 169 };
            let (ga, gd, gs, gr) = (self.mval(p, g0), self.mval(p, g0 + 1), self.mval(p, g0 + 2), self.mval(p, g0 + 3));
            let b0 = ff(unison_var / 128.0);
            e.knobs[0] = (ff(e.knobs[0]) * ga as f32 * b0) as f64;
            e.knobs[1] = fd((ff(e.knobs[1]) * gd as f32) as f64 * (0.015625 - b0 as f64));
            e.knobs[2] = (ff(e.knobs[2]) + gs as f32 * ff(0.0078125)) as f64;
            e.knobs[3] = (ff(e.knobs[3]) * gr as f32 * ff(0.0078125)) as f64;
            e.apply_knobs(&d.env);
        }
        if on && velflags != 0 {
            if velflags & 1 != 0 {
                e.knobs[0] = (ff(e.knobs[0]) * (2.0f32 - ff(vel) * 2.0)) as f64;
                e.apply_knobs(&d.env);
            }
            if velflags & 2 != 0 && d.env.decay >= 0 {
                let adv = d.env.cum(d.env.decay) * e.knobs[0] * ff(vel) as f64 / e.ttime;
                e.process(&d.env, adv);
            }
        }
        if on && !glob {
            e.apply_knobs(&d.env);
        }
        a.rel_mult = rel_mult;
        Self::note_on_value(a, on, pre);
        a.first = true;
    }

    fn porta(&self, p: &Patch, u: usize, d: &ArtDef, a: &mut ArtSt, d_in: f32) {
        let s = &p.s;
        let mode = s.b4f7at(4);
        let mut dd = d_in;
        if mode != 0 {
            let sg = if dd == 0.0 { 0.0 } else { 1f64.copysign(dd as f64) };
            if mode < 2 {
                let step = ff(sg * 1200.0);
                let mut guard = 0;
                while (dd as f64).abs() > 1250.0 && {
                    guard += 1;
                    guard < 10000
                } {
                    dd -= step;
                }
            } else {
                let lim = ff(((6 - mode) * 100) as f64);
                dd = ff(sg * dd.abs().min(lim) as f64);
            }
        }
        if dd == 0.0 {
            return;
        }
        let e = &mut a.env;
        e.md = if e.stage < 2 { fd(dd as f64 * 0.0004166666666666667) } else { e.susmod };
        e.out = fd(d.env.level(0, e.md));
        if s.b4f7at(2) != 0 {
            e.knobs[0] = fd(ff(e.knobs[0]) as f64 * (dd as f64).abs() * s.units[u].p[2] as f64 * 6.944444444444445e-07);
            e.apply_knobs(&d.env);
            e.out = fd(d.env.level(0, e.md));
        }
        let eo = e.out;
        a.out = a.combine((ff(a.base) + ff(eo) * ff(a.envdepth)) as f64, a.stat);
    }

    fn arts_note_on(&mut self, p: &Patch, v: &mut Voice) {
        let s = &p.s;
        let mut key = 0f64.max((v.pitch * ff(0.01) + 60.0) as f64);
        if v.pitch_sub {
            key = 0f64.max(key - 12.0);
        }
        let fl = s.b4f7at(6);
        let rm = if s.b4f7at(7) != 0 { v.relvel as f64 } else { 1.0 };
        if v.has_porta_key {
            key = 0f64.max((v.porta_key * ff(0.01) + 60.0) as f64);
            if v.pitch_sub {
                key = 0f64.max(key - 12.0);
            }
        }
        let rnd_on = (s.mget(197) >> 8) & 0xff != 0;
        for i in 0..NUM_ARTS {
            let d = &p.arts[i];
            let mut rand = None;
            if rnd_on && !d.map_default[4] {
                self.randseed = self.randseed.wrapping_mul(0x808_8405).wrapping_add(1);
                rand = Some(self.randseed as f64 * 2.3283064365386963e-10);
            }
            let mut a = v.arts[i];
            self.art_note_on(p, d, &mut a, v.fcut, v.fres, key, v.vel as f64, v.unison_x, v.envvar as f64 * 128.0, rm, fl, rand);
            if v.has_porta_d && d.unit < 6 && d.index == 3 && d.env.on && !d.env.pts.is_empty() && s.units[d.unit].p[2] != 0 && d.env.flags & 2 == 0 {
                self.porta(p, d.unit, d, &mut a, v.porta_d);
            }
            v.arts[i] = a;
        }
    }

    /// GLOBAL envelopes: a new voice copies the envelope state of the first still-held voice and
    /// adopts its tick grid.
    fn global_envelopes(&self, p: &Patch, v: &mut Voice) {
        v.grid_tcnt = 0;
        let mut held: Option<usize> = None;
        for &a in &self.act {
            let av = &self.pool[a];
            if av.state < 5 {
                held = Some(a);
                break;
            }
            for s in 0..av.nslaves {
                if self.pool[av.slaves[s]].state < 5 {
                    held = Some(av.slaves[s]);
                    break;
                }
            }
            if held.is_some() {
                break;
            }
        }
        let Some(h) = held else { return };
        let hv = &self.pool[h];
        let mut copied = false;
        for &i in &p.active_arts {
            let d = &p.arts[i];
            if !d.env.on || d.env_flags & 2 == 0 {
                continue;
            }
            v.arts[i].env = hv.arts[i].env;
            copied = true;
        }
        if copied {
            v.grid_tcnt = hv.tcnt.max(0);
        }
    }

    fn op_freq(v: &Voice, o: &OpV) -> f32 {
        ff((v.pitch as f64 * LN2_1200).exp() * o.k8d8 * v.udet as f64 + o.k8d0 as f64).max(0.0)
    }

    fn pluck_coef(o: &mut OpV) {
        let a = o.damp * 0.99 + 0.01;
        let b = 1.0f32 - a;
        o.pa = a;
        o.pb = b;
        if !o.pb_cache_set || b != o.pb_cache {
            o.pb_cache_set = true;
            o.pb_cache = b;
            let w = 1.0 / o.plen as f64;
            let (sn, cs) = (w.sin(), w.cos());
            o.p12c = ff(o.plen as f64 * ((b as f64 * sn) / (1.0 - b as f64 * cs) + 1.0));
        }
        let fr = (o.fr as f64).max(0.0);
        let d = rnd((o.p12c * ff(fr)) as f64 * 4294967296.0);
        o.p15c = d >> 32;
        o.p160 = (d & 0xffff_ffff) as U32;
    }

    fn pluck_init(p: &Patch, v: &Voice, o: &mut OpV, u: usize) {
        let l = rnd(ff(88200.0) as f64 / (o.freq * v.fs as f32) as f64);
        o.plen = l.clamp(2, 1 << 22) as usize;
        o.plen = o.plen.min(o.pbuf.capacity().max(2));
        o.pb_cache_set = false;
        Self::pluck_coef(o);
        let full = &p.wave[u];
        o.pbuf.clear();
        o.pbuf.resize(o.plen, 0.0);
        let mut keep = 0.0f32;
        let mut nmix = 0.0f64;
        let seed = rnd(o.phi * 4294967296.0) as u64 as U32;
        if o.noise_amt != 0 {
            let x = o.noise_amt as f32 * ff(1.0 / 128.0);
            let nn = if x == 1.0 { 1.0 } else { ff(((x * ln11()) as f64).exp_m1_compat() * ff(0.1) as f64) };
            keep = 1.0 - nn;
            nmix = nn as f64 * 1.5;
            ipp_rand_uniform(&mut o.pbuf, -1.0, 1.0, seed);
        }
        let mut uu = seed;
        let step = rnd(4294967296.0 / o.p12c as f64) as u64 as U32;
        let mut accum = 0.0f32;
        for i in 0..o.plen {
            let t0 = full[((uu >> 18) & 0x3fff) as usize];
            let t1 = full[(uu.wrapping_add(0x40000) >> 18) as usize];
            let mut val = ff(t0 as f64 + ((t1 - t0) * (uu & 0x3ffff) as f32) as f64 * 3.814697265625e-06);
            if o.noise_amt != 0 {
                val = val * keep + o.pbuf[i] * ff(nmix);
            }
            o.pbuf[i] = val;
            accum += val;
            uu = uu.wrapping_add(step);
        }
        let mean = accum / o.plen as f32;
        for x in o.pbuf.iter_mut() {
            *x -= mean;
        }
        o.pptr = 0;
        o.p148 = *o.pbuf.last().unwrap_or(&0.0);
        o.p154 = 0;
        o.p164 = 1;
        o.p168 = 0.0;
        o.p16c = 0.0;
    }

    fn setup_voice(&mut self, p: &Patch, v: &mut Voice, nt: &NoteCtx, u: &Uni, key: f32, cents: f32) {
        let s = &p.s;
        v.fs = self.fsv;
        v.vel = nt.vel;
        v.relvel = nt.relvel;
        v.fvol = nt.fvol;
        v.fpan = nt.fpan;
        v.pitch = ff(100.0 * key as f64 + cents as f64 - 6000.0) + ff((self.mval(p, 2) * 100) as f64);
        v.note_pitch = v.pitch;
        v.tune = 0.0;
        v.pitch += self.bend;
        v.master = g_curve(self.mval(p, 0), 128);
        v.tick = self.tick;
        v.base = ff(523.251130601197 / self.fsv);
        v.ramp_max = ff(0.01 * 44100.0 / self.fsv);
        v.pan_max = ff(0.001 * 44100.0 / self.fsv);
        v.uvol = u.vol;
        v.upan = u.pan;
        v.uphase = u.phase;
        v.udet = u.det;
        v.pitch_sub = u.sub;
        v.envvar = u.envvar;
        v.unison_x = u.x;
        v.fxpan = ff(s.mget(180) as f64 / 256.0);
        v.nslaves = 0;
        v.slot6 = false;
        v.w34 = 1.0;
        v.gpitch = (s.mget(197) >> 16) & 0xff != 0;
        v.has_porta_d = nt.porta;
        v.porta_d = nt.porta_d;
        v.has_porta_key = nt.porta_key;
        v.porta_key = nt.porta_key_pitch;
        self.arts_init(p, v);
        self.arts_note_on(p, v);
        self.global_envelopes(p, v);
        // operators
        for k in 0..6 {
            let o = &mut v.ops[k];
            Self::release_table(&mut self.bands, o);
            let pb = std::mem::take(&mut o.pbuf);
            *o = OpV { pbuf: pb, ..Default::default() };
            o.pan.out_gain = g_curve(s.cell(0, k, 8), 256);
            o.pan.fx_gain = g_curve(s.cell(0, k, 7), 256);
            o.pan.pan_cell = ff(s.cell(0, k, 6) as f64 / 512.0);
            o.active = o.pan.out_gain != 0.0 || o.pan.fx_gain != 0.0;
        }
        for j in 0..6 {
            for i in 0..6 {
                let c = s.cell(0, i, j);
                if c != 0 {
                    let g = g_curve(c, 256);
                    let amt = if i == j { (g * 35.0) / 128.0 } else { g * 4.0 };
                    let oj = &mut v.ops[j];
                    oj.fm_t[oj.nfm] = i;
                    oj.fm_amt[oj.nfm] = amt;
                    oj.nfm += 1;
                    oj.active = true;
                    oj.persample = true;
                    v.ops[i].persample = true;
                }
                let c = s.cell(1, i, j);
                if c != 0 {
                    let a = g_curve(c, 256);
                    let oj = &mut v.ops[j];
                    oj.rm_t[oj.nrm] = i;
                    oj.rm_a[oj.nrm] = a;
                    oj.rm_b[oj.nrm] = ff(1.0 - (a as f64).abs());
                    oj.nrm += 1;
                    oj.active = true;
                    oj.persample = true;
                    v.ops[i].persample = true;
                }
            }
        }
        for k in 0..6 {
            let un = &s.units[k];
            let o = &mut v.ops[k];
            o.vol = un.p[1] as f32 * ff(1.0 / 256.0);
            o.prange = ff((un.p[2] * 2) as f64 * LN2_1200);
            let noise_v = op_int(un, 8);
            let fl = &un.op[0x820..0x828];
            if noise_v != 0 && fl[6] == 0 {
                let x = noise_v as f32 * ff(1.0 / 128.0);
                let mut nz = if x == 1.0 { 1.0 } else { ff(((x * ln11()) as f64).exp_m1_compat() * ff(0.1) as f64) };
                o.n10c = 1.0 - nz;
                nz = ff(nz as f64 * (self.fsv / 44100.0).sqrt());
                o.n110 = nz;
                o.n108 = ff(nz as f64 * 4.656612873077393e-10);
                o.noise_on = true;
                o.persample = true;
            }
            let (ratio, off) = (op_int(un, 0), op_int(un, 4));
            o.k8d8 = ((ratio as f32 * v.base) / 20000.0) as f64;
            o.k8d0 = if off != 0 { off as f32 / ff(self.fsv * 100.0) } else { 0.0 };
            o.startph = un.p[0] as f32 * ff(1.0 / 256.0);
            o.bandlimit = fl[6] == 0 && fl[7] != 0;
            o.pluck = fl[6] != 0;
            o.noise_amt = noise_v;
            o.dc = fl[4] != 0;
            o.global_phase = fl[3] != 0;
            o.dck1 = fd((44100.0 / self.fsv) * 2.2835e-05);
            o.dck2 = fd(0.96);
            if o.pluck {
                o.persample = true;
            }
        }
        Self::setup_filters(p, v);
        let p6330 = rnd(fd(((s.p4f0 as f32 * ff(1.0 / 128.0)) as f64 * 101f64.ln()).exp() - 1.0) * 10.0);
        let p62d8 = ff(96.0 / ((44100.0 / self.fsv) * (44100.0 / self.fsv)));
        for k in 0..6 {
            let mut art = [0f32; 6];
            for (j, a) in art.iter_mut().enumerate() {
                *a = v.out(k, j);
            }
            let ptf0 = v.ops[0].ptf;
            let o = &mut v.ops[k];
            o.art = art;
            o.md = ff((art[2] as f64).clamp(0.0, 1.0));
            o.rmacc = art[2];
            o.fmacc = 0.0;
            o.ptf = ff(((art[3] * o.prange) as f64).exp());
            o.ptf_art = art[3];
            o.ph_art = art[4];
            o.fm_inc = 0.0;
            o.cur_vol = art[1] * o.vol;
            o.vol_inc = 0.0;
            o.mod_inc = 0.0;
            let freq = Self::op_freq(v, &v.ops[k]);
            let o = &mut v.ops[k];
            o.freq = freq;
            o.fr = o.freq * o.ptf;
            if v.gpitch && k > 0 {
                o.fr *= ptf0;
            }
            let mut ph = ((o.startph + v.uphase) + o.ph_art) as f64;
            if o.global_phase {
                ph += (self.counter as f32 * o.freq) as f64;
            }
            ph += (64 - rnd(ph)) as f64;
            o.phi = ph;
            o.table = Table::None;
            o.attached = false;
            if o.pluck {
                o.damp = ff((art[5] as f64).clamp(0.0, 1.0));
                let mut op = std::mem::take(&mut v.ops[k]);
                Self::pluck_init(p, v, &mut op, k);
                v.ops[k] = op;
            }
            let o = &mut v.ops[k];
            let mut b0 = 0.0f32;
            if p6330 >= 1 {
                b0 = ff((0.775 - v.vel as f64) * p6330 as f64);
                b0 *= p62d8;
                if b0 <= 0.0 {
                    b0 = 0.0;
                }
            }
            if s.units[k].op[0x825] != 0 {
                b0 += p62d8;
            }
            o.dk_n = rnd(b0 as f64) as i32;
            if o.dk_n < 1 {
                o.dk_n = -1;
            } else {
                o.dk_c = 0.0;
                o.dk_i = ff(1.0 / o.dk_n as f64);
                o.dk_y = 0.0;
            }
        }
        v.noise_ops = v.ops.iter().filter(|o| o.active && o.noise_on).count() as u64;
        v.lcg_owner = None;
        v.tcnt = -self.tick;
        v.state = 1;
    }

    fn setup_filters(p: &Patch, v: &mut Voice) {
        let s = &p.s;
        for k in 0..3 {
            let u = 6 + k;
            let mut f = FiltV::default();
            for j in 0..6 {
                let c = s.cell(0, u, j);
                if c != 0 {
                    f.in_src[f.nin] = j;
                    f.in_g[f.nin] = g_curve(c, 256);
                    f.nin += 1;
                }
            }
            if k > 0 && s.units[u - 1].p[9] != 0 && v.filts[k - 1].active {
                f.in_src[f.nin] = u - 1;
                f.in_g[f.nin] = g_curve(s.units[u - 1].p[9], 256);
                f.nin += 1;
            }
            f.active = f.nin > 0;
            for i in 0..f.nin {
                if f.in_src[i] < 6 {
                    v.ops[f.in_src[i]].active = true;
                }
            }
            f.pan.out_gain = g_curve(s.cell(0, u, 8), 256);
            f.pan.fx_gain = g_curve(s.cell(0, u, 7), 256);
            f.pan.pan_cell = ff(s.cell(0, u, 6) as f64 / 512.0);
            f.vprev = v.out(u, 1);
            f.ws_prev_set = false;
            v.filts[k] = f;
        }
    }

    // ------------------------------------------------------------------ per tick

    fn ramp_inc(v: &Voice, tgt: f32, cur: f32, n: i32) -> f32 {
        let mut d = tgt - cur;
        if d == 0.0 {
            return 0.0;
        }
        d /= n as f32;
        if d.abs() > v.ramp_max {
            d = v.ramp_max.copysign(d);
        }
        d
    }

    fn pan_gains(v: &Voice, o: &mut Pan, artpan: f32, first: bool) {
        let mut p = ((v.fpan * 0.5 + v.upan) + o.pan_cell) + artpan;
        let pp = ((p * 2.0 - 1.0) as f64).clamp(-1.0, 1.0);
        let gain = ((v.fvol * v.master) * v.uvol) * o.out_gain;
        let ang = (1.0 + pp) * 0.7853981633974483;
        if ang != o.ang_o {
            o.ang_o = ang;
            o.cos_o = ang.cos();
            o.sin_o = ang.sin();
        }
        if v.state < 9 {
            o.l = ff(o.cos_o * gain as f64);
            o.r = ff(o.sin_o * gain as f64);
        } else {
            o.l = 0.0;
            o.r = 0.0;
        }
        if first {
            o.pl = o.l;
            o.pr = o.r;
        }
        if o.fx_gain == 0.0 {
            return;
        }
        let (a90, a91) = (v.out(9, 0), v.out(9, 1));
        p = ((((v.fpan * 0.5 + v.upan) + o.pan_cell) + v.fxpan) + artpan) + a90;
        let fp = ((p * 2.0 - 1.0) as f64).clamp(-1.0, 1.0);
        let fg = (((v.fvol * v.master) * v.uvol) * o.fx_gain) * a91;
        let fa = (1.0 + fp) * 0.7853981633974483;
        if fa != o.ang_f {
            o.ang_f = fa;
            o.cos_f = fa.cos();
            o.sin_f = fa.sin();
        }
        if v.state < 9 {
            o.fl = ff(o.cos_f * fg as f64);
            o.fr = ff(o.sin_f * fg as f64);
        } else {
            o.fl = 0.0;
            o.fr = 0.0;
        }
        if first {
            o.pfl = o.fl;
            o.pfr = o.fr;
        }
    }

    fn tick_voice(p: &Patch, v: &mut Voice, first: bool) {
        for &i in &p.active_arts {
            v.arts[i].tick(&p.arts[i]);
        }
        if v.state > 4 {
            let ms = if p.active_arts.iter().any(|&i| !v.arts[i].finished()) { 5 } else { 9 };
            v.state = ms.min(9);
        }
        for k in 0..3 {
            if v.filts[k].active {
                let mut pan = v.filts[k].pan;
                Self::pan_gains(v, &mut pan, v.out(6 + k, 0), first);
                v.filts[k].pan = pan;
            }
        }
        for u in 0..6 {
            if !v.ops[u].active {
                if u == 0 {
                    v.ops[0].ptf = ff(((v.out(0, 3) * v.ops[0].prange) as f64).exp());
                }
                continue;
            }
            let mut a = [0f32; 6];
            for (k, x) in a.iter_mut().enumerate() {
                *x = v.out(u, k);
            }
            let tgt = ff((a[2] as f64).clamp(0.0, 1.0));
            let art5_active = v.arts[ART_BASE[u] + 5].active(&p.arts[ART_BASE[u] + 5]);
            let mod_inc = Self::ramp_inc(v, tgt, v.ops[u].md, v.tick);
            let o = &mut v.ops[u];
            o.art = a;
            o.mod_inc = mod_inc;
            if a[3] != o.ptf_art {
                o.ptf = ff(((a[3] * o.prange) as f64).exp());
                o.ptf_art = a[3];
            }
            o.fm_inc = (a[4] - o.ph_art) / v.tick as f32;
            o.ph_art = a[4];
            if o.pluck && art5_active {
                o.damp = ff((a[5] as f64).clamp(0.0, 1.0));
                Self::pluck_coef(o);
            }
            let mut vt = a[1] * o.vol;
            if vt.abs() < TINY {
                vt = 0.0;
            }
            if o.cur_vol.abs() < TINY {
                o.cur_vol = 0.0;
            }
            let cv = o.cur_vol;
            let vol_inc = Self::ramp_inc(v, vt, cv, v.tick);
            v.ops[u].vol_inc = vol_inc;
            let mut pan = v.ops[u].pan;
            Self::pan_gains(v, &mut pan, a[0], first);
            v.ops[u].pan = pan;
        }
    }

    // ------------------------------------------------------------------ operators

    fn attach(&mut self, p: &Patch, v: &mut Voice, u: usize) {
        if v.ops[u].attached {
            return;
        }
        v.ops[u].attached = true;
        let mut t = Table::Full;
        let mut n = KN;
        if v.ops[u].bandlimit {
            if let Some(s) = self.band_limited(p, u, v.ops[u].fr, v.fs) {
                t = Table::Band(s);
                n = NB;
            }
        }
        let o = &mut v.ops[u];
        o.table = t;
        o.n = n;
        o.phi *= n as f64;
        for q in v.ops.iter_mut() {
            for i in 0..q.nfm {
                if q.fm_t[i] == u {
                    q.fm_amt[i] *= n as f32;
                }
            }
        }
    }

    /// Per sub-block operator set-up; returns the per-sample operators.
    fn prep_ops(&mut self, p: &Patch, v: &mut Voice, ps: &mut [usize; 6]) -> usize {
        let mut nps = 0;
        for u in 0..6 {
            if !v.ops[u].active {
                continue;
            }
            let ptf0 = v.ops[0].ptf;
            let o = &mut v.ops[u];
            let mut fr = o.freq * o.ptf;
            if v.gpitch && u > 0 {
                fr *= ptf0;
            }
            if o.pluck && fr != o.fr {
                o.fr = fr;
                Self::pluck_coef(o);
            }
            o.fr = fr;
            self.attach(p, v, u);
            let o = &mut v.ops[u];
            let n = o.n;
            let mut inc = (fr + o.fm_inc) * n as f32;
            if inc >= (n >> 1) as f32 {
                inc = (n >> 1) as f32;
            }
            o.inc = inc;
            let inv_n = fd(1.0 / n as f64);
            if o.persample {
                o.phi += (64 - rnd(o.phi * inv_n)) as f64 * n as f64;
                ps[nps] = u;
                nps += 1;
            } else {
                o.phi += (1 - rnd(o.phi * inv_n)) as f64 * n as f64;
            }
        }
        nps
    }

    fn table<'a>(p: &'a Patch, bands: &'a [BandTable], u: usize, t: Table) -> &'a [f32] {
        match t {
            Table::Band(s) => &bands[s].t,
            _ => &p.wave[u],
        }
    }

    fn render_ops(&mut self, p: &Patch, v: &mut Voice, m: usize, lcg: &mut U32) {
        let mut ps = [0usize; 6];
        let nps = self.prep_ops(p, v, &mut ps);
        if nps > 0 {
            Self::per_sample(p, &self.bands, v, &ps[..nps], m, &mut self.ob, lcg);
        }
        for u in 0..6 {
            if v.ops[u].active && !v.ops[u].persample {
                let t = Self::table(p, &self.bands, u, v.ops[u].table);
                Self::block_op(&mut v.ops[u], t, &mut self.ob[u][..m], &mut self.gains, &mut self.xin);
            }
        }
    }

    /// The 4-lane block reader: lane c starts at φ + c·inc and adds 4·inc per group of 4.
    fn block_op(o: &mut OpV, t: &[f32], buf: &mut [f32], gains: &mut [f32], xs: &mut [f32]) {
        let m = buf.len();
        if o.cur_vol == 0.0 && o.vol_inc == 0.0 {
            buf.fill(0.0);
            o.phi += m as f64 * o.inc as f64;
            return;
        }
        let fv = o.inc * 4.0;
        let ph0 = o.phi as f32;
        let mut lanes = [ph0 + 0.0 * fv, ph0 + 0.25 * fv, ph0 + 0.5 * fv, ph0 + 0.75 * fv];
        let vols = &mut gains[..m];
        let mut vol = o.cur_vol;
        let vi = o.vol_inc;
        if vi == 0.0 {
            vols.fill(vol);
        } else {
            for x in vols.iter_mut() {
                vol += vi;
                *x = vol;
            }
        }
        let mask = o.n - 1;
        let groups = m.div_ceil(4);
        for g in 0..groups {
            for c in 0..4 {
                xs[4 * g + c] = lanes[c];
                lanes[c] += fv;
            }
        }
        for k in 0..m {
            let x = xs[k];
            let ii = x as i32;
            let fr = x - ii as f32;
            let i = (ii as usize) & mask;
            let (t0, t1) = (t[i], t[i + 1]);
            buf[k] = (t0 + (t1 - t0) * fr) * vols[k];
        }
        o.cur_vol = vol;
        o.phi += m as f64 * o.inc as f64;
    }

    /// The per-sample operators (FM / RM, noise, pluck) of one voice.
    fn per_sample(p: &Patch, bands: &[BandTable], v: &mut Voice, ps: &[usize], m: usize, bufs: &mut [Vec<f32>; 6], lcg: &mut U32) {
        let mut phi = [0f64; 6];
        let mut inc = [0f64; 6];
        let (mut fmacc, mut rmacc, mut md, mut cur) = ([0f32; 6], [0f32; 6], [0f32; 6], [0f32; 6]);
        for u in 0..6 {
            let o = &v.ops[u];
            phi[u] = o.phi;
            inc[u] = o.inc as f64;
            fmacc[u] = o.fmacc;
            rmacc[u] = o.rmacc;
            md[u] = o.md;
            cur[u] = o.cur_vol;
        }
        let mut s_lcg = *lcg;
        let tables: [&[f32]; 6] = std::array::from_fn(|u| Self::table(p, bands, u, v.ops[u].table));
        for k in 0..m {
            for &u in ps {
                let o = &mut v.ops[u];
                let mask = o.n.wrapping_sub(1);
                let mut w;
                if o.pluck {
                    w = Self::pluck_sample(o);
                } else {
                    let t = tables[u];
                    let fmod = fmacc[u] as f64 * md[u] as f64;
                    let ph = phi[u];
                    phi[u] = inc[u] + ph;
                    let x = ph + fmod;
                    fmacc[u] = 0.0;
                    let fl = rne(x - 0.5);
                    let i = ((fl as i64) as usize) & mask;
                    let t0 = t[i] as f64;
                    w = t0 + (t[i + 1] as f64 - t0) * (x - fl);
                }
                if o.noise_on {
                    s_lcg = s_lcg.wrapping_mul(0x808_8405).wrapping_add(1);
                    w = w * o.n10c as f64 + (s_lcg as f64 * o.n108 as f64 - o.n110 as f64);
                }
                let prev = rmacc[u] as f64;
                let mdv = md[u];
                rmacc[u] = mdv;
                md[u] = ff(mdv as f64 + o.mod_inc as f64);
                w *= (1.0 + prev) - mdv as f64;
                for r in 0..o.nrm {
                    let t = o.rm_t[r];
                    rmacc[t] = ff((o.rm_a[r] as f64 * w + o.rm_b[r] as f64) * rmacc[t] as f64);
                }
                let vv = cur[u] as f64 + o.vol_inc as f64;
                w *= vv;
                cur[u] = vv as f32;
                bufs[u][k] = w as f32;
                for f in 0..o.nfm {
                    let t = o.fm_t[f];
                    fmacc[t] = ff(o.fm_amt[f] as f64 * w + fmacc[t] as f64);
                }
            }
        }
        *lcg = s_lcg;
        for u in 0..6 {
            let o = &mut v.ops[u];
            o.phi = phi[u];
            o.fmacc = fmacc[u];
            o.rmacc = rmacc[u];
            o.md = md[u];
            o.cur_vol = cur[u];
        }
    }

    fn pluck_sample(o: &mut OpV) -> f64 {
        let mut st0 = o.p168 as f64;
        let s = o.p154 as u64 + o.p160 as u64;
        let carry = (s >> 32) as i64;
        o.p154 = s as U32;
        let cnt = o.p164 + o.p15c + carry;
        if cnt != 0 {
            let (a, b) = (o.pa as f64, o.pb as f64);
            for _ in 0..cnt {
                o.p16c = st0 as f32;
                let val = o.pbuf[o.pptr] as f64;
                let y = val * a + o.p148 as f64 * b;
                o.pbuf[o.pptr] = y as f32;
                o.p148 = y as f32;
                o.pptr += 1;
                if o.pptr >= o.plen {
                    o.pptr = 0;
                }
                st0 = val;
            }
            o.p168 = st0 as f32;
            o.p164 = 0;
        }
        o.p16c as f64 + (st0 - o.p16c as f64) * (o.p154 as f64 * 2.3283064365386963e-10)
    }

    // ------------------------------------------------------------------ CENTER / DECLICK, filters, output

    fn post_ops(&mut self, p: &Patch, v: &mut Voice, m: usize, pos: usize) {
        for u in 0..6 {
            let o = &mut v.ops[u];
            if !o.active {
                continue;
            }
            let x = &mut self.ob[u][..m];
            if o.dc {
                let (mut s, mut vv) = (o.dcs, o.dcv);
                for y in x.iter_mut() {
                    let xi = *y as f64;
                    vv += (xi - s) * o.dck1;
                    s += vv;
                    vv *= o.dck2;
                    *y = (xi - s) as f32;
                }
                o.dcs = s;
                o.dcv = vv;
            }
            if o.dk_n > 0 {
                o.dk_n -= m as i32;
                let cnt = if o.dk_n >= 0 { m as i32 } else { m as i32 + o.dk_n } as usize;
                let (mut y, mut c) = (o.dk_y, o.dk_c);
                for xv in x.iter_mut().take(cnt) {
                    y += c * (*xv - y);
                    *xv = y;
                    c += o.dk_i;
                }
                o.dk_y = y;
                o.dk_c += o.dk_i * cnt as f32;
            }
        }
        self.filters_sub(p, v, m);
        let mx = v.pan_max * v.uvol;
        for u in 0..6 {
            let o = &mut v.ops[u];
            if o.active && o.pan.out_gain != 0.0 {
                Self::mix(&self.ob[u][..m], &mut self.ml[pos..pos + m], &mut self.mr[pos..pos + m], mx, &mut o.pan.pl, o.pan.l, &mut o.pan.pr, o.pan.r);
            }
        }
        for k in 0..3 {
            let f = &mut v.filts[k];
            if f.active && f.pan.out_gain != 0.0 {
                Self::mix(&self.fbuf[k][..m], &mut self.ml[pos..pos + m], &mut self.mr[pos..pos + m], mx, &mut f.pan.pl, f.pan.l, &mut f.pan.pr, f.pan.r);
            }
        }
        for u in 0..6 {
            let o = &mut v.ops[u];
            if o.active && o.pan.fx_gain != 0.0 {
                Self::mix(&self.ob[u][..m], &mut self.fl[pos..pos + m], &mut self.fr[pos..pos + m], mx, &mut o.pan.pfl, o.pan.fl, &mut o.pan.pfr, o.pan.fr);
            }
        }
        for k in 0..3 {
            let f = &mut v.filts[k];
            if f.active && f.pan.fx_gain != 0.0 {
                Self::mix(&self.fbuf[k][..m], &mut self.fl[pos..pos + m], &mut self.fr[pos..pos + m], mx, &mut f.pan.pfl, f.pan.fl, &mut f.pan.pfr, f.pan.fr);
            }
        }
    }

    /// Gains ramped over the sub-block and added to the bus.
    #[allow(clippy::too_many_arguments)]
    fn mix(buf: &[f32], out_l: &mut [f32], out_r: &mut [f32], mx: f32, pl: &mut f32, l: f32, pr: &mut f32, r: f32) {
        let (mut gl, inc_l, nl) = ramp_out(*pl, l, buf.len(), mx);
        let (mut gr, inc_r, nr) = ramp_out(*pr, r, buf.len(), mx);
        *pl = nl;
        *pr = nr;
        if inc_l == 0.0 && inc_r == 0.0 {
            if gl != 0.0 || gr != 0.0 {
                for k in 0..buf.len() {
                    out_l[k] += buf[k] * gl;
                    out_r[k] += buf[k] * gr;
                }
            }
            return;
        }
        for k in 0..buf.len() {
            out_l[k] = buf[k] * gl + out_l[k];
            out_r[k] = buf[k] * gr + out_r[k];
            gr += inc_r;
            gl += inc_l;
        }
    }

    fn filters_sub(&mut self, p: &Patch, v: &mut Voice, m: usize) {
        for k in 0..3 {
            if !v.filts[k].active {
                continue;
            }
            let u = 6 + k;
            {
                let f = &v.filts[k];
                let x = &mut self.xin[..m];
                for i in 0..f.nin {
                    let j = f.in_src[i];
                    let src: &[f32] = if j < 6 { &self.ob[j] } else { &self.fbuf[j - 6] };
                    let g = f.in_g[i];
                    if i == 0 {
                        for s in 0..m {
                            x[s] = src[s] * g;
                        }
                    } else {
                        for s in 0..m {
                            x[s] += src[s] * g;
                        }
                    }
                }
            }
            // the volume articulator ramped over the sub-block
            let (start, inc, np) = ramp_out(v.filts[k].vprev, v.out(u, 1), m, v.ramp_max);
            v.filts[k].vprev = np;
            if inc == 0.0 {
                if start != 1.0 {
                    for x in self.xin[..m].iter_mut() {
                        *x *= start;
                    }
                }
            } else {
                lane_ramp(start, inc, m, &mut self.gains);
                for s in 0..m {
                    self.xin[s] *= self.gains[s];
                }
            }
            let ga = [v.out(u, 4) as f64, v.out(u, 5) as f64, v.out(u, 6) as f64];
            let (cut, res) = (v.out(u, 2) as f64, v.out(u, 3) as f64);
            let ramp_max = v.ramp_max;
            let y = &mut self.fbuf[k];
            filter_seg(&self.fdef[k], &mut v.filts[k].st, &mut self.fw, &self.xin[..m], cut, res, ga, ramp_max, &mut y[..m]);
            if p.ws_on[k] {
                let ws_mix = p.s.units[u].p[8] as f32 * ff(1.0 / 128.0);
                let ws_pre = p.s.units[u].p[7] as f32 * ff(1.0 / 128.0);
                let tgt = ff(((v.out(u, 7) * ws_mix) as f64).clamp(0.0, 1.0));
                let f = &mut v.filts[k];
                if !f.ws_prev_set {
                    f.ws_prev_set = true;
                    f.ws_prev = tgt;
                }
                let (cur, wi, nw) = ramp_out(f.ws_prev, tgt, m, ramp_max);
                f.ws_prev = nw;
                // (interpolated: the plugin's byte +0x5F18, or a render)
                let interp = p.s.b5f18 != 0;
                waveshape(&y[..m], &p.shaper[k], p.shaper_n[k], p.ws_uni[k], ws_pre, interp, &mut self.sh[..m]);
                if wi == 0.0 {
                    if cur == 1.0 {
                        y[..m].copy_from_slice(&self.sh[..m]);
                    } else if cur != 0.0 {
                        for s in 0..m {
                            y[s] = y[s] * (1.0 - cur) + self.sh[s] * cur;
                        }
                    }
                } else {
                    lane_ramp(1.0 - cur, -wi, m, &mut self.gains);
                    let mut g = cur;
                    for s in 0..m {
                        let yy = y[s] * self.gains[s];
                        y[s] = self.sh[s] * g + yy;
                        g += wi;
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ one voice over n samples

    fn render_voice(&mut self, p: &Patch, vi: usize, n: usize) {
        let mut v = std::mem::take(&mut self.pool[vi]);
        if v.state < 10 {
            let mut q = 0;
            while q < n {
                if v.tcnt <= 0 {
                    let first = v.tcnt < 0;
                    v.tcnt = v.tick;
                    if first && v.grid_tcnt > 0 {
                        v.tcnt = v.grid_tcnt; // the held voice's tick grid (GLOBAL envelope)
                    }
                    Self::tick_voice(p, &mut v, first);
                    for s in 0..v.nslaves {
                        Self::tick_voice(p, &mut self.pool[v.slaves[s]], first);
                    }
                }
                let m = (v.tcnt as usize).min(n - q);
                self.render_sub(p, &mut v, m, q);
                q += m;
                v.tcnt -= m as i32;
            }
            Self::end_check(&mut v);
        }
        self.pool[vi] = v;
    }

    fn end_check(v: &mut Voice) {
        if v.state < 9 {
            return;
        }
        let sounding = v.ops.iter().any(|o| o.active && o.pan.sounding()) || v.filts.iter().any(|f| f.active && f.pan.sounding());
        if !sounding {
            v.state = 10;
        }
    }

    fn render_sub(&mut self, p: &Patch, v: &mut Voice, m: usize, pos: usize) {
        let mut lcg = v.lcg;
        if v.nslaves > 0 {
            // OSC grouping: the unison voices' operator outputs summed into the master's buffers
            for s in 0..v.nslaves {
                let si = v.slaves[s];
                let mut sv = std::mem::take(&mut self.pool[si]);
                self.render_ops(p, &mut sv, m, &mut lcg);
                for u in 0..6 {
                    if !sv.ops[u].active {
                        continue;
                    }
                    let (a, b) = (&mut self.acc[u], &self.ob[u]);
                    if sv.slot6 {
                        for k in 0..m {
                            a[k] += b[k] * sv.w34;
                        }
                    } else {
                        for k in 0..m {
                            a[k] = b[k] * sv.w34;
                        }
                    }
                }
                self.pool[si] = sv;
            }
            self.render_ops(p, v, m, &mut lcg);
            for u in 0..6 {
                if !v.ops[u].active {
                    continue;
                }
                let (a, b) = (&self.acc[u], &mut self.ob[u]);
                for k in 0..m {
                    b[k] = a[k] + b[k] * v.w34;
                }
            }
        } else {
            self.render_ops(p, v, m, &mut lcg);
        }
        v.lcg = lcg;
        self.post_ops(p, v, m, pos);
    }

    // ------------------------------------------------------------------ voice management

    fn free_voice_obj(&mut self, vi: usize) {
        let mut v = std::mem::take(&mut self.pool[vi]);
        for o in v.ops.iter_mut() {
            Self::release_table(&mut self.bands, o);
        }
        for s in 0..v.nslaves {
            self.free_voice_obj(v.slaves[s]);
        }
        v.nslaves = 0;
        v.used = false;
        v.state = 0;
        self.pool[vi] = v;
    }

    /// FL's kill: state 9 on the voice, all its articulators and its unison chain.
    fn kill_voice(&mut self, vi: usize) {
        let v = &mut self.pool[vi];
        v.state = 9;
        for a in v.arts.iter_mut() {
            a.env.stage = 9;
            a.lfo.env.stage = 9;
        }
        for o in v.ops.iter_mut() {
            o.pan.l = 0.0;
            o.pan.r = 0.0;
            o.pan.fl = 0.0;
            o.pan.fr = 0.0;
        }
        for f in v.filts.iter_mut() {
            f.pan.l = 0.0;
            f.pan.r = 0.0;
            f.pan.fl = 0.0;
            f.pan.fr = 0.0;
        }
        let (n, slaves) = (v.nslaves, v.slaves);
        for &s in &slaves[..n] {
            self.kill_voice(s);
        }
    }

    fn count_free(&self) -> usize {
        self.pool.iter().filter(|v| !v.used).count()
    }

    /// Hard-frees the oldest group (pool exhausted).
    fn steal_oldest(&mut self) {
        let Some(g) = self.act.iter().map(|&v| self.pool[v].group).min() else { return };
        let mut i = 0;
        while i < self.act.len() {
            let vi = self.act[i];
            if self.pool[vi].group == g {
                self.free_voice_obj(vi);
                self.act.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// The unison voices of a note, in creation order.
    fn unison_params(&self, p: &Patch, res: &mut [Uni; 18]) -> usize {
        let s = &p.s;
        let n = s.mget(173).clamp(1, 9);
        let pan = self.mval(p, 174);
        let volk = self.mval(p, 175) as f32 * ff(1.0 / 128.0);
        let pit = self.mval(p, 176);
        let sub = s.mget(177);
        let phk = self.mval(p, 178) as f32 * ff(1.0 / 128.0);
        let ev = self.mval(p, 179);
        let alt = s.b4f7at(8);
        let px = (pit as f32 * ff(1.0 / 256.0)) as f64;
        let dd = if alt == 0 { fd((px * 11f64.ln()).exp() - 1.0) * 5.0 * LN2_1200 } else { fd((px * 41f64.ln()).exp() - 1.0) * 1.875 * LN2_1200 };
        let d = ff(dd);
        let mut w = ff(1.0 / n as f64);
        if n > 1 {
            w = ff(1.0 - fd(((1.0 - w as f64) * 3f64.ln()).exp() - 1.0) * fd(0.5));
        }
        let mut ws = [w, 0.0];
        let mut nw = 1;
        if sub != 0 {
            let sk = sub as f32 * ff(1.0 / 128.0);
            ws = [w * (1.0 - sk), w * sk];
            nw = 2;
        }
        let mut count = 0;
        for pas in 0..nw {
            for e in 0..n {
                let wv = ws[pas];
                let mut u = Uni::default();
                if n == 1 {
                    u = Uni { pan: 0.5, vol: wv, det: 1.0, phase: 0.0, x: 0.5, envvar: ff(1.0 / 128.0), sub: false };
                } else {
                    u.phase = (e as f32 / n as f32) * phk;
                    let b3 = e as f32 / (n - 1) as f32;
                    u.x = b3 as f64;
                    let x = b3 * 2.0 - 1.0;
                    let u50 = x * ff(1.0 / 256.0);
                    u.pan = ff((u50 * pan as f32) as f64 + 0.5);
                    let ax = x.abs();
                    let u58 = if alt != 0 && n == 2 { wv } else { (wv * 2.0) * (1.0 - ax) };
                    u.vol = wv * volk + u58 * (1.0 - volk);
                    let mut sx = ax;
                    if e & 1 != 0 {
                        sx = -sx;
                    }
                    if alt != 0 && (n & 1) != 0 && n < 2 * e {
                        sx = -sx;
                    }
                    let row = &UNI_DET[if (0..4).contains(&alt) { alt as usize } else { 0 }];
                    let x4c = sx * ff(row[(e as usize + pas) % 9]);
                    u.det = ff(((x4c * d) as f64).exp());
                    if alt == 3 {
                        let p2 = (phk * phk) as f64;
                        let mut dv = p2 * p2;
                        dv = dv * (u.det * 100000.0) as f64 * dv;
                        if pas > 0 {
                            dv *= 0.5;
                        }
                        u.phase = if dv.abs() < 4503599627370496.0 { ff(dv - dv.trunc()) } else { 0.0 };
                    }
                    u.envvar = ff(((ax as f64 - 0.5) * ev as f64 * fd(UNI_ENV[(e as usize + pas) % 9]) * fd(1.0 / 128.0) + 1.0) * fd(1.0 / 128.0));
                }
                if pas > 0 {
                    u.det *= 0.5;
                    u.sub = true;
                }
                res[count] = u;
                count += 1;
            }
        }
        count
    }

    /// Starts a note.
    pub fn note_on(&mut self, note: &NoteParams) {
        let Some(p) = self.p.clone() else { return };
        let s = &p.s;
        let key = note.key.round() as i32;
        // MONO KEY: kills the same key's voices that are not finishing
        if (s.mget(197) >> 24) & 0xff != 0 {
            for i in 0..self.act.len() {
                let vi = self.act[i];
                if self.pool[vi].key == key && self.pool[vi].state < 9 {
                    self.kill_voice(vi);
                }
            }
        }
        let mut ups = [Uni::default(); 18];
        let nu = self.unison_params(&p, &mut ups);
        while self.count_free() < nu && !self.act.is_empty() {
            self.steal_oldest();
        }
        if self.count_free() < nu {
            return;
        }
        let grouped = s.b4f4 != 0 && (s.mget(173) >= 2 || s.mget(177) > 0);
        let cur_pitch = ff(100.0 * note.key as f64 + note.cents as f64 - 6000.0) + ff((self.mval(&p, 2) * 100) as f64);
        let pflag = self.porta_flag(&p);
        let porta = self.has_last_pitch && pflag != 0;
        let nt = NoteCtx { vel: note.velocity, relvel: 1.0, fvol: 1.0, fpan: note.pan, porta, porta_key: porta && s.b4f7at(3) != 0, porta_d: if porta { self.last_pitch - cur_pitch } else { 0.0 }, porta_key_pitch: self.last_pitch };
        self.group_serial += 1;
        let group = self.group_serial;
        for &vi in &self.act {
            let v = &mut self.pool[vi];
            if v.age < 0x4FFF_FFFF {
                v.age += 1;
            }
        }
        let mut created = [0usize; 18];
        for j in 0..nu {
            let mut u = ups[j];
            let mut w34 = 1.0f32;
            if grouped {
                w34 = u.vol;
                u.pan = 0.5;
            }
            let Some(vi) = self.pool.iter().position(|v| !v.used) else { return };
            let mut v = std::mem::take(&mut self.pool[vi]);
            v.used = true;
            v.group = group;
            v.age = 0;
            v.key = key;
            v.note_pan = note.pan;
            v.fcut = 0.0;
            v.fres = 0.0;
            v.init_vol = ((11f64.powf(1.28 * (note.velocity as f64).clamp(0.0, 1.0)) - 1.0) / 10.0) as f32;
            self.setup_voice(&p, &mut v, &nt, &u, note.key, note.cents);
            v.w34 = w34;
            self.pool[vi] = v;
            created[j] = vi;
        }
        self.last_pitch = cur_pitch;
        self.has_last_pitch = true;
        if grouped {
            let m = created[0];
            {
                let mv = &mut self.pool[m];
                mv.w34 = mv.uvol;
                mv.uvol = 1.0;
            }
            for (j, &si) in created.iter().enumerate().take(nu).skip(1) {
                let sv = &mut self.pool[si];
                sv.w34 = sv.uvol;
                sv.slot6 = j > 1;
                sv.lcg_owner = Some(m);
                let mv = &mut self.pool[m];
                mv.slaves[mv.nslaves] = si;
                mv.nslaves += 1;
            }
            self.act.push(m);
        } else {
            self.act.extend_from_slice(&created[..nu]);
        }
    }

    fn release_voice(&mut self, vi: usize) {
        let p = self.p.clone().expect("patch");
        let v = &mut self.pool[vi];
        if v.state < 5 {
            v.state = 5;
        }
        for (i, a) in v.arts.iter_mut().enumerate() {
            a.release(&p.arts[i]);
        }
        v.age = 0x4FFF_FFFF;
        let (n, slaves) = (v.nslaves, v.slaves);
        for &s in &slaves[..n] {
            self.release_voice(s);
        }
    }

    /// Releases the held notes of a key.
    pub fn release_key(&mut self, key: i32) {
        for i in 0..self.act.len() {
            let vi = self.act[i];
            if self.pool[vi].key == key && self.pool[vi].state < 5 {
                self.release_voice(vi);
            }
        }
    }

    /// Releases every held note.
    pub fn release_all(&mut self) {
        for i in 0..self.act.len() {
            let vi = self.act[i];
            if self.pool[vi].state < 5 {
                self.release_voice(vi);
            }
        }
    }

    /// Every voice ramps out (FL's kill).
    pub fn kill_all(&mut self) {
        for i in 0..self.act.len() {
            self.kill_voice(self.act[i]);
        }
    }

    fn retune(&mut self, vi: usize) {
        let bend = self.bend;
        let v = &mut self.pool[vi];
        v.pitch = v.note_pitch + v.tune + bend;
        for u in 0..6 {
            if v.ops[u].active {
                v.ops[u].freq = Self::op_freq(v, &v.ops[u]);
            }
        }
    }

    /// The per-key tuning (cents) of a key's sounding voices.
    pub fn set_key_tuning(&mut self, key: i32, cents: f32) {
        for i in 0..self.act.len() {
            let vi = self.act[i];
            if self.pool[vi].key != key || self.pool[vi].state >= 5 {
                continue;
            }
            let (n, slaves) = (self.pool[vi].nslaves, self.pool[vi].slaves);
            for &w in std::iter::once(&vi).chain(&slaves[..n]) {
                self.pool[w].tune = cents;
                self.retune(w);
            }
        }
    }

    /// The pitch bend (cents) of every voice.
    pub fn set_bend(&mut self, cents: f32) {
        if cents == self.bend {
            return;
        }
        self.bend = cents;
        for i in 0..self.act.len() {
            let vi = self.act[i];
            let (n, slaves) = (self.pool[vi].nslaves, self.pool[vi].slaves);
            for &w in std::iter::once(&vi).chain(&slaves[..n]) {
                self.retune(w);
            }
        }
    }

    /// An override of a main-block value (the device's parameters); the sounding voices take the
    /// master level, the LFO level and the Mod X / Y map positions at once.
    pub fn set_main_value(&mut self, index: i32, value: i32) {
        if !(0..OV_LEN as i32).contains(&index) || self.ov[index as usize] == value {
            return;
        }
        self.ov[index as usize] = value;
        let Some(p) = self.p.clone() else { return };
        for i in 0..self.act.len() {
            let vi = self.act[i];
            let (n, slaves) = (self.pool[vi].nslaves, self.pool[vi].slaves);
            for &w in std::iter::once(&vi).chain(&slaves[..n]) {
                let mut v = std::mem::take(&mut self.pool[w]);
                match index {
                    0 => v.master = g_curve(value, 128),
                    1 => {
                        for a in v.arts.iter_mut() {
                            a.lfodepth = g_curve(value, 128) as f64;
                        }
                    }
                    190 | 191 => {
                        for k in 0..NUM_ARTS {
                            let mut a = v.arts[k];
                            self.art_tabs(&p, &p.arts[k], &mut a, v.fcut, v.fres);
                            v.arts[k] = a;
                        }
                    }
                    _ => {}
                }
                self.pool[w] = v;
            }
        }
    }

    /// An override of the PORTA button (None: the patch's).
    pub fn set_porta(&mut self, on: Option<bool>) {
        self.porta_ov = on.map_or(i32::MIN, i32::from);
    }

    // ------------------------------------------------------------------ one host block

    fn render_block(&mut self, left: &mut [f32], right: &mut [f32], final_vol: f32, final_pan: f32) {
        let Some(p) = self.p.clone() else { return };
        let hb = left.len();
        let nv = hb * self.kk;
        // nothing sounding and the effects silent for 2 s: only the running time advances
        if self.act.is_empty() && self.silent_out > (2.0 * self.fs) as i64 {
            self.counter += nv as i64;
            for i in 0..NUM_ARTS {
                if self.glfo_on[i] {
                    self.glfo_phase[i] = self.glfo_phase[i].wrapping_add(rnd(nv as f64 / self.tick as f64 * self.lfo_inc[i] as f64) as u64 as U32);
                }
            }
            self.fx_tail = 0;
            if self.post.has_chorus {
                self.post.chorus.advance(nv >> (self.order - self.post.fo));
            }
            return;
        }
        self.ml[..nv].fill(0.0);
        self.mr[..nv].fill(0.0);
        self.fl[..nv].fill(0.0);
        self.fr[..nv].fill(0.0);
        let link = p.s.b4f7at(5) != 0;
        // the voices draw from the noise generator one after the other (last to first, a whole block each)
        let mut seq = self.noise;
        for i in (0..self.act.len()).rev() {
            let vi = self.act[i];
            let (fv, fpan, n, slaves) = {
                let v = &self.pool[vi];
                (if link { final_vol * v.init_vol } else { final_vol }, final_pan + v.note_pan, v.nslaves, v.slaves)
            };
            {
                let v = &mut self.pool[vi];
                v.fvol = fv;
                v.fpan = fpan;
            }
            for &s in &slaves[..n] {
                self.pool[s].fvol = fv;
                self.pool[s].fpan = fpan;
            }
            if self.pool[vi].state >= 10 {
                continue;
            }
            self.pool[vi].lcg = seq;
            let mut draws = self.pool[vi].noise_ops;
            for &s in &slaves[..n] {
                draws += self.pool[s].noise_ops;
            }
            seq = lcg_jump(seq, nv as u64 * draws);
        }
        self.noise = seq;
        for i in (0..self.act.len()).rev() {
            let vi = self.act[i];
            self.render_voice(&p, vi, nv);
        }
        let any_voice = !self.act.is_empty();
        let mut i = 0;
        while i < self.act.len() {
            let vi = self.act[i];
            if self.pool[vi].state >= 10 {
                self.free_voice_obj(vi);
                self.act.remove(i);
            } else {
                i += 1;
            }
        }
        self.counter += nv as i64;
        for i in 0..NUM_ARTS {
            if self.glfo_on[i] {
                self.glfo_phase[i] = self.glfo_phase[i].wrapping_add(rnd(nv as f64 / self.tick as f64 * self.lfo_inc[i] as f64) as u64 as U32);
            }
        }
        if any_voice {
            self.fx_tail = self.tail_len;
        } else {
            self.fx_tail = (self.fx_tail - nv as i64).max(0);
        }
        let fx_active = self.fx_tail > 0;
        for i in 0..nv {
            self.mdl[i] = self.ml[i] as f64;
            self.mdr[i] = self.mr[i] as f64;
            self.fdl[i] = self.fl[i] as f64;
            self.fdr[i] = self.fr[i] as f64;
        }
        self.post.process(&mut self.mdl, &mut self.mdr, &mut self.fdl, &mut self.fdr, nv, fx_active);
        let mut silent = true;
        for i in 0..hb {
            left[i] += self.mdl[i] as f32;
            right[i] += self.mdr[i] as f32;
            silent = silent && self.mdl[i].abs() < 1e-10 && self.mdr[i].abs() < 1e-10;
        }
        self.silent_out = if silent && self.act.is_empty() { self.silent_out + hb as i64 } else { 0 };
    }

    /// Adds the next samples to left / right. `final_vol` / `final_pan` are FL's Final.Vol / Pan.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32], final_vol: f32, final_pan: f32) {
        if self.p.is_none() {
            return;
        }
        let n = left.len().min(right.len());
        let mut pos = 0;
        while pos < n {
            let hb = (n - pos).min(self.max_block);
            self.render_block(&mut left[pos..pos + hb], &mut right[pos..pos + hb], final_vol, final_pan);
            pos += hb;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saved states come from project files: extreme values must neither allocate huge
    /// buffers nor hang.
    #[test]
    fn hostile_state_stays_bounded() {
        let fxrate = 4.0 * 44100.0;
        let limit = (fxrate * MAX_FX_SECS) as usize + 4096;
        for v in [i32::MAX, i32::MIN, -1, 0, 1 << 20] {
            let rec = DelayRec { fb: v, time: v, off: v, vol: v, mode: 0, tempo: 0, serial: 0, on: 1 };
            for tempo in [0, 1] {
                let d = Delay::build(&DelayRec { tempo, ..rec }, fxrate, 512, 140.0, false);
                assert!(d.bl.len() <= 2 * limit, "delay {v}: {}", d.bl.len());
            }
            let c = Chorus::build(&[v; 7], fxrate, 512);
            assert!(c.hl.len() <= 2 * limit && c.taps.len() <= 2 * MAX_CHORUS_VOICES as usize, "chorus {v}");
            for tempo in [0, 1] {
                let r = Reverb::build(&[v; 9], tempo, fxrate, 140.0);
                assert!(r.pre.len() <= limit && r.buf.iter().all(|b| b.len() <= limit), "reverb {v}");
            }
        }
    }
}
