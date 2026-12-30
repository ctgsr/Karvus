//! Panels for Karvus's built-in devices: knobs, toggles and choices generated from each
//! device's parameter table, plus device-specific displays (meters, curves). Everything
//! goes through the lock-free `Shared`, never the plugin mutex.

use crate::ui::HintExt as _;
use crate::dsp::effects::PK;
use crate::dsp::rt::gain_to_db;
use crate::dsp::rt::biquad_db;
use crate::plugins::builtin::{amp, analysis, autotune, colour, comp, dynamics, echoes, eq, filter, from_norm, gate, limiter, modfx, motion, rooms, speech, to_norm, utility, Shared};
use crate::ui::theme::*;
use crate::ui::widgets::knob;
use egui::{pos2, vec2, Color32, Pos2, Rect, RichText, Sense, Stroke, Ui};

/// Presets of a device: pick one (factory first, then yours), save the current settings
/// under a name, delete your own.
pub fn preset_bar(ui: &mut Ui, sh: &Shared, id: &str) {
    let key = ui.scope_id().with(("preset_name", id));
    let mut name: String = ui.data(|d| d.get_temp(key)).unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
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

/// Which file the SoundFont player plays, and which of its instruments.
fn soundfont_row(ui: &mut Ui, sh: &Shared) {
    use crate::plugins::builtin::sfplayer::Choice;
    use crate::soundfont::{self, Reading};
    #[derive(Default)]
    struct Open {
        dialog: Option<crate::ui::dialog::Pending<Option<Vec<std::path::PathBuf>>>>,
        reading: Option<Reading>,
        error: Option<String>,
    }
    thread_local! {
        static OPEN: std::cell::RefCell<std::collections::HashMap<usize, Open>> = std::cell::RefCell::new(Default::default());
    }
    let me = sh as *const Shared as usize;
    let mut o = OPEN.with(|o| o.borrow_mut().remove(&me)).unwrap_or_default();
    let now = Choice::of(&sh.data());
    let mut file = None;
    if let Some(v) = o.dialog.as_mut().and_then(|d| d.poll(ui.ctx())) {
        o.dialog = None;
        file = v.and_then(|v| v.into_iter().next());
    }
    let r = ui.horizontal(|ui| {
        let name = now.as_ref().and_then(|c| c.path.file_name()).map_or("Open a SoundFont…".into(), |n| n.to_string_lossy().into_owned());
        let tip = now.as_ref().map_or("A .sf2, .sf3 or .sfz file; one can also be dropped here".into(), |c| format!("{}\nClick to choose another (or drop one here)", c.path.display()));
        if ui.add_enabled(o.dialog.is_none(), egui::Button::new(name)).hint(tip).clicked() {
            let mut d = crate::ui::dialog::new().add_filter("SoundFont or SFZ", &soundfont::EXT);
            if let Some(dir) = now.as_ref().and_then(|c| c.path.parent()) {
                d = d.set_directory(dir);
            }
            o.dialog = Some(crate::ui::dialog::pick_files(d));
        }
        match now.as_ref().and_then(|c| soundfont::known(&c.path).map(|b| (c, b))) {
            Some((c, Ok(b))) => {
                let at = b.programs.iter().position(|p| (p.bank, p.number) == (c.bank, c.number)).unwrap_or(0);
                let mut to = at;
                if b.programs.len() > 1 {
                    let words = ui.scope_id().with("sf_words");
                    let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                    egui::containers::menu::MenuButton::new(b.programs[at].name.as_str()).config(stay).ui(ui, |ui| {
                        let mut w: String = ui.data(|d| d.get_temp(words)).unwrap_or_default();
                        ui.add(egui::TextEdit::singleline(&mut w).hint_text("Search").desired_width(240.0));
                        let find = w.trim().to_lowercase();
                        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                            for (i, p) in b.programs.iter().enumerate().filter(|p| p.1.name.to_lowercase().contains(&find)) {
                                let r = ui.selectable_label(i == at, format!("{:03}:{:03}  {}", p.bank, p.number, p.name));
                                if r.clicked() {
                                    to = i;
                                    ui.close();
                                }
                            }
                        });
                        ui.data_mut(|d| d.insert_temp(words, w));
                    });
                    let n = b.programs.len();
                    if ui.add_enabled(at > 0, egui::Button::new("<").small()).hint("The instrument before").clicked() {
                        to = at - 1;
                    }
                    if ui.add_enabled(at + 1 < n, egui::Button::new(">").small()).hint("The next instrument").clicked() {
                        to = at + 1;
                    }
                } else {
                    ui.label(b.programs[at].name.as_str());
                }
                if to != at {
                    let p = &b.programs[to];
                    sh.set_data(Choice { path: c.path.clone(), bank: p.bank, number: p.number }.data());
                }
                if !b.missing.is_empty() {
                    let some: Vec<&str> = b.missing.iter().take(12).map(|s| s.as_str()).collect();
                    ui.label(RichText::new(format!("{} samples missing", b.missing.len())).color(pal::warn())).hint(some.join("\n"));
                }
            }
            Some((_, Err(e))) => {
                ui.label(RichText::new(e).color(pal::warn()));
            }
            None => {}
        }
        if o.reading.is_some() {
            ui.spinner();
            ui.label("Reading…");
        }
        if let Some(e) = &o.error {
            ui.label(RichText::new(e).color(pal::warn()));
        }
    });
    // (a file from the browser or the desktop)
    let area = r.response.rect.expand(6.0);
    let over = |ui: &Ui| ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| area.contains(p));
    if over(ui) {
        let drag = egui::DragAndDrop::payload::<std::path::PathBuf>(ui.ctx()).filter(|p| soundfont::is_soundfont(p));
        if drag.is_some() {
            ui.painter().rect_stroke(area, cr(4.0), egui::Stroke::new(lw(1.5), pal::accent()), egui::StrokeKind::Inside);
            if ui.input(|i| i.pointer.any_released()) {
                file = egui::DragAndDrop::take_payload::<std::path::PathBuf>(ui.ctx()).map(|p| (*p).clone());
            }
        }
        let os = ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        file = os.filter(|p| soundfont::is_soundfont(p)).or(file);
    }
    if let Some(f) = file {
        (o.reading, o.error) = (Some(Reading::new(f)), None);
    }
    if let Some(done) = o.reading.as_ref().and_then(|r| r.poll()) {
        let path = o.reading.take().map(|r| r.path).unwrap_or_default();
        match done {
            Ok(b) => {
                let p = &b.programs[0];
                sh.set_data(Choice { path, bank: p.bank, number: p.number }.data());
            }
            Err(e) => o.error = Some(e),
        }
    }
    if o.reading.is_some() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
    if o.dialog.is_some() || o.reading.is_some() || o.error.is_some() {
        OPEN.with(|x| x.borrow_mut().insert(me, o));
    }
}

