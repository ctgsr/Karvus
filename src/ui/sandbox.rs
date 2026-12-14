//! The Sandbox tab: a stack of non-destructive operations over the sample, with the output's
//! spectrogram and pitch track. Click a step's number to hear and see the sound up to it.

use super::theme::*;
use super::widgets::card;
use super::HintExt as _;
use crate::app::App;
use crate::dsp::notes::Scale;
use crate::dsp::pitch::PitchAlgo;
use crate::dsp::stretch::StretchAlgo;
use crate::sandbox::{Op, Step};
use egui::{pos2, vec2, Color32, RichText, Sense, Ui};

pub fn panel(app: &mut App, ui: &mut Ui) {
    // the sample in the editor, the first time
    if app.sandbox.input.is_none() && !app.buf.is_empty() {
        app.sandbox.set_input(app.buf.clone(), app.video_map.clone());
        // screenshots: a few steps ready
        if std::env::var_os("KARVUS_SANDBOX_DEMO").is_some() && app.sandbox.steps.is_empty() {
            app.sandbox.steps = vec![
                Step { op: Op::Pitch { semis: 3.0, algo: PitchAlgo::Spectral, formants: true }, on: true },
                Step { op: Op::Autotune { scale: Scale::Major, root: 0, amount: 1.0, speed_ms: 30.0 }, on: true },
                Step { op: Op::Reverse, on: false },
            ];
            app.sandbox.upto = 3;
        }
    }
    if app.sandbox.tick() {
        ui.ctx().request_repaint();
    }
    if app.sandbox.busy() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    ui.label(RichText::new("Stack pitch, stretch, autotune, formant, reverse and slice steps over the sample without changing it. Each step's sound is kept, so changing one only redoes what comes after it.").small().color(pal::text_dim()));
    ui.horizontal(|ui| {
        let has = app.sandbox.input.is_some();
        if ui.button(if has { "Take the sample again" } else { "Take the sample" }).hint("Use the sample in the editor (or its selection) as the sandbox's input").clicked() {
            let (buf, map) = match app.selection {
                Some((s, e)) if e > s => (app.buf.slice(s, e), app.video_map.slice(s, e)),
                _ => ((*app.buf).clone(), app.video_map.clone()),
            };
            app.sandbox.set_input(std::sync::Arc::new(buf), map);
        }
        if app.sandbox.busy() {
            ui.spinner();
        }
    });
    if app.sandbox.input.is_none() {
        return;
    }
    display(app, ui);
    ui.horizontal(|ui| {
        let v = app.sandbox.view.as_ref().map(|v| v.audio.clone());
        if ui.add_enabled(v.is_some(), egui::Button::new("Play")).hint("Play the sound up to the chosen step").clicked() {
            if let Some(b) = v {
                let n = b.len();
                app.play_buffer(b, 0, n, 1.0, false);
            }
        }
        if ui.add_enabled(!app.sandbox.steps.is_empty(), egui::Button::new("Apply to the sample")).hint("Replace the sample with the output of every step (Undo brings it back)").clicked() {
            apply(app);
        }
        ui.menu_button("+ Step", |ui| {
            for (name, make) in Op::NEW {
                if ui.button(name).clicked() {
                    let at = app.sandbox.upto.min(app.sandbox.steps.len());
                    app.sandbox.steps.insert(at, Step { op: make(), on: true });
                    app.sandbox.upto = at + 1;
                    ui.close();
                }
            }
        });
    });
    ui.add_space(4.0);
    steps(app, ui);
}

fn apply(app: &mut App) {
    let Some(out) = app.sandbox.output() else { return };
    let map = app.sandbox.output_map(out.len());
    app.push_undo("Sandbox");
    match app.selection {
        Some((s, e)) if e > s && app.sandbox.input.as_ref().is_some_and(|i| i.len() == e - s) => {
            // the input was the selection: put the result in its place
            let mut b = (*app.buf).clone();
            for (c, ch) in b.channels.iter_mut().enumerate() {
                let src = &out.channels[c.min(out.channels.len() - 1)];
                ch.splice(s..e, src.iter().copied());
            }
            if let Some(m) = map {
                app.video_map.splice(s, e, m);
            }
            app.set_buffer(b);
            app.selection = Some((s, s + out.len()));
        }
        _ => {
            if let Some(m) = map {
                app.video_map = m;
            }
            app.set_buffer((*out).clone());
        }
    }
    app.status = "Sandbox applied".into();
}

