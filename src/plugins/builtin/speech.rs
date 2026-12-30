//! Making voices clean, even or strange: De-esser, Voice leveler, Denoiser, Whisper and Telephone.
//!
//! The De-esser's "Sharpness" detector is ported from DeBess (Airwindows):
//!
//! Copyright (c) 2018 Chris Johnson
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy of this software
//! and associated documentation files (the "Software"), to deal in the Software without
//! restriction, including without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the
//! Software is furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all copies or
//! substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING
//! BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
//! DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::fft::C32;
use crate::dsp::rt::split::Split;
use crate::dsp::rt::stft::Stft;
use crate::dsp::rt::{db_to_gain, gain_to_db, ms_coef, saturate, Biquad, Delay, Noise, Oversampler, Smoother};
use crate::plugins::MidiEvent;

// ---------------------------------------------------------------- de-esser

const DEESS_P: &[ParamDesc] = &[
    choice("Finds", &["Bright parts", "Sharpness"], 0.0),
    choice("Turns down", &["Only the highs", "Everything"], 0.0),
    log("Frequency", 2000.0, 12_000.0, 5500.0, "Hz"),
    lin("Sensitivity", 0.0, 100.0, 50.0, "%"),
    lin("Range", 0.0, 30.0, 10.0, "dB"),
    log("Release", 10.0, 300.0, 50.0, "ms"),
    choice("Listen", &["Off", "What is taken out", "What it hears"], 0.0),
];
pub const DEESS_GR: usize = 0;

pub static DEESSER: Desc = Desc {
    id: "karvus.deesser",
    name: "De-esser",
    category: "Voice",
    instrument: false,
    help: "Turns down S, SH and T sounds that hiss. It compares the highs with the rest, so quiet and loud words are treated alike. Set Frequency where the hiss begins (Listen helps), then Sensitivity until only the esses go. Sharpness looks at how jagged the wave is instead, and is quicker.",
    params: DEESS_P,
    meters: 1,
    scope: 0,
    new: || Box::new(Deesser::default()),
};

#[derive(Default)]
struct Deesser {
    split: [Split; 2],
    ahead: [Delay; 2],
    high: f32,
    low: f32,
    gr: f32,
    /// Sharpness: the last samples and the slopes of their slopes.
    s: [f32; 16],
    m: [f32; 16],
    sr: f32,
}

/// How long it looks ahead.
const AHEAD_MS: f32 = 1.5;

impl Deesser {
    /// How jagged the last few samples are, as DeBess tells it.
    fn sharp(&mut self, x: f32, most: usize) -> f32 {
        self.s.copy_within(0..most, 1);
        self.s[0] = x;
        let (s, m) = (&self.s, &mut self.m);
        for k in 1..most {
            m[k] = (s[k] - s[k + 1]) * ((s[k - 1] - s[k]) / 1.3);
        }
        let area = (most * most) as f32;
        let mut sense = (m[1] - m[2]).abs() * area;
        for k in 1..most - 1 {
            let by = (m[k] - m[k + 1]).abs() * area;
            if by < 1.0 {
                sense *= by;
            }
        }
        sense
    }
}

impl Dsp for Deesser {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        self.ahead.iter_mut().for_each(|d| d.resize((AHEAD_MS * 0.001 * sr) as usize));
    }

    fn latency(&self, _p: &[f32]) -> usize {
        (AHEAD_MS * 0.001 * self.sr) as usize
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        for s in self.split.iter_mut() {
            s.set(&[p[2]], sr);
        }
        let mean = ms_coef(sr, 4.0);
        let (att, rel) = (ms_coef(sr, 0.7), ms_coef(sr, p[5]));
        // the share of the highs from which it is an S (a voiced sound has a tenth, an S nearly all)
        let from = 0.95 - 0.85 * p[3] / 100.0;
        let intensity = (p[3] / 100.0).powi(5) * 8192.0 * 44_100.0 / sr;
        let (sharp, whole) = (p[0] > 0.5, p[1] > 0.5);
        let listen = p[6].round() as i32;
        let [ol, or] = output;
        let mut most = 0.0f32;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            let [a, b] = &mut self.split;
            let (l, r) = (a.next(self.ahead[0].push(x[0])), b.next(self.ahead[1].push(x[1])));
            // (its own ears are not delayed: the delay is what lets it be in time)
            let h = 0.5 * (x[0] + x[1]);
            let want = if sharp {
                let s = self.sharp(h, 12);
                let over = (intensity * intensity * s).min(intensity).max(0.0);
                gain_to_db(1.0 + over).min(p[4])
            } else {
                // first difference: a gentle high-pass that needs no filter of its own
                let d = h - self.s[0];
                self.s[0] = h;
                let k = (std::f32::consts::PI * p[2] / sr).sin() * 2.0;
                self.high = d * d / (k * k) + (self.high - d * d / (k * k)) * mean;
                self.low = h * h + (self.low - h * h) * mean;
                let share = (self.high / (self.high + self.low + 1e-9)).sqrt();
                if self.high + self.low < 1e-7 { 0.0 } else { ((share - from) / 0.25).clamp(0.0, 1.0) * p[4] }
            };
            self.gr = want + (self.gr - want) * if want > self.gr { att } else { rel };
            most = most.max(self.gr);
            let g = db_to_gain(-self.gr);
            let (gl, gh) = (if whole { g } else { 1.0 }, g);
            let y = [l[0] * gl + l[1] * gh, r[0] * gl + r[1] * gh];
            let y = match listen {
                1 => [l[0] + l[1] - y[0], r[0] + r[1] - y[1]],
                2 => [l[1], r[1]],
                _ => y,
            };
            ol[i] = y[0];
            or[i] = y[1];
        }
        cx.shared.peak_meter(DEESS_GR, most);
    }
}

