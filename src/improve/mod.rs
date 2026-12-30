//! Improve: makes a raw sound (cut from a show, a recording) better by itself. It is measured
//! (`measure`), its type told, and every step set from how it differs from what is usual for that
//! type (`targets`) or from a sound of one's own choice. All of it are plain values that can be
//! changed: those a person changed (`Settings::own`) stay, the others follow the sound.

pub mod measure;
pub mod search;
pub mod studio;
mod targets;
#[cfg(test)]
pub mod tests;

use crate::audio::AudioBuf;
use crate::dsp::clean;
use crate::dsp::effects::{biquad, biquad_coeffs, lin, log, ParamDesc, PK};
use crate::dsp::fft::{Fft, C32};
use crate::dsp::shape::{istft, saturate, stft, suppress_resonances, ResonanceParams};
use measure::{at_time, band_hz, db, envelope, gain, split, Report, Shape, BANDS, TIMES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Bands a balance is drawn with.
pub const BANDS_SHOWN: usize = BANDS;
/// Longer sounds are refused: this is for samples.
pub const MAX_SECS: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Kick,
    Snare,
    Clap,
    Hat,
    Cymbal,
    Perc,
    Voice,
    Noise,
}

impl Kind {
    pub const ALL: [Kind; 8] = [Kind::Kick, Kind::Snare, Kind::Clap, Kind::Hat, Kind::Cymbal, Kind::Perc, Kind::Voice, Kind::Noise];
    pub fn label(self) -> &'static str {
        match self {
            Kind::Kick => "Kick",
            Kind::Snare => "Snare",
            Kind::Clap => "Clap",
            Kind::Hat => "Hat",
            Kind::Cymbal => "Cymbal",
            Kind::Perc => "Percussion",
            Kind::Voice => "Voice / note",
            Kind::Noise => "Noise / effect",
        }
    }
    pub fn is_drum(self) -> bool {
        !matches!(self, Kind::Voice | Kind::Noise)
    }
    pub fn usual(self) -> &'static Shape {
        &targets::KNOWN[self as usize].shape
    }
    /// The type a sound most likely is.
    pub fn guess(r: &Report) -> Kind {
        let score = |k: Kind| {
            let t = &targets::KNOWN[k as usize];
            let far: f32 = (0..measure::FEATURES).map(|i| (((r.features[i] - t.mean[i]) / t.spread[i]).powi(2) * 0.5).min(4.5) + t.spread[i].ln()).sum();
            // a steady pitch well above a drum's body is a voice or a note
            let sung = if r.main_hz > 170.0 { ((r.voiced - 0.5) * 14.0).max(0.0) } else { 0.0 };
            match k {
                Kind::Voice => sung - far,
                Kind::Perc => 1.0 - far,
                _ => -far,
            }
        };
        Kind::ALL.into_iter().max_by(|a, b| score(*a).total_cmp(&score(*b))).unwrap_or(Kind::Perc)
    }
}

// ------------------------------------------------------------------ settings

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Trim,
    Denoise,
    Rumble,
    Harsh,
    Tone,
    Shape,
    Punch,
    Warmth,
    Level,
}

impl Step {
    /// In the order they are done.
    pub const ALL: [Step; 9] = [Step::Trim, Step::Denoise, Step::Rumble, Step::Harsh, Step::Tone, Step::Shape, Step::Punch, Step::Warmth, Step::Level];
    pub fn name(self) -> &'static str {
        match self {
            Step::Trim => "Trim",
            Step::Denoise => "Denoise",
            Step::Rumble => "Rumble cut",
            Step::Harsh => "Harshness",
            Step::Tone => "Tone",
            Step::Shape => "Shape",
            Step::Punch => "Punch",
            Step::Warmth => "Warmth",
            Step::Level => "Level",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Step::Trim => "Start right at the sound and end where it has faded",
            Step::Denoise => "Take the steady background out (room tone, hiss, hum, whines): it is learned from the quietest moments of the sound",
            Step::Rumble => "Cut the lows this kind of sound has no use for",
            Step::Harsh => "Hold down ringing and piercing spots above 1.5 kHz",
            Step::Tone => "Move the balance of lows, mids and highs toward what is usual for the type, or toward your reference",
            Step::Shape => "Move how the lows, mids and highs rise and fade toward the usual, or toward your reference",
            Step::Punch => "Make the start of each hit louder",
            Step::Warmth => "Soft saturation: fuller, and small peaks are rounded off",
            Step::Level => "How loud the result is",
        }
    }
    /// Its switch, its main control, and its finer ones.
    pub fn params(self) -> (usize, usize, &'static [usize]) {
        match self {
            Step::Trim => (TRIM, END, &[START, FADE]),
            Step::Denoise => (DENOISE, DENOISE_AMT, &[DENOISE_DEPTH, NOTES]),
            Step::Rumble => (RUMBLE, RUMBLE_HZ, &[]),
            Step::Harsh => (HARSH, HARSH_AMT, &[HARSH_SHARP]),
            Step::Tone => (TONE, TONE_AMT, &[TONE_BOOST, TONE_CUT]),
            Step::Shape => (SHAPE, SHAPE_AMT, &[SHAPE_LEN]),
            Step::Punch => (PUNCH, PUNCH_DB, &[PUNCH_MS]),
            Step::Warmth => (WARMTH, WARMTH_AMT, &[]),
            Step::Level => (LEVEL, LEVEL_DB, &[PUSH]),
        }
    }
}

