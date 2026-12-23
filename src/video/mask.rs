//! Masks drawn by hand: closed or open outlines of curves on a clip, which show or hide parts of
//! it, can change shape over time, and give the drawing effects (Stroke, Scribble…) a path.

use super::model::Ease;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskMode {
    #[default]
    Add,
    Subtract,
    Intersect,
    Difference,
    /// Hides nothing: a path for effects.
    Path,
}

impl MaskMode {
    pub const ALL: [Self; 5] = [Self::Add, Self::Subtract, Self::Intersect, Self::Difference, Self::Path];
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => "Add",
            Self::Subtract => "Subtract",
            Self::Intersect => "Intersect",
            Self::Difference => "Difference",
            Self::Path => "Path only",
        }
    }
}

/// A point of an outline, in fractions of the clip's box, with its two curve handles (from it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
    #[serde(skip_serializing_if = "zero")]
    pub ix: f32,
    #[serde(skip_serializing_if = "zero")]
    pub iy: f32,
    #[serde(skip_serializing_if = "zero")]
    pub ox: f32,
    #[serde(skip_serializing_if = "zero")]
    pub oy: f32,
}

fn zero(v: &f32) -> bool {
    *v == 0.0
}

impl Pt {
    pub fn at(x: f32, y: f32) -> Self {
        Self { x, y, ..Default::default() }
    }
    fn all(self) -> [f32; 6] {
        [self.x, self.y, self.ix, self.iy, self.ox, self.oy]
    }
    fn mix(self, b: Self, k: f32) -> Self {
        let (a, b) = (self.all(), b.all());
        let v = |i: usize| a[i] + (b[i] - a[i]) * k;
        Self { x: v(0), y: v(1), ix: v(2), iy: v(3), ox: v(4), oy: v(5) }
    }
}

/// The outline at a moment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShapeKey {
    /// Beats from the clip's start.
    pub at: f64,
    pub points: Vec<Pt>,
    #[serde(default)]
    pub ease: Ease,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PathMask {
    pub name: String,
    pub enabled: bool,
    pub mode: MaskMode,
    pub invert: bool,
    pub closed: bool,
    /// Softness of the edge, in heights of the clip's box.
    pub feather: f32,
    pub opacity: f32,
    pub points: Vec<Pt>,
    /// The outline over time (then `points` isn't used).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<ShapeKey>,
}

impl Default for PathMask {
    fn default() -> Self {
        Self { name: String::new(), enabled: true, mode: MaskMode::Add, invert: false, closed: true, feather: 0.0, opacity: 1.0, points: Vec::new(), keys: Vec::new() }
    }
}

pub const MAX_POINTS: usize = 2000;

