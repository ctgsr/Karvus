//! The Karvus Sampler's editor in the instrument panel: a header, the waveform (zoom, handles,
//! playheads), a strip with everything used all the time, the finer settings (all at once with
//! room, else on tabs) and a keyboard.

use super::track_color;
use crate::app::App;
use crate::daw::automation::SParam;
use crate::daw::project::Sampler;
use crate::daw::sampler::{FilterMode, LoopMode, SamplerSettings, Unrendered};
use crate::daw::voicemod;
use crate::daw::voicing::{Channels, GlideMode, GlideShape, ModEnv, StretchMode, MAX_UNISON};
use crate::dsp::notes::{describe_hz, hz_to_midi, midi_to_hz, OctaveConvention};
use crate::dsp::pitch::PitchAlgo;
use crate::dsp::pitch_detect::{DetectAlgo, Summary};
use crate::dsp::stretch::StretchAlgo;
use crate::ui::theme::*;
use crate::ui::widgets::{combo, knob};
use crate::ui::HintExt as _;
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke, Ui};
use std::path::PathBuf;
use std::sync::Arc;

/// What was dropped on the waveform.
enum Dropped {
    File(PathBuf),
    /// A sample of the project bin.
    Sample(u64),
}

#[derive(Default)]
struct Deferred {
    /// The sub-sampler the panel shows (0: the main sample).
    sub: usize,
    load: Option<Dropped>,
    from_editor: bool,
    to_editor: bool,
    to_midi: bool,
    to_clip: bool,
    to_bin: bool,
    detect: bool,
    audition: Option<u8>,
    /// The volume envelope's graph is in view with its knobs.
    volume_graph: bool,
}

fn module<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(pal::bg_raised())
        .corner_radius(cr(8.0))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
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
    crate::ui::widgets::knob_menu(r, |ui| {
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

// ------------------------------------------------------------------ pages

/// The tabs, for the finer things: what is used all the time is in view next to them.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Wave,
    Pitch,
    Stretch,
    Envelopes,
    Voices,
    Motion,
    Sample,
    Syllables,
}

impl Page {
    const NARROW: [Page; 8] = [Page::Wave, Page::Pitch, Page::Stretch, Page::Envelopes, Page::Voices, Page::Motion, Page::Sample, Page::Syllables];
    const WIDE: [Page; 6] = [Page::Wave, Page::Envelopes, Page::Voices, Page::Motion, Page::Sample, Page::Syllables];
    fn label(self) -> &'static str {
        match self {
            Page::Wave => "Wave",
            Page::Pitch => "Pitch",
            Page::Stretch => "Stretch",
            Page::Envelopes => "Envelopes",
            Page::Voices => "Voices",
            Page::Motion => "Motion",
            Page::Sample => "Sample",
            Page::Syllables => "Syllables",
        }
    }
    fn hint(self) -> &'static str {
        match self {
            Page::Wave => "The waveform: what plays, the loop, fades",
            Page::Pitch => "How flatten works, and the pitch engine's settings",
            Page::Stretch => "The stretch engine's settings",
            Page::Envelopes => "The shape of volume, pitch and filter over each note",
            Page::Voices => "Unison, FM / ring modulation / distortion of each note, the sample as an oscillator, how a glide moves",
            Page::Motion => "Vibrato and scratch",
            Page::Sample => "Fades, channels, velocity, random differences, clean-up, finding the root",
            Page::Syllables => "Numbered parts of the sample that notes can pick",
        }
    }
    /// Something on it is switched on (a dot on its tab).
    fn active(self, s: &SamplerSettings) -> bool {
        match self {
            Page::Wave => false,
            Page::Pitch => s.flatten,
            Page::Stretch => s.stretch.mode != StretchMode::Off,
            Page::Envelopes => s.pitch_env.on || s.filter_env.on,
            Page::Voices => s.unison.count() > 1 || s.warp.active() || s.osc.on,
            Page::Motion => s.vibrato.on || s.scratch.on,
            Page::Sample => s.chance != Default::default() || s.fade_in > 0.0 || s.fade_out > 0.0 || s.channels != Channels::Stereo || s.prep.cleanup.active(),
            Page::Syllables => !s.syllables.is_empty(),
        }
    }
    /// What is on it. Nothing here is also in the groups that are always in view.
    fn cards(self) -> &'static [Card] {
        match self {
            Page::Wave => &[],
            Page::Pitch => &[Card::Flatten, Card::PitchOptions],
            Page::Stretch => &[Card::StretchOptions],
            Page::Envelopes => &[Card::VolumeEnv, Card::PitchEnv, Card::FilterEnv],
            Page::Voices => &[Card::Unison, Card::Warp, Card::Osc, Card::Glide],
            Page::Motion => &[Card::Vibrato, Card::Scratch],
            Page::Sample => &[Card::Sample, Card::Cleanup, Card::Chance, Card::Follow, Card::Root],
            Page::Syllables => &[Card::Syllables],
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Card {
    Flatten,
    PitchOptions,
    StretchOptions,
    VolumeEnv,
    PitchEnv,
    FilterEnv,
    Cleanup,
    Root,
    Unison,
    Warp,
    Osc,
    Glide,
    Vibrato,
    Scratch,
    Sample,
    Follow,
    Chance,
    Syllables,
}

/// A page's cards, without the volume envelope's graph when that is in view already.
fn cards_of(page: Page, df: &Deferred) -> &'static [Card] {
    let c = page.cards();
    if page == Page::Envelopes && df.volume_graph { &c[1..] } else { c }
}

fn draw_card(ui: &mut Ui, c: Card, s: &mut Sampler, conv: OctaveConvention, sid: u64, df: &mut Deferred) {
    match c {
        Card::Flatten => module(ui, "FLATTEN", |ui| {
            flatten_engine(ui, &mut s.settings, sid);
            flatten_knobs(ui, &mut s.settings);
        }),
        Card::PitchOptions => module(ui, "PITCH ENGINE", |ui| pitch_params(ui, &mut s.settings, sid)),
        Card::StretchOptions => module(ui, "STRETCH ENGINE", |ui| {
            stretch_quick(ui, s);
            if s.settings.live().is_none() {
                stretch_params(ui, s, sid);
            }
        }),
        Card::VolumeEnv => module(ui, "VOLUME ENVELOPE", |ui| {
            // (as tall as the part of the tab that is in view)
            let h = (ui.clip_rect().bottom() - ui.cursor().top() - 10.0).clamp(36.0, 104.0);
            volume_graph(ui, &mut s.settings, h);
        }),
        Card::PitchEnv => mod_env_module(ui, &mut s.settings.pitch_env, SParam::PitchEnv),
        Card::FilterEnv => mod_env_module(ui, &mut s.settings.filter_env, SParam::FilterEnv),
        Card::Cleanup => cleanup_module(ui, &mut s.settings),
        Card::Root => root_module(ui, s, conv, sid, df),
        Card::Unison => unison_module(ui, &mut s.settings),
        Card::Warp => warp_module(ui, &mut s.settings),
        Card::Osc => osc_module(ui, &mut s.settings),
        Card::Glide => glide_module(ui, &mut s.settings),
        Card::Vibrato => vibrato_module(ui, &mut s.settings.vibrato, sid, true),
        Card::Scratch => scratch_module(ui, &mut s.settings.scratch, sid, "note"),
        Card::Sample => sample_module(ui, &mut s.settings),
        Card::Follow => follow_module(ui, &mut s.settings),
        Card::Chance => chance_module(ui, &mut s.settings),
        Card::Syllables => syllable_module(ui, s, sid),
    }
}

/// Cards in columns, each under the shortest so far.
fn columns(ui: &mut Ui, cards: &[Card], mut draw: impl FnMut(&mut Ui, Card)) {
    let n = ((ui.available_width() / CARD_W) as usize).clamp(1, cards.len().max(1));
    ui.columns(n, |cols| {
        for c in cards {
            let i = (0..n).min_by(|a, b| cols[*a].cursor().top().total_cmp(&cols[*b].cursor().top())).unwrap_or(0);
            draw(&mut cols[i], *c);
        }
    });
}

/// The narrowest a card gets when there is a choice.
const CARD_W: f32 = 304.0;

fn page_id() -> egui::Id {
    egui::Id::NULL.with("sampler_page")
}

fn page_bar(ui: &mut Ui, st: &SamplerSettings, pages: &[Page]) -> Page {
    // GUI checks: KARVUS_SAMPLER_PAGE=N opens tab N (from 1)
    let first = || std::env::var("KARVUS_SAMPLER_PAGE").ok().and_then(|v| v.parse::<usize>().ok()).and_then(|i| pages.get(i.wrapping_sub(1)).copied()).unwrap_or(pages[0]);
    let mut page = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(page_id(), first));
    if !pages.contains(&page) {
        page = pages[0];
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.spacing_mut().button_padding.x = 5.0;
        for &p in pages {
            let on = p == page;
            let r = ui.add(egui::Button::new(RichText::new(p.label()).color(if on { pal::text() } else { pal::text_dim() })).selected(on)).hint(p.hint());
            if p.active(st) {
                ui.painter().circle_filled(r.rect.right_top() + vec2(-3.0, 3.0), 2.5, pal::accent());
            }
            if r.clicked() {
                page = p;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(page_id(), page));
    page
}

pub(super) fn panel(app: &mut App, ui: &mut Ui, tid: u64, sid: u64) {
    let conv = app.convention;
    let mut df = Deferred::default();
    let col = app.daw.project.track(tid).map(|t| track_color(t.color)).unwrap_or(pal::accent());
    let held: Vec<u8> = app.daw.held_live.iter().filter(|h| h.0 == tid).map(|h| h.1).collect();
    let (act, changed) = {
        let Some(main) = app.daw.project.track_mut(tid).and_then(|t| t.instruments.iter_mut().find(|x| x.id == sid)).and_then(|x| x.sampler_mut()) else { return };
        body(ui, main, col, conv, sid, &held, &mut df, crate::ui::phone::on())
    };
    if changed {
        app.daw.snap_dirty = true;
    }
    match act {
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

/// The groups a wide panel always shows (`group`).
const PLAY: usize = 0;
const FILTER: usize = 1;
const ENVELOPE: usize = 2;
const NOTES: usize = 3;
const OUTPUT: usize = 4;
// (only as rows: `row_group`)
const PITCH_ROW: usize = 5;
const STRETCH_ROW: usize = 6;
const LOOP_ROW: usize = 7;

/// The least each group needs as a row of small controls.
const ROW_W: [f32; 8] = [172.0, 312.0, 282.0, 352.0, 146.0, 440.0, 326.0, 262.0];

/// The least each group needs.
const GROUP_W: [f32; 5] = [234.0, 184.0, 292.0, 224.0, 176.0];

/// How the panel is laid out in the room it has.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Layout {
    /// A narrow or low panel: everything common in rows of small controls that are always in
    /// view, the waveform and the finer settings on tabs above them.
    Narrow,
    /// Pitch and stretch with all their options in columns of their own, the waveform and the
    /// other groups beside them; tabs only for the finer things.
    Wide,
    /// A maximised dock or a big window: the same with everything in view, no tabs.
    Full,
}

impl Layout {
    fn of(size: egui::Vec2) -> Layout {
        if size.x < 1090.0 || size.y < 365.0 {
            Layout::Narrow
        } else if size.y < 720.0 {
            Layout::Wide
        } else {
            Layout::Full
        }
    }
}

/// The whole panel. Returns what to do with sub-samplers, and whether a setting changed.
#[allow(clippy::too_many_arguments)]
fn body(ui: &mut Ui, main: &mut Sampler, col: Color32, conv: OctaveConvention, sid: u64, held: &[u8], df: &mut Deferred, phone: bool) -> (SubAct, bool) {
    let layout = Layout::of(ui.available_size());
    main.sel_sub = main.sel_sub.min(main.subs.len());
    let n_subs = main.subs.len();
    let mut act = sub_tabs(ui, main, col);
    let sub = main.sel_sub;
    df.sub = sub;
    let Some(s) = main.unit_mut(sub) else { return (act, false) };
    let before = s.settings.clone();
    if header(ui, s, col, df, sub, n_subs) {
        act = SubAct::Add;
    }
    let wave_id = egui::Id::NULL.with(("sampler_wave", sid, sub));
    if layout == Layout::Narrow {
        narrow(ui, s, col, conv, sid, wave_id, held, df, phone);
    } else {
        wide(ui, s, col, conv, sid, wave_id, held, df, layout == Layout::Full);
    }
    (act, s.settings != before)
}

#[allow(clippy::too_many_arguments)]
fn narrow(ui: &mut Ui, s: &mut Sampler, col: Color32, conv: OctaveConvention, sid: u64, wave_id: egui::Id, held: &[u8], df: &mut Deferred, phone: bool) {
    const ROWS: [usize; 8] = [PITCH_ROW, OUTPUT, STRETCH_ROW, LOOP_ROW, FILTER, ENVELOPE, NOTES, PLAY];
    ui.spacing_mut().item_spacing.y = 4.0;
    let avail = ui.available_height();
    let key_h = if phone {
        (avail * 0.2).clamp(60.0, 110.0)
    } else if avail < 330.0 {
        26.0
    } else {
        40.0
    };
    let id = egui::Id::NULL.with(("sampler_rows", sid));
    let rows_h: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(150.0);
    // what is left for the waveform and the tabs
    let rest = avail - rows_h - key_h - 12.0;
    if rest < 84.0 {
        // hardly any: all of it scrolls (on a phone the keys stay, as fingers on them play)
        let h = if phone { (avail - key_h - 8.0).max(60.0) } else { f32::INFINITY };
        egui::ScrollArea::vertical().id_salt(("sampler_all", sid)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
            let r = rows(ui, &ROWS, s, conv, df);
            remember(ui, id, rows_h, r);
            let page = page_bar(ui, &s.settings, &Page::NARROW);
            if page == Page::Wave {
                if let Some(p) = waveform(ui, s, col, conv, wave_id, 110.0) {
                    df.load = Some(p);
                }
            } else {
                columns(ui, cards_of(page, df), |ui, c| draw_card(ui, c, s, conv, sid, df));
            }
            if !phone {
                keys(ui, s, held, conv, key_h, df);
            }
        });
        if phone {
            finger_keys(ui, s, held, conv, sid, key_h, df);
        }
        return;
    }
    if rest > 330.0 {
        // the height for both: the waveform stays above the tabs
        let h = (rest - 210.0).min(280.0);
        if let Some(p) = waveform(ui, s, col, conv, wave_id, h) {
            df.load = Some(p);
        }
        column_of(ui, ui.available_width(), rest - h - 4.0, |ui| finer(ui, s, col, conv, sid, wave_id, df, &Page::NARROW[1..]));
    } else {
        let mut page = |ui: &mut Ui| finer(ui, s, col, conv, sid, wave_id, df, &Page::NARROW);
        // (little height: small bars there too)
        column_of(ui, ui.available_width(), rest, |ui| if rest < 200.0 { crate::ui::widgets::bars(|| page(ui)) } else { page(ui) });
    }
    let r = rows(ui, &ROWS, s, conv, df);
    remember(ui, id, rows_h, r);
    if phone {
        finger_keys(ui, s, held, conv, sid, key_h, df);
    } else {
        keys(ui, s, held, conv, key_h, df);
    }
}

#[allow(clippy::too_many_arguments)]
fn wide(ui: &mut Ui, s: &mut Sampler, col: Color32, conv: OctaveConvention, sid: u64, wave_id: egui::Id, held: &[u8], df: &mut Deferred, full: bool) {
    const PAD: f32 = 14.0;
    let (w, h) = (ui.available_width(), ui.available_height());
    let gap = ui.spacing().item_spacing.y;
    let key_h = 40.0;
    let pitch_w = (w * 0.24).clamp(300.0, 360.0);
    let stretch_w = (w * 0.16).clamp(206.0, 270.0);
    let column = |ui: &mut Ui, w: f32, add: &mut dyn FnMut(&mut Ui)| {
        ui.allocate_ui_with_layout(vec2(w, h), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_size(vec2(w, h));
            ui.set_max_width(w);
            add(ui);
        });
    };
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        column(ui, pitch_w, &mut |ui| {
            // (it only scrolls in a dock lower than this layout is for)
            egui::ScrollArea::vertical().id_salt(("spitchcol", sid)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                framed(ui, pitch_w - PAD, if full { 0.0 } else { h - 10.0 }, |ui| {
                    pitch_group(ui, &mut s.settings, conv, sid, df);
                    ui.add_space(3.0);
                    pitch_options(ui, &mut s.settings, sid);
                });
                if full {
                    warp_module(ui, &mut s.settings);
                    osc_module(ui, &mut s.settings);
                    cleanup_module(ui, &mut s.settings);
                    root_module(ui, s, conv, sid, df);
                    sample_module(ui, &mut s.settings);
                }
            });
        });
        column(ui, stretch_w, &mut |ui| {
            egui::ScrollArea::vertical().id_salt(("sstretchcol", sid)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                let out_h = 92.0;
                framed(ui, stretch_w - PAD, if full { 0.0 } else { h - out_h - 20.0 - gap }, |ui| stretch_group(ui, s, sid));
                framed(ui, stretch_w - PAD, out_h, |ui| group(ui, OUTPUT, s, sid, false));
                if full {
                    unison_module(ui, &mut s.settings);
                    glide_module(ui, &mut s.settings);
                    follow_module(ui, &mut s.settings);
                    chance_module(ui, &mut s.settings);
                }
            });
        });
        let right = ui.available_width();
        column(ui, right, &mut |ui| {
            // (as tall as they were last time; they wrap with the width)
            let id = egui::Id::NULL.with(("sampler_strip", sid));
            let strip_h: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(210.0);
            let top = (ui.available_height() - strip_h - key_h - 2.0 * gap).max(100.0);
            let graph = h > 500.0;
            // a low dock: the groups as rows, so the waveform keeps its height
            let low = h < 400.0;
            df.volume_graph = !low;
            if full {
                if let Some(p) = waveform(ui, s, col, conv, wave_id, (h * 0.26).clamp(130.0, 260.0) + 26.0) {
                    df.load = Some(p);
                }
            } else if right >= 1000.0 {
                // room for the finer settings beside the waveform
                let side = (right * 0.4).clamp(396.0, 660.0);
                ui.allocate_ui_with_layout(vec2(right, top), egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    column_of(ui, right - side - 6.0, top, |ui| {
                        if let Some(p) = waveform(ui, s, col, conv, wave_id, top) {
                            df.load = Some(p);
                        }
                    });
                    column_of(ui, side, top, |ui| finer(ui, s, col, conv, sid, wave_id, df, &Page::WIDE[1..]));
                });
            } else {
                column_of(ui, right, top, |ui| finer(ui, s, col, conv, sid, wave_id, df, &Page::WIDE));
            }
            let r = if low { rows(ui, &[LOOP_ROW, PLAY, FILTER, ENVELOPE, NOTES], s, conv, df) } else { groups(ui, &[PLAY, FILTER, ENVELOPE, NOTES], s, sid, graph) };
            remember(ui, id, strip_h, r);
            if full {
                let h = (ui.available_height() - key_h - gap).max(60.0);
                egui::ScrollArea::vertical().id_salt(("sampler_cards", sid)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                    let cards = [Card::PitchEnv, Card::FilterEnv, Card::Vibrato, Card::Scratch, Card::Syllables];
                    columns(ui, &cards, |ui, c| draw_card(ui, c, s, conv, sid, df));
                });
            }
            keys(ui, s, held, conv, key_h, df);
        });
    });
}

