//! Meshes of the 3D scene: solids, turned and extruded outlines, own shapes, and their sides.

use super::{carve, model, Side, What, V3};
use crate::video::media::Image;
use anyhow::{bail, Result};
use std::ops::Range;
use std::sync::Arc;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: V3,
    pub normal: V3,
    pub uv: [f32; 2],
    /// Colour, and 1 where the picture shows.
    pub color: [f32; 4],
}

pub type Mesh = Vec<Vertex>;

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn len(a: V3) -> f32 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}
pub fn norm(a: V3) -> V3 {
    let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    if l > 1e-12 { a.map(|x| x / l) } else { [0.0, 1.0, 0.0] }
}

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 0.0];

/// A flat triangle.
fn tri(m: &mut Mesh, p: [V3; 3], color: [f32; 4]) {
    let n = norm(cross(sub(p[1], p[0]), sub(p[2], p[0])));
    m.extend(p.map(|pos| Vertex { pos, normal: n, uv: [0.0; 2], color }));
}
/// A flat four-cornered face, from the lower left round; a picture fills it.
fn quad(m: &mut Mesh, p: [V3; 4]) {
    let start = m.len();
    tri(m, [p[0], p[1], p[2]], WHITE);
    tri(m, [p[0], p[2], p[3]], WHITE);
    let uv = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    for (v, k) in m[start..].iter_mut().zip([0, 1, 2, 0, 2, 3]) {
        v.uv = uv[k];
    }
}

/// A face with the picture on it, `z` in front; `back`: seen from behind, not mirrored.
fn face(m: &mut Mesh, w: f32, h: f32, z: f32, back: bool) {
    let s = if back { -1.0 } else { 1.0 };
    let v = |x: f32, y: f32| Vertex { pos: [x * w * s, y * h, z], normal: [0.0, 0.0, s], uv: [x + 0.5, 0.5 - y], color: [1.0; 4] };
    let q = [v(-0.5, -0.5), v(0.5, -0.5), v(0.5, 0.5), v(-0.5, 0.5)];
    m.extend([q[0], q[1], q[2], q[0], q[2], q[3]]);
}

/// Width of a screen (its height is 1).
pub const SCREEN_W: f32 = 16.0 / 9.0;
const SCREEN_D: f32 = 0.06;

fn screen() -> Mesh {
    let mut m = Mesh::new();
    let (w, d) = (SCREEN_W, SCREEN_D);
    cube(&mut m, [w, 1.0, d], true);
    face(&mut m, w, 1.0, d * 0.5, false);
    face(&mut m, w, 1.0, -d * 0.5, true);
    m
}

fn cube(m: &mut Mesh, s: V3, open: bool) {
    let p = |x: f32, y: f32, z: f32| [x * s[0] * 0.5, y * s[1] * 0.5, z * s[2] * 0.5];
    quad(m, [p(1., -1., 1.), p(1., -1., -1.), p(1., 1., -1.), p(1., 1., 1.)]);
    quad(m, [p(-1., -1., -1.), p(-1., -1., 1.), p(-1., 1., 1.), p(-1., 1., -1.)]);
    quad(m, [p(-1., 1., 1.), p(1., 1., 1.), p(1., 1., -1.), p(-1., 1., -1.)]);
    quad(m, [p(-1., -1., -1.), p(1., -1., -1.), p(1., -1., 1.), p(-1., -1., 1.)]);
    if !open {
        quad(m, [p(-1., -1., 1.), p(1., -1., 1.), p(1., 1., 1.), p(-1., 1., 1.)]);
        quad(m, [p(1., -1., -1.), p(-1., -1., -1.), p(-1., 1., -1.), p(1., 1., -1.)]);
    }
}

/// `[radius, height]` points turned round the upright axis.
fn lathe(points: &[[f32; 2]], sides: u32, smooth: bool) -> Mesh {
    bands(points, sides, smooth).0
}

