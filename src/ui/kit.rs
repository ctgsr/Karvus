//! Drum kit: up to 16 pads. A pad is a mix of layers, each a sound trimmed and run through its
//! own chain of shaping nodes (volume and pitch envelopes, EQ, compressor, saturation, blur,
//! resonance suppressor, stack… or any built-in effect), then the pad's own chain. A 16-step
//! loop plays the pads together; export writes one-shot WAVs with an SFZ map.
//! The UI is in `kit_ui.rs`.

use crate::audio::{load_file, save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::dsp::effects::EffectType;
use crate::dsp::resample::{resample_speed, Interp};
use crate::dsp::shaper::{self, Band, Envelope, Eq, PitchCurve};
use crate::multisample::{kit_sfz_text, safe_name};
use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const MAX_PADS: usize = 16;
pub const STEPS: usize = 16;

// ------------------------------------------------------------------ nodes

/// An impulse response loaded from a file (Blur).
#[derive(Clone)]
pub struct IrFile {
    pub path: PathBuf,
    pub buf: Arc<AudioBuf>,
}

impl std::fmt::Debug for IrFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ir({}, {:p})", self.path.display(), Arc::as_ptr(&self.buf))
    }
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    /// Any built-in effect, with its parameter values.
    Effect { ty: EffectType, values: Vec<f32> },
    Envelope(Envelope),
    Pitch(PitchCurve),
    Eq(Eq),
    /// Noise blur with its noise EQ and an optional impulse response file.
    Blur { values: Vec<f32>, bands: Vec<Band>, ir: Option<IrFile> },
    /// Resonance suppressor with its detection sensitivity curve (Hz, dB).
    Resonance { values: Vec<f32>, sensitivity: Vec<(f32, f32)> },
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub bypass: bool,
    /// View state (not part of the sound): the card is open, the selected point / band.
    pub open: bool,
    pub sel: Option<usize>,
}

/// The nodes offered first when adding, by category.
pub const NODE_MENU: &[(&str, &[&str])] = &[
    ("Shape", &["Envelope", "Gain", "Normalize", "Polarity", "DC remove", "Fade out", "Transient shaper"]),
    ("Tone", &["EQ", "Saturation", "Filter"]),
    ("Dynamics", &["Compressor", "Limiter", "Gate"]),
    ("Pitch", &["Pitch envelope", "Stack", "Frequency shift"]),
    ("Texture", &["Blur", "Resonance suppressor", "Reverb"]),
];

/// Short node names for effects whose own names are long.
const ALIASES: &[(&str, EffectType)] = &[
    ("Polarity", EffectType::Invert),
    ("DC remove", EffectType::DcRemove),
    ("Frequency shift", EffectType::FreqShift),
    ("Fade out", EffectType::FadeOut),
    ("Saturation", EffectType::Saturation),
    ("Filter", EffectType::Filter),
    ("Stack", EffectType::Stack),
];

impl Node {
    pub fn new(kind: NodeKind) -> Self {
        Self { kind, bypass: false, open: true, sel: None }
    }

    /// A node by its menu name (or any built-in effect's name).
    pub fn by_name(name: &str) -> Option<Node> {
        let fx = |t: EffectType| NodeKind::Effect { ty: t, values: t.defaults() };
        let kind = match name {
            "Envelope" => NodeKind::Envelope(Envelope::default()),
            "Pitch envelope" => NodeKind::Pitch(PitchCurve::default()),
            "EQ" => NodeKind::Eq(Eq::default()),
            "Blur" => NodeKind::Blur { values: EffectType::NoiseBlur.defaults(), bands: vec![Band::new(1000.0)], ir: None },
            "Resonance suppressor" => NodeKind::Resonance { values: EffectType::ResonanceSuppressor.defaults(), sensitivity: Vec::new() },
            n => match ALIASES.iter().find(|a| a.0 == n) {
                Some(a) => fx(a.1),
                None => fx(*EffectType::ALL.iter().find(|t| t.name() == n)?),
            },
        };
        Some(Node::new(kind))
    }