fn column_of(ui: &mut Ui, w: f32, h: f32, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(w, h), egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_min_size(vec2(w, h));
        ui.set_max_width(w);
        add(ui);
    });
}

/// The tabs of a wide panel, in the room they have.
#[allow(clippy::too_many_arguments)]
fn finer(ui: &mut Ui, s: &mut Sampler, col: Color32, conv: OctaveConvention, sid: u64, wave_id: egui::Id, df: &mut Deferred, pages: &[Page]) {
    let page = page_bar(ui, &s.settings, pages);
    let h = ui.available_height();
    if page == Page::Wave {
        if let Some(p) = waveform(ui, s, col, conv, wave_id, h) {
            df.load = Some(p);
        }
        return;
    }
    egui::ScrollArea::vertical().id_salt(("smods", sid, page as u8)).max_height(h).auto_shrink([false, false]).show(ui, |ui| {
        columns(ui, cards_of(page, df), |ui, c| draw_card(ui, c, s, conv, sid, df));
    });
}

/// Keeps a height for the next frame's layout.
fn remember(ui: &Ui, id: egui::Id, was: f32, now: f32) {
    if (now - was).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint();
    }
}

fn keys(ui: &mut Ui, s: &mut Sampler, held: &[u8], conv: OctaveConvention, h: f32, df: &mut Deferred) {
    let cached = s.rt.as_ref().map(|r| r.cached_keys()).unwrap_or_default();
    if let Some(k) = key_strip(ui, &mut s.settings, &cached, held, conv, h, (24, 108)) {
        df.audition = Some(k);
    }
}

/// How wide a white key is for a finger, about.
const FINGER_W: f32 = 40.0;

/// The keys of a phone: as many as fingers can hit, from the root's octave at first, and
/// buttons for the other octaves beside them.
fn finger_keys(ui: &mut Ui, s: &mut Sampler, held: &[u8], conv: OctaveConvention, sid: u64, h: f32, df: &mut Deferred) {
    const SIDE: f32 = 36.0;
    let id = finger_id(sid);
    let root = (s.settings.root.round() as i32).clamp(0, 127);
    let n = ((ui.available_width() - 2.0 * SIDE) / FINGER_W).round().max(7.0) as usize;
    let whites = |low: i32| (low..128).filter(|k| !matches!(k % 12, 1 | 3 | 6 | 8 | 10));
    // (always from a C, and never fewer than fit)
    let most = (0..=10).rev().map(|o| o * 12).find(|l| whites(*l).count() >= n).unwrap_or(0);
    let last = |low: i32| whites(low).take(n).last().unwrap_or(127);
    let (mut low, was): (i32, i32) = ui.data(|d| d.get_temp(id)).unwrap_or((root / 12 * 12, root));
    if root != was && !(low..=last(low)).contains(&root) {
        low = root / 12 * 12;
    }
    low = low.min(most);
    let cached = s.rt.as_ref().map(|r| r.cached_keys()).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let side = vec2(SIDE - 3.0, h);
        let shown = low;
        if ui.add_enabled(shown > 0, egui::Button::new("Oct\n-").min_size(side)).hint("An octave down").clicked() {
            low -= 12;
        }
        ui.scope(|ui| {
            ui.set_max_width(ui.available_width() - SIDE);
            let range = (shown, last(shown));
            crate::ui::touch::instant(egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), h)));
            if let Some(k) = key_strip(ui, &mut s.settings, &cached, held, conv, h, range) {
                df.audition = Some(k);
            }
        });
        if ui.add_enabled(shown < most, egui::Button::new("Oct\n+").min_size(side)).hint("An octave up").clicked() {
            low += 12;
        }
    });
    ui.data_mut(|d| d.insert_temp(id, (low, root)));
}

fn finger_id(sid: u64) -> egui::Id {
    egui::Id::NULL.with(("sampler_finger_keys", sid))
}

// ------------------------------------------------------------------ the groups in view

/// A group's box, `w` by at least `h` inside.
fn framed(ui: &mut Ui, w: f32, h: f32, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(6.0)).inner_margin(egui::Margin::symmetric(7, 5)).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
        ui.set_width(w);
        ui.set_min_height(h);
        ui.vertical(add);
    });
}


/// Which groups go in a row `avail` wide, from the first of `which`: how many, and what each
/// gets on top of its least width.
fn fill(which: &[usize], least: impl Fn(usize) -> f32, avail: f32) -> (usize, f32) {
    let (mut n, mut used) = (0, 0.0);
    while n < which.len() && (n == 0 || used + least(which[n]) + 5.0 <= avail) {
        used += least(which[n]) + if n > 0 { 5.0 } else { 0.0 };
        n += 1;
    }
    (n, ((avail - used) / n as f32).max(0.0))
}

/// Groups as rows of small controls, for low and narrow panels. Returns their height.
fn rows(ui: &mut Ui, which: &[usize], s: &mut Sampler, conv: OctaveConvention, df: &mut Deferred) -> f32 {
    const PAD: f32 = 10.0;
    let r = ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
        let avail = ui.available_width();
        let mut left = which;
        while !left.is_empty() {
            let (n, more) = fill(left, |k| ROW_W[k] * label_room() + PAD, avail);
            ui.horizontal_top(|ui| {
                for &k in &left[..n] {
                    let w = (ROW_W[k] * label_room() + more).min(avail - PAD);
                    egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(5.0)).inner_margin(egui::Margin::symmetric(5, 3)).show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
                        ui.spacing_mut().button_padding = vec2(5.0, 1.0);
                        ui.set_width(w);
                        ui.horizontal_wrapped(|ui| {
                            ui.set_min_height(crate::ui::widgets::BAR.y * label_room());
                            crate::ui::widgets::bars(|| row_group(ui, k, s, conv, df));
                        });
                    });
                }
            });
            left = &left[n..];
        }
    });
    r.response.rect.height()
}

/// The room left in a wrapped row for its menu (on a line of its own when there is hardly any).
fn rest_of_row(ui: &mut Ui) {
    if ui.available_size_before_wrap().x < 84.0 {
        ui.end_row();
    }
}

/// A group's controls in one row, the menu last: it takes what is left. (In a scope of its
/// own: a menu straight in a wrapped row goes to the next line.)
fn row_group(ui: &mut Ui, k: usize, s: &mut Sampler, conv: OctaveConvention, df: &mut Deferred) {
    match k {
        PITCH_ROW => {
            let st = &mut s.settings;
            title(ui, "PITCH");
            flatten_toggle(ui, st);
            if ui.button("–").hint("Root a semitone down").clicked() {
                st.root = (st.root - 1.0).max(0.0);
            }
            root_note(ui, st, conv, vec2(44.0, 20.0));
            if ui.button("+").hint("Root a semitone up").clicked() {
                st.root = (st.root + 1.0).min(127.49);
            }
            if ui.button("Detect").hint("Find the root from the sound of the region").clicked() {
                df.detect = true;
            }
            tune_knobs(ui, st);
            rest_of_row(ui);
            ui.scope(|ui| engine_menu(ui, "pitch", &mut st.pitch.algo, PITCH));
            st.sync_interp();
        }
        STRETCH_ROW => {
            let x = &mut s.settings.stretch;
            title(ui, "STRETCH");
            choice(ui, "stretch", 104.0, &mut x.mode, &StretchMode::ALL, StretchMode::label, StretchMode::hint);
            stretch_knob(ui, x);
            rest_of_row(ui);
            ui.add_enabled_ui(x.mode != StretchMode::Off, |ui| engine_menu(ui, "sengine", &mut x.engine.algo, STRETCH));
        }
        LOOP_ROW => {
            title(ui, "LOOP");
            loop_modes(ui, &mut s.settings);
            loop_fade(ui, &mut s.settings);
        }
        PLAY => play_toggles(ui, &mut s.settings),
        FILTER => {
            let st = &mut s.settings;
            title(ui, "FILTER");
            ui.toggle_value(&mut st.filter.on, "On").hint(FILTER_ON);
            filter_knobs(ui, st);
            rest_of_row(ui);
            let w = ui.available_size_before_wrap().x - 12.0;
            ui.scope(|ui| choice(ui, "fmode", w, &mut st.filter.mode, &FilterMode::ALL, FilterMode::label, |_| ""));
        }
        ENVELOPE => {
            title(ui, "ENV");
            volume_knobs(ui, &mut s.settings);
        }
        NOTES => {
            let st = &mut s.settings;
            title(ui, "NOTES");
            note_modes(ui, st);
            glide_knob(ui, st);
            rest_of_row(ui);
            let w = ui.available_size_before_wrap().x - 12.0;
            ui.scope(|ui| glide_menu(ui, st, w));
        }
        _ => output_knobs(ui, &mut s.settings),
    }
}

const FILTER_ON: &str = "A filter on every voice (it also runs while its cutoff is automated or modulated)";

/// Groups in rows that fill the width. Returns their height.
fn groups(ui: &mut Ui, which: &[usize], s: &mut Sampler, sid: u64, graph: bool) -> f32 {
    const PAD: f32 = 14.0;
    let r = ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
        let avail = ui.available_width();
        let mut left = which;
        while !left.is_empty() {
            let (n, more) = fill(left, |k| GROUP_W[k] + PAD, avail);
            let row = &left[..n];
            let tall = if graph && row.contains(&ENVELOPE) { 152.0 } else { 92.0 };
            ui.horizontal_top(|ui| {
                for &k in row {
                    framed(ui, (GROUP_W[k] + more).min(avail - PAD), tall, |ui| group(ui, k, s, sid, graph));
                }
            });
            left = &left[n..];
        }
    });
    r.response.rect.height()
}

/// The root note: step it, drag it, type it, or let it be found. (Right-clicking a key on the
/// keyboard sets it too.)
fn root_field(ui: &mut Ui, st: &mut SamplerSettings, conv: OctaveConvention, df: &mut Deferred) {
    let whole = st.root.round();
    let cents = st.root - whole;
    let mut to = None;
    ui.vertical(|ui| {
        ui.set_width(112.0);
        ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
        ui.spacing_mut().button_padding.x = 5.0;
        let step = |ui: &mut Ui, w: f32, l: &str, by: f64, h: &str| ui.add_sized([w, 20.0], egui::Button::new(l)).hint(h).clicked().then_some(st.root + by);
        ui.horizontal(|ui| {
            to = to.or(step(ui, 22.0, "–", -1.0, "Root a semitone down"));
            to = to.or(root_text(ui, st.root, conv, vec2(62.0, 22.0)));
            to = to.or(step(ui, 22.0, "+", 1.0, "Root a semitone up"));
        });
        ui.horizontal(|ui| {
            to = to.or(step(ui, 54.0, "–oct", -12.0, "Root an octave down"));
            to = to.or(step(ui, 54.0, "+oct", 12.0, "Root an octave up"));
        });
        ui.horizontal(|ui| {
            if ui.add_sized([54.0, 20.0], egui::Button::new("Detect")).hint("Find the root from the sound of the region").clicked() {
                df.detect = true;
            }
            let mut c = (cents * 100.0).round();
            if ui.add_sized([54.0, 20.0], egui::DragValue::new(&mut c).range(-50.0..=50.0).speed(0.3).custom_formatter(|v, _| format!("{v:+.0}c"))).hint("The root's cents").changed() {
                to = Some(whole + c / 100.0);
            }
        });
    });
    if let Some(v) = to {
        st.root = v.clamp(0.0, 127.49);
    }
}

/// The root's name to drag or type. What it was set to.
fn root_text(ui: &mut Ui, root: f64, conv: OctaveConvention, size: egui::Vec2) -> Option<f64> {
    let whole = root.round();
    let mut n = whole;
    let octave = conv.midi_octave(whole as i32);
    let field = egui::DragValue::new(&mut n)
        .speed(0.08)
        .range(0.0..=127.0)
        .custom_formatter(move |v, _| conv.midi_to_name(v.round() as i32))
        .custom_parser(move |t| conv.parse(t, octave));
    let r = ui.scope(|ui| {
        ui.style_mut().text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(ts(16.0)));
        ui.visuals_mut().override_text_color = Some(pal::target());
        ui.add_sized(size, field)
    });
    let r = r.inner.hint("The root: the key that plays the sample as it is. Drag, or click and type: C#5, A4 -20, 440 Hz. Or right-click a key on the keyboard");
    // dragging moves whole semitones and keeps the cents; typing says all of it
    r.changed().then(|| if r.dragged() { n.round() + (root - whole) } else { n })
}