/// And which part of the outline each triangle is of, from the bottom.
fn bands(points: &[[f32; 2]], sides: u32, smooth: bool) -> (Mesh, Vec<usize>) {
    let n = sides.clamp(3, 128) as usize;
    let mut m = Mesh::new();
    // a picture goes round it once, from the bottom to the top of the outline
    let long: Vec<f32> = std::iter::once(0.0).chain(points.windows(2).scan(0.0, |l, w| {
        *l += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        Some(*l)
    })).collect();
    let all = long.last().copied().unwrap_or(1.0).max(1e-6);
    let dir = |i: usize| {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        [a.sin(), a.cos()]
    };
    for (k, w) in points.windows(2).enumerate() {
        let (v0, v1) = (1.0 - long[k] / all, 1.0 - long[k + 1] / all);
        let ([r0, y0], [r1, y1]) = (w[0], w[1]);
        let slope = norm([y1 - y0, r0 - r1, 0.0]);
        for i in 0..n {
            let (a, b) = (dir(i), dir(i + 1));
            let at = |d: [f32; 2], r: f32, y: f32| [d[0] * r, y, d[1] * r];
            let start = m.len();
            quad(&mut m, [at(a, r0, y0), at(b, r0, y0), at(b, r1, y1), at(a, r1, y1)]);
            for v in m[start..].iter_mut() {
                v.uv = [(i as f32 + v.uv[0]) / n as f32, if v.uv[1] > 0.5 { v0 } else { v1 }];
            }
            if smooth {
                for (k, v) in m[start..].iter_mut().enumerate() {
                    let d = if matches!(k, 0 | 3 | 5) { a } else { b };
                    v.normal = norm([d[0] * slope[0], slope[1], d[1] * slope[0]]);
                }
            }
        }
    }
    // where the shape touches the axis, half of each side has no area
    let flat = |t: &[Vertex]| {
        let c = cross(sub(t[1].pos, t[0].pos), sub(t[2].pos, t[0].pos));
        c.iter().all(|v| v.abs() < 1e-9)
    };
    let (mut out, mut of) = (Mesh::new(), Vec::new());
    for (i, t) in m.chunks_exact(3).enumerate().filter(|(_, t)| !flat(t)) {
        out.extend(t);
        of.push(i / (n * 2));
    }
    (out, of)
}

fn ball(sides: u32) -> Mesh {
    let n = (sides / 2).clamp(3, 48);
    let arc: Vec<[f32; 2]> = (0..=n).map(|i| (i as f32 / n as f32 * std::f32::consts::PI).sin_cos()).map(|(s, c)| [s * 0.5, -c * 0.5]).collect();
    let mut m = lathe(&arc, sides, true);
    for v in m.iter_mut() {
        v.normal = norm(v.pos);
    }
    m
}

fn ring(thick: f32, sides: u32) -> Mesh {
    let (n, k) = (sides.clamp(6, 128) as usize, 12usize);
    let mut m = Mesh::new();
    let at = |i: usize, j: usize| {
        let (sa, ca) = (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos();
        let (sb, cb) = (j as f32 / k as f32 * std::f32::consts::TAU).sin_cos();
        let r = 0.5 + thick * cb;
        ([ca * r, sa * r, thick * sb], [ca * cb, sa * cb, sb])
    };
    for i in 0..n {
        for j in 0..k {
            let q = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
            for x in [0, 1, 2, 0, 2, 3] {
                let uv = [(i + matches!(x, 1 | 2) as usize) as f32 / n as f32, (j + (x > 1) as usize) as f32 / k as f32];
                m.push(Vertex { pos: q[x].0, normal: q[x].1, uv, color: WHITE });
            }
        }
    }
    m
}

/// An outline in x, y pulled out along z.
fn extrude(points: &[[f32; 2]]) -> Mesh {
    let mut m = Mesh::new();
    let area: f32 = (0..points.len()).map(|i| (points[i], points[(i + 1) % points.len()])).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum();
    let mut p = points.to_vec();
    if area < 0.0 {
        p.reverse();
    }
    for t in ears(&p) {
        let f = |i: usize, z: f32| [p[t[i]][0], p[t[i]][1], z];
        tri(&mut m, [f(0, 0.5), f(1, 0.5), f(2, 0.5)], WHITE);
        tri(&mut m, [f(0, -0.5), f(2, -0.5), f(1, -0.5)], WHITE);
    }
    // a picture covers the front
    flat_uv(&mut m);
    for i in 0..p.len() {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        quad(&mut m, [[a[0], a[1], 0.5], [a[0], a[1], -0.5], [b[0], b[1], -0.5], [b[0], b[1], 0.5]]);
    }
    m
}

/// A picture over the whole shape, seen from the front.
pub fn flat_uv(m: &mut Mesh) {
    let (lo, hi) = bounds(m);
    for v in m.iter_mut() {
        v.uv = [(v.pos[0] - lo[0]) / (hi[0] - lo[0]).max(1e-6), 1.0 - (v.pos[1] - lo[1]) / (hi[1] - lo[1]).max(1e-6)];
    }
}

pub fn bounds(m: &Mesh) -> (V3, V3) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for x in m {
        for k in 0..3 {
            lo[k] = lo[k].min(x.pos[k]);
            hi[k] = hi[k].max(x.pos[k]);
        }
    }
    (lo, hi)
}

