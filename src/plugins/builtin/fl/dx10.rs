// SPDX-License-Identifier: AGPL-3.0-or-later
//! Ferro: a two-modulator FM synth compatible with FL Studio's (Fruity) DX10. Ported from LYNX
//! SHARE (src/core/Dx10.cpp, presets from src/core/Dx10Bank.cpp, AGPL-3.0-or-later, © the LYNX
//! SHARE authors), a clean-room rebuild. Per voice a phase accumulator (period 2) is pushed by
//! the carrier step plus two sine modulators in parallel, whose levels glide from Init to
//! Sustain (and to 0 after the release); the phase is folded into ±1, shaped by the Waveform
//! polynomial and mixed with the Mod thru share of modulator 1, under an attack / decay /
//! release amplitude envelope. A shared vibrato oscillator (Vibrato, mod wheel) steps every
//! 100 samples. Then FL's channel voice processor (`voice.rs`): envelopes / LFOs on pan,
//! volume, cutoff, resonance and pitch (never released, as in FL), the channel filter, the pan
//! law and the end fade. Pitch bend is ±2 semitones. Not ported: the max polyphony setting
//! and FL's channel portamento.

use super::voice::{self, Proc, Settings, Ticks, ENV_P, SNAPSHOT};
use crate::dsp::effects::{text, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};

const OWN: usize = 22;
const MAX_VOICES: usize = 256;
const BLOCK: usize = 512;

fn pos(v: f32) -> f32 {
    v / 65536.0
}

fn pct(v: f32) -> String {
    format!("{}%", (pos(v) * 100.0).round() as i32)
}

fn coarse_text(v: f32) -> String {
    let p = pos(v) as f64;
    format!("×{}", (p * 40.1 * p).floor() as i32)
}

fn fine_value(p: f64) -> f32 {
    if p >= 0.5 {
        match (p * 8.9).round_ties_even() as i64 {
            4 => 0.25,
            5 => 0.333_333_34,
            6 => 0.5,
            7 => 0.666_666_7,
            _ => 0.75,
        }
    } else {
        (p * 0.2 * p) as f32
    }
}

fn fine_text(v: f32) -> String {
    format!("+{:.3}", fine_value(pos(v) as f64))
}

const NAMES: [&str; OWN] = [
    "Amp attack", "Amp decay", "Amp release", "Mod 1 coarse", "Mod 1 fine", "Mod 1 init", "Mod 1 time", "Mod 1 sustain", "Mod 1 release", "Mod 1 velocity", "Vibrato",
    "Waveform", "Mod thru", "LFO rate", "Mod 2 coarse", "Mod 2 fine", "Mod 2 init", "Mod 2 time", "Mod 2 sustain", "Mod 2 release", "Mod 2 velocity", "Octave",
];

/// LYNX's "Init FM" patch (FL's own default patch isn't documented), raw knob values.
const DEFAULTS: [f32; OWN] = [
    0.0, 42598.0, 29491.0, 12452.0, 0.0, 19661.0, 36045.0, 9830.0, 32768.0, 32768.0, 0.0, 0.0, 0.0, 26214.0, 12452.0, 0.0, 0.0, 32768.0, 0.0, 32768.0, 32768.0, 0.0,
];

const fn own_params() -> [ParamDesc; OWN] {
    let mut out = [text("", 0.0, 65536.0, 0.0, pct); OWN];
    let mut i = 0;
    while i < OWN {
        out[i] = match i {
            3 | 14 => text(NAMES[i], 0.0, 65536.0, DEFAULTS[i], coarse_text),
            4 | 15 => text(NAMES[i], 0.0, 65536.0, DEFAULTS[i], fine_text),
            21 => text(NAMES[i], -3.0, 3.0, 0.0, |v| format!("{:+} oct", v.round() as i32)),
            _ => text(NAMES[i], 0.0, 65536.0, DEFAULTS[i], pct),
        };
        i += 1;
    }
    out
}

