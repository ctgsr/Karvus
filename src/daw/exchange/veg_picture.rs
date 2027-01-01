//! The video half of a VEGAS project, as a film: one film track for each video track (two
//! where its events overlap), with pan / crop, track motion and effects as keyframes.
//!
//! How VEGAS places a picture: the crop's window is fitted into the frame, and nothing outside
//! of the window shows; the picture turns against the window, and a window with a negative side
//! mirrors what is in it. Then the track's motion moves, sizes and turns that whole frame, and
//! then its parent's.

use super::veg::{self, Event, Key as VegKey, Line, Mix, Motion, Source, Track, Veg};
use super::veg_fx;
use super::veg_sound::{ease, Opened};
use super::*;
use crate::video::film::{Film, FilmClip, FilmKind, FilmTrack, Matte};
use crate::video::fx::{BlendMode, VideoFx};
use crate::video::model::{Ease, Fit as Fill};
use crate::video::motion::{Key, Prop};
use crate::video::text::{text_source, TextSpec};

/// What a clip's look is made of, in the order of `Shot::at`.
const PROPS: [Prop; 10] = [Prop::X, Prop::Y, Prop::W, Prop::H, Prop::Rotate, Prop::Zoom, Prop::InnerX, Prop::InnerY, Prop::InnerRotate, Prop::Opacity];
type Values = [f64; 10];
/// How far off each may be between two keyframes.
const NEAR: Values = [0.002, 0.002, 0.002, 0.002, 0.2, 0.005, 0.002, 0.002, 0.2, 0.005];
/// Just before a moment (seconds).
const BEFORE: f64 = 1e-6;
/// Keyframes of one clip.
const MAX_KEYS: usize = 4_000;

/// Where something keyframed is at `t`.
fn at<T: Copy, const N: usize>(keys: &[VegKey<T>], t: f64, parts: impl Fn(T) -> [f64; N]) -> Option<[f64; N]> {
    let i = keys.partition_point(|k| k.t <= t);
    let Some(a) = i.checked_sub(1).map(|i| &keys[i]) else { return keys.first().map(|k| parts(k.v)) };
    let (x, Some(b)) = (parts(a.v), keys.get(i)) else { return Some(parts(a.v)) };
    let (y, u) = (parts(b.v), a.curve.at((t - a.t) / (b.t - a.t).max(1e-9)));
    Some(std::array::from_fn(|i| x[i] + (y[i] - x[i]) * u))
}

/// An event and all that moves it.
struct Shot<'a> {
    e: &'a Event,
    /// The frame, in pixels.
    frame: (f64, f64),
    motion: Option<&'a Motion>,
    parent: Option<&'a Motion>,
    /// Envelopes of its opacity, and the rest of it.
    lines: Vec<&'a [VegKey<f64>]>,
    opacity: f64,
    /// A plain colour: it has no picture to show a part of.
    color: bool,
    /// The middle of a text, from the middle of its picture.
    shift: [f64; 2],
}

impl<'a> Shot<'a> {
    fn new(e: &'a Event, t: &'a Track, parent: Option<&'a Motion>, frame: (f64, f64)) -> Self {
        let lines = t.lines.iter().filter(|l| l.0 == Line::Level).map(|l| &l.1[..]).collect();
        Self { e, frame, motion: t.motion.as_ref(), parent, lines, opacity: 1.0, color: false, shift: [0.0; 2] }
    }

