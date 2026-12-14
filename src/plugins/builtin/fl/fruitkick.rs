// SPDX-License-Identifier: AGPL-3.0-or-later
//! Thump: a kick drum synth compatible with FL Studio's Fruit Kick. Ported from LYNX SHARE
//! (src/core/FruitKick.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room
//! rebuild. Each voice reads the host's sine table with a 32-bit phase starting at Click,
//! its pitch falling per sample from Max freq (plus half the note's offset from C5) down to
//! the Min freq floor, its level from 1.5 down by a per-sample factor until it is below
//! 0.0002; Distortion runs FL's host waveshaper (curve set 0, curve 10). Around it, FL's
//! channel voice processor (`voice.rs`): envelopes / LFOs on pan, volume, cutoff and
//! resonance, the channel filter, the pan law and the end fade. The pitch is set when the
//! kick starts (FL's pitch envelope, pitch bend and slide notes never reach it), as in FL.
//! Not ported: the offline (interpolating) shaper kernel FL uses while rendering a file and
//! the max polyphony setting.

use super::voice::{self, Proc, Settings, Ticks, ENV_P, SNAPSHOT};
use crate::dsp::effects::{text, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;
use std::sync::OnceLock;

const OWN: usize = 6;
const MAX_VOICES: usize = 64;
const BLOCK: usize = 512;

fn cents(v: f32) -> String {
    format!("{:+} c", v.round() as i32)
}

fn pct(v: f32, of: f32) -> String {
    format!("{}%", (v / of * 100.0).round() as i32)
}

const fn own_params() -> [ParamDesc; OWN] {
    [
        text("Max freq", -2400.0, 3600.0, 0.0, cents),
        text("Min freq", -1200.0, 1200.0, -600.0, cents),
        text("Freq decay", 0.0, 256.0, 64.0, |v| pct(v, 256.0)),
        text("Amp decay", 0.0, 256.0, 128.0, |v| pct(v, 256.0)),
        text("Click", 0.0, 64.0, 32.0, |v| pct(v, 64.0)),
        text("Distortion", 0.0, 128.0, 0.0, |v| pct(v, 128.0)),
    ]
}

static P: [ParamDesc; OWN + ENV_P.len()] = voice::env_params(own_params());

pub static THUMP: Desc = Desc {
    id: "karvus.thump",
    name: "Thump",
    category: "Synth",
    instrument: true,
    help: "Kick drum: a sine sweeping from Max freq down to Min freq (Freq decay sets how fast), Amp decay for the length, Click for the start phase and Distortion for drive, with a volume envelope and a channel filter. Also plays the matching instrument of imported .flp projects, with their envelopes and LFOs.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Thump::new()),
};

const RANGES: [(i32, i32); OWN] = [(-2400, 3600), (-1200, 1200), (0, 256), (0, 256), (0, 64), (0, 128)];

/// FL's saved Fruit Kick state: a version (0 or 1), the six knobs and, in version 1, the
/// 364-byte channel snapshot at offset 32.
pub fn parse(d: &[u8]) -> Option<([f32; OWN], Option<[u8; SNAPSHOT]>)> {
    let version = super::i32_at(d, 0)?;
    if !(version == 0 || version == 1) || d.len() < 28 {
        return None;
    }
    let mut out = [0.0f32; OWN];
    for (i, o) in out.iter_mut().enumerate() {
        *o = super::i32_at(d, 4 + 4 * i)?.clamp(RANGES[i].0, RANGES[i].1) as f32;
    }
    let snap = (version == 1 && d.len() >= 32 + SNAPSHOT).then(|| d[32..32 + SNAPSHOT].try_into().unwrap());
    Some((out, snap))
}

/// The device for an imported Fruit Kick channel: parameters and the snapshot (data block).
/// A version-0 state has no snapshot of its own: FL hands the plugin the channel's.
pub fn from_channel(state: &[u8], envelopes: &[Vec<u8>], filter: Option<(i32, i32, i32)>) -> Option<(Vec<f32>, Vec<u8>)> {
    let (own, snap) = parse(state)?;
    let snap = snap.unwrap_or_else(|| voice::channel_snapshot(envelopes, filter));
    let mut p = own.to_vec();
    // FL's Fruit Kick steps its envelopes at 96 ticks per beat whatever the project's PPQ
    p.extend(voice::knobs_of(&snap, 96));
    Some((p, snap.to_vec()))
}

/// FL's host waveshaper curve 10 of set 0.
fn curve() -> &'static [i16; 8193] {
    static C: OnceLock<Box<[i16; 8193]>> = OnceLock::new();
    C.get_or_init(|| {
        let mut t = Box::new([0i16; 8193]);
        let x10 = 10f64.ln() * 0.05;
        let c20 = 20.0 / 10f64.ln();
        let c = 10;
        let x8 = (11 - c) as f64 * 0.1;
        let x9 = (c - 1) as f64 * 1.6;
        for k in 0..8192 {
            let x = k as f64 / 8191.0;
            let mut d = if x != 0.0 { x.ln() * c20 } else { -10000.0 };
            if d >= -25.0 {
                d = (d + 25.0) * x8 + -25.0;
            }
            if !(-x9 < d) {
                d += x9;
            }
            t[k] = ((d * x10).exp() * 32767.0).round_ties_even() as i16;
        }
        t[8192] = t[8191];
        t
    })
}

