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
    /// A slide note (as in FL Studio): it makes no sound itself. Over its length it glides
    /// the notes it overlaps on the same track to its key, and they stay there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub slide: bool,
}

/// How far (in semitones) the slide notes in `notes` have bent `note` at `t` (beats from
/// the clip start). Slides starting while the note plays glide it, one after another, from
/// where it is to the slide's key over the slide's length; it stays there afterwards.
pub fn slide_bend(notes: &[Note], note: &Note, t: f64) -> f64 {
    let mut slides: Vec<&Note> = notes.iter().filter(|s| s.slide && s.start >= note.start && s.start < note.start + note.len).collect();
    slides.sort_by(|a, b| a.start.total_cmp(&b.start));
    // the ramp in progress: (start, end, from, to)
    let mut ramp: Option<(f64, f64, f64, f64)> = None;
    let at = |r: Option<(f64, f64, f64, f64)>, x: f64| match r {
        None => 0.0,
        Some((a, b, from, to)) => {
            if x >= b {
                to
            } else {
                from + (to - from) * ((x - a) / (b - a)).clamp(0.0, 1.0)
            }
        }
    };
    for s in slides {
        if t < s.start {
            break;
        }
        let from = at(ramp, s.start);
        ramp = Some((s.start, s.start + s.len.max(1e-6), from, s.key as f64 - note.key as f64));
    }
    at(ramp, t)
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
    /// The video this audio came from: shown in the track's video cell.
    pub video: Option<PathBuf>,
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
    /// MIDI clips with the same pattern id are copies of one pattern: editing one edits
    /// them all (0 = not a pattern, audio clips).
    pub pattern: u64,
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
    /// Built-in devices: their parameters and meters, for the UI (no plugin lock needed).
    pub builtin: Option<std::sync::Arc<crate::plugins::builtin::Shared>>,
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
    /// Pitch bend range of a VST2 plugin, in semitones: slide notes reach VST2 plugins as
    /// pitch bend, so this must match the plugin's own setting.
    pub bend_range: u8,
    /// Video this instrument sends: the notes it plays show it. A sampler sets it from
    /// the video its sample came from; any instrument (a plugin too) can get one by hand.
    pub video: Option<PathBuf>,
}

impl InstSlot {
    pub fn new(id: u64, kind: InstKind) -> Self {
        Self { id, kind, enabled: true, volume: 1.0, pan: 0.0, transpose: 0, key_lo: 0, key_hi: 127, bend_range: 2, video: None }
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
    pub video: crate::video::model::TrackVideo,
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
    pub video: crate::video::model::VideoSettings,
    pub automation: super::automation::Automation,
    /// How "Render" writes the song (format, range, output file).
    pub render: super::render::RenderSettings,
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
            video: Default::default(),
            automation: Default::default(),
            render: Default::default(),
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
            video: Default::default(),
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

    /// Static (unautomated) normalised value of an automation target.
    pub fn target_base(&self, t: super::automation::Target) -> Option<f32> {
        use super::automation::*;
        let slot = |tr: u64, s: u64| self.track(tr).and_then(|t| t.instruments.iter().find(|x| x.id == s));
        match t {
            Target::MasterVolume => Some(vol_to_norm(self.master_volume)),
            Target::TrackVolume(tr) => self.track(tr).map(|t| vol_to_norm(t.volume)),
            Target::TrackPan(tr) => self.track(tr).map(|t| pan_to_norm(t.pan)),
            Target::SlotVolume(tr, s) => slot(tr, s).map(|x| vol_to_norm(x.volume)),
            Target::SlotPan(tr, s) => slot(tr, s).map(|x| pan_to_norm(x.pan)),
            Target::Param { .. } => None,
        }
    }

    pub fn snapshot(&self) -> Snap {
        let any_solo = self.tracks.iter().any(|t| t.solo);
        Snap {
            auto: super::automation::AutoSnap::build(&self.automation, self.automation.out.0.clone(), |t| self.target_base(t)),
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
                            let bend_range = match &s.kind {
                                InstKind::Plugin(p) if p.r.format == crate::plugins::Format::Vst2 => s.bend_range.max(1),
                                _ => 0,
                            };
                            Some(InstSlotSnap { id: s.id, inst, volume: s.volume, pan: s.pan, transpose: s.transpose, key_lo: s.key_lo, key_hi: s.key_hi, bend_range })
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
    pub id: u64,
    pub plugin: SharedPlugin,
    pub enabled: bool,
    pub mix: f32,
}

impl From<&PluginSlot> for FxSnap {
    fn from(p: &PluginSlot) -> Self {
        Self { id: p.id, plugin: p.plugin.clone(), enabled: p.enabled, mix: p.mix }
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
    /// VST2 plugin: slides are sent as pitch bend over this many semitones (0: not VST2).
    pub bend_range: u8,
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
    pub auto: super::automation::AutoSnap,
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
        Self { auto: Default::default(), bpm: 120.0, beats_per_bar: 4, loop_range: None, metronome: false, master_volume: 0.8, master_fx: Vec::new(), tracks: Vec::new() }
    }
}

#[cfg(test)]
mod slide_tests {
    use super::*;

    fn n(start: f64, len: f64, key: u8, slide: bool) -> Note {
        Note { start, len, key, vel: 100, selected: false, slide }
    }

    #[test]
    fn slide_curve() {
        let note = n(0.0, 8.0, 60, false);
        let notes = vec![note, n(2.0, 1.0, 72, true), n(4.0, 2.0, 55, true), n(9.0, 1.0, 40, true)];
        let b = |t| slide_bend(&notes, &note, t);
        assert_eq!(b(1.0), 0.0);
        assert!((b(2.5) - 6.0).abs() < 1e-9, "half way up");
        assert_eq!(b(3.5), 12.0);
        assert!((b(5.0) - 3.5).abs() < 1e-9, "from +12 half way to -5");
        assert_eq!(b(7.0), -5.0);
        assert_eq!(b(20.0), -5.0, "a slide after the note ends doesn't touch it");
        // a slide before the note started doesn't bend it
        let late = n(5.0, 2.0, 64, false);
        assert_eq!(slide_bend(&notes, &late, 5.5), 0.0);
    }
}
