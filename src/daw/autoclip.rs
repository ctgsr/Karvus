//! Automation clips: blocks on an automation lane that play a pattern (points in the
//! pattern's own beats). Copies of a clip share their pattern, so editing one edits all; a
//! session clip can carry patterns too. While a clip plays it takes the lane over from the
//! lane's free points.

use super::DawState;
use super::automation::{Automation, Lane, Point, Target, envelope};
use crate::video::model::Ease;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The shortest pattern or clip, in beats.
pub const MIN_LEN: f64 = 1.0 / 16.0;
const MAX_LEN: f64 = 1e6;
/// Most points a lane is written out as (looped clips multiply theirs).
const MAX_FLAT: usize = 200_000;

/// What automation clips play: values over `len` beats.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutoPattern {
    pub id: u64,
    pub name: String,
    /// Where a looped clip starts over.
    pub len: f64,
    pub points: Vec<Point>,
}

/// A pattern on a lane.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AutoClip {
    pub id: u64,
    pub pattern: u64,
    pub start: f64,
    pub len: f64,
    /// Pattern beat it starts at.
    #[serde(default)]
    pub offset: f64,
    /// Starts the pattern over at its end; else the last value holds.
    #[serde(default)]
    pub looped: bool,
    #[serde(default)]
    pub muted: bool,
}

impl AutoClip {
    pub fn end(&self) -> f64 {
        self.start + self.len
    }
}

/// Automation that plays along with a session clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlotAuto {
    pub target: Target,
    pub pattern: u64,
}

/// A clip with its pattern's points, ready to be read.
#[derive(Clone, Debug)]
pub struct CurveClip {
    pub start: f64,
    pub end: f64,
    offset: f64,
    /// The pattern's length when it loops.
    wrap: Option<f64>,
    points: Arc<[Point]>,
}

impl CurveClip {
    /// A pattern going round from `start`, `phase` beats in, as a launched clip does.
    pub fn launched(start: f64, stop: Option<f64>, phase: f64, p: &AutoPattern) -> Self {
        Self { start, end: stop.unwrap_or(f64::INFINITY), offset: phase, wrap: Some(p.len.max(MIN_LEN)), points: p.points.clone().into() }
    }
    fn new(c: &AutoClip, p: &AutoPattern) -> Self {
        Self { start: c.start, end: c.end(), offset: c.offset, wrap: c.looped.then_some(p.len.max(MIN_LEN)), points: p.points.clone().into() }
    }
    pub fn at(&self, beat: f64) -> Option<f32> {
        let b = beat - self.start + self.offset;
        envelope(&self.points, self.wrap.map_or(b, |w| b.rem_euclid(w)))
    }
}

/// A lane as it plays: its free points and its clips.
#[derive(Clone, Debug, Default)]
pub struct Curve {
    points: Vec<Point>,
    /// By start.
    clips: Vec<CurveClip>,
}

impl Curve {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.clips.is_empty()
    }

    /// The clip heard at `beat`: the one that started last.
    fn clip_at(&self, beat: f64) -> Option<&CurveClip> {
        self.clips.iter().rev().find(|c| c.start <= beat && beat < c.end)
    }

    /// The value at a beat. Outside clips the free points count; without any the last clip's
    /// final value stays (None before the first clip).
    pub fn at(&self, beat: f64) -> Option<f32> {
        if let Some(v) = self.clip_at(beat).and_then(|c| c.at(beat)) {
            return Some(v);
        }
        if !self.points.is_empty() {
            return envelope(&self.points, beat);
        }
        let last = self.clips.iter().filter(|c| c.end <= beat).max_by(|a, b| a.end.total_cmp(&b.end))?;
        last.at(last.end - 1e-9)
    }

    /// The same curve as plain points between two beats (for other DAWs, and to turn a clip
    /// back into points).
    pub fn flat(&self, from: f64, to: f64) -> Vec<Point> {
        // everywhere something else may take over
        let mut cuts: Vec<f64> = vec![from, to];
        for c in self.clips.iter().filter(|c| c.end > from && c.start < to) {
            cuts.extend([c.start, c.end]);
            if let Some(w) = c.wrap {
                let mut b = c.start - c.offset.rem_euclid(w) + w;
                while b < c.end.min(to) && cuts.len() < MAX_FLAT {
                    cuts.push(b);
                    b += w;
                }
            }
        }
        cuts.retain(|b| (from..=to).contains(b));
        cuts.sort_by(f64::total_cmp);
        cuts.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        let mut out: Vec<Point> = Vec::new();
        for w in cuts.windows(2) {
            if out.len() > MAX_FLAT {
                break;
            }
            let (a, b) = (w[0], w[1]);
            match self.clip_at(a + (b - a) * 0.5).filter(|c| !c.points.is_empty()) {
                Some(c) => {
                    // the song beat of the pattern's beat 0 in this pass
                    let p = a - c.start + c.offset;
                    let shift = a - c.wrap.map_or(p, |w| {
                        let r = p.rem_euclid(w);
                        if w - r < 1e-6 { 0.0 } else { r }
                    });
                    piece(&c.points, a, b, shift, &mut out);
                }
                None if !self.points.is_empty() => piece(&self.points, a, b, 0.0, &mut out),
                None => {
                    if let Some(value) = self.at(a) {
                        out.push(Point { beat: a, value, curve: 0.0, ease: Ease::Hold });
                    }
                }
            }
        }
        // (two pieces that meet at the same value need one point there)
        out.dedup_by(|b, a| {
            let same = (a.beat - b.beat).abs() < 1e-9 && (a.value - b.value).abs() < 1e-6;
            if same {
                *a = *b;
            }
            same
        });
        out
    }
}

