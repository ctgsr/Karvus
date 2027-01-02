//! Top-level layout: menu + transport, side panel tabs, waveform, keyboard, status bar.

use crate::ui::HintExt as _;
use super::shortcuts::{on, Cmd};
use super::layouts;
use super::theme::*;
use super::tutorial::{mark, Spot};
use crate::app::{App, JobTarget, Mode, Tab};
use crate::dsp::effects::EffectType;
use egui::{RichText, Ui};

fn menubar(app: &mut App, ui: &mut Ui) {
    backdrop::panel(ui, egui::Panel::top("menubar"), backdrop::Place::Top, pal::top_bar(), egui::Margin::symmetric(8, 4), |ui| {
        egui::MenuBar::new().ui(ui, |ui| {
            let logo = ui.add(egui::Label::new(RichText::new("KARVUS").strong().color(pal::accent())).sense(egui::Sense::click()));
            if logo.on_hover_cursor(egui::CursorIcon::PointingHand).hint("About Karvus").clicked() {
                app.about_open = !app.about_open;
            }
            ui.add_space(6.0);
            let mut pages = egui::Rect::NOTHING;
            for (m, l) in [(Mode::Daw, "DAW"), (Mode::Video, "Video"), (Mode::Editor, "Sample editor")] {
                let on = app.mode == m;
                // (strong text has its own colour, which may not read on the chosen fill)
                let text = RichText::new(l).strong();
                let r = ui.selectable_label(on, if on { text.color(pal::selected_text()) } else { text });
                pages |= r.rect;
                if r.clicked() {
                    app.mode = m;
                }
            }
            mark(ui.ctx(), Spot::Modes, pages);
            ui.separator();
            match app.mode {
                Mode::Daw => super::daw::menus(app, ui),
                Mode::Video => super::film::menus(app, ui),
                Mode::Editor => menus(app, ui),
            }
            if ui.add(egui::Button::new("Find sounds").selected(app.finder.open)).hint("Look through a long video or recording for drums, notes and noises to sample").clicked() {
                app.finder.open = !app.finder.open;
            }
            let r = ui.add(egui::Button::new("Settings").selected(app.settings_open)).hint(format!("Theme, audio devices, plugin folders, shortcuts, tutorials… ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::Settings)));
            mark(ui.ctx(), Spot::Settings, r.rect);
            if r.clicked() {
                app.settings_open = !app.settings_open;
            }
        });
    });
}

pub fn draw(app: &mut App, ui: &mut Ui) {
    super::shortcuts::tick();
    let phone = super::phone::on();
    if phone {
        super::phone::begin(app, ui);
    } else {
        app.daw.windows.page = None;
        menubar(app, ui);
    }
    if on(ui, Cmd::Settings) {
        app.settings_open = !app.settings_open;
    }
    if on(ui, Cmd::Themes) {
        app.themes.open = !app.themes.open;
    }
    super::settings::window(app, ui);
    super::themes::window(app, ui);
    super::about::window(app, ui);
    super::crab::window(app, ui);
    super::jsfx::windows(ui.ctx());
    super::finder::window(app, ui);
    super::picker::window(app, ui);
    super::rawimport::window(app, ui);
    if app.mode == Mode::Daw {
        super::daw::draw(app, ui);
        return;
    }
    if app.mode == Mode::Video {
        super::film::draw(app, ui);
        return;
    }
    handle_drop(app, ui);
    shortcuts(app, ui);

    if phone {
        editor_on_phone(app, ui);
        return;
    }
    let lay = app.prefs.layout.clone();
    backdrop::panel(ui, layouts::edge("transport", lay.transport), backdrop::Place::Top, pal::bg(), egui::Margin::symmetric(10, 6), |ui| {
        transport(app, ui);
    });
    if let Some(p) = layouts::strip("status", lay.status) {
        backdrop::panel(ui, p, backdrop::Place::Status, pal::bg_deep(), egui::Margin::symmetric(10, 4), |ui| status_bar(app, ui));
    }
    if let Some(p) = layouts::strip("keyboard", lay.keyboard) {
        backdrop::panel(ui, p.resizable(false).exact_size(92.0), backdrop::Place::Editor, pal::bg(), egui::Margin::symmetric(10, 6), |ui| super::keyboard::keyboard(app, ui));
    }
    let side = layouts::side("side", lay.editor_side).resizable(true).default_size(430.0).size_range(340.0..=760.0);
    backdrop::panel(ui, side, backdrop::Place::Editor, pal::bg(), 10, |ui| {
        mark(ui.ctx(), Spot::EditorSide, ui.max_rect());
        side_panel(app, ui)
    });
    backdrop::central(ui, backdrop::Place::Editor, pal::bg(), 8, |ui| {
        mark(ui.ctx(), Spot::EditorWave, ui.max_rect());
        super::waveform::view(app, ui);
    });
}

/// The sample editor on a phone: the waveform over the tools, or beside them.
fn editor_on_phone(app: &mut App, ui: &mut Ui) {
    let r = ui.available_rect_before_wrap();
    let p = if r.width() > r.height() {
        egui::Panel::right("phone_editor_side").exact_size((r.width() * 0.55).min(480.0))
    } else {
        let keys = egui::Panel::bottom("phone_editor_keys").resizable(false).exact_size(92.0);
        backdrop::panel(ui, keys, backdrop::Place::Editor, pal::bg(), egui::Margin::symmetric(6, 6), |ui| super::keyboard::keyboard(app, ui));
        egui::Panel::bottom("phone_editor_tools").exact_size(r.height() * 0.5)
    };
    backdrop::panel(ui, p.resizable(false), backdrop::Place::Editor, pal::bg(), 6, |ui| side_panel(app, ui));
    backdrop::central(ui, backdrop::Place::Editor, pal::bg(), 4, |ui| super::waveform::view(app, ui));
    super::phone::message(app, ui);
}

fn handle_drop(app: &mut App, ui: &mut Ui) {
    let dropped = ui.input(|i| i.raw.dropped_files.clone());
    if let Some(f) = dropped.first().map(|f| f.path().to_path_buf()) {
        app.open(f);
    }
}

fn shortcuts(app: &mut App, ui: &mut Ui) {
    let typing = ui.memory(|m| m.focused().is_some());
    if on(ui, Cmd::Open) {
        app.open_dialog();
    }
    if on(ui, Cmd::SaveAs) {
        app.save(true);
    }
    if on(ui, Cmd::Save) {
        app.save(false);
    }
    if typing {
        return;
    }
    if on(ui, Cmd::Redo) {
        app.redo();
    }
    if on(ui, Cmd::Undo) {
        app.undo();
    }
    if on(ui, Cmd::SelectAll) {
        app.selection = Some((0, app.buf.len()));
    }
    if on(ui, Cmd::Copy) {
        app.copy();
    }
    if on(ui, Cmd::Cut) {
        app.cut();
    }
    if on(ui, Cmd::Paste) {
        app.paste();
    }
    if on(ui, Cmd::Crop) {
        app.crop_to_selection();
    }
    if on(ui, Cmd::Delete) {
        app.delete_selection();
    }
    if on(ui, Cmd::Play) {
        if app.is_playing() { app.stop() } else { app.play() }
    }
    if on(ui, Cmd::Deselect) {
        app.selection = None;
        app.stop();
    }
    if on(ui, Cmd::Home) {
        app.cursor = 0;
        app.view_start = 0.0;
    }
    if app.preview.is_some() && !(app.tab == crate::app::Tab::Drums && !app.drums.kit.pads.is_empty()) && on(ui, Cmd::Compare) {
        app.ab_compare();
    }
    if app.tab == crate::app::Tab::Tune {
        if on(ui, Cmd::QuickExport) {
            super::tune_export::quick_export_now(app);
        }
        if on(ui, Cmd::Export) {
            app.save(true);
        }
        if on(ui, Cmd::Multisample) {
            super::tune_export::start_multisample(app);
        }
        for (c, d) in [(Cmd::TuneUp, 1), (Cmd::TuneDown, -1), (Cmd::TuneOctUp, 12), (Cmd::TuneOctDown, -12)] {
            if on(ui, c) {
                app.shift_tune_target(d);
            }
        }
    }
}

pub fn menus(app: &mut App, ui: &mut Ui) {
    ui.menu_button("File", |ui| {
        if ui.button(crate::ui::shortcuts::with_key("Open…", crate::ui::shortcuts::Cmd::Open)).clicked() {
            app.open_dialog();
        }
        if ui.button(crate::ui::shortcuts::with_key("Save", crate::ui::shortcuts::Cmd::Save)).clicked() {
            app.save(false);
        }
        if ui.button(crate::ui::shortcuts::with_key("Save as…", crate::ui::shortcuts::Cmd::SaveAs)).clicked() {
            app.save(true);
        }
        if ui.button("Export selection…").clicked() {
            app.export_selection();
        }
        if ui.button("Import raw / ROM…").hint("Open headerless sample data: ROM dumps, game sound banks").clicked() {
            app.raw.open = true;
        }
        // (the file is opened again: not over unsaved work)
        if let Some(p) = app.path.clone().filter(|_| !app.dirty) {
            if let Some(h) = super::hear::menu(ui, &p) {
                crate::video::hear::choose(&p, h);
                app.open(p);
                ui.close();
            }
        }
        ui.separator();
        if app.video_src.is_some() {
            ui.checkbox(&mut app.send_video, "Send with the video").hint("Cut / reverse / stretch the video like the audio. Off: send the audio only");
        }
        if let Some(l) = app.link_label() {
            if ui.button(format!("Send back to DAW ({l})")).clicked() {
                app.send_back_to_daw();
            }
        }
        if ui.add_enabled(!app.buf.is_empty(), egui::Button::new(if app.selection.is_some_and(|(a, b)| b > a) { "Send selection to DAW as new sampler track" } else { "Send to DAW as new sampler track" })).clicked() {
            app.send_to_daw(true);
        }
        if ui.add_enabled(!app.buf.is_empty(), egui::Button::new(if app.selection.is_some_and(|(a, b)| b > a) { "Send selection to DAW as audio clip at playhead" } else { "Send to DAW as audio clip at playhead" })).clicked() {
            app.send_to_daw(false);
        }
        ui.separator();
        if ui.button("New from clipboard").clicked() {
            if let Some(c) = app.clipboard.clone() {
                app.push_undo("New from clipboard");
                app.set_buffer(c);
                app.path = None;
                app.zoom_to_fit_next = true;
            }
        }
        ui.separator();
        if ui.button("Quit").clicked() {
            ui.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    });
    ui.menu_button("Edit", |ui| {
        let undo_label = app.undo.last().map(|u| format!("Undo {}", u.2)).unwrap_or("Undo".into());
        if ui.add_enabled(!app.undo.is_empty(), egui::Button::new(crate::ui::shortcuts::with_key(&format!("{undo_label}"), crate::ui::shortcuts::Cmd::Undo))).clicked() {
            app.undo();
        }
        let redo_label = app.redo.last().map(|u| format!("Redo {}", u.2)).unwrap_or("Redo".into());
        if ui.add_enabled(!app.redo.is_empty(), egui::Button::new(crate::ui::shortcuts::with_key(&format!("{redo_label}"), crate::ui::shortcuts::Cmd::Redo))).clicked() {
            app.redo();
        }
        ui.separator();
        let sel = app.selection.is_some();
        if ui.add_enabled(sel, egui::Button::new(crate::ui::shortcuts::with_key("Cut", crate::ui::shortcuts::Cmd::Cut))).clicked() { app.cut(); }
        if ui.add_enabled(sel, egui::Button::new(crate::ui::shortcuts::with_key("Copy", crate::ui::shortcuts::Cmd::Copy))).clicked() { app.copy(); }
        if ui.add_enabled(app.clipboard.is_some(), egui::Button::new(crate::ui::shortcuts::with_key("Paste", crate::ui::shortcuts::Cmd::Paste))).clicked() { app.paste(); }
        if ui.add_enabled(sel, egui::Button::new("Delete  (Del)")).clicked() { app.delete_selection(); }
        if ui.add_enabled(sel, egui::Button::new(crate::ui::shortcuts::with_key("Crop to selection", crate::ui::shortcuts::Cmd::Crop))).clicked() { app.crop_to_selection(); }
        if ui.add_enabled(sel, egui::Button::new("Silence selection")).clicked() { app.silence_selection(); }
        ui.separator();
        if ui.button(crate::ui::shortcuts::with_key("Select all", crate::ui::shortcuts::Cmd::SelectAll)).clicked() { app.selection = Some((0, app.buf.len())); }
        if ui.add_enabled(sel, egui::Button::new("Set loop points from selection")).clicked() {
            app.push_undo("Set loop");
            app.meta.loop_points = app.selection;
        }
        if ui.add_enabled(app.meta.loop_points.is_some(), egui::Button::new("Clear loop points")).clicked() {
            app.push_undo("Clear loop");
            app.meta.loop_points = None;
        }
    });
    ui.menu_button("Process", |ui| {
        ui.label(RichText::new("Applies to selection (or everything)").color(pal::text_dim()).small());
        for (label, ty, vals) in [
            ("Normalize to -0.3 dB", EffectType::Normalize, None),
            ("Reverse", EffectType::Reverse, None),
            ("Invert polarity", EffectType::Invert, None),
            ("Remove DC offset", EffectType::DcRemove, None),
            ("Fade in", EffectType::FadeIn, None),
            ("Fade out", EffectType::FadeOut, None),
            ("Trim silence", EffectType::TrimSilence, None),
            ("Make mono", EffectType::Stereo, Some(vec![1.0, 1.0])),
            ("Make loopable (50 ms crossfade)", EffectType::MakeLoop, None),
        ] {
            if ui.button(label).clicked() {
                app.quick_effect(ty, vals);
            }
        }
        ui.separator();
        ui.menu_button("Resample to…", |ui| {
            for sr in [22050u32, 32000, 44100, 48000, 88200, 96000] {
                if ui.button(format!("{sr} Hz")).clicked() {
                    app.convert_sample_rate(sr);
                }
            }
        });
        ui.separator();
        ui.menu_button("Add to effects chain", |ui| {
            let mut cat = "";
            for &ty in EffectType::ALL {
                if ty.category() != cat {
                    cat = ty.category();
                    ui.label(RichText::new(cat).color(pal::accent()).small());
                }
                if ui.button(ty.name()).clicked() {
                    app.add_builtin(ty);
                }
            }
        });
    });
    ui.menu_button("View", |ui| {
        if ui.button("Zoom to fit").clicked() {
            app.zoom_to_fit_next = true;
        }
        if ui.button("Zoom to selection").clicked() {
            if let Some((s, e)) = app.selection {
                let w = ui.ctx().content_rect().width().max(400.0) as f64 - 460.0;
                app.spp = ((e - s) as f64 / w.max(200.0)).max(0.02);
                app.zoom_to_fit_next = false;
                app.view_start = s as f64;
            }
        }
        ui.checkbox(&mut app.follow_playhead, "Follow playhead");
        ui.checkbox(&mut app.tune.show_contour, "Show pitch contour");
    });
}

pub fn transport(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let playing = app.is_playing();
        let big = |t: &str| egui::Button::new(RichText::new(t).size(ts(16.0))).min_size(egui::vec2(38.0, 28.0));
        if ui.add(big(if playing { "Stop" } else { "Play" })).hint(format!("Play / stop ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::Play))).clicked() {
            if playing { app.stop() } else { app.play() }
        }
        let loop_btn = egui::Button::new(RichText::new("Loop").size(ts(14.0))).selected(app.loop_play).min_size(egui::vec2(38.0, 28.0));
        if ui.add(loop_btn).hint("Loop playback").clicked() {
            app.loop_play = !app.loop_play;
        }
        if let Some(p) = &app.player {
            let mut vol = p.state.lock().volume;
            if ui.add(egui::Slider::new(&mut vol, 0.0..=1.0).show_value(false)).hint("Volume").changed() {
                p.state.lock().volume = vol;
            }
            let m = {
                let mut s = p.state.lock();
                let m = s.meter;
                s.meter = [m[0] * 0.85, m[1] * 0.85];
                m
            };
            let (r, _) = ui.allocate_exact_size(egui::vec2(60.0, 18.0), egui::Sense::hover());
            for (i, v) in m.iter().enumerate() {
                let row = egui::Rect::from_min_size(r.min + egui::vec2(0.0, i as f32 * 9.0), egui::vec2(60.0, 7.0));
                ui.painter().rect_filled(row, cr(2.0), pal::meter_back());
                let wfrac = v.clamp(0.0, 1.0);
                let col = if *v > 0.98 { pal::meter_over() } else if *v > 0.7 { pal::meter_high() } else { pal::meter_low() };
                ui.painter().rect_filled(egui::Rect::from_min_size(row.min, egui::vec2(60.0 * wfrac, 7.0)), cr(2.0), col);
            }
        }
        if app.link_label().is_some() || !app.buf.is_empty() {
            ui.separator();
        }
        if let Some(v) = &app.video_src {
            let name = v.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let edited = !app.video_map.is_identity(app.buf.sample_rate);
            let tip = format!("This sample comes from {name}. With Video on, sending it to the DAW also sends the video, cut / reversed / stretched like the audio{}. Off: the audio only.", if edited { " (edited: a new video is cut when you send)" } else { "" });
            let col = if app.send_video { pal::target() } else { pal::text_dim() };
            ui.checkbox(&mut app.send_video, RichText::new(if edited { "Video (edited)" } else { "Video" }).color(col)).hint(tip);
        }
        if let Some(l) = app.link_label() {
            let r = ui.add(egui::Button::new(RichText::new("Send back to DAW").color(super::color::polarity_text(pal::apply()))).fill(pal::apply())).hint(format!("Replace the {l} with this edited sample{}", if app.send_video && app.video_src.is_some() { " and its video" } else { "" }));
            mark(ui.ctx(), Spot::EditorSend, r.rect);
            if r.clicked() {
                app.send_back_to_daw();
            }
        } else if !app.buf.is_empty() {
            let sel = app.selection.is_some_and(|(a, b)| b > a);
            let part = if sel { "the selection" } else { "this sample" };
            // like the Find sounds rows: where the sound goes, as small buttons
            let from = ui.cursor().min;
            ui.label(RichText::new(if sel { "Selection to DAW:" } else { "To DAW:" }).small().color(pal::text_dim()));
            if ui.small_button("Sampler").hint(format!("A new instrument track with a sampler playing {part} (tuned to its note)")).clicked() {
                app.send_to_daw(true);
            }
            let r = ui.small_button("Clip").hint(format!("Put {part} on an audio track at the playhead (the selected audio track, else a new one)"));
            mark(ui.ctx(), Spot::EditorSend, egui::Rect::from_min_max(from, r.rect.max));
            if r.clicked() {
                app.send_to_daw(false);
            }
            if ui.small_button("MIDI…").hint("Write this sample's notes out as MIDI in the DAW (a melody, or a whole mix with MuScriptor)").clicked() {
                let name = app.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or("sample".into());
                let buf = app.buf.clone();
                app.mode = crate::app::Mode::Daw;
                crate::ui::daw::transcribe::open_buffer(app, &name, buf);
            }
            if ui.small_button("Stems…").hint("Split this sample into vocals, instrumental, drums, bass… on new tracks in the DAW").clicked() {
                let name = app.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or("sample".into());
                let buf = app.buf.clone();
                app.mode = crate::app::Mode::Daw;
                crate::ui::daw::stems::open_buffer(app, &name, buf);
            }
            if let Some(p) = app.path.clone().filter(|_| !app.dirty) {
                ui.separator();
                if ui.button("Find sounds…").hint("Look through this file for drums, notes and noises to sample").clicked() {
                    super::finder::open_file(app, p);
                }
            }
        }
        if app.preview.is_some() {
            ui.separator();
            if ui.button("Preview").hint(format!("Play last preview: {}", app.preview_label)).clicked() {
                app.play_preview();
            }
            if ui.button(if app.preview_playing { "A/B: hearing B" } else { "A/B: hearing A" }).hint("Switch between the original (A) and the last preview (B)  (A key)").clicked() {
                app.ab_compare();
            }
        }
        ui.separator();
        // file info
        let name = app.path.as_ref().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or("(untitled)".into());
        ui.label(RichText::new(format!("{}{}", name, if app.dirty { " •" } else { "" })).strong());
        if !app.buf.is_empty() {
            ui.label(RichText::new(format!(
                "{} Hz · {} · {:.3} s",
                app.buf.sample_rate,
                if app.buf.num_channels() == 1 { "mono".to_string() } else if app.buf.num_channels() == 2 { "stereo".to_string() } else { format!("{} ch", app.buf.num_channels()) },
                app.buf.duration_secs()
            )).color(pal::text_dim()));
            if let Some(a) = &app.tune.analysis {
                if let Some(h) = a.source_hz {
                    ui.label(RichText::new(format!("{}  ({:.1} Hz)", crate::dsp::notes::describe_hz(h, app.tune.settings.a4, app.convention), h)).color(pal::contour()));
                }
            }
            if let Some(r) = app.meta.root_note {
                ui.label(RichText::new(format!("root {}", app.convention.midi_to_name(r as i32))).color(pal::target())).hint("Root note stored in the WAV smpl chunk");
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some((s, e)) = app.selection {
                let sr = app.buf.sample_rate as f64;
                ui.label(RichText::new(format!("sel {:.3}–{:.3} s ({:.3} s)", s as f64 / sr, e as f64 / sr, (e - s) as f64 / sr)).color(pal::accent()).monospace());
            }
        });
    });
}

fn status_bar(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        if let Some(job) = &app.job {
            ui.spinner();
            ui.label(format!("{}…", job.label));
        }
        super::status_text(ui, &app.status);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(e) = &app.player_error {
                ui.label(RichText::new(e).color(pal::warn()));
            } else if let Some(p) = &app.player {
                ui.label(RichText::new(format!("{} @ {} Hz", p.device_name, p.device_rate)).color(pal::text_dim()).small());
            }
        });
    });
}

