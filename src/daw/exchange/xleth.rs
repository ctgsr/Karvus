//! XLETH projects: a folder with a `project.json` beside its media.
//!
//! What it says about time: positions are ticks (960 to a beat), and a clip's `regionOffset` is
//! ticks of its *source*, before it is stretched. Regions are parts of a source file; a region
//! may have a sound of its own (`swappedAudioPath`) that starts where the region does. A track
//! of clips becomes an audio track; a track of patterns an instrument track, with a sampler
//! that has a sub-sampler for each region it plays. The picture is in `xleth_picture`, the
//! effects in `xleth_fx`.
//!
//! Everything in the file is untrusted: numbers are checked and clamped where they are read
//! (`num`, `int`), paths only ever looked up (`Finder`).

use super::*;
use crate::daw::automation::VOL_MAX;
use crate::daw::clipmove::ClipMoves;
use crate::daw::project::VideoAt;
use crate::daw::sampler::{LoopMode, SamplerSettings, MAX_SUBS};
use crate::daw::voicemod::{Edge, Shape, TimeMode, SCRATCH_MAX_RATE};
use crate::daw::voicing::{GlideMode, StretchMode, MAX_STRETCH, MIN_STRETCH};
use crate::dsp::pitch::PitchAlgo;
use crate::video::timemap::{bake, bake_path, Seg, TimeMap};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

pub(super) const MAX_JSON: u64 = 256 << 20;
const TICKS: f64 = 960.0;
/// Regions read, and the longest one (seconds).
const MAX_REGIONS: usize = 20_000;
const MAX_REGION_SECS: f64 = 3.0 * 3600.0;
/// The most samples in the project bin, and how long those may be that no clip or pattern plays
/// (seconds: each, and together).
const MAX_SAMPLES: usize = 2000;
const IDLE_SECS: (f64, f64) = (120.0, 3600.0);
/// Regions up to this long get a video of their own, cut out of the source (seconds).
const CUT_SECS: f64 = 60.0;
/// Layers of a sampler.
const MAX_LAYERS: usize = 16;

/// Is this JSON file such a project? (The key is the last one or near the start.)
pub(super) fn is_project(p: &Path) -> bool {
    use std::io::{Seek, SeekFrom};
    const PART: u64 = 4096;
    let look = || -> std::io::Result<bool> {
        let mut f = std::fs::File::open(p)?;
        let len = f.metadata()?.len();
        let mut b = Vec::new();
        (&mut f).take(PART).read_to_end(&mut b)?;
        f.seek(SeekFrom::Start(len.saturating_sub(PART)))?;
        f.take(PART).read_to_end(&mut b)?;
        Ok(b.windows(15).any(|w| w == b"\"xleth_version\""))
    };
    look().unwrap_or(false)
}

pub(super) fn parse(json: &str) -> Result<Value> {
    let j: Value = serde_json::from_str(json).context("the project's JSON is damaged")?;
    if j.get("xleth_version").is_none() || !j.get("tracks").is_some_and(Value::is_array) {
        bail!("not an XLETH project");
    }
    Ok(j)
}

// ------------------------------------------------------------------ reading

/// A finite number, or `or`.
pub(super) fn num(j: &Value, key: &str, or: f64) -> f64 {
    j.get(key).and_then(Value::as_f64).filter(|v| v.is_finite() && v.abs() < 1e12).unwrap_or(or)
}
pub(super) fn int(j: &Value, key: &str) -> Option<i64> {
    j.get(key).and_then(Value::as_i64)
}
pub(super) fn yes(j: &Value, key: &str) -> bool {
    j.get(key).and_then(Value::as_bool).unwrap_or(false)
}
pub(super) fn word<'a>(j: &'a Value, key: &str) -> &'a str {
    j.get(key).and_then(Value::as_str).unwrap_or("")
}
pub(super) fn list<'a>(j: &'a Value, key: &str) -> &'a [Value] {
    j.get(key).and_then(Value::as_array).map_or(&[], |a| a)
}
pub(super) fn beats(j: &Value, key: &str) -> f64 {
    num(j, key, 0.0) / TICKS
}

/// Things with an `id`, by it.
fn by_id<'a>(j: &'a Value, key: &str, most: usize) -> HashMap<i64, &'a Value> {
    list(j, key).iter().take(most).filter_map(|x| Some((int(x, "id")?, x))).collect()
}

/// Finds the files a project names: where it says, else by name in its folders (projects move
/// between computers, and hold paths of the one they were made on).
struct Finder {
    dir: PathBuf,
}

impl Finder {
    fn new(project: &Path) -> Self {
        Self { dir: project.parent().map(Path::to_path_buf).unwrap_or_default() }
    }
    fn find(&self, said: &str) -> Option<PathBuf> {
        use crate::platform::is_project_file;
        use std::path::Component;
        if said.is_empty() || said.len() > 4096 || said.contains('\0') {
            return None;
        }
        let plain = said.replace('\\', "/");
        let rel = Path::new(&plain);
        let inside = !plain.contains(':') && rel.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if inside {
            let p = self.dir.join(rel);
            if is_project_file(&p) {
                return Some(p);
            }
        }
        let whole = Path::new(said);
        if whole.is_absolute() && is_project_file(whole) {
            return Some(whole.to_path_buf());
        }
        let name = plain.rsplit('/').next().filter(|n| !n.is_empty() && *n != ".." && *n != "." && !n.contains(':'))?;
        ["media", "swapped", "slots", "."].iter().map(|d| self.dir.join(d).join(name)).find(|p| is_project_file(p))
    }
}

