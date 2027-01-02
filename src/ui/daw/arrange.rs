//! Arrangement: track headers, ruler, clips (drag / resize / duplicate), loop, playhead.

use crate::ui::HintExt as _;
use super::{snap_beat, track_color};
use crate::app::App;
use crate::daw::project::{ClipData, TrackKind};
use crate::daw::{ClipDrag, ClipDragKind};
use crate::ui::theme::*;
use crate::daw::samples::SampleDrag;
use egui::{pos2, vec2, Align2, Color32, Rect, RichText, Sense, Stroke, Ui};
use std::path::PathBuf;

const HEADER_W: f32 = 210.0;

/// How wide the track names are: on a phone only the name, mute and solo (the rest is in the
/// mixer and on the Track page).
fn header_w() -> f32 {
    if crate::ui::phone::on() { 96.0 } else { HEADER_W }
}
const RULER_H: f32 = 26.0;
const SCENE_H: f32 = 20.0;
const TEMPO_H: f32 = 28.0;
const EDGE: f32 = 9.0;

/// How near a clip's end takes hold of it (a finger is wider than a pointer).
fn edge() -> f32 {
    if crate::ui::phone::on() { 18.0 } else { EDGE }
}
/// Height of an automation lane under its track, and of the "+ Lane" row.
const AUTO_H: f32 = 72.0;
const ADD_LANE_H: f32 = 24.0;
/// How far a track inside a group is indented in the headers.
const INDENT: f32 = 12.0;

