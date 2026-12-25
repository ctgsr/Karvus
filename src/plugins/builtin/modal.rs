//! Modal percussion: a mallet and a noise burst strike a bank of tuned resonators whose
//! partials follow a material (bars, bells, drum heads, plates, strings, pipes). Higher modes
//! ring shorter (Damping) and quieter (Brightness); the strike position cancels some of them.

use super::synth::{self, Ev, Voiced};
use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, int, lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, Noise};
use crate::plugins::{MidiEvent, Touch};
use std::f32::consts::{PI, TAU};

const VOICES: usize = 8;
const MODES: usize = 12;

pub const MATERIALS: &[&str] = &["Marimba", "Free bar", "Vibraphone", "Glass", "Bell", "Drum head", "Plate", "String", "Pipe"];

/// Partial ratios of each material (to the fundamental).
const RATIOS: [&[f32]; 9] = [
    &[1.0, 3.99, 10.65, 20.99, 34.3, 51.0],
    &[1.0, 2.756, 5.404, 8.933, 13.344, 18.638, 24.81, 31.87],
    &[1.0, 3.984, 9.0, 10.68, 17.2, 24.1],
    &[1.0, 2.32, 4.25, 6.63, 9.38, 12.5],
    &[0.5, 1.0, 1.19, 1.5, 2.0, 2.5, 2.67, 3.0, 4.0, 5.33, 6.0, 8.0],
    &[1.0, 1.594, 2.136, 2.296, 2.653, 2.918, 3.156, 3.501, 3.6, 4.06, 4.15, 4.6],
    &[1.0, 2.5, 4.0, 5.0, 6.5, 8.5, 9.0, 10.0, 12.5, 13.0, 16.0, 17.0],
    &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    &[1.0, 3.0, 5.0, 7.0, 9.0, 11.0, 13.0, 15.0],
];

const P: &[ParamDesc] = &[
    choice("Material", MATERIALS, 0.0),
    log("Decay", 0.05, 10.0, 1.2, "s"),
    lin("Damping", 0.0, 100.0, 40.0, "%"),
    lin("Brightness", 0.0, 100.0, 60.0, "%"),
    lin("Inharmonic", 0.0, 100.0, 0.0, "%"),
    lin("Position", 0.0, 50.0, 21.0, "%"),
    lin("Hardness", 0.0, 100.0, 60.0, "%"),
    lin("Noise", 0.0, 100.0, 10.0, "%"),
    log("Noise decay", 1.0, 500.0, 30.0, "ms"),
    log("Tone", 200.0, 18000.0, 6000.0, "Hz"),
    int("Modes", 1.0, MODES as f32, MODES as f32),
    lin("Release damp", 0.0, 100.0, 30.0, "%"),
    lin("Vel → bright", 0.0, 100.0, 50.0, "%"),
    lin("Spread", 0.0, 100.0, 30.0, "%"),
    int("Tune", -24.0, 24.0, 0.0),
    lin("Fine", -100.0, 100.0, 0.0, "c"),
    lin("Volume", -24.0, 12.0, 0.0, "dB"),
];

pub static DESC: Desc = Desc {
    id: "karvus.modal",
    name: "Modal percussion",
    category: "Synth",
    instrument: true,
    help: "Struck resonators: pick a material, then shape how it rings. Damping shortens the high partials, Brightness and Hardness say how much of them the mallet excites, Position cancels some, Inharmonic stretches them. Noise adds the strike's rattle.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Modal::default()),
};

#[derive(Clone, Copy, Default)]
struct Mode {
    /// y[n-1], y[n-2] per channel.
    y: [[f32; 2]; 2],
    a1: [f32; 2],
    a2: [f32; 2],
    b: [f32; 2],
}

#[derive(Clone, Copy, Default)]
struct Voice {
    active: bool,
    held: bool,
    key: u8,
    vel: f32,
    age: u64,
    /// Samples since the strike.
    t: u32,
    noise_env: f32,
    noise_lp: f32,
    modes: [Mode; MODES],
    level: f32,
    touch: Touch,
}