// ---------------------------------------------------------------- voice leveler

const LEVEL_P: &[ParamDesc] = &[
    lin("Target", -40.0, -6.0, -18.0, "LUFS"),
    log("Speed", 0.05, 3.0, 0.4, "s"),
    lin("Most up", 0.0, 24.0, 9.0, "dB"),
    lin("Most down", 0.0, 24.0, 12.0, "dB"),
    lin("Silence", -70.0, -20.0, -45.0, "LUFS"),
    lin("Breath guard", 0.0, 100.0, 60.0, "%"),
    lin("Amount", 0.0, 100.0, 100.0, "%"),
];
pub const LEVEL_GAIN: usize = 0;

pub static LEVELER: Desc = Desc {
    id: "karvus.leveler",
    name: "Voice leveler",
    category: "Voice",
    instrument: false,
    help: "Rides the fader for you: quiet words come up and loud ones down until all are as loud as Target, without the sound of a compressor. Whatever is quieter than Silence, and breaths with Breath guard, keep the level they had.",
    params: LEVEL_P,
    meters: 1,
    scope: 0,
    new: || Box::new(Leveler::default()),
};

#[derive(Default)]
struct Leveler {
    shelf: [Biquad; 2],
    cut: [Biquad; 2],
    ahead: [Delay; 2],
    power: f32,
    high: f32,
    last: f32,
    gain: f32,
    /// The loudest lately: what is far below it is a word dying away.
    top: f32,
    /// Heard something to go by.
    begun: bool,
    sr: f32,
}

const LEVEL_AHEAD_MS: f32 = 30.0;

impl Dsp for Leveler {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, top: -100.0, ..Default::default() };
        self.ahead.iter_mut().for_each(|d| d.resize((LEVEL_AHEAD_MS * 0.001 * sr) as usize));
        for c in 0..2 {
            // (K-weighting, near enough at any rate)
            self.shelf[c].c = biquad_coeffs(6, 1500.0, 0.707, 4.0, sr);
            self.cut[c].c = biquad_coeffs(1, 38.0, 0.5, 0.0, sr);
        }
    }

    fn latency(&self, _p: &[f32]) -> usize {
        (LEVEL_AHEAD_MS * 0.001 * self.sr) as usize
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let mean = ms_coef(sr, 60.0);
        let slow = ms_coef(sr, p[1] * 1000.0 / 3.0);
        let quick = ms_coef(sr, 40.0);
        let [ol, or] = output;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            let mut e = 0.0;
            for c in 0..2 {
                let w = self.cut[c].next(self.shelf[c].next(x[c]));
                e += w * w;
            }
            self.power = e + (self.power - e) * mean;
            let m = 0.5 * (x[0] + x[1]);
            let d = m - self.last;
            self.last = m;
            self.high = d * d + (self.high - d * d) * mean;
            let loud = -0.691 + 10.0 * (self.power + 1e-12).log10();
            // a breath is quiet and nearly all highs
            let airy = (self.high / (self.power + 1e-12)).sqrt() * sr / 48_000.0;
            let breath = p[5] > 0.0 && airy > 1.05 - 0.9 * p[5] / 100.0 && loud < p[0] - 8.0;
            self.top = loud.max(self.top - 8.0 / sr);
            if loud > p[4] && loud > self.top - 6.0 && !breath {
                let want = (p[0] - loud).clamp(-p[3], p[2]);
                self.gain = want + (self.gain - want) * if self.begun { slow } else { quick };
                self.begun |= (want - self.gain).abs() < 1.0;
            }
            let g = db_to_gain(self.gain * p[6] / 100.0);
            ol[i] = self.ahead[0].push(x[0]) * g;
            or[i] = self.ahead[1].push(x[1]) * g;
        }
        cx.shared.set_meter(LEVEL_GAIN, self.gain * p[6] / 100.0);
    }
}

