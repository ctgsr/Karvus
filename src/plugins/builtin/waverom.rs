//! Wave ROM: a digital wave synth in the style of the late-80s ROM synths. Two oscillators
//! read 32 built-in single-cycle waves (256 samples, 8-bit, like a small wave ROM), raw for
//! the stepped, aliasing sound or smoothed; a wave scan moves through the table by envelope
//! and LFO; then a resonant filter, two envelopes and an optional low DAC rate.

use super::synth::{self, Adsr, Ev, Voiced};
use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, int, lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, Noise, Svf};
use crate::plugins::{MidiEvent, Touch};
use std::f32::consts::{PI, TAU};
use std::sync::OnceLock;

pub const TABLE: usize = 256;
const VOICES: usize = 16;

pub const WAVE_NAMES: &[&str] = &[
    "Sine", "Triangle", "Saw", "Square", "Pulse 25", "Pulse 12", "Organ", "Hollow organ", "E. piano", "Bell", "Clav", "Brass", "Strings", "Vox A", "Vox O", "Vox E", "Choir", "Reed",
    "Glass", "Hollow", "Digital 1", "Digital 2", "Comb", "Sync saw", "Formant", "Bass", "Fat pulse", "Noise loop", "Fold", "Steps", "Half sine", "Metal",
];

/// Harmonic amplitudes for the additive waves (None: drawn in the time domain).
fn harmonic(w: usize, h: usize) -> Option<f32> {
    let hf = h as f32;
    let odd = h % 2 == 1;
    let peak = |c: f32, width: f32| (-((hf - c) / width).powi(2)).exp();
    let seeded = |seed: u32, tilt: f32| {
        let mut n = Noise(seed.wrapping_add(h as u32 * 2654435761));
        n.next();
        n.next().abs() * hf.powf(-tilt)
    };
    Some(match w {
        0 => (h == 1) as u8 as f32,
        1 => if odd { 1.0 / (hf * hf) * if (h / 2) % 2 == 0 { 1.0 } else { -1.0 } } else { 0.0 },
        2 => 1.0 / hf,
        3 => if odd { 1.0 / hf } else { 0.0 },
        4 => (PI * hf * 0.25).sin() / hf,
        5 => (PI * hf * 0.125).sin() / hf,
        6 => match h {
            1 => 1.0,
            2 => 0.8,
            3 => 0.6,
            4 => 0.5,
            6 => 0.3,
            8 => 0.3,
            _ => 0.0,
        },
        7 => match h {
            1 => 1.0,
            3 => 0.7,
            5 => 0.5,
            _ => 0.0,
        },
        8 => match h {
            1 => 1.0,
            2 => 0.35,
            3 => 0.12,
            7 => 0.25,
            8 => 0.15,
            14 => 0.06,
            _ => 0.0,
        },
        9 => match h {
            1 => 1.0,
            3 => 0.6,
            5 => 0.25,
            7 => 0.5,
            9 => 0.4,
            11 => 0.3,
            15 => 0.2,
            _ => 0.0,
        },
        10 => (PI * hf * 0.1).sin().abs() * hf.powf(-0.5),
        11 => (1.0 / hf) * (0.4 + 1.6 * peak(8.0, 4.0)),
        12 => hf.powf(-0.8) * if h == 1 { 0.7 } else { 1.0 },
        13 => hf.powf(-1.0) * 0.3 + peak(5.0, 1.2) + 0.7 * peak(9.0, 1.5),
        14 => hf.powf(-1.0) * 0.3 + peak(3.5, 1.0) + 0.6 * peak(6.0, 1.2),
        15 => hf.powf(-1.0) * 0.3 + peak(2.5, 0.8) + 0.6 * peak(17.0, 2.0),
        16 => hf.powf(-1.2) * 0.4 + 0.6 * peak(4.5, 1.5) + 0.4 * peak(8.0, 2.0) + 0.15 * peak(20.0, 3.0),
        17 => if odd { hf.powf(-0.6) } else { 0.15 * hf.powf(-1.0) },
        18 => if [1, 4, 9, 16, 25, 36, 49].contains(&h) { 1.0 / hf.sqrt() } else { 0.0 },
        19 => (if odd { 1.0 / hf } else { 0.0 }) * if h % 3 == 0 { 0.2 } else { 1.0 },
        20 => seeded(11, 0.5),
        21 => seeded(97, 0.2),
        22 => (hf * 0.7).sin().abs() * hf.powf(-0.3),
        25 => match h {
            1 => 1.0,
            2 => 0.5,
            3 => 0.2,
            4 => 0.1,
            _ => 0.0,
        },
        26 => 1.0 / hf * if odd { 1.5 } else { 0.5 },
        31 => if [1, 11, 13, 17, 19, 23, 29].contains(&h) { if h == 1 { 1.0 } else { 0.6 } } else { 0.0 },
        _ => return None,
    })
}

