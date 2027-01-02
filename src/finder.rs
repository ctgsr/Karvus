//! Source finder: digs usable sounds out of a long video or recording.
//!
//! **Scan** (background, `start`): the audio is streamed out of ffmpeg as mono 44.1 kHz and cut
//! into 60 s chunks that worker threads analyse, so a whole film never has to fit in memory.
//! - every onset (spectral flux, peak-picked) becomes a candidate hit, lasting until its level
//!   falls `tail_db` under its peak. It gets measured: loudness against the background just
//!   before it ("clean"), attack, decay, 5 band shares, centroid, flatness, and the percussive
//!   share of its energy (median-filter harmonic / percussive split);
//! - hits that may be tonal get a pitch track (note, voiced share, wobble);
//! - optionally, held notes: runs of steady pitch anywhere (also inside music, where there are
//!   no clean onsets), at least `held_min` long and within `held_cents` of their median.
//!
//! **Select** (instant, `select`): every candidate is matched against the categories (kick,
//! snare … bass, pluck, held note). Each category's conditions are soft ramps around its
//! thresholds; its *strictness* (0..1) is how well a sound must fit (0.5: just meets every
//! threshold). Global filters (cleanness, wobble, key and length range…) and the number per
//! category apply on top. Changing them never needs a new scan.
//!
//! Scans are cached in `~/.cache/karvus/finder/` by file, modification time and settings.

use crate::dsp::fft::{hann, Fft, C32};
use crate::dsp::pitch_detect::{analyze, DetectAlgo, DetectSettings};
use crate::video::hear::Hear;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver};
use std::sync::{Arc, Mutex};

/// The analysis sample rate.
pub const SR: u32 = 44_100;
/// Seconds of audio per worker job.
const CHUNK: f64 = 60.0;
const HOP: usize = 256;
/// Bumped when the analysis changes, so old cached scans are ignored.
const VERSION: u32 = 2;

// ---------------------------------------------------------------------------------- settings

/// Detection settings (changing them needs a new scan).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Detect {
    /// Onset sensitivity, 0..1 (more: quieter and denser hits count).
    pub sensitivity: f32,
    /// Shortest time between two hits, ms.
    pub min_gap_ms: f32,
    /// A hit ends when its level is this many dB under its peak.
    pub tail_db: f32,
    /// Longest hit, seconds.
    pub max_len: f32,
    /// Quieter than this (dBFS) is ignored.
    pub floor_db: f32,
    pub min_hz: f32,
    pub max_hz: f32,
    pub algo: DetectAlgo,
    /// Pitch voicing threshold (YIN: lower is stricter).
    pub voicing: f32,
    /// Also look for held notes (steady pitch runs).
    pub held: bool,
    /// How far a held note may wander from its median, cents.
    pub held_cents: f32,
    /// Shortest held note, seconds.
    pub held_min: f32,
}

impl Default for Detect {
    fn default() -> Self {
        Self { sensitivity: 0.5, min_gap_ms: 25.0, tail_db: 30.0, max_len: 2.5, floor_db: -50.0, min_hz: 40.0, max_hz: 1500.0, algo: DetectAlgo::Yin, voicing: 0.15, held: true, held_cents: 40.0, held_min: 0.3 }
    }
}

impl Detect {
    pub fn sanitize(&mut self) {
        let fix = |v: &mut f32, lo: f32, hi: f32, def: f32| *v = if v.is_finite() { v.clamp(lo, hi) } else { def };
        let d = Detect::default();
        fix(&mut self.sensitivity, 0.0, 1.0, d.sensitivity);
        fix(&mut self.min_gap_ms, 5.0, 2000.0, d.min_gap_ms);
        fix(&mut self.tail_db, 6.0, 80.0, d.tail_db);
        fix(&mut self.max_len, 0.1, 20.0, d.max_len);
        fix(&mut self.floor_db, -90.0, -6.0, d.floor_db);
        fix(&mut self.min_hz, 20.0, 1000.0, d.min_hz);
        fix(&mut self.max_hz, 100.0, 5000.0, d.max_hz);
        if self.max_hz <= self.min_hz * 2.0 {
            self.max_hz = self.min_hz * 2.0;
        }
        fix(&mut self.voicing, 0.01, 0.9, d.voicing);
        fix(&mut self.held_cents, 5.0, 300.0, d.held_cents);
        fix(&mut self.held_min, 0.05, 10.0, d.held_min);
    }
}

/// What kind of sound a pick is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    Kick,
    Snare,
    Clap,
    Hat,
    Cymbal,
    Tom,
    Impact,
    Noise,
    Long,
    Bass,
    High,
    Pluck,
    Mid,
    Held,
}

impl Role {
    /// In the order categories pick their moments (a sound goes to the category it fits best;
    /// held notes come last, so a note that is also a hit stays a hit).
    pub const ALL: [Role; 14] = [Role::Kick, Role::Snare, Role::Clap, Role::Hat, Role::Cymbal, Role::Tom, Role::Impact, Role::Noise, Role::Long, Role::Bass, Role::High, Role::Pluck, Role::Mid, Role::Held];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }
    pub fn label(self) -> &'static str {
        match self {
            Role::Kick => "Kick",
            Role::Snare => "Snare",
            Role::Clap => "Clap",
            Role::Hat => "Hat",
            Role::Cymbal => "Cymbal",
            Role::Tom => "Tom",
            Role::Impact => "Impact",
            Role::Noise => "Noise",
            Role::Long => "Long note",
            Role::Bass => "Bass",
            Role::High => "High",
            Role::Pluck => "Pluck",
            Role::Mid => "Mid",
            Role::Held => "Held note",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Role::Kick => "Low, punchy hits with a quick attack",
            Role::Snare => "Mid / high noisy hits",
            Role::Clap => "Short bright noisy hits",
            Role::Hat => "Very short, bright hits",
            Role::Cymbal => "Long, bright, noisy sounds",
            Role::Tom => "Low-mid punchy hits (with a pitch if possible)",
            Role::Impact => "Long, loud, low hits: booms, slams",
            Role::Noise => "Long noisy sounds: wind, crowds, static, risers",
            Role::Long => "Long sounds with a steady pitch: pads, choirs, drones",
            Role::Bass => "Pitched sounds in the bass range (under about 165 Hz)",
            Role::High => "High pitched sounds (over about 466 Hz)",
            Role::Pluck => "Pitched sounds with a sharp attack",
            Role::Mid => "Pitched sounds in the middle",
            Role::Held => "Steady notes found anywhere, also inside music (needs \"Held notes\" in the scan)",
        }
    }
    pub fn tonal(self) -> bool {
        matches!(self, Role::Long | Role::Bass | Role::High | Role::Pluck | Role::Mid | Role::Held)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoleOpt {
    pub on: bool,
    /// How well a sound must fit, 0 (loose) .. 1 (strict); 0.5 meets every threshold.
    pub strict: f32,
}

impl Default for RoleOpt {
    fn default() -> Self {
        Self { on: true, strict: 0.5 }
    }
}

/// Which candidates are shown (instant, no new scan).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    /// Per `Role::ALL` entry.
    pub roles: Vec<RoleOpt>,
    /// At least this many dB above the sound just before it.
    pub min_clean_db: f32,
    /// Tonal: the share of the sound that has a pitch.
    pub min_voiced: f32,
    /// Tonal: the most the pitch may wobble (10th to 90th percentile), cents.
    pub max_spread: f32,
    /// Tonal: the note range (MIDI keys).
    pub key_lo: u8,
    pub key_hi: u8,
    pub min_len: f32,
    pub max_len: f32,
    /// Sounds per category.
    pub per_role: usize,
    /// Seconds between two picks (no two picks from the same moment).
    pub spacing: f32,
    /// A sound may show in every category it fits (else only in the one it fits best), and a
    /// moment may be picked by several categories.
    pub share: bool,
    /// Cut: start this many ms before the onset.
    pub pre_ms: f32,
    /// Cut: keep this many ms after the end (faded out).
    pub tail_ms: f32,
    /// Cut: bring the peak to -1 dB.
    pub normalize: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self { roles: vec![RoleOpt::default(); Role::ALL.len()], min_clean_db: 6.0, min_voiced: 0.55, max_spread: 90.0, key_lo: 0, key_hi: 127, min_len: 0.0, max_len: 20.0, per_role: 10, spacing: 1.5, share: false, pre_ms: 12.0, tail_ms: 60.0, normalize: false }
    }
}

