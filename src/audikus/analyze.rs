//! What a sound is made of: its partials in every window, or the one pitch of its melody.

use super::fft::{self, Res, Work, C64};
use super::settings::Knobs;
use super::{Ctl, TNote};
use rayon::prelude::*;
use std::sync::Arc;

/// Bands of the noise envelope.
pub const NB: usize = 40;
/// Frames a thread takes at a time.
const CHUNK: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Partials,
    Melody,
    Notes,
}

/// Peaks per frame, the loudest first: those of frame `f` are `off[f]..off[f + 1]`.
pub struct Analysis {
    pub kind: Kind,
    pub off: Vec<usize>,
    pub freqs: Vec<f32>,
    pub amps: Vec<f32>,
    pub phases: Vec<f32>,
    /// 0 left, 1 right.
    pub pans: Option<Vec<f32>>,
    /// Per frame, the power of each band that the peaks don't explain.
    pub noise: Vec<f32>,
    pub edges: Vec<f64>,
    pub n: usize,
    pub m: usize,
    pub hop: usize,
    pub sr: f64,
    pub length: usize,
    pub snapped: bool,
    pub fmax: f64,
}

impl Analysis {
    pub fn frames(&self) -> usize {
        self.off.len() - 1
    }
    fn empty(kind: Kind, sr: f64, hop: usize, length: usize) -> Self {
        Self { kind, off: vec![0], freqs: vec![], amps: vec![], phases: vec![], pans: None, noise: vec![], edges: band_edges(sr), n: 2048, m: 2048, hop, sr, length, snapped: false, fmax: 20000.0 }
    }
}

/// Hz, evenly spaced to the ear from 30 Hz up (the first band starts at 0).
fn band_edges(sr: f64) -> Vec<f64> {
    (0..=NB)
        .map(|b| match b {
            0 => 0.0,
            NB => sr / 2.0 + 1.0,
            _ => 30.0 * (sr / 2.0 / 30.0).powf(b as f64 / NB as f64),
        })
        .collect()
}

pub fn snap_hz(f: f64) -> f64 {
    440.0 * 2f64.powf((12.0 * (f / 440.0).log2()).round() / 12.0)
}

/// The top of a parabola through three points: its place (-0.5..0.5) from the middle one.
fn vertex(a: f64, b: f64, g: f64) -> f64 {
    let den = a - 2.0 * b + g;
    if den != 0.0 { 0.5 * (a - g) / den } else { 0.0 }
}

#[derive(Clone, Copy)]
struct Peak {
    f: f64,
    a: f64,
    ph: f64,
    pan: f64,
    k: usize,
    lim: usize,
}

/// A range of pitches with the window it is measured in.
struct Lim {
    res: usize,
    lo: f64,
    hi: f64,
    k_lo: usize,
    k_hi: usize,
}

pub fn highest(k: &Knobs, sr: f64) -> f64 {
    k.fmax.max(k.fmin + 50.0).min(sr / 2.0 - 1.0)
}

