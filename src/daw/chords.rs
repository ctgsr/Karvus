//! Chords: the kinds there are, naming what sounds, guessing a key, suggesting what comes next,
//! and stamping chords (or saved patterns) into a clip.

use super::noteshape::MAX_NOTES;
use super::project::{KeyScale, Note};
use super::tuning::{key_row, max_row, pitch_row, row_pitch};
use crate::dsp::notes::Scale;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Family, sign after the root's name, semitones over the root.
pub type Kind = (&'static str, &'static str, &'static [i32]);
/// (append only: `Stamp` keeps an index)
pub const KINDS: &[Kind] = &[
    ("Triads", "", &[0, 4, 7]),
    ("Triads", "m", &[0, 3, 7]),
    ("Triads", "dim", &[0, 3, 6]),
    ("Triads", "aug", &[0, 4, 8]),
    ("Triads", "sus2", &[0, 2, 7]),
    ("Triads", "sus4", &[0, 5, 7]),
    ("Triads", "5", &[0, 7]),
    ("Sixths", "6", &[0, 4, 7, 9]),
    ("Sixths", "m6", &[0, 3, 7, 9]),
    ("Sixths", "6/9", &[0, 4, 7, 9, 14]),
    ("Sevenths", "7", &[0, 4, 7, 10]),
    ("Sevenths", "maj7", &[0, 4, 7, 11]),
    ("Sevenths", "m7", &[0, 3, 7, 10]),
    ("Sevenths", "mMaj7", &[0, 3, 7, 11]),
    ("Sevenths", "m7b5", &[0, 3, 6, 10]),
    ("Sevenths", "dim7", &[0, 3, 6, 9]),
    ("Sevenths", "7sus4", &[0, 5, 7, 10]),
    ("Sevenths", "7#5", &[0, 4, 8, 10]),
    ("Ninths and more", "add9", &[0, 4, 7, 14]),
    ("Ninths and more", "m(add9)", &[0, 3, 7, 14]),
    ("Ninths and more", "9", &[0, 4, 7, 10, 14]),
    ("Ninths and more", "maj9", &[0, 4, 7, 11, 14]),
    ("Ninths and more", "m9", &[0, 3, 7, 10, 14]),
    ("Ninths and more", "7b9", &[0, 4, 7, 10, 13]),
    ("Ninths and more", "7#9", &[0, 4, 7, 10, 15]),
    ("Ninths and more", "11", &[0, 7, 10, 14, 17]),
    ("Ninths and more", "m11", &[0, 3, 7, 10, 14, 17]),
    ("Ninths and more", "maj7#11", &[0, 4, 7, 11, 18]),
    ("Ninths and more", "13", &[0, 4, 10, 14, 21]),
    ("Ninths and more", "m13", &[0, 3, 10, 14, 21]),
];
pub const FAMILIES: [&str; 4] = ["Triads", "Sixths", "Sevenths", "Ninths and more"];

const NAMES: [&str; 12] = ["C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"];
pub fn pc_name(pc: i32) -> &'static str {
    NAMES[pc.rem_euclid(12) as usize]
}

fn classes(iv: &[i32]) -> u16 {
    iv.iter().fold(0, |m, i| m | 1 << i.rem_euclid(12))
}

/// The root (0 = C), the kind, and the lowest pitch class of what sounds.
pub fn find(pitches: &[f64]) -> Option<(i32, usize, i32)> {
    let low = pitches.iter().copied().fold(f64::MAX, f64::min);
    let keys: Vec<i32> = pitches.iter().map(|p| p.round() as i32).collect();
    let bass = (low.round() as i32).rem_euclid(12);
    let have = classes(&keys);
    if have.count_ones() < 2 {
        return None;
    }
    let mut best: Option<(i32, (i32, usize, i32))> = None;
    // the bass first: of two names for the same notes, the one with its root below
    for r in (0..12).map(|i| (bass + i) % 12).filter(|r| have >> r & 1 == 1) {
        let rel = (0..12).filter(|i| have >> ((r + i) % 12) & 1 == 1).fold(0u16, |m, i| m | 1 << i);
        for (k, (_, _, iv)) in KINDS.iter().enumerate() {
            let want = classes(iv);
            // the fifth may be missing where the rest says enough
            let cost = if rel == want { 0 } else if iv.len() > 3 && rel | 1 << 7 == want { 2 } else { continue };
            let cost = cost + if r == bass { 0 } else { 1 };
            if best.as_ref().is_none_or(|b| cost < b.0) {
                best = Some((cost, (r, k, bass)));
            }
        }
    }
    best.map(|b| b.1)
}

