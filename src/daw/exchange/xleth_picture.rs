//! The picture of an XLETH project. Each of its layouts (cells of a grid and free layers, one
//! for each track) becomes a scene with a sub-scene for every layer. If layers move along the
//! song, the film gets a clip for each of them instead, with its keyframes.

use super::xleth::{beats, copy_of, int, list, num, word, yes, Song};
use super::*;
use crate::daw::automation::{Lfo, Route, Shape, Trigger};
use crate::video::film::{Film, FilmClip, FilmKind, FilmTrack};
use crate::video::fx::{VideoFx, VideoFxType};
use crate::video::model::{Cue, Ease, Fit as Fill, FlipMode, Grid, Lens, NoteEnd, NoteOpacity, Roam, Scene, Slot, Speed, SubScene, Transition};
use crate::video::motion::{Key, Place, Prop};
use serde_json::Value;

const MAX_LAYOUTS: usize = 256;
const MAX_LAYERS: usize = 1024;
const MAX_KEYS: usize = 20_000;

/// A cell on the canvas (fractions of it) and what shows in it.
#[derive(Clone)]
struct Layer<'a> {
    /// XLETH's track (a copy has settings of its own), and the one here whose notes it shows.
    t: &'a Value,
    track: u64,
    voice: u32,
    delay: f64,
    /// Left, top, width, height; and what its moves are measured in.
    rect: [f64; 4],
    unit: [f64; 2],
    opacity: f64,
}

struct Layout<'a> {
    id: String,
    name: String,
    /// Bottom to top.
    layers: Vec<Layer<'a>>,
}

pub(super) fn build(b: &mut Builder, s: &Song, tracks: &HashMap<i64, u64>) {
    let g = s.j.get("gridLayout").unwrap_or(&Value::Null);
    let size = |k: &str, own: &str, or: f64| num(g, k, num(s.j, own, or)).clamp(16.0, 8192.0) as u32 & !1;
    let v = &mut b.d.project.video;
    (v.width, v.height) = (size("canvasWidth", "video_width", 1920.0), size("canvasHeight", "video_height", 1080.0));
    v.fps = num(s.j, "video_fps", 30.0).clamp(1.0, 240.0).round() as u32;
    if let Some(m) = s.j.get("motionBlur").filter(|m| yes(m, "enabled")) {
        v.motion_blur = 8;
        v.shutter = (num(m, "shutterAngle", 180.0) / 360.0).clamp(0.05, 1.0) as f32;
    }
    for t in s.tracks.iter().filter(|t| copy_of(t).is_none()) {
        if let Some(&id) = int(t, "id").and_then(|i| tracks.get(&i)) {
            shown(b, t, id);
        }
    }
    let layouts = layouts(b, s, g, tracks);
    if layouts.is_empty() {
        return;
    }
    scenes(b, g, &layouts);
    let moves = layouts.iter().flat_map(|l| &l.layers).any(|l| l.t.get("roam").is_some_and(|r| !list(r, "keys").is_empty()));
    if moves {
        film(b, &layouts);
    }
}

// ------------------------------------------------------------------ how a track shows

/// How far left / right and up / down an orientation is mirrored, and its quarter turns.
fn turned(o: &str) -> (bool, bool, u8) {
    match o {
        "horizontal" => (true, false, 0),
        "vertical" => (false, true, 0),
        "rotate-180" => (true, true, 0),
        "rotate-90-cw" => (false, false, 1),
        "rotate-90-ccw" => (true, true, 1),
        _ => (false, false, 0),
    }
}