static P: [ParamDesc; OWN + ENV_P.len()] = voice::env_params(own_params());

pub static FERRO: Desc = Desc {
    id: "karvus.ferro",
    name: "Ferro",
    category: "Synth",
    instrument: true,
    help: "FM synth: a carrier with two sine modulators (coarse ratio, fine, init level gliding to sustain over time, release, velocity), an amplitude envelope, Waveform and Mod thru for brightness, vibrato on the mod wheel, plus a volume envelope and a channel filter. Also plays the matching instrument of imported .flp projects, with their envelopes and LFOs.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Ferro::new()),
};

/// FL's saved DX10 state: a version below 3, the 22 knobs and, when 364 more bytes follow at
/// offset 96, the channel snapshot.
pub fn parse(d: &[u8]) -> Option<([f32; OWN], Option<[u8; SNAPSHOT]>)> {
    if d.len() < 4 + 4 * OWN {
        return None;
    }
    let version = super::i32_at(d, 0)?;
    if version == 0x7fff_ffff || version >= 3 {
        return None;
    }
    let mut out = [0.0f32; OWN];
    for (i, o) in out.iter_mut().enumerate() {
        let v = super::i32_at(d, 4 + 4 * i)?;
        *o = if i == 21 { v.clamp(-3, 3) } else { v.clamp(0, 65536) } as f32;
    }
    let snap = (d.len() >= 96 + SNAPSHOT).then(|| d[96..96 + SNAPSHOT].try_into().unwrap());
    Some((out, snap))
}

/// The device for an imported DX10 channel: parameters and the snapshot (data block). A
/// state without its own snapshot takes the channel's envelopes and filter.
pub fn from_channel(state: &[u8], envelopes: &[Vec<u8>], filter: Option<(i32, i32, i32)>, ppq: i32) -> Option<(Vec<f32>, Vec<u8>)> {
    let (own, snap) = parse(state)?;
    let snap = snap.unwrap_or_else(|| voice::channel_snapshot(envelopes, filter));
    let mut p = own.to_vec();
    p.extend(voice::knobs_of(&snap, ppq.clamp(24, 960)));
    Some((p, snap.to_vec()))
}

