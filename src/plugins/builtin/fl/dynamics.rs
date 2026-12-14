// SPDX-License-Identifier: AGPL-3.0-or-later
//! Clampdown and Pressbox: engines compatible with FL Studio's Fruity Limiter and Fruity
//! Compressor. Ported from LYNX SHARE (src/core/FruityDynamics.cpp, AGPL-3.0-or-later, © the
//! LYNX SHARE authors), exact clean-room rebuilds; their x87 curve stages run in f64 here.

use super::{i32_at, ENGINE_BLOCK};
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

// ------------------------------------------------------------------------------ shared laws

const LN501: f64 = 6.216606101886845; // ln 501
const LN_HUNDREDTH: f64 = -4.605170185988091; // ln 0.01
const FLUSH: f64 = 5.960464477539063e-08;

fn fbits(f: f32) -> i32 {
    f.to_bits() as i32
}

/// (7^x - 1) / 6 of a control 0..1000.
fn law7(v: i32) -> f32 {
    let x = v as f32 * 0.001;
    if x == 1.0 {
        return 1.0;
    }
    ((((x * 7f64.ln() as f32) as f64).exp() - 1.0) * (1.0f32 / 6.0) as f64) as f32
}

/// (3^x - 1) / 2 of a control 0..1000.
fn law3(v: i32) -> f32 {
    let x = v as f32 * 0.001;
    if x == 1.0 {
        return 1.0;
    }
    ((((x * 3f64.ln() as f32) as f64).exp() - 1.0) * 0.5f32 as f64) as f32
}

/// The limiter's time law in samples: 2·(501^(v/10000) - 1) ms.
fn time_samples(v: i32, sr: i32) -> f64 {
    let e = ((v as f32 * 1e-4) as f64 * LN501).exp();
    ((e - 1.0) as f32) as f64 * 2.0 * 0.001 * sr as f64
}

fn ms_text(v: f32, factor: f64) -> String {
    format!("{:.1} ms", factor * 2.0 * (501f64.powf(v as f64 / 10000.0) - 1.0))
}

fn db_signed(g: f32) -> String {
    if g <= 0.0 {
        "-inf dB".into()
    } else {
        format!("{:+.1} dB", 20.0 * (g as f64).log10())
    }
}

/// Clampdown's look-ahead for an attack control (tests).
#[cfg(test)]
pub(crate) fn tests_attack_samples(attack: i32, sr: i32) -> usize {
    time_samples(attack, sr).round_ties_even() as usize
}

/// A one-pole curve stage: the attack coefficient while rising, the release while falling.
#[derive(Clone, Copy, Default)]
struct Stage {
    attack: f64,
    release: f64,
    state: f64,
    single: bool,
}

impl Stage {
    fn set(&mut self, a: f64, b: f64) {
        self.attack = if a <= 0.0 { 0.0 } else { (LN_HUNDREDTH / a.max(1.0)).exp() };
        self.release = if b <= 0.0 { 0.0 } else { (LN_HUNDREDTH / b.max(1.0)).exp() };
        self.single = self.attack == self.release;
    }
}

/// Stages one after another over the block (each stage's float output feeds the next).
fn run_chain(st: &mut [Stage], buf: &mut [f32]) {
    if st.is_empty() {
        return;
    }
    for v in buf.iter_mut() {
        let mut x = *v;
        for s in st.iter_mut() {
            let xx = x as f64;
            let k = if s.single || xx >= s.state { s.attack } else { s.release };
            s.state = xx + (s.state - xx) * k;
            x = s.state as f32;
        }
        *v = x;
    }
    for s in st.iter_mut() {
        if s.state.abs() <= FLUSH {
            s.state = 0.0;
        }
    }
}

/// The limiter's running maximum over a window, on the float bit patterns.
#[derive(Default)]
struct PeakWindow {
    ring: Vec<i32>,
    queue: Vec<i32>,
    size: usize,
    pos: usize,
    head: usize,
    tail: usize,
    count: usize,
}

