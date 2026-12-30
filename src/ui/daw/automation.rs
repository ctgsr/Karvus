//! Automation window: breakpoint lanes (left) and LFO modulators (right).
//!
//! Lanes: click empty space to add a point (keep the button down to drag it), drag a point
//! to move it (Alt: no snapping), Ctrl+drag a segment to bend it, right-click a point to
//! delete it. Modulators (LFO, ADSR, steps, note expressions) route to any target with a
//! bipolar amount; LFOs and steps can restart on the notes of their source tracks.

use crate::ui::HintExt as _;
use super::track_color;
use crate::daw::automation::*;
use crate::daw::project::{InstKind, Project};
use crate::daw::DawState;
use crate::ui::theme::*;
use crate::ui::widgets;
use crate::daw::autoclip::{AutoClip, ClipEdit};
use egui::{pos2, vec2, Align2, Color32, Rect, RichText, Sense, Stroke, Ui};

const HEADER_W: f32 = 180.0;
const LANE_H: f32 = 84.0;
const LFO_W: f32 = 300.0;

/// State of the automation window.
pub struct AutoUi {
    pub view_beat: f64,
    pub px_per_beat: f32,
    pub snap: f64,
    /// What is being dragged, on which lane.
    pub drag: Option<(u64, Drag)>,
    /// The automation clip selected (it counts while no clip of the song is).
    pub sel: Option<u64>,
    /// A copied automation clip, with its lane.
    pub clipboard: Option<(u64, AutoClip)>,
    /// The lane under the pointer, and the beat there.
    pub hover: Option<(u64, f64)>,
    /// What the lane menu was opened on.
    menu: Menu,
    pub filter: String,
}

/// A drag on a lane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    /// Point `i` of the lane, or of the pattern `clip` plays, whose beat 0 is at `base`.
    Point { clip: Option<u64>, i: usize, base: f64 },
    /// The segment after point `i`, bent.
    Bend { clip: Option<u64>, i: usize, base: f64 },
    /// A clip, held `grab` beats after its start.
    Move { clip: u64, grab: f64 },
    Left { clip: u64 },
    Right { clip: u64 },
}

#[derive(Clone, Copy, Debug, Default)]
struct Menu {
    clip: Option<u64>,
    beat: f64,
    /// The segment under it: whose points, and the point before it.
    seg: Option<(Option<u64>, usize)>,
}

impl Default for AutoUi {
    fn default() -> Self {
        Self { view_beat: 0.0, px_per_beat: 24.0, snap: 0.25, drag: None, sel: None, clipboard: None, hover: None, menu: Menu::default(), filter: String::new() }
    }
}

// ---------------------------------------------------------------- targets

fn plugin_name(p: &Project, track: Option<u64>, id: u64) -> Option<(String, crate::plugins::SharedPlugin)> {
    let list: Vec<&crate::daw::project::PluginSlot> = match track.and_then(|t| p.track(t)) {
        Some(t) => t.instruments.iter().filter_map(|s| if let InstKind::Plugin(x) = &s.kind { Some(x) } else { None }).chain(t.fx.iter()).collect(),
        None => p.master_fx.iter().collect(),
    };
    // instrument plugins are addressed by their rack slot id
    if let Some(t) = track.and_then(|t| p.track(t)) {
        if let Some(s) = t.instruments.iter().find(|s| s.id == id) {
            if let InstKind::Plugin(x) = &s.kind {
                return Some((x.name.clone(), x.plugin.clone()));
            }
        }
    }
    list.into_iter().find(|s| s.id == id).map(|s| (s.name.clone(), s.plugin.clone()))
}

pub fn target_label(p: &Project, t: Target) -> String {
    let tn = |id: u64| p.track(id).map(|t| t.name.clone()).unwrap_or("?".into());
    let sn = |tr: u64, s: u64| p.track(tr).and_then(|t| t.instruments.iter().find(|x| x.id == s)).map(|s| s.name()).unwrap_or("?".into());
    match t {
        Target::MasterVolume => "Master volume".into(),
        Target::TrackVolume(tr) => format!("{} · volume", tn(tr)),
        Target::TrackPan(tr) => format!("{} · pan", tn(tr)),
        Target::Version(tr) => format!("{} · version", tn(tr)),
        Target::SlotVolume(tr, s) => format!("{} · {} volume", tn(tr), sn(tr, s)),
        Target::SlotPan(tr, s) => format!("{} · {} pan", tn(tr), sn(tr, s)),
        Target::Param { track, plugin, index } => {
            let owner = track.map(tn).unwrap_or("Master".into());
            match plugin_name(p, track, plugin) {
                Some((name, pl)) => {
                    let pn = pl.lock().param_info(index as usize).map(|i| i.name).unwrap_or(format!("#{index}"));
                    format!("{owner} · {name} · {pn}")
                }
                None => format!("{owner} · ? · #{index}"),
            }
        }
        Target::VideoFx { track, fx, param } => match video_param(p, track, fx, param) {
            Some((k, d)) => format!("{} · video {} · {}", tn(track), k.name(), d.name),
            None => format!("{} · video ? · #{param}", tn(track)),
        },
        Target::Sampler { track, slot, param } => format!("{} · {} · {}", tn(track), sn(track, slot), SParam::of(param).map(|p| p.name()).unwrap_or("?")),
    }
}

/// A video effect parameter's kind and description.
fn video_param(p: &Project, track: u64, fx: u64, param: u32) -> Option<(crate::video::fx::VideoFxType, crate::dsp::effects::ParamDesc)> {
    let f = p.track(track)?.video.fx.iter().find(|f| f.id == fx)?;
    Some((f.kind, *f.kind.params().get(param as usize)?))
}

fn value_text(p: &Project, t: Target, v: f32) -> String {
    match t {
        Target::MasterVolume | Target::TrackVolume(_) | Target::SlotVolume(..) => {
            let g = norm_to_vol(v);
            if g <= 1e-5 { "-inf dB".into() } else { format!("{:+.1} dB", 20.0 * g.log10()) }
        }
        Target::TrackPan(_) | Target::SlotPan(..) => {
            let p = norm_to_pan(v);
            if p.abs() < 0.01 { "C".into() } else if p < 0.0 { format!("L{:.0}", -p * 100.0) } else { format!("R{:.0}", p * 100.0) }
        }
        Target::Version(_) => match crate::daw::trigger::version_of(v) {
            0 => "as each clip says".into(),
            i => format!("{} (save point)", (b'A' + i - 1) as char),
        },
        Target::Param { .. } => format!("{:.0}%", v * 100.0),
        Target::VideoFx { track, fx, param } => match video_param(p, track, fx, param) {
            Some((_, d)) => crate::plugins::builtin::value_text(&d, crate::plugins::builtin::from_norm(&d, v as f64)),
            None => format!("{:.0}%", v * 100.0),
        },
        Target::Sampler { param, .. } => match SParam::of(param) {
            Some(p) => p.text(p.from_norm(v)),
            None => format!("{:.0}%", v * 100.0),
        },
    }
}

fn track_col(p: &Project, t: Target) -> Color32 {
    t.track().and_then(|id| p.track(id)).map(|t| track_color(t.color)).unwrap_or(pal::accent())
}

/// Parameters of one plugin as menu entries (filtered).
fn param_entries(ui: &mut Ui, plugin: &crate::plugins::SharedPlugin, filter: &str, make: impl Fn(u32) -> Target) -> Option<Target> {
    // copy names out, then draw (short lock)
    let names: Vec<(u32, String)> = {
        let mut g = plugin.lock();
        let n = g.param_count();
        (0..n).filter_map(|i| g.param_info(i).map(|p| (i as u32, p.name))).collect()
    };
    let f = filter.to_lowercase();
    let mut out = None;
    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
        for (i, n) in names.iter().filter(|(_, n)| f.is_empty() || n.to_lowercase().contains(&f)).take(500) {
            if ui.button(n).clicked() {
                out = Some(make(*i));
                ui.close();
            }
        }
    });
    out
}

/// Menu listing every automatable target.
fn target_menu(ui: &mut Ui, p: &Project, filter: &mut String) -> Option<Target> {
    let mut out = None;
    if ui.button("Master volume").clicked() {
        out = Some(Target::MasterVolume);
        ui.close();
    }
    for t in &p.tracks {
        ui.menu_button(RichText::new(&t.name).color(track_color(t.color)), |ui| {
            if let Some(x) = track_targets(ui, t, filter) {
                out = Some(x);
            }
        });
    }
    if !p.master_fx.is_empty() {
        ui.menu_button("Master FX", |ui| {
            for fx in &p.master_fx {
                ui.menu_button(&fx.name, |ui| {
                    ui.add(egui::TextEdit::singleline(filter).hint_text("filter…"));
                    if let Some(x) = param_entries(ui, &fx.plugin, filter, |i| Target::Param { track: None, plugin: fx.id, index: i }) {
                        out = Some(x);
                    }
                });
            }
        });
    }
    out
}

