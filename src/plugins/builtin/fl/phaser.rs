// SPDX-License-Identifier: AGPL-3.0-or-later
//! Orbit: a phaser compatible with FL Studio's Fruity Phaser. Ported from LYNX SHARE
//! (src/core/FruityPhaser.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), an exact
//! clean-room rebuild.

use super::{i32_at, ENGINE_BLOCK};
use crate::dsp::effects::{choice, text, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;
use std::sync::OnceLock;

const MAX_STAGES: usize = 23;
const RAW_MAX: [i32; 9] = [5000, 1000, 1000, 1024, 1024, 22, 1000, 1024, 5000];

fn pct(v: f32, of: f32) -> String {
    format!("{}%", (100.0 * v / of).round() as i32)
}

/// The LFO rate in Hz of a sweep control (0..1) in the small or large range.
fn sweep_hz(sweep: f32, large: bool) -> f32 {
    let (a, b) = (((sweep * 4.0) as f64).exp(), 4f64.exp());
    (((a - 1.0) / (b - 1.0)) * if large { 10.0 } else { 2.0 }) as f32
}

const P: &[ParamDesc] = &[
    text("Sweep", 0.0, 5000.0, 2500.0, |v| format!("{:.3} Hz", sweep_hz(v / 5000.0, false))),
    text("Min depth", 0.0, 1000.0, 100.0, |v| pct(v, 1000.0)),
    text("Max depth", 0.0, 1000.0, 800.0, |v| pct(v, 1000.0)),
    choice("Sweep range", &["Small (x1)", "Large (x5)"], 0.0),
    text("Stereo", 0.0, 1024.0, 512.0, |v| format!("{:.0}°", v / 1024.0 * 180.0)),
    text("Stages", 0.0, 22.0, 7.0, |v| format!("{}", (v as i32 + 1).clamp(3, MAX_STAGES as i32))),
    text("Feedback", 0.0, 1000.0, 400.0, |v| pct(v, 1000.0)),
    text("Dry / wet", 0.0, 1024.0, 512.0, |v| format!("{}% wet", 100 - (v / 1024.0 * 100.0).round() as i32)),
    text("Out gain", 0.0, 5000.0, 4000.0, |v| {
        let g = v as f64 / 5000.0 * 2.0;
        if g <= 0.0 {
            "-inf dB".into()
        } else {
            format!("{:+.1} dB", 20.0 * g.log10())
        }
    }),
];

pub static ORBIT: Desc = Desc {
    id: "karvus.orbit",
    name: "Orbit",
    category: "Modulation",
    instrument: false,
    help: "Phaser with up to 23 all-pass stages, a sine sweep between a min and max depth, stereo phase offset and feedback. Also plays the matching effect of imported .flp projects.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Orbit::default()),
};

/// FL's saved state: i32 version (< 2), then nine i32 in control order. The sweep range is
/// saved as 0..1024 (> 512 = large); here it is a choice.
pub fn phaser_params(d: &[u8]) -> Option<Vec<f32>> {
    if i32_at(d, 0)? >= 2 {
        return None;
    }
    let mut p = Vec::with_capacity(9);
    for i in 0..9 {
        let v = i32_at(d, 4 + 4 * i)?.clamp(0, RAW_MAX[i]);
        p.push(if i == 3 { (v as f64 / 1024.0 > 0.5) as i32 as f32 } else { v as f32 });
    }
    Some(p)
}

struct Tables {
    sine: [f32; 4096],
    slope: [f32; 4096],
    frac: [f32; 4096],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Box<Tables>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new(Tables { sine: [0.0; 4096], slope: [0.0; 4096], frac: [0.0; 4096] });
        for i in 0..4096 {
            t.frac[i] = (i as f64 / 4096.0) as f32;
            t.sine[i] = ((((i as f64 / 4096.0) * 6.283185307).sin() + 1.0) * 0.5) as f32;
        }
        for i in 0..4095 {
            t.slope[i] = t.sine[i + 1] - t.sine[i];
        }
        t.slope[4095] = t.sine[0] - t.sine[4095];
        t
    })
}

fn lfo(t: &Tables, phase: i32) -> f32 {
    let u = phase as u32;
    let k = ((u >> 12) & 4095) as usize;
    t.sine[k] + t.frac[(u & 4095) as usize] * t.slope[k]
}

