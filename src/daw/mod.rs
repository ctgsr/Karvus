//! The DAW: project model, realtime engine, sampler instrument, project files.

pub mod automation;
pub mod engine;
pub mod file;
pub mod flp;
pub mod project;
pub mod render;
pub mod sampler;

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

/// The DAW's floating windows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Win {
    Instrument,
    PianoRoll,
    Patterns,
    Mixer,
    Automation,
    Video,
    Preview,
    Render,
}

impl Win {
    pub const ALL: [Win; 8] = [Win::Instrument, Win::PianoRoll, Win::Patterns, Win::Mixer, Win::Automation, Win::Video, Win::Preview, Win::Render];
    pub fn title(self) -> &'static str {
        match self {
            Win::Instrument => "Instrument",
            Win::PianoRoll => "Piano roll",
            Win::Patterns => "Patterns",
            Win::Mixer => "Mixer",
            Win::Automation => "Automation",
            Win::Video => "Video",
            Win::Preview => "Preview",
            Win::Render => "Render",
        }
    }
    /// Function key that shows / hides the window.
    pub fn key(self) -> egui::Key {
        use egui::Key::*;
        match self {
            Win::Instrument => F6,
            Win::PianoRoll => F7,
            Win::Patterns => F8,
            Win::Mixer => F9,
            Win::Automation => F10,
            Win::Video => F11,
            Win::Preview => F12,
            Win::Render => F5,
        }
    }
}

