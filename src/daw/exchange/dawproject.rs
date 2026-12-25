//! DAWproject import. The format is described by its schema (https://github.com/bitwig/dawproject);
//! the mapping follows DawVert's plugins/input/r_dawproject.py (SPDX-FileCopyrightText: 2024
//! SatyrDiamond, GPL-3.0-or-later).
//!
//! Times are numbers in a `timeUnit` (beats or seconds) that children inherit, and clips hold
//! any other timeline, so everything is read through a `Frame` and clipped to a window.

use super::preset;
use super::*;
use crate::daw::automation::vol_to_norm;
use crate::daw::project::{Marker, TrackSend};
use crate::daw::tempo::{SigPoint, TempoMap, TempoPoint};
use crate::video::model::Ease;
use roxmltree::{Document, Node, NodeId};
use std::collections::HashSet;

pub(super) type N<'a> = Node<'a, 'a>;

pub(super) fn child<'a>(n: N<'a>, tag: &str) -> Option<N<'a>> {
    n.children().find(|c| c.has_tag_name(tag))
}
fn kids<'a>(n: N<'a>) -> impl Iterator<Item = N<'a>> {
    n.children().filter(|c| c.is_element())
}
fn num(n: N, a: &str) -> Option<f64> {
    n.attribute(a)?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}
fn is(n: N, a: &str) -> bool {
    matches!(n.attribute(a), Some("true" | "1"))
}
/// `value` of a child parameter.
fn value(n: N, tag: &str) -> Option<f64> {
    num(child(n, tag)?, "value")
}

pub fn check(doc: &Document) -> Result<()> {
    if !doc.root_element().has_tag_name("Project") {
        bail!("project.xml is not a DAWproject project");
    }
    Ok(())
}

/// The plugin state files the project names.
pub fn state_files(doc: &Document) -> Vec<String> {
    let mut seen = HashSet::new();
    let paths = doc.descendants().filter(|n| n.has_tag_name("State") && !is(*n, "external")).filter_map(|n| n.attribute("path"));
    paths.filter(|p| seen.insert(p.to_string())).map(str::to_string).take(10_000).collect()
}

/// The sounds (and videos, for their sound) the project names.
pub(super) fn sounds(doc: &Document, path: &Path) -> Vec<(String, Src)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for n in doc.descendants().filter(|n| n.has_tag_name("Audio") || n.has_tag_name("Video")) {
        let Some(f) = child(n, "File") else { continue };
        let Some(p) = f.attribute("path") else { continue };
        if !seen.insert(p) {
            continue;
        }
        let src = if is(f, "external") {
            let p = p.strip_prefix("file://").unwrap_or(p).replace('\\', "/");
            let full = path.parent().unwrap_or(Path::new("")).join(&p);
            // (a project may not make us reach for another machine: asked before the file is touched)
            if !crate::platform::is_network_path(&full) && full.is_file() { Src::File(full) } else { Src::Missing }
        } else {
            Src::Zip(p.to_string())
        };
        out.push((p.to_string(), src));
    }
    out
}

