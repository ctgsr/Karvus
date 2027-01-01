//! The Settings window (top bar "Settings", Ctrl+,) and the sample editor's Settings tab: pages
//! down the left (across the top where it is narrow), each with its settings in cards.

use crate::ui::HintExt as _;
use super::theme::*;
use super::widgets::combo;
use crate::app::App;
use crate::audio::WavFormat;
use crate::dsp::notes::OctaveConvention;
use egui::{pos2, vec2, Rect, RichText, Sense, Ui};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    General,
    Appearance,
    Audio,
    Midi,
    Plugins,
    Video,
    Models,
    Editor,
    Shortcuts,
    Nostr,
    Sharing,
    Tutorials,
    Debug,
}

impl Tab {
    pub const ALL: [Tab; 13] = [Tab::General, Tab::Appearance, Tab::Audio, Tab::Midi, Tab::Plugins, Tab::Video, Tab::Models, Tab::Editor, Tab::Shortcuts, Tab::Nostr, Tab::Sharing, Tab::Tutorials, Tab::Debug];
    pub fn name(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Appearance => "Appearance",
            Tab::Audio => "Audio",
            Tab::Midi => "MIDI",
            Tab::Plugins => "Plugins",
            Tab::Video => "Video",
            Tab::Models => "Models",
            Tab::Editor => "Sample editor",
            Tab::Shortcuts => "Shortcuts",
            Tab::Nostr => "Nostr",
            Tab::Sharing => "Sharing",
            Tab::Tutorials => "Tutorials",
            Tab::Debug => "Debug",
        }
    }
    fn about(self) -> &'static str {
        match self {
            Tab::General => "Saving, note names and how Karvus starts",
            Tab::Appearance => "Theme and the size of everything",
            Tab::Audio => "Where sound goes out and comes in",
            Tab::Midi => "Keyboards and controllers",
            Tab::Plugins => "Where Karvus looks for plugins",
            Tab::Video => "The live preview, and what draws and encodes the picture",
            Tab::Models => "Downloads for Convert to MIDI and Separate stems",
            Tab::Editor => "Exporting and listening in the sample editor",
            Tab::Shortcuts => "Change any key",
            Tab::Nostr => "Your accounts and profile, and where posts go",
            Tab::Sharing => "Multiplayer, and assistants that work on your project",
            Tab::Tutorials => "Short guides to every part of Karvus",
            Tab::Debug => "The log, and what to send with a bug report",
        }
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.settings_open {
        return;
    }
    let mut open = !crate::ui::back(ui.ctx());
    crate::ui::place(
        egui::Window::new("Settings")
            .id(egui::Id::NULL.with("karvus_settings"))
            .constrain_to(crate::ui::window_bounds(ui.ctx(), egui::Id::NULL.with("karvus_settings")))
            .open(&mut open)
            .default_size([820.0, 620.0])
            .min_size([360.0, 240.0])
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center()),
        ui.ctx(),
        false,
    )
    .show(ui.ctx(), |ui| panel(app, ui));
    // (starting a tutorial closes it too)
    app.settings_open &= open;
    if !app.settings_open {
        crate::ui::daw::share::settings_closed(app);
    }
}

/// Narrower than this, the tabs go across the top.
const WIDE: f32 = 560.0;
const TABS_W: f32 = 150.0;

/// The tabs, then the chosen page, in all the room there is.
pub fn panel(app: &mut App, ui: &mut Ui) {
    let full = ui.available_rect_before_wrap();
    let wide = full.width() >= WIDE;
    if wide {
        let w = ts(TABS_W);
        let mut side = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(full.min, vec2(w, full.height()))).layout(egui::Layout::top_down(egui::Align::Min)));
        egui::ScrollArea::vertical().id_salt("settings_tabs").show(&mut side, |ui| tabs(&mut app.settings_tab, ui, true));
        let x = full.left() + w + 8.0;
        ui.painter().vline(x, full.y_range(), egui::Stroke::new(lw(1.0), pal::bg_raised()));
        let mut main = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(x + 12.0, full.top()), full.max)).layout(egui::Layout::top_down(egui::Align::Min)));
        page(app, &mut main);
        ui.allocate_rect(full, Sense::hover());
    } else {
        tabs(&mut app.settings_tab, ui, false);
        ui.separator();
        page(app, ui);
    }
    commit(app, ui);
}

fn tabs(now: &mut Tab, ui: &mut Ui, wide: bool) {
    if !wide {
        ui.horizontal_wrapped(|ui| {
            for t in Tab::ALL {
                ui.selectable_value(now, t, t.name());
            }
        });
        return;
    }
    ui.spacing_mut().item_spacing.y = 2.0;
    for t in Tab::ALL {
        let on = *now == t;
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ts(28.0)), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, t.name()));
        let p = ui.painter();
        if on || resp.hovered() {
            p.rect_filled(r, cr(5.0), if on { pal::bg_raised() } else { pal::card() });
        }
        if on {
            p.rect_filled(Rect::from_min_size(pos2(r.left(), r.top() + 6.0), vec2(3.0, r.height() - 12.0)), cr(2.0), pal::accent());
        }
        p.text(pos2(r.left() + 12.0, r.center().y), egui::Align2::LEFT_CENTER, t.name(), fid(13.0), if on || resp.hovered() { pal::text() } else { pal::text_dim() });
        if resp.hint(t.about()).clicked() {
            *now = t;
        }
    }
}