impl PeakWindow {
    fn allocate(&mut self, max: usize) {
        self.ring = vec![0; max.max(1)];
        self.queue = vec![0; max.max(1)];
        self.size = 0;
    }
    fn set_size(&mut self, w: usize) {
        let w = w.clamp(1, self.ring.len());
        if w == self.size {
            return;
        }
        self.size = w;
        self.ring[..w].fill(0);
        self.queue[..w].fill(0);
        self.reset();
    }
    fn reset(&mut self) {
        self.ring[0] = 0;
        self.pos = 0;
        self.head = 1;
        self.tail = 0;
        self.count = 0;
    }
    fn run(&mut self, buf: &mut [f32]) {
        let w = self.size;
        if w < 2 {
            return;
        }
        let (rg, qu) = (&mut self.ring, &mut self.queue);
        let (mut ps, mut hd, mut tl, mut ct) = (self.pos, self.head, self.tail, self.count);
        for v in buf.iter_mut() {
            let x = fbits(*v);
            let prev = ps;
            ps += 1;
            if ps >= w {
                ps = 0;
            }
            let r = if ct > 0 { rg[qu[hd] as usize] } else { rg[prev] };
            let hit = |qu: &[i32], hd: usize, ps: usize| {
                let t = qu[hd] as i64 - 1;
                ps as i64 == t || ps as i64 == t + w as i64
            };
            if x > rg[prev] {
                while ct > 0 {
                    if x > rg[qu[tl] as usize] {
                        ct -= 1;
                        tl = if tl == 0 { w - 1 } else { tl - 1 };
                        continue;
                    }
                    if hit(qu, hd, ps) {
                        ct -= 1;
                        hd += 1;
                        if hd >= w {
                            hd = 0;
                        }
                    }
                    break;
                }
            } else {
                tl += 1;
                if tl >= w {
                    tl = 0;
                }
                qu[tl] = prev as i32;
                if hit(qu, hd, ps) {
                    hd += 1;
                    if hd >= w {
                        hd = 0;
                    }
                } else {
                    ct += 1;
                }
            }
            rg[ps] = x;
            *v = f32::from_bits((if x < r { r } else { x }) as u32);
        }
        (self.pos, self.head, self.tail, self.count) = (ps, hd, tl, ct);
    }
}

/// The limiter's compressor detector: RMS of L² + R² over the window.
#[derive(Default)]
struct RmsWindow {
    ring: Vec<f32>,
    size: usize,
    pos: usize,
    scale: f32,
    sum: f64,
}

impl RmsWindow {
    fn allocate(&mut self, max: usize) {
        self.ring = vec![0.0; max.max(1)];
        self.size = 0;
    }
    fn set_size(&mut self, w: usize) {
        let w = w.clamp(1, self.ring.len());
        if w == self.size {
            return;
        }
        self.size = w;
        self.scale = (1.0 / (w * 2) as f64) as f32;
        self.reset();
    }
    fn reset(&mut self) {
        let n = self.size.max(1);
        self.ring[..n].fill(0.0);
        self.pos = 0;
        self.sum = 0.0;
    }
    fn run(&mut self, stereo: &[f32], out: &mut [f32]) {
        let mut s = self.sum;
        let k = self.scale as f64;
        for (i, o) in out.iter_mut().enumerate() {
            let (l, r) = (stereo[2 * i], stereo[2 * i + 1]);
            let sq = l * l + r * r;
            self.pos += 1;
            if self.pos >= self.size {
                self.pos = 0;
            }
            s = (s - self.ring[self.pos] as f64) + sq as f64;
            self.ring[self.pos] = sq;
            let v = (k * s) as f32;
            *o = if v < 0.0 { 0.0 } else { v }.sqrt();
        }
        self.sum = s;
    }
}

// ------------------------------------------------------------------------------ Clampdown (limiter)

const LIM_MIN: [i32; 18] = [0, 0, 0, 0, 1, 0, 1, 0, 0, -1000, -1000, 0, 0, 1, 0, 0, 0, 0];
const LIM_MAX: [i32; 18] = [2000, 1000, 2000, 10000, 8, 10000, 8, 10000, 1000, 1000, 1000, 10000, 10000, 8, 10000, 1000, 1000, 10000];
const LIM_DEF: [i32; 18] = [1000, 1000, 1000, 1115, 3, 5000, 3, 2882, 1000, 0, 0, 0, 6666, 1, 650, 1000, 0, 4187];

const LIM_P: &[ParamDesc] = &[
    text("Gain", 0.0, 2000.0, 1000.0, |v| db_signed(law7(v as i32))),
    text("Saturation", 0.0, 1000.0, 1000.0, |v| db_signed(law3(v as i32))),
    text("Ceiling", 0.0, 2000.0, 1000.0, |v| db_signed(law3(v as i32))),
    text("Attack", 0.0, 10000.0, 1115.0, |v| ms_text(v, 1.0)),
    text("Attack curve", 1.0, 8.0, 3.0, |v| format!("{v}")),
    text("Release", 0.0, 10000.0, 5000.0, |v| ms_text(v, 2.0)),
    text("Release curve", 1.0, 8.0, 3.0, |v| format!("{v}")),
    text("Sustain", 0.0, 10000.0, 2882.0, |v| ms_text(v, 1.0)),
    text("Threshold", 0.0, 1000.0, 1000.0, |v| if v >= 1000.0 { "off".into() } else { db_signed(law7(v as i32)) }),
    text("Ratio", -1000.0, 1000.0, 0.0, |v| {
        if v > 0.0 {
            format!("{:.1}:1", 1.0 + 0.38 * (51f64.powf(v as f64 / 1000.0) - 1.0))
        } else {
            format!("1:{:.2}", 1.0 + 0.06 * (51f64.powf(-v as f64 / 1000.0) - 1.0))
        }
    }),
    text("Knee", -1000.0, 1000.0, 0.0, |v| format!("{:.1}%", v / 10.0)),
    text("Comp. attack", 0.0, 10000.0, 0.0, |v| ms_text(v, 1.0)),
    text("Comp. release", 0.0, 10000.0, 6666.0, |v| ms_text(v, 2.0)),
    text("Comp. curve", 1.0, 8.0, 1.0, |v| format!("{v}")),
    text("RMS window", 0.0, 10000.0, 650.0, |v| ms_text(v, 1.0)),
    text("Gate gain", 0.0, 1000.0, 1000.0, |v| db_signed(law7(v as i32))),
    text("Gate threshold", 0.0, 1000.0, 0.0, |v| db_signed(law7(v as i32))),
    text("Gate release", 0.0, 10000.0, 4187.0, |v| ms_text(v, 2.0)),
    toggle("Exact ceiling", false),
];

