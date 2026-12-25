//! Tools for the pitch lines beside drawing: many points at once (with a box to scale them), a
//! brush that pushes lines, a knife across notes, and performing a line while the song plays.

use super::super::theme::*;
use super::pitchlines::Axes;
use crate::daw::bend::{self, Bend, Point};
use crate::daw::project::Note;
use crate::daw::DawState;
use crate::ui::HintExt;
use egui::{pos2, vec2, Color32, CursorIcon, Painter, Pos2, Rect, Stroke, Ui};
use std::sync::Arc;

const NEAR: f32 = 7.0;
/// What a brushed or performed line may be off, in cents.
const FINE: f32 = 4.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Draw,
    Points,
    Brush,
    Cut,
    Perform,
}

impl Tool {
    pub const ALL: [Tool; 5] = [Tool::Draw, Tool::Points, Tool::Brush, Tool::Cut, Tool::Perform];
    pub fn name(self) -> &'static str {
        match self {
            Tool::Draw => "Draw",
            Tool::Points => "Points",
            Tool::Brush => "Brush",
            Tool::Cut => "Cut",
            Tool::Perform => "Perform",
        }
    }
    pub fn help(self) -> &'static str {
        match self {
            Tool::Draw => "Draw over a note, add and drag single points",
            Tool::Points => "Drag a box around points, then move them together; pull the sides of their box to stretch them. Delete removes them",
            Tool::Brush => "Push the lines up and down with a soft brush (Alt: smooth them)",
            Tool::Cut => "Drag a line across notes to cut them where it crosses",
            Tool::Perform => "Press play, then hold the button and move up and down: the line of the note that sounds is recorded. In the lane below it records pressure, slide or pan",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Keep {
    #[default]
    Both,
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

enum Drag {
    /// Selecting: where it began, and the points selected before (with Shift).
    Box(Pos2, Vec<(usize, usize)>),
    Move { orig: Vec<Note>, sel: Vec<(usize, usize)>, grab: (usize, usize), press: Pos2, moved: bool },
    Scale { orig: Vec<Note>, sel: Vec<(usize, usize)>, side: Side, moved: bool },
    /// Each brushed note's line in even steps, and the pointer's last place.
    Brush { lines: Vec<(usize, Vec<f32>)>, last: Pos2 },
    Cut(Pos2),
    /// What was drawn on each note so far.
    Perform(Vec<(usize, Note, Vec<Point>)>),
    /// A vibrato pulled up from the handle over a note.
    Vibrato { note: usize, orig: Note, press: Pos2, moved: bool },
}

pub struct LineTools {
    pub tool: Tool,
    /// The selected points: (note, point).
    pub sel: Vec<(usize, usize)>,
    /// The brush's width in pixels.
    pub brush: f32,
    pub keep: Keep,
    /// A copied line: its points and vibrato, and the length of its note.
    copied: Option<(Bend, f64)>,
    drag: Option<Drag>,
}

impl Default for LineTools {
    fn default() -> Self {
        Self { tool: Tool::Draw, sel: Vec::new(), brush: 60.0, keep: Keep::Both, copied: None, drag: None }
    }
}

impl LineTools {
    pub fn busy(&self) -> bool {
        self.drag.is_some()
    }
}

fn points(n: &Note) -> &[Point] {
    n.bend.as_ref().map_or(&[], |b| &b.points)
}

fn place(ax: &Axes, n: &Note, q: &Point) -> Pos2 {
    ax.at(n.start + q.t, n.pitch() + q.semis as f64)
}

/// The notes with the selected points changed by `f` (beat, pitch) -> the same; the points
/// that are selected now (they may have changed places).
fn change(orig: &[Note], sel: &[(usize, usize)], f: impl Fn(f64, f64) -> (f64, f64)) -> (Vec<Note>, Vec<(usize, usize)>) {
    let mut out = orig.to_vec();
    let mut now = Vec::new();
    for (i, n) in out.iter_mut().enumerate().filter(|(i, _)| sel.iter().any(|s| s.0 == *i)) {
        let mut line: Vec<(Point, bool)> = points(n).iter().enumerate().map(|(j, q)| (*q, sel.contains(&(i, j)))).collect();
        for (q, _) in line.iter_mut().filter(|q| q.1) {
            let (b, p) = f(n.start + q.t, n.pitch() + q.semis as f64);
            q.t = (b - n.start).clamp(0.0, n.len);
            q.semis = ((p - n.pitch()) as f32).clamp(-bend::MAX_SEMIS, bend::MAX_SEMIS);
        }
        line.sort_by(|a, b| a.0.t.total_cmp(&b.0.t));
        now.extend(line.iter().enumerate().filter(|q| q.1 .1).map(|(j, _)| (i, j)));
        set_points(n, line.into_iter().map(|q| q.0).collect());
    }
    (out, now)
}

/// (Kept even when flat: the points stay to be dragged.)
fn set_points(n: &mut Note, p: Vec<Point>) {
    let mut b = n.bend.as_deref().cloned().unwrap_or_default();
    b.points = p;
    n.bend = b.clean().map(Arc::new);
}

fn write(d: &mut DawState, notes: &[Note]) {
    if let Some(ns) = d.selected_notes_mut().filter(|ns| ns.len() == notes.len()) {
        for (n, o) in ns.iter_mut().zip(notes) {
            n.bend.clone_from(&o.bend);
        }
    }
    d.snap_dirty = true;
}

/// Removes the selected points; false when there are none.
pub fn delete_points(d: &mut DawState) -> bool {
    let sel = std::mem::take(&mut d.pr.lines.sel);
    if sel.is_empty() || !d.pr.pitch || d.pr.lines.tool != Tool::Points {
        return false;
    }
    d.push_undo();
    if let Some(ns) = d.selected_notes_mut() {
        for (i, n) in ns.iter_mut().enumerate() {
            if sel.iter().any(|s| s.0 == i) {
                let left = points(n).iter().enumerate().filter(|(j, _)| !sel.contains(&(i, *j))).map(|q| *q.1).collect();
                set_points(n, left);
            }
        }
    }
    d.snap_dirty = true;
    true
}

/// Each selected point (or every point of the selected notes) nearer to its neighbours.
pub fn smooth(d: &mut DawState) {
    let sel = if d.pr.lines.tool == Tool::Points { d.pr.lines.sel.clone() } else { Vec::new() };
    d.push_undo();
    if let Some(ns) = d.selected_notes_mut() {
        let any = ns.iter().any(|n| n.selected);
        for (i, n) in ns.iter_mut().enumerate() {
            let p = points(n).to_vec();
            let on = |j: usize| if sel.is_empty() { !any || n.selected } else { sel.contains(&(i, j)) };
            if p.len() < 3 || !(0..p.len()).any(on) {
                continue;
            }
            let new = (0..p.len()).map(|j| if on(j) && j > 0 && j + 1 < p.len() { Point { semis: p[j].semis * 0.5 + (p[j - 1].semis + p[j + 1].semis) * 0.25, ..p[j] } } else { p[j] }).collect();
            set_points(n, new);
        }
    }
    d.snap_dirty = true;
}

/// The buttons of the tools, in the Pitch row.
pub fn toolbar(d: &mut DawState, ui: &mut Ui) {
    for t in Tool::ALL {
        if ui.selectable_label(d.pr.lines.tool == t, t.name()).hint(t.help()).clicked() {
            d.pr.lines.tool = t;
            d.pr.lines.sel.clear();
        }
    }
    match d.pr.lines.tool {
        Tool::Brush => {
            ui.add(egui::DragValue::new(&mut d.pr.lines.brush).range(10.0..=400.0).suffix(" px")).hint("The brush's width");
        }
        Tool::Cut => {
            for (k, name, hint) in [(Keep::Both, "Keep both", "Both parts stay"), (Keep::Left, "Keep left", "What comes after the cut goes"), (Keep::Right, "Keep right", "What comes before the cut goes")] {
                ui.selectable_value(&mut d.pr.lines.keep, k, name).hint(hint);
            }
        }
        _ => {}
    }
    ui.separator();
    if ui.button("Smooth").hint("Even out the selected points, or the lines of the selected notes").clicked() {
        smooth(d);
    }
    let first = d.selected_notes_mut().and_then(|ns| ns.iter().find(|n| n.selected && n.bend.is_some()).cloned());
    if ui.add_enabled(first.is_some(), egui::Button::new("Copy line")).hint("Copy the pitch line and vibrato of the selected note").clicked() {
        if let Some(n) = first {
            let b = n.bend.as_deref().cloned().unwrap_or_default();
            d.pr.lines.copied = Some((Bend { points: b.points, vibrato: b.vibrato, ..Default::default() }, n.len));
        }
    }
    if ui.add_enabled(d.pr.lines.copied.is_some(), egui::Button::new("Paste line")).hint("Give it to the selected notes (or all), stretched to their lengths").clicked() {
        if let Some((b, len)) = d.pr.lines.copied.clone() {
            d.push_undo();
            super::pitchlines::change(d, |n, _| {
                let s = b.stretch(n.len / len.max(1e-6));
                Bend { points: s.points, vibrato: s.vibrato, ..n.bend.as_deref().cloned().unwrap_or_default() }.clean().map(Arc::new)
            });
        }
    }
}

/// The handle over a selected note that pulls vibrato up.
fn vibrato_handle(ax: &Axes, n: &Note) -> Pos2 {
    ax.at(n.start + n.len / 2.0, n.pitch()) - vec2(0.0, ax.key_h * 0.5 + 9.0)
}

/// The handle while drawing. True when it is busy with the pointer.
pub fn vibrato(d: &mut DawState, ui: &mut Ui, notes: &[Note], ax: &Axes, over: bool, p: &Painter) -> bool {
    let (pressed, down, origin, ptr) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.press_origin(), i.pointer.interact_pos()));
    if d.pr.lines.drag.is_none() {
        let mut on = None;
        for (i, n) in notes.iter().enumerate().filter(|(_, n)| n.selected && !n.slide && (n.len as f32) * ax.ppb > 24.0) {
            let c = vibrato_handle(ax, n);
            let near = ptr.is_some_and(|q| q.distance(c) <= NEAR);
            let s = Stroke::new(lw(1.5), if near { pal::accent() } else { pal::pitch_line() });
            p.add(egui::Shape::line((0..=12).map(|k| c + vec2(k as f32 - 6.0, -(k as f32 / 12.0 * std::f32::consts::TAU).sin() * 3.0)).collect(), s));
            if near && over {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
            }
            if pressed && over && origin.is_some_and(|q| q.distance(c) <= NEAR) {
                on = Some((i, n.clone()));
            }
        }
        if let (Some((note, orig)), Some(press)) = (on, origin) {
            d.pr.lines.drag = Some(Drag::Vibrato { note, orig, press, moved: false });
        }
    }
    let Some(Drag::Vibrato { note, orig, press, mut moved }) = d.pr.lines.drag.take_if(|g| matches!(g, Drag::Vibrato { .. })) else { return false };
    let Some(q) = ptr.filter(|_| down) else { return true };
    if !moved && q.distance(press) > 3.0 {
        d.push_undo();
        moved = true;
    }
    if moved {
        let old = orig.bend.as_ref().and_then(|b| b.vibrato);
        let mut v = old.unwrap_or(bend::NoteVibrato { depth: 0.0, ..Default::default() });
        v.depth = (v.depth + (press.y - q.y) / ax.key_h * 1200.0 / ax.edo as f32).max(0.0);
        v.rate = (v.rate * ((q.x - press.x) / 200.0).exp()).clamp(0.1, 50.0);
        let mut b = orig.bend.as_deref().cloned().unwrap_or_default();
        b.vibrato = (v.depth > 0.0).then_some(v);
        if let Some(n) = d.selected_notes_mut().and_then(|n| n.get_mut(note)) {
            n.bend = b.clean().map(Arc::new);
        }
        d.snap_dirty = true;
        super::pitchlines::tip(p, q, &format!("{:.0} cents, {:.1} {}", v.depth, v.rate, if v.synced { "/ beat" } else { "Hz" }));
    }
    d.pr.lines.drag = Some(Drag::Vibrato { note, orig, press, moved });
    true
}

