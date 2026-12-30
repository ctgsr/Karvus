//! What lies behind things: the theme's pictures, gradients and textures, and the glow around
//! them. Panels are shown through `panel` / `central`, which paint their ground; the
//! arrangement and the piano roll draw the picture themselves (`draw`), paint their lanes over
//! it, see-through, and finish with `over`. `finish` goes over the painted frame at its end:
//! gradients on buttons and windows, glow around what is switched on, the texture over it all.
//!
//! Textures are kept per egui context and dropped when nothing has drawn them for a while.

use super::{current, files, pal, PictureFit, Glows, Gradient, Picture, Res, TextureKind};
use egui::epaint::RectShape;
use egui::{pos2, vec2, Color32, ColorImage, CornerRadius, Mesh, Painter, Pos2, Rangef, Rect, Shape, Stroke, TextureHandle, TextureOptions, Ui, Vec2};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

macro_rules! places {
    ($($v:ident $id:literal $label:literal),* $(,)?) => {
        /// A part of Karvus that can have a picture, a gradient and a texture behind it.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Place { $($v),* }
        impl Place {
            pub const ALL: &'static [Place] = &[$(Place::$v),*];
            /// Saved in themes: keep stable.
            pub fn id(self) -> &'static str { match self { $(Place::$v => $id),* } }
            pub fn label(self) -> &'static str { match self { $(Place::$v => $label),* } }
        }
    };
}
places! {
    Arrangement "arrangement" "Arrangement",
    PianoRoll "piano_roll" "Piano roll",
    Mixer "mixer" "Mixer",
    Dock "dock" "Other panels",
    Inspector "inspector" "Inspector",
    Browser "browser" "Browser",
    Top "top" "Menus and transport",
    Status "status" "Status bar",
    Editor "editor" "Sample editor",
    Video "video" "Video page",
    Windows "windows" "Windows and menus",
}

/// Things besides the places that can have a gradient: id (saved: keep stable), name.
pub const SURFACES: [(&str, &str); 3] = [("button", "Buttons"), ("header", "Track headers"), ("clip", "Clips")];

/// Is this the id of something with a gradient?
pub fn is_surface(id: &str) -> bool {
    SURFACES.iter().any(|s| s.0 == id) || Place::ALL.iter().any(|p| p.id() == id)
}

// ---------------------------------------------------------------- textures

/// A picture as it is drawn: its file, and blur, grey, tint amount (in steps) and tint.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    file: String,
    blur: u32,
    grey: u8,
    tint: u8,
    colour: [u8; 4],
}

impl Key {
    fn of(p: &Picture) -> Self {
        let tint = (p.tint_amount * 50.0).round() as u8;
        Key { file: p.file.clone(), blur: (p.blur * 10.0).round() as u32, grey: (p.grey * 50.0).round() as u8, tint, colour: if tint > 0 { p.tint.0 } else { [0; 4] } }
    }
}

struct Kept {
    /// None: the picture couldn't be read.
    tex: Option<TextureHandle>,
    used: u64,
}

type Slot = Arc<Mutex<Option<Option<ColorImage>>>>;

#[derive(Default)]
struct State {
    pics: HashMap<Key, Kept>,
    /// One at a time: a slider being dragged asks for many.
    loading: Option<(Key, Slot)>,
    /// Gradients by colour, strength and angle.
    grads: HashMap<([u8; 4], u8, i16), Kept>,
    kinds: HashMap<TextureKind, TextureHandle>,
}

/// Frames a texture stays without being drawn (a hidden panel's picture is read again).
const KEEP_FRAMES: u64 = 600;

fn state(ctx: &egui::Context) -> Arc<Mutex<State>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<State>>>(egui::Id::NULL.with("theme_backdrop")).clone())
}