/// The name of what sounds, like `Am7` or `C/E`.
pub fn name(pitches: &[f64]) -> Option<String> {
    let (root, kind, bass) = find(pitches)?;
    let slash = if bass == root { String::new() } else { format!("/{}", pc_name(bass)) };
    Some(format!("{}{}{slash}", pc_name(root), KINDS[kind].1))
}

/// The chords of a line of notes: from, to, name. Only what sounds between `a` and `b`.
pub fn track(notes: &[Note], a: f64, b: f64) -> Vec<(f64, f64, String)> {
    let mut on: Vec<&Note> = notes.iter().filter(|n| !n.slide && !n.mute && n.start < b && n.start + n.len > a).collect();
    on.sort_by(|x, y| x.start.total_cmp(&y.start));
    let mut cuts: Vec<f64> = on.iter().flat_map(|n| [n.start, n.start + n.len]).collect();
    cuts.sort_by(f64::total_cmp);
    cuts.dedup_by(|x, y| *x - *y < 0.03);
    let mut out: Vec<(f64, f64, String)> = Vec::new();
    let (mut next, mut live): (usize, Vec<&Note>) = (0, Vec::new());
    for w in cuts.windows(2) {
        let mid = (w[0] + w[1]) * 0.5;
        while next < on.len() && on[next].start <= mid {
            live.push(on[next]);
            next += 1;
        }
        live.retain(|n| n.start + n.len > mid);
        // (more than this is no chord, but a cluster)
        if live.len() < 2 || live.len() > 24 {
            continue;
        }
        let p: Vec<f64> = live.iter().map(|n| n.pitch()).collect();
        let Some(s) = name(&p) else { continue };
        match out.last_mut() {
            Some(l) if l.2 == s && w[0] - l.1 < 0.03 => l.1 = w[1],
            _ => out.push((w[0], w[1], s)),
        }
    }
    out
}

/// How much each step belongs to a major and a minor key (Krumhansl and Kessler's listeners).
const MAJOR: [f64; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const MINOR: [f64; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];

/// The keys that fit the notes best, the best first: root (0 = C), scale, how well (-1..1).
pub fn guess_key(notes: &[Note]) -> Vec<(i32, Scale, f64)> {
    let mut w = [0.0f64; 12];
    for n in notes.iter().filter(|n| !n.slide && !n.mute) {
        w[(n.pitch().round() as i32).rem_euclid(12) as usize] += n.len.clamp(0.05, 8.0);
    }
    if w.iter().all(|x| *x == 0.0) {
        return Vec::new();
    }
    let fit = |t: &[f64; 12], r: usize| {
        let (ma, mb) = (w.iter().sum::<f64>() / 12.0, t.iter().sum::<f64>() / 12.0);
        let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
        for i in 0..12 {
            let (a, b) = (w[(i + r) % 12] - ma, t[i] - mb);
            ab += a * b;
            aa += a * a;
            bb += b * b;
        }
        ab / (aa * bb).sqrt().max(1e-12)
    };
    let mut out: Vec<(i32, Scale, f64)> = (0..12).flat_map(|r| [(r as i32, Scale::Major, fit(&MAJOR, r)), (r as i32, Scale::Minor, fit(&MINOR, r))]).collect();
    out.sort_by(|a, b| b.2.total_cmp(&a.2));
    out
}

pub struct Suggestion {
    pub root: i32,
    pub kind: usize,
    pub name: String,
    /// Why it may come next.
    pub why: &'static str,
}

/// Chords that may follow `last` (root, kind) in the key, the likeliest first.
pub fn suggest(last: Option<(i32, usize)>, ks: &KeyScale, sevenths: bool) -> Vec<Suggestion> {
    let key = row_pitch(ks.root as i32, ks.edo).round() as i32 % 12;
    let steps: Vec<i32> = if ks.active() { ks.steps().iter().map(|s| (row_pitch(s, ks.edo).round() as i32) % 12).collect() } else { Scale::Major.intervals().to_vec() };
    let inside = |root: i32, iv: &[i32]| iv.iter().all(|i| steps.contains(&(root + i - key).rem_euclid(12)));
    let kinds: &[usize] = if sevenths { &[11, 10, 12, 14, 15, 13, 0, 1, 2] } else { &[0, 1, 2, 3, 4, 5] };
    let mut out: Vec<(f64, Suggestion)> = Vec::new();
    let mut add = |score: f64, root: i32, kind: usize, why: &'static str| {
        let root = root.rem_euclid(12);
        if Some((root, kind)) != last && !out.iter().any(|(_, s)| (s.root, s.kind) == (root, kind)) {
            out.push((score, Suggestion { root, kind, name: format!("{}{}", pc_name(root), KINDS[kind].1), why }));
        }
    };
    let from = last.map(|l| l.0);
    for s in &steps {
        let root = key + s;
        let Some(&k) = kinds.iter().find(|k| inside(root, KINDS[**k].2)) else { continue };
        let home = if *s == 0 { 0.5 } else { 0.0 };
        let (score, why) = match from.map(|f| (root - f).rem_euclid(12)) {
            None => (1.0, "in the key"),
            Some(5) => (3.0, "down a fifth"),
            Some(7) => (2.2, "up a fifth"),
            Some(1 | 2) => (2.4, "a step up"),
            Some(10 | 11) => (1.8, "a step down"),
            Some(8 | 9) => (2.0, "shares two notes"),
            Some(3 | 4) => (1.5, "shares two notes"),
            _ => (1.0, "in the key"),
        };
        add(score + home, root, k, why);
    }
    // from outside: the dominant of a chord of the key, and the other mode's fourth
    for s in steps.iter().filter(|s| **s != 0) {
        let to = key + s;
        if KINDS[0..2].iter().any(|k| inside(to, k.2)) && !inside(to + 7, KINDS[10].2) {
            let near = from.is_some_and(|f| (to + 7 - f).rem_euclid(12) == 0);
            add(if near { 1.4 } else { 0.6 }, to + 7, 10, "leads to a chord of the key");
        }
    }
    if inside(key, KINDS[0].2) {
        add(0.9, key + 5, 1, "borrowed from minor");
        add(0.8, key + 10, 0, "borrowed from minor");
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().map(|s| s.1).collect()
}

/// A chord or phrase of the user's: beats and rows over the note it is put on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub name: String,
    pub tags: String,
    /// start, length, semitones over the lowest first note, velocity
    pub notes: Vec<(f64, f64, f64, u8)>,
}

