// SPDX-License-Identifier: AGPL-3.0-or-later
//! The effects rack of Halcyon (`harmless.rs`), compatible with the rack of FL Studio's
//! Harmless. Ported from LYNX SHARE (src/core/HarmlessFx.cpp and PlateReverb.h,
//! AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild. On the mix of all
//! voices: chorus -> delay -> plate reverb, each a fixed preset chosen by the rack's type
//! selectors (with FL's mix / level / feedback / time knobs). Not ported: the compressor,
//! which in FL is the Maximus engine loaded with preset files from an FL installation (it
//! stays off). Buffers are sized for every preset when the sample rate is set, so changing a
//! type on the audio thread never allocates.

const MAX_BLOCK: usize = 512;
const FLUSH: f32 = 5.960_464_5e-8; // 2^-24: FL's denormal guard
const PI: f64 = std::f64::consts::PI;

fn f32r(x: f64) -> f32 {
    x as f32
}

fn rint(x: f64) -> f64 {
    x.round_ties_even()
}

/// (11^x - 1) / 10, exactly 1 at x = 1 (ln 11 as a float).
pub(super) fn g11(x: f32) -> f32 {
    if x == 1.0 {
        return 1.0;
    }
    f32r(((x as f64 * (11f64.ln() as f32) as f64).exp() - 1.0) * 0.1f32 as f64)
}

/// 1 - (5^x - 1) / 4 (chorus dry and wet gains).
fn g5(x: f32) -> f32 {
    f32r(1.0 - f32r((x as f64 * 5f64.ln()).exp() - 1.0) as f64 * 0.25)
}

#[derive(Clone, Copy)]
struct Ramp {
    start: f64,
    step: f64,
    end: f64,
}

fn ramp(cur: f64, target: f64, n: usize, max_step: f64) -> Ramp {
    let d = f32r(target - cur) as f64;
    if d == 0.0 {
        return Ramp { start: cur, step: 0.0, end: cur };
    }
    let mut step = f32r(d / n as f64) as f64;
    let mut end = target;
    if step.abs() > max_step {
        step = max_step.copysign(step);
        end = f32r(cur + step * n as f64) as f64;
    }
    Ramp { start: cur, step, end }
}

// ------------------------------------------------------------------------------ chorus

#[derive(Clone, Copy, Default)]
struct Tap {
    ch: usize,
    gl: f32,
    gr: f32,
    p3: f32,
    p8: f32,
    p9: f32,
    p10: f32,
    phase: u32,
    inc: u32,
}

const CHORUS_REC: [[i32; 6]; 8] = [[4, 512, 768, 8, 128, -32], [5, 1024, 856, 0, 128, 68], [7, 512, 512, 128, 128, 54], [6, 561, 854, 0, 0, 38], [1, 136, 312, 0, 0, 128], [2, 86, 632, 0, 0, 0], [1, 42, 944, 0, 0, -22], [9, 81, 170, 0, 0, -66]];

/// The shared library's chorus: 2·N modulated taps over the input history.
struct Chorus {
    taps: [Tap; 18],
    count: usize,
    dry: f32,
    max_delay: i32,
    ring_l: Vec<f32>,
    ring_r: Vec<f32>,
    mask: i32,
    w: i32,
}

impl Chorus {
    fn new() -> Self {
        Self { taps: [Tap::default(); 18], count: 0, dry: 1.0, max_delay: 0, ring_l: Vec::new(), ring_r: Vec::new(), mask: 0, w: 0 }
    }

