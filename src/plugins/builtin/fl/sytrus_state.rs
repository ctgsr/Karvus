// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lattice's patch format, compatible with FL Studio's Sytrus plugin state. Ported from LYNX SHARE
//! (src/core/SytrusEngine.cpp, the state reader, and src/core/SytrusBank.cpp, the patch writer;
//! AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild written from the documented
//! layout of the state (no Image-Line code or data).
//!
//! A state is a version word and a zlib stream (inflated with `miniz_oxide`). Every version FL's
//! presets use (5…25) is read into today's layout: the old operator and filter records are moved,
//! what a version did not store takes the values the plugin's own loader sets. The info text is
//! skipped. Not ported: the re-writer of old states (`upgradeState`) and LYNX's gate that refuses
//! the old factory presets its engine does not match yet (Lattice plays them as well as it can).
//!
//! `default_body` builds a patch without any FL data, with the writer of LYNX's own bank: an
//! electric piano made of two FM pairs ("Electric Tines").

/// One point of an envelope, LFO or map curve: time since the previous point, level, tension
/// and the four flag bytes (curve mode, arpeggio…).
#[derive(Clone, Copy, Default)]
pub struct Pt {
    pub dt: f64,
    pub y: f64,
    pub t: f32,
    pub fl: [u8; 4],
}

/// A point curve with its header.
#[derive(Clone)]
pub struct EnvRaw {
    pub kind: i32,
    pub ver: i32,
    pub pts: Vec<Pt>,
    pub flags: i32,
    pub on: i32,
    pub decay: i32,
    pub loop_: i32,
    pub sus: i32,
}

impl Default for EnvRaw {
    fn default() -> Self {
        Self { kind: 0, ver: 0, pts: Vec::new(), flags: 0, on: 0, decay: -1, loop_: -1, sus: -1 }
    }
}

/// An articulator: base value, envelope and LFO depths, envelope, A / D / S / R knobs, LFO (its
/// own amplitude curve, speed, tension, skew, pulse width, phase) and six maps (key, velocity,
/// Mod X, Mod Y, random, unison).
#[derive(Clone, Default)]
pub struct ArtRaw {
    pub v: i32,
    pub fl: i32,
    pub envdepth: f32,
    pub lfodepth: f32,
    pub env: EnvRaw,
    pub lfo: EnvRaw,
    pub knobs: [i32; 4],
    pub lfo_p: [i32; 4],
    pub lfo5: i32,
    pub maps: [EnvRaw; 6],
}

/// Units 0…5 are operators (`op`: the 0x828-byte operator block), 6…8 filters (`f`, the
/// waveshaper curve `shape`, `fbits`), 9 the FX unit.
#[derive(Clone)]
pub struct UnitRaw {
    pub p: [i32; 10],
    pub op: Vec<u8>,
    pub f: Vec<u8>,
    pub shape: EnvRaw,
    pub fbits: i32,
    pub art: Vec<ArtRaw>,
}

impl Default for UnitRaw {
    fn default() -> Self {
        Self { p: [0; 10], op: Vec::new(), f: Vec::new(), shape: EnvRaw::default(), fbits: -1, art: Vec::new() }
    }
}

/// Articulators per unit, and the index of each unit's first one.
pub const ARTS: [usize; 10] = [6, 6, 6, 6, 6, 6, 8, 8, 8, 2];
pub const ART_BASE: [usize; 10] = [0, 6, 12, 18, 24, 30, 36, 44, 52, 60];
pub const NUM_ARTS: usize = 62;

/// A parsed state, in today's layout.
#[derive(Clone, Default)]
pub struct StateRaw {
    pub ver: i32,
    /// The main block: 200 ints (levels, the FM / RM matrix, globals, unison, chorus, quality…)
    /// and the 162 matrix mutes at 0x320.
    pub main: Vec<u8>,
    pub p4f0: i32,
    pub b4f4: i32,
    pub b4f5: i32,
    pub b4f6: i32,
    pub b4f7: Vec<u8>,
    pub delay: [Vec<u8>; 3],
    pub rev: Vec<u8>,
    pub eqmode: i32,
    pub eq: Vec<[i32; 4]>,
    pub units: Vec<UnitRaw>,
    pub b5f18: i32,
}

