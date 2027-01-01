//! Project files: `name.karvus` (JSON) + `name_files/` holding audio (WAV) and plugin
//! state chunks. Plugins also store their parameter values as a fallback.

use crate::video::film::SOUND_POS;
use super::project::*;
use super::relink::{Found, Missing, Named};
use super::sampler::SamplerSettings;
use super::DawState;
use crate::audio::{load_file, save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::plugins::{Format, PluginRef};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod pack;
pub mod shared;

#[derive(Serialize, Deserialize)]
struct PluginFile {
    /// Its id (only in a shared song: files name things by their place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    /// Its settings (only in a shared song).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dev: Option<shared::Dev>,
    format: String,
    path: PathBuf,
    sub_id: Option<String>,
    name: String,
    enabled: bool,
    mix: f32,
    state_file: Option<String>,
    params: Vec<f64>,
    /// Sidechain source: a track index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidechain: Option<usize>,
}

#[derive(Serialize, Deserialize)]
enum InstrumentFile {
    None,
    Sampler {
        sample: Option<String>,
        name: String,
        settings: SamplerSettings,
        /// Read only: the video was briefly stored with the sampler; it's on the slot now.
        #[serde(default, skip_serializing)]
        video: Option<PathBuf>,
        /// Sub-samplers (notes pick them with `Note::sub`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        subs: Vec<SubFile>,
    },
    Plugin(PluginFile),
}

#[derive(Serialize, Deserialize)]
struct SubFile {
    sample: Option<String>,
    name: String,
    settings: SamplerSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    video: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct SlotFile {
    /// Its id (only in a shared song: files name things by their place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    inst: InstrumentFile,
    enabled: bool,
    volume: f32,
    pan: f32,
    transpose: i32,
    key_lo: u8,
    key_hi: u8,
    #[serde(default = "default_bend_range")]
    bend_range: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    mpe: bool,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    copies: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    mts: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    feeds: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    video: Option<PathBuf>,
}

fn one() -> u8 {
    1
}
fn is_one(n: &u8) -> bool {
    *n == 1
}

fn default_bend_range() -> u8 {
    2
}

#[derive(Serialize, Deserialize)]
enum ClipKind {
    Audio {
        file: String,
        offset: usize,
        /// The offset in seconds (only in a shared song: sample rates differ).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secs: Option<f64>,
        gain: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        video: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "is_video_start")]
        video_at: super::project::VideoAt,
        #[serde(default, skip_serializing_if = "is_no_fade")]
        fade_in: super::project::Fade,
        #[serde(default, skip_serializing_if = "is_no_fade")]
        fade_out: super::project::Fade,
        #[serde(default, skip_serializing_if = "is_still")]
        moves: super::clipmove::ClipMoves,
        #[serde(default, skip_serializing_if = "is_unshifted")]
        shift: super::clipshift::Shift,
    },
    Midi { notes: Vec<Note> },
}

fn is_video_start(v: &super::project::VideoAt) -> bool {
    *v == Default::default()
}

fn is_unshifted(s: &super::clipshift::Shift) -> bool {
    *s == Default::default()
}

fn is_still(m: &super::clipmove::ClipMoves) -> bool {
    *m == Default::default()
}

fn is_no_fade(f: &super::project::Fade) -> bool {
    *f == Default::default()
}

#[derive(Serialize, Deserialize)]
struct ClipFile {
    /// Its id (only in a shared song: files name things by their place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    /// Clips sharing a (non-zero) pattern number are copies of one pattern.
    #[serde(default)]
    pattern: u64,
    name: String,
    start: f64,
    len: f64,
    muted: bool,
    kind: ClipKind,
    /// Number key that places a copy of the clip (0: none).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    key: u8,
    /// The clip's own effects (audio clips).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fx: Vec<PluginFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    video_fx: Vec<crate::video::fx::VideoFx>,
    /// MIDI clips: the pattern beat the clip starts at (left-trimmed).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    offset: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extra: Option<super::pattern::Extras>,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    plays: u8,
    /// How its picture flips, if not as its track does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    flip: Option<crate::video::model::FlipMode>,
}

fn is_zero_f64(x: &f64) -> bool {
    *x == 0.0
}

fn is_zero_u8(x: &u8) -> bool {
    *x == 0
}

/// Automation positions of clip effects: clip `c`'s effect `i` is `CLIP_FX + c * 1000 + i`
/// (instrument slots are their index, track effects 1000 + i).
const CLIP_FX: usize = 1_000_000;

#[derive(Serialize, Deserialize)]
struct TrackFile {
    /// Its id (only in a shared song: files name things by their place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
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
    #[serde(default)]
    video: crate::video::model::TrackVideo,
    /// The group track it plays into, by index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<usize>,
    /// View state (not part of the fingerprints).
    #[serde(default, skip_serializing_if = "is_false")]
    folded: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    show_auto: bool,
    /// Sends to group tracks (by index).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sends: Vec<SendFile>,
    #[serde(default, skip_serializing_if = "is_false")]
    invert: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arts: Vec<super::pattern::Articulation>,
    #[serde(default, skip_serializing_if = "is_default")]
    trigger: super::trigger::TriggerMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    comment: String,
    /// Frozen audio (a WAV in the files folder); `stale` if it was out of date when saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frozen: Option<FrozenFile>,
    #[serde(default, skip_serializing_if = "is_false")]
    video_only: bool,
    /// Session clip slots by scene row (null: empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    slots: Vec<Option<SlotClipFile>>,
}

#[derive(Serialize, Deserialize)]
struct SlotClipFile {
    clip: ClipFile,
    #[serde(default)]
    settings: super::session::SlotSettings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    auto: Vec<super::autoclip::SlotAuto>,
}

fn clip_file(w: &mut Writer, c: &Clip) -> Result<ClipFile> {
    let kind = match &c.data {
        ClipData::Audio(a) => {
            // the sound it was made from: the shifted one is made again
            let (offset, video_at) = a.plain();
            let share = w.share.is_some();
            ClipKind::Audio {
                file: w.audio(a.original(), &c.name)?,
                offset: if share { 0 } else { offset },
                secs: share.then(|| offset as f64 / a.original().sample_rate.max(1) as f64),
                gain: a.gain,
                video: a.video.clone(),
                video_at,
                fade_in: a.fade_in,
                fade_out: a.fade_out,
                moves: a.moves.clone(),
                shift: a.shift.want,
            }
        }
        // (a shared song has each pattern's notes once)
        ClipData::Midi(n) => ClipKind::Midi { notes: if w.share.is_some() { Vec::new() } else { n.clone() } },
    };
    let fx = c.fx.iter().map(|s| w.plugin(s)).collect::<Result<Vec<_>>>()?;
    Ok(ClipFile { id: w.id(c.id), pattern: c.pattern, name: c.name.clone(), start: c.start, len: c.len, muted: c.muted, kind, key: c.key, fx, video_fx: c.video_fx.clone(), offset: c.offset, extra: if w.share.is_some() { None } else { c.extra.as_deref().cloned() }, plays: c.plays, flip: c.flip })
}

/// Everything loading a clip needs besides the clip.
struct ClipLoad<'a> {
    own: &'a Own<'a>,
    sr: u32,
    plugin: &'a dyn Fn(&mut DawState, &PluginFile, &mut Vec<String>) -> Option<PluginSlot>,
    audio: &'a mut HashMap<String, Arc<AudioBuf>>,
    patterns: &'a mut HashMap<u64, u64>,
    warnings: &'a mut Vec<String>,
}

/// A clip from its file (None: its audio is missing), with the ids of its effects as saved.
fn load_clip(d: &mut DawState, cf: &ClipFile, l: &mut ClipLoad) -> (Option<Clip>, Vec<Option<u64>>) {
    let cfx: Vec<Option<PluginSlot>> = cf.fx.iter().map(|pf| (l.plugin)(d, pf, l.warnings)).collect();
    let ids = cfx.iter().map(|s| s.as_ref().map(|s| s.id)).collect::<Vec<_>>();
    let cfx: Vec<PluginSlot> = cfx.into_iter().flatten().collect();
    let data = match &cf.kind {
        // (keys go up to 127: tables are looked up by them)
        ClipKind::Midi { notes } => ClipData::Midi(notes.iter().map(|n| Note { key: n.key.min(127), ..n.clone() }).collect()),
        ClipKind::Audio { file, .. } => {
            let buf = match l.audio.get(file) {
                Some(b) => b.clone(),
                None => match l.own.file(file).and_then(|f| DawState::load_audio(&f, l.sr).map_err(|e| anyhow!("{e}"))) {
                    Ok((b, _)) => {
                        l.audio.insert(file.clone(), b.clone());
                        b
                    }
                    Err(e) => {
                        l.warnings.push(format!("audio {file}: {e}"));
                        return (None, ids);
                    }
                },
            };
            audio_data(&cf.kind, buf)
        }
    };
    let id = d.project.new_id();
    // patterns get fresh ids; MIDI clips of older projects become their own pattern
    let pattern = match (&data, cf.pattern) {
        (ClipData::Audio(_), _) => 0,
        (_, 0) => d.project.new_id(),
        (_, p) => *l.patterns.entry(p).or_insert_with(|| d.project.new_id()),
    };
    (Some(clip_of(cf, id, pattern, data, cfx)), ids)
}