/// A region's own time in its source, in seconds: from, and how long.
fn span(r: &Value) -> Option<(f64, f64)> {
    let (a, b) = (num(r, "startTime", 0.0).max(0.0), num(r, "endTime", 0.0));
    (b - a > 1e-4).then(|| (a, (b - a).min(MAX_REGION_SECS)))
}

/// The regions the song plays: those of clips, and those of patterns.
fn used(j: &Value) -> (BTreeSet<i64>, BTreeSet<i64>) {
    let of = |key: &str| list(j, key).iter().filter_map(|c| int(c, "regionId")).collect();
    (of("clips"), of("patterns"))
}

fn sound_key(region: i64, layer: usize, name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control() && *c != '/' && *c != '\\').take(80).collect();
    format!("{region}.{layer}/{name}")
}

/// The parts nothing plays that come into the project bin: short ones, while there is room.
fn idle(j: &Value, regions: &HashMap<i64, &Value>, played: &BTreeSet<i64>) -> Vec<i64> {
    let (mut room, mut out) = (IDLE_SECS.1, Vec::new());
    for id in list(j, "regions").iter().take(MAX_REGIONS).filter_map(|r| int(r, "id")) {
        let Some((_, secs)) = regions.get(&id).and_then(|r| span(r)).filter(|s| s.1 <= IDLE_SECS.0.min(room)) else { continue };
        if out.len() < MAX_SAMPLES && !played.contains(&id) && !out.contains(&id) {
            room -= secs;
            out.push(id);
        }
    }
    out
}

/// The project bin's category of a region.
fn category(r: &Value) -> String {
    let l = match word(r, "label") {
        "Custom" => word(r, "customLabelName"),
        "HiHat" => "Hi-hat",
        l => l,
    };
    l.chars().filter(|c| !c.is_control()).take(40).collect::<String>().trim().into()
}

/// The regions as samples of the project bin, with their categories. Clips and samplers that
/// play one as it is stay with it.
fn bin(b: &mut Builder, s: &Song) {
    for r in list(s.j, "regions").iter().take(MAX_REGIONS) {
        if b.d.project.samples.len() >= MAX_SAMPLES {
            b.lost("a sample for the project bin (too many)");
            return;
        }
        let Some(id) = int(r, "id") else { continue };
        let Some(Ok(m)) = b.audio.get(&sound_key(id, 0, word(r, "name"))) else { continue };
        let buf = m.buf.clone();
        // (silent ones would only be in the way)
        if crate::daw::samples::sounding(&buf).is_none() || b.d.project.sample_of(&buf).is_some() {
            continue;
        }
        let label = category(r);
        let name: String = word(r, "name").chars().filter(|c| !c.is_control()).take(120).collect();
        let name = if name.trim().is_empty() { b.d.project.next_sample_name(&label) } else { name };
        let from = int(r, "sourceId").and_then(|x| s.sources.get(&x)).filter(|_| !yes(r, "hasSwappedAudio")).and_then(|x| s.find.find(word(x, "filePath"))).zip(span(r));
        let from = from.map(|(path, (start, len))| crate::daw::samples::Source { path, start, len, hear: Default::default() });
        // (60 is what it says when nobody has set one)
        let note = list(r, "slots").first().map_or(60.0, |x| num(x, "rootNote", 60.0)).round();
        let root = (label == "Pitch" && note != 60.0 && (0.0..=127.0).contains(&note)).then_some((note as u8, 0.0));
        let video = s.video(r).filter(|v| v.1 == 0.0).map(|v| v.0);
        let id = b.d.project.new_id();
        b.d.project.samples.push(crate::daw::samples::Sample { id, name, label, buf, video, root, from });
    }
}

/// A part of a video to cut out.
pub(super) struct Cut {
    pub key: String,
    src: PathBuf,
    from: f64,
    secs: f64,
}

impl Cut {
    /// Make it (or find the one made before).
    pub fn make(&self, sr: u32) -> Option<PathBuf> {
        let map = TimeMap { segs: vec![Seg { len: (self.secs * sr as f64).round() as usize, src: Some((self.from, self.from + self.secs)) }] };
        let out = bake_path(&self.src, &map, sr);
        if !out.exists() {
            if let Err(e) = bake(&self.src, &map, sr, &out) {
                crate::log::say!("import", "a video could not be cut: {e:#}");
                return None;
            }
        }
        Some(out)
    }
}

/// The video a region shows, and where in it the region starts.
fn region_video(f: &Finder, r: &Value, sources: &HashMap<i64, &Value>) -> Option<(PathBuf, f64)> {
    let own = |p: PathBuf| crate::video::is_video(&p).then_some(p);
    if yes(r, "hasSwappedVideo") {
        if let Some(p) = f.find(word(r, "swappedVideoPath")).and_then(own) {
            return Some((p, 0.0));
        }
    }
    let s = sources.get(&int(r, "sourceId")?)?;
    if !yes(s, "hasVideo") {
        return None;
    }
    Some((f.find(word(s, "filePath")).and_then(own)?, span(r)?.0))
}