/// `pts` moved by `shift`, only from song beat `a` to `b`, with points at both ends.
fn piece(pts: &[Point], a: f64, b: f64, shift: f64, out: &mut Vec<Point>) {
    let val = |x: f64| envelope(pts, x - shift).unwrap_or(0.0);
    let mut marks: Vec<f64> = vec![a];
    marks.extend(pts.iter().map(|p| p.beat + shift).filter(|x| *x > a + 1e-9 && *x < b - 1e-9));
    marks.push(b);
    for m in marks.windows(2) {
        let (u, v) = (m[0], m[1]);
        if v - u < 1e-9 {
            // a jump: the value before it
            if let Some(p) = pts.iter().find(|p| (p.beat + shift - u).abs() < 1e-9) {
                out.push(Point { beat: u, value: p.value, curve: 0.0, ease: Ease::Linear });
            }
            continue;
        }
        let k = pts.partition_point(|p| p.beat + shift <= u + 1e-9);
        let value = if k > 0 && (pts[k - 1].beat + shift - u).abs() < 1e-9 { pts[k - 1].value } else { val(u) };
        let seg = k.checked_sub(1).and_then(|i| Some((pts[i], *pts.get(k)?)));
        let flat = |ease| Point { beat: u, value, curve: 0.0, ease };
        match seg {
            // before the first or after the last point
            None => out.push(flat(Ease::Linear)),
            Some((p, q)) if (p.beat + shift - u).abs() < 1e-9 && (q.beat + shift - v).abs() < 1e-9 => out.push(Point { beat: u, value, ..p }),
            Some((p, _)) if matches!(p.ease, Ease::Hold | Ease::Linear) || p.ease == Ease::Auto && p.curve == 0.0 => out.push(flat(p.ease)),
            // a curve cut short: short lines
            Some(_) => {
                out.push(flat(Ease::Linear));
                out.extend((1..8).map(|i| u + (v - u) * i as f64 / 8.0).map(|x| Point { beat: x, value: val(x), curve: 0.0, ease: Ease::Linear }));
            }
        }
    }
    out.push(Point { beat: b, value: val(b - 1e-9), curve: 0.0, ease: Ease::Auto });
}