    /// Taps, dry gain and the delay reach of a preset (no buffers touched).
    #[allow(clippy::too_many_arguments)]
    fn design(&mut self, n: i32, depth: f32, speed: f32, dly: f32, spread: f32, cross: f32, dry_gain: f32, vol: f32, fs: f64) {
        const Q: [f32; 20] = [0.967, 1.039, 1.021, 0.1013, 0.977, 1.033, 0.997, 0.971, 1.061, 0.947, 1.031, 0.1009, 1.063, 0.953, 0.991, 1.049, 0.983, 1.051, 1.019, 1.069];
        let n = n.max(1);
        self.dry = dry_gain;
        let a = f32r((11f64.powf(depth as f64) - 1.0) * (1092.5 / 10.0));
        let b = (2147483648.0 / (f32r(101f64.powf(f32r((1.0f32 - speed) as f64) as f64) - 1.0) as f64 * 75000.0 + 50000.0)) * 500.0;
        let c = f32r((11f64.powf(dly as f64) - 1.0) * (4410.0 / 10.0));
        let sg = f32r(1001f64.powf(spread as f64) - 1.0) / 1000.0f32;
        let mixf = |x: f64, y: f64| x * sg as f64 + y * (1.0 - sg as f64);
        let fsr = f32r(44100.0 / fs);
        let mut sum_abs = 0.0f32;
        let mut mx = 0.0f32;
        self.count = 0;
        for i in 0..2 * n {
            let mut t = Tap::default();
            let f;
            let mut ph = 0u32;
            if i < n {
                f = i as f32;
                t.ch = 0;
            } else {
                f = (2 * n - 1 - i) as f32;
                t.ch = 1;
                ph = 0x8000_0000;
            }
            let wv = 1.0f32 - f / n as f32;
            let rr = Q[(i % 20) as usize];
            let dv = f32r(mixf((rr * rr) as f64, 1.0));
            let (mut gl, mut gr) = (1.0f32, cross * wv);
            if t.ch == 1 {
                std::mem::swap(&mut gl, &mut gr);
            }
            sum_abs = f32r(sum_abs as f64 + (gl as f64).abs() + (gr as f64).abs());
            let mut p0 = a * wv + 10.0;
            let d11 = mixf(b * dv as f64 / p0 as f64, b / (a + 10.0) as f64);
            let mut p3 = f32r(mixf(((c * wv) * dv) as f64, c as f64));
            ph = ph.wrapping_add(((rint(((wv * sg) * 2147483648.0f32) as f64 / 256.0) as i64) << 8) as u32);
            t.phase = ph;
            t.inc = rint(d11 * fsr as f64) as i64 as u32;
            p0 /= fsr;
            let mut t3 = p3 / fsr;
            if !(t3 > 8.0) {
                t3 = 8.0;
            }
            p3 = p0 + t3;
            if p3 + p0 > mx {
                mx = p3 + p0;
            }
            let qq = ((p0 * 4.0f32) as f64).sqrt();
            t.gl = gl;
            t.gr = gr;
            t.p3 = p3;
            t.p8 = f32r(qq / 2147483648.0);
            t.p9 = f32r(qq);
            t.p10 = f32r(qq / 2.0);
            self.taps[self.count] = t;
            self.count += 1;
        }
        let inner = f32r(1001f64.powf((1.0f32 - 1.0f32 / sum_abs) as f64) - 1.0);
        let norm = f32r((1.0f32 - f32r(inner as f64 / 1000.0)) as f64 * vol as f64);
        for t in &mut self.taps[..self.count] {
            t.gl *= norm;
            t.gr *= norm;
        }
        self.max_delay = rint(mx as f64) as i32 + 8;
    }

    fn preset(&mut self, kind: i32, mix: f32, fs: f64) {
        let r = CHORUS_REC[(kind.clamp(1, 8) - 1) as usize];
        self.design(r[0], r[1] as f32 * 0.000_976_562_5, r[2] as f32 * 0.000_976_562_5, r[3] as f32 * 0.007_812_5, r[4] as f32 * 0.007_812_5, r[5] as f32 * 0.007_812_5, g5(mix), g5(f32r(1.0 - mix as f64)), fs);
    }

    fn ring_size(&self) -> usize {
        let mut size = 1usize;
        while size < self.max_delay as usize + MAX_BLOCK + 8 {
            size <<= 1;
        }
        size
    }

    /// Buffers large enough for every preset at this rate.
    fn allocate(&mut self, fs: f64) {
        let mut most = 1;
        for k in 1..=8 {
            self.preset(k, 0.5, fs);
            most = most.max(self.ring_size());
        }
        self.ring_l = vec![0.0; most];
        self.ring_r = vec![0.0; most];
    }

    fn prepare(&mut self, kind: i32, mix: f32, fs: f64) {
        self.preset(kind, mix, fs);
        let size = self.ring_size().min(self.ring_l.len());
        self.ring_l[..size].fill(0.0);
        self.ring_r[..size].fill(0.0);
        self.mask = size as i32 - 1;
        self.w = 0;
    }

