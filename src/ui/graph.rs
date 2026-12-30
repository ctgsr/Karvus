//! The graph editor: the values of the selected clip over time as curves, above the timeline and
//! in line with it. Points are dragged in time and value, handles bend the way between them.

use super::film::{change_key, key_lanes, move_key_ops, raw_keys, set_key_op, KeyChange, KeyOf};
use super::fxpanel::note;
use super::theme::*;
use super::space::SceneKey;
use super::HintExt;
use crate::daw::DawState;
use crate::ui::daw::{drag_snap, free, snap_beat};
use crate::video::film::{FilmClip, Op};
use crate::video::model::Ease;
use crate::video::space::World;
use crate::video::motion::{value, Key, Prop, KEY_EPS};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, Ui};

#[derive(Default)]
pub struct GraphUi {
    pub open: bool,
    /// The curves shown (none: the first).
    show: Vec<KeyOf>,
    /// The chosen keyframe: curve, and beats from the clip's start.
    sel: Option<(KeyOf, f64)>,
    drag: Option<GDrag>,
    clip: u64,
    /// Values at the bottom and top (it stays put during a drag).
    range: (f32, f32),
}

struct GDrag {
    of: KeyOf,
    at: f64,
    /// Which handle: of the way on from this key (0), or the way into it (1). None: the point.
    hand: Option<usize>,
    from: Pos2,
}

/// A value as people read it: percent, degrees, seconds.
pub fn unit(of: KeyOf) -> (f32, &'static str) {
    match of {
        KeyOf::Clip(Prop::Time) => (1.0, " s"),
        KeyOf::Clip(p) if p.is_angle() => (1.0, "°"),
        KeyOf::Clip(_) => (100.0, " %"),
        KeyOf::Scene(SceneKey::Node(_, p) | SceneKey::Shot(_, p)) if p.is_angle() => (1.0, "°"),
        KeyOf::Scene(SceneKey::WorldNum(2 | 3)) => (1.0, "°"),
        KeyOf::Scene(SceneKey::Shots) => (1.0, " beats"),
        _ => (1.0, ""),
    }
}

/// The two handles of the way between two keyframes, as they are or as near as they get.
fn bend(e: Ease) -> [f32; 4] {
    match e {
        Ease::Curve(c) => c.map(|v| v as f32 / 1000.0),
        Ease::Linear => [1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0],
        Ease::In => [0.55, 0.05, 0.68, 0.19],
        Ease::Out => [0.22, 0.61, 0.36, 1.0],
        Ease::Back => [0.34, 1.56, 0.64, 1.0],
        _ => [0.4, 0.0, 0.6, 1.0],
    }
}

fn to_curve(c: [f32; 4]) -> Ease {
    let k = |v: f32| (v * 1000.0).round().clamp(-30_000.0, 30_000.0) as i16;
    Ease::Curve([k(c[0].clamp(0.0, 1.0)), k(c[1]), k(c[2].clamp(0.0, 1.0)), k(c[3])])
}

fn color(i: usize) -> Color32 {
    [pal::accent(), pal::warn(), pal::wave(), pal::target(), pal::text()][i % 5]
}