/// How an automatable parameter's numbers become a target's 0..1.
#[derive(Clone, Copy)]
enum Law {
    /// A volume, in this unit.
    Gain(Unit),
    /// A balance between these ends.
    Pan(f64, f64),
    Range(f64, f64),
    /// A Karvus device's parameter, given in this unit.
    Device(&'static crate::dsp::effects::ParamDesc, Unit),
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Linear,
    Decibel,
    /// A fader position 0..1.
    Normalized,
    Seconds,
    Other,
}

fn unit(n: N) -> Unit {
    match n.attribute("unit") {
        Some("decibel") => Unit::Decibel,
        Some("normalized") => Unit::Normalized,
        Some("seconds") => Unit::Seconds,
        Some("linear") | None => Unit::Linear,
        _ => Unit::Other,
    }
}

fn gain(v: f64, u: Unit) -> f32 {
    let g = match u {
        Unit::Decibel => if v <= -144.0 { 0.0 } else { 10f64.powf(v / 20.0) },
        _ => v,
    };
    g.clamp(0.0, 8.0) as f32
}

impl Law {
    fn norm(self, v: f64) -> f32 {
        match self {
            Law::Gain(u) => vol_to_norm(gain(v, u)),
            Law::Pan(lo, hi) | Law::Range(lo, hi) => ((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32,
            Law::Device(d, u) => builtin::to_norm(d, device_value(d, v, u)) as f32,
        }
    }
}

/// A generic device's value in the unit Karvus's parameter has.
fn device_value(d: &crate::dsp::effects::ParamDesc, v: f64, u: Unit) -> f32 {
    use crate::dsp::effects::PK;
    let own = if let PK::Lin(u) | PK::Log(u) = d.kind { u } else { "" };
    let v = match (own, u) {
        ("ms", Unit::Seconds) => v * 1000.0,
        ("dB", Unit::Linear) => 20.0 * v.max(1e-9).log10(),
        _ => v,
    };
    v.clamp(-1e9, 1e9) as f32
}

/// The clip around what is being placed.
#[derive(Clone)]
struct Ctx {
    track: Option<u64>,
    frame: Frame,
    /// The beats of the song this may cover.
    from: f64,
    to: f64,
    slot: Option<usize>,
    name: String,
    muted: bool,
    gain: f32,
    fade_in: f64,
    fade_out: f64,
    warp: Option<Arc<Vec<(f64, f64)>>>,
    depth: usize,
}

struct Reader<'x, 'b, 'a> {
    b: &'x mut Builder<'b>,
    /// Tracks and channels by their XML id.
    tracks: HashMap<&'a str, u64>,
    channels: HashMap<&'a str, u64>,
    ids: HashMap<&'a str, NodeId>,
    doc: &'a Document<'a>,
    master: Option<NodeId>,
    params: HashMap<&'a str, (Target, Law)>,
    /// Sends and outputs, for when all the channels exist.
    routes: Vec<(u64, N<'a>)>,
    notes: HashMap<NodeId, (Arc<Vec<Note>>, u64)>,
    /// Tracks with note clips and with audio clips.
    with_notes: HashSet<&'a str>,
    with_audio: HashSet<&'a str>,
    /// Audio clips of a track that plays an instrument go on a track beside it.
    beside: HashMap<u64, u64>,
    points: HashMap<&'a str, Vec<(f64, f64, bool)>>,
    /// Timelines still to be placed before the project counts as endless.
    steps: usize,
    /// Elements that may still be read (see `spend`).
    work: usize,
}

pub(super) fn build<'a>(b: &mut Builder, doc: &'a Document<'a>) {
    let root = doc.root_element();
    let arr = child(root, "Arrangement");
    read_tempo(b, root, arr);
    let mut r = Reader {
        work: MAX_WORK,
        b,
        tracks: HashMap::new(),
        channels: HashMap::new(),
        ids: doc.descendants().filter_map(|n| Some((n.attribute("id")?, n.id()))).collect(),
        doc,
        master: None,
        params: HashMap::new(),
        routes: Vec::new(),
        notes: HashMap::new(),
        with_notes: HashSet::new(),
        with_audio: HashSet::new(),
        beside: HashMap::new(),
        points: HashMap::new(),
        steps: 2_000_000,
    };
    for n in doc.descendants() {
        let set = match n.tag_name().name() {
            "Notes" => &mut r.with_notes,
            "Audio" | "Video" => &mut r.with_audio,
            _ => continue,
        };
        if let Some(t) = n.ancestors().find_map(|a| a.attribute("track")) {
            set.insert(t);
        }
    }
    if let Some(s) = child(root, "Structure") {
        r.master = kids(s).filter_map(|n| if n.has_tag_name("Channel") { Some(n) } else { child(n, "Channel").filter(|_| child(n, "Track").is_none()) }).filter(|c| c.attribute("role") == Some("master")).last().map(|c| c.id());
        kids(s).for_each(|n| r.track(n, None, 0));
    }
    r.route();
    let whole = Ctx { track: None, frame: Frame { o: 0.0, zero: 0.0, secs: false }, from: 0.0, to: MAX_BEATS, slot: None, name: String::new(), muted: false, gain: 1.0, fade_in: 0.0, fade_out: 0.0, warp: None, depth: 0 };
    if let Some(a) = arr {
        if let Some(l) = child(a, "Lanes") {
            r.timeline(l, &whole);
        }
        if let Some(m) = child(a, "Markers") {
            r.markers(m, &whole);
        }
    }
    if let Some(s) = child(root, "Scenes") {
        for (i, scene) in kids(s).filter(|n| n.has_tag_name("Scene")).take(MAX_SCENES).enumerate() {
            r.b.scene(scene.attribute("name").unwrap_or_default());
            for slot in scene.descendants().filter(|n| n.has_tag_name("ClipSlot")) {
                let track = slot.ancestors().find_map(|a| a.attribute("track")).and_then(|t| r.tracks.get(t).copied());
                let secs = slot.ancestors().find_map(|a| a.attribute("timeUnit")) == Some("seconds");
                if let (Some(_), Some(c)) = (track, child(slot, "Clip")) {
                    r.slot_clip(c, &Ctx { track, slot: Some(i), frame: Frame { secs, ..whole.frame }, ..whole.clone() });
                }
            }
        }
    }
    r.automation();
}

fn read_tempo(b: &mut Builder, root: N, arr: Option<N>) {
    let tr = child(root, "Transport");
    let mut bpm = tr.and_then(|t| value(t, "Tempo")).unwrap_or(120.0);
    let ts = tr.and_then(|t| child(t, "TimeSignature"));
    let sig = |n: N| (num(n, "numerator").unwrap_or(4.0).clamp(1.0, 32.0) as u32, num(n, "denominator").unwrap_or(4.0).clamp(1.0, 32.0) as u32);
    let mut start = ts.map(sig).unwrap_or((4, 4));
    let mut map = TempoMap::default();
    if let Some(p) = arr.and_then(|a| child(a, "TempoAutomation")) {
        let mut pts: Vec<(f64, f64, bool)> = kids(p).filter(|n| n.has_tag_name("RealPoint")).filter_map(|n| Some((num(n, "time")?, num(n, "value")?, n.attribute("interpolation") == Some("linear")))).collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        if p.attribute("timeUnit") == Some("seconds") {
            // walk the changes, each at the tempo before it
            let (mut beat, mut secs, mut v) = (0.0, 0.0, bpm);
            for x in &mut pts {
                beat += (x.0 - secs).max(0.0) * v / 60.0;
                (secs, v) = (x.0, x.1);
                x.0 = beat;
            }
        }
        if let Some(first) = pts.first() {
            bpm = first.1;
        }
        for (i, p) in pts.iter().enumerate() {
            map.points.push(TempoPoint { beat: p.0, bpm: p.1, ramp: i > 0 && pts[i - 1].2 });
        }
    }
    if let Some(p) = arr.and_then(|a| child(a, "TimeSignatureAutomation")) {
        for n in kids(p).filter(|n| n.has_tag_name("TimeSignaturePoint")) {
            let (num_, den) = sig(n);
            let beat = num(n, "time").unwrap_or(0.0);
            if beat <= 0.0 {
                start = (num_, den);
            }
            map.sigs.push(SigPoint { beat: beat.max(0.0), num: num_, den });
        }
    }
    b.set_tempo(bpm, start, map);
}

impl<'a> Reader<'_, '_, 'a> {
    fn track(&mut self, n: N<'a>, parent: Option<u64>, depth: usize) {
        let (track, ch) = if n.has_tag_name("Channel") { (None, Some(n)) } else if n.has_tag_name("Track") { (Some(n), child(n, "Channel")) } else { return };
        if depth > MAX_DEPTH {
            self.b.lost("a track (nested too deep)");
            return;
        }
        if ch.is_some_and(|c| Some(c.id()) == self.master) {
            self.channel(ch.unwrap(), None);
            return;
        }
        let id = track.and_then(|t| t.attribute("id")).unwrap_or_default();
        let subs = track.is_some_and(|t| child(t, "Track").is_some());
        let content: Vec<&str> = track.and_then(|t| t.attribute("contentType")).unwrap_or_default().split_whitespace().collect();
        let role = ch.and_then(|c| c.attribute("role")).unwrap_or("regular");
        let plays = ch.and_then(|c| child(c, "Devices")).is_some_and(|d| kids(d).any(|x| x.attribute("deviceRole") == Some("instrument")));
        let kind = if track.is_none() || subs || content.contains(&"tracks") || matches!(role, "effect" | "submix" | "master") {
            TrackKind::Group
        } else if plays || self.with_notes.contains(id) || (!self.with_audio.contains(id) && content.first() == Some(&"notes")) {
            TrackKind::Instrument
        } else {
            TrackKind::Audio
        };
        let name = n.attribute("name").or_else(|| ch?.attribute("name")).unwrap_or(if kind == TrackKind::Group { "Bus" } else { "Track" });
        let Some(tid) = self.b.add_track(kind, name, n.attribute("color").and_then(rgb)) else { return };
        if let Some(t) = self.b.d.project.track_mut(tid) {
            t.volume = 1.0;
            t.comment = n.attribute("comment").unwrap_or_default().chars().take(4000).collect();
        }
        self.b.d.project.set_parent(tid, parent);
        if !id.is_empty() {
            self.tracks.insert(id, tid);
        }
        if let Some(c) = ch {
            self.channel(c, Some(tid));
            self.routes.push((tid, c));
        }
        for s in track.iter().flat_map(|t| kids(*t)).filter(|x| x.has_tag_name("Track")) {
            self.track(s, if kind == TrackKind::Group { Some(tid) } else { parent }, depth + 1);
        }
    }

