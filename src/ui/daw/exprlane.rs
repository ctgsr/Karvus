//! The lane under the piano roll for pressure, slide and pan: drawing curves over the notes.

use super::super::theme::*;
use super::cclane::{self, Lane as Show};
use crate::daw::bend::{self, Point};
use crate::daw::notefn::NoteFn;
#[cfg(test)]
use crate::daw::project::ClipData;
use crate::daw::project::{InstKind, Note};
use crate::daw::DawState;
use crate::plugins::{Expr, Format};
use crate::ui::HintExt;
use egui::{pos2, vec2, Align2, Color32, CursorIcon, Pos2, Rect, RichText, Sense, Stroke, Ui};
use std::sync::Arc;

const NEAR: f32 = 7.0;
/// Drawn curves are simplified to this much of the lane.
const DRAWN: f32 = 0.02;

enum Kind {
    /// (beats from the clip's start, value), and the beat it was at last.
    Draw(Vec<Point>, f64),
    Point(usize, usize),
}

pub struct ExprDrag {
    orig: Vec<Note>,
    kind: Kind,
    press: Pos2,
    moved: bool,
}

/// The lane's room and scales.
#[derive(Clone, Copy)]
struct Lane {
    r: Rect,
    e: Expr,
    view: f64,
    ppb: f32,
}

impl Lane {
    fn at(&self, beat: f64, v: f32) -> Pos2 {
        let (lo, hi) = self.e.range();
        pos2(self.r.left() + (beat - self.view) as f32 * self.ppb, self.r.bottom() - 4.0 - (v - lo) / (hi - lo) * (self.r.height() - 8.0))
    }
    fn beat(&self, x: f32) -> f64 {
        self.view + ((x - self.r.left()) / self.ppb) as f64
    }
    fn value(&self, y: f32) -> f32 {
        let (lo, hi) = self.e.range();
        (lo + (self.r.bottom() - 4.0 - y) / (self.r.height() - 8.0) * (hi - lo)).clamp(lo, hi)
    }
}

/// What the notes of an instrument do with it; None: nothing.
fn heard(k: &InstKind, e: Expr) -> Option<&'static str> {
    match k {
        InstKind::Sampler(_) => Some(match e {
            Expr::Pressure => "loudness",
            Expr::Slide => "filter",
            Expr::Pan => "place between left and right",
        }),
        InstKind::Plugin(p) if p.r.format == Format::Builtin => match (p.r.sub_id.as_deref()?, e) {
            ("karvus.waverom" | "karvus.modal", Expr::Pressure) => Some("loudness"),
            ("karvus.waverom", Expr::Slide) => Some("filter"),
            ("karvus.waverom" | "karvus.modal", Expr::Pan) => Some("place between left and right"),
            _ => None,
        },
        InstKind::Plugin(_) => Some("what the plugin makes of it"),
    }
}

/// The name of the lane, with its menu.
pub fn menu(d: &mut DawState, ui: &mut Ui, room: Rect, cid: u64) {
    let name = d.pr.lane.name();
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(room.shrink(2.0)).layout(egui::Layout::top_down(egui::Align::Min)));
    ui.set_clip_rect(room);
    ui.spacing_mut().button_padding = vec2(3.0, 2.0);
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    ui.menu_button(RichText::new(name).size(ts(9.5)), |ui| {
        for (l, name, hint) in [
            (Show::Velocity, "Velocity", "How hard each note is played"),
            (Show::Release, "Release", "How fast each key is let go, for instruments that listen to it"),
            (Show::Expr(Expr::Pressure), "Pressure", "A curve in each note: its loudness in the Sampler, pressure (aftertouch) for plugins"),
            (Show::Expr(Expr::Slide), "Slide", "A curve in each note: the filter in the Sampler (the middle changes nothing), slide / brightness (CC 74) for plugins"),
            (Show::Expr(Expr::Pan), "Pan", "A curve in each note: left and right"),
        ] {
            if ui.selectable_label(d.pr.lane == l, name).hint(hint).clicked() {
                d.pr.lane = l;
                ui.close();
            }
        }
        ui.menu_button("For all notes", |ui| cclane::menu(d, ui, cid)).response.hint("Controllers, pressure and the pitch wheel: one curve over the whole pattern");
        if let Show::Cc(c) = d.pr.lane {
            ui.separator();
            cclane::tools(d, ui, cid, c);
        }
        let Show::Expr(e) = d.pr.lane else { return };
        ui.separator();
        ui.label(RichText::new("Selected notes (or all)").small().color(pal::text_dim()));
        let mut run = |ui: &mut Ui, name: String, f: &dyn Fn(&Note) -> Option<Arc<bend::Bend>>| {
            if ui.button(name).clicked() {
                d.push_undo();
                super::pitchlines::change(d, |n, _| f(n));
                ui.close();
            }
        };
        run(ui, "Clear".into(), &|n| bend::with_curve(n, e, Vec::new()));
        run(ui, "Simplify".into(), &|n| bend::with_curve(n, e, n.bend.as_ref().map_or(Vec::new(), |b| bend::simplify(b.curve(e), DRAWN * 250.0))));
        for to in Expr::ALL.into_iter().filter(|t| *t != e) {
            run(ui, format!("Copy to {}", to.name()), &|n| copy(n, e, to));
        }
        if ui.button("LFO…").hint("Waves on this lane or on the pitch, previewed as you change them").clicked() {
            super::pianoroll::open_tool(d, cid, NoteFn::Lfo);
            if let Some(t) = &mut d.pr.tool {
                t.params[0] = 1.0 + e as u8 as f32;
            }
            ui.close();
        }
    });
}

