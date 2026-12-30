//! Karvus's own devices (effects and instruments). They implement the `Plugin` trait like
//! VST / CLAP plugins, so they go in FX chains and instrument racks, can be automated and
//! modulated, and are saved with the project.
//!
//! Each device is a `Desc` (id, name, parameter table) plus a `Dsp`. Parameter values live
//! in a lock-free `Shared` (atomics), so the UI reads and writes them without taking the
//! plugin's mutex, which the audio thread holds while processing.

pub mod amp;
pub mod analysis;
pub mod autotune;
pub mod bandecho;
pub mod character;
pub mod cleanshift;
pub mod colour;
pub mod comp;
pub mod delay;
pub mod dynamics;
pub mod echoes;
pub mod eq;
#[cfg(test)]
mod everyone;
pub mod filter;
pub mod fine;
pub mod fl;
pub mod gate;
pub mod glitch;
pub mod grains;
pub mod graph;
pub mod limiter;
pub mod loud;
pub mod rooms;
pub mod spring;
pub mod meters;
pub mod mixtools;
pub mod midiout;
pub mod sfplayer;
pub mod modal;
pub mod modfx;
pub mod motion;
pub mod partials;
pub mod weird;
pub mod pcm;
pub mod ott;
pub mod repeat;
pub mod reverb;
pub mod speech;
pub mod synth;
pub mod thicken;
pub mod tones;
pub mod utility;
pub mod voice;
mod each;
mod shapes;
pub mod tape;
pub mod dirt;
pub mod pedals;
pub mod ruin;
pub mod waverom;

use super::{Format, MidiEvent, ParamInfo, Plugin, PluginRef, Transport};
use crate::dsp::effects::{ParamDesc, PK};
use anyhow::{anyhow, Result};
use std::any::Any;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// One built-in device type.
pub struct Desc {
    /// Stable id, saved in projects (e.g. "karvus.utility").
    pub id: &'static str,
    pub name: &'static str,
    /// Group in the picker ("Mixing", "Space"...).
    pub category: &'static str,
    pub instrument: bool,
    /// One line shown at the top of the device panel.
    pub help: &'static str,
    pub params: &'static [ParamDesc],
    /// Values the device reports to its panel (meters), see `Shared::meter`.
    pub meters: usize,
    /// Length of the display ring (`Shared::scope`, recent output samples), 0 = none.
    pub scope: usize,
    pub new: fn() -> Box<dyn Dsp>,
}

/// Every built-in device, in picker order.
pub static ALL: &[&Desc] = &[
    &eq::DESC, &comp::DESC, &character::GLUE, &character::OPTO, &character::FET, &character::VARIMU, &limiter::DESC, &gate::DESC, &filter::DESC, &utility::DESC, &graph::DESC, &ott::DESC, &mixtools::BALANCER, &mixtools::WIDENER,
    &dynamics::MULTI, &dynamics::DYNEQ, &dynamics::PUNCH, &dynamics::DRUM, &dynamics::PUMP, &loud::CLIP, &loud::MAXI, &loud::MASTER, &loud::AUTO, &fine::TAMER,
    &colour::AIR, &colour::SUB, &colour::BASS, &colour::ISO, &colour::TILT, &colour::GRAPHIC, &colour::IMAGE,
    &reverb::DESC, &delay::DESC, &mixtools::REVERSE,
    &rooms::PLATE, &rooms::HALL, &rooms::ROOM, &rooms::HYBRID, &rooms::GATED, &rooms::SHIMMER, &rooms::PAD, &rooms::CLOUD, &spring::SPRING,
    &echoes::TAPE, &echoes::MULTI, &echoes::PITCH, &echoes::FLOATY, &echoes::TWO, &grains::GRAIN, &grains::CRYSTAL, &bandecho::BAND, &bandecho::SPEC, &fine::COMP,
    &modfx::CHORUS, &modfx::FLANGER, &modfx::PHASER, &modfx::TREMOLO, &modfx::AUTOPAN, &dynamics::CURVE,
    &motion::ROTARY, &motion::ENSEMBLE, &motion::VIBE, &motion::ENDLESS, &motion::BOTH, &motion::WAH, &motion::PLUCK, &motion::TRANCE,
    &repeat::REPEAT, &repeat::TAPESTOP, &glitch::CRUSH, &pcm::DESC, &glitch::DISTORTION, &amp::DESC, &glitch::RINGMOD, &glitch::FREQSHIFT,
    &motion::RANDOM, &weird::CLOUD, &weird::CROSS, &weird::COMB, &weird::TRACKING, &weird::REDRAW, &weird::GLITCH, &weird::DISPERSE, &partials::BODY, &partials::FREEZE, &partials::MANGLE, &partials::RESO,
    &autotune::AUTOTUNE, &autotune::HARMONIZER, &cleanshift::DESC, &thicken::OCTAVER, &thicken::UNISON, &thicken::DOUBLER,
    &speech::DEESSER, &speech::LEVELER, &speech::DENOISER, &speech::WHISPER, &autotune::CRACK, &tones::VOWEL, &tones::RESONATOR, &speech::PHONE,
    &voice::PITCH, &voice::ROBOT, &voice::VOCODER,
    &tape::TAPE, &tape::DECK, &tape::DISC, &ruin::EROSION, &ruin::MP3, &ruin::RATE, &ruin::LAYER,
    &dirt::TUBE, &dirt::DESK, &dirt::SAT, &dirt::THREE, &dirt::BANDS, &loud::WAR, &pedals::PEDAL, &pedals::FUZZ, &pedals::NEURON, &pedals::CRISP,
    &analysis::SPECTRUM, &analysis::OSCILLOSCOPE, &analysis::TUNER, &meters::LOUDNESS, &meters::CORRELATION,
    &waverom::DESC, &modal::DESC, &sfplayer::DESC, &midiout::DESC,
];