// ---------------------------------------------------------------- denoiser

/// Bands the noise is remembered in (saved with the device).
pub const NOISE_BANDS: usize = 96;

const DENOISE_P: &[ParamDesc] = &[
    choice("Noise", &["Found by itself", "Learned"], 0.0),
    toggle("Learn", false),
    lin("Amount", 0.0, 40.0, 14.0, "dB"),
    lin("Sensitivity", -6.0, 12.0, 3.0, "dB"),
    lin("Smoothing", 0.0, 100.0, 50.0, "%"),
    toggle("Listen", false),
];
pub const NOISE_FROM: usize = 0;
pub const NOISE_LEARN: usize = 1;
pub const DENOISER_ID: &str = "karvus.denoiser";

pub static DENOISER: Desc = Desc {
    id: DENOISER_ID,
    name: "Denoiser",
    category: "Voice",
    instrument: false,
    help: "Takes hiss, hum and room noise out from under a voice. By itself it goes by the quietest moments; for the best result play a stretch with nothing but the noise, click Learn, and click it again when it has passed. Amount is how far the noise goes down; Listen plays what is taken out.",
    params: DENOISE_P,
    meters: 0,
    // (the noise as it is being learned, for the panel to keep)
    scope: NOISE_BANDS,
    new: || Box::new(Denoiser::default()),
};

