//! Values drawn with one stroke: a row of bars, one for each parameter (steps, sliders of an
//! equaliser, the taps of a delay), and curves over levels.

use crate::plugins::builtin::{from_norm, to_norm, value_text, Shared};
use crate::ui::HintExt;
use crate::ui::theme::*;
use eframe::egui::{self, pos2, vec2, Pos2, Rect, Sense, Stroke, Ui};

/// What a row of bars looks like.
pub struct Bars<'a> {
    /// The parameters, left to right.
    pub params: &'a [usize],
    pub height: f32,
    /// What to write under a bar, if anything.
    pub label: &'a dyn Fn(usize) -> String,
    /// The bar that plays now.
    pub now: Option<usize>,
    /// A stronger line before every n-th bar.
    pub every: usize,
}

/// Which bar is under `x`, and the value (0..1) at `y`.
fn at(r: Rect, n: usize, p: Pos2) -> (usize, f64) {
    let k = ((p.x - r.left()) / r.width() * n as f32).floor().clamp(0.0, n as f32 - 1.0) as usize;
    (k, ((r.bottom() - p.y) / r.height()).clamp(0.0, 1.0) as f64)
}

/// Draw over the bars to set them; a right-click or double-click puts one back.
pub fn bars(ui: &mut Ui, sh: &Shared, b: &Bars) {
    let n = b.params.len();
    let w = ui.available_width().clamp(200.0, 760.0);
    let (all, resp) = ui.allocate_exact_size(vec2(w, b.height + 14.0), Sense::click_and_drag());
    let r = Rect::from_min_size(all.min, vec2(w, b.height));
    let id = resp.id.with("last");
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down()) {
        if let Some(p) = resp.interact_pointer_pos() {
            let from: Pos2 = ui.data(|d| d.get_temp(id)).unwrap_or(p);
            let ((a, va), (z, vz)) = (at(r, n, from), at(r, n, p));
            // (a quick stroke skips no bar)
            for k in a.min(z)..=a.max(z) {
                let t = if a == z { 1.0 } else { k.abs_diff(a) as f64 / z.abs_diff(a) as f64 };
                let i = b.params[k];
                let d = &sh.desc.params[i];
                let mut v = from_norm(d, va + (vz - va) * t);
                // a gain close to nothing is nothing
                if d.min < 0.0 && v.abs() < (d.max - d.min) * 0.015 {
                    v = 0.0;
                }
                sh.set(i, v);
            }
            ui.data_mut(|d| d.insert_temp(id, p));
        }
    } else {
        ui.data_mut(|d| d.remove::<Pos2>(id));
    }
    if (resp.secondary_clicked() || resp.double_clicked()) && let Some(p) = resp.interact_pointer_pos() {
        let i = b.params[at(r, n, p).0];
        sh.set(i, sh.desc.params[i].default);
    }
    let g = ui.painter();
    g.rect_filled(r, cr(4.0), pal::graph());
    let over = resp.hover_pos().filter(|p| r.contains(*p)).map(|p| at(r, n, p).0);
    let one = w / n as f32;
    for (k, &i) in b.params.iter().enumerate() {
        let d = &sh.desc.params[i];
        let v = sh.get(i);
        let y = |v: f32| r.bottom() - r.height() * to_norm(d, v) as f32;
        let zero = if d.min < 0.0 && d.max > 0.0 { y(0.0) } else { r.bottom() };
        let x = r.left() + k as f32 * one;
        if b.every > 0 && k % b.every == 0 && k > 0 {
            g.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), pal::graph_grid()));
        }
        let bar = Rect::from_two_pos(pos2(x + 1.0, zero), pos2(x + one - 1.0, y(v)));
        let col = if b.now == Some(k) { pal::target() } else if over == Some(k) { pal::handle() } else { pal::accent() };
        g.rect_filled(bar.expand2(vec2(0.0, 0.5)), cr(1.0), col);
        let text = (b.label)(k);
        if !text.is_empty() {
            g.text(pos2(x + one * 0.5, r.bottom() + 7.0), egui::Align2::CENTER_CENTER, text, fid(9.0), pal::text_dim());
        }
    }
    if let Some(k) = over {
        let d = &sh.desc.params[b.params[k]];
        g.text(pos2(r.left() + 6.0, r.top() + 8.0), egui::Align2::LEFT_CENTER, format!("{}: {}", d.name, value_text(d, sh.get(b.params[k]))), fid(10.0), pal::text());
    }
    resp.hint("Draw over the bars to set them; right-click one to put it back");
}

