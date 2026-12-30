//! Playing the partials (or notes) on the waveform.
//!
//! Frames go in blocks: the fit runs on all cores, then peaks are linked into voices in order,
//! then the voices play side by side in groups of a fixed size. So the sound is the same
//! whatever the number of cores.

use super::analyze::{in_chunks, Analysis, Kind, NB};
use super::carrier::{Osc, OscKind, TABLE};
use super::fft::{inverse, to_signal, C64};
use super::settings::{Band, Knobs, ScanBy, Setup};
use super::{Ctl, TNote};
use rayon::prelude::*;
use std::f64::consts::TAU;
use std::sync::Arc;

/// A waveform for the partials from `lo` to `hi` Hz.
pub struct ZoneOsc {
    pub osc: Arc<Osc>,
    pub lo: f64,
    pub hi: f64,
}

pub struct Oscs {
    pub main: Arc<Osc>,
    pub zones: Vec<ZoneOsc>,
}

impl Oscs {
    fn pick(&self, f: f64) -> &Osc {
        self.zones.iter().find(|z| f >= z.lo && f < z.hi).map_or(&*self.main, |z| &*z.osc)
    }
}

/// The beat grid in samples: a step starts at `origin` + k * `len`.
#[derive(Clone, Copy, Debug)]
pub struct Steps {
    pub len: f64,
    pub origin: f64,
}

/// What stays the same for a whole render.
struct Cx<'a> {
    k: &'a Knobs,
    pos: f64,
    sr: f64,
    length: usize,
    lock: bool,
    grid: Option<Steps>,
    fmax: f64,
}

/// One partial playing.
struct Voice<'a> {
    id: u32,
    osc: &'a Osc,
    f: f64,
    a: f64,
    p: f64,
    th: f64,
    pos: f64,
    age: f64,
    /// (where the grain starts in the sample, samples played)
    grains: Vec<(f64, f64)>,
    next_grain: f64,
    ended: bool,
    // for linking: pitch in octaves, and as it will be after the steps so far
    lf: f64,
    last: f64,
    steps: Vec<Step>,
}

/// Where a voice goes in one frame.
#[derive(Clone, Copy)]
struct Step {
    /// Frame, counted in the block.
    fi: usize,
    f: f64,
    a: f64,
    th: Option<f64>,
    p: f64,
}

impl<'a> Voice<'a> {
    fn new(id: u32, osc: &'a Osc, f: f64, th: f64, p: f64) -> Self {
        Self { id, osc, f, a: 0.0, p, th, pos: osc.start as f64, age: 0.0, grains: vec![], next_grain: 0.0, ended: false, lf: f.log2(), last: f, steps: vec![] }
    }
}

/// Peaks of one frame, the loudest first.
#[derive(Default)]
struct Peaks {
    fr: Vec<f32>,
    am: Vec<f32>,
    ph: Vec<f32>,
    pn: Vec<f32>,
}

impl Peaks {
    fn of(an: &Analysis, f: usize) -> Self {
        let r = an.off[f]..an.off[f + 1];
        Self { fr: an.freqs[r.clone()].to_vec(), am: an.amps[r.clone()].to_vec(), ph: an.phases[r.clone()].to_vec(), pn: an.pans.as_ref().map_or_else(|| vec![0.5; r.len()], |p| p[r.clone()].to_vec()) }
    }
    fn picked(&self, idx: &[usize]) -> Self {
        let get = |v: &[f32]| idx.iter().map(|i| v[*i]).collect();
        Self { fr: get(&self.fr), am: get(&self.am), ph: get(&self.ph), pn: get(&self.pn) }
    }
    fn within(self, b: &Band) -> Self {
        let idx: Vec<usize> = (0..self.fr.len()).filter(|i| b.keeps(self.fr[*i] as f64)).collect();
        self.picked(&idx)
    }

