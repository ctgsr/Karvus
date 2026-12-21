//! Panels for Karvus's built-in devices: knobs, toggles and choices generated from each
//! device's parameter table, plus device-specific displays (meters, curves). Everything
//! goes through the lock-free `Shared`, never the plugin mutex.

use crate::ui::HintExt as _;
use crate::dsp::effects::PK;
use crate::dsp::rt::gain_to_db;
use crate::dsp::rt::biquad_db;
use crate::plugins::builtin::{analysis, comp, eq, filter, from_norm, gate, limiter, modfx, to_norm, utility, Shared};
use crate::ui::theme::*;
use crate::ui::widgets::knob;
use egui::{pos2, vec2, Color32, Pos2, Rect, RichText, Sense, Stroke, Ui};

/// Presets of a device: pick one (factory first, then yours), save the current settings
/// under a name, delete your own.
pub fn preset_bar(ui: &mut Ui, sh: &Shared, id: &str) {
    let key = ui.scope_id().with(("preset_name", id));
    let mut name: String = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Preset").small().color(pal::text_dim()));
        let current: Option<String> = ui.data(|d| d.get_temp(key.with("cur")));
        egui::ComboBox::from_id_salt(key.with("combo")).width(170.0).selected_text(current.clone().unwrap_or("Choose…".into())).show_ui(ui, |ui| {
            let list = crate::presets::device_presets(sh.desc.id);
            if list.is_empty() {
                ui.label(RichText::new("No presets yet: save one").small().color(pal::text_dim()));
            }
            let mut delete = None;
            let mut user_header = false;
            for p in list {
                if p.user && !user_header {
                    ui.separator();
                    ui.label(RichText::new("Yours").small().color(pal::text_dim()));
                    user_header = true;
                }
                ui.horizontal(|ui| {
                    if ui.selectable_label(current.as_deref() == Some(p.name.as_str()), &p.name).clicked() {
                        crate::presets::apply_device(sh, &p);
                        ui.data_mut(|d| d.insert_temp(key.with("cur"), p.name.clone()));
                    }
                    if p.user && ui.small_button("×").hint("Delete this preset").clicked() {
                        delete = Some(p.name.clone());
                    }
                });
            }
            if let Some(n) = delete {
                let _ = crate::presets::delete_device(sh.desc.id, &n);
            }
        });
        ui.add(egui::TextEdit::singleline(&mut name).hint_text("new preset name").desired_width(120.0));
        if ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Save")).hint("Save these settings as a preset").clicked() {
            match crate::presets::save_device(sh, &name) {
                Ok(()) => {
                    ui.data_mut(|d| d.insert_temp(key.with("cur"), name.trim().to_string()));
                    name.clear();
                }
                Err(e) => ui.data_mut(|d| {
                    d.insert_temp(key.with("err"), format!("{e:#}"));
                }),
            }
        }
    });
    if let Some(e) = ui.data(|d| d.get_temp::<String>(key.with("err"))) {
        ui.label(RichText::new(e).small().color(pal::warn()));
    }
    ui.data_mut(|d| d.insert_temp(key, name));
}

