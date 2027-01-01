//! Import FL Studio projects (.flp) as a new Karvus project.
//!
//! The file reader (`parse`) is a port of DawVert's FLP parser (GPL-3.0-or-later). The
//! conversion follows DawVert's FLP input plugin where it can:
//! - each sampler / plugin channel of the channel rack becomes an instrument track;
//! - a pattern placed on the playlist becomes one MIDI clip on the track of each channel it
//!   has notes for. Copies of one pattern are linked (same `Clip::pattern`);
//! - audio clips become audio clips on one audio track per channel;
//! - layer channels send their notes to their children;
//! - slide notes stay slide notes.
//!
//! - the mixer: each insert that something plays into becomes a group track (FL's fader
//!   curve, pan, routes as the group's output plus sends), with its effects: VST / CLAP
//!   plugins that are installed, and FL's own effects that Karvus has an engine for
//!   (`natives`, devices in `plugins::builtin::fl`). The Master's effects go on the master.
//!
//! What has no Karvus counterpart yet (most of FL's native synths and effects, automation
//! clips) is skipped and listed in the warnings.

pub mod natives;
pub mod parse;

use super::project::{AudioClip, Clip, ClipData, InstKind, Note, PluginSlot, TrackKind, TrackSend};
use super::sampler::LoopMode;
use super::DawState;
use crate::audio::AudioBuf;
use crate::plugins::db::{format_rank, PluginDb};
use crate::plugins::Format;
use anyhow::Result;
use parse::{channel_gain, fader_gain, Channel, Flp, Slot};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn is_flp(p: &Path) -> bool {
    p.extension().map(|e| e.eq_ignore_ascii_case("flp")).unwrap_or(false)
}

pub fn read(path: &Path) -> Result<Flp> {
    parse::parse(&std::fs::read(path)?)
}

/// Strip FL's path placeholders and turn the path into something we can look for.
fn clean_sample_path(s: &str) -> String {
    let mut s = s.to_string();
    for p in ["%FLStudioFactoryData%", "%FLStudioUserData%", "%FLStudioData%", "%USERPROFILE%"] {
        if let Some(rest) = s.strip_prefix(p) {
            s = rest.to_string();
        }
    }
    s.replace('\\', "/")
}

fn file_name(fl_path: &str) -> String {
    clean_sample_path(fl_path).rsplit('/').next().unwrap_or_default().to_string()
}

/// Finds samples by file name under the project's folder (projects save Windows paths).
pub(in crate::daw) struct SampleFinder {
    dir: PathBuf,
    index: Option<HashMap<String, PathBuf>>,
}

impl SampleFinder {
    pub(in crate::daw) fn new(dir: &Path) -> Self {
        Self { dir: dir.to_path_buf(), index: None }
    }

    fn index(&mut self) -> &HashMap<String, PathBuf> {
        self.index.get_or_insert_with(|| {
            let mut m = HashMap::new();
            let mut stack = vec![(self.dir.clone(), 0)];
            let mut seen = 0;
            while let Some((d, depth)) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&d) else { continue };
                for e in rd.flatten() {
                    seen += 1;
                    if seen > 50_000 {
                        return m;
                    }
                    let p = e.path();
                    if p.is_dir() {
                        if depth < 5 {
                            stack.push((p, depth + 1));
                        }
                    } else if let Some(n) = p.file_name() {
                        m.entry(n.to_string_lossy().to_lowercase()).or_insert(p);
                    }
                }
            }
            m
        })
    }

    pub(in crate::daw) fn find(&mut self, fl_path: &str) -> Option<PathBuf> {
        let clean = clean_sample_path(fl_path);
        let as_is = PathBuf::from(&clean);
        // (a path from a project may not make us reach for another machine)
        if crate::platform::is_network_path(&as_is) {
            let name = clean.rsplit('/').next()?.to_lowercase();
            return self.index().get(&name).cloned();
        }
        if as_is.is_absolute() && as_is.is_file() {
            return Some(as_is);
        }
        let rel = self.dir.join(clean.trim_start_matches('/'));
        if rel.is_file() {
            return Some(rel);
        }
        let name = clean.rsplit('/').next()?.to_lowercase();
        self.index().get(&name).cloned()
    }
}

/// The installed plugin that best matches an FL wrapper (CLAP id, else the name).
fn match_plugin(db: &mut PluginDb, w: &parse::Wrapper) -> Option<crate::plugins::PluginRef> {
    let entries = db.entries();
    if !w.clap_id.is_empty() {
        if let Some(e) = entries.iter().find(|e| e.r.format == Format::Clap && e.r.sub_id.as_deref() == Some(w.clap_id.as_str())) {
            return Some(e.r.clone());
        }
    }
    let name = w.name.trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    let mut hits: Vec<_> = entries.iter().filter(|e| e.r.name.trim().to_lowercase() == name).collect();
    // a VST2 chunk only loads into the VST2 build
    hits.sort_by_key(|e| (!(w.vst2_chunk.is_some() && e.r.format == Format::Vst2), format_rank(e.r.format)));
    hits.first().map(|e| e.r.clone())
}