/// The picture's texture, read on a thread the first time. While a change of blur or tint is
/// worked out the old one stays; another picture's never shows.
fn picture_tex(ctx: &egui::Context, p: &Picture) -> Option<TextureHandle> {
    let want = Key::of(p);
    let now = ctx.cumulative_frame_nr();
    let st = state(ctx);
    let mut st = st.lock();
    if let Some((key, slot)) = st.loading.take() {
        let done = slot.lock().take();
        match done {
            Some(img) => {
                let wrap = TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..TextureOptions::LINEAR };
                let tex = img.map(|i| ctx.load_texture("theme_backdrop", i, wrap));
                st.pics.retain(|_, k| now.saturating_sub(k.used) < KEEP_FRAMES);
                st.pics.insert(key, Kept { tex, used: now });
            }
            None => st.loading = Some((key, slot)),
        }
    }
    if let Some(k) = st.pics.get_mut(&want) {
        k.used = now;
        return k.tex.clone();
    }
    if st.loading.is_none() {
        let slot = Slot::default();
        let (out, ctx, key) = (slot.clone(), ctx.clone(), want.clone());
        std::thread::spawn(move || {
            let img = load(&key);
            *out.lock() = Some(img);
            ctx.request_repaint();
        });
        st.loading = Some((want.clone(), slot));
    }
    let k = st.pics.iter_mut().filter(|(k, _)| k.file == want.file).map(|x| x.1).max_by_key(|k| k.used)?;
    k.used = now;
    k.tex.clone()
}

fn load(key: &Key) -> Option<ColorImage> {
    let img = files::decode(&files::read_asset(&files::dir(), &key.file)?).ok()?;
    // a blurred picture needs no detail
    let max = if key.blur > 0 { 1024 } else { 2560 };
    let img = if img.width().max(img.height()) > max { img.resize(max, max, image::imageops::FilterType::Triangle) } else { img };
    let img = if key.blur > 0 { img.fast_blur(key.blur as f32 / 10.0) } else { img };
    let mut px = img.to_rgba8();
    recolour(&mut px, key.grey as f32 / 50.0, key.tint as f32 / 50.0, key.colour);
    Some(ColorImage::from_rgba_unmultiplied([px.width() as usize, px.height() as usize], px.as_raw()))
}