/// The targets of one track, as menu entries (in "+ Automation lane" and a track's menu).
pub fn track_targets(ui: &mut Ui, t: &crate::daw::project::Track, filter: &mut String) -> Option<Target> {
    let mut out = None;
    if ui.button("Volume").clicked() {
        out = Some(Target::TrackVolume(t.id));
        ui.close();
    }
    if ui.button("Pan").clicked() {
        out = Some(Target::TrackPan(t.id));
        ui.close();
    }
    if t.kind == crate::daw::project::TrackKind::Instrument && ui.button("Version of the patterns").hint("Which save point (A to H) the track's patterns play, from the bottom up").clicked() {
        out = Some(Target::Version(t.id));
        ui.close();
    }
    for s in &t.instruments {
        ui.menu_button(s.name(), |ui| {
            if ui.button("Volume").clicked() {
                out = Some(Target::SlotVolume(t.id, s.id));
                ui.close();
            }
            if ui.button("Pan").clicked() {
                out = Some(Target::SlotPan(t.id, s.id));
                ui.close();
            }
            if s.sampler().is_some() {
                ui.menu_button("Sampler", |ui| {
                    for p in SParam::ALL {
                        if ui.button(p.name()).clicked() {
                            out = Some(Target::Sampler { track: t.id, slot: s.id, param: p.index() });
                            ui.close();
                        }
                    }
                });
            }
            if let InstKind::Plugin(pl) = &s.kind {
                ui.menu_button("Parameters", |ui| {
                    ui.add(egui::TextEdit::singleline(filter).hint_text("filter…"));
                    if let Some(x) = param_entries(ui, &pl.plugin, filter, |i| Target::Param { track: Some(t.id), plugin: s.id, index: i }) {
                        out = Some(x);
                    }
                });
            }
        });
    }
    if !t.video.fx.is_empty() {
        ui.menu_button("Video effects", |ui| {
            for f in &t.video.fx {
                ui.menu_button(f.kind.name(), |ui| {
                    egui::ScrollArea::vertical().max_height((ui.ctx().content_rect().height() * 0.6).min(420.0)).show(ui, |ui| {
                        for (i, d) in f.kind.params().iter().enumerate() {
                            if ui.button(d.name).clicked() {
                                out = Some(Target::VideoFx { track: t.id, fx: f.id, param: i as u32 });
                                ui.close();
                            }
                        }
                    });
                });
            }
        });
    }
    for fx in &t.fx {
        ui.menu_button(format!("FX: {}", fx.name), |ui| {
            ui.add(egui::TextEdit::singleline(filter).hint_text("filter…"));
            if let Some(x) = param_entries(ui, &fx.plugin, filter, |i| Target::Param { track: Some(t.id), plugin: fx.id, index: i }) {
                out = Some(x);
            }
        });
    }
    out
}

// ---------------------------------------------------------------- window

pub fn view(d: &mut DawState, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let mut filter = std::mem::take(&mut d.auto_ui.filter);
        ui.menu_button("+ Automation lane", |ui| {
            if let Some(t) = target_menu(ui, &d.project, &mut filter) {
                add_lane(d, t);
            }
        });
        ui.menu_button("+ Modulator", |ui| {
            let presets: [(&str, &str, Lfo); 6] = [
                ("LFO", "Runs along the song", Lfo::default()),
                ("Note LFO", "Restarts on every note of the tracks it modulates", Lfo { trigger: Trigger::Note, ..Default::default() }),
                ("ADSR", "An envelope opened by notes", Lfo { kind: Kind::Envelope, bipolar: false, ..Default::default() }),
                ("Steps", "A step sequence (tempo-synced)", Lfo { kind: Kind::Steps, beats: 0.25, bipolar: false, ..Default::default() }),
                ("Velocity", "The last note's velocity", Lfo { kind: Kind::Expression, expr: Expr::Velocity, bipolar: false, ..Default::default() }),
                ("Key track", "The last note's key, around C5", Lfo { kind: Kind::Expression, expr: Expr::Key, ..Default::default() }),
            ];
            for (name, help, l) in presets {
                if ui.button(name).hint(help).clicked() {
                    let a = &mut d.project.automation;
                    let id = a.new_id();
                    let n = a.lfos.iter().filter(|x| x.name.starts_with(name)).count() + 1;
                    a.lfos.push(Lfo { id, name: format!("{name} {n}"), ..l });
                    ui.close();
                }
            }
        });
        let n = d.project.midi_map.len();
        let title = if d.learning.is_some() { "MIDI mappings (learning…)".to_string() } else { format!("MIDI mappings ({n})") };
        ui.menu_button(title, |ui| {
            if d.learning.is_some() {
                ui.label(RichText::new("Move a controller on your MIDI device to map it").color(pal::accent()));
                if ui.button("Cancel learning").clicked() {
                    d.learning = None;
                    d.status = None;
                    ui.close();
                }
                ui.separator();
            }
            ui.menu_button("Learn…", |ui| {
                if let Some(t) = target_menu(ui, &d.project, &mut filter) {
                    let name = target_label(&d.project, t);
                    d.learn_midi(t, &name);
                }
            });
            if n == 0 {
                ui.label(RichText::new("No controllers mapped. Right-click a sampler knob, or a track header, > Learn MIDI controller.").small().color(pal::text_dim()));
            }
            let mut remove = None;
            for (i, m) in d.project.midi_map.iter().enumerate() {
                ui.horizontal(|ui| {
                    let src = if m.cc == crate::midi_in::BEND_CC { format!("Bend ch {}", m.ch + 1) } else { format!("CC {} ch {}", m.cc, m.ch + 1) };
                    ui.label(RichText::new(src).monospace().small());
                    ui.label(target_label(&d.project, m.target));
                    if ui.small_button("×").hint("Forget this mapping").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                d.push_undo();
                d.project.midi_map.remove(i);
            }
        });
        d.auto_ui.filter = filter;
        ui.separator();
        ui.label("Snap");
        super::snap_combo(ui, "auto_snap", &mut d.auto_ui.snap);
        ui.label("Zoom");
        if ui.small_button("-").clicked() {
            d.auto_ui.px_per_beat = (d.auto_ui.px_per_beat / 1.4).max(2.0);
        }
        if ui.small_button("+").clicked() {
            d.auto_ui.px_per_beat = (d.auto_ui.px_per_beat * 1.4).min(400.0);
        }
    });
    ui.separator();
    // exact rects: sizes taken from what's left would add up to more than the window and
    // grow it every frame
    let full = ui.available_rect_before_wrap();
    ui.allocate_rect(full, Sense::hover());
    // a time scrollbar along the bottom (under the lanes)
    let bar_h = 12.0;
    let area = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - bar_h - 4.0));
    let lanes_right = if area.width() > 760.0 { area.right() - LFO_W - 8.0 } else { area.right() - 12.0 };
    let bar = Rect::from_min_max(pos2(full.left() + HEADER_W + 4.0, full.bottom() - bar_h), pos2(lanes_right, full.bottom()));
    time_bar(d, ui, bar);
    if area.width() > 760.0 {
        let split = area.right() - LFO_W;
        let left = Rect::from_min_max(area.min, pos2(split - 8.0, area.bottom()));
        let right = Rect::from_min_max(pos2(split, area.top()), area.max);
        ui.painter().vline(split - 4.0, area.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
        let mut l = ui.new_child(egui::UiBuilder::new().max_rect(left).layout(egui::Layout::top_down(egui::Align::Min)));
        let out = egui::ScrollArea::vertical().id_salt("auto_lanes").auto_shrink([false, false]).show(&mut l, |ui| lanes(d, ui));
        ui.data_mut(|m| m.insert_temp(egui::Id::NULL.with("auto_scroll"), out.state.clamped_offset().y));
        let mut r = ui.new_child(egui::UiBuilder::new().max_rect(right).layout(egui::Layout::top_down(egui::Align::Min)));
        egui::ScrollArea::vertical().id_salt("auto_lfos").auto_shrink([false, false]).show(&mut r, |ui| lfos(d, ui));
    } else {
        // narrow: modulators below the lanes
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Min)));
        let out = egui::ScrollArea::vertical().id_salt("auto_all").auto_shrink([false, false]).show(&mut c, |ui| {
            lanes(d, ui);
            lfos(d, ui);
        });
        ui.data_mut(|m| m.insert_temp(egui::Id::NULL.with("auto_scroll"), out.state.clamped_offset().y));
    }
}

/// The time scrollbar: the song (and a little past it) with the visible part as a thumb to
/// drag; click elsewhere to jump there. While playing, the view pages along with the playhead.
fn time_bar(d: &mut DawState, ui: &mut Ui, bar: Rect) {
    if bar.width() < 40.0 {
        return;
    }
    let ppb = d.auto_ui.px_per_beat.max(1e-3) as f64;
    let shown = bar.width() as f64 / ppb;
    let pos = d.position_beats();
    // follow the playhead: page when it leaves the view
    if d.engine.shared.is_playing() && (pos < d.auto_ui.view_beat || pos > d.auto_ui.view_beat + shown * 0.95) {
        d.auto_ui.view_beat = (pos - shown * 0.05).max(0.0);
    }
    let total = (d.project.song_end().max(pos) + shown * 0.5).max(d.auto_ui.view_beat + shown).max(1.0);
    let x_of = |b: f64| bar.left() + (b / total) as f32 * bar.width();
    let thumb = Rect::from_min_max(pos2(x_of(d.auto_ui.view_beat), bar.top()), pos2(x_of(d.auto_ui.view_beat + shown).max(x_of(d.auto_ui.view_beat) + 12.0), bar.bottom()));
    let resp = ui.interact(bar, ui.scope_id().with("auto_time_bar"), Sense::click_and_drag());
    let p = ui.painter();
    p.rect_filled(bar, cr(4.0), pal::bg_raised());
    p.rect_filled(thumb, cr(4.0), if resp.hovered() || resp.dragged() { pal::accent().gamma_multiply(0.8) } else { pal::text_dim().gamma_multiply(0.6) });
    // the playhead
    let px = x_of(pos);
    backdrop::playhead(&p, px, bar.y_range(), egui::Stroke::new(lw(1.5), pal::playhead()));
    if let Some(at) = resp.interact_pointer_pos() {
        let b = ((at.x - bar.left()) / bar.width()) as f64 * total;
        if resp.dragged() || resp.clicked() {
            d.auto_ui.view_beat = (b - shown * 0.5).max(0.0);
        }
    }
    resp.hint("Drag (or click) to move through the song · Shift+wheel or sideways scrolling over a lane moves too, Ctrl+wheel zooms");
}

