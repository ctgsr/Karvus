// SPDX-License-Identifier: AGPL-3.0-or-later
//! Chimera: an additive, morphing synth compatible with FL Studio's Morphine. Ported from LYNX
//! SHARE (src/core/Morphine.cpp, MorphineBank.cpp and the noise of NativeDataSets.cpp,
//! AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild.
//!
//! The patch is Morphine's chunk tree ("SSLF" + Mor0 / MPR0: four generators of keyboard zones
//! holding spectral frames, the morph line, four breakpoint mod envelopes and the 12-slot
//! matrix, then the 40 global knobs). Per voice, in control blocks of int(0.0029·fs) samples:
//! the mod processor, the master ADSR, the four generators (zones, frame player, PWM) mixed
//! through the morph line into a bank of up to 128 coupled-form oscillators (Catmull-Rom
//! amplitude, updated every third block) and the noise layer with its filter; then overdrive,
//! chorus, delay, reverb, an 8-band EQ and the master gain. 32 voices, poly or mono with glide.
//!
//! The patch lives in the device's data block (an imported state); the 40 global knobs are the
//! device's parameters (the imported values become them). With no data the "Patch" control picks
//! one of LYNX's own spectral designs (MorphineBank.cpp, no FL data). FL's noise samples are not
//! read: a patch that names one plays LYNX's generated noise instead (white, brown or a hit,
//! from the name's words). Slide notes reach the keys as per-key pitch (TUNING events).

use crate::dsp::effects::{choice, int, lin, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};

const TWO_PI: f64 = 6.283185307179586;
const PARTIALS: usize = 128;
const VOICES: usize = 32;
const TINY_D: f64 = 9.999999717180685e-10;
const RENDER: usize = 512;

fn ff(x: f64) -> f64 {
    x as f32 as f64
}
fn flush(x: f64) -> f64 {
    if -TINY_D < x && x < TINY_D {
        0.0
    } else {
        x
    }
}
/// std::max / std::min (NaN in the first argument passes through).
fn cmax(a: f64, b: f64) -> f64 {
    if a < b {
        b
    } else {
        a
    }
}
fn cmin(a: f64, b: f64) -> f64 {
    if b < a {
        b
    } else {
        a
    }
}
fn clamp_d(x: f64, lo: f64, hi: f64) -> f64 {
    cmin(cmax(x, lo), hi)
}
fn cl01(x: f64) -> f64 {
    clamp_d(x, 0.0, 1.0)
}
/// Python's int() of a float: truncation, saturated, NaN = 0.
fn pyint(x: f64) -> i32 {
    x as i32
}
fn pymod(a: i64, b: i64) -> i64 {
    if b == 0 {
        return 0;
    }
    let mut r = a % b;
    if r != 0 && ((r < 0) != (b < 0)) {
        r += b;
    }
    r
}

// ------------------------------------------------------------------------------ the patch

#[derive(Clone)]
struct Frame {
    dur: i32,
    gain: f64,
    /// amplitude (cube root), pan offset, detune
    amp: [f32; PARTIALS],
    pan: [f32; PARTIALS],
    det: [f32; PARTIALS],
}

impl Default for Frame {
    fn default() -> Self {
        Self { dur: 1, gain: 0.0, amp: [0.0; PARTIALS], pan: [0.0; PARTIALS], det: [0.0; PARTIALS] }
    }
}

#[derive(Clone)]
struct ZoneOpts {
    o40: i32,
    o44: i32,
    loop_mode: i32,
    rel_loop: bool,
    tsync: bool,
    rate: f64,
    keytrk: f64,
    veltrk: f64,
    /// per-partial velocity sensitivity, per-partial gain
    arr60: [f32; PARTIALS],
    arr68: [f32; PARTIALS],
}

impl Default for ZoneOpts {
    fn default() -> Self {
        Self { o40: 0, o44: 0, loop_mode: 0, rel_loop: false, tsync: false, rate: 0.0, keytrk: 0.0, veltrk: 0.0, arr60: [0.0; PARTIALS], arr68: [0.0; PARTIALS] }
    }
}

#[derive(Clone, Default)]
struct Zone {
    key: i32,
    level: f64,
    frames: Vec<Frame>,
    opt: ZoneOpts,
}

#[derive(Clone, Default)]
struct Gen {
    zones: Vec<Zone>,
    pwm_rate: f64,
    pwm_mode: f64,
    pwm_phase: f64,
    detune_range: f64,
    pan_range: f64,
    pwm_free: bool,
}

#[derive(Clone, Default)]
struct MorphLine {
    /// X, Y, duration
    pts: Vec<[f64; 3]>,
    o40: i32,
    o44: i32,
    loop_mode: i32,
    o80: i32,
    tsync: bool,
    mix: [f64; 4],
    pan: [f64; 4],
    rate: f64,
    keytrk: f64,
    veltrk: f64,
    mute: [bool; 4],
}

#[derive(Clone, Default)]
struct Env {
    /// level, duration
    pts: Vec<[f64; 2]>,
    o40: i32,
    o44: i32,
    loop_mode: i32,
    rel_loop: bool,
    tsync: bool,
    o49: bool,
    velocity: f64,
    rate: f64,
    veltrk: f64,
    keytrk: f64,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    src: i32,
    dst: i32,
    amt: f64,
}

#[derive(Clone)]
struct Patch {
    gens: [Gen; 4],
    morph: MorphLine,
    envs: Vec<Env>,
    matrix: Vec<Slot>,
    a: [f64; 40],
    f6a8: f64,
    f6ac: f64,
    f6b0: f64,
    f6b4: f64,
    f6b8: f64,
    f6bc: f64,
    f6c0: f64,
    noise: String,
    #[allow(dead_code)]
    name: String,
}

impl Default for Patch {
    fn default() -> Self {
        Self { gens: Default::default(), morph: MorphLine::default(), envs: Vec::new(), matrix: Vec::new(), a: [0.0; 40], f6a8: 0.0, f6ac: 0.0, f6b0: 0.0, f6b4: 0.0, f6b8: 0.0, f6bc: 0.0, f6c0: 0.0, noise: String::new(), name: String::new() }
    }
}

struct Reader<'a> {
    d: &'a [u8],
}

impl Reader<'_> {
    fn need(&self, o: usize, k: usize) -> Option<()> {
        let n = self.d.len();
        if o > n || k > n - o {
            None
        } else {
            Some(())
        }
    }
    fn i32(&self, o: usize) -> Option<i32> {
        self.need(o, 4)?;
        Some(i32::from_le_bytes(self.d[o..o + 4].try_into().ok()?))
    }
    fn f32(&self, o: usize) -> Option<f64> {
        self.need(o, 4)?;
        Some(f32::from_le_bytes(self.d[o..o + 4].try_into().ok()?) as f64)
    }
    /// Chunk tags are stored reversed ("0roM" for Mor0).
    fn tag(&self, o: usize, t: &[u8; 4]) -> Option<()> {
        self.need(o, 4)?;
        (0..4).all(|i| self.d[o + i] == t[3 - i]).then_some(())
    }
    /// `size` bytes from o, zero-padded to `pad`.
    fn block(&self, o: usize, size: i32, pad: usize) -> Option<Vec<u8>> {
        if size < 0 {
            return None;
        }
        self.need(o, size as usize)?;
        let mut b = vec![0u8; (size as usize).max(pad)];
        b[..size as usize].copy_from_slice(&self.d[o..o + size as usize]);
        Some(b)
    }
}

fn at(o: usize, sz: i32) -> Option<usize> {
    (sz >= 0).then(|| o + sz as usize)
}
fn wi(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn wf(b: &[u8], o: usize) -> f64 {
    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as f64
}

fn mbp(r: &Reader, mut o: usize, n: i32, fr: &mut Frame) -> Option<()> {
    r.tag(o, b"MBP0")?;
    let e = at(o, n)?;
    o += 4;
    for which in 0..3 {
        let mut k = 0;
        while k < PARTIALS {
            if o >= e {
                return Some(());
            }
            r.need(o, 1)?;
            let m = r.d[o];
            o += 1;
            for b in 0..8 {
                if (m >> b) & 1 != 0 {
                    let v = r.f32(o)? as f32;
                    if k < PARTIALS {
                        match which {
                            0 => fr.amp[k] = v,
                            1 => fr.pan[k] = v,
                            _ => fr.det[k] = v,
                        }
                    }
                    o += 4;
                }
                k += 1;
            }
        }
    }
    Some(())
}

fn msp(r: &Reader, mut o: usize, n: i32, z: &mut Zone) -> Option<()> {
    r.tag(o, b"MSP0")?;
    let e = at(o, n)?;
    let cnt = r.i32(o + 4)?;
    o += 8;
    for _ in 0..cnt.max(0) {
        let mut fr = Frame { dur: r.i32(o)?.max(1), gain: cl01(r.f32(o + 4)?), ..Frame::default() };
        let sz = r.i32(o + 8)?;
        mbp(r, o + 12, sz, &mut fr)?;
        o = at(o + 12, sz)?;
        z.frames.push(fr);
    }
    let sz = r.i32(o)?;
    let opt = r.block(o, sz, 0x424)?;
    o = at(o, sz)?;
    if o != e {
        return None;
    }
    let so = &mut z.opt;
    so.o40 = wi(&opt, 4);
    so.o44 = wi(&opt, 8);
    so.rel_loop = wi(&opt, 12) != 0;
    so.loop_mode = wi(&opt, 16);
    so.rate = wf(&opt, 20);
    so.keytrk = wf(&opt, 24);
    so.veltrk = wf(&opt, 28);
    so.tsync = wi(&opt, 32) != 0;
    for k in 0..PARTIALS {
        so.arr60[k] = wf(&opt, 36 + 4 * k) as f32;
        so.arr68[k] = wf(&opt, 548 + 4 * k) as f32;
    }
    Some(())
}

fn mzh(r: &Reader, mut o: usize, n: i32, g: &mut Gen) -> Option<()> {
    r.tag(o, b"MZH0")?;
    let e = at(o, n)?;
    let cnt = r.i32(o + 4)?;
    o += 8;
    for _ in 0..cnt.max(0) {
        let mut z = Zone { key: r.i32(o)?.max(1), level: cl01(r.f32(o + 4)?), ..Zone::default() };
        let sz = r.i32(o + 8)?;
        msp(r, o + 12, sz, &mut z)?;
        o = at(o + 12, sz)?;
        g.zones.push(z);
    }
    (o == e).then_some(())
}

fn mvc(r: &Reader, mut o: usize, n: i32, g: &mut Gen) -> Option<()> {
    r.tag(o, b"MVC0")?;
    let e = at(o, n)?;
    let sz = r.i32(o + 4)?;
    mzh(r, o + 8, sz, g)?;
    o = at(o + 8, sz)?;
    let osz = r.i32(o)?;
    let opt = r.block(o, osz, 28)?;
    g.pwm_rate = wf(&opt, 4);
    g.pwm_mode = wi(&opt, 8) as f64 * 0.5;
    g.pwm_phase = wf(&opt, 12);
    g.pwm_free = wi(&opt, 16) != 0;
    g.detune_range = wf(&opt, 20);
    g.pan_range = wf(&opt, 24);
    o = at(o, osz)?;
    (o == e).then_some(())
}

fn mml(r: &Reader, mut o: usize, n: i32, ml: &mut MorphLine) -> Option<()> {
    r.tag(o, b"MML0")?;
    let e = at(o, n)?;
    let (cnt, step) = (r.i32(o + 4)?, r.i32(o + 8)?);
    o += 12;
    for _ in 0..cnt.max(0) {
        ml.pts.push([cl01(r.f32(o)?), cl01(r.f32(o + 4)?), r.i32(o + 8)?.max(1) as f64]);
        o = at(o, step)?;
    }
    let osz = r.i32(o)?;
    let raw = r.block(o, osz, 0x54)?;
    o = at(o, osz)?;
    if o != e {
        return None;
    }
    ml.o40 = wi(&raw, 4);
    ml.o44 = wi(&raw, 8);
    ml.loop_mode = wi(&raw, 12);
    ml.tsync = wi(&raw, 16) != 0;
    for k in 0..4 {
        ml.mix[k] = wf(&raw, 20 + 4 * k);
        ml.pan[k] = wf(&raw, 36 + 4 * k);
        ml.mute[k] = wi(&raw, 52 + 4 * k) != 0;
    }
    ml.rate = wf(&raw, 68);
    ml.keytrk = wf(&raw, 72);
    ml.veltrk = wf(&raw, 76);
    ml.o80 = wi(&raw, 80);
    Some(())
}

fn meg(r: &Reader, mut o: usize, n: i32, ev: &mut Env) -> Option<()> {
    r.tag(o, b"MEG0")?;
    let e = at(o, n)?;
    let (cnt, step) = (r.i32(o + 4)?, r.i32(o + 8)?);
    o += 12;
    for _ in 0..cnt.max(0) {
        ev.pts.push([cl01(r.f32(o)?), r.i32(o + 4)?.max(1) as f64]);
        o = at(o, step)?;
    }
    let osz = r.i32(o)?;
    let raw = r.block(o, osz, 0x2c)?;
    o = at(o, osz)?;
    if o != e {
        return None;
    }
    ev.o40 = wi(&raw, 4);
    ev.o44 = wi(&raw, 8);
    ev.rel_loop = wi(&raw, 12) != 0;
    ev.velocity = wf(&raw, 16);
    ev.loop_mode = wi(&raw, 20);
    ev.rate = wf(&raw, 24);
    ev.tsync = wi(&raw, 28) != 0;
    ev.veltrk = wf(&raw, 32);
    ev.keytrk = wf(&raw, 36);
    ev.o49 = wi(&raw, 40) != 0;
    Some(())
}

fn mmd(r: &Reader, mut o: usize, n: i32, p: &mut Patch) -> Option<()> {
    r.tag(o, b"MMD0")?;
    let e = at(o, n)?;
    let cnt = r.i32(o + 4)?;
    o += 8;
    for _ in 0..cnt.max(0) {
        let sz = r.i32(o)?;
        let mut ev = Env::default();
        meg(r, o + 4, sz, &mut ev)?;
        p.envs.push(ev);
        o = at(o + 4, sz)?;
    }
    let osz = r.i32(o)?;
    let raw = r.block(o, osz, 0x94)?;
    o = at(o, osz)?;
    if o != e {
        return None;
    }
    for k in 0..12 {
        p.matrix.push(Slot { src: wi(&raw, 4 + 4 * k), dst: wi(&raw, 52 + 4 * k), amt: wf(&raw, 100 + 4 * k) });
    }
    Some(())
}

/// Morphine's saved state ("SSLF" + the Mor0 tree), when the whole tree parses.
fn parse_state(blob: &[u8]) -> Option<Patch> {
    if blob.len() < 8 || &blob[..4] != b"SSLF" {
        return None;
    }
    let n = u32::from_le_bytes(blob[4..8].try_into().ok()?) as usize;
    if blob.len() - 8 < n {
        return None;
    }
    let r = Reader { d: &blob[8..8 + n] };
    r.tag(0, b"Mor0")?;
    r.tag(4, b"MPR0")?;
    let mut p = Patch::default();
    let mut o = 8;
    for g in p.gens.iter_mut() {
        let sz = r.i32(o)?;
        mvc(&r, o + 4, sz, g)?;
        o = at(o + 4, sz)?;
    }
    let sz = r.i32(o)?;
    mml(&r, o + 4, sz, &mut p.morph)?;
    o = at(o + 4, sz)?;
    let sz = r.i32(o)?;
    mmd(&r, o + 4, sz, &mut p)?;
    o = at(o + 4, sz)?;
    let bsz = r.i32(o)?;
    let g = r.block(o, bsz, 0x5c4)?;
    for k in 0..40 {
        p.a[k] = wf(&g, 4 + 4 * k);
    }
    p.f6a8 = wf(&g, 164);
    p.f6ac = wf(&g, 168);
    p.noise = g[172..172 + 1024].iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
    p.name = g[1200..1200 + 256].iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
    p.f6bc = wf(&g, 1456);
    p.f6b0 = wf(&g, 1460);
    p.f6b4 = wf(&g, 1464);
    p.f6b8 = wf(&g, 1468);
    p.f6c0 = wf(&g, 1472);
    Some(p)
}

// ------------------------------------------------------------------------------ noise

/// The noise layer: per channel, length + 4 zeros.
struct NoiseSample {
    data: [Vec<f32>; 2],
    ch: i32,
    len: i32,
    ls: i32,
    le: i32,
    sr: f64,
}

fn lower(name: &str) -> String {
    name.chars().map(|c| c.to_ascii_lowercase()).collect()
}

/// LYNX's hit noises at 44.1 kHz (NativeDataSets.cpp drumNoise): metal, clap, crushed or plain.
fn drum_noise(name: &str) -> Vec<f32> {
    let n = lower(name);
    let has = |w: &str| n.contains(w);
    const RATE: f64 = 44100.0;
    let pi = std::f64::consts::PI;
    let length = (0.8 * RATE) as usize;
    let mut x = vec![0.0f64; length];
    let mut seed: u32 = 0x1234567;
    let mut white = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed as i32 as f64 / 2147483648.0
    };
    if has("metal") {
        const HZ: [f64; 6] = [205.3, 304.4, 369.6, 522.7, 540.0, 800.0];
        let (mut last, mut y) = (0.0, 0.0);
        let a = (-2.0 * pi * 3000.0 / RATE).exp();
        for (i, xi) in x.iter_mut().enumerate() {
            let t = i as f64 / RATE;
            let mut v = 0.0;
            for f in HZ {
                v += if (t * f) % 1.0 < 0.5 { 1.0 } else { -1.0 };
            }
            y = a * (y + v - last);
            last = v;
            *xi = y * (-t / 0.12).exp();
        }
    } else if has("clap") {
        let (mut low, mut band) = (0.0, 0.0);
        let f = 2.0 * (pi * 1000.0 / RATE).sin();
        for (i, xi) in x.iter_mut().enumerate() {
            let t = i as f64 / RATE;
            let high = white() - low - band;
            band += f * high;
            low += f * band;
            let mut e: f64 = 0.0;
            for k in 0..3 {
                if t >= 0.01 * k as f64 {
                    e = e.max((-(t - 0.01 * k as f64) / 0.004).exp());
                }
            }
            if t >= 0.03 {
                e = e.max(0.8 * (-(t - 0.03) / 0.06).exp());
            }
            *xi = band * e;
        }
    } else if has("crush") || has("crunch") || has("bit") {
        let mut held = 0.0;
        for (i, xi) in x.iter_mut().enumerate() {
            if i % 12 == 0 {
                held = (white() * 8.0).round() / 8.0;
            }
            *xi = held * (-(i as f64) / RATE / 0.15).exp();
        }
    } else {
        for (i, xi) in x.iter_mut().enumerate() {
            *xi = white() * (-(i as f64) / RATE / 0.12).exp();
        }
    }
    let top = x.iter().fold(1.0e-9f64, |m, v| m.max(v.abs()));
    x.iter().map(|v| (v / top * 0.9) as f32).collect()
}

