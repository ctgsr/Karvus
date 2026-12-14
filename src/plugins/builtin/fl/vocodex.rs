// SPDX-License-Identifier: AGPL-3.0-or-later
//! Carrier: a multiband vocoder compatible with FL Studio's Vocodex. Ported from LYNX SHARE
//! (src/core/Vocodex.cpp / Vocodex.h, AGPL-3.0-or-later, © the LYNX SHARE authors), a
//! clean-room rebuild of the plugin's engine (no Image-Line code or data).
//!
//! The modulator (a voice) is split into 5…100 bands of 64-bit band-pass cascades (2×
//! oversampled where a band reaches high, octave-level multirate in Draft), each band's level
//! is followed (peak or RMS hold, gate, saturation, multi-stage attack / release smoothing,
//! unison voices) and imposed on the same band of the carrier (a synth). Pass-through of both
//! signals, carrier noise and the consonant / carrier contour are there too. Its 13 maps and
//! layout options are the data block (FL's own saved state); without one it starts from LYNX's
//! default (24 bands). Routing: the modulator comes from the sidechain (or the carrier, as the
//! state's inputs say); with no sidechain routed it falls back to FL's L/R mode (left =
//! modulator, right = carrier). Not ported: the Soundgoodizer stage and the internal Sytrus
//! carrier (they need files of an FL installation; with no sidechain the L/R mode plays
//! instead), the map editor. FL's x87 kernels run in f64 here. Hold windows longer than
//! 0.26 s (or the window loaded) are clamped when a control changes while running.

use super::envmap::Map;
use super::i32_at;
use crate::dsp::effects::{text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;
use std::sync::OnceLock;

const LN2: f64 = std::f64::consts::LN_2;
const PI: f64 = std::f64::consts::PI;
const MAX_VOICES: usize = 6;
const MAX_ORDER: usize = 4;
const LEVELS: usize = 6;
const STAGES: usize = 8;
const FIFO: usize = 16;
const LN_HUNDREDTH: f64 = -4.605_170_185_988_091_8;
const TINY: f32 = 5.960_464_5e-08;
const NO_TAIL: i32 = i32::MAX;
const CHUNK: usize = 512;

/// FL's controls 0…19 (the state's order); Karvus leaves out 1 (the Soundgoodizer stage).
const RANGES: [(i32, i32); 20] = [
    (0, 2000), (0, 1000), (0, 16000), (0, 65536), (0, 16000), (0, 65536), (0, 12800), (0, 65536), (0, 10000), (0, 10000),
    (0, 2000), (0, 10000), (0, 2000), (0, 1), (5, 1000), (0, 100), (0, 4000), (-1200, 1200), (0, 1000), (-256, 256),
];
/// Karvus parameter i → FL control.
fn fl_index(i: usize) -> usize {
    if i == 0 {
        0
    } else {
        i + 1
    }
}
const WET: usize = 0;
const MOD_VOL: usize = 2;
const MOD_HP: usize = 3;
const CAR_VOL: usize = 4;
const CAR_LP: usize = 5;
const CAR_NOISE: usize = 6;
const NOISE_HP: usize = 7;
const HOLD: usize = 8;
const ATTACK: usize = 9;
const ATTACK_CURVE: usize = 10;
const RELEASE: usize = 11;
const RELEASE_CURVE: usize = 12;
const FREEZE: usize = 13;
const BAND_WIDTH: usize = 14;
const FLATNESS: usize = 15;
const MOD_BAND_WIDTH: usize = 16;
const MOD_PITCH: usize = 17;
const UNISON_PITCH: usize = 18;
const UNISON_PAN: usize = 19;

fn time_ms(v: f32) -> f64 {
    ((((v.round() * 9.999_999_75e-05) as f64) * 501f64.ln()).exp() - 1.0) as f32 as f64 * 2.0
}
fn pct(v: f32, of: f32) -> String {
    format!("{}%", (v / of * 100.0).round() as i32)
}
fn hz_text(v: f32) -> String {
    let hz = pass_hz(v.round() as i32);
    if hz >= 1000.0 {
        format!("{:.2} kHz", hz / 1000.0)
    } else {
        format!("{hz:.0} Hz")
    }
}

const P: &[ParamDesc] = &[
    text("Wet", 0.0, 2000.0, 500.0, |v| pct(v, 1000.0)),
    text("Modulator pass", 0.0, 16000.0, 0.0, |v| pct(v, 12800.0)),
    text("Modulator high-pass", 0.0, 65536.0, 0.0, |v| if v.round() == 0.0 { "Off".into() } else { hz_text(v) }),
    text("Carrier pass", 0.0, 16000.0, 0.0, |v| pct(v, 12800.0)),
    text("Carrier low-pass", 0.0, 65536.0, 65536.0, |v| if v.round() == 65536.0 { "Off".into() } else { hz_text(v) }),
    text("Carrier noise", 0.0, 12800.0, 0.0, |v| pct(v, 12800.0)),
    text("Noise high-pass", 0.0, 65536.0, 0.0, |v| if v.round() == 0.0 { "Off".into() } else { hz_text(v) }),
    text("Hold", 0.0, 10000.0, 1000.0, |v| format!("{:.1} ms", time_ms(v) * 0.25)),
    text("Attack", 0.0, 10000.0, 1000.0, |v| format!("{:.1} ms", time_ms(v))),
    text("Attack curve", 0.0, 2000.0, 1000.0, |v| format!("{:.2}", 2f32.powf(v * 0.001))),
    text("Release", 0.0, 10000.0, 3000.0, |v| format!("{:.1} ms", time_ms(v) * 2.0)),
    text("Release curve", 0.0, 2000.0, 1000.0, |v| format!("{:.2}", 2f32.powf(v * 0.001))),
    toggle("Freeze", false),
    text("Band width", 5.0, 1000.0, 500.0, |v| pct(v, 1000.0)),
    text("Flatness", 0.0, 100.0, 0.0, |v| pct(v, 100.0)),
    text("Modulator band width", 0.0, 4000.0, 2000.0, |v| format!("{:.2}x", 2f32.powf(v * 0.001) * 0.25)),
    text("Modulator pitch", -1200.0, 1200.0, 0.0, |v| format!("{:+.0} cents", -v)),
    text("Unison pitch", 0.0, 1000.0, 0.0, |v| format!("{:.0} cents", v * 1.2)),
    text("Unison pan", -256.0, 256.0, 0.0, |v| pct(v, 256.0)),
];

pub static CARRIER: Desc = Desc {
    id: "karvus.carrier",
    name: "Carrier",
    category: "Glitch",
    instrument: false,
    help: "Multiband vocoder: the sidechain (a voice) shapes this track (a synth). With no sidechain, the left channel is the voice and the right the synth. Also plays the matching effect of imported .flp projects, with their band maps.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Carrier::new()),
};

// ------------------------------------------------------------------------------ state

/// One map as FL stores it: accumulated x, level, tension, mode per point.
#[derive(Clone, Debug, Default)]
pub struct MapData {
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    pub tension: Vec<f32>,
    pub mode: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct State {
    pub maps: Vec<MapData>,
    pub params: [i32; 20],
    pub hold_mode: i32,
    pub order: usize,
    pub unison: usize,
    pub bands: usize,
    pub draft_field: i32,
    pub mod_in: i32,
    pub car_in: i32,
    pub lr_encoding: bool,
    pub min_times: bool,
    pub to_mod: bool,
    pub subtractive_gate: bool,
    pub to_noise: bool,
    pub from_car: bool,
    pub from_consonants: bool,
    pub map_axis: [u8; 13],
}

impl State {
    fn draft(&self) -> bool {
        self.draft_field == 0
    }
}

pub fn parse_state(d: &[u8]) -> Option<State> {
    let f64_at = |o: usize| d.get(o..o + 8).map(|b| f64::from_le_bytes(b.try_into().unwrap()));
    let mut version = i32_at(d, 0)? as u32;
    if version > 0xffff {
        version >>= 16;
    }
    if !(5..=8).contains(&version) {
        return None;
    }
    let mut o = 4;
    let mut maps = Vec::with_capacity(13);
    for _ in 0..13 {
        let n = i32_at(d, o + 8)?;
        if !(0..=4096).contains(&n) || o + 12 + 24 * n as usize + 20 > d.len() {
            return None;
        }
        o += 12;
        let mut m = MapData::default();
        let mut x = 0.0;
        for _ in 0..n {
            x += f64_at(o)?;
            m.x.push(x);
            m.y.push(f64_at(o + 8)?);
            m.tension.push(f32::from_le_bytes(d[o + 16..o + 20].try_into().ok()?));
            m.mode.push(d[o + 20]);
            o += 24;
        }
        o += 20;
        maps.push(m);
    }
    if o + 20 * 4 + 0x24 > d.len() {
        return None;
    }
    let mut params = [0i32; 20];
    for p in &mut params {
        *p = i32_at(d, o)?;
        o += 4;
    }
    let mut s = State {
        maps,
        params,
        hold_mode: i32_at(d, o)?.clamp(0, 1),
        order: i32_at(d, o + 4)?.clamp(1, MAX_ORDER as i32) as usize,
        unison: i32_at(d, o + 8)?.clamp(0, 4) as usize,
        bands: i32_at(d, o + 12)?.clamp(5, 100) as usize,
        draft_field: i32_at(d, o + 16)?,
        mod_in: i32_at(d, o + 20)?,
        car_in: i32_at(d, o + 24)?,
        lr_encoding: d[o + 28] != 0,
        min_times: d[o + 29] != 0,
        to_mod: d[o + 30] != 0,
        subtractive_gate: d[o + 32] != 0,
        to_noise: d[o + 33] != 0,
        from_car: d[o + 34] != 0,
        from_consonants: d[o + 35] != 0,
        map_axis: [0; 13],
    };
    o += 0x24;
    if o + 13 <= d.len() {
        s.map_axis.copy_from_slice(&d[o..o + 13]);
    }
    Some(s)
}

/// LYNX's new Vocodex (FL's constructor maps, 24 bands, the modulator on the side input).
fn default_state_bytes() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(0x0008_0000u32.to_le_bytes());
    let fs = freq_scale();
    let low = (0.057762265046662105f64 * -29.0).exp() * 440.0;
    const LEVEL: [f64; 13] = [0.5, 0.5, 0.5, 0.0, 0.0, 0.5, 0.5, 0.5, 0.0, 0.5, 0.5, 0.0, 0.0];
    for m in 0..13 {
        let pts = match m {
            8 => [fs.to_y(low) as f32 as f64, fs.to_y(20000.0) as f32 as f64],
            12 => [0.0, 1.0],
            _ => [LEVEL[m], LEVEL[m]],
        };
        b.extend(3i32.to_le_bytes());
        b.extend(3i32.to_le_bytes());
        b.extend(2i32.to_le_bytes());
        for (k, y) in pts.iter().enumerate() {
            b.extend((k as f64).to_le_bytes());
            b.extend(y.to_le_bytes());
            b.extend(0f32.to_le_bytes());
            b.extend([0u8; 4]);
        }
        for v in [0i32, -1, -1, -1, -1] {
            b.extend(v.to_le_bytes());
        }
    }
    for v in [500i32, 0, 0, 0, 0, 65536, 0, 0, 1000, 1000, 1000, 3000, 1000, 0, 500, 0, 2000, 0, 0, 0] {
        b.extend(v.to_le_bytes());
    }
    for v in [0i32, 2, 0, 24, 1, 1, 0] {
        b.extend(v.to_le_bytes());
    }
    b.extend([0u8, 1, 0, 1, 1, 0, 0, 1]);
    b.extend((0..13).map(|m| (m == 3 || m == 4) as u8));
    b.push(0);
    b.extend(0i32.to_le_bytes());
    b
}

/// FL's state without LYNX SHARE's install-data trailer (records, their u32 length, "LXVXDATA").
pub fn strip_trailer(d: &[u8]) -> &[u8] {
    let n = d.len();
    if n < 12 || &d[n - 8..] != b"LXVXDATA" {
        return d;
    }
    let len = u32::from_le_bytes(d[n - 12..n - 8].try_into().unwrap()) as usize;
    if len > n - 12 {
        return d;
    }
    &d[..n - 12 - len]
}

/// The device's parameters for an FL state (FL's controls without the Soundgoodizer amount).
pub fn carrier_params(d: &[u8]) -> Option<Vec<f32>> {
    let s = parse_state(strip_trailer(d))?;
    Some((0..P.len()).map(|i| {
        let k = fl_index(i);
        s.params[k].clamp(RANGES[k].0, RANGES[k].1) as f32
    }).collect())
}

// ------------------------------------------------------------------------------ helpers

/// FL's frequency scale: map y ↔ Hz.
struct FreqScale {
    a: f64,
    b: f64,
    p: f64,
    k4: f64,
    k5: f64,
    k6: f64,
    k7: f64,
}

fn freq_scale() -> &'static FreqScale {
    static S: OnceLock<FreqScale> = OnceLock::new();
    S.get_or_init(|| {
        let a = (0.057762265046662105f64 * -33.0).exp() * 440.0;
        let b = (0.057762265046662105f64 * 67.0).exp() * 440.0;
        let p2 = 1.0;
        let p = (2f64.ln() / (b * 2.0 / a).ln()) * p2 + a * (1.0 / b) * (1.0 - p2);
        let q = (p2 * b) / a;
        let l3 = (q + 1.0).ln();
        FreqScale { a, b, p, k4: 1.0 / l3, k5: (1.0 / (1.0 - p)) * l3, k6: q / (b - a), k7: 1.0 / q }
    })
}