impl StateRaw {
    /// Main-block int `i`.
    pub fn mget(&self, i: i32) -> i32 {
        let o = 4 * i as usize;
        if i >= 0 && o + 4 <= self.main.len() {
            i32::from_le_bytes([self.main[o], self.main[o + 1], self.main[o + 2], self.main[o + 3]])
        } else {
            0
        }
    }
    /// Matrix cell: layer 0 FM, 1 RM; row = destination, column = source; muted cells read 0.
    pub fn cell(&self, layer: usize, row: usize, col: usize) -> i32 {
        let i = layer * 81 + row * 9 + col;
        if self.ver >= 2 && 0x320 + i < self.main.len() && self.main[0x320 + i] != 0 {
            return 0;
        }
        self.mget(3 + i as i32)
    }
    pub fn b4f7at(&self, i: usize) -> i32 {
        self.b4f7.get(i).copied().unwrap_or(0) as i32
    }
}

/// An int of an operator block.
pub fn op_int(u: &UnitRaw, off: usize) -> i32 {
    match u.op.get(off..off + 4) {
        Some(b) => i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        None => 0,
    }
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
    ok: bool,
}

impl Reader<'_> {
    fn need(&mut self, k: usize) -> bool {
        if !self.ok || self.i + k > self.b.len() {
            self.ok = false;
        }
        self.ok
    }
    fn u8(&mut self) -> u8 {
        if self.need(1) {
            self.i += 1;
            self.b[self.i - 1]
        } else {
            0
        }
    }
    fn bytes4(&mut self) -> [u8; 4] {
        if self.need(4) {
            let b = &self.b[self.i..self.i + 4];
            self.i += 4;
            [b[0], b[1], b[2], b[3]]
        } else {
            [0; 4]
        }
    }
    fn i32(&mut self) -> i32 {
        i32::from_le_bytes(self.bytes4())
    }
    fn f32(&mut self) -> f32 {
        f32::from_le_bytes(self.bytes4())
    }
    fn f64(&mut self) -> f64 {
        if self.need(8) {
            let mut a = [0u8; 8];
            a.copy_from_slice(&self.b[self.i..self.i + 8]);
            self.i += 8;
            f64::from_le_bytes(a)
        } else {
            0.0
        }
    }
    fn raw(&mut self, k: usize) -> Vec<u8> {
        if !self.need(k) {
            return Vec::new();
        }
        self.i += k;
        self.b[self.i - k..self.i].to_vec()
    }
}

fn read_env(r: &mut Reader, e: &mut EnvRaw) -> bool {
    e.kind = r.i32();
    e.ver = r.i32();
    let n = r.i32();
    if !r.ok || !(0..5000).contains(&n) || e.ver < 0 || e.ver > 3 {
        r.ok = false;
        return false;
    }
    e.pts = vec![Pt::default(); n as usize];
    // a NaN level takes the previous point's (0 at the first)
    let mut prev_y = 0.0f32;
    for p in e.pts.iter_mut() {
        if e.ver < 2 {
            p.dt = if e.kind == 6 { r.f64() } else { r.f32() as f64 };
            p.y = r.f32() as f64;
            p.t = r.f32();
            if e.ver >= 1 {
                for f in p.fl.iter_mut() {
                    *f = r.u8();
                }
            }
        } else {
            p.dt = r.f64();
            p.y = r.f64();
            p.t = r.f32();
            for f in p.fl.iter_mut() {
                *f = r.u8();
            }
        }
        if (p.y as f32).is_nan() {
            p.y = prev_y as f64;
        }
        prev_y = p.y as f32;
    }
    e.flags = r.i32();
    e.on = r.i32();
    e.decay = r.i32();
    e.loop_ = r.i32();
    e.sus = r.i32();
    r.ok
}

