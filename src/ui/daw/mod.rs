//! DAW mode: transport, file browser, arrangement, piano roll, instrument & mixer panels.

pub mod arrange;
pub mod bin;
pub mod automation;
pub mod builtin;
pub mod inspector;
pub mod instrument;
pub mod mixer;
pub mod patterns;
pub mod pianoroll;
pub mod render;
pub mod share;
pub mod strip;
pub mod transcribe;
pub mod video;

use super::theme::*;
use crate::app::{App, Pending};
use crate::daw::Win;
use egui::{Color32, Id, Key, KeyboardShortcut, Modifiers, RichText, Ui};
use std::path::PathBuf;

/// How many track colours there are (`Track::color` indexes them, wrapping).
pub const TRACK_COLOR_COUNT: usize = 12;

/// A track colour: hues spread around the circle at one lightness and chroma (OKLCH, see
/// `ui::color::track_hue_color`), in an order that keeps neighbouring tracks apart.
pub fn track_color(i: usize) -> Color32 {
    use std::sync::OnceLock;
    const ORDER: [usize; TRACK_COLOR_COUNT] = [0, 6, 3, 9, 1, 7, 4, 10, 2, 8, 5, 11];
    static CACHE: OnceLock<[[Color32; TRACK_COLOR_COUNT]; 2]> = OnceLock::new();
    let c = CACHE.get_or_init(|| [true, false].map(|dark| std::array::from_fn(|k| crate::ui::color::track_hue_color(crate::ui::color::TRACK_HUES[ORDER[k]], dark))));
    c[pal::is_light() as usize][i % TRACK_COLOR_COUNT]
}

