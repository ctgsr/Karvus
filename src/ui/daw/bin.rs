//! The project bin (browser panel): the project's samples by category (`daw::samples`: what plays
//! one changes with it), and files gathered for the project, in folders. Items drag onto tracks
//! like files from disk; a click previews.

use crate::ui::HintExt as _;
use super::files::{sampler_menu, sampler_spots, selected_sampler, SamplerTo};
use super::is_audio;
use crate::app::App;
use crate::daw::project::{BinItem, ClipData};
use crate::daw::samples::{self, Sample, SampleDrag};
use crate::daw::DawState;
use crate::ui::picker::{label_color, labels};
use crate::ui::theme::*;
use egui::{RichText, Ui};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

/// Which files are silent, found out in the background.
#[derive(Default)]
pub struct Silence {
    known: HashMap<PathBuf, bool>,
    work: Option<(Sender<PathBuf>, Receiver<(PathBuf, bool)>)>,
}

impl Silence {
    /// Is there nothing to hear in it? (No, until it is known.)
    fn of(&mut self, p: &Path, ctx: &egui::Context) -> bool {
        let (tx, rx) = self.work.get_or_insert_with(|| {
            let (tx, jobs) = channel::<PathBuf>();
            let (out, rx) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                while let Ok(p) = jobs.recv() {
                    let silent = samples::is_silent(&p).unwrap_or(false);
                    if out.send((p, silent)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
            (tx, rx)
        });
        self.known.extend(rx.try_iter());
        if let Some(s) = self.known.get(p) {
            return *s;
        }
        let _ = tx.send(p.to_path_buf());
        self.known.insert(p.to_path_buf(), false);
        false
    }
}

/// Media the bin takes: audio, video and pictures.
pub fn is_media(p: &Path) -> bool {
    is_audio(p) || crate::video::is_video(p) || crate::video::is_image(p)
}

/// Add files to the bin (skipping ones already in it). Returns how many were added.
pub fn add(app: &mut App, paths: &[PathBuf], folder: &str) -> usize {
    let d = &mut app.daw;
    let new: Vec<&PathBuf> = paths.iter().filter(|p| is_media(p) && !d.project.bin.iter().any(|b| &b.path == *p)).collect();
    if new.is_empty() {
        return 0;
    }
    d.push_undo();
    for p in &new {
        let id = d.project.new_id();
        let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        d.project.bin.push(BinItem { id, name, path: (*p).clone(), folder: folder.to_string() });
    }
    new.len()
}

/// Every file the project uses: audio clip sources, samples and videos.
fn project_media(d: &DawState) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for t in &d.project.tracks {
        for c in &t.clips {
            if let ClipData::Audio(a) = &c.data {
                out.extend(a.path.clone());
                out.extend(a.video.clone());
            }
        }
        for s in &t.instruments {
            out.extend(s.video.clone());
            if let Some(sm) = s.sampler() {
                out.extend(sm.sample_path.clone());
                for u in &sm.subs {
                    out.extend(u.s.sample_path.clone());
                    out.extend(u.video.clone());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    // (videos cut to match a sample: they have no sound, and belong to it)
    let cut = crate::video::timemap::edits_dir();
    out.retain(|p| crate::platform::is_project_file(p) && !p.starts_with(&cut));
    out
}

enum Act {
    Remove(u64),
    RemoveAll(Vec<u64>),
    Move(u64, String),
    Rename(u64, String),
    ToTrack(PathBuf),
    ToSampler(PathBuf),
    /// A picture: a clip of the video at the playhead.
    ToVideo(PathBuf),
    Find(PathBuf),
    Mark(PathBuf),
    Preview(PathBuf),
    Sample(SampleAct),
    /// With the people in the multiplayer session.
    Share(Vec<PathBuf>),
}

/// What a click on a sample does.
enum SampleAct {
    Play(u64),
    /// In the sample editor; it goes back to every place.
    Edit(u64),
    /// Its part of the file it came from.
    Mark(u64),
    Sampler(u64, SamplerTo),
    Label(u64, String),
    Rename(u64, String),
    Track(u64),
    Select(u64),
    Remove(u64),
}

/// The samples by category.
fn samples_view(d: &DawState, own: &[String], ui: &mut Ui) -> Option<SampleAct> {
    let f = d.inspector.bin_filter.to_lowercase();
    let all = labels(d, own);
    let mut act = None;
    for l in all.iter().map(String::as_str).chain([""]) {
        let title = if l.is_empty() { "Other" } else { l };
        let hit = |s: &&Sample| s.label == l && (f.is_empty() || s.name.to_lowercase().contains(&f) || title.to_lowercase().contains(&f));
        let shown: Vec<&Sample> = d.project.samples.iter().filter(hit).collect();
        if shown.is_empty() {
            continue;
        }
        let head = RichText::new(format!("{title} ({})", shown.len())).color(label_color(l));
        egui::CollapsingHeader::new(head).id_salt(("bin_label", l)).default_open(true).show(ui, |ui| {
            for s in shown {
                sample_row(d, s, &all, ui, &mut act);
            }
        });
    }
    act
}

/// A submenu with the categories.
fn label_menu(ui: &mut Ui, title: &str, all: &[String], now: Option<&str>) -> Option<String> {
    let mut to = None;
    ui.menu_button(title, |ui| {
        for l in all.iter().map(String::as_str).chain([""]) {
            let name = if l.is_empty() { "Other" } else { l };
            if ui.selectable_label(now == Some(l), RichText::new(name).color(label_color(l))).clicked() {
                to = Some(l.to_string());
                ui.close();
            }
        }
    });
    to
}

/// For an audio clip's menu: into the bin, or edit the sample it plays everywhere (`edit`).
pub fn clip_menu(d: &mut DawState, own: &[String], cid: u64, edit: &mut Option<u64>, ui: &mut Ui) {
    let Some(ClipData::Audio(a)) = d.project.clip(cid).map(|c| &c.1.data) else { return };
    let (buf, s) = (a.original().clone(), d.project.sample_of(a.original()).map(|s| (s.id, s.label.clone())));
    if let Some((id, _)) = &s {
        let n = d.project.uses_of(&buf);
        if ui.button(format!("Edit everywhere ({n} place{})", if n == 1 { "" } else { "s" })).hint("Edit this clip's sample in the sample editor: Send back changes every clip and sampler that plays it").clicked() {
            *edit = Some(*id);
        }
    }
    let title = if s.is_some() { "Category in the bin" } else { "Add to the bin as" };
    if let Some(l) = label_menu(ui, title, &labels(d, own), s.as_ref().map(|s| s.1.as_str())) {
        let id = match s {
            Some((id, _)) => {
                d.push_undo();
                if let Some(s) = d.project.sample_mut(id) {
                    s.label = l;
                }
                Some(id)
            }
            None => d.sample_from_clip(cid, &l),
        };
        if let Some(s) = id.and_then(|id| d.project.sample(id)) {
            d.status = Some(format!("{} is in the project bin", s.name));
        }
        ui.close();
    }
}

fn sample_row(d: &DawState, s: &Sample, all: &[String], ui: &mut Ui, act: &mut Option<SampleAct>) {
    let id = ui.scope_id().with(("bin_sample", s.id));
    let r = crate::ui::widgets::drag_source(ui, id, SampleDrag(s.id), |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(if s.video.is_some() { "V" } else { "A" }).small().monospace().color(label_color(&s.label)));
            ui.add(egui::Label::new(RichText::new(&s.name).color(pal::wave())).selectable(false).truncate());
        });
    })
    .response;
    if r.clicked() {
        *act = Some(SampleAct::Play(s.id));
    }
    if r.double_clicked() {
        *act = Some(SampleAct::Edit(s.id));
    }
    let r = if r.hovered() {
        let n = d.project.uses_of(&s.buf);
        r.hint(format!("{:.2} s, plays in {n} place{}. Click: preview. Double-click: edit it everywhere. Drag onto a track. Right-click for more.", s.buf.duration_secs(), if n == 1 { "" } else { "s" }))
    } else {
        r
    };
    r.context_menu(|ui| {
        let name_id = ui.scope_id().with(("sample_rename", s.id));
        let mut name: String = ui.data(|d| d.get_temp(name_id)).unwrap_or_else(|| s.name.clone());
        ui.horizontal(|ui| {
            ui.label("Name");
            if ui.text_edit_singleline(&mut name).lost_focus() && name != s.name && !name.trim().is_empty() {
                *act = Some(SampleAct::Rename(s.id, name.trim().to_string()));
            }
        });
        ui.data_mut(|d| d.insert_temp(name_id, name));
        if let Some(l) = label_menu(ui, "Category", all, Some(&s.label)) {
            *act = Some(SampleAct::Label(s.id, l));
        }
        let n = d.project.uses_of(&s.buf);
        if ui.button("Edit everywhere").hint("In the sample editor: Send back changes every clip and sampler that plays it").clicked() {
            *act = Some(SampleAct::Edit(s.id));
            ui.close();
        }
        if s.from.as_ref().is_some_and(|f| crate::platform::is_project_file(&f.path)) && ui.button("Mark its part again…").hint("Another start or end in the file it came from, everywhere it plays").clicked() {
            *act = Some(SampleAct::Mark(s.id));
            ui.close();
        }
        if ui.button("Put on a track at the playhead").clicked() {
            *act = Some(SampleAct::Track(s.id));
            ui.close();
        }
        ui.menu_button("Load into a sampler", |ui| {
            if let Some(to) = sampler_menu(ui, &sampler_spots(d), selected_sampler(d)) {
                *act = Some(SampleAct::Sampler(s.id, to));
                ui.close();
            }
        });
        if ui.add_enabled(n > 0, egui::Button::new(format!("Select its clips ({n} place{})", if n == 1 { "" } else { "s" }))).clicked() {
            *act = Some(SampleAct::Select(s.id));
            ui.close();
        }
        ui.separator();
        if ui.button("Remove from the bin").hint("Clips and samplers that play it keep their sound").clicked() {
            *act = Some(SampleAct::Remove(s.id));
            ui.close();
        }
    });
}

fn do_sample(app: &mut App, act: SampleAct) {
    let d = &mut app.daw;
    match act {
        SampleAct::Play(id) => {
            if let Some(s) = d.project.sample(id) {
                if d.engine.shared.preview_pos(&s.buf).is_some() {
                    d.engine.shared.stop_preview();
                } else {
                    d.engine.shared.preview(s.buf.clone());
                }
            }
        }
        SampleAct::Edit(id) => {
            if app.dirty && !app.buf.is_empty() {
                d.status = Some("The sample editor has unsaved changes: save or undo them there first".into());
            } else {
                d.engine.shared.stop_preview();
                app.editor_open_sample(id);
            }
        }
        SampleAct::Mark(id) => {
            if let Some((s, f)) = d.project.sample(id).and_then(|s| Some((s, s.from.as_ref()?))) {
                app.picker.show(f.path.clone(), Some((id, s)));
            }
        }
        SampleAct::Label(id, l) => {
            d.push_undo();
            if let Some(s) = d.project.sample_mut(id) {
                s.label = l;
            }
        }
        SampleAct::Rename(id, n) => {
            d.push_undo();
            if let Some(s) = d.project.sample_mut(id) {
                s.name = n;
            }
        }
        SampleAct::Track(id) => {
            let (track, beat) = d.clip_drop_spot();
            d.use_sample(id, track, beat);
        }
        SampleAct::Sampler(id, to) => {
            let at = match to {
                SamplerTo::NewTrack => Some((d.add_track(crate::daw::project::TrackKind::Instrument), None, 0)),
                SamplerTo::Into(t, s, sub) => Some((t, Some(s), sub)),
                SamplerTo::NewSub(t, s) => d.add_sub_sampler(t, s).map(|sub| (t, Some(s), sub)),
            };
            if let Some((t, s, sub)) = at {
                d.sample_to_sampler(id, t, s, sub);
            }
        }
        SampleAct::Select(id) => {
            if let Some(b) = d.project.sample(id).map(|s| s.buf.clone()) {
                let ids = d.project.tracks.iter().flat_map(|t| &t.clips).filter(|c| matches!(&c.data, ClipData::Audio(a) if samples::same_sound(a.original(), &b))).map(|c| c.id).collect();
                d.select_clips(ids);
            }
        }
        SampleAct::Remove(id) => {
            d.push_undo();
            d.project.samples.retain(|s| s.id != id);
        }
    }
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let mut act: Option<Act> = None;
    ui.horizontal_wrapped(|ui| {
        let open = app.bin_import.is_some();
        if ui.add_enabled(!open, egui::Button::new("Import…")).hint("Add audio, video or pictures to the bin").clicked() {
            let exts: Vec<&str> = super::MEDIA_EXT.iter().copied().chain(crate::video::IMAGE_EXT.iter().copied()).collect();
            app.bin_import = Some(crate::ui::dialog::pick_files(crate::ui::dialog::new().add_filter("Audio, video or picture", &exts).add_filter("All files", &["*"])));
        }
        if let Some(ps) = crate::ui::dialog::take(&mut app.bin_import, ui.ctx()).flatten() {
            let n = add(app, &ps, "");
            app.daw.status = Some(format!("{n} file{} added to the bin", if n == 1 { "" } else { "s" }));
        }
        if ui.button("Gather").hint("Add every file the project uses (clip sources, samples, videos)").clicked() {
            let ps = project_media(&app.daw);
            let n = add(app, &ps, "Used");
            app.daw.status = Some(format!("{n} file{} gathered into the bin", if n == 1 { "" } else { "s" }));
        }
        if ui.button("Mark samples…").hint("Take parts of a video or recording into the bin as a Kick, Snare, Pitch, Quote…").clicked() {
            app.picker.open = true;
        }
    });
    super::multiplayer::in_the_bin(&mut app.daw, ui);
    ui.add(egui::TextEdit::singleline(&mut app.daw.inspector.bin_filter).hint_text("filter…").desired_width(f32::INFINITY));
    let can_share = super::multiplayer::can_share(&app.daw);
    let d = &app.daw;
    let f = d.inspector.bin_filter.to_lowercase();
    let mut folders: Vec<String> = d.project.bin.iter().map(|b| b.folder.clone()).collect();
    folders.sort();
    folders.dedup();
    // files with nothing to hear go to the end, folded up (unless they were put in a folder)
    let mut items: Vec<BinItem> = Vec::new();
    let mut silent: Vec<BinItem> = Vec::new();
    for b in &d.project.bin {
        let sorted = !(b.folder.is_empty() || b.folder == "Used");
        let sounds = is_audio(&b.path) || crate::video::is_video(&b.path);
        let quiet = !sorted && sounds && crate::platform::is_project_file(&b.path) && app.bin_silence.of(&b.path, ui.ctx());
        if quiet { silent.push(b.clone()) } else { items.push(b.clone()) }
    }
    let has_sampler = d.selected_track.and_then(|t| d.project.track(t)).is_some_and(|t| t.instruments.iter().any(|s| s.sampler().is_some()));
    let mut share: Option<Vec<PathBuf>> = None;
    let rect = egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if let Some(a) = samples_view(d, &app.prefs.sample_labels, ui) {
                act = Some(Act::Sample(a));
            }
            if d.project.bin.is_empty() && d.project.samples.is_empty() {
                ui.label(RichText::new("Empty. Drag files here from the Files tab, use Import…, or Gather the project's media. Mark samples takes parts of a recording as a Kick, Pitch, Quote… Items drag onto tracks and samplers.").small().color(pal::text_dim()));
            }
            for folder in &folders {
                let shown: Vec<&BinItem> = items.iter().filter(|b| &b.folder == folder && (f.is_empty() || b.name.to_lowercase().contains(&f))).collect();
                if shown.is_empty() {
                    continue;
                }
                let mut body = |ui: &mut Ui| {
                    for b in shown.iter() {
                        item(ui, b, &folders, has_sampler, can_share, &mut act);
                    }
                };
                if folder.is_empty() {
                    body(ui);
                } else {
                    egui::CollapsingHeader::new(RichText::new(folder).color(pal::warn())).id_salt(("bin_folder", folder)).default_open(true).show(ui, |ui| body(ui)).header_response.context_menu(|ui| {
                        if can_share && ui.button("Share all of it with the session").clicked() {
                            share = Some(shown.iter().map(|b| b.path.clone()).collect());
                            ui.close();
                        }
                    });
                }
            }
            let quiet: Vec<&BinItem> = silent.iter().filter(|b| f.is_empty() || b.name.to_lowercase().contains(&f)).collect();
            if !quiet.is_empty() {
                let r = egui::CollapsingHeader::new(RichText::new(format!("Silent ({})", quiet.len())).color(pal::text_dim())).id_salt("bin_silent").show(ui, |ui| {
                    for b in &quiet {
                        item(ui, b, &folders, has_sampler, can_share, &mut act);
                    }
                });
                r.header_response.hint("Files without any sound. Right-click to remove them all").context_menu(|ui| {
                    if ui.button("Remove them all from the bin").hint("The files stay on disk").clicked() {
                        act = Some(Act::RemoveAll(quiet.iter().map(|b| b.id).collect()));
                        ui.close();
                    }
                });
            }
            ui.allocate_space(egui::vec2(ui.available_width(), 40.0));
        })
        .inner_rect;
    // files dragged in from the Files tab
    let resp = ui.interact(rect, ui.scope_id().with("bin_drop"), egui::Sense::hover());
    if let Some(p) = crate::ui::widgets::dropped::<PathBuf>(&resp) {
        let p = (*p).clone();
        if !app.daw.project.bin.iter().any(|b| b.path == p) {
            add(app, &[p], "");
        }
    }
    // (and from outside)
    let os = super::dropped_on(ui, rect);
    if !os.is_empty() {
        let n = add(app, &os, "");
        app.daw.status = Some(format!("{n} file{} added to the bin", if n == 1 { "" } else { "s" }));
    }
    let act = share.map(Act::Share).or(act);
    let d = &mut app.daw;
    match act {
        Some(Act::Sample(a)) => do_sample(app, a),
        Some(Act::Mark(p)) => app.picker.show(p, None),
        Some(Act::RemoveAll(ids)) => {
            d.push_undo();
            d.project.bin.retain(|b| !ids.contains(&b.id));
        }
        Some(Act::Remove(id)) => {
            d.push_undo();
            d.project.bin.retain(|b| b.id != id);
        }
        Some(Act::Move(id, folder)) => {
            d.push_undo();
            if let Some(b) = d.project.bin.iter_mut().find(|b| b.id == id) {
                b.folder = folder;
            }
        }
        Some(Act::Rename(id, name)) => {
            if let Some(b) = d.project.bin.iter_mut().find(|b| b.id == id) {
                b.name = name;
            }
        }
        Some(Act::Preview(p)) => {
            if is_audio(&p) {
                d.audition.click(&d.engine.shared, ui.ctx(), &p, app.prefs.browser_autoplay);
            }
        }
        Some(Act::ToTrack(p)) => {
            let at = d.position_beats();
            let t = d.selected_track;
            super::import_audio(app, &p, t, at);
        }
        Some(Act::ToSampler(p)) => {
            let Some(tid) = d.selected_track else { return };
            let slot = d.project.track(tid).and_then(|t| t.sel_inst.filter(|s| t.instruments.iter().any(|x| x.id == *s && x.sampler().is_some())).or_else(|| t.instruments.iter().find(|s| s.sampler().is_some()).map(|s| s.id)));
            match crate::daw::DawState::load_audio_heard(&p, d.engine.sample_rate(), crate::video::hear::of(&p)) {
                Ok((b, _)) => {
                    let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    d.push_undo();
                    d.load_sample_into(tid, slot, b, &name, Some(p.clone()), None);
                }
                Err(e) => d.status = Some(format!("Could not open {}: {e}", p.display())),
            }
        }
        Some(Act::ToVideo(p)) => {
            let at = d.position_beats();
            crate::ui::film::add_pictures(d, &[p], at);
        }
        Some(Act::Share(p)) => super::multiplayer::share(d, &p, ui.ctx()),
        Some(Act::Find(p)) => crate::ui::finder::open_file(app, p),
        None => {}
    }
}

