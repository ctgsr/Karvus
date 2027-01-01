//! Project model (owned by the UI) and the immutable snapshot the audio engine plays.

use super::sampler::{SamplerRt, SamplerSettings};
use super::tuning::{self, StepSet};
use crate::audio::AudioBuf;
use crate::plugins::{PluginRef, SharedPlugin};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    /// Which of the sampler's sub-samplers plays it (0: the main sample).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub sub: u8,
    /// Not played.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mute: bool,
    /// How fast the key is let go, 1..127 (0: as usual).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub rel: u8,
    /// Which of the track's articulations it is played with (0: as the note before).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub art: u8,
    /// Cents above `key` (-50..50): the exact pitch in tunings other than 12 notes an octave.
    #[serde(default, skip_serializing_if = "is_zero_f32", deserialize_with = "super::bend::read_tune")]
    pub tune: f32,
    /// Its pitch curve, vibrato and expression.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "super::bend::read", serialize_with = "super::bend::write")]
    pub bend: Option<Arc<super::bend::Bend>>,
}

impl Note {
    /// The pitch it is written at, in semitones (60 = middle C).
    pub fn pitch(&self) -> f64 {
        self.key as f64 + self.tune as f64 / 100.0
    }
    /// Is its pitch anything but its key, all through?
    pub fn is_bent(&self) -> bool {
        !self.slide && (self.tune != 0.0 || self.bend.is_some())
    }
    /// The nearest key, and the cents that are left.
    pub fn set_pitch(&mut self, semis: f64) {
        let s = if semis.is_finite() { semis.clamp(0.0, 127.0) } else { 0.0 };
        self.key = s.round() as u8;
        self.tune = ((s - s.round()) * 100.0) as f32;
    }
    /// `n` octaves up or down, where there is room.
    pub fn octave(&mut self, n: i32) {
        self.key = (self.key as i32 + 12 * n).clamp(0, 127) as u8;
    }
    /// Cut to `len` beats, or stretched to them with its curves.
    pub fn trim(&mut self, len: f64) {
        if len < self.len {
            self.bend = self.bend.take().and_then(|b| b.cut(len).0.clean()).map(Arc::new);
        }
        self.len = len;
    }
    pub fn stretch_to(&mut self, len: f64) {
        if let Some(b) = self.bend.as_ref().filter(|_| self.len > 0.0 && len != self.len) {
            // (LFOs keep their speed, like vibrato)
            let lfos = super::notefn::lfos(self);
            self.bend = Some(Arc::new(b.stretch(len / self.len)));
            let f = len / self.len;
            self.len = len;
            for m in lfos {
                super::notefn::write_lfo(self, &m.params, m.before.iter().map(|p| super::bend::Point { t: p.t * f, ..*p }).collect());
            }
        }
        self.len = len;
    }
    /// The part from `from` beats after its start, `len` long.
    pub fn part(&self, from: f64, len: f64) -> Note {
        let mut n = Note { start: self.start + from, len: self.len - from, ..self.clone() };
        if from > 0.0 {
            n.bend = n.bend.take().and_then(|b| b.cut(from).1.clean()).map(Arc::new);
        }
        n.trim(len);
        n
    }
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
    slide_way(notes, note, t, |s| s.pitch() - note.pitch())
}

/// The same for anything a slide brings a note to: `to` says how far from the note's own value
/// a slide's is.
pub fn slide_way(notes: &[Note], note: &Note, t: f64, to: impl Fn(&Note) -> f64) -> f64 {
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
        ramp = Some((s.start, s.start + s.len.max(1e-6), from, to(s)));
    }
    at(ramp, t)
}

/// Everything that bends `note` away from its key, in semitones: its tuning, curve, vibrato
/// and slides. `t`: beats from the clip start; `secs`: seconds since the note began.
pub fn note_bend(notes: &[Note], note: &Note, t: f64, secs: f64) -> f64 {
    note.tune as f64 / 100.0 + note.bend.as_ref().map_or(0.0, |b| b.at(t - note.start, secs)) + slide_bend(notes, note, t)
}

/// A sound that isn't there. Its clips play `buf`, a silent stand-in with one sample (past
/// its end a clip is silent anyway), at the offsets they have in the real sound; they are
/// known by it, as clips are by the samples of the bin.
#[derive(Clone)]
pub struct Lost {
    /// Where the file was, as the other program wrote it.
    pub path: PathBuf,
    pub buf: Arc<AudioBuf>,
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
    /// Where in `video` the audio's first sample is.
    pub video_at: VideoAt,
    /// Its own vibrato and scratch.
    pub moves: super::clipmove::ClipMoves,
    /// Its pitch and stretch. `buf`, `offset` and `video_at` are those of the shifted sound
    /// once it is made.
    pub shift: super::clipshift::Shifted,
    pub fade_in: Fade,
    pub fade_out: Fade,
}

/// Where in its video a clip's audio starts, and whether both run backwards there.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoAt {
    pub secs: f64,
    pub back: bool,
    /// Seconds of video per second of audio: not 1 for a sound that was stretched.
    #[serde(skip_serializing_if = "is_one")]
    pub speed: f64,
}

fn is_one(x: &f64) -> bool {
    *x == 1.0
}

impl Default for VideoAt {
    fn default() -> Self {
        Self { secs: 0.0, back: false, speed: 1.0 }
    }
}

impl VideoAt {
    /// Seconds of video per second of audio (negative backwards).
    pub fn rate(&self) -> f64 {
        if self.back { -self.speed } else { self.speed }
    }
    /// As it is, if a file can say so.
    pub fn checked(self) -> Self {
        if self.secs.is_finite() && (0.001..=1000.0).contains(&self.speed) { self } else { Self::default() }
    }
    /// The video's time at `secs` into the audio.
    pub fn time(&self, secs: f64) -> f64 {
        self.secs + self.rate() * secs
    }
}