    pub fn name(&self) -> &'static str {
        match &self.kind {
            NodeKind::Effect { ty, .. } => ALIASES.iter().find(|a| a.1 == *ty).map(|a| a.0).unwrap_or(ty.name()),
            NodeKind::Envelope(_) => "Envelope",
            NodeKind::Pitch(_) => "Pitch envelope",
            NodeKind::Eq(_) => "EQ",
            NodeKind::Blur { .. } => "Blur",
            NodeKind::Resonance { .. } => "Resonance suppressor",
        }
    }

    pub fn process(&self, buf: &AudioBuf) -> AudioBuf {
        if self.bypass || buf.is_empty() {
            return buf.clone();
        }
        match &self.kind {
            NodeKind::Effect { ty, values } => ty.process(values, buf),
            NodeKind::Envelope(e) => shaper::apply_envelope(buf, e),
            NodeKind::Pitch(p) => shaper::apply_pitch_curve(buf, p),
            NodeKind::Eq(e) => shaper::apply_eq(buf, e),
            NodeKind::Blur { values: v, bands, ir } => crate::dsp::shape::noise_blur(
                buf,
                &crate::dsp::shape::BlurParams {
                    colour: v[0].round() as usize,
                    blend: v[1],
                    tail_ms: v[2],
                    tail_db: v[3],
                    width: v[4],
                    smoothness: v[5],
                    tone_hz: v[6],
                    seed: v[7] as u64,
                    bands: bands.clone(),
                    ir: ir.as_ref().map(|i| i.buf.clone()),
                },
            ),
            NodeKind::Resonance { values: v, sensitivity } => crate::dsp::shape::suppress_resonances(
                buf,
                &crate::dsp::shape::ResonanceParams {
                    depth: v[0],
                    sharpness: v[1],
                    selectivity: v[2],
                    attack_ms: v[3],
                    release_ms: v[4],
                    mix: v[5],
                    delta: v[6] > 0.5,
                    delta_gain_db: v[7],
                    sensitivity: sensitivity.clone(),
                },
            ),
        }
    }

    /// Hashes what changes the sound (not the view state).
    fn hash_sound(&self, h: &mut impl Hasher) {
        self.bypass.hash(h);
        format!("{:?}", self.kind).hash(h);
    }

    fn to_json(&self, save_ir: &mut dyn FnMut(&IrFile) -> Result<String>) -> Result<serde_json::Value> {
        let params = |ty: EffectType, v: &[f32]| -> serde_json::Value {
            ty.params().iter().zip(v).map(|(d, x)| (d.name.to_string(), serde_json::json!(x))).collect::<serde_json::Map<_, _>>().into()
        };
        let mut j = match &self.kind {
            NodeKind::Effect { ty, values } => serde_json::json!({ "type": "effect", "effect": ty.name(), "params": params(*ty, values) }),
            NodeKind::Envelope(e) => serde_json::json!({ "type": "envelope", "envelope": e }),
            NodeKind::Pitch(p) => serde_json::json!({ "type": "pitch", "curve": p }),
            NodeKind::Eq(e) => serde_json::json!({ "type": "eq", "eq": e }),
            NodeKind::Blur { values, bands, ir } => {
                let ir = match ir {
                    Some(i) => Some(save_ir(i)?),
                    None => None,
                };
                serde_json::json!({ "type": "blur", "params": params(EffectType::NoiseBlur, values), "bands": bands, "ir": ir })
            }
            NodeKind::Resonance { values, sensitivity } => {
                serde_json::json!({ "type": "resonance", "params": params(EffectType::ResonanceSuppressor, values), "sensitivity": sensitivity })
            }
        };
        j["bypass"] = serde_json::json!(self.bypass);
        Ok(j)
    }

    fn from_json(j: &serde_json::Value, load_ir: &dyn Fn(&str) -> Result<IrFile>) -> Option<Node> {
        let params = |ty: EffectType| -> Vec<f32> {
            let mut v = ty.defaults();
            for (d, x) in ty.params().iter().zip(v.iter_mut()) {
                if let Some(f) = j["params"].get(d.name).and_then(|f| f.as_f64()) {
                    *x = (f as f32).clamp(d.min, d.max);
                }
            }
            v
        };
        let kind = match j["type"].as_str()? {
            "effect" => {
                let ty = *EffectType::ALL.iter().find(|t| Some(t.name()) == j["effect"].as_str())?;
                NodeKind::Effect { ty, values: params(ty) }
            }
            "envelope" => NodeKind::Envelope(serde_json::from_value(j["envelope"].clone()).ok()?),
            "pitch" => NodeKind::Pitch(serde_json::from_value(j["curve"].clone()).ok()?),
            "eq" => NodeKind::Eq(serde_json::from_value(j["eq"].clone()).ok()?),
            "blur" => NodeKind::Blur {
                values: params(EffectType::NoiseBlur),
                bands: serde_json::from_value(j["bands"].clone()).unwrap_or_default(),
                ir: j["ir"].as_str().and_then(|p| load_ir(p).ok()),
            },
            "resonance" => NodeKind::Resonance {
                values: params(EffectType::ResonanceSuppressor),
                sensitivity: serde_json::from_value(j["sensitivity"].clone()).unwrap_or_default(),
            },
            _ => return None,
        };
        let mut n = Node::new(kind);
        n.open = false;
        n.bypass = j["bypass"].as_bool().unwrap_or(false);
        Some(n)
    }
}

/// Runs `chain[..upto]` over `buf`.
pub fn run_chain(chain: &[Node], buf: &AudioBuf, upto: usize) -> AudioBuf {
    let mut b = buf.clone();
    for n in chain.iter().take(upto) {
        b = n.process(&b);
    }
    b
}

// ------------------------------------------------------------------ layers and pads

#[derive(Clone)]
pub struct Layer {
    pub name: String,
    /// The sound as it first arrived (what "Dry" plays).
    pub original: Arc<AudioBuf>,
    /// The sound the chain starts from (the editor's "Store" and "Freeze" replace it).
    pub input: Arc<AudioBuf>,
    pub source: Option<PathBuf>,
    /// Trim of `input` (start, end) in samples; None = all of it.
    pub trim: Option<(usize, usize)>,
    /// Trim points jump to the nearest zero crossing.
    pub zero_snap: bool,
    pub chain: Vec<Node>,
    pub gain_db: f32,
    /// Start offset: positive delays the layer, negative skips into it.
    pub offset_ms: f32,
    /// Tape-style pitch (length changes with it).
    pub pitch: f32,
    pub mute: bool,
    pub solo: bool,
    /// View state: the trim and chain are shown.
    pub open: bool,
}

impl Layer {
    pub fn new(name: &str, buf: Arc<AudioBuf>, source: Option<PathBuf>) -> Self {
        Self {
            name: name.into(),
            original: buf.clone(),
            input: buf,
            source,
            trim: None,
            zero_snap: false,
            chain: Vec::new(),
            gain_db: 0.0,
            offset_ms: 0.0,
            pitch: 0.0,
            mute: false,
            solo: false,
            open: false,
        }
    }

    fn min_len(&self) -> usize {
        ((0.01 * self.input.sample_rate as f64) as usize).max(1).min(self.input.len())
    }

    /// The trim as played: (start, end), at least 10 ms long.
    pub fn trim_range(&self) -> (usize, usize) {
        let n = self.input.len();
        match self.trim {
            Some((s, e)) => {
                let min = self.min_len();
                let s = s.min(n.saturating_sub(min));
                (s, e.clamp(s + min, n))
            }
            None => (0, n),
        }
    }

    pub fn trimmed(&self) -> AudioBuf {
        let (s, e) = self.trim_range();
        if (s, e) == (0, self.input.len()) {
            (*self.input).clone()
        } else {
            self.input.slice(s, e)
        }
    }

