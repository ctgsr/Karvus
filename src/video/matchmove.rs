//! The camera of a shot: what moved in front of it says how it was moved, so a 3D scene over the
//! footage can be seen by the same camera and its objects stand in the picture. The finding is
//! EffectCraft's camera tracker; here its camera becomes keyframes of a scene.

use super::film::Op;
use super::snap::VideoSnap;
use super::study::Shots;
use anyhow::{anyhow, bail, Result};
use effectcraft_raster::Image;
use effectcraft_track::camtrack::{self, AnalyzeOpts, CameraSolve, SolveSettings, TrackAnalyzer};
use effectcraft_track::Frame;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// How large the scene is: what the camera sees is about this far from it (a screen is 1 high).
const FAR: f64 = 6.0;
/// Keyframes at most.
const MAX_KEYS: usize = 900;

pub struct Ask {
    snap: VideoSnap,
    start: f64,
    len: f64,
    /// How high the clip's box is in the frame.
    high: f64,
}

/// What came out: the edit that adds the scene, and how far off it is (pixels of the frame).
pub struct Found {
    pub ops: Vec<Op>,
    pub off: f64,
}

impl Ask {
    pub fn new(snap: &VideoSnap, clip: &super::film::FilmClip) -> Result<Self> {
        use super::motion::Prop;
        if clip.media_len.is_none() {
            bail!("the clip has to be a video");
        }
        let v = |p| clip.value(p, clip.start) as f64;
        let still = [Prop::X, Prop::Y, Prop::Rotate, Prop::Scale, Prop::W, Prop::H].iter().all(|p| !clip.keys.contains_key(p));
        if !still || v(Prop::X).abs() > 1e-4 || v(Prop::Y).abs() > 1e-4 || v(Prop::Rotate).abs() > 1e-3 {
            bail!("the clip has to stay in the middle of the picture, not turned (group it with the scene afterwards to move both)");
        }
        let snap = super::study::alone(snap, clip.id).ok_or_else(|| anyhow!("the clip doesn't show"))?;
        Ok(Self { high: v(Prop::H) * v(Prop::Scale) * snap.height as f64, snap, start: clip.start, len: clip.len })
    }

    pub fn run(&self, progress: &AtomicU32, cancel: &AtomicBool) -> Result<Found> {
        let shots = Shots::new(&self.snap, 960.0)?;
        let (n, size) = (shots.n, shots.size);
        let mut a = TrackAnalyzer::new(size, AnalyzeOpts { detailed: false });
        for f in 0..n {
            if cancel.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            a.push(&Frame::new(&shots.frame(None, f).unwrap_or_else(|| Image::new(size[0] as u32, size[1] as u32))));
            progress.store((f * 800 / n.max(1)) as u32, Ordering::Relaxed);
        }
        let tracks = a.finish(0.0, 1.0 / shots.fps);
        let s = camtrack::solve(&tracks, &SolveSettings::default(), Some(cancel)).map_err(|e| anyhow!("the camera can't be worked out: {} (it needs a shot that moves past things that stand still)", e.0))?;
        progress.store(1000, Ordering::Relaxed);
        self.scene(&s, shots.fps)
    }

    fn scene(&self, s: &CameraSolve, fps: f64) -> Result<Found> {
        let t = &self.snap.tempo;
        let on: Vec<usize> = (0..s.frames.len()).filter(|i| s.frames[*i].solved).collect();
        if on.len() < 2 {
            bail!("the camera can't be worked out");
        }
        // box pixels to frame pixels
        let k = self.high / s.size[1];
        let cams: Vec<[f64; 8]> = {
            let mut v: Vec<[f64; 8]> = Vec::new();
            for i in &on {
                let f = &s.frames[*i];
                let mut c = camera(f.r(), f.center, FAR);
                let fov = 2.0 * (self.snap.height as f64 * 0.5 / (f.focal * k)).atan().to_degrees();
                if let Some(l) = v.last() {
                    // (the short way round)
                    for j in [YAW, ROLL] {
                        c[j] = l[j] + (c[j] - l[j] + 180.0).rem_euclid(360.0) - 180.0;
                    }
                }
                c[FOV] = fov;
                v.push(c);
            }
            v
        };
        let step = on.len().div_ceil(MAX_KEYS).max(1);
        let beat = |i: usize| t.beat(t.secs(self.start) + i as f64 / fps) - self.start;
        let mut keys = serde_json::Map::new();
        for (j, name) in NAMES.iter().enumerate() {
            // (one number that stays the same needs no keyframes)
            let same = cams.iter().all(|c| (c[j] - cams[0][j]).abs() < 1e-4);
            let list: Vec<Value> = on.iter().zip(&cams).enumerate().filter(|(n, _)| (!same && (n % step == 0 || n + 1 == on.len())) || *n == 0).map(|(_, (i, c))| json!({ "at": beat(*i), "v": c[j], "ease": "Linear" })).collect();
            keys.insert(name.to_string(), list.into());
        }
        // something to begin with, on what is nearest the middle of the first picture
        let first = &s.frames[on[0]];
        let mid = |p: [f64; 3]| first.project(s.size, p).map_or(f64::MAX, |q| (q[0] - s.size[0] * 0.5).hypot(q[1] - s.size[1] * 0.6));
        let spot = s.points.iter().filter(|p| p.first as usize <= on[0] && p.error < 2.0).min_by(|a, b| mid(a.pos).total_cmp(&mid(b.pos))).or(s.points.first()).map(|p| place(p.pos)).unwrap_or([0.0, 0.0, -FAR]);
        let space = json!({
            "world": { "sky": false, "floor": false, "fog": 0.0, "ambient": 0.6 },
            "nodes": [{ "name": "Put me somewhere", "what": "cube", "move": { "at": { "x": spot[0], "y": spot[1], "z": spot[2], "size": 0.5 } } }],
            "shots": [{ "at": 0.0, "move": { "keys": keys } }],
        });
        let op = json!({ "op": "add", "space": space, "start": self.start, "len": self.len, "set": { "name": "In the shot" } });
        Ok(Found { ops: vec![serde_json::from_value(op)?], off: s.average_error * k })
    }
}

const NAMES: [&str; 8] = ["x", "y", "z", "yaw", "pitch", "roll", "dist", "fov"];
const YAW: usize = 3;
const ROLL: usize = 5;
const FOV: usize = 7;

/// A place of the solve (y down, z ahead) in the scene (y up, -z ahead).
fn place(p: [f64; 3]) -> [f64; 3] {
    [p[0] * FAR, -p[1] * FAR, -p[2] * FAR]
}

/// A camera (its axes are the rows of `r`: right, down, ahead) as the numbers of a shot.
fn camera(r: [[f64; 3]; 3], center: [f64; 3], dist: f64) -> [f64; 8] {
    let turn = |v: [f64; 3], s: f64| [v[0] * s, -v[1] * s, -v[2] * s];
    let (right, back) = (turn(r[0], 1.0), turn(r[2], -1.0));
    let (yaw, pitch) = (back[0].atan2(back[2]), back[1].clamp(-1.0, 1.0).asin());
    // how far it leans from level
    let ((sy, cy), (sp, cp)) = (yaw.sin_cos(), pitch.sin_cos());
    let (r0, u0) = ([cy, 0.0, -sy], [-sp * sy, cp, -sp * cy]);
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let roll = dot(right, u0).atan2(dot(right, r0));
    let eye = place(center);
    let at = [0, 1, 2].map(|k| eye[k] - back[k] * dist);
    [at[0], at[1], at[2], yaw.to_degrees(), pitch.to_degrees(), roll.to_degrees(), dist, 0.0]
}
