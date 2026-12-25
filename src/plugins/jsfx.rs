//! JSFX host: scripts in REAPER's effect language, run by ysfx (third_party/ysfx), which
//! compiles them to machine code. A script's sliders are its parameters.
//!
//! Its `@gfx` drawing runs on a thread of its own while the window is open: a slow drawing
//! never holds up the interface or the sound, and `gfx_showmenu` can wait for an answer. The
//! pictures are shown by `ui::jsfx`.

use super::{Format, MidiEvent, ParamInfo, Plugin, PluginRef, Transport};
use anyhow::{anyhow, Result};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Curve {
    def: f64,
    min: f64,
    max: f64,
    inc: f64,
    shape: u8,
    modifier: f64,
}

#[repr(C)]
struct TimeInfo {
    tempo: f64,
    playback_state: u32,
    time_position: f64,
    beat_position: f64,
    time_signature: [u32; 2],
}

#[repr(C)]
struct MidiOut {
    bus: u32,
    offset: u32,
    size: u32,
    data: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StateSlider {
    index: u32,
    value: f64,
}

#[repr(C)]
struct State {
    sliders: *mut StateSlider,
    slider_count: u32,
    data: *mut u8,
    data_size: usize,
}

#[repr(C)]
struct GfxConfig {
    user_data: *mut c_void,
    pixel_width: u32,
    pixel_height: u32,
    pixel_stride: u32,
    pixels: *mut u8,
    scale_factor: f64,
    show_menu: Option<extern "C" fn(*mut c_void, *const c_char, i32, i32) -> i32>,
    set_cursor: Option<extern "C" fn(*mut c_void, i32)>,
    get_drop_file: Option<extern "C" fn(*mut c_void, i32) -> *const c_char>,
}

#[repr(C)]
struct MenuInsn {
    opcode: c_int,
    id: u32,
    name: *const c_char,
    flags: u32,
}

#[repr(C)]
struct MenuList {
    insns: *mut MenuInsn,
    count: u32,
}

type Glyph = extern "C" fn(*const c_char, c_int, c_int, u32, *mut u8, c_int, c_int, c_int, c_int) -> c_int;

unsafe extern "C" {
    fn ysfx_config_new() -> *mut c_void;
    fn ysfx_config_free(c: *mut c_void);
    fn ysfx_set_import_root(c: *mut c_void, root: *const c_char);
    fn ysfx_set_data_root(c: *mut c_void, root: *const c_char);
    fn ysfx_get_import_root(c: *mut c_void) -> *const c_char;
    fn ysfx_get_data_root(c: *mut c_void) -> *const c_char;
    fn ysfx_guess_file_roots(c: *mut c_void, path: *const c_char);
    fn ysfx_register_builtin_audio_formats(c: *mut c_void);
    fn ysfx_set_log_reporter(c: *mut c_void, f: extern "C" fn(isize, c_int, *const c_char));
    fn ysfx_set_user_data(c: *mut c_void, data: isize);
    fn ysfx_lynx_set_path_filter(f: extern "C" fn(*const c_char) -> bool);
    fn ysfx_karvus_set_glyph_host(f: Glyph);
    fn ysfx_new(c: *mut c_void) -> *mut c_void;
    fn ysfx_free(fx: *mut c_void);
    fn ysfx_load_file(fx: *mut c_void, path: *const c_char, opts: u32) -> bool;
    fn ysfx_compile(fx: *mut c_void, opts: u32) -> bool;
    fn ysfx_init(fx: *mut c_void);
    fn ysfx_get_name(fx: *mut c_void) -> *const c_char;
    fn ysfx_get_num_inputs(fx: *mut c_void) -> u32;
    fn ysfx_get_num_outputs(fx: *mut c_void) -> u32;
    fn ysfx_get_gfx_dim(fx: *mut c_void, dim: *mut u32) -> bool;
    fn ysfx_has_section(fx: *mut c_void, t: u32) -> bool;
    fn ysfx_slider_exists(fx: *mut c_void, i: u32) -> bool;
    fn ysfx_slider_get_name(fx: *mut c_void, i: u32) -> *const c_char;
    fn ysfx_slider_get_curve(fx: *mut c_void, i: u32, c: *mut Curve) -> bool;
    fn ysfx_slider_is_enum(fx: *mut c_void, i: u32) -> bool;
    fn ysfx_slider_get_enum_names(fx: *mut c_void, i: u32, dest: *mut *const c_char, n: u32) -> u32;
    fn ysfx_slider_get_value(fx: *mut c_void, i: u32) -> f64;
    fn ysfx_slider_set_value(fx: *mut c_void, i: u32, v: f64, notify: bool);
    fn ysfx_normalized_to_ysfx_value(v: f64, c: *const Curve) -> f64;
    fn ysfx_ysfx_value_to_normalized(v: f64, c: *const Curve) -> f64;
    fn ysfx_set_block_size(fx: *mut c_void, n: u32);
    fn ysfx_set_sample_rate(fx: *mut c_void, sr: f64);
    fn ysfx_set_midi_capacity(fx: *mut c_void, n: u32, extensible: bool);
    fn ysfx_get_pdc_delay(fx: *mut c_void) -> f64;
    fn ysfx_set_time_info(fx: *mut c_void, t: *const TimeInfo);
    fn ysfx_send_midi(fx: *mut c_void, e: *const MidiOut) -> bool;
    fn ysfx_receive_midi(fx: *mut c_void, e: *mut MidiOut) -> bool;
    fn ysfx_process_float(fx: *mut c_void, ins: *const *const f32, outs: *const *mut f32, ni: u32, no: u32, n: u32);
    fn ysfx_save_state(fx: *mut c_void) -> *mut State;
    fn ysfx_load_state(fx: *mut c_void, s: *mut State) -> bool;
    fn ysfx_state_free(s: *mut State);
    fn ysfx_gfx_setup(fx: *mut c_void, c: *mut GfxConfig);
    fn ysfx_gfx_wants_retina(fx: *mut c_void) -> bool;
    fn ysfx_gfx_add_key(fx: *mut c_void, mods: u32, key: u32, press: bool);
    fn ysfx_gfx_update_mouse(fx: *mut c_void, mods: u32, x: i32, y: i32, buttons: u32, wheel: f64, hwheel: f64);
    fn ysfx_gfx_set_window_state(fx: *mut c_void, focus: bool, visible: bool, hover: bool);
    fn ysfx_gfx_run(fx: *mut c_void) -> bool;
    fn ysfx_get_requested_framerate(fx: *mut c_void) -> u32;
    fn ysfx_parse_menu(text: *const c_char) -> *mut MenuList;
    fn ysfx_menu_free(m: *mut MenuList);
}

const SECTION_SAMPLE: u32 = 4;
const SECTION_GFX: u32 = 5;
const SECTION_SERIALIZE: u32 = 6;

fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().trim().to_string() }
}