impl AudioClip {
    /// The way its vibrato and scratch take through the sound, as a clip from beat `start` to
    /// `end` (None: it just plays).
    pub fn way(&self, start: f64, end: f64, tempo: &super::tempo::Tempo) -> Option<super::clipmove::Path> {
        if !self.moves.active() {
            return None;
        }
        let sr = self.buf.sample_rate.max(1) as f64;
        self.moves.path(self.offset as f64 / sr, tempo.dur(start, end), self.buf.len() as f64 / sr, 60.0 / tempo.bpm(start).max(1.0))
    }
    /// Which part of the video goes with the whole buffer.
    pub fn video_map(&self) -> crate::video::timemap::TimeMap {
        let end = self.buf.len() as f64 / self.buf.sample_rate.max(1) as f64;
        crate::video::timemap::TimeMap { segs: vec![crate::video::timemap::Seg { len: self.buf.len(), src: Some((self.video_at.time(0.0), self.video_at.time(end))) }] }
    }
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

impl Default for ClipData {
    fn default() -> Self {
        ClipData::Midi(Vec::new())
    }
}

#[derive(Clone, Default)]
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
    /// Number key (1..9) that places a copy of this clip at the playhead (0: none).
    pub key: u8,
    /// Audio clips: effects on this clip alone, before the track's own.
    pub fx: Vec<PluginSlot>,
    /// Video effects on what this clip shows (its own video, or its notes' video), after
    /// the track's.
    pub video_fx: Vec<crate::video::fx::VideoFx>,
    /// MIDI clips: the pattern beat the clip starts at (trimming the left edge moves it, so
    /// the notes stay where they are in the pattern and linked copies keep theirs). Negative:
    /// empty room before the pattern's start.
    pub offset: f64,
    /// MIDI clips: controller lanes and save points (they belong to the pattern, like its notes).
    pub extra: Option<Arc<super::pattern::Extras>>,
    /// This copy plays a save point of its pattern (1 = A), not the pattern as it is (0).
    pub plays: u8,
    /// How its picture flips (None: as its track does).
    pub flip: Option<crate::video::model::FlipMode>,
}

