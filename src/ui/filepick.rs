//! Karvus's own file dialog, for Android: the folders Karvus may use there (its own; all of the
//! phone's once that is allowed), and "From phone…", which opens the system's picker and copies
//! what is chosen into Karvus's folder (or takes the file itself, where that is allowed).
//! `KARVUS_OWN_DIALOGS=1` uses it on other systems too (to look at it).

use super::dialog::{FileDialog, Kind};
use super::theme::*;
#[cfg(target_os = "android")]
use super::HintExt;
use egui::{RichText, Ui, vec2};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::task::Poll;

/// Is it used in place of the system's dialogs?
pub fn used() -> bool {
    cfg!(target_os = "android") || (!cfg!(test) && std::env::var_os("KARVUS_OWN_DIALOGS").is_some())
}

type Answer = Rc<RefCell<Option<Option<Vec<PathBuf>>>>>;

struct Open {
    d: FileDialog,
    kind: Kind,
    dir: PathBuf,
    /// Folders first, then files: name, is it a folder, its size.
    list: Vec<(String, bool, u64)>,
    chosen: Vec<PathBuf>,
    name: String,
    new_folder: Option<String>,
    /// Asked whether this file may be replaced.
    replace: Option<PathBuf>,
    note: String,
    /// A project chosen with the system's picker, which came without the files beside it.
    #[cfg(target_os = "android")]
    alone: Option<Vec<PathBuf>>,
    /// Could all the phone's files be used when this was last drawn?
    #[cfg(target_os = "android")]
    allowed: bool,
    answer: Answer,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// Where the last one was left.
    static LAST: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// The folders everything is in, with their names: on Android Karvus's own, and the phone's
/// storage when Karvus may use it.
pub fn roots() -> Vec<(PathBuf, String)> {
    #[cfg(target_os = "android")]
    {
        let mut v = vec![(crate::platform::home(), "Karvus".to_string())];
        v.extend(crate::android::volumes());
        v
    }
    #[cfg(not(target_os = "android"))]
    vec![(PathBuf::from("/"), "/".into())]
}

/// The root `p` is in: the one nearest to it.
fn root_of<'a>(p: &Path, roots: &'a [(PathBuf, String)]) -> Option<&'a (PathBuf, String)> {
    roots.iter().filter(|r| p.starts_with(&r.0)).max_by_key(|r| r.0.components().count())
}

/// The folder over `dir`, if Karvus may look into it.
pub fn up(dir: &Path) -> Option<PathBuf> {
    dir.parent().filter(|p| root_of(p, &roots()).is_some()).map(Path::to_path_buf)
}

