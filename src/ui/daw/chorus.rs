//! The Chorus builder window: type, pick or generate a sparta chorus pattern and lay it out
//! from the clips on number keys (`daw::chorus`, `DawState::build_chorus`).

use crate::app::App;
use crate::daw::chorus::{self, GenOpts, Preset, Rhythm};
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use egui::{RichText, Ui};

#[derive(Default)]
pub struct ChorusUi {
    pub open: bool,
    /// 0: pattern, 1: random.
    tab: u8,
    pub text: String,
    rhythm: Rhythm,
    /// The swing slider's value, kept while another rhythm is picked (0..1).
    swing: f32,
    /// The user's presets (read when the window opens).
    presets: Option<Vec<Preset>>,
    preset: Option<String>,
    save_name: String,
    /// Waiting for a second click: replace / delete this preset.
    confirm_replace: bool,
    confirm_delete: bool,
    gen_opts: Option<GenOpts>,
    generated: String,
    msg: Option<(bool, String)>,
}

pub fn open(c: &mut ChorusUi) {
    c.open = true;
    if c.text.is_empty() {
        c.text = chorus::BUILTIN[1].1.to_string();
        c.preset = Some(chorus::BUILTIN[1].0.to_string());
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.daw.chorus.open {
        return;
    }
    let mut open = true;
    egui::Window::new("Chorus builder")
        .id(egui::Id::NULL.with("karvus_chorus"))
        .open(&mut open)
        .default_pos(ui.ctx().content_rect().center() - egui::vec2(260.0, 200.0))
        .collapsible(false)
        .resizable(false)
        .default_width(520.0)
        .show(ui.ctx(), |ui| body(app, ui));
    app.daw.chorus.open = open;
}

fn body(app: &mut App, ui: &mut Ui) {
    let c = &mut app.daw.chorus;
    if c.presets.is_none() {
        c.presets = Some(chorus::load_presets());
    }
    ui.horizontal(|ui| {
        ui.selectable_value(&mut c.tab, 0, "Pattern");
        ui.selectable_value(&mut c.tab, 1, "Random");
    });
    ui.separator();
    if c.tab == 1 {
        random(app, ui);
    } else {
        pattern(app, ui);
    }
}

fn rhythm_label(r: Rhythm) -> String {
    match r {
        Rhythm::Normal => "Normal".into(),
        Rhythm::Triplets => "Triplets".into(),
        Rhythm::Swing(s) => format!("Swing {:.0}%", s * 100.0),
    }
}

fn pattern(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    // the clip on each number key
    let names: Vec<Option<String>> = (0..=9u8).map(|k| d.clip_on_key(k).map(|(_, c)| c.name.clone())).collect();
    let bpb = d.project.beats_per_bar.max(1) as f64;
    let c = &mut d.chorus;
    let user = c.presets.clone().unwrap_or_default();
    // presets
    ui.horizontal(|ui| {
        ui.label("Preset");
        let shown = c.preset.clone().unwrap_or_else(|| "(typed)".into());
        egui::ComboBox::from_id_salt(egui::Id::NULL.with("chorus_preset")).selected_text(shown).width(250.0).show_ui(ui, |ui| {
            for (name, p) in chorus::BUILTIN {
                if ui.selectable_label(c.preset.as_deref() == Some(name), *name).clicked() {
                    c.preset = Some(name.to_string());
                    c.text = p.to_string();
                    c.rhythm = if name.contains("Triplet") { Rhythm::Triplets } else { Rhythm::Normal };
                    c.confirm_delete = false;
                }
            }
            if !user.is_empty() {
                ui.separator();
                ui.label(RichText::new("Saved presets").small().color(pal::text_dim()));
                for p in &user {
                    if ui.selectable_label(c.preset.as_deref() == Some(&p.name), &p.name).clicked() {
                        c.preset = Some(p.name.clone());
                        c.text = p.pattern.clone();
                        c.rhythm = p.rhythm;
                        if let Rhythm::Swing(s) = p.rhythm {
                            c.swing = s;
                        }
                        c.confirm_delete = false;
                    }
                }
            }
        });
        let own = c.preset.as_ref().is_some_and(|n| user.iter().any(|p| &p.name == n));
        if own {
            let label = if c.confirm_delete { "Really delete?" } else { "Delete" };
            if ui.button(label).hint("Remove this saved preset for good (click twice)").clicked() {
                if c.confirm_delete {
                    let name = c.preset.take().unwrap_or_default();
                    let list: Vec<Preset> = user.iter().filter(|p| p.name != name).cloned().collect();
                    c.msg = Some(match chorus::save_presets(&list) {
                        Ok(()) => (true, format!("Deleted \"{name}\"")),
                        Err(e) => (false, format!("Could not save the presets: {e}")),
                    });
                    c.presets = Some(list);
                    c.confirm_delete = false;
                } else {
                    c.confirm_delete = true;
                }
            }
        }
    });

    // the pattern
    ui.add_space(4.0);
    let r = ui.add(egui::TextEdit::multiline(&mut c.text).font(egui::TextStyle::Monospace).desired_rows(3).desired_width(f32::INFINITY).hint_text("11_11_111_1_1_11222_2_222_222_2_"));
    let r = r.hint("1–9: the clip on that number key; _ rests. Length: -- 4th, - 8th, none 16th, + 32nd, ++ 64th. ~ vibrato, (50%) volume and opacity");
    if r.changed() {
        c.preset = None;
        c.confirm_delete = false;
    }
    ui.label(RichText::new("1-9 clip  _ rest  |  -- 4th  - 8th  (none) 16th  + 32nd  ++ 64th  |  ~ vibrato  (50%) level").monospace().size(10.5).color(pal::text_dim()));

    // what it says
    let parsed = chorus::parse(&c.text);
    let mut ok = false;
    match &parsed {
        Err(e) => {
            ui.label(RichText::new(e).color(pal::warn()));
        }
        Ok(t) => {
            let keys = chorus::keys(t);
            let beats: f64 = chorus::layout(t, c.rhythm).last().map(|(s, l)| s + l).unwrap_or(0.0);
            let missing: Vec<String> = keys.iter().filter(|k| names[**k as usize].is_none()).map(|k| k.to_string()).collect();
            let bars = beats / bpb;
            let used: Vec<String> = keys.iter().map(|k| match &names[*k as usize] {
                Some(n) => format!("{k}: {n}"),
                None => format!("{k}: –"),
            }).collect();
            ui.label(RichText::new(format!("{} steps  ·  {beats:.2} beats ({bars:.2} bars)  ·  {}", t.len(), used.join("  "))).small());
            if keys.is_empty() {
                ui.label(RichText::new("The pattern plays no clips").color(pal::warn()));
            } else if !missing.is_empty() {
                ui.label(RichText::new(format!("No clip on number key {}: right-click a clip > Number key, or select it and press Alt+number", missing.join(", "))).color(pal::warn()));
            } else {
                ok = true;
            }
        }
    }

    // rhythm and the tools
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.add_enabled(parsed.is_ok(), egui::Button::new("Reverse")).hint("Flip the order of the steps (each keeps its own length and marks)").clicked() {
            if let Ok(t) = chorus::reverse(&c.text) {
                c.text = t;
                c.preset = None;
            }
        }
        ui.separator();
        ui.label("Rhythm");
        egui::ComboBox::from_id_salt(egui::Id::NULL.with("chorus_rhythm")).selected_text(match c.rhythm {
            Rhythm::Normal => "Normal",
            Rhythm::Triplets => "Triplets",
            Rhythm::Swing(_) => "Swing",
        }).show_ui(ui, |ui| {
            ui.selectable_value(&mut c.rhythm, Rhythm::Normal, "Normal");
            ui.selectable_value(&mut c.rhythm, Rhythm::Triplets, "Triplets").hint("Every length ×2/3: three notes in the space of two");
            if ui.selectable_label(matches!(c.rhythm, Rhythm::Swing(_)), "Swing").hint("Every second 16th comes later; each 8th keeps its length").clicked() {
                c.rhythm = Rhythm::Swing(c.swing);
            }
        });
        if let Rhythm::Swing(s) = c.rhythm {
            let mut pct = s * 100.0;
            if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).suffix(" %").fixed_decimals(0)).hint("0 %: straight 16ths; 100 %: a dotted 16th and a 32nd").changed() {
                c.swing = pct / 100.0;
                c.rhythm = Rhythm::Swing(c.swing);
            }
        }
    });

    // save
    ui.horizontal(|ui| {
        ui.label("Save as");
        if ui.add(egui::TextEdit::singleline(&mut c.save_name).desired_width(200.0).hint_text("name")).changed() {
            c.confirm_replace = false;
        }
        let name = c.save_name.trim().to_string();
        let exists = user.iter().any(|p| p.name == name);
        let builtin = chorus::BUILTIN.iter().any(|(n, _)| *n == name);
        let label = if exists && c.confirm_replace { format!("Replace \"{name}\"?") } else { "Save".into() };
        let can = !name.is_empty() && !builtin && parsed.is_ok();
        let r = ui.add_enabled(can, egui::Button::new(label)).hint(if builtin { "That's a built-in preset's name" } else { "Keep this pattern and its rhythm as a preset" });
        if r.clicked() {
            if exists && !c.confirm_replace {
                c.confirm_replace = true;
            } else {
                let mut list: Vec<Preset> = user.iter().filter(|p| p.name != name).cloned().collect();
                list.push(Preset { name: name.clone(), pattern: c.text.trim().to_string(), rhythm: c.rhythm });
                c.msg = Some(match chorus::save_presets(&list) {
                    Ok(()) => (true, format!("Saved \"{name}\"")),
                    Err(e) => (false, format!("Could not save the presets: {e}")),
                });
                c.presets = Some(list);
                c.preset = Some(name);
                c.confirm_replace = false;
                c.save_name.clear();
            }
        }
    });

    // build
    ui.add_space(6.0);
    let grid = if d.snap > 0.0 { d.snap } else { 0.0 };
    let at = crate::ui::daw::snap_beat(d.position_beats().max(0.0), grid);
    let (bar, beat) = d.project.tempo().bar_at(at);
    ui.horizontal(|ui| {
        let b = ui.add_enabled(ok, egui::Button::new(RichText::new("Build at the playhead").strong()).min_size(egui::vec2(170.0, 26.0)));
        if b.hint("Copies of the numbered clips go on their tracks, one per step, trimmed to it; the playhead moves to the end").clicked() {
            if let Ok(t) = &parsed {
                let rhythm = d.chorus.rhythm;
                d.chorus.msg = Some(match d.build_chorus(t, rhythm, at) {
                    Ok((n, _)) => (true, format!("Placed {n} clips ({})", rhythm_label(rhythm))),
                    Err(e) => (false, e),
                });
            }
        }
        ui.label(RichText::new(format!("bar {}, beat {:.2}", bar + 1, beat + 1.0)).small().color(pal::text_dim()));
    });
    if let Some((good, m)) = &d.chorus.msg {
        ui.label(RichText::new(m).small().color(if *good { pal::text_dim() } else { pal::warn() }));
    }
}

