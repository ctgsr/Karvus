//! CLAP host.

use super::editor::EditorWindow;
use clap_sys::ext::note_ports::*;
use clap_sys::ext::state::{clap_plugin_state, CLAP_EXT_STATE};
use clap_sys::stream::{clap_istream, clap_ostream};
use super::{poll_fds, Format, MidiEvent, ParamInfo, Plugin, PluginRef, Transport};
use anyhow::{anyhow, Result};
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::audio_ports::*;
use clap_sys::ext::gui::*;
use clap_sys::ext::log::*;
use clap_sys::ext::params::*;
use clap_sys::ext::posix_fd_support::*;
use clap_sys::ext::thread_check::*;
use clap_sys::ext::timer_support::*;
use clap_sys::factory::plugin_factory::*;
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;
use clap_sys::process::*;
use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::version::CLAP_VERSION;
use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use std::time::{Duration, Instant};

struct Timer {
    id: clap_id,
    period: Duration,
    next: Instant,
}

#[derive(Default)]
struct HostState {
    timers: Vec<Timer>,
    next_timer: clap_id,
    fds: Vec<(i32, u32)>,
    resize: Option<(u32, u32)>,
    callback_requested: bool,
    gui_closed: bool,
    in_process: bool,
}

/// Lives at a stable address; `clap_host.host_data` points to it.
struct HostBox {
    host: clap_host,
    state: RefCell<HostState>,
}

unsafe fn state<'a>(h: *const clap_host) -> &'a RefCell<HostState> {
    unsafe { &(*((*h).host_data as *const HostBox)).state }
}

static HOST_NAME: &CStr = c"Karvus";
static HOST_VENDOR: &CStr = c"Karvus";
static HOST_URL: &CStr = c"";
static HOST_VERSION: &CStr = match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
    Ok(v) => v,
    Err(_) => c"",
};

unsafe extern "C" fn get_extension(_h: *const clap_host, id: *const c_char) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_GUI {
        &HOST_GUI as *const _ as *const c_void
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        &HOST_TIMER as *const _ as *const c_void
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT && cfg!(unix) {
        &HOST_FD as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &HOST_PARAMS as *const _ as *const c_void
    } else if id == CLAP_EXT_THREAD_CHECK {
        &HOST_THREAD as *const _ as *const c_void
    } else if id == CLAP_EXT_LOG {
        &HOST_LOG as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}
unsafe extern "C" fn request_restart(_h: *const clap_host) {}
unsafe extern "C" fn request_process(_h: *const clap_host) {}
unsafe extern "C" fn request_callback(h: *const clap_host) {
    unsafe { state(h).borrow_mut().callback_requested = true };
}

static HOST_GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(gui_hints),
    request_resize: Some(gui_request_resize),
    request_show: Some(gui_show),
    request_hide: Some(gui_show),
    closed: Some(gui_closed),
};
unsafe extern "C" fn gui_hints(_h: *const clap_host) {}
unsafe extern "C" fn gui_request_resize(h: *const clap_host, w: u32, hh: u32) -> bool {
    unsafe { state(h).borrow_mut().resize = Some((w, hh)) };
    true
}
unsafe extern "C" fn gui_show(_h: *const clap_host) -> bool {
    true
}
unsafe extern "C" fn gui_closed(h: *const clap_host, _destroyed: bool) {
    unsafe { state(h).borrow_mut().gui_closed = true };
}

static HOST_TIMER: clap_host_timer_support = clap_host_timer_support {
    register_timer: Some(register_timer),
    unregister_timer: Some(unregister_timer),
};
unsafe extern "C" fn register_timer(h: *const clap_host, period_ms: u32, id: *mut clap_id) -> bool {
    let mut s = unsafe { state(h).borrow_mut() };
    let tid = s.next_timer;
    s.next_timer += 1;
    let period = Duration::from_millis(period_ms.max(5) as u64);
    s.timers.push(Timer { id: tid, period, next: Instant::now() + period });
    unsafe { *id = tid };
    true
}
unsafe extern "C" fn unregister_timer(h: *const clap_host, id: clap_id) -> bool {
    unsafe { state(h).borrow_mut().timers.retain(|t| t.id != id) };
    true
}

static HOST_FD: clap_host_posix_fd_support = clap_host_posix_fd_support {
    register_fd: Some(register_fd),
    modify_fd: Some(modify_fd),
    unregister_fd: Some(unregister_fd),
};
unsafe extern "C" fn register_fd(h: *const clap_host, fd: i32, flags: u32) -> bool {
    unsafe { state(h).borrow_mut().fds.push((fd, flags)) };
    true
}
unsafe extern "C" fn modify_fd(h: *const clap_host, fd: i32, flags: u32) -> bool {
    let mut s = unsafe { state(h).borrow_mut() };
    for f in s.fds.iter_mut() {
        if f.0 == fd {
            f.1 = flags;
        }
    }
    true
}
unsafe extern "C" fn unregister_fd(h: *const clap_host, fd: i32) -> bool {
    unsafe { state(h).borrow_mut().fds.retain(|f| f.0 != fd) };
    true
}

