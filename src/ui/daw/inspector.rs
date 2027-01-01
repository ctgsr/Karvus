//! The inspector (left of the arrangement): the selected track's properties, inserts,
//! sends, fader and comment, and the selected clip with its number key and its own audio
//! and video effects.

use crate::ui::HintExt as _;
use super::strip::{balance, chips, db_text, fader, peak_box, vmeter_peak, Chip, ChipKind};
use super::track_color;
use crate::app::App;
use crate::daw::automation::Target;
use crate::daw::project::{ClipData, PluginSlot, TrackKind, TrackSend};
use crate::daw::ChainAt;
use crate::ui::fxpanel;
use crate::ui::theme::*;
use crate::ui::widgets::Reorder;
use crate::video::fx::VideoFx;
use egui::{vec2, CollapsingHeader, RichText, Ui};

pub fn view(app: &mut App, ui: &mut Ui) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.set_width(ui.available_width());
        match app.daw.selected_track.filter(|t| app.daw.project.track(*t).is_some()) {
            Some(tid) => track(app, ui, tid),
            None => {
                ui.label(RichText::new("INSPECTOR").small().strong().color(pal::accent()));
                ui.label(RichText::new("Select a track or a clip to see its settings here.").small().color(pal::text_dim()));
            }
        }
        if let Some(cid) = app.daw.selected_clip.filter(|c| app.daw.project.clip(*c).is_some()) {
            ui.add_space(6.0);
            clip(app, ui, cid);
        }
    });
}

fn heading(title: &str) -> CollapsingHeader<'_> {
    CollapsingHeader::new(RichText::new(title).small().strong().color(pal::text_dim())).default_open(true)
}

/// What was done to a list of effects.
#[derive(Default)]
struct RowsDid {
    clicked: Option<u64>,
    remove: Option<u64>,
    /// (from, to)
    moved: Option<(usize, usize)>,
    dirty: bool,
}

/// A chain's effects, one row each: on / off, the name (drag it up or down, or right-click
/// it, to move the effect) and ×.
fn fx_rows(ui: &mut Ui, list: &mut [PluginSlot], sel: Option<u64>, click: &str) -> RowsDid {
    let mut did = RowsDid::default();
    let mut order = Reorder::new(true);
    let n = list.len();
    for (i, slot) in list.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            did.dirty |= ui.checkbox(&mut slot.enabled, "").hint("On / bypassed").changed();
            // the × first, from the right, so a long name can't push it out
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("×").hint("Remove").clicked() {
                    did.remove = Some(slot.id);
                }
                let name = egui::Button::new(RichText::new(&slot.name).small()).selected(sel == Some(slot.id)).truncate().sense(egui::Sense::click_and_drag());
                let r = ui.add_sized([ui.available_width().max(30.0), 18.0], name);
                order.item(&r);
                let r = r.hint(format!("{click}. Drag up or down, or right-click, to move it in the chain"));
                if r.clicked() {
                    did.clicked = Some(slot.id);
                }
                r.context_menu(|ui| {
                    if let Some(m) = super::chains::move_items(ui, i, n) {
                        did.moved = Some(m);
                    }
                    ui.separator();
                    if ui.button("Remove").clicked() {
                        did.remove = Some(slot.id);
                        ui.close();
                    }
                });
            });
        });
    }
    if let Some(m) = order.finish(ui) {
        did.moved = Some(m);
    }
    did
}