fn page(app: &mut App, ui: &mut Ui) {
    let t = app.settings_tab;
    ui.label(RichText::new(t.name()).strong().size(ts(20.0)));
    ui.label(RichText::new(t.about()).color(pal::text_dim()));
    ui.add_space(6.0);
    // (sideways too: whatever doesn't fit must not push the window off a phone's screen)
    let w = ui.available_width();
    egui::ScrollArea::both().id_salt(("settings_page", t as usize)).auto_shrink([false, false]).show(ui, |ui| {
        // (room for the scroll bar)
        ui.set_max_width(w - 10.0);
        match t {
            Tab::General => {
                projects(app, ui);
                window_start(app, ui);
                note_names(app, ui);
            }
            Tab::Appearance => appearance(app, ui),
            Tab::Audio => audio_devices(app, ui),
            Tab::Midi => {
                midi_inputs(app, ui);
                computer_keys(app, ui);
            }
            Tab::Plugins => plugins(app, ui),
            Tab::Video => video(app, ui),
            Tab::Models => {
                transcription(app, ui);
                stem_models(app, ui);
            }
            Tab::Editor => editor(app, ui),
            Tab::Shortcuts => {
                section(ui, "Keyboard shortcuts");
                card(ui, |ui| crate::ui::shortcuts::editor(ui, &mut app.prefs));
                editor_mouse(ui);
            }
            Tab::Nostr => nostr(app, ui),
            Tab::Sharing => sharing(app, ui),
            Tab::Tutorials => super::tutorial::list(app, ui),
            Tab::Debug => super::debug::page(app, ui),
        }
        ui.add_space(12.0);
    });
}

pub(super) fn section(ui: &mut Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(title).strong().color(pal::section()).size(ts(14.0)));
    ui.add_space(2.0);
}

pub(super) fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        // (seen in the window and in the sample editor's side panel, whose fills differ)
        .fill(pal::bg())
        .stroke(egui::Stroke::new(lw(1.0), pal::bg_raised()))
        .corner_radius(cr(8.0))
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 7.0;
            add(ui)
        })
        .inner
}

/// A setting: its name in a column that lines up over the page, then its controls.
pub(super) fn row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    ui.horizontal(|ui| {
        let w = ts(130.0).min(ui.available_width() * 0.35);
        let (r, _) = ui.allocate_exact_size(vec2(w, ui.spacing().interact_size.y), Sense::hover());
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
        c.add(egui::Label::new(RichText::new(label).color(pal::text())).truncate());
        ui.horizontal_wrapped(|ui| {
            // (a slider leaves room for its number)
            let s = ui.available_width() - ts(64.0);
            ui.spacing_mut().slider_width = ui.spacing().slider_width.min(s.max(30.0));
            add(ui)
        })
        .inner
    })
}

pub(super) fn note(ui: &mut Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(text).small().color(pal::text_dim())).wrap());
}

/// Save changed settings once the pointer is up (not on every frame of a drag), and apply
/// the ones that only apply then (the UI scale).
pub(crate) fn commit(app: &mut App, ui: &Ui) {
    if app.prefs != crate::settings::get() && !ui.input(|i| i.pointer.any_down()) {
        app.prefs.sanitize();
        if let Err(e) = crate::settings::save(&app.prefs) {
            app.status = format!("Couldn't save the settings: {e}");
        }
        app.apply_settings(ui.ctx());
    }
}

fn appearance(app: &mut App, ui: &mut Ui) {
    section(ui, "Theme");
    card(ui, |ui| {
        super::themes::picker(&mut app.themes, &mut app.prefs, ui);
        let p = &mut app.prefs;
        ui.separator();
        row(ui, "Interface size", |ui| {
            ui.add(egui::Slider::new(&mut p.ui_scale, 0.6..=2.0).step_by(0.05).custom_formatter(|v, _| format!("{:.0} %", v * 100.0))).hint("Scales the whole window (applied when you let go)");
            if (p.ui_scale - 1.0).abs() > 1e-3 && ui.small_button("100 %").clicked() {
                p.ui_scale = 1.0;
            }
        });
    });
}

fn window_start(app: &mut App, ui: &mut Ui) {
    section(ui, "At start");
    card(ui, |ui| {
        let p = &mut app.prefs;
        row(ui, "Open the window", |ui| {
            for (m, name) in crate::settings::WindowMode::ALL {
                if ui.selectable_value(&mut p.window, m, name).changed() {
                    p.window_chosen = true;
                }
            }
        })
        .response
        .hint("How Karvus opens next time. Shift+F11 switches fullscreen at any time.");
        ui.checkbox(&mut p.follow, "Follow the playhead").hint("The Follow button's setting when Karvus starts");
    });
}