impl Clip {
    /// The save point it plays, if it has one.
    pub fn playing_save(&self) -> Option<&super::pattern::Save> {
        self.extra.as_ref()?.saves.get((self.plays as usize).checked_sub(1)?)?.as_ref()
    }
    pub fn end(&self) -> f64 {
        self.start + self.len
    }
    /// The notes the clip plays, in beats from the clip start: shifted by `offset`, without
    /// the ones that start before the clip or at / after its end (trimmed away).
    pub fn played_notes(&self) -> Vec<Note> {
        match &self.data {
            ClipData::Midi(n) => window_notes(self.playing_save().map_or(n, |s| &s.notes), self.offset, self.len),
            ClipData::Audio(_) => Vec::new(),
        }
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
    /// More samples in the same instrument: a note picks one with `Note::sub` (1 = the
    /// first), so one track can switch between sounds from the piano roll.
    pub subs: Vec<SubSampler>,
    /// Which one the instrument panel shows (0: the main sample). View state.
    pub sel_sub: usize,
}

/// A sub-sampler: a whole sampler (sample, settings, renders) plus the video it sends.
#[derive(Clone, Default)]
pub struct SubSampler {
    pub s: Sampler,
    pub video: Option<PathBuf>,
}

impl Default for Sampler {
    fn default() -> Self {
        Self { sample: None, sample_name: String::new(), sample_path: None, settings: Default::default(), rt: None, building: None, detected_hz: None, subs: Vec::new(), sel_sub: 0 }
    }
}

impl Sampler {
    /// Sub-sampler `i` (0: this one).
    pub fn unit(&self, i: usize) -> Option<&Sampler> {
        if i == 0 { Some(self) } else { self.subs.get(i - 1).map(|x| &x.s) }
    }
    pub fn unit_mut(&mut self, i: usize) -> Option<&mut Sampler> {
        if i == 0 { Some(self) } else { self.subs.get_mut(i - 1).map(|x| &mut x.s) }
    }
    /// The name shown for sub-sampler `i`.
    pub fn unit_name(&self, i: usize) -> String {
        match self.unit(i) {
            Some(s) if !s.sample_name.is_empty() => s.sample_name.clone(),
            _ if i == 0 => "Main".into(),
            _ => format!("Sub {i}"),
        }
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
    /// Pitch bend range, in semitones, of a plugin without a pitch for single notes (VST2, LV2,
    /// most VST3): bends reach it as pitch bend, so this must match the plugin's own setting.
    pub bend_range: u8,
    /// The plugin gets every note on a channel of its own (MPE).
    pub mpe: bool,
    /// Copies of the plugin its notes are shared out to, each with a pitch bend of its own
    /// (1: just the plugin). `DawState::sync_copies` makes them.
    pub copies: u8,
    /// It takes its tuning from MTS-ESP, so notes are only bent away from that.
    pub mts: bool,
    /// The notes this plugin makes (an arpeggiator, a sequencer) play the instruments below it
    /// in the rack, in place of the track's.
    pub feeds: bool,
    /// Video this instrument sends: the notes it plays show it. A sampler sets it from
    /// the video its sample came from; any instrument (a plugin too) can get one by hand.
    pub video: Option<PathBuf>,
}

impl InstSlot {
    pub fn new(id: u64, kind: InstKind) -> Self {
        Self { id, kind, enabled: true, volume: 1.0, pan: 0.0, transpose: 0, key_lo: 0, key_hi: 127, bend_range: 2, mpe: false, copies: 1, mts: false, feeds: false, video: None }
    }
    /// Is it a plugin that could take MPE? (Karvus's own hear every note as it is.)
    pub fn can_mpe(&self) -> bool {
        matches!(&self.kind, InstKind::Plugin(p) if p.r.format != crate::plugins::Format::Builtin)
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
    /// The short tag the rack and the track header show: SMP, SYN (a Karvus device) or VST.
    pub fn tag(&self) -> &'static str {
        match &self.kind {
            InstKind::Sampler(_) => "SMP",
            InstKind::Plugin(p) if p.builtin.is_some() => "SYN",
            _ => "VST",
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
    /// Copies of its sound sent to group tracks (buses), besides its own output.
    pub sends: Vec<TrackSend>,
    /// Ways of playing its instruments switch between (`Note::art`, 1 = the first).
    pub arts: Vec<super::pattern::Articulation>,
    pub trigger: super::trigger::TriggerMode,
    /// Armed for recording: the next recording puts the audio input on this track.
    pub armed: bool,
    /// Flip the polarity of the track's output.
    pub invert: bool,
    /// Notes about the track (the inspector's comment box).
    pub comment: String,
    /// Frozen: the engine plays this audio in place of the instruments, clips and inserts.
    pub frozen: Option<Frozen>,
    /// No sound, only its video (after a bounce to an audio track).
    pub video_only: bool,
    /// Session clip slots, one per scene row (None: empty).
    pub slots: Vec<Option<super::session::SlotClip>>,
}

/// A frozen track's sound (after its inserts, before the fader) from the song start, and
/// the `Project::freeze_key` it was rendered from.
#[derive(Clone)]
pub struct Frozen {
    pub audio: Arc<AudioBuf>,
    pub key: u64,
}

impl Track {
    /// Frozen, but what it was rendered from has changed since.
    pub fn freeze_stale(&self, p: &Project, sample_rate: u32) -> bool {
        self.frozen.as_ref().is_some_and(|f| f.key != p.freeze_key(self.id, sample_rate))
    }
}

/// A send: part of a track's sound into a group track (a bus), like an aux send.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackSend {
    pub id: u64,
    /// The group track it goes to.
    pub to: u64,
    /// Linear gain.
    pub amount: f32,
    /// Taken before the track's fader and pan (after its effects).
    pub pre: bool,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct Project {
    /// MIDI controllers mapped to knobs (MIDI learn).
    pub midi_map: Vec<MidiMap>,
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
    /// What the rows sound at.
    pub retune: Arc<super::retune::Retune>,
    /// Behind the notes of the piano roll.
    pub behind: super::behind::Behind,
    /// Tempo and time signature changes after the start (`bpm` / `beats_per_bar` hold there).
    pub tempo_map: super::tempo::TempoMap,
    /// The project bin: media and samples gathered for the project, in folders.
    pub bin: Vec<BinItem>,
    /// Its samples by category: what plays one changes with it.
    pub samples: Vec<super::samples::Sample>,
    /// Sounds whose files an import didn't find. Opening the saved project asks for them.
    pub lost: Vec<Lost>,
    /// Named places on the timeline.
    pub markers: Vec<Marker>,
    /// The Session page: scene rows, launch quantum, follow on / off (slots are on the tracks).
    pub session: super::session::Session,
}

/// A file in the project bin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BinItem {
    #[serde(skip)]
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    /// Folder in the bin ("" = top).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
}

/// A marker on the timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    #[serde(skip)]
    pub id: u64,
    pub beat: f64,
    pub name: String,
}

/// The song's key and scale: the piano roll shades the scale's rows and can keep notes on
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyScale {
    pub scale: crate::dsp::notes::Scale,
    /// The root's step in the octave (0 = C).
    pub root: u8,
    /// New and moved notes land on the scale.
    pub snap: bool,
    /// Equal steps in an octave: the rows of the piano roll.
    #[serde(skip_serializing_if = "is_twelve")]
    pub edo: u8,
    /// A scale by its steps, instead of `scale`.
    #[serde(skip_serializing_if = "StepSet::is_empty")]
    pub own: StepSet,
    /// A keyboard plays one step per key (else the steps nearest its twelve).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub step_keys: bool,
}

fn is_twelve(x: &u8) -> bool {
    *x == 12
}

impl Default for KeyScale {
    fn default() -> Self {
        Self { scale: crate::dsp::notes::Scale::Chromatic, root: 0, snap: false, edo: 12, own: StepSet(0), step_keys: false }
    }
}

/// Keys here are rows: steps of the tuning, the MIDI keys in 12.
impl KeyScale {
    pub fn active(&self) -> bool {
        !self.own.is_empty() || self.scale != crate::dsp::notes::Scale::Chromatic
    }
    /// What a file held, made valid.
    pub fn clean(mut self) -> Self {
        if !tuning::EDO_RANGE.contains(&self.edo) {
            self.edo = 12;
        }
        self.root %= self.edo;
        if !self.own.is_empty() && (!self.own.has(0) || self.own.iter().any(|s| s >= self.edo as i32)) {
            self.own = StepSet(0);
        }
        self
    }
    /// Another tuning: the root goes to the nearest step, a scale with a name comes along (another
    /// own one is dropped).
    pub fn set_edo(&mut self, edo: u8) {
        let edo = edo.clamp(*tuning::EDO_RANGE.start(), *tuning::EDO_RANGE.end());
        if edo != self.edo {
            self.root = ((self.root as f64 * edo as f64 / self.edo as f64).round() as u8) % edo;
            let known = (!self.own.is_empty()).then(|| super::scales::of(self.edo, self.own).next()).flatten();
            self.own = known.map_or(StepSet(0), |n| n.set(edo));
            self.edo = edo;
        }
    }
    /// The scale by its steps, as a usual one where it is.
    pub fn set_steps(&mut self, set: StepSet) {
        (self.scale, self.own) = match super::scales::usual(self.edo, set) {
            Some(s) => (s, StepSet(0)),
            None => (self.scale, set),
        };
    }
    /// The same notes from the scale's next (or an earlier) one: another mode of it.
    pub fn rotate(&mut self, by: i32) {
        let mut s = self.steps().steps(self.edo);
        let n = s.len() as i32;
        s.rotate_left(by.rem_euclid(n.max(1)) as usize);
        if let Some(set) = StepSet::from_steps(&s, self.edo) {
            self.set_steps(set);
        }
    }
    pub fn label(&self) -> &'static str {
        if self.own.is_empty() { self.scale.label() } else { super::scales::of(self.edo, self.own).next().map_or("Own scale", |n| n.name()) }
    }
    /// The steps of the scale, from its root.
    pub fn steps(&self) -> StepSet {
        if self.own.is_empty() { tuning::scale_steps(self.scale, self.edo) } else { self.own }
    }
    fn on(&self, steps: StepSet, row: i32) -> bool {
        steps.has((row - self.root as i32).rem_euclid(self.edo as i32))
    }
    /// The nearest row on the scale (the lower one on a tie).
    pub fn nearest(&self, row: i32) -> i32 {
        let s = self.steps();
        (0..self.edo as i32).flat_map(|d| [row - d, row + d]).find(|k| self.on(s, *k)).unwrap_or(row).clamp(0, tuning::max_row(self.edo))
    }
    /// The next row on the scale up (`dir` > 0) or down.
    pub fn step(&self, row: i32, dir: i32) -> i32 {
        let by = if dir < 0 { -1 } else { 1 };
        let s = self.steps();
        (1..=self.edo as i32).map(|d| row + by * d).find(|k| self.on(s, *k)).unwrap_or(row + by).clamp(0, tuning::max_row(self.edo))
    }
    /// Snap `row` if snapping is on.
    pub fn snap_key(&self, row: i32) -> i32 {
        if self.snap && self.active() { self.nearest(row) } else { row }
    }
    /// The row a note is on, or between.
    pub fn row_of(&self, n: &Note) -> f64 {
        tuning::pitch_row(n.pitch(), self.edo)
    }
    pub fn set_row(&self, n: &mut Note, row: f64) {
        n.set_pitch(row * 12.0 / self.edo as f64);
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
            retune: Default::default(),
            behind: Default::default(),
            tempo_map: Default::default(),
            bin: Vec::new(),
            samples: Vec::new(),
            lost: Vec::new(),
            markers: Vec::new(),
            session: Default::default(),
            midi_map: Vec::new(),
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
            video: crate::settings::get().new_track.video(),
            parent: None,
            folded: false,
            show_auto: false,
            sends: Vec::new(),
            arts: Vec::new(),
            trigger: Default::default(),
            armed: false,
            invert: false,
            comment: String::new(),
            frozen: None,
            video_only: false,
            slots: Vec::new(),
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

    /// Every track's id and name.
    pub fn names(&self) -> crate::video::formula::Names {
        crate::video::formula::Names { tracks: self.tracks.iter().map(|t| (t.id, t.name.clone())).collect(), clips: self.video.film.clip_names() }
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

    /// A clip by id: in the arrangement, else in a session slot.
    pub fn clip(&self, clip: u64) -> Option<(&Track, &Clip)> {
        self.tracks
            .iter()
            .find_map(|t| t.clips.iter().find(|c| c.id == clip).map(|c| (t, c)))
            .or_else(|| self.tracks.iter().find_map(|t| t.slots.iter().flatten().find(|s| s.clip.id == clip).map(|s| (t, &s.clip))))
    }

    /// A clip by id to change: in the arrangement or a session slot.
    pub fn clip_mut(&mut self, clip: u64) -> Option<&mut Clip> {
        let in_arrangement = self.tracks.iter().any(|t| t.clips.iter().any(|c| c.id == clip));
        if in_arrangement {
            return self.tracks.iter_mut().find_map(|t| t.clips.iter_mut().find(|c| c.id == clip));
        }
        self.tracks.iter_mut().find_map(|t| t.slots.iter_mut().flatten().find(|s| s.clip.id == clip).map(|s| &mut s.clip))
    }

    /// Tracks that have a picture to show: id and name.
    pub fn picture_tracks(&self) -> Vec<(u64, String)> {
        let sub = |s: &InstSlot| s.sampler().is_some_and(|s| s.subs.iter().any(|u| u.video.is_some()));
        let has = |t: &&Track| t.instruments.iter().any(|s| s.video.is_some() || sub(s)) || t.clips.iter().any(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some()));
        self.tracks.iter().filter(has).map(|t| (t.id, t.name.clone())).collect()
    }

    /// End of the last clip, in beats.
    pub fn song_end(&self) -> f64 {
        self.tracks.iter().flat_map(|t| t.clips.iter()).map(|c| c.end()).fold(self.video.film.end(), f64::max)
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
            Target::Version(tr) => self.track(tr).map(|_| 0.0),
            Target::SlotVolume(tr, s) => slot(tr, s).map(|x| vol_to_norm(x.volume)),
            Target::SlotPan(tr, s) => slot(tr, s).map(|x| pan_to_norm(x.pan)),
            Target::Param { .. } => None,
            Target::VideoFx { track, fx, param } => {
                let f = self.track(track)?.video.fx.iter().find(|f| f.id == fx)?;
                let d = f.kind.params().get(param as usize)?;
                Some(crate::plugins::builtin::to_norm(d, f.p(param as usize)) as f32)
            }
            Target::Sampler { track, slot: s, param } => {
                let p = SParam::of(param)?;
                Some(p.to_norm(p.base(&slot(track, s)?.sampler()?.settings)))
            }
        }
    }

