//! What a note does while it sounds: a drawn pitch curve, vibrato, and curves for pressure,
//! slide and pan. Times are beats from the note's start.

use super::automation::bend as ease;
use super::project::Note;
use crate::plugins::Expr;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::Arc;

/// More points than this in one curve are dropped (files and clients are untrusted).
pub const MAX_POINTS: usize = 4096;
/// The furthest a curve goes from the note, in semitones.
pub const MAX_SEMIS: f32 = 48.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// Beats from the note's start.
    pub t: f64,
    /// Semitones from the note's pitch (in an expression curve: its value).
    #[serde(rename = "v")]
    pub semis: f32,
    /// Shape of the way to the next point: 0 straight, >0 slow start, <0 fast start.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub curve: f32,
}

fn is_zero(x: &f32) -> bool {
    *x == 0.0
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteVibrato {
    /// Cents up and down.
    pub depth: f32,
    /// Cycles per second, or per beat when `synced`.
    pub rate: f32,
    pub synced: bool,
    /// Beats before it starts, and beats it takes to reach its depth.
    pub delay: f64,
    pub fade: f64,
}

impl Default for NoteVibrato {
    fn default() -> Self {
        Self { depth: 40.0, rate: 5.5, synced: false, delay: 0.25, fade: 0.25 }
    }
}

/// An LFO that was written into a curve: its settings and the curve before it, so that it can
/// be changed later (as long as the curve wasn't edited since).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Made {
    pub params: Vec<f32>,
    pub before: Vec<Point>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bend {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<Point>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vibrato: Option<NoteVibrato>,
    /// 0..1; empty: not set.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pressure: Vec<Point>,
    /// 0..1; empty: not set.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub slide: Vec<Point>,
    /// -1..1; empty: not set.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pan: Vec<Point>,
    /// The LFOs in these curves, at most one in each.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub made: Vec<Made>,
}

/// A curve's value at `t`: the first and last values hold outside it.
pub fn value(p: &[Point], t: f64) -> Option<f32> {
    let (first, last) = (p.first()?, p.last()?);
    if t <= first.t {
        return Some(first.semis);
    }
    let i = p.partition_point(|p| p.t <= t);
    if i >= p.len() {
        return Some(last.semis);
    }
    let (a, b) = (p[i - 1], p[i]);
    let k = ease(((t - a.t) / (b.t - a.t).max(1e-9)) as f32, a.curve);
    Some(a.semis + (b.semis - a.semis) * k)
}

pub(super) fn clean_points(p: &mut Vec<Point>, lo: f32, hi: f32) {
    p.retain(|p| p.t.is_finite() && p.semis.is_finite() && p.curve.is_finite());
    p.sort_by(|a, b| a.t.total_cmp(&b.t));
    p.truncate(MAX_POINTS);
    for p in p.iter_mut() {
        p.t = p.t.clamp(-1e6, 1e6);
        p.semis = p.semis.clamp(lo, hi);
        p.curve = p.curve.clamp(-1.0, 1.0);
    }
}

fn stretch_points(p: &[Point], f: f64) -> Vec<Point> {
    p.iter().map(|p| Point { t: p.t * f, ..*p }).collect()
}

/// The same curve with straight ways only.
pub fn straight(p: &[Point]) -> Vec<Point> {
    let mut out = Vec::with_capacity(p.len());
    for (i, a) in p.iter().enumerate() {
        out.push(Point { curve: 0.0, ..*a });
        if let Some(b) = p.get(i + 1).filter(|b| a.curve != 0.0 && b.t > a.t) {
            out.extend((1..16).map(|k| a.t + (b.t - a.t) * k as f64 / 16.0).map(|t| Point { t, semis: value(p, t).unwrap_or(a.semis), curve: 0.0 }));
        }
    }
    out
}

/// Both sides of a cut. A curved segment is cut into short straight ones, so that both sides
/// go through the pitches they had.
pub(super) fn cut_points(p: &[Point], at: f64) -> (Vec<Point>, Vec<Point>) {
    let Some(v) = value(p, at) else { return Default::default() };
    let mut whole: Vec<Point> = Vec::with_capacity(p.len() + 8);
    for (i, a) in p.iter().enumerate() {
        match p.get(i + 1) {
            Some(b) if a.curve != 0.0 && a.t < at && at < b.t => {
                const STEPS: usize = 16;
                for k in 0..STEPS {
                    let t = a.t + (b.t - a.t) * k as f64 / STEPS as f64;
                    whole.push(Point { t, semis: value(p, t).unwrap_or(a.semis), curve: 0.0 });
                }
            }
            _ => whole.push(*a),
        }
    }
    let mut left: Vec<Point> = whole.iter().filter(|p| p.t < at).copied().collect();
    left.push(Point { t: at, semis: v, curve: 0.0 });
    let mut right = vec![Point { t: 0.0, semis: v, curve: 0.0 }];
    // a point exactly at the cut keeps its shape
    if let Some(p) = whole.iter().rfind(|p| p.t == at) {
        right[0] = Point { t: 0.0, ..*p };
    }
    right.extend(whole.iter().filter(|p| p.t > at).map(|p| Point { t: p.t - at, ..*p }));
    (left, right)
}

impl Bend {
    /// The points of an expression curve.
    pub fn curve(&self, e: Expr) -> &Vec<Point> {
        match e {
            Expr::Pressure => &self.pressure,
            Expr::Slide => &self.slide,
            Expr::Pan => &self.pan,
        }
    }
    pub fn curve_mut(&mut self, e: Expr) -> &mut Vec<Point> {
        match e {
            Expr::Pressure => &mut self.pressure,
            Expr::Slide => &mut self.slide,
            Expr::Pan => &mut self.pan,
        }
    }
    /// Does it move the pitch?
    pub fn moves_pitch(&self) -> bool {
        !self.points.is_empty() || self.vibrato.is_some()
    }
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.vibrato.is_none() && self.pressure.is_empty() && self.slide.is_empty() && self.pan.is_empty()
    }

    /// Semitones from the note's pitch, `t` beats and `secs` seconds after it started.
    pub fn at(&self, t: f64, secs: f64) -> f64 {
        let mut s = value(&self.points, t).unwrap_or(0.0) as f64;
        if let Some(v) = &self.vibrato {
            if t > v.delay {
                let on = if v.fade > 0.0 { ((t - v.delay) / v.fade).min(1.0) } else { 1.0 };
                // from the moment it starts, so it leaves the note's pitch smoothly
                let cycles = v.rate as f64 * if v.synced { t - v.delay } else { secs * (1.0 - v.delay.max(0.0) / t) };
                s += (cycles * std::f64::consts::TAU).sin() * on * v.depth as f64 / 100.0;
            }
        }
        s
    }

    /// Sorted and within limits; `None` when nothing is left.
    pub fn clean(mut self) -> Option<Bend> {
        clean_points(&mut self.points, -MAX_SEMIS, MAX_SEMIS);
        clean_points(&mut self.pressure, 0.0, 1.0);
        clean_points(&mut self.slide, 0.0, 1.0);
        clean_points(&mut self.pan, -1.0, 1.0);
        self.made.truncate(4);
        self.made.retain(|m| m.params.len() <= 64 && m.params.iter().all(|p| p.is_finite()));
        for m in &mut self.made {
            clean_points(&mut m.before, -MAX_SEMIS, MAX_SEMIS);
        }
        self.vibrato = self.vibrato.filter(|v| v.depth.is_finite() && v.rate.is_finite() && v.delay.is_finite() && v.fade.is_finite()).map(|v| NoteVibrato {
            depth: v.depth.clamp(0.0, 1200.0),
            rate: v.rate.clamp(0.0, 50.0),
            synced: v.synced,
            delay: v.delay.clamp(0.0, 1e6),
            fade: v.fade.clamp(0.0, 1e6),
        });
        (!self.is_empty()).then_some(self)
    }

    /// The same shape over a note `f` times as long (vibrato keeps its speed).
    pub fn stretch(&self, f: f64) -> Bend {
        Bend {
            points: stretch_points(&self.points, f),
            vibrato: self.vibrato.map(|v| NoteVibrato { delay: v.delay * f, fade: v.fade * f, ..v }),
            pressure: stretch_points(&self.pressure, f),
            slide: stretch_points(&self.slide, f),
            pan: stretch_points(&self.pan, f),
            made: Vec::new(),
        }
    }

    /// Played backwards over a note of `len` beats (vibrato stays as it is).
    pub fn reversed(&self, len: f64) -> Bend {
        let back = |p: &[Point]| -> Vec<Point> {
            // (a segment's shape belongs to the point before it, and turns round)
            (0..p.len()).rev().map(|i| Point { t: len - p[i].t, semis: p[i].semis, curve: if i > 0 { -p[i - 1].curve } else { 0.0 } }).collect()
        };
        Bend { points: back(&self.points), vibrato: self.vibrato, pressure: back(&self.pressure), slide: back(&self.slide), pan: back(&self.pan), made: Vec::new() }
    }

    /// The parts before and after `at`.
    pub fn cut(&self, at: f64) -> (Bend, Bend) {
        let (p, z, y, x) = (cut_points(&self.points, at), cut_points(&self.pressure, at), cut_points(&self.slide, at), cut_points(&self.pan, at));
        let late = self.vibrato.map(|v| {
            let gone = (at - v.delay).max(0.0);
            NoteVibrato { delay: (v.delay - at).max(0.0), fade: (v.fade - gone).max(0.0), ..v }
        });
        (Bend { points: p.0, vibrato: self.vibrato, pressure: z.0, slide: y.0, pan: x.0, made: Vec::new() }, Bend { points: p.1, vibrato: late, pressure: z.1, slide: y.1, pan: x.1, made: Vec::new() })
    }
}

