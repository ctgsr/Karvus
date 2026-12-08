//! Piano roll for the selected MIDI clip.
//!
//! Mouse: click empty space to add a note (drag right while holding to set its length),
//! drag a note's body to move, its left / right edge to change start / length, Ctrl+drag a
//! note to duplicate, right-click / right-drag to erase, Ctrl+drag empty space to box-select.
//! Alt disables snapping. Keys: arrows move / transpose (Shift = octave / length),
//! Ctrl+C/X/V/D, Delete, Ctrl+A, Esc.

use super::{snap_beat, snap_combo, snap_floor, track_color};
use crate::app::App;
use crate::daw::project::{ClipData, Note};
use crate::daw::{DawState, NoteDrag, NoteDragKind};
use crate::ui::theme::*;
use egui::{pos2, vec2, Align2, Color32, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, Ui};

const KEYS_W: f32 = 56.0;
const VEL_H: f32 = 54.0;
const RULER_H: f32 = 18.0;

fn is_black(k: i32) -> bool {
    matches!(k.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

fn min_len(snap: f64) -> f64 {
    if snap > 0.0 { snap } else { 1.0 / 64.0 }
}

fn len_label(b: f64) -> String {
    let fr = [(4.0, "1 bar"), (2.0, "1/2"), (1.0, "1/4"), (0.5, "1/8"), (0.25, "1/16"), (0.125, "1/32"), (1.0 / 3.0, "1/8T"), (1.0 / 6.0, "1/16T")];
    fr.iter().find(|(v, _)| (v - b).abs() < 1e-6).map(|(_, l)| l.to_string()).unwrap_or_else(|| format!("{b:.3} beats"))
}

fn sort_notes(ns: &mut [Note]) {
    ns.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal).then(a.key.cmp(&b.key)));
}

/// Make the clip long enough for its notes (rounded up to a bar).
fn grow_clip(d: &mut DawState, cid: u64) {
    let bpb = d.project.beats_per_bar.max(1) as f64;
    if let Some((t, i)) = d.project.find_clip_mut(cid) {
        let c = &mut t.clips[i];
        if let ClipData::Midi(ns) = &c.data {
            let end = ns.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
            if end > c.len + 1e-9 {
                c.len = (end / bpb).ceil() * bpb;
            }
        }
    }
}

/// Fit the clip's length horizontally and its notes vertically.
fn fit_view(d: &mut DawState, cid: u64, width: f32, height: f32) {
    let Some((_, c)) = d.project.clip(cid) else { return };
    let len = c.len.max(1.0);
    d.pr.px_per_beat = (width / len as f32).clamp(8.0, 800.0);
    d.pr.view_beat = 0.0;
    if let ClipData::Midi(ns) = &c.data {
        if let (Some(lo), Some(hi)) = (ns.iter().map(|n| n.key).min(), ns.iter().map(|n| n.key).max()) {
            let span = (hi - lo) as f32 + 5.0;
            d.pr.key_h = (height / span).clamp(6.0, 40.0);
            d.pr.top_key = (hi as f32 + 3.0).min(128.0);
        }
    }
}

fn zoom_keys_at(d: &mut DawState, factor: f32, py_from_top: f32) {
    let k = d.pr.top_key - py_from_top / d.pr.key_h;
    d.pr.key_h = (d.pr.key_h * factor).clamp(6.0, 40.0);
    d.pr.top_key = (k + py_from_top / d.pr.key_h).clamp(12.0, 128.0);
}

