//! Loudness after EBU R128 / ITU-R BS.1770: K-weighting, momentary (400 ms) and short-term
//! (3 s) loudness, gated integrated loudness, loudness range (LRA) and true peak (4×
//! oversampled). Used by the Loudness meter device and by loudness-normalised renders.
//!
//! Gating keeps histograms of the block loudness (0.05 LU bins), so a meter can run for
//! hours with fixed memory and nothing is allocated after `new`.

const LU_MIN: f64 = -70.0;
const LU_MAX: f64 = 10.0;
const BIN: f64 = 0.05;
const BINS: usize = ((LU_MAX - LU_MIN) / BIN) as usize;
/// Short-term window: 30 blocks of 100 ms.
const SUBS: usize = 30;
const TP_TAPS: usize = 12;
const TP_PHASES: usize = 4;

/// The value below anything measurable (silence).
pub const SILENT: f32 = -200.0;

#[derive(Clone, Copy, Default)]
struct Bq {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Bq {
    #[inline]
    fn next(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two K-weighting stages (high shelf, then the RLB high-pass) for rate `sr`.
fn k_filters(sr: f64) -> [Bq; 2] {
    use std::f64::consts::PI;
    let (f0, g, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
    let k = (PI * f0 / sr).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Bq { b: [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0], a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0], z: [0.0; 2] };
    let (f0, q) = (38.13547087602444, 0.5003270373238773);
    let k = (PI * f0 / sr).tan();
    let a0 = 1.0 + k / q + k * k;
    let hp = Bq { b: [1.0, -2.0, 1.0], a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0], z: [0.0; 2] };
    [shelf, hp]
}

/// The energy of a stereo sound as the ear weighs it, sample by sample.
#[derive(Clone, Copy, Default)]
pub struct Weigh([[Bq; 2]; 2]);

impl Weigh {
    pub fn new(sr: f32) -> Self {
        Self([k_filters(sr as f64); 2])
    }
    #[inline]
    pub fn next(&mut self, x: [f32; 2]) -> f32 {
        let mut e = 0.0;
        for (f, x) in self.0.iter_mut().zip(x) {
            let v = f[0].next(x as f64);
            let v = f[1].next(v);
            e += v * v;
        }
        e as f32
    }
    /// A mean of these energies as LUFS.
    pub fn lufs(mean: f32) -> f32 {
        -0.691 + 10.0 * mean.max(1e-20).log10()
    }
}

fn lufs(ms: f64) -> f64 {
    if ms <= 0.0 { f64::NEG_INFINITY } else { -0.691 + 10.0 * ms.log10() }
}

fn energy(l: f64) -> f64 {
    10f64.powf((l + 0.691) / 10.0)
}

fn bin_of(l: f64) -> Option<usize> {
    (l >= LU_MIN && l.is_finite()).then(|| (((l - LU_MIN) / BIN) as usize).min(BINS - 1))
}

fn bin_lufs(i: usize) -> f64 {
    LU_MIN + (i as f64 + 0.5) * BIN
}

pub struct R128 {
    sr: f64,
    k: [[Bq; 2]; 2],
    /// Samples per 100 ms block, the block's running sum and count.
    sub_len: usize,
    acc: f64,
    n: usize,
    /// Mean squares (channels summed) of the last 30 blocks.
    ring: [f64; SUBS],
    pos: usize,
    filled: usize,
    momentary: f64,
    short: f64,
    hist_m: Vec<u32>,
    hist_s: Vec<u32>,
    /// True peak: the last input samples per channel and the polyphase interpolator.
    tp_hist: [[f32; TP_TAPS]; 2],
    /// By tap, then by place between two samples.
    tp_coef: [[f32; TP_PHASES]; TP_TAPS],
    tp: f32,
    blocks: u64,
}

impl R128 {
    pub fn new(sr: f32) -> Self {
        let sr = sr.max(8000.0) as f64;
        // windowed-sinc interpolator: phase p gives the point p/4 of a sample after the newest
        let mut tp_coef = [[0f32; TP_PHASES]; TP_TAPS];
        for (j, row) in tp_coef.iter_mut().enumerate() {
            for (p, c) in row.iter_mut().enumerate() {
                // distance (in input samples) from the interpolated point to tap j
                let t = j as f64 - (TP_TAPS / 2) as f64 + 1.0 - p as f64 / TP_PHASES as f64;
                let sinc = if t.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t) };
                let w = 0.5 + 0.5 * (std::f64::consts::PI * t / (TP_TAPS as f64 / 2.0 + 0.5)).cos();
                *c = (sinc * w) as f32;
            }
        }
        Self {
            sr,
            k: [k_filters(sr), k_filters(sr)],
            sub_len: (sr / 10.0).round() as usize,
            acc: 0.0,
            n: 0,
            ring: [0.0; SUBS],
            pos: 0,
            filled: 0,
            momentary: f64::NEG_INFINITY,
            short: f64::NEG_INFINITY,
            hist_m: vec![0; BINS],
            hist_s: vec![0; BINS],
            tp_hist: [[0.0; TP_TAPS]; 2],
            tp_coef,
            tp: 0.0,
            blocks: 0,
        }
    }