fn read_art(r: &mut Reader, a: &mut ArtRaw) -> bool {
    a.v = r.i32();
    a.fl = r.i32();
    a.envdepth = r.f32();
    a.lfodepth = r.f32();
    if !read_env(r, &mut a.env) {
        return false;
    }
    for k in a.knobs.iter_mut() {
        *k = r.i32();
    }
    if !read_env(r, &mut a.lfo) {
        return false;
    }
    for k in a.lfo_p.iter_mut() {
        *k = r.i32();
    }
    a.lfo5 = if a.lfo.ver >= 3 { r.i32() } else { 0 };
    for m in a.maps.iter_mut() {
        if !read_env(r, m) {
            return false;
        }
    }
    r.ok
}

/// A map or waveshaper curve of an old state takes the plugin's length normalisation at load
/// (total time 1, each time rounded to float32; negative times read 0).
fn normalise_length(e: &mut EnvRaw) {
    let total: f64 = e.pts.iter().map(|p| p.dt).sum();
    if total > 0.0 && total != 1.0 {
        let scale = 1.0 / total;
        for p in e.pts.iter_mut() {
            p.dt = (p.dt * scale) as f32 as f64;
        }
    }
    for p in e.pts.iter_mut() {
        p.dt = p.dt.max(0.0);
    }
}

/// The version of a Sytrus state (its first word), when it is one Lattice reads.
fn state_version(blob: &[u8]) -> Option<i32> {
    if blob.len() < 8 {
        return None;
    }
    let v0 = u32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
    let v = if v0 > 0xffff { v0 >> 16 } else { v0 } as i32;
    // below 5 the stream is not compressed (no such state in FL's data)
    (5..=64).contains(&v).then_some(v)
}

/// Reads an FL Sytrus state (versions 5…64) into today's layout.
pub fn parse_state(blob: &[u8]) -> Option<StateRaw> {
    let v = state_version(blob)?;
    let body = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&blob[4..], 64 << 20).ok()?;
    parse_body(v, &body)
}

/// Reads the inflated body of a state of version `v`.
pub fn parse_body(v: i32, body: &[u8]) -> Option<StateRaw> {
    let mut s = StateRaw { ver: v, ..Default::default() };
    let mut r = Reader { b: body, i: 0, ok: true };
    s.main = r.raw(962);
    s.p4f0 = r.i32();
    s.b4f4 = if v > 5 { r.u8() as i32 } else { 0 };
    s.b4f5 = if v > 6 { r.u8() as i32 } else { 0 };
    s.b4f6 = if v > 12 { r.u8() as i32 } else { 0 };
    // the flag block: the loader's values, then the bytes the version stored
    s.b4f7 = vec![0, 0, 1, 0, 0, 1, 0, 1, 0];
    if v > 13 {
        let n = 1 + if v > 14 { 4 } else { 0 } + if v > 17 { 3 } else { 0 } + if v > 18 { 1 } else { 0 };
        let stored = r.raw(n);
        s.b4f7[..stored.len()].copy_from_slice(&stored);
    }
    for d in s.delay.iter_mut() {
        *d = r.raw(23);
    }
    if v < 10 {
        // no reverb before version 10: the loader's (off)
        let rv: [i32; 9] = [75, 40, 0, 40, 100, 15, 40, 2, 25];
        s.rev = rv.iter().flat_map(|x| x.to_le_bytes()).collect();
        s.rev.resize(38, 0);
    } else {
        s.rev = r.raw(0x25 + if v > 10 { 1 } else { 0 });
        s.rev.resize(38, 0);
    }
    s.eqmode = r.i32();
    for k in 0..3 {
        let mut e = [0, 0, 0, k as i32];
        for x in e.iter_mut().take(if v > 13 { 4 } else { 3 }) {
            *x = r.i32();
        }
        s.eq.push(e);
    }
    // the info text: skipped
    if v < 0x17 {
        let n = r.i32().max(0) as usize;
        r.raw(n);
    } else {
        let mut nn = r.u8() as usize;
        if nn == 255 {
            nn = r.i32().max(0) as usize;
        }
        r.raw(2 * nn);
    }
    if !r.ok {
        return None;
    }
    s.units = vec![UnitRaw::default(); 10];
    for u in 0..10 {
        let un = &mut s.units[u];
        for p in un.p.iter_mut() {
            *p = r.i32();
        }
        if u < 6 {
            if v >= 0x11 {
                un.op = r.raw(0x828);
            } else {
                // today's operator block: ratio, offset, noise, 256 harmonic levels, 256 phases, 5 shape ints, 8 flags
                let old = r.raw(if v < 8 { 0xe7 } else { 0x428 });
                if !r.ok {
                    return None;
                }
                un.op = vec![0; 0x828];
                let mut mv = |from: usize, to: usize, count: usize| un.op[to..to + count].copy_from_slice(&old[from..from + count]);
                if v < 8 {
                    // versions 5–7: 24 harmonics; the noise int and the flags sit at the end of the record
                    mv(0, 0, 8);
                    mv(0xdc, 8, 4);
                    mv(8, 0xc, 0x60);
                    mv(0x68, 0x40c, 0x60);
                    mv(0xc8, 0x80c, 0x14);
                    mv(0xe0, 0x820, 7);
                } else {
                    // versions 8–16: 128 harmonics
                    mv(0, 0, 0xc);
                    mv(0xc, 0xc, 0x200);
                    mv(0x20c, 0x40c, 0x200);
                    mv(0x40c, 0x80c, 0x1c);
                }
            }
            un.op.resize(0x828, 0);
        } else if u < 9 {
            // before version 9 the filter record is 0x29 bytes (no filter type)
            un.f = r.raw(if v < 9 { 0x29 } else { 0x30 });
            un.f.resize(0x30, 0);
            if !read_env(&mut r, &mut un.shape) {
                return None;
            }
            if v < 0x11 {
                normalise_length(&mut un.shape);
            }
            un.fbits = if v < 12 { 0 } else { r.u8() as i32 };
        }
        un.art = vec![ArtRaw::default(); ARTS[u]];
        for a in un.art.iter_mut() {
            if !read_art(&mut r, a) {
                return None;
            }
            if v < 0x11 {
                for m in a.maps.iter_mut() {
                    normalise_length(m);
                }
            }
        }
    }
    let _b500 = if v > 0x17 { r.u8() } else { 1 };
    s.b5f18 = if v > 0x18 { r.u8() as i32 } else { 0 };
    if !r.ok || s.main.len() < 962 {
        return None;
    }
    Some(s)
}

