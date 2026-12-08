//! DAW mode: transport, file browser, arrangement, piano roll, instrument & mixer panels.

pub mod arrange;
pub mod instrument;
pub mod mixer;
pub mod pianoroll;

use super::theme::*;
use crate::app::App;
use crate::daw::{BottomTab, ExportDest};
use egui::{Color32, Key, KeyboardShortcut, Modifiers, RichText, Ui};
use std::path::PathBuf;

pub const TRACK_COLORS: [Color32; 8] = [
    Color32::from_rgb(255, 79, 154),
    Color32::from_rgb(86, 214, 255),
    Color32::from_rgb(170, 255, 120),
    Color32::from_rgb(255, 190, 90),
    Color32::from_rgb(180, 140, 255),
    Color32::from_rgb(255, 120, 90),
    Color32::from_rgb(90, 230, 200),
    Color32::from_rgb(240, 240, 120),
];

pub fn track_color(i: usize) -> Color32 {
    TRACK_COLORS[i % TRACK_COLORS.len()]
}

pub const AUDIO_EXT: [&str; 8] = ["wav", "mp3", "flac", "ogg", "aiff", "aif", "m4a", "opus"];

pub fn is_audio(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| AUDIO_EXT.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

pub fn draw(app: &mut App, ui: &mut Ui) {
    shortcuts(app, ui);
    computer_keyboard(app, ui);
    egui::Panel::top("daw_transport").frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(10, 6))).show(ui, |ui| transport(app, ui));
    egui::Panel::bottom("daw_status").frame(egui::Frame::new().fill(BG_DEEP).inner_margin(egui::Margin::symmetric(10, 4))).show(ui, |ui| status(app, ui));
    if app.daw.bottom_open {
        egui::Panel::bottom("daw_bottom")
            .resizable(true)
            .default_size(420.0)
            .size_range(160.0..=900.0)
            .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::same(6)))
            .show(ui, |ui| bottom(app, ui));
    }
    egui::Panel::left("daw_browser")
        .resizable(true)
        .default_size(220.0)
        .size_range(150.0..=480.0)
        .frame(egui::Frame::new().fill(BG_DEEP).inner_margin(egui::Margin::same(6)))
        .show(ui, |ui| browser(app, ui));
    egui::CentralPanel::default().frame(egui::Frame::new().fill(BG_DEEP)).show(ui, |ui| arrange::view(app, ui));
}

pub fn menus(app: &mut App, ui: &mut Ui) {
    ui.menu_button("Project", |ui| {
        if ui.button("New project").clicked() {
            app.daw.new_project();
        }
        if ui.button("Open project…  (Ctrl+O)").clicked() {
            open_project_dialog(app);
        }
        if ui.button("Save project  (Ctrl+S)").clicked() {
            save_project(app, false);
        }
        if ui.button("Save project as…  (Ctrl+Shift+S)").clicked() {
            save_project(app, true);
        }
        ui.separator();
        if ui.button("Import audio as clip…").clicked() {
            if let Some(files) = rfd::FileDialog::new().add_filter("Audio", &AUDIO_EXT).pick_files() {
                let beat = app.daw.position_beats();
                for f in files {
                    import_audio(app, &f, None, beat);
                }
            }
        }
        ui.separator();
        if ui.button("Export mixdown to WAV…").clicked() {
            if let Some(p) = rfd::FileDialog::new().add_filter("WAV", &["wav"]).set_file_name(format!("{}.wav", app.daw.project.name)).save_file() {
                app.daw.start_export(ExportDest::File(p));
            }
        }
        if ui.button("Mixdown -> sample editor").on_hover_text("Render the song and open it in the sample editor").clicked() {
            app.daw.start_export(ExportDest::Editor);
        }
    });
    ui.menu_button("Track", |ui| {
        if ui.button("Add instrument track").clicked() {
            app.daw.add_track(crate::daw::project::TrackKind::Instrument);
        }
        if ui.button("Add audio track").clicked() {
            app.daw.add_track(crate::daw::project::TrackKind::Audio);
        }
        ui.separator();
        if let Some(id) = app.daw.selected_track {
            if ui.button("Delete selected track").clicked() {
                app.daw.remove_track(id);
            }
        }
        if ui.button("Panic (all notes off)").clicked() {
            app.daw.engine.shared.panic();
        }
    });
    ui.menu_button("Edit", |ui| {
        if ui.add_enabled(!app.daw.undo.is_empty(), egui::Button::new("Undo  (Ctrl+Z)")).clicked() {
            app.daw.undo();
        }
        if ui.add_enabled(!app.daw.redo.is_empty(), egui::Button::new("Redo  (Ctrl+Shift+Z)")).clicked() {
            app.daw.redo();
        }
        ui.separator();
        if let Some(c) = app.daw.selected_clip {
            if ui.button("Duplicate clip  (Ctrl+D)").clicked() {
                app.daw.duplicate_clip(c);
            }
            if ui.button("Delete clip  (Del)").clicked() {
                app.daw.delete_clip(c);
            }
        }
    });
}