/// Which windows are open, which was used last (it gets the keyboard), and which should
/// come to the front on the next frame.
pub struct Windows {
    pub open: [bool; 8],
    pub focus: Win,
    pub raise: Option<Win>,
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

pub struct PianoRoll {
    pub view_beat: f64,
    pub px_per_beat: f32,
    /// Key shown at the top edge (float for smooth scroll).
    pub top_key: f32,
    pub key_h: f32,
    pub snap: f64,
    pub last_len: f64,
    pub last_vel: u8,
    /// New notes are slide notes.
    pub slide: bool,
    pub drag: Option<NoteDrag>,
    pub box_sel: Option<(egui::Pos2, egui::Pos2)>,
    pub sounding: Option<u8>,
    pub clipboard: Vec<Note>,
    /// Release time of a note auditioned with the arrow keys.
    pub key_release_at: Option<f64>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum ClipDragKind {
    Move,
    ResizeRight,
    ResizeLeft,
}

#[derive(Clone)]
pub struct ClipDrag {
    pub kind: ClipDragKind,
    pub clip: u64,
    pub grab_beat: f64,
    pub orig: Clip,
    pub moved: bool,
}

pub struct SamplerJob {
    pub track: u64,
    pub slot: u64,
    pub key: String,
    pub result: Arc<SamplerRt>,
}

/// Whose video an edited video goes to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VideoTarget {
    /// (track, rack slot)
    Slot(u64, u64),
    Clip(u64),
}

/// A video being cut to match a sample edited in the sample editor.
pub struct BakeJob {
    pub target: VideoTarget,
    pub rx: Receiver<Result<PathBuf, String>>,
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

pub struct DawState {
    pub project: Project,
    /// `file::fingerprint` of the project as last saved / opened (0: never saved).
    pub saved: u64,
    pub engine: Engine,
    pub snap_dirty: bool,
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
    pub pr: PianoRoll,
    pub meters: HashMap<u64, [f32; 2]>,
    pub master_meter: [f32; 2],
    pub plugin_filter: String,
    /// FX shown in the mixer's editor panel: (track or None = master, fx id).
    pub fx_sel: Option<(Option<u64>, u64)>,
    /// Copied effects (one or a whole chain), pasted as new instances with the same state.
    pub fx_clipboard: Vec<FxCopy>,
    pub sampler_tx: Sender<SamplerJob>,
    pub sampler_rx: Receiver<SamplerJob>,
    pub export: Option<ExportJob>,
    pub browser_dir: PathBuf,
    pub browser_cache: Option<(PathBuf, Vec<(String, PathBuf, bool)>)>,
    pub browser_filter: String,
    pub play_start: u64,
    pub kb_octave: i32,
    pub held_live: Vec<(u64, u8)>,
    pub undo: Vec<Vec<(u64, Vec<Clip>)>>,
    pub redo: Vec<Vec<(u64, Vec<Clip>)>>,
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
    /// Videos being cut for samples sent back from the sample editor.
    pub bakes: Vec<BakeJob>,
    pub video: VideoUi,
    pub auto_ui: crate::ui::daw::automation::AutoUi,
    /// Pattern copied in the Patterns window.
    pub pattern_clipboard: Option<u64>,
    /// Clip copied in the arrangement (Ctrl+C).
    pub clip_clipboard: Option<Clip>,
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
pub struct VideoUi {
    pub tex: Option<egui::TextureHandle>,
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
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let mut d = DawState {
            project: Project::default(),
            saved: 0,
            engine: Engine::new(),
            snap_dirty: true,
            selected_track: None,
            selected_clip: None,
            windows: Windows { open: [true, false, false, false, false, false, true, false], focus: Win::Instrument, raise: None },
            view_beat: 0.0,
            px_per_beat: 28.0,
            scroll_y: 0.0,
            snap: 1.0,
            clip_drag: None,
            loop_drag: None,
            follow: true,
            pr: PianoRoll {
                view_beat: 0.0,
                px_per_beat: 80.0,
                top_key: 84.0,
                key_h: 14.0,
                snap: 0.25,
                last_len: 1.0,
                last_vel: 100,
                slide: false,
                drag: None,
                box_sel: None,
                sounding: None,
                clipboard: Vec::new(),
                key_release_at: None,
            },
            meters: HashMap::new(),
            master_meter: [0.0; 2],
            plugin_filter: String::new(),
            fx_sel: None,
            fx_clipboard: Vec::new(),
            sampler_tx,
            sampler_rx,
            export: None,
            browser_dir: home,
            browser_cache: None,
            browser_filter: String::new(),
            play_start: 0,
            kb_octave: 0,
            held_live: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            renaming: None,
            ctx_clip: None,
            status: None,
            graveyard: Vec::new(),
            video_cache: Default::default(),
            render: None,
            last_render: None,
            bakes: Vec::new(),
            auto_ui: Default::default(),
            pattern_clipboard: None,
            clip_clipboard: None,
            pattern_filter: String::new(),
            pattern_rename: None,
            video: VideoUi { tex: None, frame: None, scene: None, paint: None, eraser: false, page: 0, grid_drag: None, layer: None, clipboard: None },
        };
        d.new_project();
        // GUI checks: KARVUS_WINDOWS=Video,Preview opens those windows instead
        if let Ok(list) = std::env::var("KARVUS_WINDOWS") {
            d.windows.open = [false; 8];
            for name in list.split(',') {
                if let Some(w) = Win::ALL.iter().find(|w| w.title().eq_ignore_ascii_case(name.trim()) || format!("{w:?}").eq_ignore_ascii_case(name.trim())) {
                    d.show(*w);
                }
            }
        }
        d
    }

    pub fn is_open(&self, w: Win) -> bool {
        self.windows.open[w as usize]
    }

    /// Open a window, bring it to the front and give it the keyboard.
    pub fn show(&mut self, w: Win) {
        self.windows.open[w as usize] = true;
        self.windows.focus = w;
        self.windows.raise = Some(w);
    }

    pub fn toggle(&mut self, w: Win) {
        if self.is_open(w) {
            self.windows.open[w as usize] = false;
        } else {
            self.show(w);
        }
    }

    pub fn sr(&self) -> f64 {
        self.engine.sample_rate() as f64
    }

    pub fn spb(&self) -> f64 {
        self.sr() * 60.0 / self.project.bpm.max(1.0)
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
        self.undo.clear();
        self.redo.clear();
        self.snap_dirty = true;
        self.forget_unused_video();
        self.mark_saved();
    }

    /// The project as it is now counts as saved.
    pub fn mark_saved(&mut self) {
        self.saved = file::fingerprint(self);
    }

