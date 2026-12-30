//! VST3 host built on the `vst3` crate's raw COM bindings.

use super::editor::EditorWindow;
use super::{poll_fds, Format, MidiEvent, ParamInfo, Plugin, PluginRef, Transport};
use anyhow::{anyhow, Result};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vst3::Steinberg::Linux::*;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::Vst::IAttributeList_::AttrID;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper, Interface};

fn tuid_eq(a: *const TUID, b: &[u8; 16]) -> bool {
    if a.is_null() {
        return false;
    }
    let a = unsafe { &*(a as *const [u8; 16]) };
    a == b
}

fn str16(s: &[TChar]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end].iter().map(|&c| c as u16).collect::<Vec<_>>())
}

fn str8(s: &[c_char]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..end].iter().map(|&c| c as u8).collect::<Vec<_>>()).to_string()
}

// ---------------------------------------------------------------------------
// Host-side COM objects
// ---------------------------------------------------------------------------

struct HostApp;
impl Class for HostApp {
    type Interfaces = (IHostApplication,);
}
impl IHostApplicationTrait for HostApp {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        let n: Vec<u16> = "Karvus".encode_utf16().collect();
        unsafe {
            let dst = &mut *name;
            for (i, c) in n.iter().enumerate() {
                dst[i] = *c as TChar;
            }
            dst[n.len()] = 0;
        }
        kResultOk
    }
    unsafe fn createInstance(&self, cid: *mut TUID, _iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        unsafe {
            if tuid_eq(cid, &IMessage::IID) {
                let m = ComWrapper::new(HostMessage { id: RefCell::new(None), attrs: ComWrapper::new(AttrList::default()) });
                *obj = m.to_com_ptr::<IMessage>().unwrap().into_raw() as *mut c_void;
                return kResultOk;
            }
            if tuid_eq(cid, &IAttributeList::IID) {
                let a = ComWrapper::new(AttrList::default());
                *obj = a.to_com_ptr::<IAttributeList>().unwrap().into_raw() as *mut c_void;
                return kResultOk;
            }
            *obj = std::ptr::null_mut();
        }
        kResultFalse
    }
}

#[derive(Clone)]
enum Attr {
    Int(i64),
    Float(f64),
    Str(Vec<TChar>),
    Bin(Vec<u8>),
}

#[derive(Default)]
struct AttrList {
    map: RefCell<HashMap<String, Attr>>,
}
impl Class for AttrList {
    type Interfaces = (IAttributeList,);
}
fn key(id: AttrID) -> String {
    if id.is_null() { String::new() } else { unsafe { CStr::from_ptr(id) }.to_string_lossy().to_string() }
}
impl IAttributeListTrait for AttrList {
    unsafe fn setInt(&self, id: AttrID, value: int64) -> tresult {
        self.map.borrow_mut().insert(key(id), Attr::Int(value));
        kResultOk
    }
    unsafe fn getInt(&self, id: AttrID, value: *mut int64) -> tresult {
        match self.map.borrow().get(&key(id)) {
            Some(Attr::Int(v)) => { unsafe { *value = *v }; kResultOk }
            _ => kResultFalse,
        }
    }
    unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
        self.map.borrow_mut().insert(key(id), Attr::Float(value));
        kResultOk
    }
    unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
        match self.map.borrow().get(&key(id)) {
            Some(Attr::Float(v)) => { unsafe { *value = *v }; kResultOk }
            _ => kResultFalse,
        }
    }
    unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
        let mut v = Vec::new();
        unsafe {
            let mut p = string;
            while !p.is_null() && *p != 0 {
                v.push(*p);
                p = p.add(1);
            }
        }
        v.push(0);
        self.map.borrow_mut().insert(key(id), Attr::Str(v));
        kResultOk
    }
    unsafe fn getString(&self, id: AttrID, string: *mut TChar, size_in_bytes: uint32) -> tresult {
        match self.map.borrow().get(&key(id)) {
            Some(Attr::Str(s)) => {
                let max = (size_in_bytes as usize / 2).min(s.len());
                if max == 0 { return kResultFalse; }
                unsafe {
                    std::ptr::copy_nonoverlapping(s.as_ptr(), string, max);
                    *string.add(max - 1) = 0;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setBinary(&self, id: AttrID, data: *const c_void, size: uint32) -> tresult {
        let v = unsafe { std::slice::from_raw_parts(data as *const u8, size as usize) }.to_vec();
        self.map.borrow_mut().insert(key(id), Attr::Bin(v));
        kResultOk
    }
    unsafe fn getBinary(&self, id: AttrID, data: *mut *const c_void, size: *mut uint32) -> tresult {
        match self.map.borrow().get(&key(id)) {
            Some(Attr::Bin(b)) => {
                unsafe {
                    *data = b.as_ptr() as *const c_void;
                    *size = b.len() as u32;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }
}

struct HostMessage {
    id: RefCell<Option<CString>>,
    attrs: ComWrapper<AttrList>,
}
impl Class for HostMessage {
    type Interfaces = (IMessage,);
}
impl IMessageTrait for HostMessage {
    unsafe fn getMessageID(&self) -> FIDString {
        self.id.borrow().as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null())
    }
    unsafe fn setMessageID(&self, id: FIDString) {
        *self.id.borrow_mut() = if id.is_null() { None } else { Some(unsafe { CStr::from_ptr(id) }.to_owned()) };
    }
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        self.attrs.as_com_ref::<IAttributeList>().map(|r| r.as_ptr()).unwrap_or(std::ptr::null_mut())
    }
}

#[derive(Default)]
struct MemStream {
    data: RefCell<Vec<u8>>,
    pos: Cell<usize>,
}
impl Class for MemStream {
    type Interfaces = (IBStream,);
}
impl IBStreamTrait for MemStream {
    unsafe fn read(&self, buffer: *mut c_void, n: int32, read: *mut int32) -> tresult {
        let d = self.data.borrow();
        let p = self.pos.get();
        let k = (n.max(0) as usize).min(d.len().saturating_sub(p));
        unsafe {
            std::ptr::copy_nonoverlapping(d.as_ptr().add(p), buffer as *mut u8, k);
            if !read.is_null() { *read = k as i32; }
        }
        self.pos.set(p + k);
        kResultOk
    }
    unsafe fn write(&self, buffer: *mut c_void, n: int32, written: *mut int32) -> tresult {
        let mut d = self.data.borrow_mut();
        let p = self.pos.get();
        let n = n.max(0) as usize;
        if d.len() < p + n {
            d.resize(p + n, 0);
        }
        unsafe {
            std::ptr::copy_nonoverlapping(buffer as *const u8, d.as_mut_ptr().add(p), n);
            if !written.is_null() { *written = n as i32; }
        }
        self.pos.set(p + n);
        kResultOk
    }
    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let len = self.data.borrow().len() as i64;
        let base = match mode { 0 => 0, 1 => self.pos.get() as i64, _ => len };
        let np = (base + pos).clamp(0, len);
        self.pos.set(np as usize);
        if !result.is_null() { unsafe { *result = np }; }
        kResultOk
    }
    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if !pos.is_null() { unsafe { *pos = self.pos.get() as i64 }; }
        kResultOk
    }
}

struct ParamQueue {
    id: ParamID,
    points: RefCell<Vec<(i32, f64)>>,
}
impl Class for ParamQueue {
    type Interfaces = (IParamValueQueue,);
}
impl IParamValueQueueTrait for ParamQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        self.points.borrow().len() as i32
    }
    unsafe fn getPoint(&self, index: int32, off: *mut int32, value: *mut ParamValue) -> tresult {
        match self.points.borrow().get(index as usize) {
            Some((o, v)) => { unsafe { *off = *o; *value = *v; } kResultOk }
            None => kResultFalse,
        }
    }
    unsafe fn addPoint(&self, off: int32, value: ParamValue, index: *mut int32) -> tresult {
        let mut p = self.points.borrow_mut();
        p.push((off, value));
        if !index.is_null() { unsafe { *index = p.len() as i32 - 1 }; }
        kResultOk
    }
}