pub static CLAMPDOWN: Desc = Desc {
    id: "karvus.clampdown",
    name: "Clampdown",
    category: "Mixing",
    instrument: false,
    help: "Look-ahead limiter with a soft saturation ceiling, an RMS compressor section (threshold, ratio, knee) and a noise gate. Takes a sidechain. Also plays the matching effect of imported .flp projects.",
    params: LIM_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Clampdown::default()),
};

/// FL's saved state: version, then (v ≥ 5) 18 controls; (v ≥ 7) the exact-ceiling option at 0xA8.
pub fn limiter_params(d: &[u8]) -> Option<Vec<f32>> {
    let version = i32_at(d, 0)?;
    let mut p: Vec<f32> = LIM_DEF.iter().map(|&v| v as f32).collect();
    if version > 4 {
        for (i, v) in p.iter_mut().enumerate() {
            *v = i32_at(d, 4 + 4 * i)?.clamp(LIM_MIN[i], LIM_MAX[i]) as f32;
        }
    }
    let exact = version > 6 && d.len() > 0xA8 && d[0xA8] & 1 != 0;
    p.push(if exact { 1.0 } else { 0.0 });
    Some(p)
}

fn lim_raw(p: &[f32]) -> ([i32; 18], bool) {
    let mut r = [0i32; 18];
    for (i, v) in r.iter_mut().enumerate() {
        *v = (p[i].round() as i32).clamp(LIM_MIN[i], LIM_MAX[i]);
    }
    (r, p[18] >= 0.5)
}

const MIN_SILENT: i32 = i32::MIN / 2 + 1;

#[derive(Default)]
struct Clampdown {
    sr: i32,
    raw: [i32; 18],
    exact: bool,
    configured: bool,
    gain_lin: f32,
    ceiling: f32,
    limit_level: f32,
    gate_floor: f32,
    gate_threshold: f32,
    saturate: bool,
    sat_threshold: f32,
    sat_range: f32,
    sat_scale: f32,
    comp_on: bool,
    comp_threshold: f32,
    comp_threshold_db: f32,
    comp_clamp: f32,
    ratio_factor: f32,
    ratio_slope: f32,
    knee: i32,
    knee_amount: f32,
    knee_scale: f32,
    knee_inverse: f32,
    gate_release: f32,
    gate_gain: f32,
    lookahead: i32,
    delay_pos: usize,
    hold_samples: i32,
    silent_for: i32,
    peak: PeakWindow,
    rms: RmsWindow,
    gain_curve: [Stage; 8],
    release_curve: [Stage; 8],
    comp_curve: [Stage; 8],
    gain_stages: usize,
    release_stages: usize,
    comp_stages: usize,
    delay: Vec<f32>,
    gain: Vec<f32>,
    detect: Vec<f32>,
    level: Vec<f32>,
    work: Vec<f32>,
    side: Vec<f32>,
}

impl Clampdown {
    fn set_controls(&mut self, p: [i32; 18], exact: bool) {
        if self.configured && p == self.raw && exact == self.exact {
            return;
        }
        let cfg = self.configured;
        let old = self.raw;
        let changed = |idx: &[usize]| !cfg || idx.iter().any(|&i| p[i] != old[i]);
        let gains = changed(&[0, 1, 2, 15, 16]) || exact != self.exact;
        let times = changed(&[3, 4, 7, 14]);
        let curves = changed(&[5, 6, 11, 12, 13, 17]);
        let thr = changed(&[8]);
        let ratio = changed(&[9]);
        let knee = changed(&[10]);
        self.raw = p;
        self.exact = exact;
        if gains {
            self.set_gains();
        }
        if thr {
            self.set_threshold();
        }
        if ratio {
            self.set_ratio();
        }
        if knee {
            self.set_knee();
        }
        if times || !cfg {
            self.set_times();
        } else if curves {
            self.set_curves();
        }
        if !cfg {
            self.reset_state();
        }
        self.configured = true;
    }

