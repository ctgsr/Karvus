//! Application state and top-level layout.

use crate::audio::{save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::chain::{self, Slot, SlotKind};
use crate::dsp::effects::EffectType;
use crate::dsp::notes::{OctaveConvention, Scale};
use crate::dsp::pitch::PitchParams;
use crate::dsp::stretch::StretchParams;
use crate::dsp::tune::{TuneAnalysis, TuneSettings};
use crate::playback::Player;
use crate::plugins::{self, PluginRef};
use crate::ui;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use crate::video::timemap::TimeMap;

/// Something that throws the current project away: asks to save first when it changed.
#[derive(Clone, Debug, PartialEq)]
pub enum Pending {
    Quit,
    New,
    Open(PathBuf),
    OpenDialog,
    /// Join a session (`ui::daw::multiplayer`).
    Join,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Daw,
    /// The film timeline (`video::film`).
    Video,
    Editor,
}

/// How an edit that replaces a range changes the picture of that range.
#[derive(Clone)]
enum MapHint {
    /// The new audio is the old one played backwards.
    Reverse,
    /// The new audio comes from somewhere else (paste).
    Map(TimeMap),
}

/// Where the sample editor's buffer came from in the DAW (to send it back).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditorLink {
    Clip(u64),
    /// (track, rack slot)
    Sampler(u64, u64),
    /// A sample of the project bin: goes to every place that plays it.
    Sample(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Tune,
    StretchPitch,
    Effects,
    Plugins,
    Drums,
    Sandbox,
    Improve,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JobTarget {
    /// Play the result without changing the sample.
    Preview,
    /// Replace the selection (or everything) with the result.
    Apply,
}

pub struct JobResult {
    pub target: JobTarget,
    pub label: String,
    pub range: Option<(usize, usize)>,
    pub buf: AudioBuf,
    pub root: Option<(u8, f32)>,
}

pub struct Job {
    pub label: String,
    pub rx: Receiver<Result<JobResult, String>>,
    /// The result is the input played backwards (for the video map).
    reverse: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Note,
    Scale,
    Hz,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StretchMode {
    Factor,
    Seconds,
    Beats,
}

/// UI-side settings for the Tune tab.
pub struct TuneUi {
    pub settings: TuneSettings,
    pub kind: TargetKind,
    pub pitch_class: usize,
    pub octave: i32,
    pub scale: Scale,
    pub scale_root: usize,
    pub custom_hz: f64,
    pub manual_source: bool,
    pub manual_hz: f64,
    pub analysis: Option<TuneAnalysis>,
    /// The analysis was computed on this (range, buffer generation).
    pub analysis_key: Option<(Option<(usize, usize)>, u64)>,
    pub show_contour: bool,
    pub write_root: bool,
    pub ref_tone: bool,
    pub export: ui::tune_export::ExportUi,
    pub clean: ui::tune_clean::CleanUi,
}

pub struct StretchUi {
    pub mode: StretchMode,
    pub factor: f64,
    pub seconds: f64,
    pub bpm: f64,
    pub beats: f64,
    pub params: StretchParams,
    pub semis: f64,
    pub cents: f64,
    pub pitch: PitchParams,
}

pub struct DrumUi {
    pub sensitivity: f32,
    pub min_gap_ms: f32,
    pub onsets: Vec<usize>,
    pub onsets_gen: u64,
    pub kit: ui::kit::Kit,
    pub ui: ui::kit_ui::KitUi,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Instruments,
    Effects,
}

pub struct PluginBrowser {
    pub db: crate::plugins::db::PluginDb,
    pub filter: String,
    pub extra_dir: String,
    pub inst_kind: KindFilter,
    pub fx_kind: KindFilter,
    /// Only effects of this kind ("Voice", "Space"…).
    pub fx_group: Option<&'static str>,
    pub favorites_only: bool,
    pub highlight: usize,
    /// Formats left out of the list.
    pub hidden: std::collections::HashSet<crate::plugins::Format>,
}

pub struct App {
    pub mode: Mode,
    pub daw: crate::daw::DawState,
    pub editor_link: Option<EditorLink>,
    pub buf: Arc<AudioBuf>,
    pub generation: u64,
    pub meta: SampleMeta,
    pub path: Option<PathBuf>,
    pub dirty: bool,
    /// Waiting for Save / Don't save / Cancel before doing this.
    pub confirm: Option<Pending>,
    /// Autosaves left by a crash, offered at start.
    pub recover: Vec<crate::daw::file::AutosaveInfo>,
    /// A project waiting to be opened: some of its files are missing.
    pub relink: Option<crate::daw::relink::Relink>,
    /// Assistants working on the open project (MCP), when allowed in Settings.
    pub mcp: Option<crate::mcp::LiveServer>,
    /// Whether the project had changes when the question opened (computed once).
    pub confirm_project: Option<bool>,
    /// The window may close (nothing to save, or the user chose).
    pub allow_close: bool,
    /// The last frame had input (see `DawState::video_snap`).
    input_last_frame: bool,
    /// Close the window on the next frame (after "Don't save" or a save).
    pub quit_requested: bool,
    /// (with the video it came from: undo can go back to the sample before this one)
    pub undo: Vec<(Arc<AudioBuf>, SampleMeta, String, TimeMap, Option<PathBuf>)>,
    pub redo: Vec<(Arc<AudioBuf>, SampleMeta, String, TimeMap, Option<PathBuf>)>,
    pub clipboard: Option<AudioBuf>,
    /// The video the editor's sample came from, and where each part of the edited sample
    /// is in it (cuts, reverses and stretches follow the audio).
    pub video_src: Option<PathBuf>,
    pub video_map: TimeMap,
    pub clipboard_map: Option<TimeMap>,
    /// Send to / back to the DAW with the (cut) video, or the audio only.
    pub send_video: bool,
    /// How the next `replace_range` changes the picture.
    edit_hint: Option<MapHint>,
    /// The running effect job reverses the audio (an odd number of Reverse effects).
    job_reverse: bool,

    // view
    pub view_start: f64,
    pub spp: f64,
    pub selection: Option<(usize, usize)>,
    pub cursor: usize,
    pub drag_anchor: Option<usize>,
    pub peak_cache: ui::waveform::PeakCache,

    pub player: Option<Player>,
    pub player_error: Option<String>,
    pub loop_play: bool,
    pub follow_playhead: bool,
    pub preview: Option<Arc<AudioBuf>>,
    pub preview_label: String,
    pub preview_playing: bool,
    pub zoom_to_fit_next: bool,

    pub tab: Tab,
    pub tune: TuneUi,
    pub stretch: StretchUi,
    pub chain: Vec<Slot>,
    pub next_slot_id: u64,
    pub drums: DrumUi,
    /// The Sandbox tab's stack.
    pub sandbox: crate::sandbox::Sandbox,
    /// The Improve tab.
    pub improve: crate::improve::studio::Studio,
    pub browser: PluginBrowser,

    pub convention: OctaveConvention,
    pub export_format: WavFormat,
    pub keyboard_octave: i32,
    pub keyboard_enabled: bool,
    pub held_keys: Vec<i32>,
    pub status: String,
    pub debug: ui::debug::DebugUi,
    pub job: Option<Job>,
    /// The settings as edited in the Settings window (saved when they change).
    pub prefs: crate::settings::Settings,
    /// MIDI inputs (None until the app starts).
    pub midi: Option<crate::midi_in::MidiIn>,
    pub settings_open: bool,
    pub settings_tab: ui::settings::Tab,
    /// Tutorials: the one that shows, and what may start one.
    pub guide: ui::tutorial::Guide,
    /// The About window (click KARVUS in the top-left corner).
    pub about_open: bool,
    pub crab: ui::crab::CrabUi,
    /// The Theme window.
    pub themes: ui::themes::ThemesUi,
    /// A models folder picked in Settings, waiting for "move / use".
    pub models_change: Option<PathBuf>,
    /// Models being moved to a folder: the result when done.
    #[allow(clippy::type_complexity)]
    pub models_moving: Option<(PathBuf, Arc<parking_lot::Mutex<Option<Result<usize, String>>>>)>,
    /// The Find sounds window.
    pub finder: ui::finder::FinderUi,
    pub picker: ui::picker::Picker,
    /// Which files of the bin have nothing to hear in them.
    pub bin_silence: ui::daw::bin::Silence,
    /// The Import raw / ROM window.
    pub raw: ui::rawimport::RawUi,
    /// The project bin's Import… dialog while it is open.
    pub bin_import: Option<ui::dialog::Pending<Option<Vec<PathBuf>>>>,
}

impl App {
    /// Apply the current settings to the running app.
    fn apply_debug(&mut self) {
        let s = crate::settings::get().debug;
        crate::log::set_detailed(s.detailed);
        if let Err(e) = crate::log::to_file(s.log_file) {
            self.status = format!("Couldn't write the log to a file: {e}");
        }
    }

    pub fn apply_settings(&mut self, ctx: &egui::Context) {
        let s = crate::settings::get();
        self.apply_debug();
        ui::shortcuts::reload();
        ui::theme::set(ctx, &s.theme());
        if (ctx.zoom_factor() - s.ui_scale).abs() > 1e-4 {
            ctx.set_zoom_factor(s.ui_scale);
        }
        self.convention = s.note_names;
        self.keyboard_enabled = s.computer_keyboard;
        if let Some(m) = &mut self.midi {
            m.apply(&s.midi);
        }
        self.daw.video_cache.set_preview(s.video_preview.height, s.video_preview.fps);
        if let Some(c) = &mut self.daw.collab {
            c.settings(&s, crate::nostr::profile::face(&s.nostr.current).unwrap_or_default());
        }
    }

    /// Open the audio devices again with the current Settings, for the DAW and the editor.
    pub fn reopen_audio(&mut self) -> anyhow::Result<()> {
        // both must let go first: an ASIO driver is only unloaded when nothing uses it
        self.player = None;
        let r = self.daw.engine.reopen();
        match Player::new() {
            Ok(p) => (self.player, self.player_error) = (Some(p), None),
            Err(e) => self.player_error = Some(format!("Audio output unavailable: {e}")),
        }
        r
    }

    pub fn new(cc: &eframe::CreationContext<'_>, file: Option<PathBuf>) -> Self {
        let prefs = crate::settings::load();
        ui::theme::set(&cc.egui_ctx, &prefs.theme());
        cc.egui_ctx.set_zoom_factor(prefs.ui_scale);
        let (player, player_error) = match Player::new() {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(format!("Audio output unavailable: {e}"))),
        };
        let mut app = App {
            mode: if file.is_some() { Mode::Editor } else { Mode::Daw },
            daw: crate::daw::DawState::new(),
            editor_link: None,
            buf: Arc::new(AudioBuf::new(1, 0, 44100)),
            generation: 0,
            meta: SampleMeta::default(),
            path: None,
            dirty: false,
            confirm: None,
            recover: Vec::new(),
            relink: None,
            mcp: None,
            confirm_project: None,
            allow_close: false,
            input_last_frame: true,
            quit_requested: false,
            undo: Vec::new(),
            redo: Vec::new(),
            clipboard: None,
            video_src: None,
            video_map: TimeMap::default(),
            clipboard_map: None,
            send_video: true,
            edit_hint: None,
            job_reverse: false,
            view_start: 0.0,
            spp: 100.0,
            selection: None,
            cursor: 0,
            drag_anchor: None,
            peak_cache: Default::default(),
            player,
            player_error,
            loop_play: false,
            follow_playhead: true,
            preview: None,
            preview_label: String::new(),
            preview_playing: false,
            zoom_to_fit_next: true,
            tab: Tab::Tune,
            tune: TuneUi {
                settings: TuneSettings::default(),
                kind: TargetKind::Note,
                pitch_class: 0,
                octave: 5,
                scale: Scale::Major,
                scale_root: 0,
                custom_hz: 440.0,
                manual_source: false,
                manual_hz: 261.63,
                analysis: None,
                analysis_key: None,
                show_contour: true,
                write_root: true,
                ref_tone: false,
                export: Default::default(),
                clean: Default::default(),
            },
            stretch: StretchUi {
                mode: StretchMode::Factor,
                factor: 2.0,
                seconds: 1.0,
                bpm: 140.0,
                beats: 1.0,
                params: StretchParams::default(),
                semis: 0.0,
                cents: 0.0,
                pitch: PitchParams::default(),
            },
            chain: Vec::new(),
            next_slot_id: 1,
            sandbox: Default::default(),
            improve: Default::default(),
            drums: DrumUi { sensitivity: 0.5, min_gap_ms: 60.0, onsets: Vec::new(), onsets_gen: u64::MAX, kit: Default::default(), ui: Default::default() },
            browser: PluginBrowser {
                db: {
                    let mut db = crate::plugins::db::PluginDb::new();
                    db.rescan(Vec::new(), false);
                    db
                },
                filter: String::new(),
                extra_dir: String::new(),
                inst_kind: KindFilter::Instruments,
                fx_kind: KindFilter::Effects,
                fx_group: None,
                favorites_only: false,
                highlight: 0,
                hidden: crate::settings::get().hidden_formats.into_iter().collect(),
            },
            convention: OctaveConvention::FlStudio,
            export_format: WavFormat::Pcm24,
            keyboard_octave: 0,
            keyboard_enabled: true,
            held_keys: Vec::new(),
            debug: Default::default(),
            status: "Open a sample (Ctrl+O) or drop a file onto the window.".into(),
            job: None,
            prefs: prefs.clone(),
            midi: None,
            settings_open: false,
            settings_tab: Default::default(),
            guide: ui::tutorial::Guide::new(),
            about_open: false,
            crab: Default::default(),
            themes: Default::default(),
            models_change: None,
            models_moving: None,
            finder: Default::default(),
            picker: Default::default(),
            bin_silence: Default::default(),
            raw: Default::default(),
            bin_import: None,
        };
        app.convention = prefs.note_names;
        app.keyboard_enabled = prefs.computer_keyboard;
        app.daw.follow = prefs.follow;
        app.daw.video_cache.set_preview(prefs.video_preview.height, prefs.video_preview.fps);
        app.daw.film_ui.row_h = prefs.film_row;
        // GUI checks: KARVUS_WINDOWS with "Settings" opens the Settings window
        app.settings_open = std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("settings")).unwrap_or(false);
        // ... KARVUS_SETTINGS_TAB=NAME: on that page
        if let Some(t) = std::env::var("KARVUS_SETTINGS_TAB").ok().and_then(|n| ui::settings::Tab::ALL.into_iter().find(|t| t.name().eq_ignore_ascii_case(&n))) {
            app.settings_tab = t;
        }
        app.apply_debug();
        // ... with "About", the About window
        app.about_open = std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("about")).unwrap_or(false);
        if std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("crab"))) {
            app.crab.show();
            app.crab.reckless = std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.to_lowercase().contains("unsafe"));
        }
        // ... with "Plugins", the browser on its list of effects
        if std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("plugins"))) {
            app.daw.browser_tab = crate::daw::BrowserTab::Plugins;
            cc.egui_ctx.data_mut(|d| d.insert_temp(egui::Id::NULL.with("browser_plugin_mode"), false));
        }
        // ... with "Themes", the Theme window; KARVUS_THEME=NAME uses a built-in theme
        app.themes.open = std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("themes")).unwrap_or(false);
        if let Some(t) = std::env::var("KARVUS_THEME").ok().and_then(|n| ui::theme::presets::find(&n)) {
            app.prefs.set_theme(t.name, t.theme());
            ui::theme::set(&cc.egui_ctx, &app.prefs.theme());
        }
        // ... and KARVUS_THEME_PAGE=NAME opens it on that page
        if let Ok(p) = std::env::var("KARVUS_THEME_PAGE") {
            app.themes.open_page(&p);
        }
        // KARVUS_AUDITION=FILE shows a sound in the browser's preview panel (without playing it)
        if let Some(p) = std::env::var_os("KARVUS_AUDITION") {
            app.daw.audition.open(&app.daw.engine.shared, &cc.egui_ctx, &PathBuf::from(p), false);
        }
        // ... with "Finder", the Find sounds window (scanning KARVUS_FINDER, a file, if set)
        if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("finder")).unwrap_or(false) {
            app.finder.open = true;
            if let Some(p) = std::env::var_os("KARVUS_FINDER") {
                ui::finder::open_file(&mut app, PathBuf::from(p));
            }
        }
        // ... with "Picker", Mark samples (on KARVUS_PICKER, a file)
        if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("picker")).unwrap_or(false) {
            if let Some(p) = std::env::var_os("KARVUS_PICKER") {
                app.picker.show(PathBuf::from(p), None);
            }
        }
        // ... with "Raw", the Import raw / ROM window (on KARVUS_RAW, a file, and KARVUS_RAW2, a
        // second chip, if set)
        if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("raw")).unwrap_or(false) {
            app.raw.open = true;
            app.mode = Mode::Editor;
            if let Some(p) = std::env::var_os("KARVUS_RAW") {
                app.raw.load(PathBuf::from(p), false);
            }
            if let Some(p) = std::env::var_os("KARVUS_RAW2") {
                app.raw.load(PathBuf::from(p), true);
            }
        }
        // ... with "Tune" or "Drums", the sample editor on that tab (KARVUS_KIT=FILE opens a kit)
        if let Ok(w) = std::env::var("KARVUS_WINDOWS") {
            let w = w.to_lowercase();
            if w.split(',').any(|x| x.trim() == "tune") {
                app.tab = Tab::Tune;
            }
            if w.split(',').any(|x| x.trim() == "drums") {
                app.tab = Tab::Drums;
            }
            if w.split(',').any(|x| x.trim() == "editorsettings") {
                app.tab = Tab::Settings;
            }
            if w.split(',').any(|x| x.trim() == "sandbox") {
                app.tab = Tab::Sandbox;
            }
            if w.split(',').any(|x| x.trim() == "improve") {
                app.tab = Tab::Improve;
            }
        }
        if let Some(p) = std::env::var_os("KARVUS_KIT") {
            match ui::kit::Kit::load(std::path::Path::new(&p)) {
                Ok(k) => app.drums.kit = k,
                Err(e) => app.status = format!("Couldn't open the kit: {e:#}"),
            }
        }
        // GUI checks: "Share" opens Share on Nostr on the file in KARVUS_SHARE
        if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("share")).unwrap_or(false) {
            if let Some(f) = std::env::var_os("KARVUS_SHARE") {
                let p = std::path::PathBuf::from(f);
                let v = &app.daw.project.video;
                let dim = crate::nostr::is_video(&p).then_some((v.width, v.height));
                let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                app.mode = Mode::Daw;
                app.daw.share.open(p, dim, &name);
            }
        }
        if let Some(f) = file {
            if ui::daw::is_project(&f) || ui::daw::archive::is_archive(&f) {
                app.mode = Mode::Daw;
                ui::daw::open_project_path(&mut app, &f);
                // GUI checks: KARVUS_WINDOWS with "Film" opens the Video mode, its first clip selected
                if std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("film"))) {
                    app.mode = Mode::Video;
                    app.daw.film_ui.sel = app.daw.project.video.film.clips().take(1).map(|c| c.id).collect();
                    // ... KARVUS_SPACE=NAME: its first 3D scene, with the object (or tab) of that name open
                    if let Ok(n) = std::env::var("KARVUS_SPACE") {
                        let found = app.daw.project.video.film.clips().find_map(|c| Some((c.id, c.start, c.space()?.clone())));
                        if let Some((id, start, space)) = found {
                            app.daw.film_ui.space.sel = space.nodes.iter().find(|x| x.name.eq_ignore_ascii_case(&n)).map(|x| x.id);
                            app.daw.film_ui.space.tab = match n.to_lowercase().as_str() {
                                "camera" => ui::space::Tab::Camera,
                                "world" => ui::space::Tab::World,
                                _ => ui::space::Tab::Objects,
                            };
                            app.daw.film_ui.sel = [id].into_iter().collect();
                            app.daw.seek_beat(start + 1.0);
                            // ... KARVUS_FREE: seen from the free view, the tracks' keyframes unfolded
                            if std::env::var_os("KARVUS_FREE").is_some() {
                                ui::space::toggle_free(&mut app.daw, id);
                                app.daw.film_ui.open = app.daw.project.video.film.tracks.iter().filter(|t| t.clips.iter().any(|c| c.id == id)).map(|t| t.id).collect();
                                app.daw.view_beat = start;
                            }
                        }
                    }
                    // ... KARVUS_CLIP=NAME: that clip, a beat after its start; with "Graph", "ClipEffects"
                    // or "Masks" its curves, its effects or its first mask open ("FxPicker": the list)
                    let shown = |n: &str| std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case(n)));
                    if let Ok(n) = std::env::var("KARVUS_CLIP") {
                        let found = app.daw.project.video.film.clips().find(|c| c.name.eq_ignore_ascii_case(&n)).map(|c| (c.id, c.start));
                        if let Some((id, start)) = found {
                            app.daw.film_ui.sel = vec![id];
                            app.daw.seek_beat(start + 1.0);
                        }
                    }
                    app.daw.film_ui.graph.open = shown("Graph");
                    if shown("ClipEffects") || shown("FxPicker") {
                        app.daw.film_ui.props = ui::film::PropTab::Effects;
                    }
                    if shown("FxPicker") {
                        cc.egui_ctx.data_mut(|d| d.insert_temp(ui::fxpanel::open_id(), true));
                    }
                    if shown("Masks") {
                        app.daw.film_ui.layers.mask = app.daw.film_ui.sel.first().map(|id| (*id, 0));
                    }
                    // ... with "SongTracks" or "PianoRoll", the song's tracks or notes over the timeline
                    let named = |n: &str| std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case(n)));
                    app.daw.film_ui.song = if named("PianoRoll") { Some(ui::film::SongTab::Notes) } else { named("SongTracks").then_some(ui::film::SongTab::Tracks) };
                }
                // GUI checks: with "DockMax", the dock is maximised
                if std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("DockMax"))) {
                    app.daw.windows.dock_max = true;
                }
                // GUI checks: KARVUS_TRACK=N selects track N (from 1), for the Instrument window
                if let Some(t) = std::env::var("KARVUS_TRACK").ok().and_then(|v| v.parse::<usize>().ok()).and_then(|i| app.daw.project.tracks.get(i.wrapping_sub(1))) {
                    app.daw.selected_track = Some(t.id);
                }
                // GUI checks: with the piano roll open, show the first pattern in it
                if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("pianoroll")).unwrap_or(false) {
                    app.daw.selected_clip = app.daw.patterns().first().map(|p| p.first_clip);
                    // ... with "PitchLines" too, the notes' pitch lines open for editing
                    app.daw.pr.pitch = std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.to_lowercase().contains("pitchlines"));
                    let has = |x: &str| std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.to_lowercase().split(',').any(|w| w == x));
                    // ... with "Chords" the chord bar and the names of the chords, with "Fold" only the scale's rows
                    (app.daw.pr.chords.on, app.daw.pr.chord_names) = (has("chords"), has("chords"));
                    (app.daw.pr.fold, app.daw.pr.degrees) = (has("fold"), has("fold"));
                    // ... with "Formula" the panel that makes notes from one
                    if let Some(c) = app.daw.selected_clip.filter(|_| has("formula")) {
                        crate::ui::daw::maker::toggle(&mut app.daw, c);
                    }
                    if has("chords") {
                        app.daw.pr.colours = crate::ui::daw::rollview::Colours::Interval;
                    }
                    // ... and the lane under them (KARVUS_LANE=Pressure, Slide or Pan)
                    if let Ok(l) = std::env::var("KARVUS_LANE") {
                        use crate::ui::daw::cclane::Lane;
                        app.daw.pr.lane = match l.parse::<u8>() {
                            Ok(c) => Lane::Cc(c),
                            _ => crate::plugins::Expr::ALL.into_iter().find(|e| e.name().eq_ignore_ascii_case(&l)).map_or(Lane::Velocity, Lane::Expr),
                        };
                    }
                    // ... with "NoteTool" too, a note tool open on it (KARVUS_NOTE_TOOL=NAME, else Chop)
                    if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("notetool")).unwrap_or(false) {
                        if let Some(c) = app.daw.selected_clip {
                            let f = std::env::var("KARVUS_NOTE_TOOL").ok().and_then(|n| crate::daw::notefn::NoteFn::from_name(&n)).unwrap_or(crate::daw::notefn::NoteFn::Chop);
                            ui::daw::pianoroll::open_tool(&mut app.daw, c, f);
                        }
                    }
                    // ... with "Type", the quick notation bar
                    if std::env::var("KARVUS_WINDOWS").map(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("type"))).unwrap_or(false) {
                        if let Some(c) = app.daw.selected_clip {
                            ui::daw::pianoroll::open_notation(&mut app.daw, c);
                            if let Some(n) = &mut app.daw.pr.notation {
                                n.text = "1 2 3* _ 4' 4' 3x 1**".into();
                            }
                        }
                    }
                }
                // ... with "Scenes", the video editor's scene page and the top layer of the first scene
                if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("scenes")).unwrap_or(false) {
                    app.daw.video.page = 1;
                    app.daw.video.scene = app.daw.project.video.scenes.first().map(|s| s.id);
                    app.daw.video.layer = app.daw.project.video.scenes.first().and_then(|s| s.layers.len().checked_sub(1));
                    app.daw.video.cell = Some(0);
                }
                // ... "Transcribe": Convert to MIDI on the first audio clip, MuScriptor picked
                if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("transcribe")).unwrap_or(false) {
                    let clip = app.daw.project.tracks.iter().flat_map(|t| t.clips.iter()).find(|c| !c.is_midi()).map(|c| c.id);
                    if let Some(c) = clip {
                        ui::daw::transcribe::open_clip(&mut app, c);
                        app.daw.transcribe.pick = if std::env::var("KARVUS_TRACE").is_ok() { ui::daw::transcribe::Pick::Trace } else { ui::daw::transcribe::Pick::MuScriptor };
                        app.daw.transcribe.size = crate::models::ModelSize::Small;
                    }
                }
                // ... "Stems": Separate stems on the first audio clip
                if std::env::var("KARVUS_WINDOWS").map(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("stems"))).unwrap_or(false) {
                    let clip = app.daw.project.tracks.iter().flat_map(|t| t.clips.iter()).find(|c| !c.is_midi()).map(|c| c.id);
                    if let Some(c) = clip {
                        ui::daw::stems::open_clip(&mut app, c);
                    }
                }
                // ... "Chorus": the Chorus builder, with keys 1 and 2 on the first two clips
                if std::env::var("KARVUS_WINDOWS").map(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("chorus"))).unwrap_or(false) {
                    let ids: Vec<u64> = app.daw.project.tracks.iter().flat_map(|t| t.clips.iter()).take(2).map(|c| c.id).collect();
                    for (i, id) in ids.into_iter().enumerate() {
                        app.daw.set_clip_key(id, i as u8 + 1);
                    }
                    if let Ok(p) = std::env::var("KARVUS_CHORUS") {
                        app.daw.chorus.text = p;
                    }
                    ui::daw::chorus::open(&mut app.daw.chorus);
                }
                // ... "Audikus": on the first clip, with the waveform KARVUS_AUDIKUS names
                if std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("audikus"))) {
                    if let Some(id) = app.daw.project.tracks.iter().flat_map(|t| t.clips.iter()).next().map(|c| c.id) {
                        ui::daw::audikus::open_clip(&mut app.daw, id);
                    }
                    ui::daw::audikus::show(&mut app.daw, &std::env::var("KARVUS_AUDIKUS").unwrap_or_default());
                }
                // ... and with the mixer open, the first effect's panel
                if std::env::var("KARVUS_WINDOWS").map(|w| w.to_lowercase().contains("mixer")).unwrap_or(false) {
                    let d = &app.daw;
                    app.daw.fx_sel = d.project.tracks.iter().find_map(|t| t.fx.first().map(|f| (Some(t.id), f.id))).or(d.project.master_fx.first().map(|f| (None, f.id)));
                }
                // ... "Editor": the first effect's own editor
                if std::env::var("KARVUS_WINDOWS").is_ok_and(|w| w.split(',').any(|x| x.trim().eq_ignore_ascii_case("editor"))) {
                    if let Some(f) = app.daw.project.tracks.iter().find_map(|t| t.fx.first()) {
                        if let Err(e) = crate::plugins::open_editor(&mut **f.plugin.lock()) {
                            app.status = format!("{}: {e:#}", f.name);
                        }
                    }
                }
            } else {
                app.open(f);
            }
        }
        let mut midi = crate::midi_in::MidiIn::new(app.daw.engine.shared.clone());
        midi.apply(&prefs.midi);
        let ctx = cc.egui_ctx.clone();
        crate::audio_dev::set_waker(Box::new(move || ctx.request_repaint()));
        let ctx = cc.egui_ctx.clone();
        midi.set_waker(Box::new(move || ctx.request_repaint()));
        app.midi = Some(midi);
        if std::env::var_os("KARVUS_NO_AUTOSAVE").is_none() {
            let dir = crate::daw::file::autosave_dir();
            app.recover = crate::daw::file::find_recoverable(&dir);
            app.daw.autosave = Some(crate::daw::file::Autosave::new(&dir));
        }
        app
    }

    /// MIDI inputs, every frame: which tracks they play, new ports, and the notes that came in.
    fn midi_input(&mut self) {
        let Some(m) = &mut self.midi else { return };
        m.tick();
        let d = &mut self.daw;
        let targets = d.midi_targets();
        let shared = d.engine.shared.clone();
        if *shared.midi_targets.lock() != targets {
            m.release();
            *shared.midi_targets.lock() = targets.clone();
        }
        shared.midi_sub.store(d.pr.sub, std::sync::atomic::Ordering::Relaxed);
        let ranges: Vec<(u8, u8)> = targets.iter().filter_map(|&t| d.project.track(t)).flat_map(|t| t.instruments.iter().map(|s| (s.key_lo, s.key_hi))).collect();
        let tuning = (d.live_tuning(), ranges);
        {
            let mut now = shared.midi_tuning.lock();
            if *now != tuning {
                *now = tuning;
            }
        }
        // learned controllers go to the knobs, not the instruments
        let learned: std::collections::HashSet<(u8, u8)> = d.project.midi_map.iter().map(|x| (x.ch, x.cc)).collect();
        if *m.learned().lock() != learned {
            *m.learned().lock() = learned;
        }
        let msgs = m.poll();
        if msgs.is_empty() {
            return;
        }
        for x in &msgs {
            crate::log::detail!("midi", "{x:?}");
        }
        for key in m.played() {
            for &t in &targets {
                d.request_key(t, key);
            }
        }
        d.midi_in(&msgs);
    }

    // ------------------------------------------------------------------ DAW <-> editor

    /// Open a sound cut out of a file (Find sounds) in the sample editor: `video` and `map`
    /// say where it is in its video.
    pub fn editor_open_cut(&mut self, buf: AudioBuf, video: Option<PathBuf>, map: TimeMap, root: Option<(u8, f32)>) {
        self.stop();
        // work that isn't saved is one undo away
        if self.dirty && !self.buf.is_empty() {
            self.push_undo("Open another sound");
        } else {
            self.undo.clear();
            self.redo.clear();
        }
        self.video_map = if map.len() == buf.len() { map } else { TimeMap::identity(buf.len(), buf.sample_rate) };
        self.video_src = video;
        self.buf = Arc::new(buf);
        self.meta = SampleMeta { root_note: root.map(|r| r.0), fine_cents: root.map(|r| r.1).unwrap_or(0.0), loop_points: None };
        self.generation += 1;
        self.selection = None;
        self.cursor = 0;
        self.path = None;
        self.editor_link = None;
        self.dirty = true;
        self.zoom_to_fit_next = true;
        self.tune.analysis = None;
    }

    /// Open a buffer from the DAW in the sample editor.
    pub fn editor_open_buffer(&mut self, buf: AudioBuf, name: &str, link: EditorLink, video: Option<PathBuf>) {
        self.stop();
        self.video_map = TimeMap::identity(buf.len(), buf.sample_rate);
        self.video_src = video;
        self.buf = Arc::new(buf);
        self.meta = SampleMeta::default();
        self.generation += 1;
        self.undo.clear();
        self.redo.clear();
        self.selection = None;
        self.cursor = 0;
        self.dirty = false;
        self.tune.analysis = None;
        self.path = None;
        self.zoom_to_fit_next = true;
        self.editor_link = Some(link);
        self.mode = Mode::Editor;
        self.status = format!("Editing '{name}' from the DAW: use 'Send back to DAW' when done.");
    }

    /// Edit a sample of the project bin: Send back changes it everywhere.
    pub fn editor_open_sample(&mut self, id: u64) {
        let Some(s) = self.daw.project.sample(id).cloned() else { return };
        self.editor_open_buffer((*s.buf).clone(), &s.name, EditorLink::Sample(id), s.video);
        if let Some((n, c)) = s.root {
            (self.meta.root_note, self.meta.fine_cents) = (Some(n), c);
        }
    }

    pub fn link_label(&self) -> Option<String> {
        match self.editor_link? {
            EditorLink::Clip(c) => self.daw.project.clip(c).map(|(_, c)| format!("clip '{}'", c.name)),
            EditorLink::Sampler(t, _) => self.daw.project.track(t).map(|t| format!("sampler on '{}'", t.name)),
            EditorLink::Sample(id) => self.daw.project.sample(id).map(|s| format!("sample '{}' everywhere it plays", s.name)),
        }
    }

    /// Replace the linked DAW clip / sampler sample with the editor's buffer.
    pub fn send_back_to_daw(&mut self) {
        let Some(link) = self.editor_link else { return };
        let buf = self.buf.clone();
        let mut places = None;
        match link {
            EditorLink::Sample(id) => {
                let root = self.meta.root_note.map(|n| (n, self.meta.fine_cents));
                places = self.daw.change_sample(id, buf, root);
                if places.is_none() {
                    self.status = "The sample isn't in the project bin any more (or there is no sound left)".into();
                    return;
                }
            }
            EditorLink::Clip(cid) => {
                let sr = self.daw.engine.sample_rate();
                let b = if buf.sample_rate != sr {
                    let n = (buf.len() as f64 * sr as f64 / buf.sample_rate as f64).round() as usize;
                    Arc::new(AudioBuf::from_channels(buf.channels.iter().map(|c| crate::dsp::resample::resample_to_len(c, n, crate::dsp::resample::Interp::Sinc)).collect(), sr))
                } else {
                    buf
                };
                self.daw.push_undo();
                let tempo = self.daw.project.tempo();
                if let Some((t, i)) = self.daw.project.find_clip_mut(cid) {
                    if let crate::daw::project::ClipData::Audio(a) = &mut t.clips[i].data {
                        // (what was edited is what was heard, pitch and stretch included)
                        a.set_original(b.clone(), 0);
                        a.shift = Default::default();
                    }
                    let start = t.clips[i].start;
                    t.clips[i].len = tempo.add_secs(start, b.duration_secs()) - start;
                }
            }
            EditorLink::Sampler(tid, sid) => {
                let root = self.meta.root_note.map(|n| (n, self.meta.fine_cents));
                let name = self
                    .daw
                    .project
                    .track(tid)
                    .and_then(|t| t.instruments.iter().find(|s| s.id == sid))
                    .and_then(|s| s.sampler())
                    .map(|s| s.sample_name.clone())
                    .unwrap_or_else(|| "edited".into());
                self.daw.load_sample_into(tid, Some(sid), buf, &name, None, root);
            }
        }
        // the picture follows the edits; "audio only" leaves the video as it was
        let with_video = self.send_video && self.video_src.is_some();
        if let (true, Some(src)) = (with_video, self.video_src.clone()) {
            let target = match link {
                EditorLink::Clip(c) => crate::daw::VideoTarget::Clip(c),
                EditorLink::Sampler(t, s) => crate::daw::VideoTarget::Slot(t, s),
                EditorLink::Sample(id) => crate::daw::VideoTarget::Sample(id),
            };
            self.daw.set_edited_video(target, src, self.video_map.clone(), self.buf.sample_rate);
        }
        self.daw.snap_dirty = true;
        self.dirty = false;
        self.mode = Mode::Daw;
        self.status = if with_video { "Sent back to the DAW with the video".into() } else { "Sent back to the DAW".into() };
        if let Some(n) = places {
            self.daw.status = Some(format!("Changed the sample in {n} place{}", if n == 1 { "" } else { "s" }));
        }
    }

    /// The part of the sample that goes to the DAW: the selection, else all of it (with its video map).
    fn send_range(&self) -> (Arc<AudioBuf>, TimeMap, bool) {
        match self.selection.filter(|(s, e)| e > s && *e <= self.buf.len()) {
            Some((s, e)) if e - s < self.buf.len() => (Arc::new(self.buf.slice(s, e)), self.video_map.slice(s, e), true),
            _ => (self.buf.clone(), self.video_map.clone(), false),
        }
    }

    /// Put the editor's sample (the selection if there is one) into the DAW: as a new sampler
    /// track, or as an audio clip at the playhead (on the selected audio track, else a new one).
    pub fn send_to_daw(&mut self, as_sampler: bool) {
        if self.buf.is_empty() {
            return;
        }
        let (buf, map, part) = self.send_range();
        let mut name = self.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or("sample".into());
        if part {
            name += " (cut)";
        }
        if as_sampler {
            let root = self.meta.root_note.map(|n| (n, self.meta.fine_cents)).or_else(|| {
                self.tune.analysis.as_ref().and_then(|a| a.source_hz).map(|h| {
                    let m = crate::dsp::notes::hz_to_midi(h, 440.0);
                    (m.round() as u8, ((m - m.round()) * 100.0) as f32)
                })
            });
            let tid = self.daw.add_track(crate::daw::project::TrackKind::Instrument);
            if let Some(sid) = self.daw.load_sample_into(tid, None, buf, &name, (!part).then(|| self.path.clone()).flatten(), root) {
                self.send_video_to(crate::daw::VideoTarget::Slot(tid, sid), map);
            }
            self.daw.show(crate::daw::Win::Instrument);
            self.daw.status = Some(format!("Loaded {name} into a sampler"));
        } else {
            let b = self.daw.at_engine_rate(buf);
            let (track, beat) = self.daw.clip_drop_spot();
            // a cut or edited sample isn't the file on disk any more
            let path = (!part && !self.dirty).then(|| self.path.clone()).flatten();
            let cid = self.daw.add_audio_clip(track, beat, b, &name, path);
            self.send_video_to(crate::daw::VideoTarget::Clip(cid), map);
            self.daw.status = Some(format!("Added {name} as a clip"));
        }
        self.mode = Mode::Daw;
    }

    /// The editor's (edited) video for a new sampler or clip, or none for "audio only".
    pub fn send_video_to(&mut self, target: crate::daw::VideoTarget, map: TimeMap) {
        match (self.send_video, self.video_src.clone()) {
            (true, Some(src)) => self.daw.set_edited_video(target, src, map, self.buf.sample_rate),
            _ => self.daw.set_target_video(target, None),
        }
    }

    // ------------------------------------------------------------------ files

    /// Replace the sample with `buf`, which has no file yet (raw imports): saving asks for a
    /// name.
    pub fn open_buffer(&mut self, buf: AudioBuf, meta: SampleMeta, name: &str) {
        self.replace_sample(buf, meta, None);
        self.dirty = true;
        self.path = None;
        self.status = format!("Opened {name} — {} ch, {} Hz, {:.3} s (not saved yet)", self.buf.num_channels(), self.buf.sample_rate, self.buf.duration_secs());
        self.zoom_to_fit_next = true;
        self.analyze_tune();
    }

    fn replace_sample(&mut self, buf: AudioBuf, meta: SampleMeta, video: Option<PathBuf>) {
        self.stop();
        self.video_map = TimeMap::identity(buf.len(), buf.sample_rate);
        self.video_src = video;
        self.buf = Arc::new(buf);
        self.meta = meta;
        self.generation += 1;
        self.undo.clear();
        self.redo.clear();
        self.selection = None;
        self.cursor = 0;
        self.dirty = false;
        self.tune.analysis = None;
    }

    pub fn open(&mut self, path: PathBuf) {
        match crate::audio::load_file_heard(&path, crate::video::hear::of(&path)) {
            Ok((buf, meta)) => {
                self.replace_sample(buf, meta, crate::video::is_video(&path).then(|| path.clone()));
                self.status = format!(
                    "Opened {} — {} ch, {} Hz, {:.3} s",
                    path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                    self.buf.num_channels(),
                    self.buf.sample_rate,
                    self.buf.duration_secs()
                );
                self.path = Some(path);
                self.zoom_to_fit_next = true;
                self.analyze_tune();
            }
            Err(e) => self.status = format!("Could not open: {e:#}"),
        }
    }

    pub fn open_dialog(&mut self) {
        let mut d = crate::ui::dialog::FileDialog::new()
            .add_filter("Audio", &["wav", "wave", "aif", "aiff", "flac", "mp3", "ogg", "oga", "m4a", "mp4", "caf", "mkv", "webm"])
            .add_filter("All files", &["*"]);
        if let Some(dir) = self.path.as_ref().and_then(|p| p.parent()) {
            d = d.set_directory(dir);
        }
        d.file_then(|app, p| app.open(p));
    }

    /// Doing `p` would lose unsaved work: the DAW project, and for quitting also the sample
    /// editor's sample.
    pub fn needs_save(&self, p: &Pending) -> bool {
        self.daw.collab.is_some() || self.daw.unsaved() || (*p == Pending::Quit && self.dirty && !self.buf.is_empty())
    }

    pub fn save(&mut self, save_as: bool) {
        self.save_or_ask(save_as, |_| ());
    }

    /// Save the sample, asking for a file when it has none, then call `then` (`dirty` says
    /// whether it was saved).
    pub fn save_or_ask(&mut self, save_as: bool, then: impl FnOnce(&mut App) + 'static) {
        if save_as || self.path.as_ref().map(|p| !is_wav(p)).unwrap_or(true) {
            let mut d = crate::ui::dialog::FileDialog::new().add_filter("WAV", &["wav"]);
            if let Some(p) = &self.path {
                if let Some(dir) = p.parent() {
                    d = d.set_directory(dir);
                }
                let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or("sample".into());
                d = d.set_file_name(format!("{stem}.wav"));
            }
            d.ask(ui::dialog::Kind::Save, |app, v| {
                if let Some(p) = v.into_iter().next() {
                    app.save_to(p);
                }
                then(app);
            });
        } else if let Some(p) = self.path.clone() {
            self.save_to(p);
            then(self);
        }
    }

    fn save_to(&mut self, mut path: PathBuf) {
        if path.extension().is_none() {
            path.set_extension("wav");
        }
        let meta = self.export_meta();
        match save_wav(&path, &self.buf, self.export_format, &meta) {
            Ok(()) => {
                self.status = format!("Saved {}{}", path.display(), root_suffix(&meta, self.convention));
                self.path = Some(path);
                self.dirty = false;
            }
            Err(e) => self.status = format!("Save failed: {e:#}"),
        }
    }

    pub fn export_selection(&mut self) {
        let Some((s, e)) = self.selection else {
            self.status = "Select a region first.".into();
            return;
        };
        let (part, meta) = (self.buf.slice(s, e), SampleMeta { loop_points: None, ..self.export_meta() });
        crate::ui::dialog::FileDialog::new().add_filter("WAV", &["wav"]).set_file_name("selection.wav").save_then(move |app, path| {
            app.status = match save_wav(&path, &part, app.export_format, &meta) {
                Ok(()) => format!("Exported selection to {}", path.display()),
                Err(e) => format!("Export failed: {e:#}"),
            };
        });
    }

    fn export_meta(&self) -> SampleMeta {
        let mut m = self.meta.clone();
        if !self.tune.write_root {
            m.root_note = None;
        }
        m
    }

    // ------------------------------------------------------------------ editing

    pub fn push_undo(&mut self, label: &str) {
        self.undo.push((self.buf.clone(), self.meta.clone(), label.to_string(), self.video_map.clone(), self.video_src.clone()));
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn set_buffer(&mut self, buf: AudioBuf) {
        // an edit that didn't say what it did to the picture: spread it over the new length
        if self.video_map.len() != buf.len() {
            self.video_map = self.video_map.scaled(buf.len());
        }
        self.buf = Arc::new(buf);
        self.generation += 1;
        self.dirty = true;
        let len = self.buf.len();
        self.cursor = self.cursor.min(len);
        if let Some((s, e)) = self.selection {
            let e = e.min(len);
            self.selection = if s < e { Some((s, e)) } else { None };
        }
        if let Some((s, e)) = self.meta.loop_points {
            if e > len || s >= e {
                self.meta.loop_points = None;
            }
        }
    }

    pub fn undo(&mut self) {
        if let Some((b, m, label, vm, src)) = self.undo.pop() {
            self.redo.push((self.buf.clone(), self.meta.clone(), label.clone(), std::mem::replace(&mut self.video_map, vm), std::mem::replace(&mut self.video_src, src)));
            self.buf = b;
            self.meta = m;
            self.generation += 1;
            self.dirty = true;
            self.clamp_selection();
            self.status = format!("Undid: {label}");
        }
    }

    pub fn redo(&mut self) {
        if let Some((b, m, label, vm, src)) = self.redo.pop() {
            self.undo.push((self.buf.clone(), self.meta.clone(), label.clone(), std::mem::replace(&mut self.video_map, vm), std::mem::replace(&mut self.video_src, src)));
            self.buf = b;
            self.meta = m;
            self.generation += 1;
            self.dirty = true;
            self.clamp_selection();
            self.status = format!("Redid: {label}");
        }
    }

    fn clamp_selection(&mut self) {
        let len = self.buf.len();
        self.cursor = self.cursor.min(len);
        self.selection = self.selection.and_then(|(s, e)| if s < len { Some((s, e.min(len))) } else { None });
    }

    /// The region effects act on: the selection, or the whole sample.
    pub fn work_range(&self) -> (usize, usize) {
        self.selection.unwrap_or((0, self.buf.len()))
    }

    pub fn work_buf(&self) -> AudioBuf {
        let (s, e) = self.work_range();
        self.buf.slice(s, e)
    }

    /// Replace a range with new audio (length/channels may differ).
    pub fn replace_range(&mut self, range: Option<(usize, usize)>, new: AudioBuf, label: &str) {
        self.push_undo(label);
        let (s, e) = range.unwrap_or((0, self.buf.len()));
        let mut b = (*self.buf).clone();
        if new.num_channels() > b.num_channels() {
            b = b.with_channels(new.num_channels());
        }
        let new_len = new.len();
        let old = self.video_map.slice(s, e);
        let part = match self.edit_hint.take() {
            Some(MapHint::Map(m)) => m.scaled(new_len),
            Some(MapHint::Reverse) => old.reversed().scaled(new_len),
            None => old.scaled(new_len),
        };
        self.video_map.splice(s, e, part);
        if s == 0 && e >= b.len() {
            b = new.with_channels(b.num_channels().max(new.num_channels()));
        } else {
            b.splice(s, e, &new);
        }
        self.set_buffer(b);
        if range.is_some() {
            self.selection = Some((s, s + new_len));
        }
        self.status = format!("Applied: {label}");
    }

    /// Puts the Improve tab's result into the sample; the picture is cut with it.
    pub fn apply_improved(&mut self) {
        let Some((i, o)) = self.improve.input.as_ref().zip(self.improve.output.as_ref()) else { return };
        let (generation, range) = i.key;
        if generation != self.generation {
            return;
        }
        let (buf, cut) = ((*o.buf).clone(), o.cut);
        let (s, e) = range.unwrap_or((0, self.buf.len()));
        self.edit_hint = Some(MapHint::Map(crate::improve::studio::picture(&self.video_map, (s, e), cut)));
        let loops = self.meta.loop_points.filter(|_| range.is_none());
        self.replace_range(range, buf, "Improve");
        if let Some((a, b)) = loops {
            self.meta.loop_points = (a >= cut.0 && b <= cut.1).then(|| (a - cut.0, b - cut.0));
        }
        self.improve.applied = Some(self.generation);
        if range.is_none() {
            self.zoom_to_fit_next = true;
        }
        self.tune.analysis = None;
        self.analyze_tune();
    }

    pub fn delete_selection(&mut self) {
        if let Some((s, e)) = self.selection {
            self.push_undo("Delete");
            self.video_map.splice(s, e, TimeMap::default());
            let mut b = (*self.buf).clone();
            b.splice(s, e, &AudioBuf::new(b.num_channels(), 0, b.sample_rate));
            self.set_buffer(b);
            self.selection = None;
            self.cursor = s;
        }
    }

    pub fn crop_to_selection(&mut self) {
        if let Some((s, e)) = self.selection {
            self.push_undo("Crop");
            self.video_map = self.video_map.slice(s, e);
            let b = self.buf.slice(s, e);
            self.set_buffer(b);
            self.selection = None;
            self.cursor = 0;
            self.zoom_to_fit_next = true;
        }
    }

    pub fn copy(&mut self) {
        if let Some((s, e)) = self.selection {
            self.clipboard = Some(self.buf.slice(s, e));
            self.clipboard_map = Some(self.video_map.slice(s, e));
            self.status = format!("Copied {:.3} s", (e - s) as f64 / self.buf.sample_rate as f64);
        }
    }

    pub fn cut(&mut self) {
        self.copy();
        self.delete_selection();
    }

    pub fn paste(&mut self) {
        let Some(clip) = self.clipboard.clone() else { return };
        let (s, e) = self.selection.unwrap_or((self.cursor, self.cursor));
        let mut clip = clip;
        if clip.sample_rate != self.buf.sample_rate && !self.buf.is_empty() {
            let speed = clip.sample_rate as f64 / self.buf.sample_rate as f64;
            clip = clip.map_channels(|_, c| crate::dsp::resample::resample_speed(c, speed, crate::dsp::resample::Interp::Sinc));
            clip.sample_rate = self.buf.sample_rate;
        }
        let clip_map = self.clipboard_map.clone().unwrap_or_else(|| TimeMap::gap(clip.len()));
        if self.buf.is_empty() {
            self.push_undo("Paste");
            self.video_map = clip_map.scaled(clip.len());
            self.set_buffer(clip);
            self.zoom_to_fit_next = true;
            return;
        }
        let n = clip.len();
        self.edit_hint = Some(MapHint::Map(clip_map));
        self.replace_range(Some((s, e)), clip, "Paste");
        self.selection = Some((s, s + n));
    }

    pub fn silence_selection(&mut self) {
        if let Some((s, e)) = self.selection {
            let z = AudioBuf::new(self.buf.num_channels(), e - s, self.buf.sample_rate);
            self.replace_range(Some((s, e)), z, "Silence");
        }
    }

    pub fn quick_effect(&mut self, ty: EffectType, values: Option<Vec<f32>>) {
        let v = values.unwrap_or_else(|| ty.defaults());
        let range = self.selection;
        let input = self.work_buf();
        let out = ty.process(&v, &input);
        if ty == EffectType::Reverse {
            self.edit_hint = Some(MapHint::Reverse);
        }
        self.replace_range(range, out, ty.name());
    }

    pub fn convert_sample_rate(&mut self, sr: u32) {
        if self.buf.sample_rate == sr || self.buf.is_empty() {
            return;
        }
        let speed = self.buf.sample_rate as f64 / sr as f64;
        let mut b = self.buf.map_channels(|_, c| crate::dsp::resample::resample_speed(c, speed, crate::dsp::resample::Interp::Sinc));
        b.sample_rate = sr;
        self.push_undo("Change sample rate");
        self.selection = None;
        self.set_buffer(b);
        self.zoom_to_fit_next = true;
    }

    // ------------------------------------------------------------------ playback

    pub fn play_buffer(&mut self, buf: Arc<AudioBuf>, start: usize, end: usize, rate: f64, looping: bool) {
        if let Some(p) = &self.player {
            p.play(buf, start, end, rate, looping);
        }
    }

    pub fn play(&mut self) {
        let (s, e) = match self.selection {
            Some(r) => r,
            None => (self.cursor.min(self.buf.len()), self.buf.len()),
        };
        let s = if s >= self.buf.len() { 0 } else { s };
        self.preview_playing = false;
        self.play_buffer(self.buf.clone(), s, e, 1.0, self.loop_play);
    }

    pub fn stop(&mut self) {
        if let Some(p) = &self.player {
            p.stop();
        }
        self.preview_playing = false;
    }

    pub fn is_playing(&self) -> bool {
        self.player.as_ref().map(|p| p.state.lock().playing).unwrap_or(false)
    }

    /// Switches playback between the original (A) and the last preview (B).
    pub fn ab_compare(&mut self) {
        if self.preview_playing {
            self.play();
        } else {
            self.play_preview();
        }
    }

    /// Moves the Tune target note by `semitones` (switching the target to a note).
    pub fn shift_tune_target(&mut self, semitones: i32) {
        let conv = self.convention;
        let t = &mut self.tune;
        let midi = match t.kind {
            TargetKind::Note => conv.note_to_midi(t.pitch_class, t.octave),
            _ => t.analysis.as_ref().and_then(|a| a.target_hz).map(|h| crate::dsp::notes::hz_to_midi(h, t.settings.a4).round() as i32).unwrap_or(60),
        };
        let m = (midi + semitones).clamp(0, 127);
        t.kind = TargetKind::Note;
        t.pitch_class = m.rem_euclid(12) as usize;
        t.octave = conv.midi_octave(m);
        self.status = format!("Target {}", conv.midi_to_name(m));
    }

    pub fn play_preview(&mut self) {
        if let Some(p) = self.preview.clone() {
            let len = p.len();
            self.play_buffer(p, 0, len, 1.0, self.loop_play);
            self.preview_playing = true;
        }
    }

    // ------------------------------------------------------------------ jobs

    /// Run DSP on a worker thread.
    pub fn spawn_job(
        &mut self,
        label: &str,
        target: JobTarget,
        f: impl FnOnce(&AudioBuf) -> Result<(AudioBuf, Option<(u8, f32)>), String> + Send + 'static,
    ) {
        let reverse = std::mem::take(&mut self.job_reverse);
        if self.job.is_some() {
            self.status = "Busy — wait for the current job to finish.".into();
            return;
        }
        let range = self.selection;
        let input = self.work_buf();
        if input.is_empty() {
            self.status = "Nothing to process.".into();
            return;
        }
        let (tx, rx) = channel();
        let label_s = label.to_string();
        std::thread::spawn(move || {
            let r = f(&input).map(|(buf, root)| JobResult { target, label: label_s, range, buf, root });
            let _ = tx.send(r);
        });
        self.job = Some(Job { label: label.to_string(), rx, reverse });
    }

    fn poll_job(&mut self) {
        let Some(job) = &self.job else { return };
        match job.rx.try_recv() {
            Ok(Ok(res)) => {
                self.job_reverse = job.reverse;
                self.job = None;
                self.finish_job(res);
            }
            Ok(Err(e)) => {
                self.status = format!("{} failed: {e}", job.label);
                self.job = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(_) => {
                self.status = format!("{} crashed", job.label);
                self.job = None;
            }
        }
    }

    pub fn finish_job(&mut self, res: JobResult) {
        match res.target {
            JobTarget::Preview => {
                self.job_reverse = false;
                self.preview = Some(Arc::new(res.buf));
                self.preview_label = res.label.clone();
                self.play_preview();
                self.status = format!("Previewing: {} (original is unchanged)", res.label);
            }
            JobTarget::Apply => {
                let whole = res.range.is_none();
                if std::mem::take(&mut self.job_reverse) {
                    self.edit_hint = Some(MapHint::Reverse);
                }
                self.replace_range(res.range, res.buf, &res.label);
                if let Some((note, cents)) = res.root {
                    self.meta.root_note = Some(note);
                    self.meta.fine_cents = cents.max(0.0);
                }
                if whole {
                    self.zoom_to_fit_next = true;
                }
                self.tune.analysis = None;
                self.analyze_tune();
            }
        }
    }

    /// Render the effects chain (threaded if it has only built-ins).
    pub fn run_chain(&mut self, target: JobTarget) {
        if self.chain.iter().all(|s| !s.enabled) {
            self.status = "The chain is empty (or every effect is bypassed).".into();
            return;
        }
        let label = format!("Effects chain ({} fx)", self.chain.iter().filter(|s| s.enabled).count());
        self.job_reverse = self.chain.iter().filter(|s| s.enabled && matches!(s.kind, SlotKind::Builtin { ty: EffectType::Reverse, .. })).count() % 2 == 1;
        if let Some(snap) = chain::builtin_snapshot(&self.chain) {
            self.spawn_job(&label, target, move |b| Ok((chain::render_builtin(&snap, b), None)));
        } else {
            let range = self.selection;
            let input = self.work_buf();
            match chain::render(&mut self.chain, &input) {
                Ok(buf) => self.finish_job(JobResult { target, label, range, buf, root: None }),
                Err(e) => {
                    self.job_reverse = false;
                    self.status = format!("Chain failed: {e:#}");
                }
            }
        }
    }

    pub fn add_builtin(&mut self, ty: EffectType) {
        let id = self.next_slot_id;
        self.next_slot_id += 1;
        for s in self.chain.iter_mut() {
            s.expanded = false;
        }
        self.chain.push(Slot { id, kind: SlotKind::Builtin { ty, values: ty.defaults() }, enabled: true, mix: 1.0, expanded: true });
        self.tab = Tab::Effects;
    }

    pub fn add_plugin(&mut self, r: &PluginRef) {
        let sr = if self.buf.sample_rate > 0 { self.buf.sample_rate as f64 } else { 44100.0 };
        match plugins::load(r, sr) {
            Ok(p) => {
                let id = self.next_slot_id;
                self.next_slot_id += 1;
                for s in self.chain.iter_mut() {
                    s.expanded = false;
                }
                self.status = format!("Loaded {} ({})", p.name(), p.format().label());
                self.chain.push(Slot {
                    id,
                    kind: SlotKind::Plugin { plugin: p, tail: 1.0, filter: String::new() },
                    enabled: true,
                    mix: 1.0,
                    expanded: true,
                });
                self.tab = Tab::Effects;
            }
            Err(e) => self.status = format!("Could not load {}: {e:#}", r.name),
        }
    }

    // ------------------------------------------------------------------ tuning

    pub fn sync_tune_target(&mut self) {
        use crate::dsp::tune::Target;
        let t = &mut self.tune;
        t.settings.convention = self.convention;
        t.settings.target = match t.kind {
            TargetKind::Note => Target::Note(self.convention.note_to_midi(t.pitch_class, t.octave)),
            TargetKind::Scale => Target::NearestInScale(t.scale, t.scale_root as i32),
            TargetKind::Hz => Target::Hz(t.custom_hz),
        };
        t.settings.manual_source_hz = if t.manual_source { Some(t.manual_hz) } else { None };
    }

    pub fn analyze_tune(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        self.sync_tune_target();
        let buf = self.work_buf();
        let a = self.tune.settings.analyze(&buf);
        self.tune.analysis = Some(a);
        self.tune.analysis_key = Some((self.selection, self.generation));
    }

    /// The tune analysis of the current selection (or sample), redone if it is out of date.
    /// None (with a status message) when no pitch was found.
    pub fn fresh_tune_analysis(&mut self) -> Option<TuneAnalysis> {
        self.sync_tune_target();
        let stale = self.tune.analysis_key != Some((self.selection, self.generation));
        if self.tune.analysis.is_none() || stale {
            self.analyze_tune();
        }
        let a = self.tune.analysis.clone()?;
        if a.source_hz.is_none() {
            self.status = "No pitch detected — adjust detection settings or enter the pitch manually.".into();
            return None;
        }
        Some(a)
    }

    pub fn run_tune(&mut self, target: JobTarget) {
        let Some(a) = self.fresh_tune_analysis() else { return };
        let s = self.tune.settings.clone();
        let label = match (a.source_hz, a.target_hz) {
            (Some(f), Some(t)) => format!(
                "Tune {} -> {}",
                crate::dsp::notes::describe_hz(f, s.a4, self.convention),
                crate::dsp::notes::describe_hz(t, s.a4, self.convention)
            ),
            _ => "Tune".into(),
        };
        self.spawn_job(&label, target, move |b| Ok(s.apply(b, &a)));
    }

    /// Root note used by the audition keyboard.
    pub fn root_midi(&self) -> f64 {
        if let Some(n) = self.meta.root_note {
            return n as f64 + self.meta.fine_cents as f64 / 100.0;
        }
        if let Some(h) = self.tune.analysis.as_ref().and_then(|a| a.source_hz) {
            return crate::dsp::notes::hz_to_midi(h, self.tune.settings.a4);
        }
        60.0
    }

    pub fn audition_note(&mut self, midi: i32) {
        if self.buf.is_empty() {
            return;
        }
        let ratio = 2f64.powf((midi as f64 - self.root_midi()) / 12.0);
        let (s, e) = self.selection.unwrap_or((0, self.buf.len()));
        let buf = self.buf.clone();
        self.play_buffer(buf, s, e, ratio, self.loop_play);
    }
}

fn is_wav(p: &std::path::Path) -> bool {
    p.extension().map(|e| e.eq_ignore_ascii_case("wav")).unwrap_or(false)
}

fn root_suffix(m: &SampleMeta, conv: OctaveConvention) -> String {
    match m.root_note {
        Some(n) => format!(" (root note {} embedded)", conv.midi_to_name(n as i32)),
        None => String::new(),
    }
}

impl App {
    /// Start or stop the MCP link as Settings say, and answer what came in.
    fn mcp_requests(&mut self, ctx: &egui::Context) {
        let want = crate::settings::get().mcp_live;
        if want != self.mcp.is_some() {
            self.mcp = None;
            if want {
                let c = ctx.clone();
                match crate::mcp::LiveServer::start(move || c.request_repaint()) {
                    Ok(s) => self.mcp = Some(s),
                    Err(e) => self.daw.status = Some(format!("Couldn't start the assistant link (MCP): {e:#}")),
                }
            }
        }
        let Some(server) = &self.mcp else { return };
        let requests = server.poll();
        for r in requests {
            let (daw, db) = (&mut self.daw, &mut self.browser.db);
            let reply = crate::mcp::handle(&r.msg, &mut |name, args| crate::mcp::tools::call(&mut crate::mcp::tools::Ctx { daw, db, headless: false }, name, args));
            let _ = r.reply.send(reply);
            self.daw.invalidate_video();
            ctx.request_repaint();
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let _p = crate::prof::scope("logic");
        if crate::prof::on() {
            ctx.request_repaint();
        }
        #[cfg(not(target_os = "android"))]
        ui::dialog::set_parent(frame);
        #[cfg(target_os = "android")]
        let _ = &frame;
        ui::dialog::tick(self, ctx);
        self.poll_job();
        ui::daw::poll_open(self);
        if self.daw.exchange_open.is_some() || self.daw.exchange_save.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if let Some(why) = crate::audio_dev::take_lost() {
            self.daw.status = Some(match self.reopen_audio() {
                Ok(()) => format!("Audio: {why}, opened again"),
                Err(e) => format!("Audio: {why}. Now: {e:#}"),
            });
        }
        if let Some(t) = crate::audio_dev::take_note() {
            self.daw.status = Some(format!("Audio: {t}"));
        }
        self.midi_input();
        self.mcp_requests(ctx);
        // Shift+F11: fullscreen on / off (F11 alone shows the Video window)
        if ctx.input_mut(|i| ui::shortcuts::pressed(i, ui::shortcuts::Cmd::Fullscreen)) {
            let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
        }
        // the window's close button (and Quit): ask to save unsaved work first
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            if self.confirm.is_none() && !self.needs_save(&Pending::Quit) {
                self.allow_close = true;
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm.get_or_insert(Pending::Quit);
            }
        }
        if self.allow_close && ctx.input(|i| i.viewport().close_requested()) {
            self.daw.quit_session();
            // closing on purpose: nothing to recover next time
            if let Some(a) = &mut self.daw.autosave {
                a.remove();
            }
        }
        if self.allow_close && self.confirm.is_none() && !ctx.input(|i| i.viewport().close_requested()) && self.quit_requested {
            self.quit_requested = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // DAW: editors, sampler rebuilds, snapshot, meters
        let pointer_down = ctx.input(|i| i.pointer.any_down());
        // anything the user does may change the project (in this frame or, drawn after the
        // preview, the last one): the preview's video snapshot is built again
        let input = pointer_down || ctx.input(|i| !i.raw.dropped_files.is_empty() || i.events.iter().any(|e| !matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_) | egui::Event::PointerGone)));
        if input || self.input_last_frame {
            self.daw.invalidate_video();
        }
        self.input_last_frame = input;
        // undo history: after a finished gesture (button released, key pressed, files
        // dropped), record a step if the project changed. Typing into a field
        // counts as one step, taken when the field loses focus.
        // (not while a note tool is being tried: Apply or Cancel makes it one step)
        if self.mode != Mode::Editor && self.daw.commit_pending && !pointer_down && !ctx.egui_wants_keyboard_input() && self.confirm.is_none() && self.daw.pr.tool.is_none() && self.daw.pr.maker.is_none() {
            self.daw.commit_pending = false;
            let _p = crate::prof::scope("checkpoint");
            self.daw.checkpoint();
        }
        let finished = ctx.input(|i| {
            !i.raw.dropped_files.is_empty()
                || i.events.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: false, .. } | egui::Event::Key { pressed: true, .. }))
        });
        self.daw.commit_pending |= finished || ctx.egui_wants_keyboard_input();
        {
            let _p = crate::prof::scope("autosave tick");
            // (Android may end the app any time once it is out of sight)
            #[cfg(target_os = "android")]
            if crate::android::leaving() {
                self.daw.stop();
                self.stop();
                self.daw.autosave_soon();
            }
            self.daw.tick_autosave(!pointer_down);
        }
        // GUI checks: KARVUS_MULTIPLAYER=DIR hosts for `--multiplayer-test join DIR`
        if let Some(dir) = std::env::var_os("KARVUS_MULTIPLAYER") {
            crate::collab::check::host(&mut self.daw, std::path::Path::new(&dir));
        }
        // (what is installed has to be known before a song from others is opened)
        self.browser.db.entries();
        self.daw.collab_tick(pointer_down);
        crate::ui::plugins::set_common(ctx, self.daw.collab.as_ref().filter(|c| c.people.len() > 1).map(|c| c.common()));
        if self.daw.collab.is_some() {
            // (messages wake it sooner)
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        crate::ui::daw::chorus::tick(self, ctx);
        crate::ui::daw::audikus::tick(self, ctx);
        crate::ui::daw::audition::tick(self);
        let _u = crate::prof::scope("daw.update");
        if !pointer_down {
            self.daw.request_ahead();
        }
        if self.daw.update(pointer_down) {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        if let Some(job) = &self.daw.export {
            if let Ok(buf) = job.rx.try_recv() {
                self.daw.export = None;
                {
                    {
                        self.stop();
                        self.video_src = None;
                        self.video_map = TimeMap::identity(buf.len(), buf.sample_rate);
                        self.buf = Arc::new(buf);
                        self.meta = SampleMeta::default();
                        self.generation += 1;
                        self.undo.clear();
                        self.redo.clear();
                        self.selection = None;
                        self.path = None;
                        self.editor_link = None;
                        self.zoom_to_fit_next = true;
                        self.tune.analysis = None;
                        self.mode = Mode::Editor;
                        self.status = "Mixdown loaded into the sample editor".into();
                    }
                }
            }
        }
        // pump plugin editors
        let mut any_editor = false;
        for s in self.chain.iter_mut() {
            if let SlotKind::Plugin { plugin, .. } = &mut s.kind {
                if plugin.editor_open() {
                    plugin.idle();
                    any_editor = true;
                }
            }
        }
        if any_editor || self.job.is_some() || self.is_playing() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        // reference tone follows the tuning target
        if let Some(p) = &self.player {
            let tone = if self.tune.ref_tone {
                self.tune.analysis.as_ref().and_then(|a| a.target_hz).or_else(|| {
                    if let crate::dsp::tune::Target::Note(m) = self.tune.settings.target {
                        Some(crate::dsp::notes::midi_to_hz(m as f64, self.tune.settings.a4))
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            p.state.lock().tone = tone;
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        {
            let _p = crate::prof::scope("ui");
            ui::layout::draw(self, ui);
            ui::daw::confirm_dialog(self, ui);
            ui::daw::recover_dialog(self, ui);
            ui::daw::relink::dialog(self, ui);
            ui::daw::archive::window(self, ui);
            ui::tutorial::show(self, ui.ctx());
            ui::filepick::show(ui.ctx());
            ui::debug::times(ui);
            ui::theme::backdrop::finish(ui.ctx());
        }
        ui::debug::watch_status(self);
        #[cfg(target_os = "android")]
        crate::android::after(ui.ctx(), self.daw.engine.shared.is_playing() || self.is_playing());
        crate::prof::frame_end();
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        #[cfg(target_os = "android")]
        crate::android::input(ctx, raw);
        ui::phone::input(ctx, raw);
    }
}
