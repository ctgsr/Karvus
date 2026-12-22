//! Motion tracking: follow what is inside an outline through a video, so a mask, another clip or
//! the picture itself can move with it. The frames come from ffmpeg in small grey pictures; the
//! following itself is EffectCraft's mask tracker.

use super::film::{Film, FilmClip, FilmKind, Op};
use super::fxlib::LibId;
use super::mask::{flatten, Pt};
use super::media::local_input;
use super::model::{Ease, Fit};
use super::motion::Prop;
use crate::daw::tempo::Tempo;
use anyhow::{anyhow, bail, Context, Result};
use effectcraft_raster::Image;
use effectcraft_track::{fit::Model, mask::MaskTracker, Frame, Homography};
use serde::Deserialize;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// How what is followed can move.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Move,
    /// Move, turn and change size.
    #[default]
    Turn,
    /// A flat thing seen from the side (a screen, a wall).
    Flat,
}

/// What to do with the way it went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Use {
    /// The mask follows it.
    #[default]
    Mask,
    /// The clip moves against it, so it stays where it is.
    Stabilize,
    /// Another clip moves, turns and grows with it.
    Follow(u64),
    /// Another clip's four corners go on the mask's first four points.
    Pin(u64),
}

/// A piece of work for a thread.
pub struct Ask {
    path: PathBuf,
    /// Seconds of the file, from where it starts (`to` may be before `from`).
    from: f64,
    to: f64,
    fps: f64,
    size: (usize, usize),
    /// The outline, in fractions of the file's picture.
    outline: Vec<[f64; 2]>,
    how: How,
    /// For `ops`.
    clip: FilmClip,
    mask: usize,
    beat: f64,
    aspect: f64,
    frame: [f64; 2],
}

/// Where the outline went: seconds of the file, and the way from the start in fractions of the
/// file's picture.
pub type Path = Vec<(f64, Homography)>;

const SIDE: u32 = 640;
const PIECE: f64 = 2.0;

/// A fraction of a clip's box as one of its file's picture: scale and shift, each way.
fn fit(c: &FilmClip, aspect: f64, frame: [f64; 2]) -> [[f64; 2]; 2] {
    let bx = frame[0] * c.place.w as f64 / (frame[1] * c.place.h as f64);
    // the picture's size in boxes
    let (w, h) = match c.fit {
        Fit::Contain if aspect > bx => (1.0, bx / aspect),
        Fit::Contain => (aspect / bx, 1.0),
        Fit::Cover if aspect > bx => (aspect / bx, 1.0),
        Fit::Cover => (1.0, bx / aspect),
        Fit::Stretch => (1.0, 1.0),
    };
    let one = |size: f64, flip: bool| {
        let (k, o) = (1.0 / size, 0.5 - 0.5 / size);
        if flip { [-k, 1.0 - o] } else { [k, o] }
    };
    [one(w, c.flip_h), one(h, c.flip_v)]
}

fn to_pic(f: &[[f64; 2]; 2], p: [f64; 2]) -> [f64; 2] {
    [p[0] * f[0][0] + f[0][1], p[1] * f[1][0] + f[1][1]]
}

fn to_box(f: &[[f64; 2]; 2], p: [f64; 2]) -> [f64; 2] {
    [(p[0] - f[0][1]) / f[0][0], (p[1] - f[1][1]) / f[1][0]]
}

