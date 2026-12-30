//! Effect graph: effects as nodes joined by wires, so sound can split, run side by side and
//! come together again, with eight macros, LFOs, envelopes and followers that each move any
//! number of parameters.
//!
//! The UI thread owns the `Graph` (in the device's `Shared`). Every change makes a `Plan`: the
//! nodes in order, with buffers and delays ready, which reaches the audio thread through the
//! device's mail and takes over the running state of the one before.

use super::ott::{Split, ThreeBands};
use super::{Cx, Desc, Dsp, Shared};
use crate::dsp::effects::{lin, ParamDesc};
use crate::dsp::rt::{db_to_gain, gain_to_db, lfo_shape, peak, sync_beats, Delay, LFO_SHAPES, SYNC_CHOICES};
use crate::plugins::{Format, MidiEvent, PluginRef, SharedPlugin, BLOCK};
use crate::presets::ChainFx;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::sync::Arc;

pub const ID: &str = "karvus.graph";
pub const MACROS: usize = 8;
const OUTPUT: usize = MACROS;
/// Meters: what each modulator puts out now (-1..1), in the graph's order.
pub const M_MODS: usize = 0;
pub const MAX_MODS: usize = 12;
const MAX_NODES: usize = 48;
const MAX_WIRES: usize = 200;
const MAX_LINKS: usize = 200;
/// Longest delay a branch is evened out by (samples).
const MAX_DELAY: usize = 1 << 16;
/// Modulated parameters move this often (samples).
const STEP: usize = 128;

const P: &[ParamDesc] = &[
    lin("Macro 1", 0.0, 100.0, 0.0, "%"),
    lin("Macro 2", 0.0, 100.0, 0.0, "%"),
    lin("Macro 3", 0.0, 100.0, 0.0, "%"),
    lin("Macro 4", 0.0, 100.0, 0.0, "%"),
    lin("Macro 5", 0.0, 100.0, 0.0, "%"),
    lin("Macro 6", 0.0, 100.0, 0.0, "%"),
    lin("Macro 7", 0.0, 100.0, 0.0, "%"),
    lin("Macro 8", 0.0, 100.0, 0.0, "%"),
    lin("Output", -36.0, 24.0, 0.0, "dB"),
];

pub static DESC: Desc = Desc {
    id: ID,
    name: "Effect Graph",
    category: "Mixing",
    instrument: false,
    help: "Effects wired as nodes. Drag from a node's right side to another's left side to join them; click a wire to set its level or remove it.",
    params: P,
    meters: MAX_MODS,
    scope: 0,
    new: || Box::new(Runner::default()),
};

// ------------------------------------------------------------------------------ the model

#[derive(Clone)]
pub struct Fx {
    pub r: PluginRef,
    pub name: String,
    pub plugin: SharedPlugin,
    pub builtin: Option<Arc<Shared>>,
}

#[derive(Clone)]
pub enum Kind {
    In,
    Out,
    Fx(Fx),
    /// Low, mid and high, split at two frequencies.
    Bands { low: f32, high: f32 },
    MidSide,
    LeftRight,
}

impl Kind {
    pub fn outs(&self) -> &'static [&'static str] {
        match self {
            Kind::Out => &[],
            Kind::Bands { .. } => &["Low", "Mid", "High"],
            Kind::MidSide => &["Mid", "Side"],
            Kind::LeftRight => &["Left", "Right"],
            _ => &[""],
        }
    }
    /// Inputs: the sound, and for some effects the key they listen to.
    pub fn ins(&self) -> &'static [&'static str] {
        match self {
            Kind::In => &[],
            Kind::Fx(f) if crate::plugins::caps(&f.plugin).takes_sidechain => &["", "Key"],
            _ => &[""],
        }
    }
    pub fn name(&self) -> &str {
        match self {
            Kind::In => "Input",
            Kind::Out => "Output",
            Kind::Fx(f) => &f.name,
            Kind::Bands { .. } => "Split bands",
            Kind::MidSide => "Split mid / side",
            Kind::LeftRight => "Split left / right",
        }
    }
}

#[derive(Clone)]
pub struct Node {
    pub id: u32,
    pub pos: (f32, f32),
    pub on: bool,
    pub mix: f32,
    pub kind: Kind,
}

impl Node {
    /// Samples it delays its sound by.
    fn late(&self) -> usize {
        match &self.kind {
            Kind::Fx(f) if self.on => f.plugin.lock().latency().min(MAX_DELAY),
            _ => 0,
        }
    }
}