/// The way a face looks (longer for a bigger one), and its triangles.
fn cut_face(p: &[V3]) -> (V3, Vec<[usize; 3]>) {
    // seen along its normal it is flat, and may have any outline
    let mut n = [0.0f32; 3];
    for i in 0..p.len() {
        let c = cross(p[i], p[(i + 1) % p.len()]);
        n = [n[0] + c[0], n[1] + c[1], n[2] + c[2]];
    }
    let u = norm(sub(p[1], p[0]));
    let v = cross(norm(n), u);
    let dot = |a: V3, b: V3| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let flat: Vec<[f32; 2]> = p.iter().map(|q| [dot(*q, u), dot(*q, v)]).collect();
    (n, ears(&flat))
}

/// The triangles of a face, by its points' numbers.
pub fn cut_up(points: &[V3], f: &[u32]) -> Vec<[u32; 3]> {
    let p: Vec<V3> = f.iter().map(|i| points[*i as usize]).collect();
    cut_face(&p).1.into_iter().map(|t| t.map(|i| f[i])).collect()
}

/// Points and faces of your own.
fn own(points: &[V3], faces: &[Vec<u32>], smooth: bool) -> Mesh {
    let mut m = Mesh::new();
    let mut soft = vec![[0.0f32; 3]; points.len()];
    let mut of = Vec::new();
    for f in faces {
        let p: Vec<V3> = f.iter().filter_map(|i| points.get(*i as usize).copied()).collect();
        if p.len() != f.len() || p.len() < 3 {
            continue;
        }
        let (n, tris) = cut_face(&p);
        for t in tris {
            tri(&mut m, t.map(|i| p[i]), WHITE);
            of.extend(t.map(|i| f[i] as usize));
        }
        for i in f {
            let s = &mut soft[*i as usize];
            *s = [s[0] + n[0], s[1] + n[1], s[2] + n[2]];
        }
    }
    flat_uv(&mut m);
    if smooth {
        for (v, i) in m.iter_mut().zip(of) {
            v.normal = norm(soft[i]);
        }
    }
    m
}

/// `w` as points and faces of its own, to change by hand.
pub fn to_own(w: &What) -> Result<What> {
    if matches!(w, What::Mesh { .. }) {
        return Ok(w.clone());
    }
    let m = build(w)?;
    if m.is_empty() || m.len() > 60_000 {
        bail!("this can't be made into a shape of your own ({} triangles; at most 20000)", m.len() / 3);
    }
    let mut points: Vec<V3> = Vec::new();
    let mut at: std::collections::HashMap<[i32; 3], u32> = Default::default();
    let mut tris: Vec<(Vec<u32>, V3)> = Vec::new();
    for t in m.chunks_exact(3) {
        let f: Vec<u32> = t
            .iter()
            .map(|v| {
                *at.entry(v.pos.map(|x| (x * 1e4).round() as i32)).or_insert_with(|| {
                    points.push(v.pos);
                    points.len() as u32 - 1
                })
            })
            .collect();
        if f[0] != f[1] && f[1] != f[2] && f[2] != f[0] {
            tris.push((f, norm(cross(sub(t[1].pos, t[0].pos), sub(t[2].pos, t[0].pos)))));
        }
    }
    // two flat triangles in a row that share a side are one face
    let mut faces: Vec<(Vec<u32>, V3)> = Vec::new();
    for (t, n) in tris {
        if let Some((f, fn_)) = faces.last_mut().filter(|(f, _)| f.len() == 3) {
            let same = (0..3).all(|k| (fn_[k] - n[k]).abs() < 1e-3);
            let side = (0..3).find(|&i| { let (a, b) = (f[i], f[(i + 1) % 3]); (0..3).any(|j| t[j] == b && t[(j + 1) % 3] == a) });
            if let (true, Some(i)) = (same, side) {
                if let Some(x) = t.iter().find(|x| !f.contains(x)) {
                    f.insert(i + 1, *x);
                    continue;
                }
            }
        }
        faces.push((t, n));
    }
    Ok(What::Mesh { points, faces: faces.into_iter().map(|f| f.0).collect(), smooth: matches!(w, What::Ball { .. } | What::Ring { .. }), mirror: false })
}