/// LICE's drawing library keeps shared scratch pictures: one `@gfx` at a time (and none
/// while a script is freed). Let go while a script waits for a menu.
struct Turn {
    taken: Mutex<bool>,
    free: Condvar,
}

static LICE: Turn = Turn { taken: Mutex::new(false), free: Condvar::new() };

struct Mine;

impl Turn {
    fn take(&self) {
        let mut t = self.taken.lock();
        while *t {
            self.free.wait(&mut t);
        }
        *t = true;
    }
    fn give(&self) {
        *self.taken.lock() = false;
        self.free.notify_one();
    }
    fn lock(&self) -> Mine {
        self.take();
        Mine
    }
}

impl Drop for Mine {
    fn drop(&mut self) {
        LICE.give();
    }
}

// ------------------------------------------------------------ what scripts may read

/// Folders scripts may read files from: the JSFX folders, and those of the scripts loaded.
static ROOTS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

fn allow(dir: &Path) {
    if let Ok(d) = crate::platform::canonicalize(dir) {
        let mut r = ROOTS.write();
        if !r.contains(&d) {
            r.push(d);
        }
    }
}

extern "C" fn may_read(path: *const c_char) -> bool {
    if path.is_null() {
        return false;
    }
    let p = PathBuf::from(unsafe { CStr::from_ptr(path) }.to_string_lossy().as_ref());
    if crate::platform::is_network_path(&p) {
        return false;
    }
    crate::platform::canonicalize(&p).is_ok_and(|p| ROOTS.read().iter().any(|r| p.starts_with(r)))
}

extern "C" fn log(to: isize, level: c_int, msg: *const c_char) {
    // (user data is the `Messages` of the script being loaded, cleared after loading)
    if level >= 1 && to != 0 {
        let m = unsafe { &*(to as *const Mutex<Vec<String>>) };
        let mut m = m.lock();
        if m.len() < 20 {
            m.push(text(msg));
        }
    }
}

fn setup() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for d in super::search_paths(Format::Jsfx) {
            allow(&d);
            // REAPER keeps samples and pictures beside Effects
            allow(&d.join("..").join("Data"));
        }
        unsafe {
            ysfx_lynx_set_path_filter(may_read);
            ysfx_karvus_set_glyph_host(glyph);
        }
    });
}

// ------------------------------------------------------------ finding scripts

/// What the header of a script says, without running anything.
#[derive(Clone, Debug, Default, PartialEq)]
struct Header {
    name: String,
    author: String,
    tags: String,
    instrument: bool,
}

/// None when the text isn't a JSFX (every one has a `desc:` line before its code).
fn header(src: &str) -> Option<Header> {
    let mut h = Header::default();
    let (mut found, mut pins, mut ins, mut outs) = (false, false, 0, 0);
    let mut code = false;
    for l in src.lines() {
        let l = l.trim();
        if l.starts_with('@') {
            code = true;
            break;
        }
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        match k.trim() {
            "desc" if !found => {
                h.name = v.to_string();
                found = true;
            }
            "author" => h.author = v.to_string(),
            "tags" => h.tags = v.to_string(),
            "in_pin" => {
                pins = true;
                ins += (!v.eq_ignore_ascii_case("none")) as u32;
            }
            "out_pin" => {
                pins = true;
                outs += (!v.eq_ignore_ascii_case("none")) as u32;
            }
            _ => {}
        }
    }
    if !found || !code {
        return None;
    }
    let tagged = h.tags.to_lowercase().split([' ', ',', ';']).any(|t| matches!(t, "instrument" | "synth" | "synthesis" | "synthesizer" | "sampler"));
    // sound out, none in, and it reads notes
    h.instrument = tagged || (pins && ins == 0 && outs > 0 && src.contains("midirecv"));
    Some(h)
}

fn read_header(path: &Path) -> Option<Header> {
    use std::io::Read as _;
    let mut b = Vec::new();
    std::fs::File::open(path).ok()?.take(1 << 20).read_to_end(&mut b).ok()?;
    if b[..b.len().min(4096)].contains(&0) {
        return None;
    }
    header(&String::from_utf8_lossy(&b))
}

/// Could this file be a script? `.jsfx`, or no extension (as REAPER's own) and a header.
pub fn is_script(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("jsfx") => true,
        Some(_) => false,
        None => std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() < 8 << 20) && read_header(path).is_some(),
    }
}

/// Reads only the header: nothing of the script runs.
pub fn describe(path: &Path) -> Result<Vec<super::db::Entry>> {
    let h = read_header(path).ok_or_else(|| anyhow!("not a JSFX script"))?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let name = if h.name.is_empty() { stem } else { h.name };
    Ok(vec![super::db::Entry {
        r: PluginRef { format: Format::Jsfx, path: path.to_path_buf(), sub_id: None, name },
        vendor: h.author,
        category: h.tags,
        instrument: Some(h.instrument),
    }])
}

// ------------------------------------------------------------ the script

struct Fx {
    p: *mut c_void,
    /// Held while `@gfx` runs, and while something runs that must not meet it (`@init`).
    run: Mutex<()>,
}

// ysfx keeps the sound thread and the drawing thread apart itself; the rest is behind `run`
// and the plugin's mutex.
unsafe impl Send for Fx {}
unsafe impl Sync for Fx {}

impl Drop for Fx {
    fn drop(&mut self) {
        let _l = LICE.lock();
        unsafe { ysfx_free(self.p) };
    }
}

struct Slider {
    index: u32,
    name: String,
    curve: Curve,
    names: Vec<String>,
    steps: u32,
}

