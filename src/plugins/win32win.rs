//! Minimal Win32 top-level window used as the parent for plugin editors.
//!
//! The window lives on the UI thread, whose message loop (winit's) already dispatches its
//! messages, so there is nothing to pump here: the window procedure only notes a close.

use anyhow::{anyhow, Result};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub struct EditorWindow {
    hwnd: HWND,
    /// Set by the window procedure on WM_CLOSE (boxed: its address is the window's user data).
    closed: Box<AtomicBool>,
}

const STYLE: WINDOW_STYLE = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_CLOSE {
            // the plugin tears its view down first: Karvus destroys the window on close_editor
            let flag = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AtomicBool;
            if !flag.is_null() {
                (*flag).store(true, Ordering::Relaxed);
            }
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn class_name() -> &'static [u16] {
    static CLASS: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    CLASS.get_or_init(|| {
        let name = wide("KarvusPluginEditor");
        unsafe {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: name.as_ptr(),
            };
            RegisterClassW(&wc);
        }
        name
    })
}

/// Outer window size for a client area of `w` × `h`.
fn outer(w: u32, h: u32) -> (i32, i32) {
    let mut r = RECT { left: 0, top: 0, right: w.max(50) as i32, bottom: h.max(50) as i32 };
    unsafe { AdjustWindowRectEx(&mut r, STYLE, 0, 0) };
    (r.right - r.left, r.bottom - r.top)
}

impl EditorWindow {
    pub fn new(title: &str, w: u32, h: u32) -> Result<Self> {
        let closed = Box::new(AtomicBool::new(false));
        let (ow, oh) = outer(w, h);
        let title = wide(title);
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_DLGMODALFRAME,
                class_name().as_ptr(),
                title.as_ptr(),
                STYLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                ow,
                oh,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err(anyhow!("could not create the editor window"));
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*closed as *const AtomicBool as isize);
            ShowWindow(hwnd, SW_SHOWNORMAL);
            Ok(Self { hwnd, closed })
        }
    }

    /// The native handle plugins embed their editor in (an `HWND`).
    pub fn handle(&self) -> *mut c_void {
        self.hwnd as *mut c_void
    }

    pub fn resize(&self, w: u32, h: u32) {
        let (ow, oh) = outer(w, h);
        unsafe { SetWindowPos(self.hwnd, std::ptr::null_mut(), 0, 0, ow, oh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// The size of what was put into the window.
    pub fn child_size(&self) -> Option<(u32, u32)> {
        unsafe {
            let c = GetWindow(self.hwnd, GW_CHILD);
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            (!c.is_null() && GetWindowRect(c, &mut r) != 0).then(|| ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32))
        }
    }

    /// Returns true if the user closed the window.
    pub fn poll_closed(&mut self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

impl Drop for EditorWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        }
    }
}
