//! The DAW: project model, realtime engine, sampler instrument, project files.

pub mod engine;
pub mod file;
pub mod project;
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BottomTab {
    PianoRoll,
    Instrument,
    Mixer,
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

pub struct ExportJob {
    pub rx: Receiver<AudioBuf>,
    pub progress: Arc<AtomicU32>,
    pub dest: ExportDest,
}

#[derive(Clone)]
pub enum ExportDest {
    File(PathBuf),
    Editor,
}

pub struct DawState {
    pub project: Project,
    pub engine: Engine,
    pub snap_dirty: bool,
    pub selected_track: Option<u64>,
    pub selected_clip: Option<u64>,
    pub bottom: BottomTab,
    pub bottom_open: bool,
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
}

impl DawState {
    pub fn new() -> Self {
        let (sampler_tx, sampler_rx) = channel();
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let mut d = DawState {
            project: Project::default(),
            engine: Engine::new(),
            snap_dirty: true,
            selected_track: None,
            selected_clip: None,
            bottom: BottomTab::Instrument,
            bottom_open: true,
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
        };
        d.new_project();
        d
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

    pub fn remove_track(&mut self, id: u64) {
        if let Some(i) = self.project.tracks.iter().position(|t| t.id == id) {
            let t = self.project.tracks.remove(i);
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
                data: ClipData::Audio(AudioClip { buf, offset: 0, gain: 1.0, path }),
                muted: false,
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
        let n = self.project.track(track)?.clips.len() + 1;
        let t = self.project.track_mut(track)?;
        let name = format!("{} #{n}", t.name);
        t.clips.push(Clip { id, name, start: beat.max(0.0), len, data: ClipData::Midi(Vec::new()), muted: false });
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
        Ok(PluginSlot { id, plugin: plugins::share(p), r: r.clone(), name, enabled: true, mix: 1.0 })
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
            s.sample_path = path;
            s.detected_hz = None;
            if let Some((n, c)) = root {
                s.settings.root = n as f64 + c as f64 / 100.0;
            }
            s.settings.start = 0.0;
            s.settings.end = 1.0;
        }
        if Self::is_default_name(&t.name) {
            t.name = name.chars().take(24).collect();
        }
        self.snap_dirty = true;
        Some(sid)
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

    pub fn start_export(&mut self, dest: ExportDest) {
        if self.export.is_some() {
            return;
        }
        let end_beats = self.project.song_end();
        if end_beats <= 0.0 {
            self.status = Some("Nothing to export: the arrangement is empty".into());
            return;
        }
        let len = ((end_beats * self.spb()) + 2.0 * self.sr()) as u64;
        let snap = self.project.snapshot();
        let shared = self.engine.shared.clone();
        shared.stop();
        let progress = Arc::new(AtomicU32::new(0));
        let pr = progress.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut out = shared.render_offline(&snap, len, &|f| pr.store((f * 1000.0) as u32, Ordering::Relaxed));
            // trim trailing silence (keep tails)
            let mut end = out.len();
            while end > 0 && out.channels.iter().all(|c| c[end - 1].abs() < 1e-5) {
                end -= 1;
            }
            let keep = (end + 2000).min(out.len());
            for c in out.channels.iter_mut() {
                c.truncate(keep);
            }
            let _ = tx.send(out);
        });
        self.export = Some(ExportJob { rx, progress, dest });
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
        busy || self.engine.shared.is_playing() || self.export.is_some() || self.master_meter[0] > 0.001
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
            for n in n {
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
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 64, vel: 127, selected: false });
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
