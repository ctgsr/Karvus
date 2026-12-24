//! The DAW: project model, realtime engine, sampler instrument, project files.

pub mod autoclip;
pub mod automation;
pub mod chorus;
pub mod chorusbuild;
pub mod cleanup;
pub mod session;
pub mod edit;
pub mod engine;
pub mod exchange;
pub mod file;
pub mod filmedit;
pub mod flp;
pub mod meter;
pub mod midi_import;
pub mod notation;
pub mod notefn;
pub mod tempo;
pub mod stems;
pub mod transcribe;
pub mod project;
pub mod render;
pub mod renderpool;
pub mod sampler;
pub mod voicemod;
pub mod voicing;

use crate::audio::AudioBuf;
use crate::plugins::{self, PluginRef, BLOCK};
use engine::Engine;
use project::*;
use sampler::{prepare_source, SamplerRt};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// The master's key in `DawState::peaks` (track ids never reach it).
pub const MASTER_PEAK: u64 = u64::MAX;

/// The DAW's floating windows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Win {
    Instrument,
    Devices,
    PianoRoll,
    Patterns,
    Mixer,
    Automation,
    Video,
    Preview,
    Render,
    Session,
}

impl Win {
    pub const ALL: [Win; WIN_COUNT] = [Win::Instrument, Win::Devices, Win::PianoRoll, Win::Patterns, Win::Mixer, Win::Automation, Win::Video, Win::Preview, Win::Render, Win::Session];
    pub fn title(self) -> &'static str {
        match self {
            Win::Instrument => "Instrument",
            Win::Devices => "Devices",
            Win::PianoRoll => "Piano roll",
            Win::Patterns => "Patterns",
            Win::Mixer => "Mixer",
            Win::Automation => "Automation",
            Win::Video => "Video",
            Win::Preview => "Preview",
            Win::Render => "Render",
            Win::Session => "Session",
        }
    }
    /// Function key that shows / hides the window.
    /// The command that shows / hides the window (F4–F12 by default).
    pub fn cmd(self) -> crate::ui::shortcuts::Cmd {
        use crate::ui::shortcuts::Cmd::*;
        match self {
            Win::Instrument => WinInstrument,
            Win::Devices => WinDevices,
            Win::PianoRoll => WinPianoRoll,
            Win::Patterns => WinPatterns,
            Win::Mixer => WinMixer,
            Win::Automation => WinAutomation,
            Win::Video => WinVideo,
            Win::Preview => WinPreview,
            Win::Render => WinRender,
            Win::Session => WinSession,
        }
    }
}

pub const WIN_COUNT: usize = 10;

/// Where the panels are. A panel is either a floating window or a tab of the dock (the panel
/// along the bottom of the arrangement). `open` is for floating ones; the dock shows its `tab`
/// while `dock_open`. The one used last gets the keyboard (`focus`), and `raise` brings a
/// floating window to the front on the next frame.
pub struct Windows {
    pub open: [bool; WIN_COUNT],
    pub docked: [bool; WIN_COUNT],
    pub tab: Win,
    pub dock_open: bool,
    /// The dock fills the space of the arrangement.
    pub dock_max: bool,
    pub focus: Win,
    pub raise: Option<Win>,
}

impl Windows {
    /// The panels that start in the dock, and the dock's first tab.
    pub const DEFAULT_DOCKED: [Win; 7] = [Win::Devices, Win::Session, Win::PianoRoll, Win::Instrument, Win::Mixer, Win::Automation, Win::Video];

    pub fn new() -> Self {
        let mut w = Self { open: [false; WIN_COUNT], docked: [false; WIN_COUNT], tab: Win::Devices, dock_open: true, dock_max: false, focus: Win::Devices, raise: None };
        for d in Self::DEFAULT_DOCKED {
            w.docked[d as usize] = true;
        }
        w.open[Win::Preview as usize] = true;
        w
    }

    /// Whether a panel can go into the dock (the Render window is a dialog).
    /// The Render window and the video Preview always float.
    pub fn dockable(w: Win) -> bool {
        !matches!(w, Win::Render | Win::Preview)
    }

    pub fn is_docked(&self, w: Win) -> bool {
        self.docked[w as usize]
    }

    /// Whether a panel is on screen: its window is open, or it is the dock's tab.
    pub fn is_open(&self, w: Win) -> bool {
        if self.is_docked(w) {
            self.dock_open && self.tab == w
        } else {
            self.open[w as usize]
        }
    }

    /// Show a panel and give it the keyboard: open its window and bring it to the front, or
    /// open the dock on its tab.
    pub fn show(&mut self, w: Win) {
        if self.is_docked(w) {
            self.dock_open = true;
            self.tab = w;
        } else {
            self.open[w as usize] = true;
            self.raise = Some(w);
        }
        self.focus = w;
    }

    pub fn hide(&mut self, w: Win) {
        if self.is_docked(w) {
            if self.tab == w {
                self.dock_open = false;
            }
        } else {
            self.open[w as usize] = false;
        }
    }

    pub fn toggle(&mut self, w: Win) {
        if self.is_open(w) {
            self.hide(w);
        } else {
            self.show(w);
        }
    }

    /// The panels in the dock, in tab order.
    pub fn tabs(&self) -> Vec<Win> {
        Win::ALL.into_iter().filter(|w| self.is_docked(*w)).collect()
    }

    /// Move a floating window into the dock, as its shown tab.
    pub fn dock(&mut self, w: Win) {
        if !Self::dockable(w) {
            return;
        }
        self.docked[w as usize] = true;
        self.open[w as usize] = false;
        self.show(w);
    }

    /// Take a panel out of the dock into its own window. The dock shows another tab, or
    /// closes when it has none left.
    pub fn float(&mut self, w: Win) {
        if !self.is_docked(w) {
            return;
        }
        self.docked[w as usize] = false;
        if self.tab == w {
            match self.tabs().first() {
                Some(t) => self.tab = *t,
                None => self.dock_open = false,
            }
        }
        self.show(w);
    }

