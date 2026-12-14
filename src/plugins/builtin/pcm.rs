//! Vintage PCM: the sound of the sample ROMs in old drum machines, samplers and wave synths.
//! The signal is sampled at a low rate (with or without an anti-alias filter), coded the way
//! those chips stored it (linear, µ-law, A-law, 4-bit ADPCM or 1-bit delta), played back
//! through an imperfect DAC (mismatched bit weights) and a reconstruction filter.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{db_to_gain, Biquad, Noise};
use crate::plugins::MidiEvent;

pub const CODINGS: &[&str] = &["Linear", "µ-law", "A-law", "4-bit ADPCM", "1-bit delta"];
pub const OUT_FILTERS: &[&str] = &["None (raw steps)", "Gentle", "Steep"];

const P: &[ParamDesc] = &[
    choice("Coding", CODINGS, 1.0),
    lin("Bits", 2.0, 16.0, 8.0, "bit"),
    log("Rate", 2000.0, 48000.0, 26000.0, "Hz"),
    toggle("Anti-alias", false),
    choice("Output filter", OUT_FILTERS, 1.0),
    lin("Tone", 20.0, 100.0, 100.0, "%"),
    lin("DAC error", 0.0, 100.0, 15.0, "%"),
    lin("Noise floor", -120.0, -30.0, -90.0, "dB"),
    lin("Drift", 0.0, 100.0, 0.0, "%"),
    lin("Drive", -12.0, 24.0, 0.0, "dB"),
    lin("Output", -24.0, 12.0, 0.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static DESC: Desc = Desc {
    id: "karvus.pcm",
    name: "Vintage PCM",
    category: "Glitch",
    instrument: false,
    help: "Old sample-ROM sound: a low rate (aliasing unless Anti-alias is on), the chip's coding (µ-law and A-law keep quiet parts clean, ADPCM and delta smear), a DAC with uneven bits and its output filter. The presets are typical machines of the 80s and 90s.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Pcm::default()),
};

const MU: f32 = 255.0;
const A: f32 = 87.6;

fn compress(coding: usize, x: f32) -> f32 {
    let a = x.abs().min(1.0);
    let y = match coding {
        1 => (1.0 + MU * a).ln() / (1.0 + MU).ln(),
        2 => {
            if a < 1.0 / A {
                A * a / (1.0 + A.ln())
            } else {
                (1.0 + (A * a).ln()) / (1.0 + A.ln())
            }
        }
        _ => a,
    };
    y.copysign(x)
}

fn expand(coding: usize, y: f32) -> f32 {
    let a = y.abs().min(1.0);
    let x = match coding {
        1 => ((1.0 + MU).powf(a) - 1.0) / MU,
        2 => {
            let t = a * (1.0 + A.ln());
            if t < 1.0 { t / A } else { (t - 1.0).exp() / A }
        }
        _ => a,
    };
    x.copysign(y)
}

/// IMA ADPCM step sizes and index changes (the public algorithm).
const IMA_STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const IMA_INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// One channel of IMA ADPCM: encode a sample to 4 bits and return what the decoder plays.
#[derive(Clone, Copy, Debug, Default)]
pub struct Adpcm {
    pred: i32,
    index: i32,
}

impl Adpcm {
    pub fn code(&mut self, x: f32) -> f32 {
        self.encode(x).1
    }

    /// The 4-bit code for `x` and the sample a decoder rebuilds from it.
    pub fn encode(&mut self, x: f32) -> (u8, f32) {
        let s = (x.clamp(-1.0, 1.0) * 32767.0) as i32;
        let step = IMA_STEPS[self.index as usize];
        let mut diff = s - self.pred;
        let mut nib = 0;
        if diff < 0 {
            nib = 8;
            diff = -diff;
        }
        let mut delta = step >> 3;
        if diff >= step {
            nib |= 4;
            diff -= step;
            delta += step;
        }
        if diff >= step >> 1 {
            nib |= 2;
            diff -= step >> 1;
            delta += step >> 1;
        }
        if diff >= step >> 2 {
            nib |= 1;
            delta += step >> 2;
        }
        self.pred = if nib & 8 != 0 { self.pred - delta } else { self.pred + delta }.clamp(-32768, 32767);
        self.index = (self.index + IMA_INDEX[(nib & 7) as usize]).clamp(0, 88);
        (nib as u8, self.pred as f32 / 32768.0)
    }
}

/// One channel of a 1-bit adaptive delta modulator (CVSD-like).
#[derive(Clone, Copy, Debug)]
pub struct Delta {
    est: f32,
    step: f32,
    bits: u8,
}

impl Default for Delta {
    fn default() -> Self {
        Self { est: 0.0, step: 0.002, bits: 0 }
    }
}

impl Delta {
    pub fn code(&mut self, x: f32) -> f32 {
        let bit = (x > self.est) as u8;
        self.bits = ((self.bits << 1) | bit) & 7;
        // three equal bits in a row: the slope is too steep, take bigger steps
        if self.bits == 0 || self.bits == 7 {
            self.step = (self.step * 1.5).min(0.25);
        } else {
            self.step = (self.step * 0.92).max(0.0008);
        }
        self.est += if bit == 1 { self.step } else { -self.step };
        self.est = (self.est * 0.9995).clamp(-1.0, 1.0);
        self.est
    }
}

#[derive(Default)]
struct Pcm {
    sr: f32,
    phase: f32,
    hold: [f32; 2],
    adpcm: [Adpcm; 2],
    delta: [Delta; 2],
    pre: [[Biquad; 2]; 2],
    post: [[Biquad; 3]; 2],
    filt_key: (f32, f32, usize),
    /// Bit weights of the DAC (1 + error), drawn once from a fixed seed.
    weights: [f32; 16],
    weights_err: f32,
    noise: Noise,
    drift: f32,
    drift_target: f32,
    drift_count: u32,
}

impl Pcm {
    fn set_filters(&mut self, rate: f32, tone: f32, out: usize) {
        let key = (rate, tone, out);
        if key == self.filt_key {
            return;
        }
        self.filt_key = key;
        let nyq = self.sr * 0.45;
        let pre = biquad_coeffs(0, (rate * 0.45).min(nyq), 0.707, 0.0, self.sr);
        let post = biquad_coeffs(0, (rate * 0.45 * tone).min(nyq), if out == 2 { 0.9 } else { 0.707 }, 0.0, self.sr);
        for c in 0..2 {
            for b in self.pre[c].iter_mut() {
                b.c = pre;
            }
            for b in self.post[c].iter_mut() {
                b.c = post;
            }
        }
    }

    fn set_weights(&mut self, err: f32) {
        if err == self.weights_err {
            return;
        }
        self.weights_err = err;
        let mut n = Noise(0x5EED_1234);
        for (i, w) in self.weights.iter_mut().enumerate() {
            // the big bits are trimmed best on real chips: smaller errors there
            let scale = 1.0 / (1.0 + i as f32 * 0.15);
            *w = 1.0 + err * 0.08 * scale * n.next();
        }
    }

    /// Quantise `c` (-1..1) to `bits` and play it through the DAC.
    fn dac(&self, c: f32, bits: f32) -> f32 {
        let levels = 2f32.powf(bits - 1.0);
        let q = (c * levels).round().clamp(-levels, levels - 1.0);
        if self.weights_err <= 0.0 {
            return q / levels;
        }
        // offset binary, each bit with its own (slightly wrong) weight
        let nb = (bits.ceil() as usize).clamp(1, 16);
        let u = (q + levels).max(0.0) as u32;
        let mut v = 0.0;
        let mut ideal = 0.0;
        for i in 0..nb {
            let w = (1u32 << i) as f32;
            ideal += w;
            if u >> i & 1 == 1 {
                v += w * self.weights[nb - 1 - i];
            }
        }
        let full = ideal + 1.0;
        (v - full * 0.5) / (full * 0.5)
    }
}

impl Dsp for Pcm {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, phase: 1.0, filt_key: (-1.0, -1.0, 9), weights_err: -1.0, ..Default::default() };
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let coding = p[0].round() as usize;
        let bits = p[1];
        let rate = p[2].min(sr);
        let aa = p[3] > 0.5;
        let out_f = p[4].round() as usize;
        let tone = p[5] / 100.0;
        self.set_filters(rate, tone, out_f);
        self.set_weights(p[6] / 100.0);
        let hiss = db_to_gain(p[7]);
        let drift = p[8] / 100.0;
        let drive = db_to_gain(p[9]);
        let gain = db_to_gain(p[10]);
        let wet = p[11] / 100.0;
        let [ol, or] = output;
        for i in 0..ol.len() {
            // a slowly wandering clock
            if drift > 0.0 {
                if self.drift_count == 0 {
                    self.drift_count = (sr * 0.25) as u32;
                    self.drift_target = self.noise.next() * drift * 0.04;
                }
                self.drift_count -= 1;
                self.drift += (self.drift_target - self.drift) * 0.0005;
            }
            let mut x = [input[0][i] * drive, input[1][i] * drive];
            if aa {
                for c in 0..2 {
                    for b in self.pre[c].iter_mut() {
                        x[c] = b.next(x[c]);
                    }
                }
            }
            self.phase += rate * (1.0 + self.drift) / sr;
            if self.phase >= 1.0 {
                self.phase -= self.phase.floor();
                for c in 0..2 {
                    let s = x[c].clamp(-1.0, 1.0);
                    self.hold[c] = match coding {
                        3 => self.adpcm[c].code(s),
                        4 => self.delta[c].code(s),
                        _ => expand(coding, self.dac(compress(coding, s), bits)),
                    };
                }
            }
            for c in 0..2 {
                let mut y = self.hold[c] + hiss * self.noise.next();
                match out_f {
                    1 => y = self.post[c][0].next(y),
                    2 => {
                        for b in self.post[c].iter_mut() {
                            y = b.next(y);
                        }
                    }
                    _ => {}
                }
                y *= gain;
                let dry = input[c][i];
                let v = dry + (y - dry) * wet;
                if c == 0 {
                    ol[i] = v;
                } else {
                    or[i] = v;
                }
            }
        }
    }
}