fn stem_models(app: &mut App, ui: &mut Ui) {
    use crate::separate;
    section(ui, "Separate stems");
    card(ui, |ui| {
        note(ui, "Kept where Ultimate Vocal Remover (UVR) keeps its models, so one downloaded in either program is there in both. RoFormer models run in Karvus.");
        let dir = separate::dir();
        row(ui, "Folder", |ui| {
            ui.add(egui::Label::new(RichText::new(dir.display().to_string()).monospace().small()).truncate()).hint(dir.display().to_string());
        });
        if app.prefs.uvr_dir.is_none() && dir == separate::own_dir() {
            note(ui, "No UVR found on this computer, so this is Karvus's own folder. If you have UVR, choose its folder here.");
        }
        let busy = app.daw.transcribe.downloads.any_busy();
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Choose folder…").hint("The folder of UVR, or its models folder (with MDX_Net_Models inside)").clicked() {
                    crate::ui::dialog::FileDialog::new().set_directory(&dir).folder_then(|app, d| app.prefs.uvr_dir = Some(separate::models_folder(&d)));
                }
                if app.prefs.uvr_dir.is_some() && ui.button("Find it again").hint("Forget the folder: use UVR's own if it is installed").clicked() {
                    app.prefs.uvr_dir = None;
                }
            });
        });
        ui.add_space(4.0);
        crate::ui::daw::stems::model_rows(ui, &mut app.daw.transcribe.downloads, None);
    });
}

fn transcription(app: &mut App, ui: &mut Ui) {
    section(ui, "Convert to MIDI");
    card(ui, |ui| {
        let busy = app.daw.transcribe.downloads.any_busy() || app.models_moving.is_some();
        let cur = crate::models::dir();
        note(ui, "MuScriptor models (as in NeuralNote). They're downloaded here once and used by Convert to MIDI.");
        row(ui, "Folder", |ui| {
            ui.add(egui::Label::new(RichText::new(cur.display().to_string()).monospace().small()).truncate()).hint(cur.display().to_string());
        });
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Choose folder…").hint("Keep the models somewhere else (another disk, a shared folder)").clicked() {
                    crate::ui::dialog::FileDialog::new().set_directory(&cur).folder_then(|app, dir| app.models_change = Some(dir));
                }
                if app.prefs.models_dir.is_some() && ui.button("Default folder").hint(crate::models::default_dir().display().to_string()).clicked() {
                    app.models_change = Some(crate::models::default_dir());
                }
                if ui.button("Open folder").clicked() {
                    let _ = std::fs::create_dir_all(&cur);
                    let _ = crate::platform::show_in_file_manager(&cur);
                }
            });
        });
        if busy && app.models_moving.is_none() {
            note(ui, "(the folder can't change while a model downloads)");
        }
        // a new folder picked: move the models there, or just use it
        if let Some(to) = app.models_change.clone() {
            let installed = crate::models::ModelSize::ALL.iter().any(|s| s.installed());
            ui.separator();
            ui.label(format!("Use {} for the models?", to.display()));
            ui.horizontal_wrapped(|ui| {
                if installed && ui.button("Move my models there").clicked() {
                    let (from, to2) = (cur.clone(), to.clone());
                    let slot = std::sync::Arc::new(parking_lot::Mutex::new(None));
                    let out = slot.clone();
                    std::thread::spawn(move || {
                        let r = crate::models::move_models(&from, &to2);
                        *out.lock() = Some(r.map_err(|e| e.to_string()));
                    });
                    app.models_moving = Some((to.clone(), slot));
                    app.models_change = None;
                }
                if ui.button(if installed { "Use it, leave them" } else { "Use it" }).clicked() {
                    app.prefs.models_dir = (to != crate::models::default_dir()).then_some(to.clone());
                    app.models_change = None;
                }
                if ui.button("Cancel").clicked() {
                    app.models_change = None;
                }
            });
        }
        if let Some((to, slot)) = app.models_moving.clone() {
            let done = slot.lock().take();
            match done {
                None => {
                    ui.horizontal_wrapped(|ui| {
                        ui.spinner();
                        ui.label("Moving the models…");
                    });
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                }
                Some(r) => {
                    app.models_moving = None;
                    match r {
                        Ok(n) => {
                            app.prefs.models_dir = (to != crate::models::default_dir()).then_some(to.clone());
                            app.status = format!("Moved {n} model file(s) to {}", to.display());
                        }
                        Err(e) => app.status = format!("Couldn't move the models: {e}"),
                    }
                }
            }
        }
        ui.add_space(4.0);
        crate::ui::daw::transcribe::model_rows(ui, &mut app.daw.transcribe.downloads, None);
        note(ui, crate::models::LICENSE_NOTE);
        ui.add_space(4.0);
        ui.checkbox(&mut app.prefs.transcribe_gpu, "Use the GPU (Vulkan) when there is one").hint("The default in the Convert to MIDI window; the CPU works too, more slowly");
        row(ui, "Helper", |ui| {
            match crate::models::helper() {
                Some(h) => ui.label(RichText::new(h.describe()).monospace().small().color(pal::good())),
                None => ui.label(RichText::new("not built in, karvus-muscriptor not found").small().color(pal::warn())),
            };
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Choose helper…").hint("Use a separate karvus-muscriptor program instead of the built-in one").clicked() {
                crate::ui::dialog::FileDialog::new().file_then(|app, f| app.prefs.helper = Some(f));
            }
            if app.prefs.helper.is_some() && ui.button("Use the built-in one").hint("The helper built into karvus (or a karvus-muscriptor next to it or on the PATH)").clicked() {
                app.prefs.helper = None;
            }
        });
    });
}