/// Triangles of a simple polygon (counter-clockwise), by cutting ears off.
fn ears(p: &[[f32; 2]]) -> Vec<[usize; 3]> {
    let turn = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let mut left: Vec<usize> = (0..p.len()).collect();
    let mut out = Vec::new();
    while left.len() > 3 {
        let n = left.len();
        let ear = (0..n).find(|&i| {
            let (a, b, c) = (left[(i + n - 1) % n], left[i], left[(i + 1) % n]);
            turn(p[a], p[b], p[c]) > 0.0 && !left.iter().any(|&q| q != a && q != b && q != c && turn(p[a], p[b], p[q]) >= 0.0 && turn(p[b], p[c], p[q]) >= 0.0 && turn(p[c], p[a], p[q]) >= 0.0)
        });
        // (an outline that crosses itself has none: take any corner)
        let i = ear.unwrap_or(0);
        out.push([left[(i + n - 1) % n], left[i], left[(i + 1) % n]]);
        left.remove(i);
    }
    if left.len() == 3 {
        out.push([left[0], left[1], left[2]]);
    }
    out
}

/// The mesh of `w` (a group has none).
pub fn build(w: &What) -> Result<Mesh> {
    let mut m = Mesh::new();
    Ok(match w {
        What::Screens { .. } | What::Picture { .. } => screen(),
        What::Text { .. } => {
            face(&mut m, SCREEN_W, 1.0, 0.0, false);
            m
        }
        What::Cube => {
            cube(&mut m, [1.0; 3], false);
            m
        }
        What::Ball { sides } => ball((*sides).clamp(6, 96)),
        What::Cylinder { top, sides } => lathe(&[[0.0, 0.0], [0.5, 0.0], [0.5 * top.clamp(0.0, 4.0), 1.0], [0.0, 1.0]], *sides, *sides > 12),
        What::Ring { thick } => ring(thick.clamp(0.002, 0.5), 64),
        What::Lathe { points, sides, smooth } => lathe(points, *sides, *smooth),
        What::Extrude { points } => extrude(points),
        What::Mesh { points, faces, smooth, mirror: false } => own(points, faces, *smooth),
        What::Mesh { points, faces, smooth, mirror: true } => {
            let (points, faces) = carve::both_halves(points, faces);
            own(&points, &faces, *smooth)
        }
        What::Model { path } => model::load(path)?.mesh.clone(),
        What::Group | What::Light => m,
    })
}

/// A mesh with some sides apart: the rest first, then each of `sides`, by their vertices.
pub struct Sided {
    pub mesh: Mesh,
    pub parts: Vec<Range<u32>>,
    /// The ways across and up a side's picture, as long as the side (0: not known).
    pub spans: Vec<[V3; 2]>,
    /// Where each part is, and the way it looks (0: every way).
    pub mids: Vec<[V3; 2]>,
    /// After the sides: parts of a model with pictures of their own.
    pub pics: Vec<Arc<Image>>,
}

/// The mesh of `w` and the number of the side each triangle is of (`What::side`).
pub fn with_sides(w: &What) -> Result<(Mesh, Vec<usize>)> {
    let m = build(w)?;
    let of = side_of(w, &m);
    if of.len() * 3 != m.len() {
        bail!("this shape's sides can't be told apart");
    }
    Ok((m, of))
}

