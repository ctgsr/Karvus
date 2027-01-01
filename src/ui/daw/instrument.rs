//! Instrument rack of the selected track: any number of instruments (Karvus Sampler and
//! VST2/VST3/CLAP instruments) layered together, each with level, pan, transpose and key
//! range. The selected slot's editor is shown on the right.

use crate::ui::HintExt as _;
use super::track_color;
use crate::app::App;
use crate::daw::project::{InstKind, TrackKind};
use crate::dsp::notes::OctaveConvention;
use crate::plugins::SharedPlugin;
use crate::ui::plugins::{picker, Pick, PickerMode};
use crate::ui::theme::*;
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke, Ui};

const RACK_W: f32 = 250.0;

enum RackAction {
    Select(u64),
    Remove(u64),
    Move(u64, i32),
    Add(Pick),
    Changed,
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let Some(tid) = app.daw.selected_track else {
        ui.label(RichText::new("Select a track.").color(pal::text_dim()));
        return;
    };
    let Some(t) = app.daw.project.track(tid) else { return };
    if t.kind == TrackKind::Audio {
        ui.label(RichText::new("Audio track: drop audio files on it (from the browser or your file manager). Effects live in the Mixer tab.").color(pal::text_dim()));
        return;
    }
    if t.kind == TrackKind::Group {
        ui.label(RichText::new("Group track: the tracks inside it play through its effects and fader (Mixer). Right-click a track > Group to put it in.").color(pal::text_dim()));
        return;
    }
    if super::frozen_banner(&mut app.daw, ui, tid) {
        ui.disable();
    }
    let Some(t) = app.daw.project.track(tid) else { return };
    // keep the selected slot valid
    if !t.instruments.iter().any(|s| Some(s.id) == t.sel_inst) {
        let first = t.instruments.first().map(|s| s.id);
        if let Some(t) = app.daw.project.track_mut(tid) {
            t.sel_inst = first;
        }
    }
    if ui.available_width() < 560.0 {
        narrow(app, ui, tid);
        return;
    }
    let full = ui.available_rect_before_wrap();
    let rack_rect = Rect::from_min_size(full.min, vec2(RACK_W, full.height()));
    let edit_rect = Rect::from_min_max(pos2(full.left() + RACK_W + 10.0, full.top()), full.max);
    ui.allocate_rect(full, Sense::hover());
    ui.painter().line_segment([pos2(full.left() + RACK_W + 4.0, full.top()), pos2(full.left() + RACK_W + 4.0, full.bottom())], Stroke::new(lw(1.0), pal::bg_raised()));

