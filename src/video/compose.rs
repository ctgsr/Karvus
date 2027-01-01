//! CPU compositor: draws the scene(s) showing at a time into an RGBA canvas.
//!
//! Per frame: pick the scene (and the transition from the previous one), place each slot's
//! track in its cell, work out the cell's motion and colour effects for the active note,
//! then rasterise all cells in horizontal bands on several threads.

use super::fxgpu;
use super::fx::{BlendMode, VideoFx, VideoFxType};
use super::media::{Image, Source};
use super::model::{Cell, Fit, Lens, Roam, Scene, Transition};
use super::snap::{Event, Layer, VideoSnap};
use super::film::{FilmItem, FilmSnap, Pic};
use effectcraft_effects::{Buf, EffectHost, Image as Fine, LayerPixels, MaskShape, Params};
use rayon::prelude::*;
use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

/// Where frames come from (preview and export decode at different sizes), and who draws.
#[derive(Clone, Copy)]
pub struct Frames<'a> {
    get: &'a (dyn Fn(&Path) -> Option<Arc<Source>> + Sync),
    /// The graphics card draws: pictures inside pictures are only described (`Later`), so
    /// nothing goes there and back. Otherwise all is worked out here.
    pub(super) card: bool,
}

impl<'a, F: Fn(&Path) -> Option<Arc<Source>> + Sync> From<&'a F> for Frames<'a> {
    fn from(get: &'a F) -> Self {
        Self { get, card: false }
    }
}

impl<'a> Frames<'a> {
    pub(super) fn on_card(self) -> Self {
        Self { card: true, ..self }
    }
    pub(super) fn on_cpu(self) -> Self {
        Self { card: false, ..self }
    }
    pub(super) fn of(&self, p: &Path) -> Option<Arc<Source>> {
        (self.get)(p)
    }
}

/// A picture the graphics card makes when the frame is drawn, `w` × `h`.
pub(super) struct Later {
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) how: How,
    /// What cuts it (only a see-through one).
    pub(super) cut: Option<Cut>,
}

pub(super) enum How {
    /// Cells over a colour, or over nothing.
    Cells(Option<[u8; 3]>, Vec<Prepared>),
    Frame(Ready),
}

pub(super) enum Cut {
    /// Masks.
    Cover(Arc<super::mask::Cover>),
    /// Another picture of the same size, by how opaque or bright it is.
    Matte { by: Arc<Later>, luma: bool, invert: bool },
}

/// A picture that is only on the graphics card.
#[derive(Clone)]
pub(super) enum Far {
    Later(Arc<Later>),
    Made(super::gpu::Made),
}

/// The size of a picture that is somewhere else.
pub(super) fn hollow(w: u32, h: u32) -> Arc<Image> {
    Arc::new(Image { w, h, px: Vec::new() })
}

/// One scene's background and cells.
pub(super) type Drawn = ([u8; 3], Vec<Prepared>);

/// A `Plan` with its cells prepared: all the card needs to draw it.
pub(super) enum Ready {
    /// Whitened by the last one.
    One(Drawn, f32),
    Two(Drawn, Drawn, Transition, f32),
}

/// The plan of a moment, ready for the card.
pub(super) fn ready_plan(snap: &VideoSnap, t: f64, w: f32, h: f32, k: f32, frames: Frames) -> Ready {
    let scene = |sc: usize| -> Drawn {
        let (bg, list) = scene_list(snap, sc, t, w, h, k, frames);
        (bg, prepare_list(&list, t, k, frames))
    };
    match plan(snap, t, w, h, k, frames) {
        Plan::Scene(sc) => Ready::One(scene(sc), 0.0),
        Plan::Flash(sc, a) => Ready::One(scene(sc), a),
        Plan::Cells(bg, list) => Ready::One((bg, prepare_list(&list, t, k, frames)), 0.0),
        Plan::Two(prev, cur, tr, e) => Ready::Two(scene(prev), scene(cur), tr, e as f32),
    }
}

/// A whole moment for the card: the plan, and what is drawn over it.
pub(super) fn ready(snap: &VideoSnap, t: f64, w: u32, h: u32, frames: Frames) -> (Ready, Vec<Prepared>) {
    let snap = &*snap.at(t);
    let k = h as f32 / snap.height.max(1) as f32;
    let (w, h) = (w as f32, h as f32);
    let main = ready_plan(snap, t, w, h, k, frames);
    let over = over_scene(snap, t, w, h, k, frames);
    let over = if over.is_empty() { Vec::new() } else { prepare_list(&over, t, k, frames) };
    (main, over)
}

/// Where a placement's picture comes from.
#[derive(Clone)]
pub(super) enum Pix<'a> {
    /// The frame of the layer's file its note is at.
    File,
    /// A 3D scene, drawn for it.
    Space(&'a super::space::SpaceSnap),
    /// Films inside a film, and what is added to the beat inside.
    Comp(&'a FilmSnap, f64),
    /// Letters that move.
    Text(&'a super::textfx::TextSnap),
    /// A picture made already (see-through where it is).
    Still(Arc<Image>),
    Later(Arc<Later>),
    /// All that is under it (an adjustment layer: `on_top_of` fills it in).
    Below,
}

#[derive(Clone)]
pub(super) struct Placement<'a> {
    /// The track's video, or None for a colour fill.
    layer: Option<&'a Layer>,
    fill: [u8; 3],
    rect: [f32; 4],
    alpha: f32,
    /// Notes of this voice only (0: all).
    voice: u32,
    /// Trail: seconds late.
    delay: f64,
    lens: Lens,
    roam: Roam,
    /// Seconds per beat (drift).
    spb: f64,
    /// Instead of the layer's fit, and after its effects (a note layer of the film).
    fit: Option<Fit>,
    fx: Cow<'a, [VideoFx]>,
    /// Every effect, instead of the layer's, the note's and `fx`.
    chain: Option<Vec<VideoFx>>,
    pix: Pix<'a>,
    snap: &'a VideoSnap,
    /// The film clip it is, and the film that is in.
    item: Option<&'a FilmItem>,
    film: Option<&'a FilmSnap>,
    /// The frame it is placed in.
    frame: (f32, f32),
    /// The clip's box, when `rect` has room around it for what effects drew there.
    unit: Option<(f32, f32)>,
    /// The picture is turned round already.
    flipped: bool,
    /// How many pictures inside pictures it is.
    depth: u8,
}

/// Pictures that need other pictures stop here.
const DEEPEST: u8 = 5;

impl<'a> Placement<'a> {
    fn new(snap: &'a VideoSnap, layer: Option<&'a Layer>, rect: [f32; 4], frame: (f32, f32)) -> Self {
        Self {
            layer,
            fill: [0; 3],
            rect,
            alpha: 1.0,
            voice: 0,
            delay: 0.0,
            lens: Lens::default(),
            roam: Roam::default(),
            spb: snap.spb,
            fit: None,
            fx: Cow::Borrowed(&[]),
            chain: None,
            pix: Pix::File,
            snap,
            item: None,
            film: None,
            frame,
            unit: None,
            flipped: false,
            depth: 0,
        }
    }

    fn of(snap: &'a VideoSnap, c: &Cell, alpha: f32, frame: (f32, f32)) -> Option<Self> {
        let p = Self::new(snap, None, c.rect, frame);
        let alpha = c.alpha * alpha;
        match c.slot {
            Some(s) => Some(Self { layer: Some(snap.layer(s.track)?), alpha, voice: s.voice, delay: s.delay.max(0.0) * snap.spb, lens: s.lens, roam: s.roam, ..p }),
            None => Some(Self { fill: c.fill, alpha, ..p }),
        }
    }

    /// A finished picture in its place.
    fn still(snap: &'a VideoSnap, img: Arc<Image>, rect: [f32; 4], frame: (f32, f32)) -> Self {
        Self::made(snap, Pix::Still(img), rect, frame)
    }

    fn made(snap: &'a VideoSnap, pix: Pix<'a>, rect: [f32; 4], frame: (f32, f32)) -> Self {
        Self { pix, fit: Some(Fit::Stretch), flipped: true, chain: Some(Vec::new()), ..Self::new(snap, Some(still_layer()), rect, frame) }
    }

    /// The effects that are on, in order, and how many of them come before the clip's own.
    fn effects(&self, layer: &Layer, ev: &Event) -> (Vec<VideoFx>, usize) {
        if let Some(c) = &self.chain {
            return (c.clone(), 0);
        }
        let mut v: Vec<VideoFx> = layer.fx.iter().chain(ev.fx.iter().flat_map(|v| v.iter())).filter(|f| f.enabled).cloned().collect();
        let n = v.len();
        v.extend(self.fx.iter().filter(|f| f.enabled).cloned());
        (v, n)
    }
}

/// One event that never ends, for pictures without a track.
fn still_layer() -> &'static Layer {
    static L: std::sync::OnceLock<Layer> = std::sync::OnceLock::new();
    L.get_or_init(|| {
        let ev = Event { start: -1e9, end: 1e9, index: 0, steps: [0, 0], key: 60, vel: 127, source: 0, src_start: 0.0, rate: 0.0, src_lo: 0.0, src_hi: 0.0, flip: (false, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Default::default() };
        Layer { track: 0, fit: Fit::Stretch, end: super::model::NoteEnd::Hide, fx: vec![], sources: vec![], events: Arc::new(vec![ev]), voices: Arc::new(vec![vec![0]]), hold_gap: 0.0 }
    })
}

#[derive(Clone, Copy)]
pub(super) enum Op {
    /// rgb' = m * rgb + off
    Matrix([f32; 9], [f32; 3]),
    Tint([f32; 3], f32),
    Invert(f32),
    /// Levels, dither amount and dot size (output pixels).
    Posterize(f32, f32, f32),
    Scanlines(f32, f32),
    /// The cell's LUT (`Prepared::lut`), mixed in by this much.
    Lut(f32),
    Key { cb: f32, cr: f32, tol: f32, soft: f32, spill: f32 },
    /// Colour grade: exposure gain, contrast, white balance gains, saturation, vibrance,
    /// lift, 1 / gamma, gain.
    Grade { exp: f32, contrast: f32, wb: [f32; 3], sat: f32, vib: f32, lift: f32, inv_gamma: f32, gain: f32 },
    /// Brightness mapped from `dark` to `light`, mixed in by `amt`.
    Gmap { dark: [f32; 3], light: [f32; 3], amt: f32 },
    /// A generated pattern (`pattern`) between colours `a` and `b`: `kind` (fx::PATTERNS),
    /// `scale`, `phase` (time × speed), mixed by `amt` with `mode` (replace, multiply, add,
    /// screen).
    Pattern { kind: f32, scale: f32, phase: f32, a: [f32; 3], b: [f32; 3], amt: f32, mode: f32 },
    /// Halftone dots on a grid of `size` output pixels turned by (cos, sin); `ink` 0: black,
    /// 1: the picture's colour.
    Halftone { size: f32, cos: f32, sin: f32, amt: f32, ink: f32 },
}

/// The Pattern effect's value (0..1) at cell-centred position (`px`, `py`) (scaled so the
/// cell's shorter half is 1), as `pattern` in cell.wgsl.
fn pattern(kind: i32, px: f32, py: f32, ph: f32) -> f32 {
    use std::f32::consts::PI;
    let r = (px * px + py * py).sqrt();
    match kind {
        0 => {
            let v = (px * 3.0 + ph).sin() + (py * 3.7 - ph * 1.3).sin() + ((px + py) * 2.3 + ph * 0.7).sin() + (r * 4.0 - ph * 1.6).sin();
            0.5 + 0.5 * (v * PI * 0.5).sin()
        }
        1 => 0.5 + 0.5 * (r * 8.0 - ph * 2.0).sin(),
        2 => 0.5 + 0.5 * ((px + py * 0.3) * 8.0 - ph * 2.0).sin(),
        3 => {
            let i = (px * 4.0 + ph).floor() + (py * 4.0).floor();
            if i.rem_euclid(2.0) < 0.5 { 0.0 } else { 1.0 }
        }
        4 => {
            // six lobes around, rings rushing out of the middle
            let a = py.atan2(px);
            0.5 + 0.5 * (a * 6.0 + ph).sin() * (4.0 / r.max(0.05) - ph * 2.0).sin()
        }
        5 => {
            let a = py.atan2(px);
            0.5 + 0.5 * (a * 3.0 + r * 10.0 - ph * 2.0).sin()
        }
        _ => (0.5 - py * 0.5 + 0.15 * (ph + px * 1.5).sin()).clamp(0.0, 1.0),
    }
}

/// Vibrato swirl: the picture turns by up to `angle` radians at its centre, less further out.
#[derive(Clone, Copy)]
pub(super) struct Swirl {
    pub(super) angle: f32,
    pub(super) radius: f32,
    /// Centre, relative to the picture's centre, in output pixels.
    pub(super) c: [f32; 2],
}

/// Scratch wave: a sideways ripple (in source pixels) and a smear along it.
#[derive(Clone, Copy)]
pub(super) struct Wave {
    pub(super) amp: f32,
    pub(super) freq: f32,
    pub(super) phase: f32,
    pub(super) smear: f32,
}

/// Outline and drop shadow of what a cell draws, from a coarse mask of its alpha.
pub(super) struct Mask {
    /// Screen position of mask pixel (0, 0) and screen pixels per mask pixel.
    pub(super) x0: f32,
    pub(super) y0: f32,
    pub(super) f: f32,
    pub(super) w: usize,
    pub(super) h: usize,
    /// Distance from the drawn shape, in screen pixels (0 inside).
    pub(super) dist: Vec<f32>,
    /// Blurred alpha (shadow).
    pub(super) soft: Vec<f32>,
    /// How far the blur reaches, in mask pixels (the card works both out itself).
    pub(super) blur: usize,
    pub(super) outline: Option<([f32; 3], f32, f32, f32)>,
    /// (colour, offset x, offset y, opacity)
    pub(super) shadow: Option<([f32; 3], f32, f32, f32)>,
}

impl Mask {
    fn at(&self, v: &[f32], x: f32, y: f32, outside: f32) -> f32 {
        let fx = (x - self.x0) / self.f - 0.5;
        let fy = (y - self.y0) / self.f - 0.5;
        if fx < -1.0 || fy < -1.0 || fx > self.w as f32 || fy > self.h as f32 {
            return outside;
        }
        let (x0, y0) = (fx.floor(), fy.floor());
        let (ax, ay) = (fx - x0, fy - y0);
        let g = |x: f32, y: f32| -> f32 {
            if x < 0.0 || y < 0.0 || x >= self.w as f32 || y >= self.h as f32 {
                outside
            } else {
                v[y as usize * self.w + x as usize]
            }
        };
        let top = g(x0, y0) + (g(x0 + 1.0, y0) - g(x0, y0)) * ax;
        let bot = g(x0, y0 + 1.0) + (g(x0 + 1.0, y0 + 1.0) - g(x0, y0 + 1.0)) * ax;
        top + (bot - top) * ay
    }
}

pub(super) struct Prepared {
    /// Only its size when the picture is `far`.
    pub(super) img: Arc<Image>,
    pub(super) far: Option<Far>,
    pub(super) clip: [i32; 4],
    pub(super) cx: f32,
    pub(super) cy: f32,
    pub(super) cos: f32,
    pub(super) sin: f32,
    pub(super) inv_sx: f32,
    pub(super) inv_sy: f32,
    pub(super) flip_h: bool,
    pub(super) flip_v: bool,
    pub(super) mirror: Option<u8>,
    pub(super) pix: f32,
    pub(super) ops: Vec<Op>,
    pub(super) alpha: f32,
    /// Source region drawn (crop): x, y, width, height in pixels.
    pub(super) src: [f32; 4],
    /// A turned cell: (cx, cy, cos, sin, half width, half height); pixels outside are skipped.
    pub(super) cell: Option<[f32; 6]>,
    pub(super) tv: Option<Tv>,
    /// The cell's own rectangle (the picture stays inside it; `clip` may be larger for an
    /// outline or shadow).
    pub(super) inner: [i32; 4],
    pub(super) swirl: Option<Swirl>,
    pub(super) wave: Option<Wave>,
    pub(super) mask: Option<Mask>,
    pub(super) blend: BlendMode,
    pub(super) look: Look,
    pub(super) lut: Option<Arc<super::lut::Lut>>,
    /// The picture has transparency (text): its alpha is used.
    pub(super) src_alpha: bool,
}

/// Blur, glow, sharpen, RGB split, vignette, grain and kaleidoscope of a cell (lengths in
/// output pixels; 0 = off).
#[derive(Clone, Copy, Default)]
pub(super) struct Look {
    pub(super) blur: f32,
    pub(super) sharpen: f32,
    pub(super) split: [f32; 2],
    /// radius, amount, threshold
    pub(super) glow: [f32; 3],
    pub(super) grain: f32,
    /// amount, size, softness
    pub(super) vignette: [f32; 3],
    /// slices (0: off), turn (radians)
    pub(super) kaleido: [f32; 2],
    pub(super) frame: u32,
    /// half the cell's size (vignette, mask)
    pub(super) half: [f32; 2],
    /// shape + 1 (0: no mask), centre x, y (−1..1 of the cell), invert
    pub(super) mask: [f32; 4],
    /// half width, half height (fractions of the cell's), feather
    pub(super) mask2: [f32; 3],
    /// bulge: exponent change (0: off), radius, centre x, y (output pixels from the centre)
    pub(super) bulge: [f32; 4],
    /// ripple: amplitude (px; 0: off), radians per px, phase, centre x; ripple2: centre y
    pub(super) ripple: [f32; 4],
    pub(super) ripple2: f32,
    /// polar: mode (0 off, 1 wrap, 2 unwrap), amount, turn (radians)
    pub(super) polar: [f32; 3],
    /// tile: across (0: off), down, mirror
    pub(super) tile: [f32; 3],
    /// glitch: amount (0: off), band height (px), frame, colour shift (px)
    pub(super) glitch: [f32; 4],
    /// zoom blur: amount (0: off), centre x, y (fractions of the picture)
    pub(super) zblur: [f32; 3],
    /// motion blur: x, y (output pixels, the whole smear)
    pub(super) mblur: [f32; 2],
    /// edges: look + 1 (0: off), amount, thickness (px); edge colour
    pub(super) edges: [f32; 3],
    pub(super) edge_c: [f32; 3],
}

/// Coverage of a Mask effect at cell-centred position (vx, vy) (`mask_cover` in cell.wgsl).
fn mask_cover(lk: &Look, vx: f32, vy: f32) -> f32 {
    let [shape, mx, my, inv] = lk.mask;
    let [sw, sh, f] = lk.mask2;
    let nx = (vx / lk.half[0] - mx) / sw.max(1e-4);
    let ny = (vy / lk.half[1] - my) / sh.max(1e-4);
    let d = match shape as i32 {
        1 => nx.abs().max(ny.abs()),
        2 => (nx * nx + ny * ny).sqrt(),
        _ => nx.abs() + ny.abs(),
    };
    let m = 1.0 - smoothstep(1.0 - f, 1.0, d);
    if inv > 0.5 { 1.0 - m } else { m }
}

/// The old TV effect, resolved for one frame.
#[derive(Clone, Copy)]
pub(super) struct Tv {
    pub(super) noise: f32,
    /// Line wobble, in output pixels.
    pub(super) jitter: f32,
    /// Colour bleed, in output pixels.
    pub(super) bleed: f32,
    pub(super) vignette: f32,
    /// Picture roll, as a fraction of the height.
    pub(super) roll: f32,
    /// Changes 30 times a second (noise and wobble).
    pub(super) frame: u32,
    /// Half the cell size (vignette).
    pub(super) half: [f32; 2],
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 {
        return if x < e0 { 0.0 } else { 1.0 };
    }
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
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

/// Zoom of a hit curve `dt` seconds into a note of `len` seconds: Punch (in hard, settle
/// over `time`), Punch + drift (settle part way, then creep in until the note ends) and
/// Swell (grow to the middle of the note, back by its end).
pub fn hit_zoom(shape: usize, amount: f32, time: f32, dt: f32, len: f32) -> f32 {
    let settle = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        1.0 - (1.0 - x) * (1.0 - x)
    };
    match shape {
        0 => 1.0 + amount * (1.0 - settle(dt / time.max(1e-3))),
        1 => {
            let rest = 0.25 * amount;
            let punch = amount + (rest - amount) * settle(dt / time.max(1e-3));
            let drift = 0.35 * amount * ((dt - time) / (len - time).max(1e-3)).clamp(0.0, 1.0);
            1.0 + punch + drift
        }
        _ => 1.0 + amount * (std::f32::consts::PI * (dt / len).clamp(0.0, 1.0)).sin(),
    }
}

/// The 4 × 4 dither pattern, -0.5..0.5.
fn bayer(x: u32, y: u32) -> f32 {
    let (a, b) = (x ^ y, y);
    let v = ((a & 1) << 3) | ((b & 1) << 2) | (a & 2) | ((b >> 1) & 1);
    (v as f32 + 0.5) / 16.0 - 0.5
}

/// Cheap hash noise in -1..1.
fn noise(a: u32, b: u32) -> f32 {
    let mut x = a.wrapping_mul(0x9E37_79B9) ^ b.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 32767.5 - 1.0
}

/// Placements of a scene (base grid and sub-scenes), bottom to top.
fn scene_placements<'a>(snap: &'a VideoSnap, sc: &Scene, w: f32, h: f32, alpha: f32, out: &mut Vec<Placement<'a>>) {
    out.extend(sc.cells(w, h).iter().filter_map(|c| Placement::of(snap, c, alpha, (w, h))));
}