    /// A plugin slot by its id: an instrument, insert or clip effect of `track`, or a master
    /// effect (`track` None).
    pub fn plugin_slot(&self, track: Option<u64>, id: u64) -> Option<&PluginSlot> {
        match track {
            None => self.master_fx.iter().find(|s| s.id == id),
            Some(t) => {
                let t = self.track(t)?;
                t.instruments
                    .iter()
                    .find(|s| s.id == id)
                    .and_then(|s| if let InstKind::Plugin(p) = &s.kind { Some(p) } else { None })
                    .or_else(|| t.fx.iter().find(|s| s.id == id))
                    .or_else(|| t.clips.iter().flat_map(|c| c.fx.iter()).find(|s| s.id == id))
            }
        }
    }

    /// The current 0..1 value of a target (plugin parameters too: with a short lock, or
    /// from a built-in's shared values).
    pub fn target_value(&self, t: super::automation::Target) -> Option<f32> {
        use super::automation::Target;
        match t {
            Target::Param { track, plugin, index } => {
                let s = self.plugin_slot(track, plugin)?;
                match &s.builtin {
                    Some(b) => Some(b.norm(index as usize) as f32),
                    None => s.plugin.lock().param_info(index as usize).map(|p| p.value as f32),
                }
            }
            _ => self.target_base(t),
        }
    }

