//! Video windows: the live preview, and the video editor (track video and effects,
//! scenes with their grid, cues). Rendering lives in the Render window.

use crate::ui::HintExt as _;
use super::track_color;
use crate::app::App;
use crate::daw::project::{ClipData, TrackKind};
use crate::daw::DawState;
use crate::ui::theme::*;
use crate::ui::fxpanel;
use crate::video::fx::VideoFx;
use crate::video::media::Image;
use crate::video::model::*;
use egui::{vec2, Color32, RichText, Sense, Ui};

// ---------------------------------------------------------------- preview

/// Height of the row under the preview.
pub const STATUS_H: f32 = 22.0;

/// Returns where the picture itself is.
pub fn preview(app: &mut App, ui: &mut Ui) -> egui::Rect {
    preview_with(app, ui, true)
}

/// `row`: with the status and the quality under it.
pub fn preview_with(app: &mut App, ui: &mut Ui, row: bool) -> egui::Rect {
    let row_h = if row { STATUS_H } else { 0.0 };
    let d = &mut app.daw;
    let p = crate::prof::scope("preview: snap");
    let mut snap = d.video_snap();
    if app.mode == crate::app::Mode::Video {
        snap = crate::ui::space::look(&app.daw, snap);
    }
    let d = &mut app.daw;
    drop(p);
    let t = d.project.beats_to_secs(d.position_beats());
    // the window's size decides the picture's, never the other way round: the picture and
    // the status row share exactly the space there is
    let full = ui.available_rect_before_wrap();
    let full = egui::Rect::from_min_size(full.min, full.size().max(vec2(32.0, 18.0 + row_h)));
    ui.allocate_rect(full, egui::Sense::hover());
    let pic_area = egui::Rect::from_min_max(full.min, egui::pos2(full.max.x, full.max.y - row_h));
    let avail = pic_area.size();
    let aspect = snap.width as f32 / snap.height as f32;
    let size = if avail.x / avail.y.max(1.0) > aspect { vec2(avail.y * aspect, avail.y) } else { vec2(avail.x, avail.x / aspect) };
    let size = size.max(vec2(32.0, 18.0));
    let q = app.prefs.video_preview;
    let d = &mut app.daw;
    let ppp = ui.ctx().pixels_per_point();
    let pw = ((size.x * ppp * q.scale) as u32).clamp(32, q.max_width.max(32)) & !1;
    let ph = ((pw as f32 / aspect) as u32).max(2) & !1;
    let img = match d.video.frame.take() {
        Some(i) if i.w == pw && i.h == ph => i,
        _ => Image::new(pw, ph),
    };
    let mut img = img;
    let cache = d.video_cache.clone();
    let get = |p: &std::path::Path| Some(cache.preview(p));
    let p = crate::prof::scope("preview: render");
    crate::video::render(&snap, t, &mut img, &get);
    drop(p);
    let p = crate::prof::scope("preview: upload");
    let ci = egui::ColorImage::from_rgba_unmultiplied([pw as usize, ph as usize], &img.px);
    let filter = if q.smooth { egui::TextureOptions::LINEAR } else { egui::TextureOptions::NEAREST };
    match &mut d.video.tex {
        Some(tex) => tex.set(ci, filter),
        None => d.video.tex = Some(ui.ctx().load_texture("video_preview", ci, filter)),
    }
    drop(p);
    d.video.frame = Some(img);
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    let pic_rect = egui::Rect::from_center_size(egui::pos2(pic_area.center().x, pic_area.min.y + size.y / 2.0), size);
    if let Some(tex) = &d.video.tex {
        ui.painter().image(tex.id(), pic_rect, uv, egui::Color32::WHITE);
    }
    // a scope over the picture's lower right corner
    let scope = app.prefs.video_scope;
    if scope != crate::video::scopes::Scope::Off {
        let sw = (pic_rect.width() * 0.42).clamp(120.0, 360.0).min(pic_rect.width());
        let sh = if scope == crate::video::scopes::Scope::Vectorscope { sw * 0.75 } else { sw * 0.55 }.min(pic_rect.height());
        let r = egui::Rect::from_min_size(pic_rect.max - vec2(sw, sh), vec2(sw, sh));
        if let Some(frame) = &d.video.frame {
            let s = crate::video::scopes::draw(scope, frame, (sw * ppp) as u32, (sh * ppp) as u32);
            let ci = egui::ColorImage::from_rgba_unmultiplied([s.w as usize, s.h as usize], &s.px);
            match &mut d.video.scope_tex {
                Some(t) => t.set(ci, egui::TextureOptions::LINEAR),
                None => d.video.scope_tex = Some(ui.ctx().load_texture("video_scope", ci, egui::TextureOptions::LINEAR)),
            }
        }
        if let Some(t) = &d.video.scope_tex {
            ui.painter().image(t.id(), r, uv, egui::Color32::WHITE);
        }
    }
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
        } else if s.fetching() {
            // streamed footage: the right frame is on its way
            busy = true;
        }
    }
    if snap.layers.is_empty() && snap.film.is_none() {
        status = "No video yet: load a video file into a sampler, or import one as an audio clip".into();
    }
    if !row {
        if busy {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        }
        return pic_rect;
    }
    let status_rect = egui::Rect::from_min_max(egui::pos2(full.min.x, full.max.y - STATUS_H), full.max);
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(status_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    row.set_clip_rect(status_rect.intersect(ui.clip_rect()));
    row.scope(|ui| {
        let mut sc = app.prefs.video_scope;
        egui::ComboBox::from_id_salt("preview_scope").width(96.0).selected_text(RichText::new(sc.label()).small()).show_ui(ui, |ui| {
            for s in crate::video::scopes::Scope::ALL {
                ui.selectable_value(&mut sc, s, s.label());
            }
        });
        if sc != app.prefs.video_scope {
            app.prefs.video_scope = sc;
            if let Err(e) = crate::settings::save(&app.prefs) {
                app.status = format!("Couldn't save the settings: {e}");
            }
        }
        if let Some(q) = quality_menu(ui, &q) {
            app.prefs.video_preview = q;
            app.prefs.sanitize();
            if let Err(e) = crate::settings::save(&app.prefs) {
                app.status = format!("Couldn't save the settings: {e}");
            }
            app.apply_settings(ui.ctx());
        }
        ui.add(egui::Label::new(RichText::new(status).small().color(pal::text_dim())).truncate());
    });
    if busy {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    pic_rect
}

/// The preview's quality picker (presets, then each value). Returns the new values when
/// one was picked.
pub fn quality_menu(ui: &mut Ui, q: &crate::settings::VideoPreview) -> Option<crate::settings::VideoPreview> {
    use crate::settings::VideoPreview;
    let mut out = None;
    let label = q.preset().map(|n| n.to_string()).unwrap_or_else(|| format!("{}p", q.height));
    ui.menu_button(RichText::new(format!("Quality: {label}")).small(), |ui| {
        for (name, p) in VideoPreview::PRESETS {
            let text = format!("{name}  ·  {}p {} fps, {:.0} %", p.height, p.fps, p.scale * 100.0);
            if ui.selectable_label(q == &p, text).clicked() {
                out = Some(p);
            }
        }
        ui.separator();
        ui.set_width(crate::ui::fit(ui, ts(460.0)));
        if let Some(n) = quality_controls(ui, q) {
            out = Some(n);
        }
    })
    .response
    .hint("Preview quality: lower is smoother on slow machines. Renders always use the full size.");
    out
}

/// Decode height, frame rate, resolution, width cap and smoothing (Settings and the
/// preview's menu). Returns the new values when one changed.
pub fn quality_controls(ui: &mut Ui, q: &crate::settings::VideoPreview) -> Option<crate::settings::VideoPreview> {
    use crate::settings::VideoPreview;
    use crate::ui::settings::row;
    let mut n = *q;
    // (rows that wrap, not a grid: wrapped lines overlap in one)
    row(ui, "Decode height", |ui| {
        for h in VideoPreview::HEIGHTS {
            ui.selectable_value(&mut n.height, h, format!("{h}p"));
        }
    })
    .response
    .hint("Sources are decoded at most this high (more is sharper, takes more memory and decoding time)");
    row(ui, "Frame rate", |ui| {
        for f in VideoPreview::FPS {
            ui.selectable_value(&mut n.fps, f, f.to_string());
        }
    })
    .response
    .hint("Sources are decoded at most this many frames per second");
    row(ui, "Resolution", |ui| ui.add(egui::Slider::new(&mut n.scale, 0.25..=1.0).step_by(0.05).custom_formatter(|v, _| format!("{:.0} %", v * 100.0))))
        .response
        .hint("The picture is drawn at this fraction of the window's pixels (lower draws faster)");
    row(ui, "Max width", |ui| {
        for w in VideoPreview::WIDTHS {
            ui.selectable_value(&mut n.max_width, w, w.to_string());
        }
    })
    .response
    .hint("The picture is never drawn wider than this, however big the window");
    row(ui, "Scaling", |ui| {
        ui.selectable_value(&mut n.smooth, true, "Smooth");
        ui.selectable_value(&mut n.smooth, false, "Pixels");
    });
    (n != *q).then_some(n)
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
            if ui.small_button("Preview").hint("Show the picture").clicked() {
                d.show(crate::daw::Win::Preview);
            }
        });
    });
    ui.add_space(2.0);
    ui.separator();
    let (page, room) = (d.video.page, ui.available_height());
    egui::ScrollArea::vertical().id_salt(("vid_page", page)).auto_shrink([false, false]).show(ui, |ui| match page {
        0 => track_panel(&mut app.daw, ui),
        1 => super::scenes::page(app, ui, room),
        _ => cues_panel(&mut app.daw, ui),
    });
}