static HOST_PARAMS: clap_host_params = clap_host_params {
    rescan: Some(params_rescan),
    clear: Some(params_clear),
    request_flush: Some(params_flush),
};
unsafe extern "C" fn params_rescan(_h: *const clap_host, _f: u32) {}
unsafe extern "C" fn params_clear(_h: *const clap_host, _id: clap_id, _f: u32) {}
unsafe extern "C" fn params_flush(_h: *const clap_host) {}

static HOST_THREAD: clap_host_thread_check = clap_host_thread_check {
    is_main_thread: Some(is_main_thread),
    is_audio_thread: Some(is_audio_thread),
};
unsafe extern "C" fn is_main_thread(h: *const clap_host) -> bool {
    unsafe { !state(h).borrow().in_process }
}
unsafe extern "C" fn is_audio_thread(h: *const clap_host) -> bool {
    unsafe { state(h).borrow().in_process }
}

static HOST_LOG: clap_host_log = clap_host_log { log: Some(host_log) };
unsafe extern "C" fn host_log(_h: *const clap_host, sev: i32, msg: *const c_char) {
    if sev >= 3 && !msg.is_null() {
        crate::log::say!("clap", "{}", unsafe { CStr::from_ptr(msg) }.to_string_lossy());
    }
}

// ---- event lists -----------------------------------------------------------

struct InEvents {
    headers: Vec<*const clap_event_header>,
}
unsafe extern "C" fn in_size(list: *const clap_input_events) -> u32 {
    unsafe {
        let ev = &*((*list).ctx as *const InEvents);
        ev.headers.len() as u32
    }
}
unsafe extern "C" fn in_get(list: *const clap_input_events, i: u32) -> *const clap_event_header {
    unsafe {
        let ev = &*((*list).ctx as *const InEvents);
        ev.headers.get(i as usize).copied().unwrap_or(std::ptr::null())
    }
}
unsafe extern "C" fn out_push(_l: *const clap_output_events, _e: *const clap_event_header) -> bool {
    true
}

unsafe extern "C" fn ost_write(s: *const clap_ostream, buf: *const c_void, size: u64) -> i64 {
    unsafe {
        let v = &mut *((*s).ctx as *mut Vec<u8>);
        if size > 0 && !buf.is_null() {
            v.extend_from_slice(std::slice::from_raw_parts(buf as *const u8, size as usize));
        }
    }
    size as i64
}

struct IStream<'a> {
    data: &'a [u8],
    pos: usize,
}

unsafe extern "C" fn ist_read(s: *const clap_istream, buf: *mut c_void, size: u64) -> i64 {
    unsafe {
        let st = &mut *((*s).ctx as *mut IStream);
        let n = (size as usize).min(st.data.len() - st.pos);
        if n > 0 {
            std::ptr::copy_nonoverlapping(st.data[st.pos..].as_ptr(), buf as *mut u8, n);
        }
        st.pos += n;
        n as i64
    }
}

/// Takes the notes a plugin sends (`ctx`: a `Vec<MidiEvent>`).
unsafe extern "C" fn out_notes(l: *const clap_output_events, e: *const clap_event_header) -> bool {
    unsafe {
        let (Some(out), Some(h)) = (((*l).ctx as *mut Vec<MidiEvent>).as_mut(), e.as_ref()) else { return false };
        if h.space_id != CLAP_CORE_EVENT_SPACE_ID || out.len() + 1 >= super::MAX_MADE {
            return true;
        }
        let big = |n: usize| h.size as usize >= n;
        match h.type_ {
            CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF if big(std::mem::size_of::<clap_event_note>()) => {
                let n = &*(e as *const clap_event_note);
                if (0..128).contains(&n.key) {
                    let vel = (n.velocity.clamp(0.0, 1.0) * 127.0).round() as u8;
                    out.push(if h.type_ == CLAP_EVENT_NOTE_ON { MidiEvent::note_on(h.time, n.key as u8, vel.max(1)) } else { MidiEvent::note_off(h.time, n.key as u8) });
                }
            }
            CLAP_EVENT_NOTE_EXPRESSION if big(std::mem::size_of::<clap_event_note_expression>()) => {
                let x = &*(e as *const clap_event_note_expression);
                if x.expression_id == CLAP_NOTE_EXPRESSION_TUNING && (0..128).contains(&x.key) && x.value.is_finite() {
                    out.push(MidiEvent::tuning(h.time, x.key as u8, x.value.clamp(-120.0, 120.0)));
                }
            }
            CLAP_EVENT_MIDI if big(std::mem::size_of::<clap_event_midi>()) => out.extend(super::made_event(h.time, (*(e as *const clap_event_midi)).data)),
            _ => {}
        }
    }
    true
}