impl Ask {
    /// Follow mask `mask` of a clip from beat `at` to its end, or back to its start.
    pub fn new(film: &Film, clip: u64, mask: usize, at: f64, back: bool, how: How, t: &Tempo, frame: [f64; 2]) -> Result<Self> {
        let c = film.all_clips().find(|c| c.id == clip).ok_or_else(|| anyhow!("no clip {clip}"))?;
        let m = c.masks.get(mask).ok_or_else(|| anyhow!("the clip has no mask {mask}: draw one around what to follow"))?;
        let path = match &c.kind {
            FilmKind::Media(p) if c.media_len.is_some() => p.clone(),
            _ => bail!("only a video can be followed"),
        };
        let p = &c.place;
        let plain = c.crop == [0.0; 4] && p.zoom == 1.0 && p.inner_x == 0.0 && p.inner_y == 0.0 && p.inner_rotate == 0.0 && p.drift == 0.0;
        if !plain || [Prop::Zoom, Prop::InnerX, Prop::InnerY, Prop::InnerRotate, Prop::Time, Prop::W, Prop::H].iter().any(|p| c.keys.contains_key(p)) {
            bail!("take its crop, what is set inside its box, and keyframes of its time and box size away first (or group it afterwards and do them there)");
        }
        let info = super::media::probe(&path)?;
        let (w, h) = (info.width.max(1) as f64, info.height.max(1) as f64);
        let k = (SIDE as f64 / w.max(h)).min(1.0);
        let size = (((w * k / 2.0).round() * 2.0).max(16.0) as usize, ((h * k / 2.0).round() * 2.0).max(16.0) as usize);
        let at = at.clamp(c.start, c.end());
        let src = |beat: f64| c.src_first(t) + t.dur(c.start, beat) * c.rate();
        let f = fit(c, w / h, frame);
        let outline: Vec<[f64; 2]> = flatten(&m.shape(at - c.start), true, 1.0, 1.0).iter().map(|p| to_pic(&f, [p[0] as f64, p[1] as f64])).collect();
        if outline.len() < 3 {
            bail!("the mask needs at least three points");
        }
        let fps = if info.fps > 0.0 { info.fps } else { 30.0 }.min(30.0 * c.speed.max(1.0)).min(60.0);
        let frame = [frame[0], frame[1]];
        Ok(Self { path, from: src(at), to: src(if back { c.start } else { c.end() }), fps, size, outline, how, clip: c.clone(), mask, beat: at, aspect: w / h, frame })
    }

    /// Whether it got to the end.
    pub fn whole(&self, path: &Path) -> bool {
        path.last().is_some_and(|p| (p.0 - self.to).abs() < 2.5 / self.fps)
    }

    /// Do it (on a thread). Stops where it loses it.
    pub fn run(&self, progress: &AtomicU32, cancel: &AtomicBool) -> Result<Path> {
        let (w, h) = (self.size.0 as f64, self.size.1 as f64);
        let model = match self.how {
            How::Move => Model::Translation,
            How::Turn => Model::Similarity,
            How::Flat => Model::Homography,
        };
        let outline = self.outline.iter().map(|p| [p[0] * w, p[1] * h]).collect::<Vec<_>>();
        let mut tr: Option<MaskTracker> = None;
        let mut all = Homography::IDENTITY;
        let mut out: Path = Vec::new();
        // pixels to fractions and back, around a motion in pixels
        let frac = |m: &Homography| {
            let s = [w, h, 1.0];
            let mut r = m.0;
            r.iter_mut().enumerate().for_each(|(i, row)| row.iter_mut().enumerate().for_each(|(j, v)| *v *= s[j] / s[i]));
            Homography(r)
        };
        let total = (self.to - self.from).abs().max(1e-6);
        let mut each = |secs: f64, img: Image| {
            let f = Frame::new(&img);
            match &mut tr {
                None => tr = Some(MaskTracker::new(model, outline.clone(), &f)),
                Some(t) => match t.step(&f) {
                    Some(s) => all = s.motion.then_after(&all),
                    None => return false,
                },
            }
            out.push((secs, frac(&all)));
            progress.store(((secs - self.from).abs() / total * 1000.0) as u32, Ordering::Relaxed);
            !cancel.load(Ordering::Relaxed)
        };
        if self.to >= self.from {
            self.frames(self.from, self.to, &mut each)?;
        } else {
            // backwards: a piece at a time, each turned round
            let mut hi = self.from + 0.5 / self.fps;
            let mut go = true;
            while go && hi > self.to {
                let lo = (hi - PIECE).max(self.to);
                let mut v = Vec::new();
                self.frames(lo, hi, &mut |s, i| {
                    v.push((s, i));
                    true
                })?;
                go = v.into_iter().rev().filter(|x| x.0 < hi).all(|(s, i)| each(s, i));
                hi = lo;
            }
        }
        if cancel.load(Ordering::Relaxed) {
            bail!("stopped");
        }
        if out.len() < 2 {
            bail!("nothing in the mask to hold on to: put it around something with corners or a pattern");
        }
        Ok(out)
    }