    let mut rack_ui = ui.new_child(egui::UiBuilder::new().max_rect(rack_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    rack(app, &mut rack_ui, tid);

    let mut ed = ui.new_child(egui::UiBuilder::new().max_rect(edit_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    ed.set_clip_rect(edit_rect);
    editor(app, &mut ed, tid);
}

/// No room side by side: the rack or the chosen instrument, with a button between them.
fn narrow(app: &mut App, ui: &mut Ui, tid: u64) {
    let id = egui::Id::NULL.with("rack_or_editor");
    let t = app.daw.project.track(tid);
    let name = t.and_then(|t| t.instruments.iter().find(|s| Some(s.id) == t.sel_inst)).map(|s| s.name());
    let n = t.map_or(0, |t| t.instruments.len());
    // (an empty rack has nothing to edit)
    let mut rack_open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false) || name.is_none();
    ui.horizontal(|ui| {
        if ui.add(egui::Button::new(if n > 1 { format!("Rack ({n})") } else { "Rack".into() }).selected(rack_open)).hint("The track's instruments: add, layer, key ranges").clicked() {
            rack_open = true;
        }
        if let Some(name) = name {
            if ui.add(egui::Button::new(name).selected(!rack_open).truncate()).clicked() {
                rack_open = false;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(id, rack_open));
    if rack_open {
        rack(app, ui, tid);
    } else {
        editor(app, ui, tid);
    }
}

/// The chosen instrument's settings.
fn editor(app: &mut App, ed: &mut Ui, tid: u64) {
    let sel = app.daw.project.track(tid).and_then(|t| t.sel_inst);
    let is_sampler = app.daw.project.track(tid).and_then(|t| t.instruments.iter().find(|s| Some(s.id) == sel)).map(|s| s.sampler().is_some());
    match (sel, is_sampler) {
        (Some(sid), Some(true)) => super::sampler::panel(app, ed, tid, sid),
        (Some(sid), Some(false)) => plugin_panel(app, ed, tid, sid),
        _ => {
            ed.add_space(30.0);
            ed.vertical_centered(|ui| {
                ui.label(RichText::new("The rack is empty.").size(ts(15.0)));
                ui.label(RichText::new("Use '+ Add instrument' to load the Karvus Sampler or any VST / CLAP instrument. Add several to layer them.").color(pal::text_dim()));
            });
        }
    }
}

fn rack(app: &mut App, ui: &mut Ui, tid: u64) {
    let conv = app.convention;
    let mut actions: Vec<RackAction> = Vec::new();
    let col = app.daw.project.track(tid).map(|t| track_color(t.color)).unwrap_or(pal::accent());
    ui.horizontal(|ui| {
        ui.label(RichText::new("INSTRUMENT RACK").small().strong().color(pal::accent()));
        let n = app.daw.project.track(tid).map(|t| t.instruments.len()).unwrap_or(0);
        if n > 1 {
            ui.label(RichText::new(format!("{n} layered")).small().color(pal::text_dim()));
        }
    });
    let add = ui.add(egui::Button::new(RichText::new("+ Add instrument").strong()).min_size(vec2(RACK_W - 8.0, 26.0)));
    egui::Popup::menu(&add).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_width(crate::ui::fit(ui, 460.0));
        ui.set_max_height(480.0);
        if let Some(p) = picker(app, ui, PickerMode::Instruments, "rack") {
            actions.push(RackAction::Add(p));
            ui.close();
        }
    });
    ui.add_space(4.0);
    egui::ScrollArea::vertical().id_salt(("rack", tid)).auto_shrink([false, false]).show(ui, |ui| {
        rack_cards(&mut app.daw, conv, ui, tid, col, &mut actions);
    });
    apply_rack_actions(&mut app.daw, tid, actions);
}

/// The layer cards. Clicking a card selects it; its own controls (on/off, sliders, move,
/// remove) get their clicks first because the card's click area is registered below them.
fn rack_cards(d: &mut crate::daw::DawState, conv: OctaveConvention, ui: &mut Ui, tid: u64, col: Color32, actions: &mut Vec<RackAction>) {
    use crate::daw::automation::Target;
    let mts_error = d.mts_error.clone();
    // what lanes do to the layers' volumes and pans, and those moved by hand
    let auto: Vec<_> = d.project.track(tid).map(|t| t.instruments.iter().map(|s| (d.automated_vol(Target::SlotVolume(tid, s.id)), d.automated_pan(Target::SlotPan(tid, s.id)))).collect()).unwrap_or_default();
    let mut by_hand = Vec::new();
    let Some(t) = d.project.track_mut(tid) else { return };
    let sel = t.sel_inst;
    let n = t.instruments.len();
    for (i, slot) in t.instruments.iter_mut().enumerate() {
        let selected = sel == Some(slot.id);
        let is_sampler = slot.sampler().is_some();
        let card = ui.scope_builder(egui::UiBuilder::new().id_salt(("slot", slot.id)).sense(Sense::click()), |ui| {
            egui::Frame::new()
            .fill(if selected { pal::bg_raised() } else { pal::dk(28, 29, 37) })
            .stroke(Stroke::new(lw(1.0), if selected { col } else { pal::dk(44, 46, 58) }))
            .corner_radius(cr(6.0))
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                ui.set_width(RACK_W - 22.0);
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut slot.enabled, "").hint("On / off").changed() {
                        actions.push(RackAction::Changed);
                    }
                    ui.label(RichText::new(slot.tag()).monospace().small().color(if is_sampler { pal::accent() } else { pal::wave() }));
                    let name = ui.add(egui::Label::new(RichText::new(slot.name()).strong().color(if slot.enabled { pal::text() } else { pal::text_dim() })).sense(Sense::click()).truncate());
                    if name.clicked() {
                        actions.push(RackAction::Select(slot.id));
                    }
                });
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = 70.0;
                    ui.label(RichText::new("Vol").small().color(pal::text_dim()));
                    let (vol, pan) = auto.get(i).copied().unwrap_or_default();
                    let mut v = vol.unwrap_or(slot.volume);
                    if ui.add(egui::Slider::new(&mut v, 0.0..=2.0).clamping(egui::SliderClamping::Edits).show_value(false)).changed() {
                        slot.volume = v;
                        by_hand.push(Target::SlotVolume(tid, slot.id));
                    }
                    ui.label(RichText::new("Pan").small().color(pal::text_dim()));
                    ui.spacing_mut().slider_width = 50.0;
                    let mut v = pan.unwrap_or(slot.pan);
                    if ui.add(egui::Slider::new(&mut v, -1.0..=1.0).show_value(false)).changed() {
                        slot.pan = v;
                        by_hand.push(Target::SlotPan(tid, slot.id));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Keys").small().color(pal::text_dim()));
                    let mut lo = slot.key_lo as i32;
                    let mut hi = slot.key_hi as i32;
                    let f = |v: f64, _: std::ops::RangeInclusive<usize>| conv.midi_to_name(v as i32);
                    if ui.add(egui::DragValue::new(&mut lo).range(0..=127).custom_formatter(f)).hint("Lowest key this layer plays").changed() {
                        slot.key_lo = lo as u8;
                        slot.key_hi = slot.key_hi.max(slot.key_lo);
                        actions.push(RackAction::Changed);
                    }
                    ui.label("–");
                    if ui.add(egui::DragValue::new(&mut hi).range(0..=127).custom_formatter(f)).hint("Highest key this layer plays").changed() {
                        slot.key_hi = hi as u8;
                        slot.key_lo = slot.key_lo.min(slot.key_hi);
                        actions.push(RackAction::Changed);
                    }
                    ui.label(RichText::new("Tr").small().color(pal::text_dim()));
                    if ui.add(egui::DragValue::new(&mut slot.transpose).range(-48..=48)).hint("Transpose this layer (semitones)").changed() {
                        actions.push(RackAction::Changed);
                    }
                });
                if slot.can_mpe() {
                    let together = slot.copies > 1 || matches!(&slot.kind, InstKind::Plugin(p) if !crate::plugins::caps(&p.plugin).note_pitch);
                    ui.horizontal_wrapped(|ui| {
                        if together {
                            ui.label(RichText::new("Bend").small().color(pal::text_dim()));
                            if ui
                                .add_enabled(!slot.mpe, egui::DragValue::new(&mut slot.bend_range).range(1..=48).suffix(" st"))
                                .hint("Pitch bend range of this plugin. Slides, pitch lines and tuned notes reach it as pitch bend: set this to the plugin's own bend range")
                                .changed()
                            {
                                actions.push(RackAction::Changed);
                            }
                        }
                        let why = if together { "This plugin bends all its notes together. With MPE every note has a channel of its own, and so its own pitch, pressure and slide" } else { "Every note on a channel of its own, for a plugin that doesn't follow the pitch or expression of notes by itself" };
                        if together {
                            let was = slot.copies;
                            let text = if was > 1 { format!("{was} copies") } else { "Copies: off".into() };
                            egui::ComboBox::from_id_salt(("copies", slot.id)).selected_text(text).width(92.0).show_ui(ui, |ui| {
                                for n in [1u8, 2, 3, 4, 6, 8, 12, 16] {
                                    ui.selectable_value(&mut slot.copies, n, if n == 1 { "Off".to_string() } else { format!("{n} copies") });
                                }
                            }).response.hint("Copies of this synth that share the notes out, one each, so every note has a pitch bend, pressure and slide of its own without MPE. They follow this one's settings. As many notes sound at once as there are copies, and each costs as much as the synth: best with it set to one voice");
                            if slot.copies != was {
                                slot.mpe &= slot.copies < 2;
                                actions.push(RackAction::Changed);
                            }
                        }
                        if ui.add_enabled(slot.copies < 2, egui::Checkbox::new(&mut slot.mpe, "MPE")).hint(format!("{why}. For plugins that know MPE: turn it on in the plugin too, with a bend range of 48")).changed() {
                            actions.push(RackAction::Changed);
                        }
                        if ui.checkbox(&mut slot.feeds, "Makes notes").hint("For arpeggiators, sequencers and other plugins that send MIDI: their notes play the instruments below in this rack, in place of the track's. Arm the track and record to get those notes as a clip").changed() {
                            actions.push(RackAction::Changed);
                        }
                        if crate::plugins::mts::installed() || slot.mts {
                            let r = ui.checkbox(&mut slot.mts, "MTS-ESP").hint("For synths that take their tuning from MTS-ESP: they are told the song's tuning, and notes only bend away from it");
                            if r.changed() {
                                actions.push(RackAction::Changed);
                            }
                            if let Some(e) = mts_error.as_ref().filter(|_| slot.mts) {
                                ui.label(RichText::new(e).small().color(pal::warn()));
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Video").small().color(pal::text_dim()));
                    match &slot.video {
                        Some(v) => {
                            let file = crate::video::source_label(v);
                            // the button first, from the right: the name gets the room left over
                            let clear = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let clear = ui.small_button("×").hint("Stop sending the video (the sound stays)").clicked();
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(&file).small().color(pal::target())).truncate()).hint(format!("{}\nThe notes this instrument plays show this video. Flip, effects and layout are in the Video window.", v.display()));
                                });
                                clear
                            });
                            if clear.inner {
                                slot.video = None;
                                actions.push(RackAction::Changed);
                            }
                        }
                        None => {
                            let ask = ui.small_button("Set…").hint("Pick a video, a picture or a GIF for the notes this instrument plays (handy for plugin samplers)").clicked();
                            if let Some(p) = crate::ui::dialog::FileDialog::new().add_filter("Video or picture", &crate::video::picture_ext()).file_at(ui, ask) {
                                slot.video = Some(p);
                                actions.push(RackAction::Changed);
                            }
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if i > 0 && ui.small_button("^").hint("Move up").clicked() {
                        actions.push(RackAction::Move(slot.id, -1));
                    }
                    if i + 1 < n && ui.small_button("v").hint("Move down").clicked() {
                        actions.push(RackAction::Move(slot.id, 1));
                    }
                    if ui.small_button("Remove").clicked() {
                        actions.push(RackAction::Remove(slot.id));
                    }
                });
            });
        });
        if card.response.clicked() {
            actions.push(RackAction::Select(slot.id));
        }
        ui.add_space(4.0);
    }
    for target in by_hand {
        d.take_over(target);
    }
}

