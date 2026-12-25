//! What pitch the rows of the piano roll sound at: another reference than A = 440 Hz, a scale
//! from a Scala file (.scl, with a .kbm), just intonation while it plays. The notes stay as
//! written; what an instrument gets is worked out for the snapshot and for keys played by hand.

use super::noteshape;
use super::project::{KeyScale, Note};
use super::tuning::{live_pitch, pitch_row, row_pitch, LiveTuning, EDO_RANGE};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The pitch of each row, from a file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub name: String,
    /// Cents of each row over the first; the song's tuning has as many steps.
    pub cents: Vec<f64>,
    /// Cents from the first row to the next first one.
    pub period: f64,
    /// The row that is the first of them, and its pitch in semitones at A = 440.
    pub root: i32,
    pub base: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Just {
    /// 0: up to 5, 1: up to 7, 2: up to 11 (`noteshape::just`).
    pub limit: u8,
    /// Over the song's key; else over the lowest note that sounds.
    pub key: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Retune {
    /// Hz of A4 (key 69).
    pub a4: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub just: Option<Just>,
}

impl Default for Retune {
    fn default() -> Self {
        Self { a4: 440.0, table: None, just: None }
    }
}

pub const A4_RANGE: std::ops::RangeInclusive<f64> = 220.0..=880.0;

impl Retune {
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }

    /// What a file held, made valid.
    pub fn clean(mut self) -> Self {
        if !A4_RANGE.contains(&self.a4) {
            self.a4 = 440.0;
        }
        self.table = self.table.filter(|t| {
            EDO_RANGE.contains(&(t.cents.len().min(255) as u8)) && t.cents.iter().chain([&t.period, &t.base]).all(|c| c.is_finite() && c.abs() < 1e5) && t.period > 1.0 && t.root.abs() < 10_000
        });
        self.just = self.just.map(|j| Just { limit: j.limit.min(2), ..j });
        self
    }

    /// The pitch that a written one (which may lie between rows) sounds at.
    pub fn pitch(&self, written: f64, ks: &KeyScale) -> f64 {
        let up = 12.0 * (self.a4 / 440.0).log2();
        let p = match self.table.as_ref().filter(|t| t.cents.len() == ks.edo as usize) {
            None => written,
            Some(t) => {
                let n = t.cents.len();
                let rel = pitch_row(written, ks.edo) - t.root as f64;
                let (oct, x) = ((rel / n as f64).floor(), rel.rem_euclid(n as f64));
                let i = (x as usize).min(n - 1);
                let (a, b) = (t.cents[i], t.cents.get(i + 1).copied().unwrap_or(t.period + t.cents[0]));
                t.base + (oct * t.period + a + (b - a) * (x - i as f64)) / 100.0
            }
        };
        (p + up).clamp(0.0, 127.0)
    }

    /// The notes of a clip as they sound.
    pub fn notes(&self, mut notes: Vec<Note>, ks: &KeyScale) -> Vec<Note> {
        if self.is_plain() {
            return notes;
        }
        if let Some(j) = self.just {
            noteshape::just(&mut notes, j.limit as usize, j.key, 1.0, ks);
        }
        // (just intonation takes the place of a scale's steps)
        let of = Retune { table: if self.just.is_some() { None } else { self.table.clone() }, ..self.clone() };
        for n in &mut notes {
            let was = n.pitch();
            let to = of.pitch(was, ks);
            if of.table.is_some() {
                if let Some(b) = n.bend.as_mut().filter(|b| !b.points.is_empty()) {
                    for p in &mut Arc::make_mut(b).points {
                        p.semis = (of.pitch(was + p.semis as f64, ks) - to) as f32;
                    }
                }
            }
            n.set_pitch(to);
        }
        notes
    }

    /// A key played by hand, `held` the written pitches of the ones that sound already.
    pub fn live(&self, written: f64, held: impl Iterator<Item = f64>, ks: &KeyScale) -> f64 {
        match self.just {
            None => self.pitch(written, ks),
            Some(j) => {
                let base = if j.key { row_pitch(ks.root as i32, ks.edo) } else { held.fold(written, f64::min) };
                let p = noteshape::just_pitch(written, base, j.limit as usize, ks);
                Retune { table: None, ..self.clone() }.pitch(p, ks)
            }
        }
    }

    /// The pitch of each MIDI key, for synths that are told a tuning for all keys.
    pub fn keys(&self, t: &LiveTuning) -> [f64; 128] {
        let of = Retune { just: None, ..self.clone() };
        std::array::from_fn(|k| of.pitch(live_pitch(k as u8, t), &t.scale))
    }
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.starts_with('!'))
}

