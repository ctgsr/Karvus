//! Audition keyboard: plays the sample transposed relative to its root note.

use super::theme::*;
use crate::app::App;
use egui::{pos2, vec2, Color32, Key, Rect, RichText, Sense, Stroke, Ui};

pub const KEYMAP: [(Key, i32); 29] = [
    (Key::Z, 0), (Key::S, 1), (Key::X, 2), (Key::D, 3), (Key::C, 4), (Key::V, 5), (Key::G, 6), (Key::B, 7),
    (Key::H, 8), (Key::N, 9), (Key::J, 10), (Key::M, 11), (Key::Comma, 12),
    (Key::Q, 12), (Key::Num2, 13), (Key::W, 14), (Key::Num3, 15), (Key::E, 16), (Key::R, 17), (Key::Num5, 18),
    (Key::T, 19), (Key::Num6, 20), (Key::Y, 21), (Key::Num7, 22), (Key::U, 23), (Key::I, 24), (Key::Num9, 25),
    (Key::O, 26), (Key::Num0, 27),
];

pub fn keyboard(app: &mut App, ui: &mut Ui) {
    let root = app.root_midi();
    let root_key = root.round() as i32;
    let base_oct = (root_key.div_euclid(12) + app.keyboard_octave).clamp(0, 9);
    let kb_base = base_oct * 12;

    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width(118.0);
            ui.label(RichText::new("AUDITION").small().strong().color(pal::accent()));
            ui.label(RichText::new(format!("root {}", app.convention.midi_to_name(root_key))).color(pal::target()));
            ui.horizontal(|ui| {
                if ui.small_button("<").clicked() {
                    app.keyboard_octave -= 1;
                }
                ui.label(RichText::new(format!("{}", app.convention.midi_to_name(kb_base))).monospace());
                if ui.small_button(">").clicked() {
                    app.keyboard_octave += 1;
                }
            });
        });

        // computer keyboard
        let typing = ui.memory(|m| m.focused().is_some());
        if app.keyboard_enabled && !typing {
            let pressed: Vec<i32> = ui.input(|i| {
                KEYMAP.iter().filter(|(k, _)| i.key_pressed(*k) && !i.modifiers.command && !i.modifiers.alt && !(i.modifiers.shift && *k == Key::R)).map(|(_, o)| kb_base + o).collect()
            });
            for m in pressed {
                app.audition_note(m);
                app.held_keys.push(m);
            }
            let released: Vec<i32> = ui.input(|i| KEYMAP.iter().filter(|(k, _)| i.key_released(*k)).map(|(_, o)| kb_base + o).collect());
            app.held_keys.retain(|k| !released.contains(k));
        }

        // piano
        let avail = ui.available_rect_before_wrap();
        let white_w = 20.0f32;
        let n_white = ((avail.width() / white_w) as i32).max(7);
        let start = (kb_base - 12).max(0);
        let rect = Rect::from_min_size(avail.min, vec2(n_white as f32 * white_w, avail.height().min(78.0)));
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let is_black = |m: i32| matches!(m.rem_euclid(12), 1 | 3 | 6 | 8 | 10);
        let mut whites = Vec::new();
        let mut m = start;
        while whites.len() < n_white as usize {
            if !is_black(m) {
                whites.push(m);
            }
            m += 1;
        }
        let key_rect = |m: i32| -> Option<Rect> {
            if is_black(m) {
                let wi = whites.iter().position(|w| *w == m - 1)?;
                let x = rect.left() + (wi as f32 + 1.0) * white_w - white_w * 0.32;
                Some(Rect::from_min_size(pos2(x, rect.top()), vec2(white_w * 0.64, rect.height() * 0.6)))
            } else {
                let wi = whites.iter().position(|w| *w == m)?;
                Some(Rect::from_min_size(pos2(rect.left() + wi as f32 * white_w, rect.top()), vec2(white_w - 1.0, rect.height())))
            }
        };
        let held = app.held_keys.clone();
        let mut hit: Option<i32> = None;
        let pointer = resp.interact_pointer_pos();
        for pass in 0..2 {
            for m in start..=*whites.last().unwrap_or(&start) {
                if is_black(m) != (pass == 1) {
                    continue;
                }
                let Some(r) = key_rect(m) else { continue };
                let mut fill = if pass == 1 { Color32::from_rgb(30, 30, 38) } else { Color32::from_rgb(220, 222, 230) };
                if m == root_key {
                    fill = pal::target();
                }
                if held.contains(&m) {
                    fill = pal::accent();
                }
                painter.rect_filled(r, 2.0, fill);
                painter.rect_stroke(r, 2.0, Stroke::new(1.0, pal::dk(60, 60, 70)), egui::StrokeKind::Inside);
                if m % 12 == 0 && pass == 0 {
                    painter.text(pos2(r.center().x, r.bottom() - 4.0), egui::Align2::CENTER_BOTTOM, app.convention.midi_to_name(m), egui::FontId::proportional(9.0), Color32::from_rgb(70, 70, 80));
                }
                if let Some(p) = pointer {
                    if r.contains(p) {
                        hit = Some(m); // black keys are drawn last so they win
                    }
                }
            }
        }
        if resp.is_pointer_button_down_on() {
            if let Some(m) = hit {
                if app.held_keys.last() != Some(&m) {
                    app.held_keys.retain(|k| *k != m);
                    app.audition_note(m);
                    app.held_keys.push(m);
                }
            }
        } else if !app.keyboard_enabled || ui.input(|i| !i.pointer.any_down()) {
            // mouse-held keys clear on release (computer keys handled above)
            if ui.input(|i| i.pointer.any_released()) {
                app.held_keys.clear();
            }
        }
    });
}