/// The whole panel of one device instance. `id` must be unique per instance.
pub fn panel(ui: &mut Ui, sh: &Shared, id: &str) {
    let d = sh.desc;
    ui.label(RichText::new(d.help).small().color(pal::text_dim()));
    ui.add_space(4.0);
    ui.push_id(id, |ui| {
        match d.id {
            "karvus.eq" => eq_panel(ui, sh),
            "karvus.compressor" => {
                ui.horizontal_top(|ui| {
                    comp_graph(ui, sh);
                    gr_meter(ui, sh, comp::METER_GR, 24.0);
                    level_meters(ui, sh, &[(comp::METER_IN, "In"), (comp::METER_OUT, "Out")]);
                    ui.vertical(|ui| params(ui, sh));
                });
            }
            "karvus.limiter" => {
                ui.horizontal_top(|ui| {
                    gr_meter(ui, sh, limiter::METER_GR, 24.0);
                    level_meters(ui, sh, &[(limiter::METER_OUT, "Out")]);
                    ui.vertical(|ui| params(ui, sh));
                });
            }
            "karvus.gate" => {
                ui.horizontal_top(|ui| {
                    level_meters(ui, sh, &[(gate::METER_IN, "In")]);
                    gate_light(ui, sh);
                    ui.vertical(|ui| params(ui, sh));
                });
            }
            "karvus.filter" => {
                filter_graph(ui, sh);
                params(ui, sh);
            }
            "karvus.phaser" => {
                phaser_graph(ui, sh);
                params(ui, sh);
            }
            "karvus.spectrum" => {
                spectrum_panel(ui, sh);
                params(ui, sh);
            }
            "karvus.scope" => {
                scope_panel(ui, sh);
                params(ui, sh);
            }
            "karvus.tuner" => {
                ui.horizontal_top(|ui| {
                    tuner_panel(ui, sh);
                    ui.vertical(|ui| params(ui, sh));
                });
            }
            "karvus.tremolo" | "karvus.autopan" => {
                ui.horizontal_top(|ui| {
                    lfo_dot(ui, sh);
                    ui.vertical(|ui| params(ui, sh));
                });
            }
            "karvus.loudness" => super::devpanel::loudness_panel(ui, sh),
            "karvus.correlation" => super::devpanel::correlation_panel(ui, sh),
            _ if super::devpanel::wants(d) => super::devpanel::panel(ui, sh),
            _ => {
                ui.horizontal_top(|ui| {
                    if d.id == "karvus.utility" {
                        level_meters(ui, sh, &[(utility::METER_L, "L"), (utility::METER_R, "R")]);
                    }
                    ui.vertical(|ui| params(ui, sh));
                });
            }
        }
    });
    // meters and displays move on their own
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

/// Generic controls for every parameter: knobs for numbers, buttons for toggles, combos
/// for choices.
pub fn params(ui: &mut Ui, sh: &Shared) {
    let d = sh.desc;
    // a free time / rate does nothing while the device is synced to the tempo
    let synced = |sync: &str| d.params.iter().position(|p| p.name == sync).map(|i| sh.get(i) > 0.5).unwrap_or(false);
    let hidden = |name: &str| match name {
        "Time" | "Rate" => synced("Sync"),
        "LFO rate" => synced("LFO sync"),
        _ => false,
    };
    ui.horizontal_wrapped(|ui| {
        for (i, p) in d.params.iter().enumerate() {
            if matches!(p.kind, PK::Lin(_) | PK::Log(_) | PK::Int | PK::Text(_) | PK::Shown(_)) && !hidden(p.name) {
                param_knob(ui, sh, i);
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        for i in 0..d.params.len() {
            switch(ui, sh, i);
        }
    });
}

/// A toggle button or a choice combo for parameter `i` (nothing for numbers).
pub fn switch(ui: &mut Ui, sh: &Shared, i: usize) {
    switch_as(ui, sh, i, sh.desc.params[i].name)
}

/// `switch` with its own label.
pub fn switch_as(ui: &mut Ui, sh: &Shared, i: usize, label: &str) {
    let p = &sh.desc.params[i];
    match p.kind {
        PK::Toggle => {
            let on = sh.get(i) > 0.5;
            if ui.add(egui::Button::new(RichText::new(label).small()).selected(on)).clicked() {
                sh.set(i, if on { 0.0 } else { 1.0 });
            }
        }
        PK::Choice(opts) => {
            ui.label(RichText::new(label).small().color(pal::text_dim()));
            let mut c = sh.get(i).round() as usize;
            let before = c;
            egui::ComboBox::from_id_salt(("bi_choice", i)).selected_text(opts.get(c).copied().unwrap_or("?")).show_ui(ui, |ui| {
                for (k, o) in opts.iter().enumerate() {
                    ui.selectable_value(&mut c, k, *o);
                }
            });
            if c != before {
                sh.set(i, c as f32);
            }
        }
        _ => {}
    }
}

/// One knob bound to parameter `i`.
pub fn param_knob(ui: &mut Ui, sh: &Shared, i: usize) -> egui::Response {
    param_knob_as(ui, sh, i, sh.desc.params[i].name)
}

/// `param_knob` with its own label (a short one inside a titled card).
pub fn param_knob_as(ui: &mut Ui, sh: &Shared, i: usize, label: &str) -> egui::Response {
    let p = &sh.desc.params[i];
    let text = |v: f32| crate::plugins::builtin::value_text(p, v);
    match p.kind {
        // log over a range starting at 0 has no plain log knob: work in normalised units
        PK::Log(_) if p.min <= 0.0 => {
            let mut t = sh.norm(i);
            let r = knob(ui, &mut t, 0.0, 1.0, to_norm(p, p.default), false, label, |t| text(from_norm(p, t)));
            if r.changed() {
                sh.set_norm(i, t);
            }
            r
        }
        _ => {
            let mut v = sh.get(i) as f64;
            let r = knob(ui, &mut v, p.min as f64, p.max as f64, p.default as f64, matches!(p.kind, PK::Log(_)), label, |v| text(v as f32));
            if r.changed() {
                sh.set(i, v as f32);
            }
            r
        }
    }
}

/// Vertical peak meters (-60..+6 dB) for the given meter slots.
pub fn level_meters(ui: &mut Ui, sh: &Shared, slots: &[(usize, &str)]) {
    let h = 110.0;
    let w = 12.0;
    let (rect, _) = ui.allocate_exact_size(vec2(slots.len() as f32 * (w + 4.0) + 4.0, h + 14.0), Sense::hover());
    let p = ui.painter();
    let y_of = |db: f32| rect.top() + h * (1.0 - ((db + 60.0) / 66.0).clamp(0.0, 1.0));
    for (k, (slot, label)) in slots.iter().enumerate() {
        let x = rect.left() + 2.0 + k as f32 * (w + 4.0);
        let bar = egui::Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(x + w, rect.top() + h));
        p.rect_filled(bar, 2.0, pal::bg_deep());
        let db = gain_to_db(sh.take_meter(*slot, 0.85));
        let top = y_of(db);
        let col = if db > 0.0 { Color32::from_rgb(240, 80, 80) } else if db > -6.0 { pal::warn() } else { pal::good() };
        p.rect_filled(egui::Rect::from_min_max(egui::pos2(x, top), bar.right_bottom()), 2.0, col);
        p.line_segment([egui::pos2(x, y_of(0.0)), egui::pos2(x + w, y_of(0.0))], Stroke::new(1.0, pal::text_dim()));
        p.text(egui::pos2(x + w * 0.5, rect.top() + h + 7.0), egui::Align2::CENTER_CENTER, *label, egui::FontId::proportional(10.0), pal::text_dim());
    }
}

// ---------------------------------------------------------------- graphs

const F_MIN: f32 = 20.0;
const F_MAX: f32 = 20000.0;

pub(super) fn x_of_f(r: Rect, f: f32) -> f32 {
    r.left() + r.width() * ((f.max(F_MIN) / F_MIN).ln() / (F_MAX / F_MIN).ln())
}
pub(super) fn f_of_x(r: Rect, x: f32) -> f32 {
    F_MIN * (F_MAX / F_MIN).powf(((x - r.left()) / r.width()).clamp(0.0, 1.0))
}

/// Frequency grid (100 Hz, 1 kHz, 10 kHz and the steps between) and dB lines.
pub(super) fn freq_grid(ui: &Ui, r: Rect, db_range: f32) {
    let p = ui.painter_at(r);
    p.rect_filled(r, 4.0, pal::bg_deep());
    for dec in [10.0f32, 100.0, 1000.0, 10000.0] {
        for k in 1..10 {
            let f = dec * k as f32;
            if !(F_MIN..=F_MAX).contains(&f) {
                continue;
            }
            let x = x_of_f(r, f);
            let strong = k == 1;
            p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_gray(if strong { 48 } else { 30 })));
            if strong {
                let t = if f >= 1000.0 { format!("{}k", f / 1000.0) } else { format!("{f}") };
                p.text(pos2(x + 3.0, r.bottom() - 2.0), egui::Align2::LEFT_BOTTOM, t, egui::FontId::proportional(9.0), pal::text_dim());
            }
        }
    }
    let step = if db_range > 18.0 { 12.0 } else { 6.0 };
    let steps = (db_range / step).floor() as i32;
    for k in -steps..=steps {
        let db = k as f32 * step;
        let y = r.center().y - r.height() * 0.5 * db / db_range;
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, Color32::from_gray(if db == 0.0 { 60 } else { 30 })));
        if db != 0.0 {
            p.text(pos2(r.left() + 3.0, y), egui::Align2::LEFT_CENTER, format!("{db:+}"), egui::FontId::proportional(9.0), pal::text_dim());
        }
    }
}

