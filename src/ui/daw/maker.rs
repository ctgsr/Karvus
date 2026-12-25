//! The Formula panel of the piano roll: notes made by formulas and scripts, shown while they
//! are typed.

use super::super::theme::*;
use crate::daw::notescript::{self, load_saved, save_saved, Made, Saved, Way, World, FORMULAS, SCRIPTS};
use crate::daw::project::{ClipData, Note};
use crate::daw::DawState;
use crate::ui::HintExt;
use egui::{RichText, Ui};
use std::collections::HashMap;

pub struct Maker {
    clip: u64,
    original: Vec<Note>,
    len: f64,
    pub text: String,
    pub way: Option<Way>,
    pub sliders: HashMap<String, f64>,
    /// The notes that were there stay.
    pub add: bool,
    shown: Option<(String, Option<Way>, String, bool)>,
    made: Result<Made, String>,
    name: String,
    own: Option<Vec<Saved>>,
}

/// What was in the panel last, to go on with.
#[derive(Clone, Default)]
pub struct Last {
    text: String,
    way: Option<Way>,
    sliders: HashMap<String, f64>,
}

pub fn toggle(d: &mut DawState, cid: u64) {
    if d.pr.maker.is_some() {
        return close(d, false);
    }
    let Some((_, c)) = d.project.clip(cid) else { return };
    let ClipData::Midi(notes) = &c.data else { return };
    let (original, len) = (notes.clone(), c.len);
    d.push_undo();
    let l = d.pr.maker_last.clone().unwrap_or_else(|| Last { text: FORMULAS[0].3.into(), way: Some(Way { glide: FORMULAS[0].1, degrees: FORMULAS[0].2 }), sliders: HashMap::new() });
    d.pr.maker = Some(Maker { clip: cid, original, len, text: l.text, way: l.way, sliders: l.sliders, add: false, shown: None, made: Ok(Made::default()), name: String::new(), own: load_saved() });
}

/// Keep what it made, or put the notes back.
pub fn close(d: &mut DawState, keep: bool) {
    let Some(m) = d.pr.maker.take() else { return };
    d.pr.maker_last = Some(Last { text: m.text, way: m.way, sliders: m.sliders });
    if !keep || m.made.is_err() {
        if let Some(c) = d.project.clip_mut(m.clip) {
            (c.data, c.len) = (ClipData::Midi(m.original), m.len);
        }
    }
    d.snap_dirty = true;
}

/// The notes that `text` makes for a clip, from its selected notes (or all).
pub fn make(d: &DawState, clip: u64, notes: &[Note], len: f64, text: &str, way: Option<Way>, sliders: &HashMap<String, f64>) -> Result<Made, String> {
    let start = d.project.clip(clip).map_or(0.0, |c| c.1.start);
    let tempo = d.project.tempo();
    let any = notes.iter().any(|n| n.selected);
    let of: Vec<Note> = notes.iter().filter(|n| !n.slide && (!any || n.selected)).cloned().collect();
    let w = World { notes: &of, len, bar: tempo.bar_len(start), grid: if d.pr.snap > 0.0 { d.pr.snap } else { 0.25 }, bpm: tempo.bpm(start), ks: d.project.key_scale, sliders };
    match way {
        Some(way) => notescript::formula(text, way, &w),
        None => notescript::script(text, &w),
    }
}

/// `made` in the place of the notes it was made from.
pub fn placed(original: &[Note], made: &[Note], add: bool) -> Vec<Note> {
    let any = original.iter().any(|n| n.selected);
    let mut v: Vec<Note> = original.iter().filter(|n| add || (any && !n.selected)).cloned().map(|n| Note { selected: false, ..n }).collect();
    v.extend(made.iter().cloned());
    v.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
    v
}

