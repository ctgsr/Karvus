//! The sampler instrument. Every key can be pitched with any of the pitch algorithms
//! (resample/varispeed, stretch+resample with any stretch algorithm incl. WSOLA and
//! Rubber Band, PSOLA, spectral with formant control, frequency shift, Rubber Band).
//!
//! Non-realtime algorithms are rendered per key on background threads (`renderpool`) and cached. Until a
//! key is ready it stays silent (or, if asked, previews with realtime resampling, which
//! ignores the pitch algorithm). Offline renders (export) wait for every key.

use super::automation::SParam;
use super::voicemod::{self, Edge, Scratch, Syllable, Vibrato};
use super::voicing::{stretch_step, Chance, Channels, GlideMode, GlideShape, Lead, ModEnv, NoteWarp, SampleStretch, StretchMode, Taps, Unison, MAX_UNISON, MOST_FM, MOST_SYNC};
use crate::audio::AudioBuf;
use crate::dsp::live;
use crate::dsp::notes::midi_to_hz;
use crate::dsp::pitch::{rb_opts, shift_constant, PitchAlgo, PitchParams};
use crate::dsp::resample::{read, read2, resample_speed, Interp};
use crate::dsp::stretch::{stretch, StretchAlgo};
use crate::dsp::tune::{Correction, OctaveMode, Target, TuneSettings};
use crate::plugins::{MidiEvent, Touch};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use super::renderpool::{Pool, Rank, Work};
use crate::dsp::memo::{buf_bytes, Key, Memo};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

/// What a key that isn't rendered yet plays (non-resample algorithms only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unrendered {
    /// Nothing, so you never hear the wrong pitch engine.
    #[default]
    Silent,
    /// Plain resampling until the render is ready.
    Resample,
}

/// The sampler's filter (per voice, after the sample is read).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FilterMode {
    #[default]
    LowPass,
    HighPass,
    BandPass,
    Notch,
}

impl FilterMode {
    pub const ALL: [FilterMode; 4] = [FilterMode::LowPass, FilterMode::HighPass, FilterMode::BandPass, FilterMode::Notch];
    pub fn label(self) -> &'static str {
        match self {
            FilterMode::LowPass => "Low pass",
            FilterMode::HighPass => "High pass",
            FilterMode::BandPass => "Band pass",
            FilterMode::Notch => "Notch",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SamplerFilter {
    pub on: bool,
    pub mode: FilterMode,
    pub cutoff_hz: f64,
    /// 0..1 (1 = close to self-oscillation).
    pub reso: f64,
    /// Twice as steep (24 dB per octave).
    pub steep: bool,
    /// The cutoff follows the keys: 1 = octave for octave (from middle C).
    pub keytrack: f64,
    /// Octaves the cutoff falls for the softest notes.
    pub vel_oct: f64,
}

impl Default for SamplerFilter {
    fn default() -> Self {
        Self { on: false, mode: FilterMode::LowPass, cutoff_hz: 20000.0, reso: 0.0, steep: false, keytrack: 0.0, vel_oct: 0.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoopMode {
    Off,
    Forward,
    PingPong,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SamplerSettings {
    /// MIDI note (with fraction = cents) at which the sample plays unshifted.
    pub root: f64,
    pub transpose: i32,
    pub fine_cents: f64,
    /// Off = every key plays the sample at its root pitch (drum one-shots).
    pub keytrack: bool,
    pub pitch: PitchParams,
    /// Autotune the sample flat onto the root before mapping it to keys.
    pub flatten: bool,
    pub flatten_strength: f64,
    pub flatten_retune_ms: f64,
    pub flatten_keep_vibrato: f64,
    /// Region of the sample, 0..1.
    pub start: f64,
    pub end: f64,
    pub reverse: bool,
    pub loop_mode: LoopMode,
    /// Loop points, 0..1 of the region.
    pub loop_start: f64,
    pub loop_end: f64,
    /// Ignore note-off: always play to the end (classic YTPMV hits).
    pub one_shot: bool,
    /// A new note cuts off older voices (stutter-friendly).
    pub cut_itself: bool,
    pub mono: bool,
    pub glide_ms: f64,
    pub max_voices: usize,
    pub attack_ms: f64,
    pub decay_ms: f64,
    pub sustain: f64,
    pub release_ms: f64,
    /// Short fade at voice start/cut to avoid clicks.
    pub declick_ms: f64,
    pub volume_db: f64,
    pub pan: f64,
    /// 0 = velocity ignored, 1 = full velocity range.
    pub vel_sens: f64,
    /// Realtime interpolation (resample mode and fallback).
    pub interp: Interp,
    /// What unrendered keys play while their render is being made.
    #[serde(default)]
    pub unrendered: Unrendered,
    /// Parts of the sample notes can pick (as fractions of the whole sample).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub syllables: Vec<Syllable>,
    /// Vinyl-style vibrato on every voice.
    #[serde(default)]
    pub vibrato: Vibrato,
    /// Scratch curve: each voice's playback rate over its note's time.
    #[serde(default)]
    pub scratch: Scratch,
    /// Per-voice filter (a playback setting: automatable without re-rendering).
    #[serde(default)]
    pub filter: SamplerFilter,
    /// How the sample is flattened, and clean-up before it is mapped to keys.
    #[serde(default)]
    pub prep: Prep,
    /// Making the sample longer or shorter at the same pitch.
    #[serde(default)]
    pub stretch: SampleStretch,
    /// Which notes glide (`glide_ms` long).
    #[serde(default = "GlideMode::old")]
    pub glide_mode: GlideMode,
    #[serde(default)]
    pub glide_shape: GlideShape,
    /// Mono: an overlapping note carries on through the sample instead of starting it again.
    #[serde(default)]
    pub legato: bool,
    /// Full level kept between attack and decay.
    #[serde(default)]
    pub hold_ms: f64,
    #[serde(default)]
    pub pitch_env: ModEnv,
    #[serde(default)]
    pub filter_env: ModEnv,
    #[serde(default)]
    pub unison: Unison,
    #[serde(default)]
    pub chance: Chance,
    /// Saturation, 0..1.
    #[serde(default)]
    pub drive: f64,
    /// Forward loops: the end fades into what comes before the start, over this share of the
    /// loop (0..0.5).
    #[serde(default)]
    pub loop_fade: f64,
    /// Letting go of the key leaves the loop and plays on to the end.
    #[serde(default)]
    pub loop_exit: bool,
    /// Fades at the ends of the region, as shares of it.
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    #[serde(default)]
    pub channels: Channels,
    /// FM, ring modulation and distortion on each note.
    #[serde(default)]
    pub warp: NoteWarp,
    /// Each held note starts the sample again once per wave of its pitch.
    #[serde(default)]
    pub osc: super::pulse::Osc,
}

/// Preparation of the sample before it is mapped to keys (with `flatten`): which engine
/// flattens it, and the sample editor's clean-up (low cut, cleanliness, harmonic limiter,
/// normalize), which runs even without flattening.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prep {
    /// 0: autotune with the pitch shifter; 1..=4: the vocoder engines (hard, soft, vocal
    /// tract, harmonic + noise).
    pub engine: u8,
    /// Vocoder: formant shift (cents).
    pub formant_cents: f64,
    /// Vocoder: breathiness kept (0..2, 1 = as it was).
    pub breath: f64,
    pub cleanup: crate::dsp::clean::Cleanup,
}

impl Prep {
    pub const ENGINES: [&str; 5] = ["Autotune (pitch shifter)", "Vocoder: hard", "Vocoder: soft", "Vocoder: vocal tract", "Vocoder: harmonic + noise"];
}

impl Default for SamplerSettings {
    fn default() -> Self {
        Self {
            root: 60.0,
            transpose: 0,
            fine_cents: 0.0,
            keytrack: true,
            pitch: PitchParams { algo: PitchAlgo::Resample, ..Default::default() },
            flatten: false,
            flatten_strength: 1.0,
            flatten_retune_ms: 20.0,
            flatten_keep_vibrato: 0.0,
            start: 0.0,
            end: 1.0,
            reverse: false,
            loop_mode: LoopMode::Off,
            loop_start: 0.0,
            loop_end: 1.0,
            one_shot: false,
            cut_itself: false,
            mono: false,
            glide_ms: 60.0,
            max_voices: 32,
            attack_ms: 0.0,
            decay_ms: 0.0,
            sustain: 1.0,
            release_ms: 40.0,
            declick_ms: 2.0,
            volume_db: 0.0,
            pan: 0.0,
            vel_sens: 0.6,
            // Resample mode plays with the pitch settings' interpolation (`sync_interp`)
            interp: PitchParams::default().interp,
            unrendered: Unrendered::Silent,
            syllables: Vec::new(),
            vibrato: Vibrato::default(),
            scratch: Scratch::default(),
            filter: SamplerFilter::default(),
            prep: Prep::default(),
            stretch: SampleStretch::default(),
            glide_mode: GlideMode::Off,
            glide_shape: GlideShape::Smooth,
            legato: false,
            hold_ms: 0.0,
            pitch_env: ModEnv::default(),
            filter_env: ModEnv { amount: 3.0, ..Default::default() },
            unison: Unison::default(),
            chance: Chance::default(),
            drive: 0.0,
            loop_fade: 0.0,
            loop_exit: false,
            fade_in: 0.0,
            fade_out: 0.0,
            channels: Channels::Stereo,
            warp: NoteWarp::default(),
            osc: Default::default(),
        }
    }
}

fn sane01(v: f64) -> f64 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

impl SamplerSettings {
    /// The loop crossfade as a share of the loop.
    fn fade_share(&self) -> f64 {
        if self.loop_fade.is_finite() { self.loop_fade.clamp(0.0, 0.5) } else { 0.0 }
    }

    /// Preparing the source takes a while (flatten / clean-up): it's done in the background.
    pub fn slow_prep(&self) -> bool {
        self.flatten || self.prep.cleanup.active() || self.stretch.fixed().is_some() || self.live().is_some()
    }

    /// Fields that follow others: in Resample mode, live playback uses the interpolation picked
    /// in the pitch settings; and what old files leave open.
    pub fn sync_interp(&mut self) {
        if self.pitch.algo == PitchAlgo::Resample {
            self.interp = self.pitch.interp;
        }
        // (values from a file or someone else that couldn't be played)
        self.volume_db = if self.volume_db.is_finite() { self.volume_db.clamp(-200.0, 36.0) } else { 0.0 };
        self.vel_sens = if self.vel_sens.is_finite() { self.vel_sens.clamp(0.0, 1.0) } else { 0.0 };
        // before glide had a switch, it worked in mono with resampled keys only
        if self.glide_mode == GlideMode::Old {
            self.glide_mode = if self.mono && self.pitch.algo == PitchAlgo::Resample { GlideMode::Sounding } else { GlideMode::Off };
        }
    }

    /// Settings that change the prepared source (trim/reverse/flatten) or per-key renders.
    pub fn render_key(&self) -> String {
        if self.live().is_some() && (self.pitch.formant_shift != 0.0 || self.stretch.mode != StretchMode::Off) {
            // (both change while it plays)
            let mut s = self.clone();
            (s.pitch.formant_shift, s.stretch) = (0.0, SampleStretch::default());
            return s.render_key();
        }
        format!(
            "{:?}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.pitch, self.root, self.transpose, self.fine_cents, self.keytrack, self.flatten, self.flatten_strength,
            self.flatten_retune_ms, self.flatten_keep_vibrato, self.start, self.end
        ) + &format!("|{}|{:?}|{}|{}|{:?}", self.reverse, self.prep, self.fade_in, self.fade_out, self.channels)
            + &match self.stretch.mode {
                StretchMode::Off => String::new(),
                StretchMode::Amount => format!("|x{}|{:?}", self.stretch.amount, self.stretch.engine),
                m => format!("|{m:?}|{:?}", self.stretch.engine),
            }
    }

    /// Frequency ratio for a key.
    pub fn ratio(&self, key: u8) -> f64 {
        if !self.keytrack {
            return 2f64.powf((self.transpose as f64 + self.fine_cents / 100.0) / 12.0);
        }
        2f64.powf((key as f64 + self.transpose as f64 + self.fine_cents / 100.0 - self.root) / 12.0)
    }

    /// Syllable `syl` (1-based; 0 = all) as 0..1 of the prepared source (trimmed to the
    /// region, reversed with it).
    pub fn syllable_span(&self, syl: u8) -> (f64, f64) {
        let Some(s) = (syl as usize).checked_sub(1).and_then(|i| self.syllables.get(i)) else { return (0.0, 1.0) };
        let (a, b) = (self.start.min(self.end), self.start.max(self.end));
        let w = (b - a).max(1e-9);
        let f = |x: f64| ((x - a) / w).clamp(0.0, 1.0);
        let (lo, hi) = (f(s.start.min(s.end)), f(s.start.max(s.end)));
        if self.reverse { (1.0 - hi, 1.0 - lo) } else { (lo, hi) }
    }

    /// Does this algorithm need offline per-key rendering?
    pub fn needs_render(&self) -> bool {
        self.live().is_none() && (self.pitch.algo != PitchAlgo::Resample || self.stretch.per_note())
    }

    /// The engine that pitches and stretches while the notes play.
    pub fn live(&self) -> Option<live::Engine> {
        self.pitch.algo.live()
    }
}

/// Prepare the sample: trim, reverse, optionally flatten onto the root pitch, stretch, fade.
pub fn prepare_source(sample: &AudioBuf, s: &SamplerSettings) -> AudioBuf {
    if s.live().is_some() {
        // the engine stretches and shapes the throat itself; only flattening needs another
        let mut s = s.clone();
        s.pitch = PitchParams { algo: PitchAlgo::RubberBand, preserve_formants: true, detect: s.pitch.detect.clone(), ..Default::default() };
        s.stretch = SampleStretch::default();
        return prepare_source(sample, &s);
    }
    // (kept, so going back to a setting, or changing what comes after, doesn't start over)
    static TUNED: Memo<AudioBuf> = Memo::new(64 << 20);
    let mut buf = if s.flatten || s.prep.cleanup.active() {
        let what = format!(
            "{:?}|{}|{}|{}|{}|{}|{:?}|{}|{}|{}|{:?}",
            s.pitch, s.root, s.flatten, s.flatten_strength, s.flatten_retune_ms, s.flatten_keep_vibrato, s.prep, s.start, s.end, s.reverse, s.channels
        );
        (*TUNED.get(Key::new("tuned").text(&what).buf(sample), buf_bytes, || tuned_source(sample, s))).clone()
    } else {
        tuned_source(sample, s)
    };
    if let Some(f) = s.stretch.fixed() {
        // (a long sample is not made endless)
        let most = (240.0 / buf.duration_secs().max(1e-6)).max(1.0);
        buf = stretch(&buf, f.min(most), &s.stretch.engine);
    }
    let n = buf.len();
    let share = |x: f64| if x.is_finite() { (x.clamp(0.0, 1.0) * n as f64) as usize } else { 0 };
    let (a, b) = (share(s.fade_in), share(s.fade_out));
    if a + b > 0 {
        for c in buf.channels.iter_mut() {
            for (i, v) in c.iter_mut().take(a).enumerate() {
                *v *= i as f32 / a as f32;
            }
            for (i, v) in c.iter_mut().rev().take(b).enumerate() {
                *v *= i as f32 / b as f32;
            }
        }
    }
    buf
}

fn tuned_source(sample: &AudioBuf, s: &SamplerSettings) -> AudioBuf {
    let n = sample.len();
    let a = ((s.start.clamp(0.0, 1.0)) * n as f64) as usize;
    let b = ((s.end.clamp(0.0, 1.0)) * n as f64) as usize;
    let (a, b) = (a.min(b), b.max(a));
    let mut buf = sample.slice(a, b.max(a + 1).min(n));
    s.channels.apply(&mut buf);
    if s.reverse {
        for c in buf.channels.iter_mut() {
            c.reverse();
        }
    }
    if s.flatten && buf.len() > 2048 {
        let vocoder = s.prep.engine.clamp(0, 4) as usize;
        let ts = TuneSettings {
            target: Target::Hz(midi_to_hz(s.root, 440.0)),
            octave_mode: OctaveMode::Closest,
            correction: if vocoder > 0 { Correction::Vocoder } else { Correction::Flatten },
            vocoder: crate::dsp::world::Settings {
                engine: crate::dsp::world::Engine::ALL[vocoder.max(1) - 1],
                formant_cents: s.prep.formant_cents,
                breath: if s.prep.breath > 0.0 { s.prep.breath } else { 1.0 },
                amount: s.flatten_strength,
                retune_ms: s.flatten_retune_ms,
                vibrato: s.flatten_keep_vibrato,
                ..Default::default()
            },
            cleanup: s.prep.cleanup.clone(),
            strength: s.flatten_strength,
            retune_ms: s.flatten_retune_ms,
            keep_vibrato: s.flatten_keep_vibrato,
            pitch: PitchParams { algo: if s.pitch.algo == PitchAlgo::Resample { PitchAlgo::Spectral } else { s.pitch.algo }, ..s.pitch.clone() },
            detect: s.pitch.detect.clone(),
            ..Default::default()
        };
        let an = ts.analyze(&buf);
        if an.source_hz.is_some() {
            return ts.apply(&buf, &an).0;
        }
    }
    if s.prep.cleanup.active() && buf.len() > 2048 {
        buf = s.prep.cleanup.apply(&buf);
    }
    buf
}

/// A render: its key, and how much longer than the source it is (`stretch_step`; 0: not
/// stretched).
type RenderKey = (u8, u32);

/// Stretched renders kept before the ones unused longest go (samples; about 250 MB).
const CACHE_SAMPLES: usize = 64 << 20;

struct Kept {
    buf: Arc<AudioBuf>,
    used: AtomicU64,
}

/// How far a render that was asked for is.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    Waiting(Rank),
    Rendering(Rank),
}

struct Inner {
    settings: SamplerSettings,
    source: Arc<AudioBuf>,
    /// The source taken apart, for the engines that pitch while they play.
    parts: Option<Arc<live::Parts>>,
    /// The source and the settings all keys share, for `RENDERS`.
    id: OnceLock<Key>,
    cache: Mutex<HashMap<RenderKey, Kept>>,
    pending: Mutex<HashMap<RenderKey, Asked>>,
    /// Keys nobody needs yet were asked for (`request_ahead`).
    ahead: AtomicBool,
    /// Counts uses, to know which renders are old.
    clock: AtomicU64,
    /// Where voices are now (0..1 of the source, as f32 bits; NaN: none), for the display.
    heads: [AtomicU32; HEADS],
}

/// Renders of all samplers, also of settings changed since: going back to one (undo, trying
/// engines, another root) finds them again.
static RENDERS: Memo<AudioBuf> = Memo::new(256 << 20);

/// Renders that had to go while a voice may still play them: they are freed here, not by the
/// audio thread.
static GONE: Mutex<Vec<Arc<AudioBuf>>> = Mutex::new(Vec::new());

/// A key to render, for the pool. The sampler may be gone by the time it's its turn.
struct Job(Weak<Inner>, RenderKey);

fn pool() -> &'static Pool<Job> {
    static POOL: OnceLock<&'static Pool<Job>> = OnceLock::new();
    POOL.get_or_init(Pool::start)
}

impl Work for Job {
    fn run(self) {
        let Some(inner) = self.0.upgrade() else { return };
        let k = self.1;
        // (asked for again with a higher rank, it is in the queue twice)
        match inner.pending.lock().get_mut(&k) {
            Some(a @ Asked::Waiting(_)) => {
                if let Asked::Waiting(r) = *a {
                    *a = Asked::Rendering(r);
                }
            }
            _ => return,
        }
        /// Also after a render that failed, so it can be asked for again.
        struct Done<'a>(&'a Inner, RenderKey);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.pending.lock().remove(&self.1);
            }
        }
        let _done = Done(&inner, k);
        inner.keep(k, inner.render_kept(k));
    }
}