fn item(ui: &mut Ui, b: &BinItem, folders: &[String], has_sampler: bool, can_share: bool, act: &mut Option<Act>) {
    let video = crate::video::is_video(&b.path) || crate::video::is_image(&b.path);
    let missing = !crate::platform::is_project_file(&b.path);
    let col = if missing { pal::warn() } else if video { pal::target() } else { pal::wave() };
    let id = ui.scope_id().with(("bin_item", b.id));
    // (nothing opens a file that isn't there, or that is on another machine)
    let carried = if missing { PathBuf::new() } else { b.path.clone() };
    let r = crate::ui::widgets::drag_source(ui, id, carried, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if video { "V" } else { "A" }).small().monospace().color(col));
                ui.add(egui::Label::new(RichText::new(&b.name).color(col)).selectable(false).truncate());
            });
        })
        .response;
    if r.clicked() && !missing {
        *act = Some(Act::Preview(b.path.clone()));
    }
    let r = r.hint(format!("{}{}\nClick: preview (again: stop). Drag onto a track or sampler. Right-click for more.", b.path.display(), if missing { " (missing)" } else { "" }));
    r.context_menu(|ui| {
        let name_id = ui.scope_id().with(("bin_rename", b.id));
        let mut name: String = ui.data(|d| d.get_temp(name_id)).unwrap_or_else(|| b.name.clone());
        ui.horizontal(|ui| {
            ui.label("Name");
            if ui.text_edit_singleline(&mut name).lost_focus() && name != b.name {
                *act = Some(Act::Rename(b.id, name.clone()));
            }
        });
        ui.data_mut(|d| d.insert_temp(name_id, name));
        if is_audio(&b.path) && !missing {
            if ui.button("Put on the selected track at the playhead").clicked() {
                *act = Some(Act::ToTrack(b.path.clone()));
                ui.close();
            }
            if has_sampler && ui.button("Load into the selected track's sampler").clicked() {
                *act = Some(Act::ToSampler(b.path.clone()));
                ui.close();
            }
            if ui.button("Mark samples…").hint("Take parts of it into the bin as a Kick, Snare, Pitch, Quote…").clicked() {
                *act = Some(Act::Mark(b.path.clone()));
                ui.close();
            }
            if ui.button("Find sounds in it…").clicked() {
                *act = Some(Act::Find(b.path.clone()));
                ui.close();
            }
        }
        if crate::video::is_image(&b.path) && !missing && ui.button("Put in the video").hint("A clip on the Video page, at the playhead").clicked() {
            *act = Some(Act::ToVideo(b.path.clone()));
            ui.close();
        }
        if can_share && !missing && ui.button("Share with the session").hint("Everyone in the multiplayer session gets a copy").clicked() {
            *act = Some(Act::Share(vec![b.path.clone()]));
            ui.close();
        }
        ui.menu_button("Move to folder", |ui| {
            for f in folders {
                if f != &b.folder && ui.button(if f.is_empty() { "(top)" } else { f }).clicked() {
                    *act = Some(Act::Move(b.id, f.clone()));
                    ui.close();
                }
            }
            let nid = ui.scope_id().with("new_folder");
            let mut nf: String = ui.data(|d| d.get_temp(nid)).unwrap_or_default();
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut nf).hint_text("new folder").desired_width(110.0));
                if ui.add_enabled(!nf.trim().is_empty(), egui::Button::new("Move")).clicked() {
                    *act = Some(Act::Move(b.id, nf.trim().to_string()));
                    nf.clear();
                    ui.close();
                }
            });
            ui.data_mut(|d| d.insert_temp(nid, nf));
        });
        ui.separator();
        if ui.button("Remove from the bin").hint("The file stays on disk").clicked() {
            *act = Some(Act::Remove(b.id));
            ui.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioBuf;
    use crate::daw::samples::NewSample;
    use egui::{Event, PointerButton, Pos2};
    use std::sync::Arc;

    /// Samples show under their category and a click plays one. Gather leaves out the silent
    /// videos Karvus cuts itself.
    #[test]
    fn samples_by_category() {
        let mut d = DawState::new();
        let sr = d.engine.sample_rate();
        let buf = |v: f32| Arc::new(AudioBuf::from_channels(vec![vec![v; 4800]], sr));
        let new: Vec<_> = [("Quote", "hello", 0.1), ("Kick", "", 0.2), ("Horn", "", 0.3), ("", "thing", 0.4)].map(|(l, n, v)| NewSample { label: l.into(), name: n.into(), buf: buf(v), root: None, from: None }).into();
        let ids: Vec<u64> = new.into_iter().map(|s| d.add_sample(s)).collect();
        let ctx = egui::Context::default();
        let show = |events: Vec<Event>, d: &DawState| {
            let mut act = None;
            let out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| act = samples_view(d, &[], ui).or(act.take()));
            let t: Vec<(String, Pos2)> = out.shapes.iter().filter_map(|c| if let egui::Shape::Text(t) = &c.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect().center())) } else { None }).collect();
            (act, t)
        };
        show(vec![], &d);
        let (_, t) = show(vec![], &d);
        let names: Vec<&str> = t.iter().map(|x| x.0.as_str()).filter(|x| x.len() > 1).collect();
        assert_eq!(names, ["Kick (1)", "Kick 1", "Quote (1)", "hello", "Horn (1)", "Horn 1", "Other (1)", "thing"]);
        let at = t.iter().find(|x| x.0 == "hello").unwrap().1;
        let press = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        show(vec![Event::PointerMoved(at)], &d);
        show(vec![press(true)], &d);
        let (act, _) = show(vec![press(false)], &d);
        assert!(matches!(act, Some(SampleAct::Play(id)) if id == ids[0]));
        // the filter finds categories, too
        d.inspector.bin_filter = "kick".into();
        assert_eq!(show(vec![], &d).1.iter().filter(|x| x.0.len() > 1).count(), 2);

        let dir = crate::video::timemap::edits_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let (cut, film) = (dir.join("bin-test-edit.mp4"), std::env::temp_dir().join(format!("karvus_bin_{}.mp4", std::process::id())));
        for p in [&cut, &film] {
            std::fs::write(p, "x").unwrap();
        }
        for p in [&cut, &film] {
            let c = d.add_audio_clip(None, 0.0, buf(0.5), "c", None);
            d.set_target_video(crate::daw::VideoTarget::Clip(c), Some(p.clone()));
        }
        assert_eq!(project_media(&d), [film.clone()]);
        for p in [&cut, &film] {
            let _ = std::fs::remove_file(p);
        }
    }
}