/// (node, port)
pub type Port = (u32, u8);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wire {
    pub from: Port,
    pub to: Port,
    pub gain: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModKind {
    /// -1..1. `sync`: an index into the note lengths (0: `hz`).
    Lfo { shape: u8, hz: f32, sync: u8, phase: f32 },
    /// 0..1, opened by the track's notes, or by the input getting louder than `threshold` dB.
    Envelope { notes: bool, threshold: f32, attack: f32, decay: f32, sustain: f32, release: f32 },
    /// 0..1: how loud the input is.
    Follower { attack: f32, release: f32, gain: f32 },
}

impl ModKind {
    pub fn lfo() -> Self {
        ModKind::Lfo { shape: 0, hz: 1.0, sync: 0, phase: 0.0 }
    }
    pub fn envelope() -> Self {
        ModKind::Envelope { notes: true, threshold: -30.0, attack: 5.0, decay: 200.0, sustain: 0.0, release: 200.0 }
    }
    pub fn follower() -> Self {
        ModKind::Follower { attack: 5.0, release: 150.0, gain: 6.0 }
    }
    pub fn name(&self) -> &'static str {
        match self {
            ModKind::Lfo { .. } => "LFO",
            ModKind::Envelope { .. } => "Envelope",
            ModKind::Follower { .. } => "Follower",
        }
    }
    fn check(&mut self) {
        let c = |x: &mut f32, lo: f32, hi: f32| *x = if x.is_finite() { x.clamp(lo, hi) } else { lo };
        match self {
            ModKind::Lfo { shape, hz, sync, phase } => {
                *shape = (*shape).min(LFO_SHAPES.len() as u8 - 1);
                *sync = (*sync).min(SYNC_CHOICES.len() as u8 - 1);
                c(hz, 0.01, 50.0);
                c(phase, 0.0, 1.0);
            }
            ModKind::Envelope { threshold, attack, decay, sustain, release, .. } => {
                c(threshold, -80.0, 0.0);
                c(attack, 0.0, 10_000.0);
                c(decay, 1.0, 10_000.0);
                c(sustain, 0.0, 1.0);
                c(release, 1.0, 10_000.0);
            }
            ModKind::Follower { attack, release, gain } => {
                c(attack, 0.1, 2000.0);
                c(release, 1.0, 5000.0);
                c(gain, -24.0, 48.0);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Modulator {
    pub id: u32,
    #[serde(flatten)]
    pub kind: ModKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Macro(u8),
    Mod(u32),
}

/// A macro or modulator that moves one parameter of a node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub source: Source,
    pub node: u32,
    pub param: u32,
    /// How far, of the parameter's whole range; negative turns it the other way.
    pub amount: f32,
    /// Where the parameter of an outside plugin rests (0..1). Karvus's own remember it
    /// themselves.
    pub base: f32,
}

#[derive(Clone)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub wires: Vec<Wire>,
    pub mods: Vec<Modulator>,
    pub links: Vec<Link>,
    /// The macros' names ("": just the number).
    pub names: [String; MACROS],
    next: u32,
}

impl Default for Graph {
    fn default() -> Self {
        let node = |id, x, kind| Node { id, pos: (x, 90.0), on: true, mix: 1.0, kind };
        Self { nodes: vec![node(1, 20.0, Kind::In), node(2, 560.0, Kind::Out)], wires: vec![Wire { from: (1, 0), to: (2, 0), gain: 1.0 }], mods: Vec::new(), links: Vec::new(), names: Default::default(), next: 3 }
    }
}

/// Load an effect for a node. The caller says whether it may be loaded (`is_trusted`).
pub fn load_fx(r: &PluginRef, sr: f64) -> Result<Fx, String> {
    if r.format == Format::Builtin && r.sub_id.as_deref() == Some(ID) {
        return Err("an effect graph can't hold another one".into());
    }
    let mut p = crate::plugins::load(r, sr).map_err(|e| format!("{e:#}"))?;
    if p.is_instrument() {
        return Err(format!("{} is an instrument: a graph takes effects", r.name));
    }
    p.activate(sr, BLOCK).map_err(|e| format!("{e:#}"))?;
    Ok(Fx { r: r.clone(), name: p.name(), builtin: p.builtin_shared(), plugin: crate::plugins::share(p) })
}

impl Graph {
    pub fn node(&self, id: u32) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }
    pub fn node_mut(&mut self, id: u32) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }
    pub fn effects(&self) -> impl Iterator<Item = &Fx> {
        self.nodes.iter().filter_map(|n| match &n.kind {
            Kind::Fx(f) => Some(f),
            _ => None,
        })
    }
    fn id_of(&self, out: bool) -> u32 {
        self.nodes.iter().find(|n| if out { matches!(n.kind, Kind::Out) } else { matches!(n.kind, Kind::In) }).map_or(0, |n| n.id)
    }

    /// Add a node; with `insert`, in the middle of this wire.
    pub fn add(&mut self, kind: Kind, pos: (f32, f32), insert: Option<usize>) -> Result<u32, String> {
        if self.nodes.len() >= MAX_NODES {
            return Err(format!("a graph holds up to {MAX_NODES} nodes"));
        }
        let id = self.next;
        self.next += 1;
        let outs = kind.outs().len();
        self.nodes.push(Node { id, pos, on: true, mix: 1.0, kind });
        if let Some(w) = insert.filter(|i| *i < self.wires.len()).map(|i| self.wires.remove(i)) {
            self.wires.push(Wire { from: w.from, to: (id, 0), gain: w.gain });
            // (all parts of a split go on together, so the sound stays whole)
            for p in 0..outs {
                self.wires.push(Wire { from: (id, p as u8), to: w.to, gain: 1.0 });
            }
        }
        Ok(id)
    }

    /// Take a node out. With `join`, what went into it goes on to where it went.
    pub fn remove(&mut self, id: u32, join: bool) -> Result<(), String> {
        match self.node(id).map(|n| &n.kind) {
            None => return Err("no such node".into()),
            Some(Kind::In | Kind::Out) => return Err("the input and output stay".into()),
            _ => {}
        }
        let (into, from): (Vec<Wire>, Vec<Wire>) = (self.wires.iter().filter(|w| w.to == (id, 0)).cloned().collect(), self.wires.iter().filter(|w| w.from.0 == id).cloned().collect());
        self.nodes.retain(|n| n.id != id);
        self.wires.retain(|w| w.from.0 != id && w.to.0 != id);
        self.links.retain(|l| l.node != id);
        if join {
            for a in &into {
                for b in &from {
                    let _ = self.connect(a.from, b.to, a.gain * b.gain);
                }
            }
        }
        Ok(())
    }

    /// Whether sound from `a` reaches `b`.
    fn reaches(&self, a: u32, b: u32) -> bool {
        let mut seen = vec![a];
        let mut i = 0;
        while i < seen.len() {
            let at = seen[i];
            if at == b {
                return true;
            }
            for w in self.wires.iter().filter(|w| w.from.0 == at) {
                if !seen.contains(&w.to.0) {
                    seen.push(w.to.0);
                }
            }
            i += 1;
        }
        false
    }

    /// Join two ports (or set the level of the wire that already does).
    pub fn connect(&mut self, from: Port, to: Port, gain: f32) -> Result<(), String> {
        let gain = if gain.is_finite() { gain.clamp(-4.0, 4.0) } else { 1.0 };
        let (Some(a), Some(b)) = (self.node(from.0), self.node(to.0)) else { return Err("no such node".into()) };
        if from.1 as usize >= a.kind.outs().len() || to.1 as usize >= b.kind.ins().len() {
            return Err("no such port".into());
        }
        if self.reaches(to.0, from.0) {
            return Err("that would make a loop".into());
        }
        match self.wires.iter().position(|w| w.from == from && w.to == to) {
            Some(i) => self.wires[i].gain = gain,
            None if self.wires.len() >= MAX_WIRES => return Err("too many wires".into()),
            None => self.wires.push(Wire { from, to, gain }),
        }
        Ok(())
    }

    pub fn add_mod(&mut self, kind: ModKind) -> Result<u32, String> {
        if self.mods.len() >= MAX_MODS {
            return Err(format!("a graph holds up to {MAX_MODS} modulators"));
        }
        let id = self.next;
        self.next += 1;
        self.mods.push(Modulator { id, kind });
        self.mods.last_mut().unwrap().kind.check();
        Ok(id)
    }

    pub fn remove_mod(&mut self, id: u32) {
        self.mods.retain(|m| m.id != id);
        self.links.retain(|l| l.source != Source::Mod(id));
    }

    /// Set how far a source moves a parameter (0: not at all).
    pub fn link(&mut self, source: Source, node: u32, param: u32, amount: f32) -> Result<(), String> {
        let known = match source {
            Source::Macro(m) => (m as usize) < MACROS,
            Source::Mod(id) => self.mods.iter().any(|m| m.id == id),
        };
        if !known {
            return Err("no such macro or modulator".into());
        }
        let Some(Node { kind: Kind::Fx(f), .. }) = self.node(node) else { return Err("only effects have parameters to move".into()) };
        let f = f.clone();
        let amount = if amount.is_finite() { amount.clamp(-1.0, 1.0) } else { 0.0 };
        let at = self.links.iter().position(|l| l.source == source && l.node == node && l.param == param);
        match at {
            Some(i) if amount == 0.0 => {
                self.links.remove(i);
            }
            Some(i) => self.links[i].amount = amount,
            None if amount == 0.0 => {}
            None if self.links.len() >= MAX_LINKS => return Err("too many links".into()),
            None => {
                // (it may already be moved by something else: then that knows where it rests)
                let base = match self.base(node, param) {
                    Some(b) => b,
                    None => f.plugin.lock().param_info(param as usize).ok_or("no such parameter")?.value as f32,
                };
                self.links.push(Link { source, node, param, amount, base });
            }
        }
        Ok(())
    }

    /// Where a parameter that is moved by something rests.
    pub fn base(&self, node: u32, param: u32) -> Option<f32> {
        self.links.iter().find(|l| l.node == node && l.param == param).map(|l| l.base)
    }
    /// Turn a parameter of a node by hand (0..1).
    pub fn set_param(&mut self, node: u32, param: u32, value: f64) {
        let value = value.clamp(0.0, 1.0);
        self.links.iter_mut().filter(|l| l.node == node && l.param == param).for_each(|l| l.base = value as f32);
        if let Some(Node { kind: Kind::Fx(f), .. }) = self.node(node) {
            match &f.builtin {
                Some(sh) => sh.set_norm(param as usize, value),
                None => f.plugin.lock().set_param(param as usize, value),
            }
        }
    }

    /// Keep every value in its range and drop what points nowhere (files come from anyone).
    pub fn check(&mut self) {
        let fin = |x: f32, lo: f32, hi: f32, d: f32| if x.is_finite() { x.clamp(lo, hi) } else { d };
        for n in self.nodes.iter_mut() {
            n.mix = fin(n.mix, 0.0, 1.0, 1.0);
            n.pos = (fin(n.pos.0, -4000.0, 8000.0, 0.0), fin(n.pos.1, -4000.0, 8000.0, 0.0));
            if let Kind::Bands { low, high } = &mut n.kind {
                *low = fin(*low, 30.0, 2000.0, 200.0);
                *high = fin(*high, *low * 1.2, 16000.0, 2500.0);
            }
        }
        self.mods.iter_mut().for_each(|m| m.kind.check());
        for l in self.links.iter_mut() {
            l.amount = fin(l.amount, -1.0, 1.0, 0.0);
            l.base = fin(l.base, 0.0, 1.0, 0.0);
        }
        self.next = self.next.max(1 + self.nodes.iter().map(|n| n.id).chain(self.mods.iter().map(|m| m.id)).max().unwrap_or(0));
    }

    /// The nodes in an order where each comes after all that feed it.
    fn order(&self) -> Vec<usize> {
        let mut left: Vec<usize> = (0..self.nodes.len()).collect();
        let mut out = Vec::new();
        while !left.is_empty() {
            let ready = |i: &usize| !self.wires.iter().any(|w| w.to.0 == self.nodes[*i].id && left.iter().any(|k| self.nodes[*k].id == w.from.0));
            let Some(p) = left.iter().position(ready) else { break };
            out.push(left.remove(p));
        }
        out
    }

    /// Identifies this state of the graph (not its effects' own settings).
    pub fn hash(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        for n in &self.nodes {
            (n.id, n.pos.0.to_bits(), n.pos.1.to_bits(), n.on, n.mix.to_bits(), n.kind.name()).hash(h);
            match &n.kind {
                Kind::Bands { low, high } => (low.to_bits(), high.to_bits()).hash(h),
                Kind::Fx(f) => (Arc::as_ptr(&f.plugin) as *const () as usize).hash(h),
                _ => {}
            }
        }
        serde_json::to_vec(&(&self.wires, &self.mods, &self.links, &self.names)).unwrap_or_default().hash(h);
    }
}