/// Audio files and videos (whose sound is used, and whose picture shows in the video).
pub const MEDIA_EXT: [&str; 18] = ["wav", "mp3", "flac", "ogg", "aiff", "aif", "m4a", "opus", "mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "mpg", "mpeg"];

/// A Karvus project, or an FL Studio project to import.
pub fn is_project(p: &std::path::Path) -> bool {
    p.extension().map(|e| e == "karvus").unwrap_or(false) || crate::daw::flp::is_flp(p)
}

/// Import a MIDI file: onto `track` as one clip, or as new tracks.
pub fn import_midi(app: &mut App, p: &std::path::Path, track: Option<u64>, beat: f64) {
    let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    match crate::daw::midi_import::read(p) {
        Ok(f) if f.parts.is_empty() => app.daw.status = Some(format!("{} has no notes", p.display())),
        Ok(f) => {
            let inst = track.filter(|t| app.daw.project.track(*t).is_some_and(|t| t.kind == crate::daw::project::TrackKind::Instrument));
            match inst {
                Some(t) => {
                    crate::daw::midi_import::import_clip(&mut app.daw, &f, &name, t, beat);
                    app.daw.status = Some(format!("Imported {name}: {} notes", f.parts.iter().map(|p| p.notes.len()).sum::<usize>()));
                }
                None => {
                    let ids = crate::daw::midi_import::import_tracks(&mut app.daw, &f, &name, beat);
                    app.daw.status = Some(format!("Imported {name}: {} tracks", ids.len()));
                }
            }
        }
        Err(e) => app.daw.status = Some(format!("Couldn't read {}: {e:#}", p.display())),
    }
}

pub fn is_audio(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| MEDIA_EXT.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

pub fn draw(app: &mut App, ui: &mut Ui) {
    shortcuts(app, ui);
    computer_keyboard(app, ui);
    egui::Panel::top("daw_transport").frame(egui::Frame::new().fill(pal::bg()).inner_margin(egui::Margin::symmetric(10, 6))).show(ui, |ui| transport(app, ui));
    egui::Panel::bottom("daw_status").frame(egui::Frame::new().fill(pal::bg_deep()).inner_margin(egui::Margin::symmetric(10, 4))).show(ui, |ui| status(app, ui));
    if app.daw.inspector.open {
        egui::Panel::left("daw_inspector")
            .resizable(true)
            .default_size(250.0)
            .size_range(200.0..=420.0)
            .frame(egui::Frame::new().fill(pal::bg()).inner_margin(egui::Margin::same(6)))
            .show(ui, |ui| inspector::view(app, ui));
    }
    if app.daw.inspector.browser {
        egui::Panel::right("daw_browser")
            .resizable(true)
            .default_size(240.0)
            .size_range(160.0..=480.0)
            .frame(egui::Frame::new().fill(pal::bg()).inner_margin(egui::Margin::same(6)))
            .show(ui, |ui| side_browser(app, ui));
    }
    egui::CentralPanel::default().frame(egui::Frame::new().fill(pal::bg_deep())).show(ui, |ui| arrange::view(app, ui));
    windows(app, ui);
    transcribe::window(app, ui);
    share::window(app, ui);
}

/// Where a window first appears, inside `area` (the screen).
fn default_rect(w: Win, area: egui::Rect) -> egui::Rect {
    let (l, t, r, b) = (area.left() + 230.0, area.top() + 90.0, area.right() - 10.0, area.bottom() - 40.0);
    let bottom = |h: f32| egui::Rect::from_min_max(egui::pos2(l, (b - h).max(t)), egui::pos2(r.min(l + 1180.0), b));
    match w {
        Win::Instrument | Win::PianoRoll | Win::Automation => bottom(430.0),
        Win::Mixer => bottom(340.0),
        Win::Patterns => egui::Rect::from_min_size(egui::pos2(l, t), egui::vec2(300.0, 420.0)),
        Win::Video => egui::Rect::from_min_size(egui::pos2(l, (b - 400.0).max(t)), egui::vec2(640.0, 400.0)),
        Win::Render => egui::Rect::from_min_size(egui::pos2(((l + r) / 2.0 - 220.0).max(l), t + 20.0), egui::vec2(440.0, 520.0)),
        Win::Preview => egui::Rect::from_min_size(egui::pos2(r - 480.0, t), egui::vec2(480.0, 300.0)),
    }
}

/// The floating windows. A window comes to the front when it is opened; the one used last
/// gets the keyboard (piano roll shortcuts).
fn windows(app: &mut App, ui: &mut Ui) {
    let area = ui.ctx().content_rect();
    let pressed = ui.input(|i| i.pointer.any_pressed());
    for w in Win::ALL {
        if !app.daw.is_open(w) {
            continue;
        }
        let mut open = true;
        let frame = egui::Frame::window(ui.style()).fill(pal::bg()).inner_margin(egui::Margin::same(6));
        let r = egui::Window::new(w.title())
            .id(egui::Id::NULL.with(("karvus_window", w as usize)))
            .open(&mut open)
            .default_rect(default_rect(w, area))
            .resizable(true)
            .collapsible(true)
            .constrain_to(area)
            .frame(frame)
            .show(ui.ctx(), |ui| {
                ui.set_min_size(egui::vec2(260.0, 120.0));
                match w {
                    Win::Instrument => instrument::view(app, ui),
                    Win::PianoRoll => pianoroll::view(app, ui),
                    Win::Patterns => patterns::view(app, ui),
                    Win::Mixer => mixer::view(app, ui),
                    Win::Automation => automation::view(&mut app.daw, ui),
                    Win::Video => video::editor(app, ui),
                    Win::Preview => video::preview(app, ui),
                    Win::Render => render::view(app, ui),
                }
            });
        if let Some(r) = r {
            if pressed && r.response.contains_pointer() {
                app.daw.windows.focus = w;
            }
            if app.daw.windows.raise == Some(w) {
                ui.ctx().move_to_top(r.response.layer_id);
                app.daw.windows.raise = None;
            }
        }
        if !open {
            app.daw.windows.open[w as usize] = false;
        }
    }
}

/// Buttons that show / hide the windows.
fn window_buttons(app: &mut App, ui: &mut Ui) {
    for w in Win::ALL.into_iter().filter(|w| *w != Win::Render) {
        let open = app.daw.is_open(w);
        if ui.add(egui::Button::new(w.title()).selected(open)).on_hover_text(format!("Show / hide the {} window ({:?})", w.title().to_lowercase(), w.key())).clicked() {
            app.daw.toggle(w);
        }
    }
    ui.separator();
    let busy = app.daw.render.as_ref().map(|j| j.progress.load(std::sync::atomic::Ordering::Relaxed) as f32 / 10.0);
    let label = match busy {
        Some(p) => format!("Rendering {p:.0}%"),
        None => "Render…".into(),
    };
    let b = egui::Button::new(RichText::new(label).strong().color(if app.daw.is_open(Win::Render) { Color32::BLACK } else { pal::accent() })).fill(if app.daw.is_open(Win::Render) { pal::accent() } else { pal::bg_raised() });
    if ui.add(b).on_hover_text("Render the song to an audio or video file (F5)").clicked() {
        app.daw.toggle(Win::Render);
    }
}

/// Project > Recent projects: the last opened / saved projects, newest first.
fn recent_menu(app: &mut App, ui: &mut Ui) {
    let list = crate::recent::list();
    ui.add_enabled_ui(!list.is_empty(), |ui| {
        ui.menu_button("Recent projects", |ui| {
            let mut open = None;
            for p in &list {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let dir = p.parent().map(|d| crate::ui::home_short(d)).unwrap_or_default();
                let exists = p.exists();
                let text = if exists { RichText::new(&name) } else { RichText::new(format!("{name} (missing)")).color(pal::text_dim()) };
                let r = ui.add_enabled(exists, egui::Button::new(text).right_text(RichText::new(dir).small().color(pal::text_dim()))).on_hover_text(p.display().to_string());
                if r.clicked() {
                    open = Some(p.clone());
                    ui.close();
                }
            }
            ui.separator();
            if list.iter().any(|p| !p.exists()) && ui.button("Remove missing").clicked() {
                for p in list.iter().filter(|p| !p.exists()) {
                    crate::recent::remove(p);
                }
            }
            if ui.button("Clear list").clicked() {
                crate::recent::clear();
                ui.close();
            }
            if let Some(p) = open {
                replace_project(app, Pending::Open(p));
            }
        });
    });
}

pub fn menus(app: &mut App, ui: &mut Ui) {
    ui.menu_button("Project", |ui| {
        if ui.button("New project").clicked() {
            replace_project(app, Pending::New);
        }
        if ui.button("Open project…  (Ctrl+O)").clicked() {
            replace_project(app, Pending::OpenDialog);
        }
        recent_menu(app, ui);
        if ui.button("Save project  (Ctrl+S)").clicked() {
            let _ = save_project(app, false);
        }
        if ui.button("Save project as…  (Ctrl+Shift+S)").clicked() {
            let _ = save_project(app, true);
        }
        ui.separator();
        if ui.button("Import MIDI file (.mid)…").on_hover_text("Add the file's parts as new instrument tracks at the playhead (an empty project also takes its tempo and time signature). Or drop a .mid on an instrument track for one clip.").clicked() {
            if let Some(f) = rfd::FileDialog::new().add_filter("MIDI file", &["mid", "midi", "smf", "rmi"]).pick_file() {
                let beat = snap_beat(app.daw.position_beats(), 1.0);
                import_midi(app, &f, None, beat);
            }
            ui.close();
        }
        if ui.button("Import audio / video as clip…").clicked() {
            if let Some(files) = rfd::FileDialog::new().add_filter("Audio or video", &MEDIA_EXT).pick_files() {
                let beat = app.daw.position_beats();
                for f in files {
                    import_audio(app, &f, None, beat);
                }
            }
        }
        ui.separator();
        if ui.button("Render audio / video…  F5").on_hover_text("Choose formats and render the song to a file").clicked() {
            app.daw.show(Win::Render);
            ui.close();
        }
        if ui.button("Mixdown -> sample editor").on_hover_text("Render the song and open it in the sample editor").clicked() {
            app.daw.start_export();
            ui.close();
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
        let n = app.daw.selected_clips().len();
        let what = if n > 1 { format!("{n} clips") } else { "clip".into() };
        if ui.add_enabled(n > 0, egui::Button::new(format!("Cut {what}  (Ctrl+X)"))).clicked() {
            clip_copy(app, ui);
            app.daw.cut_clips();
            ui.close();
        }
        if ui.add_enabled(n > 0, egui::Button::new(format!("Copy {what}  (Ctrl+C)"))).clicked() {
            clip_copy(app, ui);
            ui.close();
        }
        let m = app.daw.clip_clipboard.len();
        if ui.add_enabled(m > 0, egui::Button::new(if m > 1 { format!("Paste {m} clips  (Ctrl+V)") } else { "Paste  (Ctrl+V)".into() })).on_hover_text("At the playhead, on the selected track (Ctrl+V pastes where the pointer is)").clicked() {
            app.daw.paste_clips(None);
            ui.close();
        }
        if ui.add_enabled(n > 0, egui::Button::new(format!("Duplicate {what}  (Ctrl+D)"))).clicked() {
            app.daw.duplicate_clips();
            ui.close();
        }
        if ui.add_enabled(n > 0, egui::Button::new(format!("Delete {what}  (Del)"))).clicked() {
            app.daw.delete_clips();
            ui.close();
        }
        ui.separator();
        if ui.button("Select all clips  (Ctrl+A)").clicked() {
            app.daw.select_all_clips();
            ui.close();
        }
    });
}

/// Copy the selected clips, and say so.
fn clip_copy(app: &mut App, ui: &Ui) {
    let n = app.daw.copy_clips();
    if n > 0 {
        // something on the system clipboard, so the next Ctrl+V arrives
        ui.ctx().copy_text(format!("{n} Karvus clip(s)"));
        app.daw.status = Some(format!("Copied {n} clip{}", if n == 1 { "" } else { "s" }));
    }
}

fn shortcuts(app: &mut App, ui: &mut Ui) {
    let cmd = |k: Key| KeyboardShortcut::new(Modifiers::COMMAND, k);
    let cmd_shift = |k: Key| KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, k);
    if ui.input_mut(|i| i.consume_shortcut(&cmd_shift(Key::S))) {
        let _ = save_project(app, true);
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::S))) {
        let _ = save_project(app, false);
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::O))) {
        replace_project(app, Pending::OpenDialog);
    }
    let typing = ui.memory(|m| m.focused().is_some());
    if typing {
        return;
    }
    for w in Win::ALL {
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, w.key())) {
            app.daw.toggle(w);
        }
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
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::R))) {
        app.daw.record();
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::I))) {
        app.daw.inspector.open = !app.daw.inspector.open;
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::B))) {
        app.daw.inspector.browser = !app.daw.inspector.browser;
    }
    if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::M))) {
        let at = app.daw.position_beats();
        app.daw.add_marker(at);
    }
    let pr_focus = app.daw.is_open(Win::PianoRoll) && app.daw.windows.focus == Win::PianoRoll;
    let note_dup = pr_focus && pianoroll::keys(app, ui);
    if !pr_focus {
        // clips: egui turns Ctrl+C / X / V into Copy / Cut / Paste events
        let (copy, cut, paste) = ui.input_mut(|i| {
            let ev = |i: &egui::InputState, f: fn(&egui::Event) -> bool| i.events.iter().any(f);
            let (c, x, v) = (ev(i, |e| matches!(e, egui::Event::Copy)), ev(i, |e| matches!(e, egui::Event::Cut)), ev(i, |e| matches!(e, egui::Event::Paste(_))));
            (i.consume_shortcut(&cmd(Key::C)) || c, i.consume_shortcut(&cmd(Key::X)) || x, i.consume_shortcut(&cmd(Key::V)) || v)
        });
        if copy {
            clip_copy(app, ui);
        }
        if cut {
            clip_copy(app, ui);
            app.daw.cut_clips();
        }
        if paste {
            let at = app.daw.arrange_hover;
            app.daw.paste_clips(at);
        }
        if ui.input_mut(|i| i.consume_shortcut(&cmd(Key::A))) {
            app.daw.select_all_clips();
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            app.daw.select_clips(Vec::new());
        }
        clip_keys(app, ui);
    }
    if !note_dup && ui.input_mut(|i| i.consume_shortcut(&cmd(Key::D))) {
        app.daw.duplicate_clips();
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace)) {
        let has_sel_notes = app.daw.selected_notes_mut().map(|n| n.iter().any(|n| n.selected)).unwrap_or(false);
        if pr_focus && has_sel_notes {
            app.daw.push_undo();
            if let Some(n) = app.daw.selected_notes_mut() {
                n.retain(|n| !n.selected);
            }
            app.daw.snap_dirty = true;
        } else {
            app.daw.delete_clips();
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

pub const DIGIT_KEYS: [Key; 10] = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];

/// Number keys in the arrangement: 1–9 put a copy of the clip on that key at the playhead
/// (and move the playhead to its end); Alt+1–9 gives the selected clip the key, Alt+0 takes
/// it away. A digit with no clip on it still plays its note on the computer keyboard.
fn clip_keys(app: &mut App, ui: &mut Ui) {
    for (n, k) in DIGIT_KEYS.iter().enumerate() {
        let n = n as u8;
        if let Some(cid) = app.daw.selected_clip {
            if ui.input_mut(|i| i.consume_key(Modifiers::ALT, *k)) {
                app.daw.set_clip_key(cid, n);
                let name = app.daw.project.clip(cid).map(|(_, c)| c.name.clone()).unwrap_or_default();
                app.daw.status = Some(if n == 0 { format!("{name}: no number key") } else { format!("{name} is on key {n}: press {n} to place it at the playhead") });
                continue;
            }
        }
        if n > 0 && app.daw.clip_on_key(n).is_some() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, *k)) {
            if let Some(c) = app.daw.place_clip_key(n) {
                let name = app.daw.project.clip(c).map(|(_, c)| c.name.clone()).unwrap_or_default();
                app.daw.status = Some(format!("{n}: {name}"));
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
        let big = |t: &str| egui::Button::new(RichText::new(t).size(16.0)).min_size(egui::vec2(52.0, 34.0));
        if ui.add(big(if playing { "Pause" } else { "Play" }).selected(playing)).on_hover_text("Play / pause (Space)").clicked() {
            if playing {
                d.finish_recording();
                d.engine.shared.stop();
            } else {
                d.play();
            }
        }
        if ui.add(big("Stop")).on_hover_text("Stop: back to where playback started; again: back to the start").clicked() {
            d.stop();
        }
        let rec = d.recording.is_some();
        let rb = egui::Button::new(RichText::new("Rec").size(16.0).color(if rec { Color32::WHITE } else { Color32::from_rgb(230, 80, 80) })).fill(if rec { Color32::from_rgb(200, 40, 40) } else { pal::bg_raised() }).min_size(egui::vec2(46.0, 34.0));
        if ui.add(rb).on_hover_text("Record the audio input onto the armed audio track (R in the inspector), else the selected audio track or a new one (Ctrl+R)").clicked() {
            d.record();
        }
        // position
        let beats = d.position_beats();
        let tempo = d.project.tempo();
        let (bar, bar_start) = tempo.bar_at(beats);
        let unit = 4.0 / tempo.sig(beats).1 as f64;
        let bar = bar + 1;
        let beat = ((beats - bar_start) / unit + 1e-9).floor() as i64 + 1;
        let tick = ((((beats - bar_start) / unit).fract()) * 96.0) as i64;
        let secs = d.project.beats_to_secs(beats);
        super::daw::strip::lcd(ui, "BAR . BEAT . TICK", &format!("{bar:>3}.{beat}.{tick:02}"), 128.0, pal::accent()).on_hover_text("The playhead");
        super::daw::strip::lcd(ui, "TIME", &format!("{}:{:06.3}", (secs / 60.0) as i64, secs % 60.0), 104.0, pal::text());
        let changes = !d.project.tempo_map.points.is_empty();
        // the start tempo: drag up / down, or click and type
        let edit_id = ui.scope_id().with("bpm_edit");
        let te_id = edit_id.with("field");
        let editing: Option<String> = ui.data(|m| m.get_temp(edit_id));
        if let Some(mut text) = editing {
            let shown = format!("{:.2}", d.project.bpm);
            let field = egui::TextEdit::singleline(&mut text).id(te_id).font(egui::FontId::monospace(17.0)).hint_text(shown).align(egui::Align2::RIGHT_CENTER);
            let r = ui.add_sized(egui::vec2(84.0, 34.0), field).on_hover_text("Type the tempo, Enter to apply, Esc to cancel");
            if r.lost_focus() {
                let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                if let (false, Ok(v)) = (cancel, text.trim().replace(',', ".").parse::<f64>()) {
                    if v.is_finite() {
                        d.project.bpm = v.clamp(20.0, 999.0);
                        d.snap_dirty = true;
                    }
                }
                ui.data_mut(|m| m.remove::<String>(edit_id));
            } else {
                if !r.has_focus() {
                    r.request_focus();
                }
                ui.data_mut(|m| m.insert_temp(edit_id, text));
            }
        } else {
            let r = super::daw::strip::lcd(ui, "BPM", &format!("{:.2}", if changes { tempo.bpm(beats) } else { d.project.bpm }), 84.0, pal::wave());
            let r = r.interact(egui::Sense::click_and_drag());
            if r.dragged() {
                let fine = ui.input(|i| i.modifiers.shift);
                d.project.bpm = (d.project.bpm - r.drag_delta().y as f64 * if fine { 0.01 } else { 0.2 }).clamp(20.0, 999.0);
                if !fine {
                    d.project.bpm = (d.project.bpm * 100.0).round() / 100.0;
                }
                d.snap_dirty = true;
            }
            if r.clicked() {
                ui.data_mut(|m| m.insert_temp(edit_id, String::new()));
                ui.memory_mut(|m| m.request_focus(te_id));
            }
            r.on_hover_text(if changes { format!("Tempo at the playhead; {:.2} at the start (click to type the start tempo, drag up / down to change it, Shift: fine)", d.project.bpm) } else { "Click to type, drag up / down to change (Shift: fine)".into() });
        }
        let sig = tempo.sig(beats);
        super::daw::strip::lcd(ui, "SIG", &format!("{}/{}", sig.0, sig.1), 52.0, pal::text());
        ui.separator();
        ui.label("Bar");
        // the signature at the start: a 6/8 start is kept in the tempo map
        let s0 = d.project.tempo_map.sigs.iter().position(|s| s.beat <= 1e-9);
        let (mut num, mut den) = match s0 {
            Some(i) => (d.project.tempo_map.sigs[i].num, d.project.tempo_map.sigs[i].den),
            None => (d.project.beats_per_bar, 4),
        };
        if super::daw::arrange::sig_editor(ui, &mut num, &mut den) {
            d.push_undo();
            if let Some(i) = s0 {
                d.project.tempo_map.sigs.remove(i);
            }
            d.project.beats_per_bar = ((num as f64 * 4.0 / den as f64).round() as u32).clamp(1, 32);
            if den != 4 {
                d.project.tempo_map.sigs.push(crate::daw::tempo::SigPoint { beat: 0.0, num, den });
                d.project.tempo_map.normalise();
            }
            d.snap_dirty = true;
        }
        if ui.add(egui::Button::new("Tempo map").selected(d.tempo_lane || !d.project.tempo_map.is_empty())).on_hover_text("Show the tempo lane: tempo changes, glides and time signatures over the song").clicked() {
            d.tempo_lane = !d.tempo_lane;
        }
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
    ui.horizontal_wrapped(|ui| {
        let d = &mut app.daw;
        ui.toggle_value(&mut d.inspector.open, "Inspector").on_hover_text("The selected track's and clip's settings, on the left (Ctrl+I)");
        ui.toggle_value(&mut d.inspector.browser, "Browser").on_hover_text("Files, the project bin and plugins, on the right (Ctrl+B)");
        ui.separator();
        ui.label(RichText::new("Windows").small().color(pal::text_dim()));
        window_buttons(app, ui);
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

/// Snapping is off while Shift (or Alt) is held during a drag.
pub fn free(ui: &Ui) -> bool {
    ui.input(|i| i.modifiers.shift || i.modifiers.alt)
}

/// `snap`, or 0 (no snap) while Shift / Alt is held.
pub fn drag_snap(ui: &Ui, snap: f64) -> f64 {
    if free(ui) { 0.0 } else { snap }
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
        ui.painter().rect_filled(row, 2.0, pal::bg_deep());
        let col = if *v > 0.98 { Color32::RED } else if *v > 0.7 { pal::warn() } else { pal::good() };
        ui.painter().rect_filled(egui::Rect::from_min_size(row.min, egui::vec2(w * v.clamp(0.0, 1.0), 6.0)), 2.0, col);
    }
}

fn status(app: &mut App, ui: &mut Ui) {
    // DSP load: rises at once, falls slowly
    let load = app.daw.engine.shared.take_load();
    let d = &mut app.daw;
    d.dsp_load = if load > d.dsp_load { load } else { d.dsp_load * 0.97 + load * 0.03 };
    let msg = d.status.clone().unwrap_or_else(|| app.status.clone());
    ui.horizontal(|ui| {
        ui.label(RichText::new(msg).color(pal::text_dim()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let d = &app.daw;
            let e = &d.engine;
            let chip = |ui: &mut Ui, t: String, c: Color32, help: &str| {
                egui::Frame::new().fill(pal::bg()).corner_radius(3.0).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| ui.label(RichText::new(t).small().monospace().color(c))).response.on_hover_text(help);
            };
            if let Some(err) = &e.error {
                ui.label(RichText::new(format!("Audio: {err}")).color(pal::warn()));
            }
            let sr = e.sample_rate() as f64;
            let l = d.dsp_load;
            chip(ui, format!("DSP {:>3.0}%", l * 100.0), if l > 0.9 { pal::warn() } else { pal::text_dim() }, "How much of each audio callback's time the engine needs (near 100%: crackles)");
            let lat = e.shared.latency();
            if lat > 0 {
                chip(ui, format!("PDC {:.1} ms", lat as f64 * 1000.0 / sr), pal::text_dim(), "Plugin delay compensation: tracks are lined up with the slowest plugin's look-ahead");
            }
            chip(ui, format!("{} Hz", e.sample_rate()), pal::text_dim(), "Sample rate (Settings > Audio devices)");
            if e.buffer > 0 {
                chip(ui, format!("{} · {:.1} ms", e.buffer, e.buffer as f64 * 1000.0 / sr), pal::text_dim(), "Buffer size and its latency");
            }
            if !e.device_name.is_empty() {
                chip(ui, format!("{} · {}", e.host, e.device_name), pal::text_dim(), "Audio backend and device (Settings > Audio devices)");
            }
        });
    });
}

/// The browser panel (right): files on disk, the project bin, and plugins.
fn side_browser(app: &mut App, ui: &mut Ui) {
    use crate::daw::BrowserTab;
    ui.horizontal(|ui| {
        for (t, name, help) in [(BrowserTab::Files, "Files", "Samples, videos and projects on disk"), (BrowserTab::Bin, "Project bin", "Media gathered for this project"), (BrowserTab::Plugins, "Plugins", "Instruments and effects")] {
            if ui.add(egui::Button::new(RichText::new(name).small()).selected(app.daw.browser_tab == t)).on_hover_text(help).clicked() {
                app.daw.browser_tab = t;
            }
        }
    });
    ui.separator();
    match app.daw.browser_tab {
        BrowserTab::Files => browser(app, ui),
        BrowserTab::Bin => bin::view(app, ui),
        BrowserTab::Plugins => plugin_browser(app, ui),
    }
}

/// Plugins tab: pick a plugin, then add it as an effect on the selected track or as a new
/// instrument track.
fn plugin_browser(app: &mut App, ui: &mut Ui) {
    let id = egui::Id::NULL.with("browser_plugin_mode");
    let mut inst: bool = ui.data(|d| d.get_temp(id)).unwrap_or(true);
    ui.horizontal(|ui| {
        ui.selectable_value(&mut inst, true, "Instruments");
        ui.selectable_value(&mut inst, false, "Effects");
    });
    ui.data_mut(|d| d.insert_temp(id, inst));
    let target = app.daw.selected_track.and_then(|t| app.daw.project.track(t)).map(|t| t.name.clone());
    ui.label(RichText::new(if inst { "Click: a new instrument track with it.".to_string() } else { format!("Click: add it to {}.", target.as_deref().unwrap_or("the master")) }).small().color(pal::text_dim()));
    let mode = if inst { crate::ui::plugins::PickerMode::Instruments } else { crate::ui::plugins::PickerMode::Effects };
    match crate::ui::plugins::picker(app, ui, mode, "side_browser") {
        Some(crate::ui::plugins::Pick::Plugin(r)) if inst => {
            let t = app.daw.add_track(crate::daw::project::TrackKind::Instrument);
            app.daw.add_instrument_plugin(t, &r);
            if let Some(tr) = app.daw.project.track_mut(t) {
                tr.name = r.name.clone();
            }
        }
        Some(crate::ui::plugins::Pick::Plugin(r)) => {
            let t = app.daw.selected_track;
            app.daw.add_fx(t, &r);
        }
        Some(crate::ui::plugins::Pick::Sampler) => {
            app.daw.add_track(crate::daw::project::TrackKind::Instrument);
        }
        None => {}
    }
}

// ---------------------------------------------------------------- browser

fn browser(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    ui.label(RichText::new("BROWSER").small().strong().color(pal::accent()));
    ui.horizontal(|ui| {
        if ui.small_button("Up").clicked() {
            if let Some(p) = d.browser_dir.parent() {
                d.browser_dir = p.to_path_buf();
            }
        }
        if ui.small_button("Home").clicked() {
            let h = crate::platform::home();
            if h.is_dir() {
                d.browser_dir = h;
            }
        }
        if ui.small_button("Pick…").clicked() {
            if let Some(p) = rfd::FileDialog::new().set_directory(&d.browser_dir).pick_folder() {
                d.browser_dir = p;
            }
        }
    });
    ui.label(RichText::new(d.browser_dir.display().to_string()).small().color(pal::text_dim()));
    ui.add(egui::TextEdit::singleline(&mut d.browser_filter).hint_text("filter…").desired_width(f32::INFINITY));
    if d.browser_cache.as_ref().map(|(p, _)| p != &d.browser_dir).unwrap_or(true) {
        let mut entries: Vec<(String, PathBuf, bool)> = std::fs::read_dir(&d.browser_dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let p = e.path();
                        let name = e.file_name().to_string_lossy().to_string();
                        if name.starts_with('.') || crate::platform::is_hidden(&e) {
                            return None;
                        }
                        let dir = p.is_dir();
                        if dir || is_audio(&p) || is_project(&p) || crate::video::is_image(&p) {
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
    let mut find_in: Option<PathBuf> = None;
    let mut to_bin: Option<PathBuf> = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (name, path, dir) in entries.iter() {
            if !f.is_empty() && !name.to_lowercase().contains(&f) {
                continue;
            }
            if *dir {
                if ui.add(egui::Label::new(RichText::new(format!("[{name}]")).color(pal::warn())).sense(egui::Sense::click()).truncate()).clicked() {
                    go = Some(path.clone());
                }
            } else if is_project(path) {
                if ui.add(egui::Label::new(RichText::new(name).color(pal::good())).sense(egui::Sense::click()).truncate()).on_hover_text("Click to open project").clicked() {
                    open_project = Some(path.clone());
                }
            } else {
                let id = ui.scope_id().with(("browser_file", path));
                let r = ui
                    .dnd_drag_source(id, path.clone(), |ui| {
                        ui.add(egui::Label::new(RichText::new(name).color(if crate::video::is_video(path) || crate::video::is_image(path) { pal::target() } else { pal::wave() })).selectable(false).truncate());
                    })
                    .response;
                if crate::video::is_image(path) {
                    r.context_menu(|ui| {
                        if ui.button("Add to the project bin").clicked() {
                            to_bin = Some(path.clone());
                            ui.close();
                        }
                    });
                    r.on_hover_text("A picture: drag it onto an instrument track to show it for that track's notes.");
                    continue;
                }
                if r.clicked() {
                    if let Ok((b, _)) = crate::daw::DawState::load_audio(path, d.engine.sample_rate()) {
                        d.engine.shared.preview(b);
                    }
                }
                r.context_menu(|ui| {
                    if ui.button("Add to the project bin").clicked() {
                        to_bin = Some(path.clone());
                        ui.close();
                    }
                    if ui.button("Find sounds in this file…").on_hover_text("Look through it for drums, notes and noises to sample").clicked() {
                        find_in = Some(path.clone());
                        ui.close();
                    }
                });
                r.on_hover_text("Click: preview. Drag onto a track: audio clip. Drag onto the sampler: load sample. Right-click: find sounds in it.");
            }
        }
    });
    if let Some(p) = go {
        d.browser_dir = p;
    }
    if let Some(p) = open_project {
        replace_project(app, Pending::Open(p));
    }
    if let Some(p) = find_in {
        crate::ui::finder::open_file(app, p);
    }
    if let Some(p) = to_bin {
        if bin::add(app, &[p], "") > 0 {
            app.daw.status = Some("Added to the project bin".into());
        }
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

/// Do `p` now, or first ask whether to save the changes it would lose.
pub fn replace_project(app: &mut App, p: Pending) {
    if app.needs_save(&p) {
        app.confirm = Some(p);
    } else {
        run_pending(app, p);
    }
}

fn run_pending(app: &mut App, p: Pending) {
    match p {
        Pending::Quit => {
            app.allow_close = true;
            app.quit_requested = true;
        }
        Pending::New => {
            app.daw.new_project();
            app.daw.status = Some("New project".into());
        }
        Pending::Open(path) => open_project_path(app, &path),
        Pending::OpenDialog => open_project_dialog(app),
    }
}

/// "Save changes?" before quitting, a new project or opening another one.
/// At start, after a crash: offer the work that was autosaved.
pub fn recover_dialog(app: &mut App, ui: &mut Ui) {
    if app.recover.is_empty() || app.confirm.is_some() {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0);
    let ago = |t: u64| {
        let s = now.saturating_sub(t);
        match s {
            0..=89 => "just now".to_string(),
            90..=5399 => format!("{} minutes ago", (s + 30) / 60),
            5400..=129_599 => format!("{} hours ago", (s + 1800) / 3600),
            _ => format!("{} days ago", (s + 43_200) / 86_400),
        }
    };
    let mut act: Option<(usize, bool)> = None;
    let mut later = false;
    let m = egui::Modal::new(Id::NULL.with("recover")).show(ui.ctx(), |ui| {
        ui.set_width(420.0);
        ui.label(RichText::new("Karvus closed without saving").strong());
        ui.label(RichText::new("This work was saved automatically before that:").color(pal::text_dim()));
        ui.add_space(6.0);
        for (i, r) in app.recover.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&r.name).strong());
                    let from = r.original.as_ref().map(|p| p.display().to_string()).unwrap_or("never saved".into());
                    ui.label(RichText::new(format!("{} · {from}", ago(r.time))).small().color(pal::text_dim()));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Delete").on_hover_text("Throw this copy away").clicked() {
                        act = Some((i, false));
                    }
                    if ui.button(RichText::new("Recover").strong()).clicked() {
                        act = Some((i, true));
                    }
                });
            });
            ui.separator();
        }
        if ui.button("Later").on_hover_text("Keep the copies and ask again next time").clicked() {
            later = true;
        }
    });
    if m.should_close() {
        later = true;
    }
    match act {
        Some((i, true)) => {
            let r = app.recover.remove(i);
            app.mode = crate::app::Mode::Daw;
            match crate::daw::file::recover(&mut app.daw, &r) {
                Ok(w) => {
                    app.daw.recovered = Some(r.file.clone());
                    app.daw.status = Some(if w.is_empty() { format!("Recovered “{}”: save it to keep it", r.name) } else { format!("Recovered “{}” with warnings: {}", r.name, w.join("; ")) });
                }
                Err(e) => app.daw.status = Some(format!("Couldn't recover: {e:#}")),
            }
            // only one project can be open: keep the rest for next time
            app.recover.clear();
        }
        Some((i, false)) => {
            let r = app.recover.remove(i);
            crate::daw::file::remove_autosave(&r.file);
        }
        None if later => app.recover.clear(),
        None => {}
    }
}