/// A Scala scale: its name and the cents of its notes, the last of them the period.
pub fn read_scl(text: &str) -> Result<(String, Vec<f64>), String> {
    let mut l = lines(text);
    let name = l.next().ok_or("the file is empty")?.trim().to_string();
    let count: usize = l.find(|l| !l.trim().is_empty()).and_then(|l| l.split_whitespace().next()?.parse().ok()).ok_or("the number of notes is missing")?;
    if count == 0 || count > 1024 {
        return Err(format!("{count} notes"));
    }
    let mut out = Vec::with_capacity(count);
    for l in l.filter(|l| !l.trim().is_empty()).take(count) {
        let w = l.split_whitespace().next().unwrap_or("");
        let c = if w.contains('.') {
            w.parse::<f64>().ok()
        } else {
            let (a, b) = w.split_once('/').unwrap_or((w, "1"));
            match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
                (Ok(a), Ok(b)) if a > 0.0 && b > 0.0 => Some((a / b).log2() * 1200.0),
                _ => None,
            }
        };
        out.push(c.filter(|c| c.is_finite() && c.abs() < 1e5).ok_or_else(|| format!("can't read the note \"{w}\""))?);
    }
    if out.len() < count {
        return Err(format!("{count} notes are announced, {} are there", out.len()));
    }
    Ok((name, out))
}

/// A Scala keyboard mapping.
#[derive(Clone, Debug, PartialEq)]
pub struct Kbm {
    pub middle: i32,
    pub key: i32,
    pub hz: f64,
    /// The scale degree of the formal octave.
    pub octave: usize,
    /// The degree on each key from the middle one; empty: one after another.
    pub degrees: Vec<Option<usize>>,
}

impl Default for Kbm {
    fn default() -> Self {
        // C5 is the first note, where it is with A = 440
        Self { middle: 60, key: 60, hz: 440.0 * 2f64.powf(-9.0 / 12.0), octave: 0, degrees: Vec::new() }
    }
}

pub fn read_kbm(text: &str) -> Result<Kbm, String> {
    let mut l = lines(text).filter_map(|l| l.split_whitespace().next());
    let mut num = |what: &str| l.next().and_then(|w| w.parse::<f64>().ok()).filter(|v| v.is_finite()).ok_or_else(|| format!("the {what} is missing"));
    let size = num("size of the map")?;
    num("first key")?;
    num("last key")?;
    let (middle, key, hz, octave) = (num("middle key")?, num("reference key")?, num("reference frequency")?, num("formal octave")?);
    if !(0.0..=1024.0).contains(&size) || !(0.0..=127.0).contains(&middle) || !(0.0..=127.0).contains(&key) || !(1.0..=30_000.0).contains(&hz) || !(0.0..=1024.0).contains(&octave) {
        return Err("a number is out of range".into());
    }
    let mut degrees: Vec<Option<usize>> = l.take(size as usize).map(|w| w.parse().ok()).collect();
    degrees.resize(size as usize, None);
    Ok(Kbm { middle: middle as i32, key: key as i32, hz, octave: octave as usize, degrees })
}