/// A curve over frequency, `db_of(f)`, drawn across `r`.
pub(super) fn freq_curve(ui: &Ui, r: Rect, db_range: f32, col: Color32, w: f32, db_of: impl Fn(f32) -> f32) {
    let pts: Vec<Pos2> = (0..=r.width() as usize)
        .map(|i| {
            let x = r.left() + i as f32;
            let db = db_of(f_of_x(r, x)).clamp(-db_range * 1.5, db_range * 1.5);
            pos2(x, r.center().y - r.height() * 0.5 * db / db_range)
        })
        .collect();
    ui.painter_at(r).add(egui::Shape::line(pts, Stroke::new(w, col)));
}

/// The live spectrum of the device's scope ring, smoothed over frames.
fn spectrum(ui: &Ui, r: Rect, sh: &Shared, key: egui::Id) {
    let Some(sc) = &sh.scope else { return };
    let n = 4096.min(sc.len());
    let mut x = vec![0.0f32; n];
    sc.read(&mut x);
    let win = crate::dsp::fft::hann(n);
    for (v, w) in x.iter_mut().zip(&win) {
        *v *= w;
    }
    let mut fft = crate::dsp::fft::Fft::new(n);
    let mut spec = vec![crate::dsp::fft::C32::new(0.0, 0.0); fft.bins()];
    fft.forward(&x, &mut spec);
    let sr = sh.sample_rate();
    let cols = r.width() as usize + 1;
    let mut cur = vec![-120.0f32; cols];
    for (i, c) in cur.iter_mut().enumerate() {
        let f0 = f_of_x(r, r.left() + i as f32 - 0.5);
        let f1 = f_of_x(r, r.left() + i as f32 + 0.5);
        let (b0, b1) = ((f0 / sr * n as f32) as usize, ((f1 / sr * n as f32).ceil() as usize).max((f0 / sr * n as f32) as usize + 1));
        let m = spec[b0.min(spec.len() - 1)..b1.min(spec.len())].iter().map(|z| z.norm()).fold(0.0f32, f32::max);
        // hann window halves the amplitude; scale so a full-scale sine reads about 0 dB
        *c = 20.0 * (m * 4.0 / n as f32).max(1e-7).log10();
    }
    let mut prev: Vec<f32> = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    if prev.len() != cols {
        prev = cur.clone();
    }
    for (p, c) in prev.iter_mut().zip(&cur) {
        *p = if *c > *p { *c } else { *p * 0.85 + *c * 0.15 };
    }
    ui.data_mut(|d| d.insert_temp(key, prev.clone()));
    // -90..0 dBFS over the whole height
    let pts: Vec<Pos2> = prev.iter().enumerate().map(|(i, db)| pos2(r.left() + i as f32, r.bottom() - r.height() * ((db + 90.0) / 90.0).clamp(0.0, 1.0))).collect();
    ui.painter_at(r).add(egui::Shape::line(pts, Stroke::new(1.0, Color32::from_rgba_unmultiplied(86, 214, 255, 90))));
}

const BAND_COLS: [Color32; 8] = [
    Color32::from_rgb(255, 99, 132),
    Color32::from_rgb(255, 160, 60),
    Color32::from_rgb(250, 220, 80),
    Color32::from_rgb(120, 230, 140),
    Color32::from_rgb(86, 214, 255),
    Color32::from_rgb(120, 140, 255),
    Color32::from_rgb(190, 120, 255),
    Color32::from_rgb(255, 120, 220),
];

fn is_cut(ty: usize) -> bool {
    ty >= 3
}

