//! The Session page: clip slots per track (columns) in scene rows, launched on the next quantum.

use super::*;
use crate::daw::project::TrackKind;
use crate::daw::session::{FollowAction, LaunchMode, Quantum, SceneRow};
use crate::ui::HintExt as _;
use crate::daw::DawState;
use egui::{pos2, vec2, Rect, Sense, Stroke};

const COL_W: f32 = 120.0;
const ROW_H: f32 = 30.0;
const SCENE_W: f32 = 130.0;

pub fn view(app: &mut App, ui: &mut Ui) {
    app.daw.fit_slots();
    // for screenshots: each track's first clips copied into slots, once there are clips
    static DEMO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if std::env::var_os("KARVUS_SESSION_DEMO").is_some() && app.daw.project.tracks.iter().any(|t| !t.clips.is_empty()) && !DEMO.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let clips: Vec<u64> = app.daw.project.tracks.iter().flat_map(|t| t.clips.iter().take(2).map(|c| c.id)).collect();
        for c in clips {
            app.daw.clip_to_slot(c, None);
        }
        if let Some(s) = app.daw.project.session.scenes.get_mut(1) {
            s.follow = true;
        }
    }
    page(&mut app.daw, ui);
}

/// The page without the app around it (tests draw it on a bare `DawState`).
pub fn page(d: &mut DawState, ui: &mut Ui) {
    toolbar(d, ui);
    ui.separator();
    egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| grid(d, ui));
}

fn toolbar(d: &mut DawState, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        if !d.windows.is_docked(Win::Session) && ui.button("Dock").hint("Put the Session in the dock under the arrangement (or drag this window's title bar onto the dock's tabs; Pop out there takes it out again)").clicked() {
            d.windows.dock(Win::Session);
        }
        // the Session is in charge: say so, and how to hand back
        let engaged = d.launcher.engaged;
        let back = egui::Button::new(RichText::new("Back to arrangement").color(if engaged { pal::primary_text() } else { pal::text_dim() })).fill(if engaged { pal::primary() } else { pal::bg_raised() });
        if ui.add_enabled(engaged || d.launcher.is_active(), back).hint("While you launch clips here, the arrangement is silent on every track. This stops every session clip now and lets the arrangement play again (stopping the transport does too)").clicked() {
            d.back_to_arrangement();
        }
        if ui.add_enabled(d.launcher.is_active(), egui::Button::new("Stop clips")).hint("Stop every session clip on the next launch point (the arrangement stays silent)").clicked() {
            d.stop_session();
        }
        ui.separator();
        ui.label("Launch on");
        egui::ComboBox::from_id_salt("session_quantum").selected_text(d.project.session.quantum.label()).width(70.0).show_ui(ui, |ui| {
            for q in Quantum::ALL {
                ui.selectable_value(&mut d.project.session.quantum, q, q.label());
            }
        });
        ui.checkbox(&mut d.project.session.follow_on, "Follow actions").hint("Off: clips keep their follow actions but none fire");
        ui.separator();
        let writing = d.launcher.writing.is_some();
        let b = egui::Button::new(RichText::new(if writing { "Writing to arrangement…" } else { "Write to arrangement" }).color(if writing { crate::ui::color::polarity_text(pal::record()) } else { pal::text() })).fill(if writing { pal::record() } else { pal::bg_raised() });
        if ui.add(b).hint("Write what you launch into the arrangement, at the times it plays (stop to finish; one undo step). On the tracks that played, it replaces what was there over that time").clicked() {
            d.toggle_session_take();
        }
        ui.menu_button("From arrangement", |ui| {
            let mut made = None;
            if ui.add_enabled(!d.project.markers.is_empty(), egui::Button::new("A scene per marker")).hint("Each stretch between markers becomes a scene: per track, its notes as one clip, or the audio clip playing there").clicked() {
                made = Some(d.scenes_from_arrangement(true, 0));
            }
            for bars in [1u32, 2, 4, 8] {
                if ui.button(format!("A scene every {bars} bar{}", if bars == 1 { "" } else { "s" })).clicked() {
                    made = Some(d.scenes_from_arrangement(false, bars));
                }
            }
            ui.separator();
            let sel = d.selected_clips();
            if ui.add_enabled(!sel.is_empty(), egui::Button::new(format!("Selected clips into a new scene ({})", sel.len()))).clicked() {
                if let Some(r) = d.send_to_session(&sel) {
                    d.status = Some(format!("Put {} clip(s) in scene {}", sel.len(), r + 1));
                }
                ui.close();
            }
            if let Some(n) = made {
                d.status = Some(if n == 0 { "Nothing in the arrangement to make scenes from".into() } else { format!("Made {n} scene(s) from the arrangement") });
                ui.close();
            }
        });
        if ui.button("+ Scene").clicked() {
            let n = d.project.session.scenes.len() + 1;
            d.project.session.scenes.push(SceneRow { name: format!("Scene {n}"), ..Default::default() });
            d.fit_slots();
        }
    });
}