/// An FL state (version 25) holding `body`, zlib-compressed.
#[cfg(test)]
pub fn pack(body: &[u8]) -> Vec<u8> {
    let mut out = 0x0019_0003u32.to_le_bytes().to_vec();
    out.extend(miniz_oxide::deflate::compress_to_vec_zlib(body, 6));
    out
}

// ---------------------------------------------------------------------------------------------
// The patch writer of LYNX's own bank (SytrusBank.cpp): designs a patch from a few settings.

#[derive(Default)]
struct Bytes {
    b: Vec<u8>,
}

impl Bytes {
    fn i(&mut self, v: i32) {
        self.b.extend(v.to_le_bytes());
    }
    fn f(&mut self, v: f32) {
        self.b.extend(v.to_le_bytes());
    }
    fn d(&mut self, v: f64) {
        self.b.extend(v.to_le_bytes());
    }
    fn u8(&mut self, v: u8) {
        self.b.push(v);
    }
}

#[derive(Clone, Copy)]
struct Adsr {
    attack: f32,
    decay: f32,
    sustain: f32,
    release: f32,
}

const fn adsr(attack: f32, decay: f32, sustain: f32, release: f32) -> Adsr {
    Adsr { attack, decay, sustain, release }
}

#[derive(Clone)]
struct Operator {
    ratio: f32,
    shape: i32,
    volume: i32,
    tension: i32,
    pitch_range: i32,
    table: Vec<f32>,
    env_on: bool,
    env: Adsr,
    pitch_start: f32,
    pitch_time: f32,
    velocity: f32,
    lfo_depth: f32,
    pluck: bool,
}

impl Default for Operator {
    fn default() -> Self {
        Self { ratio: 1.0, shape: 0, volume: 256, tension: 0, pitch_range: 1200, table: Vec::new(), env_on: false, env: adsr(0.0, 0.5, 1.0, 0.1), pitch_start: 0.5, pitch_time: 0.0, velocity: 0.0, lfo_depth: 0.0, pluck: false }
    }
}

