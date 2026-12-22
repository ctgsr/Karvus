//! Piano roll for the selected MIDI clip.
//!
//! Mouse: click empty space to add a note (drag right while holding to set its length),
//! drag a note's body to move, its left / right edge to change start / length, Ctrl+drag a
//! note to duplicate, right-click / right-drag to erase, Ctrl+drag empty space to box-select.
//! Shift or Alt while dragging disables snapping. Keys: arrows move / transpose (Shift = octave / length),
//! Ctrl+C/X/V/D, Delete, Ctrl+A, Esc.

use crate::ui::HintExt as _;
use super::{snap_beat, snap_combo, snap_floor, track_color};
use crate::app::App;
use crate::daw::notefn::NoteFn;
use crate::daw::project::{ClipData, Note};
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

fn len_label(b: f64) -> String {
    let fr = [(4.0, "1 bar"), (2.0, "1/2"), (1.0, "1/4"), (0.5, "1/8"), (0.25, "1/16"), (0.125, "1/32"), (1.0 / 3.0, "1/8T"), (1.0 / 6.0, "1/16T")];
    fr.iter().find(|(v, _)| (v - b).abs() < 1e-6).map(|(_, l)| l.to_string()).unwrap_or_else(|| format!("{b:.3} beats"))
}

fn sort_notes(ns: &mut [Note]) {
    ns.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal).then(a.key.cmp(&b.key)));
}

const NOTES_TAG: &str = "karvus-notes:";

/// Notes as clipboard text (JSON after a tag).
fn notes_to_text(notes: &[Note]) -> String {
    let plain: Vec<Note> = notes.iter().map(|n| Note { selected: false, ..*n }).collect();
    format!("{NOTES_TAG}{}", serde_json::to_string(&plain).unwrap_or_default())
}

/// Notes from clipboard text written by `notes_to_text`.
fn text_to_notes(t: &str) -> Option<Vec<Note>> {
    let ns: Vec<Note> = serde_json::from_str(t.trim().strip_prefix(NOTES_TAG)?).ok()?;
    let ok = |n: &Note| n.start.is_finite() && n.len.is_finite() && n.len > 0.0 && n.key < 128;
    (!ns.is_empty() && ns.len() < 100_000 && ns.iter().all(ok)).then_some(ns)
}

