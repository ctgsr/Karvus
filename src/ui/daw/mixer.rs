//! Mixer: the master, then one strip per track (in group order), each with volume, pan,
//! meter, its output (the master or a group) and a plugin FX chain.

use super::{meter, track_color};
use crate::app::App;
use crate::plugins::PluginRef;
use crate::ui::theme::*;
use egui::{vec2, RichText, Ui};

enum Action {
    AddFx(Option<u64>, PluginRef),
    RemoveFx(Option<u64>, u64),
    Move(Option<u64>, usize, i32),
    Edit(Option<u64>, u64),
    Select(Option<u64>, u64),
    /// Copy one effect (or the whole chain with None).
    Copy(Option<u64>, Option<u64>),
    /// Paste the copied effects: (track, replace the chain).
    Paste(Option<u64>, bool),
    /// Copy effects straight onto another track: (from track, effect or chain, to track).
    CopyTo(Option<u64>, Option<u64>, Option<u64>),
    /// Send a track into a group (None: the master).
    Output(u64, Option<u64>),
}

const PANEL_W: f32 = 460.0;

pub fn view(app: &mut App, ui: &mut Ui) {
    let mut action: Option<Action> = None;
    let mut select: Option<u64> = None;
    // drop a selection whose FX no longer exists
    if let Some((t, id)) = app.daw.fx_sel {
        let exists = match t {
            Some(tid) => app.daw.project.track(tid).map(|t| t.fx.iter().any(|s| s.id == id)).unwrap_or(false),
            None => app.daw.project.master_fx.iter().any(|s| s.id == id),
        };
        if !exists {
            app.daw.fx_sel = None;
        }
    }
    let full = ui.available_rect_before_wrap();
    let has_panel = app.daw.fx_sel.is_some();
    let strips_rect = if has_panel { egui::Rect::from_min_max(full.min, egui::pos2(full.right() - PANEL_W - 8.0, full.bottom())) } else { full };
    ui.allocate_rect(full, egui::Sense::hover());
    let mut sui = ui.new_child(egui::UiBuilder::new().max_rect(strips_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    sui.set_clip_rect(strips_rect);
    egui::ScrollArea::horizontal().id_salt("mixer_strips").auto_shrink([false, false]).show(&mut sui, |ui| {
        ui.horizontal_top(|ui| {
            strip(app, ui, None, &mut action, &mut select);
            ui.separator();
            // group order; a folded group hides its tracks here too
            for (id, _) in app.daw.project.tree(true) {
                strip(app, ui, Some(id), &mut action, &mut select);
            }
        });
    });
    if has_panel {
        let pr = egui::Rect::from_min_max(egui::pos2(full.right() - PANEL_W, full.top()), full.max);
        ui.painter().rect_filled(pr, 6.0, egui::Color32::from_rgb(28, 29, 37));
        let mut pui = ui.new_child(egui::UiBuilder::new().max_rect(pr.shrink(8.0)).layout(egui::Layout::top_down(egui::Align::Min)));
        pui.set_clip_rect(pr);
        fx_panel(app, &mut pui, &mut action);
    }
    if let Some(s) = select {
        app.daw.selected_track = Some(s);
    }
    match action {
        Some(Action::AddFx(t, r)) => app.daw.add_fx(t, &r),
        Some(Action::RemoveFx(t, id)) => app.daw.remove_fx(t, id),
        Some(Action::Move(t, i, dir)) => {
            let list = match t {
                Some(id) => app.daw.project.track_mut(id).map(|t| &mut t.fx),
                None => Some(&mut app.daw.project.master_fx),
            };
            if let Some(l) = list {
                let j = i as i32 + dir;
                if j >= 0 && (j as usize) < l.len() {
                    l.swap(i, j as usize);
                }
            }
            app.daw.snap_dirty = true;
        }
        Some(Action::Select(t, id)) => app.daw.fx_sel = Some((t, id)),
        Some(Action::Output(t, g)) => {
            if !app.daw.set_track_group(t, g) {
                app.daw.status = Some("A group can't go inside itself".into());
            }
        }
        Some(Action::Copy(t, id)) => {
            app.daw.fx_clipboard = app.daw.copy_fx(t, id);
            let n = app.daw.fx_clipboard.len();
            app.daw.status = Some(match (id, n) {
                (Some(_), _) => format!("Copied {}", app.daw.fx_clipboard.first().map(|c| c.r.name.as_str()).unwrap_or("effect")),
                (None, n) => format!("Copied the FX chain ({n} effect{})", if n == 1 { "" } else { "s" }),
            });
        }
        Some(Action::Paste(t, replace)) => {
            let fx = app.daw.fx_clipboard.clone();
            let n = app.daw.paste_fx(t, &fx, replace);
            if n > 0 {
                app.daw.status = Some(format!("Pasted {n} effect{}", if n == 1 { "" } else { "s" }));
            }
        }
        Some(Action::CopyTo(from, id, to)) => {
            let fx = app.daw.copy_fx(from, id);
            let n = app.daw.paste_fx(to, &fx, false);
            let dest = to.and_then(|t| app.daw.project.track(t)).map(|t| t.name.clone()).unwrap_or("Master".into());
            app.daw.status = Some(format!("Copied {n} effect{} to {dest}", if n == 1 { "" } else { "s" }));
        }
        Some(Action::Edit(t, id)) => {
            let list = match t {
                Some(tid) => app.daw.project.track(tid).map(|t| &t.fx),
                None => Some(&app.daw.project.master_fx),
            };
            if let Some(slot) = list.and_then(|l| l.iter().find(|s| s.id == id)) {
                let mut p = slot.plugin.lock();
                if p.editor_open() {
                    p.close_editor();
                } else if let Err(e) = p.open_editor() {
                    app.daw.status = Some(format!("{}: {e:#}", slot.name));
                }
            }
        }
        None => {}
    }
}

fn strip(app: &mut App, ui: &mut Ui, track: Option<u64>, action: &mut Option<Action>, select: &mut Option<u64>) {
    let selected = track.is_some() && app.daw.selected_track == track;
    let (name, col) = match track.and_then(|id| app.daw.project.track(id)) {
        Some(t) => (t.name.clone(), track_color(t.color)),
        None => ("MASTER".to_string(), pal::accent()),
    };
    let meter_v = match track {
        Some(id) => app.daw.meters.get(&id).copied().unwrap_or([0.0; 2]),
        None => app.daw.master_meter,
    };
    // where "Copy to" can send effects: every other track and the master
    let mut dests: Vec<(Option<u64>, String)> = app.daw.project.tracks.iter().filter(|t| Some(t.id) != track).map(|t| (Some(t.id), t.name.clone())).collect();
    if track.is_some() {
        dests.push((None, "Master".into()));
    }
    let clip_names: Vec<String> = app.daw.fx_clipboard.iter().map(|c| c.r.name.clone()).collect();
    // where the track plays into, and the groups it could go to (not itself or one inside it)
    let p = &app.daw.project;
    let is_group = track.and_then(|id| p.track(id)).is_some_and(|t| t.kind == crate::daw::project::TrackKind::Group);
    let output = track.map(|id| p.parent_of(id).and_then(|g| p.track(g)).map(|g| g.name.clone()).unwrap_or("Master".into()));
    let outputs: Vec<(Option<u64>, String)> = match track {
        Some(id) => std::iter::once((None, "Master".to_string()))
            .chain(p.tree(false).into_iter().filter_map(|(g, depth)| p.track(g).filter(|t| t.kind == crate::daw::project::TrackKind::Group && !p.contains(id, g)).map(|t| (Some(g), format!("{}{}", "   ".repeat(depth), t.name)))))
            .collect(),
        None => Vec::new(),
    };
    let members = track.filter(|_| is_group).map(|g| p.tracks.iter().filter(|t| p.parent_of(t.id) == Some(g)).count());
    egui::Frame::new()
        .fill(if selected { pal::bg_raised() } else if is_group { egui::Color32::from_rgb(33, 34, 45) } else { egui::Color32::from_rgb(28, 29, 37) })
        .corner_radius(6.0)
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(150.0);
            ui.vertical(|ui| {
                let r = ui.add(egui::Label::new(RichText::new(&name).strong().color(col)).sense(egui::Sense::click()).truncate());
                if r.clicked() {
                    *select = track;
                }
                if let (Some(id), Some(out)) = (track, &output) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(match members {
                            Some(n) => format!("GROUP · {n} in it · to"),
                            None => "to".into(),
                        }).small().color(pal::text_dim()));
                        ui.menu_button(RichText::new(out).small(), |ui| {
                            for (g, name) in &outputs {
                                if ui.selectable_label(output.as_deref() == Some(name.trim_start()), name).clicked() {
                                    *action = Some(Action::Output(id, *g));
                                    ui.close();
                                }
                            }
                        })
                        .response
                        .on_hover_text("Where this track's sound goes: the master, or a group track");
                    });
                }
                let d = &mut app.daw;
                let mut changed = false;
                match track.and_then(|id| d.project.track_mut(id)) {
                    Some(t) => {
                        ui.horizontal(|ui| {
                            changed |= ui.add(egui::Button::new("M").selected(t.mute).min_size(vec2(22.0, 18.0))).clicked() && {
                                t.mute = !t.mute;
                                true
                            };
                            changed |= ui.add(egui::Button::new("S").selected(t.solo).min_size(vec2(22.0, 18.0))).clicked() && {
                                t.solo = !t.solo;
                                true
                            };
                            meter(ui, meter_v, 80.0);
                        });
                        ui.horizontal(|ui| {
                            changed |= ui.add(egui::Slider::new(&mut t.volume, 0.0..=1.5).vertical().show_value(false)).changed();
                            ui.vertical(|ui| {
                                let db = 20.0 * t.volume.max(1e-6).log10();
                                ui.label(RichText::new(if t.volume <= 1e-6 { "-inf".into() } else { format!("{db:+.1} dB") }).small().monospace());
                                ui.label(RichText::new("Pan").small().color(pal::text_dim()));
                                ui.spacing_mut().slider_width = 70.0;
                                changed |= ui.add(egui::Slider::new(&mut t.pan, -1.0..=1.0).show_value(false)).changed();
                                if ui.small_button("C").on_hover_text("Center").clicked() {
                                    t.pan = 0.0;
                                    changed = true;
                                }
                            });
                        });
                    }
                    None => {
                        meter(ui, meter_v, 120.0);
                        ui.horizontal(|ui| {
                            changed |= ui.add(egui::Slider::new(&mut d.project.master_volume, 0.0..=1.5).vertical().show_value(false)).changed();
                            let v = d.project.master_volume;
                            ui.label(RichText::new(format!("{:+.1} dB", 20.0 * v.max(1e-6).log10())).small().monospace());
                        });
                    }
                }
                if changed {
                    d.snap_dirty = true;
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("FX").small().color(pal::text_dim()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let paste = ui.add_enabled(!clip_names.is_empty(), egui::Button::new(RichText::new("Paste").small()));
                        let paste = paste.on_hover_text(format!("Add the copied effects to this chain: {}. Right-click to replace the chain.", clip_names.join(", ")));
                        if paste.clicked() {
                            *action = Some(Action::Paste(track, false));
                        }
                        paste.context_menu(|ui| {
                            if ui.button("Add to the chain").clicked() {
                                *action = Some(Action::Paste(track, false));
                                ui.close();
                            }
                            if ui.button("Replace the chain").clicked() {
                                *action = Some(Action::Paste(track, true));
                                ui.close();
                            }
                        });
                        let copy = ui.small_button("Copy").on_hover_text("Copy this whole FX chain, with each effect's settings (right-click: copy to a track)");
                        if copy.clicked() {
                            *action = Some(Action::Copy(track, None));
                        }
                        copy.context_menu(|ui| copy_to_menu(ui, &dests, track, None, action));
                    });
                });
                let fx_sel = d.fx_sel;
                let list = match track {
                    Some(id) => d.project.track_mut(id).map(|t| &mut t.fx),
                    None => Some(&mut d.project.master_fx),
                };
                let mut dirty = false;
                if let Some(list) = list {
                    let n = list.len();
                    for (i, slot) in list.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            dirty |= ui.checkbox(&mut slot.enabled, "").on_hover_text("Enable / bypass").changed();
                            let (open, has_ed) = {
                                let mut p = slot.plugin.lock();
                                (p.editor_open(), p.has_editor())
                            };
                            let sel = fx_sel == Some((track, slot.id));
                            let w = ui.available_width() - if has_ed { 34.0 } else { 0.0 };
                            let name = RichText::new(&slot.name).small().color(if sel { egui::Color32::WHITE } else { egui::Color32::from_rgb(215, 218, 230) });
                            let r = ui.add_sized([w.max(40.0), 18.0], egui::Button::new(name).selected(sel).truncate());
                            let r = r.on_hover_text("Show parameters (double-click: open the plugin window; right-click: copy)");
                            if r.double_clicked() && has_ed {
                                *action = Some(Action::Edit(track, slot.id));
                            } else if r.clicked() {
                                *action = Some(Action::Select(track, slot.id));
                            }
                            r.context_menu(|ui| {
                                if ui.button("Copy").on_hover_text("Then Paste on any FX chain").clicked() {
                                    *action = Some(Action::Copy(track, Some(slot.id)));
                                    ui.close();
                                }
                                copy_to_menu(ui, &dests, track, Some(slot.id), action);
                                ui.separator();
                                if ui.button("Remove").clicked() {
                                    *action = Some(Action::RemoveFx(track, slot.id));
                                    ui.close();
                                }
                            });
                            if has_ed && ui.add(egui::Button::new(RichText::new(if open { "Hide" } else { "Edit" }).small()).selected(open)).on_hover_text("Open / close the plugin's own window").clicked() {
                                *action = Some(Action::Edit(track, slot.id));
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().slider_width = 60.0;
                            dirty |= ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).show_value(false)).on_hover_text("Dry / wet").changed();
                            if i > 0 && ui.small_button("^").clicked() {
                                *action = Some(Action::Move(track, i, -1));
                            }
                            if i + 1 < n && ui.small_button("v").clicked() {
                                *action = Some(Action::Move(track, i, 1));
                            }
                            if ui.small_button("x").clicked() {
                                *action = Some(Action::RemoveFx(track, slot.id));
                            }
                        });
                    }
                }
                if dirty {
                    d.snap_dirty = true;
                }
                let r = ui.button("+ FX");
                egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                    ui.set_width(440.0);
                    ui.set_max_height(460.0);
                    if let Some(crate::ui::plugins::Pick::Plugin(r)) = crate::ui::plugins::picker(app, ui, crate::ui::plugins::PickerMode::Effects, &format!("fx{track:?}")) {
                        *action = Some(Action::AddFx(track, r));
                        ui.close();
                    }
                });
            });
        });
}