impl PathMask {
    pub fn rect() -> Self {
        Self { name: "Rectangle".into(), points: [(0.2, 0.2), (0.8, 0.2), (0.8, 0.8), (0.2, 0.8)].map(|p| Pt::at(p.0, p.1)).to_vec(), ..Default::default() }
    }
    /// `aspect`: the box's width over its height, so it is round.
    pub fn ellipse(aspect: f32) -> Self {
        let (rx, ry) = if aspect > 1.0 { (0.35 / aspect, 0.35) } else { (0.35, 0.35 * aspect) };
        let (hx, hy) = (rx * 0.5523, ry * 0.5523);
        let p = |x: f32, y: f32, tx: f32, ty: f32| Pt { x: 0.5 + x, y: 0.5 + y, ix: -tx, iy: -ty, ox: tx, oy: ty };
        Self { name: "Ellipse".into(), points: vec![p(0.0, -ry, hx, 0.0), p(rx, 0.0, 0.0, hy), p(0.0, ry, -hx, 0.0), p(-rx, 0.0, 0.0, -hy)], ..Default::default() }
    }
    pub fn star(aspect: f32, tips: usize) -> Self {
        let n = tips.clamp(3, 64) * 2;
        let (rx, ry) = if aspect > 1.0 { (0.4 / aspect, 0.4) } else { (0.4, 0.4 * aspect) };
        let points = (0..n).map(|i| {
            let (s, c) = (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos();
            let r = if i % 2 == 0 { 1.0 } else { 0.45 };
            Pt::at(0.5 + s * rx * r, 0.5 - c * ry * r)
        });
        Self { name: "Star".into(), points: points.collect(), ..Default::default() }
    }

    pub fn check(&self) -> Result<(), String> {
        let sane = |v: &[Pt]| v.len() <= MAX_POINTS && v.iter().all(|p| p.all().iter().all(|v| v.is_finite() && v.abs() <= 100.0));
        if !sane(&self.points) || self.keys.len() > 10_000 || !self.keys.iter().all(|k| k.at.is_finite() && sane(&k.points)) {
            return Err(format!("mask {}: at most {MAX_POINTS} points, with numbers in fractions of the clip's box", self.name));
        }
        if self.keys.iter().map(|k| k.points.len()).sum::<usize>() > 200_000 {
            return Err(format!("mask {}: too many keyframes", self.name));
        }
        if !(0.0..=2.0).contains(&self.feather) || !(0.0..=1.0).contains(&self.opacity) {
            return Err(format!("mask {}: feather goes from 0 to 2, opacity from 0 to 1", self.name));
        }
        Ok(())
    }

    /// The outline `beat` beats into the clip.
    pub fn shape(&self, beat: f64) -> Vec<Pt> {
        let n = self.keys.partition_point(|k| k.at <= beat);
        match (n.checked_sub(1).map(|i| &self.keys[i]), self.keys.get(n)) {
            (Some(a), Some(b)) if a.points.len() == b.points.len() => {
                let k = a.ease.apply((beat - a.at) / (b.at - a.at).max(1e-9), false) as f32;
                a.points.iter().zip(&b.points).map(|(a, b)| a.mix(*b, k)).collect()
            }
            (Some(a), _) | (None, Some(a)) => a.points.clone(),
            _ => self.points.clone(),
        }
    }

    /// Change the outline at a beat: a keyframe when it has any.
    pub fn set_shape(&mut self, beat: f64, points: Vec<Pt>) {
        if self.keys.is_empty() {
            self.points = points;
        } else {
            self.key(beat, points);
        }
    }

    pub fn key(&mut self, at: f64, points: Vec<Pt>) {
        let ease = self.keys.iter().rev().find(|k| k.at <= at + super::motion::KEY_EPS).map(|k| k.ease).unwrap_or_default();
        self.keys.retain(|k| (k.at - at).abs() > super::motion::KEY_EPS);
        let i = self.keys.partition_point(|k| k.at < at);
        self.keys.insert(i, ShapeKey { at, points, ease });
    }

    /// The outline as straight pieces, in a `w` × `h` box.
    pub fn line(&self, beat: f64, w: f32, h: f32) -> Vec<[f32; 2]> {
        flatten(&self.shape(beat), self.closed, w, h)
    }
}

pub fn flatten(pts: &[Pt], closed: bool, w: f32, h: f32) -> Vec<[f32; 2]> {
    let mut out = Vec::new();
    let n = pts.len();
    for i in 0..n {
        let a = pts[i];
        out.push([a.x * w, a.y * h]);
        if i + 1 == n && !closed {
            break;
        }
        let b = pts[(i + 1) % n];
        if a.ox == 0.0 && a.oy == 0.0 && b.ix == 0.0 && b.iy == 0.0 {
            continue;
        }
        let p = [[a.x, a.y], [a.x + a.ox, a.y + a.oy], [b.x + b.ix, b.y + b.iy], [b.x, b.y]].map(|p| [p[0] * w, p[1] * h]);
        let long: f32 = p.windows(2).map(|q| (q[1][0] - q[0][0]).hypot(q[1][1] - q[0][1])).sum();
        let steps = ((long / 6.0) as usize).clamp(4, 64);
        for s in 1..steps {
            let t = s as f32 / steps as f32;
            let u = 1.0 - t;
            let k = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            out.push([0, 1].map(|c| (0..4).map(|i| k[i] * p[i][c]).sum()));
        }
    }
    out
}

/// How much of each pixel the inside of an outline covers (even-odd).
pub fn fill(line: &[[f32; 2]], w: usize, h: usize) -> Vec<f32> {
    const SUB: usize = 4;
    let mut out = vec![0.0f32; w * h];
    if line.len() < 3 || w == 0 {
        return out;
    }
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let mut xs: Vec<f32> = Vec::new();
        for s in 0..SUB {
            let sy = y as f32 + (s as f32 + 0.5) / SUB as f32;
            xs.clear();
            for i in 0..line.len() {
                let (a, b) = (line[i], line[(i + 1) % line.len()]);
                if (a[1] <= sy) != (b[1] <= sy) {
                    xs.push(a[0] + (sy - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
                }
            }
            xs.sort_by(f32::total_cmp);
            for p in xs.chunks_exact(2) {
                let (a, b) = (p[0].clamp(0.0, w as f32), p[1].clamp(0.0, w as f32));
                let (i, j) = (a as usize, b as usize);
                if i == j {
                    if i < w {
                        row[i] += (b - a) / SUB as f32;
                    }
                    continue;
                }
                row[i] += (i as f32 + 1.0 - a) / SUB as f32;
                row[i + 1..j].iter_mut().for_each(|v| *v += 1.0 / SUB as f32);
                if j < w {
                    row[j] += (b - j as f32) / SUB as f32;
                }
            }
        }
    });
    out
}

/// Three box blurs, close to a Gaussian of `r` pixels' reach.
fn soften(v: &mut Vec<f32>, w: usize, h: usize, r: f32) {
    let n = (r / 3.0).round() as usize;
    if n == 0 || w == 0 || h == 0 {
        return;
    }
    let pass = |src: &[f32], w: usize| -> Vec<f32> {
        // (and turned on its side, so the second one goes the other way)
        let h = src.len() / w;
        let mut rows = vec![0.0f32; src.len()];
        rows.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
            let row = &src[y * w..(y + 1) * w];
            let at = |i: isize| row[i.clamp(0, w as isize - 1) as usize];
            let mut sum: f64 = (-(n as isize)..=n as isize).map(|i| at(i) as f64).sum();
            for (x, o) in out.iter_mut().enumerate() {
                *o = (sum / (2 * n + 1) as f64) as f32;
                sum += (at(x as isize + n as isize + 1) - at(x as isize - n as isize)) as f64;
            }
        });
        let mut turned = vec![0.0f32; src.len()];
        turned.par_chunks_mut(h).enumerate().for_each(|(x, col)| col.iter_mut().enumerate().for_each(|(y, o)| *o = rows[y * w + x]));
        turned
    };
    for _ in 0..3 {
        let a = pass(v, w);
        *v = pass(&a, h);
    }
}