pub fn view(app: &mut App, ui: &mut Ui) {
    let full = ui.available_rect_before_wrap();
    // the track names are on the left, or on the right of the lanes
    let right = app.prefs.layout.headers == crate::ui::layouts::Side::Right;
    let (lane_x0, lane_x1) = if right { (full.left(), full.right() - header_w()) } else { (full.left() + header_w(), full.right()) };
    let head_x = if right { lane_x1 } else { full.left() };
    let ruler = Rect::from_min_max(pos2(lane_x0, full.top()), pos2(lane_x1, full.top() + RULER_H));
    // the scene lane (cues as blocks) shows once the project has scenes
    // the tempo lane: when asked for, or while the song has tempo / signature changes
    let tempo_h = if app.daw.tempo_lane || !app.daw.project.tempo_map.is_empty() { TEMPO_H } else { 0.0 };
    let tempo_rect = Rect::from_min_max(pos2(lane_x0, ruler.bottom()), pos2(lane_x1, ruler.bottom() + tempo_h));
    let scene_h = if app.daw.project.video.scenes.is_empty() { 0.0 } else { SCENE_H };
    let scene_rect = Rect::from_min_max(pos2(lane_x0, tempo_rect.bottom()), pos2(lane_x1, tempo_rect.bottom() + scene_h));
    let lanes = Rect::from_min_max(pos2(lane_x0, scene_rect.bottom()), pos2(lane_x1, full.bottom()));
    let headers = Rect::from_min_max(pos2(head_x, scene_rect.bottom()), pos2(head_x + header_w(), full.bottom()));

    // ---------------------------------------------------------------- scroll / zoom
    let hover = ui.rect_contains_pointer(Rect::from_min_max(pos2(full.left(), full.top()), full.max));
    if hover {
        // Ctrl+wheel (and trackpad pinch) arrives as a zoom factor, not as scrolling
        let (scroll, zoom, shift, pointer) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.shift, i.pointer.hover_pos()));
        let d = &mut app.daw;
        if zoom != 1.0 {
            let px = pointer.map(|p| p.x).unwrap_or(lane_x0);
            // zooming out stops once the whole song fits (and never past 2 px a beat for a short one)
            let fit = ((lane_x1 - lane_x0) / (d.project.song_end().max(16.0) * 1.05) as f32).min(2.0);
            zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, zoom, px - lane_x0, fit.max(0.02), 600.0);
        } else if crate::ui::touch::used(ui.ctx()) && !shift {
            // a finger moves it any way, also aslant
            d.view_beat = (d.view_beat - (scroll.x / d.px_per_beat) as f64).max(0.0);
            d.scroll_y = (d.scroll_y - scroll.y).max(0.0);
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
    let tempo = d.project.tempo();
    let bpb = tempo.bar_len(0.0);

    // follow playhead
    let pos_beats = d.position_beats();
    if d.follow && d.engine.shared.is_playing() {
        let px = x_of(pos_beats);
        if px > lane_x1 - 40.0 || px < lane_x0 {
            d.view_beat = (pos_beats - 2.0).max(0.0);
        }
    }
    // to a place someone pointed out, or where the person one follows is
    if let Some(b) = d.show_beat.take() {
        let px = x_of(b);
        if px > lane_x1 - 40.0 || px < lane_x0 {
            d.view_beat = (b - 2.0).max(0.0);
            ui.ctx().request_repaint();
        }
    }

    let painter = ui.painter_at(full);
    painter.rect_filled(full, 0.0, pal::bg_deep());

    // ---------------------------------------------------------------- track rows
    // tracks in group order (a folded group hides its tracks), each followed by its
    // automation lanes when they are shown
    let mut rows: Vec<(u64, Rect)> = Vec::new();
    let mut auto_rows: Vec<AutoRow> = Vec::new();
    let mut y = lanes.top() - d.scroll_y;
    for (id, depth) in d.project.tree(true) {
        let Some(t) = d.project.track(id) else { continue };
        let r = Rect::from_min_size(pos2(lane_x0, y), vec2(lanes.width(), t.height));
        rows.push((t.id, r));
        y += t.height;
        if t.show_auto {
            for l in d.project.automation.lanes.iter().filter(|l| l.target.track() == Some(id)) {
                auto_rows.push(AutoRow { track: id, lane: Some(l.id), depth, rect: Rect::from_min_size(pos2(lane_x0, y), vec2(lanes.width(), AUTO_H)) });
                y += AUTO_H;
            }
            auto_rows.push(AutoRow { track: id, lane: None, depth, rect: Rect::from_min_size(pos2(lane_x0, y), vec2(lanes.width(), ADD_LANE_H)) });
            y += ADD_LANE_H;
        }
    }
    let content_bottom = y;
    let max_scroll = (content_bottom + d.scroll_y - lanes.top() - lanes.height() * 0.5).max(0.0);
    if d.scroll_y > max_scroll {
        d.scroll_y = max_scroll;
    }

    // grid
    let lane_painter = ui.painter_at(lanes);
    // the theme's picture, and how much the lanes cover it
    let veil = backdrop::draw(&lane_painter, lanes, backdrop::Place::Arrangement);
    if veil < 1.0 && content_bottom < lanes.bottom() {
        lane_painter.rect_filled(Rect::from_min_max(pos2(lanes.left(), content_bottom), lanes.max), 0.0, pal::bg_deep().gamma_multiply(veil));
    }
    for (i, (_, r)) in rows.iter().enumerate() {
        let fill = if i % 2 == 0 { pal::lane_a() } else { pal::lane_b() };
        lane_painter.rect_filled(*r, 0.0, fill.gamma_multiply(veil));
    }
    if veil < 1.0 {
        // (lanes bring their own ground)
        for r in auto_rows.iter().filter(|r| r.lane.is_none()) {
            lane_painter.rect_filled(r.rect, 0.0, pal::bg_deep().gamma_multiply(veil));
        }
    }
    backdrop::over(&lane_painter, lanes, backdrop::Place::Arrangement);
    let (first, last) = (view_beat, beat_of(lane_x1));
    let versions = d.project.versions();
    // bar lines (every 4th when zoomed far out), beats between them when there's room
    let bars: Vec<(i64, f64)> = tempo.bar_lines(first, last).collect();
    let bar_every = every(ppb * bpb as f32, 8.0);
    for (i, &(n, b)) in bars.iter().enumerate() {
        let x = x_of(b);
        if n % bar_every == 0 {
            lane_painter.line_segment([pos2(x, lanes.top()), pos2(x, lanes.bottom())], Stroke::new(lw(1.0), pal::bar_line()));
        }
        if ppb >= 12.0 {
            let end = bars.get(i + 1).map(|b| b.1).unwrap_or(b + tempo.bar_len(b));
            let unit = 4.0 / tempo.sig(b).1 as f64;
            let mut k = b + unit;
            while k < end - 1e-9 {
                let x = x_of(k);
                lane_painter.line_segment([pos2(x, lanes.top()), pos2(x, lanes.bottom())], Stroke::new(lw(1.0), pal::beat_line()));
                k += unit;
            }
        }
    }
    if let Some((_, r)) = rows.last() {
        lane_painter.line_segment([pos2(lanes.left(), r.bottom()), pos2(lanes.right(), r.bottom())], Stroke::new(lw(1.0), pal::bar_line()));
    }
    // loop shading
    if d.project.loop_on {
        let a = x_of(d.project.loop_start);
        let b = x_of(d.project.loop_end);
        lane_painter.rect_filled(Rect::from_x_y_ranges(a..=b, lanes.y_range()), 0.0, pal::loop_area());
    }

    // ---------------------------------------------------------------- clips
    let sel_clip = d.selected_clip;
    let others = super::multiplayer::others(d);
    let theme = current();
    // rounded less than half a clip's height, so small rows keep their shape
    let round = |r: Rect| theme.style.clip_corner.min(r.height() * 0.5);
    for t in d.project.tracks.iter() {
        // (tracks in a folded group have no row)
        let Some(row) = rows.iter().find(|(id, _)| *id == t.id).map(|(_, r)| *r) else { continue };
        if row.bottom() < lanes.top() || row.top() > lanes.bottom() {
            continue;
        }
        let col = track_color(t.color);
        if t.kind == TrackKind::Group {
            // a group shows where the tracks inside it play
            let mut lines: Vec<(f64, f64)> = Vec::new();
            for o in d.project.tracks.iter().filter(|o| o.id != t.id && d.project.contains(t.id, o.id)) {
                lines.extend(o.clips.iter().filter(|c| !c.muted).map(|c| (c.start, c.end())));
            }
            let band = Rect::from_min_max(pos2(lanes.left(), row.top() + 3.0), pos2(lanes.right(), row.bottom() - 3.0));
            lane_painter.rect_filled(band, cr(3.0), col.gamma_multiply(0.06));
            for (a, b) in lines {
                let r = Rect::from_min_max(pos2(x_of(a), row.top() + 3.0), pos2(x_of(b).max(x_of(a) + 2.0), row.bottom() - 3.0));
                if r.right() >= lanes.left() && r.left() <= lanes.right() {
                    lane_painter.rect_filled(r, cr(2.0), col.gamma_multiply(0.22));
                }
            }
            continue;
        }
        for c in &t.clips {
            let r = Rect::from_min_max(pos2(x_of(c.start), row.top() + 2.0), pos2(x_of(c.end()), row.bottom() - 2.0));
            if r.right() < lanes.left() || r.left() > lanes.right() {
                continue;
            }
            let selected = sel_clip == Some(c.id) || d.clip_sel.contains(&c.id);
            // the clip recipe: a quiet body in the track's hue, a lighter border, a darker
            // header band behind the name, and the content in a vivid ink of the same hue;
            // muted clips lose their colour and fade, selected ones lighten with an outline
            let rc = theme.clip(col, c.muted);
            let fade = if c.muted { crate::ui::color::MUTED_OPACITY } else { 1.0 };
            let ink_c = rc.ink.gamma_multiply(fade);
            let col = ink_c;
            let surf = |x: Color32| if selected { crate::ui::color::blend(x, pal::text(), 0.2) } else { x };
            if selected {
                backdrop::glow(&lane_painter, Glows::Selected, r, round(r), rc.ink);
            }
            lane_painter.rect_filled(r, round(r), surf(rc.body).gamma_multiply(crate::ui::color::BODY_ALPHA * fade));
            backdrop::surface(&lane_painter, "clip", r, round(r));
            let head = Rect::from_min_size(r.min, vec2(r.width(), 14.0f32.min(r.height())));
            let scrim = surf(rc.scrim).gamma_multiply(fade);
            lane_painter.rect_filled(head, egui::CornerRadius { nw: round(r) as u8, ne: round(r) as u8, sw: 0, se: 0 }, scrim);
            lane_painter.rect_stroke(r, round(r), if selected { Stroke::new(lw(1.0), pal::clip_selected()) } else { Stroke::new(lw(1.0), rc.border.gamma_multiply(fade)) }, egui::StrokeKind::Inside);
            // selected by someone else in the session
            for (i, o) in others.iter().filter(|o| o.here.clips.contains(&c.id)).enumerate() {
                lane_painter.rect_stroke(r.shrink(1.0 + 2.0 * i as f32), round(r), Stroke::new(lw(2.0), o.color), egui::StrokeKind::Inside);
            }
            let name_ink = crate::ui::color::polarity_text(surf(rc.scrim)).gamma_multiply(if c.muted { 0.6 } else { 1.0 });
            let mut text_x = r.left().max(lanes.left()) + 4.0;
            let label_clip = head.shrink2(vec2(2.0, 0.0)).intersect(lane_painter.clip_rect());
            if label_clip.width() > 4.0 {
                let lp = lane_painter.with_clip_rect(label_clip);
                // its number key: a dark square with the digit
                if c.key > 0 {
                    let kr = Rect::from_min_size(pos2(text_x - 2.0, r.top() + 1.0), vec2(12.0, 12.0f32.min(head.height() - 1.0)));
                    lp.rect_filled(kr, cr(2.0), Color32::from_black_alpha(190));
                    lp.text(kr.center(), Align2::CENTER_CENTER, c.key.to_string(), fmono(10.0), Color32::WHITE);
                    text_x += 13.0;
                }
                // effects on the clip
                if !c.fx.is_empty() || !c.video_fx.is_empty() {
                    let g = lp.layout_no_wrap("fx".into(), fid(9.0), Color32::WHITE);
                    let fr = Rect::from_min_size(pos2(text_x - 2.0, r.top() + 1.0), vec2(g.size().x + 4.0, 12.0f32.min(head.height() - 1.0)));
                    lp.rect_filled(fr, cr(2.0), Color32::from_black_alpha(120));
                    lp.galley(pos2(fr.left() + 2.0, fr.center().y - g.size().y * 0.5), g, Color32::WHITE);
                    text_x += fr.width() + 2.0;
                }
                // its pitch and stretch, and a flip of its own
                let own = c.flip.map(|f| if f == crate::video::model::FlipMode::Off { "no flip" } else { "flip" });
                let shift = c.shift().map(|s| s.text()).filter(|t| !t.is_empty());
                if let Some(t) = shift.into_iter().chain(own.map(String::from)).reduce(|a, b| format!("{a} · {b}")) {
                    // (clear of the fade handle, which would hide its sign)
                    text_x = text_x.max(r.left() + 13.0);
                    let g = lp.layout_no_wrap(t, fid(9.0), Color32::WHITE);
                    let fr = Rect::from_min_size(pos2(text_x - 2.0, r.top() + 1.0), vec2(g.size().x + 4.0, 12.0f32.min(head.height() - 1.0)));
                    lp.rect_filled(fr, cr(2.0), Color32::from_black_alpha(120));
                    lp.galley(pos2(fr.left() + 2.0, fr.center().y - g.size().y * 0.5), g, Color32::WHITE);
                    text_x += fr.width() + 2.0;
                }
                if selected {
                    // bold: the name drawn twice, a hair apart
                    lp.text(pos2(text_x + 0.6, r.top() + 1.0), Align2::LEFT_TOP, &c.name, fid(11.0), name_ink);
                }
                lp.text(pos2(text_x, r.top() + 1.0), Align2::LEFT_TOP, &c.name, fid(11.0), name_ink);
            }
            let inner = Rect::from_min_max(pos2(r.left(), r.top() + 15.0), pos2(r.right(), r.bottom() - 2.0));
            match &c.data {
                ClipData::Midi(_) => {
                    let notes = crate::daw::trigger::versioned(c, versions.get(&t.id)).played_notes();
                    if !notes.is_empty() && inner.height() > 4.0 {
                        let lo = notes.iter().map(|n| n.key).min().unwrap_or(60) as f32;
                        let hi = notes.iter().map(|n| n.key).max().unwrap_or(60) as f32;
                        let span = (hi - lo).max(8.0);
                        let kh = (inner.height() / (span + 1.0)).clamp(1.5, 5.0);
                        for n in &notes {
                            if n.start >= c.len {
                                continue;
                            }
                            let x0 = x_of(c.start + n.start);
                            let x1 = x_of(c.start + (n.start + n.len).min(c.len));
                            let yy = inner.bottom() - ((n.key as f32 - lo) / span) * (inner.height() - kh) - kh;
                            lane_painter.rect_filled(Rect::from_min_size(pos2(x0, yy), vec2((x1 - x0).max(1.5), kh)), cr(1.0), col);
                        }
                    }
                }
                ClipData::Audio(a) => {
                    draw_fades(&lane_painter, r, inner, c.start, c.len, a, &x_of, col);
                    waveform(&lane_painter, inner, lanes, c, a, &tempo, &beat_of, col);
                }
            }
        }
    }

    // ---------------------------------------------------------------- lane interaction
    let resp = ui.interact(lanes, ui.scope_id().with("lanes"), Sense::click_and_drag());
    let pointer = resp.interact_pointer_pos().or_else(|| resp.hover_pos());
    let row_at = |y: f32| rows.iter().find(|(_, r)| y >= r.top() && y < r.bottom()).map(|(id, _)| *id);
    // Ctrl on an edge of an audio clip stretches it
    if crate::ui::phone::on() {
        // one finger moves the view, but for the clips tapped before: a full song could hardly
        // be scrolled without moving something else
        crate::ui::touch::canvas(lanes);
        crate::ui::touch::list(headers);
        for (id, row) in &rows {
            for c in d.project.track(*id).into_iter().flat_map(|t| &t.clips).filter(|c| d.is_clip_selected(c.id)) {
                crate::ui::touch::block(Rect::from_x_y_ranges(x_of(c.start)..=x_of(c.end()), row.y_range()));
            }
        }
        for r in &auto_rows {
            crate::ui::touch::block(r.rect);
        }
    }
    let ctrl_held = ui.input(|i| i.modifiers.command);
    let clip_at = |d: &crate::daw::DawState, p: egui::Pos2| -> Option<(u64, u64, ClipDragKind)> {
        let tid = row_at(p.y)?;
        let row = rows.iter().find(|(id, _)| *id == tid)?.1;
        let t = d.project.track(tid)?;
        for c in t.clips.iter().rev() {
            let x0 = x_of(c.start);
            let x1 = x_of(c.end());
            if p.x >= x0 - 2.0 && p.x <= x1 + 2.0 {
                // fade handles: in the clip's header row, near the handle
                if let ClipData::Audio(a) = &c.data {
                    if p.y < row.top() + 18.0 && x1 - x0 > 24.0 {
                        let hi = x_of(c.start + a.fade_in.len.min(c.len));
                        let ho = x_of(c.end() - a.fade_out.len.min(c.len));
                        if (p.x - ho).abs() < 6.0 && (a.fade_out.len > 0.0 || p.x < x1) {
                            return Some((tid, c.id, ClipDragKind::FadeOut));
                        }
                        if (p.x - hi).abs() < 6.0 {
                            return Some((tid, c.id, ClipDragKind::FadeIn));
                        }
                    }
                }
                if p.x < x0 || p.x > x1 {
                    continue;
                }
                let stretch = ctrl_held && !c.is_midi() && !d.project.is_film_sound(c.id);
                let kind = if p.x > x1 - edge() && x1 - x0 > edge() * 2.5 {
                    if stretch { ClipDragKind::StretchRight } else { ClipDragKind::ResizeRight }
                } else if p.x < x0 + edge() && x1 - x0 > edge() * 2.5 {
                    if stretch { ClipDragKind::StretchLeft } else { ClipDragKind::ResizeLeft }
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
                Some((_, _, ClipDragKind::StretchLeft | ClipDragKind::StretchRight)) => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                    resp.clone().on_hover_text_at_pointer("Drag: stretch the sound and its picture (Shift: no snap)");
                }
                Some((_, _, ClipDragKind::FadeIn | ClipDragKind::FadeOut)) => {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
                    resp.clone().on_hover_text_at_pointer("Drag: fade length (Shift: no snap) · Ctrl+drag up/down: curve · double-click: no fade");
                }
                Some(_) => ui.ctx().set_cursor_icon(egui::CursorIcon::Grab),
                None => {}
            }
        }
    }

    if let Some(c) = &mut d.collab {
        c.pointer = resp.hover_pos().and_then(|p| rows.iter().find(|(_, r)| r.y_range().contains(p.y)).map(|(id, r)| (beat_of(p.x).max(0.0), *id, (p.y - r.top()) / r.height())));
    }
    if resp.drag_started_by(egui::PointerButton::Primary) || resp.clicked() || resp.double_clicked() || resp.secondary_clicked() {
        // a drag only starts after the pointer moved a few pixels: hit-test where it was pressed
        let p0 = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()) } else { resp.interact_pointer_pos() };
        if let Some(p) = p0 {
            let (shift, ctrl) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
            match clip_at(d, p) {
                Some((tid, cid, kind)) => {
                    // Shift+click adds / removes a clip; a plain click on one clip selects just
                    // it; dragging a selected clip moves the whole selection
                    let dragging = resp.drag_started_by(egui::PointerButton::Primary);
                    if shift && resp.clicked() {
                        d.toggle_clip(cid);
                    } else if shift && dragging {
                        if !d.is_clip_selected(cid) {
                            d.toggle_clip(cid);
                        }
                    } else if !d.is_clip_selected(cid) || (resp.clicked() && !resp.secondary_clicked()) {
                        d.select_clips(vec![cid]);
                    }
                    if d.is_clip_selected(cid) {
                        d.selected_clip = Some(cid);
                    }
                    d.select_tracks(vec![tid]);
                    let frozen = d.project.track(tid).is_some_and(|t| t.frozen.is_some());
                    if dragging && frozen {
                        d.status = Some("That track is frozen: unfreeze it (right-click its header) to move its clips".into());
                    }
                    if dragging && !frozen {
                        if let Some((_, c)) = d.project.clip(cid) {
                            let group: Vec<(u64, f64)> = if kind == ClipDragKind::Move {
                                d.selected_clips().into_iter().filter(|o| *o != cid).filter_map(|o| d.project.clip(o).map(|(_, c)| (o, c.start))).collect()
                            } else {
                                Vec::new()
                            };
                            d.clip_drag = Some(ClipDrag { kind, clip: cid, grab_beat: beat_of(p.x), orig: c.clone(), moved: false, group, track: tid });
                        }
                    }
                    if resp.double_clicked() && matches!(kind, ClipDragKind::FadeIn | ClipDragKind::FadeOut) {
                        d.push_undo();
                        if let Some((t, i)) = d.project.find_clip_mut(cid) {
                            if let ClipData::Audio(a) = &mut t.clips[i].data {
                                *if kind == ClipDragKind::FadeIn { &mut a.fade_in } else { &mut a.fade_out } = Default::default();
                            }
                        }
                        d.snap_dirty = true;
                    } else if resp.double_clicked() {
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
                    if let Some(tid) = tid {
                        d.select_tracks(vec![tid]);
                    }
                    // Ctrl+drag on empty space: box select (Shift+Ctrl adds to the selection)
                    if ctrl && resp.drag_started_by(egui::PointerButton::Primary) {
                        d.clip_box = Some((p, p, shift));
                    } else if !shift {
                        d.select_clips(Vec::new());
                    }
                    d.ctx_clip = None;
                    if resp.double_clicked() {
                        if let Some(tid) = tid {
                            let is_inst = d.project.track(tid).map(|t| t.kind == TrackKind::Instrument).unwrap_or(false);
                            if is_inst {
                                let tempo = d.project.tempo();
                                let (_, start) = tempo.bar_at(beat_of(p.x));
                                if let Some(cid) = d.add_midi_clip(tid, start, tempo.bar_len(start)) {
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
            let snap = super::drag_snap(ui, d.snap);
            let tempo = d.project.tempo();
            let o = &drag.orig;
            let min_len = if snap > 0.0 { snap } else { 0.0625 };
            // move between tracks of the same kind
            let mut target_track = None;
            let mut group_moved = None;
            // (a group stays on its tracks)
            if drag.kind == ClipDragKind::Move && drag.group.is_empty() {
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
                        // the group moves by the same (snapped) amount and never before 0
                        let earliest = drag.group.iter().map(|g| g.1).fold(o.start, f64::min);
                        let moved = (snap_beat(o.start + delta, snap) - o.start).max(-earliest);
                        c.start = o.start + moved;
                        group_moved = Some(moved);
                    }
                    ClipDragKind::FadeIn | ClipDragKind::FadeOut => {
                        let fade_in = drag.kind == ClipDragKind::FadeIn;
                        // Ctrl+drag: the curve; Shift / Alt: no snap
                        let curve = ui.input(|i| i.modifiers.command);
                        let total_dy = ui.input(|i| i.pointer.press_origin().map(|o| p.y - o.y)).unwrap_or(0.0);
                        if let (ClipData::Audio(oa), ClipData::Audio(ca)) = (&o.data, &mut c.data) {
                            let (of, f) = if fade_in { (oa.fade_in, &mut ca.fade_in) } else { (oa.fade_out, &mut ca.fade_out) };
                            if curve {
                                // up: slow start (exponential), down: fast start
                                f.curve = (of.curve - total_dy / 80.0).clamp(-1.0, 1.0);
                            } else {
                                let raw = if fade_in { of.len + delta } else { of.len - delta };
                                let len = if snap <= 0.0 { raw } else { snap_beat(raw, snap / 4.0) };
                                f.len = len.clamp(0.0, o.len);
                            }
                            // the fades never overlap
                            let other = if fade_in { ca.fade_out.len } else { ca.fade_in.len };
                            let f = if fade_in { &mut ca.fade_in } else { &mut ca.fade_out };
                            f.len = f.len.min((o.len - other).max(0.0));
                        }
                    }
                    ClipDragKind::ResizeRight => {
                        let end = snap_beat(o.end() + delta, snap);
                        c.len = (end - c.start).max(min_len);
                    }
                    ClipDragKind::StretchRight | ClipDragKind::StretchLeft => {
                        super::clipshift::drag_edge(c, o, drag.kind == ClipDragKind::StretchLeft, delta, snap, min_len, &tempo);
                        d.status = c.shift().map(|s| format!("{}: {}% of its length", c.name, (s.stretch * 1000.0).round() / 10.0));
                    }
                    ClipDragKind::ResizeLeft => {
                        let mut ns = snap_beat(o.start + delta, snap).max(0.0);
                        ns = ns.min(o.end() - min_len);
                        let mut db = ns - o.start;
                        match (&o.data, &mut c.data) {
                            (ClipData::Audio(oa), ClipData::Audio(ca)) => {
                                // the audio under the new start (time between the starts, through the tempo map)
                                // (in the original's samples: a stretch may be finished meanwhile)
                                let sr = oa.original().sample_rate as f64 / oa.shift.want.stretch;
                                let from = oa.plain().0 as f64;
                                if from + tempo.dur(o.start, ns) * sr < 0.0 {
                                    ns = tempo.add_secs(o.start, -from / sr).max(0.0);
                                    db = ns - o.start;
                                }
                                let to = (from + tempo.dur(o.start, ns) * sr).max(0.0).round() as usize;
                                if to != ca.plain().0 {
                                    ca.set_plain_offset(to);
                                }
                            }
                            (ClipData::Midi(_), ClipData::Midi(_)) => {
                                // the notes stay put in the pattern: the window onto it moves
                                c.offset = o.offset + db;
                            }
                            _ => {}
                        }
                        c.start = ns;
                        c.len = o.len - db;
                    }
                }
            }
            if let Some(moved) = group_moved {
                for &(gid, gs) in &drag.group {
                    if let Some((gt, gi)) = d.project.find_clip_mut(gid) {
                        gt.clips[gi].start = gs + moved;
                    }
                }
            }
            d.snap_dirty = true;
        }
    }
    // box select
    if let Some((a, _, add)) = d.clip_box {
        if let Some(p) = pointer.filter(|_| resp.dragged()) {
            d.clip_box = Some((a, p, add));
            let r = Rect::from_two_pos(a, p);
            lane_painter.rect_filled(r, cr(2.0), pal::sel());
            lane_painter.rect_stroke(r, cr(2.0), Stroke::new(lw(1.0), pal::accent()), egui::StrokeKind::Inside);
        }
        if resp.drag_stopped() {
            let (a, b, add) = d.clip_box.take().unwrap_or((a, a, add));
            let r = Rect::from_two_pos(a, b);
            let mut ids = if add { d.selected_clips() } else { Vec::new() };
            for (tid, row) in rows.iter() {
                if row.bottom() < r.top() || row.top() > r.bottom() {
                    continue;
                }
                if let Some(t) = d.project.track(*tid) {
                    for c in &t.clips {
                        if x_of(c.end()) >= r.left() && x_of(c.start) <= r.right() && !ids.contains(&c.id) {
                            ids.push(c.id);
                        }
                    }
                }
            }
            d.select_clips(ids);
        }
    }
    if resp.drag_stopped() {
        // dropped on a Session slot (drawn this frame or the last): the clips go back where
        // they were and copies go into the slots
        let pass = ui.ctx().cumulative_pass_nr();
        let slot = pointer.filter(|_| d.session_slots.0 + 1 >= pass).and_then(|q| d.session_slots.1.iter().find(|s| s.0.contains(q)).map(|s| (s.1, s.2)));
        if let (Some((tid, row)), Some(drag)) = (slot, d.clip_drag.as_ref().filter(|c| c.kind == ClipDragKind::Move)) {
            let (cid, orig, track, group) = (drag.clip, drag.orig.clone(), drag.track, drag.group.clone());
            if let Some((t, i)) = d.project.find_clip_mut(cid) {
                let mut c = t.clips.remove(i);
                c.start = orig.start;
                if let Some(t) = d.project.track_mut(track) {
                    t.clips.push(c);
                }
            }
            for (gid, gs) in &group {
                if let Some((gt, gi)) = d.project.find_clip_mut(*gid) {
                    gt.clips[gi].start = *gs;
                }
            }
            let ids: Vec<u64> = std::iter::once(cid).chain(group.iter().map(|g| g.0)).collect();
            let n = d.drop_clips_on_slot(&ids, tid, row);
            d.status = Some(format!("Put {n} clip(s) in the Session"));
        }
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
            if !is_midi {
                let mut edit = None;
                super::bin::clip_menu(&mut app.daw, &app.prefs.sample_labels, cid, &mut edit, ui);
                if let Some(id) = edit {
                    app.editor_open_sample(id);
                    ui.close();
                    return;
                }
            }
            let d = &mut app.daw;
            // acts on the whole selection when this clip is part of it
            if !d.is_clip_selected(cid) {
                d.select_clips(vec![cid]);
            }
            let n = d.selected_clips().len();
            let what = if n > 1 { format!(" {n} clips") } else { String::new() };
            let ids = d.selected_clips();
            if super::clipshift::menu(d, &ids, cid, ui) {
                ui.close();
                return;
            }
            super::clipshift::flip_menu(d, &ids, cid, ui);
            if super::clipnotes::entry(ui, is_midi) {
                super::clipnotes::run(d, crate::daw::clipnotes::Take::Clips(ids), is_midi);
                ui.close();
                return;
            }
            if ui.button(crate::ui::shortcuts::with_key(&format!("Duplicate{what}"), crate::ui::shortcuts::Cmd::Duplicate)).hint(if is_midi { "The copy stays linked to the same pattern" } else { "" }).clicked() {
                d.duplicate_clips();
                ui.close();
            }
            if ui.button(crate::ui::shortcuts::with_key(&format!("Copy{what}"), crate::ui::shortcuts::Cmd::Copy)).clicked() {
                let n = d.copy_clips();
                ui.ctx().copy_text(format!("{n} Karvus clip(s)"));
                ui.close();
            }
            if ui.button(crate::ui::shortcuts::with_key(&format!("Cut{what}"), crate::ui::shortcuts::Cmd::Cut)).clicked() {
                d.cut_clips();
                ui.ctx().copy_text(format!("{} Karvus clip(s)", d.clip_clipboard.len()));
                ui.close();
                return;
            }
            if is_midi {
                ui.menu_button(if n > 1 { format!("Transform notes ({n} clips)") } else { "Transform notes".into() }, |ui| {
                    ui.label(RichText::new("Opens the tool in the piano roll, previewed on this clip; Apply does the other selected clips too").small().color(pal::text_dim()));
                    for f in crate::daw::notefn::NoteFn::ALL {
                        if f == crate::daw::notefn::NoteFn::Meter {
                            ui.separator();
                        }
                        if ui.button(f.name()).hint(f.help()).clicked() {
                            d.show(crate::daw::Win::PianoRoll);
                            focus_piano_roll(d, cid);
                            // (the rest of the selection stays, for Apply)
                            super::pianoroll::open_tool(d, cid, f);
                            ui.close();
                        }
                    }
                });
                if ui.button("Export as MPE MIDI file…").hint("With the exact pitch, curves and expression of each note, for programs and synths that know MPE").clicked() {
                    ui.close();
                    if let Some((bytes, shared, name)) = d.mpe_file(cid) {
                        crate::ui::dialog::FileDialog::new().add_filter("MIDI file", &["mid"]).set_file_name(format!("{name}.mid")).save_then(move |app, f| {
                            app.daw.status = Some(match std::fs::write(&f, bytes) {
                                Ok(()) if shared > 0 => format!("Wrote {} ({shared} notes share a channel: MPE has 15)", f.display()),
                                Ok(()) => format!("Wrote {}", f.display()),
                                Err(e) => format!("Can't write {}: {e}", f.display()),
                            });
                        });
                    }
                }
                if ui.button("Export as MIDI file…").clicked() {
                    ui.close();
                    if let Some((_, c)) = d.project.clip(cid) {
                        if c.is_midi() {
                            let notes = c.played_notes();
                            let bytes = crate::daw::midi_import::write(&notes, d.project.bpm, 480);
                            crate::ui::dialog::FileDialog::new().add_filter("MIDI file", &["mid"]).set_file_name(format!("{}.mid", c.name)).save_then(move |app, f| {
                                app.daw.status = Some(match std::fs::write(&f, bytes) {
                                    Ok(()) => match crate::daw::midi_import::lost(&notes) {
                                        Some(l) => format!("Wrote {} ({l})", f.display()),
                                        None => format!("Wrote {}", f.display()),
                                    },
                                    Err(e) => format!("Couldn't write {}: {e}", f.display()),
                                });
                            });
                        }
                    }
                }
            }
            let key = d.project.clip(cid).map(|(_, c)| c.key).unwrap_or(0);
            ui.menu_button(if key > 0 { format!("Number key: {key}") } else { "Number key…".into() }, |ui| {
                ui.label(RichText::new("Press the number to put a copy at the playhead; the playhead moves to its end, so keys lay clips one after another (Alt+number assigns the selected clip).").small().color(pal::text_dim()));
                ui.horizontal_wrapped(|ui| {
                    for k in 1..=9u8 {
                        let taken = d.clip_on_key(k).filter(|(_, c)| c.id != cid).map(|(_, c)| c.name.clone());
                        let r = ui.add(egui::Button::new(RichText::new(k.to_string()).monospace().strong()).selected(key == k).min_size(vec2(26.0, 24.0)));
                        let r = match taken {
                            Some(n) => r.hint(format!("Now on {n}: it moves to this clip")),
                            None => r,
                        };
                        if r.clicked() {
                            d.set_clip_key(cid, k);
                            ui.close();
                        }
                    }
                });
                if key > 0 && ui.button("No key").clicked() {
                    d.set_clip_key(cid, 0);
                    ui.close();
                }
                ui.separator();
                if ui.button("Chorus builder…").hint("Type a sparta chorus pattern (11_11_111_…) and lay it out from the numbered clips").clicked() {
                    ui.close();
                    super::chorus::open(&mut d.chorus);
                }
            });
            ui.menu_button(format!("Arrange{what}"), |ui| {
                ui.label(RichText::new("Legato: each clip reaches the next one on its track").small().color(pal::text_dim()));
                ui.horizontal(|ui| {
                    let bar = d.project.tempo().bar_len(d.project.clip(cid).map(|(_, c)| c.start).unwrap_or(0.0));
                    for (label, longest) in [("No limit", f64::INFINITY), ("1 beat", 1.0), ("1 bar", bar)] {
                        if ui.button(label).hint(format!("Fill the gaps after the selected clips, {}", if longest.is_finite() { format!("at most {label}") } else { "all the way".into() })).clicked() {
                            d.push_undo();
                            let ids = d.selected_clips();
                            let n = d.legato_clips(&ids, longest);
                            d.status = Some(format!("Lengthened {n} clip(s)"));
                            ui.close();
                        }
                    }
                });
                ui.separator();
                ui.label(RichText::new("Select interval: keep every n-th selected clip").small().color(pal::text_dim()));
                ui.horizontal(|ui| {
                    for every in 2..=4usize {
                        for from in 0..every.min(2) {
                            let label = if from == 0 { format!("1st of {every}") } else { format!("2nd of {every}") };
                            if ui.button(label).clicked() {
                                let n = d.select_interval(every, from);
                                d.status = Some(format!("{n} clip(s) selected"));
                                ui.close();
                            }
                        }
                    }
                });
                ui.separator();
                ui.label(RichText::new("Spacing: move the selected clips apart (or together)").small().color(pal::text_dim()));
                ui.horizontal(|ui| {
                    let step = if d.pr.snap > 0.0 { d.pr.snap.max(0.25) } else { 1.0 };
                    let mut steps = vec![("− 1 beat".to_string(), -1.0), ("+ 1 beat".to_string(), 1.0)];
                    if (step - 1.0).abs() > 1e-9 {
                        steps.insert(1, (format!("− {step} beat"), -step));
                        steps.insert(2, (format!("+ {step} beat"), step));
                    }
                    for (label, by) in steps {
                        if ui.button(label).clicked() {
                            d.push_undo();
                            d.space_clips(by);
                            ui.close();
                        }
                    }
                });
            });
            if ui.button("Clip effects…").hint("Effects and video effects on this clip alone (the inspector's Clip section)").clicked() {
                d.inspector.show_clip = true;
                ui.close();
            }
            if ui.button("Send to Session").hint("Copies of the selected clips (or this one) into a new scene of the Session, which opens").clicked() {
                let mut ids = d.selected_clips();
                if !ids.contains(&cid) {
                    ids = vec![cid];
                }
                if let Some(r) = d.send_to_session(&ids) {
                    d.status = Some(format!("Put {} clip(s) in scene {} of the Session", ids.len(), r + 1));
                    d.show(crate::daw::Win::Session);
                }
                ui.close();
            }
            if ui.button(crate::ui::shortcuts::with_key("Split at playhead", crate::ui::shortcuts::Cmd::Split)).clicked() {
                d.select_clips(vec![cid]);
                let at = d.position_beats();
                if d.split_clips_at(at) == 0 {
                    d.status = Some("The playhead isn't inside this clip".into());
                }
                ui.close();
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
                    let tempo = d.project.tempo();
                    if let Some((t, i)) = d.project.find_clip_mut(cid) {
                        if let ClipData::Audio(a) = &t.clips[i].data {
                            let secs = a.original().len().saturating_sub(a.plain().0) as f64 / a.original().sample_rate as f64 * a.shift.want.stretch;
                            let start = t.clips[i].start;
                            t.clips[i].len = tempo.add_secs(start, secs) - start;
                        }
                    }
                    d.snap_dirty = true;
                    ui.close();
                }
                if ui.button(crate::ui::shortcuts::with_key("Pitch and stretch…", crate::ui::shortcuts::Cmd::ClipUp)).hint("In the inspector's Clip section. On the clip: drag an edge with Ctrl held to stretch it.").clicked() {
                    d.inspector.open = true;
                    d.inspector.show_clip = true;
                    ui.close();
                }
                if d.project.clip(cid).and_then(|(_, c)| c.shift()).is_some_and(|s| !s.in_tune()) && ui.button("Reset pitch and stretch").clicked() {
                    d.push_undo();
                    let ids: Vec<u64> = d.selected_clips();
                    super::clipshift::reset(d, if ids.contains(&cid) { &ids } else { std::slice::from_ref(&cid) });
                    ui.close();
                }
                fade_menu(d, ui, cid);
                strip_menu(d, ui, cid);
                let file = d.project.clip(cid).and_then(|(_, c)| if let ClipData::Audio(a) = &c.data { a.path.clone() } else { None });
                if let Some(h) = file.and_then(|f| crate::ui::hear::menu(ui, &f)) {
                    if let Err(e) = d.hear_clip(cid, h) {
                        d.status = Some(format!("The clip keeps its sound: {e}"));
                    }
                    ui.close();
                }
                if ui.button("Convert to MIDI…").hint("Write the clip's notes out as MIDI: a melody, or a whole mix (drums too) with MuScriptor").clicked() {
                    ui.close();
                    super::transcribe::open_clip(app, cid);
                    return;
                }
                if ui.button("Trace pitch…").hint("Write a voice as notes that follow its pitch: slides, vibrato and all").clicked() {
                    ui.close();
                    super::transcribe::open_clip(app, cid);
                    app.daw.transcribe.pick = super::transcribe::Pick::Trace;
                    return;
                }
                if ui.button("Separate stems…").hint("Split the clip into vocals, instrumental, drums, bass… on new tracks").clicked() {
                    ui.close();
                    super::stems::open_clip(app, cid);
                    return;
                }
                if ui.button("Audikus…").hint("Rebuild the clip out of another sound's waveform").clicked() {
                    ui.close();
                    super::audikus::open_clip(d, cid);
                    return;
                }
                if ui.button("Load into a new sampler track").clicked() {
                    d.finish_clips();
                    if let Some((_, c)) = d.project.clip(cid) {
                        if let ClipData::Audio(a) = &c.data {
                            let (buf, name, video, a_map) = (a.buf.clone(), c.name.clone(), a.video.clone(), a.video_map());
                            let tid = d.add_track(TrackKind::Instrument);
                            let (map, sr) = (a_map, buf.sample_rate);
                            if let Some(sid) = d.load_sample_into(tid, None, buf, &name, video.clone(), None) {
                                match video {
                                    Some(v) => d.set_edited_video(crate::daw::VideoTarget::Slot(tid, sid), v, map, sr),
                                    None => d.set_slot_video(tid, sid, None),
                                }
                            }
                            d.show(crate::daw::Win::Instrument);
                        }
                    }
                    ui.close();
                }
            }
            ui.separator();
            if ui.button(format!("Delete{what}  (Del)")).clicked() {
                d.delete_clips();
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
    if let Some(path) = crate::ui::widgets::dropped::<PathBuf>(&resp) {
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
            dropped.push(((*path).clone(), p));
        }
    }
    if let Some(p) = resp.dnd_hover_payload::<PathBuf>().and(ui.input(|i| i.pointer.hover_pos())) {
        lane_painter.line_segment([pos2(p.x, lanes.top()), pos2(p.x, lanes.bottom())], Stroke::new(lw(1.0), pal::accent()));
    }
    let os_files: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
    if !os_files.is_empty() {
        let p = ui.input(|i| i.pointer.hover_pos()).unwrap_or(lanes.center());
        // (not under a window that lies over it)
        if full.contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id()) {
            for f in os_files {
                dropped.push((f, p));
            }
        }
    }
    let _ = d;
    // a sample of the bin: the same
    if let Some(p) = resp.dnd_hover_payload::<SampleDrag>().and(ui.input(|i| i.pointer.hover_pos())) {
        lane_painter.line_segment([pos2(p.x, lanes.top()), pos2(p.x, lanes.bottom())], Stroke::new(lw(1.0), pal::accent()));
    }
    if let (Some(s), Some(p)) = (crate::ui::widgets::dropped::<SampleDrag>(&resp), ui.input(|i| i.pointer.hover_pos())) {
        let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
        let tid = row_at(p.y);
        app.daw.use_sample(s.0, tid, beat);
    }
    // a sound dragged from Find sounds: the sampler on an instrument track, else a clip
    if let Some(p) = resp.dnd_hover_payload::<crate::ui::finder::Found>().and(ui.input(|i| i.pointer.hover_pos())) {
        lane_painter.line_segment([pos2(p.x, lanes.top()), pos2(p.x, lanes.bottom())], Stroke::new(lw(1.0), pal::accent()));
    }
    if let Some(s) = crate::ui::widgets::dropped::<crate::ui::finder::Found>(&resp) {
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
            let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
            let tid = row_at(p.y);
            let inst = tid.filter(|t| app.daw.project.track(*t).is_some_and(|t| t.kind == TrackKind::Instrument));
            let r = match inst {
                Some(t) => crate::ui::finder::to_sampler(app, &s, t),
                None => crate::ui::finder::to_clip(app, &s, tid, beat),
            };
            if let Err(e) = r {
                app.daw.status = Some(format!("Could not cut {}: {e:#}", s.name));
            }
        }
    }
    // a Session clip dragged onto the arrangement: a copy at that beat
    if let Some(sd) = crate::ui::widgets::dropped::<super::session::SlotDrag>(&resp) {
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
            let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
            app.daw.slot_to_arrangement((sd.0, sd.1), row_at(p.y), beat);
        }
    }
    if let Some(p) = resp.dnd_hover_payload::<super::session::SlotDrag>().and(ui.input(|i| i.pointer.hover_pos())) {
        lane_painter.line_segment([pos2(p.x, lanes.top()), pos2(p.x, lanes.bottom())], Stroke::new(lw(1.0), pal::accent()));
    }
    // a pattern dragged from the Patterns window
    if let Some(pd) = crate::ui::widgets::dropped::<crate::daw::PatternDrag>(&resp) {
        if let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
            let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
            app.daw.insert_pattern(pd.0, row_at(p.y), beat);
        }
    }
    let mut pictures: Vec<(PathBuf, f64)> = Vec::new();
    for (path, p) in dropped {
        if super::is_project(&path) || super::archive::is_archive(&path) {
            super::replace_project(app, crate::app::Pending::Open(path));
            continue;
        }
        // a MIDI file: one clip on an instrument track, else new tracks
        if crate::daw::midi_import::is_midi(&path) {
            let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
            super::import_midi(app, &path, row_at(p.y), beat);
            continue;
        }
        // a picture dropped on an instrument track: its first instrument shows it; elsewhere it
        // becomes a clip of the video
        if crate::video::is_image(&path) {
            let tid = row_at(p.y).filter(|t| app.daw.project.track(*t).is_some_and(|t| t.kind == TrackKind::Instrument));
            match tid.and_then(|t| app.daw.project.track_mut(t)).and_then(|t| t.instruments.first_mut()) {
                Some(slot) => {
                    slot.video = Some(path.clone());
                    app.daw.status = Some(format!("{} now shows {}", slot.name(), crate::video::source_label(&path)));
                }
                None => pictures.push((path, snap_beat(beat_of(p.x), app.daw.snap).max(0.0))),
            }
            continue;
        }
        if crate::soundfont::is_soundfont(&path) {
            app.daw.add_soundfont(path, row_at(p.y));
            continue;
        }
        if !super::is_audio(&path) {
            // (says why, if it is a picture of a kind that can't be read)
            app.daw.status = crate::video::unreadable_image(&path).or(app.daw.status.take());
            continue;
        }
        let beat = snap_beat(beat_of(p.x), app.daw.snap).max(0.0);
        let tid = row_at(p.y);
        let is_inst = tid.and_then(|t| app.daw.project.track(t)).map(|t| t.kind == TrackKind::Instrument).unwrap_or(false);
        if is_inst && !lanes.x_range().contains(p.x) {
            continue;
        }
        if is_inst {
            // dropping on an instrument track loads the sampler
            let tid = tid.unwrap();
            if let Ok((buf, meta)) = crate::audio::load_file_heard(&path, crate::video::hear::of(&path)) {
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
    if let Some(at) = pictures.first().map(|p| p.1) {
        let files: Vec<PathBuf> = pictures.into_iter().map(|p| p.0).collect();
        crate::ui::film::add_pictures(&mut app.daw, &files, at);
    }

    let d = &mut app.daw;
    // ---------------------------------------------------------------- ruler
    let rp = ui.painter_at(ruler);
    rp.rect_filled(ruler, 0.0, pal::ruler());
    // labels at least ~44 px apart (wider numbers further out), ticks at least 5
    let digits = format!("{}", bars.last().map(|b| b.0 + 1).unwrap_or(1)).len() as f32;
    let label_every = every(ppb * bpb as f32, 14.0 + 8.0 * digits);
    let tick_every = every(ppb * bpb as f32, 5.0);
    for (i, &(bar, b)) in bars.iter().enumerate() {
        let x = x_of(b);
        if bar % tick_every == 0 {
            rp.line_segment([pos2(x, ruler.top() + if bar % label_every == 0 { 12.0 } else { 18.0 }), pos2(x, ruler.bottom())], Stroke::new(lw(1.0), pal::ruler_text()));
        }
        if bar % label_every == 0 {
            rp.text(pos2(x + 3.0, ruler.top() + 2.0), Align2::LEFT_TOP, format!("{}", bar + 1), fmono(11.0), pal::ruler_text());
        }
        if ppb > 10.0 {
            let end = bars.get(i + 1).map(|b| b.1).unwrap_or(b + tempo.bar_len(b));
            let unit = 4.0 / tempo.sig(b).1 as f64;
            let mut k = b + unit;
            while k < end - 1e-9 {
                let x = x_of(k);
                rp.line_segment([pos2(x, ruler.bottom() - 5.0), pos2(x, ruler.bottom())], Stroke::new(lw(1.0), pal::ruler_text().gamma_multiply(0.45)));
                k += unit;
            }
        }
    }
    if d.project.loop_on || d.loop_drag.is_some() {
        let a = x_of(d.project.loop_start);
        let b = x_of(d.project.loop_end);
        let col = if d.project.loop_on { pal::accent() } else { pal::text_dim() };
        rp.rect_filled(Rect::from_x_y_ranges(a..=b, ruler.bottom() - 6.0..=ruler.bottom()), cr(1.0), col);
    }
    let rr = ui.interact(ruler, ui.scope_id().with("ruler"), Sense::click_and_drag());
    if let Some(p) = rr.interact_pointer_pos() {
        let ctrl = ui.input(|i| i.modifiers.command);
        let free = super::free(ui);
        let b = snap_beat(beat_of(p.x), if free { 0.0 } else if d.snap > 0.0 { d.snap } else { 1.0 }).max(0.0);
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
            d.seek_beat(snap_beat(beat_of(p.x), if free { 0.0 } else { d.snap }).max(0.0));
        }
    }
    if rr.drag_stopped() {
        d.loop_drag = None;
    }
    // dragging the playhead, a loop or a clip past the edge scrolls the timeline
    if rr.dragged() || (d.clip_drag.is_some() && resp.dragged()) {
        if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            if edge_scroll(&mut d.view_beat, ppb, p.x, lane_x0, lane_x1, dt) {
                ui.ctx().request_repaint();
            }
        }
    }
    rr.hint("Click/drag: move playhead. Ctrl+drag (or right-drag): set loop region. Ctrl+M: a marker at the playhead.");

    // markers: flags on the ruler (after it, so they take their own clicks)
    let mut marker_act: Option<(u64, Option<f64>, Option<String>, bool)> = None; // (id, move to, rename, remove)
    let mut jump = None;
    for m in &d.project.markers {
        let x = x_of(m.beat);
        if x < lane_x0 - 80.0 || x > lane_x1 {
            continue;
        }
        // a pennant in the label-object colours (the clip body treatment of the marker hue)
        let lc = crate::ui::color::recipe(crate::ui::color::track_hue_color(320.0, !pal::is_light()), false, !pal::is_light());
        let ink = crate::ui::color::polarity_text(lc.body);
        let g = rp.layout_no_wrap(m.name.clone(), fid(10.0), ink);
        let flag = Rect::from_min_size(pos2(x, ruler.top() + 13.0), vec2(g.size().x + 10.0, 12.0));
        let tip = vec![pos2(flag.left(), flag.top()), pos2(flag.right(), flag.top()), pos2(flag.right() + 5.0, flag.center().y), pos2(flag.right(), flag.bottom()), pos2(flag.left(), flag.bottom())];
        rp.add(egui::Shape::convex_polygon(tip, lc.body, Stroke::new(lw(1.0), lc.border)));
        rp.line_segment([pos2(x + 0.5, flag.top()), pos2(x + 0.5, flag.bottom())], Stroke::new(lw(2.0), lc.ink));
        rp.galley(pos2(flag.left() + 5.0, flag.center().y - g.size().y * 0.5), g, ink);
        painter.line_segment([pos2(x, ruler.top() + 13.0), pos2(x, full.bottom())], Stroke::new(lw(1.0), lc.ink.gamma_multiply(0.45)));
        let r = ui.interact(flag.intersect(ruler), ui.scope_id().with(("marker", m.id)), Sense::click_and_drag());
        if r.clicked() {
            jump = Some(m.beat);
        }
        if r.dragged() {
            if let Some(p) = r.interact_pointer_pos() {
                marker_act = Some((m.id, Some(snap_beat(beat_of(p.x), super::drag_snap(ui, d.snap)).max(0.0)), None, false));
            }
        }
        let name_id = ui.scope_id().with(("marker_name", m.id));
        r.hint(format!("{}: click to jump, drag to move, right-click to rename", m.name)).context_menu(|ui| {
            let mut name: String = ui.data(|x| x.get_temp(name_id)).unwrap_or_else(|| m.name.clone());
            let te = ui.text_edit_singleline(&mut name);
            if te.changed() {
                marker_act = Some((m.id, None, Some(name.clone()), false));
            }
            ui.data_mut(|x| x.insert_temp(name_id, name));
            if ui.button("Remove marker").clicked() {
                marker_act = Some((m.id, None, None, true));
                ui.close();
            }
        });
    }
    if let Some(b) = jump {
        d.seek_beat(b);
    }
    if let Some((id, to, name, remove)) = marker_act {
        if remove {
            d.push_undo();
            d.project.markers.retain(|m| m.id != id);
        } else if let Some(m) = d.project.markers.iter_mut().find(|m| m.id == id) {
            if let Some(b) = to {
                m.beat = b;
            }
            if let Some(n) = name {
                m.name = n;
            }
        }
    }

    if tempo_h > 0.0 {
        tempo_lane(d, ui, tempo_rect, view_beat, ppb);
    }
    if scene_h > 0.0 {
        scene_lane(d, ui, scene_rect, view_beat, ppb);
    }

    // where the others are
    for o in &others {
        // their pointer
        if let Some((b, t, y)) = o.here.at {
            if let Some((_, r)) = rows.iter().find(|(id, _)| *id == t) {
                let p = pos2(x_of(b), r.top() + r.height() * y);
                if lanes.contains(p) {
                    lane_painter.add(egui::Shape::convex_polygon(vec![p, p + vec2(4.0, 12.0), p + vec2(10.0, 9.0)], o.color, Stroke::new(lw(1.0), pal::bg_deep())));
                    let g = lane_painter.layout_no_wrap(o.name.clone(), fid(9.0), crate::ui::color::polarity_text(o.color));
                    let tag = Rect::from_min_size(p + vec2(9.0, 11.0), g.size() + vec2(6.0, 2.0));
                    lane_painter.rect_filled(tag, cr(3.0), o.color);
                    lane_painter.galley(tag.min + vec2(3.0, 1.0), g, Color32::PLACEHOLDER);
                }
            }
        }
        let x = x_of(o.beat);
        if o.here.playing {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
        if x >= lane_x0 && x <= lane_x1 {
            painter.line_segment([pos2(x, full.top()), pos2(x, full.bottom())], Stroke::new(lw(1.0), o.color.gamma_multiply(if o.here.playing { 0.9 } else { 0.5 })));
            let g = painter.layout_no_wrap(o.name.clone(), fid(9.0), crate::ui::color::polarity_text(o.color));
            let tag = Rect::from_min_size(pos2(x, full.top()), g.size() + vec2(6.0, 2.0));
            painter.rect_filled(tag, cr(2.0), o.color);
            painter.galley(tag.min + vec2(3.0, 1.0), g, Color32::PLACEHOLDER);
        }
    }
    // playhead
    let px = x_of(pos_beats);
    if px >= lane_x0 {
        // 2 px with a soft glow; red while recording, with a blinking REC tag on the ruler
        let rec = d.recording.is_some();
        let c = if rec { pal::record() } else { pal::playhead() };
        for (w, a) in [(8.0, 0.08), (4.0, 0.18)] {
            painter.line_segment([pos2(px, full.top()), pos2(px, full.bottom())], Stroke::new(w, c.gamma_multiply(a)));
        }
        backdrop::playhead(&painter, px, full.y_range(), Stroke::new(lw(2.0), c));
        if rec {
            let t = ui.input(|i| i.time);
            if (t * 2.0) as i64 % 2 == 0 {
                let tag = Rect::from_min_size(pos2(px + 4.0, ruler.top() + 1.0), vec2(28.0, 12.0));
                painter.rect_filled(tag, cr(3.0), c);
                painter.text(tag.center(), Align2::CENTER_CENTER, "REC", fid(9.0), crate::ui::color::polarity_text(c));
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    // ---------------------------------------------------------------- headers
    headers_ui(&mut app.daw, ui, headers, &rows, content_bottom, full.top(), tempo_h, scene_h);

    // ---------------------------------------------------------------- automation lanes
    // (after the headers: they draw over the header column, and their envelopes take the
    // clicks before the arrangement below them)
    if !auto_rows.is_empty() {
        let below = Rect::from_min_max(pos2(full.left(), lanes.top()), full.max);
        let view = super::automation::LaneView { view_beat, px_per_beat: ppb, snap: app.daw.snap, own_wheel: false, veil };
        automation_rows(&mut app.daw, ui, &auto_rows, below, head_x, lane_x0, view);
    }
}

/// An audio clip's waveform across `inner`, where it is in `view`.
#[allow(clippy::too_many_arguments)]
fn waveform(p: &egui::Painter, inner: Rect, view: Rect, c: &crate::daw::project::Clip, a: &crate::daw::project::AudioClip, tempo: &crate::daw::tempo::Tempo, beat_of: &impl Fn(f32) -> f64, col: Color32) {
    let buf = &a.buf;
    if buf.is_empty() || inner.height() <= 4.0 {
        return;
    }
    let ch = &buf.channels[0];
    let mid = inner.center().y;
    let h = inner.height() * 0.5;
    let x_end = inner.right().min(view.right());
    let mut x = inner.left().max(view.left());
    let cs = tempo.secs(c.start);
    let way = a.way(c.start, c.end(), tempo);
    while x < x_end {
        let s0 = a.offset as f64 + a.samples(tempo.secs(beat_of(x)) - cs);
        let s1 = a.offset as f64 + a.samples(tempo.secs(beat_of(x + 1.0)) - cs);
        let (s0, s1) = match &way {
            // vibrato and scratch: what sounds there
            Some(w) => {
                let at = |x: f32| w.at(tempo.secs(beat_of(x)) - cs).map(|s| s * buf.sample_rate as f64);
                let Some((a, b)) = at(x).and_then(|a| Some((a, at(x + 1.0)?))) else {
                    x += 1.0;
                    continue;
                };
                (a.min(b), a.max(b))
            }
            None => (s0, s1),
        };
        let (i0, i1) = (s0.max(0.0) as usize, (s1.max(0.0) as usize).min(ch.len()));
        if i0 >= ch.len() {
            break;
        }
        let stride = ((i1 - i0.min(i1)) / 48).max(1);
        let mut m = 0.0f32;
        let mut i = i0;
        while i < i1.max(i0 + 1).min(ch.len()) {
            m = m.max(ch[i].abs());
            i += stride;
        }
        let v = (m * a.gain).min(1.0) * h;
        p.line_segment([pos2(x, mid - v), pos2(x, mid + v)], Stroke::new(lw(1.0), col));
        x += 1.0;
    }
}

/// The track's audio, faintly, behind one of its automation lanes.
pub fn ghost(d: &crate::daw::DawState, p: &egui::Painter, env: Rect, track: u64, x_of: &impl Fn(f64) -> f32, beat_of: &impl Fn(f32) -> f64) {
    let Some(t) = d.project.track(track) else { return };
    let tempo = d.project.tempo();
    let col = pal::text().gamma_multiply(0.10);
    for c in t.clips.iter().filter(|c| !c.muted) {
        let ClipData::Audio(a) = &c.data else { continue };
        let r = Rect::from_x_y_ranges(x_of(c.start)..=x_of(c.end()), env.y_range());
        if r.intersects(env) {
            waveform(p, r, env, c, a, &tempo, beat_of, col);
        }
    }
}

/// The automation rows under the tracks: each lane's header in the header column (at
/// `head_x`) and its envelope in the lanes, which start at `lane_x0`, clipped to `area`.
fn automation_rows(d: &mut crate::daw::DawState, ui: &mut Ui, auto_rows: &[AutoRow], area: Rect, head_x: f32, lane_x0: f32, view: super::automation::LaneView) {
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(area));
    c.set_clip_rect(area.intersect(ui.clip_rect()));
    let mut delete = None;
    for row in auto_rows {
        if row.rect.bottom() < area.top() || row.rect.top() > area.bottom() {
            continue;
        }
        let indent = row.depth as f32 * INDENT;
        let header = Rect::from_min_max(pos2(head_x + indent + 14.0, row.rect.top() + 1.0), pos2(head_x + header_w() - 2.0, row.rect.bottom() - 1.0));
        // a thin line in the track's colour ties the lanes to their track
        let col = d.project.track(row.track).map(|t| track_color(t.color)).unwrap_or(pal::accent());
        c.painter().rect_filled(Rect::from_min_size(pos2(head_x + indent + 6.0, row.rect.top()), vec2(3.0, row.rect.height())), cr(1.0), col.gamma_multiply(0.6));
        match row.lane {
            Some(lid) => {
                let env = Rect::from_min_max(pos2(lane_x0, row.rect.top() + 1.0), pos2(row.rect.right(), row.rect.bottom() - 1.0));
                if super::automation::lane(d, &mut c, lid, header, env, view) {
                    delete = Some(lid);
                }
            }
            None => {
                let mut h = c.new_child(egui::UiBuilder::new().max_rect(header).layout(egui::Layout::left_to_right(egui::Align::Center)));
                let mut filter = std::mem::take(&mut d.auto_ui.filter);
                let mut add = None;
                h.menu_button(RichText::new("+ Lane").small(), |ui| {
                    if let Some(t) = d.project.track(row.track) {
                        add = super::automation::track_targets(ui, t, &mut filter);
                    }
                })
                .response
                .hint("Automate a volume, a pan or a parameter of this track");
                d.auto_ui.filter = filter;
                if let Some(t) = add {
                    super::automation::add_lane(d, t);
                }
            }
        }
    }
    if let Some(id) = delete {
        d.project.automation.lanes.retain(|l| l.id != id);
        d.prune_auto_patterns();
        d.snap_dirty = true;
    }
}

/// A row under a track in the arrangement: one of its automation lanes, or (None) the row
/// with "+ Lane".
struct AutoRow {
    track: u64,
    lane: Option<u64>,
    depth: usize,
    rect: Rect,
}

/// What the tempo lane is dragging or has a menu open on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TempoHit {
    /// Index into `tempo_map.points`.
    Point(usize),
    /// Index into `tempo_map.sigs`.
    Sig(usize),
    /// Empty lane at a beat.
    Empty(f64),
}

/// The tempo lane's interaction state.
#[derive(Default)]
pub struct TempoUi {
    /// What is dragged, with its beat and bpm when the drag started.
    pub drag: Option<(TempoHit, f64, f64)>,
    pub menu: Option<TempoHit>,
}

/// The tempo lane under the ruler: the tempo as a curve with its change points (drag them:
/// sideways to move, up / down for the tempo), time signature changes as labels on top.
/// Double-click adds a tempo change; right-click for tempo, ramp, signatures, delete.
fn tempo_lane(d: &mut crate::daw::DawState, ui: &mut Ui, rect: Rect, view_beat: f64, ppb: f32) {
    use crate::daw::tempo::{SigPoint, TempoPoint};
    let x_of = |b: f64| rect.left() + ((b - view_beat) as f32) * ppb;
    let beat_of = |x: f32| view_beat + ((x - rect.left()) / ppb) as f64;
    let snap = if d.snap > 0.0 { d.snap } else { 1.0 };
    let tempo = d.project.tempo();
    let map = &d.project.tempo_map;
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, pal::auto_lane());
    // the curve's range
    let (mut lo, mut hi) = map.points.iter().fold((d.project.bpm, d.project.bpm), |(lo, hi), t| (lo.min(t.bpm), hi.max(t.bpm)));
    if hi - lo < 20.0 {
        let m = (hi + lo) / 2.0;
        (lo, hi) = (m - 10.0, m + 10.0);
    }
    let curve_top = rect.top() + 11.0;
    let y_of = |bpm: f64| rect.bottom() - 3.0 - ((bpm - lo) / (hi - lo)) as f32 * (rect.bottom() - 3.0 - curve_top);
    let mut pts = Vec::new();
    let mut x = rect.left();
    while x <= rect.right() + 3.0 {
        pts.push(pos2(x, y_of(tempo.bpm(beat_of(x).max(0.0)))));
        x += 3.0;
    }
    p.add(egui::Shape::line(pts, Stroke::new(lw(1.5), pal::wave().gamma_multiply(0.8))));
    p.text(pos2(rect.left().max(x_of(0.0)) + 4.0, rect.top() + 1.0), Align2::LEFT_TOP, format!("{:.0} bpm", d.project.bpm), fid(9.0), pal::text_dim());
    // tempo points
    let pointer = ui.input(|i| i.pointer.hover_pos());
    for (i, t) in map.points.iter().enumerate() {
        let x = x_of(t.beat);
        if x < rect.left() - 40.0 || x > rect.right() + 4.0 {
            continue;
        }
        let c = pos2(x, y_of(t.bpm));
        let active = d.tempo_ui.drag.is_some_and(|g| g.0 == TempoHit::Point(i)) || d.tempo_ui.menu == Some(TempoHit::Point(i));
        p.circle_filled(c, if active { 4.5 } else { 3.5 }, if t.ramp { pal::wave() } else { pal::handle() });
        // (a glide shows as "~")
        let label = format!("{}{}", if t.ramp { "~" } else { "" }, if t.bpm.fract().abs() < 1e-6 { format!("{:.0}", t.bpm) } else { format!("{:.2}", t.bpm) });
        p.text(pos2(x + 5.0, rect.top() + 1.0), Align2::LEFT_TOP, label, fid(9.0), pal::text());
    }
    // signatures
    for s in map.sigs.iter() {
        let x = x_of(s.beat);
        if x < rect.left() - 30.0 || x > rect.right() {
            continue;
        }
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(lw(1.0), pal::accent().gamma_multiply(0.7)));
        p.text(pos2(x + 3.0, rect.bottom() - 1.0), Align2::LEFT_BOTTOM, format!("{}/{}", s.num, s.den), fid(10.0), pal::accent());
    }
    let hit = |d: &crate::daw::DawState, pos: egui::Pos2| -> TempoHit {
        let m = &d.project.tempo_map;
        if pos.y > rect.bottom() - 12.0 {
            if let Some(i) = m.sigs.iter().position(|s| (pos.x - x_of(s.beat)).abs() < 6.0 || (pos.x > x_of(s.beat) && pos.x < x_of(s.beat) + 24.0)) {
                return TempoHit::Sig(i);
            }
        }
        match m.points.iter().enumerate().map(|(i, t)| (i, (pos.x - x_of(t.beat)).abs())).filter(|(_, dx)| *dx < 7.0).min_by(|a, b| a.1.total_cmp(&b.1)) {
            Some((i, _)) => TempoHit::Point(i),
            None => TempoHit::Empty(beat_of(pos.x).max(0.0)),
        }
    };
    let r = ui.interact(rect, ui.scope_id().with("tempo_lane"), Sense::click_and_drag());
    if let Some(pos) = pointer.filter(|p| rect.contains(*p)) {
        if d.tempo_ui.drag.is_none() && !matches!(hit(d, pos), TempoHit::Empty(_)) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }
    if r.drag_started_by(egui::PointerButton::Primary) {
        if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
            let h = hit(d, o);
            let m = &d.project.tempo_map;
            d.tempo_ui.drag = match h {
                TempoHit::Point(i) => Some((h, m.points[i].beat, m.points[i].bpm)),
                TempoHit::Sig(i) => Some((h, m.sigs[i].beat, 0.0)),
                TempoHit::Empty(_) => None,
            };
            if d.tempo_ui.drag.is_some() {
                d.push_undo();
            }
        }
    }
    if let (Some((h, b0, bpm0)), true) = (d.tempo_ui.drag, r.dragged()) {
        if let (Some(o), Some(now)) = (ui.input(|i| i.pointer.press_origin()), ui.input(|i| i.pointer.interact_pos())) {
            let (dx, dy) = (now.x - o.x, now.y - o.y);
            let free = super::free(ui);
            let m = &mut d.project.tempo_map;
            match h {
                TempoHit::Point(i) => {
                    // between its neighbours, so the order stays
                    let lo_b = if i > 0 { m.points[i - 1].beat + 1.0 / 16.0 } else { 1.0 / 16.0 };
                    let hi_b = m.points.get(i + 1).map(|n| n.beat - 1.0 / 16.0).unwrap_or(f64::MAX);
                    let b = b0 + (dx / ppb) as f64;
                    m.points[i].beat = (if free { b } else { snap_beat(b, snap) }).clamp(lo_b, hi_b.max(lo_b));
                    // up: faster (whole bpm, or tenths with Ctrl)
                    let fine = ui.input(|i| i.modifiers.command);
                    let v = bpm0 - (dy * if fine { 0.05 } else { 0.5 }) as f64;
                    m.points[i].bpm = (if fine { (v * 10.0).round() / 10.0 } else { v.round() }).clamp(10.0, 999.0);
                }
                TempoHit::Sig(i) => {
                    // on a bar line of what comes before
                    let before = crate::daw::tempo::Tempo::new(d.project.bpm, d.project.beats_per_bar, &crate::daw::tempo::TempoMap { points: vec![], sigs: m.sigs[..i].to_vec() });
                    let b = (b0 + (dx / ppb) as f64).max(before.bar_len(0.0));
                    let (_, start) = before.bar_at(b + before.bar_len(b) / 2.0);
                    let hi_b = m.sigs.get(i + 1).map(|n| n.beat - 1e-6).unwrap_or(f64::MAX);
                    m.sigs[i].beat = start.min(hi_b).max(1e-6);
                }
                TempoHit::Empty(_) => {}
            }
            d.snap_dirty = true;
        }
    }
    if r.drag_stopped() {
        d.tempo_ui.drag = None;
        d.project.tempo_map.normalise();
        d.snap_dirty = true;
    }
    if r.double_clicked() {
        if let Some(pos) = r.interact_pointer_pos() {
            if let TempoHit::Empty(b) = hit(d, pos) {
                d.push_undo();
                let b = snap_beat(b, snap).max(snap);
                let bpm = tempo.bpm(b).round();
                d.project.tempo_map.points.push(TempoPoint { beat: b, bpm, ramp: false });
                d.project.tempo_map.normalise();
                d.snap_dirty = true;
            }
        }
    }
    if r.secondary_clicked() {
        d.tempo_ui.menu = r.interact_pointer_pos().map(|p| hit(d, p));
    }
    r.hint("Tempo: double-click adds a change · drag a point: sideways to move, up / down for the tempo (Shift: no snap, Ctrl: fine) · right-click: tempo, glide, time signature, delete")
        .context_menu(|ui| {
            let Some(h) = d.tempo_ui.menu else { return };
            let m = &mut d.project.tempo_map;
            let mut changed = false;
            match h {
                TempoHit::Point(i) if i < m.points.len() => {
                    let t = &mut m.points[i];
                    ui.label(RichText::new(format!("Tempo change at {}", tempo.bar_beat_label(t.beat))).strong());
                    ui.horizontal(|ui| {
                        ui.label("BPM");
                        changed |= ui.add(egui::DragValue::new(&mut t.bpm).range(10.0..=999.0).speed(0.2).max_decimals(2)).changed();
                    });
                    changed |= ui.checkbox(&mut t.ramp, "Glide from the previous tempo").hint("Speed up / slow down smoothly up to this point, instead of jumping here").changed();
                    if ui.button("Delete").clicked() {
                        m.points.remove(i);
                        changed = true;
                        ui.close();
                    }
                }
                TempoHit::Sig(i) if i < m.sigs.len() => {
                    let s = &mut m.sigs[i];
                    ui.label(RichText::new(format!("Time signature at bar {}", tempo.bar_at(s.beat).0 + 1)).strong());
                    changed |= sig_editor(ui, &mut s.num, &mut s.den);
                    if ui.button("Delete").clicked() {
                        m.sigs.remove(i);
                        changed = true;
                        ui.close();
                    }
                }
                TempoHit::Empty(b) => {
                    if ui.button("Add tempo change here").clicked() {
                        let b = snap_beat(b, snap).max(snap);
                        m.points.push(TempoPoint { beat: b, bpm: tempo.bpm(b).round(), ramp: false });
                        changed = true;
                        ui.close();
                    }
                    let (bar, start) = tempo.bar_at(b);
                    let (bar, start) = if start < 1e-9 { (bar + 1, tempo.bar_start(bar + 1)) } else { (bar, start) };
                    if ui.button(format!("Add time signature at bar {}", bar + 1)).clicked() {
                        let (num, den) = tempo.sig(start);
                        m.sigs.push(SigPoint { beat: start, num: if num == 4 && den == 4 { 3 } else { 4 }, den: 4 });
                        changed = true;
                        ui.close();
                    }
                    if !m.is_empty() && ui.button("Clear the tempo map").hint("Back to one tempo and signature for the whole song").clicked() {
                        *m = Default::default();
                        changed = true;
                        ui.close();
                    }
                }
                _ => {}
            }
            if changed {
                m.normalise();
                d.snap_dirty = true;
            }
        });
}