    fn reset_state(&mut self) {
        for s in self.gain_curve.iter_mut().take(self.gain_stages) {
            s.state = 1.0;
        }
        for s in self.release_curve.iter_mut().take(self.release_stages) {
            s.state = 0.0;
        }
        for s in self.comp_curve.iter_mut().take(self.comp_stages) {
            s.state = 0.0;
        }
        self.gate_gain = 1.0;
        self.delay.fill(0.0);
        self.delay_pos = 0;
        self.silent_for = MIN_SILENT;
    }

    fn compressor_gain(&self, level: f32) -> f32 {
        let v = if level > self.comp_clamp { self.comp_clamp } else { level };
        let mut over = (v as f64).log10() as f32;
        over *= 20.0;
        over += -self.comp_threshold_db;
        let d = if self.knee != 0 {
            let mut c = over + 1.0;
            if self.knee > 0 {
                c *= self.knee_amount;
                c += 1.0;
                c = (c as f64).ln() as f32;
                c *= self.knee_scale;
            } else {
                c *= self.knee_scale;
                c = (c as f64).exp() as f32;
                c += -1.0;
                c *= self.knee_inverse;
            }
            c += -1.0;
            c *= self.ratio_factor;
            c - over
        } else {
            over * self.ratio_slope
        };
        let e = d * 0.115_129_255;
        let g = (e as f64).exp() as f32 * self.gain_lin;
        if g.is_finite() {
            g
        } else if self.gain_lin > 0.0 {
            f32::MAX
        } else {
            0.0
        }
    }

    fn set_gains(&mut self) {
        let r = self.raw;
        self.gain_lin = law7(r[0]);
        self.ceiling = law3(r[2]);
        self.limit_level = self.ceiling * if self.exact { 1.0 } else { 0.975 };
        self.gate_floor = law7(r[15]);
        let open = law7(r[16]);
        self.gate_threshold = if self.limit_level <= open { self.limit_level } else { open };
        let sat = law3(r[1]);
        self.saturate = (sat as f64) < 1.0;
        if self.saturate {
            let c = self.ceiling.min(1.0);
            self.sat_threshold = sat;
            self.sat_range = c - sat;
            if !(self.sat_range > 0.0) {
                self.sat_range = 1.525_878_9e-5;
            }
            self.sat_scale = 1.0 / self.sat_range;
        }
    }

    fn set_threshold(&mut self) {
        self.comp_on = self.raw[8] < 1000;
        self.comp_threshold = if self.comp_on { law7(self.raw[8]).max(0.001) } else { 100.0 };
        self.comp_threshold_db = if fbits(self.comp_threshold) > 0 { ((self.comp_threshold as f64).log10() * 20.0) as f32 } else { f32::NEG_INFINITY };
        self.comp_clamp = self.comp_threshold * 100.0;
    }

    fn set_ratio(&mut self) {
        let v = self.raw[9];
        let e = ((v.abs() as f32 * 0.001) as f64 * 51f64.ln()).exp();
        self.ratio_factor = if v < 1 { (((e - 1.0) as f32) as f64 * 0.06 + 1.0) as f32 } else { (1.0 / (((e - 1.0) as f32) as f64 * 0.38 + 1.0)) as f32 };
        self.ratio_slope = self.ratio_factor - 1.0;
    }

    fn set_knee(&mut self) {
        let v = self.raw[10];
        self.knee = v.signum();
        let e = (((v as f32 * 0.001).abs()) as f64 * 201f64.ln()).exp();
        if v < 1 {
            self.knee_amount = (((e - 1.0) as f32) as f64 * 0.001) as f32;
            self.knee_scale = ((self.knee_amount + 1.0) as f64).ln() as f32;
            self.knee_inverse = 1.0 / self.knee_amount;
        } else {
            self.knee_amount = (((e - 1.0) as f32) as f64 * 0.005) as f32;
            self.knee_scale = (1.0 / ((self.knee_amount + 1.0) as f64).ln()) as f32;
        }
    }

    fn set_times(&mut self) {
        let sr = self.sr;
        let la = (time_samples(self.raw[3], sr).round_ties_even() as i32).clamp(0, (self.delay.len() / 2) as i32);
        if la != self.lookahead {
            self.lookahead = la;
            self.delay.fill(0.0);
            self.delay_pos = 0;
        }
        let window = la.max(1).max(time_samples(self.raw[7], sr).round_ties_even() as i32);
        self.peak.set_size(window as usize);
        self.rms.set_size((time_samples(self.raw[14], sr).round_ties_even() as i32).max(1) as usize);
        if la < 1 {
            self.gain_stages = 0;
        } else {
            let count = self.raw[4].clamp(1, 8) as usize;
            if count != self.gain_stages {
                self.gain_stages = count;
                for s in self.gain_curve.iter_mut().take(count) {
                    s.state = 1.0;
                }
            }
            let c = ((la as f32 * 0.8) as f64) / (count as f64).sqrt();
            for s in self.gain_curve.iter_mut().take(count) {
                s.set(c, c);
            }
        }
        self.set_curves();
        self.hold_samples = self.lookahead + (sr as f64 * 1.5).round_ties_even() as i32;
    }