impl Slider {
    fn norm(&self, v: f64) -> f64 {
        let n = if self.steps > 0 && self.curve.max != self.curve.min {
            (v - self.curve.min) / (self.curve.max - self.curve.min)
        } else {
            unsafe { ysfx_ysfx_value_to_normalized(v, &self.curve) }
        };
        if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 }
    }
    fn value(&self, n: f64) -> f64 {
        let n = if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 };
        if self.steps > 0 {
            let k = (n * self.steps as f64).round() / self.steps as f64;
            return self.curve.min + (self.curve.max - self.curve.min) * k;
        }
        let v = unsafe { ysfx_normalized_to_ysfx_value(n, &self.curve) };
        if v.is_finite() { v } else { self.curve.def }
    }
}

pub struct JsfxPlugin {
    fx: Arc<Fx>,
    name: String,
    sliders: Vec<Slider>,
    /// Channels of the script (0, 0 for one that only handles notes: sound passes through).
    pins: (usize, usize),
    has_gfx: bool,
    instrument: bool,
    serializes: bool,
    sample_rate: f64,
    /// Notes it sent in the last block.
    made: Vec<MidiEvent>,
    block: usize,
    active: bool,
    /// `@init` ran for these settings and nothing was played since.
    fresh: bool,
    ins: Vec<Vec<f32>>,
    outs: Vec<Vec<f32>>,
    in_ptrs: Vec<*const f32>,
    out_ptrs: Vec<*mut f32>,
    transport: Transport,
    keyed: bool,
    view: Option<Arc<View>>,
}

// Only touched while holding the plugin's mutex.
unsafe impl Send for JsfxPlugin {}

const STATE_MAGIC: &[u8] = b"KVJSFX1\0";

impl JsfxPlugin {
    pub fn load(path: &Path, sample_rate: f64) -> Result<Self> {
        setup();
        let head = read_header(path).ok_or_else(|| anyhow!("not a JSFX script"))?;
        let c = |p: &Path| CString::new(p.to_string_lossy().as_bytes()).map_err(|_| anyhow!("unusable path"));
        let file = c(path)?;
        let dir = path.parent().unwrap_or(Path::new("."));
        allow(dir);
        let said: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let why = |what: &str| {
            let m = said.lock().join("\n");
            if m.is_empty() { anyhow!("{what}") } else { anyhow!("{what}: {m}") }
        };
        unsafe {
            let cfg = ysfx_config_new();
            ysfx_set_log_reporter(cfg, log);
            ysfx_set_user_data(cfg, &said as *const _ as isize);
            ysfx_register_builtin_audio_formats(cfg);
            ysfx_guess_file_roots(cfg, file.as_ptr());
            if text(ysfx_get_import_root(cfg)).is_empty() {
                // the JSFX folder it is in, else its own
                let root = super::search_paths(Format::Jsfx).into_iter().find(|d| path.starts_with(d)).unwrap_or_else(|| dir.to_path_buf());
                ysfx_set_import_root(cfg, c(&root.join(""))?.as_ptr());
            }
            if text(ysfx_get_data_root(cfg)).is_empty() {
                let root = PathBuf::from(text(ysfx_get_import_root(cfg)));
                let data = [root.join("Data"), root.clone()].into_iter().find(|d| d.is_dir()).unwrap_or(root);
                ysfx_set_data_root(cfg, c(&data.join(""))?.as_ptr());
            }
            allow(Path::new(&text(ysfx_get_import_root(cfg))));
            allow(Path::new(&text(ysfx_get_data_root(cfg))));
            let fx = Arc::new(Fx { p: ysfx_new(cfg), run: Mutex::new(()) });
            // (the script holds the configuration from here)
            struct Quiet(*mut c_void);
            impl Drop for Quiet {
                fn drop(&mut self) {
                    unsafe {
                        ysfx_set_user_data(self.0, 0);
                        ysfx_config_free(self.0);
                    }
                }
            }
            let _quiet = Quiet(cfg);
            let p = fx.p;
            if !ysfx_load_file(p, file.as_ptr(), 0) {
                return Err(why("the script could not be read"));
            }
            if !ysfx_compile(p, if cfg!(jsfx_gfx) { 0 } else { 2 }) {
                return Err(why("the script has an error"));
            }
            let mut sliders = Vec::new();
            for i in 0..256u32 {
                if !ysfx_slider_exists(p, i) {
                    continue;
                }
                let mut curve = Curve::default();
                ysfx_slider_get_curve(p, i, &mut curve);
                let mut names = Vec::new();
                if ysfx_slider_is_enum(p, i) {
                    let n = ysfx_slider_get_enum_names(p, i, std::ptr::null_mut(), 0).min(10_000);
                    let mut v = vec![std::ptr::null(); n as usize];
                    ysfx_slider_get_enum_names(p, i, v.as_mut_ptr(), n);
                    names = v.into_iter().map(text).collect();
                }
                let count = (curve.max - curve.min).abs() / curve.inc.abs();
                let steps = if names.len() > 1 {
                    names.len() as u32 - 1
                } else if curve.inc.abs() >= 1.0 && curve.shape == 0 && (1.0..=10_000.0).contains(&count) && (count - count.round()).abs() < 1e-6 {
                    count.round() as u32
                } else {
                    0
                };
                // a leading "-" hides a slider in REAPER's own panel
                let name = text(ysfx_slider_get_name(p, i)).trim_start_matches('-').trim().to_string();
                let name = if name.is_empty() { format!("Slider {}", i + 1) } else { name };
                sliders.push(Slider { index: i, name, curve, names, steps });
            }
            let pins = (ysfx_get_num_inputs(p) as usize, ysfx_get_num_outputs(p) as usize);
            let sounds = ysfx_has_section(p, SECTION_SAMPLE) && pins.1 > 0;
            ysfx_set_midi_capacity(p, 4096, false);
            let name = Some(text(ysfx_get_name(p))).filter(|n| !n.is_empty()).unwrap_or(head.name);
            let mut me = Self {
                name,
                sliders,
                pins: if sounds { pins } else { (0, 0) },
                has_gfx: cfg!(jsfx_gfx) && ysfx_has_section(p, SECTION_GFX),
                instrument: head.instrument,
                serializes: ysfx_has_section(p, SECTION_SERIALIZE),
                sample_rate,
                made: Vec::with_capacity(super::MAX_MADE),
                block: super::BLOCK,
                active: false,
                fresh: false,
                ins: Vec::new(),
                outs: Vec::new(),
                in_ptrs: Vec::new(),
                out_ptrs: Vec::new(),
                transport: Transport::default(),
                keyed: false,
                view: None,
                fx,
            };
            me.init(false);
            Ok(me)
        }
    }