/// Numerator / denominator pickers. Returns true when changed.
pub fn sig_editor(ui: &mut Ui, num: &mut u32, den: &mut u32) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        changed |= ui.add(egui::DragValue::new(num).range(1..=32)).changed();
        ui.label("/");
        egui::ComboBox::from_id_salt(ui.scope_id().with("den")).width(40.0).selected_text(den.to_string()).show_ui(ui, |ui| {
            for v in [2u32, 4, 8, 16] {
                changed |= ui.selectable_value(den, v, v.to_string()).changed();
            }
        });
    });
    changed
}

/// The scene lane under the ruler: each cue is a block until the next one, named after
/// its scene. Drag a block's start to move the cue, click to edit the scene, double-click
/// to add a cue, right-click for its scene / transition / delete.
fn scene_lane(d: &mut crate::daw::DawState, ui: &mut Ui, rect: Rect, view_beat: f64, ppb: f32) {
    use crate::video::model::{Cue, Transition};
    let x_of = |b: f64| rect.left() + ((b - view_beat) as f32) * ppb;
    let beat_of = |x: f32| view_beat + ((x - rect.left()) / ppb) as f64;
    let snap = if d.snap > 0.0 { d.snap } else { 1.0 };
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, pal::auto_lane());
    let v = &d.project.video;
    let name = |id: u64| v.scene(id).map(|s| s.name.clone()).unwrap_or("?".into());
    let idx = |id: u64| v.scenes.iter().position(|s| s.id == id).unwrap_or(0);
    let colour = |i: usize| track_color(i * 3 + 1);
    // before the first cue the first scene shows
    let first_end = v.cues.first().map(|c| c.beat).unwrap_or(f64::INFINITY);
    let mut blocks: Vec<(Option<u64>, f64, f64, u64, Transition, f64)> = vec![(None, 0.0, first_end, v.scenes[0].id, Transition::Cut, 0.0)];
    for (i, c) in v.cues.iter().enumerate() {
        let end = v.cues.get(i + 1).map(|n| n.beat).unwrap_or(f64::INFINITY);
        blocks.push((Some(c.id), c.beat, end, c.scene, c.transition, c.len));
    }
    for &(cue, a, b, scene, tr, len) in &blocks {
        let (x0, x1) = (x_of(a).max(rect.left()), x_of(b.min(1e9)).min(rect.right()));
        if x1 <= x0 {
            continue;
        }
        let r = Rect::from_min_max(pos2(x0, rect.top() + 2.0), pos2(x1, rect.bottom() - 2.0));
        let col = colour(idx(scene));
        let sel = d.video.scene == Some(scene);
        p.rect_filled(r, cr(3.0), col.gamma_multiply(if cue.is_some() { 0.35 } else { 0.15 }));
        if sel {
            p.rect_stroke(r, cr(3.0), Stroke::new(lw(1.0), col), egui::StrokeKind::Inside);
        }
        // the transition: a ramp over its length
        if cue.is_some() && tr != Transition::Cut && len > 0.0 {
            let xe = x_of(a + len).min(x1);
            p.rect_filled(Rect::from_min_max(pos2(x_of(a), rect.bottom() - 5.0), pos2(xe, rect.bottom() - 2.0)), 0.0, col);
        }
        if cue.is_some() {
            p.line_segment([pos2(x_of(a), rect.top()), pos2(x_of(a), rect.bottom())], Stroke::new(lw(2.0), col));
        }
        let label = if cue.is_some() { name(scene) } else { format!("({})", name(scene)) };
        p.text(pos2(x0 + 5.0, rect.center().y), Align2::LEFT_CENTER, label, fid(11.0), if cue.is_some() { pal::text() } else { pal::text_dim() });
    }
    // interaction: hit-test at the press position
    let resp = ui.interact(rect, ui.scope_id().with("scene_lane"), Sense::click_and_drag());
    let block_at = |x: f32| blocks.iter().rev().find(|b| x >= x_of(b.1) && x < x_of(b.2.min(1e9)));
    if resp.drag_started_by(egui::PointerButton::Primary) {
        if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
            // grab the cue whose start is nearest (within a few pixels), else the block's cue
            let near = d.project.video.cues.iter().filter(|c| (x_of(c.beat) - o.x).abs() < 6.0).min_by(|a, b| (x_of(a.beat) - o.x).abs().total_cmp(&(x_of(b.beat) - o.x).abs())).map(|c| c.id);
            let cue = near.or_else(|| block_at(o.x).and_then(|b| b.0));
            if let Some(id) = cue {
                let beat = d.project.video.cues.iter().find(|c| c.id == id).map(|c| c.beat).unwrap_or(0.0);
                d.video.cue_drag = Some((id, beat - beat_of(o.x)));
            }
        }
    }
    if let (Some((id, off)), Some(pos)) = (d.video.cue_drag, resp.interact_pointer_pos()) {
        if resp.dragged() {
            let b = crate::ui::daw::snap_beat(beat_of(pos.x) + off, crate::ui::daw::drag_snap(ui, snap)).max(0.0);
            if let Some(c) = d.project.video.cues.iter_mut().find(|c| c.id == id) {
                c.beat = b;
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
    if resp.drag_stopped() && d.video.cue_drag.take().is_some() {
        d.project.video.sort_cues();
    }
    if let Some(pos) = resp.hover_pos() {
        if d.project.video.cues.iter().any(|c| (x_of(c.beat) - pos.x).abs() < 6.0) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
    if resp.double_clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let beat = crate::ui::daw::snap_beat(beat_of(pos.x), snap).max(0.0);
            let v = &mut d.project.video;
            let scene = d.video.scene.filter(|s| v.scene(*s).is_some()).unwrap_or(v.scenes[0].id);
            let id = v.new_id();
            v.cues.push(Cue { id, beat, scene, transition: Transition::Cut, len: 1.0, ease: Default::default(), lead: false });
            v.sort_cues();
        }
    } else if resp.clicked() {
        if let Some(b) = resp.interact_pointer_pos().and_then(|p| block_at(p.x)) {
            d.video.scene = Some(b.3);
            d.video.layer = None;
        }
    }
    if resp.secondary_clicked() {
        d.video.cue_menu = resp.interact_pointer_pos().and_then(|p| block_at(p.x)).and_then(|b| b.0);
    }
    let scenes: Vec<(u64, String)> = d.project.video.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
    let menu_cue = d.video.cue_menu;
    resp.context_menu(|ui| {
        let Some(id) = menu_cue else {
            ui.label(RichText::new("Double-click to add a cue").small().color(pal::text_dim()));
            return;
        };
        let v = &mut d.project.video;
        let Some(c) = v.cues.iter_mut().find(|c| c.id == id) else { return };
        ui.menu_button("Scene", |ui| {
            for (sid, n) in &scenes {
                if ui.selectable_label(c.scene == *sid, n).clicked() {
                    c.scene = *sid;
                    ui.close();
                }
            }
        });
        ui.menu_button("Transition", |ui| {
            for t in Transition::ALL {
                if ui.selectable_label(c.transition == t, t.label()).clicked() {
                    c.transition = t;
                    ui.close();
                }
            }
            ui.separator();
            ui.add(egui::DragValue::new(&mut c.len).range(0.0..=64.0).speed(0.05).prefix("over ").suffix(" beats"));
        });
        ui.checkbox(&mut c.lead, "Land on the beat (lead-in)").hint("The transition starts its length before the cue and finishes on it");
        ui.menu_button("Easing", |ui| {
            for e in crate::video::model::Ease::ALL {
                if ui.selectable_label(c.ease == e, e.label()).clicked() {
                    c.ease = e;
                    ui.close();
                }
            }
        });
        ui.separator();
        if ui.button("Delete cue").clicked() {
            v.cues.retain(|c| c.id != id);
            ui.close();
        }
    });
    resp.hint("Scene cues. Drag a start to move it, click to edit that scene, double-click to add a cue, right-click to change or delete one.");
}

#[allow(clippy::too_many_arguments)]
fn headers_ui(d: &mut crate::daw::DawState, ui: &mut Ui, headers: Rect, rows: &[(u64, Rect)], content_bottom: f32, top: f32, tempo_h: f32, scene_h: f32) {
    let p = ui.painter_at(headers);
    backdrop::beside(&p, headers, backdrop::Place::Arrangement, pal::bg());
    let corner = Rect::from_min_max(pos2(headers.left(), top), pos2(headers.right(), top + RULER_H));
    backdrop::beside(ui.painter(), Rect::from_min_max(corner.min, pos2(corner.right(), headers.top())), backdrop::Place::Arrangement, pal::bg());
    ui.painter().text(corner.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, "TRACKS", fid(11.0), pal::accent());
    if tempo_h > 0.0 {
        ui.painter().text(pos2(corner.left() + 8.0, corner.bottom() + tempo_h * 0.5), Align2::LEFT_CENTER, "TEMPO", fid(10.0), pal::wave());
    }
    if scene_h > 0.0 {
        ui.painter().text(pos2(corner.left() + 8.0, corner.bottom() + tempo_h + scene_h * 0.5), Align2::LEFT_CENTER, "SCENES", fid(10.0), pal::target());
    }
    let mut remove: Option<u64> = None;
    // drag a header (or Move up / down) to reorder the tracks
    let mut reorder = crate::ui::widgets::Reorder::new(true);
    let mut shown: Vec<u64> = Vec::new();
    let mut nudge: Option<(u64, bool)> = None;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(headers));
    child.set_clip_rect(headers);
    // groups for the menus, with their depth
    let groups: Vec<(u64, String, usize)> = d.project.tree(false).into_iter().filter_map(|(id, depth)| d.project.track(id).filter(|t| t.kind == TrackKind::Group).map(|t| (id, t.name.clone(), depth))).collect();
    let mut regroup: Option<(u64, Option<u64>)> = None;
    let mut new_group: Option<u64> = None;
    let mut ungroup: Option<u64> = None;
    let mut automate: Option<crate::daw::automation::Target> = None;
    let mut learn: Option<crate::daw::automation::Target> = None;
    let mut by_hand: Option<u64> = None;
    let mut filter = std::mem::take(&mut d.auto_ui.filter);
    // frozen tracks: (frozen, out of date); and a freeze / unfreeze picked in a menu
    let sr = d.engine.sample_rate();
    let frozen: std::collections::HashMap<u64, bool> = d.project.tracks.iter().filter(|t| t.frozen.is_some()).map(|t| (t.id, t.freeze_stale(&d.project, sr))).collect();
    let pc = |p: &std::sync::atomic::AtomicU32| p.load(std::sync::atomic::Ordering::Relaxed) as f32 / 10.0;
    let freezing = d.freeze.as_ref().map(|j| (j.track, pc(&j.progress)));
    let bouncing = d.bounce.as_ref().map(|j| (j.track, pc(&j.progress)));
    let busy = freezing.is_some() || bouncing.is_some();
    let mut freeze_act: Option<(u64, bool)> = None;
    let in_session = d.collab.as_ref().is_some_and(|c| c.sync.is_some() && !c.viewer());
    let mut send_sound: Option<u64> = None;
    let mut bounce_act: Option<u64> = None;
    let mut turn: Option<(u64, bool)> = None;
    let mut bounce_opts = d.bounce_opts;
    let others = super::multiplayer::others(d);
    let chosen = d.selected_tracks();
    let mods = ui.input(|i| i.modifiers);
    let mut pick: Option<(u64, egui::Modifiers)> = None;
    let (mut mute, mut solo) = (None, None);
    for (id, row) in rows {
        let r = Rect::from_min_max(pos2(headers.left(), row.top()), pos2(headers.right(), row.bottom()));
        if r.bottom() < headers.top() || r.top() > headers.bottom() {
            continue;
        }
        let depth = d.project.depth(*id);
        let parent = d.project.parent_of(*id);
        let n_lanes = d.project.automation.lanes.iter().filter(|l| l.target.track() == Some(*id)).count();
        // groups it can't go into: itself and the ones inside it
        let own: Vec<u64> = groups.iter().map(|g| g.0).filter(|g| d.project.contains(*id, *g)).collect();
        let auto_vol = d.automated_vol(crate::daw::automation::Target::TrackVolume(*id));
        let Some(t) = d.project.tracks.iter_mut().find(|t| t.id == *id) else { continue };
        let selected = chosen.contains(id);
        let col = track_color(t.color);
        let indent = depth as f32 * INDENT;
        let r = Rect::from_min_max(pos2(r.left() + indent, r.top()), r.max);
        p.rect_filled(r.shrink(1.0), cr(3.0), (if selected { pal::header_selected() } else if t.kind == TrackKind::Group { pal::header_group() } else { pal::header() }).gamma_multiply(card_solid()));
        backdrop::surface(&p, "header", r.shrink(1.0), cr(3.0));
        p.rect_filled(Rect::from_min_size(r.min + vec2(1.0, 1.0), vec2(4.0, r.height() - 2.0)), cr(2.0), col);
        // the others in the session who are on it
        for (i, o) in others.iter().filter(|o| o.here.track == Some(*id)).enumerate() {
            p.circle_filled(r.right_top() + vec2(-6.0 - 8.0 * i as f32, 6.0), 3.0, o.color);
        }
        let resp = child.interact(r, child.scope_id().with(("track_hdr", *id)), Sense::click_and_drag());
        if resp.clicked() {
            pick = Some((*id, mods));
        } else if resp.drag_started() {
            pick = Some((*id, Default::default()));
        }
        reorder.item(&resp);
        shown.push(*id);
        let mut inner = child.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::top_down(egui::Align::Min)));
        inner.horizontal(|ui| {
            if t.kind == TrackKind::Group {
                // fold arrow: a painted triangle (the font has no arrow glyphs)
                let (ar, aresp) = ui.allocate_exact_size(vec2(12.0, 14.0), Sense::click());
                let c = ar.center();
                let pts = if t.folded { vec![c + vec2(-3.0, -5.0), c + vec2(4.0, 0.0), c + vec2(-3.0, 5.0)] } else { vec![c + vec2(-5.0, -3.0), c + vec2(5.0, -3.0), c + vec2(0.0, 4.0)] };
                ui.painter().add(egui::Shape::convex_polygon(pts, if aresp.hovered() { pal::accent() } else { pal::text_dim() }, Stroke::NONE));
                if aresp.hint(if t.folded { "Show the tracks in this group" } else { "Hide the tracks in this group" }).clicked() {
                    t.folded = !t.folded;
                }
            }
            let kind = match (&t.kind, t.instruments.len(), t.instruments.first()) {
                (TrackKind::Group, _, _) => "GRP",
                (TrackKind::Audio, _, _) => "AUD",
                (_, n, _) if n > 1 => "RCK",
                (_, _, Some(s)) => s.tag(),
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
                    pick = Some((*id, mods));
                    if t.kind == TrackKind::Instrument && !mods.shift && !mods.command {
                        d.windows.show(crate::daw::Win::Instrument);
                    }
                }
            }
        });
        if let Some(&stale) = frozen.get(id) {
            let (text, c, tip) = if stale { ("FROZEN (OUT OF DATE)", pal::target(), "Frozen, but it has changed since: right-click > Refreeze") } else { ("FROZEN", pal::accent(), "Frozen: it plays its rendered audio. Right-click > Unfreeze to edit it") };
            inner.label(RichText::new(text).monospace().small().color(c)).hint(tip);
        } else if let Some((_, pc)) = freezing.filter(|f| f.0 == *id) {
            inner.label(RichText::new(format!("FREEZING {pc:.0}%")).monospace().small().color(pal::text_dim()));
            inner.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        } else if let Some((_, pc)) = bouncing.filter(|f| f.0 == *id) {
            inner.label(RichText::new(format!("BOUNCING {pc:.0}%")).monospace().small().color(pal::text_dim()));
            inner.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        } else if t.video_only {
            inner.label(RichText::new("VIDEO ONLY").monospace().small().color(pal::wave())).hint("No sound: only its video shows (the inspector switches it back)");
        }
        inner.horizontal(|ui| {
            if ui.add(egui::Button::new(RichText::new("M").small()).selected(t.mute).min_size(vec2(20.0, 16.0))).hint("Mute (with every selected track, if this is one of them)").clicked() {
                mute = Some(*id);
            }
            if ui.add(egui::Button::new(RichText::new("S").small()).selected(t.solo).min_size(vec2(20.0, 16.0))).hint("Solo (with every selected track, if this is one of them)").clicked() {
                solo = Some(*id);
            }
            if crate::ui::phone::on() {
                return;
            }
            let tip = if n_lanes == 0 { "Automation: show a row under the track to add lanes".to_string() } else { format!("Automation: show this track's {n_lanes} lane(s) under it") };
            let label = if n_lanes == 0 { RichText::new("A").small() } else { RichText::new("A").small().color(pal::accent()) };
            if ui.add(egui::Button::new(label).selected(t.show_auto).min_size(vec2(20.0, 16.0))).hint(tip).clicked() {
                t.show_auto = !t.show_auto;
            }
            ui.spacing_mut().slider_width = (52.0 - indent).max(24.0);
            // (as far as the fader goes, and one set beyond that stays where it is)
            let mut v = auto_vol.unwrap_or(t.volume);
            let tip = if auto_vol.is_some() { "Volume, moved by its automation. Moving it by hand turns that off" } else { "Volume" };
            if ui.add(egui::Slider::new(&mut v, 0.0..=2.0).clamping(egui::SliderClamping::Edits).show_value(false)).hint(tip).changed() {
                t.volume = v;
                by_hand = Some(*id);
            }
            let m = d.meters.get(id).copied().unwrap_or([0.0; 2]);
            super::meter(ui, m, 30.0);
        });
        resp.context_menu(|ui| {
            if ui.button("Rename").clicked() {
                d.renaming = Some((*id, t.name.clone()));
                ui.close();
            }
            ui.menu_button("Color", |ui| {
                for i in 0..super::TRACK_COLOR_COUNT {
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
            ui.menu_button("Automate", |ui| {
                if let Some(x) = super::automation::track_targets(ui, t, &mut filter) {
                    automate = Some(x);
                }
            });
            ui.menu_button("Learn MIDI controller", |ui| {
                ui.label(RichText::new("Pick what to control, then move a knob or fader on your MIDI controller").small().color(pal::text_dim()));
                if let Some(x) = super::automation::track_targets(ui, t, &mut filter) {
                    learn = Some(x);
                }
            });
            ui.separator();
            ui.menu_button("Group", |ui| {
                if ui.button("New group with this track").hint("A group track (a bus with its own effects and fader) with this track inside").clicked() {
                    new_group = Some(*id);
                    ui.close();
                }
                for (gid, name, gdepth) in &groups {
                    // not into itself or a group inside it
                    if own.contains(gid) || parent == Some(*gid) {
                        continue;
                    }
                    if ui.button(format!("{}Move into {name}", "   ".repeat(*gdepth))).clicked() {
                        regroup = Some((*id, Some(*gid)));
                        ui.close();
                    }
                }
                if parent.is_some() && ui.button("Out of the group").clicked() {
                    regroup = Some((*id, None));
                    ui.close();
                }
                if t.kind == TrackKind::Group && ui.button("Ungroup").hint("Delete the group track; its tracks stay, outside it").clicked() {
                    ungroup = Some(*id);
                    ui.close();
                }
            });
            if t.kind != TrackKind::Group {
                ui.separator();
                match frozen.get(id) {
                    Some(stale) => {
                        if *stale && ui.button("Refreeze").hint("Render the track again as it is now").clicked() {
                            freeze_act = Some((*id, true));
                            ui.close();
                        }
                        if ui.button("Unfreeze").hint("Play the instruments and effects live again, to edit them").clicked() {
                            freeze_act = Some((*id, false));
                            ui.close();
                        }
                    }
                    None => {
                        if ui.add_enabled(!busy, egui::Button::new("Freeze")).hint("Render the track (after its effects) and play that instead, to save CPU. The video still follows its notes.").clicked() {
                            freeze_act = Some((*id, true));
                            ui.close();
                        }
                    }
                }
            }
            if in_session && ui.button("Send its sound to the others").hint("For people in the session who don't have its plugins: they hear the track as it sounds here now. Send it again after changes").clicked() {
                send_sound = Some(*id);
                ui.close();
            }
            if t.kind != TrackKind::Group && super::clipnotes::entry(ui, t.kind == TrackKind::Instrument) {
                turn = Some((*id, t.kind == TrackKind::Instrument));
                ui.close();
            }
            ui.add_enabled_ui(!busy, |ui| {
                ui.menu_button("Bounce to audio track", |ui| {
                    ui.label(RichText::new("Render this track onto a new audio track under it").small().color(pal::text_dim()));
                    egui::ComboBox::from_id_salt(ui.scope_id().with("bounce_from")).selected_text(bounce_opts.0.label()).show_ui(ui, |ui| {
                        for f in crate::daw::BounceFrom::ALL {
                            ui.selectable_value(&mut bounce_opts.0, f, f.label());
                        }
                    });
                    ui.checkbox(&mut bounce_opts.1, "Make this track video only").hint("Silence this track but keep its video, so the new audio track takes over its sound");
                    if ui.button("Bounce").clicked() {
                        bounce_act = Some(*id);
                        ui.close();
                    }
                });
            });
            ui.separator();
            if ui.button("Move up").clicked() {
                nudge = Some((*id, false));
                ui.close();
            }
            if ui.button("Move down").hint("Or drag the track's header").clicked() {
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
    if let Some((id, mods)) = pick {
        d.click_track(id, mods);
    }
    if let Some(id) = mute {
        d.toggle_mute(id);
    }
    if let Some(id) = solo {
        d.toggle_solo(id);
    }
    d.auto_ui.filter = filter;
    d.bounce_opts = bounce_opts;
    if let Some(t) = learn {
        let name = super::automation::target_label(&d.project, t);
        d.learn_midi(t, &name);
    }
    if let Some(id) = by_hand {
        d.take_over(crate::daw::automation::Target::TrackVolume(id));
    }
    if let Some(id) = bounce_act {
        d.bounce_track(id, bounce_opts.0, bounce_opts.1);
    }
    if let Some((id, midi)) = turn {
        super::clipnotes::run(d, crate::daw::clipnotes::Take::Track(id), midi);
    }
    if let Some(id) = send_sound {
        d.send_track_sound(id);
    }
    match freeze_act {
        Some((id, true)) => d.freeze_track(id),
        Some((id, false)) => d.unfreeze_track(id),
        None => {}
    }
    if let Some(t) = automate {
        super::automation::add_lane(d, t);
        if let Some(tr) = t.track().and_then(|id| d.project.track_mut(id)) {
            tr.show_auto = true;
        }
    }
    if let Some(id) = new_group {
        d.group_tracks(&[id]);
    }
    if let Some((id, g)) = regroup {
        d.set_track_group(id, g);
    }
    if let Some(g) = ungroup {
        d.ungroup(g);
    }
    // add buttons below the last track
    let y = content_bottom.max(headers.top()) + 6.0;
    if y < headers.bottom() - 24.0 {
        // (wraps onto a second line in a narrow header column)
        let r = Rect::from_min_size(pos2(headers.left() + 8.0, y), vec2(headers.width() - 16.0, 52.0));
        let mut c = child.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Min).with_main_wrap(true)));
        if c.button(if crate::ui::phone::on() { "+ Instr." } else { "+ Instrument" }).hint("Sampler or VST/CLAP instrument track").clicked() {
            d.add_track(TrackKind::Instrument);
        }
        if c.button("+ Audio").clicked() {
            d.add_track(TrackKind::Audio);
        }
        if c.button("+ Group").hint("A group track: put tracks in it (right-click a track > Group) to mix them together through its effects and fader").clicked() {
            match d.selected_track {
                // the selected track goes in it
                Some(sel) if d.project.track(sel).is_some() => {
                    d.group_tracks(&[sel]);
                }
                _ => {
                    d.add_track(TrackKind::Group);
                }
            }
        }
    }
    if let Some((from, to)) = reorder.finish(ui) {
        // dropped before a track: next to it, in its group; after the last one: at the end,
        // outside any group
        let id = shown[from];
        let others: Vec<u64> = shown.iter().copied().filter(|x| *x != id).collect();
        match others.get(to) {
            // (a group can't go inside itself)
            Some(&anchor) if !d.project.contains(id, anchor) => {
                let g = d.project.parent_of(anchor);
                d.move_track(id, anchor, false);
                d.project.set_parent(id, g);
            }
            Some(_) => {}
            None => {
                if let Some(&anchor) = d.project.tracks.iter().map(|t| t.id).filter(|x| *x != id).collect::<Vec<_>>().last() {
                    d.move_track(id, anchor, true);
                    d.project.set_parent(id, None);
                }
            }
        }
    }
    if let Some((id, down)) = nudge {
        // past the next track in the same group
        let g = d.project.parent_of(id);
        let ids: Vec<u64> = d.project.tracks.iter().map(|t| t.id).filter(|x| d.project.parent_of(*x) == g).collect();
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
                (d.pr.top_key, d.pr.edo) = (((lo as f32 + hi as f32) / 2.0 + 12.0).min(127.0), 12);
            }
        }
    }
}