const RH_PINGPONG: usize = 15;
const RH_WHIRL: usize = 16;

/// Which of `n` steps a Rhythm effect is on for this event: counted over every note, pitch
/// changes or same-pitch repeats, from its start step.
fn rhythm_step(fx: &VideoFx, ev: &Event, n: u32) -> u32 {
    let count = match fx.p(1).round() as usize {
        1 => ev.steps[0],
        2 => ev.steps[1],
        _ => ev.index,
    };
    (count + fx.p(4).round().max(0.0) as u32) % n.max(1)
}

pub(super) fn prepare(p: &Placement, t: f64, k: f32, frames: Frames) -> Option<Prepared> {
    // the note's velocity and envelope: here, once, however many pictures it takes to draw it
    let shade = p.layer.filter(|_| p.chain.is_none()).and_then(|l| l.active_voice(t - p.delay, p.voice)).map_or(1.0, |(e, _)| e.opacity(t - p.delay));
    let shaded = (shade < 1.0).then(|| Placement { alpha: p.alpha * shade, ..p.clone() });
    let p = shaded.as_ref().unwrap_or(p);
    let pr = match stacked(p, t - p.delay, k, frames) {
        Some(q) => prepare_one(&q?, t, k, frames)?,
        None => prepare_one(p, t, k, frames)?,
    };
    match p.item.and_then(|i| i.matte) {
        Some(m) if p.depth < DEEPEST => matted(p, pr, &m, t, k, frames),
        _ => Some(pr),
    }
}

/// `pr` with the matte's track cutting it, as a picture of the whole frame.
fn matted(p: &Placement, pr: Prepared, m: &super::film::Matte, t: f64, k: f32, frames: Frames) -> Option<Prepared> {
    let (w, h) = (p.frame.0.round().max(1.0) as u32, p.frame.1.round().max(1.0) as u32);
    let whole = [0.0, 0.0, w as f32, h as f32];
    if frames.card {
        let Some(by) = p.film.and_then(|f| track_later(p.snap, f, m.track, t, k, p.frame, p.depth + 1, frames)) else { return m.invert.then_some(pr) };
        let blend = pr.blend;
        let all = Later { w, h, how: How::Cells(None, vec![pr]), cut: Some(Cut::Matte { by: Arc::new(by), luma: m.luma, invert: m.invert }) };
        let q = Placement::made(p.snap, Pix::Later(Arc::new(all)), whole, p.frame);
        return Some(Prepared { blend, ..prepare_one(&q, 0.0, k, frames)? });
    }
    let mut img = to_fine(&pr, w, h);
    let by = p.film.and_then(|f| track_image(p.snap, f, m.track, t, k, p.frame, p.depth + 1, frames)).unwrap_or_else(|| Fine::new(w, h));
    img.data.par_iter_mut().zip(&by.data).for_each(|(a, b)| {
        let c = if m.luma { 0.2126 * b[0] + 0.7152 * b[1] + 0.0722 * b[2] } else { b[3] }.clamp(0.0, 1.0);
        let c = if m.invert { 1.0 - c } else { c };
        a.iter_mut().for_each(|v| *v *= c);
    });
    let q = Placement::still(p.snap, Arc::new(to_plain(&img)), whole, p.frame);
    Some(Prepared { blend: pr.blend, ..prepare_one(&q, 0.0, k, frames)? })
}

/// The clips of a film track at `t`, if there are any (and it isn't too deep inside others).
fn on_track(film: &FilmSnap, track: u64, t: f64, depth: u8) -> Option<Vec<&FilmItem>> {
    let items: Vec<&FilmItem> = film.items.iter().filter(|i| i.track == track && i.start <= t + 1e-9 && t + 1e-9 < i.end).collect();
    (!items.is_empty() && depth <= DEEPEST).then_some(items)
}

/// What a film track shows at `t` by itself, in a frame of its own.
#[allow(clippy::too_many_arguments)]
fn track_image(snap: &VideoSnap, film: &FilmSnap, track: u64, t: f64, k: f32, frame: (f32, f32), depth: u8, frames: Frames) -> Option<Fine> {
    if frames.card {
        return track_later(snap, film, track, t, k, frame, depth, frames).map(|l| super::gpu::read_fine(l));
    }
    Some(film_image(snap, film, &on_track(film, track, t, depth)?, t, k, frame, depth, frames))
}

/// `track_image` for the card.
#[allow(clippy::too_many_arguments)]
fn track_later(snap: &VideoSnap, film: &FilmSnap, track: u64, t: f64, k: f32, frame: (f32, f32), depth: u8, frames: Frames) -> Option<Later> {
    Some(film_later(snap, film, &on_track(film, track, t, depth)?, t, k, frame, depth, frames))
}

/// `film_image` for the card.
#[allow(clippy::too_many_arguments)]
fn film_later(snap: &VideoSnap, film: &FilmSnap, items: &[&FilmItem], t: f64, k: f32, frame: (f32, f32), depth: u8, frames: Frames) -> Later {
    let (w, h) = (frame.0.round().max(1.0) as u32, frame.1.round().max(1.0) as u32);
    let whole = |how: How| Placement::made(snap, Pix::Later(Arc::new(Later { w, h, how, cut: None })), [0.0, 0.0, w as f32, h as f32], frame);
    let place = |items: Vec<_>| film_placements(snap, film, items, t, frame.0, frame.1, depth);
    let mut cells: Vec<Prepared> = Vec::new();
    let mut run: Vec<&FilmItem> = Vec::new();
    for i in items {
        match &i.pic {
            Pic::Song => {
                run.clear();
                cells.clear();
                if depth < DEEPEST {
                    let alone = VideoSnap { film: None, ..snap.clone() };
                    let all = whole(How::Frame(ready_plan(&alone, t, w as f32, h as f32, k, frames)));
                    cells.extend(prepare_one(&all, 0.0, k, frames));
                }
            }
            Pic::Adjust(_) => {
                cells.extend(prepare_list(&place(std::mem::take(&mut run)), t, k, frames));
                let below = whole(How::Cells(None, std::mem::take(&mut cells)));
                let mut kept = true;
                for mut p in place(vec![*i]) {
                    p.pix = below.pix.clone();
                    let all = p.alpha >= 1.0 && i.masks.is_empty() && i.matte.is_none();
                    let v = prepare_list(&[p], t, k, frames);
                    kept &= !(all && v.iter().all(|p| p.blend == BlendMode::Normal));
                    cells.extend(v);
                }
                if kept {
                    cells.splice(0..0, prepare_one(&below, 0.0, k, frames));
                }
            }
            _ => run.push(i),
        }
    }
    cells.extend(prepare_list(&place(run), t, k, frames));
    Later { w, h, how: How::Cells(None, cells), cut: None }
}

/// These clips drawn over nothing.
#[allow(clippy::too_many_arguments)]
fn film_image(snap: &VideoSnap, film: &FilmSnap, items: &[&FilmItem], t: f64, k: f32, frame: (f32, f32), depth: u8, frames: Frames) -> Fine {
    let (w, h) = (frame.0.round().max(1.0) as u32, frame.1.round().max(1.0) as u32);
    let mut out = Fine::new(w, h);
    // (everything between adjustment layers and the song's picture at once)
    let mut run: Vec<&FilmItem> = Vec::new();
    let flush = |run: &mut Vec<&FilmItem>, out: &mut Fine| {
        let list = film_placements(snap, film, std::mem::take(run), t, frame.0, frame.1, depth);
        blend_into(out, &prepare_list(&list, t, k, frames));
    };
    for i in items {
        match &i.pic {
            Pic::Song => {
                flush(&mut run, &mut out);
                let mut img = Image::new(w, h);
                let alone = VideoSnap { film: None, ..snap.clone() };
                if depth < DEEPEST {
                    draw_plan(&alone, t, &mut img, k, frames);
                    out.data.par_iter_mut().zip(img.px.par_chunks_exact(4)).for_each(|(o, p)| *o = [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0, 1.0]);
                }
            }
            Pic::Adjust(_) => {
                flush(&mut run, &mut out);
                let below = Arc::new(to_plain(&out));
                for mut p in film_placements(snap, film, vec![i], t, frame.0, frame.1, depth) {
                    p.pix = Pix::Still(below.clone());
                    let whole = p.alpha >= 1.0 && i.masks.is_empty() && i.matte.is_none();
                    let v = prepare_list(&[p], t, k, frames);
                    if whole && v.iter().all(|p| p.blend == BlendMode::Normal) {
                        out.data.fill([0.0; 4]);
                    }
                    blend_into(&mut out, &v);
                }
            }
            _ => run.push(i),
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Prepared cells over a see-through picture.
fn blend_into(out: &mut Fine, list: &[Prepared]) {
    let _p = crate::prof::scope("video: blend into (CPU)");
    let w = out.width as usize;
    if list.is_empty() || w == 0 {
        return;
    }
    out.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for p in list.iter().filter(|p| (p.clip[1]..p.clip[3]).contains(&(y as i32))) {
            for x in p.clip[0].max(0)..p.clip[2].min(w as i32) {
                let o = pixel(p, x, y as i32);
                if o[3] <= 0.0 {
                    continue;
                }
                let d = &mut row[x as usize];
                let b = d[3];
                if b <= 0.0 {
                    *d = o;
                    continue;
                }
                for c in 0..3 {
                    d[c] = b * p.blend.apply(d[c] / b, o[c], o[3]).clamp(0.0, 1.0) + (1.0 - b) * o[c];
                }
                d[3] = o[3] + b * (1.0 - o[3]);
            }
        }
    });
}

/// A prepared cell alone, on nothing.
fn to_fine(p: &Prepared, w: u32, h: u32) -> Fine {
    let _p = crate::prof::scope("video: cell to picture (CPU)");
    let mut out = Fine::new(w, h);
    out.data.par_chunks_mut(w.max(1) as usize).enumerate().for_each(|(y, row)| {
        let y = y as i32;
        if (p.clip[1]..p.clip[3]).contains(&y) {
            for x in p.clip[0].max(0)..p.clip[2].min(w as i32) {
                row[x as usize] = pixel(p, x, y);
            }
        }
    });
    out
}

/// 8 bits, with plain colours beside their opacity; the colour of the edge goes on into what is
/// see-through, so scaling leaves no dark rim.
fn to_plain(f: &Fine) -> Image {
    let _p = crate::prof::scope("video: to 8 bits");
    let mut img = Image::new(f.width, f.height);
    let w = f.width as usize;
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    img.px.par_chunks_mut(w.max(1) * 4).enumerate().for_each(|(y, row)| {
        for (x, o) in row.chunks_exact_mut(4).enumerate() {
            let p = f.data[y * w + x];
            // (NaN too)
            if p[3] > 0.0 {
                let a = p[3].min(1.0);
                o.copy_from_slice(&[byte(p[0] / a), byte(p[1] / a), byte(p[2] / a), byte(a)]);
            } else {
                let near = [(-1i32, 0i32), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)].iter().find_map(|(dx, dy)| {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    let inside = nx >= 0 && ny >= 0 && nx < w as i32 && ny < f.height as i32;
                    inside.then(|| f.data[ny as usize * w + nx as usize]).filter(|p| p[3] > 0.0)
                });
                if let Some(p) = near {
                    o.copy_from_slice(&[byte(p[0] / p[3]), byte(p[1] / p[3]), byte(p[2] / p[3]), 0]);
                }
            }
        }
    });
    img
}

/// `b` with as much room on each side of the picture's middle, so it turns around that.
fn centred(b: Buf, size: [f64; 2]) -> Buf {
    let (w, h) = (b.img.width as f64, b.img.height as f64);
    let (cx, cy) = b.to_px([size[0] * 0.5, size[1] * 0.5]);
    let half = |c: f64, n: f64| c.max(n - c).ceil().clamp(1.0, 4096.0);
    let (hw, hh) = (half(cx, w), half(cy, h));
    if (cx - w * 0.5).abs() < 0.01 && (cy - h * 0.5).abs() < 0.01 && w <= 8192.0 && h <= 8192.0 {
        return b;
    }
    let (dx, dy) = ((hw - cx).round() as i64, (hh - cy).round() as i64);
    let mut img = Fine::new(hw as u32 * 2, hh as u32 * 2);
    let (nw, ow) = (img.width as i64, b.img.width as i64);
    for y in 0..b.img.height as i64 {
        let to = y + dy;
        if to < 0 || to >= img.height as i64 {
            continue;
        }
        let (from, till) = ((-dx).max(0), ow.min(nw - dx));
        if from < till {
            img.data[(to * nw + from + dx) as usize..(to * nw + till + dx) as usize].copy_from_slice(&b.img.data[(y * ow + from) as usize..(y * ow + till) as usize]);
        }
    }
    Buf { img, offset: [b.offset[0] + dx as f64, b.offset[1] + dy as f64], scale: b.scale }
}

/// A clip with effects that need its whole picture (or masks): those done, as a picture in its
/// place with the effects that are left. None: it has none. Some(None): nothing shows.
fn stacked<'a>(p: &Placement<'a>, t: f64, k: f32, frames: Frames) -> Option<Option<Placement<'a>>> {
    let layer = p.layer.filter(|_| p.chain.is_none())?;
    let (ev, _) = layer.active_voice(t, p.voice)?;
    let lib = |f: &VideoFx| f.enabled && matches!(f.kind, VideoFxType::Lib(_));
    let any = layer.fx.iter().chain(ev.fx.iter().flat_map(|v| v.iter())).chain(p.fx.iter()).any(lib);
    let masked = p.item.is_some_and(|i| i.masks.iter().any(|m| m.enabled && m.mode != super::mask::MaskMode::Path));
    if !any && !masked {
        return None;
    }
    let (w, h) = (p.rect[2] - p.rect[0], p.rect[3] - p.rect[1]);
    if w < 1.0 || h < 1.0 || p.alpha <= 0.001 {
        return Some(None);
    }
    let there = |rect: [f32; 4], pix: Pix<'a>, rest: Vec<VideoFx>| Placement {
        rect,
        pix,
        fit: Some(Fit::Stretch),
        lens: Lens::default(),
        roam: Roam { rotate: p.roam.rotate, ..Default::default() },
        chain: Some(rest),
        unit: Some((w, h)),
        flipped: true,
        ..p.clone()
    };
    if frames.card && !any {
        // only masks: the card cuts the picture itself
        let (chain, base) = p.effects(layer, ev);
        let (iw, ih) = (w.round().clamp(1.0, 4096.0), h.round().clamp(1.0, 4096.0));
        let q = boxed(p, (iw, ih), chain[..base].to_vec());
        let Some(cell) = prepare_one(&q, t, k, frames) else { return Some(None) };
        let (iw, ih) = (iw as u32, ih as u32);
        let cut = p.item.and_then(|i| super::mask::cover_kept(&i.masks, clip_beat(p, ev, t), iw as usize, ih as usize)).map(Cut::Cover);
        let d = p.roam.wander(t, p.spb);
        let r = [p.rect[0] + d.0 * w, p.rect[1] + d.1 * h, p.rect[2] + d.0 * w, p.rect[3] + d.1 * h];
        let mut rest: Vec<VideoFx> = chain[..base].iter().filter(|f| f.kind == VideoFxType::Blend).cloned().collect();
        rest.extend_from_slice(&chain[base..]);
        return Some(Some(there(r, Pix::Later(Arc::new(Later { w: iw, h: ih, how: How::Cells(None, vec![cell]), cut })), rest)));
    }
    Some(stack(p, t, k, frames, None).map(|(b, rest)| {
        let d = p.roam.wander(t, p.spb);
        if b.offset == [0.0; 2] && (b.img.width as f32, b.img.height as f32) == (w.round().clamp(1.0, 4096.0), h.round().clamp(1.0, 4096.0)) {
            // no effect made it bigger: it goes exactly where the clip is, also between pixels
            return there([p.rect[0] + d.0 * w, p.rect[1] + d.1 * h, p.rect[2] + d.0 * w, p.rect[3] + d.1 * h], Pix::Still(Arc::new(to_plain(&b.img))), rest);
        }
        let size = [(w / k) as f64, (h / k) as f64];
        let b = centred(b, size);
        // back to the size it has in the frame
        let s = k as f64 / b.scale;
        let (hw, hh) = ((b.img.width as f64 * s * 0.5) as f32, (b.img.height as f64 * s * 0.5) as f32);
        let (mut cx, mut cy) = ((p.rect[0] + p.rect[2]) * 0.5, (p.rect[1] + p.rect[3]) * 0.5);
        (cx, cy) = (cx + d.0 * w, cy + d.1 * h);
        there([cx - hw, cy - hh, cx + hw, cy + hh], Pix::Still(Arc::new(to_plain(&b.img))), rest)
    }))
}

/// The clip alone in a box of its own, through these effects.
fn boxed<'a>(p: &Placement<'a>, (w, h): (f32, f32), chain: Vec<VideoFx>) -> Placement<'a> {
    Placement { rect: [0.0, 0.0, w, h], alpha: 1.0, delay: 0.0, item: None, roam: Roam { crop: p.roam.crop, ..Default::default() }, chain: Some(chain), ..p.clone() }
}

/// Beats from the clip's (or note's) start.
fn clip_beat(p: &Placement, ev: &Event, t: f64) -> f64 {
    p.snap.tempo.beat(t) - p.item.map_or_else(|| p.snap.tempo.beat(ev.start), |i| i.motion.beat)
}