/// Every device: Karvus's own, then the FL Studio-compatible engines.
pub fn all() -> impl Iterator<Item = &'static Desc> {
    ALL.iter().chain(fl::ALL.iter()).copied()
}

pub fn find(id: &str) -> Option<&'static Desc> {
    all().find(|d| d.id == id)
}

pub fn plugin_ref(d: &&'static Desc) -> PluginRef {
    PluginRef { format: Format::Builtin, path: "builtin".into(), sub_id: Some(d.id.to_string()), name: d.name.to_string() }
}

pub fn create(id: &str, sample_rate: f64) -> Result<Box<dyn Plugin>> {
    let d = find(id).ok_or_else(|| anyhow!("unknown Karvus device \"{id}\""))?;
    Ok(Box::new(BuiltinPlugin::new(d, sample_rate)))
}

/// The DSP of one device. Audio thread only (except `reset`, called on activation).
pub trait Dsp: Send {
    /// Clear all state for a new sample rate.
    fn reset(&mut self, sr: f32);
    /// Process `output[0].len()` frames. `cx.p` holds the parameter values (plain units,
    /// as in the `Desc` table).
    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]);
    /// Data beyond the parameters (a drawn curve, envelopes, an impulse), from a saved state or
    /// an import. Called on the UI thread with the plugin locked, so it may allocate.
    fn load_data(&mut self, _data: &[u8]) {}
    /// Something prepared from the device's data for this sample rate (see `prepare`) has
    /// arrived. Audio thread: swap, don't drop.
    fn take(&mut self, _mail: &mut Option<Box<dyn Any + Send>>) {}
    /// The delay the device adds, for these parameter values (UI thread).
    fn latency(&self, _p: &[f32]) -> usize {
        0
    }
}

/// Devices whose data can be changed while they play (through `Shared::set_data`): what their
/// `Dsp` needs, worked out from the data.
fn prepare(id: &str, data: &[u8], sr: f32) -> Option<Box<dyn Any + Send>> {
    match id {
        "karvus.amp" | "karvus.hybridroom" => amp::prepare(data, sr),
        midiout::ID => midiout::prepare(data),
        sfplayer::ID => sfplayer::prepare(data),
        speech::DENOISER_ID => speech::prepare_noise(data),
        _ => None,
    }
}

/// Something on its way to the audio thread (`new`), or what it gave back in exchange.
#[derive(Default)]
struct Mail {
    new: bool,
    thing: Option<Box<dyn Any + Send>>,
}

/// What a `Dsp` gets each block besides audio.
pub struct Cx<'a> {
    pub sr: f32,
    pub p: &'a [f32],
    /// The sidechain (key) signal of this block, when one is routed.
    pub key: Option<[&'a [f32]; 2]>,
    pub transport: &'a Transport,
    pub shared: &'a Shared,
}

fn load_f32(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}
fn store_f32(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed)
}