fn note_event(e: &MidiEvent) -> Option<clap_event_note> {
    let ty = if e.is_note_on() { CLAP_EVENT_NOTE_ON } else if e.is_note_off() { CLAP_EVENT_NOTE_OFF } else if e.status & 0xF0 == 0xB0 && e.d1 == 123 { CLAP_EVENT_NOTE_CHOKE } else { return None };
    Some(clap_event_note {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_note>() as u32,
            time: e.offset,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: ty,
            flags: 0,
        },
        note_id: -1,
        port_index: 0,
        channel: if ty == CLAP_EVENT_NOTE_CHOKE { -1 } else { (e.status & 0x0F) as i16 },
        key: if ty == CLAP_EVENT_NOTE_CHOKE { -1 } else { e.d1 as i16 },
        velocity: e.d2 as f64 / 127.0,
    })
}

/// A key's tuning in semitones, or its expression.
fn expression_event(e: &MidiEvent) -> clap_event_note_expression {
    use super::Expr;
    let (expression_id, value) = match e.expr_info() {
        Some((Expr::Pressure, v)) => (CLAP_NOTE_EXPRESSION_PRESSURE, v),
        Some((Expr::Slide, v)) => (CLAP_NOTE_EXPRESSION_BRIGHTNESS, v),
        Some((Expr::Pan, v)) => (CLAP_NOTE_EXPRESSION_PAN, v * 0.5 + 0.5),
        None => (CLAP_NOTE_EXPRESSION_TUNING, e.semitones()),
    };
    clap_event_note_expression {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_note_expression>() as u32,
            time: e.offset,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_NOTE_EXPRESSION,
            flags: 0,
        },
        expression_id,
        note_id: -1,
        port_index: 0,
        channel: 0,
        key: e.d1 as i16,
        value,
    }
}

fn param_event(id: clap_id, value: f64) -> clap_event_param_value {
    clap_event_param_value {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_param_value>() as u32,
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_PARAM_VALUE,
            flags: 0,
        },
        param_id: id,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    }
}

// ---- library ----------------------------------------------------------------

struct Lib {
    _lib: std::mem::ManuallyDrop<libloading::Library>,
    entry: *const clap_plugin_entry,
}

fn open_lib(path: &Path) -> Result<Lib> {
    unsafe {
        let lib = libloading::Library::new(path).map_err(|e| anyhow!("loading {}: {e}", path.display()))?;
        let entry: *const clap_plugin_entry = *lib
            .get::<*const clap_plugin_entry>(b"clap_entry\0")
            .map_err(|_| anyhow!("not a CLAP plugin (no clap_entry)"))?;
        if entry.is_null() {
            return Err(anyhow!("clap_entry is null"));
        }
        let cpath = CString::new(path.to_string_lossy().as_bytes())?;
        if let Some(init) = (*entry).init {
            if !init(cpath.as_ptr()) {
                return Err(anyhow!("clap_entry.init failed"));
            }
        }
        Ok(Lib { _lib: std::mem::ManuallyDrop::new(lib), entry })
    }
}

fn factory(lib: &Lib) -> Result<*const clap_plugin_factory> {
    unsafe {
        let gf = (*lib.entry).get_factory.ok_or_else(|| anyhow!("no get_factory"))?;
        let f = gf(CLAP_PLUGIN_FACTORY_ID.as_ptr()) as *const clap_plugin_factory;
        if f.is_null() {
            return Err(anyhow!("no plugin factory"));
        }
        Ok(f)
    }
}

fn cstr(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().to_string() }
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginRef>> {
    let lib = open_lib(path)?;
    let f = factory(&lib)?;
    let mut out = Vec::new();
    unsafe {
        let n = (*f).get_plugin_count.map(|c| c(f)).unwrap_or(0);
        for i in 0..n {
            let d = (*f).get_plugin_descriptor.unwrap()(f, i);
            if d.is_null() {
                continue;
            }
            out.push(PluginRef {
                format: Format::Clap,
                path: path.to_path_buf(),
                sub_id: Some(cstr((*d).id)),
                name: cstr((*d).name),
            });
        }
    }
    Ok(out)
}

