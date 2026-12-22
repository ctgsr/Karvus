//! Instrument rack of the selected track: any number of instruments (Karvus Sampler and
//! VST2/VST3/CLAP instruments) layered together, each with level, pan, transpose and key
//! range. The selected slot's editor is shown on the right.

use crate::ui::HintExt as _;
use super::track_color;
use crate::app::App;
use crate::daw::project::{InstKind, Sampler, TrackKind};
use crate::daw::automation::SParam;
use crate::daw::sampler::{FilterMode, LoopMode, SamplerSettings};
use crate::daw::voicemod;
use crate::dsp::notes::{describe_hz, hz_to_midi, midi_to_hz, OctaveConvention};
use crate::dsp::pitch::PitchAlgo;
use crate::dsp::pitch_detect::{DetectAlgo, Summary};
use crate::plugins::SharedPlugin;
use crate::ui::plugins::{picker, Pick, PickerMode};
use crate::ui::theme::*;
use crate::ui::widgets::{combo, knob};
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke, Ui};
use std::path::PathBuf;
use std::sync::Arc;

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
    let full = ui.available_rect_before_wrap();
    let rack_rect = Rect::from_min_size(full.min, vec2(RACK_W, full.height()));
    let edit_rect = Rect::from_min_max(pos2(full.left() + RACK_W + 10.0, full.top()), full.max);
    ui.allocate_rect(full, Sense::hover());
    ui.painter().line_segment([pos2(full.left() + RACK_W + 4.0, full.top()), pos2(full.left() + RACK_W + 4.0, full.bottom())], Stroke::new(lw(1.0), pal::bg_raised()));

    let mut rack_ui = ui.new_child(egui::UiBuilder::new().max_rect(rack_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    rack(app, &mut rack_ui, tid);

    let mut ed = ui.new_child(egui::UiBuilder::new().max_rect(edit_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    ed.set_clip_rect(edit_rect);
    let sel = app.daw.project.track(tid).and_then(|t| t.sel_inst);
    let is_sampler = app.daw.project.track(tid).and_then(|t| t.instruments.iter().find(|s| Some(s.id) == sel)).map(|s| s.sampler().is_some());
    match (sel, is_sampler) {
        (Some(sid), Some(true)) => sampler_panel(app, &mut ed, tid, sid),
        (Some(sid), Some(false)) => plugin_panel(app, &mut ed, tid, sid),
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
        ui.set_width(460.0);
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
                    if ui.add(egui::Slider::new(&mut slot.volume, 0.0..=2.0).show_value(false)).changed() {
                        actions.push(RackAction::Changed);
                    }
                    ui.label(RichText::new("Pan").small().color(pal::text_dim()));
                    ui.spacing_mut().slider_width = 50.0;
                    if ui.add(egui::Slider::new(&mut slot.pan, -1.0..=1.0).show_value(false)).changed() {
                        actions.push(RackAction::Changed);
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
                if matches!(&slot.kind, InstKind::Plugin(p) if p.r.format == crate::plugins::Format::Vst2) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Bend").small().color(pal::text_dim()));
                        if ui
                            .add(egui::DragValue::new(&mut slot.bend_range).range(1..=48).suffix(" st"))
                            .hint("Pitch bend range of this plugin. Slide notes reach VST2 plugins as pitch bend: set this to the plugin's own bend range")
                            .changed()
                        {
                            actions.push(RackAction::Changed);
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
                            if ui.small_button("Set…").hint("Pick a video, a picture or a GIF for the notes this instrument plays (handy for plugin samplers)").clicked() {
                                if let Some(p) = rfd::FileDialog::new().add_filter("Video or picture", &crate::video::picture_ext()).pick_file() {
                                    slot.video = Some(p);
                                    actions.push(RackAction::Changed);
                                }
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

#[derive(Default)]
struct Deferred {
    /// The sub-sampler the panel shows (0: the main sample).
    sub: usize,
    load_path: Option<PathBuf>,
    from_editor: bool,
    to_editor: bool,
    to_midi: bool,
    to_clip: bool,
    detect: bool,
    audition: Option<u8>,
}

fn module<R>(ui: &mut Ui, title: &str, w: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(pal::bg_raised())
        .corner_radius(cr(8.0))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(w);
            ui.vertical(|ui| {
                ui.label(RichText::new(title).small().strong().color(pal::accent()));
                ui.add_space(2.0);
                add(ui)
            })
            .inner
        })
        .inner
}

/// A knob's context menu asked for automation: (parameter, with a modulator).
#[derive(Clone, Copy)]
struct AutoAsk(SParam, Option<crate::daw::automation::Kind>, bool);

/// Right-click on a sampler knob: automate it, or modulate it.
fn automatable(ui: &Ui, r: &egui::Response, p: SParam) {
    let id = egui::Id::NULL.with("sampler_auto_ask");
    r.context_menu(|ui| {
        ui.label(RichText::new(p.name()).small().strong().color(pal::accent()));
        if ui.button("Automation lane").hint("Draw this parameter's changes along the song (the lane shows under the track)").clicked() {
            ui.data_mut(|d| d.insert_temp(id, AutoAsk(p, None, false)));
            ui.close();
        }
        if ui.button("Learn MIDI controller").hint("Then move a knob, fader or the pitch wheel on your MIDI controller to control this").clicked() {
            ui.data_mut(|d| d.insert_temp(id, AutoAsk(p, None, true)));
            ui.close();
        }
        use crate::daw::automation::Kind;
        for (k, name, help) in [(Kind::Lfo, "Modulate with an LFO", "A new LFO swings this parameter"), (Kind::Envelope, "Modulate with an envelope", "An ADSR opened by this track's notes"), (Kind::Steps, "Modulate with steps", "A tempo-synced step sequence")] {
            if ui.button(name).hint(help).clicked() {
                ui.data_mut(|d| d.insert_temp(id, AutoAsk(p, Some(k), false)));
                ui.close();
            }
        }
    });
    let _ = ui;
}

fn take_auto_ask(ui: &Ui) -> Option<AutoAsk> {
    let id = egui::Id::NULL.with("sampler_auto_ask");
    ui.data_mut(|d| {
        let a = d.get_temp::<AutoAsk>(id);
        d.remove::<AutoAsk>(id);
        a
    })
}

/// Act on a knob's "Automate / Modulate" choice.
fn apply_auto_ask(d: &mut crate::daw::DawState, tid: u64, sid: u64, a: AutoAsk) {
    use crate::daw::automation::{Kind, Lfo, Route, Target, Trigger};
    let target = Target::Sampler { track: tid, slot: sid, param: a.0.index() };
    if a.2 {
        d.learn_midi(target, a.0.name());
        return;
    }
    let base = d.project.target_base(target).unwrap_or(0.5);
    d.push_undo();
    match a.1 {
        None => {
            super::automation::add_lane(d, target);
            if let Some(t) = d.project.track_mut(tid) {
                t.show_auto = true;
            }
            d.status = Some(format!("Automation lane for {} (under the track)", a.0.name()));
        }
        Some(kind) => {
            let auto = &mut d.project.automation;
            let id = auto.new_id();
            let (name, l) = match kind {
                Kind::Envelope => ("Envelope", Lfo { kind, bipolar: false, trigger: Trigger::Note, source: Some(tid), ..Default::default() }),
                Kind::Steps => ("Steps", Lfo { kind, beats: 0.25, bipolar: false, ..Default::default() }),
                _ => ("LFO", Lfo::default()),
            };
            let n = auto.lfos.iter().filter(|x| x.name.starts_with(name)).count() + 1;
            auto.lfos.push(Lfo { id, name: format!("{name} {n}"), routes: vec![Route { target, amount: if kind == Kind::Lfo { 0.3 } else { 0.5 }, base }], ..l });
            d.show(crate::daw::Win::Automation);
            d.status = Some(format!("{name} {n} modulates {}", a.0.name()));
        }
    }
    d.snap_dirty = true;
}

/// The sampler's sub-sampler tabs: Main, Sub 1, … and "+". Returns the one to show.
fn sub_tabs(ui: &mut Ui, s: &mut Sampler, col: Color32) -> SubAct {
    let mut act = SubAct::None;
    if s.subs.is_empty() {
        return act;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("SAMPLES").small().strong().color(pal::text_dim()));
        for i in 0..=s.subs.len() {
            let sel = s.sel_sub == i;
            let c = if i == 0 { col } else { super::pianoroll::sub_color(i as u8) };
            let name = s.unit_name(i);
            let short = if name.chars().count() > 26 { format!("{}…", name.chars().take(25).collect::<String>()) } else { name };
            let label = RichText::new(format!("{} {short}", if i == 0 { "·".to_string() } else { i.to_string() })).color(if sel { crate::ui::color::polarity_text(c) } else { c });
            let r = ui.add(egui::Button::new(label).fill(if sel { c } else { pal::bg_raised() })).hint(if i == 0 { "The main sample: notes without a sub-sampler play it" } else { "A sub-sampler: notes pick it in the piano roll (Shift+number)" });
            if r.clicked() {
                s.sel_sub = i;
            }
            if i > 0 {
                r.context_menu(|ui| {
                    if ui.button("Remove this sub-sampler").clicked() {
                        act = SubAct::Remove(i);
                        ui.close();
                    }
                });
            }
        }
        if ui.small_button("+").hint("Add a sub-sampler").clicked() {
            act = SubAct::Add;
        }
    });
    act
}

enum SubAct {
    None,
    Add,
    Remove(usize),
}

fn sampler_panel(app: &mut App, ui: &mut Ui, tid: u64, sid: u64) {
    let conv = app.convention;
    let mut df = Deferred::default();
    let col = app.daw.project.track(tid).map(|t| track_color(t.color)).unwrap_or(pal::accent());
    let held: Vec<u8> = app.daw.held_live.iter().filter(|(t, _)| *t == tid).map(|(_, k)| *k).collect();
    let mut sub_act = SubAct::None;
    let sub;
    {
        let Some(main) = app.daw.project.track_mut(tid).and_then(|t| t.instruments.iter_mut().find(|x| x.id == sid)).and_then(|x| x.sampler_mut()) else { return };
        main.sel_sub = main.sel_sub.min(main.subs.len());
        let n_subs = main.subs.len();
        let tabs = sub_tabs(ui, main, col);
        if !matches!(tabs, SubAct::None) {
            sub_act = tabs;
        }
        sub = main.sel_sub;
        df.sub = sub;
        let Some(s) = main.unit_mut(sub) else { return };
        let before = format!("{:?}", s.settings);
        if header(ui, s, col, &mut df, sub, n_subs) {
            sub_act = SubAct::Add;
        }
        if let Some(p) = waveform(ui, s, col, conv) {
            df.load_path = Some(p);
        }
        ui.add_space(4.0);
        let key_h = 46.0;
        let modules_h = (ui.available_height() - key_h - 8.0).max(120.0);
        // the modules wrap onto more rows in a narrow window
        egui::ScrollArea::vertical().id_salt(("smods", sid)).max_height(modules_h).auto_shrink([false, false]).show(ui, |ui| {
            // cards in rows by their widths (plus frame margins)
            const WIDTHS: [f32; 8] = [250.0, 300.0, 270.0, 230.0, 200.0, 250.0, 240.0, 300.0];
            let avail = ui.available_width();
            let mut rows: Vec<Vec<usize>> = vec![vec![]];
            let mut x = 0.0;
            for (i, w) in WIDTHS.iter().enumerate() {
                let need = w + 16.0 + ui.spacing().item_spacing.x;
                if x + need > avail && !rows.last().unwrap().is_empty() {
                    rows.push(vec![]);
                    x = 0.0;
                }
                rows.last_mut().unwrap().push(i);
                x += need;
            }
            for row in rows {
                ui.horizontal_top(|ui| {
                    for i in row {
                        match i {
                            0 => tune_module(ui, s, conv, sid, &mut df),
                            1 => pitch_module(ui, s, sid),
                            2 => envelope_module(ui, &mut s.settings),
                            3 => playback_module(ui, &mut s.settings),
                            4 => filter_module(ui, &mut s.settings),
                            5 => syllable_module(ui, s, sid),
                            6 => vibrato_module(ui, &mut s.settings, sid),
                            _ => scratch_module(ui, &mut s.settings, sid),
                        }
                    }
                });
            }
        });
        ui.add_space(4.0);
        let cached = s.rt.as_ref().map(|r| r.cached_keys()).unwrap_or_default();
        if let Some(k) = key_strip(ui, &s.settings, &cached, &held, conv, key_h) {
            df.audition = Some(k);
        }
        if format!("{:?}", s.settings) != before {
            app.daw.snap_dirty = true;
        }
    }
    match sub_act {
        SubAct::Add => {
            if let Some(n) = app.daw.add_sub_sampler(tid, sid) {
                app.daw.pr.sub = n as u8;
                app.daw.status = Some(format!("Sub-sampler {n}: load a sample into it, then pick it for notes in the piano roll"));
            }
        }
        SubAct::Remove(i) => app.daw.remove_sub_sampler(tid, sid, i),
        SubAct::None => {}
    }
    if let Some(a) = take_auto_ask(ui) {
        apply_auto_ask(&mut app.daw, tid, sid, a);
    }
    apply_deferred(app, ui, tid, sid, df);
}

fn filter_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "FILTER", 200.0, |ui| {
        ui.horizontal(|ui| {
            ui.toggle_value(&mut st.filter.on, "On").hint("A filter on every voice (it also runs while its cutoff is automated or modulated)");
            egui::ComboBox::from_id_salt(ui.scope_id().with("fmode")).width(90.0).selected_text(st.filter.mode.label()).show_ui(ui, |ui| {
                for m in FilterMode::ALL {
                    ui.selectable_value(&mut st.filter.mode, m, m.label());
                }
            });
        });
        ui.horizontal(|ui| {
            let r = knob(ui, &mut st.filter.cutoff_hz, 20.0, 20000.0, 20000.0, true, "Cutoff", |v| SParam::Cutoff.text(v));
            automatable(ui, &r, SParam::Cutoff);
            let r = knob(ui, &mut st.filter.reso, 0.0, 1.0, 0.0, false, "Reso", |v| format!("{:.0}%", v * 100.0));
            automatable(ui, &r, SParam::Resonance);
        });
        ui.label(RichText::new("Right-click a knob to automate or modulate it").small().color(pal::text_dim()));
    });
}

/// The sampler's title row and buttons. True: "add a sub-sampler" was clicked.
fn header(ui: &mut Ui, s: &mut Sampler, col: Color32, df: &mut Deferred, sub: usize, n_subs: usize) -> bool {
    let mut add_sub = false;
    // wraps: a narrow window keeps every button reachable
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(if sub == 0 { "KARVUS SAMPLER".to_string() } else { format!("SUB-SAMPLER {sub}") }).strong().color(col));
        if n_subs == 0 && ui.button("+ Sub-sampler").hint("More samples in this instrument: notes pick one in the piano roll, so one track switches between sounds").clicked() {
            add_sub = true;
        }
        if ui.button("Load…").clicked() {
            if let Some(p) = rfd::FileDialog::new().add_filter("Audio or video", &super::MEDIA_EXT).pick_file() {
                df.load_path = Some(p);
            }
        }
        if ui.button("From editor").hint("Use the sample open in the sample editor (with its root note)").clicked() {
            df.from_editor = true;
        }
        if sub == 0 && s.sample.is_some() && ui.button("Edit in editor").hint("Open the sample in the sample editor; 'Send back to DAW' when done").clicked() {
            df.to_editor = true;
        }
        if s.sample.is_some() && ui.button("To MIDI…").hint("Write the sample's notes out as MIDI (a melody, or a whole mix with MuScriptor)").clicked() {
            df.to_midi = true;
        }
        if s.sample.is_some() && ui.button("Send as clip").hint("Put the sample (with its video) on an audio track at the playhead: the selected audio track, else a new one").clicked() {
            df.to_clip = true;
        }
        if let Some(b) = &s.sample {
            ui.label(RichText::new(&s.sample_name).strong());
            ui.label(RichText::new(format!("{:.3} s · {} Hz · {}", b.duration_secs(), b.sample_rate, if b.num_channels() == 1 { "mono" } else { "stereo" })).small().color(pal::text_dim()));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (txt, c, spin) = match (&s.rt, &s.building) {
                (_, Some(_)) => ("preparing sample…".to_string(), pal::warn(), true),
                (Some(rt), None) if rt.settings().needs_render() => {
                    let p = rt.pending();
                    (format!("{} keys rendered{}", rt.cached(), if p > 0 { format!(" · {p} rendering") } else { String::new() }), if p > 0 { pal::warn() } else { pal::good() }, p > 0)
                }
                (Some(_), None) => ("realtime".to_string(), pal::good(), false),
                (None, None) => (String::new(), pal::text_dim(), false),
            };
            ui.label(RichText::new(txt).small().color(c));
            if spin {
                ui.spinner();
            }
        });
    });
    add_sub
}

