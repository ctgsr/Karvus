// SPDX-License-Identifier: AGPL-3.0-or-later
//! Trio: a three-oscillator synth compatible with FL Studio's 3x Osc. Ported from LYNX SHARE
//! (src/core/ThreeOsc.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room
//! rebuild. Each voice reads three oscillators from the host's wave tables (sine, triangle,
//! square, saw, rounded saw, noise) by the top 14 bits of a 32-bit phase, mixed by the two
//! level knobs (osc 3 can ring-modulate 1 + 2), panned and detuned per side, then goes through
//! FL's channel voice processor (`voice.rs`). Not ported: the HQ band-limited oscillators
//! (they play the plain tables) and the custom wave of shape 6 (it plays the saw).

use super::voice::{self, Proc, Settings, Ticks, ENV_P, SNAPSHOT};
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};
use std::sync::OnceLock;

const FL_PARAMS: usize = 21;
/// FL's parameters, then invert x3 and AM, then the voice knobs.
const OWN: usize = FL_PARAMS + 4;
const MAX_VOICES: usize = 64;
const TABLE: usize = 16384;
const BLOCK: usize = 512;

const SHAPES: &[&str] = &["Sine", "Triangle", "Square", "Saw", "Rounded saw", "Noise", "Custom (saw)"];

fn pct(v: f32) -> String {
    format!("{}%", (v / 128.0 * 100.0).round() as i32)
}

fn signed(v: f32) -> String {
    format!("{:+}", v.round() as i32)
}

const fn osc(n: usize) -> [ParamDesc; 6] {
    let names: [[&str; 6]; 3] = [
        ["Osc 1 pan", "Osc 1 shape", "Osc 1 coarse", "Osc 1 fine", "Osc 1 phase", "Osc 1 detune"],
        ["Osc 2 pan", "Osc 2 shape", "Osc 2 coarse", "Osc 2 fine", "Osc 2 phase", "Osc 2 detune"],
        ["Osc 3 pan", "Osc 3 shape", "Osc 3 coarse", "Osc 3 fine", "Osc 3 phase", "Osc 3 detune"],
    ];
    let coarse = [0.0, -12.0, -24.0];
    let m = names[n];
    [
        text(m[0], -64.0, 64.0, 0.0, |v| super::pan_text(v, 64.0)),
        choice(m[1], SHAPES, 0.0),
        text(m[2], -24.0, 24.0, coarse[n], |v| format!("{:+} st", v.round() as i32)),
        text(m[3], -100.0, 100.0, 0.0, |v| format!("{:+} c", v.round() as i32)),
        text(m[4], -64.0, 64.0, 0.0, signed),
        text(m[5], -50.0, 50.0, 0.0, |v| format!("{:+} c", v.round() as i32)),
    ]
}

const fn own_params() -> [ParamDesc; OWN] {
    let o = [osc(0), osc(1), osc(2)];
    let last = [text("Osc 2 level", 0.0, 128.0, 64.0, pct), text("Osc 3 level", 0.0, 128.0, 32.0, pct), text("Phase rand", 0.0, 64.0, 0.0, |v| format!("{}", v.round() as i32))];
    let mut out = [last[0]; OWN];
    let mut k = 0;
    while k < 3 {
        let mut i = 0;
        while i < 6 {
            out[7 * k + i] = o[k][i];
            i += 1;
        }
        out[7 * k + 6] = last[k];
        k += 1;
    }
    out[21] = toggle("Invert 1", false);
    out[22] = toggle("Invert 2", false);
    out[23] = toggle("Invert 3", false);
    out[24] = toggle("Osc 3 AM", false);
    out
}

static P: [ParamDesc; OWN + ENV_P.len()] = voice::env_params(own_params());

pub static TRIO: Desc = Desc {
    id: "karvus.trio",
    name: "Trio",
    category: "Synth",
    instrument: true,
    help: "Three oscillators (sine, triangle, square, saw, rounded saw, noise) with coarse / fine tuning, stereo phase and detune, osc 3 as an amplitude modulator, a volume envelope and a channel filter on Mod X / Y. Also plays the matching instrument of imported .flp projects, with their envelopes and LFOs. Tuned like FL's 3x Osc: C5 sounds at 523 Hz, an octave above the sampler.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Trio::new()),
};

fn i32_at(d: &[u8], o: usize) -> i32 {
    d.get(o..o + 4).map_or(0, |b| i32::from_le_bytes(b.try_into().unwrap()))
}

