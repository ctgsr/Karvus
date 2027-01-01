//! File dialogs that don't block the UI thread. A blocking `rfd::FileDialog` stops the
//! window from drawing until the dialog closes (the app looks frozen, and some compositors
//! flag it as not responding). These run the dialog on rfd's own thread, parented to the
//! Karvus window (so the system dialog opens over it), and are polled once per frame.
//! On Android, where a dialog that blocks would lock the app up, they are Karvus's own
//! (filepick.rs).

#[cfg(not(target_os = "android"))]
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, WindowHandle};
use std::cell::RefCell;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

#[cfg(not(target_os = "android"))]
pub use parent::set_parent;
#[cfg(not(target_os = "android"))]
use parent::{Parent, PARENT};

#[cfg(not(target_os = "android"))]
mod parent {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// The main window's handles, refreshed every frame by `App::logic` (UI thread only).
        pub static PARENT: Cell<Option<(RawWindowHandle, RawDisplayHandle)>> = const { Cell::new(None) };
    }

    /// Remember the main window (called each frame with eframe's frame).
    pub fn set_parent(frame: &eframe::Frame) {
        let w = frame.window_handle().ok().map(|h| h.as_raw());
        let d = frame.display_handle().ok().map(|h| h.as_raw());
        PARENT.with(|p| p.set(w.zip(d)));
    }

    /// The main window as an rfd parent.
    pub struct Parent(pub RawWindowHandle, pub RawDisplayHandle);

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
}

/// What a dialog asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    File,
    Files,
    Folder,
    Save,
}

/// A dialog before it opens: what it is called, shows and starts with. Every one of the
/// methods that open it returns at once; the answer comes in a later frame.
#[derive(Clone, Default)]
pub struct FileDialog {
    pub filters: Vec<(String, Vec<String>)>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub dir: Option<PathBuf>,
}

type Then = Box<dyn FnOnce(&mut crate::app::App, Vec<PathBuf>)>;

/// Who gets the answer.
enum To {
    /// `at` with this id, when it is drawn again.
    Place(egui::Id),
    Then(Then),
}

/// An answer waits this long for its button to be drawn again (its panel may be closed by now).
const KEPT: std::time::Duration = std::time::Duration::from_secs(5);

thread_local! {
    static ASKED: RefCell<Vec<(To, Pending<Option<Vec<PathBuf>>>)>> = const { RefCell::new(Vec::new()) };
    static ANSWERS: RefCell<Vec<(egui::Id, Vec<PathBuf>, std::time::Instant)>> = const { RefCell::new(Vec::new()) };
}

