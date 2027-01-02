//! The Files tab of the right-hand browser: folders, samples, videos, pictures and projects
//! on disk, with places (saved folders), back / up / home, sorting, a type filter and
//! right-click menus on every entry and on the empty space below them.

use super::{bin, is_audio, is_project, replace_project, Pending};
use crate::app::App;
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use egui::{RichText, Ui};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Sort {
    #[default]
    Name,
    Newest,
    Largest,
}

/// Which files show (folders always do).
#[derive(Clone, Copy, PartialEq, Default)]
pub enum Kind {
    #[default]
    All,
    Audio,
    Video,
    Pictures,
    Projects,
    SoundFonts,
}

impl Kind {
    const ALL: [(Kind, &'static str); 6] = [(Kind::All, "All"), (Kind::Audio, "Audio"), (Kind::Video, "Video"), (Kind::Pictures, "Pictures"), (Kind::Projects, "Projects"), (Kind::SoundFonts, "SoundFonts")];
    fn takes(self, p: &Path) -> bool {
        let video = crate::video::is_video(p);
        match self {
            Kind::All => true,
            Kind::Audio => is_audio(p) && !video,
            Kind::Video => video,
            Kind::Pictures => crate::video::is_image(p),
            Kind::Projects => is_project(p),
            Kind::SoundFonts => crate::soundfont::is_soundfont(p),
        }
    }
}

pub struct FilesUi {
    pub dir: PathBuf,
    pub filter: String,
    /// The listed folder and whether hidden files were in it.
    cache: Option<(PathBuf, bool, Vec<Entry>)>,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    sort: Sort,
    kind: Kind,
    hidden: bool,
    /// The entry last clicked (highlighted).
    selected: Option<PathBuf>,
    /// The entry being renamed and the new name.
    rename: Option<(PathBuf, String)>,
    /// A new folder's name, while it is being typed.
    new_folder: Option<String>,
    /// The folder last saved to the settings (saved again when it changes).
    remembered: PathBuf,
    /// On a phone: the filter's row is open.
    find: bool,
    /// Files from elsewhere on the phone are on their way (Android).
    #[cfg(target_os = "android")]
    adding: bool,
}

impl FilesUi {
    /// Starts in the folder used last, else the home folder.
    pub fn new() -> Self {
        let home = Some(crate::platform::home()).filter(|h| h.is_dir()).unwrap_or_else(|| PathBuf::from("/"));
        let dir = crate::settings::get().browser_dir.filter(|d| d.is_dir()).unwrap_or(home);
        Self { remembered: dir.clone(), dir, filter: String::new(), cache: None, back: Vec::new(), forward: Vec::new(), sort: Sort::Name, kind: Kind::All, hidden: false, selected: None, rename: None, new_folder: None, find: false, #[cfg(target_os = "android")] adding: false }
    }

    /// Go to `dir`, keeping the way back.
    pub fn go(&mut self, dir: PathBuf) {
        if dir != self.dir && dir.is_dir() {
            self.back.push(std::mem::replace(&mut self.dir, dir));
            self.back.truncate(64);
            self.forward.clear();
            self.rename = None;
            self.new_folder = None;
        }
    }

    pub fn refresh(&mut self) {
        self.cache = None;
    }

    fn entries(&mut self) -> Vec<Entry> {
        if self.cache.as_ref().map(|(p, h, _)| p != &self.dir || *h != self.hidden).unwrap_or(true) {
            let mut entries: Vec<Entry> = std::fs::read_dir(&self.dir)
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| {
                            let p = e.path();
                            let name = e.file_name().to_string_lossy().to_string();
                            if !self.hidden && (name.starts_with('.') || crate::platform::is_hidden(&e)) {
                                return None;
                            }
                            let dir = p.is_dir();
                            if !(dir || crate::soundfont::is_soundfont(&p) || is_audio(&p) || is_project(&p) || crate::video::is_image(&p)) {
                                return None;
                            }
                            let meta = e.metadata().ok();
                            Some(Entry { name, dir, size: meta.as_ref().map(|m| m.len()).unwrap_or(0), modified: meta.and_then(|m| m.modified().ok()), path: p })
                        })
                        .collect()
                })
                .unwrap_or_default();
            entries.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            self.cache = Some((self.dir.clone(), self.hidden, entries));
        }
        let mut list = self.cache.as_ref().map(|(_, _, e)| e.clone()).unwrap_or_default();
        match self.sort {
            Sort::Name => {}
            Sort::Newest => list.sort_by(|a, b| b.dir.cmp(&a.dir).then(b.modified.cmp(&a.modified))),
            Sort::Largest => list.sort_by(|a, b| b.dir.cmp(&a.dir).then(b.size.cmp(&a.size))),
        }
        let f = self.filter.to_lowercase();
        list.retain(|e| (f.is_empty() || e.name.to_lowercase().contains(&f)) && (e.dir || self.kind.takes(&e.path)));
        list
    }
}