fn copy(n: &Note, from: Expr, to: Expr) -> Option<Arc<bend::Bend>> {
    let ((a, b), (lo, hi)) = (from.range(), to.range());
    let c = n.bend.as_ref().map_or(Vec::new(), |x| x.curve(from).iter().map(|p| Point { semis: lo + (p.semis - a) / (b - a) * (hi - lo), ..*p }).collect());
    bend::with_curve(n, to, c)
}

/// The stroke drawn on top of the notes as they were. Drawing works on the selected notes, or
/// on all when none is.
fn stroke(orig: &[Note], notes: &mut [Note], e: Expr, path: &[Point]) {
    let (Some(a), Some(b)) = (path.first(), path.last()) else { return };
    let any = orig.iter().any(|n| n.selected);
    for (o, n) in orig.iter().zip(notes.iter_mut()) {
        n.bend = o.bend.clone();
        let (from, to) = (a.t.max(o.start), b.t.min(o.start + o.len));
        if o.slide || (any && !o.selected) || from > to {
            continue;
        }
        let v = |t: f64| Point { t: t - o.start, semis: bend::value(path, t).unwrap_or(0.0), curve: 0.0 };
        let mut part = vec![v(from)];
        part.extend(path.iter().filter(|p| p.t > from && p.t < to).map(|p| v(p.t)));
        if to > from {
            part.push(v(to));
        }
        let old = o.bend.as_ref().map_or(&[][..], |b| b.curve(e));
        n.bend = bend::with_curve(o, e, bend::redraw(old, &bend::simplify(&part, DRAWN * 100.0)));
    }
}

