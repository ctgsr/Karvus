//! Effects that have to see a whole clip before they can work: Warp Stabilizer, Object Matte and
//! Roto Brush. What they learn is worked out in the background from the clip's own frames, kept
//! in the cache (it can be made again), and found by a hash of all it depends on. Until it is
//! there the clip is shown without the effect; renders wait for it.

use super::film::{FilmClip, FilmItem, FilmSnap, Pic};
use super::fx::{VideoFx, VideoFxType};
use super::fxlib::{self, At, LibId};
use super::media::VideoCache;
use super::snap::VideoSnap;
use anyhow::{anyhow, bail, Result};
use effectcraft_effects::{self as ec, object_matte, roto, Buf, Image};
use effectcraft_keyframe::Value;
use effectcraft_track::roto::rle;
use effectcraft_track::stabilize::{AnalyzeOpts, Analyzer};
use effectcraft_track::Frame;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

/// Change this when the results change.
const VERSION: u32 = 1;
/// Frames of the longest clip.
const MAX_FRAMES: i64 = 20_000;
/// What the cache may take.
const MAX_DISK: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Steady,
    Object,
    Roto,
}

pub fn kind(fx: &VideoFx) -> Option<Kind> {
    let VideoFxType::Lib(id) = fx.kind else { return None };
    of(id)
}

fn of(id: LibId) -> Option<Kind> {
    match id.get()?.spec.id {
        "ec.distort.warpstabilizer" => Some(Kind::Steady),
        "ec.matte.objectmatte" => Some(Kind::Object),
        "ec.matte.rotobrush" => Some(Kind::Roto),
        _ => None,
    }
}

/// What was learnt.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Study {
    /// EffectCraft's analysis, for a picture of this size.
    Steady { size: [f64; 2], analysis: String },
    /// How much of each pixel stays, for each frame (none: it wasn't found there).
    Mattes { size: [usize; 2], frames: Vec<String> },
    #[serde(skip)]
    Failed(String),
}

/// An effect of a clip in the snapshot, and what its study is found by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Need {
    pub fx: u64,
    /// Of the frames alone, and of all of it.
    pub input: u64,
    pub key: u64,
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

/// What the effects of a clip need. Where the clip is in the picture and in the song changes
/// nothing (so moving it doesn't start over), what is in its box does.
pub fn needs(c: &FilmClip, t: &crate::daw::tempo::Tempo, p: &crate::daw::project::Project) -> Vec<Need> {
    if !matches!(c.kind, super::film::FilmKind::Media(_) | super::film::FilmKind::Comp { .. }) || c.fx.iter().all(|f| !f.enabled || kind(f).is_none()) {
        return vec![];
    }
    let mut v = serde_json::to_value(c).unwrap_or_default();
    let outside = ["x", "y", "scale", "rotate", "opacity"];
    let mut moving = false;
    if let Some(o) = v.as_object_mut() {
        for k in outside.iter().chain(&["id", "name", "start", "blend", "fade_in", "fade_out", "sound", "sound_on", "sounds", "bend_sound", "hear", "has_audio", "matte", "enabled", "fx", "len", "since"]) {
            o.remove(*k);
        }
        for k in ["keys", "formulas"] {
            if let Some(m) = o.get_mut(k).and_then(|m| m.as_object_mut()) {
                m.retain(|p, _| !outside.contains(&p.as_str()));
                moving |= k == "formulas" && !m.is_empty();
            }
        }
        if let Some(h) = o.get_mut("hits").and_then(|h| h.as_array_mut()) {
            h.retain(|h| !h["prop"].as_str().is_some_and(|p| outside.contains(&p)));
            moving |= !h.is_empty();
        }
    }
    moving |= c.fx.iter().any(|f| !f.formulas.is_empty());
    // (beats turn into seconds along the way)
    let secs: Vec<i64> = (1..=8).map(|i| (t.dur(c.start, c.start + c.len * i as f64 / 8.0) * 1e4).round() as i64).collect();
    let mut text = format!("{VERSION} {v} {secs:?} {} {}x{}", p.video.fps, p.video.width, p.video.height);
    if moving {
        text += &format!(" at {}", c.start);
    }
    if let Some(m) = c.path().and_then(|p| crate::platform::stat(p).ok()) {
        text += &format!(" {} {:?}", m.len(), m.modified().ok());
    }
    if let super::film::FilmKind::Comp { .. } = c.kind {
        text += &serde_json::to_string(&p.video.film.comps).unwrap_or_default();
    }
    let mut out = Vec::new();
    for f in c.fx.iter().filter(|f| f.enabled) {
        // (its place in the chain and its keyframes count, its number doesn't)
        let own = serde_json::to_string(&VideoFx { id: 0, ..f.clone() }).unwrap_or_default();
        if let Some(k) = kind(f) {
            let own = match k {
                // it looks at the same frames whatever its settings
                Kind::Steady => format!("{}", f.index("Detailed Analysis").map_or(0.0, |i| f.p(i))),
                _ => own.clone(),
            };
            out.push(Need { fx: f.id, input: fnv(&text), key: fnv(&format!("{text}|{k:?}|{own}")) });
        }
        text += &own;
    }
    out
}

