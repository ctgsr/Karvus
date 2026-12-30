//! Settings > Debug: the log, what to send along with a bug report, and frame times.

use super::settings::{card, note, row, section};
use super::theme::*;
use super::HintExt as _;
use crate::app::App;
use crate::log;
use egui::{vec2, RichText, Ui};

#[derive(Default)]
pub struct DebugUi {
    filter: String,
    /// The lines shown, and what they were made from.
    lines: Vec<log::Line>,
    made: Option<(u64, String)>,
    /// The status lines that are in the log already.
    said: [String; 4],
    message: String,
    /// The last internal error's text, read when the page opens.
    crash: Option<Option<String>>,
}

/// Put new status messages in the log, too (each frame). A count going up isn't news.
pub fn watch_status(app: &mut App) {
    let same = |a: &str, b: &str| a.chars().filter(|c| !c.is_ascii_digit()).eq(b.chars().filter(|c| !c.is_ascii_digit()));
    for (i, now) in [app.status.as_str(), app.daw.status.as_deref().unwrap_or(""), app.player_error.as_deref().unwrap_or(""), app.daw.engine.error.as_deref().unwrap_or("")].into_iter().enumerate() {
        let said = &mut app.debug.said[i];
        if !now.is_empty() && !same(now, said) {
            log::keep(if i < 2 { "status" } else { "audio" }, now);
            *said = now.to_string();
        }
    }
}

pub fn page(app: &mut App, ui: &mut Ui) {
    let crash = app.debug.crash.get_or_insert_with(|| std::fs::read_to_string(log::crash_file()).ok()).clone();
    section(ui, "Bug report");
    card(ui, |ui| {
        note(ui, "What Karvus is running on, the settings that matter for it, and the log. Nothing is sent anywhere: it goes to the clipboard. It can hold names of files, plugins, tracks and people, so read it before you post it.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Copy report").hint("Everything below in one text, for a bug report").clicked() {
                let mut t = about(app);
                if let Some(c) = &crash {
                    t += &format!("\n--- last internal error ---\n{c}");
                }
                t += &format!("\n--- log (times in UTC) ---\n{}\n", text(&log::lines("")));
                ui.ctx().copy_text(t);
                app.debug.message = "Copied the report".into();
            }
            if ui.button("Copy system info").hint("The report without the log").clicked() {
                ui.ctx().copy_text(about(app));
                app.debug.message = "Copied the system info".into();
            }
            ui.label(RichText::new(&app.debug.message).color(pal::text_dim()));
        });
    });
    if let Some(c) = crash {
        section(ui, "Last internal error");
        card(ui, |ui| {
            note(ui, "Something went wrong inside Karvus, now or in an earlier run. This says where.");
            ui.add(egui::Label::new(RichText::new(c.lines().take(4).collect::<Vec<_>>().join("\n")).monospace().size(ts(11.0))).wrap());
            ui.horizontal(|ui| {
                if ui.button("Copy it").clicked() {
                    ui.ctx().copy_text(c);
                }
                if ui.button("Forget it").hint("Delete the note about it").clicked() {
                    let _ = std::fs::remove_file(log::crash_file());
                    app.debug.crash = None;
                }
            });
        });
    }
    section(ui, "Log");
    card(ui, |ui| {
        let p = &mut app.prefs.debug;
        ui.checkbox(&mut p.log_file, "Write the log to a file").hint("From now on and at every start, so that it is still there after a crash. The last five files are kept.");
        ui.checkbox(&mut p.detailed, "Detailed").hint("Also plugins being loaded and opened, MIDI coming in, and the tools an assistant uses (MCP)");
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut app.debug.filter).hint_text("filter…").desired_width(130.0));
            if ui.button("Copy log").hint("The lines shown here").clicked() {
                ui.ctx().copy_text(text(&app.debug.lines));
                app.debug.message = format!("Copied {} lines", app.debug.lines.len());
            }
            if ui.button("Clear").hint("Only here: files stay").clicked() {
                log::clear();
            }
            if ui.button("Open folder").hint("Where the log files are").clicked() {
                let dir = log::dir();
                if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| crate::platform::show_in_file_manager(&dir)) {
                    app.debug.message = format!("Couldn't open it: {e}");
                }
            }
        });
        view(&mut app.debug, ui);
        // (others write to it at any time)
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    });
    section(ui, "Speed");
    card(ui, |ui| {
        let mut on = crate::prof::watching();
        if ui.checkbox(&mut on, "Show frame times").hint("A small window with how long each part of the screen takes. Karvus draws without a pause while it is on. Off again at the next start.").changed() {
            crate::prof::watch(on);
        }
    });
    section(ui, "Folders");
    card(ui, |ui| {
        for (name, dir) in [("Settings", crate::settings::config_dir()), ("Data", crate::platform::data_base().join("karvus")), ("Cache", crate::platform::cache_base().join("karvus"))] {
            row(ui, name, |ui| {
                if ui.button("Open").hint(dir.display().to_string()).clicked() {
                    if let Err(e) = crate::platform::show_in_file_manager(&dir) {
                        app.debug.message = format!("Couldn't open it: {e}");
                    }
                }
            });
        }
        note(ui, "Your accounts' key files are in the settings folder: never send those to anyone.");
    });
}

