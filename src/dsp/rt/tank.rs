//! The insides of a reverb: a cloud of early reflections and a ring of eight delays that feed
//! each other.

use super::{hadamard8, sane, DelayLine, Smoother};
use std::f32::consts::{PI, TAU};

/// Eight short delays and a mix of them: turns one hit into many.
pub struct Stage {
    lines: [DelayLine; 8],
    /// Each line's share of the stage span (fixed pseudo-random).
    frac: [f32; 8],
    flip: [f32; 8],
}

impl Stage {
    pub fn new(seed: u32, max: usize) -> Self {
        let mut h = seed.wrapping_mul(2654435761);
        let mut rnd = || {
            h ^= h << 13;
            h ^= h >> 17;
            h ^= h << 5;
            (h >> 8) as f32 / (1u32 << 24) as f32
        };
        let mut frac = [0.0; 8];
        let mut flip = [1.0; 8];
        for i in 0..8 {
            frac[i] = (i as f32 + 0.15 + 0.7 * rnd()) / 8.0;
            flip[i] = if rnd() < 0.5 { -1.0 } else { 1.0 };
        }
        let mut lines: [DelayLine; 8] = Default::default();
        for l in lines.iter_mut() {
            l.resize(max);
        }
        Self { lines, frac, flip }
    }
    #[inline]
    pub fn run(&mut self, x: &mut [f32; 8], span: f32) {
        for i in 0..8 {
            self.lines[i].write(x[i]);
            x[i] = self.lines[i].read((self.frac[i] * span).max(1.0));
        }
        hadamard8(x);
        for i in 0..8 {
            x[i] *= self.flip[i];
        }
    }
}

/// What a tank is made of; the lengths are for size 1.
pub struct Build {
    /// Lengths of the ring's delays, ms.
    pub lines: [f32; 8],
    /// Spans of the stages in front of it, ms.
    pub stages: &'static [f32],
    pub most_size: f32,
    /// The farthest `Tune::depth` goes, ms.
    pub most_depth: f32,
}

/// How a tank sounds now.
#[derive(Clone, Copy, Debug)]
pub struct Tune {
    /// Seconds until the tail is 60 dB down; endless above 1000.
    pub decay: f32,
    /// The share of it the highs get, and from where on (Hz).
    pub high: f32,
    pub damp: f32,
    pub size: f32,
    /// Movement of the delays: ms and Hz.
    pub depth: f32,
    pub rate: f32,
    /// 0 to 1: how much goes through the stages.
    pub dense: f32,
}

#[derive(Default)]
pub struct Tank {
    stages: Vec<Stage>,
    spans: &'static [f32],
    ms: [f32; 8],
    lines: [DelayLine; 8],
    low: [f32; 8],
    g: [[f32; 2]; 8],
    size: Smoother,
    turn: f32,
    step: f32,
    depth: f32,
    k: f32,
    dense: f32,
    to: f32,
    sr: f32,
}

const IN: [f32; 8] = [1.0, 1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0];

