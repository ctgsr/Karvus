//! Gains that keep a level: a limiter that looks ahead, and the curve of a compressor.

use super::{ms_coef, BoxMean, Delay, SlidingMin};

/// Keeps peaks under a ceiling, `latency()` samples late.
#[derive(Default)]
pub struct Peak {
    late: usize,
    line: [Delay; 2],
    hold: SlidingMin,
    mean: BoxMean,
    g: f32,
    release: f32,
}

impl Peak {
    /// Allocates: call from `reset`.
    pub fn resize(&mut self, ahead_ms: f32, release_ms: f32, sr: f32) {
        let n = ((ahead_ms * 0.001 * sr) as usize).max(1);
        self.late = n;
        self.line.iter_mut().for_each(|d| d.resize(n));
        self.hold.resize(n + 1);
        self.mean.resize(n + 1, 1.0);
        (self.g, self.release) = (1.0, ms_coef(sr, release_ms));
    }
    pub fn latency(&self) -> usize {
        self.late
    }
    /// The gain it used last.
    pub fn gain(&self) -> f32 {
        self.g
    }
    #[inline]
    pub fn next(&mut self, x: [f32; 2], ceiling: f32) -> [f32; 2] {
        let top = x[0].abs().max(x[1].abs());
        let held = self.hold.push(if top > ceiling { ceiling / top } else { 1.0 });
        let smooth = self.mean.push(held);
        self.g = if smooth < self.g { smooth } else { smooth + (self.g - smooth) * self.release };
        [0, 1].map(|c| (self.line[c].push(x[c]) * self.g).clamp(-ceiling, ceiling))
    }
}

/// How many dB a compressor changes a level of `db` by, with a soft knee of `knee` dB.
#[inline]
pub fn squeeze(db: f32, threshold: f32, ratio: f32, knee: f32) -> f32 {
    let over = db - threshold;
    let k = 1.0 / ratio.max(1.0) - 1.0;
    if over <= -knee * 0.5 {
        0.0
    } else if over < knee * 0.5 {
        k * (over + knee * 0.5).powi(2) / (2.0 * knee)
    } else {
        k * over
    }
}