/// The sounds the song uses, and the parts of videos.
pub(super) fn media(j: &Value, path: &Path) -> (Vec<(String, Src)>, Vec<Cut>) {
    let f = Finder::new(path);
    let (sources, regions) = (by_id(j, "sources", MAX_REGIONS), by_id(j, "regions", MAX_REGIONS));
    let (clips, patterns) = used(j);
    let (mut out, mut cuts, mut seen) = (Vec::new(), Vec::<Cut>::new(), HashSet::new());
    let played: BTreeSet<i64> = clips.union(&patterns).copied().collect();
    let idle = idle(j, &regions, &played);
    for id in played.iter().chain(&idle) {
        let Some(r) = regions.get(id) else { continue };
        let name = word(r, "name");
        let own = if yes(r, "hasSwappedAudio") { f.find(word(r, "swappedAudioPath")) } else { None };
        let src = match (own, int(r, "sourceId").and_then(|s| sources.get(&s)), span(r)) {
            (Some(p), ..) => Src::File(p),
            (None, Some(s), Some((from, secs))) => f.find(word(s, "filePath")).map_or(Src::Missing, |p| Src::Part(p, from, secs)),
            _ => Src::Missing,
        };
        // (nobody misses what nothing plays)
        if matches!(src, Src::Missing) && !played.contains(id) {
            continue;
        }
        out.push((sound_key(*id, 0, name), src));
        if patterns.contains(id) {
            for (i, s) in list(r, "slots").iter().enumerate().take(MAX_LAYERS).skip(1) {
                let p = word(s, "audioFilePath");
                if !p.is_empty() {
                    out.push((sound_key(*id, i, name), f.find(p).map_or(Src::Missing, Src::File)));
                }
            }
        }
        let Some(((src, from), (_, secs))) = region_video(&f, r, &sources).zip(span(r)) else { continue };
        // (a long one would take a while: its clips show the source itself)
        if (secs <= CUT_SECS || patterns.contains(id)) && seen.insert((src.clone(), from.to_bits(), secs.to_bits())) {
            cuts.push(Cut { key: cut_key(&src, from, secs), src, from, secs });
        }
    }
    (out, cuts)
}

fn cut_key(src: &Path, from: f64, secs: f64) -> String {
    format!("{from} {secs} {}", src.display())
}

// ------------------------------------------------------------------ building

/// What the parts of the import share.
pub(super) struct Song<'a> {
    pub j: &'a Value,
    /// XLETH's tracks in their order, the copies that only show a picture too.
    pub tracks: Vec<&'a Value>,
    /// Their tracks here, by id.
    pub ids: HashMap<i64, u64>,
    pub regions: HashMap<i64, &'a Value>,
    sources: HashMap<i64, &'a Value>,
    find: Finder,
    videos: HashMap<String, PathBuf>,
}

impl Song<'_> {
    /// The video of a region, and where in it the region starts.
    fn video(&self, r: &Value) -> Option<(PathBuf, f64)> {
        let (src, from) = region_video(&self.find, r, &self.sources)?;
        let (_, secs) = span(r)?;
        Some(match self.videos.get(&cut_key(&src, from, secs)) {
            Some(p) => (p.clone(), 0.0),
            None => (src, from),
        })
    }
}

/// `volume` and `pan` for our balance from a level and a constant-power pan (-3 dB in the
/// middle).
fn balance(volume: f64, pan: f64) -> (f32, f32) {
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
    let (l, r) = (a.cos(), a.sin());
    let top = l.max(r);
    let pan = if (l - r).abs() < 1e-9 { 0.0 } else if r > l { 1.0 - l / top } else { r / top - 1.0 };
    ((volume.clamp(0.0, 4.0) * top).min(VOL_MAX as f64) as f32, pan as f32)
}

pub(super) fn build(b: &mut Builder, j: &Value, path: &Path, videos: HashMap<String, PathBuf>) {
    let sig = list(j, "time_signature");
    let part = |i: usize| sig.get(i).and_then(Value::as_u64).filter(|v| (1..=64).contains(v)).unwrap_or(4) as u32;
    b.set_tempo(num(j, "bpm", 140.0), (part(0), part(1)), Default::default());
    let name = word(j, "project_name");
    if !name.is_empty() {
        b.d.project.name = name.chars().filter(|c| !c.is_control()).take(120).collect();
    } else if let Some(n) = path.parent().and_then(Path::file_name) {
        b.d.project.name = n.to_string_lossy().to_string();
    }
    b.d.project.master_volume = num(j, "masterVolume", 1.0).clamp(0.0, VOL_MAX as f64) as f32;
    let mut tracks: Vec<&Value> = list(j, "tracks").iter().take(MAX_TRACKS).filter(|t| int(t, "id").is_some()).collect();
    tracks.sort_by_key(|t| int(t, "order").unwrap_or(0));
    let mut s = Song { j, tracks, ids: HashMap::new(), regions: by_id(j, "regions", MAX_REGIONS), sources: by_id(j, "sources", MAX_REGIONS), find: Finder::new(path), videos };
    let inner = make_tracks(b, &mut s);
    route(b, &s);
    clips(b, &s, &inner);
    patterns(b, &s, &inner);
    bin(b, &s);
    super::xleth_fx::build(b, &s);
    super::xleth_picture::build(b, &s, &inner);
    for k in ["automationLanes", "automationClips"] {
        for _ in list(j, k).iter().take(1000) {
            b.lost("an automation lane");
        }
    }
}

/// A copy of a track that only shows it again: its picture is a cell of the scene.
pub(super) fn copy_of(t: &Value) -> Option<i64> {
    int(t, "cloneOf").filter(|c| *c >= 0)
}

