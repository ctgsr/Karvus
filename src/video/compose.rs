//! CPU compositor: draws the scene(s) showing at a time into an RGBA canvas.
//!
//! Per frame: pick the scene (and the transition from the previous one), place each slot's
//! track in its cell, work out the cell's motion and colour effects for the active note,
//! then rasterise all cells in horizontal bands on several threads.

use super::fx::{VideoFx, VideoFxType};
use super::media::{Image, Source};
use super::model::{Fit, Scene, Transition};
use super::snap::{Layer, VideoSnap};
use std::path::Path;
use std::sync::Arc;

/// Where frames come from (preview and export decode at different sizes).
pub type Frames<'a> = &'a (dyn Fn(&Path) -> Option<Arc<Source>> + Sync);

#[derive(Clone, Copy)]
struct Placement<'a> {
    layer: &'a Layer,
    rect: [f32; 4],
    alpha: f32,
}

#[derive(Clone, Copy)]
enum Op {
    /// rgb' = m * rgb + off
    Matrix([f32; 9], [f32; 3]),
    Tint([f32; 3], f32),
    Invert(f32),
    Posterize(f32),
    Scanlines(f32, f32),
    Key { cb: f32, cr: f32, tol: f32, soft: f32, spill: f32 },
}

struct Prepared {
    img: Arc<Image>,
    clip: [i32; 4],
    cx: f32,
    cy: f32,
    cos: f32,
    sin: f32,
    inv_sx: f32,
    inv_sy: f32,
    flip_h: bool,
    flip_v: bool,
    mirror: Option<u8>,
    pix: f32,
    ops: Vec<Op>,
    alpha: f32,
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 {
        return if x < e0 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ease(p: f64) -> f32 {
    let p = p.clamp(0.0, 1.0) as f32;
    p * p * (3.0 - 2.0 * p)
}

pub fn hue_rgb(deg: f32) -> [f32; 3] {
    let h = (deg.rem_euclid(360.0)) / 60.0;
    let x = 1.0 - ((h % 2.0) - 1.0).abs();
    match h as i32 {
        0 => [1.0, x, 0.0],
        1 => [x, 1.0, 0.0],
        2 => [0.0, 1.0, x],
        3 => [0.0, x, 1.0],
        4 => [x, 0.0, 1.0],
        _ => [1.0, 0.0, x],
    }
}

fn cbcr(c: [f32; 3]) -> (f32, f32) {
    (-0.1687 * c[0] - 0.3313 * c[1] + 0.5 * c[2], 0.5 * c[0] - 0.4187 * c[1] - 0.0813 * c[2])
}

fn mat_mul(a: [f32; 9], b: [f32; 9]) -> [f32; 9] {
    let mut m = [0.0; 9];
    for r in 0..3 {
        for c in 0..3 {
            m[r * 3 + c] = (0..3).map(|k| a[r * 3 + k] * b[k * 3 + c]).sum();
        }
    }
    m
}

fn color_matrix(bright: f32, contrast: f32, sat: f32, hue: f32) -> Op {
    let (lr, lg, lb) = (0.2126f32, 0.7152f32, 0.0722f32);
    let s = sat;
    let satm = [
        lr * (1.0 - s) + s, lg * (1.0 - s), lb * (1.0 - s),
        lr * (1.0 - s), lg * (1.0 - s) + s, lb * (1.0 - s),
        lr * (1.0 - s), lg * (1.0 - s), lb * (1.0 - s) + s,
    ];
    // hue rotation around the grey axis
    let (sn, cs) = hue.to_radians().sin_cos();
    let k = 1.0f32 / 3.0;
    let sq = k.sqrt();
    let a = cs + (1.0 - cs) * k;
    let b = k * (1.0 - cs) - sq * sn;
    let c = k * (1.0 - cs) + sq * sn;
    let huem = [a, b, c, c, a, b, b, c, a];
    let m = mat_mul(satm, huem).map(|x| x * contrast);
    let off = 0.5 - 0.5 * contrast + bright;
    Op::Matrix(m, [off; 3])
}

/// Cheap hash noise in -1..1.
fn noise(a: u32, b: u32) -> f32 {
    let mut x = a.wrapping_mul(0x9E37_79B9) ^ b.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 32767.5 - 1.0
}

/// Placements of a scene, offset by (dx, dy) pixels.
fn scene_placements<'a>(snap: &'a VideoSnap, sc: &Scene, w: f32, h: f32, alpha: f32, out: &mut Vec<Placement<'a>>) {
    for s in &sc.slots {
        if let Some(layer) = snap.layer(s.track) {
            out.push(Placement { layer, rect: sc.slot_rect(s, w, h), alpha });
        }
    }
}

fn prepare(p: &Placement, t: f64, k: f32, frames: Frames) -> Option<Prepared> {
    let (ev, at) = p.layer.active(t)?;
    let path = p.layer.sources.get(ev.source)?;
    let img = frames(path)?.frame_at(ev.src_time(at))?;
    let [x0, y0, x1, y1] = p.rect;
    let (w, h) = (x1 - x0, y1 - y0);
    if w < 1.0 || h < 1.0 {
        return None;
    }
    let (sw, sh) = (img.w as f32, img.h as f32);
    let (mut sx, mut sy) = match p.layer.fit {
        Fit::Cover => {
            let s = (w / sw).max(h / sh);
            (s, s)
        }
        Fit::Contain => {
            let s = (w / sw).min(h / sh);
            (s, s)
        }
        Fit::Stretch => (w / sw, h / sh),
    };
    let dt = (t - ev.start).max(0.0) as f32;
    let (mut cx, mut cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
    let mut zoom = 1.0f32;
    let mut rot = 0.0f32;
    let mut mirror = None;
    let mut pix = 0.0f32;
    let mut alpha = p.alpha;
    let mut ops = Vec::new();
    for fx in p.layer.fx.iter().filter(|f| f.enabled) {
        let v = |i: usize| VideoFx::p(fx, i);
        match fx.kind {
            VideoFxType::Transform => {
                zoom *= v(0).max(0.01);
                cx += v(1) * w;
                cy += v(2) * h;
                rot += v(3);
            }
            VideoFxType::Pulse => zoom *= 1.0 + v(0) * (-dt * 1000.0 / v(1).max(1.0)).exp(),
            VideoFxType::Spin => rot += v(0) * ev.index as f32,
            VideoFxType::Shake => {
                let amp = v(0) * w.min(h) * (-dt * 1000.0 / v(1).max(1.0)).exp();
                let step = (dt * 30.0) as u32;
                cx += amp * noise(ev.index, step * 2);
                cy += amp * noise(ev.index, step * 2 + 1);
            }
            VideoFxType::Mirror => mirror = Some(v(0).round() as u8),
            VideoFxType::Pixelate => pix = v(0) * k,
            VideoFxType::Color => ops.push(color_matrix(v(0), v(1), v(2), v(3))),
            VideoFxType::Tint => ops.push(Op::Tint(hue_rgb(v(0)), v(1))),
            VideoFxType::Invert => ops.push(Op::Invert(v(0))),
            VideoFxType::Posterize => ops.push(Op::Posterize(v(0).round().max(2.0))),
            VideoFxType::Scanlines => ops.push(Op::Scanlines(v(0), (v(1) * k).max(1.0))),
            VideoFxType::ChromaKey => {
                let (cb, cr) = cbcr(hue_rgb(v(0)));
                ops.push(Op::Key { cb, cr, tol: v(1), soft: v(2), spill: v(3) });
            }
            VideoFxType::Opacity => alpha *= v(0),
            VideoFxType::NoteFade => {
                let tf = t as f32;
                let fin = v(0) / 1000.0;
                let fout = v(1) / 1000.0;
                if fin > 0.0 {
                    alpha *= (dt / fin).min(1.0);
                }
                if fout > 0.0 {
                    alpha *= ((ev.end as f32 - tf) / fout).clamp(0.0, 1.0);
                }
            }
        }
    }
    if alpha <= 0.001 {
        return None;
    }
    sx *= zoom;
    sy *= zoom;
    let (sin, cos) = rot.to_radians().sin_cos();
    Some(Prepared {
        img,
        clip: [x0.round().max(0.0) as i32, y0.round().max(0.0) as i32, x1.round() as i32, y1.round() as i32],
        cx,
        cy,
        cos,
        sin,
        inv_sx: 1.0 / sx,
        inv_sy: 1.0 / sy,
        flip_h: ev.flip.0,
        flip_v: ev.flip.1,
        mirror,
        pix,
        ops,
        alpha: alpha.min(1.0),
    })
}

#[inline]
fn sample(img: &Image, u: f32, v: f32) -> [f32; 3] {
    let (w, h) = (img.w as i32, img.h as i32);
    let fx = (u - 0.5).max(0.0);
    let fy = (v - 0.5).max(0.0);
    let x0 = (fx as i32).min(w - 1);
    let y0 = (fy as i32).min(h - 1);
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let (ax, ay) = (fx - x0 as f32, fy - y0 as f32);
    let px = |x: i32, y: i32| {
        let i = ((y * w + x) * 4) as usize;
        [img.px[i] as f32, img.px[i + 1] as f32, img.px[i + 2] as f32]
    };
    let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
    let mut o = [0.0; 3];
    for i in 0..3 {
        let top = a[i] + (b[i] - a[i]) * ax;
        let bot = c[i] + (d[i] - c[i]) * ax;
        o[i] = (top + (bot - top) * ay) / 255.0;
    }
    o
}

fn raster(p: &Prepared, band: &mut [u8], y_start: i32, width: i32) {
    let rows = (band.len() / (width as usize * 4)) as i32;
    let ya = p.clip[1].max(y_start);
    let yb = p.clip[3].min(y_start + rows);
    let xa = p.clip[0].max(0);
    let xb = p.clip[2].min(width);
    let (sw, sh) = (p.img.w as f32, p.img.h as f32);
    for y in ya..yb {
        let row = ((y - y_start) * width) as usize * 4;
        for x in xa..xb {
            let mut lx = x as f32 + 0.5 - p.cx;
            let mut ly = y as f32 + 0.5 - p.cy;
            if p.pix > 1.0 {
                lx = ((lx / p.pix).floor() + 0.5) * p.pix;
                ly = ((ly / p.pix).floor() + 0.5) * p.pix;
            }
            let rx = p.cos * lx + p.sin * ly;
            let ry = -p.sin * lx + p.cos * ly;
            let mut u = rx * p.inv_sx + sw * 0.5;
            let mut v = ry * p.inv_sy + sh * 0.5;
            if p.flip_h {
                u = sw - u;
            }
            if p.flip_v {
                v = sh - v;
            }
            if let Some(m) = p.mirror {
                if (m == 0 || m == 4) && u > sw * 0.5 {
                    u = sw - u;
                }
                if m == 1 && u < sw * 0.5 {
                    u = sw - u;
                }
                if (m == 2 || m == 4) && v > sh * 0.5 {
                    v = sh - v;
                }
                if m == 3 && v < sh * 0.5 {
                    v = sh - v;
                }
            }
            if u < 0.0 || v < 0.0 || u >= sw || v >= sh {
                continue;
            }
            let mut c = sample(&p.img, u, v);
            let mut a = p.alpha;
            for op in &p.ops {
                match *op {
                    Op::Matrix(m, off) => {
                        c = [
                            m[0] * c[0] + m[1] * c[1] + m[2] * c[2] + off[0],
                            m[3] * c[0] + m[4] * c[1] + m[5] * c[2] + off[1],
                            m[6] * c[0] + m[7] * c[1] + m[8] * c[2] + off[2],
                        ];
                    }
                    Op::Tint(t, amt) => {
                        let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                        for i in 0..3 {
                            c[i] += (l * t[i] - c[i]) * amt;
                        }
                    }
                    Op::Invert(amt) => {
                        for ch in c.iter_mut() {
                            *ch += (1.0 - 2.0 * *ch) * amt;
                        }
                    }
                    Op::Posterize(l) => {
                        for ch in c.iter_mut() {
                            *ch = (ch.clamp(0.0, 1.0) * (l - 1.0)).round() / (l - 1.0);
                        }
                    }
                    Op::Scanlines(amt, sp) => {
                        if (y as f32 % sp) < sp * 0.5 {
                            for ch in c.iter_mut() {
                                *ch *= 1.0 - amt;
                            }
                        }
                    }
                    Op::Key { cb, cr, tol, soft, spill } => {
                        let (pb, pr) = cbcr(c);
                        let d = (((pb - cb).powi(2) + (pr - cr).powi(2)).sqrt() / 0.7).min(1.0);
                        a *= smoothstep(tol, tol + soft, d);
                        let near = 1.0 - smoothstep(tol, tol + soft + 0.25, d);
                        if spill > 0.0 && near > 0.0 {
                            let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                            for ch in c.iter_mut() {
                                *ch += (l - *ch) * spill * near;
                            }
                        }
                    }
                }
            }
            if a <= 0.0 {
                continue;
            }
            let i = row + x as usize * 4;
            let d = &mut band[i..i + 4];
            for k in 0..3 {
                let s = c[k].clamp(0.0, 1.0) * 255.0;
                d[k] = (s * a + d[k] as f32 * (1.0 - a)).round() as u8;
            }
            d[3] = 255;
        }
    }
}

fn fill(out: &mut Image, bg: [u8; 3]) {
    for p in out.px.chunks_exact_mut(4) {
        p.copy_from_slice(&[bg[0], bg[1], bg[2], 255]);
    }
}

/// Rasterise placements (in z order) on top of `out`.
fn draw(out: &mut Image, list: &[Placement], t: f64, k: f32, frames: Frames) {
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 12);
    // fetch (and JPEG-decode) the frames in parallel
    let mut prepared: Vec<Option<Prepared>> = Vec::new();
    std::thread::scope(|s| {
        let hs: Vec<_> = list.chunks(list.len().div_ceil(threads).max(1)).map(|ch| s.spawn(move || ch.iter().map(|p| prepare(p, t, k, frames)).collect::<Vec<_>>())).collect();
        for h in hs {
            prepared.extend(h.join().unwrap_or_default());
        }
    });
    let prepared: Vec<Prepared> = prepared.into_iter().flatten().collect();
    if prepared.is_empty() {
        return;
    }
    let width = out.w as i32;
    let rows_per = (out.h as usize).div_ceil(threads).max(1);
    let prepared = &prepared;
    std::thread::scope(|s| {
        for (i, band) in out.px.chunks_mut(rows_per * width as usize * 4).enumerate() {
            s.spawn(move || {
                for p in prepared {
                    raster(p, band, (i * rows_per) as i32, width);
                }
            });
        }
    });
}

fn render_scene(snap: &VideoSnap, sc: usize, t: f64, out: &mut Image, k: f32, frames: Frames) {
    let scene = &snap.scenes[sc];
    fill(out, scene.bg);
    let mut list = Vec::new();
    scene_placements(snap, scene, out.w as f32, out.h as f32, 1.0, &mut list);
    draw(out, &list, t, k, frames);
}

/// Draw the frame at song time `t` (seconds) into `out` (any size: the layout scales).
pub fn render(snap: &VideoSnap, t: f64, out: &mut Image, frames: Frames) {
    let k = out.h as f32 / snap.height.max(1) as f32;
    let (prev, cur, tr, p) = snap.scene_at(t);
    if p >= 1.0 || prev == cur && tr != Transition::Flash {
        return render_scene(snap, cur, t, out, k, frames);
    }
    let (w, h) = (out.w as f32, out.h as f32);
    match tr {
        Transition::Cut => render_scene(snap, cur, t, out, k, frames),
        Transition::Flash => {
            render_scene(snap, cur, t, out, k, frames);
            let a = 1.0 - p as f32;
            for px in out.px.chunks_exact_mut(4) {
                for c in px.iter_mut().take(3) {
                    *c = (*c as f32 + (255.0 - *c as f32) * a) as u8;
                }
            }
        }
        Transition::Morph => {
            let e = ease(p);
            let (a, b) = (&snap.scenes[prev], &snap.scenes[cur]);
            let bg = [0, 1, 2].map(|i| (a.bg[i] as f32 + (b.bg[i] as f32 - a.bg[i] as f32) * e) as u8);
            fill(out, bg);
            let mut list = Vec::new();
            // tracks only in the old scene fade out, below the rest
            for s in &a.slots {
                if !b.slots.iter().any(|x| x.track == s.track) {
                    if let Some(layer) = snap.layer(s.track) {
                        list.push(Placement { layer, rect: a.slot_rect(s, w, h), alpha: 1.0 - e });
                    }
                }
            }
            for s in &b.slots {
                let Some(layer) = snap.layer(s.track) else { continue };
                let to = b.slot_rect(s, w, h);
                match a.slots.iter().find(|x| x.track == s.track) {
                    Some(o) => {
                        let from = a.slot_rect(o, w, h);
                        let rect = [0, 1, 2, 3].map(|i| from[i] + (to[i] - from[i]) * e);
                        list.push(Placement { layer, rect, alpha: 1.0 });
                    }
                    None => list.push(Placement { layer, rect: to, alpha: e }),
                }
            }
            draw(out, &list, t, k, frames);
        }
        Transition::Crossfade | Transition::PushLeft | Transition::PushUp | Transition::Wipe => {
            let mut a = Image::new(out.w, out.h);
            render_scene(snap, prev, t, &mut a, k, frames);
            render_scene(snap, cur, t, out, k, frames);
            let (ow, oh) = (out.w as usize, out.h as usize);
            match tr {
                Transition::Crossfade => {
                    let e = p as f32;
                    for (o, s) in out.px.iter_mut().zip(a.px.iter()) {
                        *o = (*s as f32 + (*o as f32 - *s as f32) * e) as u8;
                    }
                }
                Transition::Wipe => {
                    let edge = (ease(p) * ow as f32) as usize;
                    for y in 0..oh {
                        let r = y * ow * 4;
                        out.px[r + edge * 4..r + ow * 4].copy_from_slice(&a.px[r + edge * 4..r + ow * 4]);
                    }
                }
                Transition::PushLeft => {
                    // old scene slides out to the left, new one comes in from the right
                    let sh = (ease(p) * ow as f32) as usize;
                    let b = std::mem::replace(&mut out.px, a.px);
                    for y in 0..oh {
                        let r = y * ow * 4;
                        out.px.copy_within(r + sh * 4..r + ow * 4, r);
                        out.px[r + (ow - sh) * 4..r + ow * 4].copy_from_slice(&b[r..r + sh * 4]);
                    }
                }
                _ => {
                    let sh = (ease(p) * oh as f32) as usize;
                    let b = std::mem::replace(&mut out.px, a.px);
                    let row = ow * 4;
                    out.px.copy_within(sh * row.., 0);
                    out.px[(oh - sh) * row..].copy_from_slice(&b[..sh * row]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_matrix_identity() {
        let Op::Matrix(m, off) = color_matrix(0.0, 1.0, 1.0, 0.0) else { panic!() };
        for (i, v) in m.iter().enumerate() {
            assert!((v - if i % 4 == 0 { 1.0 } else { 0.0 }).abs() < 1e-5, "{m:?}");
        }
        assert!(off.iter().all(|o| o.abs() < 1e-6));
        // saturation 0 makes grey
        let Op::Matrix(m, _) = color_matrix(0.0, 1.0, 0.0, 0.0) else { panic!() };
        let r = [m[0] + m[1] * 0.0, m[3], m[6]];
        assert!((r[0] - r[1]).abs() < 1e-5 && (r[1] - r[2]).abs() < 1e-5);
    }
}