pub fn open_clip_in_editor(app: &mut App, cid: u64) {
    app.daw.finish_clips();
    let Some((_, c)) = app.daw.project.clip(cid) else { return };
    let ClipData::Audio(a) = &c.data else { return };
    let buf = (*a.buf).clone();
    let name = c.name.clone();
    let (video, map) = (a.video.clone(), a.video_map());
    app.editor_open_buffer(buf, &name, crate::app::EditorLink::Clip(cid), video);
    app.video_map = map;
}

/// Zoom a time axis by `factor`, keeping the beat under `px_from_left` in place.
/// How many bars apart marks go so they are at least `min_px` apart: 1, 2, 4, 8… bars.
pub fn every(bar_px: f32, min_px: f32) -> i64 {
    let mut n = 1i64;
    while (n as f32) * bar_px < min_px && n < 1 << 20 {
        n *= 2;
    }
    n
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::DawState;
    use crate::video::model::{Cue, Scene, Transition};
    use egui::{Event, PointerButton, RawInput};

    fn frame(ctx: &egui::Context, d: &mut DawState, t: f64, events: Vec<Event>) -> Rect {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 100.0))), time: Some(t), events, ..Default::default() };
        let r = Rect::from_min_size(pos2(0.0, 10.0), vec2(800.0, SCENE_H));
        let _ = ctx.run_ui(input, |ui| scene_lane(d, ui, r, 0.0, 20.0));
        r
    }

    /// The menu of a track's header turns its clips into notes, and those into clips again.
    #[test]
    fn turned_from_the_header() {
        let mut d = DawState::new();
        let sr = d.engine.sample_rate();
        let buf = crate::audio::AudioBuf::from_channels(vec![(0..sr / 2).map(|i| (i as f32 * 0.05).sin() * 0.5).collect()], sr);
        let track = d.add_track(TrackKind::Audio);
        d.add_audio_clip(Some(track), 0.0, std::sync::Arc::new(buf), "ah", None);
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut menu = |d: &mut DawState, track: u64, entry: &str| {
            let rows = [(track, Rect::from_min_size(pos2(0.0, 40.0), vec2(800.0, 60.0)))];
            let headers = Rect::from_min_size(pos2(0.0, 40.0), vec2(HEADER_W, 700.0));
            let mut step = |d: &mut DawState, events: Vec<Event>| {
                t += 0.5;
                let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 800.0))), time: Some(t), events, ..Default::default() };
                let out = ctx.run_ui(input, |ui| headers_ui(d, ui, headers, &rows, 100.0, 0.0, 0.0, 0.0));
                out.shapes.iter().filter_map(|s| if let egui::Shape::Text(x) = &s.shape { Some((x.galley.text().to_string(), x.pos + x.galley.size() * 0.5)) } else { None }).collect::<Vec<_>>()
            };
            let press = |p, button, pressed| Event::PointerButton { pos: p, button, pressed, modifiers: Default::default() };
            let p = pos2(HEADER_W - 4.0, 94.0);
            step(d, vec![Event::PointerMoved(p)]);
            step(d, vec![press(p, PointerButton::Secondary, true)]);
            step(d, vec![press(p, PointerButton::Secondary, false)]);
            step(d, vec![]);
            let at = step(d, vec![]);
            let q = at.iter().find(|x| x.0 == entry).unwrap_or_else(|| panic!("no {entry} in {at:?}")).1;
            step(d, vec![Event::PointerMoved(q)]);
            step(d, vec![press(q, PointerButton::Primary, true)]);
            step(d, vec![press(q, PointerButton::Primary, false)]);
            step(d, vec![]);
        };
        menu(&mut d, track, "Turn into notes");
        let notes = d.selected_track.unwrap();
        assert!(notes != track && d.project.track(track).unwrap().mute);
        assert_eq!(d.project.track(notes).unwrap().clips[0].played_notes().len(), 1);
        menu(&mut d, notes, "Turn into audio clips");
        let clips = d.selected_track.unwrap();
        assert!(clips != notes && d.project.track(clips).unwrap().kind == TrackKind::Audio);
        assert_eq!(d.project.track(clips).unwrap().clips.len(), 1);
    }

    /// Tracks selected by their headers: M and S on one of them are for all of them.
    #[test]
    fn selected_tracks_switch_together() {
        use egui::Modifiers;
        let mut d = DawState::new();
        while d.project.tracks.len() < 4 {
            d.add_track(TrackKind::Audio);
        }
        let ids: Vec<u64> = d.project.tree(true).into_iter().map(|t| t.0).collect();
        let rows: Vec<(u64, Rect)> = ids.iter().enumerate().map(|(i, id)| (*id, Rect::from_min_size(pos2(0.0, 40.0 + 60.0 * i as f32), vec2(800.0, 60.0)))).collect();
        let headers = Rect::from_min_size(pos2(0.0, 40.0), vec2(HEADER_W, 500.0));
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut step = |d: &mut DawState, events: Vec<Event>| {
            t += 0.5;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))), time: Some(t), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| headers_ui(d, ui, headers, &rows, 40.0 + 60.0 * rows.len() as f32, 0.0, 0.0, 0.0));
            // where the switches are, from their painted letters
            let mut at = Vec::new();
            for s in &out.shapes {
                if let egui::Shape::Text(x) = &s.shape {
                    at.push((x.galley.text().to_string(), x.pos + x.galley.size() * 0.5));
                }
            }
            at
        };
        step(&mut d, vec![]);
        let at = step(&mut d, vec![]);
        let button = |what: &str, row: usize| at.iter().filter(|x| x.0 == what).nth(row).unwrap().1;
        let mut click = |d: &mut DawState, p: egui::Pos2, m: Modifiers| {
            let press = |down: bool| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: down, modifiers: m };
            step(d, vec![Event::ModifiersChanged(m), Event::PointerMoved(p)]);
            step(d, vec![press(true)]);
            step(d, vec![press(false)]);
            step(d, vec![Event::ModifiersChanged(Modifiers::NONE)]);
        };
        let card = |i: usize| pos2(HEADER_W - 4.0, 40.0 + 60.0 * i as f32 + 54.0);
        let mutes = |d: &DawState| ids.iter().map(|t| d.project.track(*t).unwrap().mute).collect::<Vec<_>>();
        let solos = |d: &DawState| ids.iter().map(|t| d.project.track(*t).unwrap().solo).collect::<Vec<_>>();
        // one alone
        click(&mut d, card(0), Modifiers::NONE);
        click(&mut d, button("M", 0), Modifiers::NONE);
        assert_eq!(mutes(&d), [true, false, false, false]);
        // all: they become what the clicked one turns into
        d.select_everything();
        assert_eq!((d.selected_track, d.selected_tracks().len()), (Some(ids[0]), 4));
        click(&mut d, button("M", 2), Modifiers::NONE);
        assert_eq!(mutes(&d), [true; 4]);
        click(&mut d, button("M", 1), Modifiers::NONE);
        assert_eq!(mutes(&d), [false; 4]);
        click(&mut d, button("S", 3), Modifiers::NONE);
        assert_eq!(solos(&d), [true; 4]);
        click(&mut d, button("S", 0), Modifiers::NONE);
        assert_eq!(solos(&d), [false; 4]);
        // Ctrl+click takes one out; a switch on it is then for itself
        click(&mut d, card(1), Modifiers::COMMAND);
        click(&mut d, button("M", 0), Modifiers::NONE);
        assert_eq!(mutes(&d), [true, false, true, true]);
        click(&mut d, button("M", 1), Modifiers::NONE);
        assert_eq!(mutes(&d), [true; 4]);
        // a range, from the main one; a shorter one; a plain click ends it
        click(&mut d, card(3), Modifiers::NONE);
        click(&mut d, card(1), Modifiers::SHIFT);
        assert_eq!(d.selected_tracks(), [ids[3], ids[2], ids[1]]);
        click(&mut d, card(2), Modifiers::SHIFT);
        assert_eq!(d.selected_tracks(), [ids[3], ids[2]]);
        click(&mut d, card(2), Modifiers::NONE);
        assert_eq!(d.selected_tracks(), [ids[2]]);
        // selecting a clip or another track elsewhere ends it, too
        d.select_everything();
        d.select_clips(Vec::new());
        assert_eq!(d.selected_tracks().len(), 1);
        d.select_everything();
        d.selected_track = Some(ids[3]);
        assert_eq!(d.selected_tracks(), [ids[3]]);
    }

    /// A lane under a track: a click on its envelope adds a point, and the arrangement
    /// under it (here a click area drawn first, like the real one) doesn't get the click.
    #[test]
    fn lane_under_track_takes_clicks() {
        use crate::daw::automation::Target;
        let mut d = DawState::new();
        d.snap = 1.0;
        let tid = d.project.tracks[0].id;
        crate::ui::daw::automation::add_lane(&mut d, Target::TrackVolume(tid));
        let lid = d.project.automation.lanes[0].id;
        let rows = [AutoRow { track: tid, lane: Some(lid), depth: 0, rect: Rect::from_min_size(pos2(HEADER_W, 40.0), vec2(600.0, AUTO_H)) }];
        let view = crate::ui::daw::automation::LaneView { view_beat: 0.0, px_per_beat: 20.0, snap: 1.0, own_wheel: false, veil: 1.0 };
        let ctx = egui::Context::default();
        let mut arrangement_clicked = false;
        let mut t = 0.0;
        let mut step = |d: &mut DawState, evs: Vec<Event>, hit: &mut bool| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(820.0, 200.0))), time: Some(t), events: evs, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let area = Rect::from_min_max(pos2(0.0, 30.0), pos2(820.0, 200.0));
                let under = ui.interact(area, ui.scope_id().with("lanes"), Sense::click_and_drag());
                automation_rows(d, ui, &rows, area, 0.0, HEADER_W, view);
                *hit |= under.clicked() || under.drag_started();
            });
        };
        // beat 8 (x = HEADER_W + 160), near the bottom of the envelope
        let p = pos2(HEADER_W + 160.0, 40.0 + AUTO_H - 10.0);
        let press = |down: bool| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: down, modifiers: Default::default() };
        step(&mut d, vec![], &mut arrangement_clicked);
        step(&mut d, vec![Event::PointerMoved(p)], &mut arrangement_clicked);
        step(&mut d, vec![press(true)], &mut arrangement_clicked);
        step(&mut d, vec![press(false)], &mut arrangement_clicked);
        step(&mut d, vec![], &mut arrangement_clicked);
        let pts = &d.project.automation.lanes[0].points;
        assert_eq!(pts.len(), 2, "{pts:?}");
        assert_eq!(pts[1].beat, 8.0);
        assert!(pts[1].value < 0.3, "{}", pts[1].value);
        assert!(!arrangement_clicked, "the arrangement under the lane got the click");
    }

    /// Zoomed far out, an audio clip can be narrower than its two fade handles' margins:
    /// drawing it must not panic (it used to clamp with min > max).
    #[test]
    fn narrow_audio_clip_fades_draw() {
        let a = crate::daw::project::AudioClip { buf: Default::default(), offset: 0, gain: 1.0, path: None, video: None, moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() };
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(RawInput::default(), |ui| {
            let p = ui.painter().clone();
            for w in [0.0, 3.0, 7.8, 8.0, 40.0] {
                let r = Rect::from_min_size(pos2(426.0, 40.0), vec2(w, 30.0));
                let x_of = |b: f64| 426.0 + b as f32 * 2.0;
                draw_fades(&p, r, r.shrink(1.0), 0.0, w as f64 / 2.0, &a, &x_of, Color32::WHITE);
            }
        });
    }

    /// Drag a cue's start to move it; double-click adds a cue; a click picks the scene.
    #[test]
    fn scene_lane_edits_cues() {
        let mut d = DawState::new();
        d.snap = 1.0;
        let (a, b) = (d.project.video.new_id(), d.project.video.new_id());
        d.project.video.scenes.push(Scene::auto(a, "A", &[]));
        d.project.video.scenes.push(Scene::auto(b, "B", &[]));
        d.project.video.cues.push(Cue { id: 99, beat: 8.0, scene: b, transition: Transition::Cut, len: 1.0, ease: Default::default(), lead: false });
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut step = |d: &mut DawState, evs: Vec<Event>| {
            t += 1.0 / 60.0;
            frame(&ctx, d, t, evs);
        };
        let y = 20.0;
        let press = |x: f32, down: bool| Event::PointerButton { pos: pos2(x, y), button: PointerButton::Primary, pressed: down, modifiers: Default::default() };
        step(&mut d, vec![]);
        // 20 px per beat: the cue's start is at x = 160; drag it to beat 12 (x = 240)
        step(&mut d, vec![Event::PointerMoved(pos2(161.0, y))]);
        step(&mut d, vec![press(161.0, true)]);
        for k in 1..=8 {
            step(&mut d, vec![Event::PointerMoved(pos2(161.0 + 80.0 * k as f32 / 8.0, y))]);
        }
        step(&mut d, vec![press(241.0, false)]);
        step(&mut d, vec![]);
        assert_eq!(d.project.video.cues[0].beat, 12.0);
        // a click on the block before it picks scene A
        step(&mut d, vec![Event::PointerMoved(pos2(50.0, y)), press(50.0, true)]);
        step(&mut d, vec![press(50.0, false)]);
        assert_eq!(d.video.scene, Some(a));
        // (a pause, so the next two clicks are a double-click, not a triple)
        for _ in 0..60 {
            step(&mut d, vec![]);
        }
        // double-click at beat 4 adds a cue showing the picked scene
        for _ in 0..2 {
            step(&mut d, vec![Event::PointerMoved(pos2(81.0, y)), press(81.0, true)]);
            step(&mut d, vec![press(81.0, false)]);
        }
        step(&mut d, vec![]);
        let cues: Vec<(f64, u64)> = d.project.video.cues.iter().map(|c| (c.beat, c.scene)).collect();
        assert_eq!(cues, vec![(4.0, a), (12.0, b)]);
    }
}