fn root_note(ui: &mut Ui, st: &mut SamplerSettings, conv: OctaveConvention, size: egui::Vec2) {
    if let Some(v) = root_text(ui, st.root, conv, size) {
        st.root = v.clamp(0.0, 127.49);
    }
}

fn title(ui: &mut Ui, t: &str) {
    ui.label(RichText::new(t).small().strong().color(pal::accent()));
}

/// Flatten and the root, at the top of everything about pitch.
fn pitch_group(ui: &mut Ui, st: &mut SamplerSettings, conv: OctaveConvention, sid: u64, df: &mut Deferred) {
    ui.horizontal(|ui| {
        title(ui, "PITCH");
        flatten_toggle(ui, st);
        flatten_engine(ui, st, sid);
    });
    flatten_knobs(ui, st);
    ui.horizontal(|ui| {
        root_field(ui, st, conv, df);
        tune_knobs(ui, st);
    });
}

/// Tight rows, so an engine's options fit without scrolling.
fn tight(ui: &mut Ui) {
    let w = ui.available_width();
    let s = ui.spacing_mut();
    s.item_spacing.y = 3.0;
    s.interact_size.y = 18.0;
    s.button_padding.y = 1.0;
    s.slider_width = (w - 150.0).clamp(50.0, 160.0);
}

/// The pitch engine and all its settings.
fn pitch_options(ui: &mut Ui, st: &mut SamplerSettings, sid: u64) {
    ui.horizontal(|ui| {
        title(ui, "ENGINE");
        engine_menu(ui, "pitch", &mut st.pitch.algo, PITCH);
    });
    pitch_params(ui, st, sid);
}

/// How long: a share, or beats. (Turning it is enough to switch it on.)
fn stretch_knob(ui: &mut Ui, x: &mut crate::daw::voicing::SampleStretch) {
    match x.mode {
        StretchMode::Beats => {
            knob(ui, &mut x.beats, 0.0625, 256.0, 4.0, true, "Beats", |v| format!("{v:.2}")).hint("How many beats the sample lasts. Right-click to type it");
        }
        StretchMode::Note => {}
        StretchMode::Off | StretchMode::Amount => {
            let mut a = if x.mode == StretchMode::Off { 1.0 } else { x.amount };
            if knob(ui, &mut a, 0.1, 10.0, 1.0, true, "Length", |v| format!("{:.0}%", v * 100.0)).hint("Longer or shorter at the same pitch; the video follows").changed() {
                x.mode = StretchMode::Amount;
                x.amount = a;
            }
        }
    }
}

/// The usual lengths as buttons.
fn stretch_quick(ui: &mut Ui, s: &mut Sampler) {
    let secs = s.sample.as_ref().map(|b| b.duration_secs()).unwrap_or(0.0) * (s.settings.end - s.settings.start).abs();
    let x = &mut s.settings.stretch;
    let (beats, all) = match x.mode {
        StretchMode::Note => {
            // (a label in a row doesn't wrap by itself)
            ui.add(egui::Label::new(RichText::new("The sample ends where each note ends. Notes played live have no length yet: they play it as it is.").small().color(pal::text_dim())).wrap());
            return;
        }
        StretchMode::Beats => (true, [("1/4", 1.0), ("1/2", 2.0), ("1 bar", 4.0), ("2 bars", 8.0)]),
        _ => (false, [("×½", 0.5), ("×1", 1.0), ("×2", 2.0), ("×4", 4.0)]),
    };
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
        for row in all.chunks(2) {
            ui.horizontal(|ui| {
                for (l, to) in row {
                    if ui.add_sized([44.0, 18.0], egui::Button::new(*l).small()).clicked() {
                        if beats {
                            x.beats = *to;
                        } else {
                            x.mode = StretchMode::Amount;
                            x.amount = *to;
                        }
                    }
                }
            });
        }
        if !beats {
            let a = if x.mode == StretchMode::Amount { x.amount } else { 1.0 };
            ui.label(RichText::new(format!("{:.2} s", secs * a)).small().color(pal::text_dim()));
        }
    });
}

/// The settings of the picked stretch engine.
fn stretch_params(ui: &mut Ui, s: &mut Sampler, sid: u64) {
    let x = &mut s.settings.stretch;
    ui.add_enabled_ui(x.mode != StretchMode::Off, |ui| {
        tight(ui);
        crate::ui::tune::stretch_params_ui(ui, &mut x.engine, &format!("sstretch{sid}"));
    });
}

/// Stretch, its engine and all of that engine's settings.
fn stretch_group(ui: &mut Ui, s: &mut Sampler, sid: u64) {
    let live = s.settings.live().is_some();
    let x = &mut s.settings.stretch;
    ui.horizontal(|ui| {
        title(ui, "STRETCH");
        let w = ui.available_width() - 8.0;
        choice(ui, "stretch", w, &mut x.mode, &StretchMode::ALL, StretchMode::label, StretchMode::hint);
    });
    ui.horizontal(|ui| {
        stretch_knob(ui, &mut s.settings.stretch);
        stretch_quick(ui, s);
    });
    let x = &mut s.settings.stretch;
    if live {
        ui.add(egui::Label::new(RichText::new("The live pitch engine stretches too: nothing is rendered.").small().color(pal::text_dim())).wrap());
        return;
    }
    ui.add_enabled_ui(x.mode != StretchMode::Off, |ui| {
        title(ui, "ENGINE");
        engine_menu(ui, "sengine", &mut x.engine.algo, STRETCH);
    });
    stretch_params(ui, s, sid);
}

fn flatten_toggle(ui: &mut Ui, st: &mut SamplerSettings) {
    ui.toggle_value(&mut st.flatten, "Flatten").hint("Autotune the sample onto its root first, so every key is dead on pitch");
}

fn flatten_engine(ui: &mut Ui, st: &mut SamplerSettings, sid: u64) {
    ui.add_enabled_ui(st.flatten, |ui| {
        let mut e = st.prep.engine.min(4) as usize;
        if crate::ui::widgets::combo(ui, &format!("sprep{sid}"), &mut e, &crate::daw::sampler::Prep::ENGINES) {
            st.prep.engine = e as u8;
        }
    });
}

fn flatten_knobs(ui: &mut Ui, st: &mut SamplerSettings) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        // (turning a knob is enough to switch it on)
        let mut on = st.flatten;
        let mut turned = |r: egui::Response| on |= r.changed() && !r.double_clicked();
        turned(knob(ui, &mut st.flatten_strength, 0.0, 1.0, 1.0, false, "Strength", pct).hint("How far the pitch is pulled onto the root"));
        turned(knob(ui, &mut st.flatten_retune_ms, 0.0, 300.0, 20.0, false, "Retune", |v| format!("{v:.0}ms")).hint("How quickly it gets there"));
        turned(knob(ui, &mut st.flatten_keep_vibrato, 0.0, 1.0, 0.0, false, "Vibrato", pct).hint("How much of the voice's own vibrato stays"));
        st.flatten = on;
        if st.flatten && st.prep.engine > 0 {
            knob(ui, &mut st.prep.formant_cents, -1200.0, 1200.0, 0.0, false, "Formant", |v| format!("{v:+.0}c")).hint("Move the formants (the vowel colour) without changing the pitch");
            if st.prep.breath <= 0.0 {
                st.prep.breath = 1.0;
            }
            knob(ui, &mut st.prep.breath, 0.0, 2.0, 1.0, false, "Breath", pct).hint("How much of the breath / noise is kept");
        }
    });
}

fn tune_knobs(ui: &mut Ui, st: &mut SamplerSettings) {
    let mut tr = st.transpose as f64;
    if knob(ui, &mut tr, -48.0, 48.0, 0.0, false, "Semitones", |v| format!("{:+}", v.round() as i32)).changed() {
        st.transpose = tr.round() as i32;
    }
    knob(ui, &mut st.fine_cents, -100.0, 100.0, 0.0, false, "Fine", |v| format!("{v:+.0}c"));
}

/// The settings of the picked pitch engine.
fn pitch_params(ui: &mut Ui, st: &mut SamplerSettings, sid: u64) {
    tight(ui);
    if matches!(st.pitch.algo, PitchAlgo::RubberBand | PitchAlgo::VoiceClear) && !crate::dsp::rubberband::available() {
        ui.label(RichText::new("The Rubber Band library isn't installed: uses the spectral shifter.").small().color(pal::warn()));
    }
    let id = format!("spitch{sid}");
    if st.pitch.algo == PitchAlgo::StretchResample {
        engine_menu(ui, "pstretch", &mut st.pitch.stretch.algo, STRETCH);
        crate::ui::tune::stretch_params_ui(ui, &mut st.pitch.stretch, &id);
        crate::ui::tune::interp_ui(ui, &mut st.pitch.interp, &id);
    } else {
        crate::ui::tune::pitch_params_ui(ui, &mut st.pitch, &id);
    }
    st.sync_interp();
}

fn play_toggles(ui: &mut Ui, st: &mut SamplerSettings) {
    ui.toggle_value(&mut st.reverse, "Reverse");
    ui.toggle_value(&mut st.one_shot, "One-shot").hint("Ignore note length: always play to the end");
    ui.toggle_value(&mut st.keytrack, "Keys").hint("The keys change the pitch. Off: every key plays the sample at its own pitch (drums)");
}

fn loop_fade(ui: &mut Ui, st: &mut SamplerSettings) {
    ui.add_enabled_ui(st.loop_mode != LoopMode::Off, |ui| {
        knob(ui, &mut st.loop_fade, 0.0, 0.5, 0.0, false, "Crossfade", pct).hint("Hides where the loop jumps back, or (ping-pong) rounds the corner where it turns. A loop that reaches the end of the sample gets a little shorter for it");
    });
}

fn loop_modes(ui: &mut Ui, st: &mut SamplerSettings) {
    for (m, l) in [(LoopMode::Off, "Off"), (LoopMode::Forward, "Forward"), (LoopMode::PingPong, "Ping-pong")] {
        ui.selectable_value(&mut st.loop_mode, m, RichText::new(l).small());
    }
}

fn filter_knobs(ui: &mut Ui, st: &mut SamplerSettings) {
    // (turning a knob is enough to switch it on)
    let r = knob(ui, &mut st.filter.cutoff_hz, 20.0, 20000.0, 20000.0, true, "Cutoff", |v| SParam::Cutoff.text(v));
    st.filter.on |= r.changed() && !r.double_clicked();
    automatable(ui, &r, SParam::Cutoff);
    let r = knob(ui, &mut st.filter.reso, 0.0, 1.0, 0.0, false, "Reso", pct);
    automatable(ui, &r, SParam::Resonance);
    let e = &mut st.filter_env;
    let mut a = if e.on { e.amount } else { 0.0 };
    let r = knob(ui, &mut a, -8.0, 8.0, 0.0, false, "Envelope", |v| format!("{v:+.1}oct")).hint("How far the filter's envelope opens it over each note (its shape is with the envelopes)");
    if r.changed() {
        e.on = a.abs() > 0.05;
        e.amount = a;
    }
    automatable(ui, &r, SParam::FilterEnv);
}

fn note_modes(ui: &mut Ui, st: &mut SamplerSettings) {
    if ui.selectable_label(!st.mono, "Poly").hint("Notes sound together").clicked() {
        st.mono = false;
    }
    if ui.selectable_label(st.mono, "Mono").hint("One note at a time").clicked() {
        st.mono = true;
    }
    ui.add_enabled_ui(st.mono, |ui| {
        ui.toggle_value(&mut st.legato, "Legato").hint("An overlapping note carries on through the sample at its new pitch instead of starting it again. The video carries on too");
    });
}

fn glide_knob(ui: &mut Ui, st: &mut SamplerSettings) {
    ui.add_enabled_ui(st.glide_mode != GlideMode::Off, |ui| {
        let r = knob(ui, &mut st.glide_ms, 0.0, 2000.0, 60.0, false, "Glide", |v| format!("{v:.0}ms")).hint("How long the pitch takes to arrive");
        automatable(ui, &r, SParam::Glide);
    });
}

fn glide_menu(ui: &mut Ui, st: &mut SamplerSettings, w: f32) {
    let was = st.glide_mode;
    choice(ui, "glide", w, &mut st.glide_mode, &GlideMode::ALL, GlideMode::label, GlideMode::hint);
    if was != st.glide_mode && st.glide_ms <= 0.0 {
        st.glide_ms = 60.0;
    }
}

fn output_knobs(ui: &mut Ui, st: &mut SamplerSettings) {
    let r = knob(ui, &mut st.volume_db, -48.0, 12.0, 0.0, false, "Volume", |v| format!("{v:+.1}dB"));
    automatable(ui, &r, SParam::Volume);
    let r = knob(ui, &mut st.pan, -1.0, 1.0, 0.0, false, "Pan", |v| if v.abs() < 0.01 { "C".into() } else if v < 0.0 { format!("L{:.0}", -v * 100.0) } else { format!("R{:.0}", v * 100.0) });
    automatable(ui, &r, SParam::Pan);
    let r = knob(ui, &mut st.drive, 0.0, 1.0, 0.0, false, "Drive", pct).hint("Warm saturation up to hard distortion. Quiet and loud parts come closer together");
    automatable(ui, &r, SParam::Drive);
}

/// One of `PLAY`, `FILTER`, … `graph`: there is height for the volume envelope's graph and big knobs.
fn group(ui: &mut Ui, k: usize, s: &mut Sampler, sid: u64, graph: bool) {
    match k {
        PLAY => {
            let source = s.rt.as_ref().map(|r| r.source().clone());
            let st = &mut s.settings;
            ui.horizontal(|ui| {
                title(ui, "PLAY");
                play_toggles(ui, st);
            });
            let msg_id = egui::Id::NULL.with(("find_loop", sid));
            ui.horizontal(|ui| {
                loop_fade(ui, st);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        ui.label(RichText::new("Loop").small().color(pal::text_dim()));
                        loop_modes(ui, st);
                    });
                    ui.horizontal(|ui| {
                        if ui.add_enabled(source.is_some(), egui::Button::new("Find").small()).hint("Find a loop: looks for a steady part of a held, pitched sound that loops without a jump").clicked() {
                            let found = source.as_ref().and_then(|b| crate::dsp::shape::find_loop(b, None, 4.0, 10.0, 0.0).map(|l| (l.start as f64 / b.len() as f64, l.end as f64 / b.len() as f64)));
                            if let Some((a, b)) = found {
                                (st.loop_start, st.loop_end) = (a, b);
                                if st.loop_mode == LoopMode::Off {
                                    st.loop_mode = LoopMode::Forward;
                                }
                            }
                            ui.data_mut(|d| d.insert_temp(msg_id, found.is_none()));
                        }
                        ui.add_enabled_ui(st.loop_mode != LoopMode::Off, |ui| {
                            ui.toggle_value(&mut st.loop_exit, RichText::new("Play out").small()).hint("When the note is let go, play on from the loop to the end of the sample (give it a long release)");
                        });
                        if ui.data(|d| d.get_temp::<bool>(msg_id)).unwrap_or(false) {
                            ui.label(RichText::new("none found").small().color(pal::warn())).hint("No steady pitched part: drag the L handles on the waveform");
                        }
                    });
                });
            });
        }
        FILTER => {
            let st = &mut s.settings;
            ui.horizontal(|ui| {
                title(ui, "FILTER");
                ui.toggle_value(&mut st.filter.on, "On").hint(FILTER_ON);
                let w = ui.available_width() - 8.0;
                choice(ui, "fmode", w, &mut st.filter.mode, &FilterMode::ALL, FilterMode::label, |_| "");
            });
            ui.horizontal(|ui| {
                filter_knobs(ui, st);
            });
        }
        ENVELOPE => {
            let st = &mut s.settings;
            title(ui, "VOLUME ENVELOPE");
            if graph {
                volume_graph(ui, st, 56.0);
                volume_knobs(ui, st);
            } else {
                // little height: small knobs, so the graph fits above them
                volume_graph(ui, st, 38.0);
                crate::ui::widgets::bars(|| volume_knobs(ui, st));
            }
        }
        NOTES => {
            let st = &mut s.settings;
            ui.horizontal(|ui| {
                title(ui, "NOTES");
                note_modes(ui, st);
            });
            ui.horizontal(|ui| {
                glide_knob(ui, st);
                ui.vertical(|ui| {
                    ui.label(RichText::new("Glide").small().color(pal::text_dim()));
                    let w = ui.available_width() - 8.0;
                    glide_menu(ui, st, w);
                    ui.toggle_value(&mut st.cut_itself, RichText::new("Cut itself").small()).hint("A new note cuts the previous one (stutters, YTPMV)");
                });
            });
        }
        _ => {
            let st = &mut s.settings;
            title(ui, "OUTPUT");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                output_knobs(ui, st);
            });
        }
    }
}

