//! Tune tab: time stretch after tuning, and the clean-up stage (smart low cut, cleanliness,
//! a per-harmonic limiter drawn as a graph of the sound's harmonics, normalize).

use crate::ui::HintExt as _;
use super::theme::*;
use super::widgets::{card, section};
use crate::app::App;
use crate::dsp::clean::{Harmonics, MAX_HARMONICS};
use egui::{pos2, vec2, Color32, RichText, Sense, Stroke, Ui};

#[derive(Default)]
pub struct CleanUi {
    /// Harmonics of the current sound, for (buffer generation, selection, f0 in mHz).
    harmonics: Option<((u64, Option<(usize, usize)>, i64), Harmonics)>,
    drag: Option<usize>,
}

const DB_TOP: f32 = 6.0;
const DB_BOTTOM: f32 = -84.0;

pub fn panel(app: &mut App, ui: &mut Ui) {
    section(ui, "4 · Stretch & clean up");
    card(ui, |ui| {
        let s = &mut app.tune.settings;
        ui.horizontal(|ui| {
            ui.label("Time stretch");
            ui.add(egui::DragValue::new(&mut s.stretch).range(0.25..=4.0).speed(0.005).suffix("×").fixed_decimals(3));
            if ui.small_button("1×").clicked() {
                s.stretch = 1.0;
            }
        });
        if (s.stretch - 1.0).abs() > 1e-6 {
            super::tune::stretch_algo_ui(ui, &mut s.stretch_params, "tune_st");
        }
        ui.separator();
        let c = &mut s.cleanup;
        ui.add(egui::Slider::new(&mut c.low_cut, 0.0..=100.0).text("Smart low cut").suffix(" %"))
            .hint("High-pass under the lowest fundamental: 0 = off, 100 = just under it");
        ui.add(egui::Slider::new(&mut c.cleanliness, 0.0..=100.0).text("Cleanliness").suffix(" %"))
            .hint("Keeps narrow bands around each harmonic and lets the noise between them fall away. The top of the spectrum is spared more at low settings.");
        ui.checkbox(&mut c.normalize, "Normalize to -0.1 dBFS");
        ui.checkbox(&mut c.limiter, "Harmonic limiter");
    });
    if app.tune.settings.cleanup.limiter {
        limiter_card(app, ui);
    }
}

fn limiter_card(app: &mut App, ui: &mut Ui) {
    let f0 = app
        .tune
        .analysis
        .as_ref()
        .and_then(|a| a.target_hz.filter(|_| app.tune.settings.correction != crate::dsp::tune::Correction::RootNoteOnly).or(a.source_hz));
    card(ui, |ui| {
        ui.label(RichText::new("Each bar is a harmonic's loudest level in the current sound; drag its handle down to set a ceiling. Double-click resets one.").small().color(pal::text_dim()));
        let Some(f0) = f0 else {
            ui.label(RichText::new("No pitch: analyse the sound first.").color(pal::warn()));
            return;
        };
        let key = (app.generation, app.selection, (f0 * 1000.0) as i64);
        if app.tune.clean.harmonics.as_ref().map(|(k, _)| *k != key).unwrap_or(true) {
            let buf = app.work_buf();
            let h = crate::dsp::clean::harmonic_analysis(&buf.mono(), buf.sample_rate, f0);
            app.tune.clean.harmonics = Some((key, h));
        }
        let c = &mut app.tune.settings.cleanup;
        c.offsets.resize(MAX_HARMONICS, 0.0);
        let Some((_, h)) = &app.tune.clean.harmonics else { return };
        let drag = &mut app.tune.clean.drag;
        graph(ui, h, &mut c.offsets, drag);
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut c.limit_amount, 0.0..=100.0).text("Compression amount"));
            let (knee, rel) = crate::dsp::clean::limiter_shape(c.limit_amount);
            ui.label(RichText::new(format!("knee {knee:.1} dB · release {rel:.0} ms")).small().color(pal::text_dim()));
        });
        if ui.button("Reset all").clicked() {
            c.offsets.iter_mut().for_each(|o| *o = 0.0);
        }
    });
}

