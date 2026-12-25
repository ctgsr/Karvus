//! Trigger mode: keys played by hand start stretches of the track's patterns, for as long as
//! they are held or once through. Also the versions (save points) that a lane chooses.

use super::autoclip::Curve;
use super::automation::Target;
use super::project::{window_notes, Clip, ClipData, KeyPlaces, Note, Project, Track};
use crate::plugins::MidiEvent;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

/// Most stretches of one pattern, and of one track.
pub const MAX: usize = 128;
/// Stretches that play at once on a track.
pub const VOICES: usize = 16;

/// A stretch of a pattern, and the key that plays it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trigger {
    pub key: u8,
    /// Pattern beats.
    pub from: f64,
    pub len: f64,
    /// Only while the key is held; off: once through.
    pub hold: bool,
    /// Round and round (without `hold`, until the key is pressed again).
    pub looped: bool,
}

impl Default for Trigger {
    fn default() -> Self {
        Self { key: 36, from: 0.0, len: 4.0, hold: true, looped: false }
    }
}

impl Trigger {
    pub fn ok(&self) -> bool {
        self.key < 128 && self.from.is_finite() && self.from.abs() < 1e6 && self.len.is_finite() && (1.0 / 64.0..1e5).contains(&self.len)
    }
}

/// How a track takes its triggers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TriggerMode {
    pub on: bool,
    /// A new stretch ends the one before.
    pub mono: bool,
    /// Stretches start on multiples of these beats (0: at once).
    pub sync: f64,
}

impl TriggerMode {
    pub fn clean(self) -> Self {
        Self { sync: if self.sync.is_finite() { self.sync.clamp(0.0, 64.0) } else { 0.0 }, ..self }
    }
}

/// A stretch, ready to play.
pub struct Stretch {
    pub t: Trigger,
    pub notes: Vec<Note>,
    pub keys: Vec<u8>,
}

pub struct TrigSnap {
    pub mono: bool,
    pub sync: f64,
    pub list: Vec<Stretch>,
}

impl TrigSnap {
    pub fn of(&self, key: u8) -> Option<usize> {
        self.list.iter().position(|s| s.t.key == key)
    }
}

impl Track {
    /// The triggers of the track's patterns: (a clip of the pattern, the trigger); of two on
    /// one key the first counts.
    pub fn trigger_list(&self) -> Vec<(&Clip, Trigger)> {
        let mut out: Vec<(&Clip, Trigger)> = Vec::new();
        for c in self.clips.iter().chain(self.slots.iter().flatten().map(|s| &s.clip)) {
            for t in c.extra.iter().flat_map(|x| &x.triggers) {
                if out.len() < MAX && !out.iter().any(|o| o.1.key == t.key) {
                    out.push((c, *t));
                }
            }
        }
        out
    }

    /// The clips that hold the notes of the stretches (for what the samplers have to render).
    pub fn trigger_clips(&self) -> Vec<Clip> {
        if !self.trigger.on {
            return Vec::new();
        }
        self.trigger_list().into_iter().map(|(c, t)| stretch(c, &t)).collect()
    }

    pub fn trig_snap(&self, places: &KeyPlaces) -> Option<Arc<TrigSnap>> {
        if !self.trigger.on {
            return None;
        }
        let list = self
            .trigger_list()
            .into_iter()
            .map(|(c, t)| {
                let (notes, keys) = places.notes_and_keys(&stretch(c, &t));
                Stretch { t, notes, keys }
            })
            .collect();
        Some(Arc::new(TrigSnap { mono: self.trigger.mono, sync: self.trigger.sync, list }))
    }
}

fn stretch(c: &Clip, t: &Trigger) -> Clip {
    let notes = match &c.data {
        ClipData::Midi(n) => window_notes(n, t.from, t.len).into_iter().filter(|n| n.start >= 0.0).collect(),
        ClipData::Audio(_) => Vec::new(),
    };
    Clip { start: 0.0, len: t.len, data: ClipData::Midi(notes), ..Default::default() }
}