/// Which port MIDI out plays.
fn midi_port(ui: &mut Ui, sh: &Shared) {
    use crate::plugins::builtin::midiout;
    let now = String::from_utf8_lossy(&sh.data()).into_owned();
    ui.horizontal(|ui| {
        ui.menu_button(if now.is_empty() { "Choose a port" } else { &now }, |ui| {
            // (looked up when the menu opens)
            let id = egui::Id::NULL.with("midi_out_ports");
            let t = ui.input(|i| i.time);
            let ports: Vec<String> = match ui.data(|d| d.get_temp::<(f64, Vec<String>)>(id)).filter(|p| t - p.0 < 2.0) {
                Some(p) => p.1,
                None => {
                    let p = midiout::ports();
                    ui.data_mut(|d| d.insert_temp(id, (t, p.clone())));
                    p
                }
            };
            if ports.is_empty() {
                ui.label("No MIDI outputs found");
            }
            for p in ports {
                if ui.selectable_label(p == now, &p).clicked() {
                    sh.set_data(p.into_bytes());
                    ui.close();
                }
            }
            if !now.is_empty() && ui.button("None").clicked() {
                sh.set_data(Vec::new());
                ui.close();
            }
        });
        if !now.is_empty() && sh.meter(midiout::METER_OPEN) < 0.5 {
            ui.label(RichText::new("not open").color(pal::text_dim())).hint("The port isn't there, or another program has it. Choose it again once it is");
        }
    });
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
            "karvus.autotune" => {
                tuned_note(ui, sh);
                super::devpanel::panel(ui, sh);
            }
            "karvus.deesser" => {
                ui.horizontal_top(|ui| {
                    gr_meter(ui, sh, speech::DEESS_GR, 24.0);
                    ui.vertical(|ui| params(ui, sh));
                });
            }
            "karvus.leveler" => {
                ui.horizontal_top(|ui| {
                    ride_meter(ui, sh);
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
            "karvus.hybridroom" => {
                cabinet_row(ui, sh, "Load an impulse…", "The first moments of a room of your own: an impulse response (WAV or another sound file, up to 0.3 s of it). It is saved inside the project.", (rooms::START, rooms::OWN));
                super::devpanel::panel(ui, sh);
            }
            "karvus.multiband" => {
                let n = 3 + sh.get(0) as usize;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    (0..n).for_each(|k| gr_meter(ui, sh, k, 24.0));
                    ui.vertical(|ui| super::devpanel::panel(ui, sh));
                });
            }
            "karvus.punch" | "karvus.tamer" | "karvus.spectralcomp" | "karvus.clipper" => {
                ui.horizontal_top(|ui| {
                    gr_meter(ui, sh, 0, 24.0);
                    ui.vertical(|ui| params(ui, sh));
                });
            }
            "karvus.dyneq" => {
                dyneq_graph(ui, sh);
                super::devpanel::panel(ui, sh);
            }
            "karvus.masterchain" => {
                ui.horizontal_top(|ui| {
                    gr_meter(ui, sh, 0, 12.0);
                    gr_meter(ui, sh, 1, 12.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(format!("Turned up by {:+.1} dB for the loudness", sh.meter(2))).small().color(pal::text_dim()));
                        params(ui, sh);
                    });
                });
            }
            "karvus.autogain" => {
                let l = sh.meter(0);
                let heard = if l < 0.0 { format!("Hears {l:.1} LUFS") } else { "Hears nothing yet".into() };
                ui.label(RichText::new(format!("{heard}, turns it by {:+.1} dB", sh.meter(1))).color(pal::text()));
                params(ui, sh);
            }
            "karvus.maximizer" => {
                use crate::plugins::builtin::loud;
                // (three side by side and a meter, in whatever room there is)
                let w = ((ui.available_width() - 30.0) / 3.0 - ui.spacing().item_spacing.x).clamp(80.0, 200.0);
                ui.horizontal_top(|ui| {
                    for (k, title) in ["Low", "Mid", "High"].into_iter().enumerate() {
                        let from = loud::CURVES_FROM + k * 5;
                        let idx: Vec<usize> = (from..from + 5).collect();
                        let c: Vec<f32> = idx.iter().map(|i| sh.get(*i)).collect();
                        super::draw::levels(ui, sh, title, &idx, &loud::LEVELS, w, sh.meter(k), |x| loud::follow(&c, x));
                    }
                    gr_meter(ui, sh, 3, 24.0);
                });
                some_params(ui, sh, 0..loud::CURVES_FROM);
            }
            "karvus.curveshaper" => {
                let from = dynamics::POINTS_FROM;
                super::draw::numbered(ui, sh, from..from + dynamics::POINTS, 90.0, 4, None);
                some_params(ui, sh, 0..from);
            }
            "karvus.trancegate" => {
                let (from, many) = (motion::STEPS_FROM, [8, 16, 32][(sh.get(0) as usize).min(2)]);
                super::draw::numbered(ui, sh, from..from + many, 80.0, 4, Some(sh.meter(0) as usize));
                some_params(ui, sh, 0..from);
            }
            "karvus.graphiceq" => {
                let ten = sh.get(0) < 0.5;
                let shown: Vec<usize> = (0..colour::SLIDERS).filter(|k| !ten || colour::of_ten(*k)).map(|k| colour::SLIDERS_FROM + k).collect();
                let label = |k: usize| {
                    let n = sh.desc.params[shown[k]].name.trim_end_matches(" Hz");
                    n.strip_suffix("000").map_or(n.to_string(), |k| format!("{k}k"))
                };
                super::draw::bars(ui, sh, &super::draw::Bars { params: &shown, height: 130.0, label: &label, now: None, every: 0 });
                some_params(ui, sh, 0..colour::SLIDERS_FROM);
            }
            "karvus.multitap" => {
                let taps: Vec<(usize, usize)> = (0..echoes::TAPS).map(|k| echoes::TAP_FROM + k * echoes::TAP_EACH).map(|i| (i, i + 1)).collect();
                super::draw::sticks(ui, sh, &taps, 90.0);
                super::devpanel::panel(ui, sh);
            }
            "karvus.graph" => super::graph::panel(ui, sh),
            "karvus.ott" => {
                ott_graph(ui, sh);
                super::devpanel::panel(ui, sh);
            }
            "karvus.amp" => {
                level_meters(ui, sh, &[(0, "In"), (1, "Out")]);
                cabinet_row(ui, sh, "Load a cabinet…", "A speaker cabinet impulse response (WAV or another sound file, up to 0.3 s of it). It is saved inside the project.", (amp::CABINET, amp::OWN));
                super::devpanel::panel(ui, sh);
            }
            crate::plugins::builtin::sfplayer::ID => {
                soundfont_row(ui, sh);
                params(ui, sh);
            }
            crate::plugins::builtin::midiout::ID => {
                midi_port(ui, sh);
                params(ui, sh);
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
    some_params(ui, sh, 0..sh.desc.params.len());
}