/// Note editing keys (called from the DAW shortcuts while the piano roll is open).
/// Returns true if it consumed Ctrl+D (so the clip isn't duplicated too).
pub fn keys(app: &mut App, ui: &mut Ui) -> bool {
    let d = &mut app.daw;
    let Some(cid) = d.selected_clip.filter(|c| d.project.clip(*c).map(|(_, c)| c.is_midi()).unwrap_or(false)) else { return false };
    let clip_start = d.project.clip(cid).map(|(_, c)| c.start).unwrap_or(0.0);
    let clip_len = d.project.clip(cid).map(|(_, c)| c.len).unwrap_or(0.0);
    let has_sel = d.selected_notes_mut().map(|n| n.iter().any(|n| n.selected)).unwrap_or(false);
    let step = if d.pr.snap > 0.0 { d.pr.snap } else { 0.25 };
    let cmd = |k: Key| egui::KeyboardShortcut::new(Modifiers::COMMAND, k);
    let mut consumed_d = false;

    // copy / cut / paste / duplicate
    if has_sel && ui.input_mut(|i| i.consume_shortcut(&cmd(Key::C)) || i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
        d.pr.clipboard = d.selected_notes_mut().map(|n| n.iter().filter(|n| n.selected).copied().collect()).unwrap_or_default();
        // egui only reports Ctrl+V when the system clipboard holds text
        ui.ctx().copy_text(format!("{} Karvus notes", d.pr.clipboard.len()));
    }
    if has_sel && ui.input_mut(|i| i.consume_shortcut(&cmd(Key::X)) || i.events.iter().any(|e| matches!(e, egui::Event::Cut))) {
        d.pr.clipboard = d.selected_notes_mut().map(|n| n.iter().filter(|n| n.selected).copied().collect()).unwrap_or_default();
        ui.ctx().copy_text(format!("{} Karvus notes", d.pr.clipboard.len()));
        d.push_undo();
        if let Some(n) = d.selected_notes_mut() {
            n.retain(|n| !n.selected);
        }
        d.snap_dirty = true;
    }
    let paste = ui.input_mut(|i| i.consume_shortcut(&cmd(Key::V)) || i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
    if paste && !d.pr.clipboard.is_empty() {
        let cb = d.pr.clipboard.clone();
        let first = cb.iter().map(|n| n.start).fold(f64::MAX, f64::min);
        let ph = d.position_beats() - clip_start;
        // at the playhead when it's inside the clip, else right after the copied notes
        let at = if ph >= 0.0 && ph < clip_len {
            snap_floor(ph, d.pr.snap)
        } else {
            let last = cb.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
            snap_beat(last, step).max(last)
        };
        d.push_undo();
        if let Some(ns) = d.selected_notes_mut() {
            for n in ns.iter_mut() {
                n.selected = false;
            }
            for n in cb {
                ns.push(Note { start: n.start - first + at, selected: true, ..n });
            }
            sort_notes(ns);
        }
        grow_clip(d, cid);
        d.snap_dirty = true;
    }
    if has_sel && ui.input_mut(|i| i.consume_shortcut(&cmd(Key::D))) {
        consumed_d = true;
        d.push_undo();
        if let Some(ns) = d.selected_notes_mut() {
            let sel: Vec<Note> = ns.iter().filter(|n| n.selected).copied().collect();
            let a = sel.iter().map(|n| n.start).fold(f64::MAX, f64::min);
            let b = sel.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
            let span = ((b - a) / step).ceil().max(1.0) * step;
            for n in ns.iter_mut() {
                n.selected = false;
            }
            for n in sel {
                ns.push(Note { start: n.start + span, selected: true, ..n });
            }
            sort_notes(ns);
        }
        grow_clip(d, cid);
        d.snap_dirty = true;
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        if let Some(ns) = d.selected_notes_mut() {
            for n in ns.iter_mut() {
                n.selected = false;
            }
        }
    }
    if !has_sel {
        return consumed_d;
    }
    // arrows
    let (up, down, left, right, shift) = ui.input_mut(|i| {
        let shift = i.modifiers.shift;
        let m = if shift { Modifiers::SHIFT } else { Modifiers::NONE };
        (i.consume_key(m, Key::ArrowUp), i.consume_key(m, Key::ArrowDown), i.consume_key(m, Key::ArrowLeft), i.consume_key(m, Key::ArrowRight), shift)
    });
    if up || down || left || right {
        d.push_undo();
        let mut audition = None;
        if let Some(ns) = d.selected_notes_mut() {
            let dk: i32 = if up { if shift { 12 } else { 1 } } else if down { if shift { -12 } else { -1 } } else { 0 };
            let min_start = ns.iter().filter(|n| n.selected).map(|n| n.start).fold(f64::MAX, f64::min);
            for n in ns.iter_mut().filter(|n| n.selected) {
                if dk != 0 {
                    n.key = (n.key as i32 + dk).clamp(0, 127) as u8;
                    audition = Some(n.key);
                }
                if shift && (left || right) {
                    // length
                    let l = if right { n.len + step } else { n.len - step };
                    n.len = l.max(min_len(step));
                } else if left {
                    n.start -= step.min(min_start);
                } else if right {
                    n.start += step;
                }
            }
            sort_notes(ns);
        }
        if let (Some(k), Some(tid)) = (audition, d.project.clip(cid).map(|(t, _)| t.id)) {
            if let Some(old) = d.pr.sounding.take() {
                d.live_note(tid, old, false);
            }
            d.live_note(tid, k, true);
            d.pr.sounding = Some(k);
            d.pr.key_release_at = Some(ui.input(|i| i.time) + 0.18);
        }
        grow_clip(d, cid);
        d.snap_dirty = true;
    }
    consumed_d
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let conv = app.convention;
    view_daw(&mut app.daw, conv, ui);
}

pub fn view_daw(d: &mut DawState, conv: crate::dsp::notes::OctaveConvention, ui: &mut Ui) {
    let Some(cid) = d.selected_clip.filter(|c| d.project.clip(*c).map(|(_, c)| c.is_midi()).unwrap_or(false)) else {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("No MIDI clip selected.").color(TEXT_DIM));
            ui.label(RichText::new("Double-click an empty spot on an instrument track to create one, or double-click a clip to edit it.").color(TEXT_DIM));
        });
        return;
    };
    let (track_id, track_col, clip_start, clip_len) = {
        let (t, c) = d.project.clip(cid).unwrap();
        (t.id, track_color(t.color), c.start, c.len)
    };
    // timed release of arrow-key auditions
    if let Some(t) = d.pr.key_release_at {
        if ui.input(|i| i.time) >= t && d.pr.drag.is_none() {
            if let Some(k) = d.pr.sounding.take() {
                d.live_note(track_id, k, false);
            }
            d.pr.key_release_at = None;
        } else {
            ui.ctx().request_repaint();
        }
    }

    toolbar(d, ui, cid, track_col, clip_len);

    let full = ui.available_rect_before_wrap();
    let ruler = Rect::from_min_max(pos2(full.left() + KEYS_W, full.top()), pos2(full.right(), full.top() + RULER_H));
    let keys = Rect::from_min_max(pos2(full.left(), full.top() + RULER_H), pos2(full.left() + KEYS_W, full.bottom() - VEL_H));
    let grid = Rect::from_min_max(pos2(full.left() + KEYS_W, full.top() + RULER_H), pos2(full.right(), full.bottom() - VEL_H));
    let vel = Rect::from_min_max(pos2(full.left() + KEYS_W, full.bottom() - VEL_H), full.max);
    ui.allocate_rect(full, Sense::hover());
    #[cfg(test)]
    ui.ctx().data_mut(|m| m.insert_temp(egui::Id::NULL.with("pr_test_grid_top"), grid.top()));

    // scroll / zoom: wheel = keys, Shift+wheel = time, Ctrl+wheel = time zoom, Alt+wheel = key zoom
    if ui.rect_contains_pointer(full) {
        // Ctrl+wheel / pinch arrives as a zoom factor (egui removes it from the scroll delta)
        let (scroll, zoom, shift, alt, ptr) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift, i.modifiers.alt, i.pointer.hover_pos()));
        let sy = if scroll.y != 0.0 { scroll.y } else { scroll.x };
        if zoom != 1.0 && !alt {
            let px = ptr.map(|p| p.x).unwrap_or(grid.left());
            super::arrange::zoom_time_at(&mut d.pr.view_beat, &mut d.pr.px_per_beat, zoom, px - grid.left(), 8.0, 800.0);
        } else if alt && (sy != 0.0 || zoom != 1.0) {
            let f = if zoom != 1.0 { zoom } else { (sy * 0.004).exp() };
            let py = ptr.map(|p| p.y).unwrap_or(grid.top());
            zoom_keys_at(d, f, py - grid.top());
        } else if shift || scroll.x.abs() > scroll.y.abs() {
            let dx = if shift { scroll.y + scroll.x } else { scroll.x };
            d.pr.view_beat = (d.pr.view_beat - (dx / d.pr.px_per_beat) as f64).max(0.0);
        } else if scroll.y != 0.0 {
            d.pr.top_key = (d.pr.top_key + scroll.y / d.pr.key_h).clamp(12.0, 128.0);
        }
    }
    let ppb = d.pr.px_per_beat;
    let kh = d.pr.key_h;
    let top_key = d.pr.top_key;
    let vb = d.pr.view_beat;
    let x_of = move |b: f64| grid.left() + ((b - vb) as f32) * ppb;
    let beat_of = move |x: f32| vb + ((x - grid.left()) / ppb) as f64;
    let y_of = move |k: i32| grid.top() + (top_key - k as f32 - 1.0) * kh;
    let key_of = move |y: f32| (top_key - (y - grid.top()) / kh).floor() as i32;
    let (shift, ctrl, alt) = ui.input(|i| (i.modifiers.shift, i.modifiers.command, i.modifiers.alt));
    let snap = if alt { 0.0 } else { d.pr.snap };
    let mlen = min_len(snap);

    // ---------------------------------------------------------------- background
    let painter = ui.painter_at(grid);
    painter.rect_filled(grid, 0.0, BG_DEEP);
    let kmin = key_of(grid.bottom()).max(0);
    let kmax = key_of(grid.top()).min(127);
    let hover_key = ui.input(|i| i.pointer.hover_pos()).filter(|p| grid.contains(*p)).map(|p| key_of(p.y));
    for k in kmin..=kmax {
        let y = y_of(k);
        let r = Rect::from_min_size(pos2(grid.left(), y), vec2(grid.width(), kh));
        let mut fill = if is_black(k) { Color32::from_rgb(20, 21, 27) } else { Color32::from_rgb(28, 29, 37) };
        if hover_key == Some(k) {
            fill = Color32::from_rgb(36, 37, 50);
        }
        painter.rect_filled(r, 0.0, fill);
        if k % 12 == 0 {
            painter.line_segment([pos2(grid.left(), r.bottom()), pos2(grid.right(), r.bottom())], Stroke::new(1.0, Color32::from_rgb(60, 62, 78)));
        }
    }
    let bpb = d.project.beats_per_bar.max(1) as f64;
    let sub = if d.pr.snap > 0.0 && d.pr.snap as f32 * ppb > 6.0 { d.pr.snap } else if ppb > 12.0 { 1.0 } else { bpb };
    let mut b = snap_floor(vb, sub);
    while x_of(b) < grid.right() {
        let x = x_of(b);
        let col = if (b / bpb).fract().abs() < 1e-6 {
            Color32::from_rgb(70, 72, 92)
        } else if b.fract().abs() < 1e-6 {
            Color32::from_rgb(46, 48, 62)
        } else {
            Color32::from_rgb(34, 35, 46)
        };
        painter.line_segment([pos2(x, grid.top()), pos2(x, grid.bottom())], Stroke::new(1.0, col));
        b += sub;
    }
    let ce = x_of(clip_len);
    if ce < grid.right() {
        painter.rect_filled(Rect::from_min_max(pos2(ce.max(grid.left()), grid.top()), grid.max), 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 110));
        painter.line_segment([pos2(ce, grid.top()), pos2(ce, grid.bottom())], Stroke::new(1.5, track_col));
    }

    // ---------------------------------------------------------------- ruler
    ruler_ui(d, ui, ruler, x_of, beat_of, clip_start, clip_len, track_col, bpb, cid);

    // ---------------------------------------------------------------- notes
    let notes: Vec<Note> = match d.project.clip(cid).map(|(_, c)| &c.data) {
        Some(ClipData::Midi(n)) => n.clone(),
        _ => Vec::new(),
    };
    let note_rect = |n: &Note| Rect::from_min_size(pos2(x_of(n.start), y_of(n.key as i32)), vec2(((n.len as f32) * ppb).max(4.0), kh));
    // 0 body, 1 left edge, 2 right edge
    let hit = |p: egui::Pos2| -> Option<(usize, u8)> {
        notes.iter().enumerate().rev().find(|(_, n)| note_rect(n).expand2(vec2(2.0, 0.0)).contains(p)).map(|(i, n)| {
            let r = note_rect(n);
            // the length (right) edge always gets a grab zone; short notes keep most of their
            // body for moving and only get a left edge once they're wide enough
            let edge = (r.width() * 0.25).clamp(4.0, 9.0);
            let zone = if p.x >= r.right() - edge { 2 } else if p.x <= r.left() + edge && r.width() > 28.0 { 1 } else { 0 };
            (i, zone)
        })
    };
    for n in &notes {
        let r = note_rect(n);
        if !r.intersects(grid) {
            continue;
        }
        let v = n.vel as f32 / 127.0;
        let k = 0.45 + 0.55 * v;
        let fill = Color32::from_rgb((track_col.r() as f32 * k) as u8, (track_col.g() as f32 * k) as u8, (track_col.b() as f32 * k) as u8);
        let rr = r.shrink2(vec2(0.0, 0.5));
        if n.slide {
            // a slide note: a wedge pointing to where it glides, on a dim body
            painter.rect_filled(rr, 2.0, Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 70));
            painter.add(egui::Shape::convex_polygon(vec![rr.left_top(), rr.right_center(), rr.left_bottom()], fill, Stroke::NONE));
            let outline = if n.selected { Stroke::new(1.5, Color32::WHITE) } else { Stroke::new(1.0, fill) };
            painter.rect_stroke(rr, 2.0, outline, egui::StrokeKind::Inside);
            continue;
        }
        painter.rect_filled(rr, 2.0, fill);
        // length handle strip
        if r.width() > 10.0 {
            painter.rect_filled(Rect::from_min_max(pos2(rr.right() - 3.0, rr.top() + 1.0), pos2(rr.right() - 1.0, rr.bottom() - 1.0)), 1.0, Color32::from_black_alpha(90));
        }
        let outline = if n.selected { Stroke::new(1.5, Color32::WHITE) } else { Stroke::new(1.0, Color32::from_rgb(10, 10, 14)) };
        painter.rect_stroke(rr, 2.0, outline, egui::StrokeKind::Inside);
        if r.width() > 26.0 && kh >= 10.0 {
            painter.text(r.left_center() + vec2(3.0, 0.0), Align2::LEFT_CENTER, conv.midi_to_name(n.key as i32), FontId::proportional((kh * 0.7).min(11.0)), Color32::BLACK);
        }
    }
    let ph = d.position_beats() - clip_start;
    if ph >= 0.0 && ph <= clip_len {
        let x = x_of(ph);
        painter.line_segment([pos2(x, grid.top()), pos2(x, grid.bottom())], Stroke::new(1.5, PLAYHEAD));
    }

    // ---------------------------------------------------------------- grid interaction
    let resp = ui.interact(grid, ui.scope_id().with("pr_grid"), Sense::click_and_drag());
    let (pressed_l, pressed_r, origin, ptr, any_down) = ui.input(|i| {
        (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.pointer.press_origin(), i.pointer.interact_pos(), i.pointer.any_down())
    });
    let press_here = origin.map(|o| grid.contains(o)).unwrap_or(false) && resp.contains_pointer() || resp.is_pointer_button_down_on();

    // hover: cursor + ghost note
    if d.pr.drag.is_none() && d.pr.box_sel.is_none() {
        if let Some(p) = resp.hover_pos() {
            match hit(p) {
                Some((_, 1 | 2)) => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
                Some(_) => ui.ctx().set_cursor_icon(if ctrl { egui::CursorIcon::Copy } else { egui::CursorIcon::Grab }),
                None if !ctrl => {
                    let k = key_of(p.y);
                    let s = snap_floor(beat_of(p.x), snap).max(0.0);
                    if (0..128).contains(&k) && s < clip_len {
                        let r = Rect::from_min_size(pos2(x_of(s), y_of(k)), vec2(((d.pr.last_len as f32) * ppb).max(4.0), kh));
                        painter.rect_stroke(r.shrink2(vec2(0.0, 0.5)), 2.0, Stroke::new(1.0, track_col.gamma_multiply(0.7)), egui::StrokeKind::Inside);
                        painter.text(r.left_center() + vec2(3.0, 0.0), Align2::LEFT_CENTER, conv.midi_to_name(k), FontId::proportional((kh * 0.7).min(11.0)), track_col.gamma_multiply(0.8));
                    }
                }
                None => ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair),
            }
        }
    }

    // press: decided at the exact press position (not after the drag threshold)
    if pressed_l && press_here && d.pr.drag.is_none() {
        if let Some(p) = origin {
            match hit(p) {
                Some((i, zone)) => {
                    let n0 = notes[i];
                    let mut idx = i;
                    let mut dup_from = None;
                    if let Some(ns) = d.selected_notes_mut() {
                        if !ns[i].selected && !shift {
                            for n in ns.iter_mut() {
                                n.selected = false;
                            }
                        }
                        ns[i].selected = true;
                    }
                    if ctrl && zone == 0 {
                        // duplicate the selection and drag the copies
                        d.push_undo();
                        if let Some(ns) = d.selected_notes_mut() {
                            let before = ns.len();
                            let sel: Vec<(usize, Note)> = ns.iter().copied().enumerate().filter(|(_, n)| n.selected).collect();
                            for n in ns.iter_mut() {
                                n.selected = false;
                            }
                            for (j, n) in &sel {
                                if *j == i {
                                    idx = ns.len();
                                }
                                ns.push(*n);
                            }
                            dup_from = Some(before);
                        }
                    }
                    let ns = d.selected_notes_mut().map(|n| n.clone()).unwrap_or_default();
                    let mut orig: Vec<(usize, Note)> = vec![(idx, ns[idx])];
                    orig.extend(ns.iter().copied().enumerate().filter(|(j, n)| n.selected && *j != idx));
                    let kind = match zone {
                        1 => NoteDragKind::ResizeLeft,
                        2 => NoteDragKind::ResizeRight,
                        _ => NoteDragKind::Move,
                    };
                    d.pr.drag = Some(NoteDrag { kind, start_beat: beat_of(p.x), start_key: key_of(p.y) as f64, orig, moved: dup_from.is_some(), dup_from });
                    // clicking a note makes it the template for new notes
                    d.pr.last_len = n0.len;
                    d.pr.last_vel = n0.vel;
                    if zone == 0 && !n0.slide {
                        d.live_note(track_id, n0.key, true);
                        d.pr.sounding = Some(n0.key);
                    }
                }
                None if ctrl => d.pr.box_sel = Some((p, p)),
                None => {
                    let k = key_of(p.y);
                    let start = snap_floor(beat_of(p.x), snap).max(0.0);
                    if (0..128).contains(&k) && start < clip_len {
                        d.push_undo();
                        let n = Note { start, len: d.pr.last_len, key: k as u8, vel: d.pr.last_vel, selected: true, slide: d.pr.slide };
                        let mut idx = 0;
                        if let Some(ns) = d.selected_notes_mut() {
                            if !shift {
                                for n in ns.iter_mut() {
                                    n.selected = false;
                                }
                            }
                            ns.push(n);
                            idx = ns.len() - 1;
                        }
                        d.snap_dirty = true;
                        d.live_note(track_id, k as u8, true);
                        d.pr.sounding = Some(k as u8);
                        d.pr.drag = Some(NoteDrag { kind: NoteDragKind::Draw, start_beat: beat_of(p.x), start_key: k as f64, orig: vec![(idx, n)], moved: true, dup_from: None });
                    }
                }
            }
        }
    }
    if pressed_r && press_here && d.pr.drag.is_none() {
        d.push_undo();
        d.pr.drag = Some(NoteDrag { kind: NoteDragKind::Erase, start_beat: 0.0, start_key: 0.0, orig: Vec::new(), moved: true, dup_from: None });
    }

    // drag in progress
    let mut drag_label: Option<String> = None;
    if let (Some(drag), Some(p)) = (d.pr.drag.clone(), ptr) {
        if drag.kind == NoteDragKind::Erase {
            if let Some((i, _)) = hit(p) {
                if let Some(ns) = d.selected_notes_mut() {
                    if i < ns.len() && ns[i] == notes[i] {
                        ns.remove(i);
                    }
                }
                d.snap_dirty = true;
            }
        } else if let Some(&(_, anchor)) = drag.orig.first() {
            let db = beat_of(p.x) - drag.start_beat;
            let dk = key_of(p.y) as f64 - drag.start_key;
            let moving = db.abs() * ppb as f64 > 2.0 || dk != 0.0;
            if moving || drag.moved {
                if !drag.moved {
                    d.push_undo();
                    if let Some(dr) = d.pr.drag.as_mut() {
                        dr.moved = true;
                    }
                }
                let min_start = drag.orig.iter().map(|(_, o)| o.start).fold(f64::MAX, f64::min);
                let mut new_key = None;
                if let Some(ns) = d.selected_notes_mut() {
                    match drag.kind {
                        NoteDragKind::Move => {
                            let delta = (snap_beat(anchor.start + db, snap) - anchor.start).max(-min_start);
                            let kmin = drag.orig.iter().map(|(_, o)| o.key as f64).fold(127.0, f64::min);
                            let kmax = drag.orig.iter().map(|(_, o)| o.key as f64).fold(0.0, f64::max);
                            let dk = dk.clamp(-kmin, 127.0 - kmax);
                            for (i, o) in &drag.orig {
                                if let Some(n) = ns.get_mut(*i) {
                                    n.start = o.start + delta;
                                    n.key = (o.key as f64 + dk) as u8;
                                }
                            }
                            new_key = Some((anchor.key as f64 + dk) as u8);
                            drag_label = Some(format!("{} · beat {:.2}", conv.midi_to_name(new_key.unwrap() as i32), anchor.start + delta + 1.0));
                        }
                        NoteDragKind::ResizeRight | NoteDragKind::Draw => {
                            let end = anchor.start + anchor.len;
                            let delta = if drag.kind == NoteDragKind::Draw {
                                // drawn note: length follows the pointer (at least one grid step)
                                let b = beat_of(p.x);
                                let l = if snap > 0.0 { ((b - anchor.start) / snap).ceil() * snap } else { b - anchor.start };
                                if db.abs() * ppb as f64 > 3.0 { l.max(mlen) - anchor.len } else { 0.0 }
                            } else {
                                snap_beat(end + db, snap) - end
                            };
                            for (i, o) in &drag.orig {
                                if let Some(n) = ns.get_mut(*i) {
                                    n.len = (o.len + delta).max(mlen);
                                }
                            }
                            let l = (anchor.len + delta).max(mlen);
                            drag_label = Some(format!("length {}", len_label(l)));
                        }
                        NoteDragKind::ResizeLeft => {
                            let delta = (snap_beat(anchor.start + db, snap) - anchor.start).max(-min_start);
                            for (i, o) in &drag.orig {
                                if let Some(n) = ns.get_mut(*i) {
                                    let end = o.start + o.len;
                                    n.start = (o.start + delta).min(end - mlen).max(0.0);
                                    n.len = end - n.start;
                                }
                            }
                            let l = (anchor.len - delta).max(mlen);
                            drag_label = Some(format!("length {}", len_label(l)));
                        }
                        NoteDragKind::Erase => {}
                    }
                }
                if let Some(k) = new_key {
                    if d.pr.sounding != Some(k) {
                        if let Some(old) = d.pr.sounding.take() {
                            d.live_note(track_id, old, false);
                        }
                        d.live_note(track_id, k, true);
                        d.pr.sounding = Some(k);
                    }
                }
                d.snap_dirty = true;
            }
        }
        if matches!(drag.kind, NoteDragKind::ResizeLeft | NoteDragKind::ResizeRight | NoteDragKind::Draw) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        } else if drag.kind == NoteDragKind::Move {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
    }
    if let Some(l) = drag_label {
        if let Some(p) = ptr {
            let r = painter.text(p + vec2(14.0, -16.0), Align2::LEFT_BOTTOM, &l, FontId::proportional(11.0), Color32::WHITE);
            painter.rect_filled(r.expand(3.0), 3.0, Color32::from_black_alpha(200));
            painter.text(p + vec2(14.0, -16.0), Align2::LEFT_BOTTOM, &l, FontId::proportional(11.0), Color32::WHITE);
        }
    }
    // box select
    if let Some((a, _)) = d.pr.box_sel {
        if let Some(p) = ptr {
            d.pr.box_sel = Some((a, p));
            let r = Rect::from_two_pos(a, p);
            painter.rect_filled(r, 0.0, SEL);
            painter.rect_stroke(r, 0.0, Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
            let sel: Vec<bool> = notes.iter().map(|n| note_rect(n).intersects(r)).collect();
            if let Some(ns) = d.selected_notes_mut() {
                for (n, s) in ns.iter_mut().zip(sel) {
                    n.selected = s || (shift && n.selected);
                }
            }
        }
    }
    // release
    if !any_down && (d.pr.drag.is_some() || d.pr.box_sel.is_some()) {
        let drag = d.pr.drag.take();
        d.pr.box_sel = None;
        if let Some(k) = d.pr.sounding.take() {
            d.live_note(track_id, k, false);
        }
        if let Some(dr) = &drag {
            if let (Some(before), Some(ns)) = (dr.dup_from, d.selected_notes_mut()) {
                // Ctrl+click without moving: drop the copies again
                let moved = dr.orig.iter().any(|(i, o)| ns.get(*i).map(|n| n.start != o.start || n.key != o.key).unwrap_or(false));
                if !moved {
                    ns.truncate(before);
                    for (_, o) in &dr.orig {
                        if let Some(n) = ns.iter_mut().find(|n| n.start == o.start && n.key == o.key) {
                            n.selected = true;
                        }
                    }
                }
            }
            if matches!(dr.kind, NoteDragKind::ResizeRight | NoteDragKind::ResizeLeft | NoteDragKind::Draw) {
                if let Some(ns) = d.selected_notes_mut() {
                    if let Some(n) = dr.orig.first().and_then(|(i, _)| ns.get(*i)) {
                        let l = n.len;
                        d.pr.last_len = l;
                    }
                }
            }
        }
        if let Some(ns) = d.selected_notes_mut() {
            sort_notes(ns);
        }
        grow_clip(d, cid);
        d.snap_dirty = true;
    }

    // dragging notes / a selection box past the edge scrolls (time and keys)
    if (d.pr.drag.is_some() || d.pr.box_sel.is_some()) && any_down {
        if let Some(p) = ptr {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            let mut moved = super::arrange::edge_scroll(&mut d.pr.view_beat, ppb, p.x, grid.left(), grid.right(), dt);
            let zone = 20.0;
            if p.y < grid.top() + zone && d.pr.top_key < 128.0 {
                d.pr.top_key = (d.pr.top_key + ((grid.top() + zone - p.y) * 0.4).min(60.0) * dt).min(128.0);
                moved = true;
            } else if p.y > grid.bottom() - zone && d.pr.top_key - grid.height() / kh > 0.0 {
                d.pr.top_key = (d.pr.top_key - ((p.y - (grid.bottom() - zone)) * 0.4).min(60.0) * dt).max(12.0);
                moved = true;
            }
            if moved {
                ui.ctx().request_repaint();
            }
        }
    }
    // follow the playhead while playing (like the arrangement)
    if d.follow && d.engine.shared.is_playing() && !any_down {
        let ph = d.position_beats() - clip_start;
        if ph >= 0.0 && ph <= clip_len {
            let x = x_of(ph);
            if x > grid.right() - 30.0 || x < grid.left() {
                d.pr.view_beat = (ph - 0.5).max(0.0);
            }
        }
    }

    keys_ui(d, ui, keys, kmin, kmax, y_of, key_of, track_id, conv);
    velocity_ui(d, ui, vel, full, &notes, x_of, track_col);
}