    /// The layout for the settings: the docked panels by name, then "-Name" for each panel
    /// that could dock but floats, so a panel added later starts where it belongs by default.
    pub fn docked_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.tabs().iter().map(|w| format!("{w:?}")).collect();
        v.extend(Win::ALL.into_iter().filter(|w| Self::dockable(*w) && !self.is_docked(*w)).map(|w| format!("-{w:?}")));
        v
    }

    /// Set the layout `docked_names` wrote. A panel it doesn't name takes its default place;
    /// older layouts (docked names only) float the panels they leave out, except the ones that
    /// came after them (`NEWER`).
    pub fn set_docked(&mut self, names: &[String]) {
        const NEWER: [Win; 1] = [Win::Session];
        let old = !names.iter().any(|n| n.starts_with('-'));
        for w in Win::ALL {
            let name = format!("{w:?}");
            let docked = if names.iter().any(|n| *n == name) {
                true
            } else if names.iter().any(|n| n.strip_prefix('-') == Some(name.as_str())) {
                false
            } else if old && !NEWER.contains(&w) {
                false
            } else {
                Self::DEFAULT_DOCKED.contains(&w)
            };
            self.docked[w as usize] = Self::dockable(w) && docked;
        }
        if !self.is_docked(self.tab) {
            match self.tabs().first() {
                Some(t) => self.tab = *t,
                None => self.dock_open = false,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum NoteDragKind {
    Move,
    ResizeRight,
    ResizeLeft,
    /// A note being drawn: dragging sets its length.
    Draw,
    /// Right-button drag deletes notes under the pointer.
    Erase,
}

#[derive(Clone)]
pub struct NoteDrag {
    pub kind: NoteDragKind,
    /// Beat / key where the button went down.
    pub start_beat: f64,
    pub start_key: f64,
    /// Notes being edited (index, original). The first one is the grabbed note.
    pub orig: Vec<(usize, Note)>,
    pub moved: bool,
    /// Ctrl-drag duplicate: note count before the copies were added.
    pub dup_from: Option<usize>,
}

/// Quick notation: notes typed as text (see `notation`).
#[derive(Clone, Debug, Default)]
pub struct Notation {
    pub text: String,
    /// Chord symbols instead of syllable digits.
    pub chords: bool,
    /// Where the next phrase goes, in beats from the clip start.
    pub at: f64,
    /// Key of syllable notes.
    pub key: u8,
    /// Chord octave shift.
    pub octave: i32,
    /// Where `'` starts inside a syllable (0..1).
    pub off: f32,
    pub error: Option<String>,
}

pub struct PianoRoll {
    pub view_beat: f64,
    pub px_per_beat: f32,
    /// Key shown at the top edge (float for smooth scroll).
    pub top_key: f32,
    pub key_h: f32,
    pub snap: f64,
    pub last_len: f64,
    pub last_vel: u8,
    /// Syllable of new notes (0 = the whole sample).
    pub syl: u8,
    /// Sub-sampler of new notes and of notes played live (0 = the main sample).
    pub sub: u8,
    /// New notes are slide notes.
    pub slide: bool,
    pub drag: Option<NoteDrag>,
    pub box_sel: Option<(egui::Pos2, egui::Pos2)>,
    pub sounding: Option<u8>,
    pub clipboard: Vec<Note>,
    /// Release time of a note auditioned with the arrow keys.
    pub key_release_at: Option<f64>,
    /// The pointer's beat in the clip, while it's over the grid (Ctrl+V pastes there).
    pub hover_beat: Option<f64>,
    /// The last note paste: (where it was asked for, where the next one goes).
    pub last_paste: Option<(f64, f64)>,
    /// The note tool being tried (previewed live), if any.
    pub tool: Option<NoteTool>,
    /// Each tool's last settings.
    pub tool_params: HashMap<&'static str, Vec<f32>>,
    /// The quick notation bar, when open.
    pub notation: Option<Notation>,
}

/// A note tool open in the piano roll: the clip's notes before it, so it can be previewed,
/// tweaked and cancelled.
pub struct NoteTool {
    pub f: notefn::NoteFn,
    pub params: Vec<f32>,
    pub clip: u64,
    pub original: Vec<Note>,
    pub preview: bool,
    /// What the clip holds now (to update only when something changed).
    pub shown: Option<(Vec<f32>, bool)>,
    /// The clip's length before it (time tools change it).
    pub len: f64,
    /// Other selected MIDI clips, which Apply transforms too when `also` is on.
    pub others: Vec<u64>,
    pub also: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ClipDragKind {
    Move,
    ResizeRight,
    ResizeLeft,
    /// The fade handles at the top corners of audio clips.
    FadeIn,
    FadeOut,
}

#[derive(Clone)]
pub struct ClipDrag {
    pub kind: ClipDragKind,
    pub clip: u64,
    pub grab_beat: f64,
    pub orig: Clip,
    pub moved: bool,
    /// The other selected clips moving along: (id, start when the drag began).
    pub group: Vec<(u64, f64)>,
    /// The track the clip was on when the drag began (a drop on a Session slot puts it back).
    pub track: u64,
}

/// A copied clip: the clip, its track, and its place relative to the other copied clips
/// (`row`: tracks below the top one, `offset`: beats after the first start).
#[derive(Clone)]
pub struct ClipCopy {
    pub clip: Clip,
    pub track: u64,
    pub row: usize,
    pub offset: f64,
}

pub struct SamplerJob {
    pub track: u64,
    pub slot: u64,
    /// Sub-sampler (0: the main one).
    pub sub: usize,
    pub key: String,
    pub result: Arc<SamplerRt>,
}

/// Whose video an edited video goes to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VideoTarget {
    /// (track, rack slot)
    Slot(u64, u64),
    /// (track, rack slot, sub-sampler from 1)
    Sub(u64, u64, usize),
    Clip(u64),
}

/// A video being cut to match a sample edited in the sample editor.
pub struct BakeJob {
    pub target: VideoTarget,
    pub rx: Receiver<Result<PathBuf, String>>,
}

/// A MIDI recording: notes from the MIDI inputs, in song beats.
pub struct MidiTake {
    pub start_beat: f64,
    pub tracks: Vec<u64>,
    /// Keys down: (key, start beat, velocity).
    held: Vec<(u8, f64, u8)>,
    notes: Vec<Note>,
}

/// Where a bounce takes a track's sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BounceFrom {
    /// After its inserts: the new track takes over its fader, pan, sends and group.
    #[default]
    Inserts,
    /// After its fader and pan, into the same group.
    Fader,
    /// Through its groups and the master effects (the track soloed), to the master.
    Mix,
}

impl BounceFrom {
    pub const ALL: [BounceFrom; 3] = [BounceFrom::Inserts, BounceFrom::Fader, BounceFrom::Mix];
    pub fn label(self) -> &'static str {
        match self {
            BounceFrom::Inserts => "After inserts",
            BounceFrom::Fader => "After fader",
            BounceFrom::Mix => "Through the mix",
        }
    }
}

/// A track being bounced in the background.
pub struct BounceJob {
    pub track: u64,
    pub from: BounceFrom,
    pub video_only: bool,
    pub rx: Receiver<AudioBuf>,
    pub progress: Arc<AtomicU32>,
}

/// A track being frozen in the background.
pub struct FreezeJob {
    pub track: u64,
    /// The `freeze_key` when it started.
    pub key: u64,
    pub rx: Receiver<AudioBuf>,
    pub progress: Arc<AtomicU32>,
}

/// The mixdown being rendered for the sample editor.
pub struct ExportJob {
    pub rx: Receiver<AudioBuf>,
    pub progress: Arc<AtomicU32>,
}

/// A copied effect: which plugin, its bypass / mix and its state.
#[derive(Clone)]
pub struct FxCopy {
    pub r: PluginRef,
    pub enabled: bool,
    pub mix: f32,
    pub state: Option<Vec<u8>>,
    pub params: Vec<f64>,
}

impl FxCopy {
    pub fn of(s: &PluginSlot) -> Self {
        let mut p = s.plugin.lock();
        let state = p.save_state();
        let params = (0..p.param_count()).filter_map(|i| p.param_info(i).map(|x| x.value)).collect();
        Self { r: s.r.clone(), enabled: s.enabled, mix: s.mix, state, params }
    }

    /// Give a freshly loaded instance this copy's settings (like loading a project).
    pub fn apply(&self, slot: &mut PluginSlot) {
        slot.enabled = self.enabled;
        slot.mix = self.mix;
        let mut p = slot.plugin.lock();
        let restored = self.state.as_ref().is_some_and(|d| p.load_state(d));
        if !restored {
            for (i, v) in self.params.iter().enumerate() {
                p.set_param(i, *v);
            }
        }
    }
}

/// What the inspector panel shows.
#[derive(Default)]
pub struct InspectorUi {
    /// The inspector panel is shown.
    pub open: bool,
    /// The browser panel is shown.
    pub browser: bool,
    /// The Clip section is unfolded (selecting "Clip effects…" opens it).
    pub show_clip: bool,
    /// Filter text of the project bin.
    pub bin_filter: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrowserTab {
    Files,
    Bin,
    Plugins,
}

/// Audio being recorded from the input.
pub struct Recording {
    pub start_beat: f64,
    /// The input's sample rate.
    pub rate: u32,
    /// Stereo, interleaved.
    pub data: Vec<f32>,
}

pub struct DawState {
    pub project: Project,
    /// `file::fingerprint` of the project as last saved / opened (0: never saved).
    pub saved: u64,
    /// Autosave of this process (None: off, e.g. in tests and command-line tools).
    pub autosave: Option<file::Autosave>,
    /// A recovered autosave, removed once this project is saved or autosaved.
    pub recovered: Option<PathBuf>,
    pub engine: Engine,
    /// The audio device settings the engine was opened with.
    pub audio_applied: crate::audio_dev::AudioSettings,
    pub snap_dirty: bool,
    /// Notes changed under a held mouse button: samplers that fit the notes are asked for the
    /// new lengths once it's up.
    fit_later: bool,
    /// The video preview's snapshot, reused while nothing changes (see `video_snap`).
    video_snap: Option<(Arc<crate::video::snap::VideoSnap>, std::time::Instant)>,
    /// The song's sound as last listened to, for effects that draw it.
    pub song_sound: Option<Arc<crate::video::sound::SongSound>>,
    listen_job: Option<Receiver<crate::video::sound::SongSound>>,
    /// What is followed in a video now.
    pub tracking: Option<filmedit::TrackJob>,
    /// A clip being looked at for its effects, what comes next (since when), and the last check.
    pub study: Option<filmedit::StudyJob>,
    pub(crate) study_next: Option<(u64, std::time::Instant)>,
    pub(crate) study_checked: Option<std::time::Instant>,
    pub selected_track: Option<u64>,
    pub selected_clip: Option<u64>,
    pub windows: Windows,
    // arrangement view
    pub view_beat: f64,
    pub px_per_beat: f32,
    pub scroll_y: f32,
    pub snap: f64,
    pub clip_drag: Option<ClipDrag>,
    pub loop_drag: Option<f64>,
    pub follow: bool,
    /// Show the tempo lane (it also shows while the song has tempo changes).
    pub tempo_lane: bool,
    pub tempo_ui: crate::ui::daw::arrange::TempoUi,
    pub pr: PianoRoll,
    pub meters: HashMap<u64, [f32; 2]>,
    pub master_meter: [f32; 2],
    /// Peak markers and held maxima per track (`MASTER_PEAK`: the master).
    pub peaks: HashMap<u64, meter::PeakMeter>,
    meter_at: std::time::Instant,
    pub plugin_filter: String,
    /// FX shown in the mixer's editor panel: (track or None = master, fx id).
    pub fx_sel: Option<(Option<u64>, u64)>,
    /// Copied effects (one or a whole chain), pasted as new instances with the same state.
    pub fx_clipboard: Vec<FxCopy>,
    pub sampler_tx: Sender<SamplerJob>,
    pub sampler_rx: Receiver<SamplerJob>,
    pub export: Option<ExportJob>,
    /// A project of another DAW being opened (by the app, which has the plugin list) or written.
    pub exchange_open: Option<exchange::OpenJob>,
    pub exchange_save: Option<exchange::write::SaveJob>,
    pub freeze: Option<FreezeJob>,
    pub bounce: Option<BounceJob>,
    /// The bounce menu's choices: where from, and make the source video only.
    pub bounce_opts: (BounceFrom, bool),
    /// The browser's Files tab.
    pub files: crate::ui::daw::files::FilesUi,
    /// The sound in the browser's preview panel.
    pub audition: crate::ui::daw::audition::Audition,
    /// The side panels: the inspector (left) and the browser (right).
    pub inspector: InspectorUi,
    pub browser_tab: BrowserTab,
    /// DSP load shown in the status bar (smoothed).
    pub dsp_load: f32,
    pub play_start: u64,
    /// A recording in progress.
    pub recording: Option<Recording>,
    /// MIDI being recorded onto the armed instrument tracks.
    pub midi_take: Option<MidiTake>,
    /// MIDI learn: the next controller moved maps to this.
    pub learning: Option<automation::Target>,
    pub kb_octave: i32,
    pub held_live: Vec<(u64, u8)>,
    /// Undo / redo: whole-project states (see `checkpoint`).
    pub undo: Vec<UndoState>,
    pub redo: Vec<UndoState>,
    /// The state at the last checkpoint and its edit fingerprint (None: take it at the next).
    undo_base: Option<(UndoState, u64)>,
    /// An input happened that may have finished an edit: checkpoint once the pointer is up.
    pub commit_pending: bool,
    pub renaming: Option<(u64, String)>,
    pub ctx_clip: Option<u64>,
    pub status: Option<String>,
    /// Removed plugins wait here until the audio thread has let go of them, so they are
    /// always destroyed on the UI thread.
    pub graveyard: Vec<plugins::SharedPlugin>,
    /// Decoded video, shared by the preview and exports.
    pub video_cache: Arc<crate::video::media::VideoCache>,
    /// The render (Render window) running in the background, and the last one's result.
    pub render: Option<render::Job>,
    pub last_render: Option<Result<PathBuf, String>>,
    /// The last render's loudness (and normalising gain).
    pub last_render_report: Option<String>,
    /// Strip silence settings, and the names typed for a new track template / snapshot.
    pub strip: edit::StripSilence,
    pub template_name: String,
    pub snapshot_name: String,
    /// Videos being cut for samples sent back from the sample editor.
    pub bakes: Vec<BakeJob>,
    /// File > Clean up project: what could go (open while Some).
    pub cleanup: Option<Vec<cleanup::Item>>,
    /// Session clips playing and queued (not saved).
    pub launcher: session::Launcher,
    /// Where the Session panel drew its slots (egui pass, then (rect, track, row)): the
    /// arrangement drops dragged clips there.
    pub session_slots: (u64, Vec<(egui::Rect, u64, usize)>),
    pub video: VideoUi,
    pub auto_ui: crate::ui::daw::automation::AutoUi,
    /// The "Convert to MIDI" window.
    pub transcribe: crate::ui::daw::transcribe::TranscribeUi,
    pub stems: crate::ui::daw::stems::StemsUi,
    /// Separate stems on the GPU (starts as Settings say).
    pub stems_gpu: bool,
    /// The Chorus builder window.
    pub chorus: crate::ui::daw::chorus::ChorusUi,
    pub share: crate::ui::daw::share::ShareUi,
    /// The Video mode's selection, tool and drag.
    pub film_ui: crate::ui::film::FilmUi,
    /// Pattern copied in the Patterns window.
    pub pattern_clipboard: Option<u64>,
    /// Clip copied in the arrangement (Ctrl+C).
    /// Copied clips (Ctrl+C in the arrangement), with where they were relative to each other.
    pub clip_clipboard: Vec<ClipCopy>,
    /// More selected clips (Shift+click, Ctrl+drag a box, Ctrl+A); `selected_clip` is the one
    /// the piano roll and menus act on.
    pub clip_sel: Vec<u64>,
    /// Where the pointer is over the arrangement (beat, track), for pasting there.
    pub arrange_hover: Option<(f64, Option<u64>)>,
    /// The last paste: (where it was asked for, its track, where the next one goes).
    pub last_paste: Option<(f64, Option<u64>, f64)>,
    /// A Ctrl+drag box in the arrangement: (start, now, add to the selection).
    pub clip_box: Option<(egui::Pos2, egui::Pos2, bool)>,
    pub pattern_filter: String,
    pub pattern_rename: Option<(u64, String)>,
}

/// Drag payload: a pattern dragged from the Patterns window onto the arrangement.
#[derive(Clone, Copy)]
pub struct PatternDrag(pub u64);

/// One pattern: the MIDI clips sharing a pattern id.
#[derive(Clone)]
pub struct PatternInfo {
    pub id: u64,
    pub name: String,
    /// Track of its first copy.
    pub track: u64,
    pub color: usize,
    pub notes: Vec<Note>,
    pub len: f64,
    /// Copies in the arrangement.
    pub count: usize,
    pub first_clip: u64,
}

/// UI state of the video preview and editors.
/// One step of the undo history.
#[derive(Clone)]
pub struct UndoState {
    project: Project,
    /// Built-in devices' parameter values (they live outside the project model).
    builtin: Vec<(Arc<crate::plugins::builtin::Shared>, Vec<f32>)>,
}

fn all_plugins(p: &Project) -> Vec<plugins::SharedPlugin> {
    let mut v = Vec::new();
    for t in &p.tracks {
        for i in &t.instruments {
            if let InstKind::Plugin(s) = &i.kind {
                v.push(s.plugin.clone());
            }
        }
        v.extend(t.fx.iter().map(|f| f.plugin.clone()));
        v.extend(t.clips.iter().flat_map(|c| c.fx.iter().map(|f| f.plugin.clone())));
    }
    v.extend(p.master_fx.iter().map(|f| f.plugin.clone()));
    v
}

fn plugin_ptrs(p: &Project) -> Vec<usize> {
    all_plugins(p).iter().map(|x| Arc::as_ptr(x) as *const () as usize).collect()
}

pub struct VideoUi {
    pub tex: Option<egui::TextureHandle>,
    /// The scope drawn over the preview.
    pub scope_tex: Option<egui::TextureHandle>,
    pub frame: Option<crate::video::media::Image>,
    /// Scene shown in the layout editor.
    pub scene: Option<u64>,
    /// Track placed by dragging over the layout grid.
    pub paint: Option<u64>,
    /// Dragging over the layout grid erases instead.
    pub eraser: bool,
    /// Page of the video editor when it is too narrow for its three columns.
    pub page: usize,
    /// Layout grid drag: first cell.
    pub grid_drag: Option<(u32, u32)>,
    /// Layer of the scene being edited: None = the base grid, Some(i) = sub-scene i.
    pub layer: Option<usize>,
    /// A copied scene or sub-scene.
    pub clipboard: Option<SceneCopy>,
    /// Cell (index into the edited grid's slots) whose lens / roam settings are open.
    pub cell_open: Option<usize>,
    /// Scene lane: the cue being dragged and the offset from the pointer, in beats.
    pub cue_drag: Option<(u64, f64)>,
    /// Scene lane: the cue its right-click menu is for.
    pub cue_menu: Option<u64>,
}

/// What a scene copy holds.
#[derive(Clone, Debug)]
pub enum SceneItem {
    Scene(crate::video::model::Scene),
    Layer(crate::video::model::SubScene),
}

/// A copied scene or sub-scene, with the names of the tracks it shows (to find them again
/// after opening another project).
#[derive(Clone, Debug)]
pub struct SceneCopy {
    pub item: SceneItem,
    pub tracks: Vec<(u64, String)>,
}

/// Where a pasted scene / sub-scene goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScenePaste {
    /// A scene of its own, after the selected one.
    NewScene,
    /// On top of the selected scene, as sub-scenes.
    Layers,
    /// In place of the selected scene (or the selected sub-scene).
    Replace,
}

impl DawState {
    pub fn new() -> Self {
        let (sampler_tx, sampler_rx) = channel();
        let mut d = DawState {
            project: Project::default(),
            saved: 0,
            autosave: None,
            recovered: None,
            engine: Engine::new(),
            audio_applied: crate::settings::get().audio,
            snap_dirty: true,
            fit_later: false,
            video_snap: None,
            song_sound: None,
            listen_job: None,
            tracking: None,
            study: None,
            study_next: None,
            study_checked: None,
            selected_track: None,
            selected_clip: None,
            windows: Windows::new(),
            view_beat: 0.0,
            px_per_beat: 28.0,
            scroll_y: 0.0,
            snap: 1.0,
            clip_drag: None,
            loop_drag: None,
            follow: true,
            tempo_lane: false,
            tempo_ui: Default::default(),
            pr: PianoRoll {
                view_beat: 0.0,
                px_per_beat: 80.0,
                top_key: 84.0,
                key_h: 14.0,
                snap: 0.25,
                last_len: 1.0,
                last_vel: 100,
                syl: 0,
                sub: 0,
                slide: false,
                drag: None,
                box_sel: None,
                sounding: None,
                clipboard: Vec::new(),
                key_release_at: None,
                hover_beat: None,
                last_paste: None,
                tool: None,
                tool_params: HashMap::new(),
                notation: None,
            },
            meters: HashMap::new(),
            master_meter: [0.0; 2],
            peaks: HashMap::new(),
            meter_at: std::time::Instant::now(),
            plugin_filter: String::new(),
            fx_sel: None,
            fx_clipboard: Vec::new(),
            sampler_tx,
            sampler_rx,
            export: None,
            exchange_open: None,
            exchange_save: None,
            freeze: None,
            bounce: None,
            bounce_opts: (BounceFrom::Inserts, true),
            files: crate::ui::daw::files::FilesUi::new(),
            audition: Default::default(),
            inspector: InspectorUi { open: true, browser: true, show_clip: true, ..Default::default() },
            browser_tab: BrowserTab::Files,
            dsp_load: 0.0,
            play_start: 0,
            recording: None,
            midi_take: None,
            learning: None,
            kb_octave: 0,
            held_live: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            undo_base: None,
            commit_pending: false,
            renaming: None,
            ctx_clip: None,
            status: None,
            graveyard: Vec::new(),
            video_cache: Default::default(),
            render: None,
            last_render: None,
            last_render_report: None,
            strip: Default::default(),
            template_name: String::new(),
            snapshot_name: String::new(),
            bakes: Vec::new(),
            cleanup: None,
            launcher: Default::default(),
            session_slots: (0, Vec::new()),
            auto_ui: Default::default(),
            transcribe: Default::default(),
            stems: Default::default(),
            stems_gpu: crate::settings::get().transcribe_gpu,
            chorus: Default::default(),
            share: Default::default(),
            film_ui: Default::default(),
            pattern_clipboard: None,
            clip_clipboard: Vec::new(),
            clip_sel: Vec::new(),
            arrange_hover: None,
            last_paste: None,
            clip_box: None,
            pattern_filter: String::new(),
            pattern_rename: None,
            video: VideoUi { tex: None, scope_tex: None, frame: None, scene: None, paint: None, eraser: false, page: 0, grid_drag: None, layer: None, clipboard: None, cell_open: None, cue_drag: None, cue_menu: None },
        };
        d.new_project();
        if let Some(names) = crate::settings::get().docked {
            d.windows.set_docked(&names);
        }
        // GUI checks: KARVUS_WINDOWS=Video,Preview opens those windows instead
        if let Ok(list) = std::env::var("KARVUS_WINDOWS") {
            d.windows.open = [false; WIN_COUNT];
            d.windows.dock_open = false;
            for name in list.split(',') {
                if let Some(w) = Win::ALL.iter().find(|w| w.title().eq_ignore_ascii_case(name.trim()) || format!("{w:?}").eq_ignore_ascii_case(name.trim())) {
                    d.show(*w);
                }
            }
        }
        d
    }

    pub fn is_open(&self, w: Win) -> bool {
        self.windows.is_open(w)
    }

    /// Show a panel (its window, or its dock tab) and give it the keyboard.
    pub fn show(&mut self, w: Win) {
        self.windows.show(w);
    }

    pub fn toggle(&mut self, w: Win) {
        self.windows.toggle(w);
    }

    pub fn sr(&self) -> f64 {
        self.engine.sample_rate() as f64
    }

    /// Song sample position of a beat (through the tempo map).
    pub fn beat_to_sample(&self, beat: f64) -> f64 {
        self.project.beats_to_secs(beat.max(0.0)) * self.sr()
    }

    /// Beats from the start of the song at a sample position.
    pub fn sample_to_beat(&self, s: f64) -> f64 {
        if self.project.tempo_map.points.is_empty() { s / self.sr() * self.project.bpm.max(1.0) / 60.0 } else { self.project.tempo().beat(s / self.sr()) }
    }

    pub fn new_project(&mut self) {
        self.engine.shared.stop();
        self.engine.shared.seek(0);
        // drop plugins after the engine forgets them
        self.engine.shared.set_snap(Snap::default());
        let old = std::mem::take(&mut self.project);
        self.bury_project(old);
        let t = self.project.add_track(TrackKind::Instrument, "Sampler 1");
        self.project.add_track(TrackKind::Audio, "Audio 1");
        self.selected_track = Some(t);
        self.selected_clip = None;
        self.clear_history();
        self.snap_dirty = true;
        self.forget_unused_video();
        self.mark_saved();
    }

    /// The project as it is now counts as saved.
    pub fn mark_saved(&mut self) {
        self.saved = file::fingerprint(self);
        if let Some(a) = &mut self.autosave {
            a.remove();
        }
        if let Some(p) = self.recovered.take() {
            file::remove_autosave(&p);
        }
    }

    /// Every minute, while the project has unsaved changes, save a copy where a crash
    /// can't lose it (`file::autosave_dir`). `idle`: no drag in progress.
    pub fn tick_autosave(&mut self, idle: bool) {
        let prefs = crate::settings::get();
        let every = std::time::Duration::from_secs(prefs.autosave_secs.max(10) as u64);
        let Some(mut a) = self.autosave.take() else { return };
        if prefs.autosave && idle && !a.busy() && a.last_time.elapsed() >= every && self.render.is_none() && self.export.is_none() {
            a.last_time = std::time::Instant::now();
            let fp = file::fingerprint(self);
            if fp == self.saved {
                if a.exists() {
                    a.remove();
                }
            } else if fp != a.last_fp {
                match a.save(self) {
                    Ok(()) => {
                        a.last_fp = fp;
                        if let Some(p) = self.recovered.take() {
                            file::remove_autosave(&p);
                        }
                    }
                    Err(e) => self.status = Some(format!("Autosave failed: {e:#}")),
                }
            }
        }
        self.autosave = Some(a);
    }

    /// Changed since it was last saved or opened (a fresh empty project is unchanged).
    pub fn unsaved(&self) -> bool {
        file::fingerprint(self) != self.saved
    }

    /// The project's video snapshot for the preview. Built once and reused until
    /// `invalidate_video` (any input, an audio change, an MCP call) or 250 ms pass, so
    /// playback doesn't rebuild every note's event each frame. Exports build their own.
    pub fn video_snap(&mut self) -> Arc<crate::video::snap::VideoSnap> {
        match &self.video_snap {
            Some((s, at)) if at.elapsed() < std::time::Duration::from_millis(250) => s.clone(),
            _ => {
                let s = Arc::new(crate::video::snap::VideoSnap { sound: self.song_sound.clone(), ..crate::video::snap::VideoSnap::build(&self.project) });
                self.video_snap = Some((s.clone(), std::time::Instant::now()));
                s
            }
        }
    }

    /// The project may have changed: the next `video_snap` builds a new one.
    pub fn invalidate_video(&mut self) {
        self.video_snap = None;
    }

    /// Stop decoding (and free) video files the project no longer uses.
    pub fn forget_unused_video(&self) {
        self.video_cache.retain_paths(&crate::video::snap::VideoSnap::build(&self.project).paths());
    }

    // ------------------------------------------------------------------ transport

    pub fn play(&mut self) {
        self.play_start = self.engine.shared.position();
        self.engine.shared.play();
    }

    /// A marker at `beat` (named "Marker n"). Returns its id.
    pub fn add_marker(&mut self, beat: f64) -> u64 {
        self.push_undo();
        let id = self.project.new_id();
        let n = self.project.markers.len() + 1;
        self.project.markers.push(project::Marker { id, beat: beat.max(0.0), name: format!("Marker {n}") });
        self.project.markers.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        self.status = Some(format!("Marker {n} (Ctrl+M adds one at the playhead; right-click it on the ruler to rename)"));
        id
    }

    /// Start a MIDI take on the armed instrument tracks (false: none is armed).
    pub fn start_midi_take(&mut self, beat: f64) -> bool {
        let tracks: Vec<u64> = self.project.tracks.iter().filter(|t| t.armed && t.kind == TrackKind::Instrument && t.frozen.is_none()).map(|t| t.id).collect();
        if tracks.is_empty() {
            return false;
        }
        self.midi_take = Some(MidiTake { start_beat: beat, tracks, held: Vec::new(), notes: Vec::new() });
        true
    }

    /// A MIDI message at song beat `beat` into the take.
    pub fn take_midi(&mut self, beat: f64, m: crate::midi_in::MidiMsg) {
        use crate::midi_in::MidiMsg;
        let Some(t) = &mut self.midi_take else { return };
        let close = |t: &mut MidiTake, key: u8, end: f64| {
            if let Some(i) = t.held.iter().position(|h| h.0 == key) {
                let (key, start, vel) = t.held.remove(i);
                t.notes.push(Note { key, start, len: (end - start).max(1.0 / 64.0), vel, ..Default::default() });
            }
        };
        match m {
            MidiMsg::NoteOn { key, vel } => {
                close(t, key, beat);
                t.held.push((key, beat, vel));
            }
            MidiMsg::NoteOff { key } => close(t, key, beat),
            _ => {}
        }
    }

    /// End the take at `end`: held notes end there, and the notes become a clip on each
    /// armed track, from the bar the take started in to the bar line after the last note.
    pub fn finish_midi_take(&mut self, end: f64) {
        let Some(mut t) = self.midi_take.take() else { return };
        for (key, start, vel) in std::mem::take(&mut t.held) {
            t.notes.push(Note { key, start, len: (end - start).max(1.0 / 64.0), vel, ..Default::default() });
        }
        if t.notes.is_empty() {
            return;
        }
        let tempo = self.project.tempo();
        let first = t.notes.iter().map(|n| n.start).fold(t.start_beat, f64::min);
        let last = t.notes.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
        let a = tempo.bar_at(first).1;
        let (lb, ls) = tempo.bar_at(last);
        let b = if last - ls > 1e-9 { tempo.bar_start(lb + 1) } else { ls };
        self.push_undo();
        let k = self.project.tracks.iter().flat_map(|t| t.clips.iter()).filter(|c| c.name.starts_with("Recording")).count() + 1;
        let mut notes: Vec<Note> = t.notes.iter().map(|n| Note { start: n.start - a, ..*n }).collect();
        notes.sort_by(|x, y| x.start.total_cmp(&y.start));
        let mut ids = Vec::new();
        for tid in t.tracks {
            let (id, pattern) = (self.project.new_id(), self.project.new_id());
            if let Some(tr) = self.project.track_mut(tid) {
                tr.clips.push(Clip { id, name: format!("Recording {k}"), start: a, len: (b - a).max(1.0), data: ClipData::Midi(notes.clone()), muted: false, pattern, ..Default::default() });
                ids.push(id);
            }
        }
        self.select_clips(ids);
        self.status = Some(format!("Recorded {} notes", notes.len()));
        self.snap_dirty = true;
    }

    /// Start recording: MIDI onto the armed instrument tracks, the audio input onto the armed
    /// audio track (or a new one), and play.
    pub fn record(&mut self) {
        if self.recording.is_some() || self.midi_take.is_some() {
            self.finish_recording();
            return;
        }
        let midi = self.start_midi_take(self.position_beats());
        let audio_armed = self.project.tracks.iter().any(|t| t.armed && t.kind == TrackKind::Audio);
        if midi && !audio_armed {
            if !self.engine.shared.is_playing() {
                self.play();
            }
            self.status = Some("Recording MIDI…".into());
            return;
        }
        match self.engine.open_input() {
            Ok(rate) => {
                let s = &self.engine.shared;
                s.rec_buf.lock().clear();
                s.rec_on.store(true, std::sync::atomic::Ordering::Relaxed);
                self.recording = Some(Recording { start_beat: self.position_beats(), rate, data: Vec::new() });
                if !self.engine.shared.is_playing() {
                    self.play();
                }
                self.status = Some("Recording…".into());
            }
            Err(e) => self.status = Some(format!("Can't record: {e:#} (Settings > Audio devices)")),
        }
    }

    fn drain_recording(&mut self) {
        if let Some(r) = &mut self.recording {
            let mut b = self.engine.shared.rec_buf.lock();
            r.data.extend_from_slice(&b);
            b.clear();
        }
    }

    /// Stop recording: the take becomes an audio clip where recording started.
    pub fn finish_recording(&mut self) {
        if self.midi_take.is_some() {
            self.finish_midi_take(self.position_beats());
        }
        self.engine.shared.rec_on.store(false, std::sync::atomic::Ordering::Relaxed);
        self.drain_recording();
        let Some(r) = self.recording.take() else { return };
        let n = r.data.len() / 2;
        if n < 64 {
            self.status = Some("Nothing was recorded".into());
            return;
        }
        let mut buf = AudioBuf::new(2, n, r.rate);
        for i in 0..n {
            buf.channels[0][i] = r.data[2 * i];
            buf.channels[1][i] = r.data[2 * i + 1];
        }
        let buf = self.at_engine_rate(Arc::new(buf));
        let armed = self.project.tracks.iter().find(|t| t.armed && t.kind == TrackKind::Audio).map(|t| t.id);
        let track = armed.or(self.selected_track.filter(|t| self.project.track(*t).is_some_and(|t| t.kind == TrackKind::Audio)));
        let k = self.project.tracks.iter().flat_map(|t| t.clips.iter()).filter(|c| c.name.starts_with("Recording")).count() + 1;
        let id = self.add_audio_clip(track, r.start_beat, buf, &format!("Recording {k}"), None);
        self.select_clips(vec![id]);
        self.status = Some(format!("Recorded {:.1} s", n as f64 / r.rate as f64));
    }

    pub fn stop(&mut self) {
        self.finish_recording();
        let s = &self.engine.shared;
        if s.is_playing() {
            s.stop();
            s.seek(self.play_start);
        } else {
            s.stop();
            s.seek(0);
            self.play_start = 0;
        }
    }

    pub fn toggle_play(&mut self) {
        if self.recording.is_some() {
            self.stop();
        } else if self.engine.shared.is_playing() {
            self.stop();
        } else {
            self.play();
        }
    }

    pub fn seek_beat(&mut self, beat: f64) {
        let pos = self.beat_to_sample(beat) as u64;
        self.engine.shared.seek(pos);
        self.play_start = pos;
    }

    pub fn position_beats(&self) -> f64 {
        self.sample_to_beat(self.engine.shared.position() as f64)
    }

    // ------------------------------------------------------------------ undo (everything)
    //
    // Each undo step is a copy of the whole project (clips share their audio, plugin slots
    // share the plugin instance) plus the values of built-in devices. `checkpoint` compares
    // the project with the last checkpoint (`file::edit_fingerprint`) and, if it changed,
    // pushes the old state: the app calls it after each finished gesture, so one drag or
    // one typed name is one step. Plugins' own internal state isn't undone.

    fn undo_state(&self) -> UndoState {
        let mut builtin = Vec::new();
        for t in &self.project.tracks {
            let slots = t.instruments.iter().filter_map(|i| match &i.kind {
                InstKind::Plugin(p) => Some(p),
                _ => None,
            });
            for p in slots.chain(&t.fx).chain(t.clips.iter().flat_map(|c| c.fx.iter())) {
                if let Some(sh) = &p.builtin {
                    builtin.push((sh.clone(), sh.values()));
                }
            }
        }
        for p in &self.project.master_fx {
            if let Some(sh) = &p.builtin {
                builtin.push((sh.clone(), sh.values()));
            }
        }
        UndoState { project: self.project.clone(), builtin }
    }

    /// Fingerprint for the history: the project plus the built-in devices' values.
    fn edit_fp(&self, st: &UndoState) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        file::edit_fingerprint(self).hash(&mut h);
        for (sh, v) in &st.builtin {
            (Arc::as_ptr(sh) as usize).hash(&mut h);
            for x in v {
                x.to_bits().hash(&mut h);
            }
        }
        h.finish()
    }

    /// Record an undo step if the project changed since the last checkpoint.
    pub fn checkpoint(&mut self) {
        let cur = self.undo_state();
        let fp = self.edit_fp(&cur);
        match self.undo_base.take() {
            Some((base, bfp)) if bfp != fp => {
                self.undo.push(base);
                if self.undo.len() > 100 {
                    self.undo.remove(0);
                }
                self.redo.clear();
            }
            _ => {}
        }
        self.undo_base = Some((cur, fp));
    }

    /// Before an edit: make sure what came before is its own step. (The edit itself is
    /// recorded by the next checkpoint.)
    pub fn push_undo(&mut self) {
        self.checkpoint();
    }

    /// Forget the history (a new or opened project).
    pub fn clear_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.undo_base = None;
        self.commit_pending = false;
        // copied film clips name sounds of the project they came from
        let row_h = self.film_ui.row_h;
        self.film_ui = Default::default();
        self.film_ui.row_h = row_h;
        self.song_sound = None;
        self.listen_job = None;
        self.stop_tracking();
    }

    fn restore(&mut self, s: UndoState) {
        let UndoState { project: mut p, builtin } = s;
        // keep what isn't part of the edit history
        p.path = self.project.path.clone();
        p.name = self.project.name.clone();
        p.video.film.enter(self.project.video.film.inside);
        // samplers: reuse a current render made for the same settings, never wait for a
        // rebuild that belonged to the old state
        let mut renders: HashMap<(u64, usize), Arc<SamplerRt>> = HashMap::new();
        for t in &self.project.tracks {
            for i in &t.instruments {
                let Some(s) = i.sampler() else { continue };
                for u in 0..=s.subs.len() {
                    if let Some(rt) = s.unit(u).and_then(|s| s.rt.clone()) {
                        renders.insert((i.id, u), rt);
                    }
                }
            }
        }
        for t in p.tracks.iter_mut() {
            for i in t.instruments.iter_mut() {
                let id = i.id;
                if let Some(main) = i.sampler_mut() {
                    for u in 0..=main.subs.len() {
                        let Some(s) = main.unit_mut(u) else { continue };
                        s.building = None;
                        if let Some(rt) = renders.get(&(id, u)).filter(|r| r.key == s.settings.render_key()) {
                            s.rt = Some(rt.clone());
                        }
                    }
                }
            }
        }
        // plugins that go away: close their editors, and let the graveyard drop them later
        let keep: std::collections::HashSet<usize> = plugin_ptrs(&p).into_iter().collect();
        let old = std::mem::replace(&mut self.project, p);
        self.engine.shared.set_snap(self.live_snapshot());
        let gone: Vec<plugins::SharedPlugin> = all_plugins(&old).into_iter().filter(|x| !keep.contains(&(Arc::as_ptr(x) as *const () as usize))).collect();
        drop(old);
        for g in gone {
            self.bury(g);
        }
        for (sh, v) in builtin {
            for (i, x) in v.into_iter().enumerate() {
                sh.set(i, x);
            }
        }
        // selections that point at things that no longer exist
        if self.selected_track.is_some_and(|t| self.project.track(t).is_none()) {
            self.selected_track = self.project.tracks.first().map(|t| t.id);
        }
        if self.selected_clip.is_some_and(|c| !self.project.tracks.iter().any(|t| t.clips.iter().any(|x| x.id == c))) {
            self.selected_clip = None;
        }
        if self.video.scene.is_some_and(|s| self.project.video.scene(s).is_none()) {
            self.video.scene = None;
            self.video.layer = None;
        }
        self.snap_dirty = true;
        let st = self.undo_state();
        let fp = self.edit_fp(&st);
        self.undo_base = Some((st, fp));
    }

    pub fn undo(&mut self) {
        self.checkpoint();
        if let Some(s) = self.undo.pop() {
            let cur = self.undo_state();
            self.redo.push(cur);
            self.restore(s);
        }
    }

    pub fn redo(&mut self) {
        self.checkpoint();
        if let Some(s) = self.redo.pop() {
            let cur = self.undo_state();
            self.undo.push(cur);
            self.restore(s);
        }
    }

    // ------------------------------------------------------------------ tracks & clips

    pub fn add_track(&mut self, kind: TrackKind) -> u64 {
        let n = self.project.tracks.iter().filter(|t| t.kind == kind).count() + 1;
        let name = match kind {
            TrackKind::Audio => format!("Audio {n}"),
            TrackKind::Instrument => format!("Sampler {n}"),
            TrackKind::Group => format!("Group {n}"),
        };
        let id = self.project.add_track(kind, &name);
        self.selected_track = Some(id);
        self.snap_dirty = true;
        id
    }

    /// Move track `id` next to track `anchor`: before it, or after it with `after`.
    pub fn move_track(&mut self, id: u64, anchor: u64, after: bool) {
        let tracks = &mut self.project.tracks;
        if id == anchor {
            return;
        }
        let Some(i) = tracks.iter().position(|t| t.id == id) else { return };
        let t = tracks.remove(i);
        let j = tracks.iter().position(|t| t.id == anchor).map(|j| j + after as usize).unwrap_or(tracks.len());
        tracks.insert(j, t);
        self.snap_dirty = true;
    }

    /// Put `ids` in a new group track, placed where the first of them was (in the group they
    /// shared, if any). Returns the group.
    pub fn group_tracks(&mut self, ids: &[u64]) -> Option<u64> {
        let first = self.project.tracks.iter().position(|t| ids.contains(&t.id))?;
        let first_id = self.project.tracks[first].id;
        let outer = self.project.parent_of(first_id);
        self.push_undo();
        let g = self.add_track(TrackKind::Group);
        self.move_track(g, first_id, false);
        self.project.set_parent(g, outer);
        for &id in ids {
            if id != g {
                self.project.set_parent(id, Some(g));
            }
        }
        self.selected_track = Some(g);
        self.snap_dirty = true;
        Some(g)
    }

    /// Move `id` into `group` (None: out to the master). False when that would put a group
    /// inside itself.
    pub fn set_track_group(&mut self, id: u64, group: Option<u64>) -> bool {
        if self.project.parent_of(id) == group {
            return true;
        }
        self.push_undo();
        let ok = self.project.set_parent(id, group);
        self.snap_dirty = true;
        ok
    }

    /// Take the tracks out of group `g` (into the group around it) and delete it.
    pub fn ungroup(&mut self, g: u64) {
        if self.project.track(g).is_none_or(|t| t.kind != TrackKind::Group) {
            return;
        }
        self.push_undo();
        self.remove_track(g);
    }

    pub fn remove_track(&mut self, id: u64) {
        if let Some(i) = self.project.tracks.iter().position(|t| t.id == id) {
            // the tracks in a deleted group go to the group around it
            let outer = self.project.parent_of(id);
            for t in self.project.tracks.iter_mut().filter(|t| t.parent == Some(id)) {
                t.parent = outer;
            }
            let t = self.project.tracks.remove(i);
            self.project.video.forget_track(id);
            self.project.automation.forget(|t| t.track() == Some(id));
            for f in self.project.tracks.iter_mut().flat_map(|t| t.fx.iter_mut()).chain(self.project.master_fx.iter_mut()) {
                if f.sidechain == Some(id) {
                    f.sidechain = None;
                }
            }
            self.engine.shared.set_snap(self.live_snapshot());
            self.bury_track(t);
            if self.selected_track == Some(id) {
                self.selected_track = self.project.tracks.first().map(|t| t.id);
            }
            self.snap_dirty = true;
        }
    }

    pub fn load_audio(path: &Path, sr: u32) -> Result<(Arc<AudioBuf>, crate::audio::SampleMeta), String> {
        Self::load_audio_within(path, sr, None)
    }

    /// `load_audio` for files of a project: no more than `budget`, and only real sample rates.
    pub fn load_audio_within(path: &Path, sr: u32, mut budget: Option<&mut crate::audio::Budget>) -> Result<(Arc<AudioBuf>, crate::audio::SampleMeta), String> {
        let (buf, meta) = crate::audio::load_file_within(path, budget.as_deref_mut()).map_err(|e| format!("{e:#}"))?;
        if budget.is_some() && buf.sample_rate < 1000 {
            return Err(format!("a sample rate of {} Hz", buf.sample_rate));
        }
        let buf = if buf.sample_rate != sr && buf.sample_rate > 0 {
            let ratio = sr as f64 / buf.sample_rate as f64;
            let n = (buf.len() as f64 * ratio).round() as usize;
            if let Some(b) = budget {
                b.take(n as u64 * buf.num_channels() as u64 * 4).map_err(|e| format!("{e:#}"))?;
            }
            let chans = buf.channels.iter().map(|c| crate::dsp::resample::resample_to_len(c, n, crate::dsp::resample::Interp::Sinc)).collect();
            AudioBuf::from_channels(chans, sr)
        } else {
            buf
        };
        Ok((Arc::new(buf), meta))
    }

    /// `buf` at the engine's sample rate (clips play their samples as they are).
    pub fn at_engine_rate(&self, buf: Arc<AudioBuf>) -> Arc<AudioBuf> {
        let sr = self.engine.sample_rate();
        if buf.sample_rate == sr || sr == 0 || buf.sample_rate == 0 {
            return buf;
        }
        let n = (buf.len() as f64 * sr as f64 / buf.sample_rate as f64).round() as usize;
        Arc::new(AudioBuf::from_channels(buf.channels.iter().map(|c| crate::dsp::resample::resample_to_len(c, n, crate::dsp::resample::Interp::Sinc)).collect(), sr))
    }

    /// Where "send as clip" puts a sound: the playhead (to the nearest beat) on the selected audio track
    /// (`None`: a new audio track).
    pub fn clip_drop_spot(&self) -> (Option<u64>, f64) {
        let track = self.selected_track.filter(|t| self.project.track(*t).is_some_and(|t| t.kind == TrackKind::Audio));
        (track, self.position_beats().round().max(0.0))
    }

    /// Place an audio buffer as a clip on `track` (or a new audio track) at `beat`.
    pub fn add_audio_clip(&mut self, track: Option<u64>, beat: f64, buf: Arc<AudioBuf>, name: &str, path: Option<PathBuf>) -> u64 {
        self.push_undo();
        let track = match track.filter(|t| self.project.track(*t).map(|t| t.kind == TrackKind::Audio).unwrap_or(false)) {
            Some(t) => t,
            None => {
                let id = self.add_track(TrackKind::Audio);
                if let Some(t) = self.project.track_mut(id) {
                    t.name = name.chars().take(24).collect();
                }
                id
            }
        };
        let secs = buf.len() as f64 / buf.sample_rate.max(1) as f64;
        let len = self.project.tempo().add_secs(beat, secs) - beat;
        let id = self.project.new_id();
        if let Some(t) = self.project.track_mut(track) {
            t.clips.push(Clip {
                id,
                name: name.to_string(),
                start: beat.max(0.0),
                len,
                data: ClipData::Audio(AudioClip { buf, offset: 0, gain: 1.0, video: path.clone().filter(|p| crate::video::is_video(p)), path, video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() }),
                muted: false,
                pattern: 0,
                ..Default::default()
            });
        }
        self.selected_clip = Some(id);
        self.selected_track = Some(track);
        self.snap_dirty = true;
        id
    }

    pub fn add_midi_clip(&mut self, track: u64, beat: f64, len: f64) -> Option<u64> {
        if self.project.track(track)?.kind != TrackKind::Instrument {
            return None;
        }
        self.push_undo();
        let id = self.project.new_id();
        let pattern = self.project.new_id();
        let n = self.patterns().len() + 1;
        let t = self.project.track_mut(track)?;
        let name = format!("Pattern {n}");
        t.clips.push(Clip { id, name, start: beat.max(0.0), len, data: ClipData::Midi(Vec::new()), muted: false, pattern, ..Default::default() });
        self.selected_clip = Some(id);
        self.selected_track = Some(track);
        self.snap_dirty = true;
        Some(id)
    }

    pub fn duplicate_clip(&mut self, clip: u64) {
        self.push_undo();
        let id = self.project.new_id();
        let Some(src) = self.project.clip(clip).map(|(_, c)| c.clone()) else { return };
        let fresh = self.fresh_clip(&src);
        if let Some((t, _)) = self.project.find_clip_mut(clip) {
            let mut c = fresh;
            c.id = id;
            c.start = c.end();
            t.clips.push(c);
            self.selected_clip = Some(id);
        }
        self.snap_dirty = true;
    }

    // ------------------------------------------------------------------ patterns

    /// Every pattern, in track order then by first use.
    pub fn patterns(&self) -> Vec<PatternInfo> {
        let mut out: Vec<PatternInfo> = Vec::new();
        for t in &self.project.tracks {
            let mut clips: Vec<&Clip> = t.clips.iter().filter(|c| c.pattern != 0 && c.is_midi()).collect();
            clips.sort_by(|a, b| a.start.total_cmp(&b.start));
            for c in clips {
                if let Some(p) = out.iter_mut().find(|p| p.id == c.pattern) {
                    p.count += 1;
                    continue;
                }
                let ClipData::Midi(n) = &c.data else { continue };
                out.push(PatternInfo { id: c.pattern, name: c.name.clone(), track: t.id, color: t.color, notes: n.clone(), len: c.len, count: 1, first_clip: c.id });
            }
        }
        out
    }

    /// Put a copy of `pattern` at `beat` on `track` (an instrument track; otherwise the
    /// pattern's own track). The copy stays linked. Returns the new clip.
    pub fn insert_pattern(&mut self, pattern: u64, track: Option<u64>, beat: f64) -> Option<u64> {
        let src = self.project.tracks.iter().flat_map(|t| t.clips.iter().map(move |c| (t.id, c))).find(|(_, c)| c.pattern == pattern).map(|(t, c)| (t, c.clone()))?;
        let track = track.filter(|t| self.project.track(*t).map(|t| t.kind == TrackKind::Instrument).unwrap_or(false)).unwrap_or(src.0);
        self.push_undo();
        let id = self.project.new_id();
        let mut c = self.fresh_clip(&src.1);
        c.id = id;
        c.start = beat.max(0.0);
        c.muted = false;
        if let ClipData::Midi(n) = &mut c.data {
            for n in n.iter_mut() {
                n.selected = false;
            }
        }
        self.project.track_mut(track)?.clips.push(c);
        self.selected_clip = Some(id);
        self.selected_track = Some(track);
        self.snap_dirty = true;
        Some(id)
    }

    /// Unlink a clip from its pattern: it becomes a new pattern of its own.
    pub fn make_unique(&mut self, clip: u64) {
        let names: Vec<String> = self.patterns().into_iter().map(|p| p.name).collect();
        let np = self.project.new_id();
        if let Some((t, i)) = self.project.find_clip_mut(clip) {
            let c = &mut t.clips[i];
            if !c.is_midi() {
                return;
            }
            c.pattern = np;
            let base = c.name.trim_end_matches(|ch: char| ch.is_ascii_digit() || ch == ' ' || ch == '#').to_string();
            let base = if base.is_empty() { "Pattern".to_string() } else { base };
            let mut k = 2;
            while names.contains(&format!("{base} {k}")) {
                k += 1;
            }
            c.name = format!("{base} {k}");
        }
    }

    /// A new pattern copied from `pattern`, placed at `beat`.
    pub fn clone_pattern(&mut self, pattern: u64, track: Option<u64>, beat: f64) -> Option<u64> {
        let id = self.insert_pattern(pattern, track, beat)?;
        self.make_unique(id);
        Some(id)
    }

    /// Delete every copy of a pattern.
    pub fn delete_pattern(&mut self, pattern: u64) {
        self.push_undo();
        for t in self.project.tracks.iter_mut() {
            t.clips.retain(|c| c.pattern != pattern || !c.is_midi());
        }
        if self.selected_clip.is_some_and(|c| self.project.clip(c).is_none()) {
            self.selected_clip = None;
        }
        if self.pattern_clipboard == Some(pattern) {
            self.pattern_clipboard = None;
        }
        self.snap_dirty = true;
    }

    pub fn rename_pattern(&mut self, pattern: u64, name: &str) {
        self.push_undo();
        for t in self.project.tracks.iter_mut() {
            for c in t.clips.iter_mut().filter(|c| c.pattern == pattern) {
                c.name = name.to_string();
            }
        }
    }

    /// Copy the selected clip's notes and name to the other copies of its pattern (the
    /// clip being edited is the master).
    /// Lengthen a MIDI clip (to whole bars) so its notes fit.
    pub fn grow_clip(&mut self, cid: u64) {
        let bpb = self.project.clip(cid).map(|(_, c)| self.project.tempo().bar_len(c.start)).unwrap_or(4.0);
        if let Some(c) = self.project.clip_mut(cid) {
            if let ClipData::Midi(ns) = &c.data {
                let end = ns.iter().map(|n| n.start + n.len).fold(0.0, f64::max) - c.offset;
                if end > c.len + 1e-9 {
                    c.len = (end / bpb).ceil() * bpb;
                }
            }
        }
    }

    /// Apply a note tool to every note of the MIDI clips `others`. `main` has had it already
    /// (the piano roll's clip; pass it in `others` too when it hasn't); tools that move time
    /// move all of them, from the bar the first one starts in.
    pub fn transform_clips(&mut self, f: notefn::NoteFn, params: &[f32], main: u64, others: &[u64], grid: f64) {
        let tempo = self.project.tempo();
        // linked copies get the notes the first copy got (main's pattern: what main has now)
        let mut done: Vec<(u64, Vec<Note>)> = Vec::new();
        if let Some((_, c)) = self.project.clip(main).filter(|(_, c)| c.pattern != 0 && !others.contains(&main)) {
            if let ClipData::Midi(ns) = &c.data {
                done.push((c.pattern, ns.clone()));
            }
        }
        for &o in others {
            let Some(c) = self.project.clip_mut(o) else { continue };
            let bps = tempo.bpm(c.start) / 60.0;
            let ClipData::Midi(ns) = &c.data else { continue };
            let notes = match done.iter().find(|d| c.pattern != 0 && d.0 == c.pattern) {
                Some(d) => d.1.clone(),
                None => {
                    let ns: Vec<Note> = ns.iter().map(|n| Note { selected: false, ..*n }).collect();
                    let out = notefn::apply(f, params, &ns, grid, bps);
                    if c.pattern != 0 {
                        done.push((c.pattern, out.clone()));
                    }
                    out
                }
            };
            c.data = ClipData::Midi(notes);
            c.len = notefn::new_len(f, params, c.len, true).unwrap_or(c.len);
        }
        if f.moves_time() {
            let mut ids = others.to_vec();
            if !ids.contains(&main) {
                ids.push(main);
            }
            let starts: Vec<(u64, f64)> = ids.iter().filter_map(|&i| self.project.clip(i).map(|(_, c)| (i, c.start))).collect();
            let first = starts.iter().map(|s| s.1).fold(f64::MAX, f64::min);
            let anchor = if f == notefn::NoteFn::Meter { tempo.bar_start(tempo.bar_at(first).0) } else { first };
            for (i, s) in starts {
                if let Some(c) = self.project.clip_mut(i) {
                    c.start = (anchor + notefn::map_time(f, params, s - anchor)).max(0.0);
                }
            }
        }
        for &o in others {
            self.grow_clip(o);
        }
        self.snap_dirty = true;
    }

    /// The song's time signature from the start (later changes stay).
    pub fn set_song_signature(&mut self, num: u32, den: u32) {
        let m = &mut self.project.tempo_map;
        m.sigs.retain(|s| s.beat > 1e-9);
        if den == 4 {
            self.project.beats_per_bar = num;
        } else {
            m.sigs.push(tempo::SigPoint { beat: 0.0, num, den });
            m.normalise();
        }
        self.snap_dirty = true;
        self.status = Some(format!("The song is in {num}/{den} now"));
    }

    pub fn sync_patterns(&mut self) {
        let Some(cid) = self.selected_clip else { return };
        let Some((_, c)) = self.project.clip(cid) else { return };
        let ClipData::Midi(notes) = &c.data else { return };
        if c.pattern == 0 {
            return;
        }
        let (pat, name) = (c.pattern, c.name.clone());
        // everything a note carries but the selection (a sub, slide or syllable change alone must
        // reach the copies too)
        let same = |a: &[Note], b: &[Note]| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(x, y)| x.start == y.start && x.len == y.len && x.key == y.key && x.vel == y.vel && x.slide == y.slide && x.syl == y.syl && x.syl_off == y.syl_off && x.sub == y.sub)
        };
        let mut fresh: Option<Vec<Note>> = None;
        let mut changed = false;
        for t in self.project.tracks.iter() {
            for o in t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip)).filter(|o| o.pattern == pat && o.id != cid) {
                if let ClipData::Midi(on) = &o.data {
                    if !same(on, notes) || o.name != name {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            return;
        }
        let src: Vec<Note> = notes.iter().map(|n| Note { selected: false, ..*n }).collect();
        for t in self.project.tracks.iter_mut() {
            for o in t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip)).filter(|o| o.pattern == pat && o.id != cid) {
                o.data = ClipData::Midi(fresh.get_or_insert_with(|| src.clone()).clone());
                o.name = name.clone();
            }
        }
        self.snap_dirty = true;
    }

    // ------------------------------------------------------------------ clip selection, clipboard

    /// The selected clips (that still exist), top track first, then by start.
    pub fn selected_clips(&self) -> Vec<u64> {
        let mut out = Vec::new();
        for t in &self.project.tracks {
            let mut cs: Vec<&Clip> = t.clips.iter().filter(|c| self.selected_clip == Some(c.id) || self.clip_sel.contains(&c.id)).collect();
            cs.sort_by(|a, b| a.start.total_cmp(&b.start));
            out.extend(cs.iter().map(|c| c.id));
        }
        out
    }

    pub fn is_clip_selected(&self, id: u64) -> bool {
        self.selected_clip == Some(id) || self.clip_sel.contains(&id)
    }

    /// Select exactly these clips (the first is the main one).
    pub fn select_clips(&mut self, ids: Vec<u64>) {
        self.selected_clip = ids.first().copied();
        if let Some(t) = ids.first().and_then(|c| self.project.tracks.iter().find(|t| t.clips.iter().any(|x| x.id == *c))) {
            self.selected_track = Some(t.id);
        }
        self.clip_sel = ids;
    }

    /// Add or remove a clip from the selection (Shift+click).
    pub fn toggle_clip(&mut self, id: u64) {
        let mut ids = self.selected_clips();
        if let Some(i) = ids.iter().position(|c| *c == id) {
            ids.remove(i);
            self.clip_sel = ids.clone();
            if self.selected_clip == Some(id) {
                self.selected_clip = ids.first().copied();
            }
        } else {
            ids.push(id);
            self.clip_sel = ids;
            self.selected_clip = Some(id);
        }
    }

    /// Ctrl+C in the arrangement: every selected clip. Returns how many.
    pub fn copy_clips(&mut self) -> usize {
        let ids = self.selected_clips();
        let rows: Vec<(usize, u64, Clip)> = ids
            .iter()
            .filter_map(|id| self.project.tracks.iter().enumerate().find_map(|(r, t)| t.clips.iter().find(|c| c.id == *id).map(|c| (r, t.id, c.clone()))))
            .collect();
        let (Some(top), Some(first)) = (rows.iter().map(|r| r.0).min(), rows.iter().map(|r| r.2.start).reduce(f64::min)) else { return 0 };
        self.clip_clipboard = rows.into_iter().map(|(r, track, clip)| ClipCopy { offset: clip.start - first, row: r - top, track, clip }).collect();
        self.last_paste = None;
        if let [c] = self.clip_clipboard.as_slice() {
            if c.clip.pattern != 0 {
                self.pattern_clipboard = Some(c.clip.pattern);
            }
        }
        self.clip_clipboard.len()
    }

    /// Ctrl+X: copy, then delete the selected clips.
    pub fn cut_clips(&mut self) {
        if self.copy_clips() > 0 {
            self.delete_clips();
        }
    }

    /// Ctrl+V: the copied clips at `at` (beat, track: where the pointer is) or at the
    /// playhead on the selected track, keeping their spacing in time and across tracks.
    /// Pasting again at the same spot puts the next copy right after the last. MIDI copies
    /// stay linked to their patterns. Returns the new clips.
    pub fn paste_clips(&mut self, at: Option<(f64, Option<u64>)>) -> Vec<u64> {
        let cb = self.clip_clipboard.clone();
        if cb.is_empty() {
            return Vec::new();
        }
        let grid = if self.snap > 0.0 { self.snap } else { 1.0 };
        let (asked, hint) = match at {
            Some((b, t)) => (crate::ui::daw::snap_floor(b.max(0.0), grid), t),
            None => (crate::ui::daw::snap_floor(self.position_beats(), grid), None),
        };
        let base_track = hint.or(self.selected_track);
        let mut beat = asked;
        if let Some((lb, lt, next)) = self.last_paste {
            if (lb - asked).abs() < 1e-9 && lt == base_track {
                beat = next;
            }
        }
        let span = cb.iter().map(|c| c.offset + c.clip.len).fold(0.0, f64::max);
        let span = (span / grid - 1e-9).ceil().max(1.0) * grid;
        // the top copied clip goes on the base track's row (else its own track's)
        let base_row = base_track.and_then(|t| self.project.tracks.iter().position(|x| x.id == t)).or_else(|| self.project.tracks.iter().position(|x| x.id == cb[0].track)).unwrap_or(0);
        self.push_undo();
        let mut new = Vec::new();
        for c in cb {
            let want = if c.clip.is_midi() { TrackKind::Instrument } else { TrackKind::Audio };
            let ok = |t: &project::Track| t.kind == want;
            let track = self
                .project
                .tracks
                .get(base_row + c.row)
                .filter(|t| ok(t))
                .or_else(|| self.project.tracks.iter().find(|t| t.id == c.track && ok(t)))
                .or_else(|| self.project.tracks.iter().find(|t| ok(t)))
                .map(|t| t.id);
            let Some(track) = track else { continue };
            let mut clip = self.fresh_clip(&c.clip);
            clip.id = self.project.new_id();
            clip.start = beat + c.offset;
            new.push(clip.id);
            if let Some(t) = self.project.track_mut(track) {
                t.clips.push(clip);
            }
        }
        self.last_paste = Some((asked, base_track, beat + span));
        self.select_clips(new.clone());
        self.snap_dirty = true;
        // the playhead goes to the end of what was pasted, ready for the next one
        self.playhead_after(beat + span);
        new
    }

    /// After a paste or duplicate: the playhead moves to `beat` (the end of the new clips),
    /// unless the song is playing.
    pub fn playhead_after(&mut self, beat: f64) {
        if !self.engine.shared.is_playing() {
            self.seek_beat(beat);
        }
    }

    /// A copy of `c` whose effects are new plugin instances with the same settings (two
    /// clips never share one: each runs on its own audio). The id and position stay.
    pub fn fresh_clip(&mut self, c: &Clip) -> Clip {
        let mut n = c.clone();
        n.key = 0;
        n.fx = Vec::new();
        for s in &c.fx {
            let cp = FxCopy::of(s);
            match self.load_plugin(&cp.r) {
                Ok(mut slot) => {
                    cp.apply(&mut slot);
                    slot.sidechain = s.sidechain;
                    n.fx.push(slot);
                }
                Err(e) => self.status = Some(format!("Could not load {}: {e}", cp.r.name)),
            }
        }
        n
    }

    // ------------------------------------------------------------------ number keys

    /// Give clip `cid` number key `key` (1..9; 0 takes its key away). A key belongs to one
    /// clip at a time.
    pub fn set_clip_key(&mut self, cid: u64, key: u8) {
        self.push_undo();
        for t in self.project.tracks.iter_mut() {
            for c in t.clips.iter_mut() {
                if c.id == cid {
                    c.key = key.min(9);
                } else if key != 0 && c.key == key {
                    c.key = 0;
                }
            }
        }
    }

    /// The clip on number key `key`: (its track, the clip).
    pub fn clip_on_key(&self, key: u8) -> Option<(u64, &Clip)> {
        if key == 0 {
            return None;
        }
        self.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.key == key).map(|c| (t.id, c)))
    }

    /// Number key `key` pressed: a copy of its clip goes on the clip's track at the playhead
    /// (on the grid), and the playhead moves to the copy's end, so pressing keys one after
    /// another lays clips end to end. MIDI copies stay linked to their pattern. Returns the
    /// new clip.
    pub fn place_clip_key(&mut self, key: u8) -> Option<u64> {
        let (track, src) = self.clip_on_key(key).map(|(t, c)| (t, c.clone()))?;
        let grid = if self.snap > 0.0 { self.snap } else { 0.0 };
        let at = crate::ui::daw::snap_beat(self.position_beats().max(0.0), grid);
        self.push_undo();
        let mut c = self.fresh_clip(&src);
        c.id = self.project.new_id();
        c.start = at;
        c.muted = false;
        if let ClipData::Midi(n) = &mut c.data {
            for n in n.iter_mut() {
                n.selected = false;
            }
        }
        let (id, end) = (c.id, c.end());
        self.project.track_mut(track)?.clips.push(c);
        self.select_clips(vec![id]);
        self.selected_track = Some(track);
        self.snap_dirty = true;
        // the next key goes right after this one
        self.playhead_after(end);
        Some(id)
    }

    // ------------------------------------------------------------------ clip effects

    pub fn clip_fx_mut(&mut self, cid: u64) -> Option<&mut Vec<PluginSlot>> {
        let (t, i) = self.project.find_clip_mut(cid)?;
        Some(&mut t.clips[i].fx)
    }

    /// Add an effect to an audio clip's own chain. Returns the effect's slot id.
    pub fn add_clip_fx(&mut self, cid: u64, r: &PluginRef) -> Option<u64> {
        if self.project.clip(cid).is_none_or(|(_, c)| c.is_midi()) {
            return None;
        }
        match self.load_plugin(r) {
            Ok(slot) => {
                self.push_undo();
                let id = slot.id;
                self.status = Some(format!("Added {} to the clip", slot.name));
                self.clip_fx_mut(cid)?.push(slot);
                self.snap_dirty = true;
                Some(id)
            }
            Err(e) => {
                self.status = Some(format!("Could not load {}: {e}", r.name));
                None
            }
        }
    }

    pub fn remove_clip_fx(&mut self, cid: u64, fx_id: u64) {
        let Some(list) = self.clip_fx_mut(cid) else { return };
        if let Some(i) = list.iter().position(|f| f.id == fx_id) {
            let slot = list.remove(i);
            self.project.automation.forget(|t| matches!(t, automation::Target::Param { plugin, .. } if plugin == fx_id));
            self.bury(slot.plugin);
            self.snap_dirty = true;
        }
    }

    /// Ctrl+D: copies of the selected clips right after them.
    pub fn duplicate_clips(&mut self) {
        let ids = self.selected_clips();
        let clips: Vec<(u64, Clip)> = ids.iter().filter_map(|id| self.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == *id).map(|c| (t.id, c.clone())))).collect();
        let (Some(a), Some(b)) = (clips.iter().map(|c| c.1.start).reduce(f64::min), clips.iter().map(|c| c.1.end()).reduce(f64::max)) else { return };
        self.push_undo();
        let mut new = Vec::new();
        for (t, c) in clips {
            let mut c = self.fresh_clip(&c);
            c.id = self.project.new_id();
            c.start += b - a;
            new.push(c.id);
            if let Some(t) = self.project.track_mut(t) {
                t.clips.push(c);
            }
        }
        self.select_clips(new);
        self.snap_dirty = true;
        self.playhead_after(b + (b - a));
    }

    /// Delete every selected clip.
    pub fn delete_clips(&mut self) {
        let ids = self.selected_clips();
        if ids.is_empty() {
            return;
        }
        self.push_undo();
        let mut gone = Vec::new();
        for t in self.project.tracks.iter_mut() {
            gone.extend(t.clips.iter().filter(|c| ids.contains(&c.id)).flat_map(|c| c.fx.iter().map(|f| f.plugin.clone())));
            t.clips.retain(|c| !ids.contains(&c.id));
        }
        for p in gone {
            self.bury(p);
        }
        self.selected_clip = None;
        self.clip_sel.clear();
        self.snap_dirty = true;
    }

    /// Every clip of the song (Ctrl+A in the arrangement).
    pub fn select_all_clips(&mut self) {
        let ids: Vec<u64> = self.project.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.id)).collect();
        self.select_clips(ids);
    }

    /// Notes of the selected MIDI clip.
    pub fn selected_notes_mut(&mut self) -> Option<&mut Vec<Note>> {
        let id = self.selected_clip?;
        match &mut self.project.clip_mut(id)?.data {
            ClipData::Midi(n) => Some(n),
            _ => None,
        }
    }

    // ------------------------------------------------------------------ plugins

    pub fn load_plugin(&mut self, r: &PluginRef) -> Result<PluginSlot, String> {
        let sr = self.sr();
        let mut p = plugins::load(r, sr).map_err(|e| format!("{e:#}"))?;
        // (project files check `plugins::is_trusted` before getting here)
        plugins::trust(&r.path);
        p.activate(sr, BLOCK).map_err(|e| format!("{e:#}"))?;
        let name = p.name();
        let id = self.project.new_id();
        let builtin = p.builtin_shared();
        Ok(PluginSlot { id, plugin: plugins::share(p), r: r.clone(), name, enabled: true, mix: 1.0, builtin, sidechain: None })
    }

    fn is_default_name(n: &str) -> bool {
        n.starts_with("Sampler ") || n.starts_with("Instrument ")
    }

    /// Add a plugin instrument to a track's rack. Returns the slot id.
    pub fn add_instrument_plugin(&mut self, track: u64, r: &PluginRef) -> Option<u64> {
        match self.load_plugin(r) {
            Ok(slot) => {
                let name = slot.name.clone();
                let sid = self.project.new_id();
                if let Some(t) = self.project.track_mut(track) {
                    // replace an untouched empty sampler (the default slot)
                    if t.instruments.len() == 1 && t.instruments[0].sampler().map(|s| s.sample.is_none()).unwrap_or(false) {
                        t.instruments.clear();
                    }
                    t.instruments.push(InstSlot::new(sid, InstKind::Plugin(slot)));
                    t.sel_inst = Some(sid);
                    if Self::is_default_name(&t.name) {
                        t.name = name.chars().take(24).collect();
                    }
                }
                self.status = Some(format!("Loaded instrument {name}"));
                self.snap_dirty = true;
                Some(sid)
            }
            Err(e) => {
                self.status = Some(format!("Could not load {}: {e}", r.name));
                None
            }
        }
    }

    /// Add an empty Karvus Sampler to a track's rack. Returns the slot id.
    pub fn add_sampler(&mut self, track: u64) -> Option<u64> {
        let sid = self.project.new_id();
        let t = self.project.track_mut(track)?;
        t.instruments.push(InstSlot::new(sid, InstKind::Sampler(Box::default())));
        t.sel_inst = Some(sid);
        self.snap_dirty = true;
        Some(sid)
    }

    pub fn remove_instrument(&mut self, track: u64, slot: u64) {
        let mut removed = None;
        if let Some(t) = self.project.track_mut(track) {
            if let Some(i) = t.instruments.iter().position(|s| s.id == slot) {
                removed = Some(t.instruments.remove(i));
                if t.sel_inst == Some(slot) {
                    t.sel_inst = t.instruments.get(i.min(t.instruments.len().saturating_sub(1))).map(|s| s.id);
                }
            }
        }
        if let Some(s) = removed {
            self.project.automation.forget(|t| matches!(t, automation::Target::SlotVolume(_, x) | automation::Target::SlotPan(_, x) | automation::Target::Param { plugin: x, .. } | automation::Target::Sampler { slot: x, .. } if x == slot));
            self.bury_slot(s);
            self.engine.shared.panic();
        }
    }

    pub fn move_instrument(&mut self, track: u64, slot: u64, dir: i32) {
        if let Some(t) = self.project.track_mut(track) {
            if let Some(i) = t.instruments.iter().position(|s| s.id == slot) {
                let j = i as i32 + dir;
                if j >= 0 && (j as usize) < t.instruments.len() {
                    t.instruments.swap(i, j as usize);
                }
            }
        }
        self.snap_dirty = true;
    }

    /// Add an FX plugin to a track (None = master).
    /// Add an FX plugin, select it in the mixer and open its editor.
    pub fn add_fx(&mut self, track: Option<u64>, r: &PluginRef) {
        match self.load_plugin(r) {
            Ok(slot) => {
                let name = slot.name.clone();
                self.fx_sel = Some((track, slot.id));
                {
                    let mut p = slot.plugin.lock();
                    if p.has_editor() {
                        if let Err(e) = crate::plugins::open_editor(&mut **p) {
                            self.status = Some(format!("{name}: could not open editor: {e:#}"));
                        }
                    }
                }
                match track {
                    Some(id) => {
                        if let Some(t) = self.project.track_mut(id) {
                            t.fx.push(slot);
                        }
                    }
                    None => self.project.master_fx.push(slot),
                }
                if self.status.as_deref().map(|s| !s.starts_with(&name)).unwrap_or(true) {
                    self.status = Some(format!("Added {name}"));
                }
                self.snap_dirty = true;
            }
            Err(e) => self.status = Some(format!("Could not load {}: {e}", r.name)),
        }
    }

    /// Copy scene `sid` (`layer` None) or one of its sub-scenes.
    pub fn copy_scene(&mut self, sid: u64, layer: Option<usize>) {
        let Some(sc) = self.project.video.scene(sid) else { return };
        let item = match layer {
            None => SceneItem::Scene(sc.clone()),
            Some(i) => match sc.layers.get(i) {
                Some(l) => SceneItem::Layer(l.clone()),
                None => return,
            },
        };
        let tracks = self.project.tracks.iter().map(|t| (t.id, t.name.clone())).collect();
        self.status = Some(match &item {
            SceneItem::Scene(s) => format!("Copied scene {}", s.name),
            SceneItem::Layer(l) => format!("Copied {}", l.name),
        });
        self.video.clipboard = Some(SceneCopy { item, tracks });
    }

    /// Paste the copied scene / sub-scene `how`, relative to the selected scene and layer.
    pub fn paste_scene(&mut self, how: ScenePaste) {
        use crate::video::model::{Scene, SubScene};
        let Some(c) = self.video.clipboard.clone() else { return };
        // the same track if it is still here, else one with the same name
        let names: Vec<(u64, String)> = self.project.tracks.iter().map(|t| (t.id, t.name.clone())).collect();
        let map = |id: u64| -> Option<u64> {
            let name = c.tracks.iter().find(|t| t.0 == id).map(|t| t.1.as_str());
            names.iter().find(|t| t.0 == id && name.is_none_or(|n| n == t.1)).or_else(|| name.and_then(|n| names.iter().find(|t| t.1 == n))).or_else(|| names.iter().find(|t| t.0 == id)).map(|t| t.0)
        };
        let mut item = c.item;
        match &mut item {
            SceneItem::Scene(s) => s.map_tracks(map),
            SceneItem::Layer(l) => l.grid.map_tracks(map),
        }
        let sel = self.video.scene;
        let layer = self.video.layer;
        let v = &mut self.project.video;
        let at = sel.and_then(|id| v.scenes.iter().position(|s| s.id == id));
        match how {
            ScenePaste::NewScene => {
                let id = v.new_id();
                let mut sc = match item {
                    SceneItem::Scene(s) => Scene { id, ..s },
                    SceneItem::Layer(l) => Scene::from_layer(id, &l),
                };
                for l in sc.layers.iter_mut() {
                    l.id = v.new_id();
                }
                if v.scenes.iter().any(|s| s.name == sc.name) {
                    sc.name = format!("{} copy", sc.name);
                }
                let i = at.map(|i| i + 1).unwrap_or(v.scenes.len());
                v.scenes.insert(i, sc);
                self.video.scene = Some(id);
                self.video.layer = None;
            }
            ScenePaste::Layers => {
                let Some(i) = at else { return };
                let new: Vec<SubScene> = match item {
                    SceneItem::Scene(s) => s.to_layers(|| v.new_id()),
                    SceneItem::Layer(l) => vec![SubScene { id: v.new_id(), ..l }],
                };
                let sc = &mut v.scenes[i];
                sc.layers.extend(new);
                self.video.layer = Some(sc.layers.len() - 1);
            }
            ScenePaste::Replace => {
                let Some(i) = at else { return };
                if let SceneItem::Scene(s) = &mut item {
                    for l in s.layers.iter_mut() {
                        l.id = v.new_id();
                    }
                }
                let sc = &mut v.scenes[i];
                match (layer.filter(|l| *l < sc.layers.len()), item) {
                    // the scene keeps its id (cues) and name, takes the copy's layout
                    (None, SceneItem::Scene(s)) => {
                        sc.grid = s.grid;
                        sc.bg = s.bg;
                        sc.layers = s.layers;
                    }
                    (None, SceneItem::Layer(l)) => {
                        sc.grid = l.grid;
                        if let Some(bg) = l.bg {
                            sc.bg = bg;
                        }
                    }
                    // a sub-scene keeps its place (area), name and switch, takes the cells
                    (Some(k), SceneItem::Layer(l)) => {
                        let t = &mut sc.layers[k];
                        t.grid = l.grid;
                        t.bg = l.bg;
                        t.opacity = l.opacity;
                    }
                    (Some(k), SceneItem::Scene(s)) => {
                        let t = &mut sc.layers[k];
                        t.grid = s.grid;
                    }
                }
            }
        }
        self.snap_dirty = true;
    }

    /// The FX chain of a track (None: the master).
    pub fn fx_list(&self, track: Option<u64>) -> Option<&Vec<PluginSlot>> {
        match track {
            Some(id) => self.project.track(id).map(|t| &t.fx),
            None => Some(&self.project.master_fx),
        }
    }

    /// Snapshot effects for pasting: `fx_id`, or the whole chain with None.
    pub fn copy_fx(&self, track: Option<u64>, fx_id: Option<u64>) -> Vec<FxCopy> {
        let Some(list) = self.fx_list(track) else { return Vec::new() };
        list.iter().filter(|s| fx_id.is_none_or(|id| s.id == id)).map(FxCopy::of).collect()
    }

    /// Add copies of `fx` to the end of a chain (or in place of it, with `replace`).
    /// Returns how many could be loaded.
    pub fn paste_fx(&mut self, track: Option<u64>, fx: &[FxCopy], replace: bool) -> usize {
        let mut slots = Vec::new();
        for c in fx {
            match self.load_plugin(&c.r) {
                Ok(mut slot) => {
                    c.apply(&mut slot);
                    slots.push(slot);
                }
                Err(e) => self.status = Some(format!("Could not load {}: {e}", c.r.name)),
            }
        }
        let n = slots.len();
        if replace {
            let old: Vec<u64> = self.fx_list(track).map(|l| l.iter().map(|s| s.id).collect()).unwrap_or_default();
            for id in old {
                self.remove_fx(track, id);
            }
        }
        let list = match track {
            Some(id) => match self.project.track_mut(id) {
                Some(t) => &mut t.fx,
                None => return 0,
            },
            None => &mut self.project.master_fx,
        };
        list.extend(slots);
        self.snap_dirty = true;
        n
    }

    pub fn remove_fx(&mut self, track: Option<u64>, fx_id: u64) {
        let list = match track {
            Some(id) => match self.project.track_mut(id) {
                Some(t) => &mut t.fx,
                None => return,
            },
            None => &mut self.project.master_fx,
        };
        if let Some(i) = list.iter().position(|f| f.id == fx_id) {
            let slot = list.remove(i);
            self.project.automation.forget(|t| matches!(t, automation::Target::Param { plugin, .. } if plugin == fx_id));
            self.bury(slot.plugin);
            self.snap_dirty = true;
        }
    }

    pub fn bury(&mut self, p: plugins::SharedPlugin) {
        p.lock().close_editor();
        self.graveyard.push(p);
        self.snap_dirty = true;
    }

    fn bury_slot(&mut self, i: InstSlot) {
        if let InstKind::Plugin(s) = i.kind {
            self.bury(s.plugin);
        }
        self.snap_dirty = true;
    }

    fn bury_track(&mut self, t: Track) {
        for i in t.instruments {
            self.bury_slot(i);
        }
        for f in t.fx {
            self.bury(f.plugin);
        }
        for c in t.clips {
            for f in c.fx {
                self.bury(f.plugin);
            }
        }
    }

    pub fn bury_project(&mut self, p: Project) {
        for t in p.tracks {
            self.bury_track(t);
        }
        for f in p.master_fx {
            self.bury(f.plugin);
        }
    }

    // ------------------------------------------------------------------ sampler

    /// Load a sample into a sampler slot (`slot` None: the selected sampler of the track,
    /// else the first one, else a new one). Returns the slot id.
    pub fn load_sample_into(&mut self, track: u64, slot: Option<u64>, buf: Arc<AudioBuf>, name: &str, path: Option<PathBuf>, root: Option<(u8, f32)>) -> Option<u64> {
        let t = self.project.track(track)?;
        let is_sampler = |id: u64| t.instruments.iter().any(|s| s.id == id && s.sampler().is_some());
        let target = slot
            .filter(|s| is_sampler(*s))
            .or(t.sel_inst.filter(|s| is_sampler(*s)))
            .or(t.instruments.iter().find(|s| s.sampler().is_some()).map(|s| s.id));
        let sid = match target {
            Some(s) => s,
            None => self.add_sampler(track)?,
        };
        let t = self.project.track_mut(track)?;
        t.sel_inst = Some(sid);
        if let Some(s) = t.instruments.iter_mut().find(|s| s.id == sid).and_then(|s| s.sampler_mut()) {
            s.sample = Some(buf);
            s.sample_name = name.to_string();
            s.sample_path = path.clone();
            s.detected_hz = None;
            if let Some((n, c)) = root {
                s.settings.root = n as f64 + c as f64 / 100.0;
            }
            s.settings.start = 0.0;
            s.settings.end = 1.0;
        }
        // the sampler sends the video its sample came from. No path (an edit coming back
        // from the sample editor): same source, keep the video.
        if let Some(sl) = t.instruments.iter_mut().find(|s| s.id == sid) {
            match &path {
                Some(p) if crate::video::is_video(p) => sl.video = Some(p.clone()),
                Some(_) => sl.video = None,
                None => {}
            }
        }
        if Self::is_default_name(&t.name) {
            t.name = name.chars().take(24).collect();
        }
        self.snap_dirty = true;
        Some(sid)
    }

    /// Set (or clear) the video an instrument slot sends.
    pub fn set_slot_video(&mut self, track: u64, slot: u64, video: Option<PathBuf>) {
        if let Some(s) = self.project.track_mut(track).and_then(|t| t.instruments.iter_mut().find(|s| s.id == slot)) {
            s.video = video;
        }
    }

    /// Keep each sampler's realtime state in sync with its settings (rebuilds in the
    /// background) and collect finished rebuilds.
    pub fn sync_samplers(&mut self, pointer_down: bool) {
        while let Ok(job) = self.sampler_rx.try_recv() {
            if let Some(t) = self.project.track_mut(job.track) {
                let clips = &t.clips;
                if let Some(sl) = t.instruments.iter_mut().find(|s| s.id == job.slot) {
                    let range = (sl.key_lo, sl.key_hi, sl.transpose);
                    let Some(s) = sl.sampler_mut().and_then(|s| s.unit_mut(job.sub)) else { continue };
                    if s.building.as_deref() == Some(job.key.as_str()) {
                        s.building = None;
                    }
                    if s.settings.render_key() == job.key {
                        let rt = job.result.with_play_settings(s.settings.clone());
                        request_keys(&rt, clips.iter(), range, job.sub);
                        s.rt = Some(rt);
                        self.snap_dirty = true;
                    }
                }
            }
        }
        for t in self.project.tracks.iter_mut() {
            let track = t.id;
            let clips = &t.clips;
            for slot in t.instruments.iter_mut() {
                let sid = slot.id;
                let range = (slot.key_lo, slot.key_hi, slot.transpose);
                let Some(main) = slot.sampler_mut() else { continue };
                for sub in 0..=main.subs.len() {
                    let Some(s) = main.unit_mut(sub) else { continue };
                    let Some(sample) = s.sample.clone() else {
                        if s.rt.is_some() {
                            s.rt = None;
                            self.snap_dirty = true;
                        }
                        continue;
                    };
                    let key = s.settings.render_key();
                    let up_to_date = s.rt.as_ref().map(|r| r.key == key).unwrap_or(false);
                    // playback settings (envelope, loop, volume...) apply at once, even to a
                    // sampler that's about to be replaced by a rebuild
                    if let Some(rt) = &s.rt {
                        let merged = rt.merged(s.settings.clone());
                        if *rt.settings() != merged {
                            s.rt = Some(rt.with_merged(merged));
                            self.snap_dirty = true;
                        }
                    }
                    if !up_to_date && !s.settings.slow_prep() && (s.rt.is_none() || !pointer_down) {
                        // trimming / reversing is cheap: no need for a background job (and the
                        // sample is playable the moment it's loaded)
                        let settings = s.settings.clone();
                        let rt = SamplerRt::new(settings.clone(), prepare_source(&sample, &settings));
                        let rt = rt.with_play_settings(settings);
                        request_keys(&rt, clips.iter(), range, sub);
                        s.rt = Some(rt);
                        s.building = None;
                        self.snap_dirty = true;
                    } else if !up_to_date && s.building.as_deref() != Some(key.as_str()) && !pointer_down {
                        s.building = Some(key.clone());
                        let settings = s.settings.clone();
                        let tx = self.sampler_tx.clone();
                        std::thread::spawn(move || {
                            let src = prepare_source(&sample, &settings);
                            let rt = SamplerRt::new(settings, src);
                            let _ = tx.send(SamplerJob { track, slot: sid, sub, key, result: rt });
                        });
                    }
                }
            }
        }
    }

    /// Wait until every sampler is ready to play as it is set, for renders without a window
    /// (which has them ready long before): a project just opened has none yet.
    pub fn settle(&mut self) {
        loop {
            self.update(false);
            let samplers = self.project.tracks.iter().flat_map(|t| &t.instruments).filter_map(|s| s.sampler());
            if !samplers.flat_map(|s| (0..=s.subs.len()).filter_map(|i| s.unit(i))).any(|u| u.building.is_some()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    // ------------------------------------------------------------------ export

    /// Render the mixdown and open it in the sample editor.
    pub fn start_export(&mut self) {
        if self.export.is_some() {
            return;
        }
        let end_beats = self.project.song_end();
        if end_beats <= 0.0 {
            self.status = Some("Nothing to export: the arrangement is empty".into());
            return;
        }
        let mix = self.mixdown();
        let progress = Arc::new(AtomicU32::new(0));
        let pr = progress.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(mix(&|f| pr.store((f * 1000.0) as u32, Ordering::Relaxed)));
        });
        self.export = Some(ExportJob { rx, progress });
    }

    /// A job that renders the song offline (the song plus 2 s of tails, with trailing
    /// silence trimmed). Stops playback.
    pub fn mixdown(&self) -> impl FnOnce(&dyn Fn(f32)) -> AudioBuf + Send + 'static {
        self.mixdown_range(0.0, self.project.song_end(), true)
    }

    /// The beats a render covers (start, end).
    pub fn render_range(&self) -> (f64, f64) {
        match self.project.render.range {
            render::Range::Song => (0.0, self.project.song_end()),
            render::Range::Loop => {
                let (a, b) = (self.project.loop_start.min(self.project.loop_end), self.project.loop_start.max(self.project.loop_end));
                (a.max(0.0), b)
            }
        }
    }

    /// Offline render of beats `a..b`. With `tail`, 2 s more for reverbs and releases,
    /// with the trailing silence trimmed; without, exactly `a..b` (loops).
    pub fn mixdown_range(&self, a: f64, b: f64, tail: bool) -> impl FnOnce(&dyn Fn(f32)) -> AudioBuf + Send + 'static {
        self.mixdown_snap(a, b, tail, self.project.snapshot())
    }

    /// `mixdown_range` of a prepared snapshot (a tap, a soloed track…).
    pub fn mixdown_snap(&self, a: f64, b: f64, tail: bool, snap: project::Snap) -> impl FnOnce(&dyn Fn(f32)) -> AudioBuf + Send + 'static {
        let start = self.beat_to_sample(a) as u64;
        let len = ((self.beat_to_sample(b.max(a)) - start as f64) + if tail { 2.0 * self.sr() } else { 0.0 }).max(0.0) as u64;
        let shared = self.engine.shared.clone();
        shared.stop();
        move |progress: &dyn Fn(f32)| {
            let mut out = shared.render_offline_from(&snap, start, len, progress);
            if !tail {
                return out;
            }
            let mut end = out.len();
            while end > 0 && out.channels.iter().all(|c| c[end - 1].abs() < 1e-5) {
                end -= 1;
            }
            let keep = (end + 2000).min(out.len());
            for c in out.channels.iter_mut() {
                c.truncate(keep);
            }
            out
        }
    }

    /// The tracks that get a stem, in display order: unmuted tracks with an unmuted clip,
    /// and (with `stem_groups`) the groups holding one of them.
    pub fn stem_tracks(&self) -> Vec<u64> {
        let p = &self.project;
        let sounds = |t: &Track| t.kind != TrackKind::Group && !t.mute && t.clips.iter().any(|c| !c.muted);
        let tracks: Vec<u64> = p.tracks.iter().filter(|t| sounds(t)).map(|t| t.id).collect();
        p.tree(false)
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| match p.track(*id) {
                Some(t) if t.kind == TrackKind::Group => p.render.stem_groups && !t.mute && tracks.iter().any(|x| *x != t.id && p.contains(t.id, *x)),
                Some(_) => tracks.contains(id),
                None => false,
            })
            .collect()
    }

    /// One render per stem (named after its track), all the same length: the render range
    /// plus 2 s of tails for whole-song renders. Stops playback.
    pub fn stem_renders(&self) -> Vec<(String, render::StemFn)> {
        let (a, b) = self.render_range();
        let whole = self.project.render.range == render::Range::Song;
        let start = self.beat_to_sample(a) as u64;
        let len = ((self.beat_to_sample(b.max(a)) - start as f64) + if whole { 2.0 * self.sr() } else { 0.0 }).max(0.0) as u64;
        let shared = self.engine.shared.clone();
        shared.stop();
        self.stem_tracks()
            .into_iter()
            .map(|id| {
                let snap = match self.project.render.stem_content {
                    render::StemContent::Mix => self.project.snapshot_soloed(id),
                    render::StemContent::TrackOnly => {
                        let mut s = self.project.snapshot();
                        s.tap = Some((id, project::TapPoint::PostFader));
                        s
                    }
                };
                let shared = shared.clone();
                let name = self.project.track(id).map(|t| t.name.clone()).unwrap_or_default();
                let f: render::StemFn = Box::new(move |progress: &dyn Fn(f32)| shared.render_offline_from(&snap, start, len, progress));
                (name, f)
            })
            .collect()
    }

    /// The render that freezes track `id` (after its inserts, from the song start to its
    /// end plus 2 s), and the key it is made from. Groups can't be frozen.
    fn freeze_render(&self, id: u64) -> Result<(impl FnOnce(&dyn Fn(f32)) -> AudioBuf + Send + 'static, u64), String> {
        let t = self.project.track(id).ok_or("no such track")?;
        if t.kind == TrackKind::Group {
            return Err("Group tracks can't be frozen".into());
        }
        let mut p = self.project.clone();
        if let Some(t) = p.track_mut(id) {
            t.frozen = None;
        }
        let mut snap = p.snapshot();
        snap.tap = Some((id, project::TapPoint::PreFader));
        let len = (self.beat_to_sample(self.project.song_end()) + 2.0 * self.sr()).max(1.0) as u64;
        let shared = self.engine.shared.clone();
        shared.stop();
        let key = self.project.freeze_key(id, self.engine.sample_rate());
        Ok((move |progress: &dyn Fn(f32)| shared.render_offline_from(&snap, 0, len, progress), key))
    }

    fn set_frozen(&mut self, id: u64, audio: AudioBuf, key: u64) {
        self.push_undo();
        if let Some(t) = self.project.track_mut(id) {
            t.frozen = Some(Frozen { audio: Arc::new(audio), key });
            self.status = Some(format!("Froze {}", t.name));
        }
        self.snap_dirty = true;
    }

    /// Freeze track `id` now (blocking).
    #[cfg(test)]
    pub fn freeze_track_now(&mut self, id: u64) -> Result<(), String> {
        let (f, key) = self.freeze_render(id)?;
        let audio = f(&|_| {});
        self.set_frozen(id, audio, key);
        Ok(())
    }

    /// Freeze track `id` in the background (or refreeze it).
    pub fn freeze_track(&mut self, id: u64) {
        if self.freeze.is_some() || self.bounce.is_some() || self.render.is_some() || self.export.is_some() {
            self.status = Some("Wait for the render that's running".into());
            return;
        }
        match self.freeze_render(id) {
            Ok((f, key)) => {
                let progress = Arc::new(AtomicU32::new(0));
                let (tx, rx) = channel();
                let pr = progress.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(f(&|x| pr.store((x * 1000.0) as u32, Ordering::Relaxed)));
                });
                let name = self.project.track(id).map(|t| t.name.clone()).unwrap_or_default();
                self.status = Some(format!("Freezing {name}…"));
                self.freeze = Some(FreezeJob { track: id, key, rx, progress });
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// Write the project as a .dawproject in the background.
    pub fn save_dawproject(&mut self, path: &Path) {
        if self.freeze.is_some() || self.bounce.is_some() || self.render.is_some() || self.export.is_some() || self.exchange_save.is_some() {
            self.status = Some("Wait for the render that's running".into());
            return;
        }
        self.exchange_save = Some(exchange::write::SaveJob::start(self, path));
        self.status = Some(format!("Writing {}…", path.display()));
    }

    fn poll_exchange(&mut self) {
        let Some(job) = &self.exchange_save else { return };
        match job.poll() {
            None => self.status = Some(format!("Writing {}… {} %", job.path.display(), job.progress.load(Ordering::Relaxed) / 10)),
            Some(r) => {
                let notes: String = job.warnings.iter().map(|w| format!(". {w}")).collect();
                self.status = Some(match r {
                    Ok(()) => format!("Wrote {}{notes}", job.path.display()),
                    Err(e) => format!("Export failed: {e:#}"),
                });
                self.exchange_save = None;
            }
        }
    }

    fn poll_freeze(&mut self) {
        self.poll_listen();
        self.poll_tracking();
        self.poll_study();
        let Some(job) = &self.freeze else { return };
        if let Ok(audio) = job.rx.try_recv() {
            let (id, key) = (job.track, job.key);
            self.freeze = None;
            if self.project.track(id).is_some() {
                self.set_frozen(id, audio, key);
            }
        }
    }

    /// The render a bounce of track `id` makes (from the song start to its end plus 2 s).
    fn bounce_render(&self, id: u64, from: BounceFrom) -> Result<impl FnOnce(&dyn Fn(f32)) -> AudioBuf + Send + 'static, String> {
        if self.project.track(id).is_none() {
            return Err("no such track".into());
        }
        let snap = match from {
            BounceFrom::Mix => self.project.snapshot_soloed(id),
            BounceFrom::Inserts | BounceFrom::Fader => {
                let mut s = self.project.snapshot();
                s.tap = Some((id, if from == BounceFrom::Inserts { project::TapPoint::PreFader } else { project::TapPoint::PostFader }));
                s
            }
        };
        let len = (self.beat_to_sample(self.project.song_end()) + 2.0 * self.sr()).max(1.0) as u64;
        let shared = self.engine.shared.clone();
        shared.stop();
        Ok(move |progress: &dyn Fn(f32)| shared.render_offline_from(&snap, 0, len, progress))
    }

    /// Put a bounce of track `id` on a new audio track right under it (leading and
    /// trailing silence trimmed). One undo step. Returns the new track.
    fn apply_bounce(&mut self, id: u64, from: BounceFrom, video_only: bool, mut audio: AudioBuf) -> Result<u64, String> {
        let Some(src) = self.project.track(id).cloned() else { return Err("the track is gone".into()) };
        let silent = |audio: &AudioBuf, i: usize| audio.channels.iter().all(|c| c[i].abs() < 1e-5);
        let first = (0..audio.len()).find(|&i| !silent(&audio, i));
        let Some(first) = first else { return Err(format!("{} made no sound to bounce", src.name)) };
        let last = (0..audio.len()).rev().find(|&i| !silent(&audio, i)).unwrap_or(first);
        let keep = (last + 2000).min(audio.len());
        for c in audio.channels.iter_mut() {
            c.truncate(keep);
            c.drain(..first);
        }
        self.push_undo();
        let name = format!("{} (bounce)", src.name);
        let nb = self.project.add_track(TrackKind::Audio, &name);
        // right under the source
        if let Some(i) = self.project.tracks.iter().position(|t| t.id == nb) {
            let t = self.project.tracks.remove(i);
            let at = self.project.tracks.iter().position(|t| t.id == id).map(|i| i + 1).unwrap_or(self.project.tracks.len());
            self.project.tracks.insert(at, t);
        }
        if from != BounceFrom::Mix {
            self.project.set_parent(nb, src.parent);
        }
        let beat = self.sample_to_beat(first as f64);
        let secs = audio.len() as f64 / audio.sample_rate.max(1) as f64;
        let len = self.project.tempo().add_secs(beat, secs) - beat;
        let cid = self.project.new_id();
        let mut sends = Vec::new();
        if from == BounceFrom::Inserts {
            for s in &src.sends {
                sends.push(project::TrackSend { id: self.project.new_id(), ..*s });
            }
        }
        if let Some(t) = self.project.track_mut(nb) {
            t.color = src.color;
            if from == BounceFrom::Inserts {
                (t.volume, t.pan, t.invert, t.sends) = (src.volume, src.pan, src.invert, sends);
            } else {
                (t.volume, t.pan) = (1.0, 0.0);
            }
            let buf = Arc::new(audio);
            t.clips.push(Clip { id: cid, name: name.clone(), start: beat, len, data: ClipData::Audio(AudioClip { buf, offset: 0, gain: 1.0, video: None, path: None, video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() }), muted: false, pattern: 0, ..Default::default() });
        }
        if video_only {
            if let Some(t) = self.project.track_mut(id) {
                t.video_only = true;
            }
        }
        self.selected_track = Some(nb);
        self.status = Some(format!("Bounced {} to {name}", src.name));
        self.snap_dirty = true;
        Ok(nb)
    }

    /// Bounce now (blocking).
    #[cfg(test)]
    pub fn bounce_track_now(&mut self, id: u64, from: BounceFrom, video_only: bool) -> Result<u64, String> {
        let f = self.bounce_render(id, from)?;
        let audio = f(&|_| {});
        self.apply_bounce(id, from, video_only, audio)
    }

    /// Bounce track `id` to a new audio track, in the background.
    pub fn bounce_track(&mut self, id: u64, from: BounceFrom, video_only: bool) {
        if self.freeze.is_some() || self.bounce.is_some() || self.render.is_some() || self.export.is_some() {
            self.status = Some("Wait for the render that's running".into());
            return;
        }
        match self.bounce_render(id, from) {
            Ok(f) => {
                let progress = Arc::new(AtomicU32::new(0));
                let (tx, rx) = channel();
                let pr = progress.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(f(&|x| pr.store((x * 1000.0) as u32, Ordering::Relaxed)));
                });
                let name = self.project.track(id).map(|t| t.name.clone()).unwrap_or_default();
                self.status = Some(format!("Bouncing {name}…"));
                self.bounce = Some(BounceJob { track: id, from, video_only, rx, progress });
            }
            Err(e) => self.status = Some(e),
        }
    }

    fn poll_bounce(&mut self) {
        let Some(job) = &self.bounce else { return };
        if let Ok(audio) = job.rx.try_recv() {
            let (id, from, vo) = (job.track, job.from, job.video_only);
            self.bounce = None;
            if let Err(e) = self.apply_bounce(id, from, vo, audio) {
                self.status = Some(e);
            }
        }
    }

    /// Play track `id` live again.
    pub fn unfreeze_track(&mut self, id: u64) {
        if self.project.track(id).is_some_and(|t| t.frozen.is_some()) {
            self.push_undo();
            if let Some(t) = self.project.track_mut(id) {
                t.frozen = None;
                self.status = Some(format!("Unfroze {}", t.name));
            }
            self.snap_dirty = true;
        }
    }

    /// Render the song as the Render window says, in the background.
    pub fn start_render(&mut self) {
        self.project.video.film.enter(None);
        if self.render.is_some() || self.export.is_some() {
            return;
        }
        let (a, b) = self.render_range();
        if b - a <= 0.0 {
            self.status = Some(match self.project.render.range {
                render::Range::Song => "Nothing to render: the arrangement is empty".into(),
                render::Range::Loop => "Nothing to render: the loop region is empty".into(),
            });
            return;
        }
        let s = self.project.render.clone();
        if s.stem_render() {
            let stems = self.stem_renders();
            if stems.is_empty() {
                self.status = Some("No stems to render: no unmuted track has clips".into());
                return;
            }
            let dir = s.stem_dir(&self.project.name, self.project.path.as_deref());
            self.last_render = None;
            self.render = Some(render::start_stems(&s, stems, dir));
            return;
        }
        let out = s.out_path(&self.project.name, self.project.path.as_deref());
        if let Some(dir) = out.parent() {
            if let Err(e) = std::fs::create_dir_all(dir) {
                self.last_render = Some(Err(format!("can't make {}: {e}", dir.display())));
                return;
            }
        }
        let whole = s.range == render::Range::Song;
        let video = (s.what == render::What::Video).then(|| (crate::video::snap::VideoSnap::build(&self.project), self.video_cache.clone(), self.project.beats_to_secs(a)));
        let min_secs = match (&video, whole) {
            (Some((v, _, _)), true) => v.end_secs,
            _ => 0.0,
        };
        let sound = video.as_ref().and_then(|_| self.sound_job()).map(|f| Box::new(f) as Box<dyn FnOnce() -> _ + Send>);
        let audio = self.mixdown_range(a, b, whole);
        self.last_render = None;
        self.render = Some(render::start(&s, render::Input { audio, video, sound, min_secs }, out));
    }

    /// Give `target` the video `src` as edited by `map` (sample positions at `sr`). An
    /// unedited map uses `src` itself; otherwise a cut video is made in the background (the
    /// target shows no video until it's ready). The same edit reuses its earlier cut.
    pub fn set_edited_video(&mut self, target: VideoTarget, src: PathBuf, map: crate::video::timemap::TimeMap, sr: u32) {
        use crate::video::timemap;
        self.bakes.retain(|b| b.target != target);
        if map.is_identity(sr) {
            self.set_target_video(target, Some(src));
            return;
        }
        let out = timemap::bake_path(&src, &map, sr);
        if out.exists() {
            self.set_target_video(target, Some(out));
            return;
        }
        self.set_target_video(target, None);
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let r = timemap::bake(&src, &map, sr, &out).map(|_| out).map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
        });
        self.bakes.push(BakeJob { target, rx });
        self.status = Some("Cutting the video to match the edited sample…".into());
    }

    pub fn set_target_video(&mut self, target: VideoTarget, video: Option<PathBuf>) {
        match target {
            VideoTarget::Slot(t, s) => self.set_slot_video(t, s, video),
            VideoTarget::Sub(t, s, sub) => {
                let u = self.project.track_mut(t).and_then(|t| t.instruments.iter_mut().find(|i| i.id == s)).and_then(|i| i.sampler_mut()).and_then(|i| i.subs.get_mut(sub.wrapping_sub(1)));
                if let Some(u) = u {
                    u.video = video;
                }
            }
            VideoTarget::Clip(c) => {
                if let Some((t, i)) = self.project.find_clip_mut(c) {
                    if let ClipData::Audio(a) = &mut t.clips[i].data {
                        a.video = video;
                        a.video_at = Default::default();
                    }
                }
            }
        }
        self.forget_unused_video();
    }

    fn poll_bakes(&mut self) {
        let mut done = Vec::new();
        self.bakes.retain(|b| match b.rx.try_recv() {
            Ok(r) => {
                done.push((b.target, r));
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => {
                done.push((b.target, Err("the video cut stopped".into())));
                false
            }
        });
        for (target, r) in done {
            match r {
                Ok(p) => {
                    self.set_target_video(target, Some(p));
                    self.status = Some("Video cut to match the edited sample".into());
                }
                Err(e) => self.status = Some(format!("Could not cut the video: {e}")),
            }
        }
    }

    /// Collect a finished render (call every frame).
    pub fn poll_render(&mut self) {
        let Some(job) = &self.render else { return };
        if let Ok(r) = job.rx.try_recv() {
            self.last_render_report = if r.is_ok() { job.report.lock().clone() } else { None };
            self.status = Some(match &r {
                Ok(p) => format!("Rendered {}", p.display()) + &self.last_render_report.as_ref().map(|x| format!(" · {x}")).unwrap_or_default(),
                Err(e) => format!("Render failed: {e}"),
            });
            self.last_render = Some(r);
            self.render = None;
        }
    }

    // ------------------------------------------------------------------ per frame

    /// Pump plugin editors, collect jobs, push a new snapshot when the project changed.
    pub fn update(&mut self, pointer_down: bool) -> bool {
        let pp = crate::prof::scope("u: session, recording, plugin idle");
        self.session_tick();
        let mut busy = self.recording.is_some() || self.launcher.is_active();
        self.drain_recording();
        if busy && !self.engine.shared.is_playing() {
            self.finish_recording();
        }
        // never wait for the audio thread here: a plugin it is running gets its idle call
        // next frame (and asks for one)
        for_each_plugin(&mut self.project, |slot| match slot.plugin.try_lock() {
            Some(mut p) => {
                if p.editor_open() {
                    p.idle();
                    busy = true;
                }
            }
            None => busy = true,
        });
        drop(pp);
        let pp = crate::prof::scope("u: sync_patterns");
        self.sync_patterns();
        drop(pp);
        let pp = crate::prof::scope("u: sync_samplers");
        self.sync_samplers(pointer_down);
        drop(pp);
        let pp = crate::prof::scope("u: rest");
        let units = |s: &Sampler| (0..=s.subs.len()).filter_map(|i| s.unit(i).map(|u| u.building.is_some() || u.rt.as_ref().is_some_and(|r| r.pending() > 0))).collect::<Vec<_>>();
        if self.project.tracks.iter().flat_map(|t| t.instruments.iter()).filter_map(|s| s.sampler()).any(|s| units(s).into_iter().any(|b| b)) {
            busy = true;
        }
        if self.snap_dirty {
            self.video_snap = None;
            self.engine.shared.set_snap(self.live_snapshot());
            self.snap_dirty = false;
            self.request_all(pointer_down);
        }
        if self.fit_later && !pointer_down {
            self.request_all(false);
        }
        // the engine has the new snapshot now: free plugins nobody references any more
        self.graveyard.retain(|p| Arc::strong_count(p) > 1);
        drop(pp);
        let _pp = crate::prof::scope("u: meters+polls");
        let (m, mm) = self.engine.shared.take_meters();
        let dt = self.meter_at.elapsed().as_secs_f32().min(0.5);
        self.meter_at = std::time::Instant::now();
        let mut fed = std::collections::HashSet::new();
        for (id, v) in m {
            let e = self.meters.entry(id).or_insert([0.0; 2]);
            *e = [v[0].max(e[0] * 0.85), v[1].max(e[1] * 0.85)];
            self.peaks.entry(id).or_default().feed(v, dt);
            fed.insert(id);
        }
        for (id, p) in self.peaks.iter_mut() {
            if *id != MASTER_PEAK && !fed.contains(id) {
                p.feed([0.0; 2], dt);
            }
        }
        self.master_meter = [mm[0].max(self.master_meter[0] * 0.85), mm[1].max(self.master_meter[1] * 0.85)];
        self.peaks.entry(MASTER_PEAK).or_default().feed(mm, dt);
        let falling = self.peaks.values().any(|p| p.active());
        self.poll_render();
        self.poll_freeze();
        self.poll_exchange();
        self.poll_bounce();
        if self.freeze.is_some() || self.bounce.is_some() {
            busy = true;
        }
        self.poll_bakes();
        if !self.bakes.is_empty() {
            busy = true;
        }
        busy || self.engine.shared.is_playing() || self.export.is_some() || self.render.is_some() || self.master_meter[0] > 0.001 || falling
    }

    /// Ask every sampler for the renders its track's notes need.
    fn request_all(&mut self, pointer_down: bool) {
        self.fit_later = false;
        let tempo = self.project.tempo();
        for t in &self.project.tracks {
            for sl in &t.instruments {
                let Some(s) = sl.sampler() else { continue };
                for u in 0..=s.subs.len() {
                    let Some(rt) = s.unit(u).and_then(|s| s.rt.as_ref()) else { continue };
                    let range = (sl.key_lo, sl.key_hi, sl.transpose);
                    let slots = t.slots.iter().flatten().map(|s| &s.clip);
                    if !rt.settings().stretch.per_note() {
                        request_keys(rt, t.clips.iter().chain(slots), range, u);
                    } else if pointer_down {
                        self.fit_later = true;
                    } else {
                        request_notes(rt, t.clips.iter().chain(slots), range, u, &tempo);
                    }
                }
            }
        }
    }

    /// Have the keys around the selected track's samples ready before they are played.
    pub fn request_ahead(&self) {
        let Some(t) = self.selected_track.and_then(|t| self.project.track(t)).filter(|t| t.frozen.is_none()) else { return };
        for sl in &t.instruments {
            let Some(s) = sl.sampler() else { continue };
            for rt in (0..=s.subs.len()).filter_map(|i| s.unit(i)).filter_map(|u| u.rt.as_ref()) {
                let root = rt.settings().root.clamp(0.0, 127.0) as i32;
                let lo = (sl.key_lo.min(sl.key_hi) as i32 + sl.transpose).clamp(0, 127);
                let hi = (sl.key_hi.max(sl.key_lo) as i32 + sl.transpose).clamp(0, 127);
                rt.request_ahead((root - 12).clamp(lo, hi) as u8, (root + 12).clamp(lo, hi) as u8, 60.0 / self.project.tempo().bpm(self.position_beats()).max(1.0));
            }
        }
    }

    /// Live note from the UI (keyboard / piano roll) on the selected track.
    /// Ask the track's samplers to render `key` (for live notes), on the piano roll's sub-sampler.
    pub fn request_key(&self, track: u64, key: u8) {
        let sub = self.pr.sub;
        if let Some(t) = self.project.track(track) {
            for sl in t.instruments.iter().filter(|s| s.key_lo <= key && key <= s.key_hi) {
                let s = sl.sampler();
                let rt = s.and_then(|s| s.unit(sub as usize)).and_then(|u| u.rt.as_ref()).or_else(|| s.and_then(|s| s.rt.as_ref()));
                if let Some(rt) = rt {
                    let key = (key as i32 + sl.transpose).clamp(0, 127) as u8;
                    rt.request_note(key, 0.0, 60.0 / self.project.tempo().bpm(self.position_beats()).max(1.0), 0, 0.0, renderpool::Rank::Now);
                }
            }
        }
    }

    /// The tracks MIDI inputs play: the armed instrument tracks, else the selected track
    /// (not a group or a frozen track).
    pub fn midi_targets(&self) -> Vec<u64> {
        let playable = |t: &&Track| t.kind == TrackKind::Instrument && t.frozen.is_none();
        let armed: Vec<u64> = self.project.tracks.iter().filter(playable).filter(|t| t.armed).map(|t| t.id).collect();
        if !armed.is_empty() {
            return armed;
        }
        self.selected_track.and_then(|id| self.project.track(id)).filter(|t| playable(t)).map(|t| vec![t.id]).unwrap_or_default()
    }

    /// Messages from the MIDI inputs (after the sustain pedal), for recording and MIDI learn.
    /// Start MIDI learn for `target` (`name` for the status line).
    pub fn learn_midi(&mut self, target: automation::Target, name: &str) {
        self.learning = Some(target);
        self.status = Some(format!("MIDI learn: move a controller to map it to {name} (Automation window > MIDI mappings to cancel)"));
    }

    /// A controller (or pitch bend, `cc` 255) moved to `v` (0..1): finish MIDI learn, or move
    /// the knobs mapped to it once it has picked them up (soft takeover).
    pub fn midi_cc(&mut self, ch: u8, cc: u8, v: f32) {
        if let Some(target) = self.learning.take() {
            self.push_undo();
            self.project.midi_map.retain(|m| m.target != target && (m.ch, m.cc) != (ch, cc));
            self.project.midi_map.push(MidiMap { ch, cc, target, picked: false, last: None, prev_in: Some(v) });
            let what = if cc == crate::midi_in::BEND_CC { "pitch bend".to_string() } else { format!("CC {cc}") };
            self.status = Some(format!("Mapped {what} (channel {}): move it to the knob's value to take over", ch + 1));
            return;
        }
        let mut changed = false;
        for i in 0..self.project.midi_map.len() {
            let m = &self.project.midi_map[i];
            if (m.ch, m.cc) != (ch, cc) {
                continue;
            }
            let target = m.target;
            let Some(cur) = self.project.target_value(target) else { continue };
            let m = &mut self.project.midi_map[i];
            // moved another way since: pick it up again
            if m.last.is_some_and(|l| (l - cur).abs() > 1e-3) {
                m.picked = false;
            }
            let crossed = m.prev_in.is_some_and(|p| (p - cur) * (v - cur) <= 0.0);
            if !m.picked && ((v - cur).abs() < 0.02 || crossed) {
                m.picked = true;
            }
            m.prev_in = Some(v);
            if m.picked {
                m.last = Some(v);
                changed |= self.project.set_target_base(target, v);
            } else {
                m.last = None;
            }
        }
        if changed {
            self.snap_dirty = true;
        }
    }

    pub fn midi_in(&mut self, msgs: &[(std::time::Instant, crate::midi_in::MidiMsg)]) {
        use crate::midi_in::{MidiMsg, BEND_CC};
        for (_, m) in msgs {
            match *m {
                MidiMsg::Cc { ch, cc, value } => self.midi_cc(ch, cc, value as f32 / 127.0),
                MidiMsg::Bend { ch, value } if self.learning.is_some() || self.project.midi_map.iter().any(|x| x.cc == BEND_CC) => self.midi_cc(ch, BEND_CC, value as f32 / 16383.0),
                _ => {}
            }
        }
        if self.midi_take.is_some() && self.engine.shared.is_playing() {
            let tempo = self.project.tempo();
            let now_secs = tempo.secs(self.position_beats());
            for (at, m) in msgs {
                let beat = tempo.beat((now_secs - at.elapsed().as_secs_f64()).max(0.0));
                self.take_midi(beat, *m);
            }
        }
    }

    pub fn live_note(&mut self, track: u64, key: u8, on: bool) {
        let e = if on { plugins::MidiEvent::note_on(0, key, self.pr.last_vel) } else { plugins::MidiEvent::note_off(0, key) };
        let sub = self.pr.sub;
        if on {
            self.request_key(track, key);
            // samplers play it on the sub-sampler picked in the piano roll
            if sub > 0 {
                self.engine.shared.send_live(track, plugins::MidiEvent::sub(0, key, sub));
            }
        }
        self.engine.shared.send_live(track, e);
    }

    /// Add an empty sub-sampler to a sampler slot and show it. Returns its number (1..).
    pub fn add_sub_sampler(&mut self, track: u64, slot: u64) -> Option<usize> {
        let s = self.project.track_mut(track)?.instruments.iter_mut().find(|s| s.id == slot)?.sampler_mut()?;
        if s.subs.len() >= sampler::MAX_SUBS {
            self.status = Some(format!("A sampler holds up to {} sub-samplers", sampler::MAX_SUBS));
            return None;
        }
        self.push_undo();
        let s = self.project.track_mut(track)?.instruments.iter_mut().find(|s| s.id == slot)?.sampler_mut()?;
        // a new sub-sampler starts with the main one's settings (root, pitch engine, envelope…)
        let settings = s.settings.clone();
        s.subs.push(SubSampler { s: Sampler { settings, ..Default::default() }, video: None });
        s.sel_sub = s.subs.len();
        self.snap_dirty = true;
        Some(s.subs.len())
    }

    /// Remove sub-sampler `sub` (1..); notes that played it, and those of the ones after it,
    /// keep pointing at the same sounds.
    pub fn remove_sub_sampler(&mut self, track: u64, slot: u64, sub: usize) {
        if sub == 0 {
            return;
        }
        self.push_undo();
        let Some(t) = self.project.track_mut(track) else { return };
        let Some(s) = t.instruments.iter_mut().find(|s| s.id == slot).and_then(|s| s.sampler_mut()) else { return };
        if sub > s.subs.len() {
            return;
        }
        s.subs.remove(sub - 1);
        s.sel_sub = s.sel_sub.min(s.subs.len());
        for c in t.clips.iter_mut() {
            if let ClipData::Midi(ns) = &mut c.data {
                for n in ns.iter_mut() {
                    match (n.sub as usize).cmp(&sub) {
                        std::cmp::Ordering::Equal => n.sub = 0,
                        std::cmp::Ordering::Greater => n.sub -= 1,
                        std::cmp::Ordering::Less => {}
                    }
                }
            }
        }
        self.snap_dirty = true;
    }

    /// Load a sample into sub-sampler `sub` of a sampler slot (0: the main sample).
    pub fn load_sample_into_sub(&mut self, track: u64, slot: u64, sub: usize, buf: Arc<AudioBuf>, name: &str, path: Option<PathBuf>, root: Option<(u8, f32)>) -> Option<u64> {
        if sub == 0 {
            return self.load_sample_into(track, Some(slot), buf, name, path, root);
        }
        let t = self.project.track_mut(track)?;
        let s = t.instruments.iter_mut().find(|s| s.id == slot)?.sampler_mut()?;
        let u = s.subs.get_mut(sub - 1)?;
        u.s.sample = Some(buf);
        u.s.sample_name = name.to_string();
        u.s.sample_path = path.clone();
        u.s.detected_hz = None;
        if let Some((n, c)) = root {
            u.s.settings.root = n as f64 + c as f64 / 100.0;
        }
        u.s.settings.start = 0.0;
        u.s.settings.end = 1.0;
        match &path {
            Some(p) if crate::video::is_video(p) => u.video = Some(p.clone()),
            Some(_) => u.video = None,
            None => {}
        }
        self.snap_dirty = true;
        Some(slot)
    }
}