/// Parameter values and meters of one device instance, shared by the audio thread (the
/// `Dsp`) and the UI.
pub struct Shared {
    pub desc: &'static Desc,
    vals: Vec<AtomicU32>,
    /// How far something moves each parameter away from its value (0..1 of its range).
    offsets: Vec<AtomicU32>,
    meters: Vec<AtomicU32>,
    /// Recent output samples (mono), for spectrum / scope displays.
    pub scope: Option<crate::dsp::rt::Scope>,
    sr: AtomicU32,
    /// The device's data block (see `Dsp::load_data`), saved with its state.
    data: parking_lot::Mutex<Arc<Vec<u8>>>,
    mail: parking_lot::Mutex<Mail>,
    /// The Effect Graph's nodes and wires. Never locked by the audio thread.
    graph: Option<parking_lot::Mutex<graph::Graph>>,
    changed: std::sync::atomic::AtomicBool,
}

impl Shared {
    pub(crate) fn new(desc: &'static Desc) -> Self {
        Self {
            desc,
            vals: desc.params.iter().map(|p| AtomicU32::new(p.default.to_bits())).collect(),
            offsets: desc.params.iter().map(|_| AtomicU32::new(0)).collect(),
            meters: (0..desc.meters).map(|_| AtomicU32::new(0)).collect(),
            scope: (desc.scope > 0).then(|| crate::dsp::rt::Scope::new(desc.scope)),
            sr: AtomicU32::new(48000.0f32.to_bits()),
            data: Default::default(),
            mail: Default::default(),
            graph: (desc.id == graph::ID).then(Default::default),
            changed: Default::default(),
        }
    }
    /// Move parameter `i` by `by` of its range without changing its value (audio thread).
    pub fn set_offset(&self, i: usize, by: f32) {
        if let Some(a) = self.offsets.get(i) {
            store_f32(a, by);
        }
    }
    /// What the device plays with: the value, moved by its offset.
    fn moved(&self, i: usize) -> f32 {
        match load_f32(&self.offsets[i]) {
            0.0 => self.get(i),
            by => from_norm(&self.desc.params[i], self.norm(i) + by as f64),
        }
    }
    /// A copy of the Effect Graph's graph, to look at or change and give back.
    pub fn graph(&self) -> Option<graph::Graph> {
        self.graph.as_ref().map(|g| g.lock().clone())
    }
    /// Play this graph from now on. The effects that went away close their windows.
    pub fn set_graph(&self, g: graph::Graph) -> Result<()> {
        let m = self.graph.as_ref().ok_or_else(|| anyhow!("not an effect graph"))?;
        let old = std::mem::replace(&mut *m.lock(), g.clone());
        for f in old.effects().filter(|f| !g.effects().any(|x| Arc::ptr_eq(&x.plugin, &f.plugin))) {
            f.plugin.lock().close_editor();
        }
        // outside plugins go back to where they rested when nothing moves them any more
        for l in old.links.iter().filter(|l| g.base(l.node, l.param).is_none()) {
            if let Some(graph::Kind::Fx(f)) = g.node(l.node).map(|n| &n.kind).filter(|k| matches!(k, graph::Kind::Fx(f) if f.builtin.is_none())) {
                f.plugin.lock().set_param(l.param as usize, l.base as f64);
            }
        }
        self.changed.store(true, Ordering::Relaxed);
        self.send();
        Ok(())
    }
    /// Only where nodes sit or what macros are called changed.
    pub fn place_graph(&self, g: graph::Graph) {
        if let Some(m) = &self.graph {
            *m.lock() = g;
        }
    }
    /// Whether the graph changed since the last call (its latency may have).
    pub fn take_changed(&self) -> bool {
        self.graph.is_some() && self.changed.swap(false, Ordering::Relaxed)
    }
    /// The effects inside an Effect Graph.
    pub fn inner(&self) -> Vec<super::SharedPlugin> {
        self.graph.as_ref().map(|g| g.lock().effects().map(|f| f.plugin.clone()).collect()).unwrap_or_default()
    }
    /// What they are.
    pub fn inner_refs(&self) -> Vec<super::PluginRef> {
        self.graph.as_ref().map(|g| g.lock().effects().map(|f| f.r.clone()).collect()).unwrap_or_default()
    }
    /// Drop what the audio thread gave back (UI thread, now and then).
    pub fn collect(&self) {
        let old = self.mail.try_lock().filter(|m| !m.new).and_then(|mut m| m.thing.take());
        drop(old);
        if self.desc.id == speech::DENOISER_ID {
            // once Learn is off again (a call later: the audio thread may be in the middle of it)
            let on = self.get(speech::NOISE_LEARN) > 0.5;
            if self.changed.swap(on, Ordering::Relaxed) && !on && let Some(s) = &self.scope {
                let mut noise = [0.0; speech::NOISE_BANDS];
                s.read(&mut noise);
                if noise.iter().any(|v| *v != 0.0) {
                    self.set_data(speech::noise_data(&noise));
                    self.set(speech::NOISE_FROM, 1.0);
                }
            }
        }
    }
    /// The device's data block (UI thread, like `set_data`).
    pub fn data(&self) -> Arc<Vec<u8>> {
        self.data.lock().clone()
    }
    /// Give the device other data; what it needs from it is worked out here and handed over.
    pub fn set_data(&self, d: impl Into<Arc<Vec<u8>>>) {
        *self.data.lock() = d.into();
        self.send();
    }
    fn send(&self) {
        let thing = match self.graph() {
            Some(g) => Some(graph::mail(&g, self.sample_rate())),
            None => prepare(self.desc.id, &self.data(), self.sample_rate()),
        };
        if thing.is_some() {
            // (a thing that never arrived, or came back, is dropped here)
            let old = std::mem::replace(&mut *self.mail.lock(), Mail { new: true, thing });
            drop(old);
        }
    }
    /// The sample rate the device runs at.
    pub fn sample_rate(&self) -> f32 {
        load_f32(&self.sr)
    }
    /// Plain values of every parameter.
    pub fn values(&self) -> Vec<f32> {
        self.vals.iter().map(load_f32).collect()
    }
    /// Plain value of parameter `i`.
    pub fn get(&self, i: usize) -> f32 {
        self.vals.get(i).map(load_f32).unwrap_or(0.0)
    }
    pub fn set(&self, i: usize, v: f32) {
        if let (Some(a), Some(d)) = (self.vals.get(i), self.desc.params.get(i)) {
            store_f32(a, clamp_plain(d, v));
        }
    }
    pub fn norm(&self, i: usize) -> f64 {
        self.desc.params.get(i).map(|d| to_norm(d, self.get(i))).unwrap_or(0.0)
    }
    pub fn set_norm(&self, i: usize, t: f64) {
        if let Some(d) = self.desc.params.get(i) {
            self.set(i, from_norm(d, t));
        }
    }
    pub fn text(&self, i: usize) -> String {
        self.desc.params.get(i).map(|d| value_text(d, self.get(i))).unwrap_or_default()
    }
    /// A value the device reports (level, gain reduction...).
    pub fn meter(&self, i: usize) -> f32 {
        self.meters.get(i).map(load_f32).unwrap_or(0.0)
    }
    pub fn set_meter(&self, i: usize, v: f32) {
        if let Some(a) = self.meters.get(i) {
            store_f32(a, v);
        }
    }
    /// Raise a peak meter to `v` (the UI decays it with `take_meter`).
    pub fn peak_meter(&self, i: usize, v: f32) {
        if let Some(a) = self.meters.get(i) {
            if v > load_f32(a) {
                store_f32(a, v);
            }
        }
    }
    /// Read a peak meter and let it fall by `decay` (0..1) for the next read.
    pub fn take_meter(&self, i: usize, decay: f32) -> f32 {
        let v = self.meter(i);
        self.set_meter(i, v * decay);
        v
    }
}