// ------------------------------------------------------------------- starting points

/// Ready-made graphs of Karvus's own effects: name and what it does.
pub const STARTS: [(&str, &str); 4] = [
    ("Clean lows, wild highs", "Three bands: the lows stay mono and clean, the rest is distorted and widened"),
    ("Parallel crush", "The sound itself next to a distorted, squashed copy, with a knob for how much"),
    ("Note wah", "Every note opens a filter, with an echo of space behind it"),
    ("Side shimmer", "Chorus and reverb on the sides only: the middle stays dry"),
];

pub fn start(i: usize, sr: f64) -> Result<Graph, String> {
    let mut g = Graph::default();
    g.wires.clear();
    let (inp, out) = (g.id_of(false), g.id_of(true));
    if let Some(n) = g.node_mut(out) {
        n.pos.0 = 640.0;
    }
    // an effect with some of its parameters set (in their own units), and where they are
    let fx = |g: &mut Graph, id: &str, pos: (f32, f32), set: &[(&str, f32)]| -> Result<u32, String> {
        let d = super::find(id).ok_or("no such device")?;
        let f = load_fx(&super::plugin_ref(&d), sr)?;
        if let Some(sh) = &f.builtin {
            for (n, v) in set {
                sh.set(at(id, n)? as usize, *v);
            }
        }
        g.add(Kind::Fx(f), pos, None)
    };
    fn at(id: &str, param: &str) -> Result<u32, String> {
        super::find(id).and_then(|d| d.params.iter().position(|p| p.name == param)).map(|i| i as u32).ok_or_else(|| format!("{id} has no {param}"))
    }
    let (util, dist) = ("karvus.utility", "karvus.distortion");
    let mix = |g: &mut Graph, m: u8, name: &str, node: u32, id: &str, param: &str, amount: f32| -> Result<(), String> {
        g.names[m as usize] = name.into();
        g.link(Source::Macro(m), node, at(id, param)?, amount)
    };
    match i {
        0 => {
            let b = g.add(Kind::Bands { low: 160.0, high: 3000.0 }, (170.0, 90.0), None)?;
            let low = fx(&mut g, util, (330.0, 20.0), &[("Mono", 1.0)])?;
            let mid = fx(&mut g, dist, (330.0, 110.0), &[("Drive", 8.0)])?;
            let high = fx(&mut g, "karvus.chorus", (330.0, 200.0), &[("Mix", 30.0)])?;
            g.connect((inp, 0), (b, 0), 1.0)?;
            for (p, n) in [(0, low), (1, mid), (2, high)] {
                g.connect((b, p), (n, 0), 1.0)?;
                g.connect((n, 0), (out, 0), 1.0)?;
            }
            mix(&mut g, 0, "Dirt", mid, dist, "Drive", 0.5)?;
            mix(&mut g, 1, "Width", high, "karvus.chorus", "Mix", 0.6)?;
        }
        1 => {
            let d = fx(&mut g, dist, (200.0, 170.0), &[("Drive", 24.0)])?;
            let c = fx(&mut g, "karvus.ott", (350.0, 170.0), &[])?;
            let v = fx(&mut g, util, (500.0, 170.0), &[("Gain", -24.0)])?;
            g.connect((inp, 0), (out, 0), 1.0)?;
            for (a, b) in [(inp, d), (d, c), (c, v), (v, out)] {
                g.connect((a, 0), (b, 0), 1.0)?;
            }
            mix(&mut g, 0, "Crush", v, util, "Gain", 0.3)?;
            mix(&mut g, 1, "Dirt", d, dist, "Drive", 0.4)?;
        }
        2 => {
            let f = fx(&mut g, "karvus.filter", (200.0, 90.0), &[("Cutoff", 250.0), ("Resonance", 0.45)])?;
            let r = fx(&mut g, "karvus.reverb", (400.0, 190.0), &[("Mix", 100.0), ("Decay", 1.6)])?;
            let v = fx(&mut g, util, (520.0, 190.0), &[("Gain", -18.0)])?;
            g.connect((inp, 0), (f, 0), 1.0)?;
            g.connect((f, 0), (out, 0), 1.0)?;
            for (a, b) in [(f, r), (r, v), (v, out)] {
                g.connect((a, 0), (b, 0), 1.0)?;
            }
            let m = g.add_mod(ModKind::Envelope { notes: true, threshold: -30.0, attack: 6.0, decay: 260.0, sustain: 0.15, release: 200.0 })?;
            g.link(Source::Mod(m), f, at("karvus.filter", "Cutoff")?, 0.45)?;
            mix(&mut g, 0, "Cutoff", f, "karvus.filter", "Cutoff", 0.4)?;
            mix(&mut g, 1, "Space", v, util, "Gain", 0.25)?;
        }
        3 => {
            let s = g.add(Kind::MidSide, (170.0, 90.0), None)?;
            let c = fx(&mut g, "karvus.chorus", (320.0, 170.0), &[("Mix", 60.0)])?;
            let r = fx(&mut g, "karvus.reverb", (470.0, 170.0), &[("Mix", 35.0)])?;
            g.connect((inp, 0), (s, 0), 1.0)?;
            g.connect((s, 0), (out, 0), 1.0)?;
            g.connect((s, 1), (c, 0), 1.0)?;
            g.connect((c, 0), (r, 0), 1.0)?;
            g.connect((r, 0), (out, 0), 1.0)?;
            mix(&mut g, 0, "Shimmer", r, "karvus.reverb", "Mix", 0.6)?;
        }
        _ => return Err("no such starting point".into()),
    }
    Ok(g)
}

