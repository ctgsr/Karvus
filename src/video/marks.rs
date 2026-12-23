//! What is drawn in the picture for an effect: brush strokes (Paint), what to keep and to drop
//! (Roto Brush), the pins of a Puppet and the grid of a Mesh Warp. Places are fractions of the
//! clip's box, times are beats from the clip's start.

use super::model::Ease;
use anyhow::{bail, ensure, Result};
use effectcraft_effects::Params;
use effectcraft_keyframe::{ShapePath, Value};
use effectcraft_track::roto::{RotoData, Stroke, StrokeKind};
use serde::{Deserialize, Serialize};

pub const MAX_MARKS: usize = 500;
pub const MAX_POINTS: usize = 4000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    /// Paint: a colour, nothing, or the picture from elsewhere (`from` away).
    #[default]
    Paint,
    Erase,
    Clone,
    /// Roto Brush: the thing itself, what isn't it, and a soft edge (hair).
    Keep,
    Drop,
    Edge,
    /// Puppet: a pin to move, one that keeps its surroundings stiff, one that says what is in
    /// front.
    Pin,
    Stiff,
    Front,
    /// Mesh Warp: how far every point of the grid is moved, row by row.
    Mesh,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mark {
    pub kind: MarkKind,
    /// The line of a stroke; where a pin is at rest; the offsets of a mesh.
    pub points: Vec<[f32; 2]>,
    /// Seen from here on (Roto Brush: the moment it was drawn on).
    pub at: Option<f64>,
    pub until: Option<f64>,
    /// Beats a stroke takes to draw itself.
    pub write: f64,
    /// Brush width, or how far a pin reaches (box heights).
    pub size: f32,
    pub color: [f32; 3],
    /// 0-1. Of a stiff pin: how stiff; of a front pin: above or below 0.5 is in front or behind.
    pub amount: f32,
    /// 0-1.
    pub hard: f32,
    /// Where a clone takes its picture, from the stroke.
    pub from: [f32; 2],
    /// Where a pin is (one point), or the mesh, over time.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<MarkKey>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarkKey {
    pub at: f64,
    pub points: Vec<[f32; 2]>,
    #[serde(default)]
    pub ease: Ease,
}

impl Default for Mark {
    fn default() -> Self {
        Self { kind: MarkKind::Paint, points: Vec::new(), at: None, until: None, write: 0.0, size: 0.04, color: [1.0; 3], amount: 1.0, hard: 0.8, from: [0.0; 2], keys: Vec::new() }
    }
}

/// What can be drawn for an effect (by its library id).
pub fn kinds(id: &str) -> &'static [MarkKind] {
    use MarkKind::*;
    match id {
        "ec.paint.paint" => &[Paint, Erase, Clone],
        "ec.matte.rotobrush" => &[Keep, Drop, Edge],
        "ec.distort.puppet" => &[Pin, Stiff, Front],
        "ec.distort.meshwarp" => &[Mesh],
        _ => &[],
    }
}

impl MarkKind {
    pub fn label(self) -> &'static str {
        use MarkKind::*;
        match self {
            Paint => "Brush",
            Erase => "Eraser",
            Clone => "Clone",
            Keep => "Keep",
            Drop => "Leave out",
            Edge => "Soft edge",
            Pin => "Pin",
            Stiff => "Stiff",
            Front => "In front",
            Mesh => "Mesh",
        }
    }
    pub fn help(self) -> &'static str {
        use MarkKind::*;
        match self {
            Paint => "Paint on the picture",
            Erase => "Make it see-through (what is painted, too)",
            Clone => "Paint with the picture from another place: Alt+click there first",
            Keep => "Draw a line through what to keep",
            Drop => "Draw over what isn't part of it",
            Edge => "Draw along hair and other soft edges",
            Pin => "Click to add a pin, drag it to bend the picture. Pins that stay hold it in place",
            Stiff => "The picture around it bends less",
            Front => "Where parts lie over each other, what is around it comes to the front",
            Mesh => "Drag the points of the grid",
        }
    }
    /// A line, else one point (or the mesh).
    pub fn is_stroke(self) -> bool {
        !matches!(self, MarkKind::Pin | MarkKind::Stiff | MarkKind::Front | MarkKind::Mesh)
    }
}