    /// Name a parameter's target for automation, if it has an id.
    fn param(&mut self, n: N<'a>, t: Target, law: Law) {
        if let Some(id) = n.attribute("id") {
            self.params.insert(id, (t, law));
        }
    }

    /// A channel's mixer settings and devices (`tid` None: the song's master).
    fn channel(&mut self, c: N<'a>, tid: Option<u64>) {
        if let Some(id) = c.attribute("id").filter(|_| tid.is_some()) {
            self.channels.insert(id, tid.unwrap());
        }
        if let Some(v) = child(c, "Volume") {
            let g = gain(num(v, "value").unwrap_or(1.0), unit(v));
            match tid.and_then(|t| self.b.d.project.track_mut(t)) {
                Some(t) => t.volume = g,
                None => self.b.d.project.master_volume = g,
            }
            self.param(v, tid.map_or(Target::MasterVolume, Target::TrackVolume), Law::Gain(unit(v)));
        }
        if let (Some(p), Some(tid)) = (child(c, "Pan"), tid) {
            let (lo, hi) = pan_range(p);
            if let Some(t) = self.b.d.project.track_mut(tid) {
                t.pan = (((num(p, "value").unwrap_or((lo + hi) / 2.0) - lo) / (hi - lo)) * 2.0 - 1.0).clamp(-1.0, 1.0) as f32;
            }
            self.param(p, Target::TrackPan(tid), Law::Pan(lo, hi));
        }
        if let Some(t) = tid.and_then(|t| self.b.d.project.track_mut(t)) {
            t.mute = child(c, "Mute").is_some_and(|m| is(m, "value"));
            t.solo = is(c, "solo");
        }
        for dev in child(c, "Devices").into_iter().flat_map(kids) {
            self.device(dev, tid);
        }
    }