    /// Its look at a moment of the song, and whether it is mirrored.
    fn at(&self, t: f64) -> (Values, (bool, bool)) {
        let (fw, fh) = self.frame;
        let (sw, sh) = self.e.size.unwrap_or(self.frame);
        let [w, h, cx, cy, rot] = at(&self.e.crop, t - self.e.start, |c| [c.w, c.h, c.cx, c.cy, c.rot]).unwrap_or([sw, sh, sw / 2.0, sh / 2.0, 0.0]);
        let mut flip = (w < 0.0, h < 0.0);
        let (aw, ah) = (w.abs().max(1.0), h.abs().max(1.0));
        let scale = (fw / aw).min(fh / ah);
        // the window, and how the picture lies in it
        let (mut bw, mut bh) = (aw * scale, ah * scale);
        let (s, c) = rot.sin_cos();
        let (dx, dy) = ((sw * (0.5 + self.shift[0]) - cx) * scale, (sh * (0.5 + self.shift[1]) - cy) * scale);
        let (mut ix, mut iy) = (c * dx + s * dy, c * dy - s * dx);
        if flip.0 {
            ix = -ix;
        }
        if flip.1 {
            iy = -iy;
        }
        // (turned first and mirrored then is mirrored first and turned the other way)
        let mut turn = if flip.0 != flip.1 { rot } else { -rot }.to_degrees();
        if let Some(p) = self.parent {
            // a child's frame has its parent's shape
            bw = bw.min(if p.base > 0.0 { p.base * fh } else { fw });
        }
        let (mut x, mut y, mut rotate) = (0.0, 0.0, 0.0);
        let mut zoom = scale / (bw / sw).min(bh / sh);
        if self.color {
            let (pw, ph) = (sw * scale, sh * scale);
            zoom = 1.0;
            if turn.abs() < 1e-6 {
                // what is in the window of it
                let cut = |i: f64, p: f64, b: f64| ((i - p / 2.0).max(-b / 2.0), (i + p / 2.0).min(b / 2.0));
                let ((l, r), (u, d)) = (cut(ix, pw, bw), cut(iy, ph, bh));
                (x, y, bw, bh) = ((l + r) / 2.0, (u + d) / 2.0, (r - l).max(0.0), (d - u).max(0.0));
            } else {
                (x, y, bw, bh, rotate) = (ix, iy, pw, ph, turn);
            }
            (ix, iy, turn) = (0.0, 0.0, 0.0);
        }
        let (mut in_x, mut in_y) = (ix / bw.max(1e-6), iy / bh.max(1e-6));
        for (m, own) in [(self.motion, true), (self.parent, false)] {
            let Some(m) = m else { continue };
            let Some([mx, my, mw, mh, mr]) = at(&m.keys, t, |k| [k.x, k.y, k.w, k.h, k.rot]) else { continue };
            let base = if m.base > 0.0 { m.base } else if own { fw / fh } else { 1.0 };
            let (sx, sy) = (if mw == 0.0 { 1.0 } else { mw / base }, if mh == 0.0 { 1.0 } else { mh });
            for (neg, flip, x, inner) in [(sx < 0.0, &mut flip.0, &mut x, &mut in_x), (sy < 0.0, &mut flip.1, &mut y, &mut in_y)] {
                if neg {
                    *flip = !*flip;
                    *x = -*x;
                    *inner = -*inner;
                    turn = -turn;
                    rotate = -rotate;
                }
            }
            let (sx, sy) = (sx.abs(), sy.abs());
            (bw, bh) = (bw * sx, bh * sy);
            // (against the clock, and up is positive)
            let (s, c) = (-mr).sin_cos();
            let (px, py) = (x * sx, y * sy);
            x = c * px - s * py + mx * fw / 2.0 / base;
            y = s * px + c * py - my * fh / 2.0;
            rotate -= mr.to_degrees();
        }
        let mut opacity = self.opacity;
        for l in &self.lines {
            opacity *= at(l, t, |v| [v]).map_or(1.0, |v| v[0].clamp(0.0, 1.0));
        }
        ([x / fw, y / fh, bw / fw, bh / fh, rotate, zoom, in_x, in_y, turn, opacity], flip)
    }

