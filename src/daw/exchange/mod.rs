//! Projects of other DAWs: DAWproject (`.dawproject`, read and written), Ableton Live sets
//! (`.als`, read), XLETH projects (`project.json`, read) and VEGAS ones (`.veg`, read). The mapping of the first two follows DawVert's plugins (plugins/input/r_dawproject.py,
//! r_ableton.py and objects/file_proj, SPDX-FileCopyrightText: 2024 SatyrDiamond,
//! GPL-3.0-or-later, https://github.com/DawVert/DawVert).
//!
//! Opening has two halves: `load` (any thread) unpacks the file and decodes its sounds, and
//! `import` (UI thread) builds the project. The files are untrusted: sizes, counts and depths
//! are capped here, and names inside an archive are only ever looked up, never written to.

pub mod als;
pub mod dawproject;
mod live;
pub mod preset;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod veg_tests;
pub mod veg;
mod veg_fx;
mod veg_picture;
mod veg_sound;
pub mod write;
pub mod xleth;
mod xleth_fx;
mod xleth_picture;

use super::automation::{Lane, Point, Target};
use super::project::{AudioClip, Clip, ClipData, Fade, InstKind, InstSlot, Note, PluginSlot, TrackKind};
use super::session::{SlotClip, SlotSettings};
use super::relink::Found;
use super::tempo::Tempo;
use super::DawState;
use crate::audio::{AudioBuf, Budget};
use crate::plugins::db::{format_rank, PluginDb};
use crate::plugins::{builtin, Format, PluginRef};
use anyhow::{anyhow, bail, Context, Result};
use preset::State;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// Longest song that is read, in beats.
const MAX_BEATS: f64 = 200_000.0;
const MAX_XML: u64 = 512 << 20;
const MAX_NODES: u32 = 24_000_000;
/// Decoded and stretched audio of one project, in bytes.
pub(super) const MAX_AUDIO: u64 = 10 << 30;
const MAX_STATE: u64 = 128 << 20;
const MAX_NOTES: usize = 4_000_000;
const MAX_CLIPS: usize = 100_000;
const MAX_TRACKS: usize = 2_000;
const MAX_SCENES: usize = 1_000;
/// Nesting of tracks, clips and racks.
const MAX_DEPTH: usize = 24;
/// Elements of a timeline read, those in loops once for every pass.
const MAX_WORK: usize = 40_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    DawProject,
    Live,
    Xleth,
    Vegas,
}

/// The kind of a file this module opens, by its extension (a `.json` by what is in it).
pub fn kind(p: &Path) -> Option<Kind> {
    let e = p.extension()?.to_str()?.to_ascii_lowercase();
    match e.as_str() {
        "dawproject" => Some(Kind::DawProject),
        "als" => Some(Kind::Live),
        "veg" => Some(Kind::Vegas),
        "json" if xleth::is_project(p) => Some(Kind::Xleth),
        _ => None,
    }
}

/// A sound the project uses, decoded at the engine's rate.
#[derive(Clone)]
pub struct Media {
    pub buf: Arc<AudioBuf>,
    pub name: String,
    /// Where it is on disk (none: inside the archive).
    pub path: Option<PathBuf>,
    /// The rate the file has (0: only a part of it was read).
    pub rate: u32,
}

/// A project file, unpacked and decoded.
pub struct Loaded {
    pub kind: Kind,
    pub path: PathBuf,
    pub xml: String,
    pub audio: HashMap<String, Result<Media, String>>,
    /// Plugin states inside the archive, by name.
    pub states: HashMap<String, Vec<u8>>,
    /// Videos cut to the parts of them that are used, by name.
    pub videos: HashMap<String, PathBuf>,
    /// A VEGAS project (it is no text).
    veg: Option<Box<veg_sound::Opened>>,
}

/// Where a sound is.
enum Src {
    File(PathBuf),
    /// Some seconds of a file: from, and how many.
    Part(PathBuf, f64, f64),
    Zip(String),
    Missing,
}

pub fn parse(xml: &str) -> Result<roxmltree::Document<'_>> {
    // (no DTDs: they can expand without end)
    roxmltree::Document::parse_with_options(xml, roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: MAX_NODES, ..Default::default() }).context("the project's XML is damaged")
}

fn read_capped(r: impl Read, max: u64, what: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    r.take(max + 1).read_to_end(&mut out).with_context(|| format!("reading {what}"))?;
    if out.len() as u64 > max {
        bail!("{what} is too large");
    }
    Ok(out)
}

fn text(b: Vec<u8>) -> String {
    let s = String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    match s.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => s,
    }
}

type Zip = zip::ZipArchive<std::io::BufReader<std::fs::File>>;

fn open_zip(path: &Path) -> Result<Zip> {
    let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    zip::ZipArchive::new(std::io::BufReader::new(f)).context("not a DAWproject file (a ZIP archive)")
}

/// Unpack `path` and decode its sounds for an engine at `sr`; `progress` gets 0..1. `found`:
/// files to read in place of missing ones.
pub fn load(path: &Path, sr: u32, found: &Found, progress: &(dyn Fn(f32) + Sync)) -> Result<Loaded> {
    let kind = kind(path).ok_or_else(|| anyhow!("not a .dawproject, .als, .veg or XLETH project.json file"))?;
    if kind == Kind::Vegas {
        return load_vegas(path, sr, found, progress);
    }
    let mut states = HashMap::new();
    let xml = match kind {
        Kind::DawProject => {
            let mut z = open_zip(path)?;
            let xml = text(read_capped(z.by_name("project.xml").context("the archive has no project.xml")?, MAX_XML, "project.xml")?);
            let mut total = 0;
            for name in dawproject::state_files(&parse(&xml)?) {
                let Ok(e) = z.by_name(&name) else { continue };
                if let Ok(b) = read_capped(e, MAX_STATE, &name) {
                    total += b.len() as u64;
                    if total > 4 * MAX_STATE {
                        break;
                    }
                    states.insert(name, b);
                }
            }
            xml
        }
        Kind::Live => {
            let mut f = std::io::BufReader::new(std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?);
            let gz = std::io::BufRead::fill_buf(&mut f)?.starts_with(&[0x1f, 0x8b]);
            text(if gz { read_capped(flate2::read::MultiGzDecoder::new(f), MAX_XML, "the Live set") } else { read_capped(f, MAX_XML, "the Live set") }?)
        }
        Kind::Xleth => {
            let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
            text(read_capped(f, xleth::MAX_JSON, "project.json")?)
        }
        Kind::Vegas => bail!("a VEGAS project isn't text"),
    };
    let (sources, cuts): (Vec<(String, Src)>, Vec<xleth::Cut>) = match kind {
        Kind::DawProject => (dawproject::sounds(&parse(&xml)?, path), Vec::new()),
        Kind::Live => (als::sounds(&parse(&xml)?, path), Vec::new()),
        Kind::Xleth => xleth::media(&xleth::parse(&xml)?, path),
        Kind::Vegas => Default::default(),
    };
    let (done, used, n) = (AtomicUsize::new(0), AtomicU64::new(0), sources.len() + cuts.len());
    // (a few at a time: each worker holds a whole file)
    let pool = rayon::ThreadPoolBuilder::new().num_threads(std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 6)).build()?;
    let step = || progress((done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / n as f32);
    let videos = pool.install(|| {
        let made = cuts.into_par_iter().filter_map(|c| {
            let out = c.make(sr);
            step();
            Some((c.key, out?))
        });
        made.collect()
    });
    let audio = pool.install(|| decode_all(path, sources, sr, &used, &step));
    Ok(Loaded { kind, path: path.to_path_buf(), xml, audio, states, videos, veg: None })
}

