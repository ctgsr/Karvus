//! Project files: `name.karvus` (JSON) + `name_files/` holding audio (WAV) and plugin
//! state chunks. Plugins also store their parameter values as a fallback.

use super::project::*;
use super::sampler::SamplerSettings;
use super::DawState;
use crate::audio::{load_file, save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::plugins::{Format, PluginRef};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
struct PluginFile {
    format: String,
    path: PathBuf,
    sub_id: Option<String>,
    name: String,
    enabled: bool,
    mix: f32,
    state_file: Option<String>,
    params: Vec<f64>,
}

#[derive(Serialize, Deserialize)]
enum InstrumentFile {
    None,
    Sampler { sample: Option<String>, name: String, settings: SamplerSettings },
    Plugin(PluginFile),
}

#[derive(Serialize, Deserialize)]
struct SlotFile {
    inst: InstrumentFile,
    enabled: bool,
    volume: f32,
    pan: f32,
    transpose: i32,
    key_lo: u8,
    key_hi: u8,
}

#[derive(Serialize, Deserialize)]
enum ClipKind {
    Audio { file: String, offset: usize, gain: f32 },
    Midi { notes: Vec<Note> },
}

#[derive(Serialize, Deserialize)]
struct ClipFile {
    name: String,
    start: f64,
    len: f64,
    muted: bool,
    kind: ClipKind,
}

#[derive(Serialize, Deserialize)]
struct TrackFile {
    name: String,
    kind: TrackKind,
    volume: f32,
    pan: f32,
    mute: bool,
    solo: bool,
    color: usize,
    /// Old single-instrument projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instrument: Option<InstrumentFile>,
    #[serde(default)]
    instruments: Vec<SlotFile>,
    fx: Vec<PluginFile>,
    clips: Vec<ClipFile>,
}

#[derive(Serialize, Deserialize)]
struct ProjectFile {
    karvus_project: u32,
    bpm: f64,
    beats_per_bar: u32,
    master_volume: f32,
    loop_on: bool,
    loop_start: f64,
    loop_end: f64,
    metronome: bool,
    tracks: Vec<TrackFile>,
    master_fx: Vec<PluginFile>,
}

fn files_dir(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or("project".into());
    path.with_file_name(format!("{stem}_files"))
}

struct Writer {
    dir: PathBuf,
    written: HashMap<usize, String>,
    n: usize,
}

impl Writer {
    fn audio(&mut self, buf: &Arc<AudioBuf>, hint: &str) -> Result<String> {
        let key = Arc::as_ptr(buf) as usize;
        if let Some(n) = self.written.get(&key) {
            return Ok(n.clone());
        }
        self.n += 1;
        let clean: String = hint.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(40).collect();
        let name = format!("{:03}_{clean}.wav", self.n);
        save_wav(&self.dir.join(&name), buf, WavFormat::Float32, &SampleMeta::default())?;
        self.written.insert(key, name.clone());
        Ok(name)
    }

    fn plugin(&mut self, s: &PluginSlot) -> Result<PluginFile> {
        let mut p = s.plugin.lock();
        let state_file = match p.save_state() {
            Some(data) => {
                self.n += 1;
                let name = format!("{:03}_plugin.bin", self.n);
                std::fs::write(self.dir.join(&name), data)?;
                Some(name)
            }
            None => None,
        };
        let n = p.param_count();
        let params = (0..n).filter_map(|i| p.param_info(i).map(|x| x.value)).collect();
        Ok(PluginFile {
            format: s.r.format.label().to_string(),
            path: s.r.path.clone(),
            sub_id: s.r.sub_id.clone(),
            name: s.r.name.clone(),
            enabled: s.enabled,
            mix: s.mix,
            state_file,
            params,
        })
    }
}

pub fn save(d: &DawState, path: &Path) -> Result<()> {
    let dir = files_dir(path);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // clear old generated files
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(".wav") || n.ends_with(".bin") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let mut w = Writer { dir: dir.clone(), written: HashMap::new(), n: 0 };
    let p = &d.project;
    let mut tracks = Vec::new();
    for t in &p.tracks {
        let mut instruments = Vec::new();
        for sl in &t.instruments {
            let inst = match &sl.kind {
                InstKind::Sampler(s) => InstrumentFile::Sampler {
                    sample: match &s.sample {
                        Some(b) => Some(w.audio(b, &s.sample_name)?),
                        None => None,
                    },
                    name: s.sample_name.clone(),
                    settings: s.settings.clone(),
                },
                InstKind::Plugin(s) => InstrumentFile::Plugin(w.plugin(s)?),
            };
            instruments.push(SlotFile { inst, enabled: sl.enabled, volume: sl.volume, pan: sl.pan, transpose: sl.transpose, key_lo: sl.key_lo, key_hi: sl.key_hi });
        }
        let fx = t.fx.iter().map(|s| w.plugin(s)).collect::<Result<Vec<_>>>()?;
        let mut clips = Vec::new();
        for c in &t.clips {
            let kind = match &c.data {
                ClipData::Audio(a) => ClipKind::Audio { file: w.audio(&a.buf, &c.name)?, offset: a.offset, gain: a.gain },
                ClipData::Midi(n) => ClipKind::Midi { notes: n.clone() },
            };
            clips.push(ClipFile { name: c.name.clone(), start: c.start, len: c.len, muted: c.muted, kind });
        }
        tracks.push(TrackFile { name: t.name.clone(), kind: t.kind, volume: t.volume, pan: t.pan, mute: t.mute, solo: t.solo, color: t.color, instrument: None, instruments, fx, clips });
    }
    let master_fx = p.master_fx.iter().map(|s| w.plugin(s)).collect::<Result<Vec<_>>>()?;
    let f = ProjectFile {
        karvus_project: 1,
        bpm: p.bpm,
        beats_per_bar: p.beats_per_bar,
        master_volume: p.master_volume,
        loop_on: p.loop_on,
        loop_start: p.loop_start,
        loop_end: p.loop_end,
        metronome: p.metronome,
        tracks,
        master_fx,
    };
    std::fs::write(path, serde_json::to_string_pretty(&f)?)?;
    Ok(())
}

fn parse_format(s: &str) -> Format {
    match s {
        "CLAP" => Format::Clap,
        "VST3" => Format::Vst3,
        _ => Format::Vst2,
    }
}

/// Load a project into `d` (replacing the current one). Returns warnings.
pub fn load(d: &mut DawState, path: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(path)?;
    let f: ProjectFile = serde_json::from_str(&text).map_err(|e| anyhow!("not a Karvus project: {e}"))?;
    let dir = files_dir(path);
    let sr = d.engine.sample_rate();
    let mut warnings = Vec::new();
    let mut audio_cache: HashMap<String, Arc<AudioBuf>> = HashMap::new();
    let mut native_cache: HashMap<String, Arc<AudioBuf>> = HashMap::new();

    d.new_project();
    let old = std::mem::take(&mut d.project);
    d.bury_project(old);
    let mut p = Project { bpm: f.bpm, beats_per_bar: f.beats_per_bar, master_volume: f.master_volume, loop_on: f.loop_on, loop_start: f.loop_start, loop_end: f.loop_end, metronome: f.metronome, ..Default::default() };
    p.path = Some(path.to_path_buf());
    p.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    d.project = p;

    let load_plugin = |d: &mut DawState, pf: &PluginFile, warnings: &mut Vec<String>| -> Option<PluginSlot> {
        let r = PluginRef { format: parse_format(&pf.format), path: pf.path.clone(), sub_id: pf.sub_id.clone(), name: pf.name.clone() };
        match d.load_plugin(&r) {
            Ok(mut slot) => {
                slot.enabled = pf.enabled;
                slot.mix = pf.mix;
                let mut restored = false;
                if let Some(sf) = &pf.state_file {
                    if let Ok(data) = std::fs::read(dir.join(sf)) {
                        restored = slot.plugin.lock().load_state(&data);
                    }
                }
                if !restored {
                    let mut pl = slot.plugin.lock();
                    for (i, v) in pf.params.iter().enumerate() {
                        pl.set_param(i, *v);
                    }
                }
                Some(slot)
            }
            Err(e) => {
                warnings.push(format!("{}: {e}", pf.name));
                None
            }
        }
    };

    for tf in &f.tracks {
        let id = d.project.add_track(tf.kind, &tf.name);
        let legacy;
        let list: Vec<&SlotFile> = if let Some(old) = &tf.instrument {
            legacy = SlotFile { inst: clone_inst(old), enabled: true, volume: 1.0, pan: 0.0, transpose: 0, key_lo: 0, key_hi: 127 };
            vec![&legacy]
        } else {
            tf.instruments.iter().collect()
        };
        let mut instruments = Vec::new();
        for sf in list {
            let kind = match &sf.inst {
                InstrumentFile::None => continue,
                InstrumentFile::Sampler { sample, name, settings } => {
                    let mut s = Sampler { sample_name: name.clone(), settings: settings.clone(), ..Default::default() };
                    if let Some(file) = sample {
                        let b = match native_cache.get(file) {
                            Some(b) => Some(b.clone()),
                            None => match load_file(&dir.join(file)) {
                                Ok((b, _)) => {
                                    let b = Arc::new(b);
                                    native_cache.insert(file.clone(), b.clone());
                                    Some(b)
                                }
                                Err(e) => {
                                    warnings.push(format!("sample {file}: {e:#}"));
                                    None
                                }
                            },
                        };
                        s.sample = b;
                    }
                    InstKind::Sampler(Box::new(s))
                }
                InstrumentFile::Plugin(pf) => match load_plugin(d, pf, &mut warnings) {
                    Some(s) => InstKind::Plugin(s),
                    None => continue,
                },
            };
            let sid = d.project.new_id();
            let mut sl = InstSlot::new(sid, kind);
            sl.enabled = sf.enabled;
            sl.volume = sf.volume;
            sl.pan = sf.pan;
            sl.transpose = sf.transpose;
            sl.key_lo = sf.key_lo;
            sl.key_hi = sf.key_hi;
            instruments.push(sl);
        }
        let fx: Vec<PluginSlot> = tf.fx.iter().filter_map(|pf| load_plugin(d, pf, &mut warnings)).collect();
        let mut clips = Vec::new();
        for cf in &tf.clips {
            let data = match &cf.kind {
                ClipKind::Midi { notes } => ClipData::Midi(notes.clone()),
                ClipKind::Audio { file, offset, gain } => {
                    let buf = match audio_cache.get(file) {
                        Some(b) => b.clone(),
                        None => match DawState::load_audio(&dir.join(file), sr) {
                            Ok((b, _)) => {
                                audio_cache.insert(file.clone(), b.clone());
                                b
                            }
                            Err(e) => {
                                warnings.push(format!("audio {file}: {e}"));
                                continue;
                            }
                        },
                    };
                    ClipData::Audio(AudioClip { buf, offset: *offset, gain: *gain, path: None })
                }
            };
            let cid = d.project.new_id();
            clips.push(Clip { id: cid, name: cf.name.clone(), start: cf.start, len: cf.len, data, muted: cf.muted });
        }
        if let Some(t) = d.project.track_mut(id) {
            t.sel_inst = instruments.first().map(|s| s.id);
            t.instruments = instruments;
            t.fx = fx;
            t.clips = clips;
            t.volume = tf.volume;
            t.pan = tf.pan;
            t.mute = tf.mute;
            t.solo = tf.solo;
            t.color = tf.color;
        }
    }
    let mfx: Vec<PluginSlot> = f.master_fx.iter().filter_map(|pf| load_plugin(d, pf, &mut warnings)).collect();
    d.project.master_fx = mfx;
    d.selected_track = d.project.tracks.first().map(|t| t.id);
    d.selected_clip = None;
    d.snap_dirty = true;
    Ok(warnings)
}

fn clone_inst(i: &InstrumentFile) -> InstrumentFile {
    // InstrumentFile isn't Clone (PluginFile carries no handles, so a JSON round trip is fine)
    serde_json::from_value(serde_json::to_value(i).unwrap_or_default()).unwrap_or(InstrumentFile::None)
}