/// Ask a sampler that fits its sample to the notes for each length they need.
fn request_notes<'a>(rt: &SamplerRt, clips: impl Iterator<Item = &'a Clip>, slot: (u8, u8, i32), sub: usize, tempo: &tempo::Tempo) {
    let mut asked = std::collections::HashSet::new();
    for c in clips.filter(|c| c.is_midi()) {
        for n in c.played_notes().iter().filter(|n| !n.slide && n.sub as usize == sub && (slot.0..=slot.1).contains(&n.key)) {
            let at = c.start + n.start;
            let len = tempo.dur(at, c.start + (n.start + n.len).min(c.len));
            let spb = 60.0 / tempo.bpm(at).max(1.0);
            let key = (n.key as i32 + slot.2).clamp(0, 127) as u8;
            if asked.insert((key, (len * 1000.0).round() as u64, spb.to_bits(), n.syl, n.syl_off.to_bits())) {
                rt.request_note(key, len, spb, n.syl, n.syl_off, renderpool::Rank::Needed);
            }
        }
    }
}

/// Ask a sampler (sub-sampler `sub`) to render the keys the clips play on it.
fn request_keys<'a>(rt: &SamplerRt, clips: impl Iterator<Item = &'a Clip>, slot: (u8, u8, i32), sub: usize) {
    if !rt.settings().needs_render() || rt.settings().stretch.per_note() {
        return;
    }
    let mut keys = [false; 128];
    for c in clips {
        if let ClipData::Midi(n) = &c.data {
            for n in n.iter().filter(|n| !n.slide && n.sub as usize == sub) {
                keys[n.key as usize & 127] = true;
            }
        }
    }
    for (k, used) in keys.iter().enumerate() {
        if *used {
            if (slot.0 as usize..=slot.1 as usize).contains(&k) {
                rt.request((k as i32 + slot.2).clamp(0, 127) as u8);
            }
        }
    }
}