    /// Sets the trim, snapping to zero crossings when asked; returns the trim used.
    pub fn set_trim(&mut self, start: usize, end: usize) -> (usize, usize) {
        let n = self.input.len();
        let (mut s, mut e) = (start.min(n), end.min(n));
        if self.zero_snap {
            let x = self.input.mono();
            s = shaper::nearest_zero_crossing(&x, s);
            e = if e >= n { n } else { shaper::nearest_zero_crossing(&x, e) };
        }
        let min = self.min_len();
        if e < s + min {
            e = (s + min).min(n);
            s = e.saturating_sub(min);
        }
        self.trim = if s == 0 && e == n { None } else { Some((s, e)) };
        (s, e)
    }

    /// Trims the silence at both ends (threshold 0.001, 5 ms kept).
    pub fn detect_silence(&mut self) -> bool {
        match shaper::detect_silence(&self.input, 0.001) {
            Some((s, e)) => {
                self.set_trim(s, e);
                true
            }
            None => false,
        }
    }

    fn sound_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (Arc::as_ptr(&self.input) as usize, self.trim).hash(&mut h);
        for n in &self.chain {
            n.hash_sound(&mut h);
        }
        h.finish()
    }

    /// The trimmed input through the chain up to node `upto` (all of it when None).
    pub fn render(&self, upto: Option<usize>, cache: &mut RenderCache) -> Arc<AudioBuf> {
        let upto = upto.unwrap_or(self.chain.len()).min(self.chain.len());
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (Arc::as_ptr(&self.input) as usize, self.trim).hash(&mut h);
        let mut keys = vec![h.finish()];
        for n in self.chain.iter().take(upto) {
            n.hash_sound(&mut h);
            keys.push(h.finish());
        }
        // start from the longest cached prefix of the chain
        let (start, mut b) = (0..keys.len())
            .rev()
            .find_map(|i| cache.get(keys[i]).map(|b| (i, b)))
            .unwrap_or_else(|| {
                let t = Arc::new(self.trimmed());
                cache.put(keys[0], t.clone());
                (0, t)
            });
        for (i, n) in self.chain.iter().enumerate().take(upto).skip(start) {
            b = Arc::new(n.process(&b));
            cache.put(keys[i + 1], b.clone());
        }
        b
    }
}

/// Renders kept between frames, by the hash of what produced them.
#[derive(Default)]
pub struct RenderCache {
    map: HashMap<u64, (Arc<AudioBuf>, u64)>,
    tick: u64,
}

impl RenderCache {
    fn get(&mut self, k: u64) -> Option<Arc<AudioBuf>> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(&k).map(|e| {
            e.1 = t;
            e.0.clone()
        })
    }
    fn put(&mut self, k: u64, b: Arc<AudioBuf>) {
        self.tick += 1;
        if self.map.len() >= 96 {
            // drop the least recently used half
            let mut ages: Vec<u64> = self.map.values().map(|e| e.1).collect();
            ages.sort();
            let cut = ages[ages.len() / 2];
            self.map.retain(|_, e| e.1 > cut);
        }
        self.map.insert(k, (b, self.tick));
    }
}

#[derive(Clone)]
pub struct Pad {
    pub name: String,
    pub layers: Vec<Layer>,
    /// Nodes after the layers are mixed.
    pub chain: Vec<Node>,
    pub steps: [bool; STEPS],
    pub volume_db: f32,
    pub mute: bool,
    pub solo: bool,
    /// View state: the pad chain is shown.
    pub chain_open: bool,
}

fn db(x: f32) -> f32 {
    10f32.powf(x / 20.0)
}

/// `buf` at sample rate `sr` with `nch` channels, played `speed` times faster.
fn conform(buf: &AudioBuf, sr: u32, nch: usize, speed: f64) -> AudioBuf {
    let speed = speed * buf.sample_rate as f64 / sr as f64;
    let b = if (speed - 1.0).abs() < 1e-9 { buf.clone() } else { buf.map_channels(|_, c| resample_speed(c, speed, Interp::Sinc)) };
    let mut b = b.with_channels(nch);
    b.sample_rate = sr;
    b
}

fn add_at(out: &mut AudioBuf, src: &AudioBuf, at: isize, gain: f32) {
    let skip = (-at).max(0) as usize;
    let at = at.max(0) as usize;
    let need = at + src.len().saturating_sub(skip);
    if out.len() < need {
        out.resize(need);
    }
    for (o, s) in out.channels.iter_mut().zip(&src.channels) {
        for (i, v) in s.iter().enumerate().skip(skip) {
            o[at + i - skip] += v * gain;
        }
    }
}

/// Mute / solo: with any solo (even on a muted item), only soloed, unmuted items play.
pub fn audible<T>(items: &[T], mute: impl Fn(&T) -> bool, solo: impl Fn(&T) -> bool) -> Vec<usize> {
    let any_solo = items.iter().any(&solo);
    (0..items.len()).filter(|&i| !mute(&items[i]) && (!any_solo || solo(&items[i]))).collect()
}

impl Pad {
    pub fn new(name: &str, layer: Layer) -> Self {
        Self { name: name.into(), layers: vec![layer], chain: Vec::new(), steps: [false; STEPS], volume_db: 0.0, mute: false, solo: false, chain_open: false }
    }

    pub fn sample_rate(&self) -> u32 {
        self.layers.first().map(|l| l.input.sample_rate).unwrap_or(44100)
    }

    pub fn is_empty(&self) -> bool {
        self.layers.iter().all(|l| l.input.is_empty())
    }