/// What a look of the Rhythm effect does at a step.
fn look(k: usize, step: usize) -> (bool, bool, u8) {
    let around = |i: usize| [(false, false, 0), (true, false, 0), (true, true, 0), (false, true, 0)][i % 4];
    match k {
        0 => (step % 2 == 1, false, 0),
        1 => (false, step % 2 == 1, 0),
        2 => around(step),
        3 => around(4 - step % 4),
        // quarter turns, to the left and to the right
        4 => [(false, false, 0), (true, true, 1), (true, true, 0), (false, false, 1)][step % 4],
        5 => [(false, false, 0), (false, false, 1), (true, true, 0), (true, true, 1)][step % 4],
        _ => (step % 2 == 1, step % 2 == 1, 0),
    }
}

/// The look and the step to start at that go through `states` from `first`.
fn rhythm(states: &[(bool, bool, u8)], first: usize) -> Option<(usize, usize)> {
    if states.is_empty() {
        return None;
    }
    let n = 4 * states.len();
    let all = (0..7).flat_map(|k| (0..4).map(move |s| (k, s)));
    all.into_iter().find(|(k, s)| (0..n).all(|i| look(*k, i + s) == states[(first + i) % states.len()]))
}

fn fx(kind: VideoFxType, set: &[(usize, f64)]) -> VideoFx {
    let mut f = VideoFx::new(kind);
    let ps = kind.params();
    for (i, v) in set {
        if let (Some(p), Some(x), true) = (ps.get(*i), f.params.get_mut(*i), v.is_finite()) {
            *x = (*v as f32).clamp(p.min, p.max);
        }
    }
    f
}

/// Hue (0..360), saturation and brightness of a colour written as three numbers 0..1.
fn hsv(j: &Value, keys: [&str; 3], or: [f64; 3]) -> (f64, f64, f64) {
    let [r, g, b] = [0, 1, 2].map(|i| num(j, keys[i], or[i]).clamp(0.0, 1.0));
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
    let d = hi - lo;
    let h = if d < 1e-9 {
        0.0
    } else if hi == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if hi == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if hi > 0.0 { d / hi } else { 0.0 }, hi)
}

