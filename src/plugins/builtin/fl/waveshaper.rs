// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bend: a curve wave shaper compatible with FL Studio's Fruity WaveShaper. Ported from LYNX
//! SHARE (src/core/FruityShapers.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a
//! clean-room rebuild. The curve (FL's map: points with a segment shape and a tension) is the
//! device's data block, in FL's own saved layout; the kernels run in f64 where FL used the x87.

use super::i32_at;
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const MAX_BLOCK: usize = 512;
const MAX_ORDER: usize = 4;
const EPS: f64 = 5.960464477539063e-08;

fn pre_gain(raw: f32) -> f32 {
    let s0 = raw * 0.0078125;
    ((s0 as f64 * 4f64.ln()).exp() - 1.0) as f32 / 3.0
}

/// FL's level law L11 for the post gain (0..128, 128 = 1 exactly).
fn post_gain(raw: i32) -> f32 {
    let n = raw as f32 * 0.0078125;
    if n == 1.0 {
        return 1.0;
    }
    (((n * 2.397_895_3) as f64).exp() - 1.0) as f32 * 0.1
}

fn db(g: f64) -> String {
    if g <= 0.0 {
        "-inf dB".into()
    } else {
        format!("{:+.1} dB", 20.0 * g.log10())
    }
}

const P: &[ParamDesc] = &[
    text("Pre amp", 64.0, 192.0, 128.0, |v| db(pre_gain(v.round()) as f64)),
    text("Mix", 0.0, 128.0, 128.0, |v| format!("{}%", (v as f64 * 100.0 / 128.0).round() as i32)),
    text("Post gain", 0.0, 128.0, 128.0, |v| db(post_gain(v.round() as i32) as f64)),
    choice("Oversampling", &["Off", "x2", "x4", "x8", "x16"], 0.0),
    toggle("HQ", false),
    toggle("Smooth", false),
    toggle("Center", false),
    toggle("Unipolar", false),
];

pub static BEND: Desc = Desc {
    id: "karvus.bend",
    name: "Bend",
    category: "Glitch",
    instrument: false,
    help: "Wave shaper: the input level is read through a drawn curve (bipolar or unipolar), with oversampling, interpolation (HQ), smoothed gains and a DC centre. Also plays the matching effect of imported .flp projects, with their curves.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Bend::new()),
};

/// One map point: the time from the previous point (the map spans 1), the level 0..1, the
/// tension and the segment shape.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WsPoint {
    pub dt: f32,
    pub y: f32,
    pub tension: f32,
    pub mode: u8,
}

/// FL's saved WaveShaper state, after its load-time normalisation of the map.
#[derive(Clone, Debug, Default)]
pub struct WsState {
    pub pre: i32,
    pub mix: i32,
    pub post: i32,
    pub oversampling: i32,
    pub unipolar: bool,
    pub center: bool,
    pub hq: bool,
    pub smooth: bool,
    pub points: Vec<WsPoint>,
}

fn f32_at(d: &[u8], o: usize) -> Option<f32> {
    Some(f32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?))
}

fn f64_at(d: &[u8], o: usize) -> Option<f64> {
    Some(f64::from_le_bytes(d.get(o..o + 8)?.try_into().ok()?))
}

