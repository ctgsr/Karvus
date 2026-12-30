//! LV2 host. A bundle is a folder; its Turtle files say which plugins it holds, their ports
//! and parameters (`ttl`), so describing one runs none of its code. `PluginRef::path` is the
//! bundle, `sub_id` the plugin's URI.
//!
//! Supported: audio, control, CV and atom ports (notes, song position, messages about
//! `patch:writable` parameters), urid, options, worker, state, X11 / Win32 editors (`ui`).

mod ttl;
mod ui;

use super::ports::Range;
use super::{Format, MidiEvent, ParamInfo, Plugin, PluginRef, Transport};
use anyhow::{anyhow, Result};
use parking_lot::{Condvar, Mutex};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, OnceLock};
use ttl::{Graph, Term};

macro_rules! uri {
    (lv2 $s:literal) => { concat!("http://lv2plug.in/ns/lv2core#", $s) };
    (ui $s:literal) => { concat!("http://lv2plug.in/ns/extensions/ui#", $s) };
    (units $s:literal) => { concat!("http://lv2plug.in/ns/extensions/units#", $s) };
    (rdfs $s:literal) => { concat!("http://www.w3.org/2000/01/rdf-schema#", $s) };
    (doap $s:literal) => { concat!("http://usefulinc.com/ns/doap#", $s) };
    (kx $s:literal) => { concat!("http://kxstudio.sf.net/ns/lv2ext/", $s) };
    ($e:ident $s:literal) => { concat!("http://lv2plug.in/ns/ext/", uri!(@ $e), "#", $s) };
    (@ atom) => { "atom" };
    (@ midi) => { "midi" };
    (@ urid) => { "urid" };
    (@ time) => { "time" };
    (@ patch) => { "patch" };
    (@ work) => { "worker" };
    (@ state) => { "state" };
    (@ opts) => { "options" };
    (@ buf) => { "buf-size" };
    (@ param) => { "parameters" };
    (@ props) => { "port-props" };
    (@ size) => { "resize-port" };
    (@ access) => { "instance-access" };
    (@ data) => { "data-access" };
}
pub(self) use uri;

// ------------------------------------------------------------ the C interface

#[repr(C)]
pub(self) struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

type Features = *const *const Feature;

#[repr(C)]
struct Descriptor {
    uri: *const c_char,
    instantiate: Option<unsafe extern "C" fn(*const Descriptor, f64, *const c_char, Features) -> *mut c_void>,
    connect_port: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void)>,
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct LibDescriptor {
    handle: *mut c_void,
    size: u32,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    get_plugin: Option<unsafe extern "C" fn(*mut c_void, u32) -> *const Descriptor>,
}

#[repr(C)]
struct Map {
    handle: *mut c_void,
    f: extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct Unmap {
    handle: *mut c_void,
    f: extern "C" fn(*mut c_void, u32) -> *const c_char,
}

#[repr(C)]
pub(self) struct Opt {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    kind: u32,
    value: *const c_void,
}

type Respond = unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32;

#[repr(C)]
struct WorkerIface {
    work: Option<unsafe extern "C" fn(*mut c_void, Respond, *mut c_void, u32, *const c_void) -> u32>,
    work_response: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32>,
    end_run: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
}

#[repr(C)]
struct Schedule {
    handle: *mut c_void,
    f: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
}

type Store = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> u32;
type Retrieve = unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
struct StateIface {
    save: Option<unsafe extern "C" fn(*mut c_void, Store, *mut c_void, u32, Features) -> u32>,
    restore: Option<unsafe extern "C" fn(*mut c_void, Retrieve, *mut c_void, u32, Features) -> u32>,
}

#[repr(C)]
struct MapPath {
    handle: *mut c_void,
    abstract_path: extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
    absolute_path: extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
}

#[repr(C)]
struct OnePath<R> {
    handle: *mut c_void,
    f: extern "C" fn(*mut c_void, *const c_char) -> R,
}

// ------------------------------------------------------------ numbers for URIs

#[derive(Default)]
struct Urids {
    by_uri: HashMap<&'static CStr, u32>,
    uris: Vec<&'static CStr>,
}

static URIDS: OnceLock<Mutex<Urids>> = OnceLock::new();

/// The number of a URI, the same for every plugin while Karvus runs.
fn map(uri: &CStr) -> u32 {
    let mut u = URIDS.get_or_init(Default::default).lock();
    if let Some(n) = u.by_uri.get(uri) {
        return *n;
    }
    let s: &'static CStr = Box::leak(uri.to_owned().into_boxed_c_str());
    u.uris.push(s);
    let n = u.uris.len() as u32;
    u.by_uri.insert(s, n);
    n
}

pub(self) fn map_str(uri: &str) -> u32 {
    CString::new(uri).map(|c| map(&c)).unwrap_or(0)
}

fn unmap(n: u32) -> Option<&'static CStr> {
    URIDS.get_or_init(Default::default).lock().uris.get((n as usize).checked_sub(1)?).copied()
}

extern "C" fn map_c(_: *mut c_void, uri: *const c_char) -> u32 {
    if uri.is_null() { 0 } else { map(unsafe { CStr::from_ptr(uri) }) }
}

extern "C" fn unmap_c(_: *mut c_void, n: u32) -> *const c_char {
    unmap(n).map(|s| s.as_ptr()).unwrap_or(std::ptr::null())
}

macro_rules! urids {
    ($($name:ident = $e:ident $s:literal),* $(,)?) => {
        #[derive(Clone, Copy)]
        pub(self) struct U { $($name: u32),* }
        pub(self) fn u() -> &'static U {
            static ALL: OnceLock<U> = OnceLock::new();
            ALL.get_or_init(|| U { $($name: map_str(uri!($e $s))),* })
        }
    };
}

urids! {
    midi = midi "MidiEvent", sequence = atom "Sequence", chunk = atom "Chunk", object = atom "Object", blank = atom "Blank",
    float = atom "Float", double = atom "Double", int = atom "Int", long = atom "Long", bool_ = atom "Bool", urid = atom "URID",
    transfer = atom "eventTransfer",
    position = time "Position", frame = time "frame", speed = time "speed", bar = time "bar", bar_beat = time "barBeat",
    beat_unit = time "beatUnit", per_bar = time "beatsPerBar", per_minute = time "beatsPerMinute",
    set = patch "Set", get = patch "Get", put = patch "Put", body = patch "body", property = patch "property", value = patch "value",
    rate = param "sampleRate", min_block = buf "minBlockLength", max_block = buf "maxBlockLength", nominal = buf "nominalBlockLength", seq_size = buf "sequenceSize",
}

// ------------------------------------------------------------ what a bundle says

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Audio,
    Control,
    Cv,
    Atom,
    /// Anything else, allowed when the plugin can do without it.
    Unused,
}

struct Port {
    symbol: String,
    name: String,
    kind: Kind,
    input: bool,
    range: Range,
    /// `lv2:designation`
    role: String,
    sidechain: bool,
    midi: bool,
    time: bool,
    patch: bool,
    /// Bytes an atom port asks for.
    size: usize,
}

/// A `patch:writable` number.
struct PatchParam {
    urid: u32,
    uri: String,
    name: String,
    /// `u().float` …
    kind: u32,
    range: Range,
}

pub(self) struct UiInfo {
    uri: String,
    binary: PathBuf,
}

struct Info {
    uri: String,
    name: String,
    vendor: String,
    category: String,
    instrument: bool,
    binary: PathBuf,
    ports: Vec<Port>,
    params: Vec<PatchParam>,
    ui: Option<UiInfo>,
    has_state: bool,
    /// The plugin's default state: (key, value).
    state: Vec<(String, Term)>,
    /// Why it can't run here.
    unsupported: Option<String>,
}

const FEATURES: &[&str] = &[
    uri!(urid "map"), uri!(urid "unmap"), uri!(opts "options"), uri!(buf "boundedBlockLength"), uri!(work "schedule"), uri!(state "loadDefaultState"), uri!(state "mapPath"),
    uri!(state "makePath"), uri!(state "freePath"), uri!(state "threadSafeRestore"), uri!(lv2 "isLive"), uri!(lv2 "hardRTCapable"), uri!(lv2 "inPlaceBroken"),
];

const UI_CLASS: &str = if cfg!(windows) { uri!(ui "WindowsUI") } else { uri!(ui "X11UI") };

/// `file:/a/b` → a path (never one on the network).
fn file(t: Option<&Term>) -> Option<PathBuf> {
    let p = PathBuf::from(t?.iri()?.strip_prefix("file:")?);
    (!crate::platform::is_network_path(&p)).then_some(p)
}

pub(self) fn dir_text(bundle: &Path) -> String {
    let mut d = bundle.to_string_lossy().to_string();
    if !d.ends_with(['/', std::path::MAIN_SEPARATOR]) {
        d.push(std::path::MAIN_SEPARATOR);
    }
    d
}

