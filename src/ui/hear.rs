//! Choosing what to hear of a file with surround sound or several sound tracks (`video::hear`):
//! two lists beside the file's name, or a menu. Nothing shows for other files.

use super::HintExt as _;
use crate::video::hear::{self, Hear, Track};
use egui::Ui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Files looked into (None: on its way).
type Known = HashMap<PathBuf, Option<Arc<Vec<Track>>>>;
static KNOWN: parking_lot::Mutex<Option<Known>> = parking_lot::Mutex::new(None);

/// The sound tracks of a file, once they are known: the first look happens in the background.
pub fn tracks(ctx: &egui::Context, path: &Path) -> Option<Arc<Vec<Track>>> {
    let mut known = KNOWN.lock();
    let known = known.get_or_insert_default();
    if let Some(t) = known.get(path) {
        return t.clone();
    }
    known.insert(path.to_path_buf(), None);
    let (p, ctx) = (path.to_path_buf(), ctx.clone());
    std::thread::spawn(move || {
        let t = Arc::new(crate::video::media::probe(&p).map(|i| i.tracks).unwrap_or_default());
        KNOWN.lock().get_or_insert_default().insert(p, Some(t));
        ctx.request_repaint();
    });
    None
}

/// The file may be another one than last time: look again.
pub fn forget(path: &Path) {
    if let Some(k) = KNOWN.lock().as_mut() {
        k.retain(|p, t| p != path || t.is_none());
    }
}

fn named(tracks: &[Track], i: usize) -> String {
    let l = tracks.get(i).map(|t| t.label()).unwrap_or_default();
    if l.is_empty() { format!("Track {}", i + 1) } else { format!("{}: {l}", i + 1) }
}

/// The lists, if there is something to choose. Gives a new choice.
pub fn pick(ui: &mut Ui, path: &Path, now: Hear) -> Option<Hear> {
    let t = tracks(ui.ctx(), path)?;
    if !hear::has_choice(&t) {
        return None;
    }
    let mut new = now;
    let at = now.index(&t);
    if t.len() > 1 {
        egui::ComboBox::from_id_salt(("hear_track", path)).width(110.0).selected_text(named(&t, at)).truncate().show_ui(ui, |ui| {
            for i in 0..t.len().min(u16::MAX as usize - 1) {
                if ui.selectable_label(i == at, named(&t, i)).clicked() && i != at {
                    let part = if t[i].parts().contains(&now.part) { now.part } else { Default::default() };
                    new = Hear { track: i as u16 + 1, part };
                }
            }
        })
        .response
        .hint("The file has several sound tracks: which one to take sounds from");
    }
    let parts = t.get(at).map(|t| t.parts()).unwrap_or_default();
    if parts.len() > 1 {
        egui::ComboBox::from_id_salt(("hear_part", path)).width(130.0).selected_text(now.part.label()).truncate().show_ui(ui, |ui| {
            for p in parts {
                if ui.selectable_label(p == now.part, p.label()).hint(p.hint()).clicked() {
                    new.part = p;
                }
            }
        })
        .response
        .hint("The file has surround sound: which speakers to hear. Speech is mostly in the centre");
    }
    (new != now).then_some(new)
}

/// The same as a menu, for what doesn't remember its choice.
pub fn menu(ui: &mut Ui, path: &Path) -> Option<Hear> {
    let t = tracks(ui.ctx(), path)?;
    if !hear::has_choice(&t) {
        return None;
    }
    let mut new = None;
    ui.menu_button("Sound of the file", |ui| {
        for (i, x) in t.iter().enumerate().take(u16::MAX as usize - 1) {
            if t.len() > 1 {
                ui.label(egui::RichText::new(named(&t, i)).small().color(super::theme::pal::text_dim()));
            }
            for p in x.parts() {
                if ui.button(p.label()).hint(p.hint()).clicked() {
                    new = Some(Hear { track: i as u16 + 1, part: p });
                    ui.close();
                }
            }
        }
    })
    .response
    .hint("Hear another sound track of its file, or only some of its speakers (speech is mostly in the centre)");
    new
}