/// Time-domain waves (`t` 0..1).
fn drawn(w: usize, t: f32, i: usize) -> f32 {
    match w {
        23 => ((t * 2.5).fract() * 2.0 - 1.0) * (1.0 - t * 0.3),
        24 => (TAU * t).sin().max(0.0) * (TAU * 7.0 * t).sin(),
        27 => {
            let mut n = Noise(0xACE1 + i as u32 * 7919);
            n.next();
            n.next()
        }
        28 => (3.0 * (TAU * t).sin()).sin(),
        29 => ((TAU * t).sin() * 4.0).round() / 4.0,
        30 => (TAU * t).sin().abs() * 2.0 - 1.0,
        _ => (TAU * t).sin(),
    }
}

/// The 32 waves, 8-bit, peak-normalised.
pub fn waves() -> &'static [[f32; TABLE]] {
    static W: OnceLock<Vec<[f32; TABLE]>> = OnceLock::new();
    W.get_or_init(|| {
        (0..WAVE_NAMES.len())
            .map(|w| {
                let mut t = [0f32; TABLE];
                if harmonic(w, 1).is_some() {
                    for h in 1..TABLE / 2 {
                        let a = harmonic(w, h).unwrap_or(0.0);
                        if a != 0.0 {
                            for (i, x) in t.iter_mut().enumerate() {
                                *x += a * (TAU * h as f32 * i as f32 / TABLE as f32).sin();
                            }
                        }
                    }
                } else {
                    for (i, x) in t.iter_mut().enumerate() {
                        *x = drawn(w, i as f32 / TABLE as f32, i);
                    }
                }
                // remove DC, normalise, store as 8-bit
                let dc = t.iter().sum::<f32>() / TABLE as f32;
                let peak = t.iter().fold(0f32, |m, x| m.max((x - dc).abs())).max(1e-9);
                for x in t.iter_mut() {
                    *x = ((*x - dc) / peak * 127.0).round() / 127.0;
                }
                t
            })
            .collect()
    })
}

const SCAN_MODES: &[&str] = &["Smooth", "Steps"];
const READS: &[&str] = &["Raw (8-bit steps)", "Smooth"];