impl Tank {
    /// Allocates: call from `reset`.
    pub fn new(b: &Build, sr: f32) -> Self {
        let ms = sr * 0.001;
        let mut t = Self { spans: b.stages, ms: b.lines, sr, ..Default::default() };
        t.stages = b.stages.iter().enumerate().map(|(k, s)| Stage::new(23 + k as u32 * 131, (s * ms * b.most_size.sqrt()) as usize + 8)).collect();
        for (l, len) in t.lines.iter_mut().zip(b.lines) {
            l.resize(((len * b.most_size + 2.0 * b.most_depth) * ms) as usize + 8);
        }
        t.size.reset(sr, 120.0);
        t
    }
    pub fn set(&mut self, t: &Tune) {
        self.to = t.size;
        self.depth = t.depth * 0.001 * self.sr;
        self.step = t.rate / self.sr;
        self.k = (-TAU * t.damp / self.sr).exp();
        self.dense = t.dense;
        for (g, ms) in self.g.iter_mut().zip(self.ms) {
            let gain = |secs: f32| if t.decay > 1000.0 { 1.0 } else { 10f32.powf(-3.0 * ms * t.size * 0.001 / secs.max(0.02)).min(0.9999) };
            *g = [gain(t.decay), gain(t.decay * t.high)];
        }
    }
    /// The longest anything can stay hidden inside it, seconds.
    pub fn hold(&self) -> f32 {
        (self.ms[7] + self.spans.iter().sum::<f32>()) * self.to * 0.002
    }
    #[inline]
    pub fn next(&mut self, x: [f32; 2]) -> [f32; 2] {
        let mut feed = [0.0f32; 8];
        for (k, f) in feed.iter_mut().enumerate() {
            *f = IN[k] * x[k % 2];
        }
        let direct = feed;
        let size = self.size.next(self.to);
        let (ms, span) = (size * 0.001 * self.sr, size.sqrt() * 0.001 * self.sr);
        for (s, len) in self.stages.iter_mut().zip(self.spans) {
            s.run(&mut feed, len * span);
        }
        self.turn = (self.turn + self.step).fract();
        let mut y = [0.0f32; 8];
        for k in 0..8 {
            // (cheap: a parabola instead of a sine)
            let p = (self.turn + k as f32 * 0.125).fract() * 2.0 - 1.0;
            let m = 4.0 * p * (1.0 - p.abs()) * if k % 2 == 0 { self.depth } else { -self.depth };
            let v = self.lines[k].read(self.ms[k] * ms + m + self.depth + 1.0);
            self.low[k] = v + (self.low[k] - v) * self.k;
            y[k] = self.low[k] * self.g[k][0] + (v - self.low[k]) * self.g[k][1];
        }
        let sum: f32 = y.iter().sum::<f32>() * 0.25;
        let mut out = [0.0f32; 2];
        for k in 0..8 {
            let v = y[k] - sum + (direct[k] + (feed[k] - direct[k]) * self.dense) * 0.4;
            self.lines[k].write(sane(if v.abs() <= 2.0 { v } else { v.signum() * (2.0 + (v.abs() - 2.0).tanh()) }));
            out[0] += if k % 2 == 0 { y[k] } else { -y[k] };
            out[1] += if k % 4 < 2 { y[k] } else { -y[k] };
        }
        [out[0] * 0.35, out[1] * 0.35]
    }
}

/// A raised cosine from 0 to 1.
#[inline]
pub fn rise(t: f32) -> f32 {
    0.5 - 0.5 * (PI * t.clamp(0.0, 1.0)).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tail_lasts_as_long_as_it_says() {
        let b = Build { lines: [23.1, 27.7, 31.3, 37.9, 41.7, 47.1, 53.3, 59.7], stages: &[4.0, 9.0], most_size: 2.0, most_depth: 1.0 };
        for (secs, size) in [(1.0, 1.0), (2.0, 0.5), (3.0, 2.0)] {
            let mut t = Tank::new(&b, 48_000.0);
            t.set(&Tune { decay: secs, high: 1.0, damp: 8000.0, size, depth: 0.0, rate: 0.3, dense: 1.0 });
            let mut n = super::super::Noise(3);
            let y: Vec<f32> = (0..48_000 * 4).map(|i| t.next(if i < 2400 { [n.next(); 2] } else { [0.0; 2] })[0]).collect();
            let db = |at: f32| {
                let a = (at * 48_000.0) as usize;
                10.0 * (y[a..a + 4800].iter().map(|v| v * v).sum::<f32>() / 4800.0).log10()
            };
            let fell = (db(0.3) - db(0.3 + secs * 0.5)) * 2.0;
            assert!((50.0..70.0).contains(&fell), "{secs} s, size {size}: {fell} dB");
        }
    }
}