fn shortcuts(app: &mut App, ui: &mut Ui) {
    let cmd = |k: Key| KeyboardShortcut::new(Modifiers::COMMAND, k);
    let cmd_shift = |k: Key| KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, k);
    if ui.input_mut(|i| i.consume_shortcut(&cmd_shift(Key::S))) {
        save_project(app, true);
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::S))) {
        save_project(app, false);
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::O))) {
        open_project_dialog(app);
    }
    let typing = ui.memory(|m| m.focused().is_some());
    if typing {
        return;
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd_shift(Key::Z)) || i.consume_shortcut(&cmd(Key::Y))) {
        app.daw.redo();
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::Z))) {
        app.daw.undo();
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
        app.daw.toggle_play();
    }
    let pr_focus = app.daw.bottom_open && app.daw.bottom == BottomTab::PianoRoll;
    let note_dup = pr_focus && pianoroll::keys(app, ui);
    if !note_dup && ui.input_mut(|i| i.consume_shortcut(&cmd(Key::D))) {
        if let Some(c) = app.daw.selected_clip {
            app.daw.duplicate_clip(c);
        }
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace)) {
        let has_sel_notes = app.daw.selected_notes_mut().map(|n| n.iter().any(|n| n.selected)).unwrap_or(false);
        if pr_focus && has_sel_notes {
            app.daw.push_undo();
            if let Some(n) = app.daw.selected_notes_mut() {
                n.retain(|n| !n.selected);
            }
            app.daw.snap_dirty = true;
        } else if let Some(c) = app.daw.selected_clip {
            app.daw.delete_clip(c);
        }
    }
    if pr_focus && ui.input_mut(|i| i.consume_shortcut(&cmd(Key::A))) {
        if let Some(n) = app.daw.selected_notes_mut() {
            for n in n.iter_mut() {
                n.selected = true;
            }
        }
    }
}

/// Computer keyboard plays the selected track (same layout as the sample editor).
fn computer_keyboard(app: &mut App, ui: &mut Ui) {
    let typing = ui.memory(|m| m.focused().is_some());
    let Some(track) = app.daw.selected_track else { return };
    if typing || !app.keyboard_enabled {
        return;
    }
    let base = (5 + app.daw.kb_octave).clamp(0, 9) * 12;
    let (pressed, released): (Vec<i32>, Vec<i32>) = ui.input(|i| {
        let ok = !i.modifiers.command && !i.modifiers.alt;
        (
            super::keyboard::KEYMAP.iter().filter(|(k, _)| ok && i.key_pressed(*k)).map(|(_, o)| base + o).collect(),
            super::keyboard::KEYMAP.iter().filter(|(k, _)| i.key_released(*k)).map(|(_, o)| base + o).collect(),
        )
    });
    for m in pressed {
        if (0..128).contains(&m) && !app.daw.held_live.contains(&(track, m as u8)) {
            app.daw.live_note(track, m as u8, true);
            app.daw.held_live.push((track, m as u8));
        }
    }
    for m in released {
        let held: Vec<(u64, u8)> = app.daw.held_live.iter().filter(|(_, k)| *k as i32 == m).copied().collect();
        for (t, k) in held {
            app.daw.live_note(t, k, false);
        }
        app.daw.held_live.retain(|(_, k)| *k as i32 != m);
    }
}