    /// Run `@init` for the current rate and block size; `keep` puts back what the script
    /// saves of itself (`@serialize`).
    fn init(&mut self, keep: bool) {
        let state = if keep && self.serializes { self.save_state() } else { None };
        if let Some(v) = &self.view {
            v.answer_menu(0);
        }
        {
            let _r = self.fx.run.lock();
            unsafe {
                ysfx_set_sample_rate(self.fx.p, self.sample_rate);
                ysfx_set_block_size(self.fx.p, self.block as u32);
                ysfx_init(self.fx.p);
            }
        }
        // @slider often works out the latency: an empty block runs it (and @block, so what
        // the script keeps comes back after it)
        unsafe { ysfx_process_float(self.fx.p, std::ptr::null(), std::ptr::null(), 0, 0, 0) };
        if let Some(s) = state {
            self.load_state(&s);
        }
        self.fresh = true;
    }

    fn passes(&self) -> bool {
        self.pins.1 == 0
    }
}

impl Plugin for JsfxPlugin {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn format(&self) -> Format {
        Format::Jsfx
    }
    fn param_count(&mut self) -> usize {
        self.sliders.len()
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        let s = self.sliders.get(index)?;
        let v = unsafe { ysfx_slider_get_value(self.fx.p, s.index) };
        Some(ParamInfo { name: s.name.clone(), value: s.norm(v), default: s.norm(s.curve.def), steps: s.steps })
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        if let Some(s) = self.sliders.get(index) {
            unsafe { ysfx_slider_set_value(self.fx.p, s.index, s.value(normalized), true) };
        }
    }
    fn param_text(&mut self, index: usize) -> String {
        let Some(s) = self.sliders.get(index) else { return String::new() };
        let v = unsafe { ysfx_slider_get_value(self.fx.p, s.index) };
        if !s.names.is_empty() {
            return s.names.get((v - s.curve.min).round().max(0.0) as usize).cloned().unwrap_or_default();
        }
        let digits = if s.curve.inc.abs() >= 1.0 { 0 } else if s.curve.inc > 0.0 { (-s.curve.inc.log10()).ceil().clamp(1.0, 5.0) as usize } else { 3 };
        format!("{v:.digits$}")
    }
    /// The slider's number in the script.
    fn param_id(&mut self, index: usize) -> Option<u32> {
        self.sliders.get(index).map(|s| s.index)
    }
    fn main_channels(&mut self) -> (usize, usize) {
        if self.passes() { (2, 2) } else { self.pins }
    }
    fn is_instrument(&mut self) -> bool {
        self.instrument
    }
    fn is_active(&self) -> bool {
        self.active
    }

    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        let same = (self.sample_rate - sample_rate).abs() < 0.5;
        if self.active && same && self.ins.iter().chain(&self.outs).all(|b| b.len() >= max_block) {
            return Ok(());
        }
        let block = max_block.max(1);
        if !(self.fresh && same && self.block == block) {
            self.sample_rate = sample_rate;
            self.block = block;
            self.init(true);
        }
        self.ins = vec![vec![0.0; block]; self.pins.0];
        self.outs = vec![vec![0.0; block]; self.pins.1];
        self.in_ptrs = self.ins.iter().map(|b| b.as_ptr()).collect();
        self.out_ptrs = self.outs.iter_mut().map(|b| b.as_mut_ptr()).collect();
        self.active = true;
        Ok(())
    }
    fn deactivate(&mut self) {
        self.active = false;
    }

    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let frames = output[0].len().min(self.block);
        if !self.active || frames == 0 {
            output[0].fill(0.0);
            output[1].fill(0.0);
            return;
        }
        self.fresh = false;
        // the key signal (channels 3 and 4) is already in place: see `set_sidechain`
        let main = self.ins.len().min(2);
        super::fill_inputs(input, &mut self.ins[..main], frames);
        if !self.keyed {
            self.ins.iter_mut().skip(2).for_each(|b| b[..frames].fill(0.0));
        }
        let t = &self.transport;
        let info = TimeInfo {
            tempo: t.bpm,
            playback_state: t.playing as u32,
            time_position: t.sample_pos as f64 / self.sample_rate,
            beat_position: t.beat,
            time_signature: [t.beats_per_bar.max(1), 4],
        };
        unsafe {
            ysfx_set_time_info(self.fx.p, &info);
            for e in events.iter().filter(|e| (0x80..0xF0).contains(&e.status)) {
                let data = [e.status, e.d1, e.d2];
                let size = if matches!(e.status & 0xF0, 0xC0 | 0xD0) { 2 } else { 3 };
                ysfx_send_midi(self.fx.p, &MidiOut { bus: 0, offset: e.offset.min(frames as u32 - 1), size, data: data.as_ptr() });
            }
            ysfx_process_float(self.fx.p, self.in_ptrs.as_ptr(), self.out_ptrs.as_ptr(), self.ins.len() as u32, self.outs.len() as u32, frames as u32);
            self.made.clear();
            let mut e = MidiOut { bus: 0, offset: 0, size: 0, data: std::ptr::null() };
            while ysfx_receive_midi(self.fx.p, &mut e) {
                if e.data.is_null() || !(2..=3).contains(&e.size) || self.made.len() >= super::MAX_MADE {
                    continue;
                }
                let d = std::slice::from_raw_parts(e.data, e.size as usize);
                self.made.extend(super::made_event(e.offset, [d[0], d[1], d.get(2).copied().unwrap_or(0)]));
            }
        }
        if self.passes() {
            for (o, i) in output.into_iter().zip(input) {
                let n = i.len().min(frames);
                o[..n].copy_from_slice(&i[..n]);
                o[n..].fill(0.0);
            }
        } else {
            super::copy_outputs(&self.outs, output, frames);
        }
    }

    fn made_notes(&mut self, out: &mut Vec<MidiEvent>) {
        out.append(&mut self.made);
    }
    fn set_transport(&mut self, t: &Transport) {
        self.transport = *t;
    }
    /// Scripts read a key signal from channels 3 and 4.
    fn takes_sidechain(&self) -> bool {
        self.pins.0 >= 3
    }
    fn set_sidechain(&mut self, key: Option<[&[f32]; 2]>) {
        self.keyed = false;
        if let Some(k) = key {
            for (b, x) in self.ins.iter_mut().skip(2).zip(k) {
                let n = b.len().min(x.len());
                b[..n].copy_from_slice(&x[..n]);
                self.keyed = true;
            }
        }
    }
    fn latency(&mut self) -> usize {
        let d = unsafe { ysfx_get_pdc_delay(self.fx.p) };
        if d.is_finite() { d.clamp(0.0, 1e6) as usize } else { 0 }
    }

    fn has_editor(&mut self) -> bool {
        self.has_gfx
    }
    fn open_editor(&mut self) -> Result<()> {
        if !self.has_gfx {
            return Err(anyhow!("this script draws nothing: use its sliders"));
        }
        if !self.editor_open() {
            let mut dim = [0u32; 2];
            unsafe { ysfx_get_gfx_dim(self.fx.p, dim.as_mut_ptr()) };
            let size = |d: u32, or: u32| if d == 0 { or } else { d.clamp(60, 4096) };
            self.view = Some(View::open(self.fx.clone(), self.name.clone(), (size(dim[0], 640), size(dim[1], 400))));
        }
        Ok(())
    }
    fn close_editor(&mut self) {
        if let Some(v) = self.view.take() {
            v.close();
        }
    }
    fn editor_open(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.is_open())
    }
    fn idle(&mut self) {}

    fn save_state(&mut self) -> Option<Vec<u8>> {
        unsafe {
            let s = ysfx_save_state(self.fx.p);
            let r = s.as_ref()?;
            let mut out = STATE_MAGIC.to_vec();
            out.extend(r.slider_count.to_le_bytes());
            if r.slider_count > 0 {
                for x in std::slice::from_raw_parts(r.sliders, r.slider_count as usize) {
                    out.extend(x.index.to_le_bytes());
                    out.extend(x.value.to_le_bytes());
                }
            }
            if r.data_size > 0 {
                out.extend(std::slice::from_raw_parts(r.data, r.data_size));
            }
            ysfx_state_free(s);
            Some(out)
        }
    }
    fn load_state(&mut self, data: &[u8]) -> bool {
        let Some(d) = data.strip_prefix(STATE_MAGIC) else { return false };
        let Some((n, mut d)) = d.split_at_checked(4) else { return false };
        let n = u32::from_le_bytes(n.try_into().unwrap());
        let mut sliders = Vec::new();
        for _ in 0..n.min(256) {
            let Some((x, rest)) = d.split_at_checked(12) else { return false };
            let value = f64::from_le_bytes(x[4..].try_into().unwrap());
            if value.is_finite() {
                sliders.push(StateSlider { index: u32::from_le_bytes(x[..4].try_into().unwrap()), value });
            }
            d = rest;
        }
        let mut bytes = d.to_vec();
        // sliders the file doesn't name go back to their defaults
        let mut s = State { sliders: sliders.as_mut_ptr(), slider_count: sliders.len() as u32, data: bytes.as_mut_ptr(), data_size: bytes.len() };
        self.fresh = false;
        unsafe { ysfx_load_state(self.fx.p, &mut s) }
    }
}

