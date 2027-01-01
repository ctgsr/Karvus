//! Mixer: one strip per track (in group order) and the master at the trailing edge, each
//! with its output, inserts (a plugin FX chain), sends to groups (the master: the monitor
//! section), balance, a fader with a meter, level and peak readouts, and state chips.
//! Sections fold together and keep the same height in every strip, so the faders line up.

use crate::ui::HintExt as _;
use super::track_color;
use crate::app::App;
use crate::plugins::PluginRef;
use crate::ui::theme::*;
use crate::ui::widgets::Reorder;
use egui::{vec2, RichText, Ui};

enum Action {
    AddFx(Option<u64>, PluginRef),
    RemoveFx(Option<u64>, u64),
    /// Move an effect in its chain: (track, from, to).
    Move(Option<u64>, usize, usize),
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
    /// A new send from a track to a group.
    AddSend(u64, u64),
}

const PANEL_W: f32 = 460.0;
/// Strip widths (all track strips alike; the master a little wider).
const STRIP_W: f32 = 112.0;
const MASTER_W: f32 = 128.0;
/// One insert or send row.
const ROW: f32 = 18.0;
/// The strip's fixed parts (header, section titles, balance, readouts, chips, number).
const FIXED_H: f32 = 236.0;
/// The fader never gets shorter than this.
const MIN_FADER: f32 = 120.0;

/// What every strip shares so that sections and faders line up across the mixer: rows per
/// section (the most any strip has, plus one empty slot) and the fader height.
#[derive(Clone, Copy)]
struct Layout {
    inserts: usize,
    sends: usize,
    /// Rows shown per section: when the window is short, the lists scroll inside a box of
    /// this many rows (the same in every strip) rather than squeezing the faders.
    inserts_shown: usize,
    sends_shown: usize,
    fader_h: f32,
}