/// `cover`'s answer for one box.
pub struct Cover {
    pub w: usize,
    pub h: usize,
    pub v: Vec<u8>,
}

/// `cover`, kept for as long as the masks don't move (most never do).
pub fn cover_kept(masks: &[PathMask], beat: f64, w: usize, h: usize) -> Option<Arc<Cover>> {
    use std::hash::{Hash, Hasher};
    type Kept = VecDeque<(u64, Arc<Cover>)>;
    static KEPT: parking_lot::Mutex<Kept> = parking_lot::Mutex::new(VecDeque::new());
    const BYTES: usize = 192 << 20;
    let mut key = std::collections::hash_map::DefaultHasher::new();
    let mut any = false;
    for m in masks.iter().filter(|m| m.enabled && m.mode != MaskMode::Path) {
        any = true;
        (m.mode as u8, m.invert, m.opacity.to_bits(), m.feather.to_bits()).hash(&mut key);
        m.line(beat, w as f32, h as f32).iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>().hash(&mut key);
    }
    if !any {
        return None;
    }
    (w, h).hash(&mut key);
    let key = key.finish();
    {
        let mut kept = KEPT.lock();
        if let Some(i) = kept.iter().position(|k| k.0 == key) {
            let k = kept.remove(i)?;
            kept.push_back(k.clone());
            return Some(k.1);
        }
    }
    let _p = crate::prof::scope("video: mask shapes");
    let c = Arc::new(Cover { w, h, v: cover(masks, beat, w, h)?.par_iter().with_min_len(1 << 16).map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect() });
    let mut kept = KEPT.lock();
    kept.push_back((key, c.clone()));
    while kept.len() > 1 && kept.iter().map(|k| k.1.v.len()).sum::<usize>() > BYTES {
        kept.pop_front();
    }
    Some(c)
}