/// LYNX's noise layer of that name at 44.1 kHz (NativeDataSets.cpp noiseLayer): a word that
/// says a hit or a click gives a hit noise; "brown" or "low" brown noise; else two seconds of
/// white noise that loop.
fn noise_layer(name: &str) -> Vec<f32> {
    let n = lower(name);
    for w in ["hit", "click", "clap", "pop", "pluck", "metal", "bell", "conga", "castanet", "drop"] {
        if n.contains(w) {
            return drum_noise(name);
        }
    }
    let brown = n.contains("brown") || n.contains("low");
    let mut seed: u32 = 0x2468ace;
    let mut low = 0.0f64;
    (0..88200)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let white = seed as i32 as f64 / 2147483648.0;
            low += 0.02 * (white - low);
            (if brown { 5.0 * low } else { 0.5 * white }) as f32
        })
        .collect()
}

fn own_noise(name: &str) -> NoiseSample {
    let mut d = noise_layer(name);
    let len = d.len() as i32;
    d.extend([0.0; 4]);
    NoiseSample { data: [d, Vec::new()], ch: 1, len, ls: 0, le: len, sr: 44100.0 }
}

// ------------------------------------------------------------------------------ helpers

fn loopmap(mut p: f64, s: i32, e: i32, mode: i32) -> f64 {
    if mode == 0 {
        return p;
    }
    if e == s && p >= e as f64 {
        return e as f64;
    }
    let l = e as i64 - s as i64;
    match mode {
        1 => {
            if p > e as f64 {
                p -= (((p - s as f64) / l as f64) as i64 * l) as f64;
            }
            p
        }
        2 => {
            if p > e as f64 {
                let q = e as f64 - p;
                if q >= s as f64 {
                    return q;
                }
                let mut c = ((q - e as f64) as i64).abs();
                c -= if l != 0 { pymod(c, l) } else { 0 };
                return q + c as f64;
            }
            p
        }
        3 => {
            if p < e as f64 {
                return p;
            }
            let mut d = p - e as f64;
            let k = (d / l as f64) as i64;
            d -= (k * l) as f64;
            if k & 1 != 0 {
                s as f64 + d
            } else {
                e as f64 - d
            }
        }
        _ => p,
    }
}

/// A breakpoint list at `pos`: linear from value i to value i+1 over duration i (the last
/// element of a point); after the last point its value holds.
fn bp_eval<const W: usize>(pts: &[[f64; W]], vi: usize, mut pos: f64) -> f64 {
    let n = pts.len();
    if n == 0 {
        return 0.0;
    }
    let di = W - 1;
    let mut i = 0;
    while i < n && pos >= pts[i][di] {
        if i + 1 >= n {
            break;
        }
        pos -= pts[i][di];
        i += 1;
    }
    if i + 1 < n {
        let f = pos / pts[i][di];
        return ff(ff(pts[i][vi]) * (1.0 - f) + ff(pts[i + 1][vi]) * f);
    }
    ff(pts[i][vi])
}

fn rate2(rate: f64, kt: f64, vt: f64, key: i32, vel: f64) -> f64 {
    let kt2 = ff(ff(ff(kt - 0.5) + kt) - 0.5);
    let vt2 = ff(ff(ff(vt - 0.5) + vt) - 0.5);
    let e = kt2 * ff(key as f64 - 48.0) * (1.0 / 12.0) + (rate + vt2 * (vel - 0.5)) * 8.0 - 4.0;
    2f64.powf(e)
}

// ------------------------------------------------------------------------------ engine

/// What the voices read from the synth.
struct Globals {
    fs: f64,
    tempo: f64,
    cc: [f64; 128],
    bend: f64,
    chanpress: f64,
    level: f64,
    finetr: f64,
    bendrange: f64,
    velcurve: f64,
    glidet: f64,
    rdetscale: f64,
    transpose: i32,
    fine: i32,
    glidemode: i32,
    poly: i32,
    hostmax: i32,
    mono: bool,
    ptab: [f64; 128],
    lr_l: [f64; 128],
    lr_r: [f64; 128],
    has_ptab: [bool; 128],
    has_lr: [bool; 128],
    held: [i32; 128],
    rng: u32,
    lastnote: i32,
    age: i64,
    g_l: f64,
    g_r: f64,
    /// The 40 global knobs (FL's A[]), from the device's parameters.
    a: [f64; 40],
}

impl Globals {
    fn lr(&self, key: i32) -> (f64, f64) {
        let k = key as usize;
        if self.has_lr[k] {
            (self.lr_l[k], self.lr_r[k])
        } else {
            (0.0, 0.0)
        }
    }
    fn rand(&mut self) -> f64 {
        self.rng = self.rng.wrapping_mul(0x0bb3_8435).wrapping_add(0x3619_636b);
        ff(ff(self.rng as f64) * ff(2.3283064365386963e-10))
    }
    fn target(&self, ch: usize) -> f64 {
        let f2 = ff(ff(self.level * self.cc[7]) * 0.5);
        let f1 = clamp_d(ff(ff(ff(ff(self.cc[10] - 0.5) + self.cc[10]) - 0.5) + ff(0.5 + 0.5)), 0.0, 2.0);
        if ch == 0 {
            if f1 > 1.0 {
                ff(f2 * ff(2.0 - f1))
            } else {
                f2
            }
        } else if f1 < 1.0 {
            ff(f2 * f1)
        } else {
            f2
        }
    }
    fn nmax(&self) -> i32 {
        self.poly.min(self.hostmax).min(32)
    }
}

#[derive(Clone, Copy, Default)]
struct Eg {
    pos: f64,
    vs: f64,
    rel: bool,
    rl: bool,
}

/// Eg1…Eg4 and the 12-slot matrix.
#[derive(Clone, Copy)]
struct ModProc {
    dst: [f32; 48],
    eg: [Eg; 4],
    ev: [f64; 4],
    key: i32,
    vel: f64,
}

impl Default for ModProc {
    fn default() -> Self {
        Self { dst: [0.0; 48], eg: [Eg { vs: 1.0, ..Eg::default() }; 4], ev: [0.0; 4], key: 0, vel: 0.0 }
    }
}

impl ModProc {
    fn get(&self, k: usize) -> f64 {
        let v = self.dst[k] as f64;
        if v < -999.9000244140625 {
            0.0
        } else {
            v
        }
    }
    fn knob(&self, x: f64, k: usize) -> f64 {
        clamp_d(ff(self.get(k) + x), 0.0, 1.0)
    }
    fn note_on(&mut self, k: i32, v: f64, p: &Patch, g: &Globals) {
        self.key = k;
        self.vel = v;
        self.ev = [0.0; 4];
        let ne = p.envs.len().min(4);
        for i in 0..ne {
            let e = &mut self.eg[i];
            e.pos = 0.0;
            e.rel = false;
            e.rl = p.envs[i].rel_loop;
            e.vs = ff(1.0 - ff(1.0 - self.vel) * ff(p.envs[i].velocity));
        }
        self.matrix(p, g);
    }
    fn release(&mut self) {
        for e in self.eg.iter_mut() {
            e.rel = true;
        }
    }
    fn update(&mut self, b: f64, fs: f64, tempo: f64, p: &Patch, g: &Globals) {
        let ne = p.envs.len().min(4);
        for k in 0..ne {
            let e = &p.envs[k];
            let rate = self.knob(e.rate, 0x29 + 2 * k);
            let r = rate2(rate, e.keytrk, e.veltrk, self.key, self.vel);
            let mul = if e.tsync { tempo * 0.4166666666666667 } else { 100.0 };
            let d = (1.0 / fs) * mul * r * b;
            let mut amt = self.dst[0x28 + 2 * k] as f64;
            if amt < -999.9000244140625 {
                amt = 1.0;
            }
            let st = &mut self.eg[k];
            st.pos += d;
            let mut pp = st.pos;
            if !(st.rel && st.rl) {
                pp = loopmap(pp, e.o40, e.o44, e.loop_mode);
            }
            let mut v = bp_eval(&e.pts, 0, pp);
            if e.o49 {
                v = ff(v * 2.0 - 1.0);
            }
            self.ev[k] = ff(ff(v * st.vs) * ff(amt));
        }
        self.matrix(p, g);
    }
    fn matrix(&mut self, p: &Patch, g: &Globals) {
        self.dst = [-1000.0; 48];
        for s in &p.matrix {
            if s.src == 0 || s.dst == 0 {
                continue;
            }
            let d = if s.dst < 0 { s.dst + 48 } else { s.dst };
            if !(0..48).contains(&d) {
                continue;
            }
            let d = d as usize;
            let mut cur = self.dst[d] as f64;
            if cur < -999.9000244140625 {
                cur = 0.0;
                self.dst[d] = 0.0;
            }
            let v = match s.src {
                1 => ff(self.key as f64 * ff(0.008333333767950535)),
                2 => self.vel,
                3 => g.bend,
                4 => g.chanpress,
                5..=8 => self.ev[(s.src - 5) as usize],
                _ => g.cc[((s.src - 9) & 0x7f) as usize],
            };
            let x = clamp_d(ff(v * ff(ff(s.amt + s.amt) - 1.0)), -1.0, 1.0);
            self.dst[d] = ff(x + cur) as f32;
        }
    }
}

#[derive(Clone, Copy)]
struct Adsr {
    done: bool,
    last: f64,
    pos: f64,
    fs: f64,
    from: f64,
    ra: f64,
    rd: f64,
    s: f64,
    rr: f64,
    relfrom: f64,
    stage: i32,
}

impl Default for Adsr {
    fn default() -> Self {
        Self { done: false, last: 0.0, pos: 0.0, fs: 44100.0, from: 0.0, ra: 0.0, rd: 0.0, s: 0.0, rr: 0.0, relfrom: 0.0, stage: 3 }
    }
}

impl Adsr {
    fn start(&mut self, rate: f64, a: f64, d: f64, s: f64) {
        self.fs = rate;
        self.from = if self.done { 0.0 } else { self.last };
        let a = cmax(a, 0.001);
        let d = cmax(d, 0.001);
        self.ra = 1.0 / (a * self.fs);
        self.rd = 1.0 / (d * self.fs);
        self.s = s;
        self.done = false;
        self.stage = 0;
        self.pos = 0.0;
        self.rr = 1.0 / (0.001 * self.fs);
    }
    fn set_release(&mut self, r: f64) {
        if self.stage != 2 {
            self.rr = 1.0 / (cmax(r, 0.001) * self.fs);
        }
    }
    fn release(&mut self) {
        if self.stage != 2 {
            self.relfrom = self.last;
            self.stage = 2;
            self.pos = 0.0;
        }
    }
    fn curve(mut t: f64, a: f64, b: f64, c: f64) -> f64 {
        if c != 0.0 {
            t = 1.0 - 10f64.powf(t * c) * (1.0 - t);
        }
        (b - a) * t + a
    }
    fn step(&mut self, b: f64) -> f64 {
        let mut v = 0.0;
        if self.stage == 0 {
            self.pos += b * self.ra;
            if self.pos >= 1.0 {
                v = 1.0;
                self.stage = 1;
                self.pos = 0.0;
            } else {
                v = Self::curve(self.pos, self.from, 1.0, 0.0);
            }
        } else if self.stage == 1 {
            self.pos += b * self.rd;
            if self.pos >= 1.0 {
                if self.s == 0.0 {
                    self.stage = 2;
                    self.done = true;
                }
                v = self.s;
                self.pos = 1.0;
            } else {
                v = Self::curve(self.pos, 1.0, self.s, -2.0);
            }
        } else if self.stage == 2 {
            self.pos += b * self.rr;
            if self.pos >= 1.0 {
                self.done = true;
                v = 0.0;
                self.pos = 1.0;
            } else {
                v = Self::curve(self.pos, self.relfrom, 0.0, -2.0);
            }
        }
        self.last = v;
        if v < 0.0 {
            self.last = 0.0;
            return 0.0;
        }
        ff(v)
    }
}

#[derive(Clone, Copy)]
struct GenOut {
    amp: [f32; PARTIALS],
    pan: [f32; PARTIALS],
    rat: [f32; PARTIALS],
}

impl Default for GenOut {
    fn default() -> Self {
        Self { amp: [0.0; PARTIALS], pan: [0.0; PARTIALS], rat: [0.0; PARTIALS] }
    }
}

