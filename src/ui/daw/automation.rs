//! Automation window: breakpoint lanes (left) and LFO modulators (right).
//!
//! Lanes: click empty space to add a point (keep the button down to drag it), drag a point
//! to move it (Alt: no snapping), Ctrl+drag a segment to bend it, right-click a point to
//! delete it. LFOs route to any target with a bipolar amount.

use super::track_color;
use crate::app::App;
use crate::daw::automation::*;
use crate::daw::project::{InstKind, Project};
use crate::daw::DawState;
use crate::ui::theme::*;
use crate::ui::widgets;
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Ui};

const HEADER_W: f32 = 180.0;
const LANE_H: f32 = 84.0;
const LFO_W: f32 = 300.0;

/// State of the automation window.
pub struct AutoUi {
    pub view_beat: f64,
    pub px_per_beat: f32,
    pub snap: f64,
    /// (lane id, point index) being dragged, or (lane id, segment) being bent.
    pub drag: Option<(u64, usize, bool)>,
    pub filter: String,
}

impl Default for AutoUi {
    fn default() -> Self {
        Self { view_beat: 0.0, px_per_beat: 24.0, snap: 0.25, drag: None, filter: String::new() }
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
    }
}

fn value_text(t: Target, v: f32) -> String {
    match t {
        Target::MasterVolume | Target::TrackVolume(_) | Target::SlotVolume(..) => {
            let g = norm_to_vol(v);
            if g <= 1e-5 { "-inf dB".into() } else { format!("{:+.1} dB", 20.0 * g.log10()) }
        }
        Target::TrackPan(_) | Target::SlotPan(..) => {
            let p = norm_to_pan(v);
            if p.abs() < 0.01 { "C".into() } else if p < 0.0 { format!("L{:.0}", -p * 100.0) } else { format!("R{:.0}", p * 100.0) }
        }
        Target::Param { .. } => format!("{:.0}%", v * 100.0),
    }
}

fn track_col(p: &Project, t: Target) -> Color32 {
    t.track().and_then(|id| p.track(id)).map(|t| track_color(t.color)).unwrap_or(ACCENT)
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
            if ui.button("Volume").clicked() {
                out = Some(Target::TrackVolume(t.id));
                ui.close();
            }
            if ui.button("Pan").clicked() {
                out = Some(Target::TrackPan(t.id));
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
            for fx in &t.fx {
                ui.menu_button(format!("FX: {}", fx.name), |ui| {
                    ui.add(egui::TextEdit::singleline(filter).hint_text("filter…"));
                    if let Some(x) = param_entries(ui, &fx.plugin, filter, |i| Target::Param { track: Some(t.id), plugin: fx.id, index: i }) {
                        out = Some(x);
                    }
                });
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

// ---------------------------------------------------------------- window

pub fn view(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    ui.horizontal(|ui| {
        let mut filter = std::mem::take(&mut d.auto_ui.filter);
        ui.menu_button("+ Automation lane", |ui| {
            if let Some(t) = target_menu(ui, &d.project, &mut filter) {
                add_lane(d, t);
            }
        });
        if ui.button("+ LFO").on_hover_text("A modulator: route it to any number of targets").clicked() {
            let a = &mut d.project.automation;
            let id = a.new_id();
            let n = a.lfos.len() + 1;
            a.lfos.push(Lfo { id, name: format!("LFO {n}"), ..Default::default() });
        }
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
    let avail = ui.available_size();
    if avail.x > 760.0 {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(avail.x - LFO_W - 12.0);
                egui::ScrollArea::vertical().id_salt("auto_lanes").auto_shrink([false, false]).show(ui, |ui| lanes(d, ui));
            });
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(LFO_W);
                egui::ScrollArea::vertical().id_salt("auto_lfos").auto_shrink([false, false]).show(ui, |ui| lfos(d, ui));
            });
        });
    } else {
        // narrow: LFOs below the lanes
        egui::ScrollArea::vertical().id_salt("auto_all").auto_shrink([false, false]).show(ui, |ui| {
            lanes(d, ui);
            lfos(d, ui);
        });
    }
}

