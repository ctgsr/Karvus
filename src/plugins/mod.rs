//! Plugin hosting: VST2, VST3, CLAP, LV2, LADSPA and JSFX scripts, plus Karvus's own built-in devices (`builtin`),
//! which implement the same `Plugin` trait. Native plugin editors are embedded in X11 / Win32
//! windows (works under XWayland too).

pub mod builtin;
pub mod clap;
pub mod db;
pub mod jsfx;
pub mod ladspa;
pub mod lv2;
pub mod missing;
pub mod mts;
pub mod copies;
pub mod rawmidi;
pub mod ports;
pub mod vst2;
pub mod vst3;
pub mod editor;
#[cfg(windows)]
pub mod win32win;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
pub mod x11win;

use crate::audio::AudioBuf;
use anyhow::Result;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Format {
    Vst2,
    Vst3,
    Clap,
    /// `path` is the bundle, `sub_id` the plugin's URI.
    Lv2,
    /// `sub_id` is the plugin's label.
    Ladspa,
    /// A script in REAPER's effect language.
    Jsfx,
    /// Karvus's own devices (`builtin`): `sub_id` is the device id.
    Builtin,
}

impl Format {
    /// The formats that come from files, the most capable first.
    pub const FILES: [Format; 6] = [Format::Clap, Format::Vst3, Format::Vst2, Format::Lv2, Format::Jsfx, Format::Ladspa];
    /// The format of a plugin file by its name.
    pub fn of(path: &Path) -> Format {
        match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
            "clap" => Format::Clap,
            "vst3" => Format::Vst3,
            "lv2" => Format::Lv2,
            "jsfx" | "" => Format::Jsfx,
            _ if path.components().any(|c| c.as_os_str() == "ladspa") => Format::Ladspa,
            _ => Format::Vst2,
        }
    }
    /// Has no per-note tuning: slides reach it as pitch bend.
    pub fn bends(self) -> bool {
        matches!(self, Format::Vst2 | Format::Lv2 | Format::Ladspa | Format::Jsfx)
    }
    pub fn label(self) -> &'static str {
        match self {
            Format::Vst2 => "VST2",
            Format::Vst3 => "VST3",
            Format::Clap => "CLAP",
            Format::Lv2 => "LV2",
            Format::Ladspa => "LADSPA",
            Format::Jsfx => "JSFX",
            Format::Builtin => "Karvus",
        }
    }
    pub fn parse(s: &str) -> Format {
        match s {
            "CLAP" => Format::Clap,
            "VST3" => Format::Vst3,
            "LV2" => Format::Lv2,
            "LADSPA" => Format::Ladspa,
            "JSFX" => Format::Jsfx,
            "Karvus" => Format::Builtin,
            _ => Format::Vst2,
        }
    }
}

/// Song position and tempo, given to every plugin before each block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transport {
    pub bpm: f64,
    /// Song position at the start of the block, in beats (quarter notes).
    pub beat: f64,
    pub playing: bool,
    pub beats_per_bar: u32,
    /// Song position at the start of the block, in samples.
    pub sample_pos: u64,
    /// A render, not what is heard now.
    pub offline: bool,
}

impl Default for Transport {
    fn default() -> Self {
        Self { bpm: 120.0, beat: 0.0, playing: false, beats_per_bar: 4, sample_pos: 0, offline: false }
    }
}

impl Transport {
    /// Start of the bar containing `beat`, in beats.
    pub fn bar_start(&self) -> f64 {
        let bpb = self.beats_per_bar.max(1) as f64;
        (self.beat / bpb).floor() * bpb
    }
}

/// One loadable plugin (a file may contain several for VST3/CLAP).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PluginRef {
    pub format: Format,
    pub path: PathBuf,
    /// CLAP plugin id, VST3 class id (hex), LV2 URI or LADSPA label. None for VST2 / not yet enumerated.
    pub sub_id: Option<String>,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct ParamInfo {
    pub name: String,
    /// Normalized 0..1 current value.
    pub value: f64,
    pub default: f64,
    /// Number of discrete steps (0 = continuous).
    pub steps: u32,
}

/// A MIDI message at a sample offset inside the current block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiEvent {
    pub offset: u32,
    pub status: u8,
    pub d1: u8,
    pub d2: u8,
    /// `TUNING` events: the pitch offset of key `d1`, in 1/100 cents.
    pub tuning: i32,
}