/// Every partial. `lr`: the two sides, to say where each partial sits.
pub fn partials(x: &[f32], lr: Option<(&[f32], &[f32])>, sr: f64, k: &Knobs, ctl: &Ctl) -> Option<Analysis> {
    let (n, hop, zp) = (k.fft as usize, (k.fft / k.over) as usize, k.zp as usize);
    let total = x.len().div_ceil(hop) + 1;
    let fmax = highest(k, sr);
    let mut res = vec![Res::new(n, zp, k.win, sr)];
    let mut lims = Vec::new();
    let mut lim = |res: usize, r: &Res, lo: f64, hi: f64| {
        let k_lo = ((lo / r.bin_hz).ceil() as usize).saturating_sub(1).max(2);
        let k_hi = ((hi / r.bin_hz).floor() as usize + 1).min(r.m / 2 - 2);
        lims.push(Lim { res, lo, hi, k_lo, k_hi });
    };
    if k.multires {
        // long windows for bass, short ones for treble
        let (s1, s2) = (300.0, 2500.0);
        if k.fmin < s1 {
            res.push(Res::new((n * 2).min(65536), zp, k.win, sr));
            lim(res.len() - 1, &res[res.len() - 1], k.fmin, fmax.min(s1));
        }
        if fmax > s1 && k.fmin < s2 {
            lim(0, &res[0], k.fmin.max(s1), fmax.min(s2));
        }
        if fmax > s2 {
            res.push(Res::new((n / 2).max(256), zp, k.win, sr));
            lim(res.len() - 1, &res[res.len() - 1], k.fmin.max(s2), fmax);
        }
    } else {
        lim(0, &res[0], k.fmin, fmax);
    }
    let main = &res[0];
    let half = main.m / 2;
    let edges = band_edges(sr);
    let band_k: Vec<usize> = edges.iter().map(|e| ((e / main.bin_hz).ceil() as usize).min(half + 1)).collect();
    let most = k.max_partials();

    struct Scratch {
        work: Vec<Work>,
        side: Vec<[Work; 2]>,
        db: Vec<Vec<f64>>,
        excl: Vec<bool>,
    }
    let scratch = || Scratch {
        work: res.iter().map(|r| r.work()).collect(),
        side: if lr.is_some() { res.iter().map(|r| [r.work(), r.work()]).collect() } else { vec![] },
        db: res.iter().map(|r| vec![0.0; r.m / 2 + 1]).collect(),
        excl: vec![false; half + 1],
    };
    let frame = |f: usize, w: &mut Scratch| -> (Vec<Peak>, [f32; NB]) {
        let center = (f * hop) as i64;
        let mut gmax = f64::NEG_INFINITY;
        for (r, w) in res.iter().zip(&mut w.work) {
            r.frame(x, center, w);
        }
        for l in &lims {
            let (r, out, db) = (&res[l.res], &w.work[l.res].out, &mut w.db[l.res]);
            for k in l.k_lo - 1..=l.k_hi + 1 {
                db[k] = 10.0 * (out[k].norm_sqr() * r.norm2 + 1e-24).log10();
                if k >= l.k_lo && k <= l.k_hi {
                    gmax = gmax.max(db[k]);
                }
            }
        }
        let thr = k.floor.max(gmax + k.rel);
        let mut pk = Vec::new();
        for (li, l) in lims.iter().enumerate() {
            let (r, out, db) = (&res[l.res], &w.work[l.res].out, &w.db[l.res]);
            for k in l.k_lo..=l.k_hi {
                let (a, b, g) = (db[k - 1], db[k], db[k + 1]);
                if b > thr && b > a && b >= g {
                    let p = vertex(a, b, g);
                    let f = (k as f64 + p) * r.bin_hz;
                    if f >= l.lo && f < l.hi {
                        pk.push(Peak { f, a: 10f64.powf((b - 0.25 * (a - g) * p) / 20.0), ph: out[k].arg(), pan: 0.5, k, lim: li });
                    }
                }
            }
        }
        pk.sort_by(|u, v| v.a.total_cmp(&u.a));
        pk.truncate(most);
        if let Some((l, r)) = lr.filter(|_| !pk.is_empty()) {
            for (r_, w) in res.iter().zip(&mut w.side) {
                r_.frame(l, center, &mut w[0]);
                r_.frame(r, center, &mut w[1]);
            }
            for q in &mut pk {
                let s = &w.side[lims[q.lim].res];
                let (ml, mr) = (s[0].out[q.k].norm(), s[1].out[q.k].norm());
                q.pan = if ml + mr > 0.0 { mr / (ml + mr) } else { 0.5 };
            }
        }
        // what the kept peaks don't explain is noise
        w.excl.fill(false);
        for q in &pk {
            let km = (q.f / main.bin_hz).round() as usize;
            for j in km.saturating_sub(main.lobe)..=(km + main.lobe).min(half) {
                w.excl[j] = true;
            }
        }
        let mut noise = [0f32; NB];
        for (b, v) in noise.iter_mut().enumerate() {
            let (mut s, mut n) = (0.0, 0);
            for k in band_k[b]..band_k[b + 1] {
                if !w.excl[k] {
                    s += w.work[0].out[k].norm_sqr();
                    n += 1;
                }
            }
            if n > 0 {
                *v = (s / n as f64 / main.wsq) as f32;
            }
        }
        (if k.snap { snap_peaks(pk) } else { pk }, noise)
    };
    let parts = in_chunks(total, ctl, (0.0, 0.4), scratch, |a, b, w| (a..b).map(|f| frame(f, w)).collect::<Vec<_>>())?;

    let mut an = Analysis { pans: lr.map(|_| vec![]), edges: edges.clone(), n, m: main.m, snapped: k.snap, fmax, ..Analysis::empty(Kind::Partials, sr, hop, x.len()) };
    for (pk, noise) in parts.into_iter().flatten() {
        for q in pk {
            an.freqs.push(q.f as f32);
            an.amps.push(q.a as f32);
            an.phases.push(q.ph as f32);
            if let Some(p) = &mut an.pans {
                p.push(q.pan as f32);
            }
        }
        an.noise.extend(noise);
        an.off.push(an.freqs.len());
    }
    Some(an)
}