/// A cell alone, on nothing, for effects that need its pixels; on the card when that draws.
fn cell_alone(pr: Prepared, w: u32, h: u32, cut: Option<Arc<super::mask::Cover>>, frames: Frames) -> Fine {
    if frames.card {
        return super::gpu::read_fine(Later { w, h, how: How::Cells(None, vec![pr]), cut: cut.map(Cut::Cover) });
    }
    let mut img = to_fine(&pr, w, h);
    if let Some(c) = cut {
        img.data.par_iter_mut().zip(&c.v).for_each(|(p, c)| p.iter_mut().for_each(|v| *v *= *c as f32 / 255.0));
    }
    img
}

/// The clip's picture through its effects: up to the last one that needs all of it (the rest
/// comes back), or only the first `upto` after its masks.
fn stack(p: &Placement, t: f64, k: f32, frames: Frames, upto: Option<usize>) -> Option<(Buf, Vec<VideoFx>)> {
    let layer = p.layer?;
    let (ev, _) = layer.active_voice(t, p.voice)?;
    let (chain, base) = p.effects(layer, ev);
    let lib = |f: &VideoFx| matches!(f.kind, VideoFxType::Lib(_));
    let first = chain.iter().position(lib).unwrap_or(chain.len());
    let masks = p.item.map(|i| &i.masks[..]).unwrap_or(&[]);
    let start = if masks.is_empty() { first } else { base.min(first) };
    let end = upto.map_or(chain.len(), |n| (start + n).min(chain.len()));
    let (w, h) = (p.rect[2] - p.rect[0], p.rect[3] - p.rect[1]);
    let (iw, ih) = (w.round().clamp(1.0, 4096.0), h.round().clamp(1.0, 4096.0));
    let plain = Placement { rect: [0.0, 0.0, iw, ih], alpha: 1.0, delay: 0.0, item: None, ..p.clone() };
    let clip_beat = clip_beat(p, ev, t);
    let cut = super::mask::cover_kept(masks, clip_beat, iw as usize, ih as usize);
    let img = cell_alone(prepare_one(&boxed(p, (iw, ih), chain[..start].to_vec()), t, k, frames)?, iw as u32, ih as u32, cut, frames);
    let size = [(w / k) as f64, (h / k) as f64];
    let shapes: Vec<MaskShape> = masks
        .iter()
        .filter(|m| m.enabled)
        .map(|m| MaskShape { name: m.name.clone(), points: m.line(clip_beat, size[0] as f32, size[1] as f32).into_iter().map(|p| [p[0] as f64, p[1] as f64]).collect(), closed: m.closed, inverted: m.invert })
        .collect();
    let mut b = Buf { img, offset: [0.0; 2], scale: (iw / (w / k)) as f64 };
    let mut i = start;
    while i < end {
        // those next to each other go together
        let need = |f: &VideoFx| p.item.and_then(|x| x.needs.iter().find(|n| n.fx == f.id && f.id > 0));
        let mut n = chain[i..end].iter().take_while(|f| lib(f)).count();
        // one that has to know the whole clip works by itself (or not yet)
        let alone = chain[i..i + n].iter().position(|f| super::study::kind(f).is_some());
        if let (Some(0), VideoFxType::Lib(id)) = (alone, chain[i].kind) {
            let fx = &chain[i];
            if let Some(s) = need(fx).and_then(|n| super::study::get(n.key)) {
                let h = Host { p, t, k, frames, start: ev.start, index: i - start, fx, id };
                b = super::study::apply(&s, fx, id, b, &super::fxlib::At { time: t - ev.start, song: t, size, fps: p.snap.fps.max(1) as f64, masks: &shapes, host: &h, index: h.index, beat: clip_beat });
            }
            i += 1;
            continue;
        }
        n = alone.unwrap_or(n);
        if n > 0 {
            let hosts: Vec<Host> = (i..i + n).filter_map(|m| if let VideoFxType::Lib(id) = chain[m].kind { Some(Host { p, t, k, frames, start: ev.start, index: m - start, fx: &chain[m], id }) } else { None }).collect();
            let steps: Vec<fxgpu::Step> = hosts.iter().map(|h| fxgpu::Step { fx: h.fx, id: h.id, at: super::fxlib::At { time: t - ev.start, song: t, size, fps: p.snap.fps.max(1) as f64, masks: &shapes, host: h, index: h.index, beat: clip_beat } }).collect();
            b = fxgpu::run(&steps, b);
            i += n;
            continue;
        }
        let j = chain[i..end].iter().position(lib).map(|n| i + n);
        if j.is_none() && upto.is_none() {
            break;
        }
        let j = j.unwrap_or(end);
        b = centred(b, size);
        let (bw, bh) = (b.img.width, b.img.height);
        let q = Placement {
            rect: [0.0, 0.0, bw as f32, bh as f32],
            pix: Pix::Still(Arc::new(to_plain(&b.img))),
            fit: Some(Fit::Stretch),
            lens: Lens::default(),
            roam: Roam::default(),
            chain: Some(chain[i..j].to_vec()),
            unit: Some((iw, ih)),
            flipped: true,
            ..plain.clone()
        };
        b.img = prepare_one(&q, t, k, frames).map_or_else(|| Fine::new(bw, bh), |p| cell_alone(p, bw, bh, None, frames));
        i = j;
    }
    // how it mixes with what is under it is for the end
    let mut rest: Vec<VideoFx> = chain[..i].iter().filter(|f| f.kind == VideoFxType::Blend).cloned().collect();
    rest.extend_from_slice(&chain[i..]);
    Some((b, rest))
}

/// A clip as it comes to one of its effects, alone, its box as large as `size`.
pub(super) fn clip_input(snap: &VideoSnap, item: &FilmItem, fx: Option<u64>, t: f64, size: [f32; 2], frames: Frames) -> Option<Buf> {
    let film = snap.film.as_ref()?;
    let (w, h) = (snap.width as f32, snap.height as f32);
    let mut p = film_placements(snap, film, vec![item], t, w, h, 1).pop()?;
    let k = size[0] / (p.rect[2] - p.rect[0]).max(1e-3);
    (p.rect, p.alpha) = ([0.0, 0.0, size[0], size[1]], 1.0);
    let Some(fx) = fx else { return stack(&p, t, k, frames, Some(0)).map(|b| b.0) };
    let (chain, _) = p.effects(p.layer?, p.layer?.active_voice(t, p.voice)?.0);
    let at = chain.iter().position(|f| f.id == fx)?;
    let first = chain.iter().position(|f| matches!(f.kind, VideoFxType::Lib(_)))?;
    stack(&p, t, k, frames, Some(if item.masks.is_empty() { at - first } else { at })).map(|b| b.0)
}

/// What library effects can ask for.
struct Host<'b, 'a> {
    p: &'b Placement<'a>,
    t: f64,
    k: f32,
    frames: Frames<'b>,
    start: f64,
    index: usize,
    fx: &'b VideoFx,
    id: super::fxlib::LibId,
}

impl Host<'_, '_> {
    fn track(&self, id: u64, t: f64) -> Option<LayerPixels> {
        if id & super::fxlib::SONG != 0 {
            return None;
        }
        let img = track_image(self.p.snap, self.p.film?, id, t, self.k, self.p.frame, self.p.depth + 1, self.frames)?;
        let size = [(self.p.frame.0 / self.k) as f64, (self.p.frame.1 / self.k) as f64];
        Some(LayerPixels { buf: Buf { img, offset: [0.0; 2], scale: self.k as f64 }, size })
    }
    fn beat(&self, t: f64) -> f64 {
        self.p.snap.tempo.beat(t) - self.p.item.map_or(0.0, |i| i.motion.beat)
    }
}

