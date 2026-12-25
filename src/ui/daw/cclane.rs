//! What the lane under the piano roll shows, and the lanes over all notes of a pattern:
//! controllers, pressure and the pitch wheel.

use super::super::theme::*;
use crate::daw::bend::{self, Point};
use crate::daw::pattern::{self, cc_name, WHEEL};
use crate::daw::DawState;
use crate::plugins::Expr;
use crate::ui::HintExt;
use egui::{pos2, vec2, Align2, CursorIcon, Pos2, Rect, Sense, Stroke, Ui};

const NEAR: f32 = 7.0;
/// Drawn curves are simplified to this much of the lane, in percent.
const DRAWN: f32 = 1.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lane {
    #[default]
    Velocity,
    /// How fast keys are let go.
    Release,
    Expr(Expr),
    Cc(u8),
}

impl Lane {
    pub fn name(self) -> String {
        match self {
            Lane::Velocity => "Velocity".into(),
            Lane::Release => "Release".into(),
            Lane::Expr(e) => e.name().into(),
            Lane::Cc(c) => cc_name(c),
        }
    }
    /// It shows curves, which need more room.
    pub fn is_curve(self) -> bool {
        matches!(self, Lane::Expr(_) | Lane::Cc(_))
    }
}

pub struct CcDrag {
    cc: u8,
    orig: Vec<Point>,
    /// A point's index, or the line drawn so far.
    point: Option<usize>,
    path: Vec<Point>,
    press: Pos2,
    moved: bool,
}

/// The lane's part of the lane menu: which controllers there are to choose from.
pub fn menu(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let used: Vec<u8> = d.project.clip(cid).and_then(|(_, c)| c.extra.as_ref()).map(|x| x.cc.iter().map(|l| l.cc).collect()).unwrap_or_default();
    let mut pick = None;
    for &c in used.iter().filter(|c| !pattern::NAMED.iter().any(|n| n.0 == **c)) {
        if ui.selectable_label(d.pr.lane == Lane::Cc(c), format!("{} (used)", cc_name(c))).clicked() {
            pick = Some(c);
        }
    }
    for (c, _) in pattern::NAMED {
        let name = if used.contains(&c) { format!("{} (used)", cc_name(c)) } else { cc_name(c) };
        if ui.selectable_label(d.pr.lane == Lane::Cc(c), name).clicked() {
            pick = Some(c);
        }
    }
    let id = ui.scope_id().with("cc_number");
    let mut other: u8 = ui.data(|m| m.get_temp(id)).unwrap_or(16);
    ui.horizontal(|ui| {
        if ui.add(egui::DragValue::new(&mut other).range(0..=127).prefix("CC ")).hint("Any controller").changed() {
            ui.data_mut(|m| m.insert_temp(id, other));
        }
        if ui.button("Show").clicked() {
            pick = Some(other);
        }
    });
    if let Some(c) = pick {
        d.pr.lane = Lane::Cc(c);
        ui.close();
    }
}

fn set(d: &mut DawState, cid: u64, cc: u8, p: Vec<Point>) {
    if let Some(c) = d.project.clip_mut(cid) {
        pattern::set_lane(c, cc, p);
    }
    d.snap_dirty = true;
}

/// Clear and simplify, for the lane menu.
pub fn tools(d: &mut DawState, ui: &mut Ui, cid: u64, cc: u8) {
    let line = lane(d, cid, cc);
    if ui.add_enabled(!line.is_empty(), egui::Button::new("Clear")).clicked() {
        d.push_undo();
        set(d, cid, cc, Vec::new());
        ui.close();
    }
    if ui.add_enabled(line.len() > 2, egui::Button::new("Simplify")).clicked() {
        d.push_undo();
        set(d, cid, cc, bend::simplify(&line, 5.0));
        ui.close();
    }
}

pub fn lane(d: &DawState, cid: u64, cc: u8) -> Vec<Point> {
    d.project.clip(cid).and_then(|(_, c)| c.extra.as_ref()).map_or(Vec::new(), |x| x.lane(cc).to_vec())
}