fn eq_panel(ui: &mut Ui, sh: &Shared) {
    let sel_key = ui.scope_id().with("eq_sel");
    let drag_key = ui.scope_id().with("eq_drag");
    let mut sel: usize = ui.data(|d| d.get_temp(sel_key)).unwrap_or(2);
    let w = ui.available_width().max(300.0);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 200.0), Sense::click_and_drag());
    const RANGE: f32 = 24.0;
    let sr = sh.sample_rate();
    let p = sh.values();
    let y_of = |db: f32| r.center().y - r.height() * 0.5 * db / RANGE;
    let db_of_y = |y: f32| ((r.center().y - y) / (r.height() * 0.5) * RANGE).clamp(-RANGE, RANGE);
    let dot = |b: usize| -> Pos2 {
        let o = b * eq::PER_BAND;
        let ty = p[o + eq::TYPE].round() as usize;
        let g = if is_cut(ty) { 0.0 } else { p[o + eq::GAIN] };
        pos2(x_of_f(r, p[o + eq::FREQ]), y_of(g))
    };
    freq_grid(ui, r, RANGE);
    spectrum(ui, r, sh, ui.scope_id().with("eq_spec"));
    for b in 0..eq::BANDS {
        if let Some((c, n)) = eq::band_filter(&p, b, sr) {
            let col = BAND_COLS[b].gamma_multiply(0.35);
            freq_curve(ui, r, RANGE, col, 1.0, |f| biquad_db(c, f, sr) * n as f32);
        }
    }
    freq_curve(ui, r, RANGE, pal::accent(), 2.0, |f| eq::response_db(&p, f, sr) + p[eq::OUTPUT]);
    let on = |b: usize| p[b * eq::PER_BAND + eq::ON] > 0.5;
    let near = |pos: Pos2| (0..eq::BANDS).filter(|&b| on(b)).map(|b| (b, dot(b).distance(pos))).filter(|(_, d)| *d < 12.0).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(b, _)| b);
    let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
    // press: grab a dot (hit-tested at the press position)
    if resp.drag_started() {
        let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or_default();
        let grabbed = near(origin);
        if let Some(b) = grabbed {
            sel = b;
        }
        ui.data_mut(|d| d.insert_temp(drag_key, grabbed));
    }
    if resp.dragged() {
        if let (Some(Some(b)), Some(pos)) = (ui.data(|d| d.get_temp::<Option<usize>>(drag_key)), pointer) {
            let o = b * eq::PER_BAND;
            sh.set(o + eq::FREQ, f_of_x(r, pos.x));
            if !is_cut(p[o + eq::TYPE].round() as usize) {
                sh.set(o + eq::GAIN, db_of_y(pos.y));
            }
        }
    }
    if resp.drag_stopped() {
        ui.data_mut(|d| d.remove::<Option<usize>>(drag_key));
    }
    if resp.clicked() {
        if let Some(pos) = pointer {
            match near(pos) {
                Some(b) => sel = b,
                None => {
                    // click on empty space: a new bell there
                    if let Some(b) = (0..eq::BANDS).find(|&b| !on(b)) {
                        let o = b * eq::PER_BAND;
                        sh.set(o + eq::ON, 1.0);
                        sh.set(o + eq::TYPE, 0.0);
                        sh.set(o + eq::FREQ, f_of_x(r, pos.x));
                        sh.set(o + eq::GAIN, db_of_y(pos.y));
                        sel = b;
                    }
                }
            }
        }
    }
    if resp.secondary_clicked() {
        if let Some(b) = pointer.and_then(near) {
            sh.set(b * eq::PER_BAND + eq::ON, 0.0);
        }
    }
    let painter = ui.painter_at(r);
    for b in 0..eq::BANDS {
        if !on(b) {
            continue;
        }
        let c = dot(b);
        if b == sel {
            painter.circle_stroke(c, 10.0, Stroke::new(1.5, Color32::WHITE));
        }
        painter.circle_filled(c, 7.0, BAND_COLS[b]);
        painter.text(c, egui::Align2::CENTER_CENTER, format!("{}", b + 1), egui::FontId::proportional(9.0), Color32::BLACK);
    }
    ui.add_space(4.0);
    // band buttons, then the selected band's controls
    ui.horizontal(|ui| {
        for b in 0..eq::BANDS {
            let t = RichText::new(format!(" {} ", b + 1)).color(if on(b) { BAND_COLS[b] } else { pal::text_dim() });
            if ui.add(egui::Button::new(t).selected(b == sel)).hint(format!("Band {}: {}", b + 1, eq::TYPES[p[b * eq::PER_BAND + eq::TYPE].round() as usize])).clicked() {
                sel = b;
            }
        }
    });
    let o = sel * eq::PER_BAND;
    ui.horizontal(|ui| {
        let is_on = sh.get(o + eq::ON) > 0.5;
        if ui.add(egui::Button::new(RichText::new(if is_on { "On" } else { "Off" })).selected(is_on)).clicked() {
            sh.set(o + eq::ON, if is_on { 0.0 } else { 1.0 });
        }
        let mut ty = sh.get(o + eq::TYPE).round() as usize;
        let before = ty;
        egui::ComboBox::from_id_salt("eq_type").selected_text(eq::TYPES[ty]).show_ui(ui, |ui| {
            for (k, t) in eq::TYPES.iter().enumerate() {
                ui.selectable_value(&mut ty, k, *t);
            }
        });
        if ty != before {
            sh.set(o + eq::TYPE, ty as f32);
            sh.set(o + eq::ON, 1.0);
        }
        if is_cut(ty) && ty <= 4 {
            let mut sl = sh.get(o + eq::SLOPE).round() as usize;
            let b2 = sl;
            egui::ComboBox::from_id_salt("eq_slope").selected_text(eq::SLOPES[sl]).show_ui(ui, |ui| {
                for (k, t) in eq::SLOPES.iter().enumerate() {
                    ui.selectable_value(&mut sl, k, *t);
                }
            });
            if sl != b2 {
                sh.set(o + eq::SLOPE, sl as f32);
            }
        }
    });
    ui.horizontal(|ui| {
        param_knob(ui, sh, o + eq::FREQ);
        if !is_cut(sh.get(o + eq::TYPE).round() as usize) {
            param_knob(ui, sh, o + eq::GAIN);
        }
        param_knob(ui, sh, o + eq::Q);
        ui.add_space(20.0);
        param_knob(ui, sh, eq::OUTPUT);
    });
    ui.data_mut(|d| d.insert_temp(sel_key, sel));
}