#[derive(Clone)]
struct Filter {
    order: i32,
    kind: i32,
    cutoff: i32,
    resonance: i32,
    env_amount: i32,
    env_on: bool,
    env: Adsr,
    lfo_depth: f32,
    lfo_speed: i32,
}

impl Default for Filter {
    fn default() -> Self {
        Self { order: 0, kind: 3, cutoff: 256, resonance: 0, env_amount: 128, env_on: false, env: adsr(0.0, 0.5, 1.0, 0.1), lfo_depth: 0.0, lfo_speed: 45000 }
    }
}

struct Design {
    op: [Operator; 6],
    filter: [Filter; 3],
    fm: [i32; 81],
    rm: [i32; 81],
    master: i32,
    pitch: i32,
    unison: i32,
    uni_pan: i32,
    uni_pitch: i32,
    uni_phase: i32,
    chorus: i32,
    delay: bool,
    reverb: bool,
    reverb_wet: i32,
    reverb_decay: i32,
    delay_time: i32,
    delay_feedback: i32,
    delay_volume: i32,
}

#[derive(Clone, Copy)]
struct Point {
    dt: f64,
    y: f64,
    tension: f32,
}

const fn pt(dt: f64, y: f64, tension: f32) -> Point {
    Point { dt, y, tension }
}

#[derive(Default)]
struct Art {
    additive: bool,
    env_on: bool,
    env: Vec<Point>,
    sustain: i32,
    decay: i32,
    lfo_depth: f32,
    velocity: f32,
    lfo_speed: i32,
}

impl Art {
    fn new() -> Self {
        Self { sustain: 2, decay: 1, lfo_speed: 45000, ..Default::default() }
    }
}

fn adsr_points(e: Adsr) -> Vec<Point> {
    vec![pt(0.0, 0.0, 0.0), pt(e.attack as f64, 1.0, 0.0), pt(e.decay as f64, e.sustain as f64, -0.3), pt(e.release as f64, 0.0, -0.3)]
}

impl Design {
    fn new() -> Self {
        Self {
            op: Default::default(),
            filter: Default::default(),
            fm: [0; 81],
            rm: [0; 81],
            master: 100,
            pitch: 0,
            unison: 1,
            uni_pan: 64,
            uni_pitch: 24,
            uni_phase: 64,
            chorus: 0,
            delay: false,
            reverb: false,
            reverb_wet: 60,
            reverb_decay: 30,
            delay_time: 144,
            delay_feedback: 50,
            delay_volume: 64,
        }
    }
    /// ±256: how much operator / filter `from` goes to `to`.
    fn modulate(&mut self, from: usize, to: usize, amount: i32) {
        self.fm[to * 9 + from] = amount;
    }
    fn out(&mut self, unit: usize, amount: i32) {
        self.fm[unit * 9 + 8] = amount;
    }
    fn fx(&mut self, unit: usize, amount: i32) {
        self.fm[unit * 9 + 7] = amount;
    }

    /// An envelope part: kind (1 envelope, 2 LFO, 3 map), version 3, points, header.
    fn part(s: &mut Bytes, kind: i32, points: &[Point], on: bool, decay: i32, sustain: i32) {
        s.i(kind);
        s.i(3);
        s.i(points.len() as i32);
        for p in points {
            s.d(p.dt);
            s.d(p.y);
            s.f(p.tension);
            for _ in 0..4 {
                s.u8(0);
            }
        }
        s.i(0);
        s.i(if on { -1 } else { 0 });
        s.i(decay);
        s.i(-1);
        s.i(sustain);
    }

    fn articulator(s: &mut Bytes, a: &Art) {
        s.i(3);
        s.f(0.0); // base
        s.f(1.0); // envelope depth
        s.f(a.lfo_depth);
        let env = if a.env.is_empty() { adsr_points(adsr(0.75, 1.5, 0.5, 0.25)) } else { a.env.clone() };
        Self::part(s, 1, &env, a.env_on, a.decay, a.sustain);
        for k in [128, 128, 0, 128] {
            s.i(k); // the articulator's A / D / S / R knobs
        }
        // the LFO's own amplitude envelope: there from the start
        Self::part(s, 2, &[pt(0.0, 1.0, 0.0), pt(0.5, 1.0, 0.0)], a.lfo_depth != 0.0, -1, 1);
        for k in [a.lfo_speed, 0, 0, 0, 0] {
            s.i(k);
        }
        let flat = if a.additive { 0.5 } else { 1.0 };
        // keyboard, velocity, Mod X, Mod Y, random, unison: neutral
        for m in 0..6 {
            if m == 1 && a.velocity > 0.0 {
                Self::part(s, 3, &[pt(0.0, flat * (1.0 - a.velocity as f64), 0.0), pt(1.0, flat, 0.0)], true, -1, -1);
            } else {
                Self::part(s, 3, &[pt(0.0, flat, 0.0), pt(1.0, flat, 0.0)], false, -1, -1);
            }
        }
    }