/// One generator of one voice.
#[derive(Clone, Copy)]
struct GenPlayer {
    fs: f64,
    tempo: f64,
    pwm_ph: [f64; PARTIALS],
    key: i32,
    mode: i32,
    vel: f64,
    l: f64,
    pos: f64,
    rel: bool,
    started: bool,
    /// the zone playing (index into the generator's zones)
    z: Option<usize>,
}

impl Default for GenPlayer {
    fn default() -> Self {
        Self { fs: 44100.0, tempo: 120.0, pwm_ph: [0.0; PARTIALS], key: 0, mode: 0, vel: 0.0, l: 0.0, pos: 0.0, rel: false, started: false, z: None }
    }
}

const RATE_IDX: [usize; 4] = [0xd, 0x11, 0x15, 0x19];
const DET_IDX: [usize; 4] = [0xf, 0x13, 0x17, 0x1b];
const PAN_IDX: [usize; 4] = [0x10, 0x14, 0x18, 0x1c];
const PWM_IDX: [usize; 4] = [0xe, 0x12, 0x16, 0x1a];

impl GenPlayer {
    fn note_on(&mut self, g: &Gen, k: i32, v: f64, first: bool) {
        self.key = k;
        self.vel = v;
        self.z = None;
        if !g.zones.is_empty() {
            let mut z = g.zones.len() - 1;
            let mut kk = k;
            for (i, zz) in g.zones.iter().enumerate() {
                let k2 = kk - zz.key;
                if k2 < 0 {
                    z = i;
                    break;
                }
                kk = k2;
            }
            self.z = Some(z);
        }
        let lv = self.z.map_or(0.0, |z| g.zones[z].level);
        self.l = if lv != 0.0 { ff(lv.abs().powf(0.3333333432674408f32 as f64).copysign(lv)) } else { 0.0 };
        self.pos = 0.0;
        self.rel = false;
        self.mode = pyint(ff(ff(g.pwm_mode + g.pwm_mode) + 0.5));
        if first && !g.pwm_free {
            self.pwm_reset(g);
        }
    }
    fn pwm_reset(&mut self, g: &Gen) {
        let ph = clamp_d(g.pwm_phase, 0.0, 1.0);
        for k in 0..PARTIALS {
            let x = (k + 1) as f64 * ph;
            self.pwm_ph[k] = if x >= 1.0 { x - x.trunc() } else { x };
        }
    }
    fn voice_reset(&mut self, g: &Gen) {
        if !g.pwm_free {
            self.pwm_reset(g);
        }
    }
    fn render(&mut self, b: f64, m: &ModProc, gi: usize, out: &mut GenOut, g: &Gen) {
        let Some(z) = self.z.map(|z| &g.zones[z]).filter(|z| !z.frames.is_empty()) else {
            out.amp = [0.0; PARTIALS];
            out.pan = [0.0; PARTIALS];
            for k in 0..PARTIALS {
                out.rat[k] = (k + 1) as f32;
            }
            return;
        };
        let so = &z.opt;
        let fr = &z.frames;
        let rate = m.knob(so.rate, RATE_IDX[gi]);
        let r = rate2(rate, so.keytrk, so.veltrk, self.key, self.vel);
        let step = if so.tsync { r * (self.tempo * 0.4166666666666667 / self.fs) } else { r * (100.0 / self.fs) };
        let mut pp = self.pos;
        if !(self.rel && so.rel_loop) {
            pp = loopmap(pp, so.o40, so.o44, so.loop_mode);
        }
        let mut i = 0;
        while i < fr.len() && pp >= fr[i].dur as f64 && i + 1 < fr.len() {
            pp -= fr[i].dur as f64;
            i += 1;
        }
        let a = &fr[i];
        let mut fb: Option<&Frame> = None;
        let (ga, gb, wa, wb);
        if i + 1 < fr.len() && !(pp >= a.dur as f64) {
            fb = Some(&fr[i + 1]);
            let f = pp / a.dur as f64;
            let w0 = 1.0 - f;
            ga = ff(a.gain * w0);
            gb = ff(fr[i + 1].gain * f);
            wa = ff(w0);
            wb = ff(f);
        } else {
            ga = ff(a.gain);
            gb = 0.0;
            wa = 1.0;
            wb = 0.0;
        }
        self.pos += b * step;
        let m8a0 = ff(self.l * ga) as f32;
        let m8a4 = ff(self.l * gb) as f32;
        let m898 = ff(self.l * wa) as f32;
        let m89c = ff(self.l * wb) as f32;
        let mut det = m.knob(g.detune_range, DET_IDX[gi]);
        det = ff(det * det);
        let mut pnr = m.knob(g.pan_range, PAN_IDX[gi]);
        pnr = ff(pnr * pnr);
        let vm1 = ff(self.vel - 1.0) as f32;
        let (fdet, fpnr) = (det as f32, pnr as f32);
        for k in 0..PARTIALS {
            let (vs, gk, hk) = (so.arr60[k], so.arr68[k], (k + 1) as f32);
            if let Some(bf) = fb {
                let mm = m8a4 * bf.amp[k] + m8a0 * a.amp[k];
                out.amp[k] = (vm1 * vs + 1.0) * mm * mm * mm * gk;
                out.pan[k] = fpnr * bf.pan[k] * m89c + fpnr * a.pan[k] * m898;
                out.rat[k] = (m89c * bf.det[k] + m898 * a.det[k]) * fdet + hk;
            } else {
                let mm = m8a0 * a.amp[k];
                out.amp[k] = (vm1 * vs + 1.0) * mm * mm * mm * gk;
                out.pan[k] = fpnr * a.pan[k] * m898;
                out.rat[k] = m898 * a.det[k] * fdet + hk;
            }
        }
        if self.mode == 1 || self.mode == 2 {
            let prate = m.knob(g.pwm_rate, PWM_IDX[gi]);
            let inc = ff(prate * 0.25) / self.fs;
            for k in 0..PARTIALS {
                let mut ph = out.rat[k] as f64 * inc * b + self.pwm_ph[k];
                if ph > 1.0 {
                    ph -= ph.trunc();
                }
                self.pwm_ph[k] = ph;
                let c = (ph * TWO_PI).cos();
                out.amp[k] *= (if self.mode == 2 { 1.0 - c } else { c }) as f32;
            }
        }
    }
}

/// The partial bank: up to 128 coupled-form oscillators.
#[derive(Clone, Copy)]
struct Resynth {
    idx: [i32; PARTIALS],
    ph: [f64; PARTIALS],
    n: usize,
    g_l: [f32; PARTIALS],
    g_r: [f32; PARTIALS],
    x: [f32; PARTIALS],
    y: [f32; PARTIALS],
    w: [f32; PARTIALS],
    dg_l: [f32; PARTIALS],
    dg_r: [f32; PARTIALS],
    dw: [f32; PARTIALS],
    q: [f32; 4],
    c: [f32; 4],
    t: f32,
    dt: f32,
    gain_l: f64,
    gain_r: f64,
}

impl Default for Resynth {
    fn default() -> Self {
        let z = [0.0f32; PARTIALS];
        Self { idx: [-1; PARTIALS], ph: [0.0; PARTIALS], n: 0, g_l: z, g_r: z, x: z, y: z, w: z, dg_l: z, dg_r: z, dw: z, q: [0.0; 4], c: [0.0; 4], t: 0.0, dt: 0.0, gain_l: 0.0, gain_r: 0.0 }
    }
}

impl Resynth {
    fn reset(&mut self) {
        self.idx = [-1; PARTIALS];
        self.ph = [0.0; PARTIALS];
        self.n = 0;
        self.q = [0.0; 4];
        self.c = [0.0; 4];
        self.t = 0.0;
        self.dt = 0.0;
        self.gain_l = 0.0;
        self.gain_r = 0.0;
    }
    fn set_amp(&mut self, a: f64, b: f64) {
        let (q0, q1, q2, q3) = (self.q[1], self.q[2], self.q[3], a as f32);
        self.q = [q0, q1, q2, q3];
        let c3 = ((q1 - q2) * 1.5) + ((q3 - q0) * 0.5);
        let c1 = (q2 - q0) * 0.5;
        let c2 = ((q0 - q1) + c1) - c3;
        self.c = [q1, c1, c2, c3];
        self.t = 0.0;
        self.dt = 1.0 / b as f32;
    }
    #[allow(clippy::too_many_arguments)]
    fn update(&mut self, amp: &[f32; PARTIALS], pan: &[f32; PARTIALS], rat: &[f32; PARTIALS], b: f64, f0: f64, panmod: f64, fs: f64) {
        let nyq = fs * 0.4535;
        let inv = 1.0 / fs;
        let invn = 1.0 / nyq;
        let mut a_l = [0.0f32; PARTIALS];
        let mut a_r = [0.0f32; PARTIALS];
        let mut wn = [0.0f32; PARTIALS];
        let mut old = [0.0f64; PARTIALS];
        for k in 0..PARTIALS {
            let mut f = cmax(rat[k] as f64 * f0, 1.0);
            let p = ((panmod as f32 + pan[k] + 1.0) * 0.5).clamp(0.0, 1.0);
            let mut r = (p * amp[k]) * self.gain_r as f32;
            let mut l = ((1.0 - p) * amp[k]) * self.gain_l as f32;
            if f > nyq {
                r = 0.0;
                l = 0.0;
            }
            f = cmin(f, nyq);
            wn[k] = (f * std::f64::consts::PI * inv).sin() as f32 * 2.0;
            let tap = ((1.0 - invn * f) * 0.6 + 0.4) as f32;
            a_l[k] = l * tap;
            a_r[k] = r * tap;
            old[k] = self.ph[k];
            let np = inv * f * b + self.ph[k];
            self.ph[k] = if np >= 1.0 { np - np.trunc() } else { np };
        }
        let in_b = 1.0f32 / b as f32;
        let mut new_idx = [-1i32; PARTIALS];
        let z = [0.0f32; PARTIALS];
        let (mut nl, mut nr, mut nx, mut ny, mut nw, mut ndl, mut ndr, mut ndw) = (z, z, z, z, z, z, z, z);
        let mut m = 0;
        for k in 0..PARTIALS {
            let o = self.idx[k];
            let (cl, cr) = if o >= 0 { (self.g_l[o as usize], self.g_r[o as usize]) } else { (0.0, 0.0) };
            let keep = a_l[k].abs() >= 1e-6 || a_r[k].abs() >= 1e-6 || cl.abs() >= 1e-6 || cr.abs() >= 1e-6;
            if !keep {
                new_idx[k] = -1;
                continue;
            }
            let (x, y, w0) = if o < 0 {
                let a2 = old[k] * TWO_PI;
                (a2.cos() as f32, a2.sin() as f32, wn[k])
            } else {
                let o = o as usize;
                (self.x[o], self.y[o], self.w[o])
            };
            let mut dl = (a_l[k] - cl) * in_b;
            let mut dr = (a_r[k] - cr) * in_b;
            let mut dww = (wn[k] - w0) * in_b;
            if dl.abs() < 1e-9 {
                dl = 0.0;
            }
            if dr.abs() < 1e-9 {
                dr = 0.0;
            }
            if dww.abs() < 1e-9 {
                dww = 0.0;
            }
            nl[m] = cl;
            nr[m] = cr;
            nx[m] = x;
            ny[m] = y;
            nw[m] = w0;
            ndl[m] = dl;
            ndr[m] = dr;
            ndw[m] = dww;
            new_idx[k] = m as i32;
            m += 1;
        }
        self.n = m;
        self.g_l[..m].copy_from_slice(&nl[..m]);
        self.g_r[..m].copy_from_slice(&nr[..m]);
        self.x[..m].copy_from_slice(&nx[..m]);
        self.y[..m].copy_from_slice(&ny[..m]);
        self.w[..m].copy_from_slice(&nw[..m]);
        self.dg_l[..m].copy_from_slice(&ndl[..m]);
        self.dg_r[..m].copy_from_slice(&ndr[..m]);
        self.dw[..m].copy_from_slice(&ndw[..m]);
        self.idx = new_idx;
    }
    fn render(&mut self, out_l: &mut [f32], out_r: &mut [f32]) {
        let [c0, c1, c2, c3] = self.c;
        let n = self.n;
        for i in 0..out_l.len() {
            let (mut s_l, mut s_r) = (0.0f32, 0.0f32);
            for k in 0..n {
                self.g_l[k] += self.dg_l[k];
                self.g_r[k] += self.dg_r[k];
                self.x[k] -= self.w[k] * self.y[k];
                self.y[k] += self.w[k] * self.x[k];
                self.w[k] += self.dw[k];
                s_l += self.g_l[k] * self.x[k];
                s_r += self.g_r[k] * self.x[k];
            }
            let t = self.t;
            let env = ((((t * c3) + c2) * t) + c1) * t + c0;
            self.t = t + self.dt;
            out_l[i] = s_l * env + out_l[i];
            out_r[i] = s_r * env + out_r[i];
        }
    }
}

// ------------------------------------------------------------------------------ effects

/// The tape delay line under the chorus and the delay. Its buffers are reserved in `alloc` and
/// never grow (the write list keeps to its capacity, as LYNX's).
#[derive(Default)]
struct TapeLine {
    n: i32,
    cap: usize,
    phase0: f64,
    minspeed: f64,
    target: f64,
    wet_t: f64,
    fb: f64,
    depth: f64,
    rate: f64,
    pos: f64,
    base: f64,
    wet: f64,
    ph: f64,
    rb_t: Vec<f64>,
    rb_v: Vec<f64>,
    wb_t: Vec<f64>,
    wb_v: Vec<f64>,
    rpre_t: [f64; 3],
    rpre_v: [f64; 3],
    wpre_t: [f64; 3],
    wpre_v: [f64; 3],
    ridx: i32,
    rcnt: i32,
}

