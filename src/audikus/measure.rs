//! Comparing the result with the original, pictures of both, and notes out of an analysis.

use super::analyze::Analysis;
use super::fft::Res;
use super::settings::{Band, Window};
use super::TNote;
use rayon::prelude::*;
use std::collections::BTreeMap;

/// How close the result is: spectra in percent (100: the same), and the waveform's signal to
/// noise ratio in dB. Both at the level that fits best.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Match {
    pub spectral: f64,
    pub snr: f64,
}

pub fn compare(a: &[f32], b: &[f32], sr: f64) -> Match {
    let n = a.len().min(b.len());
    let res = Res::new(2048, 1, Window::Hann, sr);
    let sums = (0..n.div_ceil(1024))
        .into_par_iter()
        .map_init(|| (res.work(), res.work()), |(u, v), i| {
            res.frame(a, i as i64 * 1024, u);
            res.frame(b, i as i64 * 1024, v);
            u.out.iter().zip(&v.out).skip(1).fold([0.0; 3], |s, (x, y)| {
                let (x, y) = (x.norm(), y.norm());
                [s[0] + x * y, s[1] + y * y, s[2] + x * x]
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .fold([0.0; 3], |s, v| [s[0] + v[0], s[1] + v[1], s[2] + v[2]]);
    let left = |[xy, yy, xx]: [f64; 3]| {
        let g = if yy > 0.0 { xy / yy } else { 0.0 };
        (xx - 2.0 * g * xy + g * g * yy).max(0.0)
    };
    let wave = a.iter().zip(b).fold([0.0; 3], |s, (x, y)| {
        let (x, y) = (*x as f64, *y as f64);
        [s[0] + x * y, s[1] + y * y, s[2] + x * x]
    });
    Match {
        spectral: if sums[2] > 0.0 { (1.0 - (left(sums) / sums[2]).sqrt()).max(0.0) * 100.0 } else { 0.0 },
        snr: if wave[2] > 0.0 { 10.0 * (wave[2] / left(wave).max(1e-30)).log10() } else { 0.0 },
    }
}

/// Size of a spectrogram.
pub const SW: usize = 1200;
pub const SH: usize = 420;

/// Levels in dB, `SW` x `SH`, the highest pitch on top.
pub fn spectrogram(x: &[f32], sr: f64, fmin: f64, fmax: f64) -> Vec<f32> {
    let res = Res::new(if sr > 60000.0 { 4096 } else { 2048 }, 1, Window::Hann, sr);
    let half = res.m / 2;
    let (lo, hi) = (fmin.log2(), fmax.min(sr / 2.0).log2());
    let bin: Vec<f64> = (0..=SH).map(|y| 2f64.powf(hi - (hi - lo) * y as f64 / SH as f64) / res.bin_hz).collect();
    let cols: Vec<Vec<f32>> = (0..SW)
        .into_par_iter()
        .map_init(|| res.work(), |w, c| {
            res.frame(x, ((c as f64 + 0.5) / SW as f64 * x.len() as f64).round() as i64, w);
            let db: Vec<f64> = w.out.iter().map(|c| 10.0 * (c.norm_sqr() * res.norm2 + 1e-14).log10()).collect();
            (0..SH)
                .map(|y| {
                    let (b0, b1) = (bin[y + 1], bin[y]);
                    if b1 - b0 < 1.0 {
                        let m = (b0 + b1) / 2.0;
                        let k = (m as usize).min(half - 1);
                        (db[k] + (db[k + 1] - db[k]) * (m - k as f64).min(1.0)) as f32
                    } else {
                        db[(b0.ceil() as usize).min(half)..=(b1 as usize).min(half)].iter().fold(-140.0, |m: f64, v| m.max(*v)) as f32
                    }
                })
                .collect()
        })
        .collect();
    (0..SH).flat_map(|y| cols.iter().map(move |c| c[y])).collect()
}

/// Where the partials are on the same picture: 0 (none) to 1 (full scale).
pub fn tracks(an: &Analysis, (fmin, fmax, floor): (f64, f64, f64)) -> Vec<f32> {
    let mut px = vec![0f32; SW * SH];
    let (lo, hi, n) = (fmin.log2(), fmax.log2(), an.frames());
    for f in 0..n {
        let x0 = f * SW / n;
        let x1 = ((f + 1) * SW / n).max(x0 + 1);
        for p in an.off[f]..an.off[f + 1] {
            let y = ((1.0 - ((an.freqs[p] as f64).log2() - lo) / (hi - lo)) * (SH - 1) as f64).round();
            if !(0.0..SH as f64).contains(&y) {
                continue;
            }
            let v = ((20.0 * (an.amps[p] as f64).log10() - floor) / -floor).clamp(0.0, 1.0) as f32 * 0.75 + 0.25;
            for y in [y as usize, (y as usize + 1).min(SH - 1)] {
                px[y * SW + x0..y * SW + x1].iter_mut().for_each(|p| *p = p.max(v));
            }
        }
    }
    px
}

/// The loudest `poly` partials of every moment as notes (seconds; the key is a whole one).
pub fn to_notes(an: &Analysis, poly: usize, band: Option<Band>) -> Vec<TNote> {
    struct Held {
        t0: usize,
        a: f64,
        miss: u32,
        last: usize,
    }
    let max = an.amps.iter().fold(0f32, |m, a| m.max(*a)) as f64;
    if max <= 0.0 {
        return vec![];
    }
    let min = max * 10f64.powf(-50.0 / 20.0);
    let dt = an.hop as f64 / an.sr;
    let mut held: BTreeMap<i32, Held> = BTreeMap::new();
    let mut out = Vec::new();
    for f in 0..=an.frames() {
        let mut now: BTreeMap<i32, f64> = BTreeMap::new();
        if f < an.frames() {
            let peaks = (an.off[f]..an.off[f + 1]).filter_map(|p| {
                let (hz, a) = (an.freqs[p] as f64, an.amps[p] as f64);
                let key = (69.0 + 12.0 * (hz / 440.0).log2()).round() as i32;
                (a >= min && band.is_none_or(|b| b.keeps(hz)) && (0..128).contains(&key)).then_some((key, a))
            });
            for (key, a) in peaks.take(poly) {
                let v = now.entry(key).or_insert(0.0);
                *v = v.max(a);
            }
        }
        for (&key, &a) in &now {
            let h = held.entry(key).or_insert(Held { t0: f, a, miss: 0, last: f });
            (h.a, h.miss, h.last) = (h.a.max(a), 0, f);
        }
        held.retain(|key, h| {
            if now.contains_key(key) {
                return true;
            }
            h.miss += 1;
            if h.miss <= 2 && f < an.frames() {
                return true;
            }
            // (one that lasts a single frame is a blip)
            if h.last > h.t0 {
                let vel = (127.0 * (1.0 + 20.0 * (h.a / max).log10() / 48.0)).round().clamp(1.0, 127.0);
                out.push(TNote { t0: h.t0 as f64 * dt, t1: (h.last + 1) as f64 * dt, key: *key as f64, vel, drum: false });
            }
            false
        });
    }
    out.sort_by(|a, b| a.t0.total_cmp(&b.t0).then(a.key.total_cmp(&b.key)));
    out
}