pub fn add_lane(d: &mut DawState, t: Target) {
    if d.project.automation.lane_for(t).is_some() {
        return;
    }
    let v = d.project.target_base(t).unwrap_or(0.5);
    let a = &mut d.project.automation;
    let id = a.new_id();
    a.lanes.push(Lane { id, target: t, enabled: true, clips: Vec::new(), points: vec![Point { beat: 0.0, value: v, curve: 0.0, ease: Default::default() }] });
    d.snap_dirty = true;
}

fn lanes(d: &mut DawState, ui: &mut Ui) {
    if d.project.automation.lanes.is_empty() {
        ui.label(RichText::new("No automation yet. Add a lane for a volume, a pan or any plugin parameter.").color(pal::text_dim()));
        return;
    }
    let ids: Vec<u64> = d.project.automation.lanes.iter().map(|l| l.id).collect();
    let mut remove = None;
    for id in ids {
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, LANE_H), Sense::hover());
        let header = Rect::from_min_size(rect.min, vec2(HEADER_W, rect.height()));
        let env = Rect::from_min_max(pos2(rect.left() + HEADER_W + 4.0, rect.top()), rect.max);
        let view = LaneView { view_beat: d.auto_ui.view_beat, px_per_beat: d.auto_ui.px_per_beat, snap: d.auto_ui.snap, own_wheel: true, veil: 1.0 };
        if lane(d, ui, id, header, env, view) {
            remove = Some(id);
        }
        ui.add_space(4.0);
    }
    if let Some(id) = remove {
        d.project.automation.lanes.retain(|l| l.id != id);
        d.prune_auto_patterns();
        d.snap_dirty = true;
    }
}

/// How a lane is shown: the window's own view, or the arrangement's.
#[derive(Clone, Copy)]
pub struct LaneView {
    pub view_beat: f64,
    pub px_per_beat: f32,
    pub snap: f64,
    /// The lane zooms / scrolls the window's view with the wheel (the arrangement does its own).
    pub own_wheel: bool,
    /// How much of the lane's ground covers the picture behind it (`backdrop::draw`).
    pub veil: f32,
}

/// Height of the clips' header strip.
const CLIP_H: f32 = 14.0;

/// The automation clip the keys act on: the selected one, unless a clip of the song is.
pub fn selected(d: &DawState) -> Option<u64> {
    d.auto_ui.sel.filter(|c| d.selected_clip.is_none() && d.clip_sel.is_empty() && d.project.automation.clip(*c).is_some())
}

pub fn copy(d: &mut DawState, clip: u64) {
    d.auto_ui.clipboard = d.project.automation.clip(clip).map(|(l, c)| (l, c.clone()));
}

/// Paste the copied clip on `at` (a lane and beat), else where the pointer is, else at the
/// playhead on the lane it comes from. It plays the same pattern as the one copied.
pub fn paste(d: &mut DawState, at: Option<(u64, f64)>) {
    let Some((lane, c)) = d.auto_ui.clipboard.clone() else { return };
    let snap = if d.snap > 0.0 { d.snap } else { 0.25 };
    let (lane, start) = at.or(d.auto_ui.hover).map_or((lane, d.position_beats()), |(l, b)| (l, super::snap_floor(b, snap)));
    let end = start + c.len;
    if let Some(id) = d.put_auto_clip(lane, AutoClip { start, ..c }) {
        select(d, id);
        // the next one goes after it
        if at.is_none() && d.auto_ui.hover.is_none() && !d.engine.shared.is_playing() {
            d.seek_beat(end);
        }
    } else {
        d.status = Some("The copied automation's pattern is gone".into());
    }
}

fn select(d: &mut DawState, clip: u64) {
    d.select_clips(Vec::new());
    d.auto_ui.sel = Some(clip);
}

/// The points a drag works on: the lane's own, or those of the pattern a clip plays.
fn points_of(a: &mut Automation, li: usize, clip: Option<u64>) -> Option<&mut Vec<Point>> {
    match clip {
        None => a.lanes.get_mut(li).map(|l| &mut l.points),
        Some(c) => {
            let p = a.clip(c)?.1.pattern;
            a.pattern_mut(p).map(|p| &mut p.points)
        }
    }
}

/// Where the pattern's beat 0 is for the pass of the clip playing at `beat`.
fn base_of(a: &Automation, c: &AutoClip, beat: f64) -> f64 {
    let p = beat - c.start + c.offset;
    match a.pattern(c.pattern).filter(|_| c.looped) {
        Some(x) => beat - p.rem_euclid(x.len),
        None => beat - p,
    }
}