fn transport(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    ui.horizontal_wrapped(|ui| {
        let playing = d.engine.shared.is_playing();
        let big = |t: &str| egui::Button::new(RichText::new(t).size(16.0)).min_size(egui::vec2(52.0, 28.0));
        if ui.add(big(if playing { "Pause" } else { "Play" }).selected(playing)).on_hover_text("Play / pause (Space)").clicked() {
            if playing {
                d.engine.shared.stop();
            } else {
                d.play();
            }
        }
        if ui.add(big("Stop")).on_hover_text("Stop: back to where playback started; again: back to the start").clicked() {
            d.stop();
        }
        // position
        let beats = d.position_beats();
        let bpb = d.project.beats_per_bar.max(1) as f64;
        let bar = (beats / bpb).floor() as i64 + 1;
        let beat = (beats % bpb).floor() as i64 + 1;
        let tick = ((beats.fract()) * 96.0) as i64;
        let secs = d.project.beats_to_secs(beats);
        ui.label(RichText::new(format!("{bar:>3}.{beat}.{tick:02}")).monospace().size(18.0).color(ACCENT));
        ui.label(RichText::new(format!("{}:{:06.3}", (secs / 60.0) as i64, secs % 60.0)).monospace().color(TEXT_DIM));
        ui.separator();
        ui.label("BPM");
        if ui.add(egui::DragValue::new(&mut d.project.bpm).range(20.0..=999.0).speed(0.2).fixed_decimals(2)).changed() {
            d.snap_dirty = true;
        }
        ui.label("Bar");
        if ui.add(egui::DragValue::new(&mut d.project.beats_per_bar).range(1..=16)).on_hover_text("Beats per bar").changed() {
            d.snap_dirty = true;
        }
        ui.label(RichText::new("/4").color(TEXT_DIM));
        ui.separator();
        if ui.add(egui::Button::new("Loop").selected(d.project.loop_on)).on_hover_text("Loop region (Ctrl+drag on the ruler to set it)").clicked() {
            d.project.loop_on = !d.project.loop_on;
            d.snap_dirty = true;
        }
        if ui.add(egui::Button::new("Metronome").selected(d.project.metronome)).clicked() {
            d.project.metronome = !d.project.metronome;
            d.snap_dirty = true;
        }
        ui.toggle_value(&mut d.follow, "Follow");
        ui.separator();
        ui.label("Snap");
        snap_combo(ui, "arr_snap", &mut d.snap);
        ui.label("Zoom");
        // keep the playhead (if visible) or the left edge in place
        let anchor = ((d.position_beats() - d.view_beat) as f32 * d.px_per_beat).clamp(0.0, 600.0);
        if ui.small_button("-").on_hover_text("Zoom out (Ctrl+wheel over the timeline)").clicked() {
            arrange::zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, 1.0 / 1.4, anchor, 2.0, 600.0);
        }
        if ui.small_button("+").on_hover_text("Zoom in (Ctrl+wheel over the timeline)").clicked() {
            arrange::zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, 1.4, anchor, 2.0, 600.0);
        }
        ui.separator();
        ui.label("Master");
        if ui.add(egui::Slider::new(&mut d.project.master_volume, 0.0..=1.5).show_value(false)).changed() {
            d.snap_dirty = true;
        }
        meter(ui, d.master_meter, 70.0);
        if let Some(job) = &d.export {
            ui.separator();
            ui.spinner();
            ui.label(format!("Rendering {:.0}%", job.progress.load(std::sync::atomic::Ordering::Relaxed) as f32 / 10.0));
        }
    });
}