fn decode_all(path: &Path, sources: Vec<(String, Src)>, sr: u32, used: &AtomicU64, step: &(dyn Fn() + Sync)) -> HashMap<String, Result<Media, String>> {
    let one = |(key, src)| {
        let mut b = Budget::new(used, MAX_AUDIO);
        let m = decode(path, src, sr, &mut b);
        b.keep(m.as_ref().map_or(0, |m| bytes(&m.buf)));
        step();
        (key, m)
    };
    sources.into_par_iter().map(one).collect()
}

fn load_vegas(path: &Path, sr: u32, found: &Found, progress: &(dyn Fn(f32) + Sync)) -> Result<Loaded> {
    let veg = veg::open(path)?;
    let here = |p: &PathBuf| found.paths.get(p).filter(|f| crate::platform::is_project_file(f)).cloned().or_else(|| veg::locate(path, p));
    let files: HashMap<PathBuf, PathBuf> = veg.files().into_keys().filter_map(|p| Some((p.clone(), here(&p)?))).collect();
    let mut o = veg_sound::Opened { veg, files, lens: HashMap::new() };
    let sources = veg_sound::sounds(&o);
    let videos: Vec<(PathBuf, PathBuf)> = o.files.iter().filter(|f| crate::video::is_video(f.1)).map(|(a, b)| (a.clone(), b.clone())).collect();
    let (done, used, n) = (AtomicUsize::new(0), AtomicU64::new(0), (sources.len() + videos.len()).max(1));
    let step = || progress((done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / n as f32);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 6)).build()?;
    o.lens = pool.install(|| {
        let long = |(name, file): (PathBuf, PathBuf)| {
            let secs = crate::video::media::probe(&file).ok().filter(|i| i.has_video).map(|i| i.duration);
            step();
            Some((name, Some(secs.filter(|s| *s > 0.0)?)))
        };
        videos.into_par_iter().filter_map(long).collect()
    });
    let audio = pool.install(|| decode_all(path, sources, sr, &used, &step));
    Ok(Loaded { kind: Kind::Vegas, path: path.to_path_buf(), xml: String::new(), audio, states: HashMap::new(), videos: HashMap::new(), veg: Some(Box::new(o)) })
}

fn bytes(b: &AudioBuf) -> u64 {
    b.len() as u64 * b.num_channels() as u64 * 4
}

fn decode(archive: &Path, src: Src, sr: u32, budget: &mut Budget) -> Result<Media, String> {
    let file_name = |p: &str| p.rsplit(['/', '\\']).next().unwrap_or(p).to_string();
    let (path, name, tmp) = match src {
        Src::File(p) => (p.clone(), file_name(&p.to_string_lossy()), None),
        Src::Zip(entry) => {
            let mut z = open_zip(archive).map_err(|e| format!("{e:#}"))?;
            let e = z.by_name(&entry).map_err(|_| "it isn't in the archive".to_string())?;
            let name = file_name(&entry);
            let ext: String = name.rsplit_once('.').map(|x| x.1).unwrap_or("wav").chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
            let tmp = crate::video::TempFile::new("karvus_import", &ext).map_err(|e| e.to_string())?;
            let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(&tmp.0).map_err(|e| e.to_string())?;
            let n = std::io::copy(&mut e.take(MAX_AUDIO), &mut f).map_err(|e| e.to_string())?;
            if n >= MAX_AUDIO {
                return Err("it is too large".into());
            }
            (tmp.0.clone(), name, Some(tmp))
        }
        Src::Part(p, from, secs) => return part(&p, from, secs, sr, budget),
        Src::Missing => return Err("file not found".into()),
    };
    let (buf, _, rate) = DawState::load_audio_from(&path, sr, Some(budget))?;
    Ok(Media { buf: one_side(buf), name, path: if tmp.is_some() { None } else { Some(path) }, rate })
}

/// The same sound on both sides needs only one.
fn one_side(buf: Arc<AudioBuf>) -> Arc<AudioBuf> {
    match &buf.channels[..] {
        [l, r] if l == r => Arc::new(AudioBuf::from_channels(vec![l.clone()], buf.sample_rate)),
        _ => buf,
    }
}

/// `secs` of a file's sound, without decoding the rest of it.
fn part(path: &Path, from: f64, secs: f64, sr: u32, budget: &mut Budget) -> Result<Media, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let bytes_at = |rate: u32| (secs * rate as f64) as u64 * 8;
    budget.take(bytes_at(48_000) + bytes_at(sr)).map_err(|e| format!("{e:#}"))?;
    let buf = match crate::video::media::extract_audio_range(path, from, secs, Default::default()) {
        Ok(b) => b,
        // (without ffmpeg: the whole file)
        Err(e) => match DawState::load_audio_within(path, sr, Some(budget)) {
            Ok((b, _)) => cut(&b, from, from + secs),
            Err(_) => return Err(format!("{e:#}")),
        },
    };
    let buf = if buf.sample_rate == sr {
        buf
    } else {
        let n = (buf.len() as f64 * sr as f64 / buf.sample_rate.max(1) as f64).round() as usize;
        AudioBuf::from_channels(buf.channels.iter().map(|c| crate::dsp::resample::resample_to_len(c, n, crate::dsp::resample::Interp::Sinc)).collect(), sr)
    };
    Ok(Media { buf: one_side(Arc::new(buf)), name, path: None, rate: 0 })
}