/// Waveform with draggable start / end / loop handles. Returns a dropped file.
fn waveform(ui: &mut Ui, s: &mut Sampler, col: Color32, conv: OctaveConvention) -> Option<PathBuf> {
    let h = (ui.available_height() * 0.3).clamp(56.0, 120.0);
    let (wr, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click_and_drag());
    let p = ui.painter_at(wr);
    p.rect_filled(wr, cr(6.0), pal::wave_back());
    let mut dropped = None;
    if let Some(path) = resp.dnd_release_payload::<PathBuf>() {
        dropped = Some((*path).clone());
    }
    if let Some(f) = ui.input(|i| if wr.contains(i.pointer.hover_pos().unwrap_or_default()) { i.raw.dropped_files.first().map(|f| f.path().to_path_buf()) } else { None }) {
        dropped = Some(f);
    }
    if resp.dnd_hover_payload::<PathBuf>().is_some() {
        p.rect_stroke(wr, cr(6.0), Stroke::new(lw(2.0), pal::accent()), egui::StrokeKind::Inside);
    }
    let Some(b) = s.sample.clone() else {
        p.text(wr.center(), egui::Align2::CENTER_CENTER, "Drop a sample here (or on the track)", fid(15.0), pal::text_dim());
        return dropped;
    };
    draw_wave(&p, wr.shrink2(vec2(0.0, 10.0)), &b, col);
    let st = &mut s.settings;
    let xs = |f: f64| wr.left() + (f as f32) * wr.width();
    let fx = |x: f32| ((x - wr.left()) / wr.width()).clamp(0.0, 1.0) as f64;
    let shade = pal::trim_shade();
    p.rect_filled(Rect::from_x_y_ranges(wr.left()..=xs(st.start), wr.y_range()), 0.0, shade);
    p.rect_filled(Rect::from_x_y_ranges(xs(st.end)..=wr.right(), wr.y_range()), 0.0, shade);
    let reg = (st.end - st.start).max(1e-6);
    let looping = st.loop_mode != LoopMode::Off;
    let la = st.start + st.loop_start * reg;
    let lb = st.start + st.loop_end * reg;
    if looping {
        p.rect_filled(Rect::from_x_y_ranges(xs(la)..=xs(lb), wr.top()..=wr.top() + 8.0), cr(2.0), pal::target());
        p.rect_filled(Rect::from_x_y_ranges(xs(la)..=xs(lb), wr.y_range()), 0.0, pal::target().gamma_multiply(0.07));
    }
    // syllables: numbered parts, banded
    for (i, sy) in st.syllables.iter().enumerate() {
        let r = Rect::from_x_y_ranges(xs(sy.start)..=xs(sy.end), wr.top() + 22.0..=wr.top() + 38.0);
        p.rect_filled(r.shrink2(vec2(1.0, 0.0)), cr(3.0), pal::accent().gamma_multiply(if i % 2 == 0 { 0.30 } else { 0.18 }));
        let label = if sy.text.is_empty() { format!("{}", i + 1) } else { format!("{} {}", i + 1, sy.text) };
        p.with_clip_rect(r).text(r.left_center() + vec2(4.0, 0.0), egui::Align2::LEFT_CENTER, label, fid(11.0), pal::text());
    }
    // handles: 0 start, 1 end, 2 loop start, 3 loop end, 4 + i syllable marker i
    let handles: Vec<(usize, f32, Color32, &str)> = {
        let mut v = vec![(0, xs(st.start), pal::good(), "S"), (1, xs(st.end), pal::error(), "E")];
        if looping {
            v.push((2, xs(la), pal::target(), "L"));
            v.push((3, xs(lb), pal::target(), "L"));
        }
        for (i, sy) in st.syllables.iter().enumerate().skip(1) {
            v.push((3 + i, xs(sy.start), pal::accent(), "|"));
        }
        v
    };
    for (i, x, c, l) in &handles {
        if *i >= 4 {
            p.line_segment([pos2(*x, wr.top() + 20.0), pos2(*x, wr.bottom())], Stroke::new(lw(1.5), *c));
            p.rect_filled(Rect::from_min_size(pos2(*x - 4.0, wr.top() + 22.0), vec2(8.0, 16.0)), cr(2.0), *c);
            continue;
        }
        let top = if *i >= 2 { wr.top() } else { wr.bottom() - 14.0 };
        p.line_segment([pos2(*x, wr.top()), pos2(*x, wr.bottom())], Stroke::new(lw(2.0), *c));
        p.rect_filled(Rect::from_min_size(pos2(*x - 7.0, top), vec2(14.0, 14.0)), cr(3.0), *c);
        p.text(pos2(*x, top + 7.0), egui::Align2::CENTER_CENTER, *l, fid(10.0), crate::ui::color::polarity_text(*c));
    }
    // root info
    let root_hz = midi_to_hz(st.root, 440.0);
    p.text(wr.left_top() + vec2(8.0, 12.0), egui::Align2::LEFT_TOP, format!("root {}  ({root_hz:.1} Hz)", describe_hz(root_hz, 440.0, conv)), fid(12.0), pal::target());
    // drag nearest handle (decided at press position)
    let id = ui.scope_id().with("wave_handle");
    if resp.drag_started() || resp.clicked() {
        if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
            let best = handles.iter().min_by(|a, b| (a.1 - o.x).abs().partial_cmp(&(b.1 - o.x).abs()).unwrap()).map(|h| h.0).unwrap_or(0);
            ui.data_mut(|d| d.insert_temp(id, best));
        }
    }
    if resp.dragged() || resp.clicked() {
        if let Some(pp) = resp.interact_pointer_pos() {
            let h: usize = ui.data(|d| d.get_temp(id)).unwrap_or(0);
            let f = fx(pp.x);
            match h {
                0 => st.start = f.min(st.end - 0.002),
                1 => st.end = f.max(st.start + 0.002),
                2 => st.loop_start = ((f - st.start) / reg).clamp(0.0, st.loop_end - 0.002),
                3 => st.loop_end = ((f - st.start) / reg).clamp(st.loop_start + 0.002, 1.0),
                m => {
                    let i = m - 3;
                    if i < st.syllables.len() {
                        let v = f.clamp(st.syllables[i - 1].start + 0.002, st.syllables[i].end - 0.002);
                        st.syllables[i - 1].end = v;
                        st.syllables[i].start = v;
                    }
                }
            }
        }
    }
    // double-click adds a syllable marker, right-click on one removes it
    if resp.double_clicked() {
        if let Some(pp) = resp.interact_pointer_pos() {
            let mut m: Vec<f64> = st.syllables.iter().skip(1).map(|s| s.start).collect();
            m.push(fx(pp.x));
            st.syllables = voicemod::split_at(&m, &st.syllables);
        }
    }
    if resp.secondary_clicked() {
        if let Some(pp) = resp.interact_pointer_pos() {
            if let Some(i) = st.syllables.iter().enumerate().skip(1).find(|(_, s)| (xs(s.start) - pp.x).abs() < 6.0).map(|(i, _)| i) {
                let end = st.syllables[i].end;
                st.syllables[i - 1].end = end;
                st.syllables.remove(i);
                if st.syllables.len() == 1 {
                    st.syllables.clear();
                }
            }
        }
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    resp.hint("Drag S / E to set the region the sampler plays, L handles for the loop. Double-click to add a syllable marker (drag it, right-click to remove). Drop a file to replace the sample.");
    dropped
}