/// The noise as saved: a level in dB for each band.
pub fn noise_data(bands: &[f32]) -> Vec<u8> {
    bands.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn noise_of(data: &[u8]) -> Option<Box<[f32; NOISE_BANDS]>> {
    let v: Vec<f32> = data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let v: Box<[f32; NOISE_BANDS]> = v.into_boxed_slice().try_into().ok()?;
    v.iter().all(|x| x.is_finite()).then_some(v)
}
pub fn prepare_noise(data: &[u8]) -> Option<Box<dyn std::any::Any + Send>> {
    noise_of(data).map(|b| b as _)
}

#[derive(Default)]
struct Denoiser {
    frames: Stft,
    /// Per bin: power smoothed over time, its lowest lately (two halves of a window), the noise
    /// taught, the last clean power and the gain.
    power: Vec<f32>,
    low: [Vec<f32>; 2],
    taught: Vec<f32>,
    clean: Vec<f32>,
    gain: Vec<f32>,
    work: Vec<f32>,
    /// The first bin of each band.
    band: Vec<usize>,
    count: usize,
    learning: f32,
    sum: Vec<f32>,
    learned: Option<Box<[f32; NOISE_BANDS]>>,
    sr: f32,
}

impl Denoiser {
    fn teach(&mut self) {
        let Some(l) = &self.learned else { return };
        for (b, w) in self.band.windows(2).enumerate() {
            self.taught[w[0]..w[1]].fill(10f32.powf(l[b].clamp(-200.0, 60.0) / 10.0));
        }
    }
}

impl Dsp for Denoiser {
    fn reset(&mut self, sr: f32) {
        let learned = self.learned.take();
        *self = Self { sr, learned, ..Default::default() };
        self.frames.resize(Stft::size_for(sr, 40.0));
        let bins = self.frames.bins();
        for v in [&mut self.power, &mut self.taught, &mut self.clean, &mut self.work, &mut self.sum] {
            *v = vec![0.0; bins];
        }
        self.gain = vec![1.0; bins];
        self.low = [vec![f32::MAX; bins], vec![f32::MAX; bins]];
        // bands: single bins at the bottom, about a tenth of an octave higher up
        let ratio = (bins as f32 / 4.0).powf(1.0 / NOISE_BANDS as f32);
        self.band = vec![0; NOISE_BANDS + 1];
        for b in 1..=NOISE_BANDS {
            let left = NOISE_BANDS - b;
            self.band[b] = ((4.0 * ratio.powi(b as i32)) as usize).max(self.band[b - 1] + 1).min(bins - left);
        }
        self.band[NOISE_BANDS] = bins;
        self.teach();
    }

    fn load_data(&mut self, data: &[u8]) {
        self.learned = noise_of(data);
        self.teach();
    }

    fn take(&mut self, mail: &mut Option<Box<dyn std::any::Any + Send>>) {
        if let Some(new) = mail.as_mut().and_then(|m| m.downcast_mut::<[f32; NOISE_BANDS]>()) {
            match &mut self.learned {
                Some(own) => own.copy_from_slice(new),
                None => {
                    if let Some(Ok(b)) = mail.take().map(|m| m.downcast::<[f32; NOISE_BANDS]>()) {
                        self.learned = Some(b);
                    }
                }
            }
            self.teach();
        }
    }

    fn latency(&self, _p: &[f32]) -> usize {
        self.frames.latency()
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let learn = p[NOISE_LEARN] > 0.5;
        if !learn {
            self.learning = 0.0;
        }
        let known = p[0] > 0.5 && self.learned.is_some();
        let (floor, over) = (db_to_gain(-p[2]), 10f32.powf(p[3] / 10.0));
        let hop = self.frames.size() / 4;
        // the lowest of the last 1.2 to 2.4 s
        let window = (1.2 * self.sr / hop as f32) as usize;
        let (calm, wide) = (0.55 + 0.4 * p[4] / 100.0, (p[4] / 100.0 * 3.0).round() as usize);
        let Self { frames, power, low, taught, clean, gain, work, band, count, learning, sum, .. } = self;
        let [ol, or] = output;
        for i in 0..ol.len() {
            let y = frames.next([input[0][i], input[1][i]], hop as f32, false, |s| {
                *count += 1;
                if *count % window == 0 {
                    let [a, b] = low;
                    a.copy_from_slice(b);
                    b.fill(f32::MAX);
                }
                let bins = power.len();
                for k in 0..bins {
                    let e = 0.5 * (s[0][k].norm_sqr() + s[1][k].norm_sqr());
                    work[k] = e;
                    power[k] = if *count == 1 { e } else { e + (power[k] - e) * 0.8 };
                    // (digital silence is not the noise)
                    if power[k] > 1e-11 && *count > 4 {
                        low[1][k] = low[1][k].min(power[k]);
                    }
                }
                if learn {
                    if *learning == 0.0 {
                        sum.fill(0.0);
                    }
                    *learning += 1.0;
                    for (a, e) in sum.iter_mut().zip(work.iter()) {
                        *a += e;
                    }
                    if let Some(show) = &cx.shared.scope {
                        for w in band.windows(2) {
                            let e = sum[w[0]..w[1]].iter().sum::<f32>() / (w[1] - w[0]) as f32 / *learning;
                            show.write(&[10.0 * (e + 1e-20).log10()]);
                        }
                    }
                }
                for k in 0..bins {
                    let noise = if known { taught[k] } else { low[0][k].min(low[1][k]) };
                    let noise = if noise == f32::MAX { 0.0 } else { noise * if known { 1.0 } else { 2.2 } * over } + 1e-20;
                    // how far it stands out, now and a moment ago: slow to trust lone blips
                    let now = (work[k] / noise - 1.0).max(0.0);
                    let snr = calm * clean[k] / noise + (1.0 - calm) * now;
                    let g = snr / (1.0 + snr);
                    clean[k] = g * g * work[k];
                    gain[k] = g;
                }
                for k in 0..bins {
                    let (a, b) = (k.saturating_sub(wide), (k + wide + 1).min(bins));
                    let g = gain[a..b].iter().sum::<f32>() / (b - a) as f32;
                    let g = if learn { 1.0 } else { floor + (1.0 - floor) * g };
                    let g = if p[5] > 0.5 { 1.0 - g } else { g };
                    s[0][k] *= g;
                    s[1][k] *= g;
                }
            });
            ol[i] = y[0];
            or[i] = y[1];
        }
    }
}

// ---------------------------------------------------------------- whisper

const WHISPER_P: &[ParamDesc] = &[
    lin("Amount", 0.0, 100.0, 100.0, "%"),
    lin("Formant", -12.0, 12.0, 0.0, "st"),
    lin("Air", -12.0, 12.0, 3.0, "dB"),
    lin("Clarity", 0.0, 100.0, 50.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];

pub static WHISPER: Desc = Desc {
    id: "karvus.whisper",
    name: "Whisper",
    category: "Voice",
    instrument: false,
    help: "Takes the pitch out of a voice and leaves the breath: words stay clear, the note is gone. Formant makes the whisperer bigger or smaller, Clarity follows the vowels more closely. Halfway it is a hoarse voice.",
    params: WHISPER_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Whisper::default()),
};

#[derive(Default)]
struct Whisper {
    frames: Stft,
    /// Sums of the power up to each bin, to smooth it over any width.
    sums: [Vec<f32>; 2],
    random: Noise,
    sr: f32,
}

impl Dsp for Whisper {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, random: Noise(0x3B1E_A7F5), ..Default::default() };
        self.frames.resize(Stft::size_for(sr, 21.0));
        self.sums = std::array::from_fn(|_| vec![0.0; self.frames.bins() + 1]);
    }

    fn latency(&self, _p: &[f32]) -> usize {
        self.frames.latency()
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let n = self.frames.size();
        let hz = self.sr / n as f32;
        let mix = p[0] / 100.0;
        let (own, air) = ((mix * std::f32::consts::FRAC_PI_2).cos(), (mix * std::f32::consts::FRAC_PI_2).sin());
        let formant = 2f32.powf(p[1] / 12.0);
        // half the width the power is smoothed over: wide enough to lose the harmonics
        let half = (330.0 - 200.0 * p[3] / 100.0) / hz;
        let out = db_to_gain(p[4]);
        let Self { frames, sums, random, .. } = self;
        let [ol, or] = output;
        for i in 0..ol.len() {
            let y = frames.next([input[0][i], input[1][i]], n as f32 / 4.0, false, |s| {
                for c in 0..2 {
                    let mut t = 0.0f32;
                    for (k, b) in s[c].iter().enumerate() {
                        sums[c][k] = t;
                        t += b.norm_sqr();
                    }
                    let last = s[c].len();
                    sums[c][last] = t;
                }
                let bins = s[0].len();
                for k in 0..bins {
                    let at = k as f32 / formant;
                    let (a, b) = (((at - half).max(0.0) as usize).min(bins), ((at + half) as usize + 1).min(bins));
                    // both channels breathe together: what was in the middle stays there
                    let (x, z) = (random.next(), random.next());
                    let breath = C32::new(x, z) * (2.6 * air * db_to_gain(p[2] * ((k as f32 * hz / 1500.0).max(0.1).log2() / 3.0).clamp(-1.0, 1.0)));
                    for c in 0..2 {
                        let e = if b > a { ((sums[c][b] - sums[c][a]).max(0.0) / (b - a) as f32).sqrt() } else { 0.0 };
                        s[c][k] = (s[c][k] * own + breath * e) * out;
                    }
                }
            });
            ol[i] = y[0];
            or[i] = y[1];
        }
    }
}