/// Build the project as the open one; returns what could not be brought over. The current
/// project is only replaced once the file has been understood.
pub fn import(d: &mut DawState, l: Loaded, db: Option<&mut PluginDb>) -> Result<Vec<String>> {
    /// What is in the file.
    enum Doc<'a> {
        Xml(roxmltree::Document<'a>),
        Json(Box<serde_json::Value>),
        Vegas(Box<veg_sound::Opened>),
    }
    let xml = l.xml;
    let doc = match (l.kind, l.veg) {
        (_, Some(v)) => Doc::Vegas(v),
        (Kind::Xleth, _) => Doc::Json(Box::new(xleth::parse(&xml)?)),
        _ => Doc::Xml(parse(&xml)?),
    };
    match (&doc, l.kind) {
        (Doc::Xml(x), Kind::DawProject) => dawproject::check(x)?,
        (Doc::Xml(x), _) => als::check(x)?,
        (Doc::Json(_) | Doc::Vegas(_), _) => {}
    }
    d.new_project();
    let old = std::mem::take(&mut d.project);
    d.bury_project(old);
    d.project.name = l.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    d.project.path = None;
    d.project.session.scenes.clear();
    let mut b = Builder { d, db, audio: l.audio, states: l.states, tempo: Tempo::default(), uses: Vec::new(), clips: 0, notes: 0, warnings: Vec::new(), missing: BTreeMap::new() };
    match (&doc, l.kind) {
        (Doc::Xml(x), Kind::DawProject) => dawproject::build(&mut b, x),
        (Doc::Xml(x), _) => als::build(&mut b, x),
        (Doc::Json(j), _) => xleth::build(&mut b, j, &l.path, l.videos),
        (Doc::Vegas(v), _) => vegas(&mut b, v),
    }
    Ok(b.finish())
}

fn vegas(b: &mut Builder, v: &veg_sound::Opened) {
    b.set_tempo(v.veg.bpm, (4, 4), Default::default());
    for (name, at, len) in &v.veg.markers {
        let mut mark = |t: f64, name: String| {
            let id = b.d.project.new_id();
            let beat = b.tempo.beat(t);
            if beat < MAX_BEATS {
                b.d.project.markers.push(super::project::Marker { id, beat, name: name.chars().filter(|c| !c.is_control()).take(120).collect() });
            }
        };
        mark(*at, name.clone());
        if *len > 0.0 {
            mark(at + len, format!("{name} (end)"));
        }
    }
    veg_sound::build(b, v);
    veg_picture::build(b, v);
    let all = v.veg.files();
    let gone = all.keys().filter(|p| !v.files.contains_key(*p)).count();
    if gone > 0 {
        b.warn(format!("{gone} of {} files aren't here: their clips are silent or empty. Save the project, and opening it asks for them again", all.len()));
    }
    if v.veg.cut {
        b.warn("the project is too large: a part of it was left out");
    }
}

/// `load` and `import` in one go (command line, tests).
pub fn open(d: &mut DawState, path: &Path, db: Option<&mut PluginDb>) -> Result<Vec<String>> {
    let l = load(path, d.engine.sample_rate(), &Found::default(), &|_| {})?;
    import(d, l, db)
}

/// Where the numbers inside a clip are in the song: content time `zero` plays at beat `o`.
#[derive(Clone, Copy, Debug)]
struct Frame {
    o: f64,
    zero: f64,
    /// Content times are seconds (else beats).
    secs: bool,
}

impl Frame {
    fn beat(&self, t: &Tempo, c: f64) -> f64 {
        if self.secs { t.beat(t.secs(self.o) + c - self.zero) } else { self.o + c - self.zero }
    }
    fn content(&self, t: &Tempo, beat: f64) -> f64 {
        if self.secs { t.dur(self.o, beat) + self.zero } else { beat - self.o + self.zero }
    }
}

/// The passes a clip makes over its content between two beats: where each one's content is,
/// and the part of the song it covers. Plays from `from`, and with a loop jumps back to its
/// start each time it reaches its end.
fn passes(t: &Tempo, start: f64, end: f64, from: f64, looped: Option<(f64, f64)>, secs: bool) -> Vec<(Frame, f64, f64)> {
    let first = Frame { o: start, zero: from, secs };
    let Some((ls, le)) = looped.filter(|(ls, le)| *le > *ls + 1e-6 && from < *le - 1e-9) else {
        return vec![(first, start, end)];
    };
    let mut out = Vec::new();
    let (mut f, mut at) = (first, start);
    while at < end - 1e-6 && out.len() < 20_000 {
        let to = f.beat(t, le);
        if to <= at + 1e-7 {
            break;
        }
        // (a sliver left by rounding is not another pass)
        let to = if end - to < 1e-5 { end } else { to.min(end) };
        out.push((f, at, to));
        at = to;
        f = Frame { o: to, zero: ls, secs };
    }
    out
}

/// How a sound is fitted to the song's time.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fit {
    /// Stretched, at `0` times its pitch.
    Pitch(f64),
    /// Played faster or slower, like tape.
    Tape,
}

/// An audio clip to place: `points` pair seconds after the clip's start with seconds into
/// the sound.
struct Use {
    track: u64,
    slot: Option<(usize, SlotSettings)>,
    sound: String,
    name: String,
    start: f64,
    len: f64,
    points: Vec<(f64, f64)>,
    fit: Fit,
    gain: f32,
    fade_in: f64,
    fade_out: f64,
    muted: bool,
}

/// The speed a line of points plays at (seconds of sound per second), or the points
/// themselves when it changes on the way.
#[derive(Debug, PartialEq)]
enum Speed {
    One(f64),
    Many(Vec<(f64, f64)>),
}

const SPEEDS: std::ops::RangeInclusive<f64> = 0.02..=50.0;