/// Scale and mapping as a table for the roll: its rows are the keys of the map.
pub fn table(name: &str, scale: &[f64], map: &Kbm) -> Result<Table, String> {
    let n = scale.len();
    if n == 0 {
        return Err("the scale has no notes".into());
    }
    let whole = scale[n - 1];
    let degree = |d: usize| (d / n) as f64 * whole + if d % n == 0 { 0.0 } else { scale[d % n - 1] };
    let period = if map.octave == 0 || map.degrees.is_empty() { whole } else { degree(map.octave) };
    let mut cents: Vec<f64> = if map.degrees.is_empty() {
        (0..n).map(degree).collect()
    } else {
        // keys without a note take the one below
        let mut last = 0.0;
        map.degrees
            .iter()
            .map(|d| {
                last = d.filter(|d| *d < 4096).map_or(last, degree);
                last
            })
            .collect()
    };
    // (scales of very few notes: their period several times over)
    let mut period = period;
    let own = cents.clone();
    let mut k = 1.0;
    while cents.len() < *EDO_RANGE.start() as usize {
        cents.extend(own.iter().map(|c| c + period * k));
        k += 1.0;
    }
    period *= k;
    let size = cents.len();
    if size > *EDO_RANGE.end() as usize {
        return Err(format!("{size} notes to the octave; the piano roll shows up to {}", EDO_RANGE.end()));
    }
    if !(period > 1.0) {
        return Err("its last note, the octave, must be above the first".into());
    }
    let key_row = |k: i32| 5 * size as i32 + k - 60;
    let mut t = Table { name: name.into(), cents, period, root: key_row(map.middle), base: 0.0 };
    let ks = KeyScale { edo: size as u8, ..Default::default() };
    // (measured well above the bottom, where pitches stop)
    t.base = 60.0;
    let rel = {
        let r = key_row(map.key) - t.root;
        (r.div_euclid(size as i32) as f64 * period + t.cents[r.rem_euclid(size as i32) as usize]) / 100.0
    };
    t.base = 69.0 + 12.0 * (map.hz / 440.0).log2() - rel;
    debug_assert!(ks.edo as usize == t.cents.len());
    Ok(t)
}

/// The song's tuning as a Scala file.
pub fn write_scl(r: &Retune, ks: &KeyScale) -> String {
    let edo = ks.edo as usize;
    let (name, cents, period) = match r.table.as_ref().filter(|t| t.cents.len() == edo) {
        Some(t) => (t.name.clone(), t.cents.iter().map(|c| c - t.cents[0]).collect::<Vec<_>>(), t.period),
        None => (format!("{edo} equal steps to the octave"), (0..edo).map(|i| i as f64 * 1200.0 / edo as f64).collect(), 1200.0),
    };
    let mut s = format!("! {}\n!\n{}\n {edo}\n!\n", name.replace(['\n', '\r'], " "), name.replace(['\n', '\r'], " "));
    for c in cents.iter().skip(1).chain([&period]) {
        s += &format!(" {c:.6}\n");
    }
    s
}