fn range(i: usize) -> (i32, i32) {
    if i == 20 {
        return (0, 64);
    }
    if i > 20 {
        return (0, 1);
    }
    match (i + 1) % 7 {
        0 => (0, 128),
        1 => (-64, 64),
        2 => (0, 6),
        3 => (-24, 24),
        4 => (-100, 100),
        5 => (-64, 64),
        _ => (-50, 50),
    }
}

/// FL's saved 3x Osc state: the 21 parameters, invert x3, AM (and HQ) and, from version 14, the
/// channel snapshot. Returns the own parameters and the snapshot, if the state has one.
pub fn parse(d: &[u8]) -> Option<([f32; OWN], Option<[u8; SNAPSHOT]>)> {
    if d.len() < 4 {
        return None;
    }
    let version = i32_at(d, 0);
    let body = &d[4..];
    let int = |i: usize| i32_at(body, 4 * i);
    let byte = |i: usize| body.get(i).copied().unwrap_or(0);
    let mut p = [0i32; FL_PARAMS];
    let mut inv = [0u8; 3];
    let mut am = false;
    let mut snap = None;
    if version < 10 {
        // four fields per oscillator, the version word doubling as osc 1's shape
        let mut loc = [0i32; 11];
        loc[0] = version;
        for i in 0..10 {
            loc[i + 1] = int(i);
        }
        for i in 0..3 {
            if i > 0 {
                p[7 * i - 1] = loc[4 * i - 1];
            }
            p[7 * i + 1] = loc[4 * i];
            p[7 * i + 2] = loc[4 * i + 1];
            p[7 * i + 3] = loc[4 * i + 2];
        }
    } else if version < 12 {
        for (i, v) in p.iter_mut().enumerate().take(20) {
            *v = int(i);
        }
        if version >= 11 {
            for k in 0..3 {
                inv[k] = byte(80 + k);
            }
            am = byte(83) != 0;
        }
    } else {
        for (i, v) in p.iter_mut().enumerate() {
            *v = int(i);
        }
        for k in 0..3 {
            inv[k] = byte(84 + k);
        }
        am = byte(87) != 0;
        if version >= 14 && body.len() >= 0x1c8 {
            snap = Some(body[0x5c..0x5c + SNAPSHOT].try_into().unwrap());
        }
    }
    let mut out = [0.0f32; OWN];
    for i in 0..FL_PARAMS {
        let (lo, hi) = range(i);
        out[i] = p[i].clamp(lo, hi) as f32;
    }
    for k in 0..3 {
        out[21 + k] = (inv[k] != 0) as i32 as f32;
    }
    out[24] = am as i32 as f32;
    Some((out, snap))
}

/// The host's wave tables: sine, triangle, square, saw, rounded saw, noise.
fn tables() -> &'static [[f32; TABLE]; 6] {
    static T: OnceLock<Box<[[f32; TABLE]; 6]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([[0.0f32; TABLE]; 6]);
        t[0] = *voice::sine_table();
        for i in 0..8192usize {
            t[1][(i + 0x3000) & 0x3fff] = ((i * 4) as f64 / 16384.0 + -1.0) as f32;
        }
        for i in 8192..TABLE {
            t[1][(i + 0x3000) & 0x3fff] = (1.0 - ((i - 8192) * 4) as f64 / 16384.0) as f32;
        }
        for i in 0..TABLE {
            t[2][i] = if i < 8192 { 1.0 } else { -1.0 };
            t[3][i] = ((2 * i) as f64 / 16384.0 + -1.0) as f32;
        }
        // a decaying exponential rising from -1 over 7600 points, then +1 up to 13653, then -1
        let mut v = 32767.0f32;
        for i in 0..0x1db0 {
            let x = 32767.0f32 - v * 2.0;
            let q = ((x as f64) as i64 & 0xffff) as u16 as i16;
            t[4][i] = (q as f64 / 32767.0) as f32;
            v *= 0.996_999_98;
        }
        for i in 0x1db0..0x3555 {
            t[4][i] = 1.0;
        }
        for i in 0x3555..TABLE {
            t[4][i] = -1.0;
        }
        // noise: MT19937 seeded with 19650218
        let mut mt = [0u32; 624];
        mt[0] = 0x12b_d6aa;
        for i in 1..624u32 {
            mt[i as usize] = 1_812_433_253u32.wrapping_mul(mt[i as usize - 1] ^ (mt[i as usize - 1] >> 30)).wrapping_add(i);
        }
        let mut mi = 624;
        for i in 0..TABLE {
            if mi >= 624 {
                for k in 0..624 {
                    let z = (mt[k] & 0x8000_0000) | (mt[(k + 1) % 624] & 0x7fff_ffff);
                    mt[k] = mt[(k + 397) % 624] ^ (z >> 1) ^ if z & 1 != 0 { 0x9908_b0df } else { 0 };
                }
                mi = 0;
            }
            let mut y = mt[mi];
            mi += 1;
            y ^= y >> 11;
            y ^= (y << 7) & 0x9d2c_5680;
            y ^= (y << 15) & 0xefc6_0000;
            y ^= y >> 18;
            t[5][i] = (y as f64 * 4.656612874161595e-10 - 1.0) as f32;
        }
        t
    })
}