fn projects(app: &mut App, ui: &mut Ui) {
    section(ui, "Saving");
    card(ui, |ui| {
        let p = &mut app.prefs;
        row(ui, "Projects folder", |ui| {
            match &p.projects_dir {
                Some(d) => {
                    let d = d.display().to_string();
                    ui.add(egui::Label::new(RichText::new(&d).monospace().small()).truncate()).hint(d);
                }
                None => {
                    ui.label(RichText::new("Not set").color(pal::text_dim())).hint("The system's file dialog decides where it starts");
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Choose folder…").hint("Where the dialog starts when you save a project for the first time").clicked() {
                let mut d = crate::ui::dialog::FileDialog::new().set_title("Folder for new projects");
                if let Some(cur) = p.projects_folder() {
                    d = d.set_directory(cur);
                }
                d.folder_then(|app, d| app.prefs.projects_dir = Some(d));
            }
            if p.projects_dir.is_some() && ui.button("Clear").hint("Let the system's file dialog decide where it starts").clicked() {
                p.projects_dir = None;
            }
        });
        if p.projects_dir.is_some() && p.projects_folder().is_none() {
            note(ui, "This folder isn't there now, so it is skipped until it is back.");
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut p.autosave, "Autosave every").hint("While a project has unsaved changes, keep a copy for crash recovery");
            ui.add_enabled(p.autosave, egui::DragValue::new(&mut p.autosave_secs).range(10..=3600).speed(1.0).suffix(" s"));
        });
        note(ui, format!("Copies go to {}", crate::daw::file::autosave_dir().display()));
        ui.add_space(4.0);
        row(ui, "Archive format", |ui| {
            use crate::archive::Format;
            for f in Format::ALL {
                ui.selectable_value(&mut p.archive, f, f.label()).hint("What Project > Save as archive… makes, and Find sounds when it downloads all sounds compressed");
            }
        });
    });
}

fn plugins(app: &mut App, ui: &mut Ui) {
    use crate::plugins::Format;
    section(ui, "Folders");
    card(ui, |ui| {
        let mut changed = false;
        for (i, fmt) in Format::FILES.into_iter().enumerate() {
            if i > 0 {
                ui.separator();
            }
            let label = fmt.label();
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| if ui.small_button("Add folder…").clicked() {
                    crate::ui::dialog::FileDialog::new().folder_then(move |app, dir| {
                        if let Some(v) = app.prefs.plugin_paths.get_mut(fmt).filter(|v| !v.contains(&dir)) {
                            v.push(dir);
                            use_folders(app);
                        }
                    });
                });
            });
            let mut remove = None;
            for (i, d) in app.prefs.plugin_paths.get(fmt).iter().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("Remove").clicked() {
                        remove = Some(i);
                    }
                    ui.label(RichText::new(d.display().to_string()).monospace().small());
                });
            }
            if let (Some(i), Some(v)) = (remove, app.prefs.plugin_paths.get_mut(fmt)) {
                v.remove(i);
                changed = true;
            }
            let defaults: Vec<String> = crate::plugins::default_search_paths(fmt).iter().map(|p| p.display().to_string()).collect();
            ui.label(RichText::new("Also searched: standard folders").small().color(pal::text_dim())).hint(defaults.join("\n"));
        }
        if ui.button("Rescan plugins").clicked() || changed {
            use_folders(app);
        }
    });
    section(ui, "Safety");
    card(ui, |ui| {
        ui.checkbox(&mut app.prefs.load_any_plugin, "Projects may load any plugin file")
            .hint("Off: a project only loads plugins in the folders above, the standard folders, scanned ones, or ones you loaded yourself. On: it loads whatever file it names.");
        if app.prefs.load_any_plugin {
            ui.label(RichText::new("Only open projects you trust: loading a plugin runs its code, and a project from someone else could name any program.").small().color(pal::warn()));
        }
    });
}

/// Scan the plugin folders as they are set now.
fn use_folders(app: &mut App) {
    // (the scan reads them from the saved settings)
    app.prefs.sanitize();
    let _ = crate::settings::save(&app.prefs);
    crate::ui::plugins::rescan(app, false);
}

/// Device lists of one backend, read once (enumerating can be slow) until "Refresh".
#[derive(Clone, Default)]
struct DevLists {
    host: String,
    outputs: Vec<String>,
    inputs: Vec<String>,
}

