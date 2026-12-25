//! What lies behind the notes of the piano roll: the spectrum of audio tracks, and a picture.

use crate::audio::AudioBuf;
use rustfft::num_complex::Complex;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Look {
    #[default]
    Soft,
    /// More contrast.
    Sharp,
    /// Only the ridges: the partials.
    Ridges,
}

impl Look {
    pub const ALL: [Look; 3] = [Look::Soft, Look::Sharp, Look::Ridges];
    pub fn name(self) -> &'static str {
        match self {
            Look::Soft => "Soft",
            Look::Sharp => "Sharp",
            Look::Ridges => "Ridges",
        }
    }
}

/// The sound of one audio track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundLayer {
    /// Track id (saved as its index).
    pub track: u64,
    pub on: bool,
    pub look: Look,
    /// Degrees on the colour circle.
    pub hue: f32,
    pub strength: f32,
    /// How much quieter (dB) than the loudest is dark.
    pub depth: f32,
    /// To line it up with the notes: later by this, and higher.
    pub shift_ms: f32,
    pub cents: f32,
}

impl Default for SoundLayer {
    fn default() -> Self {
        Self { track: 0, on: true, look: Look::Soft, hue: 210.0, strength: 0.7, depth: 60.0, shift_ms: 0.0, cents: 0.0 }
    }
}

/// A picture, over a stretch of beats and pitches or filling the view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picture {
    pub path: PathBuf,
    pub opacity: f32,
    /// It moves with the notes; off: it stays where it is.
    pub with_notes: bool,
    /// In song beats.
    pub start: f64,
    pub beats: f64,
    /// Its lower and upper edge, as pitches.
    pub low: f32,
    pub high: f32,
}

impl Default for Picture {
    fn default() -> Self {
        Self { path: PathBuf::new(), opacity: 0.4, with_notes: false, start: 0.0, beats: 16.0, low: 48.0, high: 84.0 }
    }
}

pub const MAX_LAYERS: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Behind {
    pub layers: Vec<SoundLayer>,
    pub picture: Option<Picture>,
}

impl Behind {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    pub fn map_tracks(&mut self, f: impl Fn(u64) -> Option<u64>) {
        self.layers.retain_mut(|l| f(l.track).map(|t| l.track = t).is_some());
    }
    pub fn clean(mut self) -> Self {
        let within = |v: &mut f32, lo: f32, hi: f32, or: f32| *v = if v.is_finite() { v.clamp(lo, hi) } else { or };
        self.layers.truncate(MAX_LAYERS);
        for l in &mut self.layers {
            within(&mut l.hue, 0.0, 360.0, 210.0);
            within(&mut l.strength, 0.0, 1.0, 0.7);
            within(&mut l.depth, 12.0, 96.0, 60.0);
            within(&mut l.shift_ms, -5000.0, 5000.0, 0.0);
            within(&mut l.cents, -2400.0, 2400.0, 0.0);
        }
        if let Some(p) = &mut self.picture {
            within(&mut p.opacity, 0.0, 1.0, 0.4);
            within(&mut p.low, 0.0, 126.0, 48.0);
            within(&mut p.high, 1.0, 127.0, 84.0);
            p.high = p.high.max(p.low + 1.0);
            p.start = if p.start.is_finite() { p.start.clamp(-1e6, 1e6) } else { 0.0 };
            p.beats = if p.beats.is_finite() { p.beats.clamp(0.25, 1e5) } else { 16.0 };
        }
        self
    }
}

/// Lowest pitch of a spectrum, its rows per semitone, and how many it has.
pub const LOW: f32 = 21.0;
pub const PER: usize = 5;
pub const ROWS: usize = 100 * PER;
/// Below the loudest, what is kept.
const RANGE: f32 = 96.0;
/// The loudest. (Finely, so that ridges can be placed between rows.)
const FULL: f32 = 65535.0;

/// How loud each pitch is over time. Rows are pitches, from `LOW` up.
pub struct Spectrum {
    pub cols: usize,
    /// Samples per column.
    pub hop: f64,
    /// Column by column; 0 = `RANGE` below the loudest.
    pub data: Vec<u16>,
}

