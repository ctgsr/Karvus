//! Tempo map and time signatures. The project's `bpm` / `beats_per_bar` hold from the start;
//! `TempoMap` lists the changes after that. Tempo points jump, or ramp linearly (in beats)
//! from the previous tempo. Beats are always quarter notes; a signature's bar is
//! `num * 4 / den` beats long.
//!
//! `Tempo` is the compiled form (segments with their start times) that everything converts
//! beats <-> seconds with: the engine, video, render, the rulers.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoPoint {
    pub beat: f64,
    pub bpm: f64,
    /// Glide (linearly in beats) from the previous tempo to this one, instead of jumping.
    #[serde(default)]
    pub ramp: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SigPoint {
    /// Where the new bar length starts (on a bar line of the signature before it).
    pub beat: f64,
    pub num: u32,
    pub den: u32,
}

pub fn bar_beats(num: u32, den: u32) -> f64 {
    (num.max(1) as f64 * 4.0 / den.max(1) as f64).max(1.0 / 16.0)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TempoMap {
    pub points: Vec<TempoPoint>,
    pub sigs: Vec<SigPoint>,
}

impl TempoMap {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.sigs.is_empty()
    }
    /// Sort, and drop points at or before beat 0 (the project's own values hold there).
    pub fn normalise(&mut self) {
        self.points.retain(|p| p.beat > 1e-9 && p.bpm.is_finite());
        for p in &mut self.points {
            p.bpm = p.bpm.clamp(10.0, 999.0);
        }
        self.points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        self.points.dedup_by(|b, a| (a.beat - b.beat).abs() < 1e-9);
        // (a signature at 0 replaces the project's beats per bar, e.g. 6/8)
        self.sigs.retain(|s| s.beat >= 0.0);
        for s in &mut self.sigs {
            s.num = s.num.clamp(1, 32);
            s.den = if [1, 2, 4, 8, 16, 32].contains(&s.den) { s.den } else { 4 };
        }
        self.sigs.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        self.sigs.dedup_by(|b, a| (a.beat - b.beat).abs() < 1e-9);
    }
}

#[derive(Clone, Copy, Debug)]
struct Seg {
    beat: f64,
    secs: f64,
    bpm0: f64,
    /// Tempo change per beat (0: constant).
    k: f64,
}

impl Seg {
    fn secs_at(&self, b: f64) -> f64 {
        let db = b - self.beat;
        if self.k.abs() < 1e-12 {
            self.secs + db * 60.0 / self.bpm0
        } else {
            // dt = 60 db / bpm(b), bpm linear in beats: integral is a log
            self.secs + 60.0 / self.k * ((self.bpm0 + self.k * db) / self.bpm0).ln()
        }
    }
    fn beat_at(&self, s: f64) -> f64 {
        let ds = s - self.secs;
        if self.k.abs() < 1e-12 {
            self.beat + ds * self.bpm0 / 60.0
        } else {
            self.beat + (self.bpm0 * (self.k * ds / 60.0).exp() - self.bpm0) / self.k
        }
    }
    fn bpm_at(&self, b: f64) -> f64 {
        self.bpm0 + self.k * (b - self.beat)
    }
}

/// The compiled tempo map.
#[derive(Clone, Debug)]
pub struct Tempo {
    segs: Vec<Seg>,
    /// (start beat, bar length in beats, bar number at that beat)
    bars: Vec<(f64, f64, f64)>,
    /// (start beat, num, den)
    sigs: Vec<(f64, u32, u32)>,
}

impl Default for Tempo {
    fn default() -> Self {
        Self::new(120.0, 4, &TempoMap::default())
    }
}

