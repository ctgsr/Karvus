//! The WORLD vocoder (M. Morise; DIO + StoneMask pitch, CheapTrick spectral envelope, D4C
//! aperiodicity, and its synthesiser) and the tuning engines built on it: a hard flatten to the
//! target, a soft retune (amount, glide, vibrato), a pitch-adaptive vocal-tract warp, and a
//! harmonic + noise resynthesis. Breathiness reshapes the aperiodicity before synthesis.

use super::fft::C32;
use super::shape::{istft, stft};
use rsworld_sys as w;
use std::os::raw::c_int;

/// WORLD's frame period (ms).
pub const FRAME_MS: f64 = 5.0;
/// WORLD's bands reach 4 kHz: slower sounds are left as they are.
pub const MIN_RATE: u32 = 8000;

pub struct Analysis {
    pub fs: u32,
    pub f0: Vec<f64>,
    pub times: Vec<f64>,
    pub sp: Vec<Vec<f64>>,
    pub ap: Vec<Vec<f64>>,
    pub fft: usize,
}

/// Rows of a matrix as the `double**` WORLD reads and writes.
fn rows(m: &mut [Vec<f64>]) -> Vec<*mut f64> {
    m.iter_mut().map(|r| r.as_mut_ptr()).collect()
}

/// DIO + StoneMask pitch (Hz per 5 ms frame, 0 = unvoiced) between 50 and 500 Hz.
pub fn pitch(x: &[f64], fs: u32, floor: f64, ceil: f64) -> (Vec<f64>, Vec<f64>) {
    unsafe {
        let mut o: w::DioOption = std::mem::zeroed();
        w::InitializeDioOption(&mut o);
        o.f0_floor = floor;
        o.f0_ceil = ceil;
        o.frame_period = FRAME_MS;
        let n = w::GetSamplesForDIO(fs as c_int, x.len() as c_int, FRAME_MS).max(1) as usize;
        let mut t = vec![0.0; n];
        let mut f0 = vec![0.0; n];
        w::Dio(x.as_ptr(), x.len() as c_int, fs as c_int, &o, t.as_mut_ptr(), f0.as_mut_ptr());
        let mut refined = vec![0.0; n];
        w::StoneMask(x.as_ptr(), x.len() as c_int, fs as c_int, t.as_ptr(), f0.as_ptr(), n as c_int, refined.as_mut_ptr());
        (refined, t)
    }
}

/// CheapTrick envelope and D4C aperiodicity for a given pitch contour.
pub fn envelopes(x: &[f64], fs: u32, f0: &[f64], t: &[f64]) -> (Vec<Vec<f64>>, Vec<Vec<f64>>, usize) {
    unsafe {
        let mut ct: w::CheapTrickOption = std::mem::zeroed();
        w::InitializeCheapTrickOption(fs as c_int, &mut ct);
        ct.f0_floor = 71.0;
        w::GetFFTSizeForCheapTrick(fs as c_int, &mut ct);
        let fft = ct.fft_size as usize;
        let bins = fft / 2 + 1;
        let mut sp = vec![vec![0.0; bins]; f0.len()];
        let mut ptr = rows(&mut sp);
        w::CheapTrick(x.as_ptr(), x.len() as c_int, fs as c_int, t.as_ptr(), f0.as_ptr(), f0.len() as c_int, &ct, ptr.as_mut_ptr());
        let mut d4: w::D4COption = std::mem::zeroed();
        w::InitializeD4COption(&mut d4);
        let mut ap = vec![vec![0.0; bins]; f0.len()];
        let mut ptr = rows(&mut ap);
        w::D4C(x.as_ptr(), x.len() as c_int, fs as c_int, t.as_ptr(), f0.as_ptr(), f0.len() as c_int, fft as c_int, &d4, ptr.as_mut_ptr());
        sanitize(&mut sp, &mut ap);
        (sp, ap, fft)
    }
}

/// D4C gives NaN where a band has no energy at all (0 / 0), and one NaN poisons the whole
/// synthesis: such bins take the nearest finite value in their frame (1, fully aperiodic, if
/// none), and the envelope gets a tiny positive floor.
fn sanitize(sp: &mut [Vec<f64>], ap: &mut [Vec<f64>]) {
    for row in sp.iter_mut() {
        for v in row.iter_mut() {
            if !v.is_finite() || *v < 1e-16 {
                *v = 1e-16;
            }
        }
    }
    for row in ap.iter_mut() {
        if row.iter().all(|v| v.is_finite()) {
            continue;
        }
        let mut last = row.iter().copied().find(|v| v.is_finite()).unwrap_or(1.0 - 1e-12);
        for v in row.iter_mut() {
            if v.is_finite() {
                last = *v;
            } else {
                *v = last;
            }
        }
    }
}