pub fn view(d: &mut DawState, ui: &mut Ui, head: f32) {
    let c = d.film_ui.sel.last().and_then(|id| d.project.video.film.clip(*id)).cloned();
    let Some(c) = c else {
        note(ui, "Select a clip to see how its values move.");
        return;
    };
    let mut g = std::mem::take(&mut d.film_ui.graph);
    if g.clip != c.id {
        g = GraphUi { open: true, clip: c.id, ..Default::default() };
    }
    let lanes = lanes(&c);
    g.show.retain(|o| lanes.iter().any(|l| l.0 == *o));
    if let (true, Some(l)) = (g.show.is_empty(), lanes.first()) {
        g.show.push(l.0);
        g.range = (0.0, 0.0);
    }
    header(d, ui, &c, &mut g);
    let full = ui.available_rect_before_wrap();
    let left = Rect::from_min_size(full.min, vec2(head - 6.0, full.height()));
    let area = Rect::from_min_max(pos2(full.left() + head, full.top()), full.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
        egui::ScrollArea::vertical().id_salt("graph_list").auto_shrink([false, false]).show(ui, |ui| {
            for l in &lanes {
                let i = g.show.iter().position(|o| *o == l.0);
                let col = i.map_or(pal::text_dim(), color);
                if ui.add(egui::Button::new(RichText::new(&l.1).color(col)).selected(i.is_some()).truncate().min_size(vec2(left.width() - 10.0, 0.0))).hint("Show this curve (Ctrl: together with the others)").clicked() {
                    if !ui.input(|i| i.modifiers.command) {
                        g.show.clear();
                        g.show.push(l.0);
                    } else if let Some(i) = i {
                        g.show.remove(i);
                    } else {
                        g.show.push(l.0);
                    }
                    g.range = (0.0, 0.0);
                }
            }
            if lanes.is_empty() {
                note(ui, "Nothing moves yet: click the diamond next to a value of the clip or of an effect.");
            }
        });
    });
    if area.width() > 40.0 && area.height() > 30.0 {
        curves(d, ui, &c, &mut g, area);
    }
    d.film_ui.graph = g;
}

/// What can be shown as a curve: everything with keyframes, a scene's shots (as high as they
/// glide long) and each number of its world.
fn lanes(c: &FilmClip) -> Vec<(KeyOf, String)> {
    let mut v: Vec<_> = key_lanes(c).into_iter().map(|l| (l.of, l.label)).collect();
    v.extend(World::NUMBERS.iter().enumerate().map(|(i, n)| (KeyOf::Scene(SceneKey::WorldNum(i)), format!("World: {n}"))));
    v.iter_mut().filter(|l| l.0 == KeyOf::Scene(SceneKey::Shots)).for_each(|l| l.1 = "Camera shots: glide".into());
    v.retain(|l| raw_keys(c, l.0).is_some());
    v
}

fn header(d: &mut DawState, ui: &mut Ui, c: &FilmClip, g: &mut GraphUi) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("GRAPH").small().strong().color(pal::accent()));
        let key = g.sel.and_then(|(of, at)| Some((of, *raw_keys(c, of)?.iter().find(|k| (k.at - at).abs() <= KEY_EPS)?)));
        let Some((of, k)) = key else {
            note(ui, "Drag the points; pick one to bend the way with its handles. Double-click adds one.");
            return;
        };
        let (mul, suffix) = unit(of);
        let mut v = k.v * mul;
        ui.label("Value");
        if ui.add(egui::DragValue::new(&mut v).speed(0.5).suffix(suffix).max_decimals(3)).changed() {
            d.film_do(&[set_key_op(c, of, c.start + k.at, Some(v / mul), None)]);
        }
        ui.label("at beat");
        let mut b = c.start + k.at + 1.0;
        if ui.add(egui::DragValue::new(&mut b).speed(0.02).max_decimals(3).range(1.0..=1e6)).changed() {
            let to = b - 1.0;
            change_key(d, c, of, c.start + k.at, KeyChange::Move(to));
            g.sel = Some((of, to - c.start));
        }
        let mut e = k.ease;
        egui::ComboBox::from_id_salt("graph_ease").width(100.0).selected_text(e.label()).show_ui(ui, |ui| {
            for x in Ease::ALL {
                if ui.selectable_value(&mut e, x, x.label()).changed() {
                    change_key(d, c, of, c.start + k.at, KeyChange::Ease(x));
                }
            }
        })
        .response
        .hint("The way on to the next keyframe; drag its handles for your own");
        for (n, e, h) in [("Smooth", [0.42, 0.0, 0.58, 1.0], "Slow at both ends"), ("Snap", [0.9, 0.0, 0.1, 1.0], "Hardly moves, then all at once"), ("Overshoot", [0.3, 1.6, 0.6, 1.0], "Past the end and back")] {
            if ui.small_button(n).hint(h).clicked() {
                change_key(d, c, of, c.start + k.at, KeyChange::Ease(to_curve(e)));
            }
        }
        if ui.small_button("Delete").clicked() {
            change_key(d, c, of, c.start + k.at, KeyChange::Delete);
            g.sel = None;
        }
    });
}

