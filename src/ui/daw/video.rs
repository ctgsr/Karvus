//! Video windows: the live preview, and the video editor (track video and effects,
//! scenes with their grid, cues). Rendering lives in the Render window.

use super::track_color;
use crate::app::App;
use crate::daw::project::{ClipData, TrackKind};
use crate::daw::DawState;
use crate::ui::theme::*;
use crate::ui::widgets;
use crate::video::fx::{VideoFx, VideoFxType};
use crate::video::media::Image;
use crate::video::model::*;
use crate::video::snap::VideoSnap;
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Ui};

// ---------------------------------------------------------------- preview

pub fn preview(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    let snap = VideoSnap::build(&d.project);
    let t = d.project.beats_to_secs(d.position_beats());
    let avail = ui.available_size() - vec2(0.0, 22.0);
    let aspect = snap.width as f32 / snap.height as f32;
    let size = if avail.x / avail.y.max(1.0) > aspect { vec2(avail.y * aspect, avail.y) } else { vec2(avail.x, avail.x / aspect) };
    let size = size.max(vec2(32.0, 18.0));
    let ppp = ui.ctx().pixels_per_point();
    let pw = ((size.x * ppp) as u32).clamp(32, 1280) & !1;
    let ph = ((pw as f32 / aspect) as u32).max(2) & !1;
    let img = match d.video.frame.take() {
        Some(i) if i.w == pw && i.h == ph => i,
        _ => Image::new(pw, ph),
    };
    let mut img = img;
    let cache = d.video_cache.clone();
    let get = |p: &std::path::Path| Some(cache.preview(p));
    crate::video::compose::render(&snap, t, &mut img, &get);
    let ci = egui::ColorImage::from_rgba_unmultiplied([pw as usize, ph as usize], &img.px);
    match &mut d.video.tex {
        Some(tex) => tex.set(ci, egui::TextureOptions::LINEAR),
        None => d.video.tex = Some(ui.ctx().load_texture("video_preview", ci, egui::TextureOptions::LINEAR)),
    }
    d.video.frame = Some(img);
    ui.vertical_centered(|ui| {
        if let Some(tex) = &d.video.tex {
            ui.image((tex.id(), size));
        }
    });
    // status: scene and decoding
    let (_, cur, tr, p) = snap.scene_at(t);
    let mut status = format!("{}  ·  {}×{} @ {} fps", snap.scenes[cur].name, snap.width, snap.height, snap.fps);
    if p < 1.0 {
        status += &format!("  ·  {} {:.0}%", tr.label(), p * 100.0);
    }
    let mut busy = false;
    for path in snap.paths() {
        let s = cache.preview(&path);
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if let Some(e) = s.error() {
            status += &format!("  ·  {name}: {e}");
        } else if !s.done() {
            busy = true;
            let total = (s.duration() * s.fps()).max(1.0);
            status += &format!("  ·  decoding {name} {:.0}%", (s.frame_count() as f64 / total * 100.0).min(100.0));
        }
    }
    if snap.layers.is_empty() {
        status = "No video yet: load a video file into a sampler, or import one as an audio clip".into();
    }
    ui.label(RichText::new(status).small().color(TEXT_DIM));
    if busy {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------- editor

pub fn editor(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (i, l) in ["Track", "Scenes", "Cues"].iter().enumerate() {
            if ui.add(egui::Button::new(*l).selected(d.video.page == i).min_size(vec2(70.0, 22.0))).clicked() {
                d.video.page = i;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Preview").on_hover_text("Show the picture").clicked() {
                d.show(crate::daw::Win::Preview);
            }
        });
    });
    ui.add_space(2.0);
    ui.separator();
    egui::ScrollArea::vertical().id_salt(("vid_page", d.video.page)).auto_shrink([false, false]).show(ui, |ui| match d.video.page {
        0 => track_panel(d, ui),
        1 => scenes_panel(d, ui),
        _ => cues_panel(d, ui),
    });
}