/// `params` for a part of the table (the rest is drawn in some other way).
fn some_params(ui: &mut Ui, sh: &Shared, which: std::ops::Range<usize>) {
    let d = sh.desc;
    // a free time / rate does nothing while the device is synced to the tempo
    let synced = |sync: &str| d.params.iter().position(|p| p.name == sync).map(|i| sh.get(i) > 0.5).unwrap_or(false);
    let hidden = |name: &str| match name {
        "Time" | "Rate" => synced("Sync") || synced("Step sync"),
        "Free rate" | "Free length" => synced("Length"),
        "LFO rate" => synced("LFO sync"),
        _ => false,
    };
    ui.horizontal_wrapped(|ui| {
        for (i, p) in d.params.iter().enumerate().take(which.end).skip(which.start) {
            if matches!(p.kind, PK::Lin(_) | PK::Log(_) | PK::Int | PK::Text(_) | PK::Shown(_)) && !hidden(p.name) {
                param_knob(ui, sh, i);
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        for i in which {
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
            // (a label never stays behind on the line above its menu)
            if ui.layout().main_wrap() && ui.cursor().left() > ui.max_rect().left() + 1.0 {
                let font = egui::TextStyle::Small.resolve(ui.style());
                let w = ui.painter().layout_no_wrap(label.into(), font, pal::text_dim()).size().x;
                if ui.available_size_before_wrap().x < w + ui.spacing().item_spacing.x + ui.spacing().combo_width {
                    ui.end_row();
                }
            }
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
        p.rect_filled(bar, cr(2.0), pal::meter_back());
        let db = gain_to_db(sh.take_meter(*slot, 0.85));
        let top = y_of(db);
        let col = if db > 0.0 { pal::meter_over() } else if db > -6.0 { pal::meter_high() } else { pal::meter_low() };
        p.rect_filled(egui::Rect::from_min_max(egui::pos2(x, top), bar.right_bottom()), cr(2.0), col);
        p.line_segment([egui::pos2(x, y_of(0.0)), egui::pos2(x + w, y_of(0.0))], Stroke::new(lw(1.0), pal::text_dim()));
        p.text(egui::pos2(x + w * 0.5, rect.top() + h + 7.0), egui::Align2::CENTER_CENTER, *label, fid(10.0), pal::text_dim());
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
    p.rect_filled(r, cr(4.0), pal::graph());
    for dec in [10.0f32, 100.0, 1000.0, 10000.0] {
        for k in 1..10 {
            let f = dec * k as f32;
            if !(F_MIN..=F_MAX).contains(&f) {
                continue;
            }
            let x = x_of_f(r, f);
            let strong = k == 1;
            p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), if strong { pal::graph_strong() } else { pal::graph_grid() }));
            if strong {
                let t = if f >= 1000.0 { format!("{}k", f / 1000.0) } else { format!("{f}") };
                p.text(pos2(x + 3.0, r.bottom() - 2.0), egui::Align2::LEFT_BOTTOM, t, fid(9.0), pal::text_dim());
            }
        }
    }
    let step = if db_range > 18.0 { 12.0 } else { 6.0 };
    let steps = (db_range / step).floor() as i32;
    for k in -steps..=steps {
        let db = k as f32 * step;
        let y = r.center().y - r.height() * 0.5 * db / db_range;
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(lw(1.0), if db == 0.0 { pal::graph_strong() } else { pal::graph_grid() }));
        if db != 0.0 {
            p.text(pos2(r.left() + 3.0, y), egui::Align2::LEFT_CENTER, format!("{db:+}"), fid(9.0), pal::text_dim());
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
    ui.painter_at(r).add(egui::Shape::line(pts, Stroke::new(lw(1.0), pal::spectrum())));
}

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
            let col = pal::band(b).gamma_multiply(0.35);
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
            painter.circle_stroke(c, 10.0, Stroke::new(lw(1.5), pal::handle()));
        }
        painter.circle_filled(c, 7.0, pal::band(b));
        painter.text(c, egui::Align2::CENTER_CENTER, format!("{}", b + 1), fid(9.0), crate::ui::color::polarity_text(pal::band(b)));
    }
    ui.add_space(4.0);
    // band buttons, then the selected band's controls
    ui.horizontal(|ui| {
        for b in 0..eq::BANDS {
            let t = RichText::new(format!(" {} ", b + 1)).color(if on(b) { pal::band(b) } else { pal::text_dim() });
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
    p.rect_filled(r, cr(4.0), pal::graph());
    let at = |x_db: f32, y_db: f32| pos2(r.left() + r.width() * (x_db + 60.0) / 60.0, r.bottom() - r.height() * (y_db + 60.0) / 60.0);
    p.line_segment([at(-60.0, -60.0), at(0.0, 0.0)], Stroke::new(lw(1.0), pal::graph_strong()));
    let (thr, ratio, knee) = (sh.get(comp::THRESHOLD), sh.get(comp::RATIO), sh.get(comp::KNEE));
    let pts: Vec<Pos2> = (0..=60).map(|i| {
        let x = -60.0 + i as f32;
        at(x, x + comp::curve_db(x, thr, ratio, knee))
    }).collect();
    backdrop::curve(&p, Glows::Curves, pts, Stroke::new(lw(2.0), pal::accent()));
    let tx = at(thr, -60.0).x;
    p.line_segment([pos2(tx, r.top()), pos2(tx, r.bottom())], Stroke::new(lw(1.0), pal::target().gamma_multiply(0.5)));
    let lvl = crate::dsp::rt::gain_to_db(sh.meter(comp::METER_IN)).max(-60.0);
    if lvl > -59.0 {
        p.circle_filled(at(lvl, lvl + comp::curve_db(lvl, thr, ratio, knee)), 4.0, pal::handle());
    }
}

/// The three bands of the OTT: how loud each is, where it is held, and how far it is moved.
fn ott_graph(ui: &mut Ui, sh: &Shared) {
    use crate::plugins::builtin::ott;
    let w = ui.available_width().clamp(260.0, 620.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 84.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    let x_of = |db: f32| r.left() + 44.0 + (r.width() - 100.0) * ((db + 80.0) / 80.0).clamp(0.0, 1.0);
    let (up, down) = (sh.get(ott::UP) / 100.0, sh.get(ott::DOWN) / 100.0);
    for (b, name) in ["High", "Mid", "Low"].into_iter().enumerate() {
        let b = 2 - b;
        let y = r.top() + 6.0 + (2 - b) as f32 * 26.0;
        p.text(pos2(r.left() + 6.0, y + 9.0), egui::Align2::LEFT_CENTER, name, fid(10.0), pal::text_dim());
        let bar = Rect::from_min_max(pos2(x_of(-80.0), y), pos2(x_of(0.0), y + 18.0));
        p.rect_filled(bar, cr(2.0), pal::meter_back());
        // turned up below the first line, down above the second
        let lines = &ott::BANDS[b];
        for (db, on) in [(lines.up, up > 0.0), (lines.down, down > 0.0)] {
            p.line_segment([pos2(x_of(db), bar.top()), pos2(x_of(db), bar.bottom())], Stroke::new(lw(1.0), if on { pal::graph_strong() } else { pal::graph_grid() }));
        }
        let (lvl, gain) = (sh.meter(ott::M_LEVEL + b), sh.meter(ott::M_GAIN + b));
        if lvl > -80.0 && lvl != 0.0 {
            let (a, z) = (x_of(lvl), x_of(lvl + gain));
            p.rect_filled(Rect::from_min_max(pos2(bar.left(), y + 5.0), pos2(a, y + 13.0)), cr(1.0), pal::meter_low());
            p.rect_filled(Rect::from_x_y_ranges(a.min(z)..=a.max(z), (y + 7.0)..=(y + 11.0)), cr(1.0), pal::target());
            p.circle_filled(pos2(z, y + 9.0), 4.0, pal::handle());
            p.text(pos2(r.right() - 6.0, y + 9.0), egui::Align2::RIGHT_CENTER, format!("{gain:+.1} dB"), fmono(9.0), pal::text());
        }
    }
}

/// An impulse of one's own (a cabinet, a place): its name and the button that loads one. `which`:
/// the parameter that chooses it, and its value.
fn cabinet_row(ui: &mut Ui, sh: &Shared, load: &str, hint: &str, which: (usize, usize)) {
    use crate::plugins::builtin::amp;
    type Open = (usize, crate::ui::dialog::Pending<Option<Vec<std::path::PathBuf>>>);
    thread_local! {
        static OPEN: std::cell::RefCell<Option<Open>> = const { std::cell::RefCell::new(None) };
    }
    let me = sh as *const Shared as usize;
    let err = ui.scope_id().with("cab_err");
    let picked = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let v = o.as_mut().filter(|o| o.0 == me)?.1.poll(ui.ctx())?;
        *o = None;
        v
    });
    if let Some(f) = picked.and_then(|v| v.into_iter().next()) {
        match amp::cabinet_file(&f) {
            Ok(d) => {
                sh.set_data(d);
                sh.set(which.0, which.1 as f32);
                ui.data_mut(|d| d.remove::<String>(err));
            }
            Err(e) => ui.data_mut(|d| {
                d.insert_temp(err, format!("Could not load it: {e:#}"));
            }),
        }
    }
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            if ui.button(load).hint(hint).clicked() {
                let d = crate::ui::dialog::new().add_filter("Sound", &["wav", "flac", "aif", "aiff", "ogg", "mp3"]);
                OPEN.with(|o| *o.borrow_mut() = Some((me, crate::ui::dialog::pick_files(d))));
            }
            // (the name is worked out again only when the data changes)
            let data = sh.data();
            let key = ui.scope_id().with(("cab_name", std::sync::Arc::as_ptr(&data) as usize));
            let name: Option<String> = ui.data(|d| d.get_temp(key)).unwrap_or_else(|| {
                let n = amp::cabinet_name(&data);
                ui.data_mut(|d| d.insert_temp(key, n.clone()));
                n
            });
            ui.label(RichText::new(name.unwrap_or_else(|| "no file loaded".into())).small().color(pal::text_dim()));
            if let Some(e) = ui.data(|d| d.get_temp::<String>(err)) {
                ui.label(RichText::new(e).small().color(pal::warn()));
            }
        });
    });
}

