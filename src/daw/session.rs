//! The Session page: clip slots per track in scene rows, launched on the next quantum, with
//! launch modes, legato and follow actions. A track plays either its launched clip or its
//! arrangement, never both; Back to arrangement hands it back.
//!
//! The model (slots, scenes, settings) is part of the `Project` (saved, undoable). What plays
//! now is the `Launcher` on `DawState` (not saved): the UI thread schedules launches in song
//! beats, and every snapshot carries each track's launched clips (`LaunchSnap`) for the engine.

use super::project::{Clip, ClipSnap};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchMode {
    /// A click starts it.
    #[default]
    Trigger,
    /// Plays while the button is held.
    Gate,
    /// A click starts it, the next stops it.
    Toggle,
    /// Starts again on every quantum while held.
    Repeat,
}

impl LaunchMode {
    pub const ALL: [LaunchMode; 4] = [LaunchMode::Trigger, LaunchMode::Gate, LaunchMode::Toggle, LaunchMode::Repeat];
    pub fn label(self) -> &'static str {
        match self {
            LaunchMode::Trigger => "Trigger",
            LaunchMode::Gate => "Gate",
            LaunchMode::Toggle => "Toggle",
            LaunchMode::Repeat => "Repeat",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FollowAction {
    #[default]
    None,
    Stop,
    Again,
    Previous,
    Next,
    First,
    Last,
    /// Any clip of the track, this one included.
    Any,
    /// Any other clip of the track.
    Other,
    /// The slot in `SlotSettings::jump`'s row.
    Jump,
}

impl FollowAction {
    pub const ALL: [FollowAction; 10] = [
        FollowAction::None, FollowAction::Stop, FollowAction::Again, FollowAction::Previous, FollowAction::Next,
        FollowAction::First, FollowAction::Last, FollowAction::Any, FollowAction::Other, FollowAction::Jump,
    ];
    pub fn label(self) -> &'static str {
        match self {
            FollowAction::None => "None",
            FollowAction::Stop => "Stop",
            FollowAction::Again => "Play again",
            FollowAction::Previous => "Previous",
            FollowAction::Next => "Next",
            FollowAction::First => "First",
            FollowAction::Last => "Last",
            FollowAction::Any => "Any",
            FollowAction::Other => "Other",
            FollowAction::Jump => "Jump to scene",
        }
    }
}

/// Where launches land.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quantum {
    None,
    Sixteenth,
    Eighth,
    Beat,
    Half,
    #[default]
    Bar,
    Bars2,
    Bars4,
}

impl Quantum {
    pub const ALL: [Quantum; 8] = [Quantum::None, Quantum::Sixteenth, Quantum::Eighth, Quantum::Beat, Quantum::Half, Quantum::Bar, Quantum::Bars2, Quantum::Bars4];
    pub fn label(self) -> &'static str {
        match self {
            Quantum::None => "None",
            Quantum::Sixteenth => "1/16",
            Quantum::Eighth => "1/8",
            Quantum::Beat => "1/4",
            Quantum::Half => "1/2",
            Quantum::Bar => "1 bar",
            Quantum::Bars2 => "2 bars",
            Quantum::Bars4 => "4 bars",
        }
    }

    /// The first point at or after `now` (beats) on this grid; bars follow the tempo map's
    /// signatures.
    pub fn next(self, now: f64, tempo: &super::tempo::Tempo) -> f64 {
        const EPS: f64 = 1e-6;
        let grid = |step: f64| ((now - EPS) / step).ceil().max(0.0) * step;
        match self {
            Quantum::None => now,
            Quantum::Sixteenth => grid(0.25),
            Quantum::Eighth => grid(0.5),
            Quantum::Beat => grid(1.0),
            Quantum::Half => grid(2.0),
            Quantum::Bar | Quantum::Bars2 | Quantum::Bars4 => {
                let every = match self {
                    Quantum::Bar => 1,
                    Quantum::Bars2 => 2,
                    _ => 4,
                };
                let (i, start) = tempo.bar_at(now.max(0.0));
                let mut b = if (start - now).abs() < EPS { i } else { i + 1 };
                b = (b + every - 1) / every * every;
                tempo.bar_start(b)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlotSettings {
    pub mode: LaunchMode,
    /// None: the session's quantum.
    pub quantum: Option<Quantum>,
    /// Start where the clip it replaces was in its loop (no restart).
    pub legato: bool,
    pub follow_a: FollowAction,
    pub follow_b: FollowAction,
    /// Chance of A, in percent (B gets the rest).
    pub chance_a: u8,
    /// Beats until the follow action (0: one pass of the clip).
    pub follow_beats: f64,
    /// Scene row for `FollowAction::Jump`.
    pub jump: usize,
    /// Hold the follow actions without changing them.
    pub bypass: bool,
}

impl Default for SlotSettings {
    fn default() -> Self {
        Self { mode: LaunchMode::Trigger, quantum: None, legato: false, follow_a: FollowAction::None, follow_b: FollowAction::None, chance_a: 100, follow_beats: 0.0, jump: 0, bypass: false }
    }
}

#[derive(Clone)]
pub struct SlotClip {
    /// `start` is unused (0); `len` is the loop length in beats.
    pub clip: Clip,
    pub s: SlotSettings,
    /// Automation of its track that plays along with it.
    pub auto: Vec<super::autoclip::SlotAuto>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneRow {
    pub name: String,
    /// Launch the next scene after `follow_beats`.
    pub follow: bool,
    pub follow_beats: f64,
}

impl Default for SceneRow {
    fn default() -> Self {
        Self { name: String::new(), follow: false, follow_beats: 16.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub scenes: Vec<SceneRow>,
    pub quantum: Quantum,
    /// Follow actions on / off for the whole session.
    pub follow_on: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self { scenes: (1..=8).map(|i| SceneRow { name: format!("Scene {i}"), ..Default::default() }).collect(), quantum: Quantum::Bar, follow_on: true }
    }
}

/// One launched clip for the engine: `clip` looped from `start` (beats), its loop shifted by
/// `phase` beats (legato), until `stop`.
pub struct LaunchSnap {
    pub clip: ClipSnap,
    pub start: f64,
    pub stop: Option<f64>,
    pub phase: f64,
}

impl LaunchSnap {
    /// Does it play anywhere in `b0..b1`?
    pub fn live(&self, b0: f64, b1: f64) -> bool {
        self.start < b1 && self.stop.is_none_or(|s| s > b0)
    }

    /// The passes of the loop that touch `b0 - back .. b1`: (start, length, play from), at
    /// most `out.len()` of them.
    pub fn passes(&self, b0: f64, b1: f64, back: f64, out: &mut [(f64, f64, f64)]) -> usize {
        let len = self.clip.len;
        if len <= 1e-9 || !self.live(b0 - back, b1) {
            return 0;
        }
        let base = self.start - self.phase;
        let k0 = (((b0 - back - base) / len).floor() as i64).max(((self.start - base) / len).floor() as i64);
        let k1 = ((b1 - base) / len).floor() as i64;
        let mut n = 0;
        for k in k0..=k1 {
            if n == out.len() {
                break;
            }
            let s = base + k as f64 * len;
            let e = self.stop.map_or(s + len, |st| (s + len).min(st));
            if e > s && e > b0 - back {
                out[n] = (s, e - s, s.max(self.start));
                n += 1;
            }
        }
        n
    }
}

/// A clip playing on a track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Playing {
    pub slot: usize,
    pub start: f64,
    pub phase: f64,
    /// Stops here (a stop or another clip is queued).
    pub stop: Option<f64>,
    /// When its follow action fires (None: never).
    pub follow_at: Option<f64>,
}

/// A launch waiting for its quantum: `slot` None stops the track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Queued {
    pub slot: Option<usize>,
    pub at: f64,
    pub legato: bool,
}

/// One stretch of a clip that played, for writing the performance into the arrangement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub track: u64,
    pub slot: usize,
    pub start: f64,
    pub end: f64,
    pub phase: f64,
}

#[derive(Default)]
pub struct Launcher {
    pub playing: HashMap<u64, Playing>,
    pub queued: HashMap<u64, Queued>,
    /// A scene's own follow: (row, when).
    pub scene_follow: Option<(usize, f64)>,
    /// Writing to the arrangement: from this beat, with what has played so far.
    pub writing: Option<(f64, Vec<Span>)>,
    /// Slots held down (Gate / Repeat): (track, slot).
    pub held: Vec<(u64, usize)>,
    /// The Session is in charge: since the last launch every track's arrangement is silent,
    /// until Back to arrangement or the transport stops.
    pub engaged: bool,
    rng: u64,
}

fn slot<'a>(p: &'a super::project::Project, track: u64, row: usize) -> Option<&'a SlotClip> {
    p.track(track)?.slots.get(row)?.as_ref()
}

