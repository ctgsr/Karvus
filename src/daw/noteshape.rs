//! The note tools that work on whole phrases and on the notes' curves: joining, repeating,
//! unison, ramps, polishing, plain steps, voicing, just intonation. `notefn` has the table.

use super::bend::{self, Bend, Point};
use super::project::{KeyScale, Note};
use super::tuning::{max_row, pitch_row, row_pitch};
use crate::plugins::Expr;
use std::sync::Arc;

/// Notes starting this close together (in beats) are one chord.
const TOGETHER: f64 = 0.02;
/// No tool makes more notes than this.
pub const MAX_NOTES: usize = 50_000;

/// What an instrument does without the curve.
fn rest(e: Expr) -> f32 {
    match e {
        Expr::Pressure => 1.0,
        Expr::Slide => 0.5,
        Expr::Pan => 0.0,
    }
}

fn at(t: f64, semis: f64) -> Point {
    Point { t, semis: semis as f32, curve: 0.0 }
}

/// The notes in groups that start together, each from low to high.
fn chords(notes: &[Note]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..notes.len()).filter(|&i| !notes[i].slide).collect();
    order.sort_by(|&a, &b| notes[a].start.total_cmp(&notes[b].start));
    let mut out: Vec<Vec<usize>> = Vec::new();
    for i in order {
        match out.last_mut() {
            Some(g) if notes[i].start - notes[g[0]].start <= TOGETHER => g.push(i),
            _ => out.push(vec![i]),
        }
    }
    for g in &mut out {
        g.sort_by(|&a, &b| notes[a].pitch().total_cmp(&notes[b].pitch()));
    }
    out
}

/// `a` with `b` played on in the same breath, its pitch reached by a glide of `glide` beats.
fn join_two(a: &Note, b: &Note, glide: f64) -> Note {
    let tb = b.start - a.start;
    let from = (tb - glide).max(0.0);
    let off = (b.pitch() - a.pitch()) as f32;
    let (old, new) = (a.bend.as_deref().cloned().unwrap_or_default(), b.bend.as_deref().cloned().unwrap_or_default());
    let mut points = bend::cut_points(&bend::line_of(a), from).0;
    points.extend(bend::line_of(b).iter().map(|p| Point { t: p.t + tb, semis: p.semis + off, ..*p }));
    let mut out = Bend { points, vibrato: old.vibrato.or(new.vibrato), ..Default::default() };
    for e in Expr::ALL {
        let (x, y) = (old.curve(e), new.curve(e));
        if x.is_empty() && y.is_empty() {
            continue;
        }
        let flat = |len: f64| vec![at(0.0, rest(e) as f64), at(len, rest(e) as f64)];
        let mut line = bend::cut_points(&if x.is_empty() { flat(a.len) } else { x.clone() }, tb).0;
        line.extend((if y.is_empty() { flat(b.len) } else { y.clone() }).iter().map(|p| Point { t: p.t + tb, ..*p }));
        *out.curve_mut(e) = line;
    }
    Note { len: (tb + b.len).max(a.len), bend: out.clean().map(Arc::new), selected: a.selected || b.selected, ..a.clone() }
}