fn speed(p: &[(f64, f64)]) -> Speed {
    let (Some(a), Some(b)) = (p.first(), p.last()) else { return Speed::One(1.0) };
    let dur = b.0 - a.0;
    if dur <= 1e-6 {
        return Speed::One(1.0);
    }
    let r = (b.1 - a.1) / dur;
    if p.iter().all(|x| (a.1 + (x.0 - a.0) * r - x.1).abs() < 0.001) {
        return Speed::One(if ((r - 1.0) * dur).abs() < 0.001 { 1.0 } else { r.clamp(*SPEEDS.start(), *SPEEDS.end()) });
    }
    // pieces shorter than 15 ms, and points on the line of their neighbours, are dropped
    let mut out: Vec<(f64, f64)> = vec![*a];
    for (i, x) in p.iter().enumerate().skip(1) {
        let last = out[out.len() - 1];
        if i + 1 < p.len() {
            let n = p[i + 1];
            let on_line = last.1 + (n.1 - last.1) * (x.0 - last.0) / (n.0 - last.0).max(1e-9);
            if x.0 - last.0 < 0.015 || x.1 < last.1 || (on_line - x.1).abs() < 2e-4 {
                continue;
            }
        }
        out.push(*x);
    }
    Speed::Many(out)
}

/// `a..b` seconds of a sound, with silence where there is none.
fn cut(buf: &AudioBuf, a: f64, b: f64) -> AudioBuf {
    let sr = buf.sample_rate as f64;
    let (i, j) = ((a * sr).round() as i64, (b * sr).round() as i64);
    let len = buf.len() as i64;
    let (x, y) = (i.clamp(0, len), j.clamp(0, len));
    AudioBuf::from_channels(
        buf.channels
            .iter()
            .map(|c| {
                let mut v = vec![0.0; (x - i).max(0) as usize];
                v.extend_from_slice(&c[x as usize..y.max(x) as usize]);
                v.resize((j - i).max(1) as usize, 0.0);
                v
            })
            .collect(),
        buf.sample_rate,
    )
}

fn restretch(buf: &AudioBuf, rate: f64, fit: Fit) -> AudioBuf {
    use crate::dsp::stretch::{stretch, StretchAlgo, StretchParams};
    let n = (buf.len() as f64 / rate).round().max(1.0) as usize;
    let mut out = match fit {
        Fit::Tape => stretch(buf, 1.0 / rate, &StretchParams { algo: StretchAlgo::Resample, ..Default::default() }),
        Fit::Pitch(p) => crate::dsp::rubberband::process(buf, 1.0 / rate, p, &Default::default()),
    };
    out.resize(n);
    out
}

/// Play `points` of a sound (its speed changes at each one) into one buffer.
fn restretch_many(buf: &AudioBuf, points: &[(f64, f64)], fit: Fit) -> AudioBuf {
    /// Half of the crossfade between two speeds.
    const X: f64 = 0.004;
    let sr = buf.sample_rate as f64;
    let end = points.last().map_or(0.0, |p| p.0);
    let mut out = AudioBuf::new(buf.num_channels(), (end * sr).round().max(1.0) as usize, buf.sample_rate);
    let secs = buf.len() as f64 / sr;
    for (i, w) in points.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        if b.0 - a.0 <= 0.0 || b.1 <= 0.0 || a.1 >= secs {
            continue;
        }
        let rate = ((b.1 - a.1) / (b.0 - a.0)).clamp(*SPEEDS.start(), *SPEEDS.end());
        let (first, last) = (i == 0, i + 2 == points.len());
        // a little more on both sides, for the crossfades and the stretcher to settle
        let pad = 0.03;
        // only what this stretch of time plays, and where there is sound: a point can be anywhere
        let start = a.1 - pad * rate;
        let lo = start.max(-pad * rate);
        let hi = b.1.min(a.1 + (b.0 - a.0) * rate).min(secs) + pad * rate;
        let piece = restretch(&cut(buf, lo, hi), rate, fit);
        let pad = pad - (lo - start) / rate;
        let from = if first { a.0 } else { a.0 - X };
        let to = if last { b.0 } else { b.0 + X };
        let (i0, i1) = ((from * sr).round() as i64, (to * sr).round() as i64);
        for k in i0.max(0)..i1.min(out.len() as i64) {
            let t = k as f64 / sr;
            let fin = if first { 1.0 } else { ((t - from) / (2.0 * X)).clamp(0.0, 1.0) };
            let fout = if last { 1.0 } else { ((to - t) / (2.0 * X)).clamp(0.0, 1.0) };
            let j = ((t - a.0 + pad) * sr).round();
            if j < 0.0 {
                continue; // before the sound starts
            }
            let j = j as usize;
            for (o, p) in out.channels.iter_mut().zip(&piece.channels) {
                o[k as usize] += p.get(j).copied().unwrap_or(0.0) * (fin * fout) as f32;
            }
        }
    }
    out
}

/// A plugin a project asks for.
struct Want {
    format: Format,
    /// VST3 class id (hex) or CLAP id; empty when only the name is known.
    id: String,
    name: String,
}

/// The installed plugin that fits best: the same id, else the same name (in the format the
/// state was saved by, if there is one).
fn find_plugin(db: &mut PluginDb, w: &Want) -> Option<PluginRef> {
    let entries = db.entries();
    if !w.id.is_empty() {
        let same = |r: &PluginRef| match (w.format, &r.sub_id) {
            (Format::Vst3, Some(s)) => preset::vst3_id(s) == w.id,
            (Format::Clap, Some(s)) => *s == w.id,
            _ => false,
        };
        if let Some(e) = entries.iter().find(|e| e.r.format == w.format && same(&e.r)) {
            return Some(e.r.clone());
        }
    }
    let plain = |s: &str| s.trim().to_lowercase();
    let name = plain(&w.name);
    if name.is_empty() {
        return None;
    }
    let file = |r: &PluginRef| r.path.file_stem().map(|s| plain(&s.to_string_lossy())).unwrap_or_default();
    let hits = entries.iter().filter(|e| plain(&e.r.name) == name || (e.r.format == Format::Vst2 && file(&e.r) == name));
    hits.min_by_key(|e| (e.r.format != w.format, format_rank(e.r.format))).map(|e| e.r.clone())
}

struct Builder<'a> {
    d: &'a mut DawState,
    db: Option<&'a mut PluginDb>,
    audio: HashMap<String, Result<Media, String>>,
    states: HashMap<String, Vec<u8>>,
    tempo: Tempo,
    uses: Vec<Use>,
    clips: usize,
    notes: usize,
    warnings: Vec<String>,
    /// What could not be brought over, and how often.
    missing: BTreeMap<String, usize>,
}