impl FreqScale {
    fn to_hz(&self, y: f64) -> f64 {
        if self.p <= y {
            (((y - self.p) * self.k5).exp() - 1.0) * (self.b - self.a) * self.k7 + self.a
        } else {
            (y * self.a) / self.p
        }
    }
    fn to_y(&self, f: f64) -> f64 {
        if self.a <= f {
            self.p + ((f - self.a) * self.k6 + 1.0).ln() * self.k4 * (1.0 - self.p)
        } else {
            (f * self.p) / self.a
        }
    }
}

/// Maps 1 (pan), 2 (gain offset) and 10 (pitch) are read centred.
const MAP_CENTRE: [f64; 13] = [0.0, 0.5, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0];

fn map_reader(m: &MapData, centre: f64) -> Map {
    let mut pts = Vec::with_capacity(m.x.len());
    let (mut prev_x, mut prev_y) = (0.0, 0.0f32);
    for i in 0..m.x.len() {
        let mut y = m.y.get(i).copied().unwrap_or(0.0) as f32;
        if y.is_nan() {
            y = prev_y;
        }
        prev_y = y;
        pts.push((m.x[i] - prev_x, y as f64, m.tension.get(i).copied().unwrap_or(0.0), m.mode.get(i).copied().unwrap_or(0)));
        prev_x = m.x[i];
    }
    Map::new(&pts, centre)
}

/// base^x: integer exponents by repeated products, others through exp.
fn pow_float(base: f32, x: f32) -> f32 {
    if x == 0.0 {
        return 1.0;
    }
    let r = x.round_ties_even();
    if r == x {
        let k = r as i32;
        let (mut p, mut b) = (1.0f64, base as f64);
        let mut a = k.unsigned_abs();
        while a != 0 {
            if a & 1 != 0 {
                p *= b;
            }
            b *= b;
            a >>= 1;
        }
        return (if k < 0 { 1.0 / p } else { p }) as f32;
    }
    (x as f64 * (base as f64).ln()).exp() as f32
}

/// (11^l − 1)/10 with l = v·scale.
fn curve11(v: i32, scale: f32) -> f64 {
    let l = v as f32 * scale;
    if l == 1.0 {
        return 1.0;
    }
    ((((l * 2.397_895_3) as f64).exp() - 1.0) * 0.1f32 as f64) as f32 as f64
}

/// (7^l − 1)/6.
fn curve7(l: f32) -> f32 {
    if l == 1.0 {
        return 1.0;
    }
    ((((l * 1.945_910_1) as f64).exp() - 1.0) * 0.166_666_67f32 as f64) as f32
}

/// (3^(2m) − 1)/2.
fn curve3(m: f64) -> f64 {
    let h = (m * 2.0) as f32;
    if h == 1.0 {
        return 1.0;
    }
    ((((h * 1.098_612_3) as f64).exp() - 1.0) * 0.5f32 as f64) as f32 as f64
}

fn flush_to_float(v: f64) -> f64 {
    let f = v as f32;
    if f.abs() < TINY {
        0.0
    } else {
        f as f64
    }
}

/// The pass filters' frequency: 40 Hz × 375^(v / 65536).
fn pass_hz(v: i32) -> f32 {
    (((v as f64 * 375f64.ln()) / (2f64.ln() * 65536.0) * LN2).exp() * 40.0) as f32
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    f: f32,
    bw: f32,
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    s: [f64; 8],
}

impl Biquad {
    /// Band-pass with a constant 0 dB peak; w0 = 2π/fs.
    fn band_pass(&mut self, w0: f64) {
        let w = self.f as f64 * w0;
        let (sn, cs) = (w.sin(), w.cos());
        let x = 0.34657359027997264 * self.bw as f64 * w / sn;
        let alpha = sn * ((x.exp() - (-x).exp()) * 0.5);
        let d = 1.0 / (alpha + 1.0);
        self.a1 = d * cs * -2.0;
        self.a2 = d * (1.0 - alpha);
        self.b1 = 0.0;
        self.b0 = d * alpha;
        self.b2 = d * -alpha;
    }

    fn low_high_pass(&mut self, high: bool, w0: f64, q: f64) {
        let w = self.f as f64 * w0;
        let (sn, cs) = (w.sin(), w.cos());
        let alpha = sn * q;
        let d = 1.0 / (alpha + 1.0);
        self.a1 = d * cs * -2.0;
        self.a2 = d * (1.0 - alpha);
        if !high {
            self.b1 = d * (1.0 - cs);
            self.b0 = self.b1 * 0.5f32 as f64;
        } else {
            self.b1 = d * -(cs + 1.0);
            self.b0 = -self.b1 * 0.5f32 as f64;
        }
        self.b2 = self.b0;
    }

    /// Stereo float signal in place; the state is rounded to float once per call.
    fn run32(&mut self, x: &mut [f32], n: usize) {
        let [mut x1l, mut x1r, mut x2l, mut x2r, mut y1l, mut y1r, mut y2l, mut y2r] = self.s;
        for k in 0..n {
            let (xl, xr) = (x[2 * k] as f64, x[2 * k + 1] as f64);
            let yl = xl * self.b0 + (((x1l * self.b1 - y2l * self.a2) + x2l * self.b2) - y1l * self.a1);
            let yr = xr * self.b0 + (((x1r * self.b1 - y2r * self.a2) + x2r * self.b2) - y1r * self.a1);
            x[2 * k] = yl as f32;
            x[2 * k + 1] = yr as f32;
            (x2l, x2r, x1l, x1r, y2l, y2r, y1l, y1r) = (x1l, x1r, xl, xr, y1l, y1r, yl, yr);
        }
        self.s = [x1l, x1r, x2l, x2r, y1l, y1r, y2l, y2r].map(flush_to_float);
    }

    fn run32_mono(&mut self, x: &mut [f32]) {
        let (mut x1, mut x2, mut y1, mut y2) = (self.s[0], self.s[2], self.s[4], self.s[6]);
        for v in x.iter_mut() {
            let xv = *v as f64;
            let y = xv * self.b0 + (((x1 * self.b1 - y2 * self.a2) + x2 * self.b2) - y1 * self.a1);
            *v = y as f32;
            (x2, x1, y2, y1) = (x1, xv, y1, y);
        }
        self.s[0] = x1;
        self.s[2] = x2;
        self.s[4] = y1;
        self.s[6] = y2;
        self.s = self.s.map(flush_to_float);
    }
}

/// A band filter cascade over a stereo 64-bit signal (b1 = 0), stage after stage per sample.
fn cascade(filters: &mut [Biquad], input: &[f64], out: &mut [f64], n: usize) {
    for k in 0..n {
        let (mut xl, mut xr) = (input[2 * k], input[2 * k + 1]);
        for f in filters.iter_mut() {
            let s = &mut f.s;
            let yl = xl * f.b0 + ((s[2] * f.b2 - s[6] * f.a2) - s[4] * f.a1);
            let yr = xr * f.b0 + ((s[3] * f.b2 - s[7] * f.a2) - s[5] * f.a1);
            *s = [xl, xr, s[0], s[1], yl, yr, s[4], s[5]];
            xl = yl;
            xr = yr;
        }
        out[2 * k] = xl;
        out[2 * k + 1] = xr;
    }
}