/// The sampler's title row and buttons. True: "add a sub-sampler" was clicked.
fn header(ui: &mut Ui, s: &mut Sampler, col: Color32, df: &mut Deferred, sub: usize, n_subs: usize) -> bool {
    let mut add_sub = false;
    // wraps: a narrow window keeps every button reachable
    ui.horizontal_wrapped(|ui| {
        match &s.sample {
            Some(b) => {
                let name: String = if s.sample_name.chars().count() > 34 { format!("{}…", s.sample_name.chars().take(33).collect::<String>()) } else { s.sample_name.clone() };
                ui.label(RichText::new(name).size(ts(15.0)).strong().color(col)).hint(if sub == 0 { "The main sample" } else { "This sub-sampler's sample" });
                ui.label(RichText::new(format!("{:.3} s · {} Hz · {}", b.duration_secs(), b.sample_rate, if b.num_channels() == 1 { "mono" } else { "stereo" })).small().color(pal::text_dim()));
            }
            None => {
                ui.label(RichText::new(if sub == 0 { "KARVUS SAMPLER".to_string() } else { format!("SUB-SAMPLER {sub}") }).strong().color(col));
            }
        }
        let ask = ui.button("Load…").clicked();
        if let Some(p) = crate::ui::dialog::FileDialog::new().add_filter("Audio or video", &super::MEDIA_EXT).file_at(ui, ask) {
            df.load = Some(Dropped::File(p));
        }
        presets_menu(ui, &mut s.settings);
        let loaded = s.sample.is_some();
        let mut more = |ui: &mut Ui, df: &mut Deferred| {
            if ui.button("From editor").hint("Use the sample open in the sample editor (with its root note)").clicked() {
                df.from_editor = true;
            }
            if loaded {
                if sub == 0 && ui.button("Edit in editor").hint("Open the sample in the sample editor; 'Send back to DAW' when done").clicked() {
                    df.to_editor = true;
                }
                if ui.button("To the bin").hint("Keep the sample in the project bin. Edit it there (Edit everywhere) and all that plays it changes: clips and samplers").clicked() {
                    df.to_bin = true;
                }
                if ui.button("To MIDI…").hint("Write the sample's notes out as MIDI (a melody, or a whole mix with MuScriptor)").clicked() {
                    df.to_midi = true;
                }
                if ui.button("Send as clip").hint("Put the sample (with its video) on an audio track at the playhead: the selected audio track, else a new one").clicked() {
                    df.to_clip = true;
                }
            }
            if n_subs == 0 && ui.button("+ Sub-sampler").hint("More samples in this instrument: notes pick one in the piano roll, so one track switches between sounds").clicked() {
                add_sub = true;
            }
        };
        if ui.available_rect_before_wrap().width().max(ui.max_rect().width()) < 640.0 {
            ui.menu_button("More", |ui| more(ui, df));
        } else {
            more(ui, df);
        }
        let (txt, c, spin) = match (&s.rt, &s.building) {
            (_, Some(_)) => ("preparing sample…".to_string(), pal::warn(), true),
            (Some(rt), None) if rt.settings().needs_render() => {
                let (p, what) = (rt.pending(), if rt.settings().stretch.per_note() { "lengths" } else { "keys" });
                (format!("{} {what} rendered{}", rt.cached(), if p > 0 { format!(" · {p} rendering") } else { String::new() }), if p > 0 { pal::warn() } else { pal::good() }, p > 0)
            }
            (Some(_), None) => ("realtime".to_string(), pal::good(), false),
            (None, None) => (String::new(), pal::text_dim(), false),
        };
        ui.label(RichText::new(txt).small().color(c));
        if spin {
            ui.spinner();
        }
    });
    add_sub
}

/// Ready-made sounds, and the user's own. The sample, its root and region stay.
fn presets_menu(ui: &mut Ui, st: &mut SamplerSettings) {
    use crate::presets;
    // (stays open while a name is typed)
    let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    egui::containers::menu::MenuButton::new("Presets").config(stay).ui(ui, |ui| {
        ui.set_min_width(230.0);
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            let all = presets::samplers();
            for (i, p) in all.iter().enumerate() {
                if p.user && (i == 0 || !all[i - 1].user) {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    if ui.button(&p.name).hint("Set how the sampler plays. The sample, its root, region and volume stay").clicked() {
                        let _ = presets::apply_sampler(st, p);
                        ui.close();
                    }
                    if p.user && ui.small_button("×").hint("Delete this preset").clicked() {
                        let _ = presets::delete_sampler(&p.name);
                    }
                });
            }
        });
        ui.separator();
        let id = egui::Id::NULL.with("sampler_preset_name");
        let mut name: String = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut name).hint_text("name").desired_width(150.0));
            if ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Save")).hint("Keep these settings as a preset of your own").clicked() && presets::save_sampler(&name, st).is_ok() {
                name.clear();
            }
        });
        ui.data_mut(|d| d.insert_temp(id, name));
    });
}

// ------------------------------------------------------------------ waveform

/// What can be dragged on the waveform.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Handle {
    Start,
    End,
    LoopStart,
    LoopEnd,
    FadeIn,
    FadeOut,
    Syllable(usize),
    /// The view itself.
    Pan,
}

/// The part of the sample in view, 0..1, and for which sample.
#[derive(Clone, Copy, PartialEq, Debug)]
struct View {
    a: f64,
    b: f64,
    of: usize,
    /// Quiet samples are drawn taller: the loudest place fills the height.
    tall: f32,
}

impl View {
    /// `f` times as wide around `at`, at least `least` wide.
    fn zoom(&mut self, f: f64, at: f64, least: f64) {
        let w = ((self.b - self.a) * f).clamp(least.min(1.0), 1.0);
        let k = ((at - self.a) / (self.b - self.a)).clamp(0.0, 1.0);
        self.set(at - k * w, w);
    }
    fn set(&mut self, a: f64, w: f64) {
        self.a = a.clamp(0.0, 1.0 - w);
        self.b = self.a + w;
    }
}

/// The nearest place to `at` (samples) where the wave crosses zero, within 10 ms.
fn zero_crossing(b: &crate::audio::AudioBuf, at: f64) -> f64 {
    let x = &b.channels[0];
    let i = (at.max(0.0) as usize).min(x.len());
    let far = b.sample_rate as usize / 100;
    let hit = |k: usize| k == 0 || k >= x.len() || (x[k - 1] <= 0.0) != (x[k] <= 0.0) || x[k] == 0.0;
    (0..far).find_map(|d| {
        let up = i + d;
        if up <= x.len() && hit(up) {
            return Some(up as f64);
        }
        i.checked_sub(d).filter(|k| hit(*k)).map(|k| k as f64)
    })
    .unwrap_or(at)
}

const SYLLABLE_Y: f32 = 22.0;