/// Set up how a track's notes show: when they end, their flips and effects.
fn shown(b: &mut Builder, t: &Value, id: u64) {
    let Some(tr) = b.d.project.track(id) else { return };
    let played = tr.kind == TrackKind::Instrument;
    let mut v = tr.video.clone();
    v.enabled = !yes(t, "videoHidden");
    // its video always plays at its own speed, from the region's start
    v.speed = Speed::Normal;
    v.sync_sampler = false;
    // (a new track flips by itself, which would undo or add to what the project says)
    v.flip = FlipMode::Off;
    if played {
        v.opacity = NoteOpacity { velocity: true, ..Default::default() };
    }
    v.fit = fill(t);
    v.end = match (yes(t, "videoHoldLastFrame"), yes(t, "videoHoldSmart"), yes(t, "videoHoldKeepPlaying")) {
        (false, ..) => NoteEnd::Hide,
        (true, true, true) => NoteEnd::SmartPlay,
        (true, true, false) => NoteEnd::Smart,
        (true, false, true) => NoteEnd::Play,
        (true, false, false) => NoteEnd::Hold,
    };
    if v.end != NoteEnd::Hide && !yes(t, "videoHoldSmart") && num(t, "videoHoldThresholdBeats", -1.0) >= 0.0 {
        b.lost("how long a picture is held");
    }
    if let Some(f) = t.get("videoFlipConfig").filter(|f| yes(f, "enabled")) {
        let states: Vec<_> = list(f, "states").iter().take(64).map(|x| turned(word(x, "orientation"))).collect();
        let first = int(f, "startStateIndex").unwrap_or(0).clamp(0, states.len().max(1) as i64 - 1) as usize;
        let on = f.get("modifier").map_or("", |m| word(m, "type"));
        let every = f.get("modifier").and_then(|m| m.get("config")).unwrap_or(&Value::Null);
        match rhythm(&states, first) {
            _ if states.iter().all(|s| *s == (false, false, 0)) => {}
            Some((look, start)) if on == "every-note" || on == "new-note" => {
                v.add_fx(fx(VideoFxType::Rhythm, &[(0, look as f64), (1, (on == "new-note") as u8 as f64), (4, start as f64)]));
            }
            Some((0, 0)) if on == "every-n-beats" && int(every, "n").unwrap_or(1) <= 1 => {
                v.flip = if word(every, "subdivision") == "bar" { FlipMode::ByBar } else { FlipMode::ByBeat };
            }
            _ => b.lost("a track's flips"),
        }
    }
    if let Some(f) = t.get("noteFade").filter(|f| yes(f, "enabled")) {
        let beat = 60_000.0 / b.d.project.bpm;
        let mut ms = |k: &str| {
            let e = f.get(k).unwrap_or(&Value::Null);
            match int(e, "mode") {
                Some(1) => 4.0 / num(e, "divisionDenominator", 16.0).max(1.0) * beat,
                Some(2) => num(e, "ms", 60.0),
                _ => {
                    b.lost("a fade in percent of each note (it is of a beat now)");
                    num(e, "percent", 10.0) / 100.0 * beat
                }
            }
        };
        let (i, o) = (ms("fadeIn"), ms("fadeOut"));
        v.add_fx(fx(VideoFxType::NoteFade, &[(0, i), (1, o)]));
    }
    for e in list(t, "visualEffectChain").iter().take(64).filter(|e| !yes(e, "bypassed")) {
        // (the settings are beside its name, or in a part of their own)
        let p = e.get("params").filter(|p| p.is_object()).unwrap_or(e);
        match effect(word(e, "type"), p) {
            Some(f) => {
                v.add_fx(f);
            }
            None => b.lost(format!("the video effect {}", word(e, "type").chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect::<String>())),
        }
    }
    let zoom = t.get("zoomPanRot").filter(|z| yes(z, "enabled"));
    let push = zoom.map(|z| hits(b, z, id, &mut v));
    for (on, what) in [
        (num(t, "cornerRadius", 0.0) > 0.0, "round corners"),
        (t.get("bounce").is_some_and(|x| yes(x, "enabled")), "a track's bounce"),
        (t.get("pingPong").is_some_and(|x| yes(x, "enabled")), "a video that goes back and forth"),
        (t.get("colorGrade").is_some_and(|x| yes(x, "enabled")), "a colour grade"),
        (list(t, "trackLens").iter().any(|l| !list(l, "hitCurve").is_empty()), "the moves of the picture inside a cell on each note"),
        (list(t, "trackLens").len() > 1, "a view of its own for each region"),
    ] {
        if on {
            b.lost(what);
        }
    }
    if let Some(tr) = b.d.project.track_mut(id) {
        tr.video = v;
    }
    b.d.project.automation.lfos.extend(push.into_iter().flatten());
}

fn effect(kind: &str, p: &Value) -> Option<VideoFx> {
    use VideoFxType as F;
    let v = |k: &str, or: f64| num(p, k, or);
    let rgb = ["colorR", "colorG", "colorB"];
    Some(match kind {
        "Desaturation" => fx(F::Color, &[(2, 1.0 - v("amount", 0.0))]),
        "BrightnessContrast" => fx(F::Color, &[(0, v("brightness", 0.0)), (1, v("contrast", 1.0))]),
        "Tint" => fx(F::Tint, &[(0, hsv(p, ["r", "g", "b"], [1.0; 3]).0), (1, v("strength", 0.0))]),
        "TVSimulator" => fx(F::Tv, &[(0, v("staticNoise", 0.0)), (1, v("intensity", 0.0) * 0.5), (2, v("colorBleed", 0.0) * 16.0), (3, v("intensity", 0.0) * 0.4), (4, v("rollSpeed", 0.0))]),
        "ChromaKey" => fx(F::ChromaKey, &[(0, hsv(p, ["keyR", "keyG", "keyB"], [0.0, 0.694, 0.251]).0), (1, v("tolerance", 0.1)), (2, v("softness", 0.22)), (3, v("spill", 0.5))]),
        "Outline" => {
            let (h, s, l) = hsv(p, rgb, [1.0; 3]);
            fx(F::Outline, &[(0, v("thickness", 3.0)), (1, h), (2, s), (3, l), (4, v("softness", 0.0)), (5, v("opacity", 1.0))])
        }
        "DropShadow" => fx(F::Shadow, &[(0, v("distance", 12.0)), (1, v("angle", 45.0)), (2, v("size", 8.0)), (3, v("opacity", 0.6)), (4, hsv(p, rgb, [0.0; 3]).2)]),
        "VisualEcho" => fx(F::Echo, &[(0, v("taps", 3.0)), (2, v("decay", 0.55)), (3, v("scaleTrail", 1.0))]),
        _ => return None,
    })
}

