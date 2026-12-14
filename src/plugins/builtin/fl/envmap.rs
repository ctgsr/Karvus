// SPDX-License-Identifier: AGPL-3.0-or-later
//! FL Studio's envelope "map" curves (points with a segment mode and a tension), shared by the
//! engines compatible with FL's Gross Beat, Vocodex and Fruity Convolver. Ported from LYNX SHARE
//! (src/core/GrossBeat.cpp, Vocodex.cpp, ConvolverFx.cpp and FlCurve.cpp, AGPL-3.0-or-later,
//! © the LYNX SHARE authors), a clean-room rebuild of the curve law (no Image-Line code).
//!
//! Each point's tension and mode shape the segment that ends at it; `prepare` derives the
//! per-point constants, `shape` gives the fraction of a segment at a phase, and `Map` reads a
//! map that spans 0…1 the way FL's map cursor does.

/// One prepared point: Δx from the previous point, its level, tension, mode, the sign cache
/// (0, ±1 = the tension's sign, 2 = a straight segment) and the curve constants.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pt {
    pub dx: f64,
    pub y: f64,
    pub t: f32,
    pub mode: u8,
    pub sign: i8,
    pub p4: f32,
    pub p5: f32,
    pub p6: f32,
}

pub fn round_even(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// "x ≥ 1" as FL's cursor tests it: the double's high word above 0x3fefffff (a negative
/// phase passes too).
pub fn phase_wrap(x: f64) -> bool {
    ((x.to_bits() >> 32) as u32) > 0x3fef_ffff
}

pub fn below_half(x: f64) -> bool {
    ((x.to_bits() >> 32) as u32) < 0x3fe0_0000
}

/// The steps of the stairs / smooth stairs / pulse / wave modes (-1 for the others).
fn step_count(p: &Pt) -> i32 {
    if p.mode > 7 || (0x78u32 >> p.mode) & 1 == 0 {
        return -1;
    }
    let a = (1.0 - (p.t as f64).abs() * 0.6) as f32 as f64;
    let mut n = round_even(((a * 1000001f64.ln()).exp() - 1.0) as f32 as f64 * 0.001) as i32;
    if p.mode == 3 && p.t >= 0.0 {
        n += 1;
    }
    n
}

/// Mode 10 (smooth): a cubic Hermite segment whose end slopes come from the neighbouring
/// smooth segments.
fn prepare_smooth(pts: &mut [Pt], i: usize) {
    const EPS: f64 = 5.960464477539063e-08;
    let n = pts.len();
    let (dx, y1) = (pts[i].dx, pts[i].y);
    let t = if pts[i].t.is_finite() { pts[i].t.clamp(-1.0, 1.0) } else { 0.0 };
    let h = if dx > EPS { dx } else { EPS };
    let y0 = pts[i - 1].y;
    let (mut rp, mut ypp) = (1.0, y0);
    if pts[i - 1].mode == 10 {
        rp = pts[i - 1].dx / h;
        if i >= 2 {
            ypp = pts[i - 2].y;
        }
    }
    let (mut rn, mut yn) = (1.0, y1);
    if i + 1 < n && pts[i + 1].mode == 10 {
        rn = pts[i + 1].dx / h;
        yn = pts[i + 1].y;
    }
    let d = y1 - y0;
    let p = &mut pts[i];
    if !(d.abs() >= EPS) {
        p.sign = 2;
        return;
    }
    let a = (ypp - y0) / d;
    let b = (yn - y0) / d;
    let rp = if rp > EPS { rp } else { EPS };
    let rn = if rn > EPS { rn } else { EPS };
    let sr = ((b - 1.0) / rn) as f32;
    let sl = (-a / rp) as f32;
    p.p4 = 0.0;
    if sr > 0.0 {
        let w1 = rn as f32 * 2.0 + 1.0;
        let w2 = rn as f32 + 2.0;
        p.p4 = (sr * (w1 + w2)) / (w1 * sr + w2);
    }
    p.p5 = 0.0;
    if sl > 0.0 {
        let w1 = 2.0 + rp as f32;
        let w2 = 1.0 + rp as f32 * 2.0;
        p.p5 = (sl * (w1 + w2)) / (w1 + w2 * sl);
    }
    p.p6 = (1.0 - (t as f64).abs()) as f32;
}

/// The per-point curve constants (FL does this when a map loads). Negative Δx become 0.
pub fn prepare(pts: &mut [Pt]) {
    let two_pi = 6.283_185_5_f32;
    for i in 0..pts.len() {
        if pts[i].dx < 0.0 {
            pts[i].dx = 0.0;
        }
        if i == 0 {
            continue;
        }
        let t = pts[i].t;
        let bits = t.to_bits();
        pts[i].sign = if bits & 0x7fff_ffff == 0 { 0 } else if bits >> 31 != 0 { -1 } else { 1 };
        let cnt = step_count(&pts[i]);
        let sg = if t < 0.0 { -1.0f32 } else { 1.0 };
        let m = pts[i].mode;
        match m {
            0 | 1 => {
                let mag = t.abs() as f64;
                let e = ((mag * 1000001f64.ln()).exp() - 1.0) as f32;
                let s = if bits << 1 == 0 { 0.0 } else if bits >> 31 != 0 { -1.0 } else { 1.0 };
                let k = e * s;
                let p = &mut pts[i];
                p.p4 = k;
                if k != 0.0 {
                    p.p5 = (1.0 / (k as f64).abs()) as f32;
                    p.p6 = ((k as f64).abs() + 1.0).ln() as f32;
                }
            }
            3 => {
                let p = &mut pts[i];
                p.p6 = sg * 0.5;
                p.p4 = (cnt + 1) as f32;
                p.p5 = 1.0 / (p.p4 - sg);
            }
            4 => {
                let p = &mut pts[i];
                p.p4 = (cnt + 1) as f32;
                p.p5 = 1.0 / p.p4;
            }
            5 => {
                let p = &mut pts[i];
                p.p6 = sg * 0.5;
                p.p4 = ((cnt + 1) * 2) as f32;
                p.p5 = two_pi;
            }
            6 => {
                let p = &mut pts[i];
                p.p4 = (cnt as f64 + 0.5) as f32;
                p.p5 = two_pi;
                if cnt == 0 && p.sign > 0 {
                    p.sign = 2;
                }
            }
            7 | 8 => pts[i].p4 = t,
            9 => pts[i].p4 = (t as f64).abs() as f32,
            10 => prepare_smooth(pts, i),
            11 | 12 => {
                let p = &mut pts[i];
                let mut d = (t as f64).abs() * 0.9;
                if d <= 1.52587890625e-05 {
                    d = 1.52587890625e-05;
                }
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
        // single / double curves (all three kinds), half sine and smooth with no tension: straight
        if m < 16 && (0x1b83u32 >> m) & 1 != 0 && t == 0.0 {
            pts[i].sign = 2;
        }
    }
}

fn single_k(p: &Pt, x: f64) -> f64 {
    let kb = p.p4.to_bits();
    if kb == 0 {
        return x;
    }
    if kb & 0x8000_0000 == 0 {
        return 1.0 - (((1.0 - x) * p.p6 as f64).exp() - 1.0) * p.p5 as f64;
    }
    ((x * p.p6 as f64).exp() - 1.0) * p.p5 as f64
}

/// The fraction (0…1) of the segment that ends at `p`, at phase `ph`.
pub fn shape(p: &Pt, ph: f64) -> f64 {
    if p.sign == 2 {
        return ph;
    }
    let (p4, p5, p6) = (p.p4 as f64, p.p5 as f64, p.p6 as f64);
    match p.mode {
        0 => single_k(p, ph),
        1 => {
            if below_half(ph) {
                single_k(p, ph * 2.0) * 0.5
            } else {
                1.0 - single_k(p, (1.0 - ph) * 2.0) * 0.5
            }
        }
        3 => (round_even(ph * p4 - p6) as f32 * p.p5) as f64,
        4 => {
            let v = ph * p4 - 0.5;
            let k = round_even(v - 0.5);
            let mut d = (v - k as f64) * 2.0 - 1.0;
            if p.sign < 0 {
                let z = 1.0 - d.abs();
                d = (1.0 - z * z * z) * if d.is_sign_negative() { -1.0 } else { 1.0 };
            } else {
                d = d * d * d;
            }
            (k as f64 + d * 0.5 + 1.0) * p5
        }
        5 => (round_even(ph * p4 - p6) & 1) as f64,
        6 => {
            if p.sign < 0 {
                (((ph * p4 + 0.75) * p5).sin() + 1.0) * 0.5
            } else {
                let v = ph * p4 - 0.5;
                let k = round_even(v - 0.5);
                ((v - k as f64) * 2.0 - 1.0).abs()
            }
        }
        7 => {
            let d = if p.sign > 0 { 1.0 - ph } else { ph };
            let d3 = d * d * d;
            ph - (d3 * d3 - d) * p4
        }
        8 => {
            if below_half(ph) {
                let x = ph * 2.0;
                let d = if p.sign > 0 { 1.0 - x } else { x };
                let d3 = d * d * d;
                (x - (d3 * d3 - d) * p4) * 0.5
            } else {
                let x = (1.0 - ph) * 2.0;
                let d = if p.sign > 0 { 1.0 - x } else { x };
                let d3 = d * d * d;
                1.0 - (x - (d3 * d3 - d) * p4) * 0.5
            }
        }
        9 => {
            let q = ph * 1.570_796_370_506_286_6;
            let d = if p.sign < 1 { 1.0 - q.cos() } else { q.sin() };
            ph - (ph - d) * p4
        }
        10 => {
            let x2 = ph * ph;
            let x1 = ph - 1.0;
            ph + ((((x2 * 3.0 - x2 * 2.0 * ph) + x2 * x1 * p4) + ph * x1 * x1 * p5) - ph) * p6
        }
        11 => {
            if p.sign < 1 {
                p5 / (1.0 - p4 * ph) - p6
            } else {
                p5 / (1.0 - p4 * (1.0 - ph)) - p6
            }
        }
        12 => {
            if below_half(ph) {
                if p.sign < 1 {
                    p5 / (1.0 - p4 * ph * 2.0) - p6
                } else {
                    p5 / (1.0 - p4 * (1.0 - ph * 2.0)) - p6
                }
            } else {
                let x = (1.0 - ph) * 2.0;
                if p.sign < 1 {
                    (1.0 - p5 / (1.0 - p4 * x)) + p6
                } else {
                    (1.0 - p5 / (1.0 - p4 * (1.0 - x))) + p6
                }
            }
        }
        _ => 0.0, // 2 = hold (and unknown modes): the level stays until the point
    }
}

/// FL's map cursor: the segment it is in, its phase and rate, the segment's start level and
/// step, and the value there.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor {
    pub idx: usize,
    pub phase: f64,
    pub rate: f64,
    pub start: f64,
    pub delta: f64,
    pub value: f64,
}

/// A prepared map over 0…1, read without looping (it holds its last level), with its levels
/// offset by `offset` (centred maps read level − 0.5).
#[derive(Clone, Debug)]
pub struct Map {
    pub pts: Vec<Pt>,
    pub offset: f64,
}

impl Default for Map {
    fn default() -> Self {
        Self { pts: vec![Pt::default()], offset: 0.0 }
    }
}

impl Map {
    /// From points (Δx, level, tension, mode): a point at 0 is added when the first one starts
    /// later and the Δx are scaled to span 1 (an end point is added when they span nothing).
    pub fn new(points: &[(f64, f64, f32, u8)], offset: f64) -> Self {
        let mut pts: Vec<Pt> = points.iter().map(|&(dx, y, t, mode)| Pt { dx, y, t, mode, ..Default::default() }).collect();
        if pts.is_empty() {
            pts.push(Pt::default());
        }
        if pts[0].dx > 0.0 {
            let y = pts[0].y;
            pts.insert(0, Pt { y, ..Default::default() });
        }
        let total: f64 = pts.iter().map(|p| p.dx).sum();
        if total > 0.0 {
            let f = 1.0 / total;
            if f != 1.0 {
                for p in &mut pts {
                    p.dx *= f;
                }
            }
        } else {
            let y = pts.last().map(|p| p.y).unwrap_or(0.0);
            pts.push(Pt { dx: 1.0 - total, y, ..Default::default() });
        }
        prepare(&mut pts);
        Self { pts, offset }
    }

    fn level(&self, i: usize) -> f64 {
        self.pts[i].y - self.offset
    }

    pub fn begin(&self) -> Cursor {
        let mut c = Cursor::default();
        if self.pts[0].dx == 0.0 {
            c.rate = 1.0;
            c.phase = 1.0;
        } else {
            c.rate = 1.0 / self.pts[0].dx;
        }
        c.start = self.level(0);
        c.value = c.start;
        c
    }

    pub fn advance(&self, c: &mut Cursor, by: f64) {
        let n = self.pts.len();
        if c.idx >= n {
            return;
        }
        c.phase += by * c.rate;
        while phase_wrap(c.phase) {
            let prev = c.idx;
            c.phase = if c.rate == 0.0 { by } else { (c.phase - 1.0) / c.rate };
            c.start = self.level(c.idx);
            if c.idx < n - 1 {
                c.idx += 1;
            }
            c.delta = self.level(c.idx) - c.start;
            if prev == c.idx {
                c.phase = 0.0;
                c.rate = 0.0;
            } else {
                let dx = self.pts[c.idx].dx;
                if dx <= 0.0 {
                    c.rate = 1.0;
                    c.phase += 1.0;
                } else {
                    c.rate = 1.0 / dx;
                    c.phase *= c.rate;
                }
            }
        }
        c.value = c.start + shape(&self.pts[c.idx], c.phase) * c.delta;
    }

    /// The map's value at x (a cursor set at the start, then advanced by x).
    pub fn at(&self, x: f64) -> f64 {
        let mut c = self.begin();
        self.advance(&mut c, x);
        c.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A straight two-point map reads linearly; a hold segment keeps the first level.
    #[test]
    fn straight_and_hold() {
        let m = Map::new(&[(0.0, 0.0, 0.0, 0), (1.0, 1.0, 0.0, 0)], 0.0);
        for x in [0.1, 0.25, 0.5, 0.9] {
            assert!((m.at(x) - x).abs() < 1e-12, "{x}: {}", m.at(x));
        }
        let h = Map::new(&[(0.0, 0.2, 0.0, 0), (1.0, 0.8, 0.0, 2)], 0.0);
        assert!((h.at(0.5) - 0.2).abs() < 1e-12);
        let c = Map::new(&[(0.0, 0.5, 0.0, 0), (1.0, 0.5, 0.0, 0)], 0.5);
        assert!(c.at(0.3).abs() < 1e-12, "centred");
        // a tension bends the curve but keeps its ends
        let b = Map::new(&[(0.0, 0.0, 0.0, 0), (1.0, 1.0, 0.5, 0)], 0.0);
        assert!((b.at(0.5) - 0.5).abs() > 0.05);
        assert!((b.at(0.999_999) - 1.0).abs() < 1e-3);
    }
}