/// The fewest points that stay within `cents` of the curve through `p` (curved segments are
/// kept as they are).
pub fn simplify(p: &[Point], cents: f32) -> Vec<Point> {
    if p.len() < 3 {
        return p.to_vec();
    }
    let mut keep = vec![false; p.len()];
    (keep[0], keep[p.len() - 1]) = (true, true);
    for i in 0..p.len() - 1 {
        if p[i].curve != 0.0 {
            (keep[i], keep[i + 1]) = (true, true);
        }
    }
    let marks: Vec<usize> = (0..p.len()).filter(|&i| keep[i]).collect();
    let mut todo: Vec<(usize, usize)> = marks.windows(2).map(|w| (w[0], w[1])).collect();
    while let Some((a, b)) = todo.pop() {
        let line = |i: usize| p[a].semis + (p[b].semis - p[a].semis) * ((p[i].t - p[a].t) / (p[b].t - p[a].t).max(1e-9)) as f32;
        let far = (a + 1..b).map(|i| (i, (p[i].semis - line(i)).abs())).max_by(|x, y| x.1.total_cmp(&y.1));
        if let Some((i, _)) = far.filter(|f| f.1 * 100.0 > cents) {
            keep[i] = true;
            todo.extend([(a, i), (i, b)]);
        }
    }
    p.iter().zip(keep).filter(|x| x.1).map(|x| *x.0).collect()
}

