//! App settings (Settings window): theme, UI scale, where the transcription models live,
//! the MuScriptor helper, autosave, note naming… Saved as JSON in
//! `$XDG_CONFIG_HOME/karvus/settings.json` (`~/.config/karvus/settings.json`).
//!
//! `get()` returns the current settings; code that needs a value reads it from there (e.g.
//! `models::dir()`), so a change applies at once.

use crate::dsp::notes::OctaveConvention;
use crate::ui::theme::{Look, Palette, Theme};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Settings > Debug (`crate::log`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugSettings {
    pub log_file: bool,
    pub detailed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Name of the built-in or saved theme the colours came from (they may be edited since).
    pub theme: String,
    pub palette: Palette,
    /// The rest of the theme: single colours, style, background picture.
    pub look: Look,
    /// Where the parts of the window are.
    pub layout: crate::ui::layouts::Layout,
    pub debug: DebugSettings,
    /// Size of the whole interface (1 = normal).
    pub ui_scale: f32,
    /// How the window opens (Shift+F11 switches fullscreen while running).
    pub window: WindowMode,
    /// The window mode was picked in Settings. Settings saved before this have the old
    /// default (fullscreen) written out, so without it they open maximized like new ones.
    pub window_chosen: bool,
    /// The browser's folder at the last close.
    pub browser_dir: Option<PathBuf>,
    /// Folders kept in the browser's Places menu.
    pub browser_places: Vec<PathBuf>,
    /// Play a sound when it is clicked in the browser (off: only show it in the preview panel).
    pub browser_autoplay: bool,
    /// Where the dialog starts when a project is saved for the first time (None: up to the system).
    pub projects_dir: Option<PathBuf>,
    /// Where transcription models are kept (None: `~/.local/share/karvus/models`).
    pub models_dir: Option<PathBuf>,
    /// The models folder of Ultimate Vocal Remover, for stem separation (None: found by itself).
    pub uvr_dir: Option<PathBuf>,
    /// A MuScriptor helper to use instead of the one Karvus finds by itself.
    pub helper: Option<PathBuf>,
    /// Run MuScriptor on the GPU when there is one.
    pub transcribe_gpu: bool,
    pub autosave: bool,
    /// Seconds between autosaves.
    pub autosave_secs: u32,
    /// What Save as archive and Find sounds' compressed downloads make.
    pub archive: crate::archive::Format,
    pub note_names: OctaveConvention,
    /// The computer keyboard plays notes.
    pub computer_keyboard: bool,
    /// Follow the playhead in the arrangement and piano roll.
    pub follow: bool,
    /// Ask before quitting or closing a project with unsaved changes.
    pub confirm_unsaved: bool,
    /// Find sounds: how to scan, and which sounds to show.
    pub finder_detect: crate::finder::Detect,
    pub finder_filter: crate::finder::Filter,
    /// Downloads from Find sounds save the video of each sound, too.
    pub finder_video: bool,
    /// Categories of samples besides the usual ones.
    pub sample_labels: Vec<String>,
    /// Projects may load any plugin file they name, not only installed ones (unsafe with
    /// projects from others: loading a plugin runs its code).
    pub load_any_plugin: bool,
    /// Extra plugin folders, searched before the standard ones.
    pub plugin_paths: PluginPaths,
    /// Audio backend, devices, sample rate and buffer size.
    pub audio: crate::audio_dev::AudioSettings,
    /// Sharing renders on Nostr: relays, media servers, the public key and the last post's
    /// choices (the secret keys are kept apart, encrypted: `nostr::keys_dir`).
    pub nostr: NostrSettings,
    /// Sessions with others (the Multiplayer window).
    pub multiplayer: MultiplayerSettings,
    /// MIDI inputs (keyboards and controllers).
    pub midi: MidiSettings,
    /// Quality of the live video preview (renders always use the full size).
    pub video_preview: VideoPreview,
    /// What the picture of a new track starts with.
    pub new_track: crate::video::model::NewTrack,
    /// How tall the tracks of the Video mode are.
    pub film_row: f32,
    /// The scope over the video preview.
    pub video_scope: crate::video::scopes::Scope,
    /// The panels kept in the dock along the bottom (by name; None: the default set).
    pub docked: Option<Vec<String>>,
    /// Kinds of plugins the plugin lists leave out.
    pub hidden_formats: Vec<crate::plugins::Format>,
    /// Assistants (MCP clients such as Claude Code, through `karvus --mcp`) may work on the
    /// open project.
    pub mcp_live: bool,
    /// Draw the video (preview and renders) on the GPU when there is one.
    pub video_gpu: bool,
    /// Encode H.264 / H.265 renders on the graphics card when ffmpeg can.
    pub video_hw_encode: bool,
    /// Keep preview-size copies of videos in the cache, so projects open quickly.
    pub video_proxies: bool,
    /// Tutorials: whether they come by themselves, and the ones that did.
    pub tutorials: Tutorials,
    /// Changed keyboard shortcuts: command id -> keys ("Ctrl+Shift+S"); the rest keep their defaults.
    pub shortcuts: std::collections::BTreeMap<String, Vec<String>>,
}

/// Which tutorials (`ui::tutorial`) still come by themselves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tutorials {
    pub on: bool,
    /// Ids of the ones seen or skipped.
    pub seen: std::collections::BTreeSet<String>,
}