impl TapeLine {
    /// Reserve for `size` (UI thread).
    fn alloc(&mut self, size: i32) {
        let n = size.max(4) as usize + 16;
        for v in [&mut self.rb_t, &mut self.rb_v, &mut self.wb_t, &mut self.wb_v] {
            *v = Vec::with_capacity(n + 1);
        }
    }
    fn init(&mut self, size: i32, phase: f64) {
        self.n = size.max(4);
        self.cap = self.n as usize + 16;
        self.phase0 = phase;
        self.minspeed = 1.0 / self.n as f64;
        self.target = 0.0;
        self.set_time(0.5);
        self.wet_t = 1.0;
        self.fb = 0.0;
        self.depth = 0.0;
        self.rate = 0.0;
        self.reset();
    }
    fn set_time(&mut self, t: f64) {
        let t = cmax(cmin(t, 0.99), 0.0);
        let mut d = 1.0 / self.n as f64;
        d = d + d;
        self.target = 1.0 / ((t * (1.0 - d) + d) * self.n as f64);
    }
    fn set_rate(&mut self, hz: f64, fs: f64) {
        self.rate = cmax(hz, 0.0) / fs;
    }
    fn set_depth(&mut self, v: f64) {
        self.depth = ff(clamp_d(v, 0.0, 1.0));
    }
    fn reset(&mut self) {
        self.pos = self.phase0;
        self.base = self.target;
        self.wet = 0.0;
        self.ph = 0.0;
        self.rb_t.clear();
        self.rb_v.clear();
        self.wb_t.clear();
        self.wb_v.clear();
        self.rpre_t = [0.0; 3];
        self.rpre_v = [0.0; 3];
        self.wpre_t = [0.0; 3];
        self.wpre_v = [0.0; 3];
        self.ridx = 0;
        self.rcnt = 0;
    }
    fn rt(&self, r: i32) -> f64 {
        let j = r - 1;
        if j < 0 {
            return if j >= -3 { self.rpre_t[(3 + j) as usize] } else { 0.0 };
        }
        self.rb_t.get(j as usize).copied().unwrap_or(0.0)
    }
    fn rv(&self, r: i32) -> f64 {
        let j = r - 1;
        if j < 0 {
            return if j >= -3 { self.rpre_v[(3 + j) as usize] } else { 0.0 };
        }
        self.rb_v.get(j as usize).copied().unwrap_or(0.0)
    }
    fn process(&mut self, x: f64) -> f64 {
        let x = flush(x);
        let mut p = self.ph;
        let tri = if p >= 0.5 { 1.0 - (((p - 0.5) + p) - 0.5) } else { p + p };
        p += self.rate;
        let s = cmax(((3.0 - (tri + tri)) * tri) * (self.depth * tri) + 1.0, 1.0);
        self.ph = if p >= 1.0 { p - (p as i64) as f64 } else { p };
        let mut y = 0.0;
        let cnt = self.rcnt;
        if cnt != 0 {
            loop {
                let r = self.ridx;
                if r >= cnt + 1 {
                    y = 0.0;
                    break;
                }
                let t1 = self.rt(r + 1);
                if self.pos > t1 {
                    self.ridx = r + 1;
                    continue;
                }
                let t0 = ff(self.rt(r));
                let t1f = ff(t1);
                let mut fr = 0.0;
                if t0 < t1f {
                    fr = (self.pos - t0) / ff(t1f - t0);
                }
                let (v0, v1) = (self.rv(r), self.rv(r + 1));
                y = flush(ff(ff(v1 - v0) * fr + v0));
                break;
            }
        }
        let sp = cmax(cmin(s * self.base, 0.2), self.minspeed);
        let w = ff(ff(y * self.fb) + x);
        let out = ff(y * self.wet);
        self.pos = sp + self.pos;
        if self.pos >= 1.0 {
            let n = self.rcnt;
            let all_t = |s: &Self, i: i32| if i < 3 { s.rpre_t[i as usize] } else if i - 3 < n && ((i - 3) as usize) < s.rb_t.len() { s.rb_t[(i - 3) as usize] } else { 0.0 };
            let all_v = |s: &Self, i: i32| if i < 3 { s.rpre_v[i as usize] } else if i - 3 < n && ((i - 3) as usize) < s.rb_v.len() { s.rb_v[(i - 3) as usize] } else { 0.0 };
            let mut nt = [0.0; 3];
            let mut nv = [0.0; 3];
            for i in 0..3 {
                nt[i] = all_t(self, n + i as i32) - 1.0;
                nv[i] = all_v(self, n + i as i32);
            }
            let wcnt = self.wb_t.len() as i32;
            self.wb_t.push(self.pos);
            self.wb_v.push(w);
            self.rcnt = wcnt;
            std::mem::swap(&mut self.rb_t, &mut self.wb_t);
            std::mem::swap(&mut self.rb_v, &mut self.wb_v);
            self.wb_t.clear();
            self.wb_v.clear();
            for i in 0..3 {
                self.wpre_t[i] = self.rpre_t[i];
                self.wpre_v[i] = self.rpre_v[i];
                self.rpre_t[i] = nt[i];
                self.rpre_v[i] = nv[i];
            }
            self.ridx = 0;
            self.pos -= 1.0;
        }
        if self.wb_t.len() < self.cap {
            self.wb_t.push(self.pos);
            self.wb_v.push(w);
        }
        self.wet = flush(ff(ff(self.wet_t - self.wet) * 0.01 + self.wet));
        self.base = (self.target - self.base) * 0.005 + self.base;
        out
    }
}

#[derive(Default)]
struct Overdrive {
    target: f64,
    d: f64,
}

impl Overdrive {
    fn set(&mut self, p: f64) {
        self.target = ff(ff(ff(p * p) * p) * 16.0);
    }
    fn shape(x: f64, d: f64) -> f64 {
        if x >= 0.0 {
            return ff(1.0 - ff(ff(10f64.powf(ff(-ff(d * x)))) * ff(1.0 - x)));
        }
        ff(ff(ff(10f64.powf(ff(d * x))) * ff(x + 1.0)) - 1.0)
    }
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        for i in 0..l.len() {
            let dd = ff(ff(self.target - self.d) * 0.01 + self.d);
            self.d = dd;
            if -TINY_D < dd && dd < TINY_D {
                self.d = 0.0;
                continue;
            }
            if dd > 0.01 {
                let (xl, xr) = (flush(l[i] as f64), flush(r[i] as f64));
                let mut q = ff(1.0 - ff(dd * 0.0625));
                q = ff(q * q);
                q = ff(q * q);
                q = ff(q * q);
                let g = ff(q * 0.7 + 0.3);
                l[i] = ff(g * Self::shape(xl, dd)) as f32;
                r[i] = ff(g * Self::shape(xr, dd)) as f32;
            }
        }
    }
}

#[derive(Default)]
struct Chorus {
    on: bool,
    fs: f64,
    l18: TapeLine,
    l20: TapeLine,
    l28: TapeLine,
}

impl Chorus {
    fn sizes(fs: f64) -> [i32; 3] {
        let base = fs * 0.019999999552965164;
        [(base * 1.1) as i32, (base * 0.854) as i32, base as i32]
    }
    fn alloc(&mut self, fs: f64) {
        let s = Self::sizes(fs);
        self.l18.alloc(s[0]);
        self.l20.alloc(s[1]);
        self.l28.alloc(s[2]);
    }
    fn init(&mut self, rate: f64) {
        self.fs = rate;
        let s = Self::sizes(rate);
        self.l18.init(s[0], 0.0);
        self.l20.init(s[1], 0.467);
        self.l28.init(s[2], 0.778);
    }
    fn set(&mut self, depth: f64, wet: f64, rate: f64, onv: f64, rate_change: bool) {
        let d = ff(ff(depth * depth) * depth);
        let mut w = -ff(wet * wet);
        if rate_change {
            w = -ff(w * w);
        }
        for l in [&mut self.l18, &mut self.l20, &mut self.l28] {
            l.set_depth(d);
            l.wet_t = ff(w);
        }
        let hz = rate * 5.0 + 0.1;
        self.l18.set_rate(hz * 0.896, self.fs);
        self.l20.set_rate(hz, self.fs);
        self.l28.set_rate(hz * 0.689, self.fs);
        self.on = onv != 0.0;
    }
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.on {
            return;
        }
        for i in 0..l.len() {
            let x = ff(l[i] as f64 + r[i] as f64);
            let a = self.l18.process(x);
            let b = self.l28.process(x);
            let c = self.l20.process(x);
            l[i] = ff(ff(c + a) + l[i] as f64) as f32;
            r[i] = ff(ff(c + b) + r[i] as f64) as f32;
        }
    }
}

#[derive(Default)]
struct Delay {
    on: bool,
    fs: f64,
    l: TapeLine,
    r: TapeLine,
}

impl Delay {
    fn alloc(&mut self, fs: f64) {
        let n = (fs + fs) as i32;
        self.l.alloc(n);
        self.r.alloc(n);
    }
    fn init(&mut self, rate: f64) {
        self.fs = rate;
        let n = (rate + rate) as i32;
        self.l.init(n, 0.0);
        self.r.init(n, 0.7);
        self.l.set_rate(1.0, rate);
        self.r.set_rate(0.876, rate);
    }
    fn set(&mut self, time: f64, stereo: f64, modu: f64, fb: f64, wet: f64, onv: f64) {
        let mut t = ff(time) * 0.95 + 0.05;
        t = t * t * 0.5;
        let d = (ff(stereo) - 0.5) * t;
        let a = clamp_d(d + t, 0.05, 1.0);
        let b = clamp_d(t - d, 0.05, 1.0);
        self.l.set_time(a);
        self.r.set_time(b);
        let m = ff(ff(modu * modu) * 0.02);
        self.l.set_depth(m);
        self.r.set_depth(m);
        let f = ff(fb * 0.84);
        self.l.fb = f;
        self.r.fb = f;
        let w = ff(wet * wet);
        self.l.wet_t = w;
        self.r.wet_t = w;
        self.on = onv != 0.0;
        self.l.reset();
        self.r.reset();
    }
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.on {
            return;
        }
        for i in 0..l.len() {
            l[i] = ff(self.l.process(l[i] as f64) + l[i] as f64) as f32;
            r[i] = ff(self.r.process(r[i] as f64) + r[i] as f64) as f32;
        }
    }
}

#[derive(Default)]
struct ReverbChannel {
    combs: [Vec<f32>; 8],
    aps: [Vec<f32>; 4],
    ci: [usize; 8],
    ai: [usize; 4],
    cs: [f64; 8],
    c0: f64,
    c1: f64,
    c2: f64,
    h: [f64; 4],
}

const COMB_N: [[i32; 8]; 2] = [[1016, 1288, 1177, 1456, 1322, 1591, 1457, 1717], [1216, 1088, 1377, 1256, 1522, 1391, 1657, 1517]];
const AP_N: [[i32; 4]; 2] = [[249, 210, 198, 145], [244, 220, 178, 155]];

impl ReverbChannel {
    /// Clear the lines (sized for `fs`: they only allocate when the rate changed).
    fn init(&mut self, fs: f64, ch: usize) {
        let k = fs * 2.4943310657596373e-05;
        for i in 0..8 {
            let n = ((k * COMB_N[ch][i] as f64) as i32).max(1) as usize;
            self.combs[i].clear();
            self.combs[i].resize(n, 0.0);
            self.ci[i] = 0;
            self.cs[i] = 0.0;
        }
        for i in 0..4 {
            let n = ((k * AP_N[ch][i] as f64) as i32).max(1) as usize;
            self.aps[i].clear();
            self.aps[i].resize(n, 0.0);
            self.ai[i] = 0;
        }
        // the 50 Hz high-pass (Q = 1); the coefficients the plugin uses at the common rates
        let w = ff(50.0 * TWO_PI / fs);
        let (sn, cn) = (ff(w.sin()), ff(w.cos()));
        let q = 1.0;
        let inv = ff(1.0 / ff(sn + q));
        self.c0 = flush(ff(ff(cn + 1.0) / ff(ff(sn / q) + 2.0)));
        self.c1 = flush(ff(ff(ff(cn * inv) * q) * -2.0));
        self.c2 = flush(ff(ff(q - sn) * inv));
        let set = |c: [f64; 3]| [ff(c[0]), ff(c[1]), ff(c[2])];
        let known = if fs == 44100.0 {
            Some(set([0.996438086, -1.98580277, 0.985853314]))
        } else if fs == 48000.0 {
            Some(set([0.996727586, -1.98695254, 0.98699522]))
        } else if fs == 88200.0 {
            Some(set([0.998218954, -1.99288881, 0.992901504]))
        } else if fs == 96000.0 {
            Some(set([0.998363674, -1.99346542, 0.993476331]))
        } else {
            None
        };
        if let Some([a, b, c]) = known {
            self.c0 = a;
            self.c1 = b;
            self.c2 = c;
        }
        self.h = [0.0; 4];
    }
    fn hp(&mut self, x: f64) -> f64 {
        let x = flush(x);
        let (x1, x2, y1, y2) = (self.h[1], self.h[0], self.h[3], self.h[2]);
        let y = flush(ff(ff(ff(ff(ff(ff(x - ff(x1 + x1)) + x2) * self.c0) - ff(y1 * self.c1))) - ff(self.c2 * y2)));
        self.h = [x1, x, y1, y];
        y
    }
    fn process(&mut self, buf: &mut [f32], mix: f64, fb: f64, damp: f64) {
        for v in buf.iter_mut() {
            let x = self.hp(*v as f64);
            let mut acc = 0.0;
            for k in 0..8 {
                let b = &mut self.combs[k];
                let j = self.ci[k];
                let mut s = ff(ff(ff(b[j] as f64 - self.cs[k]) * damp) + self.cs[k]);
                if -TINY_D < s && s < TINY_D {
                    s = 0.0;
                }
                self.cs[k] = s;
                b[j] = ff(ff(s * fb) + x) as f32;
                self.ci[k] = if j + 1 < b.len() { j + 1 } else { 0 };
                acc = if k == 0 { s } else { ff(acc + s) };
            }
            let mut y = acc;
            for k in 0..4 {
                let b = &mut self.aps[k];
                let j = self.ai[k];
                let mut v2 = b[j] as f64;
                if -TINY_D < v2 && v2 < TINY_D {
                    v2 = 0.0;
                }
                b[j] = ff(ff(v2 * 0.5) + y) as f32;
                self.ai[k] = if j + 1 < b.len() { j + 1 } else { 0 };
                y = ff(v2 - y);
            }
            *v = ff(ff(y * mix) + *v as f64) as f32;
        }
    }
}

#[derive(Default)]
struct Reverb {
    on: bool,
    fs: f64,
    mix: f64,
    fb: f64,
    damp: f64,
    l: ReverbChannel,
    r: ReverbChannel,
}

impl Reverb {
    fn init(&mut self, rate: f64) {
        self.fs = rate;
        self.mix = 0.5;
        self.fb = ff(-0.9);
        self.damp = 1.0;
        self.l.init(rate, 0);
        self.r.init(rate, 1);
    }
    fn set_live(&mut self, decay: f64, size: f64, mx: f64, onv: f64) {
        self.fb = ff(ff((decay as f32 as f64).powf(0.25f32 as f64)) * 0.67 + 0.3);
        let s = ff(ff((size as f32 as f64).powf(0.25f32 as f64)) * 0.8 + 0.2);
        self.damp = if s > 1.0 { 1.0 } else { s };
        let m = clamp_d(mx, 0.0, 1.0);
        self.mix = ff(ff(ff(m * m) * m) * 0.2);
        self.on = onv != 0.0;
    }
    fn set(&mut self, decay: f64, size: f64, mx: f64, onv: f64) {
        self.set_live(decay, size, mx, onv);
        self.l.init(self.fs, 0);
        self.r.init(self.fs, 1);
    }
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.on {
            return;
        }
        self.l.process(l, self.mix, self.fb, self.damp);
        self.r.process(r, self.mix, self.fb, self.damp);
    }
}

#[derive(Clone, Copy, Default)]
struct EqBand {
    typ: i32,
    freq: f64,
    bw: f64,
    fs: f64,
    gain: f64,
    c: [f64; 5],
    s: [f64; 4],
}

impl EqBand {
    fn calc(&mut self) {
        let a = ff(10f64.powf(ff(ff(self.gain) * ff(0.05000000074505806))));
        let w = clamp_d(ff((ff(self.freq) * 6.283185) / ff(self.fs)), 0.0, 3.0);
        let sn = ff(w.sin());
        let sh = if sn != 0.0 { ff(((self.bw * 0.3465736 * w) / sn).sinh() * 2.0) } else { 0.0 };
        let al = ff(ff(sn * sh) * 0.5);
        let s_a = ff(ff(a.sqrt()) * sh);
        let cs = ff(w.cos());
        let (b0, b1, b2, a0, a1, a2);
        if self.typ == 1 {
            b0 = ff(ff(al * a) + 1.0);
            a0 = ff(ff(al / a) + 1.0);
            b1 = ff(cs * -2.0);
            a1 = b1;
            a2 = ff(1.0 - ff(al / a));
            b2 = ff(1.0 - ff(al * a));
        } else if self.typ == 0 {
            let t = ff(sn * s_a);
            let am = ff(a - 1.0);
            let ap = ff(a + 1.0);
            let m = ff(am * cs);
            let x2 = ff(ap - m);
            let x5 = ff(m + ap);
            a0 = ff(t + x5);
            b0 = ff(ff(x2 + t) * a);
            b2 = ff(ff(x2 - t) * a);
            b1 = ff(ff(a + a) * ff(am - ff(ap * cs)));
            a1 = ff(ff(am * -2.0) - ff(ff(ap * cs) + ff(ap * cs)));
            a2 = ff(x5 - t);
        } else {
            let t = ff(sn * s_a);
            let am = ff(a - 1.0);
            let ap = ff(a + 1.0);
            let x3 = ff(ff(am * cs) + ap);
            let x5 = ff(ap - ff(am * cs));
            a0 = ff(x5 + t);
            b0 = ff(ff(t + x3) * a);
            b2 = ff(ff(x3 - t) * a);
            b1 = ff(ff(ff(ff(ap * cs) + am) * a) * -2.0);
            a1 = ff(ff(am - ff(ap * cs)) + ff(am - ff(ap * cs)));
            a2 = ff(x5 - t);
        }
        let k = ff(1.0 / a0);
        let v = [b0, b1, b2, a1, a2];
        for i in 0..5 {
            self.c[i] = flush(ff(k * v[i]));
        }
    }
    fn process(&mut self, buf: &mut [f32]) {
        let [b0, b1, b2, a1, a2] = self.c;
        let [mut x1, mut x2, mut y1, mut y2] = self.s;
        for v in buf.iter_mut() {
            let x = flush(*v as f64);
            let mut y = ff(ff(ff(ff(ff(x1 * b1) + ff(x * b0)) + ff(b2 * x2)) - ff(a1 * y1)) - ff(a2 * y2));
            if -TINY_D < y && y < TINY_D {
                y = 0.0;
            }
            x2 = x1;
            y2 = y1;
            x1 = x;
            y1 = y;
            *v = y as f32;
        }
        self.s = [x1, x2, y1, y2];
    }
}