/// Voices shown on the waveform.
pub const HEADS: usize = 8;

impl Inner {
    /// `render`, or what it gave before.
    fn render_kept(&self, k: RenderKey) -> Arc<AudioBuf> {
        let s = &self.settings;
        let id = self.id.get_or_init(|| Key::new("key").text(&format!("{:?}|{:?}", s.pitch, s.stretch.engine)).buf(&self.source));
        RENDERS.get(id.num(s.ratio(k.0).to_bits()).num(k.1 as u64), buf_bytes, || {
            let c = &self.source.channels;
            // the same on both sides: one is enough (but for an engine that widens the sound)
            let wide = |a: StretchAlgo| a == StretchAlgo::PaulStretch;
            if c.len() > 1 && c.windows(2).all(|c| c[0] == c[1]) && !wide(s.pitch.stretch.algo) && !wide(s.stretch.engine.algo) {
                let one = self.render(&AudioBuf { channels: vec![c[0].clone()], sample_rate: self.source.sample_rate }, k);
                return AudioBuf { channels: vec![one.channels[0].clone(); c.len()], sample_rate: one.sample_rate };
            }
            self.render(&self.source, k)
        })
    }

    fn render(&self, src: &AudioBuf, (key, step): RenderKey) -> AudioBuf {
        let s = &self.settings;
        let r = s.ratio(key);
        let p = &s.pitch;
        let same = (r - 1.0).abs() < 1e-6;
        if step == 0 {
            return if same && p.formant_shift == 0.0 && !p.reshapes() { src.clone() } else { shift_constant(src, r, p) };
        }
        let f = step as f64 / 10_000.0;
        let e = &s.stretch.engine;
        // one pass where an engine does both at once
        if p.algo == PitchAlgo::RubberBand && e.algo == StretchAlgo::RubberBand {
            return crate::dsp::rubberband::process(src, f, r, &rb_opts(p));
        }
        if p.algo == PitchAlgo::Signalsmith && e.algo == StretchAlgo::Signalsmith {
            return crate::dsp::signalsmith::process(src, f, &|_| r, crate::dsp::pitch::formants(p));
        }
        if p.algo == PitchAlgo::Bungee && e.algo == StretchAlgo::Bungee {
            return crate::dsp::bungee::process(src, f, &|_| r);
        }
        if p.algo == PitchAlgo::VoiceWorld && e.algo == StretchAlgo::VoiceWorld {
            let shape = crate::dsp::voice::Shape { formant: p.formant_shift, breath: p.breath, harmonics: false };
            if let Some(b) = crate::dsp::voice::world(src, f, &|_| r, shape) {
                return b;
            }
        }
        if p.algo == PitchAlgo::Resample {
            // stretched so that it is the right length once it plays at the key's speed
            let len = (src.len() as f64 * f).round().max(1.0) as usize;
            let mut b = stretch(src, f * r, e);
            if !same {
                b = b.map_channels(|_, c| resample_speed(c, r, p.interp));
            }
            b.resize(len);
            return b;
        }
        let b = stretch(src, f, e);
        if same && p.formant_shift == 0.0 && !p.reshapes() { b } else { shift_constant(&b, r, p) }
    }

    /// Keep a render; old stretched ones make room.
    fn keep(&self, k: RenderKey, buf: Arc<AudioBuf>) {
        let size = |b: &AudioBuf| b.len() * b.num_channels();
        let mut gone = Vec::new();
        let mut c = self.cache.lock();
        c.insert(k, Kept { buf, used: AtomicU64::new(self.clock.fetch_add(1, Ordering::Relaxed)) });
        let mut total: usize = c.values().map(|x| size(&x.buf)).sum();
        while total > CACHE_SAMPLES {
            let old = c.iter().filter(|(q, _)| q.1 != 0 && **q != k).min_by_key(|(_, x)| x.used.load(Ordering::Relaxed)).map(|(q, _)| *q);
            let Some(x) = old.and_then(|q| c.remove(&q)) else { break };
            total -= size(&x.buf);
            gone.push(x.buf);
        }
        drop(c);
        let mut g = GONE.lock();
        g.append(&mut gone);
        g.retain(|b| Arc::strong_count(b) > 1);
    }
}

/// Note that `key` is wanted. True: it has to go into the queue (again, when it was further
/// back).
fn raise(p: &mut HashMap<RenderKey, Asked>, key: RenderKey, rank: Rank) -> bool {
    match p.get_mut(&key) {
        Some(Asked::Waiting(r)) if rank < *r => {
            *r = rank;
            true
        }
        Some(Asked::Rendering(r)) => {
            *r = rank.min(*r);
            false
        }
        Some(_) => false,
        None => {
            p.insert(key, Asked::Waiting(rank));
            true
        }
    }
}

/// Immutable, shareable realtime state of one sampler configuration.
pub struct SamplerRt {
    inner: Arc<Inner>,
    /// Playback settings (envelope, loop, volume...); may differ from the render settings
    /// only in fields that don't affect the rendered audio.
    play: SamplerSettings,
    pub key: String,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // (a voice may still play from them: freed by whoever lets go of the next sampler)
        static OLD: Mutex<Vec<(Arc<AudioBuf>, Arc<live::Parts>)>> = Mutex::new(Vec::new());
        if let Some(p) = self.parts.take() {
            let mut old = OLD.lock();
            old.push((self.source.clone(), p));
            old.retain(|(b, p)| Arc::strong_count(b) > 1 || Arc::strong_count(p) > 1);
        }
    }
}

impl SamplerRt {
    pub fn new(settings: SamplerSettings, source: AudioBuf) -> Arc<Self> {
        let key = settings.render_key();
        let parts = settings.live().map(|e| live::parts(&source, e));
        let inner = Arc::new(Inner {
            settings,
            parts,
            source: Arc::new(source),
            cache: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            ahead: AtomicBool::new(false),
            id: OnceLock::new(),
            clock: AtomicU64::new(0),
            heads: std::array::from_fn(|_| AtomicU32::new(f32::NAN.to_bits())),
        });
        if inner.settings.needs_render() {
            // (started here, not by the first note on the audio thread)
            pool();
        }
        let play = inner.settings.clone();
        Arc::new(Self { inner, play, key })
    }

    /// Same renders/cache, new playback settings (envelope, loop, volume...). Fields that
    /// shape the rendered audio (pitch algorithm, root, region...) keep the values these
    /// renders were made with, so a stale sampler can play the new envelope right away
    /// while its replacement is still being prepared.
    pub fn with_play_settings(&self, play: SamplerSettings) -> Arc<Self> {
        self.with_merged(self.merged(play))
    }

    /// Settings already merged by `merged`.
    pub fn with_merged(&self, play: SamplerSettings) -> Arc<Self> {
        Arc::new(Self { inner: self.inner.clone(), play, key: self.key.clone() })
    }

    /// `play`'s playback settings with this render's render fields: what
    /// `with_play_settings` would play (compare it with `settings()` before building one).
    pub fn merged(&self, mut play: SamplerSettings) -> SamplerSettings {
        let r = &self.inner.settings;
        let live = r.live().is_some();
        play.pitch = PitchParams { formant_shift: if live { play.pitch.formant_shift } else { r.pitch.formant_shift }, ..r.pitch.clone() };
        play.root = r.root;
        play.transpose = r.transpose;
        play.fine_cents = r.fine_cents;
        play.keytrack = r.keytrack;
        play.flatten = r.flatten;
        play.flatten_strength = r.flatten_strength;
        play.flatten_retune_ms = r.flatten_retune_ms;
        play.flatten_keep_vibrato = r.flatten_keep_vibrato;
        play.prep = r.prep.clone();
        play.start = r.start;
        play.end = r.end;
        play.reverse = r.reverse;
        if !live {
            play.stretch = SampleStretch { beats: play.stretch.beats, ..r.stretch.clone() };
        }
        play.fade_in = r.fade_in;
        play.fade_out = r.fade_out;
        play.channels = r.channels;
        play
    }

    pub fn settings(&self) -> &SamplerSettings {
        &self.play
    }
    pub fn source(&self) -> &Arc<AudioBuf> {
        &self.inner.source
    }

    /// The factor for a note `note` seconds long (0: not known) that plays syllable `syl`
    /// from `off` on, at `spb` seconds per beat.
    pub fn factor(&self, note: f64, spb: f64, syl: u8, off: f64) -> Option<f64> {
        let whole = self.inner.source.duration_secs();
        let (a, b) = self.play.syllable_span(syl);
        self.play.stretch.factor(note, spb, (b - a) * (1.0 - off.clamp(0.0, 1.0)) * whole, whole)
    }

    /// The render a key at a factor needs. None: it plays straight from the source.
    fn render_key_of(&self, key: u8, factor: Option<f64>) -> Option<RenderKey> {
        let s = &self.inner.settings;
        if s.live().is_some() {
            return None;
        }
        let k = if s.keytrack { key } else { 60 };
        let resample = s.pitch.algo == PitchAlgo::Resample;
        match factor.map(stretch_step) {
            None if resample => None,
            None => Some((k, 0)),
            Some(10_000) if !resample => Some((k, 0)),
            Some(f) => Some((k, f.max(1))),
        }
    }

    /// Ask for a key at its own length, as the project has notes for it (nothing to do for keys
    /// that play in realtime or are there already).
    pub fn request(&self, key: u8) {
        if let Some(k) = self.render_key_of(key, None) {
            self.ask(k, Rank::Needed);
        }
    }

    /// Ask for what a note needs (see `factor`; `off` as the engine passes it on). From the UI:
    /// it waits for the short locks.
    pub fn request_note(&self, key: u8, note: f64, spb: f64, syl: u8, off: f32, rank: Rank) {
        let off = (off.clamp(0.0, 1.0) as f64 * 1023.0).round() / 1023.0;
        if let Some(k) = self.render_key_of(key, self.factor(note, spb, syl, off)) {
            self.ask(k, rank);
        }
    }

    /// Have the keys from `lo` to `hi` ready before somebody plays them, when that isn't too
    /// much work. Only the first call does anything.
    pub fn request_ahead(&self, lo: u8, hi: u8, spb: f64) {
        const MOST_SECS: f64 = 8.0;
        if !self.inner.settings.needs_render() || self.inner.source.duration_secs() > MOST_SECS || self.inner.ahead.swap(true, Ordering::Relaxed) {
            return;
        }
        // from the middle outwards
        let mid = (lo as i32 + hi as i32) / 2;
        let mut keys: Vec<u8> = (lo..=hi).collect();
        keys.sort_by_key(|k| (*k as i32 - mid).abs());
        for k in keys {
            self.request_note(k, 0.0, spb, 0, 0.0, Rank::Ahead);
        }
    }

    fn ask(&self, key: RenderKey, rank: Rank) {
        if self.inner.cache.lock().contains_key(&key) {
            return;
        }
        let mut p = self.inner.pending.lock();
        if raise(&mut p, key, rank) {
            drop(p);
            pool().push(Job(Arc::downgrade(&self.inner), key), rank);
        }
    }