/// A channel volume (0..1) as a linear gain, with FL's curve; FL's default (0.78) plays at unity.
fn channel_volume(v: f64) -> f32 {
    (channel_gain(v) / channel_gain(0.78125)).clamp(0.0, 4.0) as f32
}

/// A mixer slot's effect as a Karvus FX slot: an installed VST / CLAP plugin, or the Karvus
/// engine for an FL effect. `None` (and a note in `missing`) when there is neither.
fn load_slot(d: &mut DawState, s: &Slot, db: Option<&mut PluginDb>, warnings: &mut Vec<String>, missing: &mut Vec<String>) -> Option<PluginSlot> {
    let mut slot = if let Some(w) = &s.wrapper {
        let Some(r) = db.and_then(|db| match_plugin(db, w)) else {
            missing.push(if w.name.is_empty() { "?".into() } else { w.name.clone() });
            return None;
        };
        let slot = match d.load_plugin(&r) {
            Ok(sl) => sl,
            Err(e) => {
                warnings.push(format!("could not load {}: {e}", r.name));
                return None;
            }
        };
        if let Some(chunk) = &w.vst2_chunk {
            if r.format == Format::Vst2 && !slot.plugin.lock().load_state(chunk) {
                warnings.push(format!("could not restore the {} preset", w.name));
            }
        }
        slot
    } else {
        let Some(n) = natives::effect(s) else {
            missing.push(s.plugin.clone());
            return None;
        };
        let desc = crate::plugins::builtin::find(n.id)?;
        let slot = match d.load_plugin(&crate::plugins::builtin::plugin_ref(&desc)) {
            Ok(sl) => sl,
            Err(e) => {
                warnings.push(format!("could not load {}: {e}", desc.name));
                return None;
            }
        };
        if let Some(sh) = &slot.builtin {
            for (i, v) in n.params.iter().enumerate() {
                sh.set(i, *v);
            }
        }
        if !n.data.is_empty() {
            let mut p = slot.plugin.lock();
            let st = p.save_state().and_then(|s| crate::plugins::builtin::state_with_data(&s, &n.data));
            if !st.is_some_and(|s| p.load_state(&s)) {
                warnings.push(format!("could not load the data of {}", desc.name));
            }
        }
        slot
    };
    slot.enabled = s.enabled;
    slot.mix = s.mix as f32;
    if !s.name.is_empty() && s.name != s.plugin {
        slot.name = s.name.clone();
    }
    Some(slot)
}

/// FL's mixer as group tracks: `chan_tracks` maps channels to the tracks made for them.
fn import_mixer(d: &mut DawState, f: &Flp, chan_tracks: &[(u32, u64)], mut db: Option<&mut PluginDb>, warnings: &mut Vec<String>) {
    let n = f.mixer.len();
    if n == 0 {
        return;
    }
    let routes = |i: usize| -> Vec<usize> {
        match &f.mixer[i].routes {
            Some(r) => r.iter().map(|&t| t as usize).filter(|&t| t < n && t != i).collect(),
            None => vec![0],
        }
    };
    // the inserts something plays into, and everything they route to
    let mut used = vec![false; n];
    let mut stack: Vec<usize> = chan_tracks.iter().filter(|(_, t)| d.project.track(*t).is_some()).filter_map(|(c, _)| f.channels.get(c)).map(|c| c.mixer_track as usize).filter(|&i| i < n).collect();
    while let Some(i) = stack.pop() {
        if !std::mem::replace(&mut used[i], true) {
            stack.extend(routes(i));
        }
    }
    let mut missing: Vec<String> = Vec::new();
    let mut group: HashMap<usize, u64> = HashMap::new();
    for i in 1..n {
        if !used[i] {
            continue;
        }
        let ins = &f.mixer[i];
        let name: String = if ins.name.is_empty() { format!("Insert {i}") } else { ins.name.chars().take(24).collect() };
        let gid = d.project.add_track(TrackKind::Group, &name);
        let mut fx = Vec::new();
        let mut slots: Vec<&Slot> = ins.slots.iter().collect();
        slots.sort_by_key(|s| s.index);
        for s in slots {
            if let Some(sl) = load_slot(d, s, db.as_deref_mut(), warnings, &mut missing) {
                fx.push(sl);
            }
        }
        if let Some(t) = d.project.track_mut(gid) {
            t.volume = fader_gain(ins.volume).clamp(0.0, 2.0) as f32;
            t.pan = ins.pan as f32;
            t.fx = fx;
        }
        group.insert(i, gid);
    }
    // routes: the Master or the first insert is the group's output, the others are sends
    for (&i, &gid) in &group {
        let rs = routes(i);
        if rs.is_empty() {
            if let Some(t) = d.project.track_mut(gid) {
                t.mute = true; // routed nowhere: silent in FL too
            }
            continue;
        }
        let out = if rs.contains(&0) { None } else { rs.first().and_then(|r| group.get(r).copied()) };
        d.project.set_parent(gid, out);
        for &r in &rs {
            let Some(&to) = group.get(&r) else { continue };
            if Some(to) == out {
                continue;
            }
            let level = f.mixer[i].route_levels.get(&(r as u32)).copied().unwrap_or(0.8);
            let id = d.project.new_id();
            if let Some(t) = d.project.track_mut(gid) {
                t.sends.push(TrackSend { id, to, amount: fader_gain(level) as f32, pre: false, enabled: true });
            }
        }
    }
    for &(c, tid) in chan_tracks {
        let Some(ch) = f.channels.get(&c) else { continue };
        if let Some(&g) = group.get(&(ch.mixer_track as usize)) {
            d.project.set_parent(tid, Some(g));
        }
    }
    // the Master
    let m = &f.mixer[0];
    d.project.master_volume = fader_gain(m.volume).clamp(0.0, 2.0) as f32;
    let mut slots: Vec<&Slot> = m.slots.iter().collect();
    slots.sort_by_key(|s| s.index);
    for s in slots {
        if let Some(sl) = load_slot(d, s, db.as_deref_mut(), warnings, &mut missing) {
            d.project.master_fx.push(sl);
        }
    }
    missing.sort();
    missing.dedup();
    if !missing.is_empty() {
        warnings.push(format!("mixer effects skipped (plugin not installed, or no Karvus engine for it yet): {}", missing.join(", ")));
    }
}

