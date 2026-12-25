//! The Voice window: notes played by singing into the audio input.

use super::super::theme::*;
use crate::app::App;
use crate::ui::HintExt;
use crate::voice_in::{calibrated, Route, Voice, PRESETS};
use egui::{vec2, RichText, Sense, Ui};

#[derive(Default)]
pub struct VoiceUi {
    pub open: bool,
    voice: Option<Voice>,
    error: Option<String>,
    /// Being set up: when it began, and the levels of the silence and of the voice.
    setup: Option<(f64, Vec<f32>, Vec<f32>)>,
    told: Option<&'static str>,
    name: String,
}

const QUIET: f64 = 2.0;
const SING: f64 = 4.0;

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.daw.voice.open {
        app.daw.voice.voice = None;
        return;
    }
    let mut open = true;
    let id = egui::Id::NULL.with("karvus_voice");
    egui::Window::new("Voice").id(id).open(&mut open).resizable(false).collapsible(false).default_width(330.0).constrain_to(crate::ui::window_bounds(ui.ctx(), id)).show(ui.ctx(), |ui| body(app, ui));
    app.daw.voice.open = open;
    crate::ui::settings::commit(app, ui);
}

fn body(app: &mut App, ui: &mut Ui) {
    ui.label(RichText::new("Sing or whistle: it plays the selected track like a keyboard (arm it to record). Use headphones.").small().color(pal::text_dim()));
    let v = &mut app.daw.voice;
    let mut on = v.voice.is_some();
    let name = if on { "Listening" } else { "Listen" };
    if ui.toggle_value(&mut on, name).hint("Opens the audio input from Settings").changed() {
        (v.error, v.setup, v.voice) = (None, None, None);
        if let (true, Some(m)) = (on, &app.midi) {
            match Voice::open(app.prefs.midi.voice.clone(), m.player()) {
                Ok(x) => v.voice = Some(x),
                Err(e) => v.error = Some(format!("{e:#}")),
            }
        }
    }
    if let Some(e) = &v.error {
        ui.label(RichText::new(e).color(pal::warn()));
    }
    let s = &mut app.prefs.midi.voice;
    if let Some(x) = &v.voice {
        x.set(s);
        let (level, pitch) = x.now();
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
        let at = |db: f32| r.left() + r.width() * ((db + 80.0) / 80.0).clamp(0.0, 1.0);
        ui.painter().rect_filled(r, cr(2.0), pal::bg());
        ui.painter().rect_filled(egui::Rect::from_min_max(r.min, egui::pos2(at(level), r.bottom())), cr(2.0), if level >= s.gate { pal::accent() } else { pal::text_dim() });
        for db in [s.gate, s.top] {
            ui.painter().vline(at(db), r.y_range(), egui::Stroke::new(lw(1.5), pal::text()));
        }
        let name = pitch.map_or("–".to_string(), |p| format!("{} {:+.0} c", app.convention.midi_to_name(p.round() as i32), (p - p.round()) * 100.0));
        ui.label(RichText::new(name).size(ts(18.0)));
        let t = ui.input(|i| i.time);
        let mut end = false;
        match &mut v.setup {
            Some((t0, quiet, sung)) => {
                let past = t - *t0;
                if past < QUIET {
                    quiet.push(level);
                    ui.label(format!("Be quiet… {:.0}", (QUIET - past).ceil()));
                } else {
                    // (the breath before it doesn't count)
                    if past > QUIET + 0.7 {
                        sung.push(level);
                    }
                    ui.label(format!("Sing as loud as you will… {:.0}", (QUIET + SING - past).ceil()));
                }
                if past > QUIET + SING {
                    v.told = Some(match calibrated(quiet, sung) {
                        Some((g, l)) => {
                            (s.gate, s.top) = (g, l);
                            "Set to your voice"
                        }
                        None => "The voice was hardly louder than the silence: come closer to the microphone, or turn it up",
                    });
                    end = true;
                }
            }
            None => {
                ui.horizontal(|ui| {
                    if ui.button("Fit to my voice").hint("Two seconds of quiet, then sing: sets how loud a note has to be, and how loud the loudest is").clicked() {
                        (v.setup, v.told) = (Some((t, Vec::new(), Vec::new())), None);
                    }
                    if let Some(t) = v.told {
                        ui.label(RichText::new(t).small().color(pal::text_dim()));
                    }
                });
            }
        }
        if end {
            v.setup = None;
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
    }
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        for (name, f) in PRESETS {
            if ui.button(name).clicked() {
                f(s);
            }
        }
    });
    let mut gone = None;
    let own = &mut app.prefs.midi.voice_presets;
    ui.horizontal_wrapped(|ui| {
        for (i, (name, p)) in own.iter().enumerate() {
            let r = ui.button(name).hint("Right-click: remove");
            if r.clicked() {
                *s = p.clone();
            }
            r.context_menu(|ui| {
                if ui.button("Remove").clicked() {
                    gone = Some(i);
                    ui.close();
                }
            });
        }
    });
    if let Some(i) = gone {
        own.remove(i);
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut v.name).hint_text("name").desired_width(120.0));
        let name = v.name.trim().to_string();
        if ui.add_enabled(!name.is_empty(), egui::Button::new("Keep these settings")).clicked() {
            own.retain(|p| p.0 != name);
            own.push((name, s.clone()));
            v.name.clear();
        }
    });
    ui.separator();
    let conv = app.convention;
    egui::Grid::new("voice_grid").num_columns(2).show(ui, |ui| {
        ui.label("A note from");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut s.gate).range(-80.0..=0.0).speed(0.3).max_decimals(0).suffix(" dB")).hint("Quieter is no note");
            ui.label("loudest");
            ui.add(egui::DragValue::new(&mut s.top).range(-60.0..=0.0).speed(0.3).max_decimals(0).suffix(" dB"));
        });
        ui.end_row();
        ui.label("Keys");
        ui.horizontal(|ui| {
            for k in [&mut s.low, &mut s.high] {
                ui.add(egui::DragValue::new(k).range(24..=112).custom_formatter(|v, _| conv.midi_to_name(v as i32))).hint("A narrow range around your voice makes fewer mistakes");
            }
            ui.add(egui::DragValue::new(&mut s.octave).range(-4..=4).prefix("octave "));
        });
        ui.end_row();
        ui.label("New note after");
        ui.add(egui::Slider::new(&mut s.hold, 0.5..=12.0).suffix(" st").logarithmic(true)).hint("How far you can slide before it is another note");
        ui.end_row();
        ui.label("Pitch");
        ui.checkbox(&mut s.bend, "notes follow the voice").hint("Off: each note stays on its key");
        ui.end_row();
        for (what, r) in [("Loudness moves", &mut s.loudness), ("Brightness moves", &mut s.brightness)] {
            ui.label(what);
            ui.horizontal(|ui| {
                for x in Route::ALL {
                    ui.selectable_value(r, x, x.name());
                }
            });
            ui.end_row();
        }
        ui.label("Into the key");
        let mut pull = app.prefs.midi.pull * 100.0;
        if ui.add(egui::Slider::new(&mut pull, 0.0..=100.0).suffix(" %").max_decimals(0)).hint("How far recorded notes are pulled to the nearest note of the key").changed() {
            app.prefs.midi.pull = pull / 100.0;
        }
        ui.end_row();
    });
}