/// The sound of an audio clip, with its settings as saved.
/// A volume out of a file or from someone else: one that can be played (up to +36 dB).
fn level(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-64.0, 64.0) } else { 1.0 }
}

/// The same for the share of an effect.
fn share_of(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 }
}

fn audio_data(k: &ClipKind, buf: Arc<AudioBuf>) -> ClipData {
    match k {
        ClipKind::Audio { offset, secs, gain, video, video_at, fade_in, fade_out, moves, shift, .. } => {
            // (one far past any sound is silent: it must still add up)
            let offset = secs.map_or(*offset, |s| (s.max(0.0) * buf.sample_rate as f64).round() as usize).min(usize::MAX / 4);
            ClipData::Audio(AudioClip { buf, offset, gain: level(*gain), path: None, video: video.clone(), video_at: video_at.checked(), moves: moves.clone(), shift: shift.checked().into(), fade_in: *fade_in, fade_out: *fade_out })
        }
        ClipKind::Midi { .. } => ClipData::default(),
    }
}

fn clip_of(cf: &ClipFile, id: u64, pattern: u64, data: ClipData, fx: Vec<PluginSlot>) -> Clip {
    Clip { id, name: cf.name.clone(), start: cf.start, len: cf.len, data, muted: cf.muted, pattern, key: cf.key.min(9), fx, video_fx: cf.video_fx.clone(), offset: if cf.offset.is_finite() { cf.offset } else { 0.0 }, extra: cf.extra.clone().and_then(super::pattern::Extras::clean), plays: cf.plays.min(super::pattern::SAVES as u8), flip: cf.flip }
}

/// A rack slot's settings, but for its instrument and video.
fn fill_slot(sl: &mut InstSlot, sf: &SlotFile) {
    sl.enabled = sf.enabled;
    sl.volume = level(sf.volume);
    sl.pan = sf.pan;
    sl.transpose = sf.transpose;
    sl.key_lo = sf.key_lo;
    sl.key_hi = sf.key_hi;
    sl.bend_range = sf.bend_range.clamp(1, 48);
    sl.mpe = sf.mpe;
    sl.copies = sf.copies.clamp(1, crate::plugins::copies::MOST);
    sl.mts = sf.mts;
    sl.feeds = sf.feeds;
}

/// A track's own settings (what it holds and what it is connected to come after).
fn fill_track(t: &mut Track, tf: &TrackFile) {
    t.volume = level(tf.volume);
    t.pan = tf.pan;
    t.mute = tf.mute;
    t.solo = tf.solo;
    t.color = tf.color;
    t.video = tf.video.clone();
    t.video.fix_ids();
    t.invert = tf.invert;
    t.arts = tf.arts.iter().take(super::pattern::MAX_ARTS).cloned().collect();
    t.trigger = tf.trigger.clean();
    t.comment = tf.comment.clone();
    t.video_only = tf.video_only;
}

/// The song's own settings (not tracks, and nothing that names one).
fn fill_song(p: &mut Project, f: &ProjectFile) {
    p.key_scale = f.key_scale.clean();
    p.retune = Arc::new(f.retune.clone().clean());
    p.behind = f.behind.clone().clean();
    p.tempo_map = f.tempo_map.clone();
    p.tempo_map.normalise();
    p.markers = f.markers.iter().filter(|m| m.beat.is_finite()).cloned().collect();
    p.session = f.session.clone();
}

#[derive(Serialize, Deserialize)]
struct FrozenFile {
    file: String,
    #[serde(default, skip_serializing_if = "is_false")]
    stale: bool,
}

#[derive(Serialize, Deserialize)]
struct SendFile {
    /// Its id (only in a shared song: files name things by their place).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    to: usize,
    amount: f32,
    #[serde(default, skip_serializing_if = "is_false")]
    pre: bool,
    enabled: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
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
    /// Scenes refer to tracks by their index in `tracks`.
    #[serde(default)]
    video: crate::video::model::VideoSettings,
    /// Tracks by index; plugins by position: instrument slot i, FX i as 1000 + i, master
    /// FX i (track None).
    #[serde(default)]
    automation: super::automation::Automation,
    #[serde(default)]
    render: super::render::RenderSettings,
    #[serde(default)]
    key_scale: super::project::KeyScale,
    #[serde(default, skip_serializing_if = "super::retune::Retune::is_plain")]
    retune: super::retune::Retune,
    #[serde(default, skip_serializing_if = "super::behind::Behind::is_empty")]
    behind: super::behind::Behind,
    #[serde(default, skip_serializing_if = "super::tempo::TempoMap::is_empty")]
    tempo_map: super::tempo::TempoMap,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bin: Vec<super::project::BinItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    samples: Vec<SampleFile>,
    /// Sounds that weren't found yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lost: Vec<LostFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    markers: Vec<super::project::Marker>,
    /// MIDI learn: controllers mapped to knobs (targets stored like automation's).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    midi_map: Vec<MidiMapFile>,
    /// The Session page's scenes and settings.
    #[serde(default, skip_serializing_if = "is_default_session")]
    session: super::session::Session,
}

fn is_default<T: Default + PartialEq>(t: &T) -> bool {
    *t == T::default()
}

fn is_default_session(s: &super::session::Session) -> bool {
    *s == super::session::Session::default()
}

/// A sound that wasn't found (`project::Lost`).
#[derive(Serialize, Deserialize)]
struct LostFile {
    /// Where it was.
    path: PathBuf,
    /// Its silent stand-in in `NAME_files/`, which its clips play.
    file: String,
}

/// A sample of the project bin.
#[derive(Serialize, Deserialize)]
struct SampleFile {
    /// Only in a shared song.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    name: String,
    #[serde(default)]
    label: String,
    /// In `NAME_files/`, the one its clips and samplers play.
    file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    video: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<(u8, f32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<super::samples::Source>,
}

#[derive(Serialize, Deserialize)]
struct MidiMapFile {
    ch: u8,
    cc: u8,
    target: super::automation::Target,
}

/// A file inside `NAME_files/`, from a name in a project file. Project files are untrusted:
/// only a plain file name is accepted (no folders, `..`, absolute or network paths).
fn project_file(dir: &Path, name: &str) -> Result<PathBuf> {
    let p = Path::new(name);
    let mut c = p.components();
    match (c.next(), c.next()) {
        (Some(std::path::Component::Normal(n)), None) if !name.contains(['/', '\\', ':']) && n == p.as_os_str() => Ok(dir.join(n)),
        _ => Err(anyhow!("not a file of this project: {name}")),
    }
}

/// The project's own files, and what stands in for those that were missing.
struct Own<'a> {
    dir: &'a Path,
    found: &'a Found,
}

impl Own<'_> {
    fn file(&self, name: &str) -> Result<PathBuf> {
        match self.found.own.get(name) {
            Some(p) => Ok(p.clone()),
            None => project_file(self.dir, name),
        }
    }
}

