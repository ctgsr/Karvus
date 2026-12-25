use crate::ui::HintExt as _;
use super::theme::*;
use super::widgets::{card, combo, section};
use crate::app::App;
use crate::audio::WavFormat;
use crate::dsp::notes::OctaveConvention;
use egui::{RichText, Ui};

/// The Settings window (top bar "Settings", Ctrl+,): the same panel as the sample editor's
/// Settings tab.
pub fn window(app: &mut App, ui: &mut Ui) {
    let mut open = app.settings_open;
    if !open {
        return;
    }
    egui::Window::new("Settings")
        .id(egui::Id::NULL.with("karvus_settings"))
        .constrain_to(crate::ui::window_bounds(ui.ctx(), egui::Id::NULL.with("karvus_settings")))
        .open(&mut open)
        .default_size([520.0, 640.0])
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ui.ctx().content_rect().center())
        .show(ui.ctx(), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| panel(app, ui));
        });
    if !open {
        crate::ui::daw::share::settings_closed(app);
    }
    app.settings_open = open;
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
    section(ui, "Appearance");
    card(ui, |ui| {
        super::themes::picker(&mut app.themes, &mut app.prefs, ui);
        let p = &mut app.prefs;
        ui.horizontal(|ui| {
            ui.label("Interface size");
            ui.add(egui::Slider::new(&mut p.ui_scale, 0.6..=2.0).step_by(0.05).custom_formatter(|v, _| format!("{:.0} %", v * 100.0))).hint("Scales the whole window (applied when you let go)");
            if (p.ui_scale - 1.0).abs() > 1e-3 && ui.small_button("100 %").clicked() {
                p.ui_scale = 1.0;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Open the window");
            for (m, name) in crate::settings::WindowMode::ALL {
                if ui.selectable_value(&mut p.window, m, name).changed() {
                    p.window_chosen = true;
                }
            }
        })
        .response
        .hint("How Karvus opens next time. Shift+F11 switches fullscreen at any time.");
    });
}

