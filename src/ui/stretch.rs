use super::layout::preview_apply;
use super::theme::*;
use super::tune::{pitch_algo_ui, stretch_algo_ui};
use super::widgets::{card, section};
use crate::app::{App, StretchMode};
use crate::dsp::notes::semitones_to_ratio;
use egui::{RichText, Ui};

pub fn panel(app: &mut App, ui: &mut Ui) {
    if app.buf.is_empty() {
        ui.label("Open a sample first.");
        return;
    }
    let (s, e) = app.work_range();
    let sr = app.buf.sample_rate as f64;
    let in_secs = (e - s) as f64 / sr;

    section(ui, "Time stretch");
    card(ui, |ui| {
        let st = &mut app.stretch;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut st.mode, StretchMode::Factor, "Factor");
            ui.selectable_value(&mut st.mode, StretchMode::Seconds, "To length");
            ui.selectable_value(&mut st.mode, StretchMode::Beats, "To beats @ BPM");
        });
        match st.mode {
            StretchMode::Factor => {
                ui.add(egui::Slider::new(&mut st.factor, 0.05..=50.0).logarithmic(true).text("× length"));
                ui.horizontal(|ui| {
                    for f in [0.25, 0.5, 0.75, 1.5, 2.0, 4.0, 8.0] {
                        if ui.small_button(format!("×{f}")).clicked() {
                            st.factor = f;
                        }
                    }
                });
            }
            StretchMode::Seconds => {
                ui.add(egui::DragValue::new(&mut st.seconds).range(0.001..=3600.0).suffix(" s").speed(0.01));
                st.factor = st.seconds / in_secs.max(1e-6);
            }
            StretchMode::Beats => {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut st.beats).range(0.0625..=256.0).suffix(" beats").speed(0.05));
                    ui.label("at");
                    ui.add(egui::DragValue::new(&mut st.bpm).range(20.0..=400.0).suffix(" BPM").speed(0.2));
                });
                ui.horizontal(|ui| {
                    for (l, b) in [("1/16", 0.25), ("1/8", 0.5), ("1/4", 1.0), ("1/2", 2.0), ("1 bar", 4.0), ("2 bars", 8.0)] {
                        if ui.small_button(l).clicked() {
                            st.beats = b;
                        }
                    }
                });
                st.factor = st.beats * 60.0 / st.bpm / in_secs.max(1e-6);
            }
        }
        ui.label(RichText::new(format!("{:.3} s -> {:.3} s  (×{:.4})", in_secs, in_secs * st.factor, st.factor)).color(pal::target()).monospace());
        stretch_algo_ui(ui, &mut st.params, "stretch");
    });
    if let Some(t) = preview_apply(ui, app.job.is_some()) {
        let (f, p) = (app.stretch.factor, app.stretch.params.clone());
        app.spawn_job(&format!("Stretch ×{f:.3}"), t, move |b| Ok((crate::dsp::stretch::stretch(b, f, &p), None)));
    }

    ui.add_space(10.0);
    section(ui, "Pitch shift");
    card(ui, |ui| {
        let st = &mut app.stretch;
        ui.add(egui::Slider::new(&mut st.semis, -48.0..=48.0).text("Semitones").step_by(1.0));
        ui.add(egui::Slider::new(&mut st.cents, -100.0..=100.0).text("Cents"));
        ui.horizontal(|ui| {
            for d in [-12.0, -7.0, -5.0, -1.0, 1.0, 5.0, 7.0, 12.0] {
                if ui.small_button(format!("{d:+}")).clicked() {
                    st.semis = (st.semis + d).clamp(-48.0, 48.0);
                }
            }
            if ui.small_button("0").clicked() {
                st.semis = 0.0;
                st.cents = 0.0;
            }
        });
        let r = semitones_to_ratio(st.semis + st.cents / 100.0);
        ui.label(RichText::new(format!("ratio {:.5}", r)).color(pal::text_dim()).monospace());
        pitch_algo_ui(ui, &mut st.pitch, "ps");
    });
    if let Some(t) = preview_apply(ui, app.job.is_some()) {
        let st = &app.stretch;
        let ratio = semitones_to_ratio(st.semis + st.cents / 100.0);
        let p = st.pitch.clone();
        let label = format!("Pitch {:+.2} st", st.semis + st.cents / 100.0);
        app.spawn_job(&label, t, move |b| Ok((crate::dsp::pitch::shift_constant(b, ratio, &p), None)));
    }
}