impl Default for FilesUi {
    fn default() -> Self {
        Self::new()
    }
}

/// What a click or a menu asked for; done after drawing.
enum Act {
    Go(PathBuf),
    /// A click on a sound: into the preview panel, and played if that is on.
    Select(PathBuf),
    Preview(PathBuf),
    OpenProject(PathBuf),
    AddTracks(PathBuf),
    /// Into a track's rack (None: a new track).
    SoundFont(PathBuf, Option<u64>),
    /// An audio clip at the playhead: on this track (None: the selected one, else a new track).
    ToTrack(PathBuf, Option<u64>),
    /// Into a sampler: track, slot, sub-sampler (0 = the main one).
    ToSampler(PathBuf, u64, u64, usize),
    /// Into a new sub-sampler of (track, slot).
    NewSub(PathBuf, u64, u64),
    /// A new sampler track playing it.
    NewSamplerTrack(PathBuf),
    ToEditor(PathBuf),
    ToBin(PathBuf),
    /// A picture: a clip of the video at the playhead.
    ToVideo(PathBuf),
    Mark(PathBuf),
    /// With the people in the multiplayer session.
    Share(PathBuf),
    Find(PathBuf),
    Reveal(PathBuf),
    CopyPath(PathBuf),
    Place(PathBuf, bool),
    Rename(PathBuf, String),
    NewFolder(String),
}

/// Where a sound goes from a sampler menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SamplerTo {
    /// (track, slot, sub-sampler; 0 = the main one)
    Into(u64, u64, usize),
    NewSub(u64, u64),
    NewTrack,
}

/// The entries of a "load into a sampler" menu: the selected one first, then a new track, then all.
pub fn sampler_menu(ui: &mut Ui, spots: &[SamplerSpot], selected: Option<(u64, u64, usize)>) -> Option<SamplerTo> {
    let mut to = None;
    let sel = selected.and_then(|(t, slot, sub)| Some((spots.iter().find(|s| s.track == t && s.slot == slot)?, sub)));
    if let Some((s, sub)) = sel {
        if let Some(name) = sub.checked_sub(1).and_then(|i| s.subs.get(i)) {
            if ui.button(format!("Selected: {name}")).hint(&s.label).clicked() {
                to = Some(SamplerTo::Into(s.track, s.slot, sub));
            }
        }
        if ui.button(format!("Selected: {}", s.label)).hint("Its main sample").clicked() {
            to = Some(SamplerTo::Into(s.track, s.slot, 0));
        }
        if s.subs.len() < crate::daw::sampler::MAX_SUBS && ui.button("New sub-sampler in it").hint("Notes pick a sub-sampler to play a different sample").clicked() {
            to = Some(SamplerTo::NewSub(s.track, s.slot));
        }
        ui.separator();
    }
    if ui.button("New sampler track").hint("A new instrument track with this as its sample").clicked() {
        to = Some(SamplerTo::NewTrack);
    }
    if !spots.is_empty() {
        ui.separator();
    }
    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
        for s in spots {
            ui.scope_builder(egui::UiBuilder::new().id_salt((s.track, s.slot)), |ui| {
                ui.menu_button(&s.label, |ui| {
                    if ui.button("Main sample").clicked() {
                        to = Some(SamplerTo::Into(s.track, s.slot, 0));
                    }
                    for (k, name) in s.subs.iter().enumerate() {
                        if ui.button(name).clicked() {
                            to = Some(SamplerTo::Into(s.track, s.slot, k + 1));
                        }
                    }
                    if s.subs.len() < crate::daw::sampler::MAX_SUBS && ui.button("New sub-sampler").hint("Notes pick a sub-sampler to play a different sample").clicked() {
                        to = Some(SamplerTo::NewSub(s.track, s.slot));
                    }
                });
            });
        }
    });
    to
}

/// A sampler the menu can load into.
pub struct SamplerSpot {
    track: u64,
    slot: u64,
    pub label: String,
    /// The sub-samplers' names, 1 onwards.
    subs: Vec<String>,
}