/// Compressor transfer curve (input dB -> output dB) with the current level as a dot.
fn comp_graph(ui: &mut Ui, sh: &Shared) {
    let (r, _) = ui.allocate_exact_size(vec2(124.0, 124.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 4.0, pal::bg_deep());
    let at = |x_db: f32, y_db: f32| pos2(r.left() + r.width() * (x_db + 60.0) / 60.0, r.bottom() - r.height() * (y_db + 60.0) / 60.0);
    p.line_segment([at(-60.0, -60.0), at(0.0, 0.0)], Stroke::new(1.0, pal::dk(50, 50, 50)));
    let (thr, ratio, knee) = (sh.get(comp::THRESHOLD), sh.get(comp::RATIO), sh.get(comp::KNEE));
    let pts: Vec<Pos2> = (0..=60).map(|i| {
        let x = -60.0 + i as f32;
        at(x, x + comp::curve_db(x, thr, ratio, knee))
    }).collect();
    p.add(egui::Shape::line(pts, Stroke::new(2.0, pal::accent())));
    let tx = at(thr, -60.0).x;
    p.line_segment([pos2(tx, r.top()), pos2(tx, r.bottom())], Stroke::new(1.0, pal::target().gamma_multiply(0.5)));
    let lvl = crate::dsp::rt::gain_to_db(sh.meter(comp::METER_IN)).max(-60.0);
    if lvl > -59.0 {
        p.circle_filled(at(lvl, lvl + comp::curve_db(lvl, thr, ratio, knee)), 4.0, Color32::WHITE);
    }
}

/// Gain reduction meter: an orange bar growing down from the top, `range` dB full scale.
fn gr_meter(ui: &mut Ui, sh: &Shared, slot: usize, range: f32) {
    let h = 110.0;
    let (rect, _) = ui.allocate_exact_size(vec2(22.0, h + 14.0), Sense::hover());
    let bar = Rect::from_min_size(pos2(rect.left() + 4.0, rect.top()), vec2(14.0, h));
    let p = ui.painter();
    p.rect_filled(bar, 2.0, pal::bg_deep());
    let gr = sh.take_meter(slot, 0.9).clamp(0.0, range);
    p.rect_filled(Rect::from_min_max(bar.left_top(), pos2(bar.right(), bar.top() + h * gr / range)), 2.0, pal::target());
    p.text(pos2(bar.center().x, rect.top() + h + 7.0), egui::Align2::CENTER_CENTER, "GR", egui::FontId::proportional(10.0), pal::text_dim());
    if gr > 0.05 {
        p.text(pos2(bar.center().x, bar.top() + 8.0), egui::Align2::CENTER_CENTER, format!("{gr:.0}"), egui::FontId::monospace(9.0), Color32::BLACK);
    }
}

/// Gate state: a light that is lit while the gate is open.
fn gate_light(ui: &mut Ui, sh: &Shared) {
    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 124.0), Sense::hover());
    let g = sh.meter(gate::METER_GAIN).clamp(0.0, 1.0);
    let c = pos2(rect.center().x, rect.top() + 20.0);
    ui.painter().circle_filled(c, 10.0, Color32::from_rgb((40.0 + 80.0 * g) as u8, (50.0 + 180.0 * g) as u8, (50.0 + 90.0 * g) as u8));
    ui.painter().text(pos2(c.x, c.y + 20.0), egui::Align2::CENTER_CENTER, if g > 0.5 { "open" } else { "closed" }, egui::FontId::proportional(10.0), pal::text_dim());
}

/// Response of the filter at its current (modulated) cutoff.
fn filter_graph(ui: &mut Ui, sh: &Shared) {
    let w = ui.available_width().max(300.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 140.0), Sense::hover());
    const RANGE: f32 = 30.0;
    freq_grid(ui, r, RANGE);
    let sr = sh.sample_rate();
    let ty = sh.get(filter::TYPE).round() as usize;
    let res = sh.get(filter::RES);
    let mut fc = sh.meter(filter::METER_CUTOFF);
    if fc <= 0.0 {
        fc = sh.get(filter::CUTOFF);
    }
    let g = (std::f32::consts::PI * fc.min(sr * 0.45) / sr).tan();
    let stages = if ty == 1 || ty == 3 { 2 } else { 1 };
    let k_of = |r: f32| 2.0 - 1.98 * r;
    freq_curve(ui, r, RANGE, pal::accent(), 2.0, |f| {
        // the bilinear transform maps the analog prototype exactly at the prewarped frequency
        let w = (std::f32::consts::PI * f.min(sr * 0.499) / sr).tan() / g;
        let resp = |k: f32| {
            let (dr, di) = (1.0 - w * w, k * w);
            let d2 = dr * dr + di * di;
            let (nr, ni) = match ty {
                0 | 1 => (1.0, 0.0),
                2 | 3 => (-w * w, 0.0),
                4 => (0.0, w),
                5 => (1.0 - w * w, 0.0),
                _ => {
                    // 1 + (pg - 1) * jw / D
                    let pg = 1.0 + 3.0 * res;
                    let (br, bi) = ((pg - 1.0) * w * di / d2, (pg - 1.0) * w * dr / d2);
                    return 10.0 * ((1.0 + br).powi(2) + bi * bi).max(1e-12).log10();
                }
            };
            10.0 * ((nr * nr + ni * ni) / d2.max(1e-12)).max(1e-12).log10()
        };
        if stages == 2 {
            resp(k_of(0.0)) + resp(k_of(res))
        } else {
            resp(k_of(res))
        }
    });
    let x = x_of_f(r, fc);
    ui.painter_at(r).line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, pal::target().gamma_multiply(0.6)));
}

/// Phaser response at the chain's current sweep position (left side).
fn phaser_graph(ui: &mut Ui, sh: &Shared) {
    let w = ui.available_width().max(300.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 120.0), Sense::hover());
    const RANGE: f32 = 30.0;
    freq_grid(ui, r, RANGE);
    let sr = sh.sample_rate();
    let p = sh.values();
    let mut fc = sh.meter(modfx::PH_METER_L);
    if fc <= 0.0 {
        fc = p[modfx::PH_CENTER];
    }
    freq_curve(ui, r, RANGE, pal::accent(), 2.0, |f| modfx::phaser_db(&p, f, fc, sr));
}