/// Height of `n` rows.
fn rows_h(n: usize) -> f32 {
    n as f32 * (ROW + 2.0)
}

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
    // in a narrow dock the effect panel gives up width so the master keeps its place
    let panel_w = PANEL_W.min(full.width() - MASTER_W - 30.0).max(240.0);
    // (the master on the left: everything the other way round)
    let left = app.prefs.layout.master == crate::ui::layouts::Side::Left;
    let flip = |r: egui::Rect| if left { egui::Rect::from_x_y_ranges(full.left() + full.right() - r.right()..=full.left() + full.right() - r.left(), r.y_range()) } else { r };
    let strips_rect = if has_panel { egui::Rect::from_min_max(full.min, egui::pos2((full.right() - panel_w - 8.0).max(full.left()), full.bottom())) } else { full };
    ui.allocate_rect(full, egui::Sense::hover());
    // the master sits at the trailing edge; the tracks scroll beside it
    let master_rect = egui::Rect::from_min_max(egui::pos2((strips_rect.right() - MASTER_W - 12.0).max(strips_rect.left()), strips_rect.top()), strips_rect.max);
    let tracks_rect = egui::Rect::from_min_max(strips_rect.min, egui::pos2((master_rect.left() - 6.0).max(strips_rect.left()), strips_rect.bottom()));
    let (master_rect, tracks_rect) = (flip(master_rect), flip(tracks_rect));
    let ids: Vec<u64> = app.daw.project.tree(true).into_iter().map(|(id, _)| id).collect();
    let p = &app.daw.project;
    let most_fx = ids.iter().filter_map(|id| p.track(*id)).map(|t| t.fx.len()).chain(std::iter::once(p.master_fx.len())).max().unwrap_or(0);
    let most_sends = ids.iter().filter_map(|id| p.track(*id)).map(|t| t.sends.len()).max().unwrap_or(0);
    let fold_id = egui::Id::NULL.with("mixer_sections_open");
    let open: (bool, bool) = ui.data(|d| d.get_temp(fold_id)).unwrap_or((true, true));
    // the master shows its monitor section where the tracks have their sends: two rows
    let (inserts, sends) = (most_fx + 1, (most_sends + 1).max(2));
    // room for the sections once the fader has its minimum
    let room = ((strips_rect.height() - FIXED_H - MIN_FADER) / (ROW + 2.0)).floor().max(0.0) as usize;
    let (ins_want, snd_want) = (if open.0 { inserts } else { 0 }, if open.1 { sends } else { 0 });
    let (inserts_shown, sends_shown) = if ins_want + snd_want <= room {
        (inserts, sends)
    } else {
        let s = snd_want.min(3);
        (room.saturating_sub(s).max(3).min(inserts), s.max(2).min(sends))
    };
    let shown = (if open.0 { inserts_shown } else { 0 }) + if open.1 { sends_shown } else { 0 };
    let lay = Layout { inserts, sends, inserts_shown, sends_shown, fader_h: (strips_rect.height() - FIXED_H - rows_h(shown)).clamp(MIN_FADER, 340.0) };
    let mut open_now = open;
    let mut sui = ui.new_child(egui::UiBuilder::new().max_rect(tracks_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    sui.set_clip_rect(tracks_rect);
    egui::ScrollArea::both().id_salt("mixer_strips").auto_shrink([false, false]).show(&mut sui, |ui| {
        ui.horizontal_top(|ui| {
            // group order; a folded group hides its tracks here too
            // strips scrolled out of view only take their room (they are all one size)
            let size_id = egui::Id::NULL.with("mixer_strip_size");
            // (the size measured last frame: the tallest strip drawn)
            let last: Option<egui::Vec2> = ui.data(|d| d.get_temp(size_id));
            let mut measured: Option<egui::Vec2> = None;
            for id in &ids {
                if let Some(sz) = measured.or(last) {
                    if !ui.is_rect_visible(egui::Rect::from_min_size(ui.cursor().min, sz)) {
                        ui.allocate_exact_size(sz, egui::Sense::hover());
                        continue;
                    }
                }
                let r = ui.scope(|ui| strip(app, ui, Some(*id), &mut action, &mut select, &lay, &mut open_now)).response.rect;
                measured = Some(measured.map_or(r.size(), |s| s.max(r.size())));
            }
            if let Some(sz) = measured {
                ui.data_mut(|d| d.insert_temp(size_id, sz));
            }
            if ids.is_empty() {
                ui.label(RichText::new("No tracks yet").color(pal::text_dim()));
            }
        });
    });
    let x = if left { master_rect.right() + 3.0 } else { master_rect.left() - 3.0 };
    ui.painter().line_segment([egui::pos2(x, master_rect.top() + 4.0), egui::pos2(x, master_rect.bottom() - 4.0)], egui::Stroke::new(lw(1.0), pal::bg_raised()));
    let mut mui = ui.new_child(egui::UiBuilder::new().max_rect(master_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    mui.set_clip_rect(master_rect);
    egui::ScrollArea::vertical().id_salt("mixer_master").auto_shrink([false, false]).show(&mut mui, |ui| {
        strip(app, ui, None, &mut action, &mut select, &lay, &mut open_now);
    });
    if open_now != open {
        ui.data_mut(|d| d.insert_temp(fold_id, open_now));
    }
    if has_panel {
        let pr = flip(egui::Rect::from_min_max(egui::pos2((full.right() - panel_w).max(full.left()), full.top()), full.max));
        ui.painter().rect_filled(pr, cr(6.0), pal::bg_raised().gamma_multiply(card_solid()));
        let mut pui = ui.new_child(egui::UiBuilder::new().max_rect(pr.shrink(8.0)).layout(egui::Layout::top_down(egui::Align::Min)));
        pui.set_clip_rect(pr);
        fx_panel(app, &mut pui, &mut action);
    }
    if let Some(s) = select {
        let mods = ui.input(|i| i.modifiers);
        app.daw.click_track(s, mods);
    }
    match action {
        Some(Action::AddFx(t, r)) => app.daw.add_fx(t, &r),
        Some(Action::RemoveFx(t, id)) => app.daw.remove_fx(t, id),
        Some(Action::Move(t, from, to)) => app.daw.move_fx(crate::daw::ChainAt::Track(t), from, to),
        Some(Action::Select(t, id)) => app.daw.fx_sel = Some((t, id)),
        Some(Action::AddSend(t, g)) => {
            app.daw.push_undo();
            let id = app.daw.project.new_id();
            if let Some(tr) = app.daw.project.track_mut(t) {
                tr.sends.push(crate::daw::project::TrackSend { id, to: g, amount: 0.5, pre: false, enabled: true });
            }
            app.daw.snap_dirty = true;
        }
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
                } else if let Err(e) = crate::plugins::open_editor(&mut **p) {
                    app.daw.status = Some(format!("{}: {e:#}", slot.name));
                }
            }
        }
        None => {}
    }
}