fn tune_module(ui: &mut Ui, s: &mut Sampler, conv: OctaveConvention, sid: u64, df: &mut Deferred) {
    let detected = s.detected_hz;
    let st = &mut s.settings;
    module(ui, "TUNING", 250.0, |ui| {
        ui.horizontal(|ui| {
            let r = st.root.round() as i32;
            let cents = ((st.root - st.root.round()) * 100.0).round();
            ui.vertical(|ui| {
                ui.label(RichText::new("ROOT").small().color(pal::text_dim()));
                ui.label(RichText::new(conv.midi_to_name(r)).size(ts(26.0)).strong().color(pal::target()));
                ui.label(RichText::new(format!("{cents:+.0} ct · {:.1} Hz", midi_to_hz(st.root, 440.0))).small().color(pal::text_dim()));
            });
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    if ui.small_button("-oct").clicked() {
                        st.root -= 12.0;
                    }
                    if ui.small_button("-1").clicked() {
                        st.root -= 1.0;
                    }
                    if ui.small_button("+1").clicked() {
                        st.root += 1.0;
                    }
                    if ui.small_button("+oct").clicked() {
                        st.root += 12.0;
                    }
                });
                if ui.add(egui::Button::new(RichText::new("Detect root").strong()).min_size(vec2(120.0, 24.0))).hint("Detect the pitch of the region and use it as the root").clicked() {
                    df.detect = true;
                }
                if let Some(h) = detected {
                    ui.label(RichText::new(format!("found {}", describe_hz(h, 440.0, conv))).small().color(pal::contour()));
                }
            });
        });
        st.root = st.root.clamp(0.0, 127.49);
        let mut ai = DetectAlgo::ALL.iter().position(|a| *a == st.pitch.detect.algo).unwrap_or(0);
        let labels: Vec<&str> = DetectAlgo::ALL.iter().map(|a| a.label()).collect();
        if combo(ui, &format!("sdet{sid}"), &mut ai, &labels) {
            st.pitch.detect.algo = DetectAlgo::ALL[ai];
        }
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut st.pitch.detect.min_hz).range(20.0..=2000.0).suffix(" Hz"));
            ui.label("to");
            ui.add(egui::DragValue::new(&mut st.pitch.detect.max_hz).range(50.0..=8000.0).suffix(" Hz"));
        });
        ui.horizontal(|ui| {
            let mut c = (st.root - st.root.round()) * 100.0;
            if knob(ui, &mut c, -50.0, 50.0, 0.0, false, "Root ct", |v| format!("{v:+.0}")).changed() {
                st.root = st.root.round() + c / 100.0;
            }
            let mut tr = st.transpose as f64;
            if knob(ui, &mut tr, -48.0, 48.0, 0.0, false, "Transpose", |v| format!("{:+}", v.round() as i32)).changed() {
                st.transpose = tr.round() as i32;
            }
            knob(ui, &mut st.fine_cents, -100.0, 100.0, 0.0, false, "Fine", |v| format!("{v:+.0}c"));
        });
        ui.checkbox(&mut st.keytrack, "Key tracking").hint("Off: every key plays the sample at its own pitch (drums)");
    });
}