/// Where the tremolo / auto-pan LFO is: a dot moving between the two sides.
fn lfo_dot(ui: &mut Ui, sh: &Shared) {
    let (r, _) = ui.allocate_exact_size(vec2(90.0, 60.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 4.0, pal::bg_deep());
    let v = sh.meter(modfx::ORBIT_METER).clamp(-1.0, 1.0);
    let x = r.left() + 10.0 + (r.width() - 20.0) * (0.5 + 0.5 * v);
    p.line_segment([pos2(r.left() + 10.0, r.center().y), pos2(r.right() - 10.0, r.center().y)], Stroke::new(1.0, pal::text_dim()));
    p.circle_filled(pos2(x, r.center().y), 6.0, pal::accent());
    p.text(pos2(r.left() + 4.0, r.bottom() - 4.0), egui::Align2::LEFT_BOTTOM, "L", egui::FontId::proportional(9.0), pal::text_dim());
    p.text(pos2(r.right() - 4.0, r.bottom() - 4.0), egui::Align2::RIGHT_BOTTOM, "R", egui::FontId::proportional(9.0), pal::text_dim());
}

// ---------------------------------------------------------------- analysis

/// Full spectrum analyser: smoothed level, peak hold, C notes along the bottom, and the
/// frequency / note under the mouse.
fn spectrum_panel(ui: &mut Ui, sh: &Shared) {
    let Some(sc) = &sh.scope else { return };
    let w = ui.available_width().max(300.0);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 220.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 4.0, pal::bg_deep());
    const TOP: f32 = 6.0;
    const RANGE: f32 = 96.0;
    let y_of = |db: f32| r.top() + r.height() * ((TOP - db) / RANGE).clamp(0.0, 1.0);
    // grid: decades, dB every 12, and every C (FL naming: C5 = middle C)
    for dec in [100.0f32, 1000.0, 10000.0] {
        let x = x_of_f(r, dec);
        p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, pal::dk(44, 44, 44)));
    }
    for k in 0..9 {
        let db = -(k as f32) * 12.0;
        let y = y_of(db);
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, Color32::from_gray(if k == 0 { 56 } else { 28 })));
        p.text(pos2(r.left() + 3.0, y + 1.0), egui::Align2::LEFT_TOP, format!("{db}"), egui::FontId::proportional(9.0), pal::text_dim());
    }
    for oct in 1..=9 {
        let f = 261.626 * 2f32.powi(oct - 5);
        let x = x_of_f(r, f);
        p.line_segment([pos2(x, r.bottom() - 10.0), pos2(x, r.bottom())], Stroke::new(1.0, pal::dk(70, 70, 70)));
        p.text(pos2(x + 2.0, r.bottom() - 1.0), egui::Align2::LEFT_BOTTOM, format!("C{oct}"), egui::FontId::proportional(9.0), pal::text_dim());
    }
    let vals = sh.values();
    let n = [2048usize, 8192, 16384][(vals[analysis::SP_RES].round() as usize).min(2)].min(sc.len());
    let mut x = vec![0.0f32; n];
    sc.read(&mut x);
    let win = crate::dsp::fft::hann(n);
    for (v, w) in x.iter_mut().zip(&win) {
        *v *= w;
    }
    let mut fft = crate::dsp::fft::Fft::new(n);
    let mut spec = vec![crate::dsp::fft::C32::new(0.0, 0.0); fft.bins()];
    fft.forward(&x, &mut spec);
    let sr = sh.sample_rate();
    let cols = r.width() as usize + 1;
    let level = |f: f32| {
        let b = (f / sr * n as f32).round() as usize;
        spec.get(b).map(|z| 20.0 * (z.norm() * 4.0 / n as f32).max(1e-7).log10()).unwrap_or(-120.0)
    };
    let cur: Vec<f32> = (0..cols)
        .map(|i| {
            let (f0, f1) = (f_of_x(r, r.left() + i as f32 - 0.5), f_of_x(r, r.left() + i as f32 + 0.5));
            let (b0, b1) = ((f0 / sr * n as f32) as usize, ((f1 / sr * n as f32).ceil() as usize).max((f0 / sr * n as f32) as usize + 1));
            let m = spec[b0.min(spec.len() - 1)..b1.min(spec.len())].iter().map(|z| z.norm()).fold(0.0f32, f32::max);
            20.0 * (m * 4.0 / n as f32).max(1e-7).log10()
        })
        .collect();
    let key = ui.scope_id().with("spectrum");
    let (mut avg, mut hold): (Vec<f32>, Vec<f32>) = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    if avg.len() != cols {
        avg = cur.clone();
        hold = cur.clone();
    }
    let k = 0.05 + 0.9 * (1.0 - vals[analysis::SP_SMOOTH] / 100.0);
    for i in 0..cols {
        avg[i] = if cur[i] > avg[i] { avg[i] + (cur[i] - avg[i]) * k.max(0.5) } else { avg[i] + (cur[i] - avg[i]) * k };
        hold[i] = if cur[i] > hold[i] { cur[i] } else { hold[i] - 0.3 };
    }
    ui.data_mut(|d| d.insert_temp(key, (avg.clone(), hold.clone())));
    let base = r.bottom();
    let pts: Vec<Pos2> = avg.iter().enumerate().map(|(i, db)| pos2(r.left() + i as f32, y_of(*db))).collect();
    for w in pts.windows(2) {
        p.add(egui::Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, base), pos2(w[0].x, base)], pal::wave().gamma_multiply(0.12), Stroke::NONE));
    }
    p.add(egui::Shape::line(pts, Stroke::new(1.5, pal::wave())));
    if vals[analysis::SP_HOLD] > 0.5 {
        let pts: Vec<Pos2> = hold.iter().enumerate().map(|(i, db)| pos2(r.left() + i as f32, y_of(*db))).collect();
        p.add(egui::Shape::line(pts, Stroke::new(1.0, pal::accent().gamma_multiply(0.6))));
    }
    if let Some(m) = resp.hover_pos() {
        let f = f_of_x(r, m.x);
        let midi = 69.0 + 12.0 * (f / 440.0).log2();
        let note = crate::dsp::notes::OctaveConvention::FlStudio.midi_to_name(midi.round() as i32);
        let cents = (midi - midi.round()) * 100.0;
        p.line_segment([pos2(m.x, r.top()), pos2(m.x, r.bottom())], Stroke::new(1.0, pal::dk(110, 110, 110)));
        p.text(pos2(r.right() - 6.0, r.top() + 4.0), egui::Align2::RIGHT_TOP, format!("{f:.0} Hz  {note} {cents:+.0} ct  {:.1} dB", level(f)), egui::FontId::proportional(11.0), Color32::WHITE);
    }
}

