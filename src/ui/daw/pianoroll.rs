//! Piano roll for the selected MIDI clip.
//!
//! Mouse: click empty space to add a note (drag right while holding to set its length),
//! drag a note's body to move, its left / right edge to change start / length, Ctrl+drag a
//! note to duplicate, right-click / right-drag to erase, Ctrl+drag empty space to box-select.
//! Shift or Alt while dragging disables snapping. Keys: arrows move / transpose (Shift = octave / length),
//! Ctrl+C/X/V/D, Delete, Ctrl+A, Esc.

use crate::ui::HintExt as _;
use super::cclane::Lane;
use super::{snap_beat, snap_combo, snap_floor, track_color};
use crate::app::App;
use crate::daw::notefn::NoteFn;
use crate::daw::project::{ClipData, KeyScale, Note};
use crate::daw::tuning::{degree_name, key_row, Fold, max_row, pitch_row, root_name, row_name, row_pitch, StepSet, EDOS, EDO_RANGE};
use crate::daw::{DawState, NoteDrag, NoteDragKind};
use crate::ui::theme::*;
use egui::{pos2, vec2, Align2, Color32, Key, Modifiers, Rect, RichText, Sense, Stroke, Ui};

const KEYS_W: f32 = 56.0;
const VEL_H: f32 = 54.0;
const RULER_H: f32 = 18.0;

fn is_black(k: i32) -> bool {
    matches!(k.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

fn min_len(snap: f64) -> f64 {
    if snap > 0.0 { snap } else { 1.0 / 64.0 }
}

pub(super) fn len_label(b: f64) -> String {
    let fr = [(4.0, "1 bar"), (2.0, "1/2"), (1.0, "1/4"), (0.5, "1/8"), (0.25, "1/16"), (0.125, "1/32"), (1.0 / 3.0, "1/8T"), (1.0 / 6.0, "1/16T")];
    fr.iter().find(|(v, _)| (v - b).abs() < 1e-6).map(|(_, l)| l.to_string()).unwrap_or_else(|| format!("{b:.3} beats"))
}

pub(super) fn sort_notes(ns: &mut [Note]) {
    ns.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal).then(a.key.cmp(&b.key)));
}

const NOTES_TAG: &str = "karvus-notes:";

/// Notes as clipboard text (JSON after a tag).
fn notes_to_text(notes: &[Note]) -> String {
    let plain: Vec<Note> = notes.iter().map(|n| Note { selected: false, ..n.clone() }).collect();
    format!("{NOTES_TAG}{}", serde_json::to_string(&plain).unwrap_or_default())
}

/// Notes from clipboard text written by `notes_to_text`.
fn text_to_notes(t: &str) -> Option<Vec<Note>> {
    let ns: Vec<Note> = serde_json::from_str(t.trim().strip_prefix(NOTES_TAG)?).ok()?;
    let ok = |n: &Note| n.start.is_finite() && n.len.is_finite() && n.len > 0.0 && n.key < 128;
    (!ns.is_empty() && ns.len() < 100_000 && ns.iter().all(ok)).then_some(ns)
}

/// Make the clip long enough for its notes (rounded up to a bar).
pub(super) fn grow_clip(d: &mut DawState, cid: u64) {
    d.grow_clip(cid);
}

/// Fit the clip's length horizontally and its notes vertically.
fn fit_view(d: &mut DawState, cid: u64, width: f32, height: f32) {
    let Some((_, c)) = d.project.clip(cid) else { return };
    let len = c.len.max(1.0);
    d.pr.px_per_beat = (width / len as f32).clamp(8.0, 800.0);
    d.pr.view_beat = 0.0;
    if let ClipData::Midi(ns) = &c.data {
        let ks = d.project.key_scale;
        let fold = fold_of(&d.pr, &ks);
        let rows = || ns.iter().map(|n| fold.line(ks.row_of(n)) as f32);
        if let (Some(lo), Some(hi)) = (rows().reduce(f32::min), rows().reduce(f32::max)) {
            let span = hi - lo + 5.0;
            d.pr.key_h = (height / span).clamp(6.0, 40.0);
            (d.pr.top_key, d.pr.edo) = ((hi.round() + 3.0).min(fold.line(max_row(ks.edo) as f64) as f32 + 1.0), ks.edo);
        }
    }
}

fn zoom_keys_at(d: &mut DawState, factor: f32, py_from_top: f32) {
    let k = d.pr.top_key - py_from_top / d.pr.key_h;
    d.pr.key_h = (d.pr.key_h * factor).clamp(6.0, 40.0);
    d.pr.top_key = in_view(d, k + py_from_top / d.pr.key_h);
}

/// A row for the top edge, kept so that there are keys to see.
fn in_view(d: &DawState, top: f32) -> f32 {
    let ks = d.project.key_scale;
    let fold = fold_of(&d.pr, &ks);
    top.clamp(fold.octave() as f32, fold.line(max_row(ks.edo) as f64) as f32 + 1.0)
}

/// Which rows show.
fn fold_of(pr: &crate::daw::PianoRoll, ks: &KeyScale) -> Fold {
    let steps = if pr.fold && ks.active() { ks.steps() } else { StepSet(0) };
    Fold { steps, root: if steps.is_empty() { 0 } else { ks.root }, edo: ks.edo }
}

/// The rows moved by hand: every note by as many steps, so the intervals between them stay.
fn move_rows(ks: &KeyScale, notes: &mut [Note], dir: i32, octave: bool) {
    let by = |n: &Note| {
        let at = ks.row_of(n).round() as i32;
        if octave {
            dir * ks.edo as i32
        } else if ks.snap && ks.active() {
            ks.step(at, dir) - at
        } else {
            dir
        }
    };
    let moves: Vec<f64> = notes.iter().filter(|n| n.selected).map(|n| ks.row_of(n) + by(n) as f64).collect();
    // at the edge of the keyboard all of them stay
    if notes.iter().filter(|n| n.selected).any(|n| by(n) == 0) || moves.iter().any(|r| *r < 0.0 || *r > max_row(ks.edo) as f64) {
        return;
    }
    for (n, r) in notes.iter_mut().filter(|n| n.selected).zip(moves) {
        ks.set_row(n, r);
    }
}

/// Note editing keys (called from the DAW shortcuts while the piano roll is open).
/// Returns true if it consumed Ctrl+D (so the clip isn't duplicated too).
pub fn keys(app: &mut App, ui: &mut Ui) -> bool {
    note_keys(&mut app.daw, ui)
}