fn tracks(d: &DawState) -> Vec<(u64, String, Color32, TrackKind)> {
    d.project.tree(false).into_iter().filter_map(|(id, _)| d.project.track(id)).filter(|t| t.kind != TrackKind::Group).map(|t| (t.id, t.name.clone(), track_color(t.color), t.kind)).collect()
}

fn grid(d: &mut DawState, ui: &mut Ui) {
    let cols = tracks(d);
    let rows = d.project.session.scenes.len();
    let now = d.position_beats();
    let blink = (ui.input(|i| i.time) * 4.0).floor() as i64 % 2 == 0;
    if d.launcher.is_active() {
        ui.ctx().request_repaint();
    }
    let size = vec2(SCENE_W + cols.len() as f32 * COL_W + 8.0, (rows as f32 + 2.0) * ROW_H + 28.0);
    let (area, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter_at(area);
    let origin = area.min;
    let cell = |c: usize, r: usize| Rect::from_min_size(origin + vec2(SCENE_W + c as f32 * COL_W, (r + 1) as f32 * ROW_H), vec2(COL_W, ROW_H)).shrink(2.0);
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let (alt, copy) = ui.input(|i| (i.modifiers.alt, i.modifiers.command));
    // an arrangement clip being dragged over here (the arrangement drops it, see arrange.rs)
    let clip_dragging = d.clip_drag.as_ref().is_some_and(|c| c.kind == crate::daw::ClipDragKind::Move);
    let dnd = egui::DragAndDrop::has_any_payload(ui.ctx());
    let clip = ui.clip_rect();
    d.session_slots = (ui.ctx().cumulative_pass_nr(), Vec::new());
    // header: track names
    for (c, (_, name, col, _)) in cols.iter().enumerate() {
        let r = Rect::from_min_size(origin + vec2(SCENE_W + c as f32 * COL_W, 0.0), vec2(COL_W, ROW_H)).shrink(2.0);
        p.rect_filled(r, cr(3.0), col.gamma_multiply(0.35));
        p.rect_filled(Rect::from_min_size(r.min, vec2(r.width(), 3.0)), cr(1.0), *col);
        p.text(r.left_center() + vec2(6.0, 1.0), egui::Align2::LEFT_CENTER, name, fid(13.0), pal::text());
    }
    let mut action: Option<Box<dyn FnOnce(&mut DawState)>> = None;
    // scenes
    for r in 0..rows {
        let sr = Rect::from_min_size(origin + vec2(0.0, (r + 1) as f32 * ROW_H), vec2(SCENE_W, ROW_H)).shrink(2.0);
        let id = ui.scope_id().with(("scene", r));
        let resp = ui.interact(sr, id, Sense::click());
        p.rect_filled(sr, cr(3.0), if resp.hovered() { pal::bg_raised() } else { pal::bg() });
        play_icon(&p, Rect::from_center_size(sr.left_center() + vec2(12.0, 0.0), vec2(10.0, 10.0)), pal::text_dim());
        let sc = &d.project.session.scenes[r];
        let label = if sc.follow { format!("{}  → {:.0}", sc.name, sc.follow_beats) } else { sc.name.clone() };
        p.text(sr.left_center() + vec2(24.0, 0.0), egui::Align2::LEFT_CENTER, label, fid(13.0), pal::text());
        let resp = resp.hint("Launch the scene: every track plays its clip in this row (empty slots stop their track). Right-click: rename, follow, copy to the arrangement");
        if resp.clicked() {
            action = Some(Box::new(move |d: &mut DawState| d.launch_scene(r)));
        }
        resp.context_menu(|ui| scene_menu(d, ui, r));
    }
    // slots
    for (c, (tid, _, col, kind)) in cols.iter().enumerate() {
        let tid = *tid;
        let playing = d.launcher.playing.get(&tid).copied();
        let queued = d.launcher.queued.get(&tid).copied();
        for r in 0..rows {
            let rect = cell(c, r);
            if clip.intersects(rect) {
                d.session_slots.1.push((rect.intersect(clip), tid, r));
            }
            let id = ui.scope_id().with(("slot", tid, r));
            let resp = ui.interact(rect, id, Sense::click_and_drag());
            let slot = d.project.track(tid).and_then(|t| t.slots.get(r)?.as_ref()).map(|s| (s.clip.name.clone(), s.clip.id, s.clip.is_midi(), s.s.mode));
            let is_playing = playing.is_some_and(|p| p.slot == r);
            let is_queued = queued.is_some_and(|q| q.slot == Some(r));
            let icon = Rect::from_center_size(rect.left_center() + vec2(11.0, 0.0), vec2(10.0, 10.0));
            match &slot {
                Some((name, _, _, _)) => {
                    let fill = if is_playing { *col } else { col.gamma_multiply(if resp.hovered() { 0.7 } else { 0.5 }) };
                    p.rect_filled(rect, cr(3.0), fill);
                    if is_playing {
                        let prog = d.launcher.progress(&d.project, tid, now).map(|x| x.1).unwrap_or(0.0);
                        pie(&p, icon.center(), 6.0, prog, Color32::WHITE);
                    } else {
                        play_icon(&p, icon, if is_queued && blink { pal::accent() } else { Color32::WHITE });
                    }
                    let text = crate::ui::color::polarity_text(fill);
                    p.text(rect.left_center() + vec2(22.0, 0.0), egui::Align2::LEFT_CENTER, name, fid(12.0), text);
                    if is_queued {
                        p.rect_stroke(rect, cr(3.0), Stroke::new(if blink { 2.0 } else { 1.0 }, pal::accent()), egui::StrokeKind::Inside);
                    }
                    if d.selected_clip == Some(slot.as_ref().map_or(0, |s| s.1)) {
                        p.rect_stroke(rect, cr(3.0), Stroke::new(lw(1.0), pal::text()), egui::StrokeKind::Inside);
                    }
                }
                None => {
                    p.rect_filled(rect, cr(3.0), if resp.hovered() { pal::bg_raised() } else { pal::bg() });
                    if playing.is_some() || queued.is_some_and(|q| q.slot.is_some()) {
                        // an empty slot is a stop button for a track that plays
                        let s = Rect::from_center_size(rect.center(), vec2(8.0, 8.0));
                        p.rect_filled(s, cr(1.0), pal::text_dim().gamma_multiply(0.5));
                    }
                }
            }
            // something dragged over this slot: show where it lands
            let over = pointer.is_some_and(|q| rect.contains(q));
            if over && (clip_dragging || dnd) {
                p.rect_stroke(rect.expand(1.0), cr(3.0), Stroke::new(lw(2.0), pal::accent()), egui::StrokeKind::Outside);
            }
            // Gate / Repeat clips and the play triangle launch on press (on time); the rest of a
            // clip launches on click, so it can be dragged instead
            let gate = slot.as_ref().is_some_and(|s| matches!(s.3, LaunchMode::Gate | LaunchMode::Repeat));
            let pressed_here = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) && !alt;
            let on_icon = ui.input(|i| i.pointer.press_origin()).is_some_and(|o| o.x < rect.left() + 22.0);
            if slot.is_some() {
                if (pressed_here && (gate || on_icon)) || (resp.clicked() && !alt && !gate && !on_icon) {
                    let cid = slot.as_ref().map_or(0, |s| s.1);
                    action = Some(Box::new(move |d: &mut DawState| {
                        d.launch_slot(tid, r);
                        d.launcher.held.push((tid, r));
                        d.selected_track = Some(tid);
                        d.selected_clip = Some(cid);
                    }));
                }
            } else if resp.clicked() && !alt && (playing.is_some() || queued.is_some()) {
                action = Some(Box::new(move |d: &mut DawState| d.stop_track_clip(tid)));
            }
            if resp.clicked() && alt {
                action = Some(Box::new(move |d: &mut DawState| d.cancel_launch(tid)));
            }
            if resp.double_clicked() {
                match slot {
                    Some((_, cid, true, _)) => {
                        action = Some(Box::new(move |d: &mut DawState| {
                            d.selected_track = Some(tid);
                            d.selected_clip = Some(cid);
                            d.show(Win::PianoRoll);
                        }))
                    }
                    None if *kind == TrackKind::Instrument => {
                        action = Some(Box::new(move |d: &mut DawState| {
                            d.push_undo();
                            if let Some(cid) = d.new_slot_clip(tid, r) {
                                d.selected_track = Some(tid);
                                d.selected_clip = Some(cid);
                                d.show(Win::PianoRoll);
                            }
                        }))
                    }
                    _ => {}
                }
            }
            // drag a clip to another slot (Ctrl: a copy) or onto the arrangement
            if slot.is_some() && resp.drag_started() && !gate {
                egui::DragAndDrop::set_payload(ui.ctx(), SlotDrag(tid, r));
            }
            if resp.dragged() && egui::DragAndDrop::has_payload_of_type::<SlotDrag>(ui.ctx()) {
                if let (Some(q), Some((name, ..))) = (pointer, &slot) {
                    let layer = egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with("slot_drag"));
                    let lp = ui.ctx().layer_painter(layer);
                    let rr = Rect::from_min_size(q + vec2(8.0, 4.0), vec2(COL_W - 4.0, ROW_H - 4.0));
                    lp.rect_filled(rr, cr(3.0), col.gamma_multiply(0.8));
                    lp.text(rr.left_center() + vec2(8.0, 0.0), egui::Align2::LEFT_CENTER, if copy { format!("+ {name}") } else { name.clone() }, fid(12.0), pal::text());
                }
            }
            if let Some(from) = crate::ui::widgets::dropped::<SlotDrag>(&resp) {
                let from = (from.0, from.1);
                action = Some(Box::new(move |d: &mut DawState| {
                    d.move_slot(from, (tid, r), copy);
                }));
            }
            if let Some(path) = crate::ui::widgets::dropped::<std::path::PathBuf>(&resp) {
                let path = (*path).clone();
                action = Some(Box::new(move |d: &mut DawState| {
                    if let Err(e) = d.file_to_slot(&path, tid, r) {
                        d.status = Some(e);
                    }
                }));
            }
            if let Some(s) = crate::ui::widgets::dropped::<crate::daw::samples::SampleDrag>(&resp) {
                let id = s.0;
                action = Some(Box::new(move |d: &mut DawState| {
                    if !d.sample_to_slot(id, tid, r) {
                        d.status = Some("Samples go on audio tracks (or into a sampler)".into());
                    }
                }));
            }
            if let Some(pd) = crate::ui::widgets::dropped::<crate::daw::PatternDrag>(&resp) {
                let pat = pd.0;
                action = Some(Box::new(move |d: &mut DawState| {
                    if !d.pattern_to_slot(pat, tid, r) {
                        d.status = Some("Patterns go on instrument tracks".into());
                    }
                }));
            }
            let resp = match &slot {
                Some((_, _, _, mode)) => resp.hint(format!("Click: launch ({}). Drag: move it (Ctrl: copy), also onto the arrangement. Alt+click: take back a launch that hasn't started. Double-click: edit the notes. Right-click: settings", mode.label())),
                None if *kind == TrackKind::Instrument => resp.hint("Empty slot: drop a clip from the arrangement, a pattern, a MIDI file, or double-click for a new MIDI clip. Click stops the track. Right-click: more"),
                None => resp.hint("Empty slot: drop a clip from the arrangement or an audio file from the browser. Click stops the track. Right-click: more"),
            };
            resp.context_menu(|ui| slot_menu(d, ui, tid, r, *kind));
        }
        // stop button under the column
        let sr = cell(c, rows);
        let id = ui.scope_id().with(("stop", tid));
        let resp = ui.interact(sr, id, Sense::click());
        p.rect_filled(sr, cr(3.0), if resp.hovered() { pal::bg_raised() } else { pal::bg() });
        p.rect_filled(Rect::from_center_size(sr.center(), vec2(9.0, 9.0)), cr(1.0), if playing.is_some() { pal::text() } else { pal::text_dim() });
        if resp.hint("Stop this track's clip on the next launch point").clicked() {
            action = Some(Box::new(move |d: &mut DawState| d.stop_track_clip(tid)));
        }
    }
    // Gate / Repeat: the button let go
    if !ui.input(|i| i.pointer.primary_down()) && !d.launcher.held.is_empty() {
        for (t, r) in d.launcher.held.clone() {
            d.release_slot(t, r);
        }
    }
    if let Some(a) = action {
        a(d);
    }
    let tip = if cols.is_empty() {
        "Add a track to get clip slots"
    } else if d.project.tracks.iter().all(|t| t.slots.iter().all(|s| s.is_none())) {
        "Drag clips here from the arrangement (or right-click them: Send to Session), patterns from Patterns, files from the browser; double-click a slot for a new MIDI clip; or From arrangement above"
    } else {
        ""
    };
    p.text(pos2(area.left() + 6.0, cell(0, rows).bottom() + 12.0), egui::Align2::LEFT_CENTER, tip, fid(12.0), pal::text_dim());
}

