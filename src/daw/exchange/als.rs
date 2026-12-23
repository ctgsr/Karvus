//! Ableton Live sets (`.als`: XML packed with gzip), Live 9 and later. The element names and
//! their meaning follow DawVert's plugins/input/r_ableton.py and objects/file_proj/_ableton
//! (SPDX-FileCopyrightText: 2024 SatyrDiamond, GPL-3.0-or-later); Live 12's names, units and
//! the drum rack's pads follow LYNX's docs/analise/ALS_FORMAT.md and src/core/AlsImport.cpp
//! (AGPL-3.0-or-later).
//!
//! Nearly every setting is an element with a `Value`; one that can be automated holds its
//! value in `Manual` and an `AutomationTarget` whose `Id` the envelopes point at.

use super::dawproject::{child, N};
use super::preset::{hex_bytes, State};
use super::*;
use crate::daw::automation::{pan_to_norm, vol_to_norm};
use crate::daw::flp::SampleFinder;
use crate::daw::project::{Marker, TrackSend};
use crate::daw::sampler::{FilterMode, LoopMode};
use crate::daw::session::{FollowAction, LaunchMode, Quantum};
use crate::daw::tempo::{SigPoint, TempoMap, TempoPoint};
use crate::daw::voicemod::Syllable;
use crate::video::model::Ease;
use roxmltree::Document;
use std::collections::HashSet;

/// Live's track and clip colours, by number.
const COLORS: [u32; 70] = [
    0xff94a6, 0xffa529, 0xcc9927, 0xf7f47c, 0xbffb00, 0x1aff2f, 0x25ffa8, 0x5cffe8, 0x8bc5ff, 0x5480e4, 0x92a7ff, 0xd86ce4, 0xe553a0, 0xffffff,
    0xff3636, 0xf66c03, 0x99724b, 0xfff034, 0x87ff67, 0x3dc300, 0x00bfaf, 0x19e9ff, 0x10a4ee, 0x007dc0, 0x886ce4, 0xb677c6, 0xff39d4, 0xd0d0d0,
    0xe2675a, 0xffa374, 0xd3ad71, 0xedffae, 0xd2e498, 0xbad074, 0x9bc48d, 0xd4fde1, 0xcdf1f8, 0xb9c1e3, 0xcdbbe4, 0xae98e5, 0xe5dce1, 0xa9a9a9,
    0xc6928b, 0xb78256, 0x99836a, 0xbfba69, 0xa6be00, 0x7db04d, 0x88c2ba, 0x9bb3c4, 0x85a5c2, 0x8393cc, 0xa595b5, 0xbf9fbe, 0xbc7196, 0x7b7b7b,
    0xaf3333, 0xa95131, 0x724f41, 0xdbc300, 0x85961f, 0x539f31, 0x0a9c8e, 0x236384, 0x1a2f96, 0x2f52a2, 0x624bad, 0xa34bad, 0xcc2e6e, 0x3c3c3c,
];

/// The key Live's sliced samples start at (its C1).
const SLICE_KEY: i64 = 36;
/// Samples of one instrument that become sampler slots.
const MAX_ZONES: usize = 64;

fn at<'a>(n: N<'a>, path: &str) -> Option<N<'a>> {
    path.split('/').try_fold(n, child)
}
fn val<'a>(n: N<'a>, path: &str) -> Option<&'a str> {
    at(n, path)?.attribute("Value")
}
fn parse_num(s: &str) -> Option<f64> {
    match s.trim() {
        "true" => Some(1.0),
        "false" => Some(0.0),
        s => s.parse::<f64>().ok().filter(|v| v.is_finite()),
    }
}
/// A plain setting.
pub(super) fn number(n: N, path: &str) -> Option<f64> {
    parse_num(val(n, path)?)
}
/// A setting that can be automated.
pub(super) fn manual(n: N, path: &str) -> Option<f64> {
    number(at(n, path)?, "Manual")
}
pub(super) fn flag(n: N, path: &str) -> bool {
    at(n, path).and_then(|x| val(x, "Manual").or(x.attribute("Value"))) == Some("true")
}
pub(super) fn target_id<'a>(n: N<'a>, path: &str) -> Option<&'a str> {
    at(n, path).and_then(|x| child(x, "AutomationTarget"))?.attribute("Id")
}
fn attr(n: N, a: &str) -> Option<f64> {
    parse_num(n.attribute(a)?)
}
fn items<'a>(n: N<'a>, path: &str) -> impl Iterator<Item = N<'a>> {
    at(n, path).into_iter().flat_map(|x| x.children().filter(|c| c.is_element()))
}
/// A volume (Live's lowest, -70 dB, is silence).
fn gain(v: f64) -> f32 {
    if v <= 0.000_32 { 0.0 } else { v.min(8.0) as f32 }
}

pub fn check(doc: &Document) -> Result<()> {
    let r = doc.root_element();
    if !r.has_tag_name("Ableton") {
        bail!("not an Ableton Live set");
    }
    let set = child(r, "LiveSet").ok_or_else(|| anyhow!("the file has no Live set in it"))?;
    child(set, "Tracks").ok_or_else(|| anyhow!("the Live set has no tracks (saved by a version of Live before 9?)"))?;
    Ok(())
}

/// Where a sample is: relative to the set, and the full path it had.
fn sample_paths(r: N) -> Option<(String, String)> {
    let f = child(r, "FileRef")?;
    let full = val(f, "Path").unwrap_or_default().replace('\\', "/");
    let rel = match at(f, "RelativePath") {
        Some(p) if p.attribute("Value").is_some() => p.attribute("Value").unwrap_or_default().replace('\\', "/"),
        // (older sets: a list of folders, and the name; an empty folder is one level up)
        Some(p) => {
            let mut s: Vec<&str> = p.children().filter_map(|e| e.attribute("Dir")).map(|d| if d.is_empty() { ".." } else { d }).collect();
            s.extend(val(f, "Name"));
            s.join("/")
        }
        None => val(f, "Name").unwrap_or_default().to_string(),
    };
    (!full.is_empty() || !rel.is_empty()).then_some((rel, full))
}
fn sample_key(r: N) -> Option<String> {
    sample_paths(r).map(|(rel, full)| format!("{full}|{rel}"))
}

