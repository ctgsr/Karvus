//! Vibrato and scratch on audio clips: where in its sound a clip is at any moment. The clip
//! keeps its place and length; only the readhead moves. Worked out once into a table that the
//! engine and the video both read, so sound and picture can't drift apart.

use super::voicemod::{fold, Scratch, Vibrato};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// An audio clip's own vibrato and scratch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipMoves {
    pub vibrato: Vibrato,
    pub scratch: Scratch,
    /// The clip is the later part of a split one: seconds into the whole movement it starts.
    #[serde(skip_serializing_if = "zero")]
    pub from: f64,
    /// Seconds the whole movement takes (0: the clip's own length).
    #[serde(skip_serializing_if = "zero")]
    pub whole: f64,
}

fn zero(x: &f64) -> bool {
    *x == 0.0
}

/// Longest movement of a clip in seconds, and most table entries for one.
const MOST_SECS: f64 = 4.0 * 3600.0;
const MOST: usize = 600_000;
/// Table entries kept for all clips.
const KEPT: usize = 4_000_000;

impl ClipMoves {
    pub fn active(&self) -> bool {
        self.vibrato.active() || self.scratch.active()
    }

    fn start(&self) -> f64 {
        if self.from.is_finite() { self.from.clamp(0.0, MOST_SECS) } else { 0.0 }
    }

    /// Of a clip `secs` long, split `at` seconds in: the movements of its two parts.
    pub fn split(&self, secs: f64, at: f64) -> (ClipMoves, ClipMoves) {
        let whole = if self.whole > 0.0 { self.whole } else { secs };
        let left = ClipMoves { whole, ..self.clone() };
        (left.clone(), ClipMoves { from: self.start() + at, ..left })
    }

    /// The way through a sound `sound` seconds long, of a clip that starts `offset` seconds
    /// into it and lasts `secs`, at `spb` seconds per beat. None: it just plays.
    pub fn path(&self, offset: f64, secs: f64, sound: f64, spb: f64) -> Option<Path> {
        if !self.active() || !(secs > 0.0 && secs.is_finite() && offset.is_finite()) {
            return None;
        }
        let from = self.start();
        let whole = if self.whole > 0.0 && self.whole.is_finite() { self.whole.min(MOST_SECS) } else { secs };
        let unit = self.scratch.unit(whole, spb);
        let total = (from + secs).min(MOST_SECS);
        let lo = offset - from;
        let scratch = self.scratch.active();
        let back = scratch && self.scratch.rate(0.0, unit) < 0.0;
        Some(Path {
            head: head(&self.vibrato, &self.scratch, unit, spb, total),
            from,
            // a scratch that starts backwards starts from the far end (as in the sampler)
            start: if back { (lo + whole).min(sound) } else { lo },
            ends: if scratch { Some((lo.max(0.0), (lo + whole).min(sound))) } else { None },
            sound,
            edge: self.scratch.edge,
        })
    }
}

/// How far the readhead has moved, every `step` seconds.
#[derive(Debug, PartialEq)]
struct Head {
    step: f64,
    at: Vec<f64>,
}

struct Known {
    vibrato: Vibrato,
    scratch: Scratch,
    nums: [u64; 3],
    head: Arc<Head>,
}

/// The table for these settings, or the one worked out before (snapshots are made often).
fn head(vibrato: &Vibrato, scratch: &Scratch, unit: f64, spb: f64, total: f64) -> Arc<Head> {
    static KNOWN: parking_lot::Mutex<Vec<Known>> = parking_lot::Mutex::new(Vec::new());
    let nums = [unit.to_bits(), spb.to_bits(), total.to_bits()];
    let mut k = KNOWN.lock();
    if let Some(i) = k.iter().position(|x| x.nums == nums && x.vibrato == *vibrato && x.scratch == *scratch) {
        let x = k.remove(i);
        let h = x.head.clone();
        k.push(x);
        return h;
    }
    let n = ((total * 1000.0).ceil() as usize).clamp(1, MOST);
    let step = total / n as f64;
    let mut at = Vec::with_capacity(n + 2);
    let mut p = 0.0;
    for i in 0..n + 2 {
        at.push(p);
        let t = (i as f64 + 0.5) * step;
        let by = step * scratch.rate(t, unit) * vibrato.ratio(t, spb);
        p += if by.is_finite() { by } else { 0.0 };
    }
    let h = Arc::new(Head { step, at });
    k.push(Known { vibrato: vibrato.clone(), scratch: scratch.clone(), nums, head: h.clone() });
    let mut size: usize = k.iter().map(|x| x.head.at.len()).sum();
    while size > KEPT && k.len() > 1 {
        size -= k.remove(0).head.at.len();
    }
    h
}

/// Where in its sound a clip is.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    head: Arc<Head>,
    from: f64,
    start: f64,
    /// A scratch stays in the clip's own part of the sound: what lies outside is up to `edge`.
    ends: Option<(f64, f64)>,
    sound: f64,
    edge: super::voicemod::Edge,
}

