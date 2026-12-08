//! Arrangement: track headers, ruler, clips (drag / resize / duplicate), loop, playhead.

use super::{snap_beat, snap_floor, track_color};
use crate::app::App;
use crate::daw::project::{ClipData, TrackKind};
use crate::daw::{ClipDrag, ClipDragKind};
use crate::ui::theme::*;
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Ui};
use std::path::PathBuf;

const HEADER_W: f32 = 210.0;
const RULER_H: f32 = 26.0;
const EDGE: f32 = 9.0;

pub fn view(app: &mut App, ui: &mut Ui) {
    let full = ui.available_rect_before_wrap();
    let lane_x0 = full.left() + HEADER_W;
    let ruler = Rect::from_min_max(pos2(lane_x0, full.top()), pos2(full.right(), full.top() + RULER_H));
    let lanes = Rect::from_min_max(pos2(lane_x0, full.top() + RULER_H), full.max);
    let headers = Rect::from_min_max(pos2(full.left(), full.top() + RULER_H), pos2(lane_x0, full.bottom()));

    // ---------------------------------------------------------------- scroll / zoom
    let hover = ui.rect_contains_pointer(Rect::from_min_max(pos2(full.left(), full.top()), full.max));
    if hover {
        // Ctrl+wheel (and trackpad pinch) arrives as a zoom factor, not as scrolling
        let (scroll, zoom, shift, pointer) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift, i.pointer.hover_pos()));
        let d = &mut app.daw;
        if zoom != 1.0 {
            let px = pointer.map(|p| p.x).unwrap_or(lane_x0);
            zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, zoom, px - lane_x0, 2.0, 600.0);
        } else if shift || scroll.x.abs() > scroll.y.abs() {
            let dx = if shift { scroll.y + scroll.x } else { scroll.x };
            d.view_beat = (d.view_beat - (dx / d.px_per_beat) as f64).max(0.0);
        } else if scroll.y != 0.0 {
            d.scroll_y = (d.scroll_y - scroll.y).max(0.0);
        }
    }

    let d = &mut app.daw;
    let ppb = d.px_per_beat;
    let view_beat = d.view_beat;
    let x_of = move |b: f64| lane_x0 + ((b - view_beat) as f32) * ppb;
    let beat_of = move |x: f32| view_beat + ((x - lane_x0) / ppb) as f64;
    let bpb = d.project.beats_per_bar.max(1) as f64;

    // follow playhead
    let pos_beats = d.position_beats();
    if d.follow && d.engine.shared.is_playing() {
        let px = x_of(pos_beats);
        if px > full.right() - 40.0 || px < lane_x0 {
            d.view_beat = (pos_beats - 2.0).max(0.0);
        }
    }

    let painter = ui.painter_at(full);
    painter.rect_filled(full, 0.0, BG_DEEP);

    // ---------------------------------------------------------------- track rows
    let mut rows: Vec<(u64, Rect)> = Vec::new();
    let mut y = lanes.top() - d.scroll_y;
    for t in &d.project.tracks {
        let r = Rect::from_min_size(pos2(lane_x0, y), vec2(lanes.width(), t.height));
        rows.push((t.id, r));
        y += t.height;
    }
    let content_bottom = y;
    let max_scroll = (content_bottom + d.scroll_y - lanes.top() - lanes.height() * 0.5).max(0.0);
    if d.scroll_y > max_scroll {
        d.scroll_y = max_scroll;
    }

    // grid
    let lane_painter = ui.painter_at(lanes);
    for (i, (_, r)) in rows.iter().enumerate() {
        let fill = if i % 2 == 0 { Color32::from_rgb(22, 23, 30) } else { Color32::from_rgb(26, 27, 35) };
        lane_painter.rect_filled(*r, 0.0, fill);
    }
    let first = view_beat.floor() as i64;
    let last = beat_of(full.right()).ceil() as i64;
    let beat_step = if ppb < 6.0 { bpb as i64 * 4 } else if ppb < 12.0 { bpb as i64 } else { 1 };
    for b in first..=last {
        if b % beat_step != 0 {
            continue;
        }
        let x = x_of(b as f64);
        let bar = b as f64 % bpb == 0.0;
        let col = if bar { Color32::from_rgb(52, 54, 68) } else { Color32::from_rgb(34, 35, 45) };
        lane_painter.line_segment([pos2(x, lanes.top()), pos2(x, lanes.bottom())], Stroke::new(1.0, col));
    }
    if let Some((_, r)) = rows.last() {
        lane_painter.line_segment([pos2(lanes.left(), r.bottom()), pos2(lanes.right(), r.bottom())], Stroke::new(1.0, Color32::from_rgb(52, 54, 68)));
    }
    // loop shading
    if d.project.loop_on {
        let a = x_of(d.project.loop_start);
        let b = x_of(d.project.loop_end);
        lane_painter.rect_filled(Rect::from_x_y_ranges(a..=b, lanes.y_range()), 0.0, Color32::from_rgba_unmultiplied(255, 79, 154, 10));
    }

    // ---------------------------------------------------------------- clips
    let sel_clip = d.selected_clip;
    let spb_secs = 60.0 / d.project.bpm;
    for (ti, t) in d.project.tracks.iter().enumerate() {
        let row = rows[ti].1;
        if row.bottom() < lanes.top() || row.top() > lanes.bottom() {
            continue;
        }
        let col = track_color(t.color);
        for c in &t.clips {
            let r = Rect::from_min_max(pos2(x_of(c.start), row.top() + 2.0), pos2(x_of(c.end()), row.bottom() - 2.0));
            if r.right() < lanes.left() || r.left() > lanes.right() {
                continue;
            }
            let selected = sel_clip == Some(c.id);
            let alpha = if c.muted { 60 } else { 200 };
            let body = Color32::from_rgba_unmultiplied(col.r() / 3, col.g() / 3, col.b() / 3, alpha + 40);
            lane_painter.rect_filled(r, 4.0, body);
            let head = Rect::from_min_size(r.min, vec2(r.width(), 14.0f32.min(r.height())));
            lane_painter.rect_filled(head, 4.0, Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), if c.muted { 70 } else { 150 }));
            lane_painter.rect_stroke(r, 4.0, Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { Color32::WHITE } else { col }), egui::StrokeKind::Inside);
            let text_x = r.left().max(lanes.left()) + 4.0;
            lane_painter.text(pos2(text_x, r.top() + 1.0), Align2::LEFT_TOP, &c.name, FontId::proportional(11.0), Color32::BLACK);
            let inner = Rect::from_min_max(pos2(r.left(), r.top() + 15.0), pos2(r.right(), r.bottom() - 2.0));
            match &c.data {
                ClipData::Midi(notes) => {
                    if !notes.is_empty() && inner.height() > 4.0 {
                        let lo = notes.iter().map(|n| n.key).min().unwrap_or(60) as f32;
                        let hi = notes.iter().map(|n| n.key).max().unwrap_or(60) as f32;
                        let span = (hi - lo).max(8.0);
                        let kh = (inner.height() / (span + 1.0)).clamp(1.5, 5.0);
                        for n in notes {
                            if n.start >= c.len {
                                continue;
                            }
                            let x0 = x_of(c.start + n.start);
                            let x1 = x_of(c.start + (n.start + n.len).min(c.len));
                            let yy = inner.bottom() - ((n.key as f32 - lo) / span) * (inner.height() - kh) - kh;
                            lane_painter.rect_filled(Rect::from_min_size(pos2(x0, yy), vec2((x1 - x0).max(1.5), kh)), 1.0, col);
                        }
                    }
                }
                ClipData::Audio(a) => {
                    // mini waveform
                    let buf = &a.buf;
                    if !buf.is_empty() && inner.height() > 4.0 {
                        let ch = &buf.channels[0];
                        let mid = inner.center().y;
                        let h = inner.height() * 0.5;
                        let x_start = inner.left().max(lanes.left());
                        let x_end = inner.right().min(lanes.right());
                        let mut x = x_start;
                        let sps = buf.sample_rate as f64 * spb_secs / ppb as f64; // samples per pixel
                        while x < x_end {
                            let beat_in = beat_of(x) - c.start;
                            let s0 = a.offset as f64 + beat_in * spb_secs * buf.sample_rate as f64;
                            let s1 = s0 + sps;
                            let (i0, i1) = (s0.max(0.0) as usize, (s1.max(0.0) as usize).min(ch.len()));
                            if i0 >= ch.len() {
                                break;
                            }
                            let stride = ((i1 - i0) / 48).max(1);
                            let mut m = 0.0f32;
                            let mut i = i0;
                            while i < i1.max(i0 + 1).min(ch.len()) {
                                m = m.max(ch[i].abs());
                                i += stride;
                            }
                            let v = (m * a.gain).min(1.0) * h;
                            lane_painter.line_segment([pos2(x, mid - v), pos2(x, mid + v)], Stroke::new(1.0, col));
                            x += 1.0;
                        }
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- lane interaction
    let resp = ui.interact(lanes, ui.scope_id().with("lanes"), Sense::click_and_drag());
    let pointer = resp.interact_pointer_pos().or_else(|| resp.hover_pos());
    let row_at = |y: f32| rows.iter().find(|(_, r)| y >= r.top() && y < r.bottom()).map(|(id, _)| *id);
    let clip_at = |d: &crate::daw::DawState, p: egui::Pos2| -> Option<(u64, u64, ClipDragKind)> {
        let tid = row_at(p.y)?;
        let t = d.project.track(tid)?;
        for c in t.clips.iter().rev() {
            let x0 = x_of(c.start);
            let x1 = x_of(c.end());
            if p.x >= x0 && p.x <= x1 {
                let kind = if p.x > x1 - EDGE && x1 - x0 > EDGE * 2.5 {
                    ClipDragKind::ResizeRight
                } else if p.x < x0 + EDGE && x1 - x0 > EDGE * 2.5 {
                    ClipDragKind::ResizeLeft
                } else {
                    ClipDragKind::Move
                };
                return Some((tid, c.id, kind));
            }
        }
        None
    };
    if let Some(p) = resp.hover_pos() {
        if d.clip_drag.is_none() {
            match clip_at(d, p) {
                Some((_, _, ClipDragKind::ResizeLeft | ClipDragKind::ResizeRight)) => ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal),
                Some(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::Grab),
                None => {}
            }
        }
    }

    if resp.drag_started_by(egui::PointerButton::Primary) || resp.clicked() || resp.double_clicked() || resp.secondary_clicked() {
        // a drag only starts after the pointer moved a few pixels: hit-test where it was pressed
        let p0 = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()) } else { resp.interact_pointer_pos() };
        if let Some(p) = p0 {
            match clip_at(d, p) {
                Some((tid, cid, kind)) => {
                    d.selected_clip = Some(cid);
                    d.selected_track = Some(tid);
                    if resp.drag_started_by(egui::PointerButton::Primary) {
                        if let Some((_, c)) = d.project.clip(cid) {
                            d.clip_drag = Some(ClipDrag { kind, clip: cid, grab_beat: beat_of(p.x), orig: c.clone(), moved: false });
                        }
                    }
                    if resp.double_clicked() {
                        let is_midi = d.project.clip(cid).map(|(_, c)| c.is_midi()).unwrap_or(false);
                        if is_midi {
                            d.show(crate::daw::Win::PianoRoll);
                            focus_piano_roll(d, cid);
                        } else {
                            open_clip_in_editor(app, cid);
                            return;
                        }
                    }
                    if resp.secondary_clicked() {
                        d.ctx_clip = Some(cid);
                    }
                }
                None => {
                    let tid = row_at(p.y);
                    if tid.is_some() {
                        d.selected_track = tid;
                    }
                    d.selected_clip = None;
                    d.ctx_clip = None;
                    if resp.double_clicked() {
                        if let Some(tid) = tid {
                            let is_inst = d.project.track(tid).map(|t| t.kind == TrackKind::Instrument).unwrap_or(false);
                            if is_inst {
                                let start = snap_floor(beat_of(p.x), bpb);
                                if let Some(cid) = d.add_midi_clip(tid, start, bpb) {
                                    d.show(crate::daw::Win::PianoRoll);
                                    focus_piano_roll(d, cid);
                                }
                            }
                        }
                    } else if resp.clicked() && !resp.secondary_clicked() {
                        // click on empty lane: move playhead there when stopped
                        if !d.engine.shared.is_playing() {
                            let b = snap_beat(beat_of(p.x), d.snap).max(0.0);
                            d.seek_beat(b);
                        }
                    }
                }
            }
        }
    }

    if let (Some(drag), Some(p)) = (d.clip_drag.clone(), pointer) {
        if resp.dragged_by(egui::PointerButton::Primary) {
            let delta = beat_of(p.x) - drag.grab_beat;
            if !drag.moved && (resp.drag_delta().length() > 0.0 || delta.abs() > 0.0) {
                d.push_undo();
                if let Some(cd) = d.clip_drag.as_mut() {
                    cd.moved = true;
                }
            }
            let snap = d.snap;
            let bpm = d.project.bpm;
            let o = &drag.orig;
            let min_len = if snap > 0.0 { snap } else { 0.0625 };
            // move between tracks of the same kind
            let mut target_track = None;
            if drag.kind == ClipDragKind::Move {
                if let Some(tid) = row_at(p.y) {
                    let cur = d.project.tracks.iter().find(|t| t.clips.iter().any(|c| c.id == drag.clip)).map(|t| t.id);
                    let ok = d.project.track(tid).map(|t| (t.kind == TrackKind::Instrument) == o.is_midi()).unwrap_or(false);
                    if ok && cur != Some(tid) {
                        target_track = Some(tid);
                    }
                }
            }
            if let Some(tid) = target_track {
                if let Some((t, i)) = d.project.find_clip_mut(drag.clip) {
                    let c = t.clips.remove(i);
                    if let Some(nt) = d.project.track_mut(tid) {
                        nt.clips.push(c);
                    }
                    d.selected_track = Some(tid);
                }
            }
            if let Some((t, i)) = d.project.find_clip_mut(drag.clip) {
                let c = &mut t.clips[i];
                match drag.kind {
                    ClipDragKind::Move => {
                        c.start = snap_beat(o.start + delta, snap).max(0.0);
                    }
                    ClipDragKind::ResizeRight => {
                        let end = snap_beat(o.end() + delta, snap);
                        c.len = (end - c.start).max(min_len);
                    }
                    ClipDragKind::ResizeLeft => {
                        let mut ns = snap_beat(o.start + delta, snap).max(0.0);
                        ns = ns.min(o.end() - min_len);
                        let mut db = ns - o.start;
                        match (&o.data, &mut c.data) {
                            (ClipData::Audio(oa), ClipData::Audio(ca)) => {
                                let samples_per_beat = oa.buf.sample_rate as f64 * 60.0 / bpm;
                                let off = oa.offset as f64 + db * samples_per_beat;
                                if off < 0.0 {
                                    db -= off / samples_per_beat;
                                    ns = o.start + db;
                                }
                                ca.offset = (oa.offset as f64 + db * samples_per_beat).max(0.0) as usize;
                            }
                            (ClipData::Midi(on), ClipData::Midi(cn)) => {
                                for (a, b) in on.iter().zip(cn.iter_mut()) {
                                    b.start = a.start - db;
                                }
                            }
                            _ => {}
                        }
                        c.start = ns;
                        c.len = o.len - db;
                    }
                }
            }
            d.snap_dirty = true;
        }
    }
    if resp.drag_stopped() {
        d.clip_drag = None;
        // drop clip notes that fell before a left-trim
        d.snap_dirty = true;
    }

    // context menu for clips / lanes
    resp.context_menu(|ui| {
        let d = &mut app.daw;
        if let Some(cid) = d.ctx_clip {
            let is_midi = d.project.clip(cid).map(|(_, c)| c.is_midi()).unwrap_or(false);
            if is_midi && ui.button("Edit in piano roll").clicked() {
                d.show(crate::daw::Win::PianoRoll);
                focus_piano_roll(d, cid);
                ui.close();
            }
            if !is_midi && ui.button("Open in sample editor").clicked() {
                ui.close();
                open_clip_in_editor(app, cid);
                return;
            }
            let d = &mut app.daw;
            if ui.button("Duplicate  (Ctrl+D)").on_hover_text(if is_midi { "The copy stays linked to the same pattern" } else { "" }).clicked() {
                d.duplicate_clip(cid);
                ui.close();
            }
            if ui.button("Copy  (Ctrl+C)").clicked() {
                d.selected_clip = Some(cid);
                d.copy_clip();
                ui.close();
            }
            if is_midi {
                let copies = d.project.clip(cid).map(|(_, c)| c.pattern).map(|p| d.project.tracks.iter().flat_map(|t| t.clips.iter()).filter(|c| c.pattern == p).count()).unwrap_or(0);
                if copies > 1 && ui.button(format!("Make unique (unlink from {} copies)", copies - 1)).clicked() {
                    d.push_undo();
                    d.make_unique(cid);
                    ui.close();
                }
            }
            if ui.button("Mute / unmute").clicked() {
                d.push_undo();
                if let Some((t, i)) = d.project.find_clip_mut(cid) {
                    t.clips[i].muted = !t.clips[i].muted;
                }
                d.snap_dirty = true;
                ui.close();
            }
            if !is_midi {
                if ui.button("Fit clip to sample length").clicked() {
                    d.push_undo();
                    let bpm = d.project.bpm;
                    if let Some((t, i)) = d.project.find_clip_mut(cid) {
                        if let ClipData::Audio(a) = &t.clips[i].data {
                            let secs = (a.buf.len().saturating_sub(a.offset)) as f64 / a.buf.sample_rate as f64;
                            t.clips[i].len = secs * bpm / 60.0;
                        }
                    }
                    d.snap_dirty = true;
                    ui.close();
                }
                if ui.button("Load into a new sampler track").clicked() {
                    if let Some((_, c)) = d.project.clip(cid) {
                        if let ClipData::Audio(a) = &c.data {
                            let (buf, name, video) = (a.buf.clone(), c.name.clone(), a.video.clone());
                            let tid = d.add_track(TrackKind::Instrument);
                            if let Some(sid) = d.load_sample_into(tid, None, buf, &name, video.clone(), None) {
                                d.set_slot_video(tid, sid, video);
                            }
                            d.show(crate::daw::Win::Instrument);
                        }
                    }
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("Delete  (Del)").clicked() {
                d.delete_clip(cid);
                ui.close();
            }
        } else {
            if ui.button("Add instrument track").clicked() {
                d.add_track(TrackKind::Instrument);
                ui.close();
            }
            if ui.button("Add audio track").clicked() {
                d.add_track(TrackKind::Audio);
                ui.close();
            }
        }
    });

    // ---------------------------------------------------------------- drops (browser drag & OS files)
    let d = &mut app.daw;
    let mut dropped: Vec<(PathBuf, egui::Pos2)> = Vec::new();
    if let Some(path) = resp.dnd_release_payload::<PathBuf>() {
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
            dropped.push(((*path).clone(), p));
        }
    }
    if let Some(p) = resp.dnd_hover_payload::<PathBuf>().and(ui.input(|i| i.pointer.hover_pos())) {
        lane_painter.line_segment([pos2(p.x, lanes.top()), pos2(p.x, lanes.bottom())], Stroke::new(1.0, ACCENT));
    }
    let os_files: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
    if !os_files.is_empty() {
        let p = ui.input(|i| i.pointer.hover_pos()).unwrap_or(lanes.center());
        if full.contains(p) {
            for f in os_files {
                dropped.push((f, p));
            }
        }
    }
    let _ = d;
    // a pattern dragged from the Patterns window
    if let Some(pd) = resp.dnd_release_payload::<crate::daw::PatternDrag>() {
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
            let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
            app.daw.insert_pattern(pd.0, row_at(p.y), beat);
        }
    }
    for (path, p) in dropped {
        if super::is_project(&path) {
            super::replace_project(app, crate::app::Pending::Open(path));
            continue;
        }
        if !super::is_audio(&path) {
            continue;
        }
        let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
        let tid = row_at(p.y);
        let is_inst = tid.and_then(|t| app.daw.project.track(t)).map(|t| t.kind == TrackKind::Instrument).unwrap_or(false);
        if is_inst && p.x < lanes.left() + 0.0 {
            continue;
        }
        if is_inst {
            // dropping on an instrument track loads the sampler
            let tid = tid.unwrap();
            if let Ok((buf, meta)) = crate::audio::load_file(&path) {
                let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let root = meta.root_note.map(|n| (n, meta.fine_cents));
                app.daw.load_sample_into(tid, None, std::sync::Arc::new(buf), &name, Some(path.clone()), root);
                app.daw.selected_track = Some(tid);
                app.daw.show(crate::daw::Win::Instrument);
            }
        } else {
            super::import_audio(app, &path, tid, beat);
        }
    }

    let d = &mut app.daw;
    // ---------------------------------------------------------------- ruler
    let rp = ui.painter_at(ruler);
    rp.rect_filled(ruler, 0.0, BG);
    let label_every = if ppb * bpb as f32 > 50.0 { 1 } else if ppb * bpb as f32 > 18.0 { 4 } else { 16 };
    for b in first..=last {
        let x = x_of(b as f64);
        if b as f64 % bpb == 0.0 {
            let bar = (b as f64 / bpb) as i64;
            rp.line_segment([pos2(x, ruler.top() + 12.0), pos2(x, ruler.bottom())], Stroke::new(1.0, TEXT_DIM));
            if bar % label_every == 0 {
                rp.text(pos2(x + 3.0, ruler.top() + 2.0), Align2::LEFT_TOP, format!("{}", bar + 1), FontId::monospace(11.0), TEXT_DIM);
            }
        } else if ppb > 10.0 {
            rp.line_segment([pos2(x, ruler.bottom() - 5.0), pos2(x, ruler.bottom())], Stroke::new(1.0, Color32::from_rgb(70, 72, 90)));
        }
    }
    if d.project.loop_on || d.loop_drag.is_some() {
        let a = x_of(d.project.loop_start);
        let b = x_of(d.project.loop_end);
        let col = if d.project.loop_on { ACCENT } else { TEXT_DIM };
        rp.rect_filled(Rect::from_x_y_ranges(a..=b, ruler.bottom() - 6.0..=ruler.bottom()), 1.0, col);
    }
    // video scene cues: a flag with the scene's name
    for c in &d.project.video.cues {
        let x = x_of(c.beat);
        if x < lane_x0 - 2.0 || x > ruler.right() {
            continue;
        }
        let name = d.project.video.scene(c.scene).map(|s| s.name.as_str()).unwrap_or("?");
        rp.line_segment([pos2(x, ruler.top()), pos2(x, ruler.bottom())], Stroke::new(1.5, TARGET));
        let g = rp.layout_no_wrap(name.to_string(), FontId::proportional(10.0), Color32::BLACK);
        let r = Rect::from_min_size(pos2(x, ruler.top() + 1.0), g.size() + vec2(6.0, 1.0));
        rp.rect_filled(r, 2.0, TARGET);
        rp.galley(r.min + vec2(3.0, 0.0), g, Color32::BLACK);
    }
    let rr = ui.interact(ruler, ui.scope_id().with("ruler"), Sense::click_and_drag());
    if let Some(p) = rr.interact_pointer_pos() {
        let ctrl = ui.input(|i| i.modifiers.command);
        let b = snap_beat(beat_of(p.x), if d.snap > 0.0 { d.snap } else { 1.0 }).max(0.0);
        if rr.drag_started() && (ctrl || rr.dragged_by(egui::PointerButton::Secondary)) {
            d.loop_drag = Some(b);
        }
        if let Some(a) = d.loop_drag {
            if rr.dragged() {
                d.project.loop_start = a.min(b);
                d.project.loop_end = a.max(b).max(a.min(b) + 0.25);
                d.project.loop_on = true;
                d.snap_dirty = true;
            }
        } else if rr.dragged() || rr.clicked() {
            d.seek_beat(snap_beat(beat_of(p.x), d.snap).max(0.0));
        }
    }
    if rr.drag_stopped() {
        d.loop_drag = None;
    }
    // dragging the playhead, a loop or a clip past the edge scrolls the timeline
    if rr.dragged() || (d.clip_drag.is_some() && resp.dragged()) {
        if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            if edge_scroll(&mut d.view_beat, ppb, p.x, lane_x0, full.right(), dt) {
                ui.ctx().request_repaint();
            }
        }
    }
    rr.on_hover_text("Click/drag: move playhead. Ctrl+drag (or right-drag): set loop region.");

    // playhead
    let px = x_of(pos_beats);
    if px >= lane_x0 {
        painter.line_segment([pos2(px, full.top()), pos2(px, full.bottom())], Stroke::new(1.5, PLAYHEAD));
    }

    // ---------------------------------------------------------------- headers
    headers_ui(app, ui, headers, &rows, content_bottom);
}