/// Audio backend, devices, rate and buffer for the DAW and the sample editor.
fn audio_devices(app: &mut App, ui: &mut Ui) {
    use crate::audio_dev::{BUFFERS, RATES};
    section(ui, "Devices");
    card(ui, |ui| {
        let a = &mut app.prefs.audio;
        let hosts = crate::audio_dev::hosts();
        let id = egui::Id::NULL.with("audio_dev_lists");
        let mut lists: DevLists = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let refresh = ui.button("Refresh devices").hint("Look for devices again (after plugging one in, or starting JACK)").clicked();
        if refresh || lists.host != a.host || (lists.outputs.is_empty() && lists.inputs.is_empty() && lists.host.is_empty()) {
            lists = DevLists { host: a.host.clone(), outputs: crate::audio_dev::outputs(&a.host), inputs: crate::audio_dev::inputs(&a.host) };
            ui.data_mut(|d| d.insert_temp(id, lists.clone()));
        }
        let pick = |ui: &mut Ui, salt: &str, label: &str, v: &mut String, opts: &[String], none: &str| {
            row(ui, label, |ui| {
                let shown = if v.is_empty() { none.to_string() } else { v.clone() };
                egui::ComboBox::from_id_salt(ui.scope_id().with(salt)).width(ui.available_width().min(320.0)).selected_text(shown).show_ui(ui, |ui| {
                    ui.selectable_value(v, String::new(), none);
                    for o in opts {
                        ui.selectable_value(v, o.clone(), o);
                    }
                });
            });
        };
        let host_none = format!("Default ({})", cpal::default_host().id().name());
        let was = a.host.clone();
        pick(ui, "host", "Backend", &mut a.host, &hosts, &host_none);
        if a.host != was {
            // the devices of one backend mean nothing to another
            (a.output, a.input) = Default::default();
        }
        let asio = a.host == crate::audio_dev::ASIO;
        if !hosts.iter().any(|h| h == "JACK") {
            note(ui, "JACK isn't available in this build or system.");
        }
        if asio {
            pick(ui, "out", "Driver", &mut a.output, &lists.outputs, "First that works");
            if lists.outputs.is_empty() {
                note(ui, "No ASIO driver is installed. Your sound card's maker may have one; ASIO4ALL and FlexASIO work with any card.");
            } else {
                note(ui, "Plays through the driver's outputs 1 and 2 and records its inputs 1 and 2.");
            }
            let on = app.daw.engine.host == crate::audio_dev::ASIO;
            if ui.add_enabled(on, egui::Button::new("Driver settings…")).hint("The driver's own window, for its buffer size and inputs (Apply the driver first)").clicked() {
                if let Err(e) = crate::audio_dev::asio_panel() {
                    app.daw.status = Some(format!("Audio: {e:#}"));
                }
            }
        } else {
            pick(ui, "out", "Output", &mut a.output, &lists.outputs, "Default device");
            pick(ui, "in", "Input", &mut a.input, &lists.inputs, "Default device");
        }
        row(ui, "Sample rate", |ui| {
            egui::ComboBox::from_id_salt(ui.scope_id().with("rate")).selected_text(if a.sample_rate == 0 { "Device default".into() } else { format!("{} Hz", a.sample_rate) }).show_ui(ui, |ui| {
                ui.selectable_value(&mut a.sample_rate, 0, "Device default");
                for r in RATES {
                    ui.selectable_value(&mut a.sample_rate, r, format!("{r} Hz"));
                }
            });
        });
        row(ui, "Buffer", |ui| {
            egui::ComboBox::from_id_salt(ui.scope_id().with("buf")).selected_text(if a.buffer == 0 { "Default".into() } else { a.buffer.to_string() }).show_ui(ui, |ui| {
                ui.selectable_value(&mut a.buffer, 0, "Default");
                for b in BUFFERS {
                    ui.selectable_value(&mut a.buffer, b, format!("{b} ({:.1} ms)", b as f64 * 1000.0 / app.daw.sr()));
                }
            });
        });
        let e = &app.daw.engine;
        ui.label(RichText::new(format!("Now: {} · {} · {} Hz{}", if e.host.is_empty() { "no backend" } else { &e.host }, if e.device_name.is_empty() { "no device" } else { &e.device_name }, e.sample_rate(), if e.buffer > 0 { format!(" · buffer {}", e.buffer) } else { String::new() })).small().color(pal::text_dim()));
        if let Some(err) = &e.error {
            ui.label(RichText::new(err).small().color(pal::warn()));
        }
        // (also to try a device again that didn't open)
        let changed = app.prefs.audio != app.daw.audio_applied || app.daw.engine.error.is_some();
        if ui.add_enabled(changed, egui::Button::new("Apply")).hint("Open the chosen devices now (a different sample rate applies when Karvus starts again)").clicked() {
            app.daw.audio_applied = app.prefs.audio.clone();
            crate::settings::set(app.prefs.clone());
            let _ = crate::settings::save(&app.prefs);
            crate::audio_dev::try_again();
            let r = app.reopen_audio();
            app.daw.status = Some(match r {
                Ok(()) => format!("Audio: {} through {}", app.daw.engine.device_name, app.daw.engine.host),
                Err(e) => format!("Audio: {e:#}"),
            });
        }
    });
}