const P: &[ParamDesc] = &[
    choice("Wave 1", WAVE_NAMES, 2.0),
    choice("Wave 2", WAVE_NAMES, 3.0),
    int("Osc 2 pitch", -24.0, 24.0, 0.0),
    lin("Osc 2 detune", -50.0, 50.0, 7.0, "c"),
    lin("Osc mix", 0.0, 100.0, 40.0, "%"),
    lin("Scan", 0.0, 16.0, 0.0, ""),
    lin("Scan env", -16.0, 16.0, 0.0, ""),
    lin("Scan LFO", 0.0, 8.0, 0.0, ""),
    choice("Scan mode", SCAN_MODES, 0.0),
    choice("Table read", READS, 0.0),
    log("Cutoff", 40.0, 20000.0, 6000.0, "Hz"),
    lin("Resonance", 0.0, 100.0, 15.0, "%"),
    lin("Filter env", -100.0, 100.0, 30.0, "%"),
    lin("Key track", 0.0, 100.0, 50.0, "%"),
    log("Attack", 1.0, 5000.0, 3.0, "ms"),
    log("Decay", 0.01, 10.0, 0.8, "s"),
    lin("Sustain", 0.0, 100.0, 70.0, "%"),
    log("Release", 0.01, 10.0, 0.3, "s"),
    log("Env 2 attack", 1.0, 5000.0, 2.0, "ms"),
    log("Env 2 decay", 0.01, 10.0, 0.5, "s"),
    lin("Env 2 sustain", 0.0, 100.0, 20.0, "%"),
    log("Env 2 release", 0.01, 10.0, 0.4, "s"),
    log("LFO rate", 0.05, 20.0, 5.0, "Hz"),
    lin("Vibrato", 0.0, 100.0, 0.0, "c"),
    lin("Velocity", 0.0, 100.0, 50.0, "%"),
    lin("Spread", 0.0, 100.0, 40.0, "%"),
    log("DAC rate", 4000.0, 48000.0, 48000.0, "Hz"),
    lin("Volume", -24.0, 6.0, -6.0, "dB"),
];

pub static DESC: Desc = Desc {
    id: "karvus.waverom",
    name: "Wave ROM",
    category: "Synth",
    instrument: true,
    help: "Digital wave synth: two oscillators on 32 single-cycle 8-bit waves. Raw reading keeps the steps and aliasing of the old chips; Scan moves through the waves (by Env 2 and the LFO), smoothly or in steps. Lower the DAC rate for more grit.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(WaveRom::default()),
};

#[derive(Clone, Copy, Default)]
struct Voice {
    key: u8,
    vel: f32,
    age: u64,
    held: bool,
    ph: [f32; 2],
    amp: Adsr,
    env2: Adsr,
    f: [Svf; 2],
    touch: Touch,
}

#[derive(Default)]
struct WaveRom {
    sr: f32,
    p: Vec<f32>,
    voices: [Voice; VOICES],
    age: u64,
    bend: f32,
    tune: Vec<f32>,
    lfo: f32,
    hold: [f32; 2],
    hold_ph: f32,
}

fn read(t: &[f32; TABLE], ph: f32, smooth: bool) -> f32 {
    let x = ph * TABLE as f32;
    let i = x as usize & (TABLE - 1);
    if smooth {
        let f = x - x.floor();
        t[i] + (t[(i + 1) & (TABLE - 1)] - t[i]) * f
    } else {
        t[i]
    }
}

/// The wave at scan position `pos` (fractional index), smoothly or stepped.
fn scan(w: &[[f32; TABLE]], pos: f32, ph: f32, smooth: bool, steps: bool) -> f32 {
    let last = (w.len() - 1) as f32;
    let pos = pos.clamp(0.0, last);
    if steps {
        return read(&w[pos.round() as usize], ph, smooth);
    }
    let i = pos.floor() as usize;
    let f = pos - i as f32;
    let a = read(&w[i], ph, smooth);
    if f <= 0.0 || i + 1 >= w.len() {
        return a;
    }
    a + (read(&w[i + 1], ph, smooth) - a) * f
}