pub(super) fn sounds(doc: &Document, path: &Path) -> Vec<(String, Src)> {
    let mut finder = SampleFinder::new(path.parent().unwrap_or(Path::new("")));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    // clips and samplers (not the frozen audio, nor what a clip was made from)
    let used = doc.descendants().filter(|n| n.has_tag_name("SampleRef") && n.parent().is_some_and(|p| p.has_tag_name("AudioClip") || p.has_tag_name("MultiSamplePart")));
    for r in used.filter(|r| !frozen(*r)) {
        let (Some(key), Some((rel, full))) = (sample_key(r), sample_paths(r)) else { continue };
        if !seen.insert(key.clone()) {
            continue;
        }
        let hit = [&full, &rel].into_iter().filter(|p| !p.is_empty()).find_map(|p| finder.find(p));
        out.push((key, hit.map_or(Src::Missing, Src::File)));
    }
    out
}

fn frozen(n: N) -> bool {
    n.ancestors().any(|a| a.has_tag_name("FreezeSequencer") || a.has_tag_name("TakeLanes"))
}

type Law = Box<dyn Fn(f64) -> f32>;

struct Reader<'x, 'b, 'a> {
    b: &'x mut Builder<'b>,
    set: N<'a>,
    /// Live's track ids.
    tracks: HashMap<&'a str, u64>,
    returns: Vec<u64>,
    targets: HashMap<String, (Target, Law)>,
    /// Automation targets that have an envelope.
    automated: HashSet<&'a str>,
    /// Compressors that listen to another track: effect slot, Live track.
    keyed: Vec<(u64, &'a str)>,
    /// Tracks whose instrument is a sliced sample.
    sliced: HashSet<u64>,
}

/// What a chain of devices is inside of.
#[derive(Clone, Copy)]
struct Chain {
    track: Option<u64>,
    keys: (u8, u8),
    shift: i32,
    volume: f32,
    pan: f32,
    on: bool,
    depth: usize,
    /// Its effects are on everything the track plays.
    whole: bool,
}

pub(super) fn build<'a>(b: &mut Builder, doc: &'a Document<'a>) {
    let Some(set) = child(doc.root_element(), "LiveSet") else { return };
    let main = child(set, "MainTrack").or(child(set, "MasterTrack"));
    if let Some(m) = main {
        read_tempo(b, m);
    }
    let automated = set.descendants().filter(|n| n.has_tag_name("PointeeId")).filter_map(|n| n.attribute("Value")).collect();
    let mut r = Reader { b, set, tracks: HashMap::new(), returns: Vec::new(), targets: HashMap::new(), automated, keyed: Vec::new(), sliced: HashSet::new() };
    for s in items(set, "Scenes").filter(|n| n.has_tag_name("Scene")).take(MAX_SCENES) {
        r.b.scene(val(s, "Name").or(s.attribute("Value")).unwrap_or_default());
    }
    let list: Vec<(N, u64)> = items(set, "Tracks").filter_map(|t| Some((t, r.track(t)?))).collect();
    // groups, sends and devices need every track to be there
    for (n, tid) in &list {
        r.mixer(*n, *tid);
    }
    let whole = Chain { track: None, keys: (0, 127), shift: 0, volume: 1.0, pan: 0.0, on: true, depth: 0, whole: true };
    for (n, tid) in &list {
        if let Some(d) = at(*n, "DeviceChain/DeviceChain/Devices") {
            r.chain(d, Chain { track: Some(*tid), ..whole });
        }
    }
    if let Some(m) = main {
        if let Some(v) = manual(m, "DeviceChain/Mixer/Volume") {
            r.b.d.project.master_volume = gain(v);
        }
        r.target(target_id(m, "DeviceChain/Mixer/Volume"), Target::MasterVolume, |v| vol_to_norm(gain(v)));
        if let Some(d) = at(m, "DeviceChain/DeviceChain/Devices") {
            r.chain(d, whole);
        }
    }
    for (n, tid) in &list {
        r.clips(*n, *tid);
    }
    for (slot, from) in std::mem::take(&mut r.keyed) {
        let from = r.tracks.get(from).copied();
        let p = &mut r.b.d.project;
        if let Some(s) = p.tracks.iter_mut().flat_map(|t| t.fx.iter_mut()).chain(p.master_fx.iter_mut()).find(|s| s.id == slot) {
            s.sidechain = from;
        }
    }
    list.iter().map(|x| x.0).chain(main).for_each(|n| r.envelopes(n));
    for l in items(set, "Locators/Locators").filter(|n| n.has_tag_name("Locator")).take(10_000) {
        let Some(beat) = number(l, "Time").filter(|b| (0.0..MAX_BEATS).contains(b)) else { continue };
        let name = val(l, "Name").unwrap_or_default().chars().take(200).collect();
        let p = &mut r.b.d.project;
        let id = p.new_id();
        p.markers.push(Marker { id, beat, name });
    }
    if let (Some(a), Some(len)) = (number(set, "Transport/LoopStart"), number(set, "Transport/LoopLength")) {
        if a >= 0.0 && len > 0.0 && a + len < MAX_BEATS {
            let p = &mut r.b.d.project;
            (p.loop_on, p.loop_start, p.loop_end) = (number(set, "Transport/LoopOn") == Some(1.0), a, a + len);
        }
    }
    if let Some(q) = number(set, "GlobalQuantisation") {
        r.b.d.project.session.quantum = quantum(q as i64 + 1).unwrap_or_default();
    }
}