pub fn parse(d: &[u8]) -> Option<WsState> {
    // version (low word 3; high word = layout 2..4), pre / mix / post, unipolar, centre,
    // oversampling, the map (kind, version, points, a 20-byte trailer), then later options
    if d.len() < 34 {
        return None;
    }
    let mut v = i32_at(d, 0)? as u32;
    if v as i32 > 0x40003 {
        return None;
    }
    if v > 0xffff {
        v >>= 16;
    }
    let mut s = WsState { pre: i32_at(d, 4)?, mix: i32_at(d, 8)?, post: i32_at(d, 12)?, unipolar: d[16] != 0, center: d[17] != 0, oversampling: i32_at(d, 18)?, ..Default::default() };
    let mut o = 22;
    let map_version = i32_at(d, o + 4)?;
    let n = i32_at(d, o + 8)?;
    o += 12;
    // map versions: 0 = f32 dt, level, tension (12 bytes); 1 = the same + mode (16);
    // 2..3 = f64 dt, level, f32 tension, mode (24)
    let size = if map_version >= 2 { 24 } else if map_version == 1 { 16 } else { 12 };
    if !(0..=3).contains(&map_version) || !(0..=100000).contains(&n) || d.len() < o + size * n as usize + 20 {
        return None;
    }
    let mut prev = 0.0f32;
    for _ in 0..n {
        let wide = map_version >= 2;
        let dt = if wide { f64_at(d, o)? as f32 } else { f32_at(d, o)? };
        let mut y = if wide { f64_at(d, o + 8)? as f32 } else { f32_at(d, o + 4)? };
        if y.is_nan() {
            y = prev;
        }
        prev = y;
        let tension = f32_at(d, o + if wide { 16 } else { 8 })?;
        let mode = if wide { d[o + 20] } else if map_version == 1 { d[o + 12] } else { 0 };
        s.points.push(WsPoint { dt, y, tension, mode });
        o += size;
    }
    o += 20;
    if v > 1 && d.len() >= o + 4 {
        o += 4; // the editor's step flag
    }
    if v > 2 && d.len() > o {
        s.hq = d[o] != 0;
        o += 1;
    }
    if v > 3 && d.len() > o {
        s.smooth = d[o] != 0;
    }
    // the map spans exactly 1: a point at 0 if the first starts later, every dt scaled by 1/total
    let pts = &mut s.points;
    if pts.first().is_some_and(|p| p.dt > 0.0) {
        let y = pts[0].y;
        pts.insert(0, WsPoint { dt: 0.0, y, tension: 0.0, mode: 0 });
    }
    let total: f64 = pts.iter().map(|p| p.dt as f64).sum();
    if total > 0.0 {
        let f = 1.0 / total;
        if f != 1.0 {
            for p in pts.iter_mut() {
                p.dt = (p.dt as f64 * f) as f32;
            }
        }
    } else {
        let y = pts.last().map_or(0.0, |p| p.y);
        pts.push(WsPoint { dt: 1.0, y, tension: 0.0, mode: 0 });
    }
    Some(s)
}

/// The device parameters of a saved state, in plain units.
pub fn waveshaper_params(d: &[u8]) -> Option<Vec<f32>> {
    let s = parse(d)?;
    let b = |x: bool| x as i32 as f32;
    Some(vec![s.pre.clamp(64, 192) as f32, s.mix.clamp(0, 128) as f32, s.post.clamp(0, 128) as f32, s.oversampling.clamp(0, 4) as f32, b(s.hq), b(s.smooth), b(s.center), b(s.unipolar)])
}

// ------------------------------------------------------------------------------ the map evaluator

#[derive(Clone, Copy, Default)]
struct Pt {
    dt: f32,
    y: f32,
    t: f32,
    mode: u8,
    sign: i32,
    k: f32,
    ilk: f32,
    l: f32,
    p4: f32,
    p5: f32,
    p6: f32,
}

fn step_count(p: &Pt) -> i32 {
    if !(3..=6).contains(&p.mode) {
        return -1;
    }
    let a = (1.0 - (p.t as f64).abs() * 0.6) as f32;
    let e = ((a as f64 * 1000001f64.ln()).exp() - 1.0) as f32;
    let mut n = (e as f64 * 0.001).round_ties_even() as i32;
    if p.mode == 3 && p.t >= 0.0 {
        n += 1;
    }
    n
}

fn prepare_smooth(pts: &mut [Pt], i: usize) {
    let n = pts.len();
    let p = pts[i];
    let h = if (p.dt as f64) > EPS { p.dt as f64 } else { EPS };
    let y1 = p.y as f64;
    let y0 = if i >= 1 { pts[i - 1].y as f64 } else { y1 };
    let (mut rp, mut ypp) = (1.0, y0);
    if i >= 1 && pts[i - 1].mode == 10 {
        rp = pts[i - 1].dt as f64 / h;
        if i >= 2 {
            ypp = pts[i - 2].y as f64;
        }
    }
    let (mut rn, mut yn) = (1.0, y1);
    if i + 1 < n && pts[i + 1].mode == 10 {
        rn = pts[i + 1].dt as f64 / h;
        yn = pts[i + 1].y as f64;
    }
    let d = y1 - y0;
    let p = &mut pts[i];
    if d.abs() < EPS {
        p.sign = 2;
        return;
    }
    let (a, b) = ((ypp - y0) / d, (yn - y0) / d);
    let rp = rp.max(EPS);
    let rn = rn.max(EPS);
    let (sr, s, sl) = (((b - 1.0) / rn) as f32, 1.0f32, (-a / rp) as f32);
    p.p4 = if !(sr * s > 0.0) {
        0.0
    } else {
        let (w1, w2) = (rn as f32 * 2.0 + 1.0, rn as f32 + 2.0);
        (sr * s * (w1 + w2)) / (w1 * sr + w2 * s)
    };
    p.p5 = if !(s * sl > 0.0) {
        0.0
    } else {
        let (w1, w2) = (2.0 + rp as f32, 1.0 + rp as f32 * 2.0);
        (s * sl * (w1 + w2)) / (w1 * s + w2 * sl)
    };
    p.p6 = (1.0 - (p.t as f64).abs()) as f32;
}