/// The waveform with its handles: region, loop, fades and syllables. Ctrl+wheel zooms at the
/// pointer, the wheel moves along. Returns what is dropped on it.
fn waveform(ui: &mut Ui, s: &mut Sampler, col: Color32, conv: OctaveConvention, id: egui::Id, room: f32) -> Option<Dropped> {
    let top = ui.cursor().top();
    let of = s.sample.as_ref().map(|b| Arc::as_ptr(b) as usize).unwrap_or(0);
    let mut view: View = ui.data(|d| d.get_temp(id)).filter(|v: &View| v.of == of).unwrap_or_else(|| {
        let peak = s.sample.as_ref().map(|b| b.peak()).unwrap_or(1.0);
        View { a: 0.0, b: 1.0, of, tall: if peak > 1e-4 { (1.0 / peak).clamp(1.0, 30.0) } else { 1.0 } }
    });
    let whole = View { a: 0.0, b: 1.0, ..view };
    let n = s.sample.as_ref().map(|b| b.len()).unwrap_or(1).max(1) as f64;
    let least = (48.0 / n).min(1.0);
    let snap_id = id.with("snap");
    let mut snap: bool = ui.data(|d| d.get_temp(snap_id)).unwrap_or(true);
    if s.sample.is_some() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let mid = 0.5 * (view.a + view.b);
            if ui.small_button("–").hint("Zoom out (Ctrl+wheel on the waveform)").clicked() {
                view.zoom(2.0, mid, least);
            }
            if ui.small_button("+").hint("Zoom in (Ctrl+wheel on the waveform)").clicked() {
                view.zoom(0.5, mid, least);
            }
            ui.label(RichText::new(format!("{:.0}×", 1.0 / (view.b - view.a))).small().color(pal::text_dim()));
            if ui.small_button("Whole").hint("Show the whole sample").clicked() {
                view = whole;
            }
            let st = &s.settings;
            let mut show = |a: f64, b: f64| {
                let w = ((b - a) * 1.08).clamp(least, 1.0);
                view.set(0.5 * (a + b) - 0.5 * w, w);
            };
            if ui.small_button("Region").hint("Zoom to the part that plays").clicked() {
                show(st.start, st.end);
            }
            if st.loop_mode != LoopMode::Off && ui.small_button("Loop").hint("Zoom to the loop").clicked() {
                let (a, b) = (in_file(st, st.loop_start), in_file(st, st.loop_end));
                show(a.min(b), a.max(b));
            }
            ui.separator();
            ui.toggle_value(&mut snap, RichText::new("Snap to zero").small()).hint("Start, end and loop points go to where the wave crosses zero, so they don't click (hold Shift to place them freely)");
            let hz = midi_to_hz(st.root, 440.0);
            ui.label(RichText::new(format!("root {}", describe_hz(hz, 440.0, conv))).small().color(pal::target()));
        });
        ui.data_mut(|d| d.insert_temp(snap_id, snap));
    }
    // (the overview goes when there is little height)
    let gap = ui.spacing().item_spacing.y;
    let small = room < 130.0;
    let taken = if s.sample.is_none() { 0.0 } else { ui.cursor().top() - top + if small { 0.0 } else { 16.0 + gap } };
    let (wr, resp) = ui.allocate_exact_size(vec2(ui.available_width(), (room - taken).max(30.0)), Sense::click_and_drag());
    let p = ui.painter_at(wr);
    p.rect_filled(wr, cr(6.0), pal::wave_back());
    let mut dropped = None;
    if let Some(path) = crate::ui::widgets::dropped::<PathBuf>(&resp) {
        dropped = Some(Dropped::File((*path).clone()));
    }
    if let Some(f) = ui.input(|i| if wr.contains(i.pointer.hover_pos().unwrap_or_default()) { i.raw.dropped_files.first().map(|f| f.path().to_path_buf()) } else { None }) {
        dropped = Some(Dropped::File(f));
    }
    if let Some(x) = crate::ui::widgets::dropped::<crate::daw::samples::SampleDrag>(&resp) {
        dropped = Some(Dropped::Sample(x.0));
    }
    if resp.dnd_hover_payload::<PathBuf>().is_some() || resp.dnd_hover_payload::<crate::daw::samples::SampleDrag>().is_some() {
        p.rect_stroke(wr, cr(6.0), Stroke::new(lw(2.0), pal::accent()), egui::StrokeKind::Inside);
    }
    let Some(b) = s.sample.clone().filter(|b| !b.is_empty()) else {
        p.text(wr.center(), egui::Align2::CENTER_CENTER, "Drop a sample here (or on the track)", fid(15.0), pal::text_dim());
        return dropped;
    };
    // the wheel: zoom at the pointer, or along
    if resp.contains_pointer() {
        let (zoom, scroll, at) = ui.input(|i| (i.zoom_delta() as f64, i.smooth_scroll_delta(), i.pointer.hover_pos()));
        if let Some(at) = at {
            let f = view.a + ((at.x - wr.left()) / wr.width()) as f64 * (view.b - view.a);
            if zoom != 1.0 {
                view.zoom(1.0 / zoom, f, least);
            } else if scroll != egui::Vec2::ZERO && view.b - view.a < 1.0 {
                let w = view.b - view.a;
                view.set(view.a - ((scroll.x + scroll.y) / wr.width()) as f64 * w, w);
                ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
            }
        }
    }
    draw_wave(&p, wr.shrink2(vec2(0.0, 10.0)), &b, &view, col);
    let st = &mut s.settings;
    let v = view;
    let xs = |f: f64| wr.left() + (((f - v.a) / (v.b - v.a)) as f32).clamp(-10.0, 10.0) * wr.width();
    let fx = |x: f32| (v.a + ((x - wr.left()) / wr.width()) as f64 * (v.b - v.a)).clamp(0.0, 1.0);
    let shade = pal::trim_shade();
    p.rect_filled(Rect::from_x_y_ranges(wr.left()..=xs(st.start).max(wr.left()), wr.y_range()), 0.0, shade);
    p.rect_filled(Rect::from_x_y_ranges(xs(st.end).min(wr.right())..=wr.right(), wr.y_range()), 0.0, shade);
    let looping = st.loop_mode != LoopMode::Off;
    let (la, lb) = (in_file(st, st.loop_start), in_file(st, st.loop_end));
    if looping {
        let (l, r) = (xs(la.min(lb)), xs(la.max(lb)));
        p.rect_filled(Rect::from_x_y_ranges(l..=r, wr.top()..=wr.top() + 8.0), cr(2.0), pal::target());
        p.rect_filled(Rect::from_x_y_ranges(l..=r, wr.y_range()), 0.0, pal::target().gamma_multiply(0.07));
        if st.loop_fade > 0.0 {
            // where the loop fades: before its end, and after its start if it turns there
            let x = (st.loop_end - st.loop_start) * st.loop_fade;
            let line = |from: f64, to: f32| p.line_segment([pos2(xs(in_file(st, from)), wr.top() + 8.0), pos2(to, wr.bottom())], Stroke::new(lw(1.0), pal::target()));
            line(st.loop_end - x, xs(lb));
            if st.loop_mode == LoopMode::PingPong {
                line(st.loop_start + x, xs(la));
            }
        }
    }
    // fades at the ends of the region
    let (fade_a, fade_b) = (in_file(st, st.fade_in), in_file(st, 1.0 - st.fade_out));
    for (edge, top, on) in [(in_file(st, 0.0), fade_a, st.fade_in > 0.0), (in_file(st, 1.0), fade_b, st.fade_out > 0.0)] {
        if on {
            p.line_segment([pos2(xs(edge), wr.bottom()), pos2(xs(top), wr.top() + 14.0)], Stroke::new(lw(1.5), pal::text()));
        }
    }
    // syllables: numbered parts, banded
    for (i, sy) in st.syllables.iter().enumerate() {
        let r = Rect::from_x_y_ranges(xs(sy.start)..=xs(sy.end), wr.top() + SYLLABLE_Y..=wr.top() + SYLLABLE_Y + 16.0);
        p.rect_filled(r.shrink2(vec2(1.0, 0.0)), cr(3.0), pal::accent().gamma_multiply(if i % 2 == 0 { 0.30 } else { 0.18 }));
        let label = if sy.text.is_empty() { format!("{}", i + 1) } else { format!("{} {}", i + 1, sy.text) };
        let seen = r.intersect(wr);
        p.with_clip_rect(seen).text(seen.left_center() + vec2(4.0, 0.0), egui::Align2::LEFT_CENTER, label, fid(11.0), pal::text());
    }
    // the handles: a line with a tag, inside what it bounds
    let mut handles: Vec<(Handle, f32, Color32, Rect)> = Vec::new();
    let tag = |x: f32, top: f32, right: bool| Rect::from_min_size(pos2(if right { x } else { x - 14.0 }, top), vec2(14.0, 14.0));
    handles.push((Handle::Start, xs(st.start), pal::good(), tag(xs(st.start), wr.bottom() - 14.0, true)));
    handles.push((Handle::End, xs(st.end), pal::error(), tag(xs(st.end), wr.bottom() - 14.0, false)));
    if looping {
        handles.push((Handle::LoopStart, xs(la), pal::target(), tag(xs(la), wr.top(), la <= lb)));
        handles.push((Handle::LoopEnd, xs(lb), pal::target(), tag(xs(lb), wr.top(), la > lb)));
    }
    for (i, sy) in st.syllables.iter().enumerate().skip(1) {
        handles.push((Handle::Syllable(i), xs(sy.start), pal::accent(), Rect::from_min_size(pos2(xs(sy.start) - 4.0, wr.top() + SYLLABLE_Y), vec2(8.0, 16.0))));
    }
    for (h, x, c, r) in &handles {
        let top = if matches!(h, Handle::Syllable(_)) { wr.top() + SYLLABLE_Y - 2.0 } else { wr.top() };
        p.line_segment([pos2(*x, top), pos2(*x, wr.bottom())], Stroke::new(lw(if matches!(h, Handle::Syllable(_)) { 1.5 } else { 2.0 }), *c));
        p.rect_filled(*r, cr(3.0), *c);
        let l = match h {
            Handle::Start => "S",
            Handle::End => "E",
            Handle::LoopStart | Handle::LoopEnd => "L",
            _ => continue,
        };
        p.text(r.center(), egui::Align2::CENTER_CENTER, l, fid(10.0), crate::ui::color::polarity_text(*c));
    }
    for (h, f) in [(Handle::FadeIn, fade_a), (Handle::FadeOut, fade_b)] {
        // a dot under the loop bar, a little inside the region's edge
        let inside = if (h == Handle::FadeIn) != st.reverse { 9.0 } else { -9.0 };
        let c = pos2(xs(f) + inside, wr.top() + 14.0);
        p.circle(c, 4.0, pal::wave_back(), Stroke::new(lw(1.5), pal::text()));
        handles.push((h, c.x, pal::text(), Rect::from_center_size(c, vec2(10.0, 10.0))));
    }
    // where voices are now
    let mut playing = false;
    if let Some(rt) = &s.rt {
        for f in rt.heads() {
            playing = true;
            let x = xs(in_file(st, f as f64));
            p.line_segment([pos2(x, wr.top()), pos2(x, wr.bottom())], Stroke::new(lw(1.0), pal::text()));
        }
    }
    if playing {
        ui.ctx().request_repaint();
    }
    // a tag under the pointer first, then the nearest line; between them, the view moves
    let pick = |o: egui::Pos2| -> Option<Handle> {
        let tagged = handles.iter().rev().find(|h| h.3.expand(3.0).contains(o)).map(|h| h.0);
        let line = || handles.iter().filter(|h| !matches!(h.0, Handle::FadeIn | Handle::FadeOut)).map(|h| (h.0, (h.1 - o.x).abs())).filter(|h| h.1 < 7.0).min_by(|a, b| a.1.total_cmp(&b.1)).map(|h| h.0);
        tagged.or_else(line)
    };
    let drag_id = id.with("drag");
    if resp.drag_started() {
        let middle = ui.input(|i| i.pointer.middle_down());
        let h = ui.input(|i| i.pointer.press_origin()).filter(|_| !middle).and_then(pick).unwrap_or(Handle::Pan);
        ui.data_mut(|d| d.insert_temp(drag_id, h));
    }
    let dragged: Option<Handle> = if resp.dragged() { ui.data(|d| d.get_temp(drag_id)) } else { None };
    if let (Some(h), Some(pp)) = (dragged, resp.interact_pointer_pos()) {
        let f = fx(pp.x);
        let zero = |f: f64| if snap && !super::free(ui) { zero_crossing(&b, f * n) / n } else { f };
        let reg = (st.end - st.start).max(1e-9);
        // how far into what plays (0..1), whichever way it plays
        let inside = |f: f64| if st.reverse { (st.end - f) / reg } else { (f - st.start) / reg };
        match h {
            Handle::Start => st.start = zero(f).clamp(0.0, (st.end - 0.002).max(0.0)),
            Handle::End => st.end = zero(f).clamp((st.start + 0.002).min(1.0), 1.0),
            Handle::LoopStart => st.loop_start = inside(zero(f)).clamp(0.0, (st.loop_end - 0.002).max(0.0)),
            Handle::LoopEnd => st.loop_end = inside(zero(f)).clamp((st.loop_start + 0.002).min(1.0), 1.0),
            Handle::FadeIn => {
                let x = fx(pp.x - if st.reverse { -9.0 } else { 9.0 });
                st.fade_in = inside(x).clamp(0.0, 1.0 - st.fade_out);
            }
            Handle::FadeOut => {
                let x = fx(pp.x - if st.reverse { 9.0 } else { -9.0 });
                st.fade_out = (1.0 - inside(x)).clamp(0.0, 1.0 - st.fade_in);
            }
            Handle::Syllable(i) if i < st.syllables.len() => {
                let (lo, hi) = (st.syllables[i - 1].start + 0.002, st.syllables[i].end - 0.002);
                if lo <= hi {
                    let v = f.clamp(lo, hi);
                    st.syllables[i - 1].end = v;
                    st.syllables[i].start = v;
                }
            }
            Handle::Syllable(_) => {}
            Handle::Pan => {
                let w = view.b - view.a;
                view.set(view.a - (resp.drag_delta().x / wr.width()) as f64 * w, w);
            }
        }
    }
    // double-click adds a syllable marker, right-click on one removes it
    if resp.double_clicked() {
        if let Some(pp) = resp.interact_pointer_pos().filter(|p| pick(*p).is_none()) {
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
    if let Some(hp) = resp.hover_pos() {
        let h = dragged.or_else(|| pick(hp));
        ui.ctx().set_cursor_icon(match h {
            Some(Handle::Pan) => egui::CursorIcon::Grabbing,
            Some(_) => egui::CursorIcon::ResizeHorizontal,
            None => egui::CursorIcon::Default,
        });
        p.text(wr.right_bottom() + vec2(-20.0, -4.0), egui::Align2::RIGHT_BOTTOM, format!("{:.3} s", fx(hp.x) * b.duration_secs()), fmono(10.0), pal::text_dim());
    }
    resp.hint("Drag S / E to set the part that plays, L for the loop, the dots at the top for fades. Ctrl+wheel zooms, the wheel or a drag moves along. Double-click adds a syllable marker (right-click removes it). Drop a file to replace the sample.");
    if !small {
        overview(ui, &b, st, &mut view, col);
    }
    ui.data_mut(|d| d.insert_temp(id, view));
    dropped
}

/// A place in what plays (0..1: region, played direction) as a place in the file (0..1).
fn in_file(st: &SamplerSettings, f: f64) -> f64 {
    if st.reverse { st.end - f * (st.end - st.start) } else { st.start + f * (st.end - st.start) }
}

/// The whole sample, small, with the part in view: click or drag to go there.
fn overview(ui: &mut Ui, b: &crate::audio::AudioBuf, st: &SamplerSettings, view: &mut View, col: Color32) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::click_and_drag());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(3.0), pal::wave_back());
    draw_wave(&p, r, b, &View { a: 0.0, b: 1.0, ..*view }, col.gamma_multiply(0.6));
    let x = |f: f64| r.left() + f as f32 * r.width();
    for (a, b) in [(0.0, st.start), (st.end, 1.0)] {
        p.rect_filled(Rect::from_x_y_ranges(x(a)..=x(b), r.y_range()), 0.0, pal::trim_shade());
    }
    let w = view.b - view.a;
    let shown = Rect::from_x_y_ranges(x(view.a)..=x(view.b).max(x(view.a) + 3.0), r.y_range());
    if w < 1.0 {
        p.rect_filled(shown, cr(2.0), pal::accent().gamma_multiply(0.25));
        p.rect_stroke(shown, cr(2.0), Stroke::new(lw(1.0), pal::accent()), egui::StrokeKind::Inside);
    }
    if let Some(pp) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked()) {
        view.set(((pp.x - r.left()) / r.width()) as f64 - 0.5 * w, w);
    }
    resp.hint("The whole sample: click or drag to move what the waveform shows");
}

/// The part of the first channel in view: peaks for each pixel, or the wave itself close up.
fn draw_wave(p: &egui::Painter, r: Rect, b: &crate::audio::AudioBuf, v: &View, col: Color32) {
    if b.is_empty() {
        return;
    }
    let ch = &b.channels[0];
    let n = ch.len();
    let mid = r.center().y;
    let h = r.height() * 0.48 * v.tall;
    p.line_segment([pos2(r.left(), mid), pos2(r.right(), mid)], Stroke::new(lw(1.0), pal::dk(40, 42, 54)));
    let w = r.width().max(1.0) as usize;
    let (from, per) = (v.a * n as f64, (v.b - v.a) * n as f64 / w as f64);
    if per < 2.0 {
        let last = ((from + per * w as f64).ceil() as usize + 1).min(n);
        let at = |i: usize| pos2(r.left() + ((i as f64 - from) / per) as f32, mid - (ch[i] * h).clamp(-r.height() * 0.5, r.height() * 0.5));
        let pts: Vec<egui::Pos2> = (from as usize..last).map(at).collect();
        if per < 0.15 {
            pts.iter().for_each(|q| {
                p.circle_filled(*q, 2.0, col);
            });
        }
        p.add(egui::Shape::line(pts, Stroke::new(lw(1.5), col)));
        return;
    }
    for x in 0..w {
        let a = (from + x as f64 * per) as usize;
        let e = ((from + (x + 1) as f64 * per) as usize).min(n);
        if a >= e {
            continue;
        }
        let stride = ((e - a) / 64).max(1);
        let (mut lo, mut hi) = (0.0f32, 0.0f32);
        for s in ch[a..e].iter().step_by(stride) {
            lo = lo.min(*s);
            hi = hi.max(*s);
        }
        let xx = r.left() + x as f32;
        p.line_segment([pos2(xx, mid - (hi * h).min(r.height() * 0.5)), pos2(xx, mid - (lo * h).max(-r.height() * 0.5))], Stroke::new(lw(1.0), col));
    }
}

// ------------------------------------------------------------------ sound

fn pct(v: f64) -> String {
    format!("{:.0}%", v * 100.0)
}

/// A combo box over values with a name (and maybe a hint) each.
fn choice<T: Copy + PartialEq>(ui: &mut Ui, id: &str, w: f32, v: &mut T, all: &[T], label: impl Fn(T) -> &'static str, hint: impl Fn(T) -> &'static str) {
    egui::ComboBox::from_id_salt(ui.scope_id().with(id)).width(w).truncate().selected_text(label(*v)).show_ui(ui, |ui| {
        for x in all {
            let r = ui.selectable_value(v, *x, label(*x));
            if !hint(*x).is_empty() {
                r.hint(hint(*x));
            }
        }
    });
}

fn sample_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "SAMPLE", |ui| {
        ui.horizontal(|ui| {
            let (a, b) = (1.0 - st.fade_out, 1.0 - st.fade_in);
            knob(ui, &mut st.fade_in, 0.0, a.max(1e-6), 0.0, false, "Fade in", pct).hint("A fade at the start of the sample, as a share of what plays (the dots on the waveform)");
            knob(ui, &mut st.fade_out, 0.0, b.max(1e-6), 0.0, false, "Fade out", pct).hint("A fade at the end of the sample");
            knob(ui, &mut st.vel_sens, 0.0, 1.0, 0.6, false, "Velocity", pct).hint("How much softer notes are quieter");
            knob(ui, &mut st.declick_ms, 0.0, 20.0, 2.0, false, "Declick", |v| format!("{v:.1}ms")).hint("A short fade where notes start and are cut off");
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Channels").small().color(pal::text_dim()));
            choice(ui, "chan", 110.0, &mut st.channels, &Channels::ALL, Channels::label, |c| if c == Channels::Sides { "What differs between left and right: often takes the voice out of a song" } else { "" });
        });
        ui.label(RichText::new("Right-click a knob to type its value; many can also be automated or modulated").small().color(pal::text_dim()));
    });
}

fn follow_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "FILTER FOLLOWS", |ui| {
        ui.horizontal(|ui| {
            knob(ui, &mut st.filter.keytrack, 0.0, 1.0, 0.0, false, "Keys", pct).hint("The cutoff follows the keys: 100% = as far as the pitch, from middle C");
            knob(ui, &mut st.filter.vel_oct, 0.0, 6.0, 0.0, false, "Velocity", |v| format!("{v:.1}oct")).hint("Softer notes are darker, by up to this many octaves");
            ui.toggle_value(&mut st.filter.steep, "Steep").hint("The filter cuts 24 dB per octave instead of 12");
        });
    });
}

fn chance_module(ui: &mut Ui, st: &mut SamplerSettings) {
    let c = &mut st.chance;
    module(ui, "RANDOM", |ui| {
        ui.horizontal(|ui| {
            knob(ui, &mut c.pitch_cents, 0.0, 100.0, 0.0, false, "Pitch", |v| format!("±{v:.0}c"));
            knob(ui, &mut c.volume_db, 0.0, 24.0, 0.0, false, "Volume", |v| format!("-{v:.1}dB"));
            knob(ui, &mut c.pan, 0.0, 1.0, 0.0, false, "Pan", |v| format!("±{:.0}", v * 100.0));
        });
        ui.horizontal(|ui| {
            knob(ui, &mut c.start_ms, 0.0, 100.0, 0.0, false, "Start", |v| format!("{v:.0}ms")).hint("Notes begin up to this much later into the sample (the picture doesn't follow this)");
        });
        ui.label(RichText::new("Each note a little different; renders of the song always come out the same.").small().color(pal::text_dim()));
    });
}

// ------------------------------------------------------------------ pitch and stretch

fn root_module(ui: &mut Ui, s: &mut Sampler, conv: OctaveConvention, sid: u64, df: &mut Deferred) {
    let detected = s.detected_hz;
    let st = &mut s.settings;
    module(ui, "ROOT AND RENDERING", |ui| {
        if ui.button("Detect root").hint("Detect the pitch of the region and use it as the root").clicked() {
            df.detect = true;
        }
        ui.label(RichText::new(format!("root {}", describe_hz(midi_to_hz(st.root, 440.0), 440.0, conv))).color(pal::target()));
        if let Some(h) = detected {
            ui.label(RichText::new(format!("found {}", describe_hz(h, 440.0, conv))).small().color(pal::contour()));
        }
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
        if st.pitch.algo != PitchAlgo::Resample && st.live().is_none() {
            let mut u = (st.unrendered == Unrendered::Resample) as usize;
            ui.label(RichText::new("Keys render in the background; until then they").small().color(pal::text_dim()));
            if combo(ui, &format!("sunr{sid}"), &mut u, &["Stay silent", "Preview with resampling"]) {
                st.unrendered = if u == 1 { Unrendered::Resample } else { Unrendered::Silent };
            }
            if st.unrendered == Unrendered::Resample {
                crate::ui::tune::interp_ui(ui, &mut st.interp, &format!("sinterp{sid}"));
            }
        }
    });
}

type Engines<T> = &'static [(&'static str, &'static [(T, &'static str, &'static str)])];