/// A zoom, move and turn that starts with each note and stays: a Transform effect pushed by a
/// modulator that runs once a note.
fn hits(b: &mut Builder, z: &Value, track: u64, v: &mut crate::video::model::TrackVideo) -> Option<Lfo> {
    let tracks = z.get("tracks")?;
    // (the parameter of Transform, from, to)
    let mut set = Vec::new();
    for (i, name) in ["zoomLog2", "panX", "panY", "rotationDeg"].iter().enumerate() {
        let k = tracks.get(name).map_or(&[][..], |t| list(t, "keys"));
        let law = |x: f64| if i == 0 { 2f64.powf(x.clamp(-6.0, 6.0)) } else { x };
        let (Some(a), Some(e)) = (k.first(), k.last()) else { continue };
        if k.len() > 2 {
            b.lost("some points of a zoom on each note");
        }
        set.push((i, law(num(a, "v", 0.0)), law(num(e, "v", 0.0))));
    }
    if set.iter().all(|(i, a, e)| (*a, *e) == if *i == 0 { (1.0, 1.0) } else { (0.0, 0.0) }) {
        return None;
    }
    let f = fx(VideoFxType::Transform, &set.iter().map(|(i, a, _)| (*i, *a)).collect::<Vec<_>>());
    let id = v.add_fx(f);
    let ps = VideoFxType::Transform.params();
    let norm = |i: usize, x: f64| ((x as f32).clamp(ps[i].min, ps[i].max) - ps[i].min) / (ps[i].max - ps[i].min);
    let routes: Vec<Route> = set.iter().filter(|(_, a, e)| a != e).map(|(i, a, e)| Route { target: Target::VideoFx { track, fx: id, param: *i as u32 }, amount: norm(*i, *e) - norm(*i, *a), base: norm(*i, *a) }).collect();
    if routes.is_empty() {
        return None;
    }
    let sync = int(z, "lengthMode") == Some(1);
    let whole = [0.125, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0];
    let len = whole[int(z, "musicalDivision").unwrap_or(2).clamp(0, 6) as usize];
    if int(z, "lengthMode") == Some(2) {
        b.lost("a zoom as long as each note");
    }
    Some(Lfo { id: b.d.project.automation.new_id(), name: "Zoom on notes".into(), shape: Shape::SawUp, trigger: Trigger::Single, bipolar: false, source: Some(track), sync, beats: len, hz: (1000.0 / num(z, "durationMs", 300.0).clamp(10.0, 60_000.0)) as f32, routes, ..Default::default() })
}

fn view(t: &Value) -> Option<&Value> {
    list(t, "trackLens").first()?.get("base")
}

fn fill(t: &Value) -> Fill {
    match view(t).map_or("", |v| word(v, "fit")) {
        "Cover" => Fill::Cover,
        "Contain" => Fill::Contain,
        _ => Fill::Stretch,
    }
}