/// The note keys on the DAW state (headless tests call this).
fn note_keys(d: &mut DawState, ui: &mut Ui) -> bool {
    let Some(cid) = d.selected_clip.filter(|c| d.project.clip(*c).map(|(_, c)| c.is_midi()).unwrap_or(false)) else { return false };
    if d.project.clip(cid).is_some_and(|(t, _)| t.frozen.is_some()) {
        return false;
    }
    // the piano roll shows the pattern: beat 0 is the pattern's start, the clip a window on it
    let clip_start = d.project.clip(cid).map(|(_, c)| c.start - c.offset).unwrap_or(0.0);
    let clip_len = d.project.clip(cid).map(|(_, c)| c.offset + c.len).unwrap_or(0.0);
    let has_sel = d.selected_notes_mut().map(|n| n.iter().any(|n| n.selected)).unwrap_or(false);
    let step = if d.pr.snap > 0.0 { d.pr.snap } else { 0.25 };
    use crate::ui::shortcuts::{on, Cmd};
    let mut consumed_d = false;
    if on(ui, Cmd::RollPitch) {
        d.pr.pitch = !d.pr.pitch;
    }

    // copy / cut / paste / duplicate. Notes also go on the system clipboard as text, so they
    // paste into another project or another Karvus.
    if has_sel && on(ui, Cmd::Copy) {
        d.pr.clipboard = d.selected_notes_mut().map(|n| n.iter().filter(|n| n.selected).cloned().collect()).unwrap_or_default();
        d.pr.last_paste = None;
        ui.ctx().copy_text(notes_to_text(&d.pr.clipboard));
        d.status = Some(format!("Copied {} notes", d.pr.clipboard.len()));
    }
    if has_sel && on(ui, Cmd::Cut) {
        d.pr.clipboard = d.selected_notes_mut().map(|n| n.iter().filter(|n| n.selected).cloned().collect()).unwrap_or_default();
        d.pr.last_paste = None;
        ui.ctx().copy_text(notes_to_text(&d.pr.clipboard));
        d.push_undo();
        if let Some(n) = d.selected_notes_mut() {
            n.retain(|n| !n.selected);
        }
        d.snap_dirty = true;
    }
    let (paste, text) = ui.input_mut(|i| {
        let text = i.events.iter().find_map(|e| if let egui::Event::Paste(t) = e { Some(t.clone()) } else { None });
        (crate::ui::shortcuts::pressed(i, Cmd::Paste) || text.is_some(), text)
    });
    // notes copied in another project / Karvus arrive as text
    if let Some(ns) = text.as_deref().and_then(text_to_notes) {
        if ns != d.pr.clipboard {
            d.pr.clipboard = ns;
            d.pr.last_paste = None;
        }
    }
    if paste && !d.pr.clipboard.is_empty() {
        let cb = d.pr.clipboard.clone();
        let first = cb.iter().map(|n| n.start).fold(f64::MAX, f64::min);
        let last = cb.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
        let ph = d.position_beats() - clip_start;
        let span = ((last - first) / step - 1e-9).ceil().max(1.0) * step;
        // at the playhead, which moves on for the next paste; when it is outside the clip, right
        // after the copied notes, and again after those
        let inside = ph > -1e-3 && ph < clip_len + 1e-3;
        let after = snap_beat(last, step).max(last);
        let at = match d.pr.last_paste {
            _ if inside => snap_beat(ph.max(0.0), d.pr.snap),
            Some((a, next)) if (a - after).abs() < 1e-9 => next,
            _ => after,
        };
        d.pr.last_paste = (!inside).then_some((after, at + span));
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
        if inside {
            d.playhead_after(clip_start + at + span);
        }
        d.snap_dirty = true;
    }
    if has_sel && on(ui, Cmd::Duplicate) {
        consumed_d = true;
        d.push_undo();
        if let Some(ns) = d.selected_notes_mut() {
            let sel: Vec<Note> = ns.iter().filter(|n| n.selected).cloned().collect();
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
    if on(ui, Cmd::Deselect) {
        if let Some(ns) = d.selected_notes_mut() {
            for n in ns.iter_mut() {
                n.selected = false;
            }
        }
    }
    // syllables: 0-9 with notes selected (they also become the pencil's), Alt+0-9 any time
    const DIGITS: [Key; 10] = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
    let digit = ui.input_mut(|i| DIGITS.iter().position(|k| i.consume_key(Modifiers::ALT, *k) || (has_sel && i.consume_key(Modifiers::NONE, *k))));
    if let Some(syl) = digit {
        d.pr.syl = syl as u8;
        if has_sel {
            d.push_undo();
            if let Some(ns) = d.selected_notes_mut() {
                for n in ns.iter_mut().filter(|n| n.selected && !n.slide) {
                    n.syl = syl as u8;
                }
            }
            d.snap_dirty = true;
        }
    }
    // sub-samplers: Shift+0-9 on the selected notes (and the pencil's)
    let sub_digit = ui.input_mut(|i| DIGITS.iter().position(|k| i.consume_key(Modifiers::SHIFT, *k)));
    if let Some(sub) = sub_digit {
        d.pr.sub = sub as u8;
        if has_sel {
            d.push_undo();
            if let Some(ns) = d.selected_notes_mut() {
                for n in ns.iter_mut().filter(|n| n.selected && !n.slide) {
                    n.sub = sub as u8;
                }
            }
            d.snap_dirty = true;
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
        let ks = d.project.key_scale;
        let mut audition = None;
        if let Some(ns) = d.selected_notes_mut() {
            if up || down {
                move_rows(&ks, ns, if up { 1 } else { -1 }, shift);
                audition = ns.iter().filter(|n| n.selected && !n.slide).map(|n| n.pitch()).last();
            }
            let min_start = ns.iter().filter(|n| n.selected).map(|n| n.start).fold(f64::MAX, f64::min);
            for n in ns.iter_mut().filter(|n| n.selected) {
                if shift && (left || right) {
                    // length
                    let l = if right { n.len + step } else { n.len - step };
                    n.stretch_to(l.max(min_len(step)));
                } else if left {
                    n.start -= step.min(min_start);
                } else if right {
                    n.start += step;
                }
            }
            sort_notes(ns);
        }
        if let (Some(p), Some(tid)) = (audition, d.project.clip(cid).map(|(t, _)| t.id)) {
            d.sound_note(None);
            d.sound_note(Some((tid, p)));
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
            ui.label(RichText::new("No MIDI clip selected.").color(pal::text_dim()));
            ui.label(RichText::new("Double-click an empty spot on an instrument track to create one, or double-click a clip to edit it.").color(pal::text_dim()));
            // on the selected instrument track, else the first, in the bar of the playhead
            let inst = |t: &&crate::daw::project::Track| t.kind == crate::daw::project::TrackKind::Instrument;
            let track = d.selected_track.and_then(|t| d.project.track(t)).filter(inst).or_else(|| d.project.tracks.iter().find(inst)).map(|t| (t.id, t.name.clone()));
            if let Some((t, name)) = track {
                ui.add_space(10.0);
                if ui.add(egui::Button::new("New pattern").min_size(vec2(120.0, 36.0))).hint(format!("On {name}, in the bar where the playhead is")).clicked() {
                    let tempo = d.project.tempo();
                    let start = tempo.bar_at(d.position_beats()).1;
                    if let Some(c) = d.add_midi_clip(t, start, tempo.bar_len(start)) {
                        d.select_clips(vec![c]);
                    }
                }
            }
        });
        return;
    };
    // the piano roll shows the pattern: beat 0 is the pattern's start, and the clip is the
    // window from `offset` (left-trimmed clips) to `clip_len`
    let (track_id, track_col, clip_start, clip_len, offset) = {
        let (t, c) = d.project.clip(cid).unwrap();
        (t.id, track_color(t.color), c.start - c.offset, c.offset + c.len, c.offset)
    };
    // timed release of arrow-key auditions
    if let Some(t) = d.pr.key_release_at {
        if ui.input(|i| i.time) >= t && d.pr.drag.is_none() {
            d.sound_note(None);
            d.pr.key_release_at = None;
        } else {
            ui.ctx().request_repaint();
        }
    }

    if super::frozen_banner(d, ui, track_id) {
        ui.disable();
    }
    if d.pr.show && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        d.pr.show = false;
    }
    let show = d.pr.show;
    if !show && crate::ui::phone::on() {
        // (one row each that scrolls: wrapped, they would leave no room for the notes)
        egui::ScrollArea::horizontal().id_salt("pr_toolbar").show(ui, |ui| {
            toolbar(d, ui, cid, track_col, clip_len - offset);
            if d.pr.pitch {
                super::pitchlines::toolbar(d, ui, cid);
            }
        });
    } else if !show {
        toolbar(d, ui, cid, track_col, clip_len - offset);
        if d.pr.pitch {
            super::pitchlines::toolbar(d, ui, cid);
        }
    }
    if !show {
        super::chordbar::bar(d, ui, cid);
    }
    // the tool panels scroll in a short dock, leaving the roll its room
    if !show && (d.pr.tool.is_some() || d.pr.notation.is_some() || d.pr.maker.is_some()) {
        let room = (ui.available_height() - 160.0).max(56.0);
        egui::ScrollArea::vertical().id_salt("pr_tool_panels").max_height(room).auto_shrink([false, true]).show(ui, |ui| {
            tool_panel(d, ui, cid);
            notation_panel(d, ui, cid);
            super::maker::panel(d, ui, cid);
        });
    }

    let full = ui.available_rect_before_wrap();
    // never shorter than the ruler and the velocity lane (that would draw them over the panels)
    // (curves need more room than velocities, where there is some)
    let vel_h = if d.pr.lane.is_curve() { (full.height() * 0.25).clamp(VEL_H, 110.0) } else { VEL_H };
    let strip_h = if d.pr.chord_names { super::chordbar::STRIP_H } else { 0.0 };
    let full = Rect::from_min_size(full.min, vec2(full.width(), full.height().max(RULER_H + strip_h + vel_h + 24.0)));
    let ruler = Rect::from_min_max(pos2(full.left() + KEYS_W, full.top()), pos2(full.right(), full.top() + RULER_H));
    let keys = Rect::from_min_max(pos2(full.left(), full.top() + RULER_H + strip_h), pos2(full.left() + KEYS_W, full.bottom() - vel_h));
    let grid = Rect::from_min_max(pos2(full.left() + KEYS_W, full.top() + RULER_H + strip_h), pos2(full.right(), full.bottom() - vel_h));
    let vel = Rect::from_min_max(pos2(full.left() + KEYS_W, full.bottom() - vel_h), full.max);
    ui.allocate_rect(full, Sense::hover());
    crate::ui::touch::instant(keys);
    if !d.pr.pitch {
        crate::ui::touch::canvas(grid);
    }
    #[cfg(test)]
    ui.ctx().data_mut(|m| {
        m.insert_temp(egui::Id::NULL.with("pr_test_grid_top"), grid.top());
        m.insert_temp(egui::Id::NULL.with("pr_test_lane_h"), vel_h);
        m.insert_temp(egui::Id::NULL.with("pr_test_lane_gap"), 700.0 - vel.bottom());
    });

    // rows are steps of the song's tuning; when it changes (also by undo), the pitch in the middle stays there
    let ks = d.project.key_scale;
    let fold = fold_of(&d.pr, &ks);
    let shown = Fold { edo: d.pr.edo, ..d.pr.shown_fold };
    if shown != fold {
        let half = grid.height() / d.pr.key_h * 0.5;
        let middle = shown.row((d.pr.top_key - half) as f64) * ks.edo as f64 / d.pr.edo.max(1) as f64;
        d.pr.top_key = in_view(d, fold.line(middle) as f32 + half);
        d.pr.edo = ks.edo;
        d.pr.shown_fold = fold;
    }
    let (edo, last_row) = (ks.edo as i32, max_row(ks.edo));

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
        } else if crate::ui::touch::used(ui.ctx()) && !shift {
            // a finger moves it any way, also aslant
            d.pr.view_beat = (d.pr.view_beat - (scroll.x / d.pr.px_per_beat) as f64).max(0.0);
            if scroll.y != 0.0 {
                d.pr.top_key = in_view(d, d.pr.top_key + scroll.y / d.pr.key_h);
            }
        } else if shift || scroll.x.abs() > scroll.y.abs() {
            let dx = if shift { scroll.y + scroll.x } else { scroll.x };
            d.pr.view_beat = (d.pr.view_beat - (dx / d.pr.px_per_beat) as f64).max(0.0);
        } else if scroll.y != 0.0 {
            d.pr.top_key = in_view(d, d.pr.top_key + scroll.y / d.pr.key_h);
        }
    }
    let ppb = d.pr.px_per_beat;
    let kh = d.pr.key_h;
    let top_key = d.pr.top_key;
    let vb = d.pr.view_beat;
    let x_of = move |b: f64| grid.left() + ((b - vb) as f32) * ppb;
    let beat_of = move |x: f32| vb + ((x - grid.left()) / ppb) as f64;
    let y_of = move |k: i32| grid.top() + (top_key - fold.line(k as f64) as f32 - 1.0) * kh;
    let key_of = move |y: f32| fold.row((top_key - (y - grid.top()) / kh).floor() as f64).round() as i32;
    let (shift, ctrl, alt) = ui.input(|i| (i.modifiers.shift, i.modifiers.command, i.modifiers.alt));
    // Shift / Alt: no snapping (Shift+click still adds to the selection)
    let free = alt || shift;
    let snap = if free { 0.0 } else { d.pr.snap };
    let mlen = min_len(snap);

    if d.pr.chord_names {
        let notes = d.selected_notes_mut().map(|n| n.clone()).unwrap_or_default();
        super::chordbar::strip(d, ui, Rect::from_min_max(pos2(grid.left(), grid.top() - strip_h), grid.right_top()), &notes, x_of, beat_of);
    }

    // ---------------------------------------------------------------- background
    let painter = ui.painter_at(grid);
    painter.rect_filled(grid, 0.0, pal::bg_deep());
    let veil = backdrop::draw(&painter, grid, backdrop::Place::PianoRoll);
    let theme = current();
    let kmin = key_of(grid.bottom()).max(0);
    let kmax = key_of(grid.top()).min(last_row);
    let hover_key = ui.input(|i| i.pointer.hover_pos()).filter(|p| grid.contains(*p)).map(|p| key_of(p.y));
    let scale = ks.active().then(|| ks.steps());
    for k in (kmin..=kmax).filter(|k| fold.shows(*k)) {
        let y = y_of(k);
        let r = Rect::from_min_size(pos2(grid.left(), y), vec2(grid.width(), kh));
        let mut fill = if is_black_row(k, ks.edo) { pal::row_black() } else { pal::row_white() };
        if scale.is_some() {
            // scale rows lit, others dark, the root tinted
            let step = (k - ks.root as i32).rem_euclid(edo);
            fill = if step == 0 {
                pal::row_root()
            } else if scale.is_some_and(|s| s.has(step)) {
                pal::row_scale()
            } else {
                pal::row_off()
            };
        }
        if hover_key == Some(k) {
            fill = pal::row_hover();
        }
        painter.rect_filled(r, 0.0, fill.gamma_multiply(veil));
        if k % edo == 0 {
            painter.line_segment([pos2(grid.left(), r.bottom()), pos2(grid.right(), r.bottom())], Stroke::new(lw(1.0), pal::octave_line()));
        }
    }
    backdrop::over(&painter, grid, backdrop::Place::PianoRoll);
    let axes = super::pitchlines::Axes { grid, view_beat: vb, ppb, top_key, key_h: kh, edo: ks.edo, fold };
    super::behind::draw(d, &painter, &axes, clip_start);
    let bpb = d.project.tempo().bar_len(clip_start);
    let sub = if d.pr.snap > 0.0 && d.pr.snap as f32 * ppb > 6.0 { d.pr.snap } else if ppb > 12.0 { 1.0 } else { bpb };
    let mut b = snap_floor(vb, sub);
    while x_of(b) < grid.right() {
        let x = x_of(b);
        let col = if (b / bpb).fract().abs() < 1e-6 {
            pal::roll_bar()
        } else if b.fract().abs() < 1e-6 {
            pal::roll_beat()
        } else {
            pal::roll_step()
        };
        painter.line_segment([pos2(x, grid.top()), pos2(x, grid.bottom())], Stroke::new(lw(1.0), col));
        b += sub;
    }
    let ce = x_of(clip_len);
    if ce < grid.right() {
        painter.rect_filled(Rect::from_min_max(pos2(ce.max(grid.left()), grid.top()), grid.max), 0.0, pal::roll_outside());
        painter.line_segment([pos2(ce, grid.top()), pos2(ce, grid.bottom())], Stroke::new(lw(1.5), track_col));
    }
    // trimmed off the left: shaded, the notes there don't play
    let cs = x_of(offset);
    if offset > 0.0 && cs > grid.left() {
        painter.rect_filled(Rect::from_min_max(grid.min, pos2(cs.min(grid.right()), grid.bottom())), 0.0, pal::roll_outside());
        painter.line_segment([pos2(cs, grid.top()), pos2(cs, grid.bottom())], Stroke::new(lw(1.5), track_col));
    }

    // ---------------------------------------------------------------- ruler
    ruler_ui(d, ui, ruler, x_of, beat_of, clip_start, clip_len, track_col, bpb, cid);

    // ---------------------------------------------------------------- notes
    let notes: Vec<Note> = match d.project.clip(cid).map(|(_, c)| &c.data) {
        Some(ClipData::Midi(n)) => n.clone(),
        _ => Vec::new(),
    };
    // the names of the track's first sampler's sub-samplers
    let sub_names: Vec<String> = d.project.track(track_id).and_then(|t| t.instruments.iter().find_map(|s| s.sampler())).map(|s| (1..=s.subs.len()).map(|i| s.unit_name(i)).collect()).unwrap_or_default();
    // the texts of the track's first sampler's syllables
    let syl_names: Vec<String> = d.project.track(track_id).and_then(|t| t.instruments.iter().find_map(|s| s.sampler())).map(|s| s.settings.syllables.iter().map(|y| y.text.clone()).collect()).unwrap_or_default();
    let note_rect = |n: &Note| Rect::from_min_size(pos2(x_of(n.start), grid.top() + (top_key - fold.line(ks.row_of(n)) as f32 - 1.0) * kh), vec2(((n.len as f32) * ppb).max(4.0), kh));
    // 0 body, 1 left edge, 2 right edge
    let hit = |p: egui::Pos2| -> Option<(usize, u8)> {
        notes.iter().enumerate().rev().find(|(_, n)| note_rect(n).expand2(vec2(2.0, 0.0)).contains(p)).map(|(i, n)| {
            let r = note_rect(n);
            // the length (right) edge always gets a grab zone; short notes keep most of their
            // body for moving and only get a left edge once they're wide enough
            let edge = (r.width() * 0.25).clamp(4.0, if crate::ui::phone::on() { 18.0 } else { 9.0 });
            let zone = if p.x >= r.right() - edge { 2 } else if p.x <= r.left() + edge && r.width() > 28.0 { 1 } else { 0 };
            (i, zone)
        })
    };
    if let Some(line) = d.pr.traced.get(&cid).filter(|_| d.pr.show_traced) {
        super::pitchlines::draw_traced(&painter, line, &axes);
    }
    if d.pr.ghosts {
        ghosts(d, &painter, track_id, clip_start, &axes);
    }
    super::rollview::trigger_marks(d, &painter, cid, &axes);
    let bass = if d.pr.colours == super::rollview::Colours::Interval { super::rollview::basses(&notes) } else { Vec::new() };
    let arts: Vec<String> = d.project.track(track_id).map(|t| t.arts.iter().map(|a| a.name.clone()).collect()).unwrap_or_default();
    let mut last = pos2(f32::MIN, f32::MIN);
    for (i, n) in notes.iter().enumerate() {
        let r = note_rect(n);
        if !r.intersects(grid) {
            continue;
        }
        if crate::ui::phone::on() {
            crate::ui::touch::block(r.expand2(vec2(4.0, 2.0)));
        }
        // pulses closer than the eye can tell apart: a plain body (their edges would be all one
        // sees), and not one on top of another
        let tiny = n.len as f32 * ppb < 3.0 && !n.slide && !n.mute;
        if tiny && !n.selected && r.top() == last.y && (r.left() - last.x).abs() < 0.5 {
            continue;
        }
        last = if tiny { r.min } else { pos2(f32::MIN, f32::MIN) };
        let track_col = d.pr.colours.of(n, bass.get(i).copied(), &ks).unwrap_or(track_col);
        if n.mute {
            // (only its outline)
            let c = if n.selected { pal::note_selected() } else { track_col.gamma_multiply(0.45) };
            painter.rect_stroke(r.shrink2(vec2(0.0, 0.5)), theme.style.note_corner.min(kh * 0.5), Stroke::new(lw(1.0), c), egui::StrokeKind::Inside);
            continue;
        }
        let v = n.vel as f32 / 127.0;
        let k = 0.45 + 0.55 * v;
        let fill = Color32::from_rgb((track_col.r() as f32 * k) as u8, (track_col.g() as f32 * k) as u8, (track_col.b() as f32 * k) as u8);
        let rr = r.shrink2(vec2(0.0, 0.5));
        let round = theme.style.note_corner.min(rr.height() * 0.5);
        if n.selected {
            backdrop::glow(&painter, Glows::Selected, rr, round, fill);
        }
        if n.slide {
            // a slide note: a wedge pointing to where it glides, on a dim body
            painter.rect_filled(rr, round, Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 70));
            painter.add(egui::Shape::convex_polygon(vec![rr.left_top(), rr.right_center(), rr.left_bottom()], fill, Stroke::NONE));
            let outline = if n.selected { Stroke::new(lw(1.5), pal::note_selected()) } else { Stroke::new(lw(1.0), fill) };
            painter.rect_stroke(rr, round, outline, egui::StrokeKind::Inside);
            continue;
        }
        if tiny {
            painter.rect_filled(rr, 0.0, if n.selected { pal::note_selected() } else { fill });
            continue;
        }
        // outlined notes: the colour around a see-through body, and in the name
        let hollow = theme.style.note == NoteLook::Outline;
        painter.rect_filled(rr, round, if hollow { fill.gamma_multiply(0.25) } else { fill });
        if theme.style.note == NoteLook::Gloss {
            crate::ui::parts::gloss(&painter, rr, round);
        }
        if let super::rollview::Colours::Expr(e) = d.pr.colours {
            super::rollview::expression(&painter, n, rr.intersect(grid), &axes, e, d.pr.widths);
        }
        // length handle strip
        if r.width() > 10.0 {
            painter.rect_filled(Rect::from_min_max(pos2(rr.right() - 3.0, rr.top() + 1.0), pos2(rr.right() - 1.0, rr.bottom() - 1.0)), cr(1.0), Color32::from_black_alpha(90));
        }
        let outline = if n.selected { Stroke::new(lw(1.5), pal::note_selected()) } else { Stroke::new(lw(1.0), if hollow { fill } else { pal::note_edge() }) };
        painter.rect_stroke(rr, round, outline, egui::StrokeKind::Inside);
        let mut name_w = 0.0;
        if n.syl > 0 && r.width() > 9.0 && kh >= 7.0 {
            // the syllable: a dark badge with its number (and its text, when it fits)
            let txt = match syl_names.get(n.syl as usize - 1).filter(|t| !t.is_empty()) {
                Some(t) if r.width() > 60.0 => format!("{} {t}", n.syl),
                _ => format!("{}", n.syl),
            };
            let txt = if n.syl_off > 0.0 { format!("{txt}'") } else { txt };
            let g = painter.layout_no_wrap(txt, fid((kh * 0.7).min(11.0)), Color32::WHITE);
            let br = Rect::from_min_size(rr.left_top() + vec2(1.0, 1.0), vec2((g.size().x + 4.0).min(rr.width() - 2.0), rr.height() - 2.0));
            painter.rect_filled(br, cr(2.0), Color32::from_black_alpha(150));
            painter.with_clip_rect(br).galley(br.left_center() + vec2(2.0, -g.size().y * 0.5), g, Color32::WHITE);
            name_w = br.width() + 2.0;
        }
        if let Some(a) = (n.art as usize).checked_sub(1).and_then(|a| arts.get(a)).filter(|_| r.width() > 40.0 && kh >= 10.0) {
            let g = painter.layout_no_wrap(a.clone(), fid((kh * 0.6).min(10.0)), pal::note_text());
            if r.width() > g.size().x + name_w + 34.0 {
                painter.galley(pos2(rr.right() - g.size().x - 6.0, rr.top() + 1.0), g, pal::note_text());
            }
        }
        if n.sub > 0 {
            // the sub-sampler: a strip in its colour along the bottom, and its name
            let sc = sub_color(n.sub);
            painter.rect_filled(Rect::from_min_max(pos2(rr.left() + 1.0, rr.bottom() - 3.0), pos2(rr.right() - 1.0, rr.bottom() - 1.0)), 0.0, sc);
            if let Some(name) = sub_names.get(n.sub as usize - 1) {
                let g = painter.layout_no_wrap(name.clone(), fid((kh * 0.6).min(10.0)), sc);
                if r.width() > g.size().x + name_w + 34.0 && kh >= 12.0 {
                    painter.galley(pos2(rr.right() - g.size().x - 5.0, rr.center().y - g.size().y * 0.5), g, sc);
                }
            }
        }
        if r.width() > 26.0 + name_w && kh >= 10.0 {
            painter.text(r.left_center() + vec2(3.0 + name_w, 0.0), Align2::LEFT_CENTER, note_name(n, &ks, conv), fid((kh * 0.7).min(11.0)), if hollow { fill } else { pal::note_text() });
        }
    }
    super::pitchlines::draw(&painter, &notes, &axes, clip_bps(d, cid), d.pr.pitch);
    let ph = d.position_beats() - clip_start;
    if ph >= 0.0 && ph <= clip_len {
        let x = x_of(ph);
        backdrop::playhead(&painter, x, grid.y_range(), Stroke::new(lw(1.5), pal::playhead()));
    }

    // ---------------------------------------------------------------- grid interaction
    let resp = ui.interact(grid, ui.scope_id().with("pr_grid"), Sense::click_and_drag());
    // where Ctrl+V pastes
    let (pressed_l, pressed_r, origin, ptr, any_down) = ui.input(|i| {
        (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.pointer.press_origin(), i.pointer.interact_pos(), i.pointer.any_down())
    });
    let press_here = origin.map(|o| grid.contains(o)).unwrap_or(false) && resp.contains_pointer() || resp.is_pointer_button_down_on();

    // pitch lines take the pointer while Pitch is on (Ctrl+drag still selects)
    let lines = d.pr.pitch;
    let own_box = d.pr.lines.tool != super::linetools::Tool::Draw;
    if lines && d.pr.drag.is_none() && d.pr.box_sel.is_none() {
        let over = press_here || resp.hovered();
        if own_box {
            let playing = d.engine.shared.is_playing().then(|| d.position_beats() - clip_start);
            super::linetools::interact(d, ui, &notes, &axes, over, playing, &painter);
        } else if d.pr.line_drag.is_some() || !super::linetools::vibrato(d, ui, &notes, &axes, over, &painter) {
            super::pitchlines::interact(d, ui, &notes, &axes, over, &painter);
        }
    }
    // hover: cursor + ghost note
    if !lines && d.pr.drag.is_none() && d.pr.box_sel.is_none() {
        if let Some(p) = resp.hover_pos() {
            match hit(p) {
                Some((_, 1 | 2)) => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
                Some(_) => ui.ctx().set_cursor_icon(if ctrl { egui::CursorIcon::Copy } else { egui::CursorIcon::Grab }),
                None if !ctrl => {
                    let k = key_of(p.y);
                    let s = snap_floor(beat_of(p.x), snap).max(0.0);
                    if (0..=last_row).contains(&k) && s < clip_len {
                        let r = Rect::from_min_size(pos2(x_of(s), y_of(k)), vec2(((d.pr.last_len as f32) * ppb).max(4.0), kh));
                        painter.rect_stroke(r.shrink2(vec2(0.0, 0.5)), cr(2.0), Stroke::new(lw(1.0), track_col.gamma_multiply(0.7)), egui::StrokeKind::Inside);
                        painter.text(r.left_center() + vec2(3.0, 0.0), Align2::LEFT_CENTER, row_name(k, ks.edo, conv), fid((kh * 0.7).min(11.0)), track_col.gamma_multiply(0.8));
                    }
                }
                None => ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair),
            }
        }
    }

    // press: decided at the exact press position (not after the drag threshold)
    if lines {
        if pressed_l && press_here && ctrl && d.pr.line_drag.is_none() && !d.pr.lines.busy() {
            d.pr.box_sel = origin.map(|p| (p, p));
        }
    } else if pressed_l && press_here && d.pr.drag.is_none() {
        if let Some(p) = origin {
            match hit(p) {
                Some((i, zone)) => {
                    let n0 = notes[i].clone();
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
                            let sel: Vec<(usize, Note)> = ns.iter().cloned().enumerate().filter(|(_, n)| n.selected).collect();
                            for n in ns.iter_mut() {
                                n.selected = false;
                            }
                            for (j, n) in &sel {
                                if *j == i {
                                    idx = ns.len();
                                }
                                ns.push(n.clone());
                            }
                            dup_from = Some(before);
                        }
                    }
                    let ns = d.selected_notes_mut().map(|n| n.clone()).unwrap_or_default();
                    let mut orig: Vec<(usize, Note)> = vec![(idx, ns[idx].clone())];
                    orig.extend(ns.iter().cloned().enumerate().filter(|(j, n)| n.selected && *j != idx));
                    let kind = match zone {
                        1 => NoteDragKind::ResizeLeft,
                        2 => NoteDragKind::ResizeRight,
                        _ => NoteDragKind::Move,
                    };
                    d.pr.drag = Some(NoteDrag { kind, start_beat: beat_of(p.x), start_key: key_of(p.y) as f64, orig, moved: dup_from.is_some(), dup_from });
                    // clicking a note makes it the template for new notes
                    d.pr.last_len = n0.len;
                    d.pr.last_vel = n0.vel;
                    if !n0.slide {
                        d.pr.syl = n0.syl;
                        d.pr.sub = n0.sub;
                        d.pr.art = n0.art;
                    }
                    if zone == 0 && !n0.slide {
                        d.sound_note(Some((track_id, n0.pitch())));
                    }
                }
                None if ctrl => d.pr.box_sel = Some((p, p)),
                None => {
                    let k = key_of(p.y);
                    let k = if (0..=last_row).contains(&k) { ks.snap_key(k) } else { k };
                    let start = snap_floor(beat_of(p.x), snap).max(0.0);
                    if d.pr.chords.on && !d.pr.slide && (0..=last_row).contains(&k) && start < clip_len {
                        // a chord, which can be dragged on
                        let like = Note { len: d.pr.last_len, vel: d.pr.last_vel, selected: true, art: d.pr.art, syl: d.pr.syl, sub: d.pr.sub, ..Default::default() };
                        let new = d.pr.chords.stamp.notes(k, start, &like, &ks);
                        if !new.is_empty() {
                            d.push_undo();
                            let mut from = 0;
                            if let Some(ns) = d.selected_notes_mut() {
                                ns.iter_mut().for_each(|n| n.selected = false);
                                from = ns.len();
                                ns.extend(new.iter().cloned());
                            }
                            d.snap_dirty = true;
                            d.sound_note(Some((track_id, new[0].pitch())));
                            let orig = new.into_iter().enumerate().map(|(i, n)| (from + i, n)).collect();
                            d.pr.drag = Some(NoteDrag { kind: NoteDragKind::Move, start_beat: beat_of(p.x), start_key: k as f64, orig, moved: true, dup_from: None });
                        }
                    } else if (0..=last_row).contains(&k) && start < clip_len {
                        d.push_undo();
                        let mut n = Note { start, len: d.pr.last_len, vel: d.pr.last_vel, selected: true, slide: d.pr.slide, art: if d.pr.slide { 0 } else { d.pr.art }, syl: if d.pr.slide { 0 } else { d.pr.syl }, sub: if d.pr.slide { 0 } else { d.pr.sub }, ..Default::default() };
                        n.set_pitch(row_pitch(k, ks.edo));
                        let mut idx = 0;
                        if let Some(ns) = d.selected_notes_mut() {
                            if !shift {
                                for n in ns.iter_mut() {
                                    n.selected = false;
                                }
                            }
                            ns.push(n.clone());
                            idx = ns.len() - 1;
                        }
                        d.snap_dirty = true;
                        d.sound_note(Some((track_id, row_pitch(k, ks.edo))));
                        d.pr.drag = Some(NoteDrag { kind: NoteDragKind::Draw, start_beat: beat_of(p.x), start_key: k as f64, orig: vec![(idx, n)], moved: true, dup_from: None });
                    }
                }
            }
        }
    }
    if !lines && pressed_r && press_here && d.pr.drag.is_none() {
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
        } else if let Some((_, anchor)) = drag.orig.first().cloned() {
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
                let mut new_pitch = None;
                if let Some(ns) = d.selected_notes_mut() {
                    match drag.kind {
                        NoteDragKind::Move => {
                            let delta = (snap_beat(anchor.start + db, snap) - anchor.start).max(-min_start);
                            // whole steps, so that notes between the rows stay as far off them
                            let rows = || drag.orig.iter().map(|(_, o)| ks.row_of(o));
                            let (lo, hi) = (rows().fold(f64::MAX, f64::min).floor(), rows().fold(0.0, f64::max).ceil());
                            let limit = |dk: f64| dk.clamp(-lo, (last_row as f64 - hi).max(-lo));
                            let mut dk = limit(dk);
                            let at = ks.row_of(&anchor).round();
                            if !free {
                                dk = limit(ks.snap_key((at + dk) as i32) as f64 - at);
                            }
                            for (i, o) in &drag.orig {
                                if let Some(n) = ns.get_mut(*i) {
                                    n.start = o.start + delta;
                                    ks.set_row(n, ks.row_of(o) + dk);
                                }
                            }
                            let mut to = anchor.clone();
                            ks.set_row(&mut to, ks.row_of(&anchor) + dk);
                            new_pitch = Some(to.pitch());
                            drag_label = Some(format!("{} · beat {:.2}", note_name(&to, &ks, conv), anchor.start + delta + 1.0));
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
                                    n.len = o.len;
                                    n.bend.clone_from(&o.bend);
                                    n.stretch_to((o.len + delta).max(mlen));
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
                                    let len = end - n.start;
                                    n.len = o.len;
                                    n.bend.clone_from(&o.bend);
                                    n.stretch_to(len);
                                }
                            }
                            let l = (anchor.len - delta).max(mlen);
                            drag_label = Some(format!("length {}", len_label(l)));
                        }
                        NoteDragKind::Erase => {}
                    }
                }
                if new_pitch.is_some() {
                    d.sound_note(new_pitch.map(|p| (track_id, p)));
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
            let r = painter.text(p + vec2(14.0, -16.0), Align2::LEFT_BOTTOM, &l, fid(11.0), Color32::WHITE);
            painter.rect_filled(r.expand(3.0), cr(3.0), Color32::from_black_alpha(200));
            painter.text(p + vec2(14.0, -16.0), Align2::LEFT_BOTTOM, &l, fid(11.0), Color32::WHITE);
        }
    }
    // box select
    if let Some((a, _)) = d.pr.box_sel {
        if let Some(p) = ptr {
            d.pr.box_sel = Some((a, p));
            let r = Rect::from_two_pos(a, p);
            painter.rect_filled(r, 0.0, pal::sel());
            painter.rect_stroke(r, 0.0, Stroke::new(lw(1.0), pal::accent()), egui::StrokeKind::Inside);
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
        d.sound_note(None);
        if let Some(dr) = &drag {
            if let (Some(before), Some(ns)) = (dr.dup_from, d.selected_notes_mut()) {
                // Ctrl+click without moving: drop the copies again
                let moved = dr.orig.iter().any(|(i, o)| ns.get(*i).map(|n| n.start != o.start || n.pitch() != o.pitch()).unwrap_or(false));
                if !moved {
                    ns.truncate(before);
                    for (_, o) in &dr.orig {
                        if let Some(n) = ns.iter_mut().find(|n| n.start == o.start && n.pitch() == o.pitch()) {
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
            if p.y < grid.top() + zone && d.pr.top_key < in_view(d, f32::MAX) {
                d.pr.top_key = (d.pr.top_key + ((grid.top() + zone - p.y) * 0.4).min(60.0) * dt).min(in_view(d, f32::MAX));
                moved = true;
            } else if p.y > grid.bottom() - zone && d.pr.top_key - grid.height() / kh > 0.0 {
                d.pr.top_key = (d.pr.top_key - ((p.y - (grid.bottom() - zone)) * 0.4).min(60.0) * dt).max(in_view(d, 0.0));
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
            d.pr.camera.go(d, ui, &axes, &notes, ph);
        }
    }
    if show {
        lit(d, ui, &painter, &notes, &axes, clip_start, track_col);
    } else if d.pr.shadows && super::pitchlines::bends_together(d, cid) {
        let bps = d.project.tempo().bpm(clip_start) / 60.0;
        for (_, line) in super::rollview::shadows(&notes, bps, axes.beat(grid.left()), axes.beat(grid.right())) {
            let line: Vec<egui::Pos2> = line.into_iter().map(|q| axes.at(q.0, q.1)).collect();
            painter.extend(egui::Shape::dashed_line(&line, Stroke::new(lw(1.5), pal::warn().gamma_multiply(0.7)), 5.0, 4.0));
        }
    }

    keys_ui(d, ui, keys, kmin, kmax, y_of, key_of, track_id, conv);
    match d.pr.lane {
        Lane::Expr(e) => super::exprlane::draw(d, ui, vel, &notes, cid, e, track_col),
        Lane::Cc(c) => super::cclane::draw(d, ui, vel, cid, c, track_col),
        l => velocity_ui(d, ui, vel, &notes, x_of, track_col, l == Lane::Release),
    }
    super::exprlane::menu(d, ui, Rect::from_min_max(pos2(full.left(), vel.top()), pos2(vel.left(), full.bottom())), cid);
}

fn lit(d: &DawState, ui: &Ui, p: &egui::Painter, notes: &[Note], ax: &super::pitchlines::Axes, clip_start: f64, col: Color32) {
    if d.engine.shared.is_playing() {
        super::rollview::lights(p, notes, ax, d.position_beats() - clip_start, d.project.tempo().bpm(clip_start) / 60.0, col);
        ui.ctx().request_repaint();
    }
    p.text(ax.grid.right_top() + vec2(-8.0, 6.0), Align2::RIGHT_TOP, "Esc: back to editing", fid(10.0), pal::text_dim());
}

/// The other tracks' notes, faint, behind the ones being edited.
fn ghosts(d: &DawState, p: &egui::Painter, own: u64, clip_start: f64, ax: &super::pitchlines::Axes) {
    let (a, b) = (clip_start + ax.beat(ax.grid.left()), clip_start + ax.beat(ax.grid.right()));
    for t in d.project.tracks.iter().filter(|t| t.id != own) {
        let col = track_color(t.color).gamma_multiply(0.28);
        for c in t.clips.iter().filter(|c| c.is_midi() && !c.muted && c.start < b && c.start + c.len > a) {
            for n in c.played_notes().iter().filter(|n| !n.slide) {
                let from = c.start + n.start;
                let (l, r) = (ax.at(from - clip_start, n.pitch()), ax.at((from + n.len).min(c.start + c.len) - clip_start, n.pitch()));
                let r = Rect::from_min_max(l - vec2(0.0, ax.key_h * 0.4), r + vec2(0.0, ax.key_h * 0.4));
                if r.intersects(ax.grid) {
                    p.rect_filled(r, cr(2.0), col);
                }
            }
        }
    }
}

/// Mutes the selected notes; with `solo` all the others, or none when some are muted already.
pub fn mute_notes(d: &mut DawState, solo: bool) {
    d.push_undo();
    if let Some(ns) = d.selected_notes_mut() {
        if solo {
            let on = !ns.iter().any(|n| n.mute);
            ns.iter_mut().for_each(|n| n.mute = on && !n.selected);
        } else {
            let on = ns.iter().any(|n| n.selected && !n.mute);
            ns.iter_mut().filter(|n| n.selected).for_each(|n| n.mute = on);
        }
    }
    d.snap_dirty = true;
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

/// Colour of sub-sampler `i` (1..) in the piano roll.
pub fn sub_color(i: u8) -> Color32 {
    super::track_color(i as usize + 1)
}

/// The sub-sampler new notes play (when the track's sampler has some); with notes selected,
/// picking one sets theirs too.
fn sub_picker(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let Some(names) = d.project.clip(cid).and_then(|(t, _)| t.instruments.iter().find_map(|s| s.sampler())).filter(|s| !s.subs.is_empty()).map(|s| (0..=s.subs.len()).map(|i| s.unit_name(i)).collect::<Vec<_>>()) else { return };
    let cur = (d.pr.sub as usize).min(names.len() - 1);
    let mut pick = None;
    egui::ComboBox::from_id_salt(("pr_sub", cid))
        .selected_text(RichText::new(format!("{} {}", if cur == 0 { "·".to_string() } else { cur.to_string() }, names[cur])).color(if cur == 0 { pal::text() } else { sub_color(cur as u8) }))
        .width(120.0)
        .show_ui(ui, |ui| {
            for (i, n) in names.iter().enumerate() {
                let label = RichText::new(format!("{} {n}", if i == 0 { "·".to_string() } else { i.to_string() })).color(if i == 0 { pal::text() } else { sub_color(i as u8) });
                if ui.selectable_label(i == cur, label).clicked() {
                    pick = Some(i as u8);
                }
            }
        })
        .response
        .hint("Sub-sampler: which of the sampler's samples new notes play (Shift+0–9; with notes selected it sets theirs too)");
    if let Some(i) = pick {
        d.pr.sub = i;
        let any = d.selected_notes_mut().is_some_and(|n| n.iter().any(|n| n.selected));
        if any {
            d.push_undo();
            if let Some(ns) = d.selected_notes_mut() {
                for n in ns.iter_mut().filter(|n| n.selected && !n.slide) {
                    n.sub = i;
                }
            }
            d.snap_dirty = true;
        }
    }
}

fn toolbar(d: &mut DawState, ui: &mut Ui, cid: u64, track_col: Color32, clip_len: f64) {
    let sel: Vec<Note> = match d.project.clip(cid).map(|(_, c)| &c.data) {
        Some(ClipData::Midi(n)) => n.iter().filter(|n| n.selected).cloned().collect(),
        _ => Vec::new(),
    };
    crate::ui::phone::row(ui, |ui| {
        ui.label(RichText::new(d.project.clip(cid).map(|(_, c)| c.name.clone()).unwrap_or_default()).strong().color(track_col));
        ui.separator();
        ui.label("Snap");
        snap_combo(ui, "pr_snap", &mut d.pr.snap);
        ui.label("New note");
        ui.add(egui::DragValue::new(&mut d.pr.last_len).range(0.015625..=64.0).speed(0.02).custom_formatter(|v, _| len_label(v))).hint("Length of new notes (clicking a note copies its length)");
        ui.add(egui::DragValue::new(&mut d.pr.syl).range(0..=99).prefix("syl ").custom_formatter(|v, _| if v < 0.5 { "all".into() } else { format!("{v:.0}") }))
            .hint("Syllable of new notes: the part of the sample they play (split it in the sampler). Keys 0–9 set it on the selected notes, Alt+0–9 any time");
        sub_picker(d, ui, cid);
        scale_controls(d, ui, cid);
        ui.toggle_value(&mut d.pr.slide, "Slide").hint("Draw slide notes: a slide note makes no sound, it glides the notes it overlaps to its key over its length");
        let key = crate::ui::shortcuts::with_key("Pitch lines: draw how each note's pitch moves", crate::ui::shortcuts::Cmd::RollPitch);
        ui.toggle_value(&mut d.pr.pitch, "Pitch").hint(key);
        super::rollview::menu(d, ui, cid);
        super::rollview::articulations(d, ui, cid);
        super::rollview::save_points(d, ui, cid);
        super::rollview::triggers(d, ui, cid);
        let muted = d.selected_notes_mut().map(|ns| (ns.iter().any(|n| n.mute), ns.iter().any(|n| n.selected))).unwrap_or_default();
        if ui.add_enabled(muted.0 || muted.1, egui::Button::selectable(muted.0, "Solo")).hint("Hear only the selected notes; again: hear all").clicked() {
            mute_notes(d, true);
        }
        ui.separator();
        // selected notes: length & velocity
        // (always there, so that the notes don't jump down when one is selected)
        // (one piece: it goes to the next row as a whole)
        ui.allocate_ui_with_layout(vec2(330.0, ui.spacing().interact_size.y), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add_enabled_ui(!sel.is_empty(), |ui| {
                let first = sel.first().cloned().unwrap_or_default();
                let n = sel.len();
                let what = if n == 0 { "the selected notes (none now)".to_string() } else { format!("the {n} selected notes") };
                let mut len = if n == 0 { d.pr.last_len } else { first.len };
                let lr = ui.add(egui::DragValue::new(&mut len).range(0.015625..=256.0).speed(0.02).custom_formatter(|v, _| len_label(v))).hint(format!("Length of {what}"));
                let mut vel = if n == 0 { 100 } else { first.vel as i32 };
                let vr = ui.add(egui::DragValue::new(&mut vel).range(1..=127).prefix("vel ")).hint(format!("Velocity of {what}"));
                let mut slide = n > 0 && sel.iter().all(|n| n.slide);
                if ui.checkbox(&mut slide, "slide").hint("Make the selected notes slide notes (they glide the notes they overlap)").changed() {
                    set_slide(d, slide);
                }
                let mut mute = n > 0 && sel.iter().all(|n| n.mute);
                if ui.checkbox(&mut mute, "mute").hint("The selected notes stay in the clip but make no sound").changed() {
                    mute_notes(d, false);
                }
                if lr.drag_started() || vr.drag_started() || ((lr.changed() || vr.changed()) && !lr.dragged() && !vr.dragged()) {
                    d.push_undo();
                }
                if lr.changed() || vr.changed() {
                    let set_len = lr.changed();
                    if let Some(ns) = d.selected_notes_mut() {
                        for n in ns.iter_mut().filter(|n| n.selected) {
                            if set_len {
                                n.stretch_to(len);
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
            });
            // (its room stays, so that nothing jumps while the song plays)
            let p = d.project.clip(cid).map_or(Vec::new(), |(_, c)| if let ClipData::Midi(n) = &c.data { super::chordbar::sounding(d, n, c.start - c.offset) } else { Vec::new() });
            let now = super::chordbar::readout(&p);
            let about = super::chordbar::intervals(&p, d);
            ui.add_sized(vec2(64.0, 18.0), egui::Label::new(RichText::new(now.unwrap_or_default()).strong().color(pal::accent())).truncate()).hint(about);
        });
    });
    // what is done to the notes, in a row of its own
    crate::ui::phone::row(ui, |ui| {
        let mut op: Option<&str> = None;
        let target = if sel.is_empty() { "all" } else { "selected" };
        if ui.button("Quantize").hint(format!("Snap {target} note starts to the grid")).clicked() {
            op = Some("q");
        }
        if ui.button("Q ends").hint(format!("Snap {target} note ends to the grid")).clicked() {
            op = Some("qe");
        }
        if ui.button("Legato").hint(format!("Stretch {target} notes up to the next note")).clicked() {
            op = Some("legato");
        }
        if ui.button("×2").hint("Double length").clicked() {
            op = Some("x2");
        }
        if ui.button("÷2").hint("Halve length").clicked() {
            op = Some("d2");
        }
        if ui.button("Select all").clicked() {
            op = Some("all");
        }
        ui.menu_button("Tools", |ui| {
            // side by side: they fit a small window, and all are seen at once (each as wide as it
            // needs: the last one isn't squeezed)
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.horizontal_top(|ui| {
                for g in NoteFn::GROUPS {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(g).small().color(pal::text_dim()));
                        for f in NoteFn::ALL.into_iter().filter(|f| f.group() == g) {
                            if ui.button(f.name()).hint(f.help()).clicked() {
                                open_tool(d, cid, f);
                                ui.close();
                            }
                        }
                    });
                }
            });
        })
        .response
        .shown_open("Tools")
        .hint(format!("Strum, flam, arpeggiate, chop, humanize, velocity ramps, time signature, swing, half time, scale changes… on {target} notes, previewed as you change them"));
        ui.toggle_value(&mut d.voice.open, "Voice").hint("Play and record notes by singing");
        ui.toggle_value(&mut d.pr.chords.on, "Chords").hint("Put chords with a click, build them on notes, and see what fits next");
        if ui.selectable_label(d.pr.notation.is_some(), "Type…").hint("Quick notation: type syllables (1 2* 3' _) or chords (C Am7 G/B) and place them").clicked() {
            if d.pr.notation.is_some() {
                d.pr.notation = None;
            } else {
                open_notation(d, cid);
            }
        }
        if ui.selectable_label(d.pr.maker.is_some(), "Formula").hint("Notes from a formula or a small script, shown as you type").clicked() {
            close_tool(d, true);
            super::maker::toggle(d, cid);
        }
        ui.separator();
        ui.label("Clip");
        let mut len = clip_len;
        if ui.add(egui::DragValue::new(&mut len).range(0.25..=4096.0).speed(0.25).suffix(" beats")).changed() {
            if let Some(clip) = d.project.clip_mut(cid) {
                clip.len = len;
            }
            d.snap_dirty = true;
        }
        ui.separator();
        ui.label(RichText::new("Zoom").small().color(pal::text_dim()));
        let mid_x = ui.max_rect().width() * 0.5;
        if ui.small_button("-").hint("Zoom out (Ctrl+wheel)").clicked() {
            super::arrange::zoom_time_at(&mut d.pr.view_beat, &mut d.pr.px_per_beat, 1.0 / 1.4, mid_x, 8.0, 800.0);
        }
        if ui.small_button("+").hint("Zoom in (Ctrl+wheel)").clicked() {
            super::arrange::zoom_time_at(&mut d.pr.view_beat, &mut d.pr.px_per_beat, 1.4, mid_x, 8.0, 800.0);
        }
        if ui.small_button("Keys -").hint("Smaller keys (Alt+wheel)").clicked() {
            zoom_keys_at(d, 1.0 / 1.25, 150.0);
        }
        if ui.small_button("Keys +").hint("Bigger keys (Alt+wheel)").clicked() {
            zoom_keys_at(d, 1.25, 150.0);
        }
        if ui.small_button("Fit").hint("Show the whole clip and its notes").clicked() {
            fit_view(d, cid, ui.max_rect().width() - KEYS_W, 260.0);
        }
        ui.label(RichText::new("?").color(pal::text_dim())).hint(
            "Click: add note · drag while adding: set its length\n\
             Drag note: move · drag left/right edge: change start/length\n\
             Ctrl+drag note: duplicate · Shift+click: add to selection\n\
             Ctrl+drag empty: box select · Right click/drag: erase\n\
             Shift (or Alt) while dragging: no snap · Alt+wheel: key height · Ctrl+wheel: zoom\n\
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
                        "qe" => n.stretch_to((snap_beat(n.start + n.len, grid) - n.start).max(grid)),
                        "legato" => {
                            if let Some(next) = starts.iter().copied().filter(|s| *s > n.start + 1e-9).fold(None, |a: Option<f64>, s| Some(a.map_or(s, |a| a.min(s)))) {
                                n.stretch_to(next - n.start);
                            }
                        }
                        "x2" => n.stretch_to(n.len * 2.0),
                        "d2" => n.stretch_to((n.len / 2.0).max(1.0 / 64.0)),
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

/// The song's tuning, key and scale: pickers, snap toggle, "Fit to scale".
fn scale_controls(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let ks = d.project.key_scale;
    // (menus stay open: a click in one may be the first of several)
    let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let name = if ks.edo == 12 { "Tuning".to_string() } else { format!("{} EDO", ks.edo) };
    egui::containers::menu::MenuButton::new(name)
        .config(stay.clone())
        .ui(ui, |ui| tuning_menu(d, ui, cid))
        .0
        .shown_open("Tuning")
        .hint("Tuning: how many equal steps an octave has (12 is the usual). Each row is a step");
    let mut to = d.project.key_scale;
    egui::ComboBox::from_id_salt(ui.scope_id().with("pr_root"))
        .width(44.0)
        .selected_text(root_name(to.root, to.edo))
        .show_ui(ui, |ui| {
            for i in 0..to.edo {
                ui.selectable_value(&mut to.root, i, root_name(i, to.edo));
            }
        })
        .response
        .hint("Key of the song");
    let name = if to.active() { to.label() } else { "No scale" };
    egui::containers::menu::MenuButton::new(name)
        .config(stay)
        .ui(ui, |ui| {
            if let Some(ClipData::Midi(n)) = d.project.clip(cid).map(|c| &c.1.data) {
                super::chordbar::guesses(&mut to, n, ui);
            }
            match super::scalepick::picker(ui, to.edo, Some((to.scale, to.own)), true) {
                Some(super::scalepick::Pick::Usual(sc)) => (to.scale, to.own) = (sc, StepSet(0)),
                Some(super::scalepick::Pick::Named(n)) => {
                    if n.edo != 12 {
                        to.set_edo(n.edo);
                    }
                    to.set_steps(n.set(to.edo));
                }
                None => {}
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.vertical(|ui| own_scale(&mut to, ui));
                if to.active() {
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Mode").small().color(pal::text_dim()));
                        ui.horizontal(|ui| {
                            for (name, by, tip) in [("Previous", -1, "The scale's steps from its last note on"), ("Next", 1, "The scale's steps from its second note on: major gives Dorian, then Phrygian…")] {
                                if ui.button(name).hint(tip).clicked() {
                                    to.rotate(by);
                                }
                            }
                        });
                    });
                }
            });
        })
        .0
        .shown_open("Scale")
        .hint("Scale: its rows are lit in the piano roll");
    if to.active() {
        ui.toggle_value(&mut to.snap, "On scale").hint("New and moved notes land on the scale; Up/Down step along it (Shift or Alt while dragging: free)");
        if ui.button("Fit to scale").hint("Move notes that are off the scale to the nearest scale note (the selected ones, or all)").clicked() {
            d.push_undo();
            if let Some(ClipData::Midi(ns)) = d.project.clip_mut(cid).map(|c| &mut c.data) {
                let any = ns.iter().any(|n| n.selected);
                for n in ns.iter_mut().filter(|n| !any || n.selected) {
                    ks.set_row(n, ks.nearest(ks.row_of(n).round() as i32) as f64);
                }
            }
            d.snap_dirty = true;
        }
    }
    if to != d.project.key_scale {
        d.push_undo();
        d.project.key_scale = to;
    }
}

/// A scale typed as the sizes of its steps.
fn own_scale(ks: &mut KeyScale, ui: &mut Ui) {
    let id = egui::Id::NULL.with(("pr_own_steps", ks.edo, ks.steps().0));
    let shown = || ks.steps().steps(ks.edo).iter().map(|s| s.to_string()).collect::<Vec<_>>().join(" ");
    let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(shown);
    ui.label(RichText::new("Own scale: its steps").small().color(pal::text_dim()));
    let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(170.0)).hint("The size of each step from the root, for example 2 2 1 2 2 2 1 for major in 12");
    if r.changed() {
        ui.data_mut(|d| d.insert_temp(id, text.clone()));
    }
    let steps: Vec<u8> = text.split([' ', ',']).filter(|s| !s.is_empty()).map(|s| s.parse().unwrap_or(0)).collect();
    let sum: u32 = steps.iter().map(|s| *s as u32).sum();
    let set = StepSet::from_steps(&steps, ks.edo);
    ui.horizontal(|ui| {
        if ui.add_enabled(set.is_some(), egui::Button::new("Use")).clicked() {
            ks.set_steps(set.unwrap_or_default());
            ui.data_mut(|d| d.remove::<String>(id));
            ui.close();
        }
        if set.is_none() {
            let wrong = if steps.contains(&0) { "whole numbers above 0".into() } else { format!("{sum} of {} steps", ks.edo) };
            ui.label(RichText::new(wrong).small().color(pal::warn()));
        }
    });
}

fn tuning_menu(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let mut edo = d.project.key_scale.edo;
    ui.horizontal_wrapped(|ui| {
        ui.set_max_width(360.0);
        for e in EDOS {
            ui.selectable_value(&mut edo, e, if e == 12 { "12 EDO (usual)".to_string() } else { format!("{e} EDO") }).hint(crate::daw::scales::about(e));
        }
    });
    ui.label(RichText::new("All (bright: with scales of their own)").small().color(pal::text_dim()));
    egui::Grid::new("pr_all_edos").spacing(vec2(2.0, 2.0)).min_col_width(26.0).show(ui, |ui| {
        for e in *EDO_RANGE.start()..=72 {
            let known = crate::daw::scales::NAMED.iter().any(|n| n.edo == e);
            let text = RichText::new(e.to_string()).color(if known { pal::text() } else { pal::text_dim() });
            ui.selectable_value(&mut edo, e, text).hint(crate::daw::scales::about(e));
            if (e - EDO_RANGE.start()) % 14 == 13 {
                ui.end_row();
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label("Any");
        let r = ui.add(egui::DragValue::new(&mut edo).range(EDO_RANGE).speed(0.1).suffix(" EDO")).hint("Any number of equal steps in an octave, from 5 to 96");
        if r.dragged() {
            // (one undo step for the whole drag, taken when it ends)
            d.project.key_scale.set_edo(edo);
        }
    });
    d.set_edo(edo);
    ui.separator();
    let mut each = d.project.key_scale.step_keys;
    if ui.checkbox(&mut each, "Keyboard: one step per key").hint("A MIDI or computer keyboard plays one step for each key up from C5; off, the steps nearest to its keys").changed() {
        d.push_undo();
        d.project.key_scale.step_keys = each;
    }
    ui.separator();
    let mut fit = None;
    if ui.button("Fit notes to tuning").hint("Notes keep their pitch when the tuning changes; this moves the ones between the rows to the nearest row").clicked() {
        fit = Some(vec![cid]);
    }
    if ui.button("Fit the whole song").hint("The same for every clip").clicked() {
        fit = Some(d.project.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id).chain(t.slots.iter().flatten().map(|s| s.clip.id))).collect());
    }
    if let Some(clips) = fit {
        let n = d.fit_to_tuning(&clips);
        d.status = Some(if n == 0 { "All notes are on the tuning's steps".into() } else { format!("Moved {n} notes to the tuning's steps") });
        ui.close();
    }
    ui.separator();
    retune_menu(d, ui);
}

/// What the rows sound at.
fn retune_menu(d: &mut DawState, ui: &mut Ui) {
    use crate::daw::retune::{write_scl, Just, A4_RANGE};
    let id = ui.scope_id().with("pr_retune");
    let mut r = d.project.retune.as_ref().clone();
    ui.horizontal(|ui| {
        ui.label("A4");
        let mut a4 = ui.data(|m| m.get_temp::<f64>(id)).unwrap_or(r.a4);
        let e = ui.add(egui::DragValue::new(&mut a4).range(A4_RANGE).speed(0.1).max_decimals(2).suffix(" Hz")).hint("The reference pitch of the song (440 as usual)");
        // (the song is retuned when the drag ends)
        if e.dragged() || e.has_focus() {
            ui.data_mut(|m| m.insert_temp(id, a4));
        } else {
            r.a4 = a4;
            ui.data_mut(|m| m.remove::<f64>(id));
        }
    });
    let was = r.just;
    let name = |j: Option<Just>| match j {
        None => "Just intonation: off",
        Some(j) => ["Just, up to 5 (sweet thirds)", "Just, up to 7 (barbershop)", "Just, up to 11"][j.limit.min(2) as usize],
    };
    egui::ComboBox::from_id_salt("pr_just").width(200.0).selected_text(name(r.just)).show_ui(ui, |ui| {
        for l in [None, Some(0), Some(1), Some(2)] {
            let j = l.map(|limit| Just { limit, key: was.is_some_and(|j| j.key) });
            ui.selectable_value(&mut r.just, j, name(j));
        }
    });
    if let Some(j) = &mut r.just {
        ui.checkbox(&mut j.key, "Over the key").hint("Pure ratios over the song's key; off: over the lowest note that sounds");
    }
    if let Some(t) = r.table.clone() {
        let rests = t.cents.len() != d.project.key_scale.edo as usize;
        ui.horizontal(|ui| {
            ui.label(RichText::new(if t.name.is_empty() { "Scale from a file" } else { &t.name }).small().color(pal::accent()));
            if ui.small_button("×").hint("Back to equal steps").clicked() {
                r.table = None;
            }
        });
        if rests || r.just.is_some() {
            let why = if rests { format!("It has {} notes, so it only sounds in {0} EDO", t.cents.len()) } else { "Just intonation takes its place".into() };
            ui.label(RichText::new(why).small().color(pal::warn()));
        }
    }
    if r != *d.project.retune {
        d.set_retune(r);
    }
    fn said(d: &mut DawState, e: Result<String, String>) {
        d.status = Some(e.unwrap_or_else(|e| format!("Scala file: {e}")));
    }
    ui.horizontal(|ui| {
        if ui.button("Load scale…").hint("A Scala file (.scl), with a keyboard mapping (.kbm) if you pick both").clicked() {
            crate::ui::dialog::FileDialog::new().add_filter("Scala scale", &["scl", "kbm"]).files_then(|app, files| {
                let d = &mut app.daw;
                let of = |e: &str| files.iter().find(|f| f.extension().is_some_and(|x| x.eq_ignore_ascii_case(e)));
                let e = match of("scl") {
                    Some(s) => d.load_scala(s, of("kbm").map(|p| p.as_path())).map(|_| "Scale loaded".to_string()),
                    None => Err("pick a .scl file (a .kbm goes with one)".into()),
                };
                said(d, e);
            });
            ui.close();
        }
        if ui.button("Save scale…").hint("The song's tuning as a Scala file").clicked() {
            crate::ui::dialog::FileDialog::new().add_filter("Scala scale", &["scl"]).set_file_name("tuning.scl").save_then(|app, f| {
                let d = &mut app.daw;
                let e = std::fs::write(&f, write_scl(&d.project.retune, &d.project.key_scale)).map(|_| "Scale saved".to_string()).map_err(|e| e.to_string());
                said(d, e);
            });
            ui.close();
        }
    });
    if ui.add_enabled(d.project.tuned().is_some(), egui::Button::new("Write into the notes")).hint("Moves all notes of the song to where they sound now, and turns the retuning off").clicked() {
        let n = d.bake_retune();
        d.status = Some(format!("Retuned {n} notes"));
        ui.close();
    }
}

/// The name of the row a note is on, with the cents it is off it.
fn note_name(n: &Note, ks: &KeyScale, conv: crate::dsp::notes::OctaveConvention) -> String {
    let r = ks.row_of(n);
    let off = (r - r.round()) * 1200.0 / ks.edo as f64;
    let name = row_name(r.round() as i32, ks.edo, conv);
    if off.abs() < 0.5 { name } else { format!("{name} {off:+.0}c") }
}

/// Is the nearest of the twelve keys a black one?
fn is_black_row(row: i32, edo: u8) -> bool {
    is_black(row_pitch(row, edo).round() as i32)
}

/// Beats per second where the clip starts (for note tools set in ms).
/// The song's tempo, and where the clip is in it (start, offset).
fn clip_place(d: &DawState, cid: u64) -> (crate::daw::tempo::Tempo, (f64, f64)) {
    (d.project.tempo(), d.project.clip(cid).map_or((0.0, 0.0), |(_, c)| (c.start, c.offset)))
}

fn no_room(left: usize) -> String {
    let what = if left == 1 { "1 note stays as it is" } else { &format!("{left} notes stay as they are") };
    format!("{what}: a clip has room for {} notes", crate::daw::noteshape::MAX_NOTES)
}

fn clip_bps(d: &DawState, cid: u64) -> f64 {
    let start = d.project.clip(cid).map(|(_, c)| c.start).unwrap_or(0.0);
    d.project.tempo().bpm(start) / 60.0
}

/// Open a note tool on the clip (closing one already open, keeping its result). The other
/// selected MIDI clips can take the result too (Apply).
pub fn open_tool(d: &mut DawState, cid: u64, f: NoteFn) {
    super::maker::close(d, true);
    close_tool(d, true);
    let Some((_, c)) = d.project.clip(cid) else { return };
    let ClipData::Midi(notes) = &c.data else { return };
    let (notes, len, start) = (notes.clone(), c.len, c.start);
    d.push_undo();
    let params = d.pr.tool_params.get(f.name()).cloned().filter(|p| p.len() == f.params().len()).unwrap_or_else(|| {
        let mut p = f.defaults();
        if f == NoteFn::Meter {
            // from the signature the clip is in
            let (n, den) = d.project.tempo().sig(start);
            p[0] = crate::daw::notefn::sig_index(n, den);
            if p[1] == p[0] {
                p[1] = if p[0] == 1.0 { 2.0 } else { 1.0 };
            }
        }
        if f == NoteFn::Oscillator {
            p[1] = d.project.retune.a4 as f32;
        }
        p
    });
    // the LFO that is there, to go on with
    let has = (f == NoteFn::Lfo).then(|| notes.iter().filter(|n| n.selected).chain(&notes).find_map(|n| crate::daw::notefn::lfos(n).pop())).flatten();
    let params = has.map(|m| m.params).filter(|p| p.len() == params.len()).unwrap_or(params);
    let others: Vec<u64> = d.selected_clips().into_iter().filter(|&o| o != cid && d.project.clip(o).map(|(_, c)| c.is_midi()).unwrap_or(false)).collect();
    let also = !others.is_empty();
    d.pr.tool = Some(crate::daw::NoteTool { f, params, clip: cid, original: notes, preview: true, shown: None, left: 0, len, others, also });
}

/// Close the note tool: keep what it did (`keep`) or put the notes back.
fn close_tool(d: &mut DawState, keep: bool) {
    let Some(t) = d.pr.tool.take() else { return };
    d.pr.tool_params.insert(t.f.name(), t.params.clone());
    let grid = d.pr.snap;
    let (tempo, place) = clip_place(d, t.clip);
    if !keep {
        if let Some(clip) = d.project.clip_mut(t.clip) {
            clip.data = ClipData::Midi(t.original);
            clip.len = t.len;
        }
        d.snap_dirty = true;
        return;
    }
    let all = !t.original.iter().any(|n| n.selected);
    let (notes, mut left) = crate::daw::notefn::apply_at(t.f, &t.params, &t.original, grid, &tempo, place, &d.project.key_scale);
    if let Some(clip) = d.project.clip_mut(t.clip) {
        clip.data = ClipData::Midi(notes);
        clip.len = crate::daw::notefn::new_len(t.f, &t.params, t.len, all).unwrap_or(t.len);
    }
    grow_clip(d, t.clip);
    if t.also && !t.others.is_empty() {
        left += d.transform_clips(t.f, &t.params, t.clip, &t.others, grid);
    }
    if left > 0 {
        d.status = Some(no_room(left));
    }
    if t.f == NoteFn::Meter && t.params.get(4).copied().unwrap_or(0.0) > 0.5 {
        let (num, den) = crate::daw::notefn::sig(t.params[1]);
        d.set_song_signature(num, den);
    }
    d.snap_dirty = true;
}

/// The open note tool: its settings, live preview, Apply / Cancel.
/// Opens the quick notation bar on the clip: new phrases go after its last note, syllables on
/// the sampler's root key.
pub fn open_notation(d: &mut DawState, cid: u64) {
    let Some((t, c)) = d.project.clip(cid) else { return };
    let at = match &c.data {
        ClipData::Midi(ns) => ns.iter().map(|n| n.start + n.len).fold(0.0, f64::max),
        _ => 0.0,
    };
    let key = t.instruments.iter().find_map(|s| s.sampler()).map(|s| s.settings.root.round().clamp(0.0, 127.0) as u8).unwrap_or(60);
    let old = d.pr.notation.take().unwrap_or(crate::daw::Notation { off: 0.5, ..Default::default() });
    d.pr.notation = Some(crate::daw::Notation { at, key, error: None, ..old });
}

/// Puts the typed phrase into the clip at `at` (selected, the rest deselected) and moves
/// `at` past it. Returns the error text when it doesn't parse.
pub fn place_notation(d: &mut DawState, cid: u64) -> Result<usize, String> {
    use crate::daw::notation;
    let Some(nt) = d.pr.notation.clone() else { return Ok(0) };
    let count = d.project.clip(cid).and_then(|(t, _)| t.instruments.iter().find_map(|s| s.sampler())).map(|s| s.settings.syllables.len()).unwrap_or(0);
    let vel = d.pr.last_vel;
    let edo = d.project.key_scale.edo;
    let (notes, len): (Vec<Note>, f64) = if nt.chords {
        let (ch, len) = notation::parse_chords(&nt.text, 60 + 12 * nt.octave).map_err(|e| e.join("; "))?;
        (ch.iter().flat_map(|(keys, s, l)| keys.iter().map(move |k| {
            let mut n = Note { start: nt.at + s, len: *l, vel, selected: true, ..Default::default() };
            n.set_pitch(row_pitch(key_row(*k, edo), edo));
            n
        })).collect(), len)
    } else {
        let (st, len) = notation::parse_syllables(&nt.text, count, nt.off).map_err(|e| e.join("; "))?;
        (st.iter().map(|s| Note { start: nt.at + s.start, len: s.len, key: nt.key, vel, selected: true, syl: s.syl, syl_off: s.off, ..Default::default() }).collect(), len)
    };
    if notes.is_empty() && len <= 0.0 {
        return Ok(0);
    }
    d.push_undo();
    let n = notes.len();
    if let Some(ns) = d.selected_notes_mut() {
        for x in ns.iter_mut() {
            x.selected = false;
        }
        ns.extend(notes);
        sort_notes(ns);
    }
    if let Some(nt) = &mut d.pr.notation {
        nt.at += len;
    }
    grow_clip(d, cid);
    d.snap_dirty = true;
    Ok(n)
}

fn notation_panel(d: &mut DawState, ui: &mut Ui, cid: u64) {
    if d.pr.notation.is_none() {
        return;
    }
    let mut place = false;
    let mut close = false;
    let count = d.project.clip(cid).and_then(|(t, _)| t.instruments.iter().find_map(|s| s.sampler())).map(|s| s.settings.syllables.len()).unwrap_or(0);
    let Some(nt) = &mut d.pr.notation else { return };
    egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("TYPE NOTES").strong().color(pal::accent()));
            ui.selectable_value(&mut nt.chords, false, "Syllables").hint("1–9 a syllable for a 1/16 (* doubles, ' or # a 1/32 from part-way in, x two 1/32s); _ rests a 1/16, / a 1/32");
            ui.selectable_value(&mut nt.chords, true, "Chords").hint("Chord symbols one beat each (C Am7 F#m7b5 G7/B Dsus4 C6/9, or letters: ceg); * doubles, _ rests");
            let hint = if nt.chords { "C Am* F G7" } else { "1 1 2* _ 3' 3' 4x" };
            let r = ui.add(egui::TextEdit::singleline(&mut nt.text).hint_text(hint).desired_width(260.0).font(egui::TextStyle::Monospace));
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                place = true;
                r.request_focus();
            }
            if r.changed() {
                nt.error = None;
            }
            ui.label(RichText::new("at").small().color(pal::text_dim()));
            ui.add(egui::DragValue::new(&mut nt.at).range(0.0..=100000.0).speed(0.05).custom_formatter(|v, _| format!("{:.2}", v + 1.0)).custom_parser(|s| s.parse::<f64>().ok().map(|v| v - 1.0)))
                .hint("The beat (in the clip) the next phrase starts on; it moves on after each one");
            if nt.chords {
                ui.add(egui::DragValue::new(&mut nt.octave).range(-4..=4).prefix("oct "));
            } else {
                ui.add(egui::DragValue::new(&mut nt.key).range(0..=127).prefix("key ")).hint("The key syllable notes go on (the sampler's root plays them unpitched)");
                ui.add(egui::DragValue::new(&mut nt.off).range(0.0..=0.95).speed(0.01).prefix("' at ").custom_formatter(|v, _| format!("{:.0}%", v * 100.0))).hint("Where ' starts inside its syllable");
                if count > 0 {
                    ui.label(RichText::new(format!("{count} syllables")).small().color(pal::text_dim()));
                } else {
                    ui.label(RichText::new("no syllables yet: split the sample in the sampler").small().color(pal::warn()));
                }
            }
            if ui.button(RichText::new("Place").strong()).hint("Or press Enter").clicked() {
                place = true;
            }
            if ui.button("Close").clicked() {
                close = true;
            }
        });
        if let Some(e) = &nt.error {
            ui.label(RichText::new(e).small().color(pal::warn()));
        }
    });
    if close {
        d.pr.notation = None;
    } else if place {
        let r = place_notation(d, cid);
        if let Some(nt) = &mut d.pr.notation {
            nt.error = r.err();
        }
    }
}