/// The pitch engines, by what they are for.
const PITCH: Engines<PitchAlgo> = &[
    ("GENERAL", &[
        (PitchAlgo::Resample, "Resample", "Classic varispeed: pitch and length change together. Plays instantly"),
        (PitchAlgo::RubberBand, "Rubber Band", "Studio quality on nearly everything"),
        (PitchAlgo::Signalsmith, "Signalsmith", "Smooth, for small shifts; can keep or move the formants. Renders several times faster than Rubber Band"),
        (PitchAlgo::Bungee, "Bungee", "Clear and the quickest to render"),
        (PitchAlgo::StretchResample, "Stretch + resample", "Any of the stretch engines, then varispeed back to length"),
        (PitchAlgo::Spectral, "Spectral", "A phase vocoder with formant control"),
        (PitchAlgo::Harmonic, "Harmonic shift", "Pitched sounds: sharp harmonics"),
        (PitchAlgo::ZeroPadded, "Zero-padded vocoder", "Smooth, noise left alone"),
    ]),
    ("LIVE VOICE", &[
        (PitchAlgo::LiveGrains, "Live: grains", "Plays every key at once, nothing to render. Slides, glide and vibrato change the pitch only; the words keep their speed"),
        (PitchAlgo::LiveFilter, "Live: source + filter", "Plays every key at once. The voice's buzz at a new pitch through the same throat: smooth far away, a little synthetic"),
    ]),
    ("VOICE", &[
        (PitchAlgo::VoiceClear, "Keep consonants", "Rubber Band on what has a pitch; s, t and breath stay as they were, so words are clear"),
        (PitchAlgo::VoiceWorld, "WORLD vocoder", "Pitch, throat and breath taken apart: natural formants even far away, with breath control"),
        (PitchAlgo::VoiceHarmonics, "Harmonics + breath", "The voice made anew from harmonics and noise: clean and steady"),
        (PitchAlgo::VoiceFilter, "Source + filter", "The voice's buzz moved through the same throat: warm, a little talkbox"),
        (PitchAlgo::Psola, "PSOLA", "Grains at the voice's own pitch, keeps formants"),
    ]),
    ("CHARACTER", &[(PitchAlgo::FrequencyShift, "Frequency shift", "Inharmonic, metallic")]),
];

/// The stretch engines, by what they are for.
const STRETCH: Engines<StretchAlgo> = &[
    ("GENERAL", &[
        (StretchAlgo::RubberBand, "Rubber Band", "Studio quality on nearly everything"),
        (StretchAlgo::Signalsmith, "Signalsmith", "Smooth between three quarters and one and a half times the length; grows metallic on long stretches"),
        (StretchAlgo::Bungee, "Bungee", "Quick to render, steady on long stretches too"),
        (StretchAlgo::MultiRes, "Multi-resolution vocoder", "Full mixes: tight highs, solid lows"),
        (StretchAlgo::PhaseLocked, "Phase vocoder", "Smooth, phase-locked"),
        (StretchAlgo::PvTransient, "Phase vocoder + transients", "Smooth, with punchier hits"),
        (StretchAlgo::PhaseVocoder, "Phase vocoder, classic", "Watery on long stretches"),
    ]),
    ("VOICE", &[
        (StretchAlgo::VoiceSpeech, "Keep consonants short", "The vowels take the change, like a person speaking slowly"),
        (StretchAlgo::VoiceWorld, "WORLD vocoder", "Smooth at any length, no grain"),
        (StretchAlgo::VoiceGrains, "Pitch grains", "One grain per wave, following the voice"),
        (StretchAlgo::Wsola, "WSOLA", "Quick and natural on speech"),
    ]),
    ("DRUMS", &[
        (StretchAlgo::HitsTone, "Hits + tone", "Hits stay sharp while the tone between them stretches"),
        (StretchAlgo::Slices, "Slices", "Cut at the hits: each keeps its own speed"),
    ]),
    ("CHARACTER", &[
        (StretchAlgo::Cyclic, "Cyclic", "The stutter of early hardware samplers"),
        (StretchAlgo::Granular, "Granular", "A cloud of random grains"),
        (StretchAlgo::Ola, "Grains, plain", "Robotic"),
        (StretchAlgo::PaulStretch, "PaulStretch", "Ambient pads from anything"),
        (StretchAlgo::Psola, "TD-PSOLA", "Grains of one size: robotic, and the pitch bends on long stretches. Pitch grains keeps it"),
        (StretchAlgo::Resample, "Tape", "Pitch changes with length"),
    ]),
];

/// An engine menu under headings; hints say what each is good for.
fn engine_menu<T: Copy + PartialEq>(ui: &mut Ui, id: &str, v: &mut T, list: Engines<T>) {
    let cur = list.iter().flat_map(|g| g.1).find(|e| e.0 == *v);
    let w = ui.available_width() - 8.0;
    let r = egui::ComboBox::from_id_salt(ui.scope_id().with(id)).width(w).height(420.0).truncate().selected_text(RichText::new(cur.map(|e| e.1).unwrap_or("?")).strong()).show_ui(ui, |ui| {
        for (group, engines) in list {
            ui.label(RichText::new(*group).small().strong().color(pal::accent()));
            for (e, name, help) in *engines {
                ui.selectable_value(v, *e, *name).hint(*help);
            }
        }
    });
    if let Some(e) = cur {
        r.response.hint(e.2);
    }
}

fn cleanup_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "CLEAN-UP", |ui| {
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
}

// ------------------------------------------------------------------ envelopes

fn ms_fmt(v: f64) -> String {
    if v < 0.15 {
        "0".into()
    } else if v < 1000.0 {
        format!("{v:.0}ms")
    } else {
        format!("{:.2}s", v / 1000.0)
    }
}

/// An envelope's times (ms) and sustain level, as its graph changes them.
struct Shape<'a> {
    attack: &'a mut f64,
    hold: Option<&'a mut f64>,
    decay: &'a mut f64,
    sustain: &'a mut f64,
    release: &'a mut f64,
    /// The longest times it can be dragged to: attack, hold, decay, release.
    max: [f64; 4],
}

/// Draggable envelope: the attack peak and the end of the hold sideways, the decay / sustain
/// point anywhere, the release end sideways.
fn env_graph(ui: &mut Ui, e: Shape, h: f32) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click_and_drag());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    let seg = r.width() / if e.hold.is_some() { 5.0 } else { 4.0 };
    let tx = |ms: f64, max: f64| ((ms.max(0.0) / max).sqrt().min(1.0) as f32) * seg;
    let x0 = r.left() + 5.0;
    let xa = x0 + tx(*e.attack, e.max[0]);
    let xh = xa + e.hold.as_ref().map(|h| tx(**h, e.max[1])).unwrap_or(0.0);
    let xd = xh + tx(*e.decay, e.max[2]);
    let xs = xd + seg * 0.7;
    let xr = xs + tx(*e.release, e.max[3]);
    let (top, bottom) = (r.top() + 7.0, r.bottom() - 5.0);
    let ys = bottom - (bottom - top) * (*e.sustain).clamp(0.0, 1.0) as f32;
    let pts = [pos2(x0, bottom), pos2(xa, top), pos2(xh, top), pos2(xd, ys), pos2(xs, ys), pos2(xr, bottom)];
    // filled area as vertical strips (shape isn't convex)
    for w in pts.windows(2).filter(|w| w[1].x > w[0].x) {
        p.add(egui::Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, bottom), pos2(w[0].x, bottom)], pal::graph_fill(), Stroke::NONE));
    }
    p.add(egui::Shape::line(pts.to_vec(), Stroke::new(lw(2.0), pal::accent())));
    let mut grips = vec![(1usize, pts[1])];
    if e.hold.is_some() {
        grips.push((2, pts[2]));
    }
    grips.extend([(3, pts[3]), (5, pts[5])]);
    for (_, q) in &grips {
        p.circle_filled(*q, 4.0, pal::handle());
    }
    let id = resp.id.with("grip");
    if resp.drag_started() {
        if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
            // (points on top of each other: the last one, which can always be pulled out)
            let best = grips.iter().rev().min_by(|a, b| a.1.distance(o).total_cmp(&b.1.distance(o))).map(|c| c.0).unwrap_or(1);
            ui.data_mut(|d| d.insert_temp(id, best));
        }
    }
    if let Some(pp) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
        let which: usize = ui.data(|d| d.get_temp(id)).unwrap_or(1);
        let inv = |dx: f32, max: f64| ((dx.max(0.0) / seg).min(1.0) as f64).powi(2) * max;
        match which {
            1 => *e.attack = inv(pp.x - x0, e.max[0]),
            2 => {
                if let Some(h) = e.hold {
                    *h = inv(pp.x - xa, e.max[1]);
                }
            }
            3 => {
                *e.decay = inv(pp.x - xh, e.max[2]);
                *e.sustain = (((bottom - pp.y) / (bottom - top)) as f64).clamp(0.0, 1.0);
            }
            _ => *e.release = inv(pp.x - xs, e.max[3]).max(1.0),
        }
    }
    resp.hint("Drag the points: attack, hold, decay / sustain, release");
}

/// A time knob whose lowest place is 0.
fn time_knob(ui: &mut Ui, v: &mut f64, max: f64, default: f64, label: &str) -> egui::Response {
    let r = knob(ui, v, 0.1, max, default.max(0.1), true, label, ms_fmt);
    if *v <= 0.11 {
        *v = 0.0;
    }
    r
}

fn volume_graph(ui: &mut Ui, st: &mut SamplerSettings, h: f32) {
    let e = Shape { attack: &mut st.attack_ms, hold: Some(&mut st.hold_ms), decay: &mut st.decay_ms, sustain: &mut st.sustain, release: &mut st.release_ms, max: [5000.0, 5000.0, 10000.0, 10000.0] };
    env_graph(ui, e, h);
}

fn volume_knobs(ui: &mut Ui, st: &mut SamplerSettings) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let r = time_knob(ui, &mut st.attack_ms, 5000.0, 0.0, "Attack");
        automatable(ui, &r, SParam::Attack);
        time_knob(ui, &mut st.hold_ms, 5000.0, 0.0, "Hold").hint("Stays at full level this long before the decay");
        let r = time_knob(ui, &mut st.decay_ms, 10000.0, 0.0, "Decay");
        automatable(ui, &r, SParam::Decay);
        let r = knob(ui, &mut st.sustain, 0.0, 1.0, 1.0, false, "Sustain", pct);
        automatable(ui, &r, SParam::Sustain);
        let r = knob(ui, &mut st.release_ms, 1.0, 10000.0, 40.0, true, "Release", ms_fmt);
        automatable(ui, &r, SParam::Release);
    });
}

fn mod_env_module(ui: &mut Ui, e: &mut ModEnv, p: SParam) {
    let pitch = p == SParam::PitchEnv;
    module(ui, if pitch { "PITCH ENVELOPE" } else { "FILTER ENVELOPE" }, |ui| {
        ui.horizontal(|ui| {
            ui.toggle_value(&mut e.on, "On").hint(if pitch { "Drops, scoops and rises at the start of each note" } else { "Opens (or closes) the filter over each note. The filter must be on" });
            if pitch {
                for (name, amount, decay) in [("Drop", 24.0, 90.0), ("Scoop", -4.0, 120.0), ("Laser", 48.0, 250.0)] {
                    if ui.small_button(name).clicked() {
                        *e = ModEnv { on: true, amount, decay_ms: decay, ..Default::default() };
                    }
                }
            }
        });
        ui.add_enabled_ui(e.on, |ui| {
            env_graph(ui, Shape { attack: &mut e.attack_ms, hold: None, decay: &mut e.decay_ms, sustain: &mut e.sustain, release: &mut e.release_ms, max: [2000.0, 0.0, 5000.0, 5000.0] }, 56.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let r = if pitch {
                    knob(ui, &mut e.amount, -48.0, 48.0, 12.0, false, "Amount", |v| format!("{v:+.1}st"))
                } else {
                    knob(ui, &mut e.amount, -8.0, 8.0, 3.0, false, "Amount", |v| format!("{v:+.1}oct"))
                };
                automatable(ui, &r, p);
                time_knob(ui, &mut e.attack_ms, 2000.0, 0.0, "Attack");
                time_knob(ui, &mut e.decay_ms, 5000.0, 120.0, "Decay");
                knob(ui, &mut e.sustain, 0.0, 1.0, 0.0, false, "Sustain", pct);
                time_knob(ui, &mut e.release_ms, 5000.0, 80.0, "Release");
            });
        });
    });
}

// ------------------------------------------------------------------ voices

fn glide_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "GLIDE & VOICES", |ui| {
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!st.mono, |ui| {
                let mut vo = st.max_voices as f64;
                if knob(ui, &mut vo, 1.0, 64.0, 32.0, false, "Notes", |v| format!("{}", v.round() as i32)).hint("The most notes at once: the oldest is cut").changed() {
                    st.max_voices = vo.round() as usize;
                }
            });
            ui.add_enabled_ui(st.glide_mode != GlideMode::Off, |ui| {
                ui.vertical(|ui| {
                    for s in GlideShape::ALL {
                        ui.radio_value(&mut st.glide_shape, s, s.label()).hint(s.hint());
                    }
                });
            });
        });
        ui.label(RichText::new("Glide works with every pitch engine. For one drawn by hand, use slide notes in the piano roll.").small().color(pal::text_dim()));
    });
}

fn unison_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "UNISON", |ui| {
        let mut n = st.unison.count() as f64;
        ui.horizontal(|ui| {
            if knob(ui, &mut n, 1.0, MAX_UNISON as f64, 1.0, false, "Copies", |v| if v < 1.5 { "Off".into() } else { format!("{}", v.round() as i32) }).hint("Copies of each note, out of tune and spread wide").changed() {
                st.unison.voices = n.round() as usize;
            }
            ui.add_enabled_ui(st.unison.count() > 1, |ui| {
                let r = knob(ui, &mut st.unison.detune_cents, 0.0, 200.0, 20.0, false, "Detune", |v| format!("{v:.0}c")).hint("Between the lowest and the highest copy");
                automatable(ui, &r, SParam::Detune);
                knob(ui, &mut st.unison.width, 0.0, 1.0, 0.7, false, "Width", pct);
            });
        });
    });
}

/// Modulator speeds that stay in tune, or don't.
fn times(ui: &mut Ui, v: &mut f64, default: f64, name: &str) -> egui::Response {
    knob(ui, v, 0.0, 16.0, default, false, name, |v| format!("×{v:.2}"))
}