pub fn sampler_spots(d: &crate::daw::DawState) -> Vec<SamplerSpot> {
    let mut v = Vec::new();
    for t in &d.project.tracks {
        let n = t.instruments.iter().filter(|s| s.sampler().is_some()).count();
        for (i, sl) in t.instruments.iter().filter(|s| s.sampler().is_some()).enumerate() {
            let s = sl.sampler().unwrap();
            let what = if s.sample_name.is_empty() { "empty".to_string() } else { s.sample_name.clone() };
            let label = if n > 1 { format!("{} · sampler {} ({what})", t.name, i + 1) } else { format!("{} ({what})", t.name) };
            let subs = s.subs.iter().enumerate().map(|(k, u)| if u.s.sample_name.is_empty() { format!("Sub-sampler {} (empty)", k + 1) } else { format!("Sub-sampler {} ({})", k + 1, u.s.sample_name) }).collect();
            v.push(SamplerSpot { track: t.id, slot: sl.id, label, subs });
        }
    }
    v
}

fn size_text(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.0} KB", n as f64 / 1024.0),
        1_048_576..=1_073_741_823 => format!("{:.1} MB", n as f64 / 1_048_576.0),
        _ => format!("{:.1} GB", n as f64 / 1_073_741_824.0),
    }
}

/// The selected track's selected (else first) sampler, and its open sub-sampler (0: the main one).
pub fn selected_sampler(d: &crate::daw::DawState) -> Option<(u64, u64, usize)> {
    let t = d.project.track(d.selected_track?)?;
    let is = |s: &&crate::daw::project::InstSlot| s.sampler().is_some();
    let s = t.instruments.iter().filter(is).find(|s| Some(s.id) == t.sel_inst).or_else(|| t.instruments.iter().find(is))?;
    let x = s.sampler()?;
    Some((t.id, s.id, x.sel_sub.min(x.subs.len())))
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let selected = selected_sampler(&app.daw);
    let track = app.daw.selected_track.and_then(|t| app.daw.project.track(t)).map(|t| t.name.clone());
    let can_share = super::multiplayer::can_share(&app.daw);
    let inst = app.daw.selected_track.and_then(|t| app.daw.project.track(t)).filter(|t| t.kind == crate::daw::project::TrackKind::Instrument).map(|t| (t.id, t.name.clone()));
    let samplers = sampler_spots(&app.daw);
    let audio_tracks: Vec<(u64, String)> = app.daw.project.tracks.iter().filter(|t| t.kind == crate::daw::project::TrackKind::Audio).map(|t| (t.id, t.name.clone())).collect();
    let places = app.prefs.browser_places.clone();
    let mut act: Option<Act> = None;
    let f = &mut app.daw.files;

    // a phone has no room for more than one row over the list
    let phone = crate::ui::phone::on();
    #[cfg(target_os = "android")]
    if f.adding && !crate::android::picking() {
        f.adding = false;
        match crate::android::picked() {
            Some(Ok(v)) if !v.is_empty() => {
                if let Some(d) = v[0].parent() {
                    act = Some(Act::Go(d.to_path_buf()));
                }
                f.cache = None;
                f.selected = v.first().cloned();
            }
            Some(Err(e)) => app.daw.status = Some(format!("Not added: {e}")),
            _ => {}
        }
    }

    // ---- navigation
    ui.horizontal(|ui| {
        if phone {
            let up = crate::ui::filepick::up(&f.dir);
            if ui.add_enabled(up.is_some(), egui::Button::new("Up")).clicked() {
                act = up.map(Act::Go);
            }
            #[cfg(target_os = "android")]
            if ui.add_enabled(!f.adding, egui::Button::new(if f.adding { "Adding…" } else { "+ Add" })).hint("Get sounds, videos and pictures from anywhere on the phone. Karvus keeps a copy in its Imported folder, or goes to the file itself where it may").clicked() {
                f.adding = true;
                crate::android::pick(true);
            }
            if ui.add(egui::Button::new("Find").selected(f.find || !f.filter.is_empty())).clicked() {
                f.find = !(f.find || !f.filter.is_empty());
                if !f.find {
                    f.filter.clear();
                }
            }
        } else if ui.add_enabled(!f.back.is_empty(), egui::Button::new("Back").small()).hint("The folder before").clicked() {
            if let Some(p) = f.back.pop() {
                f.forward.push(std::mem::replace(&mut f.dir, p));
            }
        }
        if !phone && ui.add_enabled(!f.forward.is_empty(), egui::Button::new("Fwd").small()).hint("Forward again").clicked() {
            if let Some(p) = f.forward.pop() {
                f.back.push(std::mem::replace(&mut f.dir, p));
            }
        }
        if !phone && ui.add_enabled(f.dir.parent().is_some(), egui::Button::new("Up").small()).hint("The folder this one is in").clicked() {
            if let Some(p) = f.dir.parent() {
                act = Some(Act::Go(p.to_path_buf()));
            }
        }
        if !phone && ui.small_button("Home").clicked() {
            act = Some(Act::Go(crate::platform::home()));
        }
        ui.menu_button(if phone { RichText::new("Places") } else { RichText::new("Places").small() }, |ui| {
            if phone && !cfg!(target_os = "android") && ui.button("Home").clicked() {
                act = Some(Act::Go(crate::platform::home()));
                ui.close();
            }
            // (on a tablet, too)
            if cfg!(target_os = "android") {
                for (p, name) in crate::ui::filepick::roots() {
                    if ui.button(name).clicked() {
                        act = Some(Act::Go(p));
                        ui.close();
                    }
                }
            }
            if let Some(p) = app.daw.project.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf) {
                if ui.button("Project folder").hint(p.display().to_string()).clicked() {
                    act = Some(Act::Go(p));
                }
            }
            if places.is_empty() {
                ui.label(RichText::new("Right-click a folder to add it here.").small().color(pal::text_dim()));
            }
            for p in &places {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string());
                ui.horizontal(|ui| {
                    if ui.add_enabled(p.is_dir(), egui::Button::new(name)).hint(p.display().to_string()).clicked() {
                        act = Some(Act::Go(p.clone()));
                        ui.close();
                    }
                    if ui.small_button("Remove").hint("Take it off the list (the folder stays)").clicked() {
                        act = Some(Act::Place(p.clone(), false));
                    }
                });
            }
            ui.separator();
            let here = f.dir.clone();
            if !places.contains(&here) && ui.button("Add this folder").clicked() {
                act = Some(Act::Place(here, true));
                ui.close();
            }
            if ui.button("Pick a folder…").clicked() {
                crate::ui::dialog::FileDialog::new().set_directory(&f.dir).folder_then(|app, p| app.daw.files.go(p));
                ui.close();
            }
        });
        if phone {
            let name = if f.dir == crate::platform::home() { "Karvus".into() } else { f.dir.file_name().map_or("/".into(), |n| n.to_string_lossy().into_owned()) };
            ui.add(egui::Label::new(RichText::new(name).color(pal::accent())).truncate());
        }
    });

    #[cfg(target_os = "android")]
    if !crate::android::all_files() {
        ui.horizontal_wrapped(|ui| {
            if ui.button(RichText::new("Allow all files…").color(pal::accent())).clicked() {
                crate::android::ask_all_files();
            }
            ui.label(RichText::new("Shows all folders of the phone here (under Places)").small().color(pal::text_dim()));
        });
    }

    // ---- the path, one button per folder
    if !phone {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let home = crate::platform::home();
            let mut parts: Vec<PathBuf> = f.dir.ancestors().map(Path::to_path_buf).collect();
            parts.reverse();
            // start at ~ when inside the home folder
            if let Some(i) = parts.iter().position(|p| p == &home) {
                parts.drain(..i);
            }
            let n = parts.len();
            for (i, p) in parts.into_iter().enumerate() {
                let name = if p == home { "~".to_string() } else { p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string()) };
                let last = i + 1 == n;
                let root = p.parent().is_none();
                let t = RichText::new(name).small().color(if last { pal::accent() } else { pal::text_dim() });
                if ui.add(egui::Label::new(t).sense(egui::Sense::click())).hint(p.display().to_string()).clicked() && !last {
                    act = Some(Act::Go(p));
                }
                if !last && !root {
                    ui.label(RichText::new(std::path::MAIN_SEPARATOR.to_string()).small().color(pal::text_dim()));
                }
            }
        });
    }

    // ---- filter, type and order
    if !phone || f.find || !f.filter.is_empty() {
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut f.filter).hint_text("filter…").desired_width(ui.available_width() - 86.0));
            let kind = Kind::ALL.iter().find(|k| k.0 == f.kind).map(|k| k.1).unwrap_or("All");
            egui::ComboBox::from_id_salt("browser_kind").selected_text(RichText::new(kind).small()).width(78.0).show_ui(ui, |ui| {
                for (k, name) in Kind::ALL {
                    ui.selectable_value(&mut f.kind, k, name);
                }
            });
        });
    }

    let mut cancel = false;
    if let Some(name) = &mut f.new_folder {
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(name).hint_text("New folder").desired_width(ui.available_width() - 60.0));
            cancel = ui.small_button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
            // (asked before it takes the keyboard again, or it could never be left)
            if !r.lost_focus() {
                r.request_focus();
            } else if name.trim().is_empty() {
                cancel = true;
            } else if !cancel {
                act = Some(Act::NewFolder(name.clone()));
            }
        });
    }
    if cancel {
        f.new_folder = None;
    }

    let entries = f.entries();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        if entries.is_empty() {
            let why = if std::fs::read_dir(&f.dir).is_err() { "Can't read this folder." } else if f.filter.is_empty() && f.kind == Kind::All { if cfg!(target_os = "android") { "Nothing here yet. \"+ Add\" brings sounds, videos and pictures from anywhere on the phone." } else { "No folders, sounds, videos or projects here." } } else { "Nothing matches." };
            ui.label(RichText::new(why).small().color(pal::text_dim()));
        }
        for e in &entries {
            let path = &e.path;
            // renaming this one: a text field in its place
            if let Some((rp, name)) = &mut f.rename {
                if rp == path {
                    let r = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
                    if !r.lost_focus() {
                        r.request_focus();
                    } else if name.trim().is_empty() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        f.rename = None;
                    } else {
                        act = Some(Act::Rename(path.clone(), name.clone()));
                    }
                    continue;
                }
            }
            let sel = f.selected.as_ref() == Some(path);
            let video = crate::video::is_video(path);
            let picture = crate::video::is_image(path);
            let font = crate::soundfont::is_soundfont(path);
            let col = if e.dir {
                pal::folder()
            } else if is_project(path) {
                pal::good()
            } else if font {
                pal::accent()
            } else if video || picture {
                pal::target()
            } else {
                pal::wave()
            };
            let label = if e.dir { format!("{}/", e.name) } else { e.name.clone() };
            let row = |ui: &mut Ui| {
                ui.horizontal(|ui| {
                    if !e.dir {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(size_text(e.size)).small().color(pal::text_dim()));
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(&label).color(col)).selectable(false).truncate());
                            });
                        });
                    } else {
                        ui.add(egui::Label::new(RichText::new(&label).color(col)).selectable(false).truncate());
                    }
                })
            };
            let r = if e.dir || is_project(path) {
                ui.scope_builder(egui::UiBuilder::new().sense(egui::Sense::click()), |ui| row(ui)).response
            } else {
                // files drag onto tracks, the sampler and the bin
                let id = ui.scope_id().with(("browser_file", path));
                crate::ui::widgets::drag_source(ui, id, path.clone(), |ui| row(ui)).response
            };
            if sel {
                ui.painter().rect_filled(r.rect, cr(2.0), pal::accent().gamma_multiply(0.15));
            }
            if r.clicked() {
                f.selected = Some(path.clone());
                act = Some(if e.dir {
                    Act::Go(path.clone())
                } else if is_project(path) {
                    Act::OpenProject(path.clone())
                } else if picture || font {
                    continue;
                } else {
                    Act::Select(path.clone())
                });
            }
            let hint = if e.dir {
                "Click: open. Right-click: more."
            } else if is_project(path) {
                "Click: open the project. Right-click: add its tracks to this one, and more."
            } else if font {
                "A SoundFont or SFZ instrument: drag it onto a track, or right-click"
            } else if picture {
                "A picture: drag it onto the arrangement to put it in the video there, or onto an instrument track to show it for that track's notes. Right-click: more."
            } else {
                "Click: preview (again: stop). Drag onto a track: audio clip. Drag onto the sampler: load sample. Right-click: more."
            };
            let r = r.hint(hint);
            r.context_menu(|ui| {
                f.selected = Some(path.clone());
                let mut chosen = None;
                if e.dir {
                    if ui.button("Open").clicked() {
                        chosen = Some(Act::Go(path.clone()));
                    }
                    if places.contains(path) {
                        if ui.button("Remove from places").clicked() {
                            chosen = Some(Act::Place(path.clone(), false));
                        }
                    } else if ui.button("Add to places").hint("Keep it in the Places menu").clicked() {
                        chosen = Some(Act::Place(path.clone(), true));
                    }
                    if can_share && ui.button("Share with the session…").hint("The others can look into it and get sounds, videos and pictures out of it").clicked() {
                        chosen = Some(Act::Share(path.clone()));
                    }
                } else if is_project(path) {
                    if ui.button("Open project").clicked() {
                        chosen = Some(Act::OpenProject(path.clone()));
                    }
                    if path.extension().is_some_and(|x| x == "karvus") && ui.button("Add its tracks to this project").hint("Like a track template: its tracks are added at the end").clicked() {
                        chosen = Some(Act::AddTracks(path.clone()));
                    }
                } else if font {
                    if ui.button("New track with it").clicked() {
                        chosen = Some(Act::SoundFont(path.clone(), None));
                    }
                    if let Some((id, name)) = &inst {
                        if ui.button(format!("Add to “{name}” (selected)")).hint("Into its rack, next to what is there").clicked() {
                            chosen = Some(Act::SoundFont(path.clone(), Some(*id)));
                        }
                    }
                } else {
                    if !picture {
                        if ui.button("Preview").clicked() {
                            chosen = Some(Act::Preview(path.clone()));
                        }
                        ui.menu_button("Put on a track as a clip", |ui| {
                            if let Some(t) = &track {
                                if ui.button(format!("“{t}” (selected)")).hint("At the playhead (an instrument track gets a new audio track)").clicked() {
                                    chosen = Some(Act::ToTrack(path.clone(), None));
                                }
                                ui.separator();
                            }
                            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                                for (id, name) in &audio_tracks {
                                    if ui.button(name).hint("At the playhead").clicked() {
                                        chosen = Some(Act::ToTrack(path.clone(), Some(*id)));
                                    }
                                }
                            });
                            if ui.button("New audio track").hint("At the playhead").clicked() {
                                chosen = Some(Act::ToTrack(path.clone(), Some(0)));
                            }
                        });
                        ui.menu_button("Load into a sampler", |ui| {
                            if let Some(to) = sampler_menu(ui, &samplers, selected) {
                                chosen = Some(match to {
                                    SamplerTo::Into(t, s, sub) => Act::ToSampler(path.clone(), t, s, sub),
                                    SamplerTo::NewSub(t, s) => Act::NewSub(path.clone(), t, s),
                                    SamplerTo::NewTrack => Act::NewSamplerTrack(path.clone()),
                                });
                            }
                        });
                        if ui.button("Open in the sample editor").clicked() {
                            chosen = Some(Act::ToEditor(path.clone()));
                        }
                    }
                    if picture && ui.button("Put in the video").hint("A clip on the Video page, at the playhead").clicked() {
                        chosen = Some(Act::ToVideo(path.clone()));
                    }
                    if !picture && ui.button("Mark samples…").hint("Take parts of it into the project bin as a Kick, Pitch, Quote…").clicked() {
                        chosen = Some(Act::Mark(path.clone()));
                    }
                    if ui.button("Add to the project bin").clicked() {
                        chosen = Some(Act::ToBin(path.clone()));
                    }
                    if can_share && ui.button("Share with the session").hint("Everyone in the multiplayer session gets a copy").clicked() {
                        chosen = Some(Act::Share(path.clone()));
                    }
                    if !picture && ui.button("Find sounds in this file…").hint("Look through it for drums, notes and noises to sample").clicked() {
                        chosen = Some(Act::Find(path.clone()));
                    }
                }
                ui.separator();
                if ui.button("Rename…").clicked() {
                    f.rename = Some((path.clone(), e.name.clone()));
                    ui.close();
                }
                if ui.button(if e.dir { "Open in the file manager" } else { "Show in the file manager" }).clicked() {
                    chosen = Some(Act::Reveal(path.clone()));
                }
                if ui.button("Copy path").clicked() {
                    chosen = Some(Act::CopyPath(path.clone()));
                }
                if let Some(c) = chosen {
                    act = Some(c);
                    ui.close();
                }
            });
        }
        // the space below the list: the folder's own menu
        let rest = ui.available_size().max(egui::vec2(ui.available_width(), 48.0));
        let r = ui.allocate_response(rest, egui::Sense::click());
        r.context_menu(|ui| {
            let here = f.dir.clone();
            if ui.button("New folder…").clicked() {
                f.new_folder = Some(String::new());
                ui.close();
            }
            if ui.button("Refresh").clicked() {
                f.refresh();
                ui.close();
            }
            ui.separator();
            ui.label(RichText::new("Sort by").small().color(pal::text_dim()));
            for (s, name) in [(Sort::Name, "Name"), (Sort::Newest, "Newest first"), (Sort::Largest, "Largest first")] {
                if ui.radio(f.sort == s, name).clicked() {
                    f.sort = s;
                    ui.close();
                }
            }
            ui.checkbox(&mut f.hidden, "Show hidden files");
            ui.separator();
            if places.contains(&here) {
                if ui.button("Remove this folder from places").clicked() {
                    act = Some(Act::Place(here.clone(), false));
                    ui.close();
                }
            } else if ui.button("Add this folder to places").clicked() {
                act = Some(Act::Place(here.clone(), true));
                ui.close();
            }
            if ui.button("Open in the file manager").clicked() {
                act = Some(Act::Reveal(here.clone()));
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                act = Some(Act::CopyPath(here));
                ui.close();
            }
        });
    });

    if let Some(a) = act {
        run(app, ui, a);
    }
    // remember the folder for the next start
    let f = &mut app.daw.files;
    if f.dir != f.remembered && !ui.input(|i| i.pointer.any_down()) {
        f.remembered = f.dir.clone();
        app.prefs.browser_dir = Some(f.dir.clone());
        save_prefs(app);
    }
}