fn headers_ui(app: &mut App, ui: &mut Ui, headers: Rect, rows: &[(u64, Rect)], content_bottom: f32) {
    let d = &mut app.daw;
    let p = ui.painter_at(headers);
    p.rect_filled(headers, 0.0, BG);
    let corner = Rect::from_min_max(pos2(headers.left(), headers.top() - RULER_H), pos2(headers.right(), headers.top()));
    ui.painter().rect_filled(corner, 0.0, BG);
    ui.painter().text(corner.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, "TRACKS", FontId::proportional(11.0), ACCENT);
    let mut remove: Option<u64> = None;
    // drag a header (or Move up / down) to reorder the tracks
    let mut reorder = crate::ui::widgets::Reorder::new(true);
    let mut shown: Vec<u64> = Vec::new();
    let mut nudge: Option<(u64, bool)> = None;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(headers));
    child.set_clip_rect(headers);
    for (id, row) in rows {
        let r = Rect::from_min_max(pos2(headers.left(), row.top()), pos2(headers.right(), row.bottom()));
        if r.bottom() < headers.top() || r.top() > headers.bottom() {
            continue;
        }
        let Some(t) = d.project.tracks.iter_mut().find(|t| t.id == *id) else { continue };
        let selected = d.selected_track == Some(*id);
        let col = track_color(t.color);
        p.rect_filled(r.shrink(1.0), 3.0, if selected { BG_RAISED } else { Color32::from_rgb(28, 29, 37) });
        p.rect_filled(Rect::from_min_size(r.min + vec2(1.0, 1.0), vec2(4.0, r.height() - 2.0)), 2.0, col);
        let resp = child.interact(r, child.scope_id().with(("track_hdr", *id)), Sense::click_and_drag());
        if resp.clicked() || resp.drag_started() {
            d.selected_track = Some(*id);
        }
        reorder.item(&resp);
        shown.push(*id);
        let mut inner = child.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::top_down(egui::Align::Min)));
        inner.horizontal(|ui| {
            let kind = match (&t.kind, t.instruments.len(), t.instruments.first().map(|s| s.sampler().is_some())) {
                (TrackKind::Audio, _, _) => "AUD",
                (_, n, _) if n > 1 => "RCK",
                (_, _, Some(false)) => "VST",
                _ => "SMP",
            };
            ui.label(RichText::new(kind).monospace().small().color(col));
            if let Some((rid, name)) = d.renaming.as_mut().filter(|(rid, _)| *rid == *id) {
                let _ = rid;
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(110.0));
                if r.lost_focus() {
                    t.name = name.clone();
                    d.renaming = None;
                } else {
                    r.request_focus();
                }
            } else {
                let lr = ui.add(egui::Label::new(RichText::new(&t.name).strong()).sense(Sense::click()).truncate());
                if lr.double_clicked() {
                    d.renaming = Some((*id, t.name.clone()));
                } else if lr.clicked() {
                    d.selected_track = Some(*id);
                    if t.kind == TrackKind::Instrument {
                        // (field by field: `t` borrows the project)
                        let w = crate::daw::Win::Instrument;
                        d.windows.open[w as usize] = true;
                        d.windows.focus = w;
                        d.windows.raise = Some(w);
                    }
                }
            }
        });
        inner.horizontal(|ui| {
            if ui.add(egui::Button::new(RichText::new("M").small()).selected(t.mute).min_size(vec2(20.0, 16.0))).on_hover_text("Mute").clicked() {
                t.mute = !t.mute;
                d.snap_dirty = true;
            }
            if ui.add(egui::Button::new(RichText::new("S").small()).selected(t.solo).min_size(vec2(20.0, 16.0))).on_hover_text("Solo").clicked() {
                t.solo = !t.solo;
                d.snap_dirty = true;
            }
            ui.spacing_mut().slider_width = 70.0;
            if ui.add(egui::Slider::new(&mut t.volume, 0.0..=1.5).show_value(false)).on_hover_text("Volume").changed() {
                d.snap_dirty = true;
            }
            let m = d.meters.get(id).copied().unwrap_or([0.0; 2]);
            super::meter(ui, m, 36.0);
        });
        resp.context_menu(|ui| {
            if ui.button("Rename").clicked() {
                d.renaming = Some((*id, t.name.clone()));
                ui.close();
            }
            ui.menu_button("Color", |ui| {
                for i in 0..super::TRACK_COLORS.len() {
                    if ui.add(egui::Button::new(RichText::new("■■■").color(track_color(i)))).clicked() {
                        t.color = i;
                        ui.close();
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Height");
                ui.add(egui::Slider::new(&mut t.height, 40.0..=200.0));
            });
            ui.separator();
            if ui.button("Move up").clicked() {
                nudge = Some((*id, false));
                ui.close();
            }
            if ui.button("Move down").on_hover_text("Or drag the track's header").clicked() {
                nudge = Some((*id, true));
                ui.close();
            }
            ui.separator();
            if ui.button("Delete track").clicked() {
                remove = Some(*id);
                ui.close();
            }
        });
    }
    // add buttons below the last track
    let y = content_bottom.max(headers.top()) + 6.0;
    if y < headers.bottom() - 24.0 {
        let r = Rect::from_min_size(pos2(headers.left() + 8.0, y), vec2(headers.width() - 16.0, 24.0));
        let mut c = child.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
        if c.button("+ Instrument").on_hover_text("Sampler or VST/CLAP instrument track").clicked() {
            d.add_track(TrackKind::Instrument);
        }
        if c.button("+ Audio").clicked() {
            d.add_track(TrackKind::Audio);
        }
    }
    if let Some((from, to)) = reorder.finish(ui) {
        let id = shown[from];
        let others: Vec<u64> = shown.iter().copied().filter(|x| *x != id).collect();
        match others.get(to) {
            Some(&anchor) => d.move_track(id, anchor, false),
            None => {
                if let Some(&anchor) = others.last() {
                    d.move_track(id, anchor, true)
                }
            }
        }
    }
    if let Some((id, down)) = nudge {
        let ids: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
        if let Some(i) = ids.iter().position(|x| *x == id) {
            let j = if down { i + 1 } else { i.wrapping_sub(1) };
            if let Some(&anchor) = ids.get(j) {
                d.move_track(id, anchor, down);
            }
        }
    }
    if let Some(id) = remove {
        d.remove_track(id);
    }
}