fn tool_panel(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let edo = d.project.key_scale.edo;
    let Some(t) = &mut d.pr.tool else { return };
    if t.clip != cid {
        close_tool(d, false);
        return;
    }
    let mut action = None;
    egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t.f.name()).strong().color(pal::accent())).hint(t.f.help());
            let sel = t.original.iter().filter(|n| n.selected).count();
            ui.label(RichText::new(if sel > 0 { format!("{sel} selected notes") } else { "all notes".into() }).small().color(pal::text_dim()));
            let drawn = crate::daw::notefn::LFO_DRAWN;
            for (j, pd) in t.f.params().iter().enumerate().filter(|(j, _)| t.f != NoteFn::Lfo || *j < drawn) {
                // one fixed cell per setting, so the row wraps between settings, never inside one
                ui.allocate_ui_with_layout(vec2(330.0, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_width(330.0);
                    if t.f == NoteFn::ChangeScale && j % 2 == 1 {
                        super::scalepick::param(ui, pd.name, edo, &mut t.params[j]);
                        return;
                    }
                    crate::ui::widgets::param(ui, ("note_tool", t.f.name(), j), pd, &mut t.params[j]);
                });
            }
            if t.f == NoteFn::Lfo && t.params.get(1) == Some(&7.0) {
                wave_box(ui, &mut t.params[drawn..]);
            }
            if t.left > 0 {
                ui.label(RichText::new(no_room(t.left)).small().color(pal::warn()));
            }
            ui.checkbox(&mut t.preview, "Preview").hint("Hear and see the result while you change the settings");
            if !t.others.is_empty() {
                let what = if t.f.moves_time() { ", moving them to match" } else { "" };
                ui.checkbox(&mut t.also, format!("+ {} other clips", t.others.len())).hint(format!("Apply transforms the other selected MIDI clips too (all their notes){what}"));
            }
            if ui.button(RichText::new("Apply").strong()).clicked() {
                action = Some(true);
            }
            if ui.button("Cancel").clicked() {
                action = Some(false);
            }
        });
    });
    if let Some(keep) = action {
        close_tool(d, keep);
        return;
    }
    // live preview: recompute only when the settings change
    let state = (t.params.clone(), t.preview);
    let (tempo, place) = clip_place(d, cid);
    let ks = d.project.key_scale;
    let Some(t) = &mut d.pr.tool else { return };
    if t.shown.as_ref() != Some(&state) {
        let (notes, left) = if t.preview { crate::daw::notefn::apply_at(t.f, &t.params, &t.original, d.pr.snap, &tempo, place, &ks) } else { (t.original.clone(), 0) };
        t.left = left;
        let all = !t.original.iter().any(|n| n.selected);
        let len = if t.preview { crate::daw::notefn::new_len(t.f, &t.params, t.len, all).unwrap_or(t.len) } else { t.len };
        t.shown = Some(state);
        if let Some(clip) = d.project.clip_mut(cid) {
            clip.data = ClipData::Midi(notes);
            clip.len = len;
        }
        grow_clip(d, cid);
        d.snap_dirty = true;
    }
}

