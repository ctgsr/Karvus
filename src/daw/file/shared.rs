//! The project as a shared song (`collab::tree`) and back. It is what a project file holds,
//! with ids in place of positions, each pattern's notes once, sounds and videos by their
//! content, plugins by what they are, and nothing that is only about this computer: no paths,
//! no loop, no recording or render settings.

use super::*;
use crate::collab::blobs::{self, Store};
use crate::daw::samples::{self, Sample};
use crate::collab::tree::{self, Node};
use crate::plugins::builtin::{self, graph, sfplayer};
use crate::plugins::missing::Missing as NotHere;
use anyhow::bail;
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

/// Largest state of a plugin that is shared.
const MAX_STATE: usize = 8 << 20;
const MAX_TRACKS: usize = 4096;
const MAX_ROWS: usize = 1000;
/// Fields that stay on this computer, with what stands in for them.
const OWN: [(&str, fn() -> Value); 5] = [("loop_on", || false.into()), ("loop_start", || 0.0.into()), ("loop_end", || 0.0.into()), ("metronome", || false.into()), ("render", || json!({}))];
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// A plugin's settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dev {
    /// Karvus's own devices: parameters by name, their data (hex), a SoundFont, a graph.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    params: BTreeMap<String, f32>,
    #[serde(skip_serializing_if = "String::is_empty")]
    data: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    font: Option<(PathBuf, u16, u16)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    graph: Option<Value>,
    /// Others: their state (base64), or the parameters of one without.
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<Arc<str>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    values: Vec<f64>,
}

/// What sounds and plugins are called in the shared song, while it is written.
pub struct Names {
    pub sounds: HashMap<usize, String>,
    devs: HashMap<u64, Dev>,
}

impl Names {
    pub(super) fn plugin(&self, s: &PluginSlot, sidechain: Option<usize>) -> PluginFile {
        PluginFile { id: Some(s.id), dev: self.devs.get(&s.id).cloned(), format: s.r.format.label().into(), path: PathBuf::new(), sub_id: s.r.sub_id.clone(), name: s.r.name.clone(), enabled: s.enabled, mix: s.mix, state_file: None, params: Vec::new(), sidechain }
    }
}

/// What is remembered from one look at the project to the next.
#[derive(Default)]
pub struct Memory {
    /// The notes of each pattern, in the project's order, with their ids in the shared song.
    notes: HashMap<u64, Vec<(u64, Value)>>,
    /// Settings of the plugins, by slot.
    devs: HashMap<u64, Dev>,
    /// When the plugins that aren't Karvus's own were last asked for theirs.
    asked: Option<Instant>,
    seen: HashMap<u64, Seen>,
    /// Plugins whose settings are too large to share.
    pub too_large: HashSet<String>,
    /// Plugins (`plugin_key`) that may read settings from the others: those are read by code
    /// that isn't Karvus's, so the user says yes to each plugin first.
    pub allowed: HashSet<String>,
    /// The ones that wait for that, with their names.
    pub asks: BTreeMap<String, String>,
    /// Slots with settings that weren't put in.
    held: HashSet<u64>,
    /// Settings that come from the plugins here (`own_state`): going back to them needs no yes.
    own: HashSet<[u8; 32]>,
    /// Muted or not in the shared song, by track: as it was when the session began or the
    /// track was made. What each person mutes after that is theirs.
    muted: HashMap<u64, bool>,
}

/// What the user's yes to a plugin is for.
fn plugin_key(r: &PluginRef) -> String {
    format!("{}:{}", r.format.label(), r.sub_id.as_deref().unwrap_or(&r.name))
}

fn is_stand_in(s: &PluginSlot) -> bool {
    use crate::plugins::missing::{SUFFIX, WAITS};
    [SUFFIX, WAITS].iter().any(|x| s.name.ends_with(x))
}

/// Names settings of one plugin (`key`: `plugin_key` of it as it is installed here). What came
/// out of one plugin says nothing about another, and nobody can make others that count as the
/// same.
fn own_state(key: &str, d: &Dev) -> [u8; 32] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update((key.len() as u64).to_le_bytes());
    h.update(key);
    h.update(d.state.as_deref().unwrap_or(""));
    h.finalize().into()
}

/// `plugin_key` of the plugin as it is installed here, else of `r`.
fn key_here(r: &PluginRef) -> String {
    plugin_key(installed(r.format, r.sub_id.as_deref(), &r.name).as_ref().unwrap_or(r))
}

impl Memory {
    /// May these settings go into the plugin? Else it is noted down to be asked about.
    /// `here`: the plugin as this computer knows it. What the song says about it is no ground
    /// for a yes: it could give one plugin the id or name of another.
    fn may_load(&mut self, here: &PluginRef) -> bool {
        let key = plugin_key(here);
        let ok = here.format == Format::Builtin || self.allowed.contains(&key);
        if !ok && self.asks.len() < 200 {
            self.asks.insert(key, crate::collab::proto::clean_name(&here.name));
        }
        ok
    }

    /// The same for the plugins inside an effect graph.
    fn may_load_graph(&mut self, g: &Value) -> bool {
        let Ok(mut g) = serde_json::from_value::<graph::GraphFile>(g.clone()) else { return false };
        let refs: Vec<PluginRef> = g.effects_mut().map(|e| e.plugin.clone()).collect();
        refs.iter().fold(true, |ok, r| installed(r.format, r.sub_id.as_deref(), &r.name).is_none_or(|here| self.may_load(&here)) && ok)
    }

    /// The user said yes to all that wait. True: the song has to be put in again (`adopt`
    /// without an old one).
    pub fn allow(&mut self) -> Vec<String> {
        let new: Vec<String> = std::mem::take(&mut self.asks).into_keys().collect();
        self.allowed.extend(new.iter().cloned());
        new
    }
}

/// What a plugin that isn't Karvus's own was like the last time.
#[derive(Default)]
struct Seen {
    params: u64,
    state: u64,
    open: bool,
    at: Option<Instant>,
}

fn hash_of(x: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    x.hash(&mut h);
    h.finish()
}

impl Seen {
    /// Is it worth asking for its settings? That holds up the sound, so only when a parameter
    /// has moved, its window was just closed, or now and then while that is open.
    fn changed(&mut self, s: &PluginSlot, moved: &HashSet<(u64, u32)>) -> bool {
        // (it is busy playing: the next time)
        let Some(mut p) = s.plugin.try_lock() else { return false };
        let n = p.param_count().min(1024);
        let v: Vec<u64> = (0..n).filter(|i| !moved.contains(&(s.id, *i as u32))).filter_map(|i| p.param_info(i).map(|x| x.value.to_bits())).collect();
        let (h, open) = (hash_of(v), p.editor_open());
        let go = h != self.params || (self.open && !open) || (open && self.at.is_none_or(|t| t.elapsed().as_secs() >= 10));
        (self.params, self.open) = (h, open);
        if go {
            self.at = Some(Instant::now());
        }
        go
    }

    fn is_new(&mut self, d: &Dev) -> bool {
        let h = hash_of((&d.state, d.values.iter().map(|v| v.to_bits()).collect::<Vec<_>>()));
        std::mem::replace(&mut self.state, h) != h
    }
}

/// Parameters that automation or a modulator moves: (plugin, parameter).
fn moved_by_lanes(a: &super::super::automation::Automation) -> HashSet<(u64, u32)> {
    let lanes = a.lanes.iter().filter(|l| l.enabled).map(|l| l.target);
    let lfos = a.lfos.iter().filter(|l| l.enabled).flat_map(|l| l.routes.iter().map(|r| r.target));
    let param = |t| match t {
        super::super::automation::Target::Param { plugin, index, .. } => Some((plugin, index)),
        _ => None,
    };
    lanes.chain(lfos).filter_map(param).collect()
}

/// The highest id in use.
pub fn top_id(p: &Project) -> u64 {
    let fixed = p.next_id.max(p.video.next_id).max(p.automation.next_id);
    p.video.film.ids().chain([fixed]).max().unwrap_or(0)
}

fn all_clips(p: &Project) -> impl Iterator<Item = &Clip> {
    p.tracks.iter().flat_map(|t| t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip)))
}

fn slots(p: &Project) -> impl Iterator<Item = &PluginSlot> {
    let own = p.tracks.iter().flat_map(|t| {
        let i = t.instruments.iter().filter_map(|i| match &i.kind {
            InstKind::Plugin(s) => Some(s),
            _ => None,
        });
        i.chain(&t.fx)
    });
    own.chain(all_clips(p).flat_map(|c| &c.fx)).chain(&p.master_fx)
}

