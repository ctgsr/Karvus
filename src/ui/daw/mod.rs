//! DAW mode: transport, file browser, arrangement, piano roll, instrument & mixer panels.

pub mod archive;
pub mod arrange;
pub mod audition;
pub mod bin;
pub mod clipnotes;
pub mod automation;
pub mod builtin;
pub mod devices;
pub mod devpanel;
pub mod draw;
pub mod dock;
pub mod files;
pub mod graph;
pub mod inspector;
pub mod instrument;
pub mod mixer;
pub mod multiplayer;
pub mod patterns;
pub mod pianoroll;
pub mod cclane;
pub mod behind;
pub mod maker;
pub mod chordbar;
pub mod voice;
pub mod linetools;
pub mod rollview;
pub mod pitchlines;
pub mod scalepick;
pub mod exprlane;
pub mod relink;
pub mod render;
pub mod sampler;
pub mod scenemove;
pub mod scenes;
pub mod session;
pub mod share;
pub mod strip;
pub mod stems;
pub mod transcribe;
pub mod chains;
pub mod audikus;
pub mod chorus;
mod clipshift;
pub mod chat;
pub mod faces;
pub mod profile;
pub mod who;
pub mod video;

use crate::ui::HintExt as _;
use super::layouts;
use super::theme::*;
use crate::app::{App, Pending};
use crate::daw::Win;
use crate::ui::tutorial::{mark, Spot};
use egui::{Color32, Id, Key, Modifiers, RichText, Ui};

/// How many track colours there are (`Track::color` indexes them, wrapping).
pub const TRACK_COLOR_COUNT: usize = 12;

/// A track colour of the theme (by default hues spread around the circle at one lightness and
/// chroma, see `ui::color::track_hue_color`, in an order that keeps neighbouring tracks apart).
pub fn track_color(i: usize) -> Color32 {
    current().track(i)
}

/// Audio files and videos (whose sound is used, and whose picture shows in the video).
pub const MEDIA_EXT: [&str; 18] = ["wav", "mp3", "flac", "ogg", "aiff", "aif", "m4a", "opus", "mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "mpg", "mpeg"];

/// A Karvus project, or one of another DAW to import.
pub fn is_project(p: &std::path::Path) -> bool {
    p.extension().map(|e| e == "karvus").unwrap_or(false) || crate::daw::flp::is_flp(p) || crate::daw::exchange::kind(p).is_some()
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
    if crate::ui::phone::on() {
        crate::ui::phone::daw(app, ui);
        dsp_load(app);
        dialogs(app, ui);
        return;
    }
    let p = crate::prof::scope("transport + status");
    let lay = app.prefs.layout.clone();
    (app.daw.windows.order, app.daw.windows.edge) = (lay.tab_order(), lay.dock);
    backdrop::panel(ui, layouts::edge("daw_transport", lay.transport), backdrop::Place::Top, pal::bg(), egui::Margin::symmetric(10, 6), |ui| transport(app, ui));
    match layouts::strip("daw_status", lay.status) {
        Some(p) => _ = backdrop::panel(ui, p, backdrop::Place::Status, pal::bg_deep(), egui::Margin::symmetric(10, 4), |ui| status(app, ui)),
        None => dsp_load(app),
    }
    drop(p);
    let dock = |app: &mut App, ui: &mut Ui| {
        let _p = crate::prof::scope("dock");
        dock::bottom(app, ui);
    };
    if lay.wide_dock {
        dock(app, ui);
    }
    if app.daw.inspector.open {
        let p = layouts::side("daw_inspector", lay.inspector).resizable(true).default_size(250.0).size_range(200.0..=420.0);
        backdrop::panel(ui, p, backdrop::Place::Inspector, pal::bg(), 6, |ui| {
            let _p = crate::prof::scope("inspector");
            inspector::view(app, ui)
        });
    }
    if app.daw.inspector.browser {
        let p = layouts::side("daw_browser", lay.browser).resizable(true).default_size(240.0).size_range(160.0..=480.0);
        backdrop::panel(ui, p, backdrop::Place::Browser, pal::bg(), 6, |ui| {
            let _p = crate::prof::scope("browser");
            mark(ui.ctx(), Spot::Browser, ui.max_rect());
            side_browser(app, ui)
        });
    }
    if !lay.wide_dock {
        dock(app, ui);
    }
    if !dock::central(app, ui) {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(pal::bg_deep())).show(ui, |ui| {
            let _p = crate::prof::scope("arrange");
            mark(ui.ctx(), Spot::Arrangement, ui.max_rect());
            arrange::view(app, ui)
        });
    }
    {
        let _p = crate::prof::scope("windows");
        windows(app, ui);
    }
    dialogs(app, ui);
    save_layout(app);
}

/// The windows that are no panels.
fn dialogs(app: &mut App, ui: &mut Ui) {
    transcribe::window(app, ui);
    voice::window(app, ui);
    stems::window(app, ui);
    chorus::window(app, ui);
    audikus::window(app, ui);
    share::window(app, ui);
    multiplayer::toasts(app, ui);
    who::window(app, ui);
    cleanup_window(app, ui);
}

/// Keep the docked panels in the settings when they change.
fn save_layout(app: &mut App) {
    let names = app.daw.windows.docked_names();
    let default = crate::daw::Windows::new().docked_names();
    let want = (names != default).then_some(names);
    if app.prefs.docked != want {
        app.prefs.docked = want.clone();
        let mut s = crate::settings::get();
        s.docked = want;
        if let Err(e) = crate::settings::save(&s) {
            app.daw.status = Some(format!("Couldn't save the layout: {e}"));
        }
    }
}

/// The contents of a panel, in its window or in the dock.
pub fn panel_body(app: &mut App, ui: &mut Ui, w: Win) {
    let _p = crate::prof::scope(match w {
        Win::Instrument => "panel Instrument",
        Win::Devices => "panel Devices",
        Win::PianoRoll => "panel PianoRoll",
        Win::Patterns => "panel Patterns",
        Win::Mixer => "panel Mixer",
        Win::Automation => "panel Automation",
        Win::Video => "panel Video",
        Win::Preview => "panel Preview",
        Win::Render => "panel Render",
        Win::Session => "panel Session",
        Win::Multiplayer => "panel Multiplayer",
        Win::Chat => "panel Chat",
    });
    match w {
        Win::Instrument => instrument::view(app, ui),
        Win::Devices => devices::view(app, ui),
        Win::PianoRoll => pianoroll::view(app, ui),
        Win::Patterns => patterns::view(app, ui),
        Win::Mixer => mixer::view(app, ui),
        Win::Automation => automation::view(&mut app.daw, ui),
        Win::Video => video::editor(app, ui),
        Win::Preview => {
            let r = video::preview(app, ui);
            scenes::on_preview(&mut app.daw, ui, r);
        }
        Win::Render => render::view(app, ui),
        Win::Session => session::view(app, ui),
        Win::Multiplayer => multiplayer::view(app, ui),
        Win::Chat => chat::view(app, ui),
    }
}