const LN2_CENTS: f64 = (std::f64::consts::LN_2 / 12.0) / 100.0;
/// 523.2511306…·2^32: C5's phase step at 1 Hz.
const C5_PHASE: f64 = 2247346493527.166;

#[derive(Clone, Copy, Default)]
struct Osc {
    cents: i32,
    det: i32,
    spo: u32,
    tab: usize,
    noise: bool,
    g: f32,
    gl: f32,
    gr: f32,
}

#[derive(Clone, Copy, Default)]
struct Voice {
    ph_l: [u32; 3],
    ph_r: [u32; 3],
    stereo: bool,
    ended: bool,
    fpitch: f32,
    fpitch_base: f32,
    fvol: f32,
    key: u8,
    proc: Proc,
}

struct Trio {
    osc: [Osc; 3],
    am: bool,
    stereo: bool,
    rand_width: u32,
    seed: u32,
    rate: f32,
    sr: f64,
    settings: Settings,
    snap: [u8; SNAPSHOT],
    data: [u8; SNAPSHOT],
    ppq: i32,
    tempo: f64,
    last: Vec<f32>,
    voices: Box<[Voice; MAX_VOICES]>,
    used: [bool; MAX_VOICES],
    order: [usize; MAX_VOICES],
    count: usize,
    listed: bool,
    ticks: Ticks,
    buf_a: Vec<f32>,
    buf_b: Vec<f32>,
}

impl Trio {
    fn new() -> Self {
        tables();
        voice::warm();
        let mut t = Self {
            osc: [Osc::default(); 3],
            am: false,
            stereo: false,
            rand_width: 0,
            seed: 0,
            rate: 0.0,
            sr: 44100.0,
            settings: Settings::default(),
            snap: voice::default_snapshot(),
            data: voice::default_snapshot(),
            ppq: 96,
            tempo: 0.0,
            last: vec![f32::NAN; P.len()],
            voices: Box::new([Voice::default(); MAX_VOICES]),
            used: [false; MAX_VOICES],
            order: [0; MAX_VOICES],
            count: 0,
            listed: false,
            ticks: Ticks::default(),
            buf_a: vec![0.0; 2 * BLOCK],
            buf_b: vec![0.0; 2 * BLOCK],
        };
        t.reset(44100.0);
        t
    }

    fn update(&mut self, p: &[f32]) {
        let ip = |i: usize| p[i].round() as i32;
        for k in 0..3 {
            let o = &mut self.osc[k];
            o.cents = ip(7 * k + 2) * 100 + ip(7 * k + 3);
            o.spo = (ip(7 * k + 4) as u32).wrapping_mul(0x1ff_ffff);
            o.det = ip(7 * k + 5);
            let sh = ip(7 * k + 1);
            o.tab = if (0..6).contains(&sh) { sh as usize } else { 3 };
            o.noise = sh == 5;
        }
        self.am = p[24] > 0.5;
        let g3 = ip(13) as f32 * 0.0078125;
        let rest = if self.am { 1.0 } else { 1.0 - g3 };
        let g2 = (rest * ip(6) as f32) * 0.0078125;
        let g = [rest - g2, g2, g3];
        self.rand_width = (ip(20) as u32) << 18;
        self.stereo = false;
        for k in 0..3 {
            let o = &mut self.osc[k];
            o.g = if p[21 + k] > 0.5 { -g[k] } else { g[k] };
            (o.gl, o.gr) = voice::pan_law(ip(7 * k) as f32 * 0.015625, o.g);
            self.stereo |= self.rand_width != 0 || o.noise || o.spo != 0 || o.det != 0 || ip(7 * k) != 0;
        }
        self.snap = self.data;
        self.ppq = voice::apply_knobs(&mut self.snap, &p[OWN..]);
    }

    fn random(&mut self, range: u32) -> u32 {
        self.seed = self.seed.wrapping_mul(0x808_8405).wrapping_add(1);
        ((self.seed as u64 * range as u64) >> 32) as u32
    }

    fn remove_at(&mut self, i: usize) {
        if i >= self.count {
            return;
        }
        self.used[self.order[i]] = false;
        self.order.copy_within(i + 1..self.count, i);
        self.count -= 1;
    }