macro_rules! params {
    ($($c:ident $id:literal $d:expr;)*) => {
        params!(@n 0usize; $($c)*);
        /// Saved name and control of each value.
        pub static PARAMS: &[(&str, ParamDesc)] = &[$(($id, $d)),*];
    };
    (@n $n:expr; $c:ident $($rest:ident)*) => { pub const $c: usize = $n; params!(@n $n + 1; $($rest)*); };
    (@n $n:expr;) => { pub const COUNT: usize = $n; };
}

const fn switch(name: &'static str) -> ParamDesc {
    ParamDesc { name, min: 0.0, max: 1.0, default: 0.0, kind: PK::Toggle }
}

// (the names are saved in presets and used over MCP: keep them)
params! {
    TRIM "trim" switch("Trim");
    START "start_ms" lin("Start", 0.0, 60_000.0, 0.0, "ms");
    END "end_ms" lin("End", 1.0, 60_000.0, 60_000.0, "ms");
    FADE "fade_ms" log("Fade out", 0.0, 2000.0, 5.0, "ms");
    DENOISE "denoise" switch("Denoise");
    DENOISE_AMT "denoise_amount" lin("Amount", 0.0, 100.0, 0.0, "%");
    DENOISE_DEPTH "denoise_depth_db" lin("At most", 3.0, 40.0, 18.0, "dB");
    NOTES "between_notes" lin("Follow the pitch", 0.0, 100.0, 0.0, "%");
    RUMBLE "rumble" switch("Rumble cut");
    RUMBLE_HZ "rumble_hz" log("Below", 20.0, 1000.0, 30.0, "Hz");
    HARSH "harsh" switch("Harshness");
    HARSH_AMT "harsh_amount" lin("Amount", 0.0, 100.0, 0.0, "%");
    HARSH_SHARP "harsh_sharpness" lin("Sharpness", 0.0, 100.0, 70.0, "%");
    TONE "tone" switch("Tone");
    TONE_AMT "tone_amount" lin("Amount", 0.0, 100.0, 0.0, "%");
    TONE_BOOST "tone_boost_db" lin("Most boost", 0.0, 24.0, 9.0, "dB");
    TONE_CUT "tone_cut_db" lin("Most cut", 0.0, 36.0, 15.0, "dB");
    SHAPE "shape" switch("Shape");
    SHAPE_AMT "shape_amount" lin("Amount", 0.0, 100.0, 0.0, "%");
    SHAPE_LEN "shape_length" log("Length", 20.0, 500.0, 100.0, "%");
    PUNCH "punch" switch("Punch");
    PUNCH_DB "punch_db" lin("Attack", -12.0, 18.0, 0.0, "dB");
    PUNCH_MS "punch_ms" log("Over", 2.0, 150.0, 20.0, "ms");
    WARMTH "warmth" switch("Warmth");
    WARMTH_AMT "warmth_amount" lin("Amount", 0.0, 100.0, 0.0, "%");
    LEVEL "level" switch("Level");
    LEVEL_DB "level_db" lin("Peak", -24.0, 0.0, -1.0, "dB");
    PUSH "push_db" lin("Push (limiter)", 0.0, 18.0, 0.0, "dB");
}

pub type Values = [f32; COUNT];
/// What belongs to one sound: not part of a preset.
pub const OF_THE_SOUND: [usize; 3] = [START, END, FADE];

