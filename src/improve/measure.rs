//! What a sound is like, in numbers: where it starts and ends, its noise, tone and envelopes.

use crate::audio::AudioBuf;
use crate::dsp::clean::filtfilt_highpass;
use crate::dsp::fft::{Fft, C32};
use crate::dsp::pitch_detect::{analyze, DetectSettings, PitchTrack, Summary};

/// Third-octave bands from 20 Hz.
pub const BANDS: usize = 30;
/// Moments of the envelopes, ms after the start.
pub const TIMES: [f32; 21] = [0.0, 1.0, 2.0, 3.0, 5.0, 7.0, 10.0, 14.0, 20.0, 28.0, 40.0, 56.0, 80.0, 113.0, 160.0, 226.0, 320.0, 452.0, 640.0, 905.0, 1280.0];
/// Where the envelopes' low, mid and high part meet, Hz.
pub const SPLIT: [f64; 2] = [200.0, 3000.0];
/// Quieter than this under the loudest moment counts as nothing, dB.
pub const BOTTOM: f32 = -60.0;
/// The numbers the type is told from.
pub const FEATURES: usize = 10;

pub fn band_hz(i: usize) -> f32 {
    20.0 * 2f32.powf(i as f32 / 3.0)
}

/// How a sound is made up: what a target gives, and what a sound is compared by.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    /// Level of each third-octave band against the whole, dB.
    pub curve: [f32; BANDS],
    /// Level at `TIMES` of the low, mid and high part, each against its loudest moment, dB.
    pub env: [[f32; TIMES.len()]; 3],
    /// Time to fall 20 dB from the loudest moment, ms.
    pub d20: f32,
    /// The loudest moment of the first 10 ms against the loudest of all, dB.
    pub snap: f32,
    /// Peak over average level, dB.
    pub crest: f32,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub sr: u32,
    pub len: usize,
    /// The hit alone, in samples: for drums.
    pub hit: (usize, usize),
    /// All that sounds: for voices and noises.
    pub all: (usize, usize),
    pub peak_db: f32,
    /// Background under the loudest moment, dB; only a steady one counts (`noisy`).
    pub floor_db: f32,
    pub noisy: bool,
    /// Full-scale samples in a row: it was clipped before it got here.
    pub clipped: bool,
    pub hz: Option<f32>,
    pub hz_low: Option<f32>,
    pub voiced: f32,
    /// The strongest frequency above 45 Hz.
    pub main_hz: f32,
    /// How far the worst band from 2 to 10 kHz sticks out from those around it, dB.
    pub harsh: (f32, f32),
    pub shape: Shape,
    pub features: [f32; FEATURES],
}

pub fn db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}
pub fn gain(d: f32) -> f32 {
    10f32.powf(d / 20.0)
}

/// Level around every sample (RMS over `ms`).
pub fn envelope(x: &[f32], sr: u32, ms: f32) -> Vec<f32> {
    let h = ((ms * 0.0005 * sr as f32) as usize).max(1);
    let mut sum = Vec::with_capacity(x.len() + 1);
    let mut acc = 0.0f64;
    sum.push(0.0);
    for s in x {
        acc += (*s as f64) * (*s as f64);
        sum.push(acc);
    }
    (0..x.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(h), (i + h).min(x.len()));
            ((sum[b] - sum[a]) / (b - a) as f64).max(0.0).sqrt() as f32
        })
        .collect()
}

/// The sound's low, mid and high part; together they are the sound again.
pub fn split(x: &[f32], sr: u32) -> [Vec<f32>; 3] {
    let up = filtfilt_highpass(x, sr, SPLIT[0]);
    let high = filtfilt_highpass(x, sr, SPLIT[1]);
    let low = x.iter().zip(&up).map(|(a, b)| a - b).collect();
    let mid = up.iter().zip(&high).map(|(a, b)| a - b).collect();
    [low, mid, high]
}

/// `points` (at `TIMES`) at `ms`.
pub fn at_time(points: &[f32; TIMES.len()], ms: f32) -> f32 {
    let j = TIMES.partition_point(|t| *t <= ms);
    if j >= TIMES.len() {
        // on at the slope it ends with
        let n = TIMES.len() - 1;
        let slope = ((points[n] - points[n - 1]) / (TIMES[n] - TIMES[n - 1])).min(0.0);
        return (points[n] + slope * (ms - TIMES[n])).max(BOTTOM);
    }
    let i = j.max(1) - 1;
    let u = ((ms - TIMES[i]) / (TIMES[i + 1] - TIMES[i])).clamp(0.0, 1.0);
    points[i] + (points[i + 1] - points[i]) * u
}

/// Power at every bin of one long transform of (up to 3 s of) `x`, and its bins' width in Hz.
fn power(x: &[f32], sr: u32) -> (Vec<f32>, f32) {
    let x = &x[..x.len().min(1 << 17)];
    let n = x.len().next_power_of_two().max(1 << 14);
    let mut v = vec![0.0f32; n];
    v[..x.len()].copy_from_slice(x);
    // (only the end is faded: the start is where the hit is)
    let f = x.len() / 4;
    for i in 0..f {
        v[x.len() - 1 - i] *= i as f32 / f as f32;
    }
    let mut fft = Fft::new(n);
    let mut out = vec![C32::new(0.0, 0.0); fft.bins()];
    fft.forward(&v, &mut out);
    (out.iter().map(|c| c.norm_sqr()).collect(), sr as f32 / n as f32)
}