fn lens(t: &Value) -> Lens {
    let Some(v) = view(t) else { return Lens::default() };
    let zoom = num(v, "zoom", 1.0).clamp(0.05, 20.0);
    let flip = word(v, "flip");
    let off = |k: &str| (-(num(v, k, 0.5) - 0.5) * zoom).clamp(-10.0, 10.0) as f32;
    Lens { zoom: zoom as f32, x: off("centerX"), y: off("centerY"), rotate: num(v, "rotationDeg", 0.0).clamp(-3600.0, 3600.0) as f32, flip_h: flip == "Horizontal", flip_v: flip == "Vertical" }
}

// ------------------------------------------------------------------ layouts

fn layouts<'a>(b: &mut Builder, s: &Song<'a>, g: &'a Value, tracks: &HashMap<i64, u64>) -> Vec<Layout<'a>> {
    let by: HashMap<i64, &'a Value> = s.tracks.iter().filter_map(|t| Some((int(t, "id")?, *t))).collect();
    // the copies that take one voice of a chord each, in order
    let mut voices: HashMap<i64, Vec<i64>> = HashMap::new();
    for t in &s.tracks {
        if let (Some(of), Some(id), true) = (copy_of(t), int(t, "id"), word(t, "cloneKind") != "Trail") {
            voices.entry(of).or_default().push(id);
        }
    }
    let mut out = Vec::new();
    // (the oldest projects have one layout, its places in halves of a cell; later ones are in eighths)
    let many = list(g, "snapshots");
    let (all, part) = if many.is_empty() { (std::slice::from_ref(g), 2.0) } else { (many, 8.0) };
    for l in all.iter().take(MAX_LAYOUTS) {
        let (cols, rows) = (num(l, "columns", 1.0).clamp(1.0, 256.0), num(l, "rows", 1.0).clamp(1.0, 256.0));
        let mut found: Vec<(u8, f64, Layer)> = Vec::new();
        let mut add = |b: &mut Builder, x: &Value, band: u8, rect: [f64; 4], unit: [f64; 2]| {
            let Some((id, t)) = int(x, "trackId").and_then(|i| Some((i, *by.get(&i)?))) else { return };
            if yes(t, "videoHidden") || found.len() >= MAX_LAYERS || rect.iter().any(|v| !v.is_finite()) {
                return;
            }
            let of = copy_of(t);
            let Some(&track) = tracks.get(&of.unwrap_or(id)) else { return };
            let trail = of.is_some() && word(t, "cloneKind") == "Trail";
            let mates = voices.get(&of.unwrap_or(id));
            let voice = match (of, mates) {
                (None, Some(_)) => 1,
                (Some(_), Some(m)) if !trail => m.iter().position(|v| *v == id).map_or(0, |i| i as u32 + 2),
                _ => 0,
            };
            if of.is_some() && !list(t, "visualEffectChain").is_empty() {
                b.lost("the effects of a copied track");
            }
            let own = if trail { num(t, "opacity", 1.0) } else { 1.0 };
            let opacity = (num(x, "opacity", 1.0) * num(t, "videoOpacity", 1.0) * own).clamp(0.0, 1.0);
            found.push((band, num(x, "zOrder", 0.0), Layer { t, track, voice, delay: if trail { beats(t, "delayTicks").clamp(0.0, 64.0) } else { 0.0 }, rect, unit, opacity }));
        };
        for x in list(l, "slots").iter().take(MAX_LAYERS) {
            let (cw, ch) = (part * cols, part * rows);
            let (w, h) = (num(x, "spanX", part).clamp(0.0, 4096.0) / cw, num(x, "spanY", part).clamp(0.0, 4096.0) / ch);
            let own = int(x, "trackId").and_then(|i| by.get(&i)).map_or(-1.0, |t| num(t, "gapScaleOverride", -1.0));
            let gap = if own >= 0.0 { own } else { num(l, "gapScale", 0.0) }.clamp(0.0, 0.95);
            // the space around it is taken off the cell; its moves are still in whole cells
            add(b, x, 1, [num(x, "gridX", 0.0) / cw + w * gap * 0.5, num(x, "gridY", 0.0) / ch + h * gap * 0.5, w * (1.0 - gap), h * (1.0 - gap)], [w, h]);
        }
        for x in list(l, "fullscreenLayers").iter().take(MAX_LAYERS) {
            let bx: Vec<f64> = list(x, "box").iter().filter_map(Value::as_f64).filter(|v| v.is_finite()).map(|v| v.clamp(-16.0, 16.0)).collect();
            let rect = match bx[..] {
                [x, y, w, h] if w > 0.0 && h > 0.0 => [x, y, w, h],
                _ => [0.0, 0.0, 1.0, 1.0],
            };
            add(b, x, if word(x, "placement") == "front" { 2 } else { 0 }, rect, [1.0, 1.0]);
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        if !found.is_empty() {
            let name = word(l, "name");
            out.push(Layout { id: word(l, "id").to_string(), name: if name.is_empty() { "Scene".into() } else { name.chars().take(80).collect() }, layers: found.into_iter().map(|x| x.2).collect() });
        }
    }
    // what shows before the first cue comes first
    let first = [word(g, "defaultSnapshotId"), word(g, "activeSnapshotId")].into_iter().find_map(|f| out.iter().position(|l| !f.is_empty() && l.id == f));
    if let Some(i) = first {
        let l = out.remove(i);
        out.insert(0, l);
    }
    out
}

/// Where a layer stands with its own move, size and crop: middle and size on the canvas.
struct Spot {
    mid: [f64; 2],
    size: [f64; 2],
    rotate: f32,
    crop: [f32; 4],
    opacity: f64,
}

fn spot(l: &Layer) -> Spot {
    let r = l.t.get("roam").and_then(|r| r.get("base")).unwrap_or(&Value::Null);
    let sx = num(r, "scale", 1.0).clamp(0.001, 100.0);
    let sy = if r.get("scaleLinked").and_then(Value::as_bool) == Some(false) { num(r, "scaleY", sx).clamp(0.001, 100.0) } else { sx };
    let crop = ["cropLeft", "cropTop", "cropRight", "cropBottom"].map(|k| num(r, k, 0.0).clamp(0.0, 0.95));
    let of = |i: usize, s: f64, off: &str| {
        let (a, z) = (crop[i], crop[i + 2]);
        let left = (1.0 - a - z).max(0.01);
        let whole = l.rect[i + 2] * s;
        (l.rect[i] + l.rect[i + 2] * 0.5 + num(r, off, 0.0).clamp(-100.0, 100.0) * l.unit[i] + (a - z) * 0.5 * whole, whole * left)
    };
    let (x, w) = of(0, sx, "offsetX");
    let (y, h) = of(1, sy, "offsetY");
    Spot { mid: [x, y], size: [w, h], rotate: num(r, "rotationDeg", 0.0).clamp(-36_000.0, 36_000.0) as f32, crop: crop.map(|c| c as f32), opacity: (l.opacity * num(r, "opacity", 1.0)).clamp(0.0, 1.0) }
}

fn label(b: &Builder, l: &Layer) -> String {
    let own = word(l.t, "name");
    let name = if own.is_empty() { b.d.project.track(l.track).map_or("Track", |t| &t.name) } else { own };
    name.chars().filter(|c| !c.is_control()).take(80).collect()
}

fn scenes(b: &mut Builder, g: &Value, all: &[Layout]) {
    let mut ids: HashMap<&str, u64> = HashMap::new();
    for l in all {
        let layers: Vec<SubScene> = l
            .layers
            .iter()
            .map(|x| {
                let s = spot(x);
                let mut slot = Slot::new(x.track, 0, 0, 1, 1);
                (slot.voice, slot.delay) = (x.voice, x.delay);
                slot.lens = lens(x.t);
                slot.roam = Roam { rotate: s.rotate, crop: s.crop, ..Default::default() };
                let edge = |i: usize, side: f64| (s.mid[i] + s.size[i] * side) as f32;
                SubScene { id: b.d.project.video.new_id(), name: label(b, x), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![slot] }, area: [edge(0, -0.5), edge(1, -0.5), edge(0, 0.5), edge(1, 0.5)], opacity: s.opacity as f32, visible: true, bg: None }
            })
            .collect();
        let v = &mut b.d.project.video;
        let id = v.new_id();
        ids.insert(&l.id, id);
        v.scenes.push(Scene { id, name: l.name.clone(), grid: Grid::default(), bg: [0; 3], layers });
    }
    for c in list(g, "cues").iter().take(10_000) {
        let Some(&scene) = ids.get(word(c, "snapshotId")) else { continue };
        let beat = beats(c, "tick").clamp(0.0, MAX_BEATS);
        let t = c.get("transition").filter(|t| yes(t, "enabled"));
        let (from, to) = t.map_or((0.0, 0.0), |t| (beats(t, "startOffsetTicks"), beats(t, "endOffsetTicks")));
        let transition = match t.map(|t| word(t, "type")) {
            None => Transition::Cut,
            Some("lineSweep") => Transition::Wipe,
            Some("push" | "slide") => Transition::PushLeft,
            Some("zoom") => Transition::Zoom,
            Some("dissolve") => Transition::Dissolve,
            Some("radialReveal") => Transition::Iris,
            Some("glitch" | "displacement") => Transition::Glitch,
            _ => Transition::Crossfade,
        };
        let id = b.d.project.video.new_id();
        b.d.project.video.cues.push(Cue { id, beat, scene, transition, len: (to - from).clamp(0.0, 64.0), ease: Ease::Auto, lead: -from > to });
        if !list(c, "landings").is_empty() {
            b.lost("the way tracks land in a scene");
        }
    }
    b.d.project.video.sort_cues();
}