// ---------------------------------------------------------------- telephone

const PHONE_P: &[ParamDesc] = &[
    choice("Kind", &["Old phone", "Mobile", "Walkie-talkie", "AM radio", "Megaphone", "Intercom", "Tiny speaker", "Next room"], 0.0),
    lin("Tone", -12.0, 12.0, 0.0, "st"),
    lin("Drive", 0.0, 36.0, 10.0, "dB"),
    lin("Noise", 0.0, 100.0, 15.0, "%"),
    lin("Break-up", 0.0, 100.0, 0.0, "%"),
    toggle("Mono", true),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 12.0, 0.0, "dB"),
];

pub static PHONE: Desc = Desc {
    id: "karvus.telephone",
    name: "Telephone",
    category: "Voice",
    instrument: false,
    help: "A voice through something small and bad: a phone, a radio, a megaphone, the wall of the next room. Tone makes the thing bigger or smaller, Break-up is a bad connection, the same one each time the song plays.",
    params: PHONE_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Phone::default()),
};

/// What one of them does to a sound: where it ends below and above, how steeply (pairs of
/// poles), what rings (Hz, Q, dB), how unevenly it bends, and what its noise is made of.
struct Thing {
    low: f32,
    high: f32,
    steep: usize,
    ring: [(f32, f32, f32); 2],
    uneven: f32,
    drive: f32,
    hiss: f32,
    hum: f32,
    /// Samples a second and steps, for the digital ones (0: none).
    rate: f32,
    steps: f32,
}