/// What the coding does to a test tone, for the panel: `n` samples at `sr` of a decaying
/// sine (`input`) and the coded, held result (no filters, no noise).
pub fn preview(p: &[f32], n: usize, sr: f32) -> (Vec<f32>, Vec<f32>) {
    let mut d = Pcm::default();
    d.reset(sr);
    d.set_weights(p[6] / 100.0);
    let coding = p[0].round() as usize;
    let rate = p[2].min(sr);
    let drive = db_to_gain(p[9]);
    let mut input = Vec::with_capacity(n);
    let mut out = Vec::with_capacity(n);
    let mut hold = 0.0;
    let mut phase = 1.0f32;
    // settle the adaptive coders on a lead-in, then show the window
    for i in 0..n * 4 {
        let t = i as f32 / sr;
        let x = (0.9 * (std::f32::consts::TAU * 220.0 * t).sin() * (-((i % n) as f32) / n as f32 * 3.0).exp() * drive).clamp(-1.0, 1.0);
        phase += rate / sr;
        if phase >= 1.0 {
            phase -= phase.floor();
            hold = match coding {
                3 => d.adpcm[0].code(x),
                4 => d.delta[0].code(x),
                _ => expand(coding, d.dac(compress(coding, x), p[1])),
            };
        }
        if i >= n * 3 {
            input.push(x);
            out.push(hold);
        }
    }
    (input, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companding_round_trips() {
        for coding in [1, 2] {
            for x in [-0.9f32, -0.2, -0.001, 0.0, 0.003, 0.05, 0.5, 1.0] {
                let y = expand(coding, compress(coding, x));
                assert!((x - y).abs() < 1e-4, "coding {coding}: {x} -> {y}");
            }
        }
    }

    #[test]
    fn coders_follow_a_sine() {
        // ADPCM and delta track a slow sine closely after settling
        let mut a = Adpcm::default();
        let mut d = Delta::default();
        let (mut ea, mut ed) = (0.0f32, 0.0f32);
        for i in 0..8000 {
            let x = 0.5 * (i as f32 * 0.01).sin();
            let (ya, yd) = (a.code(x), d.code(x));
            if i > 2000 {
                ea = ea.max((ya - x).abs());
                ed = ed.max((yd - x).abs());
            }
        }
        assert!(ea < 0.02, "adpcm error {ea}");
        assert!(ed < 0.05, "delta error {ed}");
    }

    #[test]
    fn mu_law_keeps_quiet_parts_cleaner_than_linear() {
        let mut p = Pcm::default();
        p.reset(48000.0);
        p.set_weights(0.0);
        let x = 0.01;
        let lin = (p.dac(x, 8.0) - x).abs();
        let mu = (expand(1, p.dac(compress(1, x), 8.0)) - x).abs();
        assert!(mu < lin, "µ-law {mu} vs linear {lin}");
    }
}