/// Not a MIDI status: a per-key pitch offset (slide notes). Samplers bend their voices,
/// CLAP / VST3 plugins get a tuning note expression, VST2 plugins a pitch bend.
pub const TUNING: u8 = 0xF5;

/// Not a MIDI status: sent just before a note on, it tells samplers which syllable key `d1`
/// plays (`d2`, 1 = the first, 0 = the whole region), where in it to start and how long the
/// note is (see `slice` / `slice_info`). Only sampler slots receive it.
pub const SLICE: u8 = 0xF6;

/// Not a MIDI status: sent just before a note on, it tells a sampler which of its
/// sub-samplers key `d1` plays (`d2`: 0 = the main sample, 1 = the first sub-sampler…).
/// Only sampler slots receive it.
pub const SUB: u8 = 0xF7;

/// Not a MIDI status: the expression of key `d1` (`d2`: which, see `Expr`), sent after its note
/// on. An instrument starts every note without any.
pub const EXPR: u8 = 0xF4;

/// What moves in a note besides its pitch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Expr {
    /// 0..1
    Pressure,
    /// 0..1
    Slide,
    /// -1..1
    Pan,
}

impl Expr {
    pub const ALL: [Expr; 3] = [Expr::Pressure, Expr::Slide, Expr::Pan];
    pub fn name(self) -> &'static str {
        match self {
            Expr::Pressure => "Pressure",
            Expr::Slide => "Slide",
            Expr::Pan => "Pan",
        }
    }
    pub fn range(self) -> (f32, f32) {
        if self == Expr::Pan { (-1.0, 1.0) } else { (0.0, 1.0) }
    }
}

/// The expression of a voice in Karvus's own instruments, moving smoothly: a loudness factor,
/// octaves for the filter and a pan position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    to: [f32; 3],
    now: [f32; 3],
    begun: bool,
    /// It has had some.
    pub any: bool,
    /// Its slide was set.
    pub slid: bool,
}

impl Default for Touch {
    fn default() -> Self {
        Self { to: [1.0, 0.5, 0.0], now: [1.0, 0.5, 0.0], begun: false, any: false, slid: false }
    }
}

impl Touch {
    pub fn set(&mut self, e: Expr, v: f64) {
        let (lo, hi) = e.range();
        let v = if v.is_finite() { (v as f32).clamp(lo, hi) } else { return };
        self.to[e as usize] = v;
        // the note starts there
        if !self.begun {
            self.now[e as usize] = v;
        }
        self.any = true;
        self.slid |= e == Expr::Slide;
    }
    /// How far it moves in a sample, for `next`.
    pub fn speed(sr: f64) -> f32 {
        (1.0 - (-1.0 / (0.004 * sr)).exp()) as f32
    }
    /// The next sample's gains, left and right.
    #[inline]
    pub fn next(&mut self, k: f32) -> [f32; 2] {
        self.begun = true;
        if !self.any {
            return [1.0, 1.0];
        }
        for i in 0..3 {
            self.now[i] += (self.to[i] - self.now[i]) * k;
        }
        let p = self.now[2];
        [self.now[0] * (1.0 - p).min(1.0), self.now[0] * (1.0 + p).min(1.0)]
    }
    /// Octaves the slide moves the filter.
    pub fn octaves(&self) -> f32 {
        (self.now[1] - 0.5) * 8.0
    }
}