fn clamp_plain(d: &ParamDesc, v: f32) -> f32 {
    let v = if v.is_finite() { v.clamp(d.min, d.max) } else { d.default };
    match d.kind {
        PK::Int | PK::Choice(_) | PK::Text(_) => v.round(),
        PK::Toggle => {
            if v > 0.5 {
                1.0
            } else {
                0.0
            }
        }
        _ => v,
    }
}

/// Log parameters whose minimum is 0 (a delay of 0..200 ms) use a cubic curve instead.
fn log_ok(d: &ParamDesc) -> bool {
    d.min > 0.0
}

pub fn to_norm(d: &ParamDesc, v: f32) -> f64 {
    let span = (d.max - d.min) as f64;
    if span <= 0.0 {
        return 0.0;
    }
    let v = v.clamp(d.min, d.max) as f64;
    match d.kind {
        PK::Log(_) if log_ok(d) => ((v / d.min as f64).ln() / (d.max as f64 / d.min as f64).ln()).clamp(0.0, 1.0),
        PK::Log(_) => ((v - d.min as f64) / span).cbrt(),
        _ => (v - d.min as f64) / span,
    }
}

pub fn from_norm(d: &ParamDesc, t: f64) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let span = (d.max - d.min) as f64;
    let v = match d.kind {
        PK::Log(_) if log_ok(d) => d.min as f64 * (d.max as f64 / d.min as f64).powf(t),
        PK::Log(_) => d.min as f64 + span * t * t * t,
        _ => d.min as f64 + span * t,
    };
    clamp_plain(d, v as f32)
}