pub fn snap_combo(ui: &mut Ui, id: &str, snap: &mut f64) {
    const SNAPS: [(f64, &str); 9] = [(0.0, "Off"), (4.0, "Bar"), (2.0, "1/2"), (1.0, "Beat"), (0.5, "1/8"), (1.0 / 3.0, "1/8T"), (0.25, "1/16"), (1.0 / 6.0, "1/16T"), (0.125, "1/32")];
    let cur = SNAPS.iter().find(|(v, _)| (*v - *snap).abs() < 1e-9).map(|(_, l)| *l).unwrap_or("?");
    egui::ComboBox::from_id_salt(id).selected_text(cur).width(64.0).show_ui(ui, |ui| {
        for (v, l) in SNAPS {
            ui.selectable_value(snap, v, l);
        }
    });
}

pub fn snap_beat(b: f64, snap: f64) -> f64 {
    if snap <= 0.0 { b } else { (b / snap).round() * snap }
}

pub fn snap_floor(b: f64, snap: f64) -> f64 {
    if snap <= 0.0 { b } else { (b / snap).floor() * snap }
}

pub fn meter(ui: &mut Ui, m: [f32; 2], w: f32) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 16.0), egui::Sense::hover());
    for (i, v) in m.iter().enumerate() {
        let row = egui::Rect::from_min_size(r.min + egui::vec2(0.0, i as f32 * 8.0), egui::vec2(w, 6.0));
        ui.painter().rect_filled(row, 2.0, BG_DEEP);
        let col = if *v > 0.98 { Color32::RED } else if *v > 0.7 { WARN } else { GOOD };
        ui.painter().rect_filled(egui::Rect::from_min_size(row.min, egui::vec2(w * v.clamp(0.0, 1.0), 6.0)), 2.0, col);
    }
}

fn status(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let msg = app.daw.status.clone().unwrap_or_else(|| app.status.clone());
        ui.label(RichText::new(msg).color(TEXT_DIM));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let e = &app.daw.engine;
            if let Some(err) = &e.error {
                ui.label(RichText::new(format!("Audio: {err}")).color(WARN));
            } else {
                ui.label(RichText::new(format!("{} @ {} Hz", e.device_name, e.sample_rate())).color(TEXT_DIM).small());
            }
            if !app.daw.bottom_open && ui.small_button("Show panel").clicked() {
                app.daw.bottom_open = true;
            }
        });
    });
}

fn bottom(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        for (t, l) in [(BottomTab::Instrument, "Instrument"), (BottomTab::PianoRoll, "Piano roll"), (BottomTab::Mixer, "Mixer")] {
            if ui.selectable_label(app.daw.bottom == t, RichText::new(l).size(14.0)).clicked() {
                app.daw.bottom = t;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Hide").clicked() {
                app.daw.bottom_open = false;
            }
            if let Some(t) = app.daw.selected_track.and_then(|id| app.daw.project.track(id)) {
                ui.label(RichText::new(&t.name).strong().color(track_color(t.color)));
            }
        });
    });
    ui.separator();
    match app.daw.bottom {
        BottomTab::PianoRoll => pianoroll::view(app, ui),
        BottomTab::Instrument => instrument::view(app, ui),
        BottomTab::Mixer => mixer::view(app, ui),
    }
}

// ---------------------------------------------------------------- browser