impl MidiEvent {
    pub fn expr(offset: u32, key: u8, e: Expr, v: f64) -> Self {
        Self { offset, status: EXPR, d1: key.min(127), d2: e as u8, tuning: (v * 10_000.0).round() as i32 }
    }
    pub fn is_expr(&self) -> bool {
        self.status == EXPR
    }
    pub fn expr_info(&self) -> Option<(Expr, f64)> {
        let e = Expr::ALL.get(self.d2 as usize).filter(|_| self.is_expr())?;
        Some((*e, self.tuning as f64 / 10_000.0))
    }
    /// The sub-sampler for the next note on of `key`.
    pub fn sub(offset: u32, key: u8, sub: u8) -> Self {
        Self { offset, status: SUB, d1: key.min(127), d2: sub, tuning: 0 }
    }
    pub fn is_sub(&self) -> bool {
        self.status == SUB
    }
    /// Only samplers understand it (syllables, sub-samplers).
    pub fn is_sampler_only(&self) -> bool {
        self.is_slice() || self.is_sub()
    }
    /// A syllable choice for the next note on of `key`: start `off` (0..1) into syllable
    /// `syl`, for a note `len` seconds long (0 = unknown).
    pub fn slice(offset: u32, key: u8, syl: u8, off: f32, len: f64) -> Self {
        let o = (off.clamp(0.0, 1.0) * 1023.0).round() as i32;
        let ms = ((len.max(0.0) * 1000.0).round() as i64).min((1 << 20) - 1) as i32;
        Self { offset, status: SLICE, d1: key.min(127), d2: syl, tuning: (ms << 10) | o }
    }
    pub fn is_slice(&self) -> bool {
        self.status == SLICE
    }
    /// (syllable, offset 0..1, note length in seconds or 0) of a `SLICE` event.
    pub fn slice_info(&self) -> (u8, f64, f64) {
        (self.d2, (self.tuning & 1023) as f64 / 1023.0, (self.tuning >> 10) as f64 / 1000.0)
    }
    pub fn tuning(offset: u32, key: u8, semitones: f64) -> Self {
        Self { offset, status: TUNING, d1: key.min(127), d2: 0, tuning: (semitones * 10_000.0).round() as i32 }
    }
    pub fn is_tuning(&self) -> bool {
        self.status == TUNING
    }
    pub fn semitones(&self) -> f64 {
        self.tuning as f64 / 10_000.0
    }
    /// 14-bit pitch bend, -1..1 of the bend range.
    pub fn pitch_bend(offset: u32, amount: f64) -> Self {
        let v = (8192.0 + amount.clamp(-1.0, 1.0) * 8191.0).round() as u16;
        Self { offset, status: 0xE0, d1: (v & 0x7f) as u8, d2: (v >> 7) as u8, tuning: 0 }
    }
    pub fn note_on(offset: u32, key: u8, vel: u8) -> Self {
        Self { offset, status: 0x90, d1: key.min(127), d2: vel.clamp(1, 127), tuning: 0 }
    }
    pub fn note_off(offset: u32, key: u8) -> Self {
        Self { offset, status: 0x80, d1: key.min(127), d2: 64, tuning: 0 }
    }
    pub fn all_notes_off(offset: u32) -> Self {
        Self { offset, status: 0xB0, d1: 123, d2: 0, tuning: 0 }
    }
    pub fn is_note_on(&self) -> bool {
        self.status & 0xF0 == 0x90 && self.d2 > 0
    }
    pub fn is_note_off(&self) -> bool {
        self.status & 0xF0 == 0x80 || (self.status & 0xF0 == 0x90 && self.d2 == 0)
    }
}

