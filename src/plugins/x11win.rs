//! Minimal X11 top-level window used as the parent for plugin editors.

use anyhow::{anyhow, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, PropMode, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub struct EditorWindow {
    conn: RustConnection,
    pub window: u32,
    wm_delete: u32,
    closed: bool,
}

/// Xlib's default error handler exits the process. Plugins talk to X through Xlib, so a
/// single bad request from a plugin GUI would kill the editor. Install a logging handler.
fn install_xlib_error_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        type Handler = unsafe extern "C" fn(*mut std::ffi::c_void, *mut XErrorEvent) -> i32;
        #[repr(C)]
        struct XErrorEvent {
            type_: i32,
            display: *mut std::ffi::c_void,
            resourceid: u64,
            serial: u64,
            error_code: u8,
            request_code: u8,
            minor_code: u8,
        }
        unsafe extern "C" fn handler(_d: *mut std::ffi::c_void, e: *mut XErrorEvent) -> i32 {
            let e = unsafe { &*e };
            crate::log::say!("x11", "ignored X error {} (request {}) on resource {:#x}", e.error_code, e.request_code, e.resourceid);
            0
        }
        if let Ok(lib) = libloading::Library::new("libX11.so.6") {
            if let Ok(set) = lib.get::<unsafe extern "C" fn(Option<Handler>) -> Option<Handler>>(b"XSetErrorHandler\0") {
                set(Some(handler));
            }
            std::mem::forget(lib);
        }
    });
}

impl EditorWindow {
    pub fn new(title: &str, w: u32, h: u32) -> Result<Self> {
        install_xlib_error_handler();
        let (conn, screen_num) = x11rb::connect(None).map_err(|e| anyhow!("X11 connect failed: {e}"))?;
        let screen = &conn.setup().roots[screen_num];
        let window = conn.generate_id()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            screen.root,
            100,
            100,
            w.max(50) as u16,
            h.max(50) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new()
                .background_pixel(screen.black_pixel)
                .event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;
        let protocols = conn.intern_atom(false, b"WM_PROTOCOLS")?.reply()?.atom;
        let wm_delete = conn.intern_atom(false, b"WM_DELETE_WINDOW")?.reply()?.atom;
        let net_name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
        let utf8 = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
        conn.change_property32(PropMode::REPLACE, window, protocols, AtomEnum::ATOM, &[wm_delete])?;
        conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes())?;
        conn.change_property8(PropMode::REPLACE, window, net_name, utf8, title.as_bytes())?;
        conn.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"karvus-plugin\0Karvus\0")?;
        // Floating dialog with a fixed size: tiling WMs (niri, sway, i3...) then show the
        // editor at its natural size instead of stretching it.
        let wtype = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE")?.reply()?.atom;
        let dialog = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE_DIALOG")?.reply()?.atom;
        conn.change_property32(PropMode::REPLACE, window, wtype, AtomEnum::ATOM, &[dialog])?;
        set_size_hints(&conn, window, w.max(50), h.max(50));
        conn.map_window(window)?;
        conn.flush()?;
        Ok(Self { conn, window, wm_delete, closed: false })
    }

    /// The native handle plugins embed their editor in (the X11 window id).
    pub fn handle(&self) -> *mut std::ffi::c_void {
        self.window as usize as *mut std::ffi::c_void
    }

    pub fn resize(&self, w: u32, h: u32) {
        set_size_hints(&self.conn, self.window, w.max(50), h.max(50));
        let _ = self.conn.configure_window(self.window, &ConfigureWindowAux::new().width(w.max(50)).height(h.max(50)));
        let _ = self.conn.flush();
    }

    /// The size of what was put into the window.
    pub fn child_size(&self) -> Option<(u32, u32)> {
        let kids = self.conn.query_tree(self.window).ok()?.reply().ok()?.children;
        let g = self.conn.get_geometry(*kids.last()?).ok()?.reply().ok()?;
        Some((g.width as u32, g.height as u32))
    }

    /// Process pending events. Returns true if the user closed the window.
    pub fn poll_closed(&mut self) -> bool {
        while let Ok(Some(ev)) = self.conn.poll_for_event() {
            if let Event::ClientMessage(m) = ev {
                if m.data.as_data32()[0] == self.wm_delete {
                    self.closed = true;
                }
            }
        }
        self.closed
    }
}

fn set_size_hints(conn: &RustConnection, window: u32, w: u32, h: u32) {
    // WM_SIZE_HINTS: flags = PSize | PMinSize | PMaxSize
    let mut hints = [0u32; 18];
    hints[0] = 8 | 16 | 32;
    hints[3] = w;
    hints[4] = h;
    hints[5] = w;
    hints[6] = h;
    hints[7] = w;
    hints[8] = h;
    let _ = conn.change_property32(PropMode::REPLACE, window, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS, &hints);
}

impl Drop for EditorWindow {
    fn drop(&mut self) {
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}