fn enum_combo<T: Copy + PartialEq>(ui: &mut Ui, id: &str, v: &mut T, all: &[T], label: fn(T) -> &'static str) {
    egui::ComboBox::from_id_salt(id).selected_text(label(*v)).width(180.0).show_ui(ui, |ui| {
        for x in all {
            ui.selectable_value(v, *x, label(*x));
        }
    });
}

fn dim(t: impl Into<String>) -> RichText {
    RichText::new(t.into()).color(TEXT_DIM)
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

fn pick_video() -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().add_filter("Video", &crate::video::VIDEO_EXT).pick_file()
}

fn track_panel(d: &mut DawState, ui: &mut Ui) {
    // which track: defaults to the one selected in the arrangement
    let tracks: Vec<(u64, String, usize)> = d.project.tracks.iter().map(|t| (t.id, t.name.clone(), t.color)).collect();
    if d.selected_track.is_none_or(|t| !tracks.iter().any(|x| x.0 == t)) {
        d.selected_track = tracks.first().map(|t| t.0);
    }
    let Some(tid) = d.selected_track else {
        ui.label(dim("No tracks yet."));
        return;
    };
    ui.horizontal(|ui| {
        let cur = tracks.iter().find(|t| t.0 == tid).cloned().unwrap_or((0, String::new(), 0));
        egui::ComboBox::from_id_salt("vid_track_pick").selected_text(RichText::new(&cur.1).strong().color(track_color(cur.2))).width(170.0).show_ui(ui, |ui| {
            for (id, name, col) in &tracks {
                if ui.selectable_label(*id == tid, RichText::new(name).color(track_color(*col))).clicked() {
                    d.selected_track = Some(*id);
                }
            }
        });
        if let Some(t) = d.project.track_mut(tid) {
            ui.checkbox(&mut t.video.enabled, "Show").on_hover_text("Show this track's video");
        }
    });
    let Some(t) = d.project.track_mut(tid) else { return };
    let mut open_inst = false;
    let mut sources_changed = false;

    // where the picture comes from
    egui::Frame::new().fill(BG_DEEP).corner_radius(4.0).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        match t.kind {
            TrackKind::Instrument => {
                for slot in t.instruments.iter_mut() {
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(vec2(150.0, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(dim(slot.name()).small()).truncate());
                        });
                        match &slot.video {
                            Some(v) => {
                                ui.add(egui::Label::new(RichText::new(file_name(v)).color(WAVE)).truncate()).on_hover_text(v.display().to_string());
                                if ui.small_button("Change…").clicked() {
                                    if let Some(p) = pick_video() {
                                        slot.video = Some(p);
                                        sources_changed = true;
                                    }
                                }
                                if ui.small_button("×").on_hover_text("No video for this instrument (the sound stays)").clicked() {
                                    slot.video = None;
                                    sources_changed = true;
                                }
                            }
                            None => {
                                if ui.small_button("Set video…").on_hover_text("Pick a video for the notes this instrument plays").clicked() {
                                    if let Some(p) = pick_video() {
                                        slot.video = Some(p);
                                        sources_changed = true;
                                    }
                                }
                            }
                        }
                    });
                }
                if t.instruments.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label(dim("No instrument on this track.").small());
                        if ui.small_button("Open the rack").clicked() {
                            open_inst = true;
                        }
                    });
                }
            }
            TrackKind::Audio => {
                let n = t.clips.iter().filter(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some())).count();
                ui.label(dim(format!("{n} clip(s) with video. A clip imported from a video file shows its picture.")).small());
            }
        }
    });
    ui.add_space(4.0);

    let wide = ui.available_width() > 600.0;
    let v = &mut t.video;
    let kind = t.kind;
    let options = |ui: &mut Ui, v: &mut TrackVideo| {
        egui::Grid::new("vid_track_opts").num_columns(2).spacing([10.0, 5.0]).show(ui, |ui| {
            if kind == TrackKind::Instrument {
                ui.label(dim("Speed"));
                enum_combo(ui, "vid_speed", &mut v.speed, &Speed::ALL, Speed::label);
                ui.end_row();
            }
            ui.label(dim("Flip"));
            enum_combo(ui, "vid_flip", &mut v.flip, &FlipMode::ALL, FlipMode::label);
            ui.end_row();
            ui.label(dim("After a note"));
            enum_combo(ui, "vid_end", &mut v.end, &NoteEnd::ALL, NoteEnd::label);
            ui.end_row();
            ui.label(dim("Fit"));
            enum_combo(ui, "vid_fit", &mut v.fit, &Fit::ALL, Fit::label);
            ui.end_row();
            ui.label(dim("Offset"));
            ui.add(egui::DragValue::new(&mut v.offset).speed(0.01).range(-600.0..=600.0).suffix(" s"));
            ui.end_row();
            if kind == TrackKind::Instrument {
                ui.label("");
                ui.checkbox(&mut v.sync_sampler, "Follow the sample region").on_hover_text("Start where the sampler's sample region starts, stop at its end, and play backwards when it's reversed");
                ui.end_row();
            }
        });
    };
    if wide {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(290.0);
                options(ui, v);
            });
            ui.separator();
            ui.vertical(|ui| effects(ui, v));
        });
    } else {
        options(ui, v);
        ui.add_space(6.0);
        effects(ui, v);
    }
    if open_inst {
        d.show(crate::daw::Win::Instrument);
    }
    if sources_changed {
        d.forget_unused_video();
    }
}