impl Mark {
    /// The pin's place, or the mesh, at a beat.
    pub fn shape(&self, beat: f64) -> Vec<[f32; 2]> {
        let k = &self.keys;
        let n = k.partition_point(|k| k.at <= beat);
        match (n.checked_sub(1).map(|i| &k[i]), k.get(n)) {
            (None, None) => self.points.clone(),
            (Some(a), None) | (None, Some(a)) => a.points.clone(),
            (Some(a), Some(b)) => {
                let f = a.ease.apply(((beat - a.at) / (b.at - a.at).max(1e-9))  as f64, false) as f32;
                if a.points.len() != b.points.len() {
                    return a.points.clone();
                }
                a.points.iter().zip(&b.points).map(|(p, q)| [p[0] + (q[0] - p[0]) * f, p[1] + (q[1] - p[1]) * f]).collect()
            }
        }
    }
    /// Put it somewhere else at a beat: a keyframe when it has some, or with `key`.
    pub fn put(&mut self, beat: f64, points: Vec<[f32; 2]>, key: bool) {
        if self.keys.is_empty() && !key {
            // (a pin's rest stays: where it is now is its first keyframe)
            if matches!(self.kind, MarkKind::Mesh) {
                self.points = points;
            } else {
                self.keys = vec![MarkKey { at: 0.0, points, ease: Ease::default() }];
            }
            return;
        }
        // (one keyframe that only says where it is)
        if self.keys.len() == 1 && !key {
            self.keys[0].points = points;
            return;
        }
        match self.keys.iter_mut().find(|k| (k.at - beat).abs() < 1e-3) {
            Some(k) => k.points = points,
            None => {
                let i = self.keys.partition_point(|k| k.at < beat);
                let ease = i.checked_sub(1).map(|i| self.keys[i].ease).unwrap_or_default();
                self.keys.insert(i, MarkKey { at: beat, points, ease });
            }
        }
    }
    /// Seen at a beat.
    fn on(&self, beat: f64) -> bool {
        self.at.is_none_or(|a| beat >= a - 1e-6) && self.until.is_none_or(|u| beat < u)
    }
    /// It looks different at another moment.
    pub fn moves(&self) -> bool {
        self.keys.len() > 1 || self.at.is_some() || self.until.is_some() || self.write > 0.0
    }
    pub fn each_time(&mut self, mut f: impl FnMut(&mut f64)) {
        self.keys.iter_mut().for_each(|k| f(&mut k.at));
        self.at.iter_mut().for_each(&mut f);
        self.until.iter_mut().for_each(f);
    }
}

/// Refuse what an effect can't take, and tame the rest.
pub fn check(id: &str, v: &mut Vec<Mark>) -> Result<()> {
    let ok = kinds(id);
    if v.is_empty() {
        return Ok(());
    }
    ensure!(!ok.is_empty(), "nothing is drawn for this effect");
    ensure!(v.len() <= MAX_MARKS, "at most {MAX_MARKS} marks");
    for m in v.iter_mut() {
        ensure!(ok.contains(&m.kind), "{:?} isn't for this effect: {:?}", m.kind, ok);
        ensure!(!m.points.is_empty() && m.points.len() <= MAX_POINTS && m.keys.len() <= MAX_POINTS, "a mark has 1 to {MAX_POINTS} points");
        if !m.kind.is_stroke() && m.kind != MarkKind::Mesh {
            ensure!(m.points.len() == 1 && m.keys.iter().all(|k| k.points.len() == 1), "a pin is one point");
        }
        if m.kind == MarkKind::Mesh {
            ensure!(m.points.len() <= 32 * 32 && m.keys.iter().all(|k| k.points.len() == m.points.len()), "every keyframe of a mesh needs as many points");
        }
        let mut times = true;
        m.each_time(|t| times &= t.is_finite());
        let all = m.points.iter().chain(m.keys.iter().flat_map(|k| &k.points)).flatten().chain(&m.from).chain(&m.color).chain([&m.size, &m.amount, &m.hard]);
        if !times || !m.write.is_finite() || !all.into_iter().all(|v| v.is_finite() && v.abs() < 100.0) {
            bail!("a mark has a number that can't be");
        }
        m.size = m.size.clamp(0.001, 2.0);
        m.amount = m.amount.clamp(0.0, 1.0);
        m.hard = m.hard.clamp(0.0, 1.0);
        m.write = m.write.clamp(0.0, 1e4);
        m.color = m.color.map(|c| c.clamp(0.0, 1.0));
        m.keys.sort_by(|a, b| a.at.total_cmp(&b.at));
    }
    ensure!(v.iter().filter(|m| m.kind == MarkKind::Mesh).count() <= 1, "one mesh");
    Ok(())
}

