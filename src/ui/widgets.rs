use crate::ui::HintExt as _;
use super::theme::*;
use crate::dsp::effects::{ParamDesc, PK};
use egui::{RichText, Ui};

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).strong().color(pal::section()).size(ts(14.0)));
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(pal::card())
        .corner_radius(cr(6.0))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A label cut short so that `room` points are left in the row for what comes after it. (A
/// plain truncated label takes the whole row, and widgets after it widen the panel.)
pub fn label_leaving(ui: &mut Ui, room: f32, label: egui::Label) -> egui::Response {
    let w = (ui.available_width() - ts(room)).max(24.0);
    ui.scope(|ui| {
        ui.set_max_width(w);
        ui.add(label.truncate())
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
        ui.add_sized([118.0, 18.0], egui::Label::new(RichText::new(d.name).color(pal::text_dim())).truncate());
        match d.kind {
            PK::Lin(unit) | PK::Log(unit) => {
                let log = matches!(d.kind, PK::Log(_));
                let mut s = egui::Slider::new(v, d.min..=d.max).logarithmic(log).suffix(if unit.is_empty() { String::new() } else { format!(" {unit}") });
                if log {
                    s = s.smallest_positive(0.01);
                }
                changed |= ui.add(s).changed();
            }
            PK::Shown(show) => {
                changed |= ui.add(egui::Slider::new(v, d.min..=d.max).custom_formatter(move |x, _| show(x as f32))).changed();
            }
            PK::Int => {
                let mut i = v.round() as i32;
                if ui.add(egui::Slider::new(&mut i, d.min as i32..=d.max as i32)).changed() {
                    *v = i as f32;
                    changed = true;
                }
            }
            PK::Text(show) => {
                // whole numbers, shown in the parameter's own words
                let mut i = v.round() as i32;
                if ui.add(egui::Slider::new(&mut i, d.min as i32..=d.max as i32).custom_formatter(move |x, _| show(x as f32))).changed() {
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
        if reset_button(ui, *v != d.default).clicked() {
            *v = d.default;
            changed = true;
        }
    });
    changed
}

/// A small painted "reset to default" button (a turning arrow); dim when the value is the
/// default already.
pub fn reset_button(ui: &mut Ui, differs: bool) -> egui::Response {
    use egui::{pos2, vec2, Sense, Stroke};
    let (rect, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    let col = if resp.hovered() { pal::accent() } else if differs { pal::text_dim() } else { pal::text_dim().gamma_multiply(0.4) };
    let c = rect.center();
    let r = 4.5;
    // three quarters of a circle, from the top round anticlockwise to the right
    let pts: Vec<egui::Pos2> = (0..=18).map(|i| {
        let a = -std::f32::consts::FRAC_PI_2 - i as f32 / 18.0 * 1.5 * std::f32::consts::PI;
        pos2(c.x + r * a.cos(), c.y + r * a.sin())
    }).collect();
    let p = ui.painter();
    p.add(egui::Shape::line(pts, Stroke::new(lw(1.4), col)));
    // the arrowhead at the top end, pointing right
    let tip = pos2(c.x + 2.6, c.y - r);
    p.add(egui::Shape::convex_polygon(vec![tip, pos2(tip.x - 3.2, tip.y - 2.6), pos2(tip.x - 3.2, tip.y + 2.6)], col, Stroke::NONE));
    resp.hint("Reset to the default")
}

/// Rotary knob: drag up/down (Shift = fine), double-click resets, wheel nudges.
/// `log` maps the range logarithmically (min must be > 0 for that).
pub fn knob(ui: &mut Ui, v: &mut f64, min: f64, max: f64, default: f64, log: bool, label: &str, fmt: impl Fn(f64) -> String) -> egui::Response {
    use egui::{pos2, vec2, Sense, Stroke};
    // larger labels move down and take more room
    let room = label_room();
    let (y_value, y_label) = (32.0 + 12.0 * room, 32.0 + 25.0 * room);
    let size = vec2(54.0 * room, 32.0 + 34.0 * room);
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
    // The position while a gesture runs, kept unrounded: the caller may round the value (integer
    // and choice parameters), which would swallow every small step of a drag or scroll.
    let mem = resp.id.with("knob_pos");
    let now = ui.input(|i| i.time);
    let held: Option<(f64, f64)> = ui.data(|m| m.get_temp(mem));
    let mut pos = match held {
        Some((p, at)) if resp.dragged() || (resp.hovered() && now - at < 0.4) => p,
        _ => t,
    };
    let mut moved = false;
    if resp.dragged() {
        let fine = ui.input(|i| i.modifiers.shift);
        pos += -resp.drag_delta().y as f64 / if fine { 900.0 } else { 180.0 };
        moved = true;
    }
    // no mouse wheel: scrolling a panel past a knob must not turn it
    if moved {
        pos = pos.clamp(0.0, 1.0);
        *v = from_t(pos);
        t = pos;
        resp.mark_changed();
        ui.data_mut(|m| m.insert_temp(mem, (pos, now)));
    } else if held.is_some() && !resp.dragged() && !resp.hovered() {
        ui.data_mut(|m| m.remove::<(f64, f64)>(mem));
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
    // bipolar knobs (range around 0) fill from the centre
    let zero_t = if min < 0.0 && max > 0.0 && !log { to_t(0.0) as f32 } else { 0.0 };
    let col = if resp.hovered() || resp.dragged() { pal::knob_hover() } else { pal::knob_value() };
    let shape = super::parts::Knob { centre: c, radius: r, from: a0, to: a0 + sweep, zero: zero_t, t: t as f32, value: col };
    if !shape.draw(p, current().style.knob) {
        arc(a0, a0 + sweep, pal::knob_track(), 4.0);
        arc(a0 + sweep * zero_t.min(t as f32), a0 + sweep * zero_t.max(t as f32), col, 4.0);
        p.circle_filled(c, r - 5.0, pal::knob_body());
        let a = a0 + sweep * t as f32;
        p.line_segment([c + vec2(a.cos(), a.sin()) * 4.0, c + vec2(a.cos(), a.sin()) * (r - 5.0)], Stroke::new(lw(2.0), pal::knob_pointer()));
    }
    p.text(pos2(c.x, rect.top() + y_value), egui::Align2::CENTER_CENTER, fmt(*v), fmono(10.0), pal::knob_text());
    p.text(pos2(c.x, rect.top() + y_label), egui::Align2::CENTER_CENTER, label, fid(10.0), pal::knob_label());
    resp.hint(format!("{label}: {}\nDrag up/down (Shift = fine), double-click = reset", fmt(*v)))
}

/// Drag to reorder a row or column of items. Give each item's response (it must sense
/// drags) to `item`, in order, then call `finish`: it draws where the dragged item would
/// land and, on release, returns (from, to) as indices into the list (to: the item's index
/// after the move).
pub struct Reorder {
    rects: Vec<egui::Rect>,
    dragging: Option<usize>,
    dropped: Option<usize>,
    vertical: bool,
}

impl Reorder {
    pub fn new(vertical: bool) -> Self {
        Self { rects: Vec::new(), dragging: None, dropped: None, vertical }
    }

    pub fn item(&mut self, resp: &egui::Response) {
        let i = self.rects.len();
        self.rects.push(resp.rect);
        if resp.dragged() {
            self.dragging = Some(i);
            resp.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if resp.hovered() {
            resp.ctx.set_cursor_icon(egui::CursorIcon::Grab);
        }
        if resp.drag_stopped() {
            self.dropped = Some(i);
        }
    }

    pub fn finish(self, ui: &Ui) -> Option<(usize, usize)> {
        let from = self.dropped.or(self.dragging)?;
        let pos = ui.input(|i| i.pointer.latest_pos())?;
        let along = |p: egui::Pos2| if self.vertical { p.y } else { p.x };
        let others: Vec<egui::Rect> = self.rects.iter().enumerate().filter(|(j, _)| *j != from).map(|(_, r)| *r).collect();
        let to = others.iter().filter(|r| along(r.center()) < along(pos)).count();
        if self.dropped.is_none() && to != from {
            // a line in the gap the item would go into
            let at = match (to.checked_sub(1).and_then(|k| others.get(k)), others.get(to)) {
                (Some(a), Some(b)) => (along(a.max) + along(b.min)) * 0.5,
                (None, Some(b)) => along(b.min) - 1.0,
                (Some(a), None) => along(a.max) + 1.0,
                (None, None) => return None,
            };
            let r = self.rects[from];
            let stroke = egui::Stroke::new(lw(2.0), pal::accent());
            let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::NULL.with("reorder")));
            if self.vertical {
                p.line_segment([egui::pos2(r.left(), at), egui::pos2(r.right(), at)], stroke);
            } else {
                p.line_segment([egui::pos2(at, r.top()), egui::pos2(at, r.bottom())], stroke);
            }
        }
        self.dropped.map(|_| (from, to)).filter(|(a, b)| a != b)
    }
}

/// Move `v[from]` so it ends up at index `to`.
pub fn move_item<T>(v: &mut Vec<T>, from: usize, to: usize) {
    if from < v.len() {
        let x = v.remove(from);
        v.insert(to.min(v.len()), x);
    }
}

/// A row you can drag (the payload goes to drop targets, as `Ui::dnd_drag_source`) that
/// also takes clicks and right-clicks.
/// (egui's own senses drags only, so a click or a right-click never reaches the row.)
pub fn drag_source<P: std::any::Any + Send + Sync, R>(ui: &mut Ui, id: egui::Id, payload: P, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    if ui.ctx().is_being_dragged(id) {
        // follows the pointer, drawn above everything (as egui does it)
        egui::DragAndDrop::set_payload(ui.ctx(), payload);
        let layer = egui::LayerId::new(egui::Order::Tooltip, id);
        let egui::InnerResponse { inner, response } = ui.scope_builder(egui::UiBuilder::new().layer_id(layer), add);
        if let Some(p) = ui.ctx().pointer_interact_pos() {
            ui.ctx().transform_layer_shapes(layer, egui::emath::TSTransform::from_translation(p - response.rect.center()));
        }
        egui::InnerResponse::new(inner, response)
    } else {
        let egui::InnerResponse { inner, response } = ui.scope(add);
        let r = ui.interact(response.rect, id, egui::Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Grab);
        egui::InnerResponse::new(inner, r | response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2, Event, PointerButton, RawInput, Rect};

    /// Dragging the first of three items past the third moves it to the end.
    #[test]
    fn reorder_drag() {
        let ctx = egui::Context::default();
        let mut items = vec!["a", "b", "c"];
        let mut t = 0.0;
        let mut frame = |events: Vec<Event>, items: &mut Vec<&str>| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 300.0))), time: Some(t), events, ..Default::default() };
            let mut moved = None;
            let _ = ctx.run_ui(input, |ui| {
                let mut r = Reorder::new(true);
                for (i, it) in items.iter().enumerate() {
                    let resp = ui.add(egui::Button::new(*it).min_size(vec2(100.0, 20.0)).sense(egui::Sense::click_and_drag()));
                    let _ = i;
                    r.item(&resp);
                }
                moved = r.finish(ui);
            });
            if let Some((a, b)) = moved {
                move_item(items, a, b);
            }
        };
        frame(vec![], &mut items);
        // buttons are ~20 px tall with spacing: item centres near y 10, 34, 58
        let (from, to) = (pos2(50.0, 10.0), pos2(50.0, 75.0));
        frame(vec![Event::PointerMoved(from)], &mut items);
        frame(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }], &mut items);
        for k in 1..=6 {
            frame(vec![Event::PointerMoved(from + (to - from) * (k as f32 / 6.0))], &mut items);
        }
        frame(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }], &mut items);
        frame(vec![], &mut items);
        assert_eq!(items, vec!["b", "c", "a"]);
    }

    /// A slow drag on an integer knob (the caller rounds every frame) still walks through its
    /// steps: 2 px per frame used to round back to where it started.
    #[test]
    fn integer_knob_slow_drag() {
        let ctx = egui::Context::default();
        let mut v = 0.0f64;
        let mut t = 0.0;
        let mut frame = |events: Vec<Event>, v: &mut f64| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 300.0))), time: Some(t), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let mut x = *v;
                if knob(ui, &mut x, 0.0, 2.0, 0.0, false, "Mode", |x| format!("{x}")).changed() {
                    *v = x.round();
                }
            });
        };
        frame(vec![], &mut v);
        let at = pos2(27.0, 22.0);
        frame(vec![Event::PointerMoved(at)], &mut v);
        frame(vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }], &mut v);
        let mut seen = vec![];
        for k in 1..=100 {
            frame(vec![Event::PointerMoved(at - vec2(0.0, 2.0 * k as f32))], &mut v);
            if seen.last() != Some(&v) {
                seen.push(v);
            }
        }
        frame(vec![Event::PointerButton { pos: at - vec2(0.0, 200.0), button: PointerButton::Primary, pressed: false, modifiers: Default::default() }], &mut v);
        assert_eq!(seen, vec![0.0, 1.0, 2.0]);
    }

    /// A drag-source row still takes a click and a right-click (file and bin menus).
    #[test]
    fn drag_source_takes_clicks() {
        use egui::{pos2, vec2, Event, PointerButton, RawInput, Rect};
        let ctx = egui::Context::default();
        let mut rect = Rect::NOTHING;
        let (mut clicked, mut right) = (false, false);
        let at = pos2(40.0, 15.0);
        let frames: Vec<Vec<Event>> = vec![
            vec![],
            vec![Event::PointerMoved(at)],
            vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }],
            vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }],
            vec![Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed: true, modifiers: Default::default() }],
            vec![Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed: false, modifiers: Default::default() }],
        ];
        for (f, events) in frames.into_iter().enumerate() {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))), time: Some(f as f64 / 60.0), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let r = super::drag_source(ui, egui::Id::NULL.with("row"), 7u32, |ui| ui.label("a file.wav")).response;
                rect = r.rect;
                clicked |= r.clicked();
                right |= r.secondary_clicked();
            });
        }
        assert!(rect.contains(at), "{rect:?}");
        assert!(clicked, "a click registers");
        assert!(right, "a right-click registers");
        // dragging carries the payload
        let mut carried = false;
        let mut evs = vec![vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }]];
        for i in 1..=6 {
            evs.push(vec![Event::PointerMoved(at + vec2(0.0, 12.0 * i as f32))]);
        }
        for (f, events) in evs.into_iter().enumerate() {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0))), time: Some(1.0 + f as f64 / 60.0), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let _ = super::drag_source(ui, egui::Id::NULL.with("row"), 7u32, |ui| ui.label("a file.wav"));
            });
            carried |= egui::DragAndDrop::payload::<u32>(&ctx).is_some_and(|p| *p == 7);
        }
        assert!(carried, "the drag carries its payload");
    }
}