/// A curve over levels: `xs` are the levels of its points (dB), each a parameter in dB. The
/// dashed line is "as it comes"; `now` a level that plays.
pub fn levels(ui: &mut Ui, sh: &Shared, title: &str, params: &[usize], xs: &[f32], width: f32, now: f32, of: impl Fn(f32) -> f32) {
    const LOW: f32 = -60.0;
    let (r, resp) = ui.allocate_exact_size(vec2(width, 130.0), Sense::click_and_drag());
    let place = |x: f32, y: f32| pos2(r.left() + r.width() * (x - LOW) / -LOW, r.bottom() - r.height() * (y - LOW) / -LOW);
    let id = resp.id.with("point");
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down()) {
        if let Some(p) = resp.interact_pointer_pos() {
            // the point next to where the drag began
            let k: usize = ui.data(|d| d.get_temp(id)).unwrap_or_else(|| (0..xs.len()).min_by(|a, b| (place(xs[*a], 0.0).x - p.x).abs().total_cmp(&(place(xs[*b], 0.0).x - p.x).abs())).unwrap_or(0));
            ui.data_mut(|d| d.insert_temp(id, k));
            sh.set(params[k], LOW * (1.0 - ((r.bottom() - p.y) / r.height()).clamp(0.0, 1.0)));
        }
    } else {
        ui.data_mut(|d| d.remove::<usize>(id));
    }
    if (resp.secondary_clicked() || resp.double_clicked()) && let Some(p) = resp.interact_pointer_pos() {
        let k = (0..xs.len()).min_by(|a, b| (place(xs[*a], 0.0).x - p.x).abs().total_cmp(&(place(xs[*b], 0.0).x - p.x).abs())).unwrap_or(0);
        sh.set(params[k], sh.desc.params[params[k]].default);
    }
    let g = ui.painter_at(r);
    g.rect_filled(r, cr(4.0), pal::graph());
    for db in [-48.0, -36.0, -24.0, -12.0] {
        g.line_segment([place(db, LOW), place(db, 0.0)], Stroke::new(lw(1.0), pal::graph_grid()));
        g.line_segment([place(LOW, db), place(0.0, db)], Stroke::new(lw(1.0), pal::graph_grid()));
    }
    g.extend(egui::Shape::dashed_line(&[place(LOW, LOW), place(0.0, 0.0)], Stroke::new(lw(1.0), pal::graph_strong()), 4.0, 4.0));
    let line: Vec<Pos2> = (0..=60).map(|k| (LOW + k as f32, of(LOW + k as f32).clamp(LOW, 0.0))).map(|(x, y)| place(x, y)).collect();
    g.line(line, Stroke::new(lw(2.0), pal::accent()));
    for (&i, &x) in params.iter().zip(xs) {
        g.circle_filled(place(x, sh.get(i)), 3.5, pal::handle());
    }
    if now > LOW && now < 0.0 {
        g.circle_filled(place(now, of(now).clamp(LOW, 0.0)), 4.0, pal::target());
    }
    g.text(pos2(r.left() + 6.0, r.top() + 8.0), egui::Align2::LEFT_CENTER, title, fid(10.0), pal::text_dim());
    resp.hint("How loud each level becomes: drag a point up to bring quiet parts out, down to hold loud ones; right-click puts one back");
}