fn side_panel(app: &mut App, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        for (t, label) in [
            (Tab::Improve, "Improve"),
            (Tab::Tune, "Tune"),
            (Tab::StretchPitch, "Stretch/Pitch"),
            (Tab::Effects, "Effects"),
            (Tab::Plugins, "Plugins"),
            (Tab::Drums, "Drums"),
            (Tab::Sandbox, "Sandbox"),
            (Tab::Settings, "Settings"),
        ] {
            let text = if t == Tab::Effects && !app.chain.is_empty() { format!("{label} ({})", app.chain.len()) } else { label.to_string() };
            if ui.selectable_label(app.tab == t, RichText::new(text).size(ts(14.0))).clicked() {
                app.tab = t;
            }
        }
    });
    ui.separator();
    let scope = match app.selection {
        Some((s, e)) => format!("Acts on: selection ({:.3} s)", (e - s) as f64 / app.buf.sample_rate.max(1) as f64),
        None => "Acts on: whole sample".to_string(),
    };
    if !matches!(app.tab, Tab::Plugins | Tab::Settings) {
        ui.label(RichText::new(scope).color(pal::text_dim()).small());
    }
    // (Settings scrolls its page under its own tabs)
    if app.tab == Tab::Settings {
        super::settings::panel(app, ui);
        return;
    }
    // (sideways on a phone: a row that is too wide would push the panel off the screen)
    egui::ScrollArea::new([super::phone::on(), true]).auto_shrink([false, false]).show(ui, |ui| match app.tab {
        Tab::Improve => super::improve::panel(app, ui),
        Tab::Tune => super::tune::panel(app, ui),
        Tab::StretchPitch => super::stretch::panel(app, ui),
        Tab::Effects => super::effects::panel(app, ui),
        Tab::Plugins => super::plugins::panel(app, ui),
        Tab::Drums => super::drums::panel(app, ui),
        Tab::Sandbox => super::sandbox::panel(app, ui),
        Tab::Settings => {}
    });
}

/// Preview / Apply button pair used by several panels.
pub fn preview_apply(ui: &mut Ui, busy: bool) -> Option<JobTarget> {
    let mut r = None;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(!busy, |ui| {
            if ui.add(egui::Button::new(RichText::new("Preview").size(ts(15.0))).min_size(egui::vec2(110.0, 30.0))).hint("Render and listen without changing the sample").clicked() {
                r = Some(JobTarget::Preview);
            }
            if ui.add(egui::Button::new(RichText::new("Apply").size(ts(15.0)).color(super::color::polarity_text(pal::apply()))).fill(pal::apply()).min_size(egui::vec2(110.0, 30.0))).hint("Replace the selection / sample (undoable)").clicked() {
                r = Some(JobTarget::Apply);
            }
        });
    });
    r
}