    /// `ask` for a note that plays now, from the audio thread: it never waits (what can't be
    /// asked for now is asked for again next time).
    fn request_raw(&self, key: RenderKey) {
        if self.inner.cache.try_lock().is_some_and(|c| c.contains_key(&key)) {
            return;
        }
        let Some(mut p) = self.inner.pending.try_lock() else { return };
        let before = p.get(&key).copied();
        if raise(&mut p, key, Rank::Now) && !pool().try_push(Job(Arc::downgrade(&self.inner), key), Rank::Now) {
            match before {
                Some(b) => p.insert(key, b),
                None => p.remove(&key),
            };
        }
    }

    /// Keys that already have a rendered buffer.
    pub fn cached_keys(&self) -> Vec<u8> {
        let mut v: Vec<u8> = self.inner.cache.try_lock().map(|c| c.keys().map(|k| k.0).collect()).unwrap_or_default();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Renders the project or a player waits for.
    pub fn pending(&self) -> usize {
        self.inner.pending.lock().values().filter(|a| !matches!(a, Asked::Waiting(Rank::Ahead) | Asked::Rendering(Rank::Ahead))).count()
    }
    pub fn cached(&self) -> usize {
        self.inner.cache.lock().len()
    }

    /// Where voices are in the source now (0..1), newest first.
    pub fn heads(&self) -> impl Iterator<Item = f32> + '_ {
        self.inner.heads.iter().map(|h| f32::from_bits(h.load(Ordering::Relaxed))).filter(|x| x.is_finite())
    }

    /// Block until a render is there (offline renders only), up to 2 minutes.
    fn wait_rendered(&self, key: RenderKey) -> Option<Arc<AudioBuf>> {
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < 120 {
            if let Some(b) = self.rendered(key) {
                return Some(b);
            }
            self.request_raw(key);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        None
    }

    /// A render if it's there (never blocks).
    fn rendered(&self, key: RenderKey) -> Option<Arc<AudioBuf>> {
        let c = self.inner.cache.try_lock()?;
        let k = c.get(&key)?;
        k.used.store(self.inner.clock.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
        Some(k.buf.clone())
    }

    /// The render of the same key whose length is nearest: better than silence while a new
    /// length is being made.
    fn nearest(&self, key: RenderKey) -> Option<Arc<AudioBuf>> {
        let far = |f: u32| ((if f == 0 { 10_000 } else { f }) as f64 / (if key.1 == 0 { 10_000 } else { key.1 }) as f64).ln().abs();
        let c = self.inner.cache.try_lock()?;
        c.iter().filter(|(k, _)| k.0 == key.0).min_by(|a, b| far(a.0 .1).total_cmp(&far(b.0 .1))).map(|(_, x)| x.buf.clone())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Attack,
    Hold,
    Decay,
    Sustain,
    Release,
    Done,
}

struct Voice {
    key: u8,
    buf: Arc<AudioBuf>,
    pos: f64,
    /// Buffer samples per output sample.
    step: f64,
    /// Glide: a speed factor on its way to 1 (smooth), or semitones on their way to 0 by
    /// `glide_rate` per sample (even).
    glide: f64,
    glide_semis: f64,
    glide_rate: f64,
    /// It began with a glide.
    glided: bool,
    /// Which note (its unison copies share it), and which copy.
    note: u64,
    copy: u8,
    pan: [f32; 2],
    /// When the key was let go (`t`).
    off: Option<f64>,
    /// Pitch envelope's speed factor, and this voice's own filter coefficient.
    env_pitch: f64,
    env_g: f32,
    /// The filter's cutoff factor from the key and velocity.
    cut_mul: f64,
    /// Seconds spent at full level.
    held: f64,
    /// Pitch bend from slide notes, as a speed factor.
    bend: f64,
    touch: Touch,
    dir: f64,
    /// A ping-pong loop has turned at its end.
    turned: bool,
    gain: f32,
    stage: Stage,
    env: f64,
    /// Fade-out multiplier for cut voices (declick).
    cut: Option<f64>,
    fade_in: f64,
    released_by_noteoff: bool,
    loop_a: f64,
    loop_b: f64,
    /// The part of `buf` this voice plays (a syllable, or all of it).
    lo: f64,
    hi: f64,
    /// Seconds since the note started.
    t: f64,
    /// Seconds per scratch-curve unit.
    unit: f64,
    /// The engine that pitches while it plays, with `ratio` times the sample's pitch.
    live: Option<(Arc<live::Parts>, live::Live)>,
    ratio: f64,
    /// Its pitch without glide and the like (Hz), and the modulators' phases (in waves).
    hz: f64,
    fm: f64,
    ring: f64,
    /// Where it is in a wave of its note (0..1), how many there were, and what its shape leaves
    /// as a constant level.
    lead: f64,
    waves: u32,
    still: [f32; 2],
    /// As an oscillator: how far into a wave it is (0..1), the pitch of its waves as written (Hz),
    /// and where in `buf` each one starts.
    wave: f64,
    tone: f64,
    begin: f64,
    /// Filter state per channel (two integrators of the state-variable filter).
    filt: [[f32; 2]; 4],
    /// The sub-sampler it plays (0: the main sample).
    sub: u8,
}

/// Sub-samplers per sampler (note `sub` 1..=MAX_SUBS).
pub const MAX_SUBS: usize = 15;

/// Per-track voice allocator (lives on the audio thread).
#[derive(Default)]
pub struct SamplerVoices {
    voices: Vec<Voice>,
    /// The pitch wheel in semitones, and what controllers do to all voices (volume, pan).
    wheel: f64,
    all: crate::plugins::Touch,
    /// How much of the sound volume and expression take away.
    off: [f32; 2],
    /// Offline render (export): wait for unrendered keys instead of skipping them.
    pub offline: bool,
    /// Seconds per beat now (tempo-synced vibrato, scratch curves in beats).
    pub spb: f64,
    /// Syllable choices waiting for their note on: (key, syllable, offset, note length).
    slices: Vec<(u8, u8, f64, f64)>,
    /// Automation / modulators this block: normalised values by `SParam` index (None: the
    /// sampler's own setting). Set by the engine before `render`.
    pub mods: [Option<f32>; SParam::COUNT],
    /// Sub-sampler choices waiting for their note on: (key, sub).
    subs: Vec<(u8, u8)>,
    /// Smoothed (gain factor, pan, pitch factor, cutoff Hz) per sub-sampler, so modulation
    /// never clicks.
    smooth: [Option<[f64; 10]>; MAX_SUBS + 1],
    /// Per-sample values of one span.
    span: Vec<Span>,
    /// Notes started so far (what `Chance` rolls for, and voices' `note`).
    count: u64,
    /// The key each sub-sampler played last.
    last_key: [Option<f64>; MAX_SUBS + 1],
    /// Sub-samplers whose voices are on display.
    shown: [bool; MAX_SUBS + 1],
}

#[derive(Clone, Copy, Default)]
struct Span {
    gain: f32,
    pan: [f32; 2],
    pitch: f32,
    /// Filter coefficient, and the cutoff it comes from.
    g: f32,
    cutoff: f32,
    /// Drive into the curve, and the level after it (0: no drive).
    drive: f32,
    after: f32,
    /// Per-note modulation, and the throat's size.
    fm: f32,
    ring: f32,
    warp: f32,
    formant: f32,
    wave: f32,
}

impl Voice {
    /// The key it sounds at now, on its way or not.
    fn key_now(&self) -> f64 {
        self.key as f64 + 12.0 * self.glide.max(1e-6).log2() + self.glide_semis
    }
    fn sounds(&self) -> bool {
        self.cut.is_none() && self.stage != Stage::Done
    }
}

impl SamplerVoices {
    /// A parameter as automation / modulation sets it now, else from the settings.
    fn param(&self, s: &SamplerSettings, p: SParam) -> f64 {
        match self.mods[p as usize] {
            Some(n) => p.from_norm(n),
            None => p.base(s),
        }
    }

    pub fn all_off(&mut self) {
        for v in self.voices.iter_mut() {
            if v.stage != Stage::Done {
                v.stage = Stage::Release;
                v.off.get_or_insert(v.t);
            }
        }
        self.last_key = [None; MAX_SUBS + 1];
    }

    fn note_on<'a>(&mut self, rt_of: &dyn Fn(u8) -> Option<&'a SamplerRt>, key: u8, vel: u8, out_sr: f64) {
        let want = match self.subs.iter().position(|x| x.0 == key) {
            Some(i) => self.subs.swap_remove(i).1,
            None => 0,
        };
        // a sub-sampler that isn't there (or has no sample) plays the main sample
        let (sub, rt) = match rt_of(want) {
            Some(rt) => (want, rt),
            None => match rt_of(0) {
                Some(rt) => (0, rt),
                None => return,
            },
        };
        let s = rt.settings();
        let (syl, off, note_len) = match self.slices.iter().position(|x| x.0 == key) {
            Some(i) => {
                let x = self.slices.swap_remove(i);
                (x.1, x.2, x.3)
            }
            None => (0, 0.0, 0.0),
        };
        let ratio = s.ratio(key);
        let spb = if self.spb > 0.0 { self.spb } else { 0.5 };
        let want = rt.render_key_of(key, rt.factor(note_len, spb, syl, off));
        let mut rendered = want.and_then(|k| rt.rendered(k));
        if let (Some(k), None) = (want, &rendered) {
            rt.request_raw(k);
            if self.offline {
                rendered = rt.wait_rendered(k);
            } else {
                if s.stretch.per_note() {
                    rendered = rt.nearest(k);
                }
                if rendered.is_none() && s.unrendered == Unrendered::Silent && s.pitch.algo != PitchAlgo::Resample {
                    return;
                }
            }
        }
        // (live engines: how fast it moves through the sample has nothing to do with its pitch)
        // (not as an oscillator: a wave is shorter than anything they work with)
        let playing = rt.inner.parts.as_ref().filter(|_| !s.osc.on);
        let (buf, step) = match rendered {
            None if playing.is_some() => {
                let src = rt.source().clone();
                let f = s.stretch.fixed().or_else(|| rt.factor(note_len, spb, syl, off)).unwrap_or(1.0);
                let st = src.sample_rate as f64 / out_sr / f;
                (src, st)
            }
            Some(b) => {
                let st = b.sample_rate as f64 / out_sr;
                (b, st)
            }
            None => {
                let src = rt.source().clone();
                let st = ratio * src.sample_rate as f64 / out_sr;
                (src, st)
            }
        };
        let len = buf.len() as f64;
        let n = self.count;
        self.count += 1;
        let roll = s.chance.roll(n, key);
        let vel_gain = 1.0 - s.vel_sens * (1.0 - vel as f64 / 127.0);
        let copies = s.unison.count();
        let gain = 10f64.powf((s.volume_db + roll.db) / 20.0) * vel_gain / (copies as f64).sqrt();
        // where a glide starts: a note that still sounds (or is held), or the last one's key
        let held = self.voices.iter().rposition(|v| v.sounds() && !v.released_by_noteoff && v.sub == sub);
        let glide_ms = self.param(s, SParam::Glide);
        let moves = s.keytrack || s.osc.on;
        let from = match s.glide_mode {
            _ if glide_ms <= 0.0 || !moves => None,
            GlideMode::Off | GlideMode::Old => None,
            GlideMode::Overlap => held.map(|i| &self.voices[i]),
            _ => self.voices.iter().rfind(|v| v.sounds()),
        };
        let from = match from {
            // the other notes of a chord that starts now don't glide from each other
            Some(v) if !s.mono && v.t < 0.005 && !v.glided => None,
            Some(v) => Some(v.key_now()),
            None if s.glide_mode == GlideMode::Always && glide_ms > 0.0 && moves => self.last_key[sub as usize],
            None => None,
        };
        self.last_key[sub as usize] = Some(key as f64);
        // legato: carry on where the held note is
        let carry = held.filter(|_| s.mono && s.legato && syl == 0 && off == 0.0 && !s.scratch.active()).map(|i| self.voices[i].note);
        if s.mono || s.cut_itself {
            for v in self.voices.iter_mut().filter(|v| v.sounds()) {
                v.cut = Some(1.0);
            }
        }
        // (the copies of a note stand together)
        let mut live = 0;
        let mut prev = None;
        for v in self.voices.iter().filter(|v| v.cut.is_none()) {
            live += (prev != Some(v.note)) as usize;
            prev = Some(v.note);
        }
        if live >= s.max_voices.max(1) {
            if let Some(old) = self.voices.iter().find(|v| v.cut.is_none()).map(|v| v.note) {
                self.voices.iter_mut().filter(|v| v.note == old && v.cut.is_none()).for_each(|v| v.cut = Some(1.0));
            }
        }
        let (attack_ms, decay_ms) = (self.param(s, SParam::Attack), self.param(s, SParam::Decay));
        let (fa, fb) = s.syllable_span(syl);
        let (lo, hi) = (fa * len, (fb * len).max(fa * len + 1.0).min(len));
        let start = self.param(s, SParam::Start).clamp(0.0, 0.999);
        let pos = lo + (off + start * (1.0 - off)) * (hi - lo);
        let pos = if roll.start > 0.0 { (pos + roll.start / rt.source().duration_secs().max(1e-6) * len).min((hi - 2.0).max(pos)) } else { pos };
        // a syllable loops inside itself
        let (la, lb) = if syl > 0 { (lo, hi) } else { (s.loop_start.clamp(0.0, 1.0) * len, s.loop_end.clamp(0.0, 1.0) * len) };
        // a note of unknown length (played live) takes the part's own length
        let known = note_len > 0.0 && (syl > 0 || off > 0.0 || s.stretch.per_note());
        let note_len = if known { note_len } else { (hi - pos) / (step * out_sr).max(1e-9) };
        let unit = s.scratch.unit(note_len, spb);
        // a scratch that starts backwards starts from the far end
        let pos = if s.scratch.active() && !s.osc.on && s.scratch.rate(0.0, unit) < 0.0 { (lo + hi - pos - 1.0).max(lo) } else { pos };
        let (loop_a, loop_b) = {
            let a = la.min(lb);
            let b = lb.max(la + 16.0).min(len);
            // a crossfade needs something before the loop, and past its end if it turns there
            let x = s.fade_share() * (b - a);
            let b = if s.loop_mode == LoopMode::PingPong { b.min((hi - x).max(a + 16.0)) } else { b };
            (a.max((lo + x).min(b - 16.0)), b)
        };
        let semis = from.map(|f| f - key as f64).unwrap_or(0.0);
        let ms = (glide_ms * 0.001 * out_sr).max(1.0);
        let (glide, glide_semis, glide_rate) = match s.glide_shape {
            GlideShape::Smooth => (2f64.powf(semis / 12.0), 0.0, 0.0),
            GlideShape::EvenTime => (1.0, semis, semis.abs() / ms),
            GlideShape::EvenSpeed => (1.0, semis, 12.0 / ms),
        };
        let detune = self.param(s, SParam::Detune);
        let vel_oct = if s.filter.vel_oct.is_finite() { s.filter.vel_oct.clamp(0.0, 10.0) * (vel as f64 / 127.0 - 1.0) } else { 0.0 };
        let track = if s.filter.keytrack.is_finite() { s.filter.keytrack.clamp(-2.0, 2.0) * (key as f64 - 60.0) / 12.0 } else { 0.0 };
        let hold = s.hold_ms > 0.0;
        let root_hz = midi_to_hz(s.root, 440.0);
        for i in 0..copies {
            let (cents, side) = s.unison.copy(i, detune);
            let p = (side + roll.pan).clamp(-1.0, 1.0) as f32;
            let mut v = Voice {
                key,
                buf: buf.clone(),
                pos,
                step: if playing.is_some() { step } else { step * 2f64.powf((cents + roll.cents) / 1200.0) },
                live: playing.map(|p| (p.clone(), live::Live::new((n as u32).wrapping_mul(31).wrapping_add(i as u32 + 1)))),
                ratio: ratio * 2f64.powf((cents + roll.cents) / 1200.0),
                hz: root_hz * ratio * 2f64.powf((cents + roll.cents) / 1200.0),
                fm: 0.0,
                ring: 0.0,
                lead: 0.0,
                waves: 0,
                still: [0.0; 2],
                wave: 0.0,
                tone: midi_to_hz(key as f64 + (cents + roll.cents) / 100.0, 440.0),
                begin: pos,
                glide,
                glide_semis,
                glide_rate,
                glided: from.is_some(),
                note: n,
                copy: i as u8,
                pan: [(1.0 - p).min(1.0), (1.0 + p).min(1.0)],
                off: None,
                env_pitch: 1.0,
                env_g: 0.0,
                cut_mul: 2f64.powf(vel_oct + track),
                held: 0.0,
                bend: 1.0,
                touch: Touch::default(),
                dir: 1.0,
                turned: false,
                gain: gain as f32,
                stage: if attack_ms > 0.0 { Stage::Attack } else if hold { Stage::Hold } else if decay_ms > 0.0 { Stage::Decay } else { Stage::Sustain },
                env: if attack_ms > 0.0 { 0.0 } else { 1.0 },
                cut: None,
                fade_in: if s.declick_ms > 0.0 && attack_ms <= 0.0 { 0.0 } else { 1.0 },
                released_by_noteoff: false,
                loop_a,
                loop_b,
                lo,
                hi,
                t: 0.0,
                unit,
                filt: [[0.0; 2]; 4],
                sub,
            };
            if let Some(o) = carry.and_then(|c| self.voices.iter().find(|o| o.note == c && o.copy == v.copy)) {
                v.pos = (o.pos / (o.buf.len() as f64).max(1.0) * len).clamp(lo, hi - 1.0);
                if let (Some(v), Some(o)) = (&mut v.live, &o.live) {
                    v.1 = o.1.clone();
                }
                (v.fm, v.ring, v.wave) = (o.fm, o.ring, o.wave);
                (v.lead, v.waves, v.still) = (o.lead, o.waves, o.still);
                (v.dir, v.turned, v.stage, v.env, v.t, v.held, v.filt) = (o.dir, o.turned, o.stage, o.env, o.t, o.held, o.filt);
                // the old voice fades out as this one fades in (the two add up to one)
                v.fade_in = 1.0 / (s.declick_ms.max(0.5) * 0.001 * out_sr).max(1.0);
            }
            self.voices.push(v);
        }
        while self.voices.len() > 64 * MAX_UNISON {
            self.voices.remove(0);
        }
    }

    fn note_off<'a>(&mut self, rt_of: &dyn Fn(u8) -> Option<&'a SamplerRt>, key: u8) {
        for v in self.voices.iter_mut() {
            if v.key == key && !v.released_by_noteoff && v.cut.is_none() {
                v.released_by_noteoff = true;
                let Some(rt) = rt_of(v.sub) else {
                    v.stage = Stage::Release;
                    v.off = Some(v.t);
                    continue;
                };
                let s = rt.settings();
                let looping = s.loop_mode != LoopMode::Off;
                if looping && s.loop_exit {
                    v.dir = 1.0;
                }
                if !s.one_shot || (looping && !s.loop_exit) || s.scratch.active() || s.osc.on {
                    v.stage = Stage::Release;
                    v.off = Some(v.t);
                } else if looping {
                    v.off = Some(v.t);
                }
            }
        }
    }

    /// Render `out.len()` frames (adds into out), handling events at their offsets.
    #[cfg(test)]
    pub fn render(&mut self, rt: &SamplerRt, events: &[MidiEvent], out: [&mut [f32]; 2], out_sr: f64) {
        self.render_with(&|i| if i == 0 { Some(rt) } else { None }, events, out, out_sr)
    }

    /// The wheel (two semitones each way), volume, expression and pan.
    fn control(&mut self, e: MidiEvent) {
        use crate::plugins::Expr;
        let v = e.d2 as f32 / 127.0;
        let level = match (e.status & 0xF0, e.d1) {
            (0xE0, _) => {
                self.wheel = ((((e.d2 as i32) << 7) | e.d1 as i32) - 8192) as f64 / 8192.0 * 2.0;
                return;
            }
            (0xB0, 10) => return self.all.set(Expr::Pan, (v * 2.0 - 1.0) as f64),
            (0xB0, 7) => 0,
            (0xB0, 11) => 1,
            _ => return,
        };
        self.off[level] = 1.0 - v * v;
        self.all.set(Expr::Pressure, ((1.0 - self.off[0]) * (1.0 - self.off[1])) as f64);
    }

    /// Like `render`, for a sampler with sub-samplers: `rt_of(i)` is sub-sampler `i`'s
    /// state (0: the main sample).
    pub fn render_with<'a>(&mut self, rt_of: &dyn Fn(u8) -> Option<&'a SamplerRt>, events: &[MidiEvent], out: [&mut [f32]; 2], out_sr: f64) {
        let [l, r] = out;
        let n = l.len();
        let mut idx = 0;
        let mut t = 0usize;
        while t < n {
            while idx < events.len() && events[idx].offset as usize <= t {
                let e = events[idx];
                if e.is_note_on() {
                    self.note_on(rt_of, e.d1, e.d2, out_sr);
                } else if e.is_note_off() {
                    self.note_off(rt_of, e.d1);
                } else if e.is_sub() {
                    self.subs.retain(|x| x.0 != e.d1);
                    if self.subs.len() < 128 {
                        self.subs.push((e.d1, e.d2.min(MAX_SUBS as u8)));
                    }
                } else if e.is_slice() {
                    let (syl, off, len) = e.slice_info();
                    self.slices.retain(|x| x.0 != e.d1);
                    if self.slices.len() < 128 {
                        self.slices.push((e.d1, syl, off, len));
                    }
                } else if e.is_tuning() {
                    let b = 2f64.powf(e.semitones() / 12.0);
                    for v in self.voices.iter_mut().filter(|v| v.key == e.d1 && v.cut.is_none() && !v.released_by_noteoff) {
                        v.bend = b;
                    }
                } else if let Some((x, to)) = e.expr_info() {
                    for v in self.voices.iter_mut().filter(|v| v.key == e.d1 && v.cut.is_none() && !v.released_by_noteoff) {
                        v.touch.set(x, to);
                    }
                } else if e.status & 0xF0 == 0xB0 && (e.d1 == 123 || e.d1 == 120) {
                    self.all_off();
                } else {
                    self.control(e);
                }
                idx += 1;
            }
            let next = events.get(idx).map(|e| (e.offset as usize).min(n)).unwrap_or(n).max(t + 1).min(n);
            for sub in 0..=MAX_SUBS as u8 {
                if !self.voices.iter().any(|v| v.sub == sub) {
                    continue;
                }
                match rt_of(sub) {
                    Some(rt) => self.render_span(rt, sub, &mut l[t..next], &mut r[t..next], out_sr),
                    // its sample went away
                    None => self.voices.iter_mut().filter(|v| v.sub == sub).for_each(|v| v.stage = Stage::Done),
                }
            }
            if self.all.any {
                let k = crate::plugins::Touch::speed(out_sr);
                for (l, r) in l[t..next].iter_mut().zip(r[t..next].iter_mut()) {
                    let g = self.all.next(k);
                    (*l, *r) = (*l * g[0], *r * g[1]);
                }
            }
            t = next;
        }
        self.voices.retain(|v| v.stage != Stage::Done);
        if !self.offline {
            self.show_heads(rt_of);
        }
    }