/// A file named somewhere in a project.
enum Place<'a> {
    Path(&'a mut PathBuf),
    /// Audio in `NAME_files/`.
    Audio(&'a str),
    Plugin(&'a PluginFile),
}

/// Every file a project names, with what uses it. (Whatever new thing names a file goes in
/// here, or nobody is asked about it when it is missing.)
fn each_file(f: &mut ProjectFile, go: &mut dyn FnMut(Place, &str)) {
    use crate::video::film::FilmKind;
    use crate::video::fx::VideoFx;
    use crate::video::space::What;
    type Go<'a> = &'a mut dyn FnMut(Place, &str);
    fn path(p: &mut PathBuf, at: &str, go: Go) {
        if let Some(mut t) = crate::video::text::source_text(p) {
            if let Some(font) = &mut t.font {
                let old = font.clone();
                go(Place::Path(font), at);
                if *font != old {
                    *p = crate::video::text::text_source(&t);
                }
            }
        } else if !p.as_os_str().is_empty() && !crate::video::is_generated(p) {
            go(Place::Path(p), at);
        }
    }
    fn effects(fx: &mut [VideoFx], at: &str, go: Go) {
        for x in fx {
            let at = format!("{at}, {}", x.kind.name());
            x.file.iter_mut().chain(x.files.values_mut()).for_each(|p| path(p, &at, go));
        }
    }
    fn instrument(i: &mut InstrumentFile, track: &str, go: Go) {
        match i {
            InstrumentFile::None => {}
            InstrumentFile::Plugin(p) => go(Place::Plugin(p), &format!("{track}: {}", p.name)),
            InstrumentFile::Sampler { sample, name, video, subs, .. } => {
                let at = format!("{track}: {name}");
                sample.iter().for_each(|s| go(Place::Audio(s), &at));
                video.iter_mut().for_each(|p| path(p, &at, go));
                for u in subs {
                    let at = format!("{track}: {}", u.name);
                    u.sample.iter().for_each(|s| go(Place::Audio(s), &at));
                    u.video.iter_mut().for_each(|p| path(p, &at, go));
                }
            }
        }
    }
    for t in &mut f.tracks {
        let track = t.name.clone();
        t.video.legacy_source.iter_mut().for_each(|p| path(p, &track, go));
        effects(&mut t.video.fx, &track, go);
        t.instrument.iter_mut().for_each(|i| instrument(i, &track, go));
        for s in &mut t.instruments {
            instrument(&mut s.inst, &track, go);
            s.video.iter_mut().for_each(|p| path(p, &track, go));
        }
        t.fx.iter().for_each(|p| go(Place::Plugin(p), &format!("{track}: {}", p.name)));
        for c in t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip)) {
            let at = format!("{track}: {}", c.name);
            if let ClipKind::Audio { file, video, .. } = &mut c.kind {
                go(Place::Audio(file), &at);
                video.iter_mut().for_each(|p| path(p, &at, go));
            }
            c.fx.iter().for_each(|p| go(Place::Plugin(p), &format!("{at}, {}", p.name)));
            effects(&mut c.video_fx, &at, go);
        }
        t.frozen.iter().for_each(|z| go(Place::Audio(&z.file), &format!("{track}: frozen")));
    }
    f.master_fx.iter().for_each(|p| go(Place::Plugin(p), &format!("Master: {}", p.name)));
    for c in f.video.film.all_tracks_mut().flat_map(|t| t.clips.iter_mut()) {
        let at = format!("Video: {}", c.name);
        effects(&mut c.fx, &at, go);
        match &mut c.kind {
            FilmKind::Media(p) => path(p, &at, go),
            FilmKind::Space(s) => {
                for n in &mut s.nodes {
                    let at = format!("{at}, {}", n.name);
                    for w in std::iter::once(&mut n.what).chain(&mut n.skin).chain(n.sides.iter_mut().flat_map(|s| &mut s.skin)) {
                        match w {
                            What::Picture { path: p, .. } | What::Model { path: p } => path(p, &at, go),
                            What::Text(t) => t.font.iter_mut().for_each(|p| path(p, &at, go)),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    f.behind.picture.iter_mut().for_each(|p| path(&mut p.path, "Piano roll picture", go));
    f.bin.iter_mut().for_each(|b| path(&mut b.path, "Project bin", go));
    for l in &mut f.lost {
        let played = f.tracks.iter().filter(|t| t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip)).any(|c| matches!(&c.kind, ClipKind::Audio { file, .. } if *file == l.file)));
        let at: Vec<&str> = played.map(|t| t.name.as_str()).collect();
        path(&mut l.path, &at.join(", "), go);
    }
    for s in &mut f.samples {
        let at = format!("Project bin: {}", s.name);
        go(Place::Audio(&s.file), &at);
        s.video.iter_mut().chain(s.from.iter_mut().map(|x| &mut x.path)).for_each(|p| path(p, &at, go));
    }
}

/// The files the project at `path` names that aren't there. Nothing is loaded.
pub fn missing(path: &Path) -> Result<Vec<Missing>> {
    missing_with(path, &Found::default())
}

/// What is still missing with these files in place of others: plugin settings that were found
/// can name a SoundFont that is gone too.
pub fn missing_with(path: &Path, found: &Found) -> Result<Vec<Missing>> {
    let mut f = parse(path)?;
    let dir = files_dir(path);
    let own = Own { dir: &dir, found };
    let gone_path = |p: &Path| !crate::platform::is_project_file(found.paths.get(p).map_or(p, |x| x)) && here(&dir, p).is_none();
    let mut out: std::collections::BTreeMap<Named, Vec<String>> = Default::default();
    let mut gone = |n: Named, at: &str| {
        let v = out.entry(n).or_default();
        if !v.iter().any(|x| x == at) {
            v.push(at.into());
        }
    };
    // (names that lead out of the folder are refused by `project_file`, not missing)
    let lost = |name: &str| own.file(name).is_ok_and(|p| !crate::platform::is_project_file(&p));
    each_file(&mut f, &mut |p, at| match p {
        Place::Path(p) if gone_path(p) => gone(Named::Path(p.clone()), at),
        Place::Path(_) => {}
        Place::Audio(n) if lost(n) => gone(Named::Audio(n.into()), at),
        Place::Audio(_) => {}
        Place::Plugin(p) => {
            let Some(n) = &p.state_file else { return };
            if lost(n) {
                gone(Named::State(n.clone()), at);
            } else if let Some(c) = soundfont(p, &|n| own.file(n)) {
                if gone_path(&c.path) {
                    gone(Named::Path(c.path), at);
                }
            }
        }
    });
    Ok(super::relink::list(out))
}

/// The SoundFont a plugin in a project plays, if it is that device.
fn soundfont(p: &PluginFile, file: &dyn Fn(&str) -> Result<PathBuf>) -> Option<crate::plugins::builtin::sfplayer::Choice> {
    if !is_sfplayer(p) {
        return None;
    }
    soundfont_in(p, &std::fs::read(file(p.state_file.as_ref()?).ok()?).ok()?)
}

fn is_sfplayer(p: &PluginFile) -> bool {
    parse_format(&p.format) == Format::Builtin && p.sub_id.as_deref() == Some(crate::plugins::builtin::sfplayer::ID)
}

/// The same with the plugin's state at hand.
fn soundfont_in(p: &PluginFile, state: &[u8]) -> Option<crate::plugins::builtin::sfplayer::Choice> {
    use crate::plugins::builtin::{saved_data, sfplayer};
    is_sfplayer(p).then(|| sfplayer::Choice::of(&saved_data(state)?))?
}

/// A file the song has in its own folder (`dir`), which may have moved since: where it is now.
fn here(dir: &Path, p: &Path) -> Option<PathBuf> {
    crate::collab::kept::beside(p).map(|rest| dir.join(rest)).filter(|h| crate::platform::is_project_file(h))
}

/// Does the project use files it brought along (`NAME_files/shared`)?
pub fn names_own_media(path: &Path) -> bool {
    let (Ok(mut f), dir) = (parse(path), files_dir(path)) else { return true };
    let mut any = false;
    each_file(&mut f, &mut |p, _| {
        any |= match p {
            Place::Path(p) => crate::collab::kept::beside(p).is_some(),
            Place::Audio(_) => false,
            Place::Plugin(p) => soundfont(p, &|n| project_file(&dir, n)).is_some_and(|c| crate::collab::kept::beside(&c.path).is_some()),
        };
    });
    any
}

pub fn files_dir(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or("project".into());
    path.with_file_name(format!("{stem}_files"))
}

struct Writer {
    /// None: write nothing, just name things (for `fingerprint`).
    dir: Option<PathBuf>,
    /// Skip plugin states and parameters (no plugin locks): for the undo history.
    light: bool,
    /// Autosave: audio to write later (on a background thread) instead of now.
    defer: Option<Vec<(PathBuf, Arc<AudioBuf>)>>,
    /// An archive: plugin states are kept here instead of written.
    mem: Option<Vec<(String, Vec<u8>)>>,
    /// Buffers this build used, with their file names.
    used: HashMap<usize, (String, Arc<AudioBuf>)>,
    /// Plugin state files this build wrote.
    states: Vec<String>,
    /// Track ids to indices (sidechain sources are saved by index).
    tracks: HashMap<u64, usize>,
    written: HashMap<usize, String>,
    n: usize,
    /// For a shared song: what sounds and plugins are called there. Things get their ids.
    share: Option<shared::Names>,
}

impl Writer {
    fn new(dir: Option<PathBuf>, light: bool) -> Self {
        Self { dir, light, defer: None, mem: None, used: HashMap::new(), states: Vec::new(), tracks: HashMap::new(), written: HashMap::new(), n: 0, share: None }
    }

    fn id(&self, id: u64) -> Option<u64> {
        self.share.is_some().then_some(id)
    }

    fn audio(&mut self, buf: &Arc<AudioBuf>, hint: &str) -> Result<String> {
        let key = Arc::as_ptr(buf) as usize;
        if let Some(s) = &self.share {
            return s.sounds.get(&key).cloned().ok_or_else(|| anyhow!("a sound without a name"));
        }
        if let Some(n) = self.written.get(&key) {
            self.used.insert(key, (n.clone(), buf.clone()));
            return Ok(n.clone());
        }
        self.n += 1;
        let clean: String = hint.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).take(40).collect();
        let name = match &self.dir {
            Some(dir) => {
                let name = format!("{:03}_{clean}.wav", self.n);
                match &mut self.defer {
                    Some(v) => v.push((dir.join(&name), buf.clone())),
                    None => save_wav(&dir.join(&name), buf, WavFormat::Float32, &SampleMeta::default())?,
                }
                name
            }
            // the same buffer (edits replace the Arc) has the same name
            None => format!("{key:x}_{}", buf.len()),
        };
        self.written.insert(key, name.clone());
        self.used.insert(key, (name.clone(), buf.clone()));
        Ok(name)
    }

    fn plugin(&mut self, s: &PluginSlot) -> Result<PluginFile> {
        if let Some(n) = &self.share {
            return Ok(n.plugin(s, s.sidechain.and_then(|id| self.tracks.get(&id).copied())));
        }
        if self.light {
            let r = &s.r;
            return Ok(PluginFile { id: None, dev: None, format: r.format.label().to_string(), path: r.path.clone(), sub_id: r.sub_id.clone(), name: r.name.clone(), enabled: s.enabled, mix: s.mix, state_file: Some(format!("{:x}", Arc::as_ptr(&s.plugin) as *const () as usize)), params: Vec::new(), sidechain: s.sidechain.and_then(|id| self.tracks.get(&id).copied()) });
        }
        let mut p = s.plugin.lock();
        let state_file = match p.save_state() {
            Some(data) => {
                self.n += 1;
                match &self.dir {
                    Some(dir) => {
                        let name = format!("{:03}_plugin.bin", self.n);
                        match &mut self.mem {
                            Some(v) => v.push((name.clone(), data)),
                            None => std::fs::write(dir.join(&name), data)?,
                        }
                        self.states.push(name.clone());
                        Some(name)
                    }
                    None => Some(format!("{:x}", hash(&data))),
                }
            }
            None => None,
        };
        let n = p.param_count();
        let params = (0..n).filter_map(|i| p.param_info(i).map(|x| x.value)).collect();
        Ok(PluginFile {
            id: None,
            dev: None,
            format: s.r.format.label().to_string(),
            path: s.r.path.clone(),
            sub_id: s.r.sub_id.clone(),
            name: s.r.name.clone(),
            enabled: s.enabled,
            mix: s.mix,
            state_file,
            params,
            sidechain: s.sidechain.and_then(|id| self.tracks.get(&id).copied()),
        })
    }
}

fn hash(b: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

/// Are all sounds of a session here?
fn all_here(d: &DawState) -> Result<()> {
    if let Some(n) = d.collab.as_ref().map(|c| c.waiting(d)).filter(|n| *n > 0) {
        // (they would be saved as silence)
        anyhow::bail!("{n} sound{} of the session {} still on the way: save again in a moment", if n == 1 { "" } else { "s" }, if n == 1 { "is" } else { "are" });
    }
    Ok(())
}

pub fn save(d: &DawState, path: &Path) -> Result<()> {
    all_here(d)?;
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
    let mut f = build(d, &mut Writer::new(Some(dir.clone()), false))?;
    // files that came in a multiplayer session go along, so that the session's can be cleared
    let all = crate::collab::kept::sessions_dir();
    each_file(&mut f, &mut |p, _| {
        if let Place::Path(p) = p {
            if let Some(to) = crate::collab::kept::bring_along(&all, p, &dir) {
                *p = to;
            }
        }
    });
    std::fs::write(path, serde_json::to_string_pretty(&f)?)?;
    Ok(())
}

/// The files the open project plays or shows, by path.
pub fn used_files(d: &DawState) -> std::collections::HashSet<PathBuf> {
    let mut out = std::collections::HashSet::new();
    if let Ok(mut f) = build(d, &mut Writer::new(None, true)) {
        each_file(&mut f, &mut |p, _| {
            if let Place::Path(p) = p {
                out.insert(p.clone());
            }
        });
    }
    out
}

/// A hash of everything `save` would write (samples by identity, plugin states by
/// content). Equal fingerprints: nothing to save.
pub fn fingerprint(d: &DawState) -> u64 {
    fingerprint_with(d, false)
}

/// Like `fingerprint`, but plugins count by identity only (no locks, cheap): the undo
/// history uses it to see whether an edit changed the project.
pub fn edit_fingerprint(d: &DawState) -> u64 {
    fingerprint_with(d, true)
}

fn fingerprint_with(d: &DawState, light: bool) -> u64 {
    // folding a group or showing lanes is not an edit
    let view_free = |mut f: ProjectFile| {
        for t in f.tracks.iter_mut() {
            t.folded = false;
            t.show_auto = false;
        }
        f
    };
    match build(d, &mut Writer::new(None, light)).ok().map(view_free).and_then(|f| serde_json::to_vec(&f).ok()) {
        Some(j) => hash(&j),
        None => 0,
    }
}

fn build(d: &DawState, w: &mut Writer) -> Result<ProjectFile> {
    let p = &d.project;
    // a file names tracks and plugins by their place, a shared song by their ids
    let by_id = w.share.is_some();
    w.tracks = p.tracks.iter().enumerate().map(|(i, t)| (t.id, if by_id { t.id as usize } else { i })).collect();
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
                    video: None,
                    subs: s
                        .subs
                        .iter()
                        .map(|u| {
                            Ok(SubFile {
                                sample: match &u.s.sample {
                                    Some(b) => Some(w.audio(b, &u.s.sample_name)?),
                                    None => None,
                                },
                                name: u.s.sample_name.clone(),
                                settings: u.s.settings.clone(),
                                video: u.video.clone(),
                            })
                        })
                        .collect::<Result<Vec<_>>>()?,
                },
                InstKind::Plugin(s) => InstrumentFile::Plugin(w.plugin(s)?),
            };
            instruments.push(SlotFile { id: w.id(sl.id), inst, enabled: sl.enabled, volume: sl.volume, pan: sl.pan, transpose: sl.transpose, key_lo: sl.key_lo, key_hi: sl.key_hi, bend_range: sl.bend_range, mpe: sl.mpe, copies: sl.copies, mts: sl.mts, feeds: sl.feeds, video: sl.video.clone() });
        }
        let fx = t.fx.iter().map(|s| w.plugin(s)).collect::<Result<Vec<_>>>()?;
        let clips = t.clips.iter().map(|c| clip_file(w, c)).collect::<Result<Vec<_>>>()?;
        let slots = t
            .slots
            .iter()
            .map(|s| match s {
                Some(s) => Ok(Some(SlotClipFile { clip: clip_file(w, &s.clip)?, settings: s.s.clone(), auto: Vec::new() })),
                None => Ok(None),
            })
            .collect::<Result<Vec<_>>>()?;
        // trailing empty slots aren't worth saving
        let slots = { let mut v = slots; while v.last().is_some_and(|s| s.is_none()) { v.pop(); } v };
        tracks.push(TrackFile { id: w.id(t.id), name: t.name.clone(), kind: t.kind, volume: t.volume, pan: t.pan, mute: t.mute, solo: t.solo, color: t.color, instrument: None, instruments, fx, clips, video: t.video.clone(), parent: p.parent_of(t.id).and_then(|g| w.tracks.get(&g).copied()), folded: t.folded, show_auto: t.show_auto,
            sends: t.sends.iter().filter_map(|s| Some(SendFile { id: w.id(s.id), to: *w.tracks.get(&s.to)?, amount: s.amount, pre: s.pre, enabled: s.enabled })).collect(),
            invert: t.invert,
            arts: t.arts.clone(),
            trigger: t.trigger,
            comment: t.comment.clone(),
            frozen: match &t.frozen {
                _ if by_id => None,
                Some(fr) => Some(FrozenFile { file: w.audio(&fr.audio, &format!("frozen_{}", t.name))?, stale: t.freeze_stale(p, d.engine.sample_rate()) }),
                None => None,
            },
            video_only: t.video_only,
            slots,
        });
    }
    // (where a sample was cut out of is nobody else's business)
    let samples = p.samples.iter().map(|s| Ok(SampleFile { id: by_id.then_some(s.id), name: s.name.clone(), label: s.label.clone(), file: w.audio(&s.buf, &s.name)?, video: s.video.clone(), root: s.root, from: s.from.clone().filter(|_| !by_id) })).collect::<Result<Vec<_>>>()?;
    // (nor is the name of a file here)
    let played = |l: &super::project::Lost| p.tracks.iter().flat_map(|t| t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip))).any(|c| matches!(&c.data, ClipData::Audio(a) if Arc::ptr_eq(a.original(), &l.buf)));
    let lost = p.lost.iter().filter(|l| !by_id && played(l)).map(|l| Ok(LostFile { path: l.path.clone(), file: w.audio(&l.buf, "missing")? })).collect::<Result<Vec<_>>>()?;
    let master_fx = p.master_fx.iter().map(|s| w.plugin(s)).collect::<Result<Vec<_>>>()?;
    let mut video = p.video.clone();
    video.film.enter(None);
    if !by_id {
        video.map_tracks(|id| p.tracks.iter().position(|t| t.id == id).map(|i| i as u64));
        video.film.map_sounds(|id| p.tracks.iter().enumerate().find_map(|(ti, t)| t.clips.iter().position(|c| c.id == id).map(|ci| ti as u64 * SOUND_POS + ci as u64)));
    }
    let mut automation = p.automation.clone();
    let track_index = |id: u64| p.tracks.iter().position(|t| t.id == id).map(|i| i as u64);
    let plugin_index = |track: Option<u64>, pid: u64| match track.and_then(|t| p.track(t)) {
        Some(t) => t
            .instruments
            .iter()
            .position(|s| s.id == pid)
            .or_else(|| t.fx.iter().position(|s| s.id == pid).map(|i| 1000 + i))
            .or_else(|| t.clips.iter().enumerate().find_map(|(ci, c)| c.fx.iter().position(|s| s.id == pid).map(|i| CLIP_FX + ci * 1000 + i)))
            .map(|i| i as u64),
        None => p.master_fx.iter().position(|s| s.id == pid).map(|i| i as u64),
    };
    if !by_id {
        automation.map(&track_index, &plugin_index);
    }
    for (t, f) in p.tracks.iter().zip(tracks.iter_mut()) {
        for (s, f) in t.slots.iter().zip(f.slots.iter_mut()) {
            if let (Some(s), Some(f)) = (s, f) {
                f.auto = s.auto.iter().filter_map(|a| Some(super::autoclip::SlotAuto { target: if by_id { a.target } else { a.target.map(&track_index, &plugin_index)? }, pattern: a.pattern })).collect();
            }
        }
    }
    let midi_map = p.midi_map.iter().filter_map(|m| Some(MidiMapFile { ch: m.ch, cc: m.cc, target: m.target.map(&track_index, &plugin_index)? })).collect();
    let mut behind = p.behind.clone();
    if !by_id {
        behind.map_tracks(track_index);
    }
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
        video,
        automation,
        render: p.render.clone(),
        key_scale: p.key_scale,
        retune: p.retune.as_ref().clone(),
        behind,
        tempo_map: p.tempo_map.clone(),
        bin: p.bin.clone(),
        samples,
        lost,
        markers: p.markers.clone(),
        midi_map,
        session: p.session.clone(),
    };
    Ok(f)
}