const THINGS: &[Thing] = &[
    Thing { low: 340.0, high: 3300.0, steep: 2, ring: [(1100.0, 1.2, 5.0), (2400.0, 3.0, 6.0)], uneven: 0.35, drive: 1.0, hiss: 0.6, hum: 0.5, rate: 0.0, steps: 0.0 },
    Thing { low: 240.0, high: 3500.0, steep: 3, ring: [(800.0, 1.0, 2.0), (2800.0, 2.0, 3.0)], uneven: 0.0, drive: 0.5, hiss: 0.15, hum: 0.0, rate: 8000.0, steps: 60.0 },
    Thing { low: 480.0, high: 2700.0, steep: 2, ring: [(1500.0, 1.5, 9.0), (2300.0, 4.0, 5.0)], uneven: 0.2, drive: 4.0, hiss: 1.0, hum: 0.0, rate: 0.0, steps: 0.0 },
    Thing { low: 130.0, high: 4300.0, steep: 2, ring: [(300.0, 1.0, 3.0), (2000.0, 0.8, 2.0)], uneven: 0.25, drive: 1.5, hiss: 0.9, hum: 0.8, rate: 0.0, steps: 0.0 },
    Thing { low: 420.0, high: 4800.0, steep: 2, ring: [(1250.0, 3.0, 10.0), (2900.0, 4.0, 8.0)], uneven: 0.5, drive: 3.0, hiss: 0.3, hum: 0.0, rate: 0.0, steps: 0.0 },
    Thing { low: 300.0, high: 2900.0, steep: 1, ring: [(700.0, 4.0, 9.0), (1700.0, 5.0, 7.0)], uneven: 0.4, drive: 1.5, hiss: 0.5, hum: 1.0, rate: 0.0, steps: 0.0 },
    Thing { low: 700.0, high: 9000.0, steep: 1, ring: [(1800.0, 2.0, 7.0), (5200.0, 3.0, 5.0)], uneven: 0.15, drive: 1.5, hiss: 0.1, hum: 0.0, rate: 0.0, steps: 0.0 },
    Thing { low: 60.0, high: 420.0, steep: 1, ring: [(140.0, 2.0, 5.0), (280.0, 3.0, 4.0)], uneven: 0.0, drive: 0.2, hiss: 0.03, hum: 0.1, rate: 0.0, steps: 0.0 },
];

#[derive(Default)]
struct Phone {
    below: [[Biquad; 3]; 2],
    above: [[Biquad; 3]; 2],
    ring: [[Biquad; 2]; 2],
    /// The noise goes through the same speaker.
    air: [Biquad; 2],
    bend: [Oversampler; 2],
    made: (i32, f32),
    random: Noise,
    hum: f32,
    held: [f32; 2],
    step: f32,
    /// The connection: how good it is, how good it is getting, samples until that changes.
    line: Smoother,
    to: f32,
    wait: f32,
    even: [Biquad; 2],
    sr: f32,
}