/// WORLD's synthesiser, `len` samples long.
pub fn synthesize(f0: &[f64], sp: &mut [Vec<f64>], ap: &mut [Vec<f64>], fft: usize, fs: u32, len: usize) -> Vec<f64> {
    let at: Vec<usize> = (0..f0.len()).collect();
    synthesize_at(f0, &at, sp, ap, fft, fs, len)
}

/// The FFT size of WORLD's envelopes at a sample rate.
pub fn fft_size(fs: u32) -> usize {
    unsafe {
        let mut ct: w::CheapTrickOption = std::mem::zeroed();
        w::InitializeCheapTrickOption(fs as c_int, &mut ct);
        ct.f0_floor = 71.0;
        w::GetFFTSizeForCheapTrick(fs as c_int, &mut ct);
        ct.fft_size as usize
    }
}

/// WORLD's synthesiser with frame `i` taking the envelopes of `at[i]`: a stretch without a
/// copy of every envelope.
pub fn synthesize_at(f0: &[f64], at: &[usize], sp: &[Vec<f64>], ap: &[Vec<f64>], fft: usize, fs: u32, len: usize) -> Vec<f64> {
    let mut y = vec![0.0; len];
    if f0.is_empty() || len == 0 || at.len() != f0.len() || sp.is_empty() || ap.is_empty() {
        return y;
    }
    // WORLD reads the last two frames, so a single one is given twice
    if let ([f], [i]) = (f0, at) {
        return synthesize_at(&[*f; 2], &[*i; 2], sp, ap, fft, fs, len);
    }
    let row = |m: &[Vec<f64>]| -> Vec<*const f64> { at.iter().map(|i| m[(*i).min(m.len() - 1)].as_ptr()).collect() };
    let (sp_p, ap_p) = (row(sp), row(ap));
    unsafe {
        w::Synthesis(f0.as_ptr(), f0.len() as c_int, sp_p.as_ptr(), ap_p.as_ptr(), fft as c_int, FRAME_MS, fs as c_int, len as c_int, y.as_mut_ptr());
    }
    y
}

/// Full analysis with the pitch contour `f0` used for the envelopes.
pub fn analyze(x: &[f64], fs: u32) -> Analysis {
    let (f0, times) = pitch(x, fs, 50.0, 500.0);
    let (sp, ap, fft) = envelopes(x, fs, &f0, &times);
    Analysis { fs, f0, times, sp, ap, fft }
}

// ------------------------------------------------------------------ helpers