impl Default for Tutorials {
    fn default() -> Self {
        Self { on: true, seen: Default::default() }
    }
}

/// How the live video preview is decoded and drawn. Lower values keep long videos and big
/// scenes smooth on slow machines; renders don't use them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoPreview {
    /// Sources are decoded at most this many pixels high.
    pub height: u32,
    /// Sources are decoded at most this many frames per second.
    pub fps: u32,
    /// The picture is drawn at this fraction of the window's pixels…
    pub scale: f32,
    /// …and at most this wide.
    pub max_width: u32,
    /// Smooth (linear) scaling on screen; off shows the pixels.
    pub smooth: bool,
}

impl Default for VideoPreview {
    fn default() -> Self {
        Self { height: 360, fps: 30, scale: 1.0, max_width: 1280, smooth: true }
    }
}

impl VideoPreview {
    pub const HEIGHTS: [u32; 6] = [144, 240, 360, 480, 720, 1080];
    pub const FPS: [u32; 5] = [12, 15, 24, 30, 60];
    pub const WIDTHS: [u32; 5] = [640, 960, 1280, 1920, 3840];
    pub const PRESETS: [(&'static str, VideoPreview); 5] = [
        ("Draft", VideoPreview { height: 240, fps: 15, scale: 0.5, max_width: 640, smooth: true }),
        ("Low", VideoPreview { height: 360, fps: 24, scale: 0.75, max_width: 960, smooth: true }),
        ("Normal", VideoPreview { height: 360, fps: 30, scale: 1.0, max_width: 1280, smooth: true }),
        ("High", VideoPreview { height: 720, fps: 30, scale: 1.0, max_width: 1920, smooth: true }),
        ("Full", VideoPreview { height: 1080, fps: 60, scale: 1.0, max_width: 3840, smooth: true }),
    ];

    /// The preset these values match, if any.
    pub fn preset(&self) -> Option<&'static str> {
        Self::PRESETS.iter().find(|(_, p)| p == self).map(|(n, _)| *n)
    }

