//! Projects as archives: Save as archive…, opening one, and the window that says how far it is.

use crate::app::App;
use crate::archive::{ask, Format, Job};
use crate::daw::file::pack;
use crate::daw::DawState;
use crate::ui::home_short;
use crate::ui::theme::*;
use egui::{Id, RichText, Ui};
use std::path::{Path, PathBuf};

pub enum Done {
    /// Written; what isn't in it.
    Packed(Vec<String>),
    /// Unpacked: the project to open.
    Unpacked(PathBuf),
}

/// Ask where, and pack the project as it is now. The open one and its file stay as they are.
pub fn save(app: &mut App) {
    if app.daw.archive.is_some() {
        app.daw.status = Some("Another archive is being worked on".into());
        return;
    }
    let name = crate::collab::blobs::safe_stem(&app.daw.project.name, "Song");
    ask("Save the project as an archive", &name, |app, to| {
        if let Err(e) = start(&mut app.daw, &to) {
            app.daw.status = Some(format!("Save as archive failed: {e:#}"));
        }
    });
}

pub fn start(d: &mut DawState, to: &Path) -> anyhow::Result<()> {
    if d.archive.is_some() {
        anyhow::bail!("another archive is being worked on");
    }
    let k = pack::prepare(d)?;
    let path = to.to_path_buf();
    d.archive = Some(Job::start(to, move |p| pack::write(k, &path, p).map(Done::Packed)));
    Ok(())
}

/// Ask for a folder, unpack the archive there and open the project in it.
pub fn open(app: &mut App, p: &Path) {
    if app.daw.archive.is_some() {
        app.daw.status = Some("Another archive is being worked on".into());
        return;
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut d = crate::ui::dialog::FileDialog::new().set_title(format!("Unpack {name} into a new folder in…"));
    if let Some(home) = p.parent().filter(|d| d.is_dir()) {
        d = d.set_directory(home);
    }
    let from = p.to_path_buf();
    d.ask(crate::ui::dialog::Kind::Folder, move |app, v| {
        let Some(into) = v.into_iter().next().filter(|_| app.daw.archive.is_none()) else {
            app.daw.status = Some("The project wasn't opened".into());
            return;
        };
        app.daw.archive = Some(Job::start(&from.clone(), move |p| pack::open(&from, &into, p).map(Done::Unpacked)));
        app.daw.unpacking = true;
    });
}

/// Take what is finished, else show how far it is.
pub fn window(app: &mut App, ui: &mut Ui) {
    let Some(job) = &app.daw.archive else { return };
    let unpacking = app.daw.unpacking;
    if let Some(r) = job.poll() {
        // (the status bar of this frame is drawn already)
        ui.ctx().request_repaint();
        let path = job.path.clone();
        app.daw.archive = None;
        app.daw.unpacking = false;
        match r {
            Ok(Done::Packed(left)) => {
                let left: String = left.iter().map(|l| format!(". {l}")).collect();
                app.daw.status = Some(format!("Saved a copy as {}{left}", path.display()));
            }
            Ok(Done::Unpacked(p)) => super::open_project_path(app, &p),
            Err(e) if e.root_cause().to_string() == "cancelled" => app.daw.status = Some("Cancelled".into()),
            Err(e) => app.daw.status = Some(format!("{} failed: {e:#}", if unpacking { "Opening the archive" } else { "Save as archive" })),
        }
        return;
    }
    let (f, name) = (job.progress.fraction(), home_short(&job.path));
    let mut stop = false;
    let mut body = |ui: &mut Ui| {
        ui.set_width((ui.ctx().content_rect().width() - 60.0).clamp(200.0, 380.0));
        ui.add(egui::Label::new(RichText::new(&name).color(pal::text_dim())).truncate());
        ui.add(egui::ProgressBar::new(f).show_percentage());
        stop = ui.button("Cancel").clicked();
    };
    let id = Id::NULL.with("karvus_archive");
    if unpacking {
        // (the project is replaced when it is done: nothing should be changed until then)
        egui::Modal::new(id).show(ui.ctx(), |ui| {
            ui.label(RichText::new("Unpacking").strong());
            body(ui);
        });
    } else {
        egui::Window::new("Saving as archive").id(id).constrain_to(crate::ui::window_bounds(ui.ctx(), id)).collapsible(false).resizable(false).default_pos(ui.ctx().content_rect().center()).pivot(egui::Align2::CENTER_CENTER).show(ui.ctx(), |ui| body(ui));
    }
    if stop {
        job.progress.cancel();
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
}

/// Files that Open project… and drops take besides projects.
pub fn is_archive(p: &Path) -> bool {
    Format::of(p).is_some()
}
