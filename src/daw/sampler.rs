//! The sampler instrument. Every key can be pitched with any of the pitch algorithms
//! (resample/varispeed, stretch+resample with any stretch algorithm incl. WSOLA and
//! Rubber Band, PSOLA, spectral with formant control, frequency shift, Rubber Band).
//!
//! Non-realtime algorithms are rendered per key in a background thread and cached. Until a
//! key is ready it stays silent (or, if asked, previews with realtime resampling, which
//! ignores the pitch algorithm). Offline renders (export) wait for every key.

use super::automation::SParam;
use super::voicemod::{self, Edge, Scratch, Syllable, Vibrato};
use crate::audio::AudioBuf;
use crate::dsp::notes::midi_to_hz;
use crate::dsp::pitch::{shift_constant, PitchAlgo, PitchParams};
use crate::dsp::resample::{read, Interp};
use crate::dsp::tune::{Correction, OctaveMode, Target, TuneSettings};
use crate::plugins::MidiEvent;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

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
}

impl FilterMode {
    pub const ALL: [FilterMode; 3] = [FilterMode::LowPass, FilterMode::HighPass, FilterMode::BandPass];
    pub fn label(self) -> &'static str {
        match self {
            FilterMode::LowPass => "Low pass",
            FilterMode::HighPass => "High pass",
            FilterMode::BandPass => "Band pass",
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
}

impl Default for SamplerFilter {
    fn default() -> Self {
        Self { on: false, mode: FilterMode::LowPass, cutoff_hz: 20000.0, reso: 0.0 }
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
        }
    }
}

impl SamplerSettings {
    /// Preparing the source takes a while (flatten / clean-up): it's done in the background.
    pub fn slow_prep(&self) -> bool {
        self.flatten || self.prep.cleanup.active()
    }

    /// In Resample mode, live playback uses the interpolation picked in the pitch settings.
    pub fn sync_interp(&mut self) {
        if self.pitch.algo == PitchAlgo::Resample {
            self.interp = self.pitch.interp;
        }
    }

    /// Settings that change the prepared source (trim/reverse/flatten) or per-key renders.
    pub fn render_key(&self) -> String {
        format!(
            "{:?}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.pitch, self.root, self.transpose, self.fine_cents, self.keytrack, self.flatten, self.flatten_strength,
            self.flatten_retune_ms, self.flatten_keep_vibrato, self.start, self.end
        ) + &format!("|{}|{:?}", self.reverse, self.prep)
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
        self.pitch.algo != PitchAlgo::Resample
    }
}