/// One lane: its header in `header`, the envelope and its clips in `env`. Returns true when
/// it should be deleted.
pub fn lane(d: &mut DawState, ui: &mut Ui, id: u64, header: Rect, env: Rect, view: LaneView) -> bool {
    let Some(li) = d.project.automation.lanes.iter().position(|l| l.id == id) else { return false };
    let target = d.project.automation.lanes[li].target;
    let col = track_col(&d.project, target);
    let label = target_label(&d.project, target);
    let pos = d.position_beats();
    let bar = d.project.tempo().bar_len(pos).max(0.25);
    // header
    let mut delete = false;
    {
        let p = ui.painter_at(header);
        p.rect_filled(header, cr(4.0), pal::bg_raised());
        p.rect_filled(Rect::from_min_size(header.min, vec2(4.0, header.height())), cr(2.0), col);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(header.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::top_down(egui::Align::Min)));
        child.add(egui::Label::new(RichText::new(&label).strong().color(col)).truncate());
        let a = &d.project.automation;
        let now = a.curve(&a.lanes[li]).at(pos).or_else(|| d.project.target_base(target)).unwrap_or(0.0);
        child.label(RichText::new(value_text(&d.project, target, now)).monospace().color(pal::text_dim()));
        let mut add = false;
        let lane = &mut d.project.automation.lanes[li];
        child.horizontal(|ui| {
            if ui.checkbox(&mut lane.enabled, "On").changed() {
                d.snap_dirty = true;
            }
            add = ui.small_button("+ Clip").hint("A clip of automation, with a curve of its own to copy, loop and move: over the loop region if it is on, else one bar at the playhead").clicked();
            if ui.small_button("Delete").clicked() {
                delete = true;
            }
        });
        if add {
            let (start, len) = if d.project.loop_on { (d.project.loop_start, d.project.loop_end - d.project.loop_start) } else { (d.project.tempo().bar_at(pos).1, bar) };
            if let Some(c) = d.add_auto_clip(id, start, len) {
                select(d, c);
            }
        }
    }
    // envelope
    let resp = ui.interact(env, ui.scope_id().with(("auto_env", id)), Sense::click_and_drag());
    let ppb = view.px_per_beat;
    let vb = view.view_beat;
    let x_of = |b: f64| env.left() + ((b - vb) as f32) * ppb;
    let beat_of = |x: f32| vb + ((x - env.left()) / ppb) as f64;
    // (clips have a header strip along the top)
    let top = if d.project.automation.lanes[li].clips.is_empty() { 4.0 } else { CLIP_H + 4.0 };
    let y_of = |v: f32| env.bottom() - 4.0 - v.clamp(0.0, 1.0) * (env.height() - 4.0 - top);
    let val_of = |y: f32| ((env.bottom() - 4.0 - y) / (env.height() - 4.0 - top)).clamp(0.0, 1.0);
    // wheel: Ctrl zooms; sideways scrolling (a trackpad, a tilt wheel, or Shift+wheel, which
    // egui turns sideways) moves through time; the plain wheel scrolls the lane list
    if resp.hovered() && view.own_wheel {
        let (zoom, scroll, shift, hp) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta, i.modifiers.shift, i.pointer.hover_pos()));
        if zoom != 1.0 {
            let ax = hp.map(|p| p.x - env.left()).unwrap_or(0.0);
            super::arrange::zoom_time_at(&mut d.auto_ui.view_beat, &mut d.auto_ui.px_per_beat, zoom, ax, 2.0, 400.0);
        } else {
            let dx = if scroll.x != 0.0 { scroll.x } else if shift { scroll.y } else { 0.0 };
            if dx != 0.0 {
                d.auto_ui.view_beat = (d.auto_ui.view_beat - (dx / ppb) as f64).max(0.0);
            }
        }
    }
    match resp.hover_pos() {
        Some(p) => d.auto_ui.hover = Some((id, beat_of(p.x).max(0.0))),
        None if d.auto_ui.hover.is_some_and(|h| h.0 == id) => d.auto_ui.hover = None,
        None => {}
    }
    let alt = super::free(ui);
    let ctrl = ui.input(|i| i.modifiers.command);
    let snap = if alt { 0.0 } else { view.snap };
    // the clip at a place (the one heard: that started last), and whether it's its header
    let clip_at = |a: &Automation, p: egui::Pos2| -> Option<(AutoClip, bool)> {
        let b = beat_of(p.x);
        let head = p.y < env.top() + CLIP_H;
        a.lanes[li].clips.iter().filter(|c| c.start <= b && b < c.end() && (head || !c.muted)).max_by(|x, y| x.start.total_cmp(&y.start)).map(|c| (c.clone(), head))
    };
    let hit = |pts: &[Point], base: f64, p: egui::Pos2| pts.iter().position(|q| (pos2(x_of(q.beat + base), y_of(q.value)) - p).length() < 7.0);
    // whose points are at a place, and where their beat 0 is
    let body = |a: &Automation, p: egui::Pos2| clip_at(a, p).filter(|c| !c.1).map_or((None, 0.0), |(c, _)| (Some(c.id), base_of(a, &c, beat_of(p.x))));
    // press: hit-test at the press position
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            if let Some((mut c, true)) = clip_at(&d.project.automation, p) {
                let (x0, x1) = (x_of(c.start), x_of(c.end()));
                let edge = ((x1 - x0) * 0.25).min(7.0);
                let kind = if p.x > x1 - edge {
                    Drag::Right { clip: c.id }
                } else if p.x < x0 + edge {
                    Drag::Left { clip: c.id }
                } else {
                    if ctrl {
                        // a linked copy, dragged away from the clip
                        if let Some(k) = d.put_auto_clip(id, c.clone()) {
                            c.id = k;
                        }
                    }
                    Drag::Move { clip: c.id, grab: beat_of(p.x) - c.start }
                };
                select(d, c.id);
                d.auto_ui.drag = Some((id, kind));
            } else {
                d.auto_ui.sel = None;
                let (clip, base) = body(&d.project.automation, p);
                if let Some(pts) = points_of(&mut d.project.automation, li, clip) {
                    if let Some(i) = hit(pts, base, p) {
                        d.auto_ui.drag = Some((id, Drag::Point { clip, i, base }));
                    } else if ctrl {
                        let b = beat_of(p.x) - base;
                        let seg = pts.partition_point(|q| q.beat <= b);
                        if seg > 0 && seg < pts.len() {
                            d.auto_ui.drag = Some((id, Drag::Bend { clip, i: seg - 1, base }));
                        }
                    } else {
                        let b = (super::snap_beat(beat_of(p.x), snap) - base).max(0.0);
                        let i = pts.partition_point(|q| q.beat <= b);
                        pts.insert(i, Point { beat: b, value: val_of(p.y), curve: 0.0, ease: Default::default() });
                        d.auto_ui.drag = Some((id, Drag::Point { clip, i, base }));
                    }
                }
                d.snap_dirty = true;
            }
        }
    }
    if let Some((_, drag)) = d.auto_ui.drag.filter(|x| x.0 == id) {
        if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
            let moved = ui.input(|i| i.pointer.press_origin()).is_some_and(|o| (o.x - p.x).abs() > 3.0);
            let at = super::snap_beat(beat_of(p.x), snap).max(0.0);
            let find = |d: &DawState, clip: u64| d.project.automation.clip(clip).map(|c| c.1.clone());
            match drag {
                Drag::Point { clip, i, base } => {
                    // (a clip's points stay inside what it can play)
                    let end = clip.and_then(|c| find(d, c)).and_then(|c| Some(if c.looped { d.project.automation.pattern(c.pattern)?.len } else { c.offset + c.len })).unwrap_or(f64::INFINITY);
                    if let Some(pts) = points_of(&mut d.project.automation, li, clip).filter(|p| i < p.len()) {
                        let q = Point { beat: (at - base).clamp(0.0, end), value: val_of(p.y), ..pts[i] };
                        pts.remove(i);
                        // past its neighbours the point changes places with them
                        let mut ni = i;
                        while ni > 0 && pts[ni - 1].beat > q.beat {
                            ni -= 1;
                        }
                        while ni < pts.len() && pts[ni].beat < q.beat {
                            ni += 1;
                        }
                        pts.insert(ni, q);
                        d.auto_ui.drag = Some((id, Drag::Point { clip, i: ni, base }));
                    }
                }
                Drag::Bend { clip, i, base } => {
                    if let Some(pts) = points_of(&mut d.project.automation, li, clip) {
                        if let (Some(a), Some(b)) = (pts.get(i).copied(), pts.get(i + 1).copied()) {
                            // drag up/down bends: the segment's value at the pointer's beat follows
                            let t = (((beat_of(p.x) - base - a.beat) / (b.beat - a.beat).max(1e-9)) as f32).clamp(0.05, 0.95);
                            let want = ((val_of(p.y) - a.value) / (b.value - a.value)).clamp(0.01, 0.99);
                            if (b.value - a.value).abs() > 1e-4 {
                                // t^(1+4c) = want  ->  c = (ln want / ln t - 1) / 4, mirrored for c < 0
                                let c = if want <= t { (want.ln() / t.ln() - 1.0) / 4.0 } else { -(((1.0 - want).ln() / (1.0 - t).ln()) - 1.0) / 4.0 };
                                pts[i].curve = c.clamp(-1.0, 1.0);
                            }
                        }
                    }
                }
                Drag::Move { clip, grab } if moved => {
                    d.edit_auto_clip(clip, ClipEdit { start: Some(super::snap_beat(beat_of(p.x) - grab, snap).max(0.0)), ..Default::default() });
                }
                Drag::Right { clip } if moved => {
                    if let Some(c) = find(d, clip) {
                        let len = if at > c.start { at - c.start } else { snap.max(crate::daw::autoclip::MIN_LEN) };
                        d.edit_auto_clip(clip, ClipEdit { len: Some(len), ..Default::default() });
                    }
                }
                Drag::Left { clip } if moved => {
                    if let Some(c) = find(d, clip) {
                        // the curve stays where it is; a loop has more of it to the left
                        let plen = d.project.automation.pattern(c.pattern).map_or(1.0, |p| p.len);
                        let least = if c.looped { 0.0 } else { (c.start - c.offset).max(0.0) };
                        let start = at.clamp(least, (c.end() - snap.max(crate::daw::autoclip::MIN_LEN)).max(least));
                        let offset = c.offset + start - c.start;
                        let offset = if c.looped { offset.rem_euclid(plen) } else { offset };
                        d.edit_auto_clip(clip, ClipEdit { start: Some(start), len: Some(c.end() - start), offset: Some(offset), ..Default::default() });
                    }
                }
                _ => {}
            }
            d.snap_dirty = true;
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            d.auto_ui.drag = None;
        }
    }
    // right-click: on a point deletes it, on a segment picks its easing, on a clip's header
    // the clip's menu
    if resp.secondary_clicked() {
        let mut m = Menu::default();
        if let Some(p) = resp.interact_pointer_pos() {
            m.beat = beat_of(p.x).max(0.0);
            if let Some((c, true)) = clip_at(&d.project.automation, p) {
                m.clip = Some(c.id);
                select(d, c.id);
            } else {
                let (clip, base) = body(&d.project.automation, p);
                let clips = !d.project.automation.lanes[li].clips.is_empty();
                if let Some(pts) = points_of(&mut d.project.automation, li, clip) {
                    if let Some(i) = hit(pts, base, p) {
                        if pts.len() > 1 || clip.is_none() && clips {
                            pts.remove(i);
                            d.snap_dirty = true;
                        }
                        m.beat = -1.0;
                    } else {
                        let i = pts.partition_point(|q| q.beat <= m.beat - base);
                        m.seg = (i > 0 && i < pts.len()).then(|| (clip, i - 1));
                    }
                }
            }
        }
        d.auto_ui.menu = m;
    }
    resp.context_menu(|ui| lane_menu(d, ui, li, id, bar));
    if li >= d.project.automation.lanes.len() {
        return delete;
    }
    // draw
    let p = ui.painter_at(env);
    p.rect_filled(env, cr(4.0), pal::graph().gamma_multiply(view.veil));
    let tempo = d.project.tempo();
    let first = vb.floor() as i64;
    let last = beat_of(env.right()).ceil() as i64;
    if ppb > 10.0 {
        for b in first..=last {
            let x = x_of(b as f64);
            p.line_segment([pos2(x, env.top()), pos2(x, env.bottom())], Stroke::new(lw(1.0), pal::graph_grid()));
        }
    }
    if ppb * tempo.bar_len(vb) as f32 >= 3.0 {
        for (_, b) in tempo.bar_lines(vb, beat_of(env.right())) {
            let x = x_of(b);
            p.line_segment([pos2(x, env.top()), pos2(x, env.bottom())], Stroke::new(lw(1.0), pal::graph_strong()));
        }
    }
    if let Some(t) = target.track() {
        super::arrange::ghost(d, &p, env, t, &x_of, &beat_of);
    }
    let a = &d.project.automation;
    let lane = &a.lanes[li];
    let lc = if lane.enabled { col } else { pal::text_dim() };
    if target_is_bipolar(target) {
        let y = y_of(0.5);
        p.line_segment([pos2(env.left(), y), pos2(env.right(), y)], Stroke::new(lw(1.0), pal::graph_grid()));
    }
    // the clips, the one heard on top
    let mut clips: Vec<&AutoClip> = lane.clips.iter().filter(|c| x_of(c.end()) > env.left() && x_of(c.start) < env.right()).collect();
    clips.sort_by(|a, b| a.start.total_cmp(&b.start));
    let sel = selected(d);
    for c in &clips {
        let Some(pat) = a.pattern(c.pattern) else { continue };
        let r = Rect::from_min_max(pos2(x_of(c.start), env.top() + 1.0), pos2(x_of(c.end()), env.bottom() - 1.0));
        let on = sel == Some(c.id);
        let k = if c.muted { 0.35 } else { 1.0 };
        p.rect_filled(r, cr(3.0), lc.gamma_multiply(0.14 * k));
        let head = Rect::from_min_size(r.min, vec2(r.width(), CLIP_H - 1.0));
        let fill = crate::ui::color::blend(pal::graph(), lc, if on { 0.95 } else { 0.65 } * k);
        p.rect_filled(head, cr(3.0), fill);
        p.rect_stroke(r, cr(3.0), Stroke::new(lw(1.0), if on { pal::clip_selected() } else { lc.gamma_multiply(0.7 * k) }), egui::StrokeKind::Inside);
        // where it loops
        if c.looped && pat.len as f32 * ppb >= 4.0 {
            let mut b = c.start - c.offset.rem_euclid(pat.len) + pat.len;
            while b < c.end() - 1e-6 {
                let x = x_of(b);
                if x > env.right() {
                    break;
                }
                if x > env.left() {
                    p.line_segment([pos2(x, head.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), lc.gamma_multiply(0.45 * k)));
                }
                b += pat.len;
            }
        }
        let text = Rect::from_min_max(pos2(head.left().max(env.left()) + 4.0, head.top()), pos2(head.right() - 2.0, head.bottom()));
        if text.width() > 8.0 {
            let n = a.uses(c.pattern);
            let name = if n > 1 { format!("{}  ×{n}", pat.name) } else { pat.name.clone() };
            p.with_clip_rect(text.intersect(p.clip_rect())).text(pos2(text.left(), head.center().y), Align2::LEFT_CENTER, name, fid(10.0), crate::ui::color::polarity_text(fill));
        }
    }
    // the curve, broken where there is none (before the first clip of a lane without points)
    let curve = a.curve(lane);
    let mut runs: Vec<Vec<egui::Pos2>> = vec![Vec::new()];
    let mut x = env.left();
    while x <= env.right() {
        match (curve.at(beat_of(x)), runs.last_mut()) {
            (Some(v), Some(r)) => r.push(pos2(x, y_of(v))),
            (None, Some(r)) if !r.is_empty() => runs.push(Vec::new()),
            _ => {}
        }
        x += 2.0;
    }
    for line in runs.into_iter().filter(|l| l.len() > 1) {
        for w in line.windows(2) {
            p.add(egui::Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, env.bottom()), pos2(w[0].x, env.bottom())], lc.gamma_multiply(0.12), Stroke::NONE));
        }
        backdrop::curve(&p, Glows::Curves, line, Stroke::new(lw(1.8), lc));
    }
    let dot = |b: f64, v: f32| {
        let c = pos2(x_of(b), y_of(v));
        if c.x > env.left() - 5.0 && c.x < env.right() + 5.0 {
            p.circle(c, 4.5, pal::graph(), Stroke::new(lw(2.0), lc));
        }
    };
    let covered = |b: f64| clips.iter().any(|c| !c.muted && c.start <= b && b < c.end());
    for q in lane.points.iter().filter(|q| !covered(q.beat)) {
        dot(q.beat, q.value);
    }
    for c in clips.iter().filter(|c| !c.muted) {
        let Some(pat) = a.pattern(c.pattern) else { continue };
        // the points of every pass (while there is room to see them)
        let step = if c.looped { pat.len } else { f64::INFINITY };
        if step as f32 * ppb < 14.0 {
            continue;
        }
        let mut base = base_of(a, c, c.start);
        while base < c.end().min(beat_of(env.right())) {
            for q in &pat.points {
                let b = base + q.beat;
                if b >= c.start - 1e-9 && b <= c.end() + 1e-9 && (!c.looped || q.beat <= pat.len + 1e-9) {
                    dot(b, q.value);
                }
            }
            base += step;
        }
    }
    let px = x_of(pos);
    if px >= env.left() && px <= env.right() {
        backdrop::playhead(&p, px, env.y_range(), Stroke::new(lw(1.5), pal::playhead()));
    }
    if let Some(h) = resp.hover_pos() {
        match clip_at(a, h) {
            Some((c, true)) => {
                let edge = ((x_of(c.end()) - x_of(c.start)) * 0.25).min(7.0);
                if h.x < x_of(c.start) + edge || h.x > x_of(c.end()) - edge {
                    ui.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                resp.hint("Drag: move the clip · its ends: longer or shorter · Ctrl+drag: a linked copy · Ctrl+D: repeat · Delete · right-click: loop, name, own copy, session…");
            }
            _ => {
                resp.hint("Click: add a point · drag: move (Alt: free) · Ctrl+drag a segment: bend · right-click: delete a point, or clips · Ctrl+wheel: zoom");
            }
        }
    }
    delete
}

