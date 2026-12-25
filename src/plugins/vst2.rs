//! VST 2.4 host via the raw C ABI.

use super::editor::EditorWindow;
use super::{Format, MidiEvent, ParamInfo, Plugin, Transport, BLOCK};
use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::path::Path;
use std::sync::Mutex;

type Dispatcher = unsafe extern "C" fn(*mut AEffect, i32, i32, isize, *mut c_void, f32) -> isize;
type ProcessFn = unsafe extern "C" fn(*mut AEffect, *mut *mut f32, *mut *mut f32, i32);
type SetParam = unsafe extern "C" fn(*mut AEffect, i32, f32);
type GetParam = unsafe extern "C" fn(*mut AEffect, i32) -> f32;
type HostCallback = unsafe extern "C" fn(*mut AEffect, i32, i32, isize, *mut c_void, f32) -> isize;
type MainFn = unsafe extern "C" fn(HostCallback) -> *mut AEffect;

#[repr(C)]
pub struct AEffect {
    magic: i32,
    dispatcher: Dispatcher,
    process: Option<ProcessFn>,
    set_parameter: SetParam,
    get_parameter: GetParam,
    num_programs: i32,
    num_params: i32,
    num_inputs: i32,
    num_outputs: i32,
    flags: i32,
    reserved1: isize,
    reserved2: isize,
    initial_delay: i32,
    real_qualities: i32,
    off_qualities: i32,
    io_ratio: f32,
    object: *mut c_void,
    user: *mut c_void,
    unique_id: i32,
    version: i32,
    process_replacing: Option<ProcessFn>,
    process_double_replacing: Option<*mut c_void>,
    future: [u8; 56],
}

#[repr(C)]
struct ERect {
    top: i16,
    left: i16,
    bottom: i16,
    right: i16,
}

#[repr(C)]
struct VstTimeInfo {
    sample_pos: f64,
    sample_rate: f64,
    nano_seconds: f64,
    ppq_pos: f64,
    tempo: f64,
    bar_start_pos: f64,
    cycle_start_pos: f64,
    cycle_end_pos: f64,
    time_sig_numerator: i32,
    time_sig_denominator: i32,
    smpte_offset: i32,
    smpte_frame_rate: i32,
    samples_to_next_clock: i32,
    flags: i32,
}

const EFF_OPEN: i32 = 0;
const EFF_CLOSE: i32 = 1;
const EFF_GET_PARAM_LABEL: i32 = 6;
const EFF_GET_PARAM_DISPLAY: i32 = 7;
const EFF_GET_PARAM_NAME: i32 = 8;
const EFF_SET_SAMPLE_RATE: i32 = 10;
const EFF_SET_BLOCK_SIZE: i32 = 11;
const EFF_MAINS_CHANGED: i32 = 12;
const EFF_EDIT_GET_RECT: i32 = 13;
const EFF_EDIT_OPEN: i32 = 14;
const EFF_EDIT_CLOSE: i32 = 15;
const EFF_EDIT_IDLE: i32 = 19;
const EFF_GET_EFFECT_NAME: i32 = 45;
const EFF_GET_PRODUCT_STRING: i32 = 48;
const EFF_START_PROCESS: i32 = 71;
const EFF_STOP_PROCESS: i32 = 72;
const EFF_FLAGS_HAS_EDITOR: i32 = 1;
const VST_MAGIC: i32 = i32::from_be_bytes(*b"VstP");

static RESIZE_REQUESTS: Mutex<Option<HashMap<usize, (i32, i32)>>> = Mutex::new(None);
static mut TIME_INFO: VstTimeInfo = VstTimeInfo {
    sample_pos: 0.0, sample_rate: 44100.0, nano_seconds: 0.0, ppq_pos: 0.0, tempo: 120.0, bar_start_pos: 0.0,
    cycle_start_pos: 0.0, cycle_end_pos: 0.0, time_sig_numerator: 4, time_sig_denominator: 4, smpte_offset: 0,
    smpte_frame_rate: 0, samples_to_next_clock: 0, flags: (1 << 9) | (1 << 10) | (1 << 13),
};
static mut SAMPLE_RATE: f64 = 44100.0;