    fn set_curves(&mut self) {
        let sr = self.sr;
        let release = time_samples(self.raw[5], sr);
        if release <= 0.0 {
            self.release_stages = 0;
        } else {
            let count = self.raw[6].clamp(1, 8) as usize;
            if count != self.release_stages {
                self.release_stages = count;
                for s in self.release_curve.iter_mut().take(count) {
                    s.state = 0.0;
                }
            }
            let b = release * 2.0 / (count as f64).sqrt();
            for s in self.release_curve.iter_mut().take(count) {
                s.set(0.0, b);
            }
        }
        let count = self.raw[13].clamp(1, 8) as usize;
        if count != self.comp_stages {
            self.comp_stages = count;
            for s in self.comp_curve.iter_mut().take(count) {
                s.state = 0.0;
            }
        }
        let k = 1.0 / (count as f64).sqrt();
        let a = time_samples(self.raw[11], sr) * k;
        let b = time_samples(self.raw[12], sr) * 2.0 * k;
        for s in self.comp_curve.iter_mut().take(count) {
            s.set(a, b);
        }
        let gate = time_samples(self.raw[17], sr).max(1.0) * 2.0;
        self.gate_release = (LN_HUNDREDTH / gate).exp() as f32;
        self.gate_gain = 1.0;
    }

    /// One engine call on `self.work` (interleaved, in place), n ≤ ENGINE_BLOCK.
    fn run(&mut self, n: usize, side: bool) {
        // after 1.5 s of input at or below 1e-6 the input passes untouched
        let silent = self.work[..2 * n].iter().all(|x| x.abs() <= 1e-6);
        if silent {
            self.silent_for = self.silent_for.saturating_sub(n as i32);
        } else {
            self.silent_for = self.hold_samples;
        }
        if self.silent_for <= -(n as i32) {
            if self.silent_for > MIN_SILENT {
                self.reset_state();
            }
            self.silent_for = MIN_SILENT;
            return;
        }
        let io = &mut self.work;
        for i in 0..n {
            self.level[i] = io[2 * i].abs().max(io[2 * i + 1].abs());
        }
        self.peak.run(&mut self.level[..n]);
        self.gain[..n].fill(self.gain_lin);
        if self.comp_on {
            let src = if side { &self.side } else { &self.work };
            self.rms.run(&src[..2 * n], &mut self.detect[..n]);
            run_chain(&mut self.comp_curve[..self.comp_stages], &mut self.detect[..n]);
            let thr = fbits(self.comp_threshold);
            for i in 0..n {
                if fbits(self.detect[i]) > thr {
                    self.gain[i] = self.compressor_gain(self.detect[i]);
                }
            }
        }
        let io = &mut self.work;
        // look-ahead: the audio is delayed by the attack time
        if self.lookahead > 0 {
            for i in 0..n {
                std::mem::swap(&mut io[2 * i], &mut self.delay[self.delay_pos * 2]);
                std::mem::swap(&mut io[2 * i + 1], &mut self.delay[self.delay_pos * 2 + 1]);
                self.delay_pos += 1;
                if self.delay_pos >= self.lookahead as usize {
                    self.delay_pos = 0;
                }
            }
        }
        run_chain(&mut self.release_curve[..self.release_stages], &mut self.level[..n]);
        let (limit_bits, gate_bits) = (fbits(self.limit_level), fbits(self.gate_threshold));
        for i in 0..n {
            let l = self.level[i];
            let g = self.gain[i];
            let mut r = if fbits(l * g) > limit_bits { self.limit_level / l } else { g };
            if fbits(l) < gate_bits {
                r = self.gate_floor + (self.gate_gain - self.gate_floor) * self.gate_release;
            }
            self.gate_gain = r;
            self.level[i] = r;
        }
        run_chain(&mut self.gain_curve[..self.gain_stages], &mut self.level[..n]);
        for i in 0..n {
            io[2 * i] *= self.level[i];
            io[2 * i + 1] *= self.level[i];
        }
        if self.saturate {
            let (t, r, k) = (self.sat_threshold as f64, self.sat_range as f64, self.sat_scale as f64);
            let tb = fbits(self.sat_threshold);
            for x in io[..2 * n].iter_mut() {
                let a = x.abs();
                if fbits(a) <= tb {
                    continue;
                }
                let e = ((t - a as f64) * k).exp();
                let y = ((1.0 - e) * r + t) as f32;
                *x = if x.is_sign_negative() { -y } else { y };
            }
        } else {
            let c = self.ceiling;
            for x in io[..2 * n].iter_mut() {
                if x.abs() > c {
                    *x = if x.is_sign_negative() { -c } else { c };
                }
            }
        }
    }
}

