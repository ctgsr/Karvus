//! Per-voice playback shaping for the sampler, shared by the audio engine and the video:
//! syllables (named parts of the sample a note can pick), a vinyl-style vibrato, and a
//! scratch curve (playback rate over the note's time, negative = backwards).
//! Both are evaluated from the note's own time, so audio and video agree exactly.

use serde::{Deserialize, Serialize};

/// A part of the sample, as fractions (0..1) of the whole sample.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Syllable {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// `syllables` from marker positions (fractions, any order): the parts between
/// 0, the markers and 1, keeping the texts of the old parts by position.
pub fn split_at(markers: &[f64], old: &[Syllable]) -> Vec<Syllable> {
    let mut m: Vec<f64> = markers.iter().copied().filter(|x| *x > 1e-6 && *x < 1.0 - 1e-6).collect();
    m.sort_by(|a, b| a.total_cmp(b));
    m.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    let mut edges = vec![0.0];
    edges.extend(m);
    edges.push(1.0);
    edges.windows(2).enumerate().map(|(i, w)| Syllable { start: w[0], end: w[1], text: old.get(i).map(|s| s.text.clone()).unwrap_or_default() }).collect()
}

/// Syllable boundaries found from the loudness of `x`: a new syllable starts where the level
/// rises sharply after a dip, at least `min_gap` seconds after the last one. `sens` 0..1.
pub fn detect_syllables(x: &[f32], sr: u32, sens: f64, min_gap: f64) -> Vec<f64> {
    let hop = (sr as usize / 200).max(1); // 5 ms
    if x.len() < hop * 8 {
        return Vec::new();
    }
    let env: Vec<f64> = x.chunks(hop).map(|c| (c.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / c.len() as f64).sqrt()).collect();
    let peak = env.iter().cloned().fold(1e-9, f64::max);
    let db: Vec<f64> = env.iter().map(|e| 20.0 * (e / peak).max(1e-5).log10()).collect();
    // smoothed level and a slower reference
    let smooth = |v: &[f64], k: usize| -> Vec<f64> {
        (0..v.len()).map(|i| {
            let (a, b) = (i.saturating_sub(k), (i + k + 1).min(v.len()));
            v[a..b].iter().sum::<f64>() / (b - a) as f64
        }).collect()
    };
    let fast = smooth(&db, 1);
    // the reference only looks back, so the silence after a word doesn't count as a rise
    let slow: Vec<f64> = (0..db.len()).map(|i| {
        let a = i.saturating_sub(12);
        db[a..=i].iter().sum::<f64>() / (i - a + 1) as f64
    }).collect();
    let rise = 3.0 + (1.0 - sens.clamp(0.0, 1.0)) * 9.0; // dB above the reference
    let floor = -50.0 + sens.clamp(0.0, 1.0) * 10.0;
    let gap = (min_gap * sr as f64 / hop as f64).max(1.0) as usize;
    let mut out = Vec::new();
    let mut last: Option<usize> = None;
    let mut armed = true;
    for i in 1..fast.len() {
        let up = fast[i] - slow[i];
        if armed && up > rise && fast[i] > floor && fast[i] > fast[i - 1] && last.is_none_or(|l| i - l >= gap) {
            // back up to where the rise began
            let mut j = i;
            while j > 0 && fast[j - 1] < fast[j] - 0.5 && i - j < 8 {
                j -= 1;
            }
            if j > 2 {
                out.push((j * hop) as f64 / x.len() as f64);
            }
            last = Some(i);
            armed = false;
        }
        if up < rise * 0.3 {
            armed = true;
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    #[default]
    Sine,
    Triangle,
    SawUp,
    SawDown,
    Square,
}

impl Shape {
    pub const ALL: [Shape; 5] = [Shape::Sine, Shape::Triangle, Shape::SawUp, Shape::SawDown, Shape::Square];
    pub fn label(self) -> &'static str {
        match self {
            Shape::Sine => "Sine",
            Shape::Triangle => "Triangle",
            Shape::SawUp => "Saw up",
            Shape::SawDown => "Saw down",
            Shape::Square => "Square",
        }
    }
    /// -1..1 at phase `p` (0..1).
    pub fn at(self, p: f64) -> f64 {
        let p = p.rem_euclid(1.0);
        match self {
            Shape::Sine => (std::f64::consts::TAU * p).sin(),
            Shape::Triangle => {
                if p < 0.25 {
                    4.0 * p
                } else if p < 0.75 {
                    2.0 - 4.0 * p
                } else {
                    4.0 * p - 4.0
                }
            }
            Shape::SawUp => 2.0 * p - 1.0,
            Shape::SawDown => 1.0 - 2.0 * p,
            Shape::Square => {
                if p < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
        }
    }
}

/// Vibrato like a wobbling turntable: the playback speed swings by `depth` cents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vibrato {
    pub on: bool,
    pub depth_cents: f64,
    pub rate_hz: f64,
    /// Cycles locked to the tempo: beats per cycle (0 = use `rate_hz`).
    pub sync_beats: f64,
    pub shape: Shape,
    /// Start phase, 0..1.
    pub phase: f64,
    /// The vibrato fades in over this long after the note starts.
    pub delay_ms: f64,
}

impl Default for Vibrato {
    fn default() -> Self {
        Self { on: false, depth_cents: 50.0, rate_hz: 5.5, sync_beats: 0.0, shape: Shape::Sine, phase: 0.0, delay_ms: 0.0 }
    }
}

pub const SYNC_DIVISIONS: &[(f64, &str)] = &[(0.0, "Free (Hz)"), (4.0, "1 bar"), (2.0, "1/2"), (1.0, "1/4"), (0.5, "1/8"), (0.25, "1/16"), (0.125, "1/32"), (2.0 / 3.0, "1/4 T"), (1.0 / 3.0, "1/8 T"), (0.75, "1/8 dotted")];

impl Vibrato {
    pub fn active(&self) -> bool {
        self.on && self.depth_cents != 0.0
    }
    /// The LFO (-1..1, faded in) `t` seconds into the note, at `spb` seconds per beat.
    pub fn lfo(&self, t: f64, spb: f64) -> f64 {
        if !self.active() || t < 0.0 {
            return 0.0;
        }
        let cycles = if self.sync_beats > 0.0 { t / (self.sync_beats * spb.max(1e-6)) } else { t * self.rate_hz.abs() };
        let fade = if self.delay_ms > 0.0 { (t * 1000.0 / self.delay_ms).min(1.0) } else { 1.0 };
        self.shape.at(cycles + self.phase) * fade
    }
    /// Speed factor `t` seconds into the note.
    pub fn ratio(&self, t: f64, spb: f64) -> f64 {
        if !self.active() {
            return 1.0;
        }
        2f64.powf(self.lfo(t, spb) * self.depth_cents / 1200.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeMode {
    /// Curve times are 0..1 of the note's length.
    #[default]
    Note,
    Seconds,
    Beats,
}

impl TimeMode {
    pub const ALL: [TimeMode; 3] = [TimeMode::Note, TimeMode::Seconds, TimeMode::Beats];
    pub fn label(self) -> &'static str {
        match self {
            TimeMode::Note => "Note length",
            TimeMode::Seconds => "Seconds",
            TimeMode::Beats => "Beats",
        }
    }
}

/// What a scratch does when the readhead leaves the sample (or syllable).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Edge {
    /// Silent until it comes back.
    #[default]
    Silence,
    /// Jumps to the other end.
    Wrap,
    /// Bounces back.
    PingPong,
}

impl Edge {
    pub const ALL: [Edge; 3] = [Edge::Silence, Edge::Wrap, Edge::PingPong];
    pub fn label(self) -> &'static str {
        match self {
            Edge::Silence => "Silence",
            Edge::Wrap => "Wrap",
            Edge::PingPong => "Ping-pong",
        }
    }
}

/// Playback rate over the note's time: points (time, rate), straight lines between them.
/// Before the first point the rate is 1 (or the first point's when it sits at 0), after the
/// last it holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Scratch {
    pub on: bool,
    pub time: TimeMode,
    pub points: Vec<(f64, f64)>,
    pub edge: Edge,
}