impl EffectHost for Host<'_, '_> {
    fn layer(&self, id: u64, _: bool) -> Option<LayerPixels> {
        self.track(id, self.t)
    }
    fn layer_at(&self, id: u64, t: f64, _: bool) -> Option<LayerPixels> {
        self.track(id, t)
    }
    fn layer_source_at(&self, id: u64, t: f64) -> Option<LayerPixels> {
        self.track(id, t)
    }
    fn audio(&self, id: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>> {
        self.p.snap.sound.as_ref()?.part(id, start, frames, rate)
    }
    fn self_at(&self, t: f64, n: usize) -> Option<Buf> {
        if self.p.depth >= DEEPEST || matches!(self.p.pix, Pix::Still(_) | Pix::Later(_)) {
            return None;
        }
        let t = self.start + t;
        let mut p = Placement { depth: self.p.depth + 1, ..self.p.clone() };
        if let Some(i) = p.item {
            p.fx = i.effects(t, self.p.snap.tempo.beat(t));
        }
        stack(&p, t, self.k, self.frames, Some(n.min(self.index))).map(|b| b.0)
    }
    fn comp_time_at_layer(&self, t: f64) -> Option<f64> {
        Some(self.start + t)
    }
    fn layer_time_at_comp(&self, t: f64) -> Option<f64> {
        Some(t - self.start)
    }
    fn params_at(&self, t: f64) -> Option<Params> {
        let own = self.p.item?.fx.iter().find(|f| f.id == self.fx.id)?.at(self.beat(self.start + t));
        let r = self.p.rect;
        Some(super::fxlib::params(&own, self.id, [((r[2] - r[0]) / self.k) as f64, ((r[3] - r[1]) / self.k) as f64]))
    }
}

fn prepare_one(p: &Placement, t: f64, k: f32, frames: Frames) -> Option<Prepared> {
    let [x0, y0, x1, y1] = p.rect;
    let (w, h) = (x1 - x0, y1 - y0);
    if w < 1.0 || h < 1.0 || p.alpha <= 0.001 {
        return None;
    }
    let clip = [x0.round().max(0.0) as i32, y0.round().max(0.0) as i32, x1.round() as i32, y1.round() as i32];
    let Some(layer) = p.layer else {
        // a colour fill: one pixel stretched over the rectangle
        let mut img = Image::new(1, 1);
        img.px.copy_from_slice(&[p.fill[0], p.fill[1], p.fill[2], 255]);
        return Some(Prepared {
            img: Arc::new(img),
            far: None,
            clip,
            cx: (x0 + x1) * 0.5,
            cy: (y0 + y1) * 0.5,
            cos: 1.0,
            sin: 0.0,
            inv_sx: 1.0 / w,
            inv_sy: 1.0 / h,
            flip_h: false,
            flip_v: false,
            mirror: None,
            pix: 0.0,
            ops: Vec::new(),
            alpha: p.alpha.min(1.0),
            src: [0.0, 0.0, 1.0, 1.0],
            cell: None,
            tv: None,
            inner: clip,
            swirl: None,
            wave: None,
            mask: None,
            blend: BlendMode::Normal,
            look: Look::default(),
            lut: None,
            src_alpha: false,
        });
    };
    // a trail cell shows the track as it was `delay` seconds ago
    let t = t - p.delay;
    let (ev, at) = layer.active_voice(t, p.voice)?;
    // a Rhythm ping-pong / whirl plays its notes backwards on every other step
    let chain: Vec<&VideoFx> = match &p.chain {
        Some(c) => c.iter().filter(|f| f.enabled).collect(),
        None => layer.fx.iter().chain(ev.fx.iter().flat_map(|v| v.iter())).chain(p.fx.iter()).filter(|f| f.enabled).collect(),
    };
    let fxs = || chain.iter().copied();
    let backwards = fxs().filter(|f| f.kind == VideoFxType::Rhythm).any(|f| matches!(f.p(0).round() as usize, RH_PINGPONG | RH_WHIRL) && rhythm_step(f, ev, 2) == 1);
    let at = if backwards { (ev.start + ev.end - at).clamp(ev.start, ev.end) } else { at };
    // (a hair early when going backwards: the frame ending there, not the one starting)
    let fine = || p.lens.zoom.max(1.0).min(4096.0 / w.max(h)).max(0.05);
    let mut far = None;
    let mut later = |l: Arc<Later>| {
        let size = hollow(l.w, l.h);
        far = Some(Far::Later(l));
        size
    };
    let (img, src_alpha) = match &p.pix {
        // as fine as it is seen (within reason, when it is zoomed far in)
        Pix::Space(s) => {
            let (img, on_card) = super::space::draw::render(p.snap, s, t, (w * fine()).round() as u32, (h * fine()).round() as u32, frames)?;
            far = on_card.map(Far::Made);
            (img, !s.space.world.sky)
        }
        Pix::Comp(f, by) => {
            if p.depth >= DEEPEST {
                return None;
            }
            // (its frame has the video's shape, whatever box shows it)
            let (fw, fh) = ((p.frame.0 * fine()).round().max(1.0), (p.frame.1 * fine()).round().max(1.0));
            let t = p.snap.tempo.secs((p.snap.tempo.beat(t) + by).max(0.0));
            let items: Vec<&FilmItem> = f.items.iter().filter(|i| i.shown && i.start <= t + 1e-9 && t + 1e-9 < i.end).collect();
            let k = k * fw / p.frame.0;
            if frames.card {
                (later(Arc::new(film_later(p.snap, f, &items, t, k, (fw, fh), p.depth + 1, frames))), true)
            } else {
                (Arc::new(to_plain(&film_image(p.snap, f, &items, t, k, (fw, fh), p.depth + 1, frames))), true)
            }
        }
        Pix::Text(x) => (Arc::new(x.draw(t, p.snap.tempo.beat(t), (h * fine()).round().max(1.0) as u32)), true),
        Pix::Still(i) => (i.clone(), true),
        Pix::Later(l) => (later(l.clone()), true),
        Pix::Below => return None,
        Pix::File => {
            let path = layer.sources.get(ev.source)?;
            let secs = p.item.and_then(|i| i.motion.time(p.snap.tempo.beat(t))).unwrap_or_else(|| ev.src_time(at) - if ev.rate < 0.0 { 1e-4 } else { 0.0 });
            let s = frames.of(path)?;
            (s.frame_at(secs)?, super::text::is_text(path) || s.see_through())
        }
    };
    let cr = p.roam.crop_rect();
    let src = [cr[0] * img.w as f32, cr[1] * img.h as f32, (cr[2] - cr[0]) * img.w as f32, (cr[3] - cr[1]) * img.h as f32];
    let (sw, sh) = (src[2].max(1.0), src[3].max(1.0));
    let (mut sx, mut sy) = match p.fit.unwrap_or(layer.fit) {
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
    // the cell: its centre wanders with the drift, and it may be turned
    let (mut ccx, mut ccy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
    if p.roam.drift > 0.0 {
        let d = p.roam.wander(t, p.spb);
        ccx += d.0 * w;
        ccy += d.1 * h;
    }
    let (cell, clip) = if p.roam.rotate != 0.0 || p.roam.drift > 0.0 {
        let (s, c) = p.roam.rotate.to_radians().sin_cos();
        let (hw, hh) = (w * 0.5, h * 0.5);
        let ex = hw * c.abs() + hh * s.abs();
        let ey = hw * s.abs() + hh * c.abs();
        let clip = [(ccx - ex).floor().max(0.0) as i32, (ccy - ey).floor().max(0.0) as i32, (ccx + ex).ceil() as i32, (ccy + ey).ceil() as i32];
        (Some([ccx, ccy, c, s, hw, hh]), clip)
    } else {
        (None, clip)
    };
    // what effects measure by
    let (w, h) = p.unit.unwrap_or((w, h));
    let (mut cx, mut cy) = (ccx + p.lens.x * w, ccy + p.lens.y * h);
    let mut zoom = p.lens.zoom.max(0.01);
    let mut rot = p.lens.rotate + p.roam.rotate;
    let mut mirror = None;
    let mut pix = 0.0f32;
    let mut alpha = p.alpha;
    let mut ops = Vec::new();
    let mut tv = None;
    let mut swirl = None;
    let mut wave = None;
    let (mut outline, mut shadow) = (None, None);
    let mut blend_mode = BlendMode::Normal;
    let mut lut = None;
    let mut look = Look { frame: (t * 30.0).max(0.0) as u32, half: [w * 0.5, h * 0.5], ..Default::default() };
    // flips from Rhythm effects; how far into its note the event is (0..1)
    let mut rflip = (false, false);
    let u = ((t - ev.start) / (ev.end - ev.start).max(1e-3)).clamp(0.0, 1.0) as f32;
    // the track's effects, then those of the clip the event comes from
    for fx in fxs() {
        let v = |i: usize| VideoFx::p(fx, i);
        match fx.kind {
            VideoFxType::Transform => {
                zoom *= v(0).max(0.01);
                cx += v(1) * w;
                cy += v(2) * h;
                rot += v(3);
            }
            // (done before, on the whole picture: `stacked`)
            VideoFxType::Lib(_) => {}
            VideoFxType::Pulse => zoom *= 1.0 + v(0) * (-dt * 1000.0 / v(1).max(1.0)).exp(),
            VideoFxType::Hit => zoom *= hit_zoom(v(0).round() as usize, v(1), v(2) / 1000.0, dt, (ev.end - ev.start).max(1e-3) as f32),
            VideoFxType::Spin => rot += v(0) * ev.index as f32,
            VideoFxType::Shake => {
                let amp = v(0) * w.min(h) * (-dt * 1000.0 / v(1).max(1.0)).exp();
                let step = (dt * 30.0) as u32;
                cx += amp * noise(ev.index, step * 2);
                cy += amp * noise(ev.index, step * 2 + 1);
            }
            VideoFxType::Flip => {
                let way = v(0).round() as u8;
                rflip.0 ^= way != 1;
                rflip.1 ^= way >= 1;
            }
            VideoFxType::Mirror => mirror = Some(v(0).round() as u8),
            VideoFxType::Pixelate => pix = v(0) * k,
            VideoFxType::Color => ops.push(color_matrix(v(0), v(1), v(2), v(3))),
            VideoFxType::Tint => ops.push(Op::Tint(hue_rgb(v(0)), v(1))),
            VideoFxType::Invert => ops.push(Op::Invert(v(0))),
            VideoFxType::Posterize => ops.push(Op::Posterize(v(0).round().max(2.0), v(1), (v(2) * k).round().max(1.0))),
            VideoFxType::Scanlines => ops.push(Op::Scanlines(v(0), (v(1) * k).max(1.0))),
            VideoFxType::Tv => {
                let roll = (v(4) as f64 * t).rem_euclid(1.0) as f32;
                tv = Some(Tv { noise: v(0), jitter: v(1) * 0.02 * w, bleed: v(2) * k, vignette: v(3), roll, frame: (t * 30.0).max(0.0) as u32, half: [w * 0.5, h * 0.5] });
            }
            VideoFxType::ChromaKey => {
                let (cb, cr) = cbcr(hue_rgb(v(0)));
                ops.push(Op::Key { cb, cr, tol: v(1), soft: v(2), spill: v(3) });
            }
            VideoFxType::Opacity => alpha *= v(0) * (1.0 - v(1) + v(1) * ev.vel as f32 / 127.0),
            VideoFxType::Rhythm => {
                let look_i = v(0).round() as usize;
                let amt = v(3);
                // eased progress through the note
                let out = 1.0 - (1.0 - u) * (1.0 - u);
                let s = |n: u32| rhythm_step(fx, ev, n);
                match look_i {
                    0 => rflip.0 ^= s(2) == 1,
                    1 => rflip.1 ^= s(2) == 1,
                    2 | 3 => {
                        // four steps: plain, h, h+v, v (anticlockwise; clockwise the other way)
                        let k = if look_i == 2 { s(4) } else { (4 - s(4)) % 4 };
                        rflip.0 ^= k == 1 || k == 2;
                        rflip.1 ^= k == 2 || k == 3;
                    }
                    4 => rot -= 90.0 * s(4) as f32,
                    5 => rot += 90.0 * s(4) as f32,
                    6 => rot += 180.0 * s(2) as f32,
                    7 => mirror = Some(s(2) as u8),
                    8 => mirror = Some(2 + s(2) as u8),
                    9 => mirror = Some([0u8, 2, 1, 3][s(4) as usize]),
                    10 => {
                        if s(2) == 1 {
                            ops.push(Op::Invert(1.0));
                        }
                    }
                    11 => {
                        // brightness flips, the colours stay
                        if s(2) == 1 {
                            ops.push(Op::Invert(1.0));
                            ops.push(color_matrix(0.0, 1.0, 1.0, 180.0));
                        }
                    }
                    12 => {
                        if s(2) == 1 {
                            ops.push(color_matrix(0.0, 1.0, 1.0, 180.0));
                        }
                    }
                    13 => {
                        let n = v(2).round().clamp(3.0, 8.0) as u32;
                        let k = s(n);
                        if k > 0 {
                            ops.push(color_matrix(0.0, 1.0, 1.0, 360.0 * k as f32 / n as f32));
                        }
                    }
                    14 => {
                        if s(2) == 1 {
                            ops.push(color_matrix(0.0, 1.0, 0.0, 0.0));
                        }
                    }
                    RH_PINGPONG => {}
                    RH_WHIRL => rflip.0 ^= s(2) == 1,
                    17..=21 => {
                        // stretch / squash: the height between (1 - amount) and full, feet on the ground
                        let lo = 1.0 - amt * 0.6;
                        let tri = 1.0 - (2.0 * u - 1.0).abs();
                        let f = match look_i {
                            17 => lo + (1.0 - lo) * out,
                            18 => lo + (1.0 - lo) * tri,
                            19 => 1.0 - (1.0 - lo) * out,
                            20 => 1.0 - (1.0 - lo) * tri,
                            _ => lo + (1.0 - lo) * out,
                        };
                        sy *= f;
                        if look_i != 21 {
                            cy += (1.0 - f) * h * 0.5;
                        }
                    }
                    22 => {
                        // wide to tall (or tall to wide on the other step)
                        let a = 1.0 - amt * 0.6;
                        let (fx0, fy0, fx1, fy1) = if s(2) == 0 { (1.0, a, a, 1.0) } else { (a, 1.0, 1.0, a) };
                        sx *= fx0 + (fx1 - fx0) * out;
                        sy *= fy0 + (fy1 - fy0) * out;
                    }
                    23 => {
                        // swing from one side to the other, zoomed so the corners stay covered
                        let dir = if s(2) == 0 { 1.0 } else { -1.0 };
                        let ang = amt * 30.0 * dir * (2.0 * out - 1.0);
                        let r = ang.abs().to_radians();
                        zoom *= r.cos() + (w.max(h) / w.min(h)) * r.sin();
                        rot += ang;
                    }
                    24 => look.blur += amt * 30.0 * k * (1.0 - u),
                    25 => {
                        let a = amt * (1.0 - u);
                        if a > 1e-3 {
                            look.zblur = [a, 0.5, 0.5];
                        }
                    }
                    26 => {
                        let tri = 1.0 - (2.0 * u - 1.0).abs();
                        let e = 1.0 - (1.0 - tri) * (1.0 - tri);
                        zoom *= (1.0 - amt * 0.9) + amt * 0.9 * e;
                    }
                    _ => {}
                }
            }
            VideoFxType::Grade => {
                let (temp, tint) = (v(2), v(3));
                ops.push(Op::Grade {
                    exp: 2f32.powf(v(0)),
                    contrast: v(1),
                    wb: [1.0 + 0.3 * temp + 0.1 * tint, 1.0 - 0.2 * tint, 1.0 - 0.3 * temp + 0.1 * tint],
                    sat: v(4),
                    vib: v(5),
                    lift: v(6),
                    inv_gamma: 1.0 / v(7).max(0.05),
                    gain: v(8),
                });
            }
            VideoFxType::Swirl => {
                let lfo = if v(0) < 0.5 { ev.vibrato(at) as f32 } else { (std::f64::consts::TAU * v(3) as f64 * (at - ev.start)).sin() as f32 };
                let angle = (v(1) * 3.0 * lfo).clamp(-1.25, 1.25);
                if angle.abs() > 1e-4 {
                    swirl = Some(Swirl { angle, radius: v(2) * w.min(h) * 0.5 * (w.max(h) / w.min(h)).sqrt(), c: [(v(4) - 0.5) * w, (v(5) - 0.5) * h] });
                }
            }
            VideoFxType::Wave => {
                let (int, dir, phase) = if v(0) < 0.5 {
                    match ev.scratch(at) {
                        Some((rate, moved)) => (((rate - 1.0).abs() as f32).min(1.0), if rate < 0.0 { -1.0 } else { 1.0 }, (moved.abs().fract() * std::f64::consts::TAU) as f32),
                        None => (0.0, 1.0, 0.0),
                    }
                } else {
                    (1.0, 1.0, ((at - ev.start) * v(4) as f64 * std::f64::consts::TAU) as f32)
                };
                if int > 1e-3 {
                    wave = Some(Wave { amp: (v(1) * 1.5 * int * dir).clamp(-0.35, 0.35) * sw, freq: v(2).clamp(0.25, 64.0), phase, smear: v(3) * int * dir });
                }
            }
            VideoFxType::Outline => {
                if v(0) > 0.0 && v(5) > 0.0 {
                    outline = Some((hsv(v(1), v(2), v(3)), v(0) * k, v(4), v(5)));
                }
            }
            VideoFxType::Shadow => {
                if v(3) > 0.0 {
                    let (s, c) = v(1).to_radians().sin_cos();
                    shadow = Some((v(0) * k * c, v(0) * k * s, v(2) * k, v(3), v(4)));
                }
            }
            VideoFxType::Echo => {}
            VideoFxType::Blend => blend_mode = BlendMode::from_param(v(0)),
            VideoFxType::Lut => {
                // one table per cell: a later LUT effect replaces an earlier one
                if let Some(Ok(l)) = fx.file.as_deref().map(super::lut::load) {
                    lut = Some(l);
                    ops.push(Op::Lut(v(0)));
                }
            }
            VideoFxType::Blur => look.blur += v(0) * k,
            VideoFxType::Glow => look.glow = [v(0) * k, v(1), v(2).min(0.95)],
            VideoFxType::Sharpen => look.sharpen += v(0),
            VideoFxType::RgbSplit => {
                let (s, c) = v(1).to_radians().sin_cos();
                look.split = [v(0) * k * c, v(0) * k * s];
            }
            VideoFxType::Vignette => look.vignette = [v(0), v(1), v(2)],
            VideoFxType::Grain => look.grain += v(0),
            VideoFxType::Mask => {
                look.mask = [v(0).round() + 1.0, v(1), v(2), v(6).round()];
                look.mask2 = [v(3) * 0.5, v(4) * 0.5, v(5).clamp(0.0, 0.999)];
            }
            VideoFxType::Kaleidoscope => look.kaleido = [v(0).round().max(2.0), v(1).to_radians()],
            VideoFxType::Bulge => {
                if v(0).abs() > 1e-3 {
                    look.bulge = [v(0).clamp(-0.9, 1.0), v(1) * w.min(h) * 0.5, (v(2) - 0.5) * w, (v(3) - 0.5) * h];
                }
            }
            VideoFxType::Ripple => {
                if v(0) > 0.0 {
                    let m = w.min(h);
                    look.ripple = [v(0) * m, v(1) * std::f32::consts::TAU / m, (t * v(2) as f64 * std::f64::consts::TAU).rem_euclid(std::f64::consts::TAU) as f32, (v(3) - 0.5) * w];
                    look.ripple2 = (v(4) - 0.5) * h;
                }
            }
            VideoFxType::Polar => {
                if v(1) > 0.0 {
                    look.polar = [v(0).round() + 1.0, v(1), v(2).to_radians()];
                }
            }
            VideoFxType::Tile => look.tile = [v(0).round().max(1.0), v(1).round().max(1.0), v(2).round()],
            VideoFxType::Glitch => {
                if v(0) > 0.0 {
                    look.glitch = [v(0), (v(1) * k).max(1.0), (t * v(2) as f64).max(0.0).floor() as f32, v(3) * k];
                }
            }
            VideoFxType::ZoomBlur => {
                if v(0) > 0.0 {
                    look.zblur = [v(0), v(1), v(2)];
                }
            }
            VideoFxType::MotionBlur => {
                let (s, c) = v(1).to_radians().sin_cos();
                look.mblur = [v(0) * k * c, v(0) * k * s];
            }
            VideoFxType::Edges => {
                look.edges = [v(0).round() + 1.0, v(1), (v(2) * k).max(0.5)];
                look.edge_c = hsv(v(3), v(4), 1.0);
            }
            VideoFxType::Halftone => {
                let (s, c) = v(1).to_radians().sin_cos();
                ops.push(Op::Halftone { size: (v(0) * k).max(2.0), cos: c, sin: s, amt: v(2), ink: v(3).round() });
            }
            VideoFxType::GradientMap => ops.push(Op::Gmap { dark: hsv(v(0), v(4), v(1)), light: hsv(v(2), v(4), v(3)), amt: v(5) }),
            VideoFxType::Pattern => ops.push(Op::Pattern {
                kind: v(0).round(),
                scale: v(1).max(0.01),
                phase: (t * v(2) as f64 * std::f64::consts::TAU).rem_euclid(std::f64::consts::TAU * 8.0) as f32,
                a: hsv(v(3), v(5), 1.0),
                b: hsv(v(4), v(5), 1.0),
                amt: v(6),
                mode: v(7).round(),
            }),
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
    // an outline or shadow may reach past the cell
    let reach = outline.map(|o| o.1 + 1.0).unwrap_or(0.0).max(shadow.map(|s| s.0.abs().max(s.1.abs()) + s.2 + 1.0).unwrap_or(0.0)).ceil() as i32;
    let inner = clip;
    let clip = if reach > 0 && cell.is_none() { [clip[0] - reach, clip[1] - reach, clip[2] + reach, clip[3] + reach].map(|v| v.max(0)) } else { clip };
    let mut pr = Prepared {
        img,
        far,
        clip,
        cx,
        cy,
        cos,
        sin,
        inv_sx: 1.0 / sx,
        inv_sy: 1.0 / sy,
        flip_h: rflip.0 ^ (!p.flipped && ev.flip.0 != p.lens.flip_h),
        flip_v: rflip.1 ^ (!p.flipped && ev.flip.1 != p.lens.flip_v),
        mirror,
        pix,
        ops,
        alpha: alpha.min(1.0),
        src,
        cell,
        tv,
        inner,
        swirl,
        wave,
        mask: None,
        blend: blend_mode,
        look,
        lut,
        src_alpha,
    };
    if outline.is_some() || shadow.is_some() {
        pr.mask = Some(build_mask(&pr, outline, shadow, frames.card));
    }
    Some(pr)
}

fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let c = hue_rgb(h);
    c.map(|x| v * (1.0 - s + s * x))
}

/// The cell's drawn alpha on a coarse grid over its clip, turned into a distance field
/// (outline) and a blurred copy (shadow).
fn build_mask(p: &Prepared, outline: Option<([f32; 3], f32, f32, f32)>, shadow: Option<(f32, f32, f32, f32, f32)>, card: bool) -> Mask {
    let _p = crate::prof::scope("video: outline and shadow masks");
    let [x0, y0, x1, y1] = p.clip;
    let (cw, ch) = ((x1 - x0).max(1) as f32, (y1 - y0).max(1) as f32);
    let f = (cw.max(ch) / 360.0).max(1.0);
    let (w, h) = ((cw / f).ceil() as usize + 1, (ch / f).ceil() as usize + 1);
    let made = Mask {
        x0: x0 as f32,
        y0: y0 as f32,
        f,
        w,
        h,
        dist: Vec::new(),
        soft: Vec::new(),
        blur: shadow.map_or(0, |s| (s.2 / f / 1.7).round() as usize),
        outline,
        shadow: shadow.map(|(dx, dy, _, op, br)| ([br; 3], dx, dy, op)),
    };
    if card {
        return made;
    }
    let mut base = vec![0.0f32; w * h];
    base.par_chunks_mut(w).enumerate().for_each(|(j, row)| {
        for (i, o) in row.iter_mut().enumerate() {
            let (sx, sy) = (x0 as f32 + (i as f32 + 0.5) * f, y0 as f32 + (j as f32 + 0.5) * f);
            *o = shade(p, sx as i32, sy as i32, sx, sy).map(|x| x.1).unwrap_or(0.0);
        }
    });
    // chamfer distance to the shape, in mask pixels
    let mut dist: Vec<f32> = base.iter().map(|a| if *a > 0.5 { 0.0 } else { 1e6 }).collect();
    if outline.is_some() {
        let d2 = std::f32::consts::SQRT_2;
        for j in 0..h {
            for i in 0..w {
                let mut d = dist[j * w + i];
                if i > 0 { d = d.min(dist[j * w + i - 1] + 1.0); }
                if j > 0 {
                    d = d.min(dist[(j - 1) * w + i] + 1.0);
                    if i > 0 { d = d.min(dist[(j - 1) * w + i - 1] + d2); }
                    if i + 1 < w { d = d.min(dist[(j - 1) * w + i + 1] + d2); }
                }
                dist[j * w + i] = d;
            }
        }
        for j in (0..h).rev() {
            for i in (0..w).rev() {
                let mut d = dist[j * w + i];
                if i + 1 < w { d = d.min(dist[j * w + i + 1] + 1.0); }
                if j + 1 < h {
                    d = d.min(dist[(j + 1) * w + i] + 1.0);
                    if i + 1 < w { d = d.min(dist[(j + 1) * w + i + 1] + d2); }
                    if i > 0 { d = d.min(dist[(j + 1) * w + i - 1] + d2); }
                }
                dist[j * w + i] = d;
            }
        }
        dist.iter_mut().for_each(|d| *d *= f);
    }
    // box blur, three passes each way
    let mut soft = Vec::new();
    if shadow.is_some() {
        soft = base.clone();
        let r = made.blur;
        if r > 0 {
            let mut tmp = vec![0.0f32; w * h];
            for _ in 0..3 {
                for j in 0..h {
                    let row = &soft[j * w..(j + 1) * w];
                    let mut acc: f32 = row[..r.min(w)].iter().sum();
                    for i in 0..w {
                        if i + r < w { acc += row[i + r]; }
                        if i > r { acc -= row[i - r - 1]; }
                        let n = (i + r).min(w - 1) - i.saturating_sub(r) + 1;
                        tmp[j * w + i] = acc / n as f32;
                    }
                }
                for i in 0..w {
                    let mut acc: f32 = (0..r.min(h)).map(|j| tmp[j * w + i]).sum();
                    for j in 0..h {
                        if j + r < h { acc += tmp[(j + r) * w + i]; }
                        if j > r { acc -= tmp[(j - r - 1) * w + i]; }
                        let n = (j + r).min(h - 1) - j.saturating_sub(r) + 1;
                        soft[j * w + i] = acc / n as f32;
                    }
                }
            }
        }
    }
    Mask { dist, soft, ..made }
}

#[inline]
/// A 5 × 5 Gaussian of the cell's picture around (u, v) (crop pixels), `r` output pixels wide
/// (`gauss` in cell.wgsl).
fn gauss(p: &Prepared, u: f32, v: f32, r: f32) -> [f32; 3] {
    const W: [f32; 5] = [1.0, 4.0, 6.0, 4.0, 1.0];
    let (sw, sh) = (p.src[2], p.src[3]);
    let (rx, ry) = (r * p.inv_sx.abs() * 0.5, r * p.inv_sy.abs() * 0.5);
    let mut acc = [0.0f32; 3];
    for j in 0..5 {
        for i in 0..5 {
            let w = W[i] * W[j] / 256.0;
            let s = sample(&p.img, (u + (i as f32 - 2.0) * rx).clamp(0.0, sw - 0.01) + p.src[0], (v + (j as f32 - 2.0) * ry).clamp(0.0, sh - 0.01) + p.src[1]);
            for k in 0..3 {
                acc[k] += s[k] * w;
            }
        }
    }
    acc
}

/// The alpha of `img` at (u, v), bilinear like `sample`.
fn sample_alpha(img: &Image, u: f32, v: f32) -> f32 {
    let (w, h) = (img.w as i32, img.h as i32);
    let fx = (u - 0.5).max(0.0);
    let fy = (v - 0.5).max(0.0);
    let x0 = (fx as i32).min(w - 1);
    let y0 = (fy as i32).min(h - 1);
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let (ax, ay) = (fx - x0 as f32, fy - y0 as f32);
    let a = |x: i32, y: i32| img.px[((y * w + x) * 4 + 3) as usize] as f32;
    let top = a(x0, y0) + (a(x1, y0) - a(x0, y0)) * ax;
    let bot = a(x0, y1) + (a(x1, y1) - a(x0, y1)) * ax;
    (top + (bot - top) * ay) / 255.0
}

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

/// The colour and alpha the cell draws at screen point (`fx`, `fy`) (pixel `x`, `y`).
fn shade(p: &Prepared, x: i32, y: i32, fx: f32, fy: f32) -> Option<([f32; 3], f32)> {
    let [ia, ib, ic, id] = p.inner;
    if p.cell.is_none() && (x < ia || y < ib || x >= ic || y >= id) {
        return None;
    }
    let (sw, sh) = (p.src[2], p.src[3]);
    if let Some([ccx, ccy, c, s, hw, hh]) = p.cell {
        let (dx, dy) = (fx - ccx, fy - ccy);
        if (c * dx + s * dy).abs() > hw || (-s * dx + c * dy).abs() > hh {
            return None;
        }
    }
    let mut lx = fx - p.cx;
    let mut ly = fy - p.cy;
    // (cell-centred position, for the vignette)
    let (vx, vy) = (lx, ly);
    if let Some(tv) = &p.tv {
        if tv.jitter > 0.0 {
            // each line wobbles; now and then a band tears further
            let line = (y as u32) / 2;
            let tear = if noise(tv.frame, line / 24) > 0.85 { 4.0 } else { 1.0 };
            lx += tv.jitter * tear * noise(tv.frame.wrapping_mul(7919), line);
        }
    }
    let lk = &p.look;
    let mut gshift = 0.0f32;
    if lk.glitch[0] > 0.0 {
        // bands torn sideways, a new pattern every frame of the effect's rate
        let band = (y as f32 / lk.glitch[1]).floor() as u32;
        let f = lk.glitch[2] as u32;
        if noise(f, band) > 1.0 - 1.6 * lk.glitch[0] {
            let n = noise(f.wrapping_mul(7).wrapping_add(3), band);
            lx += n * lk.glitch[0] * lk.half[0] * 0.5;
            gshift = lk.glitch[3] * if n < 0.0 { -1.0 } else { 1.0 };
        }
    }
    if let Some(sw) = &p.swirl {
        let (dx, dy) = (lx - sw.c[0], ly - sw.c[1]);
        let r = (dx * dx + dy * dy).sqrt();
        if r < sw.radius {
            let f = 1.0 - r / sw.radius;
            let ang = sw.angle * f * f * (3.0 - 2.0 * f);
            let (s, c) = ang.sin_cos();
            lx = sw.c[0] + c * dx - s * dy;
            ly = sw.c[1] + s * dx + c * dy;
        }
    }
    if lk.bulge[1] > 0.0 {
        let (dx, dy) = (lx - lk.bulge[2], ly - lk.bulge[3]);
        let r = (dx * dx + dy * dy).sqrt();
        if r < lk.bulge[1] && r > 1e-4 {
            // a bulge samples nearer its centre (magnifies), a pinch further out
            let f = (r / lk.bulge[1]).powf(1.0 + lk.bulge[0]) * lk.bulge[1] / r;
            lx = lk.bulge[2] + dx * f;
            ly = lk.bulge[3] + dy * f;
        }
    }
    if lk.ripple[0] > 0.0 {
        let (dx, dy) = (lx - lk.ripple[3], ly - lk.ripple2);
        let r = (dx * dx + dy * dy).sqrt().max(1e-4);
        let o = lk.ripple[0] * (r * lk.ripple[1] - lk.ripple[2]).sin();
        lx += dx / r * o;
        ly += dy / r * o;
    }
    if lk.polar[0] > 0.0 {
        use std::f32::consts::TAU;
        let (hw, hh) = (lk.half[0], lk.half[1]);
        // wrapping reaches the corners (no black around the planet); unwrapping reads the
        // largest circle inside the cell
        let (nx, ny) = if lk.polar[0] < 1.5 {
            let rr = (hw * hw + hh * hh).sqrt();
            // wrap: around the middle is across the picture, outwards is down it
            let a = (ly.atan2(lx) - lk.polar[2]).rem_euclid(TAU) / TAU;
            let r = (lx * lx + ly * ly).sqrt() / rr;
            ((a - 0.5) * 2.0 * hw, (1.0 - r) * 2.0 * hh - hh)
        } else {
            let rr = hw.min(hh);
            // unwrap: across the cell goes around a circle
            let a = (lx / hw + 1.0) * 0.5 * TAU + lk.polar[2];
            let r = (ly / hh + 1.0) * 0.5 * rr;
            (r * a.cos(), r * a.sin())
        };
        lx += (nx - lx) * lk.polar[1];
        ly += (ny - ly) * lk.polar[1];
    }
    if p.look.kaleido[0] > 0.0 {
        let seg = std::f32::consts::TAU / p.look.kaleido[0];
        let turn = p.look.kaleido[1];
        let r = (lx * lx + ly * ly).sqrt();
        let mut a = (ly.atan2(lx) - turn).rem_euclid(seg);
        if a > seg * 0.5 {
            a = seg - a;
        }
        let (s, c) = (a + turn).sin_cos();
        lx = r * c;
        ly = r * s;
    }
    if p.pix > 1.0 {
        lx = ((lx / p.pix).floor() + 0.5) * p.pix;
        ly = ((ly / p.pix).floor() + 0.5) * p.pix;
    }
    let rx = p.cos * lx + p.sin * ly;
    let ry = -p.sin * lx + p.cos * ly;
    let mut u = rx * p.inv_sx + sw * 0.5;
    let mut v = ry * p.inv_sy + sh * 0.5;
    let mut smear = 0.0;
    if let Some(wv) = &p.wave {
        u += (std::f32::consts::TAU * (v / sh.max(1.0)) * wv.freq + wv.phase).sin() * wv.amp;
        smear = wv.smear * 0.25 * sw;
    }
    if lk.tile[0] > 0.0 {
        let fold = |x: f32, n: f32, size: f32| {
            let t = x / size * n;
            let i = t.floor();
            let mut f = t - i;
            if lk.tile[2] > 0.5 && (i as i64).rem_euclid(2) == 1 {
                f = 1.0 - f;
            }
            (f * size).min(size - 0.01)
        };
        u = fold(u, lk.tile[0], sw);
        v = fold(v, lk.tile[1], sh);
    }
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
        return None;
    }
    let mut c = match &p.tv {
        Some(tv) => {
            let v = if tv.roll > 0.0 { (v + tv.roll * sh).rem_euclid(sh) } else { v };
            let mut c = sample(&p.img, u + p.src[0], v + p.src[1]);
            if tv.bleed > 0.0 {
                // red and blue smear sideways
                let b = tv.bleed * p.inv_sx;
                c[0] = sample(&p.img, (u + b).clamp(0.0, sw - 0.01) + p.src[0], v + p.src[1])[0];
                c[2] = sample(&p.img, (u - b).clamp(0.0, sw - 0.01) + p.src[0], v + p.src[1])[2];
            }
            if tv.noise > 0.0 {
                let n = noise(tv.frame.wrapping_mul(31).wrapping_add(x as u32), y as u32) * 0.35 * tv.noise;
                for ch in c.iter_mut() {
                    *ch += n;
                }
            }
            if tv.vignette > 0.0 {
                let d = (vx / tv.half[0]).powi(2) + (vy / tv.half[1]).powi(2);
                let g = (1.0 - tv.vignette * d * 0.6).max(0.0);
                for ch in c.iter_mut() {
                    *ch *= g;
                }
            }
            c
        }
        None if smear != 0.0 => {
            // average along the ripple
            let mut acc = [0.0f32; 3];
            for k in [-1.0f32, -0.5, 0.0, 0.5, 1.0] {
                let c = sample(&p.img, (u + smear * k).clamp(0.0, sw - 0.01) + p.src[0], v + p.src[1]);
                for i in 0..3 {
                    acc[i] += c[i] * 0.2;
                }
            }
            acc
        }
        None => sample(&p.img, u + p.src[0], v + p.src[1]),
    };
    let at = |uu: f32, vv: f32| sample(&p.img, uu.clamp(0.0, sw - 0.01) + p.src[0], vv.clamp(0.0, sh - 0.01) + p.src[1]);
    if lk.zblur[0] > 0.0 {
        let (cu, cv) = (lk.zblur[1] * sw, lk.zblur[2] * sh);
        let mut acc = [0.0f32; 3];
        for i in 0..12 {
            let f = i as f32 / 11.0 * lk.zblur[0] * 0.5;
            let s = at(u + (cu - u) * f, v + (cv - v) * f);
            for k in 0..3 {
                acc[k] += s[k] / 12.0;
            }
        }
        c = acc;
    }
    if lk.mblur != [0.0, 0.0] {
        let (dx, dy) = (lk.mblur[0] * p.inv_sx, lk.mblur[1] * p.inv_sy);
        let mut acc = [0.0f32; 3];
        for i in 0..12 {
            let f = i as f32 / 11.0 - 0.5;
            let s = at(u + dx * f, v + dy * f);
            for k in 0..3 {
                acc[k] += s[k] / 12.0;
            }
        }
        c = acc;
    }
    if gshift != 0.0 {
        let d = gshift * p.inv_sx;
        c[0] = at(u + d, v)[0];
        c[2] = at(u - d, v)[2];
    }
    if lk.blur > 0.0 {
        c = gauss(p, u, v, lk.blur);
    }
    if lk.split != [0.0, 0.0] {
        let (dx, dy) = (lk.split[0] * p.inv_sx, lk.split[1] * p.inv_sy);
        c[0] = sample(&p.img, (u + dx).clamp(0.0, sw - 0.01) + p.src[0], (v + dy).clamp(0.0, sh - 0.01) + p.src[1])[0];
        c[2] = sample(&p.img, (u - dx).clamp(0.0, sw - 0.01) + p.src[0], (v - dy).clamp(0.0, sh - 0.01) + p.src[1])[2];
    }
    if lk.sharpen > 0.0 {
        let b = gauss(p, u, v, 1.5);
        for i in 0..3 {
            c[i] += lk.sharpen * (c[i] - b[i]);
        }
    }
    if lk.glow[1] > 0.0 {
        let b = gauss(p, u, v, lk.glow[0]);
        for i in 0..3 {
            c[i] += (b[i] - lk.glow[2]).max(0.0) / (1.0 - lk.glow[2]) * lk.glow[1];
        }
    }
    if lk.edges[0] > 0.0 {
        let (tx, ty) = (lk.edges[2] * p.inv_sx, lk.edges[2] * p.inv_sy);
        let l = |du: f32, dv: f32| {
            let s = at(u + du * tx, v + dv * ty);
            0.2126 * s[0] + 0.7152 * s[1] + 0.0722 * s[2]
        };
        let (tl, tc, tr, ml, mr, bl, bc, br) = (l(-1.0, -1.0), l(0.0, -1.0), l(1.0, -1.0), l(-1.0, 0.0), l(1.0, 0.0), l(-1.0, 1.0), l(0.0, 1.0), l(1.0, 1.0));
        let gx = (tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl);
        let gy = (bl + 2.0 * bc + br) - (tl + 2.0 * tc + tr);
        let e = (gx * gx + gy * gy).sqrt() * 0.25;
        let amt = lk.edges[1];
        match lk.edges[0] as i32 {
            1 => {
                let d = 1.0 - (amt * smoothstep(0.08, 0.25, e)).min(1.0);
                for ch in c.iter_mut() {
                    *ch *= d;
                }
            }
            2 => {
                let g = (e * amt * 3.0).clamp(0.0, 1.0);
                c = lk.edge_c.map(|x| x * g);
            }
            _ => {
                let g = (e * 3.0).clamp(0.0, 1.0) * amt * 1.5;
                let keep = 1.0 - (amt * 0.7).min(1.0);
                for i in 0..3 {
                    c[i] = c[i] * keep + lk.edge_c[i] * g;
                }
            }
        }
    }
    if lk.vignette[0] > 0.0 {
        let d = ((vx / lk.half[0]).powi(2) + (vy / lk.half[1]).powi(2)).sqrt();
        let [amt, size, soft] = lk.vignette;
        let g = 1.0 - amt * smoothstep(size * (1.0 - soft), size + soft * 0.5, d);
        for ch in c.iter_mut() {
            *ch *= g;
        }
    }
    if lk.grain > 0.0 {
        let n = noise(lk.frame.wrapping_mul(131).wrapping_add(x as u32), (y as u32) ^ lk.frame.wrapping_mul(17)) * 0.3 * lk.grain;
        for ch in c.iter_mut() {
            *ch += n;
        }
    }
    let mut a = p.alpha;
    if p.src_alpha {
        a *= sample_alpha(&p.img, u + p.src[0], v + p.src[1]);
    }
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
            Op::Posterize(l, dither, size) => {
                let d = if dither > 0.0 { bayer((x as f32 / size) as u32, (y as f32 / size) as u32) * dither } else { 0.0 };
                for ch in c.iter_mut() {
                    *ch = ((ch.clamp(0.0, 1.0) * (l - 1.0) + d).round() / (l - 1.0)).clamp(0.0, 1.0);
                }
            }
            Op::Lut(amt) => {
                if let Some(l) = &p.lut {
                    let o = l.apply(c);
                    for i in 0..3 {
                        c[i] = c[i].clamp(0.0, 1.0) + (o[i] - c[i].clamp(0.0, 1.0)) * amt;
                    }
                }
            }
            Op::Scanlines(amt, sp) => {
                if (y as f32 % sp) < sp * 0.5 {
                    for ch in c.iter_mut() {
                        *ch *= 1.0 - amt;
                    }
                }
            }
            Op::Grade { exp, contrast, wb, sat, vib, lift, inv_gamma, gain } => {
                for i in 0..3 {
                    c[i] = ((c[i] * exp * wb[i] - 0.18) * contrast + 0.18).max(0.0);
                }
                let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                let mx = c[0].max(c[1]).max(c[2]);
                let mn = c[0].min(c[1]).min(c[2]);
                // vibrance pushes the dull colours more than the vivid ones
                let s = sat * (1.0 + vib * (1.0 - (mx - mn).clamp(0.0, 1.0)));
                for ch in c.iter_mut() {
                    let x = (l + (*ch - l) * s).max(0.0);
                    let x = (x * gain + lift * (1.0 - x)).clamp(0.0, 1.0);
                    *ch = x.powf(inv_gamma);
                }
            }
            Op::Gmap { dark, light, amt } => {
                let l = (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).clamp(0.0, 1.0);
                for i in 0..3 {
                    c[i] += (dark[i] + (light[i] - dark[i]) * l - c[i]) * amt;
                }
            }
            Op::Pattern { kind, scale, phase, a: ca, b: cb2, amt, mode } => {
                let m = lk.half[0].min(lk.half[1]).max(1.0) / scale;
                let f = pattern(kind as i32, vx / m, vy / m, phase);
                let pc = [ca[0] + (cb2[0] - ca[0]) * f, ca[1] + (cb2[1] - ca[1]) * f, ca[2] + (cb2[2] - ca[2]) * f];
                for i in 0..3 {
                    let o = match mode as i32 {
                        0 => pc[i],
                        1 => c[i] * pc[i],
                        2 => c[i] + pc[i],
                        _ => 1.0 - (1.0 - c[i].clamp(0.0, 1.0)) * (1.0 - pc[i]),
                    };
                    c[i] += (o - c[i]) * amt;
                }
            }
            Op::Halftone { size, cos, sin, amt, ink } => {
                let (qx, qy) = (x as f32 + 0.5, y as f32 + 0.5);
                let (rx, ry) = ((cos * qx + sin * qy) / size, (-sin * qx + cos * qy) / size);
                let (dx, dy) = (rx - rx.floor() - 0.5, ry - ry.floor() - 0.5);
                let d = (dx * dx + dy * dy).sqrt() * 2.0;
                let l = (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).clamp(0.0, 1.0);
                let rad = (1.0 - l).sqrt();
                let dot = 1.0 - smoothstep(rad - 0.12, rad + 0.12, d);
                for i in 0..3 {
                    let o = if ink > 0.5 { 1.0 + (c[i].clamp(0.0, 1.0) - 1.0) * dot } else { 1.0 - dot };
                    c[i] += (o - c[i]) * amt;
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
    if p.look.mask[0] > 0.0 {
        a *= mask_cover(&p.look, vx, vy);
    }
    if a <= 0.0 { None } else { Some((c, a)) }
}

/// `o` (premultiplied colour, coverage) with `c` drawn over it at `a`, as `over` in cell.wgsl.
fn over(o: &mut [f32; 4], c: [f32; 3], a: f32) {
    for k in 0..3 {
        o[k] = c[k].clamp(0.0, 1.0) * a + o[k] * (1.0 - a);
    }
    o[3] = a + o[3] * (1.0 - a);
}

/// A cell's pixel `o` (shadow, outline and picture together) mixed into `d` by `mode`.
fn put(d: &mut [u8], o: [f32; 4], mode: BlendMode) {
    for k in 0..3 {
        d[k] = (mode.apply(d[k] as f32 / 255.0, o[k], o[3]).clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    d[3] = 255;
}

/// What a cell (its shadow and outline too) puts on a pixel: colour times coverage, coverage.
fn pixel(p: &Prepared, x: i32, y: i32) -> [f32; 4] {
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let mut o = [0.0f32; 4];
    if let Some(m) = &p.mask {
        if let Some((col, dx, dy, op)) = m.shadow {
            let a = m.at(&m.soft, fx - dx, fy - dy, 0.0) * op * p.alpha;
            if a > 0.002 {
                over(&mut o, col, a);
            }
        }
        if let Some((col, th, soft, op)) = m.outline {
            let dist = m.at(&m.dist, fx, fy, 1e6);
            let a = (1.0 - smoothstep(th * (1.0 - soft), th + 0.5, dist)) * op * p.alpha;
            if a > 0.002 {
                over(&mut o, col, a);
            }
        }
    }
    if let Some((c, a)) = shade(p, x, y, fx, fy) {
        over(&mut o, c, a);
    }
    o
}

fn raster(p: &Prepared, band: &mut [u8], y_start: i32, width: i32) {
    let rows = (band.len() / (width as usize * 4)) as i32;
    let ya = p.clip[1].max(y_start);
    let yb = p.clip[3].min(y_start + rows);
    let xa = p.clip[0].max(0);
    let xb = p.clip[2].min(width);
    for y in ya..yb {
        let row = ((y - y_start) * width) as usize * 4;
        for x in xa..xb {
            let i = row + x as usize * 4;
            let o = pixel(p, x, y);
            if o[3] > 0.0 {
                put(&mut band[i..i + 4], o, p.blend);
            }
        }
    }
}

fn lerp_rect(a: [f32; 4], b: [f32; 4], e: f32) -> [f32; 4] {
    [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * e)
}

/// `r` moved just past the canvas edge nearest to it.
fn off_screen(r: [f32; 4], w: f32, h: f32) -> [f32; 4] {
    let (cx, cy) = ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5);
    let d = [cx, w - cx, cy, h - cy];
    let k = (0..4).min_by(|&i, &j| d[i].total_cmp(&d[j])).unwrap_or(0);
    let (dx, dy) = match k {
        0 => (-r[2], 0.0),
        1 => (w - r[0], 0.0),
        2 => (0.0, -r[3]),
        _ => (0.0, h - r[1]),
    };
    [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
}

fn fill(out: &mut Image, bg: [u8; 3]) {
    for p in out.px.chunks_exact_mut(4) {
        p.copy_from_slice(&[bg[0], bg[1], bg[2], 255]);
    }
}

/// `list` with each Echo effect's older copies put behind its cell, oldest first.
fn with_echoes<'a>(list: &[Placement<'a>]) -> Vec<Placement<'a>> {
    let mut out = Vec::with_capacity(list.len());
    for p in list {
        if let Some(fx) = p.layer.filter(|_| p.chain.is_none()).and_then(|l| l.fx.iter().chain(p.fx.iter()).find(|f| f.enabled && f.kind == VideoFxType::Echo)) {
            let n = (fx.p(0).round() as usize).clamp(1, 8);
            for i in (1..=n).rev() {
                let mut e = p.clone();
                e.delay += i as f64 * fx.p(1).max(0.01) as f64 * p.spb;
                e.alpha *= fx.p(2).clamp(0.0, 1.0).powi(i as i32);
                e.lens.zoom *= fx.p(3).max(0.05).powi(i as i32);
                out.push(e);
            }
        }
        out.push(p.clone());
    }
    out
}

/// The cells of `list` (with their echoes) ready to draw, in z order. Frames are fetched (and
/// JPEG-decoded) in parallel.
pub(super) fn prepare_list(list: &[Placement], t: f64, k: f32, frames: Frames) -> Vec<Prepared> {
    let _p = crate::prof::scope("video: prepare");
    let echoed = with_echoes(list);
    let list = &echoed[..];
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 12);
    if list.len() < 2 {
        return list.iter().filter_map(|p| prepare(p, t, k, frames)).collect();
    }
    let mut prepared: Vec<Option<Prepared>> = Vec::new();
    std::thread::scope(|s| {
        let hs: Vec<_> = list.chunks(list.len().div_ceil(threads).max(1)).map(|ch| s.spawn(move || ch.iter().map(|p| prepare(p, t, k, frames)).collect::<Vec<_>>())).collect();
        for h in hs {
            prepared.extend(h.join().unwrap_or_default());
        }
    });
    prepared.into_iter().flatten().collect()
}

/// Rasterise placements (in z order) on top of `out`.
fn draw(out: &mut Image, list: &[Placement], t: f64, k: f32, frames: Frames) {
    let _p = crate::prof::scope("video: draw (CPU)");
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 12);
    let prepared = prepare_list(list, t, k, frames);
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
    let (bg, list) = scene_list(snap, sc, t, out.w as f32, out.h as f32, k, frames);
    fill(out, bg);
    draw(out, &list, t, k, frames);
}

/// Draw the frame at song time `t` (seconds) into `out` (any size: the layout scales).
/// With motion blur, several moments up to `t` are averaged.
pub fn render<'a>(snap: &VideoSnap, t: f64, out: &mut Image, frames: impl Into<Frames<'a>>) {
    let frames = frames.into();
    let (n, span) = snap.blur;
    if n < 2 || span <= 0.0 {
        return render_at(snap, t, out, frames);
    }
    let mut acc = vec![0u32; out.px.len()];
    let mut tmp = Image::new(out.w, out.h);
    for i in 0..n {
        let ti = t - span * (n - 1 - i) as f64 / (n - 1) as f64;
        render_at(snap, ti.max(0.0), &mut tmp, frames);
        for (a, p) in acc.iter_mut().zip(&tmp.px) {
            *a += *p as u32;
        }
    }
    for (o, a) in out.px.iter_mut().zip(&acc) {
        *o = ((*a + n / 2) / n) as u8;
    }
}

/// What a frame is made of: one scene, a flash over one, a list of moving cells (morph and
/// land transitions), or two scenes combined (`Two`: crossfade, wipe, pushes). Both the CPU
/// and the GPU compositor draw from it, so they agree on what is shown.
pub(super) enum Plan<'a> {
    Scene(usize),
    /// The scene, whitened by the amount (1 at the cue, 0 at the end).
    Flash(usize, f32),
    Cells([u8; 3], Vec<Placement<'a>>),
    /// prev, cur, the transition and its eased progress (0..1).
    Two(usize, usize, Transition, f64),
}

/// The plan of the frame at time `t`, `w` × `h` pixels (`snap` is already `at(t)`).
pub(super) fn plan<'a>(snap: &'a VideoSnap, t: f64, w: f32, h: f32, k: f32, frames: Frames) -> Plan<'a> {
    if let Some(f) = &snap.film {
        let (clips, song, _) = f.at(t);
        if !song {
            return Plan::Cells(f.bg, on_top_of(film_placements(snap, f, clips, t, w, h, 0), t, w, h, k, frames, || plain(f.bg, w, h), || plain_later(f.bg, w, h)));
        }
    }
    let (prev, cur, tr, p, curve) = snap.transition_at(t);
    if p >= 1.0 || prev == cur && tr != Transition::Flash {
        return Plan::Scene(cur);
    }
    let fade = matches!(tr, Transition::Crossfade | Transition::Dissolve | Transition::Flash);
    // cells may overshoot their places; pictures are only shown between the two scenes
    let e = curve.apply(p, fade);
    let e01 = e.clamp(0.0, 1.0);
    match tr {
        Transition::Cut => Plan::Scene(cur),
        Transition::Flash => Plan::Flash(cur, 1.0 - e01 as f32),
        Transition::Morph | Transition::Land | Transition::Grow => {
            let e = e as f32;
            let (a, b) = (&snap.scenes[prev], &snap.scenes[cur]);
            let eb = e.clamp(0.0, 1.0);
            let bg = [0, 1, 2].map(|i| (a.bg[i] as f32 + (b.bg[i] as f32 - a.bg[i] as f32) * eb) as u8);
            let (ca, cb) = (a.cells(w, h), b.cells(w, h));
            // the same track and voice on the same layer is the same cell
            let same = |x: &Cell, y: &Cell| x.layer == y.layer && x.slot.zip(y.slot).is_some_and(|(s, t)| s.track == t.track && s.voice == t.voice);
            let (bg, mut list) = under_scene(snap, bg, t, w, h, k, frames);
            // cells only in the old scene leave (fade, or fly out), below the rest
            let dot = |r: [f32; 4]| {
                let (x, y) = ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5);
                [x, y, x, y]
            };
            for c in ca.iter().filter(|c| !cb.iter().any(|x| same(c, x))) {
                if tr == Transition::Grow && c.slot.is_some() {
                    list.extend(Placement::of(snap, &Cell { rect: lerp_rect(c.rect, dot(c.rect), e), ..*c }, 1.0, (w, h)));
                } else if tr == Transition::Land && c.slot.is_some() {
                    let rect = lerp_rect(c.rect, off_screen(c.rect, w, h), e);
                    list.extend(Placement::of(snap, &Cell { rect, ..*c }, 1.0, (w, h)));
                } else {
                    list.extend(Placement::of(snap, c, 1.0 - eb, (w, h)));
                }
            }
            for c in &cb {
                match ca.iter().find(|x| same(x, c)) {
                    Some(o) => list.extend(Placement::of(snap, &Cell { rect: lerp_rect(o.rect, c.rect, e), alpha: o.alpha + (c.alpha - o.alpha) * eb, ..*c }, 1.0, (w, h))),
                    // new cells fade in, or land from the nearest edge
                    None if tr == Transition::Grow && c.slot.is_some() => list.extend(Placement::of(snap, &Cell { rect: lerp_rect(dot(c.rect), c.rect, e), ..*c }, 1.0, (w, h))),
                    None if tr == Transition::Land && c.slot.is_some() => list.extend(Placement::of(snap, &Cell { rect: lerp_rect(off_screen(c.rect, w, h), c.rect, e), ..*c }, 1.0, (w, h))),
                    None => list.extend(Placement::of(snap, c, eb, (w, h))),
                }
            }
            Plan::Cells(bg, list)
        }
        _ => Plan::Two(prev, cur, tr, e01),
    }
}