    /// Set a target's own value (0..1), as a hand edit would. False if it's gone.
    pub fn set_target_base(&mut self, t: super::automation::Target, v: f32) -> bool {
        use super::automation::*;
        let v = v.clamp(0.0, 1.0);
        match t {
            Target::MasterVolume => self.master_volume = norm_to_vol(v),
            Target::TrackVolume(tr) => match self.track_mut(tr) {
                Some(t) => t.volume = norm_to_vol(v),
                None => return false,
            },
            Target::TrackPan(tr) => match self.track_mut(tr) {
                Some(t) => t.pan = norm_to_pan(v),
                None => return false,
            },
            Target::Version(_) => return false,
            Target::SlotVolume(tr, s) | Target::SlotPan(tr, s) => {
                let Some(x) = self.track_mut(tr).and_then(|t| t.instruments.iter_mut().find(|x| x.id == s)) else { return false };
                if matches!(t, Target::SlotVolume(..)) {
                    x.volume = norm_to_vol(v);
                } else {
                    x.pan = norm_to_pan(v);
                }
            }
            Target::Param { track, plugin, index } => {
                let Some(s) = self.plugin_slot(track, plugin) else { return false };
                match &s.builtin {
                    Some(b) => b.set_norm(index as usize, v as f64),
                    None => s.plugin.lock().set_param(index as usize, v as f64),
                }
            }
            Target::VideoFx { track, fx, param } => {
                let Some(f) = self.track_mut(track).and_then(|t| t.video.fx.iter_mut().find(|f| f.id == fx)) else { return false };
                let Some(d) = f.kind.params().get(param as usize).cloned() else { return false };
                let defaults = f.kind.defaults();
                if f.params.len() <= param as usize {
                    f.params.extend_from_slice(&defaults[f.params.len().min(defaults.len())..]);
                }
                if let Some(x) = f.params.get_mut(param as usize) {
                    *x = crate::plugins::builtin::from_norm(&d, v as f64) as f32;
                }
            }
            Target::Sampler { track, slot, param } => {
                let Some(p) = SParam::of(param) else { return false };
                let Some(x) = self.track_mut(track).and_then(|t| t.instruments.iter_mut().find(|x| x.id == slot)).and_then(|x| x.sampler_mut()) else { return false };
                p.set_base(&mut x.settings, p.from_norm(v));
            }
        }
        true
    }

    /// A hash of what a freeze of track `id` renders from: its clips, instruments and
    /// inserts (plugins by identity), the tempo and the sample rate. Not its fader, pan or
    /// sends, which stay live.
    /// The retuning, unless there is none.
    pub fn tuned(&self) -> Tuned {
        (!self.retune.is_plain()).then(|| (self.retune.clone(), self.key_scale))
    }
    /// The pitch of each key as synths on MTS-ESP are told it.
    pub fn mts_keys(&self) -> [f64; 128] {
        self.retune.keys(&self.live_tuning())
    }
    pub fn live_tuning(&self) -> super::tuning::LiveTuning {
        super::tuning::LiveTuning { scale: self.key_scale, retune: self.retune.clone() }
    }

    pub fn freeze_key(&self, id: u64, sample_rate: u32) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let json = |h: &mut std::collections::hash_map::DefaultHasher, v: &dyn erased::Json| v.json().hash(h);
        sample_rate.hash(&mut h);
        self.bpm.to_bits().hash(&mut h);
        self.beats_per_bar.hash(&mut h);
        json(&mut h, &self.tempo_map);
        let Some(t) = self.track(id) else { return h.finish() };
        let plug = |h: &mut std::collections::hash_map::DefaultHasher, s: &PluginSlot| {
            (Arc::as_ptr(&s.plugin) as *const () as usize, s.enabled, s.mix.to_bits(), s.sidechain).hash(h);
        };
        for c in &t.clips {
            (c.start.to_bits(), c.len.to_bits(), c.muted, c.offset.to_bits()).hash(&mut h);
            match &c.data {
                ClipData::Midi(n) => json(&mut h, n),
                ClipData::Audio(a) => {
                    (Arc::as_ptr(a.original()) as usize, a.plain().0, a.gain.to_bits()).hash(&mut h);
                    if !a.shift.want.is_plain() {
                        json(&mut h, &a.shift.want);
                    }
                    json(&mut h, &a.fade_in);
                    json(&mut h, &a.fade_out);
                    json(&mut h, &a.moves);
                }
            }
            c.fx.iter().for_each(|s| plug(&mut h, s));
            if let Some(x) = c.extra.as_ref().filter(|x| !x.cc.is_empty()) {
                json(&mut h, &x.cc);
            }
            if let Some(s) = c.playing_save() {
                json(&mut h, &s.notes);
                json(&mut h, &s.cc);
            }
        }
        if let Some(x) = self.tuned() {
            json(&mut h, &x);
        }
        if let Some(v) = self.versions().get(&id) {
            for c in t.clips.iter().filter(|c| c.is_midi()) {
                json(&mut h, &super::trigger::versioned(c, Some(v)).played_notes());
            }
        }
        if !t.arts.is_empty() {
            t.arts.hash(&mut h);
        }
        for sl in &t.instruments {
            (sl.id, sl.enabled, sl.volume.to_bits(), sl.pan.to_bits(), sl.transpose, sl.key_lo, sl.key_hi, sl.bend_range).hash(&mut h);
            if sl.copies > 1 {
                ("copies", sl.copies).hash(&mut h);
            }
            if sl.mpe {
                "mpe".hash(&mut h);
            }
            if sl.mts {
                "mts".hash(&mut h);
            }
            if sl.feeds {
                "feeds".hash(&mut h);
            }
            match &sl.kind {
                InstKind::Sampler(x) => {
                    for u in 0..=x.subs.len() {
                        if let Some(u) = x.unit(u) {
                            u.sample.as_ref().map(|b| Arc::as_ptr(b) as usize).hash(&mut h);
                            json(&mut h, &u.settings);
                        }
                    }
                }
                InstKind::Plugin(p) => plug(&mut h, p),
            }
        }
        t.fx.iter().for_each(|s| plug(&mut h, s));
        h.finish()
    }