pub fn for_each_plugin(p: &mut Project, mut f: impl FnMut(&mut PluginSlot)) {
    for t in p.tracks.iter_mut() {
        for i in t.instruments.iter_mut() {
            if let InstKind::Plugin(s) = &mut i.kind {
                f(s);
            }
        }
        for s in t.fx.iter_mut() {
            f(s);
        }
    }
    for s in p.master_fx.iter_mut() {
        f(s);
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::{Note, TrackKind};
    use crate::daw::sampler::SamplerSettings;

    fn peak(x: &[f32], sr: f64, a: f64, b: f64) -> f32 {
        x[(a * sr / 1000.0) as usize..(b * sr / 1000.0) as usize].iter().fold(0.0f32, |m, v| m.max(v.abs()))
    }

    /// An (unedited) editor video reaches a sampler or one of its sub-samplers.
    #[test]
    fn video_reaches_sub_samplers() {
        use crate::video::timemap::TimeMap;
        let mut d = DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let buf = Arc::new(AudioBuf::new(1, 4410, 44100));
        let sid = d.load_sample_into(tid, None, buf.clone(), "a", None, None).unwrap();
        let sub = d.add_sub_sampler(tid, sid).unwrap();
        let map = TimeMap::identity(4410, 44100);
        d.set_edited_video(VideoTarget::Slot(tid, sid), "main.mp4".into(), map.clone(), 44100);
        d.set_edited_video(VideoTarget::Sub(tid, sid, sub), "sub.mp4".into(), map, 44100);
        let slot = d.project.track(tid).unwrap().instruments.iter().find(|s| s.id == sid).unwrap();
        assert_eq!(slot.video.as_deref(), Some(std::path::Path::new("main.mp4")));
        assert_eq!(slot.sampler().unwrap().subs[sub - 1].video.as_deref(), Some(std::path::Path::new("sub.mp4")));
    }

    /// Automation lanes and LFOs change the rendered audio.
    #[test]
    fn slide_notes_render() {
        let sr = 44100u32;
        let ch: Vec<f32> = (0..sr as usize * 6).map(|i| (i as f64 * 2.0 * std::f64::consts::PI * 261.63 / sr as f64).sin() as f32 * 0.5).collect();
        let buf = Arc::new(AudioBuf { channels: vec![ch], sample_rate: sr });
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        d.load_sample_into(tid, None, buf, "tone", None, Some((60, 0.0)));
        d.add_midi_clip(tid, 0.0, 8.0).unwrap();
        d.update(false);
        let render = |d: &DawState| {
            let shared = engine::Shared::offline(sr);
            shared.render_offline(&d.project.snapshot(), sr as u64 * 3, &|_| {}).channels[0].clone()
        };
        let hz = |x: &[f32], a: f64, b: f64| {
            let w = &x[(a * sr as f64) as usize..(b * sr as f64) as usize];
            let zc = w.windows(2).filter(|p| (p[0] < 0.0) != (p[1] < 0.0)).count();
            zc as f64 / 2.0 / (b - a)
        };
        // a slide note alone is silent
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 72, vel: 127, selected: false, slide: true, ..Default::default() });
        let o = render(&d);
        assert!(o.iter().all(|v| v.abs() < 1e-6), "a slide note makes no sound");
        // C5 held; a slide to C6 at beat 2 (1 s) over one beat (0.5 s)
        d.selected_notes_mut().unwrap().clear();
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 8.0, key: 60, vel: 127, selected: false, slide: false, ..Default::default() });
        d.selected_notes_mut().unwrap().push(Note { start: 2.0, len: 1.0, key: 72, vel: 127, selected: false, slide: true, ..Default::default() });
        let o = render(&d);
        let (before, mid, after) = (hz(&o, 0.2, 0.9), hz(&o, 1.2, 1.3), hz(&o, 1.7, 2.4));
        println!("slide: {before:.1} Hz, {mid:.1} Hz, {after:.1} Hz");
        assert!((before - 261.63).abs() < 3.0, "before the slide: {before}");
        assert!(mid > 300.0 && mid < 480.0, "gliding: {mid}");
        assert!((after - 523.25).abs() < 5.0, "after the slide: {after}");
        // the slide survives a save / load
        let dir = std::env::temp_dir().join(format!("karvus_slide_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.karvus");
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let n: Vec<Note> = d.project.tracks.iter().flat_map(|t| t.clips.iter()).filter_map(|c| if let ClipData::Midi(n) = &c.data { Some(n.clone()) } else { None }).flatten().collect();
        assert_eq!(n.iter().filter(|n| n.slide).count(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn automation_and_lfo_render() {
        use crate::daw::automation::*;
        let sr = 44100u32;
        let ch: Vec<f32> = (0..sr as usize * 6).map(|i| (i as f64 * 2.0 * std::f64::consts::PI * 261.63 / sr as f64).sin() as f32 * 0.5).collect();
        let buf = Arc::new(AudioBuf { channels: vec![ch], sample_rate: sr });
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        d.load_sample_into(tid, None, buf, "tone", None, Some((60, 0.0)));
        d.add_midi_clip(tid, 0.0, 8.0).unwrap();
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 8.0, key: 60, vel: 127, selected: false, slide: false, ..Default::default() });
        d.update(false);
        let render = |d: &DawState| {
            let shared = engine::Shared::offline(sr);
            shared.render_offline(&d.project.snapshot(), sr as u64 * 4, &|_| {}).channels[0].clone()
        };
        let pk = |x: &[f32], a: f64, b: f64| x[(a * sr as f64) as usize..(b * sr as f64) as usize].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        // a fade in over 4 beats (2 s)
        d.project.automation.lanes.push(Lane {
            id: 1,
            target: Target::TrackVolume(tid),
            enabled: true,
            clips: Vec::new(),
            points: vec![Point { beat: 0.0, value: 0.0, curve: 0.0, ease: Default::default() }, Point { beat: 4.0, value: vol_to_norm(1.0), curve: 0.0, ease: Default::default() }],
        });
        let o = render(&d);
        let (a, b, c) = (pk(&o, 0.1, 0.3), pk(&o, 0.9, 1.1), pk(&o, 2.5, 3.0));
        println!("fade in: {a:.3} {b:.3} {c:.3}");
        assert!(a < b * 0.4 && b < c * 0.7, "lane fade");
        // a 1/4-note square LFO on the master volume chops the sound
        d.project.automation.lanes.clear();
        d.project.automation.lfos.push(Lfo { id: 2, shape: Shape::Square, beats: 1.0, skew: 0.5, routes: vec![Route { target: Target::MasterVolume, amount: -1.0, base: 0.5 }], ..Default::default() });
        let o = render(&d);
        // square high in the first half of every beat (0.5 s): amount -1 mutes it there
        let (on, off) = (pk(&o, 0.3, 0.45), pk(&o, 0.05, 0.2));
        println!("lfo gate: off {off:.3} on {on:.3}");
        assert!(off < 0.02 && on > 0.1, "lfo gate");
    }

    /// A note-triggered LFO restarts on every note (a free one follows the song), and an ADSR
    /// modulator opens on each note.
    #[test]
    fn note_triggered_modulators() {
        use crate::daw::automation::*;
        let sr = 44100u32;
        let ch: Vec<f32> = (0..sr as usize * 6).map(|i| (i as f64 * 2.0 * std::f64::consts::PI * 261.63 / sr as f64).sin() as f32 * 0.5).collect();
        let buf = Arc::new(AudioBuf { channels: vec![ch], sample_rate: sr });
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        d.load_sample_into(tid, None, buf, "tone", None, Some((60, 0.0)));
        d.add_midi_clip(tid, 0.0, 8.0).unwrap();
        // two notes; the second starts off the beat grid, at beat 1.3 (0.65 s)
        let notes = d.selected_notes_mut().unwrap();
        notes.push(Note { start: 0.0, len: 0.75, key: 60, vel: 127, selected: false, slide: false, ..Default::default() });
        notes.push(Note { start: 1.3, len: 1.5, key: 60, vel: 64, selected: false, slide: false, ..Default::default() });
        d.update(false);
        let render = |d: &DawState| {
            let shared = engine::Shared::offline(sr);
            shared.render_offline(&d.project.snapshot(), sr as u64 * 2, &|_| {}).channels[0].clone()
        };
        let pk = |x: &[f32], a: f64, b: f64| x[(a * sr as f64) as usize..(b * sr as f64) as usize].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        // a 1/4-note square, muting the first half of its cycle
        let gate = Lfo { id: 2, shape: Shape::Square, beats: 1.0, skew: 0.5, routes: vec![Route { target: Target::TrackVolume(tid), amount: -1.0, base: 0.5 }], ..Default::default() };
        d.project.automation.lfos = vec![Lfo { trigger: Trigger::Note, ..gate.clone() }];
        let o = render(&d);
        // retriggered at 0.65 s: muted until 0.9 s, open until 1.15 s
        let (muted, open) = (pk(&o, 0.7, 0.86), pk(&o, 0.95, 1.1));
        println!("note LFO: muted {muted:.3} open {open:.3}");
        assert!(muted < 0.02 && open > 0.1, "note-triggered gate");
        // free: the song's grid instead (open from beat 1.5 = 0.75 s to 1.0 s)
        d.project.automation.lfos = vec![gate.clone()];
        let o = render(&d);
        let (open, muted) = (pk(&o, 0.78, 0.95), pk(&o, 1.03, 1.2));
        println!("free LFO: open {open:.3} muted {muted:.3}");
        assert!(open > 0.1 && muted < 0.02, "free gate");
        // ADSR: a short pluck on the track volume (static volume 0)
        d.project.track_mut(tid).unwrap().volume = 0.0;
        let env = Lfo { id: 3, kind: Kind::Envelope, attack: 0.002, decay: 0.08, sustain: 0.0, release: 0.05, bipolar: false, routes: vec![Route { target: Target::TrackVolume(tid), amount: 1.0, base: 0.0 }], ..Default::default() };
        d.project.automation.lfos = vec![env];
        d.snap_dirty = true;
        d.update(false);
        let o = render(&d);
        let (hit1, gap, hit2) = (pk(&o, 0.0, 0.05), pk(&o, 0.3, 0.6), pk(&o, 0.65, 0.7));
        println!("adsr: {hit1:.3} {gap:.3} {hit2:.3}");
        assert!(hit1 > 0.1 && hit2 > 0.1 && gap < 0.01, "plucks on each note");
        // velocity: the second note (64) opens the gate about half as wide
        // (the sampler itself also plays the softer note quieter: divide that out)
        d.project.automation.lfos.clear();
        d.project.track_mut(tid).unwrap().volume = 1.0;
        d.snap_dirty = true;
        d.update(false);
        let o = render(&d);
        let plain = pk(&o, 0.8, 1.0) / pk(&o, 0.1, 0.3);
        d.project.track_mut(tid).unwrap().volume = 0.0;
        let vel = Lfo { id: 4, kind: Kind::Expression, expr: Expr::Velocity, bipolar: false, routes: vec![Route { target: Target::TrackVolume(tid), amount: 1.0, base: 0.0 }], ..Default::default() };
        d.project.automation.lfos = vec![vel];
        d.snap_dirty = true;
        d.update(false);
        let o = render(&d);
        let (a, b) = (pk(&o, 0.1, 0.3), pk(&o, 0.8, 1.0));
        let ratio = b / a / plain;
        println!("velocity: {a:.3} {b:.3} (x{ratio:.3} beyond the sampler's own)");
        assert!((ratio - 64.0 / 127.0).abs() < 0.05, "velocity scales: {ratio}");
        // KARVUS_MOD_PROJECT=FILE saves a project with one of each modulator (for screenshots)
        if let Ok(path) = std::env::var("KARVUS_MOD_PROJECT") {
            let r = |amount| vec![Route { target: Target::TrackVolume(tid), amount, base: 0.5 }];
            d.project.track_mut(tid).unwrap().volume = 1.0;
            d.project.automation.lfos = vec![
                Lfo { id: 10, name: "Note LFO".into(), trigger: Trigger::Note, delay: 0.5, fade: 1.0, routes: r(-0.5), ..gate.clone() },
                Lfo { id: 11, name: "Pluck".into(), kind: Kind::Envelope, bipolar: false, routes: r(0.4), ..Default::default() },
                Lfo { id: 12, name: "Steps".into(), kind: Kind::Steps, beats: 0.25, glide: 0.3, bipolar: false, routes: r(0.3), ..Default::default() },
                Lfo { id: 13, name: "Velocity".into(), kind: Kind::Expression, bipolar: false, routes: r(0.3), ..Default::default() },
            ];
            d.project.automation.next_id = 20;
            file::save(&d, std::path::Path::new(&path)).unwrap();
        }
    }

    /// Automation targets and pattern links survive a save / load (ids change on load).
    #[test]
    fn automation_and_patterns_round_trip() {
        use crate::daw::automation::*;
        let mut d = DawState::new();
        let t0 = d.project.tracks[0].id;
        let t1 = d.project.tracks[1].id;
        let slot = d.project.tracks[0].instruments[0].id;
        let c = d.add_midi_clip(t0, 0.0, 4.0).unwrap();
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 60, vel: 100, selected: false, slide: false, ..Default::default() });
        let pat = d.project.clip(c).unwrap().1.pattern;
        d.insert_pattern(pat, None, 4.0);
        d.add_midi_clip(t0, 8.0, 4.0).unwrap();
        d.project.automation.lanes.push(Lane { id: 1, target: Target::TrackVolume(t1), enabled: true, clips: Vec::new(), points: vec![Point { beat: 2.0, value: 0.25, curve: 0.3, ease: Default::default() }] });
        let vfx = d.project.track_mut(t1).unwrap().video.add_fx(crate::video::fx::VideoFx::new(crate::video::fx::VideoFxType::Opacity));
        d.project.automation.lanes.push(Lane { id: 3, target: Target::VideoFx { track: t1, fx: vfx, param: 0 }, enabled: true, clips: Vec::new(), points: vec![Point { beat: 0.0, value: 0.5, curve: 0.0, ease: Default::default() }] });
        let route = |t| Route { target: t, amount: 0.5, base: 0.5 };
        d.project.automation.lfos.push(Lfo { id: 2, routes: vec![route(Target::TrackPan(t0)), route(Target::SlotVolume(t0, slot))], kind: Kind::Steps, trigger: Trigger::Single, source: Some(t1), steps: vec![0.1, 0.9], ..Default::default() });
        let dir = std::env::temp_dir().join(format!("karvus_rt_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rt.karvus");
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let (n0, n1) = (d.project.tracks[0].id, d.project.tracks[1].id);
        let nslot = d.project.tracks[0].instruments[0].id;
        let a = &d.project.automation;
        assert_eq!(a.lanes[0].target, Target::TrackVolume(n1));
        assert_eq!(a.lanes[0].points, vec![Point { beat: 2.0, value: 0.25, curve: 0.3, ease: Default::default() }]);
        assert_eq!(a.lanes[1].target, Target::VideoFx { track: n1, fx: vfx, param: 0 }, "video effect target");
        assert_eq!(a.lfos[0].routes.iter().map(|r| r.target).collect::<Vec<_>>(), vec![Target::TrackPan(n0), Target::SlotVolume(n0, nslot)]);
        assert_eq!((a.lfos[0].kind, a.lfos[0].trigger, a.lfos[0].source, a.lfos[0].steps.clone()), (Kind::Steps, Trigger::Single, Some(n1), vec![0.1, 0.9]), "modulator settings and source track");
        let pats = d.patterns();
        assert_eq!(pats.iter().map(|p| p.count).collect::<Vec<_>>(), vec![2, 1], "links kept");
    }

    /// A project naming a plugin file outside the plugin folders (and never loaded by the
    /// user) doesn't load it: opening a project must not run code it points at.
    #[test]
    fn project_cannot_load_unknown_plugin() {
        let mut d = DawState::new();
        let t0 = d.project.tracks[0].id;
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(t0), &r);
        let dir = std::env::temp_dir().join(format!("karvus_untrusted_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.karvus");
        file::save(&d, &path).unwrap();
        let evil = dir.join("evil.clap");
        std::fs::write(&evil, b"not a plugin").unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let fx = &mut v["tracks"][0]["fx"][0];
        fx["format"] = "CLAP".into();
        fx["path"] = evil.display().to_string().into();
        std::fs::write(&path, v.to_string()).unwrap();
        assert!(!crate::plugins::is_trusted(&PluginRef { format: crate::plugins::Format::Clap, path: evil.clone(), sub_id: None, name: String::new() }));
        let w = file::load(&mut d, &path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(d.project.tracks[0].fx.is_empty(), "untrusted plugin was loaded");
        assert!(w.iter().any(|w| w.contains("not an installed plugin")), "warnings: {w:?}");
    }

    /// A built-in device in a track's FX chain and on the master keeps its settings across
    /// save / load, and processes audio in the engine's render.
    #[test]
    fn builtin_fx_round_trip() {
        let mut d = DawState::new();
        let t0 = d.project.tracks[0].id;
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(t0), &r);
        d.add_fx(None, &r);
        let sh = d.project.tracks[0].fx[0].builtin.clone().expect("builtin handle");
        sh.set(0, -12.0);
        sh.set(3, 1.0);
        d.project.master_fx[0].builtin.as_ref().unwrap().set(1, 0.5);
        let dir = std::env::temp_dir().join(format!("karvus_bi_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bi.karvus");
        file::save(&d, &path).unwrap();
        if let Ok(keep) = std::env::var("KARVUS_KEEP_TEST_PROJECT") {
            file::save(&d, std::path::Path::new(&keep)).unwrap();
        }
        let w = file::load(&mut d, &path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(w.is_empty(), "warnings: {w:?}");
        let fx = &d.project.tracks[0].fx[0];
        assert_eq!(fx.r.format, crate::plugins::Format::Builtin);
        let sh = fx.builtin.as_ref().expect("handle after load");
        assert_eq!((sh.get(0), sh.get(3)), (-12.0, 1.0));
        assert_eq!(d.project.master_fx[0].builtin.as_ref().unwrap().get(1), 0.5);
    }

    /// Copying an effect chain to another track makes new instances with the same settings.
    /// Undo covers every kind of change, one checkpoint per step: track settings, effects
    /// (and built-in device knobs), removed tracks with their plugins, video scenes.
    #[test]
    fn undo_everything() {
        let mut d = DawState::new();
        d.checkpoint();
        let t0 = d.project.tracks[0].id;
        let vol0 = d.project.tracks[0].volume;
        // a mixer change
        d.project.tracks[0].volume = 0.3;
        d.checkpoint();
        // an effect, then a knob on it
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(t0), &r);
        d.checkpoint();
        let sh = d.project.tracks[0].fx[0].builtin.clone().unwrap();
        sh.set(0, -6.0);
        d.checkpoint();
        // a scene
        let id = d.project.video.new_id();
        d.project.video.scenes.push(crate::video::model::Scene::auto(id, "S", &[]));
        d.checkpoint();
        // nothing changed: no step
        d.checkpoint();
        assert_eq!(d.undo.len(), 4);
        // the track goes, with its effect
        let plugin = d.project.tracks[0].fx[0].plugin.clone();
        d.remove_track(t0);
        assert_eq!(d.project.tracks.len(), 1);
        d.undo();
        assert_eq!(d.project.tracks.len(), 2);
        assert!(Arc::ptr_eq(&d.project.tracks[0].fx[0].plugin, &plugin), "the same plugin comes back");
        d.undo();
        assert!(d.project.video.scenes.is_empty());
        d.undo();
        assert_eq!(sh.get(0), 0.0, "knob undone");
        d.undo();
        assert!(d.project.tracks[0].fx.is_empty());
        d.undo();
        assert_eq!(d.project.tracks[0].volume, vol0);
        d.undo();
        assert_eq!(d.project.tracks[0].volume, vol0, "nothing more to undo");
        for _ in 0..4 {
            d.redo();
        }
        assert_eq!((d.project.tracks[0].volume, d.project.tracks[0].fx.len(), sh.get(0), d.project.video.scenes.len()), (0.3, 1, -6.0, 1));
        // a new edit drops the redo steps
        d.redo();
        assert_eq!(d.project.tracks.len(), 1);
        d.undo();
        d.project.bpm = 99.0;
        d.checkpoint();
        assert!(d.redo.is_empty());
        // and a project's name / path aren't part of it
        d.project.path = Some("/x.karvus".into());
        d.undo();
        assert_eq!(d.project.path, Some("/x.karvus".into()));
        assert_ne!(d.project.bpm, 99.0);
    }

    /// An autosave writes the project and its audio (audio once, while unchanged), a
    /// crashed process's copy is found, and recovering it keeps the project's own path.
    #[test]
    fn autosave_and_recover() {
        let dir = std::env::temp_dir().join(format!("karvus_autosave_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut d = DawState::new();
        let t = d.project.tracks[0].id;
        let buf = Arc::new(AudioBuf::from_channels(vec![vec![0.25; 4800]], 48000));
        d.load_sample_into(t, None, buf, "kick", None, None);
        d.project.bpm = 133.0;
        d.project.path = Some("/somewhere/song.karvus".into());
        d.project.name = "song".into();
        // a process id that isn't running
        let path = dir.join("4000000001.karvus");
        let mut a = file::Autosave::at(path.clone());
        a.save(&d).unwrap();
        a.wait();
        let wavs = |p: &Path| std::fs::read_dir(p).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "wav")).map(|e| (e.file_name(), e.metadata().unwrap().modified().unwrap())).collect::<Vec<_>>();
        let files = path.with_file_name("4000000001_files");
        let first = wavs(&files);
        assert_eq!(first.len(), 1);
        // the sample is written once
        d.project.bpm = 134.0;
        std::thread::sleep(std::time::Duration::from_millis(20));
        a.save(&d).unwrap();
        a.wait();
        assert_eq!(wavs(&files), first);
        let found = file::find_recoverable(&dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].original, Some("/somewhere/song.karvus".into()));
        let mut e = DawState::new();
        file::recover(&mut e, &found[0]).unwrap();
        assert_eq!(e.project.bpm, 134.0);
        assert_eq!(e.project.path, Some("/somewhere/song.karvus".into()));
        assert!(e.project.tracks[0].instruments[0].sampler().unwrap().sample.is_some());
        assert!(e.unsaved());
        file::remove_autosave(&found[0].file);
        assert!(file::find_recoverable(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A compressor keyed by another track ducks its own track while the key plays (even
    /// with the key muted), whichever order the tracks are in; the routing is saved.
    #[test]
    fn clip_fades() {
        use project::{ClipData, Fade};
        let sr = 48_000u32;
        let mut d = DawState::new();
        d.project.bpm = 120.0; // 1 beat = 0.5 s
        let tid = d.project.add_track(TrackKind::Audio, "Fades");
        let dc = vec![0.5f32; sr as usize * 4];
        let cid = d.add_audio_clip(Some(tid), 0.0, Arc::new(AudioBuf::from_channels(vec![dc.clone(), dc], sr)), "dc", None);
        let render = |d: &DawState| engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64 * 2, &|_| {}).channels[0].clone();
        let full = render(&d)[sr as usize / 2];
        assert!(full > 0.1);
        {
            let (t, i) = d.project.find_clip_mut(cid).unwrap();
            t.clips[i].len = 3.0; // ends inside its audio, at 1.5 s
            if let ClipData::Audio(a) = &mut t.clips[i].data {
                a.fade_in = Fade { len: 1.0, curve: 0.0 };
                a.fade_out = Fade { len: 0.5, curve: 1.0 };
            }
        }
        let out = render(&d);
        let at = |s: f64| out[(s * sr as f64) as usize] / full;
        assert!(at(0.0).abs() < 0.01, "silent at the start");
        assert!((at(0.25) - 0.5).abs() < 0.02, "half way through a straight fade in: {}", at(0.25));
        assert!((at(0.75) - 1.0).abs() < 0.01);
        // the exponential fade out (curve 1: t^4) is at 1/16 half way
        assert!((at(1.375) - 0.0625).abs() < 0.02, "curved fade out: {}", at(1.375));
        assert!(at(1.499).abs() < 0.01 && at(1.6).abs() < 1e-6);
        // without fades, a clip cut inside its audio still gets the short anti-click
        if let Some((t, i)) = d.project.find_clip_mut(cid) {
            if let ClipData::Audio(a) = &mut t.clips[i].data {
                a.fade_in = Fade::default();
                a.fade_out = Fade::default();
            }
        }
        let out = render(&d);
        assert!((out[10] / full - 1.0).abs() < 1e-3, "no declick where the clip starts with its audio");
        let end = (1.5 * sr as f64) as usize;
        assert!(out[end - 10].abs() < full * 0.1 && (out[end - 400] / full - 1.0).abs() < 1e-3, "4 ms declick at the cut");
        // saved and loaded
        if let Some((t, i)) = d.project.find_clip_mut(cid) {
            if let ClipData::Audio(a) = &mut t.clips[i].data {
                a.fade_out = Fade { len: 0.75, curve: -0.5 };
            }
        }
        let dir = std::env::temp_dir().join(format!("karvus_fade_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("fade.karvus");
        file::save(&d, &f).unwrap();
        let mut e = DawState::new();
        file::load(&mut e, &f).unwrap();
        let c = e.project.tracks.iter().find(|t| t.name == "Fades").unwrap().clips[0].clone();
        let ClipData::Audio(a) = c.data else { panic!() };
        assert_eq!(a.fade_out, Fade { len: 0.75, curve: -0.5 });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Several clips copy, paste (where asked, again after, onto matching tracks), cut,
    /// duplicate and delete together.
    #[test]
    fn clip_clipboard() {
        let mut d = DawState::new();
        let i1 = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let i2 = d.project.add_track(TrackKind::Instrument, "Two");
        let i3 = d.project.add_track(TrackKind::Instrument, "Three");
        let a = d.add_midi_clip(i1, 0.0, 4.0).unwrap();
        let b = d.add_midi_clip(i2, 2.0, 2.0).unwrap();
        d.select_clips(vec![a]);
        d.toggle_clip(b);
        assert_eq!(d.selected_clips(), vec![a, b]);
        assert_eq!(d.copy_clips(), 2);
        // (tracks: i1, Audio 1, i2, i3: the copied clips are two rows apart)
        let place = |d: &DawState, id: u64| (d.project.tracks.iter().find(|t| t.clips.iter().any(|c| c.id == id)).unwrap().id, d.project.clip(id).unwrap().1.start);
        // the pointer at beat 8 on track Two: the top clip lands there, the other two rows
        // below (Three is only one below, so that one goes back to its own track)
        let new = d.paste_clips(Some((8.3, Some(i2))));
        assert_eq!((place(&d, new[0]), place(&d, new[1])), ((i2, 8.0), (i2, 10.0)));
        // on the first track the rows line up as copied
        let new = d.paste_clips(Some((16.0, Some(i1))));
        assert_eq!((place(&d, new[0]), place(&d, new[1])), ((i1, 16.0), (i2, 18.0)));
        assert_eq!(d.selected_clips().len(), 2);
        let _ = i3;
        // again at the same spot: after the last paste (4 beats long)
        let again = d.paste_clips(Some((16.0, Some(i1))));
        assert_eq!(place(&d, again[0]), (i1, 20.0));
        // copies of patterns stay linked
        assert_eq!(d.project.clip(again[0]).unwrap().1.pattern, d.project.clip(a).unwrap().1.pattern);
        // duplicate the selection: right after it
        d.select_clips(vec![a, b]);
        d.duplicate_clips();
        let dup = d.selected_clips();
        assert_eq!(dup.iter().map(|c| place(&d, *c)).collect::<Vec<_>>(), vec![(i1, 4.0), (i2, 6.0)]);
        // cut: gone, and pasteable
        let before = d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>();
        d.cut_clips();
        assert_eq!(d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), before - 2);
        assert_eq!(d.clip_clipboard.len(), 2);
        d.select_all_clips();
        assert_eq!(d.selected_clips().len(), before - 2);
        d.delete_clips();
        assert_eq!(d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), 0);
        // one undo brings them back
        d.undo();
        assert_eq!(d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), before - 2);
    }

    /// Clips, the transport and renders follow the tempo map.
    #[test]
    fn tempo_map_timing() {
        use tempo::{TempoMap, TempoPoint};
        let sr = 48_000u32;
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        // 120 for 4 beats (2 s), then 60: beat 8 is at 2 + 4 = 6 s
        d.project.tempo_map = TempoMap { points: vec![TempoPoint { beat: 4.0, bpm: 60.0, ramp: false }], sigs: vec![] };
        let tid = d.project.add_track(TrackKind::Audio, "T");
        let dc = vec![0.5f32; sr as usize];
        let cid = d.add_audio_clip(Some(tid), 8.0, Arc::new(AudioBuf::from_channels(vec![dc.clone(), dc], sr)), "dc", None);
        // a second of audio at 60 bpm is one beat long
        assert!((d.project.clip(cid).unwrap().1.len - 1.0).abs() < 1e-9);
        let out = engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64 * 8, &|_| {}).channels[0].clone();
        let at = |s: f64| out[(s * sr as f64) as usize];
        assert!(at(5.95).abs() < 1e-6 && at(6.05) > 0.1 && at(6.95) > 0.1 && at(7.05).abs() < 1e-6, "clip at 6..7 s");
        // the transport
        d.seek_beat(8.0);
        assert!((d.engine.shared.position() as f64 - d.beat_to_sample(8.0)).abs() < 1.0);
        assert!((d.position_beats() - 8.0).abs() < 1e-3);
        assert!((d.beat_to_sample(8.0) / d.sr() - 6.0).abs() < 1e-6);
        // the video sees the same times
        assert!((crate::video::snap::VideoSnap::build(&d.project).end_secs - 7.0).abs() < 1e-9);
    }

    #[test]
    fn group_tracks_mix_through_the_group() {
        let sr = 48_000u32;
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let a = d.project.add_track(TrackKind::Audio, "A");
        let b = d.project.add_track(TrackKind::Audio, "B");
        let tone: Vec<f32> = (0..sr as usize).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect();
        for t in [a, b] {
            d.add_audio_clip(Some(t), 0.0, Arc::new(AudioBuf::from_channels(vec![tone.clone(), tone.clone()], sr)), "tone", None);
            d.project.track_mut(t).unwrap().volume = 1.0;
        }
        // only the two tones sound
        for t in d.project.tracks.iter_mut().filter(|t| t.id != a && t.id != b) {
            t.mute = true;
        }
        d.project.master_volume = 1.0;
        let level = |d: &DawState| {
            let out = engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64 / 2, &|_| {});
            let x = &out.channels[0][4800..20000];
            (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
        };
        let both = level(&d);
        assert!(both > 0.2, "{both}");
        let g = d.group_tracks(&[a, b]).unwrap();
        assert_eq!(d.project.parent_of(a), Some(g));
        // the group sits where its first track was, its tracks follow it
        let tree: Vec<u64> = d.project.tree(false).into_iter().map(|(id, _)| id).collect();
        let gi = tree.iter().position(|x| *x == g).unwrap();
        assert_eq!(&tree[gi..gi + 3], &[g, a, b]);
        d.project.track_mut(g).unwrap().volume = 1.0;
        assert!((level(&d) - both).abs() < both * 0.01, "unity group: same mix");
        // the group's fader scales its tracks
        d.project.track_mut(g).unwrap().volume = 0.5;
        assert!((level(&d) - both * 0.5).abs() < both * 0.02, "group at half");
        // a muted group silences them; a soloed track in it still plays through it
        d.project.track_mut(g).unwrap().volume = 1.0;
        d.project.track_mut(g).unwrap().mute = true;
        assert!(level(&d) < 1e-4);
        d.project.track_mut(g).unwrap().mute = false;
        d.project.track_mut(a).unwrap().solo = true;
        assert!((level(&d) - both * 0.5).abs() < both * 0.02, "solo one of two");
        d.project.track_mut(a).unwrap().solo = false;
        // nested groups, and no group inside itself
        let outer = d.group_tracks(&[g]).unwrap();
        assert_eq!(d.project.depth(a), 2);
        assert!(!d.project.set_parent(outer, Some(g)), "a group can't go inside its own group");
        d.project.track_mut(outer).unwrap().volume = 1.0;
        assert!((level(&d) - both).abs() < both * 0.01, "through two groups");
        // save / load keeps the groups
        let dir = std::env::temp_dir().join(format!("karvus_grp_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("grp.karvus");
        d.project.track_mut(outer).unwrap().folded = true;
        file::save(&d, &f).unwrap();
        let mut e = DawState::new();
        file::load(&mut e, &f).unwrap();
        let id = |n: &str| e.project.tracks.iter().find(|t| t.name == n).unwrap().id;
        let (g2, a2) = (e.project.tracks.iter().find(|t| t.kind == TrackKind::Group && e.project.parent_of(t.id).is_some()).unwrap().id, id("A"));
        assert_eq!(e.project.parent_of(a2), Some(g2));
        assert_eq!(e.project.depth(a2), 2);
        assert!(e.project.tree(true).iter().all(|(t, _)| *t != a2), "folded on load");
        // folding is a view change, not an edit
        let fp = file::fingerprint(&e);
        for t in e.project.tracks.iter_mut() {
            t.folded = !t.folded;
            t.show_auto = !t.show_auto;
        }
        assert_eq!(file::fingerprint(&e), fp);
        // deleting a group keeps its tracks, in the group around it
        e.ungroup(g2);
        assert_eq!(e.project.parent_of(a2), e.project.tracks.iter().find(|t| t.kind == TrackKind::Group).map(|t| t.id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidechain_ducks() {
        let sr = 48_000u32;
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let (pad, kick) = (d.project.tracks[1].id, d.project.add_track(TrackKind::Audio, "Kick"));
        // the pad: a steady tone; the key: loud for the first second only
        let tone: Vec<f32> = (0..sr as usize * 2).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect();
        let key: Vec<f32> = (0..sr as usize * 2).map(|i| if i < sr as usize { 0.9 * (i as f32 * 0.03).sin() } else { 0.0 }).collect();
        d.add_audio_clip(Some(pad), 0.0, Arc::new(AudioBuf::from_channels(vec![tone.clone(), tone], sr)), "pad", None);
        d.add_audio_clip(Some(kick), 0.0, Arc::new(AudioBuf::from_channels(vec![key.clone(), key], sr)), "kick", None);
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::comp::DESC);
        d.add_fx(Some(pad), &r);
        {
            let f = &mut d.project.track_mut(pad).unwrap().fx[0];
            let sh = f.builtin.clone().unwrap();
            let i = |n: &str| sh.desc.params.iter().position(|p| p.name == n).unwrap();
            sh.set(i("Threshold"), -30.0);
            sh.set(i("Ratio"), 20.0);
            f.sidechain = Some(kick);
        }
        d.project.track_mut(kick).unwrap().mute = true;
        let level = |d: &DawState| {
            let shared = engine::Shared::offline(sr);
            let out = shared.render_offline(&d.project.snapshot(), sr as u64 * 2, &|_| {});
            let rms = |a: usize, b: usize| (out.channels[0][a..b].iter().map(|x| x * x).sum::<f32>() / (b - a) as f32).sqrt();
            (rms(sr as usize / 2, sr as usize * 9 / 10), rms(sr as usize * 3 / 2, sr as usize * 19 / 10))
        };
        // the key track comes after the pad: the engine runs it first anyway
        let (ducked, open) = level(&d);
        assert!(ducked < open * 0.4, "{ducked} vs {open}");
        assert!(open > 0.1, "{open}");
        // on its own (quieter) input it compresses less
        d.project.track_mut(pad).unwrap().fx[0].sidechain = None;
        let (own, _) = level(&d);
        assert!(own > ducked * 1.5, "own input {own} vs keyed {ducked}");
        // save / load keeps the routing (by track)
        d.project.track_mut(pad).unwrap().fx[0].sidechain = Some(kick);
        let dir = std::env::temp_dir().join(format!("karvus_sc_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("sc.karvus");
        file::save(&d, &f).unwrap();
        let mut e = DawState::new();
        file::load(&mut e, &f).unwrap();
        let kick2 = e.project.tracks.iter().find(|t| t.name == "Kick").unwrap().id;
        let pad2 = e.project.tracks[1].id;
        assert_eq!(e.project.track(pad2).unwrap().fx[0].sidechain, Some(kick2));
        // removing the key track clears the routing
        e.remove_track(kick2);
        assert_eq!(e.project.track(pad2).unwrap().fx[0].sidechain, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn track_order_runs_keys_first() {
        use project::{track_order, FxSnap, TrackSnap};
        let pl = crate::plugins::share(crate::plugins::builtin::create("karvus.gate", 48000.0).unwrap());
        let t = |id: u64, key: Option<u64>| TrackSnap { id, launch: vec![], parent: None, volume: 1.0, pan: 0.0, invert: false, sends: vec![], delay: 0, audible: true, clips: vec![], insts: vec![], fx: key.map(|k| FxSnap { id: 100 + id, plugin: pl.clone(), enabled: true, mix: 1.0, latency: 0, sidechain: Some(k) }).into_iter().collect(), frozen: None, silent: false };
        assert_eq!(track_order(&[t(1, Some(3)), t(2, None), t(3, Some(2))]), vec![1, 2, 0]);
        // a loop still runs every track once
        let o = track_order(&[t(1, Some(2)), t(2, Some(1)), t(3, None)]);
        let mut sorted = o.clone();
        sorted.sort();
        assert_eq!(sorted, vec![0, 1, 2]);
    }

    #[test]
    fn copy_fx_between_tracks() {
        let mut d = DawState::new();
        let (t0, t1) = (d.project.tracks[0].id, d.project.tracks[1].id);
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(t0), &r);
        d.add_fx(Some(t0), &r);
        d.project.tracks[0].fx[0].builtin.as_ref().unwrap().set(0, -9.0);
        d.project.tracks[0].fx[1].mix = 0.25;
        d.project.tracks[0].fx[1].enabled = false;
        // one effect, then the whole chain in place of what is there
        let one = d.copy_fx(Some(t0), Some(d.project.tracks[0].fx[0].id));
        assert_eq!(d.paste_fx(Some(t1), &one, false), 1);
        assert_eq!(d.project.tracks[1].fx[0].builtin.as_ref().unwrap().get(0), -9.0);
        let chain = d.copy_fx(Some(t0), None);
        assert_eq!(d.paste_fx(Some(t1), &chain, true), 2);
        let fx = &d.project.tracks[1].fx;
        assert_eq!(fx.len(), 2, "replaced");
        assert_eq!((fx[1].mix, fx[1].enabled), (0.25, false));
        assert!(!std::sync::Arc::ptr_eq(&fx[0].plugin, &d.project.tracks[0].fx[0].plugin), "a new instance");
        // changing the copy leaves the original alone
        fx[0].builtin.as_ref().unwrap().set(0, 3.0);
        assert_eq!(d.project.tracks[0].fx[0].builtin.as_ref().unwrap().get(0), -9.0);
        // and onto the master
        assert_eq!(d.paste_fx(None, &chain, false), 2);
        assert_eq!(d.project.master_fx.len(), 2);
    }

    /// Scenes and sub-scenes paste as new scenes, as layers, or over a scene / layer; in
    /// another project their tracks are found by name.
    #[test]
    fn copy_paste_scenes() {
        use crate::video::model::{Grid, Scene, Slot};
        let mut d = DawState::new();
        let (a, b) = (d.project.tracks[0].id, d.project.tracks[1].id);
        let v = &mut d.project.video;
        let (s1, s2, l1) = (v.new_id(), v.new_id(), v.new_id());
        let mut sc = Scene { id: s1, name: "One".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, slots: vec![Slot::new(a, 0, 0, 1, 1)] }, bg: [1, 2, 3], layers: vec![] };
        sc.add_layer(l1, 3, 3);
        sc.layers[0].grid.place(b, 1, 1, 1, 1);
        sc.layers[0].area = [0.5, 0.5, 1.0, 1.0];
        v.scenes.push(sc);
        v.scenes.push(Scene::auto(s2, "Two", &[]));
        // the whole scene as a new one: new ids everywhere
        d.copy_scene(s1, None);
        d.video.scene = Some(s1);
        d.paste_scene(ScenePaste::NewScene);
        let v = &d.project.video;
        assert_eq!(v.scenes.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["One", "One copy", "Two"]);
        assert_ne!(v.scenes[1].layers[0].id, l1);
        assert_eq!(v.scenes[1].layers[0].grid, v.scenes[0].layers[0].grid);
        // the sub-scene as a layer of scene Two, keeping its area
        d.copy_scene(s1, Some(0));
        d.video.scene = Some(s2);
        d.paste_scene(ScenePaste::Layers);
        let two = d.project.video.scene(s2).unwrap();
        assert_eq!((two.layers.len(), two.layers[0].area), (1, [0.5, 0.5, 1.0, 1.0]));
        assert_eq!(d.video.layer, Some(0));
        // scene One over Two's base grid... (Replace with no layer selected): Two keeps
        // its id and name, takes the layout
        d.copy_scene(s1, None);
        d.video.layer = None;
        d.paste_scene(ScenePaste::Replace);
        let two = d.project.video.scene(s2).unwrap();
        assert_eq!((two.name.as_str(), two.bg, two.grid.slots.len(), two.layers.len()), ("Two", [1, 2, 3], 1, 1));
        // the scene stacked as layers: its base grid, then its sub-scene
        d.paste_scene(ScenePaste::Layers);
        assert_eq!(d.project.video.scene(s2).unwrap().layers.len(), 3);
        // another project, where the track names sit on other ids (swapped)
        let (na, nb) = (d.project.track(a).unwrap().name.clone(), d.project.track(b).unwrap().name.clone());
        d.copy_scene(s1, None);
        d.new_project();
        let ids: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
        d.project.tracks[0].name = nb.clone();
        d.project.tracks[1].name = na.clone();
        d.video.scene = None;
        d.paste_scene(ScenePaste::NewScene);
        let sc = &d.project.video.scenes[0];
        assert_eq!(sc.grid.slots[0].track, ids[1], "found by name, not id");
        assert_eq!(sc.layers[0].grid.slots[0].track, ids[0]);
    }

    /// Lanes and modulators move video effect parameters: the snapshot at a time carries
    /// the automated value; a note-triggered modulator follows the track's notes.
    #[test]
    fn video_fx_automation() {
        use crate::daw::automation::*;
        use crate::video::fx::{VideoFx, VideoFxType};
        let mut d = DawState::new();
        let t0 = d.project.tracks[0].id;
        d.project.bpm = 120.0;
        let tr = d.project.track_mut(t0).unwrap();
        tr.instruments[0].video = Some(crate::video::color_source([255, 0, 0]));
        let opacity = tr.video.add_fx(VideoFx::new(VideoFxType::Opacity));
        let zoom = tr.video.add_fx(VideoFx::new(VideoFxType::Transform));
        let c = d.add_midi_clip(t0, 0.0, 8.0).unwrap();
        d.selected_notes_mut().unwrap().push(Note { start: 4.0, len: 1.0, key: 60, vel: 100, selected: false, slide: false, ..Default::default() });
        let _ = c;
        // a lane fades the opacity from 0 at beat 0 to 1 at beat 4
        d.project.automation.lanes.push(Lane { id: 1, target: Target::VideoFx { track: t0, fx: opacity, param: 0 }, enabled: true, clips: Vec::new(), points: vec![Point { beat: 0.0, value: 0.0, curve: 0.0, ease: Default::default() }, Point { beat: 4.0, value: 1.0, curve: 0.0, ease: Default::default() }] });
        // a gate (note-triggered) opens the zoom while the note sounds
        d.project.automation.lfos.push(Lfo { id: 2, kind: Kind::Expression, expr: Expr::Gate, routes: vec![Route { target: Target::VideoFx { track: t0, fx: zoom, param: 0 }, amount: 0.5, base: 0.0 }], ..Default::default() });
        let snap = crate::video::snap::VideoSnap::build(&d.project);
        let at = |t: f64| {
            let s = snap.at(t);
            let l = s.layer(t0).unwrap();
            (l.fx[0].p(0), l.fx[1].p(0))
        };
        // beat 1 = 0.5 s: opacity 0.25; no note yet: the zoom stays at its own value (1×)
        let (o, z) = at(0.5);
        assert!((o - 0.25).abs() < 1e-4, "{o}");
        assert!((z - 1.0).abs() < 1e-4, "{z}");
        // during the note (beat 4.5 = 2.25 s): the gate adds half the zoom's range
        let (o, z) = at(2.25);
        let d0 = VideoFxType::Transform.params()[0];
        let want = crate::plugins::builtin::from_norm(&d0, crate::plugins::builtin::to_norm(&d0, 1.0) + 0.5);
        assert!((o - 1.0).abs() < 1e-4);
        assert!((z - want).abs() < 0.01, "{z} vs {want}");
        // after it: back to 1×
        assert!((at(3.0).1 - 1.0).abs() < 1e-4);
        assert_eq!(d.project.target_base(Target::VideoFx { track: t0, fx: opacity, param: 0 }), Some(1.0));
    }

    #[test]
    fn move_tracks() {
        let mut d = DawState::new();
        d.add_track(TrackKind::Instrument);
        let ids: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
        let order = |d: &DawState| d.project.tracks.iter().map(|t| t.id).collect::<Vec<_>>();
        d.move_track(ids[0], ids[2], true);
        assert_eq!(order(&d), vec![ids[1], ids[2], ids[0]]);
        d.move_track(ids[0], ids[1], false);
        assert_eq!(order(&d), ids);
        d.move_track(ids[1], ids[1], false);
        assert_eq!(order(&d), ids);
    }

    /// The "save changes?" check: a project just opened or created has nothing to save; any
    /// change (a device parameter, the video layout, the track order) has.
    #[test]
    fn unsaved_changes() {
        let mut d = DawState::new();
        assert!(!d.unsaved(), "a new empty project");
        let t0 = d.project.tracks[0].id;
        d.add_fx(Some(t0), &crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC));
        assert!(d.unsaved(), "added an effect");
        let dir = std::env::temp_dir().join(format!("karvus_us_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("us.karvus");
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // just opened: nothing to save, also after the UI's per-frame work; a change (also
        // inside a device, or in the video layout) is something to save
        assert!(!d.unsaved(), "fresh after load");
        for _ in 0..3 {
            d.update(false);
        }
        assert!(!d.unsaved(), "fresh after a few frames");
        d.project.tracks[0].fx[0].builtin.as_ref().unwrap().set(0, -6.0);
        assert!(d.unsaved(), "device parameter");
        d.mark_saved();
        d.project.video.scenes.push(crate::video::model::Scene::auto(77, "S", &[]));
        assert!(d.unsaved(), "video scene");
        d.mark_saved();
        d.project.tracks.swap(0, 1);
        assert!(d.unsaved(), "track order");
        d.new_project();
        assert!(!d.unsaved(), "new project");
    }

    /// GUI checks: with KARVUS_DEVICE_PROJECTS=DIR, write one project per built-in device
    /// (the device first in the first track's FX chain) for screenshots.
    #[test]
    fn builtin_device_projects() {
        let Ok(dir) = std::env::var("KARVUS_DEVICE_PROJECTS") else { return };
        for desc in crate::plugins::builtin::all() {
            let mut d = DawState::new();
            let t0 = d.project.tracks[0].id;
            d.add_fx(Some(t0), &crate::plugins::builtin::plugin_ref(&desc));
            let sh = d.project.tracks[0].fx[0].builtin.clone().unwrap();
            if desc.id == "karvus.eq" {
                for (n, v) in [("1 On", 1.0), ("3 On", 1.0), ("3 Gain", 5.0), ("5 On", 1.0), ("5 Gain", -7.0), ("5 Q", 3.0), ("7 On", 1.0), ("7 Gain", 3.0)] {
                    sh.set(sh.desc.params.iter().position(|p| p.name == n).unwrap(), v);
                }
            }
            let path = std::path::Path::new(&dir).join(format!("{}.karvus", desc.id.trim_start_matches("karvus.")));
            file::save(&d, &path).unwrap();
        }
    }

    /// The envelope set in the UI must apply right away, also while keys or the sample are
    /// still being (re)rendered.
    #[test]
    fn envelope_applies_while_rendering() {
        let sr = 44100u32;
        let ch: Vec<f32> = (0..sr as usize * 3).map(|i| (i as f64 * 2.0 * std::f64::consts::PI * 261.63 / sr as f64).sin() as f32 * 0.5).collect();
        let buf = Arc::new(AudioBuf { channels: vec![ch], sample_rate: sr });
        let mut d = DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        d.load_sample_into(tid, None, buf, "tone", None, Some((60, 0.0)));
        let cid = d.add_midi_clip(tid, 0.0, 4.0).unwrap();
        d.selected_clip = Some(cid);
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 64, vel: 127, selected: false, slide: false, ..Default::default() });
        let settle = |d: &mut DawState| {
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs() < 20 {
                d.update(false);
                let s = d.project.track(tid).unwrap().instruments[0].sampler().unwrap();
                if s.building.is_none() && s.rt.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        settle(&mut d);
        let set = |d: &mut DawState, f: &dyn Fn(&mut SamplerSettings)| {
            let s = d.project.track_mut(tid).unwrap().instruments[0].sampler_mut().unwrap();
            f(&mut s.settings);
            d.snap_dirty = true;
        };
        let render = |d: &DawState| {
            let shared = engine::Shared::offline(sr);
            d.project.snapshot();
            let out = shared.render_offline(&d.project.snapshot(), sr as u64 * 2, &|_| {});
            let bpm = d.project.bpm;
            let off_ms = 60_000.0 / bpm;
            let o = &out.channels[0];
            (peak(o, sr as f64, 0.0, 20.0), peak(o, sr as f64, 250.0, off_ms - 10.0), peak(o, sr as f64, off_ms + 260.0, off_ms + 400.0))
        };
        // 1. change only the envelope (realtime resample)
        set(&mut d, &|s| {
            s.attack_ms = 200.0;
            s.release_ms = 150.0;
        });
        d.update(false);
        let (e, f, t) = render(&d);
        println!("resample: early {e:.3} full {f:.3} tail {t:.3}");
        assert!(e < f * 0.3 && t < f * 0.1, "resample envelope");
        // 2. switch to PSOLA and change the envelope while the rebuild hasn't finished
        set(&mut d, &|s| s.pitch.algo = crate::dsp::pitch::PitchAlgo::Psola);
        d.update(true); // pointer still down: rebuild deferred
        set(&mut d, &|s| s.attack_ms = 400.0);
        d.update(true);
        let (e, f, t) = render(&d);
        println!("pending rebuild: early {e:.3} full {f:.3} tail {t:.3}");
        let s = d.project.track(tid).unwrap().instruments[0].sampler().unwrap();
        assert_eq!(s.rt.as_ref().unwrap().settings().attack_ms, 400.0, "stale play settings");
        // 3. after rebuild, unrendered key (fallback) and rendered key
        settle(&mut d);
        let (e, f, t) = render(&d);
        println!("psola unrendered: early {e:.3} full {f:.3} tail {t:.3}");
        assert!(e < f * 0.3 && t < f * 0.1, "psola fallback envelope");
    }

    fn tone(sr: u32, secs: f32) -> Arc<AudioBuf> {
        let t: Vec<f32> = (0..(sr as f32 * secs) as usize).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect();
        Arc::new(AudioBuf::from_channels(vec![t.clone(), t], sr))
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    /// A clip on a number key lands at the playhead, and the playhead moves to its end, so
    /// keys lay clips one after another; pasting and duplicating move it too.
    #[test]
    fn chorus_places_copies() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let a = d.project.add_track(TrackKind::Audio, "A");
        let m = d.project.add_track(TrackKind::Instrument, "M");
        let sr = d.engine.sample_rate();
        let c1 = d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "one", None);
        if let Some((t, i)) = d.project.find_clip_mut(c1) {
            if let ClipData::Audio(x) = &mut t.clips[i].data {
                x.fade_in.len = 1.0;
            }
        }
        let c2 = d.add_midi_clip(m, 8.0, 1.0).unwrap();
        if let Some((t, i)) = d.project.find_clip_mut(c2) {
            t.clips[i].data = ClipData::Midi(vec![Note { start: 0.0, len: 1.0, key: 60, vel: 100, ..Default::default() }, Note { start: 0.5, len: 0.25, key: 62, vel: 100, ..Default::default() }]);
        }
        d.set_clip_key(c1, 1);
        d.set_clip_key(c2, 2);
        d.checkpoint();
        let undo_len = d.undo.len();
        let before = d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>();
        assert!(d.build_chorus(&[chorus::parse("1-3").unwrap()], chorus::Rhythm::Normal, 4.0, false).unwrap_err().contains("3"));
        assert!(d.build_chorus(&[chorus::parse("__").unwrap()], chorus::Rhythm::Normal, 4.0, false).is_err());
        assert_eq!(d.undo.len(), undo_len, "refused patterns change nothing");
        let (n, end) = d.build_chorus(&[chorus::parse("1-2_1~(50%)2~").unwrap()], chorus::Rhythm::Normal, 4.0, false).unwrap();
        assert_eq!((n, end), (4, 5.5));
        assert!((d.position_beats() - 5.5).abs() < 1e-3, "playhead after the chorus");
        let mut copies: Vec<Clip> = d.selected_clips().iter().map(|id| d.project.clip(*id).unwrap().1.clone()).collect();
        copies.sort_by(|a, b| a.start.total_cmp(&b.start));
        let at: Vec<(f64, f64)> = copies.iter().map(|c| (c.start, c.len)).collect();
        assert_eq!(at, vec![(4.0, 0.5), (4.5, 0.25), (5.0, 0.25), (5.25, 0.25)]);
        assert!(copies.iter().all(|c| c.key == 0));
        let ClipData::Audio(x) = &copies[0].data else { panic!() };
        assert_eq!((x.gain, x.fade_in.len), (1.0, 0.25), "fade shortened to fit");
        let ClipData::Audio(x) = &copies[2].data else { panic!() };
        assert_eq!(x.gain, 0.5);
        assert_eq!(copies[2].video_fx.len(), 1);
        assert_eq!((copies[2].video_fx[0].kind, copies[2].video_fx[0].params[0]), (crate::video::fx::VideoFxType::Opacity, 0.5));
        assert_eq!(copies[2].fx.len(), 1);
        assert_eq!(copies[2].fx[0].builtin.as_ref().unwrap().get(0), 2.0, "Chorus in Vibrato mode");
        assert!(copies[0].fx.is_empty() && copies[0].video_fx.is_empty());
        let ClipData::Midi(notes) = &copies[1].data else { panic!() };
        assert_eq!(notes.len(), 1, "notes past the step go");
        assert_eq!(notes[0].len, 0.25);
        assert!(copies[3].fx.is_empty(), "no vibrato on MIDI clips");
        assert!(d.status.as_deref().unwrap_or("").contains("MIDI"));
        // one undo step
        d.undo();
        assert_eq!(d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), before);
        // swing reaches the clips
        d.build_chorus(&[chorus::parse("11").unwrap()], chorus::Rhythm::Swing(1.0), 0.0, false).unwrap();
        let mut lens: Vec<(f64, f64)> = d.selected_clips().iter().map(|id| d.project.clip(*id).map(|c| (c.1.start, c.1.len)).unwrap()).collect();
        lens.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(lens, vec![(0.0, 0.375), (0.375, 0.125)]);
    }

    /// The newer chorus marks on audio and MIDI copies; the numbered clips stay whole.
    #[test]
    fn chorus_marks_parts_and_replace() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let a = d.project.add_track(TrackKind::Audio, "A");
        let m = d.project.add_track(TrackKind::Instrument, "M");
        let sr = d.engine.sample_rate();
        let c1 = d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "one", None);
        let ramp = Arc::new(AudioBuf::from_channels(vec![(0..sr as usize).map(|i| i as f32 / sr as f32).collect()], sr));
        if let ClipData::Audio(x) = &mut d.project.clip_mut(c1).unwrap().data {
            x.buf = ramp;
            x.offset = sr as usize / 2;
            x.video = Some("v.mp4".into());
        }
        let c2 = d.add_midi_clip(m, 8.0, 1.0).unwrap();
        let notes = vec![Note { start: 0.0, len: 0.1, key: 60, vel: 100, ..Default::default() }, Note { start: 0.5, len: 0.25, key: 62, vel: 100, ..Default::default() }];
        d.project.clip_mut(c2).unwrap().data = ClipData::Midi(notes.clone());
        d.set_clip_key(c1, 1);
        d.set_clip_key(c2, 2);
        let build = |d: &mut DawState, s: &str, at: f64, replace: bool| d.build_chorus(&chorus::parse_song(s).unwrap().tokens(), chorus::Rhythm::Normal, at, replace).unwrap();
        // two parts from the same beat
        let (n, end) = build(&mut d, "1<!1^3_1 & 2-2<^-2", 16.0, false);
        assert_eq!((n, end), (5, 17.0));
        let at = |d: &DawState, t: u64, b: f64| d.project.track(t).unwrap().clips.iter().find(|c| (c.start - b).abs() < 1e-9).unwrap().clone();
        let c = at(&d, a, 16.0);
        let ClipData::Audio(x) = &c.data else { panic!() };
        // an 8th of a second (a 16th at 120 BPM) from half way, backwards
        assert_eq!((x.buf.len(), x.offset), (sr as usize / 8, 0));
        let mid = &x.buf.channels[0];
        assert!((mid[1000] - (0.625 - 1000.0 / sr as f32)).abs() < 1e-3 && mid[1000] > mid[3000]);
        assert_eq!(x.video_at, project::VideoAt { secs: 0.625, back: true });
        assert_eq!(c.video_fx[0].kind, crate::video::fx::VideoFxType::Flip);
        // the picture runs back from there
        let e = crate::video::snap::VideoSnap::build(&d.project).layer(a).unwrap().events.iter().find(|e| (e.start - 8.0).abs() < 1e-6).cloned().unwrap();
        assert!((e.src_time(8.1) - 0.525).abs() < 1e-6);
        let ClipData::Audio(x) = &at(&d, a, 16.25).data else { panic!() };
        assert_eq!((x.buf.len(), x.video_at.secs), (sr as usize / 8, 0.5));
        let ClipData::Midi(ns) = &at(&d, m, 16.5).data else { panic!() };
        assert_eq!((ns.len(), ns[0].key), (1, 58), "its first note, two semitones down");
        assert!((ns[0].start - 0.15).abs() < 1e-9, "and at the other end");
        // saved and loaded with its place in the video
        let dir = std::env::temp_dir().join(format!("karvus_chorus_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("c.karvus");
        file::save(&mut d, &f).unwrap();
        let mut d2 = DawState::new();
        file::load(&mut d2, &f).unwrap();
        let back = d2.project.tracks.iter().flat_map(|t| &t.clips).any(|c| matches!(&c.data, ClipData::Audio(x) if x.video_at == project::VideoAt { secs: 0.625, back: true }));
        assert!(back);
        let _ = std::fs::remove_dir_all(&dir);
        // copies with cut notes aren't linked to the numbered clip, whichever is selected
        for id in d.selected_clips() {
            d.selected_clip = Some(id);
            d.sync_patterns();
        }
        let ClipData::Midi(ns) = &d.project.clip(c2).unwrap().1.data else { panic!() };
        assert_eq!(ns.len(), notes.len(), "the numbered clip keeps its notes");
        // again on top: added without replace, swapped with it
        let count = |d: &DawState| d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>();
        assert_eq!(count(&d), 7);
        build(&mut d, "1111", 16.0, false);
        assert_eq!(count(&d), 11);
        build(&mut d, "1_2_", 16.0, true);
        assert_eq!(count(&d), 4);
        assert!(d.clip_on_key(1).is_some() && d.clip_on_key(2).is_some());
        d.undo();
        assert_eq!(count(&d), 11);
    }

    /// Listening renders the pattern and leaves the project as it was.
    #[test]
    fn chorus_loop_leaves_the_project() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let a = d.project.add_track(TrackKind::Audio, "A");
        let sr = d.engine.sample_rate();
        let c1 = d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "one", None);
        d.set_clip_key(c1, 1);
        d.checkpoint();
        let (print, undo) = (file::fingerprint(&d), d.undo.len());
        let l = d.chorus_loop(&chorus::parse_song("1_1-_-1~_").unwrap().tokens(), chorus::Rhythm::Normal, 8.0).unwrap();
        assert_eq!(l.beats, 2.0);
        let b = (l.render)();
        assert_eq!(b.len(), sr as usize);
        let rms = |from: f64, to: f64| {
            let s = &b.channels[0][(from * sr as f64) as usize..(to * sr as f64) as usize];
            (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
        };
        assert!(rms(0.01, 0.12) > 0.01 && rms(0.27, 0.48) > 0.01, "the notes sound");
        assert!(rms(0.14, 0.24) < 1e-3 && rms(0.52, 0.74) < 1e-3, "the rests don't");
        assert_eq!((file::fingerprint(&d), d.undo.len()), (print, undo));
        assert!(d.chorus_loop(&chorus::parse_song("7").unwrap().tokens(), chorus::Rhythm::Normal, 0.0).is_err());
    }

    #[test]
    fn number_keys_and_playhead_after_paste() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let a = d.project.add_track(TrackKind::Audio, "A");
        let sr = d.engine.sample_rate();
        let c1 = d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "one", None);
        let c2 = d.add_audio_clip(Some(a), 8.0, tone(sr, 0.5), "two", None);
        d.set_clip_key(c1, 1);
        d.set_clip_key(c2, 2);
        assert_eq!(d.clip_on_key(1).map(|c| c.1.id), Some(c1));
        // a key moves to the clip given it last
        d.set_clip_key(c2, 1);
        assert_eq!(d.clip_on_key(1).map(|c| c.1.id), Some(c2));
        assert!(d.clip_on_key(2).is_none());
        d.set_clip_key(c1, 2);
        d.snap = 0.0;
        d.seek_beat(16.0);
        let p1 = d.place_clip_key(2).unwrap();
        let (_, c) = d.project.clip(p1).unwrap();
        assert_eq!(c.start, 16.0);
        assert_eq!(c.key, 0, "the copy has no key of its own");
        let end1 = c.end();
        assert!((d.position_beats() - end1).abs() < 1e-3, "playhead at the end: {} vs {end1}", d.position_beats());
        let p2 = d.place_clip_key(1).unwrap();
        assert!((d.project.clip(p2).unwrap().1.start - end1).abs() < 1e-3, "the next one follows");
        // duplicate: playhead after the copies
        d.select_clips(vec![c1]);
        let (s, e) = { let c = d.project.clip(c1).unwrap().1; (c.start, c.end()) };
        d.duplicate_clips();
        assert!((d.position_beats() - (e + (e - s))).abs() < 1e-3);
        // paste at 40: playhead after it
        d.select_clips(vec![c2]);
        d.copy_clips();
        d.paste_clips(Some((40.0, Some(a))));
        let len = d.project.clip(c2).unwrap().1.len;
        assert!((d.position_beats() - (40.0 + len)).abs() < 1e-3, "{}", d.position_beats());
    }

    /// An effect on one clip changes that clip only, and is saved with it.
    #[test]
    fn clip_effects_render_and_save() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        d.project.master_volume = 1.0;
        for t in d.project.tracks.iter_mut() {
            t.mute = true;
        }
        let a = d.project.add_track(TrackKind::Audio, "A");
        d.project.track_mut(a).unwrap().volume = 1.0;
        let sr = d.engine.sample_rate();
        let c1 = d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "one", None);
        let c2 = d.add_audio_clip(Some(a), 4.0, tone(sr, 1.0), "two", None);
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        let fx = d.add_clip_fx(c1, &r).unwrap();
        d.clip_fx_mut(c1).unwrap()[0].builtin.as_ref().unwrap().set(0, -12.0);
        let out = engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64 * 3, &|_| {});
        let s = sr as usize;
        let (l1, l2) = (rms(&out.channels[0][s / 10..s * 9 / 10]), rms(&out.channels[0][2 * s + s / 10..2 * s + s * 9 / 10]));
        assert!(l2 > 0.15, "{l2}");
        assert!((l1 / l2 - 0.25).abs() < 0.03, "-12 dB on the first clip only: {l1} vs {l2}");
        let _ = c2;
        let dir = std::env::temp_dir().join(format!("karvus_cfx_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.karvus");
        d.project.automation.lanes.push(automation::Lane { id: 1, target: automation::Target::Param { track: Some(a), plugin: fx, index: 0 }, enabled: true, clips: Vec::new(), points: Vec::new() });
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let t = d.project.tracks.iter().find(|t| t.name == "A").unwrap();
        let c = t.clips.iter().find(|c| c.name == "one").unwrap();
        assert_eq!(c.fx.len(), 1);
        assert_eq!(c.fx[0].builtin.as_ref().unwrap().get(0), -12.0);
        let new_fx = c.fx[0].id;
        assert!(d.project.automation.lanes.iter().any(|l| matches!(l.target, automation::Target::Param { plugin, .. } if plugin == new_fx)), "automation follows the clip effect");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A launched session clip plays in place of the track's arrangement, loops, and is saved.
    #[test]
    fn launched_clips_replace_the_arrangement() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        d.project.master_volume = 1.0;
        for t in d.project.tracks.iter_mut() {
            t.mute = true;
        }
        let a = d.project.add_track(TrackKind::Audio, "A");
        d.project.track_mut(a).unwrap().volume = 1.0;
        let sr = d.engine.sample_rate();
        let c1 = d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "one", None);
        // another track with only an arrangement clip: silent while the Session is in charge
        let b = d.project.add_track(TrackKind::Audio, "B");
        d.project.track_mut(b).unwrap().volume = 1.0;
        d.add_audio_clip(Some(b), 0.0, tone(sr, 4.0), "other", None);
        d.project.track_mut(b).unwrap().mute = true;
        let row = d.clip_to_slot(c1, None).unwrap();
        {
            let s = d.project.track_mut(a).unwrap().slots[row].as_mut().unwrap();
            if let ClipData::Audio(x) = &mut s.clip.data {
                x.gain = 0.25;
            }
            s.s.legato = true;
        }
        d.project.session.quantum = session::Quantum::Beat;
        let at = d.launcher.launch(&d.project, a, Some(row), 0.5, true);
        assert_eq!(at, 1.0);
        d.launcher.engaged = false; // as if launched while the arrangement plays, to hear the hand-over
        let out = engine::Shared::offline(sr).render_offline(&d.live_snapshot(), sr as u64 * 2, &|_| {});
        let s = sr as usize;
        let lvl = |x: f64, y: f64| rms(&out.channels[0][(x * s as f64) as usize..(y * s as f64) as usize]);
        let (arr, ses, looped) = (lvl(0.1, 0.4), lvl(0.6, 0.9), lvl(1.6, 1.9));
        assert!(arr > 0.15, "{arr}");
        assert!((ses / arr - 0.25).abs() < 0.03, "the slot plays, the arrangement doesn't: {ses} vs {arr}");
        assert!((looped / arr - 0.25).abs() < 0.03, "the slot loops past the arrangement's end: {looped}");
        // launched from the Session: every other track's arrangement is silent too
        d.project.track_mut(b).unwrap().mute = false;
        d.launcher.engaged = true;
        let out = engine::Shared::offline(sr).render_offline(&d.live_snapshot(), sr as u64 * 2, &|_| {});
        let lvl = |x: f64, y: f64| rms(&out.channels[0][(x * s as f64) as usize..(y * s as f64) as usize]);
        assert!(lvl(0.1, 0.4) < 1e-4, "nothing before the launch: {}", lvl(0.1, 0.4));
        assert!((lvl(0.6, 0.9) / arr - 0.25).abs() < 0.03, "only the slot: {}", lvl(0.6, 0.9));
        // back to the arrangement: both tracks' arrangement again
        d.project.track_mut(b).unwrap().mute = true;
        d.launcher.back_to_arrangement(1.0);
        assert!(!d.launcher.is_active());
        let out = engine::Shared::offline(sr).render_offline(&d.live_snapshot(), sr as u64, &|_| {});
        assert!((rms(&out.channels[0][s * 6 / 10..s * 9 / 10]) / arr - 1.0).abs() < 0.05);
        let dir = std::env::temp_dir().join(format!("karvus_session_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.karvus");
        d.project.session.scenes[0].name = "Intro".into();
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let t = d.project.tracks.iter().find(|t| t.name == "A").unwrap();
        let s = t.slots[row].as_ref().expect("the slot is saved");
        assert!(s.s.legato && s.clip.name == "one");
        assert_eq!(d.project.session.scenes[0].name, "Intro");
        assert_eq!(d.project.session.quantum, session::Quantum::Beat);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ways into the Session: arrangement clips dropped or sent, slots moved, scenes made from
    /// the arrangement, and copies back.
    #[test]
    fn filling_the_session() {
        let mut d = DawState::new();
        let lead = d.project.add_track(TrackKind::Instrument, "Lead");
        let bass = d.project.add_track(TrackKind::Instrument, "Bass");
        let mk = |d: &mut DawState, t: u64, at: f64, key: u8| {
            let id = d.add_midi_clip(t, at, 4.0).unwrap();
            if let Some((tr, i)) = d.project.find_clip_mut(id) {
                tr.clips[i].data = ClipData::Midi(vec![project::Note { key, start: 0.0, len: 1.0, vel: 100, ..Default::default() }, project::Note { key: key + 2, start: 2.0, len: 1.0, vel: 100, ..Default::default() }]);
            }
            id
        };
        let l1 = mk(&mut d, lead, 0.0, 60);
        let l2 = mk(&mut d, lead, 4.0, 62);
        let b1 = mk(&mut d, bass, 0.0, 36);
        // dropped on a slot: the first where it's dropped, the next one down its own track
        assert_eq!(d.drop_clips_on_slot(&[l1, l2], lead, 2), 2);
        let slots = |d: &DawState, t: u64| d.project.track(t).unwrap().slots.iter().map(|s| s.as_ref().map(|s| s.clip.start)).collect::<Vec<_>>();
        assert!(d.project.track(lead).unwrap().slots[2].is_some() && d.project.track(lead).unwrap().slots[3].is_some());
        assert!(slots(&d, lead).iter().flatten().all(|s| *s == 0.0), "slot clips start at 0");
        // sent: a row empty on both tracks
        assert_eq!(d.send_to_session(&[l1, b1]), Some(0));
        // moved and copied
        assert!(d.move_slot((lead, 0), (lead, 5), false));
        assert!(d.project.track(lead).unwrap().slots[0].is_none());
        assert!(d.move_slot((lead, 5), (bass, 6), true));
        assert!(d.project.track(lead).unwrap().slots[5].is_some() && d.project.track(bass).unwrap().slots[6].is_some());
        // a scene every bar: bar 1 has both tracks' first notes, bar 2 only the lead
        let used = 7;
        let n = d.scenes_from_arrangement(false, 1);
        assert_eq!(n, 2);
        let notes = |d: &DawState, t: u64, r: usize| match &d.project.track(t).unwrap().slots[r].as_ref().unwrap().clip.data {
            ClipData::Midi(n) => n.iter().map(|n| (n.key, n.start)).collect::<Vec<_>>(),
            _ => vec![],
        };
        assert_eq!(notes(&d, lead, used), vec![(60, 0.0), (62, 2.0)]);
        assert_eq!(notes(&d, bass, used), vec![(36, 0.0), (38, 2.0)]);
        assert_eq!(notes(&d, lead, used + 1), vec![(62, 0.0), (64, 2.0)]);
        assert!(d.project.track(bass).unwrap().slots[used + 1].is_none());
        assert_eq!(d.project.session.scenes[used].name, "Bars 1–1");
        // and back: a copy at beat 8 on the bass track (it takes MIDI)
        let id = d.slot_to_arrangement((lead, used + 1), Some(bass), 8.0).unwrap();
        let (t, c) = d.project.clip(id).unwrap();
        assert_eq!((t.id, c.start), (bass, 8.0));
    }

    /// Sends add a track into a group besides its own output; pre-fader ones ignore its fader.
    #[test]
    fn sends_reach_their_group() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        d.project.master_volume = 1.0;
        for t in d.project.tracks.iter_mut() {
            t.mute = true;
        }
        let a = d.project.add_track(TrackKind::Audio, "A");
        let g = d.project.add_track(TrackKind::Group, "Bus");
        let sr = d.engine.sample_rate();
        d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "t", None);
        let level = |d: &DawState| {
            let out = engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64 / 2, &|_| {});
            rms(&out.channels[0][4800..20000])
        };
        d.project.track_mut(a).unwrap().volume = 1.0;
        d.project.track_mut(g).unwrap().volume = 1.0;
        let dry = level(&d);
        let id = d.project.new_id();
        d.project.track_mut(a).unwrap().sends.push(project::TrackSend { id, to: g, amount: 1.0, pre: false, enabled: true });
        assert!((level(&d) / dry - 2.0).abs() < 0.05, "track + its send");
        // post-fader: the fader scales both
        d.project.track_mut(a).unwrap().volume = 0.5;
        assert!((level(&d) / dry - 1.0).abs() < 0.05);
        // pre-fader: the send stays at full level
        d.project.track_mut(a).unwrap().sends[0].pre = true;
        assert!((level(&d) / dry - 1.5).abs() < 0.05);
        // polarity flip cancels the track against its pre-fader send at equal level
        d.project.track_mut(a).unwrap().volume = 1.0;
        d.project.track_mut(a).unwrap().invert = true;
        assert!(level(&d) < dry * 0.02, "inverted + send cancel");
    }

    /// Delay compensation lines tracks up with the slowest one meeting them.
    #[test]
    fn delay_compensation() {
        let mut d = DawState::new();
        let a = d.project.add_track(TrackKind::Audio, "A");
        let b = d.project.add_track(TrackKind::Audio, "B");
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(a), &r);
        let mut s = d.project.snapshot();
        let idx = |s: &project::Snap, id: u64| s.tracks.iter().position(|t| t.id == id).unwrap();
        let (ia, ib) = (idx(&s, a), idx(&s, b));
        s.tracks[ia].fx[0].latency = 300;
        project::compensate(&mut s);
        assert_eq!((s.tracks[ia].delay, s.tracks[ib].delay, s.latency), (0, 300, 300));
        // in a group: A and B meet there; the group's own latency adds up
        let g = d.group_tracks(&[a, b]).unwrap();
        d.add_fx(Some(g), &r);
        let mut s = d.project.snapshot();
        let (ia, ib, ig) = (idx(&s, a), idx(&s, b), idx(&s, g));
        s.tracks[ia].fx[0].latency = 300;
        s.tracks[ig].fx[0].latency = 100;
        project::compensate(&mut s);
        assert_eq!((s.tracks[ia].delay, s.tracks[ib].delay, s.tracks[ig].delay), (0, 300, 0));
        // the other tracks at the master wait for the group's 400
        assert!(s.tracks.iter().filter(|t| t.parent.is_none() && t.id != g).all(|t| t.delay == 400));
        assert_eq!(s.latency, 400);
    }

    /// Sub-samplers: notes pick one; a sub with its own sample renders it, and they save.
    /// Trimming a MIDI clip's left edge hides the notes before the new start (they stay in
    /// the pattern, linked copies keep them), for sound, picture, drawing and files.
    #[test]
    fn left_trimmed_midi_clip_hides_its_notes() {
        let mut d = DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let a = d.add_midi_clip(tid, 0.0, 4.0).unwrap();
        let notes: Vec<Note> = (0..4).map(|i| Note { start: i as f64, len: 1.0, key: 60 + i as u8, vel: 100, ..Default::default() }).collect();
        d.project.clip_mut(a).unwrap().data = ClipData::Midi(notes.clone());
        let pat = d.project.clip(a).unwrap().1.pattern;
        let b = d.insert_pattern(pat, Some(tid), 8.0).unwrap();
        // trim two beats off a's left edge (what the arrangement's left-edge drag does)
        {
            let c = d.project.clip_mut(a).unwrap();
            c.start = 2.0;
            c.len = 2.0;
            c.offset = 2.0;
        }
        d.selected_clip = Some(a);
        d.sync_patterns();
        let (_, ca) = d.project.clip(a).unwrap();
        assert_eq!(ca.played_notes().iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), vec![(0.0, 62), (1.0, 63)]);
        assert!(matches!(&project::clip_snap(ca).data, project::ClipSnapData::Midi(n) if n.len() == 2 && n[0].start == 0.0));
        // the linked copy still plays all four
        assert_eq!(d.project.clip(b).unwrap().1.played_notes().len(), 4);
        // the video: no note before the clip
        let vs = crate::video::snap::VideoSnap::build(&d.project);
        let tempo = d.project.tempo();
        let first = vs.layers.iter().flat_map(|l| l.events.iter()).map(|e| e.start).fold(f64::MAX, f64::min);
        assert!(vs.layers.is_empty() || first >= tempo.secs(2.0) - 1e-9, "{first}");
        // saved and loaded
        let dir = std::env::temp_dir().join(format!("karvus_trim_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.karvus");
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let c = d.project.tracks.iter().flat_map(|t| t.clips.iter()).find(|c| c.start == 2.0).unwrap();
        assert_eq!((c.offset, c.played_notes().len()), (2.0, 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sub_samplers_play_and_save() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        d.project.master_volume = 1.0;
        for t in d.project.tracks.iter_mut() {
            t.mute = true;
        }
        let t = d.project.add_track(TrackKind::Instrument, "S");
        let sid = d.project.track(t).unwrap().instruments[0].id;
        let sr = d.engine.sample_rate();
        let loud = tone(sr, 1.0);
        let quiet: Arc<AudioBuf> = Arc::new(AudioBuf::from_channels(loud.channels.iter().map(|c| c.iter().map(|v| v * 0.25).collect()).collect(), sr));
        d.load_sample_into(t, Some(sid), loud, "loud", None, None);
        let sub = d.add_sub_sampler(t, sid).unwrap();
        assert_eq!(sub, 1);
        d.load_sample_into_sub(t, sid, 1, quiet, "quiet", None, None);
        d.project.track_mut(t).unwrap().volume = 1.0;
        let notes = vec![project::Note { key: 60, start: 0.0, len: 1.0, vel: 127, ..Default::default() }, project::Note { key: 60, start: 2.0, len: 1.0, vel: 127, sub: 1, ..Default::default() }];
        let id = d.project.new_id();
        let pat = d.project.new_id();
        d.project.track_mut(t).unwrap().clips.push(project::Clip { id, name: "p".into(), start: 0.0, len: 4.0, data: project::ClipData::Midi(notes), pattern: pat, ..Default::default() });
        let level = |d: &mut DawState| {
            d.sync_samplers(false);
            let out = engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64 * 2, &|_| {});
            let s = sr as usize;
            (rms(&out.channels[0][s / 20..s * 2 / 5]), rms(&out.channels[0][s + s / 20..s + s * 2 / 5]))
        };
        let (main, subl) = level(&mut d);
        assert!(main > 0.05, "{main}");
        assert!((subl / main - 0.25).abs() < 0.05, "the sub plays its own sample: {main} {subl}");
        let dir = std::env::temp_dir().join(format!("karvus_sub_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.karvus");
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let s = d.project.tracks.iter().find(|x| x.name == "S").unwrap().instruments[0].sampler().unwrap();
        assert_eq!(s.subs.len(), 1);
        assert_eq!(s.subs[0].s.sample_name, "quiet");
        let (main2, sub2) = level(&mut d);
        assert!((main2 - main).abs() < main * 0.05 && (sub2 - subl).abs() < subl * 0.1, "same after loading");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sends, polarity, comments, the bin, markers and sampler automation are saved.
    #[test]
    fn mixer_bin_markers_round_trip() {
        let mut d = DawState::new();
        let a = d.project.add_track(TrackKind::Audio, "A");
        let g = d.project.add_track(TrackKind::Group, "Bus");
        let s = d.project.add_track(TrackKind::Instrument, "S");
        let slot = d.project.track(s).unwrap().instruments[0].id;
        let id = d.project.new_id();
        let t = d.project.track_mut(a).unwrap();
        t.sends.push(project::TrackSend { id, to: g, amount: 0.7, pre: true, enabled: true });
        t.invert = true;
        t.comment = "lead vocal".into();
        d.project.bin.push(project::BinItem { id: 0, name: "kick".into(), path: "/path/to/kick.wav".into(), folder: "Drums".into() });
        d.add_marker(8.0);
        let target = automation::Target::Sampler { track: s, slot, param: automation::SParam::Cutoff.index() };
        d.project.automation.lanes.push(automation::Lane { id: 1, target, enabled: true, clips: Vec::new(), points: Vec::new() });
        let dir = std::env::temp_dir().join(format!("karvus_mix_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.karvus");
        file::save(&d, &path).unwrap();
        file::load(&mut d, &path).unwrap();
        let p = &d.project;
        let (a, g, s) = (p.tracks.iter().find(|t| t.name == "A").unwrap(), p.tracks.iter().find(|t| t.name == "Bus").unwrap(), p.tracks.iter().find(|t| t.name == "S").unwrap());
        assert_eq!(a.sends.len(), 1);
        assert_eq!((a.sends[0].to, a.sends[0].amount, a.sends[0].pre), (g.id, 0.7, true));
        assert!(a.invert);
        assert_eq!(a.comment, "lead vocal");
        assert_eq!(p.bin.len(), 1);
        assert_eq!((p.bin[0].name.as_str(), p.bin[0].folder.as_str()), ("kick", "Drums"));
        assert_eq!(p.markers.len(), 1);
        assert_eq!(p.markers[0].beat, 8.0);
        let slot = s.instruments[0].id;
        assert!(p.automation.lanes.iter().any(|l| l.target == automation::Target::Sampler { track: s.id, slot, param: automation::SParam::Cutoff.index() }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The tap renders one track before or after its fader, muted or not; a soloed
    /// snapshot equals soloing by hand.
    #[test]
    fn tap_points() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        d.project.master_volume = 1.0;
        for t in d.project.tracks.iter_mut() {
            t.mute = true;
        }
        let a = d.project.add_track(TrackKind::Audio, "A");
        let b = d.project.add_track(TrackKind::Audio, "B");
        let sr = d.engine.sample_rate();
        d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "t", None);
        d.add_audio_clip(Some(b), 0.0, tone(sr, 1.0), "t", None);
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(a), &r);
        d.project.track_mut(a).unwrap().volume = 0.5;
        let render = |s: &project::Snap| engine::Shared::offline(sr).render_offline(s, sr as u64 / 2, &|_| {});
        let tapped = |d: &DawState, pt: project::TapPoint| {
            let mut s = d.project.snapshot();
            s.tap = Some((a, pt));
            rms(&render(&s).channels[0][4800..20000])
        };
        let (pre, post) = (tapped(&d, project::TapPoint::PreFader), tapped(&d, project::TapPoint::PostFader));
        assert!(pre > 0.01);
        assert!((post / pre - 0.5).abs() < 0.01, "post {post} pre {pre}");
        d.project.track_mut(a).unwrap().mute = true;
        assert!((tapped(&d, project::TapPoint::PreFader) - pre).abs() < 1e-4, "muted tracks still tap");
        d.project.track_mut(a).unwrap().mute = false;
        // a soloed snapshot sounds like soloing by hand, and leaves the project alone
        let s1 = render(&d.project.snapshot_soloed(a));
        assert!(!d.project.track(a).unwrap().solo);
        d.project.track_mut(a).unwrap().solo = true;
        let s2 = render(&d.project.snapshot());
        assert!(s1.channels[0].iter().zip(&s2.channels[0]).all(|(x, y)| (x - y).abs() < 1e-6));
        assert!(rms(&s1.channels[0][4800..20000]) > 0.01);
    }

    fn stems_project() -> (DawState, u64, u64, u32) {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        d.project.master_volume = 1.0;
        for t in d.project.tracks.iter_mut() {
            t.mute = true;
        }
        let a = d.project.add_track(TrackKind::Audio, "A");
        let b = d.project.add_track(TrackKind::Audio, "B/2");
        let sr = d.engine.sample_rate();
        d.add_audio_clip(Some(a), 0.0, tone(sr, 1.0), "t", None);
        d.add_audio_clip(Some(b), 2.0, tone(sr, 0.5), "t", None);
        (d, a, b, sr)
    }

    /// Stems all have one length from the render start, and through the mix they add up
    /// to the song.
    #[test]
    fn stems_line_up() {
        let (mut d, _, _, sr) = stems_project();
        for content in [render::StemContent::Mix, render::StemContent::TrackOnly] {
            d.project.render.stem_content = content;
            let stems: Vec<AudioBuf> = d.stem_renders().into_iter().map(|(_, f)| f(&|_| {})).collect();
            assert_eq!(stems.len(), 2);
            assert_eq!(stems[0].len(), stems[1].len());
            let full = engine::Shared::offline(sr).render_offline(&d.project.snapshot(), stems[0].len() as u64, &|_| {});
            for i in (0..full.len()).step_by(7) {
                let sum = stems[0].channels[0][i] + stems[1].channels[0][i];
                assert!((sum - full.channels[0][i]).abs() < 1e-4, "{content:?} at {i}");
            }
        }
    }

    /// Muted and empty tracks get no stem; groups only when asked.
    #[test]
    fn stem_track_selection() {
        let (mut d, a, b, _) = stems_project();
        let empty = d.project.add_track(TrackKind::Audio, "Empty");
        let muted = d.project.add_track(TrackKind::Audio, "Muted");
        let sr = d.engine.sample_rate();
        d.add_audio_clip(Some(muted), 0.0, tone(sr, 0.5), "t", None);
        d.project.track_mut(muted).unwrap().mute = true;
        assert_eq!(d.stem_tracks(), vec![a, b]);
        let g = d.group_tracks(&[a, b]).unwrap();
        assert_eq!(d.stem_tracks(), vec![a, b]);
        d.project.render.stem_groups = true;
        assert_eq!(d.stem_tracks(), vec![g, a, b]);
        let _ = empty;
        let names: Vec<String> = d.stem_renders().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names[2], "B/2");
    }

    /// A track with a clip and an insert, everything else muted.
    fn freeze_project() -> (DawState, u64, u64, u32) {
        let (mut d, a, b, sr) = stems_project();
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(a), &r);
        d.project.track_mut(a).unwrap().volume = 0.5;
        (d, a, b, sr)
    }

    /// Frozen, a track sounds as it did live, even when it was muted while freezing.
    #[test]
    fn freeze_matches_live() {
        let (mut d, a, _, sr) = freeze_project();
        let render = |d: &DawState| engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64 * 2, &|_| {});
        let live = render(&d);
        d.project.track_mut(a).unwrap().mute = true;
        d.freeze_track_now(a).unwrap();
        assert!(d.project.track(a).unwrap().frozen.is_some());
        d.project.track_mut(a).unwrap().mute = false;
        let frozen = render(&d);
        assert!(rms(&frozen.channels[0][4800..40000]) > 0.01);
        for i in 0..live.len() {
            assert!((live.channels[0][i] - frozen.channels[0][i]).abs() < 1e-4, "at {i}");
        }
        // a frozen track plays its frozen audio, not its clips and devices
        let silent = Arc::new(AudioBuf::new(2, 16, sr));
        d.project.track_mut(a).unwrap().frozen.as_mut().unwrap().audio = silent;
        let b_muted = render(&d);
        let tail = &b_muted.channels[0][4800..40000];
        assert!(rms(tail) < rms(&live.channels[0][4800..40000]) * 0.01, "instruments and clips are skipped");
        // unfreeze plays live again
        d.unfreeze_track(a);
        assert!(d.project.track(a).unwrap().frozen.is_none());
        let again = render(&d);
        assert!((rms(&again.channels[0][4800..40000]) - rms(&live.channels[0][4800..40000])).abs() < 1e-4);
    }

    /// The freeze survives save / load and undo / redo.
    #[test]
    fn freeze_saves_and_undoes() {
        let (mut d, a, _, _) = freeze_project();
        d.checkpoint();
        d.freeze_track_now(a).unwrap();
        d.checkpoint();
        let n = d.project.track(a).unwrap().frozen.as_ref().unwrap().audio.len();
        let dir = std::env::temp_dir().join(format!("karvus_freeze_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.karvus");
        file::save(&d, &path).unwrap();
        let mut e = DawState::new();
        file::load(&mut e, &path).unwrap();
        let t = e.project.tracks.iter().find(|t| t.name == "A").unwrap();
        let f = t.frozen.as_ref().expect("still frozen after loading");
        assert_eq!(f.audio.len(), n);
        assert!(!t.freeze_stale(&e.project, e.engine.sample_rate()), "fresh after loading");
        std::fs::remove_dir_all(&dir).ok();
        d.undo();
        assert!(d.project.track(a).unwrap().frozen.is_none());
        d.redo();
        assert!(d.project.track(a).unwrap().frozen.is_some());
    }

    /// Edits to what was frozen (or the tempo) make the freeze out of date; other tracks don't.
    #[test]
    fn freeze_goes_out_of_date() {
        let (mut d, a, b, sr) = freeze_project();
        d.freeze_track_now(a).unwrap();
        let stale = |d: &DawState| d.project.track(a).unwrap().freeze_stale(&d.project, sr);
        assert!(!stale(&d));
        d.project.track_mut(b).unwrap().clips[0].start = 3.0;
        d.project.track_mut(a).unwrap().volume = 0.9;
        assert!(!stale(&d), "other tracks and the fader stay fresh");
        if let ClipData::Audio(c) = &mut d.project.track_mut(a).unwrap().clips[0].data {
            c.gain = 0.3;
        }
        assert!(stale(&d), "clip edit");
        d.freeze_track_now(a).unwrap();
        assert!(!stale(&d));
        d.project.bpm = 90.0;
        assert!(stale(&d), "tempo change");
    }

    /// A video-only track makes no sound (not even as a sidechain key) and saves.
    #[test]
    fn video_only_is_silent() {
        let (mut d, a, b, sr) = stems_project();
        let render = |d: &DawState| engine::Shared::offline(sr).render_offline(&d.project.snapshot(), sr as u64, &|_| {});
        let both = rms(&render(&d).channels[0][4800..20000]);
        d.project.track_mut(b).unwrap().mute = true;
        let a_only = rms(&render(&d).channels[0][4800..20000]);
        d.project.track_mut(a).unwrap().video_only = true;
        assert!(rms(&render(&d).channels[0]) < 1e-6, "video only is silent");
        assert!(both > 0.0 && a_only > 0.01);
        let dir = std::env::temp_dir().join(format!("karvus_vo_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v.karvus");
        file::save(&d, &path).unwrap();
        let mut e = DawState::new();
        file::load(&mut e, &path).unwrap();
        assert!(e.project.tracks.iter().find(|t| t.name == "A").unwrap().video_only);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Bounce: a new audio track under the source plays what the source played after its
    /// inserts; the source becomes video only; one undo takes it all back.
    #[test]
    fn bounce_track_matches() {
        let (mut d, a, _, sr) = freeze_project();
        let pre = |d: &DawState, id: u64| {
            let mut s = d.project.snapshot();
            s.tap = Some((id, project::TapPoint::PreFader));
            engine::Shared::offline(sr).render_offline(&s, sr as u64 * 2, &|_| {})
        };
        let before = pre(&d, a);
        d.checkpoint();
        let n = d.project.tracks.len();
        let nb = d.bounce_track_now(a, BounceFrom::Inserts, true).unwrap();
        d.checkpoint();
        assert_eq!(d.project.tracks.len(), n + 1);
        let ia = d.project.tracks.iter().position(|t| t.id == a).unwrap();
        assert_eq!(d.project.tracks[ia + 1].id, nb, "right under the source");
        let t = d.project.track(nb).unwrap();
        assert_eq!(t.kind, TrackKind::Audio);
        assert_eq!(t.name, "A (bounce)");
        assert!(d.project.track(a).unwrap().video_only);
        let after = pre(&d, nb);
        for i in (0..before.len()).step_by(5) {
            assert!((before.channels[0][i] - after.channels[0][i]).abs() < 1e-3, "at {i}: {} vs {}", before.channels[0][i], after.channels[0][i]);
        }
        d.undo();
        assert_eq!(d.project.tracks.len(), n);
        assert!(!d.project.track(a).unwrap().video_only);
    }

    fn midi_take_project() -> (DawState, u64) {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let t = d.project.add_track(TrackKind::Instrument, "Keys");
        d.project.track_mut(t).unwrap().armed = true;
        // 3/4 from bar 2 (beat 4): bars at 0, 4, 7, 10…
        d.project.tempo_map.sigs.push(crate::daw::tempo::SigPoint { beat: 4.0, num: 3, den: 4 });
        d.project.tempo_map.points.push(crate::daw::tempo::TempoPoint { beat: 4.0, bpm: 90.0, ramp: false });
        d.project.tempo_map.normalise();
        (d, t)
    }

    fn take_notes(d: &DawState, t: u64) -> Vec<(f64, f64, f64, f64, u8)> {
        d.project.track(t).unwrap().clips.iter().flat_map(|c| match &c.data {
            ClipData::Midi(n) => n.iter().map(|n| (c.start, c.len, n.start, n.len, n.key)).collect::<Vec<_>>(),
            _ => vec![],
        }).collect()
    }

    /// A take becomes a clip from the bar it started in to the bar line after its last
    /// note, through the tempo map and signature changes.
    #[test]
    fn midi_take_to_clip() {
        use crate::midi_in::MidiMsg;
        let (mut d, t) = midi_take_project();
        assert!(d.start_midi_take(5.0));
        d.take_midi(5.5, MidiMsg::NoteOn { key: 60, vel: 100 });
        d.take_midi(6.0, MidiMsg::NoteOff { key: 60 });
        d.take_midi(7.25, MidiMsg::NoteOn { key: 64, vel: 80 });
        d.take_midi(7.5, MidiMsg::NoteOff { key: 64 });
        d.finish_midi_take(8.0);
        let n = take_notes(&d, t);
        assert_eq!(n.len(), 2);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(n[0].0, 4.0) && close(n[0].1, 6.0), "clip {:?}", n[0]);
        assert!(close(n[0].2, 1.5) && close(n[0].3, 0.5) && n[0].4 == 60);
        assert!(close(n[1].2, 3.25) && close(n[1].3, 0.25) && n[1].4 == 64);
        let c = &d.project.track(t).unwrap().clips[0];
        assert!(c.pattern != 0);
        assert!(d.midi_take.is_none());
        d.checkpoint();
        d.undo();
        assert!(d.project.track(t).unwrap().clips.is_empty(), "one undo step");
    }

    /// Notes still held when recording stops end there.
    #[test]
    fn sustain_and_stop_close_notes() {
        use crate::midi_in::MidiMsg;
        let (mut d, t) = midi_take_project();
        d.start_midi_take(0.0);
        d.take_midi(1.0, MidiMsg::NoteOn { key: 60, vel: 100 });
        d.finish_midi_take(2.5);
        let n = take_notes(&d, t);
        assert_eq!(n.len(), 1);
        assert!((n[0].3 - 1.5).abs() < 1e-9);
    }

    #[test]
    fn midi_take_empty_adds_nothing() {
        let (mut d, t) = midi_take_project();
        d.start_midi_take(0.0);
        d.finish_midi_take(3.0);
        assert!(d.project.track(t).unwrap().clips.is_empty());
        d.project.track_mut(t).unwrap().armed = false;
        assert!(!d.start_midi_take(0.0), "nothing armed");
    }

    /// MIDI learn maps the next controller to the knob; it takes over only once it reaches
    /// the knob's value, then follows.
    #[test]
    fn midi_learn_maps_and_takes_over() {
        use automation::{vol_to_norm, Target};
        let mut d = DawState::new();
        let t = d.project.add_track(TrackKind::Audio, "A");
        d.project.track_mut(t).unwrap().volume = crate::daw::automation::norm_to_vol(0.3);
        let vol = |d: &DawState| vol_to_norm(d.project.track(t).unwrap().volume);
        d.learning = Some(Target::TrackVolume(t));
        d.midi_cc(0, 21, 0.9);
        assert!(d.learning.is_none());
        assert_eq!(d.project.midi_map.len(), 1);
        assert!((vol(&d) - 0.3).abs() < 1e-3, "learning doesn't move it");
        d.midi_cc(0, 21, 0.8);
        assert!((vol(&d) - 0.3).abs() < 1e-3, "far from the knob: no jump");
        d.midi_cc(0, 21, 0.25);
        assert!((vol(&d) - 0.25).abs() < 1e-3, "crossed the knob: taken over");
        d.midi_cc(0, 21, 0.6);
        assert!((vol(&d) - 0.6).abs() < 1e-3, "follows");
        // moved by hand: the controller has to pick it up again
        d.project.track_mut(t).unwrap().volume = crate::daw::automation::norm_to_vol(0.1);
        d.midi_cc(0, 21, 0.62);
        assert!((vol(&d) - 0.1).abs() < 1e-3);
        // other controllers do nothing
        d.midi_cc(0, 22, 0.1);
        assert!((vol(&d) - 0.1).abs() < 1e-3);
    }

    /// Learning again replaces a mapping of the same knob or the same controller.
    #[test]
    fn midi_learn_replaces() {
        use automation::Target;
        let mut d = DawState::new();
        let t = d.project.add_track(TrackKind::Audio, "A");
        d.learning = Some(Target::TrackVolume(t));
        d.midi_cc(0, 21, 0.5);
        d.learning = Some(Target::TrackVolume(t));
        d.midi_cc(0, 22, 0.5);
        assert_eq!(d.project.midi_map.len(), 1);
        assert_eq!(d.project.midi_map[0].cc, 22);
        d.learning = Some(Target::TrackPan(t));
        d.midi_cc(0, 22, 0.5);
        assert_eq!(d.project.midi_map.len(), 1);
        assert_eq!(d.project.midi_map[0].target, Target::TrackPan(t));
    }

    /// Mappings save and load with the right tracks and plugins.
    #[test]
    fn midi_map_round_trip() {
        use automation::Target;
        let mut d = DawState::new();
        let _ = d.project.add_track(TrackKind::Audio, "first");
        let t = d.project.add_track(TrackKind::Audio, "A");
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC);
        d.add_fx(Some(t), &r);
        let fx = d.project.track(t).unwrap().fx[0].id;
        d.learning = Some(Target::Param { track: Some(t), plugin: fx, index: 0 });
        d.midi_cc(3, 30, 0.5);
        d.learning = Some(Target::TrackPan(t));
        d.midi_cc(0, 31, 0.5);
        let dir = std::env::temp_dir().join(format!("karvus_mm_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.karvus");
        file::save(&d, &path).unwrap();
        let mut e = DawState::new();
        file::load(&mut e, &path).unwrap();
        let t2 = e.project.tracks.iter().find(|x| x.name == "A").unwrap();
        let (t2id, fx2) = (t2.id, t2.fx[0].id);
        assert_eq!(e.project.midi_map.len(), 2);
        assert!(e.project.midi_map.iter().any(|m| m.ch == 3 && m.cc == 30 && m.target == Target::Param { track: Some(t2id), plugin: fx2, index: 0 }));
        assert!(e.project.midi_map.iter().any(|m| m.cc == 31 && m.target == Target::TrackPan(t2id)));
        std::fs::remove_dir_all(&dir).ok();
        // a mapped plugin parameter moves with the controller once picked up
        let before = e.project.target_value(Target::Param { track: Some(t2id), plugin: fx2, index: 0 }).unwrap();
        e.midi_cc(3, 30, before);
        e.midi_cc(3, 30, (before + 0.1).min(1.0));
        let after = e.project.target_value(Target::Param { track: Some(t2id), plugin: fx2, index: 0 }).unwrap();
        assert!((after - (before + 0.1).min(1.0)).abs() < 1e-3, "{before} -> {after}");
    }
}