/// Breathiness: `amount` 0 = fully periodic, 1 = unchanged, 5 = very breathy; `hf_bias` 0 acts
/// on every frequency, 1 only above 1.5 kHz (ramping in over 3 kHz).
pub fn shape_aperiodicity(ap: &mut [Vec<f64>], fs: u32, amount: f64, hf_bias: f64) {
    let amount = if amount.is_finite() { amount.clamp(0.0, 5.0) } else { 1.0 };
    if amount == 1.0 {
        return;
    }
    let bias = if hf_bias.is_finite() { hf_bias.clamp(0.0, 1.0) } else { 0.0 };
    let Some(bins) = ap.first().map(|r| r.len()) else { return };
    let exps: Vec<Option<f64>> = (0..bins)
        .map(|k| {
            let f = k as f64 * fs as f64 / 2.0 / (bins - 1).max(1) as f64;
            let ramp = ((f - 1500.0) / 3000.0).clamp(0.0, 1.0);
            let b = (1.0 - bias) + ramp * bias;
            let eff = 1.0 + (amount - 1.0) * b;
            (eff >= 1e-6).then(|| 1.0 / eff)
        })
        .collect();
    for row in ap.iter_mut() {
        for (v, e) in row.iter_mut().zip(&exps) {
            *v = match e {
                Some(e) => v.clamp(0.0, 1.0).powf(*e).clamp(0.0, 1.0),
                None => 0.0,
            };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voicing {
    /// Only frames WORLD found voiced.
    Strict,
    /// Every frame voiced (pitch bridged over gaps).
    Force,
    /// Voiced regions grown by 3 frames on each side.
    Dilate,
}

impl Voicing {
    pub const ALL: [Voicing; 3] = [Voicing::Strict, Voicing::Force, Voicing::Dilate];
    pub fn label(self) -> &'static str {
        match self {
            Voicing::Strict => "Strict",
            Voicing::Force => "Force all voiced",
            Voicing::Dilate => "Dilate (+3 frames)",
        }
    }
}

fn synth_mask(f0: &[f64], v: Voicing) -> Vec<bool> {
    let voiced: Vec<bool> = f0.iter().map(|f| *f > 0.0).collect();
    match v {
        Voicing::Strict => voiced,
        Voicing::Force => vec![true; f0.len()],
        Voicing::Dilate => {
            let n = voiced.len();
            let mut out = voiced.clone();
            for (i, _) in voiced.iter().enumerate().filter(|(_, v)| **v) {
                for o in out.iter_mut().take((i + 4).min(n)).skip(i.saturating_sub(3)) {
                    *o = true;
                }
            }
            out
        }
    }
}

/// Pitch interpolated across unvoiced gaps (held at the ends); all-unvoiced becomes `target`.
pub fn fill_unvoiced(f0: &[f64], target: f64) -> Vec<f64> {
    let pts: Vec<(usize, f64)> = f0.iter().enumerate().filter(|(_, f)| **f > 0.0).map(|(i, f)| (i, *f)).collect();
    if pts.is_empty() {
        return vec![target; f0.len()];
    }
    (0..f0.len())
        .map(|i| {
            let j = pts.partition_point(|p| p.0 < i);
            if j == 0 {
                pts[0].1
            } else if j >= pts.len() {
                pts[pts.len() - 1].1
            } else {
                let (a, b) = (pts[j - 1], pts[j]);
                if b.0 == i { b.1 } else { a.1 + (b.1 - a.1) * (i - a.0) as f64 / (b.0 - a.0) as f64 }
            }
        })
        .collect()
}

fn lerp_at(v: &[f64], idx: f64) -> f64 {
    let n = v.len();
    let i = idx.clamp(0.0, (n - 1) as f64);
    let lo = i.floor() as usize;
    let hi = (lo + 1).min(n - 1);
    let w = i - lo as f64;
    v[lo] * (1.0 - w) + v[hi] * w
}

/// The envelope moved up by `ratio` (formants higher for ratio > 1).
pub fn shift_envelope(sp: &[f64], ratio: f64) -> Vec<f64> {
    if !ratio.is_finite() || ratio <= 0.0 {
        return sp.to_vec();
    }
    (0..sp.len()).map(|k| lerp_at(sp, k as f64 / ratio)).collect()
}

/// Frequency-dependent warp: low formants follow the pitch change by `beta`, fading to no warp
/// at `crossover` Hz.
pub fn warp_envelope(sp: &[f64], pitch_ratio: f64, fs: u32, beta: f64, crossover: f64) -> Vec<f64> {
    let n = sp.len();
    if n <= 1 || beta <= 1e-9 || !pitch_ratio.is_finite() || pitch_ratio <= 0.0 {
        return sp.to_vec();
    }
    let bin_hz = fs as f64 / 2.0 / (n - 1) as f64;
    (0..n)
        .map(|k| {
            let lb = beta * (1.0 - k as f64 * bin_hz / crossover.max(1.0)).max(0.0);
            lerp_at(sp, k as f64 / pitch_ratio.powf(lb))
        })
        .collect()
}

fn moving_average_edge(x: &[f64], w: usize) -> Vec<f64> {
    if w <= 1 || x.is_empty() {
        return x.to_vec();
    }
    let left = w / 2;
    let n = x.len() as isize;
    (0..n)
        .map(|i| (0..w as isize).map(|j| x[(i - left as isize + j).clamp(0, n - 1) as usize]).sum::<f64>() / w as f64)
        .collect()
}

/// Corrected log2 pitch: the slow part (120 ms average) pulled toward `target` by `amount`,
/// glided with a one-pole filter (`retune_ms`), plus the fast (vibrato) part times `vibrato`.
pub fn retune_log2(x: &[f64], target: f64, amount: f64, vibrato: f64, hop_s: f64, retune_ms: f64) -> Vec<f64> {
    let win = ((0.12 / hop_s).round() as usize).max(3);
    let slow = moving_average_edge(x, win);
    let mut y: Vec<f64> = slow.iter().map(|s| s + amount * (target - s)).collect();
    let tau = retune_ms / 1000.0;
    let alpha = if tau.is_finite() && tau > 0.0 { (-hop_s / tau.max(1e-6)).exp().clamp(0.0, 0.9999) } else { 0.0 };
    for i in 1..y.len() {
        y[i] = alpha * y[i - 1] + (1.0 - alpha) * y[i];
    }
    y.iter().zip(x.iter().zip(&slow)).map(|(y, (x, s))| y + vibrato * (x - s)).collect()
}

fn gaussian_smooth(x: &[f64], sigma: f64) -> Vec<f64> {
    if sigma <= 0.0 || x.len() < 2 {
        return x.to_vec();
    }
    let r = (4.0 * sigma).ceil() as isize;
    let k: Vec<f64> = (-r..=r).map(|i| (-0.5 * (i as f64 / sigma).powi(2)).exp()).collect();
    let s: f64 = k.iter().sum();
    let n = x.len() as isize;
    let refl = |i: isize| -> usize {
        let m = i.rem_euclid(2 * n);
        (if m < n { m } else { 2 * n - 1 - m }) as usize
    };
    (0..n).map(|i| (-r..=r).map(|j| x[refl(i + j)] * k[(j + r) as usize]).sum::<f64>() / s).collect()
}

/// Gives `synth` the short-term loudness of `orig` (Hann windows of `win`, hop `hop`, gain
/// clipped to `gmax`, smoothed by `sigma` frames).
pub fn match_rms(orig: &[f64], synth: &[f64], win: usize, hop: usize, gmax: f64, sigma: f64) -> Vec<f64> {
    let n = orig.len().min(synth.len());
    if n < win {
        return synth.to_vec();
    }
    let w: Vec<f64> = (0..win).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (win - 1) as f64).cos()).collect();
    let wr = (w.iter().map(|v| v * v).sum::<f64>() / win as f64).sqrt();
    let frames = 1 + (n - win) / hop;
    let rms = |x: &[f64], s: usize| {
        let e: f64 = (0..win).map(|i| x.get(s + i).filter(|_| s + i < n).map(|v| v * w[i]).unwrap_or(0.0).powi(2)).sum();
        (e / win as f64).sqrt() / (wr + 1e-12)
    };
    let mut gains = Vec::with_capacity(frames);
    let mut centers = Vec::with_capacity(frames);
    for f in 0..frames {
        let s = f * hop;
        gains.push((rms(orig, s) / (rms(synth, s) + 1e-8)).clamp(0.0, gmax));
        centers.push(s as f64 + win as f64 / 2.0);
    }
    let g = gaussian_smooth(&gains, sigma);
    synth
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let t = i as f64;
            let j = centers.partition_point(|c| *c < t);
            let gi = if j == 0 {
                g[0]
            } else if j >= g.len() {
                g[g.len() - 1]
            } else {
                let (c0, c1) = (centers[j - 1], centers[j]);
                g[j - 1] + (g[j] - g[j - 1]) * (t - c0) / (c1 - c0)
            };
            v * gi
        })
        .collect()
}