pub fn enum_combo<T: Copy + PartialEq>(ui: &mut Ui, id: &str, v: &mut T, all: &[T], label: fn(T) -> &'static str) {
    egui::ComboBox::from_id_salt(id).selected_text(label(*v)).width(180.0).show_ui(ui, |ui| {
        for x in all {
            ui.selectable_value(v, *x, label(*x));
        }
    });
}

fn dim(t: impl Into<String>) -> RichText {
    RichText::new(t.into()).color(pal::text_dim())
}

#[track_caller]
fn pick_video(ui: &Ui, ask: bool) -> Option<std::path::PathBuf> {
    crate::ui::dialog::FileDialog::new().add_filter("Video or picture", &crate::video::picture_ext()).add_filter("Video", &crate::video::VIDEO_EXT).add_filter("Picture (still or GIF)", &crate::video::IMAGE_EXT).file_at(ui, ask)
}

/// "Colour…": make the instrument show a solid colour (returns the new source when picked).
fn colour_button(ui: &mut Ui, current: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    let c = current.and_then(crate::video::source_color).unwrap_or([255, 255, 255]);
    let r = ui.small_button("Colour…").hint("Show a solid colour for the notes (flashes, backgrounds)");
    let mut out = None;
    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        let mut col = Color32::from_rgb(c[0], c[1], c[2]);
        let changed = egui::color_picker::color_picker_color32(ui, &mut col, egui::color_picker::Alpha::Opaque);
        if changed || (current.is_none() && ui.button("Use white").clicked()) {
            out = Some(crate::video::color_source([col.r(), col.g(), col.b()]));
        }
    });
    out
}