impl Automation {
    pub fn pattern(&self, id: u64) -> Option<&AutoPattern> {
        self.patterns.iter().find(|p| p.id == id)
    }
    pub fn pattern_mut(&mut self, id: u64) -> Option<&mut AutoPattern> {
        self.patterns.iter_mut().find(|p| p.id == id)
    }
    /// How a lane plays.
    pub fn curve(&self, l: &Lane) -> Curve {
        let mut clips: Vec<CurveClip> = l.clips.iter().filter(|c| !c.muted).filter_map(|c| Some(CurveClip::new(c, self.pattern(c.pattern)?))).collect();
        clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        let mut points = l.points.clone();
        if let super::automation::Target::Version(_) = l.target {
            // (versions change at once: there is nothing between two)
            points.iter_mut().for_each(|p| p.ease = Ease::Hold);
            for c in &mut clips {
                c.points = c.points.iter().map(|p| Point { ease: Ease::Hold, ..*p }).collect();
            }
        }
        Curve { points, clips }
    }
    /// The clip with this id, and its lane's id.
    pub fn clip(&self, id: u64) -> Option<(u64, &AutoClip)> {
        self.lanes.iter().find_map(|l| Some((l.id, l.clips.iter().find(|c| c.id == id)?)))
    }
    pub fn clip_mut(&mut self, id: u64) -> Option<&mut AutoClip> {
        self.lanes.iter_mut().find_map(|l| l.clips.iter_mut().find(|c| c.id == id))
    }
    /// Clips that play a pattern.
    pub fn uses(&self, pattern: u64) -> usize {
        self.lanes.iter().flat_map(|l| &l.clips).filter(|c| c.pattern == pattern).count()
    }
    /// A project file's clips and patterns, made safe: sorted, within limits, no clip without
    /// its pattern.
    pub fn tidy_clips(&mut self) {
        let ok = |v: f64| v.is_finite() && v.abs() <= MAX_LEN;
        self.patterns.retain(|p| ok(p.len));
        for p in &mut self.patterns {
            p.len = p.len.max(MIN_LEN);
            p.points.retain(|q| ok(q.beat) && q.value.is_finite() && q.curve.is_finite());
            p.points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        }
        let ids: std::collections::HashSet<u64> = self.patterns.iter().map(|p| p.id).collect();
        for l in &mut self.lanes {
            l.clips.retain(|c| ids.contains(&c.pattern) && ok(c.start) && ok(c.len) && ok(c.offset) && c.len > 0.0);
        }
        let top = self.lanes.iter().flat_map(|l| std::iter::once(l.id).chain(l.clips.iter().map(|c| c.id))).chain(ids).max().unwrap_or(0);
        self.next_id = self.next_id.max(top);
    }
}

/// What `auto_clip` can change; None keeps it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClipEdit {
    pub start: Option<f64>,
    pub len: Option<f64>,
    pub offset: Option<f64>,
    pub looped: Option<bool>,
    pub muted: Option<bool>,
}

impl DawState {
    /// A new clip with a new pattern as long as it, at the value the lane has there. Gives
    /// the clip's id.
    pub fn add_auto_clip(&mut self, lane: u64, start: f64, len: f64) -> Option<u64> {
        let l = self.project.automation.lanes.iter().find(|l| l.id == lane)?;
        let value = self.project.automation.curve(l).at(start).or_else(|| self.project.target_base(l.target)).unwrap_or(0.5);
        let len = len.max(MIN_LEN);
        let pattern = self.add_auto_pattern(None, len, vec![Point { beat: 0.0, value, curve: 0.0, ease: Ease::Auto }]);
        self.put_auto_clip(lane, AutoClip { pattern, start, len, looped: true, ..Default::default() })
    }

    pub fn add_auto_pattern(&mut self, name: Option<&str>, len: f64, points: Vec<Point>) -> u64 {
        let a = &mut self.project.automation;
        let id = a.new_id();
        let name = name.map_or_else(|| format!("Pattern {}", (1..).find(|n| !a.patterns.iter().any(|p| p.name == format!("Pattern {n}"))).unwrap_or(1)), str::to_string);
        a.patterns.push(AutoPattern { id, name, len: len.max(MIN_LEN), points });
        id
    }

    /// Put a (copy of a) clip on a lane under a new id.
    pub fn put_auto_clip(&mut self, lane: u64, mut c: AutoClip) -> Option<u64> {
        let a = &mut self.project.automation;
        a.pattern(c.pattern)?;
        c.id = a.new_id();
        c.start = c.start.max(0.0);
        let id = c.id;
        a.lanes.iter_mut().find(|l| l.id == lane)?.clips.push(c);
        self.snap_dirty = true;
        Some(id)
    }

    pub fn edit_auto_clip(&mut self, id: u64, e: ClipEdit) -> Option<()> {
        let c = self.project.automation.clip_mut(id)?;
        c.start = e.start.unwrap_or(c.start).clamp(0.0, MAX_LEN);
        c.len = e.len.unwrap_or(c.len).clamp(MIN_LEN, MAX_LEN);
        c.offset = e.offset.unwrap_or(c.offset).clamp(0.0, MAX_LEN);
        c.looped = e.looped.unwrap_or(c.looped);
        c.muted = e.muted.unwrap_or(c.muted);
        self.snap_dirty = true;
        Some(())
    }