#[derive(Default)]
struct Eq {
    on: bool,
    bl: [EqBand; 8],
    br: [EqBand; 8],
}

impl Eq {
    fn init(&mut self, fs: f64) {
        for k in 0..8 {
            for b in [&mut self.bl[k], &mut self.br[k]] {
                b.typ = if k == 0 { 0 } else if k == 7 { 2 } else { 1 };
                b.freq = ff(250.0 * 2f64.powi(k as i32 - 2));
                b.bw = 1.0;
                b.fs = fs;
                b.gain = 0.0;
                b.s = [0.0; 4];
                b.calc();
            }
        }
    }
    fn set(&mut self, bands: &[f64], onv: f64) {
        for k in 0..8 {
            let d = ((ff(bands[k]) - 0.5) + ff(bands[k])) - 0.5;
            let g = ff((d * d).copysign(d) * 12.0);
            for b in [&mut self.bl[k], &mut self.br[k]] {
                b.gain = g;
                b.calc();
            }
        }
        self.on = onv != 0.0;
    }
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        if !self.on {
            return;
        }
        for k in 0..8 {
            self.bl[k].process(l);
            self.br[k].process(r);
        }
    }
}

/// Overdrive, chorus, delay, reverb, EQ.
#[derive(Default)]
struct FxHost {
    od: Overdrive,
    ch: Chorus,
    dl: Delay,
    rv: Reverb,
    eq: Eq,
}

impl FxHost {
    fn alloc(&mut self, fs: f64) {
        self.ch.alloc(fs);
        self.dl.alloc(fs);
        self.rv.init(fs);
    }
    fn init(&mut self, a: &[f64; 40], fs: f64) {
        self.ch.init(fs);
        self.dl.init(fs);
        self.rv.init(fs);
        self.eq.init(fs);
        self.od = Overdrive::default();
        self.od.set(a[7]);
        self.ch.set(a[13], a[14], a[15], a[16], false);
        self.dl.set(a[17], a[18], a[19], a[20], a[21], a[22]);
        self.rv.set(a[23], a[24], a[25], a[26]);
        self.eq.set(&a[27..35], a[35]);
    }
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        self.od.process(l, r);
        self.ch.process(l, r);
        self.dl.process(l, r);
        self.rv.process(l, r);
        self.eq.process(l, r);
    }
}

#[derive(Clone, Copy)]
struct Voice {
    fs: f64,
    b: i32,
    state: i32,
    key: i32,
    pos: i32,
    donecnt: i32,
    alive: bool,
    released: bool,
    flag160: bool,
    age: i64,
    glide: f64,
    vel: f64,
    rdet: f64,
    grate: f64,
    morph_pos: f64,
    panmod: f64,
    pfac: f64,
    env: f64,
    npos: f64,
    ndir: f64,
    ng_l: f64,
    ng_r: f64,
    nd_l: f64,
    nd_r: f64,
    ninc: f64,
    nmode: i32,
    n_s: i32,
    n_e: i32,
    n_l: i32,
    fmode: i32,
    nmono: bool,
    fc: [f64; 3],
    fst: [[f32; 4]; 2],
    res: Resynth,
    adsr: Adsr,
    m: ModProc,
    gens: [GenPlayer; 4],
    outs: [GenOut; 4],
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            fs: 44100.0,
            b: 127,
            state: -1,
            key: -1,
            pos: 0,
            donecnt: 0,
            alive: false,
            released: false,
            flag160: false,
            age: 0,
            glide: 0.0,
            vel: 0.0,
            rdet: 0.0,
            grate: 0.0,
            morph_pos: 0.0,
            panmod: 0.0,
            pfac: 1.0,
            env: 0.0,
            npos: 0.0,
            ndir: 1.0,
            ng_l: 0.0,
            ng_r: 0.0,
            nd_l: 0.0,
            nd_r: 0.0,
            ninc: 0.0,
            nmode: 0,
            n_s: 0,
            n_e: 0,
            n_l: 0,
            fmode: 0,
            nmono: false,
            fc: [0.0; 3],
            fst: [[0.0; 4]; 2],
            res: Resynth::default(),
            adsr: Adsr::default(),
            m: ModProc::default(),
            gens: [GenPlayer::default(); 4],
            outs: [GenOut::default(); 4],
        }
    }
}

impl Voice {
    fn init(&mut self, fs: f64) {
        *self = Voice::default();
        self.fs = fs;
        self.b = (fs * 0.0029) as i32;
        self.m.dst = [-1000.0; 48];
        for g in self.gens.iter_mut() {
            g.fs = fs;
        }
    }

    fn start(&mut self, k: i32, v: f64, g: &Globals, p: &Patch) {
        let a = &g.a;
        self.key = k;
        self.vel = v;
        self.alive = true;
        self.released = false;
        self.m.note_on(k, v, p, g);
        let (at, d, s) = (self.m.knob(a[9], 4), self.m.knob(a[10], 5), self.m.knob(a[11], 7));
        let dd = cmax(ff(ff(d * d * d) * 30.0), ff(0.003));
        let att = cmax(ff(ff(ff(ff(at.sqrt()) * at) * at * at) * 15.0), ff(0.003));
        self.adsr.start(self.fs, att, dd, s * s);
        for (i, gp) in self.gens.iter_mut().enumerate() {
            gp.tempo = g.tempo;
            let first = !gp.started;
            gp.note_on(&p.gens[i], k + g.transpose, v, first);
            gp.started = true;
        }
        self.morph_pos = 0.0;
        self.npos = 0.0;
        self.flag160 = true;
        self.donecnt = 0;
    }
    fn release(&mut self, g: &Globals) {
        self.released = true;
        self.m.release();
        for gp in self.gens.iter_mut() {
            gp.rel = true;
        }
        let r = self.m.knob(g.a[12], 6);
        self.adsr.set_release(cmax(ff(ff(r * r * r) * 10.0), ff(0.003)));
        self.adsr.release();
    }
    fn pitch_semis(&self, g: &Globals) -> f64 {
        let pt = if (0..128).contains(&self.key) && g.has_ptab[self.key as usize] { g.ptab[self.key as usize] } else { 0.0 };
        ff(g.finetr + self.glide + 0.0 + pt + 0.0 + self.rdet + g.bendrange * g.bend + 0.0)
    }
    fn freq(&self, g: &Globals) -> f64 {
        ff(220.0 * 2f64.powf(ff(ff(self.pitch_semis(g) - 57.0) * ff(0.0833333358168602))))
    }
    fn mod_update(&mut self, b: f64, g: &Globals, p: &Patch) {
        self.m.update(b, self.fs, g.tempo, p, g);
        self.panmod = self.m.get(2);
        let m3 = self.m.get(3);
        self.pfac = ff(2f64.powf(ff((m3 * m3).copysign(m3))));
    }
    fn amp_update(&mut self, b: f64, p: &Patch) -> bool {
        if self.adsr.done {
            self.donecnt += 1;
        }
        if self.donecnt > 1 {
            self.alive = false;
            self.res.reset();
            self.state = -1;
            self.key = -1;
            self.pos = 0;
            self.ndir = 1.0;
            self.npos = 0.0;
            for (i, gp) in self.gens.iter_mut().enumerate() {
                gp.voice_reset(&p.gens[i]);
            }
            return false;
        }
        let e = self.adsr.step(b);
        let m1 = self.m.get(1);
        let a = ff(ff(10f64.powf(ff(m1))) * e);
        self.env = a;
        self.res.set_amp(a, b);
        true
    }

    fn render(&mut self, g: &Globals, p: &Patch, noise: Option<&NoiseSample>, mut out_l: &mut [f32], mut out_r: &mut [f32]) {
        if !self.alive {
            return;
        }
        if self.state < 0 {
            self.mod_update(1.0, g, p);
            self.resynth_update(1.0, g, p);
            let (mut dl, mut dr) = ([0.0f32], [0.0f32]);
            self.res.render(&mut dl, &mut dr);
            self.state = 0;
        }
        let bb = self.b as f64;
        while !out_l.is_empty() {
            if self.pos == 0 {
                self.mod_update(bb, g, p);
                if !self.amp_update(bb, p) {
                    return;
                }
                self.noise_update(bb, g, p, noise);
                let st = self.state;
                let span = if self.flag160 { bb } else { 3.0 * bb };
                if st == 3 {
                    self.state = 1;
                    self.resynth_update(span, g, p);
                } else {
                    self.state = st + 1;
                    if st == 0 {
                        self.resynth_update(span, g, p);
                    }
                }
                if self.flag160 {
                    self.state = 0;
                }
                self.flag160 = false;
            }
            let k = out_l.len().min((self.b - self.pos) as usize);
            let (l, rest_l) = std::mem::take(&mut out_l).split_at_mut(k);
            let (r, rest_r) = std::mem::take(&mut out_r).split_at_mut(k);
            self.res.render(l, r);
            self.noise_render(noise, l, r);
            self.pos += k as i32;
            if self.pos >= self.b {
                self.pos = 0;
            }
            out_l = rest_l;
            out_r = rest_r;
        }
    }

    fn noise_update(&mut self, b: f64, g: &Globals, p: &Patch, noise: Option<&NoiseSample>) {
        let Some(w) = noise else { return };
        let a = &g.a;
        let mut gn = self.m.knob(a[36], 8);
        gn = ff(ff(ff(gn * gn) * gn) * gn);
        gn = ff(gn + gn);
        if a[38] != 0.0 {
            gn = 0.0;
        }
        let n9 = self.m.knob(a[37], 9);
        let pn = clamp_d(ff(ff(ff(ff(ff(n9 + n9) + self.panmod) - 1.0) + 1.0) * 0.5), 0.0, 1.0);
        let (tl, tr) = if (0..128).contains(&self.key) { g.lr(self.key) } else { (0.0, 0.0) };
        let h_r = ff(ff(clamp_d(1.0 - 0.0, 0.0, 1.0) * tr) * 0.5);
        let mut h_l = ff(ff(clamp_d(1.0 + 0.0, 0.0, 1.0) * tl) * 0.5);
        let vv = ff(ff(1.0 - ff(ff(1.0 - self.vel) * a[39])) * gn);
        h_l = ff(ff(ff(h_l * ff(1.0 - pn)) * self.env) * vv);
        let inv = ff(1.0 / ff(b));
        self.nd_r = ff(ff(ff(ff(ff(ff(self.env + self.env) * vv) * pn) * h_r) - self.ng_r) * inv);
        self.nd_l = ff(ff(ff(h_l + h_l) - self.ng_l) * inv);
        let rr = self.m.knob(p.f6a8, 10);
        self.ninc = 2f64.powf((rr - 0.5) * 4.0) * ff(w.sr / self.fs);
        self.nmode = pyint(p.f6ac);
        let mut s = w.ls.clamp(0, w.len - 1);
        let mut e = w.le.clamp(0, w.len - 1);
        if s == e {
            s = 0;
            e = w.len - 1;
        }
        self.n_s = s;
        self.n_e = e;
        self.n_l = e - s;
        self.nmono = p.f6c0 != 0.0;
        self.fmode = pyint(p.f6bc);
        if (1..=3).contains(&self.fmode) {
            let resv = self.m.knob(p.f6b4, 0xc);
            let cut = self.m.knob(p.f6b0, 0xb);
            let pitch = self.pitch_semis(g);
            let wv = clamp_d((2f64.powf((pitch - 57.0) * 0.15789473684210525 * p.f6b8 + cut * 9.0) * 219.9114857512855) / self.fs, 0.0, 3.1);
            let q = clamp_d(ff(resv * resv) * 30.0 + 1.0, 1.0, 31.0);
            let (sn, cs) = (wv.sin(), wv.cos());
            let (c0, c1, c2);
            if self.fmode == 2 {
                let al = (0.5 / q) * sn;
                let iv = 1.0 / (al + 1.0);
                c0 = ff(ff(sn * 0.5) * iv);
                c2 = ff(ff(1.0 - al) * iv);
                c1 = ff(ff(cs + cs) * iv);
            } else {
                c0 = ff((if self.fmode == 1 { 1.0 - cs } else { cs + 1.0 }) / (sn / q + 2.0));
                let iv = 1.0 / (sn + q);
                c1 = ff(cs * iv * (q * -2.0));
                c2 = ff((q - sn) * iv);
            }
            let fl = |v: f64| if -1e-9 < v && v < 9.999999717180685e-10 { 0.0 } else { v };
            self.fc = [fl(c0), fl(c1), fl(c2)];
        }
    }

    fn nfilt(&mut self, c: usize, x: f32) -> f32 {
        let (c0, c1, c2) = (self.fc[0] as f32, self.fc[1] as f32, self.fc[2] as f32);
        let st = &mut self.fst[c];
        let (x1, x2, y1, y2) = (st[0], st[1], st[2], st[3]);
        let y = if self.fmode == 1 {
            (((((x1 + x1) + x) + x2) * c0) - (c1 * y1)) - (c2 * y2)
        } else if self.fmode == 3 {
            ((((x - (x1 + x1)) + x2) * c0) - (c1 * y1)) - (c2 * y2)
        } else {
            (((x - x2) * c0) + (c1 * y1)) - (c2 * y2)
        };
        let fl = |v: f32| if -9.999_999_7e-10 < v && v < 9.999_999_7e-10 { 0.0 } else { v };
        *st = [fl(x), fl(x1), fl(y), fl(y1)];
        y
    }

