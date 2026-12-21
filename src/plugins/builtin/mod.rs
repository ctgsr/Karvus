//! Karvus's own devices (effects and instruments). They implement the `Plugin` trait like
//! VST / CLAP plugins, so they go in FX chains and instrument racks, can be automated and
//! modulated, and are saved with the project.
//!
//! Each device is a `Desc` (id, name, parameter table) plus a `Dsp`. Parameter values live
//! in a lock-free `Shared` (atomics), so the UI reads and writes them without taking the
//! plugin's mutex, which the audio thread holds while processing.

pub mod analysis;
pub mod character;
pub mod comp;
pub mod delay;
pub mod eq;
pub mod filter;
pub mod fl;
pub mod gate;
pub mod glitch;
pub mod limiter;
pub mod meters;
pub mod mixtools;
pub mod modal;
pub mod modfx;
pub mod pcm;
pub mod repeat;
pub mod reverb;
pub mod synth;
pub mod utility;
pub mod voice;
pub mod waverom;

use super::{Format, MidiEvent, ParamInfo, Plugin, PluginRef, Transport};
use crate::dsp::effects::{ParamDesc, PK};
use anyhow::{anyhow, Result};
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
    &eq::DESC, &comp::DESC, &character::GLUE, &character::OPTO, &character::FET, &character::VARIMU, &limiter::DESC, &gate::DESC, &filter::DESC, &utility::DESC, &mixtools::BALANCER, &mixtools::WIDENER,
    &reverb::DESC, &delay::DESC, &mixtools::REVERSE,
    &modfx::CHORUS, &modfx::FLANGER, &modfx::PHASER, &modfx::TREMOLO, &modfx::AUTOPAN,
    &repeat::REPEAT, &repeat::TAPESTOP, &glitch::CRUSH, &pcm::DESC, &glitch::DISTORTION, &glitch::RINGMOD, &glitch::FREQSHIFT,
    &voice::PITCH, &voice::ROBOT, &voice::VOCODER,
    &analysis::SPECTRUM, &analysis::OSCILLOSCOPE, &analysis::TUNER, &meters::LOUDNESS, &meters::CORRELATION,
    &waverom::DESC, &modal::DESC,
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
    /// The delay the device adds, for these parameter values (UI thread).
    fn latency(&self, _p: &[f32]) -> usize {
        0
    }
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
    meters: Vec<AtomicU32>,
    /// Recent output samples (mono), for spectrum / scope displays.
    pub scope: Option<crate::dsp::rt::Scope>,
    sr: AtomicU32,
}

impl Shared {
    fn new(desc: &'static Desc) -> Self {
        Self {
            desc,
            vals: desc.params.iter().map(|p| AtomicU32::new(p.default.to_bits())).collect(),
            meters: (0..desc.meters).map(|_| AtomicU32::new(0)).collect(),
            scope: (desc.scope > 0).then(|| crate::dsp::rt::Scope::new(desc.scope)),
            sr: AtomicU32::new(48000.0f32.to_bits()),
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
    /// The device's data block (see `Dsp::load_data`), saved with its state.
    data: Vec<u8>,
}

/// Devices with a sidechain input: the key drives their detector (Compressor, Gate) or
/// replaces the carrier (Vocoder).
pub fn takes_sidechain(id: &str) -> bool {
    matches!(id, "karvus.compressor" | "karvus.glue" | "karvus.opto" | "karvus.fet" | "karvus.varimu" | "karvus.gate" | "karvus.vocoder" | "karvus.clampdown" | "karvus.pressbox" | "karvus.carrier")
}

impl BuiltinPlugin {
    pub fn new(desc: &'static Desc, sample_rate: f64) -> Self {
        let mut dsp = (desc.new)();
        dsp.reset(sample_rate as f32);
        let shared = Arc::new(Shared::new(desc));
        store_f32(&shared.sr, sample_rate as f32);
        Self { desc, shared, dsp, sr: sample_rate, active: false, params: vec![0.0; desc.params.len()], transport: Transport::default(), key: [vec![0.0; super::BLOCK], vec![0.0; super::BLOCK]], has_key: false, data: Vec::new() }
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
}

fn to_hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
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
    fn activate(&mut self, sample_rate: f64, _max_block: usize) -> Result<()> {
        if !self.active || sample_rate != self.sr {
            self.sr = sample_rate;
            store_f32(&self.shared.sr, sample_rate as f32);
            self.dsp.reset(sample_rate as f32);
        }
        self.active = true;
        Ok(())
    }
    fn deactivate(&mut self) {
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
            *v = self.shared.get(i);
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
        let cx = Cx { sr: self.sr as f32, p: &self.params, key, transport: &self.transport, shared: &self.shared };
        self.dsp.process(&cx, inp, output, events);
    }
    fn latency(&mut self) -> usize {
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
        let st = State { id: self.desc.id.to_string(), version: 1, params: self.desc.params.iter().enumerate().map(|(i, d)| (d.name.to_string(), self.shared.get(i))).collect(), data: to_hex(&self.data) };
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
        let data = from_hex(&st.data).unwrap_or_default();
        if data != self.data {
            self.dsp.load_data(&data);
            self.data = data;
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
        let mut p = create(id, input.sample_rate as f64).unwrap();
        let sh = p.builtin_shared().unwrap();
        for (name, v) in set {
            let i = sh.desc.params.iter().position(|d| d.name == *name).unwrap_or_else(|| panic!("no param {name}"));
            sh.set(i, *v);
        }
        p.process(input, 0.0).unwrap()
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
            p.set_transport(&Transport { bpm, beat: pos as f64 / spb, playing: true, beats_per_bar: 4, sample_pos: pos as u64 });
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
