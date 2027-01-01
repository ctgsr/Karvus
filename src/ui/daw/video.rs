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
use egui::{pos2, vec2, Align2, Color32, Rect, RichText, Sense, Stroke, Ui};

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
    egui::ScrollArea::vertical().id_salt(("vid_page", d.video.page)).auto_shrink([false, false]).show(ui, |ui| match d.video.page {
        0 => track_panel(d, ui),
        1 => scenes_panel(d, ui),
        _ => cues_panel(d, ui),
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

/// Tracks that can show video, in track order.
fn video_tracks(d: &DawState) -> Vec<(u64, String, usize)> {
    d.project
        .tracks
        .iter()
        .filter(|t| match t.kind {
            TrackKind::Instrument => t.instruments.iter().any(|s| s.video.is_some()),
            TrackKind::Audio | TrackKind::Group => t.clips.iter().any(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some())),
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
    // drag a scene to move it: cues keep their scenes; the top one shows before the first cue
    let mut reorder = crate::ui::widgets::Reorder::new(true);
    for s in &d.project.video.scenes {
        let b = egui::Button::new(&s.name).selected(d.video.scene == Some(s.id)).min_size(vec2(ui.available_width(), 20.0)).sense(Sense::click_and_drag());
        let r = ui.add(b).hint("Click to edit, drag to move. The top scene shows until the first cue.");
        if r.clicked() || r.drag_started() {
            d.video.scene = Some(s.id);
        }
        reorder.item(&r);
    }
    if let Some((from, to)) = reorder.finish(ui) {
        crate::ui::widgets::move_item(&mut d.project.video.scenes, from, to);
    }
    if d.project.video.scenes.is_empty() {
        ui.label(dim("No scenes: every track with video gets a cell of an automatic grid.").small());
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if ui.small_button("New").hint("A grid with one cell per track with video").clicked() {
            let v = &mut d.project.video;
            let id = v.new_id();
            let n = v.scenes.len() + 1;
            v.scenes.push(Scene::auto(id, &format!("Scene {n}"), ids));
            d.video.scene = Some(id);
        }
        if let Some(cur) = d.video.scene.and_then(|s| d.project.video.scene(s)).cloned() {
            if ui.small_button("Duplicate").hint("A copy of this scene, right after it").clicked() {
                d.copy_scene(cur.id, None);
                d.paste_scene(crate::daw::ScenePaste::NewScene);
            }
            if ui.small_button("Copy").hint("Copy this scene, to paste as a new scene, as layers of another scene, or over one (also in another project: tracks are found by name)").clicked() {
                d.copy_scene(cur.id, None);
            }
        }
        paste_button(d, ui);
        if let Some(cur) = d.video.scene.and_then(|s| d.project.video.scene(s)).cloned() {
            if ui.small_button("Delete").hint("Also removes the cues showing it").clicked() {
                d.project.video.remove_scene(cur.id);
                d.video.scene = d.project.video.scenes.first().map(|s| s.id);
            }
        }
    });
}

#[derive(Clone, Copy)]
enum MenuCmd {
    Copy,
    Paste,
    Delete,
}

/// "Paste" and its choices for the copied scene / sub-scene.
fn paste_button(d: &mut DawState, ui: &mut Ui) {
    use crate::daw::{SceneItem, ScenePaste};
    let what = match d.video.clipboard.as_ref().map(|c| &c.item) {
        Some(SceneItem::Scene(s)) => format!("scene {}", s.name),
        Some(SceneItem::Layer(l)) => l.name.clone(),
        None => String::new(),
    };
    let is_scene = matches!(d.video.clipboard.as_ref().map(|c| &c.item), Some(SceneItem::Scene(_)));
    let has_sel = d.video.scene.and_then(|s| d.project.video.scene(s)).is_some();
    let target = match (d.video.layer, d.video.scene.and_then(|s| d.project.video.scene(s))) {
        (Some(i), Some(sc)) => sc.layers.get(i).map(|l| l.name.clone()).unwrap_or_default(),
        (None, Some(sc)) => sc.name.clone(),
        _ => String::new(),
    };
    let r = ui.add_enabled(!what.is_empty(), egui::Button::new(RichText::new("Paste").small()));
    let r = if what.is_empty() { r.on_disabled_hover_text("Copy a scene or a layer first") } else { r.hint(format!("Paste the copied {what}")) };
    egui::Popup::menu(&r).show(|ui| {
        let mut how = None;
        if ui.button("As a new scene").clicked() {
            how = Some(ScenePaste::NewScene);
        }
        let as_layers = if is_scene { "As layers of this scene" } else { "As a layer of this scene" };
        if ui.add_enabled(has_sel, egui::Button::new(as_layers)).hint("On top of the selected scene's layers").clicked() {
            how = Some(ScenePaste::Layers);
        }
        if ui.add_enabled(has_sel, egui::Button::new(format!("Over {target}"))).hint("Replace the selected scene's layout (it keeps its name and cues), or the selected layer's cells (it keeps its place)").clicked() {
            how = Some(ScenePaste::Replace);
        }
        if let Some(h) = how {
            d.paste_scene(h);
            ui.close();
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
    if d.video.layer.is_some_and(|i| i >= sc.layers.len()) {
        d.video.layer = None;
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut sc.name).desired_width(120.0));
        ui.color_edit_button_srgb(&mut sc.bg).hint("Background");
    });
    // layers: the base grid, then the sub-scenes drawn on top of it
    let mut new_layer = false;
    let has_clip = d.video.clipboard.is_some();
    let mut menu_cmd: Option<(Option<usize>, MenuCmd)> = None;
    let menu = &mut menu_cmd;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.label(dim("Layers").small());
        let base = ui.add(egui::Button::new(RichText::new("Base").small()).selected(d.video.layer.is_none())).hint("The scene's own grid, over the whole frame (right-click: copy / paste)");
        if base.clicked() {
            d.video.layer = None;
        }
        base.context_menu(|ui| {
            if ui.button("Copy scene").clicked() {
                *menu = Some((None, MenuCmd::Copy));
                ui.close();
            }
            if ui.add_enabled(has_clip, egui::Button::new("Paste over the base grid")).clicked() {
                *menu = Some((None, MenuCmd::Paste));
                ui.close();
            }
        });
        // drag a layer sideways to change what draws on top (right = above)
        let mut reorder = crate::ui::widgets::Reorder::new(false);
        for (i, l) in sc.layers.iter().enumerate() {
            let txt = RichText::new(format!("{} {}×{}", l.name, l.grid.cols, l.grid.rows)).small();
            let txt = if l.visible { txt } else { txt.strikethrough() };
            let r = ui.add(egui::Button::new(txt).selected(d.video.layer == Some(i)).sense(Sense::click_and_drag())).hint("A sub-scene drawn above the layers to its left. Drag to move it.");
            if r.clicked() || r.drag_started() {
                d.video.layer = Some(i);
            }
            r.context_menu(|ui| {
                if ui.button("Copy").hint("Paste it into any scene, as a layer or over one").clicked() {
                    *menu = Some((Some(i), MenuCmd::Copy));
                    ui.close();
                }
                if ui.add_enabled(has_clip, egui::Button::new("Paste over this layer")).hint("Its cells become the copied ones; it keeps its place and name").clicked() {
                    *menu = Some((Some(i), MenuCmd::Paste));
                    ui.close();
                }
                if ui.button("Delete").clicked() {
                    *menu = Some((Some(i), MenuCmd::Delete));
                    ui.close();
                }
            });
            reorder.item(&r);
        }
        if let Some((from, to)) = reorder.finish(ui) {
            crate::ui::widgets::move_item(&mut sc.layers, from, to);
            d.video.layer = Some(to);
        }
        new_layer = ui.small_button("+ Layer").hint("A sub-scene above the others: its own grid, over all or part of the frame; its empty cells show the layers below").clicked();
    });
    if let Some((layer, cmd)) = menu_cmd {
        match cmd {
            MenuCmd::Copy => d.copy_scene(sid, layer),
            MenuCmd::Paste => {
                d.video.layer = layer;
                d.paste_scene(crate::daw::ScenePaste::Replace);
            }
            MenuCmd::Delete => {
                if let (Some(i), Some(sc)) = (layer, d.project.video.scene_mut(sid)) {
                    if i < sc.layers.len() {
                        sc.layers.remove(i);
                    }
                }
                d.video.layer = None;
            }
        }
    }
    if new_layer {
        let id = d.project.video.new_id();
        let Some(sc) = d.project.video.scene_mut(sid) else { return };
        // each new layer gets a finer grid than the one below
        let c = sc.layers.last().map(|l| l.grid.cols).unwrap_or(sc.grid.cols) + 1;
        d.video.layer = Some(sc.add_layer(id, c.min(16), c.min(16)));
    }
    let Some(sc) = d.project.video.scene_mut(sid) else { return };
    let layer = d.video.layer;
    let mut remove = false;
    let mut swap: Option<(usize, usize)> = None;
    ui.horizontal_wrapped(|ui| {
        if let Some(i) = layer {
            let n = sc.layers.len();
            let l = &mut sc.layers[i];
            ui.add(egui::TextEdit::singleline(&mut l.name).desired_width(80.0));
            ui.checkbox(&mut l.visible, "").hint("Show this layer");
            ui.label(dim("opacity"));
            ui.spacing_mut().slider_width = 60.0;
            ui.add(egui::Slider::new(&mut l.opacity, 0.0..=1.0).show_value(false));
            let mut has_bg = l.bg.is_some();
            if ui.checkbox(&mut has_bg, "fill").hint("Fill the layer's area with a colour first (otherwise the layers below show through its empty cells)").changed() {
                l.bg = if has_bg { Some([0, 0, 0]) } else { None };
            }
            if let Some(bg) = l.bg.as_mut() {
                ui.color_edit_button_srgb(bg);
            }
            if ui.add_enabled(i > 0, egui::Button::new("Down").small()).hint("Draw below the layer before it").clicked() {
                swap = Some((i, i - 1));
            }
            if ui.add_enabled(i + 1 < n, egui::Button::new("Up").small()).hint("Draw above the layer after it").clicked() {
                swap = Some((i, i + 1));
            }
            remove = ui.small_button("Delete").clicked();
        }
    });
    if let Some(i) = layer.filter(|_| !remove) {
        let l = &mut sc.layers[i];
        ui.horizontal(|ui| {
            ui.label(dim("area"));
            let a = &mut l.area;
            for (k, tip) in ["left", "top", "right", "bottom"].iter().enumerate() {
                let mut v = a[k] * 100.0;
                if ui.add(egui::DragValue::new(&mut v).range(0.0..=100.0).speed(0.5).suffix("%")).hint(*tip).changed() {
                    a[k] = v / 100.0;
                }
            }
            if ui.small_button("Full").clicked() {
                *a = [0.0, 0.0, 1.0, 1.0];
            }
            if ui.small_button("Centre").hint("The middle half of the frame").clicked() {
                *a = [0.25, 0.25, 0.75, 0.75];
            }
        });
    }
    if remove {
        if let Some(i) = layer {
            sc.layers.remove(i);
        }
        d.video.layer = None;
    }
    if let Some((i, j)) = swap {
        sc.layers.swap(i, j);
        d.video.layer = Some(j);
    }
    let layer = d.video.layer;
    let Some(g) = sc.grid_mut(layer) else { return };
    ui.horizontal(|ui| {
        let (mut c, mut r) = (g.cols, g.rows);
        let ch = ui.add(egui::DragValue::new(&mut c).range(1..=16)).hint("Columns").changed();
        ui.label("×");
        let rh = ui.add(egui::DragValue::new(&mut r).range(1..=16)).hint("Rows").changed();
        if ch || rh {
            g.set_size(c, r);
        }
        ui.label(dim("gap"));
        ui.spacing_mut().slider_width = 60.0;
        ui.add(egui::Slider::new(&mut g.gap, 0.0..=0.4).show_value(false));
    });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for (id, name, col) in tracks {
            let sel = !d.video.eraser && d.video.paint == Some(*id);
            let b = egui::Button::new(RichText::new(name).small().color(if sel { crate::ui::color::polarity_text(track_color(*col)) } else { track_color(*col) })).fill(if sel { track_color(*col) } else { pal::bg_raised() });
            if ui.add(b).hint("Paint this track: drag over the grid").clicked() {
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
    let paint = d.video.paint.filter(|_| !d.video.eraser);
    let voices = paint.map(|p| voice_count(&d.project, p)).unwrap_or(1);
    let Some(g) = d.project.video.scene_mut(sid).and_then(|sc| sc.grid_mut(layer)) else { return };
    ui.horizontal_wrapped(|ui| {
        if let Some(p) = paint {
            if ui.small_button("Full").hint("Put the picked track over the whole grid").clicked() {
                let (c, r) = (g.cols - 1, g.rows - 1);
                g.place(p, 0, 0, c, r);
            }
            if ui.small_button("Spread voices").hint("One cell per voice of the picked track (its chords and overlapping notes), in the first free cells").clicked() {
                spread_voices(g, p, voices);
            }
        }
        if ui.small_button("Auto fill").hint("One cell per track with video").clicked() {
            let auto = Grid::auto(&ids);
            g.cols = auto.cols;
            g.rows = auto.rows;
            g.slots = auto.slots;
        }
        if ui.small_button("Clear").clicked() {
            g.slots.clear();
        }
        ui.label(dim("right-click a cell to clear it").small());
    });
    cell_list(ui, g, tracks, &mut d.video.cell_open);
}

/// Voices the track's notes need (the most notes sounding at once).
fn voice_count(p: &crate::daw::project::Project, track: u64) -> u32 {
    let mut snap = crate::video::snap::VideoSnap::build(p);
    snap.layers.retain(|l| l.track == track);
    snap.layers.first().map(|l| l.voices.len() as u32).unwrap_or(1).max(1)
}

fn spread_voices(g: &mut Grid, track: u64, n: u32) {
    let mut v = 1;
    'cells: for row in 0..g.rows {
        for col in 0..g.cols {
            if v > n {
                break 'cells;
            }
            if g.slot_at(col, row).is_none() {
                let mut s = Slot::new(track, col, row, 1, 1);
                s.voice = v;
                g.slots.push(s);
                v += 1;
            }
        }
    }
}

/// The cells of the edited layer, with what each shows: all notes or one voice, a trail
/// delay, opacity, and (under "Frame") the lens and roam settings.
fn cell_list(ui: &mut Ui, g: &mut Grid, tracks: &[(u64, String, usize)], open: &mut Option<usize>) {
    if g.slots.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(RichText::new(format!("Cells ({})", g.slots.len())).small()).id_salt("cells").show(ui, |ui| {
        let mut del = None;
        for (i, s) in g.slots.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                ui.horizontal(|ui| {
                    let (name, col) = tracks.iter().find(|t| t.0 == s.track).map(|t| (t.1.clone(), track_color(t.2))).unwrap_or(("?".into(), pal::text_dim()));
                    ui.add_sized([90.0, 16.0], egui::Label::new(RichText::new(format!("{name} {},{}", s.col + 1, s.row + 1)).small().color(col)).truncate());
                    let vt = if s.voice == 0 { "All notes".to_string() } else { format!("Voice {}", s.voice) };
                    egui::ComboBox::from_id_salt("voice").width(80.0).selected_text(RichText::new(vt).small()).show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.voice, 0, "All notes").hint("The track's latest note");
                        for k in 1..=8 {
                            ui.selectable_value(&mut s.voice, k, format!("Voice {k}")).hint("Only the k-th of overlapping notes (1 = the lowest of a chord)");
                        }
                    });
                    ui.add(egui::DragValue::new(&mut s.delay).range(0.0..=16.0).speed(0.05).prefix("trail ").suffix(" b")).hint("Show the track this many beats late: an echo of it");
                    ui.add(egui::DragValue::new(&mut s.opacity).range(0.0..=1.0).speed(0.01).max_decimals(2)).hint("Opacity");
                    let framed = !s.lens.is_default() || !s.roam.is_default();
                    let label = RichText::new("Frame").small();
                    if ui.add(egui::Button::new(if framed { label.color(pal::accent()) } else { label }).selected(*open == Some(i))).hint("Lens (zoom, move, turn, mirror the picture) and roam (move, scale, turn, crop, drift the cell)").clicked() {
                        *open = if *open == Some(i) { None } else { Some(i) };
                    }
                    if ui.small_button("x").clicked() {
                        del = Some(i);
                    }
                });
                if *open == Some(i) {
                    frame_editor(ui, s);
                }
            });
        }
        if let Some(i) = del {
            g.slots.remove(i);
            *open = None;
        }
    });
}