    /// Every oscillator brings harmonics of its own. From the loudest peak on, each is taken as
    /// a fundamental at the level that fits the target best at all the harmonics of its
    /// waveform, and what it covers of the other peaks isn't played again.
    fn fitted(self, oscs: &Oscs, fmax: f64, bin_hz: f64) -> Self {
        const SINE: [f64; 2] = [0.0, 1.0];
        let n = self.fr.len();
        if n == 0 {
            return self;
        }
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|a, b| self.fr[*a].total_cmp(&self.fr[*b]));
        let sf: Vec<f64> = order.iter().map(|i| self.fr[*i] as f64).collect();
        let mut left: Vec<f64> = self.am.iter().map(|a| *a as f64).collect();
        let mut got: Vec<(usize, f64)> = Vec::new();
        let mut hits: Vec<(usize, f64)> = Vec::new();
        for i in 0..n {
            if left[i] <= self.am[i] as f64 * 0.1 {
                continue;
            }
            let f = self.fr[i] as f64;
            let t = &oscs.pick(f).tmpl;
            let t: &[f64] = if t.len() > 2 { t } else { &SINE };
            let most = (t.len() - 1).min((fmax / f).floor() as usize).max(1);
            let (mut num, mut den) = (0.0, 0.0);
            hits.clear();
            for (h, &c) in t.iter().enumerate().take(most + 1).skip(1) {
                den += c * c;
                if c < 1e-3 {
                    continue;
                }
                let want = h as f64 * f;
                // about 36 cents either way
                let tol = (want * 0.021).max(1.5 * bin_hz);
                let mut j = sf.partition_point(|v| *v < want).min(n - 1);
                if j > 0 && (sf[j - 1] - want).abs() < (sf[j] - want).abs() {
                    j -= 1;
                }
                if (sf[j] - want).abs() <= tol {
                    num += c * left[order[j]];
                    hits.push((order[j], c));
                }
            }
            if den <= 0.0 || num <= 0.0 {
                continue;
            }
            let a = num / den;
            for (j, c) in &hits {
                left[*j] = (left[*j] - a * c).max(0.0);
            }
            left[i] = 0.0;
            got.push((i, a));
        }
        got.sort_by(|u, v| v.1.total_cmp(&u.1));
        let mut out = self.picked(&got.iter().map(|g| g.0).collect::<Vec<_>>());
        out.am = got.iter().map(|g| g.1 as f32).collect();
        out
    }
}

/// 0..1, always the same for the same two numbers.
fn hash01(a: u32, b: i64) -> f64 {
    let mut h = a.wrapping_mul(374761393) ^ (b as u32).wrapping_mul(668265263);
    h = (h ^ (h >> 13)).wrapping_mul(1274126177);
    h ^= h >> 16;
    h as f64 / 4294967296.0
}

/// Steps of the grid that start in `n` samples from `s0`: (sample from there, number).
fn bounds(c: &Cx, s0: i64, n: usize) -> Vec<(usize, i64)> {
    let Some(g) = c.grid.filter(|_| c.k.retrig > 0.0) else { return vec![] };
    let mut k = ((s0 as f64 - g.origin) / g.len).ceil() as i64;
    let mut out = Vec::new();
    loop {
        let s = (k as f64 * g.len + g.origin).round() as i64;
        if s >= s0 + n as i64 {
            return out;
        }
        if s >= s0 {
            out.push(((s - s0) as usize, k));
        }
        k += 1;
    }
}