/// The project as a tree, its lists in plain order (`tree::align` it to the last one). `ask`:
/// also look at the settings of plugins that aren't Karvus's own, now and then. None: files are
/// still being looked at, try again.
pub fn describe(d: &mut DawState, store: &mut Store, mem: &mut Memory, ask: bool) -> Result<Option<Node>> {
    d.sync_patterns();
    let Project { tracks, next_id, .. } = &mut d.project;
    for c in tracks.iter_mut().flat_map(|t| t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip))).filter(|c| c.is_midi() && c.pattern == 0) {
        *next_id += 1;
        c.pattern = *next_id;
    }
    let p = &d.project;
    let mut waiting = false;
    let mut names = Names { sounds: HashMap::new(), devs: HashMap::new() };
    let mut sound = |b: &Arc<AudioBuf>, name: &str| match store.sound(b, name) {
        Some(n) => {
            names.sounds.insert(Arc::as_ptr(b) as usize, n);
        }
        None => waiting = true,
    };
    for c in all_clips(p) {
        if let ClipData::Audio(a) = &c.data {
            sound(a.original(), &c.name);
        }
    }
    for s in p.tracks.iter().flat_map(|t| &t.instruments).filter_map(|i| i.sampler()) {
        (0..=s.subs.len()).filter_map(|i| s.unit(i)).filter_map(|u| Some((u.sample.as_ref()?, &u.sample_name))).for_each(|(b, n)| sound(b, n));
    }
    p.samples.iter().for_each(|s| sound(&s.buf, &s.name));
    let ask = ask && mem.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
    if ask {
        mem.asked = Some(Instant::now());
    }
    let moved = moved_by_lanes(&p.automation);
    for s in slots(p) {
        let had = mem.devs.get(&s.id);
        let dev = match (&s.builtin, had) {
            (Some(sh), _) => match own_dev(sh, store, had.filter(|_| !ask)) {
                Some(mut d) => {
                    // where automation has put a knob is nobody's edit
                    for (_, p) in sh.desc.params.iter().enumerate().filter(|(i, _)| moved.contains(&(s.id, *i as u32))) {
                        if let Some(v) = had.and_then(|h| h.params.get(p.name)) {
                            d.params.insert(p.name.into(), *v);
                        }
                    }
                    d
                }
                None => {
                    waiting = true;
                    continue;
                }
            },
            (None, Some(d)) if !ask || !mem.seen.entry(s.id).or_default().changed(s, &moved) => d.clone(),
            _ => {
                let d = other_dev(s, &mut mem.too_large);
                if mem.own.len() > 20_000 {
                    mem.own.clear();
                }
                // (a stand-in only holds what someone else sent)
                if !is_stand_in(s) {
                    mem.own.insert(own_state(&key_here(&s.r), &d));
                }
                // (some write the same settings differently each time)
                match (had, mem.seen.entry(s.id).or_default().is_new(&d)) {
                    (Some(h), false) => h.clone(),
                    _ => d,
                }
            }
        };
        names.devs.insert(s.id, dev);
    }
    if waiting {
        return Ok(None);
    }
    mem.devs.clone_from(&names.devs);
    let mut w = Writer::new(None, false);
    w.share = Some(names);
    let mut f = build(d, &mut w)?;
    f.bin.clear();
    f.midi_map.clear();
    for t in &mut f.tracks {
        (t.folded, t.show_auto) = (false, false);
        // (solo is for one's own ears from the start)
        t.solo = false;
        t.mute = t.id.map_or(t.mute, |id| *mem.muted.entry(id).or_insert(t.mute));
    }
    each_file(&mut f, &mut |p, _| {
        if let Place::Path(p) = p {
            match store.share(p) {
                Some(n) => *p = n,
                None => waiting = true,
            }
        }
    });
    if waiting {
        return Ok(None);
    }
    let mut v = serde_json::to_value(&f)?;
    let top = v.as_object_mut().context("a project")?;
    OWN.iter().for_each(|(k, _)| {
        top.remove(*k);
    });
    for k in ["video", "automation"] {
        top.get_mut(k).and_then(Value::as_object_mut).map(|o| o.remove("next_id"));
    }
    top.insert("markers".into(), d.project.markers.iter().map(|m| json!({ "id": m.id, "beat": m.beat, "name": m.name })).collect());
    for t in top.get_mut("tracks").and_then(Value::as_array_mut).into_iter().flatten() {
        numbered(t.get_mut("slots"));
        for i in t.get_mut("instruments").and_then(Value::as_array_mut).into_iter().flatten() {
            numbered(i.pointer_mut("/inst/Sampler/subs"));
        }
        // (a pattern's name is with its notes)
        let own = t.get_mut("clips").and_then(Value::as_array_mut).into_iter().flatten();
        own.filter(|c| c.pointer("/kind/Midi").is_some()).for_each(|c| c["name"] = "".into());
        let own = t.get_mut("slots").and_then(Value::as_object_mut).into_iter().flat_map(|o| o.values_mut()).filter_map(|s| s.get_mut("clip"));
        own.filter(|c| c.pointer("/kind/Midi").is_some()).for_each(|c| c["name"] = "".into());
    }
    // each pattern once
    let mut pats = BTreeMap::new();
    let mut notes = HashMap::new();
    let mut fresh = d.project.next_id;
    for c in all_clips(&d.project) {
        let ClipData::Midi(n) = &c.data else { continue };
        if pats.contains_key(&c.pattern) {
            continue;
        }
        let new: Vec<Value> = n.iter().map(|n| serde_json::to_value(n).unwrap_or_default()).collect();
        let ids = tree::match_ids(mem.notes.get(&c.pattern).map_or(&[], |v| v), &new, &far, &mut || {
            fresh += 1;
            fresh
        });
        let list: Vec<Value> = ids.iter().zip(&new).map(|(id, n)| {
            let mut n = n.clone();
            n["id"] = (*id).into();
            n
        }).collect();
        pats.insert(c.pattern, json!({ "id": c.pattern, "name": c.name, "notes": list, "extra": c.extra.as_deref() }));
        notes.insert(c.pattern, ids.into_iter().zip(new).collect());
    }
    d.project.next_id = fresh;
    mem.notes = notes;
    top.insert("patterns".into(), pats.into_values().collect());
    Ok(Some(Node::from_json(v)))
}

/// How different two notes are.
fn far(a: &Value, b: &Value) -> f64 {
    let d = |k: &str| (a[k].as_f64().unwrap_or(0.0) - b[k].as_f64().unwrap_or(0.0)).abs();
    d("start") * 4.0 + d("key") + d("len") + d("vel") / 127.0
}

/// A list as fields by place: things without ids that are still apart from each other.
fn numbered(v: Option<&mut Value>) {
    if let Some(v) = v {
        if let Value::Array(a) = v {
            *v = Value::Object(a.drain(..).enumerate().filter(|(_, x)| !x.is_null()).map(|(i, x)| (i.to_string(), x)).collect());
        }
    }
}

fn listed(v: Option<&mut Value>) -> Result<()> {
    if let Some(v) = v {
        if let Value::Object(o) = v {
            let mut a = Vec::new();
            for (k, x) in std::mem::take(o) {
                let i: usize = k.parse().ok().filter(|i: &usize| *i < MAX_ROWS && i.to_string() == k).context("a bad place")?;
                if a.len() <= i {
                    a.resize(i + 1, Value::Null);
                }
                a[i] = x;
            }
            *v = Value::Array(a);
        }
    }
    Ok(())
}

// ------------------------------------------------------------------- plugins

/// `had`: what it was, if others' plugins in a graph needn't be asked again now.
fn own_dev(sh: &builtin::Shared, store: &mut Store, had: Option<&Dev>) -> Option<Dev> {
    let params = sh.desc.params.iter().zip(sh.values()).map(|(p, v)| (p.name.to_string(), v)).collect();
    let mut dev = Dev { params, ..Default::default() };
    let data = sh.data();
    if sh.desc.id == sfplayer::ID {
        if let Some(c) = sfplayer::Choice::of(&data) {
            dev.font = Some((store.share(&c.path)?, c.bank, c.number));
        }
    } else {
        dev.data = builtin::to_hex(&data);
    }
    let g = sh.graph();
    if let Some(h) = had.filter(|h| h.graph.is_some() && g.as_ref().is_some_and(|g| g.effects().any(|e| e.builtin.is_none()))) {
        dev.graph.clone_from(&h.graph);
        return Some(dev);
    }
    dev.graph = g.and_then(|g| {
        let mut f = g.save();
        f.effects_mut().for_each(|e| e.plugin.path = PathBuf::new());
        serde_json::to_value(f).ok()
    });
    Some(dev)
}

fn other_dev(s: &PluginSlot, too_large: &mut HashSet<String>) -> Dev {
    let mut p = s.plugin.lock();
    match p.save_state() {
        Some(x) if x.len() <= MAX_STATE => Dev { state: Some(B64.encode(x).into()), ..Default::default() },
        Some(_) => {
            too_large.insert(s.name.clone());
            Dev::default()
        }
        None => Dev { values: (0..p.param_count()).filter_map(|i| p.param_info(i).map(|x| x.value)).collect(), ..Default::default() },
    }
}

/// The plugin as it is installed here. Never by a path from someone else.
fn installed(format: Format, sub_id: Option<&str>, name: &str) -> Option<PluginRef> {
    #[cfg(test)]
    if let Some(r) = tests::HERE.with_borrow(|h| h.iter().find(|r| r.format == format && r.sub_id.as_deref() == sub_id).cloned()) {
        return Some(r);
    }
    if format == Format::Builtin {
        return builtin::find(sub_id?).map(|d| builtin::plugin_ref(&d));
    }
    let known = crate::plugins::db::known();
    let mut of = known.iter().map(|e| &e.r).filter(|r| r.format == format);
    let by_id = sub_id.and_then(|id| of.clone().find(|r| r.sub_id.as_deref() == Some(id)));
    by_id.or_else(|| of.find(|r| r.name.eq_ignore_ascii_case(name))).filter(|r| crate::plugins::is_trusted(r)).cloned()
}

fn set_dev(s: &PluginSlot, dev: &Dev, was: Option<&Dev>, store: &Store, sr: f64) {
    let Some(sh) = &s.builtin else {
        let mut p = s.plugin.lock();
        let done = dev.state.as_ref().and_then(|x| B64.decode(x.as_bytes()).ok()).is_some_and(|x| x.len() <= MAX_STATE && p.load_state(&x));
        if !done {
            dev.values.iter().enumerate().take(4096).for_each(|(i, v)| p.set_param(i, *v));
        }
        return;
    };
    for (i, p) in sh.desc.params.iter().enumerate() {
        let same = |v: &f32| was.is_some_and(|w| w.params.get(p.name) == Some(v));
        if let Some(v) = dev.params.get(p.name).filter(|v| **v != sh.get(i) && v.is_finite() && !same(v)) {
            sh.set(i, *v);
        }
    }
    if sh.desc.id != sfplayer::ID && was.is_none_or(|w| w.data != dev.data) {
        if let Some(x) = builtin::from_hex(&dev.data).filter(|x| *x != *sh.data()) {
            let now: Vec<(&str, f32)> = sh.desc.params.iter().zip(sh.values()).map(|(p, v)| (p.name, v)).collect();
            if let Some(st) = builtin::state_with_data(&builtin::state_of(sh.desc.id, &now), &x) {
                s.plugin.lock().load_state(&st);
            }
        }
    }
    if let Some((path, bank, number)) = dev.font.as_ref().filter(|_| was.is_none_or(|w| w.font != dev.font)) {
        sh.set_data(sfplayer::Choice { path: store.local(path), bank: *bank, number: *number }.data());
    }
    if let Some(g) = dev.graph.as_ref().filter(|_| was.is_none_or(|w| w.graph != dev.graph)) {
        if let Ok(mut f) = serde_json::from_value::<graph::GraphFile>(g.clone()) {
            for e in f.effects_mut() {
                let r = &mut e.plugin;
                match installed(r.format, r.sub_id.as_deref(), &r.name) {
                    Some(here) => *r = here,
                    // (one that isn't here becomes a plain way through)
                    None => r.path = PathBuf::new(),
                }
            }
            let _ = sh.set_graph(graph::Graph::load_over(f, sr, sh.graph().as_ref()));
        }
    }
}