/// Lens and roam settings of one cell.
fn frame_editor(ui: &mut Ui, s: &mut Slot) {
    use crate::video::model::{Lens, Roam};
    egui::Frame::new().fill(pal::stage()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        let pct = |ui: &mut Ui, v: &mut f32, lo: f32, hi: f32, tip: &str| {
            let mut x = *v * 100.0;
            if ui.add(egui::DragValue::new(&mut x).range(lo * 100.0..=hi * 100.0).speed(0.5).suffix("%").max_decimals(0)).hint(tip).changed() {
                *v = x / 100.0;
            }
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("Lens").small().color(pal::wave())).hint("The picture inside the cell; the cell stays put");
            ui.add(egui::DragValue::new(&mut s.lens.zoom).range(0.1..=8.0).speed(0.01).prefix("zoom ").suffix("×").max_decimals(2));
            pct(ui, &mut s.lens.x, -2.0, 2.0, "Move the picture left / right (cell widths)");
            pct(ui, &mut s.lens.y, -2.0, 2.0, "Move the picture up / down (cell heights)");
            ui.add(egui::DragValue::new(&mut s.lens.rotate).range(-360.0..=360.0).speed(0.5).suffix("°").max_decimals(0)).hint("Turn the picture");
            ui.toggle_value(&mut s.lens.flip_h, RichText::new("Flip H").small()).hint("Mirror left / right (on top of the track's flips)");
            ui.toggle_value(&mut s.lens.flip_v, RichText::new("Flip V").small());
            if ui.small_button("Reset").clicked() {
                s.lens = Lens::default();
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Roam").small().color(pal::wave())).hint("The cell itself: its picture goes along");
            pct(ui, &mut s.roam.x, -4.0, 4.0, "Move the cell left / right (cell widths)");
            pct(ui, &mut s.roam.y, -4.0, 4.0, "Move the cell up / down (cell heights)");
            ui.add(egui::DragValue::new(&mut s.roam.scale).range(0.05..=8.0).speed(0.01).prefix("size ").suffix("×").max_decimals(2));
            ui.add(egui::DragValue::new(&mut s.roam.rotate).range(-360.0..=360.0).speed(0.5).suffix("°").max_decimals(0)).hint("Turn the cell");
            if ui.small_button("Reset").clicked() {
                s.roam = Roam::default();
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("crop").small().color(pal::text_dim()));
            for (k, tip) in ["Cut from the left of the source", "Cut from the top", "Cut from the right", "Cut from the bottom"].iter().enumerate() {
                pct(ui, &mut s.roam.crop[k], 0.0, 0.95, tip);
            }
            ui.label(RichText::new("drift").small().color(pal::text_dim()));
            pct(ui, &mut s.roam.drift, 0.0, 1.0, "Wander around its place, this far (cell sizes)");
            ui.add_enabled(s.roam.drift > 0.0, egui::DragValue::new(&mut s.roam.drift_beats).range(0.25..=64.0).speed(0.1).prefix("every ").suffix(" b").max_decimals(2)).hint("One round of the drift, in beats");
        });
    });
}