/// The keyframes after a drag of `g` by the pointer at `p`, as edits.
fn dragged(d: &DawState, ui: &Ui, c: &FilmClip, g: &GDrag, p: Pos2, area: Rect, (lo, hi): (f32, f32)) -> Vec<Op> {
    let Some(keys) = raw_keys(c, g.of) else { return vec![] };
    let Some(i) = keys.iter().position(|k| (k.at - g.at).abs() <= KEY_EPS) else { return vec![] };
    let k = keys[i];
    let beat = |x: f32| d.view_beat + ((x - area.left()) / d.px_per_beat) as f64;
    let val = |y: f32| hi - (y - area.top()) / area.height() * (hi - lo);
    match g.hand {
        None => {
            let way = p - g.from;
            // Shift: only the way it goes most
            let shift = ui.input(|i| i.modifiers.shift);
            let (mx, my) = (!shift || way.x.abs() >= way.y.abs(), !shift || way.y.abs() > way.x.abs());
            let raw = c.start + k.at + (way.x / d.px_per_beat) as f64;
            let snapped = if free(ui) { raw } else { snap_beat(raw, drag_snap(ui, d.snap)) };
            let to = if mx && way.x.abs() > 2.0 { snapped.max(0.0) } else { c.start + k.at };
            let v = if my { k.v - way.y / area.height() * (hi - lo) } else { k.v };
            let mut ops = Vec::new();
            if (to - c.start - k.at).abs() > KEY_EPS {
                ops = move_key_ops(c, g.of, c.start + k.at, to, v, k.ease);
            } else {
                ops.push(set_key_op(c, g.of, to, Some(v), None));
            }
            ops
        }
        Some(h) => {
            let j = if h == 0 { i } else { i - 1 };
            let (a, b) = (keys[j], keys[j + 1]);
            let mut e = bend(a.ease);
            let x = ((beat(p.x) - c.start - a.at) / (b.at - a.at)).clamp(0.0, 1.0) as f32;
            // (a level stretch can't be bent up or down)
            let y = if (b.v - a.v).abs() < 1e-6 { h as f32 } else { (val(p.y) - a.v) / (b.v - a.v) };
            (e[h * 2], e[h * 2 + 1]) = (x, y);
            vec![set_key_op(c, g.of, c.start + a.at, None, Some(to_curve(e)))]
        }
    }
}