    fn trigger(&mut self, key: u8, vel: f32) {
        if self.count >= MAX_VOICES {
            self.remove_at(0);
        }
        let slot = (0..MAX_VOICES).find(|&s| !self.used[s]).unwrap_or(0);
        self.used[slot] = true;
        let mut v = Voice { key, fvol: voice::velocity_level(vel as f64), ..Default::default() };
        for k in 0..3 {
            v.ph_r[k] = self.osc[k].spo;
            if self.rand_width != 0 {
                let w = self.rand_width;
                let a = self.random(w).wrapping_sub(w >> 1).wrapping_mul(0x100);
                let b = self.random(w).wrapping_sub(w >> 1).wrapping_mul(0x100);
                v.ph_l[k] = v.ph_l[k].wrapping_add(a);
                v.ph_r[k] = v.ph_r[k].wrapping_add(b);
            }
        }
        v.stereo = self.stereo;
        v.fpitch = 100.0 * (key as f32 - 60.0);
        v.fpitch_base = v.fpitch;
        v.proc.init(&self.settings);
        self.voices[slot] = v;
        self.order[self.count] = slot;
        self.count += 1;
    }

    fn voice_render(&mut self, slot: usize, n: usize) {
        let t = tables();
        let am_index = if self.am { 2 } else { usize::MAX };
        let mut v = self.voices[slot];
        let rate = self.rate;
        let x = &mut self.buf_a[..2 * n];
        for side in 0..2 {
            if side == 1 {
                if !(v.stereo || self.stereo) {
                    break;
                }
                v.stereo = true;
            }
            let mut first = true;
            for k in 0..3 {
                let o = self.osc[k];
                let inc = if o.noise {
                    self.seed = self.seed.wrapping_mul(0x808_8405).wrapping_add(1);
                    (((self.seed as u64 * 0x99326) >> 32) as u32).wrapping_add(0x99326)
                } else {
                    let mut p = v.fpitch + o.cents as f32;
                    if side == 1 {
                        p += o.det as f32;
                    }
                    (rate as f64 * (p as f64 * LN2_CENTS).exp()).round_ties_even() as i64 as u32
                };
                let ph = if side == 0 { &mut v.ph_l[k] } else { &mut v.ph_r[k] };
                let mut phase = *ph;
                if o.g != 0.0 {
                    let g = (if side == 0 { o.gl } else { o.gr }) as f64;
                    let tab = &t[o.tab];
                    if k == am_index {
                        for i in 0..n {
                            let acc = x[2 * i + side] as f64;
                            x[2 * i + side] = (acc - (tab[(phase >> 18) as usize] as f64 * g) * acc) as f32;
                            phase = phase.wrapping_add(inc);
                        }
                    } else if first {
                        for i in 0..n {
                            x[2 * i + side] = (tab[(phase >> 18) as usize] as f64 * g) as f32;
                            phase = phase.wrapping_add(inc);
                        }
                        first = false;
                    } else {
                        for i in 0..n {
                            x[2 * i + side] = (tab[(phase >> 18) as usize] as f64 * g + x[2 * i + side] as f64) as f32;
                            phase = phase.wrapping_add(inc);
                        }
                    }
                    *ph = phase;
                } else {
                    *ph = phase.wrapping_add(inc.wrapping_mul(n as u32));
                }
            }
            if first {
                // every oscillator silent: the side is silence
                for i in 0..n {
                    x[2 * i + side] = 0.0;
                }
            }
        }
        if !(v.stereo || self.stereo) {
            v.ph_r = v.ph_l;
            for i in 0..n {
                x[2 * i + 1] = x[2 * i];
            }
        }
        self.voices[slot] = v;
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
            {
                let s = self.settings;
                let v = &mut self.voices[slot];
                if tick || v.proc.first > 0 {
                    v.proc.control(&s);
                    v.fpitch = v.fpitch_base + v.proc.pitch;
                }
            }
            self.voice_render(slot, n);
            let s = self.settings;
            let v = &mut self.voices[slot];
            let fvol = v.fvol;
            if v.proc.mix(&s, &mut self.buf_a[..2 * n], &mut self.buf_b[..2 * n], fvol, 0.0, l, r) {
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
        let st = e.status & 0xf0;
        match st {
            0x90 if e.d2 > 0 => self.trigger(e.d1.min(127), e.d2 as f32 / 127.0),
            0x80 | 0x90 => {
                let s = self.settings;
                for i in 0..self.count {
                    let v = &mut self.voices[self.order[i]];
                    if v.key == e.d1 && !v.proc.released {
                        v.proc.release(&s);
                    }
                }
            }
            0xb0 if e.d1 == 120 || e.d1 == 123 => {
                let s = self.settings;
                for i in 0..self.count {
                    let v = &mut self.voices[self.order[i]];
                    if !v.proc.released {
                        if e.d1 == 120 {
                            v.proc.kill();
                        } else {
                            v.proc.release(&s);
                        }
                    }
                }
            }
            _ if e.status == TUNING => {
                for i in 0..self.count {
                    let v = &mut self.voices[self.order[i]];
                    if v.key == e.d1 && !v.proc.released {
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

impl Dsp for Trio {
    fn reset(&mut self, sr: f32) {
        self.sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        let fs = self.sr.round();
        self.rate = (C5_PHASE / fs) as f32;
        self.settings.set_rate(fs);
        self.count = 0;
        self.used = [false; MAX_VOICES];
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

/// The device for an imported 3x Osc channel: parameters and the snapshot (the data block).
pub fn from_channel(state: &[u8], envelopes: &[Vec<u8>], filter: Option<(i32, i32, i32)>, ppq: i32) -> Option<(Vec<f32>, Vec<u8>)> {
    let (own, snap) = parse(state)?;
    let snap = if !envelopes.is_empty() || filter.is_some() { voice::channel_snapshot(envelopes, filter) } else { snap.unwrap_or_else(voice::default_snapshot) };
    let mut p = own.to_vec();
    p.extend(voice::knobs_of(&snap, ppq.clamp(24, 960)));
    Some((p, snap.to_vec()))
}

#[cfg(test)]
mod tests {
    use crate::plugins::{MidiEvent, Plugin};

    fn note(offset: u32, on: bool, key: u8) -> MidiEvent {
        MidiEvent { offset, status: if on { 0x90 } else { 0x80 }, d1: key, d2: if on { 100 } else { 0 }, tuning: 0 }
    }

    /// Renders `blocks` blocks of 512 with `events` (block index, event) into one channel.
    fn play(p: &mut Box<dyn Plugin>, blocks: usize, events: &[(usize, MidiEvent)]) -> Vec<f32> {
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

    fn trio(set: &[(usize, f32)]) -> Box<dyn Plugin> {
        let mut p = crate::plugins::builtin::create("karvus.trio", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        for &(i, v) in set {
            let d = &super::P[i];
            p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
        }
        p
    }

    /// Key 57 on a lone sine plays 440 Hz (FL's 3x Osc tuning: C5 sounds at 523 Hz); a note off with the envelope off fades out
    /// within the 10 ms end fade; the volume envelope's attack ramps the level up.
    #[test]
    fn trio_plays() {
        let mut p = trio(&[(6, 0.0), (13, 0.0)]);
        let y = play(&mut p, 40, &[(0, note(0, true, 57)), (30, note(0, false, 57))]);
        let s = &y[4800..14400];
        let ups = s.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
        let hz = ups / (s.len() as f64 / 48000.0);
        assert!((hz - 440.0).abs() < 6.0, "{hz} Hz");
        assert!(s.iter().fold(0.0f32, |m, x| m.max(x.abs())) > 0.05);
        let tail = &y[30 * 512 + 1000..];
        assert!(tail.iter().all(|x| x.abs() < 1e-6), "still sounding after the note off");

        let mut p = trio(&[(6, 0.0), (13, 0.0), (25, 1.0), (27, 30000.0)]);
        let y = play(&mut p, 120, &[(0, note(0, true, 69))]);
        let peak = |a: usize| y[a..a + 2400].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak(2400) < peak(48000) * 0.8, "attack: {} then {}", peak(2400), peak(48000));
    }

    /// A version-14 FL state: its parameters and its snapshot come back.
    #[test]
    fn trio_state() {
        let mut d = 14i32.to_le_bytes().to_vec();
        let mut params = [0i32; 21];
        params[1] = 3; // osc 1 saw
        params[2] = -12;
        params[6] = 100;
        for v in params {
            d.extend(v.to_le_bytes());
        }
        d.extend([1u8, 0, 0, 1, 0, 0, 0, 0]);
        let mut snap = super::voice::default_snapshot();
        snap[0x15c..0x160].copy_from_slice(&128i32.to_le_bytes());
        d.extend(snap);
        let (p, data) = super::from_channel(&d, &[], None, 96).unwrap();
        assert_eq!((p[1], p[2], p[6], p[21], p[24]), (3.0, -12.0, 100.0, 1.0, 1.0));
        assert_eq!(p[super::OWN + 8], 128.0, "Mod X from the snapshot");
        assert_eq!(&data[..], &snap[..]);
    }
}