impl Filter {
    pub fn role(&self, r: Role) -> RoleOpt {
        self.roles.get(r.index()).copied().unwrap_or_default()
    }
    pub fn role_mut(&mut self, r: Role) -> &mut RoleOpt {
        self.roles.resize(Role::ALL.len(), RoleOpt::default());
        &mut self.roles[r.index()]
    }
    pub fn sanitize(&mut self) {
        self.roles.resize(Role::ALL.len(), RoleOpt::default());
        for r in self.roles.iter_mut() {
            r.strict = if r.strict.is_finite() { r.strict.clamp(0.0, 1.0) } else { 0.5 };
        }
        let fix = |v: &mut f32, lo: f32, hi: f32| *v = if v.is_finite() { v.clamp(lo, hi) } else { lo };
        fix(&mut self.min_clean_db, -20.0, 60.0);
        fix(&mut self.min_voiced, 0.0, 1.0);
        fix(&mut self.max_spread, 5.0, 1200.0);
        fix(&mut self.min_len, 0.0, 20.0);
        fix(&mut self.max_len, 0.05, 30.0);
        fix(&mut self.spacing, 0.0, 60.0);
        fix(&mut self.pre_ms, 0.0, 500.0);
        fix(&mut self.tail_ms, 0.0, 2000.0);
        self.key_lo = self.key_lo.min(127);
        self.key_hi = self.key_hi.clamp(self.key_lo, 127);
        self.per_role = self.per_role.clamp(1, 500);
    }
}

// ---------------------------------------------------------------------------------- candidates

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pitch {
    /// Share of frames with a pitch.
    pub voiced: f32,
    /// Median note (MIDI, fractional).
    pub midi: f32,
    /// Wobble: 10th to 90th percentile, cents.
    pub spread: f32,
}

/// A sound found by the scan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cand {
    /// Start, seconds into the source.
    pub t: f64,
    /// Length, seconds.
    pub dur: f32,
    /// Peak time after the start, seconds.
    pub attack: f32,
    pub peak_db: f32,
    /// Peak over the sound just before it, dB.
    pub clean: f32,
    /// Energy shares under 120 Hz, 120–500, 500–2k, 2k–6k and above.
    pub bands: [f32; 5],
    pub centroid: f32,
    /// Spectral flatness (noise-like: high).
    pub flat: f32,
    /// Percussive share of the energy.
    pub perc: f32,
    /// dB per second, from the peak to 20 dB under it.
    pub decay: f32,
    pub pitch: Option<Pitch>,
    /// Found by the held-note scan (not at an onset).
    pub held: bool,
}

pub struct Scan {
    pub path: PathBuf,
    pub duration: f64,
    pub has_video: bool,
    pub detect: Detect,
    /// What of the file was listened to.
    pub hear: Hear,
    pub cands: Vec<Cand>,
}

#[derive(Serialize, Deserialize)]
struct Cached {
    version: u32,
    duration: f64,
    has_video: bool,
    cands: Vec<Cand>,
}

// ---------------------------------------------------------------------------------- analysis

fn db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        0.0
    } else {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }
}

/// RMS over 512 samples around every sample.
fn envelope(x: &[f32]) -> Vec<f32> {
    let mut pre = Vec::with_capacity(x.len() + 1);
    let mut acc = 0.0f64;
    pre.push(0.0);
    for s in x {
        acc += (*s as f64) * (*s as f64);
        pre.push(acc);
    }
    let h = 256usize;
    (0..x.len())
        .map(|i| {
            let a = i.saturating_sub(h);
            let b = (i + h).min(x.len());
            (((pre[b] - pre[a]) / (b - a).max(1) as f64).max(0.0).sqrt()) as f32
        })
        .collect()
}

/// Spectral-flux onset strength, one value per HOP (frames centred on `j * HOP`), 0..1. The
/// flux is taken over 40 log-spaced bands in dB (like a mel spectrogram), so a low kick counts
/// as much as a bright hat.
fn onset_strength(x: &[f32]) -> Vec<f32> {
    let n = 1024;
    let win = hann(n);
    let mut fft = Fft::new(n);
    let bins = fft.bins();
    let mut spec = vec![C32::new(0.0, 0.0); bins];
    // band of each bin (log-spaced, 40 Hz .. 16 kHz; empty bands are skipped)
    let nb = 40;
    let band_of: Vec<Option<usize>> = (0..bins)
        .map(|b| {
            let f = b as f32 * SR as f32 / n as f32;
            (f >= 30.0 && f < 16_000.0).then(|| (((f / 40.0).max(1.0).ln() / (16_000.0f32 / 40.0).ln()) * nb as f32).min(nb as f32 - 1.0) as usize)
        })
        .collect();
    let mut prev = vec![0.0f32; nb];
    let mut cur = vec![0.0f32; nb];
    let mut frame = vec![0.0f32; n];
    let frames = x.len() / HOP + 1;
    let mut env = Vec::with_capacity(frames);
    for j in 0..frames {
        let c = (j * HOP) as isize - (n / 2) as isize;
        for (i, f) in frame.iter_mut().enumerate() {
            let k = c + i as isize;
            *f = if k >= 0 && (k as usize) < x.len() { x[k as usize] * win[i] } else { 0.0 };
        }
        fft.forward(&frame, &mut spec);
        cur.iter_mut().for_each(|v| *v = 0.0);
        for (b, z) in spec.iter().enumerate() {
            if let Some(k) = band_of[b] {
                cur[k] += z.norm_sqr();
            }
        }
        let mut fl = 0.0;
        for k in 0..nb {
            // dB, with a floor (silence doesn't make flux out of nothing)
            let v = (10.0 * (cur[k] + 1e-10).log10()).max(-60.0);
            if j > 0 {
                fl += (v - prev[k]).max(0.0);
            }
            prev[k] = v;
        }
        env.push(fl);
    }
    let lo = env.iter().copied().fold(f32::MAX, f32::min);
    let hi = env.iter().copied().fold(0.0f32, f32::max);
    let span = (hi - lo).max(1e-9);
    env.iter_mut().for_each(|v| *v = (*v - lo) / span);
    env
}