fn track(app: &mut App, ui: &mut Ui, tid: u64) {
    let d = &mut app.daw;
    let p = &d.project;
    let Some(t) = p.track(tid) else { return };
    let col = track_color(t.color);
    let kind = match t.kind {
        TrackKind::Instrument => "Instrument track",
        TrackKind::Audio => "Audio track",
        TrackKind::Group => "Group track (bus)",
    };
    let outputs: Vec<(Option<u64>, String)> = std::iter::once((None, "Master".to_string())).chain(p.tracks.iter().filter(|g| g.kind == TrackKind::Group && !p.contains(tid, g.id)).map(|g| (Some(g.id), g.name.clone()))).collect();
    let output = p.parent_of(tid);
    let send_dests: Vec<(u64, String)> = p.tracks.iter().filter(|g| g.kind == TrackKind::Group && g.id != tid && !p.contains(tid, g.id)).map(|g| (g.id, g.name.clone())).collect();
    let names: std::collections::HashMap<u64, String> = p.tracks.iter().map(|t| (t.id, t.name.clone())).collect();
    let meter_v = d.meters.get(&tid).copied().unwrap_or([0.0; 2]);
    let peak = d.peaks.get(&tid).copied().unwrap_or_default();
    let mut reset_peak = false;
    let mut dirty = false;
    let mut new_output: Option<Option<u64>> = None;
    let mut add_send = None;

    // title bar in the track's colour
    egui::Frame::new().fill(col.gamma_multiply(0.35)).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(6, 4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let Some(t) = d.project.track_mut(tid) else { return };
        ui.add(egui::TextEdit::singleline(&mut t.name).font(egui::TextStyle::Heading).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
        ui.label(RichText::new(kind).small().color(pal::text_dim()));
    });

    let mut open_fx = None;
    let mut remove_fx = None;
    for part in app.prefs.layout.inspector_parts.shown(&crate::ui::layouts::INSPECTOR) {
        match part {
            "track" => {
                let d = &mut app.daw;
                let (mut mute, mut solo) = (false, false);
                heading("TRACK").show(ui, |ui| {
                    let Some(t) = d.project.track_mut(tid) else { return };
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
                        for i in 0..super::TRACK_COLOR_COUNT {
                            let (r, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), egui::Sense::click());
                            ui.painter().rect_filled(r, cr(3.0), track_color(i));
                            if t.color % super::TRACK_COLOR_COUNT == i {
                                ui.painter().rect_stroke(r, cr(3.0), egui::Stroke::new(lw(2.0), pal::text()), egui::StrokeKind::Outside);
                            }
                            if resp.hint("Track colour").clicked() {
                                t.color = i;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Output").small().color(pal::text_dim()));
                        let cur = outputs.iter().find(|o| o.0 == output).map(|o| o.1.clone()).unwrap_or("Master".into());
                        egui::ComboBox::from_id_salt(ui.scope_id().with("out")).width(ui.available_width() - 8.0).selected_text(cur).show_ui(ui, |ui| {
                            for (g, n) in &outputs {
                                if ui.selectable_label(*g == output, n).clicked() {
                                    new_output = Some(*g);
                                }
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        let armable = t.kind != TrackKind::Group;
                        let mut list = vec![Chip("M", t.mute, ChipKind::Mute, "Mute (with every selected track, if this is one of them)"), Chip("S", t.solo, ChipKind::Solo, "Solo (with every selected track, if this is one of them)"), Chip("Ø", t.invert, ChipKind::Ghost, "Flip the polarity"), Chip("V", t.video_only, ChipKind::Accent, "Video only: no sound, only the track's video shows")];
                        if armable {
                            list.push(Chip("R", t.armed, ChipKind::Record, if t.kind == TrackKind::Audio { "Arm for recording: Record puts the audio input on this track" } else { "Arm for recording: MIDI inputs play this track, and Record puts their notes on it" }));
                        }
                        match chips(ui, &list) {
                            Some(0) => mute = true,
                            Some(1) => solo = true,
                            Some(2) => t.invert = !t.invert,
                            Some(3) => t.video_only = !t.video_only,
                            Some(_) => t.armed = !t.armed,
                            None => {}
                        }
                        dirty |= (t.invert, t.video_only) != (list[2].1, list[3].1);
                        ui.add_space(6.0);
                        if chips(ui, &[Chip("A", t.show_auto, ChipKind::Accent, "Show the track's automation lanes under it")]).is_some() {
                            t.show_auto = !t.show_auto;
                        }
                    });
                });

                if mute {
                    d.toggle_mute(tid);
                }
                if solo {
                    d.toggle_solo(tid);
                }

                // freeze (not groups)
                let frozen = d.project.track(tid).filter(|t| t.kind != TrackKind::Group).map(|t| t.frozen.is_some());
                if let Some(frozen) = frozen {
                    let busy = d.freeze.is_some() || d.bounce.is_some();
                    ui.horizontal(|ui| {
                        if frozen {
                            if ui.button("Unfreeze").hint("Play the instruments and effects live again, to edit them").clicked() {
                                d.unfreeze_track(tid);
                            }
                        } else if ui.add_enabled(!busy, egui::Button::new("Freeze")).hint("Render the track (after its effects) and play that instead, to save CPU. The video still follows its notes.").clicked() {
                            d.freeze_track(tid);
                        }
                    });
                }
            }
            "fader" => {
                let d = &mut app.daw;
                heading("FADER").show(ui, |ui| {
                    let lanes = [Target::TrackVolume(tid), Target::TrackPan(tid)];
                    let (auto_vol, auto_pan) = (d.automated_vol(lanes[0]), d.automated_pan(lanes[1]));
                    let Some((mut vol, mut pan)) = d.project.track(tid).map(|t| (auto_vol.unwrap_or(t.volume), auto_pan.unwrap_or(t.pan))) else { return };
                    ui.scope(|ui| {
                        ui.set_max_width(150.0);
                        if balance(ui, &mut pan).changed() {
                            if let Some(t) = d.project.track_mut(tid) {
                                t.pan = pan;
                            }
                            d.take_over(lanes[1]);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        if fader(ui, &mut vol, 150.0, col).changed() {
                            if let Some(t) = d.project.track_mut(tid) {
                                t.volume = vol;
                            }
                            d.take_over(lanes[0]);
                        }
                        vmeter_peak(ui, meter_v, peak.peak, 150.0);
                        ui.vertical(|ui| {
                            ui.label(RichText::new(format!("{} dB", db_text(vol))).monospace().color(if auto_vol.is_some() { pal::accent() } else { pal::text() }));
                            ui.add_space(4.0);
                            reset_peak = peak_box(ui, peak.hold, 54.0);
                            if let Some(on) = d.lanes_on(&lanes) {
                                ui.add_space(4.0);
                                if chips(ui, &[Chip("Auto", on, ChipKind::Accent, "Volume and pan automation. On: the lanes move the fader and the balance. Moving one by hand turns its lane off; click to turn them on or off")]).is_some() {
                                    d.set_lanes_on(&lanes, !on);
                                }
                            }
                        });
                    });
                });
            }
            "inserts" => {
                heading("INSERTS").show(ui, |ui| {
                    if super::frozen_banner(&mut app.daw, ui, tid) {
                        ui.disable();
                    }
                    let Some(t) = app.daw.project.track_mut(tid) else { return };
                    if t.fx.is_empty() {
                        ui.label(RichText::new("No effects").small().color(pal::text_dim()));
                    }
                    let did = fx_rows(ui, &mut t.fx, None, "Click: its parameters in the mixer");
                    dirty |= did.dirty;
                    (open_fx, remove_fx) = (did.clicked, did.remove);
                    if let Some((from, to)) = did.moved {
                        app.daw.move_fx(ChainAt::Track(Some(tid)), from, to);
                    }
                    let r = ui.button("+ Insert");
                    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                        ui.set_width(crate::ui::fit(ui, 440.0));
                        ui.set_max_height(460.0);
                        if let Some(crate::ui::plugins::Pick::Plugin(r)) = crate::ui::plugins::picker(app, ui, crate::ui::plugins::PickerMode::Effects, "insp_fx") {
                            app.daw.add_fx(Some(tid), &r);
                            ui.close();
                        }
                    });
                    super::chains::button(ui, &mut app.daw, crate::daw::ChainAt::Track(Some(tid)), RichText::new("Saved chains"), false);
                });
            }
            "sends" => {
                let d = &mut app.daw;
                heading("SENDS").show(ui, |ui| {
                    let Some(t) = d.project.track_mut(tid) else { return };
                    if t.sends.is_empty() {
                        ui.label(RichText::new(if send_dests.is_empty() { "Add a group track to send to (a reverb bus…)" } else { "No sends" }).small().color(pal::text_dim()));
                    }
                    let mut remove = None;
                    for s in t.sends.iter_mut() {
                        ui.horizontal(|ui| {
                            dirty |= ui.checkbox(&mut s.enabled, "").changed();
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("×").hint("Remove").clicked() {
                                    remove = Some(s.id);
                                }
                                dirty |= ui.add(egui::Button::new(RichText::new("pre").small()).selected(s.pre)).hint("Before the fader: the send ignores the track's fader and pan").clicked() && {
                                    s.pre = !s.pre;
                                    true
                                };
                                ui.spacing_mut().slider_width = (ui.available_width() - 60.0).clamp(30.0, 90.0);
                                dirty |= ui.add(egui::Slider::new(&mut s.amount, 0.0..=1.5).show_value(false)).hint(format!("{} dB", db_text(s.amount))).changed();
                                ui.add(egui::Label::new(RichText::new(names.get(&s.to).cloned().unwrap_or_default()).small()).truncate());
                            });
                        });
                    }
                    if let Some(id) = remove {
                        t.sends.retain(|s| s.id != id);
                        dirty = true;
                    }
                    if !send_dests.is_empty() {
                        ui.menu_button("+ Send", |ui| {
                            for (g, n) in &send_dests {
                                if ui.button(n).clicked() {
                                    add_send = Some(*g);
                                    ui.close();
                                }
                            }
                        });
                    }
                });
            }
            "comment" => {
                let d = &mut app.daw;
                CollapsingHeader::new(RichText::new("COMMENT").small().strong().color(pal::text_dim())).default_open(false).show(ui, |ui| {
                    if let Some(t) = d.project.track_mut(tid) {
                        ui.add(egui::TextEdit::multiline(&mut t.comment).hint_text("Notes about this track…").desired_rows(3).desired_width(f32::INFINITY));
                    }
                });
            }
            _ => {}
        }
    }
    let d = &mut app.daw;

    if let Some(g) = new_output {
        if !d.set_track_group(tid, g) {
            d.status = Some("A group can't go inside itself".into());
        }
    }
    if let Some(g) = add_send {
        d.push_undo();
        let id = d.project.new_id();
        if let Some(t) = d.project.track_mut(tid) {
            t.sends.push(TrackSend { id, to: g, amount: 0.5, pre: false, enabled: true });
        }
        dirty = true;
    }
    if let Some(id) = open_fx {
        d.fx_sel = Some((Some(tid), id));
        d.show(crate::daw::Win::Mixer);
    }
    if let Some(id) = remove_fx {
        d.remove_fx(Some(tid), id);
    }
    if reset_peak {
        d.peaks.entry(tid).or_default().reset_hold();
    }
    if dirty {
        d.snap_dirty = true;
    }
}