    fn advance(&mut self, n: usize) {
        for t in &mut self.taps[..self.count] {
            t.phase = t.phase.wrapping_add(t.inc.wrapping_mul(n as u32));
        }
    }

    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32], n: usize) {
        let m = self.mask;
        for i in 0..n {
            let at = ((self.w + i as i32) & m) as usize;
            self.ring_l[at] = in_l[i];
            self.ring_r[at] = in_r[i];
        }
        out_l[..n].fill(0.0);
        out_r[..n].fill(0.0);
        let mut first = true;
        for t in &mut self.taps[..self.count] {
            let ring = if t.ch == 1 { &self.ring_r } else { &self.ring_l };
            let mut ph = t.phase;
            for i in 0..n {
                let sp = ph as i32 as f64;
                let mut v = (sp * t.p8 as f64).abs() - t.p10 as f64;
                v = (t.p9 as f64 - v.abs()) * v + t.p3 as f64;
                ph = ph.wrapping_add(t.inc);
                let k = v as i32;
                let at = self.w + i as i32 - k;
                let a = ring[(at & m) as usize] as f64;
                let b = ring[((at - 1) & m) as usize] as f64;
                let s = (b - a) * (v - k as f64) + a;
                if first {
                    out_l[i] = (s * t.gl as f64) as f32;
                    out_r[i] = (s * t.gr as f64) as f32;
                } else {
                    out_l[i] = (s * t.gl as f64 + out_l[i] as f64) as f32;
                    out_r[i] = (s * t.gr as f64 + out_r[i] as f64) as f32;
                }
            }
            t.phase = ph;
            first = false;
        }
        self.w = (self.w + n as i32) & m;
    }
}

// ------------------------------------------------------------------------------ delay

/// Delay records: stereo offset in ms (sign = side), ping-pong.
const DELAY_REC: [[i32; 2]; 3] = [[0, 0], [1, 2], [-20, 2]];
/// The slowest tempo the delay line is sized for (slower tempos shorten the delay).
const DELAY_MIN_BPM: f64 = 20.0;

struct Delay {
    l: Vec<f32>,
    r: Vec<f32>,
    s: usize,
    rp: usize,
    d: usize,
    o_l: usize,
    o_r: usize,
    ping_pong: bool,
    vol: f32,
    fb: f32,
    cur: f64,
    max_step: f64,
}

impl Delay {
    fn new() -> Self {
        Self { l: Vec::new(), r: Vec::new(), s: 1, rp: 0, d: 1, o_l: 0, o_r: 0, ping_pong: false, vol: 0.0, fb: 0.0, cur: 0.0, max_step: 0.001 }
    }

    fn allocate(&mut self, fs: f64) {
        let d = rint(384.0 * fs * 0.3125 / DELAY_MIN_BPM) as usize;
        let o = rint(20.0 * 0.001 * fs) as usize;
        let cap = d + o + MAX_BLOCK + 8;
        self.l = vec![0.0; cap];
        self.r = vec![0.0; cap];
    }

    fn prepare(&mut self, kind: i32, vol_knob: i32, fb_knob: i32, time: i32, fs: f64, bpm: f64) {
        let rc = DELAY_REC[(kind.clamp(1, 3) - 1) as usize];
        let o = rint(rc[0].abs() as f64 * 0.001 * fs) as usize;
        self.o_l = 0;
        self.o_r = 0;
        if rc[0] > 0 {
            self.o_r = o;
        } else {
            self.o_l = o;
        }
        self.ping_pong = rc[1] != 0;
        let cap = self.l.len();
        self.d = (rint(time as f64 * fs * 0.3125 / bpm.max(1.0)) as i64).max(1) as usize;
        self.d = self.d.min(cap.saturating_sub(o + MAX_BLOCK + 8)).max(1);
        self.vol = g11(vol_knob as f32 * 0.001);
        self.fb = fb_knob as f32 * 0.001;
        self.cur = self.fb as f64;
        self.max_step = f32r(0.001 * 44100.0 / fs) as f64;
        self.s = (self.d + o + MAX_BLOCK + 8).min(cap);
        self.rp = 0;
        self.l[..self.s].fill(0.0);
        self.r[..self.s].fill(0.0);
    }

    fn write(&mut self, in_l: &[f32], in_r: &[f32], n: usize) {
        let w = self.rp + self.d;
        for i in 0..n {
            let a = &mut self.l[(w + self.o_l + i) % self.s];
            *a += in_l[i] * self.vol;
            let b = &mut self.r[(w + self.o_r + i) % self.s];
            *b += in_r[i] * self.vol;
        }
    }

    fn advance(&mut self, n: usize) {
        self.cur = ramp(self.cur, self.fb as f64, n, self.max_step).end;
    }

