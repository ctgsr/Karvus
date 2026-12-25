//! Choosing a scale by name: groups on the left, their scales on the right, or a search over all.

use crate::daw::notefn::{SCALES, USUAL};
use crate::daw::scales::{Named, NAMED};
use crate::daw::tuning::StepSet;
use crate::dsp::notes::Scale;
use crate::ui::theme::*;
use crate::ui::HintExt;
use eframe::egui::{self, vec2, RichText, Ui};

#[derive(Clone, Copy)]
pub enum Pick {
    Usual(Scale),
    Named(&'static Named),
}

/// What the left side has: a group of a tuning, all of a tuning ("" as the group), or (0) the usual ones.
type Page = (u8, &'static str);

const W: [f32; 2] = [150.0, 330.0];

/// `now`: the scale there is, to light it. `switch`: a scale of another tuning changes the song's.
pub fn picker(ui: &mut Ui, edo: u8, now: Option<(Scale, StepSet)>, switch: bool) -> Option<Pick> {
    let id = ui.scope_id().with("scale_picker");
    let (mut words, mut page) = ui.data(|d| d.get_temp::<(String, Page)>(id)).unwrap_or_default();
    let mut pick = None;
    ui.add(egui::TextEdit::singleline(&mut words).hint_text("Search: hijaz, raga, porcupine, pentatonic…").desired_width(W[0] + W[1]));
    let h = (ui.ctx().content_rect().height() * 0.45).clamp(120.0, 420.0);
    let find = words.trim().to_lowercase();
    let column = egui::Layout::top_down(egui::Align::Min);
    ui.horizontal_top(|ui| {
        if find.is_empty() {
            ui.allocate_ui_with_layout(vec2(W[0], h), column, |ui| {
                ui.set_min_size(vec2(W[0], h));
                egui::ScrollArea::vertical().id_salt("scale_groups").auto_shrink([false, false]).show(ui, |ui| pages(ui, edo, &mut page));
            });
        }
        let w = if find.is_empty() { W[1] } else { W[0] + W[1] };
        ui.allocate_ui_with_layout(vec2(w, h), column, |ui| {
            ui.set_min_size(vec2(w, h));
            egui::ScrollArea::vertical().id_salt(("scale_list", page, &find)).auto_shrink([false, false]).show(ui, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                let mut any = false;
                if page.0 == 0 || !find.is_empty() {
                    for s in Scale::ALL.into_iter().filter(|s| s.label().to_lowercase().contains(&find) && (switch || *s != Scale::Chromatic)) {
                        any = true;
                        let on = now.is_some_and(|n| n.1.is_empty() && n.0 == s);
                        if ui.selectable_label(on, if s == Scale::Chromatic { "No scale" } else { s.label() }).clicked() {
                            pick = Some(Pick::Usual(s));
                        }
                    }
                }
                let mut group = "";
                // (the tuning's own come first in a search, then those of 12)
                let mut hits: Vec<&Named> = NAMED.iter().filter(|n| if find.is_empty() { n.edo == page.0 && (page.1.is_empty() || n.group == page.1) } else { n.matches(&find) }).collect();
                if !find.is_empty() {
                    hits.sort_by_key(|n| (n.edo != edo, n.edo != 12, n.edo));
                } else if page.1.is_empty() {
                    hits.sort_by_key(|n| hits_order(n));
                }
                for n in hits {
                    any = true;
                    if find.is_empty() && page.1.is_empty() && n.group != group {
                        group = n.group;
                        ui.label(RichText::new(group).small().color(pal::text_dim()));
                    }
                    let on = now.is_some_and(|x| !x.1.is_empty() && (n.edo == edo || n.edo == 12) && n.set(edo) == x.1);
                    if row(ui, n, on, edo, switch) {
                        pick = Some(Pick::Named(n));
                    }
                }
                if !any {
                    ui.label(RichText::new("No scale of that name").color(pal::text_dim()));
                }
            });
        });
    });
    ui.data_mut(|d| d.insert_temp(id, (words, page)));
    pick
}

/// The place of a scale's group in the list.
fn hits_order(n: &Named) -> usize {
    NAMED.iter().position(|x| x.edo == n.edo && x.group == n.group).unwrap_or(0)
}

fn row(ui: &mut Ui, n: &Named, on: bool, edo: u8, switch: bool) -> bool {
    let steps = n.steps.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(" ");
    let mut tip = format!("Steps in {} EDO: {steps}", n.edo);
    if !n.also.is_empty() {
        tip += &format!("\nAlso: {}", n.also);
    }
    if n.edo != edo && n.edo != 12 {
        tip += &if switch { format!("\nChanges the song's tuning to {} EDO; its notes stay where they are", n.edo) } else { format!("\nIn {edo} EDO: the nearest steps") };
    }
    ui.horizontal(|ui| {
        let r = ui.selectable_label(on, if n.edo == edo { n.name() } else { n.label }).hint(tip);
        ui.label(RichText::new(steps).small().color(pal::text_dim()));
        r.clicked()
    })
    .inner
}

fn pages(ui: &mut Ui, edo: u8, page: &mut Page) {
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    let head = |ui: &mut Ui, t: String| ui.label(RichText::new(t).small().color(pal::text_dim()));
    let mut groups: Vec<Page> = Vec::new();
    for n in NAMED {
        if !groups.contains(&(n.edo, n.group)) {
            groups.push((n.edo, n.group));
        }
    }
    ui.selectable_value(page, (0, ""), "Usual");
    for e in if edo == 12 { vec![12] } else { vec![edo, 12] } {
        let mine: Vec<Page> = groups.iter().copied().filter(|g| g.0 == e).collect();
        if !mine.is_empty() {
            head(ui, if e == edo { format!("{e} EDO") } else { "From 12, in this tuning".into() });
        }
        for g in mine {
            ui.selectable_value(page, g, g.1);
        }
    }
    head(ui, "Other tunings".into());
    let mut rest: Vec<u8> = groups.iter().map(|g| g.0).filter(|e| *e != 12 && *e != edo).collect();
    rest.sort();
    rest.dedup();
    // (the ones with the most first would jump about: by number)
    for e in rest {
        let n = NAMED.iter().filter(|n| n.edo == e).count();
        ui.selectable_value(page, (e, ""), format!("{e} EDO ({n})")).hint(crate::daw::scales::about(e));
    }
}

/// A scale as a setting of a note tool: its place in `SCALES`.
pub fn param(ui: &mut Ui, name: &str, edo: u8, v: &mut f32) {
    ui.add_sized([118.0, 18.0], egui::Label::new(RichText::new(name).color(pal::text_dim())).truncate());
    let i = (v.round().max(0.0) as usize).min(SCALES.len() - 1);
    let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    egui::containers::menu::MenuButton::new(SCALES[i]).config(stay).ui(ui, |ui| {
        if let Some(p) = picker(ui, edo, None, false) {
            let at = match p {
                Pick::Usual(s) => USUAL.iter().position(|u| *u == s.label()),
                Pick::Named(n) => NAMED.iter().position(|x| std::ptr::eq(x, n)).map(|i| i + USUAL.len()),
            };
            *v = at.unwrap_or(i) as f32;
            ui.close();
        }
    });
}