fn clip(app: &mut App, ui: &mut Ui, cid: u64) {
    let d = &mut app.daw;
    let Some((t, c)) = d.project.clip(cid) else { return };
    let col = track_color(t.color);
    let is_audio = !c.is_midi();
    let key = c.key;
    let mut dirty = false;
    let mut set_key = None;
    egui::Frame::new().fill(col.gamma_multiply(0.2)).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(6, 4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(if is_audio { "AUDIO CLIP" } else { "PATTERN CLIP" }).small().strong().color(col));
        if let Some((t, i)) = d.project.find_clip_mut(cid) {
            ui.add(egui::TextEdit::singleline(&mut t.clips[i].name).desired_width(f32::INFINITY));
        }
    });
    let open = d.inspector.show_clip;
    let r = CollapsingHeader::new(RichText::new("CLIP").small().strong().color(pal::text_dim())).open(if open { Some(true) } else { None }).default_open(true).show(ui, |ui| {
        ui.label(RichText::new("Number key: press it to put a copy at the playhead").small().color(pal::text_dim()));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
            for k in 1..=9u8 {
                if ui.add(egui::Button::new(RichText::new(k.to_string()).monospace().strong()).selected(key == k).min_size(vec2(20.0, 20.0))).hint(format!("Key {k} (Alt+{k} on the selected clip)")).clicked() {
                    set_key = Some(if key == k { 0 } else { k });
                }
            }
        });
        if let Some((t, i)) = d.project.find_clip_mut(cid) {
            let c = &mut t.clips[i];
            if let ClipData::Audio(a) = &mut c.data {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Gain").small().color(pal::text_dim()));
                    dirty |= ui.add(egui::Slider::new(&mut a.gain, 0.0..=4.0).logarithmic(true).custom_formatter(|v, _| format!("{} dB", db_text(v as f32)))).changed();
                });
            }
            dirty |= ui.checkbox(&mut c.muted, "Muted").changed();
        }
        super::clipshift::flip_row(d, ui, cid);
    });
    if r.header_response.clicked() {
        d.inspector.show_clip = !open;
    }
    if let Some(k) = set_key {
        d.set_clip_key(cid, k);
    }

    if is_audio {
        let on = d.project.clip(cid).and_then(|(_, c)| c.shift()).is_some_and(|s| !s.is_plain());
        CollapsingHeader::new(RichText::new("PITCH AND STRETCH").small().strong().color(if on { pal::accent() } else { pal::text_dim() })).id_salt("clip_shift").open(open.then_some(true)).default_open(true).show(ui, |ui| super::clipshift::section(d, ui, cid));
    }

    // vibrato and scratch, as in the sampler
    if is_audio {
        let on = matches!(d.project.clip(cid), Some((_, c)) if matches!(&c.data, ClipData::Audio(a) if a.moves.active()));
        CollapsingHeader::new(RichText::new(if on { "VIBRATO AND SCRATCH (ON)" } else { "VIBRATO AND SCRATCH" }).small().strong().color(if on { pal::accent() } else { pal::text_dim() })).id_salt("clip_moves").default_open(false).show(ui, |ui| {
            let Some((t, i)) = d.project.find_clip_mut(cid) else { return };
            let ClipData::Audio(a) = &mut t.clips[i].data else { return };
            let before = a.moves.clone();
            super::sampler::vibrato_module(ui, &mut a.moves.vibrato, cid, false);
            super::sampler::scratch_module(ui, &mut a.moves.scratch, cid, "clip");
            if a.moves.whole > 0.0 && ui.button("Start over in this clip").hint("This clip is part of a split one and goes on with its movement. This makes it begin at the clip's own start.").clicked() {
                (a.moves.from, a.moves.whole) = (0.0, 0.0);
            }
            dirty |= a.moves != before;
        });
    }

    // the clip's own audio effects
    let mut remove = None;
    let mut sel = clip_fx_sel(ui, cid);
    if is_audio {
        heading("CLIP EFFECTS").show(ui, |ui| {
            ui.label(RichText::new("Only this clip goes through them (its tail rings on after it ends).").small().color(pal::text_dim()));
            let did = clip_fx_list(&mut app.daw, ui, cid, &mut sel);
            dirty |= did.dirty;
            remove = did.remove;
            let r = ui.button("+ Effect");
            egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.set_width(crate::ui::fit(ui, 440.0));
                ui.set_max_height(460.0);
                if let Some(crate::ui::plugins::Pick::Plugin(r)) = crate::ui::plugins::picker(app, ui, crate::ui::plugins::PickerMode::Effects, "clip_fx") {
                    sel = app.daw.add_clip_fx(cid, &r);
                    ui.close();
                }
            });
            super::chains::button(ui, &mut app.daw, crate::daw::ChainAt::Clip(cid), RichText::new("Saved chains"), false);
            dirty |= clip_fx_controls(&mut app.daw, ui, cid, sel);
        });
    }
    let d = &mut app.daw;
    set_clip_fx_sel(ui, cid, sel);
    if let Some(id) = remove {
        d.push_undo();
        d.remove_clip_fx(cid, id);
    }

    // video effects on the clip's picture
    let fx_cx = fxpanel::FxCx { song: d.project.names(), ..Default::default() };
    heading("CLIP VIDEO EFFECTS").show(ui, |ui| {
        let Some((t, i)) = d.project.find_clip_mut(cid) else { return };
        let fx = &mut t.clips[i].video_fx;
        ui.label(RichText::new("On top of the track's video effects, for this clip's notes / picture only.").small().color(pal::text_dim()));
        ui.push_id(("cvfx", cid), |ui| dirty |= fxpanel::chain(ui, fx, &fx_cx, &mut Vec::new()).changed);
        if let Some(k) = fxpanel::add_button(ui, "+ Video effect") {
            fx.push(VideoFx::new(k));
            dirty = true;
        }
    });
    if dirty {
        d.snap_dirty = true;
    }
}

