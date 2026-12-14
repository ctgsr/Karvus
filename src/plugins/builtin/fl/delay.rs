// SPDX-License-Identifier: AGPL-3.0-or-later
//! An engine compatible with FL Studio's Fruity Delay 2. Ported from LYNX SHARE
//! (src/core/FruityDelay.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), an exact
//! clean-room rebuild; its x87 feedback loop runs in f64 here.

use super::{copy_in, i32_at, ENGINE_BLOCK};
use crate::dsp::effects::{choice, text, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const MIN: [i32; 8] = [-128, 0, 0, 0, 1, -512, 0, 0];
const MAX: [i32; 8] = [128, 160, 160, 127, 768, 512, 2, 128];

const P: &[ParamDesc] = &[
    text("Input pan", -128.0, 128.0, 0.0, |v| format!("{}%", (v as f64 / 1.28).round() as i32)),
    text("Input volume", 0.0, 160.0, 128.0, |v| format!("{}%", (v as f64 / 1.6 * 1.25).round() as i32)),
    text("Dry", 0.0, 160.0, 128.0, |v| format!("{}%", (v as f64 / 1.6 * 1.25).round() as i32)),
    text("Feedback", 0.0, 127.0, 64.0, |v| format!("{}%", (v as f64 / 1.27).round() as i32)),
    text("Time", 1.0, 768.0, 144.0, |v| format!("{}:{:02}", v as i32 / 48, v as i32 % 48)),
    text("Stereo offset", -512.0, 512.0, 0.0, |v| format!("{:.1} ms", 0.5 * (1001f64.powf(v.abs() as f64 / 512.0) - 1.0) * v.signum() as f64)),
    choice("Mode", &["Normal", "Swapped", "Ping pong"], 0.0),
    text("Cutoff", 0.0, 128.0, 128.0, |v| format!("{}%", (v as f64 / 1.28).round() as i32)),
];

pub static DELAY2: Desc = Desc {
    id: "karvus.echoline",
    name: "Echoline",
    category: "Space",
    instrument: false,
    help: "Tempo-synced stereo delay with a filtered feedback loop and ping-pong. Also plays the matching effect of imported .flp projects.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Delay2::default()),
};

/// FL's saved state: eight i32 in control order.
pub fn delay2_params(d: &[u8]) -> Option<Vec<f32>> {
    (0..8).map(|i| i32_at(d, 4 * i).map(|v| v.clamp(MIN[i], MAX[i]) as f32)).collect()
}

/// FL's volume law: 1 at the unit position, else (11^x - 1) / 10 with ln 11 as a float.
fn fl_volume(raw: i32) -> f32 {
    let x = raw as f32 * 0.0078125;
    if x == 1.0 {
        return 1.0;
    }
    ((((x * 2.397_895_34_f32) as f64).exp() - 1.0) * 0.1f32 as f64) as f32
}

/// A per-sample linear ramp toward `target`, its slope limited to `max_step`: (start, increment).
fn ramp(cur: &mut f32, target: f32, max_step: f32, n: usize) -> (f32, f32) {
    let start = *cur;
    let mut delta = target - start;
    if delta == 0.0 {
        return (start, 0.0);
    }
    *cur = target;
    delta /= n as f32;
    if delta.abs() > max_step {
        delta = max_step.copysign(delta);
        *cur = start + delta * n as f32;
        if cur.abs() < f32::MIN_POSITIVE {
            *cur = 0.0;
            delta = -start / n as f32;
        }
    }
    (start, delta)
}

/// The lowest tempo the line is sized for (slower songs get a shorter delay).
const MIN_BPM: f64 = 20.0;

#[derive(Default)]
struct Delay2 {
    rate: f64,
    delay_samples: i32,
    offset_samples: i32,
    offset_sign: i32,
    /// Interleaved L / R; its capacity is reserved in `reset`.
    line: Vec<f32>,
    frames: usize,
    read: usize,
    write: usize,
    off_l: usize,
    off_r: usize,
    mode: i32,
    dry: f32,
    fb_target: f32,
    fb_cur: f32,
    coef: f32,
    step: f32,
    g_target: [f32; 4],
    g_cur: [f32; 4],
    st_l: f64,
    st_r: f64,
    tmp: Vec<f32>,
    current: Option<([i32; 8], f64)>,
}

impl Delay2 {
    fn restart(&mut self, s: &[i32; 8], bpm: f64) {
        self.fb_cur = s[3] as f32 * 0.0078125;
        self.g_cur = [0.0; 4];
        self.st_l = 0.0;
        self.st_r = 0.0;
        self.line.clear();
        self.set(s, bpm);
        // settled: a new instance starts at its gains (FL fades a fresh one in)
        self.g_cur = self.g_target;
    }

    fn set(&mut self, p: &[i32; 8], bpm: f64) {
        let ratio = 44100.0 / self.rate;
        self.step = (0.001 * ratio) as f32;
        let pan = p[0] as f32 * 0.0078125;
        let vol = fl_volume(p[1]);
        self.dry = fl_volume(p[2]);
        self.fb_target = p[3] as f32 * 0.0078125;
        if pan >= 0.0 {
            let mut g0 = 1.0 - pan;
            let g3 = ((1.0 - g0) * 0.5) * vol;
            g0 *= vol;
            self.g_target = [g0, vol - g3, 0.0, g3];
        } else {
            let mut g1 = pan + 1.0;
            let g2 = ((1.0 - g1) * 0.5) * vol;
            g1 *= vol;
            self.g_target = [vol - g2, g1, g2, 0.0];
        }
        self.mode = p[6];
        let c = (((((p[7] as f32 * 0.0078125) as f64 * 21f64.ln()).exp() - 1.0) as f32) as f64 * 0.05 * ratio) as f32;
        self.coef = c.min(1.0);
        let off = (((((p[5].abs() as f32 * 0.001953125) as f64 * 1001f64.ln()).exp() - 1.0) as f32) as f64 * 50.0) as f32;
        let off_samples = (((off * self.rate as f32) / 100000.0) as f64).round_ties_even() as i32;
        let bpm = bpm.max(MIN_BPM);
        let delay = (((p[4] as i64 * self.rate as i64) as f64 * 0.3125 / bpm as f32 as f64).round_ties_even() as i32).max(1);
        let sign = if p[5] <= 0 { 0 } else { 1 };
        if !self.line.is_empty() && delay == self.delay_samples && off_samples == self.offset_samples && sign == self.offset_sign {
            return;
        }
        self.delay_samples = delay;
        self.offset_samples = off_samples;
        self.offset_sign = sign;
        self.off_l = if sign == 0 { off_samples as usize } else { 0 };
        self.off_r = if sign == 0 { 0 } else { off_samples as usize };
        // within the reserved capacity (no allocation on the audio thread)
        let cap = self.line.capacity() / 2;
        self.frames = ((delay as usize) + ENGINE_BLOCK + off_samples as usize).min(cap.max(ENGINE_BLOCK + 2));
        self.line.clear();
        self.line.resize(self.frames * 2, 0.0);
        self.read = 0;
        self.write = (delay as usize).min(self.frames - ENGINE_BLOCK - 1);
    }

    fn run(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        if n == 0 {
            return;
        }
        let mut g = [0.0f32; 4];
        let mut gi = [0.0f32; 4];
        for k in 0..4 {
            (g[k], gi[k]) = ramp(&mut self.g_cur[k], self.g_target[k], self.step, n);
        }
        let ramping = gi.iter().any(|&x| x != 0.0);
        for i in 0..n {
            let (l, r) = (left[i], right[i]);
            self.tmp[2 * i] = l * g[0] + r * g[2];
            self.tmp[2 * i + 1] = r * g[1] + l * g[3];
            if ramping {
                for k in 0..4 {
                    g[k] += gi[k];
                }
            }
        }
        // into the line, each channel ahead of the write position by its stereo offset
        let frames = self.frames;
        for i in 0..n {
            let a = (self.write + self.off_l + i) % frames;
            self.line[2 * a] += self.tmp[2 * i];
            let a = (self.write + self.off_r + i) % frames;
            self.line[2 * a + 1] += self.tmp[2 * i + 1];
        }
        // the loop (x87 extended precision in FL; states kept as doubles between blocks)
        let (fb0, inc) = ramp(&mut self.fb_cur, self.fb_target, self.step, n);
        let (mut fb, inc, c) = (fb0 as f64, inc as f64, self.coef as f64);
        let thr = 5.9604644775390625e-08f64;
        let (mut sl, mut sr) = (self.st_l, self.st_r);
        let to_dst = self.dry == 0.0;
        for i in 0..n {
            let (rd, wr) = (2 * self.read, 2 * self.write);
            let (ll, lr) = (self.line[rd] as f64, self.line[rd + 1] as f64);
            let (ol, or, fl, fr) = match self.mode {
                0 => (ll, lr, ll, lr),
                1 => (lr, ll, ll, lr),
                _ => (lr, ll, lr, ll),
            };
            let y = (fl * fb + self.line[wr] as f64 - sl) * c + sl;
            sl = y;
            self.line[wr] = if y.abs() > thr { y as f32 } else { 0.0 };
            let y = (fr * fb + self.line[wr + 1] as f64 - sr) * c + sr;
            sr = y;
            self.line[wr + 1] = if y.abs() > thr { y as f32 } else { 0.0 };
            fb += inc;
            self.line[rd] = 0.0;
            self.line[rd + 1] = 0.0;
            self.read = if self.read + 1 == frames { 0 } else { self.read + 1 };
            self.write = if self.write + 1 == frames { 0 } else { self.write + 1 };
            if to_dst {
                left[i] = ol as f32;
                right[i] = or as f32;
            } else {
                let dg = self.dry as f64;
                left[i] = (left[i] as f64 * dg + (ol as f32) as f64) as f32;
                right[i] = (right[i] as f64 * dg + (or as f32) as f64) as f32;
            }
        }
        self.st_l = sl;
        self.st_r = sr;
    }
}

impl Dsp for Delay2 {
    fn reset(&mut self, sr: f32) {
        self.rate = sr.max(1.0) as f64;
        // the longest line: the time knob's maximum at MIN_BPM, a block and the 0.5 s stereo offset
        let most = (MAX[4] as f64 * self.rate * 0.3125 / MIN_BPM + ENGINE_BLOCK as f64 + self.rate * 0.5 + 4.0) as usize;
        self.line = Vec::with_capacity(most * 2);
        self.tmp = vec![0.0; 2 * ENGINE_BLOCK];
        self.current = None;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], mut output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        copy_in(input, &mut output);
        if self.tmp.is_empty() {
            return; // not activated
        }
        let mut s = [0i32; 8];
        for (i, v) in s.iter_mut().enumerate() {
            *v = (cx.p[i].round() as i32).clamp(MIN[i], MAX[i]);
        }
        let bpm = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 120.0 };
        match self.current {
            None => self.restart(&s, bpm),
            Some((c, t)) if c != s || t != bpm => self.set(&s, bpm),
            _ => {}
        }
        self.current = Some((s, bpm));
        let [l, r] = output;
        for (lc, rc) in l.chunks_mut(ENGINE_BLOCK).zip(r.chunks_mut(ENGINE_BLOCK)) {
            self.run(lc, rc);
        }
    }
}