/// Delphi's Power(Single, Single).
fn fpower(x: f32, y: f32) -> f32 {
    if y == 0.0 {
        return 1.0;
    }
    if x == 0.0 && y > 0.0 {
        return 0.0;
    }
    if (y as i64) as f32 == y && y.abs() < 2147483648.0 {
        let n = y as i64;
        let mut r = 1.0f64;
        for _ in 0..n.unsigned_abs() {
            r *= x as f64;
        }
        return (if n >= 0 { r } else { 1.0 / r }) as f32;
    }
    (y as f64 * (x as f64).ln()).exp() as f32
}

/// The derived engine values.
#[derive(Clone, Copy, Default)]
struct Params {
    p: [i32; OWN],
    e4: f32,
    fdec: f32,
    adec: f32,
    dry: f32,
    wet: f32,
    floor: i32,
}

impl Params {
    fn inc_of(&self, cents: f64) -> i64 {
        (self.e4 as f64 * (cents * (std::f64::consts::LN_2 / 1200.0)).exp()).round_ties_even() as i64
    }

    fn derive(&mut self, fs: f64) {
        self.e4 = (2247346493527.166 / fs) as f32; // 2^32 · 523.25 Hz / fs
        let r154 = (44100.0 / fs) as f32;
        let ln1001 = 1001f64.ln();
        self.floor = self.inc_of((self.p[1] - 3600) as f64) as i32;
        let exp_part = |v: i32| (((1.0f32 - v as f32 * 0.00390625) as f64) * ln1001).exp();
        self.fdec = fpower(0.9997f32 - (exp_part(self.p[2]) - 1.0) as f32 * 9.7e-6, r154);
        self.adec = fpower((0.99998 - ((exp_part(self.p[3]) - 1.0) as f32) as f64 * 4.98e-6) as f32, r154);
        let d = self.p[5] as f32 * 0.0078125;
        self.dry = 1.0 - d;
        self.wet = (d as f64 * 3.3) as f32;
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    phase: u32,
    inc: f32,
    amp: f32,
    key: u8,
    fvol: f32,
    proc: Proc,
}

struct Thump {
    par: Params,
    sr: f64,
    settings: Settings,
    snap: [u8; SNAPSHOT],
    data: [u8; SNAPSHOT],
    ppq: i32,
    tempo: f64,
    last: Vec<f32>,
    voices: Box<[Voice; MAX_VOICES]>,
    count: usize,
    ticks: Ticks,
    mono: Vec<f32>,
    buf_a: Vec<f32>,
    buf_b: Vec<f32>,
}

impl Thump {
    fn new() -> Self {
        curve();
        voice::warm();
        let mut t = Self {
            par: Params::default(),
            sr: 44100.0,
            settings: Settings::default(),
            snap: voice::default_snapshot(),
            data: voice::default_snapshot(),
            ppq: 96,
            tempo: 0.0,
            last: vec![f32::NAN; P.len()],
            voices: Box::new([Voice::default(); MAX_VOICES]),
            count: 0,
            ticks: Ticks::default(),
            mono: vec![0.0; BLOCK],
            buf_a: vec![0.0; 2 * BLOCK],
            buf_b: vec![0.0; 2 * BLOCK],
        };
        t.reset(44100.0);
        t
    }

