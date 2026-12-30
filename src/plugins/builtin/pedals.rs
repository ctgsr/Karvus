//! Small boxes: Drive Pedals, Fuzz, Neuron and Crisp Top.
//!
//! Neuron's cell is that of the Neuron effect of Surge XT (Jatin Chowdhury and the Surge Synth
//! Team, GPL-3.0-or-later); Crisp Top follows the idea of Crisp (Robbert van der Helm,
//! GPL-3.0-or-later).

use super::each::{effect, Fx};
use super::shapes::{makeup, Tilt};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{db_to_gain, saturate, Biquad, DcBlock, EnvFollower, Noise, Oversampler};

// ---------------------------------------------------------------- pedals

const PEDAL_P: &[ParamDesc] = &[
    choice("Circuit", &["Screamer", "Wall", "Clean blend", "Distortion"], 0.0),
    lin("Drive", 0.0, 100.0, 50.0, "%"),
    lin("Tone", 0.0, 100.0, 50.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(PEDAL: Pedal, PEDAL_P, "karvus.pedals", "Drive Pedals", "Drive", 0, "Four classic kinds of pedal circuit. Screamer pushes the middle and leaves the bass clean, Wall is two clippers in a row with hollow mids, Clean blend keeps the untouched sound under a light drive, Distortion clips hard. Put it before the Amp, or on drums and voices by itself.");

#[derive(Default)]
struct Pedal {
    over: [Oversampler; 2],
    pre: [Biquad; 2],
    mid: [Biquad; 2],
    low: [Biquad; 2],
    high: [Biquad; 2],
    dc: [DcBlock; 2],
    between: [f32; 2],
    kind: usize,
    drive: f32,
    tone: f32,
    k: f32,
}

impl Fx for Pedal {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.k = 1.0 - (-std::f32::consts::TAU * 90.0 / (sr * 4.0)).exp();
        for c in 0..2 {
            self.over[c].reset(sr);
            self.dc[c].reset(sr);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let sr = cx.sr;
        self.kind = p[0] as usize;
        let d = p[1] / 100.0;
        self.tone = p[2] / 100.0;
        // (dB: at rest, all the way up)
        let (least, most) = [(10.0, 42.0), (18.0, 50.0), (4.0, 34.0), (12.0, 48.0)][self.kind];
        self.drive = db_to_gain(least + (most - least) * d);
        let hz = |low: f32, high: f32| (low * (high / low).powf(self.tone)).min(sr * 0.45);
        for c in 0..2 {
            self.pre[c].c = biquad_coeffs(1, [560.0, 60.0, 140.0, 80.0][self.kind], 0.6, 0.0, sr);
            self.low[c].c = biquad_coeffs(0, match self.kind {
                0 => hz(700.0, 6000.0),
                1 => 420.0,
                2 => hz(1500.0, 14_000.0),
                _ => hz(500.0, 11_000.0),
            }, 0.6, 0.0, sr);
            self.high[c].c = biquad_coeffs(1, 1100.0, 0.6, 0.0, sr);
            self.mid[c].c = biquad_coeffs(0, 5200.0, 0.6, 0.0, sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let (kind, drive, tone, k) = (self.kind, self.drive, self.tone, self.k);
        [0, 1].map(|c| {
            let v = self.pre[c].next(x[c]) * drive;
            let between = &mut self.between[c];
            let y = self.over[c].run(v, |v| match kind {
                // diodes in the feedback: soft, never flat
                0 => 0.42 * (v * 1.2).asinh(),
                1 => {
                    let a = saturate(v);
                    *between += (a - *between) * k;
                    saturate((a - *between) * 5.0) * 0.8
                }
                2 => 0.5 * v / (1.0 + v.abs()) + if v > 0.0 { 0.12 * v / (1.0 + v) } else { 0.0 },
                // diodes to the ground
                _ => v.clamp(-0.7, 0.7) * 0.9 + 0.06 * saturate(v),
            });
            let y = self.dc[c].next(y);
            match kind {
                0 => self.low[c].next(y * 0.4 + x[c] * 0.5),
                1 => {
                    let y = self.mid[c].next(y);
                    self.low[c].next(y) * 0.7 * (1.0 - tone) + self.high[c].next(y) * 0.6 * tone
                }
                2 => x[c] * 0.7 + self.low[c].next(y) * 0.35,
                _ => self.low[c].next(y) * 0.3,
            }
        })
    }
}

// ---------------------------------------------------------------- fuzz

const FUZZ_P: &[ParamDesc] = &[
    lin("Drive", 0.0, 60.0, 34.0, "dB"),
    lin("Gate", 0.0, 100.0, 20.0, "%"),
    lin("Starve", 0.0, 100.0, 0.0, "%"),
    lin("Octave", 0.0, 100.0, 0.0, "%"),
    lin("Tone", -100.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, -6.0, "dB"),
];
effect!(FUZZ: Fuzz, FUZZ_P, "karvus.fuzz", "Fuzz", "Drive", 0, "Almost a square wave. Gate cuts tails off with a splutter, Starve is a dying battery: the wave gets thin and notes break up as they fade. Octave folds the lower half of the wave up, best on single notes.");

#[derive(Default)]
struct Fuzz {
    over: [Oversampler; 2],
    cut: [Biquad; 2],
    dc: [DcBlock; 2],
    env: [EnvFollower; 2],
    open: [EnvFollower; 2],
    tilt: [Tilt; 2],
    set: [f32; 4],
}

impl Fx for Fuzz {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        for c in 0..2 {
            self.over[c].reset(sr);
            self.dc[c].reset(sr);
            self.cut[c].c = biquad_coeffs(1, 45.0, 0.7, 0.0, sr);
            self.env[c].set(sr, 0.5, 35.0);
            self.open[c].set(sr, 0.3, 4.0);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        // (the gate's threshold: -70 dB to -20 dB; 0: off)
        let gate = if p[1] > 0.0 { db_to_gain(-70.0 + p[1] * 0.5) } else { 0.0 };
        self.set = [db_to_gain(p[0]), gate, p[2] / 100.0, p[3] / 100.0];
        self.tilt.iter_mut().for_each(|t| t.set(p[4], 900.0, cx.sr));
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [drive, gate, starve, octave] = self.set;
        [0, 1].map(|c| {
            let v = self.cut[c].next(x[c]);
            let loud = self.env[c].next(v.abs());
            let open = self.open[c].next(if loud >= gate { 1.0 } else { 0.0 });
            // the transistors need this much before anything passes
            let need = starve * starve * 2.5;
            let y = self.over[c].run(v * drive, |v| {
                let v = v + (v.abs() * 1.6 - v) * octave;
                let up = saturate((v - need).max(0.0) * 1.6);
                let down = saturate((v + need * 0.35).min(0.0) * 2.6) * (1.0 - 0.5 * starve);
                up + down
            });
            self.tilt[c].next(self.dc[c].next(y)) * open * 0.7
        })
    }
}

// ---------------------------------------------------------------- neuron

const NEURON_P: &[ParamDesc] = &[
    lin("Drive", 0.0, 36.0, 9.0, "dB"),
    lin("Squash", 0.0, 100.0, 40.0, "%"),
    lin("Stab", 0.0, 100.0, 50.0, "%"),
    lin("Asymmetry", 0.0, 100.0, 50.0, "%"),
    lin("Bias", 0.0, 100.0, 0.0, "%"),
    log("Resonance", 60.0, 8000.0, 8000.0, "Hz"),
    lin("Tone", -100.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(NEURON: Neuron, NEURON_P, "karvus.neuron", "Neuron", "Drive", 0, "One cell of a neural network as a distortion: it hears its own last output and decides how much of the new sound to let in. Squash and Stab make that decision nervous, Bias makes it stubborn and dull. Resonance is how far back it listens: low values ring at that pitch.");

#[derive(Default)]
struct Neuron {
    line: [crate::dsp::rt::DelayLine; 2],
    over: [Oversampler; 2],
    dc: [DcBlock; 2],
    tilt: [Tilt; 2],
    set: [f32; 5],
    back: f32,
    late: f32,
}

impl Fx for Neuron {
    const REST: f32 = 1.0;
    fn reset(&mut self, sr: f32) {
        for c in 0..2 {
            self.over[c].reset(sr);
            self.dc[c].reset(sr);
            self.line[c].resize((sr * 4.0 / 50.0) as usize);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let wh = db_to_gain(p[0]);
        let bias = p[4] / 100.0;
        self.set = [p[1] * 0.2, wh, p[2] * 0.05, p[3] * 0.009, bias * 6.0 - 1.0];
        self.back = makeup(wh) * (6.0 * bias.powf(7.5) + 1.0);
        self.late = (cx.sr * 4.0 / p[5]).max(1.0);
        self.tilt.iter_mut().for_each(|t| t.set(p[6], 1000.0, cx.sr));
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [wf, wh, uf, uh, bf] = self.set;
        [0, 1].map(|c| {
            let line = &mut self.line[c];
            let late = self.late;
            let y = self.over[c].run(x[c], |v| {
                let last = line.read(late);
                let f = 1.0 / (1.0 + (-(wf * v + uf * last + bf)).exp());
                let y = f * last + (1.0 - f) * saturate(wh * v + uh * f * last);
                line.write(crate::dsp::rt::sane(y));
                y
            });
            self.tilt[c].next(self.dc[c].next(y)) * self.back
        })
    }
}

// ---------------------------------------------------------------- crisp top

const CRISP_P: &[ParamDesc] = &[
    choice("Kind", &["Smooth", "Crispy", "Crispy, other half"], 1.0),
    lin("Amount", 0.0, 100.0, 40.0, "%"),
    log("Listen below", 40.0, 8000.0, 400.0, "Hz"),
    log("Noise from", 100.0, 15_000.0, 3000.0, "Hz"),
    log("Noise to", 1000.0, 20_000.0, 18_000.0, "Hz"),
    lin("Width", 0.0, 100.0, 60.0, "%"),
    toggle("Only the noise", false),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(CRISP: Crisp, CRISP_P, "karvus.crisp", "Crisp Top", "Drive", 0, "A bright rustle on top of a dull bass or kick: noise that swings along with the lows of the sound, so it seems to belong to it. Crispy only sounds on one half of each wave and buzzes along with the pitch, Smooth on both.");

#[derive(Default)]
struct Crisp {
    low: [Biquad; 2],
    from: [[Biquad; 2]; 2],
    to: [[Biquad; 2]; 2],
    noise: [Noise; 3],
    kind: usize,
    set: [f32; 2],
    only: bool,
}

impl Fx for Crisp {
    const REST: f32 = 0.5;
    fn reset(&mut self, _sr: f32) {
        self.noise = [Noise(0xC125_0001), Noise(0xC125_0777), Noise(0xC125_7331)];
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.kind = p[0] as usize;
        self.set = [(p[1] / 100.0).powi(2) * 4.0, p[5] / 100.0];
        self.only = p[6] > 0.5;
        for c in 0..2 {
            self.low[c].c = biquad_coeffs(0, p[2], 0.7, 0.0, cx.sr);
            for (k, q) in [0.541, 1.307].into_iter().enumerate() {
                self.from[c][k].c = biquad_coeffs(1, p[3], q, 0.0, cx.sr);
                self.to[c][k].c = biquad_coeffs(0, p[4].min(cx.sr * 0.45), q, 0.0, cx.sr);
            }
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [amount, width] = self.set;
        let n = [0, 1, 2].map(|k| self.noise[k].next());
        [0, 1].map(|c| {
            let v = n[2] + (n[c] - n[2]) * width;
            let v = self.from[c].iter_mut().fold(v, |v, b| b.next(v));
            let v = self.to[c].iter_mut().fold(v, |v, b| b.next(v));
            let by = self.low[c].next(x[c]);
            let by = match self.kind {
                0 => by,
                1 => by.max(0.0) * 1.4,
                _ => by.min(0.0) * 1.4,
            };
            let wet = v * by * amount;
            if self.only { wet } else { x[c] + wet }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};

    const SR: u32 = 48_000;

    #[test]
    fn a_screamer_leaves_the_bass_clean() {
        let dirt = |hz: f32| {
            let y = render("karvus.pedals", &[("Tone", 100.0)], &sine(hz, 1.0, 0.2, SR));
            tone_level(&y.channels[0], hz * 3.0, SR) / tone_level(&y.channels[0], hz, SR)
        };
        assert!(dirt(60.0) < dirt(800.0) * 0.8, "{} {}", dirt(60.0), dirt(800.0));
        // the tone knob opens the top
        for k in 0..4 {
            let top = |t: f32| {
                let y = render("karvus.pedals", &[("Circuit", k as f32), ("Tone", t)], &sine(500.0, 0.5, 0.3, SR));
                [2500.0, 3500.0, 4500.0].iter().map(|f| tone_level(&y.channels[0], *f, SR)).sum::<f32>()
            };
            assert!(top(100.0) > top(0.0) * 1.3, "{k}: {} {}", top(0.0), top(100.0));
        }
    }

    #[test]
    fn a_fuzz_gates_and_doubles() {
        let quiet = sine(200.0, 0.5, 0.003, SR);
        let level = |g: f32| rms(&render("karvus.fuzz", &[("Gate", g)], &quiet).channels[0]);
        assert!(level(0.0) > 0.02 && level(100.0) < 1e-3, "{} {}", level(0.0), level(100.0));
        let up = |o: f32| {
            let y = render("karvus.fuzz", &[("Octave", o), ("Gate", 0.0), ("Drive", 12.0)], &sine(200.0, 1.0, 0.2, SR));
            tone_level(&y.channels[0], 400.0, SR) / tone_level(&y.channels[0], 200.0, SR)
        };
        assert!(up(100.0) > 2.0 && up(0.0) < 0.5, "{} {}", up(0.0), up(100.0));
    }

    #[test]
    fn a_neuron_distorts_and_rings() {
        let x = sine(200.0, 0.5, 0.3, SR);
        let y = render("karvus.neuron", &[], &x);
        assert!(tone_level(&y.channels[0], 600.0, SR) > tone_level(&y.channels[0], 200.0, SR) * 0.02);
        let ring = render("karvus.neuron", &[("Resonance", 150.0)], &x);
        assert!((rms(&ring.channels[0]) - rms(&y.channels[0])).abs() > 1e-3);
    }

    #[test]
    fn crisp_noise_follows_the_bass() {
        let mut x = sine(80.0, 1.0, 0.4, SR);
        x.channels.iter_mut().for_each(|c| c[24_000..].fill(0.0));
        let y = render("karvus.crisp", &[("Only the noise", 1.0)], &x);
        let (on, off) = (rms(&y.channels[0][4800..24_000]), rms(&y.channels[0][30_000..]));
        assert!(on > 0.01 && off < 1e-4, "{on} {off}");
        assert!(tone_level(&y.channels[0], 80.0, SR) < 0.01);
    }
}