fn warp_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "NOTE WARP  (each note by itself)", |ui| {
        use crate::daw::voicing::{ModWave, WaveShape};
        let w = &mut st.warp;
        ui.horizontal(|ui| {
            let sync = matches!(w.wave, WaveShape::Sync | WaveShape::Reverse);
            let text = |v: f64| if sync && v > 0.0 { format!("×{:.2}", crate::daw::voicing::MOST_SYNC.powf(v)) } else { pct(v) };
            let r = knob(ui, &mut w.wave_amount, 0.0, 1.0, 0.0, false, "Amount", text).hint("How far each wave of the note is changed; for sync, how fast the sample runs, times the note. Automate it or give it an LFO to sweep. Clearest on steady, pitched sounds");
            automatable(ui, &r, SParam::WaveAmount);
            ui.add_enabled_ui(w.wave.jumps(), |ui| {
                knob(ui, &mut w.wave_soft, 0.0, 1.0, 0.0, false, "Soft", pct).hint("Rounds the jump where a wave starts again (Sync) or steps (Stairs)");
            });
            knob(ui, &mut w.wave_decay_ms, 0.0, 3000.0, 0.0, false, "Falls in", |v| if v < 1.0 { "Stays".into() } else { format!("{v:.0}ms") }).hint("The amount falls away over each note: a sweep of its own");
            choice(ui, "waveshape", 96.0, &mut w.wave, &WaveShape::ALL, WaveShape::label, WaveShape::hint);
        });
        ui.horizontal(|ui| {
            let r = knob(ui, &mut w.fm, 0.0, crate::daw::voicing::MOST_FM, 0.0, false, "FM", |v| SParam::FmAmount.text(v)).hint("Frequency modulation by a wave that follows the note: from a shimmer to bells and growls");
            automatable(ui, &r, SParam::FmAmount);
            times(ui, &mut w.fm_ratio, 1.0, "Speed").hint("The modulator's pitch, times the note's. Whole numbers stay in tune");
            knob(ui, &mut w.fm_decay_ms, 0.0, 3000.0, 0.0, false, "Falls in", |v| if v < 1.0 { "Stays".into() } else { format!("{v:.0}ms") }).hint("The modulation fades away over each note, for plucks and bells");
            choice(ui, "fmwave", 64.0, &mut w.fm_wave, &ModWave::ALL, ModWave::label, |_| "");
        });
        ui.horizontal(|ui| {
            let r = knob(ui, &mut w.ring, 0.0, 1.0, 0.0, false, "Ring", pct).hint("Ring modulation by a wave that follows the note");
            automatable(ui, &r, SParam::RingAmount);
            times(ui, &mut w.ring_ratio, 1.5, "Speed").hint("The wave's pitch, times the note's");
            choice(ui, "ringwave", 64.0, &mut w.ring_wave, &ModWave::ALL, ModWave::label, |_| "");
        });
        ui.horizontal(|ui| {
            let r = knob(ui, &mut w.drive, 0.0, 1.0, 0.0, false, "Distort", pct).hint("Distortion of each note before a chord comes together, so chords stay clear");
            automatable(ui, &r, SParam::WarpDrive);
            choice(ui, "warpshape", 64.0, &mut w.shape, &crate::daw::voicing::WarpShape::ALL, crate::daw::voicing::WarpShape::label, crate::daw::voicing::WarpShape::hint);
        });
    });
}

fn osc_module(ui: &mut Ui, st: &mut SamplerSettings) {
    module(ui, "OSCILLATOR", |ui| {
        ui.horizontal(|ui| {
            ui.toggle_value(&mut st.osc.on, "On").hint("A held note starts the sample again once per wave of its pitch, hundreds of times a second: the repeats are the tone you hear. Slides, glide and vibrato change it. The piano roll's Oscillator tool writes the same as notes");
            ui.add_enabled_ui(st.osc.on, |ui| {
                let mut o = st.osc.octave as f64;
                if knob(ui, &mut o, -6.0, 6.0, 0.0, false, "Octave", |v| format!("{:+}", v.round() as i32)).hint("How far the repeats are from the note. A few octaves down they are a rattle").changed() {
                    st.osc.octave = o.round() as i32;
                }
                knob(ui, &mut st.osc.length, 0.01, 1.0, 1.0, false, "Pulse", pct).hint("How much of each wave sounds: short ones are thin and buzz");
                let mut same = !st.keytrack;
                if ui.toggle_value(&mut same, "Same on all keys").hint("Every key plays the sample at one pitch, and only the repeats follow the notes (the same as turning off Keys)").changed() {
                    st.keytrack = !same;
                }
            });
        });
    });
}

fn syllable_module(ui: &mut Ui, s: &mut Sampler, sid: u64) {
    let sample = s.sample.clone();
    let st = &mut s.settings;
    module(ui, "SYLLABLES  (notes pick one)", |ui| {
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

/// (`auto`: its knobs can be automated, which a clip's can't.)
pub(super) fn vibrato_module(ui: &mut Ui, v: &mut voicemod::Vibrato, sid: u64, auto: bool) {
    use voicemod::{Shape, SYNC_DIVISIONS};
    module(ui, "VIBRATO  (turntable wobble)", |ui| {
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
                if auto {
                    automatable(ui, &r, SParam::VibratoDepth);
                }
                if v.sync_beats <= 0.0 {
                    let r = knob(ui, &mut v.rate_hz, 0.1, 20.0, 5.5, true, "Rate", |x| format!("{x:.1}Hz"));
                    if auto {
                    automatable(ui, &r, SParam::VibratoRate);
                }
                }
                knob(ui, &mut v.phase, 0.0, 1.0, 0.0, false, "Phase", |x| format!("{:.0}°", x * 360.0));
                knob(ui, &mut v.delay_ms, 0.0, 2000.0, 0.0, false, "Delay", |x| format!("{x:.0}ms"));
            });
        });
    });
}

/// (`what` it runs over: a note or a clip.)
pub(super) fn scratch_module(ui: &mut Ui, sc: &mut voicemod::Scratch, sid: u64, what: &str) {
    use voicemod::{Edge, TimeMode, SCRATCH_MAX_RATE};
    module(ui, &format!("SCRATCH  (speed over the {what})"), |ui| {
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
        ui.label(RichText::new(format!("Speed (1 = normal, below 0 = backwards) over {}. The video scrubs along.", match sc.time { TimeMode::Note => format!("the {what}"), TimeMode::Seconds => "seconds".into(), TimeMode::Beats => "beats".into() })).small().color(pal::text_dim()));
    });
}

/// Keyboard strip from the first to the last key of `range` (both white): root highlighted, rendered keys marked, click/drag to audition, right-click
/// (or drag) to set the root.
fn key_strip(ui: &mut Ui, st: &mut SamplerSettings, cached: &[u8], held: &[u8], conv: OctaveConvention, h: f32, range: (i32, i32)) -> Option<u8> {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click_and_drag());
    let p = ui.painter_at(r);
    let (lo, hi) = range;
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
                p.text(pos2(kr.center().x, kr.bottom() - 12.0), egui::Align2::CENTER_CENTER, conv.midi_to_name(k), fid(if ww > 24.0 { 11.0 } else { 9.0 }), pal::key_text());
            }
            if let Some(pp) = ptr {
                if kr.contains(pp) {
                    hit = Some(k as u8);
                }
            }
        }
    }
    let resp = resp.hint("Click or drag to audition the whole rack. Right-click a key to make it the root. Coloured key = root, dot = key rendered.");
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.secondary_down()) {
        if let Some(k) = hit.filter(|k| *k as i32 != root) {
            st.root = k as f64 + (st.root - st.root.round());
        }
        return None;
    }
    if resp.is_pointer_button_down_on() { hit } else { None }
}