/// Plugins are shared between the UI thread (editor, params, activation) and the audio
/// thread (process_block) behind a mutex, so they must be Send.
pub trait Plugin: Send {
    fn name(&self) -> String;
    fn format(&self) -> Format;
    fn param_count(&mut self) -> usize;
    fn param_info(&mut self, index: usize) -> Option<ParamInfo>;
    fn set_param(&mut self, index: usize, normalized: f64);
    fn param_text(&mut self, index: usize) -> String;
    /// (inputs, outputs) of the main audio bus.
    fn main_channels(&mut self) -> (usize, usize);
    /// Instruments take MIDI and usually have no audio input.
    fn is_instrument(&mut self) -> bool;
    /// Main thread. Prepare for processing at `sample_rate`; no-op if already active at that rate.
    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()>;
    /// Main thread.
    fn deactivate(&mut self);
    /// Forget everything heard so far: echoes, tails, envelopes, held notes (not the settings).
    /// Any thread but the audio thread's, while nothing plays. VST2 and JSFX have no way to ask
    /// for this that is safe outside the main thread: those keep what they have.
    fn clear(&mut self) {}
    #[allow(dead_code)]
    fn is_active(&self) -> bool;
    /// Audio thread. Process `out[0].len()` frames (<= max_block). Input/output are stereo;
    /// mono plugins get a mixdown and their output is copied to both sides.
    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]);
    fn latency(&mut self) -> usize;
    fn has_editor(&mut self) -> bool;
    fn open_editor(&mut self) -> Result<()>;
    fn close_editor(&mut self);
    fn editor_open(&self) -> bool;
    /// Called every UI frame: pumps editor events, timers, fds.
    fn idle(&mut self);
    /// Opaque full plugin state (preset chunk) for project files.
    fn save_state(&mut self) -> Option<Vec<u8>> {
        None
    }
    fn load_state(&mut self, _data: &[u8]) -> bool {
        false
    }
    /// Load the state of one program (VST2 plugins tell it from the whole bank's).
    fn load_program(&mut self, data: &[u8]) -> bool {
        self.load_state(data)
    }
    /// The plugin's own number for a parameter, as other hosts save it.
    fn param_id(&mut self, index: usize) -> Option<u32> {
        (index < self.param_count()).then_some(index as u32)
    }
    /// A VST2 plugin's unique id and version.
    fn vst2_id(&self) -> Option<(i32, i32)> {
        None
    }
    /// It can bend one note and leave the others (by `TUNING` events); else the notes share a
    /// pitch bend.
    fn note_pitch(&mut self) -> bool {
        !self.format().bends()
    }
    /// It is several copies of one plugin, one for each note.
    fn copies(&mut self) -> Option<&mut copies::Copies> {
        None
    }
    /// Audio thread, after `process_block`: the notes and controllers the plugin made in that
    /// block (arpeggiators, sequencers) go onto `out`.
    fn made_notes(&mut self, _out: &mut Vec<MidiEvent>) {}
    /// Audio thread, before `process_block`: tempo and song position.
    fn set_transport(&mut self, _t: &Transport) {}
    /// Whether the plugin listens to a sidechain (key) input.
    fn takes_sidechain(&self) -> bool {
        false
    }
    /// Audio thread, before `process_block`: this block's sidechain signal (None: no key
    /// is routed, the plugin uses its own input).
    fn set_sidechain(&mut self, _key: Option<[&[f32]; 2]>) {}
    /// Built-in devices: their lock-free parameter / meter state, read by the UI without
    /// taking the plugin's mutex.
    fn builtin_shared(&self) -> Option<std::sync::Arc<builtin::Shared>> {
        None
    }

    /// Offline render of `input` (fresh state), appending `tail` seconds of silence.
    fn process(&mut self, input: &AudioBuf, tail_secs: f32) -> Result<AudioBuf> {
        self.process_with_events(input, tail_secs, &[])
    }

    /// Offline render with MIDI events at absolute sample positions.
    fn process_with_events(&mut self, input: &AudioBuf, tail_secs: f32, events: &[(usize, MidiEvent)]) -> Result<AudioBuf> {
        let sr = input.sample_rate as f64;
        self.deactivate();
        self.activate(sr, BLOCK)?;
        let lat = self.latency();
        let tail = (tail_secs.max(0.0) as f64 * sr) as usize;
        let total = input.len() + tail + lat;
        let st = input.with_channels(2);
        let mut out = AudioBuf::new(2, total, input.sample_rate);
        let zeros = vec![0.0f32; BLOCK];
        let mut pos = 0;
        let mut ev: Vec<MidiEvent> = Vec::new();
        while pos < total {
            let n = BLOCK.min(total - pos);
            let l: &[f32] = if pos + n <= st.len() { &st.channels[0][pos..pos + n] } else if pos < st.len() { &st.channels[0][pos..] } else { &zeros[..0] };
            let r: &[f32] = if pos + n <= st.len() { &st.channels[1][pos..pos + n] } else if pos < st.len() { &st.channels[1][pos..] } else { &zeros[..0] };
            let mut lb = [0.0f32; BLOCK];
            let mut rb = [0.0f32; BLOCK];
            lb[..l.len()].copy_from_slice(l);
            rb[..r.len()].copy_from_slice(r);
            ev.clear();
            ev.extend(events.iter().filter(|(t, _)| *t >= pos && *t < pos + n).map(|(t, e)| MidiEvent { offset: (t - pos) as u32, ..*e }));
            let (ol, or) = out.channels.split_at_mut(1);
            self.process_block([&lb[..n], &rb[..n]], [&mut ol[0][pos..pos + n], &mut or[0][pos..pos + n]], &ev);
            pos += n;
        }
        self.deactivate();
        for c in out.channels.iter_mut() {
            c.drain(0..lat.min(c.len()));
        }
        Ok(out)
    }
}

/// Most events taken from a plugin for one block.
pub const MAX_MADE: usize = 1024;

