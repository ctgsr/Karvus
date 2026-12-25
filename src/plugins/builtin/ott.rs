//! OTT: three bands, each pushed down when loud and pulled up when quiet, so everything ends
//! near one level. Depth scales how much the gains move (not a dry / wet mix, which would
//! comb with the crossovers' phase).

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, gain_to_db, ms_coef, Biquad, Smoother};
use crate::plugins::MidiEvent;

const P: &[ParamDesc] = &[
    lin("Depth", 0.0, 100.0, 100.0, "%"),
    log("Time", 10.0, 1000.0, 100.0, "%"),
    lin("Upward", 0.0, 200.0, 100.0, "%"),
    lin("Downward", 0.0, 200.0, 100.0, "%"),
    log("Low split", 40.0, 500.0, 90.0, "Hz"),
    log("High split", 800.0, 10000.0, 2500.0, "Hz"),
    lin("Low gain", -24.0, 24.0, 0.0, "dB"),
    lin("Mid gain", -24.0, 24.0, 0.0, "dB"),
    lin("High gain", -24.0, 24.0, 0.0, "dB"),
    lin("Input", -24.0, 24.0, 0.0, "dB"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
pub const DEPTH: usize = 0;
const TIME: usize = 1;
pub const UP: usize = 2;
pub const DOWN: usize = 3;
pub const LOW_X: usize = 4;
pub const HIGH_X: usize = 5;
pub const GAINS: usize = 6;
const INPUT: usize = 9;
const OUTPUT: usize = 10;

/// Meters: level (dB) and gain (dB) of the low, mid and high band.
pub const M_LEVEL: usize = 0;
pub const M_GAIN: usize = 3;

pub static DESC: Desc = Desc {
    id: "karvus.ott",
    name: "OTT",
    category: "Mixing",
    instrument: false,
    help: "Three bands, each turned down when loud and up when quiet: dense, bright and in your face. Turn Depth down for less of it.",
    params: P,
    meters: 6,
    scope: 0,
    new: || Box::new(Ott::default()),
};

/// One band: thresholds (dB), the level it brings a sound to, attack and release (ms).
pub struct Band {
    pub down: f32,
    pub up: f32,
    makeup: f32,
    attack: f32,
    release: f32,
}
pub const BANDS: [Band; 3] = [
    Band { down: -34.0, up: -41.0, makeup: 10.0, attack: 48.0, release: 280.0 },
    Band { down: -30.0, up: -42.0, makeup: 6.0, attack: 22.0, release: 280.0 },
    Band { down: -36.0, up: -41.0, makeup: 10.0, attack: 14.0, release: 130.0 },
];
/// Most a quiet sound is raised, and the level under which that fades (so silence stays so).
const MOST_UP: f32 = 30.0;
const FLOOR: f32 = -75.0;

/// Gain (dB) of band `b` at level `x` dB, with the amounts of each direction (1 = as is).
pub fn curve_db(b: usize, x: f32, up: f32, down: f32) -> f32 {
    let b = &BANDS[b];
    if x > b.down {
        // nearly a limiter
        -(x - b.down) * 0.98 * down.min(1.0) - (x - b.down) * 0.15 * (down - 1.0).max(0.0)
    } else if x < b.up {
        let g = ((b.up - x) * 0.76).min(MOST_UP) * up;
        g * ((x - (FLOOR - 25.0)) / 25.0).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// A 24 dB/octave Linkwitz-Riley split of one channel: low + high is an all-pass.
#[derive(Clone, Default)]
pub struct Split {
    lo: [Biquad; 2],
    hi: [Biquad; 2],
}

impl Split {
    pub fn set(&mut self, f: f32, sr: f32) {
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let f = f.min(sr * 0.45);
        for k in 0..2 {
            self.lo[k].c = biquad_coeffs(0, f, q, 0.0, sr);
            self.hi[k].c = biquad_coeffs(1, f, q, 0.0, sr);
        }
    }
    /// Go on from the state of `o` with these frequencies.
    pub fn keep(&mut self, o: &Split) {
        for (a, b) in self.lo.iter_mut().zip(&o.lo).chain(self.hi.iter_mut().zip(&o.hi)) {
            let c = a.c;
            *a = *b;
            a.c = c;
        }
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> (f32, f32) {
        let [a, b] = &mut self.lo;
        let [c, d] = &mut self.hi;
        (b.next(a.next(x)), d.next(c.next(x)))
    }
}

/// Three bands of one channel that add up flat.
#[derive(Clone, Default)]
pub struct ThreeBands {
    pub(super) a: Split,
    pub(super) b: Split,
    /// The low band goes through the second split's phase too.
    pub(super) same: Biquad,
}

impl ThreeBands {
    pub fn set(&mut self, low: f32, high: f32, sr: f32) {
        let high = high.max(low * 1.2);
        self.a.set(low, sr);
        self.b.set(high, sr);
        self.same.c = biquad_coeffs(7, high.min(sr * 0.45), std::f32::consts::FRAC_1_SQRT_2, 0.0, sr);
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> [f32; 3] {
        let (l, r) = self.a.next(x);
        let (m, h) = self.b.next(r);
        [self.same.next(l), m, h]
    }
}

#[derive(Default)]
struct Ott {
    sr: f32,
    split: [ThreeBands; 2],
    at: (f32, f32),
    env: [f32; 3],
    gain: [Smoother; 3],
    io: [Smoother; 2],
}

impl Dsp for Ott {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        self.gain.iter_mut().chain(self.io.iter_mut()).for_each(|s| s.reset(sr, 5.0));
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        if self.at != (p[LOW_X], p[HIGH_X]) {
            self.at = (p[LOW_X], p[HIGH_X]);
            self.split.iter_mut().for_each(|s| s.set(p[LOW_X], p[HIGH_X], self.sr));
        }
        let (depth, up, down) = (p[DEPTH] / 100.0, p[UP] / 100.0, p[DOWN] / 100.0);
        let time = p[TIME] / 100.0;
        let co: [(f32, f32); 3] = std::array::from_fn(|b| (ms_coef(self.sr, BANDS[b].attack * time * 0.2), ms_coef(self.sr, BANDS[b].release * time * 0.5)));
        let (gi, go) = (db_to_gain(p[INPUT]), db_to_gain(p[OUTPUT]));
        let mut g_db = [0.0f32; 3];
        let [ol, or] = output;
        for i in 0..ol.len() {
            let g = self.io[0].next(gi);
            let l = self.split[0].next(input[0][i] * g);
            let r = self.split[1].next(input[1][i] * g);
            let (mut yl, mut yr) = (0.0, 0.0);
            for b in 0..3 {
                let x = l[b].abs().max(r[b].abs());
                let e = &mut self.env[b];
                let c = if x > *e { co[b].0 } else { co[b].1 };
                *e = x + (*e - x) * c;
                // (the level changes slowly next to a sample: every 8th is enough)
                if i % 8 == 0 {
                    let lvl = gain_to_db(*e);
                    // the extra level fades out with the sound, like the upward part
                    let extra = BANDS[b].makeup * ((lvl - (FLOOR - 25.0)) / 25.0).clamp(0.0, 1.0);
                    g_db[b] = (curve_db(b, lvl, up, down) + extra) * depth + p[GAINS + b];
                    cx.shared.set_meter(M_LEVEL + b, lvl.max(-120.0));
                    cx.shared.set_meter(M_GAIN + b, g_db[b]);
                    g_db[b] = db_to_gain(g_db[b]);
                }
                let g = self.gain[b].next(g_db[b]);
                yl += l[b] * g;
                yr += r[b] * g;
            }
            let g = self.io[1].next(go);
            ol[i] = yl * g;
            or[i] = yr * g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};

    #[test]
    fn brings_levels_together() {
        for hz in [50.0, 700.0, 7000.0] {
            let out = |amp: f32| rms(&render("karvus.ott", &[], &sine(hz, 1.0, amp, 48000)).channels[0][24000..]);
            let (quiet, loud) = (out(0.002), out(0.7));
            let spread = 20.0 * (loud / quiet).log10();
            assert!(spread > 0.0 && spread < 22.0, "{hz} Hz: 51 dB apart came out {spread} dB apart");
            assert!(quiet > 0.002, "{hz} Hz: quiet sounds go up");
        }
        assert_eq!(rms(&render("karvus.ott", &[], &crate::audio::AudioBuf::new(2, 9600, 48000)).channels[0]), 0.0);
    }

    #[test]
    fn no_depth_is_flat() {
        for hz in [40.0, 90.0, 400.0, 2500.0, 9000.0] {
            let y = render("karvus.ott", &[("Depth", 0.0)], &sine(hz, 1.0, 0.5, 48000));
            let g = tone_level(&y.channels[0], hz, 48000) / 0.5;
            assert!((g - 1.0).abs() < 0.02, "{hz} Hz: {g}");
        }
    }
}