const HALF_A: [f64; 3] = [0.14737711360104661, 0.48246854276970014, 0.88300502576937312];
const HALF_B: [f64; 3] = [0.039151597734460045, 0.30264684832849342, 0.6746159185469639];

/// A polyphase all-pass half-band pair (two 3-section all-pass chains).
#[derive(Clone, Copy, Default)]
struct HalfBand {
    s: [[f64; 2]; 12],
}

impl HalfBand {
    fn round_state(&mut self) {
        for i in 0..6 {
            for c in 0..2 {
                self.s[i][c] = flush_to_float(self.s[i][c]);
            }
        }
    }

    /// n frames in → 2n frames out.
    fn up(&mut self, input: &[f32], out: &mut [f32], n: usize) {
        let s = &mut self.s;
        for k in 0..n {
            for c in 0..2 {
                let x = input[2 * k + c] as f64;
                let t0 = s[6][c] + (x - s[0][c]) * HALF_A[0];
                s[6][c] = x;
                s[0][c] = t0;
                let t3 = s[9][c] + (x - s[3][c]) * HALF_B[0];
                s[9][c] = x;
                s[3][c] = t3;
                let t1 = s[7][c] + (s[0][c] - s[1][c]) * HALF_A[1];
                s[7][c] = s[0][c];
                s[1][c] = t1;
                let t4 = s[10][c] + (s[3][c] - s[4][c]) * HALF_B[1];
                s[10][c] = s[3][c];
                s[4][c] = t4;
                let t2 = s[8][c] + (s[1][c] - s[2][c]) * HALF_A[2];
                s[2][c] = t2;
                let t5 = s[11][c] + (s[4][c] - s[5][c]) * HALF_B[2];
                s[5][c] = t5;
                out[4 * k + 2 + c] = t2 as f32;
                out[4 * k + c] = t5 as f32;
                s[8][c] = s[1][c];
                s[11][c] = s[4][c];
            }
        }
        self.round_state();
    }

    /// 2n frames in → n frames out.
    fn down(&mut self, input: &[f32], out: &mut [f32], n: usize) {
        let s = &mut self.s;
        for k in 0..n {
            for c in 0..2 {
                let (x0, x1) = (input[4 * k + c] as f64, input[4 * k + 2 + c] as f64);
                let t0 = s[6][c] + (x0 - s[0][c]) * HALF_A[0];
                s[6][c] = x0;
                s[0][c] = t0;
                let t3 = s[9][c] + (x1 - s[3][c]) * HALF_B[0];
                s[9][c] = x1;
                s[3][c] = t3;
                let t1 = s[7][c] + (s[0][c] - s[1][c]) * HALF_A[1];
                s[7][c] = s[0][c];
                s[1][c] = t1;
                let t4 = s[10][c] + (s[3][c] - s[4][c]) * HALF_B[1];
                s[10][c] = s[3][c];
                s[4][c] = t4;
                let t2 = s[8][c] + (s[1][c] - s[2][c]) * HALF_A[2];
                s[8][c] = s[1][c];
                s[2][c] = t2;
                let t5 = s[11][c] + (s[4][c] - s[5][c]) * HALF_B[2];
                s[11][c] = s[4][c];
                s[5][c] = t5;
                out[2 * k + c] = ((t5 + t2) * 0.5) as f32;
            }
        }
        self.round_state();
    }
}

/// Maximum over the current sample and the W − 1 before it (van Herk / Gil-Werman). The ring
/// is sized for windows up to its capacity, so a window change while running does not allocate.
#[derive(Clone, Default)]
struct SlidingMax {
    window: usize,
    want: usize,
    ring: Vec<f32>,
    suffix: Vec<f32>,
    pos: usize,
    run: f32,
}

impl SlidingMax {
    fn reserve(&mut self, cap: usize) {
        if self.ring.len() < cap {
            self.ring = vec![0.0; cap];
            self.suffix = vec![0.0; cap + 1];
        }
    }
    /// A new window (clamped to the capacity); cleared.
    fn setup(&mut self, w: usize) {
        self.want = w.max(1);
        self.window = w.clamp(1, self.ring.len().max(1));
        self.clear();
    }
    fn clear(&mut self) {
        let w = self.window;
        if self.ring.len() >= w && self.suffix.len() > w {
            self.ring[..w].fill(0.0);
            self.suffix[..w].fill(0.0);
            self.suffix[w] = f32::NEG_INFINITY;
        }
        self.pos = 0;
        self.run = 0.0;
    }
    fn process(&mut self, e: &mut [f32]) {
        let w = self.window;
        if w <= 1 || self.ring.len() < w {
            return;
        }
        let n = e.len();
        let mut k = 0;
        while k < n {
            let seg = (n - k).min(w - self.pos);
            let mut g = if self.pos == 0 { e[k] } else { self.run };
            for i in 0..seg {
                let j = self.pos + i;
                let v = e[k + i];
                self.ring[j] = v;
                g = if g < v { v } else { g };
                let t = self.suffix[j + 1];
                e[k + i] = if g < t { t } else { g };
            }
            self.run = g;
            self.pos += seg;
            k += seg;
            if self.pos == w {
                let mut m = self.ring[w - 1];
                self.suffix[w - 1] = m;
                for q in (0..w - 1).rev() {
                    let u = self.ring[q];
                    m = if m < u { u } else { m };
                    self.suffix[q] = m;
                }
                self.pos = 0;
            }
        }
    }
}

/// √(mean over W samples of the input), a double running sum over a float ring.
#[derive(Clone, Default)]
struct MovingRms {
    window: usize,
    want: usize,
    pos: usize,
    ring: Vec<f32>,
    sum: f64,
    scale: f32,
}