fn prepare_points(input: &[WsPoint]) -> Vec<Pt> {
    let mut pts: Vec<Pt> = input.iter().map(|q| Pt { dt: q.dt.max(0.0), y: q.y, t: q.tension, mode: q.mode, ..Default::default() }).collect();
    for i in 0..pts.len() {
        let t = pts[i].t;
        pts[i].sign = if t == 0.0 { 0 } else if t > 0.0 { 1 } else { -1 };
        if i == 0 {
            continue;
        }
        let m = pts[i].mode;
        let sg = if t < 0.0 { -1 } else { 1 };
        match m {
            0 | 1 => {
                let p = &mut pts[i];
                let e1 = (((t as f64).abs() * 1000001f64.ln()).exp() - 1.0) as f32;
                p.k = e1 * if t > 0.0 { 1.0 } else if t < 0.0 { -1.0 } else { 0.0 };
                if p.k != 0.0 {
                    p.ilk = (1.0 / (p.k as f64).abs()) as f32;
                    p.l = ((p.k as f64).abs() + 1.0).ln() as f32;
                }
            }
            3 => {
                let c = step_count(&pts[i]);
                let p = &mut pts[i];
                p.p6 = sg as f32 * 0.5;
                p.p4 = (c + 1) as f32;
                p.p5 = 1.0 / (p.p4 - sg as f32);
            }
            4 => {
                let c = step_count(&pts[i]);
                pts[i].p4 = (c + 1) as f32;
                pts[i].p5 = 1.0 / pts[i].p4;
            }
            5 => {
                let c = step_count(&pts[i]);
                let p = &mut pts[i];
                p.p6 = sg as f32 * 0.5;
                p.p4 = ((c + 1) * 2) as f32;
                p.p5 = 6.283_185_5;
            }
            6 => {
                let c = step_count(&pts[i]);
                let p = &mut pts[i];
                p.p4 = (c as f64 + 0.5) as f32;
                p.p5 = 6.283_185_5;
                if c == 0 && p.sign > 0 {
                    p.sign = 2;
                }
            }
            7 | 8 => pts[i].p4 = t,
            9 => pts[i].p4 = (t as f64).abs() as f32,
            10 => prepare_smooth(&mut pts, i),
            11 | 12 => {
                let p = &mut pts[i];
                let d = ((t as f64).abs() * 0.9).max(1.52587890625e-05);
                let u = 1.0 - d;
                p.p4 = (1.0 - u * u * u) as f32;
                p.p5 = (1.0 - p.p4) / p.p4;
                p.p6 = p.p5;
                if p.sign > 0 {
                    p.p5 = -p.p5;
                    p.p6 = p.p5 - 1.0;
                }
                if m == 12 {
                    p.p5 = (p.p5 as f64 * 0.5) as f32;
                    p.p6 = (p.p6 as f64 * 0.5) as f32;
                }
            }
            _ => {}
        }
        // straight when flat: modes 0, 1, 7, 8, 9, 11, 12 with no tension
        if m < 16 && (0x1b83u32 >> m) & 1 != 0 && t == 0.0 {
            pts[i].sign = 2;
        }
    }
    pts
}

fn curve_k(p: &Pt, x: f64) -> f64 {
    if p.k == 0.0 {
        x
    } else if p.k > 0.0 {
        1.0 - (((1.0 - x) * p.l as f64).exp() - 1.0) * p.ilk as f64
    } else {
        ((x * p.l as f64).exp() - 1.0) * p.ilk as f64
    }
}

