// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sieve: eight chainable filter units (twelve filter types, a wave shaper, pan and volume) whose
//! cutoff, resonance, gains, pan and volume follow envelopes, LFOs, X / Y maps and an envelope
//! follower; compatible with FL Studio's Fruity Love Philter. Ported from LYNX SHARE
//! (src/core/LovePhilter.cpp and src/core/FlCurves.inc, AGPL-3.0-or-later, © the LYNX SHARE
//! authors), a clean-room rebuild written from the plugin's behaviour: oversampling, control
//! ticks, articulators, the filter kernels, the shaper, the follower and the pan law step by step,
//! in f64 where the plugin uses the x87 and with the platform's maths library where it uses
//! Delphi's (so very close to FL, not bit for bit).
//!
//! The device's data block is FL's own saved state (version word + zlib): the units' shaper
//! curves, the articulators' pattern envelopes, LFOs and maps, and the options live there. The
//! parameters are FL's global controls and each unit's controls, type, mode and on switch, in FL's
//! raw ranges; they override the state. Without a state, unit 1 is an open low pass and the
//! articulators rest at their neutral values. Not ported: FL's render-time HQ mode (the live
//! oversampling and control rate are used for offline renders too).

use super::i32_at;
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const MAX_BLOCK: usize = 512;
const MAX_FRAMES: usize = MAX_BLOCK << 4;
const UNITS: usize = 8;
const K_TINY: f32 = 5.960464477539063e-08;
const LN11F: f32 = 2.397_895_3;
const SQRT2F: f32 = std::f32::consts::SQRT_2;
const LN2_HALF: f64 = 0.34657359027997264;
const PI: f64 = std::f64::consts::PI;

fn ff(v: f64) -> f32 {
    v as f32
}
fn rnd(x: f64) -> i64 {
    x.round_ties_even() as i64
}
/// "x ≥ 1" as the plugin tests a phase: the high word compared unsigned (negatives pass too).
fn phase_wrap(x: f64) -> bool {
    (x.to_bits() >> 32) as u32 > 0x3fef_ffff
}
fn hi_below_half(x: f64) -> bool {
    ((x.to_bits() >> 32) as u32) < 0x3fe0_0000
}
fn flush_d(v: f64) -> f64 {
    if v.abs() <= K_TINY as f64 {
        0.0
    } else {
        v
    }
}
fn flush_f(v: f32) -> f32 {
    if (v.to_bits() << 1) < (K_TINY.to_bits() << 1) {
        0.0
    } else {
        v
    }
}

/// FL's level law (11^x − 1)/10 with 1 kept exact, x = raw/128, and its signed variant.
fn curve11(raw: i32) -> f32 {
    let x = raw as f32 * 0.0078125;
    if x == 1.0 {
        return 1.0;
    }
    ff((((x * LN11F) as f64).exp() - 1.0) * 0.1f32 as f64)
}
fn scurve11(raw: i32) -> f32 {
    let x = raw as f32 * 0.0078125;
    let mut a = x.abs();
    if a != 1.0 {
        a = ff((((a * LN11F) as f64).exp() - 1.0) * 0.1f32 as f64);
    }
    if x == 0.0 {
        0.0
    } else if x.is_sign_negative() {
        -a
    } else {
        a
    }
}

fn int_power(x: f64, n: i64) -> f64 {
    let (mut r, mut b, mut k) = (1.0, x, n.unsigned_abs());
    while k != 0 {
        if k & 1 != 0 {
            r *= b;
        }
        b *= b;
        k >>= 1;
    }
    if n < 0 {
        1.0 / r
    } else {
        r
    }
}
fn pow_d(x: f64, y: f64) -> f64 {
    if y == 0.0 {
        return 1.0;
    }
    if y == y.trunc() && y.abs() < 2147483647.0 {
        return int_power(x, y as i64);
    }
    (y * x.ln()).exp()
}
fn powf32(x: f32, y: f32) -> f32 {
    if y == 0.0 {
        return 1.0;
    }
    if x == 0.0 && y > 0.0 {
        return 0.0;
    }
    if y.trunc() == y {
        return int_power(x as f64, rnd(y as f64)) as f32;
    }
    (y as f64 * (x as f64).ln()).exp() as f32
}

// ------------------------------------------------------------------------------ zlib

/// A zlib (or raw deflate) stream, inflated; None when it is broken or larger than `limit`.
fn inflate(d: &[u8], limit: usize) -> Option<Vec<u8>> {
    // a zlib header is skipped and the Adler-32 trailer not checked (states without one load too)
    let zlib = d.len() >= 2 && d[0] & 0x0f == 8 && (d[0] as u16 * 256 + d[1] as u16) % 31 == 0;
    miniz_oxide::inflate::decompress_to_vec_with_limit(if zlib { &d[2..] } else { d }, limit).ok()
}

// ------------------------------------------------------------------------------ the state

#[derive(Clone, Copy, Default, Debug)]
struct Pt {
    dt: f32,
    y: f32,
    t: f32,
    mode: u8,
    sign: i32,
    k: f32,
    ilk: f32,
    l: f32,
    p4: f32,
    p5: f32,
    p6: f32,
}

#[derive(Clone, Debug)]
struct Env {
    pts: Vec<Pt>,
    flags: i32,
    on: i32,
    loop_: i32,
    sus: i32,
}

impl Default for Env {
    fn default() -> Self {
        Self { pts: Vec::new(), flags: 0, on: 0, loop_: -1, sus: -1 }
    }
}

#[derive(Clone, Debug)]
struct ArtState {
    base: f32,
    env_depth: f32,
    pat: [Env; 10],
    lfo: Env,
    lfo_knobs: [i32; 5],
    maps: [Env; 3],
}

impl Default for ArtState {
    fn default() -> Self {
        Self { base: 0.0, env_depth: 1.0, pat: Default::default(), lfo: Env::default(), lfo_knobs: [40000, 0, 0, 0, 0], maps: Default::default() }
    }
}

#[derive(Clone, Debug, Default)]
struct UnitState {
    p: [i32; 12],
    mode: i32,
    kind: i32,
    flat: bool,
    enabled: bool,
    ws_on: bool,
    ws: Env,
    ws_bip: u8,
    art: [ArtState; 8],
}

#[derive(Clone, Debug)]
struct State {
    g: [i32; 6],
    mod_x: i32,
    mod_y: i32,
    solo: i32,
    hq: i32,
    os: i32,
    smooth: bool,
    center: bool,
    sync_patterns: bool,
    ws_interp: bool,
    use1: i32,
    u: [UnitState; UNITS],
}

impl State {
    /// A new device: unit 1 an open low pass, the multiplying articulators at 1.
    fn fresh() -> Self {
        let mut s = State { g: [128, 128, 128, 4096, 8192, 1], mod_x: 512, mod_y: 512, solo: -1, hq: 0, os: 1, smooth: true, center: false, sync_patterns: true, ws_interp: false, use1: 0, u: Default::default() };
        for (i, u) in s.u.iter_mut().enumerate() {
            u.p = [0, 256, 0, 128, 0, 0, 128, 128, 0, 128, 128, 0];
            u.mode = 1;
            u.enabled = i == 0;
            for (a, art) in u.art.iter_mut().enumerate() {
                let add = matches!(a, 0 | 2 | 3);
                art.base = if add { 0.0 } else { 1.0 };
                // flat maps at the neutral value (FL saves them so; they leave the articulator idle)
                let y = if add { 0.5 } else { 1.0 };
                for m in art.maps.iter_mut() {
                    m.pts = vec![Pt { y, ..Default::default() }];
                }
            }
        }
        s
    }
}

struct Reader<'a> {
    d: &'a [u8],
    pos: usize,
    failed: bool,
}