/// The track's video effect chain: compact rows that fold open to show their settings.
fn effects(ui: &mut Ui, v: &mut TrackVideo) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Effects").strong().color(ACCENT));
        ui.menu_button("+ Add", |ui| {
            for k in VideoFxType::ALL {
                if ui.button(k.name()).on_hover_text(k.help()).clicked() {
                    v.fx.push(VideoFx::new(k));
                    ui.close();
                }
            }
        });
    });
    if v.fx.is_empty() {
        ui.label(dim("None. Effects run in order, top first.").small());
    }
    let mut action: Option<(usize, i32)> = None; // (index, -1 up / +1 down / 0 remove)
    let n = v.fx.len();
    for (i, fx) in v.fx.iter_mut().enumerate() {
        let id = ui.scope_id().with(("vfx", i, fx.kind as usize));
        egui::Frame::new().fill(BG_RAISED).corner_radius(4.0).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
                .show_header(ui, |ui| {
                    ui.checkbox(&mut fx.enabled, "");
                    ui.label(RichText::new(fx.kind.name()).color(if fx.enabled { egui::Color32::WHITE } else { TEXT_DIM })).on_hover_text(fx.kind.help());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Remove").clicked() {
                            action = Some((i, 0));
                        }
                        if i + 1 < n && ui.small_button("v").on_hover_text("Move down").clicked() {
                            action = Some((i, 1));
                        }
                        if i > 0 && ui.small_button("^").on_hover_text("Move up").clicked() {
                            action = Some((i, -1));
                        }
                    });
                })
                .body(|ui| {
                    fx.params.resize(fx.kind.params().len(), 0.0);
                    for (j, pd) in fx.kind.params().iter().enumerate() {
                        widgets::param(ui, ("vp", i, j), pd, &mut fx.params[j]);
                    }
                });
        });
        ui.add_space(2.0);
    }
    match action {
        Some((i, 0)) => {
            v.fx.remove(i);
        }
        Some((i, dir)) => v.fx.swap(i, (i as i32 + dir) as usize),
        None => {}
    }
}

/// Tracks that can show video, in track order.
fn video_tracks(d: &DawState) -> Vec<(u64, String, usize)> {
    d.project
        .tracks
        .iter()
        .filter(|t| match t.kind {
            TrackKind::Instrument => t.instruments.iter().any(|s| s.video.is_some()),
            TrackKind::Audio => t.clips.iter().any(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some())),
        })
        .map(|t| (t.id, t.name.clone(), t.color))
        .collect()
}