/// The grid of the selected scene's selected layer: drag to place the picked track,
/// right-click to clear. Other layers show faintly. Returns the grid's screen rectangle.
pub fn layout_grid(d: &mut DawState, ui: &mut Ui, size: egui::Vec2) -> Rect {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let Some(sid) = d.video.scene else { return rect };
    let names: Vec<(u64, String, usize)> = d.project.tracks.iter().map(|t| (t.id, t.name.clone(), t.color)).collect();
    let layer = d.video.layer;
    let Some(sc) = d.project.video.scene_mut(sid) else { return rect };
    // the edited grid covers its layer's area
    let area = match layer.and_then(|i| sc.layers.get(i)) {
        Some(l) => {
            let a = l.area;
            Rect::from_min_max(rect.min + vec2(a[0].min(a[2]) * rect.width(), a[1].min(a[3]) * rect.height()), rect.min + vec2(a[0].max(a[2]) * rect.width(), a[1].max(a[3]) * rect.height()))
        }
        None => rect,
    };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, cr(4.0), Color32::from_rgb(sc.bg[0], sc.bg[1], sc.bg[2]));
    // every other layer, faint, for context
    let me = layer.map(|i| i + 1).unwrap_or(0);
    for c in sc.cells(rect.width(), rect.height()).iter().filter(|c| c.layer != me) {
        let r = Rect::from_min_max(rect.min + vec2(c.rect[0], c.rect[1]), rect.min + vec2(c.rect[2], c.rect[3]));
        match c.slot {
            Some(s) => {
                let col = names.iter().find(|n| n.0 == s.track).map(|n| track_color(n.2)).unwrap_or(pal::text_dim());
                painter.rect_filled(r.shrink(1.0), cr(2.0), col.gamma_multiply(0.12));
            }
            None => {
                painter.rect_filled(r, 0.0, Color32::from_rgb(c.fill[0], c.fill[1], c.fill[2]).gamma_multiply(0.5));
            }
        }
    }
    let Some(g) = sc.grid_mut(layer) else { return rect };
    let (cols, rows) = (g.cols.max(1), g.rows.max(1));
    let cell_at = |p: egui::Pos2| -> (u32, u32) {
        let c = (((p.x - area.left()) / area.width()) * cols as f32).floor().clamp(0.0, cols as f32 - 1.0) as u32;
        let r = (((p.y - area.top()) / area.height()) * rows as f32).floor().clamp(0.0, rows as f32 - 1.0) as u32;
        (c, r)
    };
    // interaction: hit-test at the press position (inside the layer's area)
    if resp.drag_started_by(egui::PointerButton::Primary) || (resp.is_pointer_button_down_on() && d.video.grid_drag.is_none() && ui.input(|i| i.pointer.primary_pressed())) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()).filter(|p| area.contains(*p)) {
            d.video.grid_drag = Some(cell_at(p));
        }
    }
    let cur = ui.input(|i| i.pointer.interact_pos()).map(cell_at);
    let released = ui.input(|i| i.pointer.primary_released());
    if let (Some((c0, r0)), true) = (d.video.grid_drag, released) {
        let (c1, r1) = cur.unwrap_or((c0, r0));
        match d.video.paint.filter(|_| !d.video.eraser) {
            Some(track) => g.place(track, c0, r0, c1, r1),
            None => {
                let (ca, cb) = (c0.min(c1), c0.max(c1));
                let (ra, rb) = (r0.min(r1), r0.max(r1));
                g.slots.retain(|s| s.col + s.w <= ca || s.col > cb || s.row + s.h <= ra || s.row > rb);
            }
        }
        d.video.grid_drag = None;
    }
    if resp.secondary_clicked() {
        if let Some(p) = resp.interact_pointer_pos().filter(|p| area.contains(*p)) {
            let (c, r) = cell_at(p);
            if let Some(i) = g.slot_at(c, r) {
                g.slots.remove(i);
            }
        }
    }
    // the edited grid
    painter.rect_stroke(area, cr(2.0), Stroke::new(lw(1.0), pal::accent().gamma_multiply(if layer.is_some() { 0.8 } else { 0.0 })), egui::StrokeKind::Inside);
    for c in 1..cols {
        let x = area.left() + area.width() * c as f32 / cols as f32;
        painter.line_segment([pos2(x, area.top()), pos2(x, area.bottom())], Stroke::new(lw(1.0), pal::stage_grid()));
    }
    for r in 1..rows {
        let y = area.top() + area.height() * r as f32 / rows as f32;
        painter.line_segment([pos2(area.left(), y), pos2(area.right(), y)], Stroke::new(lw(1.0), pal::stage_grid()));
    }
    let local = [0.0, 0.0, area.width(), area.height()];
    for s in &g.slots {
        let [x0, y0, x1, y1] = g.slot_rect_in(s, local);
        let r = Rect::from_min_max(area.min + vec2(x0, y0), area.min + vec2(x1, y1)).shrink(1.5);
        let (name, col) = names.iter().find(|n| n.0 == s.track).map(|n| (n.1.clone(), track_color(n.2))).unwrap_or(("?".into(), pal::text_dim()));
        painter.rect_filled(r, cr(3.0), col.gamma_multiply(0.35));
        painter.rect_stroke(r, cr(3.0), Stroke::new(lw(1.5), col), egui::StrokeKind::Inside);
        let mut tag = String::new();
        if s.voice > 0 {
            tag += &format!("v{}", s.voice);
        }
        if s.delay > 0.0 {
            tag += &format!("{}+{}", if tag.is_empty() { "" } else { " " }, (s.delay * 100.0).round() / 100.0);
        }
        // the full label if it fits, else just the voice / trail tag; clipped to the cell
        let font = fid(11.0);
        let full = if tag.is_empty() { name.clone() } else { format!("{name} {tag}") };
        let fits = |t: &str| ui.fonts_mut(|f| f.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x) <= r.width() - 4.0;
        let label = if fits(&full) { full } else if tag.is_empty() { name } else { tag };
        ui.painter_at(r).text(r.center(), Align2::CENTER_CENTER, label, font, Color32::WHITE);
    }
    if let (Some((c0, r0)), Some((c1, r1))) = (d.video.grid_drag, cur) {
        let (cw, ch) = (area.width() / cols as f32, area.height() / rows as f32);
        let r = Rect::from_min_max(
            area.min + vec2(c0.min(c1) as f32 * cw, r0.min(r1) as f32 * ch),
            area.min + vec2((c0.max(c1) + 1) as f32 * cw, (r0.max(r1) + 1) as f32 * ch),
        );
        painter.rect_stroke(r, cr(3.0), Stroke::new(lw(2.0), if d.video.eraser { pal::warn() } else { pal::accent() }), egui::StrokeKind::Inside);
    }
    rect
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
        d.project.video.scenes.push(Scene { id, name: "S".into(), grid: Grid { cols: 4, rows: 2, gap: 0.0, slots: vec![] }, bg: [0; 3], layers: vec![] });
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
        assert_eq!(d.project.video.scenes[0].grid.slots, vec![Slot::new(a, 0, 0, 3, 2)]);
        // a plain click places a single cell
        d.video.paint = Some(b);
        drag(&ctx, &mut d, &mut t, cell(3.0, 1.0), cell(3.0, 1.0), PointerButton::Primary);
        assert_eq!(d.project.video.scenes[0].grid.slots.last().copied(), Some(Slot::new(b, 3, 1, 1, 1)));
        // right click clears the slot under the pointer
        drag(&ctx, &mut d, &mut t, cell(1.0, 1.0), cell(1.0, 1.0), PointerButton::Secondary);
        assert_eq!(d.project.video.scenes[0].grid.slots.len(), 1, "right click");
        // eraser drag over the remaining cell
        d.video.eraser = true;
        drag(&ctx, &mut d, &mut t, cell(2.0, 0.0), cell(3.0, 1.0), PointerButton::Primary);
        assert!(d.project.video.scenes[0].grid.slots.is_empty(), "eraser");
    }

    /// With a sub-scene selected, the grid edits that layer, inside its area; presses
    /// outside the area do nothing and the base grid is untouched.
    #[test]
    fn grid_edits_the_selected_layer() {
        let mut d = DawState::new();
        let a = d.project.tracks[0].id;
        let id = d.project.video.new_id();
        let mut sc = Scene { id, name: "S".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, slots: vec![Slot::new(a, 0, 0, 1, 1)] }, bg: [0; 3], layers: vec![] };
        let li = sc.add_layer(id + 1, 2, 2);
        sc.layers[li].area = [0.5, 0.0, 1.0, 1.0];
        d.project.video.scenes.push(sc);
        d.video.scene = Some(id);
        d.video.layer = Some(li);
        d.video.paint = Some(a);
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let r = frame(&ctx, &mut d, t, vec![]);
        let click = |ctx: &egui::Context, d: &mut DawState, t: &mut f64, at: egui::Pos2| {
            for e in [
                vec![Event::PointerMoved(at)],
                vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }],
                vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }],
                vec![],
            ] {
                *t += 1.0 / 60.0;
                frame(ctx, d, *t, e);
            }
        };
        // bottom-right quarter of the frame = the layer's cell (1, 1)
        click(&ctx, &mut d, &mut t, pos2(r.left() + r.width() * 0.9, r.top() + r.height() * 0.9));
        assert_eq!(d.project.video.scenes[0].layers[0].grid.slots, vec![Slot::new(a, 1, 1, 1, 1)]);
        // the left half is outside the layer
        click(&ctx, &mut d, &mut t, pos2(r.left() + r.width() * 0.2, r.top() + r.height() * 0.5));
        assert_eq!(d.project.video.scenes[0].layers[0].grid.slots.len(), 1);
        assert_eq!(d.project.video.scenes[0].grid.slots, vec![Slot::new(a, 0, 0, 1, 1)]);
    }

    /// Dragging a scene in the list moves it; cues keep pointing at the same scene.
    #[test]
    fn scenes_drag_to_reorder() {
        let mut d = DawState::new();
        for n in ["A", "B", "C"] {
            let id = d.project.video.new_id();
            d.project.video.scenes.push(Scene::auto(id, n, &[]));
        }
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut rects: Vec<f32> = Vec::new();
        let mut run = |d: &mut DawState, events: Vec<Event>, rects: &mut Vec<f32>| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 400.0))), time: Some(t), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                ui.set_width(150.0);
                let top = ui.cursor().top();
                scene_list(d, ui, &[]);
                *rects = vec![top];
            });
        };
        run(&mut d, vec![], &mut rects);
        // rows are 20 px plus spacing from the top: drag "A" below "C"
        let top = rects[0];
        let (from, to) = (pos2(60.0, top + 10.0), pos2(60.0, top + 80.0));
        run(&mut d, vec![Event::PointerMoved(from)], &mut rects);
        run(&mut d, vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }], &mut rects);
        for k in 1..=6 {
            run(&mut d, vec![Event::PointerMoved(from + (to - from) * (k as f32 / 6.0))], &mut rects);
        }
        run(&mut d, vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }], &mut rects);
        run(&mut d, vec![], &mut rects);
        let names: Vec<&str> = d.project.video.scenes.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["B", "C", "A"]);
    }
}