    fn process(&mut self, out_l: &mut [f32], out_r: &mut [f32], n: usize) {
        let rr = ramp(self.cur, self.fb as f64, n, self.max_step);
        self.cur = rr.end;
        let mut g = rr.start;
        for i in 0..n {
            let rp = self.rp;
            let (a, b) = (self.l[rp], self.r[rp]);
            self.l[rp] = 0.0;
            self.r[rp] = 0.0;
            let w = (rp + self.d) % self.s;
            let (fl, fr) = if self.ping_pong {
                out_l[i] = b;
                out_r[i] = a;
                (b, a)
            } else {
                out_l[i] = a;
                out_r[i] = b;
                (a, b)
            };
            let u = (fl as f64 * g + self.l[w] as f64) as f32;
            let v = (fr as f64 * g + self.r[w] as f64) as f32;
            self.l[w] = if u.abs() < FLUSH { 0.0 } else { u };
            self.r[w] = if v.abs() < FLUSH { 0.0 } else { v };
            g += rr.step;
            self.rp += 1;
            if self.rp >= self.s {
                self.rp = 0;
            }
        }
    }
}

// ------------------------------------------------------------------------------ plate reverb

const LINES: [i32; 12] = [142, 107, 379, 277, 672, 4453, 1800, 3720, 908, 4217, 2656, 3163];
const TAPS_L: [i32; 7] = [266, 2974, 1913, 2496, 1690, 187, 1566];
const TAPS_R: [i32; 7] = [353, 3627, 1728, 3173, 1811, 335, 621];
const COLOUR_FACTOR: [f64; 5] = [0.2, 0.6, 1.0, 1.5, 3.0];
/// Reverb records: lowcut Hz, highcut ×100 Hz, predelay, room, diffusion, decay ×0.1 s,
/// damping ×100 Hz, colour.
const REVERB_REC: [[i32; 8]; 6] = [[75, 40, 0, 40, 100, 15, 40, 2], [0, 115, 18, 40, 100, 22, 50, 2], [34, 21, 27, 90, 100, 45, 31, 3], [400, 60, 31, 60, 65, 23, 37, 1], [100, 36, 0, 35, 100, 6, 36, 2], [100, 60, 0, 17, 100, 5, 30, 2]];

/// FL's shared plate reverb: mono in, four input diffusers, predelay, a figure-eight tank and
/// seven output taps per side, all in f32.
struct Plate {
    buf: [Vec<f32>; 12],
    l: [i32; 12],
    p: [i32; 12],
    tl: [i32; 7],
    tr: [i32; 7],
    pre: Vec<f32>,
    pre_len: usize,
    pp: usize,
    c_hc: f32,
    c_lc: f32,
    c_damp: f32,
    c_in: f32,
    c1: f32,
    c2: f32,
    g: f32,
    c48: f32,
    c44: f32,
    s10: f32,
    s14: f32,
    s18: f32,
    s3c: f32,
    s40: f32,
    s4c: f32,
    s50: f32,
    s54: f32,
    s58: f32,
}

fn muldiv(a: i64, b: i64, c: i64) -> i32 {
    ((a * b) / c) as i32
}

impl Plate {
    fn new() -> Self {
        Self {
            buf: Default::default(),
            l: [1; 12],
            p: [0; 12],
            tl: [0; 7],
            tr: [0; 7],
            pre: Vec::new(),
            pre_len: 1,
            pp: 0,
            c_hc: 1.0,
            c_lc: 0.0,
            c_damp: 1.0,
            c_in: 0.0,
            c1: 0.0,
            c2: 0.0,
            g: 0.0,
            c48: 0.0,
            c44: 0.0,
            s10: 0.0,
            s14: 0.0,
            s18: 0.0,
            s3c: 0.0,
            s40: 0.0,
            s4c: 0.0,
            s50: 0.0,
            s54: 0.0,
            s58: 0.0,
        }
    }

    fn line_lengths(room: i32, rate: i64) -> [i32; 12] {
        let sc = muldiv(rate, room as i64 + 15, 115);
        let mut l = [0; 12];
        for i in 0..12 {
            l[i] = muldiv(LINES[i] as i64, sc as i64, 20000).max(1);
        }
        l
    }

    fn pre_samples(kind: usize, rate: i64) -> i32 {
        rint(REVERB_REC[kind][2] as f64 * rate as f64 / 384.0) as i32
    }