/// Read the bundle's files, those about `only` if given, and work out its plugins.
fn read(bundle: &Path, only: Option<&str>) -> Result<Vec<Info>> {
    let dir = dir_text(bundle);
    let mut g = Graph::default();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut add = |g: &mut Graph, p: &Path| -> Result<()> {
        if seen.iter().any(|s| s == p) {
            return Ok(());
        }
        seen.push(p.to_path_buf());
        if std::fs::metadata(p)?.len() > 64 << 20 {
            return Err(anyhow!("{} is too big", p.display()));
        }
        let text = String::from_utf8_lossy(&std::fs::read(p)?).into_owned();
        // what was read before a mistake may be enough
        let _ = g.read(&text, &dir, &p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        Ok(())
    };
    add(&mut g, &bundle.join("manifest.ttl")).map_err(|e| anyhow!("manifest.ttl: {e}"))?;
    let mut plugins: Vec<Term> = g.about.keys().filter(|s| g.is(s, uri!(lv2 "Plugin")) && only.is_none_or(|o| s.iri() == Some(o))).cloned().collect();
    plugins.sort_by(|a, b| a.iri().cmp(&b.iri()));
    for p in &plugins {
        for f in g.all(p, uri!(rdfs "seeAlso")).filter_map(|t| file(Some(t))).collect::<Vec<_>>() {
            let _ = add(&mut g, &f);
        }
        for x in g.all(p, uri!(ui "ui")).cloned().collect::<Vec<_>>() {
            for f in g.all(&x, uri!(rdfs "seeAlso")).filter_map(|t| file(Some(t))).collect::<Vec<_>>() {
                let _ = add(&mut g, &f);
            }
        }
    }
    Ok(plugins.iter().filter_map(|p| info(&g, p)).collect())
}

fn unit(g: &Graph, s: &Term) -> String {
    let Some(x) = g.get(s, uri!(units "unit")) else { return String::new() };
    if let Some(t) = g.get(x, uri!(units "symbol")).and_then(|t| t.text()) {
        return t.to_string();
    }
    let n = x.iri().and_then(|i| i.rsplit('#').next()).unwrap_or("");
    match n {
        "db" => "dB",
        "hz" => "Hz",
        "khz" => "kHz",
        "mhz" => "MHz",
        "pc" => "%",
        "semitone12TET" => "st",
        "cent" => "ct",
        "degree" => "°",
        "min" => "min",
        "ms" | "s" | "bpm" | "oct" | "cm" | "mm" | "m" => n,
        _ => "",
    }
    .into()
}

fn range(g: &Graph, s: &Term) -> Range {
    let num = |p: &str| g.get(s, p).and_then(|t| t.num());
    let prop = |p: &str| g.has(s, uri!(lv2 "portProperty"), p);
    let min = num(uri!(lv2 "minimum")).unwrap_or(0.0);
    let points: Vec<(f32, String)> = g
        .all(s, uri!(lv2 "scalePoint"))
        .filter_map(|p| Some((g.get(p, "http://www.w3.org/1999/02/22-rdf-syntax-ns#value")?.num()?, g.get(p, uri!(rdfs "label"))?.text()?.to_string())))
        .collect();
    Range {
        min,
        max: num(uri!(lv2 "maximum")).unwrap_or(min + 1.0),
        default: num(uri!(lv2 "default")).unwrap_or(min),
        log: prop(uri!(props "logarithmic")),
        integer: prop(uri!(lv2 "integer")),
        toggled: prop(uri!(lv2 "toggled")),
        choices: prop(uri!(lv2 "enumeration")),
        points,
        unit: unit(g, s),
    }
}

fn info(g: &Graph, p: &Term) -> Option<Info> {
    let uri = p.iri()?.to_string();
    let label = |s: &Term| g.get(s, uri!(lv2 "name")).or_else(|| g.get(s, uri!(rdfs "label"))).and_then(|t| t.text()).map(|t| t.trim().to_string());
    let name = g.get(p, uri!(doap "name")).and_then(|t| t.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| uri.trim_end_matches('/').rsplit(['/', '#', ':']).next().unwrap_or("?").to_string());
    let project = g.get(p, uri!(lv2 "project"));
    let vendor = [Some(p), project]
        .into_iter()
        .flatten()
        .flat_map(|s| [uri!(doap "maintainer"), uri!(doap "developer"), "http://drobilla.net/ns/lv2ext#brand", "http://moddevices.com/ns/mod#brand"].into_iter().filter_map(|k| g.get(s, k)))
        .find_map(|m| m.text().or_else(|| g.get(m, "http://xmlns.com/foaf/0.1/name").and_then(|t| t.text())))
        .unwrap_or("")
        .to_string();
    let classes: Vec<&str> = g.all(p, ttl::TYPE).filter_map(|t| t.iri()?.strip_prefix(uri!(lv2 ""))?.strip_suffix("Plugin")).filter(|c| !c.is_empty()).collect();
    let mut unsupported = g.all(p, uri!(lv2 "requiredFeature")).filter_map(|t| t.iri()).find(|f| !FEATURES.contains(f)).map(|f| format!("it needs {f}, which Karvus doesn't have"));

    let mut ports: Vec<(usize, Port)> = Vec::new();
    for x in g.all(p, uri!(lv2 "port")) {
        let index = g.get(x, uri!(lv2 "index")).and_then(|t| t.num()).filter(|n| (0.0..65536.0).contains(n))? as usize;
        let is = |c: &str| g.is(x, c);
        let supports = |w: &str| g.has(x, uri!(atom "supports"), w);
        let prop = |w: &str| g.has(x, uri!(lv2 "portProperty"), w);
        let kind = if is(uri!(lv2 "AudioPort")) {
            Kind::Audio
        } else if is(uri!(lv2 "ControlPort")) {
            Kind::Control
        } else if is(uri!(lv2 "CVPort")) {
            Kind::Cv
        } else if is(uri!(atom "AtomPort")) {
            Kind::Atom
        } else {
            if !prop(uri!(lv2 "connectionOptional")) {
                unsupported = Some("it has a kind of port Karvus doesn't know".into());
            }
            Kind::Unused
        };
        let symbol = g.get(x, uri!(lv2 "symbol")).and_then(|t| t.text()).unwrap_or("").to_string();
        let mut role = g.get(x, uri!(lv2 "designation")).and_then(|t| t.iri()).unwrap_or("").to_string();
        if prop(uri!(lv2 "reportsLatency")) {
            role = uri!(lv2 "latency").into();
        }
        let name = label(x).filter(|n| !n.is_empty()).unwrap_or_else(|| symbol.clone());
        let low = format!("{symbol} {name}").to_lowercase();
        ports.push((
            index,
            Port {
                sidechain: prop(uri!(lv2 "isSideChain")) || low.contains("sidechain") || low.contains("side-chain") || low.contains("side chain"),
                range: {
                    let mut r = range(g, x);
                    if prop(uri!(lv2 "sampleRate")) {
                        // a share of the sample rate (nearly always 44.1 or 48 kHz)
                        for v in [&mut r.min, &mut r.max, &mut r.default] {
                            *v *= 44_100.0;
                        }
                    }
                    r.fixed()
                },
                input: is(uri!(lv2 "InputPort")),
                midi: supports(uri!(midi "MidiEvent")),
                time: supports(uri!(time "Position")),
                patch: supports(uri!(patch "Message")),
                size: g.get(x, uri!(size "minimumSize")).and_then(|t| t.num()).map(|n| n.clamp(0.0, 64e6) as usize).unwrap_or(0),
                symbol,
                name,
                kind,
                role,
            },
        ));
    }
    ports.sort_by_key(|p| p.0);
    if ports.iter().enumerate().any(|(i, p)| p.0 != i) {
        unsupported = Some("its ports aren't numbered properly".into());
    }
    let ports: Vec<Port> = ports.into_iter().map(|p| p.1).collect();

    let mut params: Vec<PatchParam> = Vec::new();
    for x in g.all(p, uri!(patch "writable")) {
        let Some(uri) = x.iri() else { continue };
        let kind = match g.get(x, uri!(rdfs "range")).and_then(|t| t.iri()) {
            Some(uri!(atom "Float")) => u().float,
            Some(uri!(atom "Double")) => u().double,
            Some(uri!(atom "Int")) => u().int,
            Some(uri!(atom "Long")) => u().long,
            Some(uri!(atom "Bool")) => u().bool_,
            // files and texts are set in the plugin's own window
            _ => continue,
        };
        let mut r = range(g, x);
        r.integer |= kind == u().int || kind == u().long;
        r.toggled |= kind == u().bool_;
        params.push(PatchParam { urid: map_str(uri), uri: uri.into(), name: label(x).unwrap_or_else(|| uri.rsplit(['#', '/', ':']).next().unwrap_or("?").into()), kind, range: r.fixed() });
    }

    let count = |k: Kind, input: bool| ports.iter().filter(|p| p.kind == k && p.input == input).count();
    let notes = ports.iter().any(|p| p.input && p.midi);
    if count(Kind::Audio, false) == 0 {
        unsupported.get_or_insert("it makes no sound".into());
    }
    let ui = g
        .all(p, uri!(ui "ui"))
        .find(|x| {
            const HAVE: &[&str] = &[
                uri!(urid "map"), uri!(urid "unmap"), uri!(opts "options"), uri!(access ""), uri!(data ""), uri!(ui "idleInterface"), uri!(ui "parent"), uri!(ui "resize"), uri!(ui "portMap"),
                uri!(ui "portSubscribe"), uri!(ui "touch"), uri!(ui "fixedSize"), uri!(ui "noUserResize"), uri!(ui "makeResident"),
            ];
            g.is(x, UI_CLASS) && g.all(x, uri!(lv2 "requiredFeature")).filter_map(|t| t.iri()).all(|f| HAVE.iter().any(|h| h.trim_end_matches('#') == f.trim_end_matches('#')))
        })
        .and_then(|x| Some(UiInfo { uri: x.iri()?.into(), binary: file(g.get(x, uri!(ui "binary")).or_else(|| g.get(x, uri!(lv2 "binary"))))? }));
    let state = g.get(p, uri!(state "state")).and_then(|s| g.about.get(s)).cloned().unwrap_or_default();
    Some(Info {
        binary: file(g.get(p, uri!(lv2 "binary")))?,
        instrument: classes.contains(&"Instrument") || (notes && count(Kind::Audio, true) == 0),
        category: classes.join(" "),
        has_state: g.has(p, uri!(lv2 "extensionData"), uri!(state "interface")),
        uri,
        name,
        vendor,
        ports,
        params,
        ui,
        state,
        unsupported,
    })
}

/// The plugins of a bundle that run here. Only reads its files.
pub fn describe(bundle: &Path) -> Result<Vec<super::db::Entry>> {
    let all = read(bundle, None)?;
    let v: Vec<_> = all
        .iter()
        .filter(|i| i.unsupported.is_none())
        .map(|i| super::db::Entry {
            r: PluginRef { format: Format::Lv2, path: bundle.to_path_buf(), sub_id: Some(i.uri.clone()), name: i.name.clone() },
            vendor: i.vendor.clone(),
            category: i.category.clone(),
            instrument: Some(i.instrument),
        })
        .collect();
    if v.is_empty() {
        return Err(anyhow!("{}", all.iter().find_map(|i| i.unsupported.clone()).unwrap_or_else(|| "no plugins in this bundle".into())));
    }
    Ok(v)
}

// ------------------------------------------------------------ atoms

/// Room for atoms, aligned as they must be.
struct AtomBuf {
    b: Box<[u64]>,
    /// Bytes used, with the sequence's own header.
    len: usize,
}

const fn pad(n: usize) -> usize {
    (n + 7) & !7
}

impl AtomBuf {
    fn new(bytes: usize) -> Self {
        Self { b: vec![0; bytes.div_ceil(8).max(2)].into(), len: 0 }
    }
    fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.b)
    }
    fn bytes_mut(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(&mut self.b)
    }
    fn put(&mut self, at: usize, v: u32) {
        self.bytes_mut()[at..at + 4].copy_from_slice(&v.to_ne_bytes());
    }
    /// An empty sequence.
    fn clear(&mut self) {
        self.b[..2].fill(0);
        self.len = 16;
        self.put(0, 8);
        self.put(4, u().sequence);
    }
    /// Room for the plugin to write into.
    fn offer(&mut self) {
        let n = self.b.len() * 8 - 8;
        self.put(0, n as u32);
        self.put(4, u().chunk);
        self.put(8, 0);
        self.put(12, 0);
    }
    /// Add an event; it is left out when there's no room.
    fn event(&mut self, frame: u32, kind: u32, body: &[u8]) {
        let end = self.len + 16 + pad(body.len());
        if end > self.b.len() * 8 {
            return;
        }
        let at = self.len;
        let b = self.bytes_mut();
        b[at..at + 8].copy_from_slice(&(frame as i64).to_ne_bytes());
        b[at + 16..at + 16 + body.len()].copy_from_slice(body);
        b[at + 16 + body.len()..end].fill(0);
        self.put(at + 8, body.len() as u32);
        self.put(at + 12, kind);
        self.len = end;
        self.put(0, end as u32 - 8);
    }
    /// Each event the plugin wrote: (type, body).
    fn events(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.timed().map(|e| (e.1, e.2))
    }
    /// The same, with the frame each is at.
    fn timed(&self) -> impl Iterator<Item = (u32, u32, &[u8])> {
        let b = self.bytes();
        let end = if word(b, 4) == u().sequence { (word(b, 0) as usize).saturating_add(8).min(b.len()) } else { 0 };
        let mut at = 16;
        std::iter::from_fn(move || {
            if at + 16 > end {
                return None;
            }
            let (n, kind) = (word(b, at + 8) as usize, word(b, at + 12));
            let body = b.get(at + 16..(at + 16).checked_add(n)?).filter(|_| at + 16 + n <= end)?;
            let frame = i64::from_ne_bytes(b[at..at + 8].try_into().ok()?).clamp(0, u32::MAX as i64) as u32;
            at += 16 + pad(n);
            Some((frame, kind, body))
        })
    }
}