/// A session clip being dragged: (track, row).
#[derive(Clone, Copy)]
pub struct SlotDrag(pub u64, pub usize);

fn play_icon(p: &egui::Painter, r: Rect, c: Color32) {
    p.add(egui::Shape::convex_polygon(vec![r.left_top(), pos2(r.right(), r.center().y), r.left_bottom()], c, Stroke::NONE));
}

/// How far through the loop: a filled wedge.
fn pie(p: &egui::Painter, c: egui::Pos2, r: f32, t: f32, col: Color32) {
    p.circle_stroke(c, r, Stroke::new(lw(1.0), col));
    let n = (t * 24.0).ceil().max(1.0) as usize;
    let mut pts = vec![c];
    for k in 0..=n {
        let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * t * k as f32 / n as f32;
        pts.push(c + vec2(a.cos(), a.sin()) * r);
    }
    if t > 0.01 {
        p.add(egui::Shape::convex_polygon(pts, col, Stroke::NONE));
    }
}

fn scene_menu(d: &mut DawState, ui: &mut Ui, r: usize) {
    let n = d.project.session.scenes.len();
    let sc = &mut d.project.session.scenes[r];
    ui.horizontal(|ui| {
        ui.label("Name");
        ui.text_edit_singleline(&mut sc.name);
    });
    ui.checkbox(&mut sc.follow, "Then the next scene").hint("After the time below, the next scene launches by itself");
    ui.add_enabled(sc.follow, egui::DragValue::new(&mut sc.follow_beats).range(1.0..=1024.0).speed(1.0).suffix(" beats"));
    ui.separator();
    if ui.button("Copy to the arrangement (at the playhead)").clicked() {
        let at = d.position_beats();
        d.push_undo();
        let k = d.scene_to_arrangement(r, at);
        d.status = Some(format!("Copied {k} clip(s) to the arrangement"));
        ui.close();
    }
    if ui.button("Insert a scene above").clicked() {
        d.project.session.scenes.insert(r, SceneRow { name: format!("Scene {}", n + 1), ..Default::default() });
        for t in d.project.tracks.iter_mut().filter(|t| !t.slots.is_empty()) {
            t.slots.insert(r.min(t.slots.len()), None);
        }
        d.fit_slots();
        ui.close();
    }
    if ui.button("Duplicate").clicked() {
        let mut s = d.project.session.scenes[r].clone();
        s.name = format!("{} copy", s.name);
        d.project.session.scenes.insert(r + 1, s);
        let ids: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
        for tid in ids {
            let copy = d.project.track(tid).and_then(|t| t.slots.get(r).cloned()).flatten();
            let copy = copy.map(|mut s| {
                s.clip = d.fresh_clip(&s.clip);
                s.clip.id = d.project.new_id();
                s
            });
            if let Some(t) = d.project.track_mut(tid) {
                if t.slots.len() > r {
                    t.slots.insert(r + 1, copy);
                }
            }
        }
        d.fit_slots();
        ui.close();
    }
    if ui.add_enabled(n > 1, egui::Button::new("Delete the scene")).clicked() {
        d.project.session.scenes.remove(r);
        for t in d.project.tracks.iter_mut() {
            if r < t.slots.len() {
                t.slots.remove(r);
            }
        }
        d.back_to_arrangement();
        ui.close();
    }
}