/// Make the tracks. Those others play into become groups; one with clips of its own gets a
/// track inside for them (returned: where the clips of each go).
fn make_tracks(b: &mut Builder, s: &mut Song) -> HashMap<i64, u64> {
    let j = s.j;
    let real: Vec<&Value> = s.tracks.iter().copied().filter(|t| copy_of(t).is_none()).collect();
    let to = |t: &Value| t.get("outputRoute").and_then(|r| int(r, "targetTrackId")).filter(|x| *x >= 0);
    let buses: HashSet<i64> = real.iter().flat_map(|t| to(t).into_iter().chain(list(t, "sends").iter().filter_map(|x| int(x, "targetTrackId")))).collect();
    let playing: HashSet<i64> = ["clips", "patternBlocks"].iter().flat_map(|k| list(j, k)).filter_map(|c| int(c, "trackId")).collect();
    let mut inner = HashMap::new();
    for t in real {
        let id = int(t, "id").unwrap_or(0);
        let bus = buses.contains(&id);
        let kind = if word(t, "type") == "Pattern" { TrackKind::Instrument } else { TrackKind::Audio };
        let color = if word(t, "trackColorMode") == "custom" { rgb(word(t, "trackColorCustom")) } else { None };
        let Some(n) = b.add_track(if bus { TrackKind::Group } else { kind }, word(t, "name"), color) else { return inner };
        s.ids.insert(id, n);
        let (volume, pan) = balance(num(t, "volume", 1.0), num(t, "pan", 0.0));
        if let Some(x) = b.d.project.track_mut(n) {
            (x.volume, x.pan) = (volume, pan);
            (x.mute, x.solo, x.video_only) = (yes(t, "muted"), yes(t, "solo"), yes(t, "visualOnly"));
        }
        inner.insert(id, n);
        if bus && playing.contains(&id) {
            if let Some(own) = b.add_track(kind, word(t, "name"), color) {
                b.d.project.set_parent(own, Some(n));
                inner.insert(id, own);
            }
        }
    }
    inner
}

/// Outputs into buses, and sends.
fn route(b: &mut Builder, s: &Song) {
    for t in &s.tracks {
        let Some(&me) = int(t, "id").and_then(|i| s.ids.get(&i)) else { continue };
        if let Some(to) = t.get("outputRoute").and_then(|r| int(r, "targetTrackId")).filter(|x| *x >= 0) {
            if !s.ids.get(&to).is_some_and(|g| b.d.project.set_parent(me, Some(*g))) {
                b.lost("a track's output");
            }
        }
        for x in list(t, "sends").iter().take(64) {
            let Some(&to) = int(x, "targetTrackId").and_then(|i| s.ids.get(&i)).filter(|g| **g != me) else {
                b.lost("a send");
                continue;
            };
            let id = b.d.project.new_id();
            let amount = num(x, "gain", 1.0).clamp(0.0, VOL_MAX as f64) as f32;
            if let Some(tr) = b.d.project.track_mut(me) {
                tr.sends.push(crate::daw::project::TrackSend { id, to, amount, pre: yes(x, "preFader"), enabled: x.get("enabled").and_then(Value::as_bool).unwrap_or(true) });
            }
        }
    }
}

// ------------------------------------------------------------------ clips

/// How a clip's sound is made out of its region's: clips alike share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Made {
    region: i64,
    /// Times as long, and at this many cents (in millionths, in thousandths).
    longer: i64,
    cents: i64,
    keep_throat: bool,
    back: bool,
}

impl Made {
    fn plain(&self) -> bool {
        self.longer == 1_000_000 && self.cents == 0 && !self.back
    }
    fn make(&self, buf: &AudioBuf) -> AudioBuf {
        let mut o = crate::dsp::rubberband::RbOptions::default();
        o.preserve_formants = self.keep_throat;
        let mut out = if self.longer == 1_000_000 && self.cents == 0 { buf.clone() } else { crate::dsp::rubberband::process(buf, self.longer as f64 / 1e6, 2f64.powf(self.cents as f64 / 1_200_000.0), &o) };
        if self.back {
            out.channels.iter_mut().for_each(|c| c.reverse());
        }
        out
    }
}

/// The vibrato and scratch of a clip.
fn moves(b: &mut Builder, c: &Value) -> ClipMoves {
    let mut m = ClipMoves::default();
    let Some(j) = c.get("modulation").filter(|m| yes(m, "enabled")) else { return m };
    if let Some(v) = j.get("vibrato").filter(|v| yes(v, "enabled")) {
        m.vibrato.on = true;
        m.vibrato.depth_cents = num(v, "depthCents", 0.0).clamp(-4800.0, 4800.0);
        m.vibrato.rate_hz = num(v, "rateHz", 5.0).clamp(0.0, 200.0);
        m.vibrato.phase = num(v, "phaseOffset", 0.0).rem_euclid(1.0);
        if word(v, "rateMode") != "freeHz" {
            m.vibrato.sync_beats = match word(v, "syncDivision") {
                "whole" => 4.0,
                "half" => 2.0,
                "quarter" => 1.0,
                "sixteenth" => 0.25,
                "thirtySecond" => 0.125,
                "quarterTriplet" => 2.0 / 3.0,
                "eighthTriplet" => 1.0 / 3.0,
                "sixteenthTriplet" => 1.0 / 6.0,
                "quarterDotted" => 1.5,
                "eighthDotted" => 0.75,
                "sixteenthDotted" => 0.375,
                _ => 0.5,
            };
        }
        m.vibrato.shape = match word(v, "shape") {
            "triangle" => Shape::Triangle,
            "sawUp" => Shape::SawUp,
            "sawDown" => Shape::SawDown,
            "square" => Shape::Square,
            "custom" => {
                b.lost("a drawn vibrato shape");
                Shape::Sine
            }
            _ => Shape::Sine,
        };
    }
    if let Some(v) = j.get("scratch").filter(|v| yes(v, "enabled") && !list(v, "curve").is_empty()) {
        m.scratch.on = true;
        m.scratch.time = match word(v, "timeMode") {
            "clipPercent" => TimeMode::Note,
            "beats" => TimeMode::Beats,
            _ => TimeMode::Seconds,
        };
        m.scratch.edge = match word(v, "edgeMode") {
            "wrap" | "loop" => Edge::Wrap,
            "pingPong" | "pingpong" | "mirror" => Edge::PingPong,
            _ => Edge::Silence,
        };
        m.scratch.points = list(v, "curve").iter().take(4096).map(|p| (num(p, "time", 0.0).clamp(0.0, 1e6), num(p, "rateMultiplier", 1.0).clamp(-SCRATCH_MAX_RATE, SCRATCH_MAX_RATE))).collect();
        m.scratch.sort();
    }
    if j.get("video").is_some_and(|v| yes(v, "vibratoSwirlEnabled") || yes(v, "scratchWaveEnabled")) {
        b.lost("the picture's swirl or wave of a clip with vibrato or a scratch");
    }
    m
}

