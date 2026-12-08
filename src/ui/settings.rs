use super::theme::*;
use super::widgets::{card, combo, section};
use crate::app::App;
use crate::audio::WavFormat;
use crate::dsp::notes::OctaveConvention;
use egui::{RichText, Ui};

pub fn panel(app: &mut App, ui: &mut Ui) {
    section(ui, "Note naming");
    card(ui, |ui| {
        let mut i = OctaveConvention::ALL.iter().position(|c| *c == app.convention).unwrap_or(0);
        let labels: Vec<&str> = OctaveConvention::ALL.iter().map(|c| c.label()).collect();
        if combo(ui, "conv", &mut i, &labels) {
            // keep the same target pitch when switching naming
            let midi = app.convention.note_to_midi(app.tune.pitch_class, app.tune.octave);
            app.convention = OctaveConvention::ALL[i];
            app.tune.octave = app.convention.midi_octave(midi);
        }
        ui.label(RichText::new("YTPMV tip: FL Studio's sampler root is \"C5\" = middle C (261.63 Hz). In scientific naming that same note is C4.").small().color(TEXT_DIM));
    });
    section(ui, "Export");
    card(ui, |ui| {
        let mut i = WavFormat::ALL.iter().position(|f| *f == app.export_format).unwrap_or(1);
        let labels: Vec<&str> = WavFormat::ALL.iter().map(|f| f.label()).collect();
        ui.horizontal(|ui| {
            ui.label("WAV format");
            if combo(ui, "fmt", &mut i, &labels) {
                app.export_format = WavFormat::ALL[i];
            }
        });
        ui.checkbox(&mut app.tune.write_root, "Embed root note + loop points (smpl chunk)");
        if let Some(r) = app.meta.root_note {
            ui.horizontal(|ui| {
                ui.label(format!("Current root note: {} ({:+.0}c)", app.convention.midi_to_name(r as i32), app.meta.fine_cents));
                if ui.small_button("clear").clicked() {
                    app.meta.root_note = None;
                }
            });
        }
    });
    section(ui, "Audio");
    card(ui, |ui| {
        match &app.player {
            Some(p) => ui.label(format!("Output: {} at {} Hz", p.device_name, p.device_rate)),
            None => ui.label(RichText::new(app.player_error.clone().unwrap_or_default()).color(WARN)),
        };
        if let Some(p) = &app.player {
            let mut s = p.state.lock();
            let mut i = crate::dsp::resample::Interp::ALL.iter().position(|x| *x == s.interp).unwrap_or(2);
            let labels: Vec<&str> = crate::dsp::resample::Interp::ALL.iter().map(|a| a.label()).collect();
            ui.horizontal(|ui| {
                ui.label("Audition interpolation");
                if combo(ui, "pinterp", &mut i, &labels) {
                    s.interp = crate::dsp::resample::Interp::ALL[i];
                }
            });
        }
        if ui.button("Reconnect audio device").clicked() {
            app.player = None;
            match crate::playback::Player::new() {
                Ok(p) => {
                    app.player = Some(p);
                    app.player_error = None;
                }
                Err(e) => app.player_error = Some(format!("Audio output unavailable: {e}")),
            }
        }
    });
    section(ui, "Keyboard");
    card(ui, |ui| {
        ui.checkbox(&mut app.keyboard_enabled, "Computer keyboard plays the sample (Z–M, Q–I rows)");
        ui.label(RichText::new("Keys transpose the sample relative to its root note (stored root, else detected pitch), so you hear it the way a sampler would play it.").small().color(TEXT_DIM));
    });
    section(ui, "Shortcuts");
    card(ui, |ui| {
        for (k, d) in [
            ("Space", "Play / stop (selection if any)"),
            ("Click / drag", "Set cursor / select"),
            ("Shift+click", "Extend selection"),
            ("Double-click", "Select all"),
            ("Wheel, pinch", "Zoom   ·   Shift+wheel: scroll   ·   Right-drag: pan"),
            ("Ctrl+Z / Ctrl+Shift+Z", "Undo / redo"),
            ("Ctrl+X C V", "Cut / copy / paste"),
            ("Del", "Delete selection"),
            ("Ctrl+T", "Crop to selection"),
            ("Ctrl+O / Ctrl+S", "Open / save"),
            ("Esc", "Clear selection, stop"),
        ] {
            ui.horizontal(|ui| {
                ui.add_sized([150.0, 16.0], egui::Label::new(RichText::new(k).monospace().color(ACCENT)));
                ui.label(d);
            });
        }
    });
}