    pub fn reset(&mut self) {
        self.k = [k_filters(self.sr), k_filters(self.sr)];
        self.acc = 0.0;
        self.n = 0;
        self.ring = [0.0; SUBS];
        self.pos = 0;
        self.filled = 0;
        self.momentary = f64::NEG_INFINITY;
        self.short = f64::NEG_INFINITY;
        self.hist_m.fill(0);
        self.hist_s.fill(0);
        self.tp_hist = [[0.0; TP_TAPS]; 2];
        self.tp = 0.0;
        self.blocks = 0;
    }

    /// 100 ms blocks measured so far (changes when the momentary value does).
    pub fn blocks(&self) -> u64 {
        self.blocks
    }

    /// Feed a stereo block (pass the same slice twice for mono).
    pub fn process(&mut self, l: &[f32], r: &[f32]) {
        for i in 0..l.len().min(r.len()) {
            let mut e = 0.0;
            for (c, x) in [l[i], r[i]].into_iter().enumerate() {
                let s = self.k[c][0].next(x as f64);
                let y = self.k[c][1].next(s);
                e += y * y;
                self.true_peak(c, x);
            }
            self.acc += e;
            self.n += 1;
            if self.n >= self.sub_len {
                self.block();
            }
        }
    }

    fn true_peak(&mut self, c: usize, x: f32) {
        let h = &mut self.tp_hist[c];
        h.copy_within(1.., 0);
        h[TP_TAPS - 1] = x;
        let mut m = x.abs();
        if self.sr < 96000.0 {
            // (all places between two samples at once)
            let mut y = [0.0f32; TP_PHASES];
            for (c, x) in self.tp_coef.iter().zip(h.iter()) {
                for (y, c) in y.iter_mut().zip(c) {
                    *y += c * x;
                }
            }
            for y in &y[1..] {
                m = m.max(y.abs());
            }
        }
        self.tp = self.tp.max(m);
    }

    /// A 100 ms block ended: update momentary / short-term and the gating histograms.
    fn block(&mut self) {
        self.ring[self.pos] = self.acc / self.n as f64;
        self.pos = (self.pos + 1) % SUBS;
        self.filled = (self.filled + 1).min(SUBS);
        self.acc = 0.0;
        self.n = 0;
        self.blocks += 1;
        let last = |k: usize| (1..=k).map(|j| self.ring[(self.pos + SUBS - j) % SUBS]).sum::<f64>() / k as f64;
        if self.filled >= 4 {
            self.momentary = lufs(last(4));
            if let Some(b) = bin_of(self.momentary) {
                self.hist_m[b] += 1;
            }
        }
        if self.filled >= SUBS {
            self.short = lufs(last(SUBS));
            if let Some(b) = bin_of(self.short) {
                self.hist_s[b] += 1;
            }
        } else if self.filled >= 4 {
            // until 3 s have passed, the short-term reads what there is
            self.short = lufs(last(self.filled));
        }
    }

    pub fn momentary(&self) -> f32 {
        out(self.momentary)
    }
    pub fn short_term(&self) -> f32 {
        out(self.short)
    }

    /// Gated integrated loudness (absolute gate -70 LUFS, relative -10 LU).
    pub fn integrated(&self) -> f32 {
        let gate = |from: usize| {
            let (mut e, mut n) = (0.0, 0u64);
            for (i, &c) in self.hist_m.iter().enumerate().skip(from) {
                e += energy(bin_lufs(i)) * c as f64;
                n += c as u64;
            }
            (n > 0).then(|| lufs(e / n as f64))
        };
        let Some(abs) = gate(0) else { return SILENT };
        let rel = bin_of(abs - 10.0).unwrap_or(0);
        out(gate(rel).unwrap_or(f64::NEG_INFINITY))
    }