pub fn panel(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let Some(mut m) = d.pr.maker.take() else { return };
    if m.clip != cid {
        d.pr.maker = Some(m);
        return close(d, false);
    }
    let mut end = None;
    egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let mut script = m.way.is_none();
            ui.selectable_value(&mut script, false, "Formula").hint("A pitch for every x (beats): 5 * sin(x). n counts grid steps, p goes from 0 to 1. A list is a chord, none a rest, a ? b : c a condition");
            ui.selectable_value(&mut script, true, "Script").hint("A small program that places notes: note(start, pitch, length, velocity). It only makes notes and can't reach anything else");
            if script != m.way.is_none() {
                m.way = (!script).then(Way::default);
            }
            if let Some(w) = &mut m.way {
                ui.separator();
                ui.selectable_value(&mut w.glide, false, "Steps").hint("A note for each grid step");
                ui.selectable_value(&mut w.glide, true, "Glide").hint("Long notes that follow the formula with their pitch");
                ui.checkbox(&mut w.degrees, "steps of the scale").hint("Its values count up the scale; off: semitones");
            }
            ui.separator();
            ui.menu_button("Start from", |ui| {
                let mut pick = |ui: &mut Ui, name: &str, text: &str, way: Option<Way>| {
                    if ui.button(name).clicked() {
                        (m.text, m.way) = (text.to_string(), way);
                        m.sliders.clear();
                        ui.close();
                    }
                };
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Formulas").small().color(pal::text_dim()));
                        FORMULAS.iter().for_each(|f| pick(ui, f.0, f.3, Some(Way { glide: f.1, degrees: f.2 })));
                    });
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Scripts").small().color(pal::text_dim()));
                        SCRIPTS.iter().for_each(|s| pick(ui, s.0, s.1, None));
                    });
                    if let Some(own) = m.own.as_ref().filter(|o| !o.is_empty()) {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Yours").small().color(pal::text_dim()));
                            own.iter().for_each(|s| pick(ui, &s.name, &s.text, s.way));
                        });
                    }
                });
            });
            if let Some(own) = &mut m.own {
                ui.add(egui::TextEdit::singleline(&mut m.name).hint_text("name").desired_width(90.0));
                let name = m.name.trim().to_string();
                if ui.add_enabled(!name.is_empty(), egui::Button::new("Keep")).hint("Under Start from; the same name replaces it").clicked() {
                    own.retain(|s| s.name != name);
                    own.push(Saved { name, text: m.text.clone(), way: m.way });
                    if let Err(e) = save_saved(own) {
                        d.status = Some(format!("Can't keep it: {e}"));
                    }
                }
                let at = own.iter().position(|s| s.name == m.name.trim());
                if let Some(i) = at {
                    if ui.button("Forget").hint("Remove the one of this name").clicked() {
                        own.remove(i);
                        let _ = save_saved(own);
                    }
                }
            }
            ui.checkbox(&mut m.add, "keep the notes").hint("Add to the notes that are there; off: in their place (only the selected ones, if there are some)");
            if ui.add_enabled(m.made.is_ok(), egui::Button::new(RichText::new("Apply").strong())).clicked() {
                end = Some(true);
            }
            if ui.button("Cancel").clicked() {
                end = Some(false);
            }
        });
        let rows = m.text.lines().count().clamp(1, 12);
        ui.add(egui::TextEdit::multiline(&mut m.text).code_editor().desired_rows(rows).desired_width(f32::INFINITY));
        let sliders = m.made.as_ref().map(|x| x.sliders.clone()).unwrap_or_default();
        if !sliders.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for s in sliders {
                    let mut v = s.value;
                    let whole = [s.lo, s.hi, s.value].iter().all(|v| v.fract() == 0.0) && s.hi - s.lo >= 4.0;
                    if ui.add(egui::Slider::new(&mut v, s.lo..=s.hi).step_by(if whole { 1.0 } else { 0.0 }).text(&s.name)).changed() {
                        m.sliders.insert(s.name, v);
                    }
                }
            });
        }
        match &m.made {
            Err(e) => {
                ui.label(RichText::new(e).small().color(pal::warn()));
            }
            Ok(x) => {
                for s in &x.said {
                    ui.label(RichText::new(s).small().color(pal::text_dim()));
                }
            }
        }
    });
    let mut set: Vec<_> = m.sliders.iter().map(|s| format!("{}={}", s.0, s.1)).collect();
    set.sort();
    let state = (m.text.clone(), m.way, format!("{} {:?} {set:?}", d.pr.snap, d.project.key_scale), m.add);
    if end.is_none() && m.shown.as_ref() != Some(&state) {
        m.shown = Some(state);
        m.made = make(d, cid, &m.original, m.len, &m.text, m.way, &m.sliders);
        // (a mistake while typing leaves what was there)
        if let (Ok(x), Some(c)) = (&m.made, d.project.clip_mut(cid)) {
            c.data = ClipData::Midi(placed(&m.original, &x.notes, m.add));
            c.len = m.len;
            super::pianoroll::grow_clip(d, cid);
        }
        d.snap_dirty = true;
    }
    d.pr.maker = Some(m);
    if let Some(keep) = end {
        close(d, keep);
    }
}