pub fn draw(d: &mut DawState, ui: &mut Ui, r: Rect, cid: u64, cc: u8, col: egui::Color32) {
    let (view, ppb) = (d.pr.view_beat, d.pr.px_per_beat);
    let at = |q: &Point| pos2(r.left() + (q.t - view) as f32 * ppb, r.bottom() - 4.0 - q.semis * (r.height() - 8.0));
    let from = |p: Pos2| Point { t: (view + ((p.x - r.left()) / ppb) as f64).max(0.0), semis: ((r.bottom() - 4.0 - p.y) / (r.height() - 8.0)).clamp(0.0, 1.0), curve: 0.0 };
    let line = lane(d, cid, cc);
    let p = ui.painter_at(r);
    p.rect_filled(r, 0.0, pal::bg());
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(lw(1.0), pal::octave_line()));
    if cc == WHEEL {
        p.line_segment([pos2(r.left(), r.center().y), pos2(r.right(), r.center().y)], Stroke::new(lw(1.0), pal::bar_line()));
    }
    if !line.is_empty() {
        let steps = (r.width() / 2.0).ceil().max(1.0) as usize;
        let curve = (0..=steps)
            .map(|i| {
                let x = r.left() + r.width() * i as f32 / steps as f32;
                let t = view + ((x - r.left()) / ppb) as f64;
                pos2(x, at(&Point { t, semis: bend::value(&line, t).unwrap_or(0.0), curve: 0.0 }).y)
            })
            .collect();
        p.add(egui::Shape::line(curve, Stroke::new(lw(1.5), col)));
        for q in &line {
            p.circle_filled(at(q), 2.5, col);
        }
    }

    let resp = ui.interact(r, ui.scope_id().with("pr_cc"), Sense::click_and_drag());
    let (left, right, down, press, ptr, free) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.pointer.primary_down(), i.pointer.press_origin(), i.pointer.interact_pos(), i.modifiers.shift || i.modifiers.alt));
    let hit = |p: Pos2| line.iter().position(|q| at(q).distance(p) <= NEAR);
    if resp.is_pointer_button_down_on() && d.pr.cc_drag.is_none() {
        if let Some(q) = press.filter(|_| left) {
            d.pr.cc_drag = Some(CcDrag { cc, orig: line.clone(), point: hit(q), path: Vec::new(), press: q, moved: false });
        } else if let Some(j) = press.filter(|_| right).and_then(hit) {
            d.push_undo();
            let mut l = line.clone();
            l.remove(j);
            set(d, cid, cc, l);
        }
    }
    if let Some(mut g) = d.pr.cc_drag.take_if(|g| g.cc == cc) {
        if let Some(q) = ptr {
            if !g.moved && (q.distance(g.press) > 3.0 || (!down && g.point.is_none())) {
                d.push_undo();
                g.moved = true;
            }
            if g.moved {
                let mut new = g.orig.clone();
                let mut to = from(q);
                match g.point {
                    Some(j) => {
                        if !free && d.pr.snap > 0.0 && (q.x - g.press.x).abs() > 4.0 {
                            to.t = super::snap_beat(to.t, d.pr.snap);
                        }
                        let lo = if j > 0 { new[j - 1].t } else { 0.0 };
                        let hi = new.get(j + 1).map_or(f64::MAX, |q| q.t);
                        new[j] = Point { t: if (q.x - g.press.x).abs() < 4.0 { new[j].t } else { to.t.clamp(lo, hi) }, curve: new[j].curve, ..to };
                    }
                    None => {
                        if g.path.is_empty() {
                            g.path.push(from(g.press));
                        }
                        let last = g.path.last().map_or(to.t, |l| l.t);
                        // (kept in the order it was drawn; what is gone over again is replaced)
                        if last != to.t {
                            let (lo, hi) = (last.min(to.t), last.max(to.t));
                            let end = g.path.pop();
                            g.path.retain(|o| o.t <= lo || o.t >= hi);
                            g.path.extend(end);
                            g.path.push(to);
                        }
                        let mut path = g.path.clone();
                        path.sort_by(|a, b| a.t.total_cmp(&b.t));
                        new = bend::redraw(&new, &bend::simplify(&path, DRAWN));
                    }
                }
                set(d, cid, cc, new);
                let label = if cc == WHEEL { format!("{:+.0}%", to.semis * 200.0 - 100.0) } else { format!("{:.0}", to.semis * 127.0) };
                ui.painter().text(q + vec2(12.0, -8.0), Align2::LEFT_BOTTOM, label, fid(11.0), pal::text());
            }
        }
        if down {
            d.pr.cc_drag = Some(g);
        }
    }
    let on = resp.hover_pos().is_some_and(|p| hit(p).is_some());
    resp.on_hover_cursor(if on { CursorIcon::Grab } else { CursorIcon::Crosshair }).hint(format!("{}: draw a curve for all notes of the pattern; drag points, right-click removes one", cc_name(cc)));
}