    fn noise_render(&mut self, noise: Option<&NoiseSample>, out_l: &mut [f32], out_r: &mut [f32]) {
        let Some(w) = noise else { return };
        if out_l.is_empty() {
            return;
        }
        let l = w.len;
        let mut ps = self.npos;
        let inc = self.ninc;
        let (mut gl, mut gr) = (self.ng_l, self.ng_r);
        let interp = |c: usize, i: usize, fr: f32| {
            let x = &w.data[c];
            let (x0, x1, x2, x3) = (x[i], x[i + 1], x[i + 2], x[i + 3]);
            let a = (x2 - x0) * 0.5;
            let b = ((x3 - x0) * 0.5) + ((x1 - x2) * 1.5);
            ((((((x0 - x1) + a) - b) + (b * fr)) * fr) + a) * fr + x1
        };
        for k in 0..out_l.len() {
            let (mut v_l, mut v_r) = (0.0f32, 0.0f32);
            let i = ps as i32;
            if 0 <= i && i < l {
                let fr = ff(ps - i as f64) as f32;
                v_l = interp(0, i as usize, fr);
                v_r = v_l;
                if w.ch == 2 {
                    v_r = interp(1, i as usize, fr);
                }
                if self.nmono {
                    v_l = (v_l + v_r) * 0.5;
                    v_r = v_l;
                }
            }
            if (1..=3).contains(&self.fmode) {
                v_l = self.nfilt(0, v_l);
                v_r = self.nfilt(1, v_r);
            }
            let (n_s, n_e, n_l) = (self.n_s as f64, self.n_e as f64, self.n_l as f64);
            match self.nmode {
                0 => ps += inc,
                1 => {
                    ps += inc;
                    if n_e <= ps {
                        ps -= n_l;
                    }
                }
                2 => {
                    if ps < n_e {
                        ps = self.ndir * inc + ps;
                        if self.ndir < 0.0 && ps <= n_s {
                            ps += n_l;
                        }
                    } else {
                        ps -= inc;
                        self.ndir = -1.0;
                        if ps <= n_s {
                            ps += n_l;
                        }
                    }
                }
                3 => {
                    let d;
                    if ps < n_e {
                        if self.ndir < 0.0 && ps <= n_s {
                            self.ndir = 1.0;
                        }
                        d = self.ndir;
                    } else {
                        self.ndir = -1.0;
                        if ps <= n_s {
                            self.ndir = 1.0;
                        }
                        d = self.ndir;
                    }
                    ps = d * inc + ps;
                }
                _ => {}
            }
            out_l[k] = v_l * gl as f32 + out_l[k];
            out_r[k] = v_r * gr as f32 + out_r[k];
            gr = ff(self.nd_r + gr);
            gl = ff(self.nd_l + gl);
        }
        self.npos = ps;
        self.ng_l = gl;
        self.ng_r = gr;
    }

    fn resynth_update(&mut self, b: f64, g: &Globals, p: &Patch) {
        let ml = &p.morph;
        let key = self.key as f64;
        if self.glide < key {
            self.glide = ff(ff(b * self.grate) + self.glide);
            if self.glide > key {
                self.glide = key;
            }
        } else if self.glide > key {
            self.glide = ff(self.glide - ff(b * self.grate));
            if self.glide < key {
                self.glide = key;
            }
        }
        let mp = loopmap(self.morph_pos, ml.o40, ml.o44, ml.loop_mode);
        let x = self.m.knob(bp_eval(&ml.pts, 0, mp), 0x1e);
        let y = self.m.knob(bp_eval(&ml.pts, 1, mp), 0x1f);
        let w_b = ff(y * x);
        let w_c = ff(ff(1.0 - y) * x);
        let w_a = ff(ff(1.0 - x) * y);
        let w_d = ff(ff(1.0 - y) * ff(1.0 - x));
        let mut mix = [0.0; 4];
        for k in 0..4 {
            let v = self.m.knob(ml.mix[k], 0x20 + 2 * k);
            mix[k] = if ml.mute[k] { 0.0 } else { ff(v * v) };
        }
        let mut wt = [w_a, w_b, w_c, w_d];
        if (1..=4).contains(&ml.o80) {
            for k in 0..4 {
                let v = if k as i32 == ml.o80 - 1 { 1.0 } else { 0.0 };
                mix[k] = v;
                wt[k] = v;
            }
        }
        let mut gp = [0.0; 4];
        for k in 0..4 {
            gp[k] = ff(ff(self.m.knob(ml.pan[k], 0x21 + 2 * k) * 2.0) - 1.0);
        }
        for k in 0..4 {
            self.gens[k].render(b, &self.m, k, &mut self.outs[k], &p.gens[k]);
        }
        let mut gg = [0.0f32; 4];
        let mut fw = [0.0f32; 4];
        let mut fgp = [0.0f32; 4];
        for k in 0..4 {
            gg[k] = ff(mix[k] * wt[k]) as f32;
            fw[k] = wt[k] as f32;
            fgp[k] = gp[k] as f32;
        }
        let mut amp = [0.0f32; PARTIALS];
        let mut pan = [0.0f32; PARTIALS];
        let mut rat = [0.0f32; PARTIALS];
        let o = &self.outs;
        for k in 0..PARTIALS {
            amp[k] = gg[0] * o[0].amp[k] + gg[1] * o[1].amp[k] + gg[2] * o[2].amp[k] + gg[3] * o[3].amp[k];
            pan[k] = (fgp[0] + o[0].pan[k]) * fw[0] + (fgp[1] + o[1].pan[k]) * fw[1] + (fgp[2] + o[2].pan[k]) * fw[2] + (fgp[3] + o[3].pan[k]) * fw[3];
            rat[k] = fw[0] * o[0].rat[k] + fw[1] * o[1].rat[k] + fw[2] * o[2].rat[k] + fw[3] * o[3].rat[k];
        }
        let mr = self.m.knob(ml.rate, 0x1d);
        let r = rate2(mr, ml.keytrk, ml.veltrk, self.key + g.transpose, self.vel);
        let m208 = if ml.tsync { g.tempo * 0.4166666666666667 / self.fs } else { 100.0 / self.fs };
        self.morph_pos = r * m208 * b + self.morph_pos;
        let (tl, tr) = if (0..128).contains(&self.key) { g.lr(self.key) } else { (0.0, 0.0) };
        self.res.gain_l = ff(ff(clamp_d(1.0 + 0.0, 0.0, 1.0) * tl * 0.5) * 2.0);
        self.res.gain_r = ff(ff(clamp_d(1.0 - 0.0, 0.0, 1.0) * tr * 0.5) * 2.0);
        let f0 = self.freq(g) * self.pfac;
        self.res.update(&amp, &pan, &rat, b, f0, self.panmod, self.fs);
    }
}

struct Synth {
    g: Globals,
    fx: FxHost,
    pool: Vec<Voice>,
}

impl Synth {
    /// Everything that allocates, for rate `fs` (UI thread).
    fn new(fs: f64) -> Self {
        let mut fx = FxHost::default();
        fx.alloc(fs);
        let g = Globals {
            fs,
            tempo: 120.0,
            cc: [0.0; 128],
            bend: 0.0,
            chanpress: 0.0,
            level: 0.0,
            finetr: 0.0,
            bendrange: 0.0,
            velcurve: 0.0,
            glidet: 0.0,
            rdetscale: 0.0,
            transpose: 0,
            fine: 0,
            glidemode: 0,
            poly: 32,
            hostmax: 32,
            mono: false,
            ptab: [0.0; 128],
            lr_l: [0.0; 128],
            lr_r: [0.0; 128],
            has_ptab: [false; 128],
            has_lr: [false; 128],
            held: [0; 128],
            rng: 2222,
            lastnote: -1,
            age: 0,
            g_l: 0.5,
            g_r: 0.5,
            a: [0.0; 40],
        };
        Self { g, fx, pool: vec![Voice::default(); VOICES] }
    }

    /// A knob changed: what derives from it, recomputed live.
    fn live_global(&mut self, i: usize) {
        let a = self.g.a;
        let g = &mut self.g;
        match i {
            0 => g.level = ff(10f64.powf(ff(ff(a[0] * ff(2.4000000953674316)) - ff(1.2000000476837158)))),
            1 => {
                let x = ff(ff(a[1] * a[1]) * a[1]);
                g.glidet = if x >= 0.0001 { x } else { 9.999999747378752e-05 };
            }
            2 => g.glidemode = pyint(a[2]),
            3 => {
                g.poly = pyint(a[3]) + 1;
                if !(1..=32).contains(&g.poly) {
                    g.poly = 32;
                }
                g.mono = pyint(a[3]) == 0;
            }
            4 => g.velcurve = cmax(ff(a[4] * 5.0), 0.0),
            // transpose, fine tune and bend range come as whole numbers (see `Map`)
            5 | 6 => g.finetr = ff(g.fine as f64 * 0.01 + g.transpose as f64),
            7 => self.fx.od.set(a[7]),
            8 => {}
            13..=16 => self.fx.ch.set(a[13], a[14], a[15], a[16], false),
            17..=22 => self.fx.dl.set(a[17], a[18], a[19], a[20], a[21], a[22]),
            23..=26 => self.fx.rv.set_live(a[23], a[24], a[25], a[26]),
            27..=35 => self.fx.eq.set(&a[27..35], a[35]),
            // 9…12 (envelope) and 36…39 (noise) are read at each note
            _ => {}
        }
    }

    /// A fresh synth for the current knobs (no allocation at the same rate).
    fn init(&mut self) {
        let fs = self.g.fs;
        let g = &mut self.g;
        g.cc = [0.0; 128];
        g.cc[7] = 1.0;
        g.cc[10] = 0.5;
        g.bend = 0.0;
        g.chanpress = 0.0;
        g.has_ptab = [false; 128];
        g.has_lr = [false; 128];
        g.held = [0; 128];
        g.rng = 2222;
        g.lastnote = -1;
        g.age = 0;
        g.hostmax = 32;
        g.rdetscale = 0.0;
        for i in 0..8 {
            self.live_global(i);
        }
        let a = self.g.a;
        self.fx.init(&a, fs);
        for v in self.pool.iter_mut() {
            v.init(fs);
        }
        self.g.g_l = 0.5;
        self.g.g_r = 0.5;
    }

    /// A note on (FL's host interface): Init.Vol, Final.Vol / Pan, the pitch offset in cents.
    fn note_on(&mut self, p: &Patch, key: i32, ivol: f64, fvol: f64, fpan: f64, pofs: f64) {
        let key = key.clamp(0, 127);
        let ku = key as usize;
        let g = &mut self.g;
        let v7 = ff(ff(ff(ff(ff(ivol * 10.0) + 1.0).ln()) * ff(0.3284587264060974)) * 127.0);
        let vel7 = pyint(ff(v7)).clamp(0, 127);
        let velf = ff(vel7 as f64 * ff(0.007874015718698502));
        g.ptab[ku] = ff((ff(100.0 * key as f64 - 6000.0 + pofs) * 0.01 - key as f64) + 60.0);
        g.has_ptab[ku] = true;
        let t = (1.0 + clamp_d(fpan, -1.0, 1.0)) * 0.78539816339744831;
        g.lr_l[ku] = ff(fvol * t.cos());
        g.lr_r[ku] = ff(fvol * t.sin());
        g.has_lr[ku] = true;
        g.held[ku] = pyint(ff(velf * 127.0));
        if velf == 0.0 {
            return;
        }
        let r = g.rand();
        let rd = ff(ff(ff(r - 1.0) + ff(r - 1.0)) * g.rdetscale);
        let mut start = if g.lastnote >= 0 { g.lastnote as f64 } else { key as f64 };
        let vcur = if velf > 0.0 { ff(velf.powf(g.velcurve)) } else { 0.0 };
        let fs = g.fs;
        if g.mono {
            let v = &mut self.pool[0];
            if (g.glidemode == 1 || g.glidemode == 3) && (!v.alive || v.released) {
                start = key as f64;
            }
            let mut rate = ff(12.0 / (fs * g.glidet));
            if g.glidemode == 2 || g.glidemode == 3 {
                let cur = if v.alive { v.glide } else { start };
                rate = ff(ff((key as f64 - cur).abs()) / (fs * g.glidet));
            }
            let was_free = !v.alive || v.released;
            v.key = key;
            v.rdet = rd;
            v.released = false;
            v.grate = rate;
            v.age = g.age;
            g.age += 1;
            if was_free {
                v.vel = vcur;
                v.glide = start;
                if g.glidet < 0.001 {
                    v.glide = key as f64;
                }
                let vel = v.vel;
                v.start(key, vel, g, p);
            }
            g.lastnote = key;
            return;
        }
        let n = g.nmax().max(1) as usize;
        let mut pick = self.pool[..n].iter().position(|v| !v.alive);
        if pick.is_none() {
            let (mut o_act, mut o_rel): (Option<usize>, Option<usize>) = (None, None);
            for i in 0..n {
                let v = &self.pool[i];
                let o = if v.released { &mut o_rel } else { &mut o_act };
                if o.is_none_or(|j| v.age < self.pool[j].age) {
                    *o = Some(i);
                }
            }
            let o_act = o_act.unwrap_or(0);
            let o_rel = o_rel.unwrap_or(0);
            pick = Some(if self.pool[o_rel].released { o_rel } else { o_act });
        }
        let v = &mut self.pool[pick.unwrap_or(0)];
        v.age = g.age;
        g.age += 1;
        v.key = key;
        v.rdet = rd;
        v.vel = vcur;
        v.glide = start;
        v.released = false;
        if g.glidet < 0.001 {
            v.glide = key as f64;
        }
        v.grate = if g.glidemode == 0 || g.glidemode == 1 { ff(12.0 / (fs * g.glidet)) } else { ff(ff((key as f64 - v.glide).abs()) / (fs * g.glidet)) };
        let vel = v.vel;
        v.start(key, vel, g, p);
        g.lastnote = key;
    }

    fn note_off(&mut self, key: i32) {
        if !(0..128).contains(&key) {
            return;
        }
        let g = &mut self.g;
        g.held[key as usize] = 0;
        if g.mono {
            let (mut best, mut bd) = (-1, 128);
            for k in 0..128 {
                if g.held[k as usize] != 0 && k != key && (key - k).abs() < bd {
                    bd = (key - k).abs();
                    best = k;
                }
            }
            for v in self.pool.iter_mut() {
                if v.alive && v.key == key {
                    if best >= 0 {
                        v.age = g.age;
                        g.age += 1;
                        v.key = best;
                        v.grate = ff(12.0 / (g.fs * g.glidet));
                        g.lastnote = best;
                    } else {
                        v.released = true;
                        v.release(g);
                    }
                }
            }
            return;
        }
        for v in self.pool.iter_mut() {
            if v.alive && v.key == key && !v.released {
                v.released = true;
                v.release(g);
            }
        }
    }

    fn render(&mut self, p: &Patch, noise: Option<&NoiseSample>, l: &mut [f32], r: &mut [f32]) {
        l.fill(0.0);
        r.fill(0.0);
        for v in self.pool.iter_mut() {
            v.render(&self.g, p, noise, l, r);
        }
        self.fx.process(l, r);
        let (tl, tr) = (self.g.target(0), self.g.target(1));
        let g = &mut self.g;
        for i in 0..l.len() {
            l[i] *= g.g_l as f32;
            r[i] *= g.g_r as f32;
            g.g_l = ff((tl - g.g_l) * 0.005 + g.g_l);
            g.g_r = ff((tr - g.g_r) * 0.005 + g.g_r);
        }
    }
}

// ------------------------------------------------------------------------------ LYNX's own patches

/// LYNX's bank (MorphineBank.cpp): spectra over time, written as Morphine states.
mod bank {
    type Spectrum = Box<dyn Fn(i32) -> f64>;

    pub struct Frame {
        pub duration: i32,
        pub amp: Spectrum,
        pub detune: Option<Spectrum>,
    }

    fn fr(duration: i32, amp: Spectrum) -> Frame {
        Frame { duration, amp, detune: None }
    }

    pub struct Generator {
        pub frames: Vec<Frame>,
        pub level: f64,
        pub loop_start: i32,
        pub loop_end: i32,
        pub loop_mode: i32,
        pub rate: f32,
        pub pwm_mode: i32,
        pub pwm_rate: f32,
        pub detune_range: f32,
        pub pan_range: f32,
    }

    impl Default for Generator {
        fn default() -> Self {
            Self { frames: vec![fr(100, Box::new(|h| if h == 1 { 1.0 } else { 0.0 }))], level: 1.0, loop_start: 0, loop_end: 0, loop_mode: 0, rate: 0.5, pwm_mode: 0, pwm_rate: 0.3, detune_range: 1.0, pan_range: 0.0 }
        }
    }