fn browser(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    ui.label(RichText::new("BROWSER").small().strong().color(ACCENT));
    ui.horizontal(|ui| {
        if ui.small_button("Up").clicked() {
            if let Some(p) = d.browser_dir.parent() {
                d.browser_dir = p.to_path_buf();
            }
        }
        if ui.small_button("Home").clicked() {
            if let Some(h) = std::env::var_os("HOME") {
                d.browser_dir = PathBuf::from(h);
            }
        }
        if ui.small_button("Pick…").clicked() {
            if let Some(p) = rfd::FileDialog::new().set_directory(&d.browser_dir).pick_folder() {
                d.browser_dir = p;
            }
        }
    });
    ui.label(RichText::new(d.browser_dir.display().to_string()).small().color(TEXT_DIM));
    ui.add(egui::TextEdit::singleline(&mut d.browser_filter).hint_text("filter…").desired_width(f32::INFINITY));
    if d.browser_cache.as_ref().map(|(p, _)| p != &d.browser_dir).unwrap_or(true) {
        let mut entries: Vec<(String, PathBuf, bool)> = std::fs::read_dir(&d.browser_dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let p = e.path();
                        let name = e.file_name().to_string_lossy().to_string();
                        if name.starts_with('.') {
                            return None;
                        }
                        let dir = p.is_dir();
                        if dir || is_audio(&p) || p.extension().map(|e| e == "karvus").unwrap_or(false) {
                            Some((name, p, dir))
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        entries.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.to_lowercase().cmp(&b.0.to_lowercase())));
        d.browser_cache = Some((d.browser_dir.clone(), entries));
    }
    let entries = d.browser_cache.as_ref().map(|(_, e)| e.clone()).unwrap_or_default();
    let f = d.browser_filter.to_lowercase();
    let mut go: Option<PathBuf> = None;
    let mut open_project: Option<PathBuf> = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (name, path, dir) in entries.iter() {
            if !f.is_empty() && !name.to_lowercase().contains(&f) {
                continue;
            }
            if *dir {
                if ui.add(egui::Label::new(RichText::new(format!("[{name}]")).color(WARN)).sense(egui::Sense::click()).truncate()).clicked() {
                    go = Some(path.clone());
                }
            } else if path.extension().map(|e| e == "karvus").unwrap_or(false) {
                if ui.add(egui::Label::new(RichText::new(name).color(GOOD)).sense(egui::Sense::click()).truncate()).on_hover_text("Click to open project").clicked() {
                    open_project = Some(path.clone());
                }
            } else {
                let id = ui.scope_id().with(("browser_file", path));
                let r = ui
                    .dnd_drag_source(id, path.clone(), |ui| {
                        ui.add(egui::Label::new(RichText::new(name).color(WAVE)).selectable(false).truncate());
                    })
                    .response;
                if r.clicked() {
                    if let Ok((b, _)) = crate::daw::DawState::load_audio(path, d.engine.sample_rate()) {
                        d.engine.shared.preview(b);
                    }
                }
                r.on_hover_text("Click: preview. Drag onto a track: audio clip. Drag onto the sampler: load sample.");
            }
        }
    });
    if let Some(p) = go {
        d.browser_dir = p;
    }
    if let Some(p) = open_project {
        open_project_path(app, &p);
    }
}

// ---------------------------------------------------------------- project files

pub fn import_audio(app: &mut App, path: &std::path::Path, track: Option<u64>, beat: f64) {
    let sr = app.daw.engine.sample_rate();
    match crate::daw::DawState::load_audio(path, sr) {
        Ok((b, _)) => {
            let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            app.daw.add_audio_clip(track, beat, b, &name, Some(path.to_path_buf()));
        }
        Err(e) => app.daw.status = Some(format!("Could not open {}: {e}", path.display())),
    }
}

fn save_project(app: &mut App, save_as: bool) {
    let path = match (&app.daw.project.path, save_as) {
        (Some(p), false) => p.clone(),
        _ => match rfd::FileDialog::new().add_filter("Karvus project", &["karvus"]).set_file_name(format!("{}.karvus", app.daw.project.name)).save_file() {
            Some(mut p) => {
                if p.extension().is_none() {
                    p.set_extension("karvus");
                }
                p
            }
            None => return,
        },
    };
    match crate::daw::file::save(&app.daw, &path) {
        Ok(()) => {
            app.daw.project.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            app.daw.project.path = Some(path.clone());
            app.daw.status = Some(format!("Saved {}", path.display()));
        }
        Err(e) => app.daw.status = Some(format!("Save failed: {e:#}")),
    }
}

fn open_project_dialog(app: &mut App) {
    if let Some(p) = rfd::FileDialog::new().add_filter("Karvus project", &["karvus"]).pick_file() {
        open_project_path(app, &p);
    }
}

pub fn open_project_path(app: &mut App, p: &std::path::Path) {
    match crate::daw::file::load(&mut app.daw, p) {
        Ok(w) if w.is_empty() => app.daw.status = Some(format!("Opened {}", p.display())),
        Ok(w) => app.daw.status = Some(format!("Opened with problems: {}", w.join("; "))),
        Err(e) => app.daw.status = Some(format!("Open failed: {e:#}")),
    }
}