/// Shade the faded parts of an audio clip and draw the fade curves and their handles.
#[allow(clippy::too_many_arguments)]
fn draw_fades(p: &egui::Painter, r: Rect, inner: Rect, start: f64, len: f64, a: &crate::daw::project::AudioClip, x_of: &impl Fn(f64) -> f32, col: Color32) {
    let shade = pal::fade_shade();
    let line = pal::fade_line();
    for (fade, is_in) in [(a.fade_in, true), (a.fade_out, false)] {
        let fl = fade.len.min(len);
        let (b0, b1) = if is_in { (start, start + fl) } else { (start + len - fl, start + len) };
        if fl > 0.0 {
            let (x0, x1) = (x_of(b0), x_of(b1));
            let steps = ((x1 - x0) / 3.0).clamp(2.0, 64.0) as usize;
            let mut curve = Vec::with_capacity(steps + 1);
            for s in 0..=steps {
                let t = s as f32 / steps as f32;
                let g = fade.gain(if is_in { t } else { 1.0 - t });
                curve.push(pos2(x0 + (x1 - x0) * t, inner.bottom() - g * inner.height()));
            }
            // the silent part above the curve
            for w in curve.windows(2) {
                let poly = vec![pos2(w[0].x, inner.top()), pos2(w[1].x, inner.top()), w[1], w[0]];
                p.add(egui::Shape::convex_polygon(poly, shade, Stroke::NONE));
            }
            p.add(egui::Shape::line(curve, Stroke::new(lw(1.2), line)));
        }
        // the handle
        let hx = if is_in { x_of(start + fl) } else { x_of(start + len - fl) };
        // 4 px inside the clip; a clip narrower than that (zoomed out) gets it in the middle
        let (lo, hi) = (r.left() + 4.0, r.right() - 4.0);
        let hx = if lo <= hi { hx.clamp(lo, hi) } else { r.center().x };
        let h = Rect::from_center_size(pos2(hx, r.top() + 7.0), vec2(7.0, 7.0));
        p.rect_filled(h, cr(1.5), if fl > 0.0 { Color32::WHITE } else { col.gamma_multiply(0.9) });
        p.rect_stroke(h, cr(1.5), Stroke::new(lw(1.0), Color32::BLACK), egui::StrokeKind::Inside);
    }
}