thread_local! {
    /// What the plugin that is processing on this thread sends.
    static MADE: std::cell::RefCell<Vec<MidiEvent>> = std::cell::RefCell::new(Vec::with_capacity(super::MAX_MADE));
}

unsafe extern "C" fn host_callback(effect: *mut AEffect, opcode: i32, index: i32, value: isize, ptr: *mut c_void, _opt: f32) -> isize {
    unsafe {
        match opcode {
            1 => 2400,                                 // audioMasterVersion
            2 => 0,                                    // currentId
            3 => 0,                                    // idle
            7 => {
                TIME_INFO.sample_rate = SAMPLE_RATE;
                &raw mut TIME_INFO as isize
            }
            8 => {
                // audioMasterProcessEvents
                let Some(ev) = (ptr as *const VstEvents).as_ref() else { return 0 };
                let list = std::ptr::addr_of!((*ev).events) as *const *const VstMidiEvent;
                let _ = MADE.try_with(|m| {
                    let Ok(mut m) = m.try_borrow_mut() else { return };
                    for i in 0..ev.num_events.clamp(0, MAX_EVENTS as i32) as usize {
                        let Some(e) = (*list.add(i)).as_ref().filter(|e| e.type_ == 1) else { continue };
                        if let Some(e) = super::made_event(e.delta_frames.max(0) as u32, [e.midi_data[0], e.midi_data[1], e.midi_data[2]]).filter(|_| m.len() < super::MAX_MADE) {
                            m.push(e);
                        }
                    }
                });
                1
            }
            15 => {
                // audioMasterSizeWindow
                let mut g = RESIZE_REQUESTS.lock().unwrap();
                g.get_or_insert_with(HashMap::new).insert(effect as usize, (index, value as i32));
                1
            }
            16 => SAMPLE_RATE as isize,                // getSampleRate
            17 => super::BLOCK as isize,               // getBlockSize
            23 => 4,                                   // currentProcessLevel: offline
            24 => 1,                                   // automationState: off
            32 | 33 => {
                if !ptr.is_null() {
                    let s = if opcode == 32 { b"Karvus\0".as_slice() } else { b"Karvus Sample Editor\0".as_slice() };
                    std::ptr::copy_nonoverlapping(s.as_ptr(), ptr as *mut u8, s.len());
                }
                1
            }
            34 => 1,                                   // vendor version
            37 => {
                if ptr.is_null() { return 0; }
                let s = CStr::from_ptr(ptr as *const c_char).to_string_lossy();
                match s.as_ref() {
                    "sendVstEvents" | "sendVstMidiEvent" | "receiveVstEvents" | "receiveVstMidiEvent" | "sendVstTimeInfo" | "sizeWindow" | "supplyIdle" | "offline" => 1,
                    _ => 0,
                }
            }
            42 | 43 | 44 | 0 => 1,                     // updateDisplay, begin/endEdit, automate
            _ => 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VstMidiEvent {
    type_: i32,
    byte_size: i32,
    delta_frames: i32,
    flags: i32,
    note_length: i32,
    note_offset: i32,
    midi_data: [u8; 4],
    detune: i8,
    note_off_velocity: u8,
    reserved1: u8,
    reserved2: u8,
}

const MAX_EVENTS: usize = 512;

#[repr(C)]
struct VstEvents {
    num_events: i32,
    reserved: isize,
    events: [*mut VstMidiEvent; MAX_EVENTS],
}

pub struct Vst2Plugin {
    _lib: std::mem::ManuallyDrop<libloading::Library>,
    effect: *mut AEffect,
    name: String,
    sample_rate: f64,
    editor: Option<EditorWindow>,
    active: bool,
    max_block: usize,
    in_bufs: Vec<Vec<f32>>,
    out_bufs: Vec<Vec<f32>>,
    /// A pointer to each of those buffers, as many as the plugin has channels.
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    midi: Box<[VstMidiEvent; MAX_EVENTS]>,
    events: Box<VstEvents>,
    /// Notes it sent in the last block.
    made: Vec<MidiEvent>,
}

// The AEffect is only touched while holding the plugin's mutex.
unsafe impl Send for Vst2Plugin {}

const EFF_PROCESS_EVENTS: i32 = 25;
const EFF_GET_CHUNK: i32 = 23;
const EFF_SET_CHUNK: i32 = 24;
const EFF_FLAGS_PROGRAM_CHUNKS: i32 = 1 << 5;
const EFF_FLAGS_IS_SYNTH: i32 = 1 << 8;

impl Vst2Plugin {
    pub fn load(path: &Path, sample_rate: f64) -> Result<Self> {
        unsafe {
            SAMPLE_RATE = sample_rate;
            let lib = libloading::Library::new(path).map_err(|e| anyhow!("loading {}: {e}", path.display()))?;
            let main: libloading::Symbol<MainFn> = lib
                .get(b"VSTPluginMain\0")
                .or_else(|_| lib.get(b"main\0"))
                .map_err(|_| anyhow!("not a VST2 plugin (no VSTPluginMain)"))?;
            let effect = main(host_callback);
            if effect.is_null() || (*effect).magic != VST_MAGIC {
                return Err(anyhow!("plugin failed to instantiate"));
            }
            let zero = VstMidiEvent { type_: 1, byte_size: 32, delta_frames: 0, flags: 0, note_length: 0, note_offset: 0, midi_data: [0; 4], detune: 0, note_off_velocity: 0, reserved1: 0, reserved2: 0 };
            let mut p = Vst2Plugin {
                _lib: std::mem::ManuallyDrop::new(lib),
                effect,
                name: String::new(),
                sample_rate,
                editor: None,
                active: false,
                max_block: 0,
                in_bufs: Vec::new(),
                out_bufs: Vec::new(),
                in_ptrs: Vec::new(),
                out_ptrs: Vec::new(),
                midi: Box::new([zero; MAX_EVENTS]),
                events: Box::new(VstEvents { num_events: 0, reserved: 0, events: [std::ptr::null_mut(); MAX_EVENTS] }),
                made: Vec::with_capacity(super::MAX_MADE),
            };
            p.dispatch(EFF_OPEN, 0, 0, std::ptr::null_mut(), 0.0);
            p.dispatch(EFF_SET_SAMPLE_RATE, 0, 0, std::ptr::null_mut(), sample_rate as f32);
            p.dispatch(EFF_SET_BLOCK_SIZE, 0, BLOCK as isize, std::ptr::null_mut(), 0.0);
            let mut name = p.get_string(EFF_GET_EFFECT_NAME, 0);
            if name.is_empty() {
                name = p.get_string(EFF_GET_PRODUCT_STRING, 0);
            }
            if name.is_empty() {
                name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            }
            p.name = name;
            Ok(p)
        }
    }

    fn dispatch(&mut self, op: i32, index: i32, value: isize, ptr: *mut c_void, opt: f32) -> isize {
        unsafe { ((*self.effect).dispatcher)(self.effect, op, index, value, ptr, opt) }
    }

    fn get_string(&mut self, op: i32, index: i32) -> String {
        let mut buf = [0u8; 256];
        self.dispatch(op, index, 0, buf.as_mut_ptr() as *mut c_void, 0.0);
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    }
}

/// Load the plugin to read its name, vendor and whether it is a synth.
pub fn describe(path: &Path) -> Result<Vec<super::db::Entry>> {
    let mut p = Vst2Plugin::load(path, 44100.0)?;
    let vendor = p.get_string(EFF_GET_VENDOR_STRING, 0);
    let instrument = p.is_instrument();
    Ok(vec![super::db::Entry {
        r: super::PluginRef { format: Format::Vst2, path: path.to_path_buf(), sub_id: None, name: p.name.clone() },
        vendor,
        category: if instrument { "instrument synth".into() } else { "effect".into() },
        instrument: Some(instrument),
    }])
}

const EFF_GET_VENDOR_STRING: i32 = 47;

impl Vst2Plugin {
    /// Give the plugin a chunk: the whole bank (`program` 0) or the current program (1).
    fn set_chunk(&mut self, data: &[u8], program: i32) -> bool {
        if unsafe { (*self.effect).flags } & EFF_FLAGS_PROGRAM_CHUNKS == 0 || data.is_empty() {
            return false;
        }
        let mut v = data.to_vec();
        self.dispatch(EFF_SET_CHUNK, program, v.len() as isize, v.as_mut_ptr() as *mut c_void, 0.0);
        true
    }
}

impl Plugin for Vst2Plugin {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn format(&self) -> Format {
        Format::Vst2
    }
    fn param_count(&mut self) -> usize {
        unsafe { (*self.effect).num_params.max(0) as usize }
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        if index >= self.param_count() {
            return None;
        }
        let name = self.get_string(EFF_GET_PARAM_NAME, index as i32);
        let value = unsafe { ((*self.effect).get_parameter)(self.effect, index as i32) } as f64;
        Some(ParamInfo { name, value, default: value, steps: 0 })
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        // (the index can come from a project, and many plugins write to it unchecked)
        if index >= self.param_count() {
            return;
        }
        unsafe { ((*self.effect).set_parameter)(self.effect, index as i32, normalized as f32) }
    }
    fn param_text(&mut self, index: usize) -> String {
        if index >= self.param_count() {
            return String::new();
        }
        let d = self.get_string(EFF_GET_PARAM_DISPLAY, index as i32);
        let l = self.get_string(EFF_GET_PARAM_LABEL, index as i32);
        if l.is_empty() { d } else { format!("{d} {l}") }
    }
    fn main_channels(&mut self) -> (usize, usize) {
        unsafe { ((*self.effect).num_inputs.max(0) as usize, (*self.effect).num_outputs.max(0) as usize) }
    }
    fn is_instrument(&mut self) -> bool {
        unsafe { (*self.effect).flags & EFF_FLAGS_IS_SYNTH != 0 || (*self.effect).num_inputs == 0 }
    }
    fn is_active(&self) -> bool {
        self.active
    }

    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        if self.active && (self.sample_rate - sample_rate).abs() < 0.5 && self.max_block >= max_block {
            return Ok(());
        }
        self.deactivate();
        unsafe {
            if (*self.effect).process_replacing.is_none() {
                return Err(anyhow!("plugin has no processReplacing"));
            }
            SAMPLE_RATE = sample_rate;
        }
        self.sample_rate = sample_rate;
        self.max_block = max_block;
        self.dispatch(EFF_SET_SAMPLE_RATE, 0, 0, std::ptr::null_mut(), sample_rate as f32);
        self.dispatch(EFF_SET_BLOCK_SIZE, 0, max_block as isize, std::ptr::null_mut(), 0.0);
        self.dispatch(EFF_MAINS_CHANGED, 0, 1, std::ptr::null_mut(), 0.0);
        self.dispatch(EFF_START_PROCESS, 0, 0, std::ptr::null_mut(), 0.0);
        let (nin, nout) = self.main_channels();
        self.in_bufs = vec![vec![0.0; max_block]; nin];
        self.out_bufs = vec![vec![0.0; max_block]; nout];
        self.in_ptrs = vec![std::ptr::null_mut(); nin];
        self.out_ptrs = vec![std::ptr::null_mut(); nout];
        self.active = true;
        Ok(())
    }

    fn deactivate(&mut self) {
        if self.active {
            self.dispatch(EFF_STOP_PROCESS, 0, 0, std::ptr::null_mut(), 0.0);
            self.dispatch(EFF_MAINS_CHANGED, 0, 0, std::ptr::null_mut(), 0.0);
            self.active = false;
        }
    }

    fn set_transport(&mut self, t: &Transport) {
        // one TimeInfo for every VST2 plugin: they are all processed from the audio thread
        unsafe {
            let ti = &raw mut TIME_INFO;
            (*ti).sample_pos = t.sample_pos as f64;
            (*ti).ppq_pos = t.beat;
            (*ti).tempo = t.bpm;
            (*ti).bar_start_pos = t.bar_start();
            (*ti).time_sig_numerator = t.beats_per_bar.max(1) as i32;
            (*ti).time_sig_denominator = 4;
            // ppq, tempo, bars and time signature valid; transport playing
            (*ti).flags = (1 << 9) | (1 << 10) | (1 << 11) | (1 << 13) | if t.playing { 1 << 1 } else { 0 };
        }
    }

    fn latency(&mut self) -> usize {
        unsafe { (*self.effect).initial_delay.max(0) as usize }
    }

    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let frames = output[0].len().min(self.max_block);
        if !self.active || frames == 0 {
            output[0].fill(0.0);
            output[1].fill(0.0);
            return;
        }
        let n_ev = events.len().min(MAX_EVENTS);
        if n_ev > 0 {
            for (i, e) in events.iter().take(n_ev).enumerate() {
                let m = &mut self.midi[i];
                m.delta_frames = e.offset as i32;
                m.midi_data = [e.status, e.d1, e.d2, 0];
                self.events.events[i] = m as *mut VstMidiEvent;
            }
            self.events.num_events = n_ev as i32;
            let ptr = &mut *self.events as *mut VstEvents as *mut c_void;
            self.dispatch(EFF_PROCESS_EVENTS, 0, 0, ptr, 0.0);
        }
        super::fill_inputs(input, &mut self.in_bufs, frames);
        for b in self.out_bufs.iter_mut() {
            b[..frames].fill(0.0);
        }
        for (p, b) in self.in_ptrs.iter_mut().zip(&mut self.in_bufs).chain(self.out_ptrs.iter_mut().zip(&mut self.out_bufs)) {
            *p = b.as_mut_ptr();
        }
        MADE.with(|m| m.borrow_mut().clear());
        unsafe {
            if let Some(f) = (*self.effect).process_replacing {
                f(self.effect, self.in_ptrs.as_mut_ptr(), self.out_ptrs.as_mut_ptr(), frames as i32);
            }
        }
        MADE.with(|m| std::mem::swap(&mut self.made, &mut *m.borrow_mut()));
        super::copy_outputs(&self.out_bufs, output, frames);
    }
    fn made_notes(&mut self, out: &mut Vec<MidiEvent>) {
        out.append(&mut self.made);
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        if unsafe { (*self.effect).flags } & EFF_FLAGS_PROGRAM_CHUNKS == 0 {
            return None;
        }
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let n = self.dispatch(EFF_GET_CHUNK, 0, 0, &mut ptr as *mut _ as *mut c_void, 0.0);
        if n <= 0 || ptr.is_null() {
            return None;
        }
        Some(unsafe { std::slice::from_raw_parts(ptr as *const u8, n as usize) }.to_vec())
    }

    fn load_state(&mut self, data: &[u8]) -> bool {
        self.set_chunk(data, 0)
    }
    fn load_program(&mut self, data: &[u8]) -> bool {
        self.set_chunk(data, 1)
    }
    fn vst2_id(&self) -> Option<(i32, i32)> {
        let e = unsafe { &*self.effect };
        Some((e.unique_id, e.version))
    }

    fn has_editor(&mut self) -> bool {
        unsafe { (*self.effect).flags & EFF_FLAGS_HAS_EDITOR != 0 }
    }

    fn open_editor(&mut self) -> Result<()> {
        if self.editor.is_some() {
            return Ok(());
        }
        if !self.has_editor() {
            return Err(anyhow!("plugin has no editor"));
        }
        let mut rect: *mut ERect = std::ptr::null_mut();
        self.dispatch(EFF_EDIT_GET_RECT, 0, 0, &mut rect as *mut _ as *mut c_void, 0.0);
        let (w, h) = if rect.is_null() { (640, 480) } else {
            let r = unsafe { &*rect };
            ((r.right - r.left).max(100) as u32, (r.bottom - r.top).max(100) as u32)
        };
        let win = EditorWindow::new(&self.name, w, h)?;
        self.dispatch(EFF_EDIT_OPEN, 0, 0, win.handle(), 0.0);
        let mut rect: *mut ERect = std::ptr::null_mut();
        self.dispatch(EFF_EDIT_GET_RECT, 0, 0, &mut rect as *mut _ as *mut c_void, 0.0);
        if !rect.is_null() {
            let r = unsafe { &*rect };
            win.resize((r.right - r.left).max(100) as u32, (r.bottom - r.top).max(100) as u32);
        }
        self.editor = Some(win);
        Ok(())
    }

    fn close_editor(&mut self) {
        if self.editor.is_some() {
            self.dispatch(EFF_EDIT_CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
            self.editor = None;
        }
    }

    fn editor_open(&self) -> bool {
        self.editor.is_some()
    }

    fn idle(&mut self) {
        if self.editor.is_none() {
            return;
        }
        self.dispatch(EFF_EDIT_IDLE, 0, 0, std::ptr::null_mut(), 0.0);
        if let Some((w, h)) = RESIZE_REQUESTS.lock().unwrap().as_mut().and_then(|m| m.remove(&(self.effect as usize))) {
            if let Some(win) = &self.editor {
                win.resize(w as u32, h as u32);
            }
        }
        if self.editor.as_mut().map(|w| w.poll_closed()).unwrap_or(false) {
            self.close_editor();
        }
    }
}

impl Drop for Vst2Plugin {
    fn drop(&mut self) {
        self.close_editor();
        self.deactivate();
        self.dispatch(EFF_CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A small plugin (made with the C compiler that builds Karvus) with 2 parameters and 40
    /// outputs. It counts wrong parameter numbers, and its last output says how many.
    const SOURCE: &str = r#"
#include <stdint.h>
#include <string.h>
typedef struct A A;
struct A { int32_t magic; intptr_t (*d)(A*, int32_t, int32_t, intptr_t, void*, float); void* p; void (*sp)(A*, int32_t, float);
    float (*gp)(A*, int32_t); int32_t programs, params, ins, outs, flags; intptr_t r1, r2; int32_t delay, q, o; float io;
    void *object, *user; int32_t id, version; void (*run)(A*, float**, float**, int32_t); void* pd; char future[56]; };
static float par[2]; static int wrong;
static intptr_t d(A* a, int32_t op, int32_t i, intptr_t v, void* p, float o) { if (op == 7 && (i < 0 || i > 1)) wrong++; if (p && op == 45) strcpy(p, "test"); return 0; }
static void sp(A* a, int32_t i, float v) { if (i < 0 || i > 1) wrong++; else par[i] = v; }
static float gp(A* a, int32_t i) { return i < 0 || i > 1 ? -1 : par[i]; }
static void run(A* a, float** in, float** out, int32_t n) {
    for (int c = 0; c < 40; c++) for (int i = 0; i < n; i++) out[c][i] = c == 0 ? par[1] : c == 1 ? (float)wrong : (float)c; }
static A a = { .magic = 0x56737450, .d = d, .sp = sp, .gp = gp, .params = 2, .ins = 2, .outs = 40, .flags = 16, .id = 1, .version = 1, .run = run };
A* VSTPluginMain(void* host) { return &a; }
"#;

    /// Parameter numbers a plugin doesn't have never reach it, and it gets a buffer for every
    /// channel it has.
    #[test]
    fn numbers_and_channels_stay_in_bounds() {
        let dir = std::env::temp_dir().join(format!("karvus_vst2_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (c, so) = (dir.join("p.c"), dir.join("p.so"));
        std::fs::write(&c, SOURCE).unwrap();
        let cc = std::env::var("CC").unwrap_or("cc".into());
        if !std::process::Command::new(cc).args(["-shared", "-fPIC", "-o"]).arg(&so).arg(&c).status().is_ok_and(|s| s.success()) {
            eprintln!("no C compiler: skipped");
            return;
        }
        let mut p = Vst2Plugin::load(&so, 48000.0).unwrap();
        for i in [2, 5, 305_419_896, u32::MAX as usize, usize::MAX] {
            p.set_param(i, 0.75);
            assert_eq!(p.param_text(i), "");
        }
        p.set_param(1, 0.5);
        p.activate(48000.0, 64).unwrap();
        let (mut l, mut r) = ([9.0f32; 64], [9.0f32; 64]);
        p.process_block([&[0.0; 64], &[0.0; 64]], [&mut l, &mut r], &[]);
        assert_eq!(l, [0.5; 64]);
        assert_eq!(r, [0.0; 64], "wrong parameter numbers reached the plugin");
        assert!(p.out_bufs.len() == 40 && p.out_bufs.iter().enumerate().skip(2).all(|(c, b)| b.iter().all(|x| *x == c as f32)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
