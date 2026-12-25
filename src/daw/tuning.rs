//! Tunings other than twelve notes an octave, and the keys tuned notes play on.

use super::project::Note;
use crate::dsp::notes::{OctaveConvention, Scale, NOTE_NAMES};
use serde::{Deserialize, Serialize};

/// The tunings offered by name (any from `EDO_RANGE` works): equal steps in an octave.
pub const EDOS: [u8; 9] = [12, 17, 19, 22, 24, 31, 41, 53, 72];
pub const EDO_RANGE: std::ops::RangeInclusive<u8> = 5..=96;

/// The steps of a scale: bit n is step n of the octave (saved as a list of them). Empty: none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<u8>", into = "Vec<u8>")]
pub struct StepSet(pub u128);

impl From<Vec<u8>> for StepSet {
    fn from(v: Vec<u8>) -> Self {
        v.into_iter().filter(|s| *s < *EDO_RANGE.end()).collect()
    }
}
impl From<StepSet> for Vec<u8> {
    fn from(s: StepSet) -> Self {
        s.iter().map(|x| x as u8).collect()
    }
}
impl FromIterator<u8> for StepSet {
    fn from_iter<T: IntoIterator<Item = u8>>(it: T) -> Self {
        StepSet(it.into_iter().fold(0, |a, s| a | 1u128 << (s & 127)))
    }
}

impl StepSet {
    /// From the sizes of the steps, which must fill the octave.
    pub fn from_steps(steps: &[u8], edo: u8) -> Option<StepSet> {
        if steps.is_empty() || steps.contains(&0) || steps.iter().map(|s| *s as u32).sum::<u32>() != edo as u32 {
            return None;
        }
        Some((0..steps.len()).map(|i| steps[..i].iter().sum::<u8>()).collect())
    }
    /// The sizes of the steps.
    pub fn steps(self, edo: u8) -> Vec<u8> {
        let v: Vec<i32> = self.iter().chain([edo as i32]).collect();
        v.windows(2).map(|w| (w[1] - w[0]) as u8).collect()
    }
    pub fn iter(self) -> impl Iterator<Item = i32> {
        (0..128).filter(move |s| self.has(*s))
    }
    pub fn has(self, step: i32) -> bool {
        (0..128).contains(&step) && self.0 >> step & 1 == 1
    }
    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }
}

/// The pitch of a row of the piano roll (one row is one step; row 0 is key 0, so C is the
/// same in every tuning).
pub fn row_pitch(row: i32, edo: u8) -> f64 {
    row as f64 * 12.0 / edo as f64
}
pub fn pitch_row(pitch: f64, edo: u8) -> f64 {
    let r = pitch * edo as f64 / 12.0;
    // (pitches are kept to a fraction of a cent)
    if (r - r.round()).abs() < 1e-4 { r.round() } else { r }
}
pub fn max_row(edo: u8) -> i32 {
    127 * edo as i32 / 12
}

/// Where rows are shown: each on its own line, or only those of a scale (the others lie between
/// them).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fold {
    /// The scale's steps from `root`; empty: every row shows.
    pub steps: StepSet,
    pub root: u8,
    pub edo: u8,
}

impl Fold {
    /// The line of a row, counted from the bottom.
    pub fn line(&self, row: f64) -> f64 {
        if self.steps.is_empty() {
            return row;
        }
        let edo = self.edo.max(1) as f64;
        let rel = row - self.root as f64;
        let (oct, x) = ((rel / edo).floor(), rel.rem_euclid(edo));
        let (mut i, mut lo, mut hi, mut n) = (0, 0.0, edo, 0);
        for (k, s) in self.steps.iter().enumerate() {
            let s = s as f64;
            if s <= x + 1e-9 {
                (i, lo) = (k, s);
            } else if hi == edo {
                hi = s;
            }
            n += 1;
        }
        // (one octave up, so that the rows under the root are above zero)
        (oct + 1.0) * n as f64 + i as f64 + (x - lo) / (hi - lo).max(1e-9)
    }
    pub fn row(&self, line: f64) -> f64 {
        if self.steps.is_empty() {
            return line;
        }
        let edo = self.edo.max(1) as f64;
        let steps: Vec<f64> = self.steps.iter().map(|s| s as f64).chain([edo]).collect();
        let n = (steps.len() - 1) as f64;
        let (oct, x) = ((line / n).floor() - 1.0, line.rem_euclid(n));
        let i = (x.floor() as usize).min(steps.len() - 2);
        self.root as f64 + oct * edo + steps[i] + (steps[i + 1] - steps[i]) * (x - i as f64)
    }
    pub fn shows(&self, row: i32) -> bool {
        self.steps.is_empty() || self.steps.has((row - self.root as i32).rem_euclid(self.edo.max(1) as i32))
    }
    /// Lines in an octave.
    pub fn octave(&self) -> usize {
        if self.steps.is_empty() { self.edo as usize } else { self.steps.iter().count() }
    }
}

