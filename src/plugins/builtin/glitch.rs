//! Lo-fi and harmonic effects: Bitcrusher, Distortion, Ring mod and Frequency shifter.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{db_to_gain, sane, Biquad, DcBlock, Hilbert, Noise, Oversampler, Smoother};
use crate::plugins::MidiEvent;
use std::f32::consts::TAU;

// ---------------------------------------------------------------- bitcrusher

const CRUSH_P: &[ParamDesc] = &[
    lin("Bits", 1.0, 16.0, 8.0, "bit"),
    log("Rate", 100.0, 48000.0, 11025.0, "Hz"),
    lin("Jitter", 0.0, 100.0, 0.0, "%"),
    toggle("Smooth", false),
    lin("Drive", 0.0, 24.0, 0.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static CRUSH: Desc = Desc {
    id: "karvus.crush",
    name: "Bitcrusher",
    category: "Glitch",
    instrument: false,
    help: "Fewer bits and a lower sample rate: the crunchy old-sampler sound. Jitter wobbles the rate; Smooth filters the steps (old DAC) instead of leaving them raw.",
    params: CRUSH_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Crush::default()),
};

#[derive(Default)]
struct Crush {
    hold: [f32; 2],
    phase: f32,
    noise: Noise,
    jit: f32,
    smooth: [Biquad; 2],
    smooth_f: f32,
    sr: f32,
}

impl Dsp for Crush {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, phase: 1.0, ..Default::default() };
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        // fractional bits: the step size moves smoothly between whole bit depths
        let levels = 2f32.powf(p[0] - 1.0);
        let rate = p[1].min(sr);
        let jitter = p[2] / 100.0;
        let drive = db_to_gain(p[4]);
        let wet = p[5] / 100.0;
        let smooth = p[3] > 0.5;
        if smooth && self.smooth_f != rate {
            self.smooth_f = rate;
            let c = biquad_coeffs(0, (rate * 0.45).min(sr * 0.45), 0.707, 0.0, sr);
            for b in self.smooth.iter_mut() {
                b.c = c;
            }
        }
        let [ol, or] = output;
        for i in 0..ol.len() {
            self.phase += rate * (1.0 + self.jit) / sr;
            if self.phase >= 1.0 {
                self.phase -= self.phase.floor();
                // a new sample: quantise it
                for c in 0..2 {
                    let x = (input[c][i] * drive).clamp(-1.0, 1.0);
                    self.hold[c] = (x * levels).round() / levels;
                }
                self.jit = jitter * 0.9 * self.noise.next();
            }
            for c in 0..2 {
                let mut y = self.hold[c];
                if smooth {
                    y = self.smooth[c].next(y);
                }
                let x = input[c][i];
                let out = x + (y - x) * wet;
                if c == 0 {
                    ol[i] = out;
                } else {
                    or[i] = out;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- distortion

pub const DIST_TYPES: &[&str] = &["Soft clip", "Hard clip", "Fold", "Tube", "Rectify", "Bit flip"];

const DIST_P: &[ParamDesc] = &[
    choice("Type", DIST_TYPES, 0.0),
    lin("Drive", 0.0, 48.0, 12.0, "dB"),
    lin("Bias", -1.0, 1.0, 0.0, ""),
    log("Tone", 500.0, 20000.0, 12000.0, "Hz"),
    lin("Output", -24.0, 12.0, -6.0, "dB"),
    toggle("Oversample", true),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static DISTORTION: Desc = Desc {
    id: "karvus.distortion",
    name: "Distortion",
    category: "Glitch",
    instrument: false,
    help: "Soft and hard clipping, wave folding, tube asymmetry, rectifying and bit flipping. Oversampling keeps the harsh ones from aliasing.",
    params: DIST_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Distortion::default()),
};

/// The transfer curves.
#[inline]
pub fn shape(ty: usize, x: f32, bias: f32) -> f32 {
    let x = x + bias;
    match ty {
        0 => x.tanh(),
        1 => x.clamp(-1.0, 1.0),
        2 => {
            // fold back into −1..1 (triangle-wave folding)
            let t = (x + 1.0).rem_euclid(4.0);
            if t < 2.0 { t - 1.0 } else { 3.0 - t }
        }
        3 => {
            // asymmetric: the positive side saturates earlier
            if x >= 0.0 { (x * 1.4).tanh() / 1.4f32.tanh() * 0.95 } else { x / (1.0 + 0.4 * x.abs()) * 1.05 }.clamp(-1.5, 1.5)
        }
        4 => x.tanh().abs() * 2.0 - 1.0,
        _ => {
            // flip the low bits of a 12-bit version of the signal
            let q = (x.clamp(-1.0, 1.0) * 2047.0) as i32;
            (q ^ 0x55) as f32 / 2047.0
        }
    }
}

#[derive(Default)]
struct Distortion {
    os: [Oversampler; 2],
    tone: [Biquad; 2],
    tone_f: f32,
    dc: [DcBlock; 2],
    drive: Smoother,
    sr: f32,
}

impl Dsp for Distortion {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for o in self.os.iter_mut() {
            o.reset(sr);
        }
        for d in self.dc.iter_mut() {
            d.reset(sr);
        }
        self.drive.reset(sr, 20.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let ty = (p[0].round() as usize).min(DIST_TYPES.len() - 1);
        let bias = p[2] * 0.5;
        let out_g = db_to_gain(p[4]);
        let os = p[5] > 0.5;
        let wet = p[6] / 100.0;
        if self.tone_f != p[3] {
            self.tone_f = p[3];
            let c = biquad_coeffs(0, p[3].min(self.sr * 0.45), 0.707, 0.0, self.sr);
            for t in self.tone.iter_mut() {
                t.c = c;
            }
        }
        // the bias's own offset is removed so silence stays silent
        let rest = shape(ty, 0.0, bias);
        let [ol, or] = output;
        let drive_to = db_to_gain(p[1]);
        for i in 0..ol.len() {
            let drive = self.drive.next(drive_to);
            for c in 0..2 {
                let x = input[c][i];
                let f = |v: f32| shape(ty, v * drive, bias) - rest;
                let mut y = if os { self.os[c].run(x, f) } else { f(x) };
                y = self.dc[c].next(self.tone[c].next(sane(y))) * out_g;
                let out = x + (y - x) * wet;
                if c == 0 {
                    ol[i] = out;
                } else {
                    or[i] = out;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- ring mod

const RING_P: &[ParamDesc] = &[
    log("Frequency", 1.0, 5000.0, 220.0, "Hz"),
    choice("Shape", &["Sine", "Triangle", "Square"], 0.0),
    lin("Stereo", 0.0, 180.0, 0.0, "°"),
    log("Drift", 0.0, 1000.0, 0.0, "Hz"),
    log("Drift rate", 0.05, 20.0, 1.0, "Hz"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static RINGMOD: Desc = Desc {
    id: "karvus.ringmod",
    name: "Ring mod",
    category: "Glitch",
    instrument: false,
    help: "Multiplies the sound by an oscillator: metallic, bell-like, Dalek voices. Low frequencies become a tremolo. Drift sweeps the oscillator.",
    params: RING_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Ring::default()),
};

#[derive(Default)]
struct Ring {
    phase: f32,
    drift: f32,
    sr: f32,
}

fn osc(shape: usize, ph: f32) -> f32 {
    let ph = ph.rem_euclid(1.0);
    match shape {
        0 => (ph * TAU).sin(),
        1 => 1.0 - 4.0 * (ph - 0.5).abs(),
        _ => {
            if ph < 0.5 { 1.0 } else { -1.0 }
        }
    }
}

impl Dsp for Ring {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let shape = p[1].round() as usize;
        let off = p[2] / 360.0;
        let wet = p[5] / 100.0;
        let [ol, or] = output;
        for i in 0..ol.len() {
            self.drift = (self.drift + p[4] / self.sr).fract();
            let f = (p[0] + p[3] * (self.drift * TAU).sin()).max(0.0);
            self.phase = (self.phase + f / self.sr).fract();
            let (ml, mr) = (osc(shape, self.phase), osc(shape, self.phase + off));
            let (l, r) = (input[0][i], input[1][i]);
            ol[i] = l + (l * ml - l) * wet;
            or[i] = r + (r * mr - r) * wet;
        }
    }
}

// ---------------------------------------------------------------- frequency shifter

const SHIFT_P: &[ParamDesc] = &[
    lin("Shift", -2000.0, 2000.0, 100.0, "Hz"),
    lin("Fine", -50.0, 50.0, 0.0, "Hz"),
    lin("Spread", 0.0, 100.0, 0.0, "%"),
    lin("Feedback", 0.0, 95.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static FREQSHIFT: Desc = Desc {
    id: "karvus.freqshift",
    name: "Frequency shifter",
    category: "Glitch",
    instrument: false,
    help: "Moves every frequency by the same number of Hz, so harmonics stop being harmonic: from a subtle shimmer to clangorous robots. Spread shifts the right side the other way; feedback makes barber-pole spirals.",
    params: SHIFT_P,
    meters: 0,
    scope: 0,
    new: || Box::new(FreqShift::default()),
};

#[derive(Default)]
struct FreqShift {
    h: [Hilbert; 2],
    phase: [f64; 2],
    fb: [f32; 2],
    dc: [DcBlock; 2],
    sr: f32,
}

impl Dsp for FreqShift {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for d in self.dc.iter_mut() {
            d.reset(sr);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let shift = p[0] + p[1];
        let spread = p[2] / 100.0;
        let shifts = [shift, shift * (1.0 - 2.0 * spread)];
        let fb = p[3] / 100.0;
        let wet = p[4] / 100.0;
        let [ol, or] = output;
        for i in 0..ol.len() {
            for c in 0..2 {
                let x = input[c][i];
                let (re, im) = self.h[c].next(x + self.fb[c] * fb);
                self.phase[c] = (self.phase[c] + shifts[c] as f64 / self.sr as f64).rem_euclid(1.0);
                let w = self.phase[c] as f32 * TAU;
                let y = sane(re * w.cos() + im * w.sin());
                self.fb[c] = self.dc[c].next(y);
                let out = x + (y - x) * wet;
                if c == 0 {
                    ol[i] = out;
                } else {
                    or[i] = out;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};

    #[test]
    fn crush_steps_and_rate() {
        let x = sine(100.0, 0.25, 0.9, 48000);
        // 2 bits: only a few distinct values
        let y = render("karvus.crush", &[("Bits", 2.0), ("Rate", 48000.0)], &x);
        let mut vals: Vec<i32> = y.channels[0].iter().map(|v| (v * 1000.0).round() as i32).collect();
        vals.sort_unstable();
        vals.dedup();
        assert!(vals.len() <= 5, "values {vals:?}");
        // 1 kHz rate: a 3 kHz tone folds down (aliases) to 1 kHz-ish images, not 3 kHz
        let x = sine(3000.0, 0.25, 0.5, 48000);
        let y = render("karvus.crush", &[("Bits", 16.0), ("Rate", 4000.0)], &x);
        assert!(tone_level(&y.channels[0], 1000.0, 48000) > 0.1, "alias at 1 kHz");
    }

    #[test]
    fn distortion_types_stay_bounded() {
        let x = sine(220.0, 0.3, 0.8, 48000);
        for ty in 0..super::DIST_TYPES.len() {
            let y = render("karvus.distortion", &[("Type", ty as f32), ("Drive", 36.0), ("Output", 0.0)], &x);
            let peak = y.channels[0].iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(peak.is_finite() && peak < 3.0 && rms(&y.channels[0][4800..]) > 0.05, "{}: peak {peak}", super::DIST_TYPES[ty]);
        }
        // silence stays silent, even with bias
        let x = sine(220.0, 0.2, 0.0, 48000);
        let y = render("karvus.distortion", &[("Type", 3.0), ("Bias", 0.8)], &x);
        assert!(rms(&y.channels[0][4800..]) < 1e-3);
        // oversampling: a hard-clipped 5 kHz tone aliases less
        let x = sine(5000.0, 0.3, 0.8, 48000);
        let alias = |os: f32| {
            let y = render("karvus.distortion", &[("Type", 1.0), ("Drive", 30.0), ("Oversample", os), ("Tone", 20000.0)], &x);
            // 5th harmonic (25 kHz) folds to 23 kHz; 7th (35 kHz) to 13 kHz
            tone_level(&y.channels[0], 13000.0, 48000)
        };
        let (raw, os) = (alias(0.0), alias(1.0));
        assert!(os < raw * 0.3, "aliasing {raw} -> {os}");
    }

    #[test]
    fn ring_and_shift() {
        // ring mod 440 x 100 Hz: 340 and 540, no 440
        let x = sine(440.0, 0.3, 0.5, 48000);
        let y = render("karvus.ringmod", &[("Frequency", 100.0)], &x);
        let (c, lo, hi) = (tone_level(&y.channels[0], 440.0, 48000), tone_level(&y.channels[0], 340.0, 48000), tone_level(&y.channels[0], 540.0, 48000));
        assert!(lo > 0.1 && hi > 0.1 && c < 0.01, "ring: 340 {lo} 440 {c} 540 {hi}");
        // shift +150: 590 only
        let y = render("karvus.freqshift", &[("Shift", 150.0)], &x);
        let (a, b, img) = (tone_level(&y.channels[0], 590.0, 48000), tone_level(&y.channels[0], 440.0, 48000), tone_level(&y.channels[0], 290.0, 48000));
        assert!(a > 0.4 && b < 0.02 && img < 0.02, "shift: 590 {a} 440 {b} 290 {img}");
    }
}