/// Suppresses spectral "splotches" of WORLD synthesis: voiced STFT frames whose 100 Hz–3 kHz
/// spectrum differs from their neighbours far more than usual get their magnitude
/// interpolated from the nearest clean frames (phase kept).
pub fn repair_artifacts(y: &[f64], fs: u32, f0: &[f64]) -> Vec<f64> {
    let (n, hop) = (2048usize, 512usize);
    let x: Vec<f32> = y.iter().map(|v| *v as f32).collect();
    let mut fr = stft(&x, n, hop);
    let nf = fr.len();
    if nf < 3 {
        return y.to_vec();
    }
    let bin_hz = fs as f64 / n as f64;
    let (lo, hi) = ((100.0 / bin_hz).ceil() as usize, ((3000.0 / bin_hz).floor() as usize).min(n / 2));
    let db: Vec<Vec<f64>> = fr.iter().map(|f| f[lo..=hi].iter().map(|c| 20.0 * (c.norm() as f64).max(1e-10).log10()).collect()).collect();
    let mut flux = vec![0.0f64; nf];
    let mut tmp = Vec::new();
    for i in 0..nf {
        let nb: Vec<usize> = (i.saturating_sub(3)..(i + 4).min(nf)).filter(|j| *j != i).collect();
        let mut acc = 0.0;
        for k in 0..db[i].len() {
            tmp.clear();
            tmp.extend(nb.iter().map(|j| db[*j][k]));
            tmp.sort_by(|a, b| a.total_cmp(b));
            let m = tmp.len();
            let med = if m % 2 == 1 { tmp[m / 2] } else { 0.5 * (tmp[m / 2 - 1] + tmp[m / 2]) };
            acc += (db[i][k] - med).powi(2);
        }
        flux[i] = (acc / db[i].len().max(1) as f64).sqrt();
    }
    let mut sorted = flux.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let med = sorted[nf / 2].max(1e-12);
    let flagged: Vec<bool> = flux.iter().map(|f| *f > 1.5 * med).collect();
    let hop_s = FRAME_MS / 1000.0;
    let repair: Vec<bool> = (0..nf)
        .map(|i| {
            if !flagged[i] {
                return false;
            }
            let solo = flux[i] / med > 2.0 || (i > 0 && flagged[i - 1]) || (i + 1 < nf && flagged[i + 1]);
            let wi = ((i as f64 * hop as f64 / fs as f64) / hop_s).round() as usize;
            solo && f0.get(wi.min(f0.len().saturating_sub(1))).map(|f| *f > 0.0).unwrap_or(false)
        })
        .collect();
    if !repair.iter().any(|r| *r) {
        return y.to_vec();
    }
    let clean: Vec<usize> = (0..nf).filter(|i| !repair[*i]).collect();
    let mags: Vec<Vec<f32>> = fr.iter().map(|f| f.iter().map(|c| c.norm()).collect()).collect();
    for i in (0..nf).filter(|i| repair[*i]) {
        let j = clean.partition_point(|c| *c < i);
        let (b, a) = (j.checked_sub(1).map(|k| clean[k]), clean.get(j).copied());
        let target: Vec<f32> = match (b, a) {
            (None, None) => continue,
            (Some(b), None) => mags[b].clone(),
            (None, Some(a)) => mags[a].clone(),
            (Some(b), Some(a)) => {
                let wb = (a - i) as f32 / (a - b) as f32;
                mags[b].iter().zip(&mags[a]).map(|(x, y)| wb * x + (1.0 - wb) * y).collect()
            }
        };
        for (c, m) in fr[i].iter_mut().zip(target) {
            let ph = c.arg();
            *c = C32::from_polar(m, ph);
        }
    }
    istft(&mut fr, n, hop, y.len()).into_iter().map(|v| v as f64).collect()
}

