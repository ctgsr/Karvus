//! Partials held, moved about and made to ring: Spectral Freeze, Spectral Mangler, Spectral
//! Resonator and Body.

use super::each::{effect, Fx};
use super::tones::CHORDS;
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, toggle, ParamDesc};
use crate::dsp::fft::C32;
use crate::dsp::rt::ring::Ring;
use crate::dsp::rt::stft::Stft;
use crate::dsp::rt::{saturate, Biquad, EnvFollower, Noise, Smoother};
use crate::plugins::MidiEvent;
use std::f32::consts::TAU;

#[inline]
fn power(v: C32) -> f32 {
    v.re * v.re + v.im * v.im
}

// ---------------------------------------------------------------- spectral freeze

const FREEZE_P: &[ParamDesc] = &[
    choice("Freeze on", &["The switch", "Every hit"], 0.0),
    toggle("Freeze", false),
    lin("Blur", 0.0, 100.0, 30.0, "%"),
    lin("Spread", 0.0, 100.0, 40.0, "%"),
    log("Fade", 1.0, 4000.0, 60.0, "ms"),
    lin("Threshold", -60.0, 0.0, -30.0, "dB"),
    lin("Dim", 0.0, 100.0, 0.0, "%"),
    lin("Sound under it", 0.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(FREEZE: Freeze, FREEZE_P, "karvus.spectralfreeze", "Spectral Freeze", "Spectral", 1, "Holds one moment of the sound for as long as you like: by the switch (automate it), or again and again after every hit, which turns a melody into pads of its own notes. Blur makes the held sound less still. Dim lets it lose its highs.");

#[derive(Default)]
struct Freeze {
    st: Stft,
    mag: [Vec<f32>; 2],
    /// How far each partial turns from frame to frame.
    step: Vec<f32>,
    last: Vec<f32>,
    phase: [Vec<f32>; 2],
    noise: Noise,
    held: bool,
    wait: i32,
    fast: EnvFollower,
    slow: EnvFollower,
    armed: bool,
    hit: bool,
    blend: f32,
    age: f32,
    set: [f32; 7],
}

impl Fx for Freeze {
    fn reset(&mut self, sr: f32) {
        self.st.resize(Stft::size_for(sr, 60.0));
        let bins = self.st.bins();
        self.mag = [vec![0.0; bins], vec![0.0; bins]];
        self.phase = [vec![0.0; bins], vec![0.0; bins]];
        (self.step, self.last) = (vec![0.0; bins], vec![0.0; bins]);
        self.noise = Noise(0xF4EE_0001);
        self.fast.set(sr, 0.3, 40.0);
        self.slow.set(sr, 30.0, 80.0);
        self.armed = true;
        self.wait = -1;
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let hop = self.st.size() as f32 / 4.0;
        self.set = [p[0], p[1], p[2] / 100.0, p[3] / 100.0, hop / (p[4] * 0.001 * cx.sr), crate::dsp::rt::db_to_gain(p[5]), p[6] / 100.0];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, cx: &Cx) -> [f32; 2] {
        let [by, on, blur, spread, fade, threshold, dim] = self.set;
        let under = cx.p[7] / 100.0;
        let loud = x[0].abs().max(x[1].abs());
        let (fast, slow) = (self.fast.next(loud), self.slow.next(loud));
        if self.armed && fast > threshold && fast > slow * 1.5 {
            (self.armed, self.hit) = (false, true);
        } else if fast < slow * 1.15 {
            self.armed = true;
        }
        let n = self.st.size();
        let hop = n as f32 / 4.0;
        let Self { st, mag, step, last, phase, noise, held, wait, hit, blend, age, .. } = self;
        st.next(x, hop, false, |spec| {
            let bins = step.len();
            // when to take a new picture: as it is switched on, or once a hit fills a whole frame
            let mut take = false;
            if by < 0.5 {
                take = on > 0.5 && !*held;
                *held = on > 0.5;
            } else {
                if std::mem::take(hit) {
                    // (this frame and the one before it: only then its partials' turning is known)
                    *wait = 6;
                }
                if *wait > 0 {
                    *wait -= 1;
                    if *wait == 0 {
                        take = true;
                        *held = true;
                    }
                }
            }
            for k in 0..bins {
                let mid = C32::new(spec[0][k].re + spec[1][k].re, spec[0][k].im + spec[1][k].im);
                let ph = mid.im.atan2(mid.re);
                let turn = ph - last[k];
                last[k] = ph;
                if take {
                    step[k] = turn;
                    for c in 0..2 {
                        mag[c][k] = power(spec[c][k]).sqrt();
                        phase[c][k] = spec[c][k].im.atan2(spec[c][k].re);
                    }
                }
            }
            if take {
                *age = 0.0;
            }
            let to = if *held { 1.0 } else { 0.0 };
            *blend = if to > *blend { (*blend + fade).min(1.0) } else { (*blend - fade).max(0.0) };
            if *blend > 0.0 {
                *age += 1.0;
                for k in 0..bins {
                    let shared = noise.next();
                    let own = [noise.next(), noise.next()];
                    let soft = (-dim * *age * hop / n as f32 * k as f32 / bins as f32 * 0.6).exp();
                    for c in 0..2 {
                        let wild = shared + (own[c] - shared) * spread;
                        phase[c][k] = (phase[c][k] + step[k] + wild * blur * 1.6) % TAU;
                        let (s, co) = phase[c][k].sin_cos();
                        let m = mag[c][k] * soft * *blend;
                        let live = 1.0 - *blend * (1.0 - under);
                        spec[c][k] = C32::new(spec[c][k].re * live + co * m, spec[c][k].im * live + s * m);
                    }
                }
            }
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.st.latency()
    }
    fn most_latency(&self) -> usize {
        self.st.latency()
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.blend);
    }
}

// ---------------------------------------------------------------- spectral mangler

const MANGLE_P: &[ParamDesc] = &[
    lin("Shift", -2000.0, 2000.0, 0.0, "Hz"),
    lin("Stretch", -100.0, 100.0, 0.0, "%"),
    lin("Snap to", 0.0, 1000.0, 0.0, "Hz"),
    lin("Mirror", 0.0, 100.0, 0.0, "%"),
    int("Swap", 0.0, 16.0, 0.0),
    lin("Drop", 0.0, 100.0, 0.0, "%"),
    lin("Weakest gone", 0.0, 100.0, 0.0, "%"),
    log("Hold", 1.0, 1000.0, 1.0, "ms"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(MANGLE: Mangle, MANGLE_P, "karvus.spectralmangler", "Spectral Mangler", "Spectral", 0, "Takes the sound apart into partials and puts them back in the wrong places. Shift and Stretch pull them out of tune with each other, Snap to lines them up like a comb, Mirror turns low into high, Swap exchanges bands, Drop loses some at random and Weakest gone leaves only the loudest.");

#[derive(Default)]
struct Mangle {
    st: Stft,
    from: [Vec<C32>; 2],
    sort: Vec<f32>,
    noise: Noise,
    /// How far each partial has been turned to be where it is now, and in the mirror (rounds).
    turned: [Vec<f32>; 2],
    until: f32,
    set: [f32; 8],
    sr: f32,
}

/// `v` turned by a quarter `q` times: what a partial needs when it moves by that many places
/// from frame to frame (they are a quarter apart).
#[inline]
fn quarter(v: C32, q: i64) -> C32 {
    match q.rem_euclid(4) {
        0 => v,
        1 => C32::new(-v.im, v.re),
        2 => C32::new(-v.re, -v.im),
        _ => C32::new(v.im, -v.re),
    }
}

impl Fx for Mangle {
    const REST: f32 = 1.5;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.st.resize(Stft::size_for(sr, 40.0));
        let bins = self.st.bins();
        self.from = [vec![C32::default(); bins], vec![C32::default(); bins]];
        self.sort = vec![0.0; bins];
        self.noise = Noise(0x3A46_0001);
        self.turned = [vec![0.0; bins], vec![0.0; bins]];
    }
    fn prep(&mut self, cx: &Cx) {
        self.set.copy_from_slice(&cx.p[..8]);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [shift, stretch, snap, mirror, swap, drop, weak, hold] = self.set;
        let n = self.st.size();
        let (hop, bin) = (n as f32 / 4.0, self.sr / n as f32);
        let hold = hold * 0.001 * self.sr / hop;
        let Self { st, from, sort, noise, turned, until, .. } = self;
        let per_frame = hop / self.sr;
        st.next(x, hop, false, |spec| {
            let bins = from[0].len();
            // (held: the same partials again, turned on by a frame)
            *until -= 1.0;
            let fresh = *until <= 0.0;
            if fresh {
                *until = if hold <= 1.0 { 0.0 } else { until.max(-1.0) + hold };
                for c in 0..2 {
                    from[c].copy_from_slice(&spec[c]);
                }
                if weak > 0.0 {
                    for k in 0..bins {
                        sort[k] = power(from[0][k]).max(power(from[1][k]));
                    }
                    let at = ((weak / 100.0).sqrt().min(0.9985) * bins as f32) as usize;
                    let (_, line, _) = sort.select_nth_unstable_by(at.min(bins - 1), f32::total_cmp);
                    let line = *line;
                    for k in 0..bins {
                        if power(from[0][k]).max(power(from[1][k])) < line {
                            from[0][k] = C32::default();
                            from[1][k] = C32::default();
                        }
                    }
                }
                if drop > 0.0 {
                    for k in 0..bins {
                        if 0.5 + 0.5 * noise.next() < drop / 100.0 {
                            from[0][k] = C32::default();
                            from[1][k] = C32::default();
                        }
                    }
                }
            } else {
                for f in from.iter_mut() {
                    f.iter_mut().enumerate().for_each(|(k, v)| *v = quarter(*v, k as i64));
                }
            }
            spec.iter_mut().for_each(|s| s.fill(C32::default()));
            let bend = 2f32.powf(stretch / 100.0);
            let top = bins as f32 - 1.0;
            let part = mirror / 100.0;
            for k in 1..bins {
                let mut hz = k as f32 * bin;
                if swap >= 1.0 {
                    // bands an even step apart in pitch, neighbours changing places
                    let oct = (hz / 40.0).max(1.0).log2() / 9.0 * swap * 2.0;
                    let b = oct.floor() as i64;
                    let to = if b % 2 == 0 { b + 1 } else { b - 1 };
                    hz *= 2f32.powf((to - b) as f32 * 9.0 / (swap * 2.0));
                }
                if stretch != 0.0 {
                    hz = 200.0 * (hz / 200.0).powf(bend);
                }
                hz += shift;
                if snap > 1.0 {
                    hz = (hz / snap).round().max(1.0) * snap;
                }
                let mut put = |hz: f32, g: f32, turned: &mut f32| {
                    // (turned on from frame to frame by as much as it has moved)
                    *turned = (*turned + (hz - k as f32 * bin) * per_frame).rem_euclid(1.0);
                    let j = (hz / bin).round();
                    if g > 0.0 && j >= 1.0 && j <= top {
                        let (s, co) = (*turned * TAU).sin_cos();
                        for c in 0..2 {
                            let v = from[c][k];
                            let o = &mut spec[c][j as usize];
                            *o = C32::new(o.re + (v.re * co - v.im * s) * g, o.im + (v.re * s + v.im * co) * g);
                        }
                    }
                };
                let [plain, mirrored] = &mut *turned;
                put(hz, 1.0 - part, &mut plain[k]);
                // (upside down in pitch: 80 Hz and 8 kHz change places)
                put(640_000.0 / hz.max(40.0), if hz > 40.0 { part } else { 0.0 }, &mut mirrored[k]);
            }
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.st.latency()
    }
    fn most_latency(&self) -> usize {
        self.st.latency()
    }
}

// ---------------------------------------------------------------- spectral resonator

pub const RESO_ID: &str = "karvus.spectralresonator";
const NOTES: usize = 8;
const PARTS: usize = 16;
const RESO_P: &[ParamDesc] = &[
    int("Note", 24.0, 96.0, 48.0),
    choice("Chord", super::tones::CHORD_NAMES, 8.0),
    int("Partials", 1.0, PARTS as f32, 8.0),
    log("Decay", 0.05, 20.0, 2.0, "s"),
    lin("Highs decay", 0.0, 100.0, 50.0, "%"),
    lin("Stretch", -50.0, 100.0, 0.0, "%"),
    lin("Odd only", 0.0, 100.0, 0.0, "%"),
    lin("Brightness", 0.0, 100.0, 50.0, "%"),
    lin("Shimmer", 0.0, 100.0, 20.0, "%"),
    lin("Width", 0.0, 100.0, 70.0, "%"),
    lin("Mix", 0.0, 100.0, 60.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(RESO: Reso, RESO_P, "karvus.spectralresonator", "Spectral Resonator", "Spectral", 0, "Every note of a chord as a stack of single partials that the sound sets ringing: drums play harmony, speech sings in bells. Stretch pulls the partials apart until it sounds like metal, Odd only makes it hollow. The chord is one you choose or the notes of a track.");

#[derive(Default)]
struct Reso {
    bank: [[Ring; PARTS]; NOTES],
    pans: [[f32; PARTS]; NOTES],
    note: [f32; NOTES],
    keys: [Option<u8>; NOTES],
    fed: [Smoother; NOTES],
    turn: usize,
    made: [f32; 8],
    by_hand: bool,
    many: usize,
    width: f32,
    dirty: [bool; NOTES],
    low: [Biquad; 2],
    sr: f32,
}

impl Reso {
    fn tune(&mut self, k: usize) {
        let [parts, decay, highs, stretch, odd, bright, shimmer, _] = self.made;
        let hz = 440.0 * 2f32.powf((self.note[k] - 69.0) / 12.0);
        let mut n = Noise(0x5E50_0001 + k as u32 * 77);
        for (j, r) in self.bank[k].iter_mut().enumerate() {
            let m = (j + 1) as f32;
            let off = 2f32.powf(n.next() * shimmer / 100.0 * 0.12 / 12.0 * 4.0);
            let f = hz * m.powf(1.0 + stretch / 100.0 * 0.6) * off;
            let g = if j as f32 >= parts || (j % 2 == 1 && odd >= 100.0) { 0.0 } else { m.powf(-1.6 + 1.7 * bright / 100.0) * if j % 2 == 1 { 1.0 - odd / 100.0 } else { 1.0 } };
            r.set(f, decay / m.powf(1.6 * highs / 100.0), g, self.sr);
            // to and fro from partial to partial
            self.pans[k][j] = if j % 2 == k % 2 { 1.0 } else { -1.0 } * (0.35 + 0.65 * (j as f32 / PARTS as f32));
        }
    }
}

impl Fx for Reso {
    const REST: f32 = 25.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.made = [f32::NAN; 8];
        self.fed.iter_mut().for_each(|f| f.reset(sr, 4.0));
        self.low.iter_mut().for_each(|b| b.c = biquad_coeffs(1, 30.0, 0.7, 0.0, sr));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let made = [p[2], p[3], p[4], p[5], p[6], p[7], p[8], 0.0];
        let all = made != self.made;
        self.made = made;
        self.width = p[9] / 100.0;
        let chord = CHORDS.get(p[1] as usize);
        let hand = chord.is_none();
        if hand != self.by_hand {
            self.by_hand = hand;
            self.keys = [None; NOTES];
        }
        if let Some((_, steps)) = chord {
            self.many = steps.len().min(NOTES);
            for (k, s) in steps.iter().take(NOTES).enumerate() {
                let n = p[0] + *s as f32;
                self.dirty[k] |= n != self.note[k];
                self.note[k] = n;
            }
        }
        for k in 0..NOTES {
            if all || self.dirty[k] {
                self.dirty[k] = false;
                self.tune(k);
            }
        }
    }
    fn note(&mut self, e: &MidiEvent) {
        if !self.by_hand {
            return;
        }
        if e.is_note_on() {
            // the voice of this key, a free one, or the oldest
            let k = self.keys.iter().position(|k| *k == Some(e.d1)).or_else(|| (0..NOTES).map(|k| (k + self.turn) % NOTES).find(|k| self.keys[*k].is_none())).unwrap_or(self.turn);
            self.turn = (k + 1) % NOTES;
            self.keys[k] = Some(e.d1);
            if self.note[k] != e.d1 as f32 {
                self.note[k] = e.d1 as f32;
                self.tune(k);
            }
        } else if e.status & 0xF0 == 0x80 || e.status & 0xF0 == 0x90 {
            self.keys.iter_mut().filter(|k| **k == Some(e.d1)).for_each(|k| *k = None);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let v = 0.5 * (self.low[0].next(x[0]) + self.low[1].next(x[1]));
        let parts = self.made[0] as usize;
        let mut y = [0.0f32; 2];
        for k in 0..NOTES {
            // (a note let go rings on, but nothing sets it going any more)
            let on = if self.by_hand { self.keys[k].is_some() } else { k < self.many };
            let fed = v * self.fed[k].next(if on { 1.0 } else { 0.0 });
            for (r, pan) in self.bank[k][..parts].iter_mut().zip(&self.pans[k]) {
                let w = r.next(fed);
                let p = pan * self.width;
                y[0] += w * (1.0 - p);
                y[1] += w * (1.0 + p);
            }
        }
        y.map(|v| saturate(v * 0.5))
    }
}

// ---------------------------------------------------------------- body

/// The partials of simple bodies, as multiples of the lowest.
const PLATE: [f32; PARTS] = [1.0, 1.58, 2.24, 2.92, 2.92, 3.46, 4.0, 4.64, 5.05, 5.66, 6.32, 6.71, 7.28, 8.0, 8.54, 9.22];
const BAR: [f32; PARTS] = [1.0, 2.756, 5.404, 8.933, 13.34, 18.64, 24.82, 31.87, 39.81, 48.63, 58.33, 68.92, 80.38, 92.72, 105.9, 120.0];
const SKIN: [f32; PARTS] = [1.0, 1.594, 2.136, 2.296, 2.653, 2.918, 3.156, 3.501, 3.6, 3.652, 4.06, 4.154, 4.601, 4.832, 4.903, 5.131];
const TUBE: [f32; PARTS] = [1.0, 3.0, 5.0, 7.0, 9.0, 11.0, 13.0, 15.0, 17.0, 19.0, 21.0, 23.0, 25.0, 27.0, 29.0, 31.0];
const BOTTLE: [f32; PARTS] = [1.0, 7.1, 9.8, 13.4, 14.9, 17.2, 21.5, 24.1, 27.7, 31.3, 34.6, 38.2, 42.1, 46.4, 50.3, 55.7];
const BELL: [f32; PARTS] = [0.5, 1.0, 1.183, 1.506, 2.0, 2.514, 2.662, 3.011, 4.166, 5.433, 6.796, 8.215, 9.71, 11.2, 12.8, 14.4];
const BODIES: [(&str, [f32; PARTS], f32); 6] = [("Plate", PLATE, 0.0), ("Bar", BAR, 0.4), ("Skin", SKIN, 0.5), ("Tube", TUBE, 0.7), ("Bottle", BOTTLE, 1.3), ("Bell", BELL, 0.2)];
const BODY_NAMES: &[&str] = &["Plate", "Bar", "Skin", "Tube", "Bottle", "Bell"];

const BODY_P: &[ParamDesc] = &[
    choice("Body", BODY_NAMES, 0.0),
    log("Tune", 30.0, 3000.0, 180.0, "Hz"),
    log("Decay", 0.02, 10.0, 0.8, "s"),
    lin("Material", 0.0, 100.0, 50.0, "%"),
    lin("Struck at", 0.0, 100.0, 30.0, "%"),
    log("Softness", 200.0, 20_000.0, 8000.0, "Hz"),
    lin("Spread", 0.0, 100.0, 50.0, "%"),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(BODY: Body, BODY_P, "karvus.body", "Body", "Glitch", 0, "The sound strikes a thing, and you hear the thing: a metal plate, a bar, a drum skin, a tube, a bottle, a bell. Material goes from wood, whose highs die at once, to glass, that rings all over. Struck at is where: in the middle or at the edge.");

#[derive(Default)]
struct Body {
    bank: [[Ring; PARTS]; 2],
    soft: [Biquad; 2],
    made: [f32; 7],
}

impl Fx for Body {
    const REST: f32 = 12.0;
    fn reset(&mut self, _sr: f32) {
        self.made = [f32::NAN; 7];
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        if self.made == p[..7] {
            return;
        }
        self.made.copy_from_slice(&p[..7]);
        let (_, ratios, fall) = &BODIES[(p[0] as usize).min(BODIES.len() - 1)];
        let at = 0.04 + 0.46 * p[4] / 100.0;
        for c in 0..2 {
            self.soft[c].c = biquad_coeffs(0, p[5].min(cx.sr * 0.45), 0.6, 0.0, cx.sr);
            for (k, r) in self.bank[c].iter_mut().enumerate() {
                let m = ratios[k] / ratios[0];
                // (each side a hair apart, as from two places near it)
                let hz = p[1] * m * (1.0 + (k as f32 * 2.399).sin() * 0.012 * p[6] / 100.0 * if c == 0 { 1.0 } else { -1.0 });
                let shape = 0.25 + 0.75 * ((k + 1) as f32 * at * std::f32::consts::PI).sin().abs();
                r.set(hz, p[2] / m.powf(1.7 * (1.0 - p[3] / 100.0)), shape * m.powf(-fall), cx.sr);
            }
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        [0, 1].map(|c| {
            let v = self.soft[c].next(x[c]);
            let y: f32 = self.bank[c].iter_mut().map(|r| r.next(v)).sum();
            saturate(y * 0.8) * 1.6
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_with, rms, sine, tone_level};
    use crate::audio::AudioBuf;
    use crate::plugins::MidiEvent;

    const SR: u32 = 48_000;

    fn noise(amp: f32, n: usize, until: usize) -> AudioBuf {
        let mut r = crate::dsp::rt::Noise(21);
        let mut x = AudioBuf::new(2, n, SR);
        for i in 0..until {
            let v = r.next() * amp;
            x.channels.iter_mut().for_each(|c| c[i] = v);
        }
        x
    }

    #[test]
    fn a_moment_is_held() {
        // a tone that stops: held on after a hit, gone without
        let mut x = sine(440.0, 3.0, 0.3, SR);
        x.channels.iter_mut().for_each(|c| {
            c[..9600].fill(0.0);
            c[60_000..].fill(0.0);
        });
        let y = render("karvus.spectralfreeze", &[("Freeze on", 1.0), ("Blur", 0.0), ("Spread", 0.0)], &x);
        let late = tone_level(&y.channels[0][96_000..], 440.0, SR);
        assert!((0.15..0.45).contains(&late), "{late}");
        let y = render("karvus.spectralfreeze", &[], &x);
        assert!(rms(&y.channels[0][96_000..]) < 1e-3);
    }

    #[test]
    fn partials_go_elsewhere() {
        let x = sine(1000.0, 1.0, 0.3, SR);
        let at = |set: &[(&str, f32)], hz: f32| tone_level(&render("karvus.spectralmangler", set, &x).channels[0][9600..], hz, SR);
        assert!((at(&[], 1000.0) - 0.3).abs() < 0.01);
        assert!(at(&[("Shift", 503.9)], 1503.9) > 0.2, "{}", at(&[("Shift", 503.9)], 1503.9));
        assert!(at(&[("Shift", 503.9)], 1000.0) < 0.01);
        assert!(at(&[("Drop", 100.0)], 1000.0) < 1e-3);
        let quiet = {
            let mut x = noise(0.02, 48_000, 48_000);
            let s = sine(1000.0, 1.0, 0.3, SR);
            x.channels.iter_mut().zip(&s.channels).for_each(|(a, b)| a.iter_mut().zip(b).for_each(|(a, b)| *a += b));
            render("karvus.spectralmangler", &[("Weakest gone", 95.0)], &x)
        };
        let left = &quiet.channels[0][9600..];
        assert!((tone_level(left, 1000.0, SR) - 0.3).abs() < 0.03);
        assert!((rms(left) - 0.2121).abs() < 0.01, "the noise is gone: {}", rms(left));
    }

    #[test]
    fn chords_ring() {
        let x = noise(0.2, 96_000, 12_000);
        let y = render("karvus.spectralresonator", &[("Chord", 3.0), ("Note", 60.0), ("Shimmer", 0.0), ("Mix", 100.0)], &x);
        let part = |hz: f32| tone_level(&y.channels[0][24_000..60_000], hz, SR);
        for m in [60, 64, 67] {
            let hz = 440.0 * 2f32.powf((m as f32 - 69.0) / 12.0);
            assert!(part(hz) > part(hz * 1.03) * 8.0, "{m}: {} {}", part(hz), part(hz * 1.03));
        }
        // by the notes of a track
        let hand = super::super::tones::CHORD_NAMES.len() as f32 - 1.0;
        let set = [("Chord", hand), ("Mix", 100.0), ("Shimmer", 0.0)];
        assert!(rms(&render("karvus.spectralresonator", &set, &x).channels[0]) < 1e-4);
        let y = render_with("karvus.spectralresonator", &set, &x, &[MidiEvent::note_on(100, 69, 100)]);
        let c = &y.channels[0][9600..24_000];
        assert!(rms(c) > 0.0015 && tone_level(c, 440.0, SR) > tone_level(c, 460.0, SR) * 8.0, "{} {}", rms(c), tone_level(c, 440.0, SR));
    }

    #[test]
    fn bodies_sound_when_struck() {
        let mut click = AudioBuf::new(2, 96_000, SR);
        click.channels.iter_mut().for_each(|c| c[..24].fill(0.8));
        for (k, name) in super::BODY_NAMES.iter().enumerate() {
            assert_eq!(*name, super::BODIES[k].0);
            let y = render("karvus.body", &[("Body", k as f32), ("Tune", 200.0), ("Mix", 100.0), ("Spread", 0.0), ("Decay", 1.0)], &click);
            let c = &y.channels[0];
            assert!(tone_level(&c[2400..24_000], 200.0, SR) > tone_level(&c[2400..24_000], 260.0, SR) * 3.0, "{name}");
            assert!(rms(&c[..4800]) > 5.0 * rms(&c[72_000..]) && rms(&c[..4800]) > 0.005, "{name}: {}", rms(&c[..4800]));
        }
    }
}