/// Gain reduction meter: an orange bar growing down from the top, `range` dB full scale.
fn gr_meter(ui: &mut Ui, sh: &Shared, slot: usize, range: f32) {
    let h = 110.0;
    let (rect, _) = ui.allocate_exact_size(vec2(22.0, h + 14.0), Sense::hover());
    let bar = Rect::from_min_size(pos2(rect.left() + 4.0, rect.top()), vec2(14.0, h));
    let p = ui.painter();
    p.rect_filled(bar, cr(2.0), pal::meter_back());
    let gr = sh.take_meter(slot, 0.9).clamp(0.0, range);
    p.rect_filled(Rect::from_min_max(bar.left_top(), pos2(bar.right(), bar.top() + h * gr / range)), cr(2.0), pal::target());
    p.text(pos2(bar.center().x, rect.top() + h + 7.0), egui::Align2::CENTER_CENTER, "GR", fid(10.0), pal::text_dim());
    if gr > 0.05 {
        p.text(pos2(bar.center().x, bar.top() + 8.0), egui::Align2::CENTER_CENTER, format!("{gr:.0}"), fmono(9.0), pal::primary_text());
    }
}

/// The note a voice sings, the one it is put on, and by how much it moves.
fn tuned_note(ui: &mut Ui, sh: &Shared) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().min(420.0), 34.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    let bar = Rect::from_min_max(pos2(r.left() + 118.0, r.center().y - 3.0), pos2(r.right() - 62.0, r.center().y + 3.0));
    p.rect_filled(bar, cr(3.0), pal::graph_grid());
    p.line_segment([pos2(bar.center().x, r.top() + 8.0), pos2(bar.center().x, r.bottom() - 8.0)], Stroke::new(lw(1.0), pal::graph_strong()));
    let (sung, note, by) = (sh.meter(autotune::TUNE_SUNG), sh.meter(autotune::TUNE_NOTE), sh.meter(autotune::TUNE_BY));
    if sung <= 0.0 {
        p.text(pos2(r.left() + 10.0, r.center().y), egui::Align2::LEFT_CENTER, "–", fid(16.0), pal::text_dim());
        return;
    }
    let name = |m: f32| crate::dsp::notes::OctaveConvention::FlStudio.midi_to_name(m.round() as i32);
    p.text(pos2(r.left() + 10.0, r.center().y), egui::Align2::LEFT_CENTER, name(sung), fid(14.0), pal::text_dim());
    p.text(pos2(r.left() + 56.0, r.center().y), egui::Align2::LEFT_CENTER, name(note), fid(18.0), pal::accent());
    let x = bar.center().x + bar.width() * 0.5 * (by / 2.0).clamp(-1.0, 1.0);
    p.rect_filled(Rect::from_two_pos(pos2(bar.center().x, bar.top()), pos2(x, bar.bottom())), cr(3.0), pal::accent());
    p.text(pos2(r.right() - 8.0, r.center().y), egui::Align2::RIGHT_CENTER, format!("{:+.0} ct", by * 100.0), fmono(11.0), pal::text());
}