fn pitch_module(ui: &mut Ui, s: &mut Sampler, sid: u64) {
    let st = &mut s.settings;
    module(ui, "PITCH ENGINE  (how keys are pitched)", 300.0, |ui| {
        let algos = [
            (PitchAlgo::Resample, "Resample", "classic varispeed, realtime"),
            (PitchAlgo::StretchResample, "Stretch + resample", "WSOLA / vocoder / PaulStretch / Rubber Band…"),
            (PitchAlgo::Psola, "PSOLA", "voices, keeps formants"),
            (PitchAlgo::Spectral, "Spectral", "phase vocoder, formant control"),
            (PitchAlgo::RubberBand, "Rubber Band", "studio quality"),
            (PitchAlgo::FrequencyShift, "Frequency shift", "inharmonic, metallic"),
            (PitchAlgo::Harmonic, "Harmonic shift", "pitched sounds, sharp harmonics"),
            (PitchAlgo::ZeroPadded, "Zero-padded vocoder", "smooth, noise left alone"),
        ];
        for (a, name, desc) in algos {
            let sel = st.pitch.algo == a;
            let r = ui.add(egui::Button::new(RichText::new(name).strong().color(if sel { pal::text() } else { pal::text_dim() })).selected(sel).min_size(vec2(284.0, 20.0)));
            let desc = if a == PitchAlgo::RubberBand && !crate::dsp::rubberband::available() { "the Rubber Band library isn't installed: uses the spectral shifter" } else { desc };
            if r.hint(desc).clicked() {
                st.pitch.algo = a;
            }
        }
        ui.add_space(4.0);
        ui.label(RichText::new(match st.pitch.algo {
            PitchAlgo::Resample => "Pitch and length change together. Plays instantly.",
            _ => "Keeps the length. Each key renders in the background and is cached. Export always waits for every key.",
        }).small().color(pal::text_dim()));
        crate::ui::tune::pitch_params_ui(ui, &mut st.pitch, &format!("spitch{sid}"));
        st.sync_interp();
        if st.pitch.algo != PitchAlgo::Resample {
            use crate::daw::sampler::Unrendered;
            let mut u = (st.unrendered == Unrendered::Resample) as usize;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Keys not rendered yet").small().color(pal::text_dim()));
                if crate::ui::widgets::combo(ui, &format!("sunr{sid}"), &mut u, &["Stay silent", "Preview with resampling"]) {
                    st.unrendered = if u == 1 { Unrendered::Resample } else { Unrendered::Silent };
                }
            });
            if st.unrendered == Unrendered::Resample {
                ui.label(RichText::new("Preview interpolation").small().color(pal::text_dim()));
                crate::ui::tune::interp_ui(ui, &mut st.interp, &format!("sinterp{sid}"));
            }
        }
        ui.separator();
        ui.checkbox(&mut st.flatten, RichText::new("Flatten (autotune) onto the root").strong()).hint("Removes drift/vibrato first so every key is dead on pitch");
        if st.flatten {
            let mut e = st.prep.engine.min(4) as usize;
            if crate::ui::widgets::combo(ui, &format!("sprep{sid}"), &mut e, &crate::daw::sampler::Prep::ENGINES) {
                st.prep.engine = e as u8;
            }
            ui.horizontal(|ui| {
                knob(ui, &mut st.flatten_strength, 0.0, 1.0, 1.0, false, "Strength", |v| format!("{:.0}%", v * 100.0));
                knob(ui, &mut st.flatten_retune_ms, 0.0, 300.0, 20.0, false, "Retune", |v| format!("{v:.0}ms"));
                knob(ui, &mut st.flatten_keep_vibrato, 0.0, 1.0, 0.0, false, "Vibrato", |v| format!("{:.0}%", v * 100.0));
            });
            if st.prep.engine > 0 {
                ui.horizontal(|ui| {
                    knob(ui, &mut st.prep.formant_cents, -1200.0, 1200.0, 0.0, false, "Formant", |v| format!("{v:+.0}c")).hint("Move the formants (the vowel colour) without changing the pitch");
                    if st.prep.breath <= 0.0 {
                        st.prep.breath = 1.0;
                    }
                    knob(ui, &mut st.prep.breath, 0.0, 2.0, 1.0, false, "Breath", |v| format!("{:.0}%", v * 100.0)).hint("How much of the breath / noise is kept");
                });
            }
        }
        ui.collapsing(RichText::new("Clean-up").strong(), |ui| {
            let c = &mut st.prep.cleanup;
            ui.label(RichText::new("Like the sample editor's clean-up, before the sample is mapped to keys (with or without flatten).").small().color(pal::text_dim()));
            ui.horizontal(|ui| {
                let mut lc = c.low_cut as f64;
                if knob(ui, &mut lc, 0.0, 100.0, 0.0, false, "Low cut", |v| if v <= 0.0 { "Off".into() } else { format!("{v:.0}%") }).hint("A high-pass under the lowest fundamental (100%: right under it)").changed() {
                    c.low_cut = lc as f32;
                }
                let mut cl = c.cleanliness as f64;
                if knob(ui, &mut cl, 0.0, 100.0, 0.0, false, "Clean", |v| if v <= 0.0 { "Off".into() } else { format!("{v:.0}%") }).hint("Keep narrow bands around the harmonics; the noise between them falls away").changed() {
                    c.cleanliness = cl as f32;
                }
                let mut la = c.limit_amount as f64;
                if knob(ui, &mut la, 0.0, 100.0, 50.0, false, "Limit", |v| format!("{v:.0}")).hint("Harmonic limiter hardness (with the limiter on)").changed() {
                    c.limit_amount = la as f32;
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut c.limiter, "Harmonic limiter").hint("Hold loud harmonics down: the first ones -3 dB under their peak, so the tone is steadier");
                if c.limiter && c.offsets.iter().all(|o| *o >= -0.01) {
                    for (i, o) in c.offsets.iter_mut().enumerate().take(6) {
                        *o = -3.0 + i as f32 * 0.5;
                    }
                }
                ui.checkbox(&mut c.normalize, "Normalize");
            });
        });
    });
}