/// The right-click menu of a lane: its clip's, or the easing there and new clips.
fn lane_menu(d: &mut DawState, ui: &mut Ui, li: usize, id: u64, bar: f64) {
    let m = d.auto_ui.menu;
    if m.beat < 0.0 {
        // (a point was deleted: no menu)
        ui.close();
        return;
    }
    if let Some(c) = m.clip {
        clip_menu(d, ui, li, c);
        return;
    }
    if let Some((clip, i)) = m.seg {
        if let Some(pts) = points_of(&mut d.project.automation, li, clip).filter(|p| i + 1 < p.len()) {
            ui.label(RichText::new("Easing to the next point").small().color(pal::text_dim()));
            for e in crate::video::model::Ease::ALL {
                let name = if e == crate::video::model::Ease::Auto { "Curve (Ctrl+drag to bend)" } else { e.label() };
                if ui.selectable_label(pts[i].ease == e, name).clicked() {
                    pts[i].ease = e;
                    d.snap_dirty = true;
                    ui.close();
                }
            }
            if ui.button("Same easing for all segments").clicked() {
                let e = pts[i].ease;
                for q in pts.iter_mut() {
                    q.ease = e;
                }
                d.snap_dirty = true;
                ui.close();
            }
            ui.separator();
        }
    }
    let at = d.project.tempo().bar_at(m.beat).1;
    let mut new = None;
    if ui.button("New clip").hint("One bar of automation with a curve of its own").clicked() {
        new = d.add_auto_clip(id, at, bar);
        ui.close();
    }
    let pts = &d.project.automation.lanes[li].points;
    let span = pts.first().zip(pts.last()).filter(|(a, b)| b.beat > a.beat).map(|(a, b)| (a.beat, b.beat));
    let (la, lb) = (d.project.loop_start, d.project.loop_end);
    if ui.add_enabled(d.project.loop_on && lb > la, egui::Button::new("Clip of the loop region")).hint("What the lane does in the loop region, as a clip").clicked() {
        new = d.points_to_auto_clip(id, la, lb);
        ui.close();
    }
    if ui.add_enabled(span.is_some(), egui::Button::new("Clip of all points")).clicked() {
        if let Some((a, b)) = span {
            new = d.points_to_auto_clip(id, a, b);
        }
        ui.close();
    }
    let pats: Vec<(u64, String, f64)> = d.project.automation.patterns.iter().map(|p| (p.id, p.name.clone(), p.len)).collect();
    ui.add_enabled_ui(!pats.is_empty(), |ui| {
        ui.menu_button("Clip with the pattern", |ui| {
            for (pattern, name, len) in &pats {
                if ui.button(name).clicked() {
                    new = d.put_auto_clip(id, AutoClip { pattern: *pattern, start: at, len: *len, looped: true, ..Default::default() });
                    ui.close();
                }
            }
        });
    });
    if ui.add_enabled(d.auto_ui.clipboard.is_some(), egui::Button::new("Paste clip")).clicked() {
        paste(d, Some((id, m.beat)));
        ui.close();
    }
    if let Some(c) = new {
        select(d, c);
    }
}

fn clip_menu(d: &mut DawState, ui: &mut Ui, li: usize, clip: u64) {
    let a = &mut d.project.automation;
    let Some(c) = a.clip(clip).map(|c| c.1.clone()) else {
        ui.close();
        return;
    };
    let uses = a.uses(c.pattern);
    let track = a.lanes[li].target.track();
    let Some(p) = a.pattern_mut(c.pattern) else { return };
    let mut dirty = false;
    ui.horizontal(|ui| {
        ui.label("Name");
        ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(140.0));
    });
    ui.horizontal(|ui| {
        ui.label("Pattern length");
        dirty |= ui.add(egui::DragValue::new(&mut p.len).range(crate::daw::autoclip::MIN_LEN..=4096.0).speed(0.25).suffix(" beats")).hint("Where a looped clip starts over").changed();
    });
    let (mut looped, mut on) = (c.looped, !c.muted);
    if ui.checkbox(&mut looped, "Loop").hint("Start the pattern over at its end; else its last value stays").changed() | ui.checkbox(&mut on, "On").changed() {
        d.edit_auto_clip(clip, ClipEdit { looped: Some(looped), muted: Some(!on), ..Default::default() });
    }
    d.snap_dirty |= dirty;
    ui.separator();
    if ui.button("Repeat").hint("A linked copy right after it").clicked() {
        if let Some(k) = d.duplicate_auto_clip(clip) {
            select(d, k);
        }
        ui.close();
    }
    if ui.add_enabled(uses > 1, egui::Button::new("Make unique")).hint("Give this clip a curve of its own: editing it no longer changes its copies").clicked() {
        d.unlink_auto_clip(clip);
        ui.close();
    }
    if ui.button("Copy").clicked() {
        copy(d, clip);
        ui.close();
    }
    let target = d.project.automation.lanes[li].target;
    let slots: Vec<(usize, String, bool)> = track
        .and_then(|t| d.project.track(t))
        .map(|t| t.slots.iter().enumerate().filter_map(|(i, s)| s.as_ref().map(|s| (i, s.clip.name.clone(), s.auto.iter().any(|a| a.target == target && a.pattern == c.pattern)))).collect())
        .unwrap_or_default();
    ui.add_enabled_ui(!slots.is_empty(), |ui| {
        ui.menu_button("Play with a session clip", |ui| {
            for (row, name, mut has) in slots {
                if ui.checkbox(&mut has, format!("{}. {name}", row + 1)).changed() {
                    d.auto_to_slot(clip, row);
                }
            }
        });
    });
    ui.separator();
    if ui.button("Turn into points").clicked() {
        d.auto_clip_to_points(clip);
        ui.close();
    }
    if ui.button("Delete").clicked() {
        d.delete_auto_clip(clip);
        ui.close();
    }
}