/// Where the Voice leveler holds its fader (-24 to +24 dB).
fn ride_meter(ui: &mut Ui, sh: &Shared) {
    let h = 110.0;
    let (rect, _) = ui.allocate_exact_size(vec2(34.0, h + 14.0), Sense::hover());
    let bar = Rect::from_min_size(pos2(rect.left() + 10.0, rect.top()), vec2(14.0, h));
    let p = ui.painter();
    p.rect_filled(bar, cr(2.0), pal::meter_back());
    let db = sh.meter(speech::LEVEL_GAIN).clamp(-24.0, 24.0);
    let y = bar.center().y - h * 0.5 * db / 24.0;
    p.rect_filled(Rect::from_two_pos(pos2(bar.left(), bar.center().y), pos2(bar.right(), y)), cr(2.0), pal::target());
    p.line_segment([bar.left_center(), bar.right_center()], Stroke::new(lw(1.0), pal::text_dim()));
    p.text(pos2(bar.center().x, rect.top() + h + 7.0), egui::Align2::CENTER_CENTER, format!("{db:+.1}"), fmono(9.0), pal::text_dim());
}

/// The bands of the Dynamic EQ: the curve as set, and as it is now.
fn dyneq_graph(ui: &mut Ui, sh: &Shared) {
    use crate::plugins::builtin::dynamics::{DYN_EACH, DYN_FROM};
    let w = ui.available_width().clamp(260.0, 700.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 120.0), Sense::hover());
    let g = ui.painter_at(r);
    g.rect_filled(r, cr(4.0), pal::graph());
    freq_grid(ui, r, 24.0);
    let band = |k: usize, i: usize| sh.get(DYN_FROM + k * DYN_EACH + i);
    let shape = |k: usize, gain: f32, f: f32| {
        if gain == 0.0 {
            return 0.0;
        }
        let (oct, wide) = ((f / band(k, 1)).log2(), band(k, 2));
        match band(k, 0) as usize {
            0 => gain / (1.0 + (2.0 * oct / wide).powi(2)),
            1 => gain / (1.0 + 4f32.powf(oct)),
            _ => gain / (1.0 + 4f32.powf(-oct)),
        }
    };
    freq_curve(ui, r, 24.0, pal::graph_strong(), 1.0, |f| (0..6).map(|k| shape(k, band(k, 3), f)).sum());
    freq_curve(ui, r, 24.0, pal::accent(), 2.0, |f| (0..6).map(|k| shape(k, sh.meter(k), f)).sum());
}