fn store() -> &'static Mutex<HashMap<u64, Option<Arc<Study>>>> {
    static S: OnceLock<Mutex<HashMap<u64, Option<Arc<Study>>>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

pub fn dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("karvus-test-studies-{}", std::process::id()));
    }
    crate::platform::cache_base().join("karvus").join("studies")
}

/// What is known already.
pub fn get(key: u64) -> Option<Arc<Study>> {
    let mut m = store().lock();
    if let Some(s) = m.get(&key) {
        return s.clone();
    }
    let s = std::fs::read(dir().join(format!("{key:016x}.json"))).ok().and_then(|b| serde_json::from_slice::<Study>(&b).ok()).map(Arc::new);
    m.insert(key, s.clone());
    s
}

fn keep(key: u64, s: Study) {
    if !matches!(s, Study::Failed(_)) {
        let d = dir();
        let tmp = d.join(format!("{key:016x}.part"));
        if std::fs::create_dir_all(&d).is_ok() && serde_json::to_vec(&s).is_ok_and(|b| std::fs::write(&tmp, b).is_ok()) {
            let _ = std::fs::rename(&tmp, d.join(format!("{key:016x}.json")));
        }
        // the oldest make room
        let mut all: Vec<_> = std::fs::read_dir(&d).into_iter().flatten().flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.metadata().ok()?.len(), e.path()))).collect();
        all.sort();
        let mut n: u64 = all.iter().map(|f| f.1).sum();
        for f in all {
            if n <= MAX_DISK {
                break;
            }
            n -= f.1;
            let _ = std::fs::remove_file(f.2);
        }
    }
    let mut m = store().lock();
    if m.len() > 64 {
        m.clear();
    }
    m.insert(key, Some(Arc::new(s)));
}

/// A clip's own frames, exact ones, at a size good for looking at them.
pub struct Shots<'a> {
    snap: &'a VideoSnap,
    item: &'a FilmItem,
    sources: HashMap<PathBuf, Arc<super::media::Source>>,
    pub fps: f64,
    pub n: i64,
    pub size: [f64; 2],
}

impl Drop for Shots<'_> {
    fn drop(&mut self) {
        self.sources.values().for_each(|s| s.stop());
    }
}