    /// Lines long enough for every preset at this rate.
    fn allocate(&mut self, fs: f64) {
        let rate = fs as i64;
        let mut most = [1i32; 12];
        let mut pre = 1;
        for (k, r) in REVERB_REC.iter().enumerate() {
            let l = Self::line_lengths(r[3], rate);
            for i in 0..12 {
                most[i] = most[i].max(l[i]);
            }
            pre = pre.max(Self::pre_samples(k, rate));
        }
        for i in 0..12 {
            self.buf[i] = vec![0.0; most[i] as usize];
        }
        self.pre = vec![0.0; pre.max(1) as usize];
    }

    fn prepare(&mut self, kind: i32, fs: f64) {
        let k = (kind.clamp(1, 6) - 1) as usize;
        let r = REVERB_REC[k];
        let rate = fs as i64;
        let (lowcut, highcut, room, diffusion, damping, colour) = (r[0] as f32, r[1] as f32, r[3], r[4], r[6] as f32, r[7]);
        let pre_s = Self::pre_samples(k, rate);
        let decay = f32r(r[5] as f64 * rate as f64 / 10.0) as f64;
        let f17 = f32r(1.0 / rate as f64) as f64;
        let half = f32r(rate as f64 * 0.5) as f64;
        self.c_lc = 0.0;
        if lowcut != 0.0 {
            let t = f32r(((lowcut as f64).min(half) * PI * f17).tan()) as f64;
            self.c_lc = f32r((t - 1.0) / (t + 1.0));
        }
        let lp = |v: f32| {
            if v == 0.0 {
                return 1.0f32;
            }
            let x = f32r(2.0 - ((v as f64).min(half) * 628.318_530_717_958_7 * f17).cos()) as f64;
            f32r(1.0 - (x - (x * x - 1.0).sqrt()))
        };
        self.c_hc = lp(highcut);
        self.c_damp = lp(damping);
        self.l = Self::line_lengths(room, rate);
        let sc = muldiv(rate, room as i64 + 15, 115) as i64;
        for i in 0..7 {
            self.tl[i] = muldiv(TAPS_L[i] as i64, sc, 20000);
            self.tr[i] = muldiv(TAPS_R[i] as i64, sc, 20000);
        }
        let dv = f32r(diffusion as f64 * 0.01) as f64;
        let f13 = f32r(f17 * 0.5) as f64;
        self.c_in = 0.0;
        self.c1 = 0.0;
        self.c2 = 0.0;
        if dv != 0.0 {
            let e = |a: i32, b: i32, k: f64| f32r((0.001f64.ln() * f32r((a + b) as f64 * f13) as f64 / (dv * k)).exp());
            self.c_in = e(self.l[0], self.l[1], 0.07);
            self.c1 = e(self.l[4], self.l[8], 0.35);
            self.c2 = e(self.l[6], self.l[10], 0.51);
        }
        let ssum = (self.l[5] + self.l[7] + self.l[9] + self.l[11]) as f64;
        self.g = f32r((0.001f64.ln() * ssum / decay).exp().powf(0.25));
        let d2 = f32r(decay * COLOUR_FACTOR[colour.clamp(0, 4) as usize]) as f64;
        let mut r2 = f32r(f32r((0.001f64.ln() * ssum / d2).exp().powf(0.25)) as f64 / self.g as f64) as f64;
        self.c48 = f32r((r2 - 1.0) * 0.5);
        if r2 > 1.0 {
            r2 = 1.0;
        }
        let t = f32r((500.0 * PI * f17).tan()) as f64;
        self.c44 = f32r((t - r2) / (t + r2));
        // zeroed lines
        for i in 0..12 {
            let n = (self.l[i] as usize).min(self.buf[i].len());
            self.l[i] = n as i32;
            self.buf[i][..n].fill(0.0);
            self.p[i] = 0;
        }
        self.pre_len = (pre_s.max(1) as usize).min(self.pre.len());
        self.pre[..self.pre_len].fill(0.0);
        self.pp = 0;
        self.s10 = 0.0;
        self.s14 = 0.0;
        self.s18 = 0.0;
        self.s3c = 0.0;
        self.s40 = 0.0;
        self.s4c = 0.0;
        self.s50 = 0.0;
        self.s54 = 0.0;
        self.s58 = 0.0;
    }

    fn step(&mut self, i: usize) {
        let p = &mut self.p[i];
        *p = if *p > 0 { *p - 1 } else { self.l[i] - 1 };
    }