    fn operator_unit(s: &mut Bytes, o: &Operator) {
        for v in [0, o.volume, o.pitch_range, 0, 0, 0, 0, 0, 0, 0] {
            s.i(v);
        }
        s.i((o.ratio * 20000.0).round() as i32);
        s.i(0);
        // the noise amount (+8): none (LYNX's bank writes 128 here, which is full noise)
        s.i(0);
        for h in 0..256 {
            s.f(if o.table.is_empty() {
                if h == 0 {
                    1.0
                } else {
                    0.0
                }
            } else {
                o.table.get(h).copied().unwrap_or(0.0)
            });
        }
        for _ in 0..256 {
            s.f(0.0);
        }
        for v in [o.shape, o.tension, 0, 0, 128] {
            s.i(v);
        }
        for k in 0..8 {
            s.u8(u8::from(k == 6 && o.pluck));
        }
        // 0 panning, 1 volume, 2 input modulation, 3 pitch, 4 phase, 5 plucked damp
        for k in 0..6 {
            let mut a = Art::new();
            a.additive = k == 0 || k == 3 || k == 4;
            if k == 1 {
                a.env_on = o.env_on;
                if o.env_on {
                    a.env = adsr_points(o.env);
                }
                a.velocity = o.velocity;
            }
            if k == 3 {
                if o.pitch_time > 0.0 {
                    a.env_on = true;
                    a.env = vec![pt(0.0, o.pitch_start as f64, 0.0), pt(o.pitch_time as f64, 0.5, -0.6)];
                    a.decay = -1;
                    a.sustain = 1;
                }
                a.lfo_depth = o.lfo_depth;
            }
            Self::articulator(s, &a);
        }
    }

    fn filter_unit(s: &mut Bytes, f: &Filter) {
        for v in [f.order, f.env_amount, f.cutoff, f.resonance, 128, 0, 0, 128, 0, 0] {
            s.i(v);
        }
        s.i(0);
        for _ in 0..9 {
            s.f(0.0);
        }
        s.i(0); // no waveshaper
        s.i(f.kind);
        Self::part(s, 3, &[pt(0.0, 0.0, 0.0), pt(1.0, 1.0, 0.0)], true, -1, -1);
        s.u8(0);
        // 0 panning, 1 volume, 2 cutoff, 3 resonance, 4 low / gain, 5 band, 6 high, 7 waveshaper
        for k in 0..8 {
            let mut a = Art::new();
            a.additive = k == 0 || k == 2 || k == 3;
            if k == 2 {
                a.env_on = f.env_on;
                if f.env_on {
                    let e = f.env;
                    a.env = vec![pt(0.0, 0.5, 0.0), pt(e.attack as f64, 1.0, 0.0), pt(e.decay as f64, 0.5 + 0.5 * e.sustain as f64, -0.4), pt(e.release as f64, 0.5, -0.3)];
                }
                a.lfo_depth = f.lfo_depth;
                a.lfo_speed = f.lfo_speed;
            }
            Self::articulator(s, &a);
        }
    }

