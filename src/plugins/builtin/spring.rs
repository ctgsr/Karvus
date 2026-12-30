//! Spring: coils that send the lows ahead of the highs.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, lin, log, ParamDesc};
use crate::dsp::rt::{sane, saturate, Biquad, DelayLine, Noise, Smoother};

const SPRING_P: &[ParamDesc] = &[
    lin("Tension", 0.0, 100.0, 50.0, "%"),
    lin("Size", 0.0, 100.0, 50.0, "%"),
    log("Decay", 0.3, 8.0, 2.2, "s"),
    lin("Drip", 0.0, 100.0, 60.0, "%"),
    log("Tone", 1000.0, 9000.0, 4200.0, "Hz"),
    lin("Shake", 0.0, 100.0, 0.0, "%"),
    lin("Width", 0.0, 100.0, 70.0, "%"),
    lin("Mix", 0.0, 100.0, 30.0, "%"),
];
effect!(SPRING: Spring, SPRING_P, "karvus.spring", "Spring", "Space", 0, "The spring tank of a guitar amp, with its twang and drip on every hit. Tension is how tight the coils are, Size how long, Drip how much the echoes chirp. Turn Shake quickly, or automate a jump, to kick the tank: it crashes.");

const STEPS: usize = 48;

/// One coil: a delay that feeds itself through a long row of all-passes.
#[derive(Default)]
struct Coil {
    line: DelayLine,
    /// Per all-pass: the last few inputs and outputs, `long` apart.
    past: Vec<[f32; 2]>,
    pos: usize,
    low: [Biquad; 2],
    cut: Biquad,
    out: f32,
}

impl Coil {
    #[inline]
    fn next(&mut self, x: f32, late: f32, g: f32, a: f32, long: usize) -> f32 {
        let mut v = x + self.line.read(late) * g;
        let row = &mut self.past[self.pos * STEPS..(self.pos + 1) * STEPS];
        for p in row.iter_mut() {
            // y = a x + x[-long] - a y[-long]
            let y = a * v + p[0] - a * p[1];
            *p = [v, y];
            v = y;
        }
        self.pos += 1;
        if self.pos >= long {
            self.pos = 0;
        }
        let v = self.low.iter_mut().fold(v, |v, b| b.next(v));
        let v = saturate(self.cut.next(v));
        self.line.write(sane(v));
        self.out = v;
        v
    }
}

#[derive(Default)]
struct Spring {
    coil: [Coil; 3],
    long: usize,
    a: f32,
    g: [f32; 3],
    late: [f32; 3],
    size: Smoother,
    to: f32,
    turn: f32,
    noise: Noise,
    knock: Smoother,
    shaken: f32,
    shake: f32,
    wide: f32,
    sr: f32,
}

/// Lengths of the coils, ms.
const COILS: [f32; 3] = [33.7, 41.3, 47.9];

impl Fx for Spring {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        // the chirp ends at some 4 kHz whatever the rate
        self.long = (sr / 9600.0).round().max(2.0) as usize;
        self.size.reset(sr, 120.0);
        self.knock.reset(sr, 25.0);
        self.noise = Noise(0x5941_0001);
        self.shaken = -1.0;
        for c in &mut self.coil {
            c.line.resize((sr * 0.11) as usize);
            c.past = vec![[0.0; 2]; STEPS * self.long];
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.to = 0.5 + 1.5 * p[1] / 100.0;
        self.a = 0.25 + 0.5 * (1.0 - p[0] / 100.0) * (0.3 + 0.7 * p[3] / 100.0) + 0.1 * p[3] / 100.0;
        for (k, c) in self.coil.iter_mut().enumerate() {
            self.g[k] = -(10f32.powf(-3.0 * COILS[k] * self.to * 0.001 / p[2])).min(0.97);
            for (b, q) in c.low.iter_mut().zip([0.541, 1.307]) {
                b.c = biquad_coeffs(0, p[4].min(self.sr * 0.45), q, 0.0, self.sr);
            }
            c.cut.c = biquad_coeffs(1, 110.0, 0.7, 0.0, self.sr);
        }
        self.wide = p[6] / 100.0;
        self.shake = p[5] / 100.0;
        if self.shaken < 0.0 {
            self.shaken = self.shake;
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        // moving the knob is what kicks it
        let moved = (self.shake - self.shaken).abs();
        self.shaken += (self.shake - self.shaken) * (30.0 / self.sr);
        let kick = self.knock.next(moved) * self.noise.next() * 1.5;
        let size = self.size.next(self.to);
        self.turn = (self.turn + 0.7 / self.sr).fract();
        let m = [x[0] * 0.8 + x[1] * 0.2, 0.5 * (x[0] + x[1]), x[0] * 0.2 + x[1] * 0.8];
        let mut y = [0.0; 3];
        for (k, c) in self.coil.iter_mut().enumerate() {
            let sway = ((self.turn + k as f32 / 3.0) * std::f32::consts::TAU).sin() * 0.00008 * self.sr;
            self.late[k] = COILS[k] * 0.001 * self.sr * size + sway;
            y[k] = c.next(m[k] * 0.6 + kick, self.late[k], self.g[k], self.a, self.long);
        }
        let mid = (y[0] + y[1] + y[2]) * 0.6;
        [mid + (y[0] - y[2]) * 0.6 * self.wide, mid - (y[0] - y[2]) * 0.6 * self.wide]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    #[test]
    fn a_hit_chirps_and_fades() {
        let mut x = AudioBuf::new(2, SR as usize * 3, SR);
        x.channels.iter_mut().for_each(|c| c[0] = 1.0);
        let y = render("karvus.spring", &[("Mix", 100.0), ("Decay", 1.0)], &x);
        // the first echo: high parts come after the low ones
        let part = |from: usize, low: bool| {
            let mut b = crate::dsp::rt::Biquad::new(crate::dsp::effects::biquad_coeffs(if low { 0 } else { 1 }, if low { 600.0 } else { 2500.0 }, 0.7, 0.0, SR as f32));
            let v: Vec<f32> = y.channels[0][from..from + 1600].iter().map(|v| b.next(*v)).collect();
            let sum: f32 = v.iter().map(|v| v * v).sum::<f32>() + 1e-12;
            v.iter().enumerate().map(|(i, v)| i as f32 * v * v).sum::<f32>() / sum
        };
        assert!(part(0, false) > part(0, true) * 1.1, "{} {}", part(0, false), part(0, true));
        let at = |s: f32| rms(&y.channels[0][(s * 48_000.0) as usize..][..4800]);
        assert!(at(0.1) > 1e-3 && at(2.0) < at(0.1) * 0.02, "{} {}", at(0.1), at(2.0));
    }

    #[test]
    fn shaking_makes_noise() {
        let sh = super::super::Shared::new(&super::SPRING);
        let mut dsp = (super::SPRING.new)();
        dsp.reset(SR as f32);
        let mut run = |shake: f32| {
            sh.set(5, shake);
            let t = crate::plugins::Transport { bpm: 120.0, beat: 0.0, playing: false, beats_per_bar: 4, sample_pos: 0, offline: true };
            let (p, none, mut l, mut r) = (sh.values(), vec![0.0; 24_000], vec![0.0; 24_000], vec![0.0; 24_000]);
            dsp.process(&super::Cx { sr: SR as f32, p: &p, key: None, transport: &t, shared: &sh }, [&none, &none], [&mut l, &mut r], &[]);
            rms(&l)
        };
        assert!(run(0.0) < 1e-6);
        assert!(run(100.0) > 0.003);
    }
}