/// Prepare the sample: trim, reverse, optionally flatten onto the root pitch.
pub fn prepare_source(sample: &AudioBuf, s: &SamplerSettings) -> AudioBuf {
    let n = sample.len();
    let a = ((s.start.clamp(0.0, 1.0)) * n as f64) as usize;
    let b = ((s.end.clamp(0.0, 1.0)) * n as f64) as usize;
    let (a, b) = (a.min(b), b.max(a));
    let mut buf = sample.slice(a, b.max(a + 1).min(n));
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

struct Inner {
    settings: SamplerSettings,
    source: Arc<AudioBuf>,
    cache: Mutex<HashMap<u8, Arc<AudioBuf>>>,
    pending: Mutex<HashSet<u8>>,
}

/// Immutable, shareable realtime state of one sampler configuration.
pub struct SamplerRt {
    inner: Arc<Inner>,
    /// Playback settings (envelope, loop, volume...); may differ from the render settings
    /// only in fields that don't affect the rendered audio.
    play: SamplerSettings,
    tx: Mutex<Sender<u8>>,
    pub key: String,
}

impl SamplerRt {
    pub fn new(settings: SamplerSettings, source: AudioBuf) -> Arc<Self> {
        let key = settings.render_key();
        let inner = Arc::new(Inner {
            settings,
            source: Arc::new(source),
            cache: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashSet::new()),
        });
        let (tx, rx) = channel::<u8>();
        let worker = inner.clone();
        std::thread::Builder::new()
            .name("sampler-render".into())
            .spawn(move || {
                while let Ok(k) = rx.recv() {
                    if worker.cache.lock().contains_key(&k) {
                        continue;
                    }
                    let r = worker.settings.ratio(k);
                    let out = if (r - 1.0).abs() < 1e-6 && worker.settings.pitch.formant_shift == 0.0 {
                        (*worker.source).clone()
                    } else {
                        shift_constant(&worker.source, r, &worker.settings.pitch)
                    };
                    worker.cache.lock().insert(k, Arc::new(out));
                    worker.pending.lock().remove(&k);
                }
            })
            .ok();
        let play = inner.settings.clone();
        Arc::new(Self { inner, play, tx: Mutex::new(tx), key })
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
        Arc::new(Self { inner: self.inner.clone(), play, tx: Mutex::new(self.tx.lock().clone()), key: self.key.clone() })
    }

    /// `play`'s playback settings with this render's render fields: what
    /// `with_play_settings` would play (compare it with `settings()` before building one).
    pub fn merged(&self, mut play: SamplerSettings) -> SamplerSettings {
        let r = &self.inner.settings;
        play.pitch = r.pitch.clone();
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
        play
    }

    pub fn settings(&self) -> &SamplerSettings {
        &self.play
    }
    pub fn source(&self) -> &Arc<AudioBuf> {
        &self.inner.source
    }

    /// Ask the worker to render a key (no-op for realtime algorithms / already cached).
    pub fn request(&self, key: u8) {
        if !self.inner.settings.needs_render() || !self.inner.settings.keytrack && key != 60 {
            if self.inner.settings.needs_render() && !self.inner.settings.keytrack {
                self.request_raw(60);
            }
            return;
        }
        self.request_raw(key);
    }

    fn request_raw(&self, key: u8) {
        if let Some(c) = self.inner.cache.try_lock() {
            if c.contains_key(&key) {
                return;
            }
        }
        if let Some(mut p) = self.inner.pending.try_lock() {
            if !p.insert(key) {
                return;
            }
        } else {
            return;
        }
        if let Some(tx) = self.tx.try_lock() {
            let _ = tx.send(key);
        }
    }

    /// Keys that already have a rendered buffer.
    pub fn cached_keys(&self) -> Vec<u8> {
        self.inner.cache.try_lock().map(|c| c.keys().copied().collect()).unwrap_or_default()
    }

    pub fn pending(&self) -> usize {
        self.inner.pending.lock().len()
    }
    pub fn cached(&self) -> usize {
        self.inner.cache.lock().len()
    }

    /// Block until a key is rendered (offline renders only), up to 2 minutes.
    pub fn wait_rendered(&self, key: u8) -> Option<Arc<AudioBuf>> {
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < 120 {
            if let Some(b) = self.rendered(key) {
                return Some(b);
            }
            self.request(key);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    }

    /// Rendered buffer for a key if available (never blocks).
    fn rendered(&self, key: u8) -> Option<Arc<AudioBuf>> {
        let k = if self.inner.settings.keytrack { key } else { 60 };
        self.inner.cache.try_lock().and_then(|c| c.get(&k).cloned())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Attack,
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
    target_step: f64,
    /// Pitch bend from slide notes, as a speed factor.
    bend: f64,
    dir: f64,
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
    /// Filter state per channel (two integrators of the state-variable filter).
    filt: [[f32; 2]; 2],
    /// The sub-sampler it plays (0: the main sample).
    sub: u8,
}

/// Sub-samplers per sampler (note `sub` 1..=MAX_SUBS).
pub const MAX_SUBS: usize = 15;

/// Per-track voice allocator (lives on the audio thread).
#[derive(Default)]
pub struct SamplerVoices {
    voices: Vec<Voice>,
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
    smooth: [Option<[f64; 4]>; MAX_SUBS + 1],
    /// Per-sample values of one span: (gain factor, pan left, pan right, pitch factor, filter g).
    span: Vec<[f32; 5]>,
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
            }
        }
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
        let mut rendered = rt.rendered(key);
        if s.needs_render() && rendered.is_none() {
            rt.request(key);
            if self.offline {
                rendered = rt.wait_rendered(key);
            } else if s.unrendered == Unrendered::Silent {
                return;
            }
        }
        let (buf, step) = match (s.needs_render(), rendered) {
            (true, Some(b)) => {
                let st = b.sample_rate as f64 / out_sr;
                (b, st)
            }
            _ => {
                rt.request(key);
                let src = rt.source().clone();
                let st = ratio * src.sample_rate as f64 / out_sr;
                (src, st)
            }
        };
        let len = buf.len() as f64;
        let vel_gain = 1.0 - s.vel_sens * (1.0 - vel as f64 / 127.0);
        let gain = (10f64.powf(s.volume_db / 20.0) * vel_gain) as f32;
        let mut prev_step = None;
        if s.mono || s.cut_itself {
            for v in self.voices.iter_mut() {
                if v.cut.is_none() && v.stage != Stage::Done {
                    prev_step = Some(v.step);
                    v.cut = Some(1.0);
                }
            }
        }
        let max = s.max_voices.max(1);
        let live = self.voices.iter().filter(|v| v.cut.is_none()).count();
        if live >= max {
            if let Some(v) = self.voices.iter_mut().find(|v| v.cut.is_none()) {
                v.cut = Some(1.0);
            }
        }
        let (attack_ms, decay_ms) = (self.param(s, SParam::Attack), self.param(s, SParam::Decay));
        let (fa, fb) = s.syllable_span(syl);
        let (lo, hi) = (fa * len, (fb * len).max(fa * len + 1.0).min(len));
        let start = self.param(s, SParam::Start).clamp(0.0, 0.999);
        let pos = lo + (off + start * (1.0 - off)) * (hi - lo);
        // a syllable loops inside itself
        let (la, lb) = if syl > 0 { (lo, hi) } else { (s.loop_start.clamp(0.0, 1.0) * len, s.loop_end.clamp(0.0, 1.0) * len) };
        let spb = if self.spb > 0.0 { self.spb } else { 0.5 };
        // a note of unknown length (played live) takes the part's own length
        let note_len = if note_len > 0.0 { note_len } else { (hi - pos) / (step * out_sr).max(1e-9) };
        let unit = s.scratch.unit(note_len, spb);
        // a scratch that starts backwards starts from the far end
        let pos = if s.scratch.active() && s.scratch.rate(0.0, unit) < 0.0 { (lo + hi - pos - 1.0).max(lo) } else { pos };
        let glide_ms = self.param(s, SParam::Glide);
        let start_step = if s.mono && glide_ms > 0.0 && !s.needs_render() { prev_step.unwrap_or(step) } else { step };
        self.voices.push(Voice {
            key,
            buf,
            pos,
            step: start_step,
            target_step: step,
            bend: 1.0,
            dir: 1.0,
            gain,
            stage: if attack_ms > 0.0 { Stage::Attack } else if decay_ms > 0.0 { Stage::Decay } else { Stage::Sustain },
            env: if attack_ms > 0.0 { 0.0 } else { 1.0 },
            cut: None,
            fade_in: if s.declick_ms > 0.0 && attack_ms <= 0.0 { 0.0 } else { 1.0 },
            released_by_noteoff: false,
            loop_a: la.min(lb),
            loop_b: lb.max(la + 16.0).min(len),
            lo,
            hi,
            t: 0.0,
            unit,
            filt: [[0.0; 2]; 2],
            sub,
        });
        if self.voices.len() > 256 {
            self.voices.remove(0);
        }
    }

    fn note_off<'a>(&mut self, rt_of: &dyn Fn(u8) -> Option<&'a SamplerRt>, key: u8) {
        for v in self.voices.iter_mut() {
            if v.key == key && !v.released_by_noteoff && v.cut.is_none() {
                v.released_by_noteoff = true;
                let Some(rt) = rt_of(v.sub) else {
                    v.stage = Stage::Release;
                    continue;
                };
                let s = rt.settings();
                if !s.one_shot || s.loop_mode != LoopMode::Off || s.scratch.active() {
                    v.stage = Stage::Release;
                }
            }
        }
    }

    /// Render `out.len()` frames (adds into out), handling events at their offsets.
    #[cfg(test)]
    pub fn render(&mut self, rt: &SamplerRt, events: &[MidiEvent], out: [&mut [f32]; 2], out_sr: f64) {
        self.render_with(&|i| if i == 0 { Some(rt) } else { None }, events, out, out_sr)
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
                    for v in self.voices.iter_mut().filter(|v| v.key == e.d1 && v.cut.is_none()) {
                        v.bend = b;
                    }
                } else if e.status & 0xF0 == 0xB0 && (e.d1 == 123 || e.d1 == 120) {
                    self.all_off();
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
            t = next;
        }
        self.voices.retain(|v| v.stage != Stage::Done);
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
        let (vib, scr) = (vibrato.active(), s.scratch.active());
        // the modulated values, smoothed over ~5 ms, sample by sample
        let target = [
            10f64.powf((self.param(s, SParam::Volume) - s.volume_db) / 20.0),
            self.param(s, SParam::Pan).clamp(-1.0, 1.0),
            2f64.powf(self.param(s, SParam::Pitch) / 12.0),
            self.param(s, SParam::Cutoff).clamp(20.0, out_sr * 0.49),
        ];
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
            self.span.resize(n, [0.0; 5]);
        }
        for i in 0..n {
            for j in 0..3 {
                cur[j] += (target[j] - cur[j]) * a;
            }
            // the cutoff glides in octaves
            cur[3] *= (target[3] / cur[3].max(1.0)).powf(a);
            let pan = cur[1] as f32;
            let g = if filter_on { (std::f64::consts::PI * cur[3] / out_sr).tan() as f32 } else { 0.0 };
            self.span[i] = [cur[0] as f32, (1.0 - pan).min(1.0), (1.0 + pan).min(1.0), cur[2] as f32, g];
        }
        self.smooth[sub as usize] = Some(cur);
        let mode = s.filter.mode;
        // one state-variable filter step (per channel)
        let svf = |st: &mut [f32; 2], x: f32, g: f32| -> f32 {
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
            }
        };
        let span = &self.span;
        for v in self.voices.iter_mut().filter(|v| v.sub == sub) {
            let nch = v.buf.num_channels().max(1);
            for i in 0..n {
                if v.stage == Stage::Done {
                    break;
                }
                let [gm, pl, pr, pitch, fg] = span[i];
                match v.stage {
                    Stage::Attack => {
                        v.env += att;
                        if v.env >= 1.0 {
                            v.env = 1.0;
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
                let g = g as f32 * v.gain * gm;
                let mut step = v.step * v.bend * pitch as f64;
                if vib {
                    step *= vibrato.ratio(v.t, spb);
                }
                let mut out = |v: &mut Voice, a: f32, b: f32| {
                    let (a, b) = if filter_on { (svf(&mut v.filt[0], a, fg), svf(&mut v.filt[1], b, fg)) } else { (a, b) };
                    l[i] += a * g * pl;
                    r[i] += b * g * pr;
                };
                if scr {
                    // the curve drives the readhead; the edge mode decides what lies outside
                    let rate = s.scratch.rate(v.t, v.unit);
                    if let Some(p) = voicemod::fold(v.pos, v.lo, v.hi - 1.0, s.scratch.edge) {
                        let st = step * rate.abs().max(0.05);
                        let a = read(&v.buf.channels[0], p, s.interp, st);
                        let b = if nch > 1 { read(&v.buf.channels[1], p, s.interp, st) } else { a };
                        out(v, a, b);
                    }
                    v.step += (v.target_step - v.step) * glide;
                    v.pos += step * rate;
                    v.t += dt;
                    // past the end of the curve, moving out of the part for good: finished
                    if s.scratch.edge == Edge::Silence && v.t > v.unit * s.scratch.points.last().map(|p| p.0).unwrap_or(0.0) && ((rate >= 0.0 && v.pos >= v.hi - 1.0) || (rate <= 0.0 && v.pos < v.lo)) {
                        v.stage = Stage::Done;
                    }
                    continue;
                }
                let a = read(&v.buf.channels[0], v.pos, s.interp, step);
                let b = if nch > 1 { read(&v.buf.channels[1], v.pos, s.interp, step) } else { a };
                out(v, a, b);
                v.step += (v.target_step - v.step) * glide;
                v.pos += step * v.dir;
                v.t += dt;
                match s.loop_mode {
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
}