fn word(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map(|x| u32::from_ne_bytes(x.try_into().unwrap())).unwrap_or(0)
}

/// An object built on the stack: no allocation on the audio thread.
struct Object {
    b: [u8; 256],
    n: usize,
}

impl Object {
    fn new(kind: u32) -> Self {
        let mut o = Self { b: [0; 256], n: 8 };
        o.b[4..8].copy_from_slice(&kind.to_ne_bytes());
        o
    }
    fn add(mut self, key: u32, kind: u32, v: &[u8]) -> Self {
        let end = self.n + 16 + pad(v.len());
        if end <= self.b.len() {
            let head: [u32; 4] = [key, 0, v.len() as u32, kind];
            self.b[self.n..self.n + 16].copy_from_slice(bytemuck::cast_slice(&head));
            self.b[self.n + 16..self.n + 16 + v.len()].copy_from_slice(v);
            self.n = end;
        }
        self
    }
    fn body(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

/// The properties of an object: (key, type, value).
fn properties(body: &[u8]) -> impl Iterator<Item = (u32, u32, &[u8])> {
    let mut at = 8;
    std::iter::from_fn(move || {
        if at + 16 > body.len() {
            return None;
        }
        let n = word(body, at + 8) as usize;
        let v = body.get(at + 16..(at + 16).checked_add(n)?)?;
        let r = (word(body, at), word(body, at + 12), v);
        at += 16 + pad(n);
        Some(r)
    })
}

fn number(kind: u32, v: &[u8]) -> Option<f32> {
    let u = u();
    Some(if kind == u.float {
        f32::from_ne_bytes(v.get(..4)?.try_into().ok()?)
    } else if kind == u.double {
        f64::from_ne_bytes(v.get(..8)?.try_into().ok()?) as f32
    } else if kind == u.int || kind == u.bool_ {
        i32::from_ne_bytes(v.get(..4)?.try_into().ok()?) as f32
    } else if kind == u.long {
        i64::from_ne_bytes(v.get(..8)?.try_into().ok()?) as f32
    } else {
        return None;
    })
    .filter(|v| v.is_finite())
}

/// `v` as an atom of this type: bytes and their number.
fn atom_bytes(kind: u32, v: f32) -> ([u8; 8], usize) {
    let u = u();
    let mut b = [0; 8];
    if kind == u.double {
        b = (v as f64).to_ne_bytes();
        (b, 8)
    } else if kind == u.long {
        b = (v.round() as i64).to_ne_bytes();
        (b, 8)
    } else if kind == u.float {
        b[..4].copy_from_slice(&v.to_ne_bytes());
        (b, 4)
    } else {
        b[..4].copy_from_slice(&(v.round() as i32).to_ne_bytes());
        (b, 4)
    }
}

// ------------------------------------------------------------ the worker

/// Records of bytes from one thread to another in memory made beforehand.
struct Mail(Mutex<Vec<u8>>);

const MAIL: usize = 1 << 18;

fn post(m: &mut Vec<u8>, data: &[u8]) -> bool {
    if m.len() + 8 + pad(data.len()) > m.capacity() {
        return false;
    }
    m.extend_from_slice(&(data.len() as u64).to_ne_bytes());
    m.extend_from_slice(data);
    m.resize(pad(m.len()), 0);
    true
}

fn letters(m: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let n = u64::from_ne_bytes(m.get(at..at + 8)?.try_into().ok()?) as usize;
        let d = m.get(at + 8..at + 8 + n)?;
        at += 8 + pad(n);
        Some(d)
    })
}

/// Add an atom of a port to a list; left out when the memory made for it is full.
fn pack(m: &mut Vec<u8>, port: usize, kind: u32, body: &[u8]) {
    if m.len() + 16 + pad(body.len()) <= m.capacity() {
        m.extend_from_slice(bytemuck::cast_slice(&[port as u32, kind, body.len() as u32, 0]));
        m.extend_from_slice(body);
        m.resize(pad(m.len()), 0);
    }
}

