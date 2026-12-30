//! Notes as an oscillator: a sound started again hundreds of times a second is heard as a pitch.
//! The note tool writes the pulses as notes, the sampler makes them while it plays (`Osc`), and
//! the video asks here where they are.

use super::notefn::NoteFn;
use super::noteshape::MAX_NOTES;
use super::project::{note_bend, slide_way, Note};
use super::tempo::Tempo;
use serde::{Deserialize, Serialize};

/// The fastest pulses, in Hz.
pub const MOST_HZ: f64 = 20_000.0;
/// Pulses a second that a picture can still follow.
pub const SEEN_HZ: f64 = 60.0;

/// The sampler's switch: each held note starts the sample again once per wave of its pitch.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Osc {
    pub on: bool,
    /// Octaves between the note and the pulses.
    pub octave: i32,
    /// How much of each wave sounds, 0..1.
    pub length: f64,
}

impl Default for Osc {
    fn default() -> Self {
        Self { on: false, octave: 0, length: 1.0 }
    }
}

impl Osc {
    pub fn semis(&self) -> f64 {
        self.octave.clamp(-6, 6) as f64 * 12.0
    }
    pub fn share(&self) -> f64 {
        if self.length.is_finite() { self.length.clamp(0.01, 1.0) } else { 1.0 }
    }
}

/// Where a clip's beats are in time: `zero` is the song's beat at beat 0 of its notes.
#[derive(Clone, Copy)]
pub struct Clock<'a> {
    pub tempo: &'a Tempo,
    pub zero: f64,
}

impl Clock<'_> {
    // (a clip cut from the left can have notes before the song starts)
    fn secs(&self, beat: f64) -> f64 {
        let b = self.zero + beat;
        if b < 0.0 { b * 60.0 / self.tempo.bpm(0.0) } else { self.tempo.secs(b) }
    }
    fn beat(&self, secs: f64) -> f64 {
        (if secs < 0.0 { secs * self.tempo.bpm(0.0) / 60.0 } else { self.tempo.beat(secs) }) - self.zero
    }
}

fn hz(pitch: f64, a4: f64) -> f64 {
    (a4 * ((pitch - 69.0) / 12.0).exp2()).clamp(0.01, MOST_HZ)
}

/// Where the waves of `n` begin, in beats from its start, and where the last whole one ends.
/// `slides`: the clip's slide notes; `shift`: semitones on top of the pitch. None: more than `most`.
pub fn waves(n: &Note, slides: &[Note], shift: f64, a4: f64, clock: Clock, most: usize) -> Option<Vec<f64>> {
    let from = clock.secs(n.start);
    let wave = |t: f64, secs: f64| 1.0 / hz(n.key as f64 + note_bend(slides, n, n.start + t, secs) + shift, a4);
    let (mut t, mut secs) = (0.0, 0.0);
    let mut out = vec![0.0];
    loop {
        // as long as the pitch in its middle says
        let half = secs + wave(t, secs) * 0.5;
        secs += wave(clock.beat(from + half) - n.start, half);
        let next = clock.beat(from + secs) - n.start;
        // (nothing gets stuck on odd numbers)
        if !(next > t && next <= n.len + 1e-9) {
            return Some(out);
        }
        if out.len() > most {
            return None;
        }
        out.push(next.min(n.len));
        t = next;
    }
}