impl Launcher {
    fn random(&mut self, n: usize) -> usize {
        self.rng = self.rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.rng >> 33) as usize) % n.max(1)
    }

    pub fn is_active(&self) -> bool {
        self.engaged || !self.playing.is_empty() || !self.queued.is_empty()
    }

    /// Queue `row` on `track` (None: stop it) at `now`'s next quantum; returns where it lands.
    pub fn launch(&mut self, p: &super::project::Project, track: u64, row: Option<usize>, now: f64, playing: bool) -> f64 {
        let s = row.and_then(|r| slot(p, track, r));
        let q = s.and_then(|s| s.s.quantum).unwrap_or(p.session.quantum);
        let at = if playing { q.next(now, &p.tempo()) } else { now };
        let legato = s.is_some_and(|s| s.s.legato);
        // an empty slot stops the track
        let row = row.filter(|_| s.is_some());
        if row.is_some() {
            self.engaged = true;
        }
        if row.is_none() && !self.playing.contains_key(&track) {
            self.queued.remove(&track);
            return at;
        }
        self.queued.insert(track, Queued { slot: row, at, legato });
        if let Some(pl) = self.playing.get_mut(&track) {
            pl.stop = Some(at);
        }
        at
    }

    /// Take back a launch that hasn't landed yet: what plays carries on.
    pub fn cancel(&mut self, track: u64) {
        if self.queued.remove(&track).is_some() {
            if let Some(pl) = self.playing.get_mut(&track) {
                pl.stop = None;
            }
        }
    }

    /// Launch a scene row on every track with slots: empty slots stop their track.
    pub fn launch_scene(&mut self, p: &super::project::Project, row: usize, now: f64, playing: bool) {
        self.engaged = true;
        let tracks: Vec<u64> = p.tracks.iter().filter(|t| !t.slots.is_empty()).map(|t| t.id).collect();
        let mut at = now;
        for t in tracks {
            at = self.launch(p, t, Some(row), now, playing);
        }
        self.scene_follow = p.session.scenes.get(row).filter(|s| s.follow && s.follow_beats > 0.0).map(|s| (row + 1, at + s.follow_beats));
    }

    pub fn stop_all(&mut self, p: &super::project::Project, now: f64, playing: bool) {
        let ids: Vec<u64> = self.playing.keys().copied().collect();
        self.queued.clear();
        for t in ids {
            self.launch(p, t, None, now, playing);
        }
        self.scene_follow = None;
    }

    /// Back to the arrangement at once: every session clip stops now.
    pub fn back_to_arrangement(&mut self, now: f64) {
        let ids: Vec<u64> = self.playing.keys().copied().collect();
        for t in ids {
            self.end(t, now);
        }
        self.queued.clear();
        self.scene_follow = None;
        self.engaged = false;
    }

    fn end(&mut self, track: u64, at: f64) {
        if let Some(pl) = self.playing.remove(&track) {
            if let Some((_, spans)) = &mut self.writing {
                spans.push(Span { track, slot: pl.slot, start: pl.start, end: at, phase: pl.phase });
            }
        }
    }

    /// Advance to `now`: start what's due, drop what's done, fire follow actions a little
    /// ahead of their time. Returns true when the snapshot must change.
    pub fn tick(&mut self, p: &super::project::Project, now: f64, playing: bool) -> bool {
        if !playing {
            if self.is_active() {
                let ids: Vec<u64> = self.playing.keys().copied().collect();
                for t in ids {
                    self.end(t, now);
                }
                self.queued.clear();
                self.scene_follow = None;
                self.engaged = false;
                return true;
            }
            return false;
        }
        let mut changed = false;
        // follow actions and scene follow, queued half a beat ahead so they land on time
        const AHEAD: f64 = 0.5;
        if let Some((row, at)) = self.scene_follow {
            if now >= at - AHEAD {
                self.scene_follow = None;
                if row < p.session.scenes.len() {
                    let tracks: Vec<u64> = p.tracks.iter().filter(|t| !t.slots.is_empty()).map(|t| t.id).collect();
                    for t in tracks {
                        self.queue_at(p, t, Some(row), at);
                    }
                    self.scene_follow = p.session.scenes.get(row).filter(|s| s.follow && s.follow_beats > 0.0).map(|s| (row + 1, at + s.follow_beats));
                    changed = true;
                }
            }
        }
        if p.session.follow_on {
            let due: Vec<(u64, Playing)> = self.playing.iter().filter(|(t, pl)| pl.follow_at.is_some_and(|f| now >= f - AHEAD) && pl.stop.is_none() && !self.queued.contains_key(t)).map(|(t, pl)| (*t, *pl)).collect();
            for (t, pl) in due {
                let at = pl.follow_at.unwrap_or(now);
                if let Some(pm) = self.playing.get_mut(&t) {
                    pm.follow_at = None;
                }
                if let Some(next) = self.follow_target(p, t, pl.slot) {
                    self.queue_at(p, t, next, at);
                    changed = true;
                }
            }
        }
        // launches that are due
        let due: Vec<(u64, Queued)> = self.queued.iter().filter(|(_, q)| now >= q.at).map(|(t, q)| (*t, *q)).collect();
        for (t, q) in due {
            self.queued.remove(&t);
            let old = self.playing.get(&t).copied();
            self.end(t, q.at);
            if let Some(row) = q.slot {
                let Some(s) = slot(p, t, row) else { continue };
                let len = s.clip.len.max(1e-6);
                // legato: carry on from where the old clip was in its loop
                let phase = match old {
                    Some(o) if q.legato => ((q.at - o.start + o.phase) % len + len) % len,
                    _ => 0.0,
                };
                let follow = if s.s.bypass || (s.s.follow_a == FollowAction::None && s.s.follow_b == FollowAction::None) { None } else { Some(q.at + if s.s.follow_beats > 0.0 { s.s.follow_beats } else { len }) };
                self.playing.insert(t, Playing { slot: row, start: q.at, phase, stop: None, follow_at: follow });
            }
            changed = true;
        }
        // Repeat: held slots start again on every quantum
        for (t, row) in self.held.clone() {
            if slot(p, t, row).is_some_and(|s| s.s.mode == LaunchMode::Repeat) && !self.queued.contains_key(&t) {
                if let Some(pl) = self.playing.get(&t).copied().filter(|pl| pl.slot == row) {
                    let q = slot(p, t, row).and_then(|s| s.s.quantum).unwrap_or(p.session.quantum);
                    let next = q.next(now + 1e-3, &p.tempo());
                    if next > pl.start + 1e-6 {
                        self.queue_at(p, t, Some(row), next);
                        changed = true;
                    }
                }
            }
        }
        // stopped clips the engine is past
        let gone: Vec<u64> = self.playing.iter().filter(|(_, pl)| pl.stop.is_some_and(|s| now > s + 0.25)).map(|(t, _)| *t).collect();
        for t in gone {
            let at = self.playing[&t].stop.unwrap_or(now);
            self.end(t, at);
            changed = true;
        }
        changed
    }

    fn queue_at(&mut self, p: &super::project::Project, track: u64, row: Option<usize>, at: f64) {
        let row = row.filter(|r| slot(p, track, *r).is_some());
        let legato = row.and_then(|r| slot(p, track, r)).is_some_and(|s| s.s.legato);
        self.queued.insert(track, Queued { slot: row, at, legato });
        if let Some(pl) = self.playing.get_mut(&track) {
            pl.stop = Some(at);
        }
    }

    /// Where a follow action from `row` goes: Some(None) stops, None does nothing.
    fn follow_target(&mut self, p: &super::project::Project, track: u64, row: usize) -> Option<Option<usize>> {
        let s = slot(p, track, row)?.s.clone();
        let a = if (self.random(100) as u8) < s.chance_a { s.follow_a } else { s.follow_b };
        let filled: Vec<usize> = p.track(track)?.slots.iter().enumerate().filter(|(_, x)| x.is_some()).map(|(i, _)| i).collect();
        let pos = filled.iter().position(|r| *r == row).unwrap_or(0);
        let n = filled.len();
        Some(match a {
            FollowAction::None => return None,
            FollowAction::Stop => None,
            FollowAction::Again => Some(row),
            FollowAction::Next => Some(filled[(pos + 1) % n]),
            FollowAction::Previous => Some(filled[(pos + n - 1) % n]),
            FollowAction::First => filled.first().copied(),
            FollowAction::Last => filled.last().copied(),
            FollowAction::Any => Some(filled[self.random(n)]),
            FollowAction::Other => {
                if n < 2 {
                    Some(row)
                } else {
                    let k = self.random(n - 1);
                    Some(filled[if k >= pos { k + 1 } else { k }])
                }
            }
            FollowAction::Jump => Some(s.jump).filter(|r| slot(p, track, *r).is_some()),
        })
    }

    /// The launched clips of every track, for the snapshot: what plays and what's queued.
    pub fn snaps(&self, p: &super::project::Project) -> HashMap<u64, Vec<LaunchSnap>> {
        let mut out: HashMap<u64, Vec<LaunchSnap>> = HashMap::new();
        if self.playing.is_empty() && self.queued.is_empty() {
            return out;
        }
        let (tempo, tuned) = (p.tempo(), p.tuned());
        for (t, pl) in &self.playing {
            if let Some((s, tr)) = slot(p, *t, pl.slot).zip(p.track(*t)) {
                out.entry(*t).or_default().push(LaunchSnap { clip: super::project::clip_snap(&s.clip, tr, &tempo, &tuned, None), start: pl.start, stop: pl.stop, phase: pl.phase });
            }
        }
        for (t, q) in &self.queued {
            let Some(row) = q.slot else { continue };
            let Some((s, tr)) = slot(p, *t, row).zip(p.track(*t)) else { continue };
            let len = s.clip.len.max(1e-6);
            let phase = match self.playing.get(t) {
                Some(o) if q.legato => ((q.at - o.start + o.phase) % len + len) % len,
                _ => 0.0,
            };
            out.entry(*t).or_default().push(LaunchSnap { clip: super::project::clip_snap(&s.clip, tr, &tempo, &tuned, None), start: q.at, stop: None, phase });
        }
        out
    }

    /// The automation that goes with the launched clips.
    fn automation(&self, p: &super::project::Project) -> Vec<(super::automation::Target, super::autoclip::CurveClip)> {
        let mut out = Vec::new();
        let mut add = |t: u64, row: usize, start: f64, stop: Option<f64>, phase: f64| {
            let Some(s) = slot(p, t, row) else { return };
            // (a clip copied to another track leaves the old track's automation alone)
            for a in s.auto.iter().filter(|a| a.target.track() == Some(t)) {
                if let Some(pat) = p.automation.pattern(a.pattern) {
                    out.push((a.target, super::autoclip::CurveClip::launched(start, stop, phase, pat)));
                }
            }
        };
        for (t, pl) in &self.playing {
            add(*t, pl.slot, pl.start, pl.stop, pl.phase);
        }
        for (t, q) in &self.queued {
            if let Some(row) = q.slot {
                // (legato: where the clip before it was, like the clip itself)
                let phase = match (self.playing.get(t), slot(p, *t, row)) {
                    (Some(o), Some(s)) if q.legato => (q.at - o.start + o.phase).rem_euclid(s.clip.len.max(1e-6)),
                    _ => 0.0,
                };
                add(*t, row, q.at, None, phase);
            }
        }
        out
    }

    /// How far a playing clip is through its loop (0..1), for the progress pie.
    pub fn progress(&self, p: &super::project::Project, track: u64, now: f64) -> Option<(usize, f32)> {
        let pl = self.playing.get(&track)?;
        let len = slot(p, track, pl.slot)?.clip.len.max(1e-6);
        let x = ((now - pl.start + pl.phase).max(0.0) % len) / len;
        Some((pl.slot, x as f32))
    }

    /// Start writing the performance into the arrangement from `now`.
    pub fn start_writing(&mut self, now: f64) {
        self.writing = Some((now, Vec::new()));
        for pl in self.playing.values_mut() {
            // count them from `now`: their pass so far isn't part of the take
            let shift = now - pl.start;
            if shift > 0.0 {
                pl.phase += shift;
                pl.start = now;
            }
        }
    }

    /// Stop writing: the spans played since `start_writing` (clips still playing end at `now`).
    pub fn finish_writing(&mut self, now: f64) -> Vec<Span> {
        let Some((from, mut spans)) = self.writing.take() else { return Vec::new() };
        for (t, pl) in &self.playing {
            spans.push(Span { track: *t, slot: pl.slot, start: pl.start.max(from), end: now, phase: pl.phase + (from - pl.start).max(0.0) });
        }
        spans.retain(|s| s.end > s.start + 1e-6);
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::{ClipData, Project, TrackKind};

    fn project() -> (Project, u64) {
        let mut p = Project::default();
        let t = p.add_track(TrackKind::Instrument, "Drums");
        let mk = |len: f64, name: &str| Some(SlotClip { clip: Clip { name: name.into(), len, data: ClipData::Midi(Vec::new()), ..Default::default() }, s: SlotSettings::default(), auto: Vec::new() });
        let tr = p.tracks.iter_mut().find(|x| x.id == t).unwrap();
        tr.slots = vec![mk(4.0, "a"), mk(8.0, "b"), None, mk(2.0, "d")];
        (p, t)
    }

    #[test]
    fn launches_land_on_the_quantum() {
        let (p, t) = project();
        let tempo = p.tempo();
        assert_eq!(Quantum::Bar.next(0.0, &tempo), 0.0);
        assert_eq!(Quantum::Bar.next(0.1, &tempo), 4.0);
        assert_eq!(Quantum::Bars2.next(4.5, &tempo), 8.0);
        assert_eq!(Quantum::Beat.next(2.3, &tempo), 3.0);
        assert_eq!(Quantum::None.next(2.3, &tempo), 2.3);
        let mut l = Launcher::default();
        assert_eq!(l.launch(&p, t, Some(0), 1.2, true), 4.0);
        assert!(!l.tick(&p, 3.9, true) && l.playing.is_empty());
        assert!(l.tick(&p, 4.0, true));
        assert_eq!(l.playing[&t].slot, 0);
        // the next one replaces it at the next bar, and the old one stops there
        l.launch(&p, t, Some(1), 5.0, true);
        assert_eq!(l.playing[&t].stop, Some(8.0));
        let snaps = l.snaps(&p);
        assert_eq!(snaps[&t].len(), 2, "playing and queued both reach the engine");
        l.tick(&p, 8.0, true);
        assert_eq!((l.playing[&t].slot, l.playing[&t].start), (1, 8.0));
        // cancel: nothing changes
        l.launch(&p, t, Some(3), 9.0, true);
        l.cancel(t);
        assert!(l.queued.is_empty() && l.playing[&t].stop.is_none());
        // an empty slot stops the track
        l.launch(&p, t, Some(2), 9.0, true);
        l.tick(&p, 12.0, true);
        assert!(l.playing.is_empty());
    }

    #[test]
    fn follow_actions_and_legato() {
        let (mut p, t) = project();
        {
            let s = p.tracks[0].slots[0].as_mut().unwrap();
            s.s.follow_a = FollowAction::Next;
            s.s.follow_beats = 8.0;
            let d = p.tracks[0].slots[3].as_mut().unwrap();
            d.s.legato = true;
        }
        let mut l = Launcher::default();
        l.launch(&p, t, Some(0), 0.0, true);
        l.tick(&p, 0.0, true);
        // half a beat before beat 8 the next clip is queued for beat 8
        l.tick(&p, 7.6, true);
        assert_eq!(l.queued[&t].slot, Some(1));
        assert_eq!(l.queued[&t].at, 8.0);
        l.tick(&p, 8.0, true);
        assert_eq!(l.playing[&t].slot, 1);
        // follow actions off for the session: nothing more happens
        p.session.follow_on = false;
        // legato: slot 3 (2 beats) launched at beat 13 takes the old clip's place in time
        l.launch(&p, t, Some(3), 12.5, true);
        l.tick(&p, 16.0, true);
        let pl = l.playing[&t];
        assert_eq!(pl.start, 16.0);
        assert!((pl.phase - 0.0).abs() < 1e-9, "8 beats into an 8-beat loop: phase 0 of 2");
        // passes: a 2-beat loop from 16 covers 16..18, 18..20
        let s = &l.snaps(&p)[&t][0];
        let mut out = [(0.0, 0.0, 0.0); 4];
        let n = s.passes(17.0, 19.0, 0.0, &mut out);
        assert_eq!(&out[..n], &[(16.0, 2.0, 16.0), (18.0, 2.0, 18.0)]);
    }

    #[test]
    fn performance_writes_spans() {
        let (p, t) = project();
        let mut l = Launcher::default();
        l.start_writing(0.0);
        l.launch(&p, t, Some(0), 0.0, true);
        l.tick(&p, 0.0, true);
        l.launch(&p, t, Some(1), 3.0, true);
        l.tick(&p, 4.0, true);
        let spans = l.finish_writing(10.0);
        assert_eq!(spans, vec![Span { track: t, slot: 0, start: 0.0, end: 4.0, phase: 0.0 }, Span { track: t, slot: 1, start: 4.0, end: 10.0, phase: 0.0 }]);
    }
}