fn text(lines: &[log::Line]) -> String {
    lines.iter().map(|l| l.show()).collect::<Vec<_>>().join("\n")
}

/// The newest lines, at the bottom.
fn view(d: &mut DebugUi, ui: &mut Ui) {
    let now = (log::version(), d.filter.clone());
    if d.made.as_ref() != Some(&now) {
        d.lines = log::lines(&d.filter);
        d.made = Some(now);
    }
    let font = egui::FontId::monospace(ts(11.0));
    let h = ui.fonts_mut(|f| f.row_height(&font));
    egui::Frame::new().fill(pal::bg_deep()).corner_radius(cr(4.0)).inner_margin(6).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if d.lines.is_empty() {
            note(ui, if d.filter.trim().is_empty() { "Nothing to say so far." } else { "No line has that in it." });
        }
        ui.spacing_mut().item_spacing.y = 2.0;
        egui::ScrollArea::both().id_salt("debug_log").max_height(ts(240.0)).auto_shrink([false, true]).stick_to_bottom(true).show_rows(ui, h, d.lines.len(), |ui, rows| {
            for l in &d.lines[rows] {
                // (one row each; copying has all of it)
                let s = l.show().replace('\n', " / ");
                let c = if l.area == "error" { pal::error() } else { pal::text() };
                ui.add(egui::Label::new(RichText::new(s).font(font.clone()).color(c)).extend());
            }
        });
    });
}

/// The computer and the settings that matter, one per line.
fn about(app: &App) -> String {
    let mut v = vec![super::about::build_line()];
    let os = std::fs::read_to_string("/etc/os-release").ok().and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|n| n.trim_matches('"').to_string())));
    v.push(format!("System: {} {}{}", std::env::consts::OS, std::env::consts::ARCH, os.map(|o| format!(", {o}")).unwrap_or_default()));
    if cfg!(target_os = "linux") {
        v.push(format!("Desktop: {}, {}", std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "?".into()), if std::env::var_os("WAYLAND_DISPLAY").is_some() { "Wayland" } else { "X11" }));
    }
    let free = crate::platform::free_memory().map(|b| format!(", {:.1} GB memory free", b as f64 / (1u64 << 30) as f64)).unwrap_or_default();
    v.push(format!("Processor threads: {}{free}", std::thread::available_parallelism().map_or(0, |n| n.get())));
    let a = &app.prefs.audio;
    v.push(format!("Audio: {a:?}, running at {} Hz", app.daw.engine.shared.sample_rate));
    for e in [&app.player_error, &app.daw.engine.error].into_iter().flatten() {
        v.push(format!("Audio error: {e}"));
    }
    let gpu = if app.prefs.video_gpu { crate::video::gpu::adapter_name().unwrap_or_else(|| "no usable graphics card".into()) } else { "switched off".into() };
    v.push(format!("Video on the graphics card: {gpu}"));
    v.push(format!("Rubber Band: {}, MuScriptor: {}", yes(crate::dsp::rubberband::available()), yes(cfg!(muscriptor))));
    v.push(format!("Interface scale: {}, theme: {}", app.prefs.ui_scale, app.prefs.theme));
    let p = &app.daw.project;
    v.push(format!("Song: {} tracks, {} clips, {}", p.tracks.len(), p.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), if app.daw.collab.is_some() { "in a multiplayer session" } else { "not shared" }));
    let mut used: Vec<String> = p.tracks.iter().flat_map(|t| t.instruments.iter().filter_map(|i| match &i.kind {
        crate::daw::project::InstKind::Plugin(p) => Some(p),
        _ => None,
    }).chain(&t.fx)).chain(&p.master_fx).filter(|s| s.r.format != crate::plugins::Format::Builtin).map(|s| format!("{} ({})", s.r.name, s.r.format.label())).collect();
    used.sort();
    used.dedup();
    v.push(format!("Plugins in it: {}", if used.is_empty() { "none".into() } else { used.join(", ") }));
    for (path, why) in app.browser.db.failed() {
        v.push(format!("Plugin that doesn't work: {path}: {why}"));
    }
    v.iter().map(|l| log::clean(l) + "\n").collect()
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// The small window with the frame times.
pub fn times(ui: &mut Ui) {
    if !crate::prof::watching() {
        return;
    }
    let mut open = true;
    egui::Window::new("Frame times").id(egui::Id::NULL.with("karvus_times")).open(&mut open).resizable(false).default_pos(ui.ctx().content_rect().right_top() + vec2(-300.0, 90.0)).show(ui.ctx(), |ui| {
        ui.set_width(250.0);
        let Some(s) = crate::prof::seen() else {
            note(ui, "Measuring…");
            return;
        };
        ui.label(RichText::new(format!("{:.0} frames a second", s.fps)).strong());
        egui::Grid::new("times").num_columns(2).show(ui, |ui| {
            for (name, ms) in s.parts.iter().take(16) {
                ui.label(RichText::new(name.to_string()).small());
                ui.label(RichText::new(format!("{ms:.2} ms")).small().monospace());
                ui.end_row();
            }
        });
    });
    if !open {
        crate::prof::watch(false);
    }
}