// ------------------------------------------------------------------- reading

struct Pattern {
    name: String,
    notes: Vec<(u64, Note)>,
    extra: Option<super::super::pattern::Extras>,
}

/// What changed from one shared song to another.
struct Parsed {
    /// The song's own settings changed (else the ones here are made up).
    song: bool,
    /// With only the tracks that changed.
    file: ProjectFile,
    /// Every track, in order.
    order: Vec<u64>,
    /// Those that changed, or that a changed track uses.
    patterns: HashMap<u64, Pattern>,
}

fn parse(new: &Arc<Node>, old: Option<&Arc<Node>>) -> Result<Parsed> {
    let Node::Map(top) = new.as_ref() else { bail!("not a song") };
    let was = |k: &str| old.and_then(|o| o.field(k));
    let song = top.iter().any(|(k, n)| k != "tracks" && k != "patterns" && !was(k).is_some_and(|o| tree::same(o, n))) || old.is_none();
    let mut v = serde_json::Map::new();
    if song {
        v.extend(top.iter().filter(|(k, _)| *k != "tracks" && *k != "patterns").map(|(k, n)| (k.clone(), n.to_json())));
    } else {
        for (k, x) in [("karvus_project", json!(1)), ("bpm", json!(120.0)), ("beats_per_bar", json!(4)), ("master_volume", json!(1.0)), ("master_fx", json!([]))] {
            v.insert(k.into(), x);
        }
    }
    OWN.iter().for_each(|(k, x)| {
        v.insert(k.to_string(), x());
    });
    let markers: Vec<u64> = match v.get("markers") {
        Some(Value::Array(a)) => a.iter().filter_map(|m| m["id"].as_u64()).collect(),
        _ => Vec::new(),
    };
    let list = new.list("tracks").context("no tracks")?;
    if list.len() > MAX_TRACKS {
        bail!("too many tracks");
    }
    let had = old.and_then(|o| o.list("tracks"));
    let mut order = Vec::new();
    let mut tracks = Vec::new();
    for (id, i) in tree::in_order(list) {
        order.push(id);
        if had.and_then(|h| h.get(&id)).is_some_and(|o| tree::same(&o.node, &i.node)) {
            continue;
        }
        if !matches!(i.node.as_ref(), Node::Map(_)) {
            bail!("a track that isn't one");
        }
        let mut t = i.node.to_json();
        t["id"] = id.into();
        listed(t.get_mut("slots"))?;
        for i in t.get_mut("instruments").and_then(Value::as_array_mut).into_iter().flatten() {
            listed(i.pointer_mut("/inst/Sampler/subs"))?;
        }
        tracks.push(t);
    }
    v.insert("tracks".into(), Value::Array(tracks));
    let mut file: ProjectFile = serde_json::from_value(Value::Object(v))?;
    file.markers.iter_mut().zip(markers).for_each(|(m, id)| m.id = id);
    for t in &file.tracks {
        let ids = t.instruments.iter().map(|s| s.id).chain(t.sends.iter().map(|s| s.id)).chain(clips_of(t).map(|c| c.id));
        let ids = ids.chain(plugins_of(t).map(|p| p.id));
        if ids.chain([t.id]).any(|i| i.is_none()) || t.instrument.is_some() || t.frozen.is_some() || t.video.legacy_source.is_some() {
            bail!("a track that isn't whole");
        }
    }
    if file.master_fx.iter().any(|p| p.id.is_none()) {
        bail!("an effect without an id");
    }
    // nothing may name a file but by its content
    let mut bad = false;
    each_file(&mut file, &mut |p, _| match p {
        Place::Path(p) => bad |= !blobs::is_shared_path(p),
        Place::Audio(n) => bad |= !blobs::is_name(n) || !n.ends_with(".wav"),
        Place::Plugin(p) => {
            bad |= !p.path.as_os_str().is_empty() || p.state_file.is_some() || p.dev.as_ref().is_some_and(|d| d.font.as_ref().is_some_and(|f| !blobs::is_shared_path(&f.0)));
            // its data is a path: only `font` may say which file
            // a graph is only in Karvus's own, a state only in others'
            bad |= p.dev.as_ref().is_some_and(|d| if parse_format(&p.format) == Format::Builtin { d.state.is_some() } else { d.graph.is_some() });
            bad |= p.sub_id.as_deref() == Some(sfplayer::ID) && p.dev.as_ref().is_some_and(|d| !d.data.is_empty());
            if let Some(g) = p.dev.as_ref().and_then(|d| d.graph.clone()) {
                // (read just as the loader does: JSON has more than one way to write a struct)
                bad |= match serde_json::from_value::<graph::GraphFile>(g) {
                    // (a SoundFont player is no effect: its state would name a file)
                    Ok(mut g) => g.effects_mut().any(|e| !e.plugin.path.as_os_str().is_empty() || e.plugin.sub_id.as_deref() == Some(sfplayer::ID)),
                    Err(_) => true,
                };
            }
        }
    });
    if bad || !file.bin.is_empty() || file.samples.iter().any(|s| s.from.is_some()) || !file.midi_map.is_empty() {
        bail!("it names files on a computer");
    }
    let ids: HashSet<Option<u64>> = file.samples.iter().map(|s| s.id).collect();
    if ids.len() != file.samples.len() || ids.contains(&None) || ids.len() > samples::MOST {
        bail!("samples that aren't whole");
    }
    let used: HashSet<u64> = file.tracks.iter().flat_map(clips_of).filter(|c| matches!(c.kind, ClipKind::Midi { .. })).map(|c| c.pattern).collect();
    let pats = new.list("patterns").context("no patterns")?;
    let had = old.and_then(|o| o.list("patterns"));
    let mut patterns = HashMap::new();
    for (id, i) in pats {
        if !used.contains(id) && had.and_then(|h| h.get(id)).is_some_and(|o| tree::same(&o.node, &i.node)) {
            continue;
        }
        let n = &i.node;
        let mut notes = Vec::new();
        for (id, i) in tree::in_order(n.list("notes").context("a pattern without notes")?) {
            let x: Note = serde_json::from_value(i.node.to_json())?;
            notes.push((id, Note { key: x.key.min(127), ..x }));
        }
        let name = n.field("name").and_then(|n| n.to_json().as_str().map(String::from)).unwrap_or_default();
        let extra = match n.field("extra") {
            Some(e) => serde_json::from_value(e.to_json())?,
            None => None,
        };
        patterns.insert(*id, Pattern { name, notes, extra });
    }
    Ok(Parsed { song, file, order, patterns })
}

fn clips_of(t: &TrackFile) -> impl Iterator<Item = &ClipFile> {
    t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip))
}

fn plugins_of(t: &TrackFile) -> impl Iterator<Item = &PluginFile> {
    let inst = t.instruments.iter().filter_map(|s| match &s.inst {
        InstrumentFile::Plugin(p) => Some(p),
        _ => None,
    });
    inst.chain(&t.fx).chain(clips_of(t).flat_map(|c| &c.fx))
}

/// Can `new` be opened by everyone? (Only what differs from `old`, which could, is looked at.)
pub fn check(new: &Arc<Node>, old: Option<&Arc<Node>>) -> Result<()> {
    parse(new, old).map(|_| ())
}

/// Every file the song needs.
pub fn files(n: &Node) -> HashSet<String> {
    fn go(n: &Node, out: &mut HashSet<String>) {
        match n {
            Node::Leaf(v) => leaf(v, out),
            Node::Map(m) => m.values().for_each(|n| go(n, out)),
            Node::List(l) => l.values().for_each(|i| go(&i.node, out)),
        }
    }
    fn leaf(v: &Value, out: &mut HashSet<String>) {
        match v {
            Value::String(s) if s.len() > 64 && s.len() < 4096 => {
                // (a text's font is named inside the text)
                for w in s.split(['"', ':', '\\']).filter(|w| blobs::is_name(w)) {
                    out.insert(w.into());
                }
            }
            Value::Array(a) => a.iter().for_each(|v| leaf(v, out)),
            Value::Object(o) => o.values().for_each(|v| leaf(v, out)),
            _ => {}
        }
    }
    let mut out = HashSet::new();
    go(n, &mut out);
    out
}