// ------------------------------------------------------------------ DawState: the Session page

use super::project::{ClipData, TrackKind};
use super::DawState;

impl DawState {
    /// The snapshot to play: the project, plus the launched session clips.
    pub fn live_snapshot(&self) -> super::project::Snap {
        let mut s = self.project.snapshot();
        if self.launcher.engaged {
            s.session_only = true;
            // launches are timed in song beats: the arrangement's loop would pull the clock back
            s.loop_range = None;
        }
        if self.launcher.is_active() {
            let mut m = self.launcher.snaps(&self.project);
            for t in s.tracks.iter_mut() {
                if let Some(v) = m.remove(&t.id) {
                    t.launch = v;
                }
            }
            for (target, c) in self.launcher.automation(&self.project) {
                let i = s.auto.index(target).unwrap_or_else(|| {
                    s.auto.targets.push(super::automation::TargetSnap { target, base: self.project.target_base(target).unwrap_or(0.5), lane: None, launched: Vec::new(), mods: Vec::new() });
                    s.auto.targets.len() - 1
                });
                s.auto.targets[i].launched.push(c);
            }
        }
        s
    }

    /// Every track gets one slot per scene row.
    pub fn fit_slots(&mut self) {
        let rows = self.project.session.scenes.len();
        for t in self.project.tracks.iter_mut().filter(|t| t.kind != TrackKind::Group) {
            t.slots.resize_with(rows, || None);
        }
    }