/// Plain MIDI from a plugin: on one channel, as Karvus's own notes are. None for what isn't a
/// note, a controller or a bend.
pub(crate) fn made_event(offset: u32, data: [u8; 3]) -> Option<MidiEvent> {
    let [s, d1, d2] = data;
    let e = MidiEvent { offset, status: s & 0xF0, d1: d1 & 127, d2: d2 & 127, tuning: 0 };
    matches!(e.status, 0x80 | 0x90 | 0xB0 | 0xD0 | 0xE0).then_some(e)
}

/// Map stereo input onto a plugin's `n` input channels (into preallocated buffers).
pub(crate) fn fill_inputs(input: [&[f32]; 2], bufs: &mut [Vec<f32>], frames: usize) {
    match bufs.len() {
        0 => {}
        1 => {
            for i in 0..frames {
                bufs[0][i] = 0.5 * (input[0].get(i).copied().unwrap_or(0.0) + input[1].get(i).copied().unwrap_or(0.0));
            }
        }
        _ => {
            for (c, b) in bufs.iter_mut().enumerate() {
                for i in 0..frames {
                    b[i] = if c < 2 { input[c].get(i).copied().unwrap_or(0.0) } else { 0.0 };
                }
            }
        }
    }
}

/// Map a plugin's output channels to stereo.
pub(crate) fn copy_outputs(bufs: &[Vec<f32>], output: [&mut [f32]; 2], frames: usize) {
    let [l, r] = output;
    match bufs.len() {
        0 => {
            l[..frames].fill(0.0);
            r[..frames].fill(0.0);
        }
        1 => {
            l[..frames].copy_from_slice(&bufs[0][..frames]);
            r[..frames].copy_from_slice(&bufs[0][..frames]);
        }
        _ => {
            l[..frames].copy_from_slice(&bufs[0][..frames]);
            r[..frames].copy_from_slice(&bufs[1][..frames]);
        }
    }
}

/// Shared, lockable plugin instance (UI thread + audio thread).
pub type SharedPlugin = std::sync::Arc<parking_lot::Mutex<Box<dyn Plugin>>>;

/// What a plugin instance can do, which doesn't change while it lives: asked once (with a
/// lock) and remembered, so drawing a chain every frame never waits for the audio thread.
#[derive(Clone, Copy)]
pub struct Caps {
    pub has_editor: bool,
    pub takes_sidechain: bool,
    /// See `Plugin::note_pitch`.
    pub note_pitch: bool,
    /// How many copies play its notes, and the bend range they were told.
    pub copies: (u8, u8),
}

type Seen = std::collections::HashMap<usize, (std::sync::Weak<parking_lot::Mutex<Box<dyn Plugin>>>, Caps)>;
thread_local! {
    static SEEN: std::cell::RefCell<Seen> = std::cell::RefCell::new(Default::default());
}

/// Ask this instance again (it became several copies, or one again).
fn forget_caps(p: &SharedPlugin) {
    let key = std::sync::Arc::as_ptr(p) as *const () as usize;
    SEEN.with(|s| s.borrow_mut().remove(&key));
}

pub fn caps(p: &SharedPlugin) -> Caps {
    let key = std::sync::Arc::as_ptr(p) as *const () as usize;
    SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if let Some((w, c)) = s.get(&key) {
            if w.strong_count() > 0 {
                return *c;
            }
        }
        let c = {
            let mut g = p.lock();
            Caps { has_editor: g.has_editor(), takes_sidechain: g.takes_sidechain(), note_pitch: g.note_pitch(), copies: g.copies().map_or((1, 0), |c| (c.count(), c.range())) }
        };
        // forget instances that are gone now and then
        if s.len() > 256 {
            s.retain(|_, (w, _)| w.strong_count() > 0);
        }
        s.insert(key, (std::sync::Arc::downgrade(p), c));
        c
    })
}

pub fn share(p: Box<dyn Plugin>) -> SharedPlugin {
    std::sync::Arc::new(parking_lot::Mutex::new(p))
}

pub(crate) fn home() -> PathBuf {
    crate::platform::home()
}

/// Standard search paths for a plugin format: `VST_PATH` / `VST3_PATH` / `CLAP_PATH`, then
/// the system's usual folders (on Linux incl. NixOS profile paths).
/// Where plugins of this format are looked for: the folders set in Settings, then the
/// standard ones.
pub fn search_paths(fmt: Format) -> Vec<PathBuf> {
    let mut v = crate::settings::get().plugin_paths.get(fmt).to_vec();
    v.extend(default_search_paths(fmt));
    v
}