/// `f(from, to)` for chunks of `0..n` on all cores, in order. None: cancelled.
pub fn in_chunks<S, T: Send>(n: usize, ctl: &Ctl, (from, to): (f32, f32), scratch: impl Fn() -> S + Sync + Send, f: impl Fn(usize, usize, &mut S) -> T + Sync + Send) -> Option<Vec<T>> {
    let chunks = n.div_ceil(CHUNK);
    let done = std::sync::atomic::AtomicUsize::new(0);
    (0..chunks)
        .into_par_iter()
        .map_init(scratch, |s, i| {
            if ctl.stopped() {
                return None;
            }
            let r = f(i * CHUNK, ((i + 1) * CHUNK).min(n), s);
            let d = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            ctl.set(from + (to - from) * d as f32 / chunks as f32);
            Some(r)
        })
        .collect()
}

/// To the nearest notes; peaks that meet there become one (with the phase and place of the loudest).
fn snap_peaks(pk: Vec<Peak>) -> Vec<Peak> {
    let mut out: Vec<Peak> = Vec::new();
    for q in pk {
        let f = snap_hz(q.f);
        match out.iter_mut().find(|p| (p.f - f).abs() < f * 1e-6) {
            Some(p) => p.a = p.a.hypot(q.a),
            None => out.push(Peak { f, ..q }),
        }
    }
    out.sort_by(|u, v| v.a.total_cmp(&u.a));
    out
}

// ---------------------------------------------------------------- melody

/// A YIN pitch detector that uses Fourier transforms, for whole songs.
pub struct Yin {
    pub w: usize,
    min_lag: usize,
    max_lag: usize,
    lb: usize,
    n2: usize,
    sr: f64,
    fwd: Arc<dyn realfft::RealToComplex<f64>>,
    inv: Arc<dyn realfft::ComplexToReal<f64>>,
}