fn scenes_panel(d: &mut DawState, ui: &mut Ui) {
    let tracks = video_tracks(d);
    let ids: Vec<u64> = tracks.iter().map(|t| t.0).collect();
    if d.video.scene.and_then(|s| d.project.video.scene(s)).is_none() {
        d.video.scene = d.project.video.scenes.first().map(|s| s.id);
    }
    if ui.available_width() > 560.0 {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(150.0);
                scene_list(d, ui, &ids);
            });
            ui.separator();
            ui.vertical(|ui| scene_edit(d, ui, &tracks));
        });
    } else {
        scene_list(d, ui, &ids);
        ui.separator();
        scene_edit(d, ui, &tracks);
    }
}

fn scene_list(d: &mut DawState, ui: &mut Ui, ids: &[u64]) {
    for s in &d.project.video.scenes {
        if ui.add(egui::Button::new(&s.name).selected(d.video.scene == Some(s.id)).min_size(vec2(ui.available_width(), 20.0))).clicked() {
            d.video.scene = Some(s.id);
        }
    }
    if d.project.video.scenes.is_empty() {
        ui.label(dim("No scenes: every track with video gets a cell of an automatic grid.").small());
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if ui.small_button("New").on_hover_text("A grid with one cell per track with video").clicked() {
            let v = &mut d.project.video;
            let id = v.new_id();
            let n = v.scenes.len() + 1;
            v.scenes.push(Scene::auto(id, &format!("Scene {n}"), ids));
            d.video.scene = Some(id);
        }
        if let Some(cur) = d.video.scene.and_then(|s| d.project.video.scene(s)).cloned() {
            if ui.small_button("Copy").on_hover_text("Duplicate this scene").clicked() {
                let v = &mut d.project.video;
                let id = v.new_id();
                v.scenes.push(Scene { id, name: format!("{} copy", cur.name), ..cur });
                d.video.scene = Some(id);
            }
            if ui.small_button("Delete").on_hover_text("Also removes the cues showing it").clicked() {
                d.project.video.remove_scene(cur.id);
                d.video.scene = d.project.video.scenes.first().map(|s| s.id);
            }
        }
    });
}

fn scene_edit(d: &mut DawState, ui: &mut Ui, tracks: &[(u64, String, usize)]) {
    let ids: Vec<u64> = tracks.iter().map(|t| t.0).collect();
    let Some(sid) = d.video.scene else {
        ui.label(dim("Make a scene to lay out the tracks yourself.").small());
        return;
    };
    let Some(sc) = d.project.video.scene_mut(sid) else { return };
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut sc.name).desired_width(120.0));
        let (mut c, mut r) = (sc.cols, sc.rows);
        let ch = ui.add(egui::DragValue::new(&mut c).range(1..=12)).on_hover_text("Columns").changed();
        ui.label("×");
        let rh = ui.add(egui::DragValue::new(&mut r).range(1..=12)).on_hover_text("Rows").changed();
        if ch || rh {
            sc.set_size(c, r);
        }
        ui.label(dim("gap"));
        ui.spacing_mut().slider_width = 60.0;
        ui.add(egui::Slider::new(&mut sc.gap, 0.0..=0.4).show_value(false));
        ui.color_edit_button_srgb(&mut sc.bg).on_hover_text("Background");
    });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for (id, name, col) in tracks {
            let sel = !d.video.eraser && d.video.paint == Some(*id);
            let b = egui::Button::new(RichText::new(name).small().color(if sel { Color32::BLACK } else { track_color(*col) })).fill(if sel { track_color(*col) } else { BG_RAISED });
            if ui.add(b).on_hover_text("Paint this track: drag over the grid").clicked() {
                d.video.paint = Some(*id);
                d.video.eraser = false;
            }
        }
        if ui.add(egui::Button::new(RichText::new("Eraser").small()).selected(d.video.eraser)).clicked() {
            d.video.eraser = true;
        }
    });
    if !d.video.paint.is_some_and(|p| ids.contains(&p)) {
        d.video.paint = ids.first().copied();
    }
    let w = ui.available_width().min(360.0);
    let h = (w * d.project.video.height as f32 / d.project.video.width.max(1) as f32).min(ui.available_height().max(140.0));
    let w = h * d.project.video.width.max(1) as f32 / d.project.video.height.max(1) as f32;
    layout_grid(d, ui, vec2(w, h));
    ui.horizontal(|ui| {
        let Some(sc) = d.project.video.scene_mut(sid) else { return };
        if let Some(p) = d.video.paint.filter(|_| !d.video.eraser) {
            if ui.small_button("Full frame").on_hover_text("Put the picked track over the whole grid").clicked() {
                let (c, r) = (sc.cols - 1, sc.rows - 1);
                sc.place(p, 0, 0, c, r);
            }
        }
        if ui.small_button("Auto fill").on_hover_text("One cell per track with video").clicked() {
            let auto = Scene::auto(sc.id, &sc.name, &ids);
            sc.cols = auto.cols;
            sc.rows = auto.rows;
            sc.slots = auto.slots;
        }
        if ui.small_button("Clear").clicked() {
            sc.slots.clear();
        }
        ui.label(dim("right-click a cell to clear it").small());
    });
}

