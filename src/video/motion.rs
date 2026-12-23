//! Movement of film clips: keyframes on what places and shows a clip, and hits, where the
//! notes of a track push a value that then settles back.

use super::film::FilmClip;
use super::formula::{Bound, Find, Formula, Span};
use super::model::{Ease, Lens, Roam};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// What can move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Prop {
    X,
    Y,
    W,
    H,
    Scale,
    Rotate,
    Opacity,
    Zoom,
    InnerX,
    InnerY,
    InnerRotate,
    /// Which second of its file a video shows; without keyframes it just plays.
    Time,
}

impl Prop {
    pub const ALL: [Prop; 12] = [Prop::X, Prop::Y, Prop::W, Prop::H, Prop::Scale, Prop::Rotate, Prop::Opacity, Prop::Zoom, Prop::InnerX, Prop::InnerY, Prop::InnerRotate, Prop::Time];
    pub fn label(self) -> &'static str {
        match self {
            Prop::X => "Across",
            Prop::Y => "Down",
            Prop::W => "Width",
            Prop::H => "Height",
            Prop::Scale => "Size",
            Prop::Rotate => "Turn",
            Prop::Opacity => "Opacity",
            Prop::Zoom => "Zoom inside",
            Prop::InnerX => "Across inside",
            Prop::InnerY => "Down inside",
            Prop::InnerRotate => "Turn inside",
            Prop::Time => "Time",
        }
    }
    pub fn is_angle(self) -> bool {
        matches!(self, Prop::Rotate | Prop::InnerRotate)
    }
    pub fn range(self) -> (f32, f32) {
        match self {
            Prop::X | Prop::Y | Prop::InnerX | Prop::InnerY => (-10.0, 10.0),
            Prop::W | Prop::H => (0.01, 10.0),
            Prop::Scale | Prop::Zoom => (0.01, 20.0),
            Prop::Rotate | Prop::InnerRotate => (-36_000.0, 36_000.0),
            Prop::Opacity => (0.0, 1.0),
            Prop::Time => (0.0, 1e6),
        }
    }
    pub fn clamp(self, v: f32) -> f32 {
        let (lo, hi) = self.range();
        v.clamp(lo, hi)
    }
    /// The value where nothing is changed.
    pub fn home(self) -> f32 {
        match self {
            Prop::W | Prop::H | Prop::Scale | Prop::Opacity | Prop::Zoom => 1.0,
            _ => 0.0,
        }
    }
    /// The clip's own value (used while it has no keyframes).
    pub fn of(self, c: &FilmClip) -> f32 {
        match self {
            Prop::X => c.x,
            Prop::Y => c.y,
            Prop::W => c.place.w,
            Prop::H => c.place.h,
            Prop::Scale => c.scale,
            Prop::Rotate => c.rotate,
            Prop::Opacity => c.opacity,
            Prop::Zoom => c.place.zoom,
            Prop::InnerX => c.place.inner_x,
            Prop::InnerY => c.place.inner_y,
            Prop::InnerRotate => c.place.inner_rotate,
            Prop::Time => c.src_in as f32,
        }
    }
    pub fn set(self, c: &mut FilmClip, v: f32) {
        let v = self.clamp(v);
        *match self {
            Prop::X => &mut c.x,
            Prop::Y => &mut c.y,
            Prop::W => &mut c.place.w,
            Prop::H => &mut c.place.h,
            Prop::Scale => &mut c.scale,
            Prop::Rotate => &mut c.rotate,
            Prop::Opacity => &mut c.opacity,
            Prop::Zoom => &mut c.place.zoom,
            Prop::InnerX => &mut c.place.inner_x,
            Prop::InnerY => &mut c.place.inner_y,
            Prop::InnerRotate => &mut c.place.inner_rotate,
            Prop::Time => {
                c.src_in = v as f64;
                return;
            }
        } = v;
    }
}

/// The clip's box and the picture inside it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    /// Size of the box, in frame widths / heights.
    pub w: f32,
    pub h: f32,
    /// The picture in the box: zoomed, moved (in box widths / heights) and turned.
    pub zoom: f32,
    pub inner_x: f32,
    pub inner_y: f32,
    pub inner_rotate: f32,
    /// Wander around its place by this much of the box, once per this many beats.
    pub drift: f32,
    pub drift_beats: f32,
}