    /// Tell the display where the voices are.
    fn show_heads<'a>(&mut self, rt_of: &dyn Fn(u8) -> Option<&'a SamplerRt>) {
        for sub in 0..=MAX_SUBS as u8 {
            let any = self.voices.iter().any(|v| v.sub == sub);
            if !any && !self.shown[sub as usize] {
                continue;
            }
            self.shown[sub as usize] = any;
            let Some(rt) = rt_of(sub) else { continue };
            let mut heads = rt.inner.heads.iter();
            for v in self.voices.iter().rev().filter(|v| v.sub == sub && v.copy == 0 && v.cut.is_none()) {
                let Some(h) = heads.next() else { break };
                h.store(((v.pos / (v.buf.len() as f64).max(1.0)) as f32).to_bits(), Ordering::Relaxed);
            }
            heads.for_each(|h| h.store(f32::NAN.to_bits(), Ordering::Relaxed));
        }
    }

    fn render_span(&mut self, rt: &SamplerRt, sub: u8, l: &mut [f32], r: &mut [f32], out_sr: f64) {
        let s = rt.settings();
        let ms = |m: f64| (m * 0.001 * out_sr).max(1.0);
        let (attack_ms, decay_ms, release_ms) = (self.param(s, SParam::Attack), self.param(s, SParam::Decay), self.param(s, SParam::Release));
        let sustain = self.param(s, SParam::Sustain).clamp(0.0, 1.0);
        let att = 1.0 / ms(attack_ms);
        let dec = 1.0 / ms(decay_ms);
        let rel = 1.0 / ms(release_ms.max(1.0));
        let declick = 1.0 / ms(s.declick_ms.max(0.5));
        let glide_ms = self.param(s, SParam::Glide);
        let glide = if glide_ms > 0.0 { 1.0 - (-1.0 / ms(glide_ms)).exp() } else { 1.0 };
        let spb = if self.spb > 0.0 { self.spb } else { 0.5 };
        let dt = 1.0 / out_sr;
        let mut vibrato = s.vibrato.clone();
        vibrato.depth_cents = self.param(s, SParam::VibratoDepth);
        vibrato.rate_hz = self.param(s, SParam::VibratoRate);
        let osc = s.osc.on.then(|| (s.osc.share(), 2f64.powf(s.osc.semis() / 12.0) / out_sr));
        let (vib, scr) = (vibrato.active(), s.scratch.active() && osc.is_none());
        // the modulated values, smoothed over ~5 ms, sample by sample
        let target = [
            10f64.powf((self.param(s, SParam::Volume) - s.volume_db) / 20.0),
            self.param(s, SParam::Pan).clamp(-1.0, 1.0),
            2f64.powf(self.param(s, SParam::Pitch) / 12.0),
            self.param(s, SParam::Cutoff).clamp(20.0, out_sr * 0.49),
            sane01(self.param(s, SParam::Drive)),
            sane01(self.param(s, SParam::FmAmount) / MOST_FM) * MOST_FM,
            sane01(self.param(s, SParam::RingAmount)),
            sane01(self.param(s, SParam::WarpDrive)),
            sane01(self.param(s, SParam::Formant) / 48.0 + 0.5) * 48.0 - 24.0,
            sane01(self.param(s, SParam::WaveAmount)),
        ];
        let modulated = |p: SParam| self.mods[p as usize].is_some();
        let warped = (target[5] > 0.0 || modulated(SParam::FmAmount), target[6] > 0.0 || modulated(SParam::RingAmount), target[7] > 0.0 || modulated(SParam::WarpDrive));
        let shaped = target[9] > 0.0 || modulated(SParam::WaveAmount);
        let settle = 1.0 - (-std::f64::consts::TAU * 10.0 / out_sr).exp() as f32;
        let (fm_ratio, ring_ratio) = s.warp.ratios();
        let (fm_wave, ring_wave) = (s.warp.fm_wave, s.warp.ring_wave);
        let driven = target[4] > 0.0 || self.mods[SParam::Drive as usize].is_some();
        let filter_on = s.filter.on || self.mods[SParam::Cutoff as usize].is_some();
        let k = (2.0 - 2.0 * s.filter.reso.clamp(0.0, 1.0) * 0.98) as f32;
        let k = match self.mods[SParam::Resonance as usize] {
            Some(n) => (2.0 - 2.0 * SParam::Resonance.from_norm(n) * 0.98) as f32,
            None => k,
        };
        let mut cur = self.smooth[sub as usize].unwrap_or(target);
        let a = 1.0 - (-1.0 / (0.005 * out_sr)).exp();
        let n = l.len();
        if self.span.len() < n {
            self.span.resize(n, Span::default());
        }
        for i in 0..n {
            for j in 0..3 {
                cur[j] += (target[j] - cur[j]) * a;
            }
            for j in 4..10 {
                cur[j] += (target[j] - cur[j]) * a;
            }
            // the cutoff glides in octaves
            if cur[3] != target[3] {
                cur[3] *= (target[3] / cur[3].max(1.0)).powf(a);
            }
            let pan = cur[1] as f32;
            let formant = if cur[8].abs() > 1e-4 { 2f64.powf(cur[8] / 12.0) as f32 } else { 1.0 };
            let g = if filter_on { (std::f64::consts::PI * cur[3] / out_sr).tan() as f32 } else { 0.0 };
            let (drive, after) = if driven {
                let d = 1.0 + 30.0 * (cur[4] * cur[4]) as f32;
                // (a sound at half level keeps its level)
                (d, 0.5 / (0.5 * d).tanh())
            } else {
                (0.0, 0.0)
            };
            self.span[i] = Span { gain: cur[0] as f32, pan: [(1.0 - pan).min(1.0), (1.0 + pan).min(1.0)], pitch: cur[2] as f32, g, cutoff: cur[3] as f32, drive, after, fm: cur[5] as f32, ring: cur[6] as f32, warp: cur[7] as f32, formant, wave: cur[9] as f32 };
        }
        self.smooth[sub as usize] = Some(cur);
        let mode = s.filter.mode;
        // one state-variable filter step (per channel)
        let svf = |st: &mut [f32; 2], mode: FilterMode, x: f32, g: f32, k: f32| -> f32 {
            let a1 = 1.0 / (1.0 + g * (g + k));
            let a2 = g * a1;
            let a3 = g * a2;
            let v3 = x - st[1];
            let v1 = a1 * st[0] + a2 * v3;
            let v2 = st[1] + a2 * st[0] + a3 * v3;
            st[0] = 2.0 * v1 - st[0];
            st[1] = 2.0 * v2 - st[1];
            match mode {
                FilterMode::LowPass => v2,
                FilterMode::BandPass => v1,
                FilterMode::HighPass => x - k * v1 - v2,
                FilterMode::Notch => x - k * v1,
            }
        };
        let steep = s.filter.steep;
        let touch = Touch::speed(out_sr);
        let wheel = 2f64.powf(self.wheel / 12.0);
        let (penv, fenv) = (&s.pitch_env, &s.filter_env);
        let (pamt, famt) = (self.param(s, SParam::PitchEnv), self.param(s, SParam::FilterEnv));
        let bends = (penv.on || self.mods[SParam::PitchEnv as usize].is_some()) && pamt.is_finite();
        let sweeps = filter_on && (fenv.on || self.mods[SParam::FilterEnv as usize].is_some()) && famt.is_finite();
        let even = s.glide_shape != GlideShape::Smooth;
        let hold = s.hold_ms.clamp(0.0, 60_000.0) * 1e-3;
        let xfade = s.fade_share();
        let span = &self.span;
        for v in self.voices.iter_mut().filter(|v| v.sub == sub) {
            let nch = v.buf.num_channels().max(1);
            // (left and right are read at one place)
            let one = |buf: &AudioBuf, p: f64, step: f64| -> (f32, f32) {
                if nch > 1 {
                    let [a, b] = read2([&buf.channels[0], &buf.channels[1]], p, s.interp, step);
                    (a, b)
                } else {
                    let a = read(&buf.channels[0], p, s.interp, step);
                    (a, a)
                }
            };
            // a slide has a filter to move, also when the sampler's is off: a plain, open one
            let (own_filter, mode, k, steep, cut_mul) = if filter_on { (false, mode, k, steep, v.cut_mul) } else { (v.touch.slid, FilterMode::LowPass, std::f32::consts::SQRT_2, false, 1.0) };
            let filter_on = filter_on || own_filter;
            let own_g = sweeps || v.touch.slid || (filter_on && (v.cut_mul - 1.0).abs() > 1e-9);
            for i in 0..n {
                if v.stage == Stage::Done {
                    break;
                }
                let sp = span[i];
                // envelopes and the filter that follows them, every few samples
                if i % 8 == 0 {
                    if bends {
                        v.env_pitch = 2f64.powf(pamt * penv.at(v.t, v.off) / 12.0);
                    }
                    if own_g {
                        let oct = if sweeps { famt * fenv.at(v.t, v.off) } else { 0.0 };
                        let oct = oct + if v.touch.slid { v.touch.octaves() as f64 } else { 0.0 };
                        let hz = (if own_filter { 20_000.0 } else { sp.cutoff as f64 } * cut_mul * 2f64.powf(oct)).clamp(20.0, out_sr * 0.45);
                        v.env_g = (std::f64::consts::PI * hz / out_sr).tan() as f32;
                    }
                }
                let fg = if own_g { v.env_g } else { sp.g };
                match v.stage {
                    Stage::Attack => {
                        v.env += att;
                        if v.env >= 1.0 {
                            v.env = 1.0;
                            v.stage = if hold > 0.0 { Stage::Hold } else if decay_ms > 0.0 { Stage::Decay } else { Stage::Sustain };
                        }
                    }
                    Stage::Hold => {
                        v.held += dt;
                        if v.held >= hold {
                            v.stage = if decay_ms > 0.0 { Stage::Decay } else { Stage::Sustain };
                        }
                    }
                    Stage::Decay => {
                        v.env -= dec * (1.0 - sustain);
                        if v.env <= sustain {
                            v.env = sustain;
                            v.stage = Stage::Sustain;
                        }
                    }
                    Stage::Sustain => {}
                    Stage::Release => {
                        v.env -= rel;
                        if v.env <= 0.0 {
                            v.env = 0.0;
                            v.stage = Stage::Done;
                        }
                    }
                    Stage::Done => {}
                }
                let mut g = v.env * v.fade_in;
                if v.fade_in < 1.0 {
                    v.fade_in = (v.fade_in + declick).min(1.0);
                }
                if let Some(c) = v.cut.as_mut() {
                    *c -= declick;
                    if *c <= 0.0 {
                        v.stage = Stage::Done;
                        break;
                    }
                    g *= *c;
                }
                let g = g as f32 * v.gain * sp.gain;
                let tg = v.touch.next(touch);
                let mut pitch = v.glide * v.bend * wheel * sp.pitch as f64;
                if v.glide_semis != 0.0 {
                    pitch *= 2f64.powf(v.glide_semis / 12.0);
                }
                if bends {
                    pitch *= v.env_pitch;
                }
                if vib {
                    pitch *= vibrato.ratio(v.t, spb);
                }
                // (as an oscillator only its waves have the pitch, not what sounds in them)
                let step = if v.live.is_some() || osc.is_some() { v.step } else { v.step * pitch };
                // the modulators run at the note's own pitch, however it bends
                let hz = (v.hz * pitch).clamp(1.0, out_sr * 0.5);
                // where in its waves the sample is read (`period`: one of them, in samples of it)
                let (mut taps, mut run, mut period, mut held) = (Taps::PLAIN, 1.0, 0.0, 0.0);
                if shaped {
                    let much = sp.wave as f64 * s.warp.wave_fall(v.t);
                    let (at, by) = match osc {
                        Some((_, oct)) => (v.wave, (v.tone * pitch * oct).clamp(1e-6, 0.5)),
                        None => (v.lead, hz / out_sr),
                    };
                    (taps, run) = s.warp.wave.taps(much, s.warp.wave_soft, Lead { at, by, count: v.waves, pulses: osc.is_some() });
                    period = step / by;
                    held = (much * 20.0).min(1.0) as f32;
                    if osc.is_none() {
                        v.lead += by;
                        if v.lead >= 1.0 {
                            v.lead -= 1.0;
                            v.waves = v.waves.wrapping_add(1).max(1);
                        }
                    }
                }
                // (past the end of what plays, whole waves earlier)
                let (back, here) = (v.dir < 0.0, v.pos);
                let ends = if s.loop_mode != LoopMode::Off && osc.is_none() && !scr { (v.loop_a, v.loop_b) } else { (v.lo, v.hi - 1.0) };
                let both = |buf: &AudioBuf, p: f64, step: f64| -> (f32, f32) {
                    if taps.is_plain() {
                        return one(buf, p, step);
                    }
                    let [a, b] = taps.sum(|t| {
                        let mut d = t * period;
                        let over = if back { ends.0 - (here - d) } else { here + d - ends.1 };
                        if over > 0.0 && d > 0.0 {
                            d -= (over / period).ceil() * period;
                        }
                        let (a, b) = one(buf, if back { p - d } else { p + d }, step * run.min(MOST_SYNC));
                        [a, b]
                    });
                    (a, b)
                };
                let (mut bend, mut ring) = (0.0, 0.0);
                if warped.0 {
                    let by = (hz * fm_ratio / out_sr).min(0.5);
                    bend = fm_wave.at(v.fm, by) * sp.fm as f64 * s.warp.fall(v.t) / std::f64::consts::TAU;
                    v.fm = (v.fm + by).fract();
                }
                if warped.1 {
                    let by = (hz * ring_ratio / out_sr).min(0.5);
                    ring = ring_wave.at(v.ring, by);
                    v.ring = (v.ring + by).fract();
                }
                // (in samples of the sound it reads)
                let shift = bend * out_sr / hz * step;
                let mut out = |v: &mut Voice, mut a: f32, mut b: f32| {
                    if shaped {
                        v.still[0] += (a - v.still[0]) * settle;
                        v.still[1] += (b - v.still[1]) * settle;
                        (a, b) = (a - v.still[0] * held, b - v.still[1] * held);
                    }
                    if warped.1 {
                        let by = 1.0 + sp.ring * (ring_wave.level() * ring as f32 - 1.0);
                        (a, b) = (a * by, b * by);
                    }
                    if warped.2 {
                        (a, b) = (s.warp.distort(a, sp.warp), s.warp.distort(b, sp.warp));
                    }
                    let (mut a, mut b) = if filter_on { (svf(&mut v.filt[0], mode, a, fg, k), svf(&mut v.filt[1], mode, b, fg, k)) } else { (a, b) };
                    if filter_on && steep {
                        (a, b) = (svf(&mut v.filt[2], mode, a, fg, 1.414), svf(&mut v.filt[3], mode, b, fg, 1.414));
                    }
                    if driven {
                        (a, b) = ((a * sp.drive).tanh() * sp.after, (b * sp.drive).tanh() * sp.after);
                    }
                    l[i] += a * g * sp.pan[0] * v.pan[0] * tg[0];
                    r[i] += b * g * sp.pan[1] * v.pan[1] * tg[1];
                };
                // the glide moves on
                let slide = |v: &mut Voice| {
                    v.glide += (1.0 - v.glide) * glide;
                    if even && v.glide_semis != 0.0 {
                        v.glide_semis = if v.glide_semis > 0.0 { (v.glide_semis - v.glide_rate).max(0.0) } else { (v.glide_semis + v.glide_rate).min(0.0) };
                    }
                };
                if let Some((share, oct)) = osc {
                    // (at least one sample of every wave sounds)
                    let sounds = (v.wave < share || v.pos < v.begin + step) && v.pos < v.hi - 1.0;
                    let (a, b) = if sounds { both(&v.buf, v.pos + shift, step) } else { (0.0, 0.0) };
                    out(v, a, b);
                    slide(v);
                    v.pos += step;
                    v.t += dt;
                    let by = (v.tone * pitch * oct).clamp(0.0, 0.5);
                    v.wave += by;
                    if v.wave >= 1.0 {
                        // it began between two samples
                        v.wave -= 1.0;
                        v.waves = v.waves.wrapping_add(1);
                        v.pos = v.begin + v.wave / by * step;
                    }
                    continue;
                }
                if scr {
                    // the curve drives the readhead; the edge mode decides what lies outside
                    let rate = s.scratch.rate(v.t, v.unit);
                    if let Some(p) = voicemod::fold(v.pos, v.lo, v.hi - 1.0, s.scratch.edge) {
                        let st = step * rate.abs().max(0.05);
                        let (a, b) = if let Some((parts, l)) = &mut v.live {
                            // a hand on the record: the pitch goes with it, and stops with it
                            let m = live::Move { at: p, speed: step * rate, ratio: v.ratio * pitch * rate.abs(), formant: sp.formant as f64, bend, taps, step: v.buf.sample_rate as f64 / out_sr };
                            let still = (rate.abs() * 8.0).min(1.0) as f32;
                            let [a, b] = l.next(parts, &v.buf, m);
                            (a * still, b * still)
                        } else {
                            let p = p + shift;
                            both(&v.buf, p, st)
                        };
                        out(v, a, b);
                    }
                    slide(v);
                    v.pos += step * rate;
                    v.t += dt;
                    // past the end of the curve, moving out of the part for good: finished
                    if s.scratch.edge == Edge::Silence && v.t > v.unit * s.scratch.points.last().map(|p| p.0).unwrap_or(0.0) && ((rate >= 0.0 && v.pos >= v.hi - 1.0) || (rate <= 0.0 && v.pos < v.lo)) {
                        v.stage = Stage::Done;
                    }
                    continue;
                }
                let looping = s.loop_mode != LoopMode::Off && !(s.loop_exit && v.off.is_some());
                let (mut a, mut b);
                if let Some((parts, l)) = &mut v.live {
                    let m = live::Move { at: v.pos, speed: step * v.dir, ratio: v.ratio * pitch, formant: sp.formant as f64, bend, taps, step: v.buf.sample_rate as f64 / out_sr };
                    [a, b] = l.next(parts, &v.buf, m);
                    if !looping {
                        // what the engine still rings with ends with the sample
                        let left = ((v.hi - v.pos) / step / (0.002 * out_sr)).clamp(0.0, 1.0) as f32;
                        (a, b) = (a * left, b * left);
                    }
                } else {
                    (a, b) = both(&v.buf, v.pos + shift, step);
                }
                // (a live engine crosses a loop's ends by itself)
                let xfade = if v.live.is_some() { 0.0 } else { xfade };
                if xfade > 0.0 && s.loop_mode == LoopMode::PingPong {
                    // at a turn, what lies beyond it (mirrored) comes in up to half: the wave
                    // rounds the corner. Counted on both sides of a turn, so leaving the loop is
                    // smooth too; the start only turns once the end did.
                    let x = xfade * (v.loop_b - v.loop_a);
                    let (da, db) = ((v.pos - v.loop_a).abs(), (v.pos - v.loop_b).abs());
                    let turn = if db < x { Some((v.loop_b, db)) } else if v.turned && da < x { Some((v.loop_a, da)) } else { None };
                    if let Some((at, d)) = turn {
                        let u = 1.0 - d / x;
                        let w = (0.5 * u * u * (3.0 - 2.0 * u)) as f32;
                        let p = 2.0 * at - v.pos + shift;
                        let (a2, b2) = both(&v.buf, p, step);
                        a += (a2 - a) * w;
                        b += (b2 - b) * w;
                    }
                } else if xfade > 0.0 && looping {
                    let len = v.loop_b - v.loop_a;
                    let x = (v.pos - (v.loop_b - xfade * len)) / (xfade * len);
                    if x > 0.0 && x < 1.0 {
                        let (p, w) = (v.pos - len + shift, x as f32);
                        let (a2, b2) = both(&v.buf, p, step);
                        a += (a2 - a) * w;
                        b += (b2 - b) * w;
                    }
                }
                out(v, a, b);
                slide(v);
                v.pos += step * v.dir;
                v.t += dt;
                match if looping { s.loop_mode } else { LoopMode::Off } {
                    LoopMode::Off => {
                        if v.pos >= v.hi - 1.0 {
                            v.stage = Stage::Done;
                        }
                    }
                    LoopMode::Forward => {
                        if v.pos >= v.loop_b {
                            v.pos = v.loop_a + (v.pos - v.loop_b);
                        }
                    }
                    LoopMode::PingPong => {
                        if v.dir > 0.0 && v.pos >= v.loop_b {
                            v.pos = v.loop_b - (v.pos - v.loop_b);
                            v.dir = -1.0;
                            v.turned = true;
                        } else if v.dir < 0.0 && v.pos <= v.loop_a {
                            v.pos = v.loop_a + (v.loop_a - v.pos);
                            v.dir = 1.0;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::MidiEvent;

    fn tone(sr: u32, secs: f64) -> AudioBuf {
        let n = (sr as f64 * secs) as usize;
        let ch: Vec<f32> = (0..n).map(|i| (i as f64 * 2.0 * std::f64::consts::PI * 261.63 / sr as f64).sin() as f32 * 0.5).collect();
        AudioBuf { channels: vec![ch], sample_rate: sr }
    }

    /// A buzz at `hz` that gets steadily louder: where in it a voice is can be heard.
    fn swelling(sr: u32, secs: f64, hz: f64) -> AudioBuf {
        let n = (sr as f64 * secs) as usize;
        let ch = (0..n)
            .map(|i| {
                let t = i as f64 * hz / sr as f64 * std::f64::consts::TAU;
                ((1..9).map(|k| (t * k as f64).sin() / k as f64).sum::<f64>() * 0.3 * (0.1 + 0.9 * i as f64 / n as f64)) as f32
            })
            .collect();
        AudioBuf { channels: vec![ch], sample_rate: sr }
    }
    fn play_events(rt: &SamplerRt, events: &[MidiEvent], n: usize) -> Vec<f32> {
        let mut v = SamplerVoices { spb: 0.5, ..Default::default() };
        let (mut l, mut r) = (vec![0.0f32; n], vec![0.0f32; n]);
        for (i, (l, r)) in l.chunks_mut(512).zip(r.chunks_mut(512)).enumerate() {
            let from = i * 512;
            let ev: Vec<MidiEvent> = events.iter().filter(|e| (from..from + l.len()).contains(&(e.offset as usize))).map(|e| MidiEvent { offset: e.offset - from as u32, ..*e }).collect();
            v.render(rt, &ev, [l, r], 44100.0);
        }
        l
    }
    fn hz_of(x: &[f32]) -> f64 {
        crate::dsp::pitch_detect::detect_hz(x, 44100, &Default::default(), crate::dsp::pitch_detect::Summary::Median).unwrap_or(0.0) as f64
    }
    fn level(x: &[f32]) -> f64 {
        (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn live_voices_play_every_key_at_once() {
        let root = 52.0;
        let src = swelling(44100, 1.5, midi_to_hz(root, 440.0));
        for algo in [PitchAlgo::LiveGrains, PitchAlgo::LiveFilter] {
            let mut s = SamplerSettings { root, vel_sens: 0.0, ..Default::default() };
            s.pitch.algo = algo;
            let make = |s: &SamplerSettings| SamplerRt::new(s.clone(), prepare_source(&src, s));
            let rt = make(&s);
            assert!(!s.needs_render() && rt.cached() == 0);
            let at_half = |x: &[f32]| level(&x[32000..36000]);
            let same = play_events(&rt, &[MidiEvent::note_on(0, 52, 100)], 66150);
            for key in [45u8, 59, 64] {
                let y = play_events(&rt, &[MidiEvent::note_on(0, key, 100)], 66150);
                let cents = 1200.0 * (hz_of(&y[4000..60000]) / midi_to_hz(key as f64, 440.0)).log2();
                assert!(cents.abs() < 8.0, "{algo:?} key {key}: {cents}");
                // as long as the sample, whatever the key; and louder and louder with it
                assert!(level(&y[60000..64000]) > 0.02, "{algo:?} {key} ends too soon");
                let g = (level(&y[56000..60000]) / level(&y[12000..16000])) / (level(&same[56000..60000]) / level(&same[12000..16000]));
                assert!((0.75..1.33).contains(&g), "{algo:?} {key}: at another place in the sample ({g})");
            }
            // a slide up an octave: the pitch moves, the place in the sample doesn't
            let slide = play_events(&rt, &[MidiEvent::note_on(0, 52, 100), MidiEvent::tuning(6000, 52, 12.0)], 66150);
            let cents = 1200.0 * (hz_of(&slide[9000..60000]) / midi_to_hz(64.0, 440.0)).log2();
            assert!(cents.abs() < 8.0, "{algo:?} slide: {cents}");
            let high = play_events(&rt, &[MidiEvent::note_on(0, 64, 100)], 66150);
            let g = at_half(&slide) / at_half(&high);
            assert!((0.85..1.18).contains(&g), "{algo:?}: the slide changed the speed ({g})");
            // stretched while it plays, at the same pitch
            s.stretch = SampleStretch { mode: StretchMode::Amount, amount: 2.0, ..Default::default() };
            let long = play_events(&make(&s), &[MidiEvent::note_on(0, 57, 100)], 140000);
            assert!(level(&long[120000..128000]) > 0.05 && level(&long[135000..]) < 1e-4, "{algo:?}: twice as long");
            let cents = 1200.0 * (hz_of(&long[4000..120000]) / midi_to_hz(57.0, 440.0)).log2();
            assert!(cents.abs() < 8.0, "{algo:?} stretched: {cents}");
            // the throat and the stretch change at once, without a new sampler
            let mut t = s.clone();
            t.pitch.formant_shift = 5.0;
            assert_eq!(t.render_key(), s.render_key());
            assert_eq!(rt.with_play_settings(t.clone()).settings().pitch.formant_shift, 5.0);
        }
    }

    /// How much of one core eight stereo voices take. `--ignored --nocapture live_speed`
    #[test]
    #[ignore]
    fn live_speed() {
        let mut src = swelling(48000, 4.0, 180.0);
        src.channels.push(src.channels[0].iter().map(|v| v * 0.8).collect());
        for algo in [PitchAlgo::Resample, PitchAlgo::LiveGrains, PitchAlgo::LiveFilter] {
            let mut s = SamplerSettings { root: 54.0, loop_mode: LoopMode::Forward, loop_start: 0.3, ..Default::default() };
            s.pitch.algo = algo;
            let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
            for up in [0u8, 12] {
                let ev: Vec<MidiEvent> = (0..8).map(|k| MidiEvent::note_on(0, 48 + up + k, 100)).collect();
                let t = std::time::Instant::now();
                play_events(&rt, &ev, 44100 * 4);
                let plain = t.elapsed().as_secs_f64();
                let synced = rt.with_play_settings(SamplerSettings { warp: NoteWarp { wave_amount: 0.6, ..Default::default() }, ..s.clone() });
                let t = std::time::Instant::now();
                play_events(&synced, &ev, 44100 * 4);
                println!("{algo:?} +{up}: {:.1}% of a core, synced {:.1}%", plain * 25.0, t.elapsed().as_secs_f64() * 25.0);
            }
        }
    }

    #[test]
    fn notes_are_warped_one_by_one() {
        let src = tone(44100, 1.0);
        let base = SamplerSettings { vel_sens: 0.0, ..Default::default() };
        // (a sine's throat is all resonance and lets nothing else through: that engine gets a buzz)
        let buzz = swelling(44100, 1.0, midi_to_hz(60.0, 440.0));
        let run = |w: NoteWarp, algo: PitchAlgo, keys: &[u8]| {
            let mut s = SamplerSettings { warp: w, ..base.clone() };
            s.pitch.algo = algo;
            let ev: Vec<MidiEvent> = keys.iter().map(|k| MidiEvent::note_on(0, *k, 100)).collect();
            let src = if algo == PitchAlgo::LiveFilter { &buzz } else { &src };
            play_events(&SamplerRt::new(s.clone(), prepare_source(src, &s)), &ev, 30000)
        };
        // the strength of one frequency
        let at = |x: &[f32], hz: f64| {
            let x = &x[4000..20000];
            let (mut a, mut b) = (0.0, 0.0);
            for (i, v) in x.iter().enumerate() {
                let p = i as f64 * hz / 44100.0 * std::f64::consts::TAU;
                let w = 0.5 - 0.5 * (i as f64 / x.len() as f64 * std::f64::consts::TAU).cos();
                (a, b) = (a + *v as f64 * p.cos() * w, b + *v as f64 * p.sin() * w);
            }
            (a * a + b * b).sqrt() * 4.0 / x.len() as f64
        };
        let hz = |k: f64| midi_to_hz(k, 440.0);
        for algo in [PitchAlgo::Resample, PitchAlgo::LiveGrains, PitchAlgo::LiveFilter] {
            let plain = run(NoteWarp::default(), algo, &[60]);
            assert!(algo == PitchAlgo::LiveFilter || at(&plain, 2.0 * hz(60.0)) < 0.02, "{algo:?}");
            for key in [55u8, 60, 67] {
                let f = hz(key as f64);
                // FM and ring modulation at 1.5 times the note: sound at the sums and differences
                let y = run(NoteWarp { fm: 1.5, fm_ratio: 1.5, ..Default::default() }, algo, &[key]);
                assert!(at(&y, 2.5 * f).max(at(&y, 0.5 * f)) > 0.04, "{algo:?} FM key {key}: {} {}", at(&y, 2.5 * f), at(&y, 0.5 * f));
                let y = run(NoteWarp { ring: 1.0, ..Default::default() }, algo, &[key]);
                assert!(at(&y, 2.5 * f) > 0.04 && at(&y, 0.5 * f) > 0.04 && at(&y, f) < 0.03, "{algo:?} ring key {key}: {} {} {}", at(&y, 2.5 * f), at(&y, 0.5 * f), at(&y, f));
            }
        }
        // a distorted chord is the sum of distorted notes: nothing between them
        for shape in super::super::voicing::WarpShape::ALL {
            let w = NoteWarp { drive: 0.7, shape, ..Default::default() };
            let (a, b, ab) = (run(w.clone(), PitchAlgo::Resample, &[60]), run(w.clone(), PitchAlgo::Resample, &[67]), run(w, PitchAlgo::Resample, &[60, 67]));
            assert!((0..ab.len()).all(|i| (a[i] + b[i] - ab[i]).abs() < 1e-5), "{shape:?}");
            assert!(ab.iter().all(|v| v.abs() < 3.0));
        }
        // FM that falls away
        let y = run(NoteWarp { fm: 3.0, fm_decay_ms: 60.0, ..Default::default() }, PitchAlgo::Resample, &[60]);
        assert!(at(&y, 2.0 * hz(60.0)) < 0.05);
        // wild files
        let y = run(NoteWarp { fm: f64::NAN, fm_ratio: f64::INFINITY, ring: 9.0, ring_ratio: -3.0, drive: 1e9, fm_decay_ms: f64::NAN, ..Default::default() }, PitchAlgo::LiveFilter, &[60]);
        assert!(y.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn waves_are_synced_to_the_note() {
        use super::super::voicing::{ModWave, WaveShape};
        let src = tone(44100, 1.5);
        let buzz = swelling(44100, 1.5, midi_to_hz(60.0, 440.0));
        let rt = |w: NoteWarp, algo: PitchAlgo, more: &dyn Fn(&mut SamplerSettings)| {
            let mut s = SamplerSettings { vel_sens: 0.0, warp: w, ..Default::default() };
            s.pitch.algo = algo;
            more(&mut s);
            SamplerRt::new(s.clone(), prepare_source(if algo == PitchAlgo::LiveFilter { &buzz } else { &src }, &s))
        };
        let run = |w: NoteWarp, algo: PitchAlgo, key: u8| play_events(&rt(w, algo, &|_| ()), &[MidiEvent::note_on(0, key, 100)], 30000);
        let at = |x: &[f32], hz: f64| {
            let x = &x[8000..24000];
            let (mut a, mut b) = (0.0, 0.0);
            for (i, v) in x.iter().enumerate() {
                let p = i as f64 * hz / 44100.0 * std::f64::consts::TAU;
                let w = 0.5 - 0.5 * (i as f64 / x.len() as f64 * std::f64::consts::TAU).cos();
                (a, b) = (a + *v as f64 * p.cos() * w, b + *v as f64 * p.sin() * w);
            }
            (a * a + b * b).sqrt() * 4.0 / x.len() as f64
        };
        let shape = |wave, wave_amount| NoteWarp { wave, wave_amount, ..Default::default() };
        let amount = |r: f64| r.ln() / MOST_SYNC.ln();
        let hz = |k: u8| midi_to_hz(k as f64, 440.0);

        // (the engines aren't equally loud: everything is beside the strongest part)
        let parts = |x: &[f32], f: f64, off: f64| (1..13).map(|k| at(x, (k as f64 - off) * f)).collect::<Vec<_>>();
        let most = |x: &[f64]| x.iter().fold(0.0, |a: f64, b| a.max(*b));
        let mut wrong = Vec::new();
        for algo in [PitchAlgo::Resample, PitchAlgo::LiveGrains, PitchAlgo::LiveFilter] {
            let plain = run(NoteWarp::default(), algo, 60);
            for s in WaveShape::ALL {
                assert_eq!(run(shape(s, 0.0), algo, 60), plain, "{algo:?} {s:?} at 0");
            }
            for key in [55u8, 60, 67] {
                let f = hz(key);
                let old = parts(&run(NoteWarp::default(), algo, key), f, 0.0);
                for s in WaveShape::ALL {
                    let y = run(shape(s, if s == WaveShape::Reverse { amount(2.3) } else if s == WaveShape::Sync { amount(2.5) } else { 0.8 }), algo, key);
                    let (new, between) = (parts(&y, f, 0.0), parts(&y, f, 0.5));
                    let moved = new.iter().zip(&old).map(|(a, b)| (a - b).abs()).sum::<f64>() / old.iter().sum::<f64>();
                    let below = most(&between) / most(&new);
                    // changed, and at whole times the note's pitch (the sample itself runs 2.5 times
                    // as fast in Sync, and must not be heard there); turning round takes two waves:
                    // an octave below, too
                    if moved < 0.15 || (if s == WaveShape::Reverse { below < 0.1 } else { below > 0.05 }) || y.iter().any(|v| v.abs() > 2.0) {
                        wrong.push(format!("{algo:?} {key} {s:?}: changed {moved:.3}, between {below:.3}, {old:.3?} -> {new:.3?}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));

        // the jump is band-limited: what folds back lies between the harmonics
        let y = run(shape(WaveShape::Sync, amount(3.4)), PitchAlgo::Resample, 91);
        let f = hz(91);
        let folded = (1..14).flat_map(|k| [0.23, 0.5, 0.71].map(|o| (k as f64 + o) * f)).map(|h| at(&y, h)).fold(0.0, f64::max);
        assert!(folded < 0.02 * at(&y, 3.0 * f), "{folded} beside {}", at(&y, 3.0 * f));
        // softer: less at the top
        let high = |soft: f64| {
            let y = run(NoteWarp { wave_soft: soft, ..shape(WaveShape::Sync, amount(3.4)) }, PitchAlgo::Resample, 60);
            (20..40).map(|k| at(&y, k as f64 * hz(60))).sum::<f64>()
        };
        assert!(high(1.0) < 0.4 * high(0.0), "{} {}", high(1.0), high(0.0));

        // it falls away
        let y = run(NoteWarp { wave_decay_ms: 40.0, ..shape(WaveShape::Sync, 0.6) }, PitchAlgo::Resample, 60);
        assert!(at(&y, 3.0 * hz(60)) < 0.01 && at(&y, hz(60)) > 0.1);
        // automation moves it, from nothing too
        let r = rt(NoteWarp::default(), PitchAlgo::Resample, &|_| ());
        let mut v = SamplerVoices { spb: 0.5, ..Default::default() };
        v.mods[SParam::WaveAmount as usize] = Some(amount(2.5) as f32);
        let (mut a, mut b) = (vec![0.0f32; 30000], vec![0.0f32; 30000]);
        v.render(&r, &[MidiEvent::note_on(0, 60, 100)], [&mut a, &mut b], 44100.0);
        assert!(at(&a, 3.0 * hz(60)) > 0.03);
        // it plays at once, without a new render
        let s = SamplerSettings { warp: shape(WaveShape::Sync, 0.5), ..Default::default() };
        assert_eq!(s.render_key(), SamplerSettings::default().render_key());

        // every way of playing, wild values, the shortest loop, both ends: finite, and no louder than makes sense
        let wild = |x: f64| NoteWarp { fm_wave: ModWave::Saw, ring_wave: ModWave::Square, fm: 2.0, ring: 0.5, wave_amount: x, wave_soft: x, wave_decay_ms: x, ..Default::default() };
        for wave in WaveShape::ALL {
            for x in [f64::NAN, f64::INFINITY, -1.0, 0.01, 0.5, 1.0, 1e9] {
                for how in 0..4 {
                    let r = rt(NoteWarp { wave, ..wild(x) }, PitchAlgo::Resample, &|s| match how {
                        1 => (s.loop_mode, s.loop_start, s.loop_end) = (LoopMode::PingPong, 0.2, 0.2001),
                        2 => s.osc.on = true,
                        3 => (s.start, s.end, s.reverse) = (0.5, 0.502, true),
                        _ => {}
                    });
                    for key in [0u8, 60, 127] {
                        let y = play_events(&r, &[MidiEvent::note_on(0, key, 127)], 3000);
                        assert!(y.iter().all(|v| v.is_finite() && v.abs() < 8.0), "{wave:?} {x} {how} {key}");
                    }
                }
            }
        }
    }

    /// Peak in [a, b) ms of the output.
    fn peak(x: &[f32], sr: f64, a: f64, b: f64) -> f32 {
        x[(a * sr / 1000.0) as usize..(b * sr / 1000.0) as usize].iter().fold(0.0f32, |m, v| m.max(v.abs()))
    }

    fn play(rt: &SamplerRt, key: u8) -> Vec<f32> {
        let sr = 44100.0;
        let n = (sr * 1.5) as usize;
        let (mut l, mut r) = (vec![0.0f32; n], vec![0.0f32; n]);
        let mut v = SamplerVoices::default();
        let off = (sr * 0.8) as u32;
        let mut t = 0;
        while t < n {
            let e = (t + 512).min(n);
            let mut ev = Vec::new();
            if t == 0 {
                ev.push(MidiEvent::note_on(0, key, 127));
            }
            if (t as u32) <= off && off < e as u32 {
                ev.push(MidiEvent::note_off(off - t as u32, key));
            }
            v.render(rt, &ev, [&mut l[t..e], &mut r[t..e]], sr);
            t = e;
        }
        l
    }

    #[test]
    fn envelope_applies_rendered_and_unrendered() {
        let src = tone(44100, 3.0);
        for algo in [crate::dsp::pitch::PitchAlgo::Resample, crate::dsp::pitch::PitchAlgo::Psola] {
            let mut s = SamplerSettings { root: 60.0, attack_ms: 300.0, decay_ms: 0.0, sustain: 1.0, release_ms: 200.0, unrendered: Unrendered::Resample, ..Default::default() };
            s.pitch.algo = algo;
            let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
            // unrendered key (fallback) first, then the same key once it's rendered
            for pass in 0..2 {
                if pass == 1 {
                    rt.request(64);
                    let t0 = std::time::Instant::now();
                    while rt.pending() > 0 && t0.elapsed().as_secs() < 30 {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                let out = play(&rt, 64);
                let early = peak(&out, 44100.0, 0.0, 30.0);
                let full = peak(&out, 44100.0, 400.0, 700.0);
                let tail = peak(&out, 44100.0, 1100.0, 1400.0);
                println!("{algo:?} pass {pass}: early {early:.3} full {full:.3} tail {tail:.3}");
                assert!(early < full * 0.25, "{algo:?} pass {pass}: no attack ({early} vs {full})");
                assert!(tail < full * 0.05, "{algo:?} pass {pass}: no release ({tail} vs {full})");
            }
        }
    }

    /// Unrendered keys are silent by default (no wrong-engine preview); offline renders
    /// wait for the key instead.
    #[test]
    fn unrendered_keys_silent_offline_waits() {
        let src = tone(44100, 2.0);
        let mut s = SamplerSettings { root: 60.0, ..Default::default() };
        s.pitch.algo = crate::dsp::pitch::PitchAlgo::Psola;
        let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
        let live = peak(&play(&rt, 67), 44100.0, 100.0, 500.0);
        assert!(live < 1e-6, "unrendered key played ({live})");
        let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
        let mut v = SamplerVoices { offline: true, ..Default::default() };
        let mut l = vec![0.0f32; 44100];
        let mut r = vec![0.0f32; 44100];
        v.render(&rt, &[MidiEvent::note_on(0, 67, 127)], [&mut l, &mut r], 44100.0);
        let off = l[4410..22050].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(off > 0.05, "offline render skipped the key ({off})");
    }

    /// Plays `events` (at sample 0) through a fresh voice set for `secs`.
    fn run(rt: &SamplerRt, events: &[MidiEvent], secs: f64) -> Vec<f32> {
        let n = (44100.0 * secs) as usize;
        let (mut l, mut r) = (vec![0.0f32; n], vec![0.0f32; n]);
        let mut v = SamplerVoices { spb: 0.5, ..Default::default() };
        let mut t = 0;
        while t < n {
            let e = (t + 512).min(n);
            v.render(rt, if t == 0 { events } else { &[] }, [&mut l[t..e], &mut r[t..e]], 44100.0);
            t = e;
        }
        l
    }

    /// Automation reaches the voices: volume, pitch and the filter (which also works when only
    /// its cutoff is automated).
    #[test]
    fn modulated_volume_pitch_and_filter() {
        let sr = 44100.0;
        let hz = 5000.0;
        let n = 44100;
        let src = AudioBuf { channels: vec![(0..n).map(|i| (i as f64 * std::f64::consts::TAU * hz / sr).sin() as f32 * 0.5).collect()], sample_rate: 44100 };
        let s = SamplerSettings { root: 60.0, declick_ms: 0.0, release_ms: 1.0, ..Default::default() };
        let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
        let render = |mods: &[(SParam, f64)]| {
            let mut v = SamplerVoices { spb: 0.5, ..Default::default() };
            for (p, x) in mods {
                v.mods[*p as usize] = Some(p.to_norm(*x));
            }
            let (mut l, mut r) = (vec![0.0f32; 22050], vec![0.0f32; 22050]);
            let on = [MidiEvent::note_on(0, 60, 127)];
            let mut t = 0;
            while t < l.len() {
                let e = (t + 512).min(l.len());
                v.render(&rt, if t == 0 { &on } else { &[] }, [&mut l[t..e], &mut r[t..e]], sr);
                t = e;
            }
            l
        };
        let rms = |x: &[f32]| (x[11025..].iter().map(|v| v * v).sum::<f32>() / (x.len() - 11025) as f32).sqrt();
        let plain = rms(&render(&[]));
        assert!(plain > 0.05, "{plain}");
        let quiet = rms(&render(&[(SParam::Volume, -20.0)]));
        assert!((quiet / plain - 0.1).abs() < 0.02, "-20 dB: {}", quiet / plain);
        let filtered = rms(&render(&[(SParam::Cutoff, 300.0)]));
        assert!(filtered < plain * 0.05, "a 300 Hz low pass on 5 kHz: {}", filtered / plain);
        // an octave up: twice as many zero crossings
        let zc = |x: &[f32]| x[11025..].windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count() as f64;
        let up = render(&[(SParam::Pitch, 12.0)]);
        let ratio = zc(&up) / zc(&render(&[]));
        assert!((ratio - 2.0).abs() < 0.05, "pitch +12: {ratio}");
    }

    /// A note picks a syllable (and a point inside it) and stops at its end; a scratch
    /// moves the readhead back and forth; a curve starting backwards starts at the end.
    #[test]
    fn syllables_and_scratch() {
        let n = 44100;
        // a ramp: each sample says where it is
        let src = AudioBuf { channels: vec![(0..n).map(|i| 0.1 + 0.8 * i as f32 / n as f32).collect()], sample_rate: 44100 };
        let mut s = SamplerSettings { root: 60.0, attack_ms: 0.0, decay_ms: 0.0, sustain: 1.0, release_ms: 0.0, declick_ms: 0.0, unrendered: Unrendered::Resample, ..Default::default() };
        s.pitch.algo = crate::dsp::pitch::PitchAlgo::Resample;
        s.syllables = voicemod::split_at(&[0.5], &[]);
        let at = |x: &[f32], secs: f64| x[(secs * 44100.0) as usize];
        let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
        let whole = run(&rt, &[MidiEvent::note_on(0, 60, 127)], 1.2);
        let g = at(&whole, 0.1) / 0.18; // velocity / volume gain
        let val = |x: &[f32], secs: f64| at(x, secs) / g;
        assert!((val(&whole, 0.2) - 0.26).abs() < 0.01, "{}", val(&whole, 0.2));
        let syl = run(&rt, &[MidiEvent::slice(0, 60, 2, 0.5, 1.0), MidiEvent::note_on(0, 60, 127)], 1.2);
        // starts three quarters in, ends with the sample
        assert!((val(&syl, 0.0) - 0.7).abs() < 0.01, "{}", val(&syl, 0.0));
        assert!(val(&syl, 0.3).abs() < 1e-3, "past the syllable: {}", val(&syl, 0.3));
        let first = run(&rt, &[MidiEvent::slice(0, 60, 1, 0.0, 1.0), MidiEvent::note_on(0, 60, 127)], 1.2);
        assert!(val(&first, 0.45) > 0.4 && val(&first, 0.55).abs() < 1e-3, "the first syllable stops at the marker");
        // forward for 0.25 s, then backwards
        let mut sc = s.clone();
        sc.scratch = Scratch { on: true, time: voicemod::TimeMode::Seconds, points: vec![(0.0, 1.0), (0.25, 1.0), (0.2501, -1.0)], edge: Edge::Silence };
        let rt = SamplerRt::new(sc.clone(), prepare_source(&src, &sc));
        let x = run(&rt, &[MidiEvent::note_on(0, 60, 127)], 1.0);
        assert!((val(&x, 0.25) - 0.3).abs() < 0.01, "{}", val(&x, 0.25));
        assert!((val(&x, 0.4) - 0.18).abs() < 0.01, "{}", val(&x, 0.4));
        assert!(val(&x, 0.6).abs() < 1e-3, "back past the start: silent");
        // backwards from the start: plays from the end
        sc.scratch.points = vec![(0.0, -1.0)];
        let rt = SamplerRt::new(sc.clone(), prepare_source(&src, &sc));
        let x = run(&rt, &[MidiEvent::note_on(0, 60, 127)], 1.0);
        assert!((val(&x, 0.1) - 0.82).abs() < 0.01, "{}", val(&x, 0.1));
        // vibrato speeds and slows the readhead around the normal rate
        let mut sv = s.clone();
        sv.vibrato = Vibrato { on: true, depth_cents: 1200.0, rate_hz: 1.0, ..Default::default() };
        let rt = SamplerRt::new(sv.clone(), prepare_source(&src, &sv));
        let x = run(&rt, &[MidiEvent::note_on(0, 60, 127)], 1.0);
        assert!(val(&x, 0.25) > val(&whole, 0.25) + 0.05, "ahead after the fast half");
    }

    fn zero_cross_hz(x: &[f32], a: f64, b: f64) -> f64 {
        let x = &x[(a * 44100.0) as usize..(b * 44100.0) as usize];
        x.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64 / (b - a)
    }

    /// Renders with every key waited for; `events` at their offsets (samples).
    fn offline(s: &SamplerSettings, src: &AudioBuf, events: &[MidiEvent], secs: f64) -> [Vec<f32>; 2] {
        let rt = SamplerRt::new(s.clone(), prepare_source(src, s));
        let n = (44100.0 * secs) as usize;
        let (mut l, mut r) = (vec![0.0f32; n], vec![0.0f32; n]);
        let mut v = SamplerVoices { spb: 0.5, offline: true, ..Default::default() };
        let mut t = 0;
        while t < n {
            let e = (t + 512).min(n);
            let ev: Vec<MidiEvent> = events.iter().filter(|x| (t..e).contains(&(x.offset as usize))).map(|x| MidiEvent { offset: x.offset - t as u32, ..*x }).collect();
            v.render(&rt, &ev, [&mut l[t..e], &mut r[t..e]], 44100.0);
            t = e;
        }
        [l, r]
    }

    fn clean() -> SamplerSettings {
        SamplerSettings { root: 60.0, declick_ms: 1.0, release_ms: 5.0, vel_sens: 0.0, ..Default::default() }
    }

    /// Fit the note and To beats: every pitch engine's keys last exactly as long, on pitch.
    #[test]
    fn stretched_to_a_length() {
        let src = tone(44100, 0.4);
        for algo in [PitchAlgo::Resample, PitchAlgo::RubberBand, PitchAlgo::Psola, PitchAlgo::VoiceWorld] {
            for (mode, secs) in [(StretchMode::Note, 0.9), (StretchMode::Beats, 1.0), (StretchMode::Note, 0.25)] {
                let mut s = clean();
                s.pitch.algo = algo;
                s.stretch.mode = mode;
                s.stretch.beats = 2.0;
                for key in [60, 67] {
                    let ev = [MidiEvent::slice(0, key, 0, 0.0, if mode == StretchMode::Note { secs } else { 5.0 }), MidiEvent::note_on(0, key, 127)];
                    let [x, _] = offline(&s, &src, &ev, 1.5);
                    let end = x.iter().rposition(|v| v.abs() > 0.02).unwrap() as f64 / 44100.0;
                    assert!((end - secs).abs() < 0.05, "{algo:?} {mode:?} key {key}: ends at {end}, not {secs}");
                    let hz = zero_cross_hz(&x, secs * 0.3, secs * 0.7);
                    let want = 261.63 * 2f64.powf((key as f64 - 60.0) / 12.0);
                    assert!((hz / want - 1.0).abs() < 0.03, "{algo:?} {mode:?} key {key}: {hz} Hz, not {want}");
                }
            }
        }
        let mut s = clean();
        (s.stretch.mode, s.stretch.amount) = (StretchMode::Amount, 2.0);
        assert_eq!(prepare_source(&src, &s).len(), 2 * src.len());
    }

    /// Many keys at once give the same sound as one at a time, whatever the engine.
    #[test]
    fn keys_side_by_side_sound_the_same() {
        // (a sound of its own, so no other test has rendered it)
        let mut src = tone(44100, 0.35);
        let mut rng = crate::dsp::stretch::Rng(77);
        src.channels[0].iter_mut().for_each(|v| *v += rng.bi() * 0.02);
        src.channels.push(src.channels[0].iter().map(|v| v * 0.7).collect());
        for algo in PitchAlgo::ALL.into_iter().filter(|a| *a != PitchAlgo::Resample && a.live().is_none()) {
            let mut s = clean();
            s.pitch.algo = algo;
            let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
            for k in 55..67 {
                rt.request(k);
            }
            while rt.pending() > 0 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert_eq!(rt.cached(), 12, "{algo:?}");
            for k in [55, 58, 66] {
                let alone = rt.inner.render(&rt.inner.source, (k, 0));
                assert!(rt.rendered((k, 0)).unwrap().channels == alone.channels, "{algo:?} key {k}");
            }
        }
    }

    /// Keys ahead of time aren't waited for, a played one jumps the queue, and a sampler with
    /// settings used before has its renders at once.
    #[test]
    fn renders_are_ranked_and_kept() {
        let mut p = HashMap::new();
        let k = (60, 0);
        assert!(raise(&mut p, k, Rank::Ahead) && !raise(&mut p, k, Rank::Ahead));
        assert!(raise(&mut p, k, Rank::Now) && !raise(&mut p, k, Rank::Needed));
        assert!(matches!(p[&k], Asked::Waiting(Rank::Now)));
        p.insert(k, Asked::Rendering(Rank::Ahead));
        assert!(!raise(&mut p, k, Rank::Now) && matches!(p[&k], Asked::Rendering(Rank::Now)));

        let mut src = tone(44100, 0.31);
        src.channels[0][5] = 0.123;
        let mut s = clean();
        s.pitch.algo = PitchAlgo::Spectral;
        let make = |s: &SamplerSettings| SamplerRt::new(s.clone(), prepare_source(&src, s));
        let rt = make(&s);
        rt.request_ahead(58, 62, 0.5);
        let t = std::time::Instant::now();
        while rt.cached() < 5 {
            assert!(t.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let first = rt.rendered((62, 0)).unwrap();
        drop(rt);
        // two semitones up by the root instead of the key: the same sound, not made again
        s.root = 58.0;
        let again = make(&s);
        assert!(Arc::ptr_eq(&first, &again.inner.render_kept((60, 0))));
        // sounds that are the same on both sides stay so
        src.channels.push(src.channels[0].clone());
        let both = SamplerRt::new(s.clone(), prepare_source(&src, &s)).inner.render_kept((60, 0));
        assert!(both.num_channels() == 2 && both.channels[0] == both.channels[1] && both.channels[0] == first.channels[0]);
    }

    /// Live, a length that isn't there yet plays the nearest one of its key.
    #[test]
    fn a_new_length_plays_the_nearest() {
        let src = tone(44100, 0.4);
        let mut s = clean();
        s.pitch.algo = PitchAlgo::Psola;
        s.stretch.mode = StretchMode::Note;
        let rt = SamplerRt::new(s.clone(), prepare_source(&src, &s));
        rt.request_note(62, 0.8, 0.5, 0, 0.0, Rank::Needed);
        while rt.pending() > 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let x = run(&rt, &[MidiEvent::slice(0, 62, 0, 0.0, 0.7), MidiEvent::note_on(0, 62, 127)], 0.3);
        assert!(x.iter().any(|v| v.abs() > 0.1));
        assert_eq!(rt.cached_keys(), vec![62]);
    }

    /// Glide works with every engine; a chord doesn't glide from itself; old projects keep
    /// what they had.
    #[test]
    fn glides() {
        let src = tone(44100, 3.0);
        let two = |gap: bool| {
            let mut v = vec![MidiEvent::note_on(0, 60, 127), MidiEvent::note_on(22050, 67, 127)];
            if gap {
                v.insert(1, MidiEvent::note_off(8000, 60));
            }
            v
        };
        for algo in [PitchAlgo::Resample, PitchAlgo::Psola, PitchAlgo::RubberBand] {
            for shape in GlideShape::ALL {
                let mut s = SamplerSettings { mono: true, glide_mode: GlideMode::Always, glide_shape: shape, glide_ms: 200.0, ..clean() };
                s.pitch.algo = algo;
                let [x, _] = offline(&s, &src, &two(true), 1.6);
                let (early, late) = (zero_cross_hz(&x, 0.51, 0.55), zero_cross_hz(&x, 1.35, 1.55));
                assert!((220.0..350.0).contains(&early), "{algo:?} {shape:?}: starts at {early}");
                assert!((late / 392.0 - 1.0).abs() < 0.03, "{algo:?} {shape:?}: ends at {late}");
            }
        }
        let start = |s: &SamplerSettings, gap: bool| zero_cross_hz(&offline(s, &src, &two(gap), 1.0)[0], 0.51, 0.55);
        let s = SamplerSettings { mono: true, glide_mode: GlideMode::Overlap, glide_ms: 200.0, ..clean() };
        assert!(start(&s, false) < 350.0 && start(&s, true) > 365.0, "only overlapping notes");
        // chords in poly start at their pitches
        let s = SamplerSettings { glide_mode: GlideMode::Always, glide_ms: 500.0, ..clean() };
        let [x, _] = offline(&s, &src, &[MidiEvent::note_on(0, 60, 127), MidiEvent::note_on(0, 67, 127), MidiEvent::note_off(1, 60)], 0.4);
        let hz = zero_cross_hz(&x, 0.05, 0.3);
        assert!((hz / 392.0 - 1.0).abs() < 0.03, "{hz}");
        // a project from before the switch
        let old = |mono: bool, algo: PitchAlgo| {
            let mut v = serde_json::to_value(SamplerSettings { mono, pitch: PitchParams { algo, ..Default::default() }, ..clean() }).unwrap();
            for k in ["glide_mode", "glide_shape", "stretch", "legato", "pitch_env", "unison", "chance", "channels", "hold_ms", "loop_fade", "loop_exit", "drive", "fade_in", "fade_out", "filter_env"] {
                assert!(v.as_object_mut().unwrap().remove(k).is_some());
            }
            let mut s: SamplerSettings = serde_json::from_value(v).unwrap();
            s.sync_interp();
            s.glide_mode
        };
        assert_eq!(old(true, PitchAlgo::Resample), GlideMode::Sounding);
        assert_eq!(old(true, PitchAlgo::RubberBand), GlideMode::Off);
        assert_eq!(old(false, PitchAlgo::Resample), GlideMode::Off);
    }

    /// Legato carries on through the sample, without a click, and lets go with the last key.
    #[test]
    fn legato_carries_on() {
        let n = 44100;
        let src = AudioBuf { channels: vec![(0..n).map(|i| 0.1 + 0.8 * i as f32 / n as f32).collect()], sample_rate: 44100 };
        let mut s = SamplerSettings { mono: true, legato: true, ..clean() };
        let ev = [MidiEvent::note_on(0, 60, 127), MidiEvent::note_on(13230, 60, 127), MidiEvent::note_off(22050, 60)];
        let [x, _] = offline(&s, &src, &ev, 1.0);
        assert!((x[17640] - 0.42).abs() < 0.01, "{}", x[17640]);
        assert!(x[13000..14000].windows(2).all(|w| (w[1] - w[0]).abs() < 0.005), "a click at the change");
        assert!(x[23000].abs() < 1e-3, "still sounds");
        s.legato = false;
        assert!((offline(&s, &src, &ev, 1.0)[0][17640] - 0.18).abs() < 0.01);
    }

    #[test]
    fn envelopes_hold_and_drive() {
        let src = tone(44100, 3.0);
        let on = [MidiEvent::note_on(0, 60, 127)];
        let mut s = clean();
        s.pitch_env = ModEnv { on: true, amount: 12.0, attack_ms: 0.0, decay_ms: 300.0, sustain: 0.0, release_ms: 0.0 };
        let [x, _] = offline(&s, &src, &on, 1.0);
        assert!(zero_cross_hz(&x, 0.0, 0.03) > 460.0 && (zero_cross_hz(&x, 0.5, 0.9) / 261.63 - 1.0).abs() < 0.02);
        // held at full level, then down
        let s = SamplerSettings { hold_ms: 300.0, decay_ms: 100.0, sustain: 0.0, ..clean() };
        let [x, _] = offline(&s, &src, &on, 1.0);
        assert!(peak(&x, 44100.0, 200.0, 290.0) > 0.45 && peak(&x, 44100.0, 450.0, 600.0) < 1e-3);
        // the filter opens for the start of the note only
        let mut s = clean();
        s.filter = SamplerFilter { on: true, cutoff_hz: 40.0, steep: true, ..Default::default() };
        let [x, _] = offline(&s, &src, &on, 1.0);
        let shut = peak(&x, 44100.0, 10.0, 60.0);
        s.filter_env = ModEnv { on: true, amount: 6.0, decay_ms: 200.0, ..Default::default() };
        let [x, _] = offline(&s, &src, &on, 1.0);
        assert!(peak(&x, 44100.0, 10.0, 60.0) > 5.0 * shut && peak(&x, 44100.0, 600.0, 900.0) < 0.05);
        // drive keeps half level where it was and adds harmonics
        let s = SamplerSettings { drive: 0.6, ..clean() };
        let [x, _] = offline(&s, &src, &on, 0.5);
        assert!((peak(&x, 44100.0, 100.0, 400.0) - 0.5).abs() < 0.03);
        let rms = (x[8000..16000].iter().map(|v| v * v).sum::<f32>() / 8000.0).sqrt();
        assert!(rms > 0.42, "squarer than a sine: {rms}");
    }

    /// The jump of a loop that doesn't fit is gone with a crossfade, also when the loop is
    /// the whole sample; leaving the loop plays the end.
    #[test]
    fn loops_fade_and_let_go() {
        let n = 22050;
        let src = AudioBuf { channels: vec![(0..n).map(|i| i as f32 / n as f32 - 0.5).collect()], sample_rate: 44100 };
        let on = [MidiEvent::note_on(0, 60, 127), MidiEvent::note_off(66150, 60)];
        let jump = |s: &SamplerSettings| offline(s, &src, &on, 1.4)[0][500..].windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
        for (a, b) in [(0.0, 1.0), (0.3, 0.8)] {
            let mut s = SamplerSettings { loop_mode: LoopMode::Forward, loop_start: a, loop_end: b, ..clean() };
            assert!(jump(&s) > 0.3);
            s.loop_fade = 0.3;
            assert!(jump(&s) < 0.01, "{a}-{b}: {}", jump(&s));
        }
        let s = SamplerSettings { loop_mode: LoopMode::Forward, loop_start: 0.2, loop_end: 0.4, loop_exit: true, release_ms: 5000.0, ..clean() };
        let [x, _] = offline(&s, &src, &[MidiEvent::note_on(0, 60, 127), MidiEvent::note_off(22050, 60)], 1.4);
        assert!(x[..22050].iter().all(|v| *v <= 0.0), "past the loop before the key was let go");
        assert!(x[22050..].iter().any(|v| *v > 0.3), "the end never played");
    }

    /// A ping-pong loop turns without a corner when it fades, from its first pass on, also when
    /// the loop is the whole sample and when it is left.
    #[test]
    fn ping_pong_turns_smoothly() {
        let n = 22050;
        let src = AudioBuf { channels: vec![(0..n).map(|i| i as f32 / n as f32 - 0.5).collect()], sample_rate: 44100 };
        for (a, b) in [(0.0, 1.0), (0.3, 0.6)] {
            for exit in [false, true] {
                let mut s = SamplerSettings { loop_mode: LoopMode::PingPong, loop_start: a, loop_end: b, loop_exit: exit, release_ms: 5000.0, ..clean() };
                let on = [MidiEvent::note_on(0, 60, 127), MidiEvent::note_off(40000, 60)];
                // the sharpest change of direction (the start's own fade and the let-go aside)
                let corner = |s: &SamplerSettings| {
                    let x = &offline(s, &src, &on, 0.88)[0];
                    x[200..].windows(3).map(|w| (w[2] - 2.0 * w[1] + w[0]).abs()).fold(0.0, f32::max)
                };
                let sharp = corner(&s);
                s.loop_fade = 0.2;
                let round = corner(&s);
                assert!(sharp > 5e-5 && round < sharp / 10.0, "{a}-{b} exit {exit}: {sharp} -> {round}");
            }
        }
    }

    /// Unison spreads and counts as one note; chance differs from note to note and repeats.
    #[test]
    fn unison_voices_and_chance() {
        let src = tone(44100, 2.0);
        let mut s = clean();
        s.unison = Unison { voices: 4, detune_cents: 30.0, width: 1.0 };
        s.max_voices = 1;
        let on = [MidiEvent::note_on(0, 60, 127)];
        let [l, r] = offline(&s, &src, &on, 1.0);
        assert!(l.iter().zip(&r).any(|(a, b)| (a - b).abs() > 0.05), "not wide");
        assert!(peak(&l, 44100.0, 500.0, 900.0) > 0.1);
        let mut s = clean();
        s.chance = Chance { volume_db: 12.0, ..Default::default() };
        let ev: Vec<MidiEvent> = (0..4).flat_map(|i| [MidiEvent::note_on(i * 11025, 60, 127), MidiEvent::note_off(i * 11025 + 8000, 60)]).collect();
        let [x, _] = offline(&s, &src, &ev, 1.0);
        let p: Vec<f32> = (0..4).map(|i| peak(&x, 44100.0, i as f64 * 250.0 + 50.0, i as f64 * 250.0 + 150.0)).collect();
        assert!(p.windows(2).any(|w| (w[0] / w[1] - 1.0).abs() > 0.05), "{p:?}");
        assert_eq!(x, offline(&s, &src, &ev, 1.0)[0]);
    }

    /// A click started again at the pitch of each key is that pitch, whatever the sample's.
    #[test]
    fn the_sample_as_an_oscillator() {
        let src = tone(44100, 0.4);
        let mut s = SamplerSettings { osc: crate::daw::pulse::Osc { on: true, ..Default::default() }, keytrack: false, one_shot: true, ..clean() };
        // where each wave starts: the sine jumps back to its start
        let ev = |key: u8, bend: f64| [MidiEvent::note_on(0, key, 127), MidiEvent::tuning(0, key, bend), MidiEvent::note_off(44100, key)];
        for (key, bend, octave, hz) in [(57u8, 0.0, 0, 220.0), (57, 12.0, 0, 440.0), (69, 0.0, -1, 220.0), (69, -0.5, 0, 427.47)] {
            s.osc.octave = octave;
            let [x, _] = offline(&s, &src, &ev(key, bend), 1.2);
            // (what repeats: the best shift around one wave)
            let w = &x[4000..40000];
            let at = |lag: usize| w[..w.len() - lag].iter().zip(&w[lag..]).map(|(a, b)| ((a - b) as f64).powi(2)).sum::<f64>();
            let waves = 10;
            let want = 44100.0 / hz * waves as f64;
            let best = (want as usize - 40..want as usize + 40).min_by(|a, b| at(*a).total_cmp(&at(*b))).unwrap();
            assert!((best as f64 - want).abs() <= 1.0, "key {key} by {bend}: {best} for {want}");
            // ends with the key, though the sampler is one-shot
            assert!(level(&x[46000..]) < 1e-6);
        }
        // a sound shorter than a wave leaves the rest silent, and starts again
        (s.osc.octave, s.osc.length) = (-4, 0.1);
        let [x, _] = offline(&s, &src, &ev(69, 0.0), 1.2);
        let wave = (44100.0 / 27.5) as usize;
        for i in 1..20 {
            let p = i * 44100 * 2 / 55;
            assert!(level(&x[p + 5..p + wave / 12]) > 0.05 && level(&x[p + wave / 8..p + wave - 10]) < 1e-6, "wave {i}");
        }
        // it is a playback setting: heard at once, with the renders there are
        assert_eq!(s.render_key(), SamplerSettings { osc: Default::default(), ..s.clone() }.render_key());
    }

    /// Settings no one would choose (projects and MCP can hold them) make no NaN and no panic.
    #[test]
    fn wild_settings() {
        let src = tone(44100, 0.3);
        for w in [f64::NAN, f64::INFINITY, -1e12, 1e12] {
            let mut s = clean();
            s.osc = crate::daw::pulse::Osc { on: w > 0.0, octave: i32::MIN, length: w };
            (s.drive, s.loop_fade, s.hold_ms, s.fade_in, s.fade_out) = (w, w, w, w, w);
            s.pitch_env = ModEnv { on: true, amount: w.clamp(-96.0, 96.0), attack_ms: w, decay_ms: w, sustain: w, release_ms: w };
            s.unison = Unison { voices: 1000, detune_cents: 50.0, width: w };
            s.chance = Chance { pitch_cents: w, start_ms: w, volume_db: w, pan: w };
            s.stretch.mode = StretchMode::Beats;
            s.stretch.beats = w;
            s.loop_mode = LoopMode::Forward;
            let [x, _] = offline(&s, &src, &[MidiEvent::note_on(0, 60, 127), MidiEvent::note_off(9000, 60)], 0.4);
            assert!(x.iter().all(|v| v.is_finite()), "{w}");
        }
    }
}

#[cfg(test)]
mod speed {
    use super::*;

    /// How long keys take (`KARVUS_BENCH=FILE`: a real sample): one key, then two octaves.
    /// `cargo test --release render_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn render_speed() {
        let buf = std::env::var("KARVUS_BENCH").ok().and_then(|p| crate::audio::load_file(std::path::Path::new(&p)).ok()).map(|x| x.0).unwrap_or_else(|| {
            let x: Vec<f32> = (0..44100).map(|i| (1..12).map(|h| (i as f32 * 220.0 * h as f32 * std::f32::consts::TAU / 44100.0).sin() / h as f32).sum::<f32>() * 0.2).collect();
            AudioBuf { channels: vec![x.clone(), x], sample_rate: 44100 }
        });
        println!("{:.2} s, {} channels, the same: {}", buf.duration_secs(), buf.num_channels(), buf.channels.windows(2).all(|c| c[0] == c[1]));
        let wait = |rt: &SamplerRt| {
            while rt.pending() > 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        for algo in PitchAlgo::ALL {
            for per_note in [false, true] {
                let mut s = SamplerSettings { root: 60.0, ..Default::default() };
                s.pitch.algo = algo;
                if per_note {
                    s.stretch.mode = StretchMode::Note;
                }
                if !s.needs_render() {
                    continue;
                }
                let rt = SamplerRt::new(s.clone(), prepare_source(&buf, &s));
                let ask = |k: u8| rt.request_note(k, if per_note { 0.3 + (k % 5) as f64 * 0.17 } else { 0.0 }, 0.5, 0, 0.0, Rank::Needed);
                let t = std::time::Instant::now();
                ask(64);
                wait(&rt);
                let one = t.elapsed();
                let t = std::time::Instant::now();
                for k in 48..72 {
                    ask(k);
                }
                wait(&rt);
                println!("{:<28}{:<10} one {:>6.0} ms   24 keys {:>6.0} ms", algo.label(), if per_note { "per note" } else { "" }, one.as_secs_f64() * 1e3, t.elapsed().as_secs_f64() * 1e3);
            }
        }
        for engine in 0..5 {
            let mut s = SamplerSettings { root: 60.0, flatten: true, ..Default::default() };
            s.prep.engine = engine;
            s.pitch.algo = PitchAlgo::RubberBand;
            let t = std::time::Instant::now();
            let _ = prepare_source(&buf, &s);
            println!("flatten {:<28} {:>6.0} ms", Prep::ENGINES[engine as usize], t.elapsed().as_secs_f64() * 1e3);
        }
    }
}