pub fn value_text(d: &ParamDesc, v: f32) -> String {
    match d.kind {
        PK::Lin(unit) | PK::Log(unit) => {
            let a = v.abs();
            let num = if a >= 1000.0 && unit == "Hz" {
                return format!("{:.2} kHz", v / 1000.0);
            } else if a >= 100.0 {
                format!("{v:.0}")
            } else if a >= 10.0 {
                format!("{v:.1}")
            } else {
                format!("{v:.2}")
            };
            if unit.is_empty() {
                num
            } else {
                format!("{num} {unit}")
            }
        }
        // MIDI note numbers read as names (FL Studio naming, C5 = 60, as in the rest of Karvus)
        PK::Int if d.name == "Note" => crate::dsp::notes::OctaveConvention::FlStudio.midi_to_name(v.round() as i32),
        PK::Int => format!("{}", v.round() as i32),
        PK::Text(f) => f(v.round()),
        PK::Shown(f) => f(v),
        PK::Choice(opts) => opts.get(v.round().max(0.0) as usize).copied().unwrap_or("?").to_string(),
        PK::Toggle => if v > 0.5 { "On" } else { "Off" }.to_string(),
    }
}

/// A built-in device behind the `Plugin` trait.
pub struct BuiltinPlugin {
    desc: &'static Desc,
    shared: Arc<Shared>,
    dsp: Box<dyn Dsp>,
    sr: f64,
    active: bool,
    params: Vec<f32>,
    transport: Transport,
    key: [Vec<f32>; 2],
    has_key: bool,
    /// The latency last told.
    late: usize,
}

/// Devices with a sidechain input: the key drives their detector (Compressor, Gate) or
/// replaces the carrier (Vocoder).
pub fn takes_sidechain(id: &str) -> bool {
    matches!(id, "karvus.compressor" | "karvus.glue" | "karvus.opto" | "karvus.fet" | "karvus.varimu" | "karvus.gate" | "karvus.vocoder" | "karvus.clampdown" | "karvus.pressbox" | "karvus.carrier" | "karvus.multiband" | "karvus.dyneq" | "karvus.spectralcomp" | "karvus.crossmod") || follows_notes(id)
}

/// Effects that play the notes of a track: their own, or the one their sidechain names.
pub fn follows_notes(id: &str) -> bool {
    matches!(id, "karvus.autotune" | "karvus.harmonizer" | "karvus.resonator" | dynamics::PUMPER_ID | grains::CRYSTAL_ID | motion::PLUCK_ID | partials::RESO_ID | weird::NOTE_GLITCH_ID)
}

/// Effects that are given notes.
pub fn takes_notes(id: &str) -> bool {
    id == graph::ID || follows_notes(id)
}