pub fn add_lane(d: &mut DawState, t: Target) {
    if d.project.automation.lane_for(t).is_some() {
        return;
    }
    let v = d.project.target_base(t).unwrap_or(0.5);
    let a = &mut d.project.automation;
    let id = a.new_id();
    a.lanes.push(Lane { id, target: t, enabled: true, points: vec![Point { beat: 0.0, value: v, curve: 0.0 }] });
    d.snap_dirty = true;
}

fn lanes(d: &mut DawState, ui: &mut Ui) {
    if d.project.automation.lanes.is_empty() {
        ui.label(RichText::new("No automation yet. Add a lane for a volume, a pan or any plugin parameter.").color(TEXT_DIM));
        return;
    }
    let ids: Vec<u64> = d.project.automation.lanes.iter().map(|l| l.id).collect();
    let mut remove = None;
    for id in ids {
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, LANE_H), Sense::hover());
        if lane(d, ui, id, rect) {
            remove = Some(id);
        }
        ui.add_space(4.0);
    }
    if let Some(id) = remove {
        d.project.automation.lanes.retain(|l| l.id != id);
        d.snap_dirty = true;
    }
}

/// One lane (header + envelope) in `rect`. Returns true when it should be deleted.
pub fn lane(d: &mut DawState, ui: &mut Ui, id: u64, rect: Rect) -> bool {
    let Some(li) = d.project.automation.lanes.iter().position(|l| l.id == id) else { return false };
    let target = d.project.automation.lanes[li].target;
    let col = track_col(&d.project, target);
    let label = target_label(&d.project, target);
    let header = Rect::from_min_size(rect.min, vec2(HEADER_W, rect.height()));
    let env = Rect::from_min_max(pos2(rect.left() + HEADER_W + 4.0, rect.top()), rect.max);
    let pos = d.position_beats();
    // header
    let mut delete = false;
    {
        let p = ui.painter_at(header);
        p.rect_filled(header, 4.0, BG_RAISED);
        p.rect_filled(Rect::from_min_size(header.min, vec2(4.0, header.height())), 2.0, col);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(header.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::top_down(egui::Align::Min)));
        child.add(egui::Label::new(RichText::new(&label).strong().color(col)).truncate());
        let snapv = d.engine.shared.is_playing().then(|| d.project.automation.lanes[li].points.as_slice()).and_then(|pts| envelope(pts, pos));
        let lane = &mut d.project.automation.lanes[li];
        let now = snapv.or_else(|| envelope(&lane.points, pos)).unwrap_or(0.0);
        child.label(RichText::new(value_text(target, now)).monospace().color(TEXT_DIM));
        child.horizontal(|ui| {
            if ui.checkbox(&mut lane.enabled, "On").changed() {
                d.snap_dirty = true;
            }
            if ui.small_button("Delete").clicked() {
                delete = true;
            }
        });
    }
    // envelope
    let resp = ui.interact(env, ui.scope_id().with(("auto_env", id)), Sense::click_and_drag());
    let ppb = d.auto_ui.px_per_beat;
    let vb = d.auto_ui.view_beat;
    let x_of = |b: f64| env.left() + ((b - vb) as f32) * ppb;
    let beat_of = |x: f32| vb + ((x - env.left()) / ppb) as f64;
    let y_of = |v: f32| env.bottom() - 4.0 - v.clamp(0.0, 1.0) * (env.height() - 8.0);
    let val_of = |y: f32| ((env.bottom() - 4.0 - y) / (env.height() - 8.0)).clamp(0.0, 1.0);
    // wheel: Ctrl zooms, otherwise scrolls time when hovered with Shift
    if resp.hovered() {
        let (zoom, scroll, shift, hp) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta, i.modifiers.shift, i.pointer.hover_pos()));
        if zoom != 1.0 {
            let ax = hp.map(|p| p.x - env.left()).unwrap_or(0.0);
            super::arrange::zoom_time_at(&mut d.auto_ui.view_beat, &mut d.auto_ui.px_per_beat, zoom, ax, 2.0, 400.0);
        } else if shift && scroll.y != 0.0 {
            d.auto_ui.view_beat = (d.auto_ui.view_beat - (scroll.y / ppb) as f64).max(0.0);
        }
    }
    let alt = ui.input(|i| i.modifiers.alt);
    let ctrl = ui.input(|i| i.modifiers.command);
    let snap = if alt { 0.0 } else { d.auto_ui.snap };
    let lane = &mut d.project.automation.lanes[li];
    let hit = |pts: &[Point], p: egui::Pos2| pts.iter().position(|q| (pos2(x_of(q.beat), y_of(q.value)) - p).length() < 7.0);
    // press: hit-test at the press position
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            if let Some(i) = hit(&lane.points, p) {
                d.auto_ui.drag = Some((id, i, false));
            } else if ctrl {
                let b = beat_of(p.x);
                let seg = lane.points.partition_point(|q| q.beat <= b);
                if seg > 0 && seg < lane.points.len() {
                    d.auto_ui.drag = Some((id, seg - 1, true));
                }
            } else {
                let b = super::snap_beat(beat_of(p.x), snap).max(0.0);
                lane.points.push(Point { beat: b, value: val_of(p.y), curve: 0.0 });
                lane.sort();
                let i = lane.points.iter().position(|q| q.beat == b).unwrap_or(0);
                d.auto_ui.drag = Some((id, i, false));
            }
            d.snap_dirty = true;
        }
    }
    if let Some((lid, i, bend_seg)) = d.auto_ui.drag {
        if lid == id {
            if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                if bend_seg {
                    if let (Some(a), Some(b)) = (lane.points.get(i).copied(), lane.points.get(i + 1).copied()) {
                        // drag up/down bends: the segment's value at the pointer's beat follows
                        let t = (((beat_of(p.x) - a.beat) / (b.beat - a.beat).max(1e-9)) as f32).clamp(0.05, 0.95);
                        let want = ((val_of(p.y) - a.value) / (b.value - a.value)).clamp(0.01, 0.99);
                        if (b.value - a.value).abs() > 1e-4 {
                            // t^(1+4c) = want  ->  c = (ln want / ln t - 1) / 4, mirrored for c < 0
                            let c = if want <= t { (want.ln() / t.ln() - 1.0) / 4.0 } else { -(((1.0 - want).ln() / (1.0 - t).ln()) - 1.0) / 4.0 };
                            lane.points[i].curve = c.clamp(-1.0, 1.0);
                        }
                    }
                } else if i < lane.points.len() {
                    let b = super::snap_beat(beat_of(p.x), snap).max(0.0);
                    let v = val_of(p.y);
                    let moved = Point { beat: b, value: v, curve: lane.points[i].curve };
                    lane.points[i] = moved;
                    lane.sort();
                    let ni = lane.points.iter().position(|q| *q == moved).unwrap_or(i);
                    d.auto_ui.drag = Some((id, ni, false));
                }
                d.snap_dirty = true;
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                d.auto_ui.drag = None;
            }
        }
    }
    if resp.secondary_clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            if let Some(i) = hit(&lane.points, p) {
                if lane.points.len() > 1 {
                    lane.points.remove(i);
                    d.snap_dirty = true;
                }
            }
        }
    }
    // draw
    let p = ui.painter_at(env);
    p.rect_filled(env, 4.0, BG_DEEP);
    let bpb = d.project.beats_per_bar.max(1) as f64;
    let first = vb.floor() as i64;
    let last = beat_of(env.right()).ceil() as i64;
    if ppb >= 4.0 || (last - first) < 2000 {
        for b in first..=last {
            let x = x_of(b as f64);
            let bar = b as f64 % bpb == 0.0;
            if bar || ppb > 10.0 {
                p.line_segment([pos2(x, env.top()), pos2(x, env.bottom())], Stroke::new(1.0, if bar { Color32::from_rgb(60, 62, 78) } else { Color32::from_rgb(36, 38, 48) }));
            }
        }
    }
    let lane = &d.project.automation.lanes[li];
    let mid = if target_is_bipolar(target) { Some(y_of(0.5)) } else { None };
    if let Some(y) = mid {
        p.line_segment([pos2(env.left(), y), pos2(env.right(), y)], Stroke::new(1.0, Color32::from_rgb(50, 52, 66)));
    }
    let mut line = Vec::new();
    let mut x = env.left();
    while x <= env.right() {
        if let Some(v) = envelope(&lane.points, beat_of(x)) {
            line.push(pos2(x, y_of(v)));
        }
        x += 2.0;
    }
    let lc = if lane.enabled { col } else { TEXT_DIM };
    if line.len() > 1 {
        let mut fill = line.clone();
        fill.push(pos2(env.right(), env.bottom()));
        fill.push(pos2(env.left(), env.bottom()));
        for w in line.windows(2) {
            p.add(egui::Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, env.bottom()), pos2(w[0].x, env.bottom())], lc.gamma_multiply(0.12), Stroke::NONE));
        }
        p.add(egui::Shape::line(line, Stroke::new(1.8, lc)));
    }
    for q in &lane.points {
        let c = pos2(x_of(q.beat), y_of(q.value));
        p.circle(c, 4.5, BG_DEEP, Stroke::new(2.0, lc));
    }
    let px = x_of(pos);
    if px >= env.left() && px <= env.right() {
        p.line_segment([pos2(px, env.top()), pos2(px, env.bottom())], Stroke::new(1.5, PLAYHEAD));
    }
    if resp.hovered() {
        resp.on_hover_text("Click: add a point · drag: move (Alt: free) · Ctrl+drag a segment: bend · right-click: delete · Ctrl+wheel: zoom");
    }
    delete
}