fn ticks_to_beats(t: f64, ppq: u32) -> f64 {
    t / ppq.max(1) as f64
}

/// Import `path` as the current project. Returns warnings (things that were skipped or
/// not found).
pub fn import(d: &mut DawState, path: &Path, mut db: Option<&mut PluginDb>) -> Result<Vec<String>> {
    let f = read(path)?;
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let sr = d.engine.sample_rate();
    let mut warnings = Vec::new();
    let ppq = f.ppq;

    d.new_project();
    let old = std::mem::take(&mut d.project);
    d.bury_project(old);
    d.project.bpm = if f.tempo > 10.0 && f.tempo < 1000.0 { f.tempo } else { 140.0 };
    d.project.beats_per_bar = f.numerator.clamp(1, 32);
    d.project.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    // not a .karvus file yet: Save asks where to put it
    d.project.path = None;

    let mut finder = SampleFinder::new(&dir);
    let mut missing: Vec<String> = Vec::new();
    let mut audio_cache: HashMap<PathBuf, Option<Arc<AudioBuf>>> = HashMap::new();
    let mut load = |p: &Path, warnings: &mut Vec<String>| -> Option<Arc<AudioBuf>> {
        audio_cache
            .entry(p.to_path_buf())
            .or_insert_with(|| match DawState::load_audio(p, sr) {
                Ok((b, _)) => Some(b),
                Err(e) => {
                    warnings.push(format!("could not load {}: {e}", p.display()));
                    None
                }
            })
            .clone()
    };

    // ---------------------------------------------------------------- channels -> tracks
    let label = |c: &Channel, i: u32| -> String {
        let n = if !c.name.is_empty() {
            c.name.clone()
        } else if let Some(s) = &c.sample {
            let f = file_name(s);
            f.rsplit_once('.').map(|x| x.0.to_string()).unwrap_or(f)
        } else if let Some(w) = &c.wrapper {
            w.name.clone()
        } else if !c.plugin.is_empty() {
            c.plugin.clone()
        } else {
            format!("Channel {}", i + 1)
        };
        n.chars().take(24).collect()
    };

    // channel -> instrument track; layer channels play through their children
    let mut inst_track: BTreeMap<u32, u64> = BTreeMap::new();
    let mut skipped_native: Vec<String> = Vec::new();
    let mut automation_clips = 0;
    // how many notes each channel has, and how many of them are steps (no length)
    let mut steps: HashMap<u32, (usize, usize)> = HashMap::new();
    for p in f.patterns.values() {
        for n in &p.notes {
            let e = steps.entry(n.rack as u32).or_default();
            e.0 += 1;
            if n.dur == 0 {
                e.1 += 1;
            }
        }
    }

    for (&i, c) in &f.channels {
        match c.kind {
            3 | 5 => {
                if c.kind == 5 {
                    automation_clips += 1;
                }
                continue;
            }
            4 => continue,
            _ => {}
        }
        let name = label(c, i);
        let tid = d.project.add_track(TrackKind::Instrument, &name);
        inst_track.insert(i, tid);
        let sid = d.project.track(tid).and_then(|t| t.sel_inst);
        let is_sampler = c.kind == 0 || (c.kind != 2 && c.sample.is_some());
        if is_sampler {
            let Some(s) = &c.sample else {
                continue; // an empty sampler channel
            };
            let Some(found) = finder.find(s) else {
                missing.push(file_name(s));
                continue;
            };
            let Some(buf) = load(&found, &mut warnings) else { continue };
            let sample_name = found.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            d.load_sample_into(tid, sid, buf, &sample_name, Some(found), None);
            let (total, step) = steps.get(&i).copied().unwrap_or_default();
            if let Some(t) = d.project.track_mut(tid) {
                t.name = name.clone();
                if let Some(sl) = t.instruments.first_mut() {
                    sl.enabled = c.enabled;
                    sl.volume = channel_volume(c.volume);
                    sl.pan = c.pan.clamp(-1.0, 1.0) as f32;
                    if let Some(sm) = sl.sampler_mut() {
                        let st = &mut sm.settings;
                        st.root = c.middle_note as f64;
                        st.fine_cents = c.pitch_cents + c.stretch_pitch_cents;
                        st.start = c.start.clamp(0.0, 1.0);
                        st.end = (c.start + c.length * (1.0 - c.start)).clamp(st.start, 1.0);
                        st.reverse = c.reverse;
                        if c.looped {
                            st.loop_mode = if c.ping_pong { LoopMode::PingPong } else { LoopMode::Forward };
                        }
                        // step-sequencer hits play the whole sample
                        st.one_shot = !c.looped && total > 0 && step * 2 >= total;
                    }
                }
            }
        } else if let Some(w) = &c.wrapper {
            let found = db.as_deref_mut().and_then(|db| match_plugin(db, w));
            match found {
                Some(r) => {
                    if let Some(new_sid) = d.add_instrument_plugin(tid, &r) {
                        if let Some(t) = d.project.track_mut(tid) {
                            t.name = name.clone();
                            if let Some(sl) = t.instruments.iter_mut().find(|s| s.id == new_sid) {
                                sl.enabled = c.enabled;
                                sl.volume = channel_volume(c.volume);
                                sl.pan = c.pan.clamp(-1.0, 1.0) as f32;
                                if let (InstKind::Plugin(p), Some(chunk)) = (&sl.kind, &w.vst2_chunk) {
                                    if r.format == Format::Vst2 && !p.plugin.lock().load_state(chunk) {
                                        warnings.push(format!("{name}: could not restore the {} preset", w.name));
                                    }
                                }
                            }
                        }
                    } else {
                        warnings.push(format!("{name}: could not load {}", r.name));
                    }
                }
                None => warnings.push(format!("{name}: plugin {} is not installed", if w.name.is_empty() { "?" } else { &w.name })),
            }
        } else if let Some((id, params, data)) = c.plugin_data.as_deref().and_then(|st| crate::plugins::builtin::fl::generator(&c.plugin, st, &c.envelopes, c.filter, f.ppq as i32)) {
            let desc = crate::plugins::builtin::find(id);
            match desc.and_then(|desc| d.add_instrument_plugin(tid, &crate::plugins::builtin::plugin_ref(&desc))) {
                Some(new_sid) => {
                    if let Some(t) = d.project.track_mut(tid) {
                        t.name = name.clone();
                        if let Some(sl) = t.instruments.iter_mut().find(|s| s.id == new_sid) {
                            sl.enabled = c.enabled;
                            sl.volume = channel_volume(c.volume);
                            sl.pan = c.pan.clamp(-1.0, 1.0) as f32;
                            if let InstKind::Plugin(p) = &sl.kind {
                                if let Some(sh) = &p.builtin {
                                    for (i, v) in params.iter().enumerate() {
                                        sh.set(i, *v);
                                    }
                                }
                                let mut pl = p.plugin.lock();
                                let st = pl.save_state().and_then(|s| crate::plugins::builtin::state_with_data(&s, &data));
                                if !st.is_some_and(|s| pl.load_state(&s)) {
                                    warnings.push(format!("{name}: could not load the {} settings", c.plugin));
                                }
                            }
                        }
                    }
                }
                None => warnings.push(format!("{name}: could not load the {} engine", c.plugin)),
            }
        } else {
            skipped_native.push(format!("{name} ({})", if c.plugin.is_empty() { "native" } else { &c.plugin }));
        }
        if let Some(t) = d.project.track_mut(tid) {
            t.mute = !c.enabled;
        }
    }

    // which tracks a channel's notes go to (layers: their children)
    let targets = |ch: u32| -> Vec<u64> {
        let Some(c) = f.channels.get(&ch) else { return vec![] };
        if c.kind == 3 {
            c.layer_children.iter().filter_map(|k| inst_track.get(k).copied()).collect()
        } else {
            inst_track.get(&ch).map(|t| vec![*t]).unwrap_or_default()
        }
    };

    // ---------------------------------------------------------------- playlist
    let arr = f.arrangements.values().find(|a| !a.items.is_empty()).cloned().unwrap_or_default();
    let mut items = arr.items.clone();
    if !items.iter().any(|it| it.pattern().is_some()) {
        // nothing on the playlist (pattern mode): lay the patterns out one after another
        let mut pos = 0u32;
        for (&n, p) in &f.patterns {
            let Some(end) = p.notes.iter().map(|n| n.pos + n.dur.max(ppq / 4)).max() else { continue };
            let bar = ppq * f.numerator.max(1);
            let len = end.div_ceil(bar).max(1) * bar;
            items.push(parse::Item { position: pos, length: len, pattern_base: 20480, item_index: 20480 + n as u16, flags: 0, start_offset: None, audio_offset: 0.0 });
            pos += len;
        }
    }
    items.sort_by_key(|it| it.position);

    let mut links: HashMap<(u32, u32, u32, u32, u64), u64> = HashMap::new();
    let mut placed = 0;
    let mut audio_track: HashMap<u32, u64> = HashMap::new();
    for it in &items {
        let start = ticks_to_beats(it.position as f64, ppq);
        let len = ticks_to_beats(it.length as f64, ppq);
        if len <= 0.0 {
            continue;
        }
        if let Some(pn) = it.pattern() {
            let Some(p) = f.patterns.get(&pn) else { continue };
            let off = it.start_offset.unwrap_or(0);
            let mut by_track: BTreeMap<u64, (u32, Vec<Note>)> = BTreeMap::new();
            for n in &p.notes {
                if n.pos < off || n.pos - off >= it.length {
                    continue;
                }
                let dur = if n.dur == 0 { ppq / 4 } else { n.dur };
                let note = Note {
                    start: ticks_to_beats((n.pos - off) as f64, ppq),
                    len: ticks_to_beats(dur as f64, ppq),
                    key: n.key.min(127) as u8,
                    vel: ((n.velocity as u32 * 127 + 64) / 128).clamp(1, 127) as u8,
                    selected: false,
                    slide: n.slide,
                    ..Default::default()
                };
                for tid in targets(n.rack as u32) {
                    by_track.entry(tid).or_insert((n.rack as u32, Vec::new())).1.push(note.clone());
                }
            }
            for (tid, (ch, notes)) in by_track {
                let link = *links.entry((pn, ch, off, it.length, tid)).or_insert_with(|| d.project.new_id());
                let id = d.project.new_id();
                let name = if p.name.is_empty() { format!("Pattern {pn}") } else { p.name.clone() };
                if let Some(t) = d.project.track_mut(tid) {
                    t.clips.push(Clip { id, name, start, len, data: ClipData::Midi(notes), muted: it.muted(), pattern: link, ..Default::default() });
                    placed += 1;
                }
            }
        } else {
            let ch = it.item_index as u32;
            let Some(c) = f.channels.get(&ch) else { continue };
            if c.kind != 4 {
                continue; // automation clip
            }
            let Some(s) = &c.sample else { continue };
            let Some(found) = finder.find(s) else {
                missing.push(file_name(s));
                continue;
            };
            let Some(buf) = load(&found, &mut warnings) else { continue };
            let tid = *audio_track.entry(ch).or_insert_with(|| {
                let t = d.project.add_track(TrackKind::Audio, &label(c, ch));
                if let Some(tr) = d.project.track_mut(t) {
                    tr.mute = !c.enabled;
                }
                t
            });
            let offset_beats = (it.audio_offset / 4.0).max(0.0);
            let offset = (d.project.beats_to_secs(offset_beats) * buf.sample_rate as f64) as usize + (c.start * buf.len() as f64) as usize;
            let id = d.project.new_id();
            let name = found.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let gain = channel_volume(c.volume);
            if let Some(t) = d.project.track_mut(tid) {
                t.clips.push(Clip {
                    id,
                    name,
                    start,
                    len,
                    data: ClipData::Audio(AudioClip { buf, offset: offset.min(usize::MAX / 2), gain, video: None, path: Some(found), moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() }),
                    muted: it.muted(),
                    pattern: 0,
                    ..Default::default()
                });
                placed += 1;
            }
        }
    }

    // the default tracks of a new project are gone; drop tracks nothing plays on and that
    // hold nothing, so a big channel rack doesn't flood the arrangement
    let used: Vec<u64> = d.project.tracks.iter().filter(|t| !t.clips.is_empty()).map(|t| t.id).collect();
    let empty: Vec<u64> = d.project.tracks.iter().filter(|t| t.clips.is_empty() && t.instruments.iter().all(|s| s.sampler().map(|s| s.sample.is_none()).unwrap_or(false))).map(|t| t.id).collect();
    for id in empty {
        if !used.contains(&id) {
            if let Some(i) = d.project.tracks.iter().position(|t| t.id == id) {
                let t = d.project.tracks.remove(i);
                d.bury_track(t);
            }
        }
    }
    let chan_tracks: Vec<(u32, u64)> = inst_track.iter().chain(audio_track.iter()).map(|(&c, &t)| (c, t)).collect();
    import_mixer(d, &f, &chan_tracks, db.as_deref_mut(), &mut warnings);
    for (i, t) in d.project.tracks.iter_mut().enumerate() {
        t.color = i;
    }

    // loop the whole song
    let end = d.project.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.end())).fold(0.0, f64::max);
    if end > 0.0 {
        d.project.loop_start = 0.0;
        d.project.loop_end = end;
    }

    missing.sort();
    missing.dedup();
    if !missing.is_empty() {
        warnings.insert(0, format!("not found next to the project: {}", missing.join(", ")));
    }
    if !skipped_native.is_empty() {
        warnings.push(format!("FL Studio's own instruments can't be imported: {}", skipped_native.join(", ")));
    }
    if automation_clips > 0 {
        warnings.push(format!("{automation_clips} automation clip(s) skipped"));
    }
    if placed == 0 {
        warnings.push("the playlist is empty".into());
    }
    d.select_tracks(d.project.tracks.first().map(|t| t.id).into_iter().collect());
    d.selected_clip = None;
    d.clear_history();
    d.snap_dirty = true;
    d.forget_unused_video();
    Ok(warnings)
}