// ------------------------------------------------------------------ the film

/// Every layer as a clip of its own, one for each time its layout shows.
fn film(b: &mut Builder, all: &[Layout]) {
    let end = b.d.project.song_end().max(4.0);
    let p = &b.d.project;
    let place = |scene: u64| p.video.scenes.iter().position(|s| s.id == scene);
    let mut parts: Vec<(f64, usize)> = vec![(0.0, 0)];
    for c in &p.video.cues {
        let Some(i) = place(c.scene).filter(|i| *i < all.len()) else { continue };
        if c.beat <= 1e-6 {
            parts[0].1 = i;
        } else if c.beat < end && parts.last().is_some_and(|l| l.1 != i) {
            parts.push((c.beat, i));
        }
    }
    if p.video.cues.iter().any(|c| c.transition != Transition::Cut) {
        b.lost("a transition between scenes (the picture is a film)");
    }
    let mut lanes: Vec<FilmTrack> = Vec::new();
    for (k, (start, i)) in parts.iter().enumerate() {
        let next = parts.get(k + 1).map(|n| n.0);
        for (n, l) in all[*i].layers.iter().enumerate() {
            if lanes.len() <= n {
                lanes.push(FilmTrack { id: b.d.project.video.new_id(), name: label(b, l), ..Default::default() });
            }
            let c = clip(b, l, *start, next.unwrap_or(end) - start, next.is_none());
            lanes[n].clips.push(c);
        }
    }
    b.d.project.video.film = Film { tracks: lanes, ..Default::default() };
}