/// A curve out of values as they came in (time, value): each holds until the next, but ones
/// that follow each other quickly are a movement. Within `cents` of them.
pub fn from_steps(v: &[(f64, f32)], len: f64, cents: f32) -> Vec<Point> {
    const QUICK: f64 = 0.1;
    let mut out: Vec<Point> = Vec::with_capacity(v.len());
    for (i, &(t, semis)) in v.iter().enumerate().take_while(|(_, p)| p.0 <= len) {
        let p = Point { t, semis, curve: 0.0 };
        match out.last().copied() {
            Some(l) if t - l.t < 1e-6 => *out.last_mut().unwrap_or(&mut p.clone()) = p,
            Some(l) => {
                if t - l.t > QUICK {
                    out.push(Point { t: t - 0.01, ..l });
                }
                out.push(p);
            }
            // (before the first one a note is as it began)
            None if i == 0 && t > QUICK => out.extend([Point::default(), Point { t: t - 0.01, ..Default::default() }, p]),
            None => out.push(Point { t: 0.0, ..p }),
        }
    }
    let mut out = simplify(&out, cents);
    while out.len() > MAX_POINTS {
        out = simplify(&out, cents * 4.0).into_iter().step_by(2).collect();
    }
    out
}

/// `p` with the stretch from the first to the last of `new` replaced by it.
pub fn redraw(p: &[Point], new: &[Point]) -> Vec<Point> {
    let (Some(a), Some(b)) = (new.first(), new.last()) else { return p.to_vec() };
    let mut out = Vec::new();
    if p.first().is_some_and(|p| p.t < a.t) {
        out = cut_points(p, a.t).0;
    }
    out.extend_from_slice(new);
    if p.last().is_some_and(|p| p.t > b.t) {
        out.extend(cut_points(p, b.t).1.into_iter().map(|p| Point { t: p.t + b.t, ..p }));
    }
    // (where old and new meet at the same pitch, one point does)
    out.dedup_by(|b, a| a.t == b.t && (a.semis - b.semis).abs() < 1e-4 && a.curve == 0.0);
    out
}