/// Towards grey, then towards shades of `tint`.
fn recolour(px: &mut image::RgbaImage, grey: f32, amount: f32, tint: [u8; 4]) {
    if grey <= 0.0 && amount <= 0.0 {
        return;
    }
    for p in px.pixels_mut() {
        let l = p[0] as f32 * 0.299 + p[1] as f32 * 0.587 + p[2] as f32 * 0.114;
        for c in 0..3 {
            let v = p[c] as f32 + (l - p[c] as f32) * grey;
            p[c] = (v + (tint[c] as f32 * l / 255.0 - v) * amount).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// A gradient's second colour, from nothing to its full strength along the angle: drawn over a
/// surface in its own colour.
fn gradient_tex(ctx: &egui::Context, g: &Gradient) -> egui::TextureId {
    let key = (g.to.0, (g.amount * 100.0).round() as u8, g.angle.round() as i16);
    let now = ctx.cumulative_frame_nr();
    let st = state(ctx);
    let mut st = st.lock();
    if let Some(k) = st.grads.get_mut(&key) {
        k.used = now;
        if let Some(t) = &k.tex {
            return t.id();
        }
    }
    let tex = ctx.load_texture("theme_gradient", gradient_image(g), TextureOptions::LINEAR);
    let id = tex.id();
    st.grads.retain(|_, k| now.saturating_sub(k.used) < 30);
    st.grads.insert(key, Kept { tex: Some(tex), used: now });
    id
}

fn gradient_image(g: &Gradient) -> ColorImage {
    const N: usize = 64;
    let (s, c) = g.angle.to_radians().sin_cos();
    let [r, gr, b, a] = g.to.0;
    let px = (0..N * N)
        .map(|i| {
            let (u, v) = ((i % N) as f32 / (N - 1) as f32 - 0.5, (i / N) as f32 / (N - 1) as f32 - 0.5);
            let t = (u * c + v * s) / (c.abs() + s.abs()).max(1e-6) + 0.5;
            Color32::from_rgba_unmultiplied(r, gr, b, (a as f32 * g.amount * t.clamp(0.0, 1.0)).round() as u8)
        })
        .collect();
    ColorImage::new([N, N], px)
}

/// Side of a texture's tile, in pixels of its own.
const TILE: usize = 128;

fn kind_tex(ctx: &egui::Context, kind: TextureKind) -> Option<egui::TextureId> {
    if kind == TextureKind::None {
        return None;
    }
    let st = state(ctx);
    let mut st = st.lock();
    let wrap = TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..TextureOptions::LINEAR };
    Some(st.kinds.entry(kind).or_insert_with(|| ctx.load_texture("theme_texture", kind_image(kind), wrap)).id())
}

/// A tile of a texture that goes on at its other side: light and dark specks over nothing.
fn kind_image(kind: TextureKind) -> ColorImage {
    let hash = |x: usize, y: usize, s: u32| {
        let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ s.wrapping_mul(0xC2B2_AE3D);
        h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
        h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
        ((h ^ (h >> 15)) & 0xffff) as f32 / 65535.0
    };
    // smooth noise with `n` cells across the tile
    let smooth = |x: usize, y: usize, nx: usize, ny: usize, s: u32| {
        let (fx, fy) = (x as f32 * nx as f32 / TILE as f32, y as f32 * ny as f32 / TILE as f32);
        let (ix, iy) = (fx as usize, fy as usize);
        let e = |t: f32| t * t * (3.0 - 2.0 * t);
        let (tx, ty) = (e(fx.fract()), e(fy.fract()));
        let at = |a: usize, b: usize| hash((ix + a) % nx, (iy + b) % ny, s);
        let (top, low) = (at(0, 0) + (at(1, 0) - at(0, 0)) * tx, at(0, 1) + (at(1, 1) - at(0, 1)) * tx);
        top + (low - top) * ty
    };
    // -1 (dark) to 1 (light)
    let shade = |x: usize, y: usize| -> f32 {
        match kind {
            TextureKind::None => 0.0,
            TextureKind::Scanlines => if y % 4 < 2 { -1.0 } else { 0.0 },
            TextureKind::Grain => (hash(x, y, 1) * 2.0 - 1.0) * 0.7,
            TextureKind::Paper => (smooth(x, y, 5, 5, 2) * 0.3 + smooth(x, y, 64, 32, 3) * 0.3 + hash(x, y, 4) * 0.4 - 0.5) * 0.6,
            TextureKind::Brushed => (hash(0, y, 5) * 0.6 + smooth(x, y, 6, TILE, 6) * 1.2 - 0.9) * 0.5,
            TextureKind::Dots => {
                let (dx, dy) = ((x % 8) as f32 - 3.5, (y % 8) as f32 - 3.5);
                (1.9 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
            }
        }
    };
    let px = (0..TILE * TILE)
        .map(|i| {
            let s = shade(i % TILE, i / TILE).clamp(-1.0, 1.0);
            let a = (s.abs() * 150.0) as u8;
            if s < 0.0 { Color32::from_black_alpha(a) } else { Color32::from_white_alpha(a) }
        })
        .collect();
    ColorImage::new([TILE, TILE], px)
}

// ---------------------------------------------------------------- shapes

/// Where the whole picture goes when it is fitted into `frame` (one tile of it, for `Tile`).
fn placed(size: Vec2, frame: Rect, p: &Picture) -> Rect {
    let size = vec2(size.x.max(1.0), size.y.max(1.0));
    let k = vec2(frame.width() / size.x, frame.height() / size.y);
    let s = match p.fit {
        PictureFit::Fill => size * k.x.max(k.y),
        PictureFit::Whole => size * k.x.min(k.y),
        PictureFit::Stretch => frame.size(),
        PictureFit::Tile => size,
    } * p.zoom;
    let room = frame.size() - s;
    Rect::from_min_size(frame.min + vec2(room.x * p.x, room.y * p.y), s)
}

fn uv(area: Rect, of: Rect) -> Rect {
    let f = |q: Pos2| pos2((q.x - of.left()) / of.width().max(1e-3), (q.y - of.top()) / of.height().max(1e-3));
    Rect::from_min_max(f(area.min), f(area.max))
}

/// The picture of `place`: its own, or the theme's when that shows there.
fn picture_of(res: &Res, place: Place) -> Option<&Picture> {
    res.pictures.get(place.id()).filter(|p| !p.file.is_empty()).or_else(|| Some(&res.picture).filter(|p| !p.file.is_empty() && p.shows(place)))
}

fn picture_shape(ctx: &egui::Context, p: &Picture, rect: Rect, corner: CornerRadius) -> Option<Shape> {
    let tex = picture_tex(ctx, p)?;
    let whole = placed(tex.resolution_vec2(), if p.spread { ctx.content_rect() } else { rect }, p);
    let area = if p.fit == PictureFit::Tile { rect } else { rect.intersect(whole) };
    if !area.is_positive() {
        return Some(Shape::Noop);
    }
    Some(RectShape::filled(area, if area == rect { corner } else { CornerRadius::ZERO }, Color32::WHITE).with_texture(tex.id(), uv(area, whole)).into())
}

/// The gradient of a surface over `rect`, which was filled in its own colour.
fn gradient_shape(ctx: &egui::Context, res: &Res, id: &str, rect: Rect, corner: CornerRadius) -> Option<Shape> {
    let g = res.gradients.get(id).filter(|g| g.on && g.amount > 0.0)?;
    let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    Some(RectShape::filled(rect, corner, Color32::WHITE).with_texture(gradient_tex(ctx, g), whole).into())
}

fn texture_shape(ctx: &egui::Context, res: &Res, rect: Rect, corner: CornerRadius) -> Option<Shape> {
    let t = &res.texture;
    if t.strength <= 0.0 {
        return None;
    }
    let tex = kind_tex(ctx, t.kind)?;
    // (from the window's corner, so it goes on from panel to panel)
    let tile = Rect::from_min_size(Pos2::ZERO, Vec2::splat(TILE as f32 * t.size));
    Some(RectShape::filled(rect, corner, Color32::WHITE.gamma_multiply(t.strength)).with_texture(tex, uv(rect, tile)).into())
}

/// The ground of `place` over `rect`: its colour, picture, gradient and texture.
fn ground(ctx: &egui::Context, res: &Res, rect: Rect, place: Place, base: Color32, corner: CornerRadius) -> Vec<Shape> {
    let mut v = Vec::new();
    match picture_of(res, place).and_then(|p| picture_shape(ctx, p, rect, corner).map(|s| (s, p.dim))) {
        Some((pic, dim)) => {
            // (a see-through window stays so around and behind its picture)
            v.push(RectShape::filled(rect, corner, base).into());
            v.push(pic);
            v.push(RectShape::filled(rect, corner, base.gamma_multiply(dim)).into());
        }
        None => v.push(RectShape::filled(rect, corner, base).into()),
    }
    v.extend(gradient_shape(ctx, res, place.id(), rect, corner));
    if !res.texture.over {
        v.extend(texture_shape(ctx, res, rect, corner));
    }
    v
}

/// Does the theme put anything but a colour behind `place`?
fn plain(res: &Res, place: Place) -> bool {
    picture_of(res, place).is_none() && !res.gradients.get(place.id()).is_some_and(|g| g.on) && (res.texture.over || res.texture.kind == TextureKind::None)
}

fn grounded<R>(ui: &mut Ui, place: Place, base: Color32, margin: egui::Margin, show: impl FnOnce(&mut Ui, egui::Frame, &mut dyn FnMut(&mut Ui)) -> egui::InnerResponse<R>) -> egui::InnerResponse<R> {
    let res = current();
    let frame = egui::Frame::new().inner_margin(margin);
    if plain(&res, place) {
        return show(ui, frame.fill(base), &mut |_| {});
    }
    // the ground is painted first, but its size is only known at the end
    let mut at = None;
    let r = show(ui, frame, &mut |ui| at = Some((ui.painter().add(Shape::Noop), ui.painter().clone())));
    if let Some((i, p)) = at {
        let rect = r.response.rect;
        p.with_clip_rect(rect).set(i, Shape::Vec(ground(p.ctx(), &res, rect, place, base, CornerRadius::ZERO)));
    }
    r
}

/// Show a panel on the ground of `place`, whose colour is `base`.
pub fn panel<R>(ui: &mut Ui, panel: egui::Panel, place: Place, base: Color32, margin: impl Into<egui::Margin>, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    grounded(ui, place, base, margin.into(), |ui, frame, first| {
        panel.frame(frame).show(ui, |ui| {
            first(ui);
            add(ui)
        })
    })
}

/// The central panel, like `panel`.
pub fn central<R>(ui: &mut Ui, place: Place, base: Color32, margin: impl Into<egui::Margin>, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    grounded(ui, place, base, margin.into(), |ui, frame, first| {
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            first(ui);
            add(ui)
        })
    })
}

/// Draw the picture of `place` over `rect` and return how opaque the lanes on it should be
/// (1 when there is no picture here).
pub fn draw(p: &Painter, rect: Rect, place: Place) -> f32 {
    let res = current();
    let Some(pic) = picture_of(&res, place) else { return 1.0 };
    let Some(shape) = picture_shape(p.ctx(), pic, rect, CornerRadius::ZERO) else { return 1.0 };
    p.add(shape);
    pic.dim
}

/// The ground beside lanes that belong to `place` (track names): in one picture across the
/// window it shows its part, but it never gets a small copy of a picture to itself.
pub fn beside(p: &Painter, rect: Rect, place: Place, base: Color32) {
    let res = current();
    p.rect_filled(rect, 0.0, base);
    if let Some(pic) = picture_of(&res, place).filter(|x| x.spread) {
        if let Some(s) = picture_shape(p.ctx(), pic, rect, CornerRadius::ZERO) {
            p.add(s);
            p.rect_filled(rect, 0.0, base.gamma_multiply(pic.dim));
        }
    }
    if !res.texture.over {
        p.extend(texture_shape(p.ctx(), &res, rect, CornerRadius::ZERO));
    }
}

/// The gradient and texture of `place`, over lanes that were just painted.
pub fn over(p: &Painter, rect: Rect, place: Place) {
    let res = current();
    p.extend(gradient_shape(p.ctx(), &res, place.id(), rect, CornerRadius::ZERO));
    if !res.texture.over {
        p.extend(texture_shape(p.ctx(), &res, rect, CornerRadius::ZERO));
    }
}

/// The gradient of one of the `SURFACES` over `rect`.
pub fn surface(p: &Painter, id: &str, rect: Rect, corner: impl Into<CornerRadius>) {
    let res = current();
    if !res.gradients.is_empty() {
        p.extend(gradient_shape(p.ctx(), &res, id, rect, corner.into()));
    }
}

// ---------------------------------------------------------------- glow

/// Strength, size and colour of the glow around a kind of thing, if it has one.
fn glow_of(res: &Res, what: Glows, own: Color32) -> Option<(f32, f32, Color32)> {
    let g = &res.glow;
    if g.strength <= 0.0 || g.off.contains(what.id()) {
        return None;
    }
    Some((g.strength, g.size, g.color.map_or(own, |c| c.color())))
}

fn halo(rect: Rect, corner: f32, (strength, size, c): (f32, f32, Color32)) -> Shape {
    let grow = size * 0.3;
    RectShape::filled(rect.expand(grow), CornerRadius::same((corner + grow).min(255.0) as u8), c.gamma_multiply(strength * 0.6)).with_blur_width(size).into()
}

/// Light around a box in the colour `own` (before the box itself is painted).
pub fn glow(p: &Painter, what: Glows, rect: Rect, corner: f32, own: Color32) {
    if let Some(g) = glow_of(&current(), what, own) {
        p.add(halo(rect, corner, g));
    }
}

/// A line with the theme's glow.
pub fn curve(p: &Painter, what: Glows, pts: Vec<Pos2>, s: Stroke) {
    if let Some((k, size, c)) = glow_of(&current(), what, s.color) {
        for (w, a) in [(1.0, 0.10), (0.55, 0.16), (0.25, 0.26)] {
            p.add(Shape::line(pts.clone(), Stroke::new(s.width + size * w, c.gamma_multiply(a * k))));
        }
    }
    p.add(Shape::line(pts, s));
}

/// A playhead: a line down `y` at `x`.
pub fn playhead(p: &Painter, x: f32, y: Rangef, s: Stroke) {
    if let Some((k, size, c)) = glow_of(&current(), Glows::Playhead, s.color) {
        // light that falls off to both sides
        let mut m = Mesh::default();
        let (mid, none) = (c.gamma_multiply(0.55 * k), Color32::TRANSPARENT);
        for (dx, c) in [(-size, none), (-size * 0.35, mid.gamma_multiply(0.35)), (0.0, mid), (size * 0.35, mid.gamma_multiply(0.35)), (size, none)] {
            m.colored_vertex(pos2(x + dx, y.min), c);
            m.colored_vertex(pos2(x + dx, y.max), c);
        }
        for i in (0..8).step_by(2) {
            m.add_triangle(i, i + 1, i + 2);
            m.add_triangle(i + 1, i + 3, i + 2);
        }
        p.add(m);
    }
    p.vline(x, y, s);
}

// ---------------------------------------------------------------- the finished frame

/// Dress what egui painted by itself this frame, where the theme asks for it: windows and
/// menus (picture, gradient, texture), buttons (gradient, glow), and the texture over all.
pub fn finish(ctx: &egui::Context) {
    let res = current();
    let style = ctx.global_style();
    let v = &style.visuals;
    let button = res.gradients.get("button").is_some_and(|g| g.on);
    let lit = glow_of(&res, Glows::Buttons, Color32::WHITE).is_some();
    let windows = !plain(&res, Place::Windows);
    if button || lit || windows {
        let fills = [v.widgets.inactive.weak_bg_fill, v.widgets.hovered.weak_bg_fill, v.widgets.active.weak_bg_fill];
        let on = [v.selection.bg_fill, pal::primary()];
        let dress = |r: &RectShape| -> Option<Shape> {
            // (blurred: a shadow; textured: a picture)
            if r.blur_width > 0.0 || r.brush.is_some() || r.fill.a() == 0 {
                return None;
            }
            // (a window that is just opening fades in, and all of its ground with it)
            let is_window = r.stroke.width == v.window_stroke.width && faded(r.stroke.color, v.window_stroke.color).is_some();
            if let Some((base, k)) = [v.window_fill, window_ground()].into_iter().find_map(|b| faded(r.fill, b).map(|k| (b, k))).filter(|_| is_window) {
                if !windows {
                    return None;
                }
                let mut all = ground(ctx, &res, r.rect, Place::Windows, base, r.corner_radius);
                for s in &mut all {
                    if let Shape::Rect(r) = s {
                        r.fill = r.fill.gamma_multiply(k);
                    }
                }
                all.push(RectShape::stroke(r.rect, r.corner_radius, r.stroke, r.stroke_kind).into());
                return Some(Shape::Vec(all));
            }
            // (nothing as tall as a panel that happens to have a button's colour)
            if r.rect.height() > 64.0 || r.rect.height() < 8.0 || r.rect.width() < 8.0 {
                return None;
            }
            let chosen = on.contains(&r.fill);
            let mut all = Vec::new();
            if lit && chosen {
                all.extend(glow_of(&res, Glows::Buttons, r.fill).map(|g| halo(r.rect, r.corner_radius.nw as f32, g)));
            }
            all.push(r.clone().into());
            if button && (chosen || fills.contains(&r.fill)) {
                all.extend(gradient_shape(ctx, &res, "button", r.rect, r.corner_radius));
                if !r.stroke.is_empty() {
                    all.push(RectShape::stroke(r.rect, r.corner_radius, r.stroke, r.stroke_kind).into());
                }
            }
            (all.len() > 1).then_some(Shape::Vec(all))
        };
        fn walk(s: &mut Shape, dress: &dyn Fn(&RectShape) -> Option<Shape>) {
            match s {
                Shape::Rect(r) => {
                    if let Some(n) = dress(r) {
                        *s = n;
                    }
                }
                Shape::Vec(l) => l.iter_mut().for_each(|s| walk(s, dress)),
                _ => {}
            }
        }
        // (the shapes are taken out first: `dress` makes textures, which needs the context)
        let mut layers: Vec<egui::LayerId> = ctx.memory(|m| m.layer_ids().collect());
        if !layers.contains(&egui::LayerId::background()) {
            layers.push(egui::LayerId::background());
        }
        for id in layers {
            let found: Vec<(usize, Shape)> = ctx.graphics(|g| {
                let has = |s: &Shape| matches!(s, Shape::Rect(_) | Shape::Vec(_));
                g.get(id).into_iter().flat_map(|l| l.all_entries().enumerate()).filter(|(_, c)| has(&c.shape)).map(|(i, c)| (i, c.shape.clone())).collect()
            });
            let mut new = Vec::new();
            for (i, old) in found {
                let mut s = old.clone();
                walk(&mut s, &dress);
                if s != old {
                    new.push((i, s));
                }
            }
            if !new.is_empty() {
                ctx.graphics_mut(|g| {
                    if let Some(l) = g.get_mut(id) {
                        for (i, s) in new {
                            l.mutate_shape(egui::layers::ShapeIdx(i), |c| c.shape = s);
                        }
                    }
                });
            }
        }
    }
    if res.texture.over {
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::TOP, egui::Id::NULL.with("theme_texture")));
        p.extend(texture_shape(ctx, &res, ctx.content_rect(), CornerRadius::ZERO));
    }
}