impl Drop for JsfxPlugin {
    fn drop(&mut self) {
        self.close_editor();
    }
}

// ------------------------------------------------------------ the picture of @gfx

/// An entry of a menu a script shows (`gfx_showmenu`).
#[derive(Clone, Debug, PartialEq)]
pub enum MenuItem {
    Separator,
    Item { id: i32, name: String, disabled: bool, checked: bool },
    Sub { name: String, disabled: bool, items: Vec<MenuItem> },
}

/// What the window tells the script, and the other way round.
#[derive(Default)]
struct Talk {
    /// Points, and pixels per point.
    size: (u32, u32),
    ppp: f64,
    mouse: (i32, i32),
    mods: u32,
    buttons: u32,
    /// Presses and releases not told yet: one per drawing, so a quick click isn't missed.
    clicks: VecDeque<(u32, i32, i32)>,
    wheel: (f64, f64),
    keys: VecDeque<(u32, u32, bool)>,
    focus: bool,
    hover: bool,
    frame: Option<egui::ColorImage>,
    menu: Option<(Vec<MenuItem>, i32, i32)>,
    answer: Option<i32>,
}

pub struct View {
    pub title: String,
    pub id: u64,
    /// The size the script asks for.
    pub wants: (u32, u32),
    open: AtomicBool,
    talk: Mutex<Talk>,
    answered: Condvar,
}

/// The open pictures, drawn by `ui::jsfx`.
static VIEWS: Mutex<Vec<Weak<View>>> = Mutex::new(Vec::new());
/// Woken when a new picture is ready.
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

pub fn views(ctx: &egui::Context) -> Vec<Arc<View>> {
    let _ = CONTEXT.set(ctx.clone());
    let mut v = VIEWS.lock();
    v.retain(|w| w.upgrade().is_some_and(|x| x.is_open()));
    v.iter().filter_map(|w| w.upgrade()).collect()
}

fn wake() {
    if let Some(c) = CONTEXT.get() {
        c.request_repaint();
    }
}

