//! LV2 editors: a library of its own that draws into our window and talks to the plugin only
//! through the host (some read the plugin directly too: instance access).

use super::super::editor::EditorWindow;
use super::*;

type WriteFn = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
struct UiDescriptor {
    uri: *const c_char,
    instantiate: Option<unsafe extern "C" fn(*const UiDescriptor, *const c_char, *const c_char, WriteFn, *mut c_void, *mut *mut c_void, Features) -> *mut c_void>,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    port_event: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct Idle {
    idle: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
}

#[repr(C)]
struct Resize {
    handle: *mut c_void,
    f: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
}

#[repr(C)]
struct PortMap {
    handle: *mut c_void,
    f: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct Subscribe {
    handle: *mut c_void,
    on: unsafe extern "C" fn(*mut c_void, u32, u32, Features) -> u32,
    off: unsafe extern "C" fn(*mut c_void, u32, u32, Features) -> u32,
}

#[repr(C)]
struct Touch {
    handle: *mut c_void,
    f: unsafe extern "C" fn(*mut c_void, u32, bool),
}

#[repr(C)]
struct DataAccess {
    f: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

/// What the editor may call, from any thread.
struct Controller {
    symbols: Vec<String>,
    written: Mutex<Vec<(usize, u32, Vec<u8>)>>,
    size: Mutex<Option<(u32, u32)>>,
}

unsafe extern "C" fn write(c: *mut c_void, port: u32, size: u32, kind: u32, data: *const c_void) {
    if c.is_null() || data.is_null() || size > 1 << 24 {
        return;
    }
    let c = unsafe { &*(c as *const Controller) };
    let mut w = c.written.lock();
    if w.len() < 4096 {
        w.push((port as usize, kind, unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec()));
    }
}

unsafe extern "C" fn resize(c: *mut c_void, w: i32, h: i32) -> i32 {
    if w <= 0 || h <= 0 || c.is_null() {
        return 1;
    }
    *unsafe { &*(c as *const Controller) }.size.lock() = Some((w.min(16_000) as u32, h.min(16_000) as u32));
    0
}

unsafe extern "C" fn port_index(c: *mut c_void, symbol: *const c_char) -> u32 {
    if c.is_null() || symbol.is_null() {
        return u32::MAX;
    }
    let s = unsafe { CStr::from_ptr(symbol) }.to_bytes();
    unsafe { &*(c as *const Controller) }.symbols.iter().position(|x| x.as_bytes() == s).map(|i| i as u32).unwrap_or(u32::MAX)
}

/// Every port is told anyway.
unsafe extern "C" fn subscribe(_: *mut c_void, _: u32, _: u32, _: Features) -> u32 {
    0
}

unsafe extern "C" fn touch(_: *mut c_void, _: u32, _: bool) {}

pub(super) struct Editor {
    _lib: std::mem::ManuallyDrop<libloading::Library>,
    desc: *const UiDescriptor,
    handle: *mut c_void,
    idle: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    control: Box<Controller>,
    _offer: Offer,
    _more: Box<(Resize, PortMap, Subscribe, Touch, DataAccess, [f32; 2], CString)>,
    _options: Box<[Opt]>,
    /// Closed after the editor is gone.
    window: EditorWindow,
    size: (u32, u32),
    /// The control values it was told.
    known: Vec<f32>,
    ticks: u32,
    buf: Vec<u64>,
}

impl Editor {
    #[allow(clippy::too_many_arguments)]
    pub fn open(info: &UiInfo, bundle: &Path, plugin: &str, title: &str, instance: *mut c_void, extension: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>, symbols: Vec<String>, built: (f64, usize)) -> Result<Editor> {
        let lib = std::mem::ManuallyDrop::new(unsafe { libloading::Library::new(&info.binary) }.map_err(|e| anyhow!("loading {}: {e}", info.binary.display()))?);
        let desc = unsafe {
            let f = lib.get::<unsafe extern "C" fn(u32) -> *const UiDescriptor>(b"lv2ui_descriptor\0").map_err(|_| anyhow!("the editor's library isn't one"))?;
            (0..10_000).map(|i| f(i)).take_while(|d| !d.is_null()).find(|d| !(**d).uri.is_null() && CStr::from_ptr((**d).uri).to_bytes() == info.uri.as_bytes()).ok_or_else(|| anyhow!("the editor isn't in its library"))?
        };
        let make = unsafe { (*desc).instantiate }.ok_or_else(|| anyhow!("an incomplete editor"))?;
        let ports = symbols.len();
        let control = Box::new(Controller { symbols, written: Mutex::new(Vec::new()), size: Mutex::new(None) });
        let c = &*control as *const Controller as *mut c_void;
        let window = EditorWindow::new(title, 640, 480)?;
        let more = Box::new((
            Resize { handle: c, f: resize },
            PortMap { handle: c, f: port_index },
            Subscribe { handle: c, on: subscribe, off: subscribe },
            Touch { handle: c, f: touch },
            DataAccess { f: extension },
            [30.0f32, 1.0],
            CString::new(title.replace('\0', "")).unwrap_or_default(),
        ));
        let mut offer = Offer::new(built.0, built.1, None);
        // the plugin's options, and the window's
        let mut options: Vec<Opt> = offer.options.iter().take_while(|o| o.key != 0).map(|o| Opt { ..*o }).collect();
        let opt = |key: &str, kind: u32, size: u32, value: *const c_void| Opt { context: 0, subject: 0, key: map_str(key), size, kind, value };
        options.push(opt(uri!(ui "updateRate"), u().float, 4, &more.5[0] as *const f32 as _));
        options.push(opt(uri!(ui "scaleFactor"), u().float, 4, &more.5[1] as *const f32 as _));
        options.push(opt(uri!(ui "windowTitle"), map_str(uri!(atom "String")), more.6.as_bytes_with_nul().len() as u32, more.6.as_ptr().cast()));
        options.push(Opt { context: 0, subject: 0, key: 0, size: 0, kind: 0, value: std::ptr::null() });
        let options: Box<[Opt]> = options.into();
        offer.list.retain(|f| unsafe { CStr::from_ptr(f.uri) } != cstr!(uri!(opts "options")));
        offer.add(cstr!(uri!(opts "options")), options.as_ptr() as _);
        offer.add(cstr!(uri!(ui "parent")), window.handle());
        offer.add(cstr!(uri!(ui "idleInterface")), std::ptr::null_mut());
        offer.add(cstr!(uri!(ui "resize")), &more.0 as *const Resize as _);
        offer.add(cstr!(uri!(ui "portMap")), &more.1 as *const PortMap as _);
        offer.add(cstr!(uri!(ui "portSubscribe")), &more.2 as *const Subscribe as _);
        offer.add(cstr!(uri!(ui "touch")), &more.3 as *const Touch as _);
        offer.add(c"http://lv2plug.in/ns/ext/instance-access", instance);
        offer.add(c"http://lv2plug.in/ns/ext/data-access", &more.4 as *const DataAccess as _);
        let mut widget = std::ptr::null_mut();
        let (uri, dir) = (CString::new(plugin)?, CString::new(dir_text(info.binary.parent().unwrap_or(bundle)))?);
        let handle = unsafe { make(desc, uri.as_ptr(), dir.as_ptr(), write, c, &mut widget, offer.ptr()) };
        if handle.is_null() {
            return Err(anyhow!("the plugin's editor could not be opened"));
        }
        let idle = unsafe { (*desc).extension_data.and_then(|f| (f(cstr!(uri!(ui "idleInterface")).as_ptr()) as *const Idle).as_ref()).and_then(|i| i.idle) };
        Ok(Editor { _lib: lib, desc, handle, idle, control, _offer: offer, _more: more, _options: options, window, size: (640, 480), known: vec![f32::NAN; ports], ticks: 0, buf: Vec::new() })
    }

