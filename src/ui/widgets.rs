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
    reset_button_to(ui, differs, "Reset to the default")
}

/// The same with its own words.
pub fn reset_button_to(ui: &mut Ui, differs: bool, hint: &str) -> egui::Response {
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
    resp.hint(hint)
}

/// A number out of a knob's text: the value, what its unit multiplies by (if it has one that
/// comes in sizes: Hz / kHz, ms / s) and its decimals. "L30" is -30, "R30" 30, "C" 0.
fn read_number(text: &str) -> Option<(f64, Option<f64>, i32)> {
    let t: String = text.trim().to_lowercase().replace(['−', '–'], "-").replace(',', ".").replace('±', "");
    let (sign, t) = match t.as_bytes() {
        b"c" => return Some((0.0, None, 0)),
        [b'l', d, ..] if d.is_ascii_digit() => (-1.0, &t[1..]),
        [b'r', d, ..] if d.is_ascii_digit() => (1.0, &t[1..]),
        _ => (1.0, t.trim_start_matches(['×', ' '])),
    };
    let n = t.char_indices().take_while(|(i, c)| c.is_ascii_digit() || *c == '.' || (*i == 0 && matches!(c, '+' | '-'))).count();
    let (num, unit) = t.split_at(n);
    let v: f64 = num.parse().ok()?;
    let mult = match unit.trim() {
        "khz" | "k" => Some(1000.0),
        "hz" => Some(1.0),
        "s" | "sec" => Some(1000.0),
        "ms" => Some(1.0),
        _ => None,
    };
    Some((sign * v, mult, num.split_once('.').map_or(0, |d| d.1.len() as i32)))
}

/// What a typed text means on a knob that shows its values with `fmt`: "50%", "-6 dB", "1.2 s",
/// "2.5k", "L30", "off". Without a unit it is read in the one shown now, or the one that fits.
fn typed_value(text: &str, now: f64, min: f64, max: f64, from_t: &dyn Fn(f64) -> f64, fmt: &dyn Fn(f64) -> String) -> Option<f64> {
    let shown = |v: f64| read_number(&fmt(v)).map(|(n, m, d)| (n * m.unwrap_or(1.0), m.unwrap_or(1.0), d));
    if let Some((n, unit, _)) = read_number(text).filter(|n| n.0.is_finite()) {
        let probes: Vec<(f64, f64, f64, i32)> = [1.0, 0.9, 0.75, 0.6, 0.4, 0.25, 0.1].iter().filter_map(|t| shown(from_t(*t)).map(|(n, m, d)| (from_t(*t), n, m, d))).collect();
        if probes.len() >= 2 {
            // most texts show the value times something: then what was typed counts in full
            let scale = [1.0, 100.0, 1000.0, 10.0, 0.1, 0.01, 0.001, -1.0, -100.0].into_iter().find(|s| probes.iter().all(|(v, n, m, d)| (n - s * v).abs() <= 0.51 * 0.1f64.powi(*d) * m + 1e-6 * n.abs() + 1e-9));
            let find = |n: f64| -> Option<f64> {
                if let Some(s) = scale {
                    // (a "-" that is only part of the text)
                    return Some(if s < 0.0 { n.abs() / s.abs() } else { n / s });
                }
                // else look for the place that shows it
                let g = |t: f64| shown(from_t(t)).map(|x| x.0);
                let (a, b) = (g(1e-3).or(g(0.1))?, g(1.0)?);
                if n < a.min(b) || n > a.max(b) {
                    return None;
                }
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..50 {
                    let mid = 0.5 * (lo + hi);
                    if (g(mid)? < n) == (a < b) { lo = mid } else { hi = mid }
                }
                Some(from_t(0.5 * (lo + hi)))
            };
            let units = match unit {
                Some(u) => vec![u],
                None => {
                    let mut u = vec![shown(now).map_or(1.0, |x| x.1)];
                    u.extend(probes.iter().map(|p| p.2));
                    u
                }
            };
            let fits: Vec<f64> = units.iter().filter_map(|u| find(n * u)).collect();
            if let Some(v) = fits.iter().find(|v| (min..=max).contains(*v)).or(fits.first()) {
                return Some(v.clamp(min, max));
            }
        }
    }
    // a word or a note: the first place that shows it
    let t = text.trim().to_lowercase();
    let at = |ok: &dyn Fn(&str) -> bool| (0..=2000).map(|i| from_t(i as f64 / 2000.0)).find(|v| ok(&fmt(*v).trim().to_lowercase()));
    if t.is_empty() { None } else { at(&|x| x == t).or_else(|| at(&|x| x.starts_with(&t))) }
}