    /// The moments between `a` and `b` where something has a keyframe or turns over.
    fn knots(&self, a: f64, b: f64) -> Vec<f64> {
        let mut v = vec![a, b];
        v.extend(self.e.crop.iter().map(|k| k.t + self.e.start));
        for m in [self.motion, self.parent].into_iter().flatten() {
            v.extend(m.keys.iter().map(|k| k.t));
        }
        v.extend(self.lines.iter().flat_map(|l| l.iter()).map(|k| k.t));
        v.retain(|t| *t >= a && *t <= b);
        v.sort_by(f64::total_cmp);
        v.dedup_by(|b, a| *b - *a < 1e-4);
        v.truncate(MAX_KEYS);
        // (two flips in one stretch of time: found by looking a few times)
        let mut turns = Vec::new();
        for w in v.windows(2) {
            let step = |i: usize| w[0] + (w[1] - BEFORE - w[0]) * i as f64 / 8.0;
            for i in 0..8 {
                let (mut lo, mut hi) = (step(i), step(i + 1));
                let was = self.at(lo).1;
                if was == self.at(hi).1 {
                    continue;
                }
                for _ in 0..30 {
                    let m = (lo + hi) / 2.0;
                    if self.at(m).1 == was { lo = m } else { hi = m }
                }
                turns.push(hi);
            }
        }
        v.extend(turns);
        v.sort_by(f64::total_cmp);
        v.dedup_by(|b, a| *b - *a < 1e-4);
        v
    }

    /// The curve of whatever moves between two knots, if it is one thing or they agree.
    fn curve(&self, t: f64) -> Option<veg::Curve> {
        fn of<T: PartialEq>(keys: &[VegKey<T>], t: f64) -> Option<veg::Curve> {
            let i = keys.partition_point(|k| k.t <= t);
            let (a, b) = (keys.get(i.checked_sub(1)?)?, keys.get(i)?);
            (a.v != b.v && a.curve != veg::Curve::Hold).then_some(a.curve)
        }
        let all = [of(&self.e.crop, t - self.e.start)].into_iter().chain([self.motion, self.parent].into_iter().flatten().map(|m| of(&m.keys, t))).chain(self.lines.iter().map(|l| of(l, t)));
        let mut all = all.flatten();
        let first = all.next()?;
        all.all(|c| c == first).then_some(first)
    }

    /// The looks over `knots` (all mirrored the same way) as values, and keyframes for those
    /// that change. `beat` counts from the clip's start.
    fn keys(&self, knots: &[f64], frame: f64, beat: &dyn Fn(f64) -> f64) -> (Values, Vec<(Prop, Vec<Key>)>) {
        let mut out: [Vec<Key>; 10] = Default::default();
        let mut put = |i: usize, t: f64, v: f64, ease: Ease| {
            let (at, v) = (beat(t), PROPS[i].clamp(v as f32));
            match out[i].last_mut() {
                // (too near to be two)
                Some(k) if at - k.at < 2e-3 => (k.v, k.ease) = (v, ease),
                _ => out[i].push(Key { at, v, ease }),
            }
        };
        let end = knots.len() - 1;
        for (n, w) in knots.windows(2).enumerate() {
            let (a, b) = (w[0], w[1] - BEFORE);
            let curve = self.curve((a + b) / 2.0).unwrap_or_default();
            let (from, to) = (self.at(a).0, self.at(b).0);
            let after = if n + 1 < end { self.at(w[1]).0 } else { to };
            // does that curve go through what is between them?
            let look: Vec<(f64, Values)> = [0.25, 0.5, 0.75].map(|u| (curve.at(u), self.at(a + (b - a) * u).0)).to_vec();
            let steps = (((b - a) / frame / 2.0).ceil()).clamp(2.0, 16.0) as usize;
            for i in 0..PROPS.len() {
                let jumps = (after[i] - to[i]).abs() > NEAR[i];
                let still = (to[i] - from[i]).abs() < NEAR[i] && look.iter().all(|l| (l.1[i] - from[i]).abs() < NEAR[i]);
                if still {
                    put(i, a, from[i], if jumps { Ease::Hold } else { Ease::Linear });
                    continue;
                }
                if look.iter().all(|(u, l)| (from[i] + (to[i] - from[i]) * u - l[i]).abs() < NEAR[i]) {
                    put(i, a, from[i], ease(curve));
                } else {
                    (0..steps).for_each(|k| {
                        let t = a + (b - a) * k as f64 / steps as f64;
                        put(i, t, self.at(t).0[i], Ease::Linear);
                    });
                }
                if jumps {
                    put(i, (b - 0.002).max(a), to[i], Ease::Hold);
                }
            }
        }
        let last = self.at(knots[end] - BEFORE).0;
        (0..PROPS.len()).for_each(|i| put(i, knots[end], last[i], Ease::Linear));
        let first = self.at(knots[0]).0;
        let moved = out.into_iter().enumerate().filter(|(i, k)| k.iter().any(|x| (x.v - k[0].v).abs() > NEAR[*i] as f32 / 2.0));
        (first, moved.map(|(i, k)| (PROPS[i], thinned(k))).collect())
    }
}

