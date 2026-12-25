//! Fundamental frequency detection: several algorithms, frame-wise contour + summary stats.

use super::fft::{hann, Fft, C32};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DetectAlgo {
    Yin,
    Mpm,
    Autocorrelation,
    Hps,
    Cepstrum,
    ZeroCrossing,
}

impl DetectAlgo {
    pub const ALL: [DetectAlgo; 6] = [
        DetectAlgo::Yin, DetectAlgo::Mpm, DetectAlgo::Autocorrelation, DetectAlgo::Hps,
        DetectAlgo::Cepstrum, DetectAlgo::ZeroCrossing,
    ];
    pub fn label(self) -> &'static str {
        match self {
            DetectAlgo::Yin => "YIN (robust, voices/instruments)",
            DetectAlgo::Mpm => "McLeod / MPM (fast, tonal)",
            DetectAlgo::Autocorrelation => "Autocorrelation",
            DetectAlgo::Hps => "Harmonic Product Spectrum",
            DetectAlgo::Cepstrum => "Cepstrum",
            DetectAlgo::ZeroCrossing => "Zero crossing (pure tones)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Summary {
    /// Median of voiced frames weighted by loudness: robust default.
    Median,
    Mean,
    /// Most common note (histogram on semitone bins), then median within it.
    MostCommonNote,
    /// Loudest voiced frame.
    Loudest,
    /// First stable voiced region (good for samples that slide afterwards).
    Attack,
}

impl Summary {
    pub const ALL: [Summary; 5] =
        [Summary::Median, Summary::Mean, Summary::MostCommonNote, Summary::Loudest, Summary::Attack];
    pub fn label(self) -> &'static str {
        match self {
            Summary::Median => "Median (robust)",
            Summary::Mean => "Mean",
            Summary::MostCommonNote => "Most common note",
            Summary::Loudest => "Loudest frame",
            Summary::Attack => "Start of sample",
        }
    }
}

#[derive(PartialEq, Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DetectSettings {
    pub algo: DetectAlgo,
    pub min_hz: f32,
    pub max_hz: f32,
    /// YIN threshold / MPM k / general voicing strictness (0..1).
    pub threshold: f32,
    /// Frames quieter than this (dBFS) count as unvoiced.
    pub gate_db: f32,
    pub frame_size: usize,
    pub hop: usize,
}