    /// Called every frame: launches land, follow actions fire, a finished take is written.
    pub fn session_tick(&mut self) {
        let playing = self.engine.shared.is_playing();
        let now = self.position_beats();
        if self.launcher.tick(&self.project, now, playing) {
            self.snap_dirty = true;
        }
        if !playing && self.launcher.writing.is_some() {
            self.finish_session_take(now);
        }
    }

    fn launch_from_stop(&mut self) -> (f64, bool) {
        let playing = self.engine.shared.is_playing();
        let now = self.position_beats();
        if !playing {
            self.play();
        }
        (now, playing)
    }

    pub fn launch_slot(&mut self, track: u64, row: usize) {
        let (now, playing) = self.launch_from_stop();
        // Toggle: a second click on the playing clip stops it
        let toggle = self.project.track(track).and_then(|t| t.slots.get(row)?.as_ref()).is_some_and(|s| s.s.mode == LaunchMode::Toggle);
        let again = self.launcher.playing.get(&track).is_some_and(|p| p.slot == row && p.stop.is_none());
        let what = if toggle && again { None } else { Some(row) };
        self.launcher.launch(&self.project, track, what, now, playing);
        self.snap_dirty = true;
    }

    /// The pointer let go of a slot: Gate clips stop, Repeat stops repeating.
    pub fn release_slot(&mut self, track: u64, row: usize) {
        self.launcher.held.retain(|h| *h != (track, row));
        let gate = self.project.track(track).and_then(|t| t.slots.get(row)?.as_ref()).is_some_and(|s| s.s.mode == LaunchMode::Gate);
        let mine = self.launcher.playing.get(&track).is_some_and(|p| p.slot == row) || self.launcher.queued.get(&track).is_some_and(|q| q.slot == Some(row));
        if gate && mine {
            let now = self.position_beats();
            self.launcher.launch(&self.project, track, None, now, true);
            self.snap_dirty = true;
        }
    }