fn apply_rack_actions(d: &mut crate::daw::DawState, tid: u64, actions: Vec<RackAction>) {
for a in actions {
    match a {
        RackAction::Select(s) => {
            if let Some(t) = d.project.track_mut(tid) {
                t.sel_inst = Some(s);
            }
        }
        RackAction::Remove(s) => d.remove_instrument(tid, s),
        RackAction::Move(s, dir) => d.move_instrument(tid, s, dir),
        RackAction::Add(Pick::Sampler) => {
            d.add_sampler(tid);
        }
        RackAction::Add(Pick::Plugin(r)) => {
            d.add_instrument_plugin(tid, &r);
        }
        RackAction::Changed => {
            d.snap_dirty = true;
            d.engine.shared.panic();
        }
    }
}
}

// ---------------------------------------------------------------- plugin slot

fn plugin_panel(app: &mut App, ui: &mut Ui, tid: u64, sid: u64) {
    let Some(slot) = app.daw.project.track(tid).and_then(|t| t.instruments.iter().find(|s| s.id == sid)) else { return };
    let InstKind::Plugin(p) = &slot.kind else { return };
    let plugin = p.plugin.clone();
    let shared = p.builtin.clone();
    let name = p.name.clone();
    let fmt = p.r.format.label();
    let path = p.r.path.display().to_string();
    ui.horizontal(|ui| {
        ui.label(RichText::new(&name).strong().size(ts(16.0)).color(pal::wave()));
        ui.label(RichText::new(fmt).small().monospace().color(pal::text_dim())).hint(path);
    });
    plugin_controls(ui, &plugin, shared.as_deref(), &format!("inst{sid}"), &mut app.daw.plugin_filter);
}