/// Ready-made moves of the pitch line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Scoop,
    Fall,
    GlideToNext,
    Flatten,
    Simplify,
}

impl Shape {
    pub const ALL: [Shape; 5] = [Shape::Scoop, Shape::Fall, Shape::GlideToNext, Shape::Flatten, Shape::Simplify];
    pub fn name(self) -> &'static str {
        match self {
            Shape::Scoop => "Scoop",
            Shape::Fall => "Fall",
            Shape::GlideToNext => "Glide to next",
            Shape::Flatten => "Flatten",
            Shape::Simplify => "Simplify",
        }
    }
    pub fn help(self) -> &'static str {
        match self {
            Shape::Scoop => "Start two semitones low and slide up into the note",
            Shape::Fall => "Drop five semitones over the end of the note",
            Shape::GlideToNext => "Slide to the next note's pitch over the end of the note",
            Shape::Flatten => "Remove the pitch line and vibrato",
            Shape::Simplify => "Fewer points, the same shape (within 15 cents)",
        }
    }
}

/// A note's pitch line, a flat one if it has none.
pub fn line_of(n: &Note) -> Vec<Point> {
    match &n.bend {
        Some(b) if !b.points.is_empty() => b.points.clone(),
        _ => vec![Point::default(), Point { t: n.len, ..Default::default() }],
    }
}

/// `n`'s bend with the pitch line `points` (a flat one at the note's pitch is none).
pub fn with_line(n: &Note, points: Vec<Point>) -> Option<Arc<Bend>> {
    let mut b = n.bend.as_deref().cloned().unwrap_or_default();
    b.points = if points.iter().all(|p| p.semis == 0.0) { Vec::new() } else { points };
    b.clean().map(Arc::new)
}

/// `n`'s bend with the curve `points` for `e`.
pub fn with_curve(n: &Note, e: Expr, points: Vec<Point>) -> Option<Arc<Bend>> {
    let mut b = n.bend.as_deref().cloned().unwrap_or_default();
    *b.curve_mut(e) = points;
    b.clean().map(Arc::new)
}

/// The note after `n`: of those starting together, the nearest in pitch.
pub fn next_note<'a>(all: &'a [Note], n: &Note) -> Option<&'a Note> {
    let off = |m: &Note| (m.pitch() - n.pitch()).abs();
    all.iter().filter(|m| !m.slide && m.start > n.start + 1e-9).min_by(|a, b| a.start.total_cmp(&b.start).then(off(a).total_cmp(&off(b))))
}