/// Make the project what the shared song `new` says. `old`: what it was made from last (None: a
/// project to be replaced). What didn't change stays as it is: plugins play on, renders are
/// kept, and so are selections and everything else that isn't shared.
pub fn adopt(d: &mut DawState, store: &mut Store, mem: &mut Memory, new: &Arc<Node>, old: Option<&Arc<Node>>) -> Result<()> {
    let Parsed { song, mut file, order, patterns } = parse(new, old)?;
    each_file(&mut file, &mut |p, _| {
        if let Place::Path(p) = p {
            *p = store.local(p);
        }
    });
    let sr = d.engine.sample_rate();
    let mut p = d.project.clone();
    let mut had: HashMap<u64, Track> = p.tracks.drain(..).map(|t| (t.id, t)).collect();
    // (the same plugin can turn up in another place)
    let mut plugins: HashMap<u64, PluginSlot> = slots(&d.project).map(|s| (s.id, s.clone())).collect();
    let mut cx = Cx { d, store, mem, plugins: &mut plugins, sr };
    let mut changed: HashMap<u64, TrackFile> = std::mem::take(&mut file.tracks).into_iter().filter_map(|t| Some((t.id?, t))).collect();
    let mut parents = Vec::new();
    for id in order {
        let was = had.remove(&id);
        let t = match changed.remove(&id) {
            Some(tf) => {
                parents.push((id, tf.parent.map(|x| x as u64)));
                Some(cx.track(id, &tf, was))
            }
            None => was,
        };
        p.tracks.extend(t);
    }
    if song {
        p.bpm = file.bpm.clamp(1.0, 2000.0);
        p.beats_per_bar = file.beats_per_bar.clamp(1, 64);
        p.master_volume = level(file.master_volume);
        p.master_fx = file.master_fx.iter().map(|f| cx.plugin(f, false)).collect();
        fill_song(&mut p, &file);
        let mut had: HashMap<u64, Sample> = p.samples.drain(..).map(|s| (s.id, s)).collect();
        for s in std::mem::take(&mut file.samples) {
            let id = s.id.unwrap_or(0);
            let keep = had.remove(&id).filter(|h| cx.store.sound(&h.buf, "").as_ref() == Some(&s.file) && cx.store.waits_for(&h.buf).is_none());
            let (buf, from) = keep.map_or_else(|| (cx.store.audio(&s.file, Some(sr)), None), |h| (h.buf, h.from));
            let plain = |s: &str, n: usize| s.chars().filter(|c| !c.is_control()).take(n).collect();
            p.samples.push(Sample { id, name: plain(&s.name, 120), label: plain(&s.label, 40), buf, video: s.video, root: s.root.filter(|r| r.0 < 128 && r.1.is_finite()), from });
        }
        let (inside, next) = (p.video.film.inside, p.video.next_id);
        p.video = file.video;
        p.video.film.sanitize();
        p.video.next_id = next;
        p.video.film.enter(inside);
        let (out, next) = (p.automation.out.clone(), p.automation.next_id);
        p.automation = file.automation;
        p.automation.tidy_clips();
        (p.automation.out, p.automation.next_id) = (out, next);
    }
    for (id, _) in &parents {
        p.set_parent(*id, None);
    }
    for (id, g) in parents {
        if g.is_some() {
            p.set_parent(id, g);
        }
    }
    // nothing points at what is gone
    let tracks: HashSet<u64> = p.tracks.iter().map(|t| t.id).collect();
    let rack: HashSet<u64> = p.tracks.iter().flat_map(|t| &t.instruments).map(|s| s.id).chain(slots(&p).map(|s| s.id)).collect();
    let track = |i: u64| tracks.contains(&i).then_some(i);
    let plugin = |_: Option<u64>, i: u64| rack.contains(&i).then_some(i);
    p.automation.map(&track, &plugin);
    let inside = p.video.film.inside;
    p.video.film.enter(None);
    p.video.map_tracks(track);
    p.video.film.enter(inside);
    p.behind.map_tracks(track);
    let groups: HashSet<u64> = p.tracks.iter().filter(|t| t.kind == TrackKind::Group).map(|t| t.id).collect();
    for t in &mut p.tracks {
        t.sends.retain(|s| groups.contains(&s.to));
        t.slots.iter_mut().flatten().for_each(|s| s.auto.retain(|a| a.target.map(&track, &plugin).is_some()));
        for c in t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip)).filter(|c| c.is_midi()) {
            let Some(pt) = patterns.get(&c.pattern) else { continue };
            // selected notes stay selected
            let ids = mem_ids(cx.mem, c);
            let ClipData::Midi(now) = &mut c.data else { continue };
            let sel: HashSet<u64> = now.iter().zip(ids).filter(|(n, _)| n.selected).map(|(_, i)| i).collect();
            *now = pt.notes.iter().map(|(id, n)| Note { selected: sel.contains(id), ..n.clone() }).collect();
            c.name.clone_from(&pt.name);
            c.extra = pt.extra.clone().and_then(super::super::pattern::Extras::clean);
        }
    }
    for (id, pt) in patterns {
        mem.notes.insert(id, pt.notes.into_iter().map(|(i, n)| (i, serde_json::to_value(n).unwrap_or_default())).collect());
    }
    link(&mut p, store);
    d.put_project(p);
    d.fit_slots();
    d.sync_copies();
    d.invalidate_video();
    d.snap_dirty = true;
    Ok(())
}

fn mem_ids(mem: &Memory, c: &Clip) -> Vec<u64> {
    let ids: Vec<u64> = mem.notes.get(&c.pattern).into_iter().flatten().map(|n| n.0).collect();
    match &c.data {
        ClipData::Midi(n) if n.len() == ids.len() => ids,
        _ => Vec::new(),
    }
}

struct Cx<'a> {
    d: &'a mut DawState,
    store: &'a mut Store,
    mem: &'a mut Memory,
    plugins: &'a mut HashMap<u64, PluginSlot>,
    sr: u32,
}

impl Cx<'_> {
    fn plugin(&mut self, f: &PluginFile, instrument: bool) -> PluginSlot {
        let id = f.id.unwrap_or(0);
        let format = parse_format(&f.format);
        let sr = self.sr as f64;
        let dev = f.dev.clone().unwrap_or_default();
        let had = self.plugins.get(&id).filter(|s| s.r.format == format && s.r.sub_id == f.sub_id && s.r.name == f.name).cloned();
        let waits = |s: &PluginSlot| s.name.ends_with(crate::plugins::missing::WAITS);
        let here = installed(format, f.sub_id.as_deref(), &f.name);
        let foreign = format != Format::Builtin && dev.state.is_some() && {
            let r = here.clone().unwrap_or_else(|| PluginRef { format, path: PathBuf::new(), sub_id: f.sub_id.clone(), name: f.name.clone() });
            !self.mem.own.contains(&own_state(&plugin_key(&r), &dev))
        };
        // (one that waited for a yes is loaded once there is one)
        let had = had.filter(|s| !waits(s) || !here.as_ref().is_some_and(|h| self.mem.may_load(h)));
        let same = had.is_some();
        let mut s = had.unwrap_or_else(|| {
            let r = PluginRef { format, path: PathBuf::new(), sub_id: f.sub_id.clone(), name: f.name.clone() };
            if foreign && here.as_ref().is_some_and(|h| !self.mem.may_load(h)) {
                return PluginSlot { id, name: format!("{}{}", r.name, crate::plugins::missing::WAITS), plugin: crate::plugins::share(Box::new(NotHere::new(r.clone(), instrument))), r, enabled: true, mix: 1.0, builtin: None, sidechain: None };
            }
            match here.as_ref().and_then(|here| self.d.load_plugin(here).ok()) {
                // (by the name it has in the song, so it is the same everywhere)
                Some(s) => PluginSlot { id, r: PluginRef { path: s.r.path.clone(), ..r }, ..s },
                None => PluginSlot { id, name: format!("{}{}", r.name, crate::plugins::missing::SUFFIX), plugin: crate::plugins::share(Box::new(NotHere::new(r.clone(), instrument))), r, enabled: true, mix: 1.0, builtin: None, sidechain: None },
            }
        });
        // what couldn't be put in before is, all of it
        let same = !self.mem.held.remove(&id) && same;
        let was = self.mem.devs.get(&id).filter(|_| same).cloned();
        let new = was.as_ref() != Some(&dev);
        // (each on its own: a graph that is fine says nothing about the settings beside it)
        let ok = !new || is_stand_in(&s) || {
            let graph = dev.graph.as_ref().filter(|_| was.as_ref().is_none_or(|w| w.graph != dev.graph)).is_none_or(|g| self.mem.may_load_graph(g));
            // (one of the user's own that the list of plugins doesn't have goes by itself)
            let state = !foreign || self.mem.may_load(here.as_ref().unwrap_or(&s.r));
            graph && state
        };
        if !ok {
            self.mem.held.insert(id);
        } else if new {
            set_dev(&s, &dev, was.as_ref(), self.store, sr);
            if s.builtin.is_none() {
                // what it says after that isn't an edit
                let seen = self.mem.seen.entry(id).or_default();
                seen.changed(&s, &HashSet::new());
                seen.is_new(&other_dev(&s, &mut HashSet::new()));
            }
        }
        self.mem.devs.insert(id, dev);
        s.enabled = f.enabled;
        s.mix = share_of(f.mix);
        s.sidechain = f.sidechain.map(|i| i as u64);
        self.plugins.insert(id, s.clone());
        s
    }

    fn sampler(&mut self, was: Option<Sampler>, sample: &Option<String>, name: &str, settings: &SamplerSettings) -> Sampler {
        let mut s = was.unwrap_or_default();
        let buf = sample.as_ref().map(|n| self.store.audio(n, None));
        let same = match (&buf, &s.sample) {
            // (the same file read at another rate is the same sound: it stays with its sample)
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || ((self.store.waits_for(a).is_some() || self.store.waits_for(b).is_none()) && self.store.sound(b, "").as_ref() == sample.as_ref()),
            (None, None) => true,
            _ => false,
        };
        if !same {
            (s.sample, s.sample_path, s.rt, s.building, s.detected_hz) = (buf, None, None, None, None);
        }
        s.sample_name = name.into();
        s.settings = settings.clone();
        s.settings.sync_interp();
        s
    }

    fn clip(&mut self, cf: &ClipFile, was: Option<Clip>) -> Clip {
        let fx = cf.fx.iter().map(|f| self.plugin(f, false)).collect();
        let had = was.map(|c| c.data);
        let data = match &cf.kind {
            // (notes come from the pattern)
            ClipKind::Midi { .. } => had.filter(|d| matches!(d, ClipData::Midi(_))).unwrap_or_default(),
            ClipKind::Audio { file, .. } => {
                let had = match had {
                    Some(ClipData::Audio(a)) => Some(a),
                    _ => None,
                };
                let keep = had.as_ref().filter(|a| self.store.sound(a.original(), "").as_ref() == Some(file) && self.store.waits_for(a.original()).is_none());
                let buf = keep.map_or_else(|| self.store.audio(file, Some(self.sr)), |a| a.original().clone());
                match audio_data(&cf.kind, buf) {
                    ClipData::Audio(mut a) => {
                        if let Some(had) = &had {
                            a.carry(had);
                        }
                        ClipData::Audio(AudioClip { path: had.and_then(|a| a.path), ..a })
                    }
                    d => d,
                }
            }
        };
        clip_of(cf, cf.id.unwrap_or(0), cf.pattern, data, fx)
    }

    fn track(&mut self, id: u64, tf: &TrackFile, was: Option<Track>) -> Track {
        // (the blank project of someone who just came in may have a track with this number)
        let known = self.mem.muted.insert(id, tf.mute).is_some();
        let mine = was.as_ref().filter(|_| known).map(|t| (t.mute, t.solo));
        let mut t = was.filter(|t| t.kind == tf.kind).unwrap_or_else(|| {
            let mut q = Project { next_id: id - 1, ..Default::default() };
            q.add_track(tf.kind, &tf.name);
            let mut t = q.tracks.remove(0);
            t.instruments.clear();
            t.id = id;
            t
        });
        t.name.clone_from(&tf.name);
        fill_track(&mut t, tf);
        (t.mute, t.solo) = mine.unwrap_or((tf.mute, false));
        let mut had: HashMap<u64, InstSlot> = t.instruments.drain(..).map(|s| (s.id, s)).collect();
        for sf in &tf.instruments {
            let id = sf.id.unwrap_or(0);
            let was = had.remove(&id);
            let kind = match &sf.inst {
                InstrumentFile::None => continue,
                InstrumentFile::Plugin(f) => InstKind::Plugin(self.plugin(f, true)),
                InstrumentFile::Sampler { sample, name, settings, subs, .. } => {
                    let was = was.and_then(|s| match s.kind {
                        InstKind::Sampler(s) => Some(*s),
                        _ => None,
                    });
                    let mut s = self.sampler(was, sample, name, settings);
                    let mut old = std::mem::take(&mut s.subs).into_iter();
                    for u in subs.iter().take(super::super::sampler::MAX_SUBS) {
                        let was = old.next().map(|x| x.s);
                        s.subs.push(SubSampler { s: self.sampler(was, &u.sample, &u.name, &u.settings), video: u.video.clone() });
                    }
                    s.sel_sub = s.sel_sub.min(s.subs.len());
                    InstKind::Sampler(Box::new(s))
                }
            };
            let mut s = InstSlot::new(id, kind);
            fill_slot(&mut s, sf);
            s.video.clone_from(&sf.video);
            t.instruments.push(s);
        }
        if !t.instruments.iter().any(|s| Some(s.id) == t.sel_inst) {
            t.sel_inst = t.instruments.first().map(|s| s.id);
        }
        t.fx = tf.fx.iter().map(|f| self.plugin(f, false)).collect();
        t.sends = tf.sends.iter().map(|s| TrackSend { id: s.id.unwrap_or(0), to: s.to as u64, amount: s.amount.clamp(0.0, 4.0), pre: s.pre, enabled: s.enabled }).collect();
        let mut had: HashMap<u64, Clip> = t.clips.drain(..).chain(t.slots.drain(..).flatten().map(|s| s.clip)).map(|c| (c.id, c)).collect();
        for cf in &tf.clips {
            let was = cf.id.and_then(|i| had.remove(&i));
            t.clips.push(self.clip(cf, was));
        }
        for sf in &tf.slots {
            let s = sf.as_ref().map(|sf| super::super::session::SlotClip { clip: self.clip(&sf.clip, sf.clip.id.and_then(|i| had.remove(&i))), s: sf.settings.clone(), auto: sf.auto.clone() });
            t.slots.push(s);
        }
        t
    }
}