impl View {
    fn open(fx: Arc<Fx>, title: String, wants: (u32, u32)) -> Arc<View> {
        static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let v = Arc::new(View {
            title,
            id: ID.fetch_add(1, Ordering::Relaxed),
            wants,
            open: AtomicBool::new(true),
            talk: Mutex::new(Talk { size: wants, ppp: 1.0, ..Default::default() }),
            answered: Condvar::new(),
        });
        VIEWS.lock().push(Arc::downgrade(&v));
        let me = v.clone();
        let _ = std::thread::Builder::new().name("jsfx-gfx".into()).spawn(move || me.draw(fx));
        wake();
        v
    }
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }
    pub fn close(&self) {
        self.open.store(false, Ordering::Release);
        self.answer_menu(0);
        wake();
    }
    /// The size of the window's picture in points, and the pixels per point.
    pub fn set_size(&self, size: (u32, u32), ppp: f64) {
        let mut t = self.talk.lock();
        t.size = (size.0.clamp(16, 8192), size.1.clamp(16, 8192));
        t.ppp = if ppp.is_finite() { ppp.clamp(1.0, 4.0) } else { 1.0 };
    }
    /// Buttons: 1 left, 2 middle, 4 right; mods: 1 shift, 2 ctrl, 4 alt, 8 super.
    pub fn mouse(&self, x: i32, y: i32, buttons: u32, mods: u32, wheel: (f64, f64)) {
        let mut t = self.talk.lock();
        t.mouse = (x, y);
        t.mods = mods;
        if buttons != t.buttons && t.clicks.len() < 64 {
            t.clicks.push_back((buttons, x, y));
        }
        t.buttons = buttons;
        t.wheel.0 += wheel.0;
        t.wheel.1 += wheel.1;
    }
    /// `key`: a character, or one of ysfx's numbers for the others (see `ui::jsfx`).
    pub fn key(&self, mods: u32, key: u32, press: bool) {
        let mut t = self.talk.lock();
        if t.keys.len() < 256 {
            t.keys.push_back((mods, key, press));
        }
    }
    pub fn window(&self, focus: bool, hover: bool) {
        let mut t = self.talk.lock();
        (t.focus, t.hover) = (focus, hover);
    }
    /// The picture, when there is a new one.
    pub fn take_frame(&self) -> Option<egui::ColorImage> {
        self.talk.lock().frame.take()
    }
    pub fn menu(&self) -> Option<(Vec<MenuItem>, i32, i32)> {
        self.talk.lock().menu.clone()
    }
    /// 0: closed without a choice.
    pub fn answer_menu(&self, id: i32) {
        let mut t = self.talk.lock();
        if t.menu.take().is_some() {
            t.answer = Some(id);
            t.clicks.clear();
            self.answered.notify_all();
        }
    }

    /// The drawing thread.
    fn draw(self: Arc<Self>, fx: Arc<Fx>) {
        let mut pixels: Vec<u32> = Vec::new();
        let mut have = (0u32, 0u32, 0.0f64);
        let mut next = std::time::Instant::now();
        while self.is_open() {
            let (dirty, w, h) = {
                let _r = fx.run.lock();
                let _l = LICE.lock();
                let mut t = self.talk.lock();
                // a script that knows about fine screens draws at their resolution
                let scale = if unsafe { ysfx_gfx_wants_retina(fx.p) } { t.ppp } else { 1.0 };
                let (w, h) = ((t.size.0 as f64 * scale).round() as u32, (t.size.1 as f64 * scale).round() as u32);
                let (b, x, y) = t.clicks.pop_front().unwrap_or((t.buttons, t.mouse.0, t.mouse.1));
                let at = |v: i32| (v as f64 * scale) as i32;
                let (mods, wheel, focus, hover) = (t.mods, std::mem::take(&mut t.wheel), t.focus, t.hover);
                let keys: Vec<_> = t.keys.drain(..).collect();
                drop(t);
                let fresh = have != (w, h, scale);
                unsafe {
                    if fresh {
                        pixels = vec![0xFF00_0000; w as usize * h as usize];
                        have = (w, h, scale);
                        ysfx_gfx_setup(
                            fx.p,
                            &mut GfxConfig {
                                user_data: Arc::as_ptr(&self) as *mut c_void,
                                pixel_width: w,
                                pixel_height: h,
                                pixel_stride: 0,
                                pixels: pixels.as_mut_ptr().cast(),
                                scale_factor: scale,
                                show_menu: Some(show_menu),
                                set_cursor: None,
                                get_drop_file: None,
                            },
                        );
                    }
                    ysfx_gfx_set_window_state(fx.p, focus, true, hover);
                    ysfx_gfx_update_mouse(fx.p, mods, at(x), at(y), b, wheel.0, wheel.1);
                    for (m, k, press) in keys {
                        ysfx_gfx_add_key(fx.p, m, k, press);
                    }
                    (ysfx_gfx_run(fx.p) || fresh, w, h)
                }
            };
            if dirty {
                let px: Vec<egui::Color32> = pixels.iter().map(|p| egui::Color32::from_rgb((p >> 16) as u8, (p >> 8) as u8, *p as u8)).collect();
                let img = egui::ColorImage::new([w as usize, h as usize], px);
                self.talk.lock().frame = Some(img);
                wake();
            }
            let fps = unsafe { ysfx_get_requested_framerate(fx.p) }.clamp(5, 120);
            next += std::time::Duration::from_secs_f64(1.0 / fps as f64);
            let now = std::time::Instant::now();
            // (always leave some room: the sound and `@init` wait for nothing else here)
            next = next.max(now + std::time::Duration::from_millis(2));
            std::thread::sleep(next - now);
        }
        // the pixels go away with this thread
        let _r = fx.run.lock();
        let _l = LICE.lock();
        let mut none = [0u32; 1];
        unsafe {
            ysfx_gfx_setup(
                fx.p,
                &mut GfxConfig { user_data: std::ptr::null_mut(), pixel_width: 0, pixel_height: 0, pixel_stride: 0, pixels: none.as_mut_ptr().cast(), scale_factor: 1.0, show_menu: None, set_cursor: None, get_drop_file: None },
            )
        };
    }
}

fn read_menu(spec: *const c_char) -> Vec<MenuItem> {
    let mut stack: Vec<(String, bool, Vec<MenuItem>)> = vec![Default::default()];
    unsafe {
        let m = ysfx_parse_menu(spec);
        let Some(r) = m.as_ref() else { return Vec::new() };
        for i in 0..r.count as usize {
            let x = &*r.insns.add(i);
            let disabled = x.flags & 1 != 0;
            let put = |s: &mut Vec<(String, bool, Vec<MenuItem>)>, it| if let Some(t) = s.last_mut() { t.2.push(it) };
            match x.opcode {
                0 => put(&mut stack, MenuItem::Item { id: x.id as i32, name: text(x.name), disabled, checked: x.flags & 2 != 0 }),
                1 => put(&mut stack, MenuItem::Separator),
                2 => stack.push((text(x.name), disabled, Vec::new())),
                _ if stack.len() > 1 => {
                    let (name, disabled, items) = stack.pop().unwrap();
                    put(&mut stack, MenuItem::Sub { name, disabled, items });
                }
                _ => {}
            }
        }
        ysfx_menu_free(m);
    }
    while stack.len() > 1 {
        let (name, disabled, items) = stack.pop().unwrap();
        stack.last_mut().unwrap().2.push(MenuItem::Sub { name, disabled, items });
    }
    stack.pop().unwrap().2
}