// ------------------------------------------------------------------------------ files

#[derive(Serialize, Deserialize)]
struct NodeFile {
    id: u32,
    pos: (f32, f32),
    on: bool,
    mix: f32,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fx: Option<ChainFx>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    split: Option<(f32, f32)>,
}

/// A graph as it is saved, with its effects' states.
#[derive(Serialize, Deserialize)]
pub struct GraphFile {
    nodes: Vec<NodeFile>,
    wires: Vec<Wire>,
    #[serde(default)]
    mods: Vec<Modulator>,
    #[serde(default)]
    links: Vec<Link>,
    #[serde(default)]
    names: Vec<String>,
}

impl GraphFile {
    /// Its effects, as the loader reads them.
    pub fn effects_mut(&mut self) -> impl Iterator<Item = &mut ChainFx> {
        self.nodes.iter_mut().filter_map(|n| n.fx.as_mut())
    }
}

impl Graph {
    pub fn save(&self) -> GraphFile {
        let nodes = self
            .nodes
            .iter()
            .map(|n| {
                let kind = match &n.kind {
                    Kind::In => "in",
                    Kind::Out => "out",
                    Kind::Fx(_) => "effect",
                    Kind::Bands { .. } => "bands",
                    Kind::MidSide => "mid_side",
                    Kind::LeftRight => "left_right",
                };
                let fx = match &n.kind {
                    Kind::Fx(f) => Some(ChainFx::from(&crate::daw::FxCopy::of_plugin(&f.r, &f.plugin))),
                    _ => None,
                };
                let split = match n.kind {
                    Kind::Bands { low, high } => Some((low, high)),
                    _ => None,
                };
                NodeFile { id: n.id, pos: n.pos, on: n.on, mix: n.mix, kind: kind.into(), fx, split }
            })
            .collect();
        GraphFile { nodes, wires: self.wires.clone(), mods: self.mods.clone(), links: self.links.clone(), names: self.names.to_vec() }
    }

    /// Read a saved graph. Effects that aren't installed here (or that the file has no
    /// business naming) become plain through-ways.
    pub fn load(f: GraphFile, sr: f64) -> Graph {
        Self::load_over(f, sr, None)
    }

    /// `load`, keeping the effects of `old` that are in the file too (they play on, with the
    /// settings of the file).
    pub fn load_over(f: GraphFile, sr: f64, old: Option<&Graph>) -> Graph {
        let mut g = Graph { nodes: Vec::new(), wires: Vec::new(), mods: Vec::new(), links: Vec::new(), names: Default::default(), next: 1 };
        let mut lost = Vec::new();
        for n in f.nodes.into_iter().take(MAX_NODES) {
            if g.node(n.id).is_some() || n.id > u32::MAX / 2 {
                continue;
            }
            let kind = match n.kind.as_str() {
                "in" if g.id_of(false) == 0 => Kind::In,
                "out" if g.id_of(true) == 0 => Kind::Out,
                "bands" => {
                    let (low, high) = n.split.unwrap_or((200.0, 2500.0));
                    Kind::Bands { low, high }
                }
                "mid_side" => Kind::MidSide,
                "left_right" => Kind::LeftRight,
                "effect" => {
                    let Some(c) = &n.fx else { continue };
                    let had = old.and_then(|g| g.node(n.id)).and_then(|o| match &o.kind {
                        Kind::Fx(f) if (f.r.format, &f.r.sub_id, &f.r.path) == (c.plugin.format, &c.plugin.sub_id, &c.plugin.path) => Some(f),
                        _ => None,
                    });
                    if let Some(f) = had {
                        if ChainFx::from(&crate::daw::FxCopy::of_plugin(&f.r, &f.plugin)).state != c.state {
                            c.copy().restore(&f.plugin);
                        }
                        g.nodes.push(Node { id: n.id, pos: n.pos, on: n.on, mix: n.mix, kind: Kind::Fx(f.clone()) });
                        continue;
                    }
                    let fx = if crate::plugins::is_trusted(&c.plugin) { load_fx(&c.plugin, sr) } else { Err("not an installed plugin".into()) };
                    match fx {
                        Ok(fx) => {
                            c.copy().restore(&fx.plugin);
                            Kind::Fx(fx)
                        }
                        Err(e) => {
                            crate::log::say!("graph", "{}: {e}", c.plugin.name);
                            lost.push(n.id);
                            Kind::MidSide
                        }
                    }
                }
                _ => continue,
            };
            g.nodes.push(Node { id: n.id, pos: n.pos, on: n.on, mix: n.mix, kind });
        }
        let d = Graph::default();
        for (out, n) in [(false, &d.nodes[0]), (true, &d.nodes[1])] {
            if g.id_of(out) == 0 {
                let id = g.nodes.iter().map(|n| n.id).max().unwrap_or(0) + 1;
                g.nodes.push(Node { id, ..n.clone() });
            }
        }
        g.check();
        for w in f.wires.into_iter().take(MAX_WIRES) {
            let _ = g.connect(w.from, w.to, w.gain);
        }
        for id in lost {
            let _ = g.remove(id, true);
        }
        for mut m in f.mods.into_iter().take(MAX_MODS) {
            if !g.mods.iter().any(|x| x.id == m.id) && m.id <= u32::MAX / 2 {
                m.kind.check();
                g.mods.push(m);
            }
        }
        g.links = f.links;
        g.links.truncate(MAX_LINKS);
        let (mods, nodes) = (&g.mods, &g.nodes);
        g.links.retain(|l| {
            let source = match l.source {
                Source::Macro(m) => (m as usize) < MACROS,
                Source::Mod(id) => mods.iter().any(|m| m.id == id),
            };
            source && nodes.iter().any(|n| n.id == l.node && matches!(&n.kind, Kind::Fx(f) if (l.param as usize) < f.plugin.lock().param_count()))
        });
        for (a, b) in g.names.iter_mut().zip(f.names) {
            *a = b.chars().take(40).collect();
        }
        g.check();
        g
    }
}

// ------------------------------------------------------------------------------ the plan

struct Feed {
    from: Port,
    buf: usize,
    gain: f32,
    now: f32,
    /// Evens this branch out with the slowest one.
    delay: Option<[Delay; 2]>,
    late: usize,
}

struct Step {
    id: u32,
    kind: Kind,
    on: bool,
    mix: f32,
    feeds: Vec<Feed>,
    keys: Vec<Feed>,
    /// Its first output buffer.
    out: usize,
    dry: Option<[Delay; 2]>,
    late: usize,
    split: Option<Box<[ThreeBands; 2]>>,
}

/// One parameter and all that moves it.
struct Drive {
    step: usize,
    node: u32,
    param: usize,
    base: f32,
    by: Vec<(usize, f32)>,
    last: f64,
}