pub fn confirm_dialog(app: &mut App, ui: &mut Ui) {
    let Some(p) = app.confirm.clone() else {
        app.confirm_project = None;
        return;
    };
    // (the check saves every plugin's state: once, not every frame)
    let project = match app.confirm_project {
        Some(v) => v,
        None => *app.confirm_project.insert(app.daw.unsaved()),
    };
    let sample = p == Pending::Quit && app.dirty && !app.buf.is_empty();
    let mut choice = None;
    let m = egui::Modal::new(Id::NULL.with("save_changes")).show(ui.ctx(), |ui| {
        ui.set_width(340.0);
        let what = match &p {
            Pending::Quit => "before closing",
            Pending::New => "before starting a new project",
            _ => "before opening another project",
        };
        let name = if app.daw.project.path.is_some() { format!("“{}”", app.daw.project.name) } else { "this project".into() };
        if project {
            ui.label(RichText::new(format!("Save the changes to {name} {what}?")).strong());
        } else {
            ui.label(RichText::new(format!("Save the sample editor's sample {what}?")).strong());
        }
        if project && sample {
            ui.label("The sample in the sample editor has unsaved changes too.");
        }
        ui.label(RichText::new("Your changes are lost if you don't save them.").color(pal::text_dim()));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(RichText::new("Save").strong()).clicked() {
                choice = Some(0);
            }
            if ui.button("Don't save").clicked() {
                choice = Some(1);
            }
            if ui.button("Cancel").clicked() {
                choice = Some(2);
            }
        });
    });
    if m.should_close() && choice.is_none() {
        choice = Some(2);
    }
    match choice {
        Some(0) => {
            // anything not saved (a cancelled file dialog, an error) keeps the question open
            if project {
                if !save_project(app, false) {
                    return;
                }
                app.confirm_project = Some(false);
            }
            if sample {
                app.save(false);
                if app.dirty {
                    return;
                }
            }
            app.confirm = None;
            run_pending(app, p);
        }
        Some(1) => {
            app.confirm = None;
            run_pending(app, p);
        }
        Some(_) => app.confirm = None,
        None => {}
    }
}

