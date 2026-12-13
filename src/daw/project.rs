//! Project model (owned by the UI) and the immutable snapshot the audio engine plays.

use super::sampler::{SamplerRt, SamplerSettings};
use crate::audio::AudioBuf;
use crate::plugins::{PluginRef, SharedPlugin};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    /// Syllable of the sampler's sample this note plays (1 = the first; 0 = the whole
    /// region). Other instruments ignore it.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub syl: u8,
    /// Where the note starts inside its syllable, 0..1 of the syllable's length.
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub syl_off: f32,
}

fn is_zero_u8(x: &u8) -> bool {
    *x == 0
}
fn is_zero_f32(x: &f32) -> bool {
    *x == 0.0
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
    pub fade_in: Fade,
    pub fade_out: Fade,
}

/// A clip fade: its length in beats and the shape of the curve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fade {
    pub len: f64,
    /// -1..1: 0 straight, > 0 slow start (exponential), < 0 fast start (logarithmic).
    pub curve: f32,
}

impl Fade {
    /// Gain at `t` (0 = silent end, 1 = full).
    pub fn gain(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        if self.curve.abs() < 1e-4 { t } else { t.powf(2f32.powf(self.curve * 2.0)) }
    }
}

/// Samples of the automatic anti-click fade where a clip cuts into its audio (about 4 ms).
pub const DECLICK_SECS: f64 = 0.004;

/// The fade gain at sample `i` of a clip `len` samples long: user fades (in samples), plus a
/// short anti-click where the clip starts or ends inside the audio (`cut_in`, `cut_out`).
pub fn clip_fade_gain(i: f64, len: f64, fin: (f64, Fade), fout: (f64, Fade), declick: f64, cut_in: bool, cut_out: bool) -> f32 {
    let mut g = 1.0f32;
    let a = if fin.0 > 0.0 { fin.0 } else if cut_in { declick } else { 0.0 };
    if a > 0.0 && i < a {
        g *= if fin.0 > 0.0 { fin.1.gain((i / a) as f32) } else { (i / a) as f32 };
    }
    let b = if fout.0 > 0.0 { fout.0 } else if cut_out { declick } else { 0.0 };
    let left = len - i;
    if b > 0.0 && left < b {
        g *= if fout.0 > 0.0 { fout.1.gain((left / b) as f32) } else { (left / b).max(0.0) as f32 };
    }
    g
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

#[derive(Clone)]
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

#[derive(Clone)]
pub struct PluginSlot {
    pub id: u64,
    pub plugin: SharedPlugin,
    pub r: PluginRef,
    pub name: String,
    pub enabled: bool,
    pub mix: f32,
    /// Built-in devices: their parameters and meters, for the UI (no plugin lock needed).
    pub builtin: Option<std::sync::Arc<crate::plugins::builtin::Shared>>,
    /// Effects with a key input: the track whose output (after its effects and fader)
    /// drives it.
    pub sidechain: Option<u64>,
}

#[derive(Clone)]
pub enum InstKind {
    Sampler(Box<Sampler>),
    Plugin(PluginSlot),
}

/// One instrument in a track's rack. Several slots play together (layering); each can be
/// limited to a key range and transposed.
#[derive(Clone)]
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
    /// A bus: the tracks inside it (`Track::parent`) play through its FX, volume and pan.
    Group,
}

#[derive(Clone)]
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
    /// The group track this one plays into (None: the master).
    pub parent: Option<u64>,
    /// A group with its tracks hidden in the arrangement.
    pub folded: bool,
    /// The track's automation lanes show under it in the arrangement.
    pub show_auto: bool,
}

#[derive(Clone)]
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
    /// The song's key and scale (piano roll highlight and snap).
    pub key_scale: KeyScale,
    /// Tempo and time signature changes after the start (`bpm` / `beats_per_bar` hold there).
    pub tempo_map: super::tempo::TempoMap,
}

/// The song's key and scale: the piano roll shades the scale's rows and can keep notes on
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyScale {
    pub scale: crate::dsp::notes::Scale,
    /// Pitch class of the root (0 = C).
    pub root: u8,
    /// New and moved notes land on the scale.
    pub snap: bool,
}

impl Default for KeyScale {
    fn default() -> Self {
        Self { scale: crate::dsp::notes::Scale::Chromatic, root: 0, snap: false }
    }
}