/// The numbers of an envelope, with the value before the song at beat 0.
fn events<'a>(set: N<'a>, id: Option<&str>) -> Vec<(f64, N<'a>)> {
    let Some(id) = id else { return Vec::new() };
    let Some(e) = items(set, "AutomationEnvelopes/Envelopes").find(|e| val(*e, "EnvelopeTarget/PointeeId") == Some(id)) else { return Vec::new() };
    envelope(e)
}
fn envelope(e: N) -> Vec<(f64, N)> {
    let mut v: Vec<(f64, N)> = items(e, "Automation/Events").filter_map(|x| Some((attr(x, "Time")?, x))).collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    let before = v.partition_point(|x| x.0 <= 0.0);
    v.drain(..before.saturating_sub(1));
    if let Some(f) = v.first_mut() {
        f.0 = f.0.max(0.0);
    }
    v
}

fn signature(code: f64) -> (u32, u32) {
    let c = code.clamp(0.0, 494.0) as u32;
    (c % 99 + 1, 1 << (c / 99).min(4))
}

fn read_tempo(b: &mut Builder, main: N) {
    let mix = "DeviceChain/Mixer";
    let mut bpm = manual(main, &format!("{mix}/Tempo")).unwrap_or(120.0);
    let mut sig = signature(manual(main, &format!("{mix}/TimeSignature")).unwrap_or(201.0));
    let mut map = TempoMap::default();
    let ev = events(main, target_id(main, &format!("{mix}/Tempo")));
    for (i, (beat, e)) in ev.iter().enumerate() {
        let Some(v) = attr(*e, "Value") else { continue };
        if i == 0 {
            bpm = v;
        }
        // two values at one place: a jump, just after it
        let jump = i > 0 && beat - ev[i - 1].0 < 1e-6;
        map.points.push(TempoPoint { beat: if jump { beat + 1.0 / 512.0 } else { *beat }, bpm: v, ramp: i > 0 && !jump });
    }
    for (i, (beat, e)) in events(main, target_id(main, &format!("{mix}/TimeSignature"))).into_iter().enumerate() {
        let Some((num, den)) = attr(e, "Value").map(signature) else { continue };
        if i == 0 {
            sig = (num, den);
        }
        map.sigs.push(SigPoint { beat, num, den });
    }
    b.set_tempo(bpm, sig, map);
}

/// Live's launch quantisation numbers: 0 is the set's own (None here).
fn quantum(i: i64) -> Option<Quantum> {
    Some(match i {
        1 => Quantum::None,
        2 | 3 => Quantum::Bars4,
        4 => Quantum::Bars2,
        5 => Quantum::Bar,
        6 | 7 => Quantum::Half,
        8 | 9 => Quantum::Beat,
        10 | 11 => Quantum::Eighth,
        12..=14 => Quantum::Sixteenth,
        _ => return None,
    })
}

impl<'a> Reader<'_, '_, 'a> {
    /// What an automation target drives, if anything automates it.
    fn target(&mut self, id: Option<&str>, t: Target, law: impl Fn(f64) -> f32 + 'static) {
        if let Some(id) = id.filter(|i| self.automated.contains(i)) {
            self.targets.insert(id.to_string(), (t, Box::new(law)));
        }
    }

    fn track(&mut self, n: N<'a>) -> Option<u64> {
        let kind = match n.tag_name().name() {
            "MidiTrack" => TrackKind::Instrument,
            "AudioTrack" => TrackKind::Audio,
            "GroupTrack" | "ReturnTrack" => TrackKind::Group,
            _ => return None,
        };
        let name = ["Name/UserName", "Name/EffectiveName"].iter().find_map(|p| val(n, p).filter(|s| !s.is_empty())).unwrap_or("Track");
        let id = self.b.add_track(kind, name, color(n))?;
        if let Some(i) = n.attribute("Id") {
            self.tracks.insert(i, id);
        }
        if n.has_tag_name("ReturnTrack") {
            self.returns.push(id);
        }
        Some(id)
    }

    fn mixer(&mut self, n: N<'a>, tid: u64) {
        if let Some(g) = val(n, "TrackGroupId").and_then(|g| self.tracks.get(g)) {
            self.b.d.project.set_parent(tid, Some(*g));
        }
        let Some(m) = at(n, "DeviceChain/Mixer") else { return };
        let mut sends = Vec::new();
        for (i, h) in items(m, "Sends").filter(|h| h.has_tag_name("TrackSendHolder")).enumerate() {
            let (Some(to), Some(v)) = (self.returns.get(i).copied(), manual(h, "Send")) else { continue };
            if target_id(h, "Send").is_some_and(|i| self.automated.contains(i)) {
                self.b.lost("automation of a send");
            }
            if gain(v) > 0.0 && to != tid {
                let pre = items(self.set, "SendsPre").nth(i).and_then(|p| attr(p, "Value")) == Some(1.0);
                sends.push(TrackSend { id: self.b.d.project.new_id(), to, amount: gain(v), pre, enabled: true });
            }
        }
        if let Some(t) = self.b.d.project.track_mut(tid) {
            t.volume = manual(m, "Volume").map_or(1.0, gain);
            t.pan = manual(m, "Pan").unwrap_or(0.0).clamp(-1.0, 1.0) as f32;
            t.mute = manual(m, "Speaker") == Some(0.0);
            t.solo = number(m, "SoloSink") == Some(1.0);
            t.sends = sends;
            t.folded = number(n, "TrackUnfolded") == Some(0.0) && t.kind == TrackKind::Group;
            t.comment = val(n, "Name/Annotation").unwrap_or_default().chars().take(4000).collect();
        }
        self.target(target_id(m, "Volume"), Target::TrackVolume(tid), |v| vol_to_norm(gain(v)));
        self.target(target_id(m, "Pan"), Target::TrackPan(tid), |v| pan_to_norm(v as f32));
        let to = val(n, "DeviceChain/AudioOutputRouting/Target").unwrap_or_default();
        if to.starts_with("AudioOut/Track.") {
            self.b.lost("an output into another track");
        }
    }