/// `n`'s bend after a ready-made move; `next` is the note after it.
pub fn shape(s: Shape, n: &Note, next: Option<&Note>) -> Option<Arc<Bend>> {
    let line = line_of(n);
    let end = |by: f64| {
        let a = n.len * 0.75;
        let from = value(&line, a).unwrap_or(0.0);
        redraw(&line, &[Point { t: a, semis: from, curve: 0.3 }, Point { t: n.len, semis: by as f32, curve: 0.0 }])
    };
    let points = match s {
        Shape::Scoop => {
            let t = (n.len * 0.25).min(0.125);
            redraw(&line, &[Point { t: 0.0, semis: -2.0, curve: -0.3 }, Point { t, semis: value(&line, t).unwrap_or(0.0), curve: 0.0 }])
        }
        Shape::Fall => end(-5.0),
        Shape::GlideToNext => match next {
            Some(m) => end(m.pitch() - n.pitch()),
            None => return n.bend.clone(),
        },
        Shape::Flatten => {
            let b = Bend { points: Vec::new(), vibrato: None, ..n.bend.as_deref().cloned().unwrap_or_default() };
            return b.clean().map(Arc::new);
        }
        Shape::Simplify => simplify(&line, 15.0),
    };
    with_line(n, points)
}

/// For `Note::bend`: cleaned as it is read, so a file or the clipboard can't bring in a bad one.
pub fn read<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Arc<Bend>>, D::Error> {
    Ok(Option::<Bend>::deserialize(d)?.and_then(Bend::clean).map(Arc::new))
}

pub fn write<S: Serializer>(b: &Option<Arc<Bend>>, s: S) -> Result<S::Ok, S::Error> {
    b.as_deref().serialize(s)
}