/// Which side each triangle is of (as `What::side` numbers them).
fn side_of(w: &What, m: &Mesh) -> Vec<usize> {
    let n = m.len() / 3;
    match w {
        What::Cube => (0..n).map(|i| i / 2).collect(),
        What::Screens { .. } | What::Picture { .. } => (0..n).map(|i| if i < 8 { 0 } else { 1 + (i - 8) / 2 }).collect(),
        What::Cylinder { .. } => m.chunks_exact(3).map(|t| if t.iter().all(|v| v.pos[1] > 1.0 - 1e-4) { 1 } else if t.iter().all(|v| v.pos[1] < 1e-4) { 2 } else { 0 }).collect(),
        What::Extrude { .. } => m.chunks_exact(3).map(|t| if t.iter().all(|v| v.pos[2] > 0.4999) { 1 } else if t.iter().all(|v| v.pos[2] < -0.4999) { 2 } else { 0 }).collect(),
        What::Mesh { faces, mirror, .. } => {
            let one: Vec<usize> = faces.iter().enumerate().flat_map(|(i, f)| std::iter::repeat_n(i, f.len().saturating_sub(2))).collect();
            // (a face and its mirror image are one side)
            if *mirror { [&one[..], &one[..]].concat() } else { one }
        }
        What::Lathe { points, sides, smooth } => bands(points, *sides, *smooth).1,
        What::Ball { .. } => m.chunks_exact(3).map(|t| (t.iter().map(|v| v.pos[2]).sum::<f32>() < 0.0) as usize).collect(),
        // 12 strips round the tube, two triangles each
        What::Ring { .. } => (0..n).map(|i| match i / 2 % 12 { 0 | 11 => 0, 1..=4 => 1, 5 | 6 => 2, _ => 3 }).collect(),
        What::Model { path } => model::load(path).map(|m| m.of.clone()).unwrap_or_default(),
        _ => vec![usize::MAX; n],
    }
}

/// The mesh of `w` with `sides` apart, each filled by its own picture.
pub fn sided(w: &What, sides: &[Side]) -> Result<Sided> {
    let (all, of) = with_sides(w)?;
    let screen = w.is_screen();
    let open = screen && sides.iter().any(|s| s.hide);
    let nums: Vec<Option<usize>> = sides.iter().map(|s| w.side(&s.side)).collect();
    let mut out = Sided { mesh: Mesh::with_capacity(all.len()), parts: Vec::new(), spans: Vec::new(), mids: Vec::new(), pics: Vec::new() };
    // a model's materials with a picture are drawn by themselves
    let model = if let What::Model { path } = w { Some(model::load(path)?) } else { None };
    let own_pic = |k: usize| model.as_ref().and_then(|m| m.mats.get(k)?.pic.clone());
    for (t, k) in all.chunks_exact(3).zip(&of) {
        // (a screen without its back is a thin one, without a rim)
        if !nums.contains(&Some(*k)) && !(open && *k == 0) && own_pic(*k).is_none() {
            out.mesh.extend(t);
        }
    }
    out.parts.push(0..out.mesh.len() as u32);
    out.spans.push([[0.0; 3]; 2]);
    out.mids.push(middle(&out.mesh));
    for (s, k) in sides.iter().zip(nums.iter().copied()) {
        let from = out.mesh.len();
        let mut part: Mesh = all.chunks_exact(3).zip(&of).filter(|(_, x)| Some(**x) == k && !s.hide).flat_map(|(t, _)| t.iter().copied()).collect();
        let mut span = fill(w, k.unwrap_or(0), &mut part);
        let quarters = (s.turn as f32 / 90.0).round() as i32;
        for v in part.iter_mut() {
            let mut q = [v.uv[0] - 0.5, v.uv[1] - 0.5];
            for _ in 0..quarters.rem_euclid(4) {
                q = [q[1], -q[0]];
            }
            v.uv = [if s.flip { 0.5 - q[0] } else { 0.5 + q[0] }, 0.5 + q[1]];
            v.color = if screen && s.skin.is_some() { [1.0; 4] } else { WHITE };
        }
        if quarters % 2 != 0 {
            span.reverse();
        }
        out.mids.push(middle(&part));
        out.mesh.append(&mut part);
        out.parts.push(from as u32..out.mesh.len() as u32);
        out.spans.push(span);
    }
    for (k, pic) in model.iter().flat_map(|m| m.mats.iter().enumerate()).filter_map(|(k, m)| Some((k, m.pic.clone()?))).filter(|(k, _)| !nums.contains(&Some(*k))) {
        let from = out.mesh.len() as u32;
        out.mesh.extend(all.chunks_exact(3).zip(&of).filter(|(_, x)| **x == k).flat_map(|(t, _)| t.iter().copied()));
        out.parts.push(from..out.mesh.len() as u32);
        out.spans.push([[0.0; 3]; 2]);
        out.mids.push([[0.0; 3]; 2]);
        out.pics.push(pic);
    }
    Ok(out)
}