fn parse_format(s: &str) -> Format {
    Format::parse(s)
}

/// Load a project into `d` (replacing the current one). Returns warnings.
pub fn load(d: &mut DawState, path: &Path) -> Result<Vec<String>> {
    load_with(d, path, &Found::default())
}

/// `load`, with other files in place of missing ones. The project then has changes to save:
/// where its files are now.
pub fn load_with(d: &mut DawState, path: &Path, found: &Found) -> Result<Vec<String>> {
    let w = read(d, path, false, found)?;
    if !found.is_empty() {
        d.saved = 0;
    }
    Ok(w)
}

fn parse(path: &Path) -> Result<ProjectFile> {
    let text = std::fs::read_to_string(path)?;
    let mut f = serde_json::from_str(&text).map_err(|e| anyhow!("not a Karvus project: {e}"))?;
    // (the song may have been moved, with its folder)
    let dir = files_dir(path);
    each_file(&mut f, &mut |p, _| {
        if let Place::Path(p) = p {
            if let Some(h) = here(&dir, p) {
                *p = h;
            }
        }
    });
    Ok(f)
}

/// Add the tracks of the project at `path` (a track template) after the current project's
/// tracks: instruments, effects, clips, groups and sends among them. The song's own settings
/// (tempo, master, markers, automation, video scenes) stay as they are. Returns the new
/// track ids and warnings.
pub fn append_tracks(d: &mut DawState, path: &Path) -> Result<(Vec<u64>, Vec<String>)> {
    let before: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
    let w = read(d, path, true, &Found::default())?;
    Ok((d.project.tracks.iter().map(|t| t.id).filter(|id| !before.contains(id)).collect(), w))
}