#[derive(Clone, Copy, Default)]
struct ModState {
    phase: f64,
    level: f32,
    /// Going up (attack) or down (decay).
    up: bool,
    open: bool,
}

pub struct Plan {
    steps: Vec<Step>,
    bufs: Vec<[Vec<f32>; 2]>,
    drives: Vec<Drive>,
    mods: Vec<(Modulator, ModState)>,
    /// The values of the macros, then the modulators.
    values: Vec<f32>,
    tmp: [Vec<f32>; 2],
    key: [Vec<f32>; 2],
    wet: [Vec<f32>; 2],
}

fn delay(n: usize) -> Option<[Delay; 2]> {
    (n > 0).then(|| {
        let mut d = [Delay::default(), Delay::default()];
        d.iter_mut().for_each(|d| d.resize(n));
        d
    })
}

impl Graph {
    /// How late the output is, in samples.
    pub fn latency(&self) -> usize {
        let mut late: std::collections::HashMap<u32, usize> = Default::default();
        for i in self.order() {
            let n = &self.nodes[i];
            let at = self.wires.iter().filter(|w| w.to.0 == n.id).filter_map(|w| late.get(&w.from.0)).max().copied().unwrap_or(0);
            late.insert(n.id, at + n.late());
        }
        late.get(&self.id_of(true)).copied().unwrap_or(0)
    }

    pub fn plan(&self, sr: f32) -> Plan {
        let order = self.order();
        let empty = || [vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]];
        let mut bufs = Vec::new();
        let mut first = std::collections::HashMap::new();
        // when the sound leaves each node, in samples late
        let mut late: std::collections::HashMap<u32, usize> = Default::default();
        let mut steps: Vec<Step> = Vec::new();
        for i in order {
            let n = &self.nodes[i];
            let into: Vec<&Wire> = self.wires.iter().filter(|w| w.to.0 == n.id && first.contains_key(&w.from.0)).collect();
            let at = into.iter().map(|w| late[&w.from.0]).max().unwrap_or(0);
            let feed = |port: u8| -> Vec<Feed> {
                into.iter()
                    .filter(|w| w.to.1 == port)
                    .map(|w| {
                        let d = (at - late[&w.from.0]).min(MAX_DELAY);
                        Feed { from: w.from, buf: first[&w.from.0] + w.from.1 as usize, gain: w.gain, now: w.gain, delay: delay(d), late: d }
                    })
                    .collect()
            };
            let (feeds, keys) = (feed(0), feed(1));
            let own = n.late();
            let split = match n.kind {
                Kind::Bands { low, high } => {
                    let mut b: Box<[ThreeBands; 2]> = Default::default();
                    b.iter_mut().for_each(|b| b.set(low, high, sr));
                    Some(b)
                }
                _ => None,
            };
            first.insert(n.id, bufs.len());
            late.insert(n.id, at + own);
            steps.push(Step { id: n.id, kind: n.kind.clone(), on: n.on, mix: n.mix, feeds, keys, out: bufs.len(), dry: if n.mix < 1.0 { delay(own) } else { None }, late: own, split });
            for _ in 0..n.kind.outs().len().max(1) {
                bufs.push(empty());
            }
        }
        // own devices rest where nothing moves them (any more)
        for n in &self.nodes {
            let Kind::Fx(Fx { builtin: Some(sh), .. }) = &n.kind else { continue };
            for i in (0..sh.desc.params.len()).filter(|i| self.base(n.id, *i as u32).is_none()) {
                sh.set_offset(i, 0.0);
            }
        }
        let mut drives: Vec<Drive> = Vec::new();
        for l in &self.links {
            let src = match l.source {
                Source::Macro(m) => m as usize,
                Source::Mod(id) => match self.mods.iter().position(|m| m.id == id) {
                    Some(i) => MACROS + i,
                    None => continue,
                },
            };
            let Some(step) = steps.iter().position(|s| s.id == l.node) else { continue };
            match drives.iter_mut().find(|d| d.node == l.node && d.param == l.param as usize) {
                Some(d) => d.by.push((src, l.amount)),
                None => drives.push(Drive { step, node: l.node, param: l.param as usize, base: l.base, by: vec![(src, l.amount)], last: f64::NAN }),
            }
        }
        Plan { steps, bufs, drives, mods: self.mods.iter().map(|m| (m.clone(), ModState::default())).collect(), values: vec![0.0; MACROS + self.mods.len()], tmp: empty(), key: empty(), wet: empty() }
    }
}

impl Step {
    /// Move one of its effect's parameters: `to` is where it should be, `base` where it rests.
    fn move_param(&self, param: usize, to: f64, base: f32) {
        let Kind::Fx(f) = &self.kind else { return };
        match &f.builtin {
            Some(sh) => sh.set_offset(param, (to - sh.norm(param)) as f32),
            None => f.plugin.lock().set_param(param, if to.is_nan() { base as f64 } else { to }),
        }
    }
}

impl Plan {
    /// Take over what runs in the plan before this one, so an edit isn't heard as a click.
    fn adopt(&mut self, old: &mut Plan) {
        for d in &old.drives {
            if !self.drives.iter().any(|x| x.node == d.node && x.param == d.param) {
                let s = &old.steps[d.step];
                match &s.kind {
                    Kind::Fx(Fx { builtin: Some(sh), .. }) => sh.set_offset(d.param, 0.0),
                    _ => s.move_param(d.param, d.base as f64, d.base),
                }
            }
        }
        for s in self.steps.iter_mut() {
            let Some(o) = old.steps.iter_mut().find(|o| o.id == s.id) else { continue };
            for (new, old) in [(&mut s.feeds, &mut o.feeds), (&mut s.keys, &mut o.keys)] {
                for f in new.iter_mut() {
                    match old.iter_mut().find(|x| x.from == f.from) {
                        Some(x) => {
                            f.now = x.now;
                            if f.late == x.late {
                                std::mem::swap(&mut f.delay, &mut x.delay);
                            }
                        }
                        None => f.now = 0.0,
                    }
                }
            }
            if s.late == o.late && s.dry.is_some() && o.dry.is_some() {
                std::mem::swap(&mut s.dry, &mut o.dry);
            }
            if let (Some(a), Some(b)) = (&mut s.split, &o.split) {
                a.iter_mut().zip(b.iter()).for_each(|(a, b)| a.keep(b));
            }
        }
        for (m, st) in self.mods.iter_mut() {
            if let Some((_, o)) = old.mods.iter().find(|(o, _)| o.id == m.id) {
                *st = *o;
            }
        }
    }