/// Oscilloscope: the latest `Time` ms, started on a zero crossing.
fn scope_panel(ui: &mut Ui, sh: &Shared) {
    let Some(sc) = &sh.scope else { return };
    let w = ui.available_width().max(300.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 180.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 4.0, pal::bg_deep());
    for k in 1..4 {
        let y = r.top() + r.height() * k as f32 / 4.0;
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, Color32::from_gray(if k == 2 { 56 } else { 28 })));
    }
    for k in 1..10 {
        let x = r.left() + r.width() * k as f32 / 10.0;
        p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, pal::dk(26, 26, 26)));
    }
    let vals = sh.values();
    let sr = sh.sample_rate();
    let len = ((vals[analysis::OS_TIME] * 0.001 * sr) as usize).clamp(16, sc.len() / 2);
    let mut x = vec![0.0f32; sc.len()];
    sc.read(&mut x);
    // look back for the newest crossing that still leaves a whole sweep after it
    let trig = vals[analysis::OS_TRIGGER].round() as usize;
    let last = x.len() - len;
    let start = if trig == 2 {
        last
    } else {
        (1..=last).rev().take(sr as usize / 20).find(|&i| if trig == 0 { x[i - 1] <= 0.0 && x[i] > 0.0 } else { x[i - 1] >= 0.0 && x[i] < 0.0 }).unwrap_or(last)
    };
    let zoom = vals[analysis::OS_ZOOM];
    let pts: Vec<Pos2> = (0..r.width() as usize)
        .map(|i| {
            let v = x[start + i * len / r.width().max(1.0) as usize];
            pos2(r.left() + i as f32, r.center().y - (v * zoom).clamp(-1.0, 1.0) * r.height() * 0.48)
        })
        .collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.5, pal::wave())));
    p.text(pos2(r.right() - 6.0, r.top() + 4.0), egui::Align2::RIGHT_TOP, format!("{:.1} ms / div", vals[analysis::OS_TIME] / 10.0), egui::FontId::proportional(10.0), pal::text_dim());
}