#[derive(Default)]
struct ParamChanges {
    queues: RefCell<Vec<ComWrapper<ParamQueue>>>,
}
impl Class for ParamChanges {
    type Interfaces = (IParameterChanges,);
}
impl IParameterChangesTrait for ParamChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        self.queues.borrow().len() as i32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        self.queues.borrow().get(index as usize)
            .and_then(|q| q.as_com_ref::<IParamValueQueue>().map(|r| r.as_ptr()))
            .unwrap_or(std::ptr::null_mut())
    }
    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        let id = unsafe { *id };
        let mut qs = self.queues.borrow_mut();
        let pos = qs.iter().position(|q| q.id == id).unwrap_or_else(|| {
            qs.push(ComWrapper::new(ParamQueue { id, points: RefCell::new(Vec::new()) }));
            qs.len() - 1
        });
        if !index.is_null() { unsafe { *index = pos as i32 }; }
        qs[pos].as_com_ref::<IParamValueQueue>().map(|r| r.as_ptr()).unwrap_or(std::ptr::null_mut())
    }
}

#[derive(Default)]
struct EventList {
    events: RefCell<Vec<Event>>,
}
impl Class for EventList {
    type Interfaces = (IEventList,);
}
impl IEventListTrait for EventList {
    unsafe fn getEventCount(&self) -> int32 { self.events.borrow().len() as int32 }
    unsafe fn getEvent(&self, i: int32, e: *mut Event) -> tresult {
        match self.events.borrow().get(i as usize) {
            Some(ev) if !e.is_null() => {
                unsafe { std::ptr::copy_nonoverlapping(ev as *const Event, e, 1) };
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn addEvent(&self, e: *mut Event) -> tresult {
        let (Some(e), mut v) = (unsafe { e.as_ref() }, self.events.borrow_mut()) else { return kInvalidArgument };
        if v.len() < super::MAX_MADE {
            v.push(*e);
        }
        kResultOk
    }
}

/// The controller of a MIDI message and its value 0..1, as an index into `midi_map`.
fn control_of(e: &MidiEvent) -> Option<(usize, f64)> {
    let ch = (e.status & 0x0F) as usize * CONTROLS;
    match e.status & 0xF0 {
        0xB0 => Some((ch + e.d1.min(127) as usize, e.d2 as f64 / 127.0)),
        0xD0 => Some((ch + 128, e.d1 as f64 / 127.0)),
        0xE0 => Some((ch + 129, (((e.d2 as u16) << 7) | e.d1 as u16) as f64 / 16383.0)),
        _ => None,
    }
}

/// The notes a plugin sent. A note is named by its id later on; `ids` remembers their keys.
fn made_events(list: &[Event], ids: &mut Vec<(i32, u8)>, out: &mut Vec<MidiEvent>) {
    use Event_::EventTypes_::*;
    for e in list {
        let at = e.sampleOffset.max(0) as u32;
        let key = |p: i16| (0..128).contains(&p).then_some(p as u8);
        let kind = e.r#type as u32;
        unsafe {
            if kind == kNoteOnEvent as u32 {
                let n = e.__field0.noteOn;
                let Some(k) = key(n.pitch) else { continue };
                if n.noteId >= 0 {
                    ids.retain(|i| i.0 != n.noteId && i.1 != k);
                    if ids.len() < 256 {
                        ids.push((n.noteId, k));
                    }
                }
                let vel = (n.velocity.clamp(0.0, 1.0) * 127.0).round() as u8;
                out.push(if vel > 0 { MidiEvent::note_on(at, k, vel) } else { MidiEvent::note_off(at, k) });
                if n.tuning != 0.0 && n.tuning.is_finite() {
                    out.push(MidiEvent::tuning(at, k, (n.tuning as f64 / 100.0).clamp(-120.0, 120.0)));
                }
            } else if kind == kNoteOffEvent as u32 {
                if let Some(k) = key(e.__field0.noteOff.pitch) {
                    out.push(MidiEvent::note_off(at, k));
                }
            } else if kind == kNoteExpressionValueEvent as u32 {
                let x = e.__field0.noteExpressionValue;
                if let Some(i) = ids.iter().find(|i| i.0 == x.noteId).filter(|_| x.typeId == NoteExpressionTypeIDs_::kTuningTypeID && x.value.is_finite()) {
                    out.push(MidiEvent::tuning(at, i.1, x.value.clamp(0.0, 1.0) * 240.0 - 120.0));
                }
            }
        }
    }
}

fn midi_to_event(e: &MidiEvent) -> Option<Event> {
    unsafe {
        let mut ev: Event = std::mem::zeroed();
        ev.busIndex = 0;
        ev.sampleOffset = e.offset as i32;
        ev.flags = Event_::EventFlags_::kIsLive as u16;
        let ch = (e.status & 0x0F) as i16;
        if e.is_note_on() {
            ev.r#type = Event_::EventTypes_::kNoteOnEvent as u16;
            // note id = key, so slide tunings can name the note
            ev.__field0.noteOn = NoteOnEvent { channel: ch, pitch: e.d1 as i16, tuning: 0.0, velocity: e.d2 as f32 / 127.0, length: 0, noteId: e.d1 as i32 };
        } else if e.is_note_off() {
            ev.r#type = Event_::EventTypes_::kNoteOffEvent as u16;
            ev.__field0.noteOff = NoteOffEvent { channel: ch, pitch: e.d1 as i16, velocity: e.d2 as f32 / 127.0, noteId: e.d1 as i32, tuning: 0.0 };
        } else if e.is_tuning() {
            // tuning: -120..120 semitones as 0..1
            ev.r#type = Event_::EventTypes_::kNoteExpressionValueEvent as u16;
            ev.__field0.noteExpressionValue = NoteExpressionValueEvent { typeId: NoteExpressionTypeIDs_::kTuningTypeID, noteId: e.d1 as i32, value: ((e.semitones() + 120.0) / 240.0).clamp(0.0, 1.0) };
        } else if e.status & 0xF0 == 0xA0 {
            ev.r#type = Event_::EventTypes_::kPolyPressureEvent as u16;
            ev.__field0.polyPressure = PolyPressureEvent { channel: ch, pitch: e.d1 as i16, pressure: e.d2 as f32 / 127.0, noteId: e.d1 as i32 };
        } else if let Some((x, v)) = e.expr_info() {
            use super::Expr;
            let set = |id, value| NoteExpressionValueEvent { typeId: id, noteId: e.d1 as i32, value };
            match x {
                Expr::Pressure => {
                    ev.r#type = Event_::EventTypes_::kPolyPressureEvent as u16;
                    ev.__field0.polyPressure = PolyPressureEvent { channel: 0, pitch: e.d1 as i16, pressure: v as f32, noteId: e.d1 as i32 };
                }
                Expr::Slide => {
                    ev.r#type = Event_::EventTypes_::kNoteExpressionValueEvent as u16;
                    ev.__field0.noteExpressionValue = set(NoteExpressionTypeIDs_::kBrightnessTypeID, v);
                }
                Expr::Pan => {
                    ev.r#type = Event_::EventTypes_::kNoteExpressionValueEvent as u16;
                    ev.__field0.noteExpressionValue = set(NoteExpressionTypeIDs_::kPanTypeID, v * 0.5 + 0.5);
                }
            }
        } else {
            return None;
        }
        Some(ev)
    }
}

/// Edits made in the plugin's own editor; forwarded to the processor on the next block.
struct Handler {
    edits: std::sync::Arc<std::sync::Mutex<Vec<(ParamID, f64)>>>,
}
impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}
impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult { kResultOk }
    unsafe fn performEdit(&self, id: ParamID, v: ParamValue) -> tresult {
        if let Ok(mut e) = self.edits.lock() {
            e.retain(|(i, _)| *i != id);
            e.push((id, v));
        }
        kResultOk
    }
    unsafe fn endEdit(&self, _id: ParamID) -> tresult { kResultOk }
    unsafe fn restartComponent(&self, _flags: int32) -> tresult { kResultOk }
}

#[derive(Default)]
struct Frame {
    resize: Cell<Option<(i32, i32)>>,
    fds: RefCell<Vec<(ComPtr<IEventHandler>, i32)>>,
    timers: RefCell<Vec<(ComPtr<ITimerHandler>, Duration, Instant)>>,
}
impl Class for Frame {
    type Interfaces = (IPlugFrame, IRunLoop);
}
impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, new_size: *mut ViewRect) -> tresult {
        unsafe {
            if new_size.is_null() { return kInvalidArgument; }
            let r = *new_size;
            self.resize.set(Some((r.right - r.left, r.bottom - r.top)));
            if let Some(v) = ComRef::from_raw(view) {
                v.onSize(new_size);
            }
        }
        kResultOk
    }
}
impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, h: *mut IEventHandler, fd: FileDescriptor) -> tresult {
        if let Some(r) = unsafe { ComRef::from_raw(h) } {
            self.fds.borrow_mut().push((r.to_com_ptr(), fd));
        }
        kResultOk
    }
    unsafe fn unregisterEventHandler(&self, h: *mut IEventHandler) -> tresult {
        self.fds.borrow_mut().retain(|(p, _)| p.as_ptr() != h);
        kResultOk
    }
    unsafe fn registerTimer(&self, h: *mut ITimerHandler, ms: TimerInterval) -> tresult {
        if let Some(r) = unsafe { ComRef::from_raw(h) } {
            let d = Duration::from_millis(ms.max(5));
            self.timers.borrow_mut().push((r.to_com_ptr(), d, Instant::now() + d));
        }
        kResultOk
    }
    unsafe fn unregisterTimer(&self, h: *mut ITimerHandler) -> tresult {
        self.timers.borrow_mut().retain(|(p, _, _)| p.as_ptr() != h);
        kResultOk
    }
}