/// Fade lengths and curves of an audio clip, in its context menu.
fn fade_menu(d: &mut crate::daw::DawState, ui: &mut Ui, cid: u64) {
    let Some((_, c)) = d.project.clip(cid) else { return };
    let ClipData::Audio(a) = &c.data else { return };
    let (mut fi, mut fo, len) = (a.fade_in, a.fade_out, c.len);
    let mut changed = false;
    ui.menu_button("Fades", |ui| {
        for (label, f) in [("Fade in", &mut fi), ("Fade out", &mut fo)] {
            ui.horizontal(|ui| {
                ui.add_sized([56.0, 18.0], egui::Label::new(label));
                changed |= ui.add(egui::DragValue::new(&mut f.len).range(0.0..=len).speed(0.01).max_decimals(3).suffix(" beats")).changed();
                ui.label("curve");
                changed |= ui.add(egui::Slider::new(&mut f.curve, -1.0..=1.0).show_value(false)).hint("Left: fast start (logarithmic) · middle: straight · right: slow start (exponential)").changed();
            });
        }
        if ui.button("No fades").clicked() {
            fi = Default::default();
            fo = Default::default();
            changed = true;
        }
        ui.label(RichText::new("Clips that start or end inside their audio get a 4 ms fade anyway, against clicks").small().color(pal::text_dim()));
    });
    if changed {
        if fi.len + fo.len > len {
            fo.len = (len - fi.len).max(0.0);
        }
        if let Some((t, i)) = d.project.find_clip_mut(cid) {
            if let ClipData::Audio(a) = &mut t.clips[i].data {
                a.fade_in = fi;
                a.fade_out = fo;
            }
        }
        d.snap_dirty = true;
    }
}