/// Plugins in a file with vendor and feature tags.
pub fn describe(path: &Path) -> Result<Vec<super::db::Entry>> {
    let lib = open_lib(path)?;
    let f = factory(&lib)?;
    let mut out = Vec::new();
    unsafe {
        let n = (*f).get_plugin_count.map(|c| c(f)).unwrap_or(0);
        for i in 0..n {
            let d = (*f).get_plugin_descriptor.unwrap()(f, i);
            if d.is_null() {
                continue;
            }
            let mut feats = Vec::new();
            let mut fp = (*d).features;
            while !fp.is_null() && !(*fp).is_null() {
                feats.push(cstr(*fp));
                fp = fp.add(1);
            }
            let instrument = feats.iter().any(|f| f == "instrument");
            out.push(super::db::Entry {
                r: PluginRef { format: Format::Clap, path: path.to_path_buf(), sub_id: Some(cstr((*d).id)), name: cstr((*d).name) },
                vendor: cstr((*d).vendor),
                category: feats.join(" "),
                instrument: Some(instrument),
            });
        }
    }
    Ok(out)
}

pub struct ClapPlugin {
    _lib: Lib,
    host: Box<HostBox>,
    plugin: *const clap_plugin,
    name: String,
    params: Option<*const clap_plugin_params>,
    gui: Option<*const clap_plugin_gui>,
    timer_ext: Option<*const clap_plugin_timer_support>,
    fd_ext: Option<*const clap_plugin_posix_fd_support>,
    pending: Vec<clap_event_param_value>,
    editor: Option<EditorWindow>,
    param_cache: Vec<clap_param_info>,
    instrument: bool,
    sr_cache: f64,
    active: bool,
    started: bool,
    max_block: usize,
    in_bufs: Vec<Vec<f32>>,
    out_bufs: Vec<Vec<f32>>,
    /// A pointer to each of those buffers, as many as the plugin has channels.
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    note_store: Vec<clap_event_note>,
    midi_store: Vec<clap_event_midi>,
    /// Its note input takes plain MIDI too.
    hears_midi: bool,
    /// Tuning note expressions (slide notes).
    expr_store: Vec<clap_event_note_expression>,
    /// Tempo and song position, set before each block once the engine provides it.
    transport: clap_event_transport,
    has_transport: bool,
    /// Notes it sent in the last block.
    made: Vec<MidiEvent>,
}

// Only used while holding the plugin's mutex.
unsafe impl Send for ClapPlugin {}

impl ClapPlugin {
    pub fn load(path: &Path, id: Option<&str>, _sample_rate: f64) -> Result<Self> {
        let lib = open_lib(path)?;
        let f = factory(&lib)?;
        unsafe {
            let id = match id {
                Some(i) => i.to_string(),
                None => {
                    let d = (*f).get_plugin_descriptor.unwrap()(f, 0);
                    if d.is_null() {
                        return Err(anyhow!("no plugins in file"));
                    }
                    cstr((*d).id)
                }
            };
            let mut host = Box::new(HostBox {
                host: clap_host {
                    clap_version: CLAP_VERSION,
                    host_data: std::ptr::null_mut(),
                    name: HOST_NAME.as_ptr(),
                    vendor: HOST_VENDOR.as_ptr(),
                    url: HOST_URL.as_ptr(),
                    version: HOST_VERSION.as_ptr(),
                    get_extension: Some(get_extension),
                    request_restart: Some(request_restart),
                    request_process: Some(request_process),
                    request_callback: Some(request_callback),
                },
                state: RefCell::new(HostState { next_timer: 1, ..Default::default() }),
            });
            host.host.host_data = &*host as *const HostBox as *mut c_void;
            let cid = CString::new(id.clone())?;
            let plugin = (*f).create_plugin.unwrap()(f, &host.host, cid.as_ptr());
            if plugin.is_null() {
                return Err(anyhow!("create_plugin failed for {id}"));
            }
            if !(*plugin).init.map(|i| i(plugin)).unwrap_or(false) {
                (*plugin).destroy.map(|d| d(plugin));
                return Err(anyhow!("plugin init failed"));
            }
            let ext = |name: &CStr| -> *const c_void { (*plugin).get_extension.map(|g| g(plugin, name.as_ptr())).unwrap_or(std::ptr::null()) };
            let nn = |p: *const c_void| if p.is_null() { None } else { Some(p) };
            let name = cstr((*(*plugin).desc).name);
            let mut p = ClapPlugin {
                _lib: lib,
                params: nn(ext(CLAP_EXT_PARAMS)).map(|p| p as *const clap_plugin_params),
                gui: nn(ext(CLAP_EXT_GUI)).map(|p| p as *const clap_plugin_gui),
                timer_ext: nn(ext(CLAP_EXT_TIMER_SUPPORT)).map(|p| p as *const _),
                fd_ext: nn(ext(CLAP_EXT_POSIX_FD_SUPPORT)).map(|p| p as *const _),
                host,
                plugin,
                name,
                pending: Vec::new(),
                editor: None,
                param_cache: Vec::new(),
                instrument: false,
                sr_cache: 0.0,
                active: false,
                started: false,
                max_block: 0,
                in_bufs: Vec::new(),
                out_bufs: Vec::new(),
                in_ptrs: Vec::new(),
                out_ptrs: Vec::new(),
                note_store: Vec::with_capacity(512),
                midi_store: Vec::with_capacity(512),
                hears_midi: false,
                expr_store: Vec::with_capacity(512),
                transport: std::mem::zeroed(),
                has_transport: false,
                made: Vec::with_capacity(super::MAX_MADE),
            };
            // features list: "instrument"
            let mut fp = (*(*plugin).desc).features;
            while !fp.is_null() && !(*fp).is_null() {
                if cstr(*fp) == "instrument" {
                    p.instrument = true;
                }
                fp = fp.add(1);
            }
            p.refresh_params();
            Ok(p)
        }
    }