/// Without the keyframes in the middle of a stretch where nothing happens.
fn thinned(k: Vec<Key>) -> Vec<Key> {
    let mut out: Vec<Key> = Vec::with_capacity(k.len());
    for i in 0..k.len() {
        let same = i > 0 && i + 1 < k.len() && k[i - 1].v == k[i].v && k[i].v == k[i + 1].v;
        if !same {
            out.push(k[i]);
        }
    }
    out
}

/// The part of an event that is one clip: one way round, on one lane.
struct Piece {
    from: f64,
    to: f64,
    fade_in: f64,
    fade_out: f64,
}

pub(super) fn build(b: &mut Builder, v: &Opened) {
    let veg = &v.veg;
    let size = veg.size.unwrap_or((1920, 1080));
    let s = &mut b.d.project.video;
    // (what Karvus renders has even sides)
    (s.width, s.height) = (size.0.clamp(16, 8192) & !1, size.1.clamp(16, 8192) & !1);
    s.fps = veg.fps.round().clamp(1.0, 240.0) as u32;
    let extents = extents(veg);
    let mut out: Vec<Vec<FilmTrack>> = Vec::new();
    // the parent's motions and matte, while its children are read
    let mut parent: Option<(&Track, u64)> = None;
    for (i, t) in veg.tracks.iter().enumerate().filter(|(_, t)| t.video) {
        if !t.child {
            parent = None;
        }
        let kids = t.parent && veg.tracks[i + 1..].iter().find(|t| t.video).is_some_and(|n| n.child);
        let lanes = track(b, v, &extents, t, &veg::track_name(t, i), parent, kids);
        if kids {
            if t.child && parent.is_some() {
                b.lost("a parent track inside another (it has only its own motion)");
            }
            if !t.fx.is_empty() {
                b.lost("a parent track's effects on its children");
            }
            if t.mix == Mix::Multiply && lanes.len() > 1 {
                b.lost("the overlapping part of a mask");
            }
            parent = lanes.first().map(|l| (t, l.id));
        }
        out.push(lanes);
    }
    // (the first one is the topmost there, the last one here)
    let tracks: Vec<FilmTrack> = out.into_iter().rev().flatten().filter(|t| !t.clips.is_empty()).collect();
    b.d.project.video.film = Film { tracks, ..Default::default() };
}

/// How far into each file the events look, in seconds: the least it must be long.
fn extents(v: &Veg) -> HashMap<&Path, f64> {
    let mut out: HashMap<&Path, f64> = HashMap::new();
    for e in v.tracks.iter().flat_map(|t| &t.events) {
        let Some((k, s)) = e.take().and_then(|k| Some((k, v.media.get(&k.media)?))) else { continue };
        let (path, end) = match s {
            Source::File(p) => (p, (k.offset + e.len) * e.rate),
            Source::Part(p, from, len, _) => (p, from + len),
            _ => continue,
        };
        let x = out.entry(path).or_default();
        *x = x.max(end);
    }
    out
}