// ---------------------------------------------------------------------------
// Module loading
// ---------------------------------------------------------------------------

/// The library inside a bundle: `Contents/x86_64-linux/NAME.so` on Linux,
/// `Contents/x86_64-win/NAME.vst3` on Windows (or the bundle itself when it is a file).
fn binary_path(bundle: &Path) -> PathBuf {
    if bundle.is_file() {
        return bundle.to_path_buf();
    }
    let stem = bundle.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let (os, ext) = if cfg!(windows) { ("win", "vst3") } else { ("linux", "so") };
    let arch = match std::env::consts::ARCH {
        "x86" if cfg!(windows) => "x86",
        "aarch64" if cfg!(windows) => "arm64",
        a => a,
    };
    let dir = bundle.join("Contents").join(format!("{arch}-{os}"));
    let p = dir.join(format!("{stem}.{ext}"));
    if p.exists() {
        return p;
    }
    // fall back to any library inside
    std::fs::read_dir(&dir)
        .ok()
        .and_then(|rd| rd.flatten().map(|e| e.path()).find(|p| p.is_file() && p.extension().map(|e| e.eq_ignore_ascii_case(ext)).unwrap_or(false)))
        .unwrap_or(p)
}

struct Module {
    _lib: std::mem::ManuallyDrop<libloading::Library>,
    factory: ComPtr<IPluginFactory>,
}