/// Make the clip long enough for its notes (rounded up to a bar).
fn grow_clip(d: &mut DawState, cid: u64) {
    d.grow_clip(cid);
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

    // copy / cut / paste / duplicate. Notes also go on the system clipboard as text, so they
    // paste into another project or another Karvus.
    if has_sel && on(ui, Cmd::Copy) {
        d.pr.clipboard = d.selected_notes_mut().map(|n| n.iter().filter(|n| n.selected).copied().collect()).unwrap_or_default();
        d.pr.last_paste = None;
        ui.ctx().copy_text(notes_to_text(&d.pr.clipboard));
        d.status = Some(format!("Copied {} notes", d.pr.clipboard.len()));
    }
    if has_sel && on(ui, Cmd::Cut) {
        d.pr.clipboard = d.selected_notes_mut().map(|n| n.iter().filter(|n| n.selected).copied().collect()).unwrap_or_default();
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
        // where the pointer is, else at the playhead when it's inside the clip, else right
        // after the copied notes; pasting again at the same spot goes after the last paste
        let asked = if let Some(b) = d.pr.hover_beat {
            snap_floor(b.max(0.0), d.pr.snap)
        } else if ph >= 0.0 && ph < clip_len {
            snap_floor(ph, d.pr.snap)
        } else {
            snap_beat(last, step).max(last)
        };
        let at = match d.pr.last_paste {
            Some((a, next)) if (a - asked).abs() < 1e-9 => next,
            _ => asked,
        };
        let span = ((last - first) / step - 1e-9).ceil().max(1.0) * step;
        d.pr.last_paste = Some((asked, at + span));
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
    if has_sel && on(ui, Cmd::Duplicate) {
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
            let dk: i32 = if up { if shift { 12 } else { 1 } } else if down { if shift { -12 } else { -1 } } else { 0 };
            let min_start = ns.iter().filter(|n| n.selected).map(|n| n.start).fold(f64::MAX, f64::min);
            for n in ns.iter_mut().filter(|n| n.selected) {
                if dk != 0 {
                    n.key = if ks.snap && ks.active() && !shift { ks.step(n.key as i32, dk) } else { (n.key as i32 + dk).clamp(0, 127) } as u8;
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
            ui.label(RichText::new("No MIDI clip selected.").color(pal::text_dim()));
            ui.label(RichText::new("Double-click an empty spot on an instrument track to create one, or double-click a clip to edit it.").color(pal::text_dim()));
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
            if let Some(k) = d.pr.sounding.take() {
                d.live_note(track_id, k, false);
            }
            d.pr.key_release_at = None;
        } else {
            ui.ctx().request_repaint();
        }
    }

    if super::frozen_banner(d, ui, track_id) {
        ui.disable();
    }
    toolbar(d, ui, cid, track_col, clip_len - offset);
    // the tool panels scroll in a short dock, leaving the roll its room
    if d.pr.tool.is_some() || d.pr.notation.is_some() {
        let room = (ui.available_height() - 160.0).max(56.0);
        egui::ScrollArea::vertical().id_salt("pr_tool_panels").max_height(room).auto_shrink([false, true]).show(ui, |ui| {
            tool_panel(d, ui, cid);
            notation_panel(d, ui, cid);
        });
    }

    let full = ui.available_rect_before_wrap();
    // never shorter than the ruler and the velocity lane (that would draw them over the panels)
    let full = Rect::from_min_size(full.min, vec2(full.width(), full.height().max(RULER_H + VEL_H + 24.0)));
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
    // Shift / Alt: no snapping (Shift+click still adds to the selection)
    let free = alt || shift;
    let snap = if free { 0.0 } else { d.pr.snap };
    let mlen = min_len(snap);

    // ---------------------------------------------------------------- background
    let painter = ui.painter_at(grid);
    painter.rect_filled(grid, 0.0, pal::bg_deep());
    let veil = backdrop::draw(&painter, grid, backdrop::Place::PianoRoll);
    let theme = current();
    let kmin = key_of(grid.bottom()).max(0);
    let kmax = key_of(grid.top()).min(127);
    let hover_key = ui.input(|i| i.pointer.hover_pos()).filter(|p| grid.contains(*p)).map(|p| key_of(p.y));
    for k in kmin..=kmax {
        let y = y_of(k);
        let r = Rect::from_min_size(pos2(grid.left(), y), vec2(grid.width(), kh));
        let mut fill = if is_black(k) { pal::row_black() } else { pal::row_white() };
        let ks = d.project.key_scale;
        if ks.active() {
            // scale rows lit, others dark, the root tinted
            fill = if (k - ks.root as i32).rem_euclid(12) == 0 {
                pal::row_root()
            } else if ks.contains(k) {
                pal::row_scale()
            } else {
                pal::row_off()
            };
        }
        if hover_key == Some(k) {
            fill = pal::row_hover();
        }
        painter.rect_filled(r, 0.0, fill.gamma_multiply(veil));
        if k % 12 == 0 {
            painter.line_segment([pos2(grid.left(), r.bottom()), pos2(grid.right(), r.bottom())], Stroke::new(lw(1.0), pal::octave_line()));
        }
    }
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
        let round = theme.style.note_corner.min(rr.height() * 0.5);
        if n.slide {
            // a slide note: a wedge pointing to where it glides, on a dim body
            painter.rect_filled(rr, round, Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), 70));
            painter.add(egui::Shape::convex_polygon(vec![rr.left_top(), rr.right_center(), rr.left_bottom()], fill, Stroke::NONE));
            let outline = if n.selected { Stroke::new(lw(1.5), pal::note_selected()) } else { Stroke::new(lw(1.0), fill) };
            painter.rect_stroke(rr, round, outline, egui::StrokeKind::Inside);
            continue;
        }
        // outlined notes: the colour around a see-through body, and in the name
        let hollow = theme.style.note == NoteLook::Outline;
        painter.rect_filled(rr, round, if hollow { fill.gamma_multiply(0.25) } else { fill });
        if theme.style.note == NoteLook::Gloss {
            crate::ui::parts::gloss(&painter, rr, round);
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
            painter.text(r.left_center() + vec2(3.0 + name_w, 0.0), Align2::LEFT_CENTER, conv.midi_to_name(n.key as i32), fid((kh * 0.7).min(11.0)), if hollow { fill } else { pal::note_text() });
        }
    }
    let ph = d.position_beats() - clip_start;
    if ph >= 0.0 && ph <= clip_len {
        let x = x_of(ph);
        painter.line_segment([pos2(x, grid.top()), pos2(x, grid.bottom())], Stroke::new(lw(1.5), pal::playhead()));
    }

    // ---------------------------------------------------------------- grid interaction
    let resp = ui.interact(grid, ui.scope_id().with("pr_grid"), Sense::click_and_drag());
    // where Ctrl+V pastes
    d.pr.hover_beat = resp.hover_pos().map(|p| beat_of(p.x));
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
                        painter.rect_stroke(r.shrink2(vec2(0.0, 0.5)), cr(2.0), Stroke::new(lw(1.0), track_col.gamma_multiply(0.7)), egui::StrokeKind::Inside);
                        painter.text(r.left_center() + vec2(3.0, 0.0), Align2::LEFT_CENTER, conv.midi_to_name(k), fid((kh * 0.7).min(11.0)), track_col.gamma_multiply(0.8));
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
                    if !n0.slide {
                        d.pr.syl = n0.syl;
                        d.pr.sub = n0.sub;
                    }
                    if zone == 0 && !n0.slide {
                        d.live_note(track_id, n0.key, true);
                        d.pr.sounding = Some(n0.key);
                    }
                }
                None if ctrl => d.pr.box_sel = Some((p, p)),
                None => {
                    let k = key_of(p.y);
                    let k = if (0..128).contains(&k) { d.project.key_scale.snap_key(k) } else { k };
                    let start = snap_floor(beat_of(p.x), snap).max(0.0);
                    if (0..128).contains(&k) && start < clip_len {
                        d.push_undo();
                        let n = Note { start, len: d.pr.last_len, key: k as u8, vel: d.pr.last_vel, selected: true, slide: d.pr.slide, syl: if d.pr.slide { 0 } else { d.pr.syl }, sub: if d.pr.slide { 0 } else { d.pr.sub }, ..Default::default() };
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
                let ks = d.project.key_scale;
                if let Some(ns) = d.selected_notes_mut() {
                    match drag.kind {
                        NoteDragKind::Move => {
                            let delta = (snap_beat(anchor.start + db, snap) - anchor.start).max(-min_start);
                            let kmin = drag.orig.iter().map(|(_, o)| o.key as f64).fold(127.0, f64::min);
                            let kmax = drag.orig.iter().map(|(_, o)| o.key as f64).fold(0.0, f64::max);
                            let mut dk = dk.clamp(-kmin, 127.0 - kmax);
                            if !free {
                                let target = ks.snap_key(anchor.key as i32 + dk as i32);
                                dk = (target - anchor.key as i32) as f64;
                                dk = dk.clamp(-kmin, 127.0 - kmax);
                            }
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
    ui.horizontal_wrapped(|ui| {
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
        ui.separator();
        // selected notes: length & velocity
        let sel: Vec<Note> = match d.project.clip(cid).map(|(_, c)| &c.data) {
            Some(ClipData::Midi(n)) => n.iter().filter(|n| n.selected).copied().collect(),
            _ => Vec::new(),
        };
        if let Some(first) = sel.first() {
            ui.label(RichText::new(format!("{} selected", sel.len())).color(pal::accent()));
            let mut len = first.len;
            let lr = ui.add(egui::DragValue::new(&mut len).range(0.015625..=256.0).speed(0.02).custom_formatter(|v, _| len_label(v))).hint("Length of the selected notes");
            let mut vel = first.vel as i32;
            let vr = ui.add(egui::DragValue::new(&mut vel).range(1..=127).prefix("vel ")).hint("Velocity of the selected notes");
            let mut slide = sel.iter().all(|n| n.slide);
            if ui.checkbox(&mut slide, "slide").hint("Make the selected notes slide notes (they glide the notes they overlap)").changed() {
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
            ui.label(RichText::new("no selection").color(pal::text_dim()));
        }
        ui.separator();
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
            for f in NoteFn::ALL {
                if f == NoteFn::Meter {
                    ui.separator();
                    ui.label(RichText::new("Transform").small().color(pal::text_dim()));
                }
                if ui.button(f.name()).hint(f.help()).clicked() {
                    open_tool(d, cid, f);
                    ui.close();
                }
            }
        })
        .response
        .hint(format!("Strum, flam, arpeggiate, chop, humanize, velocity ramps, time signature, swing, half time, scale changes… on {target} notes, previewed as you change them"));
        if ui.selectable_label(d.pr.notation.is_some(), "Type…").hint("Quick notation: type syllables (1 2* 3' _) or chords (C Am7 G/B) and place them").clicked() {
            if d.pr.notation.is_some() {
                d.pr.notation = None;
            } else {
                open_notation(d, cid);
            }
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

/// Key / scale pickers, snap toggle, and "Fit to scale".
fn scale_controls(d: &mut DawState, ui: &mut Ui, cid: u64) {
    use crate::dsp::notes::{Scale, NOTE_NAMES};
    let ks = &mut d.project.key_scale;
    let mut changed = false;
    egui::ComboBox::from_id_salt(ui.scope_id().with("pr_root"))
        .width(44.0)
        .selected_text(NOTE_NAMES[ks.root as usize % 12])
        .show_ui(ui, |ui| {
            for (i, n) in NOTE_NAMES.iter().enumerate() {
                changed |= ui.selectable_value(&mut ks.root, i as u8, *n).changed();
            }
        })
        .response
        .hint("Key of the song");
    egui::ComboBox::from_id_salt(ui.scope_id().with("pr_scale"))
        .width(118.0)
        .selected_text(if ks.active() { ks.scale.label() } else { "No scale" })
        .show_ui(ui, |ui| {
            for sc in Scale::ALL {
                changed |= ui.selectable_value(&mut ks.scale, sc, if sc == Scale::Chromatic { "No scale" } else { sc.label() }).changed();
            }
        })
        .response
        .hint("Scale: its rows are lit in the piano roll");
    if ks.active() {
        changed |= ui.toggle_value(&mut ks.snap, "On scale").hint("New and moved notes land on the scale; Up/Down step along it (Shift or Alt while dragging: free)").changed();
        if ui.button("Fit to scale").hint("Move notes that are off the scale to the nearest scale note (the selected ones, or all)").clicked() {
            d.push_undo();
            let ks = d.project.key_scale;
            if let Some(clip) = d.project.clip_mut(cid) {
                if let ClipData::Midi(ns) = &mut clip.data {
                    let any = ns.iter().any(|n| n.selected);
                    for n in ns.iter_mut().filter(|n| !any || n.selected) {
                        n.key = ks.nearest(n.key as i32) as u8;
                    }
                }
            }
            d.snap_dirty = true;
        }
    }
    let _ = changed;
}

/// Beats per second where the clip starts (for note tools set in ms).
fn clip_bps(d: &DawState, cid: u64) -> f64 {
    let start = d.project.clip(cid).map(|(_, c)| c.start).unwrap_or(0.0);
    d.project.tempo().bpm(start) / 60.0
}

/// Open a note tool on the clip (closing one already open, keeping its result). The other
/// selected MIDI clips can take the result too (Apply).
pub fn open_tool(d: &mut DawState, cid: u64, f: NoteFn) {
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
        p
    });
    let others: Vec<u64> = d.selected_clips().into_iter().filter(|&o| o != cid && d.project.clip(o).map(|(_, c)| c.is_midi()).unwrap_or(false)).collect();
    let also = !others.is_empty();
    d.pr.tool = Some(crate::daw::NoteTool { f, params, clip: cid, original: notes, preview: true, shown: None, len, others, also });
}

/// Close the note tool: keep what it did (`keep`) or put the notes back.
fn close_tool(d: &mut DawState, keep: bool) {
    let Some(t) = d.pr.tool.take() else { return };
    d.pr.tool_params.insert(t.f.name(), t.params.clone());
    let grid = d.pr.snap;
    let bps = clip_bps(d, t.clip);
    if !keep {
        if let Some(clip) = d.project.clip_mut(t.clip) {
            clip.data = ClipData::Midi(t.original);
            clip.len = t.len;
        }
        d.snap_dirty = true;
        return;
    }
    let all = !t.original.iter().any(|n| n.selected);
    let notes = crate::daw::notefn::apply(t.f, &t.params, &t.original, grid, bps);
    if let Some(clip) = d.project.clip_mut(t.clip) {
        clip.data = ClipData::Midi(notes);
        clip.len = crate::daw::notefn::new_len(t.f, &t.params, t.len, all).unwrap_or(t.len);
    }
    grow_clip(d, t.clip);
    if t.also && !t.others.is_empty() {
        d.transform_clips(t.f, &t.params, t.clip, &t.others, grid);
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
    let (notes, len): (Vec<Note>, f64) = if nt.chords {
        let (ch, len) = notation::parse_chords(&nt.text, 60 + 12 * nt.octave).map_err(|e| e.join("; "))?;
        (ch.iter().flat_map(|(keys, s, l)| keys.iter().map(move |k| Note { start: nt.at + s, len: *l, key: *k as u8, vel, selected: true, ..Default::default() })).collect(), len)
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
            for (j, pd) in t.f.params().iter().enumerate() {
                // one fixed cell per setting, so the row wraps between settings, never inside one
                ui.allocate_ui_with_layout(vec2(330.0, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_width(330.0);
                    crate::ui::widgets::param(ui, ("note_tool", t.f.name(), j), pd, &mut t.params[j]);
                });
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
    let bps = clip_bps(d, cid);
    let Some(t) = &mut d.pr.tool else { return };
    if t.shown.as_ref() != Some(&state) {
        let notes = if t.preview { crate::daw::notefn::apply(t.f, &t.params, &t.original, d.pr.snap, bps) } else { t.original.clone() };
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
    for k in kmin..=kmax {
        let y = y_of(k);
        let r = Rect::from_min_size(pos2(keys.left(), y), vec2(KEYS_W - 2.0, kh));
        let black = is_black(k);
        let sounding = d.pr.sounding == Some(k as u8);
        let fill = if sounding { pal::key_down() } else if black { pal::key_black() } else { pal::key_white() };
        let rr = if black { Rect::from_min_size(r.min, vec2(KEYS_W * 0.62, kh)) } else { r };
        kp.rect_filled(rr.shrink2(vec2(0.0, 0.5)), cr(1.0), fill);
        let ks = d.project.key_scale;
        if ks.active() && ks.contains(k) {
            let col = if (k - ks.root as i32).rem_euclid(12) == 0 { pal::accent() } else { pal::accent().gamma_multiply(0.45) };
            kp.rect_filled(Rect::from_min_size(pos2(r.right() - 3.0, r.top() + 1.0), vec2(3.0, (kh - 2.0).max(1.0))), 0.0, col);
        }
        if k % 12 == 0 || kh >= 13.0 && !black {
            kp.text(pos2(r.right() - 3.0, r.center().y), Align2::RIGHT_CENTER, conv.midi_to_name(k), fid(9.0), if k % 12 == 0 { pal::key_text() } else { pal::key_text().gamma_multiply(0.7) });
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
    vp.rect_filled(vel, 0.0, pal::bg());
    vp.line_segment([vel.left_top(), vel.right_top()], Stroke::new(lw(1.0), pal::octave_line()));
    ui.painter().text(pos2(full.left() + 4.0, vel.center().y), Align2::LEFT_CENTER, "VEL", fid(10.0), pal::text_dim());
    for n in notes {
        let x = x_of(n.start);
        if x < vel.left() || x > vel.right() {
            continue;
        }
        let h = (n.vel as f32 / 127.0) * (vel.height() - 6.0);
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
    vr.hint("Drag over the bars to set velocities");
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
                note_keys(d, ui);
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

    /// Notes paste where the pointer is, again right after, and from clipboard text.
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
        // the pointer at beat 4.1: pasted from beat 4 (the 1/4 grid)
        let p = h.pos(4.1, 70);
        h.frame(vec![Event::PointerMoved(p)]);
        h.frame(vec![Event::Paste(text.clone())]);
        let starts = |h: &mut Harness| { let mut v: Vec<f64> = h.notes().iter().map(|n| n.start).collect(); v.sort_by(f64::total_cmp); v };
        assert_eq!(starts(&mut h), vec![0.0, 0.5, 4.0, 4.5]);
        // again at the same spot: right after (the copied notes span 1.5 beats)
        h.frame(vec![Event::Paste(text)]);
        assert_eq!(starts(&mut h), vec![0.0, 0.5, 4.0, 4.5, 5.5, 6.0]);
        // notes copied somewhere else (another project or Karvus) arrive as text
        let other = notes_to_text(&[Note { start: 2.0, len: 0.5, key: 72, vel: 90, selected: false, slide: false, ..Default::default() }]);
        let p = h.pos(1.0, 70);
        h.frame(vec![Event::PointerMoved(p)]);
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
        h.d.project.key_scale = crate::daw::project::KeyScale { scale: Scale::Major, root: 0, snap: true };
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