/// The shape of the segment ending at p, at phase ph (0..1).
fn shape(p: &Pt, ph: f64) -> f32 {
    if p.sign == 2 {
        return ph as f32;
    }
    let (p4, p5, p6) = (p.p4 as f64, p.p5 as f64, p.p6 as f64);
    let f = |v: f64| v as f32;
    match p.mode {
        0 => f(curve_k(p, ph)),
        1 => {
            if ph < 0.5 {
                f(curve_k(p, ph * 2.0) * 0.5)
            } else {
                f(1.0 - curve_k(p, (1.0 - ph) * 2.0) * 0.5)
            }
        }
        3 => (ph * p4 - p6).round_ties_even() as i32 as f32 * p.p5,
        4 => {
            let v = ph * p4 - 0.5;
            let i2 = (v - 0.5).round_ties_even();
            let mut d = (v - i2) * 2.0 - 1.0;
            if p.sign < 0 {
                let z = 1.0 - d.abs();
                d = (1.0 - z * z * z) * if d.is_sign_negative() { -1.0 } else { 1.0 };
            } else {
                d = d * d * d;
            }
            f((i2 + d * 0.5 + 1.0) * p5)
        }
        5 => ((ph * p4 - p6).round_ties_even() as i64 & 1) as f32,
        6 => {
            if p.sign < 0 {
                return f((((ph * p4 + 0.75) * p5).sin() + 1.0) * 0.5);
            }
            let v = ph * p4 - 0.5;
            let i2 = (v - 0.5).round_ties_even();
            f(((v - i2) * 2.0 - 1.0).abs())
        }
        7 => {
            let d = if p.sign > 0 { 1.0 - ph } else { ph };
            let d3 = d * d * d;
            f(ph - (d3 * d3 - d) * p4)
        }
        8 => {
            let half = |x: f64| {
                let d = if p.sign > 0 { 1.0 - x } else { x };
                let d3 = d * d * d;
                x - (d3 * d3 - d) * p4
            };
            if ph < 0.5 {
                f(half(ph * 2.0) * 0.5)
            } else {
                f(1.0 - half((1.0 - ph) * 2.0) * 0.5)
            }
        }
        9 => {
            let hp = 1.5707963705062866;
            let d = if p.sign > 0 { (ph * hp).sin() } else { 1.0 - (ph * hp).cos() };
            f(ph - (ph - d) * p4)
        }
        10 => {
            let (x2, x1) = (ph * ph, ph - 1.0);
            f(ph + ((((x2 * 3.0 - x2 * 2.0 * ph) + x2 * x1 * p4) + ph * x1 * x1 * p5) - ph) * p6)
        }
        11 => {
            if p.sign < 1 {
                f(p5 / (1.0 - p4 * ph) - p6)
            } else {
                f(p5 / (1.0 - p4 * (1.0 - ph)) - p6)
            }
        }
        12 => {
            if ph < 0.5 {
                if p.sign < 1 {
                    f(p5 / (1.0 - p4 * ph * 2.0) - p6)
                } else {
                    f(p5 / (1.0 - p4 * (1.0 - ph * 2.0)) - p6)
                }
            } else {
                let x = (1.0 - ph) * 2.0;
                if p.sign < 1 {
                    f((1.0 - p5 / (1.0 - p4 * x)) + p6)
                } else {
                    f((1.0 - p5 / (1.0 - p4 * (1.0 - x))) + p6)
                }
            }
        }
        _ => 0.0, // 2 (hold) and unknown shapes
    }
}

fn default_curve() -> Vec<WsPoint> {
    vec![WsPoint { dt: 0.0, y: 0.0, tension: 0.0, mode: 0 }, WsPoint { dt: 1.0, y: 1.0, tension: 0.0, mode: 0 }]
}