/// Tuner: the note, its cents offset on a needle, and the frequency.
fn tuner_panel(ui: &mut Ui, sh: &Shared) {
    let Some(sc) = &sh.scope else { return };
    let (r, _) = ui.allocate_exact_size(vec2(260.0, 120.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 6.0, pal::bg_deep());
    let mut x = vec![0.0f32; 4096.min(sc.len())];
    sc.read(&mut x);
    let sr = sh.sample_rate();
    let reference = sh.get(analysis::TU_REF);
    let st = crate::dsp::pitch_detect::DetectSettings { frame_size: 4096, hop: 1024, ..Default::default() };
    let hz = crate::dsp::pitch_detect::detect_hz(&x, sr as u32, &st, crate::dsp::pitch_detect::Summary::Median);
    // a steadier needle: smooth over frames
    let key = ui.scope_id().with("tuner");
    let prev: Option<f32> = ui.data(|d| d.get_temp(key)).flatten();
    let hz = match (hz, prev) {
        (Some(h), Some(q)) if (h / q).log2().abs() < 0.03 => Some(q + (h - q) * 0.3),
        (h, _) => h,
    };
    ui.data_mut(|d| d.insert_temp(key, hz));
    let bar = Rect::from_min_max(pos2(r.left() + 14.0, r.bottom() - 30.0), pos2(r.right() - 14.0, r.bottom() - 22.0));
    p.rect_filled(bar, 3.0, pal::dk(36, 36, 36));
    p.line_segment([pos2(bar.center().x, bar.top() - 6.0), pos2(bar.center().x, bar.bottom() + 6.0)], Stroke::new(1.0, pal::text_dim()));
    let Some(hz) = hz else {
        p.text(r.center() - vec2(0.0, 14.0), egui::Align2::CENTER_CENTER, "–", egui::FontId::proportional(36.0), pal::text_dim());
        return;
    };
    let midi = 69.0 + 12.0 * (hz / reference).log2();
    let near = midi.round();
    let cents = (midi - near) * 100.0;
    let col = if cents.abs() < 5.0 { Color32::from_rgb(120, 230, 140) } else if cents.abs() < 20.0 { Color32::from_rgb(250, 220, 80) } else { pal::target() };
    let name = crate::dsp::notes::OctaveConvention::FlStudio.midi_to_name(near as i32);
    p.text(r.center() - vec2(0.0, 18.0), egui::Align2::CENTER_CENTER, name, egui::FontId::proportional(36.0), col);
    let nx = bar.center().x + bar.width() * 0.5 * (cents / 50.0).clamp(-1.0, 1.0);
    p.rect_filled(Rect::from_center_size(pos2(nx, bar.center().y), vec2(4.0, 16.0)), 2.0, col);
    p.text(pos2(bar.left(), r.bottom() - 6.0), egui::Align2::LEFT_BOTTOM, format!("{cents:+.0} ct"), egui::FontId::proportional(11.0), col);
    p.text(pos2(bar.right(), r.bottom() - 6.0), egui::Align2::RIGHT_BOTTOM, format!("{hz:.2} Hz"), egui::FontId::proportional(11.0), pal::text_dim());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::builtin::{create, eq};
    use egui::{Event, PointerButton, RawInput};

    struct H {
        ctx: egui::Context,
        sh: std::sync::Arc<Shared>,
        t: f64,
    }

    impl H {
        fn new() -> Self {
            Self::with("karvus.eq")
        }
        fn with(id: &str) -> Self {
            let p = create(id, 48000.0).unwrap();
            Self { ctx: egui::Context::default(), sh: p.builtin_shared().unwrap(), t: 0.0 }
        }
        /// Fill the display ring with a sine.
        fn feed(&self, hz: f32) {
            let n = self.sh.scope.as_ref().unwrap().len();
            let x: Vec<f32> = (0..n).map(|i| 0.5 * (std::f32::consts::TAU * hz * i as f32 / 48000.0).sin()).collect();
            self.sh.scope.as_ref().unwrap().write(&x);
        }
        /// One frame; returns every painted text label and its centre.
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Pos2)> {
            self.t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 600.0))), time: Some(self.t), events, ..Default::default() };
            let sh = self.sh.clone();
            let out = self.ctx.run_ui(input, |ui| panel(ui, &sh, "eq_test"));
            out.shapes
                .iter()
                .filter_map(|cs| if let egui::Shape::Text(ts) = &cs.shape { Some((ts.galley.text().to_string(), ts.visual_bounding_rect().center())) } else { None })
                .collect()
        }
        fn find(&mut self, s: &str) -> Pos2 {
            let l = self.frame(vec![]);
            l.iter().find(|(x, _)| x == s).map(|(_, p)| *p).unwrap_or_else(|| panic!("no label {s:?}"))
        }
        fn press(&mut self, p: Pos2, button: PointerButton, pressed: bool) {
            self.frame(vec![Event::PointerMoved(p), Event::PointerButton { pos: p, button, pressed, modifiers: Default::default() }]);
        }
        fn drag(&mut self, a: Pos2, b: Pos2) {
            self.frame(vec![Event::PointerMoved(a)]);
            self.press(a, PointerButton::Primary, true);
            for k in 1..=6 {
                self.frame(vec![Event::PointerMoved(a + (b - a) * k as f32 / 6.0)]);
            }
            self.press(b, PointerButton::Primary, false);
            self.frame(vec![]);
        }
        fn get(&self, band: usize, what: usize) -> f32 {
            self.sh.get(band * eq::PER_BAND + what)
        }
    }

    #[test]
    fn eq_graph_editing() {
        let mut h = H::new();
        // band 3: on, 1 kHz, flat
        h.sh.set(2 * eq::PER_BAND + eq::ON, 1.0);
        h.sh.set(2 * eq::PER_BAND + eq::FREQ, 1000.0);
        h.frame(vec![]);
        // drag its dot up and to the right: gain goes up, frequency too
        let p = h.find("3");
        h.drag(p, p + vec2(40.0, -30.0));
        assert!(h.get(2, eq::GAIN) > 3.0, "gain {}", h.get(2, eq::GAIN));
        assert!(h.get(2, eq::FREQ) > 1100.0, "freq {}", h.get(2, eq::FREQ));
        // click an empty spot: band 1 (the first one off) becomes a bell there
        let p = h.find("3");
        let empty = p + vec2(-150.0, 40.0);
        h.frame(vec![Event::PointerMoved(empty)]);
        h.press(empty, PointerButton::Primary, true);
        h.press(empty, PointerButton::Primary, false);
        h.frame(vec![]);
        assert_eq!(h.get(0, eq::ON), 1.0, "new band on");
        assert_eq!(h.get(0, eq::TYPE), 0.0, "as a bell");
        assert!(h.get(0, eq::GAIN) < -2.0 && h.get(0, eq::FREQ) < h.get(2, eq::FREQ));
        // right-click a dot turns it off
        let p = h.find("3");
        h.frame(vec![Event::PointerMoved(p)]);
        h.press(p, PointerButton::Secondary, true);
        h.press(p, PointerButton::Secondary, false);
        h.frame(vec![]);
        assert_eq!(h.get(2, eq::ON), 0.0, "band 3 off");
    }

    #[test]
    fn analysis_panels_read_the_signal() {
        // tuner: 440 Hz is A5 (C5 = middle C), in tune
        let mut h = H::with("karvus.tuner");
        h.feed(440.0);
        let l = h.frame(vec![]);
        assert!(l.iter().any(|(t, _)| t == "A5"), "labels {:?}", l.iter().map(|x| &x.0).collect::<Vec<_>>());
        let cents: f32 = l.iter().find_map(|(t, _)| t.strip_suffix(" ct").and_then(|c| c.parse().ok())).unwrap();
        assert!(cents.abs() <= 2.0, "cents {cents}");
        // a quarter tone sharp reads about +50 / -50 around A5 / A#5
        h.feed(440.0 * 2f32.powf(0.3 / 12.0));
        // (the needle is smoothed over frames)
        for _ in 0..20 {
            h.frame(vec![]);
        }
        let l = h.frame(vec![]);
        let cents: f32 = l.iter().find_map(|(t, _)| t.strip_suffix(" ct").and_then(|c| c.parse().ok())).unwrap();
        assert!((cents - 30.0).abs() <= 3.0 && l.iter().any(|(t, _)| t == "A5"), "cents {cents}");
        // spectrum: hovering on the C5 line reads out about middle C
        let mut h = H::with("karvus.spectrum");
        h.feed(1000.0);
        let c5 = h.find("C5");
        let l = h.frame(vec![Event::PointerMoved(c5 + vec2(-8.0, -60.0))]);
        let read = l.iter().find(|(t, _)| t.contains(" Hz ")).map(|x| x.0.clone()).unwrap_or_default();
        assert!(read.contains("C5") || read.contains("B4"), "readout {read:?}");
        // oscilloscope: draws without a signal and with one
        let mut h = H::with("karvus.scope");
        h.frame(vec![]);
        h.feed(100.0);
        assert!(h.frame(vec![]).iter().any(|(t, _)| t.contains("ms / div")));
    }
}