/// A row as a degree of the scale (1 = its root), with # above a degree the scale has.
pub fn degree_name(row: i32, ks: &super::project::KeyScale) -> String {
    let step = (row - ks.root as i32).rem_euclid(ks.edo as i32);
    let steps = if ks.active() { ks.steps() } else { scale_steps(Scale::Major, ks.edo) };
    let (i, s) = steps.iter().enumerate().take_while(|x| x.1 <= step).last().unwrap_or((0, 0));
    format!("{}{}", i + 1, "#".repeat((step - s) as usize))
}

/// The step of each of the twelve notes: by the tuning's own fifths where those make seven
/// notes in the usual order, else the nearest.
fn pitch_classes(edo: u8) -> [i32; 12] {
    let n = edo as i32;
    let fifth = (edo as f64 * 1.5f64.log2()).round() as i32;
    if fifth * 7 > n * 4 && fifth * 5 < n * 3 {
        [0, -5, 2, -3, 4, -1, 6, 1, -4, 3, -2, 5].map(|f| (f * fifth).rem_euclid(n))
    } else {
        std::array::from_fn(|pc| nearest_step(pc as i32, edo))
    }
}

pub(super) fn nearest_step(pc: i32, edo: u8) -> i32 {
    ((pc as f64 * edo as f64 / 12.0).round() as i32).rem_euclid(edo as i32)
}

/// The row of one of the twelve keys as written: a third stays the tuning's third.
pub fn key_row(key: i32, edo: u8) -> i32 {
    key.div_euclid(12) * edo as i32 + pitch_classes(edo)[key.rem_euclid(12) as usize]
}

pub fn scale_steps(scale: Scale, edo: u8) -> StepSet {
    match scale {
        Scale::Chromatic => (0..edo).collect(),
        Scale::WholeTone => scale.intervals().iter().map(|&i| nearest_step(i, edo) as u8).collect(),
        _ => {
            let pcs = pitch_classes(edo);
            scale.intervals().iter().map(|&i| if scale == Scale::Blues && i == 6 { nearest_step(6, edo) } else { pcs[i as usize] } as u8).collect()
        }
    }
}

/// Places of a scale of 12 in another tuning. Seven notes have a letter each, so a flat fifth
/// and a sharp fourth stay apart; where that puts notes out of order, the nearest steps.
pub(super) fn spelled(places: &[i32], edo: u8) -> StepSet {
    const LETTERS: [(i32, i32); 7] = [(0, 0), (2, 2), (4, 4), (5, -1), (7, 1), (9, 3), (11, 5)];
    let n = edo as i32;
    let fifth = (edo as f64 * 1.5f64.log2()).round() as i32;
    let nearest = || places.iter().map(|p| nearest_step(*p, edo) as u8).collect::<StepSet>();
    if edo == 12 || !(fifth * 7 > n * 4 && fifth * 5 < n * 3) {
        return nearest();
    }
    let v: Vec<i32> = if places.len() == 7 {
        places.iter().zip(LETTERS).map(|(p, (pc, f))| ((f + 7 * (p - pc)) * fifth).rem_euclid(n)).collect()
    } else {
        let pcs = pitch_classes(edo);
        places.iter().map(|p| pcs[p.rem_euclid(12) as usize]).collect()
    };
    if v.windows(2).all(|w| w[0] < w[1]) { v.iter().map(|x| *x as u8).collect() } else { nearest() }
}