/// The notes a brush or a performance works on at `beat`: the selected ones there, or the one
/// whose line is nearest.
fn under(notes: &[Note], ax: &Axes, p: Pos2, beat: f64) -> Vec<usize> {
    let there: Vec<usize> = (0..notes.len()).filter(|&i| !notes[i].slide && (notes[i].start..notes[i].start + notes[i].len).contains(&beat)).collect();
    let sel: Vec<usize> = there.iter().copied().filter(|&i| notes[i].selected).collect();
    if !sel.is_empty() {
        return sel;
    }
    let far = |i: &usize| {
        let n = &notes[*i];
        (ax.at(beat, n.pitch() + bend::value(points(n), beat - n.start).unwrap_or(0.0) as f64).y - p.y).abs()
    };
    there.into_iter().min_by(|a, b| far(a).total_cmp(&far(b))).into_iter().collect()
}

/// The beats where the way from `a` to `b` crosses each note's line.
pub(super) fn crossings(notes: &[Note], ax: &Axes, a: Pos2, b: Pos2) -> Vec<(usize, f64)> {
    let mut out = Vec::new();
    for (i, n) in notes.iter().enumerate().filter(|(_, n)| !n.slide) {
        let side = |k: usize| {
            let q = a + (b - a) * (k as f32 / 200.0);
            let beat = ax.beat(q.x);
            let on = (n.start..=n.start + n.len).contains(&beat);
            on.then(|| (beat, q.y - ax.at(beat, n.pitch() + bend::value(points(n), beat - n.start).unwrap_or(0.0) as f64).y))
        };
        let hit = (0..200).find_map(|k| match (side(k), side(k + 1)) {
            (Some((x, u)), Some((y, v))) if (u <= 0.0) != (v <= 0.0) => Some((x + y) / 2.0),
            _ => None,
        });
        out.extend(hit.map(|t| (i, t)));
    }
    out
}