/// How far `c` is faded if it is `of` seen through (1 = not at all).
fn faded(c: Color32, of: Color32) -> Option<f32> {
    if c.a() == 0 || of.a() == 0 || c.a() > of.a() {
        return None;
    }
    let k = c.a() as f32 / of.a() as f32;
    let want = of.gamma_multiply(k).to_array();
    c.to_array().iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2).then_some(k)
}

/// The ground of the DAW's floating panels.
pub fn window_ground() -> Color32 {
    pal::bg().gamma_multiply(current().style.windows)
}

#[cfg(test)]
mod tests {
    use super::super::{set, Hex, Theme};
    use super::*;

    /// A picture fills its area without stretching, from the middle, unless told otherwise.
    #[test]
    fn pictures_are_placed() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 100.0));
        let mut p = Picture::default();
        let r = placed(vec2(100.0, 100.0), area, &p);
        assert_eq!((r.size(), r.center()), (vec2(200.0, 200.0), area.center()));
        let u = uv(area, r);
        assert!((u.min - pos2(0.0, 0.25)).length() < 1e-4 && (u.max - pos2(1.0, 0.75)).length() < 1e-4, "{u:?}");
        p.y = 0.0;
        assert_eq!(placed(vec2(100.0, 100.0), area, &p).top(), area.top());
        p.fit = PictureFit::Whole;
        assert_eq!(placed(vec2(100.0, 100.0), area, &p).size(), vec2(100.0, 100.0));
        p.fit = PictureFit::Stretch;
        assert_eq!(placed(vec2(30.0, 70.0), area, &p), area);
        (p.fit, p.zoom) = (PictureFit::Tile, 0.5);
        assert_eq!(placed(vec2(30.0, 70.0), area, &p).size(), vec2(15.0, 35.0));
    }

    #[test]
    fn pictures_are_recoloured() {
        let one = |grey, amount, tint| {
            let mut i = image::RgbaImage::from_pixel(1, 1, image::Rgba([200, 100, 0, 90]));
            recolour(&mut i, grey, amount, tint);
            i.get_pixel(0, 0).0
        };
        assert_eq!(one(0.0, 0.0, [0; 4]), [200, 100, 0, 90]);
        assert_eq!(one(1.0, 0.0, [0; 4]), [119, 119, 119, 90]);
        assert_eq!(one(0.0, 1.0, [255, 0, 0, 255]), [119, 0, 0, 90]);
    }

    /// Gradients run along their angle; every texture shows something and goes on at its edges.
    #[test]
    fn gradients_and_textures() {
        let g = |angle| gradient_image(&Gradient { on: true, to: Hex([255, 0, 0, 255]), amount: 1.0, angle });
        let a = |i: &ColorImage, x: usize, y: usize| i.pixels()[y * 64 + x].a();
        let (across, down) = (g(0.0), g(90.0));
        assert_eq!((a(&across, 0, 9), a(&across, 63, 9)), (0, 255));
        assert_eq!((a(&down, 9, 0), a(&down, 9, 63)), (0, 255));
        for (k, name) in TextureKind::ALL.iter().skip(1) {
            let i = kind_image(*k);
            assert!(i.pixels().iter().any(|p| p.a() > 25), "{name}");
            // the step over the edge is like the steps inside
            let row = |y: usize| i.pixels()[y * TILE..(y + 1) * TILE].iter().map(|p| p.a() as f32).sum::<f32>() / TILE as f32;
            let worst = (1..TILE).map(|y| (row(y) - row(y - 1)).abs()).fold(0.0, f32::max);
            assert!((row(0) - row(TILE - 1)).abs() <= worst + 1.0, "{name}");
        }
    }

    /// Buttons, chosen ones, windows and panels are dressed as the theme says; a plain theme
    /// changes nothing. (On threads of their own: the current theme is shared.)
    #[test]
    fn the_frame_is_dressed() {
        let _one = super::super::test_lock();
        let run = |t: &Theme| {
            let ctx = egui::Context::default();
            set(&ctx, t);
            let mut out = Vec::new();
            for n in 0..4 {
                let input = egui::RawInput { time: Some(n as f64), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0))), ..Default::default() };
                let full = ctx.run_ui(input, |ui| {
                    panel(ui, egui::Panel::left("l").exact_size(120.0), Place::Browser, pal::bg(), 6, |ui| ui.label("x"));
                    central(ui, Place::Arrangement, pal::bg(), 0, |ui| {
                        let _ = ui.button("plain");
                        let _ = ui.add(egui::Button::new("on").selected(true));
                        playhead(ui.painter(), 300.0, Rangef::new(0.0, 100.0), Stroke::new(1.0, pal::playhead()));
                    });
                    egui::Window::new("w").show(ui.ctx(), |ui| ui.label("inside"));
                    finish(ui.ctx());
                });
                out = full.shapes;
            }
            let (mut brushes, mut blurs) = (0, 0);
            fn count(s: &Shape, n: &mut dyn FnMut(&RectShape)) {
                match s {
                    Shape::Rect(r) => n(r),
                    Shape::Vec(l) => l.iter().for_each(|s| count(s, n)),
                    _ => {}
                }
            }
            for s in &out {
                count(&s.shape, &mut |r| {
                    brushes += r.brush.is_some() as usize;
                    blurs += (r.blur_width > 0.0) as usize;
                });
            }
            (brushes, blurs)
        };
        let grey = Color32::from_rgb(40, 60, 80);
        assert_eq!((faded(grey, grey), faded(Color32::RED, grey), faded(Color32::TRANSPARENT, grey)), (Some(1.0), None, None));
        assert!(faded(grey.gamma_multiply(0.5), grey).is_some_and(|k| (k - 0.5).abs() < 0.01));
        let plain = run(&Theme::default());
        assert_eq!(plain.0, 0);
        let mut t = Theme::default();
        let g = Gradient { on: true, to: Hex([255, 0, 0, 255]), amount: 0.5, angle: 90.0 };
        for id in ["button", "windows", "browser"] {
            t.look.gradients.insert(id.into(), g);
        }
        let dressed = run(&t);
        assert!(dressed.0 >= 4, "two buttons, a window and a panel: {dressed:?}");
        t.look.glow.strength = 1.0;
        assert!(run(&t).1 > plain.1, "the chosen button glows");
        t.look.glow.off.insert("buttons".into());
        assert_eq!(run(&t).1, plain.1);
        t = Theme::default();
        t.look.texture.kind = TextureKind::Grain;
        assert!(run(&t).0 >= 3, "behind the panels and the window");
        t.look.texture.over = true;
        assert_eq!(run(&t).0, 1, "once, over everything");
        set(&egui::Context::default(), &Theme::default());
    }
}