/// The note tool: every note (the selected ones, if some are) as pulses. Also says how many
/// notes stayed as they were, as there is no room for theirs.
pub fn write(p: &[f32], notes: &[Note], clock: Clock) -> (Vec<Note>, usize) {
    let p = |i: usize| p.get(i).copied().filter(|v| v.is_finite()).unwrap_or(NoteFn::Oscillator.params()[i].default) as f64;
    let (shift, a4, share) = (p(0).round().clamp(-6.0, 6.0) * 12.0, p(1).clamp(300.0, 600.0), (p(2) / 100.0).clamp(0.01, 1.0));
    let any = notes.iter().any(|n| n.selected);
    let slides: Vec<Note> = notes.iter().filter(|n| n.slide && !n.mute).cloned().collect();
    let reach = |s: &Note, n: &Note| s.start >= n.start && s.start < n.start + n.len;
    let (mut out, mut stay, mut mine) = (Vec::new(), Vec::new(), Vec::new());
    let (mut left, mut count) = (0, notes.len());
    for n in notes {
        if n.mute || (any && !n.selected) {
            stay.push(n.clone());
            continue;
        }
        if n.slide {
            mine.push(n.clone());
            continue;
        }
        let near: Vec<Note> = slides.iter().filter(|s| reach(s, n)).cloned().collect();
        let Some(mut at) = waves(n, &near, shift, a4, clock, MAX_NOTES.saturating_sub(count)) else {
            stay.push(n.clone());
            left += 1;
            continue;
        };
        if at.len() == 1 {
            // not even one whole wave
            at.push(n.len);
        }
        count += at.len() - 1;
        for w in at.windows(2) {
            // (never past the next one's start, which would end that one)
            let len = ((w[1] - w[0]) * share).min(w[1] - w[0] - 1e-9).max(1e-9);
            let mut x = if n.bend.is_some() { n.part(w[0], len) } else { Note { start: n.start + w[0], len, ..n.clone() } };
            if let Some(b) = x.bend.take() {
                let mut b = (*b).clone();
                b.points.clear();
                b.vibrato = None;
                b.made.clear();
                x.bend = b.clean().map(std::sync::Arc::new);
            }
            if !near.is_empty() {
                x.vel = (n.vel as f64 + slide_way(&near, n, n.start + w[0], |s| s.vel as f64 - n.vel as f64)).round().clamp(1.0, 127.0) as u8;
            }
            out.push(x);
        }
    }
    // a slide is in the pulses now, unless another note still needs it
    mine.retain(|s| stay.iter().any(|n| !n.slide && !n.mute && reach(s, n)));
    out.extend(mine);
    out.extend(stay);
    (out, left)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::bend::{Bend, Point};
    use crate::daw::tempo::{TempoMap, TempoPoint};
    use std::sync::Arc;

    fn n(start: f64, len: f64, key: u8) -> Note {
        Note { start, len, key, vel: 100, ..Default::default() }
    }
    fn run(p: &[f32], notes: &[Note]) -> (Vec<Note>, usize) {
        // two beats a second
        write(p, notes, Clock { tempo: &Tempo::new(120.0, 4, &TempoMap::default()), zero: 0.0 })
    }

    #[test]
    fn a_wave_of_the_pitch() {
        let (x, left) = run(&[], &[n(1.0, 2.0, 69)]);
        assert_eq!((x.len(), left), (440, 0));
        for (i, p) in x.iter().enumerate() {
            assert!((p.start - 1.0 - i as f64 / 220.0).abs() < 1e-6 && p.key == 69 && p.vel == 100);
        }
        assert!(x.windows(2).all(|w| w[0].start + w[0].len <= w[1].start), "one ends before the next starts");
        assert_eq!(run(&[1.0], &[n(0.0, 2.0, 69)]).0.len(), 880);
        assert_eq!(run(&[0.0, 432.0], &[n(0.0, 2.0, 69)]).0.len(), 432);
        let short = run(&[0.0, 440.0, 10.0], &[n(0.0, 2.0, 69)]).0;
        assert!(short.iter().all(|p| (p.len - 0.1 / 220.0).abs() < 1e-7));
        // shorter than a wave: still heard
        let x = run(&[-6.0], &[n(0.0, 0.1, 48)]).0;
        assert!(x.len() == 1 && (x[0].len - 0.1).abs() < 1e-6);
    }

    #[test]
    fn pulses_follow_the_pitch() {
        // an octave up along a slide, louder on the way
        let mut s = n(2.0, 2.0, 81);
        (s.slide, s.vel) = (true, 50);
        let x = run(&[], &[n(0.0, 6.0, 69), s.clone()]).0;
        assert!(x.iter().all(|p| !p.slide && p.key == 69 && p.bend.is_none()), "the slide is in the pulses");
        let hz = |a: f64, b: f64| x.iter().filter(|p| (a..b).contains(&p.start)).count() as f64 / ((b - a) * 0.5);
        assert!((hz(0.0, 2.0) - 440.0).abs() < 2.0 && (hz(4.0, 6.0) - 880.0).abs() < 2.0);
        // (an even glide in pitch: 440 / ln 2 waves in its second)
        assert!((hz(2.0, 4.0) - 440.0 / 2f64.ln()).abs() < 2.0, "{}", hz(2.0, 4.0));
        assert!(x[0].vel == 100 && x.last().unwrap().vel == 50);
        assert!(x.iter().any(|p| p.start > 2.9 && p.start < 3.1 && (74..77).contains(&p.vel)));
        // a slide that another note needs stays
        let (mut a, mut sel) = (n(0.0, 6.0, 60), n(0.0, 6.0, 69));
        (a.selected, sel.selected, s.selected) = (false, true, true);
        let x = run(&[], &[a, sel, s]).0;
        assert_eq!(x.iter().filter(|p| p.slide).count(), 1);
        assert!(x.iter().any(|p| p.key == 60 && p.len == 6.0));
        // a drawn line does the same, and pan stays on the pulses
        let mut b = n(0.0, 2.0, 69);
        let pt = |t: f64, semis: f32| Point { t, semis, curve: 0.0 };
        b.bend = Some(Arc::new(Bend { points: vec![pt(0.0, 12.0), pt(2.0, 12.0)], pan: vec![pt(0.0, -0.5), pt(2.0, -0.5)], ..Default::default() }));
        let x = run(&[], &[b]).0;
        assert_eq!(x.len(), 880);
        assert!(x.iter().all(|p| p.bend.as_ref().is_some_and(|b| b.points.is_empty() && !b.pan.is_empty())));
    }

    #[test]
    fn tempo_and_room() {
        // the tempo doubles at beat 4 (of the song; the clip starts at 2): the pitch stays
        let map = TempoMap { points: vec![TempoPoint { beat: 4.0, bpm: 240.0, ramp: false }], ..Default::default() };
        let tempo = Tempo::new(120.0, 4, &map);
        let x = write(&[], &[n(0.0, 4.0, 69)], Clock { tempo: &tempo, zero: 2.0 }).0;
        assert!((x.len() as i64 - 660).abs() <= 1, "{}", x.len());
        assert!((x.iter().filter(|p| p.start < 2.0).count() as i64 - 440).abs() <= 1);
        // before the song's start
        assert!(!write(&[], &[n(0.0, 1.0, 69)], Clock { tempo: &tempo, zero: -3.0 }).0.is_empty());
        // too many: the note stays, and the slide it needs
        let mut s = n(1.0, 1.0, 72);
        s.slide = true;
        let (x, left) = run(&[6.0], &[n(0.0, 1.0, 60), n(0.0, 4000.0, 100), s]);
        assert!(left == 1 && x.len() <= MAX_NOTES && x.iter().any(|p| p.len == 4000.0) && x.iter().any(|p| p.slide));
        // muted notes stay, odd ones do no harm
        let mut m = n(0.0, 1.0, 60);
        m.mute = true;
        assert_eq!(run(&[], &[m]).0.len(), 1);
        for w in [f64::NAN, 0.0, -1.0] {
            run(&[f32::NAN, f32::INFINITY, -5.0], &[n(0.0, w, 60)]);
        }
    }
}