/// Adds `amp * cos(ph + dw * t)`: eight turning pointers side by side instead of a cosine for
/// every sample (the error stays near 1e-12 over a frame).
fn add_cosine(out: &mut [f64], amp: f64, ph: f64, dw: f64) {
    const N: usize = 8;
    let mut re: [f64; N] = std::array::from_fn(|i| amp * (ph + dw * i as f64).cos());
    let mut im: [f64; N] = std::array::from_fn(|i| amp * (ph + dw * i as f64).sin());
    let (s, c) = (dw * N as f64).sin_cos();
    for o in out.chunks_mut(N) {
        for (o, r) in o.iter_mut().zip(&re) {
            *o += r;
        }
        for i in 0..N {
            (re[i], im[i]) = (re[i] * c - im[i] * s, re[i] * s + im[i] * c);
        }
    }
}

/// Harmonic + noise resynthesis of WORLD parameters: harmonics summed as cosines (amplitudes
/// from the envelope, weighted by periodicity), noise shaped by envelope × aperiodicity,
/// windowed overlap-add at the frame rate, then scaled to the level the envelope implies.
pub fn hnm_synthesize(f0: &[f64], sp: &[Vec<f64>], ap: &[Vec<f64>], fs: u32, len: usize, seed: u64) -> Vec<f64> {
    use super::fft::Fft;
    let nf = f0.len();
    if nf == 0 {
        return vec![0.0; len];
    }
    let bins = sp[0].len();
    let n = (bins - 1) * 2;
    let hop = (fs as f64 * FRAME_MS / 1000.0) as usize;
    let mut out = vec![0.0f64; (nf - 1) * hop + n];
    let mut wsum = vec![0.0f64; out.len()];
    let win: Vec<f64> = (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos()).collect();
    let max_h = ((fs as f64 / 2.0 / 50.0) as usize + 1).min(500);
    let mut rng = super::stretch::Rng(seed | 1);
    let mut phase: Vec<f64> = (0..max_h).map(|_| rng.next_f32() as f64 * std::f64::consts::TAU).collect();
    let mut fft = Fft::new(n);
    let mut spec = vec![C32::new(0.0, 0.0); n / 2 + 1];
    let mut noise_t = vec![0.0f32; n];
    let mut noise = vec![0.0f32; n];
    for i in 0..nf {
        let off = i * hop;
        let mag: Vec<f64> = sp[i].iter().map(|v| v.max(0.0).sqrt() * 0.145).collect();
        let mut frame = vec![0.0f64; n];
        if f0[i] > 0.0 {
            let nh = ((fs as f64 / (2.0 * f0[i])) as usize).min(max_h);
            for k in 1..=nh {
                let fk = k as f64 * f0[i];
                let b = fk * n as f64 / fs as f64;
                let lo = b.floor() as usize;
                if lo + 1 >= bins {
                    break;
                }
                let fr = b - lo as f64;
                let a = (1.0 - fr) * ap[i][lo] + fr * ap[i][lo + 1];
                let amp = ((1.0 - fr) * mag[lo] + fr * mag[lo + 1]) * (1.0 - a * a).max(0.0).sqrt();
                let ph = phase[k - 1];
                let dw = std::f64::consts::TAU * fk / fs as f64;
                add_cosine(&mut frame, amp, ph, dw);
                phase[k - 1] = (ph + dw * hop as f64) % std::f64::consts::TAU;
            }
        }
        // noise: white noise's spectrum given the target magnitude, random phase kept
        for v in noise_t.iter_mut() {
            let u1 = (rng.next_f32() as f64).max(1e-9);
            let u2 = rng.next_f32() as f64;
            *v = ((-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()) as f32;
        }
        fft.forward(&noise_t, &mut spec);
        for (k, c) in spec.iter_mut().enumerate() {
            let target = if f0[i] > 0.0 { mag[k] * ap[i][k] } else { mag[k] };
            let m = c.norm().max(1e-16);
            *c = *c / m * (target * n as f64 / 2.0) as f32;
        }
        fft.inverse(&mut spec, &mut noise);
        for t in 0..n {
            out[off + t] += (frame[t] + noise[t] as f64) * win[t];
            wsum[off + t] += win[t];
        }
    }
    let wmax = wsum.iter().cloned().fold(0.0, f64::max);
    for (o, w) in out.iter_mut().zip(&wsum) {
        *o = if *w >= 0.1 * wmax { *o / w } else { 0.0 };
    }
    out.resize(len, 0.0);
    let mean_sum = sp.iter().map(|r| r.iter().sum::<f64>()).sum::<f64>() / nf as f64;
    let target = 0.034 * mean_sum.max(1e-10).sqrt();
    let actual = (out.iter().map(|v| v * v).sum::<f64>() / out.len().max(1) as f64).sqrt();
    if actual > 1e-10 {
        out.iter_mut().for_each(|v| *v *= target / actual);
    }
    out
}

// ------------------------------------------------------------------ engines

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// Every voiced frame flattened to the target.
    Hard,
    /// Soft retune: amount, retune speed, vibrato kept.
    Soft,
    /// Soft retune with low formants following the pitch change (beta).
    VocalTract,
    /// Vocal tract analysis with harmonic + noise synthesis.
    Hnm,
}

