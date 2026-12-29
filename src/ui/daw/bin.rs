//! The project bin (browser panel): media and samples gathered for the project, in
//! folders. Items drag onto tracks and samplers like files from disk; a click previews.

use crate::ui::HintExt as _;
use super::is_audio;
use crate::app::App;
use crate::daw::project::{BinItem, ClipData};
use crate::ui::theme::*;
use egui::{RichText, Ui};
use std::path::{Path, PathBuf};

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
fn project_media(app: &App) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for t in &app.daw.project.tracks {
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
    out.retain(|p| crate::platform::is_project_file(p));
    out
}

enum Act {
    Remove(u64),
    Move(u64, String),
    Rename(u64, String),
    ToTrack(PathBuf),
    ToSampler(PathBuf),
    Find(PathBuf),
    Preview(PathBuf),
    /// With the people in the multiplayer session.
    Share(Vec<PathBuf>),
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
            let ps = project_media(app);
            let n = add(app, &ps, "Used");
            app.daw.status = Some(format!("{n} file{} gathered into the bin", if n == 1 { "" } else { "s" }));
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
    let items: Vec<BinItem> = d.project.bin.clone();
    let has_sampler = d.selected_track.and_then(|t| d.project.track(t)).is_some_and(|t| t.instruments.iter().any(|s| s.sampler().is_some()));
    let mut share: Option<Vec<PathBuf>> = None;
    let rect = egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if items.is_empty() {
                ui.label(RichText::new("Empty. Drag files here from the Files tab, use Import…, or Gather the project's media. Items drag onto tracks and samplers.").small().color(pal::text_dim()));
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
            ui.allocate_space(egui::vec2(ui.available_width(), 40.0));
        })
        .inner_rect;
    // files dragged in from the Files tab
    let resp = ui.interact(rect, ui.scope_id().with("bin_drop"), egui::Sense::hover());
    if let Some(p) = resp.dnd_release_payload::<PathBuf>() {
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
            match crate::daw::DawState::load_audio(&p, d.engine.sample_rate()) {
                Ok((b, _)) => {
                    let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    d.push_undo();
                    d.load_sample_into(tid, slot, b, &name, Some(p.clone()), None);
                }
                Err(e) => d.status = Some(format!("Could not open {}: {e}", p.display())),
            }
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
            if ui.button("Find sounds in it…").clicked() {
                *act = Some(Act::Find(b.path.clone()));
                ui.close();
            }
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