/// A section title that folds the section in every strip; `extra` draws buttons at its right.
fn section(ui: &mut Ui, title: &str, count: usize, open: &mut bool, extra: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.set_height(16.0);
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 50.0, 16.0), egui::Sense::click());
        let c = if r.hovered() { pal::text() } else { pal::text_dim() };
        let p = ui.painter();
        let x = rect.left() + 5.0;
        let y = rect.center().y;
        let tri = if *open { vec![egui::pos2(x - 3.5, y - 2.0), egui::pos2(x + 3.5, y - 2.0), egui::pos2(x, y + 2.5)] } else { vec![egui::pos2(x - 2.0, y - 3.5), egui::pos2(x + 2.5, y), egui::pos2(x - 2.0, y + 3.5)] };
        p.add(egui::Shape::convex_polygon(tri, c, egui::Stroke::NONE));
        let t = if count > 0 && !*open { format!("{title} ({count})") } else { title.to_string() };
        p.text(egui::pos2(rect.left() + 12.0, y), egui::Align2::LEFT_CENTER, t, fid(10.0), c);
        if r.hint("Fold or unfold this section in every strip").clicked() {
            *open = !*open;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            extra(ui);
        });
    });
}

/// An empty row keeping the sections of all strips the same height.
fn spacer_row(ui: &mut Ui) {
    ui.allocate_exact_size(vec2(ui.available_width(), ROW), egui::Sense::hover());
}