/// Bars that stand where one of their values says and are as high as the other: `(place, height)`
/// parameters. Dragging one moves both; places stop at whole steps unless Shift or Alt is held.
pub fn sticks(ui: &mut Ui, sh: &Shared, all: &[(usize, usize)], height: f32) {
    let w = ui.available_width().clamp(200.0, 760.0);
    let (whole, resp) = ui.allocate_exact_size(vec2(w, height + 14.0), Sense::click_and_drag());
    let r = Rect::from_min_size(whole.min + vec2(10.0, 0.0), vec2(w - 20.0, height));
    let place = |k: usize| {
        let (x, y) = all[k];
        pos2(r.left() + r.width() * sh.norm(x) as f32, r.bottom() - 4.0 - (r.height() - 12.0) * sh.norm(y) as f32)
    };
    let nearest = |p: Pos2| {
        // (sideways counts most: they are tall and thin; among equal ones the one at that height)
        (0..all.len()).min_by(|a, b| {
            let far = |k: usize| (place(k).x - p.x).abs() * 4.0 + (place(k).y - p.y).abs();
            far(*a).total_cmp(&far(*b))
        }).unwrap_or(0)
    };
    let id = resp.id.with("stick");
    let mut held: Option<usize> = ui.data(|d| d.get_temp(id));
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down()) {
        if let Some(p) = resp.interact_pointer_pos() {
            let k = *held.get_or_insert_with(|| nearest(ui.input(|i| i.pointer.press_origin()).unwrap_or(p)));
            ui.data_mut(|d| d.insert_temp(id, k));
            if resp.dragged() {
                let (x, y) = all[k];
                let v = from_norm(&sh.desc.params[x], ((p.x - r.left()) / r.width()) as f64);
                sh.set(x, if super::free(ui) { v } else { v.round() });
                sh.set_norm(y, ((r.bottom() - 4.0 - p.y) / (r.height() - 12.0)).clamp(0.0, 1.0) as f64);
            }
        }
    } else if held.take().is_some() {
        ui.data_mut(|d| d.remove::<usize>(id));
    }
    if resp.secondary_clicked() && let Some(p) = resp.interact_pointer_pos() {
        let (x, y) = all[nearest(p)];
        for i in [x, y] {
            sh.set(i, sh.desc.params[i].default);
        }
    }
    let g = ui.painter();
    g.rect_filled(whole.with_max_y(r.bottom()), cr(4.0), pal::graph());
    let d = &sh.desc.params[all[0].0];
    for s in d.min as i32..=d.max as i32 {
        let x = r.left() + r.width() * to_norm(d, s as f32) as f32;
        g.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), if s % 4 == 0 { pal::graph_strong() } else { pal::graph_grid() }));
    }
    let over = held.or(resp.hover_pos().map(nearest));
    for k in 0..all.len() {
        let p = place(k);
        let on = sh.norm(all[k].1) > 0.0;
        let col = if over == Some(k) { pal::handle() } else if on { pal::accent() } else { pal::text_dim() };
        g.line_segment([pos2(p.x, r.bottom()), p], Stroke::new(lw(4.0), col));
        g.circle_filled(p, 4.0, col);
        if on || over == Some(k) {
            g.text(pos2(p.x, r.bottom() + 7.0), egui::Align2::CENTER_CENTER, (k + 1).to_string(), fid(9.0), pal::text_dim());
        }
    }
    resp.hint("Drag a bar left or right for its time, up or down for its level (Shift or Alt: off the grid); right-click puts it back");
}