fn scan_pos(c: &Cx, v: &Voice, to: &Step, s0: i64, n: usize) -> (f64, f64) {
    let (k, n, s) = (c.k, n as f64, s0.max(0) as f64);
    let e = s0 as f64 + n;
    let (a, b) = match k.scan_by {
        ScanBy::Manual => (c.pos, c.pos),
        ScanBy::Time => (s / c.length as f64, e / c.length as f64),
        ScanBy::Lfo => {
            let tri = |t: f64| {
                let u = (t * k.scan_rate).rem_euclid(1.0);
                if u < 0.5 { 2.0 * u } else { 2.0 - 2.0 * u }
            };
            (tri(s / c.sr), tri(e / c.sr))
        }
        ScanBy::Age => (v.age / (k.scan_time * c.sr), (v.age + n) / (k.scan_time * c.sr)),
        ScanBy::Level => {
            let lv = |a: f64| if a > 0.0 { (20.0 * a.log10() - k.floor) / -k.floor } else { 0.0 };
            (lv(v.a), lv(to.a))
        }
        ScanBy::Pitch => {
            let (lo, hi) = (k.fmin.log2(), c.fmax.log2());
            ((v.f.log2() - lo) / (hi - lo), (to.f.log2() - lo) / (hi - lo))
        }
    };
    let (a, b) = (a.clamp(0.0, 1.0), b.clamp(0.0, 1.0));
    if k.flip { (1.0 - a, 1.0 - b) } else { (a, b) }
}

/// Where a group of voices plays into: one buffer per side, from sample `at` of the target.
struct Out {
    at: i64,
    ch: Vec<Vec<f32>>,
}

/// Level and place of a voice, moving through a frame.
struct Ramp {
    a: f64,
    da: f64,
    l: f64,
    dl: f64,
    r: f64,
    dr: f64,
}

impl Ramp {
    fn new(v: &Voice, to: &Step, n: usize, stereo: bool) -> Self {
        let n = n as f64;
        let (l, r) = if stereo { (2.0 * (1.0 - v.p), 2.0 * v.p) } else { (1.0, 1.0) };
        let (tl, tr) = if stereo { (2.0 * (1.0 - to.p), 2.0 * to.p) } else { (1.0, 1.0) };
        Self { a: v.a, da: (to.a - v.a) / n, l, dl: (tl - l) / n, r, dr: (tr - r) / n }
    }
    #[inline]
    fn add(&self, out: &mut [Vec<f32>], i: usize, y: f64) {
        let y = y * self.a;
        out[0][i] += (y * self.l) as f32;
        if let Some(c) = out.get_mut(1) {
            c[i] += (y * self.r) as f32;
        }
    }
    #[inline]
    fn next(&mut self) {
        self.a += self.da;
        self.l += self.dl;
        self.r += self.dr;
    }
}

/// Play `n` samples of a voice from sample `s0` on, on its way to `to`.
fn play(c: &Cx, v: &mut Voice, to: &Step, s0: i64, n: usize, grid: &[(usize, i64)], out: &mut Out) {
    let mut again = None;
    if v.a != 0.0 || to.a != 0.0 {
        // the samples that are in the buffer
        let a = (out.at - s0).clamp(0, n as i64) as usize;
        let b = (out.at + out.ch[0].len() as i64 - s0).clamp(a as i64, n as i64) as usize;
        let wo = s0 - out.at;
        let id = v.id;
        let mut hits = grid.iter().filter(|(_, k)| hash01(id, *k) < c.k.retrig / 100.0).map(|h| h.0).peekable();
        let mut hit = |i: usize| {
            let mut on = false;
            while hits.next_if(|h| *h <= i).is_some() {
                on = true;
            }
            on
        };
        let ramp = Ramp::new(v, to, n, out.ch.len() > 1);
        again = match v.osc.kind {
            OscKind::Table => table(c, v, to, s0, n, (a, b, wo), &mut hit, ramp, &mut out.ch),
            _ if c.k.formant && v.osc.root > 0.0 => grains(c, v, to, n, (a, b, wo), &mut hit, ramp, &mut out.ch),
            _ => sample(c, v, to, n, (a, b, wo), !grid.is_empty(), &mut hit, ramp, &mut out.ch),
        };
    }
    v.age = again.map_or(v.age + n as f64, |i| (n - i) as f64);
    (v.f, v.a, v.p) = (to.f, to.a, to.p);
}