fn sum_db(p: &[f32], bin: f32, lo: f32, hi: f32) -> f32 {
    let a = ((lo / bin).ceil() as usize).min(p.len());
    let b = ((hi / bin).ceil() as usize).clamp(a, p.len());
    10.0 * (p[a..b].iter().sum::<f32>() + 1e-12).log10()
}

pub fn curve_of(x: &[f32], sr: u32) -> [f32; BANDS] {
    curve_from(&power(x, sr))
}

fn curve_from((p, bin): &(Vec<f32>, f32)) -> [f32; BANDS] {
    let edge = 2f32.powf(1.0 / 6.0);
    let all = sum_db(p, *bin, 17.0, 20_000.0);
    std::array::from_fn(|i| (sum_db(p, *bin, band_hz(i) / edge, band_hz(i) * edge) - all).max(-90.0))
}

/// The shape of `x`, which starts with the sound.
pub fn shape_of(x: &[f32], sr: u32) -> Shape {
    let curve = curve_of(x, sr);
    let at = |ms: f32| ((ms * 0.001 * sr as f32) as usize).min(x.len().saturating_sub(1));
    let env = split(x, sr).map(|part| {
        let e = envelope(&part, sr, 5.0);
        let top = e.iter().fold(1e-9f32, |m, v| m.max(*v));
        TIMES.map(|t| if (t * 0.001 * sr as f32) as usize >= x.len() { BOTTOM } else { db(e[at(t)] / top).max(BOTTOM) })
    });
    let e = envelope(x, sr, 5.0);
    let (k, top) = loudest(&e);
    let d20 = e[k..].iter().position(|v| *v < top * 0.1).unwrap_or(e.len() - k) as f32 * 1000.0 / sr as f32;
    let snap = db(e[..=at(10.0)].iter().fold(0.0f32, |m, v| m.max(*v)) / top.max(1e-9));
    let body = &x[..x.len().min(sr as usize / 2)];
    let rms = (body.iter().map(|s| s * s).sum::<f32>() / body.len().max(1) as f32).sqrt();
    let crest = db(body.iter().fold(0.0f32, |m, s| m.max(s.abs())) / rms.max(1e-9));
    Shape { curve, env, d20, snap, crest }
}

fn loudest(e: &[f32]) -> (usize, f32) {
    e.iter().enumerate().fold((0, 0.0), |m, (i, v)| if *v > m.1 { (i, *v) } else { m })
}

/// The background's level under the peak (dB), and whether it is one: steady, not a fading tail.
fn background(e: &[f32], top: f32, sr: u32) -> (f32, bool) {
    let step = (sr as usize / 100).max(1);
    let v: Vec<f32> = e.iter().step_by(step).map(|x| db(*x / top)).collect();
    // digital silence says nothing about the recording
    let mut s: Vec<f32> = v.iter().copied().filter(|d| *d > -85.0).collect();
    if s.len() < 5 {
        return (-90.0, false);
    }
    s.sort_by(|a, b| a.total_cmp(b));
    let floor = s[s.len() / 10];
    // the longest stretch that stays near the floor
    let (mut best, mut run) = (Vec::new(), Vec::new());
    for d in v.iter().chain([&0.0]) {
        if *d < floor + 9.0 && *d > -85.0 {
            run.push(*d);
        } else if run.len() > best.len() {
            best = std::mem::take(&mut run);
        } else {
            run.clear();
        }
    }
    if best.len() < 6 {
        return (floor, false);
    }
    // its slope, dB per second: a tail falls
    let n = best.len() as f32;
    let (mx, my) = ((n - 1.0) / 2.0, best.iter().sum::<f32>() / n);
    let (mut a, mut b) = (0.0, 0.0);
    for (i, d) in best.iter().enumerate() {
        a += (i as f32 - mx) * (d - my);
        b += (i as f32 - mx).powi(2);
    }
    let slope = a / b.max(1e-9) * 100.0;
    (floor, slope.abs() < 35.0 && floor < -14.0)
}