impl BuiltinPlugin {
    pub fn new(desc: &'static Desc, sample_rate: f64) -> Self {
        let mut dsp = (desc.new)();
        dsp.reset(sample_rate as f32);
        let shared = Arc::new(Shared::new(desc));
        store_f32(&shared.sr, sample_rate as f32);
        Self { desc, shared, dsp, sr: sample_rate, active: false, params: vec![0.0; desc.params.len()], transport: Transport::default(), key: [vec![0.0; super::BLOCK], vec![0.0; super::BLOCK]], has_key: false, late: 0 }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct State {
    id: String,
    version: u32,
    params: Vec<(String, f32)>,
    /// The data block, as hex.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    data: String,
    /// The Effect Graph's nodes and wires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    graph: Option<graph::GraphFile>,
}

/// The data block in a device's saved state.
pub fn saved_data(state: &[u8]) -> Option<Vec<u8>> {
    from_hex(&serde_json::from_slice::<State>(state).ok()?.data)
}

pub fn to_hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// The state of device `id` with these parameters (by name) and the rest at their defaults.
pub fn state_of(id: &str, params: &[(&str, f32)]) -> Vec<u8> {
    let st = State { id: id.into(), version: 1, params: params.iter().map(|(n, v)| (n.to_string(), *v)).collect(), data: String::new(), graph: None };
    serde_json::to_vec(&st).unwrap_or_default()
}

/// A built-in device's saved state with its data block replaced (an import's raw data).
pub fn state_with_data(state: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let mut st: State = serde_json::from_slice(state).ok()?;
    st.data = to_hex(data);
    serde_json::to_vec(&st).ok()
}

impl Plugin for BuiltinPlugin {
    fn name(&self) -> String {
        self.desc.name.to_string()
    }
    fn format(&self) -> Format {
        Format::Builtin
    }
    fn param_count(&mut self) -> usize {
        self.desc.params.len()
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        let d = self.desc.params.get(index)?;
        let steps = match d.kind {
            PK::Int | PK::Choice(_) | PK::Text(_) => (d.max - d.min).round().max(0.0) as u32,
            PK::Toggle => 1,
            _ => 0,
        };
        Some(ParamInfo { name: d.name.to_string(), value: self.shared.norm(index), default: to_norm(d, d.default), steps })
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        self.shared.set_norm(index, normalized);
    }
    fn param_text(&mut self, index: usize) -> String {
        self.shared.text(index)
    }
    fn main_channels(&mut self) -> (usize, usize) {
        (if self.desc.instrument { 0 } else { 2 }, 2)
    }
    fn is_instrument(&mut self) -> bool {
        self.desc.instrument
    }
    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        if !self.active || sample_rate != self.sr {
            self.sr = sample_rate;
            store_f32(&self.shared.sr, sample_rate as f32);
            self.dsp.reset(sample_rate as f32);
            for p in self.shared.inner() {
                p.lock().activate(sample_rate, max_block)?;
            }
            self.shared.send();
        }
        self.active = true;
        Ok(())
    }
    fn clear(&mut self) {
        if self.active {
            self.dsp.reset(self.sr as f32);
            for p in self.shared.inner() {
                p.lock().clear();
            }
            // (what the device made of its data went with the rest)
            self.shared.send();
        }
    }
    fn deactivate(&mut self) {
        for p in self.shared.inner() {
            p.lock().deactivate();
        }
        self.active = false;
    }
    fn is_active(&self) -> bool {
        self.active
    }
    fn takes_sidechain(&self) -> bool {
        takes_sidechain(self.desc.id)
    }
    fn set_sidechain(&mut self, key: Option<[&[f32]; 2]>) {
        self.has_key = key.is_some();
        if let Some(k) = key {
            for c in 0..2 {
                let m = k[c].len().min(super::BLOCK);
                self.key[c][..m].copy_from_slice(&k[c][..m]);
                self.key[c][m..].fill(0.0);
            }
        }
    }
    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let n = output[0].len();
        for (i, v) in self.params.iter_mut().enumerate() {
            *v = self.shared.moved(i);
        }
        // inputs may be shorter than the block (offline render tails): pad with silence
        let mut pad = [[0.0f32; super::BLOCK]; 2];
        let inp: [&[f32]; 2] = if input[0].len() >= n && input[1].len() >= n {
            input
        } else {
            for c in 0..2 {
                let m = input[c].len().min(n).min(super::BLOCK);
                pad[c][..m].copy_from_slice(&input[c][..m]);
            }
            [&pad[0][..n.min(super::BLOCK)], &pad[1][..n.min(super::BLOCK)]]
        };
        let key = self.has_key.then(|| [&self.key[0][..n.min(super::BLOCK)], &self.key[1][..n.min(super::BLOCK)]]);
        if let Some(mut m) = self.shared.mail.try_lock().filter(|m| m.new) {
            m.new = false;
            self.dsp.take(&mut m.thing);
        }
        let cx = Cx { sr: self.sr as f32, p: &self.params, key, transport: &self.transport, shared: &self.shared };
        self.dsp.process(&cx, inp, output, events);
    }
    fn latency(&mut self) -> usize {
        if let Some(g) = self.shared.graph() {
            // (its effects may have changed theirs since the last plan)
            let late = g.latency();
            if self.late != late {
                self.late = late;
                self.shared.send();
            }
            return late;
        }
        let p: Vec<f32> = (0..self.desc.params.len()).map(|i| self.shared.get(i)).collect();
        self.dsp.latency(&p)
    }
    fn has_editor(&mut self) -> bool {
        false
    }
    fn open_editor(&mut self) -> Result<()> {
        Err(anyhow!("built-in devices are edited in the panel"))
    }
    fn close_editor(&mut self) {}
    fn editor_open(&self) -> bool {
        false
    }
    fn idle(&mut self) {}
    fn save_state(&mut self) -> Option<Vec<u8>> {
        let st = State { id: self.desc.id.to_string(), version: 1, params: self.desc.params.iter().enumerate().map(|(i, d)| (d.name.to_string(), self.shared.get(i))).collect(), data: to_hex(&self.shared.data()), graph: self.shared.graph().map(|g| g.save()) };
        serde_json::to_vec(&st).ok()
    }
    fn load_state(&mut self, data: &[u8]) -> bool {
        let Ok(st) = serde_json::from_slice::<State>(data) else { return false };
        if st.id != self.desc.id {
            return false;
        }
        // by name, so devices can gain parameters without breaking old projects
        for (name, v) in st.params {
            if let Some(i) = self.desc.params.iter().position(|d| d.name == name) {
                self.shared.set(i, v);
            }
        }
        if let (Some(f), Some(_)) = (st.graph, &self.shared.graph) {
            let _ = self.shared.set_graph(graph::Graph::load(f, self.sr));
        }
        let data = from_hex(&st.data).unwrap_or_default();
        if data != *self.shared.data() {
            self.dsp.load_data(&data);
            self.shared.set_data(data);
        }
        true
    }
    fn set_transport(&mut self, t: &Transport) {
        self.transport = *t;
    }
    fn builtin_shared(&self) -> Option<Arc<Shared>> {
        Some(self.shared.clone())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::audio::AudioBuf;

    /// Render `input` through device `id` with the given plain parameter values.
    pub fn render(id: &str, set: &[(&str, f32)], input: &AudioBuf) -> AudioBuf {
        render_with(id, set, input, &[])
    }

    /// `render`, with these notes.
    pub fn render_with(id: &str, set: &[(&str, f32)], input: &AudioBuf, events: &[MidiEvent]) -> AudioBuf {
        let mut p = create(id, input.sample_rate as f64).unwrap();
        let sh = p.builtin_shared().unwrap();
        for (name, v) in set {
            let i = sh.desc.params.iter().position(|d| d.name == *name).unwrap_or_else(|| panic!("no param {name}"));
            sh.set(i, *v);
        }
        let events: Vec<_> = events.iter().map(|e| (e.offset as usize, *e)).collect();
        p.process_with_events(input, 0.0, &events).unwrap()
    }

    /// The Denoiser keeps the noise it heard while Learn was on, and saves it.
    #[test]
    fn learned_noise_is_kept() {
        let mut p = create(speech::DENOISER_ID, 48_000.0).unwrap();
        let sh = p.builtin_shared().unwrap();
        let mut noise = AudioBuf::new(2, 48_000, 48_000);
        let mut r = crate::dsp::rt::Noise::default();
        for i in 0..48_000 {
            let v = r.next() * 0.02;
            noise.channels[0][i] = v;
            noise.channels[1][i] = v;
        }
        let quiet = |p: &mut dyn Plugin, x: &AudioBuf| rms(&p.process(x, 0.0).unwrap().channels[0][24_000..]);
        sh.collect();
        assert_eq!(sh.get(speech::NOISE_FROM), 0.0);
        sh.set(speech::NOISE_LEARN, 1.0);
        let _ = p.process(&noise, 0.0).unwrap();
        sh.collect();
        sh.set(speech::NOISE_LEARN, 0.0);
        sh.collect();
        assert_eq!(sh.get(speech::NOISE_FROM), 1.0);
        let after = quiet(&mut *p, &noise);
        assert!(after < rms(&noise.channels[0]) * 0.5, "{after}");
        let state = p.save_state().unwrap();
        let mut q = create(speech::DENOISER_ID, 48_000.0).unwrap();
        assert!(q.load_state(&state));
        let again = quiet(&mut *q, &noise);
        assert!((again / after - 1.0).abs() < 0.05, "{again} {after}");
    }

    /// Like `render`, with the song playing at `bpm` from beat 0 (the transport advances
    /// every block, as in the engine).
    pub fn render_playing(id: &str, set: &[(&str, f32)], input: &AudioBuf, bpm: f64) -> AudioBuf {
        let mut p = create(id, input.sample_rate as f64).unwrap();
        let sh = p.builtin_shared().unwrap();
        for (name, v) in set {
            let i = sh.desc.params.iter().position(|d| d.name == *name).unwrap_or_else(|| panic!("no param {name}"));
            sh.set(i, *v);
        }
        p.activate(input.sample_rate as f64, crate::plugins::BLOCK).unwrap();
        let st = input.with_channels(2);
        let mut out = AudioBuf::new(2, st.len(), input.sample_rate);
        let spb = input.sample_rate as f64 * 60.0 / bpm;
        let mut pos = 0;
        while pos < st.len() {
            let n = crate::plugins::BLOCK.min(st.len() - pos);
            p.set_transport(&Transport { bpm, beat: pos as f64 / spb, playing: true, beats_per_bar: 4, sample_pos: pos as u64, offline: true });
            let (ol, or) = out.channels.split_at_mut(1);
            p.process_block([&st.channels[0][pos..pos + n], &st.channels[1][pos..pos + n]], [&mut ol[0][pos..pos + n], &mut or[0][pos..pos + n]], &[]);
            pos += n;
        }
        out
    }

    pub fn sine(hz: f32, secs: f32, amp: f32, sr: u32) -> AudioBuf {
        let n = (secs * sr as f32) as usize;
        let mut b = AudioBuf::new(2, n, sr);
        for i in 0..n {
            let v = amp * (2.0 * std::f32::consts::PI * hz * i as f32 / sr as f32).sin();
            b.channels[0][i] = v;
            b.channels[1][i] = v;
        }
        b
    }

    /// Amplitude of the `hz` component (Hann-windowed Goertzel over all but the first 0.1 s).
    pub fn tone_level(x: &[f32], hz: f32, sr: u32) -> f32 {
        let x = &x[(sr as usize / 10).min(x.len() / 2)..];
        let n = x.len();
        let w = 2.0 * std::f64::consts::PI * hz as f64 / sr as f64;
        let (mut re, mut im, mut wsum) = (0.0f64, 0.0f64, 0.0f64);
        for (i, v) in x.iter().enumerate() {
            let win = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos();
            wsum += win;
            re += *v as f64 * win * (w * i as f64).cos();
            im -= *v as f64 * win * (w * i as f64).sin();
        }
        (2.0 * (re * re + im * im).sqrt() / wsum) as f32
    }

    pub fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    /// After `clear`, a device sounds as it did when it was new: nothing of before is left.
    #[test]
    fn clearing_forgets_what_was_heard() {
        let mut wrong = Vec::new();
        for d in all() {
            let mut p = create(d.id, 48_000.0).unwrap();
            p.activate(48_000.0, super::super::BLOCK).unwrap();
            let play = |p: &mut Box<dyn Plugin>, seed: u32| {
                let mut s = seed;
                let mut heard = Vec::new();
                for b in 0..60 {
                    let x: Vec<f32> = (0..512).map(|_| {
                        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                        ((s >> 8) as f32 / (1 << 23) as f32 - 1.0) * 0.3
                    }).collect();
                    let ev = if b == 0 { vec![MidiEvent::note_on(0, 50 + (seed % 12) as u8, 100)] } else { vec![] };
                    let (mut l, mut r) = (vec![0.0; 512], vec![0.0; 512]);
                    p.set_transport(&crate::plugins::Transport { bpm: 120.0, beat: b as f64 * 512.0 / 24_000.0, playing: true, beats_per_bar: 4, sample_pos: b * 512, offline: true });
                    p.process_block([&x, &x], [&mut l, &mut r], &ev);
                    heard.extend(l.into_iter().chain(r));
                }
                heard
            };
            let new = play(&mut p, 1);
            play(&mut p, 7);
            p.clear();
            let far = play(&mut p, 1).iter().zip(&new).fold(0f32, |m, (a, b)| m.max((a - b).abs()));
            if far > 0.0 {
                wrong.push((d.id, far));
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn norm_round_trip() {
        for d in ALL.iter().flat_map(|d| d.params.iter()) {
            for t in [0.0, 0.25, 0.5, 1.0] {
                let v = from_norm(d, t);
                let back = from_norm(d, to_norm(d, v));
                assert!((v - back).abs() <= 1e-3 * (1.0 + v.abs()), "{}: {v} -> {back}", d.name);
            }
            assert!(d.default >= d.min && d.default <= d.max, "{} default out of range", d.name);
        }
    }

    #[test]
    fn state_round_trip() {
        for d in ALL {
            let mut a = create(d.id, 48000.0).unwrap();
            let n = a.param_count();
            for i in 0..n {
                a.set_param(i, 0.3);
            }
            let st = a.save_state().unwrap();
            let mut b = create(d.id, 48000.0).unwrap();
            assert!(b.load_state(&st));
            for i in 0..n {
                assert_eq!(a.param_text(i), b.param_text(i), "{} param {i}", d.id);
            }
        }
    }

    #[test]
    fn registry_ids_unique() {
        let mut ids: Vec<&str> = ALL.iter().map(|d| d.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ALL.len());
    }
}