    #[derive(Default)]
    struct Bytes {
        b: Vec<u8>,
    }

    impl Bytes {
        fn i(&mut self, v: i32) {
            self.b.extend(v.to_le_bytes());
        }
        fn f(&mut self, v: f64) {
            self.b.extend((v as f32).to_le_bytes());
        }
        fn tag(&mut self, t: &[u8; 4]) {
            for k in (0..4).rev() {
                self.b.push(t[k]);
            }
        }
        fn sized(&mut self, o: &[u8]) {
            self.i(o.len() as i32);
            self.b.extend_from_slice(o);
        }
    }

    pub struct Morphine {
        pub gens: [Generator; 4],
        /// the morph path: X, Y, duration (A = (0, 1), B = (1, 1), C = (1, 0))
        pub line: Vec<[f32; 3]>,
        pub line_loops: bool,
        pub a: [f32; 40],
        pub noise: String,
    }

    impl Morphine {
        pub fn new() -> Self {
            let mut a = [0.0f32; 40];
            a[0] = 0.62;
            a[3] = -1.0;
            a[4] = 0.2;
            a[5] = 0.5;
            a[6] = 0.5;
            a[8] = 0.2;
            a[9] = 0.1;
            a[10] = 0.4;
            a[11] = 0.9;
            a[12] = 0.3;
            a[13] = 0.4;
            a[14] = 0.5;
            a[15] = 0.15;
            a[17] = 0.5;
            a[18] = 0.6;
            a[19] = 0.1;
            a[20] = 0.45;
            a[21] = 0.5;
            a[23] = 0.5;
            a[24] = 0.4;
            a[25] = 0.6;
            for v in &mut a[27..35] {
                *v = 0.5;
            }
            a[37] = 0.5;
            Self { gens: Default::default(), line: vec![[0.0, 1.0, 100.0]], line_loops: false, a, noise: String::new() }
        }
        fn envelope(&mut self, at: f32, d: f32, s: f32, r: f32) {
            self.a[9] = at;
            self.a[10] = d;
            self.a[11] = s;
            self.a[12] = r;
        }
        fn chorus(&mut self) {
            self.a[16] = 1.0;
        }
        fn reverb(&mut self, mix: f32) {
            self.a[26] = 1.0;
            self.a[25] = mix;
        }

        fn partials(f: &Frame, gain: f64) -> Vec<u8> {
            let mut s = Bytes::default();
            s.tag(b"MBP0");
            let mut array = |value: &dyn Fn(i32) -> f32| {
                for k in (0..128).step_by(8) {
                    let mut mask = 0u8;
                    for j in 0..8 {
                        if value(k + j).abs() > 1.0e-6 {
                            mask |= 1 << j;
                        }
                    }
                    s.b.push(mask);
                    for j in 0..8 {
                        if (mask >> j) & 1 != 0 {
                            s.f(value(k + j) as f64);
                        }
                    }
                }
            };
            array(&|k| (gain * (f.amp)(k + 1)).max(0.0).cbrt() as f32);
            array(&|_| 0.0);
            array(&|k| f.detune.as_ref().map_or(0.0, |d| d(k + 1) as f32));
            s.b
        }

        fn generator(g: &Generator) -> Vec<u8> {
            let mut sp = Bytes::default();
            sp.tag(b"MSP0");
            sp.i(g.frames.len() as i32);
            let mut loudest = 1.0e-9f64;
            for f in &g.frames {
                let e: f64 = (1..=128).map(|h| (f.amp)(h).max(0.0) * (f.amp)(h).max(0.0)).sum();
                loudest = loudest.max(e.sqrt());
            }
            let gain = g.level * (0.5 / loudest).min(1.0 / 0.35);
            for f in &g.frames {
                sp.i(f.duration);
                sp.f(1.0);
                sp.sized(&Self::partials(f, gain));
            }
            let mut opt = Bytes::default();
            for v in [0x424, g.loop_start, g.loop_end, 0, g.loop_mode] {
                opt.i(v);
            }
            opt.f(g.rate as f64);
            opt.f(0.5);
            opt.f(0.5);
            opt.i(0);
            for _ in 0..128 {
                opt.f(0.3); // velocity sensitivity per partial
            }
            for _ in 0..128 {
                opt.f(1.0); // gain per partial
            }
            sp.b.extend(opt.b);
            let mut zh = Bytes::default();
            zh.tag(b"MZH0");
            zh.i(1);
            zh.i(128);
            zh.f(1.0);
            zh.sized(&sp.b);
            let mut vc = Bytes::default();
            vc.tag(b"MVC0");
            vc.sized(&zh.b);
            let mut o = Bytes::default();
            o.i(28);
            o.f(g.pwm_rate as f64);
            o.i(g.pwm_mode);
            o.f(0.0);
            o.i(0);
            o.f(g.detune_range as f64);
            o.f(g.pan_range as f64);
            vc.b.extend(o.b);
            vc.b
        }

        fn eg_flat() -> Vec<u8> {
            let mut s = Bytes::default();
            s.tag(b"MEG0");
            s.i(2);
            s.i(8);
            s.f(1.0);
            s.i(100);
            s.f(1.0);
            s.i(100);
            let mut o = Bytes::default();
            for v in [0x2c, 0, 0, 0] {
                o.i(v);
            }
            o.f(0.0);
            o.i(0);
            o.f(0.5);
            o.i(0);
            o.f(0.5);
            o.f(0.5);
            o.i(0);
            s.b.extend(o.b);
            s.b
        }

        /// The Morphine state ("SSLF" + the Mor0 tree).
        pub fn state(&self, name: &str) -> Vec<u8> {
            let mut s = Bytes::default();
            s.tag(b"Mor0");
            s.tag(b"MPR0");
            for g in &self.gens {
                s.sized(&Self::generator(g));
            }
            let mut ml = Bytes::default();
            ml.tag(b"MML0");
            ml.i(self.line.len() as i32);
            ml.i(12);
            let mut total = 0;
            for p in &self.line {
                ml.f(p[0] as f64);
                ml.f(p[1] as f64);
                ml.i(p[2] as i32);
                total += p[2] as i32;
            }
            let last = self.line.last().map_or(0, |p| p[2] as i32);
            let mut mo = Bytes::default();
            mo.i(0x54);
            mo.i(0);
            mo.i(if self.line_loops { total - last } else { 0 });
            mo.i(if self.line_loops { 3 } else { 0 });
            mo.i(0);
            for _ in 0..4 {
                mo.f(1.0); // mixes
            }
            for _ in 0..4 {
                mo.f(0.5); // pans
            }
            for _ in 0..4 {
                mo.i(0); // mutes
            }
            mo.f(0.5);
            mo.f(0.5);
            mo.f(0.5);
            mo.i(0);
            ml.b.extend(mo.b);
            s.sized(&ml.b);
            let mut md = Bytes::default();
            md.tag(b"MMD0");
            md.i(4);
            for _ in 0..4 {
                md.sized(&Self::eg_flat());
            }
            let mut mx = Bytes::default();
            mx.i(0x94);
            for _ in 0..24 {
                mx.i(0); // sources, destinations: none
            }
            for _ in 0..12 {
                mx.f(0.5);
            }
            md.b.extend(mx.b);
            s.sized(&md.b);
            let mut g = Bytes::default();
            g.i(0x5c4);
            for v in self.a {
                g.f(v as f64);
            }
            g.f(0.5); // noise ratio
            g.f(3.0); // noise loop mode
            let text = |g: &mut Bytes, t: &str, size: usize| {
                let t = t.as_bytes();
                for k in 0..size {
                    g.b.push(if k < t.len() && k + 1 < size { t[k] } else { 0 });
                }
            };
            text(&mut g, &self.noise, 1024);
            g.b.resize(1200, 0);
            text(&mut g, name, 256);
            for v in [0.0, 1.0, 0.0, 0.0, 0.0] {
                g.f(v); // noise filter off
            }
            s.b.extend(g.b);
            let mut out = Bytes { b: b"SSLF".to_vec() };
            out.sized(&s.b);
            out.b
        }
    }

    fn formant(h: f64, centre: f64, width: f64) -> f64 {
        (-(h - centre) * (h - centre) / (2.0 * width * width)).exp()
    }
    fn power(slope: f64, cut: f64) -> Spectrum {
        Box::new(move |h| (h as f64).powf(-slope) * (-h as f64 / cut).exp())
    }
    fn odd(slope: f64, cut: f64) -> Spectrum {
        Box::new(move |h| if h & 1 != 0 { (h as f64).powf(-slope) * (-h as f64 / cut).exp() } else { 0.0 })
    }
    fn vowel(a: f64, b: f64) -> Spectrum {
        Box::new(move |h| {
            let h = h as f64;
            (formant(h, a, 1.6) + 0.6 * formant(h, b, 2.2) + 0.3 * formant(h, 1.0, 0.8)) / h.sqrt()
        })
    }
    fn list(v: &'static [f64]) -> Spectrum {
        Box::new(move |h| v.get((h - 1) as usize).copied().unwrap_or(0.0))
    }
    fn inharmonic(amount: f64) -> Option<Spectrum> {
        Some(Box::new(move |h| amount * ((h - 1) * (h - 1)) as f64))
    }
    const NO_CUT: f64 = 1.0e9;

    /// The patch names, in the "Patch" control's order (after "Imported").
    pub const NAMES: &[&str] = &["Sine to Saw", "Two Worlds", "Vowel Walk", "PWM Strings", "Breath Choir", "Organ Full", "Glass Bell", "Harp Glow", "Morph Triangle"];

    /// LYNX's design `i` (of `NAMES`) and its level trim in dB (BankTrims.inc).
    pub fn design(i: usize) -> Morphine {
        let mut m = Morphine::new();
        let trim = match i {
            0 => {
                m.gens[0].frames = vec![fr(150, power(4.0, NO_CUT)), fr(150, power(1.4, 30.0)), fr(100, power(1.1, 60.0))];
                m.gens[0].loop_start = 150;
                m.gens[0].loop_end = 300;
                m.gens[0].loop_mode = 3;
                m.envelope(0.35, 0.5, 1.0, 0.5);
                m.chorus();
                m.reverb(0.6);
                -7.0
            }
            1 => {
                m.gens[0].frames = vec![fr(100, odd(1.2, 24.0))];
                m.gens[1].frames = vec![fr(100, power(1.1, 40.0))];
                m.line = vec![[0.0, 1.0, 250.0], [1.0, 1.0, 250.0], [0.0, 1.0, 100.0]];
                m.line_loops = true;
                m.envelope(0.35, 0.5, 1.0, 0.5);
                m.chorus();
                m.reverb(0.6);
                -8.1
            }
            2 => {
                m.gens[0].frames = vec![fr(120, vowel(3.0, 8.0)), fr(120, vowel(5.0, 11.0)), fr(120, vowel(2.0, 14.0)), fr(60, vowel(4.0, 9.0))];
                m.gens[0].loop_end = 360;
                m.gens[0].loop_mode = 3;
                m.envelope(0.3, 0.5, 1.0, 0.45);
                m.chorus();
                m.reverb(0.6);
                -8.5
            }
            3 => {
                m.gens[0].frames = vec![fr(100, power(1.0, 45.0))];
                m.gens[0].pwm_mode = 2;
                m.gens[0].pwm_rate = 0.25;
                m.envelope(0.3, 0.5, 1.0, 0.4);
                m.chorus();
                m.reverb(0.6);
                -6.6
            }
            4 => {
                m.gens[0].frames = vec![fr(150, vowel(2.0, 6.0)), fr(150, vowel(3.0, 7.0))];
                m.gens[0].loop_end = 150;
                m.gens[0].loop_mode = 3;
                m.noise = "Air".into();
                m.a[36] = 0.35;
                m.envelope(0.22, 0.5, 1.0, 0.35);
                m.reverb(0.6);
                -8.4
            }
            5 => {
                const ORGAN: &[f64] = &[1.0, 0.9, 0.7, 0.6, 0.0, 0.5, 0.0, 0.5, 0.0, 0.0, 0.0, 0.2, 0.0, 0.0, 0.0, 0.3];
                m.gens[0].frames = vec![fr(100, list(ORGAN))];
                m.envelope(0.05, 0.3, 1.0, 0.12);
                m.chorus();
                -7.5
            }
            6 => {
                m.gens[0].frames = vec![
                    Frame { duration: 30, amp: list(&[1.0, 0.0, 0.6, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.3]), detune: inharmonic(0.011) },
                    Frame { duration: 300, amp: list(&[0.7, 0.0, 0.25, 0.0, 0.0, 0.1]), detune: inharmonic(0.011) },
                    fr(100, list(&[0.2])),
                ];
                m.envelope(0.0, 0.65, 0.0, 0.6);
                m.reverb(0.8);
                -4.9
            }
            7 => {
                m.gens[0].frames = vec![fr(10, power(1.2, 20.0)), fr(60, power(2.0, 12.0)), fr(200, power(3.0, NO_CUT))];
                m.envelope(0.0, 0.55, 0.0, 0.45);
                m.reverb(0.6);
                -2.3
            }
            _ => {
                m.gens[0].frames = vec![fr(100, power(1.1, 30.0))];
                m.gens[1].frames = vec![fr(100, odd(1.1, 20.0))];
                m.gens[2].frames = vec![fr(100, vowel(3.0, 9.0))];
                m.line = vec![[0.0, 1.0, 80.0], [1.0, 1.0, 80.0], [1.0, 0.0, 80.0], [0.0, 1.0, 50.0]];
                m.line_loops = true;
                m.envelope(0.1, 0.4, 1.0, 0.35);
                m.chorus();
                -6.5
            }
        };
        let t = 10f64.powf(trim / 20.0);
        for g in m.gens.iter_mut() {
            g.level *= t;
        }
        m
    }
}

// ------------------------------------------------------------------------------ parameters

/// How a device parameter reaches the engine: the patch choice, a global knob A[i] as it is
/// (0…1, toggles 0 / 1, glide mode the index), the polyphony (1 = mono), or the whole-number
/// transpose, fine tune and bend range.
#[derive(Clone, Copy)]
enum Map {
    Patch,
    A(usize),
    Poly,
    Transpose,
    Fine,
    Bend,
}

const PATCHES: &[&str] = &["Imported", "Sine to Saw", "Two Worlds", "Vowel Walk", "PWM Strings", "Breath Choir", "Organ Full", "Glass Bell", "Harp Glow", "Morph Triangle"];
const GLIDE_MODES: &[&str] = &["Always, by rate", "Legato, by rate", "Always, by time", "Legato, by time"];

fn poly_text(v: f32) -> String {
    match v.round() as i32 {
        1 => "Mono".into(),
        n => format!("{n} voices"),
    }
}