/// For the per-pixel transitions (Zoom, Iris, Clock, Blinds, Dissolve, Glitch, Diagonal): at
/// output pixel (x, y) of a `w` × `h` frame and eased progress `e`, whether the new scene
/// shows, and which of its pixels (`pick` in post.wgsl).
pub(super) fn pick(tr: Transition, e: f32, x: i32, y: i32, w: i32, h: i32) -> (bool, i32, i32) {
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
    let (dx, dy) = (fx - cx, fy - cy);
    match tr {
        Transition::Zoom => {
            if dx.abs() < cx * e && dy.abs() < cy * e {
                let s = e.max(1e-4);
                (true, ((cx + dx / s) as i32).clamp(0, w - 1), ((cy + dy / s) as i32).clamp(0, h - 1))
            } else {
                (false, x, y)
            }
        }
        Transition::Iris => ((dx * dx + dy * dy).sqrt() < e * 0.5 * ((w * w + h * h) as f32).sqrt(), x, y),
        Transition::Clock => {
            let mut a = dx.atan2(-dy);
            if a < 0.0 {
                a += std::f32::consts::TAU;
            }
            (a / std::f32::consts::TAU < e, x, y)
        }
        Transition::Blinds => {
            let slat = (w as f32 / 10.0).max(1.0);
            (fx.rem_euclid(slat) / slat < e, x, y)
        }
        Transition::Dissolve => ((noise(x as u32, y as u32) + 1.0) * 0.5 < e, x, y),
        Transition::Glitch => {
            let step = (e * 24.0).floor() as u32;
            let band = (y / 10) as u32;
            let amp = (std::f32::consts::PI * e).sin() * 0.12 * w as f32;
            let off = noise(band, step) * amp;
            let sx = ((fx + off) as i32).clamp(0, w - 1);
            // most bands switch half way; a few jump early or late
            let early = noise(band, step.wrapping_add(97)) * 0.15;
            (e >= 0.5 + early, sx, y)
        }
        _ => ((fx / w as f32 + fy / h as f32) * 0.5 < e, x, y),
    }
}