#[derive(Default)]
struct Modal {
    sr: f32,
    p: Vec<f32>,
    voices: [Voice; VOICES],
    age: u64,
    bend: f32,
    tune: Vec<f32>,
    noise: Noise,
}

impl Modal {
    /// Set each mode's coefficients for the voice's pitch and state.
    fn tune_voice(&self, v: &mut Voice) {
        let p = &self.p;
        let sr = self.sr;
        let spread = p[13] / 100.0;
        let key = v.key as f32 + p[14] + p[15] / 100.0 + self.bend + self.tune[v.key as usize] / 100.0;
        let f0 = synth::key_hz(key);
        for (i, m) in v.modes.iter_mut().enumerate() {
            let Some((r, amp, t60)) = partial(p, i, v.vel, v.held) else {
                *m = Mode { y: m.y, ..Default::default() };
                continue;
            };
            for c in 0..2 {
                let detune = 1.0 + spread * 0.002 * (i as f32 + 1.0) * if c == 0 { -1.0 } else { 1.0 };
                let w = TAU * f0 * r * detune / sr;
                if w >= PI * 0.95 {
                    m.b[c] = 0.0;
                    m.a1[c] = 0.0;
                    m.a2[c] = 0.0;
                    continue;
                }
                let rad = (-6.9 / (t60.max(0.005) * sr)).exp();
                m.a1[c] = 2.0 * rad * w.cos();
                m.a2[c] = rad * rad;
                m.b[c] = amp * w.sin();
            }
        }
    }
}

/// Mode `i` for parameter values `p`: (ratio to the fundamental, level, seconds to -60 dB),
/// or None when the material has no such mode or Modes leaves it out.
pub fn partial(p: &[f32], i: usize, vel: f32, held: bool) -> Option<(f32, f32, f32)> {
    let ratios = RATIOS[(p[0].round() as usize).min(RATIOS.len() - 1)];
    let n = (p[10].round() as usize).clamp(1, MODES);
    let &r = ratios.get(i).filter(|_| i < n)?;
    let decay = p[1];
    let damping = p[2] / 100.0;
    let vb = p[12] / 100.0;
    let bright = (p[3] / 100.0 * (1.0 - vb + vb * vel * 1.3)).clamp(0.0, 1.2);
    let inh = p[4] / 100.0;
    let pos = p[5] / 100.0;
    let rel = if held { 1.0 } else { 1.0 - p[11] / 100.0 * 0.97 };
    // stiffness stretches the upper partials
    let r = r * (1.0 + inh * 0.02 * r * r).sqrt();
    let t60 = decay / (1.0 + damping * 4.0 * (r - 1.0).max(0.0)) * rel;
    let amp = r.powf(-(1.0 - bright) * 2.0) * (PI * pos.max(0.02) * (i + 1) as f32).sin().abs().max(0.05);
    Some((r, amp, t60))
}

pub const MAX_MODES: usize = MODES;

