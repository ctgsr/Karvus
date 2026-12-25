//! The Devices panel: the selected track's chain left to right (its instruments, then its
//! inserts), one card per device with its own controls. Drag a card's title to reorder the
//! inserts. With no track selected it shows the master chain.

use crate::ui::HintExt as _;
use crate::ui::theme::*;
use crate::app::App;
use crate::daw::project::InstKind;
use crate::ui::widgets::{move_item, Reorder};
use egui::{vec2, Color32, RichText, Sense, Ui};

/// Width of a device card: built-ins with card layouts are wider.
fn card_width(slot: &crate::daw::project::PluginSlot) -> f32 {
    match &slot.builtin {
        Some(sh) if sh.desc.id == crate::plugins::builtin::graph::ID => 1000.0,
        Some(sh) if super::devpanel::wants(sh.desc) => 620.0,
        Some(sh) if matches!(sh.desc.id, "karvus.eq" | "karvus.spectrum" | "karvus.compressor") => 520.0,
        Some(_) => 380.0,
        None => 380.0,
    }
}

enum Act {
    Remove(u64),
    Move(usize, usize),
    ShowInstrument,
    Add(crate::plugins::PluginRef),
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let track = app.daw.selected_track.filter(|t| app.daw.project.track(*t).is_some());
    let (title, col, kind) = match track.and_then(|t| app.daw.project.track(t)) {
        Some(t) => (t.name.clone(), super::track_color(t.color), Some(t.kind)),
        None => ("Master".to_string(), pal::accent(), None),
    };
    let mut act: Option<Act> = None;
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(4.0, 18.0), Sense::hover());
        ui.painter().rect_filled(r, cr(1.0), col);
        ui.label(RichText::new(&title).strong().size(ts(15.0)).color(col));
        ui.label(RichText::new(if track.is_some() { "instruments, then inserts, left to right" } else { "master inserts (select a track for its chain)" }).small().color(pal::text_dim()));
        let add = ui.button("+ Effect").hint("Add an effect at the end of the chain");
        egui::Popup::menu(&add).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(440.0);
            ui.set_max_height(460.0);
            if let Some(crate::ui::plugins::Pick::Plugin(r)) = crate::ui::plugins::picker(app, ui, crate::ui::plugins::PickerMode::Effects, "devices_fx") {
                act = Some(Act::Add(r));
                ui.close();
            }
        });
        super::chains::button(ui, &mut app.daw, crate::daw::ChainAt::Track(track), RichText::new("Chains"), false);
    });
    ui.add_space(2.0);
    let h = ui.available_height().max(120.0);
    let frozen = track.is_some_and(|t| app.daw.project.track(t).is_some_and(|t| t.frozen.is_some()));
    egui::ScrollArea::horizontal().id_salt("devices_scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if frozen {
                ui.disable();
            }
            let d = &mut app.daw;
            // the instruments
            if let (Some(tid), Some(crate::daw::project::TrackKind::Instrument)) = (track, kind) {
                let slots: Vec<(u64, String, bool, Option<crate::daw::project::PluginSlot>)> = d
                    .project
                    .track(tid)
                    .map(|t| {
                        t.instruments
                            .iter()
                            .map(|s| {
                                let p = match &s.kind {
                                    InstKind::Plugin(p) => Some(p.clone()),
                                    InstKind::Sampler(_) => None,
                                };
                                (s.id, s.name(), s.enabled, p)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if slots.is_empty() {
                    device_frame(ui, 220.0, h, pal::text_dim(), |ui| {
                        ui.label(RichText::new("No instrument").color(pal::text_dim()));
                        if ui.button("Add one…").clicked() {
                            act = Some(Act::ShowInstrument);
                        }
                    });
                }
                for (sid, name, enabled, plugin) in slots {
                    let w = plugin.as_ref().map(card_width).unwrap_or(260.0);
                    device_frame(ui, w, h, col, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("INST").small().monospace().color(col));
                            crate::ui::widgets::label_leaving(ui, 56.0, egui::Label::new(RichText::new(&name).strong().color(if enabled { pal::text() } else { pal::text_dim() })));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Rack").hint("Open the instrument rack (layers, key ranges, sampler)").clicked() {
                                    act = Some(Act::ShowInstrument);
                                }
                            });
                        });
                        match &plugin {
                            Some(p) => super::instrument::plugin_controls(ui, &p.plugin, p.builtin.as_deref(), &format!("dev_inst{sid}"), &mut d.plugin_filter),
                            None => {
                                ui.label(RichText::new("The sampler's settings are in the Instrument panel.").small().color(pal::text_dim()));
                                if ui.button("Edit sampler").clicked() {
                                    act = Some(Act::ShowInstrument);
                                }
                            }
                        }
                    });
                }
                // the signal goes on, into the inserts
                arrow(ui, h);
            }
            // the inserts
            let list = match track {
                Some(t) => d.project.track_mut(t).map(|t| &mut t.fx),
                None => Some(&mut d.project.master_fx),
            };
            let Some(list) = list else { return };
            let mut order = Reorder::new(false);
            let mut dirty = false;
            for (i, slot) in list.iter_mut().enumerate() {
                if i > 0 {
                    arrow(ui, h);
                }
                let w = card_width(slot);
                device_frame(ui, w, h, if slot.enabled { pal::accent() } else { pal::text_dim() }, |ui| {
                    ui.horizontal(|ui| {
                        dirty |= ui.checkbox(&mut slot.enabled, "").hint("On / bypassed").changed();
                        let handle = crate::ui::widgets::label_leaving(ui, 140.0, egui::Label::new(RichText::new(&slot.name).strong().color(if slot.enabled { pal::text() } else { pal::text_dim() })).sense(Sense::click_and_drag())).hint("Drag to move it in the chain");
                        order.item(&handle);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").hint("Remove").clicked() {
                                act = Some(Act::Remove(slot.id));
                            }
                            ui.spacing_mut().slider_width = 70.0;
                            dirty |= ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).show_value(false)).hint(format!("Dry / wet: {:.0}%", slot.mix * 100.0)).changed();
                            ui.label(RichText::new("mix").small().color(pal::text_dim()));
                        });
                    });
                    super::instrument::plugin_controls(ui, &slot.plugin, slot.builtin.as_deref(), &format!("dev_fx{}", slot.id), &mut d.plugin_filter);
                });
            }
            if list.is_empty() {
                device_frame(ui, 220.0, h, pal::text_dim(), |ui| {
                    ui.label(RichText::new("No effects").color(pal::text_dim()));
                    ui.label(RichText::new("+ Effect above adds one").small().color(pal::text_dim()));
                });
            }
            if let Some((from, to)) = order.finish(ui) {
                if from != to {
                    act = Some(Act::Move(from, to));
                }
            }
            if dirty {
                d.snap_dirty = true;
            }
        });
    });
    match act {
        Some(Act::Remove(id)) => app.daw.remove_fx(track, id),
        Some(Act::Move(from, to)) => {
            let list = match track {
                Some(t) => app.daw.project.track_mut(t).map(|t| &mut t.fx),
                None => Some(&mut app.daw.project.master_fx),
            };
            if let Some(list) = list {
                move_item(list, from, to);
                app.daw.snap_dirty = true;
            }
        }
        Some(Act::ShowInstrument) => app.daw.show(crate::daw::Win::Instrument),
        Some(Act::Add(r)) => app.daw.add_fx(track, &r),
        None => {}
    }
}

/// One device: a fixed-size card with a coloured top edge.
fn device_frame(ui: &mut Ui, w: f32, h: f32, edge: Color32, add: impl FnOnce(&mut Ui)) {
    let r = egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
        ui.set_width(w);
        ui.set_height(h - 14.0);
        ui.vertical(|ui| add(ui));
    });
    let top = egui::Rect::from_min_size(r.response.rect.min, vec2(r.response.rect.width(), 2.0));
    ui.painter().rect_filled(top, 0.0, edge);
}

/// The signal flowing from one device to the next.
fn arrow(ui: &mut Ui, h: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, h - 2.0), Sense::hover());
    let c = r.center();
    let s = egui::Stroke::new(lw(1.5), pal::text_dim());
    ui.painter().line_segment([c - vec2(4.0, 0.0), c + vec2(3.0, 0.0)], s);
    ui.painter().line_segment([c + vec2(3.0, 0.0), c + vec2(-1.0, -4.0)], s);
    ui.painter().line_segment([c + vec2(3.0, 0.0), c + vec2(-1.0, 4.0)], s);
}