impl Spectrum {
    pub fn new(buf: &AudioBuf) -> Spectrum {
        let sr = buf.sample_rate.max(1) as f32;
        let x: Vec<f32> = {
            let n = buf.channels.len().max(1) as f32;
            (0..buf.len()).map(|i| buf.channels.iter().map(|c| c[i]).sum::<f32>() / n).collect()
        };
        // (long sounds have longer columns)
        let hop = (sr as f64 / 100.0).max(x.len() as f64 / 16_000.0);
        let cols = (x.len() as f64 / hop).ceil() as usize;
        // low pitches need long windows, high ones short
        let bands = [(16384usize, LOW, 57.0f32), (6144, 57.0, 76.0), (2048, 76.0, LOW + (ROWS / PER) as f32)];
        let mut db = vec![-200.0f32; cols * ROWS];
        let mut plan = rustfft::FftPlanner::<f32>::new();
        for (n, from, to) in bands {
            let n = ((n as f32 * sr / 48000.0) as usize).next_multiple_of(64).max(256);
            let fft = plan.plan_fft_forward(n);
            let win: Vec<f32> = (0..n).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos()).collect();
            // the bins that belong to each row
            let bin = |pitch: f32| 440.0 * 2f32.powf((pitch - 69.0) / 12.0) * n as f32 / sr;
            let rows: Vec<(usize, f32, f32)> = (0..ROWS).map(|r| (r, LOW + r as f32 / PER as f32)).filter(|r| r.1 >= from && r.1 < to).map(|(r, p)| (r, bin(p - 0.5 / PER as f32), bin(p + 0.5 / PER as f32))).collect();
            let mut work = vec![Complex::default(); n];
            let mut mag = vec![0.0f32; n / 2];
            for c in 0..cols {
                let start = (c as f64 * hop) as isize - n as isize / 2;
                for (i, w) in work.iter_mut().enumerate() {
                    let v = usize::try_from(start + i as isize).ok().and_then(|j| x.get(j)).copied().unwrap_or(0.0);
                    *w = Complex::new(v * win[i], 0.0);
                }
                fft.process(&mut work);
                for (m, w) in mag.iter_mut().zip(&work) {
                    *m = 20.0 * (w.norm() * 4.0 / n as f32).max(1e-10).log10();
                }
                for &(r, a, b) in &rows {
                    if b + 1.0 >= mag.len() as f32 {
                        continue;
                    }
                    let v = if b - a < 1.0 {
                        // between bins: a parabola through the nearest three (in dB)
                        let mid = (a + b) * 0.5;
                        let k = (mid.round() as usize).clamp(1, mag.len() - 2);
                        // (beside a peak there may be next to nothing, which would throw it far off)
                        let m = mag[k];
                        let (l, h) = (mag[k - 1].max(m - 12.0), mag[k + 1].max(m - 12.0));
                        let d = mid - k as f32;
                        m + 0.5 * (h - l) * d + 0.5 * (h - 2.0 * m + l) * d * d
                    } else {
                        mag[a as usize..=b as usize].iter().fold(-200.0, |x, y| y.max(x))
                    };
                    db[c * ROWS + r] = v;
                }
            }
        }
        let top = db.iter().copied().fold(-90.0, f32::max);
        Spectrum { cols, hop, data: db.iter().map(|v| ((v - top + RANGE) / RANGE * FULL).clamp(0.0, FULL) as u16).collect() }
    }

    fn get(&self, col: usize, row: usize) -> f32 {
        self.data[col * ROWS + row] as f32
    }

    /// The loudest ridge near `pitch` at a sample, no further than `within` semitones.
    pub fn ridge(&self, sample: f64, pitch: f32, within: f32) -> Option<f32> {
        let c = (sample / self.hop).round();
        if c < 0.0 || c as usize >= self.cols {
            return None;
        }
        let c = c as usize;
        let row = |p: f32| ((p - LOW) * PER as f32).round();
        let (a, b) = (row(pitch - within).max(1.0) as usize, (row(pitch + within).max(1.0) as usize).min(ROWS - 2));
        let r = (a..=b).filter(|&r| self.get(c, r) >= self.get(c, r - 1) && self.get(c, r) >= self.get(c, r + 1)).max_by(|x, y| self.get(c, *x).total_cmp(&self.get(c, *y)))?;
        let (l, m, h) = (self.get(c, r - 1), self.get(c, r), self.get(c, r + 1));
        if m < FULL / 4.0 {
            return None;
        }
        let bend = l - 2.0 * m + h;
        let d = if bend < 0.0 { (0.5 * (l - h) / bend).clamp(-0.5, 0.5) } else { 0.0 };
        Some(LOW + (r as f32 + d) / PER as f32)
    }

    /// 0..1 for a place, in this look.
    pub fn shade(&self, col: usize, row: usize, look: Look, depth: f32) -> f32 {
        let v = (1.0 - (1.0 - self.get(col, row) / FULL) * RANGE / depth.max(1.0)).clamp(0.0, 1.0);
        match look {
            Look::Soft => v,
            Look::Sharp => v * v * (3.0 - 2.0 * v) * v,
            Look::Ridges => {
                let top = (1..=2).all(|d| self.get(col, row) >= self.get(col, row.saturating_sub(d)) && self.get(col, row) >= self.get(col, (row + d).min(ROWS - 1)));
                if top { v } else { 0.0 }
            }
        }
    }
}