type Span = (usize, usize, i64);

#[allow(clippy::too_many_arguments)]
fn table(c: &Cx, v: &mut Voice, to: &Step, s0: i64, n: usize, (ia, ib, wo): Span, hit: &mut dyn FnMut(usize) -> bool, mut ramp: Ramp, out: &mut [Vec<f32>]) -> Option<usize> {
    let osc = v.osc;
    let locked = to.th.filter(|_| c.lock);
    let (w0, w1, th0, t) = (TAU * v.f / c.sr, TAU * to.f / c.sr, v.th, n as f64);
    // a cubic to the measured phase (McAulay and Quatieri), else the pitch just glides
    let (al, be) = match locked {
        Some(th) => {
            let turns = (((th0 + w0 * t - th) + (w1 - w0) * t / 2.0) / TAU).round();
            let e = th + TAU * turns - th0 - w0 * t;
            (3.0 * e / (t * t) - (w1 - w0) / t, -2.0 * e / (t * t * t) + (w1 - w0) / (t * t))
        }
        None => ((w1 - w0) / (2.0 * t), 0.0),
    };
    let end = th0 + w0 * t + al * t * t + be * t * t * t;
    let mips = osc.frames[0].mips.len();
    let mut l = 0;
    if c.k.aa {
        let top = v.f.max(to.f) * if locked.is_some() { 1.2 } else { 1.0 };
        let most = (c.sr / 2.0 / top).floor() as usize;
        if most < 1 {
            v.th = end % TAU;
            return None;
        }
        while l < mips - 1 && osc.frames[0].mips[l].lim > most {
            l += 1;
        }
    }
    let (k1, k2, k3) = (w0 / TAU, al / TAU, be / TAU);
    let mut ph = ((th0 + osc.psi) / TAU).rem_euclid(1.0);
    let (mut d1, mut d2, d3) = (k1 + k2 + k3, 2.0 * k2 + 6.0 * k3, 6.0 * k3);
    let nf = osc.frames.len();
    let (mut ta, mut tb, mut m, mut dm) = (&osc.frames[0].mips[l].table[..], None, 0.0, 0.0);
    if nf > 1 {
        let (p0, p1) = scan_pos(c, v, to, s0, n);
        let (q0, q1) = (p0 * (nf - 1) as f64, p1 * (nf - 1) as f64);
        let j = (((q0 + q1) / 2.0).floor() as usize).min(nf - 2);
        ta = &osc.frames[j].mips[l].table;
        tb = Some(&osc.frames[j + 1].mips[l].table[..]);
        m = (q0 - j as f64).clamp(0.0, 1.0);
        dm = ((q1 - j as f64).clamp(0.0, 1.0) - m) / t;
    }
    let (mut again, mut reset) = (None, None);
    let at = |t: &[f32], k: usize, f: f64| {
        let (a, b) = (t[k & (TABLE - 1)] as f64, t[(k + 1) & (TABLE - 1)] as f64);
        a + (b - a) * f
    };
    for i in 0..n {
        if hit(i) {
            again = Some(i);
            if locked.is_none() {
                ph = (osc.psi / TAU).rem_euclid(1.0);
                reset = Some(i as f64);
            }
        }
        if i >= ia && i < ib {
            let p = ph * TABLE as f64;
            let k = p as usize;
            let f = p - k as f64;
            let mut y = at(ta, k, f);
            if let Some(tb) = tb {
                y += (at(tb, k, f) - y) * m;
            }
            ramp.add(out, (wo + i as i64) as usize, y);
        }
        ph += d1;
        d1 += d2;
        d2 += d3;
        ph -= ph.floor();
        m += dm;
        ramp.next();
    }
    v.th = match reset {
        None => end % TAU,
        Some(i) => (end - (th0 + w0 * i + al * i * i + be * i * i * i)) % TAU,
    };
    again
}

