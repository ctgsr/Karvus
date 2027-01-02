//! The menu entries that turn audio clips into notes and notes into audio clips.

use crate::daw::clipnotes::{Sound, Take};
use crate::daw::DawState;
use crate::ui::HintExt;
use egui::Ui;

/// The entry for a track or some clips that are notes (`midi`) or audio. True once clicked: then
/// call `run`.
pub fn entry(ui: &mut Ui, midi: bool) -> bool {
    let (text, hint) = if midi {
        ("Turn into audio clips", "Each note becomes a clip of the sampler's sample at the note's pitch, on a new track under this one; what was turned is muted. Without a sampler you choose the sound")
    } else {
        ("Turn into notes", "Each clip becomes a note at the pitch it is set to, played by a new sampler track under this one; what was turned is muted")
    };
    ui.button(text).hint(hint).clicked()
}

/// Do it, after asking for a sound if the notes have none.
pub fn run(d: &mut DawState, take: Take, midi: bool) {
    if midi && d.notes_need_a_sound(&take) {
        let exts: Vec<&str> = super::MEDIA_EXT.to_vec();
        crate::ui::dialog::new().set_title("The sound the clips play").add_filter("Audio or video", &exts).add_filter("All files", &["*"]).file_then(move |app, path| {
            let d = &mut app.daw;
            match DawState::load_audio_heard(&path, d.engine.sample_rate(), crate::video::hear::of(&path)) {
                Ok((buf, _)) => {
                    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    said(d, |d| d.notes_to_clips(&take, Some(Sound { buf, name, path: Some(path) })).map(|_| ()));
                }
                Err(e) => d.status = Some(format!("Can't load {}: {e}", path.display())),
            }
        });
        return;
    }
    said(d, |d| if midi { d.notes_to_clips(&take, None) } else { d.clips_to_notes(&take) }.map(|_| ()));
}

fn said(d: &mut DawState, f: impl FnOnce(&mut DawState) -> Result<(), String>) {
    if let Err(e) = f(d) {
        d.status = Some(format!("Nothing was turned: {e}"));
    }
}
