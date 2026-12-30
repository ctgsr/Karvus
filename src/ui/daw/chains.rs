//! Saved effect chains: one menu for every audio effect chain (tracks, groups, the master,
//! clips). Pick one to add it (or put it in place of what is there), or save this chain.

use crate::daw::{ChainAt, DawState};
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use egui::{RichText, Ui};

#[derive(Clone, Default)]
struct Menu {
    name: String,
    replace: bool,
    error: Option<String>,
}

/// "Move up" and "Move down" in the menu of effect `i` of `n`: (from, to).
pub fn move_items(ui: &mut Ui, i: usize, n: usize) -> Option<(usize, usize)> {
    let mut to = None;
    if ui.add_enabled(i > 0, egui::Button::new("Move up")).clicked() {
        to = Some((i, i - 1));
    }
    if ui.add_enabled(i + 1 < n, egui::Button::new("Move down")).clicked() {
        to = Some((i, i + 1));
    }
    if to.is_some() {
        ui.close();
    }
    to
}

/// A button that opens the menu for the chain at `at`. `label`: its text.
pub fn button(ui: &mut Ui, d: &mut DawState, at: ChainAt, label: RichText, small: bool) {
    let b = egui::Button::new(label);
    let r = ui.add(if small { b.small() } else { b }).hint("Saved effect chains: load one here, or save this chain with all its effects and settings");
    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_width(270.0);
        if menu(ui, d, at) {
            ui.close();
        }
    });
}

/// The menu's contents. True: a chain was loaded.
fn menu(ui: &mut Ui, d: &mut DawState, at: ChainAt) -> bool {
    let id = egui::Id::NULL.with("saved_chains");
    let mut m: Menu = ui.data(|x| x.get_temp(id)).unwrap_or_default();
    let (mut load, mut delete) = (None, None);
    ui.label(RichText::new("SAVED CHAINS").small().strong().color(pal::accent()));
    ui.checkbox(&mut m.replace, "Replace what is in the chain").hint("Off: the saved effects go after the ones already there");
    let all = crate::presets::fx_chains();
    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let mut own = false;
        for c in &all {
            if c.user && !own {
                own = true;
                ui.separator();
                ui.label(RichText::new("Yours").small().color(pal::text_dim()));
            }
            ui.horizontal(|ui| {
                let names: Vec<&str> = c.fx.iter().map(|f| f.plugin.name.as_str()).collect();
                if ui.selectable_label(false, &c.name).hint(names.join(" > ")).clicked() {
                    load = Some(c.clone());
                }
                if c.user && ui.small_button("×").hint("Delete this saved chain").clicked() {
                    delete = Some(c.name.clone());
                }
            });
        }
    });
    ui.separator();
    let any = d.fx_at(at).is_some_and(|l| !l.is_empty());
    ui.horizontal(|ui| {
        ui.add_enabled(any, egui::TextEdit::singleline(&mut m.name).hint_text(if any { "name for this chain" } else { "no effects here to save" }).desired_width(190.0));
        if ui.add_enabled(any && !m.name.trim().is_empty(), egui::Button::new("Save")).hint("A chain of yours with the same name is replaced").clicked() {
            match crate::presets::save_fx_chain(&m.name, &d.copy_fx_at(at, None)) {
                Ok(()) => {
                    d.status = Some(format!("Saved the chain \"{}\"", m.name.trim()));
                    (m.name, m.error) = (String::new(), None);
                }
                Err(e) => m.error = Some(format!("{e:#}")),
            }
        }
    });
    if let Some(n) = delete {
        m.error = crate::presets::delete_fx_chain(&n).err().map(|e| format!("{e:#}"));
    }
    let mut done = false;
    if let Some(c) = load {
        match d.load_fx_chain(at, &c, m.replace) {
            Ok(_) => done = true,
            Err(e) => m.error = Some(e),
        }
    }
    if let Some(e) = &m.error {
        ui.label(RichText::new(e).small().color(pal::warn()));
    }
    if done {
        m.error = None;
    }
    ui.data_mut(|x| x.insert_temp(id, m));
    done
}
