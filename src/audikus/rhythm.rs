//! Attacks: where they are, the tempo they make, and a layer of them on top.

use super::analyze::Analysis;
use super::carrier::{read, Osc, OscKind};
use super::fft::Res;
use super::settings::{TransFrom, Window};
use rayon::prelude::*;
use std::f64::consts::{PI, SQRT_2};

/// How much the spectrum grows, every 512 samples.
pub struct Onsets {
    env: Vec<f64>,
    sr: f64,
}
const HOP: usize = 512;

impl Onsets {
    pub fn of(x: &[f32], sr: f64) -> Self {
        let res = Res::new(1024, 1, Window::Hann, sr);
        let n = x.len().div_ceil(HOP) + 1;
        let env = (0..n.div_ceil(128))
            .into_par_iter()
            .map_init(|| res.work(), |w, c| {
                let mut mags = |f: usize| -> Vec<f64> {
                    res.frame(x, (f * HOP) as i64, w);
                    w.out.iter().map(|c| (100.0 * c.norm()).ln_1p()).collect()
                };
                let from = c * 128;
                let mut prev = if from > 0 { mags(from - 1) } else { vec![0.0; 513] };
                (from..(from + 128).min(n))
                    .map(|f| {
                        let now = mags(f);
                        let s = now.iter().zip(&prev).skip(1).map(|(a, b)| (a - b).max(0.0)).sum::<f64>();
                        prev = now;
                        s
                    })
                    .collect::<Vec<_>>()
            })
            .flatten_iter()
            .collect();
        Self { env, sr }
    }

    /// The attacks, in samples.
    pub fn pick(&self, x: &[f32], sens: f64) -> Vec<usize> {
        let (env, n) = (&self.env, self.env.len());
        let gap = (0.05 * self.sr / HOP as f64).round() as usize;
        let mean = env.iter().sum::<f64>() / n.max(1) as f64;
        let (mut out, mut last) = (Vec::new(), None);
        for i in 1..n.saturating_sub(1) {
            if env[i] <= env[i - 1] || env[i] < env[i + 1] || last.is_some_and(|l| i - l < gap) {
                continue;
            }
            let mut w = env[i.saturating_sub(8)..(i + 9).min(n)].to_vec();
            w.sort_by(f64::total_cmp);
            if env[i] < w[w.len() / 2] + mean * 0.5 / sens {
                continue;
            }
            last = Some(i);
            // the 32 samples where it rises most
            let (mut best, mut rise, mut prev) = (i * HOP, f64::NEG_INFINITY, 0.0);
            for s in (i * HOP - HOP..(i * HOP + HOP / 2).min(x.len().saturating_sub(32))).step_by(32) {
                let e: f64 = x[s..s + 32].iter().map(|v| (*v as f64).powi(2)).sum();
                if e - prev > rise {
                    (best, rise) = (s, e - prev);
                }
                prev = e;
            }
            out.push(best);
        }
        out
    }

    /// The tempo, and where the first beat is (seconds).
    pub fn tempo(&self) -> (f64, f64) {
        let (env, n, fps) = (&self.env, self.env.len(), self.sr / HOP as f64);
        let w = (fps * 0.5).round() as usize;
        // without slow changes of loudness
        let e: Vec<f64> = (0..n)
            .map(|i| {
                let s = &env[i.saturating_sub(w)..(i + w + 1).min(n)];
                (env[i] - s.iter().sum::<f64>() / s.len() as f64).max(0.0)
            })
            .collect();
        let at = |p: f64| {
            let (i, f) = (p as usize, p.fract());
            e.get(i).zip(e.get(i + 1)).map(|(a, b)| a * (1.0 - f) + b * f)
        };
        let bpm = (0..=280)
            .into_par_iter()
            .map(|i| {
                let bpm = 60.0 + i as f64 * 0.5;
                let ac: f64 = [1.0, 2.0, 4.0].iter().map(|m| (0..n).map_while(|i| Some(e[i] * at(i as f64 + 60.0 / bpm * fps * m)?)).sum::<f64>() / m).sum();
                // (120 is the likeliest)
                (bpm, ac * (-0.5 * ((bpm / 120.0f64).log2() / 0.9).powi(2)).exp())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .fold((120.0, 0.0), |b, x| if x.1 > b.1 { x } else { b })
            .0;
        let period = 60.0 / bpm * fps;
        let mut best = (0.0, -1.0);
        let mut ph = 0.0;
        while ph < period {
            let s: f64 = (0..).map(|k| ph + k as f64 * period).map_while(&at).sum();
            if s > best.1 {
                best = (ph, s);
            }
            ph += 0.25;
        }
        (bpm, best.0 / fps)
    }
}

pub struct Attack {
    pub from: TransFrom,
    /// Samples.
    pub len: f64,
    pub level: f64,
}

/// The attacks again: cut out of the original, or played by the waveform as loud as they were.
pub fn layer(src: &[&[f32]], sr: f64, onsets: &[usize], a: &Attack, osc: &Osc, an: &Analysis, sides: usize) -> Vec<Vec<f32>> {
    let n = src[0].len();
    let mut out = vec![vec![0f32; n]; sides];
    let len = a.len.round().max(8.0);
    let (pre, hold) = ((0.001 * sr).round(), (len * 0.25).round());
    let env: Vec<f64> = (0..(pre + len) as usize)
        .map(|i| {
            let i = i as f64;
            if i < pre {
                i / pre
            } else if i < pre + hold {
                1.0
            } else {
                0.5 + 0.5 * (PI * (i - pre - hold) / (len - hold)).cos()
            }
        })
        .collect();
    for &t in onsets {
        // (where in the envelope, where in the sound)
        let places = || (0..env.len()).filter_map(|i| (t + i).checked_sub(pre as usize).filter(|k| *k < n).map(|k| (i, k)));
        if a.from == TransFrom::Original {
            for (ch, out) in out.iter_mut().enumerate() {
                let s = src[ch.min(src.len() - 1)];
                for (i, k) in places() {
                    out[k] += (s[k] as f64 * env[i] * a.level) as f32;
                }
            }
            continue;
        }
        let (mut e, mut count) = (0.0, 0);
        for (_, k) in places() {
            let v = src.iter().map(|s| s[k] as f64).sum::<f64>() / src.len() as f64;
            e += v * v;
            count += 1;
        }
        let amp = (e / count.max(1) as f64).sqrt() * SQRT_2 * a.level;
        // a table plays the loudest partial of that moment
        let f = (t as f64 / an.hop as f64).round() as usize;
        let f = f.min(an.frames().saturating_sub(1));
        let hz = if osc.kind == OscKind::Table && an.off[f + 1] > an.off[f] { an.freqs[an.off[f]] as f64 } else { 220.0 };
        for (i, k) in places() {
            let y = (read(osc, i, hz, sr) * env[i] * amp) as f32;
            out.iter_mut().for_each(|o| o[k] += y);
        }
    }
    out
}