    fn device(&mut self, n: N<'a>, tid: Option<u64>) {
        let name = n.attribute("deviceName").or(n.attribute("name")).unwrap_or(n.tag_name().name()).to_string();
        let role = n.attribute("deviceRole").unwrap_or("audioFX");
        if matches!(role, "noteFX" | "analyzer") {
            self.b.lost(format!("{name} ({})", if role == "noteFX" { "a note effect" } else { "an analyzer" }));
            return;
        }
        let format = match n.tag_name().name() {
            "Vst2Plugin" => Some(Format::Vst2),
            "Vst3Plugin" => Some(Format::Vst3),
            "ClapPlugin" => Some(Format::Clap),
            _ => None,
        };
        let slot = match format {
            Some(format) => {
                let id = n.attribute("deviceID").unwrap_or_default();
                let id = if format == Format::Vst3 { id.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_lowercase() } else { id.to_string() };
                let raw = child(n, "State").and_then(|s| s.attribute("path")).and_then(|p| self.b.states.remove(p));
                let state = raw.as_deref().and_then(|d| match format {
                    Format::Vst3 => preset::read_vstpreset(d).map(|x| x.1),
                    Format::Vst2 => preset::read_fx(d),
                    _ => Some(preset::read_clap(d)),
                });
                if raw.is_some() && state.is_none() {
                    self.b.warn(format!("the preset of {name} is damaged"));
                }
                self.b.plugin(&Want { format, id, name: name.clone() }, state.as_ref())
            }
            None => self.generic(n, &name),
        };
        let Some(mut slot) = slot else { return };
        slot.enabled = child(n, "Enabled").is_none_or(|e| e.attribute("value") != Some("false"));
        let sid = slot.id;
        let plugin = slot.plugin.clone();
        // instrument tracks play their instruments in the rack, everything else is an insert
        let rack = role == "instrument" && tid.and_then(|t| self.b.d.project.track(t)).is_some_and(|t| t.kind == TrackKind::Instrument);
        let list = if rack {
            let enabled = slot.enabled;
            let Some(s) = self.b.add_instrument(tid.unwrap(), InstKind::Plugin(slot)) else { return };
            s.enabled = enabled;
            s.id
        } else {
            match tid {
                Some(t) => if let Some(t) = self.b.d.project.track_mut(t) { t.fx.push(slot) },
                None => self.b.d.project.master_fx.push(slot),
            }
            sid
        };
        if format.is_none() {
            return;
        }
        // its parameters: by the plugin's own id, else by name
        let Some(ps) = child(n, "Parameters") else { return };
        let ps: Vec<N> = kids(ps).filter(|p| p.attribute("id").is_some()).take(10_000).collect();
        if ps.is_empty() {
            return;
        }
        let known: Vec<(Option<u32>, String)> = {
            let mut p = plugin.lock();
            (0..p.param_count()).map(|i| (p.param_id(i), p.param_info(i).map(|x| x.name).unwrap_or_default())).collect()
        };
        for p in ps {
            let want = num(p, "parameterID").map(|v| v as i64 as u32);
            let name = p.attribute("name").unwrap_or_default();
            let hit = known.iter().position(|k| want.is_some() && k.0 == want).or_else(|| known.iter().position(|k| !name.is_empty() && k.1 == name));
            if let Some(i) = hit {
                let (lo, hi) = (num(p, "min").unwrap_or(0.0), num(p, "max").unwrap_or(1.0));
                let law = if hi > lo { Law::Range(lo, hi) } else { Law::Range(0.0, 1.0) };
                self.param(p, Target::Param { track: tid, plugin: list, index: i as u32 }, law);
            }
        }
    }