    /// Where the modulators are after another `n` samples from `pos`.
    fn modulate(&mut self, cx: &Cx, pos: usize, n: usize, level: f32, notes: (bool, bool)) {
        for i in 0..MACROS {
            self.values[i] = cx.p[i] / 100.0;
        }
        let ms = n as f32 / cx.sr * 1000.0;
        let t = cx.transport;
        for (i, (m, st)) in self.mods.iter_mut().enumerate() {
            let v = match &m.kind {
                ModKind::Lfo { shape, hz, sync, phase } => {
                    let len = sync_beats(*sync as usize, t.beats_per_bar);
                    if t.playing {
                        // from the song's position, so every render moves the same way
                        st.phase = if len > 0.0 { crate::dsp::rt::beat_at(t, pos, cx.sr) / len } else { (t.sample_pos + pos as u64) as f64 / cx.sr as f64 * *hz as f64 };
                    } else {
                        let rate = if len > 0.0 { t.bpm / 60.0 / len } else { *hz as f64 };
                        st.phase = (st.phase + rate * n as f64 / cx.sr as f64) % 1.0e6;
                    }
                    let p = st.phase + *phase as f64;
                    let mut h = (p.floor() as i64 as u64 ^ ((m.id as u64) << 40)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    h = (h ^ (h >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    let rnd = ((h ^ (h >> 32)) >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
                    lfo_shape(*shape as usize, (p - p.floor()) as f32, rnd)
                }
                ModKind::Envelope { notes: by_notes, threshold, attack, decay, sustain, release } => {
                    let (hit, held) = if *by_notes {
                        notes
                    } else {
                        // (it closes 3 dB lower than it opens, so it doesn't flutter)
                        let on = gain_to_db(level) > threshold - if st.open { 3.0 } else { 0.0 };
                        (on && !st.open, on)
                    };
                    if hit {
                        st.up = true;
                    }
                    st.open = held;
                    if !held && !hit {
                        st.up = false;
                    }
                    if st.up {
                        st.level += ms / attack.max(0.01);
                        if st.level >= 1.0 {
                            (st.level, st.up) = (1.0, false);
                        }
                    } else {
                        let (to, time) = if held { (*sustain, *decay) } else { (0.0, *release) };
                        st.level = to + (st.level - to) * (-3.0 * ms / time).exp();
                    }
                    st.level
                }
                ModKind::Follower { attack, release, gain } => {
                    let x = (level * db_to_gain(*gain)).min(1.0);
                    let time = if x > st.level { *attack } else { *release };
                    st.level = x + (st.level - x) * (-ms / time).exp();
                    st.level
                }
            };
            self.values[MACROS + i] = v;
            cx.shared.set_meter(M_MODS + i, v);
        }
        for d in self.drives.iter_mut() {
            let s = &self.steps[d.step];
            let base = match &s.kind {
                Kind::Fx(Fx { builtin: Some(sh), .. }) => sh.norm(d.param),
                _ => d.base as f64,
            };
            let to = (base + d.by.iter().map(|(i, a)| self.values[*i] as f64 * *a as f64).sum::<f64>()).clamp(0.0, 1.0);
            // (NaN at first, which differs from everything; own devices compare for free)
            if d.last.is_nan() || (to - d.last).abs() > 1e-5 || matches!(&s.kind, Kind::Fx(f) if f.builtin.is_some()) {
                s.move_param(d.param, to, d.base);
                d.last = to;
            }
        }
    }

    /// Run `n` samples from `pos` of the block.
    fn run(&mut self, cx: &Cx, input: [&[f32]; 2], pos: usize, n: usize, notes: &[MidiEvent]) {
        let Plan { steps, bufs, tmp, key, wet, .. } = self;
        for s in steps.iter_mut() {
            for (feeds, sum) in [(&mut s.feeds, &mut *tmp), (&mut s.keys, &mut *key)] {
                sum[0][..n].fill(0.0);
                sum[1][..n].fill(0.0);
                for f in feeds.iter_mut() {
                    let step = (f.gain - f.now) / n as f32;
                    for c in 0..2 {
                        let from = &bufs[f.buf][c];
                        let mut g = f.now;
                        match &mut f.delay {
                            Some(d) => {
                                for i in 0..n {
                                    g += step;
                                    sum[c][i] += d[c].push(from[i]) * g;
                                }
                            }
                            None => {
                                for i in 0..n {
                                    g += step;
                                    sum[c][i] += from[i] * g;
                                }
                            }
                        }
                    }
                    f.now = f.gain;
                }
            }
            match &s.kind {
                Kind::In => {
                    for c in 0..2 {
                        bufs[s.out][c][..n].copy_from_slice(&input[c][pos..pos + n]);
                    }
                }
                Kind::Fx(f) if s.on => {
                    let [wl, wr] = &mut *wet;
                    {
                        let mut g = f.plugin.lock();
                        let t = cx.transport;
                        g.set_transport(&crate::plugins::Transport { beat: if t.playing { crate::dsp::rt::beat_at(t, pos, cx.sr) } else { t.beat }, sample_pos: t.sample_pos + if t.playing { pos as u64 } else { 0 }, ..*t });
                        g.set_sidechain(if s.keys.is_empty() { None } else { Some([&key[0][..n], &key[1][..n]]) });
                        g.process_block([&tmp[0][..n], &tmp[1][..n]], [&mut wl[..n], &mut wr[..n]], if f.builtin.as_ref().is_some_and(|b| super::takes_notes(b.desc.id)) { notes } else { &[] });
                    }
                    let m = s.mix;
                    for c in 0..2 {
                        let out = &mut bufs[s.out][c];
                        for i in 0..n {
                            let w = if wet[c][i].is_finite() { wet[c][i] } else { 0.0 };
                            out[i] = if m >= 1.0 {
                                w
                            } else {
                                let dry = match &mut s.dry {
                                    Some(d) => d[c].push(tmp[c][i]),
                                    None => tmp[c][i],
                                };
                                dry * (1.0 - m) + w * m
                            };
                        }
                    }
                }
                Kind::Bands { .. } => {
                    if let Some(split) = &mut s.split {
                        for c in 0..2 {
                            for i in 0..n {
                                let b = split[c].next(tmp[c][i]);
                                for (k, v) in b.into_iter().enumerate() {
                                    bufs[s.out + k][c][i] = v;
                                }
                            }
                        }
                    }
                }
                Kind::MidSide => {
                    for i in 0..n {
                        let (l, r) = (tmp[0][i], tmp[1][i]);
                        let (m, d) = (0.5 * (l + r), 0.5 * (l - r));
                        (bufs[s.out][0][i], bufs[s.out][1][i]) = (m, m);
                        (bufs[s.out + 1][0][i], bufs[s.out + 1][1][i]) = (d, -d);
                    }
                }
                Kind::LeftRight => {
                    for i in 0..n {
                        (bufs[s.out][0][i], bufs[s.out][1][i]) = (tmp[0][i], 0.0);
                        (bufs[s.out + 1][0][i], bufs[s.out + 1][1][i]) = (0.0, tmp[1][i]);
                    }
                }
                Kind::Out | Kind::Fx(_) => {
                    for c in 0..2 {
                        bufs[s.out][c][..n].copy_from_slice(&tmp[c][..n]);
                    }
                }
            }
        }
    }
}

/// The audio thread's side.
#[derive(Default)]
struct Runner {
    plan: Option<Box<Plan>>,
    held: Vec<bool>,
    /// The notes of one step, for effects that follow them.
    notes: Vec<MidiEvent>,
    out: f32,
}

/// Notes passed on in one step (`STEP` or a block).
const MAX_NOTES: usize = 512;

/// A graph's plan, as mail for its `Runner`.
pub fn mail(g: &Graph, sr: f32) -> Box<dyn Any + Send> {
    Box::new(Some(Box::new(g.plan(sr))))
}

impl Dsp for Runner {
    fn reset(&mut self, _sr: f32) {
        *self = Self { plan: None, held: vec![false; 128], notes: Vec::with_capacity(MAX_NOTES), out: 1.0 };
    }

    fn take(&mut self, mail: &mut Option<Box<dyn Any + Send>>) {
        if let Some(m) = mail.as_mut().and_then(|m| m.downcast_mut::<Option<Box<Plan>>>()) {
            std::mem::swap(&mut self.plan, m);
            if let (Some(new), Some(old)) = (&mut self.plan, m) {
                new.adopt(old);
            }
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let [ol, or] = output;
        let total = ol.len();
        let Some(plan) = &mut self.plan else {
            ol.copy_from_slice(&input[0][..total]);
            or.copy_from_slice(&input[1][..total]);
            return;
        };
        let to = db_to_gain(cx.p[OUTPUT]);
        let step = if plan.drives.is_empty() && plan.mods.is_empty() { BLOCK } else { STEP };
        let last = plan.steps.iter().find(|s| matches!(s.kind, Kind::Out)).map(|s| s.out);
        let mut pos = 0;
        while pos < total {
            let n = step.min(total - pos);
            let mut hit = false;
            for e in events.iter().filter(|e| (e.offset as usize) >= pos && (e.offset as usize) < pos + n) {
                if e.is_note_on() {
                    self.held[(e.d1 & 127) as usize] = true;
                    hit = true;
                } else if e.is_note_off() {
                    self.held[(e.d1 & 127) as usize] = false;
                }
            }
            if step == STEP {
                let level = peak(&input[0][pos..pos + n]).max(peak(&input[1][pos..pos + n]));
                let held = self.held.iter().any(|h| *h);
                plan.modulate(cx, pos, n, level, (hit, held));
            }
            // (those that follow notes hear them too)
            self.notes.clear();
            self.notes.extend(events.iter().filter(|e| (pos..pos + n).contains(&(e.offset as usize))).take(MAX_NOTES).map(|e| MidiEvent { offset: e.offset - pos as u32, ..*e }));
            plan.run(cx, input, pos, n, &self.notes);
            let g = (to - self.out) / n as f32;
            for i in 0..n {
                self.out += g;
                let (l, r) = last.map_or((0.0, 0.0), |b| (plan.bufs[b][0][i], plan.bufs[b][1][i]));
                ol[pos + i] = l * self.out;
                or[pos + i] = r * self.out;
            }
            self.out = to;
            pos += n;
        }
    }
}

impl ThreeBands {
    /// Go on from the state of `o` with these frequencies.
    fn keep(&mut self, o: &ThreeBands) {
        let split = |a: &mut Split, b: &Split| a.keep(b);
        split(&mut self.a, &o.a);
        split(&mut self.b, &o.b);
        let c = self.same.c;
        self.same = o.same;
        self.same.c = c;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{rms, sine, tone_level};
    use super::*;
    use crate::audio::AudioBuf;
    use crate::plugins::Plugin;

    fn device() -> (Box<dyn Plugin>, Arc<Shared>) {
        let p = super::super::create(ID, 48000.0).unwrap();
        let sh = p.builtin_shared().unwrap();
        (p, sh)
    }
    fn fx(id: &str) -> Kind {
        Kind::Fx(load_fx(&super::super::plugin_ref(&super::super::find(id).unwrap()), 48000.0).unwrap())
    }
    fn set(g: &Graph, node: u32, name: &str, v: f32) {
        let Kind::Fx(f) = &g.node(node).unwrap().kind else { panic!() };
        let sh = f.builtin.as_ref().unwrap();
        sh.set(sh.desc.params.iter().position(|p| p.name == name).unwrap(), v);
    }
    fn index(id: &str, name: &str) -> u32 {
        super::super::find(id).unwrap().params.iter().position(|p| p.name == name).unwrap() as u32
    }

    #[test]
    fn splits_add_up_and_branches_mix() {
        let x = sine(1000.0, 0.5, 0.5, 48000);
        let (mut p, sh) = device();
        assert_eq!(p.process(&x, 0.0).unwrap().channels[0][1000..], x.channels[0][1000..], "a new graph lets the sound through");
        // any split joined again is the whole sound
        for kind in [Kind::MidSide, Kind::LeftRight, Kind::Bands { low: 300.0, high: 3000.0 }] {
            let mut g = Graph::default();
            g.add(kind, (0.0, 0.0), Some(0)).unwrap();
            assert!(g.wires.len() > 2);
            sh.set_graph(g).unwrap();
            let y = p.process(&x, 0.0).unwrap();
            assert!((tone_level(&y.channels[0], 1000.0, 48000) - 0.5).abs() < 0.01);
        }
        // two branches: one as it is, one 6 dB down and upside down
        let mut g = Graph::default();
        let a = g.add(fx("karvus.utility"), (0.0, 0.0), None).unwrap();
        g.connect((1, 0), (a, 0), 1.0).unwrap();
        g.connect((a, 0), (2, 0), -0.5).unwrap();
        sh.set_graph(g.clone()).unwrap();
        let y = p.process(&x, 0.0).unwrap();
        assert!((rms(&y.channels[0][4800..]) / rms(&x.channels[0][4800..]) - 0.5).abs() < 0.01);
        assert!(g.connect((a, 0), (1, 0), 1.0).is_err() && g.connect((a, 0), (a, 0), 1.0).is_err());
        let b = g.add(fx("karvus.utility"), (0.0, 0.0), None).unwrap();
        g.connect((a, 0), (b, 0), 1.0).unwrap();
        assert!(g.connect((b, 0), (a, 0), 1.0).is_err(), "no loops");
        // taking a node out joins its ends
        g.remove(a, true).unwrap();
        assert!(g.wires.iter().any(|w| w.from == (1, 0) && w.to == (b, 0)));
    }

    /// A branch with a plugin that looks ahead stays in time with one that doesn't.
    #[test]
    fn branches_stay_in_time() {
        let (mut p, sh) = device();
        let mut g = Graph::default();
        let a = g.add(fx("karvus.limiter"), (0.0, 0.0), None).unwrap();
        g.connect((1, 0), (a, 0), 1.0).unwrap();
        g.connect((a, 0), (2, 0), 1.0).unwrap();
        sh.set_graph(g.clone()).unwrap();
        let late = p.latency();
        assert!(late > 0, "the limiter looks ahead");
        let mut x = AudioBuf::new(2, 9600, 48000);
        x.channels[0][5000] = 0.2;
        let y = p.process(&x, 0.0).unwrap();
        assert!((y.channels[0][5000] - 0.4).abs() < 0.02, "both on time: {}", y.channels[0][5000]);
        // half the effect alone is in time with itself too
        g.wires.retain(|w| !(w.from.0 == 1 && w.to.0 == 2));
        g.node_mut(a).unwrap().mix = 0.5;
        sh.set_graph(g).unwrap();
        assert!((p.process(&x, 0.0).unwrap().channels[0][5000] - 0.2).abs() < 0.02);
    }

    /// An effect that follows notes gets those the graph is given, in small steps too.
    #[test]
    fn notes_go_on_to_effects() {
        let x = crate::dsp::rt::track::tests::voice(48_000.0, 48_000, |_| 220.0);
        let x = AudioBuf::from_channels(vec![x.clone(), x], 48_000);
        for modulated in [false, true] {
            let (mut p, sh) = device();
            let mut g = Graph::default();
            let a = g.add(fx("karvus.autotune"), (0.0, 0.0), Some(0)).unwrap();
            set(&g, a, "Follow", 1.0);
            set(&g, a, "Speed", 0.0);
            if modulated {
                g.link(Source::Macro(0), a, index("karvus.autotune", "Formant"), 0.0).unwrap();
            }
            sh.set_graph(g).unwrap();
            let y = p.process_with_events(&x, 0.0, &[(100, crate::plugins::MidiEvent::note_on(0, 60, 100))]).unwrap();
            let hz = crate::dsp::pitch_detect::detect_hz(&y.channels[0][24_000..], 48_000, &Default::default(), crate::dsp::pitch_detect::Summary::Median).unwrap();
            assert!((hz / 261.63).log2().abs() * 1200.0 < 15.0, "{hz}");
        }
    }

    #[test]
    fn macros_and_modulators_move_parameters() {
        let (mut p, sh) = device();
        let mut g = Graph::default();
        let (a, b) = (g.add(fx("karvus.utility"), (0.0, 0.0), Some(0)).unwrap(), g.add(fx("karvus.utility"), (0.0, 0.0), None).unwrap());
        g.connect((1, 0), (b, 0), 1.0).unwrap();
        g.connect((b, 0), (2, 0), 1.0).unwrap();
        let gain = index("karvus.utility", "Gain");
        // one macro turns one branch up and the other down
        g.link(Source::Macro(0), a, gain, 0.1).unwrap();
        g.link(Source::Macro(0), b, gain, -1.0).unwrap();
        sh.set_graph(g.clone()).unwrap();
        let x = sine(500.0, 0.5, 0.1, 48000);
        let level = |p: &mut Box<dyn Plugin>, x: &AudioBuf| rms(&p.process(x, 0.0).unwrap().channels[0][12000..]) / rms(&x.channels[0][12000..]);
        assert!((level(&mut p, &x) - 2.0).abs() < 0.02);
        sh.set(0, 100.0);
        let d = &super::super::utility::DESC.params[gain as usize];
        let want = db_to_gain(super::super::from_norm(d, super::super::to_norm(d, 0.0) + 0.1)) + db_to_gain(super::super::from_norm(d, 0.0));
        let got = level(&mut p, &x);
        assert!((got / want - 1.0).abs() < 0.03, "{got} {want}");
        // the knobs themselves haven't moved, and come back without the links
        for f in g.effects() {
            assert_eq!(f.builtin.as_ref().unwrap().get(gain as usize), 0.0);
        }
        g.links.clear();
        sh.set_graph(g.clone()).unwrap();
        assert!((level(&mut p, &x) - 2.0).abs() < 0.02);
        // an envelope opened by notes
        g.remove(b, false).unwrap();
        set(&g, a, "Gain", -60.0);
        let e = g.add_mod(ModKind::Envelope { notes: true, threshold: 0.0, attack: 1.0, decay: 10.0, sustain: 1.0, release: 10.0 }).unwrap();
        g.link(Source::Mod(e), a, gain, 1.0).unwrap();
        sh.set_graph(g.clone()).unwrap();
        let note = |at: usize, on: bool| (at, MidiEvent { offset: 0, status: if on { 0x90 } else { 0x80 }, d1: 60, d2: 100, tuning: 0 });
        let y = p.process_with_events(&x, 0.0, &[note(8000, true), note(16000, false)]).unwrap();
        let r = |a: usize, b: usize| rms(&y.channels[0][a..b]);
        assert!(r(10000, 16000) > 50.0 * r(2000, 7000) && r(10000, 16000) > 50.0 * r(20000, 23000));
        // a follower and an LFO do something as well
        for k in [ModKind::Follower { attack: 5.0, release: 150.0, gain: 20.0 }, ModKind::Lfo { shape: 4, hz: 4.0, sync: 0, phase: 0.0 }] {
            g.mods[0].kind = k;
            sh.set_graph(g.clone()).unwrap();
            let y = p.process(&x, 0.0).unwrap();
            assert!(rms(&y.channels[0][8000..]) > 0.005);
        }
    }

    #[test]
    fn saved_whole_and_safe_to_read() {
        let (mut p, sh) = device();
        let mut g = Graph::default();
        let a = g.add(fx("karvus.utility"), (300.0, 40.0), Some(0)).unwrap();
        set(&g, a, "Gain", -12.0);
        let l = g.add_mod(ModKind::lfo()).unwrap();
        g.link(Source::Mod(l), a, 1, 0.25).unwrap();
        g.link(Source::Macro(3), a, 0, -0.5).unwrap();
        g.names[3] = "Duck".into();
        sh.set_graph(g).unwrap();
        let state = p.save_state().unwrap();
        let (mut q, sq) = device();
        assert!(q.load_state(&state));
        let g = sq.graph().unwrap();
        assert_eq!((g.nodes.len(), g.wires.len(), g.links.len(), g.names[3].as_str()), (3, 2, 2, "Duck"));
        assert_eq!(g.effects().next().unwrap().builtin.as_ref().unwrap().get(0), -12.0);
        assert_eq!(q.save_state().unwrap(), state);
        // files from strangers: loops, plugins that aren't installed, ids twice, no ends
        let text = String::from_utf8(state).unwrap();
        for (from, to) in [("\"to\":[2,0]", "\"to\":[3,0]"), ("\"format\":\"Builtin\"", "\"format\":\"Vst2\""), ("\"id\":2", "\"id\":1"), ("\"kind\":\"out\"", "\"kind\":\"what\""), ("\"param\":1", "\"param\":99999"), ("karvus.utility", ID)] {
            assert!(text.contains(from), "{from}");
            let (mut q, sq) = device();
            q.load_state(text.replace(from, to).as_bytes());
            let g = sq.graph().unwrap();
            assert_eq!(g.order().len(), g.nodes.len(), "{to}");
            q.process(&sine(100.0, 0.05, 0.1, 48000), 0.0).unwrap();
        }
    }

    /// Every starting point can be made, is whole, and lets sound through.
    #[test]
    fn starting_points_sound() {
        for (i, (name, _)) in STARTS.iter().enumerate() {
            let g = start(i, 48000.0).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(g.order().len(), g.nodes.len(), "{name}");
            for n in g.nodes.iter().filter(|n| !matches!(n.kind, Kind::Out)) {
                assert!(g.reaches(n.id, g.id_of(true)), "{name}: {} goes nowhere", n.kind.name());
            }
            for w in &g.wires {
                assert!((w.from.1 as usize) < g.node(w.from.0).unwrap().kind.outs().len(), "{name}");
            }
            let (mut p, sh) = device();
            sh.set_graph(g).unwrap();
            let l = rms(&p.process(&sine(200.0, 0.4, 0.5, 48000), 0.0).unwrap().channels[0][8000..]);
            assert!((0.01..1.5).contains(&l), "{name}: {l}");
        }
    }

    /// How much of one core they take, playing and silent. `--ignored --nocapture graph_speed`
    #[test]
    #[ignore]
    fn graph_speed() {
        let loud = AudioBuf::from_channels(vec![sine(200.0, 8.0, 0.4, 48000).channels[0].clone(); 2], 48000);
        let silent = AudioBuf::from_channels(vec![vec![0.0; loud.len()]; 2], 48000);
        let time = |name: &str, p: &mut dyn Plugin| {
            for (what, x) in [("playing", &loud), ("silent", &silent)] {
                let t = std::time::Instant::now();
                p.process(x, 0.0).unwrap();
                println!("{name}, {what}: {:.2}% of a core", t.elapsed().as_secs_f64() / x.duration_secs() * 100.0);
            }
        };
        for id in ["karvus.utility", "karvus.amp", "karvus.ott", "karvus.reverb"] {
            time(id, &mut *super::super::create(id, 48000.0).unwrap());
        }
        for (i, (name, _)) in STARTS.iter().enumerate() {
            let (mut p, sh) = device();
            sh.set_graph(start(i, 48000.0).unwrap()).unwrap();
            time(name, &mut *p);
        }
    }
}