    /// A linked copy right after the clip.
    pub fn duplicate_auto_clip(&mut self, id: u64) -> Option<u64> {
        let (lane, c) = self.project.automation.clip(id)?;
        let c = AutoClip { start: c.end(), ..c.clone() };
        self.put_auto_clip(lane, c)
    }

    /// Give a clip a pattern of its own.
    pub fn unlink_auto_clip(&mut self, id: u64) -> Option<u64> {
        let a = &self.project.automation;
        let p = a.pattern(a.clip(id)?.1.pattern)?.clone();
        let new = self.add_auto_pattern(None, p.len, p.points);
        self.project.automation.clip_mut(id)?.pattern = new;
        self.prune_auto_patterns();
        self.snap_dirty = true;
        Some(new)
    }

    pub fn delete_auto_clip(&mut self, id: u64) -> bool {
        let before: usize = self.project.automation.lanes.iter().map(|l| l.clips.len()).sum();
        for l in &mut self.project.automation.lanes {
            l.clips.retain(|c| c.id != id);
        }
        self.prune_auto_patterns();
        self.snap_dirty = true;
        before > self.project.automation.lanes.iter().map(|l| l.clips.len()).sum()
    }

    /// Forget patterns nothing plays any more.
    pub fn prune_auto_patterns(&mut self) {
        let p = &mut self.project;
        let used: std::collections::HashSet<u64> =
            p.automation.lanes.iter().flat_map(|l| l.clips.iter().map(|c| c.pattern)).chain(p.tracks.iter().flat_map(|t| t.slots.iter().flatten()).flat_map(|s| s.auto.iter().map(|a| a.pattern))).collect();
        p.automation.patterns.retain(|x| used.contains(&x.id));
    }

    /// Make a clip of a lane's curve between two beats; its free points there go into it.
    pub fn points_to_auto_clip(&mut self, lane: u64, from: f64, to: f64) -> Option<u64> {
        let (from, to) = (from.max(0.0), to.max(from + MIN_LEN));
        let l = self.project.automation.lanes.iter().find(|l| l.id == lane)?;
        let mut pts = self.project.automation.curve(l).flat(from, to);
        if pts.is_empty() {
            return None;
        }
        pts.iter_mut().for_each(|p| p.beat -= from);
        let pattern = self.add_auto_pattern(None, to - from, pts);
        let l = self.project.automation.lanes.iter_mut().find(|l| l.id == lane)?;
        cut_free(&mut l.points, from, to);
        self.put_auto_clip(lane, AutoClip { pattern, start: from, len: to - from, looped: true, ..Default::default() })
    }

    /// Write a clip out as free points and take it away.
    pub fn auto_clip_to_points(&mut self, id: u64) -> Option<()> {
        let a = &self.project.automation;
        let (lane, c) = a.clip(id)?;
        let (from, to) = (c.start, c.end());
        let l = a.lanes.iter().find(|l| l.id == lane)?;
        let only = Lane { points: Vec::new(), clips: vec![AutoClip { muted: false, ..c.clone() }], ..l.clone() };
        let pts = a.curve(&only).flat(from, to);
        let l = self.project.automation.lanes.iter_mut().find(|l| l.id == lane)?;
        cut_free(&mut l.points, from, to);
        // (between the values the lane had just before and just after)
        let i = l.points.partition_point(|p| p.beat < from - 1e-9 || (p.beat - from).abs() < 1e-9);
        l.points.splice(i..i, pts);
        self.delete_auto_clip(id);
        Some(())
    }

    /// Let a session clip of the lane's track play a clip's pattern (or stop doing so).
    pub fn auto_to_slot(&mut self, id: u64, row: usize) -> Option<bool> {
        let (lane, c) = self.project.automation.clip(id)?;
        let pattern = c.pattern;
        let target = self.project.automation.lanes.iter().find(|l| l.id == lane)?.target;
        let s = self.project.track_mut(target.track()?)?.slots.get_mut(row)?.as_mut()?;
        let had = s.auto.iter().any(|a| a.target == target && a.pattern == pattern);
        s.auto.retain(|a| a.target != target);
        if !had {
            s.auto.push(SlotAuto { target, pattern });
        }
        self.snap_dirty = true;
        Some(!had)
    }
}