pub fn focus_piano_roll(d: &mut crate::daw::DawState, cid: u64) {
    d.selected_clip = Some(cid);
    if let Some((t, c)) = d.project.clip(cid) {
        d.selected_track = Some(t.id);
        d.pr.view_beat = 0.0;
        if let ClipData::Midi(n) = &c.data {
            if let (Some(lo), Some(hi)) = (n.iter().map(|n| n.key).min(), n.iter().map(|n| n.key).max()) {
                d.pr.top_key = ((lo as f32 + hi as f32) / 2.0 + 12.0).min(127.0);
            }
        }
    }
}

pub fn open_clip_in_editor(app: &mut App, cid: u64) {
    let Some((_, c)) = app.daw.project.clip(cid) else { return };
    let ClipData::Audio(a) = &c.data else { return };
    let buf = (*a.buf).clone();
    let name = c.name.clone();
    let video = a.video.clone();
    app.editor_open_buffer(buf, &name, crate::app::EditorLink::Clip(cid), video);
}

/// Zoom a time axis by `factor`, keeping the beat under `px_from_left` in place.
pub fn zoom_time_at(view_beat: &mut f64, px_per_beat: &mut f32, factor: f32, px_from_left: f32, min: f32, max: f32) {
    let beat_at = *view_beat + (px_from_left / *px_per_beat) as f64;
    *px_per_beat = (*px_per_beat * factor).clamp(min, max);
    *view_beat = (beat_at - (px_from_left / *px_per_beat) as f64).max(0.0);
}

/// Scroll a time axis while something is dragged near / past its left or right edge.
/// Speed grows with the overshoot. Returns true if it scrolled.
pub fn edge_scroll(view_beat: &mut f64, px_per_beat: f32, x: f32, left: f32, right: f32, dt: f32) -> bool {
    const ZONE: f32 = 24.0;
    let over = if x > right - ZONE {
        x - (right - ZONE)
    } else if x < left + ZONE && *view_beat > 0.0 {
        x - (left + ZONE)
    } else {
        return false;
    };
    // pixels per second: gentle at the edge, fast when far outside
    let px_per_s = over.signum() * (over.abs() * 12.0).min(2500.0);
    let before = *view_beat;
    *view_beat = (*view_beat + (px_per_s * dt / px_per_beat) as f64).max(0.0);
    *view_beat != before
}