/// Notes that follow each other become one; of chords, each voice goes on in the nearest.
pub fn join(notes: Vec<Note>, gap: f64, glide: f64) -> Vec<Note> {
    let mut out: Vec<Note> = notes.iter().filter(|n| n.slide).cloned().collect();
    let slides = out.len();
    // the pitch each voice ends on, beside `out`
    let mut last: Vec<(f64, f64)> = Vec::new();
    for g in chords(&notes) {
        let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
        for &i in &g {
            let n = &notes[i];
            for (v, l) in last.iter().enumerate() {
                let o = &out[slides + v];
                let end = o.start + o.len;
                let far = (n.pitch() - o.pitch()).abs() > bend::MAX_SEMIS as f64;
                if !far && l.1 < n.start - TOGETHER && n.start - end <= gap + 1e-9 && end <= n.start + n.len + 1e-9 {
                    pairs.push(((n.pitch() - l.0).abs(), v, i));
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut voices, mut placed) = (Vec::new(), Vec::new());
        for (_, v, i) in pairs {
            if !voices.contains(&v) && !placed.contains(&i) {
                out[slides + v] = join_two(&out[slides + v], &notes[i], glide.min(notes[i].start - last[v].1));
                last[v] = (notes[i].pitch(), notes[i].start);
                voices.push(v);
                placed.push(i);
            }
        }
        for i in g.into_iter().filter(|i| !placed.contains(i)) {
            last.push((notes[i].pitch(), notes[i].start));
            out.push(notes[i].clone());
        }
    }
    out
}

/// The span again and again, `steps` rows further each time.
pub fn repeat(notes: Vec<Note>, times: usize, steps: i32, grid: f64, ks: &KeyScale) -> Vec<Note> {
    let (Some(a), Some(b)) = (notes.iter().map(|n| n.start).reduce(f64::min), notes.iter().map(|n| n.start + n.len).reduce(f64::max)) else { return notes };
    let span = ((b - a) / grid - 1e-6).ceil().max(1.0) * grid;
    let mut out = notes.clone();
    for k in 1..=times {
        if out.len() + notes.len() > MAX_NOTES {
            break;
        }
        for n in &notes {
            let mut m = Note { start: n.start + span * k as f64, ..n.clone() };
            ks.set_row(&mut m, (ks.row_of(n) + (steps * k as i32) as f64).clamp(0.0, max_row(ks.edo) as f64));
            out.push(m);
        }
    }
    out
}

/// More voices on every note, spread `cents` up and down and across the stereo field.
pub fn unison(notes: Vec<Note>, voices: usize, cents: f64, width: f64, level: f64) -> Vec<Note> {
    let mut out = Vec::new();
    for n in notes {
        if n.slide || voices < 2 || out.len() + voices > MAX_NOTES {
            out.push(n);
            continue;
        }
        for v in 0..voices {
            let x = 2.0 * v as f64 / (voices - 1) as f64 - 1.0;
            let mut m = n.clone();
            m.set_pitch(n.pitch() + x * cents / 100.0);
            // (the middle one keeps its loudness)
            m.vel = ((n.vel as f64 * if x.abs() < 1e-9 { 1.0 } else { level }).round() as u8).clamp(1, 127);
            if width > 0.0 {
                let old = n.bend.as_ref().map_or(Vec::new(), |b| b.pan.clone());
                let old = if old.is_empty() { vec![at(0.0, 0.0)] } else { old };
                // neighbours in pitch go to opposite sides
                let side = if v % 2 == 0 { x } else { -x };
                m.bend = bend::with_curve(&m, Expr::Pan, old.iter().map(|p| Point { semis: p.semis + (side * width) as f32, ..*p }).collect());
            }
            out.push(m);
        }
    }
    out
}

pub struct Transform {
    /// The intervals, 1 as they are (negative: upside down).
    pub pitch: f64,
    /// Semitones the end is above the start.
    pub tilt: f64,
    pub steps: f64,
    /// How deep the pitch lines go, 1 as they are.
    pub lines: f64,
    pub in_key: bool,
}

pub fn transform(notes: &mut [Note], t: &Transform, ks: &KeyScale) {
    let sum = |f: &dyn Fn(f64, f64) -> f64, i: f64, g: &dyn Fn(&Note) -> f64| notes.iter().map(g).fold(i, f);
    let (lo, hi) = (sum(&f64::min, f64::MAX, &|n| n.pitch()), sum(&f64::max, f64::MIN, &|n| n.pitch()));
    let (a, b) = (sum(&f64::min, f64::MAX, &|n| n.start), sum(&f64::max, f64::MIN, &|n| n.start));
    let mid = (lo + hi) / 2.0;
    for n in notes.iter_mut() {
        let along = if b > a { (n.start - a) / (b - a) } else { 0.0 };
        let mut p = mid + (n.pitch() - mid) * t.pitch + t.tilt * along + t.steps * 12.0 / ks.edo as f64;
        if t.in_key {
            p = row_pitch(ks.nearest(pitch_row(p, ks.edo).round() as i32), ks.edo);
        }
        n.set_pitch(p);
        if t.lines != 1.0 {
            if let Some(b) = &n.bend {
                let mut b = Bend::clone(b);
                b.points.iter_mut().for_each(|q| q.semis *= t.lines as f32);
                b.vibrato = b.vibrato.map(|v| bend::NoteVibrato { depth: v.depth * t.lines.abs() as f32, ..v }).filter(|v| v.depth > 0.0);
                if b.points.iter().all(|q| q.semis == 0.0) {
                    b.points.clear();
                }
                n.bend = b.clean().map(Arc::new);
            }
        }
    }
}

/// Moves every note by `shift` beats and its end by `longer`; `warp` bends the time of the
/// whole phrase (0..1 to 0..1), whose ends stay.
pub fn timing(notes: &mut [Note], shift: f64, longer: f64, warp: impl Fn(f64) -> f64) {
    let a = notes.iter().map(|n| n.start).fold(f64::MAX, f64::min);
    let span = notes.iter().map(|n| n.start + n.len).fold(f64::MIN, f64::max) - a;
    for n in notes.iter_mut().filter(|_| span > 0.0) {
        let to = |t: f64| a + span * warp((t - a) / span);
        let (s, e) = (to(n.start), to(n.start + n.len));
        n.start = (s + shift).max(0.0);
        n.stretch_to((e - s + longer).max(1.0 / 64.0));
    }
}

/// A straight or curved way from one value to another, over each note or the whole phrase.
/// `on`: None is pitch, where it goes on top of the line.
pub fn ramp(notes: &mut [Note], on: Option<Expr>, from: f64, to: f64, each: bool, shape: impl Fn(f64) -> f64) {
    let a = notes.iter().map(|n| n.start).fold(f64::MAX, f64::min);
    let b = notes.iter().map(|n| n.start + n.len).fold(f64::MIN, f64::max);
    for n in notes.iter_mut().filter(|n| !n.slide && n.len > 0.0) {
        let (s, span) = if each { (0.0, n.len) } else { (n.start - a, (b - a).max(1e-9)) };
        let old = on.is_none().then(|| bend::line_of(n));
        let line: Vec<Point> = (0..=64)
            .map(|i| {
                let t = n.len * i as f64 / 64.0;
                let v = from + (to - from) * shape(((s + t) / span).clamp(0.0, 1.0));
                at(t, v + old.as_ref().and_then(|o| bend::value(o, t)).unwrap_or(0.0) as f64)
            })
            .collect();
        let line = bend::simplify(&line, if on.is_some() { 0.5 } else { 2.0 });
        n.bend = match on {
            None => bend::with_line(n, line),
            Some(e) => bend::with_curve(n, e, line),
        };
    }
}

/// A sung or played line made steadier: pulled to the note's pitch by `centre`, its quick
/// wobble (faster than `window` beats) scaled by `wobble`, with points it doesn't need left out.
pub fn polish(n: &mut Note, centre: f64, wobble: f64, window: f64, cents: f64) {
    let Some(b) = n.bend.as_deref().filter(|b| !n.slide && n.len > 0.0 && !b.is_empty()) else { return };
    let mut b = b.clone();
    if !b.points.is_empty() {
        let steps = ((n.len * 64.0).ceil() as usize).clamp(16, bend::MAX_POINTS - 1);
        let dt = n.len / steps as f64;
        let line: Vec<f64> = (0..=steps).map(|i| bend::value(&b.points, i as f64 * dt).unwrap_or(0.0) as f64).collect();
        let r = ((window / 2.0 / dt).round() as usize).min(steps);
        // running sums, so that a long window costs no more
        let mut sum = vec![0.0; line.len() + 1];
        for (i, v) in line.iter().enumerate() {
            sum[i + 1] = sum[i] + v;
        }
        let mean = sum[line.len()] / line.len() as f64;
        let new: Vec<Point> = (0..=steps)
            .map(|i| {
                let k = r.min(i).min(steps - i);
                let slow = (sum[i + k + 1] - sum[i - k]) / (2 * k + 1) as f64;
                at(i as f64 * dt, slow + (line[i] - slow) * wobble - mean * centre)
            })
            .collect();
        b.points = bend::simplify(&new, cents.max(0.1) as f32);
    }
    for e in Expr::ALL {
        let c = bend::simplify(b.curve(e), cents as f32 * 0.1);
        *b.curve_mut(e) = c;
    }
    n.bend = b.clean().map(Arc::new);
}

/// A played note with a line: written at the pitch it settles on, pulled to the key's nearest
/// by `pull`. What moves stays in the line.
pub fn settle(n: &mut Note, ks: &KeyScale, pull: f64) {
    let line = bend::line_of(n);
    if n.slide || line.is_empty() {
        return;
    }
    let mut v: Vec<f64> = (0..64).map(|i| bend::value(&line, n.len * (i as f64 + 0.5) / 64.0).unwrap_or(0.0) as f64).collect();
    v.sort_by(f64::total_cmp);
    let settled = n.pitch() + v[32];
    let row = pitch_row(settled, ks.edo).round() as i32;
    let to = row_pitch(if ks.active() { ks.nearest(row) } else { row }, ks.edo);
    let by = n.pitch() + (to - settled) * pull - to;
    n.set_pitch(to);
    let line = line.into_iter().map(|p| Point { semis: p.semis + by as f32, ..p }).collect();
    n.bend = bend::with_line(n, line);
}

/// Vibrato written into the pitch line, to be edited by hand.
pub fn bake_vibrato(n: &mut Note, bps: f64) {
    let Some(b) = n.bend.as_deref().filter(|b| b.vibrato.is_some() && n.len > 0.0) else { return };
    let v = b.vibrato.unwrap_or_default();
    let waves = v.rate as f64 * if v.synced { n.len } else { n.len / bps.max(1e-6) };
    let steps = (waves * 24.0).ceil().clamp(32.0, (bend::MAX_POINTS - 1) as f64) as usize;
    let line: Vec<Point> = (0..=steps)
        .map(|i| {
            let t = n.len * i as f64 / steps as f64;
            at(t, b.at(t, t / bps.max(1e-6)))
        })
        .collect();
    n.bend = Bend { points: bend::simplify(&line, 1.5), vibrato: None, ..b.clone() }.clean().map(Arc::new);
}

/// The pitch line played as plain notes: a new one where it reaches another row, or every
/// `rate` beats. Ones shorter than `least` beats go to the note before.
pub fn steps(n: &Note, rate: Option<f64>, least: f64, in_key: bool, bps: f64, ks: &KeyScale) -> Vec<Note> {
    if n.slide || n.len <= 0.0 {
        return vec![n.clone()];
    }
    let row = |t: f64| {
        let p = n.pitch() + n.bend.as_ref().map_or(0.0, |b| b.at(t, t / bps.max(1e-6)));
        let r = pitch_row(p, ks.edo);
        (r, if in_key && ks.active() { ks.nearest(r.round() as i32) } else { (r.round() as i32).clamp(0, max_row(ks.edo)) })
    };
    let mut parts: Vec<(f64, i32)> = Vec::new();
    match rate {
        Some(step) => {
            let count = (n.len / step - 1e-6).ceil().clamp(1.0, 4096.0) as usize;
            parts.extend((0..count).map(|i| (i as f64 * step, row((i as f64 + 0.5) * step).1)));
            // the same row again is one longer note
            parts.dedup_by(|b, a| a.1 == b.1);
        }
        None => {
            let count = (n.len * 128.0).ceil().clamp(16.0, 65536.0) as usize;
            for i in 0..count {
                let t = n.len * i as f64 / count as f64;
                let (exact, r) = row(t);
                let Some(&(from, last)) = parts.last() else {
                    parts.push((t, r));
                    continue;
                };
                // (not back and forth when it stays between two rows)
                if last == r || (exact - last as f64).abs() <= 0.6 {
                    continue;
                }
                if t - from >= least {
                    parts.push((t, r));
                } else if parts.len() == 1 {
                    parts[0].1 = r;
                } else {
                    // too short: its time goes to the note before
                    parts.pop();
                    if parts.last().is_some_and(|p| p.1 != r) {
                        parts.push((t, r));
                    }
                }
            }
        }
    }
    let ends: Vec<f64> = parts.iter().skip(1).map(|p| p.0).chain([n.len]).collect();
    parts
        .iter()
        .zip(ends)
        .map(|(&(t, r), end)| {
            let mut m = Note { start: n.start + t, len: end - t, bend: None, ..n.clone() };
            m.set_pitch(row_pitch(r, ks.edo));
            m
        })
        .collect()
}

/// The voices of each chord slide to those of the next, over the last `beats` of its notes.
pub fn glide(notes: &mut [Note], beats: f64, curve: f64, gap: f64) {
    let groups = chords(notes);
    for w in groups.windows(2) {
        let to: Vec<f64> = w[1].iter().map(|&i| notes[i].pitch()).collect();
        let start = notes[w[1][0]].start;
        let voices = w[0].len();
        for (v, &i) in w[0].iter().enumerate() {
            let n = &mut notes[i];
            if (start - n.start - n.len).abs() > gap.max(TOGETHER) {
                continue;
            }
            // with more or fewer voices, they share or skip
            let t = if voices == 1 { 0 } else { ((v * (to.len() - 1)) as f64 / (voices - 1) as f64).round() as usize };
            let from = (n.len - beats).max(0.0);
            let mut line = bend::cut_points(&bend::line_of(n), from).0;
            if line.is_empty() {
                line.push(at(from, 0.0));
            }
            if let Some(l) = line.last_mut() {
                l.curve = curve as f32;
            }
            line.push(at(n.len, to[t] - n.pitch()));
            n.bend = bend::with_line(n, line);
        }
    }
}

/// Chords laid out another way. `drop`: which voices from the top go down an octave.
pub fn voicing(notes: &mut [Note], inversion: i32, drop: &[usize], spread: bool, near: bool) {
    let mut before: Option<Vec<f64>> = None;
    for g in chords(notes) {
        if g.len() < 2 {
            continue;
        }
        let own: Vec<f64> = g.iter().map(|&i| notes[i].pitch()).collect();
        let invert = |by: i32| {
            let mut p: Vec<f64> = own.clone();
            for k in 0..by.unsigned_abs() as usize {
                let i = k % p.len();
                if by > 0 {
                    p[i] += 12.0;
                } else {
                    let i = p.len() - 1 - i;
                    p[i] -= 12.0;
                }
            }
            p
        };
        let mut p = invert(inversion);
        if let Some(b) = before.as_ref().filter(|_| near) {
            // the inversion whose voices move least
            let mut from = b.clone();
            from.sort_by(f64::total_cmp);
            let cost = |p: &[f64]| {
                let mut q = p.to_vec();
                q.sort_by(f64::total_cmp);
                q.iter().map(|x| from.iter().map(|y| (x - y).abs()).fold(f64::MAX, f64::min)).sum::<f64>() + (q[0] - from[0]).abs() * 0.25
            };
            let n = own.len() as i32 * 2;
            p = (-n..=n).map(invert).min_by(|a, b| cost(a).total_cmp(&cost(b))).unwrap_or(p);
        }
        before = Some(p.clone());
        let mut order: Vec<usize> = (0..p.len()).collect();
        order.sort_by(|&a, &b| p[a].total_cmp(&p[b]));
        for d in drop.iter().filter(|d| **d < order.len()) {
            p[order[order.len() - 1 - d]] -= 12.0;
        }
        if spread {
            order.iter().skip(1).step_by(2).for_each(|&i| p[i] += 12.0);
        }
        for (k, &i) in g.iter().enumerate() {
            let mut to = p[k];
            while to < 0.0 {
                to += 12.0;
            }
            while to > 127.0 {
                to -= 12.0;
            }
            notes[i].set_pitch(to);
        }
    }
}

/// The ratio of each of the twelve intervals, as `[numerator, denominator]`.
type Ratios = [[u16; 2]; 12];
const JUST_5: Ratios = [[1, 1], [16, 15], [9, 8], [6, 5], [5, 4], [4, 3], [45, 32], [3, 2], [8, 5], [5, 3], [9, 5], [15, 8]];
const JUST_7: Ratios = [[1, 1], [15, 14], [8, 7], [7, 6], [5, 4], [4, 3], [7, 5], [3, 2], [8, 5], [5, 3], [7, 4], [15, 8]];
const JUST_11: Ratios = [[1, 1], [12, 11], [9, 8], [11, 9], [5, 4], [4, 3], [11, 8], [3, 2], [18, 11], [5, 3], [11, 6], [15, 8]];

pub fn cents(r: [u16; 2]) -> f64 {
    (r[0] as f64 / r[1] as f64).log2() * 1200.0
}

/// The just interval meant by `semis` above the root, in semitones.
fn just_interval(semis: f64, table: &Ratios, twelve: bool) -> f64 {
    let (oct, pc) = ((semis / 12.0).floor(), semis.rem_euclid(12.0));
    if twelve {
        let r = pc.round() as usize;
        return oct * 12.0 + (r / 12 * 12) as f64 + cents(table[r % 12]) / 100.0;
    }
    // other tunings have their own steps for these: the nearest
    let all = JUST_5.iter().chain(table).map(|r| cents(*r) / 100.0).chain([12.0]);
    oct * 12.0 + all.min_by(|a, b| (a - pc).abs().total_cmp(&(b - pc).abs())).unwrap_or(pc)
}

/// `pitch` at a pure ratio over `base`.
pub fn just_pitch(pitch: f64, base: f64, limit: usize, ks: &KeyScale) -> f64 {
    base + just_interval(pitch - base, [&JUST_5, &JUST_7, &JUST_11][limit.min(2)], ks.edo == 12)
}

/// Pulls notes to whole-number ratios with the bass sounding under them, or the key's root.
pub fn just(notes: &mut [Note], limit: usize, key: bool, amount: f64, ks: &KeyScale) {
    let table = [&JUST_5, &JUST_7, &JUST_11][limit.min(2)];
    let was: Vec<(f64, f64, f64)> = notes.iter().filter(|n| !n.slide).map(|n| (n.start, n.start + n.len, n.pitch())).collect();
    let root = row_pitch(ks.root as i32, ks.edo);
    for n in notes.iter_mut().filter(|n| !n.slide) {
        let base = if key { root } else { was.iter().filter(|w| w.0 <= n.start + TOGETHER && w.1 > n.start + TOGETHER).map(|w| w.2).fold(n.pitch(), f64::min) };
        let to = base + just_interval(n.pitch() - base, table, ks.edo == 12);
        n.set_pitch(n.pitch() + (to - n.pitch()) * amount);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(start: f64, len: f64, key: u8) -> Note {
        Note { start, len, key, vel: 100, ..Default::default() }
    }
    fn keys(v: &[Note]) -> Vec<u8> {
        v.iter().map(|n| n.key).collect()
    }
    fn heard(v: &Note, beat: f64) -> f64 {
        v.pitch() + v.bend.as_ref().map_or(0.0, |b| b.at(beat - v.start, 0.0))
    }

    #[test]
    fn joined_notes_keep_their_pitches() {
        let j = join(vec![n(0.0, 1.0, 60), n(1.0, 1.0, 64), n(2.5, 0.5, 62)], 0.5, 0.25);
        assert_eq!((j.len(), j[0].len), (1, 3.0));
        for (t, p) in [(0.5, 60.0), (0.75, 60.0), (0.875, 62.0), (1.0, 64.0), (2.2, 64.0), (2.5, 62.0), (2.9, 62.0)] {
            assert!((heard(&j[0], t) - p).abs() < 1e-3, "{t}: {}", heard(&j[0], t));
        }
        // too far apart
        assert_eq!(join(vec![n(0.0, 1.0, 60), n(2.0, 1.0, 64)], 0.5, 0.0).len(), 2);
        // chords: each voice to the nearest, and a third voice comes in
        let j = join(vec![n(0.0, 1.0, 60), n(0.0, 1.0, 67), n(1.0, 1.0, 65), n(1.0, 1.0, 59), n(1.0, 1.0, 74)], 0.0, 0.0);
        let mut ends: Vec<(u8, i32)> = j.iter().map(|x| (x.key, heard(x, 1.5).round() as i32)).collect();
        ends.sort();
        assert_eq!(ends, [(60, 59), (67, 65), (74, 74)]);
        // expression goes on; the note without any is at rest
        let mut b = n(1.0, 1.0, 62);
        b.bend = bend::with_curve(&b, Expr::Pan, vec![at(0.0, -1.0)]);
        let j = join(vec![n(0.0, 1.0, 60), b], 0.0, 0.0);
        let pan = &j[0].bend.as_ref().unwrap().pan;
        assert_eq!((bend::value(pan, 0.5), bend::value(pan, 1.5)), (Some(0.0), Some(-1.0)));
    }

    #[test]
    fn repeats_and_unison() {
        let r = repeat(vec![n(1.0, 0.3, 60)], 2, 2, 0.25, &KeyScale::default());
        assert_eq!(r.iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(1.0, 60), (1.5, 62), (2.0, 64)]);
        let u = unison(vec![n(0.0, 1.0, 60)], 3, 20.0, 1.0, 0.5);
        assert_eq!(u.iter().map(|n| ((n.pitch() * 100.0).round() as i32, n.vel)).collect::<Vec<_>>(), [(5980, 50), (6000, 100), (6020, 50)]);
        assert_eq!(u.iter().map(|n| n.bend.as_ref().map_or(0.0, |b| b.pan[0].semis)).collect::<Vec<_>>(), [-1.0, 0.0, 1.0]);
        assert!(repeat(vec![n(0.0, 1.0, 60); 1000], 1000, 0, 0.25, &KeyScale::default()).len() <= MAX_NOTES);
    }

    #[test]
    fn transforms_timing_and_ramps() {
        let t = Transform { pitch: 2.0, tilt: 0.0, steps: 0.0, lines: 1.0, in_key: false };
        let mut v = vec![n(0.0, 1.0, 60), n(1.0, 1.0, 64)];
        transform(&mut v, &t, &KeyScale::default());
        assert_eq!(keys(&v), [58, 66]);
        let mut v = vec![n(0.0, 1.0, 60), n(1.0, 1.0, 60)];
        transform(&mut v, &Transform { pitch: 1.0, tilt: 5.0, ..t }, &KeyScale::default());
        assert_eq!(keys(&v), [60, 65]);
        let mut v = vec![n(0.0, 1.0, 60), n(1.0, 1.0, 60)];
        timing(&mut v, 0.5, 0.0, |x| x * x);
        assert_eq!(v.iter().map(|n| (n.start, n.len)).collect::<Vec<_>>(), [(0.5, 0.5), (1.0, 1.5)]);
        let mut v = vec![n(0.0, 1.0, 60), n(1.0, 1.0, 60)];
        ramp(&mut v, Some(Expr::Pressure), 0.0, 1.0, false, |x| x);
        assert_eq!(bend::value(&v[1].bend.as_ref().unwrap().pressure, 0.5), Some(0.75));
        ramp(&mut v, None, 0.0, 2.0, true, |x| x);
        assert!((heard(&v[1], 1.5) - 61.0).abs() < 0.03);
        for v in [&mut Vec::new(), &mut vec![n(0.0, 0.0, 60)]] {
            timing(v, 0.0, 0.0, |x| x);
            transform(v, &Transform { pitch: 1.0, tilt: 5.0, steps: 0.0, lines: 0.0, in_key: true }, &KeyScale::default());
            ramp(v, None, 0.0, 1.0, false, |x| x);
        }
    }

    #[test]
    fn takes_are_polished() {
        // 40 cents sharp with a quick wobble
        let mut x = n(0.0, 4.0, 60);
        x.bend = bend::with_line(&x, (0..=400).map(|i| at(i as f64 / 100.0, 0.4 + 0.3 * (i as f64 / 100.0 * 25.0).sin())).collect());
        let mut a = x.clone();
        polish(&mut a, 1.0, 0.0, 0.5, 5.0);
        let far = (100..300).map(|i| (heard(&a, i as f64 / 100.0) - 60.0).abs()).fold(0.0, f64::max);
        assert!(far < 0.09, "{far}");
        assert!(a.bend.as_ref().map_or(0, |b| b.points.len()) < 40);
        let mut b = x.clone();
        polish(&mut b, 0.0, 1.0, 0.5, 1.0);
        assert!((0..400).all(|i| (heard(&b, i as f64 / 100.0) - heard(&x, i as f64 / 100.0)).abs() < 0.03));
        // vibrato to points sounds the same
        let v = Note { bend: Bend { vibrato: Some(Default::default()), ..Default::default() }.clean().map(Arc::new), ..n(0.0, 2.0, 60) };
        let mut w = v.clone();
        bake_vibrato(&mut w, 2.0);
        assert!(w.bend.as_ref().unwrap().vibrato.is_none());
        for i in 0..200 {
            let t = i as f64 / 100.0;
            assert!((v.bend.as_ref().unwrap().at(t, t / 2.0) - w.bend.as_ref().unwrap().at(t, 0.0)).abs() < 0.05, "{t}");
        }
    }

    #[test]
    fn lines_as_plain_steps() {
        let mut x = n(1.0, 4.0, 60);
        x.bend = bend::with_line(&x, vec![at(0.0, 0.0), at(4.0, 4.0)]);
        let ks = KeyScale::default();
        let s = steps(&x, None, 0.0, false, 2.0, &ks);
        assert_eq!(keys(&s), [60, 61, 62, 63, 64]);
        assert!(s.iter().all(|n| n.bend.is_none()) && (s.iter().map(|n| n.len).sum::<f64>() - 4.0).abs() < 1e-9);
        let major = KeyScale { scale: crate::dsp::notes::Scale::Major, ..ks };
        assert_eq!(keys(&steps(&x, None, 0.0, true, 2.0, &major)), [60, 62, 64]);
        assert_eq!(keys(&steps(&x, Some(1.0), 0.0, false, 2.0, &ks)), [61, 62, 63, 64]);
        assert_eq!(steps(&n(0.0, 1.0, 60), None, 0.1, true, 2.0, &ks).len(), 1);
        // no note shorter than asked, but the last
        let mut w = n(0.0, 4.0, 60);
        w.bend = bend::with_line(&w, (0..=64).map(|i| at(i as f64 / 16.0, if i % 9 == 0 { 3.0 } else { 0.0 })).collect());
        let s = steps(&w, None, 0.25, false, 2.0, &ks);
        assert!(s[..s.len() - 1].iter().all(|n| n.len >= 0.25 - 1e-9), "{:?}", s.iter().map(|n| n.len).collect::<Vec<_>>());
    }

    #[test]
    fn chords_are_voiced() {
        let c = || vec![n(0.0, 1.0, 60), n(0.0, 1.0, 64), n(0.0, 1.0, 67)];
        let mut v = c();
        voicing(&mut v, 1, &[], false, false);
        assert_eq!(keys(&v), [72, 64, 67]);
        let mut v = c();
        voicing(&mut v, 0, &[1], false, false);
        assert_eq!(keys(&v), [60, 52, 67]);
        // C to F with little movement: C F A
        let mut v = c();
        v.extend([n(1.0, 1.0, 65), n(1.0, 1.0, 69), n(1.0, 1.0, 72)]);
        voicing(&mut v, 0, &[], false, true);
        let mut f = keys(&v[3..]);
        f.sort();
        assert_eq!(f, [60, 65, 69]);
    }

    #[test]
    fn played_notes_settle() {
        // slid up to a little under D, held there
        let mut a = n(0.0, 4.0, 60);
        a.bend = bend::with_line(&a, vec![at(0.0, 0.0), at(0.5, 1.8), at(4.0, 1.8)]);
        let mut b = a.clone();
        settle(&mut b, &KeyScale::default(), 0.0);
        assert_eq!(b.key, 62);
        let p = |n: &Note, t: f64| n.pitch() + n.bend.as_ref().map_or(0.0, |b| b.at(t, 0.0));
        assert!((p(&b, 2.0) - 61.8).abs() < 1e-3 && (p(&b, 0.0) - 60.0).abs() < 1e-3);
        settle(&mut a, &KeyScale::default(), 1.0);
        assert!((p(&a, 2.0) - 62.0).abs() < 1e-3 && (p(&a, 0.0) - 60.2).abs() < 1e-3);
    }

    #[test]
    fn chords_glide() {
        let mut v = vec![n(0.0, 2.0, 60), n(0.0, 2.0, 64), n(0.0, 2.0, 67), n(2.0, 1.0, 65), n(2.0, 1.0, 72), n(5.0, 1.0, 60)];
        glide(&mut v, 0.5, 0.0, 0.25);
        let at = |i: usize, t: f64| v[i].pitch() + v[i].bend.as_ref().map_or(0.0, |b| b.at(t, 0.0));
        assert_eq!((at(0, 1.4), at(0, 1.75), at(0, 2.0)), (60.0, 62.5, 65.0));
        assert_eq!((at(1, 2.0), at(2, 2.0)), (72.0, 72.0));
        assert!(v[3].bend.is_none(), "a rest is not glided over");
    }

    #[test]
    fn just_chords() {
        let mut v = vec![n(0.0, 1.0, 60), n(0.0, 1.0, 64), n(0.0, 1.0, 67), n(0.0, 1.0, 70)];
        just(&mut v, 1, false, 1.0, &KeyScale::default());
        let c: Vec<i32> = v.iter().map(|n| ((n.pitch() - 60.0) * 100.0).round() as i32).collect();
        assert_eq!(c, [0, 386, 702, 969]);
        // over the key's root, half way
        let mut v = vec![n(0.0, 1.0, 64)];
        just(&mut v, 0, true, 0.5, &KeyScale::default());
        assert!((v[0].pitch() - 63.932).abs() < 0.001, "{}", v[0].pitch());
        // an octave up stays an octave
        assert!((just_interval(23.96, &JUST_5, true) - 24.0).abs() < 1e-9 && (just_interval(23.9, &JUST_5, false) - 24.0).abs() < 1e-9);
    }
}