impl FileDialog {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn add_filter(mut self, name: impl Into<String>, ext: &[impl ToString]) -> Self {
        self.filters.push((name.into(), ext.iter().map(|e| e.to_string()).collect()));
        self
    }
    pub fn set_title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self
    }
    /// The name a file to save starts with.
    pub fn set_file_name(mut self, n: impl Into<String>) -> Self {
        self.name = Some(n.into());
        self
    }
    pub fn set_directory(mut self, d: impl AsRef<Path>) -> Self {
        self.dir = Some(d.as_ref().to_path_buf());
        self
    }

    /// Open it. Nothing chosen: `None`.
    pub fn open(self, kind: Kind) -> Pending<Option<Vec<PathBuf>>> {
        if super::filepick::used() {
            return Pending { fut: Box::pin(super::filepick::ask(self, kind)) };
        }
        #[cfg(target_os = "android")]
        unreachable!("Android has only Karvus's own");
        #[cfg(not(target_os = "android"))]
        {
            let mut d = rfd::AsyncFileDialog::new();
            // over the main window, when its handle is known
            if let Some((w, h)) = PARENT.with(|p| p.get()) {
                d = d.set_parent(&Parent(w, h));
            }
            for (n, e) in &self.filters {
                d = d.add_filter(n, e);
            }
            if let Some(t) = self.title {
                d = d.set_title(t);
            }
            if let Some(n) = self.name {
                d = d.set_file_name(n);
            }
            if let Some(p) = self.dir {
                d = d.set_directory(p);
            }
            let path = |h: rfd::FileHandle| h.path().to_path_buf();
            match kind {
                Kind::File => Pending { fut: Box::pin({ let f = d.pick_file(); async move { f.await.map(|h| vec![path(h)]) } }) },
                Kind::Files => Pending { fut: Box::pin({ let f = d.pick_files(); async move { f.await.map(|v| v.into_iter().map(path).collect()) } }) },
                Kind::Folder => Pending { fut: Box::pin({ let f = d.pick_folder(); async move { f.await.map(|h| vec![path(h)]) } }) },
                Kind::Save => Pending { fut: Box::pin({ let f = d.save_file(); async move { f.await.map(|h| vec![path(h)]) } }) },
            }
        }
    }

    /// Open it and call `f` with the answer (empty: cancelled). For menus, which are gone by then,
    /// and whatever has the whole app at hand.
    pub fn ask(self, kind: Kind, f: impl FnOnce(&mut crate::app::App, Vec<PathBuf>) + 'static) {
        let p = self.open(kind);
        ASKED.with(|a| a.borrow_mut().push((To::Then(Box::new(f)), p)));
    }
    /// `ask` for one path; cancelled, nothing happens.
    fn one(self, kind: Kind, f: impl FnOnce(&mut crate::app::App, PathBuf) + 'static) {
        self.ask(kind, move |app, v| {
            if let Some(p) = v.into_iter().next() {
                f(app, p);
            }
        });
    }
    pub fn file_then(self, f: impl FnOnce(&mut crate::app::App, PathBuf) + 'static) {
        self.one(Kind::File, f);
    }
    pub fn folder_then(self, f: impl FnOnce(&mut crate::app::App, PathBuf) + 'static) {
        self.one(Kind::Folder, f);
    }
    pub fn save_then(self, f: impl FnOnce(&mut crate::app::App, PathBuf) + 'static) {
        self.one(Kind::Save, f);
    }
    pub fn files_then(self, f: impl FnOnce(&mut crate::app::App, Vec<PathBuf>) + 'static) {
        self.ask(Kind::Files, move |app, v| {
            if !v.is_empty() {
                f(app, v);
            }
        });
    }

    /// For a button of a panel: opens when `ask` (it was clicked), and gives the answer to the
    /// same line of code in the same part of the panel, so call it every frame. Not in menus:
    /// they close, and nobody would take the answer.
    #[track_caller]
    fn at(self, ui: &egui::Ui, ask: bool, kind: Kind) -> Option<Vec<PathBuf>> {
        let l = std::panic::Location::caller();
        let id = egui::Id::NULL.with(("file dialog", l.file(), l.line(), l.column(), ui.scope_id()));
        if ask {
            let p = self.open(kind);
            ASKED.with(|a| a.borrow_mut().push((To::Place(id), p)));
            ui.ctx().request_repaint();
        }
        ANSWERS.with(|a| {
            let mut a = a.borrow_mut();
            let i = a.iter().position(|x| x.0 == id)?;
            Some(a.remove(i).1)
        })
    }
    #[track_caller]
    pub fn file_at(self, ui: &egui::Ui, ask: bool) -> Option<PathBuf> {
        self.at(ui, ask, Kind::File)?.into_iter().next()
    }
    #[track_caller]
    pub fn folder_at(self, ui: &egui::Ui, ask: bool) -> Option<PathBuf> {
        self.at(ui, ask, Kind::Folder)?.into_iter().next()
    }
    #[track_caller]
    pub fn save_at(self, ui: &egui::Ui, ask: bool) -> Option<PathBuf> {
        self.at(ui, ask, Kind::Save)?.into_iter().next()
    }
}

impl FileDialog {
    /// For a menu, with the answer taken elsewhere: `answer` with the same key.
    pub fn ask_for(self, key: &'static str) {
        let p = self.open(Kind::File);
        ASKED.with(|a| a.borrow_mut().push((To::Place(egui::Id::NULL.with(key)), p)));
    }
}

/// The file `ask_for(key)` asked for, once.
pub fn answer(key: &'static str) -> Option<PathBuf> {
    let id = egui::Id::NULL.with(key);
    ANSWERS.with(|a| {
        let mut a = a.borrow_mut();
        let i = a.iter().position(|x| x.0 == id)?;
        a.remove(i).1.into_iter().next()
    })
}