    /// The format's own simple devices, on Karvus's.
    fn generic(&mut self, n: N<'a>, name: &str) -> Option<PluginSlot> {
        // (child of the XML device, Karvus parameter)
        let mut map: Vec<(N<'a>, String)> = Vec::new();
        let mut set: Vec<(String, f32)> = Vec::new();
        let id = match n.tag_name().name() {
            "Equalizer" => {
                for (i, b) in kids(n).filter(|x| x.has_tag_name("Band")).enumerate() {
                    if i >= builtin::eq::BANDS {
                        self.b.lost("an equalizer band beyond the eighth");
                        break;
                    }
                    let order = num(b, "order").unwrap_or(2.0);
                    let kind = match b.attribute("type").unwrap_or("bell") {
                        "lowShelf" => 1.0,
                        "highShelf" => 2.0,
                        "highPass" => 3.0,
                        "lowPass" => 4.0,
                        "notch" => 5.0,
                        "bandPass" => 6.0,
                        _ => 0.0,
                    };
                    let k = i + 1;
                    set.push((format!("{k} On"), if child(b, "Enabled").is_some_and(|e| !is(e, "value")) { 0.0 } else { 1.0 }));
                    set.push((format!("{k} Type"), kind));
                    set.push((format!("{k} Slope"), ((order / 2.0).round() - 1.0).clamp(0.0, 3.0) as f32));
                    map.extend([("Freq", "Freq"), ("Gain", "Gain"), ("Q", "Q")].iter().filter_map(|(x, p)| Some((child(b, x)?, format!("{k} {p}")))));
                }
                map.extend(child(n, "OutputGain").map(|x| (x, "Output".to_string())));
                "karvus.eq"
            }
            tag @ ("Compressor" | "NoiseGate" | "Limiter") => {
                let names: &[(&str, &str)] = match tag {
                    "Compressor" => &[("Threshold", "Threshold"), ("Ratio", "Ratio"), ("Attack", "Attack"), ("Release", "Release"), ("OutputGain", "Makeup"), ("AutoMakeup", "Auto makeup")],
                    "NoiseGate" => &[("Threshold", "Threshold"), ("Attack", "Attack"), ("Release", "Release"), ("Range", "Range")],
                    _ => &[("Threshold", "Ceiling"), ("Release", "Release"), ("InputGain", "Input")],
                };
                map.extend(names.iter().filter_map(|(x, p)| Some((child(n, x)?, p.to_string()))));
                match tag {
                    "Compressor" => "karvus.compressor",
                    "NoiseGate" => "karvus.gate",
                    _ => "karvus.limiter",
                }
            }
            _ => {
                self.b.lost(name);
                return None;
            }
        };
        let desc = builtin::find(id)?;
        let mut links = Vec::new();
        for (x, p) in &map {
            let Some(i) = param_index(desc, p) else { continue };
            let d = &desc.params[i];
            if x.has_tag_name("AutoMakeup") {
                set.push((p.clone(), if is(*x, "value") { 1.0 } else { 0.0 }));
            } else if let Some(v) = num(*x, "value") {
                // (a ratio written as a percentage is a slope: 75 % is 4:1)
                let v = if *p == "Ratio" && x.attribute("unit") == Some("percent") { 1.0 / (1.0 - (v / 100.0).clamp(0.0, 0.95)) } else { v };
                set.push((p.clone(), device_value(d, v, unit(*x))));
                links.push((*x, i, d));
            }
        }
        let slot = self.b.device(id, &set)?;
        // (the device's track is found by its slot when the lanes are made)
        for (x, i, d) in links {
            self.param(x, Target::Param { track: None, plugin: slot.id, index: i as u32 }, Law::Device(d, unit(x)));
        }
        Some(slot)
    }

    /// Outputs and sends, now that every channel is known.
    fn route(&mut self) {
        for (tid, c) in std::mem::take(&mut self.routes) {
            let p = &mut self.b.d.project;
            let parent = p.track(tid).and_then(|t| t.parent);
            if let Some(to) = c.attribute("destination").and_then(|d| self.channels.get(d).copied()).filter(|to| Some(*to) != parent) {
                if !p.set_parent(tid, Some(to)) {
                    self.b.lost("an output into a track that isn't a bus");
                }
            }
            for s in child(c, "Sends").into_iter().flat_map(kids).filter(|s| s.has_tag_name("Send")) {
                let Some(to) = s.attribute("destination").and_then(|d| self.channels.get(d).copied()) else { continue };
                let amount = child(s, "Volume").map(|v| gain(num(v, "value").unwrap_or(0.0), unit(v))).unwrap_or(1.0);
                let enabled = child(s, "Enable").is_none_or(|e| is(e, "value"));
                let p = &mut self.b.d.project;
                if p.track(to).is_none_or(|t| t.kind != TrackKind::Group) || to == tid {
                    self.b.lost("a send into a track that isn't a bus");
                    continue;
                }
                let id = p.new_id();
                if let Some(t) = p.track_mut(tid) {
                    t.sends.push(TrackSend { id, to, amount, pre: s.attribute("type") == Some("pre"), enabled });
                }
            }
        }
    }

    /// The frame of a timeline that sets its own time unit.
    fn frame(&self, n: N, f: Frame) -> Frame {
        match n.attribute("timeUnit").map(|u| u == "seconds") {
            Some(secs) if secs != f.secs => Frame { o: f.beat(&self.b.tempo, 0.0), zero: 0.0, secs },
            _ => f,
        }
    }

    /// Place any timeline (lanes, clips, notes, audio, warps, points) inside `c`.
    /// Count work against `MAX_WORK`: loops in loops and references can ask for any amount.
    fn spend(&mut self, n: usize) -> bool {
        let left = self.work.checked_sub(n);
        self.work = left.unwrap_or(0);
        if left.is_none() {
            self.b.lost("clips (loops inside loops without end)");
        }
        left.is_some()
    }

    fn timeline(&mut self, n: N<'a>, c: &Ctx) {
        // (notes are read once, and counted where they are placed)
        if !n.has_tag_name("Notes") && !self.spend(1 + kids(n).count()) {
            return;
        }
        if self.steps == 0 {
            self.b.lost("clips (too many repeats)");
            return;
        }
        self.steps -= 1;
        if c.depth > MAX_DEPTH || c.to - c.from < 1e-7 {
            return;
        }
        let mut c = Ctx { frame: self.frame(n, c.frame), depth: c.depth + 1, ..c.clone() };
        if let Some(t) = n.attribute("track") {
            c.track = self.tracks.get(t).copied();
        }
        match n.tag_name().name() {
            "Lanes" => {
                // the loudness of an audio clip is a line of points beside it
                let g = kids(n).filter(|x| x.has_tag_name("Points")).find(|p| child(*p, "Target").and_then(|t| t.attribute("expression")) == Some("gain"));
                if let Some(p) = g {
                    let mut v = kids(p).filter(|x| x.has_tag_name("RealPoint")).filter_map(|x| num(x, "value"));
                    if let Some(first) = v.next() {
                        c.gain *= gain(first, unit(p));
                        if v.any(|x| (x - first).abs() > 1e-6) {
                            self.b.lost("a gain curve inside a clip");
                        }
                    }
                }
                kids(n).for_each(|x| self.timeline(x, &c));
            }
            "Clips" => kids(n).filter(|x| x.has_tag_name("Clip")).for_each(|x| self.clip(x, &c)),
            "Notes" => self.note_clip(n, &c),
            "Audio" | "Video" => self.audio(n, &c),
            "Warps" => {
                let to_secs = if n.attribute("contentTimeUnit") == Some("beats") { 60.0 / self.b.d.project.bpm } else { 1.0 };
                let mut w: Vec<(f64, f64)> = kids(n).filter(|x| x.has_tag_name("Warp")).filter_map(|x| Some((num(x, "time")?, num(x, "contentTime")? * to_secs))).collect();
                w.sort_by(|a, b| a.0.total_cmp(&b.0));
                w.dedup_by(|b, a| b.0 - a.0 < 1e-9);
                c.warp = Some(Arc::new(w));
                kids(n).filter(|x| !x.has_tag_name("Warp")).for_each(|x| self.timeline(x, &c));
            }
            "Points" => self.read_points(n, &c),
            "Markers" | "markers" => self.markers(n, &c),
            _ => {}
        }
    }

    fn markers(&mut self, n: N<'a>, c: &Ctx) {
        let f = self.frame(n, c.frame);
        for m in kids(n).filter(|m| m.has_tag_name("Marker")).take(10_000) {
            let beat = f.beat(&self.b.tempo, num(m, "time").unwrap_or(0.0));
            if (c.from..c.to).contains(&beat) {
                let p = &mut self.b.d.project;
                let id = p.new_id();
                p.markers.push(Marker { id, beat, name: m.attribute("name").unwrap_or("Marker").chars().take(200).collect() });
            }
        }
    }

    /// What a clip holds: its own timeline, or the one another element has.
    fn content(&self, n: N<'a>) -> Vec<N<'a>> {
        let own: Vec<N> = kids(n).collect();
        if !own.is_empty() {
            return own;
        }
        n.attribute("reference").and_then(|r| self.ids.get(r)).and_then(|id| self.doc.get_node(*id)).filter(|x| *x != n).map(|x| if x.has_tag_name("Clip") { kids(x).collect() } else { vec![x] }).unwrap_or_default()
    }

    fn clip(&mut self, n: N<'a>, c: &Ctx) {
        let t = &self.b.tempo;
        let at = num(n, "time").unwrap_or(0.0);
        let from = num(n, "playStart").unwrap_or(0.0);
        let secs = n.attribute("contentTimeUnit").map_or(c.frame.secs, |u| u == "seconds");
        let start = c.frame.beat(t, at);
        let looped = num(n, "loopStart").zip(num(n, "loopEnd"));
        let end = match (num(n, "duration"), num(n, "playStop")) {
            (Some(d), _) => c.frame.beat(t, at + d),
            (None, Some(stop)) => Frame { o: start, zero: from, secs }.beat(t, stop),
            _ => c.to,
        };
        // only the part its surroundings show
        let fade = |a: &str| {
            let v = num(n, a).unwrap_or(0.0).max(0.0);
            let secs = n.attribute("fadeTimeUnit").map_or(c.frame.secs, |u| u == "seconds");
            if secs { t.add_secs(start, v) - start } else { v }
        };
        let (fade_in, fade_out) = (fade("fadeInTime"), fade("fadeOutTime"));
        let name = n.attribute("name").filter(|s| !s.is_empty()).unwrap_or(&c.name).to_string();
        let muted = c.muted || n.attribute("enable") == Some("false");
        let end = end.min(MAX_BEATS);
        // (no need to work out the passes behind what is shown)
        let list = passes(t, start, end.min(c.to), from, looped, secs);
        let content = self.content(n);
        if !self.spend(1 + list.len()) {
            return;
        }
        for (f, a, b) in list {
            if b <= c.from || a >= c.to {
                continue;
            }
            let inner = Ctx {
                frame: f,
                from: a.max(c.from),
                to: b.min(c.to),
                name: name.clone(),
                muted,
                fade_in: if a <= start { fade_in.max(c.fade_in) } else { 0.0 },
                fade_out: if b >= end { fade_out.max(c.fade_out) } else { 0.0 },
                depth: c.depth + 1,
                ..c.clone()
            };
            content.iter().for_each(|x| self.timeline(*x, &inner));
        }
    }

    /// A clip in a session slot: one pass of its loop, or the whole of it.
    fn slot_clip(&mut self, n: N<'a>, c: &Ctx) {
        let secs = n.attribute("contentTimeUnit").map_or(c.frame.secs, |u| u == "seconds");
        let from = num(n, "playStart").unwrap_or(0.0);
        let looped = num(n, "loopStart").zip(num(n, "loopEnd")).filter(|(a, b)| b > a);
        let f = Frame { o: 0.0, zero: looped.map_or(from, |l| l.0), secs };
        let t = &self.b.tempo;
        let to = match (looped, num(n, "playStop"), num(n, "duration")) {
            (Some(l), _, _) => f.beat(t, l.1),
            (_, Some(stop), _) if stop > from => f.beat(t, stop),
            (_, _, Some(d)) => c.frame.beat(t, d),
            _ => 4.0,
        };
        let inner = Ctx { frame: f, from: 0.0, to: to.min(MAX_BEATS), name: n.attribute("name").unwrap_or_default().to_string(), ..c.clone() };
        self.content(n).into_iter().for_each(|x| self.timeline(x, &inner));
    }

    fn note_clip(&mut self, n: N<'a>, c: &Ctx) {
        let Some(track) = c.track else { return };
        if self.b.d.project.track(track).is_none_or(|t| t.kind != TrackKind::Instrument) {
            self.b.lost("a note clip on a track that can't play it");
            return;
        }
        if !self.notes.contains_key(&n.id()) {
            let mut v = Vec::new();
            for x in kids(n).filter(|x| x.has_tag_name("Note")).take(MAX_NOTES) {
                let (Some(start), Some(len), Some(key)) = (num(x, "time"), num(x, "duration"), num(x, "key")) else { continue };
                if !(0.0..=127.0).contains(&key) || len <= 0.0 {
                    continue;
                }
                let mut k = Note { start, len, key: key as u8, vel: (num(x, "vel").unwrap_or(0.787) * 127.0).round().clamp(1.0, 127.0) as u8, ..Default::default() };
                let rel = (num(x, "rel").unwrap_or(0.0) * 127.0).round().clamp(0.0, 127.0) as u8;
                k.rel = if rel == k.vel { 0 } else { rel };
                self.note_curves(x, &mut k, c.frame.secs);
                v.push(k);
            }
            v.sort_by(|a, b| a.start.total_cmp(&b.start));
            self.notes.insert(n.id(), (Arc::new(v), 0));
        }
        let (notes, mut pattern) = self.notes[&n.id()].clone();
        self.b.midi(track, c.slot.map(|s| (s, SlotSettings::default())), &c.name, &notes, &mut pattern, c.frame, c.from, c.to, c.muted);
        if let Some(e) = self.notes.get_mut(&n.id()) {
            e.1 = pattern;
        }
    }

    /// What a note carries inside: its exact pitch and expression.
    fn note_curves(&mut self, x: N<'a>, k: &mut Note, secs: bool) {
        use crate::daw::bend::{Bend, Point, MAX_POINTS};
        let mut b = Bend::default();
        for p in x.descendants().filter(|p| p.has_tag_name("Points")).take(16) {
            let what = child(p, "Target").and_then(|t| t.attribute("expression")).unwrap_or_default();
            let unit = std::iter::successors(Some(p), |p| p.parent()).take(3).find_map(|p| p.attribute("timeUnit"));
            if unit.map_or(secs, |u| u == "seconds") {
                self.b.lost("note expression timed in seconds");
                continue;
            }
            let mut out: Vec<Point> = Vec::new();
            for q in kids(p).filter(|q| q.has_tag_name("RealPoint")).take(MAX_POINTS) {
                let (Some(t), Some(v)) = (num(q, "time"), num(q, "value")) else { continue };
                // (without another word a value holds until the next point)
                if let Some(l) = out.last().copied().filter(|_| !matches!(q.prev_sibling_element().and_then(|q| q.attribute("interpolation")), Some("linear"))) {
                    out.push(Point { t, ..l });
                }
                out.push(Point { t, semis: v as f32, curve: 0.0 });
            }
            match what {
                "transpose" => b.points = out,
                "pressure" => b.pressure = out,
                "timbre" => b.slide = out,
                "pan" => b.pan = out.into_iter().map(|p| Point { semis: p.semis * 2.0 - 1.0, ..p }).collect(),
                _ => self.b.lost(format!("{} inside notes", if what.is_empty() { "automation" } else { what })),
            }
        }
        // a pitch that stays the same is the note's own
        if let Some(first) = b.points.first().copied() {
            let near = first.semis - first.semis.round();
            if b.points.iter().all(|p| p.semis == first.semis) {
                k.set_pitch(k.key as f64 + first.semis as f64);
                b.points.clear();
            } else if near != 0.0 && first.semis.abs() <= 0.5 {
                k.tune = first.semis * 100.0;
                b.points.iter_mut().for_each(|p| p.semis -= first.semis);
            }
        }
        k.bend = b.clean().map(Arc::new);
    }

    fn audio(&mut self, n: N<'a>, c: &Ctx) {
        let (Some(mut track), Some(sound)) = (c.track, child(n, "File").and_then(|f| f.attribute("path"))) else { return };
        match self.b.d.project.track(track).map(|t| t.kind) {
            Some(TrackKind::Audio) => {}
            Some(TrackKind::Instrument) => track = self.audio_beside(track),
            _ => return self.b.lost("an audio clip on a bus"),
        }
        let algo = n.attribute("algorithm").unwrap_or_default().to_lowercase().replace(['-', '_', ' '], "");
        let u = Use {
            track,
            slot: c.slot.map(|s| (s, SlotSettings::default())),
            sound: sound.to_string(),
            name: c.name.clone(),
            start: c.from,
            len: c.to - c.from,
            points: Vec::new(),
            fit: if algo.contains("repitch") { Fit::Tape } else { Fit::Pitch(1.0) },
            gain: c.gain,
            fade_in: c.fade_in,
            fade_out: c.fade_out,
            muted: c.muted,
        };
        let f = c.frame;
        match c.warp.as_deref().filter(|w| !w.is_empty()) {
            Some(w) if algo != "raw" => {
                let knots: Vec<f64> = w.iter().map(|p| p.0).collect();
                self.b.audio_use(u, f, &|x| line_at(w, x), &knots);
            }
            w => {
                // at its own speed: the seconds since the content's start
                let t = self.b.tempo.clone();
                let zero = w.map_or(0.0, |w| line_at(w, f.content(&t, c.from)) - t.dur(f.beat(&t, 0.0), c.from));
                self.b.audio_use(u, f, &|x| if f.secs { x + zero } else { t.dur(f.beat(&t, 0.0), f.beat(&t, x)) + zero }, &[]);
            }
        }
    }

    /// The audio track beside an instrument track, for its audio clips.
    fn audio_beside(&mut self, track: u64) -> u64 {
        if let Some(t) = self.beside.get(&track) {
            return *t;
        }
        let Some(t) = self.b.d.project.track(track).cloned() else { return track };
        let Some(id) = self.b.add_track(TrackKind::Audio, &format!("{} (audio)", t.name), None) else { return track };
        self.b.d.project.set_parent(id, t.parent);
        if let Some(n) = self.b.d.project.track_mut(id) {
            (n.volume, n.pan, n.mute, n.solo, n.color) = (t.volume, t.pan, t.mute, t.solo, t.color);
            n.sends = t.sends.clone();
        }
        if !t.fx.is_empty() {
            self.b.warn(format!("{}: its audio clips are on a track of their own, without the effects", t.name));
        }
        self.beside.insert(track, id);
        id
    }

    fn read_points(&mut self, n: N<'a>, c: &Ctx) {
        let Some(t) = child(n, "Target") else { return };
        let Some(id) = t.attribute("parameter") else {
            if let Some(e) = t.attribute("expression").filter(|e| *e != "gain") {
                self.b.lost(format!("{e} automation"));
            }
            return;
        };
        let tempo = &self.b.tempo;
        let mut out = Vec::new();
        for p in kids(n).filter(|p| p.has_tag_name("RealPoint") || p.has_tag_name("BoolPoint") || p.has_tag_name("IntegerPoint") || p.has_tag_name("EnumPoint")) {
            let v = match p.attribute("value") {
                Some("true") => Some(1.0),
                Some("false") => Some(0.0),
                _ => num(p, "value"),
            };
            let (Some(time), Some(v)) = (num(p, "time"), v) else { continue };
            let beat = c.frame.beat(tempo, time);
            if (c.from - 1e-9..c.to).contains(&beat) {
                out.push((beat, v, p.attribute("interpolation") != Some("linear")));
            }
        }
        self.points.entry(id).or_default().append(&mut out);
    }

    fn automation(&mut self) {
        for (id, pts) in std::mem::take(&mut self.points) {
            let Some((mut target, law)) = self.params.get(id).copied() else {
                self.b.lost("automation of something that wasn't brought over");
                continue;
            };
            if let Target::Param { track: None, plugin, index } = target {
                // a generic device: the track it is on
                let on = self.b.d.project.tracks.iter().find(|t| t.fx.iter().any(|s| s.id == plugin)).map(|t| t.id);
                target = Target::Param { track: on, plugin, index };
            }
            let points = pts.iter().map(|(beat, v, hold)| Point { beat: *beat, value: law.norm(*v), curve: 0.0, ease: if *hold { Ease::Hold } else { Ease::Auto } }).collect();
            self.b.lane(target, points);
        }
    }
}

fn pan_range(p: N) -> (f64, f64) {
    let (lo, hi) = (num(p, "min"), num(p, "max"));
    match (lo, hi) {
        (Some(a), Some(b)) if b > a => (a, b),
        _ if p.attribute("unit") == Some("normalized") => (0.0, 1.0),
        _ => (-1.0, 1.0),
    }
}