fn packed(m: &[u8]) -> impl Iterator<Item = (usize, u32, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let n = word(m, at + 8) as usize;
        let r = (word(m, at) as usize, word(m, at + 4), m.get(at + 16..at + 16 + n)?);
        at += 16 + pad(n);
        Some(r)
    })
}

/// Does what a plugin mustn't do on the audio thread (loading samples…).
struct Work {
    asked: Mail,
    done: Mail,
    wake: Condvar,
    stop: AtomicBool,
    instance: AtomicPtr<c_void>,
    iface: AtomicPtr<WorkerIface>,
    /// Held while the plugin works, and by those who must not meet it (state, cleanup).
    busy: Mutex<()>,
}

unsafe extern "C" fn schedule(w: *mut c_void, size: u32, data: *const c_void) -> u32 {
    let w = unsafe { &*(w as *const Work) };
    let ok = post(&mut w.asked.0.lock(), if data.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(data.cast(), size as usize) } });
    w.wake.notify_one();
    if ok { 0 } else { 2 }
}

unsafe extern "C" fn respond(w: *mut c_void, size: u32, data: *const c_void) -> u32 {
    let w = unsafe { &*(w as *const Work) };
    if post(&mut w.done.0.lock(), if data.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(data.cast(), size as usize) } }) { 0 } else { 2 }
}

impl Work {
    fn start() -> Arc<Work> {
        let w = Arc::new(Work {
            asked: Mail(Mutex::new(Vec::with_capacity(MAIL))),
            done: Mail(Mutex::new(Vec::with_capacity(MAIL))),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            instance: AtomicPtr::new(std::ptr::null_mut()),
            iface: AtomicPtr::new(std::ptr::null_mut()),
            busy: Mutex::new(()),
        });
        let me = w.clone();
        let _ = std::thread::Builder::new().name("lv2-worker".into()).spawn(move || {
            let mut todo = Vec::with_capacity(MAIL);
            loop {
                {
                    let mut a = me.asked.0.lock();
                    while (a.is_empty() || me.iface.load(Ordering::Acquire).is_null()) && !me.stop.load(Ordering::Acquire) {
                        me.wake.wait_for(&mut a, std::time::Duration::from_millis(500));
                    }
                    if me.stop.load(Ordering::Acquire) {
                        return;
                    }
                    std::mem::swap(&mut *a, &mut todo);
                }
                for d in letters(&todo) {
                    let _b = me.busy.lock();
                    if me.stop.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(f) = unsafe { (*me.iface.load(Ordering::Acquire)).work } {
                        unsafe { f(me.instance.load(Ordering::Acquire), respond, Arc::as_ptr(&me) as *mut c_void, d.len() as u32, d.as_ptr().cast()) };
                    }
                }
                todo.clear();
            }
        });
        w
    }
    fn end(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify_all();
        drop(self.busy.lock());
    }
}

// ------------------------------------------------------------ features

/// What the host offers, at addresses that stay while a plugin lives.
pub(self) struct Offer {
    list: Vec<Box<Feature>>,
    ptrs: Vec<*const Feature>,
    map: Box<Map>,
    unmap: Box<Unmap>,
    pub(self) options: Box<[Opt]>,
    values: Box<(f32, i32, i32, i32)>,
    schedule: Option<Box<Schedule>>,
    paths: Box<(MapPath, OnePath<*mut c_char>, OnePathFree)>,
}

#[repr(C)]
struct OnePathFree {
    handle: *mut c_void,
    f: extern "C" fn(*mut c_void, *mut c_char),
}