impl Builder<'_> {
    fn warn(&mut self, s: impl Into<String>) {
        let s = s.into();
        if self.warnings.len() < 60 && !self.warnings.contains(&s) {
            self.warnings.push(s);
        }
    }
    fn lost(&mut self, what: impl Into<String>) {
        *self.missing.entry(what.into()).or_default() += 1;
    }

    /// Set the tempo and meters (bpm and signature at the start, and the changes).
    fn set_tempo(&mut self, bpm: f64, sig: (u32, u32), mut map: super::tempo::TempoMap) {
        let p = &mut self.d.project;
        p.bpm = if bpm.is_finite() { bpm.clamp(10.0, 999.0) } else { 120.0 };
        p.beats_per_bar = sig.0.clamp(1, 32);
        map.points.retain(|x| x.beat.is_finite() && x.beat < MAX_BEATS);
        map.sigs.retain(|x| x.beat.is_finite() && x.beat < MAX_BEATS);
        if sig.1 != 4 && !map.sigs.iter().any(|s| s.beat.abs() < 1e-9) {
            map.sigs.push(super::tempo::SigPoint { beat: 0.0, num: sig.0, den: sig.1 });
        }
        // (4/4 or 3/4 from the start is what `beats_per_bar` says)
        if sig.1 == 4 {
            map.sigs.retain(|s| s.beat > 1e-9 || s.den != 4);
        }
        map.normalise();
        p.tempo_map = map;
        self.tempo = p.tempo();
    }

    fn add_track(&mut self, kind: TrackKind, name: &str, rgb: Option<[u8; 3]>) -> Option<u64> {
        if self.d.project.tracks.len() >= MAX_TRACKS {
            self.lost("a track (too many)");
            return None;
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
        let id = self.d.project.add_track(kind, if name.is_empty() { "Track" } else { &name });
        if let (Some(c), Some(t)) = (rgb.map(near_color), self.d.project.track_mut(id)) {
            t.color = c;
        }
        Some(id)
    }

    fn scene(&mut self, name: &str) {
        let n = self.d.project.session.scenes.len() + 1;
        let name = if name.trim().is_empty() { format!("Scene {n}") } else { name.chars().take(80).collect() };
        self.d.project.session.scenes.push(super::session::SceneRow { name, ..Default::default() });
    }

    /// Put a clip on its track, or in its session slot.
    fn put(&mut self, track: u64, slot: Option<(usize, SlotSettings)>, mut clip: Clip) {
        if self.clips >= MAX_CLIPS {
            self.lost("a clip (too many)");
            return;
        }
        self.clips += 1;
        let Some(t) = self.d.project.track_mut(track) else { return };
        match slot {
            None => t.clips.push(clip),
            Some((row, s)) => {
                if row >= MAX_SCENES {
                    return;
                }
                clip.start = 0.0;
                if t.slots.len() <= row {
                    t.slots.resize_with(row + 1, || None);
                }
                t.slots[row] = Some(SlotClip { clip, s, auto: Vec::new() });
            }
        }
    }

    /// Place a clip of `notes` (in content time); passes over the same content share
    /// `pattern` (0: not made yet), so they are linked copies.
    #[allow(clippy::too_many_arguments)]
    fn midi(&mut self, track: u64, slot: Option<(usize, SlotSettings)>, name: &str, notes: &[Note], pattern: &mut u64, f: Frame, from: f64, to: f64, muted: bool) {
        if !(from.is_finite() && to.is_finite()) || to - from < 1e-6 || from >= MAX_BEATS {
            return;
        }
        if self.notes + notes.len() > MAX_NOTES {
            self.lost("a note clip (too many notes)");
            return;
        }
        self.notes += notes.len();
        let mut clip = Clip { id: self.d.project.new_id(), name: name.chars().take(120).collect(), start: from, len: to - from, muted, ..Default::default() };
        if f.secs {
            // notes in seconds: worked out in beats for this place in the song
            let t = &self.tempo;
            let beats = notes.iter().map(|n| {
                let a = f.beat(t, n.start);
                Note { start: a - from, len: (f.beat(t, n.start + n.len) - a).max(1e-3), ..n.clone() }
            });
            clip.data = ClipData::Midi(beats.filter(|n| n.start > -1e-6 && n.start < to - from).map(|n| Note { start: n.start.max(0.0), ..n }).collect());
            clip.pattern = self.d.project.new_id();
        } else {
            if *pattern == 0 {
                *pattern = self.d.project.new_id();
            }
            clip.pattern = *pattern;
            clip.offset = f.content(&self.tempo, from);
            if clip.offset.abs() < 1e-9 {
                clip.offset = 0.0;
            }
            clip.data = ClipData::Midi(notes.to_vec());
        }
        self.put(track, slot, clip);
    }

    /// An automation lane; a target that has one already gets these points added.
    fn lane(&mut self, target: Target, mut points: Vec<Point>) {
        points.retain(|p| p.beat.is_finite() && p.beat < MAX_BEATS && p.value.is_finite());
        if points.is_empty() {
            return;
        }
        let a = &mut self.d.project.automation;
        match a.lanes.iter_mut().find(|l| l.target == target) {
            Some(l) => l.points.append(&mut points),
            None => {
                let id = a.new_id();
                a.lanes.push(Lane { id, target, enabled: true, clips: Vec::new(), points });
            }
        }
        if let Some(l) = a.lanes.iter_mut().find(|l| l.target == target) {
            l.sort();
        }
    }

    /// Load the plugin a project asks for, with its state (or parameter values).
    fn plugin(&mut self, w: &Want, state: Option<&State>) -> Option<PluginSlot> {
        let name = if w.name.is_empty() { "a plugin without a name" } else { &w.name }.to_string();
        let Some(r) = self.db.as_deref_mut().and_then(|db| find_plugin(db, w)) else {
            self.lost(format!("{name} (not installed)"));
            return None;
        };
        let slot = match self.d.load_plugin(&r) {
            Ok(s) => s,
            Err(e) => {
                self.warn(format!("could not load {name}: {e}"));
                return None;
            }
        };
        let Some(state) = state else { return Some(slot) };
        let ok = {
            let mut p = slot.plugin.lock();
            match state {
                State::Vst3(comp, ctrl) if r.format == Format::Vst3 => {
                    let mut d = (comp.len() as u32).to_le_bytes().to_vec();
                    d.extend_from_slice(comp);
                    d.extend_from_slice(ctrl);
                    p.load_state(&d)
                }
                State::Vst2 { chunk, bank } if r.format == Format::Vst2 => if *bank { p.load_state(chunk) } else { p.load_program(chunk) },
                State::Clap(d) if r.format == Format::Clap => p.load_state(d),
                State::Values(v) if r.format == Format::Vst2 => {
                    let n = p.param_count();
                    v.iter().take(n).enumerate().for_each(|(i, v)| p.set_param(i, v.clamp(0.0, 1.0) as f64));
                    true
                }
                _ => false,
            }
        };
        if !ok {
            self.warn(format!("{name} opened with its default preset"));
        }
        Some(slot)
    }

    /// A Karvus device with some of its parameters set (by name).
    fn device(&mut self, id: &str, set: &[(String, f32)]) -> Option<PluginSlot> {
        let desc = builtin::find(id)?;
        let slot = self.d.load_plugin(&builtin::plugin_ref(&desc)).ok()?;
        if let Some(sh) = &slot.builtin {
            for (name, v) in set {
                if let Some(i) = param_index(desc, name) {
                    sh.set(i, *v);
                }
            }
        }
        Some(slot)
    }

    /// Add an instrument to a track's rack (in place of the empty sampler it starts with).
    fn add_instrument(&mut self, track: u64, kind: InstKind) -> Option<&mut InstSlot> {
        let id = self.d.project.new_id();
        let t = self.d.project.track_mut(track)?;
        if t.instruments.len() == 1 && t.instruments[0].sampler().is_some_and(|s| s.sample.is_none()) {
            t.instruments.clear();
        }
        t.instruments.push(InstSlot::new(id, kind));
        t.sel_inst = Some(t.instruments[0].id);
        t.instruments.last_mut()
    }

    /// Fit the audio clips to the song and place them, then tidy up.
    fn finish(mut self) -> Vec<String> {
        self.place_audio();
        for (k, m) in &self.audio {
            if let Err(e) = m {
                let name = k.rsplit(['/', '\\']).next().unwrap_or(k);
                if self.warnings.len() < 60 {
                    self.warnings.push(format!("no sound for {name}: {e}"));
                }
            }
        }
        if !self.missing.is_empty() {
            let list: Vec<String> = self.missing.iter().map(|(k, n)| if *n > 1 { format!("{k} ×{n}") } else { k.clone() }).collect();
            self.warnings.push(format!("not brought over: {}", list.join(", ")));
        }
        let d = self.d;
        while d.project.session.scenes.len() < 8 {
            let n = d.project.session.scenes.len() + 1;
            d.project.session.scenes.push(super::session::SceneRow { name: format!("Scene {n}"), ..Default::default() });
        }
        d.fit_slots();
        let p = &mut d.project;
        for t in &mut p.tracks {
            t.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
        p.markers.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        if p.loop_end <= p.loop_start {
            p.loop_start = 0.0;
            p.loop_end = p.song_end().max(4.0);
        }
        d.select_tracks(d.project.tracks.first().map(|t| t.id).into_iter().collect());
        d.selected_clip = None;
        d.clear_history();
        d.snap_dirty = true;
        d.forget_unused_video();
        self.warnings
    }

    fn place_audio(&mut self) {
        /// One stretched sound, shared by the clips that play it at the same speed.
        #[derive(PartialEq, Eq, Hash, Clone)]
        struct Key {
            sound: String,
            fit: (bool, u64),
            /// Speed (in millionths), or the points (in microseconds).
            points: Vec<(i64, i64)>,
        }
        struct Work {
            buf: Arc<AudioBuf>,
            fit: Fit,
            speed: Speed,
            from: f64,
            to: f64,
        }
        let micro = |x: f64| (x * 1e6).round() as i64;
        let mut work: HashMap<Key, Work> = HashMap::new();
        let mut uses = Vec::new();
        for u in std::mem::take(&mut self.uses) {
            let Some(Ok(m)) = self.audio.get(&u.sound) else { continue };
            let (m, secs) = (m.clone(), m.buf.len() as f64 / m.buf.sample_rate.max(1) as f64);
            let sp = speed(&u.points);
            let (a, b) = (u.points.first().map_or(0.0, |p| p.1), u.points.last().map_or(0.0, |p| p.1));
            if b <= 0.0 || a >= secs {
                continue;
            }
            let plain = matches!(u.fit, Fit::Tape) || matches!(u.fit, Fit::Pitch(p) if (p - 1.0).abs() < 1e-5);
            if plain && sp == Speed::One(1.0) {
                uses.push((u, m, None, a));
                continue;
            }
            let fit = match u.fit {
                Fit::Tape => (true, 0),
                Fit::Pitch(p) => (false, micro(p) as u64),
            };
            let points = match &sp {
                Speed::One(r) => vec![(micro(*r), 0)],
                Speed::Many(p) => p.iter().map(|p| (micro(p.0), micro(p.1))).collect(),
            };
            let key = Key { sound: u.sound.clone(), fit, points };
            let w = work.entry(key.clone()).or_insert(Work { buf: m.buf.clone(), fit: u.fit, speed: sp, from: a, to: b });
            w.from = w.from.min(a);
            w.to = w.to.max(b);
            uses.push((u, m, Some(key), a));
        }
        // speeds: the range the clips play, and a little around it
        for w in work.values_mut() {
            let secs = w.buf.len() as f64 / w.buf.sample_rate.max(1) as f64;
            w.from = (w.from - 0.1).clamp(0.0, secs);
            w.to = (w.to + 0.1).clamp(w.from, secs);
        }
        let used: AtomicU64 = AtomicU64::new(self.audio.values().flatten().map(|m| bytes(&m.buf)).sum());
        let made: HashMap<Key, Option<Arc<AudioBuf>>> = work
            .par_iter()
            .map(|(k, w)| {
                let secs = match &w.speed {
                    Speed::One(r) => (w.to - w.from) / r,
                    Speed::Many(p) => p.last().map_or(0.0, |p| p.0),
                };
                let need = (secs * w.buf.sample_rate as f64 * w.buf.num_channels() as f64 * 4.0) as u64;
                let mut b = Budget::new(&used, MAX_AUDIO);
                if b.take(need).is_err() {
                    return (k.clone(), None);
                }
                b.keep(need);
                let out = match &w.speed {
                    Speed::One(r) => restretch(&cut(&w.buf, w.from, w.to), *r, w.fit),
                    Speed::Many(p) => restretch_many(&w.buf, p, w.fit),
                };
                (k.clone(), Some(Arc::new(out)))
            })
            .collect();
        for (u, m, key, src) in uses {
            let sr = m.buf.sample_rate as f64;
            let (buf, mut at, path) = match &key {
                None => (m.buf.clone(), src, m.path.clone()),
                Some(k) => {
                    let (Some(Some(b)), Some(w)) = (made.get(k), work.get(k)) else {
                        self.lost("stretched audio (too much for memory)");
                        continue;
                    };
                    let at = match w.speed {
                        Speed::One(r) => (src - w.from) / r,
                        Speed::Many(_) => 0.0,
                    };
                    (b.clone(), at, None)
                }
            };
            let (mut start, mut len) = (u.start, u.len);
            if at < 0.0 {
                // it starts before the sound does
                let skip = self.tempo.add_secs(start, -at) - start;
                (start, len, at) = (start + skip, len - skip, 0.0);
            }
            let left = buf.len() as f64 / sr - at;
            if u.slot.is_none() {
                len = len.min(self.tempo.add_secs(start, left.max(0.0)) - start);
            }
            if len <= 1e-6 {
                continue;
            }
            let fade = |x: f64| Fade { len: if x.is_finite() { x.clamp(0.0, len) } else { 0.0 }, curve: 0.0 };
            let video = path.clone().filter(|p| crate::video::is_video(p));
            let clip = Clip {
                id: self.d.project.new_id(),
                name: if u.name.is_empty() { m.name.clone() } else { u.name.chars().take(120).collect() },
                start,
                len,
                muted: u.muted,
                data: ClipData::Audio(AudioClip { shift: Default::default(), buf, offset: (at * sr).round() as usize, gain: if u.gain.is_finite() { u.gain.clamp(0.0, 16.0) } else { 1.0 }, video, path, moves: Default::default(), video_at: Default::default(), fade_in: fade(u.fade_in), fade_out: fade(u.fade_out) }),
                ..Default::default()
            };
            self.put(u.track, u.slot, clip);
        }
    }

    /// Add an audio clip over beats `from..to`. `map` turns content time into seconds of the
    /// sound; `knots` are the content times where its speed changes.
    fn audio_use(&mut self, mut u: Use, f: Frame, map: &dyn Fn(f64) -> f64, knots: &[f64]) {
        let (from, to) = (u.start, u.start + u.len);
        if !(from.is_finite() && to.is_finite()) || u.len < 1e-6 || from >= MAX_BEATS || self.uses.len() >= MAX_CLIPS {
            return;
        }
        let t = &self.tempo;
        let (a, b) = (f.content(t, from), f.content(t, to));
        let mut at: Vec<f64> = vec![a, b];
        // (the points are sorted: only those this pass plays)
        let i = knots.partition_point(|k| *k <= a + 1e-9);
        at.extend(knots[i..].iter().take_while(|k| **k < b - 1e-9).take(20_000));
        if !f.secs {
            // the song's own tempo changes bend it too
            let mut prev = 0.0;
            for p in &self.d.project.tempo_map.points {
                let mut add = |beat: f64| {
                    if beat > from + 1e-9 && beat < to - 1e-9 {
                        at.push(f.content(t, beat));
                    }
                };
                add(p.beat);
                if p.ramp && p.beat > from && prev < to {
                    let n = ((p.beat - prev) * 2.0).ceil().clamp(1.0, 2000.0);
                    (1..n as usize).for_each(|k| add(prev + (p.beat - prev) * k as f64 / n));
                }
                prev = p.beat;
            }
        }
        at.sort_by(f64::total_cmp);
        at.dedup_by(|b, a| (*b - *a).abs() < 1e-9);
        u.points = at.iter().map(|c| (t.dur(from, f.beat(t, *c)), map(*c))).collect();
        if u.points.iter().all(|p| p.0.is_finite() && p.1.is_finite()) {
            self.uses.push(u);
        }
    }
}

/// A line through points (sorted by `.0`), going on at the slope of its ends.
fn line_at(p: &[(f64, f64)], x: f64) -> f64 {
    match p {
        [] => x,
        [a] => a.1 + x - a.0,
        _ => {
            let i = p.partition_point(|a| a.0 <= x).clamp(1, p.len() - 1);
            let (a, b) = (p[i - 1], p[i]);
            if b.0 - a.0 < 1e-9 { a.1 } else { a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0) }
        }
    }
}