/// For `Note::tune`.
pub fn read_tune<'de, D: Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    let t = f32::deserialize(d)?;
    Ok(if t.is_finite() { t.clamp(-50.0, 50.0) } else { 0.0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(t: f64, semis: f32) -> Point {
        Point { t, semis, curve: 0.0 }
    }
    fn line() -> Bend {
        Bend { points: vec![p(0.0, 0.0), p(1.0, 2.0)], ..Default::default() }
    }

    #[test]
    fn bend_values() {
        let b = line();
        assert_eq!((b.at(0.5, 0.0), b.at(-1.0, 0.0), b.at(9.0, 0.0)), (1.0, 0.0, 2.0));
        let v = Bend { vibrato: Some(NoteVibrato { depth: 50.0, rate: 5.0, synced: false, delay: 0.5, fade: 0.0 }), ..Default::default() };
        let at: Vec<f64> = (0..400).map(|i| v.at(i as f64 / 100.0, i as f64 / 200.0)).collect();
        assert!(at[..=50].iter().all(|x| *x == 0.0), "still before the delay");
        assert!(at.iter().all(|x| x.abs() <= 0.5 + 1e-9));
        assert!(at.iter().cloned().fold(0.0, f64::max) > 0.45);
    }

    #[test]
    fn bend_cut_and_stretch() {
        let (a, b) = line().cut(0.5);
        assert_eq!((a.at(0.5, 0.0), b.at(0.0, 0.0), b.at(0.5, 0.0)), (1.0, 1.0, 2.0));
        assert_eq!(line().stretch(2.0).at(1.0, 0.0), 1.0);
        // a curved segment sounds the same on both sides
        let c = Bend { points: vec![Point { curve: 0.6, ..p(0.0, 0.0) }, p(1.0, 12.0)], ..Default::default() };
        let (a, b) = c.cut(0.4);
        for i in 0..=100 {
            let t = i as f64 / 100.0;
            let got = if t < 0.4 { a.at(t, 0.0) } else { b.at(t - 0.4, 0.0) };
            assert!((got - c.at(t, 0.0)).abs() < 0.1, "at {t}: {got}, {}", c.at(t, 0.0));
        }
    }

    #[test]
    fn bad_bends_are_cleaned() {
        let b = Bend { points: vec![p(1.0, 1e30), p(f64::NAN, 1.0), p(0.0, f32::NAN), p(0.5, 1.0)], ..Default::default() }.clean().unwrap();
        assert_eq!(b.points, vec![p(0.5, 1.0), p(1.0, 48.0)]);
        let many = Bend { points: (0..1_000_000).map(|i| p(i as f64, 0.0)).collect(), ..Default::default() }.clean().unwrap();
        assert_eq!(many.points.len(), MAX_POINTS);
        assert!(Bend::default().clean().is_none());
        // through a file
        let n: Note = serde_json::from_str(r#"{"start":0,"len":1,"key":60,"vel":100,"tune":900,"bend":{"points":[{"t":1,"v":99},{"t":0,"v":1}]}}"#).unwrap();
        assert_eq!(n.tune, 50.0);
        assert_eq!(n.bend.unwrap().points, vec![p(0.0, 1.0), p(1.0, 48.0)]);
    }

    #[test]
    fn set_pitch_splits() {
        let mut n = Note::default();
        n.set_pitch(60.387);
        assert!(n.key == 60 && (n.tune - 38.7).abs() < 0.01 && (n.pitch() - 60.387).abs() < 1e-6);
        n.set_pitch(-5.0);
        assert_eq!((n.key, n.tune), (0, 0.0));
        n.set_pitch(200.0);
        assert_eq!((n.key, n.tune), (127, 0.0));
    }

    #[test]
    fn plain_notes_save_as_before() {
        let j = serde_json::to_string(&Note { len: 1.0, key: 60, vel: 100, ..Default::default() }).unwrap();
        assert!(!j.contains("tune") && !j.contains("bend"), "{j}");
        let n = Note { tune: 38.7, bend: Some(Arc::new(line())), ..Default::default() };
        let back: Note = serde_json::from_str(&serde_json::to_string(&n).unwrap()).unwrap();
        assert!(back.tune == n.tune && back.bend == n.bend);
    }

    #[test]
    fn simpler_and_redrawn() {
        let wave: Vec<Point> = (0..=1000).map(|i| p(i as f64 / 1000.0, (i as f32 / 160.0).sin())).collect();
        let few = simplify(&wave, 5.0);
        assert!(few.len() < 60, "{}", few.len());
        for q in &wave {
            assert!((value(&few, q.t).unwrap() - q.semis).abs() <= 0.0501);
        }
        // the part drawn anew, the rest as it was
        let new = redraw(&line().points, &[p(0.25, 5.0), p(0.5, 5.0)]);
        for (t, v) in [(0.2, 0.4), (0.3, 5.0), (0.45, 5.0), (0.75, 1.5)] {
            assert!((value(&new, t).unwrap() - v).abs() < 1e-4, "at {t}: {new:?}");
        }
        assert_eq!(redraw(&line().points, &[p(0.0, 1.0), p(1.0, 1.0)]), vec![p(0.0, 1.0), p(1.0, 1.0)]);
    }

    #[test]
    fn shapes() {
        let n = Note { len: 2.0, key: 60, vel: 100, ..Default::default() };
        let next = Note { start: 2.0, len: 1.0, key: 67, vel: 100, ..Default::default() };
        let at = |b: &Option<Arc<Bend>>, t| b.as_ref().unwrap().at(t, 0.0);
        let s = shape(Shape::Scoop, &n, None);
        assert_eq!((at(&s, 0.0), at(&s, 0.125), at(&s, 1.0)), (-2.0, 0.0, 0.0));
        let g = shape(Shape::GlideToNext, &n, Some(&next));
        assert_eq!((at(&g, 1.5), at(&g, 2.0)), (0.0, 7.0));
        let mut m = n.clone();
        m.bend = shape(Shape::Fall, &n, None);
        assert_eq!(at(&m.bend, 2.0), -5.0);
        assert!(shape(Shape::Flatten, &m, None).is_none());
    }
}