impl Default for DetectSettings {
    fn default() -> Self {
        Self {
            algo: DetectAlgo::Yin,
            min_hz: 50.0,
            max_hz: 2000.0,
            threshold: 0.15,
            gate_db: -45.0,
            frame_size: 2048,
            hop: 256,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PitchFrame {
    /// Center of the frame in samples.
    pub pos: usize,
    pub hz: Option<f32>,
    pub confidence: f32,
    pub rms: f32,
}

#[derive(Clone, Debug, Default)]
pub struct PitchTrack {
    pub frames: Vec<PitchFrame>,
    pub hop: usize,
}

impl PitchTrack {
    fn voiced(&self) -> Vec<&PitchFrame> {
        self.frames.iter().filter(|f| f.hz.is_some()).collect()
    }

    pub fn voiced_ratio(&self) -> f32 {
        if self.frames.is_empty() {
            0.0
        } else {
            self.voiced().len() as f32 / self.frames.len() as f32
        }
    }

    pub fn summary(&self, s: Summary) -> Option<f32> {
        let v = self.voiced();
        if v.is_empty() {
            return None;
        }
        // Work in log-frequency so octave-ish errors don't bias as much.
        let logs: Vec<(f32, f32)> = v.iter().map(|f| (f.hz.unwrap().log2(), f.rms.max(1e-6))).collect();
        let r = match s {
            Summary::Median => weighted_median(&logs),
            Summary::Mean => {
                let (sum, w) = logs.iter().fold((0.0, 0.0), |(a, b), (l, w)| (a + l * w, b + w));
                sum / w
            }
            Summary::MostCommonNote => {
                let mut hist = std::collections::HashMap::<i32, f32>::new();
                for (l, w) in &logs {
                    let midi = (12.0 * l).round() as i32;
                    *hist.entry(midi).or_default() += w;
                }
                let best = hist.iter().max_by(|a, b| a.1.total_cmp(b.1)).map(|(k, _)| *k).unwrap();
                let sel: Vec<(f32, f32)> =
                    logs.iter().copied().filter(|(l, _)| (12.0 * l).round() as i32 == best).collect();
                weighted_median(&sel)
            }
            Summary::Loudest => logs.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap().0,
            Summary::Attack => {
                // first run of >=3 consecutive voiced frames
                let mut run: Vec<(f32, f32)> = Vec::new();
                for f in &self.frames {
                    match f.hz {
                        Some(h) => {
                            run.push((h.log2(), f.rms));
                            if run.len() >= 6 {
                                break;
                            }
                        }
                        None => {
                            if run.len() >= 3 {
                                break;
                            }
                            run.clear();
                        }
                    }
                }
                if run.is_empty() {
                    logs[0].0
                } else {
                    weighted_median(&run)
                }
            }
        };
        Some(2f32.powf(r))
    }

    /// Pitch (Hz) at a sample position, by nearest voiced frame (None if unvoiced there).
    pub fn hz_at(&self, pos: usize) -> Option<f32> {
        if self.frames.is_empty() || self.hop == 0 {
            return None;
        }
        let first = self.frames[0].pos;
        let idx = ((pos.saturating_sub(first)) as f32 / self.hop as f32).round() as usize;
        self.frames.get(idx.min(self.frames.len() - 1)).and_then(|f| f.hz)
    }
}

fn weighted_median(v: &[(f32, f32)]) -> f32 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: f32 = s.iter().map(|x| x.1).sum();
    let mut acc = 0.0;
    for (l, w) in &s {
        acc += w;
        if acc >= total * 0.5 {
            return *l;
        }
    }
    s.last().map(|x| x.0).unwrap_or(0.0)
}

/// Samples in a frame: at least ~2.5 periods of `min_hz`.
pub fn frame_len(sr: u32, st: &DetectSettings) -> usize {
    let need = (2.5 * sr as f32 / st.min_hz.max(10.0)) as usize;
    st.frame_size.max(need.next_power_of_two()).max(256)
}

pub fn analyze(x: &[f32], sr: u32, st: &DetectSettings) -> PitchTrack {
    let n = frame_len(sr, st);
    let hop = st.hop.max(16);
    let gate = 10f32.powf(st.gate_db / 20.0);
    let mut det = Detector::new(n, sr, st.clone());
    let mut frames = Vec::new();
    let mut buf = vec![0.0f32; n];
    let mut start: isize = -(n as isize / 2);
    while (start + n as isize / 2) < x.len() as isize {
        for (i, b) in buf.iter_mut().enumerate() {
            let j = start + i as isize;
            *b = if j >= 0 && (j as usize) < x.len() { x[j as usize] } else { 0.0 };
        }
        let rms = (buf.iter().map(|s| s * s).sum::<f32>() / n as f32).sqrt();
        let (hz, conf) = if rms < gate { (None, 0.0) } else { det.detect(&buf) };
        frames.push(PitchFrame { pos: (start + n as isize / 2) as usize, hz, confidence: conf, rms });
        start += hop as isize;
    }
    // Median-of-3 smoothing to kill isolated octave jumps.
    let raw = frames.clone();
    for i in 1..frames.len().saturating_sub(1) {
        if let (Some(a), Some(b), Some(c)) = (raw[i - 1].hz, raw[i].hz, raw[i + 1].hz) {
            let mut v = [a, b, c];
            v.sort_by(|p, q| p.total_cmp(q));
            frames[i].hz = Some(v[1]);
        }
    }
    PitchTrack { frames, hop }
}

/// `analyze`, kept for the next time the same sound is asked about (a sampler's other keys).
pub fn analyze_kept(x: &[f32], sr: u32, st: &DetectSettings) -> std::sync::Arc<PitchTrack> {
    use super::memo::{Key, Memo};
    static KEPT: Memo<PitchTrack> = Memo::new(16 << 20);
    KEPT.get(Key::new("track").text(&format!("{st:?}")).num(sr as u64).sound(x), |t| t.frames.len() * size_of::<PitchFrame>() + 64, || analyze(x, sr, st))
}

/// Convenience: one-shot detection on a whole buffer.
pub fn detect_hz(x: &[f32], sr: u32, st: &DetectSettings, summary: Summary) -> Option<f32> {
    analyze(x, sr, st).summary(summary)
}

struct Detector {
    n: usize,
    sr: f32,
    st: DetectSettings,
    fft: Fft,
    fft2: Fft,
    win: Vec<f32>,
    spec: Vec<C32>,
    tmp: Vec<f32>,
}

impl Detector {
    fn new(n: usize, sr: u32, st: DetectSettings) -> Self {
        Self {
            n,
            sr: sr as f32,
            st,
            fft: Fft::new(n),
            fft2: Fft::new(n * 2),
            win: hann(n),
            spec: vec![C32::new(0.0, 0.0); n + 1],
            tmp: vec![0.0; n * 2],
        }
    }

    fn lag_range(&self) -> (usize, usize) {
        let min_lag = (self.sr / self.st.max_hz).floor().max(2.0) as usize;
        let max_lag = ((self.sr / self.st.min_hz).ceil() as usize).min(self.n / 2 - 1);
        (min_lag, max_lag.max(min_lag + 2))
    }

    /// Autocorrelation r[tau] for tau in 0..n via FFT (zero-padded to 2n).
    fn acf(&mut self, x: &[f32]) -> Vec<f32> {
        self.tmp.iter_mut().for_each(|t| *t = 0.0);
        self.tmp[..self.n].copy_from_slice(x);
        let tmp = self.tmp.clone();
        let mut spec = vec![C32::new(0.0, 0.0); self.fft2.bins()];
        self.fft2.forward(&tmp, &mut spec);
        for c in spec.iter_mut() {
            *c = C32::new(c.norm_sqr(), 0.0);
        }
        let mut out = vec![0.0; self.n * 2];
        self.fft2.inverse(&mut spec, &mut out);
        out.truncate(self.n);
        out
    }

    /// r[tau] = sum_j a[j] * b[j + tau], tau in 0..n.
    fn xcorr(&mut self, a: &[f32], b: &[f32]) -> Vec<f32> {
        let bins = self.fft2.bins();
        let mut pa = vec![0.0f32; self.n * 2];
        pa[..self.n].copy_from_slice(&a[..self.n]);
        let mut sa = vec![C32::new(0.0, 0.0); bins];
        self.fft2.forward(&pa, &mut sa);
        pa.iter_mut().for_each(|v| *v = 0.0);
        pa[..self.n].copy_from_slice(&b[..self.n]);
        let mut sb = vec![C32::new(0.0, 0.0); bins];
        self.fft2.forward(&pa, &mut sb);
        for (x, y) in sa.iter_mut().zip(&sb) {
            *x = x.conj() * y;
        }
        let mut out = vec![0.0; self.n * 2];
        self.fft2.inverse(&mut sa, &mut out);
        out.truncate(self.n);
        out
    }

    fn detect(&mut self, x: &[f32]) -> (Option<f32>, f32) {
        let r = match self.st.algo {
            DetectAlgo::Yin => self.yin(x),
            DetectAlgo::Mpm => self.mpm(x),
            DetectAlgo::Autocorrelation => self.autocorr(x),
            DetectAlgo::Hps => self.hps(x),
            DetectAlgo::Cepstrum => self.cepstrum(x),
            DetectAlgo::ZeroCrossing => self.zero_cross(x),
        };
        match r {
            Some((hz, c)) if hz >= self.st.min_hz * 0.95 && hz <= self.st.max_hz * 1.05 && hz.is_finite() => {
                (Some(hz), c)
            }
            _ => (None, 0.0),
        }
    }

    fn yin(&mut self, x: &[f32]) -> Option<(f32, f32)> {
        let w = self.n / 2;
        let (min_lag, max_lag) = self.lag_range();
        let max_lag = max_lag.min(w - 1);
        // difference function: d(t) = e(0..w) + e(t..t+w) - 2 * sum_j x[j] x[j+t], j<w
        let mut head = vec![0.0f32; self.n];
        head[..w].copy_from_slice(&x[..w]);
        let acf = self.xcorr(&head, x);
        let mut energy = vec![0.0f32; self.n + 1];
        for i in 0..self.n {
            energy[i + 1] = energy[i] + x[i] * x[i];
        }
        let mut d = vec![0.0f32; max_lag + 2];
        for tau in 1..=max_lag + 1 {
            let e0 = energy[w];
            let et = energy[tau + w] - energy[tau];
            d[tau] = (e0 + et - 2.0 * acf[tau]).max(0.0);
        }
        // cumulative mean normalized difference
        let mut cmnd = vec![1.0f32; max_lag + 2];
        let mut run = 0.0;
        for tau in 1..=max_lag + 1 {
            run += d[tau];
            cmnd[tau] = if run > 0.0 { d[tau] * tau as f32 / run } else { 1.0 };
        }
        let thr = self.st.threshold.clamp(0.01, 0.9);
        let mut tau = min_lag;
        let mut found = None;
        while tau <= max_lag {
            if cmnd[tau] < thr {
                while tau + 1 <= max_lag && cmnd[tau + 1] < cmnd[tau] {
                    tau += 1;
                }
                found = Some(tau);
                break;
            }
            tau += 1;
        }
        let tau = match found {
            Some(t) => t,
            None => {
                // fall back to global min if it's reasonably periodic
                let (t, v) = (min_lag..=max_lag).map(|t| (t, cmnd[t])).min_by(|a, b| a.1.total_cmp(&b.1))?;
                if v > 0.5 { return None; }
                t
            }
        };
        let t = parabolic(&cmnd, tau);
        Some((self.sr / t, (1.0 - cmnd[tau]).clamp(0.0, 1.0)))
    }

    fn mpm(&mut self, x: &[f32]) -> Option<(f32, f32)> {
        let (min_lag, max_lag) = self.lag_range();
        let acf = self.acf(x);
        let mut m = vec![0.0f32; max_lag + 2];
        let mut sq: Vec<f32> = vec![0.0; self.n + 1];
        for i in 0..self.n {
            sq[i + 1] = sq[i] + x[i] * x[i];
        }
        // NSDF
        let mut nsdf = vec![0.0f32; max_lag + 2];
        for tau in 0..=max_lag + 1 {
            m[tau] = sq[self.n - tau] + (sq[self.n] - sq[tau]);
            nsdf[tau] = if m[tau] > 0.0 { 2.0 * acf[tau] / m[tau] } else { 0.0 };
        }
        // key maxima between positive zero crossings
        let mut peaks = Vec::new();
        let mut tau = 1;
        while tau < max_lag && nsdf[tau] > 0.0 {
            tau += 1;
        }
        while tau < max_lag {
            while tau < max_lag && nsdf[tau] <= 0.0 {
                tau += 1;
            }
            let mut best = tau;
            while tau < max_lag && nsdf[tau] > 0.0 {
                if nsdf[tau] > nsdf[best] {
                    best = tau;
                }
                tau += 1;
            }
            if best >= min_lag && best < max_lag {
                peaks.push(best);
            }
        }
        let maxv = peaks.iter().map(|&p| nsdf[p]).fold(0.0f32, f32::max);
        if maxv <= 0.0 {
            return None;
        }
        let k = 1.0 - self.st.threshold.clamp(0.01, 0.6);
        let p = *peaks.iter().find(|&&p| nsdf[p] >= k * maxv)?;
        let t = parabolic(&nsdf, p);
        if nsdf[p] < 0.3 {
            return None;
        }
        Some((self.sr / t, nsdf[p].clamp(0.0, 1.0)))
    }

    fn autocorr(&mut self, x: &[f32]) -> Option<(f32, f32)> {
        let (min_lag, max_lag) = self.lag_range();
        let xw: Vec<f32> = x.iter().zip(&self.win).map(|(a, b)| a * b).collect();
        let acf = self.acf(&xw);
        if acf[0] <= 0.0 {
            return None;
        }
        // first peak above threshold fraction of global max in lag range
        let gmax = (min_lag..=max_lag).map(|t| acf[t]).fold(f32::MIN, f32::max);
        let k = 1.0 - self.st.threshold.clamp(0.01, 0.6);
        let mut best = None;
        for t in min_lag.max(1)..max_lag {
            if acf[t] > acf[t - 1] && acf[t] >= acf[t + 1] && acf[t] >= k * gmax {
                best = Some(t);
                break;
            }
        }
        let t = best?;
        let conf = (acf[t] / acf[0]).clamp(0.0, 1.0);
        if conf < 0.2 {
            return None;
        }
        Some((self.sr / parabolic(&acf, t), conf))
    }

    fn magnitude(&mut self, x: &[f32]) -> Vec<f32> {
        let xw: Vec<f32> = x.iter().zip(&self.win).map(|(a, b)| a * b).collect();
        let mut spec = vec![C32::new(0.0, 0.0); self.fft.bins()];
        self.fft.forward(&xw, &mut spec);
        let _ = &self.spec;
        spec.iter().map(|c| c.norm()).collect()
    }

    fn hps(&mut self, x: &[f32]) -> Option<(f32, f32)> {
        let mag = self.magnitude(x);
        let bin_hz = self.sr / self.n as f32;
        let lo = (self.st.min_hz / bin_hz).floor().max(1.0) as usize;
        let hi = ((self.st.max_hz / bin_hz).ceil() as usize).min(mag.len() / 5);
        if hi <= lo + 1 {
            return None;
        }
        let logm: Vec<f32> = mag.iter().map(|m| (m + 1e-9).ln()).collect();
        let mut best = lo;
        let mut bv = f32::MIN;
        for b in lo..hi {
            let v = logm[b] + logm[2 * b] + logm[3 * b] + logm[4 * b] * 0.8 + logm[5 * b] * 0.6;
            if v > bv {
                bv = v;
                best = b;
            }
        }
        // octave-error check: prefer half-frequency if strong
        if best / 2 >= lo {
            let h = best / 2;
            if mag[h] > 0.2 * mag[best] {
                let v = logm[h] + logm[2 * h] + logm[3 * h] + logm[4 * h] * 0.8 + logm[5 * h] * 0.6;
                if v > bv - 2.0 {
                    best = h;
                }
            }
        }
        let b = parabolic(&mag, best);
        let total: f32 = mag.iter().sum::<f32>().max(1e-9);
        Some((b * bin_hz, (mag[best] * 20.0 / total).clamp(0.0, 1.0)))
    }

    fn cepstrum(&mut self, x: &[f32]) -> Option<(f32, f32)> {
        let mag = self.magnitude(x);
        let mut spec: Vec<C32> = mag.iter().map(|m| C32::new((m + 1e-9).ln(), 0.0)).collect();
        let mut ceps = vec![0.0; self.n];
        self.fft.inverse(&mut spec, &mut ceps);
        let (min_lag, max_lag) = self.lag_range();
        let (t, v) = (min_lag..max_lag).map(|t| (t, ceps[t])).max_by(|a, b| a.1.total_cmp(&b.1))?;
        if v <= 0.0 {
            return None;
        }
        let rms = (ceps[min_lag..max_lag].iter().map(|c| c * c).sum::<f32>() / (max_lag - min_lag) as f32).sqrt();
        let conf = (v / (rms * 6.0 + 1e-9)).clamp(0.0, 1.0);
        if conf < 0.3 {
            return None;
        }
        // Cepstrum is good at picking the right octave but coarse; refine with the
        // autocorrelation peak within +-12% of the cepstral lag.
        let acf = self.acf(x);
        let lo = ((t as f32 * 0.88) as usize).max(2);
        let hi = ((t as f32 * 1.12) as usize).min(acf.len() - 2);
        let rt = (lo..=hi).max_by(|a, b| acf[*a].total_cmp(&acf[*b])).unwrap_or(t);
        Some((self.sr / parabolic(&acf, rt), conf))
    }

    fn zero_cross(&mut self, x: &[f32]) -> Option<(f32, f32)> {
        // low-pass a bit to reduce noise crossings
        let mut y = x.to_vec();
        let a = 0.3;
        for i in 1..y.len() {
            y[i] = y[i - 1] + a * (y[i] - y[i - 1]);
        }
        let mut crossings = Vec::new();
        for i in 1..y.len() {
            if y[i - 1] < 0.0 && y[i] >= 0.0 {
                let f = y[i - 1] / (y[i - 1] - y[i]);
                crossings.push(i as f32 - 1.0 + f);
            }
        }
        if crossings.len() < 3 {
            return None;
        }
        let periods: Vec<f32> = crossings.windows(2).map(|w| w[1] - w[0]).collect();
        let mean = periods.iter().sum::<f32>() / periods.len() as f32;
        let var = periods.iter().map(|p| (p - mean).powi(2)).sum::<f32>() / periods.len() as f32;
        let conf = (1.0 - var.sqrt() / mean).clamp(0.0, 1.0);
        Some((self.sr / mean, conf))
    }
}

/// Parabolic interpolation of a peak/trough index.
fn parabolic(v: &[f32], i: usize) -> f32 {
    if i == 0 || i + 1 >= v.len() {
        return i as f32;
    }
    let (a, b, c) = (v[i - 1], v[i], v[i + 1]);
    let den = a - 2.0 * b + c;
    if den.abs() < 1e-12 {
        i as f32
    } else {
        i as f32 + 0.5 * (a - c) / den
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(hz: f32, sr: u32, secs: f32) -> Vec<f32> {
        (0..(sr as f32 * secs) as usize)
            .map(|i| {
                let t = i as f32 / sr as f32;
                let p = 2.0 * std::f32::consts::PI * hz * t;
                0.5 * p.sin() + 0.3 * (2.0 * p).sin() + 0.2 * (3.0 * p).sin()
            })
            .collect()
    }
    #[test]
    fn all_algos_find_220() {
        let x = tone(220.0, 44100, 0.5);
        for algo in DetectAlgo::ALL {
            let st = DetectSettings { algo, ..Default::default() };
            let hz = detect_hz(&x, 44100, &st, Summary::Median).unwrap_or(0.0);
            let cents = 1200.0 * (hz / 220.0).log2();
            if algo == DetectAlgo::ZeroCrossing {
                continue; // harmonics confuse it by design
            }
            assert!(cents.abs() < 15.0, "{:?} gave {} Hz", algo, hz);
        }
    }
}