/// Files from outside that were dropped on `rect`, unless something lies over it there.
pub fn dropped_on(ui: &Ui, rect: egui::Rect) -> Vec<std::path::PathBuf> {
    let (files, p) = ui.input(|i| (i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>(), i.pointer.latest_pos()));
    let here = !files.is_empty() && p.is_some_and(|p| rect.contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id()));
    if here { files } else { Vec::new() }
}

/// Where a window first appears, inside `area` (the screen).
fn default_rect(w: Win, area: egui::Rect) -> egui::Rect {
    let (l, t, r, b) = (area.left() + 230.0, area.top() + 90.0, area.right() - 10.0, area.bottom() - 40.0);
    let bottom = |h: f32| egui::Rect::from_min_max(egui::pos2(l, (b - h).max(t)), egui::pos2(r.min(l + 1180.0), b));
    match w {
        Win::Instrument | Win::Devices | Win::PianoRoll | Win::Automation => bottom(430.0),
        Win::Mixer => bottom(340.0),
        Win::Patterns => egui::Rect::from_min_size(egui::pos2(l, t), egui::vec2(300.0, 420.0)),
        Win::Video => egui::Rect::from_min_size(egui::pos2(l, (b - 400.0).max(t)), egui::vec2(640.0, 400.0)),
        Win::Render => egui::Rect::from_min_size(egui::pos2(((l + r) / 2.0 - 220.0).max(l), t + 20.0), egui::vec2(440.0, 520.0)),
        Win::Preview => egui::Rect::from_min_size(egui::pos2(r - 480.0, t), egui::vec2(480.0, 300.0)),
        Win::Session => bottom(360.0),
        Win::Multiplayer => egui::Rect::from_min_size(egui::pos2((r - 360.0).max(l), t), egui::vec2(350.0, (b - t).clamp(240.0, 620.0))),
        Win::Chat => egui::Rect::from_min_size(egui::pos2((r - 320.0).max(l), (b - 420.0).max(t)), egui::vec2(310.0, 410.0)),
    }
}

