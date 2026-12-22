use crate::ui::HintExt as _;
use super::layout::preview_apply;
use super::theme::*;
use super::widgets::param;
use crate::app::App;
use crate::chain::SlotKind;
use crate::dsp::effects::EffectType;
use egui::{RichText, Ui};

pub fn panel(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.menu_button(RichText::new("+ Add effect").size(ts(14.0)), |ui| {
            egui::ScrollArea::vertical().max_height(500.0).show(ui, |ui| {
                let mut cat = "";
                for &ty in EffectType::ALL {
                    if ty.category() != cat {
                        cat = ty.category();
                        ui.label(RichText::new(cat).color(pal::accent()).small());
                    }
                    if ui.button(ty.name()).clicked() {
                        app.add_builtin(ty);
                        ui.close();
                    }
                }
            });
        });
        if ui.button("+ Add plugin…").clicked() {
            app.tab = crate::app::Tab::Plugins;
        }
        if !app.chain.is_empty() && ui.button("Clear chain").clicked() {
            app.chain.clear();
        }
    });
    if app.chain.is_empty() {
        ui.add_space(10.0);
        ui.label(RichText::new("The chain is empty. Add built-in effects or VST2 / VST3 / CLAP plugins; they run top to bottom over the selection (or the whole sample).").color(pal::text_dim()));
        return;
    }
    ui.add_space(4.0);
    let mut action: Option<(usize, i32)> = None; // (index, -1 up / +1 down / 0 remove)
    let n = app.chain.len();
    let mut status: Option<String> = None;
    for (i, slot) in app.chain.iter_mut().enumerate() {
        egui::Frame::new()
            .fill(if slot.enabled { pal::bg_raised() } else { pal::bg_deep() })
            .corner_radius(cr(6.0))
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.checkbox(&mut slot.enabled, "").hint("Enable / bypass");
                    let arrow = if slot.expanded { "[-]" } else { "[+]" };
                    let name = RichText::new(format!("{arrow} {}", slot.name())).strong().color(if slot.is_plugin() { pal::wave() } else { pal::text() });
                    if ui.add(egui::Label::new(name).sense(egui::Sense::click()).truncate()).clicked() {
                        slot.expanded = !slot.expanded;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("x").hint("Remove").clicked() {
                            action = Some((i, 0));
                        }
                        if i + 1 < n && ui.small_button("v").clicked() {
                            action = Some((i, 1));
                        }
                        if i > 0 && ui.small_button("^").clicked() {
                            action = Some((i, -1));
                        }
                    });
                });
                if !slot.expanded {
                    return;
                }
                ui.horizontal(|ui| {
                    ui.add_sized([118.0, 18.0], egui::Label::new(RichText::new("Dry / wet").color(pal::text_dim())));
                    ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0));
                });
                match &mut slot.kind {
                    SlotKind::Builtin { ty, values } => {
                        for (pi, d) in ty.params().iter().enumerate() {
                            param(ui, (slot.id, pi), d, &mut values[pi]);
                        }
                        if ty.params().is_empty() {
                            ui.label(RichText::new("No parameters.").color(pal::text_dim()).small());
                        }
                    }
                    SlotKind::Plugin { plugin, tail, filter } => {
                        ui.horizontal(|ui| {
                            if plugin.has_editor() {
                                if plugin.editor_open() {
                                    if ui.button("Close editor").clicked() {
                                        plugin.close_editor();
                                    }
                                } else if ui.button("Open editor").clicked() {
                                    if let Err(e) = crate::plugins::open_editor(&mut **plugin) {
                                        status = Some(format!("Editor failed: {e:#}"));
                                    }
                                }
                            }
                            ui.label("Tail");
                            ui.add(egui::DragValue::new(tail).range(0.0..=30.0).suffix(" s").speed(0.05))
                                .hint("Extra silence processed after the sample so reverb/delay tails are kept");
                        });
                        let count = plugin.param_count();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("{count} parameters")).color(pal::text_dim()).small());
                            ui.add(egui::TextEdit::singleline(filter).hint_text("filter…").desired_width(140.0));
                        });
                        let f = filter.to_lowercase();
                        let indices: Vec<usize> = (0..count)
                            .filter(|&k| f.is_empty() || plugin.param_info(k).map(|p| p.name.to_lowercase().contains(&f)).unwrap_or(false))
                            .collect();
                        egui::ScrollArea::vertical().id_salt(("pp", slot.id)).max_height(300.0).show_rows(ui, 22.0, indices.len(), |ui, rows| {
                            for &k in &indices[rows] {
                                let Some(info) = plugin.param_info(k) else { continue };
                                ui.horizontal(|ui| {
                                    ui.add_sized([130.0, 18.0], egui::Label::new(RichText::new(&info.name).color(pal::text_dim())).truncate());
                                    let mut v = info.value;
                                    let slider = egui::Slider::new(&mut v, 0.0..=1.0).show_value(false);
                                    let slider = if info.steps > 0 { slider.step_by(1.0 / info.steps as f64) } else { slider };
                                    let r = ui.add(slider);
                                    if r.changed() {
                                        plugin.set_param(k, v);
                                    }
                                    if r.double_clicked() {
                                        plugin.set_param(k, info.default);
                                    }
                                    ui.label(RichText::new(plugin.param_text(k)).monospace().small());
                                });
                            }
                        });
                    }
                }
            });
        ui.add_space(3.0);
    }
    if let Some(s) = status {
        app.status = s;
    }
    if let Some((i, a)) = action {
        match a {
            0 => {
                app.chain.remove(i);
            }
            -1 => app.chain.swap(i, i - 1),
            _ => app.chain.swap(i, i + 1),
        }
    }
    ui.add_space(6.0);
    let has_plugins = app.chain.iter().any(|s| s.is_plugin());
    if has_plugins {
        ui.label(RichText::new("Plugins render on the UI thread; the window may pause briefly.").small().color(pal::text_dim()));
    }
    if let Some(t) = preview_apply(ui, app.job.is_some()) {
        app.run_chain(t);
    }
}