    fn refresh_params(&mut self) {
        self.param_cache.clear();
        let Some(pp) = self.params else { return };
        unsafe {
            let n = (*pp).count.map(|c| c(self.plugin)).unwrap_or(0);
            for i in 0..n {
                let mut info: clap_param_info = std::mem::zeroed();
                if (*pp).get_info.unwrap()(self.plugin, i, &mut info) {
                    if info.flags & CLAP_PARAM_IS_HIDDEN == 0 {
                        self.param_cache.push(info);
                    }
                }
            }
        }
    }

    /// The kinds of note events the first note input takes.
    fn note_dialects(&self) -> clap_note_dialect {
        unsafe {
            let p = (*self.plugin).get_extension.map(|g| g(self.plugin, CLAP_EXT_NOTE_PORTS.as_ptr())).unwrap_or(std::ptr::null()) as *const clap_plugin_note_ports;
            if p.is_null() || (*p).count.is_none_or(|c| c(self.plugin, true) == 0) {
                return 0;
            }
            let mut info: clap_note_port_info = std::mem::zeroed();
            if (*p).get.is_some_and(|g| g(self.plugin, 0, true, &mut info)) { info.supported_dialects } else { 0 }
        }
    }

    fn audio_port_channels(&self, is_input: bool) -> usize {
        unsafe {
            let p = (*self.plugin).get_extension.map(|g| g(self.plugin, CLAP_EXT_AUDIO_PORTS.as_ptr())).unwrap_or(std::ptr::null());
            if p.is_null() {
                return if is_input { 2 } else { 2 };
            }
            let ap = p as *const clap_plugin_audio_ports;
            let n = (*ap).count.map(|c| c(self.plugin, is_input)).unwrap_or(0);
            if n == 0 {
                return 0;
            }
            let mut info: clap_audio_port_info = std::mem::zeroed();
            if (*ap).get.unwrap()(self.plugin, 0, is_input, &mut info) {
                info.channel_count as usize
            } else {
                2
            }
        }
    }

    fn value(&self, id: clap_id) -> f64 {
        let Some(pp) = self.params else { return 0.0 };
        let mut v = 0.0;
        unsafe { (*pp).get_value.map(|g| g(self.plugin, id, &mut v)) };
        v
    }
}