/// The standard plugin folders of this OS (and the `VST_PATH`-style variables).
pub fn default_search_paths(fmt: Format) -> Vec<PathBuf> {
    let (dir, env) = match fmt {
        Format::Vst2 => ("vst", "VST_PATH"),
        Format::Vst3 => ("vst3", "VST3_PATH"),
        Format::Clap => ("clap", "CLAP_PATH"),
        Format::Lv2 => ("lv2", "LV2_PATH"),
        Format::Ladspa => ("ladspa", "LADSPA_PATH"),
        Format::Jsfx => ("", "JSFX_PATH"),
        Format::Builtin => return Vec::new(),
    };
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os(env) {
        v.extend(std::env::split_paths(&p));
    }
    if fmt == Format::Jsfx {
        // Karvus's own folder, and REAPER's
        v.push(crate::daw::file::data_dir().join("jsfx"));
        v.push(if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(home).join("REAPER").join("Effects")
        } else if cfg!(target_os = "macos") {
            home().join("Library/Application Support/REAPER/Effects")
        } else {
            home().join(".config/REAPER/Effects")
        });
        return v;
    }
    if cfg!(windows) {
        let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
        let common = var("CommonProgramFiles").unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
        let local = var("LOCALAPPDATA").map(|l| l.join("Programs").join("Common"));
        match fmt {
            Format::Vst3 => v.extend([Some(common.join("VST3")), local.map(|l| l.join("VST3"))].into_iter().flatten()),
            Format::Clap => v.extend([Some(common.join("CLAP")), local.map(|l| l.join("CLAP"))].into_iter().flatten()),
            Format::Lv2 => v.extend([var("APPDATA").map(|a| a.join("LV2")), Some(common.join("LV2"))].into_iter().flatten()),
            Format::Ladspa => v.push(common.join("LADSPA")),
            _ => {
                let pf = var("ProgramFiles").unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
                v.extend([pf.join("VSTPlugins"), pf.join("Steinberg").join("VSTPlugins"), common.join("VST2"), common.join("Steinberg").join("VST2")]);
            }
        }
        return v;
    }
    if cfg!(target_os = "macos") {
        let sub = match fmt { Format::Vst2 => "VST", Format::Vst3 => "VST3", Format::Lv2 => "LV2", Format::Ladspa => "LADSPA", _ => "CLAP" };
        v.push(home().join("Library/Audio/Plug-Ins").join(sub));
        v.push(PathBuf::from("/Library/Audio/Plug-Ins").join(sub));
        return v;
    }
    v.push(home().join(format!(".{dir}")));
    v.push(home().join(format!(".local/lib/{dir}")));
    v.push(home().join(format!(".nix-profile/lib/{dir}")));
    if let Ok(user) = std::env::var("USER") {
        v.push(PathBuf::from(format!("/etc/profiles/per-user/{user}/lib/{dir}")));
    }
    v.push(PathBuf::from(format!("/run/current-system/sw/lib/{dir}")));
    v.push(PathBuf::from(format!("/usr/lib/{dir}")));
    v.push(PathBuf::from(format!("/usr/local/lib/{dir}")));
    v.push(PathBuf::from(format!("/usr/lib64/{dir}")));
    v.push(PathBuf::from(format!("/opt/{dir}")));
    v
}

/// The file extension of VST2 plugins here.
const VST2_EXT: &str = if cfg!(windows) { "dll" } else if cfg!(target_os = "macos") { "vst" } else { "so" };

/// The file extension of LADSPA plugins here.
const LADSPA_EXT: &str = if cfg!(windows) { "dll" } else if cfg!(target_os = "macos") { "dylib" } else { "so" };

/// Find plugin files (does not load anything).
pub fn scan(extra_dirs: &[PathBuf]) -> Vec<PluginRef> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for fmt in Format::FILES {
        let mut dirs = search_paths(fmt);
        // (a LADSPA library looks like a VST2 one: those only come from their own folders)
        if fmt != Format::Ladspa {
            dirs.extend(extra_dirs.iter().cloned());
        }
        for d in dirs {
            walk(&d, fmt, 0, &mut out, &mut seen);
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.format.label().cmp(b.format.label())));
    out
}