pub struct YinWork {
    a: Vec<f64>,
    b: Vec<f64>,
    sa: Vec<C64>,
    sb: Vec<C64>,
    p: Vec<f64>,
    cm: Vec<f64>,
    scratch: Vec<C64>,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Pitch {
    pub rms: f64,
    /// 0: none.
    pub freq: f64,
    pub clarity: f64,
}

impl Yin {
    pub fn new(sr: f64, fmin: f64, fmax: f64) -> Self {
        let max_lag = (sr / fmin).floor() as usize;
        let min_lag = ((sr / fmax).floor() as usize).max(2);
        let w = ((max_lag as f64 * 1.5).ceil() as usize).next_power_of_two().clamp(1024, 4096);
        let lb = w + max_lag + 2;
        let n2 = lb.next_power_of_two();
        Self { w, min_lag, max_lag, lb, n2, sr, fwd: fft::forward(n2), inv: fft::inverse(n2) }
    }
    pub fn work(&self) -> YinWork {
        let h = self.n2 / 2 + 1;
        YinWork { a: vec![0.0; self.n2], b: vec![0.0; self.n2], sa: vec![C64::default(); h], sb: vec![C64::default(); h], p: vec![0.0; self.lb + 1], cm: vec![1.0; self.max_lag + 2], scratch: vec![] }
    }
    pub fn run(&self, x: &[f32], center: i64, gate: f64, y: &mut YinWork) -> Pitch {
        let st = center - (self.w / 2) as i64;
        y.a.fill(0.0);
        y.b.fill(0.0);
        let mut e0 = 0.0;
        for j in 0..self.lb {
            let s = st + j as i64;
            let v = if s >= 0 { x.get(s as usize).copied().unwrap_or(0.0) as f64 } else { 0.0 };
            y.b[j] = v;
            if j < self.w {
                y.a[j] = v;
                e0 += v * v;
            }
        }
        let rms = (e0 / self.w as f64).sqrt();
        if rms <= 0.0 || rms < gate {
            return Pitch { rms, ..Default::default() };
        }
        y.p[0] = 0.0;
        for j in 0..self.lb {
            y.p[j + 1] = y.p[j] + y.b[j] * y.b[j];
        }
        y.scratch.resize(self.fwd.get_scratch_len(), C64::default());
        let _ = self.fwd.process_with_scratch(&mut y.a, &mut y.sa, &mut y.scratch);
        let _ = self.fwd.process_with_scratch(&mut y.b, &mut y.sb, &mut y.scratch);
        for (a, b) in y.sa.iter_mut().zip(&y.sb) {
            *a = a.conj() * b;
        }
        fft::to_signal(&*self.inv, &mut y.sa, &mut y.a, &mut y.scratch);
        let mut acc = 0.0;
        for t in 1..=self.max_lag + 1 {
            let d = (e0 + (y.p[t + self.w] - y.p[t]) - 2.0 * y.a[t]).max(0.0);
            acc += d;
            y.cm[t] = if acc > 0.0 { d * t as f64 / acc } else { 1.0 };
        }
        let Some(tau) = dip(&y.cm, self.min_lag, self.max_lag, 0.2, 0.35) else {
            let m = y.cm[self.min_lag..=self.max_lag].iter().fold(f64::INFINITY, |m, v| m.min(*v));
            return Pitch { rms, freq: 0.0, clarity: 1.0 - m };
        };
        let period = tau as f64 + vertex(y.cm[tau - 1], y.cm[tau], y.cm[tau + 1]);
        Pitch { rms, freq: self.sr / period, clarity: 1.0 - y.cm[tau] }
    }
}

/// The lag of the first dip under `good`, else of the lowest point if that is under `fair`.
fn dip(cm: &[f64], min: usize, max: usize, good: f64, fair: f64) -> Option<usize> {
    if let Some(mut t) = (min..=max).find(|&t| cm[t] < good) {
        while t < max && cm[t + 1] < cm[t] {
            t += 1;
        }
        return Some(t);
    }
    let t = (min..=max).min_by(|&a, &b| cm[a].total_cmp(&cm[b]))?;
    (cm[t] <= fair).then_some(t)
}

/// The pitch of one window, worked out in time. None: no clear one.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub period: f64,
    pub freq: f64,
    pub clarity: f64,
}

pub fn detect_pitch(x: &[f32], sr: f64, start: usize, fmin: f64, fmax: f64, w: usize) -> Option<Found> {
    let min_lag = ((sr / fmax).floor() as usize).max(2);
    let max_lag = ((sr / fmin).floor() as usize).min(x.len().checked_sub(start + w + 1)?);
    if max_lag <= min_lag + 2 {
        return None;
    }
    let mut cm = vec![1.0; max_lag + 2];
    let mut run = 0.0;
    for t in 1..=max_lag + 1 {
        let d: f64 = x[start..start + w].iter().zip(&x[start + t..start + t + w]).map(|(a, b)| (*a as f64 - *b as f64).powi(2)).sum();
        run += d;
        cm[t] = if run > 0.0 { d * t as f64 / run } else { 1.0 };
    }
    let tau = dip(&cm, min_lag, max_lag, 0.15, 0.45)?;
    let period = tau as f64 + vertex(cm[tau - 1], cm[tau], cm[tau + 1]);
    Some(Found { period, freq: sr / period, clarity: 1.0 - cm[tau] })
}

pub fn loudest_rms(x: &[f32], w: usize) -> f64 {
    x.chunks(w).map(|c| (c.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / w as f64).sqrt()).fold(0.0, f64::max)
}