fn clips(b: &mut Builder, s: &Song, tracks: &HashMap<i64, u64>) {
    /// A clip whose sound is on the way.
    struct Ready<'a> {
        c: &'a Value,
        r: &'a Value,
        track: u64,
        key: String,
        made: Made,
        ratio: f64,
    }
    let mut all = Vec::new();
    for c in list(s.j, "clips").iter().take(MAX_CLIPS) {
        let Some(track) = int(c, "trackId").and_then(|t| tracks.get(&t)).copied().filter(|t| b.d.project.track(*t).is_some_and(|t| t.kind == TrackKind::Audio)) else {
            b.lost("a clip without a track for it");
            continue;
        };
        let Some((id, r)) = int(c, "regionId").and_then(|i| Some((i, *s.regions.get(&i)?))) else {
            b.lost("a clip without its region");
            continue;
        };
        let ratio = Some(num(c, "stretchRatio", 1.0)).filter(|r| *r > 0.0).unwrap_or(1.0).clamp(0.02, 50.0);
        let cents = (num(c, "pitchOffset", 0.0) * 100.0 + num(c, "pitchOffsetCents", 0.0)).clamp(-6000.0, 6000.0);
        let made = Made { region: id, longer: (ratio * 1e6).round() as i64, cents: (cents * 1000.0).round() as i64, keep_throat: cents != 0.0 && yes(c, "formantPreserve"), back: yes(c, "reversed") };
        all.push(Ready { c, r, track, key: sound_key(id, 0, word(r, "name")), made, ratio });
    }
    // the sounds that differ from their region's, side by side
    let mut wanted: HashMap<Made, Arc<AudioBuf>> = HashMap::new();
    for x in all.iter().filter(|x| !x.made.plain()) {
        if let Some(Ok(m)) = b.audio.get(&x.key) {
            wanted.entry(x.made).or_insert_with(|| m.buf.clone());
        }
    }
    let used = AtomicU64::new(b.audio.values().flatten().map(|m| bytes(&m.buf)).sum());
    let made: HashMap<Made, Option<Arc<AudioBuf>>> = wanted
        .into_par_iter()
        .map(|(k, buf)| {
            let need = (bytes(&buf) as f64 * k.longer as f64 / 1e6) as u64;
            let mut g = Budget::new(&used, MAX_AUDIO);
            let out = g.take(need).is_ok().then(|| {
                g.keep(need);
                Arc::new(k.make(&buf))
            });
            (k, out)
        })
        .collect();
    let bpm = b.d.project.bpm;
    for Ready { c, r, track, key, made: how, ratio } in all {
        let Some(Ok(m)) = b.audio.get(&key) else { continue };
        let m = m.clone();
        let buf = if how.plain() {
            m.buf.clone()
        } else {
            match made.get(&how) {
                Some(Some(x)) => x.clone(),
                _ => {
                    b.lost("a stretched clip (too much for memory)");
                    continue;
                }
            }
        };
        let (start, len) = (beats(c, "positionTicks"), beats(c, "durationTicks"));
        if !(0.0..MAX_BEATS).contains(&start) || len < 1e-6 {
            continue;
        }
        let len = len.min(MAX_BEATS - start);
        let sr = buf.sample_rate.max(1) as f64;
        // where in its region it starts: its syllable, and what is cut off
        let syl = int(c, "syllableIndex").and_then(|i| list(r, "syllables").get(usize::try_from(i).ok()?)).map_or(0.0, |x| num(x, "startTime", 0.0));
        let from = (syl + beats(c, "regionOffsetTicks") * 60.0 / bpm).max(0.0) * ratio;
        let total = buf.len() as f64 / sr;
        if from >= total {
            continue;
        }
        // backwards it plays the same part of the sound, from its end
        let secs = b.tempo.dur(start, start + len);
        let at = if how.back { (total - from - secs).max(0.0) } else { from };
        let (video, video_at) = match s.video(r) {
            Some((p, zero)) => {
                let end = if how.back { total / ratio } else { 0.0 };
                (Some(p), VideoAt { secs: zero + end, back: how.back, speed: 1.0 / ratio })
            }
            None => (None, VideoAt::default()),
        };
        let fade = |k: &str| Fade { len: (num(c, k, 0.0) / 100.0).clamp(0.0, 1.0) * len, curve: 0.0 };
        let clip = Clip {
            id: b.d.project.new_id(),
            name: word(r, "name").chars().filter(|c| !c.is_control()).take(120).collect(),
            start,
            len,
            data: ClipData::Audio(AudioClip {
                shift: Default::default(),
                buf,
                offset: (at * sr).round() as usize,
                gain: num(c, "velocity", 1.0).clamp(0.0, 16.0) as f32,
                path: if how.plain() { m.path.clone() } else { None },
                video,
                video_at,
                moves: moves(b, c),
                fade_in: fade("fadeInPercent"),
                fade_out: fade("fadeOutPercent"),
            }),
            ..Default::default()
        };
        b.put(track, None, clip);
    }
}