    fn ap(&mut self, i: usize, v: f32, c: f32) -> f32 {
        let at = self.p[i] as usize;
        let w = self.buf[i][at] - c * v;
        self.buf[i][at] = c * w + v;
        self.step(i);
        w
    }

    fn dl(&mut self, i: usize, v: f32) -> f32 {
        let at = self.p[i] as usize;
        let r = self.buf[i][at];
        self.buf[i][at] = v;
        self.step(i);
        r
    }

    fn tap(&self, i: usize, off: i32) -> f32 {
        let k = off + self.p[i];
        self.buf[i][(if k >= self.l[i] { k - self.l[i] } else { k }) as usize]
    }

    fn process(&mut self, x: &[f32], out_l: &mut [f32], out_r: &mut [f32], n: usize) {
        let g = self.g;
        let t1 = 1.0f32 - g;
        let (w74, w6c, w78, w68, w70) = (t1 * 0.6 + g, t1 * 0.25 + g, t1 * 0.7 + g, t1 * 0.2 + g, t1 * 0.5 + g);
        for i in 0..n {
            let mut a = ((x[i] + 1.0e-30) - self.s10) * self.c_hc + self.s10;
            self.s10 = a;
            let h = (a - self.s14) * self.c_lc + self.s18;
            self.s18 = a;
            self.s14 = h;
            if self.c_lc != 0.0 {
                a = (a - h) * 0.5 + 1.0e-30;
            }
            for k in 0..4 {
                a = self.ap(k, a, self.c_in);
            }
            let z = self.pre[self.pp];
            self.pre[self.pp] = a;
            self.pp = if self.pp > 0 { self.pp - 1 } else { self.pre_len - 1 };
            // half 1
            let mut u = self.buf[11][self.p[11] as usize] * g;
            let mut f = (u - self.s50) * self.c44 + self.s4c;
            self.s4c = u;
            self.s50 = f;
            let mut v = (((f + u) * self.c48 + u + z) - self.s3c) * self.c_damp + self.s3c;
            self.s3c = v;
            let mut w = self.ap(4, v, self.c1);
            let mut r = self.dl(5, w) * g;
            let mut w2 = self.ap(6, r, self.c2);
            self.buf[7][self.p[7] as usize] = w2;
            self.step(7);
            // half 2
            u = self.buf[7][self.p[7] as usize] * g;
            f = (u - self.s58) * self.c44 + self.s54;
            self.s54 = u;
            self.s58 = f;
            v = (((f + u) * self.c48 + u + z) - self.s40) * self.c_damp + self.s40;
            self.s40 = v;
            w = self.ap(8, v, self.c1);
            r = self.dl(9, w) * g;
            w2 = self.ap(10, r, self.c2);
            self.buf[11][self.p[11] as usize] = w2;
            self.step(11);
            let (tl, tr) = (self.tl, self.tr);
            out_l[i] = (((self.tap(9, tl[0]) - w6c * self.tap(9, tl[1])) - w78 * self.tap(10, tl[2])) - w68 * self.tap(11, tl[3])) + w74 * self.tap(5, tl[4]) + self.tap(6, tl[5]) + w70 * self.tap(7, tl[6]);
            out_r[i] = ((((w6c * self.tap(5, tr[1]) + self.tap(5, tr[0])) - w78 * self.tap(6, tr[2])) - w68 * self.tap(7, tr[3])) - w74 * self.tap(9, tr[4])) + self.tap(10, tr[5]) + w70 * self.tap(11, tr[6]);
        }
    }
}

// ------------------------------------------------------------------------------ the rack

/// The whole rack of one instance. `allocate` (sample rate) sizes every buffer; `prepare`
/// picks the presets without allocating.
pub(super) struct Rack {
    chorus: Chorus,
    delay: Delay,
    reverb: Plate,
    has_chorus: bool,
    has_delay: bool,
    has_reverb: bool,
    wet: f32,
    tail: i64,
    tail_length: i64,
    quiet_for: i64,
    quiet_needed: i64,
    on: bool,
    scratch_l: [f32; MAX_BLOCK],
    scratch_r: [f32; MAX_BLOCK],
    mono: [f32; MAX_BLOCK],
}