impl KeyScale {
    pub fn active(&self) -> bool {
        self.scale != crate::dsp::notes::Scale::Chromatic
    }
    pub fn contains(&self, key: i32) -> bool {
        self.scale.intervals().contains(&(key - self.root as i32).rem_euclid(12))
    }
    /// The nearest key on the scale (the lower one on a tie).
    pub fn nearest(&self, key: i32) -> i32 {
        (0..12).flat_map(|d| [key - d, key + d]).find(|k| self.contains(*k)).unwrap_or(key).clamp(0, 127)
    }
    /// The next key on the scale up (`dir` > 0) or down.
    pub fn step(&self, key: i32, dir: i32) -> i32 {
        let s = dir.signum().max(-1);
        let s = if s == 0 { 1 } else { s };
        (1..=12).map(|d| key + s * d).find(|k| self.contains(*k)).unwrap_or(key + s).clamp(0, 127)
    }
    /// Snap `key` if snapping is on.
    pub fn snap_key(&self, key: i32) -> i32 {
        if self.snap && self.active() { self.nearest(key) } else { key }
    }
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
            key_scale: Default::default(),
            tempo_map: Default::default(),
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
            parent: None,
            folded: false,
            show_auto: false,
        });
        id
    }

    /// The group `id` plays into, if that is a group track that exists.
    pub fn parent_of(&self, id: u64) -> Option<u64> {
        let p = self.track(id)?.parent?;
        self.track(p).filter(|t| t.kind == TrackKind::Group).map(|t| t.id)
    }

    /// `a` is `b` or one of the groups `b` sits in.
    pub fn contains(&self, a: u64, b: u64) -> bool {
        let mut cur = Some(b);
        for _ in 0..=self.tracks.len() {
            match cur {
                Some(c) if c == a => return true,
                Some(c) => cur = self.parent_of(c),
                None => return false,
            }
        }
        false
    }

    /// How many groups `id` sits in.
    pub fn depth(&self, id: u64) -> usize {
        let mut n = 0;
        let mut cur = self.parent_of(id);
        while let Some(c) = cur {
            n += 1;
            if n > self.tracks.len() {
                break;
            }
            cur = self.parent_of(c);
        }
        n
    }

    /// Put `id` into group `parent` (None: on the master). Refused (false) when `parent`
    /// isn't a group, or is `id` itself or inside it.
    pub fn set_parent(&mut self, id: u64, parent: Option<u64>) -> bool {
        if let Some(g) = parent {
            if self.track(g).is_none_or(|t| t.kind != TrackKind::Group) || self.contains(id, g) {
                return false;
            }
        }
        match self.track_mut(id) {
            Some(t) => {
                t.parent = parent;
                true
            }
            None => false,
        }
    }

    /// The tracks as the arrangement and mixer list them: each group followed by the tracks
    /// inside it (in project order), with their depth. `folded` leaves out the tracks of
    /// folded groups.
    pub fn tree(&self, folded: bool) -> Vec<(u64, usize)> {
        fn walk(p: &Project, parent: Option<u64>, depth: usize, folded: bool, out: &mut Vec<(u64, usize)>) {
            for t in p.tracks.iter().filter(|t| p.parent_of(t.id) == parent) {
                if out.iter().any(|(id, _)| *id == t.id) {
                    continue;
                }
                out.push((t.id, depth));
                if t.kind == TrackKind::Group && !(folded && t.folded) && depth < 64 {
                    walk(p, Some(t.id), depth + 1, folded, out);
                }
            }
        }
        let mut out = Vec::with_capacity(self.tracks.len());
        walk(self, None, 0, folded, &mut out);
        out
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

    /// The compiled tempo map (beats <-> seconds, bars).
    pub fn tempo(&self) -> super::tempo::Tempo {
        super::tempo::Tempo::new(self.bpm, self.beats_per_bar, &self.tempo_map)
    }

    pub fn beats_to_secs(&self, b: f64) -> f64 {
        if self.tempo_map.points.is_empty() { b * 60.0 / self.bpm.max(1.0) } else { self.tempo().secs(b) }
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
            Target::VideoFx { track, fx, param } => {
                let f = self.track(track)?.video.fx.iter().find(|f| f.id == fx)?;
                let d = f.kind.params().get(param as usize)?;
                Some(crate::plugins::builtin::to_norm(d, f.p(param as usize)) as f32)
            }
        }
    }

    pub fn snapshot(&self) -> Snap {
        let any_solo = self.tracks.iter().any(|t| t.solo);
        // solo reaches the tracks inside a soloed group, and the groups a soloed track plays
        // through
        let soloed = |id: u64| self.tracks.iter().any(|o| o.solo && (self.contains(o.id, id) || self.contains(id, o.id)));
        let mut s = Snap {
            auto: super::automation::AutoSnap::build(&self.automation, self.automation.out.0.clone(), |t| self.target_base(t), |_| true),
            beats_per_bar: self.beats_per_bar,
            tempo: Arc::new(self.tempo()),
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
                    audible: !t.mute && (!any_solo || soloed(t.id)),
                    parent: self.parent_of(t.id),
                    clips: t
                        .clips
                        .iter()
                        .filter(|c| !c.muted)
                        .map(|c| ClipSnap {
                            start: c.start,
                            len: c.len,
                            data: match &c.data {
                                ClipData::Audio(a) => ClipSnapData::Audio { buf: a.buf.clone(), offset: a.offset, gain: a.gain, fade_in: a.fade_in, fade_out: a.fade_out },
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
            order: Vec::new(),
        };
        s.order = track_order(&s.tracks);
        s
    }
}

// ---------------------------------------------------------------- engine snapshot

pub struct FxSnap {
    pub id: u64,
    pub plugin: SharedPlugin,
    pub enabled: bool,
    pub mix: f32,
    pub sidechain: Option<u64>,
}

impl From<&PluginSlot> for FxSnap {
    fn from(p: &PluginSlot) -> Self {
        Self { id: p.id, plugin: p.plugin.clone(), enabled: p.enabled, mix: p.mix, sidechain: p.sidechain }
    }
}

/// The order the engine runs tracks in: a track that feeds a sidechain runs before the
/// tracks it keys, so they hear this block (in a loop, a key hears the previous block), and
/// the tracks in a group run before the group.
pub fn track_order(tracks: &[TrackSnap]) -> Vec<usize> {
    let n = tracks.len();
    let idx = |id: u64| tracks.iter().position(|t| t.id == id);
    let deps: Vec<Vec<usize>> = tracks
        .iter()
        .map(|t| {
            let keys = t.fx.iter().filter_map(|f| f.sidechain.and_then(idx));
            let members = tracks.iter().enumerate().filter(|(_, c)| c.parent == Some(t.id)).map(|(j, _)| j);
            keys.chain(members).filter(|&j| tracks[j].id != t.id).collect()
        })
        .collect();
    let mut done = vec![false; n];
    let mut order = Vec::with_capacity(n);
    while order.len() < n {
        let before = order.len();
        for i in 0..n {
            if !done[i] && deps[i].iter().all(|&j| done[j]) {
                done[i] = true;
                order.push(i);
            }
        }
        if order.len() == before {
            // a loop: run the first waiting track anyway
            let i = (0..n).find(|&i| !done[i]).expect("some track waits");
            done[i] = true;
            order.push(i);
        }
    }
    order
}

pub enum ClipSnapData {
    Audio { buf: Arc<AudioBuf>, offset: usize, gain: f32, fade_in: Fade, fade_out: Fade },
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
    /// The group track this one's output goes to (None: the master).
    pub parent: Option<u64>,
    pub volume: f32,
    pub pan: f32,
    pub audible: bool,
    pub clips: Vec<ClipSnap>,
    pub insts: Vec<InstSlotSnap>,
    pub fx: Vec<FxSnap>,
}

pub struct Snap {
    pub auto: super::automation::AutoSnap,
    pub beats_per_bar: u32,
    pub tempo: Arc<super::tempo::Tempo>,
    pub loop_range: Option<(f64, f64)>,
    pub metronome: bool,
    pub master_volume: f32,
    pub master_fx: Vec<FxSnap>,
    pub tracks: Vec<TrackSnap>,
    /// Indices into `tracks`, in the order to run them (`track_order`).
    pub order: Vec<usize>,
}

impl Default for Snap {
    fn default() -> Self {
        Self { auto: Default::default(), beats_per_bar: 4, tempo: Default::default(), loop_range: None, metronome: false, master_volume: 0.8, master_fx: Vec::new(), tracks: Vec::new(), order: Vec::new() }
    }
}

#[cfg(test)]
mod slide_tests {
    use super::*;

    fn n(start: f64, len: f64, key: u8, slide: bool) -> Note {
        Note { start, len, key, vel: 100, selected: false, slide, ..Default::default() }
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