#[derive(Default)]
struct Orbit {
    raw: [i32; 9],
    v: [f32; 9],
    rate: f32,
    scale: f32,
    stages: usize,
    out_l: [f32; MAX_STAGES],
    in_l: [f32; MAX_STAGES],
    out_r: [f32; MAX_STAGES],
    in_r: [f32; MAX_STAGES],
    last_l: f32,
    last_r: f32,
    phase_l: i32,
    phase_r: i32,
    loaded: bool,
}

/// A cascade of first-order all-passes y = c·(x - y₁) + x₁.
fn chain(out: &mut [f32; MAX_STAGES], in0: &mut [f32; MAX_STAGES], stages: usize, x: f32, c: f32) {
    let mut prev = out[0];
    out[0] = c * (x - out[0]) + in0[0];
    in0[0] = x;
    for k in 1..stages {
        let old = out[k];
        out[k] = c * (out[k - 1] - old) + prev;
        prev = old;
    }
}

impl Orbit {
    fn stereo_offset(&self) -> i32 {
        (self.v[4] as f64 * 8388608.0).round_ties_even() as i64 as i32
    }

    /// FL's control change; the sweep range arrives as its raw 0..1024 value.
    fn set_param(&mut self, i: usize, value: i32) {
        self.raw[i] = value;
        self.v[i] = (value as f64 * (1.0 / RAW_MAX[i] as f64)).clamp(0.0, 1.0) as f32;
        match i {
            0 => self.rate = sweep_hz(self.v[0], self.v[3] as f64 > 0.5),
            3 => self.set_param(0, self.raw[0]),
            5 => self.stages = (value + 1).clamp(3, MAX_STAGES as i32) as usize,
            _ => {}
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let t = tables();
        let fb = (self.v[6] as f64 * 0.99) as f32;
        let gain = (self.v[8] as f64 * 2.0 * ((1.0 - self.v[6] * self.v[6]) as f64).sqrt()) as f32;
        let (min_depth, range, dry_wet) = (self.v[1], self.v[2] - self.v[1], self.v[7]);
        let inc = ((self.rate * self.scale) as f64).round_ties_even() as i64 as i32;
        // each render call re-aligns the right LFO to the left one
        self.phase_r = self.phase_l.wrapping_add(self.stereo_offset());
        let n = self.stages;
        for i in 0..l.len() {
            let (xl, xr) = (l[i], r[i]);
            let cl = -min_depth - lfo(t, self.phase_l) * range;
            self.phase_l = self.phase_l.wrapping_add(inc);
            let cr = -min_depth - lfo(t, self.phase_r) * range;
            self.phase_r = self.phase_r.wrapping_add(inc);
            chain(&mut self.out_l, &mut self.in_l, n, xl + self.last_l * fb, cl);
            chain(&mut self.out_r, &mut self.in_r, n, xr + self.last_r * fb, cr);
            self.last_l = self.out_l[n - 1];
            self.last_r = self.out_r[n - 1];
            l[i] = (dry_wet * (xl - self.last_l) + self.last_l) * gain;
            r[i] = (dry_wet * (xr - self.last_r) + self.last_r) * gain;
        }
    }
}

impl Dsp for Orbit {
    fn reset(&mut self, sr: f32) {
        tables();
        self.scale = ((4096.0 / (sr.round().max(1.0)) as f64) * 4096.0) as f32;
        if !self.loaded {
            self.stages = 8;
        }
        self.out_l = [0.0; MAX_STAGES];
        self.in_l = [0.0; MAX_STAGES];
        self.out_r = [0.0; MAX_STAGES];
        self.in_r = [0.0; MAX_STAGES];
        self.last_l = 0.0;
        self.last_r = 0.0;
        self.phase_l = 0;
        self.phase_r = self.stereo_offset();
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        for i in 0..9 {
            let mut r = cx.p[i].round() as i32;
            if i == 3 {
                r = if r > 0 { 1024 } else { 0 };
            }
            if !self.loaded || r != self.raw[i] {
                self.set_param(i, r);
            }
        }
        if !self.loaded {
            self.loaded = true;
            self.phase_r = self.phase_l.wrapping_add(self.stereo_offset());
        }
        let [l, r] = output;
        l.copy_from_slice(&input[0][..l.len()]);
        r.copy_from_slice(&input[1][..r.len()]);
        for (lc, rc) in l.chunks_mut(ENGINE_BLOCK).zip(r.chunks_mut(ENGINE_BLOCK)) {
            self.render(lc, rc);
        }
    }
}