/// Load file `p` into sampler `slot` of track `tid` (sub-sampler `sub`, 0 = the main sample).
/// `undo`: take an undo step first (off when the caller already took one for this action).
fn load_into(d: &mut crate::daw::DawState, p: &Path, tid: u64, slot: u64, sub: usize, undo: bool) {
    match crate::audio::load_file_heard(p, crate::video::hear::of(p)) {
        Ok((buf, meta)) => {
            let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let root = meta.root_note.map(|n| (n, meta.fine_cents));
            if undo {
                d.push_undo();
            }
            d.selected_track = Some(tid);
            d.load_sample_into_sub(tid, slot, sub, std::sync::Arc::new(buf), &name, Some(p.to_path_buf()), root);
            d.show(crate::daw::Win::Instrument);
            d.status = Some(format!("Loaded {name}"));
        }
        Err(e) => d.status = Some(format!("Could not open {}: {e:#}", p.display())),
    }
}

pub(super) fn save_prefs(app: &mut App) {
    app.prefs.sanitize();
    if let Err(e) = crate::settings::save(&app.prefs) {
        app.daw.status = Some(format!("Couldn't save the settings: {e}"));
    }
}

/// A name for a new file or folder: one path part, no separators.
fn valid_name(name: &str) -> Option<&str> {
    let n = name.trim();
    (!n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\']) && !(cfg!(windows) && n.contains([':', '*', '?', '"', '<', '>', '|']))).then_some(n)
}

fn run(app: &mut App, ui: &mut Ui, a: Act) {
    match a {
        Act::Go(p) => app.daw.files.go(p),
        Act::Select(p) => {
            let auto = app.prefs.browser_autoplay;
            app.daw.audition.click(&app.daw.engine.shared, ui.ctx(), &p, auto);
        }
        Act::Preview(p) => app.daw.audition.open(&app.daw.engine.shared, ui.ctx(), &p, true),
        Act::OpenProject(p) => replace_project(app, Pending::Open(p)),
        Act::AddTracks(p) => match app.daw.add_from_template(&p) {
            Ok(w) if w.is_empty() => app.daw.status = Some("Added the project's tracks".into()),
            Ok(w) => app.daw.status = Some(format!("Added the project's tracks: {}", w.join("; "))),
            Err(e) => app.daw.status = Some(format!("Couldn't add its tracks: {e:#}")),
        },
        Act::SoundFont(p, t) => app.daw.add_soundfont(p, t),
        Act::ToTrack(p, t) => {
            let at = app.daw.position_beats();
            // Some(0): a new track (no track has id 0)
            let t = match t {
                None => app.daw.selected_track,
                Some(id) => Some(id),
            };
            super::import_audio(app, &p, t, at);
        }
        Act::ToSampler(p, tid, slot, sub) => load_into(&mut app.daw, &p, tid, slot, sub, true),
        Act::NewSub(p, tid, slot) => {
            let d = &mut app.daw;
            if crate::audio::load_file_heard(&p, crate::video::hear::of(&p)).is_err() {
                d.status = Some(format!("Could not open {}", p.display()));
                return;
            }
            if let Some(sub) = d.add_sub_sampler(tid, slot) {
                load_into(d, &p, tid, slot, sub, false);
            }
        }
        Act::NewSamplerTrack(p) => {
            let d = &mut app.daw;
            d.push_undo();
            let tid = d.add_track(crate::daw::project::TrackKind::Instrument);
            let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if let Some(t) = d.project.track_mut(tid) {
                t.name = name.chars().take(24).collect();
            }
            let Some(slot) = d.project.track(tid).and_then(|t| t.sel_inst) else { return };
            load_into(d, &p, tid, slot, 0, false);
        }
        Act::ToEditor(p) => {
            if app.dirty && !app.buf.is_empty() {
                app.daw.status = Some("The sample editor has unsaved changes: save or undo them there first".into());
            } else {
                app.open(p);
                app.mode = crate::app::Mode::Editor;
            }
        }
        Act::Mark(p) => app.picker.show(p, None),
        Act::ToBin(p) => {
            if bin::add(app, &[p], "") > 0 {
                app.daw.status = Some("Added to the project bin".into());
            }
        }
        Act::ToVideo(p) => {
            let at = app.daw.position_beats();
            crate::ui::film::add_pictures(&mut app.daw, &[p], at);
        }
        Act::Share(p) => super::multiplayer::share(&mut app.daw, &[p], ui.ctx()),
        Act::Find(p) => crate::ui::finder::open_file(app, p),
        Act::Reveal(p) => {
            if let Err(e) = crate::platform::show_in_file_manager(&p) {
                app.daw.status = Some(format!("Couldn't open the file manager: {e}"));
            }
        }
        Act::CopyPath(p) => ui.ctx().copy_text(p.display().to_string()),
        Act::Place(p, add) => {
            let places = &mut app.prefs.browser_places;
            if add {
                if !places.contains(&p) {
                    places.push(p);
                }
            } else {
                places.retain(|x| x != &p);
            }
            save_prefs(app);
        }
        Act::Rename(p, name) => {
            let f = &mut app.daw.files;
            f.rename = None;
            let Some(name) = valid_name(&name) else {
                app.daw.status = Some("Not a valid name".into());
                return;
            };
            let to = p.with_file_name(name);
            if to == p {
                return;
            }
            if to.exists() {
                app.daw.status = Some(format!("“{name}” is already there"));
                return;
            }
            match std::fs::rename(&p, &to) {
                Ok(()) => {
                    if f.selected.as_ref() == Some(&p) {
                        f.selected = Some(to);
                    }
                    f.refresh();
                }
                Err(e) => app.daw.status = Some(format!("Couldn't rename: {e}")),
            }
        }
        Act::NewFolder(name) => {
            let f = &mut app.daw.files;
            f.new_folder = None;
            let Some(name) = valid_name(&name) else {
                app.daw.status = Some("Not a valid folder name".into());
                return;
            };
            let p = f.dir.join(name);
            match std::fs::create_dir(&p) {
                Ok(()) => {
                    f.refresh();
                    f.selected = Some(p);
                }
                Err(e) => app.daw.status = Some(format!("Couldn't make the folder: {e}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_kinds() {
        assert_eq!(valid_name("  drums "), Some("drums"));
        assert_eq!(valid_name("a/b"), None);
        assert_eq!(valid_name(".."), None);
        assert_eq!(valid_name(""), None);
        assert!(Kind::Audio.takes(Path::new("a.WAV")));
        assert!(!Kind::Audio.takes(Path::new("a.mp4")));
        assert!(Kind::Video.takes(Path::new("a.mp4")));
        assert!(Kind::Pictures.takes(Path::new("a.png")));
        assert!(Kind::Projects.takes(Path::new("a.karvus")));
        assert_eq!(size_text(2048), "2 KB");
    }

    /// Back and forward walk the folders visited; going somewhere new drops the way forward.
    #[test]
    fn history() {
        let base = std::env::temp_dir().join(format!("karvus_files_{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("x.wav"), b"").unwrap();
        std::fs::write(a.join("notes.txt"), b"").unwrap();
        let mut f = FilesUi { dir: base.clone(), ..FilesUi::new() };
        f.go(a.clone());
        let names: Vec<String> = f.entries().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["x.wav"]);
        f.go(b.clone());
        assert_eq!(f.back, [base.clone(), a.clone()]);
        f.go(base.join("missing"));
        assert_eq!(f.dir, b);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The menu's sampler entries: a file loads into a main sampler and a new sub-sampler,
    /// each one undo step.
    #[test]
    fn load_into_samplers() {
        let dir = std::env::temp_dir().join(format!("karvus_files_load_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone.wav");
        let buf = crate::audio::AudioBuf { channels: vec![(0..4410).map(|i| (i as f32 * 0.06).sin() * 0.5).collect()], sample_rate: 44100 };
        crate::audio::save_wav(&wav, &buf, crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
        let mut d = crate::daw::DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == crate::daw::project::TrackKind::Instrument).unwrap().id;
        let slot = d.project.track(tid).unwrap().sel_inst.unwrap();
        d.checkpoint();
        load_into(&mut d, &wav, tid, slot, 0, true);
        let s = d.project.track(tid).unwrap().instruments[0].sampler().unwrap();
        assert_eq!(s.sample_name, "tone");
        assert!(s.sample.is_some());
        let sub = d.add_sub_sampler(tid, slot).unwrap();
        load_into(&mut d, &wav, tid, slot, sub, false);
        d.checkpoint();
        let s = d.project.track(tid).unwrap().instruments[0].sampler().unwrap();
        assert_eq!(s.subs.len(), 1);
        assert_eq!(s.subs[0].s.sample_name, "tone");
        // one undo takes the new sub-sampler (and its sample) away in one go
        d.undo();
        let s = d.project.track(tid).unwrap().instruments[0].sampler().unwrap();
        assert!(s.subs.is_empty(), "one step");
        assert!(s.sample.is_some(), "the main sample stays");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