pub fn measure(buf: &AudioBuf) -> Option<Report> {
    let sr = buf.sample_rate;
    if buf.len() < 64 || sr < 4000 {
        return None;
    }
    let raw: Vec<f32> = buf.mono().iter().map(|s| if s.is_finite() { s.clamp(-1e3, 1e3) } else { 0.0 }).collect();
    // rumble must not hide where the hit is
    let x = filtfilt_highpass(&filtfilt_highpass(&raw, sr, 40.0), sr, 40.0);
    let e = envelope(&x, sr, 5.0);
    let (k, top) = loudest(&e);
    if top < 1e-5 {
        return None;
    }
    let (floor_db, noisy) = background(&e, top, sr);
    let under = |rel: f32, over: f32| top * gain(rel.max(if noisy { floor_db + over } else { -90.0 }).min(-9.0));
    let gap = |ms: f32| (ms * 0.001 * sr as f32) as usize;
    // backwards from the loudest moment to a pause, and forwards to one
    let edge = |step: isize, thr: f32, pause: usize| {
        let (mut last, mut i, mut quiet) = (k, k as isize, 0);
        while i >= 0 && (i as usize) < e.len() && quiet <= pause {
            if e[i as usize] > thr {
                (last, quiet) = (i as usize, 0);
            } else {
                quiet += 1;
            }
            i += step;
        }
        last
    };
    // a long way up to it is something else before the hit
    let on = [-28.0, -22.0, -17.0, -12.0].into_iter().map(|d| edge(-1, under(d, 8.0), gap(30.0))).find(|on| k - on < gap(120.0)).unwrap_or_else(|| edge(-1, under(-28.0, 8.0), gap(30.0)));
    // quiet noise and then a sudden hit: it starts at the hit
    let sudden = edge(-1, under(-17.0, 8.0), gap(30.0));
    let on = if sudden > on + gap(15.0) && e[sudden..(sudden + gap(10.0)).min(e.len())].iter().any(|v| *v > top * gain(-9.0)) { sudden } else { on };
    let off = edge(1, under(-45.0, 5.0), gap(60.0));
    // (the envelope looks 2.5 ms ahead: find where the sound itself begins)
    let crisp = |from: usize| {
        let to = (from + gap(8.0)).min(x.len());
        let pk = x[from..to].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        (from..to).find(|i| x[*i].abs() >= 0.1 * pk).unwrap_or(from)
    };
    let hit = (crisp(on), (off + 1).min(x.len()));
    let thr = under(-40.0, 6.0);
    let first = e.iter().position(|v| *v > thr).unwrap_or(0).min(hit.0);
    let thr = under(-50.0, 4.0);
    let last = e.iter().rposition(|v| *v > thr).unwrap_or(x.len() - 1).max(off);
    let all = (first, (last + 1).min(x.len()));
    let part = &raw[hit.0..hit.1.max(hit.0 + 64).min(raw.len())];
    let shape = shape_of(part, sr);
    let spec = power(part, sr);
    let (p, bin) = (&spec.0, spec.1);
    let from = ((45.0 / bin) as usize).min(p.len() - 1);
    let main_hz = (from + p[from..].iter().enumerate().fold((0, 0.0f32), |m, (i, v)| if *v > m.1 { (i, *v) } else { m }).0) as f32 * bin;
    // the band that sticks out most
    let c = &shape.curve;
    let harsh = (20..=27).filter(|i| band_hz(*i) < sr as f32 * 0.45).map(|i| (c[i] - (c[i - 2] + c[i + 2]) * 0.5, band_hz(i))).fold((0.0f32, 3000.0), |m, v| if v.0 > m.0 { v } else { m });
    let t = pitch(&raw[all.0..all.1], sr, top);
    let mut hz: Vec<f32> = t.frames.iter().filter_map(|f| f.hz).collect();
    hz.sort_by(|a, b| a.total_cmp(b));
    let share = {
        let whole = sum_db(p, bin, 60.0, 20_000.0);
        move |lo, hi| (sum_db(p, bin, lo, hi) - whole).max(-60.0)
    };
    let bins = &p[((60.0 / bin) as usize).min(p.len() - 1)..((16_000.0 / bin) as usize).clamp(1, p.len())];
    let flat = if bins.is_empty() { 0.0 } else { 10.0 * (bins.iter().map(|v| (v + 1e-12).ln()).sum::<f32>() / bins.len() as f32).exp().log10() - 10.0 * (bins.iter().sum::<f32>() / bins.len() as f32 + 1e-12).log10() };
    let voiced = t.voiced_ratio();
    let peak = raw.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let features = [
        share(60.0, 150.0),
        share(150.0, 500.0),
        share(500.0, 2000.0),
        share(2000.0, 6000.0),
        share(6000.0, 20_000.0),
        shape.d20.max(1.0).ln() * 8.0,
        ((hit.1 - hit.0) as f32 * 1000.0 / sr as f32).max(1.0).ln() * 8.0,
        voiced * 40.0,
        flat,
        shape.crest,
    ];
    Some(Report {
        sr,
        len: raw.len(),
        hit,
        all,
        peak_db: db(peak),
        floor_db,
        noisy,
        clipped: peak > 0.98 && raw.windows(4).any(|w| w.iter().all(|s| s.abs() > 0.995 * peak && *s == w[0])),
        hz: t.summary(Summary::Median),
        hz_low: hz.get(hz.len() / 20).copied(),
        voiced,
        main_hz,
        harsh,
        shape,
        features,
    })
}

/// The pitch, whatever the sound's level.
pub fn pitch(x: &[f32], sr: u32, top: f32) -> PitchTrack {
    analyze(x, sr, &DetectSettings { min_hz: 45.0, max_hz: 1500.0, gate_db: db(top) - 30.0, hop: 512, ..Default::default() })
}
