//! Pictures of people: round, with the first letters of the name where there is none.

use crate::ui::color;
use crate::ui::theme::*;
use egui::{pos2, vec2, Align2, Color32, Rect, Response, Sense, Stroke, TextureHandle, Ui};
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

/// Pictures that are on the graphics card, by whom.
#[derive(Default)]
pub struct Faces(HashMap<u64, (Arc<Vec<u8>>, Option<TextureHandle>)>);

impl Faces {
    /// `bytes`: a small JPEG or PNG that was checked.
    pub fn get(&mut self, ctx: &egui::Context, who: u64, bytes: Option<&Arc<Vec<u8>>>) -> Option<TextureHandle> {
        let Some(b) = bytes else {
            self.0.remove(&who);
            return None;
        };
        if self.0.get(&who).is_none_or(|(had, _)| !Arc::ptr_eq(had, b)) {
            let img = image::load_from_memory(b).ok().map(|i| i.to_rgba8());
            let tex = img.map(|i| {
                let c = egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], &i);
                ctx.load_texture(format!("face{who}"), c, egui::TextureOptions::LINEAR)
            });
            self.0.insert(who, (b.clone(), tex));
        }
        self.0.get(&who)?.1.clone()
    }
}

/// The first letters of up to two words.
fn initials(name: &str) -> String {
    let mut w = name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric()));
    let s: String = w.by_ref().take(2).collect();
    if s.is_empty() { "?".into() } else { s.to_uppercase() }
}

/// Paint one, `size` points across, with a ring in the person's colour.
pub fn face(ui: &mut Ui, tex: Option<&TextureHandle>, name: &str, col: Color32, size: f32) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let round = egui::CornerRadius::same((size * 0.5).min(255.0) as u8);
    let p = ui.painter();
    match tex {
        Some(t) => {
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            p.add(egui::epaint::RectShape::filled(r, round, Color32::WHITE).with_texture(t.id(), uv));
        }
        None => {
            p.rect_filled(r, round, col);
            p.text(r.center(), Align2::CENTER_CENTER, initials(name), fid(size * 0.4), color::polarity_text(col));
        }
    }
    p.circle_stroke(r.center(), size * 0.5 - 0.5, Stroke::new(lw(1.5), col));
    resp
}

/// One that shows the person's profile when it is clicked.
pub fn face_button(ui: &mut Ui, tex: Option<&TextureHandle>, name: &str, col: Color32, size: f32) -> bool {
    use crate::ui::HintExt as _;
    let r = face(ui, tex, name, col, size).interact(Sense::click());
    if r.hovered() {
        ui.painter().circle_stroke(r.rect.center(), size * 0.5 + 1.0, Stroke::new(lw(1.5), pal::text()));
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand).hint("Show their Nostr profile").clicked()
}

/// A stable number for a texture that isn't of someone in a session.
pub fn key(x: impl Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    x.hash(&mut h);
    h.finish() | 1 << 63
}

#[cfg(test)]
mod tests {
    #[test]
    fn letters_for_a_name() {
        for (n, want) in [("Mika", "M"), ("mika van dam", "MV"), ("  ", "?"), ("(kim) 2", "K2"), ("émile", "É")] {
            assert_eq!(super::initials(n), want);
        }
    }
}