/// How much of each pixel of a `w` × `h` box is left by the masks; None: they hide nothing.
pub fn cover(masks: &[PathMask], beat: f64, w: usize, h: usize) -> Option<Vec<f32>> {
    let mut acc: Option<Vec<f32>> = None;
    for m in masks.iter().filter(|m| m.enabled && m.mode != MaskMode::Path) {
        let mut c = fill(&m.line(beat, w as f32, h as f32), w, h);
        soften(&mut c, w, h, m.feather * h as f32);
        c.par_iter_mut().with_min_len(1 << 16).for_each(|v| {
            let x = v.clamp(0.0, 1.0);
            *v = if m.invert { 1.0 - x } else { x } * m.opacity;
        });
        if acc.is_none() && m.mode == MaskMode::Add {
            acc = Some(c);
            continue;
        }
        // the first one adds to nothing, or takes from everything
        let a = acc.get_or_insert_with(|| vec![if m.mode == MaskMode::Add { 0.0 } else { 1.0 }; w * h]);
        a.par_iter_mut().with_min_len(1 << 16).zip(&c).for_each(|(a, b)| {
            *a = match m.mode {
                MaskMode::Add => *a + b - *a * b,
                MaskMode::Subtract => *a * (1.0 - b),
                MaskMode::Intersect => *a * b,
                _ => (*a - b).abs(),
            }
        });
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_cover_what_they_should() {
        let at = |m: &[PathMask], beat: f64, x: usize, y: usize| cover(m, beat, 100, 100).unwrap()[y * 100 + x];
        let r = PathMask::rect();
        assert!((at(&[r.clone()], 0.0, 50, 50), at(&[r.clone()], 0.0, 10, 50)) == (1.0, 0.0));
        let area: f32 = cover(&[PathMask::ellipse(1.0)], 0.0, 200, 200).unwrap().iter().sum();
        assert!((area / (std::f32::consts::PI * 70.0 * 70.0) - 1.0).abs() < 0.005, "a circle: {area}");
        let e = PathMask { mode: MaskMode::Subtract, ..PathMask::ellipse(1.0) };
        assert!((at(&[r.clone(), e.clone()], 0.0, 50, 50), at(&[r.clone(), e.clone()], 0.0, 22, 22)) == (0.0, 1.0));
        assert_eq!(at(&[e], 0.0, 2, 2), 1.0, "taken from everything");
        let soft = PathMask { feather: 0.2, ..r.clone() };
        assert!((at(&[soft.clone()], 0.0, 20, 50) - 0.5).abs() < 0.05 && at(&[soft], 0.0, 26, 50) < 0.95);
        assert!(cover(&[PathMask { mode: MaskMode::Path, ..r.clone() }], 0.0, 9, 9).is_none());
        // it moves right by half the box over 4 beats
        let mut k = r.clone();
        let there: Vec<Pt> = r.points.iter().map(|p| Pt { x: p.x + 0.5, ..*p }).collect();
        k.key(0.0, r.points.clone());
        k.key(4.0, there);
        k.keys[0].ease = Ease::Linear;
        assert!((k.shape(2.0)[0].x - 0.45).abs() < 1e-6 && k.check().is_ok());
        assert!(PathMask { points: vec![Pt::at(f32::NAN, 0.0)], ..r }.check().is_err());
    }
}