/// Editor button + generic parameter sliders for any shared plugin. The plugin is only
/// locked briefly (the audio thread needs it too).
pub fn plugin_controls(ui: &mut Ui, plugin: &SharedPlugin, builtin: Option<&crate::plugins::builtin::Shared>, id: &str, filter: &mut String) {
    if let Some(sh) = builtin {
        super::builtin::preset_bar(ui, sh, id);
        egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| super::builtin::panel(ui, sh, id));
        return;
    }
    let (has_editor, open, count) = {
        let mut p = plugin.lock();
        (p.has_editor(), p.editor_open(), p.param_count())
    };
    let err_id = ui.scope_id().with(("plugin_err", id));
    ui.horizontal(|ui| {
        if !has_editor {
            ui.label(RichText::new("No plugin window: use the sliders below").small().color(pal::text_dim()));
        }
        if has_editor && ui.add(egui::Button::new(RichText::new(if open { "Close plugin window" } else { "Open plugin window" }).strong()).selected(open).min_size(vec2(150.0, 26.0))).clicked() {
            let mut p = plugin.lock();
            if open {
                p.close_editor();
            } else if let Err(e) = crate::plugins::open_editor(&mut **p) {
                ui.data_mut(|d| d.insert_temp(err_id, format!("Could not open the plugin window: {e:#}")));
            } else {
                ui.data_mut(|d| d.remove::<String>(err_id));
            }
        }
        ui.add(egui::TextEdit::singleline(filter).hint_text("filter parameters…").desired_width(180.0));
        ui.label(RichText::new(format!("{count} params")).small().color(pal::text_dim()));
    });
    if let Some(e) = ui.data(|d| d.get_temp::<String>(err_id)) {
        ui.label(RichText::new(e).color(pal::warn()));
    }
    let f = filter.to_lowercase();
    let rows: Vec<(usize, String, f64, String)> = {
        let mut p = plugin.lock();
        let mut v = Vec::new();
        for i in 0..count {
            let Some(info) = p.param_info(i) else { continue };
            if !f.is_empty() && !info.name.to_lowercase().contains(&f) {
                continue;
            }
            let t = p.param_text(i);
            v.push((i, info.name, info.value, t));
            if v.len() >= 400 {
                break;
            }
        }
        v
    };
    let mut changes: Vec<(usize, f64)> = Vec::new();
    egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, |ui| {
        let ncols = ((ui.available_width() / 400.0).floor() as usize).clamp(1, 3);
        ui.columns(ncols, |cols| {
            for (n, (i, name, value, text)) in rows.iter().enumerate() {
                let ui = &mut cols[n % ncols];
                ui.horizontal(|ui| {
                    let w = ui.available_width();
                    let label_w = (w * 0.32).clamp(70.0, 140.0);
                    let value_w = (w * 0.24).clamp(56.0, 110.0);
                    ui.add_sized([label_w, 18.0], egui::Label::new(RichText::new(name).color(pal::text_dim())).truncate()).hint(name);
                    let mut v = *value;
                    ui.spacing_mut().slider_width = (w - label_w - value_w - 16.0).max(50.0);
                    if ui.add(egui::Slider::new(&mut v, 0.0..=1.0).show_value(false)).changed() {
                        changes.push((*i, v));
                    }
                    ui.add_sized([value_w, 18.0], egui::Label::new(RichText::new(text).small().monospace()).truncate());
                });
            }
        });
    });
    if !changes.is_empty() {
        let mut p = plugin.lock();
        for (i, v) in changes {
            p.set_param(i, v);
        }
    }
}