fn walk(dir: &Path, fmt: Format, depth: usize, out: &mut Vec<PluginRef>, seen: &mut std::collections::HashSet<PathBuf>) {
    if depth > if fmt == Format::Jsfx { 8 } else { 4 } {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let canon = std::fs::canonicalize(&p).unwrap_or(p.clone());
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("?").to_string();
        let is_dir = canon.is_dir();
        let found = match fmt {
            Format::Clap => ext == "clap" && !is_dir,
            Format::Vst3 => ext == "vst3",
            Format::Vst2 => ext == VST2_EXT && !is_dir,
            Format::Lv2 => is_dir && p.join("manifest.ttl").is_file(),
            Format::Ladspa => ext == LADSPA_EXT && !is_dir,
            Format::Jsfx => !is_dir && !stem.starts_with('.') && jsfx::is_script(&p),
            Format::Builtin => false,
        };
        if found {
            if seen.insert(canon.clone()) {
                out.push(PluginRef { format: fmt, path: p.clone(), sub_id: None, name: stem });
            }
            continue;
        }
        if is_dir {
            walk(&p, fmt, depth + 1, out, seen);
        }
    }
}

/// Enumerate all plugins inside a file (loads the library).
pub fn enumerate(r: &PluginRef) -> Result<Vec<PluginRef>> {
    match r.format {
        Format::Vst2 => Ok(vec![r.clone()]),
        Format::Clap => clap::enumerate(&r.path),
        Format::Vst3 => vst3::enumerate(&r.path),
        Format::Lv2 => Ok(lv2::describe(&r.path)?.into_iter().map(|e| e.r).collect()),
        Format::Ladspa => ladspa::enumerate(&r.path),
        Format::Jsfx => Ok(jsfx::describe(&r.path)?.into_iter().map(|e| e.r).collect()),
        Format::Builtin => Ok(builtin::all().map(|d| builtin::plugin_ref(&d)).collect()),
    }
}

/// Plugin files loaded on the user's own request in this process (picker, CLI): a project
/// may load those again.
static TRUSTED: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

/// Remember a plugin file the user chose, so projects may load it.
pub fn trust(path: &Path) {
    if let Ok(p) = crate::platform::canonicalize(path) {
        let mut t = TRUSTED.lock();
        if !t.contains(&p) {
            t.push(p);
        }
    }
}

/// May a project file load this plugin? Loading a plugin runs its code, so a project may only
/// name built-ins, plugins under the standard plugin folders, plugins the plugin database
/// has scanned (incl. the user's extra folders), and files the user loaded in this session.
pub fn is_trusted(r: &PluginRef) -> bool {
    if r.format == Format::Builtin || crate::settings::get().load_any_plugin {
        return true;
    }
    if crate::platform::is_network_path(&r.path) {
        return false;
    }
    let Ok(p) = crate::platform::canonicalize(&r.path) else { return false };
    if TRUSTED.lock().contains(&p) {
        return true;
    }
    let under = |dir: &Path| crate::platform::canonicalize(dir).map(|d| p.starts_with(&d)).unwrap_or(false);
    if search_paths(r.format).iter().any(|d| !crate::platform::is_network_path(d) && under(d)) {
        return true;
    }
    db::scanned_paths().iter().any(|f| !crate::platform::is_network_path(f) && (crate::platform::canonicalize(f).map(|f| p.starts_with(&f)).unwrap_or(false)))
}

/// The file each loaded plugin came from, by format and name (for the editor's crash guard).
static FILES: parking_lot::Mutex<Vec<(Format, String, PathBuf)>> = parking_lot::Mutex::new(Vec::new());

pub fn load(r: &PluginRef, sample_rate: f64) -> Result<Box<dyn Plugin>> {
    if r.format == Format::Builtin {
        return builtin::create(r.sub_id.as_deref().unwrap_or(""), sample_rate);
    }
    let _g = db::guard("loading", &r.path);
    crate::log::detail!("plugin", "loading {} ({}) from {}", r.name, r.format.label(), r.path.display());
    let p = load_unguarded(r, sample_rate).inspect_err(|e| crate::log::say!("plugin", "{} ({}) didn't load: {e:#}", r.name, r.format.label()))?;
    let mut f = FILES.lock();
    let name = p.name();
    if !f.iter().any(|(fm, n, _)| *fm == r.format && *n == name) {
        f.push((r.format, name, r.path.clone()));
    }
    Ok(p)
}