/// LYNX's own patches (clean-room, no FL preset), as (name, knob values by parameter name).
pub fn presets() -> Vec<(&'static str, Vec<(&'static str, f32)>)> {
    let coarse = |n: i32| if n <= 0 { 0.05f32 } else { ((n as f64 + 0.5) / 40.1).sqrt() as f32 };
    let (third, half, two_thirds, three_quarters) = (0.57f32, 0.68f32, 0.79f32, 0.9f32);
    // knob positions 0..1 over the LYNX bank's base patch; octave as itself
    let base: [f32; OWN] = [0.0, 0.65, 0.45, 0.19, 0.0, 0.4, 0.55, 0.2, 0.5, 0.5, 0.0, 0.0, 0.0, 0.4, 0.19, 0.0, 0.0, 0.5, 0.0, 0.5, 0.5, 0.0];
    let make = |name: &'static str, set: &[(usize, f32)]| {
        let mut v = base;
        for &(i, x) in set {
            v[i] = x;
        }
        let vals = (0..OWN).map(|i| (NAMES[i], if i == 21 { v[i] } else { (v[i].clamp(0.0, 1.0) * 65536.0).round() })).collect();
        (name, vals)
    };
    vec![
        make("Init FM", &[(5, 0.3), (7, 0.15)]),
        make("Tine E-Piano", &[(1, 0.72), (2, 0.5), (3, coarse(1)), (5, 0.5), (6, 0.62), (7, 0.12), (9, 0.7), (14, coarse(14)), (16, 0.22), (17, 0.42), (18, 0.0), (20, 0.6), (10, 0.15)]),
        make("Soft Clav", &[(1, 0.6), (2, 0.42), (3, coarse(2)), (5, 0.45), (6, 0.5), (7, 0.3), (9, 0.6), (14, coarse(1)), (15, 0.03), (16, 0.2), (17, 0.55), (18, 0.15)]),
        make("FM Organ", &[(0, 0.05), (1, 1.0), (2, 0.3), (3, coarse(2)), (5, 0.18), (6, 0.4), (7, 0.18), (9, 0.1), (14, coarse(3)), (16, 0.12), (17, 0.4), (18, 0.12), (10, 0.22), (13, 0.55)]),
        make("Punch FM Bass", &[(1, 0.55), (2, 0.25), (3, coarse(1)), (5, 0.62), (6, 0.45), (7, 0.28), (9, 0.5), (21, -1.0)]),
        make("Solid Sub FM", &[(1, 1.0), (2, 0.25), (3, coarse(1)), (5, 0.42), (6, 0.35), (7, 0.4), (9, 0.3), (11, 0.25), (21, -1.0)]),
        make("Slap Bass", &[(1, 0.5), (2, 0.22), (3, coarse(3)), (4, 0.04), (5, 0.55), (6, 0.38), (7, 0.08), (9, 0.7), (21, -1.0)]),
        make("Crystal Bell", &[(1, 0.88), (2, 0.72), (3, coarse(3)), (4, half), (5, 0.55), (6, 0.78), (7, 0.08), (9, 0.5), (14, coarse(7)), (16, 0.18), (17, 0.6), (18, 0.0)]),
        make("Marimba", &[(1, 0.45), (2, 0.35), (3, coarse(4)), (5, 0.38), (6, 0.35), (7, 0.0), (9, 0.6), (14, coarse(1)), (16, 0.15), (17, 0.3)]),
        make("Glass Pluck", &[(1, 0.5), (2, 0.4), (3, coarse(2)), (4, third), (5, 0.35), (6, 0.5), (7, 0.05), (9, 0.6), (12, 0.3)]),
        make("FM Brass", &[(0, 0.32), (1, 1.0), (2, 0.38), (3, coarse(1)), (5, 0.12), (6, 0.42), (7, 0.45), (9, 0.45), (10, 0.2), (13, 0.5)]),
        make("Reedy Lead", &[(1, 1.0), (2, 0.4), (3, coarse(1)), (4, 0.05), (5, 0.3), (6, 0.4), (7, 0.35), (9, 0.4), (11, 0.35), (10, 0.3), (13, 0.5)]),
        make("Warm FM Pad", &[(0, 0.55), (1, 1.0), (2, 0.7), (3, coarse(1)), (4, 0.06), (5, 0.08), (6, 0.75), (7, 0.25), (9, 0.2), (14, coarse(2)), (15, 0.05), (16, 0.0), (17, 0.8), (18, 0.12), (10, 0.12), (13, 0.3)]),
        make("Metal Haze", &[(0, 0.45), (1, 1.0), (2, 0.75), (3, coarse(5)), (4, two_thirds), (5, 0.0), (6, 0.85), (7, 0.3), (9, 0.1), (12, 0.25)]),
        make("Laser Drop", &[(1, 0.8), (2, 0.6), (3, coarse(11)), (4, three_quarters), (5, 0.8), (6, 0.85), (7, 0.0), (9, 0.3), (10, 0.6), (13, 0.75)]),
    ]
}

#[derive(Clone, Copy, Default)]
struct Voice {
    fpitch: f32,
    fpitch_base: f32,
    fvol: f32,
    cur_pitch: f32,
    phi: f32,
    d_: f32,
    vibofs: f32,
    l1: f32,
    t1: f32,
    c1: f32,
    k1: f32,
    l2: f32,
    t2: f32,
    c2: f32,
    k2: f32,
    ph1: u32,
    inc1: u32,
    ph2: u32,
    inc2: u32,
    target: f32,
    g: f32,
    a: f32,
    env: f32,
    d: f32,
    cnt: i32,
    key: u8,
    ended: bool,
    released: bool,
    serial: u64,
    proc: Proc,
}