/// Gate state: a light that is lit while the gate is open.
fn gate_light(ui: &mut Ui, sh: &Shared) {
    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 124.0), Sense::hover());
    let g = sh.meter(gate::METER_GAIN).clamp(0.0, 1.0);
    let c = pos2(rect.center().x, rect.top() + 20.0);
    ui.painter().circle_filled(c, 10.0, crate::ui::color::blend(pal::dk(50, 50, 50), pal::good(), g.clamp(0.0, 1.0)));
    ui.painter().text(pos2(c.x, c.y + 20.0), egui::Align2::CENTER_CENTER, if g > 0.5 { "open" } else { "closed" }, fid(10.0), pal::text_dim());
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
    ui.painter_at(r).line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), pal::target().gamma_multiply(0.6)));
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
    p.rect_filled(r, cr(4.0), pal::graph());
    let v = sh.meter(modfx::ORBIT_METER).clamp(-1.0, 1.0);
    let x = r.left() + 10.0 + (r.width() - 20.0) * (0.5 + 0.5 * v);
    p.line_segment([pos2(r.left() + 10.0, r.center().y), pos2(r.right() - 10.0, r.center().y)], Stroke::new(lw(1.0), pal::text_dim()));
    p.circle_filled(pos2(x, r.center().y), 6.0, pal::accent());
    p.text(pos2(r.left() + 4.0, r.bottom() - 4.0), egui::Align2::LEFT_BOTTOM, "L", fid(9.0), pal::text_dim());
    p.text(pos2(r.right() - 4.0, r.bottom() - 4.0), egui::Align2::RIGHT_BOTTOM, "R", fid(9.0), pal::text_dim());
}