impl Default for Place {
    fn default() -> Self {
        Self { w: 1.0, h: 1.0, zoom: 1.0, inner_x: 0.0, inner_y: 0.0, inner_rotate: 0.0, drift: 0.0, drift_beats: Roam::default().drift_beats }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Key {
    /// Beats from the clip's start (outside it after a trim).
    pub at: f64,
    pub v: f32,
    /// How it goes from here to the next one.
    #[serde(default)]
    pub ease: Ease,
}

pub type Keys = BTreeMap<Prop, Vec<Key>>;
pub type Formulas = BTreeMap<Prop, Formula>;

/// Keyframes nearer than this (beats) are the same one.
pub const KEY_EPS: f64 = 1e-3;

/// The value of a keyframed property `at` beats into the clip.
pub fn value(keys: &[Key], at: f64) -> Option<f32> {
    let n = keys.partition_point(|k| k.at <= at);
    let Some(a) = n.checked_sub(1).map(|i| keys[i]) else { return keys.first().map(|k| k.v) };
    let Some(b) = keys.get(n) else { return Some(a.v) };
    let p = a.ease.apply((at - a.at) / (b.at - a.at).max(1e-9), false) as f32;
    Some(a.v + (b.v - a.v) * p)
}

pub fn set_key(keys: &mut Keys, prop: Prop, k: Key) {
    let v = keys.entry(prop).or_default();
    put_key(v, Key { v: prop.clamp(k.v), ..k });
}

pub fn put_key(v: &mut Vec<Key>, k: Key) {
    v.retain(|x| (x.at - k.at).abs() > KEY_EPS);
    let i = v.partition_point(|x| x.at < k.at);
    v.insert(i, k);
}

/// Every note of a track pushes a value of the clip, which settles back.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hit {
    /// The project's track (its index in project files).
    pub track: u64,
    pub prop: Prop,
    /// Added at the note, in the property's unit; for sizes and zoom a share of the value.
    pub amount: f32,
    /// Seconds until it is back.
    #[serde(default = "hit_secs")]
    pub secs: f32,
    /// Every other note pushes the other way.
    #[serde(default)]
    pub alternate: bool,
}

fn hit_secs() -> f32 {
    0.25
}

impl Hit {
    pub fn is_sane(&self) -> bool {
        self.amount.is_finite() && self.secs.is_finite() && self.secs > 0.0
    }
}

/// When a track's notes start: seconds and velocity (0..1), chords once.
pub type Onsets = Arc<Vec<(f64, f32)>>;

/// How a clip moves, as the compositor uses it.
#[derive(Clone, Debug, Default)]
pub struct Motion {
    pub base: [f32; 12],
    pub keys: Keys,
    pub hits: Vec<(Hit, Onsets)>,
    /// Worked out last, over the rest.
    pub formulas: Vec<(Prop, Bound)>,
    /// The clip's start.
    pub beat: f64,
}

impl Motion {
    pub fn of(c: &FilmClip, span: Span, find: &mut dyn Find) -> Self {
        let formulas = c.formulas.iter().filter_map(|(p, f)| Some((*p, f.bind(span, *p as u32, find)?))).collect();
        Self { formulas, base: Prop::ALL.map(|p| p.of(c)), keys: c.keys.clone(), hits: c.hits.iter().filter_map(|h| Some((*h, find.onsets(h.track)?))).collect(), beat: c.start }
    }

    /// How much work a value is for a formula that looks at it.
    pub fn steps(&self, p: Prop) -> usize {
        1 + self.hits.len() + self.formulas.iter().filter(|f| f.0 == p).map(|f| f.1.steps).sum::<usize>()
    }
    /// Seconds at which something may be at its largest: notes it listens to.
    pub fn moments(&self) -> Box<dyn Iterator<Item = f64> + '_> {
        Box::new(self.hits.iter().flat_map(|h| h.1.iter().map(|n| n.0)).chain(self.formulas.iter().flat_map(|f| f.1.notes())))
    }

    /// The value of `p` at `t` seconds, which is `beat`.
    pub fn at(&self, p: Prop, t: f64, beat: f64) -> f32 {
        let mut v = self.keys.get(&p).and_then(|k| value(k, beat - self.beat)).unwrap_or(self.base[p as usize]);
        for (h, on) in self.hits.iter().filter(|h| h.0.prop == p) {
            let Some(i) = on.partition_point(|o| o.0 <= t + 1e-6).checked_sub(1) else { continue };
            let left = (1.0 - (t - on[i].0).max(0.0) as f32 / h.secs).clamp(0.0, 1.0);
            let by = h.amount * on[i].1 * left * left * if h.alternate && i % 2 == 1 { -1.0 } else { 1.0 };
            v = if p.home() == 1.0 && p != Prop::Opacity { v * (1.0 + by) } else { v + by };
        }
        p.clamp(match self.formulas.iter().find(|f| f.0 == p) {
            Some((_, f)) => f.at(p.clamp(v), t, beat),
            None => v,
        })
    }

    /// The media second shown at a beat, when keyframes say so.
    pub fn time(&self, beat: f64) -> Option<f64> {
        self.keys.get(&Prop::Time).and_then(|k| value(k, beat - self.beat)).map(|v| v as f64)
    }

    /// The box in a `w` × `h` frame, its opacity, and how the picture sits in it.
    pub fn place(&self, t: f64, beat: f64, w: f32, h: f32) -> ([f32; 4], f32, Lens, f32) {
        let v = |p| self.at(p, t, beat);
        let (cx, cy) = (w * (0.5 + v(Prop::X)), h * (0.5 + v(Prop::Y)));
        let s = v(Prop::Scale) * 0.5;
        let (hw, hh) = (w * v(Prop::W) * s, h * v(Prop::H) * s);
        let lens = Lens { zoom: v(Prop::Zoom), x: v(Prop::InnerX), y: v(Prop::InnerY), rotate: v(Prop::InnerRotate), ..Default::default() };
        ([cx - hw, cy - hh, cx + hw, cy + hh], v(Prop::Opacity), lens, v(Prop::Rotate))
    }

    /// The most `p` gets to; with a formula, at these moments (seconds, beat).
    pub fn most(&self, p: Prop, at: &[(f64, f64)]) -> f32 {
        if self.formulas.iter().any(|f| f.0 == p) {
            return at.iter().map(|(t, beat)| self.at(p, *t, *beat)).fold(p.range().0, f32::max);
        }
        let top = self.keys.get(&p).filter(|k| !k.is_empty()).map(|k| k.iter().map(|k| k.v).fold(f32::MIN, f32::max)).unwrap_or(self.base[p as usize]);
        top * self.hits.iter().filter(|h| h.0.prop == p).map(|h| 1.0 + h.0.amount.abs()).product::<f32>()
    }
}
