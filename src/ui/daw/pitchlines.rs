//! Pitch lines on the notes of the piano roll: drawing them, and editing them by hand while
//! **Pitch** is on.

use super::super::theme::*;
use crate::daw::bend::{self, Point};
use crate::daw::project::{ClipData, KeyScale, Note};
use crate::daw::tuning::{pitch_row, row_pitch};
use crate::daw::DawState;
use crate::ui::HintExt;
use egui::{pos2, vec2, Align2, Color32, CursorIcon, Painter, Pos2, Rect, RichText, Stroke, Ui};

/// How close to a point or a line counts as on it.
const NEAR: f32 = 7.0;
/// Freehand lines are simplified to this many cents.
const DRAWN_CENTS: f32 = 5.0;

/// Where beats and pitches are on the screen.
#[derive(Clone, Copy)]
pub struct Axes {
    pub grid: Rect,
    pub view_beat: f64,
    pub ppb: f32,
    pub top_key: f32,
    pub key_h: f32,
    pub edo: u8,
    pub fold: crate::daw::tuning::Fold,
}

impl Axes {
    pub(super) fn at(&self, beat: f64, pitch: f64) -> Pos2 {
        pos2(self.grid.left() + ((beat - self.view_beat) as f32) * self.ppb, self.grid.top() + (self.top_key - self.fold.line(pitch_row(pitch, self.edo)) as f32 - 0.5) * self.key_h)
    }
    pub(super) fn beat(&self, x: f32) -> f64 {
        self.view_beat + ((x - self.grid.left()) / self.ppb) as f64
    }
    pub(super) fn pitch(&self, y: f32) -> f64 {
        self.fold.row((self.top_key - (y - self.grid.top()) / self.key_h) as f64 - 0.5) * 12.0 / self.edo as f64
    }
}

#[derive(Clone)]
enum Kind {
    /// Freehand: (beats from the note's start, semitones from its pitch).
    Draw(Vec<Point>),
    Point(usize),
    /// The segment after this point: a drag bends it, a click puts a point there.
    Segment(usize),
}

#[derive(Clone)]
pub struct LineDrag {
    note: usize,
    orig: Note,
    kind: Kind,
    press: Pos2,
    moved: bool,
    /// Where the freehand line was last, in beats from the note.
    last: f64,
}

/// `pitch`, on the rows (of the scale) unless `free`.
pub(super) fn on_rows(pitch: f64, ks: &KeyScale, free: bool) -> f64 {
    if free { pitch } else { row_pitch(ks.snap_key(pitch_row(pitch, ks.edo).round() as i32), ks.edo) }
}

/// A few words beside the pointer.
pub(super) fn tip(painter: &Painter, p: Pos2, text: &str) {
    let r = painter.text(p + vec2(14.0, -16.0), Align2::LEFT_BOTTOM, text, fid(11.0), Color32::WHITE);
    painter.rect_filled(r.expand(3.0), cr(3.0), Color32::from_black_alpha(200));
    painter.text(p + vec2(14.0, -16.0), Align2::LEFT_BOTTOM, text, fid(11.0), Color32::WHITE);
}

/// Semitones from the note where the pointer is; on the rows (of the scale) unless `free`.
fn semis_at(pitch: f64, note: &Note, ks: &KeyScale, free: bool) -> f32 {
    ((on_rows(pitch, ks, free) - note.pitch()) as f32).clamp(-bend::MAX_SEMIS, bend::MAX_SEMIS)
}

/// The lines over the notes: faint unless they are being edited.
pub fn draw(p: &Painter, notes: &[Note], ax: &Axes, bps: f64, editing: bool) {
    for n in notes.iter().filter(|n| !n.slide && (editing || n.bend.as_ref().is_some_and(|b| b.moves_pitch()))) {
        let (a, b) = (ax.at(n.start, 0.0).x.max(ax.grid.left()), ax.at(n.start + n.len, 0.0).x.min(ax.grid.right()));
        if a >= b {
            continue;
        }
        let steps = ((b - a) / 2.0).ceil().clamp(1.0, 4000.0) as usize;
        let line: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let x = a + (b - a) * i as f32 / steps as f32;
                let t = ax.beat(x) - n.start;
                ax.at(n.start + t, n.pitch() + n.bend.as_ref().map_or(0.0, |b| b.at(t, t.max(0.0) / bps.max(1e-6))))
            })
            .collect();
        let col = if editing { pal::pitch_line() } else { pal::pitch_line().gamma_multiply(0.6) };
        backdrop::curve(p, Glows::Curves, line, Stroke::new(lw(if editing && n.selected { 2.5 } else { 1.5 }), col));
        if editing {
            for q in n.bend.iter().flat_map(|b| &b.points) {
                let c = ax.at(n.start + q.t, n.pitch() + q.semis as f64);
                p.circle_filled(c, if n.selected { 4.0 } else { 3.0 }, col);
                p.circle_stroke(c, if n.selected { 4.0 } else { 3.0 }, Stroke::new(lw(1.0), pal::note_edge()));
            }
        }
    }
}