/// Make the selected notes slide notes, or normal notes.
fn set_slide(d: &mut DawState, to: bool) {
    d.push_undo();
    if let Some(ns) = d.selected_notes_mut() {
        for n in ns.iter_mut().filter(|n| n.selected) {
            n.slide = to;
        }
    }
    d.snap_dirty = true;
}

fn toolbar(d: &mut DawState, ui: &mut Ui, cid: u64, track_col: Color32, clip_len: f64) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(d.project.clip(cid).map(|(_, c)| c.name.clone()).unwrap_or_default()).strong().color(track_col));
        ui.separator();
        ui.label("Snap");
        snap_combo(ui, "pr_snap", &mut d.pr.snap);
        ui.label("New note");
        ui.add(egui::DragValue::new(&mut d.pr.last_len).range(0.015625..=64.0).speed(0.02).custom_formatter(|v, _| len_label(v))).on_hover_text("Length of new notes (clicking a note copies its length)");
        ui.toggle_value(&mut d.pr.slide, "Slide").on_hover_text("Draw slide notes: a slide note makes no sound, it glides the notes it overlaps to its key over its length");
        ui.separator();
        // selected notes: length & velocity
        let sel: Vec<Note> = match d.project.clip(cid).map(|(_, c)| &c.data) {
            Some(ClipData::Midi(n)) => n.iter().filter(|n| n.selected).copied().collect(),
            _ => Vec::new(),
        };
        if let Some(first) = sel.first() {
            ui.label(RichText::new(format!("{} selected", sel.len())).color(ACCENT));
            let mut len = first.len;
            let lr = ui.add(egui::DragValue::new(&mut len).range(0.015625..=256.0).speed(0.02).custom_formatter(|v, _| len_label(v))).on_hover_text("Length of the selected notes");
            let mut vel = first.vel as i32;
            let vr = ui.add(egui::DragValue::new(&mut vel).range(1..=127).prefix("vel ")).on_hover_text("Velocity of the selected notes");
            let mut slide = sel.iter().all(|n| n.slide);
            if ui.checkbox(&mut slide, "slide").on_hover_text("Make the selected notes slide notes (they glide the notes they overlap)").changed() {
                set_slide(d, slide);
            }
            if lr.drag_started() || vr.drag_started() || ((lr.changed() || vr.changed()) && !lr.dragged() && !vr.dragged()) {
                d.push_undo();
            }
            if lr.changed() || vr.changed() {
                let set_len = lr.changed();
                if let Some(ns) = d.selected_notes_mut() {
                    for n in ns.iter_mut().filter(|n| n.selected) {
                        if set_len {
                            n.len = len;
                        } else {
                            n.vel = vel as u8;
                        }
                    }
                }
                if set_len {
                    d.pr.last_len = len;
                }
                d.snap_dirty = true;
            }
        } else {
            ui.label(RichText::new("no selection").color(TEXT_DIM));
        }
        ui.separator();
        let mut op: Option<&str> = None;
        let target = if sel.is_empty() { "all" } else { "selected" };
        if ui.button("Quantize").on_hover_text(format!("Snap {target} note starts to the grid")).clicked() {
            op = Some("q");
        }
        if ui.button("Q ends").on_hover_text(format!("Snap {target} note ends to the grid")).clicked() {
            op = Some("qe");
        }
        if ui.button("Legato").on_hover_text(format!("Stretch {target} notes up to the next note")).clicked() {
            op = Some("legato");
        }
        if ui.button("×2").on_hover_text("Double length").clicked() {
            op = Some("x2");
        }
        if ui.button("÷2").on_hover_text("Halve length").clicked() {
            op = Some("d2");
        }
        if ui.button("Select all").clicked() {
            op = Some("all");
        }
        ui.separator();
        ui.label("Clip");
        let mut len = clip_len;
        if ui.add(egui::DragValue::new(&mut len).range(0.25..=4096.0).speed(0.25).suffix(" beats")).changed() {
            if let Some((t, i)) = d.project.find_clip_mut(cid) {
                t.clips[i].len = len;
            }
            d.snap_dirty = true;
        }
        ui.separator();
        ui.label(RichText::new("Zoom").small().color(TEXT_DIM));
        let mid_x = ui.max_rect().width() * 0.5;
        if ui.small_button("-").on_hover_text("Zoom out (Ctrl+wheel)").clicked() {
            super::arrange::zoom_time_at(&mut d.pr.view_beat, &mut d.pr.px_per_beat, 1.0 / 1.4, mid_x, 8.0, 800.0);
        }
        if ui.small_button("+").on_hover_text("Zoom in (Ctrl+wheel)").clicked() {
            super::arrange::zoom_time_at(&mut d.pr.view_beat, &mut d.pr.px_per_beat, 1.4, mid_x, 8.0, 800.0);
        }
        if ui.small_button("Keys -").on_hover_text("Smaller keys (Alt+wheel)").clicked() {
            zoom_keys_at(d, 1.0 / 1.25, 150.0);
        }
        if ui.small_button("Keys +").on_hover_text("Bigger keys (Alt+wheel)").clicked() {
            zoom_keys_at(d, 1.25, 150.0);
        }
        if ui.small_button("Fit").on_hover_text("Show the whole clip and its notes").clicked() {
            fit_view(d, cid, ui.max_rect().width() - KEYS_W, 260.0);
        }
        ui.label(RichText::new("?").color(TEXT_DIM)).on_hover_text(
            "Click: add note · drag while adding: set its length\n\
             Drag note: move · drag left/right edge: change start/length\n\
             Ctrl+drag note: duplicate · Shift+click: add to selection\n\
             Ctrl+drag empty: box select · Right click/drag: erase\n\
             Alt: no snap · Alt+wheel: key height · Ctrl+wheel: zoom\n\
             Up/Down: transpose (Shift = octave) · Left/Right: move · Shift+Left/Right: length\n\
             Ctrl+C / X / V / D · Delete · Esc deselect",
        );
        if let Some(op) = op {
            d.push_undo();
            let grid = if d.pr.snap > 0.0 { d.pr.snap } else { 0.25 };
            if let Some(notes) = d.selected_notes_mut() {
                let any_sel = notes.iter().any(|n| n.selected);
                let starts: Vec<f64> = notes.iter().map(|n| n.start).collect();
                for n in notes.iter_mut().filter(|n| !any_sel || n.selected || op == "all") {
                    match op {
                        "q" => n.start = snap_beat(n.start, grid).max(0.0),
                        "qe" => n.len = (snap_beat(n.start + n.len, grid) - n.start).max(grid),
                        "legato" => {
                            if let Some(next) = starts.iter().copied().filter(|s| *s > n.start + 1e-9).fold(None, |a: Option<f64>, s| Some(a.map_or(s, |a| a.min(s)))) {
                                n.len = next - n.start;
                            }
                        }
                        "x2" => n.len *= 2.0,
                        "d2" => n.len = (n.len / 2.0).max(1.0 / 64.0),
                        "all" => n.selected = true,
                        _ => {}
                    }
                }
                sort_notes(notes);
            }
            grow_clip(d, cid);
            d.snap_dirty = true;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn ruler_ui(d: &mut DawState, ui: &mut Ui, ruler: Rect, x_of: impl Fn(f64) -> f32, beat_of: impl Fn(f32) -> f64, clip_start: f64, clip_len: f64, track_col: Color32, bpb: f64, cid: u64) {
    let rp = ui.painter_at(ruler);
    rp.rect_filled(ruler, 0.0, BG);
    let ppb = x_of(1.0) - x_of(0.0);
    let bar_step = if ppb * bpb as f32 > 40.0 { 1.0 } else { (40.0 / (ppb * bpb as f32)).ceil() as f64 };
    let mut bar = (beat_of(ruler.left()) / bpb).floor().max(0.0);
    while x_of(bar * bpb) < ruler.right() {
        let x = x_of(bar * bpb);
        if (bar / bar_step).fract().abs() < 1e-6 {
            rp.line_segment([pos2(x, ruler.top() + 6.0), pos2(x, ruler.bottom())], Stroke::new(1.0, TEXT_DIM));
            rp.text(pos2(x + 3.0, ruler.top() + 1.0), Align2::LEFT_TOP, format!("{}", bar as i64 + 1), FontId::proportional(10.0), Color32::from_rgb(180, 182, 196));
        }
        bar += 1.0;
    }
    let ce = x_of(clip_len);
    rp.rect_filled(Rect::from_min_size(pos2(ce - 4.0, ruler.top()), vec2(8.0, RULER_H)), 2.0, track_col);
    let ph = d.position_beats() - clip_start;
    if ph >= 0.0 {
        let x = x_of(ph);
        rp.add(egui::Shape::convex_polygon(vec![pos2(x - 5.0, ruler.top() + 4.0), pos2(x + 5.0, ruler.top() + 4.0), pos2(x, ruler.bottom())], PLAYHEAD, Stroke::NONE));
    }
    let r = ui.interact(ruler, ui.scope_id().with("pr_ruler"), Sense::click_and_drag());
    let id = ui.scope_id().with("pr_ruler_end");
    let origin = ui.input(|i| i.pointer.press_origin());
    if r.drag_started() {
        let on_end = origin.map(|o| (o.x - ce).abs() < 7.0).unwrap_or(false);
        ui.data_mut(|m| m.insert_temp(id, on_end));
        if on_end {
            d.push_undo();
        }
    }
    let on_end: bool = ui.data(|m| m.get_temp(id)).unwrap_or(false);
    if r.hover_pos().map(|p| (p.x - ce).abs() < 7.0).unwrap_or(false) || (r.dragged() && on_end) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if let Some(p) = r.interact_pointer_pos() {
        if r.dragged() && on_end {
            let snap = if d.pr.snap > 0.0 { d.pr.snap } else { 0.25 };
            let l = snap_beat(beat_of(p.x), snap).max(snap);
            if let Some((t, i)) = d.project.find_clip_mut(cid) {
                t.clips[i].len = l;
            }
            d.snap_dirty = true;
        } else if r.clicked() || (r.dragged() && !on_end) {
            d.seek_beat(clip_start + beat_of(p.x).max(0.0));
        }
    }
    if r.dragged() {
        if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            if super::arrange::edge_scroll(&mut d.pr.view_beat, ppb, p.x, ruler.left(), ruler.right(), dt) {
                ui.ctx().request_repaint();
            }
        }
    }
    r.on_hover_text("Click to move the playhead · drag the coloured marker to change the clip length");
}