/// A scene on its own: its background and placements, on top of the film clips under it.
pub(super) fn scene_list<'a>(snap: &'a VideoSnap, sc: usize, t: f64, w: f32, h: f32, k: f32, frames: Frames) -> ([u8; 3], Vec<Placement<'a>>) {
    let (bg, mut list) = under_scene(snap, snap.scenes[sc].bg, t, w, h, k, frames);
    scene_placements(snap, &snap.scenes[sc], w, h, 1.0, &mut list);
    (bg, list)
}

/// What is under the song's picture: with film clips there, its background is see-through.
fn under_scene<'a>(snap: &'a VideoSnap, bg: [u8; 3], t: f64, w: f32, h: f32, k: f32, frames: Frames) -> ([u8; 3], Vec<Placement<'a>>) {
    let Some(f) = &snap.film else { return (bg, Vec::new()) };
    let (under, _, _) = f.at(t);
    if under.is_empty() { (bg, Vec::new()) } else { (f.bg, on_top_of(film_placements(snap, f, under, t, w, h, 0), t, w, h, k, frames, || plain(f.bg, w, h), || plain_later(f.bg, w, h))) }
}

fn plain_later(bg: [u8; 3], w: f32, h: f32) -> Later {
    Later { w: w as u32, h: h as u32, how: How::Cells(Some(bg), Vec::new()), cut: None }
}

fn plain(bg: [u8; 3], w: f32, h: f32) -> Image {
    let mut i = Image::new(w as u32, h as u32);
    fill(&mut i, bg);
    i
}

/// `list` with its adjustment layers given what is under them: up to the last one, everything
/// becomes one picture. `base` is what is under the list (`card_base` for the card).
#[allow(clippy::too_many_arguments)]
fn on_top_of<'a>(mut list: Vec<Placement<'a>>, t: f64, w: f32, h: f32, k: f32, frames: Frames, base: impl FnOnce() -> Image, card_base: impl FnOnce() -> Later) -> Vec<Placement<'a>> {
    let Some(last) = list.iter().rposition(|p| matches!(p.pix, Pix::Below)) else { return list };
    let snap = list[last].snap;
    if frames.card {
        let rest = list.split_off(last + 1);
        let mut top = list.pop();
        let mut img = Arc::new(card_base());
        let mut run: Vec<Placement> = Vec::new();
        let onto = |img: &Arc<Later>, run: &mut Vec<Placement>| {
            if run.is_empty() {
                return img.clone();
            }
            let mut cells: Vec<Prepared> = prepare_one(&Placement::made(snap, Pix::Later(img.clone()), [0.0, 0.0, w, h], (w, h)), 0.0, k, frames).into_iter().collect();
            cells.extend(prepare_list(run, t, k, frames));
            run.clear();
            Arc::new(Later { w: w as u32, h: h as u32, how: How::Cells(Some([0; 3]), cells), cut: None })
        };
        for mut p in list {
            if matches!(p.pix, Pix::Below) {
                img = onto(&img, &mut run);
                p.pix = Pix::Later(img.clone());
            }
            run.push(p);
        }
        img = onto(&img, &mut run);
        if let Some(p) = &mut top {
            p.pix = Pix::Later(img.clone());
        }
        let mut out = vec![Placement::made(snap, Pix::Later(img), [0.0, 0.0, w, h], (w, h))];
        out.extend(top);
        out.extend(rest);
        return out;
    }
    let mut img = base();
    let rest = list.split_off(last + 1);
    let mut top = list.pop();
    let mut run: Vec<Placement> = Vec::new();
    for mut p in list {
        if matches!(p.pix, Pix::Below) {
            draw(&mut img, &run, t, k, frames);
            run.clear();
            p.pix = Pix::Still(Arc::new(img.clone()));
        }
        run.push(p);
    }
    draw(&mut img, &run, t, k, frames);
    let img = Arc::new(img);
    if let Some(p) = &mut top {
        p.pix = Pix::Still(img.clone());
    }
    let mut out = vec![Placement::still(snap, img, [0.0, 0.0, w, h], (w, h))];
    out.extend(top);
    out.extend(rest);
    out
}

fn film_placements<'a>(snap: &'a VideoSnap, film: &'a FilmSnap, items: Vec<&'a FilmItem>, t: f64, w: f32, h: f32, depth: u8) -> Vec<Placement<'a>> {
    let beat = snap.tempo.beat(t);
    items
        .into_iter()
        .filter_map(|i| {
            let (layer, voice, delay, pix) = match &i.pic {
                Pic::Song => return None,
                Pic::Space(l, s) => (l, 0, 0.0, Pix::Space(s)),
                Pic::Own(l) => (l, 0, 0.0, Pix::File),
                Pic::Text(l, x) => (l, 0, 0.0, Pix::Text(x)),
                Pic::Comp(l, f, by) => (l, 0, 0.0, Pix::Comp(f, *by)),
                Pic::Adjust(l) => (l, 0, 0.0, Pix::Below),
                Pic::Notes { track, voice, delay } => (snap.layer(*track)?, *voice, delay * snap.spb, Pix::File),
            };
            let (rect, alpha, lens, rotate) = i.motion.place(t, beat, w, h);
            let lens = Lens { flip_h: i.flip.0, flip_v: i.flip.1, ..lens };
            Some(Placement { alpha: alpha * i.faded(t), voice, delay, lens, roam: Roam { rotate, ..i.roam }, fit: Some(i.fit), fx: i.effects(t, beat), pix, item: Some(i), film: Some(film), depth, ..Placement::new(snap, Some(layer), rect, (w, h)) })
        })
        .collect()
}

/// What a track's layer shows at `t` by itself, `w` × `h`, for a screen in a 3D scene; and how
/// lit it is. After its note it holds the last frame while the light goes down, before its
/// first one it waits, dark, on that one's first frame.
pub(super) fn cell_image(snap: &VideoSnap, layer: &Layer, voice: u32, t: f64, (w, h): (u32, u32), frames: Frames) -> Option<(Arc<Image>, Option<Arc<Later>>, f32)> {
    let left = |end: f64| (1.0 - (t - end).max(0.0) as f32 / 0.3).clamp(0.0, 1.0);
    let (t, lit) = match layer.active_voice(t, voice) {
        Some((e, _)) => (t, left(e.end)),
        None => {
            let mine = |e: &&Event| voice == 0 || e.voice == voice;
            let n = layer.events.partition_point(|e| e.start <= t);
            match layer.events[..n].iter().rev().find(mine) {
                Some(e) => ((e.end - 0.002).max(e.start), left(e.end)),
                None => (layer.events.iter().find(mine)?.start, 0.0),
            }
        }
    };
    let p = Placement { voice, ..Placement::new(snap, Some(layer), [0.0, 0.0, w as f32, h as f32], (w as f32, h as f32)) };
    let k = h as f32 / snap.height.max(1) as f32;
    // (the screens of a scene are drawn side by side already: no threads for each)
    let list: Vec<Prepared> = with_echoes(&[p]).iter().filter_map(|p| prepare(p, t, k, frames)).collect();
    if frames.card {
        return Some((hollow(w, h), Some(Arc::new(Later { w, h, how: How::Cells(Some([0; 3]), list), cut: None })), lit));
    }
    let mut out = Image::new(w, h);
    fill(&mut out, [0; 3]);
    for p in &list {
        raster(p, &mut out.px, 0, w as i32);
    }
    Some((Arc::new(out), None, lit))
}