pub fn param(id: &str) -> Option<usize> {
    PARAMS.iter().position(|p| p.0 == id)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None`: told from the sound.
    pub kind: Option<Kind>,
    /// How far the automatic values go, 0..100 %.
    pub amount: f32,
    /// Values set by hand (or by a search), by name.
    pub own: BTreeMap<String, f32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { kind: None, amount: 70.0, own: BTreeMap::new() }
    }
}

impl Settings {
    pub fn set(&mut self, i: usize, v: f32) {
        let (id, d) = &PARAMS[i];
        if v.is_finite() {
            self.own.insert(id.to_string(), v.clamp(d.min, d.max));
        }
    }
    pub fn is_own(&self, i: usize) -> bool {
        self.own.contains_key(PARAMS[i].0)
    }
    /// Presets come from files: only known names, in range.
    pub fn sanitize(&mut self) {
        self.amount = if self.amount.is_finite() { self.amount.clamp(0.0, 100.0) } else { 70.0 };
        for (k, v) in std::mem::take(&mut self.own) {
            if let Some(i) = param(&k) {
                self.set(i, v);
            }
        }
    }
}

/// The values a sound gets, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub kind: Kind,
    pub values: Values,
    /// The automatic ones, before what was set by hand.
    pub auto: Values,
    /// For each of `Step::ALL`.
    pub why: [String; 9],
}

impl Plan {
    pub fn on(&self, i: usize) -> bool {
        self.values[i] > 0.5
    }
}

fn ramp(x: f32, a: f32, b: f32) -> f32 {
    ((x - a) / (b - a)).clamp(0.0, 1.0)
}

/// Sets everything: from the measurements, then what is set by hand. `reference`: a sound to go
/// toward instead of what is usual for the type.
pub fn plan(r: &Report, s: &Settings, reference: Option<&Shape>) -> Plan {
    let kind = s.kind.unwrap_or_else(|| Kind::guess(r));
    let to = reference.unwrap_or(kind.usual());
    let drum = kind.is_drum();
    let a = s.amount.clamp(0.0, 100.0) / 70.0;
    let mut v: Values = std::array::from_fn(|i| PARAMS[i].1.default);
    let ms = |n: usize| n as f32 * 1000.0 / r.sr as f32;
    let c = &r.shape.curve;

    // trim
    let (from, to_end) = if drum { r.hit } else { r.all };
    let start = (ms(from) - if drum { 0.5 } else { 3.0 }).max(0.0);
    let end = ms(to_end).max(start + 2.0);
    let left = ms(r.len) - end;
    (v[START], v[END]) = (start, end);
    // still sounding (or noisy) at the end: a longer fade
    v[FADE] = if r.noisy || left < 2.0 { ((end - start) * 0.12).clamp(5.0, 80.0) } else { ((end - start) * 0.05).clamp(3.0, 30.0) };
    v[TRIM] = (start > 1.0 || left > 5.0) as u8 as f32;
    let why_trim = match (start > 1.0, left > 5.0) {
        (true, true) => format!("the sound starts {start:.0} ms in and ends {left:.0} ms early"),
        (true, false) => format!("the sound starts {start:.0} ms in"),
        (false, true) => format!("{left:.0} ms of nothing at the end"),
        _ => "starts and ends cleanly".into(),
    };

    // background
    let loud = if r.noisy { ramp(r.floor_db, -62.0, -30.0) } else { 0.0 };
    v[DENOISE_AMT] = (loud * 75.0 * a).min(100.0).round();
    v[DENOISE_DEPTH] = (12.0 + 10.0 * loud).round();
    if kind == Kind::Noise {
        // the noise is the sound
        v[DENOISE_AMT] *= 0.4;
        v[DENOISE_DEPTH] = 9.0;
    }
    let sung = kind == Kind::Voice && r.voiced > 0.6 && r.hz.is_some();
    v[NOTES] = if sung { (30.0 * a).min(60.0).round() } else { 0.0 };
    v[DENOISE] = (v[DENOISE_AMT] >= 5.0 || v[NOTES] >= 5.0) as u8 as f32;
    let mut why_noise = if r.noisy { format!("steady background {:.0} dB under the sound", -r.floor_db) } else { "no steady background found".to_string() };
    if sung {
        why_noise += "; keeps what follows the pitch";
    }

    // rumble: under what the type needs, never into the sound's own body
    let hz = match kind {
        Kind::Kick => 28.0,
        Kind::Snare => 90.0,
        Kind::Clap => 150.0,
        Kind::Hat => 300.0,
        Kind::Cymbal => 200.0,
        Kind::Perc => 70.0,
        Kind::Voice => r.hz_low.map_or(80.0, |h| (h * 0.75).clamp(40.0, 250.0)),
        Kind::Noise => 30.0,
    };
    let hz: f32 = if drum && kind != Kind::Kick { hz.min((r.main_hz * 0.6).max(30.0)) } else { hz };
    let below = |c: &[f32; BANDS]| 10.0 * ((0..BANDS).filter(|i| band_hz(*i) < hz).map(|i| 10f32.powf(c[i] / 10.0)).sum::<f32>() + 1e-9).log10();
    let (mine, usual) = (below(c), below(&to.curve));
    v[RUMBLE_HZ] = hz.round();
    v[RUMBLE] = (mine > usual + 4.0 && mine > -45.0 && a > 0.0) as u8 as f32;
    let why_rumble = if v[RUMBLE] > 0.5 { format!("{:.0} dB more under {hz:.0} Hz than usual", mine - usual) } else { format!("no more under {hz:.0} Hz than usual") };

    // harsh spots
    let most = if matches!(kind, Kind::Hat | Kind::Cymbal | Kind::Noise) { 15.0 } else { 35.0 };
    let heard = ramp(c[20..=27].iter().fold(-90.0f32, |m, x| m.max(*x)), -35.0, -15.0);
    v[HARSH_AMT] = (ramp(r.harsh.0, 6.0, 16.0) * heard * most * a).min(100.0).round();
    v[HARSH] = (v[HARSH_AMT] >= 4.0) as u8 as f32;
    let why_harsh = if r.harsh.0 > 6.0 { format!("a peak near {:.1} kHz, {:.0} dB out", r.harsh.1 / 1000.0, r.harsh.0) } else { "nothing sticks out".into() };

    // tone and shape
    let low = if v[RUMBLE] > 0.5 { hz } else { 0.0 };
    let g = tone_gains(c, to, 1.0, 40.0, 40.0, low, reference.is_some());
    let audible: Vec<f32> = (0..BANDS).filter(|i| band_hz(*i) >= low.max(40.0) && c[*i].max(to.curve[*i]) > -35.0).map(|i| g[i]).collect();
    let off = (audible.iter().map(|g| g * g).sum::<f32>() / audible.len().max(1) as f32).sqrt();
    let most = match kind {
        _ if reference.is_some() => 60.0,
        Kind::Voice => 20.0,
        Kind::Noise => 0.0,
        _ => 50.0,
    };
    v[TONE_AMT] = (ramp(off, 3.0, 9.0) * most * a).min(100.0).round();
    v[TONE] = (v[TONE_AMT] >= 4.0) as u8 as f32;
    if kind == Kind::Voice && reference.is_none() {
        (v[TONE_BOOST], v[TONE_CUT]) = (6.0, 8.0);
    }
    let what = if reference.is_some() { "your reference" } else { "usual" };
    let tilt = |r: std::ops::Range<usize>| g[r.clone()].iter().sum::<f32>() / r.len() as f32;
    let (lo, hi) = (tilt(5..12), tilt(22..28));
    let why_tone = if off < 3.0 {
        format!("already close to {what}")
    } else if (lo - hi).abs() < 4.0 {
        format!("{off:.0} dB from {what}")
    } else {
        format!("{} than {what} ({off:.0} dB off)", if hi > lo { "duller" } else { "thinner" })
    };
    v[SHAPE_LEN] = (r.shape.d20 / to.d20.max(1.0) * 100.0).clamp(60.0, 250.0).round();
    let far = env_distance(&r.shape, to, v[SHAPE_LEN] / 100.0);
    if drum || (reference.is_some() && kind != Kind::Voice) {
        v[SHAPE_AMT] = (ramp(far, 5.0, 13.0) * 30.0 * a * a).min(100.0).round();
    }
    v[SHAPE] = (v[SHAPE_AMT] >= 4.0) as u8 as f32;
    let why_shape = if !drum { "a voice or an effect keeps its own".into() } else if v[SHAPE] > 0.5 { format!("fades {far:.0} dB differently from {what}") } else { format!("already close to {what}") };

    // punch
    let late = (to.snap - r.shape.snap).max(0.0);
    let soft = (to.crest - r.shape.crest).max(0.0);
    if drum {
        v[PUNCH_DB] = ((late * 0.45 + soft * 0.4) * a).min(9.0 * a.max(0.3));
        v[PUNCH_DB] = (v[PUNCH_DB] * 2.0).round() / 2.0;
        v[PUNCH_MS] = if matches!(kind, Kind::Hat | Kind::Clap) { 10.0 } else { 20.0 };
    }
    v[PUNCH] = (v[PUNCH_DB] >= 0.5) as u8 as f32;
    let why_punch = if !drum { "not for voices and effects".into() } else if late > 2.0 { format!("the first 10 ms are {:.0} dB under the loudest moment", -r.shape.snap) } else if soft > 1.0 { format!("the hit stands out {soft:.0} dB less than usual") } else { "hits hard already".into() };

    // warmth and level
    let dull = ramp(hi - lo, 4.0, 14.0);
    v[WARMTH_AMT] = if r.clipped || kind == Kind::Noise { 0.0 } else { ((if drum { 8.0 + 12.0 * dull } else { 6.0 }) * a * ramp(off, 2.0, 8.0)).min(60.0).round() };
    v[WARMTH] = (v[WARMTH_AMT] >= 3.0) as u8 as f32;
    let why_warmth = if r.clipped { "already distorted" } else if v[WARMTH] > 0.5 { "a little body" } else { "not needed" }.to_string();
    v[PUSH] = if drum { ((r.shape.crest - to.crest - 3.0).clamp(0.0, 6.0) * 0.7 * a * 2.0).round() / 2.0 } else { 0.0 };
    // every step before it changes the level too
    let changed = [DENOISE, RUMBLE, HARSH, TONE, SHAPE, PUNCH, WARMTH].iter().any(|i| v[*i] > 0.5 || s.own.get(PARAMS[*i].0).is_some_and(|x| *x > 0.5));
    v[LEVEL] = ((r.peak_db + 1.0).abs() > 0.5 && a > 0.0 || v[PUSH] > 0.0 || changed) as u8 as f32;
    let why_level = if v[PUSH] > 0.0 { format!("peaks at {:.1} dB, but thin under the peak", r.peak_db) } else { format!("peaks at {:.1} dB", r.peak_db) };

    let auto = v;
    for (k, x) in &s.own {
        if let Some(i) = param(k).filter(|_| x.is_finite()) {
            v[i] = x.clamp(PARAMS[i].1.min, PARAMS[i].1.max);
        }
    }
    Plan { kind, values: v, auto, why: [why_trim, why_noise, why_rumble, why_harsh, why_tone, why_shape, why_punch, why_warmth, why_level] }
}

/// How far two sounds' envelopes are apart where either is heard, dB.
fn env_distance(a: &Shape, b: &Shape, len: f32) -> f32 {
    let (mut sum, mut n) = (0.0, 0.0f32);
    for (x, y) in a.env.iter().zip(&b.env) {
        for (i, t) in TIMES.iter().enumerate() {
            let (p, q) = (x[i].max(-40.0), at_time(y, t / len.max(0.05)).max(-40.0));
            if p.max(q) > -35.0 {
                sum += (p - q).powi(2);
                n += 1.0;
            }
        }
    }
    (sum / n.max(1.0)).sqrt()
}

// ------------------------------------------------------------------ steps

/// The part of the input that is kept.
pub fn cut(p: &Plan, len: usize, sr: u32) -> (usize, usize) {
    if !p.on(TRIM) {
        return (0, len);
    }
    let at = |ms: f32| ((ms as f64 * 0.001 * sr as f64).round() as usize).min(len);
    let s = at(p.values[START]).min(len.saturating_sub(64));
    (s, at(p.values[END]).max(s + 64).min(len))
}

fn each(buf: &AudioBuf, f: impl Fn(&[f32]) -> Vec<f32>) -> AudioBuf {
    buf.map_channels(|_, c| f(c))
}

/// Takes out what the quietest moments of the whole sound have in every frequency.
fn denoise(buf: &AudioBuf, amount: f32, depth: f32, hop: usize) -> AudioBuf {
    let n = hop * 4;
    let mono = stft(&buf.mono(), n, hop);
    let power: Vec<f32> = mono.iter().map(|f| f.iter().map(|c| c.norm_sqr()).sum()).collect();
    let top = power.iter().fold(0.0f32, |m, v| m.max(*v));
    let mut order: Vec<usize> = (0..mono.len()).filter(|i| power[*i] > top * 1e-9).collect();
    order.sort_by(|a, b| power[*a].total_cmp(&power[*b]));
    order.truncate((order.len() / 7).max(4));
    if order.len() < 4 || top <= 0.0 {
        return buf.clone();
    }
    let bins = n / 2 + 1;
    let mid = order.len() / 2;
    let mut col = Vec::new();
    let noise: Vec<f32> = (0..bins)
        .map(|b| {
            col.clear();
            col.extend(order.iter().map(|f| mono[*f][b].norm()));
            *col.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1
        })
        .collect();
    let (over, least) = (1.0 + 1.8 * amount, gain(-depth * amount.sqrt()));
    let raw: Vec<Vec<f32>> = mono.iter().map(|f| f.iter().zip(&noise).map(|(c, n)| (1.0 - over * n / c.norm().max(1e-12)).max(least)).collect()).collect();
    // evened out with its neighbours, or single bins would twitter
    let g: Vec<Vec<f32>> = (0..raw.len())
        .map(|t| {
            let rows = &raw[t.saturating_sub(1)..(t + 2).min(raw.len())];
            (0..bins)
                .map(|b| {
                    let (lo, hi) = (b.saturating_sub(1), (b + 2).min(bins));
                    rows.iter().map(|r| r[lo..hi].iter().sum::<f32>()).sum::<f32>() / (rows.len() * (hi - lo)) as f32
                })
                .collect()
        })
        .collect();
    each(buf, |c| {
        let mut f = stft(c, n, hop);
        for (s, g) in f.iter_mut().zip(&g) {
            s.iter_mut().zip(g).for_each(|(c, g)| *c *= *g);
        }
        istft(&mut f, n, hop, c.len())
    })
}

/// What to change in each band to get from `c` to `to`: only the balance, not the level.
fn tone_gains(c: &[f32; BANDS], to: &Shape, amount: f32, boost: f32, cut: f32, low: f32, close: bool) -> [f32; BANDS] {
    let top = c.iter().fold(-90.0f32, |m, v| m.max(*v));
    let raw: [f32; BANDS] = std::array::from_fn(|i| to.curve[i].max(-60.0) - c[i].max(-60.0));
    let weight = |i: usize| if band_hz(i) < low.max(60.0) { 0.0 } else { gain(to.curve[i].max(c[i]).max(-60.0) * 0.5) };
    let (sum, w) = (0..BANDS).fold((0.0, 1e-6), |(s, w), i| (s + raw[i] * weight(i), w + weight(i)));
    // against the usual curve only broad differences count; a reference is followed closer
    let reach = if close { 1isize } else { 3 };
    std::array::from_fn(|i| {
        let (mut s, mut n) = (0.0, 0.0);
        for k in -reach..=reach {
            let j = i as isize + k;
            if (0..BANDS as isize).contains(&j) {
                let w = (reach + 1 - k.abs()) as f32;
                s += raw[j as usize] * w;
                n += w;
            }
        }
        let g = (s / n - sum / w) * amount;
        // nothing there to bring out, and no rumble back in
        let most = if band_hz(i) < low { 0.0 } else if c[i] < top - 55.0 { boost.min(6.0) } else { boost };
        g.clamp(-cut, most)
    })
}

/// Runs `gains` (per band, dB) over the sound: minimum phase, so nothing rings before a hit.
fn equalize(buf: &AudioBuf, gains: &[f32; BANDS]) -> AudioBuf {
    let n = 8192;
    let sr = buf.sample_rate as f32;
    let mut fft = Fft::new(n);
    let mut spec: Vec<C32> = (0..fft.bins())
        .map(|b| {
            let pos = ((b as f32 * sr / n as f32).max(1.0) / 20.0).log2() * 3.0;
            let i = pos.clamp(0.0, (BANDS - 1) as f32);
            let (j, u) = (i as usize, i.fract());
            let d = gains[j] + (gains[(j + 1).min(BANDS - 1)] - gains[j]) * u;
            C32::new(gain(d).ln(), 0.0)
        })
        .collect();
    let mut t = vec![0.0f32; n];
    fft.inverse(&mut spec, &mut t);
    t[1..n / 2].iter_mut().for_each(|v| *v *= 2.0);
    t[n / 2 + 1..].fill(0.0);
    fft.forward(&t, &mut spec);
    spec.iter_mut().for_each(|c| *c = C32::from_polar(c.re.exp(), c.im));
    fft.inverse(&mut spec, &mut t);
    let half = n / 2;
    for i in 0..half / 2 {
        t[half / 2 + i] *= 1.0 - i as f32 / (half / 2) as f32;
    }
    let ir = &t[..half];
    let size = (buf.len() + half).next_power_of_two();
    let mut f = Fft::new(size);
    let mut pad = vec![0.0f32; size];
    pad[..half].copy_from_slice(ir);
    let mut h = vec![C32::new(0.0, 0.0); f.bins()];
    f.forward(&pad, &mut h);
    buf.map_channels(|_, c| {
        pad.fill(0.0);
        pad[..c.len()].copy_from_slice(c);
        let mut s = vec![C32::new(0.0, 0.0); h.len()];
        f.forward(&pad, &mut s);
        s.iter_mut().zip(&h).for_each(|(a, b)| *a *= *b);
        f.inverse(&mut s, &mut pad);
        pad[..c.len()].to_vec()
    })
}

/// Pulls the envelopes of the lows, mids and highs toward the target's.
fn reshape(buf: &AudioBuf, on: usize, to: &Shape, amount: f32, len: f32) -> AudioBuf {
    let sr = buf.sample_rate;
    let mono = split(&buf.mono(), sr);
    let gains: Vec<Vec<f32>> = mono
        .iter()
        .zip(&to.env)
        .map(|(part, target)| {
            let e = envelope(part, sr, 5.0);
            let top = e[on.min(e.len())..].iter().fold(1e-9f32, |m, v| m.max(*v));
            let mut y = 1.0f32;
            // (the gain moves over about 2 ms)
            let k = 1.0 - (-1.0 / (0.002 * sr as f32)).exp();
            let mut g: Vec<f32> = e
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    if i < on {
                        return 1.0;
                    }
                    let ms = (i - on) as f32 * 1000.0 / sr as f32 / len.max(0.05);
                    let have = db(*v / top);
                    let most = if have < -45.0 { 0.0 } else { 15.0 };
                    gain(((at_time(target, ms) - have.max(measure::BOTTOM)) * amount).clamp(-36.0, most))
                })
                .collect();
            if let Some(f) = g.get(on) {
                y = *f;
            }
            for v in g[on.min(e.len())..].iter_mut() {
                y += (*v - y) * k;
                *v = y;
            }
            g
        })
        .collect();
    each(buf, |c| {
        let parts = split(c, sr);
        (0..c.len()).map(|i| (0..3).map(|b| parts[b][i] * gains[b][i]).sum()).collect()
    })
}

/// Louder (or softer) attacks: the first one for certain, and every other the sound has.
fn punch(buf: &AudioBuf, on: usize, d: f32, ms: f32) -> AudioBuf {
    let sr = buf.sample_rate as f32;
    let mono = buf.mono();
    let top = mono.iter().fold(1e-9f32, |m, s| m.max(s.abs()));
    let coef = |ms: f32| 1.0 - (-1.0 / (ms * 0.001 * sr)).exp();
    let (up, slow, down) = (coef(0.3), coef(ms.max(2.0)), coef(ms.max(2.0) * 2.0));
    let (mut fast, mut lag) = (0.0f32, 0.0f32);
    let n = ms * 0.001 * sr;
    let g: Vec<f32> = mono
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let x = s.abs();
            fast += (x - fast) * if x > fast { up } else { down };
            lag += (fast - lag) * if fast > lag { slow } else { down };
            let rise = if fast > top * 0.05 { ramp(db(fast / lag.max(1e-9)), 3.0, 15.0) } else { 0.0 };
            let first = if i >= on && (i - on) as f32 <= n { (1.0 - (i - on) as f32 / n).sqrt() } else { 0.0 };
            // nothing at the very start: no click
            let open = if i < on { 0.0 } else { ((i - on) as f32 / (0.0003 * sr)).min(1.0) };
            gain(d * rise.max(first) * open)
        })
        .collect();
    each(buf, |c| c.iter().zip(&g).map(|(s, g)| s * g).collect())
}

/// `push` dB louder with the peaks held at where they were.
fn limit(buf: &AudioBuf, push: f32) -> AudioBuf {
    let ceil = buf.peak();
    if ceil <= 0.0 {
        return buf.clone();
    }
    let k = gain(push);
    let look = (buf.sample_rate as usize / 700).max(2);
    let need: Vec<f32> = (0..buf.len()).map(|i| buf.channels.iter().fold(1.0f32, |m, c| m.min(ceil / (c[i].abs() * k).max(1e-9)))).collect();
    // the least within reach, eased over the same reach
    let mut low = vec![1.0f32; need.len()];
    let mut q = std::collections::VecDeque::new();
    for i in 0..need.len() + look {
        if i < need.len() {
            while q.back().is_some_and(|j: &usize| need[*j] >= need[i]) {
                q.pop_back();
            }
            q.push_back(i);
        }
        if i >= look {
            while q.front().is_some_and(|j| *j + 2 * look < i) {
                q.pop_front();
            }
            low[i - look] = q.front().map_or(1.0, |j| need[*j]);
        }
    }
    let mut sum = Vec::with_capacity(low.len() + 1);
    sum.push(0.0f64);
    for v in &low {
        sum.push(sum[sum.len() - 1] + *v as f64);
    }
    let g: Vec<f32> = (0..low.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(look), (i + look + 1).min(low.len()));
            ((sum[b] - sum[a]) / (b - a) as f64) as f32 * k
        })
        .collect();
    each(buf, |c| c.iter().zip(&g).map(|(s, g)| (s * g).clamp(-ceil, ceil)).collect())
}

/// Background, rumble and the cut: the steps before the sound is formed.
pub fn clean_up(input: &AudioBuf, p: &Plan) -> AudioBuf {
    let v = &p.values;
    let sr = input.sample_rate;
    let mut b = each(input, |c| {
        let c: Vec<f32> = c.iter().map(|s| if s.is_finite() { s.clamp(-100.0, 100.0) } else { 0.0 }).collect();
        let dc = c.iter().map(|s| *s as f64).sum::<f64>() / c.len().max(1) as f64;
        // (a short sound's own swing isn't an offset)
        if dc.abs() < 0.002 || c.len() < sr as usize / 4 { c } else { c.iter().map(|s| s - dc as f32).collect() }
    });
    if p.on(DENOISE) && v[DENOISE_AMT] > 0.0 {
        b = denoise(&b, v[DENOISE_AMT] / 100.0, v[DENOISE_DEPTH], if p.kind.is_drum() { 256 } else { 512 });
    }
    if p.on(DENOISE) && v[NOTES] > 0.0 {
        let mono = b.mono();
        let top = envelope(&mono, sr, 5.0).into_iter().fold(0.0f32, f32::max);
        b = clean::cleanliness(&b, &measure::pitch(&mono, sr, top), v[NOTES]);
    }
    if p.on(RUMBLE) {
        // two in a row: 24 dB per octave, and nothing before the hit
        let f = v[RUMBLE_HZ].min(sr as f32 * 0.45);
        b = each(&b, |c| {
            let mut c = c.to_vec();
            for q in [0.5412, 1.3066] {
                biquad(&mut c, biquad_coeffs(1, f, q, 0.0, sr as f32));
            }
            c
        });
    }
    let (s, e) = cut(p, b.len(), sr);
    let mut b = b.slice(s, e);
    if p.on(TRIM) {
        let n = b.len();
        let fade = ((v[FADE] * 0.001 * sr as f32) as usize).min(n);
        let open = if s > 0 { (sr as usize / 3000).min(n / 4) } else { 0 };
        for c in b.channels.iter_mut() {
            for i in 0..open {
                c[i] *= i as f32 / open as f32;
            }
            for i in 0..fade {
                c[n - 1 - i] *= (i as f32 / fade as f32).powf(1.5);
            }
        }
    }
    b
}

/// The steps that form the sound. `on`: where the hit is in it.
pub fn form(b: &AudioBuf, p: &Plan, on: usize, reference: Option<&Shape>) -> AudioBuf {
    let v = &p.values;
    let sr = b.sample_rate;
    let to = reference.unwrap_or(p.kind.usual());
    let mut b = b.clone();
    let on = on.min(b.len().saturating_sub(1));
    if b.len() < 64 || b.peak() < 1e-6 {
        return b;
    }
    if p.on(HARSH) && v[HARSH_AMT] > 0.0 {
        let a = v[HARSH_AMT] / 100.0;
        let high = each(&b, |c| clean::filtfilt_highpass(c, sr, 1500.0));
        let r = ResonanceParams { depth: a, sharpness: v[HARSH_SHARP] / 100.0, selectivity: 4.0 * (1.0 - a), attack_ms: 4.0, release_ms: 60.0, mix: 1.0, delta: false, delta_gain_db: 0.0, sensitivity: Vec::new() };
        let less = suppress_resonances(&high, &r);
        b = b.map_channels(|i, c| c.iter().zip(&high.channels[i]).zip(&less.channels[i]).map(|((x, h), l)| x - h + l).collect());
    }
    if p.on(TONE) && v[TONE_AMT] > 0.0 {
        let low = if p.on(RUMBLE) { v[RUMBLE_HZ] } else { 0.0 };
        let c = measure::curve_of(&b.mono()[on..], sr);
        b = equalize(&b, &tone_gains(&c, to, v[TONE_AMT] / 100.0, v[TONE_BOOST], v[TONE_CUT], low, reference.is_some()));
    }
    if p.on(SHAPE) && v[SHAPE_AMT] > 0.0 {
        b = reshape(&b, on, to, v[SHAPE_AMT] / 100.0, v[SHAPE_LEN] / 100.0);
    }
    if p.on(PUNCH) && v[PUNCH_DB].abs() > 0.05 {
        b = punch(&b, on, v[PUNCH_DB], v[PUNCH_MS]);
    }
    if p.on(WARMTH) && v[WARMTH_AMT] > 0.0 {
        let w = v[WARMTH_AMT] / 100.0;
        let pk = b.peak().max(1e-9);
        let n = each(&b, |c| c.iter().map(|s| s / pk).collect());
        let drive = w * 0.35;
        let n = saturate(&n, 0, drive, -db((1.0 + drive * 20.0).tanh()), (0.3 + w).min(1.0), 4);
        b = each(&n, |c| c.iter().map(|s| s * pk).collect());
    }
    if p.on(LEVEL) {
        if v[PUSH] > 0.0 {
            b = limit(&b, v[PUSH]);
        }
        clean::normalize(&mut b, v[LEVEL_DB]);
    }
    for s in b.channels.iter_mut().flatten() {
        *s = if s.is_finite() { *s } else { 0.0 };
    }
    b
}

/// Where the hit is in what `clean_up` leaves.
pub fn onset(r: &Report, p: &Plan) -> usize {
    let at = if p.kind.is_drum() { r.hit.0 } else { r.all.0 };
    at.saturating_sub(cut(p, r.len, r.sr).0)
}

pub fn render(input: &AudioBuf, r: &Report, p: &Plan, reference: Option<&Shape>) -> AudioBuf {
    form(&clean_up(input, p), p, onset(r, p), reference)
}

/// Measure, set and render in one go (command line, MCP).
pub fn improve(input: &AudioBuf, s: &Settings, reference: Option<&Shape>) -> Result<(AudioBuf, Report, Plan), String> {
    let r = check(input).and_then(|_| measure::measure(input).ok_or_else(|| "There is nothing to hear in this sound.".into()))?;
    let p = plan(&r, s, reference);
    Ok((render(input, &r, &p, reference), r, p))
}

pub fn check(b: &AudioBuf) -> Result<(), String> {
    if b.is_empty() {
        return Err("Open a sound first.".into());
    }
    if b.duration_secs() > MAX_SECS {
        return Err(format!("Select a part of up to {MAX_SECS:.0} seconds: this is for samples."));
    }
    Ok(())
}

/// The shape of a sound to go toward.
pub fn reference(b: &AudioBuf) -> Option<Shape> {
    check(b).ok()?;
    let r = measure::measure(b)?;
    let on = if Kind::guess(&r).is_drum() { r.hit.0 } else { r.all.0 };
    Some(measure::shape_of(&b.mono()[on.min(b.len() - 64)..], b.sample_rate))
}

/// How far a sound is from a target: its balance, how it rises and fades, and its attack.
pub fn distance(a: &Shape, to: &Shape) -> f32 {
    let tone = {
        let g = tone_gains(&a.curve, to, 1.0, 40.0, 40.0, 0.0, true);
        let w: Vec<f32> = (0..BANDS).map(|i| gain(a.curve[i].max(to.curve[i]).max(-60.0) * 0.7)).collect();
        (g.iter().zip(&w).map(|(g, w)| g * g * w).sum::<f32>() / w.iter().sum::<f32>().max(1e-6)).sqrt()
    };
    tone + 0.6 * env_distance(a, to, 1.0) + 0.15 * (a.crest - to.crest).abs() + 0.15 * (a.snap - to.snap).abs()
}