    /// The audible layers rendered (with their pitch, at `sr`, gained): (layer, start, audio).
    pub fn placed_layers(&self, sr: u32, cache: &mut RenderCache) -> Vec<(usize, isize, AudioBuf)> {
        audible(&self.layers, |l| l.mute, |l| l.solo)
            .into_iter()
            .map(|i| {
                let l = &self.layers[i];
                let r = l.render(None, cache);
                let mut b = conform(&r, sr, r.num_channels().clamp(1, 2), 2f64.powf(l.pitch as f64 / 12.0));
                let g = db(l.gain_db);
                b.channels.iter_mut().flatten().for_each(|s| *s *= g);
                (i, (l.offset_ms / 1000.0 * sr as f32).round() as isize, b)
            })
            .collect()
    }

    /// The layers mixed (before the pad chain).
    pub fn mix(&self, sr: u32, cache: &mut RenderCache) -> AudioBuf {
        let placed = self.placed_layers(sr, cache);
        let nch = placed.iter().map(|p| p.2.num_channels()).max().unwrap_or(1);
        let mut out = AudioBuf::new(nch, 0, sr);
        for (_, at, b) in &placed {
            add_at(&mut out, &b.with_channels(nch), *at, 1.0);
        }
        out
    }

    /// The finished hit: the mix through the pad chain (up to node `upto`), times the volume.
    pub fn render(&self, upto: Option<usize>, cache: &mut RenderCache) -> AudioBuf {
        let sr = self.sample_rate();
        let mut out = run_chain(&self.chain, &self.mix(sr, cache), upto.unwrap_or(self.chain.len()));
        let v = db(self.volume_db);
        out.channels.iter_mut().flatten().for_each(|s| *s *= v);
        out
    }

    /// The layers as they arrived, at their offsets, unshaped.
    pub fn render_dry(&self) -> AudioBuf {
        let sr = self.sample_rate();
        let nch = self.layers.iter().map(|l| l.original.num_channels()).max().unwrap_or(1).min(2);
        let mut out = AudioBuf::new(nch, 0, sr);
        for i in audible(&self.layers, |l| l.mute, |l| l.solo) {
            let l = &self.layers[i];
            add_at(&mut out, &conform(&l.original, sr, nch, 1.0), (l.offset_ms / 1000.0 * sr as f32).round() as isize, 1.0);
        }
        out
    }

    fn hash_sound(&self, h: &mut impl Hasher) {
        (self.volume_db.to_bits(), self.mute, self.solo).hash(h);
        for l in &self.layers {
            (l.sound_key(), l.gain_db.to_bits(), l.offset_ms.to_bits(), l.pitch.to_bits(), l.mute, l.solo, &l.name).hash(h);
        }
        for n in &self.chain {
            n.hash_sound(h);
        }
    }
}

// ------------------------------------------------------------------ the loop

/// A built-in rhythm for the first three pads (kick, snare, hat by convention).
pub struct RhythmPreset {
    pub name: &'static str,
    pub hits: [&'static [usize]; 3],
}

pub const PRESETS: [RhythmPreset; 4] = [
    RhythmPreset { name: "Basic beat", hits: [&[0, 8], &[4, 12], &[0, 2, 4, 6, 8, 10, 12, 14]] },
    RhythmPreset { name: "Four on the floor", hits: [&[0, 4, 8, 12], &[4, 12], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]] },
    RhythmPreset { name: "Half time", hits: [&[0], &[8], &[0, 4, 8, 12]] },
    RhythmPreset { name: "Clear", hits: [&[], &[], &[]] },
];

// ------------------------------------------------------------------ export

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Normalize {
    AsIs,
    Zero,
    MinusOne,
    MinusThree,
}