impl Voiced for WaveRom {
    fn event(&mut self, e: &MidiEvent) {
        match synth::parse(e) {
            Ev::On(k, v) => {
                self.tune[k as usize] = 0.0;
                let vs = &self.voices;
                let i = synth::pick_voice(VOICES, |i| (vs[i].amp.active(), !vs[i].held, vs[i].amp.level, vs[i].age));
                self.age += 1;
                let v0 = &mut self.voices[i];
                let restart = !v0.amp.active();
                *v0 = Voice { key: k, vel: v, age: self.age, held: true, ph: if restart { [0.0, 0.25] } else { v0.ph }, amp: v0.amp, env2: Adsr::default(), f: if restart { Default::default() } else { v0.f }, touch: Touch::default() };
                v0.amp.gate();
                v0.env2.gate();
            }
            Ev::Off(k) => {
                for v in self.voices.iter_mut().filter(|v| v.held && v.key == k) {
                    v.held = false;
                    v.amp.release();
                    v.env2.release();
                }
            }
            Ev::Bend(b) => self.bend = b,
            Ev::Tune(k, c) => self.tune[k as usize] = c,
            Ev::Touch(k, x, v) => self.voices.iter_mut().filter(|o| o.held && o.key == k).for_each(|o| o.touch.set(x, v)),
            Ev::Panic => {
                for v in self.voices.iter_mut() {
                    v.held = false;
                    v.amp.release();
                    v.env2.release();
                }
            }
            Ev::Other => {}
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let p = &self.p;
        let sr = self.sr;
        let touch = Touch::speed(sr as f64);
        let w = waves();
        let n = l.len();
        let (w1, w2) = (p[0], p[1]);
        let osc2 = 2f32.powf((p[2] + p[3] / 100.0) / 12.0);
        let mix = p[4] / 100.0;
        let (scan0, scan_env, scan_lfo) = (p[5], p[6], p[7]);
        let steps = p[8] > 0.5;
        let smooth = p[9] > 0.5;
        let (cut, res, fenv, kt) = (p[10], p[11] / 100.0, p[12] / 100.0, p[13] / 100.0);
        let (a, d, s, rel) = (p[14] / 1000.0, p[15], p[16] / 100.0, p[17]);
        let (a2, d2, s2, r2) = (p[18] / 1000.0, p[19], p[20] / 100.0, p[21]);
        let vib = p[23];
        let vel_amt = p[24] / 100.0;
        let spread = p[25] / 100.0;
        let lfo = (TAU * self.lfo).sin();
        self.lfo = (self.lfo + p[22] * n as f32 / sr).fract();
        for v in self.voices.iter_mut().filter(|v| v.amp.active()) {
            let key = v.key as f32 + self.bend + (self.tune[v.key as usize] + vib * lfo) / 100.0;
            let hz = synth::key_hz(key);
            let inc = [hz / sr, hz * osc2 / sr];
            let e2 = v.env2.level;
            let fc = cut * 2f32.powf((e2 * fenv * 60.0 + (v.key as f32 - 60.0) * kt) / 12.0 + v.touch.octaves());
            for f in v.f.iter_mut() {
                f.set(fc.clamp(20.0, sr * 0.45), res * 0.97, sr);
            }
            let vel = 1.0 - vel_amt + vel_amt * v.vel;
            let sl = 1.0 - spread * 0.5;
            for i in 0..n {
                let env = v.amp.next(a, d, s, rel, sr);
                let e2 = v.env2.next(a2, d2, s2, r2, sr);
                let pos = scan0 + scan_env * e2 + scan_lfo * (lfo * 0.5 + 0.5);
                let o1 = scan(w, w1 + pos, v.ph[0], smooth, steps);
                let o2 = scan(w, w2 + pos, v.ph[1], smooth, steps);
                v.ph[0] = (v.ph[0] + inc[0]).fract();
                v.ph[1] = (v.ph[1] + inc[1]).fract();
                let (x1, x2) = (o1 * (1.0 - mix), o2 * mix);
                let g = env * vel * 0.45;
                let xl = (x1 * sl + x2 * (1.0 - sl)) * 2.0;
                let xr = (x2 * sl + x1 * (1.0 - sl)) * 2.0;
                let t = v.touch.next(touch);
                l[i] += v.f[0].next(xl).lp * g * t[0];
                r[i] += v.f[1].next(xr).lp * g * t[1];
            }
        }
        // DAC rate: hold each output sample
        let dac = p[26];
        let vol = db_to_gain(p[27]);
        for i in 0..n {
            if dac < sr * 0.99 {
                self.hold_ph += dac / sr;
                if self.hold_ph >= 1.0 {
                    self.hold_ph -= 1.0;
                    self.hold = [l[i], r[i]];
                }
                l[i] = self.hold[0];
                r[i] = self.hold[1];
            }
            l[i] *= vol;
            r[i] *= vol;
        }
    }
}

impl Dsp for WaveRom {
    fn reset(&mut self, sr: f32) {
        waves();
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
    use crate::plugins::builtin::fl::plucked::tests::{note, play};

    #[test]
    fn waves_are_8_bit_and_normalised() {
        let w = waves();
        assert_eq!(w.len(), WAVE_NAMES.len());
        for (i, t) in w.iter().enumerate() {
            let peak = t.iter().fold(0f32, |m, x| m.max(x.abs()));
            assert!(peak > 0.9 && peak <= 1.0 + 1e-6, "{}: peak {peak}", WAVE_NAMES[i]);
            assert!(t.iter().all(|x| ((x * 127.0).round() - x * 127.0).abs() < 1e-3), "{} is not 8-bit", WAVE_NAMES[i]);
        }
    }

    /// Pressure, slide and pan reach one voice and leave the others alone.
    #[test]
    fn synths_follow_expression() {
        use crate::plugins::{Expr, MidiEvent};
        for id in ["karvus.waverom", "karvus.modal"] {
            let run = |ev: &[MidiEvent]| {
                let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
                p.activate(48000.0, 512).unwrap();
                let mut out = [vec![0f32; 0], vec![0f32; 0]];
                for b in 0..20 {
                    let (mut l, mut r) = ([0f32; 512], [0f32; 512]);
                    p.process_block([&[0.0; 512], &[0.0; 512]], [&mut l, &mut r], if b == 0 { ev } else { &[] });
                    out[0].extend(l);
                    out[1].extend(r);
                }
                out.map(|c| (c.iter().map(|x| (x * x) as f64).sum::<f64>() / c.len() as f64).sqrt())
            };
            let on = MidiEvent::note_on(0, 60, 100);
            let plain = run(&[on]);
            assert!(plain[0] > 1e-3, "{id}");
            let half = run(&[on, MidiEvent::expr(0, 60, Expr::Pressure, 0.5)]);
            assert!((half[0] / plain[0] - 0.5).abs() < 0.01, "{id}: {half:?} {plain:?}");
            let left = run(&[on, MidiEvent::expr(0, 60, Expr::Pan, -1.0)]);
            assert!(left[1] < 1e-6 && (left[0] / plain[0] - 1.0).abs() < 0.01, "{id}: {left:?}");
            // another key's, or one after the key was let go, changes nothing
            assert_eq!(run(&[on, MidiEvent::expr(0, 61, Expr::Pressure, 0.0)]), plain, "{id}");
            let dark = run(&[on, MidiEvent::expr(0, 60, Expr::Slide, 0.0)]);
            assert_eq!(dark[0] < 0.95 * plain[0], id == "karvus.waverom", "{id}: {dark:?}");
        }
    }

    #[test]
    fn plays_in_tune_and_stops() {
        let mut p = crate::plugins::builtin::create(DESC.id, 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        // a sine at A4, osc 2 silent, filter open
        let set = |p: &mut Box<dyn crate::plugins::Plugin>, name: &str, v: f32| {
            let i = P.iter().position(|d| d.name == name).unwrap();
            let d = &P[i];
            p.set_param(i, crate::plugins::builtin::to_norm(d, v));
        };
        set(&mut p, "Wave 1", 0.0);
        set(&mut p, "Osc mix", 0.0);
        set(&mut p, "Cutoff", 20000.0);
        set(&mut p, "Table read", 1.0);
        set(&mut p, "Release", 0.01);
        let out = play(&mut p, 40, &[(0, note(0, true, 69)), (20, note(0, false, 69))]);
        let f = crate::plugins::builtin::fl::plucked::tests::pitch(&out[2048..9600], 48000.0) as f32;
        assert!((f - 440.0).abs() < 3.0, "pitch {f}");
        let tail = &out[out.len() - 2048..];
        assert!(tail.iter().all(|x| x.abs() < 1e-4), "released voice still sounds");
    }
}