impl Dsp for Clampdown {
    fn reset(&mut self, sr: f32) {
        self.sr = (sr.round() as i32).max(1);
        let max_window = self.sr as usize + 2; // the time law tops at one second
        self.peak.allocate(max_window);
        self.rms.allocate(max_window);
        self.delay = vec![0.0; max_window * 2];
        self.level = vec![0.0; ENGINE_BLOCK];
        self.gain = vec![0.0; ENGINE_BLOCK];
        self.detect = vec![0.0; ENGINE_BLOCK];
        self.work = vec![0.0; 2 * ENGINE_BLOCK];
        self.side = vec![0.0; 2 * ENGINE_BLOCK];
        self.lookahead = -1;
        self.gain_stages = 0;
        self.release_stages = 0;
        self.comp_stages = 0;
        self.configured = false;
    }

    fn latency(&self, p: &[f32]) -> usize {
        let (r, _) = lim_raw(p);
        (time_samples(r[3], self.sr).round_ties_even() as i64).clamp(0, self.sr as i64 + 2) as usize
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [l, r] = output;
        if self.work.is_empty() {
            l.copy_from_slice(&input[0][..l.len()]);
            r.copy_from_slice(&input[1][..r.len()]);
            return;
        }
        let (p, exact) = lim_raw(cx.p);
        self.set_controls(p, exact);
        let mut off = 0;
        while off < l.len() {
            let m = (l.len() - off).min(ENGINE_BLOCK);
            for i in 0..m {
                self.work[2 * i] = input[0][off + i];
                self.work[2 * i + 1] = input[1][off + i];
            }
            if let Some(k) = cx.key {
                for i in 0..m {
                    self.side[2 * i] = k[0].get(off + i).copied().unwrap_or(0.0);
                    self.side[2 * i + 1] = k[1].get(off + i).copied().unwrap_or(0.0);
                }
            }
            self.run(m, cx.key.is_some());
            for i in 0..m {
                l[off + i] = self.work[2 * i];
                r[off + i] = self.work[2 * i + 1];
            }
            off += m;
        }
    }
}

// ------------------------------------------------------------------------------ Pressbox (compressor)

const COMP_MIN: [i32; 6] = [-600, 4, -300, 0, 1, 0];
const COMP_MAX: [i32; 6] = [0, 300, 300, 4000, 4000, 7];
const COMP_DEF: [i32; 6] = [0, 10, 0, 150, 200, 0];

const COMP_P: &[ParamDesc] = &[
    text("Threshold", -600.0, 0.0, 0.0, |v| format!("{:+.1} dB", v / 10.0)),
    text("Ratio", 4.0, 300.0, 10.0, |v| format!("{:.1}:1", v / 10.0)),
    text("Gain", -300.0, 300.0, 0.0, |v| format!("{:+.1} dB", v / 10.0)),
    text("Attack", 0.0, 4000.0, 150.0, |v| format!("{:.1} ms", v / 10.0)),
    text("Release", 1.0, 4000.0, 200.0, |v| format!("{v} ms")),
    choice("Type", &["Hard", "Medium", "Vintage", "Soft", "Hard/R", "Medium/R", "Vintage/R", "Soft/R"], 0.0),
    toggle("Report look-ahead", true),
];

pub static PRESSBOX: Desc = Desc {
    id: "karvus.pressbox",
    name: "Pressbox",
    category: "Mixing",
    instrument: false,
    help: "Compressor with hard, medium, vintage and soft knees (/R: programme-dependent release) and a 64-sample look-ahead safety limiter at -0.1 dB. Its output is always 64 samples late; with Report look-ahead on, that delay is compensated. Takes a sidechain. Also plays the matching effect of imported .flp projects.",
    params: COMP_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Pressbox::default()),
};

/// FL's saved state: version (1..3), six controls, flags (bit 0: look-ahead), side input.
pub fn compressor_params(d: &[u8]) -> Option<Vec<f32>> {
    let version = i32_at(d, 0)?;
    if version >= 4 || d.len() < 28 {
        return None;
    }
    let mut p = Vec::with_capacity(7);
    for i in 0..6 {
        p.push(i32_at(d, 4 + 4 * i)?.clamp(COMP_MIN[i], COMP_MAX[i]) as f32);
    }
    let la = d.len() >= 32 && i32_at(d, 28)? & 1 != 0;
    p.push(if la { 1.0 } else { 0.0 });
    Some(p)
}

struct Pressbox {
    sr: i32,
    raw: [i32; 6],
    dirty: bool,
    vintage: bool,
    fast_attack: f32,
    fast_release: f32,
    attack: f32,
    release_fast: f32,
    release_base: f32,
    release_slow: f32,
    slope: f32,
    makeup: f32,
    ln_threshold: f32,
    knee_low: f32,
    knee_high: f32,
    knee_scale: f32,
    vintage_ceiling: f32,
    ap_coef: f32,
    ap: [f32; 4],
    follower: f32,
    smooth: f32,
    peak_hold: f32,
    release_now: f32,
    limit_gain: f32,
    limit_speed: f32,
    gain_read: f32,
    hold: i32,
    out_pos: usize,
    gain_pos: usize,
    gain_ring: [f32; 128],
    out_ring: [f32; 128],
}