/// Back into the loop.
#[inline]
fn wrap(o: &Osc, p: f64) -> f64 {
    let (s, e) = (o.loop_start as f64, o.loop_end as f64);
    if p >= e { s + (p - s) % (e - s).max(1.0) } else { p }
}

#[inline]
fn lerp(d: &[f32], p: f64) -> f64 {
    let k = p as usize;
    match (d.get(k), d.get(k + 1).or(d.first())) {
        (Some(a), Some(b)) => *a as f64 + (*b as f64 - *a as f64) * (p - k as f64),
        _ => 0.0,
    }
}

/// The sample sped up or slowed down to the pitch.
#[allow(clippy::too_many_arguments)]
fn sample(c: &Cx, v: &mut Voice, to: &Step, n: usize, (ia, ib, wo): Span, steps: bool, hit: &mut dyn FnMut(usize) -> bool, mut ramp: Ramp, out: &mut [Vec<f32>]) -> Option<usize> {
    let o = v.osc;
    let looped = o.kind == OscKind::Loop;
    if !looped && v.ended && !steps {
        return None;
    }
    let (rate, len) = (o.sr / (o.root * c.sr), o.data.len() as f64);
    let (mut f, fr) = (v.f, (to.f / v.f).powf(1.0 / n as f64));
    let mut again = None;
    for i in 0..n {
        if hit(i) {
            (v.pos, v.ended, again) = (o.start as f64, false, Some(i));
        }
        if looped {
            v.pos = wrap(o, v.pos);
        } else if v.pos >= len - 1.0 {
            v.ended = true;
            if !steps {
                break;
            }
        }
        if !v.ended {
            if i >= ia && i < ib {
                ramp.add(out, (wo + i as i64) as usize, lerp(&o.data, v.pos));
            }
            v.pos += f * rate;
        }
        f *= fr;
        ramp.next();
    }
    again
}

/// Grains of two periods of the sample at its own speed, spaced at the pitch wanted: the pitch
/// changes, the formants stay.
#[allow(clippy::too_many_arguments)]
fn grains(c: &Cx, v: &mut Voice, to: &Step, n: usize, (ia, ib, wo): Span, hit: &mut dyn FnMut(usize) -> bool, mut ramp: Ramp, out: &mut [Vec<f32>]) -> Option<usize> {
    let o = v.osc;
    let looped = o.kind == OscKind::Loop;
    let (t0, rate, start) = (o.sr / o.root, o.sr / c.sr, o.start as f64);
    let glen = (2.0 * t0 / rate).max(4.0);
    let last = o.data.len() as f64 - 1.0;
    let (mut f, fr) = (v.f, (to.f / v.f).powf(1.0 / n as f64));
    let mut again = None;
    for i in 0..n {
        if hit(i) {
            (v.pos, v.next_grain, v.ended, again) = (start, 0.0, false, Some(i));
            v.grains.clear();
        }
        if looped {
            v.pos = wrap(o, v.pos);
        } else if v.pos >= last {
            v.ended = true;
        }
        if !v.ended {
            v.next_grain -= 1.0;
            if v.next_grain <= 0.0 {
                // (grains sit on the periods of the sample)
                v.grains.push((start + ((v.pos - start) / t0).round() * t0 - t0, 0.0));
                v.next_grain += c.sr / f;
            }
        }
        let mut y = 0.0;
        for g in &mut v.grains {
            let mut p = g.0 + g.1 * rate;
            if looped {
                p = wrap(o, p);
            }
            if p >= 0.0 && p < last {
                y += (0.5 - 0.5 * (TAU * g.1 / glen).cos()) * lerp(&o.data, p);
            }
            g.1 += 1.0;
        }
        let gone = v.grains.iter().take_while(|g| g.1 >= glen).count();
        v.grains.drain(..gone);
        if i >= ia && i < ib && y != 0.0 {
            // more grains overlap at higher pitches
            ramp.add(out, (wo + i as i64) as usize, y * (o.root / f).sqrt());
        }
        if !v.ended {
            v.pos += rate;
        }
        f *= fr;
        ramp.next();
    }
    again
}

