//! The picture behind the arrangement and the piano roll: decoded, scaled and blurred on a
//! thread, drawn to fill the area. The caller paints its lanes over it, see-through.

use super::{current, files};
use egui::{pos2, Color32, ColorImage, Painter, Rect, TextureHandle, TextureOptions};
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Arrangement,
    PianoRoll,
}

/// File and blur (in tenths).
type Key = (String, u32);
type Slot = Arc<Mutex<Option<Option<ColorImage>>>>;

#[derive(Default)]
struct State {
    /// What `tex` shows (None: the picture couldn't be read).
    shown: Option<Key>,
    tex: Option<TextureHandle>,
    loading: Option<(Key, Slot)>,
}

static STATE: Mutex<State> = Mutex::new(State { shown: None, tex: None, loading: None });

/// Draw the theme's picture over `rect` and return how opaque the lanes on it should be
/// (1 when there is no picture here).
pub fn draw(p: &Painter, rect: Rect, place: Place) -> f32 {
    let res = current();
    let pic = &res.picture;
    let on = match place {
        Place::Arrangement => pic.arrangement,
        Place::PianoRoll => pic.piano_roll,
    };
    if pic.file.is_empty() || !on {
        return 1.0;
    }
    let want: Key = (pic.file.clone(), (pic.blur * 10.0).round() as u32);
    let mut st = STATE.lock();
    if let Some((key, slot)) = st.loading.take() {
        let done = slot.lock().take();
        match done {
            Some(img) => {
                st.tex = img.map(|i| p.ctx().load_texture("theme_backdrop", i, TextureOptions::LINEAR));
                st.shown = Some(key);
            }
            None => st.loading = Some((key, slot)),
        }
    }
    if st.shown.as_ref() != Some(&want) && st.loading.is_none() {
        let slot = Slot::default();
        let (out, ctx, (file, blur)) = (slot.clone(), p.ctx().clone(), want.clone());
        std::thread::spawn(move || {
            let img = load(&file, blur as f32 / 10.0);
            *out.lock() = Some(img);
            ctx.request_repaint();
        });
        st.loading = Some((want.clone(), slot));
    }
    // while a new blur loads the old one stays; another picture's never shows
    let Some(tex) = st.tex.as_ref().filter(|_| st.shown.as_ref().is_some_and(|k| k.0 == want.0)) else { return 1.0 };
    p.image(tex.id(), rect, cover(tex.resolution_vec2(), rect), Color32::WHITE);
    pic.dim
}

/// The part of a picture that fills `rect` without stretching (as texture coordinates).
fn cover(size: egui::Vec2, rect: Rect) -> Rect {
    let (pic, area) = (size.x / size.y.max(1.0), rect.width() / rect.height().max(1.0));
    let (w, h) = if pic > area { (area / pic, 1.0) } else { (1.0, pic / area) };
    Rect::from_min_max(pos2(0.5 - w / 2.0, 0.5 - h / 2.0), pos2(0.5 + w / 2.0, 0.5 + h / 2.0))
}

fn load(file: &str, blur: f32) -> Option<ColorImage> {
    let img = files::decode(&files::read_asset(&files::dir(), file)?).ok()?;
    // a blurred picture needs no detail
    let max = if blur > 0.0 { 1024 } else { 2560 };
    let img = if img.width().max(img.height()) > max { img.resize(max, max, image::imageops::FilterType::Triangle) } else { img };
    let img = if blur > 0.0 { img.fast_blur(blur) } else { img };
    let px = img.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([px.width() as usize, px.height() as usize], px.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fill_without_stretching() {
        let r = cover(egui::vec2(200.0, 100.0), Rect::from_min_size(pos2(5.0, 5.0), egui::vec2(50.0, 50.0)));
        assert_eq!((r.left(), r.right(), r.top(), r.bottom()), (0.25, 0.75, 0.0, 1.0));
        let r = cover(egui::vec2(100.0, 200.0), Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(100.0, 100.0)));
        assert_eq!((r.width(), r.height()), (1.0, 0.5));
    }
}