impl Voiced for Modal {
    fn event(&mut self, e: &MidiEvent) {
        match synth::parse(e) {
            Ev::On(k, vel) => {
                self.tune[k as usize] = 0.0;
                let vs = &self.voices;
                let i = synth::pick_voice(VOICES, |i| (vs[i].active, !vs[i].held, vs[i].level, vs[i].age));
                self.age += 1;
                let mut v = Voice { active: true, held: true, key: k, vel, age: self.age, noise_env: 1.0, ..Default::default() };
                // a stolen voice keeps ringing into the new strike (no click)
                if self.voices[i].active {
                    v.modes = self.voices[i].modes;
                }
                self.tune_voice(&mut v);
                self.voices[i] = v;
            }
            Ev::Off(k) => {
                for i in 0..VOICES {
                    if self.voices[i].held && self.voices[i].key == k {
                        let mut v = self.voices[i];
                        v.held = false;
                        self.tune_voice(&mut v);
                        self.voices[i] = v;
                    }
                }
            }
            Ev::Bend(b) => self.bend = b,
            Ev::Tune(k, c) => self.tune[k as usize] = c,
            Ev::Touch(k, x, v) => self.voices.iter_mut().filter(|o| o.held && o.key == k).for_each(|o| o.touch.set(x, v)),
            Ev::Panic => {
                for v in self.voices.iter_mut() {
                    v.active = false;
                }
            }
            Ev::Other => {}
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let sr = self.sr;
        let touch = Touch::speed(sr as f64);
        let hard = self.p[6] / 100.0;
        // mallet contact time: 8 ms (soft) .. 0.2 ms (hard)
        let contact = ((0.008 * (1.0 - hard) + 0.0002 * hard) * sr).max(1.0);
        let noise_amt = self.p[7] / 100.0;
        let noise_k = (-1.0 / (self.p[8] / 1000.0 * sr)).exp();
        let tone_k = 1.0 - (-TAU * self.p[9] / sr).exp();
        let vol = db_to_gain(self.p[16]) * 1.5;
        for vi in 0..VOICES {
            if !self.voices[vi].active {
                continue;
            }
            // pitch changes (bend, slides) reach ringing voices
            let mut v = self.voices[vi];
            if v.t > 0 {
                self.tune_voice(&mut v);
            }
            let mut peak = 0f32;
            for i in 0..l.len() {
                let t = v.t as f32;
                // unit area, so the strike's strength doesn't depend on its length
                let mallet = if t < contact { (PI * t / contact).sin() * v.vel * PI / (2.0 * contact) } else { 0.0 };
                let nz = self.noise.next() * v.noise_env * noise_amt * v.vel * 0.15;
                v.noise_env *= noise_k;
                v.noise_lp += (nz - v.noise_lp) * tone_k;
                let x = mallet + v.noise_lp;
                v.t = v.t.saturating_add(1);
                let mut out = [0f32; 2];
                for m in v.modes.iter_mut() {
                    for c in 0..2 {
                        let y = m.b[c] * x + m.a1[c] * m.y[c][0] - m.a2[c] * m.y[c][1];
                        m.y[c][1] = m.y[c][0];
                        m.y[c][0] = y;
                        out[c] += y;
                    }
                }
                let g = v.touch.next(touch);
                l[i] += out[0] * vol * g[0];
                r[i] += out[1] * vol * g[1];
                peak = peak.max(out[0].abs()).max(out[1].abs());
            }
            v.level = peak;
            if peak < 1e-5 && v.t as f32 > contact && v.noise_env < 1e-4 {
                v.active = false;
                v.modes = Default::default();
            }
            self.voices[vi] = v;
        }
    }
}

impl Dsp for Modal {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, p: vec![0.0; P.len()], tune: vec![0.0; 128], ..Default::default() };
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        self.p.copy_from_slice(&cx.p[..P.len()]);
        synth::run(self, events, output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::builtin::fl::plucked::tests::{note, pitch, play};

    #[test]
    fn rings_at_the_key_and_dies_away() {
        let mut p = crate::plugins::builtin::create(DESC.id, 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        // a string: harmonic partials, so the fundamental is clear
        p.set_param(0, crate::plugins::builtin::to_norm(&P[0], 7.0));
        p.set_param(1, crate::plugins::builtin::to_norm(&P[1], 0.3));
        let y = play(&mut p, 200, &[(0, note(0, true, 69)), (2, note(0, false, 69))]);
        assert!(y.iter().all(|x| x.is_finite()));
        let peak = y.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.02 && peak < 4.0, "peak {peak}");
        let hz = pitch(&y[1024..1024 + 9600], 48000.0);
        assert!((hz - 440.0).abs() < 5.0, "{hz} Hz");
        assert!(y[y.len() - 4096..].iter().all(|x| x.abs() < 1e-4), "rings forever");
    }
}