/// Onset sample positions (librosa-style peak picking, then backtracked to the start).
fn onsets(x: &[f32], d: &Detect) -> Vec<usize> {
    let env = onset_strength(x);
    let delta = 0.02 + 0.2 * (1.0 - d.sensitivity);
    let wait = ((d.min_gap_ms / 1000.0) * SR as f32 / HOP as f32).round().max(1.0) as usize;
    let (pre_max, post_max, pre_avg, post_avg) = (5usize, 1usize, 17usize, 18usize);
    let mut out = Vec::new();
    let mut last: Option<usize> = None;
    for i in 1..env.len() {
        let a = i.saturating_sub(pre_max);
        let b = (i + post_max).min(env.len());
        if env[a..b].iter().any(|v| *v > env[i]) {
            continue;
        }
        let a = i.saturating_sub(pre_avg);
        let b = (i + post_avg).min(env.len());
        let mean = env[a..b].iter().sum::<f32>() / (b - a) as f32;
        if env[i] < mean + delta {
            continue;
        }
        if last.is_some_and(|l| i - l <= wait) {
            continue;
        }
        last = Some(i);
        // back to the low point before the rise
        let mut j = i;
        while j > 0 && env[j - 1] <= env[j] {
            j -= 1;
        }
        let o = (j * HOP).min(x.len());
        // then to the first sample at a tenth of the hit's peak (a crisp start): the peak is
        // near the picked frame, the start between the low point and there
        let top = ((i + 1) * HOP + SR as usize / 50).min(x.len());
        let pk = x[o..top].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let from = o.saturating_sub(2 * HOP);
        let start = (from..top).find(|k| x[*k].abs() >= 0.1 * pk).unwrap_or(o);
        if out.last().is_none_or(|p| start > *p) {
            out.push(start);
        }
    }
    out
}

/// Band shares, centroid and flatness of `seg` (one big FFT).
fn spectrum_shape(seg: &[f32]) -> ([f32; 5], f32, f32) {
    let n = seg.len().next_power_of_two().max(4096);
    let mut fft = Fft::new(n);
    let w = hann(seg.len());
    let mut buf = vec![0.0f32; n];
    for (i, s) in seg.iter().enumerate() {
        buf[i] = s * w[i];
    }
    let mut spec = vec![C32::new(0.0, 0.0); fft.bins()];
    fft.forward(&buf, &mut spec);
    let p: Vec<f64> = spec.iter().map(|z| z.norm_sqr() as f64).collect();
    let hz = |b: usize| b as f64 * SR as f64 / n as f64;
    let tot = p.iter().sum::<f64>() + 1e-12;
    let edges = [0.0, 120.0, 500.0, 2000.0, 6000.0, 1e9];
    let mut bands = [0.0f32; 5];
    let mut cen = 0.0;
    for (b, v) in p.iter().enumerate() {
        let f = hz(b);
        let k = edges.windows(2).position(|e| f >= e[0] && f < e[1]).unwrap_or(4);
        bands[k] += (*v / tot) as f32;
        cen += v * f;
    }
    let rest = &p[1..];
    let lg = rest.iter().map(|v| (v + 1e-12).ln()).sum::<f64>() / rest.len() as f64;
    let mean = rest.iter().sum::<f64>() / rest.len() as f64;
    (bands, (cen / tot) as f32, (lg.exp() / (mean + 1e-12)) as f32)
}

/// Median of `v` (reordered).
fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let m = v.len() / 2;
    *v.select_nth_unstable_by(m, f32::total_cmp).1
}

/// Percussive share of the energy (median-filter harmonic / percussive split, soft masks).
fn percussive(seg: &[f32]) -> f32 {
    let n = 1024;
    let hop = 512;
    let bins = 256; // up to ~11 kHz
    let k = 8;
    let win = hann(n);
    let mut fft = Fft::new(n);
    let mut spec = vec![C32::new(0.0, 0.0); fft.bins()];
    let mut frame = vec![0.0f32; n];
    let mut mag: Vec<Vec<f32>> = Vec::new();
    let mut s = 0usize;
    loop {
        for (i, f) in frame.iter_mut().enumerate() {
            *f = seg.get(s + i).copied().unwrap_or(0.0) * win[i];
        }
        fft.forward(&frame, &mut spec);
        mag.push(spec[1..=bins].iter().map(|z| z.norm()).collect());
        s += hop;
        if s + n / 2 >= seg.len() {
            break;
        }
    }
    let nf = mag.len();
    let mut tmp = Vec::with_capacity(2 * k + 1);
    let (mut eh, mut ep) = (0.0f64, 0.0f64);
    for f in 0..nf {
        for b in 0..bins {
            tmp.clear();
            tmp.extend((f.saturating_sub(k)..(f + k + 1).min(nf)).map(|g| mag[g][b]));
            let h = median(&mut tmp);
            tmp.clear();
            tmp.extend((b.saturating_sub(k)..(b + k + 1).min(bins)).map(|c| mag[f][c]));
            let p = median(&mut tmp);
            let (h2, p2) = ((h * h) as f64, (p * p) as f64);
            let den = h2 + p2;
            if den <= 0.0 {
                continue;
            }
            let m2 = (mag[f][b] * mag[f][b]) as f64;
            eh += m2 * (h2 / den).powi(2);
            ep += m2 * (p2 / den).powi(2);
        }
    }
    (ep / (eh + ep + 1e-12)) as f32
}

fn pitch_settings(d: &Detect, hop: usize) -> DetectSettings {
    DetectSettings { algo: d.algo, min_hz: d.min_hz, max_hz: d.max_hz, threshold: d.voicing, gate_db: d.floor_db, frame_size: 2048, hop }
}

fn hz_midi(h: f32) -> f32 {
    69.0 + 12.0 * (h / 440.0).log2()
}

fn percentile(v: &mut [f32], q: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f32::total_cmp);
    v[((v.len() - 1) as f32 * q).round() as usize]
}

/// The pitch of a hit (its first 1.2 s).
fn hit_pitch(seg: &[f32], d: &Detect) -> Option<Pitch> {
    let seg = &seg[..seg.len().min((1.2 * SR as f32) as usize)];
    let tr = analyze(seg, SR, &pitch_settings(d, 256));
    if tr.frames.is_empty() {
        return None;
    }
    let loud = tr.frames.iter().map(|f| f.rms).fold(0.0f32, f32::max);
    let ok: Vec<f32> = tr.frames.iter().filter(|f| f.rms > loud * 0.1).filter_map(|f| f.hz).map(hz_midi).collect();
    let voiced = ok.len() as f32 / tr.frames.len() as f32;
    if ok.len() < 4 {
        return None;
    }
    let mut m = ok.clone();
    let med = median(&mut m);
    // fold octave jumps onto the median
    let mut folded: Vec<f32> = ok.iter().map(|v| v - 12.0 * ((v - med) / 12.0).round()).collect();
    let midi = median(&mut folded.clone());
    let spread = (percentile(&mut folded, 0.9) - percentile(&mut folded, 0.1)) * 100.0;
    Some(Pitch { voiced, midi, spread })
}

