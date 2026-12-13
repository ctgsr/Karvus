//! Note tools for the piano roll: a table of functions with parameters (like the effect
//! tables), applied to the selected notes (or all). The piano roll previews them live.

use super::project::Note;
use crate::dsp::effects::{choice, lin, toggle, ParamDesc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteFn {
    Quantize,
    Humanize,
    Strum,
    Flam,
    Arpeggiate,
    Chop,
    Velocity,
    Length,
    Reverse,
    Mirror,
}

impl NoteFn {
    pub const ALL: [NoteFn; 10] = [Self::Quantize, Self::Humanize, Self::Strum, Self::Flam, Self::Arpeggiate, Self::Chop, Self::Velocity, Self::Length, Self::Reverse, Self::Mirror];

    pub fn name(self) -> &'static str {
        match self {
            Self::Quantize => "Quantize",
            Self::Humanize => "Humanize",
            Self::Strum => "Strum",
            Self::Flam => "Flam",
            Self::Arpeggiate => "Arpeggiate",
            Self::Chop => "Chop",
            Self::Velocity => "Velocity",
            Self::Length => "Length (staccato / legato)",
            Self::Reverse => "Reverse",
            Self::Mirror => "Mirror pitches",
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            Self::Quantize => "Pull note starts (and ends) toward the grid, with swing on every other step",
            Self::Humanize => "Small random shifts of timing, length and velocity (the same every time for the same seed)",
            Self::Strum => "Spread each chord's notes in time, like a strummed guitar",
            Self::Flam => "Add a quieter grace note just before each note",
            Self::Arpeggiate => "Turn held chords into arpeggios on a grid",
            Self::Chop => "Cut every note into repeats: stutters and retriggers",
            Self::Velocity => "Set, scale, or ramp velocities across the selection (crescendo / diminuendo)",
            Self::Length => "Scale note lengths (staccato), or stretch them up to the next note (legato)",
            Self::Reverse => "Play the notes backwards in time",
            Self::Mirror => "Flip pitches upside down around a centre key",
        }
    }

    pub fn params(self) -> &'static [ParamDesc] {
        match self {
            Self::Quantize => {
                const P: &[ParamDesc] = &[lin("Strength", 0.0, 100.0, 100.0, "%"), lin("Swing", 0.0, 100.0, 0.0, "%"), toggle("Ends too", false)];
                P
            }
            Self::Humanize => {
                const P: &[ParamDesc] = &[lin("Timing", 0.0, 50.0, 10.0, "ms"), lin("Length", 0.0, 50.0, 10.0, "%"), lin("Velocity", 0.0, 40.0, 10.0, ""), lin("Seed", 1.0, 99.0, 1.0, "")];
                P
            }
            Self::Strum => {
                const P: &[ParamDesc] = &[lin("Time", 1.0, 200.0, 30.0, "ms"), choice("Direction", &["Up", "Down", "Alternate"], 0.0), lin("Curve", -1.0, 1.0, 0.0, ""), toggle("Keep ends", true)];
                P
            }
            Self::Flam => {
                const P: &[ParamDesc] = &[lin("Before", 5.0, 120.0, 30.0, "ms"), lin("Velocity", 10.0, 100.0, 60.0, "%")];
                P
            }
            Self::Arpeggiate => {
                const P: &[ParamDesc] = &[choice("Rate", &["1/4", "1/8", "1/8T", "1/16", "1/16T", "1/32"], 3.0), choice("Pattern", &["Up", "Down", "Up and down", "Random", "As played"], 0.0), lin("Gate", 10.0, 100.0, 90.0, "%"), lin("Octaves", 1.0, 4.0, 1.0, "")];
                P
            }
            Self::Chop => {
                const P: &[ParamDesc] = &[choice("Rate", &["1/4", "1/8", "1/8T", "1/16", "1/16T", "1/32", "1/64"], 3.0), lin("Gate", 10.0, 100.0, 80.0, "%"), lin("Fade", -100.0, 100.0, 0.0, "%")];
                P
            }
            Self::Velocity => {
                const P: &[ParamDesc] = &[choice("Mode", &["Set", "Scale", "Ramp"], 2.0), lin("Value / from", 1.0, 127.0, 40.0, ""), lin("To", 1.0, 127.0, 120.0, ""), lin("Curve", -1.0, 1.0, 0.0, "")];
                P
            }
            Self::Length => {
                const P: &[ParamDesc] = &[choice("Mode", &["Scale", "Legato"], 0.0), lin("Amount", 5.0, 400.0, 50.0, "%")];
                P
            }
            Self::Reverse => &[],
            Self::Mirror => {
                const P: &[ParamDesc] = &[toggle("Around the middle", true), lin("Centre key", 0.0, 127.0, 60.0, "")];
                P
            }
        }
    }

    pub fn defaults(self) -> Vec<f32> {
        self.params().iter().map(|p| p.default).collect()
    }
}