/// Voices that play on one thread together.
const GROUP: usize = 16;
/// Groups that hold a buffer at the same time.
const BATCH: usize = 32;

/// `render` for groups of `items`, each into a buffer of its own; all are added to `out` in order.
fn side_by_side<T: Send>(items: &mut [T], group: usize, at: i64, len: usize, out: &mut [Vec<f32>], render: impl Fn(&mut T, &mut Out) + Sync) {
    let sides = out.len();
    let whole = out[0].len() as i64;
    let (from, to) = (at.clamp(0, whole), (at + len as i64).clamp(0, whole));
    for batch in items.chunks_mut(group * BATCH) {
        let parts: Vec<Out> = batch
            .par_chunks_mut(group)
            .map(|g| {
                let mut o = Out { at: from, ch: vec![vec![0.0; (to - from) as usize]; sides] };
                g.iter_mut().for_each(|t| render(t, &mut o));
                o
            })
            .collect();
        for p in parts {
            for (o, c) in out.iter_mut().zip(p.ch) {
                o[from as usize..to as usize].iter_mut().zip(c).for_each(|(a, b)| *a += b);
            }
        }
    }
}

pub struct Layers {
    pub tonal: Vec<Vec<f32>>,
    pub noise: Option<Vec<Vec<f32>>>,
    /// Oscillators at once, on average (or notes in all).
    pub voices: f64,
}