impl Default for Pressbox {
    fn default() -> Self {
        let mut c = Self {
            sr: 44100,
            raw: COMP_DEF,
            dirty: true,
            vintage: false,
            fast_attack: 0.0,
            fast_release: 0.0,
            attack: 0.0,
            release_fast: 0.0,
            release_base: 0.0,
            release_slow: 0.0,
            slope: 0.0,
            makeup: 1.0,
            ln_threshold: 0.0,
            knee_low: 0.0,
            knee_high: 0.0,
            knee_scale: 0.0,
            vintage_ceiling: 0.0,
            ap_coef: 0.0,
            ap: [0.0; 4],
            follower: 0.0,
            smooth: 1.0,
            peak_hold: 1.0,
            release_now: 0.5,
            limit_gain: 1.0,
            limit_speed: 0.01,
            gain_read: 1.0,
            hold: 0,
            out_pos: 0,
            gain_pos: 0,
            gain_ring: [1.0; 128],
            out_ring: [0.0; 128],
        };
        c.clear();
        c
    }
}

impl Pressbox {
    fn clear(&mut self) {
        self.out_pos = 0;
        self.gain_pos = 0;
        self.release_now = 0.5;
        self.gain_read = 1.0;
        self.follower = 0.0;
        self.smooth = 1.0;
        self.limit_gain = 1.0;
        self.hold = 0;
        self.gain_ring = [1.0; 128];
        self.out_ring = [0.0; 128];
        self.ap = [1e-30; 4];
        self.dirty = true;
    }

    /// 0.1^(1 / (ms · rate / 1000)).
    fn coef(&self, ms: f32) -> f32 {
        if ms == 0.0 {
            return 0.0;
        }
        let t = 1.0 / (ms * self.sr as f32 / 1000.0);
        0.1f64.powf(t as f64) as f32
    }

    fn setup(&mut self) {
        const KNEE_DB: [i32; 4] = [0, 6, 7, 15];
        let [thr, ratio, gain, att, rel, ty] = self.raw;
        self.peak_hold = 1.0;
        self.fast_attack = self.coef(0.01);
        self.fast_release = self.coef(1.0);
        self.attack = self.coef((att as f64 / 10.0) as f32);
        let t3 = (ty & 3) as usize;
        self.vintage = t3 == 2;
        self.release_fast = if ty >= 4 { self.coef((rel as f64 * 0.1) as f32) } else { self.coef(rel as f32) };
        self.release_base = self.coef(rel as f32);
        self.release_slow = self.coef(rel as f32);
        let threshold = 10f64.powf(thr as f64 / 200.0) as f32;
        self.slope = (ratio as f64 / 10.0) as f32;
        self.makeup = 10f64.powf(gain as f64 / 200.0) as f32;
        let knee_lin = 10f64.powf(-KNEE_DB[t3] as f64 / 20.0) as f32;
        self.slope = (1.0 / self.slope as f64 + -1.0) as f32;
        self.ln_threshold = (threshold as f64).ln() as f32;
        self.knee_low = ((threshold * knee_lin) as f64).ln() as f32;
        self.knee_high = ((threshold / knee_lin) as f64).ln() as f32;
        self.knee_scale = (0.5 / (self.knee_high - self.knee_low) as f64) as f32;
        if self.vintage {
            self.knee_high = (self.ln_threshold as f64 + (ratio as f64 / 10.0).powf(0.25) * 1.25) as f32;
            self.knee_scale = (0.5 / (self.knee_high - self.knee_low) as f64) as f32;
            self.vintage_ceiling = (((self.knee_high - self.ln_threshold) * self.slope) as f64).exp() as f32;
            self.knee_high = ((self.knee_high as f64).exp() / knee_lin as f64).ln() as f32;
            self.slope = ((self.vintage_ceiling as f64).ln() / (self.knee_high - self.ln_threshold) as f64) as f32;
        }
        self.limit_gain = 1.0;
        self.hold = 0;
        self.limit_speed = 0.01;
        let t = (9.42477796076938 / self.sr as f64).tan() as f32; // 1st-order all-pass at 1.5 Hz
        self.ap_coef = ((t as f64 - 1.0) / (t as f64 + 1.0)) as f32;
        self.dirty = false;
    }