impl Path {
    /// Seconds into the sound, `t` seconds into the clip, wherever that is.
    pub fn anywhere(&self, t: f64) -> f64 {
        let x = ((self.from + t) / self.head.step).max(0.0);
        let i = (x as usize).min(self.head.at.len() - 2);
        let (a, b) = (self.head.at[i], self.head.at[i + 1]);
        self.start + a + (b - a) * (x - i as f64).min(1.0)
    }
    /// The same, with the scratch's edge mode (None: silent there).
    pub fn at(&self, t: f64) -> Option<f64> {
        let p = self.anywhere(t);
        match self.ends {
            // (`fold` works in samples: parts of one or less are silent)
            Some((lo, hi)) => fold(p * 48_000.0, lo * 48_000.0, hi * 48_000.0, self.edge).map(|p| p / 48_000.0),
            None => (p >= 0.0 && p < self.sound).then_some(p),
        }
    }
    /// The same for a picture, which holds its last frame where the sound is silent.
    pub fn held(&self, t: f64) -> f64 {
        let (lo, hi) = self.ends.unwrap_or((0.0, self.sound));
        self.at(t).unwrap_or_else(|| self.anywhere(t).clamp(lo.min(hi), hi.max(lo)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::voicemod::{Edge, TimeMode};

    #[test]
    fn paths_follow_the_curves() {
        let off = ClipMoves::default();
        assert!(off.path(0.0, 1.0, 5.0, 0.5).is_none());
        // a vibrato comes back to where plain playing would be after whole cycles
        let mut m = ClipMoves::default();
        m.vibrato = Vibrato { on: true, depth_cents: 100.0, rate_hz: 5.0, ..Default::default() };
        let p = m.path(1.0, 2.0, 5.0, 0.5).unwrap();
        assert!((p.at(1.0).unwrap() - 2.0).abs() < 0.002, "{:?}", p.at(1.0));
        assert!((p.at(0.1).unwrap() - 1.1).abs() > 0.001, "ahead halfway through a cycle");
        // the end of the sound is silent
        assert_eq!(m.path(4.0, 2.0, 5.0, 0.5).unwrap().at(1.5), None);
        // backwards over the clip: from its end to its start
        let mut m = ClipMoves::default();
        m.scratch = Scratch { on: true, time: TimeMode::Note, points: vec![(0.0, -1.0), (1.0, -1.0)], edge: Edge::Silence };
        let p = m.path(1.0, 2.0, 5.0, 0.5).unwrap();
        assert!((p.at(0.5).unwrap() - 2.5).abs() < 1e-6 && (p.at(1.5).unwrap() - 1.5).abs() < 1e-6);
        // running off the part: silent, round again, or back
        m.scratch.points = vec![(0.0, 2.0)];
        let at = |m: &ClipMoves, t: f64| m.path(1.0, 2.0, 5.0, 0.5).unwrap().at(t);
        assert_eq!(at(&m, 1.5), None);
        assert!((m.path(1.0, 2.0, 5.0, 0.5).unwrap().held(1.5) - 3.0).abs() < 1e-6, "the picture holds");
        m.scratch.edge = Edge::Wrap;
        assert!((at(&m, 1.5).unwrap() - 2.0).abs() < 1e-6);
        m.scratch.edge = Edge::PingPong;
        assert!((at(&m, 1.25).unwrap() - 2.5).abs() < 1e-3);
    }

    #[test]
    fn halves_go_on_where_the_whole_was() {
        let mut m = ClipMoves::default();
        m.vibrato = Vibrato { on: true, depth_cents: 300.0, rate_hz: 3.0, ..Default::default() };
        m.scratch = Scratch { on: true, time: TimeMode::Note, points: vec![(0.0, 1.0), (0.5, -1.0), (1.0, 2.0)], edge: Edge::PingPong };
        let whole = m.path(0.5, 2.0, 5.0, 0.5).unwrap();
        let (a, b) = m.split(2.0, 0.8);
        let (a, b2) = (a.path(0.5, 0.8, 5.0, 0.5).unwrap(), b.path(1.3, 1.2, 5.0, 0.5).unwrap());
        for t in [0.0, 0.3, 0.7] {
            assert!((whole.at(t).unwrap() - a.at(t).unwrap()).abs() < 1e-3);
            assert!((whole.at(0.8 + t).unwrap() - b2.at(t).unwrap()).abs() < 1e-3);
        }
        // and a part of a part
        let (_, c) = b.split(1.2, 0.5);
        assert!((c.path(1.8, 0.7, 5.0, 0.5).unwrap().at(0.1).unwrap() - whole.at(1.4).unwrap()).abs() < 1e-3);
    }

    #[test]
    fn wild_values_are_safe() {
        for x in [f64::NAN, f64::INFINITY, -1.0, 1e300] {
            let mut m = ClipMoves { from: x, whole: x, ..Default::default() };
            m.vibrato = Vibrato { on: true, depth_cents: x, rate_hz: x, sync_beats: x, phase: x, delay_ms: x, ..Default::default() };
            m.scratch = Scratch { on: true, points: vec![(x, x), (0.5, x)], ..Default::default() };
            if let Some(p) = m.path(0.0, 1.0, 1.0, 0.5) {
                p.at(0.5);
                p.held(0.9);
            }
        }
    }
}