/// None: cancelled.
pub fn partials(an: &Analysis, oscs: &Oscs, s: &Setup, band: Option<Band>, grid: Option<Steps>, ctl: &Ctl) -> Option<Layers> {
    let k = &s.knobs;
    let stereo = an.pans.is_some();
    let mut tonal = vec![vec![0f32; an.length]; if stereo { 2 } else { 1 }];
    let c = Cx { k, pos: s.pos, sr: an.sr, length: an.length, lock: k.lock && !an.snapped && an.kind == Kind::Partials, grid: grid.filter(|g| g.len > 8.0), fmax: an.fmax };
    // the jump (octaves) that still counts as the same partial
    let tol = if an.snapped { 0.5 } else { k.glide } / 12.0;
    let fit = k.fit && an.kind == Kind::Partials;
    let (hop, frames) = (an.hop, an.frames());
    let block = (65536 / hop).clamp(8, 64);
    let mut voices: Vec<Voice> = Vec::new();
    let (mut id, mut count) = (0u32, 0usize);
    for b0 in (0..frames).step_by(block) {
        if ctl.stopped() {
            return None;
        }
        ctl.set(0.4 + 0.45 * b0 as f32 / frames as f32);
        let n = block.min(frames - b0);
        let peaks: Vec<Peaks> = (b0..b0 + n)
            .into_par_iter()
            .map(|f| {
                let mut p = Peaks::of(an, f);
                if let Some(b) = &band {
                    p = p.within(b);
                }
                if fit { p.fitted(oscs, an.fmax, an.sr / an.m as f64) } else { p }
            })
            .collect();
        // which peak goes on which voice
        let mut live: Vec<usize> = (0..voices.len()).collect();
        for (fi, p) in peaks.iter().enumerate() {
            count += p.fr.len();
            let mut claimed = vec![false; live.len()];
            let mut next = Vec::with_capacity(p.fr.len());
            for i in 0..p.fr.len() {
                let (f, a, ph, pan) = (p.fr[i] as f64, p.am[i] as f64, p.ph[i] as f64, p.pn[i] as f64);
                let lp = f.log2();
                let lo = live.partition_point(|v| voices[*v].lf < lp);
                let near = |j: &usize| (voices[live[*j]].lf - lp).abs();
                // the nearest free voice below, then above if that is nearer
                let below = (0..lo).rev().take_while(|j| near(j) < tol).find(|j| !claimed[*j]);
                let bd = below.as_ref().map_or(tol, near);
                let best = (lo..live.len()).take_while(|j| near(j) < bd).find(|j| !claimed[*j]).or(below);
                let v = match best {
                    Some(j) => {
                        claimed[j] = true;
                        live[j]
                    }
                    None => {
                        id += 1;
                        let th = if c.lock { ph - TAU * f / an.sr * hop as f64 } else { hash01(id, -1) * TAU };
                        voices.push(Voice::new(id, oscs.pick(f), f, th, pan));
                        voices.len() - 1
                    }
                };
                voices[v].steps.push(Step { fi, f, a, th: Some(ph), p: pan });
                next.push((lp, v));
                voices[v].last = f;
            }
            // the others fade out
            for (j, v) in live.iter().enumerate() {
                if !claimed[j] {
                    let v = &mut voices[*v];
                    v.steps.push(Step { fi, f: v.last, a: 0.0, th: None, p: v.steps.last().map_or(v.p, |s| s.p) });
                }
            }
            for (lp, v) in &next {
                voices[*v].lf = *lp;
            }
            next.sort_by(|a, b| a.0.total_cmp(&b.0));
            live = next.into_iter().map(|n| n.1).collect();
        }
        let start = |fi: usize| (b0 + fi) as i64 * hop as i64 - hop as i64;
        let grids: Vec<_> = (0..n).map(|fi| bounds(&c, start(fi), hop)).collect();
        side_by_side(&mut voices, GROUP, start(0), n * hop, &mut tonal, |v, out| {
            for s in std::mem::take(&mut v.steps) {
                play(&c, v, &s, start(s.fi), hop, &grids[s.fi], out);
            }
        });
        let mut keep = vec![false; voices.len()];
        live.iter().for_each(|v| keep[*v] = true);
        let mut keep = keep.into_iter();
        voices.retain(|_| keep.next().unwrap_or(false));
        // (in the order of their pitch, as they are looked up)
        voices.sort_by(|a, b| a.lf.total_cmp(&b.lf));
    }
    let noise = if k.noise > 0.0 && an.kind == Kind::Partials {
        // (the middle that was measured has half the power of each side)
        Some(noise(an, k.noise / 100.0 * if stereo { std::f64::consts::SQRT_2 } else { 1.0 }, tonal.len(), ctl)?)
    } else {
        None
    };
    Some(Layers { tonal, noise, voices: count as f64 / frames.max(1) as f64 })
}