unsafe extern "C" {
    fn malloc(n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

/// A C string the plugin may `free`.
fn owned(s: &[u8]) -> *mut c_char {
    unsafe {
        let p = malloc(s.len() + 1) as *mut u8;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
            *p.add(s.len()) = 0;
        }
        p.cast()
    }
}

/// Files a plugin's state names stay where they are.
extern "C" fn same_path(_: *mut c_void, p: *const c_char) -> *mut c_char {
    if p.is_null() { std::ptr::null_mut() } else { owned(unsafe { CStr::from_ptr(p) }.to_bytes()) }
}

/// A new file for a plugin's state, in a folder of its own.
extern "C" fn make_path(_: *mut c_void, p: *const c_char) -> *mut c_char {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if p.is_null() {
        return std::ptr::null_mut();
    }
    let rel: PathBuf = Path::new(unsafe { CStr::from_ptr(p) }.to_string_lossy().as_ref()).components().filter(|c| matches!(c, std::path::Component::Normal(_))).collect();
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let f = crate::daw::file::data_dir().join("lv2-state").join(format!("{t}-{}", N.fetch_add(1, Ordering::Relaxed))).join(rel);
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    owned(f.to_string_lossy().as_bytes())
}

extern "C" fn free_path(_: *mut c_void, p: *mut c_char) {
    unsafe { free(p.cast()) }
}

impl Offer {
    pub(self) fn new(rate: f64, max_block: usize, work: Option<&Arc<Work>>) -> Self {
        let values = Box::new((rate as f32, 0i32, max_block as i32, SEQUENCE as i32));
        let u = u();
        let opt = |key: u32, kind: u32, v: *const c_void| Opt { context: 0, subject: 0, key, size: 4, kind, value: v };
        let options = vec![
            opt(u.rate, u.float, &values.0 as *const f32 as _),
            opt(u.min_block, u.int, &values.1 as *const i32 as _),
            opt(u.max_block, u.int, &values.2 as *const i32 as _),
            opt(u.nominal, u.int, &values.2 as *const i32 as _),
            opt(u.seq_size, u.int, &values.3 as *const i32 as _),
            Opt { context: 0, subject: 0, key: 0, size: 0, kind: 0, value: std::ptr::null() },
        ];
        let none = std::ptr::null_mut();
        let mut o = Self {
            list: Vec::new(),
            ptrs: Vec::new(),
            map: Box::new(Map { handle: none, f: map_c }),
            unmap: Box::new(Unmap { handle: none, f: unmap_c }),
            options: options.into(),
            values,
            schedule: work.map(|w| Box::new(Schedule { handle: Arc::as_ptr(w) as *mut c_void, f: schedule })),
            paths: Box::new((MapPath { handle: none, abstract_path: same_path, absolute_path: same_path }, OnePath { handle: none, f: make_path }, OnePathFree { handle: none, f: free_path })),
        };
        let _ = &o.values;
        o.add(cstr!(uri!(urid "map")), &*o.map as *const Map as _);
        o.add(cstr!(uri!(urid "unmap")), &*o.unmap as *const Unmap as _);
        o.add(cstr!(uri!(opts "options")), o.options.as_ptr() as _);
        o
    }
    fn plugin(rate: f64, max_block: usize, work: Option<&Arc<Work>>) -> Self {
        let mut o = Self::new(rate, max_block, work);
        o.add(cstr!(uri!(buf "boundedBlockLength")), std::ptr::null_mut());
        o.add(cstr!(uri!(state "loadDefaultState")), std::ptr::null_mut());
        o.add(cstr!(uri!(state "threadSafeRestore")), std::ptr::null_mut());
        o.state();
        o
    }
    /// The features for saving and restoring too.
    fn state(&mut self) {
        if let Some(s) = &self.schedule {
            let p = &**s as *const Schedule as *mut c_void;
            self.add(cstr!(uri!(work "schedule")), p);
        }
        self.add(cstr!(uri!(state "mapPath")), &self.paths.0 as *const MapPath as _);
        self.add(cstr!(uri!(state "makePath")), &self.paths.1 as *const OnePath<*mut c_char> as _);
        self.add(cstr!(uri!(state "freePath")), &self.paths.2 as *const OnePathFree as _);
    }
    pub(self) fn add(&mut self, uri: &'static CStr, data: *mut c_void) {
        self.list.push(Box::new(Feature { uri: uri.as_ptr(), data }));
        self.ptrs = self.list.iter().map(|f| &**f as *const Feature).chain([std::ptr::null()]).collect();
    }
    pub(self) fn ptr(&self) -> Features {
        self.ptrs.as_ptr()
    }
}

/// A literal as a C string.
macro_rules! cstr {
    ($e:expr) => {
        const { match CStr::from_bytes_with_nul(concat_nul!($e)) { Ok(c) => c, Err(_) => panic!() } }
    };
}
macro_rules! concat_nul {
    ($e:expr) => {{
        const S: &str = $e;
        const N: usize = S.len() + 1;
        const B: [u8; N] = {
            let mut b = [0; N];
            let mut i = 0;
            while i < S.len() {
                b[i] = S.as_bytes()[i];
                i += 1;
            }
            b
        };
        &B
    }};
}
pub(self) use {concat_nul, cstr};

// ------------------------------------------------------------ the plugin

/// Bytes of an atom port that doesn't ask for more.
const SEQUENCE: usize = 32 << 10;

struct Instance {
    handle: *mut c_void,
    work: Option<Arc<Work>>,
    _offer: Offer,
}

enum Param {
    Port(usize),
    Patch(usize),
}

pub struct Lv2Plugin {
    bundle: PathBuf,
    info: Info,
    lib: std::mem::ManuallyDrop<libloading::Library>,
    desc: *const Descriptor,
    /// Two for a mono effect, one a side.
    instances: Vec<Instance>,
    dual: bool,
    rate: f64,
    max_block: usize,
    /// What the instances are made for.
    built: (f64, usize),
    active: bool,
    params: Vec<Param>,
    /// Control ports (plugins hold pointers into these: never resized while they live).
    values: Box<[f32]>,
    values2: Box<[f32]>,
    patch: Vec<f32>,
    /// Values to tell the plugin.
    tell: Vec<bool>,
    /// Ask the plugin for all its values.
    ask: bool,
    audio_in: Vec<usize>,
    audio_out: Vec<usize>,
    /// Which of `audio_in` hear the key signal.
    side: Vec<usize>,
    ins: Vec<Vec<f32>>,
    outs: Vec<Vec<f32>>,
    /// One buffer per CV port.
    cv: Vec<(usize, Vec<f32>)>,
    atoms: Vec<(usize, AtomBuf)>,
    midi_port: Option<usize>,
    time_port: Option<usize>,
    patch_port: Option<usize>,
    latency_port: Option<usize>,
    keyed: bool,
    transport: Transport,
    /// The last song position told: (bpm, playing, expected next sample, beats per bar).
    told: Option<(f64, bool, u64, u32)>,
    mail: Vec<u8>,
    editor: Option<ui::Editor>,
    /// Atoms from the plugin for its editor: port and type, then the body.
    to_ui: Vec<u8>,
    /// Notes it sent in the last block.
    made: Vec<MidiEvent>,
    /// Atoms from the editor, the same way.
    from_ui: Vec<u8>,
}

// Only touched while holding the plugin's mutex (the worker thread: see `Work`).
unsafe impl Send for Lv2Plugin {}

type Props = Vec<(u32, u32, Vec<u64>, usize)>;

unsafe extern "C" fn store(h: *mut c_void, key: u32, value: *const c_void, size: usize, kind: u32, flags: u32) -> u32 {
    // (only plain data makes sense in a file)
    if value.is_null() || flags & 1 == 0 {
        return 2;
    }
    let p = unsafe { &mut *(h as *mut Props) };
    let mut v = vec![0u64; size.div_ceil(8)];
    bytemuck::cast_slice_mut::<u64, u8>(&mut v)[..size].copy_from_slice(unsafe { std::slice::from_raw_parts(value.cast(), size) });
    p.retain(|x| x.0 != key);
    p.push((key, kind, v, size));
    0
}

unsafe extern "C" fn retrieve(h: *mut c_void, key: u32, size: *mut usize, kind: *mut u32, flags: *mut u32) -> *const c_void {
    let p = unsafe { &*(h as *const Props) };
    let Some(x) = p.iter().find(|x| x.0 == key) else { return std::ptr::null() };
    unsafe {
        if !size.is_null() {
            *size = x.3;
        }
        if !kind.is_null() {
            *kind = x.1;
        }
        if !flags.is_null() {
            *flags = 3;
        }
    }
    x.2.as_ptr().cast()
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(default)]
struct Saved {
    /// By symbol.
    controls: BTreeMap<String, f32>,
    /// By URI.
    params: BTreeMap<String, f32>,
    state: Vec<SavedProp>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedProp {
    key: String,
    kind: String,
    /// base64
    data: String,
}

unsafe fn find(lib: &libloading::Library, bundle: &CStr, uri: &str, offer: &Offer) -> Option<*const Descriptor> {
    let is = |d: *const Descriptor| unsafe { d.as_ref() }.is_some_and(|d| !d.uri.is_null() && unsafe { CStr::from_ptr(d.uri) }.to_bytes() == uri.as_bytes());
    unsafe {
        if let Ok(f) = lib.get::<unsafe extern "C" fn(u32) -> *const Descriptor>(b"lv2_descriptor\0") {
            for i in 0..100_000 {
                let d = f(i);
                if d.is_null() {
                    break;
                }
                if is(d) {
                    return Some(d);
                }
            }
        }
        if let Ok(f) = lib.get::<unsafe extern "C" fn(*const c_char, Features) -> *const LibDescriptor>(b"lv2_lib_descriptor\0") {
            let l = f(bundle.as_ptr(), offer.ptr()).as_ref()?;
            let get = l.get_plugin?;
            for i in 0..100_000 {
                let d = get(l.handle, i);
                if d.is_null() {
                    break;
                }
                if is(d) {
                    return Some(d);
                }
            }
        }
        None
    }
}

impl Lv2Plugin {
    pub fn load(bundle: &Path, uri: Option<&str>, rate: f64) -> Result<Self> {
        let mut all = read(bundle, uri)?;
        let at = all.iter().position(|i| i.unsupported.is_none()).unwrap_or(0);
        if all.is_empty() {
            return Err(anyhow!("no such plugin in {}", bundle.display()));
        }
        let info = all.swap_remove(at);
        if let Some(e) = &info.unsupported {
            return Err(anyhow!("{} can't be loaded: {e}", info.name));
        }
        let lib = unsafe { libloading::Library::new(&info.binary) }.map_err(|e| anyhow!("loading {}: {e}", info.binary.display()))?;
        let lib = std::mem::ManuallyDrop::new(lib);
        let ports = &info.ports;
        let pick = |k: Kind, input: bool| -> Vec<usize> { (0..ports.len()).filter(|&i| ports[i].kind == k && ports[i].input == input).collect() };
        let (audio_in, audio_out) = (pick(Kind::Audio, true), pick(Kind::Audio, false));
        let side: Vec<usize> = (0..audio_in.len()).filter(|&i| ports[audio_in[i]].sidechain).collect();
        let side = if side.len() == audio_in.len() { Vec::new() } else { side };
        // (control first, then any that understands)
        let atom = |f: &dyn Fn(&Port) -> bool| {
            let v: Vec<usize> = pick(Kind::Atom, true).into_iter().filter(|&i| f(&ports[i])).collect();
            v.iter().copied().find(|&i| ports[i].role == uri!(lv2 "control")).or(v.first().copied())
        };
        let hidden = |p: &Port| [uri!(lv2 "enabled"), uri!(lv2 "freeWheeling")].contains(&p.role.as_str()) || p.role.starts_with(uri!(time ""));
        let params = (0..ports.len())
            .filter(|&i| ports[i].kind == Kind::Control && ports[i].input && !hidden(&ports[i]))
            .map(Param::Port)
            .chain((0..info.params.len()).map(Param::Patch))
            .collect();
        let values: Vec<f32> = ports.iter().map(|p| if p.role == uri!(lv2 "enabled") { 1.0 } else if p.input { p.range.default } else { 0.0 }).collect();
        let mut me = Self {
            dual: audio_in.len() == 1 && audio_out.len() == 1 && !info.has_state && info.params.is_empty() && !info.instrument && info.ports.iter().all(|p| p.kind != Kind::Atom),
            instances: Vec::new(),
            desc: std::ptr::null(),
            rate,
            max_block: super::BLOCK,
            built: (0.0, 0),
            active: false,
            params,
            values2: values.clone().into(),
            values: values.into(),
            patch: info.params.iter().map(|p| p.range.default).collect(),
            tell: vec![false; info.params.len()],
            ask: !info.params.is_empty(),
            side,
            ins: Vec::new(),
            outs: Vec::new(),
            cv: (0..ports.len()).filter(|&i| ports[i].kind == Kind::Cv).map(|i| (i, Vec::new())).collect(),
            atoms: (0..ports.len()).filter(|&i| ports[i].kind == Kind::Atom).map(|i| (i, AtomBuf::new(ports[i].size.max(SEQUENCE)))).collect(),
            midi_port: atom(&|p| p.midi),
            time_port: atom(&|p| p.time),
            patch_port: atom(&|p| p.patch),
            latency_port: (0..ports.len()).find(|&i| ports[i].kind == Kind::Control && !ports[i].input && (ports[i].role == uri!(lv2 "latency") || ports[i].symbol == "latency")),
            keyed: false,
            transport: Transport::default(),
            told: None,
            mail: Vec::with_capacity(MAIL),
            editor: None,
            to_ui: Vec::with_capacity(MAIL),
            made: Vec::with_capacity(super::MAX_MADE),
            from_ui: Vec::with_capacity(MAIL),
            audio_in,
            audio_out,
            bundle: bundle.to_path_buf(),
            lib,
            info,
        };
        me.build(rate, super::BLOCK)?;
        Ok(me)
    }

    fn d(&self) -> &Descriptor {
        unsafe { &*self.desc }
    }

    unsafe fn extension<T>(&self, uri: &CStr) -> Option<&T> {
        unsafe { (self.d().extension_data?(uri.as_ptr()) as *const T).as_ref() }
    }

    /// Make the instances for this rate and block length, with the state there was.
    fn build(&mut self, rate: f64, max_block: usize) -> Result<()> {
        let max_block = max_block.max(super::BLOCK);
        if (self.built.0 - rate).abs() < 0.5 && self.built.1 >= max_block && !self.instances.is_empty() {
            return Ok(());
        }
        self.close_editor();
        let state = if self.instances.is_empty() { None } else { Some(self.props()) };
        self.free();
        let dir = CString::new(dir_text(&self.bundle))?;
        if self.desc.is_null() {
            // (the library may keep what it is given here: it stays loaded for good)
            let offer: &'static Offer = Box::leak(Box::new(Offer::plugin(rate, max_block, None)));
            let dir: &'static CStr = Box::leak(dir.clone().into_boxed_c_str());
            self.desc = unsafe { find(&self.lib, dir, &self.info.uri, offer) }.ok_or_else(|| anyhow!("{} isn't in {}", self.info.uri, self.info.binary.display()))?;
        }
        let make = self.d().instantiate.ok_or_else(|| anyhow!("an incomplete plugin"))?;
        let wants_work = unsafe { self.extension::<WorkerIface>(cstr!(uri!(work "interface"))) }.map(|w| w as *const WorkerIface);
        for _ in 0..if self.dual { 2 } else { 1 } {
            let work = wants_work.map(|_| Work::start());
            let offer = Offer::plugin(rate, max_block, work.as_ref());
            let handle = unsafe { make(self.desc, rate, dir.as_ptr(), offer.ptr()) };
            if handle.is_null() {
                if let Some(w) = work {
                    w.end();
                }
                self.free();
                return Err(anyhow!("{} could not be created", self.info.name));
            }
            if let (Some(w), Some(i)) = (&work, wants_work) {
                w.instance.store(handle, Ordering::Release);
                w.iface.store(i as *mut WorkerIface, Ordering::Release);
                w.wake.notify_all();
            }
            self.instances.push(Instance { handle, work, _offer: offer });
        }
        self.built = (rate, max_block);
        self.ins = vec![vec![0.0; max_block]; if self.dual { 2 } else { self.audio_in.len() }];
        self.outs = vec![vec![0.0; max_block]; if self.dual { 2 } else { self.audio_out.len() }];
        for (i, b) in self.cv.iter_mut() {
            *b = vec![self.info.ports[*i].range.default; max_block];
        }
        self.atoms.iter_mut().for_each(|a| a.1.clear());
        self.connect();
        self.told = None;
        self.ask = !self.info.params.is_empty();
        match state {
            Some(s) => self.restore(&s),
            None if !self.info.state.is_empty() => {
                let s = default_state(&self.info.state);
                self.restore(&s);
            }
            None => {}
        }
        Ok(())
    }

    fn connect(&mut self) {
        let Some(f) = self.d().connect_port else { return };
        for (k, inst) in self.instances.iter().enumerate() {
            for (i, p) in self.info.ports.iter().enumerate() {
                let at = |v: &[usize]| if self.dual { k } else { v.iter().position(|x| *x == i).unwrap_or(0) };
                let ptr: *mut c_void = match p.kind {
                    Kind::Audio if p.input => self.ins[at(&self.audio_in)].as_mut_ptr().cast(),
                    Kind::Audio => self.outs[at(&self.audio_out)].as_mut_ptr().cast(),
                    Kind::Control if k == 1 && !p.input => &mut self.values2[i] as *mut f32 as _,
                    Kind::Control => &mut self.values[i] as *mut f32 as _,
                    Kind::Cv => self.cv.iter_mut().find(|c| c.0 == i).map(|c| c.1.as_mut_ptr().cast()).unwrap_or(std::ptr::null_mut()),
                    Kind::Atom => self.atoms.iter_mut().find(|a| a.0 == i).map(|a| a.1.b.as_mut_ptr().cast()).unwrap_or(std::ptr::null_mut()),
                    Kind::Unused => std::ptr::null_mut(),
                };
                unsafe { f(inst.handle, i as u32, ptr) };
            }
        }
    }

    fn free(&mut self) {
        self.deactivate();
        for i in std::mem::take(&mut self.instances) {
            if let Some(w) = &i.work {
                w.end();
            }
            if let Some(f) = self.d().cleanup {
                unsafe { f(i.handle) };
            }
        }
    }

    /// What the plugin saves of itself.
    fn props(&self) -> Props {
        let mut out: Props = Vec::new();
        let Some(i) = self.instances.first() else { return out };
        if let Some(save) = unsafe { self.extension::<StateIface>(cstr!(uri!(state "interface"))) }.and_then(|s| s.save) {
            let _busy = i.work.as_ref().map(|w| w.busy.lock());
            let offer = Offer::plugin(self.built.0, self.built.1, i.work.as_ref());
            unsafe { save(i.handle, store, &mut out as *mut Props as _, 3, offer.ptr()) };
        }
        out
    }

    fn restore(&mut self, props: &Props) {
        for i in &self.instances {
            if let Some(f) = unsafe { self.extension::<StateIface>(cstr!(uri!(state "interface"))) }.and_then(|s| s.restore) {
                let _busy = i.work.as_ref().map(|w| w.busy.lock());
                let offer = Offer::plugin(self.built.0, self.built.1, i.work.as_ref());
                unsafe { f(i.handle, retrieve, props as *const Props as *mut c_void, 0, offer.ptr()) };
            }
        }
        self.ask = !self.info.params.is_empty();
    }

    fn atom_in(&mut self, port: usize) -> Option<&mut AtomBuf> {
        self.atoms.iter_mut().find(|a| a.0 == port).map(|a| &mut a.1)
    }

    /// Fill the atom inputs for this block.
    fn write_atoms(&mut self, frames: usize, events: &[MidiEvent]) {
        let u = u();
        for (i, a) in self.atoms.iter_mut() {
            if self.info.ports[*i].input { a.clear() } else { a.offer() }
        }
        let t = self.transport;
        let same = self.told.is_some_and(|(bpm, on, next, bar)| bpm == t.bpm && on == t.playing && bar == t.beats_per_bar && (!on || next == t.sample_pos));
        if let (Some(p), false) = (self.time_port, same) {
            let bar = t.beats_per_bar.max(1);
            let start = t.bar_start();
            let o = Object::new(u.position)
                .add(u.frame, u.long, &(t.sample_pos as i64).to_ne_bytes())
                .add(u.speed, u.float, &(t.playing as u8 as f32).to_ne_bytes())
                .add(u.bar, u.long, &((start / bar as f64).round() as i64).to_ne_bytes())
                .add(u.bar_beat, u.float, &((t.beat - start) as f32).to_ne_bytes())
                .add(u.beat_unit, u.int, &4i32.to_ne_bytes())
                .add(u.per_bar, u.float, &(bar as f32).to_ne_bytes())
                .add(u.per_minute, u.float, &(t.bpm as f32).to_ne_bytes());
            if let Some(a) = self.atom_in(p) {
                a.event(0, u.object, o.body());
            }
        }
        self.told = Some((t.bpm, t.playing, t.sample_pos + frames as u64, t.beats_per_bar));
        if let Some(p) = self.patch_port {
            let Some(at) = self.atoms.iter().position(|a| a.0 == p) else { return };
            for i in 0..self.tell.len() {
                if std::mem::take(&mut self.tell[i]) {
                    let x = &self.info.params[i];
                    let (b, n) = atom_bytes(x.kind, self.patch[i]);
                    let o = Object::new(u.set).add(u.property, u.urid, &x.urid.to_ne_bytes()).add(u.value, x.kind, &b[..n]);
                    self.atoms[at].1.event(0, u.object, o.body());
                }
            }
            if std::mem::take(&mut self.ask) {
                self.atoms[at].1.event(0, u.object, Object::new(u.get).body());
            }
        }
        for (port, kind, body) in packed(&self.from_ui) {
            if let Some(a) = self.atoms.iter_mut().find(|a| a.0 == port) {
                a.1.event(0, kind, body);
            }
        }
        self.from_ui.clear();
        if let Some(a) = self.midi_port.and_then(|p| self.atoms.iter_mut().find(|a| a.0 == p)) {
            for e in events.iter().filter(|e| (0x80..0xF0).contains(&e.status)) {
                let n = if matches!(e.status & 0xF0, 0xC0 | 0xD0) { 2 } else { 3 };
                a.1.event(e.offset.min(frames as u32 - 1), u.midi, &[e.status, e.d1, e.d2][..n]);
            }
        }
    }

    /// Hear what the plugin says about its parameters, and pass it on to its editor.
    fn read_atoms(&mut self) {
        let u = u();
        let listen = self.editor.is_some();
        self.made.clear();
        for (port, a) in self.atoms.iter().filter(|a| !self.info.ports[a.0].input) {
            for (at, _, b) in a.timed().filter(|e| e.1 == u.midi && !e.2.is_empty()) {
                let b = [b[0], b.get(1).copied().unwrap_or(0), b.get(2).copied().unwrap_or(0)];
                if let Some(e) = super::made_event(at, b).filter(|_| self.made.len() < super::MAX_MADE) {
                    self.made.push(e);
                }
            }
            for (kind, body) in a.events() {
                if kind == u.object || kind == u.blank {
                    let what = word(body, 4);
                    let mut take = |key: u32, k: u32, v: &[u8]| {
                        if let (Some(i), Some(v)) = (self.info.params.iter().position(|p| p.urid == key), number(k, v)) {
                            // (what was just set is still on its way)
                            if !self.tell[i] {
                                self.patch[i] = v;
                            }
                        }
                    };
                    if what == u.set {
                        let key = properties(body).find(|p| p.0 == u.property).map(|p| word(p.2, 0)).unwrap_or(0);
                        if let Some((_, k, v)) = properties(body).find(|p| p.0 == u.value) {
                            take(key, k, v);
                        }
                    } else if what == u.put {
                        if let Some((_, _, b)) = properties(body).find(|p| p.0 == u.body) {
                            properties(b).for_each(|(key, k, v)| take(key, k, v));
                        }
                    }
                }
                if listen {
                    pack(&mut self.to_ui, *port, kind, body);
                }
            }
        }
    }

    fn run(&mut self, frames: usize) {
        for i in &self.instances {
            if let Some(f) = self.d().run {
                unsafe { f(i.handle, frames as u32) };
            }
            let Some(w) = &i.work else { continue };
            let Some(iface) = (unsafe { w.iface.load(Ordering::Acquire).as_ref() }) else { continue };
            std::mem::swap(&mut *w.done.0.lock(), &mut self.mail);
            for d in letters(&self.mail) {
                if let Some(f) = iface.work_response {
                    unsafe { f(i.handle, d.len() as u32, d.as_ptr().cast()) };
                }
            }
            self.mail.clear();
            if let Some(f) = iface.end_run {
                unsafe { f(i.handle) };
            }
        }
    }
}

/// The state a bundle gives a new plugin.
fn default_state(state: &[(String, Term)]) -> Props {
    let u = u();
    state
        .iter()
        .filter_map(|(k, v)| {
            let (kind, bytes): (u32, Vec<u8>) = match v {
                Term::Iri(i) => match i.strip_prefix("file:") {
                    Some(p) => (map_str(uri!(atom "Path")), [p.as_bytes(), b"\0"].concat()),
                    None => (map_str(uri!(atom "URI")), [i.as_bytes(), b"\0"].concat()),
                },
                Term::Lit(t, kind) => {
                    let k = match kind.rsplit('#').next().unwrap_or("") {
                        "int" | "integer" | "Int" => u.int,
                        "long" | "Long" => u.long,
                        "float" | "decimal" | "Float" => u.float,
                        "double" | "Double" => u.double,
                        "boolean" | "Bool" => u.bool_,
                        "base64Binary" => {
                            use base64::Engine as _;
                            return Some((map_str(k), u.chunk, base64::engine::general_purpose::STANDARD.decode(t.split_whitespace().collect::<String>()).ok()?));
                        }
                        "Path" => return Some((map_str(k), map_str(uri!(atom "Path")), [t.as_bytes(), b"\0"].concat())),
                        _ => return Some((map_str(k), map_str(uri!(atom "String")), [t.as_bytes(), b"\0"].concat())),
                    };
                    let (b, n) = atom_bytes(k, v.num()?);
                    (k, b[..n].to_vec())
                }
                Term::Node(_) => return None,
            };
            Some((map_str(k), kind, bytes))
        })
        .map(|(k, kind, b)| {
            let mut v = vec![0u64; b.len().div_ceil(8)];
            bytemuck::cast_slice_mut::<u64, u8>(&mut v)[..b.len()].copy_from_slice(&b);
            (k, kind, v, b.len())
        })
        .collect()
}

impl Plugin for Lv2Plugin {
    fn name(&self) -> String {
        self.info.name.clone()
    }
    fn format(&self) -> Format {
        Format::Lv2
    }
    fn param_count(&mut self) -> usize {
        self.params.len()
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        let (name, r, v) = match self.params.get(index)? {
            Param::Port(i) => (&self.info.ports[*i].name, &self.info.ports[*i].range, self.values[*i]),
            Param::Patch(i) => (&self.info.params[*i].name, &self.info.params[*i].range, self.patch[*i]),
        };
        Some(ParamInfo { name: name.clone(), value: r.to_norm(v), default: r.to_norm(r.default), steps: r.steps() })
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        match self.params.get(index) {
            Some(Param::Port(i)) => self.values[*i] = self.info.ports[*i].range.from_norm(normalized),
            Some(Param::Patch(i)) => {
                self.patch[*i] = self.info.params[*i].range.from_norm(normalized);
                self.tell[*i] = true;
            }
            None => {}
        }
    }
    fn param_text(&mut self, index: usize) -> String {
        match self.params.get(index) {
            Some(Param::Port(i)) => self.info.ports[*i].range.text(self.values[*i]),
            Some(Param::Patch(i)) => self.info.params[*i].range.text(self.patch[*i]),
            None => String::new(),
        }
    }
    fn main_channels(&mut self) -> (usize, usize) {
        if self.dual { (2, 2) } else { (self.audio_in.len() - self.side.len(), self.audio_out.len()) }
    }
    fn is_instrument(&mut self) -> bool {
        self.info.instrument
    }
    fn is_active(&self) -> bool {
        self.active
    }

    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        if self.active && (self.rate - sample_rate).abs() < 0.5 && self.max_block >= max_block {
            return Ok(());
        }
        self.deactivate();
        self.build(sample_rate, max_block)?;
        (self.rate, self.max_block) = (sample_rate, max_block);
        if let Some(f) = self.d().activate {
            self.instances.iter().for_each(|i| unsafe { f(i.handle) });
        }
        self.active = true;
        self.told = None;
        if self.latency_port.is_some() {
            // an empty block tells the latency
            self.atoms.iter_mut().for_each(|(i, a)| if self.info.ports[*i].input { a.clear() } else { a.offer() });
            self.run(0);
        }
        Ok(())
    }
    fn clear(&mut self) {
        // (activating clears an instance, says the standard)
        if self.active {
            let (off, on) = (self.d().deactivate, self.d().activate);
            for i in &self.instances {
                // (its worker may still be at something. What was asked of it stays: it can be
                // a sample to load, which the plugin would wait for in vain)
                let _busy = i.work.as_ref().map(|w| w.busy.lock());
                for f in [off, on].into_iter().flatten() {
                    unsafe { f(i.handle) };
                }
            }
        }
    }
    fn deactivate(&mut self) {
        if std::mem::take(&mut self.active) {
            if let Some(f) = self.d().deactivate {
                self.instances.iter().for_each(|i| unsafe { f(i.handle) });
            }
        }
    }

    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let frames = output[0].len().min(self.max_block);
        if !self.active || frames == 0 {
            output[0].fill(0.0);
            output[1].fill(0.0);
            return;
        }
        if self.side.is_empty() {
            super::fill_inputs(input, &mut self.ins, frames);
        } else {
            let main = self.ins.len() - self.side.len();
            let mut c = 0;
            for (i, b) in self.ins.iter_mut().enumerate() {
                if self.side.contains(&i) {
                    if !self.keyed {
                        b[..frames].fill(0.0);
                    }
                    continue;
                }
                for (f, x) in b[..frames].iter_mut().enumerate() {
                    *x = if main == 1 { 0.5 * (input[0][f] + input[1][f]) } else if c < 2 { input[c][f] } else { 0.0 };
                }
                c += 1;
            }
        }
        for (i, p) in self.info.ports.iter().enumerate().filter(|(_, p)| p.kind == Kind::Control && p.input && p.role.starts_with(uri!(time ""))) {
            match p.role.as_str() {
                uri!(time "beatsPerMinute") => self.values[i] = self.transport.bpm as f32,
                uri!(time "speed") => self.values[i] = self.transport.playing as u8 as f32,
                uri!(time "beatsPerBar") => self.values[i] = self.transport.beats_per_bar as f32,
                _ => {}
            }
        }
        self.write_atoms(frames, events);
        self.run(frames);
        self.read_atoms();
        super::copy_outputs(&self.outs, output, frames);
    }

    fn made_notes(&mut self, out: &mut Vec<MidiEvent>) {
        out.append(&mut self.made);
    }
    fn set_transport(&mut self, t: &Transport) {
        self.transport = *t;
    }
    fn takes_sidechain(&self) -> bool {
        !self.side.is_empty()
    }
    fn set_sidechain(&mut self, key: Option<[&[f32]; 2]>) {
        self.keyed = key.is_some();
        if let Some(k) = key {
            for (n, i) in self.side.iter().enumerate() {
                let b = &mut self.ins[*i];
                let m = b.len().min(k[0].len());
                if self.side.len() == 1 {
                    b[..m].iter_mut().enumerate().for_each(|(f, x)| *x = 0.5 * (k[0][f] + k[1][f]));
                } else {
                    b[..m].copy_from_slice(&k[n % 2][..m]);
                }
            }
        }
    }
    fn latency(&mut self) -> usize {
        self.latency_port.map(|i| self.values[i]).filter(|v| v.is_finite() && *v > 0.0).map(|v| v.min(1e6) as usize).unwrap_or(0)
    }

    fn has_editor(&mut self) -> bool {
        self.info.ui.is_some()
    }
    fn open_editor(&mut self) -> Result<()> {
        if self.editor.is_some() {
            return Ok(());
        }
        let ui = self.info.ui.as_ref().ok_or_else(|| anyhow!("this plugin has no editor Karvus can show"))?;
        let symbols = self.info.ports.iter().map(|p| p.symbol.clone()).collect();
        let handle = self.instances.first().map(|i| i.handle).ok_or_else(|| anyhow!("the plugin isn't running"))?;
        self.to_ui.clear();
        self.editor = Some(ui::Editor::open(ui, &self.bundle, &self.info.uri, &self.info.name, handle, self.d().extension_data, symbols, self.built)?);
        // so it shows what the plugin plays
        self.ask = !self.info.params.is_empty();
        Ok(())
    }
    fn close_editor(&mut self) {
        self.editor = None;
        self.to_ui.clear();
    }
    fn editor_open(&self) -> bool {
        self.editor.is_some()
    }
    fn idle(&mut self) {
        let Some(e) = self.editor.as_mut() else { return };
        for (port, kind, data) in e.written() {
            let Some(p) = self.info.ports.get(port).filter(|p| p.input) else { continue };
            if kind == 0 && p.kind == Kind::Control {
                if let Some(v) = number(u().float, &data) {
                    self.values[port] = v;
                    e.known(port, v);
                }
            } else if kind == u().transfer && p.kind == Kind::Atom && data.len() >= 8 {
                if let Some(b) = data[8..].get(..word(&data, 0) as usize) {
                    pack(&mut self.from_ui, port, word(&data, 4), b);
                }
            }
        }
        for (i, _) in self.info.ports.iter().enumerate().filter(|(_, p)| p.kind == Kind::Control) {
            e.tell(i, self.values[i]);
        }
        for (port, kind, body) in packed(&self.to_ui) {
            e.atom(port as u32, kind, body);
        }
        self.to_ui.clear();
        if !e.idle() {
            self.close_editor();
        }
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        use base64::Engine as _;
        let ports = &self.info.ports;
        let s = Saved {
            controls: (0..ports.len()).filter(|&i| ports[i].kind == Kind::Control && ports[i].input && self.values[i].is_finite()).map(|i| (ports[i].symbol.clone(), self.values[i])).collect(),
            params: self.info.params.iter().zip(&self.patch).map(|(p, v)| (p.uri.clone(), *v)).collect(),
            state: self
                .props()
                .iter()
                .filter_map(|(k, t, v, n)| {
                    let name = |u: u32| unmap(u).map(|c| c.to_string_lossy().to_string());
                    let bytes = &bytemuck::cast_slice::<u64, u8>(v)[..*n];
                    // a number for a URI means nothing next time: its text does
                    let (kind, data) = if *t == u().urid { (uri!(atom "URID").to_string(), name(word(bytes, 0))?.into_bytes()) } else { (name(*t)?, bytes.to_vec()) };
                    Some(SavedProp { key: name(*k)?, kind, data: base64::engine::general_purpose::STANDARD.encode(data) })
                })
                .collect(),
        };
        serde_json::to_vec(&s).ok()
    }

    fn load_state(&mut self, data: &[u8]) -> bool {
        use base64::Engine as _;
        let Ok(s) = serde_json::from_slice::<Saved>(data) else { return false };
        for (i, p) in self.info.ports.iter().enumerate() {
            if let Some(v) = s.controls.get(&p.symbol).filter(|v| v.is_finite() && p.kind == Kind::Control && p.input) {
                self.values[i] = v.clamp(p.range.min, p.range.max);
            }
        }
        let mut props: Props = Vec::new();
        for p in &s.state {
            let Ok(mut b) = base64::engine::general_purpose::STANDARD.decode(&p.data) else { continue };
            if p.kind == uri!(atom "URID") {
                b = map_str(&String::from_utf8_lossy(&b)).to_ne_bytes().to_vec();
            }
            let mut v = vec![0u64; b.len().div_ceil(8)];
            bytemuck::cast_slice_mut::<u64, u8>(&mut v)[..b.len()].copy_from_slice(&b);
            props.push((map_str(&p.key), map_str(&p.kind), v, b.len()));
        }
        if !props.is_empty() {
            self.restore(&props);
        }
        for (i, p) in self.info.params.iter().enumerate() {
            if let Some(v) = s.params.get(&p.uri).filter(|v| v.is_finite()) {
                self.patch[i] = v.clamp(p.range.min, p.range.max);
                // with a state of its own the plugin knows already
                self.tell[i] = props.is_empty();
            }
        }
        true
    }
}