/// Save the project (asking for a file when it has none). False when cancelled or failed.
pub fn save_project(app: &mut App, save_as: bool) -> bool {
    let path = match (&app.daw.project.path, save_as) {
        (Some(p), false) => p.clone(),
        _ => match rfd::FileDialog::new().add_filter("Karvus project", &["karvus"]).set_file_name(format!("{}.karvus", app.daw.project.name)).save_file() {
            Some(mut p) => {
                if p.extension().is_none() {
                    p.set_extension("karvus");
                }
                p
            }
            None => return false,
        },
    };
    match crate::daw::file::save(&app.daw, &path) {
        Ok(()) => {
            app.daw.project.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            app.daw.project.path = Some(path.clone());
            app.daw.status = Some(format!("Saved {}", path.display()));
            app.daw.mark_saved();
            crate::recent::add(&path);
            true
        }
        Err(e) => {
            app.daw.status = Some(format!("Save failed: {e:#}"));
            false
        }
    }
}

fn open_project_dialog(app: &mut App) {
    if let Some(p) = rfd::FileDialog::new().add_filter("Karvus or FL Studio project", &["karvus", "flp"]).add_filter("Karvus project", &["karvus"]).pick_file() {
        open_project_path(app, &p);
    }
}

/// Open a .karvus project, or import an FL Studio .flp as a new project.
pub fn open_project_path(app: &mut App, p: &std::path::Path) {
    if crate::daw::flp::is_flp(p) {
        // FL's plugins are matched against the plugin list: let a running scan finish
        let t0 = std::time::Instant::now();
        while app.browser.db.progress().2 && t0.elapsed().as_secs() < 15 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        match crate::daw::flp::import(&mut app.daw, p, Some(&mut app.browser.db)) {
            Ok(w) if w.is_empty() => {
                app.daw.saved = 0; // an import is not a saved project yet
                app.daw.status = Some(format!("Imported {}", p.display()));
                crate::recent::add(p);
            }
            Ok(w) => {
                app.daw.saved = 0;
                app.daw.status = Some(format!("Imported {}. {}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), w.join(". ")));
                crate::recent::add(p);
            }
            Err(e) => app.daw.status = Some(format!("Import failed: {e:#}")),
        }
        return;
    }
    match crate::daw::file::load(&mut app.daw, p) {
        Ok(w) => {
            app.daw.status = Some(if w.is_empty() { format!("Opened {}", p.display()) } else { format!("Opened with problems: {}", w.join("; ")) });
            crate::recent::add(p);
        }
        Err(e) => app.daw.status = Some(format!("Open failed: {e:#}")),
    }
}