fn param_index(d: &builtin::Desc, name: &str) -> Option<usize> {
    d.params.iter().position(|p| p.name == name)
}

/// The theme's track colour nearest to `rgb`.
fn near_color(rgb: [u8; 3]) -> usize {
    let far = |i: &usize| {
        let c = crate::ui::daw::track_color(*i);
        [c.r(), c.g(), c.b()].iter().zip(rgb).map(|(a, b)| (*a as i32 - b as i32).pow(2)).sum::<i32>()
    };
    (0..crate::ui::daw::TRACK_COLOR_COUNT).min_by_key(far).unwrap_or(0)
}

/// `#rrggbb` (or `#rrggbbaa`).
fn rgb(s: &str) -> Option<[u8; 3]> {
    let h = preset::hex_bytes(s.trim().strip_prefix('#')?)?;
    Some([*h.first()?, *h.get(1)?, *h.get(2)?])
}

/// A project file being unpacked and decoded in the background.
pub struct OpenJob {
    pub path: PathBuf,
    pub progress: Arc<AtomicU64>,
    rx: std::sync::mpsc::Receiver<Result<Loaded>>,
}

impl OpenJob {
    pub fn start(path: &Path, sr: u32, found: Found) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let progress = Arc::new(AtomicU64::new(0));
        let (p, pr) = (path.to_path_buf(), progress.clone());
        std::thread::spawn(move || {
            let _ = tx.send(load(&p, sr, &found, &|x| pr.store((x * 1000.0) as u64, Ordering::Relaxed)));
        });
        Self { path: path.to_path_buf(), progress, rx }
    }
    /// The result, once it is there.
    pub fn poll(&self) -> Option<Result<Loaded>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err(anyhow!("reading the file failed"))),
        }
    }
}