    /// A snapshot with only `track` soloed and unmuted (other tracks keep their mutes).
    pub fn snapshot_soloed(&self, track: u64) -> Snap {
        let mut p = self.clone();
        for t in p.tracks.iter_mut() {
            t.solo = t.id == track;
            if t.id == track {
                t.mute = false;
            }
        }
        p.snapshot()
    }

    pub fn snapshot(&self) -> Snap {
        let any_solo = self.tracks.iter().any(|t| t.solo);
        let tempo = Arc::new(self.tempo());
        // solo reaches the tracks inside a soloed group, and the groups a soloed track plays
        // through
        let sends_to = |from: u64, to: u64| self.track(from).is_some_and(|t| t.sends.iter().any(|x| x.enabled && self.contains(x.to, to)));
        let soloed = |id: u64| self.tracks.iter().any(|o| o.solo && (self.contains(o.id, id) || self.contains(id, o.id) || sends_to(o.id, id)));
        let (tuned, versions) = (self.tuned(), self.versions());
        // how far each key of a synth on MTS-ESP sounds from where it usually does
        let s_mts = (crate::plugins::mts::on() && self.tracks.iter().any(|t| t.instruments.iter().any(|s| s.mts))).then(|| {
            let keys = self.mts_keys();
            Box::new(std::array::from_fn(|k| keys[k] - k as f64))
        });
        let mut s = Snap {
            session_only: false,
            auto: super::automation::AutoSnap::build(&self.automation, self.automation.out.0.clone(), |t| self.target_base(t), |_| true),
            beats_per_bar: self.beats_per_bar,
            tempo: tempo.clone(),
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
                    invert: t.invert,
                    arts: t.arts.clone(),
                    trig: t.trig_snap(&t.key_places(tuned.clone(), None)),
                    sends: t.sends.iter().filter(|x| x.enabled && x.to != t.id && self.track(x.to).is_some_and(|g| g.kind == TrackKind::Group) && !self.contains(t.id, x.to)).map(|x| (x.to, x.amount, x.pre)).collect(),
                    delay: 0,
                    audible: !t.mute && (!any_solo || soloed(t.id)),
                    parent: self.parent_of(t.id),
                    clips: t.clips.iter().filter(|c| !c.muted).map(|c| clip_snap(c, t, &tempo, &tuned, versions.get(&t.id))).collect(),
                    launch: Vec::new(),
                    insts: t
                        .instruments
                        .iter()
                        .filter(|s| s.enabled)
                        .filter_map(|s| {
                            let inst = match &s.kind {
                                InstKind::Sampler(x) => {
                                    let units: Vec<Option<Arc<SamplerRt>>> = std::iter::once(x.rt.clone()).chain(x.subs.iter().map(|u| u.s.rt.clone())).collect();
                                    if units.iter().all(|u| u.is_none()) {
                                        return None;
                                    }
                                    InstSnap::Sampler(units)
                                }
                                InstKind::Plugin(p) => InstSnap::Plugin(p.plugin.clone()),
                            };
                            let bend_range = match &s.kind {
                                InstKind::Plugin(p) if !crate::plugins::caps(&p.plugin).note_pitch => s.bend_range.max(1),
                                _ => 0,
                            };
                            let latency = match &s.kind {
                                InstKind::Plugin(p) => p.plugin.lock().latency(),
                                _ => 0,
                            };
                            Some(InstSlotSnap { id: s.id, inst, volume: s.volume, pan: s.pan, transpose: s.transpose, key_lo: s.key_lo, key_hi: s.key_hi, bend_range, mpe: s.mpe && s.copies < 2 && s.can_mpe(), mts: s.mts && s.can_mpe() && crate::plugins::mts::on(), feeds: s.feeds && s.can_mpe(), latency, delay: 0 })
                        })
                        .collect(),
                    fx: t.fx.iter().map(FxSnap::from).collect(),
                    frozen: t.frozen.as_ref().map(|f| f.audio.clone()),
                    silent: t.video_only,
                })
                .collect(),
            mts: s_mts,
            order: Vec::new(),
            latency: 0,
            tap: None,
        };
        s.order = track_order(&s.tracks);
        compensate(&mut s);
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
    /// Samples the plugin delays its sound by.
    pub latency: usize,
    /// It takes the track's notes (an effect graph's envelopes, Autotune).
    pub notes: bool,
    /// With a sidechain: that track's notes instead of its own.
    pub follows: bool,
}