/// MIDI inputs: all of them, or the ones ticked; a light on each while it sends.
fn midi_inputs(app: &mut App, ui: &mut Ui) {
    section(ui, "Inputs");
    card(ui, |ui| {
        let id = egui::Id::NULL.with("midi_ports");
        let mut ports: Option<Vec<String>> = ui.data(|d| d.get_temp(id));
        let refresh = ui.button("Refresh").hint("Look for MIDI devices again (Karvus also checks every few seconds)").clicked();
        if refresh || ports.is_none() {
            if let Some(m) = &mut app.midi {
                m.refresh();
            }
            ports = Some(crate::midi_in::ports());
            ui.data_mut(|d| d.insert_temp(id, ports.clone()));
        }
        let ports = ports.unwrap_or_default();
        let m = &mut app.prefs.midi;
        ui.checkbox(&mut m.all, "All inputs").hint("Use every MIDI input, also ones plugged in later");
        if ports.is_empty() {
            note(ui, "No MIDI inputs found.");
        }
        let open = app.midi.as_ref().map(|x| x.connected()).unwrap_or_default();
        for p in &ports {
            ui.horizontal_wrapped(|ui| {
                let lit = app.midi.as_ref().is_some_and(|x| x.active(p));
                let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, if lit { pal::accent() } else if open.contains(p) { pal::bg_raised() } else { pal::bg() });
                let apart = crate::midi2::is_port(p);
                ui.add_enabled_ui(!m.all || apart, |ui| {
                    let mut on = m.all && !apart || m.inputs.contains(p);
                    if ui.checkbox(&mut on, p).changed() {
                        m.inputs.retain(|x| x != p);
                        if on {
                            m.inputs.push(p.clone());
                        }
                    }
                });
            });
        }
        if ports.iter().any(|p| crate::midi2::is_port(p)) {
            note(ui, "A device with MIDI 2.0 is in the list twice: use one of the two.");
        }
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut m.mpe, "MPE").hint("The keyboard has a channel for each note, with its own bend, pressure and slide (Seaboard, LinnStrument, Osmose…). One that says so itself is heard that way without this");
            ui.add_enabled(m.mpe, egui::DragValue::new(&mut m.mpe_range).range(1.0..=96.0).prefix("bend range ").suffix(" st")).hint("As set in the keyboard (48 as usual)");
        });
        let mut pull = m.pull * 100.0;
        ui.horizontal_wrapped(|ui| {
            if ui.add(egui::Slider::new(&mut pull, 0.0..=100.0).suffix(" %").max_decimals(0)).hint("Notes recorded with bends are written at the pitch they settle on; this moves it to the nearest note of the key, and leaves slides and vibrato").changed() {
                m.pull = pull / 100.0;
            }
            ui.label("pull recorded notes into the key");
        });
        note(ui, "Notes play the selected track, or the armed instrument tracks (R) and record into them. The sustain pedal works on every instrument.");
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    });
}

/// A choice in a `row`, cut short where its text would be wider than the page.
fn choice<T: Copy + PartialEq>(ui: &mut Ui, id: &str, v: &mut T, all: &[T], label: fn(T) -> &'static str) {
    let w = ui.available_width();
    let mut c = egui::ComboBox::from_id_salt(id).selected_text(label(*v)).width(w.min(180.0));
    if w < ts(300.0) {
        c = c.width(w).truncate();
    }
    c.show_ui(ui, |ui| {
        for x in all {
            ui.selectable_value(v, *x, label(*x));
        }
    });
}