fn target_is_bipolar(t: Target) -> bool {
    t.is_pan()
}

// ---------------------------------------------------------------- LFOs

/// Bitwig-style display: two cycles of the shape (or the envelope) with the current output
/// marked. `now` is (cycles, output) from the engine, or computed here.
fn lfo_display(ui: &mut Ui, l: &Lfo, now: (f64, f32)) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 70.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(6.0), pal::graph());
    let inner = r.shrink(6.0);
    let bip = l.bipolar && matches!(l.kind, Kind::Lfo | Kind::Steps) || l.kind == Kind::Expression && l.expr == Expr::Key;
    let y_of = |v: f32| inner.bottom() - v * inner.height();
    // output (−1..1 or 0..1) to 0..1
    let norm = |v: f32| if bip { 0.5 + 0.5 * v } else { v };
    if bip {
        p.line_segment([pos2(inner.left(), y_of(0.5)), pos2(inner.right(), y_of(0.5))], Stroke::new(lw(1.0), pal::graph_grid()));
    }
    let col = if l.enabled { pal::accent() } else { pal::text_dim() };
    let base = if bip { y_of(0.5) } else { inner.bottom() };
    let n = inner.width().max(2.0) as usize;
    let fill = |pts: &[egui::Pos2]| {
        for w in pts.windows(2) {
            p.add(egui::Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, base), pos2(w[0].x, base)], col.gamma_multiply(0.15), Stroke::NONE));
        }
        backdrop::curve(&p, Glows::Curves, pts.to_vec(), Stroke::new(lw(2.0), col));
    };
    match l.kind {
        Kind::Lfo | Kind::Steps => {
            let len = if l.kind == Kind::Steps { l.steps.len().max(1) as f64 } else { 1.0 };
            let cycles = 2.0 * len;
            let start = (now.0 / len).floor() * len;
            let pts: Vec<egui::Pos2> = (0..=n).map(|i| pos2(inner.left() + i as f32, y_of(l.cyclic_at(start + cycles * i as f64 / n as f64)))).collect();
            fill(&pts);
            let x = inner.left() + ((now.0 - start) / cycles) as f32 * inner.width();
            p.line_segment([pos2(x, inner.top()), pos2(x, inner.bottom())], Stroke::new(lw(1.0), col.gamma_multiply(0.4)));
            p.circle_filled(pos2(x, y_of(norm(now.1))), 4.0, pal::handle());
        }
        Kind::Envelope => {
            // attack, decay, a sustain stretch, release, on a shared time scale
            let (a, d, r) = (l.attack.max(0.001), l.decay.max(0.001), l.release.max(0.001));
            let hold = (a + d + r) * 0.5;
            let total = a + d + hold + r;
            let mut pts = vec![pos2(inner.left(), y_of(0.0))];
            for i in 0..=n {
                let t = total * i as f32 / n as f32;
                let v = if t < a {
                    t / a
                } else if t < a + d {
                    let x = (t - a) / d;
                    l.sustain + (1.0 - l.sustain) * (1.0 - x) * (1.0 - x)
                } else if t < a + d + hold {
                    l.sustain
                } else {
                    let x = ((t - a - d - hold) / r).min(1.0);
                    l.sustain * (1.0 - x) * (1.0 - x)
                };
                pts.push(pos2(inner.left() + i as f32, y_of(v)));
            }
            fill(&pts);
            p.line_segment([pos2(inner.left(), y_of(now.1)), pos2(inner.right(), y_of(now.1))], Stroke::new(lw(1.0), pal::handle().gamma_multiply(0.6)));
        }
        Kind::Expression => {
            let v = norm(now.1);
            let bar = Rect::from_min_max(pos2(inner.left(), y_of(v.max(if bip { 0.5 } else { 0.0 }))), pos2(inner.right(), y_of(v.min(if bip { 0.5 } else { 1.0 }).min(v.max(0.0)))));
            p.rect_filled(Rect::from_x_y_ranges(inner.x_range(), bar.y_range()), cr(3.0), col.gamma_multiply(0.5));
            p.text(inner.center(), Align2::CENTER_CENTER, l.expr.label(), fid(13.0), pal::text());
        }
    }
    let tag = match (l.kind, l.trigger) {
        (Kind::Lfo | Kind::Steps, Trigger::Free) => if l.bipolar { "±" } else { "+" },
        (Kind::Lfo | Kind::Steps, Trigger::Note) => "note",
        (Kind::Lfo | Kind::Steps, Trigger::Single) => "1×",
        _ => "",
    };
    p.text(r.right_top() + vec2(-6.0, 4.0), Align2::RIGHT_TOP, tag, fid(11.0), pal::text_dim());
}

/// Step editor: drag across the bars to draw values.
fn steps_editor(ui: &mut Ui, steps: &mut [f32], bipolar: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click_and_drag());
    let mut changed = false;
    let n = steps.len().max(1);
    let w = r.width() / n as f32;
    if resp.dragged() || resp.clicked() {
        if let Some(pt) = resp.interact_pointer_pos() {
            let k = (((pt.x - r.left()) / w) as usize).min(n - 1);
            steps[k] = ((r.bottom() - pt.y) / r.height()).clamp(0.0, 1.0);
            changed = true;
        }
    }
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    let mid = if bipolar { r.center().y } else { r.bottom() };
    for (k, v) in steps.iter().enumerate() {
        let x0 = r.left() + k as f32 * w + 1.0;
        let y = r.bottom() - v * r.height();
        p.rect_filled(Rect::from_x_y_ranges(x0..=x0 + w - 2.0, y.min(mid)..=y.max(mid).max(y + 2.0)), cr(2.0), if k % 4 == 0 { pal::accent() } else { pal::accent().gamma_multiply(0.7) });
    }
    resp.hint("Drag to draw the steps");
    changed
}

/// A knob for an f32.
fn knob32(ui: &mut Ui, v: &mut f32, min: f64, max: f64, default: f64, log: bool, label: &str, fmt: impl Fn(f64) -> String) -> bool {
    let mut x = *v as f64;
    let c = widgets::knob(ui, &mut x, min, max, default, log, label, fmt).changed();
    if c {
        *v = x as f32;
    }
    c
}

fn secs_text(v: f64) -> String {
    if v < 1.0 { format!("{:.0} ms", v * 1000.0) } else { format!("{v:.2} s") }
}

/// Bipolar amount slider: fills from the centre.
fn amount_bar(ui: &mut Ui, v: &mut f32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().min(140.0), 16.0), Sense::click_and_drag());
    let mut changed = false;
    if resp.dragged() || resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            *v = (((p.x - r.left()) / r.width()) * 2.0 - 1.0).clamp(-1.0, 1.0);
            changed = true;
        }
    }
    if resp.double_clicked() {
        *v = 0.0;
        changed = true;
    }
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(3.0), pal::graph());
    let cx = r.center().x;
    let x = cx + *v * r.width() * 0.5;
    let fill = Rect::from_x_y_ranges(cx.min(x)..=cx.max(x), r.top() + 2.0..=r.bottom() - 2.0);
    p.rect_filled(fill, cr(2.0), if *v >= 0.0 { pal::wave() } else { pal::target() });
    p.line_segment([pos2(cx, r.top()), pos2(cx, r.bottom())], Stroke::new(lw(1.0), pal::text_dim()));
    p.text(r.center(), Align2::CENTER_CENTER, format!("{:+.0}%", *v * 100.0), fid(10.0), pal::text());
    resp.hint("Amount: drag (double-click resets)");
    changed
}