    /// The devices of a chain, in order: instruments into the rack, effects after them.
    fn chain(&mut self, devices: N<'a>, mut c: Chain) {
        if c.depth > MAX_DEPTH {
            return self.b.lost("a rack (nested too deep)");
        }
        for n in devices.children().filter(|x| x.is_element()) {
            let on = c.on && at(n, "On").is_none_or(|_| flag(n, "On"));
            let tag = n.tag_name().name();
            let name = val(n, "UserName").filter(|s| !s.is_empty()).unwrap_or(tag).to_string();
            let plays = c.track.and_then(|t| self.b.d.project.track(t)).is_some_and(|t| t.kind == TrackKind::Instrument);
            match tag {
                "MidiPitcher" if on => c.shift += manual(n, "Pitch").unwrap_or(0.0).clamp(-128.0, 128.0) as i32,
                "OriginalSimpler" | "MultiSampler" if plays => self.sampler(n, Chain { on, ..c }),
                "InstrumentGroupDevice" | "DrumGroupDevice" if plays => self.rack(n, Chain { on, depth: c.depth + 1, ..c }),
                "AudioEffectGroupDevice" => {
                    let b: Vec<N> = items(n, "Branches").collect();
                    match &b[..] {
                        [one] => {
                            if let Some(d) = devices_of(*one) {
                                self.chain(d, Chain { on, depth: c.depth + 1, ..c });
                            }
                        }
                        [] => {}
                        _ => self.b.lost(format!("{name} (an effect rack with chains side by side)")),
                    }
                }
                "PluginDevice" | "AuPluginDevice" => self.plugin(n, &name, Chain { on, ..c }),
                _ if tag.starts_with("Midi") || tag == "MxDeviceMidiEffect" => {
                    if on {
                        self.b.lost(format!("{name} (a MIDI effect)"));
                    }
                }
                _ => match live::device(n, self.b.d.project.bpm) {
                    Some(dev) => self.effect(n, dev, &name, on, c),
                    None => self.b.lost(name),
                },
            }
        }
    }

    fn effect(&mut self, n: N<'a>, dev: live::Dev, name: &str, on: bool, c: Chain) {
        if !c.whole {
            return self.b.lost(format!("{name} (on one chain of a rack)"));
        }
        let Some(mut slot) = self.b.device(dev.id, &dev.set) else { return };
        slot.enabled = on;
        let id = slot.id;
        let Some(desc) = builtin::find(dev.id) else { return };
        for w in dev.without {
            self.b.lost(format!("{name}: {w}"));
        }
        for (target, param, law) in dev.links {
            let Some(i) = param_index(desc, &param) else { continue };
            let d = &desc.params[i];
            self.target(Some(&target), Target::Param { track: c.track, plugin: id, index: i as u32 }, move |v| builtin::to_norm(d, law(v) as f32) as f32);
        }
        if builtin::takes_sidechain(dev.id) && flag(n, "SideChain/OnOff") {
            let from = val(n, "SideChain/RoutedInput/Routable/Target").and_then(|t| t.strip_prefix("AudioIn/Track.")).and_then(|t| t.split('/').next());
            self.keyed.extend(from.map(|f| (id, f)));
        }
        self.insert(slot, c.track);
    }

    fn insert(&mut self, slot: PluginSlot, track: Option<u64>) {
        match track {
            None => self.b.d.project.master_fx.push(slot),
            Some(t) => if let Some(t) = self.b.d.project.track_mut(t) { t.fx.push(slot) },
        }
    }

    /// An instrument or drum rack: every chain plays in its own slots.
    fn rack(&mut self, n: N<'a>, c: Chain) {
        let branches: Vec<N> = items(n, "Branches").collect();
        let one = branches.len() == 1;
        for b in branches {
            let Some(d) = devices_of(b) else { continue };
            let mix = child(b, "MixerDevice");
            let get = |p: &str, or: f64| mix.and_then(|m| manual(m, p)).unwrap_or(or);
            let mut k = Chain {
                volume: c.volume * gain(get("Volume", 1.0)),
                pan: (c.pan + get("Panorama", 0.0) as f32).clamp(-1.0, 1.0),
                on: c.on && get("Speaker", 1.0) != 0.0,
                whole: c.whole && one,
                ..c
            };
            if let Some(i) = child(b, "BranchInfo") {
                // a drum pad: one key, playing its devices at theirs
                let key = 128 - number(i, "ReceivingNote").unwrap_or(92.0) as i32;
                if (0..128).contains(&key) {
                    if key < c.keys.0 as i32 || key > c.keys.1 as i32 {
                        continue;
                    }
                    k.keys = (key as u8, key as u8);
                    k.shift += number(i, "SendingNote").unwrap_or(60.0).clamp(0.0, 127.0) as i32 - key;
                }
                k.whole = false;
                if number(i, "ChokeGroup").is_some_and(|g| g > 0.0) {
                    self.b.lost("choke groups of a drum rack");
                }
            } else if let Some(z) = at(b, "ZoneSettings/KeyRange") {
                let lo = number(z, "Min").unwrap_or(0.0) as i32;
                let hi = number(z, "Max").unwrap_or(127.0) as i32;
                k.keys = (lo.clamp(c.keys.0 as i32, 127) as u8, hi.clamp(0, c.keys.1 as i32) as u8);
                if k.keys.0 > k.keys.1 {
                    continue;
                }
            }
            self.chain(d, k);
        }
    }

    /// Give a new rack slot the mix and keys of its chain.
    fn place(s: &mut InstSlot, c: &Chain, keys: (u8, u8)) {
        s.enabled = c.on;
        s.volume = c.volume;
        s.pan = c.pan;
        s.transpose = c.shift;
        // (the keys are the ones played, before any transposing)
        (s.key_lo, s.key_hi) = (keys.0.max(c.keys.0), keys.1.min(c.keys.1));
    }

