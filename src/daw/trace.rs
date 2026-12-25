//! Pitch tracing: a recorded voice as notes that carry its pitch line. Pitch every 10 ms;
//! a new note where the voice starts again, is hit again or settles on another pitch; what
//! is left of the movement becomes the note's curve.

use super::bend::{self, Bend, Point};
use super::project::{KeyScale, Note};
use super::transcribe::{velocities, Onsets, TNote};
use crate::dsp::pitch_detect::{analyze, frame_len, DetectSettings};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceOptions {
    /// 0..1: how clear and loud a sound must be to count as a pitch.
    pub strictness: f32,
    /// 0..1: how closely the curves follow the voice.
    pub detail: f32,
    /// Notes on the song's scale (their curves stay as they are).
    pub fit: bool,
}

impl Default for TraceOptions {
    fn default() -> Self {
        Self { strictness: 0.5, detail: 0.5, fit: false }
    }
}

/// Notes and the line they came from, in seconds from the sound's start.
#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub notes: Vec<Note>,
    /// Time and pitch; NaN where the line breaks off.
    pub line: Vec<(f64, f32)>,
}

const HOP_SECS: f64 = 0.01;

fn median(v: impl Iterator<Item = f32>) -> f32 {
    let mut v: Vec<f32> = v.collect();
    v.sort_by(f32::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// The pitch (semitones) every `hop` samples; None where there is none.
fn pitches(x: &[f32], sr: u32, hop: usize, st: &DetectSettings, sure: f32, progress: &AtomicU32, cancel: &AtomicBool) -> Option<Vec<Option<f32>>> {
    // in pieces, so that it can be stopped; each with a little of its neighbours
    const PIECE: usize = 1000;
    const PAD: usize = 16;
    let frames = x.len().div_ceil(hop);
    let mut out = Vec::with_capacity(frames);
    while out.len() < frames {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let at = out.len();
        let from = at.saturating_sub(PAD);
        let end = ((at + PIECE + PAD) * hop).min(x.len());
        let t = analyze(&x[from * hop..end], sr, st);
        let n = PIECE.min(frames - at);
        out.extend((at - from..at - from + n).map(|i| t.frames.get(i).filter(|f| f.confidence >= sure).and_then(|f| f.hz)));
        progress.store((900 * out.len() / frames) as u32, Ordering::Relaxed);
    }
    // The detector compares the first half of its frame with the same a period later: the
    // pitch it finds is that of a moment before the frame's middle.
    let early = frame_len(sr, st) as f32 / 4.0;
    let semis = |h: f32| 69.0 + 12.0 * (h / 440.0).log2();
    let get = |i: f32| out.get(i.max(0.0) as usize).copied().flatten();
    let at = |i: usize| {
        let near = i as f32 + early / hop as f32;
        let hz = get(near.round()).or_else(|| get(near.floor())).or_else(|| get(near.ceil()))?;
        let f = near - sr as f32 / hz * 0.5 / hop as f32;
        match (get(f.floor()), get(f.floor() + 1.0)) {
            (Some(a), Some(b)) => Some(semis(a) + (semis(b) - semis(a)) * f.fract()),
            (a, b) => if f.fract() < 0.5 { a } else { b }.map(semis),
        }
    };
    Some((0..out.len()).map(at).collect())
}

/// Trace `x` (one voice). None when cancelled.
pub fn trace(x: &[f32], sr: u32, o: &TraceOptions, progress: &AtomicU32, cancel: &AtomicBool) -> Option<Trace> {
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t.clamp(0.0, 1.0);
    let hop = ((sr as f64 * HOP_SECS).round() as usize).max(16);
    let secs = |i: usize| (i * hop) as f64 / sr as f64;
    let gate_db = mix(-55.0, -30.0, o.strictness);
    // (from B1 up: a lower limit needs longer frames, which flatten vibrato)
    let st = DetectSettings { hop, gate_db, threshold: mix(0.3, 0.05, o.strictness), min_hz: 60.0, max_hz: 2500.0, ..Default::default() };
    let mut p = pitches(x, sr, hop, &st, mix(0.5, 0.9, o.strictness), progress, cancel)?;
    // short gaps are bridged
    let mut last: Option<usize> = None;
    for i in 0..p.len() {
        if let Some(b) = p[i] {
            if let Some(j) = last.filter(|j| i - j > 1 && i - j <= 4) {
                let a = p[j].unwrap_or(b);
                for k in j + 1..i {
                    p[k] = Some(a + (b - a) * (k - j) as f32 / (i - j) as f32);
                }
            }
            last = Some(i);
        }
    }
    let onsets = Onsets::new(x, hop, p.len(), gate_db);
    let mut out = Trace::default();
    let mut heard = Vec::new();
    let mut i = 0;
    while i < p.len() {
        if p[i].is_none() {
            i += 1;
            continue;
        }
        let start = i;
        while i < p.len() && p[i].is_some() {
            i += 1;
        }
        let v: Vec<f32> = p[start..i].iter().flatten().copied().collect();
        if v.len() < 6 {
            continue;
        }
        out.line.extend(v.iter().enumerate().map(|(k, y)| (secs(start + k), *y)));
        out.line.push((secs(i), f32::NAN));
        for (a, b, pitch) in split(&v, |k| onsets.hit(start + k)) {
            let mut n = Note { start: secs(start + a), len: secs(b - a), vel: 100, ..Default::default() };
            n.set_pitch(pitch as f64);
            let cents = mix(30.0, 3.0, o.detail);
            let line: Vec<Point> = (a..=b.min(v.len() - 1)).map(|k| Point { t: secs(k - a), semis: v[k] - n.pitch() as f32, curve: 0.0 }).collect();
            if line.iter().any(|q| q.semis.abs() * 100.0 > cents) {
                n.bend = Bend { points: bend::simplify(&line, cents), ..Default::default() }.clean().map(Arc::new);
            }
            heard.push(TNote { start: n.start, end: n.start + n.len, key: n.key, vel: 100, program: -1, drum: false });
            out.notes.push(n);
        }
    }
    velocities(&mut heard, x, sr);
    for (n, h) in out.notes.iter_mut().zip(heard) {
        n.vel = h.vel;
    }
    Some(out)
}

/// One stretch of voice as notes: (from, to, pitch).
fn split(v: &[f32], hit: impl Fn(usize) -> bool) -> Vec<(usize, usize, f32)> {
    /// A pitch counts as settled after this many steps within `STEADY`.
    const HOLD: usize = 8;
    const STEADY: f32 = 0.5;
    const AWAY: f32 = 0.6;
    let smooth: Vec<f32> = (0..v.len()).map(|i| median(v[i.saturating_sub(6)..(i + 7).min(v.len())].iter().copied())).collect();
    let settled: Vec<bool> = (0..v.len())
        .map(|i| {
            let w = &smooth[i.min(v.len().saturating_sub(HOLD))..(i + HOLD).min(v.len())];
            w.iter().copied().fold(f32::MIN, f32::max) - w.iter().copied().fold(f32::MAX, f32::min) < STEADY
        })
        .collect();
    let pitch = |a: usize, b: usize| {
        let still = (a..b).filter(|&i| settled[i]).count();
        if still >= HOLD { median((a..b).filter(|&i| settled[i]).map(|i| v[i])) } else { median(v[a..b].iter().copied()) }
    };
    let mut out = Vec::new();
    let mut a = 0;
    // the settled pitch of the note so far
    let mut here: Option<f32> = None;
    let mut i = 0;
    while i < v.len() {
        if i >= a + 6 && i + 6 < v.len() && hit(i) {
            out.push((a, i, pitch(a, i)));
            (a, here) = (i, None);
        } else if settled[i] && i + HOLD <= v.len() {
            let to = median(smooth[i..i + HOLD].iter().copied());
            match here {
                Some(h) if (to - h).abs() > AWAY => {
                    // the border: halfway between both pitches
                    let cut = (a + 1..=i).rev().find(|&k| (v[k] - h).abs() < (v[k] - to).abs()).unwrap_or(i).max(a + 1);
                    out.push((a, cut, pitch(a, cut)));
                    (a, here) = (cut, Some(to));
                }
                None => here = Some(to),
                _ => {
                    // (a held note is where it was in the last second, not where it began)
                    let from = a.max(i.saturating_sub(100));
                    if (from..=i).filter(|&k| settled[k]).count() >= HOLD {
                        here = Some(pitch(from, i + 1));
                    }
                }
            }
        }
        i += 1;
    }
    out.push((a, v.len(), pitch(a, v.len())));
    out
}

impl Trace {
    /// The notes in beats (`beats`: from seconds after the sound's start), on the scale if
    /// `fit`.
    pub fn notes_in(&self, beats: &dyn Fn(f64) -> f64, ks: &KeyScale, fit: bool) -> Vec<Note> {
        let mut out = self.notes.clone();
        for n in &mut out {
            let (s, start) = (n.start, beats(n.start));
            n.len = (beats(s + n.len) - start).max(1.0 / 64.0);
            n.start = start;
            if let Some(b) = n.bend.as_mut().map(Arc::make_mut) {
                b.points.iter_mut().for_each(|p| p.t = beats(s + p.t) - start);
            }
            if fit {
                ks.set_row(n, ks.nearest(ks.row_of(n).round() as i32) as f64);
            }
        }
        out
    }
    pub fn line_in(&self, beats: &dyn Fn(f64) -> f64) -> Vec<(f64, f32)> {
        self.line.iter().map(|(t, p)| (beats(*t), *p)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn run(x: &[f32], o: TraceOptions) -> Trace {
        trace(x, SR, &o, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap()
    }

    /// A voice-like tone following `pitch(seconds)`.
    fn voice(secs: f64, pitch: impl Fn(f64) -> f64) -> Vec<f32> {
        let mut ph = 0.0f64;
        (0..(secs * SR as f64) as usize)
            .map(|i| {
                let t = i as f64 / SR as f64;
                ph += std::f64::consts::TAU * 440.0 * 2f64.powf((pitch(t) - 69.0) / 12.0) / SR as f64;
                let env = (t / 0.01).min(1.0) * ((secs - t) / 0.01).clamp(0.0, 1.0);
                (0.3 * env * (ph.sin() + 0.5 * (2.0 * ph).sin() + 0.25 * (3.0 * ph).sin())) as f32
            })
            .collect()
    }

    fn glide(t: f64) -> f64 {
        let wobble = |t: f64| 0.5 * (std::f64::consts::TAU * 5.5 * t).sin();
        match t {
            t if t < 1.0 => 60.0,
            t if t < 1.3 => 60.0 + 4.0 * (t - 1.0) / 0.3,
            t => 64.0 + wobble(t - 1.3),
        }
    }

    #[test]
    fn traces_a_gliding_voice() {
        let t = run(&voice(2.6, glide), TraceOptions { detail: 1.0, ..Default::default() });
        assert_eq!(t.notes.len(), 2, "{:?}", t.notes);
        assert!((t.notes[0].pitch() - 60.0).abs() < 0.1 && (t.notes[1].pitch() - 64.0).abs() < 0.2, "{:?}", t.notes);
        for n in &t.notes {
            for i in 5..=95 {
                let at = n.len * i as f64 / 100.0;
                let got = n.pitch() + n.bend.as_ref().map_or(0.0, |b| b.at(at, at));
                let off = got - glide(n.start + at);
                assert!(off.abs() < 0.1, "at {}: {off:+.3}", n.start + at);
            }
        }
        let points = |t: &Trace| t.notes.iter().map(|n| n.bend.as_ref().map_or(0, |b| b.points.len())).sum::<usize>();
        assert!(points(&run(&voice(2.6, glide), TraceOptions { detail: 0.0, ..Default::default() })) < points(&t));
    }

    #[test]
    fn silence_and_noise_make_no_notes() {
        assert!(run(&vec![0.0; 48_000], TraceOptions::default()).notes.is_empty());
        assert!(run(&[], TraceOptions::default()).notes.is_empty());
        let mut s = 1u32;
        let noise: Vec<f32> = (0..96_000)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (s >> 8) as f32 / (1 << 24) as f32 * 0.6 - 0.3
            })
            .collect();
        assert!(run(&noise, TraceOptions::default()).notes.is_empty());
    }

    /// Notes and curves land on the beats the sound is at, through a tempo change.
    #[test]
    fn trace_follows_the_tempo_map() {
        let mut p = super::super::project::Project { bpm: 120.0, ..Default::default() };
        p.tempo_map.points.push(super::super::tempo::TempoPoint { beat: 2.0, bpm: 60.0, ramp: false });
        let tempo = p.tempo();
        let t = run(&voice(2.6, glide), TraceOptions { detail: 1.0, ..Default::default() });
        let notes = t.notes_in(&|s| tempo.beat(s), &KeyScale::default(), false);
        // the border is during the glide, after the second (beat 2) where the tempo halves
        assert!((2.0..2.3).contains(&notes[1].start), "{}", notes[1].start);
        let b = notes[1].bend.as_ref().unwrap();
        for beat in [2.5, 3.0, 3.4] {
            let got = notes[1].pitch() + b.at(beat - notes[1].start, 0.0);
            assert!((got - glide(tempo.secs(beat))).abs() < 0.1, "at beat {beat}: {got}");
        }
        // onto a scale: the note moves, its curve doesn't
        let ks = KeyScale { scale: crate::dsp::notes::Scale::Major, root: 1, ..Default::default() };
        let fit = t.notes_in(&|s| tempo.beat(s), &ks, true);
        assert_eq!((fit[1].pitch(), &fit[1].bend), (63.0, &notes[1].bend));
    }

    #[test]
    fn trace_can_be_cancelled() {
        assert!(trace(&voice(1.0, |_| 60.0), SR, &TraceOptions::default(), &AtomicU32::new(0), &AtomicBool::new(true)).is_none());
    }
}