impl Engine {
    pub const ALL: [Engine; 4] = [Engine::Hard, Engine::Soft, Engine::VocalTract, Engine::Hnm];
    pub fn label(self) -> &'static str {
        match self {
            Engine::Hard => "Vocoder: hard",
            Engine::Soft => "Vocoder: soft",
            Engine::VocalTract => "Vocoder: vocal tract",
            Engine::Hnm => "Vocoder: harmonic + noise",
        }
    }
    pub fn default_voicing(self) -> Voicing {
        if self == Engine::Hard { Voicing::Force } else { Voicing::Strict }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub engine: Engine,
    /// None = the engine's default.
    pub voicing: Option<Voicing>,
    /// Formant shift in cents (hard and soft).
    pub formant_cents: f64,
    /// Vocal tract warp strength (0..1).
    pub beta: f64,
    pub amount: f64,
    pub retune_ms: f64,
    pub vibrato: f64,
    pub breath: f64,
    pub hf_bias: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { engine: Engine::Hard, voicing: None, formant_cents: 0.0, beta: 0.1, amount: 1.0, retune_ms: 40.0, vibrato: 1.0, breath: 1.0, hf_bias: 0.0 }
    }
}

/// Output of a tuning engine: the audio and the pitch it was synthesised at (Hz per 5 ms frame,
/// 0 = unvoiced), or None when it passed the audio through.
pub struct Tuned {
    pub audio: Vec<f32>,
    pub f0: Option<(Vec<f64>, Vec<f64>)>,
}