fn graph(ui: &mut Ui, h: &Harmonics, offsets: &mut [f32], drag: &mut Option<usize>) {
    let w = ui.available_width().min(720.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 200.0), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, pal::bg());
    let y_of = |db: f32| rect.top() + (DB_TOP - db.clamp(DB_BOTTOM, DB_TOP)) / (DB_TOP - DB_BOTTOM) * rect.height();
    let db_of = |y: f32| DB_TOP - (y - rect.top()) / rect.height() * (DB_TOP - DB_BOTTOM);
    for db in (-80..=0).step_by(20) {
        let y = y_of(db as f32);
        p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0, pal::text_dim().gamma_multiply(0.2)));
        p.text(pos2(rect.left() + 3.0, y - 1.0), egui::Align2::LEFT_BOTTOM, format!("{db}"), egui::FontId::proportional(9.0), pal::text_dim());
    }
    let n = h.peak_db.len().max(1);
    // the average spectrum, on the same harmonic axis (x = frequency / f0)
    let max_h = n as f64 + 0.5;
    let x_of_hz = |hz: f64| rect.left() + ((hz / h.f0 - 0.5) / max_h) as f32 * rect.width();
    let pts: Vec<egui::Pos2> = h
        .spectrum_db
        .iter()
        .enumerate()
        .map(|(k, db)| (k as f64 * h.bin_hz, *db))
        .filter(|(hz, _)| *hz >= h.f0 * 0.5 && *hz <= h.f0 * (max_h + 0.5))
        .map(|(hz, db)| pos2(x_of_hz(hz), y_of(db)))
        .collect();
    if pts.len() > 1 {
        p.add(egui::Shape::line(pts, Stroke::new(1.0, pal::wave().gamma_multiply(0.5))));
    }
    let x_of = |i: usize| x_of_hz((i + 1) as f64 * h.f0);
    let handle = |i: usize, offsets: &[f32]| pos2(x_of(i), y_of(h.peak_db[i] + offsets[i]));
    // pick
    if resp.drag_started() || resp.double_clicked() {
        if let Some(at) = ui.input(|i| i.pointer.press_origin()) {
            *drag = (0..h.peak_db.len()).min_by(|a, b| handle(*a, offsets).distance(at).total_cmp(&handle(*b, offsets).distance(at))).filter(|i| (x_of(*i) - at.x).abs() < 14.0);
        }
    }
    if resp.double_clicked() {
        if let Some(i) = drag.take() {
            offsets[i] = 0.0;
        }
    } else if resp.dragged() {
        if let (Some(i), Some(pos)) = (*drag, resp.interact_pointer_pos()) {
            offsets[i] = (db_of(pos.y) - h.peak_db[i]).clamp(-48.0, 0.0);
        }
    }
    if resp.drag_stopped() {
        *drag = None;
    }
    for i in 0..h.peak_db.len() {
        let x = x_of(i);
        let top = y_of(h.peak_db[i]);
        p.line_segment([pos2(x, rect.bottom()), pos2(x, top)], Stroke::new(5.0, pal::accent().gamma_multiply(0.45)));
        let rms = y_of(h.rms_db[i]);
        p.line_segment([pos2(x - 4.0, rms), pos2(x + 4.0, rms)], Stroke::new(1.0, pal::text_dim()));
        let hp = handle(i, offsets);
        if offsets[i] < -0.01 {
            p.line_segment([pos2(x, top), hp], Stroke::new(5.0, Color32::from_rgb(220, 80, 80).gamma_multiply(0.7)));
            p.text(hp + vec2(7.0, 0.0), egui::Align2::LEFT_CENTER, format!("{:.1}", offsets[i]), egui::FontId::proportional(9.0), pal::text());
        }
        p.circle_filled(hp, if *drag == Some(i) { 6.0 } else { 4.5 }, pal::target());
        p.text(pos2(x, rect.bottom() - 2.0), egui::Align2::CENTER_BOTTOM, format!("{}", i + 1), egui::FontId::proportional(9.0), pal::text());
    }
}