/// The line a clip was traced from, behind its notes.
pub fn draw_traced(p: &Painter, line: &[(f64, f32)], ax: &Axes) {
    let stroke = Stroke::new(lw(1.5), pal::wave().gamma_multiply(0.7));
    for part in line.split(|q| q.1.is_nan()) {
        let (a, b) = (ax.beat(ax.grid.left()), ax.beat(ax.grid.right()));
        let part = &part[part.partition_point(|q| q.0 < a).saturating_sub(1)..(part.partition_point(|q| q.0 <= b) + 1).min(part.len())];
        if part.len() > 1 {
            p.add(egui::Shape::line(part.iter().map(|q| ax.at(q.0, q.1 as f64)).collect(), stroke));
        }
    }
}

/// What is under the pointer: a note and a point or segment of its line, or else the note
/// whose line is nearest at that time (to draw on).
fn hit(notes: &[Note], ax: &Axes, p: Pos2) -> Option<(usize, Option<Kind>)> {
    let beat = ax.beat(p.x);
    let mut near: Option<(f32, usize)> = None;
    for (i, n) in notes.iter().enumerate().filter(|(_, n)| !n.slide) {
        let line = bend::line_of(n);
        if n.bend.as_ref().is_some_and(|b| !b.points.is_empty()) {
            if let Some(j) = line.iter().position(|q| ax.at(n.start + q.t, n.pitch() + q.semis as f64).distance(p) <= NEAR) {
                return Some((i, Some(Kind::Point(j))));
            }
        }
        if (n.start..=n.start + n.len).contains(&beat) {
            let v = bend::value(&line, beat - n.start).unwrap_or(0.0) as f64;
            let d = (ax.at(beat, n.pitch() + v).y - p.y).abs() - if n.selected { 0.5 } else { 0.0 };
            if near.is_none_or(|(b, _)| d < b) {
                near = Some((d, i));
            }
        }
    }
    let (d, i) = near?;
    let line = bend::line_of(&notes[i]);
    let seg = line.partition_point(|q| q.t <= beat - notes[i].start).clamp(1, line.len().max(2) - 1) - 1;
    Some((i, (d <= NEAR).then_some(Kind::Segment(seg))))
}