// ---------------------------------------------------------------- analysis

/// Full spectrum analyser: smoothed level, peak hold, C notes along the bottom, and the
/// frequency / note under the mouse.
fn spectrum_panel(ui: &mut Ui, sh: &Shared) {
    let Some(sc) = &sh.scope else { return };
    let w = ui.available_width().max(300.0);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 220.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    const TOP: f32 = 6.0;
    const RANGE: f32 = 96.0;
    let y_of = |db: f32| r.top() + r.height() * ((TOP - db) / RANGE).clamp(0.0, 1.0);
    // grid: decades, dB every 12, and every C (FL naming: C5 = middle C)
    for dec in [100.0f32, 1000.0, 10000.0] {
        let x = x_of_f(r, dec);
        p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), pal::graph_grid()));
    }
    for k in 0..9 {
        let db = -(k as f32) * 12.0;
        let y = y_of(db);
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(lw(1.0), if k == 0 { pal::graph_strong() } else { pal::graph_grid() }));
        p.text(pos2(r.left() + 3.0, y + 1.0), egui::Align2::LEFT_TOP, format!("{db}"), fid(9.0), pal::text_dim());
    }
    for oct in 1..=9 {
        let f = 261.626 * 2f32.powi(oct - 5);
        let x = x_of_f(r, f);
        p.line_segment([pos2(x, r.bottom() - 10.0), pos2(x, r.bottom())], Stroke::new(lw(1.0), pal::dk(70, 70, 70)));
        p.text(pos2(x + 2.0, r.bottom() - 1.0), egui::Align2::LEFT_BOTTOM, format!("C{oct}"), fid(9.0), pal::text_dim());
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
    p.add(egui::Shape::line(pts, Stroke::new(lw(1.5), pal::wave())));
    if vals[analysis::SP_HOLD] > 0.5 {
        let pts: Vec<Pos2> = hold.iter().enumerate().map(|(i, db)| pos2(r.left() + i as f32, y_of(*db))).collect();
        p.add(egui::Shape::line(pts, Stroke::new(lw(1.0), pal::accent().gamma_multiply(0.6))));
    }
    if let Some(m) = resp.hover_pos() {
        let f = f_of_x(r, m.x);
        let midi = 69.0 + 12.0 * (f / 440.0).log2();
        let note = crate::dsp::notes::OctaveConvention::FlStudio.midi_to_name(midi.round() as i32);
        let cents = (midi - midi.round()) * 100.0;
        p.line_segment([pos2(m.x, r.top()), pos2(m.x, r.bottom())], Stroke::new(lw(1.0), pal::dk(110, 110, 110)));
        p.text(pos2(r.right() - 6.0, r.top() + 4.0), egui::Align2::RIGHT_TOP, format!("{f:.0} Hz  {note} {cents:+.0} ct  {:.1} dB", level(f)), fid(11.0), pal::text());
    }
}