/// Beats per step of a rate choice.
fn rate(i: f32) -> f64 {
    [1.0, 0.5, 1.0 / 3.0, 0.25, 1.0 / 6.0, 0.125, 0.0625][(i.round() as usize).min(6)]
}

/// A deterministic random number in -1..1.
fn rnd(seed: u64, i: u64) -> f64 {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ i.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 29;
    (x >> 11) as f64 / (1u64 << 52) as f64 - 1.0
}

/// A curve over 0..1: 0 straight, + eases in (slow start), - eases out.
fn curve(t: f64, c: f64) -> f64 {
    if c.abs() < 1e-6 {
        t
    } else {
        t.clamp(0.0, 1.0).powf(2f64.powf(c * 2.0))
    }
}

/// Apply `f` to the notes where `mask` is true (all of them when none is); returns the new
/// list (notes may be added or removed). `grid` is the piano roll snap in beats; `bps` the
/// beats per second (for ms values).
pub fn apply(f: NoteFn, p: &[f32], notes: &[Note], grid: f64, bps: f64) -> Vec<Note> {
    let p = |i: usize| p.get(i).copied().unwrap_or_else(|| f.params()[i].default) as f64;
    let any = notes.iter().any(|n| n.selected);
    let (mut work, keep): (Vec<Note>, Vec<Note>) = notes.iter().copied().partition(|n| !any || n.selected);
    let ms = |v: f64| v / 1000.0 * bps;
    let grid = if grid > 0.0 { grid } else { 0.25 };
    match f {
        NoteFn::Quantize => {
            let (strength, swing, ends) = (p(0) / 100.0, p(1) / 100.0, p(2) > 0.5);
            let q = |b: f64| {
                let k = (b / grid).round();
                // every other step moves later by up to half a step
                k * grid + if (k as i64).rem_euclid(2) == 1 { swing * grid * 0.5 } else { 0.0 }
            };
            for n in work.iter_mut() {
                let end = n.start + n.len;
                n.start = (n.start + (q(n.start) - n.start) * strength).max(0.0);
                n.len = if ends { ((end + (q(end) - end) * strength) - n.start).max(grid * 0.25) } else { (end - n.start).max(1.0 / 64.0) };
            }
        }
        NoteFn::Humanize => {
            let seed = p(3) as u64;
            for (i, n) in work.iter_mut().enumerate() {
                let i = i as u64 * 3;
                n.start = (n.start + rnd(seed, i) * ms(p(0))).max(0.0);
                n.len = (n.len * (1.0 + rnd(seed, i + 1) * p(1) / 100.0)).max(1.0 / 64.0);
                n.vel = (n.vel as f64 + rnd(seed, i + 2) * p(2)).round().clamp(1.0, 127.0) as u8;
            }
        }
        NoteFn::Strum => {
            let (time, dir, c, keep_ends) = (ms(p(0)), p(1).round() as usize, p(2), p(3) > 0.5);
            // chords: notes starting together (within a 64th)
            work.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
            let mut i = 0;
            let mut chord = 0;
            while i < work.len() {
                let mut j = i + 1;
                while j < work.len() && work[j].start - work[i].start < 1.0 / 64.0 {
                    j += 1;
                }
                let n = j - i;
                let down = dir == 1 || (dir == 2 && chord % 2 == 1);
                for k in 0..n {
                    let pos = if down { n - 1 - k } else { k };
                    let t = if n > 1 { curve(pos as f64 / (n - 1) as f64, c) } else { 0.0 };
                    let note = &mut work[i + k];
                    let end = note.start + note.len;
                    note.start += t * time;
                    note.len = if keep_ends { (end - note.start).max(1.0 / 64.0) } else { note.len };
                }
                chord += 1;
                i = j;
            }
        }
        NoteFn::Flam => {
            let (before, vel) = (ms(p(0)), p(1) / 100.0);
            let graces: Vec<Note> = work.iter().map(|n| Note { start: (n.start - before).max(0.0), len: before.min(n.len), vel: ((n.vel as f64 * vel).round() as u8).max(1), ..*n }).collect();
            work.extend(graces);
        }
        NoteFn::Arpeggiate => {
            let (step, pat, gate, octaves) = (rate(p(0) as f32), p(1).round() as usize, p(2) / 100.0, p(3).round().max(1.0) as i32);
            let mut out = Vec::new();
            if let (Some(start), Some(end)) = (work.iter().map(|n| n.start).reduce(f64::min), work.iter().map(|n| n.start + n.len).reduce(f64::max)) {
                let mut k = (start / step + 1e-9).floor() as i64;
                let mut idx = 0u64;
                while (k as f64) * step < end - 1e-9 {
                    let t0 = k as f64 * step;
                    let mut held: Vec<&Note> = work.iter().filter(|n| n.start < t0 + step - 1e-9 && n.start + n.len > t0 + 1e-9).collect();
                    if !held.is_empty() {
                        if pat != 4 {
                            held.sort_by_key(|n| n.key);
                        }
                        // the held notes over the octaves
                        let seq: Vec<(u8, u8)> = (0..octaves).flat_map(|o| held.iter().map(move |n| ((n.key as i32 + 12 * o).clamp(0, 127) as u8, n.vel))).collect();
                        let m = seq.len();
                        let i = match pat {
                            1 => m - 1 - (idx as usize % m),
                            2 if m > 1 => {
                                let period = 2 * m - 2;
                                let i = idx as usize % period;
                                if i < m { i } else { period - i }
                            }
                            3 => ((rnd(7, idx) + 1.0) * 0.5 * m as f64) as usize % m,
                            _ => idx as usize % m,
                        };
                        let (key, vel) = seq[i];
                        let base = held[0];
                        out.push(Note { start: t0.max(start), len: step * gate, key, vel, selected: base.selected, slide: false, ..Default::default() });
                        idx += 1;
                    }
                    k += 1;
                }
            }
            work = out;
        }
        NoteFn::Chop => {
            let (step, gate, fade) = (rate(p(0) as f32), p(1) / 100.0, p(2) / 100.0);
            let mut out = Vec::new();
            for n in &work {
                let count = ((n.len / step) - 1e-9).ceil().max(1.0) as usize;
                for i in 0..count {
                    let s = n.start + i as f64 * step;
                    let len = (step * gate).min(n.start + n.len - s);
                    if len <= 1e-6 {
                        continue;
                    }
                    // fade > 0: louder towards the end, < 0: dies away
                    let t = if count > 1 { i as f64 / (count - 1) as f64 } else { 0.0 };
                    let g = if fade >= 0.0 { 1.0 - fade * (1.0 - t) } else { 1.0 + fade * t };
                    out.push(Note { start: s, len, vel: ((n.vel as f64 * g).round() as u8).max(1), ..*n });
                }
            }
            work = out;
        }
        NoteFn::Velocity => {
            let (mode, a, b, c) = (p(0).round() as usize, p(1), p(2), p(3));
            let (t0, t1) = (work.iter().map(|n| n.start).fold(f64::MAX, f64::min), work.iter().map(|n| n.start).fold(f64::MIN, f64::max));
            for n in work.iter_mut() {
                let v = match mode {
                    0 => a,
                    1 => n.vel as f64 * a / 64.0,
                    _ => {
                        let t = if t1 > t0 { (n.start - t0) / (t1 - t0) } else { 0.0 };
                        a + (b - a) * curve(t, c)
                    }
                };
                n.vel = v.round().clamp(1.0, 127.0) as u8;
            }
        }
        NoteFn::Length => {
            let (legato, amt) = (p(0) > 0.5, p(1) / 100.0);
            let starts: Vec<f64> = work.iter().map(|n| n.start).collect();
            for n in work.iter_mut() {
                if legato {
                    if let Some(next) = starts.iter().copied().filter(|s| *s > n.start + 1e-9).reduce(f64::min) {
                        n.len = ((next - n.start) * amt.min(1.0)).max(1.0 / 64.0);
                    }
                } else {
                    n.len = (n.len * amt).max(1.0 / 64.0);
                }
            }
        }
        NoteFn::Reverse => {
            let (t0, t1) = (work.iter().map(|n| n.start).fold(f64::MAX, f64::min), work.iter().map(|n| n.start + n.len).fold(f64::MIN, f64::max));
            for n in work.iter_mut() {
                n.start = t0 + (t1 - (n.start + n.len));
            }
        }
        NoteFn::Mirror => {
            let centre = if p(0) > 0.5 {
                let (lo, hi) = work.iter().fold((127u8, 0u8), |(lo, hi), n| (lo.min(n.key), hi.max(n.key)));
                (lo as f64 + hi as f64) / 2.0
            } else {
                p(1)
            };
            for n in work.iter_mut() {
                n.key = (2.0 * centre - n.key as f64).round().clamp(0.0, 127.0) as u8;
            }
        }
    }
    let mut all = keep;
    all.extend(work);
    all.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(start: f64, len: f64, key: u8) -> Note {
        Note { start, len, key, vel: 100, selected: false, slide: false, ..Default::default() }
    }
    fn starts(v: &[Note]) -> Vec<(f64, u8)> {
        v.iter().map(|n| ((n.start * 1000.0).round() / 1000.0, n.key)).collect()
    }

    #[test]
    fn note_tools() {
        let f = |k: NoteFn, p: &[f32], notes: &[Note]| apply(k, p, notes, 0.25, 2.0);
        // quantize: full strength, then swing pushes the off-step later
        let q = f(NoteFn::Quantize, &[100.0, 0.0, 0.0], &[n(0.06, 0.2, 60), n(0.27, 0.2, 62)]);
        assert_eq!(starts(&q), vec![(0.0, 60), (0.25, 62)]);
        let q = f(NoteFn::Quantize, &[100.0, 100.0, 0.0], &[n(0.26, 0.2, 62)]);
        assert_eq!(starts(&q), vec![(0.375, 62)]);
        let q = f(NoteFn::Quantize, &[50.0, 0.0, 0.0], &[n(0.1, 0.2, 60)]);
        assert_eq!(starts(&q), vec![(0.05, 60)]);
        // strum up: 30 ms at 2 beats/s = 0.06 beats over the chord, lowest first
        let chord = [n(1.0, 1.0, 60), n(1.0, 1.0, 64), n(1.0, 1.0, 67)];
        assert_eq!(starts(&f(NoteFn::Strum, &[30.0, 0.0, 0.0, 1.0], &chord)), vec![(1.0, 60), (1.03, 64), (1.06, 67)]);
        assert_eq!(starts(&f(NoteFn::Strum, &[30.0, 1.0, 0.0, 1.0], &chord)), vec![(1.0, 67), (1.03, 64), (1.06, 60)]);
        // arpeggiate a held chord in 16ths, up and down
        let a = f(NoteFn::Arpeggiate, &[3.0, 2.0, 90.0, 1.0], &chord);
        assert_eq!(a.iter().map(|n| n.key).collect::<Vec<_>>(), vec![60, 64, 67, 64]);
        // chop: a beat into 16ths that die away
        let c = f(NoteFn::Chop, &[3.0, 50.0, -100.0], &[n(0.0, 1.0, 60)]);
        assert_eq!(c.len(), 4);
        assert!(c[0].vel > c[3].vel && c.iter().all(|n| (n.len - 0.125).abs() < 1e-9));
        // flam adds a quiet grace note before
        let fl = f(NoteFn::Flam, &[30.0, 50.0], &[n(1.0, 0.5, 60)]);
        assert_eq!((starts(&fl), fl[0].vel), (vec![(0.94, 60), (1.0, 60)], 50));
        // velocity ramp (crescendo)
        let v = f(NoteFn::Velocity, &[2.0, 20.0, 120.0, 0.0], &[n(0.0, 0.1, 60), n(1.0, 0.1, 60), n(2.0, 0.1, 60)]);
        assert_eq!(v.iter().map(|n| n.vel).collect::<Vec<_>>(), vec![20, 70, 120]);
        // reverse and mirror
        assert_eq!(starts(&f(NoteFn::Reverse, &[], &[n(0.0, 1.0, 60), n(1.0, 0.5, 62)])), vec![(0.0, 62), (0.5, 60)]);
        assert_eq!(f(NoteFn::Mirror, &[1.0, 60.0], &[n(0.0, 1.0, 60), n(1.0, 1.0, 67)]).iter().map(|n| n.key).collect::<Vec<_>>(), vec![67, 60]);
        // only the selection changes
        let mut sel = [n(0.06, 0.2, 60), n(0.06, 0.2, 62)];
        sel[1].selected = true;
        assert_eq!(starts(&f(NoteFn::Quantize, &[100.0, 0.0, 0.0], &sel)), vec![(0.0, 62), (0.06, 60)]);
        // humanize is repeatable
        let h1 = f(NoteFn::Humanize, &[20.0, 10.0, 10.0, 3.0], &chord);
        assert_eq!(h1, f(NoteFn::Humanize, &[20.0, 10.0, 10.0, 3.0], &chord));
        assert_ne!(h1, chord.to_vec());
    }
}
