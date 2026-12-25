// SPDX-License-Identifier: AGPL-3.0-or-later
//! Halcyon: an additive "subtractive-style" synth compatible with FL Studio's Harmless. Ported
//! from LYNX SHARE (src/core/Harmless.cpp, Harmless.h and HarmlessBank.cpp, AGPL-3.0-or-later,
//! © the LYNX SHARE authors), a clean-room rebuild. Each voice is a bank of up to 528 sine
//! partials (filter self-oscillation, Sub 1 / 3 / 4 and 524 harmonics) whose target levels are
//! rebuilt every control block (88 / 44 / 8 samples at 44.1 kHz for the three qualities) from
//! colour × timbre EQ -> harmonic mask -> filter shape -> resonance -> phaser -> pluck ->
//! low-harmonics protection -> subs -> band limit, with its own volume and filter envelopes,
//! LFO, vibrato, stereo tremolo, unison, portamento / mono / legato and voice stealing, then
//! the effects rack (`harmless_fx.rs`: chorus, delay, reverb). The FL channel's own envelopes
//! and filter are not used (Harmless has its own). Not ported: the rack compressor (it needs
//! preset files from an FL installation; it stays off) and FL's clock-seeded random draws
//! (each instance uses a fixed-seed generator, so renders are repeatable).

use super::harmless_fx::Rack;
use crate::dsp::effects::{choice, int, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};
use std::sync::OnceLock;

const BANK: usize = 528; // 0 self-oscillation, 1 Sub 1, 2 Sub 3, 3 Sub 4, 4…527 harmonics 1…524
const HARMONICS: usize = 524;
const KNOBS: usize = 100;
const COMBOS: usize = 7;
/// FL's 100 knobs, its 7 combos, then the pitch bend range.
const OWN: usize = KNOBS + COMBOS + 1;
/// The Custom colour table: 524 amplitudes then 524 phases (cycles).
const CUSTOM: usize = 2 * HARMONICS;
const PI: f64 = std::f64::consts::PI;
const TWO_PI: f64 = 2.0 * PI;
const MAX_RECORDS: usize = 96;
const MAX_NOTES: usize = 256;
const MAX_HOST: usize = 512;
const MAX_CTRL: usize = 1024;

fn f32r(x: f64) -> f64 {
    x as f32 as f64
}
fn rint(x: f64) -> f64 {
    x.round_ties_even()
}
fn rintf(x: f32) -> f32 {
    x.round_ties_even()
}
fn sgn(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}
fn ln001() -> f64 {
    0.01f64.ln()
}
fn ln2() -> f64 {
    std::f64::consts::LN_2
}
fn milli() -> f64 {
    0.001f32 as f64
}
fn two_pi_f() -> f64 {
    TWO_PI as f32 as f64
}
/// fract with the sign of x (C's modf).
fn modf(x: f64) -> f64 {
    x - x.trunc()
}
/// float -> int64 as numpy on x86 (non-finite or out of range: i64::MIN).
fn to_i64(x: f64) -> i64 {
    if !x.is_finite() || x.abs() >= 9.223_372_036_854_775_8e18 {
        i64::MIN
    } else {
        x as i64
    }
}