/// Samplers read a sound at its own rate, the bin's samples are at the engine's: one that plays a
/// sample gets the sample's very sound, so that it stays with it.
fn link(p: &mut Project, store: &mut Store) {
    let mut of: HashMap<String, Arc<AudioBuf>> = HashMap::new();
    for s in &p.samples {
        if store.waits_for(&s.buf).is_none() {
            of.extend(store.sound(&s.buf, &s.name).map(|n| (n, s.buf.clone())));
        }
    }
    if of.is_empty() {
        return;
    }
    for s in p.tracks.iter_mut().flat_map(|t| &mut t.instruments).filter_map(|i| i.sampler_mut()) {
        for i in 0..=s.subs.len() {
            let Some(u) = s.unit_mut(i) else { continue };
            let Some(b) = u.sample.as_ref().filter(|b| store.waits_for(b).is_none()) else { continue };
            let Some(new) = store.sound(b, "").and_then(|n| of.get(&n)).filter(|new| new.sample_rate != b.sample_rate) else { continue };
            (u.sample, u.rt, u.building, u.detected_hz) = (Some(new.clone()), None, None, None);
        }
    }
}

/// Put sounds that have arrived in the place of their silence.
pub fn place_sounds(d: &mut DawState, store: &mut Store) {
    let mut any = false;
    let mut put = |b: &mut Arc<AudioBuf>| {
        let Some((name, rate)) = store.waits_for(b) else { return false };
        let new = store.audio(&name, rate);
        let here = store.waits_for(&new).is_none();
        if here {
            *b = new;
        }
        any |= here;
        here
    };
    for t in &mut d.project.tracks {
        for c in t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip)) {
            if let ClipData::Audio(a) = &mut c.data {
                let mut b = a.original().clone();
                if put(&mut b) {
                    a.unshift();
                    a.buf = b;
                }
            }
        }
        for s in t.instruments.iter_mut().filter_map(|i| i.sampler_mut()) {
            for i in 0..=s.subs.len() {
                let Some(u) = s.unit_mut(i) else { continue };
                if u.sample.as_mut().is_some_and(&mut put) {
                    (u.rt, u.building, u.detected_hz) = (None, None, None);
                }
            }
        }
    }
    for s in &mut d.project.samples {
        put(&mut s.buf);
    }
    if any {
        link(&mut d.project, store);
    }
    store.placed();
    d.snap_dirty |= any;
}

/// Sounds of the song that aren't here yet.
pub fn waiting(p: &Project, store: &Store) -> usize {
    let clips = all_clips(p).filter_map(|c| match &c.data {
        ClipData::Audio(a) => Some(a.original()),
        _ => None,
    });
    let samples = p.tracks.iter().flat_map(|t| &t.instruments).filter_map(|i| i.sampler()).flat_map(|s| (0..=s.subs.len()).filter_map(|i| s.unit(i)?.sample.as_ref()));
    let all = clips.chain(samples).chain(p.samples.iter().map(|s| &s.buf));
    all.filter(|b| store.waits_for(b).is_some()).map(Arc::as_ptr).collect::<HashSet<_>>().len()
}

/// The plugins of a track that aren't installed here, or not loaded yet.
pub fn not_here(t: &Track) -> Vec<&str> {
    without(t, &[crate::plugins::missing::SUFFIX, crate::plugins::missing::WAITS])
}

/// Those that aren't installed.
pub fn not_installed(t: &Track) -> Vec<&str> {
    without(t, &[crate::plugins::missing::SUFFIX])
}