/// The map read in steps of 1/N, each value × 32767 (or 65535, unipolar) rounded; entry k
/// at index k + 1, with a copy of the ends on both sides.
pub fn shaper_table(points: &[WsPoint], unipolar: bool) -> Vec<i16> {
    let def;
    let pts = prepare_points(if points.is_empty() {
        def = default_curve();
        &def
    } else {
        points
    });
    let n = pts.len();
    let off = if unipolar { 0.5 } else { 0.0 };
    let level = |i: usize| pts[i].y as f64 - off;
    let big_n = (if unipolar { 2 } else { 1 }) * 0x4000 - 1;
    let sc = ((if unipolar { 2 } else { 1 }) * 0x8000 - 1) as f64;
    let dx = 1.0 / big_n as f64;
    let mut t = vec![0i16; big_n + 3];
    let mut idx = 0usize;
    let (mut rate, mut ph) = if pts[0].dt == 0.0 { (1.0, 1.0) } else { (1.0 / pts[0].dt as f64, 0.0) };
    let mut start = level(0) as f32;
    let mut delta = 0.0f32;
    let mut val = start;
    for i in 0..=big_n {
        let r = (val as f64 * sc).round_ties_even();
        t[i + 1] = r.clamp(-32768.0, 32767.0) as i16;
        ph += dx * rate;
        while ph >= 1.0 {
            let old = idx;
            ph = if rate == 0.0 { dx } else { (ph - 1.0) / rate };
            start = level(idx) as f32;
            if idx < n - 1 {
                idx += 1;
            }
            delta = (level(idx) - start as f64) as f32;
            if old == idx {
                ph = 0.0;
                rate = 0.0;
            } else {
                let dt = pts[idx].dt as f64;
                if dt <= 0.0 {
                    rate = 1.0;
                    ph += 1.0;
                } else {
                    rate = 1.0 / dt;
                    ph *= rate;
                }
            }
        }
        val = start + shape(&pts[idx], ph) * delta;
    }
    t[0] = t[1];
    t[big_n + 2] = t[big_n + 1];
    t
}

// ------------------------------------------------------------------------------ oversampling

const KA: [f64; 3] = [0.1473771136010466, 0.48246854276970014, 0.8830050257693731];
const KB: [f64; 3] = [0.039151597734460045, 0.3026468483284934, 0.6746159185469639];

/// Polyphase IIR half-band: two chains of three first-order all-passes, per channel.
#[derive(Clone, Copy, Default)]
struct HalfBand {
    s: [f64; 12],
}

impl HalfBand {
    fn flush(&mut self) {
        for v in &mut self.s[..6] {
            if v.abs() < EPS {
                *v = 0.0;
            }
        }
    }

    /// One input sample (or the even / odd pair when decimating) through both chains.
    fn step(&mut self, e: f64, o: f64) -> (f64, f64) {
        let s = &mut self.s;
        let a1 = s[6] + (e - s[0]) * KA[0];
        s[6] = e;
        s[0] = a1;
        let b1 = s[9] + (o - s[3]) * KB[0];
        s[9] = o;
        s[3] = b1;
        let a2 = s[7] + (s[0] - s[1]) * KA[1];
        s[7] = s[0];
        s[1] = a2;
        let b2 = s[10] + (s[3] - s[4]) * KB[1];
        s[10] = s[3];
        s[4] = b2;
        let a3 = s[8] + (s[1] - s[2]) * KA[2];
        s[8] = s[1];
        s[2] = a3;
        let b3 = s[11] + (s[4] - s[5]) * KB[2];
        s[11] = s[4];
        s[5] = b3;
        (a3, b3)
    }

    fn up2(&mut self, x: &[f32], y: &mut [f32]) {
        for (n, &v) in x.iter().enumerate() {
            let (a3, b3) = self.step(v as f64, v as f64);
            y[2 * n] = b3 as f32;
            y[2 * n + 1] = a3 as f32;
        }
        self.flush();
    }

    fn down2(&mut self, x: &[f32], y: &mut [f32]) {
        for (n, out) in y.iter_mut().enumerate() {
            let (a3, b3) = self.step(x[2 * n] as f64, x[2 * n + 1] as f64);
            *out = ((b3 + a3) * 0.5) as f32;
        }
        self.flush();
    }
}

// ------------------------------------------------------------------------------ kernels

const TWO31: f64 = 2147483648.0;

struct Kernel<'a> {
    /// The table, entry k at t[k + 1].
    t: &'a [i16],
    n: i64,
    dry: f32,
    wet: f32,
    pre: f32,
    unipolar: bool,
    interp: bool,
}