/// The film clips over the song's picture, drawn last (its transitions don't move them).
pub(super) fn over_scene<'a>(snap: &'a VideoSnap, t: f64, w: f32, h: f32, k: f32, frames: Frames) -> Vec<Placement<'a>> {
    match &snap.film {
        Some(f) => match f.at(t) {
            (_, true, over) => on_top_of(film_placements(snap, f, over, t, w, h, 0), t, w, h, k, frames, || {
                let mut img = Image::new(w as u32, h as u32);
                draw_plan(snap, t, &mut img, k, frames);
                img
            }, || Later { w: w as u32, h: h as u32, how: How::Frame(ready_plan(snap, t, w, h, k, frames)), cut: None }),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

fn render_at(snap: &VideoSnap, t: f64, out: &mut Image, frames: Frames) {
    let snap = &*snap.at(t);
    let k = out.h as f32 / snap.height.max(1) as f32;
    let (w, h) = (out.w as f32, out.h as f32);
    draw_plan(snap, t, out, k, frames);
    let over = over_scene(snap, t, w, h, k, frames);
    if !over.is_empty() {
        draw(out, &over, t, k, frames);
    }
}

fn draw_plan(snap: &VideoSnap, t: f64, out: &mut Image, k: f32, frames: Frames) {
    let (w, h) = (out.w as f32, out.h as f32);
    match plan(snap, t, w, h, k, frames) {
        Plan::Scene(sc) => render_scene(snap, sc, t, out, k, frames),
        Plan::Flash(sc, a) => {
            render_scene(snap, sc, t, out, k, frames);
            for px in out.px.chunks_exact_mut(4) {
                for c in px.iter_mut().take(3) {
                    *c = (*c as f32 + (255.0 - *c as f32) * a) as u8;
                }
            }
        }
        Plan::Cells(bg, list) => {
            fill(out, bg);
            draw(out, &list, t, k, frames);
        }
        Plan::Two(prev, cur, tr, e) => {
            let mut a = Image::new(out.w, out.h);
            render_scene(snap, prev, t, &mut a, k, frames);
            render_scene(snap, cur, t, out, k, frames);
            let (ow, oh) = (out.w as usize, out.h as usize);
            match tr {
                Transition::Crossfade => {
                    let e = e as f32;
                    for (o, s) in out.px.iter_mut().zip(a.px.iter()) {
                        *o = (*s as f32 + (*o as f32 - *s as f32) * e) as u8;
                    }
                }
                Transition::Wipe => {
                    let edge = (e as f32 * ow as f32) as usize;
                    for y in 0..oh {
                        let r = y * ow * 4;
                        out.px[r + edge * 4..r + ow * 4].copy_from_slice(&a.px[r + edge * 4..r + ow * 4]);
                    }
                }
                Transition::PushLeft => {
                    // old scene slides out to the left, new one comes in from the right
                    let sh = (e as f32 * ow as f32) as usize;
                    let b = std::mem::replace(&mut out.px, a.px);
                    for y in 0..oh {
                        let r = y * ow * 4;
                        out.px.copy_within(r + sh * 4..r + ow * 4, r);
                        out.px[r + (ow - sh) * 4..r + ow * 4].copy_from_slice(&b[r..r + sh * 4]);
                    }
                }
                Transition::PushUp => {
                    let sh = (e as f32 * oh as f32) as usize;
                    let b = std::mem::replace(&mut out.px, a.px);
                    let row = ow * 4;
                    out.px.copy_within(sh * row.., 0);
                    out.px[(oh - sh) * row..].copy_from_slice(&b[..sh * row]);
                }
                _ => {
                    let (w, h) = (ow as i32, oh as i32);
                    let new = out.px.clone();
                    for y in 0..h {
                        for x in 0..w {
                            let (cur, sx, sy) = pick(tr, e as f32, x, y, w, h);
                            let src = if cur { &new } else { &a.px };
                            let (i, j) = (((y * w + x) * 4) as usize, ((sy * w + sx) * 4) as usize);
                            out.px[i..i + 4].copy_from_slice(&src[j..j + 4]);
                        }
                    }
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

    use crate::video::model::{Grid, NoteEnd, Slot, SubScene};
    use crate::video::snap::{assign_voices, Event};
    use std::path::PathBuf;

    fn ev(start: f64, end: f64, key: u8) -> Event {
        Event { start, end, index: 0, steps: [0, 0], key, vel: 100, source: 0, src_start: 0.0, rate: 1.0, src_lo: 0.0, src_hi: 1.0, flip: (false, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Default::default() }
    }

    /// A layer showing the file `name` (a solid colour in the tests) during `events`.
    fn layer(track: u64, name: &str, mut events: Vec<Event>, end: NoteEnd) -> Layer {
        let voices = assign_voices(&mut events);
        Layer { track, fit: Fit::Stretch, end, fx: vec![], sources: vec![PathBuf::from(name)], events: Arc::new(events), voices: Arc::new(voices), hold_gap: 0.0 }
    }

    fn snap(scene: Scene, layers: Vec<Layer>) -> VideoSnap {
        VideoSnap { width: 120, height: 120, fps: 30, scenes: vec![scene], cues: vec![], layers, end_secs: 10.0, spb: 0.5, tempo: Arc::new(crate::daw::tempo::Tempo::new(120.0, 4, &Default::default())), auto: None, blur: (0, 0.0), film: None, sound: None }
    }

    fn colours() -> impl Fn(&Path) -> Option<Arc<Source>> + Sync {
        let red = Source::still(8, 8, [255, 0, 0]);
        let green = Source::still(8, 8, [0, 255, 0]);
        let blue = Source::still(8, 8, [0, 0, 255]);
        move |p: &Path| match p.to_str()? {
            "red" => Some(red.clone()),
            "green" => Some(green.clone()),
            "blue" => Some(blue.clone()),
            _ => None,
        }
    }

    fn px(img: &Image, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * img.w + x) * 4) as usize;
        [img.px[i], img.px[i + 1], img.px[i + 2]]
    }

    fn near(a: [u8; 3], b: [u8; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 3)
    }

    fn sub(id: u64, cols: u32, rows: u32, slots: Vec<Slot>, area: [f32; 4]) -> SubScene {
        SubScene { id, name: "L".into(), grid: Grid { cols, rows, gap: 0.0, gap_each: true, sub: 1, slots }, area, opacity: 1.0, visible: true, bg: None }
    }

    /// A full-frame video behind a 3×3 with a 4×4 on top: each layer covers the ones below
    /// only where it has cells, and a half-transparent layer mixes with what is under it.
    #[test]
    fn sub_scene_layers_stack() {
        let on = vec![ev(0.0, 10.0, 60)];
        let layers = vec![layer(1, "red", on.clone(), NoteEnd::Hold), layer(2, "green", on.clone(), NoteEnd::Hold), layer(3, "blue", on, NoteEnd::Hold)];
        let mut sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        // 3x3: green in the centre cell (40..80)
        sc.layers.push(sub(2, 3, 3, vec![Slot::new(2, 1, 1, 1, 1)], [0.0, 0.0, 1.0, 1.0]));
        // 4x4: blue in the top-left cell (0..30)
        sc.layers.push(sub(3, 4, 4, vec![Slot::new(3, 0, 0, 1, 1)], [0.0, 0.0, 1.0, 1.0]));
        let s = snap(sc.clone(), layers.clone());
        let mut out = Image::new(120, 120);
        render(&s, 1.0, &mut out, &colours());
        assert!(near(px(&out, 100, 100), [255, 0, 0]), "base shows through empty cells");
        assert!(near(px(&out, 60, 60), [0, 255, 0]), "3x3 centre");
        assert!(near(px(&out, 15, 15), [0, 0, 255]), "4x4 corner");
        // the 4x4 cell (30..60) overlaps the green one: blue over green at (45, 45)? no
        // slot there in the 4x4, so green stays
        assert!(near(px(&out, 45, 45), [0, 255, 0]));
        // half-transparent top layer, limited to the right half
        sc.layers[1].opacity = 0.5;
        sc.layers[1].area = [0.5, 0.0, 1.0, 1.0];
        let mut out = Image::new(120, 120);
        render(&snap(sc.clone(), layers.clone()), 1.0, &mut out, &colours());
        // its top-left cell is now 60..75 × 0..30, half blue over red
        let p = px(&out, 67, 10);
        assert!((p[0] as i32 - 128).abs() < 8 && (p[2] as i32 - 128).abs() < 8, "{p:?}");
        assert!(near(px(&out, 15, 15), [255, 0, 0]), "the left half is the base again");
        // a hidden layer draws nothing; a filled one covers its area
        sc.layers[1].visible = false;
        sc.layers[0].bg = Some([255, 255, 255]);
        sc.layers[0].area = [0.0, 0.5, 1.0, 1.0];
        let mut out = Image::new(120, 120);
        render(&snap(sc, layers), 1.0, &mut out, &colours());
        assert!(near(px(&out, 67, 10), [255, 0, 0]));
        assert!(near(px(&out, 5, 115), [255, 255, 255]), "fill");
    }

    /// A soft note is mixed with what is under it, once, also when an effect needs its whole
    /// picture first, and a trail shows the envelope as it was.
    #[test]
    fn shaded_notes_let_the_background_through() {
        use crate::video::snap::{NoteEnv, Shade};
        let mut e = ev(0.0, 10.0, 60);
        e.shade = Shade { level: 0.5, env: None };
        let lib = VideoFx::new(VideoFxType::every().find(|k| matches!(k, VideoFxType::Lib(_)) && k.name() == "Invert").unwrap());
        let mut slot = Slot::new(1, 0, 0, 1, 1);
        let draw = |e: &Event, fx: Vec<VideoFx>, slot: Slot, t: f64| {
            let mut l = layer(1, "red", vec![e.clone()], NoteEnd::Hide);
            l.fx = fx;
            let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![slot] }, bg: [0; 3], layers: vec![] };
            let mut out = Image::new(40, 40);
            render(&snap(sc, vec![l]), t, &mut out, &colours());
            px(&out, 20, 20)
        };
        assert!(near(draw(&e, vec![], slot, 1.0), [128, 0, 0]));
        let twice = vec![lib.clone(), lib];
        assert!(near(draw(&e, twice, slot, 1.0), [128, 0, 0]), "through whole pictures");
        // an attack of four seconds, seen a second late
        e.shade = Shade { level: 1.0, env: Some(NoteEnv { attack: 4.0, hold: 0.0, decay: 0.0, sustain: 1.0, release: Some(1.0), from: 0.0 }) };
        assert!(near(draw(&e, vec![], slot, 2.0), [128, 0, 0]));
        slot.delay = 2.0;
        assert!(near(draw(&e, vec![], slot, 3.0), [128, 0, 0]));
        assert!(near(draw(&e, vec![], Slot::new(1, 0, 0, 1, 1), 10.5), [128, 0, 0]), "the release");
    }

    /// Voice cells split a chord; a trail cell shows the track late.
    #[test]
    fn voices_and_trails() {
        // a chord of two notes from 0 to 1 s, then one note from 2 to 3 s (Hide after notes)
        let l = layer(1, "red", vec![ev(0.0, 1.0, 60), ev(0.0, 1.0, 64), ev(2.0, 3.0, 67)], NoteEnd::Hide);
        assert_eq!(l.events.iter().map(|e| e.voice).collect::<Vec<_>>(), vec![1, 2, 1]);
        let mut v2 = Slot::new(1, 1, 0, 1, 1);
        v2.voice = 2;
        let mut trail = Slot::new(1, 2, 0, 1, 1);
        trail.delay = 2.0; // two beats = one second at spb 0.5
        let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 3, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot { voice: 1, ..Slot::new(1, 0, 0, 1, 1) }, v2, trail] }, bg: [0; 3], layers: vec![] };
        let s = snap(sc, vec![l]);
        let at = |t: f64| {
            let mut out = Image::new(120, 120);
            render(&s, t, &mut out, &colours());
            [px(&out, 20, 60), px(&out, 60, 60), px(&out, 100, 60)].map(|p| p[0] > 128)
        };
        assert_eq!(at(0.5), [true, true, false], "the chord fills voices 1 and 2; the trail is still waiting");
        assert_eq!(at(1.5), [false, false, true], "the trail replays the chord a second late");
        assert_eq!(at(2.5), [true, false, false], "voice 2 has no note now");
    }

    /// Rhythm looks step along: by note, by pitch change, by same-pitch repeat; and a
    /// ping-pong plays every other note backwards.
    #[test]
    fn rhythm_steps() {
        let mut f = VideoFx::new(VideoFxType::Rhythm);
        let mut e = ev(0.0, 1.0, 60);
        e.index = 3;
        e.steps = [1, 2];
        assert_eq!(rhythm_step(&f, &e, 2), 1);
        assert_eq!(rhythm_step(&f, &e, 4), 3);
        f.params[1] = 1.0;
        assert_eq!(rhythm_step(&f, &e, 4), 1);
        f.params[1] = 2.0;
        f.params[4] = 1.0;
        assert_eq!(rhythm_step(&f, &e, 4), 3, "repeats, from step 1");
        // on the picture: red | blue halves, flipped on the second note only
        let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        let mut evs = vec![ev(0.0, 1.0, 60), ev(1.0, 2.0, 62)];
        evs[1].index = 1;
        let mut l = layer(1, "halves", evs, NoteEnd::Hold);
        l.fx = vec![VideoFx::new(VideoFxType::Rhythm)];
        let s = snap(sc, vec![l]);
        let src = halves();
        let draw = |t: f64| {
            let mut out = Image::new(120, 120);
            let src = src.clone();
            render(&s, t, &mut out, &move |_: &Path| Some(src.clone()));
            px(&out, 10, 60)
        };
        assert!(draw(0.5)[0] > 200, "first note: as it is");
        assert!(draw(1.5)[2] > 200, "second note: flipped");
    }

    #[test]
    fn smart_hold_bridges_short_rests_only() {
        let mut l = layer(1, "red", vec![ev(0.0, 1.0, 60), ev(1.2, 2.0, 60), ev(6.0, 7.0, 60)], NoteEnd::Smart);
        l.hold_gap = 0.5;
        assert_eq!(l.active(1.1).map(|(e, at)| (e.start, at)), Some((0.0, 1.0)), "short rest: frozen");
        assert!(l.active(3.0).is_none(), "long rest: blank");
        assert!(l.active(8.0).is_none(), "after the last note: blank");
        // every rest short (unlimited hold): still blank after the last note
        let mut l2 = layer(1, "red", vec![ev(0.0, 1.0, 60), ev(1.2, 2.0, 60)], NoteEnd::Smart);
        l2.hold_gap = f64::INFINITY;
        assert!(l2.active(1.1).is_some(), "the short rest is held");
        assert!(l2.active(5.0).is_none(), "nothing after the last note");
        l2.end = NoteEnd::SmartPlay;
        assert!(l2.active(5.0).is_none());
        l.end = NoteEnd::SmartPlay;
        assert_eq!(l.active(1.1).map(|(_, at)| at), Some(1.1));
        // a short note inside a long one: once it ends, the long note shows (playing)
        let l = layer(1, "red", vec![ev(0.0, 4.0, 48), ev(1.0, 1.5, 60)], NoteEnd::Hide);
        assert_eq!(l.active(2.0).map(|(e, at)| (e.key, at)), Some((48, 2.0)));
        assert!(l.active(4.5).is_none());
    }

    #[test]
    fn hit_curves() {
        // punch: full at the hit, settled after `time`
        assert!((hit_zoom(0, 0.4, 0.1, 0.0, 1.0) - 1.4).abs() < 1e-6);
        assert!((hit_zoom(0, 0.4, 0.1, 0.2, 1.0) - 1.0).abs() < 1e-6);
        // punch + drift: settles part way, then creeps in to the note's end
        let mid = hit_zoom(1, 0.4, 0.1, 0.1, 1.0);
        let end = hit_zoom(1, 0.4, 0.1, 1.0, 1.0);
        assert!((mid - 1.1).abs() < 1e-5 && end > mid, "{mid} {end}");
        // swell: peaks mid-note
        assert!(hit_zoom(2, 0.2, 0.1, 0.5, 1.0) > hit_zoom(2, 0.2, 0.1, 0.1, 1.0));
        assert!((hit_zoom(2, 0.2, 0.1, 1.0, 1.0) - 1.0).abs() < 1e-5);
    }

    /// Left half red, right half blue.
    fn halves() -> Arc<Source> {
        let mut img = Image::new(8, 8);
        for (i, px) in img.px.chunks_exact_mut(4).enumerate() {
            let c = if i % 8 < 4 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            px.copy_from_slice(&c);
        }
        Source::image(img, PathBuf::new())
    }

    fn one_cell(slot: Slot) -> (VideoSnap, Arc<Source>) {
        let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![slot] }, bg: [0; 3], layers: vec![] };
        (snap(sc, vec![layer(1, "halves", vec![ev(0.0, 10.0, 60)], NoteEnd::Hold)]), halves())
    }

    fn draw_one(slot: Slot) -> Image {
        let (s, src) = one_cell(slot);
        let mut out = Image::new(120, 120);
        render(&s, 1.0, &mut out, &move |_: &Path| Some(src.clone()));
        out
    }

    /// Lens: zoom, move and mirror the picture inside the cell. Roam: crop the source,
    /// move / scale / turn the cell itself.
    #[test]
    fn lens_and_roam() {
        let red = |p: [u8; 3]| p[0] > 200 && p[2] < 50;
        let blue = |p: [u8; 3]| p[2] > 200 && p[0] < 50;
        let base = draw_one(Slot::new(1, 0, 0, 1, 1));
        assert!(red(px(&base, 10, 60)) && blue(px(&base, 110, 60)));
        // mirrored
        let mut s = Slot::new(1, 0, 0, 1, 1);
        s.lens.flip_h = true;
        let o = draw_one(s);
        assert!(blue(px(&o, 10, 60)) && red(px(&o, 110, 60)), "flip");
        // zoomed 2x and moved a quarter cell right: the red half now fills the cell's
        // middle, and the left edge is beyond the picture (black)
        s = Slot::new(1, 0, 0, 1, 1);
        s.lens.zoom = 2.0;
        s.lens.x = 0.25;
        let o = draw_one(s);
        assert!(red(px(&o, 60, 60)), "{:?}", px(&o, 60, 60));
        // crop the right half away: only red, stretched over the cell
        s = Slot::new(1, 0, 0, 1, 1);
        s.roam.crop = [0.0, 0.0, 0.5, 0.0];
        let o = draw_one(s);
        assert!(red(px(&o, 10, 60)) && red(px(&o, 110, 60)), "crop");
        // half size, moved to the top-left quarter
        s = Slot::new(1, 0, 0, 1, 1);
        s.roam.scale = 0.5;
        s.roam.x = -0.25;
        s.roam.y = -0.25;
        let o = draw_one(s);
        assert!(red(px(&o, 10, 10)) && blue(px(&o, 50, 10)), "moved");
        assert_eq!(px(&o, 100, 100), [0, 0, 0], "outside the moved cell");
        // turned 90°: the cell's left half (red) is now on top
        s = Slot::new(1, 0, 0, 1, 1);
        s.roam.rotate = 90.0;
        s.roam.scale = 0.5;
        let o = draw_one(s);
        assert!(red(px(&o, 60, 40)) && blue(px(&o, 60, 80)), "{:?} {:?}", px(&o, 60, 40), px(&o, 60, 80));
        assert_eq!(px(&o, 20, 60), [0, 0, 0], "outside the turned cell");
    }

    /// Motion blur averages moments within the shutter: a cell that appears half way
    /// through the span shows at half strength.
    #[test]
    fn motion_blur_averages() {
        let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        let mut s = snap(sc, vec![layer(1, "red", vec![ev(1.0, 10.0, 60)], NoteEnd::Hide)]);
        s.blur = (4, 0.3);
        let mut out = Image::new(120, 120);
        // samples at 0.85, 0.95, 1.05, 1.15: the note starts at 1.0 -> half are red
        render(&s, 1.15, &mut out, &colours());
        let r = px(&out, 60, 60)[0];
        assert!((r as i32 - 128).abs() < 6, "{r}");
        s.blur = (0, 0.3);
        render(&s, 1.15, &mut out, &colours());
        assert_eq!(px(&out, 60, 60)[0], 255);
    }

    /// The TV effect changes the picture (noise / bleed) but keeps it recognisable.
    #[test]
    fn tv_effect() {
        let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        let mut l = layer(1, "halves", vec![ev(0.0, 10.0, 60)], NoteEnd::Hold);
        l.fx.push(crate::video::fx::VideoFx::new(VideoFxType::Tv));
        let s = snap(sc, vec![l]);
        let src = halves();
        let mut out = Image::new(120, 120);
        render(&s, 1.0, &mut out, &move |_: &Path| Some(src.clone()));
        let (a, b) = (px(&out, 20, 60), px(&out, 100, 60));
        assert!(a[0] > a[2] && b[2] > b[0], "{a:?} {b:?}");
        // the corners are darker than the middle (vignette)
        assert!(px(&out, 2, 2)[0] < px(&out, 30, 60)[0]);
    }

    fn with_fx(fx: &[(VideoFxType, &[(usize, f32)])], t: f64) -> Image {
        let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        let mut l = layer(1, "halves", vec![ev(0.0, 10.0, 60)], NoteEnd::Hold);
        for (kind, set) in fx {
            let mut f = crate::video::fx::VideoFx::new(*kind);
            for (i, v) in set.iter() {
                f.params[*i] = *v;
            }
            l.fx.push(f);
        }
        let s = snap(sc, vec![l]);
        let src = halves();
        let mut out = Image::new(120, 120);
        render(&s, t, &mut out, &move |_: &Path| Some(src.clone()));
        out
    }

    #[test]
    fn grade_outline_shadow() {
        // darker exposure, lifted blacks
        let g = with_fx(&[(VideoFxType::Grade, &[(0, -2.0)])], 1.0);
        let r = px(&g, 20, 60)[0];
        assert!(r > 30 && r < 110, "{r}");
        let g = with_fx(&[(VideoFxType::Grade, &[(6, 0.4)])], 1.0);
        assert!(px(&g, 20, 60)[1] > 60, "{:?}", px(&g, 20, 60));
        // a half-size picture: a white line around it, black further out
        let half = (VideoFxType::Transform, &[(0usize, 0.5f32)][..]);
        let o = with_fx(&[half, (VideoFxType::Outline, &[(0, 6.0), (4, 0.0)])], 1.0);
        assert!(near(px(&o, 27, 60), [255, 255, 255]), "{:?}", px(&o, 27, 60));
        assert!(near(px(&o, 10, 60), [0, 0, 0]));
        assert!(near(px(&o, 40, 60), [255, 0, 0]), "the picture stays on top");
        // a white shadow down and to the right
        let sh = with_fx(&[half, (VideoFxType::Shadow, &[(0, 12.0), (1, 45.0), (2, 0.0), (3, 1.0), (4, 1.0)])], 1.0);
        assert!(px(&sh, 94, 94)[1] > 200, "{:?}", px(&sh, 94, 94));
        assert!(near(px(&sh, 26, 26), [0, 0, 0]), "no shadow up-left");
    }

    #[test]
    fn swirl_and_wave() {
        let plain = with_fx(&[], 1.0);
        let blue = |p: [u8; 3]| p[2] > 150 && p[0] < 100;
        assert!(!blue(px(&plain, 59, 40)) && !blue(px(&plain, 59, 80)));
        // its own wobble at its peak: one side of the middle turns into the other colour
        let sw = with_fx(&[(VideoFxType::Swirl, &[(0, 1.0), (1, 1.0), (3, 0.25)])], 1.0);
        assert!(blue(px(&sw, 59, 40)) != blue(px(&sw, 59, 80)), "{:?} {:?}", px(&sw, 59, 40), px(&sw, 59, 80));
        assert!(!blue(px(&sw, 5, 5)), "outside the radius nothing moves");
        // following the sampler without a vibrato: no change
        let still = with_fx(&[(VideoFxType::Swirl, &[(1, 1.0)])], 1.0);
        assert_eq!(still.px, plain.px);
        // ripple sideways: right on one row, left on another
        let wv = with_fx(&[(VideoFxType::Wave, &[(0, 1.0), (1, 0.3), (2, 1.0), (3, 0.0)])], 1.0);
        assert!(blue(px(&wv, 50, 28)), "{:?}", px(&wv, 50, 28));
        assert!(!blue(px(&wv, 70, 88)), "{:?}", px(&wv, 70, 88));
    }

    /// A grey cell over red, half of it (top) at full strength, in each mode.
    #[test]
    fn blend_modes() {
        use crate::video::fx::BlendMode;
        let on = vec![ev(0.0, 10.0, 60)];
        let grey = Source::still(8, 8, [128, 128, 128]);
        let red = Source::still(8, 8, [200, 40, 0]);
        let frames = move |p: &Path| match p.to_str()? {
            "grey" => Some(grey.clone()),
            "red" => Some(red.clone()),
            _ => None,
        };
        let at = |mode: BlendMode, opacity: f32| {
            let mut top = layer(2, "grey", on.clone(), NoteEnd::Hold);
            let mut f = crate::video::fx::VideoFx::new(VideoFxType::Blend);
            f.params = vec![mode as u8 as f32];
            top.fx.push(f);
            let mut o = crate::video::fx::VideoFx::new(VideoFxType::Opacity);
            o.params = vec![opacity];
            top.fx.push(o);
            let mut sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
            sc.layers.push(sub(5, 1, 1, vec![Slot::new(2, 0, 0, 1, 1)], [0.0, 0.0, 1.0, 1.0]));
            let s = snap(sc, vec![layer(1, "red", on.clone(), NoteEnd::Hold), top]);
            let mut out = Image::new(40, 40);
            render(&s, 1.0, &mut out, &frames);
            px(&out, 20, 20)
        };
        let g = 128.0 / 255.0;
        let expect = |f: &dyn Fn(f32, f32) -> f32| [200.0, 40.0, 0.0].map(|d: f32| (f(d / 255.0, g).clamp(0.0, 1.0) * 255.0).round() as u8);
        assert!(near(at(BlendMode::Normal, 1.0), [128, 128, 128]));
        assert!(near(at(BlendMode::Add, 1.0), expect(&|d, s| d + s)));
        assert!(near(at(BlendMode::Screen, 1.0), expect(&|d, s| 1.0 - (1.0 - d) * (1.0 - s))));
        assert!(near(at(BlendMode::Multiply, 1.0), expect(&|d, s| d * s)));
        assert!(near(at(BlendMode::Subtract, 1.0), expect(&|d, s| d - s)));
        assert!(near(at(BlendMode::Lighten, 1.0), expect(&|d, s| d.max(s))));
        assert!(near(at(BlendMode::Darken, 1.0), expect(&|d, s| d.min(s))));
        // half strength is half way from the red to the full-strength result (in the modes
        // that don't clip)
        for m in [BlendMode::Normal, BlendMode::Screen, BlendMode::Multiply] {
            let (full, half) = (at(m, 1.0), at(m, 0.5));
            let want = [0, 1, 2].map(|k| ((full[k] as f32 + [200.0, 40.0, 0.0][k]) / 2.0) as u8);
            assert!(near(half, want), "{m:?}: {half:?} vs {want:?}");
        }
        // Add at half strength adds half the grey
        assert!(near(at(BlendMode::Add, 0.5), expect(&|d, s| d + s * 0.5)));
    }

    /// Blur, sharpen, glow, RGB split, vignette, grain and kaleidoscope on the red / blue halves.
    /// The warps, blurs and looks added for visuals: each does what it says on the red / blue
    /// halves.
    #[test]
    fn warp_and_style_effects() {
        use VideoFxType as F;
        let plain = with_fx(&[], 1.0);
        let red = |p: [u8; 3]| p[0] > 200 && p[2] < 50;
        let blue = |p: [u8; 3]| p[2] > 200 && p[0] < 50;
        // two mirrored tiles across: red | blue | blue | red
        let o = with_fx(&[(F::Tile, &[(0, 2.0), (1, 1.0), (2, 1.0)])], 1.0);
        assert!(red(px(&o, 10, 60)) && blue(px(&o, 50, 60)) && blue(px(&o, 70, 60)) && red(px(&o, 110, 60)), "{:?} {:?}", px(&o, 50, 60), px(&o, 110, 60));
        // a bulge leaves what is outside it alone and moves what is inside
        let o = with_fx(&[(F::Bulge, &[(0, 1.0), (1, 0.5), (2, 0.3)])], 1.0);
        assert_eq!(px(&o, 115, 5), px(&plain, 115, 5));
        assert_ne!(o.px, plain.px);
        for f in [F::Ripple, F::Polar, F::Glitch] {
            assert_ne!(with_fx(&[(f, &[(0, 1.0)])], 1.0).px, plain.px, "{f:?} changes the picture");
        }
        // zoom blur towards a point on the red side drags red into the blue
        let o = with_fx(&[(F::ZoomBlur, &[(0, 1.0), (1, 0.2)])], 1.0);
        assert!(px(&o, 70, 60)[0] > 60, "{:?}", px(&o, 70, 60));
        assert!(red(px(&o, 10, 60)));
        // motion blur sideways mixes the halves near the edge only
        let o = with_fx(&[(F::MotionBlur, &[(0, 40.0), (1, 0.0)])], 1.0);
        let m = px(&o, 62, 60);
        assert!(m[0] > 40 && m[2] > 40, "{m:?}");
        assert!(blue(px(&o, 110, 60)));
        // lines only: black away from the edge, a light line on it (the 8-pixel test picture
        // is scaled up, so its edge is soft: a wide kernel finds it)
        let o = with_fx(&[(F::Edges, &[(0, 1.0), (1, 2.0), (2, 8.0)])], 1.0);
        assert!(px(&o, 20, 60).iter().all(|c| *c < 10) && px(&o, 60, 60)[1] > 60, "{:?}", px(&o, 60, 60));
        // a grey gradient map turns colour into its brightness
        let o = with_fx(&[(F::GradientMap, &[(1, 0.0), (3, 1.0), (4, 0.0)])], 1.0);
        let g = px(&o, 20, 60);
        assert!(g[0] == g[1] && g[1] == g[2] && g[0] > 40 && g[0] < 70, "{g:?}");
        // halftone: paper and ink
        let o = with_fx(&[(F::Halftone, &[(0, 12.0)])], 1.0);
        let left: Vec<[u8; 3]> = (0..50).flat_map(|x| (0..120).map(move |y| (x, y))).map(|(x, y)| px(&o, x, y)).collect();
        assert!(left.iter().any(|p| p[0] > 230) && left.iter().any(|p| p[0] < 25));
        // a pattern replacing the picture: only colours between its two
        let o = with_fx(&[(F::Pattern, &[(0, 3.0), (3, 0.0), (4, 120.0), (5, 1.0)])], 1.0);
        let all: Vec<[u8; 3]> = (0..120).flat_map(|x| (0..120).map(move |y| (x, y))).map(|(x, y)| px(&o, x, y)).collect();
        assert!(all.iter().all(|p| p[2] < 10), "red to green, no blue");
        assert!(all.iter().any(|p| p[0] > 240 && p[1] < 15) && all.iter().any(|p| p[1] > 240 && p[0] < 15), "both squares of the checker");
        // and it moves with time
        assert_ne!(with_fx(&[(F::Pattern, &[])], 1.0).px, with_fx(&[(F::Pattern, &[])], 1.4).px);
    }

    #[test]
    fn look_effects() {
        let plain = with_fx(&[], 1.0);
        let red = |p: [u8; 3]| p[0] > 200 && p[2] < 50;
        // blur mixes the halves near the edge, leaves the far sides alone
        let b = with_fx(&[(VideoFxType::Blur, &[(0, 20.0)])], 1.0);
        let mid = px(&b, 58, 60);
        assert!(mid[0] > 60 && mid[2] > 60, "{mid:?}");
        assert!(red(px(&b, 10, 60)));
        // sharpen: no change on flat colour, an overshoot at the edge
        let s = with_fx(&[(VideoFxType::Sharpen, &[(0, 3.0)])], 1.0);
        assert_eq!(px(&s, 10, 60), px(&plain, 10, 60));
        // glow: the bright red bleeds into the blue next to it
        let g = with_fx(&[(VideoFxType::Glow, &[(0, 30.0), (1, 2.0), (2, 0.3)])], 1.0);
        assert!(px(&g, 64, 60)[0] > px(&plain, 64, 60)[0] + 20, "{:?}", px(&g, 64, 60));
        // RGB split sideways: red comes from the right and blue from the left, so each half
        // loses its own colour near the edge and keeps it further out
        let r = with_fx(&[(VideoFxType::RgbSplit, &[(0, 10.0), (1, 0.0)])], 1.0);
        assert!(px(&r, 54, 60)[0] < 150 && px(&r, 66, 60)[2] < 100, "{:?} {:?}", px(&r, 54, 60), px(&r, 66, 60));
        assert!(red(px(&r, 20, 60)));
        // vignette: corners darker, the middle as it was
        let v = with_fx(&[(VideoFxType::Vignette, &[(0, 1.0), (1, 0.5), (2, 0.2)])], 1.0);
        assert!(px(&v, 3, 3)[0] < 40 && near(px(&v, 50, 60), px(&plain, 50, 60)), "{:?}", px(&v, 3, 3));
        // grain changes from frame to frame
        let g1 = with_fx(&[(VideoFxType::Grain, &[(0, 1.0)])], 1.0);
        let g2 = with_fx(&[(VideoFxType::Grain, &[(0, 1.0)])], 1.1);
        assert_ne!(g1.px, g2.px);
        assert_ne!(g1.px, plain.px);
        // two slices: the right half folds onto the left (a mirror through the middle)
        let k = with_fx(&[(VideoFxType::Kaleidoscope, &[(0, 2.0), (1, 90.0)])], 1.0);
        assert_eq!(px(&k, 20, 60), px(&k, 99, 60));
    }

    /// A LUT from a .cube file: an inverting table turns red into cyan, half way at Amount 0.5;
    /// a missing file leaves the picture alone.
    #[test]
    fn lut_effect() {
        let cube = crate::video::TempFile::new("karvus_lut_test", "cube").unwrap();
        std::fs::write(&cube.0, crate::video::lut::invert_cube(9)).unwrap();
        let draw = |file: &Path, amount: f32| {
            let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
            let mut l = layer(1, "halves", vec![ev(0.0, 10.0, 60)], NoteEnd::Hold);
            let mut f = crate::video::fx::VideoFx::new(VideoFxType::Lut);
            f.params = vec![amount];
            f.file = Some(file.to_path_buf());
            l.fx.push(f);
            let s = snap(sc, vec![l]);
            let src = halves();
            let mut out = Image::new(60, 60);
            render(&s, 1.0, &mut out, &move |_: &Path| Some(src.clone()));
            px(&out, 10, 30)
        };
        assert!(near(draw(&cube.0, 1.0), [0, 255, 255]), "{:?}", draw(&cube.0, 1.0));
        assert!(near(draw(&cube.0, 0.5), [128, 128, 128]), "{:?}", draw(&cube.0, 0.5));
        assert!(near(draw(Path::new("/nonexistent/x.cube"), 1.0), [255, 0, 0]));
    }

    /// Mask: an ellipse in the middle keeps the middle and drops the corners; inverted, the
    /// other way round; moved right, the left side goes.
    #[test]
    fn mask_effect() {
        let shown = |o: &Image, x, y| px(o, x, y) != [0, 0, 0];
        let m = with_fx(&[(VideoFxType::Mask, &[(0, 1.0), (5, 0.0)])], 1.0);
        assert!(shown(&m, 60, 60) && !shown(&m, 3, 3) && !shown(&m, 116, 116));
        let inv = with_fx(&[(VideoFxType::Mask, &[(0, 1.0), (5, 0.0), (6, 1.0)])], 1.0);
        assert!(!shown(&inv, 60, 60) && shown(&inv, 3, 3));
        let r = with_fx(&[(VideoFxType::Mask, &[(0, 0.0), (1, 0.5), (3, 1.0), (4, 2.0), (5, 0.0)])], 1.0);
        assert!(!shown(&r, 20, 60) && shown(&r, 100, 60), "{:?} {:?}", px(&r, 20, 60), px(&r, 100, 60));
        // feathered: the edge fades
        let f = with_fx(&[(VideoFxType::Mask, &[(0, 1.0), (5, 0.8)])], 1.0);
        let edge = px(&f, 60, 50)[0];
        assert!(edge > 10 && edge < 245, "{edge}");
    }

    /// A text source: its letters show over what is under them, the rest is see-through.
    #[test]
    fn text_cells_are_transparent() {
        use crate::video::text::{render as draw_text, text_source, TextSpec};
        let spec = TextSpec { text: "O".into(), size: 0.8, color: [255, 255, 0], outline_w: 0.0, ..Default::default() };
        let path = text_source(&spec);
        let txt = Source::image(draw_text(&spec, 90), path.clone());
        let red = Source::still(8, 8, [255, 0, 0]);
        let frames = move |p: &Path| if crate::video::text::is_text(p) { Some(txt.clone()) } else { Some(red.clone()) };
        let on = vec![ev(0.0, 10.0, 60)];
        let mut top = layer(2, "x", on.clone(), NoteEnd::Hold);
        top.sources = vec![path];
        let mut sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        sc.layers.push(sub(5, 1, 1, vec![Slot::new(2, 0, 0, 1, 1)], [0.0, 0.0, 1.0, 1.0]));
        let s = VideoSnap { width: 160, height: 90, ..snap(sc, vec![layer(1, "red", on, NoteEnd::Hold), top]) };
        let mut out = Image::new(160, 90);
        render(&s, 1.0, &mut out, &frames);
        assert_eq!(px(&out, 3, 3), [255, 0, 0], "red shows through around the letter");
        let yellow = (0..160).flat_map(|x| (0..90).map(move |y| (x, y))).filter(|&(x, y)| near(px(&out, x, y), [255, 255, 0])).count();
        assert!(yellow > 100, "{yellow}");
    }

    /// The new transitions, half way: what shows where.
    #[test]
    fn per_pixel_transitions() {
        use crate::video::model::{Ease, Transition as T};
        let (w, h) = (100, 60);
        let at = |tr, x, y| pick(tr, 0.5, x, y, w, h).0;
        assert!(at(T::Iris, 50, 30) && !at(T::Iris, 1, 1));
        assert!(at(T::Clock, 70, 10) && !at(T::Clock, 30, 10), "a hand from twelve, clockwise");
        assert!(at(T::Zoom, 50, 30) && !at(T::Zoom, 2, 2));
        assert_eq!(pick(T::Zoom, 0.5, 26, 30, w, h).1, 3, "the new scene at half size: 26.5 is 23.5 left of the middle, 47 in the source");
        assert!(at(T::Diagonal, 5, 5) && !at(T::Diagonal, 95, 55));
        assert!(at(T::Blinds, 2, 30) && !at(T::Blinds, 8, 30));
        let n = (0..w).flat_map(|x| (0..h).map(move |y| (x, y))).filter(|&(x, y)| at(T::Dissolve, x, y)).count();
        assert!((n as f32 / (w * h) as f32 - 0.5).abs() < 0.05, "{n}");
        assert!((0..h).all(|y| !pick(T::Glitch, 0.0, 10, y, w, h).0) && (0..h).all(|y| pick(T::Glitch, 1.0, 10, y, w, h).0));
        // easing curves end where they should
        for e in Ease::ALL {
            assert!(e.apply(0.0, false).abs() < 1e-9 && (e.apply(1.0, false) - 1.0).abs() < 1e-9, "{e:?}");
        }
        assert!(Ease::Back.apply(0.8, false) > 1.0, "overshoots");
        assert_eq!(Ease::Steps.apply(0.3, false), 0.25);
        // Grow: a new cell starts as a point in its middle and grows to its place
        let red = Source::still(8, 8, [255, 0, 0]);
        let frames = move |_: &Path| Some(red.clone());
        let on = vec![ev(0.0, 10.0, 60)];
        let a = Scene { id: 1, name: "A".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![] }, bg: [0; 3], layers: vec![] };
        let b = Scene { id: 2, name: "B".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        let mut s = snap(a, vec![layer(1, "red", on, NoteEnd::Hold)]);
        s.scenes.push(b);
        s.cues = vec![crate::video::snap::CueSnap { start: 1.0, len: 2.0, scene: 1, transition: T::Grow, ease: Ease::Linear }];
        let mut out = Image::new(120, 120);
        render(&s, 2.0, &mut out, &frames);
        assert!(near(px(&out, 60, 60), [255, 0, 0]) && near(px(&out, 5, 5), [0, 0, 0]), "half grown");
        render(&s, 3.5, &mut out, &frames);
        assert!(near(px(&out, 5, 5), [255, 0, 0]));
        assert_eq!(Ease::Auto.apply(0.25, true), 0.25, "fades stay linear");
        assert!(Ease::In.apply(0.5, false) < 0.2 && Ease::Out.apply(0.5, false) > 0.8);
        // cues saved before easing load as Auto
        let c: crate::video::model::Cue = serde_json::from_str(r#"{"id":1,"beat":4.0,"scene":2,"transition":"Wipe","len":1.0}"#).unwrap();
        assert_eq!(c.ease, Ease::Auto);
    }

    #[test]
    fn echo_copies_trail_behind() {
        let sc = Scene { id: 1, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        let mut l = layer(1, "halves", vec![ev(0.0, 10.0, 60)], NoteEnd::Hold);
        let mut f = crate::video::fx::VideoFx::new(VideoFxType::Echo);
        f.params = vec![3.0, 0.5, 0.5, 1.0];
        l.fx.push(f);
        let s = snap(sc, vec![l]);
        let mut list = Vec::new();
        scene_placements(&s, &s.scenes[0], 100.0, 100.0, 1.0, &mut list);
        let e = with_echoes(&list);
        assert_eq!(e.len(), 4);
        // oldest and faintest first, the cell itself last
        assert!(e[0].delay > e[1].delay && e[1].delay > e[2].delay && e[3].delay == 0.0);
        assert!((e[2].delay - 0.5 * s.spb).abs() < 1e-9);
        assert!((e[0].alpha - 0.125).abs() < 1e-6 && e[3].alpha == 1.0);
    }

    #[test]
    fn scratch_moves_the_video() {
        use crate::daw::voicemod::{Edge, Scratch, TimeMode, Vibrato};
        use crate::video::snap::VoiceMods;
        let mut e = ev(1.0, 4.0, 60);
        e.src_start = 2.0;
        e.src_lo = 0.0;
        e.src_hi = 10.0;
        let scratch = Scratch { on: true, time: TimeMode::Seconds, points: vec![(0.0, 1.0), (1.0, -1.0), (2.0, 1.0)], edge: Edge::Silence };
        e.mods = Some(Arc::new(VoiceMods { vibrato: Vibrato::default(), scratch, spb: 0.5, unit: 1.0, way: None, from: 0.0, waves: Vec::new() }));
        // forward while slowing, back to the start at the end of the backward stroke
        assert!((e.src_time(1.5) - 2.25).abs() < 1e-9, "{}", e.src_time(1.5));
        assert!((e.src_time(2.0) - 2.0).abs() < 1e-9);
        assert!((e.src_time(2.5) - 1.75).abs() < 1e-9, "{}", e.src_time(2.5));
        assert!((e.src_time(3.0) - 2.0).abs() < 1e-9);
        let (rate, _) = e.scratch(2.0).unwrap();
        assert!(rate < -0.9);
    }
}