    /// The inflated state body (version 25 layout).
    fn body(&self) -> Vec<u8> {
        let mut s = Bytes::default();
        let mut main = [0i32; 200];
        main[0] = self.master;
        main[2] = self.pitch;
        for k in 0..81 {
            main[3 + k] = self.fm[k];
            main[84 + k] = self.rm[k];
        }
        main[165..173].copy_from_slice(&[128, 128, 0, 128, 128, 128, 0, 128]);
        main[173..180].copy_from_slice(&[self.unison, self.uni_pan, 128, self.uni_pitch, 0, self.uni_phase, 0]);
        main[180..189].copy_from_slice(&[0, self.chorus, 400, 300, 40, 64, 64, 100, 0]);
        main[189] = -1;
        main[190] = 256;
        main[191] = 256;
        main[195] = 0;
        main[196] = 1; // oversampling: ×1 live, ×2 export
        for v in main {
            s.i(v);
        }
        s.b.resize(962, 0); // 800 bytes of integers, then the 162 mutes
        s.i(0);
        for _ in 0..3 + 9 {
            s.u8(0);
        }
        for k in 0..3 {
            for v in [self.delay_feedback, self.delay_time, 0, self.delay_volume, 2] {
                s.i(v);
            }
            s.u8(1); // tempo
            s.u8(0); // serial
            s.u8(u8::from(k == 0 && self.delay));
        }
        for v in [120, 120, 10, 55, 80, self.reverb_decay, 100, 2, self.reverb_wet] {
            s.i(v);
        }
        s.u8(u8::from(self.reverb));
        s.u8(0);
        s.i(0); // no EQ
        for k in 0..3 {
            for v in [0, 32768, 32768, k] {
                s.i(v);
            }
        }
        s.u8(0); // no text
        for u in 0..10 {
            if u < 6 {
                Self::operator_unit(&mut s, &self.op[u]);
            } else if u < 9 {
                Self::filter_unit(&mut s, &self.filter[u - 6]);
            } else {
                for _ in 0..10 {
                    s.i(0);
                }
                let mut a = Art::new();
                a.additive = true;
                Self::articulator(&mut s, &a);
                Self::articulator(&mut s, &Art::new());
            }
        }
        s.u8(0);
        s.u8(0);
        s.b
    }
}

fn voice(shape: i32, ratio: f32, env: Adsr, volume: i32) -> Operator {
    Operator { shape, ratio, volume, env_on: true, env, ..Default::default() }
}

fn modulator(ratio: f32, env: Adsr, volume: i32, velocity: f32) -> Operator {
    let mut o = voice(0, ratio, env, volume);
    o.velocity = velocity;
    o
}

/// The patch Lattice plays without imported data (LYNX bank's "Electric Tines": two FM pairs,
/// a bright tine and a softer body, through the chorus), as an inflated version-25 body.
pub fn default_body() -> Vec<u8> {
    let keys = adsr(0.001, 1.4, 0.2, 0.3);
    let mut s = Design::new();
    s.op[0] = voice(0, 1.0, keys, 256);
    s.op[1] = modulator(14.0, adsr(0.001, 0.25, 0.0, 0.1), 256, 0.5);
    s.op[2] = voice(0, 1.0, keys, 160);
    s.op[3] = modulator(1.0, keys, 200, 0.5);
    s.modulate(1, 0, 70);
    s.modulate(3, 2, 110);
    s.out(0, 256);
    s.out(2, 256);
    s.fx(0, 120);
    s.chorus = 3;
    s.body()
}

/// The default patch, parsed.
pub fn default_state() -> StateRaw {
    parse_body(25, &default_body()).expect("the default patch reads back")
}

#[cfg(test)]
mod tests {
    /// The default body survives a compressed round trip (an FL state of version 25) unchanged.
    #[test]
    fn default_patch_round_trip() {
        let body = super::default_body();
        let st = super::pack(&body);
        let a = super::parse_state(&st).expect("packed state reads");
        let b = super::default_state();
        assert_eq!(a.main, b.main);
        assert_eq!(a.mget(0), 100);
        assert_eq!(a.cell(0, 0, 1), 70, "op 2 modulates op 1");
        assert_eq!(a.cell(0, 0, 8), 256, "op 1 to the output");
        assert_eq!(a.units.len(), 10);
        assert_eq!(a.units[0].op.len(), 0x828);
        assert_eq!(a.units[6].art.len(), 8);
        assert!(super::parse_state(&st[..st.len() / 2]).is_none(), "truncated");
        assert!(super::parse_state(&[1, 0, 0, 0, 0, 0, 0, 0]).is_none(), "version 1");
    }
}
