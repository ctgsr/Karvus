//! Working on own shapes: round edges, cuts all the way round, mirrored halves, and shapes
//! joined with, cut out of or kept where they meet another.

use super::mesh::{self, cross, norm, sub};
use super::{What, M34, V3};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

pub type Faces = Vec<Vec<u32>>;

/// An edit of a shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Carve {
    /// Points and faces of its own, to change by hand.
    Own,
    /// Take the edge off: the edges between these points (none given: every sharp one), `steps`
    /// times rounder.
    Bevel {
        #[serde(default)]
        points: Vec<u32>,
        width: f32,
        #[serde(default = "one")]
        steps: u32,
    },
    /// A cut through the row of four-sided faces that starts at the edge between two points,
    /// `at` of the way along it.
    Loop {
        edge: [u32; 2],
        #[serde(default = "half")]
        at: f32,
    },
    /// Its left half becomes the mirror image of the right one, and stays that (false: both
    /// halves are its own again).
    Mirror(bool),
    /// With another object, which is used up.
    Join(u64),
    CutOut(u64),
    Common(u64),
}

fn one() -> u32 {
    1
}
fn half() -> f32 {
    0.5
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn add(a: V3, b: V3, k: f32) -> V3 {
    [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k]
}

/// The way a face looks (longer for a bigger one).
fn facing(p: &[V3], f: &[u32]) -> V3 {
    let o = p[f[0] as usize];
    (1..f.len() - 1).fold([0.0; 3], |n, i| add(n, cross(sub(p[f[i] as usize], o), sub(p[f[i + 1] as usize], o)), 1.0))
}

/// Edges (as they go round a face) and the faces they are of.
fn edges(faces: &Faces) -> HashMap<(u32, u32), usize> {
    faces.iter().enumerate().flat_map(|(i, f)| (0..f.len()).map(move |k| ((f[k], f[(k + 1) % f.len()]), i))).collect()
}

/// Take the edges off that `sharp` picks. Answers the points of the new faces.
fn bevel_once(points: &mut Vec<V3>, faces: &mut Faces, width: f32, sharp: &dyn Fn(u32, u32, f32) -> bool) -> HashSet<u32> {
    let of = edges(faces);
    let n: Vec<V3> = faces.iter().map(|f| norm(facing(points, f))).collect();
    let cut: HashSet<(u32, u32)> = of.iter().filter_map(|(&(a, b), &i)| {
        let j = *of.get(&(b, a))?;
        (i != j && sharp(a, b, dot(n[i], n[j]))).then_some((a, b))
    }).collect();
    let busy: HashSet<u32> = cut.iter().map(|e| e.0).collect();
    // no wider than fits between two edges
    let mut fit: HashMap<u32, f32> = HashMap::new();
    for &(a, b) in of.keys() {
        let l = mesh::len(sub(points[b as usize], points[a as usize])) * 0.45;
        for p in [a, b] {
            let e = fit.entry(p).or_insert(width);
            *e = e.min(l);
        }
    }
    let mut made: HashMap<(u32, u32, u32), u32> = HashMap::new();
    let mut new = HashSet::new();
    let old = points.clone();
    let mut point = |key: (u32, u32, u32), at: V3| {
        *made.entry(key).or_insert_with(|| {
            points.push(at);
            new.insert(points.len() as u32 - 1);
            points.len() as u32 - 1
        })
    };
    let along = |v: u32, to: u32| add(old[v as usize], norm(sub(old[to as usize], old[v as usize])), fit[&v]);
    const NONE: u32 = u32::MAX;
    // where each corner of each face goes to (two points where only other edges are cut)
    let mut corner: HashMap<(usize, u32), Vec<u32>> = HashMap::new();
    for (i, f) in faces.iter().enumerate() {
        for k in 0..f.len() {
            let (p, v, q) = (f[(k + f.len() - 1) % f.len()], f[k], f[(k + 1) % f.len()]);
            if !busy.contains(&v) {
                corner.insert((i, v), vec![v]);
                continue;
            }
            let got = match (cut.contains(&(p, v)), cut.contains(&(v, q))) {
                (true, true) => {
                    let (a, b) = (norm(sub(old[p as usize], old[v as usize])), norm(sub(old[q as usize], old[v as usize])));
                    // (inside the face, also where its outline turns inwards)
                    let s = dot(cross(b, a), n[i]);
                    let at = if s.abs() < 0.05 { add(old[v as usize], cross(n[i], b), fit[&v]) } else { add(add(old[v as usize], a, fit[&v] / s), b, fit[&v] / s) };
                    vec![point((v, i as u32, NONE), at)]
                }
                (true, false) => vec![point((v, NONE, q), along(v, q))],
                (false, true) => vec![point((v, NONE, p), along(v, p))],
                (false, false) => vec![point((v, NONE, p), along(v, p)), point((v, NONE, q), along(v, q))],
            };
            corner.insert((i, v), got);
        }
    }
    let mut out: Faces = Vec::new();
    for (i, f) in faces.iter().enumerate() {
        out.push(f.iter().flat_map(|v| corner[&(i, *v)].clone()).collect());
    }
    let mut strips: Vec<(u32, u32)> = cut.iter().copied().filter(|(a, b)| a < b).collect();
    strips.sort_unstable();
    for (a, b) in strips {
        let (i, j) = (of[&(a, b)], of[&(b, a)]);
        // (the corner's end at this edge)
        let (ia, ib) = (*corner[&(i, a)].last().unwrap_or(&a), corner[&(i, b)][0]);
        let (jb, ja) = (*corner[&(j, b)].last().unwrap_or(&b), corner[&(j, a)][0]);
        out.push(vec![ib, ia, ja, jb]);
    }
    // the hole at each corner
    let mut ends: Vec<u32> = busy.into_iter().collect();
    ends.sort_unstable();
    for v in ends {
        let next: HashMap<u32, usize> = faces.iter().enumerate().filter_map(|(i, f)| Some((f[(f.iter().position(|x| *x == v)? + 1) % f.len()], i))).collect();
        let Some(first) = next.keys().min().copied() else { continue };
        let (mut round, mut at) = (Vec::new(), first);
        for _ in 0..next.len() {
            let Some(&i) = next.get(&at) else { break };
            let mut c = corner[&(i, v)].clone();
            c.reverse();
            round.extend(c);
            // the edge before v in this face is the next one round
            let f = &faces[i];
            let k = f.iter().position(|x| *x == v).unwrap_or(0);
            at = f[(k + f.len() - 1) % f.len()];
        }
        if at != first {
            continue;
        }
        round.dedup();
        if round.len() > 1 && round.first() == round.last() {
            round.pop();
        }
        if round.len() >= 3 {
            out.push(round);
        }
    }
    for f in out.iter_mut() {
        f.dedup();
        if f.len() > 1 && f.first() == f.last() {
            f.pop();
        }
    }
    out.retain(|f| f.len() >= 3);
    *faces = out;
    new
}

pub fn bevel(points: &mut Vec<V3>, faces: &mut Faces, sel: &[u32], width: f32, steps: u32) -> Result<()> {
    if !(width.is_finite() && width > 0.0) {
        bail!("the width has to be above 0");
    }
    if faces.len() > 20_000 {
        bail!("the shape has too many faces for this");
    }
    let sel: HashSet<u32> = sel.iter().copied().collect();
    let was = points.len();
    let mut new = bevel_once(points, faces, width, &|a, b, turn| if sel.is_empty() { turn < 0.98 } else { sel.contains(&a) && sel.contains(&b) });
    if points.len() == was {
        bail!("no edge there: select both of its points");
    }
    let mut w = width;
    for _ in 1..steps.clamp(1, 4) {
        w *= 0.45;
        let edge = new.clone();
        new.extend(bevel_once(points, faces, w, &|a, b, turn| turn < 0.995 && edge.contains(&a) && edge.contains(&b)));
    }
    tidy(points, faces);
    Ok(())
}

pub fn cut_round(points: &mut Vec<V3>, faces: &mut Faces, edge: [u32; 2], at: f32) -> Result<Vec<u32>> {
    let of = edges(faces);
    let [a, b] = edge;
    if !of.contains_key(&(a, b)) && !of.contains_key(&(b, a)) {
        bail!("no edge there: select the two points of one");
    }
    let at = at.clamp(0.02, 0.98);
    // the edges the cut goes through, each the way round the first one is
    let mut mids: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut new = Vec::new();
    let mut split: Vec<(usize, (u32, u32), (u32, u32))> = Vec::new();
    let mut through = |points: &mut Vec<V3>, a: u32, b: u32| {
        let k = (a.min(b), a.max(b));
        *mids.entry(k).or_insert_with(|| {
            let (p, q) = (points[a as usize], points[b as usize]);
            points.push(add(p, sub(q, p), at));
            new.push(points.len() as u32 - 1);
            points.len() as u32 - 1
        })
    };
    through(points, a, b);
    for (from, to) in [(a, b), (b, a)] {
        // (the faces on one side of the edge, then on the other)
        let (mut x, mut y) = (from, to);
        while let Some(&i) = of.get(&(x, y)) {
            let f = &faces[i];
            if f.len() != 4 || split.iter().any(|s| s.0 == i) {
                break;
            }
            let k = f.iter().position(|v| *v == x).unwrap_or(0);
            let (c, d) = (f[(k + 2) % 4], f[(k + 3) % 4]);
            // x-y is across from d-c
            let turned = from == b;
            if turned { through(points, c, d) } else { through(points, d, c) };
            split.push((i, (x, y), (c, d)));
            (x, y) = (d, c);
        }
    }
    let m = |a: u32, b: u32| mids[&(a.min(b), a.max(b))];
    let mut out = Vec::new();
    for (i, f) in faces.iter().enumerate() {
        match split.iter().find(|s| s.0 == i) {
            Some(&(_, (x, y), (c, d))) => {
                out.push(vec![x, m(x, y), m(c, d), d]);
                out.push(vec![m(x, y), y, c, m(c, d)]);
            }
            // where the cut ends, the face gets a corner more
            None => out.push((0..f.len()).flat_map(|k| {
                let (a, b) = (f[k], f[(k + 1) % f.len()]);
                std::iter::once(a).chain(mids.get(&(a.min(b), a.max(b))).copied())
            }).collect()),
        }
    }
    *faces = out;
    Ok(new)
}

/// What is right of the middle (x above 0), cut there.
pub fn right_half(points: &mut Vec<V3>, faces: &mut Faces) {
    let mut mids: HashMap<(u32, u32), u32> = HashMap::new();
    for p in points.iter_mut().filter(|p| p[0].abs() < 1e-4) {
        p[0] = 0.0;
    }
    let mut out = Vec::new();
    for f in faces.iter() {
        let mut g = Vec::new();
        for k in 0..f.len() {
            let (a, b) = (f[k], f[(k + 1) % f.len()]);
            let (p, q) = (points[a as usize], points[b as usize]);
            if p[0] >= 0.0 {
                g.push(a);
            }
            if (p[0] > 0.0 && q[0] < 0.0) || (p[0] < 0.0 && q[0] > 0.0) {
                g.push(*mids.entry((a.min(b), a.max(b))).or_insert_with(|| {
                    let mut m = add(p, sub(q, p), p[0] / (p[0] - q[0]));
                    m[0] = 0.0;
                    points.push(m);
                    points.len() as u32 - 1
                }));
            }
        }
        if g.len() >= 3 && g.iter().any(|i| points[*i as usize][0] > 0.0) {
            out.push(g);
        }
    }
    *faces = out;
    tidy(points, faces);
}

/// Both halves of a mirrored shape: the faces from `faces.len()` on are the mirror images.
pub fn both_halves(points: &[V3], faces: &Faces) -> (Vec<V3>, Faces) {
    let mut p: Vec<V3> = points.iter().map(|p| if p[0].abs() < 1e-4 { [0.0, p[1], p[2]] } else { *p }).collect();
    let mut to: Vec<u32> = Vec::with_capacity(points.len());
    for i in 0..points.len() {
        if p[i][0] == 0.0 {
            to.push(i as u32);
        } else {
            p.push([-p[i][0], p[i][1], p[i][2]]);
            to.push(p.len() as u32 - 1);
        }
    }
    let other: Vec<Vec<u32>> = faces.iter().map(|f| f.iter().rev().map(|i| to.get(*i as usize).copied().unwrap_or(0)).collect()).collect();
    (p, faces.iter().cloned().chain(other).collect())
}

/// Points at the same place become one, points of no face go.
fn tidy(points: &mut Vec<V3>, faces: &mut Faces) {
    let mut at: HashMap<[i64; 3], u32> = HashMap::new();
    let mut new = Vec::new();
    for f in faces.iter_mut() {
        for i in f.iter_mut() {
            let p = points[*i as usize];
            *i = *at.entry(p.map(|v| (v as f64 * 2e4).round() as i64)).or_insert_with(|| {
                new.push(p);
                new.len() as u32 - 1
            });
        }
        f.dedup();
        if f.len() > 1 && f.first() == f.last() {
            f.pop();
        }
    }
    faces.retain(|f| f.len() >= 3);
    *points = new;
}

// ---------------------------------------------------------------- shapes with shapes

type D3 = [f64; 3];

fn d_dot(a: D3, b: D3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[derive(Clone, Debug)]
struct Poly {
    p: Vec<D3>,
    n: D3,
    w: f64,
}

impl Poly {
    fn new(p: Vec<D3>) -> Option<Self> {
        let o = p[0];
        let s = |a: D3, b: D3| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let mut n = [0.0; 3];
        for i in 1..p.len() - 1 {
            let (a, b) = (s(p[i], o), s(p[i + 1], o));
            n = [n[0] + a[1] * b[2] - a[2] * b[1], n[1] + a[2] * b[0] - a[0] * b[2], n[2] + a[0] * b[1] - a[1] * b[0]];
        }
        let l = d_dot(n, n).sqrt();
        (l > 1e-12).then(|| {
            let n = n.map(|v| v / l);
            Poly { w: d_dot(n, o), p, n }
        })
    }
    fn flip(&mut self) {
        self.p.reverse();
        self.n = self.n.map(|v| -v);
        self.w = -self.w;
    }
}

const EPS: f64 = 1e-6;

/// Space cut up by the faces of a shape. The parts are kept in a list, so depth costs nothing.
#[derive(Default)]
struct Tree {
    cuts: Vec<Cut>,
}

struct Cut {
    n: D3,
    w: f64,
    polys: Vec<Poly>,
    front: Option<usize>,
    back: Option<usize>,
}

/// `p` against a plane: what lies in it (facing as it does, or the other way), before and behind it.
#[derive(Default)]
struct Sorted {
    same: Vec<Poly>,
    other: Vec<Poly>,
    front: Vec<Poly>,
    back: Vec<Poly>,
}

fn sort(n: D3, w: f64, p: Poly, out: &mut Sorted) {
    let d: Vec<f64> = p.p.iter().map(|v| d_dot(n, *v) - w).collect();
    let (f, b) = (d.iter().any(|v| *v > EPS), d.iter().any(|v| *v < -EPS));
    match (f, b) {
        (false, false) => if d_dot(n, p.n) > 0.0 { out.same.push(p) } else { out.other.push(p) },
        (true, false) => out.front.push(p),
        (false, true) => out.back.push(p),
        (true, true) => {
            let (mut fs, mut bs) = (Vec::new(), Vec::new());
            for i in 0..d.len() {
                let j = (i + 1) % d.len();
                if d[i] >= -EPS {
                    fs.push(p.p[i]);
                }
                if d[i] <= EPS {
                    bs.push(p.p[i]);
                }
                if (d[i] > EPS && d[j] < -EPS) || (d[i] < -EPS && d[j] > EPS) {
                    let k = d[i] / (d[i] - d[j]);
                    let m = [0, 1, 2].map(|c| p.p[i][c] + (p.p[j][c] - p.p[i][c]) * k);
                    fs.push(m);
                    bs.push(m);
                }
            }
            if fs.len() >= 3 {
                out.front.push(Poly { p: fs, ..p.clone() });
            }
            if bs.len() >= 3 {
                out.back.push(Poly { p: bs, ..p });
            }
        }
    }
}

/// More pieces than this is given up on.
const MAX_PIECES: usize = 200_000;

impl Tree {
    fn of(polys: Vec<Poly>) -> Result<Self> {
        let mut t = Tree::default();
        t.add(polys)?;
        Ok(t)
    }
    fn add(&mut self, polys: Vec<Poly>) -> Result<()> {
        if polys.is_empty() {
            return Ok(());
        }
        let mut made = 0;
        if self.cuts.is_empty() {
            self.cuts.push(Cut { n: polys[0].n, w: polys[0].w, polys: vec![], front: None, back: None });
        }
        let mut todo = vec![(0usize, polys)];
        while let Some((i, polys)) = todo.pop() {
            let mut s = Sorted::default();
            made += polys.len();
            if made > MAX_PIECES * 20 || self.cuts.len() > MAX_PIECES {
                bail!("the shapes are too detailed for this");
            }
            let (n, w) = (self.cuts[i].n, self.cuts[i].w);
            for p in polys {
                sort(n, w, p, &mut s);
            }
            self.cuts[i].polys.append(&mut s.same);
            self.cuts[i].polys.append(&mut s.other);
            for (list, front) in [(s.front, true), (s.back, false)] {
                let Some(first) = list.first() else { continue };
                let at = if front { self.cuts[i].front } else { self.cuts[i].back };
                let at = at.unwrap_or_else(|| {
                    self.cuts.push(Cut { n: first.n, w: first.w, polys: vec![], front: None, back: None });
                    let k = self.cuts.len() - 1;
                    *(if front { &mut self.cuts[i].front } else { &mut self.cuts[i].back }) = Some(k);
                    k
                });
                todo.push((at, list));
            }
        }
        Ok(())
    }
    /// Inside out.
    fn flip(&mut self) {
        for c in &mut self.cuts {
            c.polys.iter_mut().for_each(Poly::flip);
            c.n = c.n.map(|v| -v);
            c.w = -c.w;
            std::mem::swap(&mut c.front, &mut c.back);
        }
    }
    /// What of `polys` isn't inside this.
    fn outside(&self, polys: Vec<Poly>) -> Vec<Poly> {
        if self.cuts.is_empty() {
            return polys;
        }
        let mut out = Vec::new();
        let mut todo = vec![(0usize, polys)];
        while let Some((i, polys)) = todo.pop() {
            let c = &self.cuts[i];
            let mut s = Sorted::default();
            for p in polys {
                sort(c.n, c.w, p, &mut s);
            }
            s.front.append(&mut s.same);
            s.back.append(&mut s.other);
            match c.front {
                Some(f) if !s.front.is_empty() => todo.push((f, s.front)),
                _ => out.append(&mut s.front),
            }
            if let Some(b) = c.back.filter(|_| !s.back.is_empty()) {
                todo.push((b, s.back));
            }
        }
        out
    }
    fn clip(&mut self, by: &Tree) {
        for c in &mut self.cuts {
            c.polys = by.outside(std::mem::take(&mut c.polys));
        }
    }
    fn polys(self) -> Vec<Poly> {
        self.cuts.into_iter().flat_map(|c| c.polys).collect()
    }
}

/// The faces of a shape, placed, in pieces that bulge outwards.
fn polys(w: &What, m: &M34) -> Result<Vec<Poly>> {
    let What::Mesh { points, faces, mirror, .. } = &mesh::to_own(w)? else { bail!("not a shape") };
    let (points, faces) = if *mirror { both_halves(points, faces) } else { (points.clone(), faces.clone()) };
    let at: Vec<D3> = points.iter().map(|p| m.point(*p).map(|v| v as f64)).collect();
    let mut out = Vec::new();
    for f in &faces {
        let p: Vec<D3> = f.iter().map(|i| at[*i as usize]).collect();
        let Some(whole) = Poly::new(p.clone()) else { continue };
        let k = p.len();
        let bulges = (0..k).all(|i| {
            let (a, b, c) = (p[i], p[(i + 1) % k], p[(i + 2) % k]);
            let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - b[0], c[1] - b[1], c[2] - b[2]]);
            d_dot([u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]], whole.n) >= -1e-12
        });
        let flat = p.iter().all(|v| (d_dot(whole.n, *v) - whole.w).abs() < EPS * 0.5);
        if bulges && flat {
            out.push(whole);
        } else {
            out.extend(mesh::cut_up(&points, f).into_iter().filter_map(|t| Poly::new(t.map(|i| at[i as usize]).to_vec())));
        }
    }
    if out.len() > 12_000 {
        bail!("the shape is too detailed for this ({} faces)", out.len());
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum With {
    Join,
    CutOut,
    Common,
}

/// `a` with `b`, which is at `m` seen from `a`.
pub fn combine(a: &What, b: &What, m: &M34, how: With) -> Result<What> {
    let (pa, pb) = (polys(a, &M34::ID)?, polys(b, m)?);
    let (mut a, mut b) = (Tree::of(pa)?, Tree::of(pb)?);
    // (all three are a union, of the right insides out)
    match how {
        With::Join => {
            a.clip(&b);
            b.clip(&a);
            b.flip();
            b.clip(&a);
            b.flip();
        }
        With::CutOut => {
            a.flip();
            a.clip(&b);
            b.clip(&a);
            b.flip();
            b.clip(&a);
            b.flip();
        }
        With::Common => {
            a.flip();
            b.clip(&a);
            b.flip();
            a.clip(&b);
            b.clip(&a);
        }
    }
    a.add(b.polys())?;
    if how != With::Join {
        a.flip();
    }
    let all = a.polys();
    if all.is_empty() {
        bail!("nothing would be left");
    }
    let (mut points, mut faces): (Vec<V3>, Faces) = (Vec::new(), Vec::new());
    for p in &all {
        let from = points.len() as u32;
        points.extend(p.p.iter().map(|v| v.map(|x| x as f32)));
        faces.push((from..points.len() as u32).collect());
    }
    tidy(&mut points, &mut faces);
    merge(&points, &mut faces);
    let mut used = points.clone();
    tidy(&mut used, &mut faces);
    if faces.is_empty() || used.len() > 100_000 || faces.len() > 100_000 {
        bail!("the shapes are too detailed for this");
    }
    Ok(What::Mesh { points: used, faces, smooth: false, mirror: false })
}

/// Pieces of one flat face go together again where they share a whole edge and still bulge.
fn merge(points: &[V3], faces: &mut Faces) {
    let mut left = true;
    let mut rounds = 0;
    while left && rounds < 12 {
        left = false;
        rounds += 1;
        let of = edges(faces);
        let n: Vec<V3> = faces.iter().map(|f| norm(facing(points, f))).collect();
        let mut gone = vec![false; faces.len()];
        for i in 0..faces.len() {
            if gone[i] {
                continue;
            }
            for k in 0..faces[i].len() {
                let (a, b) = (faces[i][k], faces[i][(k + 1) % faces[i].len()]);
                let Some(&j) = of.get(&(b, a)).filter(|j| **j > i && !gone[**j] && dot(n[i], n[**j]) > 0.99999) else { continue };
                let (f, g) = (&faces[i], &faces[j]);
                let Some(q) = g.iter().position(|x| *x == b) else { continue };
                // round the first from b to a, then the second from a to b
                let mut all: Vec<u32> = (1..=f.len()).map(|s| f[(k + s) % f.len()]).collect();
                all.extend((2..g.len()).map(|s| g[(q + s) % g.len()]));
                let c = all.len();
                let ok = all.iter().collect::<HashSet<_>>().len() == c && c <= 64 && (0..c).all(|s| {
                    let p = |d: usize| points[all[(s + d) % c] as usize];
                    dot(cross(sub(p(1), p(0)), sub(p(2), p(1))), n[i]) >= -1e-7
                });
                if ok {
                    faces[i] = all;
                    gone[j] = true;
                    left = true;
                    break;
                }
            }
        }
        let mut k = 0;
        faces.retain(|_| {
            k += 1;
            !gone[k - 1]
        });
    }
}

/// One edit of the object `id` of a scene (the scene's start is when places count).
pub fn apply(s: &mut super::Space, id: u64, how: &Carve) -> Result<Vec<u32>> {
    let find = |s: &super::Space, id: u64| s.nodes.iter().position(|n| n.id == id).ok_or_else(|| anyhow!("the scene has no object {id}"));
    let i = find(s, id)?;
    if !s.nodes[i].what.is_solid() {
        bail!("{} isn't a solid shape", s.nodes[i].name);
    }
    if let Carve::Join(b) | Carve::CutOut(b) | Carve::Common(b) = how {
        let j = find(s, *b)?;
        if i == j || !s.nodes[j].what.is_solid() {
            bail!("give another solid shape");
        }
        let none = HashMap::new();
        let now = super::Now { t: 0.0, beat: 0.0, spb: 0.5, onsets: &none };
        let at = |id: u64| {
            let mut t = s.clone();
            // (as if it was a parent: where its first copy is)
            t.nodes.push(super::Node { id: u64::MAX, parent: Some(id), ..Default::default() });
            super::above(&t, &now, u64::MAX)
        };
        let m = at(id).inverse().ok_or_else(|| anyhow!("the shape is flat"))?.mul(&at(*b));
        let with = match how {
            Carve::Join(_) => With::Join,
            Carve::CutOut(_) => With::CutOut,
            _ => With::Common,
        };
        let w = combine(&s.nodes[i].what, &s.nodes[j].what, &m, with)?;
        s.nodes[i].what = w;
        s.nodes[i].sides.clear();
        s.remove(*b);
        return Ok(Vec::new());
    }
    let n = &mut s.nodes[i];
    if !matches!(n.what, What::Mesh { .. }) {
        let w = mesh::to_own(&n.what)?;
        // (its faces are in the order of a cube's sides; other shapes' are cut up)
        if n.what == What::Cube {
            n.sides.iter_mut().for_each(|s| s.side = What::Cube.side(&s.side).unwrap_or(0).to_string());
        } else {
            n.sides.clear();
        }
        n.what = w;
    }
    let What::Mesh { points, faces, mirror, .. } = &mut n.what else { bail!("not a shape") };
    let count = faces.len();
    let new = match how {
        Carve::Bevel { points: sel, width, steps } => {
            if sel.iter().any(|i| *i as usize >= points.len()) {
                bail!("the shape has no such point");
            }
            bevel(points, faces, sel, *width, *steps)?;
            Vec::new()
        }
        Carve::Loop { edge, at } => cut_round(points, faces, *edge, *at)?,
        Carve::Mirror(true) if !*mirror => {
            right_half(points, faces);
            if faces.is_empty() {
                bail!("nothing of the shape is on its right side (x above 0)");
            }
            *mirror = true;
            Vec::new()
        }
        Carve::Mirror(false) if *mirror => {
            (*points, *faces) = both_halves(points, faces);
            *mirror = false;
            Vec::new()
        }
        _ => Vec::new(),
    };
    // (faces keep their numbers when an edge is taken off, but not when they are cut)
    if faces.len() != count && !matches!(how, Carve::Bevel { .. } | Carve::Mirror(false)) {
        n.sides.clear();
    }
    let n = &mut s.nodes[i];
    n.sides.retain(|s| n.what.side(&s.side).is_some());
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube() -> (Vec<V3>, Faces) {
        let What::Mesh { points, faces, .. } = mesh::to_own(&What::Cube).unwrap() else { panic!() };
        (points, faces)
    }
    /// Every edge has a face on both sides.
    fn closed(f: &Faces) -> bool {
        let e = edges(f);
        e.len() == f.iter().map(|f| f.len()).sum::<usize>() && e.keys().all(|(a, b)| e.contains_key(&(*b, *a)))
    }
    fn volume(p: &[V3], f: &Faces) -> f32 {
        f.iter().flat_map(|f| (1..f.len() - 1).map(move |i| [f[0], f[i], f[i + 1]])).map(|t| dot(p[t[0] as usize], cross(p[t[1] as usize], p[t[2] as usize])) / 6.0).sum()
    }
    fn parts(w: &What) -> (Vec<V3>, Faces) {
        if let What::Mesh { points, faces, .. } = w { (points.clone(), faces.clone()) } else { panic!() }
    }

    #[test]
    fn edges_come_off() {
        let (mut p, mut f) = cube();
        bevel(&mut p, &mut f, &[], 0.1, 1).unwrap();
        assert_eq!((f.len(), p.len()), (6 + 12 + 8, 24));
        // a cube without its edges: the strips' triangles and the corners' bits are gone
        assert!(closed(&f) && (volume(&p, &f) - 0.944).abs() < 0.01, "{}", volume(&p, &f));
        // one edge only
        let (mut p, mut f) = cube();
        let e: Vec<u32> = (0..8).filter(|i| p[*i as usize][0] > 0.0 && p[*i as usize][1] > 0.0).collect();
        bevel(&mut p, &mut f, &e, 0.2, 1).unwrap();
        assert!(closed(&f), "{f:?}");
        assert_eq!((f.len(), p.len()), (7, 10));
        assert!((volume(&p, &f) - 0.98).abs() < 1e-4, "{}", volume(&p, &f));
        // two edges that meet, and rounder
        let (mut p, mut f) = cube();
        let e: Vec<u32> = (0..8).filter(|i| p[*i as usize][1] > 0.0 && (p[*i as usize][0] > 0.0 || p[*i as usize][2] > 0.0)).collect();
        bevel(&mut p, &mut f, &e, 0.1, 1).unwrap();
        assert!(closed(&f), "{f:?}");
        let (mut p, mut f) = cube();
        bevel(&mut p, &mut f, &[], 0.2, 3).unwrap();
        assert!(closed(&f) && f.len() > 60 && (0.65..0.85).contains(&volume(&p, &f)), "{} {}", f.len(), volume(&p, &f));
        let (mut p, mut f) = cube();
        assert!(bevel(&mut p, &mut f, &[0], 0.1, 1).is_err());
    }

    #[test]
    fn cuts_go_round() {
        let (mut p, mut f) = cube();
        let a = p.iter().position(|q| *q == [-0.5, 0.5, 0.5]).unwrap() as u32;
        let b = p.iter().position(|q| *q == [0.5, 0.5, 0.5]).unwrap() as u32;
        let new = cut_round(&mut p, &mut f, [a, b], 0.25).unwrap();
        assert_eq!((new.len(), f.len()), (4, 10));
        assert!(closed(&f) && (volume(&p, &f) - 1.0).abs() < 1e-5);
        assert!(new.iter().all(|i| (p[*i as usize][0] + 0.25).abs() < 1e-5), "{:?}", new.iter().map(|i| p[*i as usize]).collect::<Vec<_>>());
        assert!(cut_round(&mut p, &mut f, [a, a], 0.5).is_err());
    }

    #[test]
    fn halves_mirror() {
        let (mut p, mut f) = cube();
        right_half(&mut p, &mut f);
        assert_eq!((p.len(), f.len()), (8, 5));
        let i = p.iter().position(|q| *q == [0.5, 0.5, 0.5]).unwrap();
        p[i][0] = 1.5;
        let (p, f) = both_halves(&p, &f);
        assert!(closed(&f) && p.contains(&[-1.5, 0.5, 0.5]));
        let w = What::Mesh { points: p, faces: f, smooth: false, mirror: true };
        assert!(mesh::build(&w).is_ok());
    }

    #[test]
    fn shapes_with_shapes() {
        let at = M34::at(0.5, 0.5, 0.5);
        for (how, want) in [(With::Join, 1.875), (With::CutOut, 0.875), (With::Common, 0.125)] {
            let (p, f) = parts(&combine(&What::Cube, &What::Cube, &at, how).unwrap());
            assert!((volume(&p, &f) - want).abs() < 1e-3, "{how:?}: {}", volume(&p, &f));
        }
        // a hole through it, round
        let hole = What::Cylinder { top: 1.0, sides: 24 };
        let m = M34::at(0.0, -1.0, 0.0).mul(&M34::scale(0.5, 2.0, 0.5));
        let (p, f) = parts(&combine(&What::Cube, &hole, &m, With::CutOut).unwrap());
        let disc = 24.0 * 0.5 * 0.0625 * (std::f32::consts::TAU / 24.0).sin();
        assert!((volume(&p, &f) - (1.0 - disc)).abs() < 1e-3, "{} {}", volume(&p, &f), 1.0 - disc);
        // round with round, which cuts up space a lot
        let (p, f) = parts(&combine(&What::Ball { sides: 48 }, &What::Ball { sides: 48 }, &M34::at(0.3, 0.05, 0.0), With::Join).unwrap());
        assert!((0.65..0.85).contains(&volume(&p, &f)), "{} faces, {}", f.len(), volume(&p, &f));
        assert!(combine(&What::Cube, &What::Cube, &M34::at(5.0, 0.0, 0.0), With::Common).is_err());
    }
}