/// The style of a text source (everything but the words).
pub fn text_style(ui: &mut Ui, salt: usize, s: &mut crate::video::text::TextSpec) {
    egui::Grid::new(("text_style", salt)).num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        ui.label("Size");
        ui.add(egui::Slider::new(&mut s.size, 0.03..=0.6).show_value(false));
        ui.end_row();
        ui.label("Colour");
        let mut c = Color32::from_rgb(s.color[0], s.color[1], s.color[2]);
        if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::Opaque).changed() {
            s.color = [c.r(), c.g(), c.b()];
        }
        ui.end_row();
        ui.label("Outline");
        ui.horizontal(|ui| {
            let mut c = Color32::from_rgb(s.outline[0], s.outline[1], s.outline[2]);
            if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::Opaque).changed() {
                s.outline = [c.r(), c.g(), c.b()];
            }
            ui.add(egui::Slider::new(&mut s.outline_w, 0.0..=0.2).show_value(false));
        });
        ui.end_row();
        ui.label("Box");
        ui.horizontal(|ui| {
            let mut on = s.bg.is_some();
            if ui.checkbox(&mut on, "").changed() {
                s.bg = on.then_some([0, 0, 0]);
            }
            if let Some(bg) = &mut s.bg {
                let mut c = Color32::from_rgb(bg[0], bg[1], bg[2]);
                if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::Opaque).changed() {
                    *bg = [c.r(), c.g(), c.b()];
                }
            }
        });
        ui.end_row();
        ui.label("Align");
        ui.horizontal(|ui| {
            for (i, n) in ["Left", "Centre", "Right"].iter().enumerate() {
                ui.selectable_value(&mut s.align, i as u8, *n);
            }
        });
        ui.end_row();
        ui.label("Font");
        ui.horizontal(|ui| {
            let name = s.font.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or("Built-in".into());
            let ask = ui.button(name).hint("A .ttf or .otf file").clicked();
            if let Some(p) = crate::ui::dialog::FileDialog::new().add_filter("Font", &["ttf", "otf", "TTF", "OTF"]).file_at(ui, ask) {
                s.font = Some(p);
            }
            if s.font.is_some() && ui.small_button("×").clicked() {
                s.font = None;
            }
        });
        ui.end_row();
    });
}