impl Default for Scratch {
    fn default() -> Self {
        Self { on: false, time: TimeMode::Note, points: vec![(0.0, 1.0), (1.0, 1.0)], edge: Edge::Silence }
    }
}

pub const SCRATCH_MAX_RATE: f64 = 4.0;

/// Ready-made scratch curves: (name, time mode, points).
pub fn scratch_presets() -> Vec<(&'static str, TimeMode, Vec<(f64, f64)>)> {
    vec![
        ("Normal", TimeMode::Note, vec![(0.0, 1.0), (1.0, 1.0)]),
        ("Stop", TimeMode::Seconds, vec![(0.0, 1.0), (0.1, 0.0)]),
        ("Reverse", TimeMode::Note, vec![(0.0, -1.0), (1.0, -1.0)]),
        ("Baby scratch", TimeMode::Beats, baby_scratch(2, 1.0)),
        ("Tape stop", TimeMode::Seconds, vec![(0.0, 1.0), (0.45, 0.0)]),
        ("Chirp", TimeMode::Beats, vec![(0.0, 2.0), (0.125, -2.0), (0.25, 0.0)]),
        ("Rewind", TimeMode::Note, vec![(0.0, 1.0), (0.6, 1.0), (0.7, -3.0), (1.0, -3.0)]),
    ]
}