/// Spectrogram with the pitch track over it, notes on the left.
fn display(app: &mut App, ui: &mut Ui) {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 170.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 3.0, pal::bg_deep());
    let Some(v) = &app.sandbox.view else {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, "rendering…", egui::FontId::proportional(13.0), pal::text_dim());
        return;
    };
    // the spectrogram as a texture, coloured from the background to the waveform colour
    let (lo, hi) = (pal::bg_deep(), pal::wave());
    // uploaded once per rendered view
    let key = std::sync::Arc::as_ptr(&v.audio) as usize;
    let tid = egui::Id::NULL.with("sandbox_spec_tex");
    let tex = match ui.data(|d| d.get_temp::<(usize, egui::TextureHandle)>(tid)) {
        Some((k, t)) if k == key => t,
        _ => {
            let mut px = vec![0u8; v.w * v.h * 4];
            for y in 0..v.h {
                for x in 0..v.w {
                    let t = v.spec[y * v.w + x];
                    let c = lerp(lo, hi, t * t);
                    let i = ((v.h - 1 - y) * v.w + x) * 4;
                    px[i..i + 4].copy_from_slice(&[c.r(), c.g(), c.b(), 255]);
                }
            }
            let img = egui::ColorImage::from_rgba_unmultiplied([v.w, v.h], &px);
            let t = ui.ctx().load_texture("sandbox_spec", img, egui::TextureOptions::LINEAR);
            ui.data_mut(|d| d.insert_temp(tid, (key, t.clone())));
            t
        }
    };
    p.image(tex.id(), rect, egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    // notes on the spectrogram's own axis (log frequency, 40 Hz to half the sample rate), so
    // the pitch line sits on the fundamental's band
    let (lo_hz, hi_hz) = (crate::sandbox::LO_HZ, v.audio.sample_rate as f32 * 0.5);
    let y_of = |m: f32| {
        let hz = 440.0 * 2f32.powf((m - 69.0) / 12.0);
        rect.bottom() - (hz / lo_hz).max(1e-3).ln() / (hi_hz / lo_hz).ln() * rect.height()
    };
    for c in [36, 48, 60, 72, 84, 96, 108] {
        let y = y_of(c as f32);
        if y < rect.top() + 8.0 || y > rect.bottom() {
            continue;
        }
        p.hline(rect.x_range(), y, egui::Stroke::new(1.0, pal::text_dim().gamma_multiply(0.25)));
        p.text(pos2(rect.left() + 3.0, y - 1.0), egui::Align2::LEFT_BOTTOM, app.convention.midi_to_name(c), egui::FontId::proportional(10.0), pal::text_dim());
    }
    let mut prev: Option<(f32, egui::Pos2)> = None;
    for &(f, m) in &v.pitch {
        let pt = pos2(rect.left() + f * rect.width(), y_of(m).clamp(rect.top(), rect.bottom()));
        if let Some((pf, pp)) = prev {
            if f - pf < 0.02 {
                p.line_segment([pp, pt], egui::Stroke::new(2.0, pal::contour()));
            }
        }
        prev = Some((f, pt));
    }
    let secs = v.audio.len() as f32 / v.audio.sample_rate.max(1) as f32;
    p.text(rect.right_top() + vec2(-4.0, 3.0), egui::Align2::RIGHT_TOP, format!("{secs:.2} s"), egui::FontId::proportional(11.0), pal::text());
    if let Some(h) = resp.hover_pos() {
        let hz = lo_hz * (hi_hz / lo_hz).powf((rect.bottom() - h.y) / rect.height());
        let m = 69.0 + 12.0 * (hz / 440.0).log2();
        resp.hint(format!("{:.0} Hz ({}) · {:.2} s", hz, app.convention.midi_to_name(m.round() as i32), (h.x - rect.left()) / rect.width() * secs));
    }
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)) as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