/// Measure the sound at `x[o .. o + len]` (`e`: `envelope(x)`). None when it is too quiet or
/// too short.
fn describe(x: &[f32], e: &[f32], o: usize, len: usize, d: &Detect, held: Option<Pitch>) -> Option<Cand> {
    let sr = SR as f32;
    let len = len.min(x.len() - o);
    if len < (0.06 * sr) as usize {
        return None;
    }
    let seg_e = &e[o..o + len];
    let look = seg_e.len().min((0.3 * sr) as usize);
    let (pk_i, pk) = seg_e[..look].iter().enumerate().fold((0, 0.0f32), |a, (i, v)| if *v > a.1 { (i, *v) } else { a });
    if db(pk) < d.floor_db {
        return None;
    }
    let seg = &x[o..o + len];
    let pre = &x[o.saturating_sub((0.15 * sr) as usize)..o.saturating_sub((0.01 * sr) as usize)];
    let head = &seg[..seg.len().min(sr as usize)];
    let (bands, centroid, flat) = spectrum_shape(head);
    let perc = percussive(head);
    let d20 = seg_e[pk_i..].iter().position(|v| *v < pk * 0.1).unwrap_or(len - pk_i);
    let decay = 20.0 / (d20 as f32 / sr + 1e-3);
    let dur = len as f32 / sr;
    let pitch = held.or_else(|| if dur > 0.1 && perc < 0.85 { hit_pitch(seg, d) } else { None });
    Some(Cand {
        t: 0.0,
        dur,
        attack: pk_i as f32 / sr,
        peak_db: db(pk),
        clean: if pre.is_empty() { 40.0 } else { db(pk) - db(rms(pre) + 1e-6) },
        bands,
        centroid,
        flat,
        perc,
        decay,
        pitch,
        held: held.is_some(),
    })
}

/// Steady pitch runs in `x`: (start sample, length, pitch).
fn held_notes(x: &[f32], d: &Detect) -> Vec<(usize, usize, Pitch)> {
    let hop = 512;
    let tr = analyze(x, SR, &pitch_settings(d, hop));
    let m: Vec<Option<f32>> = tr.frames.iter().map(|f| f.hz.map(hz_midi)).collect();
    let tol = d.held_cents / 100.0;
    let min_frames = ((d.held_min * SR as f32) / hop as f32).ceil() as usize;
    let mut out = Vec::new();
    let mut i = 0;
    let mut tmp = Vec::new();
    while i < m.len() {
        let Some(first) = m[i] else {
            i += 1;
            continue;
        };
        let mut j = i;
        let mut run = vec![first];
        while j + 1 < m.len() {
            let Some(next) = m[j + 1] else { break };
            tmp.clear();
            tmp.extend_from_slice(&run[run.len().saturating_sub(32)..]);
            if (next - median(&mut tmp)).abs() >= tol {
                break;
            }
            run.push(next);
            j += 1;
        }
        if run.len() >= min_frames.max(2) {
            let mut v = run.clone();
            let midi = median(&mut v);
            let spread = (percentile(&mut v, 0.9) - percentile(&mut v, 0.1)) * 100.0;
            let start = tr.frames[i].pos.saturating_sub(hop / 2);
            out.push((start, run.len() * hop, Pitch { voiced: 1.0, midi, spread }));
        }
        i = j + 1;
    }
    out
}

/// Analyse one chunk: `x` starts at `off` seconds; only sounds starting in `own` (seconds)
/// are kept, so overlapping chunks don't report a sound twice.
pub fn scan_chunk(x: &[f32], off: f64, own: (f64, f64), d: &Detect) -> Vec<Cand> {
    let sr = SR as f64;
    let e = envelope(x);
    let owned = |o: usize| {
        let t = off + o as f64 / sr;
        t >= own.0 && t < own.1
    };
    let mut out = Vec::new();
    let tail = 10f32.powf(-d.tail_db / 20.0);
    let ons = onsets(x, d);
    for &o in &ons {
        if !owned(o) || o >= x.len() {
            continue;
        }
        let end = (o + (d.max_len as f64 * sr) as usize).min(x.len());
        let seg_e = &e[o..end];
        if seg_e.len() < (0.06 * sr) as usize {
            continue;
        }
        let look = seg_e.len().min((0.3 * sr) as usize);
        let (pk_i, pk) = seg_e[..look].iter().enumerate().fold((0, 0.0f32), |a, (i, v)| if *v > a.1 { (i, *v) } else { a });
        let act = pk_i + seg_e[pk_i..].iter().position(|v| *v < pk * tail).unwrap_or(seg_e.len() - pk_i);
        if let Some(mut c) = describe(x, &e, o, act, d, None) {
            c.t = off + o as f64 / sr;
            out.push(c);
        }
    }
    if d.held {
        for (o, len, p) in held_notes(x, d) {
            if !owned(o) {
                continue;
            }
            if let Some(mut c) = describe(x, &e, o, len, d, Some(p)) {
                c.t = off + o as f64 / sr;
                out.push(c);
            }
        }
    }
    out
}