fn envelope_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "ENVELOPE & OUTPUT", 270.0, |ui| {
        adsr_graph(ui, st);
        ui.horizontal(|ui| {
            let r = knob(ui, &mut st.attack_ms, 0.1, 5000.0, 0.1, true, "Attack", ms_fmt);
            automatable(ui, &r, SParam::Attack);
            let r = knob(ui, &mut st.decay_ms, 0.1, 10000.0, 0.1, true, "Decay", ms_fmt);
            automatable(ui, &r, SParam::Decay);
            let r = knob(ui, &mut st.sustain, 0.0, 1.0, 1.0, false, "Sustain", |v| format!("{:.0}%", v * 100.0));
            automatable(ui, &r, SParam::Sustain);
            let r = knob(ui, &mut st.release_ms, 1.0, 10000.0, 40.0, true, "Release", ms_fmt);
            automatable(ui, &r, SParam::Release);
        });
        if st.attack_ms <= 0.11 {
            st.attack_ms = 0.0;
        }
        if st.decay_ms <= 0.11 {
            st.decay_ms = 0.0;
        }
        ui.horizontal(|ui| {
            let r = knob(ui, &mut st.volume_db, -48.0, 12.0, 0.0, false, "Volume", |v| format!("{v:+.1}dB"));
            automatable(ui, &r, SParam::Volume);
            let r = knob(ui, &mut st.pan, -1.0, 1.0, 0.0, false, "Pan", |v| if v.abs() < 0.01 { "C".into() } else if v < 0.0 { format!("L{:.0}", -v * 100.0) } else { format!("R{:.0}", v * 100.0) });
            automatable(ui, &r, SParam::Pan);
            knob(ui, &mut st.vel_sens, 0.0, 1.0, 0.6, false, "Velocity", |v| format!("{:.0}%", v * 100.0));
            knob(ui, &mut st.declick_ms, 0.0, 20.0, 2.0, false, "Declick", |v| format!("{v:.1}ms"));
        });
    });
}

fn ms_fmt(v: f64) -> String {
    if v < 0.15 {
        "0".into()
    } else if v < 1000.0 {
        format!("{v:.0}ms")
    } else {
        format!("{:.2}s", v / 1000.0)
    }
}