pub fn draw(d: &mut DawState, ui: &mut Ui, r: Rect, notes: &[Note], cid: u64, e: Expr, col: Color32) {
    let l = Lane { r, e, view: d.pr.view_beat, ppb: d.pr.px_per_beat };
    let p = ui.painter_at(r);
    p.rect_filled(r, 0.0, pal::bg());
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(lw(1.0), pal::octave_line()));
    if e != Expr::Pressure {
        let y = l.at(0.0, if e == Expr::Pan { 0.0 } else { 0.5 }).y;
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(lw(1.0), pal::bar_line()));
    }
    let any = notes.iter().any(|n| n.selected);
    // (selected notes on top)
    for sel in [false, true] {
        for n in notes.iter().filter(|n| !n.slide && n.selected == sel) {
            let (a, b) = (l.at(n.start, 0.0).x.max(r.left()), l.at(n.start + n.len, 0.0).x.min(r.right()));
            if a >= b {
                continue;
            }
            let c = if sel { pal::note_selected() } else { col.gamma_multiply(if any { 0.45 } else { 1.0 }) };
            p.rect_filled(Rect::from_x_y_ranges(a..=b, r.bottom() - 3.0..=r.bottom()), 0.0, c.gamma_multiply(0.5));
            let Some(curve) = n.bend.as_ref().map(|b| b.curve(e)).filter(|c| !c.is_empty()) else { continue };
            let steps = ((b - a) / 2.0).ceil().clamp(1.0, 4000.0) as usize;
            let line = (0..=steps)
                .map(|i| {
                    let x = a + (b - a) * i as f32 / steps as f32;
                    l.at(l.beat(x), bend::value(curve, l.beat(x) - n.start).unwrap_or(0.0))
                })
                .collect();
            p.add(egui::Shape::line(line, Stroke::new(lw(if sel { 2.0 } else { 1.5 }), c)));
            for q in curve {
                p.circle_filled(l.at(n.start + q.t, q.semis), 2.5, c);
            }
        }
    }
    let racks: Vec<Option<&str>> = d.project.clip(cid).map(|(t, _)| t.instruments.iter().map(|s| heard(&s.kind, e)).collect()).unwrap_or_default();
    if !racks.is_empty() && racks.iter().all(|h| h.is_none()) {
        p.text(r.right_top() + vec2(-6.0, 4.0), Align2::RIGHT_TOP, format!("This instrument doesn't follow {}", e.name().to_lowercase()), fid(10.0), pal::text_dim());
    }

    let resp = ui.interact(r, ui.scope_id().with("pr_expr"), Sense::click_and_drag());
    let (left, right, down, press, ptr) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.pointer.primary_down(), i.pointer.press_origin(), i.pointer.interact_pos()));
    let hit = |p: Pos2| {
        let on = |sel: bool| notes.iter().enumerate().filter(move |(_, n)| !n.slide && n.selected == sel);
        let near = |(i, n): (usize, &Note)| n.bend.as_ref()?.curve(e).iter().position(|q| l.at(n.start + q.t, q.semis).distance(p) <= NEAR).map(|j| (i, j));
        on(true).find_map(near).or_else(|| if any { None } else { on(false).find_map(near) })
    };
    if resp.is_pointer_button_down_on() && d.pr.expr_drag.is_none() {
        if let Some(p) = press.filter(|_| left || right) {
            let on = hit(p);
            if left {
                let kind = on.map_or(Kind::Draw(Vec::new(), 0.0), |(i, j)| Kind::Point(i, j));
                d.pr.expr_drag = Some(ExprDrag { orig: notes.to_vec(), kind, press: p, moved: false });
            } else if let Some((i, j)) = on {
                d.push_undo();
                let mut c = notes[i].bend.as_ref().map_or(Vec::new(), |b| b.curve(e).clone());
                c.remove(j);
                if let Some(n) = d.selected_notes_mut().and_then(|n| n.get_mut(i)) {
                    n.bend = bend::with_curve(&notes[i], e, c);
                }
                d.snap_dirty = true;
            }
        }
    }
    // performing: the curve goes where the song is, not where the pointer is
    let perform = d.pr.pitch && d.pr.lines.tool == super::linetools::Tool::Perform;
    let playing = (perform && d.engine.shared.is_playing()).then(|| d.position_beats() - d.project.clip(cid).map_or(0.0, |(_, c)| c.start - c.offset));
    if let Some(mut g) = d.pr.expr_drag.take() {
        if let Some(p) = ptr {
            let start = !g.moved && (playing.is_some() || p.distance(g.press) > 3.0 || (!down && matches!(g.kind, Kind::Draw(..))));
            if start {
                d.push_undo();
                g.moved = true;
            }
            if g.moved && d.pr.lane == Show::Expr(e) {
                match &mut g.kind {
                    Kind::Draw(path, last) => {
                        if let Some(b) = playing {
                            // (round again in a loop: this pass counts, from here on)
                            if path.is_empty() || b < *last {
                                *last = b;
                            }
                            ui.ctx().request_repaint();
                        } else if path.is_empty() {
                            *last = l.beat(g.press.x);
                            path.push(Point { t: *last, semis: l.value(g.press.y), curve: 0.0 });
                        }
                        let q = if let Some(b) = playing { Point { t: b, semis: l.value(p.y), curve: 0.0 } } else if p.distance(g.press) > 3.0 || path.len() > 1 { Point { t: l.beat(p.x), semis: l.value(p.y), curve: 0.0 } } else { path[0] };
                        // going back over it draws that part again
                        let (lo, hi) = (last.min(q.t), last.max(q.t));
                        path.retain(|o| o.t <= lo - 1e-9 || o.t >= hi + 1e-9 || o.t == *last);
                        path.retain(|o| o.t != q.t);
                        path.insert(path.partition_point(|o| o.t < q.t), q);
                        *last = q.t;
                        if let Some(ns) = d.selected_notes_mut().filter(|n| n.len() == g.orig.len()) {
                            stroke(&g.orig, ns, e, path);
                        }
                    }
                    Kind::Point(i, j) => {
                        let n = &g.orig[*i];
                        let mut c = n.bend.as_ref().map_or(Vec::new(), |b| b.curve(e).clone());
                        let lo = if *j > 0 { c[*j - 1].t } else { 0.0 };
                        let hi = c.get(*j + 1).map_or(n.len, |q| q.t).max(lo);
                        c[*j] = Point { t: (l.beat(p.x) - n.start).clamp(lo, hi), semis: l.value(p.y), ..c[*j] };
                        let b = bend::with_curve(n, e, c);
                        if let Some(n) = d.selected_notes_mut().and_then(|ns| ns.get_mut(*i)) {
                            n.bend = b;
                        }
                    }
                }
                d.snap_dirty = true;
                let label = if e == Expr::Pan { format!("{:+.0}%", l.value(p.y) * 100.0) } else { format!("{:.0}%", l.value(p.y) * 100.0) };
                ui.painter().text(p + vec2(12.0, -8.0), Align2::LEFT_BOTTOM, label, fid(11.0), pal::text());
            }
        }
        if down {
            d.pr.expr_drag = Some(g);
        }
    }
    let on_point = resp.hover_pos().is_some_and(|p| hit(p).is_some());
    let does = racks.into_iter().flatten().next().unwrap_or("nothing in this instrument");
    let resp = resp.on_hover_cursor(if on_point { CursorIcon::Grab } else { CursorIcon::Crosshair });
    resp.hint(format!("Draw a {} curve over the notes ({does}); drag points, right-click removes one. With notes selected, only they change", e.name().to_lowercase()));
}

/// The curves of a clip's notes.
#[cfg(test)]
pub fn curves(d: &DawState, cid: u64, e: Expr) -> Vec<Vec<Point>> {
    match d.project.clip(cid).map(|(_, c)| &c.data) {
        Some(ClipData::Midi(n)) => n.iter().map(|n| n.bend.as_ref().map_or(Vec::new(), |b| b.curve(e).clone())).collect(),
        _ => Vec::new(),
    }
}