/// The grid of the selected scene: drag to place the picked track, right-click to clear.
/// Returns the grid's screen rectangle.
pub fn layout_grid(d: &mut DawState, ui: &mut Ui, size: egui::Vec2) -> Rect {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let Some(sid) = d.video.scene else { return rect };
    let names: Vec<(u64, String, usize)> = d.project.tracks.iter().map(|t| (t.id, t.name.clone(), t.color)).collect();
    let Some(sc) = d.project.video.scene_mut(sid) else { return rect };
    let (cols, rows) = (sc.cols.max(1), sc.rows.max(1));
    let cell_at = |p: egui::Pos2| -> (u32, u32) {
        let c = (((p.x - rect.left()) / rect.width()) * cols as f32).floor().clamp(0.0, cols as f32 - 1.0) as u32;
        let r = (((p.y - rect.top()) / rect.height()) * rows as f32).floor().clamp(0.0, rows as f32 - 1.0) as u32;
        (c, r)
    };
    // interaction: hit-test at the press position
    if resp.drag_started_by(egui::PointerButton::Primary) || (resp.is_pointer_button_down_on() && d.video.grid_drag.is_none() && ui.input(|i| i.pointer.primary_pressed())) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            d.video.grid_drag = Some(cell_at(p));
        }
    }
    let cur = ui.input(|i| i.pointer.interact_pos()).map(cell_at);
    let released = ui.input(|i| i.pointer.primary_released());
    if let (Some((c0, r0)), true) = (d.video.grid_drag, released) {
        let (c1, r1) = cur.unwrap_or((c0, r0));
        match d.video.paint.filter(|_| !d.video.eraser) {
            Some(track) => sc.place(track, c0, r0, c1, r1),
            None => {
                let (ca, cb) = (c0.min(c1), c0.max(c1));
                let (ra, rb) = (r0.min(r1), r0.max(r1));
                sc.slots.retain(|s| s.col + s.w <= ca || s.col > cb || s.row + s.h <= ra || s.row > rb);
            }
        }
        d.video.grid_drag = None;
    }
    if resp.secondary_clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let (c, r) = cell_at(p);
            if let Some(i) = sc.slot_at(c, r) {
                sc.slots.remove(i);
            }
        }
    }
    // drawing
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::from_rgb(sc.bg[0], sc.bg[1], sc.bg[2]));
    for c in 1..cols {
        let x = rect.left() + rect.width() * c as f32 / cols as f32;
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, Color32::from_rgb(60, 62, 78)));
    }
    for r in 1..rows {
        let y = rect.top() + rect.height() * r as f32 / rows as f32;
        painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0, Color32::from_rgb(60, 62, 78)));
    }
    for s in &sc.slots {
        let [x0, y0, x1, y1] = sc.slot_rect(s, rect.width(), rect.height());
        let r = Rect::from_min_max(rect.min + vec2(x0, y0), rect.min + vec2(x1, y1)).shrink(1.5);
        let (name, col) = names.iter().find(|n| n.0 == s.track).map(|n| (n.1.clone(), track_color(n.2))).unwrap_or(("?".into(), TEXT_DIM));
        painter.rect_filled(r, 3.0, col.gamma_multiply(0.35));
        painter.rect_stroke(r, 3.0, Stroke::new(1.5, col), egui::StrokeKind::Inside);
        painter.text(r.center(), Align2::CENTER_CENTER, name, FontId::proportional(12.0), Color32::WHITE);
    }
    if let (Some((c0, r0)), Some((c1, r1))) = (d.video.grid_drag, cur) {
        let (cw, ch) = (rect.width() / cols as f32, rect.height() / rows as f32);
        let r = Rect::from_min_max(
            rect.min + vec2(c0.min(c1) as f32 * cw, r0.min(r1) as f32 * ch),
            rect.min + vec2((c0.max(c1) + 1) as f32 * cw, (r0.max(r1) + 1) as f32 * ch),
        );
        painter.rect_stroke(r, 3.0, Stroke::new(2.0, if d.video.eraser { WARN } else { ACCENT }), egui::StrokeKind::Inside);
    }
    rect
}