/// Draggable ADSR shape: drag the attack peak sideways, the decay/sustain point anywhere,
/// the release end sideways.
fn adsr_graph(ui: &mut Ui, st: &mut SamplerSettings) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 70.0), Sense::click_and_drag());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    let seg = r.width() / 4.0;
    let tx = |ms: f64, max: f64| ((ms.max(0.0) / max).sqrt().min(1.0) as f32) * seg;
    let x0 = r.left() + 2.0;
    let xa = x0 + tx(st.attack_ms, 5000.0);
    let xd = xa + tx(st.decay_ms, 10000.0);
    let xs = xd + seg * 0.8;
    let xr = xs + tx(st.release_ms, 10000.0);
    let ytop = r.top() + 6.0;
    let ybot = r.bottom() - 4.0;
    let ys = ybot - (ybot - ytop) * st.sustain as f32;
    let pts = vec![pos2(x0, ybot), pos2(xa, ytop), pos2(xd, ys), pos2(xs, ys), pos2(xr, ybot)];
    // filled area as vertical strips (shape isn't convex)
    for w in pts.windows(2) {
        let quad = vec![w[0], w[1], pos2(w[1].x, ybot), pos2(w[0].x, ybot)];
        p.add(egui::Shape::convex_polygon(quad, pal::graph_fill(), Stroke::NONE));
    }
    p.add(egui::Shape::line(pts.clone(), Stroke::new(lw(2.0), pal::accent())));
    for q in [pts[1], pts[2], pts[4]] {
        p.circle_filled(q, 4.0, pal::handle());
    }
    let id = ui.scope_id().with("adsr_drag");
    if resp.drag_started() {
        if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
            let cand = [(1usize, pts[1]), (2, pts[2]), (4, pts[4])];
            let best = cand.iter().min_by(|a, b| a.1.distance(o).partial_cmp(&b.1.distance(o)).unwrap()).map(|c| c.0).unwrap_or(1);
            ui.data_mut(|d| d.insert_temp(id, best));
        }
    }
    if resp.dragged() {
        if let Some(pp) = resp.interact_pointer_pos() {
            let which: usize = ui.data(|d| d.get_temp(id)).unwrap_or(1);
            let inv = |dx: f32, max: f64| ((dx.max(0.0) / seg).min(1.0) as f64).powi(2) * max;
            match which {
                1 => st.attack_ms = inv(pp.x - x0, 5000.0),
                2 => {
                    st.decay_ms = inv(pp.x - xa, 10000.0);
                    st.sustain = (((ybot - pp.y) / (ybot - ytop)) as f64).clamp(0.0, 1.0);
                }
                _ => st.release_ms = inv(pp.x - xs, 10000.0).max(1.0),
            }
        }
    }
    resp.hint("Drag the points: attack, decay / sustain, release");
}

fn playback_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "PLAYBACK", 230.0, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.toggle_value(&mut st.reverse, "Reverse");
            ui.toggle_value(&mut st.one_shot, "One-shot").hint("Ignore note length: always play to the end");
            ui.toggle_value(&mut st.cut_itself, "Cut itself").hint("A new note cuts the previous one (stutters, YTPMV)");
            ui.toggle_value(&mut st.mono, "Mono").hint("One voice at a time, with glide in resample mode");
        });
        ui.add_space(4.0);
        ui.label(RichText::new("Loop").small().color(pal::text_dim()));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut st.loop_mode, LoopMode::Off, "Off");
            ui.selectable_value(&mut st.loop_mode, LoopMode::Forward, "Forward");
            ui.selectable_value(&mut st.loop_mode, LoopMode::PingPong, "Ping-pong");
        });
        if st.loop_mode != LoopMode::Off {
            ui.label(RichText::new("Drag the L handles on the waveform.").small().color(pal::text_dim()));
        }
        ui.horizontal(|ui| {
            let r = knob(ui, &mut st.glide_ms, 0.0, 1000.0, 60.0, false, "Glide", |v| format!("{v:.0}ms"));
            automatable(ui, &r, SParam::Glide);
            let mut vo = st.max_voices as f64;
            if knob(ui, &mut vo, 1.0, 64.0, 32.0, false, "Voices", |v| format!("{}", v.round() as i32)).changed() {
                st.max_voices = vo.round() as usize;
            }
        });
    });
}

fn syllable_module(ui: &mut Ui, s: &mut Sampler, sid: u64) {
    let sample = s.sample.clone();
    let st = &mut s.settings;
    module(ui, "SYLLABLES  (notes pick one)", 250.0, |ui| {
        let sens_id = ui.scope_id().with(("syl_sens", sid));
        let mut sens: f64 = ui.data(|d| d.get_temp(sens_id)).unwrap_or(0.5);
        ui.horizontal(|ui| {
            knob(ui, &mut sens, 0.0, 1.0, 0.5, false, "Sensitivity", |v| format!("{:.0}%", v * 100.0));
            ui.vertical(|ui| {
                if ui.add_enabled(sample.is_some(), egui::Button::new("Auto-split")).hint("Put a marker where each word or syllable starts (the region's texts are kept by position)").clicked() {
                    if let Some(b) = &sample {
                        let mono: Vec<f32> = if b.num_channels() > 1 { b.channels[0].iter().zip(&b.channels[1]).map(|(a, c)| 0.5 * (a + c)).collect() } else { b.channels[0].clone() };
                        let m = voicemod::detect_syllables(&mono, b.sample_rate, sens, 0.06);
                        st.syllables = if m.is_empty() { Vec::new() } else { voicemod::split_at(&m, &st.syllables) };
                    }
                }
                if ui.add_enabled(!st.syllables.is_empty(), egui::Button::new("Clear")).clicked() {
                    st.syllables.clear();
                }
            });
        });
        ui.data_mut(|d| d.insert_temp(sens_id, sens));
        if st.syllables.is_empty() {
            ui.label(RichText::new("Double-click the waveform to split it. In the piano roll, keys 1–9 give the selected notes a syllable (0 = the whole region); the video follows.").small().color(pal::text_dim()));
        }
        egui::ScrollArea::vertical().id_salt(("syls", sid)).max_height(110.0).show(ui, |ui| {
            for (i, sy) in st.syllables.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{:>2}", i + 1)).monospace().color(pal::accent()));
                    ui.add(egui::TextEdit::singleline(&mut sy.text).hint_text("text").desired_width(110.0));
                    ui.label(RichText::new(format!("{:.0}–{:.0}%", sy.start * 100.0, sy.end * 100.0)).small().color(pal::text_dim()));
                });
            }
        });
    });
}

fn vibrato_module(ui: &mut Ui, st: &mut SamplerSettings, sid: u64) {
    use voicemod::{Shape, SYNC_DIVISIONS};
    let v = &mut st.vibrato;
    module(ui, "VIBRATO  (turntable wobble)", 240.0, |ui| {
        ui.horizontal(|ui| {
            let l = if v.on { "On" } else { "Off" };
            ui.toggle_value(&mut v.on, l);
            egui::ComboBox::from_id_salt(("vib_shape", sid)).selected_text(v.shape.label()).show_ui(ui, |ui| {
                for s in Shape::ALL {
                    ui.selectable_value(&mut v.shape, s, s.label());
                }
            });
            let cur = SYNC_DIVISIONS.iter().find(|d| (d.0 - v.sync_beats).abs() < 1e-6).map(|d| d.1).unwrap_or("Free (Hz)");
            egui::ComboBox::from_id_salt(("vib_sync", sid)).selected_text(cur).show_ui(ui, |ui| {
                for (b, l) in SYNC_DIVISIONS {
                    ui.selectable_value(&mut v.sync_beats, *b, *l);
                }
            });
        });
        ui.add_enabled_ui(v.on, |ui| {
            ui.horizontal(|ui| {
                let r = knob(ui, &mut v.depth_cents, 0.0, 1200.0, 50.0, false, "Depth", |x| format!("{x:.0}c"));
                automatable(ui, &r, SParam::VibratoDepth);
                if v.sync_beats <= 0.0 {
                    let r = knob(ui, &mut v.rate_hz, 0.1, 20.0, 5.5, true, "Rate", |x| format!("{x:.1}Hz"));
                    automatable(ui, &r, SParam::VibratoRate);
                }
                knob(ui, &mut v.phase, 0.0, 1.0, 0.0, false, "Phase", |x| format!("{:.0}°", x * 360.0));
                knob(ui, &mut v.delay_ms, 0.0, 2000.0, 0.0, false, "Delay", |x| format!("{x:.0}ms"));
            });
        });
    });
}