    /// Loudness range: the 10th to 95th percentile of the short-term loudness, relative gate
    /// -20 LU.
    pub fn lra(&self) -> f32 {
        let (mut e, mut n) = (0.0, 0u64);
        for (i, &c) in self.hist_s.iter().enumerate() {
            e += energy(bin_lufs(i)) * c as f64;
            n += c as u64;
        }
        if n == 0 {
            return 0.0;
        }
        let rel = bin_of(lufs(e / n as f64) - 20.0).unwrap_or(0);
        let total: u64 = self.hist_s[rel..].iter().map(|c| *c as u64).sum();
        if total == 0 {
            return 0.0;
        }
        let pct = |p: f64| {
            let want = (p * total as f64).ceil().max(1.0) as u64;
            let mut acc = 0;
            for (i, &c) in self.hist_s.iter().enumerate().skip(rel) {
                acc += c as u64;
                if acc >= want {
                    return bin_lufs(i);
                }
            }
            bin_lufs(BINS - 1)
        };
        (pct(0.95) - pct(0.10)).max(0.0) as f32
    }

    /// Highest true peak so far, dBTP.
    pub fn true_peak_db(&self) -> f32 {
        if self.tp <= 0.0 { SILENT } else { 20.0 * self.tp.log10() }
    }
}

fn out(l: f64) -> f32 {
    if l.is_finite() { l as f32 } else { SILENT }
}

/// Loudness of a whole buffer: (integrated LUFS, true peak dBTP, LRA).
pub fn measure(channels: &[Vec<f32>], sr: u32) -> (f32, f32, f32) {
    let mut m = R128::new(sr as f32);
    let l = &channels[0];
    let r = channels.get(1).unwrap_or(l);
    for (a, b) in l.chunks(4096).zip(r.chunks(4096)) {
        m.process(a, b);
    }
    (m.integrated(), m.true_peak_db(), m.lra())
}

/// The gain (dB) that brings a buffer of `integrated` LUFS and `peak` dBTP to `target` LUFS
/// without its true peak going over `ceiling` dBTP.
pub fn normalize_gain(integrated: f32, peak: f32, target: f32, ceiling: f32) -> f32 {
    if integrated <= SILENT + 1.0 {
        return 0.0;
    }
    (target - integrated).min(ceiling - peak)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, amp: f32, secs: f32, sr: u32) -> Vec<f32> {
        (0..(secs * sr as f32) as usize).map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / sr as f32).sin()).collect()
    }

    /// EBU Tech 3341 case 1: a stereo 1 kHz sine at -23 dBFS reads -23 LUFS (M, S, I), for
    /// 44.1 and 48 kHz.
    #[test]
    fn sine_reads_its_level() {
        for sr in [44100, 48000] {
            let x = sine(1000.0, 10f32.powf(-23.0 / 20.0), 20.0, sr);
            let mut m = R128::new(sr as f32);
            m.process(&x, &x);
            for (what, v) in [("M", m.momentary()), ("S", m.short_term()), ("I", m.integrated())] {
                assert!((v + 23.0).abs() < 0.1, "{sr}: {what} {v}");
            }
            assert!(m.lra() < 0.2, "steady tone LRA {}", m.lra());
        }
    }

    /// Gating: silence doesn't pull the integrated loudness down; a quieter part (more than
    /// 10 LU below) is left out, a nearer one counts.
    #[test]
    fn gates() {
        let sr = 48000;
        let loud = sine(1000.0, 10f32.powf(-20.0 / 20.0), 10.0, sr);
        let mut x = loud.clone();
        x.extend(vec![0.0; 48000 * 10]);
        let (i, _, _) = measure(&[x.clone(), x], sr);
        assert!((i + 20.0).abs() < 0.1, "silence gated out: {i}");
        let mut y = loud.clone();
        y.extend(sine(1000.0, 10f32.powf(-26.0 / 20.0), 10.0, sr));
        let (i, _, lra) = measure(&[y.clone(), y], sr);
        assert!(i < -21.5 && i > -24.0, "both parts count: {i}");
        assert!((lra - 6.0).abs() < 1.0, "LRA {lra}");
    }

    /// True peak sees an inter-sample peak a sample peak misses: a sine at fs/4 sampled at
    /// ±45° shows 0.707 per sample but peaks at 1.
    #[test]
    fn true_peak_between_samples() {
        let sr = 48000;
        let x: Vec<f32> = (0..48000).map(|i| (std::f32::consts::FRAC_PI_2 * i as f32 + std::f32::consts::FRAC_PI_4).sin()).collect();
        let sample_peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
        let (_, tp, _) = measure(&[x.clone(), x], sr);
        assert!(20.0 * sample_peak.log10() < -2.9);
        assert!(tp > -0.6, "true peak {tp}");
        assert!((normalize_gain(-20.0, -6.0, -14.0, -1.0) - 5.0).abs() < 1e-6, "limited by the ceiling");
        assert!((normalize_gain(-20.0, -12.0, -14.0, -1.0) - 6.0).abs() < 1e-6);
    }
}