fn video(app: &mut App, ui: &mut Ui) {
    section(ui, "Live preview");
    card(ui, |ui| {
        let q = app.prefs.video_preview;
        row(ui, "Preset", |ui| {
            for (name, p) in crate::settings::VideoPreview::PRESETS {
                ui.selectable_value(&mut app.prefs.video_preview, p, name);
            }
        });
        if let Some(n) = crate::ui::daw::video::quality_controls(ui, &q) {
            app.prefs.video_preview = n;
        }
        note(ui, "Only the live preview: renders always decode and draw at the full size.");
    });
    section(ui, "New tracks");
    card(ui, |ui| {
        use crate::video::model::{Fit, FlipMode, NoteEnd, Speed};
        let n = &mut app.prefs.new_track;
        row(ui, "Flip", |ui| choice(ui, "new_flip", &mut n.flip, &FlipMode::ALL, FlipMode::label));
        row(ui, "Chords", |ui| ui.checkbox(&mut n.flip_per_chord, "Flip once per chord").hint("Off: every note of a chord counts"));
        row(ui, "Speed", |ui| choice(ui, "new_speed", &mut n.speed, &Speed::ALL, Speed::label));
        row(ui, "After a note", |ui| choice(ui, "new_end", &mut n.end, &NoteEnd::ALL, NoteEnd::label));
        row(ui, "Fit", |ui| choice(ui, "new_fit", &mut n.fit, &Fit::ALL, Fit::label));
        let n = *n;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Use on this song's tracks").hint("Gives every track of the open song these settings, too (Ctrl+Z takes it back)").clicked() {
                app.daw.push_undo();
                app.daw.project.tracks.iter_mut().for_each(|t| n.apply(&mut t.video));
                app.daw.invalidate_video();
                app.daw.status = Some("Every track shows its picture this way now".into());
            }
            if ui.add_enabled(n != Default::default(), egui::Button::new("Reset")).clicked() {
                app.prefs.new_track = Default::default();
            }
        });
        note(ui, "What the picture of a new track starts with. Each track can be changed in the Video panel, and a clip can flip its own way: right-click it, or see the inspector.");
    });
    section(ui, "Drawing and encoding");
    card(ui, |ui| {
        ui.checkbox(&mut app.prefs.video_gpu, "Draw the video on the GPU").hint("The preview and video renders are composited on the graphics card (much faster with many cells and effects). Off: on the CPU");
        let gpu = if !app.prefs.video_gpu {
            "Drawing on the CPU.".to_string()
        } else if crate::video::gpu_in_use() {
            format!("Drawing on {}.", crate::video::gpu::adapter_name().unwrap_or_default())
        } else {
            "No usable GPU: drawing on the CPU.".to_string()
        };
        note(ui, gpu);
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut app.prefs.video_proxies, "Keep preview copies (proxies)").hint("The preview's small frames of each video are kept in the cache folder, so the next time a project opens its videos show at once. Renders always read the originals");
            let mb = crate::video::media::proxy_bytes() as f64 / 1e6;
            if mb > 0.0 && ui.small_button(format!("Clear ({mb:.0} MB)")).clicked() {
                let _ = std::fs::remove_dir_all(crate::video::media::proxy_dir());
            }
        });
        ui.checkbox(&mut app.prefs.video_hw_encode, "Encode MP4 renders on the graphics card").hint("H.264 / H.265 through NVENC, Quick Sync, AMF or VA-API when ffmpeg can use one here; software otherwise");
    });
}

fn nostr(app: &mut App, ui: &mut Ui) {
    use crate::ui::daw::{profile, share};
    section(ui, "Accounts");
    card(ui, |ui| share::settings_accounts(app, ui));
    section(ui, "Profile");
    card(ui, |ui| profile::section(app, ui));
    section(ui, "Servers and relays");
    card(ui, |ui| share::destinations_body(app, ui));
    section(ui, "Posting renders");
    card(ui, |ui| share::settings_posts(app, ui));
}

fn sharing(app: &mut App, ui: &mut Ui) {
    section(ui, "Multiplayer");
    card(ui, |ui| crate::ui::daw::multiplayer::settings(&mut app.daw, &mut app.prefs, ui));

    section(ui, "Assistants (MCP)");
    card(ui, |ui| {
        ui.checkbox(&mut app.prefs.mcp_live, "Let assistants work on the open project").hint("MCP clients (Claude Code, Claude Desktop…) started with `karvus --mcp` reach this window: they can read and change the project, and each change is one undo step");
        let state = match (&app.mcp, app.prefs.mcp_live) {
            (Some(_), _) => "On: `karvus --mcp` works on this window's project. Only programs run as you can connect.",
            (None, true) => "Starting…",
            (None, false) => "Off: `karvus --mcp` works headless on a project file instead.",
        };
        note(ui, state);
        ui.label(RichText::new("Add Karvus to Claude Code with:  claude mcp add karvus -- karvus --mcp").small().monospace().color(pal::text_dim()));
    });
}

fn note_names(app: &mut App, ui: &mut Ui) {
    section(ui, "Note names");
    card(ui, |ui| {
        let mut i = OctaveConvention::ALL.iter().position(|c| *c == app.convention).unwrap_or(0);
        let labels: Vec<&str> = OctaveConvention::ALL.iter().map(|c| c.label()).collect();
        if combo(ui, "conv", &mut i, &labels) {
            // keep the same target pitch when switching naming
            let midi = app.convention.note_to_midi(app.tune.pitch_class, app.tune.octave);
            app.convention = OctaveConvention::ALL[i];
            app.tune.octave = app.convention.midi_octave(midi);
            app.prefs.note_names = app.convention;
        }
        note(ui, "Tip: FL Studio's sampler root is \"C5\" = middle C (261.63 Hz). In scientific naming that same note is C4.");
    });
}