    pub fn launch_scene(&mut self, row: usize) {
        self.fit_slots();
        let (now, playing) = self.launch_from_stop();
        self.launcher.launch_scene(&self.project, row, now, playing);
        self.snap_dirty = true;
    }

    pub fn stop_track_clip(&mut self, track: u64) {
        let now = self.position_beats();
        let playing = self.engine.shared.is_playing();
        self.launcher.launch(&self.project, track, None, now, playing);
        self.snap_dirty = true;
    }

    pub fn stop_session(&mut self) {
        let now = self.position_beats();
        let playing = self.engine.shared.is_playing();
        self.launcher.stop_all(&self.project, now, playing);
        self.snap_dirty = true;
    }

    pub fn cancel_launch(&mut self, track: u64) {
        self.launcher.cancel(track);
        self.snap_dirty = true;
    }

    pub fn back_to_arrangement(&mut self) {
        let now = self.position_beats();
        self.launcher.back_to_arrangement(now);
        self.snap_dirty = true;
    }

    /// A new empty MIDI clip (one bar) in a slot.
    pub fn new_slot_clip(&mut self, track: u64, row: usize) -> Option<u64> {
        self.fit_slots();
        let id = self.project.new_id();
        let pattern = self.project.new_id();
        let bar = self.project.beats_per_bar.max(1) as f64;
        let t = self.project.track_mut(track)?;
        if t.kind != TrackKind::Instrument {
            return None;
        }
        let name = format!("{} {}", t.name, row + 1);
        *t.slots.get_mut(row)? = Some(SlotClip { clip: Clip { id, name, len: bar, data: ClipData::Midi(Vec::new()), pattern, ..Default::default() }, auto: Vec::new(), s: SlotSettings::default() });
        Some(id)
    }

