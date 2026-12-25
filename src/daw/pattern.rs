//! What a pattern holds beside its notes: controller lanes and save points; and the
//! articulations of a track (key switches).

use super::bend::{self, Point};
use super::project::{Clip, ClipData, Note};
use super::DawState;
use crate::plugins::MidiEvent;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Lanes that are not a controller: the pressure of all notes, and the pitch wheel.
pub const PRESSURE: u8 = 128;
pub const WHEEL: u8 = 129;
const MAX_LANES: usize = 32;
/// Save points a pattern has: A to H.
pub const SAVES: usize = 8;

/// The controllers offered by name.
pub const NAMED: [(u8, &str); 10] = [
    (1, "Mod wheel"), (2, "Breath"), (7, "Volume"), (10, "Pan (all notes)"), (11, "Expression"), (64, "Sustain pedal"), (71, "Resonance"), (74, "Brightness"),
    (PRESSURE, "Pressure (all notes)"), (WHEEL, "Pitch wheel"),
];

pub fn cc_name(cc: u8) -> String {
    match NAMED.iter().find(|n| n.0 == cc) {
        Some((c, n)) if *c < 128 => format!("CC {c} {n}"),
        Some((_, n)) => n.to_string(),
        None => format!("CC {cc}"),
    }
}

/// A controller's curve over the pattern: beats from its start, 0..1 (the wheel: 0.5 is rest).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CcLane {
    pub cc: u8,
    pub points: Vec<Point>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Save {
    pub notes: Vec<Note>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<CcLane>,
    pub len: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Extras {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<CcLane>,
    /// Save points, A first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub saves: Vec<Option<Save>>,
    /// Stretches that keys play (`Track::trigger`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<super::trigger::Trigger>,
    /// The formula the notes were made with, to go on from.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub formula: String,
}

fn clean_lanes(cc: &mut Vec<CcLane>) {
    cc.retain(|l| l.cc <= WHEEL);
    cc.truncate(MAX_LANES);
    for l in cc.iter_mut() {
        bend::clean_points(&mut l.points, 0.0, 1.0);
    }
    cc.retain(|l| !l.points.is_empty());
}

impl Extras {
    /// Within limits; `None` when there is nothing.
    pub fn clean(mut self) -> Option<Arc<Extras>> {
        clean_lanes(&mut self.cc);
        self.triggers.retain(|t| t.ok());
        self.triggers.truncate(super::trigger::MAX);
        self.saves.truncate(SAVES);
        for s in self.saves.iter_mut().flatten() {
            clean_lanes(&mut s.cc);
            s.notes.retain(|n| n.start.is_finite() && n.len.is_finite() && n.len > 0.0 && n.key < 128);
            s.len = if s.len.is_finite() { s.len.clamp(1.0 / 64.0, 1e6) } else { 4.0 };
        }
        while self.saves.last().is_some_and(|s| s.is_none()) {
            self.saves.pop();
        }
        (self != Extras::default()).then(|| Arc::new(self))
    }
    pub fn lane(&self, cc: u8) -> &[Point] {
        self.cc.iter().find(|l| l.cc == cc).map_or(&[], |l| &l.points)
    }
}

/// A way of playing that an instrument switches to by a key (or a controller).
#[derive(Clone, Debug, PartialEq, Hash, Serialize, Deserialize)]
pub struct Articulation {
    pub name: String,
    /// The key that is pressed for it.
    pub key: u8,
    /// Instead of the key: this controller is set to this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<(u8, u8)>,
}

/// More articulations than this on one track are dropped.
pub const MAX_ARTS: usize = 64;

/// The MIDI of a lane at a value, and the number to compare it by.
fn message(offset: u32, cc: u8, v: f32) -> (u16, MidiEvent) {
    let v7 = (v.clamp(0.0, 1.0) * 127.0).round() as u8;
    match cc {
        WHEEL => {
            let e = MidiEvent::pitch_bend(offset, v as f64 * 2.0 - 1.0);
            (((e.d2 as u16) << 7) | e.d1 as u16, e)
        }
        PRESSURE => (v7 as u16, MidiEvent { offset, status: 0xD0, d1: v7, d2: 0, tuning: 0 }),
        _ => (v7 as u16, MidiEvent { offset, status: 0xB0, d1: cc & 127, d2: v7, tuning: 0 }),
    }
}

/// What a track's instruments were told by its lanes last: (controller, value).
#[derive(Default)]
pub struct Told(Vec<(u8, u16)>);

impl Told {
    /// The lanes' values over a block (`beat(i)`: the pattern beat at its sample `i`), as far
    /// as they are new.
    pub fn play(&mut self, out: &mut Vec<MidiEvent>, lanes: &[CcLane], beat: impl Fn(usize) -> f64, from: usize, to: usize) {
        for l in lanes {
            for i in (from..to).step_by(64) {
                let Some(v) = bend::value(&l.points, beat(i)) else { break };
                let (n, e) = message(i as u32, l.cc, v);
                match self.0.iter_mut().find(|t| t.0 == l.cc) {
                    Some(t) if t.1 == n => {}
                    Some(t) => {
                        t.1 = n;
                        out.push(e);
                    }
                    None => {
                        self.0.push((l.cc, n));
                        out.push(e);
                    }
                }
            }
        }
    }
    /// No clip plays: the wheel springs back and the pedal goes up.
    pub fn rest(&mut self, out: &mut Vec<MidiEvent>) {
        for t in self.0.iter_mut().filter(|t| matches!(t.0, WHEEL | PRESSURE | 64)) {
            let (n, e) = message(0, t.0, if t.0 == WHEEL { 0.5 } else { 0.0 });
            if t.1 != n {
                t.1 = n;
                out.push(e);
            }
        }
    }
}

/// Changes what a clip has beside its notes.
pub fn edit(c: &mut Clip, f: impl FnOnce(&mut Extras)) {
    let mut x = c.extra.as_deref().cloned().unwrap_or_default();
    f(&mut x);
    c.extra = x.clean();
}

/// Changes the notes of all save points.
pub fn edit_saves(c: &mut Clip, f: impl Fn(Vec<Note>) -> Vec<Note>) {
    if c.extra.as_ref().is_some_and(|x| x.saves.iter().any(|s| s.is_some())) {
        edit(c, |x| x.saves.iter_mut().flatten().for_each(|s| s.notes = f(std::mem::take(&mut s.notes))));
    }
}

pub fn set_lane(c: &mut Clip, cc: u8, points: Vec<Point>) {
    edit(c, |x| {
        x.cc.retain(|l| l.cc != cc);
        x.cc.push(CcLane { cc, points });
        x.cc.sort_by_key(|l| l.cc);
    });
}

impl DawState {
    /// Keeps the clip's notes and lanes as save point `i`.
    pub fn save_point(&mut self, clip: u64, i: usize) -> bool {
        let Some(c) = self.project.clip_mut(clip).filter(|_| i < SAVES) else { return false };
        let ClipData::Midi(notes) = &c.data else { return false };
        let notes: Vec<Note> = notes.iter().map(|n| Note { selected: false, ..n.clone() }).collect();
        let len = c.len;
        edit(c, |x| {
            let cc = x.cc.clone();
            x.saves.resize(x.saves.len().max(i + 1), None);
            x.saves[i] = Some(Save { notes, cc, len });
        });
        true
    }
    /// The clip goes back to save point `i`.
    pub fn load_point(&mut self, clip: u64, i: usize) -> bool {
        let Some(c) = self.project.clip_mut(clip) else { return false };
        let Some(s) = c.extra.as_ref().and_then(|x| x.saves.get(i).cloned().flatten()) else { return false };
        if !c.is_midi() {
            return false;
        }
        c.data = ClipData::Midi(s.notes);
        edit(c, |x| x.cc = s.cc);
        self.snap_dirty = true;
        true
    }
    pub fn clear_point(&mut self, clip: u64, i: usize) {
        if let Some(c) = self.project.clip_mut(clip) {
            edit(c, |x| {
                if let Some(s) = x.saves.get_mut(i) {
                    *s = None;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(t: f64, v: f32) -> Point {
        Point { t, semis: v, curve: 0.0 }
    }

    #[test]
    fn lanes_say_what_is_new() {
        let lanes = [CcLane { cc: 1, points: vec![p(0.0, 0.0), p(1.0, 1.0)] }, CcLane { cc: WHEEL, points: vec![p(0.0, 1.0)] }];
        let (mut t, mut out) = (Told::default(), Vec::new());
        t.play(&mut out, &lanes, |i| i as f64 / 512.0, 0, 512);
        assert_eq!(out.iter().filter(|e| e.status == 0xB0).map(|e| (e.offset, e.d1, e.d2)).collect::<Vec<_>>()[..3], [(0, 1, 0), (64, 1, 16), (128, 1, 32)]);
        assert_eq!(out.iter().filter(|e| e.status == 0xE0).count(), 1, "once");
        out.clear();
        t.rest(&mut out);
        assert_eq!(out, [MidiEvent::pitch_bend(0, 0.0)]);
        t.rest(&mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn bad_extras_are_cleaned() {
        let x: Extras = serde_json::from_str(r#"{"cc":[{"cc":200,"points":[{"t":0,"v":1}]},{"cc":7,"points":[{"t":1,"v":9},{"t":0,"v":0.5}]},{"cc":8,"points":[]}],"saves":[null,{"notes":[{"start":0,"len":-1,"key":60,"vel":1}],"len":1e99},null]}"#).unwrap();
        let x = x.clean().unwrap();
        assert_eq!(x.cc, [CcLane { cc: 7, points: vec![p(0.0, 0.5), p(1.0, 1.0)] }]);
        assert!(x.saves.len() == 2 && x.saves[1].as_ref().unwrap().notes.is_empty());
        assert!(Extras::default().clean().is_none());
    }
}
