//! The curves that the drives share. Each stays within about 1, whatever comes in.

use crate::dsp::rt::saturate;

/// What the bands and stages offer.
pub(super) const CURVES: &[&str] = &["Soft", "Hard", "Fold", "Diode", "Rectify", "Steps", "Gap"];

#[inline]
pub(super) fn curve(kind: usize, x: f32) -> f32 {
    match kind {
        0 => x / (1.0 + x * x).sqrt(),
        1 => x.clamp(-1.0, 1.0),
        2 => (x * std::f32::consts::FRAC_PI_2).sin(),
        // one way it gives in, the other it stops early
        3 => {
            if x > 0.0 {
                1.0 - (-x).exp()
            } else {
                (x * 1.4).max(-0.45)
            }
        }
        4 => 1.5 * saturate(x.abs()) - 0.5 * saturate(x.abs() * 0.5),
        5 => (saturate(x) * 5.0).round() / 5.0,
        _ => {
            let over = (x.abs() - 0.15).max(0.0);
            saturate(over * 1.3).copysign(x)
        }
    }
}

/// How much quieter a driven sound is made, so that Drive changes the sound more than the level.
#[inline]
pub(super) fn makeup(drive: f32) -> f32 {
    1.0 / (0.3 + 0.7 * drive.max(0.0).powf(0.7))
}

/// Darker below 0, brighter above, turning around `hz`: the gains of a tilt of up to 12 dB.
#[derive(Clone, Copy, Default)]
pub(super) struct Tilt {
    low: f32,
    k: f32,
    gains: [f32; 2],
}

impl Tilt {
    pub fn set(&mut self, tone: f32, hz: f32, sr: f32) {
        self.k = 1.0 - (-std::f32::consts::TAU * hz / sr).exp();
        let g = crate::dsp::rt::db_to_gain(tone * 0.12);
        self.gains = [1.0 / g, g];
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        self.low += (x - self.low) * self.k;
        self.low * self.gains[0] + (x - self.low) * self.gains[1]
    }
}