/// A text summary of an .flp (for `--flp-info`).
pub fn describe(f: &Flp) -> String {
    let mut s = format!("FL Studio {} · {} bpm · {}/{} · PPQ {}\n", f.version, f.tempo, f.numerator, f.denominator, f.ppq);
    if !f.title.is_empty() {
        s += &format!("title: {}\n", f.title);
    }
    s += &format!("{} channels, {} patterns, {} mixer inserts\n", f.channels.len(), f.patterns.len(), f.mixer_inserts);
    for (i, c) in &f.channels {
        let kind = match c.kind {
            0 => "sampler",
            2 => "plugin",
            3 => "layer",
            4 => "audio clip",
            5 => "automation",
            _ => "other",
        };
        let what = match (&c.wrapper, &c.sample) {
            (Some(w), _) => format!("{} [{}{}]", w.name, w.vendor, if w.vst2_chunk.is_some() { ", vst2 chunk" } else { "" }),
            (None, Some(p)) => p.clone(),
            _ => c.plugin.clone(),
        };
        s += &format!("  ch {i:3} {kind:<10} {:<24} root {} vol {:.2} pan {:+.2} pitch {:+.0}c {}\n", c.name, c.middle_note, c.volume, c.pan, c.pitch_cents, what);
    }
    for (n, p) in &f.patterns {
        if p.notes.is_empty() {
            continue;
        }
        let mut chans: Vec<u16> = p.notes.iter().map(|n| n.rack).collect();
        chans.sort();
        chans.dedup();
        s += &format!("  pattern {n:3} {:<20} {} notes, channels {:?}\n", p.name, p.notes.len(), chans);
    }
    for (i, ins) in f.mixer.iter().enumerate() {
        let routed = f.channels.values().filter(|c| c.mixer_track as usize == i && c.kind != 5).count();
        if ins.slots.is_empty() && routed == 0 && i != 0 {
            continue;
        }
        let routes = match &ins.routes {
            Some(r) => format!("{r:?}"),
            None => "[0]".into(),
        };
        s += &format!("  insert {i:3} {:<16} vol {:.3} pan {:+.2} -> {routes} ({routed} channels)\n", if i == 0 { "Master" } else { &ins.name }, ins.volume, ins.pan);
        for sl in &ins.slots {
            let what = sl.wrapper.as_ref().map(|w| format!("{} [{}]", w.name, w.vendor)).unwrap_or_else(|| sl.plugin.clone());
            s += &format!("      slot {} {:<28} {} bytes{}{}\n", sl.index, what, sl.state.len(), if sl.enabled { "" } else { " (off)" }, if sl.mix < 1.0 { format!(" mix {:.2}", sl.mix) } else { String::new() });
        }
    }
    for (n, a) in &f.arrangements {
        let pats = a.items.iter().filter(|i| i.pattern().is_some()).count();
        s += &format!("  arrangement {n} {:?}: {} items ({} pattern, {} other)\n", a.name, a.items.len(), pats, a.items.len() - pats);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{save_wav, SampleMeta, WavFormat};

    fn ev_int(out: &mut Vec<u8>, id: u8, v: u32) {
        out.push(id);
        match id {
            0..=63 => out.push(v as u8),
            64..=127 => out.extend((v as u16).to_le_bytes()),
            _ => out.extend(v.to_le_bytes()),
        }
    }
    fn ev_data(out: &mut Vec<u8>, id: u8, d: &[u8]) {
        out.push(id);
        let mut n = d.len();
        loop {
            let b = (n & 0x7f) as u8;
            n >>= 7;
            out.push(if n > 0 { b | 0x80 } else { b });
            if n == 0 {
                break;
            }
        }
        out.extend(d);
    }
    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect()
    }
    fn note(pos: u32, rack: u16, dur: u32, key: u16) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(pos.to_le_bytes());
        v.extend(0x4000u16.to_le_bytes());
        v.extend(rack.to_le_bytes());
        v.extend(dur.to_le_bytes());
        v.extend(key.to_le_bytes());
        v.extend(0u16.to_le_bytes());
        v.extend([120, 0, 64, 0, 64, 100, 128, 128]);
        v
    }
    fn item(pos: u32, index: u16, len: u32, track: u32, flags: u16, offset: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(pos.to_le_bytes());
        v.extend(20480u16.to_le_bytes());
        v.extend(index.to_le_bytes());
        v.extend(len.to_le_bytes());
        v.extend(track.to_le_bytes());
        v.extend(0u16.to_le_bytes());
        v.extend(flags.to_le_bytes());
        v.extend(0u32.to_le_bytes());
        v.extend(offset.to_le_bytes());
        v.extend(u32::MAX.to_le_bytes());
        v
    }

    #[test]
    fn flp_import() {
        let dir = std::env::temp_dir().join(format!("karvus_flp_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = AudioBuf::from_channels(vec![vec![0.1; 4800]], 48000);
        save_wav(&dir.join("hit.wav"), &wav, WavFormat::Pcm16, &SampleMeta::default()).unwrap();

        let mut e = Vec::new();
        ev_data(&mut e, 199, b"20.7.2.1852\0");
        ev_int(&mut e, 156, 150_000);
        ev_int(&mut e, 17, 3);
        // channel 0: a sampler with a Windows path; only the file name matches
        ev_int(&mut e, 64, 0);
        ev_int(&mut e, 21, 0);
        ev_data(&mut e, 203, &utf16("Hit"));
        ev_int(&mut e, 135, 67);
        ev_data(&mut e, 196, &utf16("C:\\Users\\someone\\Samples\\hit.wav"));
        // channel 1: an FL synth (kept as a track for its notes)
        ev_int(&mut e, 64, 1);
        ev_int(&mut e, 21, 2);
        ev_data(&mut e, 201, &utf16("3x Osc"));
        ev_data(&mut e, 212, &[0; 52]);
        ev_data(&mut e, 203, &utf16("Lead"));
        // pattern 1: notes for both channels (one step note with no length)
        ev_int(&mut e, 65, 1);
        let mut notes = note(0, 0, 0, 60);
        notes.extend(note(96, 0, 48, 72));
        notes.extend(note(192, 1, 96, 64));
        ev_data(&mut e, 224, &notes);
        ev_data(&mut e, 193, &utf16("Beat"));
        // playlist: the pattern twice (second one muted), then once starting a beat in
        ev_int(&mut e, 99, 0);
        let mut items = item(0, 20481, 384, 500, 0, u32::MAX);
        items.extend(item(384, 20481, 384, 500, 0x1000, u32::MAX));
        items.extend(item(768, 20481, 288, 499, 0, 96));
        ev_data(&mut e, 233, &items);

        let mut flp = Vec::new();
        flp.extend(b"FLhd");
        flp.extend(6u32.to_le_bytes());
        flp.extend([0, 0, 2, 0, 96, 0]);
        flp.extend(b"FLdt");
        flp.extend((e.len() as u32).to_le_bytes());
        flp.extend(&e);
        let path = dir.join("song.flp");
        std::fs::write(&path, &flp).unwrap();

        let mut d = DawState::new();
        let w = import(&mut d, &path, None).unwrap();
        assert_eq!(d.project.bpm, 150.0);
        assert_eq!(d.project.beats_per_bar, 3);
        assert_eq!(d.project.tracks.len(), 2, "{w:?}");
        assert!(w.iter().any(|w| w.contains("3x Osc")), "{w:?}");

        let hit = &d.project.tracks[0];
        assert_eq!(hit.name, "Hit");
        let s = hit.instruments[0].sampler().unwrap();
        assert!(s.sample.is_some(), "sample found by name: {w:?}");
        assert_eq!(s.settings.root, 67.0);
        assert!(s.settings.one_shot, "half the notes are steps: one shot");
        assert_eq!(hit.clips.len(), 3);
        let (a, b, c) = (&hit.clips[0], &hit.clips[1], &hit.clips[2]);
        assert_eq!((a.start, a.len, b.start, c.start, c.len), (0.0, 4.0, 4.0, 8.0, 3.0));
        assert!(!a.muted && b.muted);
        assert_eq!(a.pattern, b.pattern, "copies of one pattern are linked");
        assert_ne!(a.pattern, c.pattern, "a clip cut differently is its own pattern");
        let ClipData::Midi(n) = &a.data else { panic!() };
        assert_eq!(n.len(), 2);
        assert_eq!((n[0].start, n[0].len, n[0].key), (0.0, 0.25, 60));
        assert_eq!((n[1].start, n[1].len, n[1].key), (1.0, 0.5, 72));
        let ClipData::Midi(n) = &c.data else { panic!() };
        assert_eq!(n.len(), 1, "the offset cuts the first note");
        assert_eq!(n[0].start, 0.0);

        assert!(d.project.tracks.iter().all(|t| t.kind != TrackKind::Group), "no mixer: no groups");
        let lead = &d.project.tracks[1];
        assert_eq!(lead.name, "Lead");
        let ClipData::Midi(n) = &lead.clips[0].data else { panic!() };
        assert_eq!((n[0].start, n[0].len, n[0].key), (2.0, 1.0, 64));
        assert_eq!(d.project.loop_end, 11.0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Mixer inserts become groups with their effects; channels play into them.
    #[test]
    fn flp_mixer() {
        let dir = std::env::temp_dir().join(format!("karvus_flp_mixer_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = AudioBuf::from_channels(vec![vec![0.1; 4800]], 48000);
        save_wav(&dir.join("hit.wav"), &wav, WavFormat::Pcm16, &SampleMeta::default()).unwrap();

        let mut e = Vec::new();
        ev_data(&mut e, 199, b"21.0.1.2878\0");
        // channel 0: a sampler into insert 2
        ev_int(&mut e, 64, 0);
        ev_int(&mut e, 21, 0);
        ev_data(&mut e, 203, &utf16("Hit"));
        ev_data(&mut e, 196, &utf16("hit.wav"));
        ev_int(&mut e, 22, 2);
        ev_int(&mut e, 65, 1);
        ev_data(&mut e, 224, &note(0, 0, 96, 60));
        ev_int(&mut e, 99, 0);
        ev_data(&mut e, 233, &item(0, 20481, 384, 500, 0, u32::MAX));
        // the mixer: Master, insert 1 (a Fruity Balance: hard left, +0 dB), insert 2 (routed to 1, unknown effect)
        ev_data(&mut e, 236, &[0; 12]);
        ev_data(&mut e, 204, &utf16("Bus"));
        ev_data(&mut e, 236, &[0; 12]);
        ev_data(&mut e, 201, &utf16("Fruity Balance"));
        let mut pd = vec![0u8; 52];
        pd[4..8].copy_from_slice(&1i32.to_le_bytes());
        ev_data(&mut e, 212, &pd);
        let mut st = Vec::new();
        st.extend((-128i32).to_le_bytes());
        st.extend(256i32.to_le_bytes());
        ev_data(&mut e, 213, &st);
        ev_int(&mut e, 98, 1);
        ev_data(&mut e, 236, &[0; 12]);
        ev_data(&mut e, 201, &utf16("Fruity Something"));
        ev_data(&mut e, 212, &[0; 52]);
        ev_int(&mut e, 98, 0);
        let mut routes = vec![0u8; 4];
        routes[1] = 1;
        ev_data(&mut e, 235, &routes);
        // insert 2's fader at 0.6 (0x1FC0, track 2) and slot 1 of insert 1 at 50 % mix
        let mut c = Vec::new();
        for (raw, v) in [(0x7000_0000u32 + (2 << 22) + 0x1fc0, 9600i32), (0x7000_0000 + (1 << 22) + (1 << 16) + 0x1f01, 6400)] {
            c.extend(0u32.to_le_bytes());
            c.extend(raw.to_le_bytes());
            c.extend(v.to_le_bytes());
        }
        ev_data(&mut e, 225, &c);

        let mut flp = Vec::new();
        flp.extend(b"FLhd");
        flp.extend(6u32.to_le_bytes());
        flp.extend([0, 0, 1, 0, 96, 0]);
        flp.extend(b"FLdt");
        flp.extend((e.len() as u32).to_le_bytes());
        flp.extend(&e);
        let path = dir.join("mix.flp");
        std::fs::write(&path, &flp).unwrap();

        let mut d = DawState::new();
        let w = import(&mut d, &path, None).unwrap();
        let p = &d.project;
        let bus = p.tracks.iter().find(|t| t.name == "Bus").expect("insert 1 is a group");
        let two = p.tracks.iter().find(|t| t.name == "Insert 2").expect("insert 2 is a group");
        let hit = p.tracks.iter().find(|t| t.name == "Hit").unwrap();
        assert_eq!((bus.kind, two.kind), (TrackKind::Group, TrackKind::Group));
        assert_eq!(hit.parent, Some(two.id), "the channel plays into its insert");
        assert_eq!(two.parent, Some(bus.id), "insert 2 routes to insert 1");
        assert_eq!(bus.parent, None, "insert 1 routes to the Master");
        assert!((two.volume - fader_gain(0.6) as f32).abs() < 1e-6);
        assert!((bus.volume - 1.0).abs() < 1e-6, "0.8 is 0 dB");
        assert_eq!(bus.fx.len(), 1);
        let fx = &bus.fx[0];
        assert_eq!(fx.r.sub_id.as_deref(), Some("karvus.poise"));
        assert!((fx.mix - 0.5).abs() < 1e-6);
        let sh = fx.builtin.as_ref().unwrap();
        assert_eq!((sh.get(0), sh.get(1)), (-128.0, 256.0), "the saved state's controls");
        assert!(two.fx.is_empty());
        assert!(w.iter().any(|w| w.contains("Fruity Something")), "{w:?}");

        // the engine: hard left at 0 dB puts both sides left at -3 dB
        let mut pl = fx.plugin.lock();
        let inp = AudioBuf::from_channels(vec![vec![0.5; 2048], vec![0.25; 2048]], 48000);
        let out = pl.process(&inp, 0.0).unwrap();
        let (l, r) = (out.channels[0][1000], out.channels[1][1000]);
        assert!((l - 0.75 * std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4 && r.abs() < 1e-6, "{l} {r}");
        drop(pl);
        std::fs::remove_dir_all(&dir).ok();
    }
}