/// Hand what is drawn to the effect, as it is `beat` beats into the clip.
pub fn put(id: &str, marks: &[Mark], out: &mut Params, size: [f64; 2], beat: f64) {
    let px = |p: [f32; 2]| [p[0] as f64 * size[0], p[1] as f64 * size[1]];
    if id == "ec.distort.meshwarp" {
        let Some(m) = marks.first() else { return };
        let v = m.shape(beat);
        // (its grid was changed since)
        let n = |k: &str| out.values.get(k).map_or(0, |v| v.as_f64().round().max(0.0) as usize + 1);
        if v.len() == n("rows") * n("columns") {
            let text = v.iter().map(|p| px(*p)).map(|p| format!("{:.3},{:.3}", p[0], p[1])).collect::<Vec<_>>().join(" ");
            out.values.insert("mesh".into(), Value::Str(text));
        }
        return;
    }
    let mut set = |k: String, v: Value| {
        out.values.insert(k, v);
    };
    match id {
        "ec.paint.paint" => {
            for (i, m) in marks.iter().filter(|m| m.on(beat)).enumerate() {
                let g = format!("#{}/", i + 1);
                let line: Vec<[f64; 2]> = m.points.iter().map(|p| px(*p)).collect();
                let kind = match m.kind {
                    MarkKind::Erase => "eraser",
                    MarkKind::Clone => "clone",
                    _ => "brush",
                };
                let done = if m.write > 0.0 { ((beat - m.at.unwrap_or(0.0)) / m.write).clamp(0.0, 1.0) } else { 1.0 };
                set(format!("{g}@match"), Value::Str(kind.into()));
                set(format!("{g}@uid"), Value::Scalar(i as f64 + 1.0));
                let zero = vec![[0.0; 2]; line.len()];
                let first = line[0];
                set(format!("{g}path"), Value::Path(ShapePath { vertices: line, in_tangents: zero.clone(), out_tangents: zero, closed: false, ..Default::default() }));
                let o = format!("{g}#1/");
                set(format!("{o}@match"), Value::Str("stroke_options".into()));
                set(format!("{o}end"), Value::Scalar(done * 100.0));
                set(format!("{o}color"), Value::Color([m.color[0] as f64, m.color[1] as f64, m.color[2] as f64, 1.0]));
                set(format!("{o}diameter"), Value::Scalar((m.size as f64 * size[1]).max(0.5)));
                set(format!("{o}hardness"), Value::Scalar(m.hard as f64 * 100.0));
                set(format!("{o}spacing"), Value::Scalar(12.0));
                set(format!("{o}opacity"), Value::Scalar(m.amount as f64 * 100.0));
                let from = px(m.from);
                set(format!("{o}clone_position"), Value::Vec2([first[0] + from[0], first[1] + from[1]]));
            }
        }
        "ec.distort.puppet" => {
            let Some(first) = marks.first() else { return };
            set("#1/@match".into(), Value::Str("mesh".into()));
            set("#1/@uid".into(), Value::Scalar(1.0));
            set("#1/seed".into(), Value::Vec2(px(first.points[0])));
            set("#1/#1/@match".into(), Value::Str("deform".into()));
            for (i, m) in marks.iter().enumerate() {
                let g = format!("#1/#1/#{}/", i + 1);
                let at = m.shape(beat).first().copied().unwrap_or(m.points[0]);
                set(format!("{g}@match"), Value::Str("pin".into()));
                set(format!("{g}@uid"), Value::Scalar(i as f64 + 1.0));
                set(format!("{g}kind"), Value::Enum(match m.kind {
                    MarkKind::Stiff => 3,
                    MarkKind::Front => 4,
                    _ => 0,
                }));
                set(format!("{g}rest"), Value::Vec2(px(m.points[0])));
                set(format!("{g}position"), Value::Vec2(px(at)));
                set(format!("{g}amount"), Value::Scalar(m.amount as f64 * 100.0));
                set(format!("{g}in_front"), Value::Scalar(m.amount as f64 * 200.0 - 100.0));
                set(format!("{g}extent"), Value::Scalar(m.size as f64 * size[1]));
            }
        }
        _ => {}
    }
}

/// Roto Brush's strokes, on the frames they were drawn on (`frame`: of a beat of the clip).
pub fn roto(marks: &[Mark], size: [f64; 2], frames: i64, frame: impl Fn(f64) -> i64) -> RotoData {
    let last = (frames - 1).max(0);
    let strokes: Vec<Stroke> = marks
        .iter()
        .filter_map(|m| {
            let kind = match m.kind {
                MarkKind::Keep => StrokeKind::Fg,
                MarkKind::Drop => StrokeKind::Bg,
                MarkKind::Edge => StrokeKind::Refine,
                _ => return None,
            };
            Some(Stroke { kind, frame: frame(m.at.unwrap_or(0.0)).clamp(0, last), radius: (m.size as f64 * size[1] * 0.5).max(1.0), points: m.points.iter().map(|p| [p[0] as f64 * size[0], p[1] as f64 * size[1]]).collect(), object: 0 })
        })
        .collect();
    RotoData { base: strokes.iter().find(|s| s.kind == StrokeKind::Fg).map(|s| s.frame), span: [0, last], strokes }
}
