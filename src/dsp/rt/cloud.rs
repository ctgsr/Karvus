//! Many short pieces of what was heard lately, each at its own place, speed and side.

use super::shift::Past;
use super::tank::rise;

#[derive(Clone, Copy, Default)]
struct Grain {
    /// Where it reads (`Past` time), and how far it moves per sample.
    at: f64,
    rate: f64,
    t: f32,
    step: f32,
    edge: f32,
    gain: [f32; 2],
}

pub const MOST: usize = 32;

#[derive(Default)]
pub struct Cloud {
    pub past: Past,
    room: f64,
    all: [Grain; MOST],
}

/// A piece to begin now.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    /// How far back it starts, samples.
    pub ago: f32,
    /// Speed: 1 as it was, 2 an octave up, below 0 backwards.
    pub rate: f32,
    pub len: f32,
    /// The part of it that fades in, and out (0 to 0.5).
    pub edge: f32,
    pub gain: [f32; 2],
}

impl Cloud {
    /// Remembers `n` samples. Allocates: call from `reset`.
    pub fn resize(&mut self, n: usize) {
        *self = Self { room: n as f64, ..Default::default() };
        self.past.resize(n);
    }
    pub fn playing(&self) -> usize {
        self.all.iter().filter(|g| g.step > 0.0).count()
    }
    /// Begins a piece, moved to where there is sound for all of it. Nothing happens when all
    /// the grains are taken.
    pub fn start(&mut self, p: Piece) {
        let Some(g) = self.all.iter_mut().find(|g| g.step <= 0.0) else { return };
        let len = p.len.max(16.0);
        let rate = p.rate.clamp(-8.0, 8.0);
        // (it can't overtake the present, nor fall out of the memory)
        let near = Past::EDGE + 1.0 + (rate - 1.0).max(0.0) * len;
        let far = (self.room as f32 - Past::EDGE - 4.0 - (1.0 - rate).max(0.0) * len).max(near);
        let ago = p.ago.clamp(near, far);
        *g = Grain { at: self.past.now() as f64 - ago as f64, rate: rate as f64, t: 0.0, step: 1.0 / len, edge: p.edge.clamp(0.01, 0.5), gain: p.gain };
    }
    /// All pieces together. Call once for each sample pushed into `past`.
    #[inline]
    pub fn next(&mut self) -> [f32; 2] {
        let mut y = [0.0; 2];
        for g in self.all.iter_mut().filter(|g| g.step > 0.0) {
            let w = rise(g.t.min(1.0 - g.t) / g.edge);
            let v = self.past.read(g.at);
            y[0] += v[0] * w * g.gain[0];
            y[1] += v[1] * w * g.gain[1];
            g.at += g.rate;
            g.t += g.step;
            if g.t >= 1.0 {
                g.step = 0.0;
            }
        }
        y
    }
}

/// Gains of a place between left (-1) and right (1), as loud everywhere.
#[inline]
pub fn pan(at: f32) -> [f32; 2] {
    let a = (at.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    [a.cos() * std::f32::consts::SQRT_2, a.sin() * std::f32::consts::SQRT_2]
}