const TABLE: &[(Map, ParamDesc)] = &[
    (Map::Patch, choice("Patch", PATCHES, 1.0)),
    (Map::A(0), lin("Level", 0.0, 1.0, 0.62, "")),
    (Map::Poly, text("Polyphony", 1.0, 32.0, 32.0, poly_text)),
    (Map::A(1), lin("Glide", 0.0, 1.0, 0.0, "")),
    (Map::A(2), choice("Glide mode", GLIDE_MODES, 0.0)),
    (Map::A(4), lin("Velocity curve", 0.0, 1.0, 0.2, "")),
    (Map::Transpose, int("Transpose", -24.0, 24.0, 0.0)),
    (Map::Fine, int("Fine tune", -100.0, 100.0, 0.0)),
    (Map::Bend, int("Bend range", 0.0, 12.0, 2.0)),
    (Map::A(9), lin("Attack", 0.0, 1.0, 0.35, "")),
    (Map::A(10), lin("Decay", 0.0, 1.0, 0.5, "")),
    (Map::A(11), lin("Sustain", 0.0, 1.0, 1.0, "")),
    (Map::A(12), lin("Release", 0.0, 1.0, 0.5, "")),
    (Map::A(7), lin("Overdrive", 0.0, 1.0, 0.0, "")),
    (Map::A(16), toggle("Chorus", true)),
    (Map::A(13), lin("Chorus depth", 0.0, 1.0, 0.4, "")),
    (Map::A(15), lin("Chorus rate", 0.0, 1.0, 0.15, "")),
    (Map::A(14), lin("Chorus mix", 0.0, 1.0, 0.5, "")),
    (Map::A(22), toggle("Delay", false)),
    (Map::A(17), lin("Delay time", 0.0, 1.0, 0.5, "")),
    (Map::A(18), lin("Delay stereo", 0.0, 1.0, 0.6, "")),
    (Map::A(19), lin("Delay modulation", 0.0, 1.0, 0.1, "")),
    (Map::A(20), lin("Delay feedback", 0.0, 1.0, 0.45, "")),
    (Map::A(21), lin("Delay mix", 0.0, 1.0, 0.5, "")),
    (Map::A(26), toggle("Reverb", true)),
    (Map::A(23), lin("Reverb decay", 0.0, 1.0, 0.5, "")),
    (Map::A(24), lin("Reverb size", 0.0, 1.0, 0.4, "")),
    (Map::A(25), lin("Reverb mix", 0.0, 1.0, 0.6, "")),
    (Map::A(35), toggle("EQ", false)),
    (Map::A(27), lin("EQ 62 Hz", 0.0, 1.0, 0.5, "")),
    (Map::A(28), lin("EQ 125 Hz", 0.0, 1.0, 0.5, "")),
    (Map::A(29), lin("EQ 250 Hz", 0.0, 1.0, 0.5, "")),
    (Map::A(30), lin("EQ 500 Hz", 0.0, 1.0, 0.5, "")),
    (Map::A(31), lin("EQ 1 kHz", 0.0, 1.0, 0.5, "")),
    (Map::A(32), lin("EQ 2 kHz", 0.0, 1.0, 0.5, "")),
    (Map::A(33), lin("EQ 4 kHz", 0.0, 1.0, 0.5, "")),
    (Map::A(34), lin("EQ 8 kHz", 0.0, 1.0, 0.5, "")),
    (Map::A(36), lin("Noise level", 0.0, 1.0, 0.0, "")),
    (Map::A(37), lin("Noise pan", 0.0, 1.0, 0.5, "")),
    (Map::A(39), lin("Noise velocity", 0.0, 1.0, 0.0, "")),
    (Map::A(38), toggle("Noise mute", false)),
];

const N: usize = TABLE.len();

const fn params() -> [ParamDesc; N] {
    let mut out = [TABLE[0].1; N];
    let mut i = 0;
    while i < N {
        out[i] = TABLE[i].1;
        i += 1;
    }
    out
}

static P: [ParamDesc; N] = params();

pub static CHIMERA: Desc = Desc {
    id: "karvus.chimera",
    name: "Chimera",
    category: "Synth",
    instrument: true,
    help: "Additive synth that morphs between four spectral generators: up to 128 partials per voice, mod envelopes and a mod matrix, a noise layer, glide, overdrive, chorus, delay, reverb and an 8-band EQ. Patch picks a built-in spectral design (or plays an imported one). Also plays the matching instrument of imported .flp projects.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Chimera::new()),
};

/// The device parameters for FL's saved Morphine state (its global knobs), when it parses.
pub fn morphine_params(state: &[u8]) -> Option<Vec<f32>> {
    let p = parse_state(state)?;
    let a = &p.a;
    Some(
        TABLE
            .iter()
            .map(|(m, d)| {
                let v = match *m {
                    Map::Patch => 0.0,
                    Map::A(i) => match d.kind {
                        crate::dsp::effects::PK::Toggle => (a[i] != 0.0) as i32 as f32,
                        crate::dsp::effects::PK::Choice(_) => pyint(a[i]).clamp(0, 3) as f32,
                        _ => a[i] as f32,
                    },
                    Map::Poly => match pyint(a[3]) {
                        0 => 1.0,
                        k @ 1..=31 => (k + 1) as f32,
                        _ => 32.0,
                    },
                    Map::Transpose => pyint(ff(ff(a[5] - 0.5) * 48.0)) as f32,
                    Map::Fine => pyint(ff(ff(a[6] - 0.5) * 200.0)) as f32,
                    Map::Bend => pyint(ff(a[8] * 12.0)) as f32,
                };
                if v.is_finite() {
                    v.clamp(d.min, d.max)
                } else {
                    d.default
                }
            })
            .collect(),
    )
}

// ------------------------------------------------------------------------------ the device

struct Chimera {
    /// 0: the imported patch (data block); then LYNX's designs. Each with its noise layer.
    patches: Vec<Option<(Patch, Option<NoiseSample>)>>,
    syn: Box<Synth>,
    cur: usize,
    need_init: bool,
    last: [f32; N],
    /// each key's pitch offset (cents) from TUNING events
    on: [bool; 128],
    l: [f32; RENDER],
    r: [f32; RENDER],
}

fn with_noise(p: Patch) -> (Patch, Option<NoiseSample>) {
    let n = (!p.noise.is_empty()).then(|| own_noise(&p.noise));
    (p, n)
}

impl Chimera {
    fn new() -> Self {
        let mut patches = vec![None];
        for (i, name) in bank::NAMES.iter().enumerate() {
            patches.push(parse_state(&bank::design(i).state(name)).map(with_noise));
        }
        Self { patches, syn: Box::new(Synth::new(44100.0)), cur: 1, need_init: true, last: [f32::NAN; N], on: [false; 128], l: [0.0; RENDER], r: [0.0; RENDER] }
    }

    fn event(&mut self, e: &MidiEvent) {
        let Some(Some((p, _))) = self.patches.get(self.cur) else { return };
        let syn = &mut self.syn;
        let k = e.d1.min(127) as i32;
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => {
                self.on[k as usize] = true;
                // FL's host: Init.Vol from the velocity, centre pan at volume 1, no pitch offset
                let iv = super::voice::velocity_level(e.d2 as f64 / 127.0) as f64;
                syn.note_on(p, k, iv, 1.0, 0.0, 0.0);
            }
            0x80 | 0x90 => {
                self.on[k as usize] = false;
                syn.note_off(k);
            }
            0xb0 if e.d1 == 120 || e.d1 == 123 => {
                for k in 0..128 {
                    syn.note_off(k);
                }
            }
            // the matrix reads controllers; volume and pan stay with the Level control
            0xb0 if e.d1 != 7 && e.d1 != 10 => syn.g.cc[k as usize] = e.d2 as f64 / 127.0,
            0xd0 => syn.g.chanpress = e.d1 as f64 / 127.0,
            0xe0 => {
                let v = ((e.d2 as i32) << 7 | e.d1 as i32) - 8192;
                syn.g.bend = (v as f64 / 8192.0).clamp(-1.0, 1.0);
            }
            _ if e.status == TUNING => {
                let ku = k as usize;
                let c = e.tuning as f64 / 100.0;
                syn.g.ptab[ku] = ff((ff(100.0 * k as f64 - 6000.0 + c) * 0.01 - k as f64) + 60.0);
                syn.g.has_ptab[ku] = true;
            }
            _ => {}
        }
    }

    /// Parameter `k` reached the knobs; returns the A index to recompute live.
    fn apply(&mut self, k: usize, v: f32) -> Option<usize> {
        let g = &mut self.syn.g;
        match TABLE[k].0 {
            Map::Patch => None,
            Map::A(i) => {
                g.a[i] = v as f64;
                Some(i)
            }
            Map::Poly => {
                g.a[3] = if v.round() >= 32.0 { -1.0 } else { v.round() as f64 - 1.0 };
                Some(3)
            }
            Map::Transpose => {
                g.transpose = v.round() as i32;
                Some(5)
            }
            Map::Fine => {
                g.fine = v.round() as i32;
                Some(6)
            }
            Map::Bend => {
                g.bendrange = v.round() as f64;
                None
            }
        }
    }
}

impl Dsp for Chimera {
    fn reset(&mut self, sr: f32) {
        let sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        let a = self.syn.g.a;
        let (t, f, b) = (self.syn.g.transpose, self.syn.g.fine, self.syn.g.bendrange);
        self.syn = Box::new(Synth::new(sr));
        let g = &mut self.syn.g;
        g.a = a;
        g.transpose = t;
        g.fine = f;
        g.bendrange = b;
        self.need_init = true;
        self.on = [false; 128];
    }

    fn load_data(&mut self, data: &[u8]) {
        self.patches[0] = parse_state(data).map(with_noise);
        if self.cur == 0 {
            self.need_init = true;
        }
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let mut live = [false; 40];
        for k in 0..N {
            if cx.p[k] != self.last[k] {
                self.last[k] = cx.p[k];
                if let Some(i) = self.apply(k, cx.p[k]) {
                    live[i] = true;
                }
            }
        }
        let want = (cx.p[0].round().max(0.0) as usize).min(self.patches.len() - 1);
        let want = if self.patches[want].is_some() { want } else { 1 };
        if want != self.cur || self.need_init {
            self.cur = want;
            self.need_init = false;
            self.syn.init();
            self.on = [false; 128];
        } else {
            for (i, &c) in live.iter().enumerate() {
                if c {
                    self.syn.live_global(i);
                }
            }
        }
        self.syn.g.tempo = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 120.0 };
        let [l, r] = output;
        let n = l.len();
        let mut ev = 0;
        let mut pos = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            let len = (until - pos).min(RENDER);
            match self.patches.get(self.cur) {
                Some(Some((p, noise))) => self.syn.render(p, noise.as_ref(), &mut self.l[..len], &mut self.r[..len]),
                _ => {
                    self.l[..len].fill(0.0);
                    self.r[..len].fill(0.0);
                }
            }
            l[pos..pos + len].copy_from_slice(&self.l[..len]);
            r[pos..pos + len].copy_from_slice(&self.r[..len]);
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
    use crate::plugins::MidiEvent;

    fn play(set: &[(usize, f32)], key: u8, blocks: usize, off_at: usize) -> Vec<f32> {
        let mut p = crate::plugins::builtin::create("karvus.chimera", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let sh = p.builtin_shared().unwrap();
        for &(i, v) in set {
            sh.set(i, v);
        }
        let zero = vec![0.0f32; 512];
        let mut y = Vec::new();
        for b in 0..blocks {
            let ev = match b {
                0 => vec![MidiEvent { offset: 0, status: 0x90, d1: key, d2: 100, tuning: 0 }],
                b if b == off_at => vec![MidiEvent { offset: 0, status: 0x80, d1: key, d2: 0, tuning: 0 }],
                _ => vec![],
            };
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            assert!(l.iter().chain(&r).all(|x| x.is_finite()));
            y.extend(l);
        }
        y
    }

    fn hz(s: &[f32]) -> f64 {
        let ups = s.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
        ups / (s.len() as f64 / 48000.0)
    }

    /// The default patch (a sine growing into a saw) sounds at the key's pitch, stays finite and
    /// fades to silence after its release (and the reverb's tail); every built-in patch plays.
    #[test]
    fn chimera_plays() {
        // effects off for a clean pitch count; the first frames are nearly a sine
        let y = play(&[(14, 0.0), (24, 0.0)], 69, 600, 120);
        let s = &y[9600..28800];
        let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.05 && peak < 4.0, "peak {peak}");
        let f = hz(s);
        assert!((f - 440.0).abs() < 6.0, "{f} Hz");
        assert!(y[400 * 512..].iter().all(|x| x.abs() < 1e-4), "still sounding");
        // with its chorus and reverb, and every patch
        for patch in 1..super::PATCHES.len() {
            let y = play(&[(0, patch as f32)], 60, 300, 100);
            let peak = y.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!(peak > 0.02 && peak < 4.0, "patch {patch}: peak {peak}");
        }
        // transpose +12 doubles the pitch
        let y = play(&[(14, 0.0), (24, 0.0), (6, 12.0)], 57, 60, 1000);
        let f = hz(&y[9600..28800]);
        assert!((f - 440.0).abs() < 6.0, "transposed {f} Hz");
    }

    /// A slide (TUNING) moves the sounding key's pitch.
    #[test]
    fn chimera_tuning() {
        let mut p = crate::plugins::builtin::create("karvus.chimera", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let sh = p.builtin_shared().unwrap();
        sh.set(14, 0.0);
        sh.set(24, 0.0);
        let zero = vec![0.0f32; 512];
        let mut y = Vec::new();
        for b in 0..80 {
            let ev = match b {
                0 => vec![MidiEvent { offset: 0, status: 0x90, d1: 57, d2: 100, tuning: 0 }],
                1 => vec![MidiEvent { offset: 0, status: crate::plugins::TUNING, d1: 57, d2: 0, tuning: 120000 }],
                _ => vec![],
            };
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            y.extend(l);
        }
        let f = hz(&y[9600..28800]);
        assert!((f - 440.0).abs() < 6.0, "slid to {f} Hz");
    }

    /// LYNX's own states parse; their knobs import as the device's parameters (the default
    /// design gives the defaults), and an imported state plays through the data block.
    #[test]
    fn chimera_state() {
        let st = super::bank::design(0).state("Sine to Saw");
        let p = super::parse_state(&st).unwrap();
        assert_eq!(p.gens[0].zones[0].frames.len(), 3);
        assert_eq!(p.envs.len(), 4);
        assert_eq!(p.name, "Sine to Saw");
        let params = super::morphine_params(&st).unwrap();
        for (k, (_, d)) in super::TABLE.iter().enumerate().skip(1) {
            assert!((params[k] - d.default).abs() < 1e-6, "{}: {} vs {}", d.name, params[k], d.default);
        }
        assert_eq!(params[0], 0.0, "imported patch");
        assert!(super::parse_state(&st[..st.len() - 10]).is_none(), "truncated");
        assert!(super::morphine_params(b"SSLF\0\0\0\0").is_none());

        let (id, params, data) = crate::plugins::builtin::fl::generator("Morphine", &st, &[], None, 96).unwrap();
        assert_eq!(id, "karvus.chimera");
        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        let saved = crate::plugins::builtin::state_with_data(&p.save_state().unwrap(), &data).unwrap();
        assert!(p.load_state(&saved));
        let sh = p.builtin_shared().unwrap();
        for (i, v) in params.iter().enumerate() {
            sh.set(i, *v);
        }
        p.activate(48000.0, 512).unwrap();
        let zero = vec![0.0f32; 512];
        let mut peak = 0.0f32;
        for b in 0..60 {
            let ev = if b == 0 { vec![MidiEvent { offset: 0, status: 0x90, d1: 60, d2: 100, tuning: 0 }] } else { vec![] };
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            peak = l.iter().fold(peak, |m, x| m.max(x.abs()));
        }
        assert!(peak > 0.02, "imported patch silent: {peak}");
    }

    /// The noise layer of a patch that names one (LYNX's generated noise) sounds.
    #[test]
    fn chimera_noise() {
        // Breath Choir (patch 5) with the noise up, against the same with the noise muted
        let rms = |y: &[f32]| (y[9600..].iter().map(|x| x * x).sum::<f32>() / (y.len() - 9600) as f32).sqrt();
        let with = rms(&play(&[(0, 5.0), (37, 1.0)], 60, 60, 1000));
        let without = rms(&play(&[(0, 5.0), (37, 1.0), (40, 1.0)], 60, 60, 1000));
        assert!(with > without * 1.2 && with > 1e-3, "noise rms {with} vs {without}");
        assert_eq!(super::noise_layer("Brown wind").len(), 88200);
        assert_eq!(super::noise_layer("Metal hit").len(), 35280);
    }
}