impl Tempo {
    pub fn new(bpm: f64, beats_per_bar: u32, map: &TempoMap) -> Self {
        let bpm = bpm.clamp(1.0, 999.0);
        let mut segs = vec![Seg { beat: 0.0, secs: 0.0, bpm0: bpm, k: 0.0 }];
        let mut prev = (0.0, bpm);
        let mut pts = map.points.clone();
        pts.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        for p in pts.iter().filter(|p| p.beat > 1e-9) {
            let to = p.bpm.clamp(1.0, 999.0);
            if p.ramp && p.beat > prev.0 {
                // the segment from the previous point ramps to this tempo
                let last = segs.last_mut().unwrap();
                last.k = (to - prev.1) / (p.beat - prev.0);
            }
            let s = segs.last().unwrap().secs_at(p.beat);
            segs.push(Seg { beat: p.beat, secs: s, bpm0: to, k: 0.0 });
            prev = (p.beat, to);
        }
        let mut sigs = vec![(0.0, beats_per_bar.max(1), 4)];
        let mut ss = map.sigs.clone();
        ss.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        for s in &ss {
            if s.beat <= 1e-9 {
                sigs[0] = (0.0, s.num.max(1), s.den.max(1));
            } else {
                sigs.push((s.beat, s.num.max(1), s.den.max(1)));
            }
        }
        let mut bars: Vec<(f64, f64, f64)> = Vec::new();
        let mut bar_no = 0.0f64;
        for &(b, num, den) in sigs.iter() {
            if let Some(&(pb, len, pn)) = bars.last() {
                // a signature starts a new bar (a part bar before it counts as one)
                bar_no = pn + ((b - pb) / len - 1e-9).ceil();
            }
            bars.push((b, bar_beats(num, den), bar_no));
        }
        Tempo { segs, bars, sigs }
    }

    fn seg_by_beat(&self, b: f64) -> &Seg {
        let i = self.segs.partition_point(|s| s.beat <= b);
        &self.segs[i.saturating_sub(1)]
    }

    /// Seconds from the song start to `beat`.
    pub fn secs(&self, beat: f64) -> f64 {
        self.seg_by_beat(beat).secs_at(beat)
    }

    /// The beat at `secs` from the song start.
    pub fn beat(&self, secs: f64) -> f64 {
        let i = self.segs.partition_point(|s| s.secs <= secs);
        self.segs[i.saturating_sub(1)].beat_at(secs)
    }

    pub fn bpm(&self, beat: f64) -> f64 {
        self.seg_by_beat(beat).bpm_at(beat)
    }

    /// Seconds between two beats.
    pub fn dur(&self, a: f64, b: f64) -> f64 {
        self.secs(b) - self.secs(a)
    }

    /// The beat `secs` seconds after `beat`.
    pub fn add_secs(&self, beat: f64, secs: f64) -> f64 {
        self.beat(self.secs(beat) + secs)
    }

    /// (num, den) at `beat`.
    pub fn sig(&self, beat: f64) -> (u32, u32) {
        let i = self.sigs.partition_point(|s| s.0 <= beat);
        let s = self.sigs[i.saturating_sub(1)];
        (s.1, s.2)
    }

    fn bar_seg(&self, beat: f64) -> (f64, f64, f64) {
        let i = self.bars.partition_point(|s| s.0 <= beat);
        self.bars[i.saturating_sub(1)]
    }

    /// Bar length (beats) at `beat`.
    pub fn bar_len(&self, beat: f64) -> f64 {
        self.bar_seg(beat).1
    }

    /// The bar `beat` is in: (bar index from 0, the bar's start beat).
    pub fn bar_at(&self, beat: f64) -> (i64, f64) {
        let (b0, len, n0) = self.bar_seg(beat.max(0.0));
        let k = ((beat.max(0.0) - b0) / len + 1e-9).floor();
        ((n0 + k) as i64, b0 + k * len)
    }

    /// Start beat of bar `index` (from 0).
    pub fn bar_start(&self, index: i64) -> f64 {
        let i = self.bars.partition_point(|s| s.2 <= index as f64);
        let (b0, len, n0) = self.bars[i.saturating_sub(1)];
        b0 + (index as f64 - n0) * len
    }