    /// Make sure scene `row` exists (adding scenes), with a slot on every track.
    fn ensure_row(&mut self, row: usize) {
        while self.project.session.scenes.len() <= row {
            let n = self.project.session.scenes.len() + 1;
            self.project.session.scenes.push(SceneRow { name: format!("Scene {n}"), ..Default::default() });
        }
        self.fit_slots();
    }

    /// Can `c` go on `tid`? MIDI on instrument tracks, audio on audio tracks.
    pub fn fits(&self, tid: u64, midi: bool) -> bool {
        self.project.track(tid).is_some_and(|t| if midi { t.kind == TrackKind::Instrument } else { t.kind == TrackKind::Audio })
    }

    /// Put a copy of `c` in a slot (replacing what was there); its start is dropped.
    pub fn put_slot(&mut self, tid: u64, row: usize, c: &Clip) {
        self.ensure_row(row);
        let mut k = self.fresh_clip(c);
        k.id = self.project.new_id();
        k.start = 0.0;
        k.muted = false;
        if let ClipData::Midi(ns) = &mut k.data {
            for n in ns.iter_mut() {
                n.selected = false;
            }
        }
        let (keep, auto) = self.project.track(tid).and_then(|t| t.slots.get(row)?.as_ref()).map(|s| (s.s.clone(), s.auto.clone())).unwrap_or_default();
        if let Some(sl) = self.project.track_mut(tid).and_then(|t| t.slots.get_mut(row)) {
            *sl = Some(SlotClip { clip: k, s: keep, auto });
        }
        self.snap_dirty = true;
    }

    fn first_free(&self, tid: u64, from: usize) -> usize {
        let t = self.project.track(tid);
        (from..).find(|r| t.and_then(|t| t.slots.get(*r)).is_none_or(|s| s.is_none())).unwrap_or(from)
    }