    fn update(&mut self, p: &[f32]) {
        for i in 0..OWN {
            self.par.p[i] = p[i].round() as i32;
        }
        self.par.derive(self.sr);
        self.snap = self.data;
        self.ppq = voice::apply_knobs(&mut self.snap, &p[OWN..]);
    }

    fn remove_at(&mut self, i: usize) {
        if i < self.count {
            self.voices.copy_within(i + 1..self.count, i);
            self.count -= 1;
        }
    }

    fn trigger(&mut self, key: u8, vel: f32) {
        if self.count >= MAX_VOICES {
            self.remove_at(0);
        }
        let p = &self.par;
        let mut v = Voice { key, fvol: voice::velocity_level(vel as f64), amp: 1.5, ..Default::default() };
        v.phase = (p.p[4] as u32) << 24;
        let fpitch = (100.0 * key as f64 - 6000.0) as f32;
        let c = (p.p[0] as f32 + fpitch * 0.5) + 1200.0;
        let lo = (p.p[1] - 3600) as f32;
        let mut st = lo;
        if lo <= c {
            st = if 4800.0 < c { 4800.0 } else { c };
        }
        v.inc = p.inc_of(st as f64) as f32;
        v.proc.init(&self.settings);
        self.voices[self.count] = v;
        self.count += 1;
    }

    /// One voice's kick into `mono`; true when its level has fallen below 0.0002.
    fn voice_render(&mut self, i: usize, n: usize) -> bool {
        let t = voice::sine_table();
        let p = self.par;
        let v = &mut self.voices[i];
        let (mut ph, mut inc, mut amp) = (v.phase, v.inc, v.amp);
        let floor = p.floor as f32;
        let buf = &mut self.mono[..n];
        for s in buf.iter_mut() {
            *s = t[(ph >> 18) as usize] * amp;
            ph = ph.wrapping_add((inc as f64).round_ties_even() as i64 as u32);
            amp *= p.adec;
            if floor < inc {
                inc *= p.fdec;
            } else {
                inc = floor;
            }
        }
        v.phase = ph;
        v.inc = inc;
        v.amp = amp;
        if p.p[5] > 0 {
            super::flangus::shaper_live(buf, curve(), p.dry, p.wet, 0.1);
        }
        (amp.to_bits() as i32) < 0.0002f32.to_bits() as i32
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32], tick: bool) {
        let n = l.len();
        if tick {
            self.settings.advance_global();
        }
        let mut i = 0;
        while i < self.count {
            if tick || self.voices[i].proc.first > 0 {
                let s = self.settings;
                self.voices[i].proc.control(&s);
            }
            let finished = self.voice_render(i, n);
            for j in 0..n {
                self.buf_a[2 * j] = self.mono[j];
                self.buf_a[2 * j + 1] = self.mono[j];
            }
            let s = self.settings;
            let v = &mut self.voices[i];
            let ended = v.proc.mix(&s, &mut self.buf_a[..2 * n], &mut self.buf_b[..2 * n], v.fvol, 0.0, l, r);
            if finished || ended {
                self.remove_at(i);
            } else {
                i += 1;
            }
        }
    }

