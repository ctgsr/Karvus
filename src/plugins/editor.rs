//! The window plugin editors are embedded in: X11 on Linux / BSD, Win32 on Windows.
//! Each `EditorWindow` has `new(title, w, h)`, `handle()` (the native parent: an X11 window
//! id or an `HWND`), `resize` and `poll_closed`.

#[cfg(windows)]
pub use super::win32win::EditorWindow;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
pub use super::x11win::EditorWindow;

/// Dispatch this thread's window messages. Only for loops without a GUI (`--plugin-gui`):
/// in the app, winit's event loop already does it. (Nothing to do for X11.)
pub fn pump_messages() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The CLAP window API of this system.
#[cfg(windows)]
pub const CLAP_API: &std::ffi::CStr = clap_sys::ext::gui::CLAP_WINDOW_API_WIN32;
#[cfg(all(unix, not(target_os = "macos")))]
pub const CLAP_API: &std::ffi::CStr = clap_sys::ext::gui::CLAP_WINDOW_API_X11;
#[cfg(target_os = "macos")]
pub const CLAP_API: &std::ffi::CStr = clap_sys::ext::gui::CLAP_WINDOW_API_COCOA;

/// The VST3 platform type of this system.
#[cfg(windows)]
pub const VST3_PLATFORM: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeHWND;
#[cfg(all(unix, not(target_os = "macos")))]
pub const VST3_PLATFORM: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeX11EmbedWindowID;
#[cfg(target_os = "macos")]
pub const VST3_PLATFORM: vst3::Steinberg::FIDString = vst3::Steinberg::kPlatformTypeNSView;

/// A CLAP window for `win`.
pub fn clap_window(win: &EditorWindow) -> clap_sys::ext::gui::clap_window {
    use clap_sys::ext::gui::{clap_window, clap_window_handle};
    #[cfg(windows)]
    let specific = clap_window_handle { win32: win.handle() };
    #[cfg(all(unix, not(target_os = "macos")))]
    let specific = clap_window_handle { x11: win.handle() as usize as _ };
    #[cfg(target_os = "macos")]
    let specific = clap_window_handle { cocoa: win.handle() };
    clap_window { api: CLAP_API.as_ptr(), specific }
}

/// No native editor windows on macOS yet (and on Android there are no such plugins): opening an
/// editor reports an error.
#[cfg(any(target_os = "macos", target_os = "android"))]
pub struct EditorWindow;

#[cfg(any(target_os = "macos", target_os = "android"))]
impl EditorWindow {
    pub fn new(_title: &str, _w: u32, _h: u32) -> anyhow::Result<Self> {
        Err(anyhow::anyhow!("plugin editors are not supported on this system yet"))
    }
    pub fn handle(&self) -> *mut std::ffi::c_void {
        std::ptr::null_mut()
    }
    pub fn resize(&self, _w: u32, _h: u32) {}
    pub fn child_size(&self) -> Option<(u32, u32)> {
        None
    }
    pub fn poll_closed(&mut self) -> bool {
        true
    }
}
