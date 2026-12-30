//! A partial that rings: the bricks of struck bodies and of resonators.

use std::f32::consts::TAU;

/// One damped wave, set going by whatever is fed to it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ring {
    re: f32,
    im: f32,
    /// Its turn from sample to sample, and what it keeps.
    c: f32,
    s: f32,
    pub gain: f32,
}

impl Ring {
    /// `secs`: until it is 60 dB down. Keeps ringing on. A partial out of range is silent.
    pub fn set(&mut self, hz: f32, secs: f32, gain: f32, sr: f32) {
        if !(10.0..sr * 0.45).contains(&hz) {
            *self = Self::default();
            return;
        }
        let r = (-6.908 / (secs.max(0.002) * sr)).exp();
        let (s, c) = (TAU * hz / sr).sin_cos();
        (self.c, self.s) = (c * r, s * r);
        // between "as loud when it has built up" (1 - r) and "as loud when struck" (1): noise
        // comes out about as loud for any decay
        self.gain = gain * (1.0 - r).sqrt() * 0.35;
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        let re = self.re * self.c - self.im * self.s + x;
        self.im = self.re * self.s + self.im * self.c;
        self.re = re;
        // (sine phase: it starts at zero, without a click)
        self.im * self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_rings_as_long_as_asked() {
        let mut r = Ring::default();
        r.set(440.0, 0.5, 1.0, 48_000.0);
        let y: Vec<f32> = (0..48_000).map(|i| r.next(if i == 0 { 1.0 } else { 0.0 })).collect();
        let top = |a: usize| y[a..a + 480].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let fall = 20.0 * (top(12_000) / top(0)).log10();
        assert!((fall + 30.0).abs() < 1.0, "{fall}");
    }
}