fn open_module(bundle: &Path) -> Result<Module> {
    let bin = binary_path(bundle);
    unsafe {
        #[cfg(unix)]
        let lib: libloading::Library = {
            let ul = libloading::os::unix::Library::new(&bin).map_err(|e| anyhow!("loading {}: {e}", bin.display()))?;
            let raw = ul.into_raw();
            let lib: libloading::Library = libloading::os::unix::Library::from_raw(raw).into();
            if let Ok(entry) = lib.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"ModuleEntry\0") {
                if !entry(raw) {
                    return Err(anyhow!("ModuleEntry failed"));
                }
            }
            lib
        };
        #[cfg(windows)]
        let lib: libloading::Library = {
            let lib = libloading::Library::new(&bin).map_err(|e| anyhow!("loading {}: {e}", bin.display()))?;
            if let Ok(entry) = lib.get::<unsafe extern "system" fn() -> bool>(b"InitDll\0") {
                if !entry() {
                    return Err(anyhow!("InitDll failed"));
                }
            }
            lib
        };
        let gpf = lib
            .get::<unsafe extern "C" fn() -> *mut IPluginFactory>(b"GetPluginFactory\0")
            .map_err(|_| anyhow!("not a VST3 module (no GetPluginFactory)"))?;
        let f = gpf();
        let factory = ComPtr::from_raw(f).ok_or_else(|| anyhow!("GetPluginFactory returned null"))?;
        Ok(Module { _lib: std::mem::ManuallyDrop::new(lib), factory })
    }
}

fn audio_classes(m: &Module) -> Vec<(TUID, String)> {
    let mut out = Vec::new();
    unsafe {
        let n = m.factory.countClasses();
        for i in 0..n {
            let mut info: PClassInfo = std::mem::zeroed();
            if m.factory.getClassInfo(i, &mut info) == kResultOk && str8(&info.category) == "Audio Module Class" {
                out.push((info.cid, str8(&info.name)));
            }
        }
    }
    out
}