impl<'a> Shots<'a> {
    /// `snap` holds the one clip (`alone`); its longer side becomes `long`.
    pub fn new(snap: &'a VideoSnap, long: f64) -> Result<Self> {
        let item = snap.film.as_ref().and_then(|f| f.items.first()).ok_or_else(|| anyhow!("no clip"))?;
        let fps = snap.fps.max(1) as f64;
        let n = ((item.end - item.start) * fps - 1e-6).ceil() as i64;
        if !(1..=MAX_FRAMES).contains(&n) {
            bail!("the clip is too long to look at: cut it into parts");
        }
        let r = item.motion.place(item.start, snap.tempo.beat(item.start), snap.width as f32, snap.height as f32).0;
        let aspect = ((r[2] - r[0]) / (r[3] - r[1]).max(1e-3)) as f64;
        let (w, h) = if aspect >= 1.0 { (long, long / aspect) } else { (long * aspect, long) };
        let size = [w.round().max(16.0), h.round().max(16.0)];
        let cache = VideoCache::default();
        let sources = snap.paths().into_iter().map(|p| {
            let s = cache.get_exact(&p, 1080.min(size[1] as u32 * 2), fps);
            (p, s)
        }).collect();
        let s = Self { snap, item, sources, fps, n, size };
        for (p, x) in &s.sources {
            if let Some(e) = x.wait() {
                bail!("{}: {e}", super::source_label(p));
            }
        }
        Ok(s)
    }
    /// One of them, as it comes to effect `fx` (or to the first one).
    pub fn frame(&self, fx: Option<u64>, f: i64) -> Option<Image> {
        // (a little into it: no rounding to the one before)
        let t = self.item.start + (f as f64 + 0.01) / self.fps;
        let get = |p: &std::path::Path| self.sources.get(p).cloned();
        let b = super::compose::clip_input(self.snap, self.item, fx, t, [self.size[0] as f32, self.size[1] as f32], super::compose::Frames::from(&get))?;
        Some(roto::layer_grid(&Buf { scale: 1.0, ..b }, self.size))
    }
}

/// A snapshot with nothing but one clip.
pub fn alone(snap: &VideoSnap, clip: u64) -> Option<VideoSnap> {
    let mut found = None;
    snap.film.as_ref()?.each(true, &mut |i, _| {
        if i.clip == clip && found.is_none() {
            found = Some(only(snap, i));
        }
    });
    found
}

fn only(snap: &VideoSnap, i: &FilmItem) -> VideoSnap {
    let layers = if matches!(i.pic, Pic::Comp(..)) { snap.layers.clone() } else { vec![] };
    VideoSnap { film: Some(Arc::new(FilmSnap { bg: [0; 3], items: vec![i.clone()] })), layers, auto: None, ..snap.clone() }
}

/// Something to be looked at.
pub struct Ask {
    pub need: Need,
    kind: Kind,
    snap: VideoSnap,
}

/// What in a snapshot hasn't been looked at yet.
pub fn asks(snap: &VideoSnap) -> Vec<Ask> {
    let mut out: Vec<Ask> = Vec::new();
    let Some(f) = &snap.film else { return out };
    let mut look = |i: &FilmItem, _: bool| {
        for n in &i.needs {
            let Some(k) = i.fx.iter().find(|f| f.id == n.fx).and_then(kind) else { continue };
            if get(n.key).is_some() || out.iter().any(|a| a.need.key == n.key) {
                continue;
            }
            out.push(Ask { need: *n, kind: k, snap: only(snap, i) });
        }
    };
    f.each(true, &mut look);
    out
}