impl Reader<'_> {
    fn raw(&mut self, n: usize) -> Option<&[u8]> {
        if self.failed || n > self.d.len() - self.pos {
            self.failed = true;
            return None;
        }
        let p = &self.d[self.pos..self.pos + n];
        self.pos += n;
        Some(p)
    }
    fn i32(&mut self) -> i32 {
        self.raw(4).map_or(0, |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn f32(&mut self) -> f32 {
        f32::from_bits(self.i32() as u32)
    }
    fn f64(&mut self) -> f64 {
        self.raw(8).map_or(0.0, |b| f64::from_le_bytes(b.try_into().unwrap()))
    }
    fn u8(&mut self) -> u8 {
        self.raw(1).map_or(0, |b| b[0])
    }
}

/// FL's envelope record: kind, version, the points, five header ints.
fn read_env(r: &mut Reader, e: &mut Env) -> bool {
    let kind = r.i32();
    let ver = r.i32();
    let n = r.i32();
    if r.failed || !(0..=100000).contains(&n) {
        return false;
    }
    e.pts = Vec::with_capacity(n as usize);
    let mut prev_y = 0.0f32;
    for _ in 0..n {
        let mut p = Pt::default();
        if ver < 2 {
            p.dt = if kind == 6 { r.f64() as f32 } else { r.f32() };
            p.y = r.f32();
        } else {
            p.dt = r.f64() as f32;
            p.y = r.f64() as f32;
        }
        if p.y.is_nan() {
            p.y = prev_y;
        }
        prev_y = p.y;
        p.t = r.f32();
        if ver >= 1 {
            p.mode = r.u8();
            r.raw(3);
        }
        e.pts.push(p);
        if r.failed {
            return false;
        }
    }
    e.flags = r.i32();
    e.on = r.i32();
    r.i32(); // decay (dropped at load for these envelopes)
    e.loop_ = r.i32();
    e.sus = r.i32();
    !r.failed
}

fn parse(blob: &[u8]) -> Option<State> {
    if blob.len() < 8 {
        return None;
    }
    let mut v = u32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
    if v == 0x7fff_ffff || v as i32 >= 0xc0004 {
        return None;
    }
    if v > 0xffff {
        v >>= 16;
    }
    if !(1..=12).contains(&v) {
        return None;
    }
    let body = inflate(&blob[4..], 16 << 20)?;
    let mut s = State::fresh();
    s.u = Default::default();
    let mut r = Reader { d: &body, pos: 0, failed: false };
    for g in s.g.iter_mut() {
        *g = r.i32();
    }
    s.g[5] = s.g[5].clamp(1, 10);
    let g2n = if v >= 11 { 0x21 } else if v == 10 { 0x20 } else { 0x1f };
    let g2 = r.raw(g2n)?.to_vec();
    let gi = |o: usize| i32::from_le_bytes([g2[o], g2[o + 1], g2[o + 2], g2[o + 3]]);
    s.mod_x = gi(0);
    s.mod_y = gi(4);
    s.solo = gi(16);
    s.hq = gi(20);
    s.os = gi(24);
    s.smooth = g2[28] != 0;
    s.center = g2[29] != 0;
    s.sync_patterns = g2[30] != 0;
    if v >= 2 {
        s.use1 = r.u8() as i32;
        r.i32();
    }
    if v < 6 {
        let n = r.i32();
        if n < 0 {
            return None;
        }
        r.raw(n as usize);
    } else {
        let mut n = r.u8() as usize;
        if n == 255 {
            let big = r.i32();
            if big < 0 {
                return None;
            }
            n = big as usize;
        }
        r.raw(2 * n);
    }
    for u in s.u.iter_mut() {
        for p in u.p.iter_mut() {
            *p = r.i32();
        }
        u.mode = r.i32();
        u.kind = r.i32();
        u.flat = r.u8() != 0;
        u.enabled = r.u8() != 0;
        u.ws_on = r.u8() != 0;
        if !read_env(&mut r, &mut u.ws) {
            return None;
        }
        u.ws_bip = r.u8();
        for a in u.art.iter_mut() {
            r.i32();
            a.base = r.f32();
            a.env_depth = r.f32();
            r.f32(); // the LFO depth (the master LFO sets it)
            for e in a.pat.iter_mut() {
                if !read_env(&mut r, e) {
                    return None;
                }
                r.raw(16); // the knobs, not read for the pattern envelopes
            }
            if !read_env(&mut r, &mut a.lfo) {
                return None;
            }
            // (the LFO record's version decides whether a phase knob follows)
            let lfo_ver = lfo_version(&body, &r, &a.lfo);
            for k in 0..if lfo_ver >= 3 { 5 } else { 4 } {
                a.lfo_knobs[k] = r.i32();
            }
            for m in a.maps.iter_mut() {
                if !read_env(&mut r, m) {
                    return None;
                }
            }
        }
    }
    if v > 11 {
        s.ws_interp = r.u8() != 0;
    }
    if r.failed {
        return None;
    }
    Some(s)
}

/// The version of the envelope record just read (its second int), found again from its size.
fn lfo_version(body: &[u8], r: &Reader, e: &Env) -> i32 {
    // the record ends at r.pos: 20 header bytes after the points, the points 12 / 16 / 24 bytes each
    let n = e.pts.len();
    for (ver, size) in [(3, 24usize), (2, 24), (1, 16), (0, 12)] {
        if let Some(start) = r.pos.checked_sub(20 + n * size + 12) {
            if i32_at(body, start + 4) == Some(ver) && i32_at(body, start + 8) == Some(n as i32) {
                return ver;
            }
        }
    }
    0
}

// ------------------------------------------------------------------------------ curves

#[derive(Clone, Default)]
struct Curve {
    pts: Vec<Pt>,
    offset: f64,
    scale: f64,
    flags: i32,
    on: i32,
    loop_: i32,
    sus: i32,
    endpt: i32,
    zeroloop: bool,
}

fn step_count(p: &Pt) -> i32 {
    if p.mode > 7 || (0x78u32 >> p.mode) & 1 == 0 {
        return -1;
    }
    let a = ff(1.0 - (p.t as f64).abs() * 0.6) as f64;
    let mut n = rnd(ff((a * 1000001f64.ln()).exp() - 1.0) as f64 * 0.001) as i32;
    if p.mode == 3 && p.t >= 0.0 {
        n += 1;
    }
    n
}

impl Curve {
    fn build(e: &Env, off: f64, map: bool) -> Curve {
        let mut c = Curve { pts: e.pts.clone(), offset: off, scale: 1.0, flags: e.flags, on: e.on, loop_: if map { -1 } else { e.loop_ }, sus: if map { -1 } else { e.sus }, endpt: -1, zeroloop: false };
        if map {
            c.normalise();
        }
        if c.pts.is_empty() {
            c.pts.push(Pt::default());
        }
        c.prepare();
        c
    }

    fn normalise(&mut self) {
        if self.pts.is_empty() {
            self.pts.push(Pt::default());
            return;
        }
        if self.pts[0].dt > 0.0 {
            let y = self.pts[0].y;
            self.pts.insert(0, Pt { y, ..Default::default() });
        }
        let total: f64 = self.pts.iter().map(|p| p.dt as f64).sum();
        if total > 0.0 {
            let f = 1.0 / total;
            if f != 1.0 {
                for p in self.pts.iter_mut() {
                    p.dt = (p.dt as f64 * f) as f32;
                }
            }
        } else {
            let y = self.pts.last().map_or(0.0, |p| p.y);
            self.pts.push(Pt { dt: 1.0, y, ..Default::default() });
        }
    }

    fn prepare_smooth(&mut self, i: usize) {
        const EPS: f64 = 5.960464477539063e-08;
        let n = self.pts.len();
        let p = self.pts[i];
        let h = if (p.dt as f64) > EPS { p.dt as f64 } else { EPS };
        let y1 = p.y as f64;
        let y0 = if i >= 1 { self.pts[i - 1].y as f64 } else { y1 };
        let (mut rp, mut ypp) = (1.0, y0);
        if i >= 1 && self.pts[i - 1].mode == 10 {
            rp = self.pts[i - 1].dt as f64 / h;
            if i >= 2 {
                ypp = self.pts[i - 2].y as f64;
            }
        }
        let (mut rn, mut yn) = (1.0, y1);
        if i + 1 < n && self.pts[i + 1].mode == 10 {
            rn = self.pts[i + 1].dt as f64 / h;
            yn = self.pts[i + 1].y as f64;
        }
        let d = y1 - y0;
        let p = &mut self.pts[i];
        if d.abs() < EPS {
            p.sign = 2;
            return;
        }
        let (a, b) = ((ypp - y0) / d, (yn - y0) / d);
        let rp = rp.max(EPS);
        let rn = rn.max(EPS);
        let (sr, sl) = ((b - 1.0) / rn, -a / rp);
        p.p4 = if !(ff(sr) * 1.0 > 0.0) {
            0.0
        } else {
            let (w1, w2) = (ff(rn) * 2.0 + 1.0, ff(rn) + 2.0);
            (ff(sr) * 1.0 * (w1 + w2)) / (w1 * ff(sr) + w2 * 1.0)
        };
        p.p5 = if !(1.0 * ff(sl) > 0.0) {
            0.0
        } else {
            let (w1, w2) = (2.0 + ff(rp), 1.0 + ff(rp) * 2.0);
            (1.0 * ff(sl) * (w1 + w2)) / (w1 * 1.0 + w2 * ff(sl))
        };
        p.p6 = ff(1.0 - (p.t as f64).abs());
    }

    fn time(&self, i: i32) -> f64 {
        if i >= 0 && (i as usize) < self.pts.len() {
            self.pts[..=i as usize].iter().map(|p| p.dt as f64).sum()
        } else {
            0.0
        }
    }

    fn prepare(&mut self) {
        let n = self.pts.len();
        self.endpt = self.sus;
        if self.endpt < 0 && self.loop_ >= 0 {
            self.endpt = n as i32 - 1;
        }
        for i in 0..n {
            if self.pts[i].dt <= 0.0 {
                self.pts[i].dt = 0.0;
            }
            if i == 0 {
                continue;
            }
            let t = self.pts[i].t;
            self.pts[i].sign = if t == 0.0 {
                0
            } else if t.is_sign_negative() {
                -1
            } else {
                1
            };
            let cnt = step_count(&self.pts[i]);
            let m = self.pts[i].mode;
            let p = &mut self.pts[i];
            match m {
                6 => {
                    p.p4 = ff(cnt as f64 + 0.5);
                    p.p5 = 6.283_185_5;
                    if cnt == 0 && p.sign > 0 {
                        p.sign = 2;
                    }
                }
                0 | 1 => {
                    let e1 = ff(((t as f64).abs() * 1000001f64.ln()).exp() - 1.0);
                    let sg = if t > 0.0 {
                        1.0
                    } else if t < 0.0 {
                        -1.0
                    } else {
                        0.0
                    };
                    p.k = e1 * sg;
                    if p.k != 0.0 {
                        p.ilk = ff(1.0 / (p.k as f64).abs());
                        p.l = ff(((p.k as f64).abs() + 1.0).ln());
                    }
                }
                3 => {
                    let sg = if t < 0.0 { -1.0 } else { 1.0 };
                    p.p6 = sg * 0.5;
                    p.p4 = (cnt + 1) as f32;
                    p.p5 = 1.0 / (p.p4 - sg);
                }
                4 => {
                    p.p4 = (cnt + 1) as f32;
                    p.p5 = 1.0 / p.p4;
                }
                5 => {
                    let sg = if t < 0.0 { -1.0 } else { 1.0 };
                    p.p6 = sg * 0.5;
                    p.p4 = ((cnt + 1) * 2) as f32;
                    p.p5 = 6.283_185_5;
                }
                7 | 8 => p.p4 = t,
                9 => p.p4 = ff((t as f64).abs()),
                10 => self.prepare_smooth(i),
                11 | 12 => {
                    let dd = ((t as f64).abs() * 0.9).max(1.52587890625e-05);
                    let uu = 1.0 - dd;
                    p.p4 = ff(1.0 - uu * uu * uu);
                    p.p5 = (1.0 - p.p4) / p.p4;
                    p.p6 = p.p5;
                    if p.sign > 0 {
                        p.p5 = -p.p5;
                        p.p6 = p.p5 - 1.0;
                    }
                    if m == 12 {
                        p.p5 = ff(p.p5 as f64 * 0.5);
                        p.p6 = ff(p.p6 as f64 * 0.5);
                    }
                }
                _ => {}
            }
            if m < 16 && (0x1b83u32 >> m) & 1 != 0 && t == 0.0 {
                self.pts[i].sign = 2;
            }
        }
        self.zeroloop = false;
        if self.endpt >= 0 && self.loop_ >= 0 {
            self.zeroloop = self.time(self.endpt) - self.time(self.loop_) <= 0.0;
        }
    }

    fn level(&self, i: usize) -> f64 {
        self.pts.get(i).map_or(0.0, |p| p.y as f64 - self.offset)
    }

    fn curve_k(p: &Pt, x: f64) -> f64 {
        if p.k == 0.0 {
            x
        } else if p.k > 0.0 {
            1.0 - (((1.0 - x) * p.l as f64).exp() - 1.0) * p.ilk as f64
        } else {
            ((x * p.l as f64).exp() - 1.0) * p.ilk as f64
        }
    }

    /// The fraction (0..1) of the segment ending at point i, at phase ph.
    fn shape(&self, i: usize, ph: f64) -> f32 {
        let Some(p) = self.pts.get(i) else { return 0.0 };
        if p.sign == 2 {
            return ff(ph);
        }
        let (p4, p5, p6) = (p.p4 as f64, p.p5 as f64, p.p6 as f64);
        match p.mode {
            0 => ff(Self::curve_k(p, ph)),
            1 => {
                if hi_below_half(ph) {
                    ff(Self::curve_k(p, ph * 2.0) * 0.5)
                } else {
                    ff(1.0 - Self::curve_k(p, (1.0 - ph) * 2.0) * 0.5)
                }
            }
            3 => rnd(ph * p4 - p6) as i32 as f32 * p.p5,
            4 => {
                let v = ph * p4 - 0.5;
                let i2 = rnd(v - 0.5) as i32;
                let mut dd = (v - i2 as f64) * 2.0 - 1.0;
                if p.sign < 0 {
                    let z = 1.0 - dd.abs();
                    dd = (1.0 - z * z * z) * if dd.is_sign_negative() { -1.0 } else { 1.0 };
                } else {
                    dd = dd * dd * dd;
                }
                ff((i2 as f64 + dd * 0.5 + 1.0) * p5)
            }
            5 => (rnd(ph * p4 - p6) & 1) as f32,
            6 => {
                if p.sign < 0 {
                    return ff((((ph * p4 + 0.75) * p5).sin() + 1.0) * 0.5);
                }
                let v = ph * p4 - 0.5;
                let i2 = rnd(v - 0.5) as i32;
                ff(((v - i2 as f64) * 2.0 - 1.0).abs())
            }
            7 => {
                let dd = if p.sign > 0 { 1.0 - ph } else { ph };
                let d3 = dd * dd * dd;
                ff(ph - (d3 * d3 - dd) * p4)
            }
            8 => {
                let half = |x: f64| {
                    let dd = if p.sign > 0 { 1.0 - x } else { x };
                    let d3 = dd * dd * dd;
                    x - (d3 * d3 - dd) * p4
                };
                if hi_below_half(ph) {
                    ff(half(ph * 2.0) * 0.5)
                } else {
                    ff(1.0 - half((1.0 - ph) * 2.0) * 0.5)
                }
            }
            9 => {
                let hp = 1.5707963705062866;
                let dd = if p.sign > 0 { (ph * hp).sin() } else { 1.0 - (ph * hp).cos() };
                ff(ph - (ph - dd) * p4)
            }
            10 => {
                let (x2, x1) = (ph * ph, ph - 1.0);
                ff(ph + ((((x2 * 3.0 - x2 * 2.0 * ph) + x2 * x1 * p4) + ph * x1 * x1 * p5) - ph) * p6)
            }
            11 => {
                if p.sign < 1 {
                    ff(p5 / (1.0 - p4 * ph) - p6)
                } else {
                    ff(p5 / (1.0 - p4 * (1.0 - ph)) - p6)
                }
            }
            12 => {
                if hi_below_half(ph) {
                    if p.sign < 1 {
                        ff(p5 / (1.0 - p4 * ph * 2.0) - p6)
                    } else {
                        ff(p5 / (1.0 - p4 * (1.0 - ph * 2.0)) - p6)
                    }
                } else {
                    let x = (1.0 - ph) * 2.0;
                    if p.sign < 1 {
                        ff((1.0 - p5 / (1.0 - p4 * x)) + p6)
                    } else {
                        ff((1.0 - p5 / (1.0 - p4 * (1.0 - x))) + p6)
                    }
                }
            }
            _ => 0.0,
        }
    }

    /// A flat map at the neutral value (1 multiplying, 0.5 adding).
    fn is_default(&self) -> bool {
        self.pts.iter().all(|p| p.y == self.pts[0].y) && self.pts[0].y as f64 == if self.offset == 0.5 { 0.5 } else { 1.0 }
    }

    /// The map stepped through x = 0, step, 2·step…
    fn table(&self, out: &mut [f32], step: f64) {
        let n = self.pts.len();
        let mut idx = 0usize;
        let (mut rate, mut phase) = if self.pts[0].dt == 0.0 { (1.0, 1.0) } else { (self.scale / self.pts[0].dt as f64, 0.0) };
        let mut start = ff(self.level(0));
        let mut delta = 0.0f32;
        let mut value = start;
        for o in out.iter_mut() {
            *o = value;
            phase += step * rate;
            while phase_wrap(phase) {
                let prev = idx;
                phase = if rate == 0.0 { step } else { (phase - 1.0) / rate };
                start = ff(self.level(idx));
                if idx < n - 1 {
                    idx += 1;
                }
                delta = ff(self.level(idx) - start as f64);
                if prev == idx {
                    phase = 0.0;
                    rate = 0.0;
                } else {
                    let dt = self.pts[idx].dt as f64;
                    if dt <= 0.0 {
                        rate = 1.0;
                        phase += 1.0;
                    } else {
                        rate = 1.0 / dt;
                        phase *= rate;
                    }
                }
            }
            value = start + self.shape(idx, phase) * delta;
        }
    }
}

/// An envelope's evaluation state.
#[derive(Clone, Copy)]
struct EnvSt {
    stage: i32,
    idx: usize,
    sub: i32,
    phase: f64,
    rate: f64,
    start: f32,
    delta: f32,
    out: f32,
    hold: bool,
}

impl Default for EnvSt {
    fn default() -> Self {
        Self { stage: 9, idx: 0, sub: 9, phase: 0.0, rate: 0.0, start: 0.0, delta: 0.0, out: 0.0, hold: false }
    }
}

impl EnvSt {
    fn begin(&mut self, c: &Curve) {
        if c.on == 0 {
            self.stage = 9;
            self.sub = 9;
            self.start = 0.0;
            self.delta = 0.0;
            self.out = 0.0;
            return;
        }
        self.idx = 0;
        self.stage = 3; // (no decay point)
        if c.pts[0].dt == 0.0 {
            self.rate = 1.0;
            self.phase = 1.0;
        } else {
            self.rate = c.scale / c.pts[0].dt as f64;
            self.phase = 0.0;
        }
        self.sub = self.stage;
        self.start = ff(c.level(0));
        self.delta = 0.0;
        self.out = self.start;
        self.hold = c.zeroloop;
    }

    fn eval(&mut self, c: &Curve, adv: f64) {
        let n = c.pts.len();
        if self.idx >= n {
            return;
        }
        self.phase += adv * self.rate;
        while phase_wrap(self.phase) {
            self.phase = if self.rate == 0.0 { adv } else { (self.phase - 1.0) / self.rate };
            self.start = ff(c.level(self.idx));
            let stop;
            if (self.idx as i32) < c.endpt || c.endpt < 0 || self.stage > 5 {
                if self.idx < n - 1 {
                    self.idx += 1;
                    stop = false;
                } else {
                    self.stage = 9;
                    stop = true;
                }
            } else if c.loop_ < 0 {
                stop = true;
            } else {
                self.sub = 4;
                self.idx = (c.loop_ + 1) as usize;
                stop = self.hold;
            }
            self.delta = ff(c.level(self.idx) - self.start as f64);
            if !stop {
                let dur = c.pts.get(self.idx).map_or(0.0, |p| p.dt as f64);
                if dur <= 0.0 {
                    self.rate = 1.0;
                    self.phase += 1.0;
                } else {
                    self.rate = c.scale / dur;
                    self.phase *= self.rate;
                }
            } else {
                self.phase = 0.0;
                self.rate = 0.0;
            }
        }
        self.out = if self.delta == 0.0 { self.start } else { self.start + c.shape(self.idx, self.phase) * self.delta };
    }

    /// Positioned at `pos` ticks (negative = not started yet).
    fn position(&mut self, c: &Curve, pos: f64) {
        self.begin(c);
        if pos < 0.0 {
            if self.stage != 9 {
                self.rate = -1.0 / pos;
                self.phase = 0.0;
            }
            return;
        }
        let mut t = pos * c.scale;
        if c.loop_ >= 0 {
            let t0 = c.time(c.loop_);
            let len = c.time(c.endpt) - t0;
            if len > 0.0 {
                let q = ((t - t0) / len) as i64;
                t = (t0 + (t - t0)) - q as f64 * len;
            }
        }
        self.eval(c, t / c.scale);
    }
}

/// The LFO waveform (shape and tension).
#[derive(Clone, Copy, Default)]
struct LfoWave {
    k: f32,
    ik: f32,
    l: f32,
    uni: bool,
    p5: u32,
    p6: u32,
    p7: u32,
    s0: f32,
    s1: f32,
    start_phase: u32,
}

impl LfoWave {
    fn build(&mut self, tension: i32, skew: i32, pw: i32, unipolar: bool) {
        let at = tension.unsigned_abs() as f32 * 0.0078125;
        let a = ff((at as f64 * 21f64.ln()).exp() - 1.0) as f64 * 0.05;
        let sg = if tension == 0 {
            0.0
        } else if tension < 0 {
            -1.0
        } else {
            1.0
        };
        self.k = sg * ff((ff(a) as f64 * 9.999999843067494e17f64.ln()).exp() - 1.0);
        if self.k != 0.0 {
            self.ik = ff(1.0 / (self.k as f64).abs());
            self.l = ff(((self.k as f64).abs() + 1.0).ln());
        }
        let sk = skew as f32 * 0.00390625;
        let pwf = pw as f32 * 0.0078125;
        self.uni = unipolar;
        self.p7 = if 0.0078125 >= pwf { 0xFFFF_FFFF } else { rnd(ff((ff(1.0 - pwf as f64) * ff(4294967296.0) - ff(1.0)) as f64) as f64) as u32 };
        let mut dd = (ff(((1.0 - pwf) / 2.0) as f64) as f64 - sk as f64 * (1.0 - (pwf as f64).abs())) * 4294967296.0;
        let hi = self.p7.wrapping_sub(1);
        if dd > hi as f64 {
            dd = hi as f64;
        } else if dd < 1.0 {
            dd = 1.0;
        }
        self.p5 = rnd(dd) as u64 as u32;
        if pwf < 0.0078125 {
            self.p6 = rnd(dd + ff((pwf * 4294967296.0) as f64) as f64) as u64 as u32;
            if self.p6 == 0 {
                self.p6 = 1;
            }
        } else {
            self.p6 = self.p5;
        }
        self.s0 = ff(2.0 / self.p6 as f64);
        self.s1 = ff(2.0 / self.p7.wrapping_sub(self.p5) as f64);
        self.start_phase = self.p5.wrapping_add(self.p7.wrapping_sub(self.p5) / 2).wrapping_add(1);
    }

    fn curve_k(&self, x: f64) -> f64 {
        if self.k == 0.0 {
            x
        } else if self.k > 0.0 {
            1.0 - (((1.0 - x) * self.l as f64).exp() - 1.0) * self.ik as f64
        } else {
            ((x * self.l as f64).exp() - 1.0) * self.ik as f64
        }
    }

    fn value(&self, u: u32) -> f32 {
        if u > self.p7 {
            return 1.0;
        }
        let v = if u < self.p6 {
            1.0 - u as f32 * self.s0
        } else if u < self.p5 {
            return -1.0;
        } else {
            u.wrapping_sub(self.p5) as f32 * self.s1 - 1.0
        };
        if !self.uni {
            let r = ff(self.curve_k((v as f64).abs()));
            return if v.is_sign_negative() { -r } else { r };
        }
        let x = (v + 1.0) * 0.5;
        ff(self.curve_k(x as f64) * 2.0 - 1.0)
    }
}

// ------------------------------------------------------------------------------ kernels

/// out = in · g, g ramping in the plugin's four lanes.
fn ramp_mul(buf: &mut [f32], n: usize, g: f32, inc: f32) {
    let (mut l0, mut l1) = (g + 0.0, g + inc);
    let st = inc + inc;
    let full = (n >> 3) << 3;
    let mut f = 0;
    while f < full {
        buf[2 * f] *= l0;
        buf[2 * f + 1] *= l0;
        buf[2 * f + 2] *= l1;
        buf[2 * f + 3] *= l1;
        l0 += st;
        l1 += st;
        f += 2;
    }
    for f in full..n {
        buf[2 * f] *= l0;
        buf[2 * f + 1] *= l0;
        l0 += inc;
    }
}

/// out += in · g, g ramping the same way.
fn ramp_add_product(src: &[f32], out: &mut [f32], n: usize, g: f32, inc: f32) {
    let (mut a0, mut a1) = (g + 0.0, g + inc);
    let sa = inc + inc;
    let full = (n >> 3) << 3;
    let mut f = 0;
    while f < full {
        out[2 * f] = src[2 * f] * a0 + out[2 * f];
        out[2 * f + 1] = src[2 * f + 1] * a0 + out[2 * f + 1];
        out[2 * f + 2] = src[2 * f + 2] * a1 + out[2 * f + 2];
        out[2 * f + 3] = src[2 * f + 3] * a1 + out[2 * f + 3];
        a0 += sa;
        a1 += sa;
        f += 2;
    }
    for f in full..n {
        out[2 * f] = src[2 * f] * a0 + out[2 * f];
        out[2 * f + 1] = src[2 * f + 1] * a0 + out[2 * f + 1];
        a0 += inc;
    }
}

fn gain_in_place(buf: &mut [f32], n: usize, g: f32, inc: f32) {
    if inc != 0.0 {
        ramp_mul(buf, n, g, inc);
    } else if g.to_bits() == 0 {
        buf[..2 * n].fill(0.0);
    } else if g.to_bits() != 1.0f32.to_bits() {
        for v in buf[..2 * n].iter_mut() {
            *v *= g;
        }
    }
}

fn add_gained(src: &[f32], dst: &mut [f32], n: usize, g: f32, inc: f32) {
    if inc != 0.0 {
        ramp_add_product(src, dst, n, g, inc);
    } else if g.to_bits() == 0 {
    } else if g.to_bits() == 1.0f32.to_bits() {
        for i in 0..2 * n {
            dst[i] += src[i];
        }
    } else {
        for i in 0..2 * n {
            dst[i] = src[i].mul_add(g, dst[i]); // FL's vector library fuses this one
        }
    }
}

/// The block ramp of a control: start = the previous target, the step limited to `max_step`.
#[derive(Clone, Copy, Default)]
struct Ramp {
    prev: f32,
    start: f32,
    inc: f32,
}

impl Ramp {
    fn to(&mut self, target: f32, max_step: f32, n: usize) {
        self.start = self.prev;
        self.inc = target - self.start;
        if self.inc != 0.0 {
            self.prev = target;
            self.inc /= n as f32;
            if max_step < self.inc.abs() {
                self.inc = max_step.copysign(self.inc);
                self.prev = self.start + self.inc * n as f32;
                if self.prev.abs().to_bits() < K_TINY.to_bits() {
                    self.prev = 0.0;
                    self.inc = -self.start / n as f32;
                }
            }
        }
    }
}

const HA: [f64; 3] = [0.14737711360104661, 0.48246854276970014, 0.88300502576937312];
const HB: [f64; 3] = [0.039151597734460045, 0.30264684832849342, 0.6746159185469639];

#[derive(Clone, Copy, Default)]
struct HalfBand {
    s: [[f64; 2]; 12],
}

impl HalfBand {
    fn flush(&mut self) {
        for i in 0..6 {
            for c in 0..2 {
                self.s[i][c] = if self.s[i][c].abs() < K_TINY as f64 { 0.0 } else { self.s[i][c] };
            }
        }
    }
    fn step(&mut self, c: usize, e: f64, o: f64) -> (f64, f64) {
        let s = &mut self.s;
        let a1 = s[6][c] + (e - s[0][c]) * HA[0];
        s[6][c] = e;
        s[0][c] = a1;
        let b1 = s[9][c] + (o - s[3][c]) * HB[0];
        s[9][c] = o;
        s[3][c] = b1;
        let a2 = s[7][c] + (a1 - s[1][c]) * HA[1];
        s[7][c] = a1;
        s[1][c] = a2;
        let b2 = s[10][c] + (b1 - s[4][c]) * HB[1];
        s[10][c] = b1;
        s[4][c] = b2;
        let a3 = s[8][c] + (a2 - s[2][c]) * HA[2];
        s[2][c] = a3;
        let b3 = s[11][c] + (b2 - s[5][c]) * HB[2];
        s[5][c] = b3;
        s[8][c] = a2;
        s[11][c] = b2;
        (a3, b3)
    }
    fn up(&mut self, x: &[f32], y: &mut [f32], m: usize) {
        for n in 0..m {
            for c in 0..2 {
                let v = x[2 * n + c] as f64;
                let (a3, b3) = self.step(c, v, v);
                y[4 * n + c] = b3 as f32;
                y[4 * n + 2 + c] = a3 as f32;
            }
        }
        self.flush();
    }
    /// In place: 2m frames → m frames.
    fn down(&mut self, buf: &mut [f32], m: usize) {
        for n in 0..m {
            for c in 0..2 {
                let (e, o) = (buf[4 * n + c] as f64, buf[4 * n + 2 + c] as f64);
                let (a3, b3) = self.step(c, e, o);
                buf[2 * n + c] = ((b3 + a3) * 0.5) as f32;
            }
        }
        self.flush();
    }
}

// ------------------------------------------------------------------------------ filter stages

#[derive(Clone, Copy, Default)]
struct Stage {
    gain: f32,
    f: f32,
    q: f32,
    st: [f64; 10],
    mst: [f32; 10],
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    coef: f64,
    drive: f64,
    rf: Ramp,
    rq: Ramp,
}

fn biquad_design(s: &mut Stage, code: i32, a: f64, alpha: f64, sn: f64, cs: f64) {
    if code < 6 {
        let d = 1.0 / (alpha + 1.0);
        s.a1 = d * cs * -2.0;
        s.a2 = d * (1.0 - alpha);
        match code {
            5 => {
                s.b1 = s.a1;
                s.b0 = s.a2;
                s.b2 = 1.0;
            }
            1 => {
                s.b1 = d * (1.0 - cs);
                s.b0 = s.b1 * 0.5;
                s.b2 = s.b0;
            }
            2 => {
                s.b1 = 0.0;
                s.b0 = d * alpha;
                s.b2 = d * -alpha;
            }
            3 => {
                s.b1 = s.a1;
                s.b0 = d;
                s.b2 = d;
            }
            4 => {
                s.b1 = d * -(cs + 1.0);
                s.b0 = -s.b1 * 0.5;
                s.b2 = s.b0;
            }
            _ => {}
        }
    } else if code == 6 {
        let e = (a - 1.0) * cs;
        let t = alpha * sn;
        let d = 1.0 / (a + 1.0 + e + t);
        s.a1 = d * ((a - 1.0) + (a + 1.0) * cs) * -2.0;
        s.a2 = d * ((a + 1.0 + e) - t);
        s.b1 = d * a * 2.0 * ((a - 1.0) - (a + 1.0) * cs);
        s.b0 = d * a * (((a + 1.0) - e) + t);
        s.b2 = d * a * (((a + 1.0) - e) - t);
    } else if code == 7 {
        let d = 1.0 / (alpha / a + 1.0);
        s.a1 = d * cs * -2.0;
        s.a2 = d * (1.0 - alpha / a);
        s.b1 = s.a1;
        s.b0 = d * (alpha * a + 1.0);
        s.b2 = d * (1.0 - alpha * a);
    } else if code == 8 {
        let e = (a - 1.0) * cs;
        let t = alpha * sn;
        let d = 1.0 / (((a + 1.0) - e) + t);
        s.a1 = d * ((a - 1.0) - (a + 1.0) * cs) * 2.0;
        s.a2 = d * (((a + 1.0) - e) - t);
        s.b1 = d * a * -2.0 * ((a - 1.0) + (a + 1.0) * cs);
        s.b0 = d * a * (a + 1.0 + e + t);
        s.b2 = d * a * ((a + 1.0 + e) - t);
    }
}

/// The state-variable filter: low into `buf`, band into `bp`, high into `hp`.
fn svf(s: &mut Stage, buf: &mut [f32], bp: &mut [f32], hp: &mut [f32], n: usize, df: f32, dq: f32) {
    for c in 0..2 {
        let (mut l, mut b) = (s.st[c], s.st[2 + c]);
        let (mut f, mut q) = (s.f as f64, s.q as f64);
        for i in 0..n {
            l += b * f;
            let x = buf[2 * i + c] as f64;
            buf[2 * i + c] = l as f32;
            let h = x - (b * q + l);
            hp[2 * i + c] = h as f32;
            b += h * f;
            bp[2 * i + c] = b as f32;
            if df != 0.0 || dq != 0.0 {
                q += dq as f64;
                f += df as f64;
            }
        }
        s.st[2 + c] = b;
        s.st[c] = l;
    }
    for k in 0..8 {
        s.st[k] = if s.st[k].abs() < K_TINY as f64 { 0.0 } else { s.st[k] };
    }
}

fn lime(s: &mut Stage, buf: &mut [f32], n: usize, da: f32, db: f32, hp: bool) {
    let (mut bq, mut a) = (s.q as f64, s.f as f64);
    let (mut yr, mut vr, mut yl, mut vl) = (s.st[1], s.st[3], s.st[0], s.st[2]);
    for i in 0..n {
        let xl = buf[2 * i] as f64;
        vl += (xl - yl) * a;
        yl += vl;
        vl *= bq;
        buf[2 * i] = if hp { (xl - yl) as f32 } else { yl as f32 };
        let xr = buf[2 * i + 1] as f64;
        vr += (xr - yr) * a;
        yr += vr;
        vr *= bq;
        buf[2 * i + 1] = if hp { (xr - yr) as f32 } else { yr as f32 };
        a += da as f64;
        bq += db as f64;
    }
    s.st[2] = flush_d(vl);
    s.st[0] = flush_d(yl);
    s.st[3] = flush_d(vr);
    s.st[1] = flush_d(yr);
}

fn biquad(s: &mut Stage, buf: &mut [f32], n: usize) {
    let [mut x1l, mut x1r, mut x2l, mut x2r, mut y1l, mut y1r, mut y2l, mut y2r, ..] = s.st;
    for i in 0..n {
        let (xl, xr) = (buf[2 * i] as f64, buf[2 * i + 1] as f64);
        let yl = xl * s.b0 + (((x1l * s.b1 - y2l * s.a2) + x2l * s.b2) - y1l * s.a1);
        let yr = xr * s.b0 + (((x1r * s.b1 - y2r * s.a2) + x2r * s.b2) - y1r * s.a1);
        buf[2 * i] = yl as f32;
        buf[2 * i + 1] = yr as f32;
        (x2l, x2r, x1l, x1r) = (x1l, x1r, xl, xr);
        (y2l, y2r, y1l, y1r) = (y1l, y1r, yl, yr);
    }
    let v = [x1l, x1r, x2l, x2r, y1l, y1r, y2l, y2r];
    for k in 0..8 {
        s.st[k] = if v[k].abs() < K_TINY as f64 { 0.0 } else { v[k] };
    }
}

fn drv(v: f64) -> f64 {
    let a = v.abs();
    let m = (3.0 + a) * a + 6.0;
    (v * m) / (a * m + 12.0)
}

/// The four-pole ladder ("Mango"), its state in floats.
fn mango(s: &mut Stage, buf: &mut [f32], n: usize) {
    let p = &mut s.mst;
    let (fb, g, og, d) = (s.q as f64, s.coef, s.gain as f64, s.drive);
    let driven = s.drive != 0.0;
    let step = |pk: f64, v: f64| if driven { pk + (drv(v * d) - drv(pk * d)) * g } else { pk + (v - pk) * g };
    for i in 0..n {
        for c in 0..2 {
            let x = buf[2 * i + c] as f64 + p[8 + c] as f64 * fb;
            let mut v = step(p[c] as f64, x);
            p[c] = v as f32;
            for k in 1..3 {
                v = step(p[2 * k + c] as f64, v);
                p[2 * k + c] = v as f32;
            }
            let old = p[6 + c] as f64;
            v = step(old, v);
            p[6 + c] = v as f32;
            let sum = v + old;
            buf[2 * i + c] = (og * sum) as f32;
            p[8 + c] = sum as f32;
        }
    }
    for v in p.iter_mut() {
        *v = flush_f(*v);
    }
}

fn pan_law(pan: f32, vol: f32) -> [f32; 4] {
    if pan == 0.0 {
        return [vol, vol, 0.0, 0.0];
    }
    if vol == 0.0 {
        return [0.0; 4];
    }
    let t = (1.0 + pan as f64) * 0.7853981633974483;
    let g = (vol * SQRT2F) as f64;
    let (gl, gr) = ((t.cos() * g) as f32, (t.sin() * g) as f32);
    let (f3, f2) = if pan <= 0.0 { (1.0 - gr / vol, 0.0) } else { (0.0, 1.0 - gl / vol) };
    [gl * (1.0 - f3 * 0.5), gr * (1.0 - f2 * 0.5), gl * f3 * 0.5, gr * f2 * 0.5]
}

fn pan_mix(x: &[f32], y: &mut [f32], n: usize, g: [f32; 4], inc: [f32; 4]) {
    let [mut ll, mut rr, mut rl, mut lr] = g;
    if inc == [0.0; 4] {
        if rl == 0.0 && lr == 0.0 {
            if ll != 0.0 || rr != 0.0 {
                for i in 0..n {
                    y[2 * i] = x[2 * i] * ll + y[2 * i];
                    y[2 * i + 1] = x[2 * i + 1] * rr + y[2 * i + 1];
                }
            }
        } else {
            for i in 0..n {
                let (l, r) = (x[2 * i], x[2 * i + 1]);
                y[2 * i] = l * ll + r * rl + y[2 * i];
                y[2 * i + 1] = r * rr + l * lr + y[2 * i + 1];
            }
        }
        return;
    }
    for i in 0..n {
        let (l, r) = (x[2 * i], x[2 * i + 1]);
        y[2 * i] = l * ll + r * rl + y[2 * i];
        y[2 * i + 1] = r * rr + l * lr + y[2 * i + 1];
        ll += inc[0];
        rr += inc[1];
        rl += inc[2];
        lr += inc[3];
    }
}

// ------------------------------------------------------------------------------ runtime records

#[derive(Clone, Default)]
struct ArtRt {
    mode: i32,
    base: f32,
    env_depth: f32,
    lfo_depth: f32,
    pats: Vec<Curve>,
    pat: usize,
    lfo_env: Curve,
    wave: LfoWave,
    env_on: bool,
    lfo_on: bool,
    lfo_inc: f64,
    lfo_inc_pos: f64,
    lfo_phase: u32,
    phase_offset: u32,
    es: EnvSt,
    ls: EnvSt,
    lfo_out: f32,
    maps: [Vec<f32>; 3],
    out: f32,
}

impl ArtRt {
    fn tick(&mut self) {
        if self.env_on {
            self.es.eval(&self.pats[self.pat], 1.0);
            if self.mode == 1 {
                self.out += self.es.out * self.env_depth;
            } else {
                self.out = self.out * self.es.out * self.env_depth;
            }
        }
        if self.lfo_on {
            let mut adv2 = 1.0;
            if self.ls.idx == 0 && self.ls.stage < 9 && !phase_wrap(self.ls.phase) {
                let x = 1.0 + (self.ls.phase - 1.0) / self.ls.rate;
                adv2 = if 0.0 < x { x } else { 0.0 };
            }
            self.ls.eval(&self.lfo_env, 1.0);
            if self.ls.idx != 0 || self.ls.stage > 8 || phase_wrap(self.ls.phase) {
                self.lfo_phase = self.lfo_phase.wrapping_add(rnd(adv2 * self.lfo_inc) as u32);
                self.lfo_out = self.ls.out * self.wave.value(self.lfo_phase);
            }
            if self.mode == 1 {
                self.out += self.lfo_out * self.lfo_depth;
            } else {
                self.out *= self.lfo_out * self.lfo_depth * 2.0 + 1.0;
            }
        }
    }

    fn position(&mut self, pos: f64, full: bool) {
        if full {
            self.ls.begin(&self.lfo_env);
            self.lfo_out = 0.0;
        }
        if full && self.lfo_on {
            self.ls.position(&self.lfo_env, pos);
            self.lfo_phase = self.wave.start_phase.wrapping_add(self.phase_offset);
            self.lfo_phase = self.lfo_phase.wrapping_add(rnd(pos * self.lfo_inc_pos) as i32 as u32);
        }
        self.es.position(&self.pats[self.pat], pos);
    }

    fn idle(&self) -> bool {
        !self.env_on && !self.lfo_on && self.maps.iter().all(|m| m.is_empty())
    }
}

#[derive(Clone, Default)]
struct UnitRt {
    index: usize,
    kind: i32,
    mode: i32,
    n: i32,
    alt: bool,
    flat: bool,
    q_exp: f32,
    bw_mode: f32,
    k: f32,
    c0: f32,
    r0: f32,
    l: f32,
    b: f32,
    h: f32,
    ws_pre: f32,
    ws_mix: f32,
    input: f32,
    next: f32,
    pan: f32,
    vol: f32,
    art: [ArtRt; 8],
    st: [Stage; 3],
    cut: f32,
    res: f32,
    gain: [f32; 3],
    gr: [Ramp; 3],
    ws_tab: Vec<i16>,
    ws_n: i64,
    ws_uni: bool,
    mix_ramp: Ramp,
    follow1: bool,
    pm: [f32; 4],
    pr: [Ramp; 4],
}

impl UnitRt {
    fn stages(&self) -> usize {
        (self.n + 1).max(0) as usize
    }

    fn coefs(&mut self) {
        let c = self.cut;
        let mut r = self.res as f64;
        let t = self.kind;
        let kd = self.k as f64;
        let n = self.n;
        let alpha = |x: f64| powf32(x as f32, if n == 1 { 0.5 } else { 0.75 }) as f64;
        let clamp_w = |w: f64| if w <= 2.849517146113191 { w.max(0.0) } else { 2.849517146113191 };
        let curve_x = |base: f64, mult: f64| ff((c as f64 * base.ln()).exp() - 1.0) as f64 * mult;
        let ns = self.stages();
        if t == 0 {
            let mut x = if 0.0 < c as f64 { curve_x(51.0, 0.01590000092983246) } else { 0.0 };
            for i in (0..ns).rev() {
                let w = (x + 0.005) * kd;
                let f = if w <= 0.625 { w.sin() } else { 0.625f64.sin() } * 2.0;
                self.st[i].f = ff(f);
                if self.alt {
                    x = alpha(x);
                }
            }
            let mut q = 1.0;
            if 0.0 < r {
                q = 0.2;
                if r < 1.0 {
                    q = 1.0 - r * 0.8999999761581421;
                }
            }
            if self.flat {
                q *= q;
            }
            self.st[0].q = ff(q);
            return;
        }
        if t == 1 || t == 2 {
            if self.flat {
                r = r * (c as f64 + 1.0) * 0.5;
            }
            let mut x = if 0.0 < c as f64 { curve_x(76.0, 0.01324).min(1.6) } else { 0.0 };
            let mut q = 1.0;
            if 0.0 < r {
                q = 50.0;
                if r < 1.0 {
                    q = ff((ff(r) as f64 * 1001f64.ln()).exp() - 1.0) as f64 * 0.049 + 1.0;
                }
            }
            if n > 0 {
                q = powf32(q as f32, self.q_exp) as f64;
            }
            let kk = kd * 1.5707963267948966;
            for i in (0..ns).rev() {
                let w = (x + 0.007) * kk;
                let cs = (if w <= 1.2566370614359172 { w } else { 1.2566370614359172 }).cos();
                let stg = &mut self.st[i];
                stg.f = ff(2.0 - cs * 2.0);
                let tm = cs - 1.0;
                let sq = ((-tm) * tm * tm).sqrt();
                stg.q = ff((sq * SQRT2F as f64) / (q * tm) + 1.0);
                if (stg.q as f64) < 0.1 {
                    stg.q = 0.1;
                }
                if self.alt {
                    x = alpha(x);
                }
            }
            return;
        }
        const CODES: [i32; 11] = [0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        if (3..=10).contains(&t) {
            if self.flat {
                r = r * (c as f64 + 1.0) * 0.5;
            }
            let mut x = 0.0;
            if t == 3 {
                if 0.0 < c as f64 {
                    x = curve_x(1501.0, 0.0006646666442975402);
                }
            } else if 0.0 < c as f64 {
                x = curve_x(1501.0, 0.00039993334212340415);
                let lim = if t == 6 { 0.6001 } else { 1.0001 };
                if lim < x {
                    x = lim;
                }
            }
            let kk = kd * std::f64::consts::TAU;
            let off = if t == 3 { 0.003 } else { 0.0001 };
            let mut par: f64;
            let (mut a, mut ga) = (0.0, 0.0);
            if t == 3 || t == 6 || t == 7 {
                let mut q = 0.1;
                if 0.0 < r {
                    q = 50.0;
                    if r < 1.0 {
                        q = ff((ff(r) as f64 * 2001f64.ln()).exp() - 1.0) as f64 * 0.024950001388788223 + 0.1;
                    }
                }
                if n > 0 {
                    q = powf32(q as f32, self.q_exp) as f64;
                }
                par = 0.5 / q;
            } else if t == 4 || t == 5 {
                par = 0.01;
                if 0.0 < r {
                    par = 12.0;
                    if r < 1.0 {
                        par = ff((ff(r) as f64 * 101f64.ln()).exp() - 1.0) as f64 * 0.11989999562501907 + 0.01;
                    }
                }
            } else if t == 8 || t == 10 {
                let rr = 1.0 - r;
                let mut sl = 0.1;
                if 0.0 < rr {
                    sl = 1.0;
                    if rr < 1.0 {
                        sl = ff((ff(rr) as f64 * 3f64.ln()).exp() - 1.0) as f64 * 0.44999998807907104 + 0.1;
                    }
                }
                a = self.gain[0] as f64;
                if n > 0 {
                    a = pow_d(a, self.q_exp as f64);
                }
                ga = a.sqrt();
                par = ((a + 1.0 / a) * (1.0 / sl - 1.0) + 2.0).sqrt();
            } else {
                let rr = 1.0 - r;
                let mut bw = 0.1;
                if 0.0 < rr {
                    bw = 100.0;
                    if rr < 1.0 {
                        bw = ff((ff(rr) as f64 * 2001f64.ln()).exp() - 1.0) as f64 * 0.049949999898672104 + 0.1;
                    }
                }
                a = self.gain[0] as f64;
                if n > 0 {
                    a = pow_d(a, self.q_exp as f64);
                }
                par = bw;
            }
            let bw_mode = self.bw_mode as f64;
            for i in (0..ns).rev() {
                let stg = &mut self.st[i];
                let w = clamp_w((x + off) * kk);
                let (sn, cs) = (w.sin(), w.cos());
                let code = CODES[t as usize];
                if t == 3 || t == 6 || t == 7 {
                    biquad_design(stg, code, 0.0, sn * par, sn, cs);
                } else if t == 4 || t == 5 {
                    let aa = ((par * bw_mode * w) / sn).sinh();
                    biquad_design(stg, code, 0.0, sn * aa, sn, cs);
                } else if t == 8 || t == 10 {
                    biquad_design(stg, code, a, ga * par, sn, cs);
                } else {
                    biquad_design(stg, code, a, sn / (par * 2.0), sn, cs);
                }
                if self.alt {
                    x = alpha(x);
                }
            }
            return;
        }
        if t == 11 {
            let mut x = if 0.0 < c as f64 { curve_x(201.0, 0.014949999749660492).min(3.0) } else { 0.0 };
            let g = self.gain[0];
            let g7 = ff((g as f64 * 251f64.ln()).exp() - 1.0) as f64 * 0.12;
            let inv = if 0.001 <= g7 { 1.0 / g7 } else { 1.0 };
            let mut rr = 0.0;
            if 0.0 < r {
                let f5 = if ff(g7) < 1.0 { ff(g7) } else { 1.0 };
                rr = f5 as f64 * 0.6 + 1.9;
                if r < 1.0 {
                    rr *= r;
                }
            }
            if n > 0 {
                rr = pow_d(rr + 1.0, self.q_exp as f64) - 1.0;
            }
            let kk = kd * 0.5;
            for i in (0..ns).rev() {
                let stg = &mut self.st[i];
                let w = ((x + 0.01) * kk).min(0.65);
                let w2 = w * w;
                let e = (-PI * (((w * 1.873 * w2 + w2 * 0.4955) - w * 0.649) + 0.9988) * w).exp();
                stg.coef = 1.0 - e;
                stg.q = ff(-rr * ((w2 * -3.9364 + w * 1.8409) + 0.9968));
                if 0.001 <= g7 {
                    stg.drive = g7 * 2.0;
                    stg.coef *= inv;
                    stg.gain = ff((inv * 4.0).tanh());
                    if self.flat {
                        stg.q *= stg.gain;
                    }
                    stg.gain = ff((1.0 / stg.gain) as f64 * 0.5 * (1.0 - stg.q) as f64);
                } else {
                    stg.gain = ff((1.0 - stg.q) as f64 * 0.5);
                    stg.drive = 0.0;
                }
                if self.alt {
                    x = alpha(x);
                }
            }
        }
    }

    /// The shaper of this unit: x → y (wet only).
    fn shaper(&self, x: &[f32], y: &mut [f32], interp: bool) {
        let t = |k: i64| self.ws_tab[(k + 1) as usize] as f64;
        let n = self.ws_n;
        let pre = self.ws_pre as f64;
        let pre_n = pre * n as f64;
        let bk = 3.0517578125e-05f32 as f64;
        let hn = n as f64 * 0.5;
        let phn = pre * n as f64 * 0.5;
        let int = |v: f64| if interp { v.trunc() as i64 } else { v.round_ties_even() as i64 };
        for (xi, yo) in x.iter().zip(y.iter_mut()) {
            let xx = *xi as f64;
            if !self.ws_uni {
                let v = xx * pre_n;
                let tv = if !interp {
                    let i = if v.abs() >= 2147483648.0 { -2147483648 } else { int(v) };
                    let ai = i.abs().min(n);
                    if i < 0 {
                        -t(ai)
                    } else {
                        t(ai)
                    }
                } else if v.abs() >= 2147483648.0 {
                    0.0
                } else {
                    let i = int(v);
                    let fr = v - i as f64;
                    if i >= 0 {
                        let j = i.min(n);
                        t(j) + (t(j + 1) - t(j)) * fr
                    } else {
                        let j = (-i).min(n);
                        -(t(j) - (t(j + 1) - t(j)) * fr)
                    }
                };
                *yo = (tv * bk + xx * 0.0) as f32;
            } else {
                let v = xx * phn + hn;
                let i = if v.abs() >= 2147483648.0 { -2147483648 } else { int(v) };
                if !interp {
                    *yo = (t(i.clamp(0, n)) * bk + xx * 0.0) as f32;
                } else {
                    let fr = v - i as f64;
                    let i = i.clamp(-1, n);
                    *yo = ((t(i) + (t(i + 1) - t(i)) * fr) * bk + xx * 0.0) as f32;
                }
            }
        }
    }
}

/// The envelope follower.
#[derive(Clone, Copy, Default)]
struct Follower {
    level: f32,
    coef: [f32; 2],
    env: f32,
    peak: f32,
}

impl Follower {
    fn run(&mut self, x: &[f32], n: usize) {
        let mut env = self.env as f64;
        let (lvl, att, rel) = (self.level as f64, self.coef[0] as f64, self.coef[1] as f64);
        for i in 0..n {
            let m = x[2 * i].abs().max(x[2 * i + 1].abs());
            let v = m as f64 * lvl;
            let c = if v > env { att } else { rel };
            env = v + (env - v) * c;
            let mut st = env as f32;
            if st.to_bits() < K_TINY.to_bits() {
                st = 0.0;
                env = 0.0;
            }
            self.peak = self.peak.max(st);
        }
        self.env = env as f32;
    }
}

// ------------------------------------------------------------------------------ the engine

struct Engine {
    s: State,
    fs: i32,
    order: i32,
    factor: usize,
    fs_int: i32,
    k_rate: f64,
    max_step: f32,
    tick_n: i32,
    counter: i32,
    tau: f64,
    smooth_coef: f32,
    bpm: f32,
    playing: bool,
    song_beats: f64,
    master: f32,
    master_lfo: f32,
    foll: Follower,
    foll_mode: i32,
    mod_sm: [f32; 2],
    map_idx: [usize; 3],
    silence: i32,
    silence_init: i32,
    u: Vec<UnitRt>,
    list: Vec<usize>,
    active: Vec<(usize, usize)>,
    up: [HalfBand; 4],
    dn: [HalfBand; 4],
    dc_y: [f64; 2],
    dc_v: [f64; 2],
    dc_a: f32,
    dc_b: f32,
    bin: Vec<f32>,
    bout: Vec<f32>,
    bacc: Vec<f32>,
    b2: Vec<f32>,
    b3: Vec<f32>,
    b4: Vec<f32>,
}

impl Engine {
    fn new(s: State, fs: i32) -> Self {
        let m = 2 * MAX_FRAMES + 16;
        let mut e = Self {
            s,
            fs: fs.max(1),
            order: 0,
            factor: 1,
            fs_int: 44100,
            k_rate: 1.0,
            max_step: 0.005,
            tick_n: 64,
            counter: 0,
            tau: 0.0,
            smooth_coef: 0.968,
            bpm: 140.0,
            playing: false,
            song_beats: 0.0,
            master: 1.0,
            master_lfo: 1.0,
            foll: Follower { level: 1.0, ..Default::default() },
            foll_mode: 0,
            mod_sm: [0.0; 2],
            map_idx: [0; 3],
            silence: 0,
            silence_init: 8820,
            u: (0..UNITS).map(|_| UnitRt { q_exp: 1.0, k: 1.0, input: 1.0, ..Default::default() }).collect(),
            list: Vec::with_capacity(UNITS),
            active: Vec::with_capacity(UNITS * 8),
            up: [HalfBand::default(); 4],
            dn: [HalfBand::default(); 4],
            dc_y: [0.0; 2],
            dc_v: [0.0; 2],
            dc_a: 0.0,
            dc_b: 0.96,
            bin: vec![0.0; m],
            bout: vec![0.0; m],
            bacc: vec![0.0; m],
            b2: vec![0.0; m],
            b3: vec![0.0; m],
            b4: vec![0.0; m],
        };
        e.load();
        e
    }

    fn globals(&mut self) {
        self.master = curve11(self.s.g[0]);
        self.master_lfo = scurve11(self.s.g[1]);
        self.foll.level = curve11(self.s.g[2]);
        for un in self.u.iter_mut() {
            for a in un.art.iter_mut() {
                a.lfo_depth = self.master_lfo;
            }
        }
        for i in 0..UNITS {
            self.unit_params(i);
        }
    }

    fn unit_params(&mut self, i: usize) {
        let p = self.s.u[i].p;
        let solo = self.s.solo;
        let (master, master_lfo) = (self.master, self.master_lfo);
        let un = &mut self.u[i];
        un.art[2].env_depth = p[0] as f32 * 0.0078125;
        un.art[2].lfo_depth = un.art[2].env_depth * master_lfo;
        un.c0 = p[1] as f32 * 0.00390625;
        un.r0 = p[2] as f32 * 0.00390625;
        un.l = curve11(p[3]);
        un.b = curve11(p[4]);
        un.h = curve11(p[5]);
        un.ws_pre = p[6] as f32 * 0.0078125;
        un.ws_mix = p[7] as f32 * 0.0078125;
        un.input = scurve11(p[10]);
        un.pan = p[8] as f32 * 0.0078125;
        un.vol = if solo < 0 || solo == i as i32 { curve11(p[9]) * master } else { 0.0 };
        self.build_list();
    }

    fn build_list(&mut self) {
        self.list.clear();
        for i in 0..UNITS {
            self.u[i].next = 0.0;
            self.u[i].follow1 = false;
            if !self.s.u[i].enabled {
                continue;
            }
            self.list.push(i);
            if i > 0 && self.s.u[i - 1].enabled {
                self.u[i].next = scurve11(self.s.u[i - 1].p[11]);
            }
            self.u[i].follow1 = self.foll_mode == 2 && i == 0;
        }
    }

    fn unit_setup(&mut self, i: usize, reset_gains: bool) {
        let su = &self.s.u[i];
        let un = &mut self.u[i];
        un.kind = su.kind;
        un.mode = su.mode;
        un.flat = su.flat;
        un.n = su.mode - 1;
        let lime_q = if su.kind == 1 || su.kind == 2 { 0.1 } else { 1.0 };
        let mut bm = su.mode as f32;
        if un.n >= 0 {
            un.alt = un.n > 2;
            if un.alt {
                un.n -= 2;
            }
            un.n = un.n.min(2);
            un.q_exp = if su.kind == 11 { (1.0 / (un.n as f64 / 4.0 + 1.0)) as f32 } else { (1.0 / (un.n + 1) as f64) as f32 };
            if su.kind == 5 {
                bm = 1.0 / bm;
            }
            un.k = self.k_rate as f32;
            for k in 0..=un.n as usize {
                let stg = &mut un.st[k];
                stg.st = [0.0; 10];
                stg.mst = [0.0; 10];
                stg.rq.inc = 0.0;
            }
            for k in 1..=un.n as usize {
                un.st[k].q = lime_q;
            }
        }
        un.bw_mode = (bm as f64 * LN2_HALF) as f32;
        for stg in un.st.iter_mut() {
            stg.rf.prev = 0.5;
            stg.rq.prev = lime_q;
        }
        if reset_gains {
            for k in 0..4 {
                un.pr[k].prev = un.pm[k];
            }
            for g in un.gr.iter_mut() {
                g.prev = 0.0;
            }
            un.mix_ramp.prev = 0.0;
        }
    }

    fn ws_table(&mut self, i: usize) {
        let su = &self.s.u[i];
        let un = &mut self.u[i];
        un.ws_tab.clear();
        if !su.ws_on {
            return;
        }
        let mut c = Curve::build(&su.ws, if su.ws_bip != 0 { 0.5 } else { 0.0 }, true);
        c.scale = 1.0;
        let bip = (su.ws_bip != 0) as i64;
        un.ws_uni = bip != 0;
        let n = (bip + 1) * 0x4000 - 1;
        un.ws_n = n;
        un.ws_tab = vec![0; n as usize + 3];
        let mut v = vec![0.0f32; n as usize + 1];
        c.table(&mut v, ff(1.0 / n as f64) as f64);
        let full = ((bip + 1) * 0x8000 - 1) as f32;
        for k in 0..=n as usize {
            un.ws_tab[k + 1] = rnd((v[k] * full) as f64).clamp(-0x8000, 0x7fff) as i16;
        }
        un.ws_tab[0] = un.ws_tab[1];
        un.ws_tab[n as usize + 2] = un.ws_tab[n as usize + 1];
    }

    fn art_setup(&mut self, i: usize) {
        let pattern = (self.s.g[5] - 1) as usize;
        for a in 0..8 {
            let sa = &self.s.u[i].art[a];
            let ar = &mut self.u[i].art[a];
            ar.mode = matches!(a, 0 | 2 | 3) as i32;
            let off = ar.mode as f64 * 0.5;
            ar.base = sa.base;
            if a != 2 {
                ar.env_depth = sa.env_depth;
            }
            ar.pats = sa.pat.iter().map(|e| Curve::build(e, off, false)).collect();
            ar.pat = pattern;
            ar.env_on = ar.pats[pattern].on != 0;
            ar.lfo_env = Curve::build(&sa.lfo, 0.5, false);
            ar.lfo_on = ar.lfo_env.on != 0;
            ar.wave.build(sa.lfo_knobs[1], sa.lfo_knobs[2], sa.lfo_knobs[3], sa.lfo.flags & 4 != 0);
            ar.phase_offset = sa.lfo_knobs[4] as u32;
            for m in 0..3 {
                let c = Curve::build(&sa.maps[m], off, true);
                ar.maps[m] = if c.is_default() {
                    Vec::new()
                } else {
                    let mut t = vec![0.0; 1025];
                    c.table(&mut t, 0.0009765625f32 as f64);
                    t
                };
            }
        }
    }

    /// A new pattern number: every articulator switches to that envelope, repositioned.
    fn select_pattern(&mut self) {
        let pattern = (self.s.g[5] - 1) as usize;
        for un in self.u.iter_mut() {
            for ar in un.art.iter_mut() {
                ar.pat = pattern;
                ar.env_on = ar.pats[pattern].on != 0;
            }
        }
        self.time_scales();
        let keep = self.playing;
        if !self.s.sync_patterns {
            self.playing = false;
        }
        self.resync(false);
        self.playing = keep;
    }

    fn foll_setup(&mut self) {
        self.foll_mode = 0;
        if self.u.iter().any(|un| un.art.iter().any(|a| !a.maps[2].is_empty())) {
            self.foll_mode = 1 + self.s.use1;
        } else {
            self.map_idx[2] = 0;
            self.foll.env = 0.0;
            self.foll.peak = 0.0;
        }
        self.build_list();
    }

    fn foll_coefs(&mut self) {
        let per_ms = self.fs_int as f64 * 0.0125;
        for k in 0..2 {
            let x = self.s.g[3 + k] as f64 * 6.103515625e-05;
            let t = (ff(x) as f64 * 81f64.ln()).exp();
            let t = ff(t - 1.0) as f64 * per_ms;
            self.foll.coef[k] = if t > 0.0 { ff((0.01f64.ln() / t).exp()) } else { 0.0 };
        }
    }

    fn time_scales(&mut self) {
        let t = self.tau * 96.0 / 44100.0;
        let free_scale = t * 2.0;
        let tempo_scale = t * self.bpm as f64 / 60.0;
        for (ui, un) in self.u.iter_mut().enumerate() {
            for (ai, a) in un.art.iter_mut().enumerate() {
                for c in a.pats.iter_mut() {
                    c.scale = if c.flags & 1 != 0 { tempo_scale } else { free_scale };
                }
                a.lfo_env.scale = if a.lfo_env.flags & 1 != 0 { tempo_scale } else { free_scale };
                let x = self.s.u[ui].art[ai].lfo_knobs[0] as f64 * 1.52587890625e-05;
                let mut inc = ff((ff(x) as f64 * 10001f64.ln()).exp() - 1.0) as f64 * 6871947.6736 * a.lfo_env.scale;
                if 805306368.0 < inc {
                    inc = 805306368.0;
                }
                a.lfo_inc_pos = rnd(inc) as u32 as f64;
                a.lfo_inc = if a.lfo_env.flags & 8 != 0 { 0.0 } else { a.lfo_inc_pos };
            }
        }
    }

    fn rate_setup(&mut self) {
        self.order = self.s.os.clamp(0, 4);
        self.factor = 1 << self.order;
        self.fs_int = (self.fs * self.factor as i32).max(1);
        self.k_rate = 44100.0 / self.fs_int as f64;
        self.max_step = ff(ff(self.k_rate * 0.001) as f64) * 10.0;
        self.silence_init = rnd(self.fs_int as f64 / 5.0) as i32;
        let v = if self.s.hq > 0 { 8 } else { 64 };
        let t0 = (v * self.fs_int) as f64 / 44100.0;
        self.tick_n = (rnd(t0 / 4.0) * 4).max(4) as i32;
        self.tau = (self.tick_n * v) as f64 / (t0 * 96.0);
        self.smooth_coef = ff((0.01f64.ln() * self.tau / 96.0).exp());
        self.time_scales();
        self.foll_coefs();
        self.dc_a = ff(1.0070234999999998 / self.fs as f64);
        self.dc_b = 0.96;
        self.dc_y = [0.0; 2];
        self.dc_v = [0.0; 2];
        self.up = [HalfBand::default(); 4];
        self.dn = [HalfBand::default(); 4];
        for i in 0..UNITS {
            self.unit_setup(i, true);
        }
        self.resync(true);
    }

    fn load(&mut self) {
        self.foll_mode = 0;
        for i in 0..UNITS {
            self.u[i].index = i;
            self.ws_table(i);
            self.art_setup(i);
        }
        self.foll_setup();
        self.globals();
        for i in 0..UNITS {
            self.unit_setup(i, true);
        }
        self.rate_setup();
    }

    /// Every articulator restarted at the song position.
    fn resync(&mut self, full: bool) {
        if full {
            self.counter = 0;
        }
        let mut pos = 0.0;
        if self.playing {
            pos = (self.song_beats * 96.0 * self.fs_int as f64 * 240.0) / (self.bpm * 96.0 * 4.0) as f64;
        }
        pos = ((pos - self.tick_n as f64) + self.counter as f64) / self.tick_n as f64;
        self.active.clear();
        for (ui, un) in self.u.iter_mut().enumerate() {
            for (ai, a) in un.art.iter_mut().enumerate() {
                if a.idle() {
                    a.out = a.base;
                    continue;
                }
                self.active.push((ui, ai));
                if full {
                    let keep = a.out;
                    a.position(pos, true);
                    a.out = keep;
                } else {
                    let c = &a.pats[a.pat];
                    a.es.position(c, pos);
                }
            }
        }
    }

    fn control_tick(&mut self) {
        let target = [self.s.mod_x, self.s.mod_y];
        for k in 0..2 {
            let tg = target[k] as f32;
            self.mod_sm[k] = if !self.s.smooth { tg } else { tg + (self.mod_sm[k] - tg) * self.smooth_coef };
            self.map_idx[k] = rnd(self.mod_sm[k] as f64).clamp(0, 1024) as usize;
        }
        if self.foll_mode > 0 {
            self.map_idx[2] = rnd((self.foll.peak * 1024.0) as f64).clamp(0, 1024) as usize;
            self.foll.peak = 0.0;
        }
        for &(ui, ai) in &self.active {
            let a = &mut self.u[ui].art[ai];
            a.out = a.base;
            for m in 0..3 {
                if a.maps[m].is_empty() {
                    continue;
                }
                let mut v = a.maps[m][self.map_idx[m]];
                if m == 2 {
                    v *= a.env_depth;
                }
                if a.mode == 0 {
                    a.out *= v;
                } else {
                    a.out += v;
                }
            }
            a.tick();
        }
    }

    fn run_unit(&mut self, ui: usize, pos: usize, n: usize) {
        let max_step = self.max_step;
        let interp = self.s.ws_interp;
        let p3 = self.s.u[ui].p[3];
        let un = &mut self.u[ui];
        let inp = &self.bin[2 * pos..];
        let acc = &mut self.bacc[2 * pos..];
        let b = &mut self.b2[..];
        let (b3, b4) = (&mut self.b3[..], &mut self.b4[..]);
        // input: the previous unit × NEXT + own input × IN
        let mut have = false;
        if un.next.to_bits() != 0 {
            if un.next.to_bits() != 1.0f32.to_bits() {
                for v in b[..2 * n].iter_mut() {
                    *v *= un.next;
                }
            }
            have = true;
        }
        if un.input.to_bits() == 0 {
            if !have {
                b[..2 * n].fill(0.0);
            }
        } else if have {
            if un.input.to_bits() == 1.0f32.to_bits() {
                for i in 0..2 * n {
                    b[i] += inp[i];
                }
            } else {
                for i in 0..2 * n {
                    b[i] = inp[i] * un.input + b[i];
                }
            }
        } else if un.input.to_bits() == 1.0f32.to_bits() {
            b[..2 * n].copy_from_slice(&inp[..2 * n]);
        } else {
            for i in 0..2 * n {
                b[i] = inp[i] * un.input;
            }
        }

        un.cut = un.c0 + un.art[2].out;
        un.res = un.r0 + un.art[3].out;
        let ns = un.stages();
        match un.kind {
            0 => {
                let mut tg = [un.l * un.art[4].out, un.b * un.art[5].out, un.h * un.art[6].out];
                if un.n > 0 {
                    for g in tg.iter_mut() {
                        *g = if (g.to_bits() as i32) < 1 { 0.0 } else { powf32(*g, un.q_exp) };
                    }
                }
                un.coefs();
                for k in 0..3 {
                    un.gr[k].to(tg[k], max_step, n);
                }
                for stg in un.st[..ns].iter_mut() {
                    let f = stg.f;
                    stg.rf.to(f, max_step, n);
                    stg.f = stg.rf.start;
                }
                {
                    let s0 = &mut un.st[0];
                    let q = s0.q;
                    s0.rq.to(q, max_step, n);
                    s0.q = s0.rq.start;
                }
                if un.flat {
                    for i in 0..ns {
                        let k = un.k;
                        let stg = &mut un.st[i];
                        let mx = if stg.f <= stg.rf.prev { stg.rf.prev } else { stg.f };
                        stg.q = if i < 1 { (stg.q * k) / mx } else { k / mx };
                    }
                }
                for i in 0..ns {
                    let stg = &mut un.st[i];
                    let dq = if i == 0 { stg.rq.inc } else { 0.0 };
                    let df = stg.rf.inc;
                    svf(stg, b, b3, b4, n, df, dq);
                    gain_in_place(b, n, un.gr[0].start, un.gr[0].inc);
                    add_gained(b3, b, n, un.gr[1].start, un.gr[1].inc);
                    add_gained(b4, b, n, un.gr[2].start, un.gr[2].inc);
                }
            }
            1 | 2 => {
                un.coefs();
                let hp = un.kind == 2;
                for stg in un.st[..ns].iter_mut() {
                    let (f, q) = (stg.f, stg.q);
                    stg.rf.to(f, max_step, n);
                    stg.f = stg.rf.start;
                    stg.rq.to(q, max_step, n);
                    stg.q = stg.rq.start;
                    let (df, dq) = (stg.rf.inc, stg.rq.inc);
                    lime(stg, b, n, df, dq, hp);
                }
            }
            3..=10 => {
                if un.kind >= 8 {
                    let x = p3 as f64 * 0.015625;
                    let e = (ff(x) as f64 * 8f64.ln()).exp();
                    un.gain[0] = ff(ff(e - 1.0) as f64 * 0.125 + 0.125);
                }
                un.coefs();
                for stg in un.st[..ns].iter_mut() {
                    biquad(stg, b, n);
                }
            }
            11 => {
                un.gain[0] = p3 as f32 * 0.0078125;
                un.coefs();
                for stg in un.st[..ns].iter_mut() {
                    mango(stg, b, n);
                }
            }
            _ => {}
        }

        if !un.ws_tab.is_empty() {
            un.shaper(&b[..2 * n], &mut b3[..2 * n], interp);
            let m = (un.art[7].out * un.ws_mix).clamp(0.0, 1.0);
            un.mix_ramp.to(m, max_step, n);
            let (st, inc) = (un.mix_ramp.start, un.mix_ramp.inc);
            if inc.to_bits() == 0 {
                if st.to_bits() != 0 {
                    if st.to_bits() == 1.0f32.to_bits() {
                        b[..2 * n].copy_from_slice(&b3[..2 * n]);
                    } else {
                        let dry = 1.0 - st;
                        for i in 0..2 * n {
                            b[i] *= dry;
                        }
                        for i in 0..2 * n {
                            b[i] = b3[i] * st + b[i];
                        }
                    }
                }
            } else {
                ramp_mul(b, n, 1.0 - st, -inc);
                ramp_add_product(b3, b, n, st, inc);
            }
        }

        if un.follow1 {
            self.foll.run(b, n);
        }

        un.pm = pan_law(un.pan + un.art[0].out * 2.0, un.vol * un.art[1].out);
        let mut g = [0.0f32; 4];
        let mut inc = [0.0f32; 4];
        for k in 0..4 {
            un.pr[k].to(un.pm[k], max_step, n);
            g[k] = un.pr[k].start;
            inc[k] = un.pr[k].inc;
        }
        pan_mix(b, acc, n, g, inc);
    }

    /// n frames of interleaved stereo, x → y.
    fn block(&mut self, x: &[f32], y: &mut [f32], n: usize) {
        let ni = n * self.factor;
        let silent = x[..2 * n].iter().all(|v| (v.to_bits() << 1) <= (9.999999974752427e-07f32.to_bits() << 1));
        if !silent {
            self.silence = self.silence_init;
        } else {
            self.silence -= n as i32;
        }
        if self.order > 0 {
            if -(n as i32) < self.silence {
                let mut m = n;
                let order = self.order as usize;
                // up through bout / bin alternately, ending in bin
                for k in (0..order).rev() {
                    let stage = order - 1 - k;
                    let to_bin = (order - 1 - stage) % 2 == 0;
                    if stage == 0 {
                        let dst = if to_bin { &mut self.bin } else { &mut self.bout };
                        self.up[k].up(x, dst, m);
                    } else if to_bin {
                        self.up[k].up(&self.bout, &mut self.bin, m);
                    } else {
                        self.up[k].up(&self.bin, &mut self.bout, m);
                    }
                    m *= 2;
                }
            } else {
                self.bin[..2 * ni].fill(0.0);
            }
        } else {
            self.bin[..2 * n].copy_from_slice(&x[..2 * n]);
        }
        self.bacc[..2 * ni].fill(0.0);
        let (mut left, mut pos) = (ni, 0usize);
        while left > 0 {
            if self.counter < 1 {
                self.counter = self.tick_n;
                self.control_tick();
            }
            let seg = left.min(self.counter as usize);
            if self.foll_mode == 1 {
                let (foll, bin) = (&mut self.foll, &self.bin);
                foll.run(&bin[2 * pos..], seg);
            }
            for li in 0..self.list.len() {
                let ui = self.list[li];
                self.run_unit(ui, pos, seg);
            }
            self.counter -= seg as i32;
            left -= seg;
            pos += seg;
        }
        if self.order > 0 {
            let mut m = ni;
            for k in (0..self.order as usize).rev() {
                m /= 2;
                self.dn[k].down(&mut self.bacc, m);
            }
        }
        let res = &self.bacc;
        if self.s.center {
            let (a, bc) = (self.dc_a as f64, self.dc_b as f64);
            for c in 0..2 {
                let (mut yy, mut vv) = (self.dc_y[c], self.dc_v[c]);
                for i in 0..n {
                    let xx = res[2 * i + c] as f64;
                    vv += (xx - yy) * a;
                    yy += vv;
                    vv *= bc;
                    y[2 * i + c] = (xx - yy) as f32;
                }
                self.dc_v[c] = flush_d(vv);
                self.dc_y[c] = flush_d(yy);
            }
        } else {
            y[..2 * n].copy_from_slice(&res[..2 * n]);
        }
    }

    fn set_rate(&mut self, sr: i32) {
        self.fs = sr.max(1);
        self.rate_setup();
    }
    fn set_tempo(&mut self, bpm: f64) {
        self.bpm = bpm as f32;
        self.time_scales();
    }
    fn set_playing(&mut self, playing: bool, beats: f64) {
        self.playing = playing;
        self.song_beats = beats;
        self.resync(true);
    }
    fn jump(&mut self, beats: f64) {
        self.song_beats = beats;
        self.resync(true);
    }
}

// ------------------------------------------------------------------------------ parameters

const TYPES: &[&str] = &["SVF", "Low pass 2", "High pass 2", "Low pass", "Band pass", "Band stop", "High pass", "All pass", "Low shelf", "Peak", "High shelf", "Ladder"];
const MODES: &[&str] = &["Off", "x1", "x2", "x3", "Alt x2", "Alt x3"];

fn pct256(v: f32) -> String {
    format!("{:.0}%", v / 2.56)
}
fn pct128(v: f32) -> String {
    format!("{:.0}%", v / 1.28)
}
fn level_db(v: f32) -> String {
    format!("{:.1} dB", 20.0 * (curve11(v.round() as i32) as f64).max(1e-6).log10())
}
fn signed_db(v: f32) -> String {
    let g = scurve11(v.round() as i32);
    if g == 0.0 {
        return "-inf dB".into();
    }
    format!("{}{:.1} dB", if g < 0.0 { "-" } else { "" }, 20.0 * (g.abs() as f64).max(1e-6).log10())
}
fn pan(v: f32) -> String {
    super::pan_text(v, 128.0)
}

/// Unit fields, in parameter order: (name suffix, FL field or a setup slot, min, max, default, display).
#[derive(Clone, Copy)]
enum Field {
    On,
    Kind,
    Mode,
    P(usize),
}

const PER_UNIT: usize = 15;
const GLOBALS: usize = 12;
const COUNT: usize = GLOBALS + UNITS * PER_UNIT - 1;

const UNIT_FIELDS: [Field; PER_UNIT] = [Field::On, Field::Kind, Field::Mode, Field::P(1), Field::P(2), Field::P(0), Field::P(3), Field::P(4), Field::P(5), Field::P(6), Field::P(7), Field::P(8), Field::P(9), Field::P(10), Field::P(11)];

macro_rules! unit_names {
    ($u:literal) => {
        [
            concat!("U", $u, " on"),
            concat!("U", $u, " type"),
            concat!("U", $u, " mode"),
            concat!("U", $u, " cutoff"),
            concat!("U", $u, " resonance"),
            concat!("U", $u, " envelope"),
            concat!("U", $u, " low"),
            concat!("U", $u, " band"),
            concat!("U", $u, " high"),
            concat!("U", $u, " shaper pre amp"),
            concat!("U", $u, " shaper mix"),
            concat!("U", $u, " pan"),
            concat!("U", $u, " volume"),
            concat!("U", $u, " input"),
            concat!("U", $u, " to next"),
        ]
    };
}

const UNIT_NAMES: [[&str; PER_UNIT]; UNITS] = [unit_names!(1), unit_names!(2), unit_names!(3), unit_names!(4), unit_names!(5), unit_names!(6), unit_names!(7), unit_names!(8)];

static P: [ParamDesc; COUNT] = {
    let mut out = [toggle("", false); COUNT];
    out[0] = text("Level", 0.0, 160.0, 128.0, level_db);
    out[1] = text("LFO level", -128.0, 128.0, 128.0, |v| format!("{:.0}%", 100.0 * scurve11(v.round() as i32)));
    out[2] = text("Follower level", 0.0, 160.0, 128.0, level_db);
    out[3] = text("Follower attack", 0.0, 16384.0, 4096.0, |v| format!("{:.1} ms", 12.5 * (81f64.powf(v as f64 / 16384.0) - 1.0)));
    out[4] = text("Follower release", 0.0, 16384.0, 8192.0, |v| format!("{:.1} ms", 12.5 * (81f64.powf(v as f64 / 16384.0) - 1.0)));
    out[5] = text("Pattern", 1.0, 10.0, 1.0, |v| format!("Pattern {}", v as i32));
    out[6] = text("Mod X", 0.0, 1024.0, 512.0, |v| format!("{:.0}%", v / 10.24));
    out[7] = text("Mod Y", 0.0, 1024.0, 512.0, |v| format!("{:.0}%", v / 10.24));
    out[8] = choice("Oversampling", &["Off", "x2", "x4", "x8", "x16"], 1.0);
    out[9] = toggle("HQ envelopes", false);
    out[10] = toggle("Smooth", true);
    out[11] = toggle("Center", false);
    let mut u = 0;
    while u < UNITS {
        let n = &UNIT_NAMES[u];
        let mut f = 0;
        while f < PER_UNIT {
            let i = GLOBALS + u * PER_UNIT + f;
            if i >= COUNT {
                break;
            }
            out[i] = match UNIT_FIELDS[f] {
                Field::On => toggle(n[f], u == 0),
                Field::Kind => choice(n[f], TYPES, 0.0),
                Field::Mode => choice(n[f], MODES, 1.0),
                Field::P(0) => text(n[f], 0.0, 256.0, 0.0, pct256),
                Field::P(1) => text(n[f], 0.0, 256.0, 256.0, pct256),
                Field::P(2) => text(n[f], 0.0, 256.0, 0.0, pct256),
                Field::P(3) => text(n[f], 0.0, 128.0, 128.0, level_db),
                Field::P(4) | Field::P(5) => text(n[f], 0.0, 128.0, 0.0, level_db),
                Field::P(6) => text(n[f], 64.0, 192.0, 128.0, pct128),
                Field::P(7) => text(n[f], 0.0, 128.0, 128.0, pct128),
                Field::P(8) => text(n[f], -128.0, 128.0, 0.0, pan),
                Field::P(9) => text(n[f], 0.0, 160.0, 128.0, level_db),
                Field::P(10) => text(n[f], -160.0, 160.0, 128.0, signed_db),
                _ => text(n[f], -160.0, 160.0, 0.0, signed_db),
            };
            f += 1;
        }
        u += 1;
    }
    out
};

pub static SIEVE: Desc = Desc {
    id: "karvus.sieve",
    name: "Sieve",
    category: "Modulation",
    instrument: false,
    help: "Eight chainable filter units (state-variable, biquad, shelf and ladder types, single to triple strength) with a wave shaper, pan and volume each; their cutoff, resonance, gains, pan and volume follow pattern envelopes, LFOs, X / Y maps and an envelope follower. Also plays the matching effect of imported .flp projects, with their envelopes.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Sieve::new()),
};

/// The parameters of a state, in plain units.
fn params_of(s: &State) -> Vec<f32> {
    let mut p = vec![0.0f32; COUNT];
    for k in 0..6 {
        p[k] = s.g[k] as f32;
    }
    p[6] = s.mod_x as f32;
    p[7] = s.mod_y as f32;
    p[8] = s.os.clamp(0, 4) as f32;
    p[9] = (s.hq > 0) as i32 as f32;
    p[10] = s.smooth as i32 as f32;
    p[11] = s.center as i32 as f32;
    for u in 0..UNITS {
        for (f, field) in UNIT_FIELDS.iter().enumerate() {
            let i = GLOBALS + u * PER_UNIT + f;
            if i >= COUNT {
                break;
            }
            let su = &s.u[u];
            let v = match *field {
                Field::On => su.enabled as i32 as f32,
                Field::Kind => su.kind.clamp(0, 11) as f32,
                Field::Mode => su.mode.clamp(0, 5) as f32,
                Field::P(k) => su.p[k] as f32,
            };
            p[i] = v.clamp(P[i].min, P[i].max);
        }
    }
    p
}

/// The parameters of FL's saved state (None when it cannot be read).
pub fn lovephilter_params(d: &[u8]) -> Option<Vec<f32>> {
    parse(d).map(|s| params_of(&s))
}

// ------------------------------------------------------------------------------ the device

struct Sieve {
    engine: Box<Engine>,
    sr: i32,
    last: Vec<f32>,
    playing: bool,
    expected: f64,
    last_bpm: f64,
    io_in: Vec<f32>,
    io_out: Vec<f32>,
}

impl Sieve {
    fn new() -> Self {
        Self { engine: Box::new(Engine::new(State::fresh(), 44100)), sr: 44100, last: vec![f32::NAN; COUNT], playing: false, expected: 0.0, last_bpm: -1.0, io_in: vec![0.0; 2 * MAX_BLOCK], io_out: vec![0.0; 2 * MAX_BLOCK] }
    }

    /// A parameter moved (or a state was loaded): into the engine's state.
    fn apply(&mut self, i: usize, v: f32) {
        let e = &mut self.engine;
        let raw = v.round() as i32;
        match i {
            0..=2 => {
                e.s.g[i] = raw;
                e.globals();
            }
            3 | 4 => {
                e.s.g[i] = raw;
                e.foll_coefs();
            }
            5 => {
                let r = raw.clamp(1, 10);
                if e.s.g[5] != r {
                    e.s.g[5] = r;
                    e.select_pattern();
                }
            }
            6 => e.s.mod_x = raw,
            7 => e.s.mod_y = raw,
            8 | 9 => {
                let (os, hq) = if i == 8 { (raw, e.s.hq) } else { (e.s.os, raw) };
                if os != e.s.os || hq != e.s.hq {
                    e.s.os = os;
                    e.s.hq = hq;
                    e.rate_setup();
                }
            }
            10 => e.s.smooth = raw != 0,
            11 => e.s.center = raw != 0,
            _ => {
                let u = (i - GLOBALS) / PER_UNIT;
                match UNIT_FIELDS[(i - GLOBALS) % PER_UNIT] {
                    Field::On => {
                        if e.s.u[u].enabled != (raw != 0) {
                            e.s.u[u].enabled = raw != 0;
                            e.build_list();
                        }
                    }
                    Field::Kind => {
                        if e.s.u[u].kind != raw {
                            e.s.u[u].kind = raw;
                            e.unit_setup(u, false);
                        }
                    }
                    Field::Mode => {
                        if e.s.u[u].mode != raw {
                            e.s.u[u].mode = raw;
                            e.unit_setup(u, false);
                        }
                    }
                    Field::P(k) => {
                        e.s.u[u].p[k] = raw;
                        e.unit_params(u);
                    }
                }
            }
        }
    }
}

impl Dsp for Sieve {
    fn reset(&mut self, sr: f32) {
        self.sr = (sr.round() as i32).max(1);
        self.engine.set_rate(self.sr);
        self.playing = false;
        self.engine.playing = false;
    }

    fn load_data(&mut self, data: &[u8]) {
        let s = parse(data).unwrap_or_else(State::fresh);
        self.engine = Box::new(Engine::new(s, self.sr));
        self.last.fill(f32::NAN); // the parameters apply again
        self.playing = false;
        self.last_bpm = -1.0;
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        for i in 0..COUNT {
            let v = cx.p[i];
            if v.to_bits() != self.last[i].to_bits() {
                self.last[i] = v;
                self.apply(i, v);
            }
        }
        let t = cx.transport;
        if t.bpm > 0.0 && t.bpm != self.last_bpm {
            self.last_bpm = t.bpm;
            self.engine.set_tempo(t.bpm);
        }
        let [l, r] = output;
        let n = l.len().min(r.len());
        let mut pos = 0;
        while pos < n {
            let m = MAX_BLOCK.min(n - pos);
            let bpm = if t.bpm > 0.0 { t.bpm } else { 120.0 };
            let beats = t.beat + pos as f64 * bpm / 60.0 / self.sr as f64;
            if t.playing != self.playing {
                self.playing = t.playing;
                self.engine.set_playing(t.playing, beats);
            } else if t.playing && (beats - self.expected).abs() > 1.0 / 960.0 {
                self.engine.jump(beats);
            }
            self.expected = beats + m as f64 * bpm / 60.0 / self.sr as f64;
            for i in 0..m {
                self.io_in[2 * i] = input[0][pos + i];
                self.io_in[2 * i + 1] = input[1][pos + i];
            }
            self.engine.block(&self.io_in, &mut self.io_out, m);
            for i in 0..m {
                l[pos + i] = self.io_out[2 * i];
                r[pos + i] = self.io_out[2 * i + 1];
            }
            pos += m;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioBuf;

    fn render(set: &[(&str, f32)], data: Option<&[u8]>, input: &AudioBuf) -> AudioBuf {
        let mut p = crate::plugins::builtin::create("karvus.sieve", input.sample_rate as f64).unwrap();
        if let Some(d) = data {
            let st = crate::plugins::builtin::state_with_data(&p.save_state().unwrap(), d).unwrap();
            assert!(p.load_state(&st));
        }
        let sh = p.builtin_shared().unwrap();
        for (name, v) in set {
            let i = sh.desc.params.iter().position(|d| d.name == *name).unwrap_or_else(|| panic!("no param {name}"));
            sh.set(i, *v);
        }
        p.process(input, 0.0).unwrap()
    }

    use crate::plugins::builtin::tests::{rms, sine, tone_level};

    /// The fresh device passes a sine through its open low pass; a closed cutoff takes a
    /// 4 kHz sine down, every filter type stays finite, and units in a chain play.
    #[test]
    fn sieve_filters() {
        let s = sine(440.0, 1.0, 0.5, 48000);
        let out = render(&[], None, &s);
        let lv = tone_level(&out.channels[0], 440.0, 48000);
        assert!((lv - 0.5).abs() < 0.08, "open low pass: {lv}");
        let hi = sine(4000.0, 1.0, 0.5, 48000);
        let open = tone_level(&render(&[], None, &hi).channels[0], 4000.0, 48000);
        let shut = tone_level(&render(&[("U1 cutoff", 40.0)], None, &hi).channels[0], 4000.0, 48000);
        assert!(shut < open * 0.1, "closed cutoff {shut} vs open {open}");
        for t in 0..12 {
            for mode in [1.0, 3.0, 5.0] {
                let out = render(&[("U1 type", t as f32), ("U1 mode", mode), ("U1 cutoff", 160.0), ("U1 resonance", 128.0), ("U1 low", 64.0), ("U1 band", 64.0)], None, &s);
                for c in &out.channels {
                    assert!(c.iter().all(|x| x.is_finite()), "type {t} mode {mode}");
                }
                let r = rms(&out.channels[0][24000..]);
                assert!(r > 1e-5 && r < 4.0, "type {t} mode {mode}: rms {r}"); // (a triple high pass above 440 Hz leaves little)
            }
        }
        let out = render(&[("U2 on", 1.0), ("U2 pan", -128.0), ("U1 to next", 128.0), ("U1 volume", 0.0)], None, &s);
        let (l, r) = (rms(&out.channels[0][24000..]), rms(&out.channels[1][24000..]));
        assert!(l > 0.2 && r < 0.01, "unit 2 panned left: {l} {r}");
    }

    /// A stored zlib block, a fixed-code block and a dynamic block inflate.
    #[test]
    fn inflate_streams() {
        // zlib.compress(..., 9): a fixed-code block, then a dynamic-code block
        let z = [0x78, 0xda, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0x01, 0x68, 0x03, 0x08, 0xb1];
        assert_eq!(inflate(&z, 1000).unwrap(), b"hello hello hello hello");
        let dy = [
            0x78, 0xda, 0x25, 0x8c, 0xc9, 0x01, 0xc0, 0x40, 0x08, 0x02, 0x5b, 0xa1, 0x35, 0xae, 0xfe, 0x5b, 0x08, 0x66, 0xf5, 0xc5, 0x38, 0x48, 0x8a, 0x08, 0x4c, 0x82, 0x36, 0x23, 0x0e, 0x6c, 0xbc, 0x2d, 0x83, 0x4b,
            0x83, 0x3e, 0xac, 0xba, 0x94, 0x50, 0x3f, 0x59, 0x62, 0x4a, 0xd6, 0xc2, 0x80, 0xe6, 0xf4, 0xaf, 0x56, 0xba, 0x4a, 0x17, 0x67, 0x6a, 0x02, 0xe4, 0xd5, 0x73, 0xd7, 0xf7, 0x3e, 0x1f, 0x29, 0x87, 0x2b, 0x6a,
        ];
        assert_eq!(&inflate(&dy, 1000).unwrap()[..], &b"aaba d caa accadbaabaaaacacaead abaadbacaababeceabb eca accabbadeaaecb a abcaaeaaaacebbdbaceaeaca baec bcbabdaaaaabaaaad"[..]);
        let st = [0x78, 0x01, 0x01, 0x03, 0x00, 0xfc, 0xff, b'a', b'b', b'c'];
        assert_eq!(inflate(&st, 1000).unwrap(), b"abc");
        assert!(inflate(&[0x78, 0x01, 0x07], 1000).is_none());
    }

    /// An FL state (version word + stored zlib body) loads: its controls as parameters, and its
    /// articulator envelope (cutoff rising from closed) through the data block.
    #[test]
    fn sieve_state() {
        let body = state_body();
        let mut d = 12u32.to_le_bytes().to_vec();
        d.extend([0x78, 0x01]);
        for (k, chunk) in body.chunks(65535).enumerate() {
            let last = (k + 1) * 65535 >= body.len();
            d.push(last as u8);
            d.extend((chunk.len() as u16).to_le_bytes());
            d.extend((!(chunk.len() as u16)).to_le_bytes());
            d.extend(chunk);
        }
        let (id, p) = super::super::from_state("Fruity Love Philter", &d).unwrap();
        assert_eq!(id, "karvus.sieve");
        assert_eq!(&p[..8], &[100.0, 128.0, 128.0, 4096.0, 8192.0, 1.0, 512.0, 512.0]);
        assert_eq!(p[GLOBALS], 1.0, "unit 1 on");
        assert_eq!(p[GLOBALS + 3], 0.0, "unit 1 cutoff");
        assert_eq!(p[GLOBALS + PER_UNIT], 0.0, "unit 2 off");
        assert_eq!(super::super::data_from_state("Fruity Love Philter", &d), d);
        // the cutoff envelope (0 → 1 over its first second) opens the filter over time
        let s = sine(3000.0, 2.0, 0.5, 48000);
        let out = render(&p.iter().enumerate().map(|(i, v)| (P[i].name, *v)).collect::<Vec<_>>(), Some(&d), &s);
        let early = rms(&out.channels[0][2400..7200]);
        let late = rms(&out.channels[0][60000..90000]);
        assert!(late > early * 4.0, "envelope opens the cutoff: {early} → {late}");
    }

    fn env_rec(out: &mut Vec<u8>, pts: &[(f64, f64)], on: i32) {
        for v in [1i32, 3, pts.len() as i32] {
            out.extend(v.to_le_bytes());
        }
        for &(dt, y) in pts {
            out.extend(dt.to_le_bytes());
            out.extend(y.to_le_bytes());
            out.extend(0f32.to_le_bytes());
            out.extend([0u8; 4]);
        }
        for v in [0i32, on, -1, -1, -1] {
            out.extend(v.to_le_bytes());
        }
    }

    /// A version-12 body: level 100, unit 1 on (SVF x1, cutoff 0, envelope amount 256) whose
    /// cutoff articulator has a pattern-1 envelope 0 → 1 over 1 s.
    fn state_body() -> Vec<u8> {
        let mut b = Vec::new();
        for v in [100i32, 128, 128, 4096, 8192, 1] {
            b.extend(v.to_le_bytes());
        }
        let mut g2 = vec![0u8; 0x21];
        g2[0..4].copy_from_slice(&512i32.to_le_bytes());
        g2[4..8].copy_from_slice(&512i32.to_le_bytes());
        g2[16..20].copy_from_slice(&(-1i32).to_le_bytes());
        g2[24..28].copy_from_slice(&1i32.to_le_bytes());
        g2[28] = 1;
        g2[30] = 1;
        b.extend(g2);
        b.push(0);
        b.extend(0i32.to_le_bytes());
        b.push(0); // no name
        for u in 0..UNITS {
            let p = [256, 0, 0, 128, 0, 0, 128, 128, 0, 128, 128, 0];
            for v in p {
                b.extend((v as i32).to_le_bytes());
            }
            b.extend(1i32.to_le_bytes());
            b.extend(0i32.to_le_bytes());
            b.extend([0u8, (u == 0) as u8, 0]);
            env_rec(&mut b, &[], 0);
            b.push(0);
            for a in 0..8 {
                b.extend(0i32.to_le_bytes());
                let base = if matches!(a, 0 | 2 | 3) { 0.0f32 } else { 1.0 };
                b.extend(base.to_le_bytes());
                b.extend(1f32.to_le_bytes());
                b.extend(0.5f32.to_le_bytes());
                for k in 0..10 {
                    if a == 2 && k == 0 && u == 0 {
                        env_rec(&mut b, &[(0.0, 0.0), (1.0, 1.0)], 1);
                    } else {
                        env_rec(&mut b, &[], 0);
                    }
                    b.extend([0u8; 16]);
                }
                env_rec(&mut b, &[], 0);
                for v in [40000i32, 0, 0, 0, 0] {
                    b.extend(v.to_le_bytes());
                }
                for _ in 0..3 {
                    env_rec(&mut b, &[(0.0, if matches!(a, 0 | 2 | 3) { 0.5 } else { 1.0 })], 0);
                }
            }
        }
        b.push(0);
        b
    }
}