/// `count` forward-back strokes over `beats`: each goes 1 -> -1 -> 1.
pub fn baby_scratch(count: usize, beats: f64) -> Vec<(f64, f64)> {
    let count = count.clamp(1, 8);
    let seg = beats / count as f64;
    let mut out: Vec<(f64, f64)> = Vec::new();
    for i in 0..count {
        let a = i as f64 * seg;
        for (t, r) in [(a, 1.0), (a + seg * 0.5, -1.0), (a + seg, 1.0)] {
            match out.last_mut() {
                Some(l) if (l.0 - t).abs() < 1e-9 => l.1 = r,
                _ => out.push((t, r)),
            }
        }
    }
    out
}

impl Scratch {
    pub fn active(&self) -> bool {
        self.on && !self.points.is_empty()
    }

}

/// Rate at `t` on a sorted curve: 1 before a first point that starts later, the first
/// point's rate when it sits at 0, held after the last point.
pub fn rate_at(p: &[(f64, f64)], t: f64) -> f64 {
    let (Some(f), Some(l)) = (p.first(), p.last()) else { return 1.0 };
    let r = if t <= f.0 {
        if f.0 > 0.0 && t < f.0 { 1.0 } else { f.1 }
    } else if t >= l.0 {
        l.1
    } else {
        let i = p.partition_point(|q| q.0 <= t).max(1);
        let (a, b) = (p[i - 1], p[i]);
        if b.0 - a.0 <= 0.0 { a.1 } else { a.1 + (b.1 - a.1) * (t - a.0) / (b.0 - a.0) }
    };
    r.clamp(-SCRATCH_MAX_RATE, SCRATCH_MAX_RATE)
}

/// The integral of `rate_at` from 0 to `t`: how far the readhead has moved.
pub fn offset_at(p: &[(f64, f64)], t: f64) -> f64 {
    let Some(f) = p.first() else { return t };
    if t <= 0.0 {
        return t;
    }
    let cl = |r: f64| r.clamp(-SCRATCH_MAX_RATE, SCRATCH_MAX_RATE);
    let mut acc = 0.0;
    if f.0 > 0.0 {
        acc += t.min(f.0);
        if t <= f.0 {
            return acc;
        }
    }
    for w in p.windows(2) {
        let (a, b) = (w[0], w[1]);
        if t <= a.0 {
            break;
        }
        let e = t.min(b.0);
        if e > a.0 {
            let re = a.1 + (b.1 - a.1) * (e - a.0) / (b.0 - a.0).max(1e-12);
            acc += 0.5 * (cl(a.1) + cl(re)) * (e - a.0);
        }
    }
    let l = p[p.len() - 1];
    if t > l.0 {
        acc += cl(l.1) * (t - l.0.max(0.0));
    }
    acc
}

