//! Project model (owned by the UI) and the immutable snapshot the audio engine plays.

use super::sampler::{SamplerRt, SamplerSettings};
use crate::audio::AudioBuf;
use crate::plugins::{PluginRef, SharedPlugin};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// Beats from the clip start.
    pub start: f64,
    pub len: f64,
    pub key: u8,
    pub vel: u8,
    #[serde(skip)]
    pub selected: bool,
}

#[derive(Clone)]
pub struct AudioClip {
    pub buf: Arc<AudioBuf>,
    /// Start offset into the buffer, in buffer samples.
    pub offset: usize,
    pub gain: f32,
    /// Where the audio came from (informational).
    #[allow(dead_code)]
    pub path: Option<PathBuf>,
}

#[derive(Clone)]
pub enum ClipData {
    Audio(AudioClip),
    Midi(Vec<Note>),
}

#[derive(Clone)]
pub struct Clip {
    pub id: u64,
    pub name: String,
    /// Position and length in beats.
    pub start: f64,
    pub len: f64,
    pub data: ClipData,
    pub muted: bool,
}

impl Clip {
    pub fn end(&self) -> f64 {
        self.start + self.len
    }
    pub fn is_midi(&self) -> bool {
        matches!(self.data, ClipData::Midi(_))
    }
}

pub struct Sampler {
    pub sample: Option<Arc<AudioBuf>>,
    pub sample_name: String,
    pub sample_path: Option<PathBuf>,
    pub settings: SamplerSettings,
    /// Realtime state built from `settings` (rebuilt in the background on change).
    pub rt: Option<Arc<SamplerRt>>,
    /// A rebuild is running for this render key.
    pub building: Option<String>,
    pub detected_hz: Option<f64>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self { sample: None, sample_name: String::new(), sample_path: None, settings: Default::default(), rt: None, building: None, detected_hz: None }
    }
}

pub struct PluginSlot {
    pub id: u64,
    pub plugin: SharedPlugin,
    pub r: PluginRef,
    pub name: String,
    pub enabled: bool,
    pub mix: f32,
}

pub enum InstKind {
    Sampler(Box<Sampler>),
    Plugin(PluginSlot),
}

/// One instrument in a track's rack. Several slots play together (layering); each can be
/// limited to a key range and transposed.
pub struct InstSlot {
    pub id: u64,
    pub kind: InstKind,
    pub enabled: bool,
    pub volume: f32,
    pub pan: f32,
    pub transpose: i32,
    pub key_lo: u8,
    pub key_hi: u8,
}

impl InstSlot {
    pub fn new(id: u64, kind: InstKind) -> Self {
        Self { id, kind, enabled: true, volume: 1.0, pan: 0.0, transpose: 0, key_lo: 0, key_hi: 127 }
    }
    pub fn name(&self) -> String {
        match &self.kind {
            InstKind::Sampler(s) if s.sample.is_some() => format!("Sampler: {}", s.sample_name),
            InstKind::Sampler(_) => "Karvus Sampler".into(),
            InstKind::Plugin(p) => p.name.clone(),
        }
    }
    pub fn sampler(&self) -> Option<&Sampler> {
        match &self.kind {
            InstKind::Sampler(s) => Some(s),
            _ => None,
        }
    }
    pub fn sampler_mut(&mut self) -> Option<&mut Sampler> {
        match &mut self.kind {
            InstKind::Sampler(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    Audio,
    Instrument,
}

pub struct Track {
    pub id: u64,
    pub name: String,
    pub kind: TrackKind,
    /// Instrument rack (instrument tracks).
    pub instruments: Vec<InstSlot>,
    /// Slot shown in the instrument panel.
    pub sel_inst: Option<u64>,
    pub clips: Vec<Clip>,
    pub fx: Vec<PluginSlot>,
    /// Linear gain.
    pub volume: f32,
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    pub color: usize,
    pub height: f32,
}

pub struct Project {
    pub name: String,
    pub path: Option<PathBuf>,
    pub bpm: f64,
    pub beats_per_bar: u32,
    pub tracks: Vec<Track>,
    pub master_fx: Vec<PluginSlot>,
    pub master_volume: f32,
    pub loop_on: bool,
    pub loop_start: f64,
    pub loop_end: f64,
    pub metronome: bool,
    pub next_id: u64,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            name: "Untitled".into(),
            path: None,
            bpm: 140.0,
            beats_per_bar: 4,
            tracks: Vec::new(),
            master_fx: Vec::new(),
            master_volume: 0.8,
            loop_on: false,
            loop_start: 0.0,
            loop_end: 16.0,
            metronome: false,
            next_id: 1,
        }
    }
}

impl Project {
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn add_track(&mut self, kind: TrackKind, name: &str) -> u64 {
        let id = self.new_id();
        let color = self.tracks.len();
        let mut instruments = Vec::new();
        let mut sel_inst = None;
        if kind == TrackKind::Instrument {
            let sid = self.new_id();
            instruments.push(InstSlot::new(sid, InstKind::Sampler(Box::default())));
            sel_inst = Some(sid);
        }
        self.tracks.push(Track {
            id,
            name: name.to_string(),
            kind,
            instruments,
            sel_inst,
            clips: Vec::new(),
            fx: Vec::new(),
            volume: 0.8,
            pan: 0.0,
            mute: false,
            solo: false,
            color,
            height: 64.0,
        });
        id
    }