/// Open a plugin's editor, guarded: if Karvus goes down meanwhile, the plugin is quarantined.
pub fn open_editor(p: &mut dyn Plugin) -> Result<()> {
    let (fmt, name) = (p.format(), p.name());
    let path = FILES.lock().iter().find(|(f, n, _)| *f == fmt && *n == name).map(|(_, _, p)| p.clone());
    let _g = path.map(|path| db::guard("opening the editor of", &path));
    crate::log::detail!("plugin", "opening the window of {name} ({})", fmt.label());
    p.open_editor().inspect_err(|e| crate::log::say!("plugin", "the window of {name} didn't open: {e:#}"))
}

fn load_unguarded(r: &PluginRef, sample_rate: f64) -> Result<Box<dyn Plugin>> {
    match r.format {
        Format::Vst2 => Ok(Box::new(vst2::Vst2Plugin::load(&r.path, sample_rate)?)),
        Format::Clap => Ok(Box::new(clap::ClapPlugin::load(&r.path, r.sub_id.as_deref(), sample_rate)?)),
        Format::Vst3 => Ok(Box::new(vst3::Vst3Plugin::load(&r.path, r.sub_id.as_deref(), sample_rate)?)),
        Format::Lv2 => Ok(Box::new(lv2::Lv2Plugin::load(&r.path, r.sub_id.as_deref(), sample_rate)?)),
        Format::Ladspa => Ok(Box::new(ladspa::LadspaPlugin::load(&r.path, r.sub_id.as_deref(), sample_rate)?)),
        Format::Jsfx => Ok(Box::new(jsfx::JsfxPlugin::load(&r.path, sample_rate)?)),
        Format::Builtin => builtin::create(r.sub_id.as_deref().unwrap_or(""), sample_rate),
    }
}

/// Helper for formats: deinterleave/route a buffer into exactly `n` channels.
pub const BLOCK: usize = 512;

#[cfg(unix)]
pub(crate) use libc::{POLLERR, POLLHUP, POLLIN, POLLOUT};
#[cfg(not(unix))]
pub(crate) const POLLIN: i16 = 0x1;
#[cfg(not(unix))]
pub(crate) const POLLOUT: i16 = 0x4;
#[cfg(not(unix))]
pub(crate) const POLLERR: i16 = 0x8;
#[cfg(not(unix))]
pub(crate) const POLLHUP: i16 = 0x10;

/// Poll a set of fds with zero timeout. Returns those that are readable/writable/errored.
/// (Plugins only register fds on Linux: the CLAP posix-fd and VST3 run loop interfaces.)
#[cfg(not(unix))]
pub(crate) fn poll_fds(_fds: &[(i32, i16)]) -> Vec<(i32, i16)> {
    Vec::new()
}

/// Poll a set of fds with zero timeout. Returns those that are readable/writable/errored.
#[cfg(unix)]
pub(crate) fn poll_fds(fds: &[(i32, i16)]) -> Vec<(i32, i16)> {
    if fds.is_empty() {
        return Vec::new();
    }
    let mut p: Vec<libc::pollfd> = fds.iter().map(|(fd, ev)| libc::pollfd { fd: *fd, events: *ev, revents: 0 }).collect();
    let r = unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, 0) };
    if r <= 0 {
        return Vec::new();
    }
    p.into_iter().filter(|x| x.revents != 0).map(|x| (x.fd, x.revents)).collect()
}

/// Render through a plugin. Mono plugins get stereo material one channel at a time
/// (dual-mono) so the stereo image survives.
pub fn render(p: &mut dyn Plugin, input: &AudioBuf, tail_secs: f32) -> Result<AudioBuf> {
    let (ins, outs) = p.main_channels();
    if input.num_channels() >= 2 && outs == 1 {
        let _ = ins;
        let mut chans = Vec::new();
        for c in &input.channels {
            let one = AudioBuf::from_channels(vec![c.clone()], input.sample_rate);
            let mut o = p.process(&one, tail_secs)?;
            chans.push(o.channels.remove(0));
        }
        let len = chans.iter().map(|c| c.len()).max().unwrap_or(0);
        for c in chans.iter_mut() {
            c.resize(len, 0.0);
        }
        return Ok(AudioBuf::from_channels(chans, input.sample_rate));
    }
    p.process(input, tail_secs)
}