impl Plugin for ClapPlugin {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn format(&self) -> Format {
        Format::Clap
    }
    fn param_count(&mut self) -> usize {
        self.param_cache.len()
    }
    fn param_id(&mut self, index: usize) -> Option<u32> {
        self.param_cache.get(index).map(|p| p.id)
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        let info = *self.param_cache.get(index)?;
        let name = cstr(info.name.as_ptr());
        let range = (info.max_value - info.min_value).max(1e-12);
        let v = self.value(info.id);
        // a queued edit not processed yet takes precedence
        let v = self.pending.iter().rev().find(|e| e.param_id == info.id).map(|e| e.value).unwrap_or(v);
        let steps = if info.flags & CLAP_PARAM_IS_STEPPED != 0 { range.round() as u32 } else { 0 };
        Some(ParamInfo {
            name,
            value: ((v - info.min_value) / range).clamp(0.0, 1.0),
            default: ((info.default_value - info.min_value) / range).clamp(0.0, 1.0),
            steps,
        })
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        let Some(info) = self.param_cache.get(index).copied() else { return };
        let mut v = info.min_value + normalized * (info.max_value - info.min_value);
        if info.flags & CLAP_PARAM_IS_STEPPED != 0 {
            v = v.round();
        }
        self.pending.retain(|e| e.param_id != info.id);
        self.pending.push(param_event(info.id, v));
        if self.active {
            return; // delivered with the next process_block
        }
        // flush immediately so the plugin (and its GUI) see the change
        if let Some(pp) = self.params {
            unsafe {
                if let Some(flush) = (*pp).flush {
                    let ev = InEvents { headers: self.pending.iter().map(|e| &e.header as *const _).collect() };
                    let inl = clap_input_events { ctx: &ev as *const _ as *mut c_void, size: Some(in_size), get: Some(in_get) };
                    let outl = clap_output_events { ctx: std::ptr::null_mut(), try_push: Some(out_push) };
                    flush(self.plugin, &inl, &outl);
                    self.pending.clear();
                }
            }
        }
    }
    fn param_text(&mut self, index: usize) -> String {
        let Some(info) = self.param_cache.get(index).copied() else { return String::new() };
        let Some(pp) = self.params else { return String::new() };
        let v = self.value(info.id);
        let mut buf = [0 as c_char; 128];
        unsafe {
            if (*pp).value_to_text.map(|f| f(self.plugin, info.id, v, buf.as_mut_ptr(), 128)).unwrap_or(false) {
                return cstr(buf.as_ptr());
            }
        }
        format!("{v:.3}")
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        unsafe {
            let p = self.plugin;
            let ext = (*p).get_extension.map(|g| g(p, CLAP_EXT_STATE.as_ptr())).unwrap_or(std::ptr::null());
            if ext.is_null() {
                return None;
            }
            let ext = &*(ext as *const clap_plugin_state);
            let mut data: Vec<u8> = Vec::new();
            let os = clap_ostream { ctx: &mut data as *mut Vec<u8> as *mut c_void, write: Some(ost_write) };
            if ext.save.map(|f| f(p, &os)).unwrap_or(false) { Some(data) } else { None }
        }
    }

    fn load_state(&mut self, data: &[u8]) -> bool {
        unsafe {
            let p = self.plugin;
            let ext = (*p).get_extension.map(|g| g(p, CLAP_EXT_STATE.as_ptr())).unwrap_or(std::ptr::null());
            if ext.is_null() {
                return false;
            }
            let ext = &*(ext as *const clap_plugin_state);
            let mut st = IStream { data, pos: 0 };
            let is = clap_istream { ctx: &mut st as *mut IStream as *mut c_void, read: Some(ist_read) };
            ext.load.map(|f| f(p, &is)).unwrap_or(false)
        }
    }