fn target_is_bipolar(t: Target) -> bool {
    t.is_pan()
}

// ---------------------------------------------------------------- LFOs

/// Bitwig-style display: a cycle and a half of the shape with the current phase marked.
fn lfo_display(ui: &mut Ui, l: &Lfo, now_cycles: f64) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 70.0), Sense::hover());
    let p = ui.painter_at(r);
    p.rect_filled(r, 6.0, Color32::from_rgb(14, 15, 20));
    let inner = r.shrink(6.0);
    let y_of = |v: f32| inner.bottom() - v * inner.height();
    if l.bipolar {
        p.line_segment([pos2(inner.left(), y_of(0.5)), pos2(inner.right(), y_of(0.5))], Stroke::new(1.0, Color32::from_rgb(40, 42, 54)));
    }
    let cycles = 2.0;
    let n = inner.width().max(2.0) as usize;
    let start = now_cycles.floor();
    let pts: Vec<egui::Pos2> = (0..=n)
        .map(|i| {
            let c = start + cycles * i as f64 / n as f64;
            pos2(inner.left() + i as f32, y_of(l.shape_at(c)))
        })
        .collect();
    let col = if l.enabled { ACCENT } else { TEXT_DIM };
    let base = if l.bipolar { y_of(0.5) } else { inner.bottom() };
    for w in pts.windows(2) {
        p.add(egui::Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, base), pos2(w[0].x, base)].into_iter().collect(), col.gamma_multiply(0.15), Stroke::NONE));
    }
    p.add(egui::Shape::line(pts, Stroke::new(2.0, col)));
    // phase marker
    let fx = ((now_cycles - start) / cycles) as f32;
    let x = inner.left() + fx * inner.width();
    let v = l.shape_at(now_cycles);
    p.line_segment([pos2(x, inner.top()), pos2(x, inner.bottom())], Stroke::new(1.0, col.gamma_multiply(0.4)));
    p.circle_filled(pos2(x, y_of(v)), 4.0, Color32::WHITE);
    p.text(r.right_top() + vec2(-6.0, 4.0), Align2::RIGHT_TOP, if l.bipolar { "±" } else { "+" }, FontId::proportional(11.0), TEXT_DIM);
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
    p.rect_filled(r, 3.0, BG_DEEP);
    let cx = r.center().x;
    let x = cx + *v * r.width() * 0.5;
    let fill = Rect::from_x_y_ranges(cx.min(x)..=cx.max(x), r.top() + 2.0..=r.bottom() - 2.0);
    p.rect_filled(fill, 2.0, if *v >= 0.0 { WAVE } else { TARGET });
    p.line_segment([pos2(cx, r.top()), pos2(cx, r.bottom())], Stroke::new(1.0, TEXT_DIM));
    p.text(r.center(), Align2::CENTER_CENTER, format!("{:+.0}%", *v * 100.0), FontId::proportional(10.0), Color32::WHITE);
    resp.on_hover_text("Amount: drag (double-click resets)");
    changed
}