/// "Text…": make the instrument show text (titles, lyrics). The style is edited as a draft
/// and used on Apply, so typing doesn't render a picture per keystroke.
fn text_button(ui: &mut Ui, salt: usize, current: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    use crate::video::text::{source_text, text_source, TextSpec};
    let r = ui.small_button("Text…").hint("Show text for the notes: titles, lyrics, captions (with every video effect)");
    let draft_id = egui::Id::NULL.with(("karvus_text_draft", salt));
    if r.clicked() {
        let spec = current.and_then(source_text).unwrap_or_default();
        ui.data_mut(|d| d.insert_temp(draft_id, spec));
    }
    let mut out = None;
    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        let mut s: TextSpec = ui.data(|d| d.get_temp(draft_id)).unwrap_or_default();
        ui.set_width(280.0);
        ui.add(egui::TextEdit::multiline(&mut s.text).desired_rows(3).desired_width(f32::INFINITY));
        text_style(ui, salt, &mut s);
        ui.horizontal(|ui| {
            if ui.button("Apply").clicked() {
                out = Some(text_source(&s));
                ui.close();
            }
            if ui.button("Cancel").clicked() {
                ui.close();
            }
        });
        ui.data_mut(|d| d.insert_temp(draft_id, s));
    });
    out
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
            ui.checkbox(&mut t.video.enabled, "Show").hint("Show this track's video");
        }
    });
    let song: Vec<(u64, String)> = d.project.tracks.iter().map(|t| (t.id, t.name.clone())).collect();
    let Some(t) = d.project.track_mut(tid) else { return };
    let mut open_inst = false;
    let mut sources_changed = false;

    // where the picture comes from
    egui::Frame::new().fill(pal::stage()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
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
                                if let Some(c) = crate::video::source_color(v) {
                                    let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                                    ui.painter().rect_filled(r, cr(2.0), Color32::from_rgb(c[0], c[1], c[2]));
                                }
                                crate::ui::widgets::label_leaving(ui, 260.0, egui::Label::new(RichText::new(crate::video::source_label(v)).color(pal::wave()))).hint(v.display().to_string());
                                let ask = ui.small_button("Change…").hint("A video, a picture or a GIF").clicked();
                                if let Some(p) = pick_video(ui, ask) {
                                    slot.video = Some(p);
                                    sources_changed = true;
                                }
                                let cur = slot.video.clone();
                                if let Some(p) = colour_button(ui, cur.as_deref()) {
                                    slot.video = Some(p);
                                    sources_changed = true;
                                }
                                if let Some(p) = text_button(ui, slot.id as usize, cur.as_deref()) {
                                    slot.video = Some(p);
                                    sources_changed = true;
                                }
                                if ui.small_button("×").hint("No video for this instrument (the sound stays)").clicked() {
                                    slot.video = None;
                                    sources_changed = true;
                                }
                            }
                            None => {
                                let ask = ui.small_button("Set video…").hint("Pick a video, a picture or a GIF for the notes this instrument plays").clicked();
                                if let Some(p) = pick_video(ui, ask) {
                                    slot.video = Some(p);
                                    sources_changed = true;
                                }
                                if let Some(p) = colour_button(ui, None) {
                                    slot.video = Some(p);
                                    sources_changed = true;
                                }
                                if let Some(p) = text_button(ui, slot.id as usize, None) {
                                    slot.video = Some(p);
                                    sources_changed = true;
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
            TrackKind::Audio | TrackKind::Group => {
                let n = t.clips.iter().filter(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some())).count();
                ui.label(dim(format!("{n} clip(s) with video. A clip imported from a video file shows its picture.")).small());
            }
        }
    });
    ui.add_space(4.0);

    let wide = ui.available_width() > 600.0;
    let v = &mut t.video;
    let kind = t.kind;
    let fx_cx = fxpanel::FxCx { song: crate::video::formula::Names { tracks: song, clips: Vec::new() }, ..Default::default() };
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
            ui.label(dim("Chords")).hint("Notes starting together. A cell shows one of them (voice cells show one note each), and the flips and rhythm looks can move on once per chord");
            ui.horizontal(|ui| {
                enum_combo(ui, "vid_chord_show", &mut v.chords.show, &crate::video::model::ChordShow::ALL, crate::video::model::ChordShow::label);
                ui.checkbox(&mut v.chords.step_per_chord, "Flip per chord").hint("On: a chord flips (and steps the rhythm looks) once, like a single note. Off: every note of it counts");
                ui.add(egui::DragValue::new(&mut v.chords.window_ms).range(0.0..=200.0).speed(0.5).suffix(" ms")).hint("Notes starting within this time of each other make one chord");
            });
            ui.end_row();
            if kind == TrackKind::Instrument {
                ui.label(dim("Opacity")).hint("How see-through the picture is, from the notes. The Opacity effect sets it by hand");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut v.opacity.velocity, "Velocity").hint("Softer notes are more see-through");
                    ui.checkbox(&mut v.opacity.envelope, "Envelope").hint("The picture fades with the sampler's volume envelope: attack, hold, decay, sustain, and the release after the note. (Other instruments have no envelope Karvus knows of)");
                });
                ui.end_row();
                if v.opacity.velocity {
                    let o = &mut v.opacity;
                    fn vel(x: &mut f32) -> egui::DragValue<'_> {
                        egui::DragValue::new(x).range(0.0..=127.0).speed(0.5).max_decimals(0)
                    }
                    // (shown as per cent)
                    let pct = |ui: &mut Ui, x: &mut f32, help: &str| {
                        let mut p = *x * 100.0;
                        if ui.add(egui::DragValue::new(&mut p).range(0.0..=100.0).speed(0.5).max_decimals(0).suffix("%")).hint(help).changed() {
                            *x = p / 100.0;
                        }
                    };
                    ui.label(dim("Velocity"));
                    ui.horizontal(|ui| {
                        ui.add(vel(&mut o.vel_low)).hint("Notes this soft or softer…");
                        ui.label("–");
                        ui.add(vel(&mut o.vel_high)).hint("Notes this hard or harder…");
                        ui.label(dim("to"));
                        pct(ui, &mut o.low, "…show this much. Higher than the other one: soft notes show more");
                        ui.label("–");
                        pct(ui, &mut o.high, "…show this much");
                    });
                    ui.end_row();
                }
            }
            ui.label(dim("Fit"));
            enum_combo(ui, "vid_fit", &mut v.fit, &Fit::ALL, Fit::label);
            ui.end_row();
            ui.label(dim("Arpeggio")).hint("For a track played through an arpeggiator: the picture steps through the held notes like the sound does");
            ui.horizontal(|ui| {
                enum_combo(ui, "vid_arp", &mut v.arp, &Arp::ALL, Arp::label);
                if v.arp != Arp::Off {
                    let label = |b: f64| match b {
                        x if (x - 1.0).abs() < 1e-9 => "1/4".to_string(),
                        x if (x - 0.5).abs() < 1e-9 => "1/8".to_string(),
                        x if (x - 0.25).abs() < 1e-9 => "1/16".to_string(),
                        x if (x - 0.125).abs() < 1e-9 => "1/32".to_string(),
                        x if (x - 1.0 / 3.0).abs() < 1e-9 => "1/8T".to_string(),
                        x if (x - 1.0 / 6.0).abs() < 1e-9 => "1/16T".to_string(),
                        x => format!("{x:.3} b"),
                    };
                    egui::ComboBox::from_id_salt("vid_arp_rate").width(60.0).selected_text(label(v.arp_rate)).show_ui(ui, |ui| {
                        for r in [1.0, 0.5, 1.0 / 3.0, 0.25, 1.0 / 6.0, 0.125] {
                            ui.selectable_value(&mut v.arp_rate, r, label(r));
                        }
                    });
                }
            });
            ui.end_row();
            ui.label(dim("Offset"));
            ui.add(egui::DragValue::new(&mut v.offset).speed(0.01).range(-600.0..=600.0).suffix(" s"));
            ui.end_row();
            if kind == TrackKind::Instrument {
                ui.label("");
                ui.checkbox(&mut v.sync_sampler, "Follow the sample region").hint("Start where the sampler's sample region (or the note's syllable) starts, stop at its end, play backwards when it's reversed, and scrub along with its scratch");
                ui.end_row();
            }
        });
    };
    let mut removed = Vec::new();
    if wide {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(290.0);
                options(ui, v);
            });
            ui.separator();
            ui.vertical(|ui| removed = effects(ui, v, &fx_cx));
        });
    } else {
        options(ui, v);
        ui.add_space(6.0);
        removed = effects(ui, v, &fx_cx);
    }
    ui.add_space(4.0);
    ui.menu_button("Gradient across tracks…", |ui| {
        ui.label(RichText::new("Adds a colour effect to every track with video, graded from the first to the last").small().color(pal::text_dim()));
        let rev = ui.scope_id().with("grad_rev");
        let mut reversed: bool = ui.data(|m| m.get_temp(rev)).unwrap_or(false);
        if ui.checkbox(&mut reversed, "Last track first").changed() {
            ui.data_mut(|m| m.insert_temp(rev, reversed));
        }
        for (i, (name, help)) in crate::daw::edit::GRADIENTS.iter().enumerate() {
            if ui.button(*name).hint(*help).clicked() {
                d.push_undo();
                let n = d.gradient_tracks(i, reversed);
                d.status = Some(format!("{name} over {n} track(s)"));
                ui.close();
            }
        }
    });
    for fx in removed {
        d.project.automation.forget(|t| matches!(t, crate::daw::automation::Target::VideoFx { track, fx: f, .. } if track == tid && f == fx));
    }
    if open_inst {
        d.show(crate::daw::Win::Instrument);
    }
    if sources_changed {
        d.forget_unused_video();
    }
}