/// The interval of two pitches as the simple ratio it is near: ratio, cents off it, and how
/// often a second its harmonics beat.
pub fn near_ratio(lo: f64, hi: f64, a4: f64) -> Option<([u32; 2], f64, f64)> {
    let cents = (hi - lo) * 100.0;
    let mut best: Option<([u32; 2], f64, f64)> = None;
    for q in 1..=16u32 {
        let p = ((cents / 1200.0).exp2() * q as f64).round() as u32;
        if p < q || p > 64 {
            continue;
        }
        let off = cents - (p as f64 / q as f64).log2() * 1200.0;
        // simple ones win over near ones
        let cost = off.abs() + (p as f64 * q as f64).log2() * 3.0;
        if off.abs() < 35.0 && best.as_ref().is_none_or(|b| cost < b.2) {
            best = Some(([p, q], off, cost));
        }
    }
    let hz = |p: f64| a4 * ((p - 69.0) / 12.0).exp2();
    best.map(|(r, off, _)| (r, off, (r[1] as f64 * hz(hi) - r[0] as f64 * hz(lo)).abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEAN: &str = "! mean.scl\n!\nQuarter comma\n 7\n!\n 193.156\n 5/4 a third\n 503.422\n 696.578\n 889.735\n 1082.892\n 2/1\n";

    #[test]
    fn scala_files() {
        let (name, c) = read_scl(MEAN).unwrap();
        assert_eq!((name.as_str(), c.len(), c[6]), ("Quarter comma", 7, 1200.0));
        assert!((c[1] - 386.314).abs() < 1e-3);
        for bad in ["", "x\n", "x\n 3\n 100.0\n", "x\n 2\n a\n 2/1\n", "x\n 1\n 1/0\n", "x\n 99999999999\n"] {
            assert!(read_scl(bad).is_err(), "{bad:?}");
        }
        let k = read_kbm("! m\n12\n0\n127\n60\n69\n432.0\n7\n0\nx\n1\nx\n2\n3\nx\n4\nx\n5\nx\n6\n").unwrap();
        assert_eq!((k.degrees.len(), k.degrees[1], k.octave), (12, None, 7));
        assert!(read_kbm("12\n0\n").is_err() && read_kbm("99999999\n0\n127\n60\n69\n440.0\n12\n").is_err());
        // seven notes on the white keys of twelve rows, A at 432 Hz
        let t = table("m", &c, &k).unwrap();
        let (r, ks) = (Retune { table: Some(t), ..Default::default() }, KeyScale::default());
        assert!((r.pitch(69.0, &ks) - (69.0 + 12.0 * (432.0f64 / 440.0).log2())).abs() < 1e-9);
        assert!((r.pitch(64.0, &ks) - r.pitch(60.0, &ks) - 3.86314).abs() < 1e-4);
        assert!((r.pitch(72.0, &ks) - r.pitch(60.0, &ks) - 12.0).abs() < 1e-9);
        // without a map: a row for each note, C5 where it always is
        let t = table("m", &c, &Kbm::default()).unwrap();
        let ks = KeyScale { edo: 7, ..Default::default() };
        let r = Retune { table: Some(t), ..Default::default() }.clean();
        assert!((r.pitch(60.0, &ks) - 60.0).abs() < 1e-9 && (r.pitch(row_pitch(37, 7), &ks) - 63.86314).abs() < 1e-4);
        // written out and read again, it is the same
        let (_, back) = read_scl(&write_scl(&r, &ks)).unwrap();
        assert!(back.iter().zip(&c).all(|(a, b)| (a - b).abs() < 1e-5));
        // in another tuning the table rests
        assert_eq!(r.pitch(61.0, &KeyScale::default()), 61.0);
    }

    #[test]
    fn notes_as_they_sound() {
        let ks = KeyScale::default();
        let n = |key: u8| Note { len: 1.0, key, vel: 100, ..Default::default() };
        let plain = vec![n(60), n(64), n(67)];
        assert_eq!(Retune::default().notes(plain.clone(), &ks), plain);
        let low = Retune { a4: 432.0, ..Default::default() }.notes(plain.clone(), &ks);
        assert!(low.iter().all(|n| (n.tune + 31.77).abs() < 0.01));
        let j = Retune { just: Some(Just { limit: 0, key: false }), ..Default::default() };
        let v = j.notes(plain, &ks);
        assert!((v[1].tune + 13.69).abs() < 0.01 && (v[2].tune - 1.96).abs() < 0.01 && v[0].tune == 0.0);
        assert!((j.live(64.0, [60.0].into_iter(), &ks) - v[1].pitch()).abs() < 1e-3);
        assert_eq!(j.live(64.0, std::iter::empty(), &ks), 64.0);
        // a curve lands on the scale's steps too
        let (_, c) = read_scl(MEAN).unwrap();
        let r = Retune { table: Some(table("m", &c, &Kbm::default()).unwrap()), ..Default::default() };
        let ks = KeyScale { edo: 7, ..Default::default() };
        let mut a = n(60);
        a.bend = super::super::bend::with_line(&a, vec![super::super::bend::Point { t: 1.0, semis: row_pitch(2, 7) as f32, curve: 0.0 }]);
        assert!((r.notes(vec![a], &ks)[0].bend.as_ref().unwrap().points[0].semis - 3.86314).abs() < 1e-3);
    }

    #[test]
    fn ratios_and_beats() {
        let (r, off, beat) = near_ratio(60.0, 64.0, 440.0).unwrap();
        assert!(r == [5, 4] && (off - 13.69).abs() < 0.01 && (beat - 10.38).abs() < 0.05, "{off} {beat}");
        let (r, _, beat) = near_ratio(60.0, 72.0, 440.0).unwrap();
        assert!(r == [2, 1] && beat < 1e-6);
    }
}