#[allow(clippy::too_many_arguments)]
fn keys_ui(d: &mut DawState, ui: &mut Ui, keys: Rect, kmin: i32, kmax: i32, y_of: impl Fn(i32) -> f32, key_of: impl Fn(f32) -> i32, track_id: u64, conv: crate::dsp::notes::OctaveConvention) {
    let kh = d.pr.key_h;
    let kp = ui.painter_at(keys);
    kp.rect_filled(keys, 0.0, BG);
    let kr = ui.interact(keys, ui.scope_id().with("pr_keys"), Sense::click_and_drag());
    for k in kmin..=kmax {
        let y = y_of(k);
        let r = Rect::from_min_size(pos2(keys.left(), y), vec2(KEYS_W - 2.0, kh));
        let black = is_black(k);
        let sounding = d.pr.sounding == Some(k as u8);
        let fill = if sounding { ACCENT } else if black { Color32::from_rgb(30, 30, 38) } else { Color32::from_rgb(210, 212, 222) };
        let rr = if black { Rect::from_min_size(r.min, vec2(KEYS_W * 0.62, kh)) } else { r };
        kp.rect_filled(rr.shrink2(vec2(0.0, 0.5)), 1.0, fill);
        if k % 12 == 0 || kh >= 13.0 && !black {
            kp.text(pos2(r.right() - 3.0, r.center().y), Align2::RIGHT_CENTER, conv.midi_to_name(k), FontId::proportional(9.0), if k % 12 == 0 { Color32::BLACK } else { Color32::from_rgb(110, 110, 120) });
        }
    }
    if kr.is_pointer_button_down_on() {
        if let Some(p) = kr.interact_pointer_pos() {
            let k = key_of(p.y);
            if (0..128).contains(&k) && d.pr.sounding != Some(k as u8) {
                if let Some(old) = d.pr.sounding.take() {
                    d.live_note(track_id, old, false);
                }
                d.live_note(track_id, k as u8, true);
                d.pr.sounding = Some(k as u8);
            }
        }
    } else if (kr.drag_stopped() || kr.clicked()) && d.pr.drag.is_none() {
        if let Some(old) = d.pr.sounding.take() {
            d.live_note(track_id, old, false);
        }
    }
}