/// The track's video effect chain: compact rows that fold open to show their settings.
/// Returns the id of an effect the user removed.
pub fn effects(ui: &mut Ui, v: &mut TrackVideo, cx: &fxpanel::FxCx) -> Vec<u64> {
    let mut removed = Vec::new();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Effects").strong().color(pal::accent()));
        if let Some(k) = fxpanel::add_button(ui, "+ Add") {
            let id = v.add_fx(VideoFx::new(k));
            fxpanel::show_new(ui, id);
        }
        ui.menu_button("Presets", |ui| removed = chain_presets(ui, v)).response.hint("Ready-made effect chains, and your own");
    });
    if v.fx.is_empty() {
        ui.label(dim("None. Effects run in order, top first.").small());
    }
    fxpanel::chain(ui, &mut v.fx, cx, &mut removed);
    removed
}

/// The file an effect reads (a LUT's .cube): its name, a button to pick it, and why it can't
/// be used. Returns whether it changed.
pub fn fx_file(ui: &mut Ui, fx: &mut crate::video::fx::VideoFx) -> bool {
    if fx.kind != crate::video::fx::VideoFxType::Lut {
        return false;
    }
    let mut changed = false;
    ui.horizontal(|ui| {
        let name = fx.file.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
        let ask = ui.button(if name.is_some() { "Change…" } else { "Load .cube…" }).clicked();
        if let Some(p) = crate::ui::dialog::FileDialog::new().add_filter("LUT", &["cube", "CUBE"]).file_at(ui, ask) {
            fx.file = Some(p);
            changed = true;
        }
        match (&fx.file, name) {
            (Some(p), Some(n)) => {
                let r = ui.label(RichText::new(n).small());
                match crate::video::lut::load(p) {
                    Ok(l) => r.hint(format!("{} ({}³)", p.display(), l.size)),
                    Err(e) => {
                        ui.label(RichText::new(e).small().color(pal::warn()));
                        r
                    }
                };
            }
            _ => {
                ui.label(RichText::new("No LUT yet").small().color(pal::text_dim()));
            }
        }
    });
    changed
}

