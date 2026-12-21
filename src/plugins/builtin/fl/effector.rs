// SPDX-License-Identifier: AGPL-3.0-or-later
//! Gadget: a twelve-algorithm multi-effect (distortion, lo-fi, flanger, phaser, filter, delay,
//! reverb, stereo, trancer, stutter, vowel, ring modulator) with an X / Y pad and a tempo-locked
//! LFO, compatible with FL Studio's Effector. Ported from LYNX SHARE (src/core/Effector.cpp,
//! AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild written from the plugin's
//! behaviour. The controls are FL's twelve raw values (0..1, the type, mod rate and LFO shape as
//! their choices), in FL's order. Not ported: LYNX's extra "Kilohearts law" modes.

use crate::dsp::effects::{choice, ftext, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const PI: f64 = std::f64::consts::PI;
const MAX_RATE: f64 = 192000.0;
const MAX_BLOCK: usize = 512;

const TYPES: &[&str] = &["Distort", "Lo-fi", "Flanger", "Phaser", "Filter", "Delay", "Reverb", "Stereo", "Trancer", "Stutter", "Vowel", "Ring"];
const RATES: [f64; 9] = [0.125, 0.25, 0.375, 0.5, 0.75, 1.0, 2.0, 4.0, 8.0];
const RATE_NAMES: &[&str] = &["1/8", "1/4", "3/8", "1/2", "3/4", "1/1", "2/1", "4/1", "8/1"];

fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

/// Modulation amount: sign·(2v − 1)².
fn mod_amount(v: f32) -> f32 {
    let m = 2.0 * v - 1.0;
    if m < 0.0 {
        -m * m
    } else {
        m * m
    }
}

fn pct(v: f32) -> String {
    format!("{:.0}%", v * 100.0)
}

const P: &[ParamDesc] = &[
    choice("Type", TYPES, 0.0),
    toggle("Bypass", false),
    ftext("Mix", 0.0, 1.0, 1.0, pct),
    ftext("X", 0.0, 1.0, 0.5, pct),
    ftext("Y", 0.0, 1.0, 0.5, pct),
    choice("Mod rate", RATE_NAMES, 4.0),
    ftext("Tempo reduce", 0.0, 1.0, 0.0, pct),
    ftext("Mod X", 0.0, 1.0, 0.5, |v| format!("{:+.0}%", mod_amount(v) * 100.0)),
    ftext("Mod Y", 0.0, 1.0, 0.5, |v| format!("{:+.0}%", mod_amount(v) * 100.0)),
    choice("LFO shape", &["Sine", "Saw", "Square"], 0.0),
    ftext("Input", 0.0, 1.0, 1.0, |v| format!("{:.1} dB", 40.0 * (v.max(1e-4) as f64).log10())),
    ftext("Output", 0.0, 1.0, 0.5, |v| format!("{:+.1} dB", (v - 0.5) * 48.0)),
];

pub static GADGET: Desc = Desc {
    id: "karvus.gadget",
    name: "Gadget",
    category: "Glitch",
    instrument: false,
    help: "Twelve-in-one effect: distortion, lo-fi, flanger, phaser, filter, delay, reverb, stereo, trancer, stutter, vowel and ring modulator, each played by an X / Y pair with a tempo-locked LFO. Also plays the matching effect of imported .flp projects.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Effector::new()),
};

/// FL's saved state: "SSLF", a size, "10XF", 64 reserved floats, then the twelve controls (0..1).
pub fn effector_params(d: &[u8]) -> Option<Vec<f32>> {
    if d.len() < 12 + 76 * 4 || &d[..4] != b"SSLF" {
        return None;
    }
    let raw = |i: usize| {
        let o = 12 + 64 * 4 + 4 * i;
        let v = f32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let mut p: Vec<f32> = (0..12).map(raw).collect();
    p[0] = ((11.0 * p[0] + 0.5) as i32).clamp(0, 11) as f32;
    p[1] = (p[1] != 0.0) as i32 as f32;
    p[5] = ((8.0 * p[5] + 0.5) as i32).clamp(0, 8) as f32;
    p[9] = ((2.0 * p[9] + 0.5) as i32).clamp(0, 2) as f32;
    Some(p)
}

/// The LFO period in beats.
fn rate_beats(rate_index: usize, tempo_reduce: f32) -> f64 {
    let reduce = 1.0 - clamp01(tempo_reduce) as f64;
    (RATES[rate_index.min(8)] * reduce * reduce).max(1e-3)
}

/// The Distort saturation cascade.
fn distort_curve(mut s: f64, k: f64) -> f64 {
    s /= 1.0 + k * s.abs();
    s /= 1.0 + k * s * s;
    s /= 1.0 + k * (s * s * s).abs();
    let s2 = s * s;
    s / (1.0 + k * s2 * s2)
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl Biquad {
    /// Cookbook band-pass with peak gain = Q (b0 = sin ω / 2).
    fn band_pass(&mut self, hz: f64, q: f64, fs: f64) {
        let w = 2.0 * PI * hz.clamp(10.0, 0.49 * fs) / fs;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        self.b0 = w.sin() / 2.0 / a0;
        self.b1 = 0.0;
        self.b2 = -self.b0;
        self.a1 = -2.0 * w.cos() / a0;
        self.a2 = (1.0 - alpha) / a0;
    }

    fn process(&mut self, x: f64, ch: usize) -> f64 {
        let y = self.b0 * x + self.z1[ch];
        self.z1[ch] = self.b1 * x - self.a1 * y + self.z2[ch];
        self.z2[ch] = self.b2 * x - self.a2 * y;
        y
    }
}

// ------------------------------------------------------------------------------ the reverb

#[derive(Clone, Copy, Default)]
struct Tap {
    line: usize,
    offset: usize,
    sign: f64,
    weight: f64,
    gain: f64,
}

/// The reverb unit: a bandwidth one-pole, a 317 Hz high pass, four diffusion all-passes, a
/// one-sample pre-delay and a figure-of-eight tank read by seven taps per side.
struct Reverb {
    fs: f64,
    line: [Vec<f64>; 12],
    length: [usize; 12],
    ptr: [usize; 12],
    taps: [[Tap; 7]; 2],
    c1: f64,
    c2: f64,
    c3: f64,
    c4: f64,
    hp_coef: f64,
    bandwidth: f64,
    g: f64,
    lf_mix: f64,
    lf_ap: f64,
    damping: f64,
    target: f64,
    gain: f64,
    pre_value: f64,
    s_bw: f64,
    hp_x: f64,
    hp_y: f64,
    ap_ax: f64,
    ap_ay: f64,
    ap_bx: f64,
    ap_by: f64,
    lp_a: f64,
    lp_b: f64,
    last: [i32; 3],
}

const TANK: [i64; 12] = [142, 107, 379, 277, 672, 4453, 1800, 3720, 908, 4217, 2656, 3163];
// (line, offset, sign, weight; weight < 0 = "one")
const TAPS_L: [(usize, i64, f64, f64); 7] = [(9, 266, 1.0, -1.0), (9, 2974, -1.0, 0.25), (10, 1913, -1.0, 0.7), (11, 2496, -1.0, 0.2), (5, 1690, 1.0, 0.6), (6, 187, 1.0, -1.0), (7, 1566, 1.0, 0.5)];
const TAPS_R: [(usize, i64, f64, f64); 7] = [(5, 3627, 1.0, 0.25), (5, 353, 1.0, -1.0), (6, 1728, -1.0, 0.7), (7, 3173, -1.0, 0.2), (9, 1811, -1.0, 0.6), (10, 335, 1.0, -1.0), (11, 621, 1.0, 0.5)];

fn pint(v: f32, k: f32, c: f32) -> i32 {
    (v * k + c).floor() as i32
}

impl Reverb {
    fn new() -> Self {
        // the lines at the highest rate, so a rate change never allocates
        let bn = ((100 + 15) * MAX_RATE as i64) / 115;
        let line = std::array::from_fn(|j| vec![0.0; ((bn * TANK[j] / 20000) as usize).max(1)]);
        let mut r = Self {
            fs: 44100.0,
            line,
            length: [1; 12],
            ptr: [0; 12],
            taps: [[Tap::default(); 7]; 2],
            c1: 0.0,
            c2: 0.0,
            c3: 0.0,
            c4: 0.0,
            hp_coef: 0.0,
            bandwidth: 1.0,
            g: 0.0,
            lf_mix: 0.0,
            lf_ap: 0.0,
            damping: 1.0,
            target: 0.0,
            gain: -1000.0,
            pre_value: 0.0,
            s_bw: 0.0,
            hp_x: 0.0,
            hp_y: 0.0,
            ap_ax: 0.0,
            ap_ay: 0.0,
            ap_bx: 0.0,
            ap_by: 0.0,
            lp_a: 0.0,
            lp_b: 0.0,
            last: [-1000; 3],
        };
        r.prepare(44100.0);
        r
    }

    fn low_pass(&self, i100: i32) -> f64 {
        if i100 >= 221 {
            return 1.0;
        }
        let b = 2.0 - (i100 as f64 * 628.3185424804688 / self.fs).cos();
        1.0 - (b - (b * b - 1.0).sqrt())
    }

    fn prepare(&mut self, rate: f64) {
        self.fs = rate;
        let bn = ((100 + 15) * rate as i64) / 115; // room = 100
        for j in 0..12 {
            self.length[j] = ((bn * TANK[j] / 20000) as usize).clamp(1, self.line[j].len());
        }
        for k in 0..7 {
            for (side, t) in [TAPS_L[k], TAPS_R[k]].into_iter().enumerate() {
                self.taps[side][k] = Tap { line: t.0, offset: (bn * t.1 / 20000) as usize, sign: t.2, weight: t.3, gain: 0.0 };
            }
        }
        let l = |j: usize| self.length[j] as f64;
        let diff = 1.0;
        self.c1 = (-49.34111022949219 / diff * (l(0) + l(1)) / rate).exp();
        self.c2 = (-31.398887634277344 / diff * (l(2) + l(3)) / rate).exp();
        self.c3 = (-3.4538776874542236 * (l(4) + l(8)) / rate * (2.857142925262451 / diff)).exp();
        self.c4 = (-3.4538776874542236 * (l(6) + l(10)) / rate * (1.9607843160629272 / diff)).exp();
        let hp = (0.1f32 * 2981.0f32 + 19.5f32).floor() as f64; // 317 Hz
        let t = ((0.5 * rate).min(hp) * PI / rate).tan();
        self.hp_coef = (t - 1.0) / (t + 1.0);
        self.bandwidth = self.low_pass(pint(1.0, 216.0, 5.5));
        self.last = [-1000; 3];
        self.reset();
    }

    fn reset(&mut self) {
        for b in &mut self.line {
            b.fill(0.0);
        }
        self.ptr = [0; 12];
        self.pre_value = 0.0;
        self.s_bw = 0.0;
        self.hp_x = 0.0;
        self.hp_y = 0.0;
        self.ap_ax = 0.0;
        self.ap_ay = 0.0;
        self.ap_bx = 0.0;
        self.ap_by = 0.0;
        self.lp_a = 0.0;
        self.lp_b = 0.0;
        self.gain = -1000.0;
    }

    fn configure(&mut self, x: f32, y: f32) {
        let x3 = 0.75f32 * x * x * x;
        let d = pint(x3, 199.0, 1.5);
        let damp = pint(y * y, 216.0, 5.5);
        let wet = pint(x3 * 0.3 + 0.5, 421.0, -360.5);
        if [d, damp, wet] == self.last {
            return;
        }
        self.last = [d, damp, wet];
        let l = |j: usize| self.length[j] as f64;
        let s = (l(5) + l(7) + l(9) + l(11)) / self.fs * -6.907755374908447;
        self.g = (s / (d as f64 * 0.1)).exp().powf(0.25);
        let g2 = (10.0 / (10.0 * d as f64 * 0.1) * s).exp().powf(0.25); // low-frequency ratio 10, crossover 500 Hz
        let ratio = g2 / self.g;
        self.lf_mix = (ratio - 1.0) * 0.5;
        let rm = ratio.min(1.0);
        let t = (500.0 * PI / self.fs).tan();
        self.lf_ap = (t - rm) / (rm + t);
        self.damping = self.low_pass(damp);
        self.target = (if wet < -360 { 0.0 } else { 10f64.powf(0.005 * wet as f64) }) * 0.3;
        let g = self.g;
        for side in &mut self.taps {
            for tap in side.iter_mut() {
                tap.gain = tap.sign * if tap.weight < 0.0 { 1.0 } else { (1.0 - g) * tap.weight + g };
            }
        }
    }

    fn step(&mut self, j: usize) {
        let p = &mut self.ptr[j];
        *p = if *p > 0 { *p - 1 } else { self.length[j] - 1 };
    }

    fn at(&mut self, j: usize) -> &mut f64 {
        &mut self.line[j][self.ptr[j]]
    }

    fn tick(&mut self, in_l: f32, in_r: f32) -> (f32, f32) {
        self.s_bw = ((in_r as f64 + in_l as f64) * 0.5 + 1e-30 - self.s_bw) * self.bandwidth + self.s_bw;
        let mut v = self.s_bw;
        let yh = (v - self.hp_y) * self.hp_coef + self.hp_x;
        self.hp_x = v;
        self.hp_y = yh;
        if self.hp_coef != 0.0 {
            v = (v - yh) * 0.5 + 1e-30;
        }
        let (c1, c2, c3, c4, g) = (self.c1, self.c2, self.c3, self.c4, self.g);
        // input diffusers
        let t = *self.at(0) - c1 * v;
        *self.at(0) = c1 * t + v;
        self.step(0);
        let u = *self.at(1) - t * c2;
        *self.at(1) = u * c1 + t;
        self.step(1);
        let t = *self.at(2) - c1 * u;
        *self.at(2) = c1 * t + u;
        self.step(2);
        let u = *self.at(3) - t * c2;
        *self.at(3) = u * c1 + t;
        self.step(3);
        let tin = self.pre_value + 1e-20; // 1-sample pre-delay
        self.pre_value = u;
        // tank half A
        let f = self.line[11][self.ptr[11]] * g;
        let y = (f - self.ap_ay) * self.lf_ap + self.ap_ax;
        self.ap_ax = f;
        self.ap_ay = y;
        self.lp_a = ((y + f) * self.lf_mix + f + tin - self.lp_a) * self.damping + self.lp_a;
        let lp_a = self.lp_a;
        let w = *self.at(4) - c3 * lp_a;
        *self.at(4) = c3 * w + lp_a;
        self.step(4);
        let mut o = *self.at(5);
        *self.at(5) = w;
        self.step(5);
        o *= g;
        let w = *self.at(6) - c4 * o;
        *self.at(6) = w * c4 + o;
        self.step(6);
        *self.at(7) = w;
        self.step(7);
        let o = *self.at(7) * g;
        // tank half B
        let y = (o - self.ap_by) * self.lf_ap + self.ap_bx;
        self.ap_bx = o;
        self.ap_by = y;
        self.lp_b = ((y + o) * self.lf_mix + o + tin - self.lp_b) * self.damping + self.lp_b;
        let lp_b = self.lp_b;
        let w = *self.at(8) - c3 * lp_b;
        *self.at(8) = c3 * w + lp_b;
        self.step(8);
        let mut o = *self.at(9);
        *self.at(9) = w;
        self.step(9);
        o *= g;
        let w = *self.at(10) - c4 * o;
        *self.at(10) = w * c4 + o;
        self.step(10);
        *self.at(11) = w;
        self.step(11);
        let mut acc = [0.0f64; 2];
        for (c, a) in acc.iter_mut().enumerate() {
            for tap in &self.taps[c] {
                let mut i = self.ptr[tap.line] + tap.offset;
                while i >= self.length[tap.line] {
                    i -= self.length[tap.line];
                }
                *a += tap.gain * self.line[tap.line][i];
            }
        }
        self.gain = if self.gain < -99.0 { self.target } else { (self.target - self.gain) * 0.001 + self.gain };
        let (al, ar) = (self.gain * acc[0], self.gain * acc[1]);
        let (mid, side) = (al + ar, al - ar); // width 1, dry 0
        ((side + mid) as f32, (mid - side) as f32)
    }
}

// ------------------------------------------------------------------------------ the device

const TAPE_SIZE: usize = 4096;
const TAPE_MASK: usize = TAPE_SIZE - 1;

struct Effector {
    fs: f64,
    song_beats: f64,
    delay_line: [Vec<f32>; 2],
    stutter: [Vec<f32>; 2],
    short_line: [Vec<f32>; 2],
    write: usize,
    short_write: usize,
    recorded: usize,
    play_pos: usize,
    fade_from: usize,
    fade_left: i32,
    stutter_phase: f64,
    lp: [f64; 2],
    echo_filter: [f64; 2],
    hold: [f32; 2],
    hold_count: i32,
    phaser_state: [[f64; 6]; 2],
    phaser_feedback: [f64; 2],
    phaser_sweep: f64,
    filter_low: [[[f64; 8]; 4]; 2],
    filter_high: [[f64; 32]; 2],
    tape_time: Box<[f64; TAPE_SIZE]>,
    tape_value: Box<[[f64; TAPE_SIZE]; 2]>,
    tape_write: usize,
    tape_read: usize,
    tape_position: f64,
    tape_rate: f64,
    trancer: f64,
    ring_phase: f64,
    vowel: [Biquad; 8],
    wet_smooth: f32,
    rev: Reverb,
}

impl Effector {
    fn new() -> Self {
        let long = (1.5 * MAX_RATE) as usize + 8;
        let short = (0.006 * MAX_RATE) as usize + 8;
        let mut e = Self {
            fs: 44100.0,
            song_beats: 0.0,
            delay_line: [vec![0.0; long], vec![0.0; long]],
            stutter: [vec![0.0; long], vec![0.0; long]],
            short_line: [vec![0.0; short], vec![0.0; short]],
            write: 0,
            short_write: 0,
            recorded: 0,
            play_pos: 0,
            fade_from: 0,
            fade_left: 0,
            stutter_phase: 0.0,
            lp: [0.0; 2],
            echo_filter: [0.0; 2],
            hold: [0.0; 2],
            hold_count: 0,
            phaser_state: [[0.0; 6]; 2],
            phaser_feedback: [0.0; 2],
            phaser_sweep: -1.0,
            filter_low: [[[0.0; 8]; 4]; 2],
            filter_high: [[0.0; 32]; 2],
            tape_time: Box::new([0.0; TAPE_SIZE]),
            tape_value: Box::new([[0.0; TAPE_SIZE]; 2]),
            tape_write: 0,
            tape_read: 0,
            tape_position: 0.0,
            tape_rate: -1.0,
            trancer: 0.0,
            ring_phase: 0.0,
            vowel: [Biquad::default(); 8],
            wet_smooth: -1.0,
            rev: Reverb::new(),
        };
        e.clear();
        e
    }

    fn clear(&mut self) {
        for lines in [&mut self.delay_line, &mut self.stutter, &mut self.short_line] {
            for l in lines.iter_mut() {
                l.fill(0.0);
            }
        }
        self.write = 0;
        self.short_write = 0;
        self.recorded = 0;
        self.play_pos = 0;
        self.stutter_phase = 0.0;
        self.fade_left = 0;
        self.fade_from = 0;
        self.lp = [0.0; 2];
        self.echo_filter = [0.0; 2];
        self.hold = [0.0; 2];
        self.hold_count = 0;
        self.phaser_state = [[0.0; 6]; 2];
        self.phaser_feedback = [0.0; 2];
        self.phaser_sweep = -1.0;
        self.filter_low = [[[0.0; 8]; 4]; 2];
        self.filter_high = [[0.0; 32]; 2];
        // nothing written yet: reads interpolate towards the first point (value 0)
        self.tape_time.fill(-1e18);
        self.tape_time[0] = 0.0;
        for v in self.tape_value.iter_mut() {
            v.fill(0.0);
        }
        self.tape_write = 0;
        self.tape_read = 0;
        self.tape_position = 0.0;
        self.tape_rate = -1.0;
        self.trancer = 0.0;
        self.ring_phase = 0.0;
        for b in &mut self.vowel {
            b.z1 = [0.0; 2];
            b.z2 = [0.0; 2];
        }
        self.wet_smooth = -1.0;
        self.rev.reset();
    }

    fn next_wet(&mut self, target: f32) -> f32 {
        self.wet_smooth += 0.01 * (target - self.wet_smooth);
        self.wet_smooth
    }

    /// 0 Distort: only the low part (pole (0.9Y + 0.1)⁴) goes through the cascade.
    fn distort(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, wet: f32) {
        let d = (0.95 * x as f64 + 0.05).clamp(0.0, 1.0);
        let k = 2048.0 * d * d;
        let c = (0.9 * y as f64 + 0.1).powf(4.0);
        let g = 0.5 / distort_curve(0.5, k);
        for i in 0..l.len() {
            let w = self.next_wet(wet) as f64;
            for ch in 0..2 {
                let s = if ch == 0 { &mut l[i] } else { &mut r[i] };
                let sv = *s as f64;
                self.lp[ch] += c * (sv - self.lp[ch]);
                let processed = g * distort_curve(self.lp[ch], k) + (sv - self.lp[ch]);
                *s = ((1.0 - w) * sv + w * processed) as f32;
            }
        }
    }

    /// 1 Lo-fi: holds 128X³ + 1 samples; 65536/(2048Y² + 1) levels.
    fn lofi(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, wet: f32) {
        let hold_samples = (128.0f32 * x * x * x) as i32 + 1;
        let step = (2.0 * (2048.0 * y as f64 * y as f64 + 1.0) / 65536.0) as f32;
        for i in 0..l.len() {
            let w = self.next_wet(wet);
            self.hold_count -= 1;
            if self.hold_count <= 0 {
                self.hold_count = hold_samples;
                self.hold[0] = step * (l[i] / step + 0.5).floor();
                self.hold[1] = step * (r[i] / step + 0.5).floor();
            }
            l[i] += w * (self.hold[0] - l[i]);
            r[i] += w * (self.hold[1] - r[i]);
        }
    }

    fn read_short(&self, ch: usize, delay: f64) -> f32 {
        let size = self.short_line[0].len();
        let mut pos = self.short_write as f64 - delay;
        while pos < 0.0 {
            pos += size as f64;
        }
        let i0 = pos as usize % size;
        let i1 = (i0 + 1) % size;
        let f = (pos - pos.floor()) as f32;
        let line = &self.short_line[ch];
        line[i0] + f * (line[i1] - line[i0])
    }

    /// 2 Flanger: a "tape" delay of 2 + d·(L − 2) samples, its speed gliding, written with
    /// −x + feedback·read and read one unit behind.
    fn flanger(&mut self, l: &mut [f32], r: &mut [f32], x: f32, lfo_x: f32, y: f32, wet: f32) {
        let length = (self.fs * 0.005).floor();
        let speed = |d: f64| 1.0 / ((d * (1.0 - 2.0 / length) + 2.0 / length) * length);
        let target = speed((x as f64 * x as f64 + lfo_x as f64).clamp(0.0, 1.0));
        if self.tape_rate < 0.0 {
            self.tape_rate = speed(0.5); // the unit starts at d = 0.5
        }
        let feedback = -0.96 * y as f64;
        for i in 0..l.len() {
            let w = self.next_wet(wet) as f64;
            let q = self.tape_position - 1.0;
            while self.tape_read != self.tape_write && self.tape_time[self.tape_read] < q {
                self.tape_read = (self.tape_read + 1) & TAPE_MASK;
            }
            let previous = self.tape_read.wrapping_sub(1) & TAPE_MASK;
            let (t0, t1) = (self.tape_time[previous], self.tape_time[self.tape_read]);
            let f = if t1 > t0 { ((q - t0) / (t1 - t0)).clamp(0.0, 1.0) } else { 0.0 };
            self.tape_position += self.tape_rate.min(0.9);
            let slot = (self.tape_write + 1) & TAPE_MASK;
            for ch in 0..2 {
                let s = if ch == 0 { &mut l[i] } else { &mut r[i] };
                let values = &mut self.tape_value[ch];
                let delayed = values[previous] + (values[self.tape_read] - values[previous]) * f;
                values[slot] = feedback * delayed - *s as f64;
                *s = (*s as f64 + w * delayed) as f32;
            }
            self.tape_time[slot] = self.tape_position;
            self.tape_write = slot;
            self.tape_rate += (target - self.tape_rate) * 0.005;
        }
    }

    /// 3 Phaser: six first-order all-passes per channel with feedback 0.98·(0.6Y')^(1/3).
    fn phaser(&mut self, l: &mut [f32], r: &mut [f32], x: f32, lfo_x: f32, y: f32, wet: f32) {
        let xm = (x as f64 + lfo_x as f64).clamp(0.0, 1.0);
        let target = (xm * xm).max(1e-5);
        if self.phaser_sweep < 0.0 {
            self.phaser_sweep = target;
        }
        let feedback = 0.98 * (0.6 * y as f64).cbrt();
        for i in 0..l.len() {
            let g = (self.phaser_sweep * (1.0 + 0.5 * xm) * (20000.0 - 50.0) / self.fs + 50.0 / self.fs).clamp(0.001, 0.499);
            self.phaser_sweep += 0.001 * (target - self.phaser_sweep);
            let a = (1.0 - g) / (1.0 + g);
            let w = self.next_wet(wet);
            for ch in 0..2 {
                let s = if ch == 0 { &mut l[i] } else { &mut r[i] };
                let mut v = *s as f64 - 1e-6 + feedback * self.phaser_feedback[ch]; // FL's −10⁻⁶ input offset
                for st in self.phaser_state[ch].iter_mut() {
                    let out = -a * v + *st;
                    *st = v + a * out;
                    v = out;
                }
                self.phaser_feedback[ch] = v;
                *s = (*s as f64 + w as f64 * v) as f32;
            }
        }
    }

    /// 4 Filter: s = 2(0.8X' + 0.1); s ≤ 1 low pass (4 sections of 8 one-poles with feedback),
    /// s > 1 high pass (32 one-pole high passes with feedback from stage 16).
    fn filter(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, wet: f32) {
        let s = 2.0 * (0.8 * x as f64 + 0.1);
        let hp = s > 1.0;
        let c = if hp { 0.5 * (s - 1.0).powf(3.0) } else { s * s * s };
        let mut k = 0.7 * y as f64 + 0.2;
        if !hp && s > 0.845 {
            let fade = 1.0 - (s - 0.845) * 6.451613903045654;
            k *= fade * fade;
        }
        let gain = 1.0 + 0.6 * k;
        let high_feedback = 6.2568 * y as f64;
        for i in 0..l.len() {
            let w = self.next_wet(wet) as f64;
            for ch in 0..2 {
                let smp = if ch == 0 { &mut l[i] } else { &mut r[i] };
                let mut v = *smp as f64;
                if !hp {
                    for section in self.filter_low[ch].iter_mut() {
                        v -= k * section[7];
                        for pole in section.iter_mut() {
                            *pole += (v - *pole) * c;
                            v = *pole;
                        }
                        v *= gain;
                    }
                } else {
                    let st = &mut self.filter_high[ch];
                    v -= high_feedback * st[15];
                    for stage in st.iter_mut() {
                        *stage += (v - *stage) * c;
                        v -= *stage;
                    }
                }
                *smp = ((1.0 - w) * *smp as f64 + w * v) as f32;
            }
        }
    }

    /// 5 Delay: the Mod Rate period (halved until it fits in 1.5 s), feedback and level X²,
    /// the echo darkened (Y < 0.5) or thinned (Y > 0.5).
    fn echo(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, wet: f32, period_seconds: f64) {
        let mut seconds = period_seconds;
        while seconds > 1.5 {
            seconds *= 0.5;
        }
        seconds = seconds.max(0.0015);
        let size = self.delay_line[0].len();
        let delay = ((seconds * self.fs) as usize).min(size - 2);
        let fb = x as f64 * x as f64;
        let low_coef = if y < 0.5 { 0.99 * 2.0 * y as f64 + 0.01 } else { 1.0 };
        let high_coef = if y > 0.5 { 0.225 * (2.0 * y as f64 - 1.0) } else { 0.0 };
        for i in 0..l.len() {
            let w = self.next_wet(wet) as f64;
            let read_pos = (self.write + size - delay) % size;
            for ch in 0..2 {
                let s = if ch == 0 { &mut l[i] } else { &mut r[i] };
                let mut e = self.delay_line[ch][read_pos] as f64;
                self.echo_filter[ch] += (if y < 0.5 { low_coef } else { high_coef }) * (e - self.echo_filter[ch]);
                e = if y < 0.5 {
                    self.echo_filter[ch]
                } else if y > 0.5 {
                    e - self.echo_filter[ch]
                } else {
                    e
                };
                self.delay_line[ch][self.write] = (*s as f64 + fb * e) as f32;
                *s = (*s as f64 + w * fb * e) as f32;
            }
            self.write = (self.write + 1) % size;
        }
    }

    /// 6 Reverb: the dry signal stays and the reverb of w·input is added.
    fn reverb(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, wet: f32) {
        self.rev.configure(x, y);
        for i in 0..l.len() {
            let w = self.next_wet(wet);
            let (ol, or) = self.rev.tick(w * l[i], w * r[i]);
            l[i] += ol;
            r[i] += or;
        }
    }

    /// 7 Stereo: a Haas delay of up to 2 ms on the opposite side, Y·pan as a level difference.
    fn stereo(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, wet: f32) {
        let pan = 2.0f32 * x - 1.0;
        let delay = pan.abs() as f64 * 0.002 * self.fs;
        let level = y * pan;
        let (gl, gr) = ((1.0 - level).clamp(0.0, 1.0), (1.0 + level).clamp(0.0, 1.0));
        let size = self.short_line[0].len();
        for i in 0..l.len() {
            let w = self.next_wet(wet);
            self.short_line[0][self.short_write] = l[i];
            self.short_line[1][self.short_write] = r[i];
            let (mut out_l, mut out_r) = (l[i], r[i]);
            if pan > 0.0 {
                out_l = self.read_short(0, delay); // sound to the right: the left is delayed
            } else if pan < 0.0 {
                out_r = self.read_short(1, delay);
            }
            self.short_write = (self.short_write + 1) % size;
            l[i] += w * (gl * out_l - l[i]);
            r[i] += w * (gr * out_r - r[i]);
        }
    }

    /// 8 Trancer: each period the gain drops to Y² within 1 % of it and recovers along
    /// u⁴·(50(1 − X)² + 1); Mix is not used.
    fn trance(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, phase: f64, beats: f64, bpm: f64) {
        let k = 50.0 * (1.0 - x as f64) * (1.0 - x as f64) + 1.0;
        let depth = 1.0 - y as f64 * y as f64;
        let step = 1.0 / (beats * 60.0 / bpm.max(20.0) * self.fs).max(1.0);
        let mut phi = phase;
        for i in 0..l.len() {
            let e = if phi < 0.01 {
                100.0 * phi
            } else {
                let u = (phi - 0.01) / 0.99;
                1.0 - (u * u * u * u * k).min(1.0)
            };
            self.trancer += 0.01 * (e - self.trancer);
            let g = (1.0 - self.trancer * depth) as f32;
            l[i] *= g;
            r[i] *= g;
            phi += step;
            if phi >= 1.0 {
                phi -= 1.0;
            }
        }
    }

    /// 9 Stutter: records 1.5 s from the reset and repeats its start every period (192-sample
    /// crossfade).
    fn stutter_unit(&mut self, l: &mut [f32], r: &mut [f32], wet: f32, period_seconds: f64) {
        let capacity = (self.stutter[0].len() - 2).min((1.5 * self.fs) as usize);
        let step = 1.0 / (period_seconds * self.fs).max(1.0);
        const FADE: i32 = 192;
        for i in 0..l.len() {
            let w = self.next_wet(wet);
            if self.recorded < capacity {
                self.stutter[0][self.recorded] = l[i];
                self.stutter[1][self.recorded] = r[i];
                self.recorded += 1;
            }
            self.stutter_phase += step;
            if self.stutter_phase >= 1.0 || self.play_pos + 1 >= capacity {
                self.stutter_phase -= self.stutter_phase.floor();
                self.fade_from = self.play_pos;
                self.fade_left = FADE;
                self.play_pos = 0;
            }
            for ch in 0..2 {
                let s = if ch == 0 { &mut l[i] } else { &mut r[i] };
                if self.play_pos >= self.recorded {
                    continue; // not recorded yet: the input passes
                }
                let mut v = self.stutter[ch][self.play_pos];
                if self.fade_left > 0 && self.fade_from < self.recorded {
                    let f = self.fade_left as f32 / FADE as f32;
                    v = v * (1.0 - f) + self.stutter[ch][self.fade_from] * f;
                }
                *s += w * (v - *s);
            }
            self.play_pos += 1;
            if self.fade_left > 0 {
                self.fade_left -= 1;
                self.fade_from += 1;
            }
        }
    }

    /// 10 Vowel: eight parallel band passes (Q 12); X' sweeps the formant sets A → B → C → A,
    /// Y' scales them by 2^(1.86Y' − 1).
    fn vowel_unit(&mut self, l: &mut [f32], r: &mut [f32], x: f32, y: f32, wet: f32) {
        const SETS: [[f64; 4]; 3] = [[250.0, 700.0, 2500.0, 3500.0], [700.0, 1250.0, 2500.0, 3500.0], [250.0, 2500.0, 2700.0, 3500.0]];
        const UPPER: [f64; 4] = [4200.0, 8500.0, 10000.0, 12000.0];
        let pos = 3.0 * x as f64;
        let index = (pos as i32).min(2);
        let frac = if x >= 1.0 { 0.0 } else { pos - index as f64 };
        let from = if x >= 1.0 { 0 } else { index as usize };
        let to = (from + 1) % 3;
        let scale = 2f64.powf(2.0 * 0.93 * y as f64 - 1.0);
        for b in 0..8 {
            let hz = if b < 4 { SETS[from][b] + frac * (SETS[to][b] - SETS[from][b]) } else { UPPER[b - 4] };
            self.vowel[b].band_pass(hz * scale, 12.0, self.fs);
        }
        let level = 1.0 - 0.125 * if x >= 1.0 { 0.0 } else { index as f64 };
        for i in 0..l.len() {
            let w = self.next_wet(wet) as f64;
            for ch in 0..2 {
                let s = if ch == 0 { &mut l[i] } else { &mut r[i] };
                let mut sum = 0.0;
                for band in self.vowel.iter_mut() {
                    sum += band.process(*s as f64, ch);
                }
                *s = ((1.0 - w) * *s as f64 + w * sum * level) as f32;
            }
        }
    }

    /// 11 Ring: a sine carrier at 2^(8.7X' + 5) Hz.
    fn ring(&mut self, l: &mut [f32], r: &mut [f32], x: f32, wet: f32) {
        let inc = 2f64.powf(8.7 * x as f64 + 5.0) / self.fs;
        for i in 0..l.len() {
            let w = self.next_wet(wet);
            let m = (2.0 * PI * self.ring_phase).sin() as f32;
            self.ring_phase += inc;
            self.ring_phase -= self.ring_phase.floor();
            l[i] = (1.0 - w) * l[i] + w * l[i] * m;
            r[i] = (1.0 - w) * r[i] + w * r[i] * m;
        }
    }

    fn block(&mut self, l: &mut [f32], r: &mut [f32], p: &[f32], bpm: f64) {
        if p[1] > 0.5 || l.is_empty() {
            return;
        }
        let kind = p[0].round() as i32;
        let (x, y) = (clamp01(p[3]), clamp01(p[4]));
        let wet = clamp01(p[2]);
        if self.wet_smooth < 0.0 {
            self.wet_smooth = wet;
        }
        let in_gain = p[10] * p[10];
        let out_gain = 10f64.powf((p[11] as f64 - 0.5) * 2.4) as f32;
        let beats = rate_beats(p[5].round().max(0.0) as usize, p[6]);
        let period_seconds = beats * 60.0 / bpm.max(20.0);
        // the LFO, once per block, its phase locked to the song position
        let phase = self.song_beats / beats - (self.song_beats / beats).floor();
        let lfo = match p[9].round() as i32 {
            0 => (2.0 * PI * phase).sin() as f32,
            1 => (1.0 - 2.0 * phase) as f32,
            _ => {
                if phase < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
        };
        let (amx, amy) = (lfo * mod_amount(p[7]), lfo * mod_amount(p[8]));
        let (mx, my) = (clamp01(x + amx), clamp01(y + amy));
        if in_gain != 1.0 {
            for v in l.iter_mut().chain(r.iter_mut()) {
                *v *= in_gain;
            }
        }
        match kind {
            0 => self.distort(l, r, x, y, wet),
            1 => self.lofi(l, r, mx, my, wet),
            2 => self.flanger(l, r, x, amx, my, wet),
            3 => self.phaser(l, r, x, amx, my, wet),
            4 => self.filter(l, r, mx, my, wet),
            5 => self.echo(l, r, x, y, wet, period_seconds),
            6 => self.reverb(l, r, mx, my, wet),
            7 => self.stereo(l, r, mx, my, wet),
            8 => self.trance(l, r, x, y, phase, beats, bpm),
            9 => self.stutter_unit(l, r, wet, period_seconds),
            10 => self.vowel_unit(l, r, mx, my, wet),
            _ => self.ring(l, r, mx, wet),
        }
        if out_gain != 1.0 {
            for v in l.iter_mut().chain(r.iter_mut()) {
                *v *= out_gain;
            }
        }
    }
}

impl Dsp for Effector {
    fn reset(&mut self, sr: f32) {
        self.fs = (if sr > 0.0 { sr as f64 } else { 44100.0 }).min(MAX_RATE);
        self.rev.prepare(self.fs);
        self.clear();
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [l, r] = output;
        let n = l.len().min(r.len());
        l[..n].copy_from_slice(&input[0][..n]);
        r[..n].copy_from_slice(&input[1][..n]);
        let bpm = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 120.0 };
        let spb = self.fs * 60.0 / bpm.max(1.0);
        let mut pos = 0;
        while pos < n {
            let m = MAX_BLOCK.min(n - pos);
            self.song_beats = cx.transport.beat + pos as f64 / spb;
            self.block(&mut l[pos..pos + m], &mut r[pos..pos + m], cx.p, bpm);
            pos += m;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::audio::AudioBuf;

    fn run(set: &[(usize, f32)], amp: f32, hz: f32) -> Vec<Vec<f32>> {
        let n = 48000;
        let l: Vec<f32> = (0..n).map(|i| amp * (i as f32 * hz * std::f32::consts::TAU / 48000.0).sin()).collect();
        let input = AudioBuf::from_channels(vec![l.clone(), l], 48000);
        let mut p = crate::plugins::builtin::create("karvus.gadget", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let sh = p.builtin_shared().unwrap();
        for &(i, v) in set {
            sh.set(i, v);
        }
        p.process(&input, 0.5).unwrap().channels
    }

    /// Every algorithm stays finite and audible; Ring at X = 0 (32 Hz carrier) and full mix
    /// moves a 1 kHz sine to 968 / 1032 Hz; Mix 0 Filter passes the input.
    #[test]
    fn gadget_algorithms() {
        for t in 0..12 {
            let out = run(&[(0, t as f32)], 0.5, 440.0);
            let peak = out[0].iter().chain(&out[1]).fold(0.0f32, |m, x| {
                assert!(x.is_finite(), "type {t}: not finite");
                m.max(x.abs())
            });
            assert!(peak > 0.01 && peak < 8.0, "type {t}: peak {peak}"); // (Vowel's resonators peak at Q = 12)
        }
        let out = run(&[(0, 11.0), (3, 0.0)], 0.5, 1000.0);
        let tl = |hz: f32| crate::plugins::builtin::tests::tone_level(&out[0], hz, 48000);
        assert!(tl(1000.0) < 0.02, "carrier suppressed: {}", tl(1000.0));
        assert!(tl(968.0) > 0.15 && tl(1032.0) > 0.15, "sidebands {} {}", tl(968.0), tl(1032.0));
        let out = run(&[(0, 4.0), (2, 0.0)], 0.5, 440.0);
        let sine: Vec<f32> = (0..48000).map(|i| 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin()).collect();
        let err = out[0][24000..].iter().zip(&sine[24000..]).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(err < 1e-3, "dry filter changed the sine by {err}");
    }

    /// An FL state: the controls come out of the float block after the header.
    #[test]
    fn gadget_state() {
        let mut d = b"SSLF".to_vec();
        d.extend(0u32.to_le_bytes());
        d.extend(b"10XF");
        d.extend(std::iter::repeat_n(0u8, 64 * 4));
        for v in [6.0f32 / 11.0, 0.0, 0.75, 0.25, 0.8, 0.5, 0.0, 0.5, 0.5, 1.0, 1.0, 0.5] {
            d.extend(v.to_le_bytes());
        }
        let (id, p) = super::super::from_state("Effector", &d).unwrap();
        assert_eq!(id, "karvus.gadget");
        assert_eq!(p, vec![6.0, 0.0, 0.75, 0.25, 0.8, 4.0, 0.0, 0.5, 0.5, 2.0, 1.0, 0.5]);
        assert!(super::effector_params(&d[..100]).is_none());
    }
}