    /// Changed since it was last saved or opened (a fresh empty project is unchanged).
    pub fn unsaved(&self) -> bool {
        file::fingerprint(self) != self.saved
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

    pub fn stop(&mut self) {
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
        if self.engine.shared.is_playing() {
            self.stop();
        } else {
            self.play();
        }
    }

    pub fn seek_beat(&mut self, beat: f64) {
        let pos = (beat.max(0.0) * self.spb()) as u64;
        self.engine.shared.seek(pos);
        self.play_start = pos;
    }

    pub fn position_beats(&self) -> f64 {
        self.engine.shared.position() as f64 / self.spb()
    }

    // ------------------------------------------------------------------ undo (clips & notes)

    pub fn push_undo(&mut self) {
        let snap: Vec<(u64, Vec<Clip>)> = self.project.tracks.iter().map(|t| (t.id, t.clips.clone())).collect();
        self.undo.push(snap);
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn restore(&mut self, s: Vec<(u64, Vec<Clip>)>) {
        for (id, clips) in s {
            if let Some(t) = self.project.track_mut(id) {
                t.clips = clips;
            }
        }
        self.snap_dirty = true;
    }

    pub fn undo(&mut self) {
        if let Some(s) = self.undo.pop() {
            let cur = self.project.tracks.iter().map(|t| (t.id, t.clips.clone())).collect();
            self.redo.push(cur);
            self.restore(s);
        }
    }

    pub fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            let cur = self.project.tracks.iter().map(|t| (t.id, t.clips.clone())).collect();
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

    pub fn remove_track(&mut self, id: u64) {
        if let Some(i) = self.project.tracks.iter().position(|t| t.id == id) {
            let t = self.project.tracks.remove(i);
            self.project.video.forget_track(id);
            self.project.automation.forget(|t| t.track() == Some(id));
            self.engine.shared.set_snap(self.project.snapshot());
            self.bury_track(t);
            if self.selected_track == Some(id) {
                self.selected_track = self.project.tracks.first().map(|t| t.id);
            }
            self.snap_dirty = true;
        }
    }

    pub fn load_audio(path: &Path, sr: u32) -> Result<(Arc<AudioBuf>, crate::audio::SampleMeta), String> {
        let (buf, meta) = crate::audio::load_file(path).map_err(|e| format!("{e:#}"))?;
        let buf = if buf.sample_rate != sr && buf.sample_rate > 0 {
            let ratio = sr as f64 / buf.sample_rate as f64;
            let n = (buf.len() as f64 * ratio).round() as usize;
            let chans = buf.channels.iter().map(|c| crate::dsp::resample::resample_to_len(c, n, crate::dsp::resample::Interp::Sinc)).collect();
            AudioBuf::from_channels(chans, sr)
        } else {
            buf
        };
        Ok((Arc::new(buf), meta))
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
        let len = secs * self.project.bpm / 60.0;
        let id = self.project.new_id();
        if let Some(t) = self.project.track_mut(track) {
            t.clips.push(Clip {
                id,
                name: name.to_string(),
                start: beat.max(0.0),
                len,
                data: ClipData::Audio(AudioClip { buf, offset: 0, gain: 1.0, video: path.clone().filter(|p| crate::video::is_video(p)), path }),
                muted: false,
                pattern: 0,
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
        t.clips.push(Clip { id, name, start: beat.max(0.0), len, data: ClipData::Midi(Vec::new()), muted: false, pattern });
        self.selected_clip = Some(id);
        self.selected_track = Some(track);
        self.snap_dirty = true;
        Some(id)
    }

    pub fn delete_clip(&mut self, clip: u64) {
        self.push_undo();
        if let Some((t, i)) = self.project.find_clip_mut(clip) {
            t.clips.remove(i);
        }
        if self.selected_clip == Some(clip) {
            self.selected_clip = None;
        }
        self.snap_dirty = true;
    }

    pub fn duplicate_clip(&mut self, clip: u64) {
        self.push_undo();
        let id = self.project.new_id();
        if let Some((t, i)) = self.project.find_clip_mut(clip) {
            let mut c = t.clips[i].clone();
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
        let mut c = src.1;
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
    pub fn sync_patterns(&mut self) {
        let Some(cid) = self.selected_clip else { return };
        let Some((_, c)) = self.project.clip(cid) else { return };
        let ClipData::Midi(notes) = &c.data else { return };
        if c.pattern == 0 {
            return;
        }
        let (pat, name) = (c.pattern, c.name.clone());
        let same = |a: &[Note], b: &[Note]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.start == y.start && x.len == y.len && x.key == y.key && x.vel == y.vel);
        let mut fresh: Option<Vec<Note>> = None;
        let mut changed = false;
        for t in self.project.tracks.iter() {
            for o in t.clips.iter().filter(|o| o.pattern == pat && o.id != cid) {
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
            for o in t.clips.iter_mut().filter(|o| o.pattern == pat && o.id != cid) {
                o.data = ClipData::Midi(fresh.get_or_insert_with(|| src.clone()).clone());
                o.name = name.clone();
            }
        }
        self.snap_dirty = true;
    }

    /// Ctrl+C in the arrangement.
    pub fn copy_clip(&mut self) {
        if let Some((_, c)) = self.selected_clip.and_then(|c| self.project.clip(c)) {
            self.clip_clipboard = Some(c.clone());
            if c.pattern != 0 {
                self.pattern_clipboard = Some(c.pattern);
            }
        }
    }

    /// Ctrl+V in the arrangement: the copied clip at the playhead, on the selected track
    /// when it fits (pattern copies stay linked).
    pub fn paste_clip(&mut self) {
        let Some(mut c) = self.clip_clipboard.clone() else { return };
        let beat = crate::ui::daw::snap_floor(self.position_beats(), if self.snap > 0.0 { self.snap } else { 1.0 });
        let want = if c.is_midi() { TrackKind::Instrument } else { TrackKind::Audio };
        let track = self
            .selected_track
            .filter(|t| self.project.track(*t).map(|t| t.kind == want).unwrap_or(false))
            .or_else(|| self.project.tracks.iter().find(|t| t.clips.iter().any(|x| x.id == c.id)).map(|t| t.id))
            .or_else(|| self.project.tracks.iter().find(|t| t.kind == want).map(|t| t.id));
        let Some(track) = track else { return };
        self.push_undo();
        c.id = self.project.new_id();
        c.start = beat;
        if let Some(t) = self.project.track_mut(track) {
            t.clips.push(c.clone());
        }
        self.selected_clip = Some(c.id);
        self.selected_track = Some(track);
        self.snap_dirty = true;
    }

    /// Notes of the selected MIDI clip.
    pub fn selected_notes_mut(&mut self) -> Option<&mut Vec<Note>> {
        let id = self.selected_clip?;
        let (t, i) = self.project.find_clip_mut(id)?;
        match &mut t.clips[i].data {
            ClipData::Midi(n) => Some(n),
            _ => None,
        }
    }

    // ------------------------------------------------------------------ plugins

    pub fn load_plugin(&mut self, r: &PluginRef) -> Result<PluginSlot, String> {
        let sr = self.sr();
        let mut p = plugins::load(r, sr).map_err(|e| format!("{e:#}"))?;
        p.activate(sr, BLOCK).map_err(|e| format!("{e:#}"))?;
        let name = p.name();
        let id = self.project.new_id();
        let builtin = p.builtin_shared();
        Ok(PluginSlot { id, plugin: plugins::share(p), r: r.clone(), name, enabled: true, mix: 1.0, builtin })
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
            self.project.automation.forget(|t| matches!(t, automation::Target::SlotVolume(_, x) | automation::Target::SlotPan(_, x) | automation::Target::Param { plugin: x, .. } if x == slot));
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
                        if let Err(e) = p.open_editor() {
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
                let clips = t.clips.clone();
                if let Some(sl) = t.instruments.iter_mut().find(|s| s.id == job.slot) {
                    let range = (sl.key_lo, sl.key_hi, sl.transpose);
                    let Some(s) = sl.sampler_mut() else { continue };
                    if s.building.as_deref() == Some(job.key.as_str()) {
                        s.building = None;
                    }
                    if s.settings.render_key() == job.key {
                        let rt = job.result.with_play_settings(s.settings.clone());
                        request_keys(&rt, &clips, range);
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
                let Some(s) = slot.sampler_mut() else { continue };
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
                    let merged = rt.with_play_settings(s.settings.clone());
                    if format!("{:?}", rt.settings()) != format!("{:?}", merged.settings()) {
                        s.rt = Some(merged);
                        self.snap_dirty = true;
                    }
                }
                if !up_to_date && !s.settings.flatten && (s.rt.is_none() || !pointer_down) {
                    // trimming / reversing is cheap: no need for a background job (and the
                    // sample is playable the moment it's loaded)
                    let settings = s.settings.clone();
                    let rt = SamplerRt::new(settings.clone(), prepare_source(&sample, &settings));
                    let rt = rt.with_play_settings(settings);
                    request_keys(&rt, &clips, range);
                    s.rt = Some(rt);
                    s.building = None;
                    self.snap_dirty = true;
                } else if !up_to_date {
                    if s.building.as_deref() != Some(key.as_str()) && !pointer_down {
                        s.building = Some(key.clone());
                        let settings = s.settings.clone();
                        let tx = self.sampler_tx.clone();
                        std::thread::spawn(move || {
                            let src = prepare_source(&sample, &settings);
                            let rt = SamplerRt::new(settings, src);
                            let _ = tx.send(SamplerJob { track, slot: sid, key, result: rt });
                        });
                    }
                }
            }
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
        // spb() is samples per beat
        let start = (a * self.spb()) as u64;
        let len = ((b - a).max(0.0) * self.spb() + if tail { 2.0 * self.sr() } else { 0.0 }) as u64;
        let snap = self.project.snapshot();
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

    /// Render the song as the Render window says, in the background.
    pub fn start_render(&mut self) {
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
        let audio = self.mixdown_range(a, b, whole);
        self.last_render = None;
        self.render = Some(render::start(&s, render::Input { audio, video, min_secs }, out));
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
            VideoTarget::Clip(c) => {
                if let Some((t, i)) = self.project.find_clip_mut(c) {
                    if let ClipData::Audio(a) = &mut t.clips[i].data {
                        a.video = video;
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
            self.status = Some(match &r {
                Ok(p) => format!("Rendered {}", p.display()),
                Err(e) => format!("Render failed: {e}"),
            });
            self.last_render = Some(r);
            self.render = None;
        }
    }

    // ------------------------------------------------------------------ per frame

    /// Pump plugin editors, collect jobs, push a new snapshot when the project changed.
    pub fn update(&mut self, pointer_down: bool) -> bool {
        let mut busy = false;
        for_each_plugin(&mut self.project, |slot| {
            let mut p = slot.plugin.lock();
            if p.editor_open() {
                p.idle();
                busy = true;
            }
        });
        self.sync_patterns();
        self.sync_samplers(pointer_down);
        if self.project.tracks.iter().flat_map(|t| t.instruments.iter()).filter_map(|s| s.sampler()).any(|s| s.building.is_some() || s.rt.as_ref().map(|r| r.pending() > 0).unwrap_or(false)) {
            busy = true;
        }
        if self.snap_dirty {
            self.engine.shared.set_snap(self.project.snapshot());
            self.snap_dirty = false;
            for t in &self.project.tracks {
                for sl in &t.instruments {
                    if let Some(rt) = sl.sampler().and_then(|s| s.rt.as_ref()) {
                        request_keys(rt, &t.clips, (sl.key_lo, sl.key_hi, sl.transpose));
                    }
                }
            }
        }
        // the engine has the new snapshot now: free plugins nobody references any more
        self.graveyard.retain(|p| Arc::strong_count(p) > 1);
        let (m, mm) = self.engine.shared.take_meters();
        for (id, v) in m {
            let e = self.meters.entry(id).or_insert([0.0; 2]);
            *e = [v[0].max(e[0] * 0.85), v[1].max(e[1] * 0.85)];
        }
        self.master_meter = [mm[0].max(self.master_meter[0] * 0.85), mm[1].max(self.master_meter[1] * 0.85)];
        self.poll_render();
        self.poll_bakes();
        if !self.bakes.is_empty() {
            busy = true;
        }
        busy || self.engine.shared.is_playing() || self.export.is_some() || self.render.is_some() || self.master_meter[0] > 0.001
    }

    /// Live note from the UI (keyboard / piano roll) on the selected track.
    pub fn live_note(&mut self, track: u64, key: u8, on: bool) {
        let e = if on { plugins::MidiEvent::note_on(0, key, self.pr.last_vel) } else { plugins::MidiEvent::note_off(0, key) };
        if on {
            if let Some(t) = self.project.track(track) {
                for sl in t.instruments.iter().filter(|s| s.key_lo <= key && key <= s.key_hi) {
                    if let Some(rt) = sl.sampler().and_then(|s| s.rt.as_ref()) {
                        rt.request((key as i32 + sl.transpose).clamp(0, 127) as u8);
                    }
                }
            }
        }
        self.engine.shared.send_live(track, e);
    }
}

fn request_keys(rt: &SamplerRt, clips: &[Clip], slot: (u8, u8, i32)) {
    if !rt.settings().needs_render() {
        return;
    }
    let mut keys = [false; 128];
    for c in clips {
        if let ClipData::Midi(n) = &c.data {
            for n in n.iter().filter(|n| !n.slide) {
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
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 72, vel: 127, selected: false, slide: true });
        let o = render(&d);
        assert!(o.iter().all(|v| v.abs() < 1e-6), "a slide note makes no sound");
        // C5 held; a slide to C6 at beat 2 (1 s) over one beat (0.5 s)
        d.selected_notes_mut().unwrap().clear();
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 8.0, key: 60, vel: 127, selected: false, slide: false });
        d.selected_notes_mut().unwrap().push(Note { start: 2.0, len: 1.0, key: 72, vel: 127, selected: false, slide: true });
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
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 8.0, key: 60, vel: 127, selected: false, slide: false });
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
            points: vec![Point { beat: 0.0, value: 0.0, curve: 0.0 }, Point { beat: 4.0, value: vol_to_norm(1.0), curve: 0.0 }],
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
        notes.push(Note { start: 0.0, len: 0.75, key: 60, vel: 127, selected: false, slide: false });
        notes.push(Note { start: 1.3, len: 1.5, key: 60, vel: 64, selected: false, slide: false });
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
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 60, vel: 100, selected: false, slide: false });
        let pat = d.project.clip(c).unwrap().1.pattern;
        d.insert_pattern(pat, None, 4.0);
        d.add_midi_clip(t0, 8.0, 4.0).unwrap();
        d.project.automation.lanes.push(Lane { id: 1, target: Target::TrackVolume(t1), enabled: true, points: vec![Point { beat: 2.0, value: 0.25, curve: 0.3 }] });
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
        assert_eq!(a.lanes[0].points, vec![Point { beat: 2.0, value: 0.25, curve: 0.3 }]);
        assert_eq!(a.lfos[0].routes.iter().map(|r| r.target).collect::<Vec<_>>(), vec![Target::TrackPan(n0), Target::SlotVolume(n0, nslot)]);
        assert_eq!((a.lfos[0].kind, a.lfos[0].trigger, a.lfos[0].source, a.lfos[0].steps.clone()), (Kind::Steps, Trigger::Single, Some(n1), vec![0.1, 0.9]), "modulator settings and source track");
        let pats = d.patterns();
        assert_eq!(pats.iter().map(|p| p.count).collect::<Vec<_>>(), vec![2, 1], "links kept");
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
        for desc in crate::plugins::builtin::ALL {
            let mut d = DawState::new();
            let t0 = d.project.tracks[0].id;
            d.add_fx(Some(t0), &crate::plugins::builtin::plugin_ref(desc));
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
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 64, vel: 127, selected: false, slide: false });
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
}