impl Rack {
    pub fn new() -> Self {
        Self {
            chorus: Chorus::new(),
            delay: Delay::new(),
            reverb: Plate::new(),
            has_chorus: false,
            has_delay: false,
            has_reverb: false,
            wet: 0.0,
            tail: 0,
            tail_length: 0,
            quiet_for: 0,
            quiet_needed: 0,
            on: false,
            scratch_l: [0.0; MAX_BLOCK],
            scratch_r: [0.0; MAX_BLOCK],
            mono: [0.0; MAX_BLOCK],
        }
    }

    pub fn allocate(&mut self, fs: f64) {
        self.chorus.allocate(fs);
        self.delay.allocate(fs);
        self.reverb.allocate(fs);
        self.on = false;
    }

    /// `p`: the 100 parameters (90…98 are the rack's).
    pub fn prepare(&mut self, p: &[i32; 100], fs: f64, bpm: f64) {
        self.has_chorus = p[90] > 0;
        self.has_delay = p[92] > 0;
        self.has_reverb = p[96] > 0;
        if self.has_chorus {
            self.chorus.prepare(p[90], p[91] as f32 * 0.001, fs);
        }
        if self.has_delay {
            self.delay.prepare(p[92], p[93], p[94], p[95], fs, bpm);
        }
        if self.has_reverb {
            self.reverb.prepare(p[96], fs);
        }
        self.wet = f32r(g11(p[97] as f32 * 0.001) as f64 * 0.5);
        self.on = self.has_chorus || self.has_delay || self.has_reverb;
        self.tail_length = rint(fs * 0.004) as i64 + if self.has_chorus { MAX_BLOCK as i64 + self.chorus.max_delay as i64 } else { 0 };
        self.tail = 0;
        self.quiet_needed = (0.25 * fs) as i64
            + if self.has_chorus { self.chorus.max_delay as i64 } else { 0 }
            + if self.has_delay { self.delay.d as i64 * 2 + self.delay.o_l as i64 + self.delay.o_r as i64 } else { 0 }
            + if self.has_reverb { self.reverb.pre_len as i64 + self.reverb.l[5] as i64 + self.reverb.l[9] as i64 } else { 0 };
        self.quiet_for = self.quiet_needed;
    }

    pub fn enabled(&self) -> bool {
        self.on
    }

    pub fn quiet(&self) -> bool {
        !self.on || self.quiet_for >= self.quiet_needed
    }

    /// In place on the mix of one block (n <= MAX_BLOCK); `voices`: voices existed this block.
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32], n: usize, voices: bool) {
        if !self.on || n == 0 {
            return;
        }
        if voices {
            self.tail = self.tail_length;
        } else if self.tail > 0 {
            self.tail -= n as i64;
        }
        if self.has_chorus {
            if self.tail < 1 {
                self.chorus.advance(n);
            } else {
                self.chorus.process(left, right, &mut self.scratch_l, &mut self.scratch_r, n);
                let dry = self.chorus.dry;
                if dry != 1.0 {
                    for i in 0..n {
                        left[i] *= dry;
                        right[i] *= dry;
                    }
                }
                for i in 0..n {
                    left[i] += self.scratch_l[i];
                    right[i] += self.scratch_r[i];
                }
            }
        }
        if self.has_delay {
            if self.tail > 0 {
                self.delay.write(left, right, n);
            }
            self.delay.process(&mut self.scratch_l, &mut self.scratch_r, n);
            for i in 0..n {
                left[i] += self.scratch_l[i];
                right[i] += self.scratch_r[i];
            }
        }
        if self.has_reverb {
            for i in 0..n {
                self.mono[i] = left[i] + right[i];
            }
            self.reverb.process(&self.mono, &mut self.scratch_l, &mut self.scratch_r, n);
            for i in 0..n {
                left[i] += self.scratch_l[i] * self.wet;
                right[i] += self.scratch_r[i] * self.wet;
            }
        }
        let mut peak = 0.0f32;
        for i in 0..n {
            peak = peak.max(left[i].abs().max(right[i].abs()));
        }
        if voices || peak > 1.0e-7 {
            self.quiet_for = 0;
        } else {
            self.quiet_for += n as i64;
        }
    }

    /// No voices and the rack is quiet: only its free-running phases advance.
    pub fn advance(&mut self, n: usize) {
        if !self.on || n == 0 {
            return;
        }
        if self.tail > 0 {
            self.tail -= n as i64;
        }
        if self.has_chorus {
            self.chorus.advance(n);
        }
        if self.has_delay {
            self.delay.advance(n);
        }
    }
}
