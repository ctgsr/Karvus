//! The pitch of a voice or a single note, followed while it plays (normalised difference
//! function, McLeod and Wyvill's way of picking its peaks).

use super::Biquad;
use crate::dsp::effects::biquad_coeffs;
use crate::dsp::fft::{Fft, C32};

const FFT: usize = 2048;
const HIGHEST: f32 = 1300.0;

/// How low a sound can go: the lower, the later its pitch is known.
pub const RANGES: &[&str] = &["High voice", "Any voice", "Low voice"];
pub fn lowest(range: f32) -> f32 {
    [130.0, 75.0, 50.0][(range.round().max(0.0) as usize).min(2)]
}

#[derive(Default)]
pub struct Track {
    fft: Option<Fft>,
    spec: Vec<C32>,
    time: Vec<f32>,
    like: Vec<f32>,
    ring: Vec<f32>,
    w: usize,
    low: [Biquad; 2],
    /// Every how many samples one is kept, and the rate of those.
    every: usize,
    rate: f32,
    skip: usize,
    /// Kept samples between two looks, and in each.
    hop: usize,
    count: usize,
    len: usize,
    lowest: f32,
    /// What was found, newest at `at`.
    past: Vec<f32>,
    at: usize,
    since: usize,
}

impl Track {
    /// Allocates: call from `reset`.
    pub fn resize(&mut self, sr: f32) {
        let every = ((sr / 16_000.0).round() as usize).max(1);
        let rate = sr / every as f32;
        let fft = Fft::new(FFT);
        *self = Self {
            spec: vec![C32::default(); fft.bins()],
            fft: Some(fft),
            time: vec![0.0; FFT],
            like: vec![0.0; FFT / 2],
            ring: vec![0.0; FFT / 2],
            every,
            rate,
            hop: (rate * 0.004) as usize,
            past: vec![0.0; 128],
            ..Default::default()
        };
        for b in self.low.iter_mut() {
            b.c = biquad_coeffs(0, 3000.0, 0.707, 0.0, sr);
        }
        self.set_lowest(75.0);
    }
    /// The lowest pitch to look for.
    pub fn set_lowest(&mut self, hz: f32) {
        if hz != self.lowest {
            self.lowest = hz;
            self.len = ((2.2 * self.rate / hz) as usize).min(FFT / 2);
        }
    }
    /// How far behind the sound its pitch is known (samples).
    pub fn lag(&self) -> f32 {
        (self.len * self.every) as f32 * 0.5
    }
    #[inline]
    pub fn push(&mut self, x: f32) {
        let [a, b] = &mut self.low;
        let x = b.next(a.next(x));
        self.since += 1;
        self.skip += 1;
        if self.skip < self.every {
            return;
        }
        self.skip = 0;
        self.ring[self.w] = x;
        self.w = (self.w + 1) % self.ring.len();
        self.count += 1;
        if self.count >= self.hop {
            self.count = 0;
            let hz = self.look();
            self.at = (self.at + 1) % self.past.len();
            self.past[self.at] = hz;
            self.since = 0;
        }
    }
    /// The pitch the sound had `ago` samples ago (0: none), or the newest known.
    #[inline]
    pub fn at(&self, ago: f32) -> f32 {
        let k = ((ago - self.lag() - self.since as f32) / (self.hop * self.every) as f32).round().max(0.0) as usize;
        let n = self.past.len();
        self.past[(self.at + n - k.min(n - 1)) % n]
    }
    fn look(&mut self) -> f32 {
        let (n, cap) = (self.len, self.ring.len());
        let Some(fft) = self.fft.as_mut() else { return 0.0 };
        let start = self.w + cap - n;
        for (i, t) in self.time[..n].iter_mut().enumerate() {
            *t = self.ring[(start + i) % cap];
        }
        self.time[n..].fill(0.0);
        let power: f32 = self.time[..n].iter().map(|v| v * v).sum();
        // (-66 dB)
        if !(power / n as f32 > 2.5e-7) {
            return 0.0;
        }
        // how alike the sound and itself `lag` later are: 2 Σ x·y / Σ (x² + y²)
        let mut both = 2.0 * power;
        let x: &mut [f32] = &mut self.like;
        x[..n].copy_from_slice(&self.time[..n]);
        fft.forward(&self.time, &mut self.spec);
        for b in self.spec.iter_mut() {
            *b = C32::new(b.re * b.re + b.im * b.im, 0.0);
        }
        fft.inverse(&mut self.spec, &mut self.time);
        // (the squares are read from both ends while the front fills with likenesses)
        let most = ((self.rate / self.lowest) as usize + 2).min(n / 2);
        for lag in 0..=most {
            if lag > 0 {
                let (a, b) = (x[lag - 1], x[n - lag]);
                both -= a * a + b * b;
            }
            self.time[lag] = 2.0 * self.time[lag] / both.max(1e-9);
        }
        let s = &self.time[..=most];
        let first = ((self.rate / HIGHEST) as usize).max(2);
        let Some(mut i) = (1..most).find(|i| s[*i] <= 0.0) else { return 0.0 };
        i = i.max(first);
        let top = s[i.min(most)..].iter().fold(0.0f32, |m, v| m.max(*v));
        let was = self.past[self.at];
        if top < if was > 0.0 { 0.55 } else { 0.7 } {
            return 0.0;
        }
        let peak = |k: usize| s[k] >= s[k - 1] && s[k] > s[k + 1];
        let fine = |k: usize| {
            let (a, b, c) = (s[k - 1], s[k], s[k + 1]);
            k as f32 + (0.5 * (a - c) / (a - 2.0 * b + c)).clamp(-0.5, 0.5)
        };
        // the first peak that is nearly the highest; one close to the last pitch needs less
        let near = |k: usize| was > 0.0 && (k as f32 * was / self.rate - 1.0).abs() < 0.08;
        let Some(k) = (i.max(1)..most).find(|k| peak(*k) && s[*k] > top * if near(*k) { 0.8 } else { 0.9 }) else { return 0.0 };
        // a later repeat tells it more exactly
        let one = fine(k);
        for m in (2..=(most as f32 / one) as usize).rev() {
            let about = one * m as f32;
            let r = (one * 0.2).max(1.0);
            let (lo, hi) = (((about - r) as usize).max(1), ((about + r) as usize + 1).min(most - 1));
            if let Some(p) = (lo..=hi).filter(|p| peak(*p)).max_by(|a, b| s[*a].total_cmp(&s[*b])) && s[p] > 0.85 * s[k] {
                return self.rate * m as f32 / fine(p);
            }
        }
        self.rate / one
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A voice of sorts: a pulse with a few formants, its pitch from `hz` at each sample.
    pub fn voice(sr: f32, n: usize, hz: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut ph = 0.0f32;
        (0..n)
            .map(|i| {
                let f = hz(i);
                ph = (ph + f / sr).fract();
                let most = ((sr * 0.45 / f) as usize).min(40);
                (1..=most)
                    .map(|h| {
                        let at = h as f32 * f;
                        let g: f32 = [(700.0, 130.0, 1.0), (1200.0, 150.0, 0.6), (2600.0, 250.0, 0.3)].iter().map(|(c, w, g): &(f32, f32, f32)| g / (1.0 + ((at - c) / w).powi(2))).sum();
                        (g + 0.02) * (2.0 * std::f32::consts::PI * (ph * h as f32).fract()).sin()
                    })
                    .sum::<f32>()
                    * 0.2
            })
            .collect()
    }

    #[test]
    fn finds_the_pitch() {
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            for (range, hz) in [(0.0, 150.0), (0.0, 1100.0), (1.0, 82.0), (1.0, 220.0), (1.0, 523.0), (2.0, 55.0), (2.0, 330.0)] {
                let mut t = Track::default();
                t.resize(sr);
                t.set_lowest(lowest(range));
                voice(sr, sr as usize / 4, |_| hz).iter().for_each(|x| t.push(*x));
                let cents = 1200.0 * (t.at(0.0) / hz).log2();
                assert!(cents.abs() < 4.0, "{hz} Hz at {sr}: {cents} cents off");
            }
        }
    }

    #[test]
    fn noise_and_silence_have_none() {
        let mut t = Track::default();
        t.resize(48_000.0);
        let mut noise = super::super::Noise(5);
        let mut some = 0;
        for i in 0..48_000 {
            t.push(noise.next() * 0.3);
            some += (i > 4000 && t.at(0.0) > 0.0) as usize;
        }
        assert!(some < 2400, "{some}");
        (0..9600).for_each(|_| t.push(0.0));
        assert_eq!(t.at(0.0), 0.0);
    }

    #[test]
    fn knows_when() {
        // an octave jump at 0.5 s is seen where it was, not when it was found
        let mut t = Track::default();
        t.resize(48_000.0);
        let x = voice(48_000.0, 30_000, |i| if i < 24_000 { 150.0 } else { 300.0 });
        x.iter().for_each(|x| t.push(*x));
        assert!((t.at(8000.0) - 150.0).abs() < 3.0 && (t.at(4000.0) - 300.0).abs() < 3.0);
    }
}