fn velocity_ui(d: &mut DawState, ui: &mut Ui, vel: Rect, full: Rect, notes: &[Note], x_of: impl Fn(f64) -> f32, track_col: Color32) {
    let vp = ui.painter_at(vel);
    vp.rect_filled(vel, 0.0, BG);
    vp.line_segment([vel.left_top(), vel.right_top()], Stroke::new(1.0, Color32::from_rgb(60, 62, 78)));
    ui.painter().text(pos2(full.left() + 4.0, vel.center().y), Align2::LEFT_CENTER, "VEL", FontId::proportional(10.0), TEXT_DIM);
    for n in notes {
        let x = x_of(n.start);
        if x < vel.left() || x > vel.right() {
            continue;
        }
        let h = (n.vel as f32 / 127.0) * (vel.height() - 6.0);
        let col = if n.selected { Color32::WHITE } else { track_col };
        vp.line_segment([pos2(x + 1.0, vel.bottom()), pos2(x + 1.0, vel.bottom() - h)], Stroke::new(3.0, col));
        vp.circle_filled(pos2(x + 1.0, vel.bottom() - h), 3.0, col);
    }
    let vr = ui.interact(vel, ui.scope_id().with("pr_vel"), Sense::click_and_drag());
    if vr.is_pointer_button_down_on() {
        if let Some(p) = vr.interact_pointer_pos() {
            let v = (((vel.bottom() - p.y) / (vel.height() - 6.0)) * 127.0).clamp(1.0, 127.0) as u8;
            if ui.input(|i| i.pointer.primary_pressed()) {
                d.push_undo();
            }
            let any_sel = notes.iter().any(|n| n.selected);
            let target: Option<usize> = notes
                .iter()
                .enumerate()
                .filter(|(_, n)| (x_of(n.start) - p.x).abs() < 6.0)
                .min_by(|a, b| (x_of(a.1.start) - p.x).abs().partial_cmp(&(x_of(b.1.start) - p.x).abs()).unwrap())
                .map(|(i, _)| i);
            if let Some(ns) = d.selected_notes_mut() {
                if let Some(t) = target {
                    if any_sel && ns[t].selected {
                        let x = ns[t].start;
                        for n in ns.iter_mut().filter(|n| n.selected && (n.start - x).abs() < 1e-9) {
                            n.vel = v;
                        }
                    } else {
                        ns[t].vel = v;
                    }
                }
            }
            d.pr.last_vel = v;
            d.snap_dirty = true;
        }
    }
    vr.on_hover_text("Drag over the bars to set velocities");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::TrackKind;
    use egui::{Event, PointerButton, RawInput};

    struct Harness {
        ctx: egui::Context,
        d: DawState,
        t: f64,
        grid_px: (f32, f32),
        mods: egui::Modifiers,
    }

    impl Harness {
        fn new() -> Self {
            let mut d = DawState::new();
            let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).map(|t| t.id).unwrap();
            let cid = d.add_midi_clip(tid, 0.0, 8.0).unwrap();
            d.selected_clip = Some(cid);
            d.pr.view_beat = 0.0;
            d.pr.px_per_beat = 80.0;
            d.pr.top_key = 72.0;
            d.pr.key_h = 14.0;
            d.pr.snap = 0.25;
            d.pr.last_len = 1.0;
            let mut h = Harness { ctx: egui::Context::default(), d, t: 0.0, grid_px: (0.0, 0.0), mods: Default::default() };
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }
        fn frame(&mut self, events: Vec<Event>) {
            self.t += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 700.0))),
                time: Some(self.t),
                events: [vec![Event::ModifiersChanged(self.mods)], events].concat(),
                ..Default::default()
            };
            let d = &mut self.d;
            let mut origin = (0.0, 0.0);
            let _ = self.ctx.run_ui(input, |ui| {
                // the grid starts KEYS_W right of the panel and RULER_H + toolbar below its top
                let top = ui.available_rect_before_wrap();
                view_daw(d, crate::dsp::notes::OctaveConvention::FlStudio, ui);
                origin = (top.left(), top.top());
            });
            self.grid_px = origin;
        }
        /// Screen position of (beat, key) in the grid; toolbar height measured via the ruler.
        fn pos(&self, beat: f64, key: i32) -> egui::Pos2 {
            let tb = self.ctx.data(|m| m.get_temp::<f32>(egui::Id::NULL.with("pr_test_grid_top"))).unwrap();
            let x = self.grid_px.0 + KEYS_W + (beat - self.d.pr.view_beat) as f32 * self.d.pr.px_per_beat;
            let y = tb + (self.d.pr.top_key - key as f32 - 1.0) * self.d.pr.key_h + self.d.pr.key_h * 0.5;
            pos2(x, y)
        }
        fn drag(&mut self, a: egui::Pos2, b: egui::Pos2, mods: egui::Modifiers) {
            self.mods = mods;
            self.frame(vec![Event::PointerMoved(a)]);
            self.frame(vec![Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: mods }]);
            for i in 1..=6 {
                let p = a + (b - a) * (i as f32 / 6.0);
                self.frame(vec![Event::PointerMoved(p)]);
            }
            self.frame(vec![Event::PointerButton { pos: b, button: PointerButton::Primary, pressed: false, modifiers: mods }]);
            self.mods = Default::default();
            self.frame(vec![]);
        }
        fn notes(&mut self) -> Vec<Note> {
            self.d.selected_notes_mut().unwrap().clone()
        }
    }

    #[test]
    fn slide_notes() {
        let mut h = Harness::new();
        h.d.pr.slide = true;
        let p = h.pos(1.1, 67);
        h.drag(p, p, Default::default());
        let n = h.notes();
        assert_eq!(n.len(), 1);
        assert!(n[0].slide, "slide mode draws slide notes");
        // the selection's slide box turns it back into a normal note
        set_slide(&mut h.d, false);
        assert!(!h.notes()[0].slide);
        h.d.pr.slide = false;
        let p = h.pos(3.1, 60);
        h.drag(p, p, Default::default());
        assert!(h.notes().iter().any(|n| n.key == 60 && !n.slide));
    }

    #[test]
    fn piano_roll_editing() {
        let mut h = Harness::new();
        // click: adds a note with the default length
        let p = h.pos(0.1, 60);
        h.drag(p, p, Default::default());
        let n = h.notes();
        assert_eq!(n.len(), 1, "{n:?}");
        assert_eq!((n[0].start, n[0].len, n[0].key), (0.0, 1.0, 60));

        // grab the right edge and drag 1.5 beats right: longer
        let edge = h.pos(0.97, 60);
        h.drag(edge, edge + vec2(1.5 * 80.0, 0.0), Default::default());
        let n = h.notes();
        assert_eq!(n.len(), 1);
        assert!((n[0].len - 2.5).abs() < 1e-9, "lengthen: {:?}", n[0]);

        // and back left: shorter
        let edge = h.pos(2.47, 60);
        h.drag(edge, edge - vec2(2.0 * 80.0, 0.0), Default::default());
        let n = h.notes();
        assert!((n[0].len - 0.5).abs() < 1e-9, "shorten: {:?}", n[0]);

        // left edge: start moves, end stays
        let edge = h.pos(0.02, 60);
        h.drag(edge, edge + vec2(0.25 * 80.0, 0.0), Default::default());
        let n = h.notes();
        assert!((n[0].start - 0.25).abs() < 1e-9 && (n[0].len - 0.25).abs() < 1e-9, "left edge: {:?}", n[0]);

        // body drag moves time and key (even a short note: 20 px wide here)
        let body = h.pos(0.33, 60);
        h.drag(body, h.pos(2.3, 62), Default::default());
        let n = h.notes();
        assert!((n[0].start - 2.25).abs() < 1e-9 && n[0].key == 62, "move: {:?}", n[0]);

        // draw a new note by dragging: length follows the pointer
        let a = h.pos(4.0, 55);
        h.drag(a, h.pos(6.9, 55), Default::default());
        let n = h.notes();
        let drawn = n.iter().find(|n| n.key == 55).expect("drawn note");
        assert!((drawn.start - 4.0).abs() < 1e-9 && (drawn.len - 3.0).abs() < 1e-9, "draw: {drawn:?}");

        // ctrl+drag duplicates
        let body = h.pos(4.5, 55);
        h.drag(body, h.pos(4.5, 57), egui::Modifiers::COMMAND);
        let n = h.notes();
        assert_eq!(n.iter().filter(|n| n.key == 55 || n.key == 57).count(), 2, "dup: {n:?}");

        // right-click erases
        let p = h.pos(4.5, 57);
        h.frame(vec![Event::PointerMoved(p)]);
        h.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: true, modifiers: Default::default() }]);
        h.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: false, modifiers: Default::default() }]);
        h.frame(vec![]);
        assert!(!h.notes().iter().any(|n| n.key == 57), "erase");
    }

    #[test]
    fn piano_roll_zoom_and_edge_scroll() {
        let mut h = Harness::new();
        // Ctrl+wheel up over the grid zooms in (egui turns it into a zoom factor)
        let p = h.pos(2.0, 60);
        let before = h.d.pr.px_per_beat;
        h.frame(vec![Event::PointerMoved(p)]);
        h.mods = egui::Modifiers::COMMAND;
        for _ in 0..3 {
            h.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, 1.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::COMMAND }]);
        }
        h.mods = Default::default();
        h.frame(vec![]);
        assert!(h.d.pr.px_per_beat > before * 1.1, "ctrl+wheel zoom in: {before} -> {}", h.d.pr.px_per_beat);
        let zoomed = h.d.pr.px_per_beat;
        h.mods = egui::Modifiers::COMMAND;
        for _ in 0..6 {
            h.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, -1.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::COMMAND }]);
        }
        h.mods = Default::default();
        h.frame(vec![]);
        assert!(h.d.pr.px_per_beat < zoomed * 0.9, "ctrl+wheel zoom out");

        // drawing a note and holding the pointer past the right edge scrolls the view
        h.d.pr.view_beat = 0.0;
        h.d.pr.px_per_beat = 80.0;
        h.frame(vec![]);
        let a = h.pos(1.0, 60);
        h.frame(vec![Event::PointerMoved(a)]);
        h.frame(vec![Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }]);
        let out = pos2(1410.0, a.y); // past the 1400 px wide screen
        for _ in 0..30 {
            h.frame(vec![Event::PointerMoved(out)]);
        }
        assert!(h.d.pr.view_beat > 0.5, "edge scroll: view_beat {}", h.d.pr.view_beat);
        h.frame(vec![Event::PointerButton { pos: out, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }]);
    }
}