/// Noise with the envelope of what the partials couldn't explain: breath, hats, consonants.
fn noise(an: &Analysis, level: f64, sides: usize, ctl: &Ctl) -> Option<Vec<Vec<f32>>> {
    let (n, hop) = (an.n, an.hop);
    let win: Vec<f64> = (0..n).map(|i| 0.5 - 0.5 * (TAU * i as f64 / n as f64).cos()).collect();
    let g = (n as f64 * hop as f64 / win.iter().map(|w| w * w).sum::<f64>()).sqrt() * level;
    let band: Vec<usize> = (0..=n / 2).map(|k| an.edges[1..NB].partition_point(|e| *e <= k as f64 * an.sr / n as f64)).collect();
    let plan = inverse(n);
    let mut out = vec![vec![0f32; an.length]; sides];
    let block = (262144 / hop).max(32);
    for b0 in (0..an.frames()).step_by(block) {
        let m = block.min(an.frames() - b0);
        // each chunk of frames adds up on its own first
        let parts = in_chunks(m, ctl, (0.85, 0.9), || (vec![C64::default(); n / 2 + 1], vec![0.0; n], vec![]), |a, b, (s, x, scratch)| {
            let mut sum = vec![vec![0f32; (b - a - 1) * hop + n]; sides];
            for f in a..b {
                for (ch, sum) in sum.iter_mut().enumerate() {
                    let mut seed = ((b0 + f) as u64 * 2 + ch as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    for (k, s) in s.iter_mut().enumerate() {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        let edge = k == 0 || k == n / 2;
                        let mag = if edge { 0.0 } else { (an.noise[(b0 + f) * NB + band[k]] as f64).sqrt() * g };
                        *s = C64::from_polar(mag, (seed >> 11) as f64 / (1u64 << 53) as f64 * TAU);
                    }
                    to_signal(&*plan, s, x, scratch);
                    let at = (f - a) * hop;
                    sum[at..at + n].iter_mut().zip(x.iter().zip(&win)).for_each(|(o, (x, w))| *o += (x * w) as f32);
                }
            }
            (a, sum)
        })?;
        for (a, sum) in parts {
            let at = ((b0 + a) * hop) as i64 - n as i64 / 2;
            for (o, s) in out.iter_mut().zip(sum) {
                let skip = (-at).max(0) as usize;
                let to = at.max(0) as usize;
                if to < o.len() {
                    o[to..].iter_mut().zip(s.iter().skip(skip)).for_each(|(o, s)| *o += s);
                }
            }
        }
    }
    Some(out)
}

/// Notes: each is one oscillator with a short attack and release. None: cancelled.
pub fn notes(notes: &[TNote], oscs: &Oscs, s: &Setup, band: Option<Band>, grid: Option<Steps>, sr: f64, length: usize, ctl: &Ctl) -> Option<Layers> {
    const HOP: usize = 256;
    let c = Cx { k: &s.knobs, pos: s.pos, sr, length, lock: false, grid: grid.filter(|g| g.len > 8.0), fmax: super::analyze::highest(&s.knobs, sr) };
    let release = 3 * HOP as i64;
    let mut out = vec![vec![0f32; length]];
    let list: Vec<(u32, &TNote, i64, i64)> = notes
        .iter()
        .filter(|t| t.hz() < sr / 2.0 && band.is_none_or(|b| b.keeps(t.hz())))
        .zip(1..)
        .map(|(t, id)| {
            let a = (t.t0 * sr).round() as i64;
            (id, t, a, ((t.t1 * sr).round() as i64).max(a + HOP as i64))
        })
        .filter(|(_, _, a, b)| *a < length as i64 && *b + release > 0)
        .collect();
    let threads = rayon::current_num_threads().max(4);
    for (i, some) in list.chunks(threads).enumerate() {
        if ctl.stopped() {
            return None;
        }
        ctl.set(0.4 + 0.5 * (i * threads) as f32 / list.len() as f32);
        let parts: Vec<Out> = some
            .par_iter()
            .map(|&(id, t, a, b)| {
                let (from, to) = (a.max(0), (b + release + HOP as i64).min(length as i64));
                let mut o = Out { at: from, ch: vec![vec![0.0; (to - from).max(0) as usize]] };
                let (f, amp) = (t.hz(), t.amp());
                let mut v = Voice::new(id, oscs.pick(f), f, 0.0, 0.5);
                for s0 in (a..to.min(b + release)).step_by(HOP) {
                    if ctl.stopped() {
                        break;
                    }
                    let e = s0 + HOP as i64;
                    let to = if e <= b { amp } else { amp * (1.0 - (e - b) as f64 / release as f64).max(0.0) };
                    play(&c, &mut v, &Step { fi: 0, f, a: to, th: None, p: 0.5 }, s0, HOP, &bounds(&c, s0, HOP), &mut o);
                }
                o
            })
            .collect();
        for p in parts {
            out[0][p.at as usize..].iter_mut().zip(&p.ch[0]).for_each(|(o, s)| *o += s);
        }
    }
    Some(Layers { tonal: out, noise: None, voices: list.len() as f64 })
}