// ------------------------------------------------------------------ patterns

/// The most sounds one sampler switches between.
const MOST: usize = MAX_SUBS + 1;

fn patterns(b: &mut Builder, s: &Song, tracks: &HashMap<i64, u64>) {
    let by = by_id(s.j, "patterns", MAX_CLIPS);
    let mut blocks: Vec<(u64, &Value, &Value)> = Vec::new();
    // which regions each track plays, in the order they come
    let mut units: HashMap<u64, Vec<i64>> = HashMap::new();
    for x in list(s.j, "patternBlocks").iter().take(MAX_CLIPS) {
        let Some(track) = int(x, "trackId").and_then(|t| tracks.get(&t)).copied().filter(|t| b.d.project.track(*t).is_some_and(|t| t.kind == TrackKind::Instrument)) else {
            b.lost("a pattern without a track for it");
            continue;
        };
        let Some(p) = int(x, "patternId").and_then(|i| by.get(&i)) else {
            b.lost("a pattern that isn't in the file");
            continue;
        };
        let u = units.entry(track).or_default();
        if let Some(r) = int(p, "regionId").filter(|r| s.regions.contains_key(r) && !u.contains(r)) {
            if u.len() < MOST {
                u.push(r);
            } else {
                b.lost("a pattern's sound (too many on one track)");
            }
        }
        blocks.push((track, x, p));
    }
    let mut order: Vec<_> = units.iter().collect();
    order.sort();
    for (track, regions) in order {
        rack(b, s, *track, regions);
    }
    let mut linked: HashMap<(u64, i64), u64> = HashMap::new();
    let mut notes_of: HashMap<(u64, i64), Vec<Note>> = HashMap::new();
    for (track, x, p) in blocks {
        let id = int(p, "id").unwrap_or(0);
        let sub = units.get(&track).and_then(|u| u.iter().position(|r| Some(*r) == int(p, "regionId"))).unwrap_or(0) as u8;
        let notes = notes_of.entry((track, id)).or_insert_with(|| {
            let mut out = Vec::new();
            for n in list(p, "notes").iter().take(MAX_NOTES) {
                if yes(n, "isSlide") {
                    b.lost("a slide note (it only moves the picture)");
                    continue;
                }
                let (start, len) = (beats(n, "positionTicks"), beats(n, "durationTicks"));
                if (0.0..MAX_BEATS).contains(&start) && len > 0.0 {
                    let vel = (num(n, "velocity", 1.0) * 127.0).round().clamp(1.0, 127.0) as u8;
                    out.push(Note { start, len: len.min(MAX_BEATS), key: num(n, "pitch", 60.0).round().clamp(0.0, 127.0) as u8, vel, sub, ..Default::default() });
                }
            }
            out.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
            out
        });
        let (start, len, offset) = (beats(x, "positionTicks"), beats(x, "durationTicks"), beats(x, "offsetTicks").max(0.0));
        if !(0.0..MAX_BEATS).contains(&start) || len <= 0.0 {
            continue;
        }
        let end = (start + len).min(MAX_BEATS);
        let round = beats(p, "lengthTicks");
        let name = word(p, "name");
        let pattern = linked.entry((track, id)).or_default();
        let looped = yes(x, "loopEnabled") && round > 1e-3;
        let (from, again) = if looped { (offset % round, Some((0.0, round))) } else { (offset, None) };
        for (f, a, z) in passes(&b.tempo, start, end, from, again, false) {
            b.midi(track, None, name, notes, pattern, f, a, z, false);
        }
    }
}

/// The part of a layer's file that sounds, in frames of the prepared sound.
struct Part {
    from: f64,
    to: f64,
    all: f64,
}