fn cut(d: &mut DawState, at: Vec<(usize, f64)>, snap: f64) {
    let keep = d.pr.lines.keep;
    let at: Vec<(usize, f64)> = at.into_iter().map(|(i, t)| (i, super::snap_beat(t, snap))).collect();
    let Some(ns) = d.selected_notes_mut() else { return };
    let inside = |i: usize, t: f64, ns: &[Note]| ns.get(i).is_some_and(|n| t > n.start + 1e-6 && t < n.start + n.len - 1e-6);
    if !at.iter().any(|&(i, t)| inside(i, t, ns)) {
        return;
    }
    d.push_undo();
    let Some(ns) = d.selected_notes_mut() else { return };
    let mut more = Vec::new();
    for (i, t) in at {
        if !inside(i, t, ns) {
            continue;
        }
        let n = ns[i].clone();
        let (left, right) = (n.part(0.0, t - n.start), n.part(t - n.start, n.start + n.len - t));
        match keep {
            Keep::Both => {
                ns[i] = left;
                more.push(right);
            }
            Keep::Left => ns[i] = left,
            Keep::Right => ns[i] = right,
        }
    }
    ns.extend(more);
    super::pianoroll::sort_notes(ns);
    d.snap_dirty = true;
}

/// The tools' pointer work, while one other than Draw is chosen. `playing`: the beat that
/// sounds now.
#[allow(clippy::too_many_arguments)]
pub fn interact(d: &mut DawState, ui: &mut Ui, notes: &[Note], ax: &Axes, over: bool, playing: Option<f64>, p: &Painter) {
    let (pressed, right, down, origin, ptr, mods) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.pointer.primary_down(), i.pointer.press_origin(), i.pointer.interact_pos(), i.modifiers));
    let free = mods.shift || mods.alt;
    let snap = if free { 0.0 } else { d.pr.snap };
    let ks = d.project.key_scale;
    let tool = d.pr.lines.tool;
    d.pr.lines.sel.retain(|s| notes.get(s.0).is_some_and(|n| s.1 < points(n).len()));
    let sel = d.pr.lines.sel.clone();
    // the box around the selected points
    let bounds = (tool == Tool::Points && sel.len() > 1).then(|| Rect::from_points(&sel.iter().map(|&(i, j)| place(ax, &notes[i], &points(&notes[i])[j])).collect::<Vec<_>>()).expand(9.0));
    let side_at = |q: Pos2| {
        let r = bounds?;
        let near = |c: Pos2| q.distance(c) <= NEAR;
        [(Side::Left, r.left_center()), (Side::Right, r.right_center()), (Side::Top, r.center_top()), (Side::Bottom, r.center_bottom())].into_iter().find(|s| near(s.1)).map(|s| s.0)
    };
    let point_at = |q: Pos2| {
        let all = || notes.iter().enumerate().flat_map(|(i, n)| points(n).iter().enumerate().map(move |(j, x)| (i, j, place(ax, n, x))));
        all().filter(|x| x.2.distance(q) <= NEAR).min_by(|a, b| a.2.distance(q).total_cmp(&b.2.distance(q))).map(|x| (x.0, x.1))
    };

    if let Some(q) = origin.filter(|_| pressed && over && d.pr.lines.drag.is_none()) {
        match tool {
            Tool::Points => {
                if let Some(side) = side_at(q) {
                    d.pr.lines.drag = Some(Drag::Scale { orig: notes.to_vec(), sel: sel.clone(), side, moved: false });
                } else if let Some(at) = point_at(q) {
                    let mut sel = sel.clone();
                    if !sel.contains(&at) {
                        if !mods.shift {
                            sel.clear();
                        }
                        sel.push(at);
                    } else if mods.shift {
                        sel.retain(|s| *s != at);
                    }
                    d.pr.lines.sel = sel.clone();
                    if sel.contains(&at) {
                        d.pr.lines.drag = Some(Drag::Move { orig: notes.to_vec(), sel, grab: at, press: q, moved: false });
                    }
                } else {
                    d.pr.lines.drag = Some(Drag::Box(q, if mods.shift { sel.clone() } else { Vec::new() }));
                }
            }
            Tool::Brush => {
                let on = under(notes, ax, q, ax.beat(q.x));
                let on: Vec<usize> = if on.iter().any(|&i| notes[i].selected) { (0..notes.len()).filter(|&i| notes[i].selected && !notes[i].slide).collect() } else { on };
                let lines = on
                    .into_iter()
                    .filter(|&i| notes[i].len > 0.0)
                    .map(|i| {
                        let n = &notes[i];
                        let steps = ((n.len * 48.0) as usize).clamp(48, 1500);
                        (i, (0..=steps).map(|k| bend::value(points(n), n.len * k as f64 / steps as f64).unwrap_or(0.0)).collect())
                    })
                    .collect();
                d.push_undo();
                d.pr.lines.drag = Some(Drag::Brush { lines, last: q });
            }
            Tool::Cut => d.pr.lines.drag = Some(Drag::Cut(q)),
            Tool::Perform if playing.is_some() => {
                d.push_undo();
                d.pr.lines.drag = Some(Drag::Perform(Vec::new()));
            }
            _ => {}
        }
    }
    if right && over && tool == Tool::Points {
        if let Some(at) = origin.and_then(point_at) {
            d.pr.lines.sel = vec![at];
            delete_points(d);
            return;
        }
    }

    let Some(mut g) = d.pr.lines.drag.take() else {
        // nothing going on: the box and its handles, the brush, the cursor
        let hover = ptr.filter(|_| over);
        if let Some(r) = bounds {
            p.rect_stroke(r, 0.0, Stroke::new(lw(1.0), pal::accent()), egui::StrokeKind::Inside);
            for c in [r.left_center(), r.right_center(), r.center_top(), r.center_bottom()] {
                p.rect_filled(Rect::from_center_size(c, vec2(7.0, 7.0)), 0.0, pal::accent());
            }
        }
        match (tool, hover) {
            (Tool::Points, Some(q)) => match side_at(q) {
                Some(Side::Left | Side::Right) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                Some(_) => ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical),
                None if point_at(q).is_some() => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                None => ui.ctx().set_cursor_icon(CursorIcon::Crosshair),
            },
            (Tool::Brush, Some(q)) => {
                p.circle_stroke(q, d.pr.lines.brush / 2.0, Stroke::new(lw(1.0), pal::pitch_line()));
            }
            (Tool::Cut, Some(_)) => ui.ctx().set_cursor_icon(CursorIcon::Crosshair),
            (Tool::Perform, Some(q)) if playing.is_none() => super::pitchlines::tip(p, q, "Press play first"),
            _ => {}
        }
        draw_selected(p, ax, notes, &sel);
        return;
    };
    let Some(q) = ptr else { return };
    let mut keep_on = down;
    match &mut g {
        Drag::Box(from, before) => {
            let r = Rect::from_two_pos(*from, q);
            let mut now = before.clone();
            for (i, n) in notes.iter().enumerate() {
                now.extend(points(n).iter().enumerate().filter(|(_, x)| r.contains(place(ax, n, x))).map(|(j, _)| (i, j)).filter(|s| !before.contains(s)));
            }
            d.pr.lines.sel = now;
            p.rect_filled(r, 0.0, pal::sel());
            p.rect_stroke(r, 0.0, Stroke::new(lw(1.0), pal::accent()), egui::StrokeKind::Inside);
        }
        Drag::Move { orig, sel, grab, press, moved } => {
            if !*moved && q.distance(*press) > 3.0 {
                d.push_undo();
                *moved = true;
            }
            if *moved {
                // the grabbed point lands on the grid and the rows, the others go along
                let n = &orig[grab.0];
                let at = points(n)[grab.1];
                let (beat, pitch) = (n.start + at.t, n.pitch() + at.semis as f64);
                let db = if (q.x - press.x).abs() < 4.0 { 0.0 } else { super::snap_beat(beat + ax.beat(q.x) - ax.beat(press.x), snap) - beat };
                let to = pitch + ax.pitch(q.y) - ax.pitch(press.y);
                let dp = if (q.y - press.y).abs() < 3.0 { 0.0 } else { super::pitchlines::on_rows(to, &ks, free) - pitch };
                let (new, now) = change(orig, sel, |b, p| (b + db, p + dp));
                write(d, &new);
                d.pr.lines.sel = now;
                super::pitchlines::tip(p, q, &format!("{dp:+.2} st, {db:+.2} beats"));
            }
        }
        Drag::Scale { orig, sel, side, moved } => {
            if !*moved {
                d.push_undo();
                *moved = true;
            }
            let all: Vec<(f64, f64)> = sel.iter().map(|&(i, j)| (orig[i].start + points(&orig[i])[j].t, orig[i].pitch() + points(&orig[i])[j].semis as f64)).collect();
            let least = |f: fn(&(f64, f64)) -> f64| all.iter().map(f).fold(f64::MAX, f64::min);
            let most = |f: fn(&(f64, f64)) -> f64| all.iter().map(f).fold(f64::MIN, f64::max);
            let (b0, b1, p0, p1) = (least(|x| x.0), most(|x| x.0), least(|x| x.1), most(|x| x.1));
            let beat = super::snap_beat(ax.beat(q.x), snap);
            let pitch = ax.pitch(q.y);
            let k = |from: f64, to: f64, now: f64| if (to - from).abs() < 1e-6 { 1.0 } else { (now - from) / (to - from) };
            let (kt, kp) = match side {
                Side::Left => (k(b1, b0, beat).max(0.0), 1.0),
                Side::Right => (k(b0, b1, beat).max(0.0), 1.0),
                Side::Top => (1.0, k(p0, p1, pitch)),
                Side::Bottom => (1.0, k(p1, p0, pitch)),
            };
            let fixed = (if *side == Side::Left { b1 } else { b0 }, if *side == Side::Bottom { p1 } else { p0 });
            let (new, now) = change(orig, sel, |b, p| (fixed.0 + (b - fixed.0) * kt, fixed.1 + (p - fixed.1) * kp));
            write(d, &new);
            d.pr.lines.sel = now;
            super::pitchlines::tip(p, q, &format!("{:.0}%", if kt != 1.0 { kt } else { kp } * 100.0));
        }
        Drag::Brush { lines, last } => {
            let r = d.pr.lines.brush / 2.0;
            let by = (ax.pitch(q.y) - ax.pitch(last.y)) as f32;
            let mut new = notes.to_vec();
            for (i, line) in lines.iter_mut() {
                let Some(n) = new.get_mut(*i) else { continue };
                let steps = line.len() - 1;
                let was = line.clone();
                for (k, v) in line.iter_mut().enumerate() {
                    let x = ax.at(n.start + n.len * k as f64 / steps as f64, 0.0).x;
                    // (all along the way since the last frame)
                    let far = if (last.x.min(q.x)..=last.x.max(q.x)).contains(&x) { 0.0 } else { (x - last.x).abs().min((x - q.x).abs()) };
                    if far >= r {
                        continue;
                    }
                    let w = 0.5 + 0.5 * (far / r * std::f32::consts::PI).cos();
                    if mods.alt {
                        let m = (k.saturating_sub(3)..=(k + 3).min(steps)).map(|m| was[m]).sum::<f32>() / ((k + 3).min(steps) - k.saturating_sub(3) + 1) as f32;
                        *v += (m - *v) * w * 0.5;
                    } else {
                        *v = (*v + by * w).clamp(-bend::MAX_SEMIS, bend::MAX_SEMIS);
                    }
                }
                let len = n.len;
                let line: Vec<Point> = line.iter().enumerate().map(|(k, v)| Point { t: len * k as f64 / steps as f64, semis: *v, curve: 0.0 }).collect();
                n.bend = bend::with_line(n, bend::simplify(&line, FINE));
            }
            write(d, &new);
            *last = q;
            p.circle_stroke(q, r, Stroke::new(lw(1.5), pal::pitch_line()));
        }
        Drag::Cut(from) => {
            p.line_segment([*from, q], Stroke::new(lw(1.5), pal::accent()));
            let at = crossings(notes, ax, *from, q);
            for &(i, t) in &at {
                let t = super::snap_beat(t, snap);
                let c = ax.at(t, notes[i].pitch() + bend::value(points(&notes[i]), t - notes[i].start).unwrap_or(0.0) as f64);
                p.line_segment([c - vec2(0.0, ax.key_h), c + vec2(0.0, ax.key_h)], Stroke::new(lw(2.0), Color32::WHITE));
            }
            if !down {
                cut(d, at, snap);
            }
        }
        Drag::Perform(done) => match playing {
            None => keep_on = false,
            Some(beat) => {
                for i in under(notes, ax, q, beat) {
                    let at = match done.iter().position(|x| x.0 == i) {
                        Some(at) => at,
                        None => {
                            done.push((i, notes[i].clone(), Vec::new()));
                            done.len() - 1
                        }
                    };
                    let (_, n, path) = &mut done[at];
                    let t = beat - n.start;
                    // round again in a loop: this pass counts
                    if path.last().is_some_and(|l| l.t >= t) {
                        path.retain(|x| x.t < t);
                    }
                    path.push(Point { t, semis: ((ax.pitch(q.y) - n.pitch()) as f32).clamp(-bend::MAX_SEMIS, bend::MAX_SEMIS), curve: 0.0 });
                    let bend = bend::with_line(n, bend::redraw(&bend::line_of(n), &bend::simplify(path, FINE)));
                    if let Some(x) = d.selected_notes_mut().and_then(|ns| ns.get_mut(i)) {
                        x.bend = bend;
                    }
                    d.snap_dirty = true;
                }
                p.circle_filled(pos2(ax.at(beat, 0.0).x, q.y), 4.0, pal::accent());
                ui.ctx().request_repaint();
            }
        },
        Drag::Vibrato { .. } => {}
    }
    draw_selected(p, ax, notes, &sel);
    if keep_on {
        d.pr.lines.drag = Some(g);
    }
}

fn draw_selected(p: &Painter, ax: &Axes, notes: &[Note], sel: &[(usize, usize)]) {
    for &(i, j) in sel {
        if let Some(q) = notes.get(i).and_then(|n| points(n).get(j)) {
            p.circle_filled(place(ax, &notes[i], q), 5.0, pal::note_selected());
        }
    }
}