fn clip(b: &mut Builder, l: &Layer, start: f64, len: f64, last: bool) -> FilmClip {
    let s = spot(l);
    let v = lens(l.t);
    let mut c = FilmClip {
        id: b.d.project.video.new_id(),
        name: label(b, l),
        kind: FilmKind::Notes { track: l.track, voice: l.voice, delay: l.delay },
        start,
        len,
        until_end: last,
        fit: fill(l.t),
        x: (s.mid[0] - 0.5) as f32,
        y: (s.mid[1] - 0.5) as f32,
        rotate: s.rotate,
        crop: s.crop,
        opacity: s.opacity as f32,
        flip_h: v.flip_h,
        flip_v: v.flip_v,
        place: Place { w: s.size[0] as f32, h: s.size[1] as f32, zoom: v.zoom, inner_x: v.x, inner_y: v.y, inner_rotate: v.rotate, ..Default::default() },
        ..Default::default()
    };
    let r = l.t.get("roam").unwrap_or(&Value::Null);
    let linked = r.get("base").and_then(|b| b.get("scaleLinked")).and_then(Value::as_bool) != Some(false);
    let base = |k: &str, or: f64| r.get("base").map_or(or, |b| num(b, k, or));
    let sx = base("scale", 1.0).clamp(0.001, 100.0);
    let sy = if linked { sx } else { base("scaleY", sx).clamp(0.001, 100.0) };
    for k in list(r, "keys").iter().take(MAX_KEYS) {
        let x = num(k, "value", 0.0);
        // where the box is without its own move, and how big without its own size
        let rest = |i: usize, off: &str| s.mid[i] - 0.5 - base(off, 0.0).clamp(-100.0, 100.0) * l.unit[i];
        let (prop, to) = match word(k, "channel") {
            "offsetX" => (Prop::X, rest(0, "offsetX") + x * l.unit[0]),
            "offsetY" => (Prop::Y, rest(1, "offsetY") + x * l.unit[1]),
            "scale" if linked => (Prop::Scale, x / sx),
            "scale" => (Prop::W, s.size[0] / sx * x),
            "scaleY" if linked => continue,
            "scaleY" => (Prop::H, s.size[1] / sy * x),
            "rotationDeg" => (Prop::Rotate, x),
            "opacity" => (Prop::Opacity, l.opacity * x),
            _ => {
                b.lost("a keyframe of a crop");
                continue;
            }
        };
        let ease = match word(k, "interp") {
            "Hold" => Ease::Hold,
            "EaseOut" => Ease::Out,
            "Bezier" => {
                let z: Vec<i16> = list(k, "bez").iter().filter_map(Value::as_f64).map(|v| (v * 1000.0).round().clamp(-30_000.0, 30_000.0) as i16).collect();
                <[i16; 4]>::try_from(z).map_or(Ease::Linear, Ease::Curve)
            }
            _ => Ease::Linear,
        };
        let at = beats(k, "pos") - start;
        if at.abs() < MAX_BEATS && to.is_finite() {
            c.keys.entry(prop).or_default().push(Key { at, v: to as f32, ease });
        }
    }
    for k in c.keys.values_mut() {
        k.sort_by(|a, b| a.at.total_cmp(&b.at));
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flips_become_looks() {
        let of = |s: &[&str], first| rhythm(&s.iter().map(|o| turned(o)).collect::<Vec<_>>(), first);
        assert_eq!(of(&["none", "horizontal"], 0), Some((0, 0)));
        assert_eq!(of(&["none", "horizontal"], 1), Some((0, 1)));
        assert_eq!(of(&["none", "vertical"], 0), Some((1, 0)));
        assert_eq!(of(&["none", "horizontal", "rotate-180", "vertical"], 2), Some((2, 2)));
        assert_eq!(of(&["none", "vertical", "rotate-180", "horizontal"], 0), Some((3, 0)));
        assert_eq!(of(&["none", "rotate-90-cw", "rotate-180", "rotate-90-ccw"], 0), Some((5, 0)));
        assert_eq!(of(&["none", "rotate-180"], 1), Some((6, 1)));
        assert_eq!(of(&["none", "horizontal", "vertical"], 0), None);
        assert_eq!(of(&[], 0), None);
    }
}