fn round_even(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// The derived knob values (FL's FUN_00735760 law).
#[derive(Clone, Copy, Default)]
struct Knobs {
    d0: f32,
    ratio1: f32,
    init1: f32,
    sus1: f32,
    vel1: f32,
    ratio2: f32,
    init2: f32,
    sus2: f32,
    vel2: f32,
    vib: f32,
    att: f32,
    dec: f32,
    rel: f32,
    time1: f32,
    mrel1: f32,
    time2: f32,
    mrel2: f32,
    rich: f32,
    thru: f32,
    lfo_rate: f32,
    waveform: f32,
}

impl Knobs {
    fn new(raw: &[i32; OWN], fs: i32) -> Self {
        let pf = |i: usize| -> f32 {
            let (lo, hi) = if i == 21 { (-3, 3) } else { (0, 65536) };
            (raw[i] - lo) as f32 / (hi - lo) as f32
        };
        let p = |i: usize| pf(i) as f64;
        let inv = (1.0 / fs as f64) as f32;
        let r44 = (44100.0 / fs as f64) as f32;
        let oct = (p(21) * 6.9).floor();
        let coarse = |i: usize| (p(i) * 40.1 * p(i)).floor() as f32;
        let fine = |i: usize| fine_value(p(i));
        let ninv = -(inv as f64);
        Self {
            d0: (inv as f64 * 8.175798915644 * 2f64.powf(oct - 2.0)) as f32,
            ratio1: (coarse(3) + fine(4)) * 1073741824.0,
            init1: (r44 as f64 * 0.0002 * p(5) * p(5)) as f32,
            sus1: (r44 as f64 * 0.0002 * p(7) * p(7)) as f32,
            vel1: pf(9),
            ratio2: (coarse(14) + fine(15)) * 1073741824.0,
            init2: (r44 as f64 * 0.0002 * p(16) * p(16)) as f32,
            sus2: (r44 as f64 * 0.0002 * p(18) * p(18)) as f32,
            vel2: pf(20),
            vib: (p(10) * 0.001 * p(10)) as f32,
            att: (1.0 - (ninv * (8.0 - p(0) * 8.0).exp()).exp()) as f32,
            dec: if p(1) > 0.98 { 1.0 } else { (ninv * (5.0 - p(1) * 8.0).exp()).exp() as f32 },
            rel: (ninv * (5.0 - p(2) * 5.0).exp()).exp() as f32,
            time1: (1.0 - (ninv * (6.0 - p(6) * 7.0).exp()).exp()) as f32,
            mrel1: (1.0 - (ninv * (5.0 - p(8) * 8.0).exp()).exp()) as f32,
            time2: (1.0 - (ninv * (6.0 - p(17) * 7.0).exp()).exp()) as f32,
            mrel2: (1.0 - (ninv * (5.0 - p(19) * 8.0).exp()).exp()) as f32,
            rich: (0.5 - p(11) * 3.0 * p(11)) as f32,
            thru: (p(12) * 0.25 * p(12)) as f32,
            lfo_rate: (inv as f64 * 15707.499999999998 * p(13) * p(13)) as f32,
            waveform: pf(11),
        }
    }
}

struct Ferro {
    k: Knobs,
    fs: i32,
    sr: f64,
    settings: Settings,
    snap: [u8; SNAPSHOT],
    data: [u8; SNAPSHOT],
    ppq: i32,
    tempo: f64,
    last: Vec<f32>,
    voices: Box<[Voice; MAX_VOICES]>,
    used: Box<[bool; MAX_VOICES]>,
    order: Box<[usize; MAX_VOICES]>,
    count: usize,
    serials: u64,
    lfo_s: f32,
    lfo_c: f32,
    mod_wheel: f32,
    bend: f32,
    listed: bool,
    ticks: Ticks,
    mono: Vec<f32>,
    buf_a: Vec<f32>,
    buf_b: Vec<f32>,
}

impl Ferro {
    fn new() -> Self {
        voice::warm();
        let mut t = Self {
            k: Knobs::default(),
            fs: 44100,
            sr: 44100.0,
            settings: Settings::default(),
            snap: voice::default_snapshot(),
            data: voice::default_snapshot(),
            ppq: 96,
            tempo: 0.0,
            last: vec![f32::NAN; P.len()],
            voices: Box::new([Voice::default(); MAX_VOICES]),
            used: Box::new([false; MAX_VOICES]),
            order: Box::new([0; MAX_VOICES]),
            count: 0,
            serials: 0,
            lfo_s: 0.0,
            lfo_c: 1.0,
            mod_wheel: 0.0,
            bend: 1.0,
            listed: false,
            ticks: Ticks::default(),
            mono: vec![0.0; BLOCK],
            buf_a: vec![0.0; 2 * BLOCK],
            buf_b: vec![0.0; 2 * BLOCK],
        };
        t.reset(44100.0);
        t
    }

    fn update(&mut self, p: &[f32]) {
        let raw: [i32; OWN] = std::array::from_fn(|i| p[i].round() as i32);
        self.k = Knobs::new(&raw, self.fs);
        self.snap = self.data;
        self.ppq = voice::apply_knobs(&mut self.snap, &p[OWN..]);
    }

    /// Unordered list: the last voice takes the removed one's place.
    fn remove_at(&mut self, i: usize) {
        if i < self.count {
            self.used[self.order[i]] = false;
            self.order[i] = self.order[self.count - 1];
            self.count -= 1;
        }
    }

    fn oldest(&self) -> usize {
        (0..self.count).min_by_key(|&i| self.voices[self.order[i]].serial).unwrap_or(0)
    }

    fn trigger(&mut self, key: u8, init_vol: f32, final_pitch: f32) {
        if self.count >= MAX_VOICES {
            let o = self.oldest();
            self.remove_at(o);
        }
        let slot = (0..MAX_VOICES).find(|&s| !self.used[s]).unwrap_or(0);
        self.used[slot] = true;
        self.serials += 1;
        let k = self.k;
        let mut v = Voice { key, serial: self.serials, fpitch: final_pitch, fpitch_base: final_pitch, cur_pitch: final_pitch, fvol: init_vol, k1: 1.0, k2: 1.0, ..Default::default() };
        let kc = round_even(final_pitch as f64);
        let q = kc / 100;
        let frac = (kc - 100 * q) as f32 * 0.01;
        let note = (((final_pitch * 0.01 - frac) + 60.0) as i32).clamp(0, 127);
        let mut x = init_vol * 10.0;
        let lim = 20.551_182_f32;
        if x > lim {
            x = lim;
        }
        let (a, b) = (((x + 1.0) as f64).ln(), ((lim + 1.0) as f64).ln());
        let vel = round_even((((a / b) as f32) * 127.0) as f64).clamp(0, 1270) as f32;
        let mut ratio = (((note as f32 + frac) as f64) * 0.05776226505).exp() as f32;
        v.d_ = k.d0 * self.bend * ratio;
        if ratio as f64 > 50.0 {
            ratio = 50.0;
        }
        let l1 = (ratio as f64 * ((k.vel1 * (vel - 64.0)) as f64 + 64.0)) as f32;
        v.l1 = k.init1 * l1;
        v.t1 = k.sus1 * l1;
        v.c1 = k.time1;
        v.inc1 = round_even((k.ratio1 * v.d_) as f64) as u32;
        let l2 = (ratio as f64 * ((k.vel2 * (vel - 64.0)) as f64 + 64.0)) as f32;
        v.l2 = k.init2 * l2;
        v.t2 = k.sus2 * l2;
        v.c2 = k.time2;
        v.inc2 = round_even((k.ratio2 * v.d_) as f64) as u32;
        v.target = ((1.5 - k.waveform as f64) * 0.003_500_000_108_033_418_7 * (vel + 10.0) as f64) as f32;
        v.g = (1.2 / v.target as f64) as f32;
        v.a = k.att;
        v.env = 0.0;
        v.d = k.dec;
        v.proc.init(&self.settings);
        self.voices[slot] = v;
        self.order[self.count] = slot;
        self.count += 1;
    }

    /// The amplitude and modulator levels go to their release (the articulators keep going).
    fn release(&mut self, slot: usize) {
        let k = self.k;
        let v = &mut self.voices[slot];
        v.released = true;
        v.d = k.rel;
        v.target = v.env;
        v.a = 1.0;
        v.t1 = 0.0;
        v.c1 = k.mrel1;
        v.t2 = 0.0;
        v.c2 = k.mrel2;
    }

    fn repitch(&mut self, slot: usize) {
        let (k, bend) = (self.k, self.bend);
        let v = &mut self.voices[slot];
        let kc = round_even(v.cur_pitch as f64);
        let q = kc / 100;
        let note = (q + 60).clamp(0, 127) as i32;
        let frac = ((kc - 100 * q) as f64 / 100.0) as f32;
        let r = (((note as f32 + frac) as f64) * 0.05776226505).exp() as f32;
        v.d_ = k.d0 * bend * r;
        v.inc1 = round_even((k.ratio1 * v.d_) as f64) as u32;
        v.inc2 = round_even((k.ratio2 * v.d_) as f64) as u32;
    }

    fn voice_render(&mut self, slot: usize, n: usize) {
        if self.voices[slot].fpitch != self.voices[slot].cur_pitch {
            self.voices[slot].cur_pitch = self.voices[slot].fpitch;
            self.repitch(slot);
        }
        let sine = voice::sine_table();
        let k = self.k;
        let (mut lfo_s, mut lfo_c, wheel) = (self.lfo_s, self.lfo_c, self.mod_wheel);
        let v = &mut self.voices[slot];
        let mut phi = v.phi;
        let mut d = v.d_ + v.vibofs;
        for x in self.mono[..n].iter_mut() {
            if v.cnt == 0 {
                lfo_s += k.lfo_rate * lfo_c;
                lfo_c -= k.lfo_rate * lfo_s;
                v.vibofs = lfo_c * (wheel + k.vib);
                d = v.d_ + v.vibofs;
                v.cnt = 100;
            } else {
                v.cnt -= 1;
            }
            v.env += v.a * (v.target - v.env);
            v.target *= v.d;
            let m1 = v.k1 * sine[(v.ph1 >> 18) as usize];
            phi = ((phi + d) + v.l1 * m1) + (v.l2 * v.k2) * sine[(v.ph2 >> 18) as usize];
            v.l1 += v.c1 * (v.t1 - v.l1);
            v.l2 += v.c2 * (v.t2 - v.l2);
            v.ph1 = v.ph1.wrapping_add(v.inc1);
            v.ph2 = v.ph2.wrapping_add(v.inc2);
            if phi.abs() > 1.0 {
                if phi < 0.0 {
                    while phi.abs() > 1.0 {
                        phi += 2.0;
                    }
                } else {
                    while phi.abs() > 1.0 {
                        phi -= 2.0;
                    }
                }
            }
            let pp = phi * phi;
            let shaped = phi + (pp * phi) * ((k.rich * (pp - 1.0)) - 1.0);
            *x = (v.g * v.env) * (k.thru * m1 + shaped);
        }
        v.phi = phi;
        if (v.target.to_bits() as i32) < 961_656_599 {
            // the envelope target below 0.0002
            v.d = 1.0;
            v.ended = true;
        }
        if (v.l1.to_bits() as i32) < 864_026_624 {
            v.l1 = 0.0;
            v.t1 = 0.0;
        }
        if (v.l2.to_bits() as i32) < 864_026_624 {
            v.l2 = 0.0;
            v.t2 = 0.0;
        }
        self.lfo_s = lfo_s;
        self.lfo_c = lfo_c;
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32], tick: bool) {
        let n = l.len();
        if self.count > 0 {
            self.listed = true;
        }
        if tick && self.listed {
            self.settings.advance_global();
        }
        for i in 0..self.count {
            let slot = self.order[i];
            if tick || self.voices[slot].proc.first > 0 {
                let s = self.settings;
                let v = &mut self.voices[slot];
                v.proc.control(&s);
                v.fpitch = v.fpitch_base + v.proc.pitch;
            }
            self.voice_render(slot, n);
            for j in 0..n {
                self.buf_a[2 * j] = self.mono[j];
                self.buf_a[2 * j + 1] = self.mono[j];
            }
            let s = self.settings;
            let v = &mut self.voices[slot];
            if v.proc.mix(&s, &mut self.buf_a[..2 * n], &mut self.buf_b[..2 * n], v.fvol, 0.0, l, r) {
                v.ended = true;
            }
        }
        for i in (0..self.count).rev() {
            if self.voices[self.order[i]].ended {
                self.remove_at(i);
            }
        }
    }

    fn event(&mut self, e: &MidiEvent) {
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => {
                let k = e.d1.min(127);
                let iv = voice::velocity_level(e.d2 as f64 / 127.0);
                self.trigger(k, iv, (100.0 * (k as f64 - 60.0)) as f32);
            }
            0x80 | 0x90 => {
                for i in 0..self.count {
                    let slot = self.order[i];
                    if self.voices[slot].key == e.d1 && !self.voices[slot].released {
                        self.release(slot);
                    }
                }
            }
            0xb0 if e.d1 == 1 => self.mod_wheel = 0.000_000_05 * (e.d2 as f32 * e.d2 as f32),
            0xb0 if e.d1 == 120 => {
                self.count = 0;
                self.used.fill(false);
            }
            0xb0 if e.d1 == 123 => {
                for i in 0..self.count {
                    let slot = self.order[i];
                    if !self.voices[slot].released {
                        self.release(slot);
                    }
                }
            }
            0xe0 => {
                let v = (e.d2 as i32) << 7 | e.d1 as i32;
                self.bend = (0.000_014_102 * (v - 8192) as f64).exp() as f32;
                for i in 0..self.count {
                    let slot = self.order[i];
                    self.repitch(slot);
                }
            }
            _ if e.status == TUNING => {
                for i in 0..self.count {
                    let v = &mut self.voices[self.order[i]];
                    if v.key == e.d1 && !v.released {
                        let base = 100.0 * (v.key as f32 - 60.0) + e.tuning as f32 / 100.0;
                        v.fpitch += base - v.fpitch_base;
                        v.fpitch_base = base;
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dsp for Ferro {
    fn reset(&mut self, sr: f32) {
        self.sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        self.fs = self.sr.round() as i32;
        self.count = 0;
        self.used.fill(false);
        self.lfo_s = 0.0;
        self.lfo_c = 1.0;
        self.listed = false;
        self.settings.reset_global();
        self.ticks = Ticks::default();
        self.last.fill(f32::NAN);
    }

    fn load_data(&mut self, data: &[u8]) {
        self.data = data.try_into().unwrap_or_else(|_| voice::default_snapshot());
        self.last.fill(f32::NAN);
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let tempo = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 140.0 };
        if cx.p != &self.last[..] || tempo != self.tempo {
            let changed = cx.p != &self.last[..];
            self.last.copy_from_slice(cx.p);
            if changed {
                self.update(cx.p);
            }
            self.tempo = tempo;
            self.settings.build(&self.snap, self.ppq, tempo);
        }
        let [l, r] = output;
        l.fill(0.0);
        r.fill(0.0);
        let n = l.len();
        let per = self.ticks.start(tempo, self.ppq, self.sr, cx.transport.beat, cx.transport.playing);
        let mut ev = 0;
        let mut pos = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let (tick, to_next) = self.ticks.next(per, pos == 0);
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            let len = to_next.min(until - pos).min(BLOCK);
            self.render(&mut l[pos..pos + len], &mut r[pos..pos + len], tick);
            self.ticks.advance(len, to_next, per);
            pos += len;
        }
        while ev < events.len() {
            self.event(&events[ev]);
            ev += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::plucked::tests::{note, pitch, play};
    use crate::plugins::{MidiEvent, Plugin};

    fn ferro(set: &[(usize, f32)]) -> Box<dyn Plugin> {
        let mut p = crate::plugins::builtin::create("karvus.ferro", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        for &(i, v) in set {
            let d = &super::P[i];
            p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
        }
        p
    }

    /// Without modulation key 69 plays 440 Hz (DX10's tuning is MIDI's); it releases to
    /// silence; pitch bend up by the full range raises it two semitones.
    #[test]
    fn ferro_plays() {
        let mut p = ferro(&[(5, 0.0), (7, 0.0), (16, 0.0), (18, 0.0)]);
        let y = play(&mut p, 120, &[(0, note(0, true, 69)), (40, note(0, false, 69))]);
        assert!(y.iter().all(|x| x.is_finite()));
        let hz = pitch(&y[4800..4800 + 9600], 48000.0);
        assert!((hz - 440.0).abs() < 3.0, "{hz} Hz");
        assert!(y[4800..14400].iter().fold(0.0f32, |m, x| m.max(x.abs())) > 0.05);
        assert!(y[y.len() - 2048..].iter().all(|x| *x == 0.0), "still sounding");

        let bend = MidiEvent { offset: 0, status: 0xe0, d1: 127, d2: 127, tuning: 0 };
        let y = play(&mut p, 40, &[(0, note(0, true, 69)), (0, bend)]);
        let hz = pitch(&y[4800..4800 + 9600], 48000.0);
        assert!((hz - 493.9).abs() < 4.0, "bent: {hz} Hz");

        // the default patch (with modulation) stays finite and bounded
        let mut p = ferro(&[]);
        let y = play(&mut p, 60, &[(0, note(0, true, 48)), (0, note(0, true, 60)), (30, note(0, false, 48)), (30, note(0, false, 60))]);
        let peak = y.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(y.iter().all(|x| x.is_finite()) && peak > 0.05 && peak < 4.0, "peak {peak}");
    }

    /// A version-2 FL state: its knobs and snapshot come back; a version-1 one takes the
    /// channel's settings; the presets name real parameters.
    #[test]
    fn ferro_state() {
        let mut d = 2i32.to_le_bytes().to_vec();
        for i in 0..22i32 {
            d.extend((if i == 21 { -1 } else { i * 1000 }).to_le_bytes());
        }
        d.extend([0u8; 4]);
        let mut snap = super::voice::default_snapshot();
        snap[0x168..0x16c].copy_from_slice(&3i32.to_le_bytes());
        d.extend(snap);
        let (id, p, data) = super::super::generator("Fruity DX10", &d, &[], None, 192).unwrap();
        assert_eq!(id, "karvus.ferro");
        assert_eq!((p[1], p[20], p[21]), (1000.0, 20000.0, -1.0));
        assert_eq!((p[super::OWN + 7], p[super::OWN + 10]), (3.0, 192.0));
        assert_eq!(&data[..], &snap[..]);
        let mut d1 = d[..92].to_vec();
        d1[..4].copy_from_slice(&1i32.to_le_bytes());
        let (p, _) = super::from_channel(&d1, &[], Some((100, 0, 2)), 96).unwrap();
        assert_eq!((p[super::OWN + 7], p[super::OWN + 8]), (2.0, 100.0));
        assert!(super::parse(&d[..80]).is_none());
        for (name, vals) in super::presets() {
            for (n, v) in vals {
                let d = super::P.iter().find(|d| d.name == n).unwrap_or_else(|| panic!("{name}: {n}"));
                assert!(v >= d.min && v <= d.max, "{name}: {n} = {v}");
            }
        }
    }
}
