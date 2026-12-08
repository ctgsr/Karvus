use super::theme::*;
use crate::dsp::effects::{ParamDesc, PK};
use egui::{RichText, Ui};

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).strong().color(ACCENT).size(14.0));
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(BG_RAISED)
        .corner_radius(6.0)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Combo box over a list of labels; returns true if changed.
pub fn combo(ui: &mut Ui, id: &str, current: &mut usize, labels: &[&str]) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt(id)
        .selected_text(labels.get(*current).copied().unwrap_or("?"))
        .width(ui.available_width().min(260.0))
        .show_ui(ui, |ui| {
            for (i, l) in labels.iter().enumerate() {
                if ui.selectable_value(current, i, *l).changed() {
                    changed = true;
                }
            }
        });
    changed
}

/// Generic editor for one built-in effect parameter.
pub fn param(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, d: &ParamDesc, v: &mut f32) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_sized([118.0, 18.0], egui::Label::new(RichText::new(d.name).color(TEXT_DIM)).truncate());
        match d.kind {
            PK::Lin(unit) | PK::Log(unit) => {
                let log = matches!(d.kind, PK::Log(_));
                let mut s = egui::Slider::new(v, d.min..=d.max).logarithmic(log).suffix(if unit.is_empty() { String::new() } else { format!(" {unit}") });
                if log {
                    s = s.smallest_positive(0.01);
                }
                changed |= ui.add(s).changed();
            }
            PK::Int => {
                let mut i = v.round() as i32;
                if ui.add(egui::Slider::new(&mut i, d.min as i32..=d.max as i32)).changed() {
                    *v = i as f32;
                    changed = true;
                }
            }
            PK::Choice(opts) => {
                let mut i = v.round() as usize;
                ui.push_id(&id, |ui| {
                    if combo(ui, "c", &mut i, opts) {
                        *v = i as f32;
                        changed = true;
                    }
                });
            }
            PK::Toggle => {
                let mut b = *v > 0.5;
                if ui.checkbox(&mut b, "").changed() {
                    *v = if b { 1.0 } else { 0.0 };
                    changed = true;
                }
            }
        }
        if ui.small_button("r").on_hover_text("Reset").clicked() {
            *v = d.default;
            changed = true;
        }
    });
    changed
}

/// Rotary knob: drag up/down (Shift = fine), double-click resets, wheel nudges.
/// `log` maps the range logarithmically (min must be > 0 for that).
pub fn knob(ui: &mut Ui, v: &mut f64, min: f64, max: f64, default: f64, log: bool, label: &str, fmt: impl Fn(f64) -> String) -> egui::Response {
    use egui::{pos2, vec2, Sense, Stroke};
    let size = vec2(54.0, 66.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let to_t = |x: f64| -> f64 {
        if log {
            let (a, b) = (min.max(1e-6).ln(), max.ln());
            ((x.max(min.max(1e-6)).ln() - a) / (b - a)).clamp(0.0, 1.0)
        } else {
            ((x - min) / (max - min)).clamp(0.0, 1.0)
        }
    };
    let from_t = |t: f64| -> f64 {
        let t = t.clamp(0.0, 1.0);
        if log {
            let (a, b) = (min.max(1e-6).ln(), max.ln());
            (a + (b - a) * t).exp()
        } else {
            min + (max - min) * t
        }
    };
    let mut t = to_t(*v);
    if resp.dragged() {
        let fine = ui.input(|i| i.modifiers.shift);
        let d = -resp.drag_delta().y as f64 / if fine { 900.0 } else { 180.0 };
        t = (t + d).clamp(0.0, 1.0);
        *v = from_t(t);
        resp.mark_changed();
    }
    if resp.hovered() {
        let s = ui.input(|i| i.smooth_scroll_delta.y);
        if s != 0.0 {
            t = (t + s as f64 / 1500.0).clamp(0.0, 1.0);
            *v = from_t(t);
            resp.mark_changed();
        }
    }
    if resp.double_clicked() {
        *v = default;
        t = to_t(*v);
        resp.mark_changed();
    }
    let p = ui.painter();
    let c = pos2(rect.center().x, rect.top() + 22.0);
    let r = 17.0;
    let a0 = std::f32::consts::PI * 0.75;
    let sweep = std::f32::consts::PI * 1.5;
    let arc = |from: f32, to: f32, col: egui::Color32, w: f32| {
        let n = 28;
        let pts: Vec<egui::Pos2> = (0..=n).map(|i| {
            let a = from + (to - from) * i as f32 / n as f32;
            c + vec2(a.cos(), a.sin()) * r
        }).collect();
        p.add(egui::Shape::line(pts, Stroke::new(w, col)));
    };
    arc(a0, a0 + sweep, BG_DEEP, 4.0);
    // bipolar knobs (range around 0) fill from the centre
    let zero_t = if min < 0.0 && max > 0.0 && !log { to_t(0.0) as f32 } else { 0.0 };
    let (fa, fb) = (a0 + sweep * zero_t.min(t as f32), a0 + sweep * zero_t.max(t as f32));
    let col = if resp.hovered() || resp.dragged() { egui::Color32::from_rgb(255, 120, 180) } else { ACCENT };
    arc(fa, fb, col, 4.0);
    p.circle_filled(c, r - 5.0, BG_RAISED);
    let a = a0 + sweep * t as f32;
    p.line_segment([c + vec2(a.cos(), a.sin()) * 4.0, c + vec2(a.cos(), a.sin()) * (r - 5.0)], Stroke::new(2.0, egui::Color32::WHITE));
    p.text(pos2(c.x, rect.top() + 44.0), egui::Align2::CENTER_CENTER, fmt(*v), egui::FontId::monospace(10.0), egui::Color32::WHITE);
    p.text(pos2(c.x, rect.top() + 57.0), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(10.0), TEXT_DIM);
    resp.on_hover_text(format!("{label}: {}\nDrag up/down (Shift = fine), wheel, double-click = reset", fmt(*v)))
}