impl Dsp for Phone {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, made: (-1, 0.0), to: 1.0, random: Noise(0x7E1E_F0E5), ..Default::default() };
        self.bend.iter_mut().for_each(|b| b.reset(sr));
        self.line.reset(sr, 3.0);
        self.even.iter_mut().for_each(|b| b.c = biquad_coeffs(1, 25.0, 0.707, 0.0, sr));
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let kind = (p[0].round() as i32).clamp(0, THINGS.len() as i32 - 1);
        let t = &THINGS[kind as usize];
        if (kind, p[1]) != self.made {
            self.made = (kind, p[1]);
            let by = 2f32.powf(p[1] / 12.0);
            let q = [&[0.707][..], &[0.541, 1.307], &[0.518, 0.707, 1.932]][t.steep - 1];
            for c in 0..2 {
                for k in 0..3 {
                    let own = |ty: usize, f: f32| q.get(k).map_or(crate::dsp::rt::BYPASS, |q| biquad_coeffs(ty, (f * by).min(sr * 0.45), *q, 0.0, sr));
                    self.below[c][k].c = own(1, t.low);
                    self.above[c][k].c = own(0, t.high);
                }
                for (b, (f, q, db)) in self.ring[c].iter_mut().zip(t.ring) {
                    b.c = biquad_coeffs(4, (f * by).min(sr * 0.45), q, db, sr);
                }
            }
            self.air[0].c = biquad_coeffs(1, t.low * by * 0.7, 0.5, 0.0, sr);
            self.air[1].c = biquad_coeffs(0, (t.high * by).min(sr * 0.45), 0.5, 0.0, sr);
        }
        let drive = db_to_gain(p[2]) * t.drive;
        // about as loud at any drive
        let after = db_to_gain(p[7]) * (1.0 / drive + 0.18);
        let noise = (p[3] / 100.0).powi(2) * 0.12;
        let (bad, mono, wet) = (p[4] / 100.0, p[5] > 0.5, p[6] / 100.0);
        let lean = t.uneven;
        let [ol, or] = output;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            let mut v = if mono { [0.5 * (x[0] + x[1]); 2] } else { x };
            self.wait -= 1.0;
            if self.wait <= 0.0 {
                let r = 0.5 + 0.5 * self.random.next();
                self.to = if r < bad * 0.75 { 0.25 * self.random.next().max(0.0) } else { 1.0 };
                self.wait = sr * (0.02 + (0.25 - 0.19 * bad) * (0.5 + 0.5 * self.random.next()));
            }
            let line = self.line.next(if bad > 0.0 { self.to } else { 1.0 });
            for c in 0..if mono { 1 } else { 2 } {
                v[c] = self.below[c].iter_mut().fold(v[c], |x, b| b.next(x));
                v[c] = self.ring[c][0].next(v[c]);
                // (the middle of the curve is moved, so it bends one side first)
                v[c] = self.bend[c].run(v[c] * drive * line, |x| saturate(x + lean) - saturate(lean));
            }
            if t.rate > 0.0 {
                self.step += t.rate / sr;
                if self.step >= 1.0 {
                    self.step -= 1.0;
                    // (finer steps for quiet sounds, as phones do it)
                    for (h, x) in self.held.iter_mut().zip(v) {
                        let a = x.abs().min(1.0).sqrt();
                        *h = ((a * t.steps).round() / t.steps).powi(2) * x.signum();
                    }
                }
                v = self.held;
            }
            let mut hiss = self.random.next() * t.hiss;
            if t.hum > 0.0 {
                self.hum = (self.hum + 50.0 / sr).fract();
                let h = 2.0 * self.hum - 1.0;
                hiss += (h * h * h - h) * 1.6 * t.hum;
            }
            let [a, b] = &mut self.air;
            let hiss = b.next(a.next(hiss)) * noise * (2.0 - line);
            for c in 0..if mono { 1 } else { 2 } {
                v[c] = self.even[c].next(v[c]);
                v[c] = self.ring[c][1].next(v[c]);
                v[c] = self.above[c].iter_mut().fold(v[c], |x, b| b.next(x)) * after + hiss;
            }
            if mono {
                v[1] = v[0];
            }
            ol[i] = x[0] + (v[0] - x[0]) * wet;
            or[i] = x[1] + (v[1] - x[1]) * wet;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use super::*;
    use crate::audio::AudioBuf;
    use crate::dsp::rt::track::{tests::voice, Track};

    const SR: u32 = 48_000;

    fn both(v: Vec<f32>) -> AudioBuf {
        let mut b = AudioBuf::new(2, v.len(), SR);
        b.channels = vec![v.clone(), v];
        b
    }
    fn db(a: &[f32], b: &[f32]) -> f32 {
        20.0 * (rms(a) / rms(b).max(1e-9)).log10()
    }
    /// Half a second sung, then half a second of S.
    fn word(level: f32) -> AudioBuf {
        let mut hp = Biquad::new(biquad_coeffs(1, 6000.0, 0.9, 0.0, SR as f32));
        let mut n = Noise(11);
        let mut v = voice(SR as f32, 24_000, |_| 180.0);
        v.extend((0..24_000).map(|_| hp.next(n.next()) * 0.25));
        both(v.iter().map(|x| x * level).collect())
    }

    #[test]
    fn only_the_esses_go_down() {
        for finds in [0.0, 1.0] {
            for level in if finds == 0.0 { &[1.0, 0.1][..] } else { &[1.0] } {
                let x = word(*level);
                let y = render("karvus.deesser", &[("Finds", finds), ("Range", 12.0), ("Sensitivity", if finds == 0.0 { 50.0 } else { 80.0 })], &x);
                let (sung, ess) = (db(&y.channels[0][9600..23_000], &x.channels[0][9600..23_000]), db(&y.channels[0][28_000..47_000], &x.channels[0][28_000..47_000]));
                assert!(sung > -0.7 && (-13.0..-5.0).contains(&ess), "finds {finds}, at {level}: sung {sung} dB, S {ess} dB");
            }
        }
        // what is taken out and what is left are the whole
        let x = word(1.0);
        let (a, b, all) = (render("karvus.deesser", &[], &x), render("karvus.deesser", &[("Listen", 1.0)], &x), render("karvus.deesser", &[("Range", 0.0)], &x));
        assert!((0..48_000).all(|i| (a.channels[0][i] + b.channels[0][i] - all.channels[0][i]).abs() < 1e-5));
    }

    #[test]
    fn loud_and_quiet_words_even_out() {
        let mut v = voice(SR as f32, 6 * SR as usize, |_| 200.0);
        for (i, x) in v.iter_mut().enumerate() {
            // two seconds loud, two quiet, one of almost nothing, one quiet
            *x *= [1.0, 1.0, 0.25, 0.25, 0.001, 0.25][i / SR as usize];
        }
        let x = both(v);
        let y = render("karvus.leveler", &[("Most up", 24.0), ("Most down", 24.0)], &x);
        let s = SR as usize;
        let at = |t: f32| rms(&y.channels[0][(t * s as f32) as usize..(t * s as f32) as usize + 9600]);
        assert!((20.0 * (at(1.7) / at(3.7)).log10()).abs() < 1.0, "{} {}", at(1.7), at(3.7));
        // the pause isn't pulled up, and the word after it is right at once
        assert!(at(4.7) < 0.01 && (20.0 * (at(5.1) / at(3.7)).log10()).abs() < 2.0, "{:?}", [1.7, 2.3, 2.7, 3.2, 3.7, 4.0, 4.3, 4.7, 5.0, 5.1, 5.3, 5.7].map(at));
    }

    #[test]
    fn noise_goes_and_the_voice_stays() {
        let mut n = Noise(21);
        let clean = voice(SR as f32, 4 * SR as usize, |_| 200.0);
        let s = SR as usize;
        // a word from 1 to 2 s and one from 3 s, over hiss
        let on = |i: usize| i / s % 2 == 1;
        let x = both(clean.iter().enumerate().map(|(i, v)| if on(i) { *v } else { 0.0 } + n.next() * 0.012).collect());
        let late = 2047;
        for noise in [0.0, 1.0] {
            let y = render("karvus.denoiser", &[("Noise", noise), ("Amount", 20.0)], &x);
            let hiss = db(&y.channels[0][2 * s + 12_000..3 * s - 2000], &x.channels[0][2 * s + 10_000..3 * s - 4000]);
            let word = db(&y.channels[0][3 * s + 9600 + late..], &x.channels[0][3 * s + 9600..4 * s - late]);
            assert!(hiss < -14.0 && word > -1.0, "{noise}: hiss {hiss} dB, voice {word} dB");
        }
    }

    #[test]
    fn a_whisper_has_no_pitch() {
        let x = both(voice(SR as f32, SR as usize, |_| 200.0));
        let y = render("karvus.whisper", &[], &x);
        let pitched = |b: &AudioBuf| {
            let mut t = Track::default();
            t.resize(SR as f32);
            b.channels[0].iter().enumerate().filter(|(i, v)| {
                t.push(**v);
                *i > 9600 && t.at(0.0) > 0.0
            }).count()
        };
        assert!(pitched(&x) > 38_000 && pitched(&y) < 3000, "{} {}", pitched(&x), pitched(&y));
        let level = db(&y.channels[0][9600..], &x.channels[0][9600..]);
        assert!(level.abs() < 4.0, "{level} dB");
        // the vowel is still there: 700 Hz stands over 4 kHz
        let band = |b: &AudioBuf, f: f32| {
            let mut q = Biquad::new(biquad_coeffs(2, f, 3.0, 0.0, SR as f32));
            rms(&b.channels[0].iter().map(|v| q.next(*v)).collect::<Vec<_>>())
        };
        let stands = |b: &AudioBuf| band(b, 700.0) / band(b, 4500.0);
        assert!(stands(&y) > 0.4 * stands(&x), "{} {}", stands(&y), stands(&x));
    }

    #[test]
    fn small_things_have_no_lows() {
        for kind in 0..THINGS.len() {
            let set = [("Kind", kind as f32), ("Noise", 0.0), ("Drive", 0.0)];
            let out = |f: f32| {
                let x = sine(f, 0.5, 0.1, SR);
                20.0 * (tone_level(&render("karvus.telephone", &set, &x).channels[0], f, SR) / 0.1).log10()
            };
            let t = &THINGS[kind];
            let mid = out((t.low * t.high).sqrt());
            assert!(out(t.low * 0.3) < mid - 14.0 && out((t.high * 3.0).min(20_000.0)) < mid - 14.0, "{kind}: {} {mid} {}", out(t.low * 0.3), out(t.high * 3.0));
            // about as loud whatever the drive
            let v = both(voice(SR as f32, 48_000, |_| 200.0));
            for drive in [0.0, 12.0, 36.0] {
                let y = render("karvus.telephone", &[("Kind", kind as f32), ("Drive", drive)], &v);
                let level = db(&y.channels[0][9600..], &v.channels[0][9600..]);
                assert!((-14.0..8.0).contains(&level), "{kind} at {drive} dB: {level} dB");
            }
        }
        // a bad line has holes, the same ones each time
        let x = sine(1000.0, 3.0, 0.3, SR);
        let set = [("Break-up", 80.0), ("Noise", 0.0)];
        let y = render("karvus.telephone", &set, &x);
        let holes = y.channels[0][4800..].chunks(480).filter(|c| rms(c) < 0.03).count();
        assert!(holes > 20 && holes < 250, "{holes}");
        assert_eq!(y.channels[0], render("karvus.telephone", &set, &x).channels[0]);
    }
}