impl Kernel<'_> {
    fn at(&self, k: i64) -> f64 {
        self.t[(k + 1) as usize] as f64
    }

    fn sample(&self, x: f32) -> f32 {
        let (a, bk, x) = (self.dry as f64, self.wet as f64 * 3.0517578125e-05, x as f64);
        let n = self.n as f64;
        if !self.interp {
            if !self.unipolar {
                let v = x * (self.pre as f64 * n);
                let i = if v.abs() >= TWO31 { i32::MIN as i64 } else { v.round_ties_even() as i64 };
                let ai = i.abs().min(self.n);
                let t = if i < 0 { -self.at(ai) } else { self.at(ai) };
                return (x * a + t * bk) as f32;
            }
            let v = x * (self.pre as f64 * n * 0.5) + n * 0.5;
            let i = if v.abs() >= TWO31 { i32::MIN as i64 } else { v.round_ties_even() as i64 };
            return (x * a + self.at(i.clamp(0, self.n)) * bk) as f32;
        }
        if !self.unipolar {
            let v = x * (self.pre as f64 * n);
            let t = if v.abs() >= TWO31 {
                0.0
            } else {
                let i = v.trunc();
                let fr = v - i;
                let j = (i.abs() as i64).min(self.n);
                let (t0, t1) = (self.at(j), self.at(j + 1));
                if i as i64 >= 0 {
                    t0 + (t1 - t0) * fr
                } else {
                    -(t0 - (t1 - t0) * fr)
                }
            };
            return (x * a + t * bk) as f32;
        }
        let v = x * (self.pre as f64 * n * 0.5) + n * 0.5;
        let i = if v.abs() >= TWO31 { i32::MIN as i64 } else { v.trunc() as i64 };
        let fr = v - i as f64;
        let i = i.clamp(-1, self.n);
        let (t0, t1) = (self.at(i), self.at(i + 1));
        (x * a + (t0 + (t1 - t0) * fr) * bk) as f32
    }
}

// ------------------------------------------------------------------------------ the device

struct Bend {
    tables: [Vec<i16>; 2],
    smooth_c: f32,
    dc_a: f32,
    dc_b: f32,
    raw: [i32; 3],
    dry: f32,
    wet: f32,
    pre: f32,
    sm: [f32; 3],
    stages: i32,
    up: [[HalfBand; 2]; MAX_ORDER],
    down: [[HalfBand; 2]; MAX_ORDER],
    dc: [[f64; 2]; 2],
    a: [Vec<f32>; 2],
    b: [Vec<f32>; 2],
}

impl Bend {
    fn new() -> Self {
        let pts = default_curve();
        let mut s = Self {
            tables: [shaper_table(&pts, false), shaper_table(&pts, true)],
            smooth_c: 0.0,
            dc_a: 0.0,
            dc_b: 0.96,
            raw: [-1; 3],
            dry: 0.0,
            wet: 1.0,
            pre: 1.0,
            sm: [0.0; 3],
            stages: -1,
            up: Default::default(),
            down: Default::default(),
            dc: [[0.0; 2]; 2],
            a: [vec![0.0; MAX_BLOCK << MAX_ORDER], vec![0.0; MAX_BLOCK << MAX_ORDER]],
            b: [vec![0.0; MAX_BLOCK << MAX_ORDER], vec![0.0; MAX_BLOCK << MAX_ORDER]],
        };
        s.reset(44100.0);
        s
    }

    fn reset_stages(&mut self) {
        self.up = Default::default();
        self.down = Default::default();
    }

    /// Centre: a two-pole tracker subtracted from the signal.
    fn dc_block(&mut self, x: &mut [f32], c: usize) {
        let [mut pos, mut vel] = self.dc[c];
        let (a, b) = (self.dc_a as f64, self.dc_b as f64);
        for v in x.iter_mut() {
            let xv = *v as f64;
            vel += (xv - pos) * a;
            pos += vel;
            vel *= b;
            *v = (xv - pos) as f32;
        }
        let fl = |v: f64| if v.abs() <= EPS { 0.0 } else { v };
        self.dc[c] = [fl(pos), fl(vel)];
    }