/// The name of a step without its octave, and 1 when it belongs to the next one (C-).
fn step_name(step: i32, edo: u8) -> (String, i32) {
    const NAMES_31: [&str; 31] = [
        "C", "C+", "C#", "Db", "D-", "D", "D+", "D#", "Eb", "E-", "E", "E+", "F-", "F", "F+", "F#", "Gb", "G-", "G", "G+", "G#", "Ab", "A-", "A", "A+", "A#", "Bb", "B-", "B", "B+", "C-",
    ];
    let step = step.rem_euclid(edo as i32);
    match edo {
        12 => return (NOTE_NAMES[step as usize].into(), 0),
        31 => return (NAMES_31[step as usize].into(), (step == 30) as i32),
        _ => {}
    }
    // the nearest of the twelve names, and how many steps up (^) or down (v) from it
    let pcs = pitch_classes(edo);
    let natural = |pc: i32| [0, 2, 4, 5, 7, 9, 11].contains(&pc);
    let place = |pc: i32| if pc == 12 { edo as i32 } else if natural(pc) { pcs[pc as usize] } else { nearest_step(pc, edo) };
    let pc = (0..=12).min_by_key(|&pc| ((step - place(pc)).abs(), !natural(pc % 12), pc)).unwrap_or(0);
    let off = step - place(pc);
    (format!("{}{}", NOTE_NAMES[pc as usize % 12], if off > 0 { "^" } else { "v" }.repeat(off.unsigned_abs() as usize)), pc / 12)
}

pub fn root_name(step: u8, edo: u8) -> String {
    step_name(step as i32, edo).0
}

/// The name of a row, with its octave.
pub fn row_name(row: i32, edo: u8, conv: OctaveConvention) -> String {
    let (name, up) = step_name(row, edo);
    format!("{name}{}", conv.midi_octave(12 * (row.div_euclid(edo as i32) + up)))
}

/// How far from its own key a note may be played (it is bent back by as much).
const REACH: i32 = 6;

/// The notes placed on one key, by start, with the latest end up to each.
#[derive(Default)]
struct Row {
    notes: Vec<(f64, f64, usize)>,
    ends: Vec<f64>,
}

impl Row {
    fn push(&mut self, start: f64, end: f64, i: usize) {
        let last = self.ends.last().copied().unwrap_or(f64::MIN);
        self.notes.push((start, end, i));
        self.ends.push(last.max(end));
    }
    /// Does a note in here that `clash`es sound between `a` and `b`?
    fn taken(&self, a: f64, b: f64, clash: &dyn Fn(usize) -> bool) -> bool {
        let n = self.notes.partition_point(|x| x.0 < b - 1e-9);
        (0..n).rev().take_while(|&i| self.ends[i] > a + 1e-9).any(|i| self.notes[i].1 > a + 1e-9 && clash(self.notes[i].2))
    }
}

/// The keys near `own` that the same instruments of the track play, the nearest first.
fn near_keys(own: i32, up: i32, ranges: &[(u8, u8)]) -> impl Iterator<Item = i32> + Clone + '_ {
    let within = |r: &(u8, u8), k: i32| (r.0 as i32..=r.1 as i32).contains(&k);
    std::iter::once(own).chain((1..=REACH).flat_map(move |d| [own + d * up, own - d * up])).filter(move |k| (0..128).contains(k) && ranges.iter().all(|r| within(r, *k) == within(r, own)))
}

/// How a keyboard plays the song's tuning.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveTuning {
    pub scale: super::project::KeyScale,
    pub retune: std::sync::Arc<super::retune::Retune>,
}

/// The pitch a keyboard's key plays: the step nearest to it, or one step for each key up and
/// down from C5.
pub fn live_pitch(key: u8, t: &LiveTuning) -> f64 {
    let edo = t.scale.edo as i32;
    let row = if t.scale.step_keys { 5 * edo + key as i32 - 60 } else { nearest_row(key as i32, t.scale.edo) };
    row_pitch(row, t.scale.edo).clamp(0.0, 127.0)
}

fn nearest_row(key: i32, edo: u8) -> i32 {
    pitch_row(key as f64, edo).round() as i32
}

/// The key to play `pitch` on, beside the ones held (key, pitch), and how far to bend it.
pub fn free_key(pitch: f64, held: impl Fn(u8) -> Option<f64>, ranges: &[(u8, u8)]) -> (u8, f64) {
    let own = pitch.round().clamp(0.0, 127.0) as i32;
    let up = if pitch >= own as f64 { 1 } else { -1 };
    let k = near_keys(own, up, ranges).find(|k| held(*k as u8).is_none_or(|p| p == pitch)).unwrap_or(own);
    (k as u8, pitch - k as f64)
}