    fn event(&mut self, e: &MidiEvent) {
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => self.trigger(e.d1.min(127), e.d2 as f32 / 127.0),
            0x80 | 0x90 => {
                let s = self.settings;
                for v in self.voices[..self.count].iter_mut() {
                    if v.key == e.d1 && !v.proc.released {
                        v.proc.release(&s);
                    }
                }
            }
            0xb0 if e.d1 == 120 || e.d1 == 123 => {
                let s = self.settings;
                for v in self.voices[..self.count].iter_mut() {
                    if !v.proc.released {
                        if e.d1 == 120 {
                            v.proc.kill();
                        } else {
                            v.proc.release(&s);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dsp for Thump {
    fn reset(&mut self, sr: f32) {
        self.sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        self.count = 0;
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
    use crate::plugins::Plugin;

    fn thump(set: &[(usize, f32)]) -> Box<dyn Plugin> {
        let mut p = crate::plugins::builtin::create("karvus.thump", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        for &(i, v) in set {
            let d = &super::P[i];
            p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
        }
        p
    }

    /// A kick that starts below its floor plays the floor, 523.25·2^((Min freq - 3600)/1200)
    /// Hz: 130.8 Hz for Min freq +1200. The kick decays to silence by itself, distorted or not.
    #[test]
    fn thump_plays() {
        let mut p = thump(&[(0, -2400.0), (1, 1200.0), (3, 256.0)]);
        let y = play(&mut p, 40, &[(0, note(0, true, 0))]);
        assert!(y.iter().all(|x| x.is_finite()));
        let hz = pitch(&y[1024..1024 + 9600], 48000.0);
        assert!((hz - 130.81).abs() < 2.0, "{hz} Hz");
        for dist in [0.0, 128.0] {
            let mut p = thump(&[(5, dist)]);
            let y = play(&mut p, 400, &[(0, note(0, true, 60))]);
            assert!(y.iter().all(|x| x.is_finite()));
            let peak = y[..4800].iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!(peak > 0.1 && peak < 4.0, "peak {peak}");
            assert!(y[y.len() - 2048..].iter().all(|x| *x == 0.0), "dist {dist}: never ends");
        }
    }

    /// A version-1 FL state: its knobs and its snapshot come back; a version-0 one takes the
    /// channel's envelopes.
    #[test]
    fn thump_state() {
        let mut d = 1i32.to_le_bytes().to_vec();
        for v in [300i32, -300, 48, 96, 48, 30, 0] {
            d.extend(v.to_le_bytes());
        }
        let mut snap = super::voice::default_snapshot();
        snap[0x15c..0x160].copy_from_slice(&128i32.to_le_bytes());
        d.extend(snap);
        let (id, p, data) = super::super::generator("Fruit Kick", &d, &[], None, 960).unwrap();
        assert_eq!(id, "karvus.thump");
        assert_eq!(&p[..6], &[300.0, -300.0, 48.0, 96.0, 48.0, 30.0]);
        assert_eq!(p[super::OWN + 8], 128.0, "Mod X from the snapshot");
        assert_eq!(p[super::OWN + 10], 96.0, "96 ticks per beat");
        assert_eq!(&data[..], &snap[..]);
        let mut d0 = 0i32.to_le_bytes().to_vec();
        d0.extend(d[4..28].iter());
        let (p, _) = super::from_channel(&d0, &[], Some((200, 10, 1))).unwrap();
        assert_eq!((p[super::OWN + 7], p[super::OWN + 8]), (1.0, 200.0));
        let defaults: Vec<f32> = super::P[..6].iter().map(|d| d.default).collect();
        assert_eq!(defaults, vec![0.0, -600.0, 64.0, 128.0, 32.0, 0.0]);
    }
}