/// A box to draw one wave in, as points of -100 to 100.
fn wave_box(ui: &mut Ui, v: &mut [f32]) {
    let (r, resp) = ui.allocate_exact_size(vec2(180.0, 48.0), Sense::click_and_drag());
    let step = r.width() / v.len() as f32;
    if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on()) {
        // (every point the pointer passed since the last frame)
        let q = p - ui.input(|i| i.pointer.delta());
        let at = |x: f32| (((x - r.left()) / step).round().max(0.0) as usize) % v.len();
        let (a, b) = (at(p.x.min(q.x).max(r.left())), at(p.x.max(q.x).min(r.right() - step)));
        let y = ((r.center().y - p.y) / (r.height() * 0.5) * 100.0).clamp(-100.0, 100.0);
        v[a.min(b)..=a.max(b)].fill(y);
    }
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(3.0), pal::bg_deep());
    p.line_segment([r.left_center(), r.right_center()], Stroke::new(lw(1.0), pal::bar_line()));
    let line = (0..=v.len()).map(|i| pos2(r.left() + step * i as f32, r.center().y - v[i % v.len()] / 100.0 * (r.height() * 0.5 - 2.0))).collect();
    p.add(egui::Shape::line(line, Stroke::new(lw(1.5), pal::accent())));
    resp.hint("Draw one wave");
}