pub fn melody(x: &[f32], lr: Option<(&[f32], &[f32])>, sr: f64, k: &Knobs, ctl: &Ctl) -> Option<Analysis> {
    let hop = (k.fft / k.over) as usize;
    let total = x.len().div_ceil(hop) + 1;
    let top = highest(k, sr);
    let fmin = k.fmin.max(40.0);
    let fmax = 2000f64.min(top).min(sr / 4.0).max(fmin * 2.0);
    let yin = Yin::new(sr, fmin, fmax);
    // nothing 40 dB under the loudest part
    let gate = 10f64.powf(k.floor / 20.0).max(loudest_rms(x, 2048) * 0.01);
    let raw: Vec<(f64, f32, f32)> = in_chunks(total, ctl, (0.0, 0.4), || yin.work(), |a, b, w| {
        (a..b)
            .map(|f| {
                let center = (f * hop) as i64;
                let p = yin.run(x, center, gate, w);
                if p.freq <= 0.0 {
                    return (f64::NAN, 0.0, 0.5);
                }
                let mut pan = 0.5;
                if let Some((l, r)) = lr {
                    let st = center - (yin.w / 2) as i64;
                    let (a, b) = (st.max(0) as usize, ((st + yin.w as i64).max(0) as usize).min(x.len()));
                    let rms = |c: &[f32]| c.get(a..b).unwrap_or(&[]).iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt();
                    let (ml, mr) = (rms(l), rms(r));
                    if ml + mr > 0.0 {
                        pan = mr / (ml + mr);
                    }
                }
                // (kept as the page keeps it, in single precision)
                ((p.freq as f32 as f64).log2(), (p.rms * std::f64::consts::SQRT_2) as f32, pan as f32)
            })
            .collect::<Vec<_>>()
    })?
    .into_iter()
    .flatten()
    .collect();
    let line = clean_line(&raw.iter().map(|r| r.0).collect::<Vec<_>>());
    let mut an = Analysis { pans: lr.map(|_| vec![]), snapped: k.snap, fmax: top, ..Analysis::empty(Kind::Melody, sr, hop, x.len()) };
    for (l, (_, a, pan)) in line.iter().zip(&raw) {
        if !l.is_nan() {
            let f = 2f64.powf(*l);
            an.freqs.push(if k.snap { snap_hz(f) } else { f } as f32);
            an.amps.push(*a);
            an.phases.push(0.0);
            if let Some(p) = &mut an.pans {
                p.push(*pan);
            }
        }
        an.off.push(an.freqs.len());
    }
    Some(an)
}

/// A pitch track (octaves, NaN where there is none) without octave slips, jitter and blips.
fn clean_line(lf: &[f64]) -> Vec<f64> {
    let n = lf.len();
    let sm: Vec<f64> = (0..n)
        .map(|i| {
            if lf[i].is_nan() {
                return f64::NAN;
            }
            let mut w: Vec<f64> = lf[i.saturating_sub(3)..(i + 4).min(n)].iter().copied().filter(|v| !v.is_nan()).collect();
            w.sort_by(f64::total_cmp);
            let d = lf[i] - w[w.len() / 2];
            if (d.abs() - 1.0).abs() < 0.1 { lf[i] - d.signum() } else { lf[i] }
        })
        .collect();
    let near = |i: Option<usize>, or: f64| i.and_then(|i| sm.get(i)).copied().filter(|v| !v.is_nan()).unwrap_or(or);
    let mut out: Vec<f64> = (0..n)
        .map(|i| {
            let v = sm[i];
            if v.is_nan() {
                return v;
            }
            let (a, b) = (near(i.checked_sub(1), v), near(Some(i + 1), v));
            a.min(b).max(a.max(b).min(v))
        })
        .collect();
    let mut i = 0;
    while i < n {
        let run = out[i..].iter().take_while(|v| !v.is_nan()).count();
        if run < 3 {
            out[i..i + run].fill(f64::NAN);
        }
        i += run.max(1);
    }
    out
}

/// Notes as an analysis (for the display, the notes made of it and the band).
pub fn of_notes(notes: &[TNote], sr: f64, length: usize) -> Analysis {
    let hop = 512;
    let n = length.div_ceil(hop) + 1;
    let mut per: Vec<Vec<(f32, f32)>> = vec![vec![]; n];
    for t in notes {
        let (a, b) = ((t.t0 * sr / hop as f64).floor().max(0.0) as usize, (t.t1 * sr / hop as f64).ceil().max(0.0) as usize);
        for p in per.iter_mut().take(b.saturating_add(1)).skip(a) {
            p.push((t.hz() as f32, t.amp() as f32));
        }
    }
    let mut an = Analysis { snapped: true, ..Analysis::empty(Kind::Notes, sr, hop, length) };
    for p in per {
        for (f, a) in p {
            an.freqs.push(f);
            an.amps.push(a);
            an.phases.push(0.0);
        }
        an.off.push(an.freqs.len());
    }
    an
}
