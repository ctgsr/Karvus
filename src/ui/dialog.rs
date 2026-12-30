//! File dialogs that don't block the UI thread. A blocking `rfd::FileDialog` stops the
//! window from drawing until the dialog closes (the app looks frozen, and some compositors
//! flag it as not responding). These run the dialog on rfd's own thread, parented to the
//! Karvus window (so the system dialog opens over it), and are polled once per frame.

use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, WindowHandle};
use std::cell::Cell;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

thread_local! {
    /// The main window's handles, refreshed every frame by `App::logic` (UI thread only).
    static PARENT: Cell<Option<(RawWindowHandle, RawDisplayHandle)>> = const { Cell::new(None) };
}

/// Remember the main window (called each frame with eframe's frame).
pub fn set_parent(frame: &eframe::Frame) {
    let w = frame.window_handle().ok().map(|h| h.as_raw());
    let d = frame.display_handle().ok().map(|h| h.as_raw());
    PARENT.with(|p| p.set(w.zip(d)));
}

/// The main window as an rfd parent.
struct Parent(RawWindowHandle, RawDisplayHandle);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: the handle belongs to the main window, which lives as long as the app.
        Ok(unsafe { WindowHandle::borrow_raw(self.0) })
    }
}

impl HasDisplayHandle for Parent {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: as above, the display outlives every dialog.
        Ok(unsafe { DisplayHandle::borrow_raw(self.1) })
    }
}

/// A new dialog, parented to the main window when its handle is known.
pub fn new() -> rfd::AsyncFileDialog {
    let d = rfd::AsyncFileDialog::new();
    match PARENT.with(|p| p.get()) {
        Some((w, h)) => d.set_parent(&Parent(w, h)),
        None => d,
    }
}

/// A dialog that is open. `poll` it every frame until it gives its answer.
pub struct Pending<T> {
    fut: Pin<Box<dyn Future<Output = T>>>,
}

impl<T> Pending<T> {
    /// `Some(answer)` once the dialog has closed.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<T> {
        let waker = Waker::from(Arc::new(Repaint(ctx.clone())));
        match self.fut.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Ready(v) => Some(v),
            Poll::Pending => None,
        }
    }
}

/// Wakes the UI when the dialog answers.
struct Repaint(egui::Context);

impl Wake for Repaint {
    fn wake(self: Arc<Self>) {
        self.0.request_repaint();
    }
}

/// Pick several files (`None`: cancelled).
pub fn pick_files(d: rfd::AsyncFileDialog) -> Pending<Option<Vec<PathBuf>>> {
    let f = d.pick_files();
    Pending { fut: Box::pin(async move { f.await.map(|v| v.iter().map(|h| h.path().to_path_buf()).collect()) }) }
}

/// Pick one file (`None`: cancelled).
pub fn pick_file(d: rfd::AsyncFileDialog) -> Pending<Option<PathBuf>> {
    let f = d.pick_file();
    Pending { fut: Box::pin(async move { f.await.map(|h| h.path().to_path_buf()) }) }
}

/// Where to save a file (`None`: cancelled).
pub fn save_file(d: rfd::AsyncFileDialog) -> Pending<Option<PathBuf>> {
    let f = d.save_file();
    Pending { fut: Box::pin(async move { f.await.map(|h| h.path().to_path_buf()) }) }
}

/// Pick a folder (`None`: cancelled).
pub fn pick_folder(d: rfd::AsyncFileDialog) -> Pending<Option<PathBuf>> {
    let f = d.pick_folder();
    Pending { fut: Box::pin(async move { f.await.map(|h| h.path().to_path_buf()) }) }
}

/// Poll a dialog kept in `slot`; clears the slot and returns the answer when it closes.
pub fn take<T>(slot: &mut Option<Pending<T>>, ctx: &egui::Context) -> Option<T> {
    let v = slot.as_mut()?.poll(ctx)?;
    *slot = None;
    Some(v)
}