/// Remove free points from `a` to `b`, keeping the curve on both sides as it was.
fn cut_free(points: &mut Vec<Point>, a: f64, b: f64) {
    if points.is_empty() {
        return;
    }
    let all = Curve { points: std::mem::take(points), clips: Vec::new() };
    let (first, last) = (all.points[0].beat, all.points[all.points.len() - 1].beat);
    if first < a {
        points.extend(all.flat(first, a));
    }
    if last > b {
        points.extend(all.flat(b, last));
    }
    if points.is_empty() {
        // (the lane keeps a value outside the clip)
        let v = all.at(b).unwrap_or(0.5);
        points.push(Point { beat: b, value: v, curve: 0.0, ease: Ease::Auto });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::automation::AutoSnap;
    use crate::daw::project::{Clip, ClipData, TrackKind};
    use crate::daw::session::SlotClip;

    fn pt(beat: f64, value: f32) -> Point {
        Point { beat, value, curve: 0.0, ease: Ease::Auto }
    }
    fn at(d: &DawState, beat: f64) -> f32 {
        let a = &d.project.automation;
        a.curve(&a.lanes[0]).at(beat).unwrap_or(-1.0)
    }
    /// A volume lane with one clip: beats 4 to 12, a two-beat ramp that loops.
    fn song() -> (DawState, u64, u64) {
        let mut d = DawState::new();
        d.project.tracks.clear();
        let t = d.add_track(TrackKind::Audio);
        let lane = d.project.automation.new_id();
        d.project.automation.lanes.push(Lane { id: lane, target: Target::TrackVolume(t), enabled: true, points: Vec::new(), clips: Vec::new() });
        let c = d.add_auto_clip(lane, 4.0, 8.0).unwrap();
        let p = d.project.automation.patterns[0].id;
        let p = d.project.automation.pattern_mut(p).unwrap();
        (p.len, p.points) = (2.0, vec![pt(0.0, 0.0), pt(2.0, 1.0)]);
        (d, lane, c)
    }

    #[test]
    fn clips_play_over_the_points() {
        let (mut d, lane, c) = song();
        assert_eq!([at(&d, 0.0), at(&d, 4.0), at(&d, 5.0), at(&d, 7.5), at(&d, 8.0)], [-1.0, 0.0, 0.5, 0.75, 0.0], "looping");
        assert!((at(&d, 20.0) - 1.0).abs() < 1e-4, "its last value stays");
        d.edit_auto_clip(c, ClipEdit { looped: Some(false), offset: Some(1.0), ..Default::default() });
        assert_eq!([at(&d, 4.0), at(&d, 9.0)], [0.5, 1.0], "from the middle, then held");
        d.project.automation.lanes[0].points = vec![pt(0.0, 0.2), pt(16.0, 0.2)];
        assert_eq!([at(&d, 1.0), at(&d, 4.5), at(&d, 12.0)], [0.2, 0.75, 0.2], "free points outside the clip");
        // a later clip on top, then the first again
        let p = d.add_auto_pattern(None, 1.0, vec![pt(0.0, 0.33)]);
        d.put_auto_clip(lane, AutoClip { pattern: p, start: 6.0, len: 1.0, ..Default::default() });
        assert_eq!([at(&d, 6.5), at(&d, 7.0)], [0.33, 1.0]);
        d.edit_auto_clip(c, ClipEdit { muted: Some(true), ..Default::default() });
        assert_eq!(at(&d, 4.5), 0.2);
        // the engine reads the same
        let s = d.project.snapshot();
        let i = s.auto.index(d.project.automation.lanes[0].target).unwrap();
        assert_eq!(s.auto.value_with(i, 6.5, &[]), 0.33);
    }

    #[test]
    fn copies_share_the_pattern() {
        let (mut d, _, c) = song();
        let k = d.duplicate_auto_clip(c).unwrap();
        assert_eq!(d.project.automation.clip(k).unwrap().1.start, 12.0);
        assert_eq!((d.project.automation.patterns.len(), at(&d, 13.0)), (1, 0.5));
        d.project.automation.patterns[0].points[0].value = 1.0;
        assert_eq!([at(&d, 5.0), at(&d, 13.0)], [1.0, 1.0]);
        d.unlink_auto_clip(k);
        d.project.automation.patterns[0].points[0].value = 0.0;
        assert_eq!([at(&d, 5.0), at(&d, 13.0)], [0.5, 1.0]);
        d.delete_auto_clip(k);
        assert_eq!(d.project.automation.patterns.len(), 1, "nothing plays the other one");
        d.undo();
    }

    /// Written out as points, and made of points: the same curve, bends and cut passes too.
    #[test]
    fn points_and_back() {
        let (mut d, lane, c) = song();
        d.project.automation.lanes[0].points = vec![Point { curve: 0.6, ..pt(0.0, 0.1) }, pt(16.0, 0.9)];
        d.project.automation.patterns[0].points[0].curve = -0.5;
        d.edit_auto_clip(c, ClipEdit { len: Some(7.0), offset: Some(0.5), ..Default::default() });
        let beats: Vec<f64> = (0..340).map(|i| i as f64 * 0.05 + 0.013).collect();
        let want: Vec<f32> = beats.iter().map(|b| at(&d, *b)).collect();
        let near = |d: &DawState, what: &str| {
            for (b, w) in beats.iter().zip(&want) {
                assert!((at(d, *b) - w).abs() < 0.03, "{what}, beat {b}: {} not {w}", at(d, *b));
            }
        };
        d.auto_clip_to_points(c).unwrap();
        assert!(d.project.automation.lanes[0].clips.is_empty() && d.project.automation.patterns.is_empty());
        near(&d, "as points");
        let c = d.points_to_auto_clip(lane, 2.0, 10.0).unwrap();
        near(&d, "as a clip");
        let k = d.project.automation.clip(c).unwrap().1;
        assert_eq!((k.start, k.len), (2.0, 8.0));
    }

    #[test]
    fn session_clips_carry_automation() {
        let (mut d, _, c) = song();
        let t = d.project.tracks[0].id;
        d.project.session.scenes = vec![Default::default(); 2];
        d.fit_slots();
        d.project.tracks[0].slots[1] = Some(SlotClip { clip: Clip { id: 900, len: 4.0, data: ClipData::Midi(Vec::new()), ..Default::default() }, s: Default::default(), auto: Vec::new() });
        assert_eq!(d.auto_to_slot(c, 0), None, "an empty slot");
        assert_eq!(d.auto_to_slot(c, 1), Some(true));
        d.delete_auto_clip(c);
        assert_eq!(d.project.automation.patterns.len(), 1, "the session still plays it");
        d.launcher.playing.insert(t, crate::daw::session::Playing { slot: 1, start: 32.0, phase: 0.5, stop: Some(40.0), follow_at: None });
        d.launcher.engaged = true;
        let s = d.live_snapshot();
        let read = |s: &AutoSnap, b: f64| s.value_with(s.index(Target::TrackVolume(t)).unwrap(), b, &[]);
        assert_eq!([read(&s.auto, 32.0), read(&s.auto, 33.5), read(&s.auto, 34.5)], [0.25, 0.0, 0.5]);
        let base = d.project.target_base(Target::TrackVolume(t)).unwrap();
        assert_eq!([read(&s.auto, 31.0), read(&s.auto, 41.0)], [base, base]);
        // saved, with the track found again
        let dir = std::env::temp_dir().join(format!("karvus-autoclip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.karvus");
        crate::daw::file::save(&mut d, &f).unwrap();
        let mut e = DawState::new();
        crate::daw::file::load(&mut e, &f).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let slot = e.project.tracks[0].slots[1].as_ref().unwrap();
        assert_eq!(slot.auto[0].target, Target::TrackVolume(e.project.tracks[0].id));
        assert_eq!(e.project.automation.pattern(slot.auto[0].pattern).unwrap().points.len(), 2);
    }

    #[test]
    fn bad_clips_are_dropped() {
        let (mut d, _, c) = song();
        let a = &mut d.project.automation;
        a.patterns[0].len = 0.0;
        a.lanes[0].clips.push(AutoClip { id: 77, pattern: 12345, len: 4.0, ..Default::default() });
        a.lanes[0].clips.push(AutoClip { id: 78, pattern: a.patterns[0].id, len: f64::NAN, ..Default::default() });
        a.next_id = 0;
        a.tidy_clips();
        assert_eq!(a.lanes[0].clips.iter().map(|x| x.id).collect::<Vec<_>>(), [c]);
        assert!(a.patterns[0].len > 0.0 && a.new_id() > c);
    }
}
