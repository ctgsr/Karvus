// SPDX-License-Identifier: AGPL-3.0-or-later
//! Twang: a plucked-string synth compatible with FL Studio's Plucked!. Ported from LYNX SHARE
//! (src/core/Plucked.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild.
//! Each note is a Karplus-Strong string: a delay line one period long, excited with a half
//! positive / half negative square plus white noise (the Color knob moves between them), read
//! and written back as g·(y + previous y), g from the Decay knob (normalised per pitch when
//! Normalize is on). Widen runs a second, independently excited line for the right channel.
//! Gate makes note-offs silence the voice; otherwise a note rings until it falls below 0.004.
//! Not ported: exciting the string with the channel's sample, Mod X / Y (they stay 0) and the
//! max polyphony setting. The pitch is fixed when the string is plucked, as in FL, so pitch
//! bend and slide notes don't move a ringing note.

use super::voice;
use crate::dsp::effects::{text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const MAX_VOICES: usize = 64;
const BLOCK: usize = 512;
/// 523.2511306 Hz: the pitch ratio's reference (C6 in MIDI terms).
const REF_HZ: f64 = 523.251130601197;

static P: [ParamDesc; 5] = [
    text("Decay", 0.0, 256.0, 128.0, |v| format!("{}%", (v / 256.0 * 100.0).round() as i32)),
    text("Color", 0.0, 128.0, 64.0, |v| format!("{}%", (v / 128.0 * 100.0).round() as i32)),
    toggle("Normalize", true),
    toggle("Gate", false),
    toggle("Widen", true),
];

pub static TWANG: Desc = Desc {
    id: "karvus.twang",
    name: "Twang",
    category: "Synth",
    instrument: true,
    help: "Plucked string (Karplus-Strong): Decay sets how long it rings, Color moves the excitation from a soft square to noise, Normalize keeps the decay time even across the keyboard, Gate stops notes on release, Widen plucks a second string for the right channel. Also plays the matching instrument of imported .flp projects.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Twang::new()),
};

/// FL's saved Plucked! state: five i32 (decay, colour, normalize, gate, widen).
pub fn plucked_params(d: &[u8]) -> Option<Vec<f32>> {
    if d.len() < 20 {
        return None;
    }
    let ranges = [(0, 256), (0, 128), (0, 1), (0, 1), (0, 1)];
    Some((0..5).map(|i| super::i32_at(d, 4 * i).unwrap_or(0).clamp(ranges[i].0, ranges[i].1) as f32).collect())
}

/// Delphi's Power(Single, Single): integral exponents by repeated multiplication.
fn delphi_power(base: f32, e: f32) -> f32 {
    if e == 0.0 {
        return 1.0;
    }
    if base == 0.0 && e > 0.0 {
        return 0.0;
    }
    if ((e as f64 + 0.5).trunc() as f32) == e {
        let n = e as i32;
        let mut r = 1.0f64;
        for _ in 0..n.unsigned_abs() {
            r *= base as f64;
        }
        return (if n < 0 { 1.0 / r } else { r }) as f32;
    }
    (e as f64 * (base as f64).ln()).exp() as f32
}

fn round_even(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// The pitch ratio (relative to 523.25 Hz) of a pitch in cents from C5.
fn pitch_ratio(cents: f32) -> f32 {
    let mut c = round_even(cents as f64);
    if c < -3600 {
        c = (c + 100) % 1200 - 2500;
    } else if c >= 3600 {
        c = c % 1200 + 2400;
    }
    let e = (c - 2400) as f32 * 0.000_833_333_35_f32 + 1.0;
    delphi_power(2.0, e)
}

#[derive(Clone, Copy)]
struct Params {
    decay: i32,
    colour: i32,
    normalize: bool,
    gate: bool,
    widen: bool,
}

/// The per-sample feedback gain: the decay knob (+ Mod X) on a log law, ×0.5 for the average.
fn feedback_gain(p: &Params, mod_x: f32, normalize: bool, inv_ratio: f32) -> f32 {
    let lv = (p.decay as i64 + round_even((mod_x * 256.0) as f64)).clamp(0, 256);
    let d = ((lv as f32 + 1.0) as f64).ln() / 257f64.ln();
    let mut g = ((d as f32 * 0.049_899_999_f32) as f64 + 0.95) as f32;
    if normalize {
        g = delphi_power(g, inv_ratio);
    }
    g * 0.5
}

#[derive(Clone, Copy, Default)]
struct Voice {
    active: bool,
    released: bool,
    wide: bool,
    normalize: bool,
    key: u8,
    n: usize,
    pos: usize,
    counter: i32,
    g: f32,
    inv_ratio: f32,
    mod_x: f32,
    prev_l: f32,
    prev_r: f32,
    peak: f32,
    fvol: f32,
    fpan: f32,
    gain_l: f32,
    gain_r: f32,
    order: u64,
}

struct Twang {
    voices: [Voice; MAX_VOICES],
    /// Each voice's lines: `cap` samples for the left, then `cap` for the right.
    lines: Vec<f32>,
    cap: usize,
    rate: f64,
    seed: u32,
    serial: u64,
    scratch: Vec<f32>,
    p: Params,
    decay_dirty: bool,
}

impl Twang {
    fn new() -> Self {
        let mut t = Self {
            voices: [Voice::default(); MAX_VOICES],
            lines: Vec::new(),
            cap: 0,
            rate: 44100.0,
            seed: 0,
            serial: 0,
            scratch: vec![0.0; 2 * BLOCK],
            p: Params { decay: 128, colour: 64, normalize: true, gate: false, widen: true },
            decay_dirty: false,
        };
        t.reset(44100.0);
        t
    }

    fn random(&mut self) -> f64 {
        self.seed = self.seed.wrapping_mul(0x0808_8405).wrapping_add(1);
        self.seed as f64 * 2.328_306_436_538_696_3e-10
    }

    fn trigger(&mut self, key: u8, pitch: f32, fvol: f32, fpan: f32) {
        let slot = match (0..MAX_VOICES).find(|&i| !self.voices[i].active) {
            Some(s) => s,
            // pool full: the oldest voice makes room
            None => (0..MAX_VOICES).min_by_key(|&i| self.voices[i].order).unwrap_or(0),
        };
        self.serial += 1;
        let mut v = Voice { active: true, key, order: self.serial, fvol, fpan, counter: -1, ..Default::default() };
        let ratio = pitch_ratio(pitch);
        v.n = (round_even(self.rate / (ratio as f64 * REF_HZ)).max(1) as usize).min(self.cap);
        v.normalize = self.p.normalize;
        if v.normalize {
            v.inv_ratio = 1.0 / ratio;
        }
        v.wide = self.p.widen;
        let lv = (self.p.colour as i64).clamp(0, 128);
        let c = lv as f32 * 0.0078125;
        let a = (1.0 - c) * 0.5;
        let half = v.n >> 1;
        let base = slot * 2 * self.cap;
        let n = v.n;
        for i in 0..n {
            self.lines[base + i] = if i < half { a } else { -a };
        }
        if v.wide {
            for i in 0..n {
                let r = self.random();
                self.lines[base + n + i] = (self.lines[base + i] as f64 + (r * 2.0 - 1.0) * c as f64) as f32;
            }
        }
        for i in 0..n {
            let r = self.random();
            self.lines[base + i] = (self.lines[base + i] as f64 + (r * 2.0 - 1.0) * c as f64) as f32;
        }
        v.g = feedback_gain(&self.p, 0.0, v.normalize, v.inv_ratio);
        self.voices[slot] = v;
    }

    /// One block (n <= BLOCK) of every voice, added into l / r.
    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len().min(BLOCK);
        let cap = self.cap;
        for (slot, v) in self.voices.iter_mut().enumerate() {
            if !v.active {
                continue;
            }
            if self.decay_dirty {
                v.g = feedback_gain(&self.p, v.mod_x, v.normalize, v.inv_ratio);
            }
            let (tl, tr) = if v.released { (0.0, 0.0) } else { voice::pan_law(v.fpan, v.fvol) };
            if v.counter < 0 {
                v.gain_l = tl;
                v.gain_r = tr;
                v.counter = 0;
            }
            let g = v.g;
            let line = &mut self.lines[slot * 2 * cap..(slot + 1) * 2 * cap];
            let (ll, rl) = line.split_at_mut(v.n);
            let (mut pl, mut pr) = (v.prev_l, v.prev_r);
            let mut p = v.pos;
            let (mut peak_l, mut peak_r) = (0.0f32, 0.0f32);
            for i in 0..n {
                let y = ll[p];
                ll[p] = g * (y + pl);
                pl = y;
                self.scratch[2 * i] = y;
                peak_l = peak_l.max(y.abs());
                if v.wide {
                    let yr = rl[p];
                    rl[p] = g * (yr + pr);
                    pr = yr;
                    self.scratch[2 * i + 1] = yr;
                    peak_r = peak_r.max(yr.abs());
                } else {
                    self.scratch[2 * i + 1] = y;
                }
                p += 1;
                if p >= v.n {
                    p = 0;
                }
            }
            v.prev_l = pl;
            v.prev_r = pr;
            v.pos = p;
            // the host adds the voice with its gains, ramping from the previous block's
            let (sl, sr) = (v.gain_l, v.gain_r);
            let moving = sl != tl || sr != tr;
            for i in 0..n {
                let (gl, gr) = if moving {
                    let t = (i + 1) as f32 / n as f32;
                    (sl + (tl - sl) * t, sr + (tr - sr) * t)
                } else {
                    (tl, tr)
                };
                l[i] += self.scratch[2 * i] * gl;
                r[i] += self.scratch[2 * i + 1] * gr;
            }
            v.gain_l = tl;
            v.gain_r = tr;
            if !v.released {
                // every stretch of more than 256 samples, a peak below 0.004 ends the voice
                v.peak = v.peak.max(peak_l.max(peak_r));
                v.counter += n as i32;
                if v.counter > 256 {
                    v.counter = 0;
                    if v.peak >= 0.004 {
                        v.peak = 0.0;
                    } else {
                        v.active = false;
                    }
                }
            } else if tl == 0.0 && tr == 0.0 {
                v.active = false;
            }
        }
        self.decay_dirty = false;
    }

    fn event(&mut self, e: &MidiEvent) {
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => {
                let k = e.d1.min(127);
                let vol = voice::velocity_level(e.d2 as f64 / 127.0);
                self.trigger(k, 100.0 * (k as f32 - 60.0), vol, 0.0);
            }
            0x80 | 0x90 => {
                if self.p.gate {
                    for v in self.voices.iter_mut().filter(|v| v.active && v.key == e.d1) {
                        v.released = true;
                    }
                }
            }
            0xb0 if e.d1 == 120 => {
                for v in self.voices.iter_mut() {
                    v.released = true;
                }
            }
            0xb0 if e.d1 == 123 => {
                if self.p.gate {
                    for v in self.voices.iter_mut() {
                        v.released = true;
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dsp for Twang {
    fn reset(&mut self, sr: f32) {
        self.rate = if sr > 0.0 { sr as f64 } else { 44100.0 };
        // the longest line: 2^-4 of 523.25 Hz (32.7 Hz)
        self.cap = (self.rate / (REF_HZ / 16.0)).ceil() as usize + 8;
        self.lines = vec![0.0; MAX_VOICES * self.cap * 2];
        self.voices = [Voice::default(); MAX_VOICES];
        self.seed = 0;
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let ip = |i: usize| cx.p[i].round() as i32;
        let p = Params { decay: ip(0), colour: ip(1), normalize: ip(2) > 0, gate: ip(3) > 0, widen: ip(4) > 0 };
        if p.decay != self.p.decay {
            self.decay_dirty = true;
        }
        self.p = p;
        let [l, r] = output;
        l.fill(0.0);
        r.fill(0.0);
        let n = l.len();
        let mut ev = 0;
        let mut pos = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            let len = (until - pos).min(BLOCK);
            self.render(&mut l[pos..pos + len], &mut r[pos..pos + len]);
            pos += len;
        }
        while ev < events.len() {
            self.event(&events[ev]);
            ev += 1;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::plugins::{MidiEvent, Plugin};

    pub(crate) fn note(offset: u32, on: bool, key: u8) -> MidiEvent {
        MidiEvent { offset, status: if on { 0x90 } else { 0x80 }, d1: key, d2: if on { 100 } else { 0 }, tuning: 0 }
    }

    pub(crate) fn play(p: &mut Box<dyn Plugin>, blocks: usize, events: &[(usize, MidiEvent)]) -> Vec<f32> {
        let mut out = Vec::new();
        let zero = vec![0.0f32; 512];
        for b in 0..blocks {
            let ev: Vec<MidiEvent> = events.iter().filter(|e| e.0 == b).map(|e| e.1).collect();
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            out.extend(l);
        }
        out
    }

    /// Fundamental by autocorrelation over 50..1000 Hz.
    pub(crate) fn pitch(s: &[f32], sr: f64) -> f64 {
        let (lo, hi) = ((sr / 1000.0) as usize, (sr / 50.0) as usize);
        let ac = |lag: usize| s[..s.len() - hi].iter().zip(&s[lag..]).map(|(a, b)| (a * b) as f64).sum::<f64>();
        let best = (lo..hi).max_by(|&a, &b| ac(a).partial_cmp(&ac(b)).unwrap()).unwrap();
        sr / best as f64
    }

    fn twang(set: &[(usize, f32)]) -> Box<dyn Plugin> {
        let mut p = crate::plugins::builtin::create("karvus.twang", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        for &(i, v) in set {
            let d = &super::P[i];
            p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
        }
        p
    }

    /// Key 69 rings at 440 Hz, stays finite and dies away by itself; with Gate a note-off
    /// silences it at once.
    #[test]
    fn twang_plays() {
        let mut p = twang(&[]);
        let y = play(&mut p, 600, &[(0, note(0, true, 69)), (10, note(0, false, 69))]);
        assert!(y.iter().all(|x| x.is_finite()));
        let hz = pitch(&y[2048..2048 + 9600], 48000.0);
        assert!((hz - 440.0).abs() < 4.0, "{hz} Hz");
        assert!(y[..4800].iter().fold(0.0f32, |m, x| m.max(x.abs())) > 0.05);
        assert!(y[y.len() - 4800..].iter().all(|x| x.abs() < 1e-6), "rings forever");

        let mut p = twang(&[(3, 1.0)]);
        let y = play(&mut p, 20, &[(0, note(0, true, 57)), (5, note(0, false, 57))]);
        assert!(y[5 * 512..6 * 512].iter().any(|x| x.abs() > 1e-3));
        assert!(y[6 * 512..].iter().all(|x| *x == 0.0), "gate");
    }

    /// FL's state maps onto the knobs; the defaults are FL's.
    #[test]
    fn twang_state() {
        let st: Vec<u8> = [200i32, 30, 0, 1, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let (id, p, _) = super::super::generator("Plucked!", &st, &[], None, 96).unwrap();
        assert_eq!((id, p), ("karvus.twang", vec![200.0, 30.0, 0.0, 1.0, 0.0]));
        assert!(super::plucked_params(&st[..16]).is_none());
        let d: Vec<f32> = super::P.iter().map(|d| d.default).collect();
        assert_eq!(d, vec![128.0, 64.0, 1.0, 0.0, 1.0]);
    }
}