fn lfos(d: &mut DawState, ui: &mut Ui) {
    widgets::section(ui, "LFOs");
    if d.project.automation.lfos.is_empty() {
        ui.label(RichText::new("Add an LFO, then route it to a volume, a pan or a plugin parameter.").small().color(TEXT_DIM));
        return;
    }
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
                    let now = l.cycles(beat, secs);
                    lfo_display(ui, l, now);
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
                            if ui.add(egui::Button::new(RichText::new(short).small()).selected(l.shape == s)).on_hover_text(s.label()).clicked() {
                                l.shape = s;
                                changed = true;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        changed |= ui.toggle_value(&mut l.sync, "Sync").on_hover_text("Lock the rate to the song's tempo").changed();
                        changed |= ui.toggle_value(&mut l.bipolar, "Bipolar").on_hover_text("Swing both ways around the target's value (off: only adds)").changed();
                    });
                    ui.horizontal(|ui| {
                        if l.sync {
                            let cur = SYNC_RATES.iter().min_by(|a, b| (a.0 - l.beats).abs().total_cmp(&(b.0 - l.beats).abs())).map(|r| r.1).unwrap_or("?");
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Rate").small().color(TEXT_DIM));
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
                            let mut hz = l.hz as f64;
                            if widgets::knob(ui, &mut hz, 0.01, 40.0, 1.0, true, "Rate", |v| format!("{v:.2} Hz")).changed() {
                                l.hz = hz as f32;
                                changed = true;
                            }
                        }
                        let mut ph = l.phase as f64;
                        if widgets::knob(ui, &mut ph, 0.0, 1.0, 0.0, false, "Phase", |v| format!("{:.0}°", v * 360.0)).changed() {
                            l.phase = ph as f32;
                            changed = true;
                        }
                        if matches!(l.shape, Shape::Square | Shape::Triangle) {
                            let mut sk = l.skew as f64;
                            if widgets::knob(ui, &mut sk, 0.01, 0.99, 0.5, false, if l.shape == Shape::Square { "Width" } else { "Skew" }, |v| format!("{:.0}%", v * 100.0)).changed() {
                                l.skew = sk as f32;
                                changed = true;
                            }
                        }
                    });
                }
                // routes
                ui.label(RichText::new("Modulates").small().strong().color(ACCENT));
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
                        if ui.small_button("x").on_hover_text("Remove this routing").clicked() {
                            del = Some(ri);
                        }
                    });
                    if matches!(route.target, Target::Param { .. }) && !has_lane {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Centre").small().color(TEXT_DIM));
                            changed |= ui.add(egui::Slider::new(&mut route.base, 0.0..=1.0).show_value(false)).on_hover_text("The parameter's value the LFO swings around").changed();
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    fn frame(ctx: &egui::Context, d: &mut DawState, id: u64, t: f64, events: Vec<Event>) -> Rect {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 200.0))), time: Some(t), events, ..Default::default() };
        let r = Rect::from_min_size(pos2(10.0, 10.0), vec2(700.0, LANE_H));
        let _ = ctx.run_ui(input, |ui| {
            lane(d, ui, id, r);
        });
        Rect::from_min_max(pos2(r.left() + HEADER_W + 4.0, r.top()), r.max)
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
}