/// On the drawing thread, inside `ysfx_gfx_run`: waits until the window has an answer.
extern "C" fn show_menu(view: *mut c_void, spec: *const c_char, x: i32, y: i32) -> i32 {
    let v = unsafe { &*(view as *const View) };
    let items = read_menu(spec);
    if items.is_empty() || !v.is_open() {
        return 0;
    }
    let mut t = v.talk.lock();
    t.answer = None;
    t.menu = Some((items, x, y));
    wake();
    // other scripts may draw meanwhile (this thread holds the lock: see `draw`)
    LICE.give();
    while v.is_open() && t.answer.is_none() {
        v.answered.wait_for(&mut t, std::time::Duration::from_millis(200));
    }
    let a = t.answer.take().unwrap_or(0);
    t.menu = None;
    drop(t);
    LICE.take();
    a
}

/// One character of a `@gfx` text (see WDL/lice/lice_text.h).
extern "C" fn glyph(face: *const c_char, height: c_int, flags: c_int, ch: u32, buf: *mut u8, stride: c_int, w: c_int, h: c_int, left: c_int) -> c_int {
    use ab_glyph::{Font as _, ScaleFont as _};
    static FONTS: OnceLock<[ab_glyph::FontArc; 2]> = OnceLock::new();
    let fonts = FONTS.get_or_init(|| [epaint_default_fonts::UBUNTU_LIGHT, epaint_default_fonts::HACK_REGULAR].map(|b| ab_glyph::FontArc::try_from_slice(b).expect("built-in font")));
    let Some(c) = char::from_u32(ch) else { return 0 };
    if buf.is_null() || w <= 0 || h <= 0 || stride < w {
        return 0;
    }
    let face = text(face).to_lowercase();
    let mono = ["mono", "courier", "consol", "hack", "fixed", "terminal", "menlo", "monaco", "code"].iter().any(|m| face.contains(m));
    let f = fonts[mono as usize].as_scaled(ab_glyph::PxScale::from(height as f32));
    let id = f.glyph_id(c);
    if id.0 == 0 {
        return 0;
    }
    let out = unsafe { std::slice::from_raw_parts_mut(buf, (stride * h) as usize) };
    // the light face is thin at these sizes: drawn twice for bold, and slightly for the rest
    let bold = flags & 1 != 0;
    let mut put = |dx: f32, gain: f32| {
        let g = id.with_scale_and_position(f.scale(), ab_glyph::point(left as f32 + dx, f.ascent()));
        if let Some(o) = f.font().outline_glyph(g) {
            let b = o.px_bounds();
            o.draw(|x, y, v| {
                let (px, py) = (x as i32 + b.min.x as i32, y as i32 + b.min.y as i32);
                if (0..w).contains(&px) && (0..h).contains(&py) {
                    let at = &mut out[(py * stride + px) as usize];
                    *at = (*at as f32 + v * 255.0 * gain).min(255.0) as u8;
                }
            });
        }
    };
    put(0.0, 1.0);
    put(if bold { 1.0 } else { 0.35 }, if bold { 1.0 } else { 0.45 });
    (f.h_advance(id).round() as c_int + bold as c_int).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioBuf;

    fn script(name: &str, src: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("karvus-jsfx-{name}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        let p = d.join(name);
        std::fs::write(&p, src).unwrap();
        (d, p)
    }

    const GAIN: &str = "desc:Test gain\nauthor:Somebody\ntags:utility\n\
        slider1:0<-60,24,0.1>Gain (dB)\nslider2:1<0,2,1{Left,Both,Right}>Side\nslider5:-3<-10,10,1>-Hidden\n\
        @init\ncount=0;\n@slider\ng=2^(slider1/6);pdc_delay=slider2==2?32:0;\n@block\ncount+=1;\n\
        @sample\nslider2<=1?spl0*=g;\nslider2>=1?spl1*=g;\n@serialize\nfile_var(0,count);\n\
        @gfx 200 100\ngfx_set(1,0,0);gfx_rect(0,0,gfx_w,gfx_h/2);gfx_set(1,1,1);gfx_x=10;gfx_y=60;gfx_setfont(1,\"Arial\",24);gfx_drawstr(\"Hi\");\n\
        mouse_cap&1?(gfx_set(0,1,0);gfx_rect(mouse_x,mouse_y,4,4);r=gfx_showmenu(\"One|!Two|>More|#Deep|<Last\");r?slider1=r;);\n";

    #[test]
    fn headers() {
        let h = header(GAIN).unwrap();
        assert_eq!((h.name.as_str(), h.author.as_str(), h.instrument), ("Test gain", "Somebody", false));
        assert!(header("just some text: with colons\n").is_none());
        assert!(header("desc:S\nin_pin:none\nout_pin:L\nout_pin:R\n@block\nmidirecv(a,b,c);\n@sample\nspl0=0;").unwrap().instrument);
        assert!(header("desc:S\ntags: instrument, sampler\n@sample\nspl0=0;").unwrap().instrument);
    }

    #[test]
    fn a_script_plays_and_remembers() {
        let (dir, path) = script("gain.jsfx", GAIN);
        let mut p = JsfxPlugin::load(&path, 48_000.0).unwrap();
        assert_eq!((p.param_count(), p.main_channels(), p.has_editor()), (3, (2, 2), cfg!(jsfx_gfx)));
        assert_eq!((p.param_text(1).as_str(), p.param_info(1).unwrap().steps, p.param_info(2).unwrap().name.as_str()), ("Both", 2, "Hidden"));
        let x = AudioBuf::from_channels(vec![vec![0.25; 2000]; 2], 48_000);
        // +6 dB is twice as loud, only on the right
        let six = (66.0f64) / 84.0;
        p.set_param(0, six);
        p.set_param(1, 1.0);
        assert!(p.param_text(0).starts_with("6.0"), "{}", p.param_text(0));
        let y = p.process(&x, 0.0).unwrap();
        assert!((y.channels[0][1000] - 0.25).abs() < 1e-6 && (y.channels[1][1000] - 0.5).abs() < 1e-3, "{:?}", (y.channels[0][1000], y.channels[1][1000]));
        assert_eq!(p.latency(), 32, "told by @slider");
        let s = p.save_state().unwrap();
        let mut q = JsfxPlugin::load(&path, 44_100.0).unwrap();
        assert!(q.load_state(&s) && q.param_text(1) == "Right");
        // @init at a new rate doesn't lose what @serialize keeps
        q.activate(96_000.0, 256).unwrap();
        assert_eq!(q.save_state().unwrap()[STATE_MAGIC.len()..], s[STATE_MAGIC.len()..], "kept through a change of rate");
        assert!(!q.load_state(b"nonsense"));
        let (_, bad) = script("bad.jsfx", "desc:Bad\n@sample\nspl0=(;\n");
        assert!(JsfxPlugin::load(&bad, 48_000.0).is_err());
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(bad.parent().unwrap());
    }

    /// Things a broken or hostile script does that once touched memory beside its own.
    #[test]
    fn scripts_stay_in_their_memory() {
        let src = "desc:Edges\nslider1:0<0,100,1>Length\nconfig: a \"b\n@init\n\
            s=#;strcpy(s,\"abcdefgh\");str_setchar(s,7,1,'d');str_setchar(s,-1,1,'i');str_setchar(s,8,65);\n\
            slider1=strlen(s)+(str_getchar(s,7)=='h'?50:0);\n@sample\nspl0=spl0;\n\
            @gfx 64 64\ngfx_transformblit(-1,0,0,64,64,65536,32768,0);gfx_transformblit(-1,0,0,64,64,46341,46341,0);gfx_transformblit(-1,0,0,64,64,2,2,-5);gfx_transformblit(-1,0,0,64,64,2,2,134217727);\n";
        let (dir, path) = script("edges.jsfx", src);
        let mut p = JsfxPlugin::load(&path, 48_000.0).unwrap();
        assert!(p.param_text(0).starts_with("59"), "nine letters, the eighth untouched: {}", p.param_text(0));
        if cfg!(jsfx_gfx) {
            p.open_editor().unwrap();
            let v = p.view.clone().unwrap();
            assert!((0..500).any(|_| v.take_frame().is_some() || { std::thread::sleep(std::time::Duration::from_millis(10)); false }), "it draws, and goes on");
        }
        for line in ["config: a", "config: a b", "config: a \"b", "config: a 'b' 1", "config: a \"b\" 1 2=\"c"] {
            std::fs::write(&path, format!("desc:C\n{line}\n@sample\nspl0=0;\n")).unwrap();
            let _ = JsfxPlugin::load(&path, 48_000.0);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn notes_reach_a_script() {
        let src = "desc:Beep\nin_pin:none\nout_pin:L\nout_pin:R\n@init\nv=0;\n@block\nwhile(midirecv(o,m,n)) ( (m&$xF0)==$x90 ? (v=(n&127)/127;at=o;) : (m&$xF0)==$x80 ? v=0; );\n@sample\nspl0=spl1=v;\n";
        let (dir, path) = script("beep.jsfx", src);
        let mut p = JsfxPlugin::load(&path, 48_000.0).unwrap();
        assert!(p.is_instrument() && p.main_channels() == (0, 2));
        let ev = [(600, MidiEvent::note_on(0, 60, 127)), (700, MidiEvent::tuning(0, 60, 1.0)), (1700, MidiEvent::note_off(0, 60))];
        let y = p.process_with_events(&AudioBuf::new(2, 2048, 48_000), 0.0, &ev).unwrap();
        assert!(y.channels[0][100] == 0.0 && y.channels[0][1200] != 0.0 && y.channels[1][2040] == 0.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A script may read files beside it, and nothing else.
    #[test]
    fn files_stay_in_the_folders() {
        let (dir, path) = script("reader.jsfx", "desc:R\nslider1:0<0,1>a\n@init\nh=file_open(\"in.txt\");\n@sample\nspl0=0;\n");
        std::fs::write(dir.join("in.txt"), "1").unwrap();
        let _p = JsfxPlugin::load(&path, 48_000.0).unwrap();
        let ask = |p: &Path| may_read(CString::new(p.to_str().unwrap()).unwrap().as_ptr());
        assert!(ask(&dir.join("in.txt")));
        let other = std::env::temp_dir().join(format!("karvus-jsfx-outside-{}", std::process::id()));
        std::fs::write(&other, "x").unwrap();
        assert!(!ask(&other) && !ask(&dir.join("..").join(other.file_name().unwrap())));
        let _ = std::fs::remove_file(other);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(jsfx_gfx)]
    #[test]
    fn gfx_draws_and_asks() {
        let (dir, path) = script("draws.jsfx", GAIN);
        let mut p = JsfxPlugin::load(&path, 48_000.0).unwrap();
        p.open_editor().unwrap();
        let v = p.view.clone().unwrap();
        assert_eq!(v.wants, (200, 100));
        let wait = |f: &mut dyn FnMut() -> bool| (0..500).any(|_| f() || { std::thread::sleep(std::time::Duration::from_millis(10)); false });
        let mut img = None;
        assert!(wait(&mut || { img = v.take_frame().or(img.take()); img.is_some() }));
        let img = img.unwrap();
        let at = |x: usize, y: usize| img.pixels()[y * 200 + x];
        assert_eq!((img.resolution(), at(100, 10)), ([200, 100], egui::Color32::from_rgb(255, 0, 0)));
        let lit = |x0: usize, x1: usize| (60..90).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|(x, y)| at(*x, *y).r() > 128).count();
        assert!(lit(10, 40) > 40 && lit(80, 200) == 0, "text is drawn: {}", lit(10, 40));
        // a click opens the script's menu; the answer reaches the script
        v.mouse(50, 80, 1, 0, (0.0, 0.0));
        v.mouse(50, 80, 0, 0, (0.0, 0.0));
        assert!(wait(&mut || v.menu().is_some()));
        let m = v.menu().unwrap().0;
        assert!(matches!(&m[1], MenuItem::Item { id: 2, checked: true, .. }) && matches!(&m[2], MenuItem::Sub { items, .. } if items.len() == 2), "{m:?}");
        // the sound goes on while the menu is open
        p.process(&AudioBuf::new(2, 1000, 48_000), 0.0).unwrap();
        p.activate(44_100.0, 300).unwrap();
        assert!(v.menu().is_none(), "@init at a new start closes it");
        v.mouse(50, 80, 1, 0, (0.0, 0.0));
        assert!(wait(&mut || v.menu().is_some()));
        v.answer_menu(4);
        assert!(wait(&mut || p.param_text(0).starts_with("4.0")), "{}", p.param_text(0));
        p.close_editor();
        assert!(!p.editor_open());
        drop(p);
        let _ = std::fs::remove_dir_all(dir);
    }
}