fn scratch_module(ui: &mut Ui, st: &mut SamplerSettings, sid: u64) {
    use voicemod::{Edge, TimeMode, SCRATCH_MAX_RATE};
    let sc = &mut st.scratch;
    module(ui, "SCRATCH  (speed over the note)", 300.0, |ui| {
        ui.horizontal(|ui| {
            let l = if sc.on { "On" } else { "Off" };
            ui.toggle_value(&mut sc.on, l);
            egui::ComboBox::from_id_salt(("scr_preset", sid)).selected_text("Preset…").show_ui(ui, |ui| {
                for (name, time, pts) in voicemod::scratch_presets() {
                    if ui.selectable_label(false, name).clicked() {
                        sc.on = true;
                        sc.time = time;
                        sc.points = pts;
                    }
                }
            });
            egui::ComboBox::from_id_salt(("scr_edge", sid)).selected_text(sc.edge.label()).show_ui(ui, |ui| {
                for e in Edge::ALL {
                    ui.selectable_value(&mut sc.edge, e, e.label());
                }
            }).response.hint("What plays when the scratch runs off the sample (or syllable)");
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Time").small().color(pal::text_dim()));
            egui::ComboBox::from_id_salt(("scr_time", sid)).selected_text(sc.time.label()).show_ui(ui, |ui| {
                for t in TimeMode::ALL {
                    ui.selectable_value(&mut sc.time, t, t.label());
                }
            });
            // a baby scratch: forward-back strokes
            let bid = ui.scope_id().with(("baby", sid));
            let (mut n, mut beats): (usize, f64) = ui.data(|d| d.get_temp(bid)).unwrap_or((2, 1.0));
            ui.add(egui::DragValue::new(&mut n).range(1..=8).suffix("×"));
            egui::ComboBox::from_id_salt(("baby_len", sid)).width(48.0).selected_text(match beats { b if b < 0.3 => "1/16", b if b < 0.6 => "1/8", b if b < 1.5 => "1/4", _ => "1/2" }).show_ui(ui, |ui| {
                for (b, l) in [(0.25, "1/16"), (0.5, "1/8"), (1.0, "1/4"), (2.0, "1/2")] {
                    ui.selectable_value(&mut beats, b, l);
                }
            });
            if ui.button("Baby").hint("Forward-back strokes over the chosen length").clicked() {
                sc.on = true;
                sc.time = TimeMode::Beats;
                sc.points = voicemod::baby_scratch(n, beats);
            }
            ui.data_mut(|d| d.insert_temp(bid, (n, beats)));
        });
        let x1 = match sc.time {
            TimeMode::Note => 1.0,
            _ => sc.points.iter().map(|p| p.0).fold(1.0f64, f64::max).max(0.5) * 1.15,
        };
        let pts_now = sc.points.clone();
        let curve = move |x: f64| voicemod::rate_at(&pts_now, x);
        const GY: &[(f64, &str)] = &[(-2.0, "-2"), (-1.0, "-1"), (0.0, "0"), (1.0, "1"), (2.0, "2")];
        let e = crate::ui::curves::Editor {
            size: vec2(284.0, 120.0),
            axes: crate::ui::curves::Axes { x0: 0.0, x1, y0: -SCRATCH_MAX_RATE.min(3.0), y1: SCRATCH_MAX_RATE.min(3.0), log_x: false },
            min_points: 1,
            max_points: 64,
            sorted: true,
            snap_y: Some(0.25),
            curve: Some(&curve),
            grid_y: GY,
            grid_x: &[],
        };
        let sel_id = ui.scope_id().with(("scr_sel", sid));
        let mut sel: Option<usize> = ui.data(|d| d.get_temp(sel_id)).unwrap_or(None);
        ui.add_enabled_ui(sc.on, |ui| {
            if crate::ui::curves::edit(ui, &e, &mut sc.points, &mut sel, |_, _| {}) {
                sc.sort();
            }
        });
        ui.data_mut(|d| d.insert_temp(sel_id, sel));
        ui.label(RichText::new(format!("Speed (1 = normal, below 0 = backwards) over {}. The video scrubs along.", match sc.time { TimeMode::Note => "the note", TimeMode::Seconds => "seconds", TimeMode::Beats => "beats" })).small().color(pal::text_dim()));
    });
}

/// Keyboard strip: root highlighted, rendered keys marked, click/drag to audition.
fn key_strip(ui: &mut Ui, st: &SamplerSettings, cached: &[u8], held: &[u8], conv: OctaveConvention, h: f32) -> Option<u8> {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click_and_drag());
    let p = ui.painter_at(r);
    let lo = 24i32;
    let hi = 108i32;
    let is_black = |k: i32| matches!(k.rem_euclid(12), 1 | 3 | 6 | 8 | 10);
    let whites: Vec<i32> = (lo..=hi).filter(|k| !is_black(*k)).collect();
    let ww = r.width() / whites.len() as f32;
    let root = st.root.round() as i32;
    let key_rect = |k: i32| -> Rect {
        if is_black(k) {
            let wi = whites.iter().position(|w| *w == k - 1).unwrap_or(0);
            Rect::from_min_size(pos2(r.left() + (wi as f32 + 1.0) * ww - ww * 0.32, r.top()), vec2(ww * 0.64, h * 0.6))
        } else {
            let wi = whites.iter().position(|w| *w == k).unwrap_or(0);
            Rect::from_min_size(pos2(r.left() + wi as f32 * ww, r.top()), vec2(ww - 1.0, h))
        }
    };
    let mut hit = None;
    let ptr = resp.interact_pointer_pos();
    for pass in 0..2 {
        for k in lo..=hi {
            if is_black(k) != (pass == 1) {
                continue;
            }
            let kr = key_rect(k);
            let mut fill = if pass == 1 { pal::key_black() } else { pal::key_white() };
            if k == root {
                fill = pal::target();
            }
            if held.contains(&(k as u8)) {
                fill = pal::key_down();
            }
            p.rect_filled(kr, cr(2.0), fill);
            if st.needs_render() && cached.contains(&(k as u8)) {
                p.circle_filled(pos2(kr.center().x, kr.bottom() - 5.0), 2.5, pal::good());
            }
            if pass == 0 && k % 12 == 0 {
                p.text(pos2(kr.center().x, kr.bottom() - 12.0), egui::Align2::CENTER_CENTER, conv.midi_to_name(k), fid(9.0), pal::key_text());
            }
            if let Some(pp) = ptr {
                if kr.contains(pp) {
                    hit = Some(k as u8);
                }
            }
        }
    }
    let resp = resp.hint("Click or drag to audition the whole rack. Orange = root, green dot = key rendered.");
    if resp.is_pointer_button_down_on() { hit } else { None }
}