/// What an import made, for the command line.
pub fn describe(d: &DawState) -> String {
    use std::fmt::Write;
    let p = &d.project;
    let mut o = String::new();
    for (id, depth) in p.tree(false) {
        let Some(t) = p.track(id) else { continue };
        let slots: Vec<String> = t.instruments.iter().map(|s| s.name()).chain(t.fx.iter().map(|f| f.name.clone())).collect();
        let notes: usize = t.clips.iter().map(|c| if let ClipData::Midi(n) = &c.data { n.len() } else { 0 }).sum();
        let session = t.slots.iter().flatten().count();
        let _ = writeln!(o, "{:w$}{:<32} {:?} {:.2} {} clips, {notes} notes, {session} in the session  {slots:?}", "", t.name, t.kind, t.volume, t.clips.len(), w = depth * 2);
    }
    let _ = writeln!(o, "{} bpm, {}/4, {} beats, {} markers, {} automation lanes", p.bpm, p.beats_per_bar, p.song_end(), p.markers.len(), p.automation.lanes.len());
    o
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn loops_make_passes() {
        let t = Tempo::default();
        // plays from 1 to the loop's end, then the loop over and over
        let p = passes(&t, 10.0, 19.0, 1.0, Some((0.0, 4.0)), false);
        let at: Vec<(f64, f64, f64)> = p.iter().map(|(f, a, b)| (*a, *b, f.content(&t, *a))).collect();
        assert_eq!(at, vec![(10.0, 13.0, 1.0), (13.0, 17.0, 0.0), (17.0, 19.0, 0.0)]);
        // past its loop: no loop
        assert_eq!(passes(&t, 0.0, 8.0, 5.0, Some((0.0, 4.0)), false).len(), 1);
        // in seconds, at 120 bpm: a 1 s loop is two beats
        assert_eq!(passes(&t, 0.0, 8.0, 0.0, Some((0.0, 1.0)), true).len(), 4);
        // a tiny loop can't run away
        assert!(passes(&t, 0.0, 1e9, 0.0, Some((0.0, 1e-5)), false).len() <= 20_000);
    }

    #[test]
    fn speeds() {
        assert_eq!(speed(&[(0.0, 1.0), (2.0, 3.0)]), Speed::One(1.0));
        assert_eq!(speed(&[(0.0, 0.0), (1.0, 2.0), (2.0, 4.0)]), Speed::One(2.0));
        assert_eq!(speed(&[(0.0, 0.0), (1.0, 1.0), (1.5, 1.5), (2.0, 4.0)]), Speed::Many(vec![(0.0, 0.0), (1.5, 1.5), (2.0, 4.0)]));
        assert_eq!(line_at(&[(0.0, 0.0), (1.0, 2.0)], 2.0), 4.0);
        assert_eq!(line_at(&[(0.0, 0.0), (1.0, 2.0)], -1.0), -2.0);
    }

    /// Two speeds in one clip: clicks land where the points say, and the pitch stays.
    /// Points far outside the sound ask for no memory, and what plays stays where it was.
    #[test]
    fn far_points_cost_nothing() {
        let sr = 48_000;
        let b = AudioBuf::from_channels(vec![(0..sr).map(|i| (i as f32 * 0.05).sin()).collect()], sr as u32);
        let t = std::time::Instant::now();
        // (from an hour before the sound to days after it)
        let out = restretch_many(&b, &[(0.0, -3600.0), (72.0, 0.0), (73.0, 1.0), (74.0, 1e12)], Fit::Tape);
        assert!(t.elapsed().as_secs() < 5 && out.len() == 74 * sr);
        let loud = |a: usize, e: usize| out.channels[0][a..e].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(loud(0, 71 * sr) == 0.0 && loud(72 * sr + 4800, 73 * sr - 4800) > 0.9 && loud(73 * sr + 4800, 74 * sr) == 0.0);
    }

    #[test]
    fn decoding_stays_in_its_budget() {
        let tmp = crate::video::TempFile::new("karvus_budget", "wav").unwrap();
        let save = |b: &AudioBuf| crate::audio::save_wav(&tmp.0, b, crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
        save(&AudioBuf::from_channels(vec![vec![0.0; 50_000]], 48_000));
        let used = AtomicU64::new(100);
        let load = |sr, max| {
            let mut b = Budget::new(&used, max);
            let r = DawState::load_audio_within(&tmp.0, sr, Some(&mut b)).map(|r| r.0.len());
            (r, used.load(Ordering::Relaxed))
        };
        assert_eq!(load(48_000, 300_000), (Ok(50_000), 200_100));
        assert!(load(48_000, 150_000).0.is_err());
        // (the resampled copy counts too)
        assert!(load(96_000, 300_000).0.is_err());
        assert_eq!(used.load(Ordering::Relaxed), 100, "all given back");
        save(&AudioBuf::from_channels(vec![vec![0.0; 1000]], 1));
        assert!(load(48_000, 1 << 40).0.unwrap_err().contains("sample rate"));
    }

    #[test]
    fn warped_audio_lands_on_its_points() {
        let sr = 48_000;
        let mut x = vec![0.0f32; 3 * sr];
        for t in [0.5, 1.0, 2.0] {
            let i = (t * sr as f64) as usize;
            for k in 0..400 {
                x[i + k] = (k as f32 * 0.4).sin() * (1.0 - k as f32 / 400.0);
            }
        }
        let b = AudioBuf::from_channels(vec![x], sr as u32);
        let out = restretch_many(&b, &[(0.0, 0.0), (1.0, 1.0), (3.0, 2.0), (3.5, 3.0)], Fit::Tape);
        assert_eq!(out.len(), (3.5 * sr as f64) as usize);
        let loud = |from: f64, to: f64| {
            let c = &out.channels[0][(from * sr as f64) as usize..(to * sr as f64) as usize];
            c.iter().map(|v| v.abs()).fold(0.0, f32::max)
        };
        assert!(loud(0.49, 0.52) > 0.5 && loud(0.99, 1.05) > 0.5 && loud(2.98, 3.02) > 0.4);
        assert!(loud(0.1, 0.4) < 0.01 && loud(1.1, 2.9) < 0.01);
    }
}