    /// Bar lines from `from` to `to`: (bar index, beat).
    pub fn bar_lines(&self, from: f64, to: f64) -> impl Iterator<Item = (i64, f64)> + '_ {
        let (mut i, _) = self.bar_at(from.max(0.0));
        std::iter::from_fn(move || {
            let b = self.bar_start(i);
            if b > to {
                return None;
            }
            i += 1;
            Some((i - 1, b))
        })
    }

    /// "bar.beat" (both from 1) of a beat position.
    pub fn bar_beat_label(&self, beat: f64) -> String {
        let (bar, start) = self.bar_at(beat);
        let (_, den) = self.sig(beat);
        let unit = 4.0 / den as f64;
        format!("{}.{}", bar + 1, ((beat - start) / unit + 1e-6).floor() as i64 + 1)
    }

    /// True on a beat (in the signature's unit) that starts a bar: (is beat, is bar).
    pub fn click_at(&self, prev: f64, now: f64) -> Option<bool> {
        // a beat unit boundary crossed between prev and now
        let (_, den) = self.sig(now);
        let unit = 4.0 / den as f64;
        let (_, start) = self.bar_at(now);
        let k = ((now - start) / unit + 1e-9).floor();
        let at = start + k * unit;
        if at > prev + 1e-12 && at <= now + 1e-12 {
            Some(k == 0.0)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempo_map() {
        let c = Tempo::new(120.0, 4, &TempoMap::default());
        assert!((c.secs(4.0) - 2.0).abs() < 1e-12 && (c.beat(2.0) - 4.0).abs() < 1e-12);
        // jump to 60 at beat 4, ramp from 60 to 120 between beats 8 and 16
        let m = TempoMap {
            points: vec![TempoPoint { beat: 4.0, bpm: 60.0, ramp: false }, TempoPoint { beat: 8.0, bpm: 60.0, ramp: false }, TempoPoint { beat: 16.0, bpm: 120.0, ramp: true }],
            sigs: vec![SigPoint { beat: 8.0, num: 3, den: 4 }, SigPoint { beat: 14.0, num: 6, den: 8 }],
        };
        let t = Tempo::new(120.0, 4, &m);
        assert!((t.secs(4.0) - 2.0).abs() < 1e-9);
        assert!((t.secs(8.0) - 6.0).abs() < 1e-9, "{}", t.secs(8.0));
        // ramp: 60 * 8 / 60 * ln(2) seconds
        let ramp = 60.0 / (60.0 / 8.0) * (2.0f64).ln();
        assert!((t.secs(16.0) - (6.0 + ramp)).abs() < 1e-9);
        assert!((t.bpm(12.0) - 90.0).abs() < 1e-9 && (t.bpm(20.0) - 120.0).abs() < 1e-9);
        // inverse everywhere
        for b in [0.0, 1.5, 4.0, 7.9, 9.0, 12.5, 15.99, 16.0, 30.0] {
            assert!((t.beat(t.secs(b)) - b).abs() < 1e-9, "{b}");
        }
        // bars: 4/4 x2, then 3/4 from beat 8 (bars 3, 4 at 8, 11), a part bar up to 14, then
        // 6/8 (3 beats) from 14
        let lines: Vec<(i64, f64)> = t.bar_lines(0.0, 20.0).collect();
        assert_eq!(lines, vec![(0, 0.0), (1, 4.0), (2, 8.0), (3, 11.0), (4, 14.0), (5, 17.0), (6, 20.0)]);
        assert_eq!(t.bar_at(12.0), (3, 11.0));
        assert_eq!(t.bar_beat_label(15.0), "5.3"); // 6/8: eighth-note beats
        assert_eq!(t.sig(15.0), (6, 8));
        assert_eq!(t.click_at(10.99, 11.01), Some(true));
        assert_eq!(t.click_at(11.99, 12.01), Some(false));
        assert_eq!(t.click_at(12.1, 12.2), None);
    }
}