fn steps(app: &mut App, ui: &mut Ui) {
    let sb = &mut app.sandbox;
    // "0": the input itself
    ui.horizontal(|ui| {
        if ui.selectable_label(sb.upto == 0, "0").hint("Hear and see the input").clicked() {
            sb.upto = 0;
        }
        ui.label(RichText::new("Input").color(pal::text_dim()));
    });
    let mut remove = None;
    let mut swap = None;
    let n = sb.steps.len();
    for i in 0..n {
        let listening = sb.upto == i + 1;
        let after = sb.upto <= i;
        card(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.selectable_label(listening, format!("{}", i + 1)).hint("Hear and see the sound up to this step").clicked() {
                    sb.upto = i + 1;
                }
                let s = &mut sb.steps[i];
                ui.checkbox(&mut s.on, "").hint("On / off");
                let col = if after { pal::text_dim() } else { pal::text() };
                ui.label(RichText::new(s.op.name()).strong().color(col));
                ui.label(RichText::new(s.op.summary()).small().color(pal::text_dim()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("×").hint("Remove the step").clicked() {
                        remove = Some(i);
                    }
                    if i + 1 < n && ui.small_button("Down").clicked() {
                        swap = Some(i);
                    }
                    if i > 0 && ui.small_button("Up").clicked() {
                        swap = Some(i - 1);
                    }
                });
            });
            op_ui(ui, i, &mut sb.steps[i].op);
        });
    }
    if let Some(i) = remove {
        sb.steps.remove(i);
        sb.upto = sb.upto.min(sb.steps.len());
    }
    if let Some(i) = swap {
        sb.steps.swap(i, i + 1);
    }
}

fn op_ui(ui: &mut Ui, i: usize, op: &mut Op) {
    let id = ui.scope_id().with(("sandbox_step", i));
    match op {
        Op::Pitch { semis, algo, formants } => {
            ui.add(egui::Slider::new(semis, -24.0..=24.0).step_by(0.01).text("semitones"));
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt(id.with("algo")).selected_text(algo.label()).width(220.0).show_ui(ui, |ui| {
                    for a in PitchAlgo::ALL {
                        ui.selectable_value(algo, a, a.label());
                    }
                });
                ui.checkbox(formants, "Keep formants");
            });
        }
        Op::Stretch { factor, algo } => {
            ui.add(egui::Slider::new(factor, 0.1..=8.0).logarithmic(true).text("× length"));
            egui::ComboBox::from_id_salt(id.with("algo")).selected_text(algo.label()).width(260.0).show_ui(ui, |ui| {
                for a in StretchAlgo::ALL {
                    ui.selectable_value(algo, a, a.label());
                }
            });
        }
        Op::Autotune { scale, root, amount, speed_ms } => {
            ui.horizontal(|ui| {
                const ROOTS: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
                egui::ComboBox::from_id_salt(id.with("root")).selected_text(ROOTS[root.rem_euclid(12) as usize]).width(50.0).show_ui(ui, |ui| {
                    for (k, n) in ROOTS.iter().enumerate() {
                        ui.selectable_value(root, k as i32, *n);
                    }
                });
                egui::ComboBox::from_id_salt(id.with("scale")).selected_text(scale.label()).show_ui(ui, |ui| {
                    for s in Scale::ALL {
                        ui.selectable_value(scale, s, s.label());
                    }
                });
            });
            let mut pct = *amount * 100.0;
            if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).text("% correction")).changed() {
                *amount = pct / 100.0;
            }
            ui.add(egui::Slider::new(speed_ms, 0.0..=400.0).text("ms to reach the note")).hint("0: instant (the robotic hard-tune sound)");
        }
        Op::Formant { semis } => {
            ui.add(egui::Slider::new(semis, -12.0..=12.0).step_by(0.1).text("semitones")).hint("Up: smaller, brighter (chipmunk timbre); down: bigger, darker. The pitch stays");
        }
        Op::Reverse => {}
        Op::Slice { start, end } => {
            let (mut a, mut b) = (*start * 100.0, *end * 100.0);
            let r1 = ui.add(egui::Slider::new(&mut a, 0.0..=100.0).text("% start"));
            let r2 = ui.add(egui::Slider::new(&mut b, 0.0..=100.0).text("% end"));
            if r1.changed() || r2.changed() {
                *start = (a / 100.0).min(b / 100.0 - 0.001).max(0.0);
                *end = (b / 100.0).max(*start + 0.001).min(1.0);
            }
        }
    }
}