fn hex(t: &TUID) -> String {
    t.iter().map(|b| format!("{:02x}", *b as u8)).collect()
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginRef>> {
    let m = open_module(path)?;
    Ok(audio_classes(&m)
        .into_iter()
        .map(|(cid, name)| PluginRef { format: Format::Vst3, path: path.to_path_buf(), sub_id: Some(hex(&cid)), name })
        .collect())
}

/// Plugins in a bundle with vendor and sub-categories ("Instrument|Synth", "Fx|Reverb"...).
pub fn describe(path: &Path) -> Result<Vec<super::db::Entry>> {
    let m = open_module(path)?;
    let mut fvendor = String::new();
    unsafe {
        let mut fi: PFactoryInfo = std::mem::zeroed();
        if m.factory.getFactoryInfo(&mut fi) == kResultOk {
            fvendor = str8(&fi.vendor);
        }
    }
    let f2 = m.factory.cast::<IPluginFactory2>();
    let mut out = Vec::new();
    unsafe {
        let n = m.factory.countClasses();
        for i in 0..n {
            let mut info: PClassInfo = std::mem::zeroed();
            if m.factory.getClassInfo(i, &mut info) != kResultOk || str8(&info.category) != "Audio Module Class" {
                continue;
            }
            let (mut vendor, mut cats) = (fvendor.clone(), String::new());
            if let Some(f2) = &f2 {
                let mut i2: PClassInfo2 = std::mem::zeroed();
                if f2.getClassInfo2(i, &mut i2) == kResultOk {
                    cats = str8(&i2.subCategories);
                    let v = str8(&i2.vendor);
                    if !v.is_empty() {
                        vendor = v;
                    }
                }
            }
            let instrument = cats.split('|').any(|c| c == "Instrument");
            out.push(super::db::Entry {
                r: PluginRef { format: Format::Vst3, path: path.to_path_buf(), sub_id: Some(hex(&info.cid)), name: str8(&info.name) },
                vendor,
                category: cats.replace('|', " "),
                instrument: Some(instrument),
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Plugin instance
// ---------------------------------------------------------------------------

struct Param {
    id: ParamID,
    name: String,
    steps: u32,
    default: f64,
}

pub struct Vst3Plugin {
    _module: Module,
    name: String,
    host: ComWrapper<HostApp>,
    handler: ComWrapper<Handler>,
    component: ComPtr<IComponent>,
    processor: Option<ComPtr<IAudioProcessor>>,
    controller: Option<ComPtr<IEditController>>,
    separate_controller: bool,
    params: Vec<Param>,
    view: Option<ComPtr<IPlugView>>,
    frame: ComWrapper<Frame>,
    editor: Option<EditorWindow>,
    edits: std::sync::Arc<std::sync::Mutex<Vec<(ParamID, f64)>>>,
    rt: Option<Box<Rt>>,
    /// The parameter behind each MIDI controller: `CONTROLS` for each of the 16 channels.
    midi_map: Vec<Option<ParamID>>,
    /// It has a pitch for single notes (a tuning note expression).
    note_pitch: bool,
}

/// Controllers 0-127, then pressure and pitch bend.
const CONTROLS: usize = 130;

/// Processing state while active.
struct Rt {
    sample_rate: f64,
    max_block: usize,
    mode: i32,
    n_in_bus: usize,
    n_out_bus: usize,
    in_bufs: Vec<Vec<Vec<f32>>>,
    out_bufs: Vec<Vec<Vec<f32>>>,
    changes_in: ComWrapper<ParamChanges>,
    changes_out: ComWrapper<ParamChanges>,
    events_in: ComWrapper<EventList>,
    events_out: ComWrapper<EventList>,
    /// Notes it sent, by their ids: (id, key).
    made_ids: Vec<(i32, u8)>,
    ctx: ProcessContext,
    pos: i64,
    first: bool,
    latency: usize,
}

// All COM objects are only touched while holding the plugin's mutex.
unsafe impl Send for Vst3Plugin {}

impl Vst3Plugin {
    pub fn load(path: &Path, sub_id: Option<&str>, _sr: f64) -> Result<Self> {
        let module = open_module(path)?;
        let classes = audio_classes(&module);
        let (cid, name) = match sub_id {
            Some(s) => classes.iter().find(|(c, _)| hex(c) == s).cloned(),
            None => classes.first().cloned(),
        }
        .ok_or_else(|| anyhow!("no audio module class found"))?;
        let host = ComWrapper::new(HostApp);
        let host_unknown = host.as_com_ref::<IHostApplication>().unwrap().as_ptr() as *mut FUnknown;
        unsafe {
            let mut obj: *mut c_void = std::ptr::null_mut();
            let r = module.factory.createInstance(cid.as_ptr(), IComponent::IID.as_ptr() as *const c_char, &mut obj);
            let component = if r == kResultOk { ComPtr::from_raw(obj as *mut IComponent) } else { None }
                .ok_or_else(|| anyhow!("could not create component"))?;
            if component.initialize(host_unknown) != kResultOk {
                return Err(anyhow!("component.initialize failed"));
            }
            let processor = component.cast::<IAudioProcessor>().ok_or_else(|| anyhow!("component is not an IAudioProcessor"))?;
            // controller
            let mut separate = false;
            let mut controller = component.cast::<IEditController>();
            if controller.is_none() {
                let mut ccid: TUID = [0; 16];
                if component.getControllerClassId(&mut ccid) == kResultOk {
                    let mut obj: *mut c_void = std::ptr::null_mut();
                    if module.factory.createInstance(ccid.as_ptr(), IEditController::IID.as_ptr() as *const c_char, &mut obj) == kResultOk {
                        if let Some(c) = ComPtr::from_raw(obj as *mut IEditController) {
                            if c.initialize(host_unknown) == kResultOk {
                                controller = Some(c);
                                separate = true;
                            }
                        }
                    }
                }
            }
            let edits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let handler = ComWrapper::new(Handler { edits: edits.clone() });
            if let Some(c) = &controller {
                if separate {
                    if let (Some(a), Some(b)) = (component.cast::<IConnectionPoint>(), c.cast::<IConnectionPoint>()) {
                        a.connect(b.as_ptr());
                        b.connect(a.as_ptr());
                    }
                    let stream = ComWrapper::new(MemStream::default());
                    let sp = stream.as_com_ref::<IBStream>().unwrap().as_ptr();
                    if component.getState(sp) == kResultOk {
                        stream.pos.set(0);
                        c.setComponentState(sp);
                    }
                }
                c.setComponentHandler(handler.as_com_ref::<IComponentHandler>().unwrap().as_ptr());
            }
            let mut p = Vst3Plugin {
                _module: module,
                name,
                host,
                handler,
                component,
                processor: Some(processor),
                controller,
                separate_controller: separate,
                params: Vec::new(),
                view: None,
                frame: ComWrapper::new(Frame::default()),
                editor: None,
                edits,
                rt: None,
                midi_map: Vec::new(),
                note_pitch: false,
            };
            p.scan_params();
            p.scan_midi();
            Ok(p)
        }
    }

    /// What the plugin does with MIDI controllers and with the pitch of single notes. VST3 has
    /// no MIDI: controllers are parameters that the plugin names.
    fn scan_midi(&mut self) {
        let Some(c) = &self.controller else { return };
        unsafe {
            if let Some(m) = c.cast::<IMidiMapping>() {
                self.midi_map = (0..16 * CONTROLS)
                    .map(|i| {
                        let mut id: ParamID = 0;
                        (m.getMidiControllerAssignment(0, (i / CONTROLS) as i16, (i % CONTROLS) as CtrlNumber, &mut id) == kResultTrue).then_some(id)
                    })
                    .collect();
            }
            if let Some(x) = c.cast::<INoteExpressionController>() {
                self.note_pitch = (0..x.getNoteExpressionCount(0, 0).clamp(0, 256)).any(|i| {
                    let mut info: NoteExpressionTypeInfo = std::mem::zeroed();
                    x.getNoteExpressionInfo(0, 0, i, &mut info) == kResultOk && info.typeId == NoteExpressionTypeIDs_::kTuningTypeID
                });
            }
        }
    }

    fn scan_params(&mut self) {
        self.params.clear();
        let Some(c) = &self.controller else { return };
        unsafe {
            let n = c.getParameterCount();
            for i in 0..n {
                let mut info: ParameterInfo = std::mem::zeroed();
                if c.getParameterInfo(i, &mut info) != kResultOk {
                    continue;
                }
                let name = str16(&info.title);
                let hidden = info.flags & (ParameterInfo_::ParameterFlags_::kIsHidden | ParameterInfo_::ParameterFlags_::kIsReadOnly) as i32 != 0;
                if hidden || name.starts_with("MIDI CC ") {
                    continue;
                }
                self.params.push(Param { id: info.id, name, steps: info.stepCount.max(0) as u32, default: info.defaultNormalizedValue });
            }
        }
    }

    /// Channel count of a bus arrangement.
    fn arr_channels(a: SpeakerArrangement) -> usize {
        a.count_ones() as usize
    }
}

impl Plugin for Vst3Plugin {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn format(&self) -> Format {
        Format::Vst3
    }
    fn param_count(&mut self) -> usize {
        self.params.len()
    }
    fn param_id(&mut self, index: usize) -> Option<u32> {
        self.params.get(index).map(|p| p.id)
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        let p = self.params.get(index)?;
        let value = self.controller.as_ref().map(|c| unsafe { c.getParamNormalized(p.id) }).unwrap_or(0.0);
        Some(ParamInfo { name: p.name.clone(), value, default: p.default, steps: p.steps })
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        if let (Some(p), Some(c)) = (self.params.get(index), &self.controller) {
            unsafe { c.setParamNormalized(p.id, normalized) };
            if let Ok(mut e) = self.edits.lock() {
                e.retain(|(i, _)| *i != p.id);
                e.push((p.id, normalized));
            }
        }
    }
    fn param_text(&mut self, index: usize) -> String {
        let (Some(p), Some(c)) = (self.params.get(index), &self.controller) else { return String::new() };
        unsafe {
            let v = c.getParamNormalized(p.id);
            let mut s: String128 = [0; 128];
            if c.getParamStringByValue(p.id, v, &mut s) == kResultOk {
                return str16(&s);
            }
            format!("{v:.3}")
        }
    }

    fn save_state(&mut self) -> Option<Vec<u8>> {
        unsafe {
            let cs = ComWrapper::new(MemStream::default());
            if self.component.getState(cs.as_com_ref::<IBStream>().unwrap().as_ptr()) != kResultOk {
                return None;
            }
            let comp = cs.data.borrow().clone();
            let mut ctrl = Vec::new();
            if let Some(c) = &self.controller {
                let ks = ComWrapper::new(MemStream::default());
                if c.getState(ks.as_com_ref::<IBStream>().unwrap().as_ptr()) == kResultOk {
                    ctrl = ks.data.borrow().clone();
                }
            }
            let mut out = (comp.len() as u32).to_le_bytes().to_vec();
            out.extend_from_slice(&comp);
            out.extend_from_slice(&ctrl);
            Some(out)
        }
    }

    fn load_state(&mut self, data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }
        let n = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
        if data.len() < 4 + n {
            return false;
        }
        let (comp, ctrl) = (&data[4..4 + n], &data[4 + n..]);
        let stream = |d: &[u8]| ComWrapper::new(MemStream { data: RefCell::new(d.to_vec()), pos: Cell::new(0) });
        unsafe {
            let cs = stream(comp);
            let ok = self.component.setState(cs.as_com_ref::<IBStream>().unwrap().as_ptr()) == kResultOk;
            if let Some(c) = &self.controller {
                let cs2 = stream(comp);
                c.setComponentState(cs2.as_com_ref::<IBStream>().unwrap().as_ptr());
                if !ctrl.is_empty() {
                    let ks = stream(ctrl);
                    c.setState(ks.as_com_ref::<IBStream>().unwrap().as_ptr());
                }
            }
            ok
        }
    }

    fn is_instrument(&mut self) -> bool {
        use BusDirections_::*;
        use MediaTypes_::*;
        unsafe {
            let ev_in = self.component.getBusCount(kEvent as i32, kInput as i32);
            let au_in = self.component.getBusCount(kAudio as i32, kInput as i32);
            ev_in > 0 && au_in == 0
        }
    }
    fn is_active(&self) -> bool {
        self.rt.is_some()
    }

    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        use BusDirections_::*;
        use MediaTypes_::*;
        if let Some(rt) = &self.rt {
            if (rt.sample_rate - sample_rate).abs() < 0.5 && rt.max_block >= max_block {
                return Ok(());
            }
        }
        self.deactivate();
        unsafe {
            let comp = &self.component;
            let proc_ = self.processor.as_ref().ok_or_else(|| anyhow!("no processor"))?;
            let n_in_bus = comp.getBusCount(kAudio as i32, kInput as i32).max(0) as usize;
            let n_out_bus = comp.getBusCount(kAudio as i32, kOutput as i32).max(0) as usize;
            if n_out_bus == 0 {
                return Err(anyhow!("plugin has no audio outputs"));
            }
            let mut in_arr: Vec<SpeakerArrangement> = (0..n_in_bus).map(|i| {
                let mut a: SpeakerArrangement = 0;
                proc_.getBusArrangement(kInput as i32, i as i32, &mut a);
                if i == 0 { SpeakerArr::kStereo } else { a }
            }).collect();
            let mut out_arr: Vec<SpeakerArrangement> = (0..n_out_bus).map(|i| {
                let mut a: SpeakerArrangement = 0;
                proc_.getBusArrangement(kOutput as i32, i as i32, &mut a);
                if i == 0 { SpeakerArr::kStereo } else { a }
            }).collect();
            if proc_.setBusArrangements(in_arr.as_mut_ptr(), n_in_bus as i32, out_arr.as_mut_ptr(), n_out_bus as i32) != kResultOk {
                for (i, a) in in_arr.iter_mut().enumerate() {
                    proc_.getBusArrangement(kInput as i32, i as i32, a);
                }
                for (i, a) in out_arr.iter_mut().enumerate() {
                    proc_.getBusArrangement(kOutput as i32, i as i32, a);
                }
            }
            for i in 0..n_in_bus {
                comp.activateBus(kAudio as i32, kInput as i32, i as i32, (i == 0) as u8);
            }
            for i in 0..n_out_bus {
                comp.activateBus(kAudio as i32, kOutput as i32, i as i32, (i == 0) as u8);
            }
            if comp.getBusCount(kEvent as i32, kInput as i32) > 0 {
                comp.activateBus(kEvent as i32, kInput as i32, 0, 1);
            }
            if comp.getBusCount(kEvent as i32, kOutput as i32) > 0 {
                comp.activateBus(kEvent as i32, kOutput as i32, 0, 1);
            }
            let mut setup = ProcessSetup {
                processMode: ProcessModes_::kRealtime as i32,
                symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
                maxSamplesPerBlock: max_block as i32,
                sampleRate: sample_rate,
            };
            if proc_.setupProcessing(&mut setup) != kResultOk {
                return Err(anyhow!("setupProcessing failed"));
            }
            comp.setActive(1);
            proc_.setProcessing(1);
            let latency = proc_.getLatencySamples().max(0) as usize;
            let in_bufs = in_arr.iter().map(|a| vec![vec![0.0; max_block]; Self::arr_channels(*a)]).collect();
            let out_bufs = out_arr.iter().map(|a| vec![vec![0.0; max_block]; Self::arr_channels(*a).max(1)]).collect();
            let mut ctx: ProcessContext = std::mem::zeroed();
            ctx.sampleRate = sample_rate;
            ctx.tempo = 120.0;
            ctx.timeSigNumerator = 4;
            ctx.timeSigDenominator = 4;
            ctx.state = (ProcessContext_::StatesAndFlags_::kPlaying | ProcessContext_::StatesAndFlags_::kTempoValid
                | ProcessContext_::StatesAndFlags_::kTimeSigValid) as u32;
            self.rt = Some(Box::new(Rt {
                sample_rate,
                max_block,
                mode: setup.processMode,
                n_in_bus,
                n_out_bus,
                in_bufs,
                out_bufs,
                changes_in: ComWrapper::new(ParamChanges::default()),
                changes_out: ComWrapper::new(ParamChanges::default()),
                events_in: ComWrapper::new(EventList::default()),
                events_out: ComWrapper::new(EventList::default()),
                made_ids: Vec::new(),
                ctx,
                pos: 0,
                first: true,
                latency,
            }));
        }
        Ok(())
    }

    fn clear(&mut self) {
        if let (Some(_), Some(p)) = (&self.rt, &self.processor) {
            unsafe {
                p.setProcessing(0);
                p.setProcessing(1);
            }
        }
    }

    fn deactivate(&mut self) {
        if self.rt.take().is_some() {
            if let Some(p) = &self.processor {
                unsafe {
                    p.setProcessing(0);
                    self.component.setActive(0);
                }
            }
        }
    }

    fn set_transport(&mut self, t: &Transport) {
        if let Some(rt) = self.rt.as_mut() {
            use ProcessContext_::StatesAndFlags_ as F;
            rt.ctx.tempo = t.bpm;
            rt.ctx.projectTimeMusic = t.beat;
            rt.ctx.barPositionMusic = t.bar_start();
            rt.ctx.timeSigNumerator = t.beats_per_bar.max(1) as i32;
            rt.ctx.timeSigDenominator = 4;
            rt.ctx.state = (F::kTempoValid | F::kTimeSigValid | F::kProjectTimeMusicValid | F::kBarPositionValid | if t.playing { F::kPlaying } else { 0 }) as u32;
        }
    }

    fn latency(&mut self) -> usize {
        self.rt.as_ref().map(|r| r.latency).unwrap_or(0)
    }

    fn note_pitch(&mut self) -> bool {
        self.note_pitch
    }

    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let frames = output[0].len();
        let (Some(rt), Some(proc_)) = (self.rt.as_deref_mut(), self.processor.as_ref()) else {
            output[0].fill(0.0);
            output[1].fill(0.0);
            return;
        };
        let frames = frames.min(rt.max_block);
        if frames == 0 {
            return;
        }
        unsafe {
            // parameters: everything on the first block, then UI/editor edits
            let add_at = |id: ParamID, v: f64, at: u32| {
                let mut idx = 0;
                let q = rt.changes_in.addParameterData(&id, &mut idx);
                if let Some(q) = ComRef::from_raw(q) {
                    q.addPoint(at as i32, v, &mut idx);
                }
            };
            let add = |id, v| add_at(id, v, 0);
            if rt.first {
                if let Some(c) = &self.controller {
                    // (not the pitch bends: their parameters may say 0, which is all the way down)
                    let bend = |id: ParamID| self.midi_map.iter().skip(CONTROLS - 1).step_by(CONTROLS).any(|m| *m == Some(id));
                    for p in self.params.iter().filter(|p| !bend(p.id)) {
                        add(p.id, c.getParamNormalized(p.id));
                    }
                }
                rt.first = false;
            }
            if let Ok(mut e) = self.edits.try_lock() {
                for (id, v) in e.drain(..) {
                    add(id, v);
                }
            }
            for e in events {
                if let Some((i, v)) = control_of(e) {
                    if let Some(Some(id)) = self.midi_map.get(i) {
                        add_at(*id, v, e.offset);
                    }
                }
            }
            {
                let mut evs = rt.events_in.events.borrow_mut();
                evs.clear();
                evs.extend(events.iter().filter_map(midi_to_event));
            }
            if let Some(bus) = rt.in_bufs.get_mut(0) {
                super::fill_inputs(input, bus, frames);
            }
            for bus in rt.out_bufs.iter_mut() {
                for c in bus.iter_mut() {
                    c[..frames].fill(0.0);
                }
            }
            let mut in_ptrs: Vec<Vec<*mut f32>> = rt.in_bufs.iter_mut().map(|bus| bus.iter_mut().map(|c| c.as_mut_ptr()).collect()).collect();
            let mut out_ptrs: Vec<Vec<*mut f32>> = rt.out_bufs.iter_mut().map(|bus| bus.iter_mut().map(|c| c.as_mut_ptr()).collect()).collect();
            let mut in_abb: Vec<AudioBusBuffers> = in_ptrs.iter_mut().map(|p| AudioBusBuffers {
                numChannels: p.len() as i32, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: p.as_mut_ptr() },
            }).collect();
            let mut out_abb: Vec<AudioBusBuffers> = out_ptrs.iter_mut().map(|p| AudioBusBuffers {
                numChannels: p.len() as i32, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: p.as_mut_ptr() },
            }).collect();
            rt.ctx.projectTimeSamples = rt.pos;
            rt.ctx.continousTimeSamples = rt.pos;
            let mut data = ProcessData {
                processMode: rt.mode,
                symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
                numSamples: frames as i32,
                numInputs: rt.n_in_bus as i32,
                numOutputs: rt.n_out_bus as i32,
                inputs: if rt.n_in_bus > 0 { in_abb.as_mut_ptr() } else { std::ptr::null_mut() },
                outputs: out_abb.as_mut_ptr(),
                inputParameterChanges: rt.changes_in.as_com_ref::<IParameterChanges>().unwrap().as_ptr(),
                outputParameterChanges: rt.changes_out.as_com_ref::<IParameterChanges>().unwrap().as_ptr(),
                inputEvents: rt.events_in.as_com_ref::<IEventList>().unwrap().as_ptr(),
                outputEvents: rt.events_out.as_com_ref::<IEventList>().unwrap().as_ptr(),
                processContext: &mut rt.ctx,
            };
            rt.events_out.events.borrow_mut().clear();
            proc_.process(&mut data);
            rt.changes_in.queues.borrow_mut().clear();
            rt.changes_out.queues.borrow_mut().clear();
            rt.pos += frames as i64;
            super::copy_outputs(&rt.out_bufs[0], output, frames);
        }
    }

    fn made_notes(&mut self, out: &mut Vec<MidiEvent>) {
        if let Some(rt) = &mut self.rt {
            let mut v = rt.events_out.events.borrow_mut();
            made_events(&v, &mut rt.made_ids, out);
            v.clear();
        }
    }

    fn main_channels(&mut self) -> (usize, usize) {
        use BusDirections_::*;
        use MediaTypes_::*;
        let Some(proc_) = &self.processor else { return (0, 0) };
        unsafe {
            let comp = &self.component;
            let get = |dir: i32| -> usize {
                if comp.getBusCount(kAudio as i32, dir) <= 0 {
                    return 0;
                }
                let mut a: SpeakerArrangement = 0;
                proc_.getBusArrangement(dir, 0, &mut a);
                // a plugin that can do stereo reports so after negotiation; probe it
                let mut st = SpeakerArr::kStereo;
                let mut st2 = SpeakerArr::kStereo;
                let n_in = comp.getBusCount(kAudio as i32, kInput as i32);
                let n_out = comp.getBusCount(kAudio as i32, kOutput as i32);
                if n_in <= 1 && n_out == 1 && proc_.setBusArrangements(if n_in == 1 { &mut st } else { std::ptr::null_mut() }, n_in, &mut st2, 1) == kResultOk {
                    return 2;
                }
                Self::arr_channels(a)
            };
            (get(kInput as i32), get(kOutput as i32))
        }
    }

    fn has_editor(&mut self) -> bool {
        self.controller.is_some()
    }

    fn open_editor(&mut self) -> Result<()> {
        if self.editor.is_some() {
            return Ok(());
        }
        let c = self.controller.as_ref().ok_or_else(|| anyhow!("no edit controller"))?;
        unsafe {
            let v = c.createView(b"editor\0".as_ptr() as *const c_char);
            let view = ComPtr::from_raw(v).ok_or_else(|| anyhow!("plugin has no editor view"))?;
            if view.isPlatformTypeSupported(super::editor::VST3_PLATFORM) != kResultOk {
                return Err(anyhow!("editor does not support this system's windows"));
            }
            view.setFrame(self.frame.as_com_ref::<IPlugFrame>().unwrap().as_ptr());
            let mut r = ViewRect { left: 0, top: 0, right: 640, bottom: 480 };
            view.getSize(&mut r);
            let win = EditorWindow::new(&self.name, (r.right - r.left).max(100) as u32, (r.bottom - r.top).max(100) as u32)?;
            if view.attached(win.handle(), super::editor::VST3_PLATFORM) != kResultOk {
                view.setFrame(std::ptr::null_mut());
                return Err(anyhow!("editor failed to attach"));
            }
            self.view = Some(view);
            self.editor = Some(win);
        }
        Ok(())
    }

    fn close_editor(&mut self) {
        if let Some(v) = self.view.take() {
            unsafe {
                v.removed();
                v.setFrame(std::ptr::null_mut());
            }
        }
        self.editor = None;
    }

    fn editor_open(&self) -> bool {
        self.editor.is_some()
    }

    fn idle(&mut self) {
        if self.editor.is_none() {
            return;
        }
        // fds
        let fds: Vec<(i32, i16)> = self.frame.fds.borrow().iter().map(|(_, fd)| (*fd, super::POLLIN)).collect();
        for (fd, _) in poll_fds(&fds) {
            let h: Vec<ComPtr<IEventHandler>> = self.frame.fds.borrow().iter().filter(|(_, f)| *f == fd).map(|(h, _)| h.clone()).collect();
            for h in h {
                unsafe { h.onFDIsSet(fd) };
            }
        }
        // timers
        let now = Instant::now();
        let due: Vec<ComPtr<ITimerHandler>> = {
            let mut t = self.frame.timers.borrow_mut();
            t.iter_mut().filter(|(_, _, next)| now >= *next).map(|(h, d, next)| { *next = now + *d; h.clone() }).collect()
        };
        for h in due {
            unsafe { h.onTimer() };
        }
        if let Some((w, h)) = self.frame.resize.take() {
            if let Some(win) = &self.editor {
                win.resize(w.max(50) as u32, h.max(50) as u32);
            }
        }
        if self.editor.as_mut().map(|w| w.poll_closed()).unwrap_or(false) {
            self.close_editor();
        }
    }
}

impl Drop for Vst3Plugin {
    fn drop(&mut self) {
        self.close_editor();
        self.deactivate();
        unsafe {
            if let Some(c) = self.controller.take() {
                c.setComponentHandler(std::ptr::null_mut());
                if self.separate_controller {
                    if let (Some(a), Some(b)) = (self.component.cast::<IConnectionPoint>(), c.cast::<IConnectionPoint>()) {
                        a.disconnect(b.as_ptr());
                        b.disconnect(a.as_ptr());
                    }
                    c.terminate();
                }
            }
            self.processor = None;
            self.component.terminate();
        }
        let _ = (&self.host, &self.handler);
    }
}