/// A track's instruments: a rack slot for each layer, with a sub-sampler for each region.
fn rack(b: &mut Builder, s: &Song, track: u64, regions: &[i64]) {
    let sr = b.d.engine.sample_rate();
    let layers = regions.iter().filter_map(|r| s.regions.get(r)).map(|r| list(r, "slots").len().clamp(1, MAX_LAYERS)).max().unwrap_or(1);
    let empty = Value::Null;
    for layer in 0..layers {
        let mut sampler = Box::<crate::daw::project::Sampler>::default();
        sampler.subs.resize_with(regions.len() - 1, Default::default);
        let mut heard = false;
        let mut set: Vec<(usize, SamplerSettings, Arc<AudioBuf>, String, Option<PathBuf>)> = Vec::new();
        for (u, id) in regions.iter().enumerate() {
            let Some(r) = s.regions.get(id) else { continue };
            let slots = list(r, "slots");
            let slot = slots.get(layer).unwrap_or(&empty);
            let solo = slots.iter().any(|x| yes(x, "solo"));
            let silent = (layer > 0 && slot.is_null()) || yes(slot, "mute") || (solo && !yes(slot, "solo"));
            let own = b.audio.get(&sound_key(*id, layer, word(r, "name"))).and_then(|m| m.as_ref().ok()).cloned();
            let Some(m) = own.filter(|_| !silent) else {
                // (a unit without a sample would play the main one)
                set.push((u, SamplerSettings::default(), Arc::new(AudioBuf::new(1, 64, sr)), "(silent)".into(), None));
                continue;
            };
            heard = true;
            let (st, buf) = settings(b, s, r, slot, &m);
            let same = Arc::ptr_eq(&buf, &m.buf);
            set.push((u, st, buf, word(r, "name").chars().take(80).collect(), m.path.filter(|_| same)));
        }
        if !heard && layer > 0 {
            continue;
        }
        let Some(sid) = b.add_instrument(track, InstKind::Sampler(sampler)).map(|i| i.id) else { return };
        for (u, st, buf, name, path) in set {
            b.d.load_sample_into_sub(track, sid, u, buf, &name, path, None);
            // one layer shows the picture
            let video = if layer == 0 { regions.get(u).and_then(|r| s.regions.get(r)).and_then(|r| s.video(r)).filter(|v| v.1 == 0.0).map(|v| v.0) } else { None };
            let Some(i) = b.d.project.track_mut(track).and_then(|t| t.instruments.iter_mut().find(|i| i.id == sid)) else { return };
            if u == 0 {
                i.video = video;
            } else if let Some(x) = i.sampler_mut().and_then(|x| x.subs.get_mut(u - 1)) {
                x.video = video;
            }
            if let Some(x) = i.sampler_mut().and_then(|x| x.unit_mut(u)) {
                x.settings = st;
            }
        }
    }
}