impl MovingRms {
    fn reserve(&mut self, cap: usize) {
        if self.ring.len() < cap {
            self.ring = vec![0.0; cap];
        }
    }
    fn setup(&mut self, w: usize) {
        self.want = w.max(1);
        self.window = w.clamp(1, self.ring.len().max(1));
        self.scale = (1.0 / (self.window * 2) as f64) as f32;
        self.clear();
    }
    fn clear(&mut self) {
        let w = self.window.min(self.ring.len());
        self.ring[..w].fill(0.0);
        self.pos = 0;
        self.sum = 0.0;
    }
    fn run(&mut self, e: &mut [f32]) {
        if self.ring.len() < self.window || self.window == 0 {
            return;
        }
        let (mut s, mut p) = (self.sum, self.pos);
        for v in e.iter_mut() {
            p += 1;
            if self.window <= p {
                p = 0;
            }
            s = (s - self.ring[p] as f64) + *v as f64;
            self.ring[p] = *v;
            *v = (s * self.scale as f64) as f32;
        }
        self.sum = s;
        self.pos = p;
        for v in e.iter_mut() {
            *v = v.max(0.0).sqrt();
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Smoother {
    ca: f64,
    cr: f64,
    y: f64,
}

/// `count` one-pole stages over `e`, sample by sample through the stages.
fn run_smoothers(st: &mut [Smoother; STAGES], count: usize, e: &mut [f32]) {
    let st = &mut st[..count.min(STAGES)];
    for v in e.iter_mut() {
        let mut f = *v;
        for s in st.iter_mut() {
            let x = f as f64;
            let c = if x >= s.y { s.ca } else { s.cr };
            s.y = (s.y - x) * c + x;
            f = s.y as f32;
        }
        *v = f;
    }
    for s in st.iter_mut() {
        if !((TINY as f64) < s.y.abs()) {
            s.y = 0.0;
        }
    }
}

/// Stage count round(order + 0.5), each stage t/√order, the last scaled by its fraction.
fn setup_smoother(stages: &mut [Smoother; STAGES], att: f64, att_order: f64, rel: f64, rel_order: f64, keep: bool) -> usize {
    let att_order = att_order.max(1.0);
    let ro = if 1.0 < rel_order { rel_order } else { 1.0 };
    let n1 = (att_order + 0.5).round_ties_even() as usize;
    let n2 = (ro + 0.5).round_ties_even() as usize;
    let n = n1.max(n2).min(STAGES);
    let mut att = att / att_order.sqrt();
    let mut rel = rel / ro.sqrt();
    for i in 0..n {
        if n1 - 1 <= i {
            att = if i < n1 { att * (1.0 - (n1 as f64 - att_order)) } else { 0.0 };
        }
        if n2 - 1 <= i {
            rel = if i < n2 { rel * (1.0 - (n2 as f64 - ro)) } else { 0.0 };
        }
        let ca = if att > 0.0 { (LN_HUNDREDTH / att.max(1.0)).exp() } else { 0.0 };
        let cr = if rel > 0.0 { (LN_HUNDREDTH / rel.max(1.0)).exp() } else { 0.0 };
        let s = &mut stages[i];
        s.ca = ca;
        s.cr = cr;
        if !keep {
            s.y = 0.0;
        }
    }
    n
}

/// A gain ramp over a block, slope limited: (start, per-sample delta).
fn ramp(current: &mut f32, target: f32, max_slope: f32, n: usize) -> (f32, f32) {
    let start = *current;
    let mut d = target - start;
    if d != 0.0 {
        *current = target;
        d /= n as f32;
        if max_slope < d.abs() {
            d = max_slope.copysign(d);
            *current = start + d * n as f32;
            if current.abs() < 1e-30 {
                *current = 0.0;
            }
        }
    }
    (start, d)
}

/// Per-sample gains of a ramp, two interleaved accumulators as the engine sums them.
fn ramp_gains(g: f32, d: f32, gg: &mut [f32]) {
    let n = gg.len();
    let (mut ge, mut go) = (g + 0.0, g + d);
    let d2 = d + d;
    let mut k = 0;
    while k + 8 <= n {
        gg[k] = ge;
        gg[k + 1] = go;
        gg[k + 2] = ge + d2;
        gg[k + 3] = go + d2;
        gg[k + 4] = gg[k + 2] + d2;
        gg[k + 5] = gg[k + 3] + d2;
        gg[k + 6] = gg[k + 4] + d2;
        gg[k + 7] = gg[k + 5] + d2;
        ge = gg[k + 6] + d2;
        go = gg[k + 7] + d2;
        k += 8;
    }
    while k < n {
        gg[k] = ge;
        ge += d;
        k += 1;
    }
}

/// The plugin's uniform noise generator (IPP's RandUniform), bit-exact.
fn rand_uniform(out: &mut [f32], lo: f32, hi: f32, seed: &mut u32) {
    const INC: u32 = 0x3c6e_f373;
    const MUL: u32 = 69069;
    let n = out.len();
    let scale = (hi - lo) as f64 * 2.3283064365387e-10;
    let offset = (lo + hi) as f64 * 0.5;
    let mut r10 = *seed;
    let mut lcg = 0x436c_bae9u32;
    let mut r14 = r10.wrapping_mul(MUL).wrapping_add(INC);
    let mut r12 = r14.wrapping_mul(MUL).wrapping_add(INC);
    let mut borrow: i32 = -1;
    let mut i = 0;
    for _ in 0..n / 2 {
        let t = r14.wrapping_sub(r12).wrapping_add(borrow as u32) as i32;
        borrow = if t < 0 { -1 } else { 0 };
        let x1 = (t as u32).wrapping_sub(if borrow != 0 { 18 } else { 0 });
        lcg = lcg.wrapping_mul(MUL);
        let o1 = x1.wrapping_add(lcg).wrapping_add(INC) as i32;
        let t2 = r10.wrapping_sub(r14).wrapping_add(borrow as u32) as i32;
        borrow = if t2 < 0 { -1 } else { 0 };
        let x2 = (t2 as u32).wrapping_sub(if borrow != 0 { 18 } else { 0 });
        lcg = lcg.wrapping_add(INC).wrapping_mul(MUL);
        let o2 = x2.wrapping_add(lcg).wrapping_add(INC) as i32;
        lcg = lcg.wrapping_add(INC);
        out[i] = (o1 as f64 * scale + offset) as f32;
        out[i + 1] = (o2 as f64 * scale + offset) as f32;
        i += 2;
        r12 = r10;
        r14 = x1;
        r10 = x2;
    }
    let mut last = r10;
    if n & 1 != 0 {
        let t = r14.wrapping_sub(r12).wrapping_add(borrow as u32) as i32;
        last = (t as u32).wrapping_sub(if t < 0 { 18 } else { 0 });
        lcg = lcg.wrapping_mul(MUL);
        out[i] = (last.wrapping_add(lcg).wrapping_add(INC) as i32 as f64 * scale + offset) as f32;
    }
    *seed = last;
}

/// Draft re-blocking (frames of interleaved stereo).
#[derive(Clone, Copy)]
struct Fifo {
    buf: [f32; 2 * FIFO],
    pos: usize,
}

impl Default for Fifo {
    fn default() -> Self {
        Self { buf: [0.0; 2 * FIFO], pos: 0 }
    }
}

impl Fifo {
    /// Releases whole multiples of 16 frames into `out`; returns how many.
    fn push(&mut self, input: &[f32], out: &mut [f32], n: usize) -> usize {
        let k = (FIFO - self.pos).min(n);
        self.buf[2 * self.pos..2 * (self.pos + k)].copy_from_slice(&input[..2 * k]);
        self.pos += k;
        if self.pos < FIFO {
            return 0;
        }
        out[..2 * FIFO].copy_from_slice(&self.buf);
        let r = (n - k) % FIFO;
        let m = n - k - r;
        out[2 * FIFO..2 * (FIFO + m)].copy_from_slice(&input[2 * k..2 * (k + m)]);
        self.buf[..2 * r].copy_from_slice(&input[2 * (k + m)..2 * (k + m + r)]);
        self.pos = r;
        FIFO + m
    }

    /// `nout` frames from what is queued, then from `input` (nin frames); the rest is queued.
    fn pull(&mut self, input: &[f32], nin: usize, out: &mut [f32], nout: usize) {
        let k = self.pos.min(nout);
        out[..2 * k].copy_from_slice(&self.buf[..2 * k]);
        self.buf.copy_within(2 * k.., 0);
        self.pos -= k;
        let c = (nout - k).min(nin);
        out[2 * k..2 * (k + c)].copy_from_slice(&input[..2 * c]);
        let rest = nin - c;
        self.buf[2 * self.pos..2 * (self.pos + rest)].copy_from_slice(&input[2 * c..2 * (c + rest)]);
        self.pos += rest;
    }
}

#[derive(Clone, Default)]
struct Voice {
    oct: f64,
    width: f64,
    f: f64,
    bwf: f64,
    pitch: f64,
    pan: f32,
    gain: f32,
    inv: f32,
    threshold: f32,
    gain_l: f32,
    gain_r: f32,
    oversample: u32,
    filters: [Biquad; MAX_ORDER],
    peak: SlidingMax,
    rms: MovingRms,
    smoother: [Smoother; STAGES],
    stages: usize,
    last: f32,
}

#[derive(Clone, Default)]
struct Band {
    voices: [Voice; MAX_VOICES],
    mod_pass: f64,
    sat_mix: f64,
    hold_mul: f64,
    att_mul: f64,
    rel_mul: f64,
    saturate: bool,
    offset: f32,
    carrier_gain: f32,
    level: usize,
}

// ------------------------------------------------------------------------------ engine

#[derive(Default)]
struct Engine {
    st: Option<State>,
    fs: f64,
    w0: f64,
    max_block: usize,
    max_slope: f32,
    draft: bool,
    levels: usize,
    bands: Vec<Band>,
    unison: usize,
    order: usize,
    wet: f32,
    wet_now: f32,
    car_pass: f32,
    car_pass_now: f32,
    mod_pass: f32,
    mod_pass_now: f32,
    noise_amp: f32,
    width_factor: f32,
    flat: f64,
    att_order: f64,
    rel_order: f64,
    mod_hp: [Biquad; 2],
    car_lp: [Biquad; 2],
    noise_hp: [Biquad; 2],
    mod_hp_count: usize,
    car_lp_count: usize,
    noise_hp_count: usize,
    analysis: [[HalfBand; LEVELS]; 2],
    synthesis: [HalfBand; LEVELS],
    tail: i32,
    tail_count: i32,
    tail_max: f32,
    contour: bool,
    contour_peak: SlidingMax,
    contour_smoother: [Smoother; STAGES],
    contour_stages: usize,
    consonant_hp: Biquad,
    zc_window: usize,
    zc_pos: usize,
    zc_count: i32,
    zc_offset: f32,
    zc_prev: f32,
    zc_ring: Vec<i32>,
    seed: u32,
    sat_table: Vec<i16>,
    sat_size: usize,
    fifo_in: [Fifo; 2],
    fifo_out: Fifo,
    snap: bool,
    level: [[Vec<f64>; LEVELS]; 2],
    acc: [Vec<f64>; LEVELS],
    touched: [bool; LEVELS],
    tmp64: Vec<f64>,
    voice_out: Vec<f64>,
    os_out: Vec<f64>,
    tmp32: Vec<f32>,
    env: Vec<f32>,
    env_sum: Vec<f32>,
    x32a: Vec<f32>,
    x32b: Vec<f32>,
    voc: Vec<f32>,
    out_buf: Vec<f32>,
    mod_pass_buf: Vec<f32>,
    car_pass_buf: Vec<f32>,
    noise: Vec<f32>,
    contour_buf: Vec<f32>,
    mono: Vec<f32>,
    car_buf: Vec<f32>,
    mod_buf: Vec<f32>,
    gains: Vec<f32>,
    maps: Vec<Map>,
}

impl Engine {
    fn st(&self) -> &State {
        self.st.as_ref().expect("prepared")
    }

    fn map(&self, m: usize, x: f64) -> f64 {
        self.maps[m].at(x)
    }

    /// The gains of the controls (`prepare` and `reconfigure`).
    fn set_gains(&mut self) {
        let s = self.st.as_ref().unwrap();
        let p = &s.params;
        self.wet = curve7(p[WET] as f32 * 0.001);
        self.car_pass = curve11(p[CAR_VOL], 7.812_499_8e-05) as f32;
        self.mod_pass = curve11(p[MOD_VOL], 7.812_499_8e-05) as f32;
        if s.to_mod && s.from_car {
            self.mod_pass = if p[FREEZE] == 1 { 0.0 } else { self.mod_pass * 4.0 };
        }
        self.noise_amp = curve7(p[CAR_NOISE] as f32 * 7.812_499_8e-05) * 0.5;
        if s.to_noise && s.from_car {
            self.noise_amp *= 4.0;
        }
    }

    /// The band layout from the maps and controls. `keep`: the signal state (filters,
    /// followers, smoothers) carries on, as FL's set-up in place keeps it.
    fn setup_bands(&mut self, keep: bool) {
        let s = self.st.take().expect("prepared");
        self.setup_bands_with(&s, keep);
        self.st = Some(s);
    }

    fn setup_bands_with(&mut self, s: &State, keep: bool) {
        let scale = freq_scale();
        let n = s.bands;
        let fat = s.unison;
        self.unison = fat;
        self.order = s.order;
        let order = self.order;
        if self.bands.len() != n {
            self.bands = vec![Band::default(); n];
        }
        let p = &s.params;
        self.width_factor = ((((p[BAND_WIDTH] as f32 * 0.001) as f64) * 5f64.ln()).exp() - 1.0) as f32 * 0.5;
        self.flat = (p[FLATNESS] as f32 * 0.01) as f64;
        self.att_order = pow_float(2.0, p[ATTACK_CURVE] as f32 * 0.001) as f64;
        self.rel_order = pow_float(2.0, p[RELEASE_CURVE] as f32 * 0.001) as f64;
        let c2 = (0.057762265046662105f64 * -33.0).exp() * 440.0;
        let inv_order_span = if order > 1 { 1.0 / (order - 1) as f64 } else { 0.0 };
        const DETUNE: [f32; 30] = [0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 1.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.333_333_34, -0.333_333_34, 1.0, 0.0, -1.0, 0.5, 0.0, -0.5, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let axis = s.map_axis.map(|a| (a != 0) as usize);

        for v in -(fat as i32)..2 {
            let vi = (v + 4) as usize;
            let mut g0 = (s.hold_mode == 1) as i32 as f64 * 0.5 + 1.0;
            if order > 1 {
                g0 /= order as f64 - self.flat * (order - 1) as f64;
            }
            let q = (4.0 / (n as f64).sqrt()).sqrt();
            g0 = g0 * q * pow_float(2.0, (order - 1) as f32) as f64 * 3.0;
            for b in 0..n {
                let mut f = scale.to_hz(self.map(8, b as f64 / (n - 1) as f64));
                if f <= 20.0 {
                    f = 20.0;
                }
                let mut pos = [scale.to_y(f); 2];
                let mut u = std::mem::take(&mut self.bands[b].voices[vi]);
                u.f = f;
                if v < 1 {
                    let pitch_map = self.map(10, pos[0]) * -2.0;
                    let mut t = pitch_map;
                    if fat > 0 {
                        t += (DETUNE[fat * 5 + (-v) as usize] * p[UNISON_PITCH] as f32 * 0.001) as f64;
                    }
                    u.pitch = ((p[MOD_PITCH] as f64 * -0.0008333333333333334 + t) * LN2).exp();
                    pos[1] = scale.to_y(u.f * u.pitch);
                    let gain_map = curve3(self.map(0, pos[axis[0]]));
                    let pan_map = self.map(1, pos[axis[1]]) * 2.0;
                    let offset_map = {
                        let m = self.map(2, pos[axis[2]]) * 2.0;
                        let e = ((m.abs() as f32 as f64) * 1025f64.ln()).exp();
                        let sign = if m == 0.0 { 0.0 } else { m.signum() };
                        ((((e - 1.0) as f32) / 1024.0) * sign as f32) as f64
                    };
                    let m11 = self.map(11, pos[axis[11]]);
                    let hold_mul = pow_float(2.0, (self.map(5, pos[axis[5]]) * 6.0) as f32) as f64 * 0.125;
                    let att_mul = pow_float(2.0, (self.map(6, pos[axis[6]]) * 6.0) as f32) as f64 * 0.125;
                    let rel_mul = pow_float(2.0, (self.map(7, pos[axis[7]]) * 6.0) as f32) as f64 * 0.125;
                    let mod_pass = (curve3(self.map(4, pos[axis[4]])) as f32 * 0.5) as f64;
                    let thr = {
                        let m = self.map(3, pos[1]);
                        let e = (m as f32 as f64 * 1025f64.ln()).exp();
                        ((e - 1.0) as f32 as f64 * 0.0009765625) as f32
                    };
                    let bnd = &mut self.bands[b];
                    if m11 == 0.0 {
                        bnd.saturate = false;
                    } else {
                        bnd.saturate = true;
                        bnd.sat_mix = m11;
                    }
                    bnd.hold_mul = hold_mul;
                    bnd.att_mul = att_mul;
                    bnd.rel_mul = rel_mul;
                    bnd.mod_pass = mod_pass;
                    u.threshold = thr;
                    u.bwf = pow_float(2.0, p[MOD_BAND_WIDTH] as f32 * 0.001) as f64 * 0.25;
                    u.gain = (g0 * gain_map) as f32;
                    u.pan = pan_map as f32;
                    bnd.offset = offset_map as f32;
                    if axis[9] != 0 {
                        pos[0] = pos[1];
                    }
                } else {
                    u.gain = g0 as f32;
                    u.pitch = 1.0;
                    u.bwf = 1.0;
                }
                let w9 = pow_float(2.0, (self.map(9, pos[0]) * 4.0) as f32);
                u.bwf = u.bwf * self.width_factor as f64 * 0.25 * w9 as f64;
                u.oct = (u.f / c2).ln() * 1.4426950408889634;
                self.bands[b].voices[vi] = u;
            }

            for b in 0..n {
                let oct = self.bands[b].voices[vi].oct;
                let mut d = 0.0;
                if b > 0 {
                    d = 0.0 + (self.bands[b - 1].voices[vi].oct - oct).abs();
                }
                if b < n - 1 {
                    d += (self.bands[b + 1].voices[vi].oct - oct).abs();
                    if b > 0 {
                        d *= 0.5f32 as f64;
                    }
                }
                let flat = self.flat;
                let sub = s.subtractive_gate;
                let bnd = &mut self.bands[b];
                let u = &mut bnd.voices[vi];
                d *= u.bwf;
                let mut w = 0.016666666666666666;
                if 0.016666666666666666 <= d {
                    w = if 8.0 < d { 8.0 } else { d };
                }
                u.width = w;
                let g = (1.0 / u.width).sqrt();
                u.gain = (u.gain as f64 * g) as f32;
                let gg = u.gain.max(1.525_878_9e-05);
                u.inv = 1.0 / gg;
                u.threshold *= u.inv;
                if sub {
                    u.threshold = -u.threshold;
                }
                if v < 1 {
                    bnd.mod_pass = bnd.mod_pass * g0 * g * 0.25;
                }
                let u = &mut bnd.voices[vi];
                for i in 0..order {
                    let ww = u.width * order as f64;
                    let mut bw = if ww < 2.0 { ww } else { 2.0 } as f32;
                    let mut off = 0.0;
                    if order > 1 {
                        bw = (bw as f64 / (flat * 0.5f32 as f64 + 1.0)) as f32;
                        off = (((i % order) as f64) * inv_order_span - 0.5) * flat * bw as f64;
                        if order == 3 {
                            if i != 1 {
                                bw *= 0.5;
                            }
                        } else if order == 4 && (i == 0 || i == 3) {
                            bw = (bw as f64 * 0.36363636363636365) as f32;
                        }
                    }
                    let qq = &mut u.filters[i];
                    qq.bw = bw;
                    qq.f = (c2 * u.pitch * ((u.oct + off) * LN2).exp()) as f32;
                    if !keep {
                        qq.s = [0.0; 8];
                    }
                }
            }
        }

        let ms = |raw: i32| ((((raw as f32 * 9.999_999_75e-05) as f64) * 501f64.ln()).exp() - 1.0) as f32 as f64 * 2.0 * 0.001;
        let fs = self.fs;
        let att = ms(p[ATTACK]);
        let rel = ms(p[RELEASE]) * fs * 2.0;
        let hold_t = ms(p[HOLD]) * fs * 0.25;
        self.tail_max = 0.0;
        for b in 0..n {
            let draft = self.draft;
            let bnd = &mut self.bands[b];
            bnd.carrier_gain = bnd.voices[5].gain;
            bnd.offset *= bnd.carrier_gain;
            // oversampling per voice (any edge above 11 050 Hz) and, in Draft, the octave level
            let mut rr = 0.0f64;
            for v in -(fat as i32)..2 {
                let u = &mut bnd.voices[(v + 4) as usize];
                let mut mx = 0.0f64;
                for i in 0..order {
                    let f = &u.filters[i];
                    let e = f.f as f64 * (((f.bw * 2.0) as f64) * LN2).exp();
                    if mx <= e {
                        mx = e;
                    }
                }
                u.oversample = (11050.0 < mx) as u32 + 1;
                let mut r = 11050.0;
                if u.oversample < 2 {
                    r = if rr <= mx { mx } else { rr };
                }
                rr = r;
            }
            bnd.level = 0;
            if draft {
                while bnd.level < 4 && rr * (1u32 << (bnd.level + 1)) as f64 > 0.0 && rr * ((1u32 << (bnd.level + 1)) as f64) < 11050.0 {
                    bnd.level += 1;
                }
            }
            let dec = 1.0 / (1u32 << bnd.level) as f64;
            let (hold_mul, att_mul, rel_mul, saturate, carrier_gain) = (bnd.hold_mul, bnd.att_mul, bnd.rel_mul, bnd.saturate, bnd.carrier_gain);
            let car_f0 = bnd.voices[5].filters[0];
            for v in -(fat as i32)..1 {
                let u = &mut bnd.voices[(v + 4) as usize];
                if fat > 0 {
                    u.pan = (u.pan as f64 + (((b as i32 - v) % (fat as i32 + 1)) as f64 / fat as f64 - 0.5) * p[UNISON_PAN] as f64 * 0.0078125f32 as f64) as f32;
                }
                let gs = if saturate { 1.0 } else { u.gain as f64 };
                let pan = u.pan.clamp(-1.0, 1.0);
                let gain = ((gs * carrier_gain as f64) / (fat + 1) as f64) as f32;
                if !pan.is_sign_negative() {
                    u.gain_r = gain;
                    u.gain_l = (1.0 - pan) * gain;
                } else {
                    u.gain_l = gain;
                    u.gain_r = (pan + 1.0) * gain;
                }
                let mut min_t = 0.0;
                if s.min_times {
                    let qq = &u.filters[0];
                    let e = qq.f as f64 * (((-3.0 - qq.bw) as f64) * LN2).exp();
                    let c = if 40.0 <= e { if 16000.0 < e { 16000.0 } else { e } } else { 40.0 };
                    min_t = fs / c;
                    if s.hold_mode == 1 {
                        min_t *= 2.0;
                    }
                }
                let mut hold_s = hold_t * hold_mul;
                if hold_s <= min_t {
                    hold_s = min_t;
                }
                hold_s *= dec;
                let win = hold_s.round_ties_even().max(0.0) as usize;
                if s.hold_mode == 0 {
                    if !keep || u.peak.window != win.clamp(1, u.peak.ring.len().max(1)) {
                        u.peak.setup(win);
                    }
                } else if !keep || u.rms.window != win.clamp(1, u.rms.ring.len().max(1)) {
                    u.rms.setup(win);
                }
                let mut min_t2 = 0.0;
                if s.min_times {
                    let e = car_f0.f as f64 * ((-car_f0.bw as f64) * LN2).exp();
                    let c = if 40.0 <= e { if 800.0 < e { 800.0 } else { e } } else { 40.0 };
                    min_t2 = fs / c;
                }
                let mut a = att * fs * att_mul;
                if a <= min_t2 {
                    a = min_t2;
                }
                let mut rl = rel * rel_mul;
                if rl <= min_t2 {
                    rl = min_t2;
                }
                rl *= dec;
                u.stages = setup_smoother(&mut u.smoother, a * dec, self.att_order, rl, self.rel_order, keep);
                if !keep {
                    u.last = 0.0;
                }
                let t = (hold_s + rl) as f32;
                if self.tail_max <= t {
                    self.tail_max = t;
                }
            }
            for v in -(fat as i32)..2 {
                let u = &mut bnd.voices[(v + 4) as usize];
                for i in 0..order {
                    let qq = &mut u.filters[i];
                    let mut f2 = ((qq.f * (1u32 << bnd.level) as f32) / u.oversample as f32) as f64;
                    let cap = fs * 0.4;
                    if cap <= f2 {
                        f2 = cap;
                    }
                    qq.f = f2 as f32;
                    qq.band_pass(self.w0);
                }
            }
        }
    }

    fn setup_pass_filters(&mut self) {
        const Q: [f64; 2] = [0.356510361215121, 0.943792598854838];
        let p = self.st().params;
        let w0 = self.w0;
        let design = |f: &mut [Biquad; 2], count: &mut usize, on: bool, high: bool, v: i32| {
            *count = if on { 2 } else { 0 };
            if on {
                for i in 0..2 {
                    f[i].f = pass_hz(v);
                    f[i].low_high_pass(high, w0, Q[i]);
                }
            }
        };
        design(&mut self.mod_hp, &mut self.mod_hp_count, p[MOD_HP] != 0, true, p[MOD_HP]);
        design(&mut self.car_lp, &mut self.car_lp_count, p[CAR_LP] != 0x10000, false, p[CAR_LP]);
        design(&mut self.noise_hp, &mut self.noise_hp_count, p[NOISE_HP] != 0, true, p[NOISE_HP]);
    }

    /// The 16 384-step shaping table from the saturation-curve map (log-spaced x).
    fn setup_saturation(&mut self) {
        let n = self.sat_size;
        let mut t = vec![0i16; n + 4];
        let step = 4.0 / n as f64;
        let mut x = 0.0;
        let map = &self.maps[12];
        let mut cursor = map.begin();
        for i in 0..=n {
            let m = curve3(cursor.value);
            t[i + 1] = (m * 8191.75).round_ties_even().clamp(-32768.0, 32767.0) as i16;
            let l = ((((i + 1) as f64 * step) as f32 * 2.0 + 1.0) as f64).ln();
            let next = (l * 0.910_239_22f32 as f64) as f32 as f64 * 0.5;
            map.advance(&mut cursor, next - x);
            x = next;
        }
        t[0] = t[1];
        t[n + 2] = t[n + 1];
        self.sat_table = t;
    }

    fn saturate(&self, e: &mut [f32], dry: f32, wet_gain: f32, sc: f32) {
        let t = &self.sat_table[1..];
        let size = self.sat_size;
        let scale = sc as f64 * size as f64;
        let wet = wet_gain as f64 * 3.051_757_812_5e-05f32 as f64;
        let dry = dry as f64;
        for v in e.iter_mut() {
            let x = *v as f64;
            let f = x * scale;
            let mut y = 0.0;
            if f.abs() < 2_147_483_648.0 {
                let i = f as i64;
                let fr = f - i as f64;
                let j = (i.unsigned_abs() as usize).min(size);
                let (a, b) = (t[j] as f64, t[j + 1] as f64);
                y = if i >= 0 { a + (b - a) * fr } else { -(a - (b - a) * fr) };
            }
            *v = (x * dry + y * wet) as f32;
        }
    }

    fn clear(&mut self) {
        let fat = self.unison;
        for b in &mut self.bands {
            for v in 4 - fat..MAX_VOICES {
                let u = &mut b.voices[v];
                for f in &mut u.filters {
                    f.s = [0.0; 8];
                }
                u.peak.clear();
                if !u.rms.ring.is_empty() {
                    u.rms.clear();
                }
                for s in &mut u.smoother {
                    s.y = 0.0;
                }
                u.last = 0.0;
            }
        }
        for f in self.mod_hp.iter_mut().chain(&mut self.car_lp).chain(&mut self.noise_hp) {
            f.s = [0.0; 8];
        }
        self.analysis = Default::default();
        self.synthesis = Default::default();
        self.contour_peak.clear();
        for s in &mut self.contour_smoother {
            s.y = 0.0;
        }
        self.consonant_hp.s = [0.0; 8];
        self.zc_ring.fill(0);
        self.zc_pos = 0;
        self.zc_count = 0;
        self.zc_prev = 0.0;
        self.fifo_in = Default::default();
        self.fifo_out = Fifo::default();
        self.fifo_out.pos = FIFO; // 16 zero frames queued: the Draft latency
        self.seed = 0;
        self.tail_count = 0;
    }

    fn set_tail(&mut self) {
        self.tail = if self.st().params[CAR_NOISE] == 0 { (self.fs * 0.5 + self.tail_max as f64 + 16.0).round_ties_even() as i32 } else { NO_TAIL };
    }

    /// Builds bands, filters, followers and buffers (allocates). The gains fade in.
    fn prepare(&mut self, state: State, fs: f64, max_block: usize) {
        self.draft = state.draft();
        self.st = Some(state);
        self.fs = fs;
        self.max_block = max_block.max(16);
        self.w0 = 2.0 * PI / fs;
        self.max_slope = (44.1 / fs) as f32;
        self.levels = if self.draft { 5 } else { 1 };
        self.sat_size = 0x3fff;
        self.bands.clear();
        self.set_gains();
        let s = self.st().clone();
        self.contour = (s.to_mod || s.to_noise) && (s.from_car || s.from_consonants);
        self.maps = (0..13).map(|m| map_reader(s.maps.get(m).unwrap_or(&MapData::default()), MAP_CENTRE[m])).collect();
        // the followers' rings, sized so a hold change while running needs no allocation
        let n = s.bands;
        self.bands = vec![Band::default(); n];
        let reserve = (fs * 0.26) as usize;
        self.setup_bands(false);
        for b in &mut self.bands {
            for u in &mut b.voices[..5] {
                if s.hold_mode == 0 {
                    let w = u.peak.want;
                    u.peak.reserve(w.max(reserve));
                    u.peak.setup(w);
                } else {
                    let w = u.rms.want;
                    u.rms.reserve(w.max(reserve));
                    u.rms.setup(w);
                }
            }
        }
        // (the first set-up ran before the rings existed: run it again on them)
        self.setup_bands(false);
        self.setup_pass_filters();
        self.setup_saturation();
        if self.contour {
            self.contour_peak.reserve((fs * 0.012).round_ties_even() as usize + 1);
            self.contour_peak.setup((fs * 0.012).round_ties_even() as usize);
            self.contour_stages = setup_smoother(&mut self.contour_smoother, fs * 0.016, 3.0, fs * 0.044, 3.0, false);
            self.consonant_hp = Biquad { f: 90.0, ..Default::default() };
            let sn = (90.0f64 * self.w0).sin();
            self.consonant_hp.low_high_pass(true, self.w0, sn / sn);
            self.zc_offset = ((0.115_129_255f32 * -42.0) as f64).exp() as f32;
            self.zc_window = ((8.0 * 0.001 * fs).round_ties_even() as usize).max(1);
            self.zc_ring = vec![0; self.zc_window];
        }
        let nn = self.max_block + 64;
        self.level = std::array::from_fn(|_| std::array::from_fn(|_| vec![0.0; 4 * nn]));
        self.acc = std::array::from_fn(|_| vec![0.0; 4 * nn]);
        self.tmp64 = vec![0.0; 4 * nn];
        self.voice_out = vec![0.0; MAX_VOICES * 4 * nn];
        self.os_out = vec![0.0; MAX_VOICES * 4 * nn];
        for v in [&mut self.tmp32, &mut self.x32a, &mut self.x32b] {
            *v = vec![0.0; 4 * nn];
        }
        for v in [&mut self.env, &mut self.env_sum, &mut self.voc, &mut self.out_buf, &mut self.mod_pass_buf, &mut self.car_pass_buf, &mut self.noise, &mut self.contour_buf, &mut self.mono, &mut self.car_buf, &mut self.mod_buf, &mut self.gains] {
            *v = vec![0.0; 2 * nn];
        }
        self.set_tail();
        self.clear();
        self.snap = false;
        self.wet_now = 0.0;
        self.car_pass_now = 0.0;
        self.mod_pass_now = 0.0;
    }

    /// New controls on the running signal (FL's band set-up in place). No allocation.
    fn reconfigure(&mut self, params: [i32; 20]) {
        if let Some(s) = self.st.as_mut() {
            s.params = params;
        }
        self.set_gains();
        self.setup_bands(true);
        self.setup_pass_filters();
        self.set_tail();
    }

    fn accumulate(acc: &mut [f64], touched: &mut bool, a: &[f64], b: Option<&[f64]>, scale: f64, n2: usize) {
        let first = !*touched;
        match b {
            Some(b) => {
                for k in 0..n2 {
                    acc[k] = if first { a[k] * b[k] } else { acc[k] + a[k] * b[k] };
                }
            }
            None => {
                for k in 0..n2 {
                    acc[k] = if first { a[k] * scale } else { acc[k] + a[k] * scale };
                }
            }
        }
        *touched = true;
    }

    /// `own`, `md` (modulator), `car` (carrier) interleaved → `dst`, n frames.
    fn process(&mut self, own: &[f32], md: &[f32], car: &[f32], dst: &mut [f32], n: usize) {
        let silent = |x: &[f32]| x.iter().all(|v| v.abs() <= 9.999_999_97e-07);
        if self.tail != NO_TAIL {
            if !silent(&car[..2 * n]) || !silent(&md[..2 * n]) {
                self.tail_count = self.tail;
            } else {
                self.tail_count -= n as i32;
            }
            if self.tail_count <= -(n as i32) {
                dst[..2 * n].copy_from_slice(&own[..2 * n]);
                self.snap = true;
                return;
            }
        }
        let s = self.st.take().unwrap();
        let fat = self.unison;
        let mut m = n;
        let (mut car_buf, mut mod_buf) = (std::mem::take(&mut self.car_buf), std::mem::take(&mut self.mod_buf));
        let (c_sig, m_sig): (&[f32], &[f32]) = if self.draft {
            m = self.fifo_in[0].push(car, &mut car_buf, n);
            self.fifo_in[1].push(md, &mut mod_buf, n);
            (&car_buf, &mod_buf)
        } else {
            (car, md)
        };
        let mut out = std::mem::take(&mut self.out_buf);

        if m > 0 {
            // contour
            let mut have_cont = false;
            if self.contour {
                let cb = &mut self.contour_buf;
                let mono = &mut self.mono;
                let mut from_cb = false;
                if s.from_consonants {
                    from_cb = true;
                    if s.params[FREEZE] == 0 {
                        for k in 0..m {
                            mono[k] = m_sig[2 * k] + m_sig[2 * k + 1];
                        }
                        self.consonant_hp.run32_mono(&mut mono[..m]);
                        for k in 0..m {
                            mono[k] += self.zc_offset;
                        }
                        for k in 0..m {
                            let y = mono[k];
                            self.zc_pos += 1;
                            if self.zc_window <= self.zc_pos {
                                self.zc_pos = 0;
                            }
                            let c = (y * self.zc_prev < 0.0) as i32;
                            self.zc_prev = y;
                            self.zc_count = (self.zc_count - self.zc_ring[self.zc_pos]) + c;
                            self.zc_ring[self.zc_pos] = c;
                            mono[k] = self.zc_count as f32;
                        }
                        for k in 0..m {
                            let mut v = mono[k] * 0.00625;
                            v *= v;
                            if v > 1.0 {
                                v = 1.0;
                            }
                            cb[2 * k] = v;
                            cb[2 * k + 1] = v;
                        }
                    } else {
                        cb[..2 * m].fill(0.0);
                    }
                }
                if s.from_car {
                    if !from_cb {
                        cb[..2 * m].copy_from_slice(&c_sig[..2 * m]);
                    } else {
                        for k in 0..2 * m {
                            cb[k] *= c_sig[k];
                        }
                    }
                }
                for k in 0..m {
                    let (a, b) = (cb[2 * k].abs(), cb[2 * k + 1].abs());
                    mono[k] = if a <= b { b } else { a };
                }
                self.contour_peak.process(&mut mono[..m]);
                run_smoothers(&mut self.contour_smoother, self.contour_stages, &mut mono[..m]);
                for k in 0..m {
                    cb[2 * k] = mono[k];
                    cb[2 * k + 1] = mono[k];
                }
                have_cont = true;
            }

            // carrier noise (band filters only)
            let use_noise = self.noise_amp != 0.0;
            if use_noise {
                let nz = &mut self.noise;
                rand_uniform(&mut nz[..2 * m], -self.noise_amp, self.noise_amp, &mut self.seed);
                for i in 0..self.noise_hp_count {
                    self.noise_hp[i].run32(nz, m);
                }
                if s.to_noise && have_cont {
                    for k in 0..2 * m {
                        nz[k] *= self.contour_buf[k];
                    }
                }
                for k in 0..2 * m {
                    nz[k] += c_sig[k];
                }
            }

            // analysis levels
            for i in 0..2 {
                let sig: &[f32] = if i == 0 { if use_noise { &self.noise } else { c_sig } } else { m_sig };
                let lv = &mut self.level[i];
                self.analysis[i][0].up(sig, &mut self.x32a, m);
                for k in 0..4 * m {
                    lv[0][k] = self.x32a[k] as f64;
                }
                for k in 0..2 * m {
                    lv[1][k] = sig[k] as f64;
                }
                let mut len = m;
                let mut from_sig = true;
                for j in 2..=self.levels {
                    len >>= 1;
                    if from_sig {
                        self.analysis[i][j].down(sig, &mut self.x32b, len);
                    } else {
                        self.analysis[i][j].down(&self.x32a, &mut self.x32b, len);
                    }
                    for k in 0..2 * len {
                        lv[j][k] = self.x32b[k] as f64;
                    }
                    self.x32a[..2 * len].copy_from_slice(&self.x32b[..2 * len]);
                    from_sig = false;
                }
            }

            // bands
            self.touched = [false; LEVELS];
            let os_size = self.os_out.len() / MAX_VOICES;
            let vsize = self.voice_out.len() / MAX_VOICES;
            for b in 0..self.bands.len() {
                let lvn = self.bands[b].level;
                let nb = m >> lvn;
                // the band filters of the modulator voices and the carrier
                {
                    let bnd = &mut self.bands[b];
                    let mut nt = 0;
                    for slot in 4 - fat..MAX_VOICES {
                        let sig = if slot == MAX_VOICES - 1 { 0 } else { 1 };
                        let u = &mut bnd.voices[slot];
                        let order = self.order;
                        if u.oversample < 2 {
                            let out = &mut self.voice_out[slot * vsize..(slot + 1) * vsize];
                            cascade(&mut u.filters[..order], &self.level[sig][lvn + 1], out, nb);
                        } else {
                            let os = &mut self.os_out[nt * os_size..(nt + 1) * os_size];
                            cascade(&mut u.filters[..order], &self.level[sig][0], os, 2 * nb);
                            let out = &mut self.voice_out[slot * vsize..(slot + 1) * vsize];
                            for k in 0..nb {
                                out[2 * k] = (os[4 * k] + os[4 * k + 2]) * 0.5;
                                out[2 * k + 1] = (os[4 * k + 1] + os[4 * k + 3]) * 0.5;
                            }
                            nt += 1;
                        }
                    }
                }
                let (mod_pass, saturate, sat_mix, offset) = {
                    let bnd = &self.bands[b];
                    (bnd.mod_pass, bnd.saturate, bnd.sat_mix, bnd.offset)
                };
                for v in -(fat as i32)..1 {
                    let vi = (v + 4) as usize;
                    let fo = &self.voice_out[vi * vsize..vi * vsize + 2 * nb];
                    if mod_pass != 0.0 {
                        Self::accumulate(&mut self.acc[lvn + 1], &mut self.touched[lvn + 1], fo, None, mod_pass, 2 * nb);
                    }
                    for k in 0..2 * nb {
                        self.tmp32[k] = fo[k] as f32;
                    }
                    let e = &mut self.env;
                    let t32 = &self.tmp32;
                    let u = &mut self.bands[b].voices[vi];
                    if s.hold_mode == 0 {
                        for k in 0..nb {
                            let (a, c) = (t32[2 * k].abs(), t32[2 * k + 1].abs());
                            e[k] = if a <= c { c } else { a };
                        }
                        u.peak.process(&mut e[..nb]);
                    } else {
                        for k in 0..nb {
                            let a = t32[2 * k];
                            let c = t32[2 * k + 1];
                            e[k] = a * a + c * c;
                        }
                        u.rms.run(&mut e[..nb]);
                    }
                    if u.threshold != 0.0 {
                        if !s.subtractive_gate {
                            for x in &mut e[..nb] {
                                if *x < u.threshold {
                                    *x = 0.0;
                                }
                            }
                        } else {
                            for x in &mut e[..nb] {
                                *x += u.threshold;
                                if *x < 0.0 {
                                    *x = 0.0;
                                }
                            }
                        }
                    }
                    let (gain_l, gain_r) = (u.gain_l, u.gain_r);
                    if s.params[FREEZE] == 0 {
                        if saturate {
                            let g4 = u.gain as f64 * 0.25;
                            let mut env = std::mem::take(&mut self.env);
                            self.saturate(&mut env[..nb], (g4 * 4.0 * (1.0 - sat_mix)) as f32, (4.0 * sat_mix) as f32, g4 as f32);
                            self.env = env;
                        }
                        let u = &mut self.bands[b].voices[vi];
                        let stages = u.stages;
                        run_smoothers(&mut u.smoother, stages, &mut self.env[..nb]);
                        if nb > 0 {
                            u.last = self.env[nb - 1];
                        }
                    } else {
                        let last = self.bands[b].voices[vi].last;
                        self.env[..nb].fill(last);
                    }
                    let (e, es) = (&self.env, &mut self.env_sum);
                    if v == -(fat as i32) {
                        for k in 0..nb {
                            es[2 * k] = e[k] * gain_l;
                            es[2 * k + 1] = e[k] * gain_r;
                        }
                    } else {
                        for k in 0..nb {
                            es[2 * k] = e[k] * gain_l + es[2 * k];
                            es[2 * k + 1] = e[k] * gain_r + es[2 * k + 1];
                        }
                    }
                }
                let es = &mut self.env_sum;
                if offset != 0.0 {
                    for x in &mut es[..2 * nb] {
                        *x += offset;
                    }
                    if offset < 0.0 {
                        for x in &mut es[..2 * nb] {
                            if *x < 0.0 {
                                *x = 0.0;
                            }
                        }
                    }
                }
                for k in 0..2 * nb {
                    self.tmp64[k] = es[k] as f64;
                }
                let car_out = &self.voice_out[5 * vsize..5 * vsize + 2 * nb];
                Self::accumulate(&mut self.acc[lvn + 1], &mut self.touched[lvn + 1], &self.tmp64, Some(car_out), 0.0, 2 * nb);
            }

            // pass-through (written to the output base)
            {
                let mut c: &[f32] = c_sig;
                if (self.car_pass != 0.0 || self.car_pass_now != 0.0) && self.car_lp_count > 0 {
                    self.car_pass_buf[..2 * m].copy_from_slice(&c_sig[..2 * m]);
                    for i in 0..self.car_lp_count {
                        self.car_lp[i].run32(&mut self.car_pass_buf, m);
                    }
                    c = &self.car_pass_buf;
                }
                if self.snap {
                    self.car_pass_now = self.car_pass;
                }
                let (start, d) = ramp(&mut self.car_pass_now, self.car_pass, self.max_slope, m);
                if d == 0.0 {
                    if start == 0.0 {
                        out[..2 * m].fill(0.0);
                    } else if start == 1.0 {
                        out[..2 * m].copy_from_slice(&c[..2 * m]);
                    } else {
                        for k in 0..2 * m {
                            out[k] = c[k] * start;
                        }
                    }
                } else {
                    ramp_gains(start, d, &mut self.gains[..m]);
                    for k in 0..m {
                        out[2 * k] = c[2 * k] * self.gains[k];
                        out[2 * k + 1] = c[2 * k + 1] * self.gains[k];
                    }
                }
            }
            let add_ramped = |out: &mut [f32], gains: &mut [f32], src: &[f32], start: f32, d: f32| {
                if d == 0.0 {
                    if start != 0.0 {
                        if start == 1.0 {
                            for k in 0..2 * m {
                                out[k] += src[k];
                            }
                        } else {
                            for k in 0..2 * m {
                                out[k] = src[k] * start + out[k];
                            }
                        }
                    }
                } else {
                    ramp_gains(start, d, &mut gains[..m]);
                    for k in 0..m {
                        out[2 * k] = src[2 * k] * gains[k] + out[2 * k];
                        out[2 * k + 1] = src[2 * k + 1] * gains[k] + out[2 * k + 1];
                    }
                }
            };
            {
                if self.snap {
                    self.mod_pass_now = self.mod_pass;
                }
                if self.mod_pass != 0.0 || self.mod_pass_now != 0.0 {
                    let mut use_buf = false;
                    if self.mod_hp_count > 0 {
                        self.mod_pass_buf[..2 * m].copy_from_slice(&m_sig[..2 * m]);
                        for i in 0..self.mod_hp_count {
                            self.mod_hp[i].run32(&mut self.mod_pass_buf, m);
                        }
                        use_buf = true;
                    }
                    if s.to_mod && have_cont {
                        if !use_buf {
                            self.mod_pass_buf[..2 * m].copy_from_slice(&m_sig[..2 * m]);
                            use_buf = true;
                        }
                        for k in 0..2 * m {
                            self.mod_pass_buf[k] *= self.contour_buf[k];
                        }
                    }
                    let (start, d) = ramp(&mut self.mod_pass_now, self.mod_pass, self.max_slope, m);
                    let src: &[f32] = if use_buf { &self.mod_pass_buf } else { m_sig };
                    add_ramped(&mut out, &mut self.gains, src, start, d);
                }
            }

            // synthesis: the level sums from the coarsest one up
            {
                let mut len = m >> (self.levels - 1);
                let (mut a, mut b2) = (std::mem::take(&mut self.x32a), std::mem::take(&mut self.x32b));
                for j in (1..=self.levels).rev() {
                    let d = &self.acc[j];
                    let t = self.touched[j];
                    if j == self.levels {
                        for k in 0..2 * len {
                            a[k] = if t { d[k] as f32 } else { 0.0 };
                        }
                    } else {
                        for k in 0..2 * len {
                            let x = if t { d[k] as f32 } else { 0.0 };
                            a[k] += x;
                        }
                    }
                    if j > 1 {
                        self.synthesis[j].up(&a, &mut b2, len);
                        std::mem::swap(&mut a, &mut b2);
                        len <<= 1;
                    }
                }
                self.voc[..2 * m].copy_from_slice(&a[..2 * m]);
                self.x32a = a;
                self.x32b = b2;
            }
            if self.snap {
                self.wet_now = self.wet;
            }
            let (start, d) = ramp(&mut self.wet_now, self.wet, self.max_slope, m);
            add_ramped(&mut out, &mut self.gains, &self.voc, start, d);
            self.snap = false;
        }

        if self.draft {
            self.fifo_out.pull(&out, m, dst, n);
        } else {
            dst[..2 * n].copy_from_slice(&out[..2 * n]);
        }
        self.out_buf = out;
        self.car_buf = car_buf;
        self.mod_buf = mod_buf;
        self.st = Some(s);
    }
}

// ------------------------------------------------------------------------------ the device

struct Carrier {
    state: State,
    engine: Engine,
    rate: f64,
    raw: [i32; 20],
    own: Vec<f32>,
    md: Vec<f32>,
    car: Vec<f32>,
    out: Vec<f32>,
}

impl Carrier {
    fn new() -> Self {
        let state = parse_state(&default_state_bytes()).expect("default state");
        let raw = state.params;
        let v = || vec![0.0f32; 2 * CHUNK];
        Self { state, engine: Engine::default(), rate: 0.0, raw, own: v(), md: v(), car: v(), out: v() }
    }

    fn prepare(&mut self) {
        if self.rate > 0.0 {
            self.engine.prepare(self.state.clone(), self.rate, CHUNK);
            self.raw = self.state.params;
        }
    }
}

impl Dsp for Carrier {
    fn reset(&mut self, sr: f32) {
        self.rate = sr.max(1.0) as f64;
        self.prepare();
    }

    fn load_data(&mut self, data: &[u8]) {
        self.state = parse_state(strip_trailer(data)).unwrap_or_else(|| parse_state(&default_state_bytes()).expect("default state"));
        self.prepare();
    }

    fn latency(&self, _p: &[f32]) -> usize {
        if self.state.draft() {
            FIFO
        } else {
            0
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [l, r] = output;
        let n = l.len().min(r.len());
        l[..n].copy_from_slice(&input[0][..n]);
        r[..n].copy_from_slice(&input[1][..n]);
        if self.engine.st.is_none() {
            return;
        }
        // FL's controls: a change re-runs the band set-up on the running signal
        let mut raw = self.raw;
        for i in 0..P.len() {
            let k = fl_index(i);
            raw[k] = (cx.p.get(i).copied().unwrap_or(0.0).round() as i32).clamp(RANGES[k].0, RANGES[k].1);
        }
        if raw != self.raw {
            self.raw = raw;
            self.engine.reconfigure(raw);
        }
        let s = &self.state;
        let side = (s.mod_in != 0 || s.car_in != 0) && !s.lr_encoding;
        let lr = s.lr_encoding || (side && cx.key.is_none());
        let mut at = 0;
        while at < n {
            let m = CHUNK.min(n - at);
            for k in 0..m {
                self.own[2 * k] = l[at + k];
                self.own[2 * k + 1] = r[at + k];
            }
            if lr {
                // own input L → modulator, R → carrier (both channels)
                for k in 0..m {
                    self.md[2 * k] = l[at + k];
                    self.md[2 * k + 1] = l[at + k];
                    self.car[2 * k] = r[at + k];
                    self.car[2 * k + 1] = r[at + k];
                }
            } else {
                let key = cx.key;
                let fill = |to: &mut [f32], from_key: bool, own: &[f32]| {
                    if let (true, Some(kk)) = (from_key, key) {
                        for k in 0..m {
                            to[2 * k] = kk[0].get(at + k).copied().unwrap_or(0.0);
                            to[2 * k + 1] = kk[1].get(at + k).copied().unwrap_or(0.0);
                        }
                    } else {
                        to[..2 * m].copy_from_slice(&own[..2 * m]);
                    }
                };
                fill(&mut self.md, s.mod_in != 0, &self.own);
                fill(&mut self.car, s.car_in != 0, &self.own);
            }
            self.engine.process(&self.own, &self.md, &self.car, &mut self.out, m);
            for k in 0..m {
                l[at + k] = self.out[2 * k];
                r[at + k] = self.out[2 * k + 1];
            }
            at += m;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::plugins::builtin::tests::{rms, tone_level};
    use crate::plugins::MidiEvent;

    fn saw(hz: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| 0.3 * (((i as f32 * hz / 48000.0) % 1.0) * 2.0 - 1.0)).collect()
    }

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((s >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.5
            })
            .collect()
    }

    /// Runs the device block by block, with `key` as the sidechain when given.
    fn run(l: &[f32], r: &[f32], key: Option<&[f32]>) -> Vec<Vec<f32>> {
        let mut p = crate::plugins::builtin::create("karvus.carrier", 48000.0).unwrap();
        p.activate(48000.0, crate::plugins::BLOCK).unwrap();
        let n = l.len();
        let (mut ol, mut or) = (vec![0.0f32; n], vec![0.0f32; n]);
        let mut pos = 0;
        while pos < n {
            let m = crate::plugins::BLOCK.min(n - pos);
            p.set_sidechain(key.map(|k| [&k[pos..pos + m], &k[pos..pos + m]]));
            p.process_block([&l[pos..pos + m], &r[pos..pos + m]], [&mut ol[pos..pos + m], &mut or[pos..pos + m]], &[] as &[MidiEvent]);
            pos += m;
        }
        vec![ol, or]
    }

    /// A 220 Hz saw (the track) vocoded by sidechained noise bursts: the output carries the
    /// saw's pitch (its harmonics, not 330 Hz), follows the bursts (quiet in the gaps), is finite.
    #[test]
    fn carrier_vocodes_the_sidechain() {
        let n = 96000;
        let car = saw(220.0, n);
        let mut md = noise(n, 3);
        for (i, x) in md.iter_mut().enumerate() {
            if (i / 12000) % 2 == 1 {
                *x = 0.0;
            }
        }
        let out = run(&car, &car, Some(&md));
        assert!(out[0].iter().chain(&out[1]).all(|x| x.is_finite()));
        let on = rms(&out[0][2000..12000]);
        let off = rms(&out[0][16000..24000]);
        assert!(on > 0.005 && off < on * 0.05, "bursts {on}, gaps {off}");
        let burst: Vec<f32> = (0..4).flat_map(|b| out[0][b * 24000 + 1000..b * 24000 + 12000].to_vec()).collect();
        let h = tone_level(&burst, 220.0, 48000);
        let x = tone_level(&burst, 330.0, 48000);
        assert!(h > 4.0 * x, "220 Hz {h} vs 330 Hz {x}");
    }

    /// No sidechain: left = modulator, right = carrier; a silent left gives silence, and the
    /// default state maps from FL's layout.
    #[test]
    fn carrier_lr_fallback_and_state() {
        let n = 48000;
        let car = saw(220.0, n);
        let out = run(&noise(n, 9), &car, None);
        assert!(rms(&out[0][10000..]) > 0.005);
        let out = run(&vec![0.0; n], &car, None);
        assert!(rms(&out[0][10000..]) < 1e-5, "silent modulator");
        let d = super::default_state_bytes();
        let (id, p) = crate::plugins::builtin::fl::from_state("Vocodex", &d).unwrap();
        assert_eq!(id, "karvus.carrier");
        let want: Vec<f32> = super::P.iter().map(|d| d.default).collect();
        assert_eq!(p, want);
        let s = super::parse_state(&d).unwrap();
        assert_eq!((s.bands, s.order, s.mod_in, s.car_in), (24, 2, 1, 0));
        assert_eq!(crate::plugins::builtin::fl::data_from_state("Vocodex", &d), d);
    }
}