/// The easing of a cue's transition.
pub fn ease_combo(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, ease: &mut crate::video::model::Ease) {
    egui::ComboBox::from_id_salt(salt).width(90.0).selected_text(ease.label()).show_ui(ui, |ui| {
        for e in crate::video::model::Ease::ALL {
            ui.selectable_value(ease, e, e.label());
        }
    });
}

/// The chain preset menu: click a chain to use it in place of the track's effects
/// (Shift+click adds it after them); save the current chain under a name. Returns the ids
/// of effects that were replaced.
pub fn chain_presets(ui: &mut Ui, v: &mut TrackVideo) -> Vec<u64> {
    let mut removed = Vec::new();
    let name_id = egui::Id::NULL.with("vfx_chain_name");
    let mut name: String = ui.data(|d| d.get_temp(name_id)).unwrap_or_default();
    let mut delete = None;
    for c in crate::presets::chains() {
        ui.horizontal(|ui| {
            let kinds: Vec<&str> = c.fx.iter().map(|f| f.kind.name()).collect();
            let r = ui.button(&c.name).hint(format!("{}\nClick: use instead of this track's effects. Shift+click: add after them.", kinds.join(" → ")));
            if r.clicked() {
                if !ui.input(|i| i.modifiers.shift) {
                    removed.extend(v.fx.drain(..).map(|f| f.id));
                }
                for f in c.fx.iter().cloned() {
                    v.add_fx(f);
                }
                ui.close();
            }
            if c.user && ui.small_button("×").hint("Delete this preset").clicked() {
                delete = Some(c.name.clone());
            }
        });
    }
    ui.separator();
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut name).hint_text("name").desired_width(120.0));
        if ui.add_enabled(!name.trim().is_empty() && !v.fx.is_empty(), egui::Button::new("Save chain")).on_disabled_hover_text("Give it a name; the track needs effects").clicked() {
            match crate::presets::save_chain(&name, &v.fx) {
                Ok(()) => name.clear(),
                Err(e) => ui.data_mut(|d| {
                    d.insert_temp(name_id.with("err"), format!("{e:#}"));
                }),
            }
        }
    });
    if let Some(e) = ui.data(|d| d.get_temp::<String>(name_id.with("err"))) {
        ui.label(RichText::new(e).small().color(pal::warn()));
    }
    if let Some(n) = delete {
        let _ = crate::presets::delete_chain(&n);
    }
    ui.data_mut(|d| d.insert_temp(name_id, name));
    removed
}