fn random(app: &mut App, ui: &mut Ui) {
    let c = &mut app.daw.chorus;
    let o = c.gen_opts.get_or_insert_with(GenOpts::default);
    ui.label(RichText::new("Builds 4-beat phrases out of chorus habits: runs of one clip, X+_+ bursts, 1+4+4+4+ / 2+5+5+5+ stutters (4 and 5 only play like that), and short rests. Never more than four of one clip as 16ths in a row.").small().color(pal::text_dim()));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label("Clips");
        for k in 1..=9u8 {
            let mut on = o.pool.contains(&k);
            if ui.checkbox(&mut on, k.to_string()).changed() {
                if on {
                    o.pool.push(k);
                    o.pool.sort();
                } else {
                    o.pool.retain(|x| *x != k);
                }
            }
        }
    });
    egui::Grid::new(egui::Id::NULL.with("chorus_gen")).num_columns(2).show(ui, |ui| {
        ui.label("Phrases");
        ui.add(egui::Slider::new(&mut o.phrases, 1..=16)).hint("How many 4-beat phrases");
        ui.end_row();
        let pct = |ui: &mut Ui, label: &str, v: &mut f64, max: f64, hint: &str| {
            ui.label(label);
            let mut p = *v * 100.0;
            if ui.add(egui::Slider::new(&mut p, 0.0..=max).suffix(" %").fixed_decimals(0)).hint(hint).changed() {
                *v = p / 100.0;
            }
            ui.end_row();
        };
        pct(ui, "Note length", &mut o.bias, 100.0, "0 %: mostly 16ths (the classic sound); 100 %: mostly 8ths");
        pct(ui, "Rests", &mut o.rest, 50.0, "Chance of a short rest (never longer than a 16th in a row)");
        pct(ui, "Repeats", &mut o.repeat, 100.0, "Chance of a run of the same clip (2–4 16ths)");
        pct(ui, "Vibrato", &mut o.vibrato, 20.0, "Now and then a note with vibrato (~)");
        pct(ui, "Level dips", &mut o.level, 20.0, "Now and then a note at 50 % or 75 %");
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.button(RichText::new("Generate").strong()).clicked() {
            match chorus::generate(o, chorus::random_seed()) {
                Ok(t) => {
                    c.generated = chorus::to_text(&t);
                    c.msg = None;
                }
                Err(e) => c.msg = Some((false, e)),
            }
        }
        if ui.add_enabled(!c.generated.is_empty(), egui::Button::new("Use this pattern")).hint("Send it to the Pattern tab").clicked() {
            c.text = c.generated.clone();
            c.preset = None;
            c.tab = 0;
        }
    });
    if !c.generated.is_empty() {
        ui.add(egui::TextEdit::multiline(&mut c.generated).font(egui::TextStyle::Monospace).desired_rows(3).desired_width(f32::INFINITY));
    }
    if let Some((false, m)) = &c.msg {
        ui.label(RichText::new(m).small().color(pal::warn()));
    }
}