    pub fn sanitize(&mut self) {
        self.height = self.height.clamp(72, 2160);
        self.fps = self.fps.clamp(1, 120);
        self.scale = if self.scale.is_finite() { self.scale.clamp(0.1, 1.0) } else { 1.0 };
        self.max_width = self.max_width.clamp(64, 7680);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MidiSettings {
    /// Every input, including ones plugged in later.
    pub all: bool,
    /// The inputs used when `all` is off (by port name).
    pub inputs: Vec<String>,
    /// Keyboards send MPE: each note on a channel of its own, with its own bend, pressure and
    /// slide. (Ones that say so themselves are heard that way anyhow.)
    pub mpe: bool,
    pub mpe_range: f32,
    /// How far recorded notes with pitch are pulled to the key, 0..1.
    pub pull: f32,
    /// Playing by voice.
    pub voice: crate::voice_in::VoiceSettings,
    pub voice_presets: Vec<(String, crate::voice_in::VoiceSettings)>,
}

impl Default for MidiSettings {
    fn default() -> Self {
        Self { all: true, inputs: Vec::new(), mpe: false, mpe_range: 48.0, pull: 0.0, voice: Default::default(), voice_presets: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NostrSettings {
    pub relays: Vec<String>,
    /// Blossom servers, tried in order.
    pub servers: Vec<String>,
    /// The accounts: name and `npub1…` (shown while locked); each one's key is in its own
    /// encrypted file (`nostr::account_key_path`).
    pub accounts: Vec<NostrAccount>,
    /// Id of the account posts go out from.
    pub current: String,
    /// `npub1…` of the single key of older versions (moved to `accounts` by `nostr::migrate`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub npub: String,
    pub post_kind: crate::nostr::PostKind,
    pub hashtags: String,
}

impl Default for NostrSettings {
    fn default() -> Self {
        Self { relays: crate::nostr::DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect(), servers: crate::nostr::DEFAULT_SERVERS.iter().map(|s| s.to_string()).collect(), accounts: Vec::new(), current: String::new(), npub: String::new(), post_kind: Default::default(), hashtags: "karvus".into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MultiplayerSettings {
    /// What the others see (empty: the account's name).
    pub name: String,
    /// Relay server for connections that can't be direct (empty: the public ones of iroh).
    pub relay: String,
    /// People by npub, with the names one gave them.
    pub contacts: Vec<Contact>,
    /// Largest file, room for all files of a session, and from what size on to ask.
    pub max_file_mb: u32,
    pub room_gb: u32,
    pub ask_mb: u32,
    /// Files others share go into the project's bin.
    pub to_bin: bool,
    /// The others see where one's pointer is over the arrangement.
    pub pointer: bool,
    /// Only plugins that everyone in the session has can be added.
    pub common_plugins: bool,
    /// Plugins that may read settings made by others (what the user said yes to).
    pub plugins: Vec<String>,
    /// Invitations that are no good any more, or were turned down (`live::invite_id`), and
    /// until when to remember that.
    pub over: Vec<(String, u64)>,
}

impl Default for MultiplayerSettings {
    fn default() -> Self {
        Self { name: String::new(), relay: String::new(), contacts: Vec::new(), max_file_mb: 2048, room_gb: 10, ask_mb: 200, to_bin: true, pointer: true, common_plugins: true, plugins: Vec::new(), over: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Contact {
    pub npub: String,
    pub name: String,
    /// Where they are found besides one's own relays, as their address said.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub relays: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NostrAccount {
    /// Names the key file (hex).
    pub id: String,
    /// The user's own label.
    pub name: String,
    pub npub: String,
    /// Its key is kept without a password.
    pub open: bool,
}

/// Plugin folders per format, set in Settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginPaths {
    pub vst2: Vec<PathBuf>,
    pub vst3: Vec<PathBuf>,
    pub clap: Vec<PathBuf>,
    pub lv2: Vec<PathBuf>,
    pub ladspa: Vec<PathBuf>,
    pub jsfx: Vec<PathBuf>,
}

impl PluginPaths {
    pub fn get(&self, f: crate::plugins::Format) -> &[PathBuf] {
        use crate::plugins::Format;
        match f {
            Format::Vst2 => &self.vst2,
            Format::Vst3 => &self.vst3,
            Format::Clap => &self.clap,
            Format::Lv2 => &self.lv2,
            Format::Ladspa => &self.ladspa,
            Format::Jsfx => &self.jsfx,
            Format::Builtin => &[],
        }
    }
    pub fn get_mut(&mut self, f: crate::plugins::Format) -> Option<&mut Vec<PathBuf>> {
        use crate::plugins::Format;
        match f {
            Format::Vst2 => Some(&mut self.vst2),
            Format::Vst3 => Some(&mut self.vst3),
            Format::Clap => Some(&mut self.clap),
            Format::Lv2 => Some(&mut self.lv2),
            Format::Ladspa => Some(&mut self.ladspa),
            Format::Jsfx => Some(&mut self.jsfx),
            Format::Builtin => None,
        }
    }
}

/// How the main window opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowMode {
    Fullscreen,
    #[default]
    Maximized,
    Window,
}

impl WindowMode {
    pub const ALL: [(WindowMode, &'static str); 3] = [(WindowMode::Fullscreen, "Fullscreen"), (WindowMode::Maximized, "Maximized"), (WindowMode::Window, "Window")];
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: crate::ui::theme::presets::ALL[0].name.into(),
            palette: Palette::default(),
            look: Look::default(),
            layout: Default::default(),
            debug: Default::default(),
            ui_scale: 1.0,
            window: WindowMode::default(),
            window_chosen: false,
            browser_dir: None,
            browser_places: Vec::new(),
            browser_autoplay: true,
            projects_dir: None,
            models_dir: None,
            uvr_dir: None,
            helper: None,
            transcribe_gpu: true,
            autosave: true,
            autosave_secs: 60,
            archive: Default::default(),
            note_names: OctaveConvention::FlStudio,
            computer_keyboard: true,
            follow: true,
            confirm_unsaved: true,
            finder_detect: Default::default(),
            finder_filter: Default::default(),
            finder_video: false,
            sample_labels: Vec::new(),
            load_any_plugin: false,
            plugin_paths: Default::default(),
            audio: Default::default(),
            nostr: Default::default(),
            multiplayer: Default::default(),
            midi: Default::default(),
            video_preview: Default::default(),
            new_track: Default::default(),
            film_row: crate::ui::film::ROW_H,
            video_scope: Default::default(),
            docked: None,
            hidden_formats: Vec::new(),
            mcp_live: false,
            video_gpu: true,
            video_hw_encode: true,
            video_proxies: true,
            tutorials: Default::default(),
            shortcuts: Default::default(),
        }
    }
}

static CURRENT: RwLock<Option<Settings>> = RwLock::new(None);

/// The current settings.
pub fn get() -> Settings {
    CURRENT.read().clone().unwrap_or_default()
}

/// Make `s` current (without saving).
pub fn set(s: Settings) {
    *CURRENT.write() = Some(s);
}

/// `$XDG_CONFIG_HOME/karvus` (`~/.config/karvus`, `%APPDATA%\karvus` on Windows).
pub fn config_dir() -> PathBuf {
    crate::platform::config_base().join("karvus")
}

pub fn path() -> PathBuf {
    config_dir().join("settings.json")
}

/// Load the saved settings (defaults if there are none or they don't parse) and make them
/// current.
pub fn load() -> Settings {
    let mut s: Settings = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    s.sanitize();
    set(s.clone());
    s
}

/// Save `s` and make it current.
pub fn save(s: &Settings) -> anyhow::Result<()> {
    set(s.clone());
    let p = path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    // write then rename, so a crash never leaves half a file
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

impl Settings {
    pub fn theme(&self) -> Theme {
        Theme { palette: self.palette, look: self.look.clone() }
    }
    pub fn set_theme(&mut self, name: &str, t: Theme) {
        self.theme = name.into();
        self.palette = t.palette;
        self.look = t.look;
    }
    pub fn sanitize(&mut self) {
        self.look.sanitize();
        self.layout.sanitize();
        if !self.window_chosen {
            self.window = WindowMode::default();
        }
        if !self.ui_scale.is_finite() {
            self.ui_scale = 1.0;
        }
        self.ui_scale = self.ui_scale.clamp(0.5, 2.5);
        self.autosave_secs = self.autosave_secs.clamp(10, 3600);
        let m = &mut self.multiplayer;
        m.max_file_mb = m.max_file_mb.clamp(1, 16384);
        m.room_gb = m.room_gb.clamp(1, 500);
        m.contacts.truncate(1000);
        m.plugins.truncate(2000);
        m.over.truncate(5000);
        if self.uvr_dir.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            self.uvr_dir = None;
        }
        if self.projects_dir.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            self.projects_dir = None;
        }
        if self.models_dir.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            self.models_dir = None;
        }
        if self.helper.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            self.helper = None;
        }
        for v in [&mut self.plugin_paths.vst2, &mut self.plugin_paths.vst3, &mut self.plugin_paths.clap] {
            v.retain(|p| !p.as_os_str().is_empty());
            v.dedup();
        }
        for v in [&mut self.nostr.relays, &mut self.nostr.servers] {
            for u in v.iter_mut() {
                *u = u.trim().trim_end_matches('/').to_string();
            }
            v.retain(|u| !u.is_empty());
            let mut seen = Vec::new();
            v.retain(|u| if seen.contains(u) { false } else { seen.push(u.clone()); true });
        }
        self.finder_detect.sanitize();
        self.finder_filter.sanitize();
        self.video_preview.sanitize();
        let r = crate::ui::film::ROW_RANGE;
        self.film_row = if self.film_row.is_finite() { self.film_row.clamp(*r.start(), *r.end()) } else { crate::ui::film::ROW_H };
    }
}

impl Settings {
    /// The folder to save a project in that has no file yet. None without one, or while it
    /// isn't there (a disk that is unplugged).
    pub fn projects_folder(&self) -> Option<&std::path::Path> {
        self.projects_dir.as_deref().filter(|d| d.is_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let mut s = Settings { ui_scale: 9.0, models_dir: Some(PathBuf::from("/x/models")), autosave_secs: 1, tutorials: Tutorials { on: false, seen: ["tour".to_string()].into() }, ..Default::default() };
        s.palette.accent = [1, 2, 3];
        s.look = crate::ui::theme::presets::find("Terminal").unwrap().theme().look;
        s.sanitize();
        assert_eq!((s.ui_scale, s.autosave_secs), (2.5, 10));
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        // older / partial files fill in the rest
        let partial: Settings = serde_json::from_str(r#"{"ui_scale": 1.25}"#).unwrap();
        assert_eq!((partial.ui_scale, partial.autosave, partial.palette), (1.25, true, Palette::default()));
        assert!(partial.tutorials.on && partial.tutorials.seen.is_empty());
    }

    #[test]
    fn projects_folder_has_to_be_there() {
        let here = std::env::temp_dir();
        let of = |d: Option<PathBuf>| {
            let mut s = Settings { projects_dir: d, ..Default::default() };
            s.sanitize();
            let s: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            s.projects_folder().map(|p| p.to_path_buf())
        };
        assert_eq!(of(None), None);
        assert_eq!(of(Some(PathBuf::new())), None);
        assert_eq!(of(Some(here.join("karvus-no-such-folder"))), None);
        assert_eq!(of(Some(here.clone())), Some(here));
    }
}