/// The clip effect whose controls show.
fn clip_fx_sel(ui: &Ui, cid: u64) -> Option<u64> {
    // (kept as an Option: read as anything else, it is never found)
    ui.data(|x| x.get_temp::<Option<u64>>(egui::Id::NULL.with(("clip_fx_sel", cid)))).flatten()
}

fn set_clip_fx_sel(ui: &Ui, cid: u64, sel: Option<u64>) {
    ui.data_mut(|x| x.insert_temp(egui::Id::NULL.with(("clip_fx_sel", cid)), sel));
}

/// A clip's effects; a click on one opens or closes its controls (`sel`).
fn clip_fx_list(d: &mut crate::daw::DawState, ui: &mut Ui, cid: u64, sel: &mut Option<u64>) -> RowsDid {
    let Some(list) = d.clip_fx_mut(cid) else { return RowsDid::default() };
    let did = fx_rows(ui, list, *sel, "Click: its settings below");
    if let Some(id) = did.clicked {
        *sel = if *sel == Some(id) { None } else { Some(id) };
    }
    if let Some((from, to)) = did.moved {
        d.move_fx(ChainAt::Clip(cid), from, to);
    }
    did
}

/// The controls of the clip effect that is open. Did they change its mix?
fn clip_fx_controls(d: &mut crate::daw::DawState, ui: &mut Ui, cid: u64, sel: Option<u64>) -> bool {
    let Some(slot) = sel.and_then(|s| d.clip_fx_mut(cid).and_then(|l| l.iter_mut().find(|x| x.id == s))) else { return false };
    ui.separator();
    ui.label(RichText::new(&slot.name).strong().color(pal::wave()));
    let mut dirty = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Dry / wet").small().color(pal::text_dim()));
        dirty = ui.add(egui::Slider::new(&mut slot.mix, 0.0..=1.0).show_value(false)).changed();
    });
    let (plugin, shared, id) = (slot.plugin.clone(), slot.builtin.clone(), format!("cfx{}", slot.id));
    // (the inspector scrolls: a list with a scroll bar of its own needs a height)
    ui.allocate_ui(vec2(ui.available_width(), 360.0), |ui| {
        super::instrument::plugin_controls(ui, &plugin, shared.as_deref(), &id, &mut d.plugin_filter);
    });
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::DawState;
    use egui::{pos2, Event, PointerButton, Pos2, RawInput, Rect};

    fn names(d: &DawState) -> Vec<String> {
        d.project.master_fx.iter().map(|s| s.name.clone()).collect()
    }

    /// One frame of the master's effects; returns the painted texts with their middles.
    fn frame(ctx: &egui::Context, d: &mut DawState, events: Vec<Event>) -> (Vec<(String, Pos2)>, RowsDid) {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))), events, ..Default::default() };
        let mut did = RowsDid::default();
        let out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let now = fx_rows(ui, &mut d.project.master_fx, None, "Click");
                if let Some((from, to)) = now.moved {
                    d.move_fx(ChainAt::Track(None), from, to);
                }
                did = now;
            });
        });
        fn walk(s: &egui::Shape, v: &mut Vec<(String, Pos2)>) {
            match s {
                egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect().center())),
                egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                _ => {}
            }
        }
        let mut v = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut v));
        (v, did)
    }

    /// Effects are moved by dragging their names and from the right-click menu; a click
    /// still opens one.
    #[test]
    fn effects_move_by_hand() {
        use crate::plugins::builtin::{plugin_ref, ALL};
        let mut d = DawState::new();
        for desc in ALL.iter().filter(|x| ["Utility", "Delay", "Limiter"].contains(&x.name)) {
            d.add_fx(None, &plugin_ref(desc));
        }
        let start = names(&d);
        assert_eq!(start.len(), 3, "{start:?}");
        let (a, b, c) = (start[0].as_str(), start[1].as_str(), start[2].as_str());
        let ctx = egui::Context::default();
        frame(&ctx, &mut d, vec![]);
        let at = |t: &[(String, Pos2)], s: &str| t.iter().find(|x| x.0 == s).unwrap_or_else(|| panic!("no {s} in {t:?}")).1;
        let press = |p: Pos2, button: PointerButton, pressed: bool| Event::PointerButton { pos: p, button, pressed, modifiers: Default::default() };

        // the first one past the last
        let t = frame(&ctx, &mut d, vec![]).0;
        let (from, to) = (at(&t, a), at(&t, c) + vec2(0.0, 8.0));
        frame(&ctx, &mut d, vec![Event::PointerMoved(from)]);
        frame(&ctx, &mut d, vec![press(from, PointerButton::Primary, true)]);
        frame(&ctx, &mut d, vec![Event::PointerMoved(from.lerp(to, 0.5))]);
        frame(&ctx, &mut d, vec![Event::PointerMoved(to)]);
        assert_eq!(names(&d), start, "nothing moves before the button is let go");
        frame(&ctx, &mut d, vec![press(to, PointerButton::Primary, false)]);
        assert_eq!(names(&d), [b, c, a]);

        // right-click, Move up / Move down
        for (who, item, want) in [(a, "Move up", [b, a, c]), (b, "Move down", [a, b, c])] {
            let p = at(&frame(&ctx, &mut d, vec![]).0, who);
            frame(&ctx, &mut d, vec![Event::PointerMoved(p)]);
            frame(&ctx, &mut d, vec![press(p, PointerButton::Secondary, true)]);
            frame(&ctx, &mut d, vec![press(p, PointerButton::Secondary, false)]);
            frame(&ctx, &mut d, vec![]);
            let m = at(&frame(&ctx, &mut d, vec![]).0, item);
            frame(&ctx, &mut d, vec![Event::PointerMoved(m)]);
            frame(&ctx, &mut d, vec![press(m, PointerButton::Primary, true)]);
            frame(&ctx, &mut d, vec![press(m, PointerButton::Primary, false)]);
            assert_eq!(names(&d), want, "{item}");
            frame(&ctx, &mut d, vec![Event::PointerMoved(pos2(290.0, 390.0))]);
        }

        let p = at(&frame(&ctx, &mut d, vec![]).0, c);
        frame(&ctx, &mut d, vec![Event::PointerMoved(p)]);
        frame(&ctx, &mut d, vec![press(p, PointerButton::Primary, true)]);
        let did = frame(&ctx, &mut d, vec![press(p, PointerButton::Primary, false)]).1;
        assert_eq!(did.clicked, Some(d.project.master_fx[2].id));
    }

    /// A click on a clip's effect shows its knobs, and they stay; another click puts them away.
    #[test]
    fn clip_effects_show_their_knobs() {
        use crate::plugins::builtin::{plugin_ref, ALL};
        let mut d = DawState::new();
        let buf = std::sync::Arc::new(crate::audio::AudioBuf::from_channels(vec![vec![0.1; 4800]], 48000));
        let cid = d.add_audio_clip(None, 0.0, buf, "c", None);
        let fx = d.add_clip_fx(cid, &plugin_ref(ALL.iter().find(|x| x.name == "Utility").unwrap())).unwrap();
        let ctx = egui::Context::default();
        let mut show = |events: Vec<Event>| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 700.0))), events, ..Default::default() };
            let mut open = None;
            let out = ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut sel = clip_fx_sel(ui, cid);
                    clip_fx_list(&mut d, ui, cid, &mut sel);
                    clip_fx_controls(&mut d, ui, cid, sel);
                    set_clip_fx_sel(ui, cid, sel);
                    open = sel;
                });
            });
            let t: Vec<(String, Pos2)> = out.shapes.iter().filter_map(|c| if let egui::Shape::Text(t) = &c.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect().center())) } else { None }).collect();
            (open, t)
        };
        show(vec![]);
        let at = show(vec![]).1.iter().find(|x| x.0 == "Utility").unwrap().1;
        let press = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        for want in [Some(fx), None] {
            show(vec![Event::PointerMoved(at)]);
            show(vec![press(true)]);
            show(vec![press(false)]);
            show(vec![]);
            let (open, t) = show(vec![]);
            assert_eq!(open, want);
            assert_eq!(t.iter().any(|x| x.0 == "Gain" && Rect::from_min_size(Pos2::ZERO, vec2(300.0, 700.0)).contains(x.1)), want.is_some(), "{t:?}");
        }
    }
}