/// "Copy to ▸ track": effect `fx` (or the chain) of `from` onto another track's chain.
fn copy_to_menu(ui: &mut Ui, dests: &[(Option<u64>, String)], from: Option<u64>, fx: Option<u64>, action: &mut Option<Action>) {
    ui.menu_button(if fx.is_some() { "Copy to" } else { "Copy chain to" }, |ui| {
        for (to, name) in dests {
            if ui.button(name).clicked() {
                *action = Some(Action::CopyTo(from, fx, *to));
                ui.close();
            }
        }
    });
}

/// Editor panel for the selected FX: plugin window button, bypass, dry/wet and every parameter.
fn fx_panel(app: &mut App, ui: &mut Ui, action: &mut Option<Action>) {
    let Some((track, id)) = app.daw.fx_sel else { return };
    let where_ = match track.and_then(|t| app.daw.project.track(t)) {
        Some(t) => t.name.clone(),
        None => "Master".into(),
    };
    let d = &mut app.daw;
    let list = match track {
        Some(t) => d.project.track_mut(t).map(|t| &mut t.fx),
        None => Some(&mut d.project.master_fx),
    };
    let Some(slot) = list.and_then(|l| l.iter_mut().find(|s| s.id == id)) else { return };
    let mut dirty = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(&slot.name).strong().size(15.0).color(pal::wave()));
        ui.label(RichText::new(format!("{} · on {where_}", slot.r.format.label())).small().color(pal::text_dim())).on_hover_text(slot.r.path.display().to_string());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Close").on_hover_text("Close this panel").clicked() {
                d.fx_sel = None;
            }
            if ui.small_button("Remove").clicked() {
                *action = Some(Action::RemoveFx(track, id));
            }
        });
    });
    ui.horizontal(|ui| {
        dirty |= ui.checkbox(&mut slot.enabled, "On").on_hover_text("Off = bypassed").changed();
        ui.label(RichText::new("Dry / wet").small().color(pal::text_dim()));
        ui.spacing_mut().slider_width = 140.0;
        dirty |= ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).custom_formatter(|v, _| format!("{:.0}%", v * 100.0))).changed();
    });
    let plugin = slot.plugin.clone();
    let shared = slot.builtin.clone();
    // sidechain: another track's output drives the detector / carrier
    let keyed = match &shared {
        Some(sh) => crate::plugins::builtin::takes_sidechain(sh.desc.id),
        None => plugin.lock().takes_sidechain(),
    };
    if keyed {
        let tracks: Vec<(u64, String)> = d.project.tracks.iter().filter(|t| Some(t.id) != track).map(|t| (t.id, t.name.clone())).collect();
        let slot = match track {
            Some(t) => d.project.track_mut(t).and_then(|t| t.fx.iter_mut().find(|s| s.id == id)),
            None => d.project.master_fx.iter_mut().find(|s| s.id == id),
        };
        if let Some(slot) = slot {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Sidechain").small().color(pal::text_dim())).on_hover_text("Another track's output (after its effects and fader, heard even when muted) drives this effect: ducking, keyed gating, a vocoder's carrier");
                let name = slot.sidechain.and_then(|s| tracks.iter().find(|t| t.0 == s)).map(|t| t.1.clone()).unwrap_or("None (own input)".into());
                egui::ComboBox::from_id_salt(("sc", id)).width(150.0).selected_text(name).show_ui(ui, |ui| {
                    dirty |= ui.selectable_value(&mut slot.sidechain, None, "None (own input)").changed();
                    for (tid, n) in &tracks {
                        dirty |= ui.selectable_value(&mut slot.sidechain, Some(*tid), n).changed();
                    }
                });
            });
        }
    }
    if dirty {
        d.snap_dirty = true;
    }
    ui.separator();
    super::instrument::plugin_controls(ui, &plugin, shared.as_deref(), &format!("fxp{id}"), &mut d.plugin_filter);
}