    fn frame(&mut self, xl: f32, xr: f32, side: Option<(f32, f32)>) -> (f32, f32) {
        let inv = (1.0 / (self.knee_high - self.knee_low) as f64) as f32;
        let vintage_top = (self.knee_high - self.ln_threshold) * self.slope;
        let mix_k = (self.ln_threshold - self.knee_low).min(1.0);
        let xl = (xl as f64 + 1e-30) as f32;
        let xr = (xr as f64 + 1e-30) as f32;
        self.ap[0] = (xl - self.ap[0]) * self.ap_coef + self.ap[1];
        self.ap[1] = xl;
        let hl = ((xl - self.ap[0]) as f64 * 0.5) as f32;
        self.ap[2] = (xr - self.ap[2]) * self.ap_coef + self.ap[3];
        self.ap[3] = xr;
        let hr = ((xr - self.ap[2]) as f64 * 0.5) as f32;
        let (a, b) = match side {
            Some((a, b)) => ((a as f64 + 1e-30) as f32, (b as f64 + 1e-30) as f32),
            None => (hl, hr),
        };
        let (a, b) = (a.abs(), b.abs());
        let m = (if b > a { b } else { a } as f64 + 1e-30) as f32;
        self.follower = m + (self.follower - m) * if m > self.follower { self.fast_attack } else { self.fast_release };
        let mut g = 1.0f32;
        let l = (self.follower as f64).ln() as f32;
        if l >= self.knee_low {
            if self.vintage {
                if l >= self.knee_high {
                    g = self.vintage_ceiling;
                } else {
                    let u = (l - self.knee_low) * inv;
                    let t = ((u * u) as f64 * (3.0 - u as f64 * 2.0)) as f32;
                    let w = u + (t - u) * mix_k;
                    g = ((vintage_top * w) as f64).exp() as f32;
                }
            } else if l >= self.knee_high {
                g = (((l - self.ln_threshold) * self.slope) as f64).exp() as f32;
            } else {
                let dd = l - self.knee_low;
                g = ((self.slope * dd * dd * self.knee_scale) as f64).exp() as f32;
            }
        }
        g = g + (self.smooth - g) * if g > self.smooth { self.release_now } else { self.attack };
        self.smooth = g;
        self.peak_hold = g + (self.peak_hold - g) * self.release_slow;
        if g > self.peak_hold {
            self.peak_hold = g;
        }
        let mut r = self.peak_hold - g;
        if self.vintage {
            r = ((0.707 - g as f64) * 1.414) as f32;
        }
        self.release_now = (self.release_base + (self.release_fast - self.release_base) * r).max(0.0);
        g *= self.makeup;
        let (ol, or) = (hl * g, hr * g);
        let mx = ol.abs().max(or.abs());
        if mx as f64 > 1.0 {
            let lg = (0.9885531 / mx as f64) as f32;
            if self.limit_gain > lg {
                self.limit_gain = lg;
                let from = self.gain_read;
                if self.hold < 1 {
                    self.gain_ring = [self.gain_read; 128];
                }
                self.hold = 64;
                self.limit_speed = 0.0;
                for j in 0..128 {
                    let idx = (self.gain_pos + j) % 128;
                    let w = (((j + 1) as f64 / 64.0) as f32).min(1.0);
                    self.gain_read = from + (lg - from) * w * w * (3.0 - w * 2.0);
                    if self.gain_ring[idx] > self.gain_read {
                        self.gain_ring[idx] = self.gain_read;
                    }
                }
            } else if self.hold <= 0 {
                self.limit_speed = (self.limit_speed as f64 + (0.09 - self.limit_speed as f64) * 5e-05) as f32;
                self.limit_gain += (lg - self.limit_gain) * self.limit_speed;
            }
        } else if self.hold <= 0 {
            self.limit_speed = (self.limit_speed as f64 + (0.09 - self.limit_speed as f64) * 5e-05) as f32;
            self.limit_gain = (self.limit_gain as f64 + (1.0 - self.limit_gain as f64) * self.limit_speed as f64) as f32;
        }
        if self.hold > 0 {
            self.hold -= 1;
        }
        self.gain_read = self.gain_ring[self.gain_pos];
        self.gain_ring[self.gain_pos] = self.limit_gain;
        let out = (self.out_ring[self.out_pos] * self.gain_read, self.out_ring[self.out_pos + 1] * self.gain_read);
        self.out_ring[self.out_pos] = ol;
        self.out_ring[self.out_pos + 1] = or;
        self.out_pos += 2;
        if self.out_pos >= 128 {
            self.out_pos = 0;
        }
        self.gain_pos += 1;
        if self.gain_pos >= 128 {
            self.gain_pos = 0;
        }
        out
    }
}

impl Dsp for Pressbox {
    fn reset(&mut self, sr: f32) {
        self.sr = (sr.round() as i32).max(1);
        self.clear();
    }

    fn latency(&self, p: &[f32]) -> usize {
        // always 64 frames late; reported (and so compensated) only with the look-ahead option, as in FL
        if p.get(6).copied().unwrap_or(1.0) >= 0.5 {
            64
        } else {
            0
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let mut p = [0i32; 6];
        for (i, v) in p.iter_mut().enumerate() {
            *v = (cx.p[i].round() as i32).clamp(COMP_MIN[i], COMP_MAX[i]);
        }
        if p != self.raw {
            self.raw = p;
            self.dirty = true;
        }
        if self.dirty {
            self.setup();
        }
        let [l, r] = output;
        for i in 0..l.len() {
            let side = cx.key.map(|k| (k[0].get(i).copied().unwrap_or(0.0), k[1].get(i).copied().unwrap_or(0.0)));
            (l[i], r[i]) = self.frame(input[0][i], input[1][i], side);
        }
    }
}