/// Scan a whole buffer (mono, `SR`) in chunks of `chunk` seconds (tests).
#[cfg(test)]
pub fn scan_buffer(x: &[f32], d: &Detect, chunk: f64) -> Vec<Cand> {
    let sr = SR as f64;
    let total = x.len() as f64 / sr;
    let mut out = Vec::new();
    let mut k = 0;
    while (k as f64) * chunk < total {
        let own = (k as f64 * chunk, (k + 1) as f64 * chunk);
        let a = ((own.0 - 0.5).max(0.0) * sr) as usize;
        let b = (((own.1 + d.max_len as f64 + 1.0) * sr) as usize).min(x.len());
        out.extend(scan_chunk(&x[a..b], a as f64 / sr, own, d));
        k += 1;
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

// ---------------------------------------------------------------------------------- selection

/// 0 at `t - w`, 0.5 at `t`, 1 at `t + w`.
fn gt(x: f32, t: f32, w: f32) -> f32 {
    (0.5 + (x - t) / (2.0 * w)).clamp(0.0, 1.0)
}
fn lt(x: f32, t: f32, w: f32) -> f32 {
    (0.5 - (x - t) / (2.0 * w)).clamp(0.0, 1.0)
}
/// `gt` on a log scale (for flatness, which spans decades).
fn gt_log(x: f32, t: f32) -> f32 {
    gt(x.max(1e-9).ln(), t.ln(), 0.7)
}

/// How well `c` fits `role` (0..1, 0.5: meets every threshold) and its quality (for ranking).
pub fn fit(c: &Cand, role: Role, f: &Filter) -> (f32, f32) {
    let b = c.bands;
    let clean = 0.15 + 0.85 * ((c.clean - f.min_clean_db) / 24.0).clamp(0.0, 1.0);
    let dur = c.dur;
    let min = |v: &[f32]| v.iter().copied().fold(1.0f32, f32::min);
    if role == Role::Held || c.held {
        if role != Role::Held || !c.held {
            return (0.0, 0.0);
        }
    }
    let tonal = |c: &Cand| -> Option<(Pitch, f32)> {
        let p = c.pitch?;
        Some((p, min(&[gt(p.voiced, f.min_voiced, 0.15), lt(p.spread, f.max_spread, f.max_spread * 0.3)])))
    };
    let steady = |p: &Pitch| (1.0 - p.spread / 100.0).max(0.02);
    match role {
        Role::Kick => (min(&[gt(b[0] + b[1], 0.6, 0.1), lt(c.attack, 0.03, 0.015), gt(dur, 0.08, 0.03), lt(dur, 0.9, 0.2), gt(c.perc, 0.35, 0.1)]), clean * (b[0] + b[1]) * (1.0 - (dur - 0.35).abs()).max(0.05) * c.perc),
        Role::Snare => (min(&[gt(b[2] + b[3], 0.55, 0.1), lt(c.attack, 0.02, 0.01), gt(dur, 0.08, 0.03), lt(dur, 0.6, 0.15), gt_log(c.flat, 0.0015), gt(c.perc, 0.4, 0.1)]), clean * (b[2] + b[3]) * (c.flat * 400.0).min(1.0) * c.perc),
        Role::Clap => (min(&[gt(b[3] + b[4], 0.35, 0.1), lt(c.attack, 0.03, 0.015), gt(dur, 0.06, 0.02), lt(dur, 0.5, 0.15), gt_log(c.flat, 0.002)]), clean * (b[3] + b[4]) * (c.flat * 300.0).min(1.0) * c.perc),
        Role::Hat => (min(&[gt(b[4] + b[3], 0.55, 0.1), lt(dur, 0.3, 0.08), lt(c.attack, 0.02, 0.01)]), clean * (b[4] * 1.5 + b[3]) * (1.0 - dur * 2.0).max(0.05)),
        Role::Cymbal => (min(&[gt(b[3] + b[4], 0.45, 0.1), gt(dur, 0.45, 0.12), gt_log(c.flat, 0.002)]), clean * (b[3] + b[4]) * (dur / 1.5).min(1.0) * (c.flat * 300.0).min(1.0)),
        Role::Tom => (min(&[gt(b[1] + b[2], 0.55, 0.1), lt(c.attack, 0.03, 0.015), gt(dur, 0.12, 0.04), lt(dur, 0.8, 0.2), gt(c.perc, 0.3, 0.1)]), clean * (b[1] + b[2]) * c.perc * if c.pitch.is_some() { 1.2 } else { 0.8 }),
        Role::Impact => (min(&[gt(dur, 0.9, 0.2), gt(b[0] + b[1], 0.45, 0.1), lt(c.attack, 0.05, 0.025), gt(c.peak_db, -20.0, 5.0)]), clean * (b[0] + b[1]) * (dur / 2.0).min(1.0) * (1.0 + (c.peak_db + 20.0) / 20.0).max(0.05)),
        Role::Noise => (min(&[gt(dur, 1.0, 0.25), gt_log(c.flat, 0.004)]), (dur / 2.5).min(1.0) * (c.flat * 150.0).min(1.0) * (0.5 + 0.5 * clean)),
        Role::Bass => tonal(c).map(|(p, t)| (min(&[t, lt(p.midi, 52.0, 2.0), gt(dur, 0.2, 0.06)]), clean * p.voiced * steady(&p) * (dur / 0.6).min(1.0))).unwrap_or_default(),
        Role::Mid => tonal(c).map(|(p, t)| (min(&[t, gt(p.midi, 52.0, 2.0), lt(p.midi, 70.0, 2.0), gt(dur, 0.2, 0.06)]), clean * p.voiced * steady(&p) * (dur / 0.6).min(1.0) * (1.0 + b[3]))).unwrap_or_default(),
        Role::High => tonal(c).map(|(p, t)| (min(&[t, gt(p.midi, 70.0, 2.0), gt(dur, 0.15, 0.05)]), clean * p.voiced * steady(&p) * (dur / 0.5).min(1.0))).unwrap_or_default(),
        Role::Long => tonal(c).map(|(p, t)| (min(&[t, gt(dur, 0.7, 0.15), lt(p.spread, 60.0, 15.0)]), clean * p.voiced * (1.0 - p.spread / 70.0).max(0.02) * (dur / 1.5).min(1.0))).unwrap_or_default(),
        Role::Pluck => tonal(c).map(|(p, t)| (min(&[t, lt(c.attack, 0.02, 0.01), gt(c.perc, 0.25, 0.08), gt(dur, 0.15, 0.05)]), clean * p.voiced * steady(&p) * c.perc)).unwrap_or_default(),
        Role::Held => tonal(c).map(|(p, t)| (t, dur.min(2.0) / 2.0 * (1.0 - p.spread.min(60.0) / 80.0) * (1.0 - c.perc).powi(2) * (0.3 + 0.7 * clean))).unwrap_or_default(),
    }
}

/// The global filters (not the categories).
fn passes(c: &Cand, f: &Filter, tonal: bool) -> bool {
    if c.clean < f.min_clean_db || c.dur < f.min_len || c.dur > f.max_len {
        return false;
    }
    if tonal {
        let Some(p) = c.pitch else { return false };
        let k = p.midi.round();
        if k < f.key_lo as f32 || k > f.key_hi as f32 {
            return false;
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pick {
    /// Index into `Scan::cands`.
    pub cand: usize,
    pub role: Role,
    pub fit: f32,
    pub score: f32,
}

/// Whether `c` belongs in `role`: (fit, quality) when it does.
fn qualifies(c: &Cand, role: Role, f: &Filter) -> Option<(f32, f32)> {
    let o = f.role(role);
    if !o.on || !passes(c, f, role.tonal()) {
        return None;
    }
    let (fit, q) = fit(c, role, f);
    (fit > 0.0 && fit >= o.strict && q > 0.0).then_some((fit, q))
}

/// The category each candidate fits best (by how far it clears that category's strictness,
/// then by quality).
pub fn best_roles(cands: &[Cand], f: &Filter) -> Vec<Option<Role>> {
    cands
        .iter()
        .map(|c| {
            Role::ALL
                .iter()
                .filter_map(|&r| qualifies(c, r, f).map(|(fit, q)| (r, fit - f.role(r).strict, q)))
                .max_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)))
                .map(|x| x.0)
        })
        .collect()
}

/// The best sounds per category.
pub fn select(cands: &[Cand], f: &Filter) -> Vec<Pick> {
    let best = (!f.share).then(|| best_roles(cands, f));
    let mut out = Vec::new();
    let mut used: Vec<f64> = Vec::new();
    let near = |used: &[f64], t: f64| f.spacing > 0.0 && used.iter().any(|u| (u - t).abs() < f.spacing as f64);
    for role in Role::ALL {
        if !f.role(role).on {
            continue;
        }
        let mut pool: Vec<Pick> = cands
            .iter()
            .enumerate()
            .filter(|(i, _)| best.as_ref().is_none_or(|b| b[*i] == Some(role)))
            .filter_map(|(i, c)| qualifies(c, role, f).map(|(fit, q)| Pick { cand: i, role, fit, score: q * (0.5 + 0.5 * fit) }))
            .collect();
        pool.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut mine: Vec<f64> = Vec::new();
        let mut n = 0;
        for p in pool {
            let t = cands[p.cand].t;
            if near(&mine, t) || (!f.share && near(&used, t)) {
                continue;
            }
            mine.push(t);
            out.push(p);
            n += 1;
            if n >= f.per_role {
                break;
            }
        }
        used.extend(mine);
    }
    out
}

/// How many candidates fit each category (before the count per category and the spacing),
/// for the UI.
pub fn counts(cands: &[Cand], f: &Filter) -> Vec<usize> {
    let best = (!f.share).then(|| best_roles(cands, f));
    Role::ALL
        .iter()
        .map(|&r| cands.iter().enumerate().filter(|(i, c)| best.as_ref().map_or_else(|| qualifies(c, r, f).is_some(), |b| b[*i] == Some(r))).count())
        .collect()
}

/// Where to cut a candidate: (start, length) in seconds, with the pre-roll and tail.
pub fn region(c: &Cand, f: &Filter) -> (f64, f64) {
    let a = (c.t - f.pre_ms as f64 / 1000.0).max(0.0);
    (a, c.t - a + c.dur as f64 + f.tail_ms as f64 / 1000.0)
}

/// Short fades at both ends (in ms: `fade_in`, and `fade_out` over the tail) and an optional
/// normalise, applied to a cut.
pub fn finish_cut(buf: &mut crate::audio::AudioBuf, fade_in_ms: f32, fade_out_ms: f32, normalize: bool) {
    let sr = buf.sample_rate as f32;
    let n = buf.len();
    let fi = ((fade_in_ms / 1000.0 * sr) as usize).min(n);
    let fo = ((fade_out_ms / 1000.0 * sr) as usize).min(n);
    for ch in buf.channels.iter_mut() {
        for i in 0..fi {
            ch[i] *= i as f32 / fi as f32;
        }
        for i in 0..fo {
            ch[n - 1 - i] *= i as f32 / fo as f32;
        }
    }
    if normalize {
        let pk = buf.peak();
        if pk > 1e-6 {
            let g = 10f32.powf(-1.0 / 20.0) / pk;
            for ch in buf.channels.iter_mut() {
                ch.iter_mut().for_each(|s| *s *= g);
            }
        }
    }
}

// ---------------------------------------------------------------------------------- the scan job

pub struct ScanJob {
    /// 0..1000
    pub progress: Arc<AtomicU32>,
    pub phase: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    pub rx: Receiver<Result<Scan>>,
}

impl ScanJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn fraction(&self) -> f32 {
        self.progress.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

/// Scan `path` in the background (cached).
pub fn start(path: PathBuf, d: Detect, hear: Hear) -> ScanJob {
    start_with(path, d, hear, true)
}

fn start_with(path: PathBuf, mut d: Detect, hear: Hear, use_cache: bool) -> ScanJob {
    d.sanitize();
    let (tx, rx) = channel();
    let progress = Arc::new(AtomicU32::new(0));
    let phase = Arc::new(Mutex::new("Starting".to_string()));
    let cancel = Arc::new(AtomicBool::new(false));
    let job = ScanJob { progress: progress.clone(), phase: phase.clone(), cancel: cancel.clone(), rx };
    std::thread::spawn(move || {
        let r = run(&path, &d, hear, use_cache, &progress, &phase, &cancel);
        progress.store(1000, Ordering::Relaxed);
        let _ = tx.send(if cancel.load(Ordering::Relaxed) { Err(anyhow!("cancelled")) } else { r });
    });
    job
}

pub(crate) fn cache_file(path: &Path, d: &Detect, hear: Hear) -> Option<PathBuf> {
    use sha2::{Digest, Sha256};
    let meta = crate::platform::stat(path).ok()?;
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let canon = path.canonicalize().ok()?;
    let key = format!("{VERSION}|{}|{mtime}|{}|{}", canon.display(), meta.len(), serde_json::to_string(d).ok()?);
    // (as before for all of it: scans kept so far stay good)
    let key = if hear.is_plain() { key } else { format!("{key}|{}", serde_json::to_string(&hear).ok()?) };
    let h = Sha256::digest(key.as_bytes());
    let hex: String = h.iter().take(16).map(|b| format!("{b:02x}")).collect();
    let base = crate::platform::cache_base();
    Some(base.join("karvus").join("finder").join(format!("{hex}.json")))
}

fn run(path: &Path, d: &Detect, hear: Hear, use_cache: bool, progress: &AtomicU32, phase: &Mutex<String>, cancel: &AtomicBool) -> Result<Scan> {
    let cache = if use_cache { cache_file(path, d, hear) } else { None };
    if let Some(c) = cache.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<Cached>(&b).ok()).filter(|c| c.version == VERSION) {
        return Ok(Scan { path: path.to_path_buf(), duration: c.duration, has_video: c.has_video, detect: d.clone(), hear, cands: c.cands });
    }
    *phase.lock().unwrap() = "Reading the file".into();
    let info = crate::video::media::probe(path)?;
    if !info.has_audio {
        return Err(anyhow!("{} has no sound", path.display()));
    }
    let input = crate::video::media::local_input(path)?;
    let mut child = std::process::Command::new(crate::video::tool("ffmpeg"))
        .args(["-v", "error", "-nostdin"])
        .args(crate::video::media::LOCAL_ONLY)
        .arg("-i")
        .arg(&input)
        .args(hear.args(&info.tracks)?)
        .args(["-vn", "-ac", "1", "-ar", &SR.to_string(), "-f", "f32le", "-"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("running ffmpeg (is ffmpeg installed?)")?;
    let mut stdout = child.stdout.take().context("ffmpeg output")?;
    let mut stderr = child.stderr.take().context("ffmpeg errors")?;
    let err_text = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    // workers
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
    let (job_tx, job_rx) = sync_channel::<(Vec<f32>, f64, (f64, f64))>(threads);
    let job_rx = Arc::new(Mutex::new(job_rx));
    let (res_tx, res_rx) = channel::<Vec<Cand>>();
    let mut workers = Vec::new();
    for _ in 0..threads {
        let (rx, tx, d) = (job_rx.clone(), res_tx.clone(), d.clone());
        workers.push(std::thread::spawn(move || loop {
            let job = rx.lock().unwrap().recv();
            let Ok((x, off, own)) = job else { break };
            if tx.send(scan_chunk(&x, off, own, &d)).is_err() {
                break;
            }
        }));
    }
    drop(res_tx);
    *phase.lock().unwrap() = "Listening".into();
    let sr = SR as f64;
    let after = d.max_len as f64 + 1.0;
    let mut buf: Vec<f32> = Vec::new();
    let mut base = 0usize; // sample index of buf[0]
    let mut k = 0usize;
    let mut sent = 0usize;
    let mut bytes = vec![0u8; 1 << 16];
    let mut rest: Vec<u8> = Vec::new();
    let mut cands = Vec::new();
    let mut done = 0usize;
    let mut eof = false;
    let mut send = |buf: &mut Vec<f32>, base: &mut usize, k: &mut usize, end_all: Option<usize>| -> bool {
        // chunks that are complete (or everything left, at the end)
        loop {
            let own = (*k as f64 * CHUNK, (*k + 1) as f64 * CHUNK);
            let a = ((own.0 - 0.5).max(0.0) * sr) as usize;
            let b = ((own.1 + after) * sr) as usize;
            let have = *base + buf.len();
            let b = match end_all {
                Some(n) if a >= n => return true,
                Some(n) => b.min(n),
                None if have < b => return true,
                None => b,
            };
            let x = buf[a - *base..b - *base].to_vec();
            if job_tx.send((x, a as f64 / sr, own)).is_err() {
                return false;
            }
            sent += 1;
            *k += 1;
            // forget what no later chunk needs
            let keep = ((*k as f64 * CHUNK - 0.5).max(0.0) * sr) as usize;
            if keep > *base {
                buf.drain(..(keep - *base).min(buf.len()));
                *base = keep;
            }
        }
    };
    while !eof {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("cancelled"));
        }
        let n = stdout.read(&mut bytes)?;
        if n == 0 {
            eof = true;
        } else {
            rest.extend_from_slice(&bytes[..n]);
            let whole = rest.len() / 4 * 4;
            buf.extend(rest[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
            rest.drain(..whole);
        }
        let end_all = eof.then_some(base + buf.len());
        if !send(&mut buf, &mut base, &mut k, end_all) {
            break;
        }
        while let Ok(c) = res_rx.try_recv() {
            cands.extend(c);
            done += 1;
        }
        // progress: what the workers have finished
        let heard = (done as f64 * CHUNK).min(info.duration);
        if info.duration > 0.0 {
            progress.store(((heard / info.duration).min(1.0) * 990.0) as u32, Ordering::Relaxed);
            *phase.lock().unwrap() = format!("Listening: {} of {}", clock(heard), clock(info.duration));
        }
    }
    let total = base + buf.len();
    drop(send);
    drop(job_tx);
    while done < sent {
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("cancelled"));
        }
        match res_rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(c) => {
                cands.extend(c);
                done += 1;
                let heard = (done as f64 * CHUNK).min(info.duration);
                if info.duration > 0.0 {
                    progress.store(((heard / info.duration).min(1.0) * 990.0) as u32, Ordering::Relaxed);
                    *phase.lock().unwrap() = format!("Listening: {} of {}", clock(heard), clock(info.duration));
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    for w in workers {
        let _ = w.join();
    }
    let status = child.wait()?;
    if total == 0 {
        let e = err_text.join().unwrap_or_default();
        return Err(anyhow!("ffmpeg could not read the sound{}", if status.success() { String::new() } else { format!(": {}", e.trim()) }));
    }
    // ffmpeg starts its output at the first sound; times are from the start of the file
    let shift = info.audio_offset;
    cands.iter_mut().for_each(|c| c.t += shift);
    cands.sort_by(|a, b| a.t.total_cmp(&b.t));
    let duration = if info.duration > 0.0 { info.duration } else { total as f64 / sr };
    if let Some(p) = &cache {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let c = Cached { version: VERSION, duration, has_video: info.has_video, cands };
        if let Ok(b) = serde_json::to_vec(&c) {
            let _ = std::fs::write(p, b);
        }
        return Ok(Scan { path: path.to_path_buf(), duration, has_video: info.has_video, detect: d.clone(), hear, cands: c.cands });
    }
    Ok(Scan { path: path.to_path_buf(), duration, has_video: info.has_video, detect: d.clone(), hear, cands })
}

/// `h:mm:ss.s` (or `m:ss.s`).
pub fn clock(t: f64) -> String {
    let t = t.max(0.0);
    let h = (t / 3600.0) as u64;
    let m = ((t % 3600.0) / 60.0) as u64;
    let s = t % 60.0;
    if h > 0 {
        format!("{h}:{m:02}:{s:04.1}")
    } else {
        format!("{m}:{s:04.1}")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A test "film": a kick, a hat, a held tone, a plucked tone and a noise burst, on quiet
    /// background noise.
    pub(crate) fn film() -> (Vec<f32>, Vec<(f64, &'static str)>) {
        let sr = SR as f32;
        let n = (sr * 14.0) as usize;
        let mut seed = 1u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        };
        let mut x: Vec<f32> = (0..n).map(|_| 0.001 * rnd()).collect();
        let mut add = |at: f32, len: f32, f: &mut dyn FnMut(f32) -> f32| {
            let a = (at * sr) as usize;
            for i in 0..(len * sr) as usize {
                x[a + i] += f(i as f32 / sr);
            }
        };
        // kick: a thud (low-passed noise, quickly decaying) over a falling sine
        let (mut rk, mut l1, mut l2) = (5u32, 0.0f32, 0.0f32);
        add(1.0, 0.5, &mut |t| {
            rk = rk.wrapping_mul(1664525).wrapping_add(1013904223);
            l1 += 0.04 * (((rk >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) - l1);
            l2 += 0.04 * (l1 - l2);
            let env = (-t * 18.0).exp();
            env * (12.0 * l2 + 0.4 * (std::f32::consts::TAU * (50.0 * t + 100.0 * (1.0 - (-t * 40.0).exp()) / 40.0)).sin())
        });
        // hat: very short bright noise (a crude high-pass: differences)
        let mut prev = 0.0;
        let mut r2 = 7u32;
        add(3.0, 0.08, &mut |t| {
            r2 = r2.wrapping_mul(1664525).wrapping_add(1013904223);
            let v = (r2 >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
            let h = v - prev;
            prev = v;
            0.5 * h * (-t * 60.0).exp()
        });
        // held tone A4 for 1.2 s, soft attack
        add(5.0, 1.2, &mut |t| 0.3 * (t / 0.05).min(1.0) * ((1.2 - t) / 0.05).min(1.0) * ((std::f32::consts::TAU * 440.0 * t).sin() + 0.4 * (std::f32::consts::TAU * 880.0 * t).sin()));
        // pluck: D3, sharp attack, decaying harmonics
        add(8.0, 0.8, &mut |t| {
            let f0 = 146.83;
            0.6 * (-t * 5.0).exp() * (1..8).map(|h| (std::f32::consts::TAU * f0 * h as f32 * t).sin() * (-t * 3.0 * h as f32).exp() / h as f32).sum::<f32>()
        });
        // a long dull noise (wind, a crowd): low-passed noise
        let mut r3 = 99u32;
        let mut lp = 0.0f32;
        add(10.0, 2.0, &mut |t| {
            r3 = r3.wrapping_mul(1664525).wrapping_add(1013904223);
            lp += 0.08 * (((r3 >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) - lp);
            1.5 * (t / 0.01).min(1.0) * ((2.0 - t) / 0.3).min(1.0) * lp
        });
        (x, vec![(1.0, "kick"), (3.0, "hat"), (5.0, "held"), (8.0, "pluck"), (10.0, "noise")])
    }

    fn near(c: &[Cand], t: f64) -> Vec<&Cand> {
        c.iter().filter(|c| (c.t - t).abs() < 0.03).collect()
    }

    #[test]
    fn finds_and_sorts_sounds() {
        let (x, _) = film();
        let d = Detect::default();
        // 4 s chunks: several sounds sit across chunk edges, none may be found twice
        let cands = scan_buffer(&x, &d, 4.0);
        for t in [1.0, 3.0, 5.0, 8.0, 10.0] {
            let hits: Vec<_> = near(&cands, t).into_iter().filter(|c| !c.held).collect();
            assert_eq!(hits.len(), 1, "one hit at {t}: {:?}", near(&cands, t));
        }
        // the held tone and the pluck have their notes
        let held: Vec<_> = cands.iter().filter(|c| c.held).collect();
        let a4 = held.iter().find(|c| (c.t - 5.0).abs() < 0.1).expect("held A4");
        let p = a4.pitch.unwrap();
        assert!((p.midi - 69.0).abs() < 0.2 && p.spread < 20.0 && a4.dur > 0.9, "{a4:?}");
        let pl = near(&cands, 8.0).into_iter().find(|c| !c.held).unwrap();
        assert!((pl.pitch.unwrap().midi - 50.0).abs() < 0.3, "{pl:?}");

        let f = Filter::default();
        let picks = select(&cands, &f);
        let role_at = |t: f64| picks.iter().filter(|p| (cands[p.cand].t - t).abs() < 0.1).map(|p| p.role).collect::<Vec<_>>();
        assert_eq!(role_at(1.0), vec![Role::Kick], "{picks:?}");
        assert_eq!(role_at(3.0), vec![Role::Hat]);
        // the soft held tone is a long note (the held-note scan found it too, but a hit wins)
        assert_eq!(role_at(5.0), vec![Role::Long]);
        assert!(matches!(role_at(8.0).as_slice(), [Role::Bass | Role::Pluck]), "{:?}", role_at(8.0));
        assert_eq!(role_at(10.0), vec![Role::Noise]);

        // (each sound in every category it fits) stricter categories find less, looser at
        // least as much
        let f = Filter { share: true, ..f };
        let mut strict = f.clone();
        strict.roles.iter_mut().for_each(|r| r.strict = 0.99);
        let mut loose = f.clone();
        loose.roles.iter_mut().for_each(|r| r.strict = 0.05);
        let n = |f: &Filter| counts(&cands, f).iter().sum::<usize>();
        assert!(n(&strict) < n(&f) && n(&f) <= n(&loose), "{} {} {}", n(&strict), n(&f), n(&loose));
        let mut no_kick = f.clone();
        no_kick.role_mut(Role::Kick).on = false;
        assert!(select(&cands, &no_kick).iter().all(|p| p.role != Role::Kick));
        // the key range removes the A4
        let mut low = f.clone();
        low.key_hi = 60;
        let lp = select(&cands, &low);
        assert!(lp.iter().filter(|p| p.role.tonal()).all(|p| cands[p.cand].pitch.unwrap().midi.round() <= 60.0), "{lp:?}");
        assert!(lp.iter().all(|p| (cands[p.cand].t - 5.0).abs() > 0.1 || !p.role.tonal()));
        // cleanness: nothing is 80 dB above its background
        let mut clean = f.clone();
        clean.min_clean_db = 80.0;
        assert!(select(&cands, &clean).is_empty());
    }

    /// The real scan (ffmpeg, 60 s chunks, worker threads) finds what the in-memory one does.
    #[test]
    fn streamed_scan_matches() {
        let (one, _) = film();
        let x: Vec<f32> = (0..9).flat_map(|_| one.iter().copied()).collect(); // 126 s
        let dir = std::env::temp_dir().join(format!("karvus_finder_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("film.wav");
        let buf = crate::audio::AudioBuf { channels: vec![x.clone()], sample_rate: SR };
        crate::audio::save_wav(&wav, &buf, crate::audio::WavFormat::Float32, &Default::default()).unwrap();
        let d = Detect::default();
        let job = start_with(wav.clone(), d.clone(), Default::default(), false);
        let scan = job.rx.recv_timeout(std::time::Duration::from_secs(120)).unwrap().unwrap();
        let mem = scan_buffer(&x, &d, CHUNK);
        assert!((scan.duration - 126.0).abs() < 0.1 && !scan.has_video);
        assert_eq!(scan.cands.len(), mem.len());
        for (a, b) in scan.cands.iter().zip(&mem) {
            assert!((a.t - b.t).abs() < 1e-6 && a.held == b.held, "{a:?} {b:?}");
        }
        // 9 copies of each sound, each found once
        assert_eq!(scan.cands.iter().filter(|c| !c.held && ((c.t - 3.0) / 14.0).fract().abs() < 0.01).count(), 9);
        // a cut is the sound with its pre-roll and tail
        let c = scan.cands.iter().find(|c| (c.t - 31.0).abs() < 0.05).unwrap();
        let (a, len) = region(c, &Filter::default());
        let cut = crate::video::media::extract_audio_range(&wav, a, len, Default::default()).unwrap();
        assert!(((cut.len() as f64 / 48_000.0) - len).abs() < 0.01, "{} {len}", cut.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sensitivity_and_floor() {
        let (x, _) = film();
        let base = scan_buffer(&x, &Detect { held: false, ..Default::default() }, 60.0).len();
        let deaf = scan_buffer(&x, &Detect { held: false, floor_db: -6.0, ..Default::default() }, 60.0).len();
        assert!(deaf < base, "{deaf} < {base}");
        let d = Detect { sensitivity: 2.0, floor_db: f32::NAN, ..Default::default() };
        let mut s = d.clone();
        s.sanitize();
        assert_eq!((s.sensitivity, s.floor_db), (1.0, -50.0));
    }

    #[test]
    fn cut_fades() {
        let mut b = crate::audio::AudioBuf { channels: vec![vec![1.0; 1000]], sample_rate: 1000 };
        finish_cut(&mut b, 10.0, 100.0, true);
        let c = &b.channels[0];
        assert!(c[0] == 0.0 && c[999] == 0.0 && (c[500] - 10f32.powf(-0.05)).abs() < 1e-4);
        let f = Filter::default();
        let cand = Cand { t: 0.005, dur: 0.5, attack: 0.0, peak_db: 0.0, clean: 30.0, bands: [0.0; 5], centroid: 0.0, flat: 0.0, perc: 0.0, decay: 0.0, pitch: None, held: false };
        let (a, len) = region(&cand, &f);
        assert!(a == 0.0 && (len - (0.005 + 0.5 + 0.06)).abs() < 1e-9);
    }
}