fn beat_label(b: f64, bpb: f64) -> String {
    format!("{}.{}", (b / bpb).floor() as i64 + 1, (b % bpb).floor() as i64 + 1)
}

fn cues_panel(d: &mut DawState, ui: &mut Ui) {
    ui.label(dim("A cue switches to a scene at a beat, with a transition. Cues show as flags on the ruler.").small());
    let pos = d.position_beats();
    let bpb = d.project.beats_per_bar.max(1) as f64;
    if ui.add_enabled(!d.project.video.scenes.is_empty(), egui::Button::new("Add cue at the playhead")).on_disabled_hover_text("Make a scene first").clicked() {
        let scene = d.video.scene.or(d.project.video.scenes.first().map(|s| s.id)).unwrap_or(0);
        let beat = super::snap_beat(pos, if d.snap > 0.0 { d.snap } else { 1.0 });
        let v = &mut d.project.video;
        let id = v.new_id();
        v.cues.push(Cue { id, beat, scene, transition: Transition::Cut, len: 1.0 });
        v.sort_cues();
    }
    let scenes: Vec<(u64, String)> = d.project.video.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
    let mut remove = None;
    let mut seek = None;
    let mut resort = false;
    if d.project.video.cues.is_empty() {
        return;
    }
    egui::Grid::new("vid_cues").num_columns(5).spacing([6.0, 4.0]).striped(true).show(ui, |ui| {
        for h in ["Bar.beat", "Scene", "Transition", "Length", ""] {
            ui.label(dim(h).small());
        }
        ui.end_row();
        for c in d.project.video.cues.iter_mut() {
            ui.push_id(c.id, |ui| {
                if ui.add(egui::DragValue::new(&mut c.beat).speed(0.05).range(0.0..=100_000.0).custom_formatter(|b, _| beat_label(b, bpb))).on_hover_text("Bar.beat (drag)").changed() {
                    resort = true;
                }
            });
            egui::ComboBox::from_id_salt(("cue_scene", c.id)).width(90.0).selected_text(scenes.iter().find(|s| s.0 == c.scene).map(|s| s.1.as_str()).unwrap_or("?")).show_ui(ui, |ui| {
                for (id, n) in &scenes {
                    ui.selectable_value(&mut c.scene, *id, n);
                }
            });
            egui::ComboBox::from_id_salt(("cue_tr", c.id)).width(100.0).selected_text(c.transition.label()).show_ui(ui, |ui| {
                for t in Transition::ALL {
                    ui.selectable_value(&mut c.transition, t, t.label());
                }
            });
            ui.add_enabled(c.transition != Transition::Cut, egui::DragValue::new(&mut c.len).speed(0.05).range(0.0..=64.0).suffix(" beats"));
            ui.horizontal(|ui| {
                if ui.small_button("Go").on_hover_text("Move the playhead here").clicked() {
                    seek = Some(c.beat);
                }
                if ui.small_button("x").on_hover_text("Delete cue").clicked() {
                    remove = Some(c.id);
                }
            });
            ui.end_row();
        }
    });
    if resort {
        d.project.video.sort_cues();
    }
    if let Some(id) = remove {
        d.project.video.cues.retain(|c| c.id != id);
    }
    if let Some(b) = seek {
        d.seek_beat(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    fn frame(ctx: &egui::Context, d: &mut DawState, t: f64, events: Vec<Event>) -> Rect {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(500.0, 400.0))), time: Some(t), events, ..Default::default() };
        let mut r = Rect::NOTHING;
        let _ = ctx.run_ui(input, |ui| r = layout_grid(d, ui, vec2(400.0, 225.0)));
        r
    }

    /// Dragging across cells places the picked track over them; the eraser and a right
    /// click remove slots.
    #[test]
    fn grid_drag_places_and_erases() {
        let mut d = DawState::new();
        let a = d.project.tracks[0].id;
        let b = d.project.tracks[1].id;
        let id = d.project.video.new_id();
        d.project.video.scenes.push(Scene { id, name: "S".into(), cols: 4, rows: 2, gap: 0.0, bg: [0; 3], slots: vec![] });
        d.video.scene = Some(id);
        d.video.paint = Some(a);
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let r = frame(&ctx, &mut d, t, vec![]);
        let cell = |c: f32, row: f32| pos2(r.left() + (c + 0.5) * r.width() / 4.0, r.top() + (row + 0.5) * r.height() / 2.0);
        let drag = |ctx: &egui::Context, d: &mut DawState, t: &mut f64, from: egui::Pos2, to: egui::Pos2, button: PointerButton| {
            let mut evs = vec![
                vec![Event::PointerMoved(from)],
                vec![Event::PointerButton { pos: from, button, pressed: true, modifiers: Default::default() }],
            ];
            for i in 1..=6 {
                evs.push(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 6.0))]);
            }
            evs.push(vec![Event::PointerButton { pos: to, button, pressed: false, modifiers: Default::default() }]);
            evs.push(vec![]);
            for e in evs {
                *t += 1.0 / 60.0;
                frame(ctx, d, *t, e);
            }
        };
        // 3x2 block from cell (0,0) to (2,1)
        drag(&ctx, &mut d, &mut t, cell(0.0, 0.0), cell(2.0, 1.0), PointerButton::Primary);
        assert_eq!(d.project.video.scenes[0].slots, vec![Slot { track: a, col: 0, row: 0, w: 3, h: 2 }]);
        // a plain click places a single cell
        d.video.paint = Some(b);
        drag(&ctx, &mut d, &mut t, cell(3.0, 1.0), cell(3.0, 1.0), PointerButton::Primary);
        assert_eq!(d.project.video.scenes[0].slots.last().copied(), Some(Slot { track: b, col: 3, row: 1, w: 1, h: 1 }));
        // right click clears the slot under the pointer
        drag(&ctx, &mut d, &mut t, cell(1.0, 1.0), cell(1.0, 1.0), PointerButton::Secondary);
        assert_eq!(d.project.video.scenes[0].slots.len(), 1, "right click");
        // eraser drag over the remaining cell
        d.video.eraser = true;
        drag(&ctx, &mut d, &mut t, cell(2.0, 0.0), cell(3.0, 1.0), PointerButton::Primary);
        assert!(d.project.video.scenes[0].slots.is_empty(), "eraser");
    }
}