/// The key each note plays on. Instruments bend by key, so notes of nearly the same pitch
/// that sound together (or within `tail` beats of each other) need keys of their own; the
/// engine bends them back to their pitch. Notes without a bend keep their key. `ranges`: the
/// key ranges of the track's instruments; a note stays inside the ones its own key is in.
pub fn playing_keys(notes: &[Note], ranges: &[(u8, u8)], tail: f64) -> Vec<u8> {
    let mut keys: Vec<u8> = notes.iter().map(|n| n.key.min(127)).collect();
    let mut order: Vec<usize> = (0..notes.len()).filter(|&i| notes[i].is_bent()).collect();
    if order.is_empty() {
        return keys;
    }
    let by_time = |a: &usize, b: &usize| notes[*a].start.total_cmp(&notes[*b].start).then(notes[*a].pitch().total_cmp(&notes[*b].pitch()));
    order.sort_by(by_time);
    let mut plain: Vec<usize> = (0..notes.len()).filter(|&i| !notes[i].slide && !notes[i].is_bent()).collect();
    plain.sort_by(by_time);
    // plain notes and bent ones apart, so that both stay sorted
    let mut rows: Vec<[Row; 2]> = (0..128).map(|_| Default::default()).collect();
    for i in plain {
        let n = &notes[i];
        rows[n.key.min(127) as usize][0].push(n.start, n.start + n.len, i);
    }
    for i in order {
        let n = &notes[i];
        let own = n.key.min(127) as i32;
        let up = if n.tune >= 0.0 { 1 } else { -1 };
        let near = near_keys(own, up, ranges);
        let clash = |j: usize| {
            let m = &notes[j];
            m.bend.is_some() || n.bend.is_some() || m.tune != n.tune || m.key != n.key
        };
        let free = |k: &i32, tail: f64| !rows[*k as usize].iter().any(|r| r.taken(n.start - tail, n.start + n.len + tail, &clash));
        let k = near.clone().find(|k| free(k, tail)).or_else(|| near.clone().find(|k| free(k, 0.0))).unwrap_or(own);
        keys[i] = k as u8;
        rows[k as usize][1].push(n.start, n.start + n.len, i);
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(start: f64, len: f64, pitch: f64) -> Note {
        let mut n = Note { start, len, vel: 100, ..Default::default() };
        n.set_pitch(pitch);
        n
    }

    #[test]
    fn folded_rows() {
        for (root, edo, steps) in [(2, 12, scale_steps(Scale::Major, 12)), (0, 31, crate::daw::scales::NAMED[0].set(31)), (0, 12, StepSet(0))] {
            let f = Fold { steps, root, edo };
            for r in 0..=max_row(edo) {
                assert!((f.row(f.line(r as f64)) - r as f64).abs() < 1e-9, "{edo} {r}");
                assert!(!f.shows(r) || f.line(r as f64).fract() == 0.0);
            }
            assert!((f.line((edo * 3) as f64) - f.line((edo * 2) as f64) - f.octave() as f64).abs() < 1e-9);
        }
        let ks = crate::daw::project::KeyScale { scale: Scale::Major, root: 2, ..Default::default() };
        assert_eq!([62, 66, 63, 61].map(|r| degree_name(r, &ks)), ["1", "3", "1#", "7"]);
    }

    #[test]
    fn neighbours_get_their_own_keys() {
        let step = 12.0 / 31.0;
        let k = playing_keys(&[n(0.0, 1.0, 60.0), n(0.0, 1.0, 60.0 + step)], &[], 0.0);
        assert_eq!(k, [60, 61]);
        // inside its layer
        let k = playing_keys(&[n(0.0, 1.0, 60.0), n(0.0, 1.0, 60.0 + step)], &[(0, 60)], 0.0);
        assert_eq!(k, [60, 59]);
        // one after another: its own key, unless the last one may still ring
        let seq = [n(0.0, 1.0, 60.0), n(1.0, 1.0, 60.0 + step)];
        assert_eq!(playing_keys(&seq, &[], 0.0), [60, 60]);
        assert_eq!(playing_keys(&seq, &[], 2.0), [60, 61]);
        // plain notes stay where they are, however they overlap
        let plain = [n(0.0, 4.0, 60.0), n(1.0, 1.0, 60.0), n(0.0, 1.0, 72.0)];
        assert_eq!(playing_keys(&plain, &[], 2.0), [60, 60, 72]);
        // a cluster of the whole octave: all apart
        let all: Vec<Note> = (0..12).map(|i| n(0.0, 1.0, 60.0 + i as f64 * step)).collect();
        let mut k = playing_keys(&all, &[], 0.0);
        k.sort();
        k.dedup();
        assert_eq!(k.len(), 12);
    }

    #[test]
    fn keyboard_in_31() {
        let near = LiveTuning { scale: crate::daw::project::KeyScale { edo: 31, step_keys: false, ..Default::default() }, ..Default::default() };
        let each = LiveTuning { scale: crate::daw::project::KeyScale { edo: 31, step_keys: true, ..Default::default() }, ..Default::default() };
        assert_eq!(live_pitch(64, &near), row_pitch(165, 31));
        assert_eq!((live_pitch(60, &each), live_pitch(61, &each)), (60.0, row_pitch(156, 31)));
        assert!((0..128).all(|k| live_pitch(k, &LiveTuning::default()) == k as f64));
        // neighbours held together stay apart, and both sound at their pitch
        let held = |k: u8| (k == 60).then_some(60.0);
        let (k, by) = free_key(live_pitch(61, &each), held, &[]);
        assert_eq!(k, 61);
        assert!((k as f64 + by - live_pitch(61, &each)).abs() < 1e-9);
        assert_eq!(free_key(60.0, held, &[]), (60, 0.0));
    }

    #[test]
    fn scales_in_31() {
        let steps = |s| scale_steps(s, 31).steps(31);
        assert_eq!(steps(Scale::Major), [5, 5, 3, 5, 5, 5, 3]);
        assert_eq!(steps(Scale::Minor), [5, 3, 5, 5, 3, 5, 5]);
        assert_eq!(steps(Scale::HarmonicMinor), [5, 3, 5, 5, 3, 7, 3]);
    }

    #[test]
    fn scales_fit_every_edo() {
        for edo in EDO_RANGE {
            for s in Scale::ALL {
                let set = scale_steps(s, edo);
                assert!(set.has(0), "{s:?} in {edo}");
                assert_eq!(StepSet::from_steps(&set.steps(edo), edo), Some(set), "{s:?} in {edo}");
            }
        }
        for s in Scale::ALL {
            assert_eq!(scale_steps(s, 12).iter().collect::<Vec<_>>(), s.intervals());
        }
    }

    #[test]
    fn own_steps() {
        let s = [5, 5, 3, 5, 5, 5, 3];
        assert!(StepSet::from_steps(&s, 31).is_some() && StepSet::from_steps(&s, 30).is_none());
        assert!(StepSet::from_steps(&[], 31).is_none() && StepSet::from_steps(&[0, 31], 31).is_none());
        assert!(StepSet::from_steps(&[255; 200], 31).is_none());
    }

    #[test]
    fn rows_and_names() {
        let fl = OctaveConvention::FlStudio;
        for edo in EDO_RANGE {
            assert_eq!(row_pitch(5 * edo as i32, edo), 60.0);
            assert_eq!(row_name(5 * edo as i32, edo, fl), "C5");
            assert!(row_pitch(max_row(edo), edo) <= 127.0 && row_pitch(max_row(edo) + 1, edo) > 127.0);
            let mut names: Vec<String> = (0..edo as i32).map(|r| row_name(5 * edo as i32 + r, edo, fl)).collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), edo as usize, "{edo}: {names:?}");
        }
        assert_eq!((row_name(5 * 31 + 30, 31, fl), row_name(5 * 31 + 10, 31, fl)), ("C-6".into(), "E5".into()));
        assert_eq!((0..128).map(|k| row_name(k, 12, fl)).collect::<Vec<_>>(), (0..128).map(|k| fl.midi_to_name(k)).collect::<Vec<_>>());
        assert_eq!((key_row(64, 31), key_row(64, 12), key_row(67, 31)), (165, 64, 173));
    }

    /// Placing the keys of a very long part stays quick.
    #[test]
    fn many_notes() {
        let all: Vec<Note> = (0..40_000).map(|i| n(i as f64 * 0.25, 0.5, 48.0 + (i * 7 % 60) as f64 * 12.0 / 31.0)).collect();
        let t = std::time::Instant::now();
        assert_eq!(playing_keys(&all, &[], 2.0).len(), all.len());
        assert!(t.elapsed().as_secs_f64() < 1.0, "{:?}", t.elapsed());
    }
}