/// Editing with the pointer. True when it is busy with a line (or picked a note).
#[allow(clippy::too_many_arguments)]
pub fn interact(d: &mut DawState, ui: &mut Ui, notes: &[Note], ax: &Axes, over: bool, painter: &Painter) -> bool {
    let (pressed_l, pressed_r, down, origin, ptr, mods) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.pointer.any_down(), i.pointer.press_origin(), i.pointer.interact_pos(), i.modifiers));
    let free = mods.shift || mods.alt;
    let ks = d.project.key_scale;
    let snap = if free { 0.0 } else { d.pr.snap };
    let set = |d: &mut DawState, i: usize, b| {
        if let Some(n) = d.selected_notes_mut().and_then(|n| n.get_mut(i)) {
            n.bend = b;
        }
        d.snap_dirty = true;
    };

    if over && d.pr.line_drag.is_none() {
        if let Some(p) = origin.filter(|_| pressed_r) {
            if let Some((i, Some(Kind::Point(j)))) = hit(notes, ax, p) {
                d.push_undo();
                let mut line = bend::line_of(&notes[i]);
                line.remove(j);
                set(d, i, bend::with_line(&notes[i], line));
            }
            return true;
        }
        if let Some(p) = origin.filter(|_| pressed_l && !mods.command) {
            let Some((i, kind)) = hit(notes, ax, p) else {
                if let Some(ns) = d.selected_notes_mut() {
                    ns.iter_mut().for_each(|n| n.selected = false);
                }
                return true;
            };
            if let Some(ns) = d.selected_notes_mut() {
                for (j, n) in ns.iter_mut().enumerate() {
                    n.selected = j == i || (n.selected && (mods.shift || notes[i].selected));
                }
            }
            d.pr.line_drag = Some(LineDrag { note: i, orig: notes[i].clone(), kind: kind.unwrap_or(Kind::Draw(Vec::new())), press: p, moved: false, last: 0.0 });
        } else if let Some(p) = ptr.filter(|_| !down) {
            match hit(notes, ax, p) {
                Some((_, Some(Kind::Point(_)))) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                Some((_, Some(_))) => ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical),
                Some(_) => ui.ctx().set_cursor_icon(CursorIcon::Crosshair),
                None => {}
            }
        }
    }

    let Some(mut g) = d.pr.line_drag.take() else { return false };
    let Some(p) = ptr else { return true };
    let n = g.orig.clone();
    let time = |x: f32| (ax.beat(x) - n.start).clamp(0.0, n.len);
    if !down {
        // a click on the line or beside it puts a point there
        if !g.moved && !matches!(g.kind, Kind::Point(_)) {
            d.push_undo();
            let mut t = time(g.press.x);
            if snap > 0.0 {
                t = (super::snap_beat(n.start + t, snap) - n.start).clamp(0.0, n.len);
            }
            let line = bend::line_of(&n);
            let semis = match g.kind {
                Kind::Segment(_) => bend::value(&line, t).unwrap_or(0.0),
                _ => semis_at(ax.pitch(g.press.y), &n, &ks, free),
            };
            let mut new: Vec<Point> = line.into_iter().filter(|q| (q.t - t).abs() > 1e-9).collect();
            new.push(Point { t, semis, curve: 0.0 });
            new.sort_by(|a, b| a.t.total_cmp(&b.t));
            // (kept even when flat, so that it can be dragged)
            let mut b = n.bend.as_deref().cloned().unwrap_or_default();
            b.points = new;
            set(d, g.note, b.clean().map(std::sync::Arc::new));
        }
        return true;
    }
    if !g.moved && p.distance(g.press) > 3.0 {
        d.push_undo();
        g.moved = true;
    }
    if g.moved {
        let mut line = bend::line_of(&n);
        let mut label = None;
        match &mut g.kind {
            Kind::Draw(path) => {
                if path.is_empty() {
                    g.last = time(g.press.x);
                    path.push(Point { t: g.last, semis: semis_at(ax.pitch(g.press.y), &n, &ks, true), curve: 0.0 });
                }
                // over a sound, on its nearest ridge
                let song = d.project.clip(d.selected_clip.unwrap_or(0)).map_or(0.0, |(_, c)| c.start - c.offset) + n.start;
                let sound = |t: f64, y: f64| if d.pr.behind.follow { super::behind::ridge(d, song + t, y).unwrap_or(y) } else { y };
                let q = Point { t: time(p.x), semis: semis_at(sound(time(p.x), ax.pitch(p.y)), &n, &ks, true), curve: 0.0 };
                // (a quick stroke misses what is between)
                if d.pr.behind.follow && q.t - g.last > 0.02 {
                    let y0 = path.iter().find(|o| o.t == g.last).map_or(ax.pitch(p.y), |o| n.pitch() + o.semis as f64);
                    let steps = (((q.t - g.last) / 0.02) as usize).min(200);
                    for i in 1..steps {
                        let f = i as f64 / steps as f64;
                        let t = g.last + (q.t - g.last) * f;
                        let semis = semis_at(sound(t, y0 + (ax.pitch(p.y) - y0) * f), &n, &ks, true);
                        path.retain(|o| (o.t - t).abs() > 1e-9);
                        let at = path.partition_point(|o| o.t < t);
                        path.insert(at, Point { t, semis, curve: 0.0 });
                    }
                    g.last = path.iter().map(|o| o.t).filter(|t| *t < q.t).fold(g.last, f64::max);
                }
                // going back over it draws that part again
                let last = g.last;
                path.retain(|o| o.t <= last.min(q.t) - 1e-9 || o.t >= last.max(q.t) + 1e-9 || o.t == last);
                let at = path.partition_point(|o| o.t < q.t);
                if path.get(at).is_some_and(|o| o.t == q.t) {
                    path[at] = q;
                } else {
                    path.insert(at, q);
                }
                g.last = q.t;
                line = bend::redraw(&line, &bend::simplify(path, DRAWN_CENTS));
            }
            Kind::Point(j) => {
                let j = (*j).min(line.len() - 1);
                let lo = if j > 0 { line[j - 1].t } else { 0.0 };
                let hi = line.get(j + 1).map_or(n.len, |q| q.t);
                let mut t = time(p.x);
                if snap > 0.0 {
                    t = super::snap_beat(n.start + t, snap) - n.start;
                }
                line[j].t = if (p.x - g.press.x).abs() < 4.0 { line[j].t } else { t.clamp(lo, hi) };
                line[j].semis = semis_at(ax.pitch(p.y), &n, &ks, free);
                label = Some(format!("{:+.2} st", line[j].semis));
            }
            Kind::Segment(j) => {
                let up = line.get(*j + 1).is_none_or(|b| b.semis >= line[*j].semis);
                let by = (p.y - g.press.y) / 80.0;
                if let Some(q) = line.get_mut(*j) {
                    q.curve = (q.curve + if up { by } else { -by }).clamp(-1.0, 1.0);
                }
            }
        }
        set(d, g.note, bend::with_line(&n, line));
        if let Some(l) = label {
            tip(painter, p, &l);
        }
    }
    d.pr.line_drag = Some(g);
    true
}

