//! Voice effects: Pitch shifter, Robotize and Vocoder.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, ParamDesc};
use crate::dsp::fft::{Fft, C32};
use crate::dsp::rt::{sane, Biquad, DelayLine, EnvFollower, Noise, Saw, Smoother};
use crate::plugins::MidiEvent;
use std::f32::consts::PI;

// ---------------------------------------------------------------- pitch shifter

const PITCH_P: &[ParamDesc] = &[
    lin("Semitones", -24.0, 24.0, 12.0, "st"),
    lin("Fine", -100.0, 100.0, 0.0, "ct"),
    log("Window", 10.0, 200.0, 50.0, "ms"),
    lin("Stereo", 0.0, 50.0, 0.0, "ct"),
    lin("Feedback", 0.0, 90.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static PITCH: Desc = Desc {
    id: "karvus.pitch",
    name: "Pitch shifter",
    category: "Glitch",
    instrument: false,
    help: "Realtime pitch shift with two crossfading read heads. A short window is grainy and quick, a long one smoother; feedback stacks shifts into rising or falling cascades. For clean, high-quality shifts use the sampler's algorithms.",
    params: PITCH_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Pitch::default()),
};

#[derive(Default)]
struct Pitch {
    line: [DelayLine; 2],
    phase: [f32; 2],
    fb: [f32; 2],
    win: Smoother,
    sr: f32,
}

impl Dsp for Pitch {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for l in self.line.iter_mut() {
            l.resize((0.25 * sr) as usize);
        }
        self.win.reset(sr, 50.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let cents = p[0] * 100.0 + p[1];
        let ratios = [2f32.powf((cents - p[3]) / 1200.0), 2f32.powf((cents + p[3]) / 1200.0)];
        let fb = p[4] / 100.0;
        let wet = p[5] / 100.0;
        let [ol, or] = output;
        for i in 0..ol.len() {
            let w = self.win.next(p[2] * 0.001 * self.sr).max(16.0);
            for c in 0..2 {
                let x = input[c][i];
                self.line[c].write(sane(x + self.fb[c] * fb));
                // the heads move through the window at (1 - ratio): faster than real time reads up
                self.phase[c] = (self.phase[c] + (1.0 - ratios[c]) / w).rem_euclid(1.0);
                let mut y = 0.0;
                for k in 0..2 {
                    let ph = (self.phase[c] + 0.5 * k as f32).fract();
                    // Hann gains: the two heads always sum to one
                    let g = (PI * ph).sin().powi(2);
                    y += self.line[c].read(1.0 + ph * w) * g;
                }
                self.fb[c] = y;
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

// ---------------------------------------------------------------- robotize

const ROBOT_P: &[ParamDesc] = &[log("Pitch", 40.0, 1000.0, 110.0, "Hz"), lin("Mix", 0.0, 100.0, 100.0, "%")];

pub static ROBOT: Desc = Desc {
    id: "karvus.robot",
    name: "Robotize",
    category: "Glitch",
    instrument: false,
    help: "Flattens any voice onto one pitch: the classic robot. Every short frame keeps its spectrum but loses its phase, and frames repeat at the chosen pitch. Automate Pitch for robot melodies.",
    params: ROBOT_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Robot::default()),
};

#[derive(Default)]
struct Robot {
    fft: Option<Fft>,
    n: usize,
    win: Vec<f32>,
    hist: [Vec<f32>; 2],
    h: usize,
    ola: [Vec<f32>; 2],
    r: usize,
    count: f32,
    frame: Vec<f32>,
    time: Vec<f32>,
    spec: Vec<C32>,
    /// A copy of the input delayed like the output, for the dry part of the mix.
    dry: [DelayLine; 2],
    sr: f32,
}

impl Dsp for Robot {
    fn reset(&mut self, sr: f32) {
        // about 21 ms frames
        let n = ((sr * 0.021) as usize).next_power_of_two().max(256);
        let fft = Fft::new(n);
        let bins = fft.bins();
        *self = Self {
            fft: Some(fft),
            n,
            win: crate::dsp::fft::hann(n),
            hist: [vec![0.0; n], vec![0.0; n]],
            ola: [vec![0.0; 2 * n], vec![0.0; 2 * n]],
            frame: vec![0.0; n],
            time: vec![0.0; n],
            spec: vec![C32::default(); bins],
            sr,
            ..Default::default()
        };
        for d in self.dry.iter_mut() {
            d.resize(n + 4);
        }
    }

    fn latency(&self, _p: &[f32]) -> usize {
        self.n
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let n = self.n;
        let hop = (self.sr / p[0].max(1.0)).clamp(8.0, n as f32);
        // Hann² frames at this hop sum to about 3n / (8 hop)
        let norm = hop / (0.375 * n as f32);
        let wet = p[1] / 100.0;
        let len = 2 * n;
        let Some(fft) = self.fft.as_mut() else { return };
        let [ol, or] = output;
        for i in 0..ol.len() {
            for c in 0..2 {
                self.hist[c][self.h] = input[c][i];
                self.dry[c].write(input[c][i]);
            }
            self.h = (self.h + 1) % n;
            self.count += 1.0;
            if self.count >= hop {
                self.count -= hop;
                for c in 0..2 {
                    for k in 0..n {
                        self.frame[k] = self.hist[c][(self.h + k) % n] * self.win[k];
                    }
                    fft.forward(&self.frame, &mut self.spec);
                    // keep the magnitudes, drop the phases: a zero-phase pulse with this spectrum
                    for b in self.spec.iter_mut() {
                        *b = C32::new(b.norm(), 0.0);
                    }
                    fft.inverse(&mut self.spec, &mut self.time);
                    for k in 0..n {
                        let v = self.time[(k + n / 2) % n] * self.win[k] * norm;
                        self.ola[c][(self.r + k) % len] += v;
                    }
                }
            }
            for c in 0..2 {
                let y = self.ola[c][self.r];
                self.ola[c][self.r] = 0.0;
                let x = self.dry[c].read(n as f32);
                let out = x + (y - x) * wet;
                if c == 0 {
                    ol[i] = out;
                } else {
                    or[i] = out;
                }
            }
            self.r = (self.r + 1) % len;
        }
    }
}

// ---------------------------------------------------------------- vocoder

const CHORDS: &[&[i32]] = &[&[0], &[0, 7], &[0, 12], &[0, 4, 7], &[0, 3, 7], &[0, 5, 7], &[0, 7, 12, 19]];
const BAND_COUNTS: [usize; 4] = [8, 16, 24, 32];
const MAX_BANDS: usize = 32;

const VOCODER_P: &[ParamDesc] = &[
    choice("Bands", &["8", "16", "24", "32"], 2.0),
    int("Note", 24.0, 84.0, 48.0),
    choice("Chord", &["Single", "Fifth", "Octave", "Major", "Minor", "Sus4", "Power"], 0.0),
    lin("Noise", 0.0, 100.0, 5.0, "%"),
    lin("Formant", -12.0, 12.0, 0.0, "st"),
    log("Attack", 0.5, 100.0, 5.0, "ms"),
    log("Release", 5.0, 500.0, 40.0, "ms"),
    lin("Sibilance", 0.0, 100.0, 30.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    choice("Carrier", &["Built-in", "Sidechain"], 0.0),
];

pub static VOCODER: Desc = Desc {
    id: "karvus.vocoder",
    name: "Vocoder",
    category: "Glitch",
    instrument: false,
    help: "Makes the input speak through a synth: its band levels shape a built-in saw carrier at Note with an optional chord. Formant moves the bands; Sibilance lets the input's S and T sounds through. With Carrier on Sidechain, another track (picked in the mixer) is the synth instead.",
    params: VOCODER_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Vocoder::default()),
};

#[derive(Default)]
struct Vocoder {
    modf: [Biquad; MAX_BANDS],
    car: [[Biquad; 2]; MAX_BANDS],
    env: [EnvFollower; MAX_BANDS],
    saws: [Saw; 4],
    noise: Noise,
    sib: Biquad,
    /// (bands, formant) the filters were made for.
    made: (usize, f32),
    times: (f32, f32),
    sr: f32,
}

impl Vocoder {
    fn make(&mut self, bands: usize, formant: f32) {
        self.made = (bands, formant);
        let (lo, hi) = (110.0f32, 7500.0f32.min(self.sr * 0.4));
        let ratio = (hi / lo).powf(1.0 / (bands - 1) as f32);
        let q = ratio.sqrt() / (ratio - 1.0);
        let shift = 2f32.powf(formant / 12.0);
        for b in 0..bands {
            let fc = lo * ratio.powi(b as i32);
            self.modf[b].c = biquad_coeffs(2, fc, q, 0.0, self.sr);
            let c = biquad_coeffs(2, (fc * shift).min(self.sr * 0.45), q, 0.0, self.sr);
            for k in self.car[b].iter_mut() {
                k.c = c;
            }
        }
    }
}

impl Dsp for Vocoder {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        self.sib.c = biquad_coeffs(1, 5000.0f32.min(sr * 0.4), 0.707, 0.0, sr);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let bands = BAND_COUNTS[(p[0].round() as usize).min(3)];
        if (bands, p[4]) != self.made {
            self.make(bands, p[4]);
        }
        if (p[5], p[6]) != self.times {
            self.times = (p[5], p[6]);
            for e in self.env.iter_mut() {
                e.set(sr, p[5], p[6]);
            }
        }
        let chord = CHORDS[(p[2].round() as usize).min(CHORDS.len() - 1)];
        let f0 = 440.0 * 2f32.powf((p[1].round() - 69.0) / 12.0);
        let noise_amt = p[3] / 100.0;
        let sib = p[7] / 100.0;
        let wet = p[8] / 100.0;
        // more bands each pass less: keep the level about the same
        let gain = 100.0 / (bands as f32).sqrt();
        let voices = (chord.len() as f32).sqrt();
        // each chord note's frequency, once per block
        let mut freqs = [0.0f32; 4];
        for (f, st) in freqs.iter_mut().zip(chord.iter()) {
            *f = f0 * 2f32.powf(*st as f32 / 12.0);
        }
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            let m = 0.5 * (l + r);
            let mut carrier = 0.0;
            match cx.key.filter(|_| p[9] > 0.5) {
                // another track plays the synth
                Some(k) => carrier = 0.5 * (k[0][i] + k[1][i]) * 2.0,
                None => {
                    for k in 0..chord.len().min(4) {
                        carrier += self.saws[k].next(freqs[k], sr);
                    }
                    carrier /= voices;
                }
            }
            carrier = carrier * (1.0 - noise_amt) + self.noise.next() * noise_amt;
            let mut y = 0.0;
            for b in 0..bands {
                let level = self.env[b].next(self.modf[b].next(m).abs());
                let [c1, c2] = &mut self.car[b];
                y += c2.next(c1.next(carrier)) * level;
            }
            let y = sane(y * gain + self.sib.next(m) * sib);
            ol[i] = l + (y - l) * wet;
            or[i] = r + (y - r) * wet;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    #[test]
    fn pitch_shifts_an_octave() {
        let x = sine(440.0, 0.6, 0.5, 48000);
        let y = render("karvus.pitch", &[("Semitones", 12.0)], &x);
        let (up, orig) = (tone_level(&y.channels[0], 880.0, 48000), tone_level(&y.channels[0], 440.0, 48000));
        assert!(up > 0.2 && up > orig * 5.0, "880 {up} 440 {orig}");
        let y = render("karvus.pitch", &[("Semitones", -12.0)], &x);
        let (down, orig) = (tone_level(&y.channels[0], 220.0, 48000), tone_level(&y.channels[0], 440.0, 48000));
        assert!(down > 0.2 && down > orig * 5.0, "220 {down} 440 {orig}");
    }

    #[test]
    fn robot_sets_the_pitch() {
        // a 300 Hz input on a 110 Hz robot: the output's lines sit on 110 Hz harmonics
        let x = sine(300.0, 0.8, 0.5, 48000);
        let y = render("karvus.robot", &[("Pitch", 110.0)], &x);
        let (h3, orig) = (tone_level(&y.channels[0], 330.0, 48000), tone_level(&y.channels[0], 300.0, 48000));
        let level = rms(&y.channels[0][9600..]) / rms(&x.channels[0][9600..]);
        assert!(h3 > orig * 3.0, "330 {h3} vs 300 {orig}");
        assert!(level > 0.3 && level < 3.0, "level {level}");
    }

    #[test]
    fn vocoder_speaks_at_the_note() {
        let sr = 48000;
        // noise in: the output is tonal at the carrier (note 48 = 130.8 Hz)
        let mut x = AudioBuf::new(2, sr as usize, sr);
        let mut n = crate::dsp::rt::Noise::default();
        for i in 0..sr as usize {
            let v = n.next() * 0.3;
            x.channels[0][i] = v;
            x.channels[1][i] = v;
        }
        let y = render("karvus.vocoder", &[("Noise", 0.0), ("Sibilance", 0.0)], &x);
        let f0 = 440.0 * 2f32.powf((48.0 - 69.0) / 12.0);
        let (on, off) = (tone_level(&y.channels[0], f0 * 3.0, sr), tone_level(&y.channels[0], f0 * 3.5, sr));
        let level = rms(&y.channels[0][9600..]) / rms(&x.channels[0][9600..]);
        assert!(on > off * 5.0, "harmonic {on} vs between {off}");
        assert!(level > 0.2 && level < 5.0, "level {level}");
        // silence in, silence out
        let y = render("karvus.vocoder", &[], &sine(100.0, 0.5, 0.0, sr));
        assert!(rms(&y.channels[0]) < 1e-4);
    }
}