fn type_id(knob: egui::Id, what: &str) -> egui::Id {
    knob.with(("type_a_value", what))
}

/// A box to type a knob's value into, for the knob's right-click menu.
fn value_box(ui: &mut Ui, knob: egui::Id) {
    let id = type_id(knob, "text");
    let Some(mut text) = ui.data(|d| d.get_temp::<String>(id)) else { return };
    let mut out = egui::TextEdit::singleline(&mut text).desired_width(110.0).show(ui);
    if ui.data_mut(|d| d.remove_temp::<bool>(type_id(knob, "fresh"))).is_some() {
        // ready to type over
        out.response.request_focus();
        let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()));
        out.state.cursor.set_char_range(Some(all));
        out.state.store(ui.ctx(), out.response.id);
    }
    if out.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        ui.data_mut(|d| d.insert_temp(type_id(knob, "done"), text.clone()));
        ui.close();
    }
    ui.data_mut(|d| d.insert_temp(id, text));
}

/// A knob's right-click menu with more in it than the box for its value.
pub fn knob_menu(resp: &egui::Response, more: impl FnOnce(&mut Ui)) {
    // (tells the knob not to show its own)
    resp.ctx.data_mut(|d| d.insert_temp(type_id(resp.id, "own"), true));
    egui::Popup::context_menu(resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        value_box(ui, resp.id);
        ui.separator();
        more(ui);
    });
}

/// Right-click on a knob: type its value. True when `v` was set.
pub fn type_in(ui: &Ui, resp: &egui::Response, v: &mut f64, min: f64, max: f64, from_t: &dyn Fn(f64) -> f64, fmt: &dyn Fn(f64) -> String) -> bool {
    if resp.secondary_clicked() {
        ui.data_mut(|d| {
            d.insert_temp(type_id(resp.id, "text"), fmt(*v));
            d.insert_temp(type_id(resp.id, "fresh"), true);
        });
    }
    if !ui.data(|d| d.get_temp::<bool>(type_id(resp.id, "own"))).unwrap_or(false) {
        egui::Popup::context_menu(resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| value_box(ui, resp.id));
    }
    let done: Option<String> = ui.data_mut(|d| d.remove_temp(type_id(resp.id, "done")));
    match done.and_then(|t| typed_value(&t, *v, min, max, from_t, fmt)) {
        Some(x) => {
            *v = x;
            true
        }
        None => false,
    }
}