const MAX_SAVED: usize = 1000;

fn saved_path() -> PathBuf {
    super::file::data_dir().join("chords.json")
}

/// The saved ones; None when the file is there but can't be read (it must not be written over).
pub fn load_saved() -> Option<Vec<Saved>> {
    match std::fs::read(saved_path()) {
        Ok(b) => {
            let mut v: Vec<Saved> = serde_json::from_slice(&b).ok()?;
            v.truncate(MAX_SAVED);
            for s in &mut v {
                s.notes.truncate(MAX_NOTES);
                s.notes.retain(|n| n.0.is_finite() && n.1.is_finite() && n.2.is_finite() && n.0 >= 0.0 && n.1 > 0.0 && n.2.abs() < 128.0);
            }
            Some(v)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

pub fn save_saved(v: &[Saved]) -> Result<(), String> {
    let path = saved_path();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// `notes` as something to stamp.
pub fn keep(name: &str, tags: &str, notes: &[&Note]) -> Option<Saved> {
    let from = notes.iter().map(|n| n.start).fold(f64::MAX, f64::min);
    let low = notes.iter().filter(|n| n.start < from + 0.02).map(|n| n.pitch()).reduce(f64::min)?;
    Some(Saved { name: name.trim().into(), tags: tags.trim().into(), notes: notes.iter().map(|n| (n.start - from, n.len, n.pitch() - low, n.vel)).collect() })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Arp {
    #[default]
    Off,
    Up,
    Down,
    UpDown,
}

impl Arp {
    pub const ALL: [Arp; 4] = [Arp::Off, Arp::Up, Arp::Down, Arp::UpDown];
    pub fn name(self) -> &'static str {
        match self {
            Arp::Off => "Together",
            Arp::Up => "Arp up",
            Arp::Down => "Arp down",
            Arp::UpDown => "Arp up and down",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// Stacked thirds of the scale: how many notes.
    InKey(usize),
    /// Index into `KINDS`.
    Kind(usize),
    Own(Saved),
}

/// What a click puts into the roll.
#[derive(Clone, Debug, PartialEq)]
pub struct Stamp {
    pub pick: Pick,
    pub inversion: i32,
    /// The root an octave below as well.
    pub bass: bool,
    pub open: bool,
    pub arp: Arp,
    /// Beats of an arp's note, or between the notes of a strum.
    pub rate: f64,
    pub strum: f64,
}

impl Default for Stamp {
    fn default() -> Self {
        Self { pick: Pick::InKey(3), inversion: 0, bass: false, open: false, arp: Arp::Off, rate: 0.25, strum: 0.0 }
    }
}

impl Stamp {
    /// The rows over (and with) `root`.
    fn rows(&self, root: i32, ks: &KeyScale) -> Vec<i32> {
        let edo = ks.edo as i32;
        let mut v: Vec<i32> = match &self.pick {
            Pick::InKey(n) => {
                let mut k = if ks.active() { *ks } else { KeyScale { scale: Scale::Major, ..*ks } };
                k.own = if ks.active() { ks.own } else { Default::default() };
                let mut r = k.nearest(root);
                (0..(*n).clamp(1, 7))
                    .map(|_| {
                        let here = r;
                        r = k.step(k.step(r, 1), 1);
                        here
                    })
                    .collect()
            }
            Pick::Kind(k) => KINDS.get(*k).map_or(&KINDS[0], |k| k).2.iter().map(|i| root + key_row(*i, ks.edo)).collect(),
            Pick::Own(_) => Vec::new(),
        };
        for k in 0..self.inversion.unsigned_abs() as usize {
            let n = v.len();
            if self.inversion > 0 {
                v[k % n] += edo;
            } else {
                v[n - 1 - k % n] -= edo;
            }
        }
        v.sort();
        if self.open {
            v.iter_mut().skip(1).step_by(2).for_each(|r| *r += edo);
            v.sort();
        }
        if self.bass {
            v.insert(0, root - edo);
        }
        v.retain(|r| (0..=max_row(ks.edo)).contains(r));
        v.dedup();
        v
    }

    /// The notes at `start`, on the row `root`, `like` their length and the rest.
    pub fn notes(&self, root: i32, start: f64, like: &Note, ks: &KeyScale) -> Vec<Note> {
        let put = |start: f64, len: f64, row: i32| {
            let mut n = Note { start, len, ..like.clone() };
            n.set_pitch(row_pitch(row, ks.edo));
            n
        };
        if let Pick::Own(s) = &self.pick {
            return s
                .notes
                .iter()
                .filter_map(|&(t, len, semis, vel)| {
                    let row = pitch_row(row_pitch(root, ks.edo) + semis, ks.edo).round() as i32;
                    (0..=max_row(ks.edo)).contains(&row).then(|| Note { vel: vel.clamp(1, 127), ..put(start + t, len, row) })
                })
                .collect();
        }
        let rows = self.rows(root, ks);
        if self.arp == Arp::Off || rows.is_empty() {
            let strum = self.strum.min(like.len * 0.5 / rows.len().max(1) as f64);
            return rows.iter().enumerate().map(|(i, r)| put(start + strum * i as f64, like.len - strum * i as f64, *r)).collect();
        }
        let order: Vec<i32> = match self.arp {
            Arp::Down => rows.iter().rev().copied().collect(),
            Arp::UpDown => rows.iter().chain(rows.iter().rev().skip(1).take(rows.len().saturating_sub(2))).copied().collect(),
            _ => rows,
        };
        let rate = self.rate.max(1.0 / 32.0);
        let count = ((like.len / rate - 1e-6).ceil().max(1.0) as usize).min(4096);
        (0..count).map(|i| put(start + rate * i as f64, rate.min(like.len - rate * i as f64), order[i % order.len()])).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(start: f64, len: f64, key: u8) -> Note {
        Note { start, len, key, vel: 100, ..Default::default() }
    }

    #[test]
    fn chords_are_named() {
        let of = |k: &[i32]| name(&k.iter().map(|k| *k as f64).collect::<Vec<_>>()).unwrap_or_default();
        assert_eq!(of(&[60, 64, 67]), "C");
        assert_eq!(of(&[52, 60, 67]), "C/E");
        assert_eq!(of(&[57, 60, 64, 67]), "Am7");
        assert_eq!(of(&[60, 64, 67, 69]), "C6");
        assert_eq!(of(&[60, 64, 70]), "C7", "without its fifth");
        assert_eq!((of(&[60]), of(&[60, 61, 62])), (String::new(), String::new()));
        // every kind is called what it is, on every root
        for (i, k) in KINDS.iter().enumerate() {
            for r in 0..12 {
                let p: Vec<f64> = k.2.iter().map(|x| (48 + r + x) as f64).collect();
                let (root, kind, _) = find(&p).unwrap();
                assert!(root == r && classes(KINDS[kind].2) == classes(KINDS[i].2), "{} on {r}: {}", k.1, KINDS[kind].1);
            }
            assert!(FAMILIES.contains(&k.0));
        }
        let v = [n(0.0, 2.0, 60), n(0.0, 1.0, 64), n(0.0, 2.0, 67), n(1.0, 1.0, 64), n(2.0, 1.0, 65), n(2.0, 1.0, 69), n(2.0, 1.0, 72)];
        let t: Vec<_> = track(&v, 0.0, 10.0).into_iter().map(|c| (c.0, c.1, c.2)).collect();
        assert_eq!(t, [(0.0, 2.0, "C".into()), (2.0, 3.0, "F".into())]);
    }

    #[test]
    fn keys_are_guessed() {
        let scale = |r: i32, s: Scale| -> Vec<Note> { [0, 2, 4, 0].iter().chain(&[0, 1, 2, 3, 4, 5, 6, 0]).enumerate().map(|(i, d)| n(i as f64, 1.0, (60 + r + s.intervals()[*d]) as u8)).collect() };
        for r in 0..12 {
            assert_eq!((guess_key(&scale(r, Scale::Major))[0].0, guess_key(&scale(r, Scale::Major))[0].1), (r, Scale::Major));
            assert_eq!((guess_key(&scale(r, Scale::Minor))[0].0, guess_key(&scale(r, Scale::Minor))[0].1), (r, Scale::Minor));
        }
        assert!(guess_key(&[]).is_empty());
    }

    #[test]
    fn what_comes_next() {
        let ks = KeyScale { scale: Scale::Major, root: 0, ..Default::default() };
        let names = |l, s| suggest(l, &ks, s).into_iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(names(Some((7, 0)), false)[0], "C", "home after the dominant");
        let all = names(None, false);
        for c in ["C", "Dm", "Em", "F", "G", "Am", "Bdim"] {
            assert_eq!(all.iter().filter(|x| *x == c).count(), 1, "{c} in {all:?}");
        }
        assert!(all.contains(&"Fm".to_string()) && all.contains(&"E7".to_string()));
        assert_eq!(names(Some((2, 12)), true)[0], "G7");
    }

    #[test]
    fn stamps() {
        let ks = KeyScale { scale: Scale::Major, root: 0, ..Default::default() };
        let like = n(0.0, 1.0, 0);
        let keys = |s: &Stamp, root| s.notes(root, 4.0, &like, &ks).iter().map(|n| n.key as i32).collect::<Vec<_>>();
        let s = Stamp::default();
        assert_eq!((keys(&s, 62), keys(&s, 71)), (vec![62, 65, 69], vec![71, 74, 77]), "thirds of the key");
        let maj = Stamp { pick: Pick::Kind(0), ..Default::default() };
        assert_eq!(keys(&Stamp { inversion: 1, ..maj.clone() }, 60), [64, 67, 72]);
        assert_eq!(keys(&Stamp { inversion: -1, bass: true, ..maj.clone() }, 60), [48, 55, 60, 64]);
        assert_eq!(keys(&Stamp { open: true, ..maj.clone() }, 60), [60, 67, 76]);
        assert_eq!(keys(&Stamp { arp: Arp::UpDown, ..maj.clone() }, 60), [60, 64, 67, 64]);
        let st = Stamp { strum: 0.1, ..maj.clone() }.notes(60, 4.0, &like, &ks);
        assert!(st.iter().all(|n| (n.start + n.len - 5.0).abs() < 1e-9) && st[2].start == 4.2);
        assert_eq!(keys(&maj, 126), [126], "nothing over the top");
        // in 31 the third is that tuning's
        let k31 = KeyScale { edo: 31, ..Default::default() };
        let v = maj.notes(155, 0.0, &like, &k31);
        assert!((v[1].pitch() - v[0].pitch() - 120.0 / 31.0).abs() < 1e-3, "{}", v[1].pitch());
        // a phrase of one's own
        let (a, b) = (n(2.0, 0.5, 60), n(2.5, 1.0, 67));
        let own = Stamp { pick: Pick::Own(keep(" x ", "", &[&a, &b]).unwrap()), ..Default::default() };
        let v = own.notes(50, 8.0, &like, &ks);
        assert_eq!(v.iter().map(|n| (n.start, n.len, n.key)).collect::<Vec<_>>(), [(8.0, 0.5, 50), (8.5, 1.0, 57)]);
    }
}