/// Change the bend of every selected note (all without a selection); `f` gets the note and
/// the one after it.
pub fn change(d: &mut DawState, f: impl Fn(&Note, Option<&Note>) -> Option<std::sync::Arc<bend::Bend>>) {
    if let Some(ns) = d.selected_notes_mut() {
        let any = ns.iter().any(|n| n.selected);
        let all = ns.clone();
        for n in ns.iter_mut().filter(|n| !n.slide && (!any || n.selected)) {
            let next = bend::next_note(&all, n);
            n.bend = f(n, next);
        }
    }
    d.snap_dirty = true;
}

/// The second toolbar row while Pitch is on.
pub fn toolbar(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let sel: Vec<Note> = match d.project.clip(cid).map(|(_, c)| &c.data) {
        Some(ClipData::Midi(n)) => {
            let any = n.iter().any(|n| n.selected);
            n.iter().filter(|n| !n.slide && (!any || n.selected)).cloned().collect()
        }
        _ => Vec::new(),
    };
    crate::ui::phone::row(ui, |ui| {
        ui.label(RichText::new("Pitch").strong().color(pal::pitch_line()));
        super::linetools::toolbar(d, ui);
        ui.separator();
        ui.add_enabled_ui(!sel.is_empty(), |ui| {
            for s in bend::Shape::ALL {
                if ui.button(s.name()).hint(s.help()).clicked() {
                    d.push_undo();
                    change(d, |n, next| bend::shape(s, n, next));
                }
            }
            ui.separator();
            let old = sel.iter().find_map(|n| n.bend.as_ref().and_then(|b| b.vibrato));
            let mut on = old.is_some();
            let mut v = old.unwrap_or_default();
            let mut start = ui.checkbox(&mut on, "Vibrato").hint("Vibrato on the selected notes (or all)").changed();
            let mut changed = start;
            if on {
                let mut val = |ui: &mut Ui, w: egui::DragValue, hint: &str| {
                    let r = ui.add(w).hint(hint);
                    start |= r.drag_started() || (r.changed() && !r.dragged());
                    changed |= r.changed();
                };
                val(ui, egui::DragValue::new(&mut v.depth).range(0.0..=1200.0).speed(1.0).suffix(" cents"), "How far it goes up and down");
                val(ui, egui::DragValue::new(&mut v.rate).range(0.0..=50.0).speed(0.05).max_decimals(2).suffix(if v.synced { " / beat" } else { " Hz" }), "How fast it goes");
                val(ui, egui::DragValue::new(&mut v.delay).range(0.0..=64.0).speed(0.01).max_decimals(2).prefix("after ").suffix(" beats"), "When it starts");
                val(ui, egui::DragValue::new(&mut v.fade).range(0.0..=64.0).speed(0.01).max_decimals(2).prefix("over ").suffix(" beats"), "How long it takes to grow to its depth");
                if ui.checkbox(&mut v.synced, "synced").hint("Speed in waves per beat, following the tempo").changed() {
                    (start, changed) = (true, true);
                }
            }
            if start {
                d.push_undo();
            }
            if changed {
                change(d, |n, _| {
                    let mut b = n.bend.as_deref().cloned().unwrap_or_default();
                    b.vibrato = on.then_some(v);
                    b.clean().map(std::sync::Arc::new)
                });
            }
        });
        if d.project.behind.layers.iter().any(|l| l.on) {
            ui.checkbox(&mut d.pr.behind.follow, "Onto the sound").hint("Lines you draw land on the nearest ridge of the sound behind the notes");
        }
        if d.pr.traced.contains_key(&cid) {
            ui.checkbox(&mut d.pr.show_traced, "Show traced line").hint("The pitch line of the sound these notes were traced from");
        }
        if bends_together(d, cid) {
            ui.label(RichText::new("This instrument bends all its notes together").color(pal::text_dim())).hint("It has no pitch for single notes: with chords, all follow the newest bend. If it knows MPE, turn on MPE in its rack slot");
        }
        ui.label(RichText::new("?").color(pal::text_dim())).hint(
            "Draw over a note: its pitch line · click: add a point\n\
             Drag a point: move it · drag the line: bend it · right-click a point: remove it\n\
             Pull up the wave over a selected note: vibrato (sideways: its speed)\n\
             Points land on keys and the grid (Shift or Alt: anywhere) · Ctrl+drag: box select",
        );
    });
}

pub(super) fn bends_together(d: &DawState, cid: u64) -> bool {
    use crate::daw::project::InstKind;
    d.project.clip(cid).is_some_and(|(t, _)| t.instruments.iter().any(|s| matches!(&s.kind, InstKind::Plugin(p) if !s.mpe && !crate::plugins::caps(&p.plugin).note_pitch)))
}