/// Strip silence (audio clips): threshold, gaps, shortest sound, padding, and how many
/// sounds that finds.
fn strip_menu(d: &mut crate::daw::DawState, ui: &mut Ui, cid: u64) {
    ui.menu_button("Strip silence", |ui| {
        let s = &mut d.strip;
        egui::Grid::new("strip_grid").num_columns(2).show(ui, |ui| {
            ui.label("Threshold");
            ui.add(egui::DragValue::new(&mut s.thresh_db).range(-90.0..=-6.0).speed(0.5).suffix(" dB"));
            ui.end_row();
            ui.label("Shortest gap");
            ui.add(egui::DragValue::new(&mut s.min_gap).range(0.005..=5.0).speed(0.005).suffix(" s"));
            ui.end_row();
            ui.label("Shortest sound");
            ui.add(egui::DragValue::new(&mut s.min_len).range(0.0..=5.0).speed(0.005).suffix(" s"));
            ui.end_row();
            ui.label("Padding (faded)");
            ui.add(egui::DragValue::new(&mut s.pad).range(0.0..=1.0).speed(0.002).suffix(" s"));
            ui.end_row();
        });
        let s = d.strip;
        // (scanning a long clip every frame would be slow: remember the count per clip and settings)
        let shape = d.project.clip(cid).map(|(_, c)| (c.start.to_bits(), c.len.to_bits(), match &c.data { ClipData::Audio(a) => a.offset, _ => 0 })).unwrap_or_default();
        let key = egui::Id::NULL.with(("strip_count", cid, shape, s.thresh_db.to_bits(), s.min_gap.to_bits(), s.min_len.to_bits(), s.pad.to_bits()));
        let found = match ui.data(|m| m.get_temp::<usize>(key)) {
            Some(n) => n,
            None => {
                let n = d.project.clip(cid).map(|(_, c)| crate::daw::edit::sound_ranges(c, &d.project.tempo(), &s).len()).unwrap_or(0);
                ui.data_mut(|m| m.insert_temp(key, n));
                n
            }
        };
        ui.label(RichText::new(format!("{found} sound{} found", if found == 1 { "" } else { "s" })).small().color(pal::text_dim()));
        if ui.add_enabled(found > 0, egui::Button::new(format!("Strip into {found} clips"))).clicked() {
            match d.strip_silence(cid, &s) {
                Ok(n) => d.status = Some(format!("Stripped the silence: {n} clips")),
                Err(e) => d.status = Some(format!("Strip silence: {e}")),
            }
            ui.close();
        }
    });
}