impl Scratch {
    /// Seconds per curve unit for a note of `len` seconds at `spb` seconds per beat.
    pub fn unit(&self, len: f64, spb: f64) -> f64 {
        match self.time {
            TimeMode::Note => len.max(1e-3),
            TimeMode::Seconds => 1.0,
            TimeMode::Beats => spb.max(1e-6),
        }
    }
    /// Rate `t` seconds into a note (`unit` from `Scratch::unit`).
    pub fn rate(&self, t: f64, unit: f64) -> f64 {
        if !self.active() { 1.0 } else { rate_at(&self.points, t / unit) }
    }
    /// Seconds of material played `t` seconds into a note.
    pub fn offset(&self, t: f64, unit: f64) -> f64 {
        if !self.active() { t } else { unit * offset_at(&self.points, t / unit) }
    }
    /// Keeps the points in time order (call after editing).
    pub fn sort(&mut self) {
        self.points.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
}

/// Where a readhead at `pos` (in `lo..hi`) lands under `edge`; None = silent there.
pub fn fold(pos: f64, lo: f64, hi: f64, edge: Edge) -> Option<f64> {
    if pos >= lo && pos < hi {
        return Some(pos);
    }
    let w = hi - lo;
    if w <= 1.0 {
        return None;
    }
    match edge {
        Edge::Silence => None,
        Edge::Wrap => Some(lo + (pos - lo).rem_euclid(w)),
        Edge::PingPong => {
            let m = (pos - lo).rem_euclid(2.0 * w);
            Some(if m < w { lo + m } else { hi - (m - w) - 1e-9 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_rate_and_offset_agree() {
        let c = [(0.0, 1.0), (1.0, -1.0), (2.0, 1.0)];
        assert!((rate_at(&c, 0.5) - 0.0).abs() < 1e-12);
        assert!((offset_at(&c, 1.0) - 0.0).abs() < 1e-12, "forward half, back half");
        assert!((offset_at(&c, 0.5) - 0.25).abs() < 1e-12);
        // the integral matches summing the rate
        let mut acc = 0.0;
        let dt = 1e-4;
        let mut t = 0.0;
        while t < 2.5 - 1e-12 {
            acc += rate_at(&c, t + dt / 2.0) * dt;
            t += dt;
        }
        assert!((acc - offset_at(&c, 2.5)).abs() < 1e-3, "{acc} vs {}", offset_at(&c, 2.5));
        // a curve starting later plays normally before it
        let late = [(1.0, 0.0), (2.0, 0.0)];
        assert_eq!(rate_at(&late, 0.5), 1.0);
        assert!((offset_at(&late, 3.0) - 1.0).abs() < 1e-12);
        // in beats: a unit of 0.5 s per beat scales time and distance
        let s = Scratch { on: true, time: TimeMode::Beats, points: vec![(0.0, 1.0), (1.0, -1.0), (2.0, 1.0)], edge: Edge::Silence };
        assert!((s.offset(0.25, 0.5) - 0.5 * offset_at(&s.points, 0.5)).abs() < 1e-12);
    }

    #[test]
    fn presets_and_baby_scratch() {
        let b = baby_scratch(2, 1.0);
        assert_eq!(b, vec![(0.0, 1.0), (0.25, -1.0), (0.5, 1.0), (0.75, -1.0), (1.0, 1.0)]);
        // a baby scratch ends where it started
        assert!(offset_at(&b, 1.0).abs() < 1e-12);
        assert!(scratch_presets().iter().all(|p| !p.2.is_empty()));
    }

    #[test]
    fn vibrato_and_edges() {
        let v = Vibrato { on: true, depth_cents: 100.0, rate_hz: 1.0, ..Default::default() };
        assert!((v.ratio(0.25, 0.5) - 2f64.powf(1.0 / 12.0)).abs() < 1e-9);
        let s = Vibrato { sync_beats: 1.0, ..v.clone() };
        // one cycle per beat at 0.5 s per beat: a quarter cycle at 0.125 s
        assert!((s.lfo(0.125, 0.5) - 1.0).abs() < 1e-9);
        assert_eq!(fold(5.0, 0.0, 10.0, Edge::Silence), Some(5.0));
        assert_eq!(fold(-1.0, 0.0, 10.0, Edge::Silence), None);
        assert_eq!(fold(12.0, 0.0, 10.0, Edge::Wrap), Some(2.0));
        assert!((fold(12.0, 0.0, 10.0, Edge::PingPong).unwrap() - 8.0).abs() < 1e-6);
        assert_eq!(split_at(&[0.5, 0.25], &[]).iter().map(|s| (s.start, s.end)).collect::<Vec<_>>(), vec![(0.0, 0.25), (0.25, 0.5), (0.5, 1.0)]);
    }

    #[test]
    fn syllables_found_between_words() {
        let sr = 8000;
        let mut x = vec![0.0f32; sr as usize * 2];
        for (a, b) in [(0.1, 0.4), (0.6, 0.9), (1.2, 1.7)] {
            for i in (a * sr as f64) as usize..(b * sr as f64) as usize {
                x[i] = (i as f32 * 0.3).sin() * 0.5;
            }
        }
        let m = detect_syllables(&x, sr, 0.5, 0.08);
        assert_eq!(m.len(), 3, "{m:?}");
        for (got, want) in m.iter().zip([0.1 / 2.0, 0.6 / 2.0, 1.2 / 2.0]) {
            assert!((got - want).abs() < 0.02, "{got} vs {want}");
        }
    }
}