/// How a layer of a region plays, and its sound (changed only by what no setting does).
fn settings(b: &mut Builder, song: &Song, r: &Value, slot: &Value, m: &Media) -> (SamplerSettings, Arc<AudioBuf>) {
    let mut s = SamplerSettings::default();
    // ---- the sound
    let mut buf = m.buf.clone();
    let shift = num(slot, "prepShiftCents", 0.0).clamp(-4800.0, 4800.0);
    if shift.abs() > 0.01 {
        buf = Arc::new(crate::dsp::rubberband::process(&buf, 1.0, 2f64.powf(shift / 1200.0), &Default::default()));
    }
    let (dc, full, flip) = (yes(slot, "dcOffsetRemoved"), yes(slot, "normalized"), yes(slot, "polarityReversed"));
    if dc || full || flip {
        let mut x = (*buf).clone();
        if dc {
            for c in &mut x.channels {
                let mean = c.iter().sum::<f32>() / c.len().max(1) as f32;
                c.iter_mut().for_each(|v| *v -= mean);
            }
        }
        let peak = x.channels.iter().flatten().fold(0.0f32, |m, v| m.max(v.abs()));
        let g = if full && peak > 1e-9 { 1.0 / peak } else { 1.0 } * if flip { -1.0 } else { 1.0 };
        x.channels.iter_mut().flatten().for_each(|v| *v *= g);
        buf = Arc::new(x);
    }
    let longer = num(slot, "prepStretch", 1.0).clamp(MIN_STRETCH, MAX_STRETCH);
    if (longer - 1.0).abs() > 1e-4 {
        s.stretch.mode = StretchMode::Amount;
        s.stretch.amount = longer;
    }
    // ---- pitch
    let up = num(slot, "octave", 0.0) * 12.0 + num(slot, "semitone", 0.0) + num(slot, "coarse", 0.0) + num(slot, "fine", 0.0) / 100.0;
    s.root = num(slot, "rootNote", 60.0) - up.clamp(-96.0, 96.0);
    let engine = int(slot, "pitchEngine").unwrap_or(0);
    s.pitch.algo = if engine == 0 { PitchAlgo::Resample } else { PitchAlgo::RubberBand };
    s.pitch.stretch.rb.preserve_formants = matches!(engine, 6 | 8);
    if engine != 0 && int(slot, "longNoteMode") == Some(1) {
        b.lost("stretching a sample to long notes");
    }
    // ---- the part that sounds, in frames of the stretched sound (at the file's own rate)
    let rate = if m.rate > 0 { m.rate as f64 } else { num(song.j, "sample_rate", 48_000.0).clamp(8000.0, 384_000.0) };
    let secs = buf.len() as f64 / buf.sample_rate.max(1) as f64;
    let all = (secs * rate * longer).max(1.0);
    let from = num(slot, "smpStart", 0.0).clamp(0.0, all - 1.0);
    let n = num(slot, "smpLength", 0.0);
    let p = Part { from, to: if n > 0.0 { (from + n).min(all) } else { all }, all };
    (s.start, s.end) = (p.from / p.all, p.to / p.all);
    s.reverse = yes(slot, "reversed");
    if s.reverse {
        (s.start, s.end) = (1.0 - s.end, 1.0 - s.start);
    }
    let len = (p.to - p.from).max(1.0);
    // ---- loop
    let held = yes(r, "crossfadeEnabled");
    s.one_shot = !held;
    let to = Some(num(slot, "loopEnd", 0.0)).filter(|e| *e > 0.0).unwrap_or(p.all).min(p.to);
    let start = num(slot, "loopStart", 0.0).clamp(p.from, p.to);
    if held && yes(slot, "loopEnabled") && to - start > 1.0 {
        let back = int(slot, "loopMode").unwrap_or(0) != 0;
        // its loop comes back in after the fade; ours fades into what is before the start
        let fade = if back { 0.0 } else { num(slot, "crossfadeSamples", 0.0).clamp(0.0, (to - start) * 0.5) };
        let start = start + fade;
        s.loop_mode = if back { LoopMode::PingPong } else { LoopMode::Forward };
        (s.loop_start, s.loop_end) = (((start - p.from) / len).clamp(0.0, 1.0), ((to - p.from) / len).clamp(0.0, 1.0));
        s.loop_fade = (fade / (to - start).max(1.0)).clamp(0.0, 0.5);
        s.loop_exit = yes(slot, "exitLoopOnRelease");
    }
    let share = |k: &str| (num(slot, k, 0.0).max(0.0) * 0.001 * rate / len).clamp(0.0, 1.0);
    (s.fade_in, s.fade_out) = (share("fadeInMs"), share("fadeOutMs"));
    s.declick_ms = num(slot, "declickMs", 1.5).clamp(0.0, 50.0);
    // ---- level
    s.volume_db = (20.0 * num(slot, "volume", 1.0).max(1e-4).log10()).clamp(-60.0, 24.0);
    s.pan = num(slot, "pan", 0.0).clamp(-1.0, 1.0);
    s.vel_sens = 1.0;
    // ---- its envelope
    (s.attack_ms, s.hold_ms, s.decay_ms, s.sustain, s.release_ms) = (0.0, 0.0, 0.0, 1.0, 0.0);
    let md = r.get("modulation").unwrap_or(&Value::Null);
    if let Some(e) = list(md, "envs").first() {
        let sync = yes(e, "tempoSync");
        let spb = 60_000.0 / b.d.project.bpm;
        let time = |k: &str| {
            let t = e.get(k).unwrap_or(&Value::Null);
            let ms = if sync {
                let whole = [0.0, 128.0, 64.0, 32.0, 16.0, 8.0, 4.0, 2.0, 1.0, 0.5, 0.25, 0.125, 0.0625, 0.03125, 0.015625];
                let n = int(t, "noteValue").and_then(|i| whole.get(usize::try_from(i).ok()?)).copied().unwrap_or(0.0);
                n * spb * if yes(t, "triplet") { 2.0 / 3.0 } else { 1.0 } * if yes(t, "dotted") { 1.5 } else { 1.0 }
            } else {
                num(t, "ms", 0.0)
            };
            ms.clamp(0.0, 60_000.0)
        };
        (s.attack_ms, s.hold_ms, s.decay_ms, s.release_ms) = (time("attack"), time("hold"), time("decay"), time("release"));
        s.sustain = (num(e, "sustainPct", 100.0) / 100.0).clamp(0.0, 1.0);
        if time("delay") > 0.0 {
            b.lost("an envelope's delay");
        }
    }
    if !list(md, "routes").is_empty() {
        b.lost("a sampler's modulation");
    }
    if list(slot, "mangleChain").iter().any(|x| !yes(x, "bypass")) {
        b.lost("a sampler's distortions");
    }
    if yes(r, "arpEnabled") {
        b.lost("a sampler's arpeggiator");
    }
    // ---- voices
    s.mono = yes(r, "monoEnabled");
    s.legato = yes(r, "legatoEnabled");
    s.max_voices = num(r, "voiceCount", 32.0).clamp(1.0, 64.0) as usize;
    if yes(r, "portamentoEnabled") {
        s.glide_mode = GlideMode::Always;
        s.glide_ms = num(r, "portamentoTimeMs", 100.0).clamp(0.0, 10_000.0);
    } else {
        s.glide_mode = GlideMode::Off;
    }
    s.sync_interp();
    (s, buf)
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn levels_keep_their_sides() {
        for (v, p) in [(1.0, 0.0), (0.5, -1.0), (0.8, 0.3), (0.9, 1.0), (1.2, -0.4)] {
            let (g, b) = balance(v, p);
            let (l, r) = ((g * (1.0 - b).min(1.0)) as f64, (g * (1.0 + b).min(1.0)) as f64);
            let a = (p + 1.0) * std::f64::consts::FRAC_PI_4;
            assert!((l - v * a.cos()).abs() < 1e-5 && (r - v * a.sin()).abs() < 1e-5, "{v} {p}: {l} {r}");
        }
    }

    /// Only files of the project's own folders, or ones that are really where it says.
    #[test]
    fn files_are_only_looked_up() {
        let d = std::env::temp_dir().join(format!("karvus_xleth_find_{}", std::process::id()));
        std::fs::create_dir_all(d.join("p/media")).unwrap();
        std::fs::write(d.join("p/media/a b.wav"), "x").unwrap();
        std::fs::write(d.join("secret.wav"), "x").unwrap();
        let f = Finder::new(&d.join("p/project.json"));
        let at = Some(d.join("p/media/a b.wav"));
        for s in ["media/a b.wav", "media\\a b.wav", "C:\\Users\\Someone\\x\\media\\a b.wav", "../elsewhere/a b.wav"] {
            assert_eq!(f.find(s), at, "{s}");
        }
        for s in ["../secret.wav", "media/../../secret.wav", "", "..", "media/", "x\0y", "\\\\host\\share\\none.wav"] {
            assert_eq!(f.find(s), None, "{s}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