#[allow(clippy::too_many_arguments)]
fn ruler_ui(d: &mut DawState, ui: &mut Ui, ruler: Rect, x_of: impl Fn(f64) -> f32, beat_of: impl Fn(f32) -> f64, clip_start: f64, clip_len: f64, track_col: Color32, bpb: f64, cid: u64) {
    let rp = ui.painter_at(ruler);
    rp.rect_filled(ruler, 0.0, pal::ruler());
    let ppb = x_of(1.0) - x_of(0.0);
    let bar_step = if ppb * bpb as f32 > 40.0 { 1.0 } else { (40.0 / (ppb * bpb as f32)).ceil() as f64 };
    let mut bar = (beat_of(ruler.left()) / bpb).floor().max(0.0);
    while x_of(bar * bpb) < ruler.right() {
        let x = x_of(bar * bpb);
        if (bar / bar_step).fract().abs() < 1e-6 {
            rp.line_segment([pos2(x, ruler.top() + 6.0), pos2(x, ruler.bottom())], Stroke::new(lw(1.0), pal::ruler_text()));
            rp.text(pos2(x + 3.0, ruler.top() + 1.0), Align2::LEFT_TOP, format!("{}", bar as i64 + 1), fid(10.0), pal::ruler_text());
        }
        bar += 1.0;
    }
    let ce = x_of(clip_len);
    rp.rect_filled(Rect::from_min_size(pos2(ce - 4.0, ruler.top()), vec2(8.0, RULER_H)), cr(2.0), track_col);
    let ph = d.position_beats() - clip_start;
    if ph >= 0.0 {
        let x = x_of(ph);
        rp.add(egui::Shape::convex_polygon(vec![pos2(x - 5.0, ruler.top() + 4.0), pos2(x + 5.0, ruler.top() + 4.0), pos2(x, ruler.bottom())], pal::playhead(), Stroke::NONE));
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
            let snap = if super::free(ui) { 1.0 / 64.0 } else if d.pr.snap > 0.0 { d.pr.snap } else { 0.25 };
            if let Some(clip) = d.project.clip_mut(cid) {
                let l = snap_beat(beat_of(p.x), snap).max(clip.offset + snap);
                clip.len = l - clip.offset;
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
    r.hint("Click to move the playhead · drag the coloured marker to change the clip length");
}

#[allow(clippy::too_many_arguments)]
fn keys_ui(d: &mut DawState, ui: &mut Ui, keys: Rect, kmin: i32, kmax: i32, y_of: impl Fn(i32) -> f32, key_of: impl Fn(f32) -> i32, track_id: u64, conv: crate::dsp::notes::OctaveConvention) {
    let kh = d.pr.key_h;
    let kp = ui.painter_at(keys);
    kp.rect_filled(keys, 0.0, pal::bg());
    let kr = ui.interact(keys, ui.scope_id().with("pr_keys"), Sense::click_and_drag());
    let ks = d.project.key_scale;
    let (edo, scale) = (ks.edo as i32, ks.active().then(|| ks.steps()));
    let fold = fold_of(&d.pr, &ks);
    for k in (kmin..=kmax).filter(|k| fold.shows(*k)) {
        let y = y_of(k);
        let r = Rect::from_min_size(pos2(keys.left(), y), vec2(KEYS_W - 2.0, kh));
        let black = is_black_row(k, ks.edo);
        let sounding = d.pr.sounding.is_some_and(|s| pitch_row(s.1, ks.edo).round() as i32 == k);
        let fill = if sounding { pal::key_down() } else if black { pal::key_black() } else { pal::key_white() };
        let rr = if black { Rect::from_min_size(r.min, vec2(KEYS_W * 0.62, kh)) } else { r };
        kp.rect_filled(rr.shrink2(vec2(0.0, 0.5)), cr(1.0), fill);
        let step = (k - ks.root as i32).rem_euclid(edo);
        if scale.is_some_and(|s| s.has(step)) {
            let col = if step == 0 { pal::accent() } else { pal::accent().gamma_multiply(0.45) };
            kp.rect_filled(Rect::from_min_size(pos2(r.right() - 3.0, r.top() + 1.0), vec2(3.0, (kh - 2.0).max(1.0))), 0.0, col);
        }
        // (in twelve the black keys need no names)
        if k % edo == 0 || kh >= 13.0 && (!black || edo != 12) {
            let col = if k % edo == 0 { pal::key_text() } else if black { pal::text_dim() } else { pal::key_text().gamma_multiply(0.7) };
            kp.text(pos2(r.right() - 3.0, r.center().y), Align2::RIGHT_CENTER, if d.pr.degrees { degree_name(k, &ks) } else { row_name(k, ks.edo, conv) }, fid(9.0), col);
        }
    }
    if kr.is_pointer_button_down_on() {
        if let Some(p) = kr.interact_pointer_pos() {
            let k = key_of(p.y);
            if (0..=max_row(ks.edo)).contains(&k) {
                d.sound_note(Some((track_id, row_pitch(k, ks.edo))));
            }
        }
    } else if (kr.drag_stopped() || kr.clicked()) && d.pr.drag.is_none() {
        d.sound_note(None);
    }
}

fn velocity_ui(d: &mut DawState, ui: &mut Ui, vel: Rect, notes: &[Note], x_of: impl Fn(f64) -> f32, track_col: Color32, release: bool) {
    // (64 is how keys are let go as usual)
    let of = |n: &Note| if !release { n.vel } else if n.rel > 0 { n.rel } else { 64 };
    let give = |n: &mut Note, v: u8| if release { n.rel = v } else { n.vel = v };
    let vp = ui.painter_at(vel);
    vp.rect_filled(vel, 0.0, pal::bg());
    vp.line_segment([vel.left_top(), vel.right_top()], Stroke::new(lw(1.0), pal::octave_line()));
    for n in notes {
        let x = x_of(n.start);
        if x < vel.left() || x > vel.right() {
            continue;
        }
        let h = (of(n) as f32 / 127.0) * (vel.height() - 6.0);
        let col = if n.selected { pal::note_selected() } else { track_col };
        vp.line_segment([pos2(x + 1.0, vel.bottom()), pos2(x + 1.0, vel.bottom() - h)], Stroke::new(lw(3.0), col));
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
                            give(n, v);
                        }
                    } else {
                        give(&mut ns[t], v);
                    }
                }
            }
            if !release {
                d.pr.last_vel = v;
            }
            d.snap_dirty = true;
        }
    }
    vr.hint(if release { "Drag over the bars to set how fast keys are let go" } else { "Drag over the bars to set velocities" });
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
        size: egui::Vec2,
        /// What the last frame wrote: text, place, lines.
        texts: Vec<(String, Rect, usize)>,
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
            let mut h = Harness { ctx: egui::Context::default(), d, t: 0.0, grid_px: (0.0, 0.0), mods: Default::default(), size: vec2(1400.0, 700.0), texts: vec![] };
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }
        fn frame(&mut self, events: Vec<Event>) {
            self.t += 1.0 / 60.0;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, self.size)),
                time: Some(self.t),
                events: [vec![Event::ModifiersChanged(self.mods)], events].concat(),
                ..Default::default()
            };
            let d = &mut self.d;
            let mut origin = (0.0, 0.0);
            let out = self.ctx.run_ui(input, |ui| {
                // the grid starts KEYS_W right of the panel and RULER_H + toolbar below its top
                let top = ui.available_rect_before_wrap();
                note_keys(d, ui);
                view_daw(d, crate::dsp::notes::OctaveConvention::FlStudio, ui);
                origin = (top.left(), top.top());
            });
            self.grid_px = origin;
            self.texts = out.shapes.iter().filter_map(|c| if let egui::Shape::Text(t) = &c.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect(), t.galley.rows.len())) } else { None }).collect();
        }
        /// Click the last thing written with this text.
        fn click(&mut self, text: &str) {
            let p = self.texts.iter().rev().find(|t| t.0 == text).unwrap_or_else(|| panic!("no {text} in {:?}", self.texts.iter().map(|t| &t.0).collect::<Vec<_>>())).1.center();
            self.frame(vec![Event::PointerMoved(p)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
            self.frame(vec![]);
            self.frame(vec![]);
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

    /// A finger moves the notes in any direction at once.
    #[test]
    fn fingers_move_the_view_aslant() {
        let mut h = Harness::new();
        let p = h.pos(2.0, 60);
        h.frame(vec![Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase: egui::TouchPhase::Cancel, pos: p, force: None }]);
        h.frame(vec![Event::PointerMoved(p)]);
        let (beat, key) = (h.d.pr.view_beat, h.d.pr.top_key);
        for _ in 0..4 {
            h.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(-20.0, -12.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Trackpad, modifiers: Default::default() }]);
        }
        h.frame(vec![]);
        assert!(h.d.pr.view_beat > beat + 0.2 && h.d.pr.top_key < key - 1.0, "{beat} -> {}, {key} -> {}", h.d.pr.view_beat, h.d.pr.top_key);
    }

    /// With no pattern open, one tap makes one.
    #[test]
    fn a_pattern_from_nothing() {
        let mut h = Harness::new();
        h.d.selected_clip = None;
        let had: usize = h.d.project.tracks.iter().map(|t| t.clips.len()).sum();
        h.frame(vec![]);
        h.click("New pattern");
        assert_eq!(h.d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), had + 1);
        let c = h.d.selected_clip.expect("it is open");
        assert!(h.d.project.clip(c).unwrap().1.is_midi());
    }

    /// One note, C5 from beat 1 to 5, with Pitch on. `at` gives the screen place of a pitch.
    fn pitch_harness() -> (Harness, impl Fn(&Harness, f64, f64) -> egui::Pos2) {
        let mut h = Harness::new();
        h.d.selected_notes_mut().unwrap().push(Note { start: 1.0, len: 4.0, key: 60, vel: 100, selected: true, ..Default::default() });
        h.d.pr.pitch = true;
        // (the second toolbar row moves the grid)
        h.frame(vec![]);
        h.frame(vec![]);
        (h, |h: &Harness, beat: f64, pitch: f64| h.pos(beat, 0) - vec2(0.0, pitch as f32 * h.d.pr.key_h))
    }

    /// With Perform on, a curve is recorded where the song is, not where the pointer is.
    #[test]
    fn perform_expression() {
        use super::super::{exprlane::curves, linetools::Tool};
        use crate::plugins::Expr;
        let (mut h, _) = pitch_harness();
        let cid = h.d.selected_clip.unwrap();
        h.d.pr.lane = Lane::Expr(Expr::Pressure);
        h.d.pr.lines.tool = Tool::Perform;
        h.frame(vec![]);
        h.frame(vec![]);
        let lane = |h: &Harness, v: f32| {
            let get = |k: &str| h.ctx.data(|m| m.get_temp::<f32>(egui::Id::NULL.with(k))).unwrap();
            pos2(600.0, 700.0 - get("pr_test_lane_gap") - 4.0 - v * (get("pr_test_lane_h") - 8.0))
        };
        h.d.engine.shared.play();
        h.d.seek_beat(2.0);
        let a = lane(&h, 0.0);
        h.frame(vec![Event::PointerMoved(a)]);
        h.frame(vec![Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }]);
        for i in 0..=10 {
            h.d.seek_beat(2.0 + i as f64 * 0.2);
            h.frame(vec![Event::PointerMoved(lane(&h, i as f32 / 10.0))]);
        }
        let b = lane(&h, 1.0);
        h.d.engine.shared.stop();
        h.frame(vec![Event::PointerButton { pos: b, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }]);
        let c = &curves(&h.d, cid, Expr::Pressure)[0];
        // (the note starts at beat 1; the pointer stayed at one place across)
        for (t, v) in [(1.0, 0.0), (2.0, 0.5), (3.0, 1.0)] {
            let got = crate::daw::bend::value(c, t).unwrap();
            assert!((got - v).abs() < 0.12, "at {t}: {got}, not {v}: {c:?}");
        }
    }

    /// Every tool on one line and inside the window, also in a small one.
    #[test]
    fn tools_menu_is_not_squeezed() {
        for size in [vec2(1400.0, 700.0), vec2(1000.0, 620.0)] {
            let mut h = Harness::new();
            h.size = size;
            h.frame(vec![]);
            h.click("Tools");
            for f in NoteFn::ALL {
                let t = h.texts.iter().rev().find(|t| t.0 == f.name()).unwrap_or_else(|| panic!("{} isn't there", f.name()));
                assert_eq!(t.2, 1, "{} is on several lines", f.name());
                assert!(Rect::from_min_size(egui::Pos2::ZERO, size).contains_rect(t.1), "{} is outside a window of {size:?}: {:?}", f.name(), t.1);
            }
        }
    }

    #[test]
    fn scales_by_name() {
        let mut h = Harness::new();
        h.frame(vec![]);
        h.click("No scale");
        h.click("Modes");
        h.click("Phrygian dominant");
        assert_eq!((h.d.project.key_scale.label(), h.d.project.key_scale.edo), ("Phrygian dominant", 12));
        // the next mode of it
        h.click("Next");
        assert_eq!(h.d.project.key_scale.steps().steps(12), [3, 1, 2, 1, 2, 2, 1]);
        // typed; one of another tuning brings that along
        let at = h.texts.iter().rev().find(|t| t.0.starts_with("Search")).unwrap().1.center();
        h.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            h.frame(vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        h.frame(vec![Event::Text("maqam rast".into())]);
        h.frame(vec![]);
        h.click("Maqam Rast (24 EDO)");
        let ks = h.d.project.key_scale;
        assert_eq!((ks.label(), ks.edo, ks.steps().steps(24)), ("Maqam Rast", 24, vec![4, 3, 3, 4, 4, 3, 3]));
    }

    /// Curves are drawn in the lane under the notes, on the selected ones.
    #[test]
    fn draw_expression() {
        use super::super::exprlane::curves;
        use crate::daw::bend::value;
        use crate::plugins::Expr;
        let mut h = Harness::new();
        for (start, key) in [(1.0, 60), (3.0, 64)] {
            h.d.selected_notes_mut().unwrap().push(Note { start, len: 2.0, key, vel: 100, ..Default::default() });
        }
        let cid = h.d.selected_clip.unwrap();
        h.d.pr.lane = Lane::Expr(Expr::Pressure);
        h.frame(vec![]);
        h.frame(vec![]);
        // the lane is the lowest part of the 700 px high view
        let vel_h = h.ctx.data(|m| m.get_temp::<f32>(egui::Id::NULL.with("pr_test_lane_h"))).unwrap();
        let at = |h: &Harness, beat: f64, v: f32| pos2(h.pos(beat, 0).x, 700.0 - h.ctx.data(|m| m.get_temp::<f32>(egui::Id::NULL.with("pr_test_lane_gap"))).unwrap() - 4.0 - v * (vel_h - 8.0));
        h.d.checkpoint();
        // across both notes
        let (a, b) = (at(&h, 1.5, 0.0), at(&h, 4.5, 1.0));
        h.drag(a, b, Default::default());
        let c = curves(&h.d, cid, Expr::Pressure);
        for (i, t, v) in [(0, 0.5, 0.0), (0, 2.0, 0.5), (1, 0.0, 0.5), (1, 1.5, 1.0), (1, 2.0, 1.0)] {
            let got = value(&c[i], t).unwrap();
            assert!((got - v).abs() < 0.04, "note {i} at {t}: {got}, not {v}: {c:?}");
        }
        assert!(c.iter().all(|c| c.len() <= 4), "simplified: {c:?}");
        assert_eq!(h.notes().len(), 2);
        // one undo step
        h.d.checkpoint();
        h.d.undo();
        assert!(curves(&h.d, cid, Expr::Pressure).iter().all(|c| c.is_empty()));
        h.d.redo();
        // a point is dragged, and with a selection only that note is drawn on
        let q = c[1].last().copied().unwrap();
        let (a, b) = (at(&h, 3.0 + q.t, q.semis), at(&h, 3.0 + q.t, 0.25));
        h.drag(a, b, Default::default());
        let m = curves(&h.d, cid, Expr::Pressure);
        assert!((m[1].last().unwrap().semis - 0.25).abs() < 0.04 && m[0] == c[0], "{m:?}");
        h.d.selected_notes_mut().unwrap()[0].selected = true;
        let (a, b) = (at(&h, 1.0, 0.8), at(&h, 4.9, 0.8));
        h.drag(a, b, Default::default());
        let s = curves(&h.d, cid, Expr::Pressure);
        assert!(s[1] == m[1] && (value(&s[0], 1.0).unwrap() - 0.8).abs() < 0.04, "{s:?}");
        // a right click takes a point away
        let q = s[0][0];
        let p = at(&h, 1.0 + q.t, q.semis);
        h.frame(vec![Event::PointerMoved(p)]);
        for pressed in [true, false] {
            h.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed, modifiers: Default::default() }]);
        }
        assert_eq!(curves(&h.d, cid, Expr::Pressure)[0].len(), s[0].len() - 1);
        assert_eq!(h.notes()[0].vel, 100, "velocities stay");
    }

    fn bend_at(h: &mut Harness, t: f64) -> f64 {
        h.notes()[0].bend.as_ref().map_or(0.0, |b| b.at(t, 0.0))
    }

    #[test]
    fn draw_a_curve() {
        let (mut h, at) = pitch_harness();
        h.d.checkpoint();
        // from two semitones above the line up to five, over beats 2 to 4
        let (a, b) = (at(&h, 2.0, 62.0), at(&h, 4.0, 65.0));
        h.drag(a, b, Default::default());
        assert_eq!(h.notes().len(), 1, "no note was added");
        for (t, v) in [(0.5, 0.0), (1.05, 2.0), (2.0, 3.5), (2.95, 5.0), (3.5, 0.0)] {
            let got = bend_at(&mut h, t);
            assert!((got - v).abs() < 0.2, "at {t}: {got}, not {v}: {:?}", h.notes()[0].bend);
        }
        assert!(h.notes()[0].bend.as_ref().unwrap().points.len() <= 6, "simplified");
        // back over part of it: only that part changes
        let (a, b) = (at(&h, 3.0, 57.0), at(&h, 2.5, 57.0));
        h.drag(a, b, Default::default());
        assert!((bend_at(&mut h, 1.75) + 3.0).abs() < 0.2 && (bend_at(&mut h, 1.05) - 2.0).abs() < 0.2 && (bend_at(&mut h, 2.95) - 5.0).abs() < 0.2, "{:?}", h.notes()[0].bend);
        // one undo step each
        h.d.checkpoint();
        h.d.undo();
        assert!((bend_at(&mut h, 1.75) - 3.1).abs() < 0.3, "{}", bend_at(&mut h, 1.75));
        h.d.undo();
        assert!(h.notes()[0].bend.is_none());
    }

    /// A line drawn roughly over a sound behind the notes lands on what sounds.
    #[test]
    fn drawing_onto_the_sound() {
        use crate::daw::behind::{Behind, SoundLayer};
        let (mut h, at) = pitch_harness();
        let sr = 48000u32;
        let mut ph = 0.0f64;
        // up a semitone a second
        let spb = 60.0 / h.d.project.bpm;
        let x: Vec<f32> = (0..sr * 2).map(|i| { ph += 440.0 * 2f64.powf((60.0 + i as f64 / sr as f64 - 69.0) / 12.0) / sr as f64; (ph * std::f64::consts::TAU).sin() as f32 }).collect();
        let t = h.d.project.add_track(TrackKind::Audio, "Voice");
        let start = h.d.selected_clip.and_then(|c| h.d.project.clip(c)).map(|c| c.1.start).unwrap();
        let cid = h.d.selected_clip;
        h.d.add_audio_clip(Some(t), start, std::sync::Arc::new(crate::audio::AudioBuf { channels: vec![x], sample_rate: sr }), "voice", None);
        h.d.selected_clip = cid;
        h.d.project.behind = Behind { layers: vec![SoundLayer { track: t, ..Default::default() }], picture: None };
        for _ in 0..400 {
            h.frame(vec![]);
            if crate::ui::daw::behind::ridge(&h.d, start + 2.0, 61.0).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.d.pr.behind.follow = true;
        let n = h.notes()[0].clone();
        let (a, b) = (at(&h, 1.5, 61.4), at(&h, 3.0, 61.0));
        h.drag(a, b, Default::default());
        for beat in [1.7, 2.0, 2.8] {
            let got = n.pitch() + bend_at(&mut h, beat - n.start) as f64;
            assert!((got - 60.0 - beat * spb).abs() < 0.08, "at {beat}: {got}");
        }
    }

    /// A formula shows its notes, takes only what was selected, and goes away again.
    #[test]
    fn formula_panel() {
        let (mut h, _) = pitch_harness();
        let cid = h.d.selected_clip.unwrap();
        let before = h.notes();
        h.d.checkpoint();
        super::super::maker::toggle(&mut h.d, cid);
        h.frame(vec![]);
        h.frame(vec![]);
        assert!(h.notes().len() > 4 && h.notes() != before, "shown at once");
        let m = h.d.pr.maker.as_mut().unwrap();
        m.text = "[0, 2, 4][n".into();
        let shown = h.notes();
        h.frame(vec![]);
        assert_eq!(h.notes(), shown, "a mistake changes nothing");
        super::super::maker::close(&mut h.d, false);
        assert_eq!(h.notes(), before);
        super::super::maker::toggle(&mut h.d, cid);
        let m = h.d.pr.maker.as_mut().unwrap();
        (m.text, m.way) = ("note(0, 72, 1)".into(), None);
        h.frame(vec![]);
        super::super::maker::close(&mut h.d, true);
        assert_eq!(h.notes().iter().map(|n| n.key).collect::<Vec<_>>(), [72]);
        h.d.checkpoint();
        h.d.undo();
        assert_eq!(h.notes(), before, "one step back");
    }

    /// On one wheel, a held note is pulled along by a newer one's bend.
    #[test]
    fn bend_shadows() {
        let held = Note { start: 0.0, len: 4.0, key: 60, vel: 100, ..Default::default() };
        let mut slid = Note { start: 1.0, len: 2.0, key: 64, vel: 100, ..Default::default() };
        slid.bend = crate::daw::bend::with_line(&slid, vec![crate::daw::bend::Point { t: 0.0, semis: 0.0, curve: 0.0 }, crate::daw::bend::Point { t: 2.0, semis: 2.0, curve: 0.0 }]);
        let s = super::super::rollview::shadows(&[held.clone(), slid], 2.0, 0.0, 4.0);
        assert!(s.len() == 1 && s[0].0 == 0, "only the held one");
        let near = |t: f64| s[0].1.iter().min_by(|a, b| (a.0 - t).abs().total_cmp(&(b.0 - t).abs())).unwrap().1;
        assert!((near(2.0) - 61.0).abs() < 0.05 && near(0.5) == 60.0 && near(3.5) == 60.0);
        assert!(super::super::rollview::shadows(&[held.clone(), Note { key: 67, ..held }], 2.0, 0.0, 4.0).is_empty());
    }

    #[test]
    fn points_add_move_remove() {
        let (mut h, at) = pitch_harness();
        // a click on the line: a point there
        let p = at(&h, 3.0, 60.0);
        h.drag(p, p, Default::default());
        assert_eq!(h.notes()[0].bend.as_ref().unwrap().points.len(), 3);
        // up three and a bit: lands on a key; with Shift it stays between them
        let q = at(&h, 3.0, 63.3);
        h.drag(p, q, Default::default());
        assert_eq!(bend_at(&mut h, 2.0), 3.0);
        assert_eq!(bend_at(&mut h, 1.0), 1.5);
        let r = at(&h, 3.0, 64.4);
        h.drag(at(&h, 3.0, 63.0), r, Modifiers::SHIFT);
        assert!((bend_at(&mut h, 2.0) - 4.4).abs() < 0.05, "{}", bend_at(&mut h, 2.0));
        // on the scale
        h.d.project.key_scale = crate::daw::project::KeyScale { scale: crate::dsp::notes::Scale::Major, root: 0, snap: true, ..Default::default() };
        // (the buttons of a scale can move the grid)
        h.frame(vec![]);
        h.frame(vec![]);
        h.drag(at(&h, 3.0, 64.4), at(&h, 3.0, 66.0), Default::default());
        assert_eq!(bend_at(&mut h, 2.0), 5.0, "F# is off C major");
        // a right-click removes it, and the note stays
        let c = at(&h, 3.0, 65.0);
        for pressed in [true, false] {
            h.frame(vec![Event::PointerMoved(c), Event::PointerButton { pos: c, button: PointerButton::Secondary, pressed, modifiers: Default::default() }]);
        }
        assert_eq!(h.notes().len(), 1);
        assert_eq!(bend_at(&mut h, 2.0), 0.0);
    }

    /// Many points at once, the brush, the knife, and vibrato pulled up by its handle.
    #[test]
    fn line_tools() {
        use super::super::linetools::{delete_points, Keep, Tool};
        let (mut h, at) = pitch_harness();
        let pt = |t: f64, semis: f32| crate::daw::bend::Point { t, semis, curve: 0.0 };
        let line = vec![pt(0.0, 0.0), pt(1.0, 2.0), pt(2.0, 2.0), pt(4.0, 0.0)];
        h.d.selected_notes_mut().unwrap()[0].bend = crate::daw::bend::with_line(&Note { len: 4.0, ..Default::default() }, line);
        h.d.pr.lines.tool = Tool::Points;
        h.frame(vec![]);
        h.frame(vec![]);
        // a box around the two in the middle, then up two and later by half a beat
        let (a, b) = (at(&h, 1.7, 63.4), at(&h, 3.3, 60.9));
        h.drag(a, b, Default::default());
        assert_eq!(h.d.pr.lines.sel, [(0, 1), (0, 2)]);
        let (a, b) = (at(&h, 2.0, 62.0), at(&h, 2.5, 64.0));
        h.drag(a, b, Default::default());
        let p = |h: &mut Harness| h.notes()[0].bend.as_ref().unwrap().points.iter().map(|p| (p.t, p.semis)).collect::<Vec<_>>();
        assert_eq!(p(&mut h), [(0.0, 0.0), (1.5, 4.0), (2.5, 4.0), (4.0, 0.0)]);
        // the right side of their box: twice as far apart, past the last point and only to the end
        let r = at(&h, 3.5, 64.0) + vec2(9.0, 0.0);
        h.drag(r, at(&h, 4.5, 64.0), Default::default());
        assert_eq!(p(&mut h), [(0.0, 0.0), (1.5, 4.0), (3.5, 4.0), (4.0, 0.0)]);
        assert!(delete_points(&mut h.d) && !delete_points(&mut h.d));
        assert_eq!(p(&mut h), [(0.0, 0.0), (4.0, 0.0)]);
        // the brush pushes what is under it, and nothing beside it
        h.d.pr.lines.tool = Tool::Brush;
        h.d.pr.lines.brush = 80.0;
        h.frame(vec![]);
        let (a, b) = (at(&h, 3.0, 60.0), at(&h, 3.0, 63.0));
        h.drag(a, b, Default::default());
        assert!((bend_at(&mut h, 2.0) - 3.0).abs() < 0.1 && bend_at(&mut h, 1.4).abs() < 0.05 && bend_at(&mut h, 1.75) > 0.5, "{:?}", p(&mut h));
        // the knife, straight down on beat 3
        h.d.pr.lines.tool = Tool::Cut;
        h.frame(vec![]);
        h.d.checkpoint();
        let (a, b) = (at(&h, 3.0, 66.0), at(&h, 3.0, 59.0));
        h.drag(a, b, Default::default());
        assert_eq!(h.notes().iter().map(|n| (n.start, n.len)).collect::<Vec<_>>(), [(1.0, 2.0), (3.0, 2.0)]);
        h.d.checkpoint();
        h.d.undo();
        h.d.pr.lines.keep = Keep::Right;
        h.frame(vec![]);
        h.drag(a, b, Default::default());
        assert_eq!(h.notes().iter().map(|n| (n.start, n.len)).collect::<Vec<_>>(), [(3.0, 2.0)]);
        // vibrato: the handle is over the note's middle
        h.d.pr.lines.tool = Tool::Draw;
        h.d.selected_notes_mut().unwrap()[0].bend = None;
        h.d.selected_notes_mut().unwrap()[0].selected = true;
        h.frame(vec![]);
        let a = at(&h, 4.0, 60.0) - vec2(0.0, 16.0);
        h.drag(a, a - vec2(0.0, 14.0), Default::default());
        let v = h.notes()[0].bend.as_ref().and_then(|b| b.vibrato).expect("vibrato");
        assert!((v.depth - 100.0).abs() < 1.0, "a row is a semitone: {}", v.depth);
        assert!(h.notes()[0].bend.as_ref().unwrap().points.is_empty(), "nothing drawn");
    }

    #[test]
    fn muted_and_solo_notes() {
        let mut h = Harness::new();
        for key in [60, 64] {
            h.d.selected_notes_mut().unwrap().push(Note { start: 1.0, len: 2.0, key, vel: 100, selected: key == 60, ..Default::default() });
        }
        let cid = h.d.selected_clip.unwrap();
        let heard = |h: &Harness| h.d.project.clip(cid).unwrap().1.played_notes().iter().map(|n| n.key).collect::<Vec<_>>();
        mute_notes(&mut h.d, true);
        h.d.pr.ghosts = true;
        h.frame(vec![]);
        assert_eq!(heard(&h), [60]);
        mute_notes(&mut h.d, true);
        assert_eq!(heard(&h), [60, 64]);
        mute_notes(&mut h.d, false);
        assert_eq!(heard(&h), [64]);
        let j = serde_json::to_string(&h.notes()[0]).unwrap();
        assert!(serde_json::from_str::<Note>(&j).unwrap().mute && !serde_json::to_string(&h.notes()[1]).unwrap().contains("mute"));
    }

    /// A click puts a chord, which can be dragged on; the strip names and selects it.
    #[test]
    fn chords_by_click() {
        let mut h = Harness::new();
        h.d.project.key_scale.scale = crate::dsp::notes::Scale::Major;
        (h.d.pr.chords.on, h.d.pr.chord_names) = (true, true);
        h.frame(vec![]);
        h.frame(vec![]);
        let keys = |h: &mut Harness| h.notes().iter().map(|n| (n.start, n.key)).collect::<Vec<_>>();
        let a = h.pos(1.1, 62);
        h.drag(a, a, Default::default());
        assert_eq!(keys(&mut h), [(1.0, 62), (1.0, 65), (1.0, 69)]);
        let (a, b) = (h.pos(3.1, 60), h.pos(4.1, 60));
        h.drag(a, b, Default::default());
        assert_eq!(&keys(&mut h)[3..], [(4.0, 60), (4.0, 64), (4.0, 67)]);
        // the strip lies right over the grid
        h.d.pr.chords.on = false;
        h.frame(vec![]);
        h.frame(vec![]);
        let p = pos2(h.pos(1.5, 60).x, h.ctx.data(|m| m.get_temp::<f32>(egui::Id::NULL.with("pr_test_grid_top"))).unwrap() - 8.0);
        h.drag(p, p, Default::default());
        assert_eq!(h.notes().iter().map(|n| n.selected).collect::<Vec<_>>(), [true, true, true, false, false, false]);
        let ns = h.notes();
        assert_eq!(super::super::chordbar::readout(&super::super::chordbar::sounding(&h.d, &ns, 0.0)).as_deref(), Some("Dm"));
        // on notes that are there, and after the last
        h.d.pr.chords.stamp.pick = crate::daw::chords::Pick::Kind(6);
        super::super::chordbar::build_on_notes(&mut h.d);
        assert_eq!(h.notes().len(), 9);
        let cid = h.d.selected_clip.unwrap();
        assert_eq!(super::super::chordbar::append(&mut h.d, cid, 7, 0), Some(5.0));
        assert_eq!(h.notes().iter().filter(|n| n.selected).map(|n| n.key % 12).collect::<Vec<_>>(), [7, 11, 2]);
    }

    /// With only the scale's rows shown, notes go where the pointer is.
    #[test]
    fn folded_to_the_scale() {
        let mut h = Harness::new();
        h.d.project.key_scale.scale = crate::dsp::notes::Scale::Major;
        h.d.selected_notes_mut().unwrap().push(Note { start: 6.0, len: 1.0, key: 61, vel: 100, ..Default::default() });
        h.d.pr.fold = true;
        h.frame(vec![]);
        h.frame(vec![]);
        let tb = h.ctx.data(|m| m.get_temp::<f32>(egui::Id::NULL.with("pr_test_grid_top"))).unwrap();
        let f = h.d.pr.shown_fold;
        let y = |h: &Harness, key: f64| tb + (h.d.pr.top_key - f.line(key) as f32 - 0.5) * h.d.pr.key_h;
        for (i, k) in [60u8, 62, 64, 65, 67].into_iter().enumerate() {
            let p = pos2(h.pos(i as f64 + 0.1, 60).x, y(&h, k as f64));
            h.drag(p, p, Default::default());
            assert_eq!(h.notes().iter().find(|n| n.start == i as f64).map(|n| n.key), Some(k));
        }
        assert!((y(&h, 62.0) - y(&h, 60.0) + h.d.pr.key_h).abs() < 0.01, "one line apart");
        // a note between the rows can still be taken
        let p = pos2(h.pos(6.5, 60).x, y(&h, 61.0));
        h.drag(p, p + vec2(0.0, -h.d.pr.key_h), Default::default());
        let k = h.notes().iter().find(|n| n.start == 6.0).unwrap().pitch();
        assert!(k > 61.0, "{k}");
    }

    #[test]
    fn bend_a_segment() {
        let (mut h, at) = pitch_harness();
        let line = vec![crate::daw::bend::Point::default(), crate::daw::bend::Point { t: 4.0, semis: 4.0, curve: 0.0 }];
        h.d.selected_notes_mut().unwrap()[0].bend = crate::daw::bend::with_line(&Note { len: 4.0, ..Default::default() }, line);
        h.frame(vec![]);
        let a = at(&h, 3.0, 62.0);
        h.drag(a, a + vec2(0.0, 40.0), Default::default());
        let v = bend_at(&mut h, 2.0);
        assert!(v < 1.5, "pulled down: {v}");
        assert_eq!((bend_at(&mut h, 0.0), bend_at(&mut h, 4.0)), (0.0, 4.0), "its ends stay");
    }

    /// With Pitch off notes are edited as ever, and take their curves along.
    #[test]
    fn curves_follow_the_note() {
        let (mut h, at) = pitch_harness();
        h.d.selected_notes_mut().unwrap()[0].bend = crate::daw::bend::with_line(&Note { len: 4.0, ..Default::default() }, vec![crate::daw::bend::Point::default(), crate::daw::bend::Point { t: 4.0, semis: 4.0, curve: 0.0 }]);
        h.d.pr.pitch = false;
        h.frame(vec![]);
        h.frame(vec![]);
        let (a, b) = (at(&h, 4.97, 60.0), at(&h, 6.97, 60.0));
        h.drag(a, b, Default::default());
        assert_eq!(h.notes()[0].len, 6.0);
        assert_eq!(bend_at(&mut h, 3.0), 2.0, "stretched with it");
        let (a, b) = (at(&h, 3.0, 60.0), at(&h, 3.0, 62.0));
        h.drag(a, b, Default::default());
        assert_eq!((h.notes()[0].key, bend_at(&mut h, 3.0)), (62, 2.0));
    }

    /// The Pitch row's moves and vibrato work on the selection.
    #[test]
    fn shapes_and_vibrato() {
        let (mut h, _) = pitch_harness();
        h.d.selected_notes_mut().unwrap().push(Note { start: 5.0, len: 1.0, key: 67, vel: 100, ..Default::default() });
        super::super::pitchlines::change(&mut h.d, |n, next| crate::daw::bend::shape(crate::daw::bend::Shape::GlideToNext, n, next));
        assert_eq!(bend_at(&mut h, 4.0), 7.0);
        assert!(h.notes()[1].bend.is_none(), "not selected");
    }

    fn key(k: Key, m: Modifiers) -> Vec<Event> {
        vec![Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: m }]
    }

    /// A roll in 31 EDO, with rows 145 to 185 or so in view (`pos` takes rows).
    fn harness_31() -> Harness {
        let mut h = Harness::new();
        h.d.set_edo(31);
        h.frame(vec![]);
        h.d.pr.top_key = 180.0;
        h.frame(vec![]);
        h
    }

    #[test]
    fn rows_are_steps() {
        let mut h = harness_31();
        for (i, row) in [155, 156, 165, 173].into_iter().enumerate() {
            let p = h.pos(i as f64 + 0.1, row);
            h.drag(p, p, Default::default());
        }
        let n = h.notes();
        assert_eq!(n.iter().map(|n| pitch_row(n.pitch(), 31)).collect::<Vec<_>>(), [155.0, 156.0, 165.0, 173.0]);
        assert_eq!((n[0].key, n[0].tune), (60, 0.0));
        assert!((n[1].pitch() - 60.0 - 12.0 / 31.0).abs() < 1e-6);
        assert_eq!(note_name(&n[1], &h.d.project.key_scale, crate::dsp::notes::OctaveConvention::FlStudio), "C+5");
    }

    #[test]
    fn moving_by_steps() {
        let mut h = harness_31();
        let rows = |h: &mut Harness| h.notes().iter().map(|n| pitch_row(n.pitch(), 31)).collect::<Vec<_>>();
        let p = h.pos(1.1, 155);
        h.drag(p, p, Default::default());
        // dragged up four steps, then by the keys
        let (a, b) = (h.pos(1.5, 155), h.pos(1.5, 159));
        h.drag(a, b, Default::default());
        assert_eq!(rows(&mut h), [159.0]);
        h.frame(key(Key::ArrowDown, Modifiers::NONE));
        assert_eq!(rows(&mut h), [158.0]);
        h.mods = Modifiers::SHIFT;
        h.frame(key(Key::ArrowUp, Modifiers::SHIFT));
        assert_eq!(rows(&mut h), [189.0]);
        h.frame(key(Key::ArrowDown, Modifiers::SHIFT));
        h.mods = Modifiers::NONE;
        // on the scale: from E- (off C major) down to D and up to E
        h.d.project.key_scale.scale = crate::dsp::notes::Scale::Major;
        h.d.project.key_scale.snap = true;
        h.frame(key(Key::ArrowDown, Modifiers::NONE));
        let low = rows(&mut h);
        h.frame(key(Key::ArrowUp, Modifiers::NONE));
        assert_eq!((low, rows(&mut h)), (vec![155.0], vec![160.0]));
        // a tenth of a semitone off its row: it stays as far off
        h.d.project.key_scale.snap = false;
        h.d.selected_notes_mut().unwrap()[0].set_pitch(row_pitch(160, 31) + 0.1);
        h.frame(key(Key::ArrowUp, Modifiers::NONE));
        assert!((h.notes()[0].pitch() - row_pitch(161, 31) - 0.1).abs() < 1e-5);
        let (a, b) = (h.pos(1.5, 161), h.pos(1.5, 165));
        h.drag(a, b, Default::default());
        assert!((h.notes()[0].pitch() - row_pitch(165, 31) - 0.1).abs() < 1e-5);
    }

    #[test]
    fn edges_keep_intervals() {
        let mut h = Harness::new();
        for k in [124u8, 127] {
            h.d.selected_notes_mut().unwrap().push(Note { start: 1.0, len: 1.0, key: k, vel: 100, selected: true, ..Default::default() });
        }
        h.frame(key(Key::ArrowUp, Modifiers::NONE));
        assert_eq!(h.notes().iter().map(|n| n.key).collect::<Vec<_>>(), [124, 127]);
        h.frame(key(Key::ArrowDown, Modifiers::NONE));
        assert_eq!(h.notes().iter().map(|n| n.key).collect::<Vec<_>>(), [123, 126]);
    }

    /// Another tuning leaves the notes and the view at their pitch; fitting moves them.
    #[test]
    fn new_tuning_moves_nothing() {
        let mut h = Harness::new();
        for k in [60u8, 64, 67] {
            h.d.selected_notes_mut().unwrap().push(Note { start: 1.0, len: 1.0, key: k, vel: 100, ..Default::default() });
        }
        h.d.checkpoint();
        let before = h.notes();
        let cid = h.d.selected_clip.unwrap();
        h.d.set_edo(31);
        h.frame(vec![]);
        assert_eq!(h.notes(), before);
        let middle = |h: &Harness| {
            let y = |r: i32| h.pos(0.0, r).y;
            (y(0) - 350.0) / (y(0) - y(1)) * 12.0 / h.d.project.key_scale.edo as f32
        };
        let shown = middle(&h);
        assert_eq!(h.d.fit_to_tuning(&[cid]), 2);
        assert_eq!(h.notes().iter().map(|n| pitch_row(n.pitch(), 31)).collect::<Vec<_>>(), [155.0, 165.0, 173.0]);
        assert_eq!(h.d.fit_to_tuning(&[cid]), 0);
        // undo takes the tuning back, and the view with it
        h.d.undo();
        h.d.undo();
        h.frame(vec![]);
        assert_eq!((h.d.project.key_scale.edo, h.notes()), (12, before));
        assert!((h.d.pr.top_key - 72.0).abs() < 0.01);
        assert!((middle(&h) - shown).abs() < 1.0, "the same pitches in view: {} {shown}", middle(&h));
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

    /// Digits give the selected notes a syllable and make it the pencil's; Alt+digit sets only
    /// the pencil's; clicking a note picks up its syllable.
    #[test]
    fn syllable_keys() {
        let mut h = Harness::new();
        let key = |k: Key, m: Modifiers| vec![Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: m }];
        for (s, k) in [(0.0, 60u8), (2.0, 62)] {
            h.d.selected_notes_mut().unwrap().push(Note { start: s, len: 1.0, key: k, vel: 100, selected: k == 60, ..Default::default() });
        }
        h.frame(key(Key::Num3, Modifiers::NONE));
        let n = h.notes();
        assert_eq!((n[0].syl, n[1].syl), (3, 0), "only the selected note");
        assert_eq!(h.d.pr.syl, 3);
        // nothing selected: a plain digit does nothing (it plays the computer keyboard), Alt+digit sets the pencil
        h.frame(vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        h.frame(key(Key::Num5, Modifiers::NONE));
        assert_eq!(h.d.pr.syl, 3);
        h.mods = Modifiers::ALT;
        h.frame(key(Key::Num5, Modifiers::ALT));
        h.mods = Modifiers::NONE;
        assert_eq!(h.d.pr.syl, 5);
        assert_eq!(h.notes()[0].syl, 3, "Alt+digit leaves unselected notes alone");
        let p = h.pos(4.1, 65);
        h.drag(p, p, Default::default());
        assert!(h.notes().iter().any(|n| n.key == 65 && n.syl == 5), "new notes get the pencil's syllable");
        // clicking the first note picks up its syllable
        let p = h.pos(0.4, 60);
        h.drag(p, p, Default::default());
        assert_eq!(h.d.pr.syl, 3);
    }

    /// Typed syllables and chords land after the clip's notes, one phrase after another;
    /// a bad phrase places nothing.
    #[test]
    fn quick_notation() {
        let mut h = Harness::new();
        let cid = h.d.selected_clip.unwrap();
        h.d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 60, vel: 100, ..Default::default() });
        open_notation(&mut h.d, cid);
        let nt = h.d.pr.notation.as_mut().unwrap();
        assert_eq!(nt.at, 1.0);
        nt.text = "1 2* _ 3'".into();
        assert_eq!(place_notation(&mut h.d, cid), Ok(3));
        let n = h.notes();
        let typed: Vec<(f64, u8, f32)> = n.iter().filter(|n| n.selected).map(|n| (n.start, n.syl, n.syl_off)).collect();
        assert_eq!(typed, vec![(1.0, 1, 0.0), (1.25, 2, 0.0), (2.0, 3, 0.5)]);
        assert_eq!(h.d.pr.notation.as_ref().unwrap().at, 2.125);
        // chords follow on
        let nt = h.d.pr.notation.as_mut().unwrap();
        nt.chords = true;
        nt.text = "C G/B".into();
        assert_eq!(place_notation(&mut h.d, cid), Ok(6));
        assert!(h.notes().iter().any(|n| n.key == 59 && n.start == 3.125), "G/B puts B under the G");
        let before = h.notes().len();
        h.d.pr.notation.as_mut().unwrap().text = "C Hm".into();
        assert!(place_notation(&mut h.d, cid).is_err());
        assert_eq!(h.notes().len(), before);
    }

    /// Notes paste at the playhead wherever the pointer is, again right after, and from clipboard text.
    #[test]
    fn copy_paste_notes() {
        let mut h = Harness::new();
        for (s, k) in [(0.0, 60u8), (0.5, 62)] {
            h.d.selected_notes_mut().unwrap().push(Note { start: s, len: 1.0, key: k, vel: 100, selected: true, slide: false, ..Default::default() });
        }
        h.frame(vec![Event::Copy]);
        assert_eq!(h.d.pr.clipboard.len(), 2);
        let text = notes_to_text(&h.d.pr.clipboard);
        assert_eq!(text_to_notes(&text).unwrap().len(), 2);
        assert!(text_to_notes("hello").is_none() && text_to_notes("karvus-notes:[]").is_none());
        // the playhead near beat 2, the pointer elsewhere: pasted from beat 2 (the 1/4 grid)
        let from = h.d.project.clip(h.d.selected_clip.unwrap()).map(|(_, c)| c.start - c.offset).unwrap();
        h.d.seek_beat(from + 2.1);
        let p = h.pos(1.0, 70);
        h.frame(vec![Event::PointerMoved(p)]);
        h.frame(vec![Event::Paste(text.clone())]);
        let starts = |h: &mut Harness| { let mut v: Vec<f64> = h.notes().iter().map(|n| n.start).collect(); v.sort_by(f64::total_cmp); v };
        assert_eq!(starts(&mut h), vec![0.0, 0.5, 2.0, 2.5]);
        // again: right after, where the playhead went (the copied notes span 1.5 beats)
        h.frame(vec![Event::Paste(text)]);
        assert_eq!(starts(&mut h), vec![0.0, 0.5, 2.0, 2.5, 3.5, 4.0]);
        // notes copied somewhere else (another project or Karvus) arrive as text
        let other = notes_to_text(&[Note { start: 2.0, len: 0.5, key: 72, vel: 90, selected: false, slide: false, ..Default::default() }]);
        h.d.seek_beat(from + 1.0);
        h.frame(vec![Event::Paste(other)]);
        assert!(h.notes().iter().any(|n| n.key == 72 && n.start == 1.0 && n.selected));
    }

    /// Holding Shift while drawing or dragging ignores the grid.
    #[test]
    fn shift_drag_ignores_snap() {
        let mut h = Harness::new();
        let p = h.pos(1.1, 60);
        h.drag(p, p, egui::Modifiers::SHIFT);
        let n = h.notes();
        assert_eq!(n.len(), 1);
        assert!((n[0].start - 1.1).abs() < 0.02 && (n[0].start - 1.0).abs() > 0.05, "unsnapped start: {}", n[0].start);
        // without Shift a drag snaps
        let start = n[0].start;
        let b = h.pos(start + 0.5, 60);
        h.drag(b, b + vec2(0.13 * 80.0, 0.0), Default::default());
        let s1 = h.notes()[0].start;
        assert!(((s1 / 0.25).round() * 0.25 - s1).abs() < 1e-9, "snapped: {s1}");
        // with Shift it moves by exactly the drag
        let b = h.pos(s1 + 0.5, 60);
        h.drag(b, b + vec2(0.13 * 80.0, 0.0), egui::Modifiers::SHIFT);
        assert!((h.notes()[0].start - (s1 + 0.13)).abs() < 0.01, "free move: {}", h.notes()[0].start);
    }

    #[test]
    fn scale_snap() {
        use crate::dsp::notes::Scale;
        let mut h = Harness::new();
        h.d.project.key_scale = crate::daw::project::KeyScale { scale: Scale::Major, root: 0, snap: true, ..Default::default() };
        h.frame(vec![]);
        // a click on C# lands on C (C major, the lower one on a tie)
        let p = h.pos(0.1, 61);
        h.drag(p, p, Default::default());
        assert_eq!(h.notes()[0].key, 60);
        // drag it up to D#: lands on D
        let p = h.pos(0.3, 60);
        h.drag(p, h.pos(0.3, 63), Default::default());
        assert_eq!(h.notes()[0].key, 62);
        // Alt drags freely
        let p = h.pos(0.3, 62);
        h.drag(p, h.pos(0.3, 63), egui::Modifiers::ALT);
        assert_eq!(h.notes()[0].key, 63);
        // Up / Down step along the scale (keys() uses step); Fit to scale uses nearest
        let ks = h.d.project.key_scale;
        assert_eq!((ks.step(63, 1), ks.step(64, 1), ks.step(72, -1)), (64, 65, 71));
        assert_eq!((ks.nearest(66), ks.nearest(70)), (65, 69));
    }

    #[test]
    fn note_tool_preview_apply_cancel() {
        use crate::daw::notefn::NoteFn;
        let mut h = Harness::new();
        for k in [60u8, 64, 67] {
            h.d.selected_notes_mut().unwrap().push(Note { start: 1.0, len: 1.0, key: k, vel: 100, selected: false, slide: false, ..Default::default() });
        }
        let before = h.notes();
        let cid = h.d.selected_clip.unwrap();
        // open the arpeggiator: the clip shows the preview at once
        open_tool(&mut h.d, cid, NoteFn::Arpeggiate);
        h.frame(vec![]);
        assert_eq!(h.notes().len(), 4, "1/16 arpeggio over a beat");
        // change a setting: the preview follows
        h.d.pr.tool.as_mut().unwrap().params[0] = 1.0; // 1/8
        h.frame(vec![]);
        assert_eq!(h.notes().len(), 2);
        // cancel puts the chord back
        close_tool(&mut h.d, false);
        assert_eq!(h.notes(), before);
        // reopening remembers the settings; Apply keeps the result as one undo step
        open_tool(&mut h.d, cid, NoteFn::Arpeggiate);
        assert_eq!(h.d.pr.tool.as_ref().unwrap().params[0], 1.0);
        h.frame(vec![]);
        close_tool(&mut h.d, true);
        h.d.checkpoint();
        assert_eq!(h.notes().len(), 2);
        h.d.undo();
        assert_eq!(h.notes(), before);
    }

    #[test]
    fn meter_tool_on_several_clips() {
        let mut h = Harness::new();
        let cid = h.d.selected_clip.unwrap();
        let tid = h.d.project.clip(cid).unwrap().0.id;
        // two bars of quarter notes in this clip, and a second clip two bars later
        for i in 0..8 {
            h.d.selected_notes_mut().unwrap().push(Note { start: i as f64, len: 1.0, key: 60 + i as u8, vel: 100, ..Default::default() });
        }
        let other = h.d.add_midi_clip(tid, 8.0, 4.0).unwrap();
        if let Some(c) = h.d.project.clip_mut(other) {
            c.data = ClipData::Midi((0..4).map(|i| Note { start: i as f64, len: 1.0, key: 72, vel: 100, ..Default::default() }).collect());
        }
        h.d.select_clips(vec![cid, other]);
        h.d.selected_clip = Some(cid);
        let before = h.d.project.clone();
        // the tool starts from the clip's 4/4, going to 3/4; the preview shortens the clip
        open_tool(&mut h.d, cid, NoteFn::Meter);
        let t = h.d.pr.tool.as_ref().unwrap();
        assert_eq!((t.params[0], t.params[1], t.others.clone(), t.also), (2.0, 1.0, vec![other], true));
        h.frame(vec![]);
        assert_eq!(h.notes().len(), 6);
        assert_eq!(h.d.project.clip(cid).unwrap().1.len, 6.0);
        // cancel: notes and length come back
        close_tool(&mut h.d, false);
        assert_eq!(h.notes().len(), 8);
        assert_eq!(h.d.project.clip(cid).unwrap().1.len, 8.0);
        // apply with "Set the song's signature": both clips change and the second moves to bar 3 of 3/4
        open_tool(&mut h.d, cid, NoteFn::Meter);
        h.d.pr.tool.as_mut().unwrap().params[4] = 1.0;
        h.frame(vec![]);
        close_tool(&mut h.d, true);
        h.d.checkpoint();
        let (_, o) = h.d.project.clip(other).unwrap();
        assert_eq!((o.start, o.len), (6.0, 3.0));
        assert!(matches!(&o.data, ClipData::Midi(n) if n.len() == 3));
        assert_eq!(h.d.project.beats_per_bar, 3);
        // one undo step puts everything back
        h.d.undo();
        assert_eq!(h.d.project.beats_per_bar, before.beats_per_bar);
        assert_eq!(h.notes().len(), 8);
        assert_eq!(h.d.project.clip(other).unwrap().1.start, 8.0);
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