fn stem_models(app: &mut App, ui: &mut Ui) {
    use crate::separate;
    section(ui, "Separate stems (models of Ultimate Vocal Remover)");
    card(ui, |ui| {
        ui.label(RichText::new("Kept where Ultimate Vocal Remover (UVR) keeps its models, so one downloaded in either program is there in both. RoFormer models run in Karvus.").small().color(pal::text_dim()));
        let dir = separate::dir();
        ui.horizontal(|ui| {
            ui.label("Folder");
            ui.label(RichText::new(dir.display().to_string()).monospace().small());
        });
        if app.prefs.uvr_dir.is_none() && dir == separate::own_dir() {
            ui.label(RichText::new("No UVR found on this computer, so this is Karvus's own folder. If you have UVR, choose its folder here.").small().color(pal::text_dim()));
        }
        let busy = app.daw.transcribe.downloads.any_busy();
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Choose folder…").hint("The folder of UVR, or its models folder (with MDX_Net_Models inside)").clicked() {
                    if let Some(d) = rfd::FileDialog::new().set_directory(&dir).pick_folder() {
                        app.prefs.uvr_dir = Some(separate::models_folder(&d));
                    }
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
    section(ui, "Convert to MIDI (transcription models)");
    card(ui, |ui| {
        let busy = app.daw.transcribe.downloads.any_busy() || app.models_moving.is_some();
        let cur = crate::models::dir();
        ui.label(RichText::new("MuScriptor models (as in NeuralNote). They're downloaded here once and used by Convert to MIDI.").small().color(pal::text_dim()));
        ui.horizontal(|ui| {
            ui.label("Folder");
            ui.label(RichText::new(cur.display().to_string()).monospace().small());
        });
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Choose folder…").hint("Keep the models somewhere else (another disk, a shared folder)").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().set_directory(&cur).pick_folder() {
                        app.models_change = Some(dir);
                    }
                }
                if app.prefs.models_dir.is_some() && ui.button("Default folder").hint(crate::models::default_dir().display().to_string()).clicked() {
                    app.models_change = Some(crate::models::default_dir());
                }
                if ui.button("Open folder").clicked() {
                    let _ = std::fs::create_dir_all(&cur);
                    let _ = std::process::Command::new("xdg-open").arg(&cur).spawn();
                }
            });
        });
        if busy && app.models_moving.is_none() {
            ui.label(RichText::new("(the folder can't change while a model downloads)").small().color(pal::text_dim()));
        }
        // a new folder picked: move the models there, or just use it
        if let Some(to) = app.models_change.clone() {
            let installed = crate::models::ModelSize::ALL.iter().any(|s| s.installed());
            ui.separator();
            ui.label(format!("Use {} for the models?", to.display()));
            ui.horizontal(|ui| {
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
                    ui.horizontal(|ui| {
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
        ui.label(RichText::new(crate::models::LICENSE_NOTE).small().color(pal::text_dim()));
        ui.add_space(4.0);
        ui.checkbox(&mut app.prefs.transcribe_gpu, "Use the GPU (Vulkan) when there is one").hint("The default in the Convert to MIDI window; the CPU works too, more slowly");
        ui.horizontal(|ui| {
            ui.label("Helper");
            match crate::models::helper() {
                Some(h) => ui.label(RichText::new(h.describe()).monospace().small().color(pal::good())),
                None => ui.label(RichText::new("not built in, karvus-muscriptor not found").small().color(pal::warn())),
            };
        });
        ui.horizontal(|ui| {
            if ui.button("Choose helper…").hint("Use a separate karvus-muscriptor program instead of the built-in one").clicked() {
                if let Some(f) = rfd::FileDialog::new().pick_file() {
                    app.prefs.helper = Some(f);
                }
            }
            if app.prefs.helper.is_some() && ui.button("Use the built-in one").hint("The helper built into karvus (or a karvus-muscriptor next to it or on the PATH)").clicked() {
                app.prefs.helper = None;
            }
        });
    });
}

fn projects(app: &mut App, ui: &mut Ui) {
    section(ui, "Projects");
    card(ui, |ui| {
        let p = &mut app.prefs;
        ui.horizontal(|ui| {
            ui.checkbox(&mut p.autosave, "Autosave every").hint("While a project has unsaved changes, keep a copy for crash recovery");
            ui.add_enabled(p.autosave, egui::DragValue::new(&mut p.autosave_secs).range(10..=3600).speed(1.0).suffix(" s"));
        });
        ui.label(RichText::new(format!("Copies go to {}", crate::daw::file::autosave_dir().display())).small().color(pal::text_dim()));
        ui.checkbox(&mut p.follow, "Follow the playhead (at start)").hint("The Follow button's setting when Karvus starts");
    });
}

fn plugins(app: &mut App, ui: &mut Ui) {
    use crate::plugins::Format;
    section(ui, "Plugins");
    card(ui, |ui| {
        let mut changed = false;
        for fmt in Format::FILES {
            let label = fmt.label();
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{label} folders")).strong());
                if ui.small_button("Add folder…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        if let Some(v) = app.prefs.plugin_paths.get_mut(fmt) {
                            if !v.contains(&dir) {
                                v.push(dir);
                                changed = true;
                            }
                        }
                    }
                }
            });
            let mut remove = None;
            for (i, d) in app.prefs.plugin_paths.get(fmt).iter().enumerate() {
                ui.horizontal(|ui| {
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
            // the scan reads the folders from the saved settings
            app.prefs.sanitize();
            let _ = crate::settings::save(&app.prefs);
            crate::ui::plugins::rescan(app, false);
        }
        ui.separator();
        ui.checkbox(&mut app.prefs.load_any_plugin, "Projects may load any plugin file")
            .hint("Off: a project only loads plugins in the folders above, the standard folders, scanned ones, or ones you loaded yourself. On: it loads whatever file it names.");
        if app.prefs.load_any_plugin {
            ui.label(RichText::new("Only open projects you trust: loading a plugin runs its code, and a project from someone else could name any program.").small().color(pal::warn()));
        }
    });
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
    section(ui, "Audio devices");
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
            ui.horizontal(|ui| {
                ui.label(label);
                let shown = if v.is_empty() { none.to_string() } else { v.clone() };
                egui::ComboBox::from_id_salt(ui.scope_id().with(salt)).width(280.0).selected_text(shown).show_ui(ui, |ui| {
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
            ui.label(RichText::new("JACK isn't available in this build or system.").small().color(pal::text_dim()));
        }
        if asio {
            pick(ui, "out", "Driver", &mut a.output, &lists.outputs, "First that works");
            if lists.outputs.is_empty() {
                ui.label(RichText::new("No ASIO driver is installed. Your sound card's maker may have one; ASIO4ALL and FlexASIO work with any card.").small().color(pal::text_dim()));
            } else {
                ui.label(RichText::new("Plays through the driver's outputs 1 and 2 and records its inputs 1 and 2.").small().color(pal::text_dim()));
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
        ui.horizontal(|ui| {
            ui.label("Sample rate");
            egui::ComboBox::from_id_salt(ui.scope_id().with("rate")).selected_text(if a.sample_rate == 0 { "Device default".into() } else { format!("{} Hz", a.sample_rate) }).show_ui(ui, |ui| {
                ui.selectable_value(&mut a.sample_rate, 0, "Device default");
                for r in RATES {
                    ui.selectable_value(&mut a.sample_rate, r, format!("{r} Hz"));
                }
            });
            ui.label("Buffer");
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
    section(ui, "MIDI inputs");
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
            ui.label(RichText::new("No MIDI inputs found.").small().color(pal::text_dim()));
        }
        let open = app.midi.as_ref().map(|x| x.connected()).unwrap_or_default();
        for p in &ports {
            ui.horizontal(|ui| {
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
            ui.label(RichText::new("A device with MIDI 2.0 is in the list twice: use one of the two.").small().color(pal::text_dim()));
        }
        ui.horizontal(|ui| {
            ui.checkbox(&mut m.mpe, "MPE").hint("The keyboard has a channel for each note, with its own bend, pressure and slide (Seaboard, LinnStrument, Osmose…). One that says so itself is heard that way without this");
            ui.add_enabled(m.mpe, egui::DragValue::new(&mut m.mpe_range).range(1.0..=96.0).prefix("bend range ").suffix(" st")).hint("As set in the keyboard (48 as usual)");
        });
        let mut pull = m.pull * 100.0;
        if ui.add(egui::Slider::new(&mut pull, 0.0..=100.0).suffix(" %").max_decimals(0).text("pull recorded notes into the key")).hint("Notes recorded with bends are written at the pitch they settle on; this moves it to the nearest note of the key, and leaves slides and vibrato").changed() {
            m.pull = pull / 100.0;
        }
        ui.label(RichText::new("Notes play the selected track, or the armed instrument tracks (R) and record into them. The sustain pedal works on every instrument.").small().color(pal::text_dim()));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    });
}

pub fn panel(app: &mut App, ui: &mut Ui) {
    audio_devices(app, ui);
    midi_inputs(app, ui);
    appearance(app, ui);
    stem_models(app, ui);
    transcription(app, ui);
    projects(app, ui);
    plugins(app, ui);

    section(ui, "Video preview");
    card(ui, |ui| {
        let q = app.prefs.video_preview;
        ui.horizontal(|ui| {
            ui.label("Preset");
            for (name, p) in crate::settings::VideoPreview::PRESETS {
                ui.selectable_value(&mut app.prefs.video_preview, p, name);
            }
        });
        if let Some(n) = crate::ui::daw::video::quality_controls(ui, &q) {
            app.prefs.video_preview = n;
        }
        ui.label(RichText::new("Only the live preview: renders always decode and draw at the full size.").small().color(pal::text_dim()));
        ui.checkbox(&mut app.prefs.video_gpu, "Draw the video on the GPU").hint("The preview and video renders are composited on the graphics card (much faster with many cells and effects). Off: on the CPU");
        let gpu = if !app.prefs.video_gpu {
            "Drawing on the CPU.".to_string()
        } else if crate::video::gpu_in_use() {
            format!("Drawing on {}.", crate::video::gpu::adapter_name().unwrap_or_default())
        } else {
            "No usable GPU: drawing on the CPU.".to_string()
        };
        ui.label(RichText::new(gpu).small().color(pal::text_dim()));
        ui.horizontal(|ui| {
            ui.checkbox(&mut app.prefs.video_proxies, "Keep preview copies (proxies)").hint("The preview's small frames of each video are kept in the cache folder, so the next time a project opens its videos show at once. Renders always read the originals");
            let mb = crate::video::media::proxy_bytes() as f64 / 1e6;
            if mb > 0.0 && ui.small_button(format!("Clear ({mb:.0} MB)")).clicked() {
                let _ = std::fs::remove_dir_all(crate::video::media::proxy_dir());
            }
        });
        ui.checkbox(&mut app.prefs.video_hw_encode, "Encode MP4 renders on the graphics card").hint("H.264 / H.265 through NVENC, Quick Sync, AMF or VA-API when ffmpeg can use one here; software otherwise");
    });

    section(ui, "Nostr sharing");
    card(ui, |ui| crate::ui::daw::share::settings_section(app, ui));

    section(ui, "Assistants (MCP)");
    card(ui, |ui| {
        ui.checkbox(&mut app.prefs.mcp_live, "Let assistants work on the open project").hint("MCP clients (Claude Code, Claude Desktop…) started with `karvus --mcp` reach this window: they can read and change the project, and each change is one undo step");
        let state = match (&app.mcp, app.prefs.mcp_live) {
            (Some(_), _) => "On: `karvus --mcp` works on this window's project. Only programs run as you can connect.",
            (None, true) => "Starting…",
            (None, false) => "Off: `karvus --mcp` works headless on a project file instead.",
        };
        ui.label(RichText::new(state).small().color(pal::text_dim()));
        ui.label(RichText::new("Add Karvus to Claude Code with:  claude mcp add karvus -- karvus --mcp").small().monospace().color(pal::text_dim()));
    });

    section(ui, "Note naming");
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
        ui.label(RichText::new("Tip: FL Studio's sampler root is \"C5\" = middle C (261.63 Hz). In scientific naming that same note is C4.").small().color(pal::text_dim()));
    });
    section(ui, "Sample editor: export");
    card(ui, |ui| {
        let mut i = WavFormat::ALL.iter().position(|f| *f == app.export_format).unwrap_or(1);
        let labels: Vec<&str> = WavFormat::ALL.iter().map(|f| f.label()).collect();
        ui.horizontal(|ui| {
            ui.label("WAV format");
            if combo(ui, "fmt", &mut i, &labels) {
                app.export_format = WavFormat::ALL[i];
            }
        });
        ui.checkbox(&mut app.tune.write_root, "Embed root note + loop points (smpl chunk)");
        if let Some(r) = app.meta.root_note {
            ui.horizontal(|ui| {
                ui.label(format!("Current root note: {} ({:+.0}c)", app.convention.midi_to_name(r as i32), app.meta.fine_cents));
                if ui.small_button("clear").clicked() {
                    app.meta.root_note = None;
                }
            });
        }
    });
    section(ui, "Audio");
    card(ui, |ui| {
        match &app.player {
            Some(p) => ui.label(format!("Output: {} at {} Hz", p.device_name, p.device_rate)),
            None => ui.label(RichText::new(app.player_error.clone().unwrap_or_default()).color(pal::warn())),
        };
        if let Some(p) = &app.player {
            let mut s = p.state.lock();
            let mut i = crate::dsp::resample::Interp::ALL.iter().position(|x| *x == s.interp).unwrap_or(2);
            let labels: Vec<&str> = crate::dsp::resample::Interp::ALL.iter().map(|a| a.label()).collect();
            ui.horizontal(|ui| {
                ui.label("Audition interpolation");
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
    section(ui, "Keyboard");
    card(ui, |ui| {
        if ui.checkbox(&mut app.keyboard_enabled, "Computer keyboard plays notes (Z–M, Q–I rows)").changed() {
            app.prefs.computer_keyboard = app.keyboard_enabled;
        }
        ui.label(RichText::new("Keys transpose the sample relative to its root note (stored root, else detected pitch), so you hear it the way a sampler would play it.").small().color(pal::text_dim()));
    });
    section(ui, "Sample editor: shortcuts");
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
            ui.horizontal(|ui| {
                ui.add_sized([150.0, 16.0], egui::Label::new(RichText::new(k).monospace().color(pal::accent())));
                ui.label(d);
            });
        }
    });
    section(ui, "Keyboard shortcuts");
    card(ui, |ui| {
        egui::CollapsingHeader::new(format!("{} commands", crate::ui::shortcuts::Cmd::ALL.len())).id_salt("set_shortcuts").show(ui, |ui| crate::ui::shortcuts::editor(ui, &mut app.prefs));
    });
    commit(app, ui);
}