    /// Put a copy of arrangement clip `cid` into the first empty slot of its track (or `row`).
    pub fn clip_to_slot(&mut self, cid: u64, row: Option<usize>) -> Option<usize> {
        self.fit_slots();
        let (tid, c) = self.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == cid).map(|c| (t.id, c.clone())))?;
        let row = row.unwrap_or_else(|| self.first_free(tid, 0));
        self.put_slot(tid, row, &c);
        Some(row)
    }

    /// Arrangement clips dropped on slot (`tid`, `row`): the first goes there if it fits the
    /// track (else to its own track's slot in that row), the others to their own tracks, from
    /// that row down to the first empty slot. Returns how many went in. One undo step.
    pub fn drop_clips_on_slot(&mut self, ids: &[u64], tid: u64, row: usize) -> usize {
        let clips: Vec<(u64, Clip)> = ids.iter().filter_map(|id| self.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == *id).map(|c| (t.id, c.clone())))).collect();
        if clips.is_empty() {
            return 0;
        }
        self.push_undo();
        let mut n = 0;
        for (i, (own, c)) in clips.iter().enumerate() {
            let (t, r) = if i == 0 && self.fits(tid, c.is_midi()) { (tid, row) } else if i == 0 { (*own, row) } else { (*own, self.first_free(*own, row)) };
            self.put_slot(t, r, c);
            n += 1;
        }
        n
    }

    /// Selected arrangement clips into one new scene row (clips sharing a track take the rows
    /// under it), in time order. Returns the row.
    pub fn send_to_session(&mut self, ids: &[u64]) -> Option<usize> {
        let mut clips: Vec<(u64, Clip)> = ids.iter().filter_map(|id| self.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == *id).map(|c| (t.id, c.clone())))).collect();
        if clips.is_empty() {
            return None;
        }
        clips.sort_by(|a, b| a.1.start.total_cmp(&b.1.start));
        self.fit_slots();
        let tracks: Vec<u64> = clips.iter().map(|c| c.0).collect();
        let rows = self.project.session.scenes.len();
        // the first row empty on every track involved
        let row = (0..rows + 1).find(|r| tracks.iter().all(|t| self.project.track(*t).and_then(|t| t.slots.get(*r)).is_none_or(|s| s.is_none()))).unwrap_or(rows);
        self.push_undo();
        for (t, c) in clips {
            let r = self.first_free(t, row);
            self.put_slot(t, r, &c);
        }
        Some(row)
    }

    /// Move (or copy) a slot's clip onto another slot of a track that takes it.
    pub fn move_slot(&mut self, from: (u64, usize), to: (u64, usize), copy: bool) -> bool {
        if from == to {
            return false;
        }
        let Some(sc) = self.project.track(from.0).and_then(|t| t.slots.get(from.1)?.clone()) else { return false };
        if !self.fits(to.0, sc.clip.is_midi()) {
            self.status = Some(if sc.clip.is_midi() { "MIDI clips go on instrument tracks".into() } else { "Audio clips go on audio tracks".into() });
            return false;
        }
        self.push_undo();
        self.ensure_row(to.1);
        let moved = if copy {
            let mut k = sc.clone();
            k.clip = self.fresh_clip(&sc.clip);
            k.clip.id = self.project.new_id();
            k
        } else {
            if self.launcher.playing.get(&from.0).is_some_and(|p| p.slot == from.1) {
                self.stop_track_clip(from.0);
            }
            if let Some(x) = self.project.track_mut(from.0).and_then(|t| t.slots.get_mut(from.1)) {
                *x = None;
            }
            sc
        };
        if let Some(x) = self.project.track_mut(to.0).and_then(|t| t.slots.get_mut(to.1)) {
            *x = Some(moved);
        }
        self.snap_dirty = true;
        true
    }

    /// A file dropped on a slot: audio on an audio track, a MIDI file on an instrument track.
    pub fn file_to_slot(&mut self, path: &std::path::Path, tid: u64, row: usize) -> Result<(), String> {
        let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let kind = self.project.track(tid).map(|t| t.kind).ok_or("no such track")?;
        if super::midi_import::is_midi(path) {
            if kind != TrackKind::Instrument {
                return Err("MIDI files go on instrument tracks".into());
            }
            let f = super::midi_import::read(path).map_err(|e| format!("{e:#}"))?;
            let mut notes: Vec<super::project::Note> = f.parts.iter().flat_map(|p| p.notes.iter().cloned()).collect();
            notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
            let bar = self.project.beats_per_bar.max(1) as f64;
            let end = notes.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
            let pattern = self.project.new_id();
            let c = Clip { name, len: ((end / bar).ceil() * bar).max(bar), data: ClipData::Midi(notes), pattern, ..Default::default() };
            self.push_undo();
            self.put_slot(tid, row, &c);
            return Ok(());
        }
        if kind != TrackKind::Audio {
            return Err("Audio goes on audio tracks (drop it on an instrument track's header to load its sampler)".into());
        }
        let (buf, _) = DawState::load_audio_heard(path, self.engine.sample_rate(), crate::video::hear::of(path))?;
        let secs = buf.len() as f64 / buf.sample_rate.max(1) as f64;
        let len = self.project.tempo().add_secs(0.0, secs);
        let video = Some(path.to_path_buf()).filter(|p| crate::video::is_video(p));
        let c = Clip { name, len, data: ClipData::Audio(super::project::AudioClip { buf, offset: 0, gain: 1.0, video, path: Some(path.to_path_buf()), moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() }), ..Default::default() };
        self.push_undo();
        self.put_slot(tid, row, &c);
        Ok(())
    }

    /// A linked copy of pattern `pattern` in a slot (instrument tracks).
    pub fn pattern_to_slot(&mut self, pattern: u64, tid: u64, row: usize) -> bool {
        let Some(c) = self.project.tracks.iter().flat_map(|t| t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip))).find(|c| c.pattern == pattern).cloned() else { return false };
        if !self.fits(tid, true) {
            return false;
        }
        self.push_undo();
        self.put_slot(tid, row, &c);
        true
    }

    /// The arrangement cut into sections (at the markers, or every `bars` bars), each one a
    /// new scene after the used rows: per track, the notes of that stretch as one clip (an
    /// exact pattern copy stays linked), and the audio clip playing at its start. Empty
    /// sections are skipped. Returns how many scenes were made.
    pub fn scenes_from_arrangement(&mut self, by_markers: bool, bars: u32) -> usize {
        let tempo = self.project.tempo();
        let end = self.project.song_end();
        if end <= 0.0 {
            return 0;
        }
        let mut cuts: Vec<(f64, String)> = Vec::new();
        if by_markers && !self.project.markers.is_empty() {
            if self.project.markers[0].beat > 1e-6 {
                cuts.push((0.0, "Start".into()));
            }
            cuts.extend(self.project.markers.iter().filter(|m| m.beat < end).map(|m| (m.beat, m.name.clone())));
        } else {
            let bars = bars.max(1) as i64;
            let mut b = 0;
            loop {
                let at = tempo.bar_start(b);
                if at >= end - 1e-6 {
                    break;
                }
                cuts.push((at, format!("Bars {}–{}", b + 1, b + bars)));
                b += bars;
                if cuts.len() >= 256 {
                    break;
                }
            }
        }
        let sections: Vec<(f64, f64, String)> = cuts.iter().enumerate().map(|(i, (a, n))| (*a, cuts.get(i + 1).map_or(end, |c| c.0), n.clone())).filter(|s| s.1 > s.0 + 1e-6).collect();
        self.fit_slots();
        // after the last row anything is in
        let used = self.project.tracks.iter().filter_map(|t| t.slots.iter().rposition(|s| s.is_some())).max().map_or(0, |r| r + 1);
        let tracks: Vec<(u64, TrackKind, Vec<Clip>)> = self.project.tracks.iter().filter(|t| t.kind != TrackKind::Group).map(|t| (t.id, t.kind, t.clips.iter().filter(|c| !c.muted).cloned().collect())).collect();
        self.push_undo();
        let mut row = used;
        for (a, b, name) in sections {
            let mut any = false;
            for (tid, kind, clips) in &tracks {
                let made = match kind {
                    TrackKind::Instrument => {
                        let inside: Vec<&Clip> = clips.iter().filter(|c| c.is_midi() && c.start < b - 1e-6 && c.end() > a + 1e-6).collect();
                        match inside.as_slice() {
                            [] => None,
                            [c] if (c.start - a).abs() < 1e-6 && (c.len - (b - a)).abs() < 1e-6 => Some((*c).clone()),
                            _ => {
                                let mut notes = Vec::new();
                                for c in &inside {
                                    if c.is_midi() {
                                        for n in c.played_notes().iter() {
                                            let at = c.start + n.start;
                                            if at >= a - 1e-9 && at < b - 1e-9 {
                                                let mut n = n.clone();
                                                n.start = at - a;
                                                n.trim(n.len.min(c.len - (at - c.start)).min(b - at));
                                                notes.push(n);
                                            }
                                        }
                                    }
                                }
                                if notes.is_empty() {
                                    None
                                } else {
                                    notes.sort_by(|x, y| x.start.total_cmp(&y.start).then(x.key.cmp(&y.key)));
                                    let pattern = self.project.new_id();
                                    Some(Clip { name: name.clone(), len: b - a, data: ClipData::Midi(notes), pattern, ..Default::default() })
                                }
                            }
                        }
                    }
                    TrackKind::Audio => clips.iter().filter(|c| !c.is_midi() && c.start <= a + 1e-6 && c.end() > a + 1e-6).chain(clips.iter().filter(|c| !c.is_midi() && (c.start - a).abs() < 1e-6)).next().map(|c| {
                        let mut k = c.clone();
                        if let ClipData::Audio(x) = &mut k.data {
                            x.offset += x.samples(tempo.dur(c.start, a).max(0.0)).round() as usize;
                        }
                        k.len = c.end().min(b) - a;
                        k
                    }),
                    _ => None,
                };
                if let Some(c) = made {
                    self.put_slot(*tid, row, &c);
                    any = true;
                }
            }
            if any {
                self.ensure_row(row);
                self.project.session.scenes[row].name = name;
                row += 1;
            }
        }
        row - used
    }

    /// A copy of slot `from`'s clip in the arrangement at `beat`, on `track` if it takes it
    /// (else the slot's own track).
    pub fn slot_to_arrangement(&mut self, from: (u64, usize), track: Option<u64>, beat: f64) -> Option<u64> {
        let c = self.project.track(from.0)?.slots.get(from.1)?.as_ref()?.clip.clone();
        let tid = track.filter(|t| self.fits(*t, c.is_midi())).unwrap_or(from.0);
        self.push_undo();
        let mut k = self.fresh_clip(&c);
        k.id = self.project.new_id();
        k.start = beat.max(0.0);
        let id = k.id;
        self.project.track_mut(tid)?.clips.push(k);
        self.selected_track = Some(tid);
        self.select_clips(vec![id]);
        self.snap_dirty = true;
        Some(id)
    }

    /// Copies of a scene row's clips into the arrangement at `at` (each on its track).
    pub fn scene_to_arrangement(&mut self, row: usize, at: f64) -> usize {
        let items: Vec<(u64, Clip)> = self.project.tracks.iter().filter_map(|t| Some((t.id, t.slots.get(row)?.as_ref()?.clip.clone()))).collect();
        let mut n = 0;
        for (tid, c) in items {
            let mut k = self.fresh_clip(&c);
            k.id = self.project.new_id();
            k.start = at;
            if let Some(t) = self.project.track_mut(tid) {
                t.clips.push(k);
                n += 1;
            }
        }
        self.snap_dirty = true;
        n
    }

    /// Writing the performance: start (from the playhead) or stop and write.
    pub fn toggle_session_take(&mut self) {
        let now = self.position_beats();
        if self.launcher.writing.is_some() {
            self.finish_session_take(now);
        } else {
            self.launcher.start_writing(now);
            self.snap_dirty = true;
            if !self.engine.shared.is_playing() {
                self.play();
            }
        }
    }

    /// Write what played since `toggle_session_take` into the arrangement: on each track that
    /// played, the arrangement over that time is replaced by the clips heard (one copy per pass
    /// of the loop, linked to the slot's pattern). One undo step.
    pub fn finish_session_take(&mut self, now: f64) {
        let spans = self.launcher.finish_writing(now);
        if spans.is_empty() {
            return;
        }
        self.push_undo();
        let tempo = self.project.tempo();
        // clear the written range on each track
        let mut ranges: HashMap<u64, (f64, f64)> = HashMap::new();
        for s in &spans {
            let r = ranges.entry(s.track).or_insert((s.start, s.end));
            r.0 = r.0.min(s.start);
            r.1 = r.1.max(s.end);
        }
        for (tid, (a, b)) in ranges {
            for at in [a, b] {
                let cut: Vec<Clip> = self.project.track(tid).map(|t| t.clips.iter().filter(|c| c.start + 1e-6 < at && c.end() - 1e-6 > at).cloned().collect()).unwrap_or_default();
                for c in cut {
                    self.split_one(tid, &c, at);
                }
            }
            let gone: Vec<u64> = self.project.track(tid).map(|t| t.clips.iter().filter(|c| c.start >= a - 1e-6 && c.end() <= b + 1e-6).map(|c| c.id).collect()).unwrap_or_default();
            if let Some(t) = self.project.track_mut(tid) {
                t.clips.retain(|c| !gone.contains(&c.id));
            }
        }
        let mut written = 0;
        for s in spans {
            self.write_slot_auto(&s);
            let Some(sc) = self.project.track(s.track).and_then(|t| t.slots.get(s.slot)?.as_ref()).map(|x| x.clip.clone()) else { continue };
            let len = sc.len.max(1e-6);
            let mut pos = s.start;
            let mut phase = s.phase % len;
            while pos < s.end - 1e-6 {
                let pass = (len - phase).min(s.end - pos);
                let mut k = self.fresh_clip(&sc);
                k.id = self.project.new_id();
                k.start = pos;
                k.len = pass;
                if phase > 1e-9 {
                    // starts inside the loop (legato or a take begun mid-clip): its own notes
                    match &mut k.data {
                        ClipData::Midi(ns) => {
                            *ns = sc.played_notes();
                            k.offset = 0.0;
                            ns.retain(|n| n.start >= phase - 1e-9);
                            for n in ns.iter_mut() {
                                n.start -= phase;
                            }
                            k.pattern = self.project.new_id();
                        }
                        ClipData::Audio(a) => {
                            let secs = tempo.secs(pos + phase) - tempo.secs(pos);
                            if a.moves.active() {
                                a.moves = a.moves.split(tempo.dur(pos, pos + pass + phase), secs).1;
                            }
                            a.offset += a.samples(secs).round() as usize;
                        }
                    }
                }
                if let Some(t) = self.project.track_mut(s.track) {
                    t.clips.push(k);
                    written += 1;
                }
                pos += pass;
                phase = 0.0;
            }
        }
        self.snap_dirty = true;
        self.status = Some(format!("Wrote the session performance into the arrangement ({written} clip{})", if written == 1 { "" } else { "s" }));
    }

    /// The automation of a launched clip, as an automation clip over the time it played.
    fn write_slot_auto(&mut self, s: &Span) {
        use super::autoclip::AutoClip;
        let Some(autos) = self.project.track(s.track).and_then(|t| t.slots.get(s.slot)?.as_ref()).map(|x| x.auto.clone()) else { return };
        for a in autos.iter().filter(|a| a.target.track() == Some(s.track)) {
            crate::ui::daw::automation::add_lane(self, a.target);
            let Some(l) = self.project.automation.lanes.iter_mut().find(|l| l.target == a.target) else { continue };
            l.clips.retain(|c| c.start < s.start - 1e-6 || c.end() > s.end + 1e-6);
            let lane = l.id;
            self.put_auto_clip(lane, AutoClip { pattern: a.pattern, start: s.start, len: s.end - s.start, offset: s.phase, looped: true, ..Default::default() });
        }
    }
}