/// Oscilloscope: the latest `Time` ms, started on a zero crossing.
fn scope_panel(ui: &mut Ui, sh: &Shared) {
    let Some(sc) = &sh.scope else { return };
    let w = ui.available_width().max(300.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 180.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    for k in 1..4 {
        let y = r.top() + r.height() * k as f32 / 4.0;
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(lw(1.0), if k == 2 { pal::graph_strong() } else { pal::graph_grid() }));
    }
    for k in 1..10 {
        let x = r.left() + r.width() * k as f32 / 10.0;
        p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), pal::graph_grid()));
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
    p.add(egui::Shape::line(pts, Stroke::new(lw(1.5), pal::wave())));
    p.text(pos2(r.right() - 6.0, r.top() + 4.0), egui::Align2::RIGHT_TOP, format!("{:.1} ms / div", vals[analysis::OS_TIME] / 10.0), fid(10.0), pal::text_dim());
}

/// Tuner: the note, its cents offset on a needle, and the frequency.
fn tuner_panel(ui: &mut Ui, sh: &Shared) {
    let Some(sc) = &sh.scope else { return };
    let (r, _) = ui.allocate_exact_size(vec2(260.0, 120.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(6.0), pal::bg_deep());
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
    p.rect_filled(bar, cr(3.0), pal::dk(36, 36, 36));
    p.line_segment([pos2(bar.center().x, bar.top() - 6.0), pos2(bar.center().x, bar.bottom() + 6.0)], Stroke::new(lw(1.0), pal::text_dim()));
    let Some(hz) = hz else {
        p.text(r.center() - vec2(0.0, 14.0), egui::Align2::CENTER_CENTER, "–", fid(36.0), pal::text_dim());
        return;
    };
    let midi = 69.0 + 12.0 * (hz / reference).log2();
    let near = midi.round();
    let cents = (midi - near) * 100.0;
    let col = if cents.abs() < 5.0 { pal::good() } else if cents.abs() < 20.0 { pal::warn() } else { pal::target() };
    let name = crate::dsp::notes::OctaveConvention::FlStudio.midi_to_name(near as i32);
    p.text(r.center() - vec2(0.0, 18.0), egui::Align2::CENTER_CENTER, name, fid(36.0), col);
    let nx = bar.center().x + bar.width() * 0.5 * (cents / 50.0).clamp(-1.0, 1.0);
    p.rect_filled(Rect::from_center_size(pos2(nx, bar.center().y), vec2(4.0, 16.0)), cr(2.0), col);
    p.text(pos2(bar.left(), r.bottom() - 6.0), egui::Align2::LEFT_BOTTOM, format!("{cents:+.0} ct"), fid(11.0), col);
    p.text(pos2(bar.right(), r.bottom() - 6.0), egui::Align2::RIGHT_BOTTOM, format!("{hz:.2} Hz"), fid(11.0), pal::text_dim());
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
