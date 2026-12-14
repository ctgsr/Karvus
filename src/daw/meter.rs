// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Peak-marker ballistics ported to Rust from Zrythm (https://www.zrythm.org), `dsp/peak_dsp.cpp`
// and `frontends/gui/qquick/meter_processor.cpp`: Copyright (C) 2020-2026 Alexandros Theodotou
// <alex@zrythm.org>, AGPL-3.0-or-later with the Zrythm trademark terms. peak_dsp.cpp
// incorporates work by Fons Adriaensen (2008-2011) and Robin Gareus (2013), GPL-2.0-or-later.
// Changes for Karvus: driven by elapsed time per UI frame instead of per audio period, with
// both channels in one value.

//! Meter peak markers: the marker holds the highest level for 1.5 s, then falls back at
//! 5 dB/s; the held maximum (for numeric readouts) only rises until reset.

/// Seconds a new peak holds before falling back.
pub const HOLD: f32 = 1.5;
/// Fallback, in dB per second.
pub const FALL: f32 = 5.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct PeakMeter {
    /// The marker (linear amplitude), per channel.
    pub peak: [f32; 2],
    /// Seconds left before the marker falls.
    cnt: [f32; 2],
    /// The highest level since the last reset (both channels).
    pub hold: f32,
}

impl PeakMeter {
    /// Feed the peak level of the last `dt` seconds.
    pub fn feed(&mut self, v: [f32; 2], dt: f32) {
        let fall = 10f32.powf(-0.05 * FALL * dt);
        for k in 0..2 {
            let t = if v[k].is_finite() { v[k].abs() } else { 0.0 };
            if t >= self.peak[k] {
                self.peak[k] = t;
                self.cnt[k] = HOLD;
            } else if self.cnt[k] > 0.0 {
                self.cnt[k] -= dt;
            } else {
                // fall back, avoiding denormals
                self.peak[k] = self.peak[k] * fall + 1e-10;
            }
            if t > self.hold {
                self.hold = t;
            }
        }
    }

    pub fn reset_hold(&mut self) {
        self.hold = 0.0;
    }

    /// Anything still to draw?
    pub fn active(&self) -> bool {
        self.peak[0] > 1e-4 || self.peak[1] > 1e-4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peak holds for 1.5 s, then falls 5 dB per second; the held maximum stays.
    #[test]
    fn peak_holds_then_falls() {
        let mut m = PeakMeter::default();
        m.feed([1.0, 0.5], 0.01);
        for _ in 0..140 {
            m.feed([0.0; 2], 0.01);
        }
        assert_eq!(m.peak[0], 1.0, "still held at 1.4 s");
        for _ in 0..110 {
            m.feed([0.0; 2], 0.01);
        }
        // about one second of falling: -5 dB
        let db = 20.0 * m.peak[0].log10();
        assert!((-5.6..-4.4).contains(&db), "{db}");
        assert_eq!(m.hold, 1.0);
        m.reset_hold();
        assert_eq!(m.hold, 0.0);
    }
}