/// Does a project like this one keep its sounds and videos in files beside it?
#[cfg(any(target_os = "android", test))]
fn needs_company(p: &Path) -> bool {
    p.extension().is_some_and(|e| ["karvus", "als", "flp", "json", "veg"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

pub fn ask(d: FileDialog, kind: Kind) -> impl Future<Output = Option<Vec<PathBuf>>> {
    let answer: Answer = Default::default();
    let start = [d.dir.clone(), LAST.with(|l| l.borrow().clone()), Some(crate::platform::home())].into_iter().flatten().find(|p| p.is_dir() && root_of(p, &roots()).is_some()).unwrap_or_else(|| roots().swap_remove(0).0);
    let mut o = Open { name: d.name.clone().unwrap_or_default(), d, kind, dir: start, list: Vec::new(), chosen: Vec::new(), new_folder: None, replace: None, note: String::new(), #[cfg(target_os = "android")] alone: None, #[cfg(target_os = "android")] allowed: crate::android::all_files(), answer: answer.clone() };
    o.read();
    OPEN.with(|l| l.borrow_mut().push(o));
    std::future::poll_fn(move |_| match answer.borrow_mut().take() {
        Some(v) => Poll::Ready(v),
        None => Poll::Pending,
    })
}

/// Does a file with this name pass the filters? (Endings can have two parts: tar.gz.)
fn fits(name: &str, filters: &[(String, Vec<String>)]) -> bool {
    let n = name.to_lowercase();
    filters.is_empty() || filters.iter().flat_map(|f| &f.1).any(|e| e == "*" || n.ends_with(&format!(".{}", e.to_lowercase())))
}

/// A name for a new file or folder, without what could lead out of the folder.
fn plain_name(s: &str) -> Option<String> {
    let s: String = s.trim().chars().filter(|c| !c.is_control() && !"/\\:*?\"<>|".contains(*c)).collect();
    let s = s.trim_start_matches('.').trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn size(b: u64) -> String {
    match b {
        0..1024 => format!("{b} B"),
        1024..1_048_576 => format!("{} KB", b >> 10),
        _ => format!("{:.1} MB", b as f64 / 1_048_576.0),
    }
}

impl Open {
    fn go(&mut self, d: PathBuf) {
        self.dir = d;
        self.chosen.clear();
        self.replace = None;
        self.note.clear();
        #[cfg(target_os = "android")]
        {
            self.alone = None;
        }
        self.read();
    }

    fn read(&mut self) {
        self.list.clear();
        match std::fs::read_dir(&self.dir) {
            Ok(r) => {
                for e in r.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let Ok(m) = std::fs::metadata(e.path()) else { continue };
                    if name.starts_with('.') || crate::platform::is_hidden(&e) || (!m.is_dir() && (self.kind == Kind::Folder || !fits(&name, &self.d.filters))) {
                        continue;
                    }
                    self.list.push((name, m.is_dir(), m.len()));
                }
                self.list.sort_by_cached_key(|(n, d, _)| (!d, n.to_lowercase()));
            }
            Err(e) => self.note = format!("This folder can't be read: {e}"),
        }
    }

    fn done(&self, v: Option<Vec<PathBuf>>) {
        if v.is_some() {
            LAST.with(|l| *l.borrow_mut() = Some(self.dir.clone()));
        }
        *self.answer.borrow_mut() = Some(v);
    }

    /// Saving under the name typed in: asks first when there is such a file.
    fn save(&mut self) {
        let Some(mut n) = plain_name(&self.name) else {
            self.note = "Type a name first".into();
            return;
        };
        if let Some(e) = self.d.filters.first().and_then(|f| f.1.first()).filter(|e| *e != "*") {
            if !fits(&n, &self.d.filters) {
                n = format!("{n}.{e}");
            }
        }
        let p = self.dir.join(n);
        if p.exists() && self.replace.as_ref() != Some(&p) {
            self.replace = Some(p);
        } else {
            self.done(Some(vec![p]));
        }
    }

    fn title(&self) -> String {
        self.d.title.clone().unwrap_or_else(|| match self.kind {
            Kind::File => "Open".into(),
            Kind::Files => "Open files".into(),
            Kind::Folder => "Choose a folder".into(),
            Kind::Save => "Save".into(),
        })
    }

    fn body(&mut self, ui: &mut Ui) {
        ui.label(RichText::new(self.title()).strong().size(ts(15.0)));
        // where we are: a button for each folder on the way
        let roots = roots();
        let mut go = None;
        ui.horizontal_wrapped(|ui| {
            // (the other roots come first)
            let here = root_of(&self.dir, &roots).unwrap_or(&roots[0]);
            for (p, name) in roots.iter().filter(|r| *r != here) {
                if ui.add(egui::Button::new(name)).clicked() {
                    go = Some(p.clone());
                }
            }
            if roots.len() > 1 {
                ui.separator();
            }
            let (root, root_name) = here;
            let mut way: Vec<PathBuf> = self.dir.ancestors().take_while(|p| p.starts_with(root)).map(Path::to_path_buf).collect();
            way.reverse();
            for p in way {
                let name = if p == *root { root_name.clone() } else { p.file_name().unwrap_or_default().to_string_lossy().into_owned() };
                if ui.add(egui::Button::new(name).selected(p == self.dir)).clicked() {
                    go = Some(p);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            #[cfg(target_os = "android")]
            if self.kind != Kind::Save && self.kind != Kind::Folder {
                let busy = crate::android::picking();
                if ui.add_enabled(!busy, egui::Button::new(RichText::new("From phone…").strong())).hint("Choose files anywhere on the phone or in the cloud. Karvus keeps a copy in its Imported folder").clicked() {
                    crate::android::pick(self.kind == Kind::Files);
                }
                if busy {
                    ui.spinner();
                    ui.label("Copying…");
                }
            }
            if matches!(self.kind, Kind::Save | Kind::Folder) && ui.button("New folder…").clicked() {
                self.new_folder = Some(String::new());
            }
        });
        #[cfg(target_os = "android")]
        {
            let may = crate::android::all_files();
            if may != self.allowed {
                // just back from the settings: on to where the phone's files are
                self.allowed = may;
                self.alone = None;
                self.note.clear();
                if may {
                    go = crate::android::volumes().into_iter().next().map(|v| v.0).filter(|_| self.kind != Kind::Save);
                }
            }
            if !may {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(RichText::new("Allow all files…").strong().color(pal::accent())).clicked() {
                        crate::android::ask_all_files();
                    }
                    ui.label(RichText::new("Shows all folders of the phone here. Projects need it to find their sounds and videos.").small().color(pal::text_dim()));
                });
            }
            if let Some(v) = &self.alone {
                ui.label(RichText::new("Only the project itself came over, not the sounds and videos beside it. Allow all files, then choose it again.").color(pal::warn()));
                if ui.button("Open it without them").clicked() {
                    self.done(Some(v.clone()));
                }
            }
        }
        if let Some(n) = &mut self.new_folder {
            let mut make = false;
            let mut close = false;
            ui.horizontal(|ui| {
                let r = ui.add(egui::TextEdit::singleline(n).hint_text("Name of the folder").desired_width(200.0));
                make = ui.button("Make").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                close = ui.button("Cancel").clicked();
            });
            if make {
                if let Some(p) = plain_name(n).map(|n| self.dir.join(n)) {
                    match std::fs::create_dir(&p) {
                        Ok(()) => go = Some(p),
                        Err(e) => self.note = format!("Couldn't make the folder: {e}"),
                    }
                    close = true;
                }
            }
            if close {
                self.new_folder = None;
            }
        }
        ui.separator();
        // room for the lines under the list
        let under = ui.spacing().interact_size.y * if self.kind == Kind::Save { 3.6 } else { 2.4 };
        let h = (ui.available_height() - under).max(60.0);
        let row = ui.spacing().interact_size.y.max(30.0);
        let mut take = false;
        egui::ScrollArea::vertical().max_height(h).min_scrolled_height(h).auto_shrink([false, false]).show_rows(ui, row, self.list.len(), |ui, rows| {
            for (name, folder, len) in &self.list[rows] {
                let p = self.dir.join(name);
                let on = self.chosen.contains(&p);
                let text = if *folder { RichText::new(format!("{name}  ›")).strong() } else { RichText::new(name) };
                let detail = if *folder { String::new() } else { size(*len) };
                let r = ui.add_sized(vec2(ui.available_width(), row - ui.spacing().item_spacing.y), egui::Button::new(text).right_text(RichText::new(detail).small().color(pal::text_dim())).selected(on).truncate());
                if r.clicked() {
                    match self.kind {
                        _ if *folder => go = Some(p),
                        Kind::Save => self.name = name.clone(),
                        Kind::Files if on => self.chosen.retain(|c| *c != p),
                        Kind::Files => self.chosen.push(p),
                        _ => {
                            self.chosen = vec![p];
                            take = true;
                        }
                    }
                }
            }
        });
        if self.list.is_empty() && self.note.is_empty() {
            ui.label(RichText::new("Nothing here yet").color(pal::text_dim()));
        }
        ui.separator();
        if !self.note.is_empty() {
            ui.label(RichText::new(&self.note).color(pal::warn()));
        }
        if self.kind == Kind::Save {
            let before = self.name.clone();
            ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("Name").desired_width(f32::INFINITY));
            if self.name != before {
                self.replace = None;
            }
        }
        ui.horizontal_wrapped(|ui| {
            let mut save = false;
            match self.kind {
                Kind::Save if self.replace.is_some() => {
                    ui.label(RichText::new("There is a file with this name.").color(pal::warn()));
                    save = ui.button(RichText::new("Replace it").strong()).clicked();
                }
                Kind::Save => save = ui.button(RichText::new("Save").strong()).clicked(),
                Kind::Folder => {
                    if ui.button(RichText::new("Use this folder").strong()).clicked() {
                        self.done(Some(vec![self.dir.clone()]));
                    }
                }
                Kind::Files => {
                    let n = self.chosen.len();
                    take = ui.add_enabled(n > 0, egui::Button::new(RichText::new(if n > 1 { format!("Open {n} files") } else { "Open".into() }).strong())).clicked();
                }
                Kind::File => {}
            }
            if save {
                self.save();
            }
            if ui.button("Cancel").clicked() {
                self.done(None);
            }
        });
        if take {
            let v = std::mem::take(&mut self.chosen);
            self.done(Some(v));
        }
        if let Some(p) = go {
            self.go(p);
        }
    }
}

/// Draw the dialog that is open (the newest one), over everything.
pub fn show(ctx: &egui::Context) {
    let Some(mut o) = OPEN.with(|l| l.borrow_mut().pop()) else { return };
    #[cfg(target_os = "android")]
    if let Some(r) = crate::android::picked() {
        match r {
            // (the endings aren't known to the system's picker: whoever asked says what is wrong)
            Ok(v) if !v.is_empty() => {
                if !crate::android::all_files() && v.iter().any(|p| needs_company(p)) {
                    o.alone = Some(v);
                } else {
                    o.done(Some(v));
                }
            }
            Ok(_) => {}
            Err(e) => o.note = e,
        }
    }
    let room = ctx.content_rect().size();
    let m = egui::Modal::new(egui::Id::NULL.with("file picker")).show(ctx, |ui| {
        ui.set_width((room.x - 40.0).clamp(200.0, 620.0));
        ui.set_height((room.y - 40.0).clamp(160.0, 720.0));
        o.body(ui);
    });
    if m.should_close() {
        o.done(None);
    }
    if o.answer.borrow().is_none() {
        OPEN.with(|l| l.borrow_mut().push(o));
    } else {
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_in_the_folder() {
        assert_eq!(plain_name(" ../../a/b.wav ").as_deref(), Some("ab.wav"));
        assert_eq!(plain_name("..").as_deref(), None);
        assert_eq!(plain_name("My song 2").as_deref(), Some("My song 2"));
        let f = vec![("Any".to_string(), vec!["karvus".to_string(), "tar.gz".to_string()])];
        assert!(fits("A.KARVUS", &f) && fits("a.tar.gz", &f) && !fits("a.gz", &f) && fits("a.gz", &[]));
    }

    #[test]
    fn folders_have_their_roots() {
        let r = |p: &str, n: &str| (PathBuf::from(p), n.to_string());
        // (Karvus's folder is inside the phone's)
        let all = [r("/storage/emulated/0/Documents/Karvus", "Karvus"), r("/storage/emulated/0", "Phone"), r("/storage/12AB-34CD", "SD card")];
        let of = |p: &str| root_of(Path::new(p), &all).map(|r| r.1.as_str());
        assert_eq!(of("/storage/emulated/0/Documents/Karvus/Imported"), Some("Karvus"));
        assert_eq!(of("/storage/emulated/0/Documents"), Some("Phone"));
        assert_eq!(of("/storage/12AB-34CD/x"), Some("SD card"));
        assert_eq!(of("/storage/emulated"), None);
        assert!(needs_company(Path::new("a/project.json")) && needs_company(Path::new("B.ALS")) && !needs_company(Path::new("a.wav")) && !needs_company(Path::new("a.zip")));
    }

    /// Clicks a file, saves over one after the question, picks a folder.
    #[test]
    fn choosing_by_hand() {
        let d = std::env::temp_dir().join(format!("karvus_filepick_{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("one.wav"), b"x").unwrap();
        std::fs::write(d.join("two.txt"), b"x").unwrap();
        let ctx = egui::Context::default();
        let frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(380.0, 700.0))), events, ..Default::default() };
            let mut spots = Vec::new();
            let out = ctx.run_ui(input, |ui| show(ui.ctx()));
            fn texts(s: &egui::Shape, v: &mut Vec<(String, egui::Pos2)>) {
                match s {
                    egui::Shape::Text(t) => v.push((t.galley.job.text.clone(), t.visual_bounding_rect().center())),
                    egui::Shape::Vec(l) => l.iter().for_each(|s| texts(s, v)),
                    _ => {}
                }
            }
            out.shapes.iter().for_each(|s| texts(&s.shape, &mut spots));
            spots
        };
        let click = |label: &str| {
            frame(vec![]);
            let at = frame(vec![]).into_iter().rfind(|t| t.0 == label).unwrap_or_else(|| panic!("no {label}")).1;
            let b = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            frame(vec![egui::Event::PointerMoved(at), b(true)]);
            frame(vec![b(false)]);
        };
        let opened = |kind| {
            let f = ask(FileDialog::new().add_filter("WAV", &["wav"]).set_directory(&d).set_file_name("one"), kind);
            let mut f = Box::pin(f);
            move || match f.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
                Poll::Ready(v) => Some(v),
                Poll::Pending => None,
            }
        };
        let mut a = opened(Kind::File);
        assert!(frame(vec![]).iter().all(|t| t.0 != "two.txt"));
        assert!(a().is_none());
        click("one.wav");
        assert_eq!(a(), Some(Some(vec![d.join("one.wav")])));
        let mut a = opened(Kind::Save);
        click("Save");
        assert!(a().is_none(), "asks first");
        click("Replace it");
        assert_eq!(a(), Some(Some(vec![d.join("one.wav")])));
        let mut a = opened(Kind::Folder);
        click("sub  ›");
        click("Use this folder");
        assert_eq!(a(), Some(Some(vec![d.join("sub")])));
        let mut a = opened(Kind::Files);
        click("Cancel");
        assert_eq!(a(), Some(None));
        let _ = std::fs::remove_dir_all(&d);
    }
}