/// numpy's pairwise summation.
fn pairwise_sum(a: &[f64]) -> f64 {
    let n = a.len();
    if n < 8 {
        return a.iter().fold(0.0, |s, &x| s + x);
    }
    if n <= 128 {
        let mut r = [0.0f64; 8];
        r.copy_from_slice(&a[..8]);
        let mut i = 8;
        while i < n - (n % 8) {
            for j in 0..8 {
                r[j] += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        while i < n {
            res += a[i];
            i += 1;
        }
        return res;
    }
    let mut n2 = n / 2;
    n2 -= n2 % 8;
    pairwise_sum(&a[..n2]) + pairwise_sum(&a[n2..])
}

// ------------------------------------------------------------------------------ parameters

fn secs(s: f64) -> String {
    if s < 1.0 {
        format!("{:.0} ms", s * 1000.0)
    } else {
        format!("{s:.2} s")
    }
}
fn x(v: f32) -> f64 {
    v as f64 / 1000.0
}
fn attack_text(v: f32) -> String {
    secs((101f64.powf(x(v)) - 1.0) * 0.05)
}
fn decay_text(v: f32) -> String {
    if v >= 1000.0 {
        "Hold".into()
    } else {
        secs((1001f64.powf(x(v)) - 1.0) * 0.12 + 0.05)
    }
}
fn release_text(v: f32) -> String {
    secs((101f64.powf(x(v)) - 1.0) * 0.025 + 0.01)
}
fn long_text(v: f32) -> String {
    if v >= 1000.0 {
        "Off".into()
    } else {
        secs((1001f64.powf(x(v)) - 1.0) * 0.12)
    }
}
fn cents(v: f32) -> String {
    format!("{:+} c", v.round() as i32)
}
fn signed(v: f32) -> String {
    format!("{:+}", v.round() as i32)
}
fn delay_time(v: f32) -> String {
    format!("{:.2} beats", v / 192.0)
}

const COLOURS: &[&str] = &["Saw", "Bright saw", "Brighter saw", "Dephased saw", "Dephased saw 2", "Squaretooth", "Squaretooth 2", "Mole", "Double saw", "Triple saw", "Triple saw 2", "Custom"];
const FILTERS: &[&str] = &["Classic low pass", "Classic band pass", "Classic band stop", "Classic high pass", "Crude low pass", "Crude band pass", "Crude band stop", "Crude high pass", "Hill low pass", "Leg low pass", "Hybrid low pass", "Snake low pass", "Fin low pass", "Leaky low pass", "Phaser", "Band phaser", "Flat band pass"];
const RESONANCES: &[&str] = &["Classic", "Spring", "Pedestal", "Sedge hat", "Wide bump", "Double cone", "Well", "Wormhole", "Noise"];
const PHASERS: &[&str] = &["Classic", "Triangle", "Eggs", "Deep", "Deeper", "Condom", "Twins", "Cascade", "Box", "Freq"];
const LFO_SHAPES: &[&str] = &["Sine", "Smooth saw", "Smooth pulse", "Saw", "Pulse", "Stairs", "Triangle", "Sickle", "Multisine", "Filter envelope", "Filter frequency", "Voice random", "Velocity", "Pitch"];
const CHORUSES: &[&str] = &["Off", "Classic", "Thick", "Deep", "Flanger", "Alt flanger", "Stereoized", "Modulation", "Surround", "Vibration"];

/// The device parameters: FL's raw integers, by FL's parameter number (knobs 0…99, then the
/// combos), then the pitch bend range.
static P: [ParamDesc; OWN] = [
    text("Phase randomness", -1000.0, 1000.0, 0.0, signed),
    int("Low harmonics protection", 0.0, 1024.0, 0.0),
    int("Sub harmonic 1", 0.0, 2048.0, 0.0),
    int("Sub harmonic 3", 0.0, 2048.0, 0.0),
    int("Sub harmonic 4", 0.0, 2048.0, 0.0),
    text("Timbre EQ band 1", -1024.0, 1024.0, 0.0, signed),
    text("Timbre EQ band 2", -1024.0, 1024.0, 0.0, signed),
    text("Timbre EQ band 3", -1024.0, 1024.0, 0.0, signed),
    text("Timbre EQ band 4", -1024.0, 1024.0, 0.0, signed),
    text("Timbre EQ band 5", -1024.0, 1024.0, 0.0, signed),
    text("Timbre EQ band 6", -1024.0, 1024.0, 0.0, signed),
    int("Harmonic mask 1", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 2", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 3", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 4", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 5", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 6", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 7", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 8", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 9", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 10", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 11", 0.0, 1000.0, 1000.0),
    int("Harmonic mask 12", 0.0, 1000.0, 1000.0),
    int("Harmonic mask mix", 0.0, 1000.0, 0.0),
    text("Mask mix LFO amount", -1000.0, 1000.0, 0.0, signed),
    int("Stereo tremolo depth", 0.0, 1000.0, 0.0),
    text("Volume attack", 0.0, 1000.0, 0.0, attack_text),
    text("Volume decay", 0.0, 1000.0, 1000.0, decay_text),
    text("Volume release", 0.0, 1000.0, 250.0, release_text),
    toggle("Velocity to attack", false),
    toggle("Release velocity to release", false),
    text("Pluck decay", 0.0, 1000.0, 1000.0, long_text),
    toggle("Velocity to pluck decay", false),
    toggle("Alternate pluck mode", false),
    toggle("Pluck uses harmonic mask", false),
    toggle("Pluck only on release", false),
    int("Master volume", 0.0, 2000.0, 1000.0),
    toggle("Velocity to volume", true),
    text("Master pitch", -2400.0, 2400.0, 0.0, cents),
    text("Detuning", -2400.0, 2400.0, 0.0, cents),
    text("Grittiness", -1000.0, 1000.0, 0.0, signed),
    int("Vibrato depth", 0.0, 1000.0, 0.0),
    text("Pitch LFO amount", -1000.0, 1000.0, 0.0, signed),
    toggle("Portamento", false),
    toggle("Monophonic", false),
    text("Portamento time", -1000.0, 1000.0, 0.0, signed),
    toggle("Velocity to portamento time", false),
    toggle("Adaptive filter envelope", true),
    text("Filter env attack", 0.0, 1000.0, 0.0, long_text),
    text("Filter env decay", 0.0, 1000.0, 500.0, long_text),
    text("Filter env attack slope", -1000.0, 1000.0, 0.0, signed),
    text("Filter env decay slope", -1000.0, 1000.0, -300.0, signed),
    text("Filter env amount", -1000.0, 1000.0, 0.0, signed),
    toggle("Velocity to filter env amount", false),
    int("Filter frequency", 0.0, 8192.0, 8192.0),
    choice("Filter scale", &["Oct", "Hz"], 0.0),
    int("Filter width", 0.0, 1000.0, 500.0),
    text("Key to filter frequency", -2000.0, 2000.0, 0.0, signed),
    text("Filter LFO amount", -1000.0, 1000.0, 0.0, signed),
    int("Resonance amount", 0.0, 1000.0, 0.0),
    choice("Resonance scale", &["Oct", "Hz"], 0.0),
    text("Resonance offset", -2400.0, 2400.0, 0.0, cents),
    int("Resonance self-oscillation", 0.0, 2048.0, 0.0),
    toggle("Adaptive resonance width", false),
    toggle("Track filter frequency motion", false),
    int("Unison order", 1.0, 9.0, 1.0),
    int("Unison panning", 0.0, 128.0, 128.0),
    int("Unison pitch thickness", 0.0, 256.0, 128.0),
    int("Unison phase", 0.0, 128.0, 64.0),
    int("Unison variation", 0.0, 128.0, 0.0),
    choice("Unison type", &["Classic", "Uniform", "Blurred"], 0.0),
    int("Phaser mix", 0.0, 1000.0, 0.0),
    choice("Phaser scale", &["Oct", "Hz", "Harmonics"], 0.0),
    int("Phaser width", 0.0, 10000.0, 0.0),
    text("Phaser width LFO amount", -1000.0, 1000.0, 0.0, signed),
    int("Phaser offset", 0.0, 999.0, 0.0),
    text("Phaser offset LFO amount", -1000.0, 1000.0, 0.0, signed),
    text("Phaser motion speed", -8000.0, 8000.0, 0.0, signed),
    text("Key to phaser offset", -2000.0, 2000.0, 0.0, signed),
    int("Harmonizer mix", 0.0, 1000.0, 0.0),
    int("Harmonizer width", 0.0, 1000.0, 0.0),
    text("Harmonizer width LFO amount", -1000.0, 1000.0, 0.0, signed),
    toggle("Velocity to harmonizer width", false),
    int("Harmonizer strength", 0.0, 1024.0, 0.0),
    choice("Harmonizer type", &["Oct up", "Oct up +1", "Oct up +2", "Harm up", "Harm up +1"], 0.0),
    choice("Harmonizer position", &["Pre-filter", "Pre-phaser", "Pre-pluck", "Final"], 0.0),
    choice("LFO shape", LFO_SHAPES, 0.0),
    toggle("Global LFO", false),
    int("LFO attack", 0.0, 1000.0, 0.0),
    text("LFO speed", -8000.0, 8000.0, 3000.0, signed),
    choice("Chorus type", CHORUSES, 0.0),
    int("Chorus mix", 0.0, 1000.0, 0.0),
    choice("Delay type", &["Off", "Classic", "Ping-pong", "Stereoized"], 0.0),
    int("Delay input level", 0.0, 1000.0, 0.0),
    int("Delay feedback", 0.0, 900.0, 0.0),
    text("Delay time", 0.0, 384.0, 0.0, delay_time),
    choice("Reverb type", &["Off", "Classic", "Large hall", "Cathedral", "The venue", "Drum room", "Small studio"], 0.0),
    int("Reverb wet level", 0.0, 1000.0, 0.0),
    int("Compression level", 0.0, 1000.0, 0.0),
    toggle("Velocity to unison pitch thickness", false),
    choice("Filter type", FILTERS, 0.0),
    choice("Resonance type", RESONANCES, 0.0),
    choice("Phaser type", PHASERS, 0.0),
    choice("Compression type", &["Off", "Limiting", "Warming", "Heating", "Distortion"], 0.0),
    choice("Timbre color", COLOURS, 0.0),
    toggle("Threaded", false),
    choice("Quality", &["Normal", "High", "Best"], 0.0),
    int("Pitch bend range", 0.0, 48.0, 2.0),
];

pub static HALCYON: Desc = Desc {
    id: "karvus.halcyon",
    name: "Halcyon",
    category: "Synth",
    instrument: true,
    help: "Additive synth that plays like a subtractive one: up to 524 harmonics shaped by a timbre colour, EQ and mask, a filter with resonance, a phaser, a harmonizer and a pluck, with envelopes, LFO, unison, glide, chorus, delay and reverb. Also plays the matching instrument of imported .flp projects.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Halcyon::new()),
};

/// FL's saved state (versions 4…12): version, 99 or 100 knobs, 7 combos, and from version 8
/// the Custom colour table (entry count, then amplitudes and phases as floats). Returns the
/// device parameters and the data block (the Custom table as f32 LE, empty when absent).
pub fn harmless_params(s: &[u8]) -> Option<(Vec<f32>, Vec<u8>)> {
    let i32_at = |o: usize| super::i32_at(s, o);
    let version = i32_at(0)?;
    if !(4..=12).contains(&version) {
        return None;
    }
    let count = if version < 9 { 99 } else { 100 };
    let tail = 4 + 4 * count;
    if s.len() < tail + 28 {
        return None;
    }
    let mut p: Vec<f32> = P.iter().map(|d| d.default).collect();
    for i in 0..KNOBS {
        p[i] = if i < count { i32_at(4 + 4 * i)? as f32 } else { 0.0 };
    }
    for i in 0..COMBOS {
        p[KNOBS + i] = i32_at(tail + 4 * i)? as f32;
    }
    for (v, d) in p.iter_mut().zip(P.iter()) {
        *v = v.clamp(d.min, d.max);
    }
    let mut data = Vec::new();
    if version >= 8 {
        if let Some(entries) = i32_at(tail + 28) {
            let at = tail + 32;
            if entries > 0 && s.len() >= at + 8 * entries as usize {
                let floats = (2 * entries as usize).min(CUSTOM);
                for k in 0..floats {
                    let v = f32::from_le_bytes(s[at + 4 * k..at + 4 * k + 4].try_into().ok()?);
                    data.extend(if v.is_finite() { v } else { 0.0 }.to_le_bytes());
                }
                data.resize(4 * CUSTOM, 0);
            }
        }
    }
    Some((p, data))
}

// ------------------------------------------------------------------------------ tables

#[derive(Clone, Copy)]
struct Shape {
    n: usize,
    origin: f64,
}

fn shape_of(code: usize) -> Shape {
    let (n, origin) = match code {
        0 => (2048, 0.0),
        1 | 2 => (4096, 2047.5),
        3 => (2048, 2047.0),
        4 => (1024, 0.0),
        5 | 6 => (2048, 1023.5),
        7 => (1024, 1023.0),
        8 => (682, 0.0),
        9 => (1024, 0.0),
        10 => (1365, 0.0),
        11 => (1024, 0.0),
        12 => (4096, 2047.5),
        13 => (1024, 0.0),
        14 | 15 => (4096, 2047.5),
        16 => (2048, 1023.5),
        100 => (1024, 511.5),
        101 => (682, 340.5),
        102 => (341, 170.0),
        103 => (512, 255.5),
        104 => (2048, 1023.5),
        105 => (1536, 767.5),
        106 => (768, 383.5),
        107 | 108 => (1024, 511.5),
        _ => (2048, 0.0),
    };
    Shape { n, origin }
}

fn l72(d: f64) -> f64 {
    10f64.powf(-72.0 * d / 20.0) * (1.0 - d.powf(16.0))
}

fn build_shape(code: usize) -> Vec<f64> {
    let nn = shape_of(code).n;
    let ni = nn as i64;
    let mut t = vec![0.0f64; nn];
    for i in 0..ni {
        let x = i as f64 / (ni - 1) as f64;
        let v = match code {
            0 => l72(x),
            1 | 2 | 103 => {
                let d = 1.0 - (1.0 - ((i + ni / 2) % ni) as f64 * 2.0 / ni as f64).abs();
                if code != 2 {
                    l72(d)
                } else {
                    1.0 - l72(d)
                }
            }
            3 => l72(1.0 - x),
            4 => (PI * x / 2.0).cos().powf(4.0),
            5 => (PI * x).sin().powf(4.0),
            6 => (PI * x).cos().powf(4.0),
            7 => (PI * x / 2.0).sin().powf(4.0),
            8 => (PI * x / 2.0).cos(),
            9 => 0.00075 * (1001f64.powf(1.0 - x) - 1.0) + 0.25 * (1.0 - x),
            10 => l72(1.0 - (PI * x / 2.0).cos()),
            11 => (1.5 * PI * (1.0 - x)).sin().powf(2.0) * (PI * x / 2.0).cos().powf(2.0),
            12 => {
                if i < ni / 2 {
                    (1.0 - (1.0 + (2.0 * PI * x).cos()) / 4.0).powf(2.0)
                } else {
                    l72((i - ni / 2) as f64 / (ni - 1) as f64 * 2.0)
                }
            }
            13 => 10f64.powf(-0.9 * (PI * x / 2.0).sin().powf(2.0)),
            14 => (4.0 * PI * x).cos().powf(4.0),
            15 => {
                let b = (PI * x).sin().powf(2.0);
                (6.0 * PI * x).cos().powf(4.0) * b * b + 0.125 * b
            }
            100 | 108 => (PI * x).sin().powf(6.0),
            105 => (2.0 * PI * x).sin().powf(8.0),
            16 | 102 | 104 => {
                let m = ni / 3;
                let j = i.min(ni - 1 - i);
                if j < m {
                    (PI * j as f64 * 0.5 / m as f64).sin().powf(4.0)
                } else {
                    1.0
                }
            }
            101 | 107 => {
                let c = ni / 2;
                let z = (2 * (i - c)) as f64 / (ni - 1) as f64 * 2.0 * PI;
                let sinc = if i != c { z.sin() / z } else { 1.0 };
                if code == 101 {
                    sinc * (PI * x).sin().powf(2.0)
                } else {
                    -sinc * (PI * x).sin().powf(2.0).powf(0.125)
                }
            }
            106 => -(1.0 - ((i - ni / 2) as f64).abs() / (ni as f64 / 2.0)).powf(2.0),
            _ => 0.0,
        };
        t[i as usize] = v;
    }
    let rms = match code {
        100 => 7,
        101 => 9,
        102 => 10,
        103 => 18,
        104 | 105 => 5,
        107 => 10,
        108 => 7,
        _ => 0,
    };
    if rms != 0 {
        let sq: Vec<f64> = t.iter().map(|v| v * v).collect();
        let norm = (pairwise_sum(&sq) / nn as f64).sqrt();
        for v in &mut t {
            *v = *v * rms as f64 / norm;
        }
    }
    for v in &mut t {
        *v = f32r(*v);
    }
    t
}

const PHASER_SIZE: [usize; 10] = [1024, 1024, 1024, 1024, 1024, 1024, 2048, 2048, 2048, 2048];
const PHASER_F18: [f64; 10] = [1024.0, 1024.0, 1024.0, 1024.0, 1024.0, 1024.0, 2048.0, 2048.0, 2048.0, 2048.0];
const PHASER_F1C: [f64; 10] = [1024.0, 1024.0, 1024.0, 1024.0, 1024.0, 1024.0, 1024.0, 512.0, 2048.0, 2048.0];

fn l72f(d: f64) -> f64 {
    let e = ((d * -72.0) as f32) * ((10f64.ln() / 20.0) as f32);
    ((e as f64).exp() as f32 as f64) * (1.0 - d.powf(16.0))
}

fn build_phaser(kind: usize) -> Vec<f64> {
    let n = PHASER_SIZE[kind];
    let ni = n as i64;
    let mut t = vec![0.0f64; n];
    let th = |i: i64, shift: i64| 2.0 * PI * ((i + shift) % ni) as f64 / ni as f64;
    for i in 0..ni {
        let out = &mut t[i as usize];
        match kind {
            0 => *out = th(i, 3 * ni / 4).sin() + 1.0,
            1 => {
                let v = (1.0 - ((i + ni / 2) % ni) as f64 * (2.0 / ni as f64)).abs();
                *out = v * v;
            }
            2 => *out = (i as f64 * PI / ni as f64).sin(),
            3 => {
                let s = th(i, 3 * ni / 4).sin() * 0.5 + 0.5;
                *out = s.powf(3.0).powf(2.0);
            }
            4 => {
                let a = 1.0 - (1.0 - ((i + ni / 2) % ni) as f64 * (2.0 / ni as f64)).abs();
                *out = l72f(a);
            }
            5 => {
                let s = (th(i, 3 * ni / 4).sin() * 0.5 + 0.5).powf(2.0);
                *out = l72f(1.0 - s * s);
            }
            6 => {
                let a = 1.0 - (th(i, ni / 4).sin() * 0.5 + 0.5);
                let t1 = l72f(a);
                let b = th(i, 3 * ni / 4).sin() * 0.5 + 0.5;
                let t2 = l72f(1.0 - b * b);
                *out = f32r(t1) + t2 * 4.0;
            }
            9 => *out = th(i, 3 * ni / 4).sin(),
            _ => {}
        }
    }
    if kind == 7 {
        let l50 = 1.0 / (ni - 1) as f64;
        for i in 0..ni {
            t[((i + ni / 8) % ni) as usize] = (((4.0 * i as f64 * l50 + 0.75) * 2.0 * PI).sin() + 1.0) * (1.0 - i as f64 * l50);
        }
    }
    if kind == 8 {
        for i in 0..ni / 2 {
            let s = (((i + 3 * ni / 8) % ni) as f64 * (4.0 * PI / ni as f64)).sin();
            let e = (f32r(1.0 - s.abs()) * 1000001f64.ln()).exp();
            let f = (1.0 - f32r(e - 1.0) / 1000000.0) * sgn(s) + 1.0;
            t[(i + ni / 4) as usize] = f.powf(3.0);
        }
    }
    for v in &mut t {
        *v = f32r(*v);
    }
    let sq: Vec<f64> = t.iter().map(|v| v * v).collect();
    let r = (pairwise_sum(&sq) / n as f64).sqrt();
    if r > 0.0 {
        let k = f32r(1.0 / r);
        for v in &mut t {
            *v = f32r(*v * k);
        }
    }
    let first = t[0];
    t.push(first); // periodic: the interpolated read uses entry N = entry 0
    t
}

struct Tables {
    filter: Vec<Vec<f64>>,
    resonance: Vec<Vec<f64>>,
    phaser: Vec<Vec<f64>>,
    base_ratio: [f64; BANK],
    eq: [[f64; BANK]; 6],
    lhp: [f64; 8],
    smooth_saw: [f32; 12],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Box<Tables>> = OnceLock::new();
    T.get_or_init(|| {
        let mut base_ratio = [0.0f64; BANK];
        base_ratio[0] = 1.0;
        base_ratio[1] = 0.5;
        base_ratio[2] = 1.5;
        base_ratio[3] = 2.5;
        for k in 1..=HARMONICS {
            base_ratio[k + 3] = k as f64;
        }
        let mut eq = [[0.0f64; BANK]; 6];
        for (k, row) in eq.iter_mut().enumerate() {
            for i in 0..BANK {
                let lr = base_ratio[i].log2();
                let kk = k as f64;
                let mut w = ((PI * (lr - kk).clamp(-1.0, 1.0)).cos() + 1.0) / 2.0;
                if (k == 0 && lr - kk < 0.0) || (k == 5 && lr - kk > 0.0) {
                    w = 1.0;
                }
                row[i] = w;
            }
        }
        let mut lhp = [0.0f64; 8];
        for (i, l) in lhp.iter_mut().enumerate() {
            let r = base_ratio[i].max(1.0);
            *l = (((PI * r.log2() / 5f64.log2()).cos() + 1.0) / 2.0).powf(5.0);
        }
        let mut smooth_saw = [0.0f32; 12];
        for k in 1..=12 {
            let kf = k as f64;
            smooth_saw[k - 1] = ((-11.148862085948322 / kf) * ((kf * 0.2617993877991494).sin() / kf).powf(2.0)) as f32;
        }
        Box::new(Tables {
            filter: (0..17).map(build_shape).collect(),
            resonance: (0..9).map(|c| build_shape(100 + c)).collect(),
            phaser: (0..10).map(build_phaser).collect(),
            base_ratio,
            eq,
            lhp,
            smooth_saw,
        })
    })
}

/// Nearest entry (quality <= 1) or linear interpolation (quality 2) of a filter / resonance shape.
#[inline(always)]
fn shape_read(t: &[f64], mut x: f32, interpolate: bool) -> f64 {
    let n = t.len();
    if x.is_nan() {
        x = 0.0;
    } else if x.is_infinite() {
        x = if x > 0.0 { (n - 1) as f32 } else { -1.0 };
    }
    if !interpolate {
        return t[rintf(x.clamp(0.0, (n - 1) as f32)) as usize];
    }
    let i = to_i64(rintf(x - 0.5) as f64);
    let fr = (x - i as f32) as f64;
    if i < 0 {
        return t[0];
    }
    if i >= n as i64 - 1 {
        return t[n - 1];
    }
    let i = i as usize;
    f32r(t[i] * (1.0 - fr) + t[i + 1] * fr)
}

fn g3(v: f64) -> f64 {
    if v == 1.0 {
        1.0
    } else {
        f32r(((f32r(v) * 3f64.ln()).exp() - 1.0) * 0.5)
    }
}
fn g11(v: f64) -> f64 {
    if v == 1.0 {
        1.0
    } else {
        f32r(((f32r(v) * 11f64.ln()).exp() - 1.0) * 0.1)
    }
}

/// Colour amplitude and phase (cycles) at the 0-based harmonic index x (0.5 / 1.5 for Sub 3 / 4).
fn colour_entry(colour: i32, x: f64, custom: Option<&[f32]>) -> (f64, f64) {
    let t = x as i64;
    let mut a: f64;
    let mut ph = 0.0f64;
    match colour {
        7 => {
            a = (((1.0 / (x + 1.0)) * 7f64.ln()).exp() - 1.0) * 0.2916666666666667;
            ph = (t & 1) as f64 * 0.75;
        }
        1 => a = 0.5f64.sqrt() / (x * 0.5 + 1.0),
        2 => a = 0.5 / (x * 0.25 + 1.0),
        5 | 6 => {
            if t & 1 == 0 {
                a = 1.1 / (x + 1.0);
            } else {
                a = if colour == 5 { 1.1 / ((x + 1.0) * x) } else { (1.1 / (x + 1.0)) * (1.0 / f32r(x.powf(0.2))) };
                ph = 0.25;
            }
        }
        8 => {
            a = f32r(0.5 / (x + 1.0));
            if t & 1 != 0 {
                a += 0.5 / (x * 0.5 + 1.0);
            }
        }
        9 => {
            a = f32r(1.0 / ((x + 1.0) * 3.0));
            if t & 1 != 0 {
                a = f32r(a + 1.0 / ((x * 0.5 + 1.0) * 3.0));
            }
            if t & 3 == 3 {
                a += 1.0 / ((x * 0.25 + 1.0) * 3.0);
            }
        }
        10 => {
            a = f32r(0.5 / (x + 1.0));
            if t & 1 != 0 {
                a = f32r(a + 0.25 / (x * 0.5 + 1.0));
            }
            if t & 3 == 3 {
                a += 0.125 / (x * 0.25 + 1.0);
            }
        }
        11 => {
            let i = rint(x) as usize; // Sub 3 -> entry 0, Sub 4 -> entry 2
            return match custom {
                Some(c) => (c[i] as f64, c[i + HARMONICS] as f64),
                None => (0.0, 0.0),
            };
        }
        _ => {
            a = 1.0 / (x + 1.0);
            if colour == 3 {
                ph = (t & 1) as f64 * 0.25;
            }
            if colour == 4 {
                ph = if t & 3 == 1 { 0.5 } else { 0.0 };
            }
        }
    }
    (f32r(a), f32r(ph))
}

/// IPP's uniform generator, as LYNX restates it.
struct Uniform {
    e0: i32,
    e1: i32,
    e2: i32,
    borrow: i32,
    l: u32,
}

impl Uniform {
    fn new(seed: u32) -> Self {
        const A: u32 = 69069;
        const C: u32 = 0x3c6e_f373;
        let s1 = seed.wrapping_mul(A).wrapping_add(C);
        Self { e0: s1.wrapping_mul(A).wrapping_add(C) as i32, e1: s1 as i32, e2: seed as i32, borrow: -1, l: 0x436c_bae9 }
    }
    fn next(&mut self) -> i32 {
        let mut v = (self.e1 as u32).wrapping_sub(self.e0 as u32).wrapping_add(self.borrow as u32) as i32;
        self.borrow = if v < 0 { -1 } else { 0 };
        if v < 0 {
            v = (v as u32).wrapping_sub(18) as i32;
        }
        self.e0 = self.e1;
        self.e1 = self.e2;
        self.e2 = v;
        self.l = self.l.wrapping_mul(69069).wrapping_add(0x3c6e_f373);
        (v as u32).wrapping_add(self.l) as i32
    }
    fn state(&self) -> u32 {
        self.e2 as u32
    }
}

// ------------------------------------------------------------------------------ patch

/// Everything derived from the raw settings, the rate, the quality and the tempo.
struct Patch {
    p: [i32; 100],
    t: [i32; 7],
    fs: f64,
    quality: i32,
    block: i32,
    a570: [f64; BANK],
    p598: [f64; BANK],
    ratio: [f64; BANK],
    grit_table: [f64; BANK],
    mask: [f64; 12],
    mix: f64,
    mix_lfo: f64,
    lhp: f64,
    d: f64,
    grit: f64,
    master_vol: f64,
    gain580: [f64; 4],
    pitch_offset: i32,
    a: f64,
    dn: f64,
    r: f64,
    ftype: usize,
    rtype: usize,
    ph_type: usize,
    w: f64,
    lo: f64,
    hi: f64,
    knob: f64,
    kt: f64,
    fcut_scale: f64,
    env_amount: f64,
    lfo_cut: f64,
    adaptive: bool,
    fe_attack: f64,
    fe_decay: f64,
    curve_attack: [f64; 3],
    curve_decay: [f64; 3],
    knob_c: f64,
    motion_c: f64,
    noise_length: f64,
    noise_step: f64,
    r_offset: f64,
    r_mul: f64,
    r_k: f64,
    r_c: f64,
    lfo_shape: i32,
    lfo_global: bool,
    lfo_attack: f64,
    lfo_inc: f64,
    lfo_p13: f64,
    lfo_pitch: f64,
    vib: f64,
    vib_inc: f64,
    vib_r: f64,
    unison: usize,
    uni_gain: f64,
    uni_s: f64,
    uni_phase: f64,
    ph_rand: f64,
    kamp: f64,
    host_ev5: f64,
    host_ev4: f64,
    pluck_t: f64,
    pluck_num: f64,
    pluck_start: i64,
    porta: f64,
    trem: f64,
    trem_inc: f64,
    trem_s: f64,
    max_step: f64,
    trem_m: i64,
    hz_mix2: f64,
    hz_w: f64,
    hz_wl: f64,
    hz_strength: f64,
    hz_type: [i32; 4],
    ph_mix: f64,
    ph_w: f64,
    ph_wl: f64,
    ph_ol: f64,
    ph_inc: f64,
}

fn curve(x: f64) -> [f64; 3] {
    if x == 0.0 {
        return [0.0; 3];
    }
    let q = f32r(f32r((x.abs() * 1000001f64.ln()).exp() - 1.0) * 1f64.copysign(x));
    [q, f32r(1.0 / q.abs()), f32r((q.abs() + 1.0).ln())]
}

fn curve_value(rec: &[f64; 3], t: f64) -> f64 {
    let [q, a, b] = *rec;
    if q == 0.0 {
        t
    } else if q > 0.0 {
        f32r(1.0 - (((1.0 - t) * b).exp() - 1.0) * a)
    } else {
        f32r(((t * b).exp() - 1.0) * a)
    }
}

impl Patch {
    fn new() -> Box<Self> {
        Box::new(Self {
            p: [0; 100],
            t: [0; 7],
            fs: 44100.0,
            quality: 0,
            block: 88,
            a570: [0.0; BANK],
            p598: [0.0; BANK],
            ratio: [0.0; BANK],
            grit_table: [0.0; BANK],
            mask: [0.0; 12],
            mix: 0.0,
            mix_lfo: 0.0,
            lhp: 0.0,
            d: 1.0,
            grit: 0.0,
            master_vol: 0.0,
            gain580: [0.0; 4],
            pitch_offset: 0,
            a: 0.0,
            dn: -1.0,
            r: 0.0,
            ftype: 0,
            rtype: 100,
            ph_type: 0,
            w: 1024.0,
            lo: 0.0,
            hi: 0.0,
            knob: 0.0,
            kt: 0.0,
            fcut_scale: 0.0,
            env_amount: 0.0,
            lfo_cut: 0.0,
            adaptive: false,
            fe_attack: 0.0,
            fe_decay: 0.0,
            curve_attack: [0.0; 3],
            curve_decay: [0.0; 3],
            knob_c: 0.0,
            motion_c: 0.0,
            noise_length: 0.0,
            noise_step: 0.0,
            r_offset: 0.0,
            r_mul: 1.0,
            r_k: 1024.0,
            r_c: -0.125,
            lfo_shape: 0,
            lfo_global: false,
            lfo_attack: 0.0,
            lfo_inc: 0.0,
            lfo_p13: 0.0,
            lfo_pitch: 0.0,
            vib: 0.0,
            vib_inc: 0.0,
            vib_r: 0.0,
            unison: 1,
            uni_gain: 1.0,
            uni_s: 0.0,
            uni_phase: 0.0,
            ph_rand: 0.0,
            kamp: 0.0,
            host_ev5: 1.0,
            host_ev4: 0.0,
            pluck_t: -1.0,
            pluck_num: 0.0,
            pluck_start: 0,
            porta: 0.0,
            trem: 0.0,
            trem_inc: 0.0,
            trem_s: 0.0,
            max_step: 0.0,
            trem_m: 0,
            hz_mix2: 0.0,
            hz_w: 0.0,
            hz_wl: 0.0,
            hz_strength: 0.0,
            hz_type: [0; 4],
            ph_mix: 0.0,
            ph_w: 0.0,
            ph_wl: 0.0,
            ph_ol: 0.0,
            ph_inc: 0.0,
        })
    }

    fn xk(&self, i: usize) -> f64 {
        f32r(self.p[i] as f64 * milli())
    }

    /// `raw`: the 100 knobs then the 7 combos; `custom`: the Custom colour table.
    fn build(&mut self, raw: &[f32], custom: Option<&[f32]>, rate: f64, bpm: f64) {
        let tab = tables();
        let ln2 = ln2();
        for i in 0..100 {
            self.p[i] = if raw[i].is_finite() { raw[i].round() as i32 } else { 0 };
        }
        for i in 0..7 {
            self.t[i] = if raw[100 + i].is_finite() { raw[100 + i].round() as i32 } else { 0 };
        }
        let p = self.p;
        self.fs = rate;
        self.quality = self.t[6].clamp(0, 2);
        let fsf = self.fs;
        const CONTROL: [f64; 3] = [88.0, 44.0, 8.0];
        self.block = 4.max(rint(CONTROL[self.quality as usize] / 4.0 * (44100.0 / self.fs)) as i32 * 4);
        let block = self.block as f64;

        // colour × timbre EQ and colour phases
        let colour = self.t[4];
        let mut a = [0.0f64; BANK];
        for i in 0..HARMONICS {
            let (am, ph) = colour_entry(colour, i as f64, custom);
            a[i + 4] = am;
            self.p598[i + 4] = ph;
        }
        a[0] = 1.0;
        self.p598[0] = 0.0;
        a[1] = a[4];
        self.p598[1] = self.p598[4];
        (a[2], self.p598[2]) = colour_entry(colour, 0.5, custom);
        (a[3], self.p598[3]) = colour_entry(colour, 1.5, custom);
        let mut g = [0.0f64; 6];
        for (k, gk) in g.iter_mut().enumerate() {
            *gk = g3(f32r((p[k + 5] + 1024) as f64 * 0.0009765625));
        }
        for i in 0..BANK {
            let mut w = tab.eq[0][i] * g[0];
            for k in 1..6 {
                w += tab.eq[k][i] * g[k];
            }
            self.a570[i] = f32r(a[i] * w);
        }
        for j in 0..12 {
            let v = p[j + 11];
            self.mask[j] = if v != 0 { g11(self.xk(11 + j).abs()).copysign(v as f64) } else { 0.0 };
        }
        self.mix = self.xk(23);
        self.mix_lfo = self.xk(24);
        self.lhp = g11(f32r(p[1] as f64 * 0.0009765625));
        self.gain580 = [f32r(p[62] as f64 * 0.00390625), f32r(p[2] as f64 * 0.0009765625), f32r(p[3] as f64 * 0.0009765625), f32r(p[4] as f64 * 0.0009765625)];
        self.d = (p[39] as f64 * 0.0008333333333333334 * ln2).exp();
        self.ratio = tab.base_ratio;
        for k in 0..HARMONICS {
            self.ratio[k + 4] = 1.0 + k as f64 * self.d;
        }
        self.ratio[2] = self.d * 0.5 + 1.0;
        self.ratio[3] = self.d * 1.5 + 1.0;
        for i in 0..BANK {
            self.grit_table[i] = ((self.ratio[i] - 1.0) * 0.41887902047863906).sin();
        }
        self.grit_table[0] = 0.0;
        let xg = f32r(p[40] as f64 * milli());
        self.grit = f32r(f32r(if xg != 0.0 { ((xg.abs() * 65f64.ln()).exp() - 1.0) * 1f64.copysign(xg) } else { 0.0 }) * -0.0125);
        let x36 = self.xk(36);
        self.master_vol = f32r((if x36 == 1.0 { 1.0 } else { f32r(((x36 * 3f64.ln()).exp() - 1.0) * 0.5) }) * 0.75);
        self.pitch_offset = p[38] - 1200;
        self.a = f32r(f32r(fsf) * f32r((self.xk(26) * 101f64.ln()).exp() - 1.0)) * 0.05;
        self.dn = if p[27] >= 1000 { -1.0 } else { fsf * (f32r((self.xk(27) * 1001f64.ln()).exp() - 1.0) * 0.11995 + 0.05) };
        self.r = fsf * (f32r((self.xk(28) * 101f64.ln()).exp() - 1.0) * 0.024900000000000002 + 0.01);

        // filter
        self.ftype = self.t[0].clamp(0, 16) as usize;
        self.w = f32r(((1.0 - p[56] as f64 * 0.004) * ln2).exp() * 1024.0);
        let m = f32r(682.6666666666666 / self.w);
        let (el, er) = match self.ftype {
            1 | 2 | 5 | 6 | 14 | 15 | 16 => (1.0, 1.0),
            3 | 7 => (0.0, 1.0),
            _ => (1.0, 0.0),
        };
        let m1 = f32r(m * el);
        let m2 = f32r(m * er);
        self.lo = f32r(f32r(440.0 * 2f64.powf(-31.0 / 12.0)).ln() / ln2 - (m1 - m1.min(1.0)));
        self.hi = f32r(17000f64.ln() / ln2 + (m2 - m2.min(1.0)));
        self.knob = f32r(self.lo + p[54] as f64 * 0.0001220703125 * f32r(self.hi - self.lo));
        self.kt = self.xk(57);
        self.fcut_scale = f32r(f32r(self.hi - self.lo) * 0.5);
        self.adaptive = p[47] > 0;
        self.env_amount = if self.adaptive { self.xk(52) } else { f32r(self.xk(52) * f32r(self.hi - self.lo)) };
        self.lfo_cut = f32r(self.xk(58) * 6.0);
        let (x48, x49) = (self.xk(48), self.xk(49));
        self.fe_attack = if p[48] >= 1000 { 0.0 } else { f32r(1.0 / (fsf * f32r((x48 * 1001f64.ln()).exp() - 1.0) * 0.12 + 1.0)) };
        self.fe_decay = if p[49] >= 1000 { 0.0 } else { f32r(-1.0 / (fsf * f32r((x49 * 1001f64.ln()).exp() - 1.0) * 0.12 + 1.0)) };
        self.curve_attack = curve(self.xk(50));
        self.curve_decay = curve(self.xk(51));
        self.knob_c = f32r((ln001() / (fsf * 0.1 / block)).exp());
        self.motion_c = f32r((ln001() / (fsf * 1.25 / block)).exp());

        // resonance
        self.rtype = 100 + self.t[1].clamp(0, 8) as usize;
        self.noise_length = f32r((f32r((p[61] + 2400) as f64 * 0.00020833333333333335) * 201f64.ln()).exp() - 1.0) * 2.4900226757369612 + 1.9954648526077097;
        self.noise_step = block / (self.noise_length * 0.001 * fsf);
        self.r_offset = f32r(p[61] as f64 * 0.0008333333333333334);
        self.r_mul = f32r((self.r_offset * ln2).exp());
        let (hz_scale, adaptive_width) = (p[60] != 0, p[63] > 0);
        self.r_k = if hz_scale {
            if adaptive_width {
                71.0389328
            } else {
                0.384
            }
        } else if adaptive_width {
            94718.5703
        } else {
            1024.0
        };
        self.r_c = if hz_scale {
            if adaptive_width {
                0.5
            } else {
                -1.5
            }
        } else if adaptive_width {
            0.875
        } else {
            -0.125
        };

        // LFO, vibrato
        self.lfo_shape = p[86];
        self.lfo_global = p[87] > 0;
        self.lfo_attack = f32r(1.0 / (fsf * f32r((self.xk(88) * 101f64.ln()).exp() - 1.0) * 0.05 + 1.0));
        let tempo = f32r(bpm as f32 as f64 / (self.fs * 3840.0) as f32 as f64);
        let v89 = p[89];
        self.lfo_inc = sgn(v89 as f64) * (f32r(v89.abs() as f64 * milli()) * ln2).exp() * tempo;
        self.lfo_p13 = f32r(v89 as f64 * 0.6 + 1200.0);
        let x42 = self.xk(42);
        self.lfo_pitch = f32r(f32r(if x42 != 0.0 { ((x42.abs() * 101f64.ln()).exp() - 1.0) * 1f64.copysign(x42) } else { 0.0 }) * 12.0);
        self.vib = f32r(p[41] as f64 * 0.075);
        self.vib_inc = f32r(6.0 / fsf);
        self.vib_r = f32r(3.0 / fsf);

        // unison
        self.unison = p[65].clamp(1, 9) as usize;
        let n = self.unison as f64;
        self.uni_gain = if self.unison == 1 { 1.0 } else { f32r(1.0 - f32r((f32r(1.0 - 1.0 / n) * 3f64.ln()).exp() - 1.0) * 0.5) };
        self.uni_s = f32r(f32r((f32r(p[67] as f64 * 0.00390625) * 41f64.ln()).exp() - 1.0) * 1.875);
        self.uni_phase = f32r(p[68] as f64 * 0.0078125);
        let x0 = f32r(p[0] as f64 * milli());
        self.ph_rand = f32r(f32r(x0 * x0) * sgn(p[0] as f64));
        self.kamp = f32r((ln001() / (0.01 * fsf)).exp());

        // pluck
        self.pluck_t = if p[31] >= 1000 { -1.0 } else { f32r((self.xk(31) * 1001f64.ln()).exp() - 1.0) * 0.11975 };
        self.pluck_num = ln001() * block * (1.0 / fsf);
        self.pluck_start = 1 - rint(fsf * 0.002 / block) as i64;

        // portamento: blocks; the sign selects exponential (> 0) or linear (< 0)
        let x45 = self.xk(45);
        self.porta = f32r(f32r(f32r(sgn(x45) * self.fs) * f32r((x45.abs() * 41f64.ln()).exp() - 1.0)) / (block * 26.666666666666668));

        // stereo tremolo
        self.trem = self.xk(25);
        self.trem_inc = f32r(2.5 / fsf);
        self.trem_m = rint(fsf * 0.1) as i64;
        self.trem_s = f32r(1.0 / (self.trem_m + 1) as f64);
        self.max_step = f32r(0.001 * (44100.0 / fsf));

        // harmonizer
        let hm = f32r(p[79] as f64 * milli());
        self.hz_mix2 = f32r(hm * hm);
        self.hz_w = f32r(p[80] as f64 * milli());
        self.hz_wl = f32r(p[81] as f64 * milli());
        self.hz_strength = f32r((p[83] as f64 * 0.00390625 * ln2).exp() * 1.3310003559094952);
        const HZ: [[i32; 4]; 5] = [[-1, 0, 2, 5], [0, 0, 2, 5], [1, 0, 2, 5], [-1, 1, 1, 10], [0, 2, 1, 10]];
        self.hz_type = HZ[p[84].clamp(0, 4) as usize];

        // phaser
        self.ph_type = self.t[2].clamp(0, 9) as usize;
        self.ph_mix = f32r(p[71] as f64 * milli());
        self.ph_w = f32r(p[73] as f64 * 0.0001);
        self.ph_wl = f32r(p[74] as f64 * 0.0005);
        self.ph_ol = f32r(p[76] as f64 * 0.0005);
        let v77 = p[77];
        self.ph_inc = sgn(v77 as f64) * (f32r(v77.abs() as f64 * milli()) * ln2).exp() * tempo;
    }
}

// ------------------------------------------------------------------------------ envelope

#[derive(Clone, Copy, Default)]
struct Smooth {
    c: f64,
    s: f64,
}

impl Smooth {
    fn set_n(&mut self, n: f64) {
        self.c = if n > 0.0 { (ln001() / n.max(1.0)).exp() } else { 0.0 };
    }
    fn run(&mut self, y: &mut [f64]) {
        let mut st = self.s;
        for v in y.iter_mut() {
            let x = f32r(*v);
            st = x + (st - x) * self.c;
            *v = f32r(st);
        }
        self.s = if st.abs() >= 5.960464477539063e-08 { st } else { 0.0 };
    }
    fn run_zero(&mut self, y: &mut [f64]) {
        let mut st = self.s;
        for v in y.iter_mut() {
            st = 0.0 + (st - 0.0) * self.c;
            *v = f32r(st);
        }
        self.s = if st.abs() >= 5.960464477539063e-08 { st } else { 0.0 };
    }
}

#[derive(Clone, Copy, Default)]
struct AmpEnv {
    out: Smooth,
    dec: Smooth,
    fs: f64,
    slope: f64,
    last: f64,
    last_out: f64,
    n30: i64,
    cnt: i64,
    end: i64,
    state: i32,
}

impl AmpEnv {
    fn start(&mut self, p: &Patch, vel: f64, variation: f64) {
        self.fs = p.fs;
        self.out = Smooth::default();
        self.dec = Smooth::default();
        let mut a = p.a * variation;
        if p.p[29] > 0 {
            a *= 1.0 - 1f64.min(f32r(vel * 1.125));
        }
        let zero = a <= 0.0;
        self.n30 = rint(self.fs * 0.03) as i64;
        let na = a.min(self.n30 as f64);
        self.out.set_n(na);
        self.state = 1;
        self.cnt = 1;
        let a02 = self.fs * 0.2;
        if a < a02 {
            let d = 1.0 - a / a02;
            self.cnt = rint(a02 * d * d) as i64 + 1;
            a = a02;
        }
        self.end = rint(a + na) as i64 + 1;
        self.slope = 1.0 / (a + 1.0);
        self.out.s = if zero { 1.0 } else { 0.0 };
        self.last = f32r(self.cnt as f64 * self.slope);
        self.last_out = 1.0;
    }

    fn release(&mut self) {
        if self.state < 6 {
            self.state = 6;
            self.end = -1;
        }
    }

    /// The 30 ms declick fade, after which the record is removed.
    fn kill(&mut self) {
        self.state = 9;
        self.cnt = 0;
        self.end = self.n30;
        self.out.set_n(self.n30 as f64);
        self.dec.c = 0.0;
    }

    fn render(&mut self, p: &Patch, res: &mut [f64]) {
        let n = res.len();
        let mut k = 0usize;
        while k < n {
            if self.end <= self.cnt {
                if self.end == -1 {
                    self.out.set_n(self.n30 as f64);
                    self.dec.set_n(p.r * if p.p[30] > 0 { p.host_ev5 } else { 1.0 });
                } else if self.state < 9 {
                    self.out.set_n(self.fs * 0.08);
                    if p.dn >= 0.0 {
                        self.dec.set_n(p.dn);
                    } else {
                        self.dec.c = 1.0;
                    }
                    self.state = self.state.max(3);
                } else {
                    self.state = 10;
                }
                self.dec.s = self.last;
                self.end = 0x7fff_ffff;
            }
            let m = ((self.end - self.cnt) as usize).min(n - k);
            let raw = &mut res[k..k + m];
            if self.state < 3 {
                let off = (self.cnt as f64 * self.slope) as f32;
                let sl = self.slope as f32;
                for (j, r) in raw.iter_mut().enumerate() {
                    *r = (off + j as f32 * sl).min(1.0) as f64;
                }
            } else {
                self.dec.run_zero(raw);
            }
            self.last = raw[m - 1];
            self.out.run(raw);
            self.cnt += m as i64;
            k += m;
        }
        self.last_out = res[n - 1];
    }
}

/// Plugin-wide running state shared by the voices.
#[derive(Clone, Copy, Default)]
struct Globals {
    vib_phase: f64,
    lfo_phase: f64,
    ph_phase: f64,
    counter: i64,
}

impl Globals {
    fn advance(&mut self, p: &Patch, n: usize) {
        self.lfo_phase += p.lfo_inc * n as f64;
        self.ph_phase = modf((self.ph_phase + p.ph_inc * n as f64) * 0.25) * 4.0;
        self.vib_phase = f32r(modf(f32r(self.vib_phase + f32r(p.vib_inc * n as f32 as f64))));
        self.counter += n as i64;
    }
}

const UNISON_TABLE: [[f32; 9]; 3] = [
    [0.877, 1.069, 0.929, 1.181, 1.031, 1.129, 0.887, 1.117, 0.977],
    [1.0; 9],
    [0.890_471_935_272_216_8, 1.076_426_267_623_901_4, 0.911_577_045_917_511, 1.102_535_843_849_182_1, 1.034_126_162_528_991_7, 1.166_861_176_490_783_7, 0.853_970_944_881_439_2, 1.206_272_602_081_298_8, 1.0],
];

// ------------------------------------------------------------------------------ voices

/// One voice record: a full copy of the voice (bank, envelopes, filter state, LFO) per unison
/// sub-voice.
struct Record {
    a: [f64; BANK],
    t: [f64; BANK],
    bl: [f64; BANK],
    phase: [f64; BANK],
    freq: [f64; BANK],
    osc0: [f64; BANK],
    osc1: [f64; BANK],
    osc_c: [f64; BANK],
    osc_s: [f64; BANK],
    osc_f: [f64; BANK],
    hz: [f32; BANK],
    l2: [f32; BANK],
    pluck_level: [f32; BANK],
    pluck_decay: [f32; BANK],
    used: bool,
    dead: bool,
    first: bool,
    knob_init: bool,
    motion_init: bool,
    pluck_on: bool,
    pluck_dirty: bool,
    lr_init: bool,
    note: usize,
    cnt: usize,
    ctrl_left: i32,
    fe_curve: i32,
    glide_n: i32,
    pluck_init: usize,
    osc_top: usize,
    osc_age: i32,
    pluck_cnt: i64,
    trem: i64,
    vel: f64,
    final_pitch: f64,
    final_vol: f64,
    final_pan: f64,
    vol_factor: f64,
    note_pan: f64,
    u_phase: f64,
    u_pan: f64,
    u_det: f64,
    u_var: f64,
    u_lfo: f64,
    env: AmpEnv,
    prev_ac: f64,
    fe_t: f64,
    fe_inc: f64,
    knob_s: f64,
    motion: f64,
    lfo_phase: f64,
    lfo_r: f64,
    vib_r: f64,
    l: f64,
    u: f64,
    e: f64,
    lvl: [f32; 6],
    glide_slope: [f32; 6],
    glide_c: f64,
    porta_vel: f64,
    final_fcut: f64,
    final_fres: f64,
    nacc: f64,
    rnd: f64,
    seed: u32,
    nseed: u32,
    lf0: f64,
    f0: f64,
    pos: f64,
    ph70: f64,
    ph_ph: f64,
    lr_prev: [f64; 2],
    /// Pitch bend and the key's tuning (cents), added to the pitch.
    tune: f64,
}

impl Record {
    fn new() -> Self {
        Self {
            a: [0.0; BANK],
            t: [0.0; BANK],
            bl: [0.0; BANK],
            phase: [0.0; BANK],
            freq: [0.0; BANK],
            osc0: [0.0; BANK],
            osc1: [0.0; BANK],
            osc_c: [0.0; BANK],
            osc_s: [0.0; BANK],
            osc_f: [0.0; BANK],
            hz: [0.0; BANK],
            l2: [0.0; BANK],
            pluck_level: [0.0; BANK],
            pluck_decay: [0.0; BANK],
            used: false,
            dead: false,
            first: true,
            knob_init: false,
            motion_init: false,
            pluck_on: false,
            pluck_dirty: true,
            lr_init: false,
            note: 0,
            cnt: 8,
            ctrl_left: 0,
            fe_curve: 0,
            glide_n: 0,
            pluck_init: 0,
            osc_top: 0,
            osc_age: 0,
            pluck_cnt: 0,
            trem: 0,
            vel: 0.0,
            final_pitch: 0.0,
            final_vol: 1.0,
            final_pan: 0.0,
            vol_factor: 1.0,
            note_pan: 0.0,
            u_phase: 0.5,
            u_pan: 0.0,
            u_det: 0.0,
            u_var: 1.0,
            u_lfo: 0.0,
            env: AmpEnv::default(),
            prev_ac: 0.0,
            fe_t: 0.0,
            fe_inc: 0.0,
            knob_s: 0.0,
            motion: 0.0,
            lfo_phase: 0.0,
            lfo_r: 0.0,
            vib_r: 0.0,
            l: 0.0,
            u: 0.5,
            e: 0.0,
            lvl: [0.0; 6],
            glide_slope: [0.0; 6],
            glide_c: 0.0,
            porta_vel: 1.0,
            final_fcut: 0.0,
            final_fres: 0.0,
            nacc: 0.0,
            rnd: 0.5,
            seed: 0,
            nseed: 0,
            lf0: 0.0,
            f0: 0.0,
            pos: 0.0,
            ph70: 0.0,
            ph_ph: 0.0,
            lr_prev: [0.0; 2],
            tune: 0.0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Note {
    used: bool,
    ghost: bool,
    released: bool,
    stamped: bool,
    key: i32,
    vel: f64,
    fvol: f64,
    fpan: f64,
    final_pitch: f64,
    vol_factor: f64,
    note_pan: f64,
    start: i64,
    stamp: i64,
    records: [usize; 9],
    count: usize,
}

/// Fixed-seed PCG-style draws for the record seeds and the LFO's voice random.
struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(747796405).wrapping_add(2891336453);
        let w = ((self.0 >> ((self.0 >> 28) + 4)) ^ self.0).wrapping_mul(277803737);
        (w >> 22) ^ w
    }
}

#[derive(Clone, Copy)]
struct Ramp {
    start: f64,
    step: f64,
    end: f64,
}

/// Scratch arrays of a control block and of the sine bank.
struct Scratch {
    kpow: [f64; MAX_CTRL + 1],
    kpow_for: f64,
    lane_sums: [f64; 8 * MAX_CTRL],
    amps: [f64; BANK],
    env_buf: [f64; MAX_HOST],
}

// ------------------------------------------------------------------------------ control block

fn lfo_value(p: &Patch, v: &mut Record, local_ac: f64) {
    let r2 = f32r(v.lfo_r * v.lfo_r);
    match p.lfo_shape {
        9 => {
            v.l = f32r(v.e * r2);
            v.u = v.l;
            return;
        }
        10 => {
            v.l = f32r(f32r(f32r(v.knob_s - p.lo) * f32r(1.0 / f32r(p.hi - p.lo))) * r2);
            v.u = v.l;
            return;
        }
        11 => {
            let u = f32r(f32r(f32r(v.rnd) * v.lfo_r) * v.lfo_r);
            v.l = f32r(u * 2.0 - 1.0);
            v.u = u;
            return;
        }
        12 => {
            v.l = f32r(f32r(v.vel + v.lvl[5] as f64) * r2);
            v.u = v.l;
            return;
        }
        13 => {
            let x = f32r((local_ac + p.lfo_p13) * 0.0002777777777777778).clamp(-1.0, 1.0);
            v.l = f32r(x * r2);
            v.u = f32r((v.l + 1.0) * 0.5);
            return;
        }
        _ => {}
    }
    let d = v.lfo_phase + v.u_lfo;
    let tpf = two_pi_f();
    let l0 = match p.lfo_shape {
        5 => {
            let q = rint(d * 3.0 - 0.5) as i64;
            (q % 3) as f64 - 1.0
        }
        1 => {
            let x = f32r((d - rint(d)) * tpf) as f32;
            let mut sum = 0.0f32;
            for (k, w) in tables().smooth_saw.iter().enumerate() {
                sum += w * (((k + 1) as f32 * x) as f64).sin() as f32;
            }
            sum as f64
        }
        2 => {
            let s = f32r((((d - rint(d)) + 0.5) * tpf).sin());
            let mut q = f32r(1.0 - s.abs());
            q = q * q * q;
            f32r(sgn(s) * (1.0 - q * q))
        }
        3 => {
            let e = d - 0.5;
            f32r((e - rint(e)) * 2.0)
        }
        4 => ((to_i64(rint(d * 2.0 - 0.5)) & 1) * 2 - 1) as f64,
        6 => {
            let e = d + 0.25;
            f32r(((e - rint(e - 0.5)) * 4.0 - 2.0).abs() - 1.0)
        }
        7 => {
            let e = d - 0.5;
            let x = f32r((e - rint(e)) + 0.5);
            f32r(x * x * x * 2.0 - 1.0)
        }
        8 => {
            let z = (d + 0.5) * tpf;
            f32r((z.sin() + ((z + 7.0) * 0.2).sin()) * 0.5)
        }
        _ => f32r((((d - rint(d)) + 0.5) * tpf).sin()),
    };
    v.l = f32r(l0 * r2);
    v.u = f32r((v.l + 1.0) * 0.5);
}

fn harmonizer(p: &Patch, amps: &mut [f64; BANK], v: &Record, lim: usize) {
    let mut w = if p.p[82] <= 0 { p.hz_w } else { f32r(p.hz_w * f32r(v.vel + v.lvl[5] as f64)) };
    if p.hz_wl > 0.0 {
        w = f32r(w + f32r(v.u * p.hz_wl.min(f32r(1.0 - w))));
    } else if p.hz_wl < 0.0 {
        w = f32r(w + f32r(v.u * p.hz_wl.max(-w)));
    }
    if w <= 0.0 {
        return;
    }
    let [st0, add, mul, dd] = p.hz_type;
    let s = f32r(1.0 / f32r(f32r(w * dd as f64) + 1.0)) as f32;
    let mut c = 1.0f32 - s;
    let mut total = 1.0f32;
    let mut step = 2i32;
    let n = lim as i32 - 4;
    let mut a = [0.0f32; BANK];
    let mut src = [0.0f32; BANK];
    for i in 0..n.max(0) as usize {
        a[i] = amps[i + 4] as f32;
        src[i] = a[i];
    }
    while c > 0.0 {
        let g = f32r(1f64.min(f32r(((c * c) * c) as f64 * p.hz_strength)) * p.hz_mix2) as f32;
        total += g;
        let start = step + st0;
        let count = (n - start - 1) / step + 1;
        if count > 0 && start < n {
            for j in 0..count {
                let at = (start + j * step) as usize;
                a[at] += src[j as usize] * g;
            }
        }
        step = step * mul + add;
        c -= s;
    }
    let inv = f32r(1.0 / total as f64) as f32;
    for i in 0..n.max(0) as usize {
        amps[i + 4] = (a[i] * inv) as f64;
    }
}

fn band_limit(p: &Patch, v: &mut Record, from: usize, to: usize) {
    let fs = p.fs;
    let (lo1, lo0, hi0, hi1) = (32.0 / fs, 16.0 / fs, 16000.0 / fs, 17000.0 / fs);
    for i in from..to {
        let f = f32r(v.freq[i]);
        let mut b = 1.0;
        if f > hi0 {
            let r = 1.0 - (f - hi0) * (1.0 / (hi1 - hi0));
            b = r * r;
        }
        if f > hi1 {
            b = 0.0;
        }
        if f < lo1 {
            let r = 1.0 - (lo1 - f) * (1.0 / (lo1 - lo0));
            b = r * r;
        }
        if f < lo0 {
            b = 0.0;
        }
        v.bl[i] = b;
    }
}

fn active_limit(p: &Patch, v: &Record, n: usize, freq_phaser: bool) -> usize {
    if p.quality >= 2 || freq_phaser {
        return n;
    }
    let mut last = n;
    while last > 8 && v.bl[last - 1] == 0.0 {
        last -= 1;
    }
    last
}

/// The target amplitudes of one control block.
fn control_block(p: &Patch, gl: &Globals, s: &mut Scratch, v: &mut Record, vib_ph: f64, knob_target: f64) {
    let tab = tables();
    let fs = p.fs;
    let ln2 = ln2();
    let amps = &mut s.amps;
    if v.glide_n != 0 {
        if v.glide_n < 0 {
            let c = v.glide_c as f32;
            for x in &mut v.lvl {
                *x *= c;
            }
        } else {
            for j in 0..6 {
                v.lvl[j] += v.glide_slope[j];
            }
            v.glide_n -= 1;
        }
    }
    v.fe_t = f32r(v.fe_t + v.fe_inc);
    if v.fe_t >= 1.0 && v.fe_inc > 0.0 {
        v.fe_t = f32r(1.0 - ((1.0 - v.fe_t) / v.fe_inc) * p.fe_decay * p.block as f64);
        v.fe_inc = f32r(p.fe_decay * p.block as f64);
        v.fe_curve = 1;
    }
    if v.fe_t < 0.0 {
        v.fe_t = 0.0;
    }
    let e = curve_value(if v.fe_curve == 0 { &p.curve_attack } else { &p.curve_decay }, v.fe_t);
    v.e = e;
    v.knob_s = f32r(knob_target + (v.knob_s - knob_target) * p.knob_c);

    // pitch
    let mut local_ac = f32r(f32r(v.final_pitch + p.pitch_offset as f64) + v.lvl[2] as f64);
    if v.tune != 0.0 {
        local_ac = f32r(local_ac + v.tune);
    }
    if p.p[41] != 0 {
        local_ac = f32r(local_ac + f32r(vib_ph * two_pi_f()).sin() * p.vib * v.vib_r * v.vib_r);
    }
    lfo_value(p, v, local_ac);
    let det = if p.p[99] <= 0 { v.u_det } else { f32r(v.u_det * f32r(v.vel + v.lvl[5] as f64)) };
    local_ac = f32r(f32r(local_ac + f32r(p.lfo_pitch * v.l)) + det);
    let changed = local_ac != v.prev_ac;
    let old_cnt = v.cnt;
    let freq_phaser = p.p[71] != 0 && p.ph_type == 9;
    let mut lim = active_limit(p, v, v.cnt, freq_phaser);
    if changed {
        let lf0 = f32r(440f64.log2() + (f32r(f32r(local_ac * 0.01f32 as f64) + 60.0) - 57.0) * 0.08333333333333333);
        let f0 = f32r((lf0 * ln2).exp());
        v.lf0 = lf0;
        v.f0 = f0;
        let mut x = f32r(f32r(17000.0 / f0) / p.d);
        if p.quality > 0 {
            x = f32r(x * 1.5);
        }
        let mut nh = if p.quality < 2 { (rint(x).min(1.0e9) as i32).max(1) as usize + 4 } else { BANK };
        nh = nh.min(BANK);
        let c = (nh + 7) & !7;
        if c > v.cnt {
            v.cnt = c;
        }
        let n = v.cnt;
        let scale = f0 * (1.0 / fs);
        for i in 0..n {
            v.freq[i] = p.ratio[i] * scale;
        }
        if p.grit != 0.0 {
            let gs = f32r(f0 * p.grit) * (1.0 / fs);
            for i in 0..n {
                v.freq[i] += p.grit_table[i] * gs;
            }
        }
        if !freq_phaser {
            band_limit(p, v, 1, n);
        }
        lim = active_limit(p, v, n, freq_phaser);
        let fs_f = fs as f32;
        let inv_ln2 = (1.0 / ln2) as f32;
        for i in 0..lim {
            v.hz[i] = v.freq[i] as f32 * fs_f;
            v.l2[i] = ((v.hz[i] as f64).ln() as f32) * inv_ln2;
        }
    }
    let n = v.cnt;

    // 1. colour × EQ, 2. mask (skipped when the pluck uses the mask)
    let mut m = p.mix;
    if p.mix_lfo > 0.0 {
        m = f32r(m + f32r(v.u * p.mix_lfo.min(f32r(1.0 - m))));
    } else if p.mix_lfo < 0.0 {
        m = f32r(m + f32r(v.u * p.mix_lfo.max(-m)));
    }
    amps[..lim].copy_from_slice(&p.a570[..lim]);
    let one_minus_m = f32r(1.0 - m);
    if m > 0.0 && p.p[34] == 0 {
        for i in 4..lim {
            amps[i] = f32r(p.a570[i] * (p.mask[(i - 4) % 12] * m + one_minus_m));
        }
    }
    let harmonize = p.p[79] != 0;
    if p.p[85] == 0 && harmonize {
        harmonizer(p, amps, v, lim);
    }

    // 4. filter
    let kt = f32r(f32r(v.lf0 + -7.0) * p.kt);
    let lo_kt = f32r(p.lo + kt);
    let p0 = f32r(f32r(v.knob_s + kt) + f32r(f32r(v.final_fcut + v.lvl[3] as f64) * p.fcut_scale));
    let mut pos = if p0 < lo_kt {
        lo_kt
    } else if p0 > p.hi {
        p.hi
    } else {
        p0
    };
    if p.lfo_cut > 0.0 {
        pos = f32r(pos + f32r(v.u * p.lfo_cut.min(f32r(p.hi - pos))));
    } else if p.lfo_cut < 0.0 {
        pos = f32r(pos + f32r(v.u * p.lfo_cut.max(f32r(lo_kt - pos))));
    }
    let amount = if p.p[53] <= 0 { p.env_amount } else { f32r(p.env_amount * f32r(v.vel + v.lvl[5] as f64)) };
    if !p.adaptive {
        pos = f32r(pos + (e - 0.5) * amount);
    } else if amount > 0.0 {
        pos = f32r(pos + f32r(f32r(p.hi - pos) * e) * amount);
    } else {
        pos = f32r(pos - f32r(f32r(lo_kt - pos) * e) * amount);
    }
    v.pos = pos;
    let fc = (pos * ln2).exp();
    let interp = p.quality == 2;
    {
        let table = &tab.filter[p.ftype];
        let origin = shape_of(p.ftype).origin;
        if p.p[55] == 0 {
            let k = p.w as f32;
            let off = f32r(origin - f32r(pos * p.w)) as f32;
            for i in 0..lim {
                amps[i] = f32r(amps[i] * shape_read(table, v.l2[i] * k + off, interp));
            }
        } else {
            let b = f32r(p.w * 0.9);
            let k = f32r(b / fc) as f32;
            let off = f32r(origin - b) as f32;
            for i in 0..lim {
                amps[i] = f32r(amps[i] * shape_read(table, v.hz[i] * k + off, interp));
            }
        }
    }

    // 5. resonance
    let mut xr = f32r(f32r(p.p[59] as f64 * milli()) + f32r(v.final_fres + v.lvl[4] as f64) * 0.5);
    xr = xr.clamp(0.0, 1.0);
    let mut ra = f32r((if xr == 1.0 { 1.0 } else { f32r(((xr * 11f64.ln()).exp() - 1.0) * 0.1f32 as f64) }) * 0.25);
    if p.p[64] != 0 {
        v.motion = if !v.motion_init { pos } else { f32r(pos + (v.motion - pos) * p.motion_c) };
        v.motion_init = true;
        let dd = (pos - v.motion).abs();
        ra = f32r(ra * 1f64.min(f32r(dd * dd)));
    }
    if ra > 0.0 && p.rtype == 108 {
        // Noise: energy-preserving random gates on the partials, held for the grain length
        let q = f32r(f32r(ra * 4.0).powf(3.0) * 9999.0 / p.noise_length);
        let hi_v = f32r(q + 1.0) as f32;
        let qf = q as f32;
        let mut ug = Uniform::new(v.nseed);
        let sc = hi_v as f64 * 2f64.powi(-32);
        let of = (0.0f32 + hi_v) as f64 * 0.5;
        let keep = (hi_v as f64).sqrt() as f32;
        for i in 0..n {
            let mut x = (ug.next() as f64 * sc + of) as f32;
            if x < qf {
                x = 0.0;
            }
            if x > 0.0 {
                x = keep;
            }
            if i < lim {
                amps[i] = f32r(amps[i] * x as f64);
            }
        }
        v.nacc += p.noise_step;
        if v.nacc >= 1.0 {
            v.nacc = modf(v.nacc);
            v.nseed = ug.state();
        }
    }
    if ra > 0.0 && p.rtype != 108 {
        let k = if p.p[63] <= 0 { p.r_k } else { f32r(p.r_k / v.f0) };
        let table = &tab.resonance[p.rtype - 100];
        let ro = shape_of(p.rtype).origin;
        let kf = k as f32;
        let off = if p.p[60] == 0 { f32r(ro - f32r(f32r(pos + p.r_offset) * k)) as f32 } else { f32r(ro - fc * p.r_mul * k) as f32 };
        let gc = f32r(p.r_c - v.lf0) as f32;
        let raf = ra as f32;
        for i in 0..lim {
            let x = (if p.p[60] == 0 { v.l2[i] } else { v.hz[i] }) * kf + off;
            let r = shape_read(table, x, interp) as f32;
            let g1 = ((v.l2[i] + gc) * raf).max(0.0);
            let g = (g1 * r + 1.0).max(0.0);
            amps[i] = f32r(amps[i] * g as f64);
        }
    }
    if p.p[85] == 1 && harmonize {
        harmonizer(p, amps, v, lim);
    }

    // 6. phaser
    let mut freq_mod = false;
    if p.p[71] != 0 {
        let (f18, f1c) = (PHASER_F18[p.ph_type], PHASER_F1C[p.ph_type]);
        let key = f32r(f32r(v.lf0 * p.p[78] as f64) * milli());
        let base = f32r(f32r(f32r(f32r(f32r(f32r(-p.p[75] as f64) * milli()) - f32r(v.l * p.ph_ol)) - v.u_lfo) * f18) - f32r(v.ph_ph * f1c));
        let octave = p.p[72] == 0;
        let (k, off) = if octave {
            let k = (((p.ph_w - 1.0) * 8.0 + v.l * p.ph_wl * 2.0) * ln2).exp() * 12.0 * f1c;
            (k, base - key * k)
        } else if p.p[72] == 1 {
            let k = (((p.ph_w - 1.0) * 8.0 + v.l * p.ph_wl * 2.0) * ln2).exp() * 0.005 * f1c;
            (k, base - key * f18)
        } else {
            (((2.0 - f32r(p.ph_w + f32r(v.l * p.ph_wl))) * f1c) / v.f0, base - key * f18)
        };
        let tp = &tab.phaser[p.ph_type];
        let np = PHASER_SIZE[p.ph_type] as i64;
        let (kf, offf) = (k as f32, off as f32);
        let mixv = p.ph_mix;
        let one_minus = f32r(1.0 - mixv);
        let amt = if p.ph_type == 9 { f32r(f32r(mixv * mixv * mixv) * ln2 * 0.25) } else { 0.0 };
        for i in 0..lim {
            let x = (if octave { v.l2[i] } else { v.hz[i] }) * kf + offf;
            let pv = if interp {
                let ii = to_i64(rintf(x - 0.5) as f64);
                let fr = (x - ii as f32) as f64;
                let j = (ii & (np - 1)) as usize;
                f32r(tp[j] * (1.0 - fr) + tp[j + 1] * fr)
            } else {
                tp[(to_i64(rintf(x) as f64) & (np - 1)) as usize]
            };
            if p.ph_type == 9 {
                let mulv = ((pv * amt) as f32 as f64).exp() as f32;
                v.freq[i] = f32r((mulv * v.hz[i]) as f64 * (1.0 / fs) as f32 as f64);
            } else {
                amps[i] = f32r(amps[i] * f32r(pv * mixv + one_minus));
            }
        }
        freq_mod = p.ph_type == 9;
    }
    if p.p[85] == 2 && harmonize {
        harmonizer(p, amps, v, lim);
    }

    // 7. pluck
    if v.pluck_on {
        if v.pluck_cnt >= 0 {
            if v.pluck_dirty || v.pluck_init < n || p.p[34] > 0 {
                let mut t = p.pluck_t;
                if p.p[32] > 0 {
                    t = t * v.vel * v.vel;
                }
                let f3 = f32r(p.pluck_num / (t + 0.25)) as f32;
                for i in 0..n {
                    let mut rate = if p.p[33] == 0 { p.ratio[i] as f32 * f3 } else { f3 / (p.a570[i] as f32).abs().max(0.001) };
                    if p.p[34] > 0 && m > 0.0 && i >= 4 {
                        rate = (rate as f64 * (p.mask[(i - 4) % 12] * m + one_minus_m)) as f32;
                    }
                    v.pluck_decay[i] = (rate as f64).exp() as f32;
                }
                v.pluck_dirty = false;
            }
            if v.pluck_init < n {
                for i in v.pluck_init..n {
                    v.pluck_level[i] = if v.pluck_cnt < 1 { 1.0 } else { (v.pluck_decay[i] as f64).powf(v.pluck_cnt as f64) as f32 };
                }
                v.pluck_init = n;
            }
            for i in 0..n {
                if i < lim {
                    amps[i] = f32r(amps[i] * v.pluck_level[i] as f64);
                }
                v.pluck_level[i] *= v.pluck_decay[i];
            }
        }
        v.pluck_cnt += 1;
    }
    if p.p[85] == 3 && harmonize {
        harmonizer(p, amps, v, lim);
    }

    // 8. low-harmonics protection (toward colour × EQ), 9. special gains
    for i in 0..8 {
        amps[i] = amps[i] + (p.a570[i] - amps[i]) * tab.lhp[i] * p.lhp;
    }
    for i in 0..4 {
        amps[i] *= p.gain580[i];
    }

    // 10. band limit, partials entering the bank, initial phases
    if changed || freq_mod {
        if freq_mod {
            band_limit(p, v, 1, n);
        }
        if old_cnt < n && !v.first {
            let fl = v.freq[old_cnt - 1];
            if fl > 0.0 {
                let r = (v.phase[old_cnt - 1] - v.ph70) / fl;
                v.ph70 = v.phase[n - 1];
                for i in old_cnt..n {
                    v.phase[i] += v.freq[i] * r;
                }
            }
        }
    }
    if v.first {
        let f1 = v.freq[4];
        let rr = modf(f1 * 277.0 * gl.counter as f64);
        let dv = if p.ph_rand > 0.0 {
            p.ph_rand * rr
        } else if p.ph_rand < 0.0 {
            p.ph_rand * p.ph_rand * rr
        } else {
            0.0
        };
        let mut base = p.p598;
        if p.ph_rand < 0.0 {
            // spectral random: a uniform draw in [0, x²] for every position, from the record's seed
            let hi = -p.ph_rand;
            let sc = hi * 2f64.powi(-32);
            let of = (0.0 + hi) * 0.5;
            let mut ug = Uniform::new(v.seed);
            for b in base.iter_mut() {
                *b += ug.next() as f64 * sc + of;
            }
        }
        v.ph70 = base[n - 1];
        let r = (v.u_phase + dv) / f1;
        v.phase = base;
        for i in 0..n {
            v.phase[i] = base[i] + v.freq[i] * r;
        }
        v.phase[..4].fill(0.0);
    }
    amps[0] = f32r(f32r(p.gain580[0] * ra) * v.pluck_level[1] as f64);
    let f_new = fc * p.r_mul * (1.0 / fs);
    if v.freq[0] != f_new {
        v.freq[0] = f_new;
        let f = f32r(f_new);
        let (lo1, lo0, hi0, hi1) = (32.0 / fs, 16.0 / fs, 16000.0 / fs, 17000.0 / fs);
        v.bl[0] = if f > hi1 || f < lo0 {
            0.0
        } else if f > hi0 {
            (1.0 - (f - hi0) / (hi1 - hi0)).powf(2.0)
        } else if f < lo1 {
            (1.0 - (lo1 - f) / (lo1 - lo0)).powf(2.0)
        } else {
            1.0
        };
    }
    // quality 2: the targets are stored before the band-limit gains
    for i in 0..lim {
        v.t[i] = f32r(if p.quality < 2 { amps[i] * v.bl[i] } else { amps[i] });
    }
    v.t[lim..n].fill(0.0);
    v.prev_ac = if freq_mod { f32r(2147483648.0) } else { local_ac };
    v.first = false;
}

/// The sine bank over one segment: Σ a_i[k]·sin(2π(φ_i + k·f_i)), amplitudes gliding to the
/// targets; each sine a two-term recurrence, resynced from its phase every 8192 samples.
fn render_bank(p: &Patch, s: &mut Scratch, v: &mut Record, m: usize, out: &mut [f64]) {
    if s.kpow_for != p.kamp {
        for j in 0..=MAX_CTRL {
            s.kpow[j] = p.kamp.powf(j as f64);
        }
        s.kpow_for = p.kamp;
    }
    let n = v.cnt;
    let mut top = n;
    while top > 0 && v.a[top - 1] == 0.0 && v.t[top - 1] == 0.0 {
        top -= 1;
    }
    top = (top + 7) & !7;
    let resync = v.osc_age + m as i32 > 8192;
    if resync {
        v.osc_age = 0;
    }
    let geometric = p.grit == 0.0 && !(p.p[71] != 0 && p.ph_type == 9) && top > 4;
    let mut any_changed = resync || top > v.osc_top;
    if !any_changed {
        any_changed = (0..top).any(|i| v.freq[i] != v.osc_f[i]);
    }
    let (mut gr, mut gi, mut rr, mut ri) = (0.0f64, 0.0f64, 1.0f64, 0.0f64);
    if geometric && any_changed {
        let s1 = v.freq[4];
        gr = (TWO_PI * s1).cos();
        gi = (TWO_PI * s1).sin();
        rr = (TWO_PI * p.d * s1).cos();
        ri = (TWO_PI * p.d * s1).sin();
    }
    for i in 0..(if any_changed { top } else { 0 }) {
        let f = v.freq[i];
        let (mut sw, mut cw) = (0.0f64, 0.0f64);
        let changed = resync || i >= v.osc_top || f != v.osc_f[i];
        if geometric && i >= 4 {
            cw = gr;
            sw = gi;
            let nr = gr * rr - gi * ri;
            gi = gr * ri + gi * rr;
            gr = nr;
        }
        if !changed {
            continue;
        }
        if !geometric || i < 4 {
            sw = (TWO_PI * f).sin();
            cw = (TWO_PI * f).cos();
        }
        if !resync && i < v.osc_top && v.osc_s[i].abs() > 1.0e-3 {
            // new frequency, same phase: cos θ from the running pair, then the pair for the new step
            let x = v.osc0[i];
            let cos_theta = (x * (0.5 * v.osc_c[i]) - v.osc1[i]) / v.osc_s[i];
            v.osc1[i] = x * cw - cos_theta * sw;
        } else {
            let ph = v.phase[i];
            v.osc0[i] = (TWO_PI * ph).sin();
            v.osc1[i] = (TWO_PI * (ph - f)).sin();
        }
        v.osc_c[i] = 2.0 * cw;
        v.osc_s[i] = sw;
        v.osc_f[i] = f;
    }
    v.osc_top = top;
    v.osc_age += m as i32;
    // lane sums (lane l holds the partials ≡ l mod 8), combined once per sample at the end
    let acc = &mut s.lane_sums[..8 * m];
    acc.fill(0.0);
    let kp = &s.kpow;
    let mut g = 0;
    while g < top {
        let mut x = [0.0f64; 8];
        let mut y = [0.0f64; 8];
        let mut c = [0.0f64; 8];
        let mut t = [0.0f64; 8];
        let mut d = [0.0f64; 8];
        for l in 0..8 {
            x[l] = v.osc0[g + l];
            y[l] = v.osc1[g + l];
            c[l] = v.osc_c[g + l];
            t[l] = v.t[g + l];
            d[l] = v.a[g + l] - v.t[g + l];
        }
        for j in 0..m {
            let k = kp[j];
            let a = &mut acc[8 * j..8 * j + 8];
            for l in 0..8 {
                let u = x[l];
                a[l] += (t[l] + d[l] * k) * u;
                x[l] = c[l] * u - y[l];
                y[l] = u;
            }
        }
        for l in 0..8 {
            v.osc0[g + l] = x[l];
            v.osc1[g + l] = y[l];
        }
        g += 8;
    }
    for j in 0..m {
        let a = &acc[8 * j..8 * j + 8];
        out[j] = ((a[0] + a[4]) + (a[2] + a[6])) + ((a[1] + a[5]) + (a[3] + a[7]));
    }
    let km = kp[m];
    for i in 0..n {
        let a = &mut v.a[i];
        *a = v.t[i] + (*a - v.t[i]) * km;
        if v.t[i] == 0.0 && a.abs() < 1e-30 {
            *a = 0.0; // a released partial reaches exactly 0 instead of running into denormals
        }
        v.phase[i] += v.freq[i] * m as f64;
    }
}

fn render_record(p: &Patch, gl: &Globals, s: &mut Scratch, v: &mut Record, out: &mut [f64]) {
    let n = out.len();
    let mut vib_ph = gl.vib_phase;
    v.ph_ph = f32r(gl.ph_phase);
    if p.lfo_global {
        v.lfo_phase = gl.lfo_phase;
    }
    let knob_t = p.knob;
    if !v.knob_init {
        v.knob_s = knob_t;
        v.knob_init = true;
    }
    let mut k = 0;
    while k < n {
        if v.ctrl_left <= 0 {
            v.ctrl_left = p.block;
            control_block(p, gl, s, v, vib_ph, knob_t);
        }
        let m = (v.ctrl_left as usize).min(n - k).min(MAX_CTRL);
        render_bank(p, s, v, m, &mut out[k..k + m]);
        v.lfo_phase += p.lfo_inc * m as f64;
        vib_ph = f32r(vib_ph + f32r(p.vib_inc * m as f32 as f64));
        v.ph_ph = f32r(v.ph_ph + p.ph_inc * m as f64);
        v.lfo_r = 1f64.min(f32r(v.lfo_r + f32r(p.lfo_attack * m as f32 as f64)));
        v.vib_r = 1f64.min(f32r(v.vib_r + f32r(p.vib_r * m as f32 as f64)));
        v.ctrl_left -= m as i32;
        k += m;
    }
    let env = &mut s.env_buf[..n];
    v.env.render(p, env);
    for j in 0..n {
        out[j] = f32r(out[j] * env[j]);
    }
}

// ------------------------------------------------------------------------------ engine

/// The voice mix, notes, mono / porta / legato and stealing.
struct Engine {
    p: Box<Patch>,
    g: Globals,
    random: Random,
    rack: Rack,
    n: i64,
    trem_prev: f64,
    slot: Option<usize>,
    slot_levels: bool,
    slot_lv: [f32; 6],
    records: Vec<Record>,
    free_list: [usize; MAX_RECORDS],
    free_count: usize,
    notes: Vec<Note>,
    order: Vec<usize>,
    s: Box<Scratch>,
    mono: [f64; MAX_HOST],
    mix_l: [f64; MAX_HOST],
    mix_r: [f64; MAX_HOST],
    trem_l: [f64; MAX_HOST],
    trem_r: [f64; MAX_HOST],
    rack_l: [f32; MAX_HOST],
    rack_r: [f32; MAX_HOST],
}

fn levels(nt: &Note) -> [f32; 6] {
    [nt.fpan as f32, nt.fvol as f32, nt.final_pitch as f32, 0.0, 0.0, nt.vel as f32]
}

impl Engine {
    fn new() -> Box<Self> {
        let _ = tables();
        let mut e = Box::new(Self {
            p: Patch::new(),
            g: Globals::default(),
            random: Random(0x6A09_E667),
            rack: Rack::new(),
            n: 0,
            trem_prev: 0.0,
            slot: None,
            slot_levels: false,
            slot_lv: [0.0; 6],
            records: (0..MAX_RECORDS).map(|_| Record::new()).collect(),
            free_list: [0; MAX_RECORDS],
            free_count: 0,
            notes: vec![Note::default(); MAX_NOTES],
            order: Vec::with_capacity(MAX_NOTES + 1),
            s: Box::new(Scratch { kpow: [0.0; MAX_CTRL + 1], kpow_for: -1.0, lane_sums: [0.0; 8 * MAX_CTRL], amps: [0.0; BANK], env_buf: [0.0; MAX_HOST] }),
            mono: [0.0; MAX_HOST],
            mix_l: [0.0; MAX_HOST],
            mix_r: [0.0; MAX_HOST],
            trem_l: [0.0; MAX_HOST],
            trem_r: [0.0; MAX_HOST],
            rack_l: [0.0; MAX_HOST],
            rack_r: [0.0; MAX_HOST],
        });
        e.reset();
        e
    }

    fn reset(&mut self) {
        for r in &mut self.records {
            r.used = false;
        }
        self.free_count = MAX_RECORDS;
        for i in 0..MAX_RECORDS {
            self.free_list[i] = MAX_RECORDS - 1 - i;
        }
        for n in &mut self.notes {
            n.used = false;
        }
        self.order.clear();
        self.g = Globals::default();
        self.random = Random(0x6A09_E667);
        self.n = 0;
        self.trem_prev = 0.0;
        self.slot = None;
        self.slot_levels = false;
    }

    fn idle(&self) -> bool {
        self.free_count == MAX_RECORDS
    }

    fn note_on(&mut self, key: i32, velocity: f64, vol_factor: f64) {
        let vel = velocity.min(1.0);
        let (fvol, fpan) = (vol_factor, 0.0);
        let final_pitch = f32r(100.0 * key as f64 - 6000.0);

        // polyphony: steal the note with the smallest stamp once the limit is reached (released first)
        let limit = (MAX_RECORDS / self.p.unison).saturating_sub(1).max(1);
        {
            let mut candidates = 0;
            let mut victim: Option<usize> = None;
            for &i in &self.order {
                let nt = &self.notes[i];
                if nt.ghost || !nt.stamped || nt.count == 0 {
                    continue;
                }
                candidates += 1;
                if victim.is_none_or(|v| nt.stamp < self.notes[v].stamp) {
                    victim = Some(i);
                }
            }
            if let Some(v) = victim {
                if candidates >= limit {
                    self.steal(v);
                }
            }
        }

        let index = self.allocate_note();
        self.notes[index] = Note { used: true, key, vel, fvol, fpan, final_pitch, vol_factor, note_pan: 0.0, start: self.n, ..Default::default() };

        if self.p.p[44] > 0 {
            if let Some(slot) = self.slot {
                // legato: the sounding records move to the new note, the old note becomes a held ghost
                let old = self.notes[slot];
                let nt = &mut self.notes[index];
                nt.records = old.records;
                nt.count = old.count;
                let nt = *nt;
                self.notes[slot].count = 0;
                self.notes[slot].ghost = true;
                let pv = if self.p.p[46] <= 0 { 1.0 } else { f32r(f32r(1.0 - nt.vel * 0.85).powf(2.0)) };
                for k in 0..nt.count {
                    let v = &mut self.records[nt.records[k]];
                    v.note = index;
                    v.final_pitch = nt.final_pitch;
                    v.vol_factor = nt.vol_factor;
                    v.note_pan = nt.note_pan;
                    v.vel = nt.vel;
                    v.final_vol = nt.fvol;
                    v.final_pan = nt.fpan;
                    v.porta_vel = pv;
                }
                self.order.push(index);
                let old_lv = levels(&old);
                self.slot = Some(index);
                self.porta(index, old_lv, false, false);
                self.slot_lv = levels(&self.notes[index]);
                self.slot_levels = true;
                return;
            }
        }

        // the records of a new note (one per unison sub-voice)
        self.ensure_free_records(self.p.unison);
        let mut shared_rnd = 0.0;
        for k in 0..self.p.unison {
            let Some(r) = self.allocate_record() else { break };
            let seed = self.random.next();
            let mut rnd = self.random.next() as f64 / 4294967296.0;
            if k == 0 {
                shared_rnd = rnd;
            }
            if self.p.lfo_global {
                rnd = shared_rnd;
            }
            let nt = self.notes[index];
            start_record(&self.p, &mut self.records[r], &nt, index, k, seed, rnd);
            let nt = &mut self.notes[index];
            nt.records[nt.count] = r;
            nt.count += 1;
        }
        self.notes[index].stamped = true;
        self.notes[index].stamp = self.n;
        self.order.push(index);
        if self.p.p[43] > 0 && self.slot_levels {
            self.porta(index, self.slot_lv, true, true);
        }
        self.slot = Some(index);
        self.slot_lv = levels(&self.notes[index]);
        self.slot_levels = true;
    }

    fn note_off(&mut self, index: usize) {
        self.notes[index].released = true;
        if self.notes[index].ghost {
            self.remove_note(index);
            return;
        }
        if self.slot == Some(index) {
            self.slot = None;
            let mut g: Option<usize> = None;
            for &i in &self.order {
                if self.notes[i].ghost && g.is_none_or(|g| self.notes[i].start > self.notes[g].start) {
                    g = Some(i);
                }
            }
            if let Some(g) = g {
                // the sound goes back to the most recent held note
                let nt = self.notes[index];
                {
                    let gh = &mut self.notes[g];
                    gh.records = nt.records;
                    gh.count = nt.count;
                    gh.ghost = false;
                }
                self.notes[index].count = 0;
                let gh = self.notes[g];
                let pv = if self.p.p[46] <= 0 { 1.0 } else { f32r(f32r(1.0 - self.p.host_ev4.min(1.0) * 0.85).powf(2.0)) };
                for k in 0..gh.count {
                    let v = &mut self.records[gh.records[k]];
                    v.note = g;
                    v.final_pitch = gh.final_pitch;
                    v.vol_factor = gh.vol_factor;
                    v.note_pan = gh.note_pan;
                    v.vel = gh.vel;
                    v.final_vol = gh.fvol;
                    v.final_pan = gh.fpan;
                    v.porta_vel = pv;
                }
                self.slot = Some(g);
                self.porta(g, levels(&nt), false, false);
                self.slot_lv = levels(&self.notes[g]);
                self.slot_levels = true;
                self.remove_note(index);
                return;
            }
        }
        let nt = self.notes[index];
        for k in 0..nt.count {
            release_record(&self.p, &mut self.records[nt.records[k]]);
        }
        if nt.stamped {
            self.notes[index].stamp = self.n + i64::MIN;
        }
        if nt.count == 0 {
            self.remove_note(index);
        }
    }

    /// Every note fades out (30 ms) and is forgotten.
    fn all_notes_off(&mut self) {
        let mut i = 0;
        while i < self.order.len() {
            let ni = self.order[i];
            let nt = self.notes[ni];
            for k in 0..nt.count {
                let v = &mut self.records[nt.records[k]];
                if v.env.state < 9 {
                    v.env.kill();
                }
            }
            self.notes[ni].released = true;
            self.notes[ni].stamped = false;
            if nt.ghost || nt.count == 0 {
                self.remove_note(ni);
                continue;
            }
            i += 1;
        }
        self.slot = None;
    }

    /// The oldest held note of a key.
    fn find_held(&self, key: i32) -> Option<usize> {
        self.order.iter().copied().find(|&i| self.notes[i].key == key && !self.notes[i].released)
    }

    fn ramp(&self, prev: f64, target: f64, n: usize) -> Ramp {
        let d = f32r(target - prev);
        if d == 0.0 {
            return Ramp { start: prev, step: 0.0, end: prev };
        }
        let mut step = f32r(d / n as f64);
        let mut end = target;
        if step.abs() > self.p.max_step {
            step = self.p.max_step.copysign(step);
            end = f32r(prev + step * n as f64);
        }
        Ramp { start: prev, step, end }
    }

    fn lr_gains(&self, v: &Record) -> (f64, f64) {
        let vol = f32r(self.p.master_vol * f32r(f32r(v.final_vol + v.lvl[1] as f64) * self.p.uni_gain));
        let pan = f32r(f32r(v.final_pan + v.lvl[0] as f64) + v.u_pan).clamp(-1.0, 1.0);
        let t = (1.0 + pan) * 0.7853981633974483;
        (f32r(vol * t.cos()), f32r(vol * t.sin()))
    }

    fn allocate_note(&mut self) -> usize {
        if let Some(i) = self.notes.iter().position(|n| !n.used) {
            return i;
        }
        // full: forget the oldest note (its records stop)
        let oldest = self.order[0];
        let nt = self.notes[oldest];
        for k in 0..nt.count {
            self.free_record(nt.records[k]);
        }
        self.notes[oldest].count = 0;
        if self.slot == Some(oldest) {
            self.slot = None;
        }
        self.remove_note(oldest);
        oldest
    }

    fn remove_note(&mut self, index: usize) {
        self.notes[index].used = false;
        self.order.retain(|&i| i != index);
    }

    fn allocate_record(&mut self) -> Option<usize> {
        if self.free_count == 0 {
            return None;
        }
        self.free_count -= 1;
        let r = self.free_list[self.free_count];
        self.records[r].used = true;
        Some(r)
    }

    fn free_record(&mut self, r: usize) {
        if !self.records[r].used {
            return;
        }
        self.records[r].used = false;
        self.free_list[self.free_count] = r;
        self.free_count += 1;
    }

    /// Capacity fallback: stop the oldest records at once.
    fn ensure_free_records(&mut self, needed: usize) {
        while self.free_count < needed {
            let mut victim: Option<usize> = None;
            let mut best = i64::MAX;
            for &i in &self.order {
                let nt = &self.notes[i];
                if nt.count == 0 {
                    continue;
                }
                let key = if nt.stamped { nt.stamp } else { i64::MIN + nt.start };
                if victim.is_none() || key < best {
                    victim = Some(i);
                    best = key;
                }
            }
            let Some(victim) = victim else { return };
            let nt = self.notes[victim];
            for k in 0..nt.count {
                self.free_record(nt.records[k]);
            }
            self.notes[victim].count = 0;
            self.notes[victim].stamped = false;
            if nt.released && self.slot != Some(victim) {
                self.remove_note(victim);
            }
        }
    }

    /// Legato hand-over if it is the current note with held notes, else a 30 ms fade.
    fn steal(&mut self, index: usize) {
        if self.slot == Some(index) && self.order.iter().any(|&i| self.notes[i].ghost) {
            self.note_off(index);
            return;
        }
        let nt = self.notes[index];
        for k in 0..nt.count {
            let v = &mut self.records[nt.records[k]];
            if v.env.state < 9 {
                v.env.kill();
            }
        }
        self.notes[index].stamped = false;
    }

    /// Dead records go back to the pool; released notes without records are forgotten.
    fn collect(&mut self) {
        let mut oi = 0;
        while oi < self.order.len() {
            let ni = self.order[oi];
            let nt = self.notes[ni];
            let mut kept = 0;
            let mut recs = nt.records;
            for k in 0..nt.count {
                let r = nt.records[k];
                if self.records[r].dead {
                    self.free_record(r);
                } else {
                    recs[kept] = r;
                    kept += 1;
                }
            }
            self.notes[ni].records = recs;
            self.notes[ni].count = kept;
            if kept == 0 && !nt.ghost && nt.released && self.slot != Some(ni) {
                self.remove_note(ni);
                continue;
            }
            oi += 1;
        }
    }

    fn porta(&mut self, note: usize, old_lv: [f32; 6], wrap: bool, zero_pan_vol_vel: bool) {
        let nt = self.notes[note];
        let new_lv = levels(&nt);
        let porta = self.p.porta;
        for k in 0..nt.count {
            let v = &mut self.records[nt.records[k]];
            let shift = |v: &mut Record, j: usize| v.lvl[j] = (v.lvl[j] + old_lv[j]) - new_lv[j];
            if zero_pan_vol_vel {
                v.lvl[0] = 0.0;
                v.lvl[1] = 0.0;
                v.lvl[5] = 0.0;
            } else {
                shift(v, 0);
                shift(v, 1);
                shift(v, 5);
            }
            shift(v, 2);
            shift(v, 3);
            shift(v, 4);
            if wrap {
                let sg = sgn(v.lvl[2] as f64);
                while (v.lvl[2] as f64).abs() > 1250.0 {
                    v.lvl[2] = (v.lvl[2] as f64 - sg * 1200.0) as f32;
                }
            }
            let t = f32r(porta * v.porta_vel);
            if t > 0.0 {
                v.glide_n = -1;
                v.glide_c = f32r((ln001() / t).exp());
            } else {
                let nb = 1 - rint(t) as i32;
                v.glide_n = nb;
                let k2 = f32r(-1.0 / nb as f64) as f32;
                for j in 0..6 {
                    v.glide_slope[j] = v.lvl[j] * k2;
                }
            }
        }
    }

    /// Adds n (<= MAX_HOST) samples to left / right; `tune`: cents per key, `bend`: cents.
    fn render(&mut self, left: &mut [f32], right: &mut [f32], tune: &[f64; 128], bend: f64) {
        let n = left.len();
        self.mix_l[..n].fill(0.0);
        self.mix_r[..n].fill(0.0);
        let live = self.free_count < MAX_RECORDS;
        if !live {
            self.trem_prev = self.p.trem;
        }
        let mut trem = false;
        if self.p.trem != 0.0 && live {
            let tpf = two_pi_f();
            let mut ph = f32r(modf(self.n as f32 as f64 * self.p.trem_inc) * tpf);
            if ph >= tpf {
                ph = f32r(ph - tpf);
            }
            let depth = self.ramp(self.trem_prev, self.p.trem, n);
            self.trem_prev = depth.end;
            let w = TWO_PI * self.p.trem_inc;
            for j in 0..n {
                let ang = w * j as f64 + ph;
                let dep = depth.start + depth.step * j as f64;
                self.trem_l[j] = f32r(1.0 + dep * ((1.25 * ang.cos()).abs() - 1.0));
                self.trem_r[j] = f32r(1.0 + dep * ((1.25 * ang.sin()).abs() - 1.0));
            }
            trem = true;
        }
        for oi in 0..self.order.len() {
            let ni = self.order[oi];
            let nt = self.notes[ni];
            let t = tune[nt.key.clamp(0, 127) as usize] + bend;
            for k in 0..nt.count {
                let r = nt.records[k];
                if self.records[r].dead {
                    continue;
                }
                {
                    let v = &mut self.records[r];
                    v.tune = t;
                    v.final_vol = v.vol_factor; // FL recomputes FinalLevels from the channel level (1 here)
                    v.final_pan = v.note_pan;
                    render_record(&self.p, &self.g, &mut self.s, v, &mut self.mono[..n]);
                }
                let (gl, gr) = self.lr_gains(&self.records[r]);
                let v = &self.records[r];
                let lr_prev = if v.lr_init { v.lr_prev } else { [gl, gr] };
                let rl = self.ramp(lr_prev[0], gl, n);
                let rr = self.ramp(lr_prev[1], gr, n);
                let (vtrem, p_trem_s) = (v.trem, self.p.trem_s);
                for j in 0..n {
                    let mut l = self.mono[j] * (rl.start + rl.step * j as f64);
                    let mut rv = self.mono[j] * (rr.start + rr.step * j as f64);
                    if trem {
                        if vtrem < 1 {
                            l *= self.trem_l[j];
                            rv *= self.trem_r[j];
                        } else {
                            let fade = (1.0 - vtrem as f64 * p_trem_s + j as f64 * p_trem_s).min(1.0);
                            l *= (1.0 - fade) + fade * self.trem_l[j];
                            rv *= (1.0 - fade) + fade * self.trem_r[j];
                        }
                    }
                    self.mix_l[j] += l;
                    self.mix_r[j] += rv;
                }
                let v = &mut self.records[r];
                v.lr_init = true;
                v.lr_prev = [rl.end, rr.end];
                if trem && v.trem >= 1 {
                    v.trem -= n as i64;
                }
                // end of a voice: below 1e-4 after the attack and not the current note -> 30 ms fade
                if v.env.state == 10 {
                    v.dead = true;
                } else if v.env.state > 2 && v.env.state < 9 && self.slot != Some(ni) && v.env.last_out < 1e-4 {
                    v.env.kill();
                }
            }
        }
        if self.rack.enabled() {
            for j in 0..n {
                self.rack_l[j] = self.mix_l[j] as f32;
                self.rack_r[j] = self.mix_r[j] as f32;
            }
            self.rack.process(&mut self.rack_l[..n], &mut self.rack_r[..n], n, live);
            for j in 0..n {
                left[j] += self.rack_l[j];
                right[j] += self.rack_r[j];
            }
        } else {
            for j in 0..n {
                left[j] += self.mix_l[j] as f32;
                right[j] += self.mix_r[j] as f32;
            }
        }
        self.g.advance(&self.p, n);
        self.n += n as i64;
        self.collect();
    }
}

fn start_record(p: &Patch, v: &mut Record, nt: &Note, note: usize, k: usize, seed: u32, rnd: f64) {
    v.used = true;
    v.dead = false;
    v.note = note;
    v.vel = nt.vel;
    v.final_pitch = nt.final_pitch;
    v.final_vol = nt.fvol;
    v.final_pan = nt.fpan;
    v.vol_factor = nt.vol_factor;
    v.note_pan = nt.note_pan;
    let n = p.unison;
    if n == 1 {
        v.u_phase = 0.5;
        v.u_pan = 0.0;
        v.u_det = 0.0;
        v.u_var = 1.0;
        v.u_lfo = 0.0;
    } else {
        let mut ph = f32r(f32r(k as f64 / n as f64) * p.uni_phase);
        let u = f32r(f32r(k as f64 / (n - 1) as f64) * 2.0 - 1.0);
        v.u_pan = f32r(f32r(u * 0.0078125) * p.p[66] as f64);
        let mut s = u.abs();
        if k & 1 == 1 {
            s = -s;
        }
        if n & 1 == 1 && n < 2 * k {
            s = -s;
        }
        let d = f32r(s * UNISON_TABLE[p.p[70].clamp(0, 2) as usize][k] as f64);
        v.u_det = f32r(d * p.uni_s);
        if p.p[70] == 2 {
            let x = p.uni_phase;
            let x4 = (x * x) * (x * x);
            ph = f32r((v.u_det * 0.00057762265046662107).exp() * 100000.0 * x4 * x4);
        }
        v.u_phase = f32r(ph + 0.5 - rint(ph));
        v.u_var = f32r(((s.abs() - 1.0) * p.p[69] as f64 * 0.0078125f32 as f64 * 3.0 * ln2()).exp());
        v.u_lfo = f32r(f32r(s * p.p[69] as f64) * 0.00390625f32 as f64);
    }
    v.env.start(p, v.vel, v.u_var);
    v.cnt = 8;
    v.a.fill(0.0);
    v.t.fill(0.0);
    v.bl.fill(1.0);
    v.phase.fill(0.0);
    v.freq.fill(0.0);
    v.hz.fill(0.0);
    v.l2.fill(0.0);
    v.osc_top = 0;
    v.osc_age = 0;
    v.ctrl_left = 0;
    v.first = true;
    v.prev_ac = f32r(2147483648.0);
    v.fe_t = 0.0;
    v.fe_inc = f32r(p.fe_attack * p.block as f64);
    v.fe_curve = 0;
    v.knob_init = false;
    v.motion_init = false;
    v.lfo_phase = 0.0;
    v.lfo_r = p.lfo_attack;
    v.vib_r = p.vib_r;
    v.l = 0.0;
    v.u = 0.5;
    v.e = 0.0;
    v.lvl = [0.0; 6];
    v.glide_slope = [0.0; 6];
    v.glide_n = 0;
    v.glide_c = 0.0;
    v.porta_vel = if p.p[46] <= 0 { 1.0 } else { f32r(f32r(1.0 - v.vel * 0.85).powf(2.0)) };
    v.pluck_on = p.pluck_t >= 0.0 && p.p[35] == 0;
    v.pluck_cnt = p.pluck_start.min(-(rint(p.a / p.block as f64) as i64));
    v.pluck_level.fill(0.0);
    v.pluck_level[1] = 1.0;
    v.pluck_decay.fill(1.0);
    v.pluck_init = 0;
    v.pluck_dirty = true;
    v.trem = p.trem_m;
    v.lr_init = false;
    v.final_fcut = 0.0;
    v.final_fres = 0.0;
    v.nacc = 0.0;
    v.seed = seed;
    v.nseed = seed;
    v.rnd = rnd;
    v.lf0 = 0.0;
    v.f0 = 0.0;
    v.pos = 0.0;
    v.ph70 = 0.0;
    v.ph_ph = 0.0;
}

fn release_record(p: &Patch, v: &mut Record) {
    v.env.release();
    if p.pluck_t >= 0.0 && (p.p[35] == 0 || v.env.state > 5) {
        v.pluck_on = true;
        v.pluck_cnt = v.pluck_cnt.max(0);
    }
    if v.fe_inc > 0.0 {
        // a rising filter envelope jumps to the decay branch keeping its value
        let e = curve_value(if v.fe_curve == 0 { &p.curve_attack } else { &p.curve_decay }, v.fe_t);
        let [q, _, b] = p.curve_decay;
        let mut t = e;
        if q > 0.0 {
            t = 1.0 - ((1.0 - e) * q.abs() + 1.0).ln() / b;
        } else if q < 0.0 {
            t = (e * q.abs() + 1.0).ln() / b;
        }
        v.fe_t = f32r(t);
        v.fe_inc = f32r(p.fe_decay * p.block as f64);
        v.fe_curve = 1;
    }
}

// ------------------------------------------------------------------------------ device

struct Halcyon {
    eng: Box<Engine>,
    fs: f64,
    last: [f32; OWN],
    bpm: f64,
    custom: Box<[f32; CUSTOM]>,
    has_custom: bool,
    dirty: bool,
    rack_in: [i32; 10],
    rack_bpm: f64,
    rack_built: bool,
    tune: [f64; 128],
    bend: f64,
    bend_raw: f64,
    next_beat: f64,
    was_playing: bool,
}

impl Halcyon {
    fn new() -> Self {
        Self {
            eng: Engine::new(),
            fs: 0.0,
            last: [f32::NAN; OWN],
            bpm: 120.0,
            custom: Box::new([0.0; CUSTOM]),
            has_custom: false,
            dirty: true,
            rack_in: [0; 10],
            rack_bpm: 0.0,
            rack_built: false,
            tune: [0.0; 128],
            bend: 0.0,
            bend_raw: 0.0,
            next_beat: 0.0,
            was_playing: false,
        }
    }

    fn rebuild(&mut self) {
        self.dirty = false;
        let mut raw = [0.0f32; KNOBS + COMBOS];
        raw.copy_from_slice(&self.last[..KNOBS + COMBOS]);
        let custom = self.has_custom.then_some(&self.custom[..]);
        self.eng.p.build(&raw, custom, self.fs, self.bpm);
        let mut rack_in = [0i32; 10];
        for (i, r) in rack_in.iter_mut().enumerate().take(9) {
            *r = self.eng.p.p[90 + i];
        }
        rack_in[9] = self.eng.p.t[3];
        if !self.rack_built || rack_in != self.rack_in || self.bpm != self.rack_bpm {
            let p = self.eng.p.p;
            self.eng.rack.prepare(&p, self.fs, self.bpm);
            self.rack_in = rack_in;
            self.rack_bpm = self.bpm;
            self.rack_built = true;
        }
    }

    fn event(&mut self, e: &MidiEvent) {
        let k = e.d1.min(127) as i32;
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => {
                self.tune[k as usize] = 0.0;
                let vel = (e.d2 as f64 / 127.0).clamp(0.0, 1.0);
                // velocity to volume: Final.Vol = (11^(1.28·v) - 1) / 10 when on
                let vf = if self.eng.p.p[37] > 0 { (11f64.powf(1.28 * vel) - 1.0) / 10.0 } else { 1.0 };
                self.eng.note_on(k, vel, vf);
            }
            0x80 | 0x90 => {
                if let Some(i) = self.eng.find_held(k) {
                    self.eng.note_off(i);
                }
            }
            0xb0 if e.d1 == 120 || e.d1 == 123 => self.eng.all_notes_off(),
            0xe0 => {
                self.bend_raw = (((e.d2 as i32) << 7 | e.d1 as i32) - 8192) as f64 / 8192.0;
            }
            _ if e.status == TUNING => self.tune[k as usize] = e.tuning as f64 / 100.0,
            _ => {}
        }
    }
}

impl Dsp for Halcyon {
    fn reset(&mut self, sr: f32) {
        let sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        if self.fs != sr {
            self.fs = sr;
            self.eng.rack.allocate(sr);
        }
        self.rack_built = false;
        self.dirty = true;
        if self.last[0].is_finite() {
            self.rebuild();
        }
        self.eng.reset();
        self.tune = [0.0; 128];
        self.was_playing = false;
    }

    fn load_data(&mut self, data: &[u8]) {
        self.custom.fill(0.0);
        self.has_custom = data.len() >= 4;
        for (k, c) in data.chunks_exact(4).take(CUSTOM).enumerate() {
            let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            self.custom[k] = if v.is_finite() { v } else { 0.0 };
        }
        self.dirty = true;
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let mut changed = self.dirty;
        for i in 0..KNOBS + COMBOS {
            if cx.p[i].to_bits() != self.last[i].to_bits() {
                self.last[i] = cx.p[i];
                changed = true;
            }
        }
        self.last[OWN - 1] = cx.p[OWN - 1];
        let bpm = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 120.0 };
        if bpm != self.bpm {
            self.bpm = bpm;
            changed = true;
        }
        if changed {
            self.rebuild();
        }
        // the global LFO and phaser phases follow song-position jumps
        let beat = cx.transport.beat;
        if cx.transport.playing && (!self.was_playing || (beat - self.next_beat).abs() > 0.01) {
            let n_pos = (beat * 60.0 / bpm * self.fs).floor();
            self.eng.g.lfo_phase = modf(n_pos * self.eng.p.lfo_inc);
            self.eng.g.ph_phase = 4.0 * modf(n_pos * self.eng.p.ph_inc / 4.0);
        }
        self.was_playing = cx.transport.playing;
        let [l, r] = output;
        let n = l.len().min(r.len());
        self.next_beat = beat + bpm / 60.0 * n as f64 / self.fs;
        l[..n].fill(0.0);
        r[..n].fill(0.0);
        let mut ev = 0;
        let mut pos = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            let len = (until - pos).min(MAX_HOST);
            self.bend = self.bend_raw * self.last[OWN - 1] as f64 * 100.0;
            if self.eng.idle() && self.eng.rack.quiet() {
                // nothing sounds: only the plugin-wide phases and counters run
                let p = &self.eng.p;
                self.eng.g.advance(p, len);
                self.eng.n += len as i64;
                self.eng.rack.advance(len);
                self.eng.trem_prev = self.eng.p.trem;
            } else {
                self.eng.render(&mut l[pos..pos + len], &mut r[pos..pos + len], &self.tune, self.bend);
            }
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
    use crate::plugins::{MidiEvent, Plugin};

    fn ev(status: u8, d1: u8, d2: u8) -> MidiEvent {
        MidiEvent { offset: 0, status, d1, d2, tuning: 0 }
    }

    /// Render `blocks` blocks of 512, the note on at block 0 and off at `off`.
    fn play(p: &mut Box<dyn Plugin>, key: u8, off: usize, blocks: usize, extra: &[(usize, MidiEvent)]) -> Vec<f32> {
        let zero = vec![0.0f32; 512];
        let mut y = Vec::new();
        for b in 0..blocks {
            let mut e = Vec::new();
            if b == 0 {
                e.push(ev(0x90, key, 100));
            }
            if b == off {
                e.push(ev(0x80, key, 0));
            }
            e.extend(extra.iter().filter(|(at, _)| *at == b).map(|(_, x)| *x));
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &e);
            assert!(l.iter().chain(&r).all(|x| x.is_finite()), "not finite");
            y.extend(l);
        }
        y
    }

    fn hz(s: &[f32]) -> f64 {
        let ups = s.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
        ups / (s.len() as f64 / 48000.0)
    }

    /// The default patch (an open saw) plays key 69 at 440 Hz (with the default filter the
    /// fundamental dominates the zero crossings at this key once lowpassed by the test's own
    /// one-pole), stays finite and releases to silence.
    #[test]
    fn halcyon_plays() {
        let mut p = crate::plugins::builtin::create("karvus.halcyon", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let y = play(&mut p, 69, 60, 200, &[]);
        let s = &y[4800..28800];
        let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.05 && peak < 4.0, "peak {peak}");
        // a saw's zero crossings: one upward crossing per period after a gentle lowpass
        let mut lp = 0.0f32;
        let f: Vec<f32> = s
            .iter()
            .map(|&x| {
                lp += (x - lp) * 0.02;
                lp
            })
            .collect();
        let got = hz(&f[2400..]);
        assert!((got - 440.0).abs() < 5.0, "{got} Hz");
        assert!(y[150 * 512..].iter().all(|x| x.abs() < 1e-4), "still sounding");
    }

    /// Pitch bend up 2 semitones (the default range) and a +1200 c key tuning move the pitch.
    #[test]
    fn halcyon_bend_and_tuning() {
        let lowpassed_hz = |y: &[f32]| {
            let mut lp = 0.0f32;
            let f: Vec<f32> = y
                .iter()
                .map(|&x| {
                    lp += (x - lp) * 0.02;
                    lp
                })
                .collect();
            hz(&f[2400..])
        };
        let mut p = crate::plugins::builtin::create("karvus.halcyon", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let y = play(&mut p, 57, 100, 60, &[(0, ev(0xe0, 0x7f, 0x7f))]);
        let got = lowpassed_hz(&y[9600..28800]);
        let want = 220.0 * 2f64.powf(2.0 * 8191.0 / 8192.0 / 12.0);
        assert!((got - want).abs() < 4.0, "bend: {got} vs {want}");
        let mut p = crate::plugins::builtin::create("karvus.halcyon", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let tun = MidiEvent { offset: 0, status: crate::plugins::TUNING, d1: 57, d2: 0, tuning: 120000 };
        let y = play(&mut p, 57, 100, 60, &[(0, tun)]);
        let got = lowpassed_hz(&y[9600..28800]);
        assert!((got - 440.0).abs() < 5.0, "tuning: {got}");
    }

    /// Unison, filter envelope, resonance, phaser, harmonizer, pluck, LFO and the whole rack
    /// at once: finite, audible, and quiet after the release and the effect tails.
    #[test]
    fn halcyon_everything_on() {
        let mut p = crate::plugins::builtin::create("karvus.halcyon", 48000.0).unwrap();
        let set: &[(usize, f32)] = &[(65, 5.0), (52, 600.0), (59, 600.0), (71, 700.0), (73, 2600.0), (79, 600.0), (80, 400.0), (83, 700.0), (31, 400.0), (41, 300.0), (25, 400.0), (90, 2.0), (91, 400.0), (92, 2.0), (93, 400.0), (94, 400.0), (95, 96.0), (96, 3.0), (97, 400.0), (106, 2.0)];
        for &(i, v) in set {
            let d = &crate::plugins::builtin::find("karvus.halcyon").unwrap().params[i];
            p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
        }
        p.activate(48000.0, 512).unwrap();
        let y = play(&mut p, 60, 40, 600, &[]);
        let peak = y[..40 * 512].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.02 && peak < 8.0, "peak {peak}");
        assert!(y[560 * 512..].iter().all(|x| x.abs() < 1e-3), "tail still sounding");
    }

    /// FL's state of an untouched instance maps onto the defaults; a Custom table comes back as
    /// the data block and plays.
    #[test]
    fn halcyon_state() {
        let d = &super::P;
        let mut s: Vec<u8> = 12i32.to_le_bytes().to_vec();
        for k in 0..100 {
            s.extend((d[k].default as i32).to_le_bytes());
        }
        for k in 0..7 {
            s.extend((d[100 + k].default as i32).to_le_bytes());
        }
        s.extend(0i32.to_le_bytes());
        let (params, data) = super::harmless_params(&s).unwrap();
        for (k, pd) in d.iter().enumerate() {
            assert_eq!(params[k], pd.default, "{}", pd.name);
        }
        assert!(data.is_empty());
        assert!(super::harmless_params(&s[..40]).is_none());

        // a Custom colour: only the fundamental
        let mut s2 = s[..s.len() - 4].to_vec();
        s2[4 + 4 * 104..4 + 4 * 104 + 4].copy_from_slice(&11i32.to_le_bytes());
        s2.extend(524i32.to_le_bytes());
        for k in 0..1048 {
            s2.extend(if k == 0 { 1.0f32 } else { 0.0 }.to_le_bytes());
        }
        let (id, params, data) = super::super::generator("Harmless", &s2, &[], None, 96).unwrap();
        assert_eq!(id, "karvus.halcyon");
        assert_eq!(params[104], 11.0);
        assert_eq!(data.len(), 4 * 1048);
        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        let saved = crate::plugins::builtin::state_with_data(&p.save_state().unwrap(), &data).unwrap();
        assert!(p.load_state(&saved));
        for (i, v) in params.iter().enumerate() {
            let pd = &d[i];
            p.set_param(i, ((v - pd.min) / (pd.max - pd.min)) as f64);
        }
        p.activate(48000.0, 512).unwrap();
        let y = play(&mut p, 69, 100, 40, &[]);
        let s = &y[9600..19200];
        let got = hz(s);
        assert!((got - 440.0).abs() < 5.0, "custom sine at {got} Hz");
    }
}