fn strip(app: &mut App, ui: &mut Ui, track: Option<u64>, action: &mut Option<Action>, select: &mut Option<u64>, lay: &Layout, open: &mut (bool, bool)) {
    use super::strip::{balance, chips, db_text, fader, peak_box, vmeter_peak, Chip, ChipKind};
    use crate::daw::automation::Target;
    use crate::daw::engine::{MON_DIM, MON_MONO, MON_MUTE};
    let selected = track.is_some_and(|t| app.daw.selected_tracks().contains(&t));
    let index = track.and_then(|id| app.daw.project.tracks.iter().position(|t| t.id == id));
    let (name, col, muted, frozen) = match track.and_then(|id| app.daw.project.track(id)) {
        Some(t) => (t.name.clone(), track_color(t.color), t.mute, t.frozen.is_some()),
        None => ("Master".to_string(), pal::accent(), false, false),
    };
    let meter_v = match track {
        Some(id) => app.daw.meters.get(&id).copied().unwrap_or([0.0; 2]),
        None => app.daw.master_meter,
    };
    let peak_key = track.unwrap_or(crate::daw::MASTER_PEAK);
    let pk = app.daw.peaks.get(&peak_key).copied().unwrap_or_default();
    // where "Copy to" can send effects: every other track and the master
    let mut dests: Vec<(Option<u64>, String)> = app.daw.project.tracks.iter().filter(|t| Some(t.id) != track).map(|t| (Some(t.id), t.name.clone())).collect();
    if track.is_some() {
        dests.push((None, "Master".into()));
    }
    let clip_names: Vec<String> = app.daw.fx_clipboard.iter().map(|c| c.r.name.clone()).collect();
    // where the track plays into, and the groups it could go to (not itself or one inside it)
    let p = &app.daw.project;
    let kind = track.and_then(|id| p.track(id)).map(|t| t.kind);
    let is_group = kind == Some(crate::daw::project::TrackKind::Group);
    let output = track.map(|id| p.parent_of(id).and_then(|g| p.track(g)).map(|g| g.name.clone()).unwrap_or("Master".into()));
    let outputs: Vec<(Option<u64>, String)> = match track {
        Some(id) => std::iter::once((None, "Master".to_string()))
            .chain(p.tree(false).into_iter().filter_map(|(g, depth)| p.track(g).filter(|t| t.kind == crate::daw::project::TrackKind::Group && !p.contains(id, g)).map(|t| (Some(g), format!("{}{}", "   ".repeat(depth), t.name)))))
            .collect(),
        None => Vec::new(),
    };
    // groups a send can go to (not itself, not one it already plays into through its parents)
    let send_dests: Vec<(u64, String)> = match track {
        Some(id) => p.tracks.iter().filter(|g| g.kind == crate::daw::project::TrackKind::Group && g.id != id && !p.contains(id, g.id)).map(|g| (g.id, g.name.clone())).collect(),
        None => Vec::new(),
    };
    let group_names: std::collections::HashMap<u64, String> = p.tracks.iter().map(|t| (t.id, t.name.clone())).collect();
    let members = track.filter(|_| is_group).map(|g| p.tracks.iter().filter(|t| p.parent_of(t.id) == Some(g)).count());
    let card = pal::bg_raised();
    let fill = if selected { crate::ui::color::blend(card, pal::text(), 0.06) } else { card };
    let mut reset_peak = false;
    egui::Frame::new().fill(fill.gamma_multiply(card_solid())).corner_radius(cr(6.0)).stroke(egui::Stroke::new(lw(1.0), if selected { pal::text().gamma_multiply(0.7) } else { crate::ui::color::blend(card, pal::text(), 0.05) })).inner_margin(egui::Margin { left: 5, right: 5, top: 0, bottom: 5 }).show(ui, |ui| {
        ui.set_width(if track.is_none() { MASTER_W } else { STRIP_W });
        ui.vertical(|ui| {
            // header: a colour bar and the name (dimmed when muted)
            let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), egui::Sense::hover());
            ui.painter().rect_filled(bar.expand2(vec2(5.0, 0.0)), egui::CornerRadius { nw: 6, ne: 6, sw: 0, se: 0 }, if muted { col.gamma_multiply(0.4) } else { col });
            let ink = if muted { pal::text_dim() } else if frozen { pal::accent() } else { pal::text() };
            let r = ui.add(egui::Label::new(RichText::new(&name).strong().color(ink)).sense(egui::Sense::click()).truncate());
            let r = if frozen { r.hint("Frozen: its instruments and inserts are rendered. Unfreeze it (right-click its header in the arrangement) to edit them.") } else { r };
            if r.clicked() {
                *select = track;
            }
            // the output row (all strips, so the sections below line up)
            ui.horizontal(|ui| {
                ui.set_height(ROW);
                if let (Some(id), Some(out)) = (track, &output) {
                    ui.label(RichText::new(match members {
                        Some(n) => format!("bus·{n} >"),
                        None => ">".into(),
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
                    .hint("Output: where this track's sound goes (the master, or a group track)");
                } else {
                    let dev = app.daw.engine.device_name.clone();
                    ui.add(egui::Label::new(RichText::new(format!("> {}", if dev.is_empty() { "no device".into() } else { dev })).small().color(pal::text_dim())).truncate());
                }
            });
            // ---- inserts
            let d = &mut app.daw;
            let n_fx = match track {
                Some(id) => d.project.track(id).map(|t| t.fx.len()).unwrap_or(0),
                None => d.project.master_fx.len(),
            };
            section(ui, "Inserts", n_fx, &mut open.0, |ui| {
                let paste = ui.add_enabled(!clip_names.is_empty(), egui::Button::new(RichText::new("P").size(ts(9.0))).small());
                let paste = paste.hint(format!("Paste the copied effects into this chain: {}. Right-click to replace the chain.", clip_names.join(", ")));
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
                let copy = ui.add(egui::Button::new(RichText::new("C").size(ts(9.0))).small()).hint("Copy this whole chain (right-click: copy to a track)");
                if copy.clicked() {
                    *action = Some(Action::Copy(track, None));
                }
                copy.context_menu(|ui| copy_to_menu(ui, &dests, track, None, action));
                super::chains::button(ui, d, crate::daw::ChainAt::Track(track), RichText::new("S").size(ts(9.0)), true);
            });
            let fx_sel = d.fx_sel;
            let mut dirty = false;
            if open.0 {
                ui.spacing_mut().item_spacing.y = 2.0;
                egui::ScrollArea::vertical().id_salt(("mixer_inserts", track)).max_height(rows_h(lay.inserts_shown)).auto_shrink([false, true]).show(ui, |ui| {
                if frozen {
                    ui.disable();
                }
                let list = match track {
                    Some(id) => app.daw.project.track_mut(id).map(|t| &mut t.fx),
                    None => Some(&mut app.daw.project.master_fx),
                };
                if let Some(list) = list {
                    let n = list.len();
                    let mut order = Reorder::new(true);
                    for (i, slot) in list.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            // power dot
                            let (dot, dr) = ui.allocate_exact_size(vec2(10.0, ROW), egui::Sense::click());
                            ui.painter().circle_filled(dot.center(), 3.5, if slot.enabled { pal::accent() } else { pal::bg_deep() });
                            if dr.hint("On / bypassed").clicked() {
                                slot.enabled = !slot.enabled;
                                dirty = true;
                            }
                            let has_ed = crate::plugins::caps(&slot.plugin).has_editor;
                            let sel = fx_sel == Some((track, slot.id));
                            let name = RichText::new(&slot.name).size(ts(10.0)).color(if slot.enabled { pal::text() } else { pal::text_dim() });
                            let r = ui.add_sized([ui.available_width(), ROW], egui::Button::new(name).selected(sel).truncate().corner_radius(cr(4.0)).sense(egui::Sense::click_and_drag()));
                            order.item(&r);
                            let r = r.hint(format!("{}: click for its parameters, double-click for its window, drag up or down to move it; right-click for more", slot.name));
                            if r.double_clicked() && has_ed {
                                *action = Some(Action::Edit(track, slot.id));
                            } else if r.clicked() {
                                *action = Some(Action::Select(track, slot.id));
                            }
                            r.context_menu(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label("Dry / wet");
                                    dirty |= ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).show_value(false)).changed();
                                });
                                if has_ed && ui.button("Plugin window").clicked() {
                                    *action = Some(Action::Edit(track, slot.id));
                                    ui.close();
                                }
                                if let Some((from, to)) = super::chains::move_items(ui, i, n) {
                                    *action = Some(Action::Move(track, from, to));
                                }
                                if ui.button("Copy").hint("Then Paste on any FX chain").clicked() {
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
                        });
                    }
                    if let Some((from, to)) = order.finish(ui) {
                        *action = Some(Action::Move(track, from, to));
                    }
                }
                // the empty slot, then padding to the longest chain
                let r = ui.add_sized([ui.available_width(), ROW], egui::Button::new(RichText::new("+ insert").size(ts(10.0)).color(pal::text_dim())).fill(pal::bg_deep()).corner_radius(cr(4.0)));
                egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                    ui.set_width(crate::ui::fit(ui, 440.0));
                    ui.set_max_height(460.0);
                    if let Some(crate::ui::plugins::Pick::Plugin(r)) = crate::ui::plugins::picker(app, ui, crate::ui::plugins::PickerMode::Effects, &format!("fx{track:?}")) {
                        *action = Some(Action::AddFx(track, r));
                        ui.close();
                    }
                });
                for _ in n_fx + 1..lay.inserts {
                    spacer_row(ui);
                }
                });
                ui.spacing_mut().item_spacing.y = 5.0;
            }
            let d = &mut app.daw;
            // ---- sends (the master: the monitor section)
            match track.and_then(|id| d.project.track_mut(id)) {
                Some(t) => {
                    let n_sends = t.sends.len();
                    section(ui, "Sends", n_sends, &mut open.1, |_| {});
                    if open.1 {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        egui::ScrollArea::vertical().id_salt(("mixer_sends", track)).max_height(rows_h(lay.sends_shown)).auto_shrink([false, true]).show(ui, |ui| {
                        let mut remove = None;
                        for s in t.sends.iter_mut() {
                            ui.horizontal(|ui| {
                                ui.set_height(ROW);
                                ui.spacing_mut().item_spacing.x = 2.0;
                                ui.spacing_mut().slider_width = 44.0;
                                let (dot, dr) = ui.allocate_exact_size(vec2(10.0, ROW), egui::Sense::click());
                                ui.painter().circle_filled(dot.center(), 3.5, if s.enabled { pal::accent() } else { pal::bg_deep() });
                                if dr.hint("On / off").clicked() {
                                    s.enabled = !s.enabled;
                                    dirty = true;
                                }
                                let n = group_names.get(&s.to).cloned().unwrap_or_default();
                                let r = ui.add(egui::Label::new(RichText::new(n).size(ts(10.0))).truncate().sense(egui::Sense::click()));
                                dirty |= ui.add(egui::Slider::new(&mut s.amount, 0.0..=1.5).show_value(false)).hint(format!("{} dB{}", db_text(s.amount), if s.pre { " (before the fader)" } else { "" })).changed();
                                r.context_menu(|ui| {
                                    if ui.checkbox(&mut s.pre, "Before the fader").hint("The send doesn't follow the track's fader and pan").changed() {
                                        dirty = true;
                                    }
                                    if ui.button("Remove send").clicked() {
                                        remove = Some(s.id);
                                        ui.close();
                                    }
                                });
                            });
                        }
                        if let Some(id) = remove {
                            t.sends.retain(|s| s.id != id);
                            dirty = true;
                        }
                        let tid = t.id;
                        ui.add_enabled_ui(!send_dests.is_empty(), |ui| {
                            ui.menu_button(RichText::new("+ send").size(ts(10.0)).color(pal::text_dim()), |ui| {
                                for (g, name) in &send_dests {
                                    if ui.button(name).clicked() {
                                        *action = Some(Action::AddSend(tid, *g));
                                        ui.close();
                                    }
                                }
                            })
                            .response
                            .hint("Send part of this track to a group track too (a reverb bus…)")
                            .on_disabled_hover_text("Add a group track to send to");
                        });
                        for _ in n_sends + 1..lay.sends {
                            spacer_row(ui);
                        }
                        });
                        ui.spacing_mut().item_spacing.y = 5.0;
                    }
                }
                None => {
                    section(ui, "Monitor", 0, &mut open.1, |_| {});
                    if open.1 {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let sh = d.engine.shared.clone();
                        let f = sh.monitor.load(std::sync::atomic::Ordering::Relaxed);
                        ui.horizontal(|ui| {
                            ui.set_height(ROW);
                            let hit = chips(ui, &[
                                Chip("Mono", f & MON_MONO != 0, ChipKind::Ghost, "Listen in mono (the speakers only: renders stay stereo)"),
                                Chip("Dim", f & MON_DIM != 0, ChipKind::Accent, "Dim the speakers by 20 dB"),
                                Chip("Mute", f & MON_MUTE != 0, ChipKind::Mute, "Silence the speakers (meters keep running)"),
                            ]);
                            if let Some(i) = hit {
                                sh.monitor.fetch_xor([MON_MONO, MON_DIM, MON_MUTE][i], std::sync::atomic::Ordering::Relaxed);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.set_height(ROW);
                            if ui.add_enabled(f != 0, egui::Button::new(RichText::new("Reset").size(ts(10.0))).small()).hint("Monitor back to normal").clicked() {
                                sh.monitor.store(0, std::sync::atomic::Ordering::Relaxed);
                            }
                        });
                        for _ in 2..lay.sends_shown {
                            spacer_row(ui);
                        }
                        ui.spacing_mut().item_spacing.y = 5.0;
                    }
                }
            }
            // ---- balance, fader, meter, readouts
            let mut changed = false;
            let fh = lay.fader_h;
            // (under automation they show what the lane does, and a hand on them wins)
            let lanes: Vec<Target> = track.map_or(vec![Target::MasterVolume], |id| vec![Target::TrackVolume(id), Target::TrackPan(id)]);
            let auto_vol = d.automated_vol(lanes[0]);
            match track {
                Some(id) => {
                    let mut pan = d.automated_pan(lanes[1]).or(d.project.track(id).map(|t| t.pan)).unwrap_or(0.0);
                    if balance(ui, &mut pan).changed() {
                        if let Some(t) = d.project.track_mut(id) {
                            t.pan = pan;
                        }
                        d.take_over(lanes[1]);
                    }
                }
                None => {
                    // the master has no balance: keep its fader level with the others
                    ui.allocate_exact_size(vec2(ui.available_width(), 26.0), egui::Sense::hover());
                }
            }
            let mut v = auto_vol.unwrap_or(track.and_then(|id| d.project.track(id)).map_or(d.project.master_volume, |t| t.volume));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                if fader(ui, &mut v, fh, col).changed() {
                    match track.and_then(|id| d.project.track_mut(id)) {
                        Some(t) => t.volume = v,
                        None => d.project.master_volume = v,
                    }
                    d.take_over(lanes[0]);
                }
                vmeter_peak(ui, meter_v, pk.peak, fh);
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let w = (ui.available_width() - 3.0) / 2.0;
                let (rect, _) = ui.allocate_exact_size(vec2(w, 16.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, cr(4.0), pal::bg_deep());
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, db_text(v), fmono(9.5), if auto_vol.is_some() { pal::accent() } else { pal::text() });
                reset_peak = peak_box(ui, pk.hold, w);
            });
            // ---- state chips
            let auto_on = d.lanes_on(&lanes);
            let auto_chip = auto_on.map(|on| Chip("A", on, ChipKind::Accent, "Volume and pan automation. On: the lanes move the fader and the balance. Moving one by hand turns its lane off; click to turn them on or off"));
            let mut toggle_auto = false;
            let (mut mute, mut solo) = (false, false);
            if let Some(t) = track.and_then(|id| d.project.track_mut(id)) {
                ui.vertical_centered(|ui| {
                    let mut list = vec![Chip("M", t.mute, ChipKind::Mute, "Mute (with every selected track, if this is one of them)"), Chip("S", t.solo, ChipKind::Solo, "Solo (with every selected track, if this is one of them)"), Chip("Ø", t.invert, ChipKind::Ghost, "Flip the polarity"), Chip("V", t.video_only, ChipKind::Accent, "Video only: no sound, only its video")];
                    if t.kind != crate::daw::project::TrackKind::Group {
                        list.push(Chip("R", t.armed, ChipKind::Record, "Arm for recording"));
                    }
                    let own = list.len();
                    list.extend(auto_chip);
                    match chips(ui, &list) {
                        Some(i) if i == own => toggle_auto = true,
                        Some(0) => mute = true,
                        Some(1) => solo = true,
                        Some(2) => t.invert = !t.invert,
                        Some(3) => t.video_only = !t.video_only,
                        Some(_) => t.armed = !t.armed,
                        None => return,
                    }
                    changed = true;
                });
            } else {
                let lat = d.engine.shared.latency();
                let txt = if lat > 0 { format!("PDC {:.1} ms", lat as f64 * 1000.0 / d.sr()) } else { String::new() };
                ui.horizontal(|ui| {
                    ui.set_height(18.0);
                    if let Some(c) = auto_chip {
                        toggle_auto = chips(ui, &[c]).is_some();
                    }
                    ui.label(RichText::new(txt).small().color(pal::text_dim())).hint("Plugin delay compensation: the plugins' look-ahead, lined up across tracks");
                });
            }
            if let Some(id) = track.filter(|_| mute) {
                d.toggle_mute(id);
            }
            if let Some(id) = track.filter(|_| solo) {
                d.toggle_solo(id);
            }
            if toggle_auto {
                d.set_lanes_on(&lanes, auto_on != Some(true));
            }
            if changed || dirty {
                d.snap_dirty = true;
            }
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(match index {
                    Some(i) => format!("{}", i + 1),
                    None => "M".into(),
                }).small().strong().color(pal::text_dim()));
            });
        });
    });
    if reset_peak {
        app.daw.peaks.entry(peak_key).or_default().reset_hold();
    }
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
        ui.label(RichText::new(&slot.name).strong().size(ts(15.0)).color(pal::wave()));
        ui.label(RichText::new(format!("{} · on {where_}", slot.r.format.label())).small().color(pal::text_dim())).hint(slot.r.path.display().to_string());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Close").hint("Close this panel").clicked() {
                d.fx_sel = None;
            }
            if ui.small_button("Remove").clicked() {
                *action = Some(Action::RemoveFx(track, id));
            }
        });
    });
    ui.horizontal(|ui| {
        dirty |= ui.checkbox(&mut slot.enabled, "On").hint("Off = bypassed").changed();
        ui.label(RichText::new("Dry / wet").small().color(pal::text_dim()));
        ui.spacing_mut().slider_width = 140.0;
        dirty |= ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).custom_formatter(|v, _| format!("{:.0}%", v * 100.0))).changed();
    });
    let plugin = slot.plugin.clone();
    let shared = slot.builtin.clone();
    // sidechain: another track's output drives the detector / carrier
    let keyed = match &shared {
        Some(sh) => crate::plugins::builtin::takes_sidechain(sh.desc.id),
        None => crate::plugins::caps(&plugin).takes_sidechain,
    };
    let follows = shared.as_ref().is_some_and(|sh| crate::plugins::builtin::follows_notes(sh.desc.id));
    if keyed {
        let tracks: Vec<(u64, String)> = d.project.tracks.iter().filter(|t| Some(t.id) != track).map(|t| (t.id, t.name.clone())).collect();
        let slot = match track {
            Some(t) => d.project.track_mut(t).and_then(|t| t.fx.iter_mut().find(|s| s.id == id)),
            None => d.project.master_fx.iter_mut().find(|s| s.id == id),
        };
        if let Some(slot) = slot {
            ui.horizontal(|ui| {
                let (label, none, tip) = if follows {
                    ("Notes from", "This track", "Which track's notes it follows: a voice on this track can sing the melody of another, even of a muted one")
                } else {
                    ("Sidechain", "None (own input)", "Another track's output (after its effects and fader, heard even when muted) drives this effect: ducking, keyed gating, a vocoder's carrier")
                };
                ui.label(RichText::new(label).small().color(pal::text_dim())).hint(tip);
                let name = slot.sidechain.and_then(|s| tracks.iter().find(|t| t.0 == s)).map(|t| t.1.clone()).unwrap_or(none.into());
                egui::ComboBox::from_id_salt(("sc", id)).width(150.0).selected_text(name).show_ui(ui, |ui| {
                    dirty |= ui.selectable_value(&mut slot.sidechain, None, none).changed();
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