enum State {
    Making(Arc<parking_lot::Mutex<Option<Spectrum>>>),
    Ready(Arc<Spectrum>),
}

/// The spectra in use, worked out in the background.
#[derive(Default)]
pub struct Spectra {
    all: Vec<(Arc<AudioBuf>, State)>,
}

impl Spectra {
    pub fn get(&mut self, buf: &Arc<AudioBuf>, done: impl FnOnce() + Send + 'static) -> Option<Arc<Spectrum>> {
        if let Some((_, s)) = self.all.iter_mut().find(|(b, _)| Arc::ptr_eq(b, buf)) {
            if let State::Making(slot) = s {
                let made = slot.lock().take()?;
                *s = State::Ready(Arc::new(made));
            }
            return if let State::Ready(s) = s { Some(s.clone()) } else { None };
        }
        // (one after another: a song may have many clips)
        if self.all.iter().any(|(_, s)| matches!(s, State::Making(m) if m.lock().is_none())) {
            return None;
        }
        let slot: Arc<parking_lot::Mutex<Option<Spectrum>>> = Default::default();
        let (out, b) = (slot.clone(), buf.clone());
        std::thread::spawn(move || {
            let s = Spectrum::new(&b);
            *out.lock() = Some(s);
            done();
        });
        self.all.push((buf.clone(), State::Making(slot)));
        None
    }
    /// Forget the ones of sounds that aren't used.
    pub fn keep(&mut self, used: impl Fn(&Arc<AudioBuf>) -> bool) {
        self.all.retain(|(b, _)| used(b));
    }
    pub fn len(&self) -> usize {
        self.all.len()
    }
    pub fn ready(&self, buf: &Arc<AudioBuf>) -> Option<&Arc<Spectrum>> {
        self.all.iter().find_map(|(b, s)| if let State::Ready(s) = s { Arc::ptr_eq(b, buf).then_some(s) } else { None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ridges_are_found() {
        let sr = 48000u32;
        let mut ph = [0.0f64; 2];
        // a slide from A3 up two semitones, and a steady high tone
        let x: Vec<f32> = (0..sr * 2)
            .map(|i| {
                let t = i as f64 / sr as f64;
                for (p, k) in ph.iter_mut().zip([57.0 + t, 88.3]) {
                    *p += 440.0 * 2f64.powf((k - 69.0) / 12.0) / sr as f64;
                }
                ((ph[0] * std::f64::consts::TAU).sin() * 0.5 + (ph[1] * std::f64::consts::TAU).sin() * 0.1) as f32
            })
            .collect();
        let s = Spectrum::new(&AudioBuf { channels: vec![x], sample_rate: sr });
        let off: Vec<f32> = (1..19).map(|i| i as f32 / 10.0).map(|t| s.ridge(t as f64 * sr as f64, 57.4 + t, 1.0).unwrap() - 57.0 - t).collect();
        assert!(off.iter().all(|o| o.abs() < 0.05), "{off:?}");
        for t in [0.5, 1.0, 1.5] {
            let p = s.ridge(t * sr as f64, 57.4 + t as f32, 1.0).unwrap();
            assert!((p - 57.0 - t as f32).abs() < 0.12, "{t}: {p}");
        }
        assert!((s.ridge(sr as f64, 88.0, 1.0).unwrap() - 88.3).abs() < 0.12);
        assert!(s.ridge(sr as f64, 72.0, 1.0).is_none(), "nothing there");
        let row = ((58.0 - LOW) * PER as f32) as usize;
        assert!(s.shade(100, row, Look::Ridges, 60.0) > 0.8 && s.shade(100, row + 3, Look::Ridges, 60.0) == 0.0);
    }

    #[test]
    fn wild_values_are_tamed() {
        let b = Behind { layers: vec![SoundLayer { hue: f32::NAN, depth: 1e9, ..Default::default() }; 50], picture: Some(Picture { beats: -4.0, low: 200.0, high: f32::INFINITY, ..Default::default() }) }.clean();
        assert!(b.layers.len() == MAX_LAYERS && b.layers[0].hue == 210.0 && b.layers[0].depth == 96.0);
        let p = b.picture.unwrap();
        assert!(p.beats > 0.0 && p.high > p.low);
    }
}