/// The middle of some faces, and the way they look on the whole.
fn middle(m: &[Vertex]) -> [V3; 2] {
    let (mut at, mut n, mut all) = ([0.0f32; 3], [0.0f32; 3], 0.0);
    for t in m.chunks_exact(3) {
        let c = cross(sub(t[1].pos, t[0].pos), sub(t[2].pos, t[0].pos));
        let a = len(c);
        all += a;
        for k in 0..3 {
            at[k] += t.iter().map(|v| v.pos[k]).sum::<f32>() / 3.0 * a;
            n[k] += c[k];
        }
    }
    // (sides that go all the way round look nowhere)
    let one = len(n) > all * 0.3;
    [at.map(|v| v / all.max(1e-9)), if one { norm(n) } else { [0.0; 3] }]
}

/// Lay a picture over the whole of a side, upright as seen from outside.
fn fill(w: &What, side: usize, m: &mut Mesh) -> [V3; 2] {
    match w {
        What::Cylinder { top, .. } if side == 0 => {
            m.iter_mut().for_each(|v| v.uv[1] = 1.0 - v.pos[1]);
            return [[std::f32::consts::PI * (1.0 + top.clamp(0.0, 4.0)) * 0.5, 0.0, 0.0], [0.0, 1.0, 0.0]];
        }
        // (round it once, from the bottom of the band to its top)
        What::Lathe { points, .. } => {
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            m.iter().for_each(|v| (lo, hi) = (lo.min(v.uv[1]), hi.max(v.uv[1])));
            m.iter_mut().for_each(|v| v.uv[1] = (v.uv[1] - lo) / (hi - lo).max(1e-6));
            let (a, b) = (points[side.min(points.len() - 1)], points[(side + 1).min(points.len() - 1)]);
            return [[std::f32::consts::PI * (a[0] + b[0]).abs(), 0.0, 0.0], [0.0, (b[0] - a[0]).hypot(b[1] - a[1]), 0.0]];
        }
        What::Ring { .. } => {
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            // (the outer strips are on both sides of where the tube's circle begins)
            m.iter_mut().filter(|v| side == 0 && v.uv[1] > 0.5).for_each(|v| v.uv[1] -= 1.0);
            m.iter().for_each(|v| (lo, hi) = (lo.min(v.uv[1]), hi.max(v.uv[1])));
            m.iter_mut().for_each(|v| v.uv[1] = (v.uv[1] - lo) / (hi - lo).max(1e-6));
            return [[0.0; 3]; 2];
        }
        // (as the model has it, if it lays pictures out at all)
        What::Model { .. } if m.iter().any(|v| v.uv != [0.0; 2]) => return [[0.0; 3]; 2],
        // (each wall has the picture once)
        What::Extrude { .. } if side == 0 => return [[0.0; 3]; 2],
        What::Screens { .. } | What::Picture { .. } if side == 0 => return [[0.0; 3]; 2],
        _ => {}
    }
    let dot = |a: V3, b: V3| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let n = m.chunks_exact(3).map(|t| cross(sub(t[1].pos, t[0].pos), sub(t[2].pos, t[0].pos))).fold([0.0f32; 3], |a, b| [a[0] + b[0], a[1] + b[1], a[2] + b[2]]);
    if m.is_empty() || len(n) < 1e-12 {
        return [[0.0; 3]; 2];
    }
    let n = norm(n);
    // up is up; on level sides it is away from the front (the bottom: towards it)
    let up = if n[1].abs() > 0.999 { [0.0, 0.0, -n[1].signum()] } else { [0.0, 1.0, 0.0] };
    let k = dot(up, n);
    let up = norm([up[0] - n[0] * k, up[1] - n[1] * k, up[2] - n[2] * k]);
    let right = cross(up, n);
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for v in m.iter_mut() {
        v.uv = [dot(v.pos, right), dot(v.pos, up)];
        for c in 0..2 {
            (lo[c], hi[c]) = (lo[c].min(v.uv[c]), hi[c].max(v.uv[c]));
        }
    }
    let size = [0, 1].map(|c| (hi[c] - lo[c]).max(1e-6));
    m.iter_mut().for_each(|v| v.uv = [(v.uv[0] - lo[0]) / size[0], 1.0 - (v.uv[1] - lo[1]) / size[1]]);
    [right.map(|x| x * size[0]), up.map(|x| x * size[1])]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every side of every shape is found, and none of the shape is lost.
    #[test]
    fn sides_are_apart() {
        let l = What::Extrude { points: vec![[0.0, 0.0], [2.0, 0.0], [2.0, 1.0], [1.0, 1.0], [1.0, 2.0], [0.0, 2.0]] };
        for w in [What::Cube, What::Cylinder { top: 1.0, sides: 24 }, What::Cylinder { top: 0.5, sides: 5 }, l, What::Picture { path: "x".into(), from: 0.0 }, to_own(&What::Cube).unwrap(), What::Ball { sides: 24 }, What::Ring { thick: 0.1 }, What::Lathe { points: vec![[0.0, 0.0], [0.5, 0.2], [0.3, 1.0], [0.0, 1.1]], sides: 9, smooth: true }] {
            let n = build(&w).unwrap().len();
            let names = w.side_names();
            let mut all = 0;
            for side in names {
                let s = sided(&w, &[Side { side: side.clone(), ..Default::default() }]).unwrap();
                assert!(s.parts[1].len() >= 3 && s.parts[0].len() + s.parts[1].len() == n, "{w:?} {side}");
                all += s.parts[1].len();
                assert!(s.mesh.iter().all(|v| v.uv.iter().all(|x| (-1e-3..=1.001).contains(x))), "{w:?} {side}");
            }
            assert_eq!(all, n, "{w:?}");
        }
    }

    #[test]
    fn solids_and_models() {
        // every triangle's normal points away from the middle of a convex solid
        for w in [What::Cube, What::Ball { sides: 24 }, What::Cylinder { top: 0.5, sides: 8 }, What::Extrude { points: vec![[-0.5, 0.0], [0.5, 0.0], [0.0, 0.6]] }, What::Extrude { points: vec![[0.0, 0.6], [0.5, 0.0], [-0.5, 0.0]] }] {
            let m = build(&w).unwrap();
            assert!(m.len() >= 24 && m.len() % 3 == 0, "{w:?}");
            let mid = [0, 1, 2].map(|k| m.iter().map(|v| v.pos[k]).sum::<f32>() / m.len() as f32);
            for v in &m {
                let d = sub(v.pos, mid);
                let out = d[0] * v.normal[0] + d[1] * v.normal[1] + d[2] * v.normal[2];
                assert!(out > -1e-3, "{w:?}: {v:?}");
            }
        }
        // any solid can become one of your own, looking the same
        for (w, n) in [(What::Cube, (8, 6)), (What::Cylinder { top: 1.0, sides: 6 }, (14, 12))] {
            let o = to_own(&w).unwrap();
            let What::Mesh { points, faces, .. } = &o else { panic!() };
            assert_eq!((points.len(), faces.len()), n);
            assert_eq!(build(&o).unwrap().len(), build(&w).unwrap().len());
        }
        // an L: its corner isn't filled in
        let l = [[0.0, 0.0], [2.0, 0.0], [2.0, 1.0], [1.0, 1.0], [1.0, 2.0], [0.0, 2.0]];
        let area: f32 = ears(&l).iter().map(|t| (l[t[1]][0] - l[t[0]][0]) * (l[t[2]][1] - l[t[0]][1]) - (l[t[1]][1] - l[t[0]][1]) * (l[t[2]][0] - l[t[0]][0])).sum::<f32>() * 0.5;
        assert!((area - 3.0).abs() < 1e-4, "{area}");
        let f = crate::video::TempFile::new("karvus_model", "obj").unwrap();
        std::fs::write(&f.0, "v 0 0 0\nv 4 0 0\nv 4 2 0\nv 0 2 0\nf 1/1 2/2 3/3 -1\n").unwrap();
        let m = build(&What::Model { path: f.0.clone() }).unwrap();
        assert_eq!(m.len(), 6);
        assert!(m.iter().all(|v| v.pos[0].abs() <= 0.5 && (0.0..=0.5).contains(&v.pos[1])));
        std::fs::write(&f.0, "v 0 0 0\nf 1 2 9\n").unwrap();
        assert!(build(&What::Model { path: f.0.clone() }).is_err());
    }
}