impl Drop for Lv2Plugin {
    fn drop(&mut self) {
        self.close_editor();
        self.free();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atoms_there_and_back() {
        let u = u();
        let mut b = AtomBuf::new(200);
        b.clear();
        b.event(3, u.midi, &[0x90, 60, 100]);
        let o = Object::new(u.set).add(u.property, u.urid, &7u32.to_ne_bytes()).add(u.value, u.float, &0.5f32.to_ne_bytes());
        b.event(5, u.object, o.body());
        // no room: left out, and nothing is written past the end
        b.event(9, u.object, &[1; 180]);
        let v: Vec<(u32, Vec<u8>)> = b.events().map(|e| (e.0, e.1.to_vec())).collect();
        assert_eq!((v.len(), v[0].1.as_slice()), (2, &[0x90, 60, 100][..]));
        let p: Vec<_> = properties(&v[1].1).map(|p| (p.0, number(p.1, p.2))).collect();
        assert_eq!(p, vec![(u.property, None), (u.value, Some(0.5))]);
        // a plugin that writes nonsense
        b.put(0, u32::MAX);
        b.put(16 + 8, u32::MAX - 3);
        assert_eq!(b.events().count(), 0);
        for (k, x) in [(u.int, 3.0), (u.long, -4.0), (u.double, 0.25), (u.bool_, 1.0)] {
            let (d, n) = atom_bytes(k, x);
            assert_eq!(number(k, &d[..n]), Some(x));
        }
    }

    #[test]
    fn mail_keeps_its_room() {
        let mut m = Vec::with_capacity(64);
        assert!(post(&mut m, &[1, 2, 3]) && post(&mut m, &[]) && post(&mut m, &[9; 16]));
        assert!(!post(&mut m, &[0; 16]), "full");
        assert_eq!(letters(&m).map(|d| d.len()).collect::<Vec<_>>(), [3, 0, 16]);
        assert!(m.capacity() == 64);
    }

    #[test]
    fn a_bundle_is_described_without_running_it() {
        let d = std::env::temp_dir().join(format!("karvus-lv2-{}.lv2", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let head = "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n@prefix doap: <http://usefulinc.com/ns/doap#> .\n@prefix atom: <http://lv2plug.in/ns/ext/atom#> .\n@prefix midi: <http://lv2plug.in/ns/ext/midi#> .\n";
        std::fs::write(d.join("manifest.ttl"), format!("{head}<urn:a> a lv2:Plugin ; lv2:binary <a.so> ; rdfs:seeAlso <a.ttl> .\n<urn:b> a lv2:Plugin ; lv2:binary <a.so> ; rdfs:seeAlso <a.ttl> .\n")).unwrap();
        std::fs::write(
            d.join("a.ttl"),
            format!("{head}<urn:a> a lv2:InstrumentPlugin ; doap:name \"Tone\" ; doap:maintainer [ <http://xmlns.com/foaf/0.1/name> \"Me\" ] ;\n lv2:port [ a lv2:InputPort , atom:AtomPort ; atom:supports midi:MidiEvent ; lv2:index 0 ; lv2:symbol \"in\" ] , [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 1 ; lv2:symbol \"out\" ] , [ a lv2:InputPort , lv2:ControlPort ; lv2:index 2 ; lv2:symbol \"cut\" ; lv2:name \"Cutoff\" ; lv2:default 100 ; lv2:minimum 20 ; lv2:maximum 2000 ; lv2:portProperty <http://lv2plug.in/ns/ext/port-props#logarithmic> ] .\n<urn:b> lv2:requiredFeature <urn:odd> .\n"),
        )
        .unwrap();
        let v = describe(&d).unwrap();
        assert_eq!(v.len(), 1, "one needs something odd");
        assert_eq!((v[0].r.name.as_str(), v[0].vendor.as_str(), v[0].instrument, v[0].r.sub_id.as_deref()), ("Tone", "Me", Some(true), Some("urn:a")));
        let i = &read(&d, Some("urn:a")).unwrap()[0];
        assert!((i.ports[2].range.from_norm(0.5) - 200.0).abs() < 0.01 && i.ports[2].name == "Cutoff" && i.binary == d.join("a.so"));
        assert!(Lv2Plugin::load(&d, Some("urn:a"), 48_000.0).is_err(), "there is no library");
        let _ = std::fs::remove_dir_all(d);
    }
}