    fn block(&mut self, l: &mut [f32], r: &mut [f32], p: &[f32]) {
        let n = l.len();
        let order = (p[3].round() as i32).clamp(0, MAX_ORDER as i32);
        let (hq, smooth, center, unipolar) = (p[4] > 0.5, p[5] > 0.5, p[6] > 0.5, p[7] > 0.5);
        if order != self.stages {
            self.reset_stages();
            self.stages = order;
        }
        let k = order as usize;
        let table = std::mem::take(&mut self.tables[unipolar as usize]);
        let mut kern = Kernel { t: &table, n: table.len() as i64 - 3, dry: self.dry, wet: self.wet, pre: self.pre, unipolar, interp: hq };
        let [a0, a1] = &mut self.a;
        let [b0, b1] = &mut self.b;
        // up: io -> a -> b -> a ...
        let m = n << k;
        if k > 0 {
            let mut len = n;
            for (step, s) in (0..k).rev().enumerate() {
                let (u0, u1) = self.up[s].split_at_mut(1);
                if step == 0 {
                    u0[0].up2(l, &mut a0[..len * 2]);
                    u1[0].up2(r, &mut a1[..len * 2]);
                } else if step % 2 == 1 {
                    u0[0].up2(&a0[..len], &mut b0[..len * 2]);
                    u1[0].up2(&a1[..len], &mut b1[..len * 2]);
                } else {
                    u0[0].up2(&b0[..len], &mut a0[..len * 2]);
                    u1[0].up2(&b1[..len], &mut a1[..len * 2]);
                }
                len *= 2;
            }
        }
        let in_a = k % 2 == 1;
        {
            let (x0, x1): (&mut [f32], &mut [f32]) = if k == 0 {
                (l, r)
            } else if in_a {
                (&mut a0[..m], &mut a1[..m])
            } else {
                (&mut b0[..m], &mut b1[..m])
            };
            if !smooth {
                for v in x0.iter_mut().chain(x1.iter_mut()) {
                    *v = kern.sample(*v);
                }
            } else {
                let c = self.smooth_c;
                for i in 0..m {
                    let s = &mut self.sm;
                    s[0] += (self.pre - s[0]) * c;
                    s[1] += (self.wet - s[1]) * c;
                    s[2] += (self.dry - s[2]) * c;
                    kern.pre = s[0];
                    kern.wet = s[1];
                    kern.dry = s[2];
                    x0[i] = kern.sample(x0[i]);
                    x1[i] = kern.sample(x1[i]);
                }
            }
        }
        if k > 0 {
            // down: back through the buffers the way they came, into io
            let mut len = m;
            let mut cur_a = in_a;
            for s in (0..k).rev() {
                len /= 2;
                let (d0, d1) = self.down[s].split_at_mut(1);
                if s == 0 {
                    let (s0, s1) = if cur_a { (&a0[..len * 2], &a1[..len * 2]) } else { (&b0[..len * 2], &b1[..len * 2]) };
                    d0[0].down2(s0, l);
                    d1[0].down2(s1, r);
                } else if cur_a {
                    d0[0].down2(&a0[..len * 2], &mut b0[..len]);
                    d1[0].down2(&a1[..len * 2], &mut b1[..len]);
                } else {
                    d0[0].down2(&b0[..len * 2], &mut a0[..len]);
                    d1[0].down2(&b1[..len * 2], &mut a1[..len]);
                }
                cur_a = !cur_a;
            }
        }
        self.tables[unipolar as usize] = table;
        if center {
            self.dc_block(l, 0);
            self.dc_block(r, 1);
        }
    }
}

impl Dsp for Bend {
    fn reset(&mut self, sr: f32) {
        let rate = if sr > 0.0 { sr as f64 } else { 44100.0 };
        // gain glide 1 - 0.1^(1/(fs·0.005)); centre 2.2835e-5·44100/fs and 0.96
        let den = (rate as f32 * 0.005) as f64;
        self.smooth_c = (1.0 - ((1.0 / den) * 0.1f64.ln()).exp()) as f32;
        self.dc_a = (44100.0 / rate * 2.2835e-05) as f32;
        self.dc_b = 0.96;
        self.reset_stages();
        self.stages = -1;
        self.dc = [[0.0; 2]; 2];
    }

    fn load_data(&mut self, data: &[u8]) {
        let pts = parse(data).map(|s| s.points).unwrap_or_default();
        self.tables = [shaper_table(&pts, false), shaper_table(&pts, true)];
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let raw = [cx.p[0].round() as i32, cx.p[1].round() as i32, cx.p[2].round() as i32];
        if raw != self.raw {
            self.raw = raw;
            self.pre = pre_gain(raw[0] as f32);
            let g = post_gain(raw[2]);
            self.wet = raw[1] as f32 * 0.0078125 * g;
            self.dry = ((g - self.wet) * self.pre) * g;
        }
        let [l, r] = output;
        l.copy_from_slice(&input[0][..l.len()]);
        r.copy_from_slice(&input[1][..r.len()]);
        for (lc, rc) in l.chunks_mut(MAX_BLOCK).zip(r.chunks_mut(MAX_BLOCK)) {
            self.block(lc, rc, cx.p);
        }
    }
}