/// The notes that pressing keys (`played`: song beats) gave, for a recording: those on trigger
/// keys become the notes of their stretches.
pub fn expand(tr: &Track, played: Vec<Note>) -> Vec<Note> {
    if !tr.trigger.on {
        return played;
    }
    let list: Vec<(Trigger, Vec<Note>)> = tr
        .trigger_list()
        .into_iter()
        .map(|(c, t)| (t, if let ClipData::Midi(n) = stretch(c, &t).data { n } else { Vec::new() }))
        .collect();
    let mut played = played;
    played.sort_by(|a, b| a.start.total_cmp(&b.start));
    let last = played.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
    let mut out = Vec::new();
    // (start, end, stretch, velocity)
    let mut runs: Vec<(f64, f64, usize, u8)> = Vec::new();
    for n in played {
        let Some(i) = list.iter().position(|l| l.0.key == n.key) else {
            out.push(n);
            continue;
        };
        let t = &list[i].0;
        let s = tr.trigger.sync;
        let at = if s > 0.0 { (n.start / s - 1e-6).ceil() * s } else { n.start };
        // pressed again: one that goes round ends
        if let Some(r) = runs.iter_mut().find(|r| r.2 == i && r.1 > n.start) {
            r.1 = at.max(r.0);
            if t.looped && !t.hold {
                continue;
            }
        }
        if tr.trigger.mono {
            runs.iter_mut().for_each(|r| r.1 = r.1.min(at));
        }
        let end = match (t.hold, t.looped) {
            (true, false) => (n.start + n.len).min(at + t.len),
            (true, true) => n.start + n.len,
            (false, false) => at + t.len,
            (false, true) => last.max(at + t.len),
        };
        runs.push((at, end, i, n.vel));
    }
    for (from, to, i, vel) in runs {
        let (t, notes) = &list[i];
        let mut k = from;
        while k < to - 1e-9 && out.len() < super::noteshape::MAX_NOTES {
            for n in notes.iter().filter(|n| k + n.start < to - 1e-9) {
                let mut m = n.clone();
                let len = n.len.min(t.len - n.start).min(to - k - n.start);
                m.trim(len);
                m.start = k + n.start;
                m.vel = loud(n.vel, vel);
                out.push(m);
            }
            k += t.len;
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// A note's velocity in a stretch started this hard (100 leaves it).
pub fn loud(vel: u8, pressed: u8) -> u8 {
    (vel as u32 * pressed as u32 / 100).clamp(1, 127) as u8
}

/// A stretch that plays.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    pub i: usize,
    pub id: u32,
    pub vel: u8,
    /// Where in it the block starts (beats; below 0 it waits).
    pub pos: f64,
    /// Over at the end of this block.
    pub over: bool,
}

/// The stretches of a track, on the audio thread.
#[derive(Default)]
pub struct Runs {
    pub list: Vec<Run>,
    /// Notes that sound: (key, sample of the end on the engine's own clock, how fast, run).
    pub held: Vec<(u8, u64, u8, u32)>,
    next: u32,
}

impl Runs {
    pub fn stop(&mut self, id: u32, out: &mut Vec<MidiEvent>) {
        self.list.retain(|r| r.id != id);
        self.held.retain(|h| {
            if h.3 == id {
                out.push(MidiEvent::note_off(0, h.0));
            }
            h.3 != id
        });
    }

    pub fn clear(&mut self, out: &mut Vec<MidiEvent>) {
        self.list.clear();
        for h in self.held.drain(..) {
            out.push(MidiEvent::note_off(0, h.0));
        }
    }

    /// A key by hand; false when it isn't a trigger. `beat`: the song's, while it plays.
    pub fn press(&mut self, s: &TrigSnap, e: &MidiEvent, beat: Option<f64>, out: &mut Vec<MidiEvent>) -> bool {
        let Some(i) = s.of(e.d1).filter(|_| e.is_note_on() || e.is_note_off()) else { return false };
        let t = &s.list[i].t;
        let was = self.list.iter().find(|r| r.i == i).copied();
        if e.is_note_off() {
            if let Some(r) = was.filter(|_| t.hold) {
                self.stop(r.id, out);
            }
            return true;
        }
        if let Some(r) = was {
            self.stop(r.id, out);
            if t.looped && !t.hold {
                return true;
            }
        }
        let wait = if s.sync > 0.0 {
            // with the song, or with what already plays
            let on = beat.or_else(|| self.list.iter().find(|r| r.pos >= 0.0).map(|r| r.pos));
            on.map_or(0.0, |b| (s.sync - b.rem_euclid(s.sync)) % s.sync)
        } else {
            0.0
        };
        if s.mono {
            while let Some(r) = self.list.first().copied() {
                self.stop(r.id, out);
            }
        }
        while self.list.len() >= VOICES {
            let id = self.list[0].id;
            self.stop(id, out);
        }
        self.next = self.next.wrapping_add(1);
        self.list.push(Run { i, id: self.next, vel: e.d2, pos: -wait, over: false });
        true
    }
}

impl Project {
    /// What the lanes say of the versions of each track's patterns.
    pub fn versions(&self) -> HashMap<u64, Curve> {
        let a = &self.automation;
        let mut out = HashMap::new();
        for l in a.lanes.iter().filter(|l| l.enabled) {
            if let Target::Version(t) = l.target {
                let c = a.curve(l);
                if !c.is_empty() {
                    out.insert(t, c);
                }
            }
        }
        out
    }
}

/// The version (0: what the clip says, 1 = A) of a lane's value, and back.
pub fn version_of(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * super::pattern::SAVES as f32).round() as u8
}
pub fn version_norm(i: u8) -> f32 {
    i as f32 / super::pattern::SAVES as f32
}

/// The clip as it is heard under a lane of versions: each note is of the version chosen where
/// it starts.
pub fn versioned<'a>(c: &'a Clip, lane: Option<&Curve>) -> Cow<'a, Clip> {
    let (Some(lane), Some(x), ClipData::Midi(own)) = (lane, &c.extra, &c.data) else { return Cow::Borrowed(c) };
    if x.saves.iter().all(|s| s.is_none()) {
        return Cow::Borrowed(c);
    }
    // (a version that isn't there: what the clip says)
    let has = |v: u8| v > 0 && x.saves.get(v as usize - 1).is_some_and(|s| s.is_some());
    let at = |b: f64| lane.at(b).map(version_of).filter(|v| has(*v)).unwrap_or(c.plays);
    let part = |v: u8| match (v as usize).checked_sub(1).and_then(|i| x.saves.get(i)).and_then(|s| s.as_ref()) {
        Some(s) => (&s.notes, &s.cc),
        None => (own, &x.cc),
    };
    let first = at(c.start + 1e-6);
    let mut notes = Vec::new();
    let mut done = Vec::new();
    for v in (0..=super::pattern::SAVES as u8).filter(|v| *v == c.plays || has(*v)) {
        if done.contains(&v) {
            continue;
        }
        done.push(v);
        notes.extend(part(v).0.iter().filter(|n| at(c.start + n.start - c.offset + 1e-6) == v).cloned());
    }
    notes.sort_by(|a, b| a.start.total_cmp(&b.start));
    let extra = super::pattern::Extras { cc: part(first).1.clone(), ..Default::default() };
    Cow::Owned(Clip { data: ClipData::Midi(notes), extra: Some(Arc::new(extra)), plays: 0, ..c.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::automation::{Lane, Point};
    use crate::daw::pattern::{edit, Save};

    fn note(start: f64, key: u8) -> Note {
        Note { start, len: 0.5, key, vel: 100, ..Default::default() }
    }

    fn track(ts: &[Trigger], mode: TriggerMode) -> Project {
        let mut p = Project::default();
        let mut c = Clip { id: 5, len: 8.0, data: ClipData::Midi((0..8).map(|i| note(i as f64, 60 + i)).collect()), ..Default::default() };
        edit(&mut c, |x| x.triggers = ts.to_vec());
        p.next_id = 10;
        let id = p.add_track(super::super::project::TrackKind::Instrument, "Keys");
        let t = p.track_mut(id).unwrap();
        t.clips = vec![c];
        t.trigger = mode;
        p
    }

    #[test]
    fn recorded_as_heard() {
        let ts = [Trigger { key: 36, from: 0.0, len: 2.0, hold: true, looped: true }, Trigger { key: 37, from: 4.0, len: 2.0, hold: false, looped: false }];
        let go = |mode: TriggerMode, played: Vec<Note>| {
            let p = track(&ts, mode);
            let t = p.tracks.iter().find(|t| !t.clips.is_empty()).unwrap();
            expand(t, played).iter().map(|n| (n.start, n.key)).collect::<Vec<_>>()
        };
        let on = TriggerMode { on: true, ..Default::default() };
        // held for three beats, going round; another key as it is
        assert_eq!(go(on, vec![Note { len: 3.0, ..note(0.0, 36) }, note(1.5, 90)]), [(0.0, 60), (1.0, 61), (1.5, 90), (2.0, 60)]);
        // once through, however short the press
        assert_eq!(go(on, vec![note(0.0, 37)]), [(0.0, 64), (1.0, 65)]);
        // one at a time, on the beat
        let m = TriggerMode { mono: true, sync: 1.0, ..on };
        assert_eq!(go(m, vec![Note { len: 3.0, ..note(0.0, 36) }, note(0.7, 37)]), [(0.0, 60), (1.0, 64), (2.0, 65)]);
        assert_eq!(go(TriggerMode::default(), vec![note(0.0, 37)]), [(0.0, 37)]);
    }

    #[test]
    fn a_lane_chooses_versions() {
        let mut p = track(&[], TriggerMode::default());
        let tid = p.tracks.iter().find(|t| !t.clips.is_empty()).unwrap().id;
        edit(p.clip_mut(5).unwrap(), |x| x.saves = vec![None, Some(Save { notes: (0..8).map(|i| note(i as f64, 80 + i)).collect(), cc: vec![], len: 8.0 })]);
        let pt = |beat: f64, v: u8| Point { beat, value: version_norm(v), curve: 0.0, ease: Default::default() };
        // (C isn't there: the pattern itself)
        p.automation.lanes.push(Lane { id: 9, target: Target::Version(tid), enabled: true, points: vec![pt(0.0, 0), pt(2.0, 2), pt(4.0, 3), pt(6.0, 2)], clips: vec![] });
        let v = p.versions();
        let c = p.clip(5).unwrap().1;
        let keys = |c: &Clip| c.played_notes().iter().map(|n| n.key).collect::<Vec<_>>();
        assert_eq!(keys(&versioned(c, v.get(&tid))), [60, 61, 82, 83, 64, 65, 86, 87]);
        let cut = Clip { start: 2.0, offset: 2.0, len: 3.0, ..c.clone() };
        assert_eq!(keys(&versioned(&cut, v.get(&tid))), [82, 83, 64]);
        assert_eq!(keys(&versioned(c, None)), keys(c));
        // what plays, and what is saved
        let s = p.snapshot();
        let t = s.tracks.iter().find(|t| t.id == tid).unwrap();
        assert!(matches!(&t.clips[0].data, super::super::project::ClipSnapData::Midi(n, _) if n[2].key == 82));
    }

    #[test]
    fn runs_wait_and_end() {
        let mut p = track(&[Trigger { key: 36, len: 2.0, ..Default::default() }, Trigger { key: 37, len: 2.0, hold: false, looped: true, ..Default::default() }], TriggerMode { on: true, mono: false, sync: 1.0 });
        let snap = |p: &Project| p.tracks.iter().find(|t| !t.clips.is_empty()).map(|t| t.trig_snap(&t.key_places(None, None)).unwrap()).unwrap();
        let s = snap(&p);
        let (mut r, mut out) = (Runs::default(), Vec::new());
        let (on, off) = (|k| MidiEvent::note_on(0, k, 100), |k| MidiEvent::note_off(0, k));
        assert!(!r.press(&s, &on(50), None, &mut out));
        assert!(r.press(&s, &on(36), Some(4.25), &mut out) && r.list[0].pos == -0.75);
        assert!(r.press(&s, &off(36), Some(4.5), &mut out) && r.list.is_empty());
        r.press(&s, &on(37), None, &mut out);
        r.press(&s, &off(37), None, &mut out);
        assert!(r.list.len() == 1 && r.list[0].pos == 0.0);
        r.press(&s, &on(37), None, &mut out);
        assert!(r.list.is_empty(), "pressed again");
        p.tracks.iter_mut().for_each(|t| t.trigger.on = false);
        assert!(p.tracks.iter().all(|t| t.trigger_clips().is_empty()));
    }
}