fn read(d: &mut DawState, path: &Path, append: bool, found: &Found) -> Result<Vec<String>> {
    let mut f = parse(path)?;
    if !found.paths.is_empty() {
        each_file(&mut f, &mut |p, _| {
            if let Place::Path(p) = p {
                if let Some(new) = found.paths.get(p) {
                    *p = new.clone();
                }
            }
        });
    }
    let dir = files_dir(path);
    let own = Own { dir: &dir, found };
    let sr = d.engine.sample_rate();
    let mut warnings = Vec::new();
    let mut audio_cache: HashMap<String, Arc<AudioBuf>> = HashMap::new();
    let mut native_cache: HashMap<String, Arc<AudioBuf>> = HashMap::new();

    if !append {
        d.new_project();
        let old = std::mem::take(&mut d.project);
        d.bury_project(old);
        let mut p = Project { bpm: f.bpm, beats_per_bar: f.beats_per_bar, master_volume: level(f.master_volume), loop_on: f.loop_on, loop_start: f.loop_start, loop_end: f.loop_end, metronome: f.metronome, ..Default::default() };
        p.path = Some(path.to_path_buf());
        p.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        d.project = p;
        // samples first: clips and samplers that play one get that very sound
        for s in &f.samples {
            match own.file(&s.file).and_then(|f| DawState::load_audio(&f, sr).map_err(|e| anyhow!("{e}"))) {
                Ok((buf, _)) => {
                    audio_cache.insert(s.file.clone(), buf.clone());
                    native_cache.insert(s.file.clone(), buf.clone());
                    let id = d.project.new_id();
                    let root = s.root.filter(|r| r.0 < 128 && r.1.is_finite());
                    let from = s.from.clone().filter(|f| f.start.is_finite() && f.len.is_finite());
                    d.project.samples.push(super::samples::Sample { id, name: s.name.clone(), label: s.label.clone(), buf, video: s.video.clone(), root, from });
                }
                Err(e) => warnings.push(format!("sample {}: {e}", s.name)),
            }
        }
    }
    // sounds an import didn't find: the real one if it is there by now
    let used = std::sync::atomic::AtomicU64::new(0);
    for l in &f.lost {
        if crate::platform::is_project_file(&l.path) {
            let mut room = crate::audio::Budget::new(&used, super::exchange::MAX_AUDIO);
            match DawState::load_audio_within(&l.path, sr, Some(&mut room)) {
                Ok((buf, _)) => {
                    room.keep(buf.len() as u64 * buf.num_channels() as u64 * 4);
                    audio_cache.insert(l.file.clone(), buf);
                    continue;
                }
                Err(e) => warnings.push(format!("{}: {e}", l.path.display())),
            }
        }
        let buf = Arc::new(AudioBuf::new(1, 1, sr));
        audio_cache.insert(l.file.clone(), buf.clone());
        d.project.lost.push(super::project::Lost { path: l.path.clone(), buf });
    }
    // the file's tracks, in order
    let mut ids: Vec<u64> = Vec::new();

    let load_plugin = |d: &mut DawState, pf: &PluginFile, warnings: &mut Vec<String>| -> Option<PluginSlot> {
        let r = PluginRef { format: parse_format(&pf.format), path: pf.path.clone(), sub_id: pf.sub_id.clone(), name: pf.name.clone() };
        if !crate::plugins::is_trusted(&r) {
            warnings.push(format!("{}: not loaded, {} is not an installed plugin (scan its folder to allow it)", pf.name, r.path.display()));
            return None;
        }
        match d.load_plugin(&r) {
            Ok(mut slot) => {
                slot.enabled = pf.enabled;
                slot.mix = share_of(pf.mix);
                // (a track index until every track exists, mapped below)
                slot.sidechain = pf.sidechain.map(|i| i as u64);
                let mut restored = false;
                if let Some(sf) = &pf.state_file {
                    if let Ok(data) = own.file(sf).and_then(|f| Ok(std::fs::read(f)?)) {
                        restored = slot.plugin.lock().load_state(&data);
                    }
                }
                if !restored {
                    let mut pl = slot.plugin.lock();
                    for (i, v) in pf.params.iter().enumerate() {
                        pl.set_param(i, *v);
                    }
                }
                if let Some(b) = &slot.builtin {
                    if let Some((c, new)) = soundfont(pf, &|n| own.file(n)).and_then(|c| Some((c.clone(), found.paths.get(&c.path).cloned().or_else(|| here(&dir, &c.path))?))) {
                        b.set_data(crate::plugins::builtin::sfplayer::Choice { path: new, ..c }.data());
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

    // new plugin slot ids by file position (None: failed to load), for automation targets
    let mut slot_ids: Vec<(Vec<Option<u64>>, Vec<Option<u64>>)> = Vec::new();
    // clip effects per track: (clip index in the file, effect ids by position)
    let mut clip_fx_ids: Vec<Vec<Vec<Option<u64>>>> = Vec::new();
    // clips by their index in the file (a film clip names its sound by it)
    let mut clip_ids: Vec<Vec<Option<u64>>> = Vec::new();
    let mut pattern_ids: HashMap<u64, u64> = HashMap::new();
    for tf in &f.tracks {
        let id = d.project.add_track(tf.kind, &tf.name);
        ids.push(id);
        let mut inst_ids = Vec::new();
        let legacy;
        let list: Vec<&SlotFile> = if let Some(old) = &tf.instrument {
            legacy = SlotFile { id: None, inst: clone_inst(old), enabled: true, volume: 1.0, pan: 0.0, transpose: 0, key_lo: 0, key_hi: 127, bend_range: 2, mpe: false, copies: 1, mts: false, feeds: false, video: None };
            vec![&legacy]
        } else {
            tf.instruments.iter().collect()
        };
        let mut instruments = Vec::new();
        for sf in list {
            let kind = match &sf.inst {
                InstrumentFile::None => {
                    inst_ids.push(None);
                    continue;
                }
                InstrumentFile::Sampler { sample, name, settings, subs, .. } => {
                    let mut load_sample = |file: &String, warnings: &mut Vec<String>| match native_cache.get(file) {
                        Some(b) => Some(b.clone()),
                        None => match own.file(file).and_then(|f| load_file(&f)) {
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
                    let mut s = Sampler { sample_name: name.clone(), settings: settings.clone(), ..Default::default() };
                    s.settings.sync_interp();
                    s.sample = sample.as_ref().and_then(|f| load_sample(f, &mut warnings));
                    for u in subs.iter().take(super::sampler::MAX_SUBS) {
                        let mut x = Sampler { sample_name: u.name.clone(), settings: u.settings.clone(), ..Default::default() };
                        x.settings.sync_interp();
                        x.sample = u.sample.as_ref().and_then(|f| load_sample(f, &mut warnings));
                        s.subs.push(SubSampler { s: x, video: u.video.clone() });
                    }
                    InstKind::Sampler(Box::new(s))
                }
                InstrumentFile::Plugin(pf) => match load_plugin(d, pf, &mut warnings) {
                    Some(s) => InstKind::Plugin(s),
                    None => {
                        inst_ids.push(None);
                        continue;
                    }
                },
            };
            let sid = d.project.new_id();
            inst_ids.push(Some(sid));
            let mut sl = InstSlot::new(sid, kind);
            sl.video = sf.video.clone().or_else(|| match &sf.inst {
                InstrumentFile::Sampler { video, .. } => video.clone(),
                _ => None,
            });
            fill_slot(&mut sl, sf);
            instruments.push(sl);
        }
        let fx: Vec<Option<PluginSlot>> = tf.fx.iter().map(|pf| load_plugin(d, pf, &mut warnings)).collect();
        slot_ids.push((inst_ids, fx.iter().map(|s| s.as_ref().map(|s| s.id)).collect()));
        let fx: Vec<PluginSlot> = fx.into_iter().flatten().collect();
        let mut clips = Vec::new();
        let mut cfx_ids = Vec::new();
        let mut cids: Vec<Option<u64>> = Vec::new();
        let mut slots = Vec::new();
        {
            let mut l = ClipLoad { own: &own, sr, plugin: &load_plugin, audio: &mut audio_cache, patterns: &mut pattern_ids, warnings: &mut warnings };
            for cf in &tf.clips {
                let (c, ids) = load_clip(d, cf, &mut l);
                // effect ids by the clip's index in the file (automation maps by it)
                cfx_ids.push(ids);
                cids.push(c.as_ref().map(|c| c.id));
                if let Some(c) = c {
                    clips.push(c);
                }
            }
            for sf in &tf.slots {
                slots.push(sf.as_ref().and_then(|sf| load_clip(d, &sf.clip, &mut l).0.map(|clip| super::session::SlotClip { clip, s: sf.settings.clone(), auto: Vec::new() })));
            }
        }
        clip_fx_ids.push(cfx_ids);
        clip_ids.push(cids);
        if let Some(t) = d.project.track_mut(id) {
            t.sel_inst = instruments.first().map(|s| s.id);
            t.instruments = instruments;
            t.fx = fx;
            t.clips = clips;
            t.slots = slots;
            fill_track(t, tf);
            // older projects: the track's video goes to its first sampler (or first slot)
            if let Some(src) = t.video.legacy_source.take() {
                let free = |s: &&mut InstSlot| s.video.is_none();
                let slot = t.instruments.iter_mut().filter(free).find(|s| s.sampler().is_some());
                let slot = match slot {
                    Some(s) => Some(s),
                    None => t.instruments.iter_mut().find(|s| s.video.is_none()),
                };
                if let Some(s) = slot {
                    s.video = Some(src);
                }
            }
            for s in &t.instruments {
                if let Some(v) = s.video.as_ref().filter(|p| !crate::video::is_generated(p) && !crate::platform::is_project_file(p)) {
                    warnings.push(format!("video {} is missing", v.display()));
                }
            }
        }
    }
    let mfx: Vec<Option<PluginSlot>> = if append { Vec::new() } else { f.master_fx.iter().map(|pf| load_plugin(d, pf, &mut warnings)).collect() };
    let master_ids: Vec<Option<u64>> = mfx.iter().map(|s| s.as_ref().map(|s| s.id)).collect();
    let mfx: Vec<PluginSlot> = mfx.into_iter().flatten().collect();
    if !append {
        d.project.master_fx = mfx;
    }
    // groups (after every track exists; set_parent refuses loops and non-groups)
    for (tf, &id) in f.tracks.iter().zip(&ids) {
        let sends: Vec<_> = tf.sends.iter().filter_map(|s| Some((*ids.get(s.to)?, s))).map(|(to, s)| (to, s.amount.clamp(0.0, 4.0), s.pre, s.enabled)).collect();
        let sends: Vec<super::project::TrackSend> = sends.into_iter().map(|(to, amount, pre, enabled)| super::project::TrackSend { id: d.project.new_id(), to, amount, pre, enabled }).collect();
        if let Some(t) = d.project.track_mut(id) {
            t.folded = tf.folded;
            t.show_auto = tf.show_auto;
            t.sends = sends;
        }
        if let Some(&g) = tf.parent.and_then(|i| ids.get(i)) {
            d.project.set_parent(id, Some(g));
        }
    }
    for t in d.project.tracks.iter_mut().filter(|t| ids.contains(&t.id)) {
        for f in t.fx.iter_mut() {
            f.sidechain = f.sidechain.and_then(|i| ids.get(i as usize).copied());
        }
    }
    if append {
        return Ok(finish_append(d, &f, &ids, &own, sr, warnings));
    }
    for f in d.project.master_fx.iter_mut() {
        f.sidechain = f.sidechain.and_then(|i| ids.get(i as usize).copied());
    }
    let mut video = f.video.clone();
    video.map_tracks(|i| ids.get(i as usize).copied());
    video.film.sanitize();
    video.next_id = video.next_id.min(1 << 60).max(video.film.max_id() + 1);
    video.film.map_sounds(|i| clip_ids.get((i / SOUND_POS) as usize)?.get((i % SOUND_POS) as usize).copied().flatten());
    d.project.video = video;
    let mut automation = f.automation.clone();
    let track_id = |i: u64| ids.get(i as usize).copied();
    let plugin_id = |track: Option<u64>, pos: u64| {
        let pos = pos as usize;
        match track {
            // the mapper sees the target's own (file) track index
            Some(ti) => {
                let (inst, fx) = slot_ids.get(ti as usize)?;
                if pos >= CLIP_FX {
                    let c = (pos - CLIP_FX) / 1000;
                    clip_fx_ids.get(ti as usize)?.get(c)?.get((pos - CLIP_FX) % 1000).copied().flatten()
                } else if pos >= 1000 {
                    fx.get(pos - 1000).copied().flatten()
                } else {
                    inst.get(pos).copied().flatten()
                }
            }
            None => master_ids.get(pos).copied().flatten(),
        }
    };
    automation.map(&track_id, &plugin_id);
    automation.tidy_clips();
    for (i, tf) in f.tracks.iter().enumerate() {
        let Some(t) = ids.get(i).and_then(|id| d.project.track_mut(*id)) else { continue };
        for (s, f) in t.slots.iter_mut().zip(&tf.slots) {
            if let (Some(s), Some(f)) = (s, f) {
                s.auto = f.auto.iter().filter_map(|a| Some(super::autoclip::SlotAuto { target: a.target.map(&track_id, &plugin_id)?, pattern: a.pattern })).collect();
            }
        }
    }
    d.project.midi_map = f.midi_map.iter().filter_map(|m| Some(super::project::MidiMap { ch: m.ch & 0x0F, cc: m.cc, target: m.target.map(&track_id, &plugin_id)?, picked: false, last: None, prev_in: None })).collect();
    d.project.automation = automation;
    d.project.render = f.render.clone();
    fill_song(&mut d.project, &f);
    d.project.behind.map_tracks(|i| ids.get(i as usize).copied());
    d.project.bin = f.bin.clone();
    for i in 0..d.project.bin.len() {
        d.project.bin[i].id = d.project.new_id();
    }
    d.launcher = Default::default();
    d.fit_slots();
    for i in 0..d.project.markers.len() {
        d.project.markers[i].id = d.project.new_id();
    }
    load_frozen(d, &f, &ids, &own, sr, &mut warnings);
    d.video.scene = None;
    d.forget_unused_video();
    d.select_tracks(d.project.tracks.first().map(|t| t.id).into_iter().collect());
    d.selected_clip = None;
    d.snap_dirty = true;
    d.mark_saved();
    d.sync_copies();
    Ok(warnings)
}

/// Frozen tracks (after the tempo and every clip are in: the key is made from them).
fn load_frozen(d: &mut DawState, f: &ProjectFile, ids: &[u64], own: &Own, sr: u32, warnings: &mut Vec<String>) {
    for (tf, &id) in f.tracks.iter().zip(ids) {
        let Some(ff) = &tf.frozen else { continue };
        match own.file(&ff.file).and_then(|p| DawState::load_audio(&p, sr).map_err(|e| anyhow!("{e}"))) {
            Ok((audio, _)) => {
                let key = if ff.stale { 0 } else { d.project.freeze_key(id, sr) };
                if let Some(t) = d.project.track_mut(id) {
                    t.frozen = Some(super::project::Frozen { audio, key });
                }
            }
            Err(e) => warnings.push(format!("frozen audio {}: {e} (the track plays live)", ff.file)),
        }
    }
}

/// The end of an append: frozen audio, the first new track selected.
fn finish_append(d: &mut DawState, f: &ProjectFile, ids: &[u64], own: &Own, sr: u32, mut warnings: Vec<String>) -> Vec<String> {
    load_frozen(d, f, ids, own, sr, &mut warnings);
    if let Some(&id) = ids.first() {
        d.selected_track = Some(id);
    }
    d.snap_dirty = true;
    warnings
}

fn clone_inst(i: &InstrumentFile) -> InstrumentFile {
    // InstrumentFile isn't Clone (PluginFile carries no handles, so a JSON round trip is fine)
    serde_json::from_value(serde_json::to_value(i).unwrap_or_default()).unwrap_or(InstrumentFile::None)
}

// ---------------------------------------------------------------------- autosave

/// Where autosaves go: `~/.local/share/karvus/autosave/<pid>.karvus` (+ `<pid>_files/`,
/// `<pid>.json` with the project's own path and the time).
pub fn autosave_dir() -> PathBuf {
    data_dir().join("autosave")
}

/// Karvus's own data: `$XDG_DATA_HOME/karvus` (`~/.local/share/karvus`, `%APPDATA%\karvus`).
pub fn data_dir() -> PathBuf {
    crate::platform::data_base().join("karvus")
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AutosaveInfo {
    /// The project's own file (None: never saved).
    pub original: Option<PathBuf>,
    pub name: String,
    /// Seconds since 1970.
    pub time: u64,
    #[serde(skip)]
    pub file: PathBuf,
}

/// Autosave state of this process: the files already written (reused while their audio
/// doesn't change, so a big sample is written once), the last saved fingerprint.
pub struct Autosave {
    pub path: PathBuf,
    files: HashMap<usize, (String, Arc<AudioBuf>)>,
    n: usize,
    pub last_fp: u64,
    pub last_time: std::time::Instant,
    job: Option<std::thread::JoinHandle<()>>,
}

impl Autosave {
    pub fn new(dir: &Path) -> Self {
        Self::at(dir.join(format!("{}.karvus", std::process::id())))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path, files: HashMap::new(), n: 0, last_fp: 0, last_time: std::time::Instant::now(), job: None }
    }

    /// Wait for the write in progress.
    pub fn wait(&mut self) {
        if let Some(j) = self.job.take() {
            let _ = j.join();
        }
    }

    /// A write is still running.
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.is_finished())
    }

    /// Save the project here. Plugin states are taken now; audio and the project file are
    /// written on a background thread (the project file last, so a crash mid-way leaves the
    /// previous autosave whole).
    pub fn save(&mut self, d: &DawState) -> Result<()> {
        let dir = files_dir(&self.path);
        std::fs::create_dir_all(&dir)?;
        let mut w = Writer::new(Some(dir.clone()), false);
        w.defer = Some(Vec::new());
        w.n = self.n;
        w.written = self.files.iter().map(|(k, v)| (*k, v.0.clone())).collect();
        // plugin states: new files each time; the old ones go below
        let f = build(d, &mut w)?;
        self.n = w.n;
        let json = serde_json::to_string(&f)?;
        let info = AutosaveInfo { original: d.project.path.clone(), name: d.project.name.clone(), time: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0), file: PathBuf::new() };
        let info = serde_json::to_string(&info)?;
        let keep: std::collections::HashSet<String> = w.used.values().map(|v| v.0.clone()).chain(w.states.iter().cloned()).collect();
        let writes = w.defer.take().unwrap_or_default();
        self.files = w.used;
        let path = self.path.clone();
        self.wait();
        self.job = Some(std::thread::spawn(move || {
            for (p, b) in writes {
                let _ = save_wav(&p, &b, WavFormat::Float32, &SampleMeta::default());
            }
            let tmp = path.with_extension("karvus.tmp");
            if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
                let _ = std::fs::write(path.with_extension("json"), info);
                // files no longer used
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        let n = e.file_name().to_string_lossy().to_string();
                        if !keep.contains(&n) {
                            let _ = std::fs::remove_file(e.path());
                        }
                    }
                }
            }
        }));
        Ok(())
    }

    /// Remove this process's autosave (the work is saved, or thrown away on purpose).
    pub fn remove(&mut self) {
        self.wait();
        remove_autosave(&self.path);
        self.files.clear();
        self.last_fp = 0;
    }

    pub fn exists(&self) -> bool {
        self.path.exists() || self.job.is_some()
    }
}

pub fn remove_autosave(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("json"));
    let _ = std::fs::remove_dir_all(files_dir(path));
}