/// Retunes mono audio to `target_hz`.
pub fn tune(x: &[f32], fs: u32, target_hz: f64, s: &Settings) -> Tuned {
    let pass = || Tuned { audio: x.to_vec(), f0: None };
    if (x.len() as f64) < 0.1 * fs as f64 || fs < MIN_RATE || target_hz <= 0.0 {
        return pass();
    }
    let xd: Vec<f64> = x.iter().map(|v| *v as f64).collect();
    let (f0, times) = pitch(&xd, fs, 50.0, 500.0);
    let voicing = s.voicing.unwrap_or(s.engine.default_voicing());
    let mask = synth_mask(&f0, voicing);
    let analysis_f0 = if s.engine == Engine::Hard && voicing == Voicing::Strict { f0.clone() } else { fill_unvoiced(&f0, target_hz) };
    let (mut sp, mut ap, fft) = envelopes(&xd, fs, &analysis_f0, &times);
    let new_f0: Vec<f64> = match s.engine {
        Engine::Hard => mask.iter().map(|m| if *m { target_hz } else { 0.0 }).collect(),
        _ => {
            if !f0.iter().any(|f| *f > 0.0) {
                return pass();
            }
            let x2: Vec<f64> = analysis_f0.iter().map(|f| f.max(1e-6).log2()).collect();
            let hop_s = if times.len() > 1 { times[1] - times[0] } else { FRAME_MS / 1000.0 };
            let amount = s.amount.clamp(0.0, 1.0);
            let vib = s.vibrato.clamp(0.0, 1.0);
            let y = retune_log2(&x2, target_hz.log2(), amount, vib, hop_s, s.retune_ms);
            y.iter().zip(&mask).map(|(v, m)| if *m { 2f64.powf(*v) } else { 0.0 }).collect()
        }
    };
    match s.engine {
        Engine::Hard | Engine::Soft => {
            if s.formant_cents.round() != 0.0 {
                let r = 2f64.powf(s.formant_cents.round() / 1200.0);
                for row in sp.iter_mut() {
                    *row = shift_envelope(row, r);
                }
            }
        }
        Engine::VocalTract | Engine::Hnm => {
            let beta = if s.engine == Engine::Hnm { 0.2 } else { s.beta.clamp(0.0, 1.0) };
            if beta > 1e-9 {
                for i in 0..sp.len() {
                    if f0[i] > 0.0 && new_f0[i] > 0.0 {
                        let r = new_f0[i] / f0[i];
                        if (r - 1.0).abs() < 0.01 {
                            continue;
                        }
                        let floor = sp[i].iter().cloned().filter(|v| *v > 0.0).fold(f64::INFINITY, f64::min);
                        let floor = if floor.is_finite() { floor } else { 1e-10 };
                        sp[i] = warp_envelope(&sp[i], r, fs, beta, 3000.0).into_iter().map(|v| v.max(floor)).collect();
                    }
                }
            }
        }
    }
    shape_aperiodicity(&mut ap, fs, s.breath, s.hf_bias);
    let mut y = if s.engine == Engine::Hnm {
        let h = hnm_synthesize(&new_f0, &sp, &ap, fs, x.len(), 0x5EED);
        match_rms(&xd, &h, 128, 64, 4.0, 2.0)
    } else {
        synthesize(&new_f0, &mut sp, &mut ap, fft, fs, x.len())
    };
    if s.engine != Engine::Hard {
        y = repair_artifacts(&y, fs, &new_f0);
    }
    Tuned { audio: y.into_iter().map(|v| v as f32).collect(), f0: Some((new_f0, times)) }
}