impl From<&PluginSlot> for FxSnap {
    fn from(p: &PluginSlot) -> Self {
        // (a short lock on the UI thread: plugins report their latency for compensation)
        let latency = if p.enabled { p.plugin.lock().latency() } else { 0 };
        Self { id: p.id, plugin: p.plugin.clone(), enabled: p.enabled, mix: p.mix, sidechain: p.sidechain, latency, notes: p.builtin.as_ref().is_some_and(|s| crate::plugins::builtin::takes_notes(s.desc.id)), follows: p.builtin.as_ref().is_some_and(|s| crate::plugins::builtin::follows_notes(s.desc.id)) }
    }
}

/// Longest delay plugin delay compensation adds anywhere (samples).
pub const MAX_PDC: usize = 1 << 16;

/// Plugin delay compensation: plugins that look ahead (linear-phase EQs, limiters…) delay
/// their sound. Every rack slot is delayed to line up with the slowest slot of its track,
/// and every track to line up with the slowest of the tracks playing into the same group
/// (or the master), so everything stays in time. Sets the delays and `Snap::latency`, how
/// late the master is in all.
pub fn compensate(s: &mut Snap) {
    let n = s.tracks.len();
    // each track's own latency: its slowest instrument slot, then its effects in a row
    let own: Vec<usize> = s
        .tracks
        .iter_mut()
        .map(|t| {
            let inst = t.insts.iter().map(|i| i.latency).max().unwrap_or(0);
            for i in t.insts.iter_mut() {
                i.delay = (inst - i.latency).min(MAX_PDC - 1);
            }
            inst + t.fx.iter().filter(|f| f.enabled).map(|f| f.latency).sum::<usize>()
        })
        .collect();
    // when each track's sound comes out: a group waits for the tracks in it (and the sends
    // into it); `order` runs those first
    let mut arrive = vec![0usize; n];
    for &i in &s.order {
        let id = s.tracks[i].id;
        let feeds = (0..n).filter(|&j| j != i && (s.tracks[j].parent == Some(id) || s.tracks[j].sends.iter().any(|x| x.0 == id)));
        arrive[i] = feeds.map(|j| arrive[j]).max().unwrap_or(0) + own[i];
    }
    // line up the tracks that meet in the same place
    for i in 0..n {
        let dest = s.tracks[i].parent;
        let latest = (0..n).filter(|&j| s.tracks[j].parent == dest).map(|j| arrive[j]).max().unwrap_or(0);
        s.tracks[i].delay = (latest - arrive[i]).min(MAX_PDC - 1);
    }
    let master_in = (0..n).filter(|&j| s.tracks[j].parent.is_none()).map(|j| arrive[j]).max().unwrap_or(0);
    s.latency = master_in + s.master_fx.iter().filter(|f| f.enabled).map(|f| f.latency).sum::<usize>();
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
            let members = tracks.iter().enumerate().filter(|(_, c)| c.parent == Some(t.id) || c.sends.iter().any(|x| x.0 == t.id)).map(|(j, _)| j);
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
    Audio { buf: Arc<AudioBuf>, offset: usize, gain: f32, fade_in: Fade, fade_out: Fade, way: Option<super::clipmove::Path> },
    /// The notes, and the key each plays on (`tuning::playing_keys`).
    Midi(Arc<Vec<Note>>, Arc<Vec<u8>>),
}

/// Notes of a pattern seen through a clip window starting at pattern beat `offset`, `len` long.
pub fn window_notes(n: &[Note], offset: f64, len: f64) -> Vec<Note> {
    if offset == 0.0 {
        return n.iter().filter(|n| !n.mute && n.start < len - 1e-9).cloned().collect();
    }
    n.iter().filter(|n| !n.mute).map(|x| Note { start: x.start - offset, ..x.clone() }).filter(|n| n.start > -1e-9 && n.start < len - 1e-9).collect()
}

/// What decides the keys a track's notes play on.
#[derive(Clone, Debug)]
pub struct KeyPlaces {
    ranges: Vec<(u8, u8)>,
    tail: f64,
    tuned: Tuned,
    versions: Option<super::autoclip::Curve>,
}

/// The song's retuning, when it has one.
pub type Tuned = Option<(Arc<super::retune::Retune>, KeyScale)>;

impl Track {
    /// Plugins bend a key's fading notes too, so theirs keep a key for a while after they
    /// end; samplers don't.
    pub fn key_places(&self, tuned: Tuned, versions: Option<super::autoclip::Curve>) -> KeyPlaces {
        KeyPlaces {
            tuned,
            versions,
            ranges: self.instruments.iter().map(|s| (s.key_lo, s.key_hi)).collect(),
            tail: if self.instruments.iter().all(|s| s.sampler().is_some()) { 0.0 } else { 2.0 },
        }
    }
}

impl KeyPlaces {
    /// The notes of a clip as the engine gets them, and the key each plays on.
    pub fn notes_and_keys(&self, c: &Clip) -> (Vec<Note>, Vec<u8>) {
        let c = &*super::trigger::versioned(c, self.versions.as_ref());
        let n = match &c.data {
            ClipData::Midi(n) if c.offset == 0.0 && c.plays == 0 => n.iter().filter(|n| !n.mute).cloned().collect(),
            _ => c.played_notes(),
        };
        let n = match &self.tuned {
            Some((r, ks)) => r.notes(n, ks),
            None => n,
        };
        let keys = super::tuning::playing_keys(&n, &self.ranges, self.tail);
        (n, keys)
    }
}