    /// What the editor wrote to ports since the last time.
    pub fn written(&mut self) -> Vec<(usize, u32, Vec<u8>)> {
        std::mem::take(&mut *self.control.written.lock())
    }
    pub fn known(&mut self, port: usize, v: f32) {
        self.known[port] = v;
    }
    /// A control port's value, if the editor doesn't know it.
    pub fn tell(&mut self, port: usize, v: f32) {
        if self.known[port].to_bits() != v.to_bits() {
            self.known[port] = v;
            if let Some(f) = unsafe { (*self.desc).port_event } {
                unsafe { f(self.handle, port as u32, 4, 0, &v as *const f32 as _) };
            }
        }
    }
    pub fn atom(&mut self, port: u32, kind: u32, body: &[u8]) {
        let Some(f) = (unsafe { (*self.desc).port_event }) else { return };
        let n = 8 + body.len();
        self.buf.resize(n.div_ceil(8), 0);
        let b: &mut [u8] = bytemuck::cast_slice_mut(&mut self.buf);
        b[..4].copy_from_slice(&(body.len() as u32).to_ne_bytes());
        b[4..8].copy_from_slice(&kind.to_ne_bytes());
        b[8..n].copy_from_slice(body);
        unsafe { f(self.handle, port, n as u32, u().transfer, b.as_ptr().cast()) };
    }
    /// False when it was closed.
    pub fn idle(&mut self) -> bool {
        if let Some(f) = self.idle {
            if unsafe { f(self.handle) } != 0 {
                return false;
            }
        }
        // editors say their size, or just have one
        let mut want = self.control.size.lock().take();
        if want.is_none() && self.ticks % 10 == 0 {
            want = self.window.child_size();
        }
        self.ticks = self.ticks.wrapping_add(1);
        if let Some(s) = want.filter(|s| *s != self.size && s.0 > 1 && s.1 > 1) {
            self.size = s;
            self.window.resize(s.0, s.1);
        }
        !self.window.poll_closed()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        if let Some(f) = unsafe { (*self.desc).cleanup } {
            unsafe { f(self.handle) };
        }
    }
}