/// Breathiness on its own: WORLD resynthesis at the sound's own pitch with the aperiodicity
/// reshaped (`amount` 0..5, 1 = unchanged).
pub fn breathe(x: &[f32], fs: u32, amount: f64, hf_bias: f64) -> Vec<f32> {
    if (x.len() as f64) < 0.1 * fs as f64 || fs < MIN_RATE || (amount - 1.0).abs() < 1e-9 {
        return x.to_vec();
    }
    let xd: Vec<f64> = x.iter().map(|v| *v as f64).collect();
    let mut a = analyze(&xd, fs);
    shape_aperiodicity(&mut a.ap, fs, amount, hf_bias);
    synthesize(&a.f0, &mut a.sp, &mut a.ap, a.fft, fs, x.len()).into_iter().map(|v| v as f32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::pitch_detect::{detect_hz, DetectSettings, Summary};

    /// A buzzy 200 Hz tone with a slow 3 % vibrato, like a held vowel.
    fn voice(sr: u32, secs: f32) -> Vec<f32> {
        let mut ph = 0.0f32;
        (0..(secs * sr as f32) as usize)
            .map(|i| {
                let t = i as f32 / sr as f32;
                let f = 200.0 * (1.0 + 0.03 * (2.0 * std::f32::consts::PI * 5.0 * t).sin());
                ph += 2.0 * std::f32::consts::PI * f / sr as f32;
                (1..8).map(|h| (ph * h as f32).sin() / h as f32).sum::<f32>() * 0.25
            })
            .collect()
    }

    fn hz(x: &[f32], sr: u32) -> f32 {
        detect_hz(x, sr, &DetectSettings::default(), Summary::Median).unwrap()
    }

    /// Low rates and a single frame used to reach past WORLD's buffers.
    #[test]
    fn low_rates_and_one_frame_are_safe() {
        for sr in [2000, 4000, 7999] {
            let x = voice(sr, 0.5);
            assert_eq!(tune(&x, sr, 220.0, &Settings::default()).audio, x);
            assert_eq!(breathe(&x, sr, 3.0, 0.0), x);
        }
        for sr in [8000, 11025, 16000] {
            let x: Vec<f64> = voice(sr, 0.5).iter().map(|v| *v as f64).collect();
            let (a, b) = (analyze(&x, sr), analyze(&x, sr));
            assert!(a.f0.iter().chain(a.ap.iter().flatten()).all(|v| v.is_finite()));
            assert_eq!((&a.f0, &a.ap), (&b.f0, &b.ap), "{sr}");
            let y = synthesize_at(&[200.0], &[20], &a.sp, &a.ap, a.fft, sr, 30);
            assert!(y.len() == 30 && y.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn analysis_finds_the_pitch() {
        let sr = 44100;
        let x: Vec<f64> = voice(sr, 0.6).iter().map(|v| *v as f64).collect();
        let a = analyze(&x, sr);
        let voiced: Vec<f64> = a.f0.iter().cloned().filter(|f| *f > 0.0).collect();
        assert!(voiced.len() > a.f0.len() / 2);
        let mean = voiced.iter().sum::<f64>() / voiced.len() as f64;
        assert!((mean - 200.0).abs() < 8.0, "{mean}");
        assert_eq!(a.sp.len(), a.f0.len());
    }

    #[test]
    fn every_engine_lands_on_the_target() {
        let sr = 44100;
        let x = voice(sr, 0.8);
        for engine in Engine::ALL {
            let s = Settings { engine, retune_ms: 0.0, vibrato: 0.0, ..Default::default() };
            let out = tune(&x, sr, 261.63, &s);
            assert_eq!(out.audio.len(), x.len());
            let bad = out.audio.iter().filter(|v| !v.is_finite()).count();
            assert!(bad == 0, "{engine:?}: {bad} non-finite");
            let got = hz(&out.audio[4410..out.audio.len() - 4410], sr);
            let cents = 1200.0 * (got / 261.63).log2();
            assert!(cents.abs() < 30.0, "{engine:?}: {got} Hz");
            assert!(out.f0.is_some());
        }
    }

    #[test]
    fn breath_shaping_limits() {
        let mut ap = vec![vec![0.25; 5]];
        shape_aperiodicity(&mut ap, 44100, 1.0, 0.0);
        assert_eq!(ap[0][0], 0.25);
        shape_aperiodicity(&mut ap, 44100, 0.0, 0.0);
        assert!(ap[0].iter().all(|v| *v == 0.0));
        let mut ap = vec![vec![0.25; 5]];
        shape_aperiodicity(&mut ap, 44100, 3.0, 0.0);
        assert!(ap[0][0] > 0.6);
        // full HF bias leaves the lows alone
        let mut ap = vec![vec![0.25; 1025]];
        shape_aperiodicity(&mut ap, 44100, 3.0, 1.0);
        assert_eq!(ap[0][10], 0.25);
        assert!(ap[0][1000] > 0.6);
    }

    #[test]
    fn breathe_adds_noise_and_keeps_length() {
        let sr = 44100;
        let x = voice(sr, 0.5);
        let y = breathe(&x, sr, 4.0, 0.0);
        assert_eq!(y.len(), x.len());
        let flat = |v: &[f32]| {
            let s = stft(v, 2048, 2048);
            let k = (300.0 * 2048.0 / sr as f32) as usize; // between harmonics 1 and 2
            s[2..s.len() - 1].iter().map(|f| f[k].norm()).sum::<f32>()
        };
        assert!(flat(&y) > flat(&x) * 2.0, "{} {}", flat(&y), flat(&x));
        assert_eq!(breathe(&x, sr, 1.0, 0.0), x);
    }

    #[test]
    fn retune_glides_and_keeps_vibrato() {
        let x: Vec<f64> = (0..400).map(|i| 8.0 + 0.05 * (i as f64 * 0.3).sin()).collect();
        let y = retune_log2(&x, 9.0, 1.0, 0.0, 0.005, 0.0);
        assert!(y[200..].iter().all(|v| (v - 9.0).abs() < 1e-6));
        let y = retune_log2(&x, 9.0, 1.0, 1.0, 0.005, 0.0);
        assert!(y[100..300].iter().any(|v| (v - 9.0).abs() > 0.02));
        let y = retune_log2(&x, 9.0, 0.0, 1.0, 0.005, 0.0);
        assert!(y.iter().zip(&x).all(|(a, b)| (a - b).abs() < 1e-9));
    }
}
