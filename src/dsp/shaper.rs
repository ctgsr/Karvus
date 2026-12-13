//! Processors for shaping one-shot hits: a breakpoint volume envelope and pitch curve (with
//! tension per segment), a multi-band EQ, the sample trim helpers (silence detection, zero
//! crossings) and the measurements of the analysis panel (spectrum, crest factor, phase
//! agreement between layers).

use super::effects::biquad_coeffs;
use super::fft::{hann, Fft, C32};
use super::resample::{resample_to_len, Interp};
use crate::audio::AudioBuf;
use serde::{Deserialize, Serialize};

pub const ENV_MIN_DB: f64 = -96.0;
pub const ENV_MAX_DB: f64 = 30.0;

// ------------------------------------------------------------------ volume envelope

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EnvPoint {
    pub t: f64,
    pub db: f64,
    /// Curve of the segment ending here: -1 fast start … 0 straight … 1 slow start.
    pub tension: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Envelope {
    pub points: Vec<EnvPoint>,
    pub pre_gain_db: f64,
    /// The last point sits at the end of the sound, at silence.
    pub auto_end: bool,
}

impl Default for Envelope {
    fn default() -> Self {
        Self { points: vec![EnvPoint { t: 0.0, db: 0.0, tension: 0.0 }, EnvPoint { t: 0.0, db: ENV_MIN_DB, tension: -0.3 }], pre_gain_db: 0.0, auto_end: true }
    }
}

impl Envelope {
    /// Points sorted, clamped to the sound, the end pinned when `auto_end`.
    pub fn effective(&self, duration: f64) -> Vec<EnvPoint> {
        let d = duration.max(0.0);
        let mut p: Vec<EnvPoint> = self
            .points
            .iter()
            .map(|p| EnvPoint { t: p.t.max(0.0).min(d), db: p.db.clamp(ENV_MIN_DB, ENV_MAX_DB), tension: p.tension.clamp(-1.0, 1.0) })
            .collect();
        p.sort_by(|a, b| a.t.total_cmp(&b.t));
        if self.auto_end && p.len() >= 2 {
            let e = p.last_mut().unwrap();
            e.t = d;
            e.db = ENV_MIN_DB;
        }
        p
    }
}

fn env_gain(db: f64) -> f32 {
    if db <= ENV_MIN_DB { 0.0 } else { 10f64.powf(db / 20.0) as f32 }
}

/// Gain per sample: flat before the first and after the last point; between points the dB
/// value moves along `t^(4^tension)`.
pub fn envelope_curve(points: &[EnvPoint], len: usize, sr: u32) -> Vec<f32> {
    let (Some(first), Some(last)) = (points.first(), points.last()) else { return vec![1.0; len] };
    if points.len() == 1 {
        return vec![env_gain(first.db); len];
    }
    let idx = |p: &EnvPoint| ((p.t * sr as f64) as usize).min(len.saturating_sub(1));
    let mut c = vec![0.0f32; len];
    c[..idx(first)].fill(env_gain(first.db));
    for w in points.windows(2) {
        let (a, b) = (idx(&w[0]), idx(&w[1]));
        if b > a {
            let e = if w[1].tension.abs() <= 1e-8 { 1.0 } else { 4f64.powf(w[1].tension) };
            let n = (b - a) as f64;
            for (j, g) in c[a..b].iter_mut().enumerate() {
                let t = (j as f64 / n).max(if e < 1.0 { 1e-10 } else { 0.0 });
                let db = w[0].db + (w[1].db - w[0].db) * t.powf(e);
                *g = env_gain(db);
            }
        }
    }
    c[idx(last)..].fill(env_gain(last.db));
    c
}

pub fn apply_envelope(buf: &AudioBuf, e: &Envelope) -> AudioBuf {
    if buf.is_empty() {
        return buf.clone();
    }
    let pts = e.effective(buf.duration_secs() as f64);
    let g = envelope_curve(&pts, buf.len(), buf.sample_rate);
    let pre = 10f64.powf(e.pre_gain_db.clamp(-24.0, 24.0) / 20.0) as f32;
    buf.map_channels(|_, c| c.iter().zip(&g).map(|(x, g)| x * pre * g).collect())
}

// ------------------------------------------------------------------ pitch curve

pub const PITCH_MAX_CENTS: f64 = 2400.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PitchPoint {
    pub t: f64,
    pub cents: f64,
    /// Curve of the segment starting here: the position moves along `u^(2^-tension)`.
    pub tension: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PitchCurve {
    pub points: Vec<PitchPoint>,
    pub pre_shift_cents: f64,
    /// Points drag in whole semitones.
    pub snap: bool,
    pub block: usize,
    pub crossfade: usize,
}

impl Default for PitchCurve {
    fn default() -> Self {
        Self { points: vec![PitchPoint::default(); 2], pre_shift_cents: 0.0, snap: false, block: 256, crossfade: 32 }
    }
}

impl PitchCurve {
    /// The curve as played: pre-shift added, the last point at the end of the sound.
    pub fn effective(&self, duration: f64) -> Vec<PitchPoint> {
        let c = |v: f64, l: f64| if v.is_nan() { 0.0 } else { v.clamp(-l, l) };
        let pre = c(self.pre_shift_cents, PITCH_MAX_CENTS);
        let mut v: Vec<PitchPoint> = self.points.iter().map(|p| PitchPoint { t: p.t.max(0.0), cents: c(p.cents, PITCH_MAX_CENTS) + pre, tension: c(p.tension, 1.0) }).collect();
        if let Some(l) = v.last_mut() {
            l.t = duration;
        }
        v
    }
}

pub fn pitch_at(points: &[PitchPoint], t: f64) -> f64 {
    let (Some(f), Some(l)) = (points.first(), points.last()) else { return 0.0 };
    if t <= f.t {
        return f.cents;
    }
    if t >= l.t {
        return l.cents;
    }
    for w in points.windows(2) {
        if w[0].t <= t && t <= w[1].t {
            let span = w[1].t - w[0].t;
            if span <= 0.0 {
                return w[0].cents;
            }
            let mut u = (t - w[0].t) / span;
            if w[0].tension.abs() > 1e-8 {
                u = u.powf(2f64.powf(-w[0].tension));
            }
            return w[0].cents + (w[1].cents - w[0].cents) * u;
        }
    }
    l.cents
}

fn shift_block(x: &[f32], cents: f64) -> Vec<f32> {
    let len = (x.len() as f64 / 2f64.powf(cents / 1200.0) + 0.5).floor() as usize;
    resample_to_len(x, len.max(1), Interp::Linear)
}

fn crossfade_into(tail: &mut [f32], head: &[f32]) {
    let n = head.len();
    let step = if n > 1 { 1.0 / (n - 1) as f32 } else { 0.0 };
    for (i, (t, h)) in tail.iter_mut().zip(head).enumerate() {
        let c = (std::f32::consts::PI * i as f32 * step).cos();
        *t = *t * 0.5 * (1.0 + c) + h * 0.5 * (1.0 - c);
    }
}

/// Tape-style pitch along the curve: each block (with `crossfade` samples either side) is
/// resampled by the curve's value at its centre and the blocks are spliced with raised-cosine
/// crossfades, so the length follows the pitch.
fn pitch_channel(x: &[f32], sr: u32, curve: &[PitchPoint], block: usize, cf: usize) -> Vec<f32> {
    let n = x.len();
    let blocks: Vec<Vec<f32>> = (0..n.div_ceil(block))
        .map(|b| {
            let (s, e) = (b * block, ((b + 1) * block).min(n));
            let cents = pitch_at(curve, (s + e) as f64 / 2.0 / sr as f64);
            let ext = &x[s.saturating_sub(cf)..(e + cf).min(n)];
            if cents.abs() < 0.5 { ext.to_vec() } else { shift_block(ext, cents) }
        })
        .collect();
    if let [only] = blocks.as_slice() {
        return only.clone();
    }
    let cfi = cf as isize;
    let last = blocks.len() - 1;
    let mut out: Vec<f32> = Vec::new();
    let mut prev = 0usize;
    for (b, blk) in blocks.iter().enumerate() {
        if blk.is_empty() {
            prev = 0;
            continue;
        }
        let (s, e) = (b * block, ((b + 1) * block).min(n));
        let (es, ee) = (s.saturating_sub(cf), (e + cf).min(n));
        let len = blk.len() as isize;
        let ratio = blk.len() as f64 / (ee - es) as f64;
        let left = (((s - es) as f64 * ratio).round() as isize).min(len);
        let right = (((ee - e) as f64 * ratio).round() as isize).min(len - left);
        let keep_end = len - (right - cfi).max(0);
        if b == 0 {
            let te = keep_end.clamp(1, len) as usize;
            out.extend_from_slice(&blk[..te]);
            prev = te;
            continue;
        }
        let ts = (left - cfi).max(0).min(len - 1);
        let te = if b == last { len } else { keep_end.min(len).max(ts + 1) };
        let (ts, te) = (ts as usize, te as usize);
        let fade = (cf).min(te - ts);
        let head = if fade <= prev {
            let at = out.len() - fade;
            crossfade_into(&mut out[at..], &blk[ts..ts + fade]);
            ts + fade
        } else {
            ts
        };
        out.extend_from_slice(&blk[head..te]);
        prev = te - head;
    }
    out
}

pub fn apply_pitch_curve(buf: &AudioBuf, p: &PitchCurve) -> AudioBuf {
    if buf.is_empty() {
        return buf.clone();
    }
    let curve = p.effective(buf.duration_secs() as f64);
    if curve.iter().all(|c| c.cents.abs() < 0.5) {
        return buf.clone();
    }
    let first = curve[0].cents;
    let n = buf.len();
    let out = if curve.iter().all(|c| (c.cents - first).abs() < 0.5) {
        buf.map_channels(|_, c| shift_block(c, first))
    } else {
        let block = p.block.clamp(64, n.max(64));
        let cf = p.crossfade.max(4).min(block / 4);
        buf.map_channels(|_, c| pitch_channel(c, buf.sample_rate, &curve, block, cf))
    };
    let len = out.channels.iter().map(|c| c.len()).min().unwrap_or(0);
    let mut out = out;
    out.resize(len);
    out
}

// ------------------------------------------------------------------ EQ

pub const EQ_MAX_BANDS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BandKind {
    Peak,
    LowShelf,
    HighShelf,
    LowPass,
    HighPass,
}

impl BandKind {
    pub const ALL: [BandKind; 5] = [BandKind::Peak, BandKind::LowShelf, BandKind::HighShelf, BandKind::LowPass, BandKind::HighPass];
    pub fn label(self) -> &'static str {
        match self {
            BandKind::Peak => "Peak",
            BandKind::LowShelf => "Low shelf",
            BandKind::HighShelf => "High shelf",
            BandKind::LowPass => "Low pass",
            BandKind::HighPass => "High pass",
        }
    }
    fn biquad_type(self) -> usize {
        match self {
            BandKind::LowPass => 0,
            BandKind::HighPass => 1,
            BandKind::Peak => 4,
            BandKind::LowShelf => 5,
            BandKind::HighShelf => 6,
        }
    }
    pub fn has_gain(self) -> bool {
        matches!(self, BandKind::Peak | BandKind::LowShelf | BandKind::HighShelf)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Band {
    pub freq: f64,
    pub gain_db: f64,
    pub q: f64,
    pub kind: BandKind,
}

impl Band {
    pub fn new(freq: f64) -> Self {
        Self { freq, gain_db: 0.0, q: 1.0, kind: BandKind::Peak }
    }
    fn clamped(&self) -> Band {
        Band { freq: self.freq.clamp(20.0, 20000.0), gain_db: self.gain_db.clamp(-24.0, 24.0), q: self.q.clamp(0.1, 20.0), kind: self.kind }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Eq {
    pub bands: Vec<Band>,
    pub gain_db: f64,
}

impl Default for Eq {
    fn default() -> Self {
        Self { bands: vec![Band::new(200.0), Band::new(1000.0), Band::new(5000.0)], gain_db: 0.0 }
    }
}

fn sections(bands: &[Band], sr: u32) -> Vec<(f32, f32, f32, f32, f32)> {
    bands
        .iter()
        .take(EQ_MAX_BANDS)
        .map(|b| b.clamped())
        .filter(|b| b.freq < sr as f64 / 2.0 && (!b.kind.has_gain() || b.gain_db.abs() > 1e-6))
        .map(|b| biquad_coeffs(b.kind.biquad_type(), b.freq as f32, b.q as f32, if b.kind.has_gain() { b.gain_db as f32 } else { 0.0 }, sr as f32))
        .collect()
}

/// Runs the bands one after another (each a biquad), then the overall gain.
pub fn apply_bands(x: &mut [f32], bands: &[Band], sr: u32) {
    if x.len() >= 3 {
        for c in sections(bands, sr) {
            super::effects::biquad(x, c);
        }
    }
}

pub fn apply_eq(buf: &AudioBuf, e: &Eq) -> AudioBuf {
    let g = 10f64.powf(e.gain_db.clamp(-24.0, 24.0) / 20.0) as f32;
    buf.map_channels(|_, c| {
        let mut v = c.to_vec();
        apply_bands(&mut v, &e.bands, buf.sample_rate);
        v.iter_mut().for_each(|s| *s *= g);
        v
    })
}

/// Magnitude response (dB) of `bands` plus `gain_db` at each frequency.
pub fn response_db(bands: &[Band], gain_db: f64, sr: u32, freqs: &[f64]) -> Vec<f64> {
    let secs = sections(bands, sr);
    freqs
        .iter()
        .map(|f| {
            let w = 2.0 * std::f64::consts::PI * f / sr as f64;
            secs.iter().fold(gain_db, |db, &(b0, b1, b2, a1, a2)| {
                let (b0, b1, b2, a1, a2) = (b0 as f64, b1 as f64, b2 as f64, a1 as f64, a2 as f64);
                let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
                let (nr, ni) = (b0 + b1 * c1 + b2 * c2, -(b1 * s1 + b2 * s2));
                let (dr, di) = (1.0 + a1 * c1 + a2 * c2, -(a1 * s1 + a2 * s2));
                let den = dr * dr + di * di;
                if den <= 1e-12 { db } else { db + 10.0 * ((nr * nr + ni * ni) / den).max(1e-24).log10() }
            })
        })
        .collect()
}

/// `n` frequencies spaced evenly on a log scale from 20 Hz to 20 kHz.
pub fn log_freqs(n: usize) -> Vec<f64> {
    let (a, b) = (20f64.log10(), 20000f64.log10());
    (0..n).map(|i| 10f64.powf(a + (b - a) * i as f64 / (n.max(2) - 1) as f64)).collect()
}

// ------------------------------------------------------------------ trim helpers

/// First and last sample louder than `threshold` (padded by 5 ms), or None when silent.
pub fn detect_silence(buf: &AudioBuf, threshold: f32) -> Option<(usize, usize)> {
    let x = buf.mono();
    let pad = (0.005 * buf.sample_rate as f64) as usize;
    let first = x.iter().position(|s| s.abs() > threshold)?;
    let last = x.iter().rposition(|s| s.abs() > threshold)?;
    Some((first.saturating_sub(pad), (last + pad + 1).min(x.len())))
}

/// The zero crossing nearest `i` (where the sign changes, or an exact zero), or `i`.
pub fn nearest_zero_crossing(x: &[f32], i: usize) -> usize {
    let n = x.len();
    if n < 2 {
        return i.min(n);
    }
    let i = i.min(n - 1);
    let is_zc = |k: usize| x[k] == 0.0 || (k > 0 && (x[k - 1] < 0.0) != (x[k] < 0.0));
    for d in 0..n {
        if i >= d && is_zc(i - d) {
            return i - d;
        }
        if i + d < n && is_zc(i + d) {
            return i + d;
        }
    }
    i
}

/// Trailing silence cut, keeping a 50 ms tail; all-silent sounds are kept whole.
pub fn trim_tail(buf: &AudioBuf) -> AudioBuf {
    let x = buf.mono();
    let pad = (0.05 * buf.sample_rate as f64) as usize;
    match x.iter().rposition(|s| s.abs() > 0.001) {
        Some(l) => buf.slice(0, (l + pad + 1).min(buf.len())),
        None => buf.clone(),
    }
}

// ------------------------------------------------------------------ analysis

pub const SPEC_FFT: usize = 8192;

/// Magnitude spectrum (dB, -100..0 for full scale) on `bins` log-spaced points from 20 Hz to
/// 20 kHz, smoothed over 5 points. `attack` looks at the first 100 ms only.
pub fn spectrum(buf: &AudioBuf, attack: bool, bins: usize) -> Vec<(f64, f64)> {
    let x = buf.mono();
    let sr = buf.sample_rate.max(1);
    let freqs = log_freqs(bins.clamp(16, 2048));
    let mut fft = Fft::new(SPEC_FFT);
    let mut spec = vec![C32::new(0.0, 0.0); SPEC_FFT / 2 + 1];
    let mag_of = |seg: &[f32], fft: &mut Fft, spec: &mut [C32]| -> Vec<f64> {
        let w = hann(seg.len().max(1));
        let mut frame = vec![0.0f32; SPEC_FFT];
        for (i, (s, w)) in seg.iter().zip(&w).enumerate().take(SPEC_FFT) {
            frame[i] = s * w;
        }
        fft.forward(&frame, spec);
        spec.iter().map(|c| c.norm() as f64 / (SPEC_FFT as f64 / 2.0)).collect()
    };
    let mag: Vec<f64> = if attack || x.len() <= SPEC_FFT {
        let n = if attack { ((0.1 * sr as f64) as usize).min(x.len()) } else { x.len() };
        mag_of(&x[..n], &mut fft, &mut spec)
    } else {
        let hop = SPEC_FFT / 2;
        let mut acc = vec![0.0f64; SPEC_FFT / 2 + 1];
        let mut k = 0;
        let mut s = 0;
        while s + SPEC_FFT <= x.len() {
            for (a, m) in acc.iter_mut().zip(mag_of(&x[s..s + SPEC_FFT], &mut fft, &mut spec)) {
                *a += m;
            }
            k += 1;
            s += hop;
        }
        acc.iter().map(|a| a / k.max(1) as f64).collect()
    };
    let bin_hz = sr as f64 / SPEC_FFT as f64;
    let db: Vec<f64> = freqs
        .iter()
        .map(|f| {
            let b = f / bin_hz;
            let i = (b.floor() as usize).min(mag.len() - 1);
            let j = (i + 1).min(mag.len() - 1);
            let m = mag[i] + (mag[j] - mag[i]) * (b - i as f64);
            (20.0 * m.max(1e-10).log10()).clamp(-100.0, 0.0)
        })
        .collect();
    let sm: Vec<f64> = (0..db.len())
        .map(|i| {
            let r = i.saturating_sub(2)..(i + 3).min(db.len());
            let n = r.len() as f64;
            r.map(|k| db[k]).sum::<f64>() / n
        })
        .collect();
    freqs.into_iter().zip(sm).collect()
}

/// Peak over RMS in dB (a sharper transient reads higher), or None for silence.
pub fn crest_db(buf: &AudioBuf) -> Option<f64> {
    let x = buf.mono();
    let peak = x.iter().fold(0.0f32, |m, s| m.max(s.abs())) as f64;
    let rms = (x.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt();
    (peak > 1e-6 && rms > 1e-9).then(|| 20.0 * (peak / rms).log10())
}

/// The lowest correlation between the mix and any of its layers over their common start:
/// near +1 the layers agree, at or below 0 one cancels against the mix.
pub fn correlation(mix: &[f32], layers: &[Vec<f32>]) -> Option<f64> {
    let pearson = |a: &[f32], b: &[f32]| -> Option<f64> {
        let n = a.len().min(b.len());
        if n < 2 {
            return None;
        }
        let (ma, mb) = (a[..n].iter().map(|v| *v as f64).sum::<f64>() / n as f64, b[..n].iter().map(|v| *v as f64).sum::<f64>() / n as f64);
        let (mut d, mut ea, mut eb) = (0.0, 0.0, 0.0);
        for i in 0..n {
            let (x, y) = (a[i] as f64 - ma, b[i] as f64 - mb);
            d += x * y;
            ea += x * x;
            eb += y * y;
        }
        (ea > 1e-18 && eb > 1e-18).then(|| (d / (ea * eb).sqrt()).clamp(-1.0, 1.0))
    };
    layers.iter().filter_map(|l| pearson(mix, l)).min_by(|a, b| a.total_cmp(b))
}

// ------------------------------------------------------------------ interval names

/// "+7 st (perfect fifth)", "-12 st (octave)", "+350 c".
pub fn interval_label(cents: f64) -> String {
    const NAMES: [&str; 12] = ["unison", "minor second", "major second", "minor third", "major third", "perfect fourth", "tritone", "perfect fifth", "minor sixth", "major sixth", "minor seventh", "major seventh"];
    let st = cents / 100.0;
    if (st - st.round()).abs() > 0.05 {
        return format!("{cents:+.0} c");
    }
    let s = st.round() as i64;
    let (oct, rem) = (s.abs() / 12, (s.abs() % 12) as usize);
    let name = match (oct, rem) {
        (0, r) => NAMES[r].to_string(),
        (1, 0) => "octave".into(),
        (o, 0) => format!("{o} octaves"),
        (o, r) => format!("{} + {}", if o == 1 { "octave".to_string() } else { format!("{o} octaves") }, NAMES[r]),
    };
    format!("{s:+} st ({name})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_ramps_and_pins_the_end() {
        let e = Envelope::default();
        let p = e.effective(1.0);
        assert_eq!((p[1].t, p[1].db), (1.0, ENV_MIN_DB));
        let c = envelope_curve(&p, 1000, 1000);
        assert!((c[0] - 1.0).abs() < 1e-4, "{:?} {:?}", &c[..3], p);
        assert!(c[500] < c[100] && c[999] < 1e-3);
        // a straight dB ramp halfway is half the dB
        let lin = [EnvPoint { t: 0.0, db: 0.0, tension: 0.0 }, EnvPoint { t: 1.0, db: -20.0, tension: 0.0 }];
        let c = envelope_curve(&lin, 1000, 1000);
        assert!((c[500] - 10f32.powf(-0.5)).abs() < 1e-3);
        // positive tension starts slower
        let slow = [lin[0], EnvPoint { tension: 1.0, ..lin[1] }];
        assert!(envelope_curve(&slow, 1000, 1000)[500] > c[500]);
        let b = AudioBuf::from_channels(vec![vec![1.0; 1000]], 1000);
        let o = apply_envelope(&b, &Envelope { pre_gain_db: 6.0, ..Default::default() });
        assert!((o.channels[0][0] - 10f32.powf(0.3)).abs() < 1e-4);
    }

    #[test]
    fn pitch_curve_shifts_and_follows_the_curve() {
        let sr = 44100;
        let x: Vec<f32> = (0..sr as usize).map(|i| (2.0 * std::f32::consts::PI * 220.0 * i as f32 / sr as f32).sin()).collect();
        let b = AudioBuf::from_channels(vec![x], sr);
        // constant +1200 c halves the length
        let c = PitchCurve { points: vec![PitchPoint { t: 0.0, cents: 1200.0, tension: 0.0 }, PitchPoint { t: 1.0, cents: 1200.0, tension: 0.0 }], ..Default::default() };
        assert!((apply_pitch_curve(&b, &c).len() as i64 - 22050).abs() <= 1);
        // a falling curve: the start is higher than the end
        let c = PitchCurve { points: vec![PitchPoint { t: 0.0, cents: 1200.0, tension: 0.0 }, PitchPoint { t: 1.0, cents: 0.0, tension: 0.0 }], ..Default::default() };
        let o = apply_pitch_curve(&b, &c);
        assert!(o.len() > 22050 && o.len() < 44100);
        let zc = |v: &[f32]| v.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        let n = o.len();
        assert!(zc(&o.channels[0][..n / 8]) > zc(&o.channels[0][n - n / 8..]));
        assert_eq!(pitch_at(&c.effective(1.0), 0.5), 600.0);
    }

    #[test]
    fn eq_response_matches_bands() {
        let e = Eq { bands: vec![Band { freq: 1000.0, gain_db: 6.0, q: 1.0, kind: BandKind::Peak }], gain_db: -2.0 };
        let r = response_db(&e.bands, e.gain_db, 48000, &[1000.0, 20.0]);
        assert!((r[0] - 4.0).abs() < 0.05 && (r[1] + 2.0).abs() < 0.1, "{r:?}");
        let flat = response_db(&Eq::default().bands, 0.0, 48000, &log_freqs(10));
        assert!(flat.iter().all(|v| v.abs() < 1e-9));
        let hp = response_db(&[Band { freq: 1000.0, gain_db: 0.0, q: 0.707, kind: BandKind::HighPass }], 0.0, 48000, &[100.0]);
        assert!(hp[0] < -30.0);
    }

    #[test]
    fn trim_helpers() {
        let mut x = vec![0.0f32; 1000];
        x[300] = 0.5;
        x[600] = -0.5;
        let b = AudioBuf::from_channels(vec![x], 1000);
        assert_eq!(detect_silence(&b, 0.001), Some((295, 606)));
        let y = [0.3, 0.2, 0.1, -0.1, -0.2, 0.4];
        assert_eq!(nearest_zero_crossing(&y, 0), 3);
        assert_eq!(nearest_zero_crossing(&y, 5), 5);
        let t = trim_tail(&b);
        assert_eq!(t.len(), 651);
    }

    #[test]
    fn analysis_numbers() {
        let sr = 44100;
        let x: Vec<f32> = (0..sr as usize).map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr as f32).sin()).collect();
        let b = AudioBuf::from_channels(vec![x.clone()], sr);
        let s = spectrum(&b, false, 2000);
        let (f, db) = s.iter().cloned().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!((f - 1000.0).abs() < 60.0 && db > -12.0, "{f} {db}");
        assert!((crest_db(&b).unwrap() - 3.01).abs() < 0.05);
        let inv: Vec<f32> = x.iter().map(|v| -v).collect();
        assert!((correlation(&x, &[x.clone(), inv]).unwrap() + 1.0).abs() < 1e-6);
        assert_eq!(interval_label(700.0), "+7 st (perfect fifth)");
        assert_eq!(interval_label(-1200.0), "-12 st (octave)");
        assert_eq!(interval_label(1900.0), "+19 st (octave + perfect fifth)");
        assert_eq!(interval_label(350.0), "+350 c");
    }
}
