//! What age does to a machine: a wobbling speed, holes in the sound, dust. All from fixed
//! seeds, so a song sounds the same every time.

use super::{ms_coef, Noise};

/// The changing speed of a motor, as a delay that wanders (samples).
#[derive(Clone, Copy)]
pub struct Wobble {
    noise: Noise,
    t: f64,
    /// Random parts, slow and quick, each smoothed twice.
    slow: [f32; 2],
    quick: [f32; 2],
    sr: f32,
}

impl Default for Wobble {
    fn default() -> Self {
        Self::new(48_000.0, 0x3A7E_11C5)
    }
}

impl Wobble {
    pub fn new(sr: f32, seed: u32) -> Self {
        Self { noise: Noise(seed), t: 0.0, slow: [0.0; 2], quick: [0.0; 2], sr }
    }
    /// `wow` and `flutter`: the farthest it strays, in ms. The result lies in 0 to twice their sum.
    #[inline]
    pub fn next(&mut self, wow: f32, flutter: f32) -> f32 {
        self.t += 1.0 / self.sr as f64;
        let r = self.noise.next();
        let smooth = |s: &mut [f32; 2], hz: f32| {
            let k = 2.0 * std::f32::consts::PI * hz / self.sr;
            s[0] += (r - s[0]) * k;
            s[1] += (s[0] - s[1]) * k;
            // (what smoothing takes from noise, given back)
            s[1] / (0.4 * k.sqrt())
        };
        let (a, b) = (smooth(&mut self.slow, 0.8).clamp(-1.0, 1.0), smooth(&mut self.quick, 9.0).clamp(-1.0, 1.0));
        let turn = |hz: f64| (self.t * hz * std::f64::consts::TAU).sin() as f32;
        let w = 0.45 * turn(0.55) + 0.2 * turn(1.31) + 0.35 * a;
        let f = 0.4 * turn(6.1) + 0.2 * turn(9.7) + 0.4 * b;
        ((1.0 + w) * wow + (1.0 + f) * flutter).max(0.0) * 0.001 * self.sr
    }
}

/// Moments when the tape doesn't touch the head.
#[derive(Clone, Copy)]
pub struct Drops {
    noise: Noise,
    left: f32,
    depth: f32,
    now: f32,
    go: f32,
    sr: f32,
}

impl Drops {
    pub fn new(sr: f32, seed: u32) -> Self {
        Self { noise: Noise(seed), left: 0.0, depth: 0.0, now: 0.0, go: ms_coef(sr, 6.0), sr }
    }
    /// How much is missing now (0 to 1), with `rate` holes a second.
    #[inline]
    pub fn next(&mut self, rate: f32) -> f32 {
        let r = 0.5 + 0.5 * self.noise.next();
        if self.left > 0.0 {
            self.left -= 1.0;
        } else if r < rate / self.sr {
            self.left = (0.02 + 0.13 * (0.5 + 0.5 * self.noise.next())) * self.sr;
            self.depth = 0.4 + 0.6 * (0.5 + 0.5 * self.noise.next());
        }
        let to = if self.left > 0.0 { self.depth } else { 0.0 };
        self.now = to + (self.now - to) * self.go;
        self.now
    }
}

/// Clicks at random moments, few of them loud.
#[derive(Clone, Copy)]
pub struct Specks {
    noise: Noise,
    v: f32,
    body: f32,
    fall: f32,
    sr: f32,
}

impl Specks {
    pub fn new(sr: f32, seed: u32) -> Self {
        Self { noise: Noise(seed), v: 0.0, body: 0.0, fall: 0.0, sr }
    }
    /// `rate` a second.
    #[inline]
    pub fn next(&mut self, rate: f32) -> f32 {
        if 0.5 + 0.5 * self.noise.next() < rate / self.sr {
            let loud = 0.5 + 0.5 * self.noise.next();
            self.v = loud * loud * loud * if self.noise.next() > 0.0 { 1.0 } else { -1.0 };
            self.fall = ms_coef(self.sr, 0.05 + 0.5 * (0.5 + 0.5 * self.noise.next()));
        }
        let x = self.v;
        self.v *= self.fall;
        // (a little rounder than one sample)
        self.body += (x - self.body) * (18_000.0 / self.sr).min(1.0);
        self.body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wobbles_within_its_bounds() {
        let sr = 48_000.0;
        let mut w = Wobble::new(sr, 5);
        let v: Vec<f32> = (0..480_000).map(|_| w.next(2.0, 0.2)).collect();
        let (lo, hi) = v.iter().fold((f32::MAX, 0.0f32), |(a, b), x| (a.min(*x), b.max(*x)));
        assert!(lo >= 0.0 && hi <= 4.4 * 48.0, "{lo} {hi}");
        assert!(hi - lo > 1.5 * 48.0, "{lo} {hi}");
        // no jumps: the speed changes by a few percent at most
        assert!(v.windows(2).all(|p| (p[1] - p[0]).abs() < 0.06));
    }

    #[test]
    fn holes_and_specks_come_as_often_as_asked() {
        let mut d = Drops::new(48_000.0, 9);
        let mut holes = 0;
        let mut before = 0.0;
        for _ in 0..48_000 * 60 {
            let v = d.next(2.0);
            holes += (v > 0.2 && before <= 0.2) as usize;
            before = v;
        }
        assert!((70..130).contains(&holes), "{holes}");
        let mut s = Specks::new(48_000.0, 9);
        assert!((0..48_000).map(|_| s.next(0.0)).all(|v| v == 0.0));
        assert!((0..48_000).any(|_| s.next(20.0).abs() > 0.01));
    }
}
