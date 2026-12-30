//! A sound split into bands that add up to it again.

use super::{Biquad, BYPASS};
use crate::dsp::effects::biquad_coeffs;

pub const MOST: usize = 5;
const CUTS: usize = MOST - 1;
const Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Linkwitz-Riley crossovers (24 dB an octave) for one channel, 1 to 5 bands. The bands
/// together have a flat response; only the phase turns at each crossover.
#[derive(Clone, Copy, Default)]
pub struct Split {
    cuts: usize,
    low: [[Biquad; 2]; CUTS],
    high: [[Biquad; 2]; CUTS],
    /// What the band below went without: the turn of every crossover above its own.
    turn: [[Biquad; CUTS]; CUTS],
    made: [f32; CUTS],
    sr: f32,
}

impl Split {
    /// Crossover frequencies, lowest first. Cheap when nothing changed.
    pub fn set(&mut self, cuts: &[f32], sr: f32) {
        let cuts = &cuts[..cuts.len().min(CUTS)];
        if cuts.len() == self.cuts && sr == self.sr && cuts.iter().zip(&self.made).all(|(a, b)| a == b) {
            return;
        }
        (self.cuts, self.sr) = (cuts.len(), sr);
        self.made[..cuts.len()].copy_from_slice(cuts);
        for (k, f) in cuts.iter().enumerate() {
            let f = f.clamp(10.0, sr * 0.45);
            for i in 0..2 {
                self.low[k][i].c = biquad_coeffs(0, f, Q, 0.0, sr);
                self.high[k][i].c = biquad_coeffs(1, f, Q, 0.0, sr);
            }
            for band in 0..CUTS {
                self.turn[band][k].c = if band < k { biquad_coeffs(7, f, Q, 0.0, sr) } else { BYPASS };
            }
        }
    }
    /// The bands of `x`, lowest first; those beyond the last are 0.
    #[inline]
    pub fn next(&mut self, x: f32) -> [f32; MOST] {
        let mut out = [0.0; MOST];
        let mut rest = x;
        for k in 0..self.cuts {
            let [a, b] = &mut self.low[k];
            let mut low = b.next(a.next(rest));
            let [a, b] = &mut self.high[k];
            rest = b.next(a.next(rest));
            for t in &mut self.turn[k][k + 1..self.cuts] {
                low = t.next(low);
            }
            out[k] = low;
        }
        out[self.cuts] = rest;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_add_up_flat() {
        for cuts in [&[][..], &[1000.0], &[200.0, 2000.0], &[90.0, 400.0, 1800.0, 7000.0]] {
            let mut s = Split::default();
            s.set(cuts, 48_000.0);
            let y: Vec<f32> = (0..32768).map(|i| s.next(if i == 0 { 1.0 } else { 0.0 }).iter().sum()).collect();
            let mut fft = crate::dsp::fft::Fft::new(32768);
            let mut spec = vec![Default::default(); fft.bins()];
            fft.forward(&y, &mut spec);
            for (k, c) in spec.iter().enumerate().skip(14).step_by(7) {
                let db = 20.0 * crate::dsp::fft::size(c).log10();
                assert!(db.abs() < 0.1, "{cuts:?}: {db} dB at {} Hz", k as f32 * 48_000.0 / 32768.0);
            }
        }
    }

    #[test]
    fn bands_hold_their_own() {
        let mut s = Split::default();
        s.set(&[200.0, 2000.0], 48_000.0);
        let mut e = [0.0f32; 3];
        for i in 0..24_000 {
            let b = s.next((2.0 * std::f32::consts::PI * 600.0 * i as f32 / 48_000.0).sin());
            for k in 0..3 {
                e[k] += b[k] * b[k];
            }
        }
        assert!(e[1] > 100.0 * e[0] && e[1] > 100.0 * e[2], "{e:?}");
    }
}