fn lfos(d: &mut DawState, ui: &mut Ui) {
    widgets::section(ui, "Modulators");
    if d.project.automation.lfos.is_empty() {
        ui.label(RichText::new("Add a modulator (LFO, note LFO, ADSR, steps, velocity…), then route it to a volume, a pan or a plugin parameter.").small().color(pal::text_dim()));
        return;
    }
    let tracks: Vec<(u64, String)> = d.project.tracks.iter().map(|t| (t.id, t.name.clone())).collect();
    let out = d.project.automation.out.0.clone();
    let beat = d.position_beats();
    let secs = ui.input(|i| i.time);
    let mut filter = std::mem::take(&mut d.auto_ui.filter);
    let mut remove = None;
    let mut changed = false;
    let lfo_ids: Vec<u64> = d.project.automation.lfos.iter().map(|l| l.id).collect();
    for lid in lfo_ids {
        // targets menu needs the project; pick the target first, then edit the LFO
        let mut new_route = None;
        ui.push_id(("lfo", lid), |ui| {
            widgets::card(ui, |ui| {
                let li = d.project.automation.lfos.iter().position(|l| l.id == lid).unwrap_or(0);
                {
                    let l = &mut d.project.automation.lfos[li];
                    ui.horizontal(|ui| {
                        changed |= ui.checkbox(&mut l.enabled, "").changed();
                        ui.add(egui::TextEdit::singleline(&mut l.name).desired_width(110.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Delete").clicked() {
                                remove = Some(lid);
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        for k in Kind::ALL {
                            if ui.add(egui::Button::new(RichText::new(k.label()).small()).selected(l.kind == k)).clicked() {
                                l.kind = k;
                                changed = true;
                            }
                        }
                    });
                    // the engine's output when it has run this modulator; the free shape otherwise
                    let engine = out.get(lid);
                    let now = engine.unwrap_or_else(|| {
                        let c = l.cycles(beat, secs);
                        (c, if l.kind.uses_notes(l.trigger) { 0.0 } else { l.value(beat, secs) })
                    });
                    lfo_display(ui, l, now);
                    changed |= modulator_controls(ui, l, &tracks);
                }
                // routes
                ui.label(RichText::new("Modulates").small().strong().color(pal::accent()));
                let routes = d.project.automation.lfos[li].routes.clone();
                let mut del = None;
                for (ri, r) in routes.iter().enumerate() {
                    let label = target_label(&d.project, r.target);
                    let has_lane = d.project.automation.lane_for(r.target).is_some();
                    let col = track_col(&d.project, r.target);
                    let route = &mut d.project.automation.lfos[li].routes[ri];
                    ui.horizontal(|ui| {
                        ui.add_sized([110.0, 16.0], egui::Label::new(RichText::new(label).small().color(col)).truncate());
                        changed |= amount_bar(ui, &mut route.amount);
                        if ui.small_button("x").hint("Remove this routing").clicked() {
                            del = Some(ri);
                        }
                    });
                    if matches!(route.target, Target::Param { .. }) && !has_lane {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Centre").small().color(pal::text_dim()));
                            changed |= ui.add(egui::Slider::new(&mut route.base, 0.0..=1.0).show_value(false)).hint("The parameter's value the LFO swings around").changed();
                        });
                    }
                }
                if let Some(ri) = del {
                    d.project.automation.lfos[li].routes.remove(ri);
                    changed = true;
                }
                ui.menu_button("+ Modulate…", |ui| {
                    if let Some(t) = target_menu(ui, &d.project, &mut filter) {
                        new_route = Some(t);
                    }
                });
                if let Some(t) = new_route {
                    let base = d.project.target_base(t).unwrap_or(0.5);
                    let l = &mut d.project.automation.lfos[li];
                    if !l.routes.iter().any(|r| r.target == t) {
                        l.routes.push(Route { target: t, amount: 0.25, base });
                        changed = true;
                    }
                }
            });
        });
        ui.add_space(4.0);
    }
    d.auto_ui.filter = filter;
    if let Some(id) = remove {
        d.project.automation.lfos.retain(|l| l.id != id);
        changed = true;
    }
    if changed {
        d.snap_dirty = true;
    }
    // the displays move
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

/// The controls of one modulator, by kind.
fn modulator_controls(ui: &mut Ui, l: &mut Lfo, tracks: &[(u64, String)]) -> bool {
    let mut changed = false;
    let cyclic = matches!(l.kind, Kind::Lfo | Kind::Steps);
    if l.kind == Kind::Lfo {
        ui.horizontal_wrapped(|ui| {
            for s in Shape::ALL {
                let short = match s {
                    Shape::Sine => "Sine",
                    Shape::Triangle => "Tri",
                    Shape::SawUp => "Saw+",
                    Shape::SawDown => "Saw-",
                    Shape::Square => "Pulse",
                    Shape::Random => "S&H",
                    Shape::Smooth => "Drift",
                };
                if ui.add(egui::Button::new(RichText::new(short).small()).selected(l.shape == s)).hint(s.label()).clicked() {
                    l.shape = s;
                    changed = true;
                }
            }
        });
    }
    if l.kind == Kind::Steps {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} steps", l.steps.len())).small().color(pal::text_dim()));
            if ui.small_button("-").clicked() && l.steps.len() > 1 {
                l.steps.pop();
                changed = true;
            }
            if ui.small_button("+").clicked() && l.steps.len() < 32 {
                l.steps.push(l.steps.last().copied().unwrap_or(0.5));
                changed = true;
            }
        });
        changed |= steps_editor(ui, &mut l.steps, l.bipolar);
    }
    if l.kind == Kind::Expression {
        ui.horizontal(|ui| {
            for e in Expr::ALL {
                if ui.add(egui::Button::new(RichText::new(e.label()).small()).selected(l.expr == e)).clicked() {
                    l.expr = e;
                    changed = true;
                }
            }
        });
    }
    if cyclic {
        ui.horizontal(|ui| {
            changed |= ui.toggle_value(&mut l.sync, "Sync").hint("Lock the rate to the song's tempo").changed();
            changed |= ui.toggle_value(&mut l.bipolar, "Bipolar").hint("Swing both ways around the target's value (off: only adds)").changed();
            ui.separator();
            for t in Trigger::ALL {
                let help = match t {
                    Trigger::Free => "Runs along the song: the same at every play",
                    Trigger::Note => "Restarts on every note of its source",
                    Trigger::Single => "Plays one cycle per note, then holds",
                };
                if ui.add(egui::Button::new(RichText::new(t.label()).small()).selected(l.trigger == t)).hint(help).clicked() {
                    l.trigger = t;
                    changed = true;
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let what = if l.kind == Kind::Steps { "Step" } else { "Rate" };
            if l.sync {
                let cur = SYNC_RATES.iter().min_by(|a, b| (a.0 - l.beats).abs().total_cmp(&(b.0 - l.beats).abs())).map(|r| r.1).unwrap_or("?");
                ui.vertical(|ui| {
                    ui.label(RichText::new(what).small().color(pal::text_dim()));
                    egui::ComboBox::from_id_salt("rate").width(70.0).selected_text(cur).show_ui(ui, |ui| {
                        for (b, n) in SYNC_RATES {
                            if ui.selectable_label((l.beats - b).abs() < 1e-9, n).clicked() {
                                l.beats = b;
                                changed = true;
                            }
                        }
                    });
                });
            } else {
                changed |= knob32(ui, &mut l.hz, 0.01, 40.0, 1.0, true, what, |v| format!("{v:.2} Hz"));
            }
            changed |= knob32(ui, &mut l.phase, 0.0, 1.0, 0.0, false, "Phase", |v| format!("{:.0}°", v * 360.0));
            if l.kind == Kind::Lfo && matches!(l.shape, Shape::Square | Shape::Triangle) {
                changed |= knob32(ui, &mut l.skew, 0.01, 0.99, 0.5, false, if l.shape == Shape::Square { "Width" } else { "Skew" }, |v| format!("{:.0}%", v * 100.0));
            }
            if l.kind == Kind::Steps {
                changed |= knob32(ui, &mut l.glide, 0.0, 1.0, 0.0, false, "Glide", |v| format!("{:.0}%", v * 100.0));
            }
            if l.trigger != Trigger::Free {
                let unit = if l.sync { "b" } else { "s" };
                changed |= knob32(ui, &mut l.delay, 0.0, if l.sync { 8.0 } else { 4.0 }, 0.0, false, "Delay", move |v| format!("{v:.2} {unit}"));
                changed |= knob32(ui, &mut l.fade, 0.0, if l.sync { 8.0 } else { 4.0 }, 0.0, false, "Fade in", move |v| format!("{v:.2} {unit}"));
            }
        });
    }
    if l.kind == Kind::Envelope {
        ui.horizontal_wrapped(|ui| {
            changed |= knob32(ui, &mut l.attack, 0.001, 10.0, 0.01, true, "Attack", secs_text);
            changed |= knob32(ui, &mut l.decay, 0.001, 10.0, 0.3, true, "Decay", secs_text);
            changed |= knob32(ui, &mut l.sustain, 0.0, 1.0, 0.6, false, "Sustain", |v| format!("{:.0}%", v * 100.0));
            changed |= knob32(ui, &mut l.release, 0.001, 10.0, 0.3, true, "Release", secs_text);
        });
    }
    if l.kind.uses_notes(l.trigger) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Notes from").small().color(pal::text_dim()));
            let cur = match l.source {
                None => "Its targets' tracks".to_string(),
                Some(id) => tracks.iter().find(|t| t.0 == id).map(|t| t.1.clone()).unwrap_or_else(|| "?".into()),
            };
            egui::ComboBox::from_id_salt("src").width(130.0).selected_text(cur).show_ui(ui, |ui| {
                if ui.selectable_label(l.source.is_none(), "Its targets' tracks").hint("The tracks it modulates (every track when it only modulates the master)").clicked() {
                    l.source = None;
                    changed = true;
                }
                for (id, name) in tracks {
                    if ui.selectable_label(l.source == Some(*id), name).clicked() {
                        l.source = Some(*id);
                        changed = true;
                    }
                }
            });
        });
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    fn frame(ctx: &egui::Context, d: &mut DawState, id: u64, t: f64, events: Vec<Event>) -> Rect {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 200.0))), time: Some(t), events, ..Default::default() };
        let r = Rect::from_min_size(pos2(10.0, 10.0), vec2(700.0, LANE_H));
        let header = Rect::from_min_size(r.min, vec2(HEADER_W, r.height()));
        let env = Rect::from_min_max(pos2(r.left() + HEADER_W + 4.0, r.top()), r.max);
        let view = LaneView { view_beat: d.auto_ui.view_beat, px_per_beat: d.auto_ui.px_per_beat, snap: d.auto_ui.snap, own_wheel: true, veil: 1.0 };
        let _ = ctx.run_ui(input, |ui| {
            lane(d, ui, id, header, env, view);
        });
        env
    }

    /// The window keeps its size: its contents never ask for more room than it has (wide
    /// layout with modulators beside the lanes, and the narrow one).
    #[test]
    fn window_keeps_its_size() {
        for w in [1100.0, 600.0] {
            let mut d = DawState::new();
            let tid = d.project.tracks[0].id;
            add_lane(&mut d, Target::TrackVolume(tid));
            let ctx = egui::Context::default();
            let mut sizes = Vec::new();
            for f in 0..40 {
                let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(f as f64 / 60.0), ..Default::default() };
                let _ = ctx.run_ui(input, |ui| {
                    let r = egui::Window::new("Automation").default_rect(Rect::from_min_size(pos2(10.0, 10.0), vec2(w, 400.0))).resizable(true).show(ui.ctx(), |ui| {
                        ui.set_min_size(vec2(260.0, 120.0));
                        view(&mut d, ui)
                    });
                    sizes.push(r.unwrap().response.rect.size());
                });
            }
            assert!((sizes[2].x - sizes[39].x).abs() < 0.5 && (sizes[2].y - sizes[39].y).abs() < 0.5, "width {w}: {:?} -> {:?}", sizes[2], sizes[39]);
        }
    }

    fn gesture(ctx: &egui::Context, d: &mut DawState, id: u64, t: &mut f64, from: egui::Pos2, to: egui::Pos2, button: PointerButton, mods: egui::Modifiers) {
        let mut evs = vec![vec![Event::ModifiersChanged(mods), Event::PointerMoved(from)], vec![Event::PointerButton { pos: from, button, pressed: true, modifiers: mods }]];
        for i in 1..=5 {
            evs.push(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 5.0))]);
        }
        evs.push(vec![Event::PointerButton { pos: to, button, pressed: false, modifiers: mods }]);
        evs.push(vec![Event::ModifiersChanged(Default::default())]);
        for e in evs {
            *t += 1.0 / 60.0;
            frame(ctx, d, id, *t, e);
        }
    }

    /// Clips on a lane: points inside one go into its pattern (seen in every copy and pass),
    /// the header moves it, its ends resize it, Ctrl+drag leaves a linked copy.
    #[test]
    fn clip_editing() {
        let mut d = DawState::new();
        let tid = d.project.tracks[0].id;
        add_lane(&mut d, Target::TrackVolume(tid));
        let id = d.project.automation.lanes[0].id;
        (d.auto_ui.px_per_beat, d.auto_ui.snap) = (30.0, 1.0);
        let c = d.add_auto_clip(id, 2.0, 4.0).unwrap();
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let env = frame(&ctx, &mut d, id, t, vec![]);
        let at = |beat: f64, v: f32| pos2(env.left() + beat as f32 * 30.0, env.bottom() - 4.0 - v * (env.height() - 8.0 - CLIP_H));
        let head = |beat: f64| pos2(env.left() + beat as f32 * 30.0, env.top() + 6.0);
        let k = |d: &DawState, c: u64| d.project.automation.clip(c).map(|c| (c.1.start, c.1.len, c.1.offset)).unwrap();
        let none = egui::Modifiers::default();
        // a point inside it: in the pattern, not among the lane's points
        gesture(&ctx, &mut d, id, &mut t, at(4.0, 0.2), at(5.0, 1.0), PointerButton::Primary, none);
        let a = &d.project.automation;
        assert_eq!((a.lanes[0].points.len(), a.patterns[0].points.len()), (1, 2));
        assert_eq!((a.patterns[0].points[1].beat, a.patterns[0].points[1].value), (3.0, 1.0));
        // its right end: longer, so it loops; a point in the second pass is the same one
        gesture(&ctx, &mut d, id, &mut t, head(5.95), head(10.0), PointerButton::Primary, none);
        assert_eq!(k(&d, c), (2.0, 8.0, 0.0));
        gesture(&ctx, &mut d, id, &mut t, at(9.0, 1.0), at(8.0, 0.5), PointerButton::Primary, none);
        assert_eq!(d.project.automation.patterns[0].points[1].beat, 2.0);
        // its left end keeps the curve in place
        gesture(&ctx, &mut d, id, &mut t, head(2.05), head(3.0), PointerButton::Primary, none);
        assert_eq!(k(&d, c), (3.0, 7.0, 1.0));
        gesture(&ctx, &mut d, id, &mut t, head(6.0), head(7.0), PointerButton::Primary, none);
        assert_eq!(k(&d, c), (4.0, 7.0, 1.0));
        assert_eq!(selected(&d), Some(c));
        // a click on the header moves nothing
        gesture(&ctx, &mut d, id, &mut t, head(6.4), head(6.4), PointerButton::Primary, none);
        assert_eq!(k(&d, c).0, 4.0);
        gesture(&ctx, &mut d, id, &mut t, head(6.0), head(13.0), PointerButton::Primary, egui::Modifiers::COMMAND);
        let l = &d.project.automation.lanes[0];
        assert_eq!((l.clips.len(), l.clips[1].start, l.clips[1].pattern), (2, 11.0, l.clips[0].pattern));
        // copy and paste where the pointer is
        copy(&mut d, c);
        paste(&mut d, Some((id, 20.3)));
        let l = &d.project.automation.lanes[0];
        assert_eq!((l.clips.len(), l.clips[2].start.floor()), (3, 20.0));
        // once a clip of the song is selected, the keys mean that one
        d.selected_clip = Some(1);
        assert_eq!(selected(&d), None);
    }

    /// Click adds a point (and drags it), dragging a point moves it with snapping, Ctrl+drag
    /// bends a segment, right-click deletes.
    #[test]
    fn lane_editing() {
        let mut d = DawState::new();
        let tid = d.project.tracks[0].id;
        add_lane(&mut d, Target::TrackVolume(tid));
        let id = d.project.automation.lanes[0].id;
        d.auto_ui.px_per_beat = 40.0;
        d.auto_ui.snap = 1.0;
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let env = frame(&ctx, &mut d, id, t, vec![]);
        let at = |beat: f64, v: f32| pos2(env.left() + beat as f32 * 40.0, env.bottom() - 4.0 - v * (env.height() - 8.0));
        // add at beat 4, value 1 (a plain click)
        gesture(&ctx, &mut d, id, &mut t, at(4.1, 1.0), at(4.1, 1.0), PointerButton::Primary, Default::default());
        let pts = &d.project.automation.lanes[0].points;
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[1].beat, 4.0);
        assert!((pts[1].value - 1.0).abs() < 0.02, "{pts:?}");
        // drag it to beat ~8, value 0.25 (snapped to 8)
        gesture(&ctx, &mut d, id, &mut t, at(4.0, 1.0), at(7.8, 0.25), PointerButton::Primary, Default::default());
        let pts = &d.project.automation.lanes[0].points;
        assert_eq!(pts.len(), 2, "dragging must not add points");
        assert_eq!(pts[1].beat, 8.0);
        assert!((pts[1].value - 0.25).abs() < 0.03, "{pts:?}");
        // ctrl+drag the segment up bends it (value at the middle rises above the line)
        let v0 = d.project.automation.lanes[0].points[0].value;
        let mid_line = (v0 + 0.25) / 2.0;
        gesture(&ctx, &mut d, id, &mut t, at(4.0, mid_line), at(4.0, mid_line.max(0.25) + 0.2), PointerButton::Primary, egui::Modifiers::COMMAND);
        let pts = d.project.automation.lanes[0].points.clone();
        assert_eq!(pts.len(), 2, "bending must not add points");
        assert!(envelope(&pts, 4.0).unwrap() > mid_line + 0.05, "bent: {pts:?}");
        // right-click deletes the point
        gesture(&ctx, &mut d, id, &mut t, at(8.0, 0.25), at(8.0, 0.25), PointerButton::Secondary, Default::default());
        assert_eq!(d.project.automation.lanes[0].points.len(), 1);
    }

    /// The wheel scrolls through the lanes (more lanes than fit in the window).
    #[test]
    fn wheel_scrolls_the_lanes() {
        let mut d = DawState::new();
        for _ in 0..3 {
            d.project.add_track(crate::daw::project::TrackKind::Instrument, "x");
        }
        let ids: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
        for t in ids {
            add_lane(&mut d, Target::TrackVolume(t));
            add_lane(&mut d, Target::TrackPan(t));
        }
        let ctx = egui::Context::default();
        let mut tops = Vec::new();
        for f in 0..30 {
            let mut events = vec![Event::PointerMoved(pos2(500.0, 250.0))];
            if (5..15).contains(&f) {
                events.push(Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -60.0), modifiers: Default::default(), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel });
            }
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(f as f64 / 60.0), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                egui::Window::new("Automation").default_rect(Rect::from_min_size(pos2(10.0, 10.0), vec2(1100.0, 400.0))).resizable(true).show(ui.ctx(), |ui| view(&mut d, ui));
            });
            tops.push(ctx.data(|m| m.get_temp::<f32>(egui::Id::NULL.with("auto_scroll"))).unwrap_or(0.0));
        }
        assert!(tops[29] > 50.0, "scrolled: {tops:?}");
        // Shift+wheel over a lane moves through time
        let before = d.auto_ui.view_beat;
        for f in 30..40 {
            let shift = egui::Modifiers::SHIFT;
            let events = vec![Event::ModifiersChanged(shift), Event::PointerMoved(pos2(600.0, 200.0)), Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -60.0), modifiers: shift, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel }];
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(f as f64 / 60.0), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                egui::Window::new("Automation").default_rect(Rect::from_min_size(pos2(10.0, 10.0), vec2(1100.0, 400.0))).resizable(true).show(ui.ctx(), |ui| view(&mut d, ui));
            });
        }
        assert!(d.auto_ui.view_beat > before + 1.0, "time moved: {before} -> {}", d.auto_ui.view_beat);
    }
}