/// A row of bars whose labels are their numbers.
pub fn numbered(ui: &mut Ui, sh: &Shared, params: std::ops::Range<usize>, height: f32, every: usize, now: Option<usize>) {
    let params: Vec<usize> = params.collect();
    bars(ui, sh, &Bars { params: &params, height, label: &|k| (k + 1).to_string(), now, every });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    /// One frame of a row of bars, with these events; where the row is.
    fn frame(ctx: &egui::Context, sh: &Shared, t: &mut f64, events: Vec<Event>) -> Rect {
        *t += 0.05;
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 400.0))), time: Some(*t), events, ..Default::default() };
        let mut r = Rect::NOTHING;
        let _ = ctx.run_ui(input, |ui| {
            let at = ui.cursor().min;
            let w = ui.available_width().clamp(200.0, 760.0);
            r = Rect::from_min_size(at, vec2(w, 100.0));
            let from = crate::plugins::builtin::dynamics::POINTS_FROM;
            numbered(ui, sh, from..from + 16, 100.0, 4, None);
        });
        r
    }

    #[test]
    fn a_tap_is_dragged() {
        use crate::plugins::builtin::echoes::{TAPS, TAP_EACH, TAP_FROM};
        let sh = Shared::new(crate::plugins::builtin::find("karvus.multitap").unwrap());
        let all: Vec<(usize, usize)> = (0..TAPS).map(|k| (TAP_FROM + k * TAP_EACH, TAP_FROM + k * TAP_EACH + 1)).collect();
        let ctx = egui::Context::default();
        let (mut t, mut r) = (0.0, Rect::NOTHING);
        let mut frame = |events: Vec<Event>| {
            t += 0.05;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 400.0))), time: Some(t), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let w = ui.available_width().clamp(200.0, 760.0);
                r = Rect::from_min_size(ui.cursor().min + vec2(10.0, 0.0), vec2(w - 20.0, 100.0));
                sticks(ui, &sh, &all, 100.0);
            });
            r
        };
        let r = frame(vec![]);
        // the first is at step 3 of 16; to step 10, at half its height
        let (a, z) = (pos2(r.left() + r.width() * 3.0 / 16.0, r.top() + 40.0), pos2(r.left() + r.width() * 10.1 / 16.0, r.bottom() - 48.0));
        let button = |pos: Pos2, pressed: bool| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(vec![Event::PointerMoved(a)]);
        frame(vec![button(a, true)]);
        frame(vec![Event::PointerMoved(a + vec2(20.0, 0.0))]);
        frame(vec![Event::PointerMoved(z)]);
        frame(vec![button(z, false)]);
        assert_eq!(sh.get(all[0].0), 10.0);
        assert!((sh.get(all[0].1) - 50.0).abs() < 2.0, "{}", sh.get(all[0].1));
        assert_eq!(sh.get(all[1].0), 6.0, "the others stay");
    }

    #[test]
    fn one_stroke_sets_all_bars() {
        let sh = Shared::new(crate::plugins::builtin::find("karvus.curveshaper").unwrap());
        let from = crate::plugins::builtin::dynamics::POINTS_FROM;
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let r = frame(&ctx, &sh, &mut t, vec![]);
        let button = |pos: Pos2, pressed: bool, button: PointerButton| Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
        // from the bottom left to the top right in one jump
        let (a, z) = (pos2(r.left() + 3.0, r.bottom() - 1.0), pos2(r.right() - 3.0, r.top() + 1.0));
        frame(&ctx, &sh, &mut t, vec![Event::PointerMoved(a)]);
        frame(&ctx, &sh, &mut t, vec![button(a, true, PointerButton::Primary)]);
        frame(&ctx, &sh, &mut t, vec![Event::PointerMoved(z)]);
        frame(&ctx, &sh, &mut t, vec![button(z, false, PointerButton::Primary)]);
        let v: Vec<f32> = (0..16).map(|k| sh.get(from + k)).collect();
        assert!(v[0] < 3.0 && v[15] > 97.0 && v.windows(2).all(|w| w[1] > w[0]), "{v:?}");
        // a right-click puts one back
        frame(&ctx, &sh, &mut t, vec![Event::PointerMoved(a)]);
        frame(&ctx, &sh, &mut t, vec![button(a, true, PointerButton::Secondary)]);
        frame(&ctx, &sh, &mut t, vec![button(a, false, PointerButton::Secondary)]);
        assert_eq!(sh.get(from), sh.desc.params[from].default);
        assert!(sh.get(from + 15) > 97.0);
    }
}