impl Normalize {
    pub const ALL: [Normalize; 4] = [Normalize::AsIs, Normalize::Zero, Normalize::MinusOne, Normalize::MinusThree];
    pub fn label(self) -> &'static str {
        match self {
            Normalize::AsIs => "As is",
            Normalize::Zero => "0 dBFS",
            Normalize::MinusOne => "-1 dBFS",
            Normalize::MinusThree => "-3 dBFS",
        }
    }
    fn target(self) -> Option<f32> {
        match self {
            Normalize::AsIs => None,
            Normalize::Zero => Some(0.0),
            Normalize::MinusOne => Some(-1.0),
            Normalize::MinusThree => Some(-3.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExportOpts {
    pub format: WavFormat,
    pub normalize: Normalize,
    /// Cut trailing silence, keeping a 50 ms tail.
    pub trim_tail: bool,
    /// Keep two channels instead of mixing to mono.
    pub stereo: bool,
    pub sfz: bool,
    /// Key of the first pad in the SFZ map (later pads take the following keys).
    pub root: u8,
    /// Added to every file name.
    pub suffix: String,
    /// Replace existing files instead of numbering new names.
    pub overwrite: bool,
}

impl Default for ExportOpts {
    fn default() -> Self {
        Self { format: WavFormat::Pcm24, normalize: Normalize::AsIs, trim_tail: false, stereo: false, sfz: true, root: 48, suffix: String::new(), overwrite: false }
    }
}

impl ExportOpts {
    /// Quick export: 24-bit, -1 dBFS, tail trimmed, mono, replacing an earlier quick export.
    pub fn quick() -> Self {
        Self { format: WavFormat::Pcm24, normalize: Normalize::MinusOne, trim_tail: true, stereo: false, sfz: false, root: 48, suffix: "_shaped".into(), overwrite: true }
    }

    /// A rendered hit as it is written: tail trimmed, mono unless stereo, peak-normalized.
    pub fn prepare(&self, buf: &AudioBuf) -> AudioBuf {
        let mut b = if self.trim_tail { shaper::trim_tail(buf) } else { buf.clone() };
        if !self.stereo && b.num_channels() > 1 {
            b = AudioBuf::from_channels(vec![b.mono()], b.sample_rate);
        }
        if let Some(t) = self.normalize.target() {
            crate::dsp::clean::normalize(&mut b, t);
        }
        b
    }
}

/// A file name suffix without path separators, characters Windows forbids, or '#'.
pub fn clean_suffix(s: &str) -> String {
    s.replace('#', "s").chars().filter(|c| !r#"/\:*?"<>|"#.contains(*c) && !c.is_control()).collect()
}

/// `dir/stem.wav`, numbered (`stem_2.wav`…) unless `overwrite`, never one of `used`.
fn export_path(dir: &Path, stem: &str, used: &[PathBuf], overwrite: bool) -> PathBuf {
    let p = dir.join(format!("{stem}.wav"));
    if !used.contains(&p) && (overwrite || !p.exists()) {
        return p;
    }
    (2..).map(|i| dir.join(format!("{stem}_{i}.wav"))).find(|p| !used.contains(p) && (overwrite || !p.exists())).unwrap()
}

// ------------------------------------------------------------------ the kit

#[derive(Clone)]
struct Snapshot {
    pads: Vec<Pad>,
    bpm: f32,
}

pub struct Kit {
    pub pads: Vec<Pad>,
    pub selected: usize,
    pub bpm: f32,
    pub reference: Option<(String, Arc<AudioBuf>)>,
    /// The (pad, layer) the editor holds, so "Store" knows where it goes.
    pub editing: Option<(usize, usize)>,
    pub export: ExportOpts,
    pub looping: bool,
    pub loop_key: u64,
    pub cache: RenderCache,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last: Option<(u64, Snapshot)>,
}

impl Default for Kit {
    fn default() -> Self {
        Self {
            pads: Vec::new(),
            selected: 0,
            bpm: 140.0,
            reference: None,
            editing: None,
            export: ExportOpts::default(),
            looping: false,
            loop_key: 0,
            cache: RenderCache::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            last: None,
        }
    }
}

impl Kit {
    fn sr(&self) -> u32 {
        let aud = audible(&self.pads, |p| p.mute, |p| p.solo);
        aud.iter().map(|&i| &self.pads[i]).find(|p| !p.is_empty()).or(self.pads.first()).map(|p| p.sample_rate()).unwrap_or(44100)
    }

    /// One bar of sixteenth notes at `bpm`; hits overlap and sum and are cut at the bar end.
    pub fn render_loop(&mut self) -> AudioBuf {
        let sr = self.sr();
        let bpm = self.bpm.clamp(20.0, 300.0) as f64;
        let step = |k: usize| (k as f64 * 60.0 / bpm / 4.0 * sr as f64) as usize;
        let len = step(STEPS);
        let mut out = AudioBuf::new(2, len, sr);
        for i in audible(&self.pads, |p| p.mute, |p| p.solo) {
            if !self.pads[i].steps.iter().any(|s| *s) {
                continue;
            }
            let hit = conform(&self.pads[i].render(None, &mut self.cache), sr, 2, 1.0);
            for k in (0..STEPS).filter(|k| self.pads[i].steps[*k]) {
                let at = step(k);
                for (o, s) in out.channels.iter_mut().zip(&hit.channels) {
                    for (j, v) in s.iter().enumerate().take(len.saturating_sub(at)) {
                        o[at + j] += v;
                    }
                }
            }
        }
        out
    }

    /// Changes whenever the kit would sound or export differently.
    pub fn sound_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.bpm.to_bits().hash(&mut h);
        self.pads.len().hash(&mut h);
        for p in &self.pads {
            p.steps.hash(&mut h);
            p.name.hash(&mut h);
            p.hash_sound(&mut h);
        }
        h.finish()
    }

    pub fn apply_preset(&mut self, i: usize) {
        if let Some(pr) = PRESETS.get(i) {
            for (k, p) in self.pads.iter_mut().enumerate() {
                p.steps = [false; STEPS];
                for &s in pr.hits.get(k).copied().unwrap_or(&[]) {
                    p.steps[s] = true;
                }
            }
        }
    }

    pub fn add_pad(&mut self, name: &str, layer: Layer) -> Option<usize> {
        if self.pads.len() >= MAX_PADS {
            return None;
        }
        let mut pad = Pad::new(name, layer);
        if self.pads.is_empty() {
            for k in [0, 4, 8, 12] {
                pad.steps[k] = true;
            }
        }
        self.pads.push(pad);
        self.selected = self.pads.len() - 1;
        Some(self.selected)
    }

    pub fn remove_pad(&mut self, i: usize) {
        if i < self.pads.len() {
            self.pads.remove(i);
            self.selected = self.selected.min(self.pads.len().saturating_sub(1));
            self.editing = match self.editing {
                Some((p, _)) if p == i => None,
                Some((p, l)) if p > i => Some((p - 1, l)),
                e => e,
            };
        }
    }

    pub fn move_pad(&mut self, from: usize, to: usize) {
        if from < self.pads.len() && to < self.pads.len() && from != to {
            let p = self.pads.remove(from);
            self.pads.insert(to, p);
            if self.selected == from {
                self.selected = to;
            }
            self.editing = None;
        }
    }

    /// Pad `pi`'s mix through its chain up to node `upto` (before the volume), cached.
    pub fn pad_chain_at(&mut self, pi: usize, upto: usize) -> Arc<AudioBuf> {
        let pad = &self.pads[pi];
        let mut h = std::collections::hash_map::DefaultHasher::new();
        "pad mix".hash(&mut h);
        for l in &pad.layers {
            (l.sound_key(), l.gain_db.to_bits(), l.offset_ms.to_bits(), l.pitch.to_bits(), l.mute, l.solo).hash(&mut h);
        }
        let mut keys = vec![h.finish()];
        for n in pad.chain.iter().take(upto) {
            n.hash_sound(&mut h);
            keys.push(h.finish());
        }
        let upto = keys.len() - 1;
        let (start, mut b) = match (0..keys.len()).rev().find_map(|i| self.cache.get(keys[i]).map(|b| (i, b))) {
            Some(x) => x,
            None => {
                let m = Arc::new(pad.mix(pad.sample_rate(), &mut self.cache));
                self.cache.put(keys[0], m.clone());
                (0, m)
            }
        };
        for i in start..upto {
            b = Arc::new(self.pads[pi].chain[i].process(&b));
            self.cache.put(keys[i + 1], b.clone());
        }
        b
    }

    // ------------------------------------------------ undo

    /// Records an undo step if the kit changed since the last call (call after a gesture).
    pub fn checkpoint(&mut self) {
        let key = self.sound_key();
        match self.last.take() {
            Some((k, s)) if k == key => self.last = Some((k, s)),
            Some((_, prev)) => {
                self.undo.push(prev);
                if self.undo.len() > 100 {
                    self.undo.remove(0);
                }
                self.redo.clear();
                self.last = Some((key, self.snapshot()));
            }
            None => self.last = Some((key, self.snapshot())),
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { pads: self.pads.clone(), bpm: self.bpm }
    }

    fn restore(&mut self, s: Snapshot) {
        self.pads = s.pads;
        self.bpm = s.bpm;
        self.selected = self.selected.min(self.pads.len().saturating_sub(1));
        self.editing = None;
        self.last = Some((self.sound_key(), self.snapshot()));
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        self.checkpoint();
        if let Some(s) = self.undo.pop() {
            self.redo.push(self.snapshot());
            self.restore(s);
        }
    }

    pub fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            self.undo.push(self.snapshot());
            self.restore(s);
        }
    }

    // ------------------------------------------------ export

    /// Writes one file per non-empty pad (muted ones too) as `NAME<suffix>.wav`, plus
    /// `kit.sfz` on consecutive keys from the root. Returns the files written.
    pub fn export(&mut self, dir: &Path) -> Result<Vec<PathBuf>> {
        std::fs::create_dir_all(dir)?;
        let opts = self.export.clone();
        let suffix = clean_suffix(&opts.suffix);
        let mut files = Vec::new();
        let mut mapped = Vec::new();
        for i in 0..self.pads.len() {
            if self.pads[i].is_empty() {
                continue;
            }
            let b = opts.prepare(&self.pads[i].render(None, &mut self.cache));
            let path = export_path(dir, &format!("{}{suffix}", safe_name(&self.pads[i].name)), &files, opts.overwrite);
            save_wav(&path, &b, opts.format, &SampleMeta::default())?;
            let key = (opts.root as usize + mapped.len()).min(127) as u8;
            mapped.push((self.pads[i].name.clone(), path.file_name().unwrap().to_string_lossy().to_string(), key));
            files.push(path);
        }
        if opts.sfz && !mapped.is_empty() {
            std::fs::write(dir.join("kit.sfz"), kit_sfz_text(&mapped))?;
        }
        Ok(files)
    }

    /// Quick export of pad `i` as `SOURCE_shaped.wav` next to its first layer's source file.
    pub fn quick_export(&mut self, i: usize) -> Result<PathBuf> {
        let pad = self.pads.get(i).ok_or_else(|| anyhow!("no pad"))?;
        let src = pad.layers.iter().find_map(|l| l.source.clone()).ok_or_else(|| anyhow!("the pad has no source file"))?;
        let dir = src.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| safe_name(&pad.name));
        let o = ExportOpts::quick();
        let path = export_path(&dir, &format!("{stem}{}", o.suffix), &[], true);
        if path == src {
            return Err(anyhow!("that would overwrite the source"));
        }
        let b = o.prepare(&self.pads[i].render(None, &mut self.cache));
        save_wav(&path, &b, o.format, &SampleMeta::default())?;
        Ok(path)
    }

    // ------------------------------------------------ save / load

    /// Saves the kit as `path` (JSON) plus a `NAME_files` folder with the audio.
    pub fn save(&self, path: &Path) -> Result<()> {
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "kit".into());
        let files = format!("{stem}_files");
        let dir = path.with_file_name(&files);
        std::fs::create_dir_all(&dir)?;
        let mut written: HashMap<usize, String> = HashMap::new();
        let mut save_buf = |b: &Arc<AudioBuf>, name: String| -> Result<String> {
            if let Some(n) = written.get(&(Arc::as_ptr(b) as usize)) {
                return Ok(n.clone());
            }
            save_wav(&dir.join(&name), b, WavFormat::Float32, &SampleMeta::default())?;
            let rel = format!("{files}/{name}");
            written.insert(Arc::as_ptr(b) as usize, rel.clone());
            Ok(rel)
        };
        let mut pads = Vec::new();
        for (pi, p) in self.pads.iter().enumerate() {
            let mut layers = Vec::new();
            for (li, l) in p.layers.iter().enumerate() {
                let audio = save_buf(&l.input, format!("p{pi:02}_l{li:02}.wav"))?;
                let dry = save_buf(&l.original, format!("p{pi:02}_l{li:02}_dry.wav"))?;
                let mut chain = Vec::new();
                for (ni, n) in l.chain.iter().enumerate() {
                    chain.push(n.to_json(&mut |ir| save_buf(&ir.buf, format!("p{pi:02}_l{li:02}_n{ni:02}_ir.wav")))?);
                }
                layers.push(serde_json::json!({
                    "name": l.name, "audio": audio, "dry": dry, "source": l.source, "trim": l.trim, "zero_snap": l.zero_snap,
                    "chain": chain, "gain_db": l.gain_db, "offset_ms": l.offset_ms, "pitch": l.pitch, "mute": l.mute, "solo": l.solo,
                }));
            }
            let mut chain = Vec::new();
            for (ni, n) in p.chain.iter().enumerate() {
                chain.push(n.to_json(&mut |ir| save_buf(&ir.buf, format!("p{pi:02}_n{ni:02}_ir.wav")))?);
            }
            pads.push(serde_json::json!({
                "name": p.name, "steps": p.steps.to_vec(), "volume_db": p.volume_db, "mute": p.mute, "solo": p.solo,
                "layers": layers, "chain": chain,
            }));
        }
        let e = &self.export;
        let doc = serde_json::json!({
            "karvus_kit": 2, "bpm": self.bpm, "pads": pads,
            "export": { "sfz": e.sfz, "root": e.root, "suffix": e.suffix, "trim_tail": e.trim_tail, "stereo": e.stereo },
        });
        std::fs::write(path, serde_json::to_string_pretty(&doc)?)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Kit> {
        let doc: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
        if doc.get("karvus_kit").is_none() {
            return Err(anyhow!("not a kit file"));
        }
        let base = path.parent().unwrap_or(Path::new("."));
        // audio paths must stay inside the kit's folder
        let resolve = |rel: &str| -> Result<PathBuf> {
            let rp = Path::new(rel);
            if rp.is_absolute() || rp.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
                return Err(anyhow!("bad audio path {rel}"));
            }
            Ok(base.join(rp))
        };
        let mut loaded: HashMap<String, Arc<AudioBuf>> = HashMap::new();
        let mut audio = |v: &serde_json::Value| -> Result<Arc<AudioBuf>> {
            let rel = v.as_str().ok_or_else(|| anyhow!("missing audio"))?;
            if let Some(b) = loaded.get(rel) {
                return Ok(b.clone());
            }
            let p = resolve(rel)?;
            let b = Arc::new(load_file(&p).with_context(|| p.display().to_string())?.0);
            loaded.insert(rel.to_string(), b.clone());
            Ok(b)
        };
        let load_ir = |rel: &str| -> Result<IrFile> {
            let p = resolve(rel)?;
            Ok(IrFile { buf: Arc::new(load_file(&p)?.0), path: p })
        };
        let chain = |v: &serde_json::Value| -> Vec<Node> { v.as_array().into_iter().flatten().filter_map(|n| Node::from_json(n, &load_ir)).collect() };
        let f = |v: &serde_json::Value, k: &str, d: f64| v.get(k).and_then(|x| x.as_f64()).unwrap_or(d) as f32;
        let mut kit = Kit { bpm: f(&doc, "bpm", 140.0).clamp(20.0, 300.0), ..Default::default() };
        let ex = &doc["export"];
        kit.export.sfz = ex["sfz"].as_bool().or(doc["write_sfz"].as_bool()).unwrap_or(true);
        kit.export.root = ex["root"].as_u64().unwrap_or(48).min(127) as u8;
        kit.export.suffix = ex["suffix"].as_str().unwrap_or("").into();
        kit.export.trim_tail = ex["trim_tail"].as_bool().unwrap_or(false);
        kit.export.stereo = ex["stereo"].as_bool().unwrap_or(false);
        for p in doc["pads"].as_array().into_iter().flatten().take(MAX_PADS) {
            let mut layers = Vec::new();
            for l in p["layers"].as_array().into_iter().flatten() {
                let input = audio(&l["audio"])?;
                let original = audio(&l["dry"]).unwrap_or_else(|_| input.clone());
                let trim: Option<(usize, usize)> = serde_json::from_value(l["trim"].clone()).ok().flatten();
                layers.push(Layer {
                    name: l["name"].as_str().unwrap_or("layer").into(),
                    trim: trim.filter(|(s, e)| s < e && *e <= input.len()),
                    original,
                    input,
                    source: l["source"].as_str().map(PathBuf::from),
                    zero_snap: l["zero_snap"].as_bool().unwrap_or(false),
                    chain: chain(&l["chain"]),
                    gain_db: f(l, "gain_db", 0.0).clamp(-96.0, 24.0),
                    offset_ms: f(l, "offset_ms", 0.0).clamp(-10000.0, 10000.0),
                    pitch: f(l, "pitch", 0.0).clamp(-48.0, 48.0),
                    mute: l["mute"].as_bool().unwrap_or(false),
                    solo: l["solo"].as_bool().unwrap_or(false),
                    open: false,
                });
            }
            let mut steps = [false; STEPS];
            for (s, v) in steps.iter_mut().zip(p["steps"].as_array().into_iter().flatten()) {
                *s = v.as_bool().unwrap_or(false);
            }
            kit.pads.push(Pad {
                name: p["name"].as_str().unwrap_or("pad").into(),
                layers,
                chain: chain(&p["chain"]),
                steps,
                volume_db: f(p, "volume_db", 0.0).clamp(-96.0, 24.0),
                mute: p["mute"].as_bool().unwrap_or(false),
                solo: p["solo"].as_bool().unwrap_or(false),
                chain_open: false,
            });
        }
        kit.checkpoint();
        Ok(kit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(len: usize) -> Arc<AudioBuf> {
        let mut x = vec![0.0f32; len];
        x[0] = 1.0;
        Arc::new(AudioBuf::from_channels(vec![x], 1000))
    }

    #[test]
    fn layers_mix_at_offsets_and_gains_with_solo() {
        let mut kit = Kit::default();
        kit.add_pad("kick", Layer::new("a", click(10), None)).unwrap();
        let mut l = Layer::new("b", click(10), None);
        l.offset_ms = 5.0;
        l.gain_db = -6.0;
        kit.pads[0].layers.push(l);
        let b = kit.pads[0].render(None, &mut kit.cache);
        assert_eq!(b.len(), 15);
        assert_eq!(b.channels[0][0], 1.0);
        assert!((b.channels[0][5] - db(-6.0)).abs() < 1e-6);
        // negative offsets skip into the layer
        kit.pads[0].layers[1].offset_ms = -1.0;
        assert_eq!(kit.pads[0].render(None, &mut kit.cache).len(), 10);
        // solo: only the soloed layer plays
        kit.pads[0].layers[1].offset_ms = 5.0;
        kit.pads[0].layers[1].solo = true;
        let b = kit.pads[0].render(None, &mut kit.cache);
        assert_eq!(b.channels[0][0], 0.0);
        // a solo on a muted item silences everything
        assert_eq!(audible(&[(true, true), (false, false)], |x| x.0, |x| x.1), Vec::<usize>::new());
    }

    #[test]
    fn layer_trim_chain_and_listen_points() {
        let sr = 1000;
        let x: Vec<f32> = (0..1000).map(|i| if (200..700).contains(&i) { 0.5 } else { 0.0 }).collect();
        let mut l = Layer::new("a", Arc::new(AudioBuf::from_channels(vec![x], sr)), None);
        assert!(l.detect_silence());
        assert_eq!(l.trim, Some((195, 705)));
        assert_eq!(l.trimmed().len(), 510);
        l.chain.push(Node::by_name("Gain").unwrap());
        if let NodeKind::Effect { values, .. } = &mut l.chain[0].kind {
            values[0] = -6.0206;
        }
        l.chain.push(Node::by_name("Polarity").unwrap());
        let mut cache = RenderCache::default();
        assert!((l.render(None, &mut cache).channels[0][100] + 0.25).abs() < 1e-4);
        assert!((l.render(Some(1), &mut cache).channels[0][100] - 0.25).abs() < 1e-4);
        assert!((l.render(Some(0), &mut cache).channels[0][100] - 0.5).abs() < 1e-6);
        l.chain[1].bypass = true;
        assert!((l.render(None, &mut cache).channels[0][100] - 0.25).abs() < 1e-4);
        // at least 10 ms stays
        l.set_trim(500, 501);
        assert_eq!(l.trimmed().len(), 10);
        for name in NODE_MENU.iter().flat_map(|c| c.1.iter()) {
            assert!(Node::by_name(name).is_some(), "{name}");
        }
    }

    #[test]
    fn loop_places_steps_cuts_at_the_bar_and_presets() {
        let mut kit = Kit::default();
        kit.bpm = 150.0; // 100 ms per sixteenth at 1 kHz
        kit.add_pad("hat", Layer::new("a", click(150), None)).unwrap();
        kit.pads[0].steps = [false; STEPS];
        kit.pads[0].steps[1] = true;
        kit.pads[0].steps[15] = true;
        let b = kit.render_loop();
        assert_eq!(b.len(), 1600);
        assert_eq!(b.channels[0][100], 1.0);
        assert_eq!(b.channels[0][1500], 1.0);
        assert_eq!(b.channels[0][0], 0.0, "no wrap");
        kit.add_pad("b", Layer::new("b", click(1), None));
        kit.apply_preset(0);
        assert_eq!(kit.pads[0].steps.iter().filter(|s| **s).count(), 2);
        assert_eq!(kit.pads[1].steps.iter().filter(|s| **s).count(), 2);
        kit.pads[1].mute = true;
        kit.pads[0].steps = [false; STEPS];
        assert!(kit.render_loop().channels[0].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn undo_redo() {
        let mut kit = Kit::default();
        kit.checkpoint();
        kit.add_pad("a", Layer::new("a", click(10), None));
        kit.checkpoint();
        kit.pads[0].volume_db = -6.0;
        kit.checkpoint();
        kit.undo();
        assert_eq!(kit.pads[0].volume_db, 0.0);
        kit.undo();
        assert!(kit.pads.is_empty());
        kit.redo();
        kit.redo();
        assert_eq!(kit.pads[0].volume_db, -6.0);
        assert!(!kit.can_redo());
    }

    #[test]
    fn kit_saves_loads_and_exports() {
        let dir = std::env::temp_dir().join(format!("karvus_kit_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut kit = Kit::default();
        kit.bpm = 128.0;
        kit.add_pad("Kick 1", Layer::new("a", click(100), None)).unwrap();
        kit.pads[0].layers[0].pitch = 12.0;
        kit.pads[0].layers[0].chain.push(Node::by_name("Envelope").unwrap());
        kit.pads[0].layers[0].chain.push(Node::by_name("Compressor").unwrap());
        kit.pads[0].chain.push(Node::by_name("EQ").unwrap());
        let ir = Arc::new(AudioBuf::from_channels(vec![vec![1.0, 0.5]], 1000));
        kit.pads[0].chain.push(Node::new(NodeKind::Blur { values: EffectType::NoiseBlur.defaults(), bands: vec![], ir: Some(IrFile { path: "ir.wav".into(), buf: ir }) }));
        kit.add_pad("Snare#2", Layer::new("b", click(50), None)).unwrap();
        kit.pads[1].layers[0].trim = Some((0, 40));
        let path = dir.join("my.karvuskit");
        kit.save(&path).unwrap();
        let mut k = Kit::load(&path).unwrap();
        assert_eq!(k.pads.len(), 2);
        assert_eq!(k.bpm, 128.0);
        assert_eq!(k.pads[0].layers[0].pitch, 12.0);
        assert_eq!(k.pads[0].layers[0].chain.len(), 2);
        assert_eq!(k.pads[0].chain.len(), 2);
        assert!(matches!(&k.pads[0].chain[1].kind, NodeKind::Blur { ir: Some(_), .. }));
        assert_eq!(k.pads[1].layers[0].trim, Some((0, 40)));
        assert_eq!(k.pads[1].name, "Snare#2");
        let out = dir.join("export");
        k.export = ExportOpts { suffix: "_x".into(), ..Default::default() };
        assert_eq!(k.export(&out).unwrap().len(), 2);
        let sfz = std::fs::read_to_string(out.join("kit.sfz")).unwrap();
        assert!(sfz.contains("// Snare#2\n<region>\nsample=Snares2_x.wav\nkey=49\n"), "{sfz}");
        // exporting again numbers new files instead of replacing
        let again = k.export(&out).unwrap();
        assert!(again[0].ends_with("Kick 1_x_2.wav"), "{:?}", again);
        // audio paths that leave the kit's folder are refused
        let bad = std::fs::read_to_string(&path).unwrap().replacen("my_files/p00_l00.wav", "../x.wav", 1);
        std::fs::write(&path, bad).unwrap();
        assert!(Kit::load(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