fn apply_deferred(app: &mut App, ui: &mut Ui, tid: u64, sid: u64, df: Deferred) {
    let conv = app.convention;
    if let Some(p) = df.load_path {
        match crate::audio::load_file(&p) {
            Ok((buf, meta)) => {
                let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let root = meta.root_note.map(|n| (n, meta.fine_cents));
                app.daw.load_sample_into_sub(tid, sid, df.sub, Arc::new(buf), &name, Some(p.clone()), root);
                app.daw.status = Some(format!("Loaded {name}{}", if root.is_some() { " (root note from file)" } else { "" }));
            }
            Err(e) => app.daw.status = Some(format!("Could not load {}: {e:#}", p.display())),
        }
    }
    if df.from_editor && !app.buf.is_empty() {
        let name = app.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or("edited sample".into());
        let root = app.meta.root_note.map(|n| (n, app.meta.fine_cents)).or_else(|| {
            app.tune.analysis.as_ref().and_then(|a| a.source_hz).map(|h| {
                let m = hz_to_midi(h, 440.0);
                (m.round() as u8, ((m - m.round()) * 100.0) as f32)
            })
        });
        app.daw.load_sample_into_sub(tid, sid, df.sub, app.buf.clone(), &name, app.path.clone(), root);
        // the editor's video comes along, cut like its sample (it may come from a clip or
        // Find sounds, with no file of its own)
        let target = if df.sub == 0 { crate::daw::VideoTarget::Slot(tid, sid) } else { crate::daw::VideoTarget::Sub(tid, sid, df.sub) };
        let map = app.video_map.clone();
        app.send_video_to(target, map);
    }
    if df.to_midi {
        let found = app.daw.project.track(tid).and_then(|t| t.instruments.iter().find(|s| s.id == sid)).and_then(|s| s.sampler()).and_then(|s| s.unit(df.sub)).and_then(|s| s.sample.clone().map(|b| (b, s.sample_name.clone())));
        if let Some((b, name)) = found {
            super::transcribe::open_buffer(app, &name, b);
        }
    }
    if df.to_clip {
        let slot = app.daw.project.track(tid).and_then(|t| t.instruments.iter().find(|s| s.id == sid));
        let video = if df.sub == 0 { slot.and_then(|s| s.video.clone()) } else { slot.and_then(|s| s.sampler()).and_then(|s| s.subs.get(df.sub - 1)).and_then(|u| u.video.clone()) };
        let found = slot.and_then(|s| s.sampler()).and_then(|s| s.unit(df.sub)).and_then(|s| s.sample.clone().map(|b| (b, s.sample_name.clone())));
        if let Some((b, name)) = found {
            let b = app.daw.at_engine_rate(b);
            let (track, beat) = app.daw.clip_drop_spot();
            let cid = app.daw.add_audio_clip(track, beat, b, &name, None);
            app.daw.set_target_video(crate::daw::VideoTarget::Clip(cid), video);
            app.daw.status = Some(format!("Added {name} as a clip"));
        }
    }
    if df.to_editor {
        let slot = app.daw.project.track(tid).and_then(|t| t.instruments.iter().find(|s| s.id == sid));
        let video = slot.and_then(|s| s.video.clone());
        let found = slot.and_then(|s| s.sampler()).and_then(|s| s.sample.clone().map(|b| (b, s.sample_name.clone(), s.settings.root)));
        if let Some((b, name, root)) = found {
            app.editor_open_buffer((*b).clone(), &name, crate::app::EditorLink::Sampler(tid, sid), video);
            app.meta.root_note = Some(root.round().clamp(0.0, 127.0) as u8);
            app.meta.fine_cents = ((root - root.round()) * 100.0) as f32;
        }
    }
    if df.detect {
        if let Some(s) = app.daw.project.track_mut(tid).and_then(|t| t.instruments.iter_mut().find(|s| s.id == sid)).and_then(|s| s.sampler_mut()).and_then(|s| s.unit_mut(df.sub)) {
            if let Some(b) = &s.sample {
                let st = &s.settings;
                let n = b.len();
                let a = (st.start * n as f64) as usize;
                let e = ((st.end * n as f64) as usize).max(a + 1).min(n);
                let region = b.slice(a, e);
                let track = crate::dsp::pitch_detect::analyze(&region.mono(), region.sample_rate, &st.pitch.detect);
                if let Some(h) = track.summary(Summary::Median) {
                    s.detected_hz = Some(h as f64);
                    s.settings.root = hz_to_midi(h as f64, 440.0);
                    app.daw.status = Some(format!("Detected {} ({h:.1} Hz): set as root", describe_hz(h as f64, 440.0, conv)));
                } else {
                    app.daw.status = Some("No pitch found: try another algorithm or range".into());
                }
                app.daw.snap_dirty = true;
            }
        }
    }
    // audition (whole rack of the track)
    let down = ui.input(|i| i.pointer.primary_down());
    let kb_held = ui.input(|i| crate::ui::keyboard::KEYMAP.iter().any(|(k, _)| i.key_down(*k)));
    let mouse_keys: Vec<(u64, u8)> = app.daw.held_live.iter().filter(|(t, _)| *t == tid).copied().collect();
    if let Some(k) = df.audition {
        if !kb_held {
            for (t, old) in mouse_keys.iter().filter(|(_, o)| *o != k) {
                app.daw.live_note(*t, *old, false);
            }
            app.daw.held_live.retain(|(t, o)| *t != tid || *o == k);
        }
        if !app.daw.held_live.contains(&(tid, k)) {
            app.daw.live_note(tid, k, true);
            app.daw.held_live.push((tid, k));
        }
    } else if !down && !kb_held && !mouse_keys.is_empty() {
        for (t, k) in mouse_keys {
            app.daw.live_note(t, k, false);
        }
        app.daw.held_live.retain(|(t, _)| *t != tid);
    }
}

fn draw_wave(p: &egui::Painter, r: Rect, b: &crate::audio::AudioBuf, col: Color32) {
    if b.is_empty() {
        return;
    }
    let ch = &b.channels[0];
    let n = ch.len();
    let w = r.width().max(1.0) as usize;
    let mid = r.center().y;
    let h = r.height() * 0.48;
    p.line_segment([pos2(r.left(), mid), pos2(r.right(), mid)], Stroke::new(lw(1.0), pal::dk(40, 42, 54)));
    for x in 0..w {
        let a = x * n / w;
        let e = ((x + 1) * n / w).min(n).max(a + 1);
        let stride = ((e - a) / 64).max(1);
        let (mut lo, mut hi) = (0.0f32, 0.0f32);
        let mut i = a;
        while i < e {
            lo = lo.min(ch[i]);
            hi = hi.max(ch[i]);
            i += stride;
        }
        let xx = r.left() + x as f32;
        p.line_segment([pos2(xx, mid - hi * h), pos2(xx, mid - lo * h)], Stroke::new(lw(1.0), col));
    }
}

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