impl Ask {
    /// Look at the clip. What comes out is kept for `get`, also that it failed.
    pub fn run(&self, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<()> {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.work(progress, cancel))).unwrap_or_else(|_| Err(anyhow!("looking at the clip failed")));
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        match r {
            Ok(s) => {
                keep(self.need.key, s);
                Ok(())
            }
            Err(e) => {
                keep(self.need.key, Study::Failed(format!("{e:#}")));
                Err(e)
            }
        }
    }

    fn work(&self, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<Study> {
        let long = if self.kind == Kind::Steady { 640.0 } else { 960.0 };
        let shots = Shots::new(&self.snap, long)?;
        let (item, n, fps, size) = (shots.item, shots.n, shots.fps, shots.size);
        let (cw, ch) = (size[0] as usize, size[1] as usize);
        let shot = |f: i64| shots.frame(Some(self.need.fx), f);
        let fx = item.fx.iter().find(|f| f.id == self.need.fx).ok_or_else(|| anyhow!("no such effect"))?;
        let VideoFxType::Lib(id) = fx.kind else { bail!("no such effect") };
        let beat = |f: i64| self.snap.tempo.beat(item.start + f as f64 / fps) - item.motion.beat;
        let done = AtomicU32::new(0);
        let step = || progress(done.fetch_add(1, Ordering::Relaxed) as f32 / n as f32);
        if self.kind == Kind::Steady {
            let detailed = fx.index("Detailed Analysis").is_ok_and(|i| fx.p(i) >= 0.5);
            let mut a = Analyzer::new(size, AnalyzeOpts { detailed, fast: false });
            for f in 0..n {
                if cancel.load(Ordering::Relaxed) {
                    bail!("cancelled");
                }
                a.push(&Frame::new(&shot(f).unwrap_or_else(|| Image::new(cw as u32, ch as u32))));
                step();
            }
            return Ok(Study::Steady { size, analysis: a.finish(0.0, 1.0 / fps).to_json() });
        }
        let mut last: Vec<(i64, Arc<Image>)> = Vec::new();
        let mut frame = |f: i64| -> Option<Arc<Image>> {
            if let Some(x) = last.iter().find(|x| x.0 == f) {
                return Some(x.1.clone());
            }
            let i = Arc::new(shot(f)?);
            if last.len() >= 6 {
                last.remove(0);
            }
            last.push((f, i.clone()));
            Some(i)
        };
        let stop = || cancel.load(Ordering::Relaxed);
        let mut out = vec![String::new(); n as usize];
        let set = |k: &str, v: Value, ps: &mut ec::Params| {
            ps.values.insert(k.into(), v);
        };
        // (what it is told apart by in EffectCraft's own cache: the frames)
        let input = Value::Str(format!("{:016x}", self.need.input));
        let strokes = super::marks::roto(&fx.marks, size, n, |b| ((self.snap.tempo.secs(b + item.motion.beat) - item.start) * fps + 1e-6).floor() as i64);
        let base = match self.kind {
            Kind::Object => fx.index("Reference Frame").map_or(0, |i| fx.p(i).round() as i64).clamp(0, n - 1),
            _ => strokes.base.ok_or_else(|| anyhow!("draw a line through what to keep"))?,
        };
        let json = strokes.to_json();
        // on from where it was drawn, then back
        for f in (base..n).chain((0..base).rev()) {
            if stop() {
                bail!("cancelled");
            }
            let mut ps = fxlib::params(&fx.at(beat(f)), id, size);
            set("inputKey", input.clone(), &mut ps);
            let alpha = if self.kind == Kind::Object {
                // (the point says where it was then)
                if let Some(b) = object_params(fx, id, size, beat(base)) {
                    b.into_iter().for_each(|(k, v)| set(&k, v, &mut ps));
                }
                set("objectTracking/referenceFrame", Value::Scalar(base as f64), &mut ps);
                set("objectTracking/framesBefore", Value::Scalar(object_matte::MAX_REACH), &mut ps);
                set("objectTracking/framesAfter", Value::Scalar(object_matte::MAX_REACH), &mut ps);
                let Some(img) = frame(f) else { continue };
                match object_matte::frame_matte(&ps, &object_matte::MatteFrame { layer_size: size, fps, frame: f, scale: 1.0, img: &img }, None, &mut frame, &stop) {
                    object_matte::FrameMatte::Alpha(a) => Some(a),
                    object_matte::FrameMatte::NoPrompt => bail!("its point is off the picture, or not inside its box"),
                    object_matte::FrameMatte::Outside => None,
                }
            } else {
                set(roto::STROKES, Value::Str(json.clone()), &mut ps);
                roto::frame_matte(&ps, size, fps, f, None, &mut frame, &stop).map(|a| a.0)
            };
            if let Some(a) = alpha.filter(|a| a.len() == cw * ch) {
                out[f as usize] = rle::encode(&a.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect::<Vec<_>>());
            }
            step();
        }
        Ok(Study::Mattes { size: [cw, ch], frames: out })
    }
}

/// Where the object was on the frame it was pointed at.
fn object_params(fx: &VideoFx, id: LibId, size: [f64; 2], beat: f64) -> Option<Vec<(String, Value)>> {
    let ps = fxlib::params(&fx.at(beat), id, size);
    ["objectPoint", "useBox", "boxTopLeft", "boxBottomRight"].iter().map(|k| Some((k.to_string(), ps.get(k)?.clone()))).collect()
}