/// Give out the answers of dialogs that have closed (every frame, before anything is drawn).
pub fn tick(app: &mut crate::app::App, ctx: &egui::Context) {
    for (f, v) in settle(ctx) {
        // (what it does counts as a change of the project)
        app.daw.commit_pending = true;
        f(app, v);
    }
}

/// Lay the answers out for the buttons they belong to; the others come back with who wants them.
fn settle(ctx: &egui::Context) -> Vec<(Then, Vec<PathBuf>)> {
    let mut done = Vec::new();
    ASKED.with(|a| {
        let mut a = a.borrow_mut();
        let mut i = 0;
        while i < a.len() {
            match a[i].1.poll(ctx) {
                Some(v) => done.push((a.remove(i).0, v.unwrap_or_default())),
                None => i += 1,
            }
        }
    });
    if !done.is_empty() {
        ctx.request_repaint();
    }
    ANSWERS.with(|a| {
        let mut a = a.borrow_mut();
        a.retain(|x| x.2.elapsed() < KEPT);
        let mut then = Vec::new();
        for (to, v) in done {
            match to {
                To::Place(id) if !v.is_empty() => a.push((id, v, std::time::Instant::now())),
                To::Place(_) => {}
                To::Then(f) => then.push((f, v)),
            }
        }
        then
    })
}

pub fn new() -> FileDialog {
    FileDialog::new()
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

fn first(p: Pending<Option<Vec<PathBuf>>>) -> Pending<Option<PathBuf>> {
    Pending { fut: Box::pin(async move { p.fut.await.and_then(|v| v.into_iter().next()) }) }
}

/// Pick several files (`None`: cancelled).
pub fn pick_files(d: FileDialog) -> Pending<Option<Vec<PathBuf>>> {
    d.open(Kind::Files)
}

/// Pick one file (`None`: cancelled).
pub fn pick_file(d: FileDialog) -> Pending<Option<PathBuf>> {
    first(d.open(Kind::File))
}

/// Where to save a file (`None`: cancelled).
pub fn save_file(d: FileDialog) -> Pending<Option<PathBuf>> {
    first(d.open(Kind::Save))
}

/// Pick a folder (`None`: cancelled).
pub fn pick_folder(d: FileDialog) -> Pending<Option<PathBuf>> {
    first(d.open(Kind::Folder))
}

/// Poll a dialog kept in `slot`; clears the slot and returns the answer when it closes.
pub fn take<T>(slot: &mut Option<Pending<T>>, ctx: &egui::Context) -> Option<T> {
    let v = slot.as_mut()?.poll(ctx)?;
    *slot = None;
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two rows with the same button: the answer goes to the one that asked, once.
    #[test]
    fn answers_find_their_button() {
        let ctx = egui::Context::default();
        let frame = |ask: Option<usize>| {
            let mut got = Vec::new();
            let _ = ctx.run_ui(Default::default(), |ui| {
                for row in 0..2 {
                    ui.push_id(row, |ui| {
                        // (as `at` does it, with the answer there already)
                        let l = std::panic::Location::caller();
                        let id = egui::Id::NULL.with(("file dialog", l.file(), l.line(), l.column(), ui.scope_id()));
                        if ask == Some(row) {
                            let p = Pending { fut: Box::pin(std::future::ready(Some(vec![PathBuf::from("a.wav")]))) };
                            ASKED.with(|a| a.borrow_mut().push((To::Place(id), p)));
                        }
                        let i = ANSWERS.with(|a| a.borrow().iter().position(|x| x.0 == id));
                        if let Some(i) = i {
                            got.push((row, ANSWERS.with(|a| a.borrow_mut().remove(i).1)));
                        }
                    });
                }
            });
            got
        };
        assert!(frame(Some(1)).is_empty());
        assert!(settle(&ctx).is_empty());
        assert_eq!(frame(None), vec![(1, vec![PathBuf::from("a.wav")])]);
        assert!(frame(None).is_empty());
    }
}