fn without<'a>(t: &'a Track, ends: &[&str]) -> Vec<&'a str> {
    let slots = t.instruments.iter().filter_map(|i| match &i.kind {
        InstKind::Plugin(p) => Some(p),
        _ => None,
    });
    slots.chain(&t.fx).filter_map(|s| ends.iter().find_map(|e| s.name.strip_suffix(e))).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::daw::automation::{Lane, Target};
    use crate::video::film::Op as FilmOp;

    thread_local! {
        /// Plugins that count as installed (they can't be loaded).
        pub static HERE: std::cell::RefCell<Vec<PluginRef>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub struct Peer {
        pub d: DawState,
        pub store: Store,
        pub mem: Memory,
    }

    impl Peer {
        pub fn new(dir: &Path, name: &str) -> Peer {
            Peer { d: DawState::new(), store: Store::new(dir.join(name)).unwrap(), mem: Memory::default() }
        }
        pub fn look(&mut self) -> Arc<Node> {
            for _ in 0..2000 {
                self.store.poll();
                if let Some(n) = describe(&mut self.d, &mut self.store, &mut self.mem, true).unwrap() {
                    return Arc::new(n);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("{:?}", self.store.bad);
        }
        pub fn take(&mut self, new: &Arc<Node>, old: Option<&Arc<Node>>) {
            adopt(&mut self.d, &mut self.store, &mut self.mem, new, old).unwrap();
        }
        /// Get the files of `from` and put them in place.
        pub fn fetch(&mut self, from: &Peer, n: &Node) {
            for f in files(n) {
                if self.store.file(&f).is_none() {
                    std::fs::copy(from.store.file(&f).unwrap(), self.store.dir.join(&f)).unwrap();
                    self.store.arrived(&f);
                }
            }
            for _ in 0..2000 {
                place_sounds(&mut self.d, &mut self.store);
                if waiting(&self.d.project, &self.store) == 0 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
                self.store.poll();
            }
            panic!("{:?}", self.store.bad);
        }
    }

    pub fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("karvus_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    pub fn tone(hz: f32, sr: u32) -> Arc<AudioBuf> {
        Arc::new(AudioBuf::from_channels(vec![(0..sr / 2).map(|i| (i as f32 * hz * std::f32::consts::TAU / sr as f32).sin() * 0.4).collect()], sr))
    }

    /// A song with some of everything.
    pub fn rich(p: &mut Peer, dir: &Path) {
        let d = &mut p.d;
        let sr = d.engine.sample_rate();
        let s = d.project.tracks[0].id;
        d.load_sample_into(s, None, tone(220.0, 44100), "lead", None, None);
        d.project.tracks[0].instruments[0].sampler_mut().unwrap().subs.push(SubSampler { s: Sampler { sample: Some(tone(330.0, 32000)), sample_name: "sub".into(), ..Default::default() }, video: None });
        let g = d.project.add_track(TrackKind::Group, "Bus");
        d.project.set_parent(s, Some(g));
        let id = d.project.new_id();
        d.project.tracks[1].sends.push(TrackSend { id, to: g, amount: 0.5, pre: true, enabled: true });
        let note = |start: f64, key: u8| Note { start, len: 0.5, key, vel: 100, ..Default::default() };
        let (c1, c2, c3, pat) = (d.project.new_id(), d.project.new_id(), d.project.new_id(), d.project.new_id());
        for (i, id) in [c1, c2].into_iter().enumerate() {
            d.project.tracks[0].clips.push(Clip { id, name: "riff".into(), start: i as f64 * 4.0, len: 4.0, data: ClipData::Midi(vec![note(0.0, 60), Note { tune: 13.7, ..note(1.0, 64) }, note(2.0, 67)]), pattern: pat, ..Default::default() });
        }
        let png = dir.join("holiday photo.png");
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        b.extend([7; 64]);
        std::fs::write(&png, b).unwrap();
        d.project.tracks[1].clips.push(Clip { id: c3, name: "vox".into(), start: 1.0, len: 0.5, data: ClipData::Audio(AudioClip { buf: tone(440.0, sr), offset: 1001, gain: 0.9, path: None, video: Some(png.clone()), video_at: Default::default(), moves: Default::default(), shift: super::super::super::clipshift::Shift { cents: 300.0, stretch: 1.25, ..Default::default() }.into(), fade_in: Default::default(), fade_out: Fade { len: 0.1, curve: 0.3 } }), ..Default::default() });
        for desc in [&builtin::comp::DESC, &graph::DESC] {
            d.add_fx(Some(s), &builtin::plugin_ref(&desc));
        }
        d.add_fx(None, &builtin::plugin_ref(&&builtin::limiter::DESC));
        let fx = &d.project.tracks[0].fx;
        fx[0].builtin.as_ref().unwrap().set(0, -20.0);
        fx[1].builtin.as_ref().unwrap().set_graph(graph::start(1, sr as f64).unwrap()).unwrap();
        let key = fx[0].id;
        let v = d.project.tracks[1].id;
        d.project.tracks[0].fx[0].sidechain = Some(v);
        for t in [Target::TrackVolume(s), Target::Param { track: Some(s), plugin: key, index: 0 }] {
            let id = d.project.automation.new_id();
            d.project.automation.lanes.push(Lane { id, target: t, enabled: true, clips: Vec::new(), points: vec![crate::daw::automation::Point { beat: 1.0, value: 0.3, curve: 0.0, ease: Default::default() }] });
        }
        d.add_marker(8.0);
        // (a sample a clip plays, cut out of a film that is nobody else's business)
        let ClipData::Audio(vox) = &d.project.tracks[1].clips[0].data else { panic!() };
        let (buf, video) = (vox.original().clone(), vox.video.clone());
        let id = d.project.new_id();
        d.project.samples.push(Sample { id, name: "vox".into(), label: "Quote".into(), buf, video, root: Some((69, 0.0)), from: Some(samples::Source { path: dir.join("my film.mp4"), start: 1.0, len: 0.5, hear: Default::default() }) });
        d.project.tracks[0].video.add_fx(crate::video::fx::VideoFx::new(crate::video::fx::VideoFxType::Transform));
        let id = d.project.video.new_id();
        d.project.video.scenes.push(crate::video::model::Scene::auto(id, "S", &[s]));
        d.film_edit(&[FilmOp::Add { path: Some(png), text: None, color: None, song: false, notes: None, space: None, adjust: false, comp: None, track: None, start: 0.0, len: Some(2.0), src_in: 0.0, insert: false, set: None }]).unwrap();
        d.fit_slots();
        let slot = Clip { id: d.project.new_id(), pattern: d.project.new_id(), len: 4.0, data: ClipData::Midi(vec![note(0.0, 50)]), name: "loop".into(), ..Default::default() };
        d.project.tracks[0].slots[2] = Some(super::super::super::session::SlotClip { clip: slot, s: Default::default(), auto: Vec::new() });
    }

    fn same(want: &Arc<Node>, p: &mut Peer) {
        assert_eq!(tree::diff(want, &tree::align(want, p.look())), []);
    }

    #[test]
    fn a_song_and_back() {
        let dir = scratch("share");
        let (mut a, mut b) = (Peer::new(&dir, "a"), Peer::new(&dir, "b"));
        rich(&mut a, &dir);
        let song = a.look();
        check(&song, None).unwrap();
        // nothing about the disk
        let text = serde_json::to_string(&song).unwrap();
        for no in [dir.to_str().unwrap(), "/home", "builtin\""] {
            assert!(!text.contains(no), "{no} in {text}");
        }
        assert!(files(&song).len() >= 4, "{:?}", files(&song));
        b.take(&song, None);
        assert!(waiting(&b.d.project, &b.store) == 3);
        // it can be described before the sounds are there, and is the same after
        same(&song, &mut b);
        b.fetch(&a, &song);
        same(&song, &mut b);
        // read from its wire form, too
        let wire: Node = serde_json::from_str(&text).unwrap();
        assert_eq!(tree::hash(&wire), tree::hash(&song));
        // making the pitched sound is nobody's edit, and it stays when the song changes
        for x in [&mut a, &mut b] {
            x.d.finish_clips();
            same(&song, x);
        }
        let sound = |b: &Peer| match &b.d.project.tracks[1].clips[0].data {
            ClipData::Audio(a) => (a.buf.clone(), a.original().len()),
            _ => panic!(),
        };
        let was = sound(&b);
        assert!((was.0.len() as f64 / was.1 as f64 - 1.25).abs() < 1e-3);
        b.take(&song, Some(&song));
        assert!(Arc::ptr_eq(&sound(&b).0, &was.0));
        let p = &b.d.project;
        assert_eq!((p.tracks[0].clips.len(), p.tracks[1].clips.len(), p.markers.len(), p.video.scenes.len()), (2, 1, 1, 1));
        assert_eq!(p.tracks[0].clips[1].played_notes()[1].tune, 13.7);
        assert_eq!(p.tracks[0].fx[1].builtin.as_ref().unwrap().graph().unwrap().effects().count(), 3);
        // and it can be saved and opened as a file
        let f = dir.join("b.karvus");
        save(&b.d, &f).unwrap();
        assert_eq!(load(&mut b.d, &f).unwrap(), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The bin's samples are everybody's: a change by one reaches all clips and samplers of all,
    /// at whatever rate their computers play.
    #[test]
    fn samples_are_shared() {
        let dir = scratch("samples");
        let (mut a, mut b) = (Peer::new(&dir, "a"), Peer::new(&dir, "b"));
        rich(&mut a, &dir);
        // a sound at a rate the other one doesn't play at, in a sampler and in the bin
        let odd = tone(300.0, if b.d.engine.sample_rate() == 44100 { 48000 } else { 44100 });
        let id = a.d.project.new_id();
        a.d.project.samples.push(Sample { id, name: "kick".into(), label: "Kick".into(), buf: odd.clone(), video: None, root: None, from: None });
        a.d.project.tracks[0].instruments[0].sampler_mut().unwrap().sample = Some(odd);
        let one = a.look();
        check(&one, None).unwrap();
        b.take(&one, None);
        // (nothing has arrived: sounds on their way aren't all the same one)
        let vox = a.d.project.samples[0].id;
        let uses = |p: &Peer, id: u64| p.d.project.uses_of(&p.d.project.sample(id).unwrap().buf);
        assert_eq!(uses(&b, vox), 1);
        assert!(b.d.change_sample(vox, tone(500.0, 48000), None).is_none());
        b.fetch(&a, &one);
        same(&one, &mut b);
        let s: Vec<_> = b.d.project.samples.iter().map(|s| (s.id, s.name.as_str(), s.label.as_str(), s.from.is_some())).collect();
        assert_eq!(s, [(vox, "vox", "Quote", false), (id, "kick", "Kick", false)]);
        assert_eq!((uses(&b, vox), uses(&b, id)), (1, 1));
        // the second person changes both; the first one's clip, sampler and bin follow
        let new = tone(700.0, b.d.engine.sample_rate());
        assert_eq!((b.d.change_sample(vox, new.clone(), None), b.d.change_sample(id, tone(800.0, 48000), None)), (Some(1), Some(1)));
        b.d.project.sample_mut(id).unwrap().label = "Snare".into();
        let two = tree::align(&one, b.look());
        check(&two, Some(&one)).unwrap();
        a.take(&two, Some(&one));
        a.fetch(&b, &two);
        same(&two, &mut a);
        assert_eq!((uses(&a, vox), uses(&a, id), a.d.project.sample(id).unwrap().label.as_str()), (1, 1, "Snare"));
        assert!(samples::same_sound(&a.d.project.sample(vox).unwrap().buf, &new));
        // the part of the film is of the old sound
        assert!(a.d.project.sample(vox).unwrap().from.is_none());
        // one taken out is gone for all
        a.d.project.samples.retain(|s| s.id != id);
        let three = tree::align(&two, a.look());
        b.take(&three, Some(&two));
        assert_eq!(b.d.project.samples.len(), 1);
        // and none may name a file
        let set = |at: &str, v: Value| {
            let mut j = one.to_json();
            *j.pointer_mut(at).unwrap_or_else(|| panic!("{at}")) = v;
            check(&Arc::new(Node::from_json(j)), None)
        };
        set("/samples/0/name", json!("fine")).unwrap();
        for (at, v) in [("/samples/0/file", json!("../../secret.wav")), ("/samples/0/video", json!("/etc/passwd")), ("/samples", json!([{ "name": "x", "file": "x" }])), ("/samples", json!(3))] {
            assert!(set(at, v.clone()).is_err(), "{at} {v}");
        }
        let mut j = one.to_json();
        j["samples"][0]["from"] = json!({ "path": "blob:x", "start": 0.0, "len": 1.0 });
        assert!(check(&Arc::new(Node::from_json(j)), None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_leaves_the_rest_alone() {
        let dir = scratch("change");
        let (mut a, mut b) = (Peer::new(&dir, "a"), Peer::new(&dir, "b"));
        rich(&mut a, &dir);
        let one = a.look();
        b.take(&one, None);
        b.fetch(&a, &one);
        b.look();
        b.d.update(false);
        let had = |b: &Peer| (Arc::as_ptr(&b.d.project.tracks[0].fx[0].plugin) as *const () as usize, b.d.project.tracks[0].instruments[0].sampler().unwrap().rt.as_ref().map(|r| Arc::as_ptr(r) as usize));
        let before = had(&b);
        assert!(before.1.is_some());
        b.d.selected_clip = Some(b.d.project.tracks[0].clips[0].id);
        if let ClipData::Midi(n) = &mut b.d.project.tracks[0].clips[0].data {
            n[2].selected = true;
        }
        b.look();
        // a note moves, a knob inside a graph and one outside turn
        let t = &mut a.d.project.tracks[0];
        for c in &mut t.clips {
            if let ClipData::Midi(n) = &mut c.data {
                n[0].start = 0.25;
                n.remove(1);
            }
        }
        t.fx[0].builtin.as_ref().unwrap().set(1, 8.0);
        // (that one has a lane: where it stands is nobody's edit)
        t.fx[0].builtin.as_ref().unwrap().set(0, -33.0);
        let inside = t.fx[1].builtin.as_ref().unwrap().graph().unwrap();
        inside.effects().next().unwrap().builtin.as_ref().unwrap().set(0, 5.0);
        let two = tree::align(&one, a.look());
        let ops = tree::diff(&one, &two);
        assert!(ops.len() <= 4, "{ops:?}");
        b.take(&two, Some(&one));
        same(&two, &mut b);
        assert_eq!(before, had(&b), "the plugin and the renders stay");
        let knobs = b.d.project.tracks[0].fx[0].builtin.as_ref().unwrap();
        assert_eq!(knobs.get(1), 8.0);
        assert!(knobs.get(0) != -33.0);
        let n = b.d.project.tracks[0].clips[0].played_notes();
        assert_eq!(n.iter().map(|n| (n.start, n.selected)).collect::<Vec<_>>(), [(0.25, false), (2.0, true)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plugin only one of them has keeps its place and settings.
    #[test]
    fn missing_plugins_are_kept() {
        let dir = scratch("missing");
        let (mut a, mut b) = (Peer::new(&dir, "a"), Peer::new(&dir, "b"));
        let r = PluginRef { format: Format::Vst3, path: "/usr/lib/vst3/Secret.vst3".into(), sub_id: Some("ABCD".into()), name: "Secret Synth".into() };
        let mut p = NotHere::new(r.clone(), false);
        crate::plugins::Plugin::load_state(&mut p, b"my patch");
        let id = a.d.project.new_id();
        a.d.project.tracks[0].fx.push(PluginSlot { id, plugin: crate::plugins::share(Box::new(p)), r, name: "Secret Synth".into(), enabled: true, mix: 0.5, builtin: None, sidechain: None });
        let one = a.look();
        assert!(!serde_json::to_string(&one).unwrap().contains("/usr"));
        b.take(&one, None);
        assert!(b.d.project.tracks[0].fx[0].name.contains("not installed"));
        b.d.project.tracks[0].volume = 0.2;
        let two = tree::align(&one, b.look());
        assert_eq!(tree::diff(&one, &two).len(), 1);
        a.take(&two, Some(&one));
        let f = &a.d.project.tracks[0].fx[0];
        assert_eq!((f.r.path.to_str(), f.mix, f.plugin.lock().save_state().as_deref()), (Some("/usr/lib/vst3/Secret.vst3"), 0.5, Some(&b"my patch"[..])));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settings someone else made only reach a plugin once the user agrees.
    #[test]
    fn plugin_settings_wait_for_a_yes() {
        let dir = scratch("yes");
        let (mut a, mut b) = (Peer::new(&dir, "a"), Peer::new(&dir, "b"));
        let r = PluginRef { format: Format::Vst3, path: "/usr/lib/vst3/Secret.vst3".into(), sub_id: Some("ABCD".into()), name: "Secret Synth".into() };
        let state = |p: &Peer| p.d.project.tracks[0].fx[0].plugin.lock().save_state().unwrap();
        let set = |p: &Peer, x: &[u8]| {
            p.d.project.tracks[0].fx[0].plugin.lock().load_state(x);
        };
        let id = a.d.project.new_id();
        a.d.project.tracks[0].fx.push(PluginSlot { id, plugin: crate::plugins::share(Box::new(NotHere::new(r.clone(), false))), r: r.clone(), name: "Secret Synth".into(), enabled: true, mix: 0.5, builtin: None, sidechain: None });
        set(&a, b"one");
        let one = a.look();
        HERE.set(vec![r]);
        b.take(&one, None);
        assert_eq!(b.d.project.tracks[0].fx[0].name, "Secret Synth (not loaded)");
        assert_eq!(b.mem.asks.values().collect::<Vec<_>>(), ["Secret Synth"]);
        assert_eq!(tree::diff(&one, &tree::align(&one, b.look())), [], "waiting is no edit");
        assert!(b.mem.own.is_empty(), "what a stand-in holds isn't from here");
        b.take(&one, None);
        assert_eq!(b.d.project.tracks[0].fx[0].name, "Secret Synth (not loaded)");
        // yes: now it is loaded (here: tried)
        assert_eq!(b.mem.allow().len(), 1);
        b.take(&one, None);
        assert_eq!(b.d.project.tracks[0].fx[0].name, "Secret Synth (not installed)");
        // the owner's own plugin keeps its settings until they agree, but goes back to its own
        let change = |x: &[u8], from: &Arc<Node>| {
            let mut j = from.to_json();
            j["tracks"][0]["fx"][0]["dev"]["state"] = B64.encode(x).into();
            Arc::new(Node::from_json(j))
        };
        let two = change(b"evil", &one);
        a.take(&two, Some(&one));
        assert_eq!((state(&a).as_slice(), a.mem.asks.len()), (&b"one"[..], 1));
        a.take(&one, Some(&two));
        assert_eq!(state(&a), b"one");
        // a harmless graph beside it doesn't help
        let mut j = two.to_json();
        j["tracks"][0]["fx"][0]["dev"]["graph"] = json!({ "nodes": [], "wires": [] });
        let both = Arc::new(Node::from_json(j));
        assert!(check(&both, Some(&one)).is_err());
        a.take(&two, Some(&one));
        // nor does a yes to another plugin whose name or id the song claims
        a.mem.allowed.extend(["VST3:Other".to_string(), "VST3:EFGH".into()]);
        assert!(!a.mem.may_load(&HERE.with_borrow(|h| h[0].clone())));
        a.mem.allow();
        a.take(&two, None);
        assert_eq!(state(&a), b"evil");
        // one inside an effect graph has to be agreed to as well
        a.mem.allowed.clear();
        let g = json!({ "nodes": [{ "id": 1, "pos": [0, 0], "on": true, "mix": 1.0, "kind": "effect", "fx": { "plugin": { "format": "Vst3", "path": "", "sub_id": "ABCD", "name": "Secret Synth" }, "enabled": true, "mix": 1.0 } }], "wires": [] });
        assert!(serde_json::from_value::<graph::GraphFile>(g.clone()).is_ok());
        assert!(!a.mem.may_load_graph(&g) && a.mem.asks.len() == 1);
        a.mem.allow();
        assert!(a.mem.may_load_graph(&g));
        HERE.take();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Solo and mute are for one's own ears; a newcomer gets the mutes the song came with.
    #[test]
    fn solo_and_mute_are_ones_own() {
        let dir = scratch("mute");
        let (mut a, mut b) = (Peer::new(&dir, "a"), Peer::new(&dir, "b"));
        rich(&mut a, &dir);
        a.d.project.tracks[1].mute = true;
        a.d.project.tracks[0].solo = true;
        let one = a.look();
        b.take(&one, None);
        let heard = |p: &Peer| p.d.project.tracks.iter().take(2).map(|t| (t.mute, t.solo)).collect::<Vec<_>>();
        assert_eq!(heard(&b), [(false, false), (true, false)]);
        a.d.project.tracks[1].mute = false;
        a.d.project.tracks[0].mute = true;
        b.d.project.tracks[1].solo = true;
        assert_eq!(tree::diff(&one, &tree::align(&one, a.look())), [], "no edit");
        assert_eq!(tree::diff(&one, &tree::align(&one, b.look())), [], "no edit");
        // someone's real change leaves them alone
        a.d.project.tracks[1].volume = 0.3;
        a.d.project.tracks[0].volume = 0.4;
        let two = tree::align(&one, a.look());
        b.take(&two, Some(&one));
        assert_eq!((b.d.project.tracks[1].volume, heard(&b)), (0.3, vec![(false, false), (true, true)]));
        assert_eq!(heard(&a), [(true, true), (false, false)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn songs_cant_name_files() {
        let dir = scratch("evil");
        let mut a = Peer::new(&dir, "a");
        rich(&mut a, &dir);
        let good = a.look();
        let set = |at: &str, v: Value| {
            let mut j = good.to_json();
            *j.pointer_mut(at).unwrap_or_else(|| panic!("{at}")) = v;
            check(&Arc::new(Node::from_json(j)), Some(&good))
        };
        check(&good, Some(&good)).unwrap();
        for (at, v) in [
            ("/tracks/1/clips/0/kind/Audio/video", json!("/etc/passwd")),
            ("/tracks/1/clips/0/kind/Audio/video", json!("blob:../../x.png")),
            ("/tracks/1/clips/0/kind/Audio/file", json!("../../secret.wav")),
            ("/tracks/0/fx/0/path", json!("/tmp/evil.so")),
            ("/tracks/0/fx/1/dev/graph/nodes/2/fx/plugin/path", json!("/tmp/evil.so")),
            // (a struct can be written as a list, too)
            ("/tracks/0/fx/1/dev/graph/nodes/2/fx", json!([["Vst3", "/tmp/evil.so", null, "x"], true, 1.0])),
            ("/tracks/0/fx/1/dev/graph/nodes/2/fx/plugin", json!(["Vst3", "/tmp/evil.so", null, "x"])),
            ("/tracks/0/fx/1/dev/graph/nodes", json!(3)),
            ("/tracks/0/instruments", json!([{"id": 5}])),
            ("/tracks/0/volume", json!("loud")),
            ("/tracks", json!(3)),
            ("/bpm", json!(null)),
        ] {
            assert!(set(at, v.clone()).is_err(), "{at} {v}");
        }
        // a SoundFont player's data is the path of its file
        let mine = std::env::temp_dir().join("mine.sf2");
        let data = builtin::to_hex(&sfplayer::Choice { path: mine, bank: 0, number: 0 }.data());
        let mut j = good.to_json();
        j["tracks"][0]["fx"][0]["sub_id"] = json!(sfplayer::ID);
        assert!(check(&Arc::new(Node::from_json(j.clone())), Some(&good)).is_ok());
        j["tracks"][0]["fx"][0]["dev"]["data"] = json!(data);
        assert!(check(&Arc::new(Node::from_json(j)), Some(&good)).is_err());
        assert!(set("/tracks/0/fx/1/dev/graph/nodes/2/fx/plugin/sub_id", json!(sfplayer::ID)).is_err());
        let s = a.d.load_plugin(&installed(Format::Builtin, Some(sfplayer::ID), "").unwrap()).unwrap();
        set_dev(&s, &Dev { data, ..Default::default() }, None, &a.store, 48000.0);
        assert!(sfplayer::Choice::of(&s.builtin.as_ref().unwrap().data()).is_none());
        let text = |font: &str| crate::video::text::text_source(&crate::video::text::TextSpec { font: Some(font.into()), ..Default::default() });
        assert!(set("/tracks/1/clips/0/kind/Audio/video", json!(text("/etc/passwd"))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Whatever someone puts in the place of anything in the song: it is refused, or it can be
    /// opened, looked at and played.
    #[test]
    fn wild_songs_do_no_harm() {
        fn spots(n: &Node, at: &mut tree::Path, out: &mut Vec<tree::Path>) {
            let mut go = |k: tree::Key, n: &Node| {
                at.push(k);
                out.push(at.clone());
                spots(n, at, out);
                at.pop();
            };
            match n {
                Node::Leaf(_) => {}
                Node::Map(m) => m.iter().for_each(|(k, n)| go(tree::Key::Field(k.clone()), n)),
                Node::List(l) => l.iter().for_each(|(k, i)| go(tree::Key::Id(*k), &i.node)),
            }
        }
        let dir = scratch("wild");
        let mut a = Peer::new(&dir, "a");
        rich(&mut a, &dir);
        let good = a.look();
        let mut all = Vec::new();
        spots(&good, &mut Vec::new(), &mut all);
        let wild = [json!(null), json!(-1), json!(0), json!(1e300), json!(-1e300), json!(u64::MAX), json!(true), json!("x"), json!([]), json!([1, 2]), json!({}), json!({ "id": 1 })];
        // (a track with number 0, too)
        let mut songs = Vec::new();
        let first = tree::in_order(good.list("tracks").unwrap())[0].1.node.clone();
        let mut zero = good.clone();
        tree::apply(&mut zero, &tree::Op::Put { p: vec![tree::Key::Field("tracks".into()), tree::Key::Id(0)], v: first, at: Some(0.5) }).unwrap();
        songs.push(("track 0".to_string(), zero));
        for p in &all {
            for v in &wild {
                let mut s = good.clone();
                if tree::apply(&mut s, &tree::Op::Put { p: p.clone(), v: Arc::new(Node::from_json(v.clone())), at: None }).is_some() {
                    songs.push((format!("{p:?} = {v}"), s));
                }
            }
        }
        let caught = |what: &str, f: &mut dyn FnMut()| {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            r.err().map(|e| format!("{what}: {}", e.downcast_ref::<String>().map(String::as_str).or(e.downcast_ref::<&str>().copied()).unwrap_or("")))
        };
        // every one of them is looked at...
        let mut bad = Vec::new();
        let mut fine = Vec::new();
        for (what, s) in &songs {
            let mut ok = false;
            bad.extend(caught(what, &mut || ok = check(s, Some(&good)).is_ok()));
            if ok {
                fine.push((what, s));
            }
        }
        assert!(bad.is_empty(), "{} of {} break the check: {:#?}", bad.len(), songs.len(), &bad[..bad.len().min(20)]);
        // ...and as many of those that pass as there is time for are opened, spread over all
        let (t, mut n) = (Instant::now(), 0);
        let mut r = tree::tests::Rng(77);
        let mut b = Peer::new(&dir, "b");
        while !fine.is_empty() && t.elapsed().as_secs() < 25 {
            // (where a clip starts in its sound was missed by chance once: those come first)
            let k = fine.iter().position(|x| x.0.contains("secs") || x.0.contains("offset")).unwrap_or_else(|| r.below(fine.len()));
            let (what, s) = fine.swap_remove(k);
            n += 1;
            let one = Instant::now();
            let broke = caught(what, &mut || {
                adopt(&mut b.d, &mut b.store, &mut b.mem, s, None).unwrap();
                b.d.update(false);
                b.look();
                drop(crate::video::snap::VideoSnap::build(&b.d.project));
                let out = super::super::super::engine::Shared::offline(44100).render_offline(&b.d.project.snapshot(), 32_000, &|_| {});
                assert!(out.channels.iter().flatten().all(|x| x.is_finite()), "it plays no numbers");
            });
            assert!(one.elapsed().as_secs() < 5, "{what} takes {:?}", one.elapsed());
            if broke.is_some() {
                bad.extend(broke);
                b = Peer::new(&dir, "b");
            }
        }
        assert!(bad.is_empty(), "{} of {n} can't be opened: {:#?}", bad.len(), &bad[..bad.len().min(20)]);
        println!("{} songs, {n} opened", songs.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A yes to one plugin is none to another that is given the same settings.
    #[test]
    fn a_yes_is_for_one_plugin() {
        let dir = scratch("one_yes");
        let mut a = Peer::new(&dir, "a");
        let plugin = |id: &str, name: &str| PluginRef { format: Format::Vst3, path: format!("/usr/lib/vst3/{name}.vst3").into(), sub_id: Some(id.into()), name: name.into() };
        let (one, two) = (plugin("AAAA", "Agreed"), plugin("BBBB", "Other"));
        for r in [&one, &two] {
            let id = a.d.project.new_id();
            a.d.project.tracks[0].fx.push(PluginSlot { id, plugin: crate::plugins::share(Box::new(NotHere::new(r.clone(), false))), r: r.clone(), name: r.name.clone(), enabled: true, mix: 1.0, builtin: None, sidechain: None });
        }
        let state = |p: &Peer, i: usize| p.d.project.tracks[0].fx[i].plugin.lock().save_state().unwrap_or_default();
        a.d.project.tracks[0].fx[1].plugin.lock().load_state(b"mine");
        HERE.set(vec![one.clone(), two.clone()]);
        a.mem.allowed.insert(plugin_key(&one));
        let base = a.look();
        let with = |i: usize, from: &Arc<Node>| {
            let mut j = from.to_json();
            j["tracks"][0]["fx"][i]["dev"]["state"] = B64.encode(b"evil").into();
            Arc::new(Node::from_json(j))
        };
        // the one agreed to takes them, and says them again as its own
        let s1 = with(0, &base);
        a.take(&s1, Some(&base));
        assert_eq!(state(&a, 0), b"evil");
        a.mem.asked = None;
        a.mem.devs.clear();
        a.look();
        let s2 = with(1, &s1);
        a.take(&s2, Some(&s1));
        assert_eq!(state(&a, 1), b"mine", "settings got into a plugin without a yes");
        assert_eq!(a.mem.asks.values().collect::<Vec<_>>(), ["Other"]);
        HERE.take();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `KARVUS_SHARE_PROJECT=FILE`: a real project there and back.
    #[test]
    #[ignore]
    fn a_real_project() {
        let f = std::env::var("KARVUS_SHARE_PROJECT").unwrap();
        let dir = scratch("real");
        let (mut a, mut b) = (Peer::new(&dir, "a"), Peer::new(&dir, "b"));
        println!("{:?}", load(&mut a.d, Path::new(&f)).unwrap());
        let one = a.look();
        println!("not shared: {:?}", a.store.bad);
        let time = |what: &str, f: &mut dyn FnMut()| {
            let t = Instant::now();
            f();
            println!("{what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        };
        println!("{} KB, {} files", serde_json::to_vec(&one).unwrap().len() / 1024, files(&one).len());
        time("describe", &mut || drop(a.look()));
        time("check", &mut || check(&one, None).unwrap());
        time("open", &mut || b.take(&one, None));
        let two = tree::align(&one, b.look());
        assert_eq!(tree::diff(&one, &two), []);
        a.d.project.tracks[0].volume = 0.123;
        let three = tree::align(&one, a.look());
        assert_eq!(tree::diff(&one, &three).len(), 1);
        time("a fader", &mut || b.take(&three, Some(&one)));
        b.fetch(&a, &one);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