fn track(b: &mut Builder, v: &Opened, extents: &HashMap<&Path, f64>, t: &Track, name: &str, parent: Option<(&Track, u64)>, kids: bool) -> Vec<FilmTrack> {
    let (w, h) = (b.d.project.video.width as f64, b.d.project.video.height as f64);
    let mask = kids && t.mix == Mix::Multiply;
    let blend = match t.mix {
        _ if mask => BlendMode::Normal,
        Mix::Normal => BlendMode::Normal,
        Mix::Add => BlendMode::Add,
        Mix::Subtract => BlendMode::Subtract,
        Mix::Multiply => BlendMode::Multiply,
        Mix::Screen => BlendMode::Screen,
        Mix::Lighten => BlendMode::Lighten,
        Mix::Darken => BlendMode::Darken,
        Mix::Other(n) => {
            b.lost(format!("the blend mode {n}"));
            BlendMode::Normal
        }
    };
    let blend = BlendMode::ALL.iter().position(|m| *m == blend).unwrap_or(0) as u8;
    for m in [&t.motion, &t.parent_motion].into_iter().flatten() {
        if m.deep {
            b.lost("track motion in 3D (it is flat now)");
        }
        if m.extras {
            b.lost("a track's shadow or glow");
        }
    }
    // a parent is moved by its own parent motion, too
    let over = t.parent_motion.as_ref().or(parent.and_then(|p| p.0.parent_motion.as_ref()));
    let matte = parent.filter(|p| p.0.mix == Mix::Multiply).map(|p| Matte { track: p.1, luma: true, invert: false, show: false });

    let mut events: Vec<&Event> = t.events.iter().filter(|e| e.start < MAX_BEATS).collect();
    events.sort_by(|a, b| a.start.total_cmp(&b.start));
    // where each lane's last event is in `plan`
    let mut lanes: Vec<usize> = Vec::new();
    let mut plan: Vec<(&Event, usize, Piece)> = Vec::new();
    for e in events {
        let free = |i: &usize| plan[*i].0.end() <= e.start + 1e-4;
        let lane = lanes.iter().position(free).unwrap_or(lanes.len());
        let mut p = Piece { from: e.start, to: e.end(), fade_in: e.fade_in.0, fade_out: e.fade_out.0 };
        // a crossfade: the one on top fades, and the one under it stays as it is, if it is
        // covered (two fades at once let what is behind them through)
        let tr = t;
        let covers = |e: &Event, t: f64| {
            let (l, _) = Shot::new(e, tr, over, (w, h)).at(t);
            e.fx.is_empty() && l[0].abs() < 0.01 && l[1].abs() < 0.01 && l[2] > 0.99 && l[3] > 0.99
        };
        let near = lanes.iter().enumerate().filter(|(n, i)| *n != lane && !free(i)).max_by(|a, b| plan[*a.1].0.start.total_cmp(&plan[*b.1].0.start)).map(|x| (x.0, *x.1));
        if let Some((n, i)) = near {
            let (o, t) = (plan[i].0.end() - e.start, e.start);
            let both = plan[i].0.end() < e.end() && covers(plan[i].0, t) && covers(e, t);
            if both && lane > n {
                p.fade_in = p.fade_in.max(o);
                plan[i].2.fade_out = 0.0;
            } else if both {
                plan[i].2.fade_out = plan[i].2.fade_out.max(o);
                p.fade_in = 0.0;
            }
        }
        plan.push((e, lane, p));
        if lane == lanes.len() {
            lanes.push(plan.len() - 1);
        } else {
            lanes[lane] = plan.len() - 1;
        }
    }

    let mut out: Vec<FilmTrack> = (0..lanes.len().max(1)).map(|i| FilmTrack { id: b.d.project.video.new_id(), name: if i == 0 { name.to_string() } else { format!("{name} ({})", i + 1) }, visible: !t.muted, ..Default::default() }).collect();
    let mut lost = Vec::new();
    for (e, lane, p) in plan {
        let Some((kind, from, back, media_len, shift)) = media(b, v, extents, e) else { continue };
        let color = matches!(&kind, FilmKind::Media(p) if crate::video::source_color(p).is_some());
        let mut s = Shot { color, shift, ..Shot::new(e, t, over, (w, h)) };
        s.opacity = (e.level * e.normal).clamp(0.0, 1.0) * t.level;
        let name = e.take().map(|k| k.name.trim()).filter(|n| !n.is_empty()).map(|n| n.chars().filter(|c| !c.is_control()).take(120).collect());
        let base = FilmClip { name: name.unwrap_or_else(|| crate::video::source_label(Path::new(&label(&kind)))), kind, speed: e.rate.clamp(0.1, 10.0), reverse: back, media_len, enabled: !e.muted, blend, matte, sound_on: false, ..Default::default() };
        let uneven = [s.motion, s.parent].into_iter().flatten().any(|m| m.keys.iter().any(|k| ((k.v.w / if m.base > 0.0 { m.base } else { w / h }).abs() - k.v.h.abs()).abs() > 0.005));
        clips(b, &s, &p, t, base, from, uneven, &mut lost, &mut out[lane].clips);
    }
    // (an effect of a track is lost once, not once for each of its clips)
    let mut of_track = Vec::new();
    let cx = veg_fx::Cx { size: (w, h), beat: &|t| t };
    t.fx.iter().for_each(|f| drop(veg_fx::convert(f, &cx, &mut |s| of_track.push(s))));
    lost.into_iter().chain(of_track).for_each(|s| b.lost(s));
    out
}