/// What the engine needs of a clip.
pub fn clip_snap(c: &Clip, t: &Track, tempo: &super::tempo::Tempo, tuned: &Tuned, versions: Option<&super::autoclip::Curve>) -> ClipSnap {
    let c = &*super::trigger::versioned(c, versions);
    ClipSnap {
        start: c.start,
        len: c.len,
        fx: c.fx.iter().map(FxSnap::from).collect(),
        cc: match c.playing_save() {
            Some(s) => s.cc.clone(),
            None => c.extra.as_ref().map_or(Vec::new(), |x| x.cc.clone()),
        },
        offset: c.offset,
        data: match &c.data {
            ClipData::Audio(a) => ClipSnapData::Audio { buf: a.buf.clone(), offset: a.offset, gain: a.gain, fade_in: a.fade_in, fade_out: a.fade_out, way: a.way(c.start, c.end(), tempo) },
            ClipData::Midi(_) => {
                let (n, keys) = t.key_places(tuned.clone(), None).notes_and_keys(c);
                ClipSnapData::Midi(Arc::new(n), Arc::new(keys))
            }
        },
    }
}

pub struct ClipSnap {
    pub start: f64,
    pub len: f64,
    pub data: ClipSnapData,
    /// The clip's own effects (audio clips), run before the track's.
    pub fx: Vec<FxSnap>,
    /// The pattern's controller lanes, and the pattern beat the clip starts at.
    pub cc: Vec<super::pattern::CcLane>,
    pub offset: f64,
}

/// Seconds a clip's effects keep running after the clip ends (reverb and delay tails).
pub const CLIP_FX_TAIL_SECS: f64 = 2.0;

pub enum InstSnap {
    /// The main sampler, then its sub-samplers (None: no sample).
    Sampler(Vec<Option<Arc<SamplerRt>>>),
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
    /// Bends are sent as pitch bend over this many semitones (0: note by note).
    pub bend_range: u8,
    pub mpe: bool,
    pub mts: bool,
    pub feeds: bool,
    pub latency: usize,
    /// Delay compensation: samples to delay this slot to line up with the track's slowest.
    pub delay: usize,
}

pub struct TrackSnap {
    pub id: u64,
    /// The group track this one's output goes to (None: the master).
    pub parent: Option<u64>,
    pub volume: f32,
    pub pan: f32,
    pub invert: bool,
    /// (group track, gain, before the fader)
    pub sends: Vec<(u64, f32, bool)>,
    pub arts: Vec<super::pattern::Articulation>,
    pub trig: Option<Arc<super::trigger::TrigSnap>>,
    /// Delay compensation: samples to delay the output to line up with its neighbours.
    pub delay: usize,
    pub audible: bool,
    pub clips: Vec<ClipSnap>,
    /// Session clips launched on this track (playing, then queued): while one plays, the
    /// arrangement's clips are silent.
    pub launch: Vec<super::session::LaunchSnap>,
    pub insts: Vec<InstSlotSnap>,
    pub fx: Vec<FxSnap>,
    /// Frozen audio played in place of the instruments, clips and inserts.
    pub frozen: Option<Arc<AudioBuf>>,
    /// Video only: not processed at all, no output (not even as a sidechain key).
    pub silent: bool,
}

impl Snap {
    /// All plugins forget what they heard (`Plugin::clear`).
    pub fn clear_plugins(&self) {
        let fx = self.tracks.iter().flat_map(|t| t.fx.iter().chain(t.clips.iter().flat_map(|c| &c.fx))).chain(&self.master_fx).map(|f| &f.plugin);
        let insts = self.tracks.iter().flat_map(|t| &t.insts).filter_map(|i| match &i.inst {
            InstSnap::Plugin(p) => Some(p),
            InstSnap::Sampler(_) => None,
        });
        for p in fx.chain(insts) {
            p.lock().clear();
        }
    }
}

pub struct Snap {
    /// The Session is in charge: every track's arrangement is silent, only launched clips play.
    pub session_only: bool,
    pub auto: super::automation::AutoSnap,
    pub beats_per_bar: u32,
    pub tempo: Arc<super::tempo::Tempo>,
    pub loop_range: Option<(f64, f64)>,
    pub metronome: bool,
    pub master_volume: f32,
    pub master_fx: Vec<FxSnap>,
    pub tracks: Vec<TrackSnap>,
    /// For slots with `mts`: how far the tuning they were told puts each key.
    pub mts: Option<Box<[f64; 128]>>,
    /// Indices into `tracks`, in the order to run them (`track_order`).
    pub order: Vec<usize>,
    /// How late the master output is, after delay compensation (samples).
    pub latency: usize,
    /// Render only this track's signal at a point (stems, freeze, bounce) instead of the master.
    pub tap: Option<(u64, TapPoint)>,
}

/// A MIDI controller mapped to a knob. `cc` 255 is pitch bend (`midi_in::BEND_CC`).
#[derive(Clone, Debug, PartialEq)]
pub struct MidiMap {
    pub ch: u8,
    pub cc: u8,
    pub target: super::automation::Target,
    /// Soft takeover (not saved): the controller has reached the knob's value and moves it.
    pub picked: bool,
    /// The value it last set (a different value means the knob was moved another way).
    pub last: Option<f32>,
    /// The controller's previous value (to see it cross the knob's).
    pub prev_in: Option<f32>,
}

/// Where a tap takes a track's signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapPoint {
    /// After the instruments, clips and inserts, before the fader.
    PreFader,
    /// After the fader, pan and polarity, before its group.
    PostFader,
}

impl Default for Snap {
    fn default() -> Self {
        Self { session_only: false, auto: Default::default(), beats_per_bar: 4, tempo: Default::default(), loop_range: None, metronome: false, master_volume: 0.8, master_fx: Vec::new(), tracks: Vec::new(), mts: None, order: Vec::new(), latency: 0, tap: None }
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
        let notes = vec![note.clone(), n(2.0, 1.0, 72, true), n(4.0, 2.0, 55, true), n(9.0, 1.0, 40, true)];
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

/// Serialisable values hashed through their JSON (`freeze_key`).
mod erased {
    pub trait Json {
        fn json(&self) -> String;
    }
    impl<T: serde::Serialize> Json for T {
        fn json(&self) -> String {
            serde_json::to_string(self).unwrap_or_default()
        }
    }
}