    fn sampler(&mut self, n: N<'a>, c: Chain) {
        let Some(track) = c.track else { return };
        let parts: Vec<N> = items(n, "Player/MultiSampleMap/SampleParts").filter(|p| p.has_tag_name("MultiSamplePart")).collect();
        let mode = number(n, "Globals/PlaybackMode").or(number(n, "Player/PlaybackMode")).unwrap_or(0.0) as i64;
        let simpler = n.has_tag_name("OriginalSimpler");
        if parts.len() > MAX_ZONES {
            self.b.warn(format!("only the first {MAX_ZONES} samples of a Sampler were brought over"));
        }
        let whole_velocity = |p: &N| number(*p, "VelocityRange/Min").unwrap_or(1.0) <= 1.0 && number(*p, "VelocityRange/Max").unwrap_or(127.0) >= 127.0;
        if parts.iter().any(|p| !whole_velocity(p)) {
            self.b.lost("velocity ranges of a Sampler (all its layers play)");
        }
        for p in parts.iter().take(MAX_ZONES) {
            let Some(r) = child(*p, "SampleRef") else { continue };
            let Some(Ok(m)) = sample_key(r).and_then(|k| self.b.audio.get(&k)).cloned() else { continue };
            // the part's own keys are the ones it hears, after transposing
            let key = |path: &str, or: f64| (number(*p, path).unwrap_or(or) as i32 - c.shift).clamp(-1, 128);
            let (lo, hi) = (key("KeyRange/Min", 0.0), key("KeyRange/Max", 127.0));
            if hi < 0 || lo > 127 || lo > hi {
                continue;
            }
            let keys = (lo.max(0) as u8, hi.min(127) as u8);
            if keys.0 > c.keys.1 || keys.1 < c.keys.0 {
                continue;
            }
            let Some(s) = self.b.add_instrument(track, InstKind::Sampler(Box::default())) else { return };
            Self::place(s, &c, keys);
            let sid = s.id;
            let root = number(*p, "RootKey").unwrap_or(60.0).clamp(0.0, 127.0);
            self.b.d.load_sample_into(track, Some(sid), m.buf.clone(), &m.name, m.path.clone(), Some((root as u8, 0.0)));
            let secs = m.buf.len() as f64 / m.buf.sample_rate.max(1) as f64;
            let slices = if mode == 2 && parts.len() == 1 { slices(*p, secs) } else { Vec::new() };
            if !slices.is_empty() {
                self.sliced.insert(track);
            }
            let Some(smp) = self.b.d.project.track_mut(track).and_then(|t| t.instruments.iter_mut().find(|s| s.id == sid)).and_then(|s| s.sampler_mut()) else { continue };
            let s = &mut smp.settings;
            s.transpose = manual(n, "Pitch/TransposeKey").unwrap_or(0.0).clamp(-48.0, 48.0) as i32;
            s.fine_cents = (manual(n, "Pitch/TransposeFine").unwrap_or(0.0) + number(*p, "Detune").unwrap_or(0.0)).clamp(-100.0, 100.0);
            s.keytrack = number(*p, "TuneScale").is_none_or(|v| v > 0.0);
            let level = number(*p, "Volume").unwrap_or(1.0).max(1e-4);
            s.volume_db = (20.0 * level.log10() + manual(n, "VolumeAndPan/Volume").unwrap_or(0.0)).clamp(-60.0, 24.0);
            s.pan = (number(*p, "Panorama").unwrap_or(0.0) + manual(n, "VolumeAndPan/Panorama").unwrap_or(0.0)).clamp(-1.0, 1.0);
            s.vel_sens = manual(n, "VolumeAndPan/VolumeVelScale").unwrap_or(s.vel_sens).clamp(0.0, 1.0);
            s.reverse = flag(n, "Player/Reverse");
            // positions are in frames of the file
            let frames = number(r, "DefaultDuration").filter(|f| *f > 0.0).unwrap_or(secs * number(r, "DefaultSampleRate").filter(|x| *x > 0.0).unwrap_or(44_100.0)).max(1.0);
            let (a, b) = (number(*p, "SampleStart").unwrap_or(0.0), number(*p, "SampleEnd").unwrap_or(frames));
            let (a, b) = if b > a && a >= 0.0 { (a, b.min(frames)) } else { (0.0, frames) };
            let of = |path: &str, or: f64| if simpler && mode == 0 { manual(n, path).unwrap_or(or).clamp(0.0, 1.0) } else { or };
            let from = a + of("Player/LoopModulators/SampleStart", 0.0) * (b - a);
            let to = (from + of("Player/LoopModulators/SampleLength", 1.0) * (b - a)).min(b);
            (s.start, s.end) = ((from / frames).clamp(0.0, 1.0), (to / frames).clamp(0.0, 1.0));
            if s.end - s.start < 1e-6 {
                (s.start, s.end) = (0.0, 1.0);
            }
            if simpler && mode == 0 && flag(n, "Player/LoopModulators/LoopOn") {
                s.loop_mode = LoopMode::Forward;
                (s.loop_start, s.loop_end) = (1.0 - of("Player/LoopModulators/LoopLength", 1.0), 1.0);
            } else if let (false, Some(l), Some(e), Some(m)) = (simpler, number(*p, "SustainLoop/Start"), number(*p, "SustainLoop/End"), number(*p, "SustainLoop/Mode")) {
                if (1.0..3.0).contains(&m) && e > l && to > from {
                    s.loop_mode = if m == 2.0 { LoopMode::PingPong } else { LoopMode::Forward };
                    (s.loop_start, s.loop_end) = (((l - from) / (to - from)).clamp(0.0, 1.0), ((e - from) / (to - from)).clamp(0.0, 1.0));
                }
            }
            if s.loop_end - s.loop_start < 1e-6 {
                (s.loop_mode, s.loop_start, s.loop_end) = (LoopMode::Off, 0.0, 1.0);
            }
            if simpler && mode == 1 {
                s.one_shot = manual(n, "VolumeAndPan/OneShotEnvelope/SustainMode").unwrap_or(0.0) == 0.0;
                s.attack_ms = manual(n, "VolumeAndPan/OneShotEnvelope/FadeInTime").unwrap_or(0.0).clamp(0.0, 10_000.0);
                s.release_ms = manual(n, "VolumeAndPan/OneShotEnvelope/FadeOutTime").unwrap_or(5.0).clamp(1.0, 10_000.0);
            } else if let Some(e) = at(n, "VolumeAndPan/Envelope") {
                let ms = |p: &str, or: f64| manual(e, p).unwrap_or(or).clamp(0.0, 60_000.0);
                s.attack_ms = ms("AttackTime", 0.0);
                s.decay_ms = ms("DecayTime", 0.0);
                s.sustain = manual(e, "SustainLevel").unwrap_or(1.0).clamp(0.0, 1.0);
                s.release_ms = ms("ReleaseTime", 40.0).max(1.0);
            }
            let voices = [1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 20, 24, 32];
            if let Some(v) = number(n, "Globals/NumVoices") {
                s.max_voices = voices[(v.max(0.0) as usize).min(voices.len() - 1)];
                s.cut_itself = s.max_voices == 1;
            }
            let mut other_filter = false;
            if let (true, Some(f)) = (flag(n, "Filter/IsOn"), at(n, "Filter/Slot/Value/SimplerFilter")) {
                let modes = [FilterMode::LowPass, FilterMode::HighPass, FilterMode::BandPass];
                match modes.get(manual(f, "Type").or(manual(f, "LegacyType")).unwrap_or(0.0) as usize) {
                    Some(m) => {
                        s.filter.on = true;
                        s.filter.mode = *m;
                        s.filter.cutoff_hz = manual(f, "Freq").unwrap_or(20_000.0).clamp(20.0, 20_000.0);
                        s.filter.reso = (manual(f, "Res").unwrap_or(0.0) / 1.25).clamp(0.0, 1.0);
                    }
                    None => other_filter = true,
                }
            }
            if !slices.is_empty() {
                // the notes pick the slices, all at the sample's own pitch
                s.root = 60.0;
                s.syllables = slices;
                (s.start, s.end) = (0.0, 1.0);
            }
            if other_filter {
                self.b.lost("a notch or morph filter of a Simpler");
            }
        }
    }