    fn is_instrument(&mut self) -> bool {
        self.instrument || self.audio_port_channels(true) == 0
    }
    fn is_active(&self) -> bool {
        self.active
    }

    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        if self.active && self.max_block >= max_block && (self.sr_cache - sample_rate).abs() < 0.5 {
            return Ok(());
        }
        self.deactivate();
        let nin = self.audio_port_channels(true);
        let nout = self.audio_port_channels(false);
        self.hears_midi = self.note_dialects() & (CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI_MPE) != 0;
        unsafe {
            let p = self.plugin;
            if !(*p).activate.map(|a| a(p, sample_rate, 1, max_block as u32)).unwrap_or(false) {
                return Err(anyhow!("activate failed"));
            }
        }
        self.sr_cache = sample_rate;
        self.in_bufs = vec![vec![0.0; max_block]; nin];
        self.out_bufs = vec![vec![0.0; max_block]; nout];
        self.in_ptrs = vec![std::ptr::null_mut(); nin];
        self.out_ptrs = vec![std::ptr::null_mut(); nout];
        self.max_block = max_block;
        self.active = true;
        self.started = false;
        Ok(())
    }

    fn deactivate(&mut self) {
        if !self.active {
            return;
        }
        unsafe {
            let p = self.plugin;
            if self.started {
                self.host.state.borrow_mut().in_process = true;
                (*p).stop_processing.map(|s| s(p));
                self.host.state.borrow_mut().in_process = false;
                self.started = false;
            }
            (*p).deactivate.map(|d| d(p));
        }
        self.active = false;
    }

    fn clear(&mut self) {
        if self.active {
            // (as good as the audio thread: nothing else plays it meanwhile)
            self.host.state.borrow_mut().in_process = true;
            unsafe { (*self.plugin).reset.map(|r| r(self.plugin)) };
            self.host.state.borrow_mut().in_process = false;
        }
    }

    fn set_transport(&mut self, t: &Transport) {
        let beats = |b: f64| (b * clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR as f64).round() as i64;
        let tr = &mut self.transport;
        tr.header = clap_event_header { size: std::mem::size_of::<clap_event_transport>() as u32, time: 0, space_id: CLAP_CORE_EVENT_SPACE_ID, type_: CLAP_EVENT_TRANSPORT, flags: 0 };
        tr.flags = CLAP_TRANSPORT_HAS_TEMPO | CLAP_TRANSPORT_HAS_BEATS_TIMELINE | CLAP_TRANSPORT_HAS_TIME_SIGNATURE | if t.playing { CLAP_TRANSPORT_IS_PLAYING } else { 0 };
        tr.song_pos_beats = beats(t.beat);
        tr.tempo = t.bpm;
        tr.bar_start = beats(t.bar_start());
        tr.bar_number = (t.beat / t.beats_per_bar.max(1) as f64).floor() as i32;
        tr.tsig_num = t.beats_per_bar.max(1) as u16;
        tr.tsig_denom = 4;
        self.has_transport = true;
    }

    fn latency(&mut self) -> usize {
        unsafe {
            let p = self.plugin;
            let l = (*p).get_extension.map(|g| g(p, clap_sys::ext::latency::CLAP_EXT_LATENCY.as_ptr())).unwrap_or(std::ptr::null());
            if l.is_null() {
                return 0;
            }
            let l = l as *const clap_sys::ext::latency::clap_plugin_latency;
            (*l).get.map(|g| g(p) as usize).unwrap_or(0)
        }
    }

    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let frames = output[0].len().min(self.max_block);
        if !self.active || frames == 0 {
            output[0].fill(0.0);
            output[1].fill(0.0);
            return;
        }
        let p = self.plugin;
        self.host.state.borrow_mut().in_process = true;
        unsafe {
            if !self.started {
                self.started = (*p).start_processing.map(|s| s(p)).unwrap_or(true);
            }
        }
        super::fill_inputs(input, &mut self.in_bufs, frames);
        for b in self.out_bufs.iter_mut() {
            b[..frames].fill(0.0);
        }
        self.note_store.clear();
        self.expr_store.clear();
        self.midi_store.clear();
        for e in events {
            if let Some(n) = note_event(e) {
                self.note_store.push(n);
            } else if e.is_tuning() || e.is_expr() {
                self.expr_store.push(expression_event(e));
            } else if self.hears_midi && (0xA0..0xF0).contains(&e.status) {
                self.midi_store.push(clap_event_midi {
                    header: clap_event_header { size: std::mem::size_of::<clap_event_midi>() as u32, time: e.offset, space_id: CLAP_CORE_EVENT_SPACE_ID, type_: CLAP_EVENT_MIDI, flags: 0 },
                    port_index: 0,
                    data: [e.status, e.d1, e.d2],
                });
            }
        }
        let mut headers: Vec<*const clap_event_header> = Vec::with_capacity(self.pending.len() + self.midi_store.len() + self.note_store.len() + self.expr_store.len());
        headers.extend(self.pending.iter().map(|e| &e.header as *const _));
        // (before the notes: how a channel is bent when its note starts)
        headers.extend(self.midi_store.iter().map(|e| &e.header as *const _));
        headers.extend(self.note_store.iter().map(|e| &e.header as *const _));
        // after the notes: a stable sort keeps a note on before its tuning at the same time
        headers.extend(self.expr_store.iter().map(|e| &e.header as *const _));
        headers.sort_by_key(|h| unsafe { (**h).time });
        let ev = InEvents { headers };
        for (p, b) in self.in_ptrs.iter_mut().zip(&mut self.in_bufs).chain(self.out_ptrs.iter_mut().zip(&mut self.out_bufs)) {
            *p = b.as_mut_ptr();
        }
        let nin = self.in_bufs.len();
        let nout = self.out_bufs.len();
        let inbuf = clap_audio_buffer { data32: self.in_ptrs.as_mut_ptr(), data64: std::ptr::null_mut(), channel_count: nin as u32, latency: 0, constant_mask: 0 };
        let mut outbuf = clap_audio_buffer { data32: self.out_ptrs.as_mut_ptr(), data64: std::ptr::null_mut(), channel_count: nout as u32, latency: 0, constant_mask: 0 };
        let inl = clap_input_events { ctx: &ev as *const _ as *mut c_void, size: Some(in_size), get: Some(in_get) };
        self.made.clear();
        let outl = clap_output_events { ctx: &mut self.made as *mut Vec<MidiEvent> as *mut c_void, try_push: Some(out_notes) };
        let proc = clap_process {
            steady_time: -1,
            frames_count: frames as u32,
            transport: if self.has_transport { &self.transport } else { std::ptr::null() },
            audio_inputs: if nin > 0 { &inbuf } else { std::ptr::null() },
            audio_outputs: &mut outbuf,
            audio_inputs_count: if nin > 0 { 1 } else { 0 },
            audio_outputs_count: if nout > 0 { 1 } else { 0 },
            in_events: &inl,
            out_events: &outl,
        };
        unsafe { (*p).process.map(|f| f(p, &proc)) };
        self.pending.clear();
        self.host.state.borrow_mut().in_process = false;
        super::copy_outputs(&self.out_bufs, output, frames);
    }

    fn made_notes(&mut self, out: &mut Vec<MidiEvent>) {
        out.append(&mut self.made);
    }

    fn main_channels(&mut self) -> (usize, usize) {
        (self.audio_port_channels(true), self.audio_port_channels(false))
    }

    fn has_editor(&mut self) -> bool {
        match self.gui {
            Some(g) => unsafe { (*g).is_api_supported.map(|f| f(self.plugin, super::editor::CLAP_API.as_ptr(), false)).unwrap_or(false) },
            None => false,
        }
    }

    fn open_editor(&mut self) -> Result<()> {
        if self.editor.is_some() {
            return Ok(());
        }
        let g = self.gui.ok_or_else(|| anyhow!("plugin has no GUI"))?;
        unsafe {
            let p = self.plugin;
            if !(*g).create.map(|c| c(p, super::editor::CLAP_API.as_ptr(), false)).unwrap_or(false) {
                return Err(anyhow!("plugin GUI create failed"));
            }
            let (mut w, mut h) = (640u32, 480u32);
            (*g).get_size.map(|f| f(p, &mut w, &mut h));
            let win = EditorWindow::new(&self.name, w, h)?;
            let cw = super::editor::clap_window(&win);
            if !(*g).set_parent.map(|f| f(p, &cw)).unwrap_or(false) {
                (*g).destroy.map(|d| d(p));
                return Err(anyhow!("plugin refused the parent window"));
            }
            (*g).show.map(|s| s(p));
            self.host.state.borrow_mut().gui_closed = false;
            self.editor = Some(win);
        }
        Ok(())
    }

    fn close_editor(&mut self) {
        // keep the parent window alive until the plugin has torn its GUI down
        let Some(win) = self.editor.take() else { return };
        if let Some(g) = self.gui {
            unsafe {
                (*g).hide.map(|h| h(self.plugin));
                (*g).destroy.map(|d| d(self.plugin));
            }
        }
        drop(win);
    }

    fn editor_open(&self) -> bool {
        self.editor.is_some()
    }

    fn idle(&mut self) {
        let p = self.plugin;
        // main-thread callback
        let cb = std::mem::take(&mut self.host.state.borrow_mut().callback_requested);
        if cb {
            unsafe { (*p).on_main_thread.map(|f| f(p)) };
        }
        // timers
        let now = Instant::now();
        let due: Vec<clap_id> = {
            let mut s = self.host.state.borrow_mut();
            let mut d = Vec::new();
            for t in s.timers.iter_mut() {
                if now >= t.next {
                    d.push(t.id);
                    t.next = now + t.period;
                }
            }
            d
        };
        if let Some(te) = self.timer_ext {
            for id in due {
                unsafe { (*te).on_timer.map(|f| f(p, id)) };
            }
        }
        // fds
        if let Some(fe) = self.fd_ext {
            let fds: Vec<(i32, i16)> = self.host.state.borrow().fds.iter().map(|(fd, fl)| {
                let mut ev = 0i16;
                if fl & CLAP_POSIX_FD_READ != 0 { ev |= super::POLLIN; }
                if fl & CLAP_POSIX_FD_WRITE != 0 { ev |= super::POLLOUT; }
                (*fd, ev)
            }).collect();
            for (fd, rev) in poll_fds(&fds) {
                let mut fl = 0;
                if rev & super::POLLIN != 0 { fl |= CLAP_POSIX_FD_READ; }
                if rev & super::POLLOUT != 0 { fl |= CLAP_POSIX_FD_WRITE; }
                if rev & (super::POLLERR | super::POLLHUP) != 0 { fl |= CLAP_POSIX_FD_ERROR; }
                unsafe { (*fe).on_fd.map(|f| f(p, fd, fl)) };
            }
        }
        // resize requests
        if let Some((w, h)) = self.host.state.borrow_mut().resize.take() {
            if let (Some(win), Some(g)) = (&self.editor, self.gui) {
                win.resize(w, h);
                unsafe { (*g).set_size.map(|f| f(p, w, h)) };
            }
        }
        let closed = self.host.state.borrow().gui_closed
            || self.editor.as_mut().map(|w| w.poll_closed()).unwrap_or(false);
        if closed && self.editor.is_some() {
            self.close_editor();
        }
    }
}

impl Drop for ClapPlugin {
    fn drop(&mut self) {
        self.close_editor();
        self.deactivate();
        unsafe { (*self.plugin).destroy.map(|d| d(self.plugin)) };
    }
}