/// The floating windows. A window comes to the front when it is opened; the one used last
/// gets the keyboard (piano roll shortcuts).
pub fn windows(app: &mut App, ui: &mut Ui) {
    let area = ui.ctx().content_rect();
    let pressed = ui.input(|i| i.pointer.any_pressed());
    let released = ui.input(|i| i.pointer.any_released());
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let mut dragging = false;
    for w in Win::ALL {
        if app.daw.windows.is_docked(w) || !app.daw.is_open(w) {
            continue;
        }
        // the Video mode has its own page for the rest
        if app.mode == crate::app::Mode::Video && w != Win::Render {
            continue;
        }
        let mut open = true;
        let frame = egui::Frame::window(ui.style()).fill(backdrop::window_ground()).inner_margin(egui::Margin::same(6));
        let id = egui::Id::NULL.with(("karvus_window", w as usize));
        let mut win = egui::Window::new(w.title()).id(id);
        if let Some(p) = ui.ctx().data_mut(|d| d.remove_temp::<egui::Pos2>(dock::float_at_id(w))) {
            win = win.current_pos(p);
        }
        let r = win
            .open(&mut open)
            .default_rect(default_rect(w, area))
            .resizable(true)
            .collapsible(true)
            .constrain_to(crate::ui::window_bounds(ui.ctx(), id))
            .frame(frame)
            .show(ui.ctx(), |ui| {
                ui.set_min_size(egui::vec2(260.0, 120.0));
                panel_body(app, ui, w);
            });
        if let Some(r) = r {
            // moved by its title bar: dropped on the dock's tabs, it goes into the dock
            let moving = ui.ctx().is_being_dragged(id.with("move"));
            if moving {
                dragging = crate::daw::Windows::dockable(w);
            }
            let was = ui.ctx().data(|d| d.get_temp::<bool>(id.with("karvus_moving"))).unwrap_or(false);
            ui.ctx().data_mut(|d| d.insert_temp(id.with("karvus_moving"), moving));
            if was && !moving && released && crate::daw::Windows::dockable(w) && pointer.zip(dock::tab_row_rect(ui.ctx())).is_some_and(|(p, row)| row.expand(6.0).contains(p)) {
                app.daw.windows.dock(w);
                continue;
            }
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
    ui.ctx().data_mut(|d| d.insert_temp(Id::NULL.with("karvus_window_dragging"), dragging));
}

/// Buttons that show / hide the windows.
fn window_buttons(app: &mut App, ui: &mut Ui) {
    for w in Win::ALL.into_iter().filter(|w| *w != Win::Render) {
        let open = app.daw.is_open(w);
        // (nobody to talk to)
        if w == Win::Chat && !open && app.daw.collab.is_none() {
            continue;
        }
        let docked = app.daw.windows.is_docked(w);
        let dockable = crate::daw::Windows::dockable(w);
        let tip = if dockable {
            format!("Show / hide the {} {} ({}). Right-click: {}", w.title().to_lowercase(), if docked { "tab of the dock" } else { "window" }, crate::ui::shortcuts::label(w.cmd()), if docked { "own window" } else { "into the dock" })
        } else {
            format!("Show / hide the {} window ({})", w.title().to_lowercase(), crate::ui::shortcuts::label(w.cmd()))
        };
        // (someone wrote, or is at the door)
        let news = app.daw.collab.as_ref().filter(|_| !open).map_or(0, |c| match w {
            Win::Multiplayer => c.knocks.len(),
            Win::Chat => c.unread,
            _ => 0,
        });
        let title = if news > 0 { RichText::new(format!("{} ({news})", w.title())).color(pal::accent()).strong() } else { RichText::new(w.title()) };
        let r = ui.add(egui::Button::new(title).selected(open)).hint(tip);
        if r.clicked() {
            app.daw.toggle(w);
        }
        if !dockable {
            continue;
        }
        r.context_menu(|ui| {
            if docked {
                if ui.button("Show in its own window").clicked() {
                    app.daw.windows.float(w);
                    ui.close();
                }
            } else if ui.button("Put in the dock").clicked() {
                app.daw.windows.dock(w);
                ui.close();
            }
        });
    }
    ui.separator();
    let busy = app.daw.render.as_ref().map(|j| j.progress.load(std::sync::atomic::Ordering::Relaxed) as f32 / 10.0);
    let label = match busy {
        Some(p) => format!("Rendering {p:.0}%"),
        None => "Render…".into(),
    };
    let b = egui::Button::new(RichText::new(label).strong().color(if app.daw.is_open(Win::Render) { pal::primary_text() } else { pal::primary() })).fill(if app.daw.is_open(Win::Render) { pal::primary() } else { pal::bg_raised() });
    let r = ui.add(b).hint(format!("Render the song to an audio or video file ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::WinRender)));
    mark(ui.ctx(), Spot::RenderButton, r.rect);
    if r.clicked() {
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
                let r = ui.add_enabled(exists, egui::Button::new(text).right_text(RichText::new(dir).small().color(pal::text_dim()))).hint(p.display().to_string());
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

/// The Project menu, in the DAW and the Video mode.
pub fn project_menu(app: &mut App, ui: &mut Ui) {
    ui.menu_button("Project", |ui| {
        if ui.button("New project").clicked() {
            replace_project(app, Pending::New);
        }
        if ui.button(crate::ui::shortcuts::with_key("Open project…", crate::ui::shortcuts::Cmd::Open)).clicked() {
            replace_project(app, Pending::OpenDialog);
        }
        recent_menu(app, ui);
        if ui.button(crate::ui::shortcuts::with_key("Save project", crate::ui::shortcuts::Cmd::Save)).clicked() {
            save_project(app, false);
        }
        if ui.button(crate::ui::shortcuts::with_key("Save project as…", crate::ui::shortcuts::Cmd::SaveAs)).clicked() {
            save_project(app, true);
        }
        if ui.add_enabled(app.daw.archive.is_none(), egui::Button::new("Save as archive…")).hint("Pack a copy of the song into one .zip or .tar.gz file, with every sound, video, picture and SoundFont it uses, to send or keep. The open project stays where it is. Settings > General has the format").clicked() {
            archive::save(app);
            ui.close();
        }
        snapshot_menu(app, ui);
        if ui.button("Clean up project…").hint("Files the saved project no longer uses, edited videos it doesn't point at, and caches: listed to tick before anything is deleted").clicked() {
            if app.daw.unsaved() && app.daw.project.path.is_some() {
                app.daw.status = Some("Save the project first: clean-up looks at the saved file".into());
            } else {
                app.daw.cleanup = Some(crate::daw::cleanup::scan(app.daw.project.path.as_deref()));
            }
        }
        ui.separator();
        if ui.button("Import MIDI file (.mid)…").hint("Add the file's parts as new instrument tracks at the playhead (an empty project also takes its tempo and time signature). Or drop a .mid on an instrument track for one clip.").clicked() {
            crate::ui::dialog::FileDialog::new().add_filter("MIDI file", &["mid", "midi", "smf", "rmi"]).file_then(|app, f| {
                let beat = snap_beat(app.daw.position_beats(), 1.0);
                import_midi(app, &f, None, beat);
            });
            ui.close();
        }
        if ui.button("Import audio / video as clip…").clicked() {
            crate::ui::dialog::FileDialog::new().add_filter("Audio or video", &MEDIA_EXT).files_then(|app, files| {
                let beat = app.daw.position_beats();
                for f in files {
                    import_audio(app, &f, None, beat);
                }
            });
            ui.close();
        }
        if ui.button("Import picture…").hint("Show pictures in the video from the playhead on, one after another: clips on the Video page. Or drop them on the arrangement; on an instrument track, a picture is shown for its notes.").clicked() {
            crate::ui::dialog::FileDialog::new().add_filter("Picture (still or GIF)", &crate::video::IMAGE_EXT).add_filter("All files", &["*"]).files_then(|app, files| {
                let beat = app.daw.position_beats();
                crate::ui::film::add_pictures(&mut app.daw, &files, beat);
            });
            ui.close();
        }
        ui.separator();
        if ui.button("Render audio / video…  F5").hint("Choose formats and render the song to a file").clicked() {
            app.daw.show(Win::Render);
            ui.close();
        }
        if ui.button("Export as DAWproject (.dawproject)…").hint("Write the song for other DAWs (Bitwig Studio, Studio One, Cubase…): tracks, clips, notes, sounds, plugins with their settings, automation. Tracks that play Karvus's own instruments are rendered to audio.").clicked() {
            let name = if app.daw.project.name.is_empty() { "song" } else { &app.daw.project.name };
            crate::ui::dialog::FileDialog::new().add_filter("DAWproject", &["dawproject"]).set_file_name(format!("{name}.dawproject")).save_then(|app, mut f| {
                if crate::daw::exchange::kind(&f) != Some(crate::daw::exchange::Kind::DawProject) {
                    f.as_mut_os_string().push(".dawproject");
                }
                app.daw.save_dawproject(&f);
            });
            ui.close();
        }
        if ui.button("Mixdown -> sample editor").hint("Render the song and open it in the sample editor").clicked() {
            app.daw.start_export();
            ui.close();
        }
    });
}

pub fn menus(app: &mut App, ui: &mut Ui) {
    project_menu(app, ui);
    ui.menu_button("Track", |ui| {
        if ui.button("Add instrument track").clicked() {
            app.daw.add_track(crate::daw::project::TrackKind::Instrument);
        }
        if ui.button("Add audio track").clicked() {
            app.daw.add_track(crate::daw::project::TrackKind::Audio);
        }
        template_menu(app, ui);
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
        if ui.add_enabled(app.daw.can_undo(), egui::Button::new(crate::ui::shortcuts::with_key("Undo", crate::ui::shortcuts::Cmd::Undo))).clicked() {
            app.daw.undo();
        }
        if ui.add_enabled(app.daw.can_redo(), egui::Button::new(crate::ui::shortcuts::with_key("Redo", crate::ui::shortcuts::Cmd::Redo))).clicked() {
            app.daw.redo();
        }
        ui.separator();
        let n = app.daw.selected_clips().len();
        let what = if n > 1 { format!("{n} clips") } else { "clip".into() };
        if ui.add_enabled(n > 0, egui::Button::new(crate::ui::shortcuts::with_key(&format!("Cut {what}"), crate::ui::shortcuts::Cmd::Cut))).clicked() {
            clip_copy(app, ui);
            app.daw.cut_clips();
            ui.close();
        }
        if ui.add_enabled(n > 0, egui::Button::new(crate::ui::shortcuts::with_key(&format!("Copy {what}"), crate::ui::shortcuts::Cmd::Copy))).clicked() {
            clip_copy(app, ui);
            ui.close();
        }
        let m = app.daw.clip_clipboard.len();
        if ui.add_enabled(m > 0, egui::Button::new(if m > 1 { crate::ui::shortcuts::with_key(&format!("Paste {m} clips"), crate::ui::shortcuts::Cmd::Paste) } else { crate::ui::shortcuts::with_key("Paste", crate::ui::shortcuts::Cmd::Paste).into() })).hint("At the playhead, on the selected track (Ctrl+V pastes where the pointer is)").clicked() {
            app.daw.paste_clips();
            ui.close();
        }
        if ui.add_enabled(n > 0, egui::Button::new(crate::ui::shortcuts::with_key(&format!("Duplicate {what}"), crate::ui::shortcuts::Cmd::Duplicate))).clicked() {
            app.daw.duplicate_clips();
            ui.close();
        }
        if ui.add_enabled(n > 0, egui::Button::new(format!("Delete {what}  (Del)"))).clicked() {
            app.daw.delete_clips();
            ui.close();
        }
        if ui.button(crate::ui::shortcuts::with_key("Split at playhead", crate::ui::shortcuts::Cmd::Split)).hint("Cut the selected clips (or the clip under the playhead on the selected track) in two at the playhead").clicked() {
            split_at_playhead(app);
            ui.close();
        }
        ui.separator();
        if ui.button(crate::ui::shortcuts::with_key("Select all clips and tracks", crate::ui::shortcuts::Cmd::SelectAll)).clicked() {
            app.daw.select_everything();
            ui.close();
        }
        ui.separator();
        if ui.button("Chorus builder…").hint("Type a sparta chorus pattern (11_11_111_…) and lay it out from the clips on number keys").clicked() {
            chorus::open(&mut app.daw.chorus);
            ui.close();
        }
        if ui.button("Audikus…").hint("Rebuild the selected clip out of another sound's waveform: a song played by a voice, a kick or a square wave").clicked() {
            audikus::open(&mut app.daw);
            ui.close();
        }
    });
}

/// Split at the playhead, and say what happened.
pub fn split_at_playhead(app: &mut App) {
    let at = app.daw.position_beats();
    let n = app.daw.split_clips_at(at);
    app.daw.status = Some(if n == 0 { "Nothing to split: select clips the playhead crosses".into() } else { format!("Split {n} clip{} at the playhead", if n == 1 { "" } else { "s" }) });
}

/// Track templates: save the selected track, add one.
fn template_menu(app: &mut App, ui: &mut Ui) {
    ui.menu_button("Track templates", |ui| {
        let d = &mut app.daw;
        if let Some(tid) = d.selected_track {
            let tname = d.project.track(tid).map(|t| t.name.clone()).unwrap_or_default();
            ui.label(RichText::new(format!("Save \"{tname}\" (instruments, effects, settings; a group with its tracks)")).small().color(pal::text_dim()));
            ui.horizontal(|ui| {
                if d.template_name.is_empty() {
                    d.template_name = tname.clone();
                }
                ui.add(egui::TextEdit::singleline(&mut d.template_name).desired_width(160.0));
                if ui.button("Save template").clicked() {
                    let name = d.template_name.clone();
                    d.status = Some(match d.save_track_template(tid, &name) {
                        Ok(p) => format!("Saved track template {}", p.display()),
                        Err(e) => format!("Couldn't save the template: {e:#}"),
                    });
                    d.template_name.clear();
                    ui.close();
                }
            });
            ui.separator();
        }
        let list = crate::daw::edit::templates();
        if list.is_empty() {
            ui.label(RichText::new("No templates yet").small().color(pal::text_dim()));
        }
        for (name, path) in list {
            ui.horizontal(|ui| {
                if ui.button(format!("Add {name}")).clicked() {
                    d.status = Some(match d.add_from_template(&path) {
                        Ok(w) if w.is_empty() => format!("Added {name}"),
                        Ok(w) => format!("Added {name} ({})", w.join("; ")),
                        Err(e) => format!("Couldn't add {name}: {e:#}"),
                    });
                    ui.close();
                }
                if ui.small_button("Delete").hint("Delete this template file").clicked() {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_dir_all(crate::daw::file::files_dir(&path));
                }
            });
        }
    });
}

/// Snapshots: save a copy of the project next to it, or open one.
pub fn cleanup_window(app: &mut App, ui: &mut Ui) {
    use crate::daw::cleanup::{megabytes, remove, Kind};
    let Some(items) = app.daw.cleanup.as_mut() else { return };
    let mut open = !crate::ui::back(ui.ctx());
    let mut go = false;
    let id = Id::NULL.with("karvus_cleanup");
    crate::ui::place(egui::Window::new("Clean up project").id(id).constrain_to(crate::ui::window_bounds(ui.ctx(), id)).open(&mut open).default_width(460.0).collapsible(false), ui.ctx(), true).show(ui.ctx(), |ui| {
        if items.is_empty() {
            ui.label("Nothing to clean up.");
            return;
        }
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            for (kind, head, help) in [
                (Kind::Unused, "Not used by the saved project", "In the project's folder"),
                (Kind::EditedVideo, "Edited videos this project doesn't use", "Cut by the sample editor. Other projects may still use them"),
                (Kind::Cache, "Caches", "Made again when needed"),
            ] {
                if !items.iter().any(|i| i.kind == kind) {
                    continue;
                }
                ui.add_space(4.0);
                ui.label(RichText::new(head).strong()).hint(help);
                for it in items.iter_mut().filter(|i| i.kind == kind) {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut it.on, &it.label).hint(it.path.display().to_string());
                        ui.label(RichText::new(megabytes(it.bytes)).small().color(pal::text_dim()));
                    });
                }
            }
        });
        ui.separator();
        let (n, b) = items.iter().filter(|i| i.on).fold((0, 0), |(n, b), i| (n + 1, b + i.bytes));
        ui.horizontal(|ui| {
            if ui.add_enabled(n > 0, egui::Button::new(format!("Delete {n} ({})", megabytes(b)))).clicked() {
                go = true;
            }
            ui.label(RichText::new("Deleted files can't be brought back by Undo.").small().color(pal::warn()));
        });
    });
    if go {
        let (n, b, errs) = remove(items);
        app.daw.status = Some(if errs.is_empty() { format!("Cleaned up {n} item(s), {} freed", megabytes(b)) } else { format!("Cleaned up {n}; couldn't delete: {}", errs.join(", ")) });
        app.daw.cleanup = None;
    } else if !open {
        app.daw.cleanup = None;
    }
}

fn snapshot_menu(app: &mut App, ui: &mut Ui) {
    let Some(project) = app.daw.project.path.clone() else {
        ui.add_enabled(false, egui::Button::new("Snapshots (save the project first)"));
        return;
    };
    let mut open = None;
    ui.menu_button("Snapshots", |ui| {
        let d = &mut app.daw;
        ui.label(RichText::new("A snapshot is a copy of the project as it is now, kept in a folder next to it.").small().color(pal::text_dim()));
        ui.horizontal(|ui| {
            if d.snapshot_name.is_empty() {
                d.snapshot_name = crate::daw::edit::now_label();
            }
            ui.add(egui::TextEdit::singleline(&mut d.snapshot_name).desired_width(160.0));
            if ui.button("Save snapshot").clicked() {
                let name = d.snapshot_name.clone();
                d.status = Some(match d.save_snapshot(&name) {
                    Ok(p) => format!("Saved snapshot {}", p.display()),
                    Err(e) => format!("Couldn't save the snapshot: {e:#}"),
                });
                d.snapshot_name.clear();
                ui.close();
            }
        });
        let list = crate::daw::edit::snapshots(&project);
        if !list.is_empty() {
            ui.separator();
        }
        for (name, path) in list {
            if ui.button(format!("Open {name}")).hint("Open this snapshot (it becomes the open project)").clicked() {
                open = Some(path);
                ui.close();
            }
        }
    });
    if let Some(p) = open {
        replace_project(app, Pending::Open(p));
    }
}

/// Copy the selected clips, and say so.
fn clip_copy(app: &mut App, ui: &Ui) {
    let n = app.daw.copy_clips();
    if n > 0 {
        app.daw.auto_ui.clipboard = None;
        // something on the system clipboard, so the next Ctrl+V arrives
        ui.ctx().copy_text(format!("{n} Karvus clip(s)"));
        app.daw.status = Some(format!("Copied {n} clip{}", if n == 1 { "" } else { "s" }));
    }
}

/// The DAW page's keys (the Video mode uses them while its song panel has the keyboard).
pub fn shortcuts(app: &mut App, ui: &mut Ui) {
    use crate::ui::shortcuts::{on, Cmd};
    if on(ui, Cmd::SaveAs) {
        save_project(app, true);
    }
    if on(ui, Cmd::Save) {
        save_project(app, false);
    }
    if on(ui, Cmd::Open) {
        replace_project(app, Pending::OpenDialog);
    }
    let typing = ui.memory(|m| m.focused().is_some());
    if typing {
        return;
    }
    for w in Win::ALL {
        if on(ui, w.cmd()) {
            app.daw.toggle(w);
        }
    }
    if on(ui, Cmd::DockMax) {
        let ws = &mut app.daw.windows;
        ws.dock_max = !(ws.dock_open && ws.dock_max);
        ws.dock_open = true;
    }
    // Shift+Tab: between the devices and the piano roll, as in other DAWs' detail views
    if on(ui, Cmd::DetailSwap) {
        let next = if app.daw.is_open(Win::Devices) { Win::PianoRoll } else { Win::Devices };
        app.daw.show(next);
    }
    if on(ui, Cmd::Redo) {
        app.daw.redo();
    }
    if on(ui, Cmd::Undo) {
        app.daw.undo();
    }
    if on(ui, Cmd::Play) {
        app.daw.toggle_play();
    }
    if on(ui, Cmd::Record) {
        app.daw.record();
    }
    if on(ui, Cmd::Inspector) {
        app.daw.inspector.open = !app.daw.inspector.open;
    }
    if on(ui, Cmd::Browser) {
        app.daw.inspector.browser = !app.daw.inspector.browser;
    }
    if on(ui, Cmd::Marker) {
        let at = app.daw.position_beats();
        app.daw.add_marker(at);
    }
    let pr_focus = app.daw.is_open(Win::PianoRoll) && app.daw.windows.focus == Win::PianoRoll;
    let note_dup = pr_focus && pianoroll::keys(app, ui);
    if !pr_focus {
        let (copy, cut, paste) = (on(ui, Cmd::Copy), on(ui, Cmd::Cut), on(ui, Cmd::Paste));
        let auto = automation::selected(&app.daw);
        if let Some(c) = auto.filter(|_| copy || cut) {
            automation::copy(&mut app.daw, c);
            ui.ctx().copy_text("1 Karvus automation clip".into());
            if cut {
                app.daw.delete_auto_clip(c);
            }
        } else {
            if copy {
                clip_copy(app, ui);
            }
            if cut {
                clip_copy(app, ui);
                app.daw.cut_clips();
            }
        }
        if paste && app.daw.auto_ui.clipboard.is_some() {
            automation::paste(&mut app.daw, None);
        } else if paste {
            app.daw.paste_clips();
        }
        if on(ui, Cmd::SelectAll) {
            app.daw.select_everything();
        }
        if on(ui, Cmd::Deselect) {
            app.daw.select_clips(Vec::new());
            app.daw.auto_ui.sel = None;
        }
        clip_keys(app, ui);
        for (c, cents) in [(Cmd::ClipUp, 100.0), (Cmd::ClipDown, -100.0), (Cmd::ClipOctUp, 1200.0), (Cmd::ClipOctDown, -1200.0), (Cmd::ClipCentUp, 1.0), (Cmd::ClipCentDown, -1.0)] {
            if on(ui, c) {
                app.daw.pitch_clips(cents);
            }
        }
        if on(ui, Cmd::ClipReverse) {
            app.daw.reverse_selected();
        }
        if on(ui, Cmd::ClipUnique) {
            super::daw::clipshift::make_unique(&mut app.daw);
        }
    }
    let auto = automation::selected(&app.daw).filter(|_| !pr_focus);
    if let Some(c) = auto.filter(|_| on(ui, Cmd::Duplicate)) {
        app.daw.auto_ui.sel = app.daw.duplicate_auto_clip(c);
    } else if !note_dup && on(ui, Cmd::Duplicate) {
        app.daw.duplicate_clips();
    }
    if !pr_focus && on(ui, Cmd::Split) {
        split_at_playhead(app);
    }
    if scenes::has_keys(&app.daw) && on(ui, Cmd::Delete) {
        scenes::remove(&mut app.daw);
    } else if let Some(c) = auto.filter(|_| on(ui, Cmd::Delete)) {
        app.daw.delete_auto_clip(c);
    } else if on(ui, Cmd::Delete) {
        let has_sel_notes = app.daw.selected_notes_mut().map(|n| n.iter().any(|n| n.selected)).unwrap_or(false);
        if pr_focus && linetools::delete_points(&mut app.daw) {
        } else if pr_focus && has_sel_notes {
            app.daw.push_undo();
            if let Some(n) = app.daw.selected_notes_mut() {
                n.retain(|n| !n.selected);
            }
            app.daw.snap_dirty = true;
        } else {
            app.daw.delete_clips();
        }
    }
    if pr_focus && on(ui, Cmd::SelectAll) {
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
        if (0..128).contains(&m) && !app.daw.held_live.iter().any(|h| (h.0, h.1) == (track, m as u8)) {
            let pitch = crate::daw::tuning::live_pitch(m as u8, &app.daw.live_tuning());
            app.daw.live_pitch(track, pitch, true);
            app.daw.held_live.push((track, m as u8, pitch));
        }
    }
    for m in released {
        let held: Vec<(u64, u8, f64)> = app.daw.held_live.iter().filter(|h| h.1 as i32 == m).copied().collect();
        for (t, _, p) in held {
            app.daw.live_pitch(t, p, false);
        }
        app.daw.held_live.retain(|h| h.1 as i32 != m);
    }
}

pub fn transport(app: &mut App, ui: &mut Ui) {
    let lay = app.prefs.layout.clone();
    ui.horizontal_wrapped(|ui| transport_parts(app, ui, &lay.bar.shown(&layouts::BAR)));
    // (the Video page has its Render button there)
    if !lay.window_row && app.mode != crate::app::Mode::Video {
        return;
    }
    window_row(app, ui);
}

/// Parts of the transport bar (`layouts::BAR`), in a row.
pub fn transport_parts(app: &mut App, ui: &mut Ui, parts: &[&str]) {
    let d = &mut app.daw;
    {
        let beats = d.position_beats();
        let tempo = d.project.tempo();
        for (nth, part) in parts.iter().copied().enumerate() {
            if nth > 0 && matches!(part, "bar" | "loop" | "snap" | "master") {
                ui.separator();
            }
            match part {
                "play" => {
                    let playing = d.engine.shared.is_playing();
                    let big = |t: &str| egui::Button::new(RichText::new(t).size(ts(16.0))).min_size(egui::vec2(52.0, 34.0));
                    let r = ui.add(big(if playing { "Pause" } else { "Play" }).selected(playing)).hint(format!("Play / pause ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::Play)));
                    mark(ui.ctx(), Spot::Play, r.rect);
                    if r.clicked() {
                        if playing {
                            d.finish_recording();
                            d.engine.shared.stop();
                        } else {
                            d.play();
                        }
                    }
                    if ui.add(big("Stop")).hint("Stop: back to where playback started; again: back to the start").clicked() {
                        d.stop();
                    }
                    let rec = d.recording.is_some();
                    let rb = egui::Button::new(RichText::new("Rec").size(ts(16.0)).color(if rec { crate::ui::color::polarity_text(pal::record()) } else { pal::record_text() })).fill(if rec { pal::record() } else { pal::bg_raised() }).min_size(egui::vec2(46.0, 34.0));
                    if ui.add(rb).hint(format!("Record the audio input onto the armed audio track (R in the inspector), else the selected audio track or a new one ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::Record))).clicked() {
                        d.record();
                    }
                }
                "position" => {
                    let (bar, bar_start) = tempo.bar_at(beats);
                    let unit = 4.0 / tempo.sig(beats).1 as f64;
                    let bar = bar + 1;
                    let beat = ((beats - bar_start) / unit + 1e-9).floor() as i64 + 1;
                    let tick = ((((beats - bar_start) / unit).fract()) * 96.0) as i64;
                    let secs = d.project.beats_to_secs(beats);
                    super::daw::strip::lcd(ui, "BAR . BEAT . TICK", &format!("{bar:>3}.{beat}.{tick:02}"), 128.0, pal::accent()).hint("The playhead");
                    super::daw::strip::lcd(ui, "TIME", &format!("{}:{:06.3}", (secs / 60.0) as i64, secs % 60.0), 104.0, pal::text());
                }
                "tempo" => {
                    let changes = !d.project.tempo_map.points.is_empty();
                    // the start tempo: drag up / down, or click and type
                    let edit_id = ui.scope_id().with("bpm_edit");
                    let te_id = edit_id.with("field");
                    let editing: Option<String> = ui.data(|m| m.get_temp(edit_id));
                    if let Some(mut text) = editing {
                        let shown = format!("{:.2}", d.project.bpm);
                        let field = egui::TextEdit::singleline(&mut text).id(te_id).font(fmono(17.0)).hint_text(shown).align(egui::Align2::RIGHT_CENTER);
                        let r = ui.add_sized(egui::vec2(84.0, 34.0), field).hint("Type the tempo, Enter to apply, Esc to cancel");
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
                        r.hint(if changes { format!("Tempo at the playhead; {:.2} at the start (click to type the start tempo, drag up / down to change it, Shift: fine)", d.project.bpm) } else { "Click to type, drag up / down to change (Shift: fine)".into() });
                    }
                    let sig = tempo.sig(beats);
                    super::daw::strip::lcd(ui, "SIG", &format!("{}/{}", sig.0, sig.1), 52.0, pal::text());
                }
                "bar" => {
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
                    if ui.add(egui::Button::new("Tempo map").selected(d.tempo_lane || !d.project.tempo_map.is_empty())).hint("Show the tempo lane: tempo changes, glides and time signatures over the song").clicked() {
                        d.tempo_lane = !d.tempo_lane;
                    }
                }
                "loop" => {
                    if ui.add(egui::Button::new("Loop").selected(d.project.loop_on)).hint("Loop region (Ctrl+drag on the ruler to set it)").clicked() {
                        d.project.loop_on = !d.project.loop_on;
                        d.snap_dirty = true;
                    }
                    if ui.add(egui::Button::new("Metronome").selected(d.project.metronome)).clicked() {
                        d.project.metronome = !d.project.metronome;
                        d.snap_dirty = true;
                    }
                    ui.toggle_value(&mut d.follow, "Follow");
                }
                "snap" => {
                    ui.label("Snap");
                    snap_combo(ui, "arr_snap", &mut d.snap);
                    ui.label("Zoom");
                    // keep the playhead (if visible) or the left edge in place
                    let anchor = ((d.position_beats() - d.view_beat) as f32 * d.px_per_beat).clamp(0.0, 600.0);
                    if ui.small_button("-").hint("Zoom out (Ctrl+wheel over the timeline)").clicked() {
                        arrange::zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, 1.0 / 1.4, anchor, 2.0, 600.0);
                    }
                    if ui.small_button("+").hint("Zoom in (Ctrl+wheel over the timeline)").clicked() {
                        arrange::zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, 1.4, anchor, 2.0, 600.0);
                    }
                }
                "master" => {
                    ui.label("Master");
                    let master = crate::daw::automation::Target::MasterVolume;
                    let mut v = d.automated_vol(master).unwrap_or(d.project.master_volume);
                    if ui.add(egui::Slider::new(&mut v, 0.0..=2.0).clamping(egui::SliderClamping::Edits).show_value(false)).changed() {
                        d.project.master_volume = v;
                        d.take_over(master);
                    }
                    meter(ui, d.master_meter, 70.0);
                }
                _ => {}
            }
        }
        if let Some(job) = &d.export {
            ui.separator();
            ui.spinner();
            ui.label(format!("Rendering {:.0}%", job.progress.load(std::sync::atomic::Ordering::Relaxed) as f32 / 10.0));
        }
    }
}

fn window_row(app: &mut App, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        let d = &mut app.daw;
        ui.toggle_value(&mut d.inspector.open, "Inspector").hint(format!("The selected track's and clip's settings ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::Inspector)));
        ui.toggle_value(&mut d.inspector.browser, "Browser").hint(format!("Files, the project bin and plugins ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::Browser)));
        if app.mode == crate::app::Mode::Video {
            let r = ui.toggle_value(&mut app.daw.is_open(Win::Render), "Render").hint(crate::ui::shortcuts::with_key("Render the project to a video or audio file", crate::ui::shortcuts::Cmd::WinRender));
            mark(ui.ctx(), Spot::RenderButton, r.rect);
            if r.clicked() {
                app.daw.toggle(Win::Render);
            }
            return;
        }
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

/// For a frozen track: a bar saying so, with Unfreeze (and Refreeze when out of date).
/// Returns true while the track stays frozen (the caller disables its editing).
pub fn frozen_banner(d: &mut crate::daw::DawState, ui: &mut Ui, track: u64) -> bool {
    let sr = d.engine.sample_rate();
    let Some(stale) = d.project.track(track).filter(|t| t.frozen.is_some()).map(|t| t.freeze_stale(&d.project, sr)) else { return false };
    let mut act = None;
    egui::Frame::new().fill(pal::bg_raised()).inner_margin(egui::Margin::symmetric(8, 4)).corner_radius(cr(3.0)).show(ui, |ui| {
        ui.horizontal(|ui| {
            let (text, c) = if stale { ("Frozen, out of date: refreeze it, or unfreeze to edit", pal::target()) } else { ("Frozen: unfreeze the track to edit it", pal::accent()) };
            ui.label(RichText::new(text).color(c));
            if ui.button("Unfreeze").clicked() {
                act = Some(false);
            }
            if stale && ui.button("Refreeze").clicked() {
                act = Some(true);
            }
        });
    });
    match act {
        Some(false) => {
            d.unfreeze_track(track);
            false
        }
        Some(true) => {
            d.freeze_track(track);
            true
        }
        None => true,
    }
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
        ui.painter().rect_filled(row, cr(2.0), pal::meter_back());
        let col = if *v > 0.98 { pal::meter_over() } else if *v > 0.7 { pal::meter_high() } else { pal::meter_low() };
        ui.painter().rect_filled(egui::Rect::from_min_size(row.min, egui::vec2(w * v.clamp(0.0, 1.0), 6.0)), cr(2.0), col);
    }
}

/// Take the engine's load: it rises at once and falls slowly.
fn dsp_load(app: &mut App) {
    let load = app.daw.engine.shared.take_load();
    let d = &mut app.daw;
    d.dsp_load = if load > d.dsp_load { load } else { d.dsp_load * 0.97 + load * 0.03 };
}

pub fn status(app: &mut App, ui: &mut Ui) {
    dsp_load(app);
    let d = &mut app.daw;
    let msg = d.status.clone().unwrap_or_else(|| app.status.clone());
    ui.horizontal(|ui| {
        crate::ui::status_text(ui, &msg);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let d = &app.daw;
            let e = &d.engine;
            let chip = |ui: &mut Ui, t: String, c: Color32, help: &str| {
                egui::Frame::new().fill(pal::bg()).corner_radius(cr(3.0)).inner_margin(egui::Margin::symmetric(6, 1)).show(ui, |ui| ui.label(RichText::new(t).small().monospace().color(c))).response.hint(help);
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
            chip(ui, format!("{} Hz", e.sample_rate()), pal::text_dim(), "Sample rate (Settings > Audio)");
            if e.buffer > 0 {
                chip(ui, format!("{} · {:.1} ms", e.buffer, e.buffer as f64 * 1000.0 / sr), pal::text_dim(), "Buffer size and its latency");
            }
            if !e.device_name.is_empty() {
                chip(ui, format!("{} · {}", e.host, e.device_name), pal::text_dim(), "Audio backend and device (Settings > Audio)");
            }
        });
    });
}

/// Which list the browser shows.
pub fn browser_tabs(app: &mut App, ui: &mut Ui) {
    use crate::daw::BrowserTab;
    for (t, name, help) in [(BrowserTab::Files, "Files", "Samples, videos and projects on disk"), (BrowserTab::Bin, "Project bin", "Media gathered for this project"), (BrowserTab::Plugins, "Plugins", "Instruments and effects")] {
        if ui.add(egui::Button::new(RichText::new(name).small()).selected(app.daw.browser_tab == t)).hint(help).clicked() {
            app.daw.browser_tab = t;
        }
    }
}

/// The browser panel (right): files on disk, the project bin, and plugins.
pub fn side_browser(app: &mut App, ui: &mut Ui) {
    use crate::daw::BrowserTab;
    crate::ui::touch::list(ui.available_rect_before_wrap());
    // (on a phone they are in the page's header)
    if !crate::ui::phone::on() {
        ui.horizontal(|ui| browser_tabs(app, ui));
        ui.separator();
    }
    if app.daw.browser_tab != BrowserTab::Plugins {
        audition::view(app, ui);
    }
    match app.daw.browser_tab {
        BrowserTab::Files => files::view(app, ui),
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

// ---------------------------------------------------------------- project files

pub fn import_audio(app: &mut App, path: &std::path::Path, track: Option<u64>, beat: f64) {
    let sr = app.daw.engine.sample_rate();
    match crate::daw::DawState::load_audio_heard(path, sr, crate::video::hear::of(path)) {
        Ok((b, _)) => {
            let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            app.daw.add_audio_clip(track, beat, b, &name, Some(path.to_path_buf()));
            use crate::video::hear::{self, Part};
            if crate::video::is_video(path) && hear::of(path).is_plain() && crate::video::media::probe(path).is_ok_and(|i| i.tracks.iter().any(|t| t.parts().contains(&Part::Centre))) {
                app.daw.status = Some(format!("{name} has surround sound: right-click the clip > Sound of the file > {} for the speech with less music and effects", Part::Centre.label()));
            }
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
        Pending::OpenDialog => open_project_dialog(),
        Pending::Join => multiplayer::join(app),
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
        ui.set_width(crate::ui::fit(ui, 420.0));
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
                    if ui.button("Delete").hint("Throw this copy away").clicked() {
                        act = Some((i, false));
                    }
                    if ui.button(RichText::new("Recover").strong()).clicked() {
                        act = Some((i, true));
                    }
                });
            });
            ui.separator();
        }
        if ui.button("Later").hint("Keep the copies and ask again next time").clicked() {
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
            relink::open(app, crate::daw::relink::Source::Autosave(r));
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
            Pending::Join => "before joining the session",
            _ => "before opening another project",
        };
        let name = if app.daw.project.path.is_some() { format!("“{}”", app.daw.project.name) } else { "this project".into() };
        if project {
            ui.label(RichText::new(format!("Save the changes to {name} {what}?")).strong());
        } else {
            ui.label(RichText::new(format!("Save the sample editor's sample {what}?")).strong());
        }
        if app.daw.collab.is_some() {
            ui.label(if app.daw.collab.as_ref().is_some_and(|c| c.is_host()) { "This ends the multiplayer session for everyone." } else { "This also leaves the multiplayer session." });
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
            app.confirm = None;
            save_before(app, p, project, sample);
        }
        Some(1) => {
            app.confirm = None;
            run_pending(app, p);
        }
        Some(_) => app.confirm = None,
        None => {}
    }
}

/// Save what has to be saved, then do `p`. Anything not saved (a cancelled file dialog, an
/// error) asks the question again.
fn save_before(app: &mut App, p: Pending, project: bool, sample: bool) {
    if project {
        save_project_then(app, false, move |app, ok| if ok { save_before(app, p, false, sample) } else { app.confirm = Some(p) });
    } else if sample {
        app.save_or_ask(false, move |app| if app.dirty { app.confirm = Some(p) } else { save_before(app, p, false, false) });
    } else {
        run_pending(app, p);
    }
}

/// Save the project (asking for a file when it has none).
pub fn save_project(app: &mut App, save_as: bool) {
    save_project_then(app, save_as, |_, _| ());
}

/// `save_project`, then `then` with whether it was saved (not when cancelled or failed).
fn save_project_then(app: &mut App, save_as: bool, then: impl FnOnce(&mut App, bool) + 'static) {
    match (&app.daw.project.path, save_as) {
        (Some(p), false) => {
            let p = p.clone();
            let ok = save_project_to(app, &p);
            then(app, ok);
        }
        (at, _) => {
            let mut d = crate::ui::dialog::FileDialog::new().add_filter("Karvus project", &["karvus"]).set_file_name(format!("{}.karvus", app.daw.project.name));
            // (one that has a file is left where the system's dialog starts)
            if let (None, Some(dir)) = (at, crate::settings::get().projects_folder()) {
                d = d.set_directory(dir);
            }
            d.ask(crate::ui::dialog::Kind::Save, |app, v| {
                let ok = v.into_iter().next().is_some_and(|mut p| {
                    if p.extension().is_none() {
                        p.set_extension("karvus");
                    }
                    save_project_to(app, &p)
                });
                then(app, ok);
            });
        }
    }
}

fn save_project_to(app: &mut App, path: &std::path::Path) -> bool {
    match crate::daw::file::save(&app.daw, path) {
        Ok(()) => {
            app.daw.project.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            app.daw.project.path = Some(path.to_path_buf());
            app.daw.status = Some(format!("Saved {}", path.display()));
            app.daw.mark_saved();
            crate::recent::add(path);
            true
        }
        Err(e) => {
            app.daw.status = Some(format!("Save failed: {e:#}"));
            false
        }
    }
}

fn open_project_dialog() {
    crate::ui::dialog::FileDialog::new().add_filter("Any project", &["karvus", "zip", "tar.gz", "tgz", "flp", "als", "dawproject", "veg", "json"]).add_filter("Karvus project", &["karvus", "zip", "tar.gz", "tgz"]).file_then(|app, p| open_project_path(app, &p));
}

/// Finish opening another DAW's project once its file is unpacked (called every frame).
pub fn poll_open(app: &mut App) {
    let Some(job) = &app.daw.exchange_open else { return };
    let name = job.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let Some(r) = job.poll() else {
        app.daw.status = Some(format!("Opening {name}… {} %", job.progress.load(std::sync::atomic::Ordering::Relaxed) / 10));
        return;
    };
    let path = job.path.clone();
    app.daw.exchange_open = None;
    match r.and_then(|l| crate::daw::exchange::import(&mut app.daw, l, Some(&mut app.browser.db))) {
        Ok(w) => {
            app.daw.saved = 0; // an import is not a saved project yet
            app.daw.status = Some(if w.is_empty() { format!("Imported {name}") } else { format!("Imported {name}. {}", w.join(". ")) });
            crate::recent::add(&path);
        }
        Err(e) => app.daw.status = Some(format!("Import failed: {e:#}")),
    }
}

/// Open a .karvus project, or import one of another DAW (.flp, .als, .dawproject, .veg, XLETH's project.json) as a new
/// project.
pub fn open_project_path(app: &mut App, p: &std::path::Path) {
    if archive::is_archive(p) {
        archive::open(app, p);
        return;
    }
    if crate::daw::exchange::kind(p) == Some(crate::daw::exchange::Kind::Vegas) {
        // (its media is rarely where it was)
        relink::open(app, crate::daw::relink::Source::Import(p.to_path_buf()));
        return;
    }
    if crate::daw::exchange::kind(p).is_some() {
        app.daw.exchange_open = Some(crate::daw::exchange::OpenJob::start(p, app.daw.engine.sample_rate(), Default::default()));
        return;
    }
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
    relink::open(app, crate::daw::relink::Source::Project(p.to_path_buf()));
}