    pub fn track(&self, id: u64) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }
    pub fn track_mut(&mut self, id: u64) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }

    pub fn find_clip_mut(&mut self, clip: u64) -> Option<(&mut Track, usize)> {
        for t in self.tracks.iter_mut() {
            if let Some(i) = t.clips.iter().position(|c| c.id == clip) {
                return Some((t, i));
            }
        }
        None
    }

    pub fn clip(&self, clip: u64) -> Option<(&Track, &Clip)> {
        self.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == clip).map(|c| (t, c)))
    }

    /// End of the last clip, in beats.
    pub fn song_end(&self) -> f64 {
        self.tracks.iter().flat_map(|t| t.clips.iter()).map(|c| c.end()).fold(0.0, f64::max)
    }

    pub fn beats_to_secs(&self, b: f64) -> f64 {
        b * 60.0 / self.bpm
    }

    pub fn snapshot(&self) -> Snap {
        let any_solo = self.tracks.iter().any(|t| t.solo);
        Snap {
            bpm: self.bpm,
            beats_per_bar: self.beats_per_bar,
            loop_range: if self.loop_on && self.loop_end > self.loop_start { Some((self.loop_start, self.loop_end)) } else { None },
            metronome: self.metronome,
            master_volume: self.master_volume,
            master_fx: self.master_fx.iter().map(FxSnap::from).collect(),
            tracks: self
                .tracks
                .iter()
                .map(|t| TrackSnap {
                    id: t.id,
                    volume: t.volume,
                    pan: t.pan,
                    audible: !t.mute && (!any_solo || t.solo),
                    clips: t
                        .clips
                        .iter()
                        .filter(|c| !c.muted)
                        .map(|c| ClipSnap {
                            start: c.start,
                            len: c.len,
                            data: match &c.data {
                                ClipData::Audio(a) => ClipSnapData::Audio { buf: a.buf.clone(), offset: a.offset, gain: a.gain },
                                ClipData::Midi(n) => ClipSnapData::Midi(Arc::new(n.clone())),
                            },
                        })
                        .collect(),
                    insts: t
                        .instruments
                        .iter()
                        .filter(|s| s.enabled)
                        .filter_map(|s| {
                            let inst = match &s.kind {
                                InstKind::Sampler(x) => InstSnap::Sampler(x.rt.clone()?),
                                InstKind::Plugin(p) => InstSnap::Plugin(p.plugin.clone()),
                            };
                            Some(InstSlotSnap { id: s.id, inst, volume: s.volume, pan: s.pan, transpose: s.transpose, key_lo: s.key_lo, key_hi: s.key_hi })
                        })
                        .collect(),
                    fx: t.fx.iter().map(FxSnap::from).collect(),
                })
                .collect(),
        }
    }
}

// ---------------------------------------------------------------- engine snapshot

pub struct FxSnap {
    pub plugin: SharedPlugin,
    pub enabled: bool,
    pub mix: f32,
}

impl From<&PluginSlot> for FxSnap {
    fn from(p: &PluginSlot) -> Self {
        Self { plugin: p.plugin.clone(), enabled: p.enabled, mix: p.mix }
    }
}

pub enum ClipSnapData {
    Audio { buf: Arc<AudioBuf>, offset: usize, gain: f32 },
    Midi(Arc<Vec<Note>>),
}

pub struct ClipSnap {
    pub start: f64,
    pub len: f64,
    pub data: ClipSnapData,
}

pub enum InstSnap {
    Sampler(Arc<SamplerRt>),
    Plugin(SharedPlugin),
}

pub struct InstSlotSnap {
    pub id: u64,
    pub inst: InstSnap,
    pub volume: f32,
    pub pan: f32,
    pub transpose: i32,
    pub key_lo: u8,
    pub key_hi: u8,
}

pub struct TrackSnap {
    pub id: u64,
    pub volume: f32,
    pub pan: f32,
    pub audible: bool,
    pub clips: Vec<ClipSnap>,
    pub insts: Vec<InstSlotSnap>,
    pub fx: Vec<FxSnap>,
}

pub struct Snap {
    pub bpm: f64,
    pub beats_per_bar: u32,
    pub loop_range: Option<(f64, f64)>,
    pub metronome: bool,
    pub master_volume: f32,
    pub master_fx: Vec<FxSnap>,
    pub tracks: Vec<TrackSnap>,
}

impl Default for Snap {
    fn default() -> Self {
        Self { bpm: 120.0, beats_per_bar: 4, loop_range: None, metronome: false, master_volume: 0.8, master_fx: Vec::new(), tracks: Vec::new() }
    }
}