    fn plugin(&mut self, n: N<'a>, name: &str, c: Chain) {
        let d = child(n, "PluginDesc");
        let (want, state) = if let Some(v) = d.and_then(|d| child(d, "Vst3PluginInfo")) {
            let p = at(v, "Preset/Vst3Preset");
            let uid = child(v, "Uid").or(p.and_then(|p| child(p, "Uid")));
            let id = uid.map(|u| (0..4).filter_map(|i| number(u, &format!("Fields.{i}"))).map(|f| format!("{:08x}", f as i64 as u32)).collect::<String>()).unwrap_or_default();
            let hex = |t: &str| p.and_then(|p| child(p, t)).and_then(|x| x.text()).and_then(hex_bytes).unwrap_or_default();
            let comp = hex("ProcessorState");
            let state = (!comp.is_empty()).then(|| State::Vst3(comp, hex("ControllerState")));
            (Want { format: Format::Vst3, id, name: val(v, "Name").unwrap_or(name).to_string() }, state)
        } else if let Some(v) = d.and_then(|d| child(d, "VstPluginInfo")) {
            let p = at(v, "Preset/VstPreset");
            let chunk = p.and_then(|p| child(p, "Buffer")).and_then(|b| b.text()).and_then(hex_bytes).filter(|b| !b.is_empty());
            // (the four letters of an .fxp file: 'FPCh' is one program, 'FBCh' the bank)
            let bank = p.and_then(|p| number(p, "Type")) != Some(0x4650_4368 as f64);
            (Want { format: Format::Vst2, id: String::new(), name: val(v, "PlugName").unwrap_or(name).to_string() }, chunk.map(|chunk| State::Vst2 { chunk, bank }))
        } else {
            return self.b.lost(format!("{name} (an Audio Unit)"));
        };
        let Some(mut slot) = self.b.plugin(&want, state.as_ref()) else { return };
        slot.enabled = c.on;
        let plugin = slot.plugin.clone();
        let is_inst = plugin.lock().is_instrument();
        let rack = is_inst && c.track.and_then(|t| self.b.d.project.track(t)).is_some_and(|t| t.kind == TrackKind::Instrument);
        let id = if rack {
            let Some(s) = self.b.add_instrument(c.track.unwrap(), InstKind::Plugin(slot)) else { return };
            Self::place(s, &c, c.keys);
            s.id
        } else if !c.whole {
            return self.b.lost(format!("{name} (on one chain of a rack)"));
        } else {
            let id = slot.id;
            self.insert(slot, c.track);
            id
        };
        // automated parameters: by number, else by name
        let mut known: Option<Vec<(Option<u32>, String)>> = None;
        for p in items(n, "ParameterList") {
            let Some(t) = target_id(p, "ParameterValue").filter(|t| self.automated.contains(t)) else { continue };
            let known = known.get_or_insert_with(|| {
                let mut p = plugin.lock();
                (0..p.param_count()).map(|i| (p.param_id(i), p.param_info(i).map(|x| x.name).unwrap_or_default())).collect()
            });
            let want = number(p, "ParameterId").filter(|v| *v >= 0.0).map(|v| v as u32);
            let label = val(p, "ParameterName").unwrap_or_default();
            let hit = known.iter().position(|k| want.is_some() && k.0 == want).or_else(|| known.iter().position(|k| !label.is_empty() && k.1 == label));
            let Some(i) = hit else {
                self.b.lost(format!("automation of {} {label}", want_name(name)));
                continue;
            };
            let range = |e: &str, or: f64| number(p, &format!("ParameterValue/MidiControllerRange/{e}")).unwrap_or(or);
            let (lo, hi) = (range("Min", 0.0), range("Max", 1.0));
            let (lo, hi) = if hi > lo { (lo, hi) } else { (0.0, 1.0) };
            self.target(Some(t), Target::Param { track: c.track, plugin: id, index: i as u32 }, move |v| ((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32);
        }
    }

    fn clips(&mut self, n: N<'a>, tid: u64) {
        let seq = "DeviceChain/MainSequencer";
        for p in ["ClipTimeable/ArrangerAutomation/Events", "Sample/ArrangerAutomation/Events"] {
            for c in items(n, &format!("{seq}/{p}")) {
                self.clip(c, tid, None);
            }
        }
        let rows = self.b.d.project.session.scenes.len();
        for (i, s) in items(n, &format!("{seq}/ClipSlotList")).filter(|s| s.has_tag_name("ClipSlot")).take(MAX_SCENES).enumerate() {
            for c in items(s, "ClipSlot/Value").chain(items(s, "Value")) {
                for _ in rows.max(self.b.d.project.session.scenes.len())..i + 1 {
                    self.b.scene("");
                }
                self.clip(c, tid, Some(i));
            }
        }
    }

    fn clip(&mut self, n: N<'a>, tid: u64, row: Option<usize>) {
        let midi = n.has_tag_name("MidiClip");
        let kind = self.b.d.project.track(tid).map(|t| t.kind);
        if !(midi && kind == Some(TrackKind::Instrument) || n.has_tag_name("AudioClip") && kind == Some(TrackKind::Audio)) {
            return;
        }
        if items(n, "Envelopes/Envelopes").next().is_some() {
            self.b.lost("an envelope inside a clip");
        }
        let get = |p: &str, or: f64| number(n, p).unwrap_or(or);
        let warped = midi || get("IsWarped", 1.0) != 0.0;
        // without warping the times are seconds of the sample, and tuning it changes its speed
        let semis = (get("PitchCoarse", 0.0) + get("PitchFine", 0.0) / 100.0).clamp(-48.0, 48.0);
        let ratio = 2f64.powf(semis / 12.0);
        let scale = if warped { 1.0 } else { 1.0 / ratio };
        let (ls, le) = (get("Loop/LoopStart", 0.0) * scale, get("Loop/LoopEnd", 4.0) * scale);
        let looped = get("Loop/LoopOn", 0.0) != 0.0 && le > ls;
        let from = if looped { ls + get("Loop/StartRelative", 0.0) * scale } else { ls };
        let muted = get("Disabled", 0.0) != 0.0;
        let name = val(n, "Name").unwrap_or_default().to_string();
        let t = &self.b.tempo;
        let list = match row {
            None => {
                let start = get("CurrentStart", attr(n, "Time").unwrap_or(0.0)).max(0.0);
                let end = get("CurrentEnd", start).min(MAX_BEATS);
                passes(t, start, end, from, looped.then_some((ls, le)), !warped)
            }
            Some(_) => {
                let f = Frame { o: 0.0, zero: ls, secs: !warped };
                vec![(f, 0.0, f.beat(t, le).min(MAX_BEATS))]
            }
        };
        let slot = row.map(|r| (r, slot_settings(n, looped, list[0].2)));
        if midi {
            let sliced = self.sliced.contains(&tid) && self.b.d.project.track(tid).is_some_and(|t| t.instruments.len() == 1);
            let notes = notes(n, sliced);
            if items(n, "Notes/PerNoteEventStore/EventLists").next().is_some() {
                self.b.lost("expression inside notes");
            }
            let mut pattern = 0;
            for (f, a, b) in list {
                self.b.midi(tid, slot.clone(), &name, &notes, &mut pattern, f, a, b, muted);
            }
            return;
        }
        let Some(sound) = child(n, "SampleRef").and_then(sample_key) else { return };
        let tape = !warped || get("WarpMode", 0.0) == 3.0;
        let mut warp: Vec<(f64, f64)> = items(n, "WarpMarkers").filter_map(|m| Some((attr(m, "BeatTime")?, attr(m, "SecTime")?))).collect();
        warp.sort_by(|a, b| a.0.total_cmp(&b.0));
        warp.dedup_by(|b, a| b.0 - a.0 < 1e-9);
        if warped && warp.len() < 2 {
            // one marker at most: at the song's tempo
            let (b, s) = warp.first().copied().unwrap_or((0.0, 0.0));
            warp = vec![(b, s), (b + 1.0, s + 60.0 / self.b.d.project.bpm)];
        }
        let knots: Vec<f64> = if warped { warp.iter().map(|w| w.0).collect() } else { Vec::new() };
        let (last, first) = (list.len() - 1, list[0].1);
        for (i, (f, a, b)) in list.into_iter().enumerate() {
            let u = Use {
                track: tid,
                slot: slot.clone(),
                sound: sound.clone(),
                name: name.clone(),
                start: a,
                len: b - a,
                points: Vec::new(),
                fit: if tape { Fit::Tape } else { Fit::Pitch(ratio) },
                gain: gain(get("SampleVolume", 1.0)),
                fade_in: if a <= first { get("Fades/FadeInLength", 0.0) } else { 0.0 },
                fade_out: if i == last { get("Fades/FadeOutLength", 0.0) } else { 0.0 },
                muted,
            };
            if warped {
                self.b.audio_use(u, f, &|x| line_at(&warp, x), &knots);
            } else {
                self.b.audio_use(u, f, &|x| x * ratio, &[]);
            }
        }
    }

    fn envelopes(&mut self, n: N<'a>) {
        for e in items(n, "AutomationEnvelopes/Envelopes") {
            let Some(id) = val(e, "EnvelopeTarget/PointeeId") else { continue };
            let ev = envelope(e);
            // (a line that never changes says nothing the setting doesn't)
            if ev.len() < 2 {
                continue;
            }
            let Some((target, law)) = self.targets.get(id) else {
                if ["Tempo", "TimeSignature"].iter().all(|p| target_id(n, &format!("DeviceChain/Mixer/{p}")) != Some(id)) {
                    self.b.lost("automation of something that wasn't brought over");
                }
                continue;
            };
            let points = ev.iter().filter_map(|(beat, x)| {
                let c = |a: &str| attr(*x, a).map(|v| (v.clamp(-10.0, 10.0) * 1000.0).round() as i16);
                let ease = match (c("CurveControl1X"), c("CurveControl1Y"), c("CurveControl2X"), c("CurveControl2Y")) {
                    _ if !x.has_tag_name("FloatEvent") => Ease::Hold,
                    (Some(a), Some(b), Some(c), Some(d)) if (a, b, c, d) != (500, 500, 500, 500) => Ease::Curve([a.clamp(0, 1000), b, c.clamp(0, 1000), d]),
                    _ => Ease::Auto,
                };
                Some(Point { beat: *beat, value: law(attr(*x, "Value")?), curve: 0.0, ease })
            });
            let (target, points) = (*target, points.collect());
            self.b.lane(target, points);
        }
    }
}

fn want_name(s: &str) -> &str {
    if s.is_empty() { "a plugin" } else { s }
}

/// The devices of a rack's chain (the element between depends on the kind of rack).
fn devices_of(branch: N) -> Option<N> {
    child(branch, "DeviceChain")?.children().find_map(|c| child(c, "Devices"))
}

fn color(n: N) -> Option<[u8; 3]> {
    let c = number(n, "Color").or(number(n, "ColorIndex"))?;
    let [_, r, g, b] = COLORS.get(c.max(0.0) as usize)?.to_be_bytes();
    Some([r, g, b])
}

/// A clip's notes in beats, sorted; those of a sliced sample pick its slices.
fn notes(clip: N, sliced: bool) -> Vec<Note> {
    let mut out = Vec::new();
    for k in items(clip, "Notes/KeyTracks") {
        let Some(key) = number(k, "MidiKey").filter(|k| (0.0..=127.0).contains(k)) else { continue };
        for e in items(k, "Notes") {
            let (Some(start), Some(len)) = (attr(e, "Time"), attr(e, "Duration")) else { continue };
            if attr(e, "IsEnabled") == Some(0.0) || len <= 0.0 || out.len() >= MAX_NOTES {
                continue;
            }
            let mut note = Note { start, len, key: key as u8, vel: attr(e, "Velocity").unwrap_or(100.0).round().clamp(1.0, 127.0) as u8, ..Default::default() };
            if sliced {
                let Ok(s) = u8::try_from(key as i64 - SLICE_KEY + 1) else { continue };
                if s == 0 {
                    continue;
                }
                (note.key, note.syl) = (60, s);
            }
            out.push(note);
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// The slices of a sliced sample, as parts of the whole.
fn slices(part: N, secs: f64) -> Vec<Syllable> {
    let list = |name: &str| -> Vec<f64> { items(part, name).filter_map(|p| Some(attr(p, "TimeInSeconds")? / secs.max(1e-6))).collect() };
    let style = number(part, "SlicingStyle").unwrap_or(0.0) as i64;
    let mut at = match style {
        1 => list("BeatSlicePoints"),
        2 => {
            let n = number(part, "SlicingRegions").unwrap_or(8.0).clamp(1.0, 128.0) as usize;
            (0..n).map(|k| k as f64 / n as f64).collect()
        }
        3 => list("ManualSlicePoints"),
        _ => list("SlicePoints"),
    };
    if at.is_empty() {
        at = list("SlicePoints");
    }
    at.retain(|x| (0.0..1.0).contains(x));
    at.sort_by(f64::total_cmp);
    at.dedup_by(|b, a| *b - *a < 1e-6);
    // sound before the first point is a slice too
    if at.first().is_none_or(|f| f * secs > 0.05) {
        at.insert(0, 0.0);
    }
    at.truncate(128 - SLICE_KEY as usize);
    let end = at[1..].iter().copied().chain([1.0]);
    at.iter().zip(end).map(|(a, b)| Syllable { start: *a, end: b, text: String::new() }).collect()
}

fn slot_settings(n: N, looped: bool, len: f64) -> SlotSettings {
    let get = |p: &str| number(n, p).unwrap_or(0.0);
    let mut s = SlotSettings {
        mode: *LaunchMode::ALL.get(get("LaunchMode") as usize).unwrap_or(&LaunchMode::Trigger),
        quantum: quantum(get("LaunchQuantisation") as i64),
        legato: get("Legato") != 0.0,
        ..Default::default()
    };
    if get("FollowAction/FollowActionEnabled") != 0.0 {
        let act = |p: &str| *FollowAction::ALL.get(get(p) as usize).unwrap_or(&FollowAction::None);
        (s.follow_a, s.follow_b) = (act("FollowAction/FollowActionA"), act("FollowAction/FollowActionB"));
        let (a, b) = (get("FollowAction/FollowChanceA").max(0.0), get("FollowAction/FollowChanceB").max(0.0));
        s.chance_a = if a + b > 0.0 { (a / (a + b) * 100.0).round() as u8 } else { 100 };
        s.follow_beats = if get("FollowAction/IsLinked") != 0.0 { (get("FollowAction/LoopIterations").clamp(1.0, 1000.0) * len).max(0.0) } else { get("FollowAction/FollowTime").clamp(0.0, MAX_BEATS) };
        s.jump = (get("FollowAction/JumpIndexA") - 1.0).clamp(0.0, MAX_SCENES as f64) as usize;
    } else if !looped {
        // it plays once
        s.follow_a = FollowAction::Stop;
    }
    s
}