fn beat_label(b: f64, tempo: &crate::daw::tempo::Tempo) -> String {
    tempo.bar_beat_label(b)
}

fn cues_panel(d: &mut DawState, ui: &mut Ui) {
    ui.label(dim("A cue switches to a scene at a beat, with a transition. Cues show as flags on the ruler.").small());
    let pos = d.position_beats();
    let tempo = d.project.tempo();
    if ui.add_enabled(!d.project.video.scenes.is_empty(), egui::Button::new("Add cue at the playhead")).on_disabled_hover_text("Make a scene first").clicked() {
        let scene = d.video.scene.or(d.project.video.scenes.first().map(|s| s.id)).unwrap_or(0);
        let beat = super::snap_beat(pos, if d.snap > 0.0 { d.snap } else { 1.0 });
        let v = &mut d.project.video;
        let id = v.new_id();
        v.cues.push(Cue { id, beat, scene, transition: Transition::Cut, len: 1.0, ease: Default::default(), lead: false });
        v.sort_cues();
    }
    let scenes: Vec<(u64, String)> = d.project.video.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
    let mut remove = None;
    let mut seek = None;
    let mut resort = false;
    if d.project.video.cues.is_empty() {
        return;
    }
    egui::Grid::new("vid_cues").num_columns(7).spacing([6.0, 4.0]).striped(true).show(ui, |ui| {
        for h in ["Bar.beat", "Scene", "Transition", "Length", "Easing", "Lands", ""] {
            ui.label(dim(h).small());
        }
        ui.end_row();
        for c in d.project.video.cues.iter_mut() {
            ui.push_id(c.id, |ui| {
                if ui.add(egui::DragValue::new(&mut c.beat).speed(0.05).range(0.0..=100_000.0).custom_formatter(|b, _| beat_label(b, &tempo))).hint("Bar.beat (drag)").changed() {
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
            ui.add_enabled_ui(c.transition != Transition::Cut, |ui| ease_combo(ui, ("cue_ease", c.id), &mut c.ease));
            ui.add_enabled(c.transition != Transition::Cut, egui::Checkbox::without_text(&mut c.lead)).hint("Lead-in: the transition starts its length before the beat and lands on it (cells arrive on the hit)");
            ui.horizontal(|ui| {
                if ui.small_button("Go").hint("Move the playhead here").clicked() {
                    seek = Some(c.beat);
                }
                if ui.small_button("x").hint("Delete cue").clicked() {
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