/// Do what was learnt to a picture of the clip.
pub fn apply(s: &Study, fx: &VideoFx, id: LibId, b: Buf, at: &At) -> Buf {
    match s {
        Study::Failed(_) => b,
        Study::Steady { size, analysis } => {
            // it works in the size it was looked at
            let was = b.scale;
            let k = at.size[0] / size[0];
            let mut ps = fxlib::params(fx, id, *size);
            ps.values.insert("analysis".into(), Value::Str(analysis.clone()));
            let small = At { size: *size, ..*at };
            let out = fxlib::render(id, &fxlib::context(fx, &ps, &small), Buf { scale: was * k, ..b });
            Buf { scale: was, ..out }
        }
        Study::Mattes { size: [w, h], frames } => {
            let f = ((at.time * at.fps + 1e-3).floor().max(0.0) as usize).min(frames.len().saturating_sub(1));
            let on = |n: &str| fx.index(n).is_ok_and(|i| fx.p(i) >= 0.5);
            let (invert, view) = (on("Invert"), on("View"));
            let a = matte(frames.get(f).map_or("", |s| s), w * h);
            cut(b, a.as_deref().map(|a| &a[..]), [*w, *h], at.size, invert, view)
        }
    }
}

/// A frame's matte, unpacked (the last ones are kept: a frame is drawn more than once).
fn matte(s: &str, n: usize) -> Option<Arc<Vec<u8>>> {
    type Kept = Vec<(String, Arc<Vec<u8>>)>;
    static LAST: Mutex<Kept> = Mutex::new(Vec::new());
    if s.is_empty() || n > rle::MAX_PLANE_BYTES {
        return None;
    }
    let mut l = LAST.lock();
    if let Some(x) = l.iter().find(|x| x.0 == s) {
        return Some(x.1.clone());
    }
    let a = Arc::new(rle::decode_bounded(s, n).filter(|a| a.len() == n)?);
    if l.len() >= 8 {
        l.remove(0);
    }
    l.push((s.to_string(), a.clone()));
    Some(a)
}

fn cut(mut b: Buf, a: Option<&[u8]>, [w, h]: [usize; 2], size: [f64; 2], invert: bool, view: bool) -> Buf {
    let (iw, off, scale) = (b.img.width.max(1) as usize, b.offset, b.scale.max(1e-9));
    let at = |x: i64, y: i64| a.map_or(0.0, |a| a[y.clamp(0, h as i64 - 1) as usize * w + x.clamp(0, w as i64 - 1) as usize] as f32 / 255.0);
    use rayon::prelude::*;
    b.img.data.par_chunks_mut(iw).enumerate().for_each(|(y, row)| {
        for (x, p) in row.iter_mut().enumerate() {
            let u = ((x as f64 + 0.5 - off[0]) / scale / size[0] * w as f64 - 0.5) as f32;
            let v = ((y as f64 + 0.5 - off[1]) / scale / size[1] * h as f64 - 0.5) as f32;
            let (i, j, fu, fv) = (u.floor() as i64, v.floor() as i64, u - u.floor(), v - v.floor());
            let m = (at(i, j) * (1.0 - fu) + at(i + 1, j) * fu) * (1.0 - fv) + (at(i, j + 1) * (1.0 - fu) + at(i + 1, j + 1) * fu) * fv;
            let m = if invert { 1.0 - m } else { m };
            *p = if view { let g = m * p[3]; [g, g, g, 1.0] } else { p.map(|c| c * m) };
        }
    });
    b
}

/// Everything a render needs, one after the other.
pub fn all(snap: &VideoSnap, progress: &dyn Fn(f32, &str), cancel: &AtomicBool) -> Result<()> {
    for a in asks(snap) {
        let r = a.run(&|p| progress(p, "Looking at a clip for its effects"), cancel);
        if cancel.load(Ordering::Relaxed) {
            r?;
        }
        // (one that can't be done leaves the clip as it is, as in the preview)
    }
    Ok(())
}