thread_local! {
    static BARS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The size of a knob drawn as a bar.
pub const BAR: egui::Vec2 = egui::vec2(46.0, 26.0);

/// Knobs drawn in `add` are small bars (`BAR`) that work the same: for low or narrow panels.
pub fn bars<R>(add: impl FnOnce() -> R) -> R {
    let was = BARS.replace(true);
    let r = add();
    BARS.set(was);
    r
}

/// Rotary knob: drag up/down (Shift = fine), double-click resets, right-click types a value.
/// `log` maps the range logarithmically (min must be > 0 for that).
pub fn knob(ui: &mut Ui, v: &mut f64, min: f64, max: f64, default: f64, log: bool, label: &str, fmt: impl Fn(f64) -> String) -> egui::Response {
    use egui::{pos2, vec2, Sense, Stroke};
    // larger labels move down and take more room
    let room = label_room();
    let (y_value, y_label) = (32.0 + 12.0 * room, 32.0 + 25.0 * room);
    let bar = BARS.get();
    let size = if bar { BAR * room } else { vec2(54.0 * room, 32.0 + 34.0 * room) };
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
    if type_in(ui, &resp, v, min, max, &from_t, &fmt) {
        t = to_t(*v);
        resp.mark_changed();
    }
    let p = ui.painter();
    if bar {
        let on = resp.hovered() || resp.dragged();
        p.rect_filled(rect, cr(3.0), pal::knob_track());
        let zero = if min < 0.0 && max > 0.0 && !log { to_t(0.0) as f32 } else { 0.0 };
        let x = |t: f32| rect.left() + t * rect.width();
        let line = egui::Rect::from_min_max(pos2(x(zero.min(t as f32)), rect.bottom() - 2.5), pos2(x(zero.max(t as f32)), rect.bottom()));
        p.rect_filled(line, 0.0, if on { pal::knob_hover() } else { pal::knob_value() });
        // (clipped: a long value must not run into its neighbour)
        let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
        p.text(pos2(rect.center().x, rect.top() + 7.5 * room), egui::Align2::CENTER_CENTER, fmt(*v), fmono(9.5), pal::knob_text());
        p.text(pos2(rect.center().x, rect.top() + 17.5 * room), egui::Align2::CENTER_CENTER, label, fid(8.5), pal::knob_label());
        return resp.hint(format!("{label}: {}\nDrag up/down (Shift = fine), double-click = reset, right-click = type a value", fmt(*v)));
    }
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
    resp.hint(format!("{label}: {}\nDrag up/down (Shift = fine), double-click = reset, right-click = type a value", fmt(*v)))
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

/// What is dropped on a widget, if it is a `P`. (egui's `dnd_release_payload` throws away what is of
/// another kind, so a place that takes several kinds only ever got the first it asked for.)
pub fn dropped<P: std::any::Any + Send + Sync>(r: &egui::Response) -> Option<std::sync::Arc<P>> {
    egui::DragAndDrop::has_payload_of_type::<P>(&r.ctx).then(|| r.dnd_release_payload::<P>()).flatten()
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

    /// A place that takes several kinds of things gets each of them.
    #[test]
    fn drops_of_every_kind() {
        for kind in 0..3 {
            let ctx = egui::Context::default();
            let mut got = Vec::new();
            let mut t = 0.0;
            let mut frame = |events: Vec<Event>| {
                t += 1.0 / 60.0;
                let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 300.0))), time: Some(t), events, ..Default::default() };
                let _ = ctx.run_ui(input, |ui| {
                    let to = ui.interact(Rect::from_min_size(pos2(100.0, 100.0), vec2(200.0, 200.0)), egui::Id::NULL.with("to"), egui::Sense::click_and_drag());
                    let id = egui::Id::NULL.with("row");
                    match kind {
                        0 => drop(super::drag_source(ui, id, std::path::PathBuf::from("a.wav"), |ui| ui.label("a row"))),
                        1 => drop(super::drag_source(ui, id, crate::daw::samples::SampleDrag(5), |ui| ui.label("a row"))),
                        _ => drop(super::drag_source(ui, id, crate::daw::PatternDrag(6), |ui| ui.label("a row"))),
                    }
                    got.extend(super::dropped::<std::path::PathBuf>(&to).map(|_| 0));
                    got.extend(super::dropped::<crate::daw::samples::SampleDrag>(&to).map(|_| 1));
                    got.extend(super::dropped::<crate::daw::PatternDrag>(&to).map(|_| 2));
                });
            };
            let press = |p, pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            let (a, b) = (pos2(15.0, 8.0), pos2(200.0, 200.0));
            frame(vec![]);
            frame(vec![Event::PointerMoved(a)]);
            frame(vec![press(a, true)]);
            frame(vec![Event::PointerMoved(pos2(100.0, 100.0))]);
            frame(vec![Event::PointerMoved(b)]);
            frame(vec![press(b, false)]);
            assert_eq!(got, [kind]);
        }
    }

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

    /// What people type at a knob, in the ways knobs show their values.
    #[test]
    fn typed_values() {
        let lin = |a: f64, b: f64| move |t: f64| a + (b - a) * t;
        let log = |a: f64, b: f64| move |t: f64| (a.ln() + (b.ln() - a.ln()) * t).exp();
        let near = |got: Option<f64>, want: f64, what: &str| assert!(got.is_some_and(|g| (g - want).abs() < 1e-6 * want.abs().max(1.0)), "{what}: {got:?}, not {want}");
        let pct = |v: f64| format!("{:.0}%", v * 100.0);
        for (t, want) in [("50", 0.5), ("33.3%", 0.333), ("250", 1.0), ("0", 0.0)] {
            near(typed_value(t, 0.0, 0.0, 1.0, &lin(0.0, 1.0), &pct), want, t);
        }
        let db = |v: f64| format!("{v:+.1}dB");
        for (t, want) in [("-6", -6.0), ("-6.25 dB", -6.25), ("3,5", 3.5), ("+99", 12.0)] {
            near(typed_value(t, 0.0, -48.0, 12.0, &lin(-48.0, 12.0), &db), want, t);
        }
        let hz = |v: f64| if v < 1000.0 { format!("{v:.0} Hz") } else { format!("{:.2} kHz", v / 1000.0) };
        for (t, now, want) in [("800", 20000.0, 800.0), ("2.5", 20000.0, 2500.0), ("2.5k", 300.0, 2500.0), ("440 hz", 9000.0, 440.0), ("90", 300.0, 90.0)] {
            near(typed_value(t, now, 20.0, 20000.0, &log(20.0, 20000.0), &hz), want, t);
        }
        let ms = |v: f64| if v < 1000.0 { format!("{v:.0}ms") } else { format!("{:.2}s", v / 1000.0) };
        for (t, want) in [("250", 250.0), ("1.2 s", 1200.0), ("0", 0.1)] {
            near(typed_value(t, 40.0, 0.1, 10000.0, &log(0.1, 10000.0), &ms), want, t);
        }
        let secs = |v: f64| if v < 1.0 { format!("{:.0} ms", v * 1000.0) } else { format!("{v:.2} s") };
        near(typed_value("1.5 s", 0.2, 0.0, 4.0, &lin(0.0, 4.0), &secs), 1.5, "seconds");
        let pan = |v: f64| if v.abs() < 0.01 { "C".into() } else if v < 0.0 { format!("L{:.0}", -v * 100.0) } else { format!("R{:.0}", v * 100.0) };
        for (t, want) in [("L30", -0.3), ("R45", 0.45), ("c", 0.0), ("-20", -0.2)] {
            near(typed_value(t, 0.0, -1.0, 1.0, &lin(-1.0, 1.0), &pan), want, t);
        }
        // a minus that is only written, a curved scale, words
        near(typed_value("6", 0.0, 0.0, 24.0, &lin(0.0, 24.0), &|v| format!("-{v:.1}dB")), 6.0, "minus");
        let curved = typed_value("400", 0.0, 0.0, 1.0, &lin(0.0, 1.0), &|t| format!("{:.1} ms", 1000.0 * t * t)).unwrap();
        assert!((1000.0 * curved * curved - 400.0).abs() < 0.2, "{curved}");
        let copies = |v: f64| if v < 1.5 { "Off".into() } else { format!("{}", v.round() as i32) };
        near(typed_value("3", 1.0, 1.0, 8.0, &lin(1.0, 8.0), &copies), 3.0, "copies");
        near(typed_value("off", 5.0, 1.0, 8.0, &lin(1.0, 8.0), &copies), 1.0, "off");
        for t in ["", "hello", "nan", "-", "1e999"] {
            let v = typed_value(t, 0.0, 0.0, 1.0, &lin(0.0, 1.0), &pct);
            assert!(v.is_none_or(|v| (0.0..=1.0).contains(&v)), "{t}: {v:?}");
        }
    }

    /// Right-click, type, Enter; also in a menu that holds more. Escape leaves it alone.
    #[test]
    fn right_click_types_a_value() {
        for own in [false, true] {
            let ctx = egui::Context::default();
            let (mut v, mut t) = (0.5f64, 0.0);
            let mut frame = |events: Vec<Event>, v: &mut f64| {
                t += 1.0 / 60.0;
                let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 300.0))), time: Some(t), events, ..Default::default() };
                let _ = ctx.run_ui(input, |ui| {
                    let r = knob(ui, v, 0.0, 1.0, 0.0, false, "K", |v| format!("{:.0}%", v * 100.0));
                    if own {
                        knob_menu(&r, |ui| {
                            let _ = ui.button("More");
                        });
                    }
                });
            };
            let at = pos2(25.0, 25.0);
            let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
            for (typed, end, want) in [("75", egui::Key::Enter, 0.75), ("20", egui::Key::Escape, 0.75), ("12.5 %", egui::Key::Enter, 0.125)] {
                frame(vec![Event::PointerMoved(at)], &mut v);
                for pressed in [true, false] {
                    frame(vec![Event::PointerButton { pos: at, button: PointerButton::Secondary, pressed, modifiers: Default::default() }], &mut v);
                }
                for _ in 0..3 {
                    frame(vec![], &mut v);
                }
                frame(vec![Event::Text(typed.into())], &mut v);
                frame(vec![key(end)], &mut v);
                for _ in 0..3 {
                    frame(vec![], &mut v);
                }
                assert_eq!(v, want, "typed {typed}, own menu: {own}");
            }
        }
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