fn curves(d: &mut DawState, ui: &mut Ui, now: &FilmClip, g: &mut GraphUi, area: Rect) {
    let resp = ui.interact(area, ui.scope_id().with("graph_area"), Sense::click_and_drag());
    let p = ui.painter_at(area);
    p.rect_filled(area, 0.0, pal::bg_deep());
    // the wheel moves and zooms time, as on the timeline
    if resp.contains_pointer() {
        let (zoom, scroll) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta()));
        if zoom != 1.0 {
            let x = ui.input(|i| i.pointer.hover_pos()).map_or(0.0, |p| p.x - area.left());
            super::daw::arrange::zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, zoom, x.max(0.0), 2.0, 600.0);
        }
        d.view_beat = (d.view_beat - ((scroll.x + scroll.y) / d.px_per_beat) as f64).max(0.0);
    }
    // the values shown, with room around them
    if g.drag.is_none() {
        let mut r = (f32::INFINITY, f32::NEG_INFINITY);
        for of in &g.show {
            let keys = raw_keys(now, *of).unwrap_or_default();
            for k in keys.iter() {
                r = (r.0.min(k.v), r.1.max(k.v));
            }
            for w in keys.windows(2) {
                for s in 1..16 {
                    let v = value(&keys, w[0].at + (w[1].at - w[0].at) * s as f64 / 16.0).unwrap_or(w[0].v);
                    r = (r.0.min(v), r.1.max(v));
                }
            }
        }
        if r.0 > r.1 {
            r = (0.0, 1.0);
        }
        let room = ((r.1 - r.0) * 0.18).max(r.0.abs().max(r.1.abs()) * 0.05).max(0.01);
        g.range = (r.0 - room, r.1 + room);
    }
    let (lo, hi) = g.range;
    let mouse = ui.input(|i| i.pointer.latest_pos());
    // what the drag makes of it
    let ops = g.drag.as_ref().zip(mouse).filter(|(g, p)| g.from.distance(*p) > 2.0).map(|(x, p)| dragged(d, ui, now, x, p, area, (lo, hi))).unwrap_or_default();
    let tried = if ops.is_empty() { None } else { d.film_try(&ops).ok().and_then(|f| f.clip(now.id).cloned()) };
    let c = tried.as_ref().unwrap_or(now);
    let x = |beat: f64| area.left() + ((beat - d.view_beat) * d.px_per_beat as f64) as f32;
    let y = |v: f32| area.top() + (hi - v) / (hi - lo) * area.height();

    let own = Rect::from_x_y_ranges(x(c.start)..=if c.until_end { area.right() } else { x(c.end()) }, area.y_range());
    p.rect_filled(own, 0.0, pal::lane_a());
    for (_, b) in d.project.tempo().bar_lines(d.view_beat, d.view_beat + (area.width() / d.px_per_beat) as f64) {
        p.vline(x(b), area.y_range(), Stroke::new(lw(1.0), pal::bar_line()));
    }
    let (mul, suffix) = g.show.first().map_or((1.0, ""), |o| unit(*o));
    let step = nice((hi - lo) * mul / (area.height() / 34.0).max(1.0));
    let mut v = ((lo * mul) / step).ceil() * step;
    while v < hi * mul {
        p.hline(area.x_range(), y(v / mul), Stroke::new(lw(1.0), pal::bar_line().gamma_multiply(0.5)));
        p.text(pos2(area.left() + 3.0, y(v / mul)), Align2::LEFT_BOTTOM, format!("{}{suffix}", (v * 1000.0).round() / 1000.0), fmono(9.0), pal::text_dim());
        v += step;
    }
    // curves, their points, and the handles of the chosen one
    let mut spots: Vec<(Pos2, KeyOf, Key, Option<usize>)> = Vec::new();
    for (n, of) in g.show.iter().enumerate() {
        let Some(keys) = raw_keys(c, *of) else { continue };
        let (Some(a), Some(b)) = (keys.first(), keys.last()) else { continue };
        let mut l = vec![pos2(x(c.start + a.at).min(own.left()), y(a.v))];
        for w in keys.windows(2) {
            let (xa, xb) = (x(c.start + w[0].at), x(c.start + w[1].at));
            let steps = ((xb - xa) / 3.0).clamp(2.0, 400.0) as usize;
            l.push(pos2(xa, y(w[0].v)));
            l.extend((1..steps).map(|s| {
                let k = s as f64 / steps as f64;
                pos2(xa + (xb - xa) * k as f32, y(value(&keys, w[0].at + (w[1].at - w[0].at) * k).unwrap_or(w[0].v)))
            }));
        }
        l.push(pos2(x(c.start + b.at), y(b.v)));
        l.push(pos2(x(c.start + b.at).max(own.right()), y(b.v)));
        backdrop::curve(&p, Glows::Curves, l, Stroke::new(lw(1.8), color(n)));
        for (i, k) in keys.iter().enumerate() {
            let m = pos2(x(c.start + k.at), y(k.v));
            if g.sel.is_some_and(|s| s.0 == *of && (s.1 - k.at).abs() <= KEY_EPS) {
                // (shots are cuts: there is no way between them to bend)
                for h in if *of == KeyOf::Scene(SceneKey::Shots) { 0..0 } else { 0..2 } {
                    let Some((a, b)) = (if h == 0 { keys.get(i + 1).map(|b| (k, b)) } else { i.checked_sub(1).map(|j| (&keys[j], k)) }) else { continue };
                    let e = bend(a.ease);
                    let q = pos2(x(c.start + a.at + (b.at - a.at) * e[h * 2] as f64), y(a.v + (b.v - a.v) * e[h * 2 + 1]));
                    p.line_segment([m, q], Stroke::new(lw(1.0), pal::text_dim()));
                    p.circle(q, 4.0, pal::bg_deep(), Stroke::new(lw(1.5), pal::text()));
                    spots.push((q, *of, *k, Some(h)));
                }
            }
            let on = g.sel.is_some_and(|s| s.0 == *of && (s.1 - k.at).abs() <= KEY_EPS);
            p.circle(m, if on { 5.5 } else { 4.5 }, if on { pal::text() } else { color(n) }, Stroke::new(lw(1.0), pal::bg_deep()));
            spots.push((m, *of, *k, None));
        }
    }
    backdrop::playhead(&p, x(d.position_beats()), area.y_range(), Stroke::new(lw(1.5), pal::playhead()));

    let near = |p: Pos2| spots.iter().filter(|s| s.0.distance(p) <= 9.0).min_by(|a, b| a.0.distance(p).total_cmp(&b.0.distance(p)));
    let locked = d.project.video.film.find(now.id).is_some_and(|(t, _)| d.project.video.film.tracks[t].locked);
    if resp.hover_pos().and_then(near).is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if locked {
        return;
    }
    let origin = ui.input(|i| i.pointer.press_origin());
    if resp.drag_started_by(egui::PointerButton::Primary) {
        if let Some((o, s)) = origin.and_then(|o| Some((o, near(o)?))) {
            if s.3.is_none() {
                g.sel = Some((s.1, s.2.at));
            }
            g.drag = Some(GDrag { of: s.1, at: s.2.at, hand: s.3, from: o });
        }
    }
    let mut seek = None;
    if resp.double_clicked() {
        if let (Some(q), Some(of)) = (resp.interact_pointer_pos(), g.show.first().copied()) {
            if near(q).is_none() {
                let raw = d.view_beat + ((q.x - area.left()) / d.px_per_beat) as f64;
                let at = snap_beat(raw, drag_snap(ui, d.snap)).max(0.0);
                d.film_do(&[set_key_op(now, of, at, Some(hi - (q.y - area.top()) / area.height() * (hi - lo)), None)]);
                g.sel = Some((of, at - now.start));
            }
        }
    } else if resp.clicked() {
        if let Some(q) = resp.interact_pointer_pos() {
            match near(q).filter(|s| s.3.is_none()) {
                Some(s) => g.sel = Some((s.1, s.2.at)),
                None => {
                    g.sel = None;
                    seek = Some((d.view_beat + ((q.x - area.left()) / d.px_per_beat) as f64).max(0.0));
                }
            }
        }
    } else if resp.secondary_clicked() {
        if let Some(s) = resp.interact_pointer_pos().and_then(near).filter(|s| s.3.is_none()) {
            change_key(d, now, s.1, now.start + s.2.at, KeyChange::Delete);
            g.sel = None;
        }
    }
    if let Some(b) = seek {
        d.seek_beat(b);
    }
    if ui.input(|i| i.pointer.any_released() || !i.pointer.any_down()) {
        if let Some(x) = g.drag.take().filter(|_| !ops.is_empty()) {
            if let Some(r) = tried.as_ref().and_then(|c| raw_keys(c, x.of)).filter(|_| x.hand.is_none()) {
                // stay on the point: the one that wasn't there before
                let old = raw_keys(now, x.of).unwrap_or_default();
                let to = r.iter().find(|k| !old.iter().any(|o| (o.at - k.at).abs() <= KEY_EPS)).map_or(x.at, |k| k.at);
                g.sel = Some((x.of, to));
            }
            d.film_do(&ops);
        }
    }
}

/// 1, 2 or 5 times a power of ten, at least `v`.
fn nice(v: f32) -> f32 {
    let k = 10f32.powf(v.max(1e-6).log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|m| m * k).find(|s| *s >= v * 0.999).unwrap_or(k * 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_and_handles() {
        assert_eq!((nice(0.3), nice(7.0), nice(20.0)), (0.5, 10.0, 20.0));
        assert_eq!(to_curve(bend(Ease::Curve([100, -500, 900, 1500]))), Ease::Curve([100, -500, 900, 1500]));
        // the stand-in handles are near the curve they stand for
        for e in [Ease::Auto, Ease::Linear, Ease::In, Ease::Out, Ease::InOut] {
            for k in [0.25, 0.5, 0.75] {
                let (a, b) = (e.apply(k, false), to_curve(bend(e)).apply(k, false));
                assert!((a - b).abs() < 0.13, "{e:?} at {k}: {a} {b}");
            }
        }
    }
}