fn slot_menu(d: &mut DawState, ui: &mut Ui, tid: u64, r: usize, kind: TrackKind) {
    let has = d.project.track(tid).and_then(|t| t.slots.get(r)?.as_ref()).is_some();
    if !has {
        if kind == TrackKind::Instrument && ui.button("New MIDI clip").clicked() {
            if let Some(cid) = d.new_slot_clip(tid, r) {
                d.selected_track = Some(tid);
                d.selected_clip = Some(cid);
                d.show(Win::PianoRoll);
            }
            ui.close();
        }
        let sel = d.selected_clip.filter(|c| d.project.track(tid).is_some_and(|t| t.clips.iter().any(|x| x.id == *c)));
        if ui.add_enabled(sel.is_some(), egui::Button::new("Copy the selected clip here")).hint("The clip selected in this track's arrangement").clicked() {
            if let Some(c) = sel {
                d.clip_to_slot(c, Some(r));
            }
            ui.close();
        }
        let cb = d.clip_clipboard.iter().find(|c| c.track == tid).or(d.clip_clipboard.first()).map(|c| c.clip.clone());
        let fits = cb.as_ref().is_some_and(|c| c.is_midi() == (kind == TrackKind::Instrument) || !c.is_midi() && kind == TrackKind::Audio);
        if ui.add_enabled(fits, egui::Button::new("Paste clip")).clicked() {
            if let Some(c) = cb {
                let mut k = d.fresh_clip(&c);
                k.id = d.project.new_id();
                k.start = 0.0;
                if let Some(t) = d.project.track_mut(tid) {
                    if let Some(s) = t.slots.get_mut(r) {
                        *s = Some(crate::daw::session::SlotClip { clip: k, s: Default::default(), auto: Vec::new() });
                    }
                }
            }
            ui.close();
        }
        return;
    }
    if let Some(cid) = d.project.track(tid).and_then(|t| t.slots.get(r)?.as_ref()).map(|s| s.clip.id) {
        if super::clipshift::menu(d, &[cid], cid, ui) {
            ui.close();
            return;
        }
    }
    let at = d.position_beats();
    let mut delete = false;
    let mut to_arr = false;
    let bar = d.project.beats_per_bar.max(1) as f64;
    let scenes: Vec<String> = d.project.session.scenes.iter().map(|s| s.name.clone()).collect();
    // the automation that plays along
    let autos: Vec<(usize, String)> = d.project.track(tid).and_then(|t| t.slots.get(r)?.as_ref()).map(|s| {
        s.auto.iter().enumerate().filter_map(|(i, a)| Some((i, format!("{}: {}", super::automation::target_label(&d.project, a.target), d.project.automation.pattern(a.pattern)?.name)))).collect()
    }).unwrap_or_default();
    let mut drop_auto = None;
    for (i, name) in &autos {
        ui.horizontal(|ui| {
            ui.label(RichText::new(name).small());
            if ui.small_button("×").hint("Stop this automation from playing with the clip").clicked() {
                drop_auto = Some(*i);
            }
        });
    }
    let Some(s) = d.project.track_mut(tid).and_then(|t| t.slots.get_mut(r)?.as_mut()) else { return };
    if let Some(i) = drop_auto {
        s.auto.remove(i);
        d.snap_dirty = true;
    }
    ui.horizontal(|ui| {
        ui.label("Name");
        ui.text_edit_singleline(&mut s.clip.name);
    });
    ui.horizontal(|ui| {
        ui.label("Length");
        ui.add(egui::DragValue::new(&mut s.clip.len).range(0.25..=1024.0).speed(0.25).suffix(" beats"));
        if ui.small_button("1 bar").clicked() {
            s.clip.len = bar;
        }
    });
    ui.horizontal(|ui| {
        ui.label("Launch");
        for m in LaunchMode::ALL {
            ui.selectable_value(&mut s.s.mode, m, m.label()).hint(match m {
                LaunchMode::Trigger => "A click starts it",
                LaunchMode::Gate => "Plays while the button is held",
                LaunchMode::Toggle => "A click starts it, the next stops it",
                LaunchMode::Repeat => "Starts again on every launch point while held",
            });
        }
    });
    ui.horizontal(|ui| {
        ui.label("On");
        let label = s.s.quantum.map(|q| q.label()).unwrap_or("Session's");
        egui::ComboBox::from_id_salt(("slot_q", tid, r)).selected_text(label).width(80.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut s.s.quantum, None, "Session's");
            for q in Quantum::ALL {
                ui.selectable_value(&mut s.s.quantum, Some(q), q.label());
            }
        });
        ui.checkbox(&mut s.s.legato, "Legato").hint("Take over from the clip it replaces at the same point in the loop, instead of from the start");
    });
    ui.separator();
    ui.label(RichText::new("Follow action").strong());
    let follow = |ui: &mut Ui, v: &mut FollowAction, salt: &str| {
        egui::ComboBox::from_id_salt((salt, tid, r)).selected_text(v.label()).width(110.0).show_ui(ui, |ui| {
            for a in FollowAction::ALL {
                ui.selectable_value(v, a, a.label());
            }
        });
    };
    ui.horizontal(|ui| {
        follow(ui, &mut s.s.follow_a, "fa");
        let mut a = s.s.chance_a as f32;
        if ui.add(egui::DragValue::new(&mut a).range(0.0..=100.0).suffix("%")).changed() {
            s.s.chance_a = a.round() as u8;
        }
        ui.label("else");
        follow(ui, &mut s.s.follow_b, "fb");
    });
    ui.horizontal(|ui| {
        ui.label("after");
        let mut beats = s.s.follow_beats;
        if ui.add(egui::DragValue::new(&mut beats).range(0.0..=1024.0).speed(0.25).custom_formatter(|v, _| if v <= 0.0 { "one pass".into() } else { format!("{v} beats") })).changed() {
            s.s.follow_beats = beats.max(0.0);
        }
        ui.checkbox(&mut s.s.bypass, "Hold").hint("Keep the follow actions but don't fire them");
    });
    if s.s.follow_a == FollowAction::Jump || s.s.follow_b == FollowAction::Jump {
        egui::ComboBox::from_id_salt(("jump", tid, r)).selected_text(scenes.get(s.s.jump).cloned().unwrap_or_default()).show_ui(ui, |ui| {
            for (i, n) in scenes.iter().enumerate() {
                ui.selectable_value(&mut s.s.jump, i, n);
            }
        });
    }
    ui.separator();
    if ui.button("Copy to the arrangement (at the playhead)").clicked() {
        to_arr = true;
        ui.close();
    }
    if ui.button("Delete").clicked() {
        delete = true;
        ui.close();
    }
    if to_arr {
        if let Some(c) = d.project.track(tid).and_then(|t| t.slots.get(r)?.as_ref()).map(|s| s.clip.clone()) {
            d.push_undo();
            let mut k = d.fresh_clip(&c);
            k.id = d.project.new_id();
            k.start = at;
            if let Some(t) = d.project.track_mut(tid) {
                t.clips.push(k);
            }
            d.snap_dirty = true;
        }
    }
    if delete {
        if let Some(t) = d.project.track_mut(tid) {
            if let Some(x) = t.slots.get_mut(r) {
                *x = None;
            }
        }
        if d.launcher.playing.get(&tid).is_some_and(|p| p.slot == r) {
            d.stop_track_clip(tid);
        }
        d.snap_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    fn frame(ctx: &egui::Context, d: &mut DawState, t: &mut f64, events: Vec<Event>) -> Vec<(String, egui::Pos2)> {
        *t += 1.0 / 60.0;
        let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 600.0))), time: Some(*t), events, ..Default::default() };
        let out = ctx.run_ui(input, |ui| page(d, ui));
        out.shapes.iter().filter_map(|cs| if let egui::Shape::Text(ts) = &cs.shape { Some((ts.galley.text().to_string(), ts.visual_bounding_rect().center())) } else { None }).collect()
    }

    fn at(labels: &[(String, egui::Pos2)], name: &str) -> egui::Pos2 {
        labels.iter().find(|(l, _)| l == name).unwrap_or_else(|| panic!("no {name:?} in {:?}", labels.iter().map(|l| &l.0).collect::<Vec<_>>())).1
    }

    fn click(ctx: &egui::Context, d: &mut DawState, t: &mut f64, p: egui::Pos2, button: PointerButton, modifiers: Modifiers) -> Vec<(String, egui::Pos2)> {
        frame(ctx, d, t, vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(p)]);
        frame(ctx, d, t, vec![Event::PointerButton { pos: p, button, pressed: true, modifiers }]);
        frame(ctx, d, t, vec![Event::PointerButton { pos: p, button, pressed: false, modifiers }]);
        frame(ctx, d, t, vec![Event::ModifiersChanged(Modifiers::NONE)])
    }

    #[test]
    fn slots_launch_cancel_and_edit() {
        let mut d = DawState::new();
        let tid = d.project.add_track(TrackKind::Instrument, "Lead");
        d.fit_slots();
        d.new_slot_clip(tid, 0).unwrap();
        d.new_slot_clip(tid, 1).unwrap();
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let l = frame(&ctx, &mut d, &mut t, vec![]);
        let (one, two) = (at(&l, "Lead 1"), at(&l, "Lead 2"));
        // a click launches (stopped: right away, and the transport starts)
        click(&ctx, &mut d, &mut t, one, PointerButton::Primary, Modifiers::NONE);
        assert_eq!(d.launcher.queued.get(&tid).map(|q| q.slot), Some(Some(0)));
        // Alt+click takes a launch back
        click(&ctx, &mut d, &mut t, two, PointerButton::Primary, Modifiers::NONE);
        assert_eq!(d.launcher.queued[&tid].slot, Some(1));
        click(&ctx, &mut d, &mut t, two, PointerButton::Primary, Modifiers::ALT);
        assert!(d.launcher.queued.is_empty());
        // right-click: the clip's settings
        let l = click(&ctx, &mut d, &mut t, one, PointerButton::Secondary, Modifiers::NONE);
        click(&ctx, &mut d, &mut t, at(&l, "Legato"), PointerButton::Primary, Modifiers::NONE);
        assert!(d.project.track(tid).unwrap().slots[0].as_ref().unwrap().s.legato);
        // the scene launches every track with slots
        let l = frame(&ctx, &mut d, &mut t, vec![Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        click(&ctx, &mut d, &mut t, at(&l, "Scene 2"), PointerButton::Primary, Modifiers::NONE);
        assert_eq!(d.launcher.queued[&tid].slot, Some(1));
        assert!(d.launcher.engaged, "the Session is in charge: the arrangement is silent");
        // drag a clip to an empty slot: it moves (no launch)
        d.launcher.queued.clear();
        let empty = egui::pos2(one.x, at(&l, "Scene 4").y);
        frame(&ctx, &mut d, &mut t, vec![Event::PointerMoved(one)]);
        frame(&ctx, &mut d, &mut t, vec![Event::PointerButton { pos: one, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        for k in 1..=6 {
            let q = one + (empty - one) * (k as f32 / 6.0);
            frame(&ctx, &mut d, &mut t, vec![Event::PointerMoved(q)]);
        }
        frame(&ctx, &mut d, &mut t, vec![Event::PointerButton { pos: empty, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        frame(&ctx, &mut d, &mut t, vec![]);
        let names = |d: &DawState| d.project.track(tid).unwrap().slots.iter().map(|s| s.as_ref().map(|s| s.clip.name.clone())).collect::<Vec<_>>();
        assert_eq!(names(&d)[..4], [None, Some("Lead 2".into()), None, Some("Lead 1".into())]);
        assert!(d.launcher.queued.is_empty(), "a drag doesn't launch");
        // double-click an empty slot: a new MIDI clip
        let p = egui::pos2(one.x, at(&l, "Scene 6").y);
        t += 1.0; // (the earlier clicks would make it a triple click)
        frame(&ctx, &mut d, &mut t, vec![Event::PointerMoved(p)]);
        for _ in 0..2 {
            frame(&ctx, &mut d, &mut t, vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            frame(&ctx, &mut d, &mut t, vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        }
        assert!(names(&d)[5].is_some(), "{:?}", names(&d));
        d.engine.shared.stop();
    }
}