fn label(k: &FilmKind) -> PathBuf {
    match k {
        // (names with backslashes are one part to a path on Linux)
        FilmKind::Media(p) if !crate::video::is_generated(p) => p.to_string_lossy().rsplit(['/', '\\']).next().unwrap_or_default().into(),
        FilmKind::Media(p) => p.clone(),
        _ => PathBuf::new(),
    }
}

/// What an event shows: the clip's kind, where in the file it starts (from the end, when it
/// runs backwards), whether it does, how long the file is, and where a text's middle is.
#[allow(clippy::type_complexity)]
fn media(b: &mut Builder, v: &Opened, extents: &HashMap<&Path, f64>, e: &Event) -> Option<(FilmKind, f64, bool, Option<f64>, [f64; 2])> {
    let take = e.take()?;
    let at = take.offset * e.rate;
    let file = |p: &Path, len: f64| {
        let here = v.files.get(p).cloned().unwrap_or_else(|| p.to_path_buf());
        let still = crate::video::is_image(&here);
        let len = match v.lens.get(p) {
            Some(l) => *l,
            None if still => None,
            // (not there: at least as long as it is used)
            None => Some(extents.get(p).copied().unwrap_or(0.0).max(len).max(0.1)),
        };
        (FilmKind::Media(here), len)
    };
    let made = |p: PathBuf, shift| Some((FilmKind::Media(p), 0.0, false, None, shift));
    let Some(source) = v.veg.media.get(&take.media) else {
        b.lost("a clip whose file the project doesn't name");
        return None;
    };
    match source {
        Source::File(p) => {
            let (k, len) = file(p, 0.0);
            Some((k, if len.is_some() { at } else { 0.0 }, false, len, [0.0; 2]))
        }
        Source::Part(p, from, len, back) => {
            let (k, whole) = file(p, from + len);
            // (backwards: the time it starts at, going down)
            Some((k, if *back { from + len - at } else { from + at }, *back && whole.is_some(), whole, [0.0; 2]))
        }
        Source::Color(c) => made(crate::video::color_source(*c), [0.0; 2]),
        Source::Text(t) => {
            // (a font's whole height is about 1.17 times the size it is called by)
            let spec = TextSpec { text: t.text.chars().take(4000).collect(), size: (t.size * 1.17) as f32, color: veg::bytes(t.color), outline_w: t.outline as f32, outline: veg::bytes(t.outline_color), align: t.align, font: None, bg: t.back.map(veg::bytes) };
            made(text_source(&spec), [t.at[0] - 0.5, t.at[1] - 0.5])
        }
        Source::Drawn(n) => {
            b.lost(format!("the generated picture {n}"));
            None
        }
    }
}