// ---------------------------------------------------------------- sampler

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::TrackKind;
    use egui::{Event, PointerButton, RawInput};

    /// Draw the rack cards once; returns the screen centre of every painted text label.
    fn frame(ctx: &egui::Context, d: &mut crate::daw::DawState, tid: u64, t: f64, events: Vec<Event>) -> Vec<(String, egui::Pos2)> {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 800.0))), time: Some(t), events, ..Default::default() };
        let out = ctx.run_ui(input, |ui| {
            let mut actions = Vec::new();
            rack_cards(d, OctaveConvention::FlStudio, ui, tid, pal::accent(), &mut actions);
            apply_rack_actions(d, tid, actions);
        });
        let mut labels = Vec::new();
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape {
                labels.push((ts.galley.text().to_string(), ts.visual_bounding_rect().center()));
            }
        }
        labels
    }

    fn click(ctx: &egui::Context, d: &mut crate::daw::DawState, tid: u64, t: &mut f64, p: egui::Pos2) -> Vec<(String, egui::Pos2)> {
        for ev in [
            vec![Event::PointerMoved(p)],
            vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }],
            vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }],
        ] {
            *t += 1.0 / 60.0;
            frame(ctx, d, tid, *t, ev);
        }
        *t += 1.0 / 60.0;
        frame(ctx, d, tid, *t, vec![])
    }

    #[test]
    fn rack_buttons_work() {
        let mut d = crate::daw::DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let first = d.project.track(tid).unwrap().instruments[0].id;
        let second = d.add_sampler(tid).unwrap();
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut labels = frame(&ctx, &mut d, tid, t, vec![]);
        labels = frame(&ctx, &mut d, tid, { t += 0.016; t }, vec![]).into_iter().chain(labels).collect();
        let find = |l: &[(String, egui::Pos2)], s: &str, nth: usize| l.iter().filter(|(x, _)| x == s).nth(nth).map(|(_, p)| *p).unwrap_or_else(|| panic!("no '{s}' #{nth} in {:?}", l.iter().map(|x| &x.0).collect::<Vec<_>>()));

        // move the first layer down
        let p = find(&labels, "v", 0);
        let labels = click(&ctx, &mut d, tid, &mut t, p);
        let ids: Vec<u64> = d.project.track(tid).unwrap().instruments.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![second, first], "move down");

        // remove the (now) first card
        let p = find(&labels, "Remove", 0);
        let labels = click(&ctx, &mut d, tid, &mut t, p);
        let ids: Vec<u64> = d.project.track(tid).unwrap().instruments.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![first], "remove");

        // the on/off checkbox of the remaining layer: click left of its "SMP" tag
        let p = find(&labels, "SMP", 0) - vec2(24.0, 0.0);
        click(&ctx, &mut d, tid, &mut t, p);
        assert!(!d.project.track(tid).unwrap().instruments[0].enabled, "on/off");

        // and the last one can be removed too
        let labels = frame(&ctx, &mut d, tid, { t += 0.016; t }, vec![]);
        let p = find(&labels, "Remove", 0);
        click(&ctx, &mut d, tid, &mut t, p);
        assert!(d.project.track(tid).unwrap().instruments.is_empty(), "remove last");
    }

    /// A layer's volume slider under automation: dragging it turns the lane off and is kept.
    #[test]
    fn a_layers_volume_wins_over_its_lane() {
        let mut d = crate::daw::DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let target = crate::daw::automation::Target::SlotVolume(tid, d.project.track(tid).unwrap().instruments[0].id);
        super::super::automation::add_lane(&mut d, target);
        let ctx = egui::Context::default();
        let labels = frame(&ctx, &mut d, tid, 0.0, vec![]);
        assert_eq!(d.lanes_on(&[target]), Some(true), "drawing it changes nothing");
        let from = labels.iter().find(|l| l.0 == "Vol").unwrap().1 + vec2(45.0, 0.0);
        let to = from + vec2(20.0, 0.0);
        let press = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        for (i, e) in [Event::PointerMoved(from), press(from, true), Event::PointerMoved(to), press(to, false)].into_iter().enumerate() {
            frame(&ctx, &mut d, tid, 0.1 + i as f64 / 60.0, vec![e]);
        }
        let v = d.project.track(tid).unwrap().instruments[0].volume;
        assert_eq!(d.lanes_on(&[target]), Some(false));
        assert!((v - 1.0).abs() > 0.05, "{v}");
        frame(&ctx, &mut d, tid, 0.5, vec![]);
        assert_eq!(d.project.track(tid).unwrap().instruments[0].volume, v);
    }

    /// A long video or sample name is cut short instead of widening the card over the sampler.
    #[test]
    fn long_names_stay_in_the_card() {
        let mut d = crate::daw::DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let long = "room tour yeah ".repeat(12);
        let slot = &mut d.project.track_mut(tid).unwrap().instruments[0];
        slot.video = Some(format!("/tmp/{long}.mp4").into());
        let ctx = egui::Context::default();
        let mut labels = Vec::new();
        for i in 0..4 {
            labels = frame(&ctx, &mut d, tid, i as f64 / 60.0, vec![]);
        }
        let x = labels.iter().find(|l| l.0 == "×").expect("the clear button").1;
        assert!(x.x < RACK_W - 8.0, "{x:?}");
        let mut t = 1.0;
        click(&ctx, &mut d, tid, &mut t, x);
        assert!(d.project.track(tid).unwrap().instruments[0].video.is_none(), "the button works");
    }
}