    /// The frames of a stretch, until `f` has enough.
    fn frames(&self, from: f64, to: f64, f: &mut dyn FnMut(f64, Image) -> bool) -> Result<()> {
        let (w, h) = self.size;
        let mut child = Command::new(super::tool("ffmpeg"))
            .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file", "-ss", &format!("{:.4}", from.max(0.0)), "-t", &format!("{:.4}", (to - from).max(1.0 / self.fps)), "-i"])
            .arg(local_input(&self.path)?)
            .args(["-an", "-vf", &format!("fps={:.4},scale={w}:{h}", self.fps), "-f", "rawvideo", "-pix_fmt", "gray", "-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .context("running ffmpeg (is ffmpeg installed?)")?;
        let mut o = child.stdout.take().context("ffmpeg gives no picture")?;
        let mut buf = vec![0u8; w * h];
        let mut n = 0;
        while o.read_exact(&mut buf).is_ok() {
            let mut i = Image::new(w as u32, h as u32);
            i.data.iter_mut().zip(&buf).for_each(|(p, v)| {
                let v = *v as f32 / 255.0;
                *p = [v, v, v, 1.0];
            });
            if !f(from + n as f64 / self.fps, i) {
                break;
            }
            n += 1;
        }
        let _ = child.kill();
        let _ = child.wait();
        Ok(())
    }

    /// The edits that use it. `film` may have changed since: what is gone is an error.
    pub fn ops(&self, film: &Film, path: &Path, what: Use, t: &Tempo) -> Result<Vec<Op>> {
        let c = film.all_clips().find(|c| c.id == self.clip.id).ok_or_else(|| anyhow!("the clip is gone"))?;
        let f = fit(&self.clip, self.aspect, self.frame);
        let (a, end) = (self.clip.start, self.clip.end());
        let beat = |s: f64| t.add_secs(a, (s - self.clip.src_first(t)) / self.clip.rate()).clamp(a, end - 1e-6);
        // a place in the frame (pixels), for a fraction of the clip's box, at a beat
        let place = |c: &FilmClip, b: f64| {
            let v = |p: Prop| c.value(p, b) as f64;
            let (sn, cs) = v(Prop::Rotate).to_radians().sin_cos();
            let (w, h, s) = (v(Prop::W) * self.frame[0], v(Prop::H) * self.frame[1], v(Prop::Scale));
            let o = [v(Prop::X) * self.frame[0], v(Prop::Y) * self.frame[1]];
            move |p: [f64; 2]| {
                let q = [(p[0] - 0.5) * w * s, (p[1] - 0.5) * h * s];
                [o[0] + q[0] * cs - q[1] * sn, o[1] + q[0] * sn + q[1] * cs]
            }
        };
        let moved = |m: &Homography, p: [f64; 2]| to_box(&f, m.apply(to_pic(&f, p)));
        let key = |clip: u64, prop: Prop, at: f64, v: f64| Op::SetKey { clip, prop, at, value: Some(v as f32), ease: Some(Ease::Linear) };
        let shape = self.clip.masks[self.mask].shape(self.beat - a);
        let mid = {
            let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
            for p in &self.outline {
                for k in 0..2 {
                    (lo[k], hi[k]) = (lo[k].min(p[k]), hi[k].max(p[k]));
                }
            }
            to_box(&f, [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0])
        };
        // where the middle is, and how far it turned and grew, in frame pixels
        let turn = |c: &FilmClip, b: f64, m: &Homography| {
            let to = place(c, b);
            let d = 0.02;
            let at = |x: f64, y: f64| to(moved(m, [mid[0] + x, mid[1] + y]));
            let (l, r) = (at(-d, 0.0), at(d, 0.0));
            let (dx, dy) = (r[0] - l[0], r[1] - l[1]);
            (at(0.0, 0.0), dy.atan2(dx).to_degrees(), dx.hypot(dy))
        };
        let near = |v: f64, by: f64| by + (v - by + 180.0).rem_euclid(360.0) - 180.0;
        let mut ops = Vec::new();
        match what {
            Use::Mask => {
                if c.masks.len() <= self.mask {
                    bail!("the mask is gone");
                }
                for (s, m) in path {
                    let points: Vec<Pt> = shape
                        .iter()
                        .map(|p| {
                            let go = |x: f32, y: f32| moved(m, [x as f64, y as f64]);
                            let (q, i, o) = (go(p.x, p.y), go(p.x + p.ix, p.y + p.iy), go(p.x + p.ox, p.y + p.oy));
                            Pt { x: q[0] as f32, y: q[1] as f32, ix: (i[0] - q[0]) as f32, iy: (i[1] - q[1]) as f32, ox: (o[0] - q[0]) as f32, oy: (o[1] - q[1]) as f32 }
                        })
                        .collect();
                    let at = beat(*s);
                    ops.push(Op::SetMask { clip: c.id, mask: self.mask, set: serde_json::Value::Null, points: Some(points), at: Some(at), key: true });
                    ops.push(Op::MoveMaskKey { clip: c.id, mask: self.mask, at, to: Some(at), ease: Some(Ease::Linear) });
                }
            }
            Use::Stabilize => {
                let here = |p: Prop| c.value(p, self.beat) as f64;
                let (x0, y0, r0, s0) = (here(Prop::X), here(Prop::Y), here(Prop::Rotate), here(Prop::Scale));
                let mut still = c.clone();
                [Prop::X, Prop::Y, Prop::Scale, Prop::Rotate].iter().for_each(|p| {
                    still.keys.remove(p);
                });
                (still.x, still.y, still.rotate, still.scale) = (x0 as f32, y0 as f32, r0 as f32, s0 as f32);
                let (was, a0, l0) = turn(&still, self.beat, &Homography::IDENTITY);
                let o = [x0 * self.frame[0], y0 * self.frame[1]];
                let mut last = 0.0;
                for (s, m) in path {
                    let (p, an, l) = turn(&still, self.beat, m);
                    let at = beat(*s);
                    last = near(an - a0, last);
                    let (sc, ro) = if self.how == How::Move { (1.0, 0.0) } else { (l0 / l.max(1e-9), -last) };
                    // its middle goes round the picture's, then back to where it was
                    let (sn, cs) = ro.to_radians().sin_cos();
                    let q = [(p[0] - o[0]) * sc, (p[1] - o[1]) * sc];
                    let to = [was[0] - (q[0] * cs - q[1] * sn), was[1] - (q[0] * sn + q[1] * cs)];
                    ops.push(key(c.id, Prop::X, at, to[0] / self.frame[0]));
                    ops.push(key(c.id, Prop::Y, at, to[1] / self.frame[1]));
                    if self.how != How::Move {
                        ops.push(key(c.id, Prop::Scale, at, s0 * sc));
                        ops.push(key(c.id, Prop::Rotate, at, r0 + ro));
                    }
                }
            }
            Use::Follow(id) => {
                let k = film.all_clips().find(|x| x.id == id).ok_or_else(|| anyhow!("no clip {id}"))?;
                if k.id == c.id {
                    bail!("a clip can't follow itself: stabilize it instead");
                }
                let here = |p: Prop| k.value(p, self.beat) as f64;
                let (x0, y0, r0, s0) = (here(Prop::X) * self.frame[0], here(Prop::Y) * self.frame[1], here(Prop::Rotate), here(Prop::Scale));
                let (was, a0, l0) = turn(c, self.beat, &Homography::IDENTITY);
                let mut last = 0.0;
                for (s, m) in path {
                    let at = beat(*s);
                    let (p, an, l) = turn(c, at, m);
                    last = near(an - a0, last);
                    let (sc, ro) = if self.how == How::Move { (1.0, 0.0) } else { (l / l0.max(1e-9), last) };
                    let (sn, cs) = ro.to_radians().sin_cos();
                    let q = [(x0 - was[0]) * sc, (y0 - was[1]) * sc];
                    ops.push(key(id, Prop::X, at, (p[0] + q[0] * cs - q[1] * sn) / self.frame[0]));
                    ops.push(key(id, Prop::Y, at, (p[1] + q[0] * sn + q[1] * cs) / self.frame[1]));
                    if self.how != How::Move {
                        ops.push(key(id, Prop::Scale, at, s0 * sc));
                        ops.push(key(id, Prop::Rotate, at, r0 + ro));
                    }
                }
            }
            Use::Pin(id) => {
                let k = film.all_clips().find(|x| x.id == id).ok_or_else(|| anyhow!("no clip {id}"))?;
                if k.id == c.id || shape.len() != 4 {
                    bail!("the corners of another clip go on a mask of four points (a rectangle, dragged to them)");
                }
                let kind = super::fx::VideoFxType::Lib(LibId::find("ec.distort.cornerpin").ok_or_else(|| anyhow!("no Corner Pin effect"))?);
                let fx = k.fx.iter().find(|x| x.kind == kind).ok_or_else(|| anyhow!("the clip needs a Corner Pin effect"))?;
                // the mask's points: which one is nearest each corner of its own box
                let mut left: Vec<[f64; 2]> = shape.iter().map(|p| [p.x as f64, p.y as f64]).collect();
                let by = |f: &dyn Fn(&[f64; 2]) -> f64, left: &mut Vec<[f64; 2]>| {
                    let i = (0..left.len()).min_by(|a, b| f(&left[*a]).total_cmp(&f(&left[*b]))).unwrap_or(0);
                    left.remove(i)
                };
                let ul = by(&|p| p[0] + p[1], &mut left);
                let lr = by(&|p| -p[0] - p[1], &mut left);
                let ur = by(&|p| p[1] - p[0], &mut left);
                let ll = by(&|_| 0.0, &mut left);
                for (s, m) in path {
                    let at = beat(*s);
                    let to = place(c, at);
                    let v = |p: Prop| k.value(p, at) as f64;
                    let (sn, cs) = (-v(Prop::Rotate)).to_radians().sin_cos();
                    for (name, p) in [("Upper Left", ul), ("Upper Right", ur), ("Lower Left", ll), ("Lower Right", lr)] {
                        let q = to(moved(m, p));
                        // back into the other clip's box
                        let d = [q[0] - v(Prop::X) * self.frame[0], q[1] - v(Prop::Y) * self.frame[1]];
                        let r = [d[0] * cs - d[1] * sn, d[0] * sn + d[1] * cs];
                        let s = v(Prop::Scale).max(1e-6);
                        let at2 = [r[0] / (v(Prop::W) * self.frame[0] * s) + 0.5, r[1] / (v(Prop::H) * self.frame[1] * s) + 0.5];
                        for (axis, x) in [(" X", at2[0]), (" Y", at2[1])] {
                            ops.push(Op::SetFxKey { clip: id, fx: fx.id, param: format!("{name}{axis}"), at, value: Some(x as f32), ease: Some(Ease::Linear) });
                        }
                    }
                }
            }
        }
        Ok(ops)
    }
}