fn apply_deferred(app: &mut App, ui: &mut Ui, tid: u64, sid: u64, df: Deferred) {
    let conv = app.convention;
    if let Some(Dropped::Sample(id)) = df.load {
        app.daw.sample_to_sampler(id, tid, Some(sid), df.sub);
    }
    if let Some(Dropped::File(p)) = df.load {
        match crate::audio::load_file_heard(&p, crate::video::hear::of(&p)) {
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
    if df.to_bin {
        if let Some(s) = app.daw.sample_from_sampler(tid, sid, df.sub, "").and_then(|id| app.daw.project.sample(id)) {
            app.daw.status = Some(format!("{} is in the project bin", s.name));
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
    let mouse_keys: Vec<(u64, u8, f64)> = app.daw.held_live.iter().filter(|h| h.0 == tid).copied().collect();
    if let Some(k) = df.audition {
        if !kb_held {
            for (t, _, old) in mouse_keys.iter().filter(|h| h.1 != k) {
                app.daw.live_pitch(*t, *old, false);
            }
            app.daw.held_live.retain(|h| h.0 != tid || h.1 == k);
        }
        if !app.daw.held_live.iter().any(|h| (h.0, h.1) == (tid, k)) {
            app.daw.live_note(tid, k, true);
            app.daw.held_live.push((tid, k, k as f64));
        }
    } else if !down && !kb_held && !mouse_keys.is_empty() {
        for (t, _, p) in mouse_keys {
            app.daw.live_pitch(t, p, false);
        }
        app.daw.held_live.retain(|h| h.0 != tid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    struct Bench {
        ctx: egui::Context,
        s: Sampler,
        t: f64,
        size: egui::Vec2,
        mods: Modifiers,
        labels: Vec<(String, Rect)>,
        /// The widest anything was drawn.
        right: f32,
        phone: bool,
        /// The key being played.
        plays: Option<u8>,
    }

    impl Bench {
        fn new(size: egui::Vec2) -> Self {
            Self::on(size, false)
        }
        fn on(size: egui::Vec2, phone: bool) -> Self {
            // a 100 Hz wave, 2 s
            let x: Vec<f32> = (0..88200).map(|i| (i as f32 * std::f32::consts::TAU * 100.0 / 44100.0).sin() * 0.8).collect();
            let s = Sampler { sample: Some(Arc::new(crate::audio::AudioBuf { channels: vec![x], sample_rate: 44100 })), sample_name: "wave".into(), ..Default::default() };
            let mut b = Bench { ctx: egui::Context::default(), s, t: 0.0, size, mods: Default::default(), labels: Vec::new(), right: 0.0, phone, plays: None };
            b.frame(vec![]);
            b.frame(vec![]);
            b
        }
        fn frame(&mut self, events: Vec<Event>) {
            self.t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, self.size)), time: Some(self.t), events, ..Default::default() };
            let s = &mut self.s;
            let (phone, mut df) = (self.phone, Deferred::default());
            let out = self.ctx.clone().run_ui(input, |ui| {
                df = Deferred::default();
                body(ui, s, pal::accent(), OctaveConvention::FlStudio, 1, &[], &mut df, phone);
            });
            self.plays = df.audition;
            self.labels.clear();
            self.right = 0.0;
            for cs in &out.shapes {
                if let egui::Shape::Text(ts) = &cs.shape {
                    let r = ts.visual_bounding_rect();
                    self.labels.push((ts.galley.text().to_string(), r));
                    if cs.clip_rect.intersects(r) {
                        self.right = self.right.max(r.right());
                    }
                }
            }
        }
        fn find(&self, s: &str) -> egui::Pos2 {
            self.labels.iter().find(|l| l.0 == s).unwrap_or_else(|| panic!("no '{s}' in {:?}", self.labels.iter().map(|l| (&l.0, l.1.left() as i32, l.1.center().y as i32)).collect::<Vec<_>>())).1.center()
        }
        fn button(&mut self, p: egui::Pos2, pressed: bool) {
            self.frame(vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: self.mods }]);
        }
        fn click(&mut self, p: egui::Pos2) {
            self.frame(vec![Event::PointerMoved(p)]);
            self.button(p, true);
            self.button(p, false);
            self.frame(vec![]);
            self.t += 1.0;
        }
        fn drag(&mut self, a: egui::Pos2, b: egui::Pos2) {
            self.frame(vec![Event::PointerMoved(a)]);
            self.button(a, true);
            for i in 1..=8 {
                self.frame(vec![Event::PointerMoved(a + (b - a) * (i as f32 / 8.0))]);
            }
            self.button(b, false);
            self.frame(vec![]);
            self.t += 1.0;
        }
        fn wheel(&mut self, p: egui::Pos2, y: f32, ctrl: bool) {
            let m = Modifiers { ctrl, command: ctrl, ..Default::default() };
            self.frame(vec![Event::PointerMoved(p), Event::ModifiersChanged(m)]);
            self.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, y), phase: egui::TouchPhase::Move, modifiers: m, source: egui::MouseWheelSource::Wheel }]);
            for _ in 0..20 {
                self.frame(vec![]);
            }
            self.frame(vec![Event::ModifiersChanged(Default::default())]);
        }
        fn view(&self) -> View {
            self.ctx.data(|d| d.get_temp(egui::Id::NULL.with(("sampler_wave", 1u64, 0usize)))).unwrap()
        }
    }

    /// On a phone the keys are wide enough for a finger and in view in any size, around the
    /// root, with the other octaves a tap away.
    #[test]
    fn keys_for_fingers() {
        for size in [vec2(412.0, 700.0), vec2(360.0, 480.0), vec2(502.0, 500.0), vec2(860.0, 300.0)] {
            let mut b = Bench::on(size, true);
            b.s.settings.root = 62.0;
            b.frame(vec![]);
            b.frame(vec![]);
            let c5 = |b: &Bench, n: &str| b.labels.iter().filter(|l| l.0 == n).map(|l| l.1.center()).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
            let at = c5(&b, "C5");
            assert!(at.y < size.y && at.y > size.y - 40.0, "{size:?}: {at:?}");
            let mut press = |p: egui::Pos2| {
                b.frame(vec![Event::PointerMoved(p)]);
                b.button(p, true);
                let k = b.plays;
                b.button(p, false);
                b.frame(vec![]);
                k
            };
            // the white keys next to it are a finger's width away, the black one is above
            assert_eq!(press(at), Some(60), "{size:?}");
            assert_eq!(press(at + vec2(FINGER_W, 0.0)), Some(62), "{size:?}");
            assert_eq!(press(at + vec2(FINGER_W * 0.5, -40.0)), Some(61), "{size:?}");
            // up an octave and two down
            let (down, up) = (b.find("Oct\n-"), b.find("Oct\n+"));
            assert!(up.x < size.x && down.x > 0.0);
            b.click(up);
            assert!(b.labels.iter().any(|l| l.0 == "C6"));
            b.click(down);
            b.click(down);
            b.frame(vec![]);
            let at = c5(&b, "C4");
            b.button(at, true);
            assert_eq!(b.plays, Some(48), "{size:?}");
            b.button(at, false);
            // a root out of sight brings its octave, and the ends of the keyboard are safe
            for root in [100.0, 127.0, 0.0] {
                b.s.settings.root = root;
                b.frame(vec![]);
                b.frame(vec![]);
                let (low, _): (i32, i32) = b.ctx.data(|d| d.get_temp(finger_id(1))).unwrap();
                assert!(low >= 0 && low as f64 <= root, "{size:?} {root}: {low}");
            }
        }
    }

    /// Ctrl+wheel zooms in where the pointer is, the wheel moves along, and handles go where
    /// they are dropped while zoomed in.
    #[test]
    fn zoom_and_drag_handles() {
        let mut b = Bench::new(vec2(1000.0, 800.0));
        let s = b.find("S");
        let at = pos2(500.0, s.y - 40.0);
        b.wheel(at, 300.0, true);
        let v = b.view();
        assert!(v.b - v.a < 0.5, "{v:?}");
        let mid = 0.5 * (v.a + v.b);
        assert!((mid - 0.5).abs() < 0.05, "around the pointer: {v:?}");
        b.wheel(at, -200.0, false);
        let w = b.view();
        assert!(w.a > v.a && (w.b - w.a - (v.b - v.a)).abs() < 1e-9, "moved along: {w:?}");
        // dragging the empty wave moves the view, and no handle
        b.drag(at, at + vec2(200.0, 0.0));
        assert!(b.view().a < w.a);
        assert_eq!((b.s.settings.start, b.s.settings.end), (0.0, 1.0));
        // back to the whole, drag the start to a quarter: it lands on a zero crossing near it
        let p = b.find("Whole");
        b.click(p);
        assert_eq!((b.view().a, b.view().b), (0.0, 1.0));
        let s = b.find("S");
        b.drag(s, pos2(250.0, s.y));
        let start = b.s.settings.start;
        assert!((start - 0.25).abs() < 0.02, "{start}");
        let i = start * 88200.0;
        assert!((i / 220.5 - (i / 220.5).round()).abs() < 0.02, "not at a zero crossing: {i}");
        // zoomed to the region, the end handle still goes where it's dropped
        b.s.settings.end = 0.5;
        b.frame(vec![]);
        let p = b.find("Region");
        b.click(p);
        let v = b.view();
        let e = b.find("E");
        b.drag(e, pos2(500.0, e.y));
        let want = 0.5 * (v.a + v.b);
        assert!((b.s.settings.end - want).abs() < 0.01, "{} not {want}", b.s.settings.end);
    }

    /// A reversed sample's loop is drawn, and dragged, where it plays.
    #[test]
    fn a_reversed_loop() {
        let mut b = Bench::new(vec2(1000.0, 800.0));
        b.s.settings.loop_mode = LoopMode::Forward;
        b.s.settings.reverse = true;
        (b.s.settings.loop_start, b.s.settings.loop_end) = (0.1, 0.4);
        b.frame(vec![]);
        // the loop's start is at 0.9 of the file: pull it to 0.8
        let l = b.labels.iter().filter(|l| l.0 == "L").map(|l| l.1.center()).max_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
        assert!((l.x - 900.0).abs() < 20.0, "{l:?}");
        b.drag(l, pos2(800.0, l.y));
        assert!((b.s.settings.loop_start - 0.2).abs() < 0.02 && b.s.settings.loop_end == 0.4, "{}", b.s.settings.loop_start);
    }

    /// Every page opens from its tab, changes nothing by being looked at, and stays inside the
    /// panel, also a narrow one.
    #[test]
    fn pages() {
        for (w, h) in [(1660.0, 640.0), (1150.0, 440.0), (1153.0, 398.0), (900.0, 640.0), (633.0, 305.0), (380.0, 3000.0)] {
            let mut b = Bench::new(vec2(w, h));
            b.s.settings.loop_mode = LoopMode::Forward;
            b.s.settings.sync_interp();
            let before = b.s.settings.clone();
            let shown: Vec<Page> = Page::NARROW.into_iter().filter(|p| b.labels.iter().any(|l| l.0 == p.label())).collect();
            assert!(shown.len() >= if Layout::of(vec2(w, h)) == Layout::Narrow { 7 } else { 5 }, "{shown:?} in {w}x{h}");
            for p in shown {
                let at = b.find(p.label());
                b.click(at);
                assert_eq!(b.ctx.data(|d| d.get_temp::<Page>(page_id())), Some(p));
                assert!(b.s.settings == before, "{p:?} changed something by being drawn");
                assert!(b.right <= w + 1.0, "{p:?} reaches {} of {w}", b.right);
            }
        }
    }

    /// In a wide panel everything used all the time is in view without a click or scrolling,
    /// with the options of pitch, stretch and flatten, and works there.
    #[test]
    fn common_things_are_always_there() {
        let always = ["Flatten", "Strength", "Retune", "Vibrato", "Detect", "+oct", "Semitones", "Fine", "Formant shift", "Pitch mode", "Length", "×2", "Search range", "Crossfade", "Forward", "Ping-pong", "Reverse", "One-shot", "Cutoff", "Reso", "Attack", "Hold", "Decay", "Sustain", "Release", "Mono", "Legato", "Glide", "Volume", "Pan", "Drive", "S", "E", "C5"];
        for (w, h) in [(1090.0, 370.0), (1153.0, 398.0), (1090.0, 412.0), (1150.0, 590.0), (1180.0, 880.0), (1660.0, 440.0), (1900.0, 960.0)] {
            let mut b = Bench::new(vec2(w, h));
            b.s.settings.pitch.algo = PitchAlgo::RubberBand;
            b.s.settings.stretch.engine.algo = StretchAlgo::Wsola;
            b.frame(vec![]);
            b.frame(vec![]);
            for l in always {
                let p = b.find(l);
                assert!(p.y > 0.0 && p.y < h - 8.0 && p.x > 0.0 && p.x < w, "{l} is at {p:?} in {w}x{h}");
            }
            assert_eq!(b.labels.iter().filter(|l| l.0 == "Hold").count(), 1, "one volume envelope");
            // (a knob is above its name; a bar has it inside)
            let bar = b.find("Cutoff").y - b.labels.iter().find(|l| l.0.contains("kHz")).unwrap().1.center().y < 11.0;
            let up = vec2(0.0, if bar { 0.0 } else { 30.0 });
            b.click(b.find("Ping-pong"));
            b.click(b.find("Mono"));
            b.click(b.find("Legato"));
            assert!(b.s.settings.mono && b.s.settings.legato && b.s.settings.loop_mode == LoopMode::PingPong);
            // turning a knob switches its part on
            let k = b.find("Crossfade") - up;
            b.drag(k, k - vec2(0.0, 60.0));
            assert!(b.s.settings.loop_fade > 0.1, "{}", b.s.settings.loop_fade);
            let k = b.find("Length") - vec2(0.0, 30.0);
            b.drag(k, k - vec2(0.0, 30.0));
            assert!(b.s.settings.stretch.mode == StretchMode::Amount && b.s.settings.stretch.amount > 1.2);
            b.click(b.find("×2"));
            assert_eq!(b.s.settings.stretch.amount, 2.0);
            let k = b.find("Strength") - vec2(0.0, 30.0);
            b.drag(k, k + vec2(0.0, 30.0));
            assert!(b.s.settings.flatten && b.s.settings.flatten_strength < 0.95);
            let k = b.find("Cutoff") - up;
            b.drag(k, k + vec2(0.0, 60.0));
            assert!(b.s.settings.filter.on && b.s.settings.filter.cutoff_hz < 5000.0);
        }
    }

    /// The volume envelope has a graph like the others at every size, once.
    #[test]
    fn volume_envelope_has_its_graph() {
        for (w, h) in [(633.0, 420.0), (1000.0, 700.0), (1153.0, 398.0), (1153.0, 440.0), (1660.0, 440.0), (1150.0, 590.0), (1900.0, 960.0)] {
            let mut b = Bench::new(vec2(w, h));
            for _ in 0..3 {
                b.frame(vec![]);
            }
            if b.labels.iter().any(|l| l.0 == "Envelopes") {
                b.click(b.find("Envelopes"));
                b.frame(vec![]);
            }
            let l: Vec<egui::Rect> = b.labels.iter().filter(|l| l.0 == "VOLUME ENVELOPE").map(|l| l.1).collect();
            assert_eq!(l.len(), 1, "{w}x{h}");
            let hold = b.labels.iter().filter(|l| l.0 == "Hold").count();
            assert_eq!(hold, 1, "one set of knobs in {w}x{h}");
            // the attack's point is at the top left while everything is at 0
            let moved = l.iter().any(|t| {
                b.s.settings.release_ms = 40.0;
                let at = pos2(t.left() + 60.0, t.bottom() + 30.0);
                b.s.settings.attack_ms = 0.0;
                b.drag(at, at + vec2(12.0, 6.0));
                let st = &b.s.settings;
                st.attack_ms > 0.0 || st.hold_ms > 0.0 || st.decay_ms > 0.0 || st.release_ms != 40.0
            });
            assert!(moved, "no graph in {w}x{h}: {l:?}");
        }
    }

    /// No engine or mode pushes its column wider, into the waveform's room.
    #[test]
    fn columns_keep_their_width() {
        for (w, h) in [(1090.0, 412.0), (1150.0, 590.0), (1900.0, 960.0)] {
            let mut b = Bench::new(vec2(w, h));
            let engines = STRETCH.iter().flat_map(|g| g.1).map(|e| e.0);
            let pitch: Vec<PitchAlgo> = PITCH.iter().flat_map(|g| g.1).map(|e| e.0).collect();
            let mut at = None;
            let mut wide = Vec::new();
            for (i, e) in engines.enumerate() {
                for mode in StretchMode::ALL {
                    b.s.settings.stretch.mode = mode;
                    b.s.settings.stretch.engine.algo = e;
                    b.s.settings.pitch.stretch.algo = e;
                    b.s.settings.pitch.algo = pitch[i % pitch.len()];
                    b.s.settings.flatten = i % 2 == 0;
                    b.s.settings.prep.engine = (i % 5) as u8;
                    b.frame(vec![]);
                    let x = (b.find("STRETCH").x, b.find("Reverse").x);
                    if *at.get_or_insert(x) != x {
                        wide.push((e, mode, pitch[i % pitch.len()], x));
                    }
                }
            }
            assert!(wide.is_empty(), "in {w}x{h}: {wide:?}, not {at:?}");
        }
    }

    /// The longest lists of options still fit their column at the dock's usual height.
    #[test]
    fn long_options_fit() {
        let mut b = Bench::new(vec2(1150.0, 450.0));
        b.s.settings.pitch.algo = PitchAlgo::RubberBand;
        b.s.settings.pitch.stretch.rb.finer = false;
        b.s.settings.flatten = true;
        b.s.settings.prep.engine = 2;
        b.s.settings.stretch.mode = StretchMode::Amount;
        b.s.settings.stretch.engine.algo = StretchAlgo::RubberBand;
        for _ in 0..3 {
            b.frame(vec![]);
        }
        let low = |b: &Bench, l: &str| b.labels.iter().filter(|x| x.0 == l).map(|x| x.1.bottom()).fold(0.0, f32::max);
        for l in ["Breath", "Smoothing", "Preserve formants"] {
            assert!(low(&b, l) > 0.0 && low(&b, l) < 446.0, "{l} is at {}", low(&b, l));
        }
    }

    /// Maximised, every card is there at once and there are no tabs.
    #[test]
    fn everything_at_once_when_big() {
        let b = Bench::new(vec2(1900.0, 960.0));
        for l in ["VOLUME ENVELOPE", "PITCH ENVELOPE", "CLEAN-UP", "UNISON", "NOTE WARP  (each note by itself)", "OSCILLATOR", "FILTER FOLLOWS", "SAMPLE"] {
            b.find(l);
            assert_eq!(b.labels.iter().filter(|x| x.0 == l).count(), 1, "{l}");
        }
        assert!(!b.labels.iter().any(|l| l.0 == "Motion"), "no tabs");
        // flatten on top, then the root, then the engine
        let (flat, root, engine) = (b.find("Flatten"), b.find("Detect"), b.find("ENGINE"));
        assert!(flat.y < root.y && root.y < engine.y && engine.x < 360.0, "{flat:?} {root:?} {engine:?}");
    }

    /// In a narrow or low panel everything common is still in view on every tab, and works;
    /// in a tiny one all of it can be scrolled to.
    #[test]
    fn narrow_panels_keep_common_things_in_view() {
        let common = ["Flatten", "Detect", "Semitones", "Fine", "Length", "Off", "Forward", "Ping-pong", "Crossfade", "Reverse", "One-shot", "Cutoff", "Reso", "Attack", "Hold", "Decay", "Sustain", "Release", "Poly", "Mono", "Legato", "Glide", "Volume", "Pan", "Drive", "C5"];
        for (w, h) in [(620.0, 305.0), (633.0, 305.0), (633.0, 420.0), (900.0, 300.0), (1153.0, 300.0), (1000.0, 700.0), (640.0, 900.0)] {
            let mut b = Bench::new(vec2(w, h));
            b.s.settings.pitch.algo = PitchAlgo::RubberBand;
            for _ in 0..3 {
                b.frame(vec![]);
            }
            // no row wraps
            let ys: std::collections::BTreeSet<i32> = common.iter().map(|l| b.find(l).y as i32 / 3).collect();
            let (top, bottom) = (b.find("Flatten").y, b.find("Hold").y.max(b.find("Mono").y));
            assert!(bottom - top < 125.0, "rows from {top} to {bottom} in {w}x{h}: {ys:?} {:?}", common.map(|l| (l, b.find(l))));
            let wave = b.find("S").y - b.find("Region").y;
            assert!(wave > 30.0, "the waveform is {wave} high in {w}x{h}");
            for tab in ["Pitch", "Envelopes", "Sample"] {
                b.click(b.find(tab));
                for l in common {
                    let y = b.labels.iter().filter(|x| x.0 == l && x.1.bottom() < h).map(|x| x.1.bottom()).fold(0.0, f32::max);
                    // (the rows are under the tab; its own cards may go on below the panel)
                    assert!(y > top - 12.0, "{l} is at {y} on {tab} in {w}x{h}");
                }
                assert!(b.right <= w + 1.0, "{} of {w}", b.right);
            }
            b.click(b.find("Pitch"));
            let y = b.find("Strength").y;
            assert!(y < b.find("Flatten").y - 8.0, "flatten's settings are cut off at {y} in {w}x{h}");
            b.click(b.find("Flatten"));
            b.click(b.find("Mono"));
            b.click(b.find("Ping-pong"));
            let k = b.find("Length");
            b.drag(k, k - vec2(0.0, 40.0));
            let k = b.find("Cutoff");
            b.drag(k, k + vec2(0.0, 60.0));
            let st = &b.s.settings;
            assert!(st.flatten && st.mono && st.loop_mode == LoopMode::PingPong && st.stretch.amount > 1.2 && st.filter.on && st.filter.cutoff_hz < 9000.0);
        }
        let mut b = Bench::new(vec2(330.0, 290.0));
        let mut seen = std::collections::HashSet::new();
        for _ in 0..60 {
            seen.extend(b.labels.iter().filter(|l| (0.0..290.0).contains(&l.1.center().y)).map(|l| l.0.clone()));
            b.wheel(pos2(150.0, 200.0), -60.0, false);
        }
        for l in common.iter().chain(&["Syllables", "S"]) {
            assert!(seen.contains(*l), "{l} is out of reach");
        }
        assert!(b.right <= 331.0, "{}", b.right);
    }

    /// Engines by click.
    #[test]
    fn switches() {
        let mut b = Bench::new(vec2(1300.0, 900.0));
        b.click(b.find("Resample"));
        b.click(b.find("Source + filter"));
        assert_eq!(b.s.settings.pitch.algo, PitchAlgo::VoiceFilter);
        b.click(b.find("Same speed"));
        assert_eq!(b.s.settings.glide_shape, GlideShape::Smooth, "off while there is no glide");
        b.s.settings.glide_mode = GlideMode::Overlap;
        b.frame(vec![]);
        b.click(b.find("Same speed"));
        assert_eq!(b.s.settings.glide_shape, GlideShape::EvenSpeed);
    }

    /// The root by buttons, by typing and from the keyboard.
    #[test]
    fn the_root_is_easy_to_set() {
        let mut b = Bench::new(vec2(1300.0, 600.0));
        b.s.settings.root = 60.25;
        b.frame(vec![]);
        b.click(b.find("+oct"));
        b.click(b.find("–oct"));
        b.click(b.find("+oct"));
        assert_eq!(b.s.settings.root, 72.25, "steps keep the cents");
        // click the note and type another
        let field = b.find("C6");
        b.click(field);
        b.frame(vec![Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }]);
        b.frame(vec![Event::Text("f#4 -20".into())]);
        b.frame(vec![Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        b.frame(vec![]);
        assert!((b.s.settings.root - 53.8).abs() < 1e-6, "{}", b.s.settings.root);
        // right-click C5 on the keyboard (its label is on the key)
        let key = b.labels.iter().filter(|l| l.0 == "C5").map(|l| l.1.center()).max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        for pressed in [true, false] {
            b.frame(vec![Event::PointerMoved(key), Event::PointerButton { pos: key, button: PointerButton::Secondary, pressed, modifiers: Default::default() }]);
        }
        assert!((b.s.settings.root - 59.8).abs() < 1e-6, "the key, with the same cents: {}", b.s.settings.root);
    }

    /// The menus offer every engine once.
    #[test]
    fn every_engine_is_offered() {
        for a in PitchAlgo::ALL {
            assert_eq!(PITCH.iter().flat_map(|g| g.1).filter(|e| e.0 == a).count(), 1, "{a:?}");
        }
        for a in StretchAlgo::ALL {
            assert_eq!(STRETCH.iter().flat_map(|g| g.1).filter(|e| e.0 == a).count(), 1, "{a:?}");
        }
    }

    #[test]
    fn crossings() {
        let b = crate::audio::AudioBuf { channels: vec![(0..1000).map(|i| if i < 500 { -0.5 } else { 0.5 }).collect()], sample_rate: 44100 };
        assert_eq!((zero_crossing(&b, 430.0), zero_crossing(&b, 3.0), zero_crossing(&b, 995.0)), (500.0, 0.0, 1000.0));
        assert_eq!(zero_crossing(&crate::audio::AudioBuf { channels: vec![vec![0.5; 9000]], sample_rate: 44100 }, 4500.0), 4500.0);
    }
}