/// The clips an event becomes: one, or more when it is mirrored on the way.
#[allow(clippy::too_many_arguments)]
fn clips(b: &mut Builder, s: &Shot, p: &Piece, t: &Track, base: FilmClip, from: f64, uneven: bool, lost: &mut Vec<String>, out: &mut Vec<FilmClip>) {
    let tempo = b.tempo.clone();
    let fps = b.d.project.video.fps.max(1) as f64;
    let (mut from, mut start) = (from, p.from);
    if from < 0.0 && !base.reverse && base.media_len.is_some() {
        // (before the file's first picture there is none)
        start += -from / base.speed;
        from = 0.0;
    }
    if start >= p.to - 1e-4 {
        return;
    }
    let knots = s.knots(start, p.to);
    // the stretches that are mirrored the same way
    let way = |w: &[f64]| s.at((w[0] + w[1]) / 2.0).1;
    let mut parts: Vec<(Vec<f64>, (bool, bool))> = Vec::new();
    for w in knots.windows(2) {
        match parts.last_mut() {
            Some((k, f)) if *f == way(w) => k.push(w[1]),
            _ => parts.push((w.to_vec(), way(w))),
        }
    }
    let many = parts.len();
    for (n, (knots, flip)) in parts.into_iter().enumerate() {
        let (a, z) = (knots[0], knots[knots.len() - 1]);
        let (from_beat, to_beat) = (tempo.beat(a), tempo.beat(z));
        if to_beat - from_beat < 1e-3 {
            continue;
        }
        if b.clips >= MAX_CLIPS {
            b.lost("a clip (too many)");
            return;
        }
        b.clips += 1;
        // (times before the song's start count backwards at its first tempo)
        let beat = |t: f64| if t < 0.0 { t * tempo.bpm(0.0) / 60.0 - from_beat } else { tempo.beat(t) - from_beat };
        let mut c = FilmClip { id: b.d.project.video.new_id(), start: from_beat, len: to_beat - from_beat, flip_h: flip.0, flip_v: flip.1, fit: if s.color || uneven { Fill::Stretch } else { Fill::Contain }, ..base.clone() };
        // where the file is then; a reversed clip says where it ends up
        let gone = (a - start) * c.speed;
        let plays = (z - a) * c.speed;
        c.src_in = if c.reverse { from - gone - plays } else { from + gone }.max(0.0);
        if c.media_len.is_none() {
            c.src_in = 0.0;
        } else if let Some(m) = c.media_len.as_mut() {
            *m = m.max(0.05);
            if c.src_in + plays > *m + 0.05 {
                lost.push("the rest of a clip that is longer than its video (VEGAS starts it again)".into());
            }
        }
        if n == 0 {
            c.fade_in = (tempo.beat(start + p.fade_in) - from_beat).clamp(0.0, c.len);
        }
        if n + 1 == many {
            c.fade_out = (to_beat - tempo.beat((p.to - p.fade_out).max(0.0))).clamp(0.0, c.len - c.fade_in);
        }
        let (look, keys) = s.keys(&knots, 1.0 / fps, &beat);
        PROPS.iter().zip(look).for_each(|(p, v)| p.set(&mut c, v as f32));
        c.keys = keys.into_iter().collect();
        let frame = s.frame;
        let own = |t: f64| beat(s.e.start + t);
        let mut fx: Vec<VideoFx> = s.e.fx.iter().filter_map(|f| veg_fx::convert(f, &veg_fx::Cx { size: frame, beat: &own }, &mut |s| lost.push(s))).collect();
        fx.extend(t.fx.iter().filter_map(|f| veg_fx::convert(f, &veg_fx::Cx { size: frame, beat: &beat }, &mut |_| {})));
        for (i, f) in fx.iter_mut().enumerate() {
            f.id = i as u64 + 1;
        }
        c.fx = fx;
        out.push(c);
    }
}