fn editor(app: &mut App, ui: &mut Ui) {
    section(ui, "Export");
    card(ui, |ui| {
        let mut i = WavFormat::ALL.iter().position(|f| *f == app.export_format).unwrap_or(1);
        let labels: Vec<&str> = WavFormat::ALL.iter().map(|f| f.label()).collect();
        row(ui, "WAV format", |ui| {
            if combo(ui, "fmt", &mut i, &labels) {
                app.export_format = WavFormat::ALL[i];
            }
        });
        ui.checkbox(&mut app.tune.write_root, "Embed root note + loop points (smpl chunk)");
        if let Some(r) = app.meta.root_note {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Current root note: {} ({:+.0}c)", app.convention.midi_to_name(r as i32), app.meta.fine_cents));
                if ui.small_button("clear").clicked() {
                    app.meta.root_note = None;
                }
            });
        }
    });
    section(ui, "Listening");
    card(ui, |ui| {
        match &app.player {
            Some(p) => ui.label(format!("Output: {} at {} Hz", p.device_name, p.device_rate)),
            None => ui.label(RichText::new(app.player_error.clone().unwrap_or_default()).color(pal::warn())),
        };
        if let Some(p) = &app.player {
            let mut s = p.state.lock();
            let mut i = crate::dsp::resample::Interp::ALL.iter().position(|x| *x == s.interp).unwrap_or(2);
            let labels: Vec<&str> = crate::dsp::resample::Interp::ALL.iter().map(|a| a.label()).collect();
            row(ui, "Audition interpolation", |ui| {
                if combo(ui, "pinterp", &mut i, &labels) {
                    s.interp = crate::dsp::resample::Interp::ALL[i];
                }
            });
        }
        if ui.button("Reconnect audio device").clicked() {
            if let Err(e) = app.reopen_audio() {
                app.daw.status = Some(format!("Audio: {e:#}"));
            }
        }
    });
}

fn computer_keys(app: &mut App, ui: &mut Ui) {
    section(ui, "Computer keyboard");
    card(ui, |ui| {
        if ui.checkbox(&mut app.keyboard_enabled, "Computer keyboard plays notes (Z–M, Q–I rows)").changed() {
            app.prefs.computer_keyboard = app.keyboard_enabled;
        }
        note(ui, "Keys transpose the sample relative to its root note (stored root, else detected pitch), so you hear it the way a sampler would play it.");
    });
}

fn editor_mouse(ui: &mut Ui) {
    section(ui, "In the sample editor");
    card(ui, |ui| {
        for (k, d) in [
            ("Space", "Play / stop (selection if any)"),
            ("Click / drag", "Set cursor / select"),
            ("Shift+click", "Extend selection"),
            ("Double-click", "Select all"),
            ("Wheel, pinch", "Zoom   ·   Shift+wheel: scroll   ·   Right-drag: pan"),
            ("Ctrl+Z / Ctrl+Shift+Z", "Undo / redo"),
            ("Ctrl+X C V", "Cut / copy / paste"),
            ("Del", "Delete selection"),
            ("Ctrl+T", "Crop to selection"),
            ("Ctrl+O / Ctrl+S", "Open / save"),
            ("Esc", "Clear selection, stop"),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.add_sized([150.0, 16.0], egui::Label::new(RichText::new(k).monospace().color(pal::accent())));
                ui.label(d);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    /// Every page can be reached by a click, down the side and across the top.
    #[test]
    fn every_tab_is_offered() {
        for (wide, w) in [(true, 160.0), (false, 340.0)] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(w, 420.0));
            let mut now = Tab::General;
            let mut t = 0.0;
            let mut frame = |now: &mut Tab, events: Vec<Event>| {
                t += 0.1;
                let input = RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() };
                let out = ctx.run_ui(input, |ui| tabs(now, ui, wide));
                out.shapes.iter().filter_map(|c| if let egui::Shape::Text(x) = &c.shape { Some((x.galley.text().to_string(), x.pos + x.galley.size() * 0.5)) } else { None }).collect::<Vec<_>>()
            };
            for tab in Tab::ALL {
                frame(&mut now, vec![]);
                let texts = frame(&mut now, vec![]);
                let pos = texts.iter().find(|x| x.0 == tab.name()).unwrap_or_else(|| panic!("{tab:?}")).1;
                assert!(screen.contains(pos), "{tab:?} at {pos:?}");
                for pressed in [true, false] {
                    frame(&mut now, vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
                }
                assert_eq!(now, tab);
            }
        }
    }

    /// Rows of choices wrap on a phone: one that didn't would widen the window past the screen.
    #[test]
    fn rows_fit_a_phone() {
        use crate::video::model::NoteEnd;
        for w in [280.0, 340.0, 700.0] {
            let ctx = egui::Context::default();
            for _ in 0..3 {
                let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, 800.0))), ..Default::default() };
                let _ = ctx.run_ui(input, |ui| {
                    let room = ui.available_width();
                    let mut fits = |what: &str, add: &mut dyn FnMut(&mut Ui)| {
                        let used = ui.scope(|ui| card(ui, |ui| add(ui))).response.rect.width();
                        assert!(used <= room + 1.0, "{what}: {used} in {room}");
                    };
                    fits("preview", &mut |ui| {
                        crate::ui::daw::video::quality_controls(ui, &Default::default());
                    });
                    for mut e in NoteEnd::ALL {
                        fits("choice", &mut |ui| {
                            row(ui, "After a note", |ui| choice(ui, "end", &mut e, &NoteEnd::ALL, NoteEnd::label));
                        });
                    }
                    fits("mouse", &mut |ui| editor_mouse(ui));
                });
            }
        }
    }
}