/// Autosaves left by Karvus processes that are gone (crashed or killed), newest first.
pub fn find_recoverable(dir: &Path) -> Vec<AutosaveInfo> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("karvus") {
            continue;
        }
        let Some(pid) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() || process_alive(pid) {
            continue;
        }
        let Some(mut info) = std::fs::read_to_string(p.with_extension("json")).ok().and_then(|t| serde_json::from_str::<AutosaveInfo>(&t).ok()) else { continue };
        info.file = p;
        out.push(info);
    }
    out.sort_by(|a, b| b.time.cmp(&a.time));
    out
}

/// Is a Karvus process with this id running?
fn process_alive(pid: u32) -> bool {
    crate::platform::karvus_running(pid)
}

/// Open an autosave as the current project: it keeps the project's own path (so Save
/// writes there) and counts as unsaved. The autosave files stay until it is saved again.
pub fn recover(d: &mut DawState, info: &AutosaveInfo, found: &Found) -> Result<Vec<String>> {
    let w = load_with(d, &info.file, found)?;
    d.project.path = info.original.clone();
    d.project.name = info.name.clone();
    d.saved = 0;
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names of files in `NAME_files/` from a project can't reach outside that folder.
    /// What came in a session is copied beside the saved song, so the session can be cleared.
    #[test]
    fn a_saved_song_keeps_shared_files() {
        let from = crate::collab::kept::new_dir("a saved song").unwrap();
        let out = shared::tests::scratch("save_shared");
        std::fs::write(from.join("clip (2).mp4"), b"film").unwrap();
        let mut d = DawState::new();
        let id = d.project.new_id();
        d.project.bin.push(crate::daw::project::BinItem { id, name: "clip.mp4".into(), path: from.join("clip (2).mp4"), folder: String::new() });
        assert!(used_files(&d).contains(&from.join("clip (2).mp4")));
        let song = out.join("song.karvus");
        for _ in 0..2 {
            save(&d, &song).unwrap();
        }
        std::fs::remove_dir_all(&from).unwrap();
        let mut d = DawState::new();
        load(&mut d, &song).unwrap();
        let p = &d.project.bin[0].path;
        assert!(p.starts_with(out.join("song_files")) && std::fs::read(p).unwrap() == b"film", "{p:?}");
        // still there once the song is somewhere else, and not something to clean up
        let new = out.join("moved");
        std::fs::create_dir_all(&new).unwrap();
        for n in ["song.karvus", "song_files"] {
            std::fs::rename(out.join(n), new.join(n)).unwrap();
        }
        let song = new.join("song.karvus");
        assert!(missing(&song).unwrap().is_empty());
        assert!(!crate::daw::cleanup::scan(Some(&song)).iter().any(|i| i.path.starts_with(&new)));
        load(&mut d, &song).unwrap();
        assert!(d.project.bin[0].path.starts_with(&new));
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn project_files_stay_in_their_folder() {
        let dir = Path::new("proj_files");
        assert_eq!(project_file(dir, "s1.wav").unwrap(), dir.join("s1.wav"));
        for bad in ["../x.wav", "a/b.wav", "a\\b.wav", "/etc/passwd", "C:x.wav", "\\\\host\\share\\x.wav", "..", ".", ""] {
            assert!(project_file(dir, bad).is_err(), "{bad} accepted");
        }
    }

    /// Every kind of missing file is listed, found in another folder, and read from there;
    /// the clip whose audio had gone is still there.
    #[test]
    fn missing_files_are_found_again() {
        use crate::daw::relink::{Relink, Source};
        use crate::plugins::builtin::{plugin_ref, sfplayer, utility};
        use crate::video::fx::{VideoFx, VideoFxType};
        let root = std::env::temp_dir().join(format!("karvus_relink_{}", std::process::id()));
        let (old, new) = (root.join("old"), root.join("new/deeper"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        for n in ["clip.mp4", "look.cube", "loop.wav", "font.sf2", "type.ttf"] {
            std::fs::write(old.join(n), b"x").unwrap();
        }
        let mut d = DawState::new();
        let sr = d.engine.sample_rate();
        let tone = Arc::new(AudioBuf::from_channels(vec![(0..4000).map(|i| (i as f32 * 0.05).sin()).collect()], sr));
        let t = d.project.add_track(TrackKind::Audio, "Voice");
        d.add_audio_clip(Some(t), 0.0, tone, "Hello", None);
        let c = d.project.track_mut(t).unwrap().clips.last_mut().unwrap();
        let ClipData::Audio(a) = &mut c.data else { panic!() };
        a.video = Some(old.join("clip.mp4"));
        let mut lut = VideoFx::new(VideoFxType::ALL[0]);
        lut.file = Some(old.join("look.cube"));
        c.video_fx.push(lut);
        d.add_fx(Some(t), &plugin_ref(&&utility::DESC));
        d.project.track(t).unwrap().fx[0].builtin.as_ref().unwrap().set(0, -12.0);
        let i = d.project.add_track(TrackKind::Instrument, "Keys");
        d.add_instrument_plugin(i, &plugin_ref(&&sfplayer::DESC)).unwrap();
        let font = |d: &DawState| match &d.project.tracks.iter().find(|t| t.name == "Keys").unwrap().instruments.last().unwrap().kind {
            InstKind::Plugin(p) => p.builtin.clone().unwrap(),
            _ => panic!(),
        };
        font(&d).set_data(sfplayer::Choice { path: old.join("font.sf2"), bank: 0, number: 3 }.data());
        let words = crate::video::text::TextSpec { font: Some(old.join("type.ttf")), ..Default::default() };
        d.project.track_mut(i).unwrap().instruments.last_mut().unwrap().video = Some(crate::video::text::text_source(&words));
        d.project.bin.push(BinItem { id: 0, name: "loop".into(), path: old.join("loop.wav"), folder: String::new() });
        let file = root.join("song.karvus");
        save(&d, &file).unwrap();
        assert!(missing(&file).unwrap().is_empty(), "{:?}", missing(&file).unwrap());

        // the project's own files and the others go to other places
        std::fs::rename(files_dir(&file), new.join("kept")).unwrap();
        for e in std::fs::read_dir(&old).unwrap().flatten() {
            std::fs::rename(e.path(), new.join(e.file_name())).unwrap();
        }
        let m = missing(&file).unwrap();
        // (a SoundFont is named in its device's settings, which are missing too)
        assert_eq!(m.iter().filter(|m| matches!(m.named, Named::Path(_))).count(), 4, "{m:?}");
        assert!(m.iter().any(|m| matches!(m.named, Named::Audio(_)) && m.used == ["Voice: Hello"]), "{m:?}");
        assert!(m.iter().filter(|m| matches!(m.named, Named::State(_))).count() >= 2, "{m:?}");
        let mut r = Relink::new(Source::Project(file.clone()), m);
        r.look_in(&root.join("new"));
        while r.search.is_some() {
            r.poll();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(r.left(), 0, "{:?}", r.items);
        // the device's settings were found: they name a SoundFont, asked for once
        assert!(r.ask_more());
        assert_eq!(r.items.last().unwrap().named, Named::Path(old.join("font.sf2")));
        assert!(r.left() == 1 && !r.ask_more());
        let w = load_with(&mut d, &file, &crate::daw::relink::found(&r.items)).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert!(d.unsaved(), "where the files are now is to be saved");
        let t = d.project.tracks.iter().find(|t| t.name == "Voice").unwrap();
        assert_eq!(t.fx[0].builtin.as_ref().unwrap().get(0), -12.0);
        let ClipData::Audio(a) = &t.clips[0].data else { panic!() };
        assert_eq!((a.buf.len(), a.video.clone()), (4000, Some(new.join("clip.mp4"))));
        assert_eq!(t.clips[0].video_fx[0].file, Some(new.join("look.cube")));
        assert_eq!(d.project.bin[0].path, new.join("loop.wav"));
        let words = d.project.tracks.iter().find(|t| t.name == "Keys").unwrap().instruments.last().unwrap().video.clone().unwrap();
        assert_eq!(crate::video::text::source_text(&words).unwrap().font, Some(new.join("type.ttf")));

        // saved again, all is there but the SoundFont: now it can be asked for
        save(&d, &file).unwrap();
        let mut m = missing(&file).unwrap();
        assert_eq!(m.iter().map(|m| m.named.clone()).collect::<Vec<_>>(), [Named::Path(old.join("font.sf2"))]);
        m[0].new = Some(new.join("font.sf2"));
        load_with(&mut d, &file, &crate::daw::relink::found(&m)).unwrap();
        let c = sfplayer::Choice::of(&font(&d).data()).unwrap();
        assert_eq!((c.path, c.number), (new.join("font.sf2"), 3));
        let _ = std::fs::remove_dir_all(&root);
    }
}
