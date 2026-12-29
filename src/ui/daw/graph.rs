//! The Effect Graph's panel: macros and modulators on top, the canvas with the nodes and wires,
//! and the settings of the selected node or wire. "Map" on a macro or modulator shows, for the
//! selected effect, how far each of its parameters is moved by it.

use crate::plugins::builtin::graph::{self, Fx, Graph, Kind, ModKind, Port, Source, MACROS};
use crate::plugins::builtin::Shared;
use crate::plugins::PluginRef;
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use egui::{pos2, vec2, Pos2, Rect, RichText, Sense, Stroke, Ui};

const W: f32 = 128.0;
const HEAD: f32 = 24.0;
const PORT: f32 = 16.0;
const MIN_ZOOM: f32 = 0.35;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    /// A node, and where in it the pointer holds it.
    Node(u32, f32, f32),
    /// A new wire from an output (true) or an input.
    Wire(Port, bool),
    Pan,
}

#[derive(Clone, Default)]
struct View {
    node: Option<u32>,
    wire: Option<(Port, Port)>,
    map: Option<Source>,
    pan: (f32, f32),
    /// 0: fit the graph to the canvas.
    zoom: f32,
    drag: Option<Drag>,
    search: String,
    /// Where the next node goes (a right-click on the canvas).
    at: Option<(f32, f32)>,
    error: Option<String>,
}

/// What an edit of this frame needs.
#[derive(Default)]
struct Change {
    moved: bool,
    edited: bool,
}

pub fn panel(ui: &mut Ui, sh: &Shared) {
    let Some(mut g) = sh.graph() else { return };
    let id = ui.scope_id().with("graph_view");
    let mut v: View = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    // (an undo may have taken away what was selected)
    v.node = v.node.filter(|n| g.node(*n).is_some());
    v.wire = v.wire.filter(|w| g.wires.iter().any(|x| (x.from, x.to) == *w));
    v.map = v.map.filter(|m| matches!(m, Source::Macro(_)) || matches!(m, Source::Mod(i) if g.mods.iter().any(|x| x.id == *i)));
    let mut c = Change::default();
    sources(ui, sh, &mut g, &mut v, &mut c);
    ui.add_space(4.0);
    let wide = ui.available_width() >= 980.0;
    if wide {
        ui.horizontal_top(|ui| {
            let w = ui.available_width();
            // (as tall as the card's part that is in view)
            let h = (ui.clip_rect().bottom() - ui.cursor().top() - 44.0).clamp(230.0, 640.0);
            ui.vertical(|ui| {
                ui.set_width(w * 0.62);
                canvas(ui, sh, &mut g, &mut v, &mut c, h);
            });
            ui.vertical(|ui| settings(ui, &mut g, &mut v, &mut c));
        });
    } else {
        canvas(ui, sh, &mut g, &mut v, &mut c, 230.0);
        settings(ui, &mut g, &mut v, &mut c);
    }
    if c.edited {
        let _ = sh.set_graph(g);
    } else if c.moved {
        sh.place_graph(g);
    }
    ui.data_mut(|d| d.insert_temp(id, v));
}

fn map_button(ui: &mut Ui, v: &mut View, s: Source) {
    let on = v.map == Some(s);
    if ui.add(egui::Button::new(RichText::new("Map").small()).small().selected(on)).hint("Choose what this moves: select an effect below, then set how far each parameter goes").clicked() {
        v.map = if on { None } else { Some(s) };
    }
}

/// The macros and the modulators.
fn sources(ui: &mut Ui, sh: &Shared, g: &mut Graph, v: &mut View, c: &mut Change) {
    // (in rows of what fits: groups of widgets don't wrap by themselves)
    let fit = |w: f32, all: usize| ((ui.available_width() / w) as usize).clamp(1, all);
    let (per_row, cards) = (fit(62.0, MACROS + 1), fit(236.0, graph::MAX_MODS + 1));
    let knobs: Vec<usize> = (0..=MACROS).collect();
    for row in knobs.chunks(per_row) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for &i in row {
                ui.vertical(|ui| {
                    ui.set_width(56.0);
                    if i == MACROS {
                        super::builtin::param_knob(ui, sh, MACROS);
                        return;
                    }
                    let name = if g.names[i].is_empty() { format!("Macro {}", i + 1) } else { g.names[i].clone() };
                    super::builtin::param_knob_as(ui, sh, i, &name).hint("A knob for as many parameters as you like. Automate it like any other parameter.");
                    map_button(ui, v, Source::Macro(i as u8));
                });
            }
        });
    }
    let mut gone = None;
    let count = g.mods.len();
    let all = count + (count < graph::MAX_MODS) as usize;
    for from in (0..all).step_by(cards) {
        ui.horizontal_top(|ui| {
        for (i, m) in g.mods.iter_mut().enumerate().skip(from).take(cards) {
            let before = m.kind.clone();
            egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(6.0)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(212.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} {}", m.kind.name(), i + 1)).small().strong().color(pal::accent()));
                        // what it puts out now
                        let (r, _) = ui.allocate_exact_size(vec2(56.0, 8.0), Sense::hover());
                        let x = sh.meter(graph::M_MODS + i).clamp(-1.0, 1.0);
                        ui.painter().rect_filled(r, cr(2.0), pal::meter_back());
                        let (zero, at) = if matches!(m.kind, ModKind::Lfo { .. }) { (r.center().x, r.center().x + x * r.width() * 0.5) } else { (r.left(), r.left() + x.max(0.0) * r.width()) };
                        ui.painter().rect_filled(Rect::from_x_y_ranges(zero.min(at)..=zero.max(at), r.y_range()), cr(2.0), pal::target());
                        map_button(ui, v, Source::Mod(m.id));
                        if ui.small_button("×").hint("Remove it and what it moves").clicked() {
                            gone = Some(m.id);
                        }
                    });
                    ui.push_id(m.id, |ui| ui.horizontal_wrapped(|ui| mod_settings(ui, &mut m.kind)));
                });
            });
            c.edited |= m.kind != before;
        }
        if count < graph::MAX_MODS && (from..from + cards).contains(&count) {
            ui.vertical(|ui| {
                for (k, name, hint) in [
                    (ModKind::lfo(), "+ LFO", "Swings parameters at a speed or in time with the song"),
                    (ModKind::envelope(), "+ Envelope", "Opened by this track's notes, or by the sound getting loud"),
                    (ModKind::follower(), "+ Follower", "Follows how loud the sound is"),
                ] {
                    if ui.small_button(name).hint(hint).clicked() {
                        if let Ok(id) = g.add_mod(k) {
                            v.map = Some(Source::Mod(id));
                            c.edited = true;
                        }
                    }
                }
            });
        }
        });
    }
    if let Some(id) = gone {
        g.remove_mod(id);
        c.edited = true;
    }
}

fn mod_settings(ui: &mut Ui, k: &mut ModKind) {
    use crate::dsp::rt::{LFO_SHAPES, SYNC_CHOICES};
    let choice = |ui: &mut Ui, id: &str, x: &mut u8, list: &[&str]| {
        egui::ComboBox::from_id_salt(id).width(74.0).selected_text(list[(*x as usize).min(list.len() - 1)]).show_ui(ui, |ui| {
            for (i, l) in list.iter().enumerate() {
                ui.selectable_value(x, i as u8, *l);
            }
        });
    };
    let num = |ui: &mut Ui, name: &str, x: &mut f32, range: std::ops::RangeInclusive<f32>, unit: &str| {
        let speed = ((*x).abs() * 0.01).max(0.01);
        ui.add(egui::DragValue::new(x).range(range).speed(speed).max_decimals(2).prefix(format!("{name} ")).suffix(unit.to_string()));
    };
    match k {
        ModKind::Lfo { shape, hz, sync, phase } => {
            choice(ui, "shape", shape, LFO_SHAPES);
            choice(ui, "sync", sync, SYNC_CHOICES);
            if *sync == 0 {
                num(ui, "Rate", hz, 0.01..=50.0, " Hz");
            }
            let mut deg = *phase * 360.0;
            ui.add(egui::DragValue::new(&mut deg).range(0.0..=360.0).speed(1.0).max_decimals(0).prefix("Phase ").suffix("°"));
            *phase = deg / 360.0;
        }
        ModKind::Envelope { notes, threshold, attack, decay, sustain, release } => {
            if ui.selectable_label(*notes, "Notes").hint("Opened by the notes of the track it is on").clicked() {
                *notes = true;
            }
            if ui.selectable_label(!*notes, "Loudness").hint("Opened when the sound gets louder than the threshold").clicked() {
                *notes = false;
            }
            if !*notes {
                num(ui, "Over", threshold, -80.0..=0.0, " dB");
            }
            num(ui, "A", attack, 0.0..=10_000.0, " ms");
            num(ui, "D", decay, 1.0..=10_000.0, " ms");
            let mut s = *sustain * 100.0;
            num(ui, "S", &mut s, 0.0..=100.0, "%");
            *sustain = s / 100.0;
            num(ui, "R", release, 1.0..=10_000.0, " ms");
        }
        ModKind::Follower { attack, release, gain } => {
            num(ui, "Attack", attack, 0.1..=2000.0, " ms");
            num(ui, "Release", release, 1.0..=5000.0, " ms");
            num(ui, "Gain", gain, -24.0..=48.0, " dB");
        }
    }
}

// ------------------------------------------------------------------------------ the canvas

fn height(k: &Kind) -> f32 {
    HEAD + PORT * k.ins().len().max(k.outs().len()) as f32 + 4.0
}

fn canvas(ui: &mut Ui, sh: &Shared, g: &mut Graph, v: &mut View, c: &mut Change, h: f32) {
    ui.horizontal(|ui| {
        let add = ui.button("+ Node").hint("Add an effect or a split: into the selected wire, else into the wire that goes to the output");
        egui::Popup::menu(&add).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| add_menu(ui, sh, g, v, c));
        if ui.button("Fit").hint("Show the whole graph. Ctrl+wheel zooms").clicked() {
            v.zoom = 0.0;
        }
        if let Some(e) = &v.error {
            ui.label(RichText::new(e).small().color(pal::warn()));
        } else {
            ui.label(RichText::new("Drag from an output to an input. Drag the background to move around.").small().color(pal::text_dim()));
        }
    });
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(200.0), h), Sense::click_and_drag());
    if v.zoom <= 0.0 {
        let all = g.nodes.iter().map(|n| Rect::from_min_size(pos2(n.pos.0, n.pos.1), vec2(W, height(&n.kind)))).fold(Rect::NOTHING, |a, b| a.union(b)).expand(20.0);
        v.zoom = (r.width() / all.width()).min(r.height() / all.height()).clamp(MIN_ZOOM, 1.0);
        let at = r.size() * 0.5 - all.center().to_vec2() * v.zoom;
        v.pan = (at.x, at.y);
    }
    let turned = ui.input(|i| i.zoom_delta());
    if let Some(at) = resp.hover_pos().filter(|_| turned != 1.0) {
        // (what is under the pointer stays there)
        let to = (v.zoom * turned).clamp(MIN_ZOOM, 2.0);
        let k = to / v.zoom;
        let d = at - r.min;
        (v.pan, v.zoom) = ((d.x - (d.x - v.pan.0) * k, d.y - (d.y - v.pan.1) * k), to);
    }
    let z = v.zoom;
    let origin = r.min + vec2(v.pan.0, v.pan.1);
    let rect = |n: &graph::Node| Rect::from_min_size(origin + vec2(n.pos.0, n.pos.1) * z, vec2(W, height(&n.kind)) * z);
    let port_at = |g: &Graph, p: Port, out: bool| -> Option<Pos2> {
        let q = rect(g.node(p.0)?);
        Some(pos2(if out { q.right() } else { q.left() }, q.top() + (HEAD + PORT * (p.1 as f32 + 0.5)) * z))
    };
    let near_port = |g: &Graph, at: Pos2, out: bool| -> Option<Port> {
        let all = g.nodes.iter().flat_map(|n| (0..if out { n.kind.outs().len() } else { n.kind.ins().len() }).map(move |i| (n.id, i as u8)));
        all.filter_map(|p| Some((p, port_at(g, p, out)?.distance(at)))).filter(|x| x.1 < 12.0).min_by(|a, b| a.1.total_cmp(&b.1)).map(|x| x.0)
    };
    let node_at = |g: &Graph, at: Pos2| g.nodes.iter().rev().find(|n| rect(n).contains(at)).map(|n| n.id);
    let line = |a: Pos2, b: Pos2| -> [Pos2; 4] {
        let k = ((b.x - a.x).abs() * 0.5).clamp(20.0, 90.0);
        [a, a + vec2(k, 0.0), b - vec2(k, 0.0), b]
    };
    let wire_at = |g: &Graph, at: Pos2| {
        g.wires.iter().find(|w| {
            let (Some(a), Some(b)) = (port_at(g, w.from, true), port_at(g, w.to, false)) else { return false };
            let q = egui::epaint::CubicBezierShape::from_points_stroke(line(a, b), false, egui::Color32::TRANSPARENT, Stroke::NONE);
            (0..=40).any(|i| q.sample(i as f32 / 40.0).distance(at) < 7.0)
        }).map(|w| (w.from, w.to))
    };
    let pointer = resp.interact_pointer_pos().or(resp.hover_pos());

    if resp.drag_started() {
        // (what was pressed, not where the drag was noticed)
        let at = ui.input(|i| i.pointer.press_origin()).unwrap_or_default();
        v.error = None;
        v.drag = Some(if let Some(p) = near_port(g, at, true) {
            Drag::Wire(p, true)
        } else if let Some(p) = near_port(g, at, false) {
            // pulling at a wired input takes its wire off
            match g.wires.iter().rposition(|w| w.to == p) {
                Some(i) => {
                    let w = g.wires.remove(i);
                    c.edited = true;
                    Drag::Wire(w.from, true)
                }
                None => Drag::Wire(p, false),
            }
        } else if let Some(n) = node_at(g, at) {
            (v.node, v.wire) = (Some(n), None);
            let q = rect(g.node(n).unwrap()).min;
            Drag::Node(n, at.x - q.x, at.y - q.y)
        } else {
            Drag::Pan
        });
    }
    if resp.dragged() {
        match (v.drag, pointer) {
            (Some(Drag::Node(n, dx, dy)), Some(p)) => {
                if let Some(n) = g.node_mut(n) {
                    n.pos = ((p.x - dx - origin.x) / z, (p.y - dy - origin.y) / z);
                    c.moved = true;
                }
            }
            (Some(Drag::Pan), _) => {
                let d = resp.drag_delta();
                v.pan = (v.pan.0 + d.x, v.pan.1 + d.y);
            }
            _ => {}
        }
    }
    if resp.drag_stopped() {
        if let (Some(Drag::Wire(p, out)), Some(at)) = (v.drag, pointer) {
            // (dropping it anywhere on a node takes its first port)
            let to = near_port(g, at, !out).or_else(|| node_at(g, at).map(|n| (n, 0)));
            if let Some(q) = to {
                let (a, b) = if out { (p, q) } else { (q, p) };
                match g.connect(a, b, 1.0) {
                    Ok(()) => (v.wire, v.node, c.edited) = (Some((a, b)), None, true),
                    Err(e) => v.error = Some(e),
                }
            }
        }
        v.drag = None;
    }
    if resp.clicked() || resp.secondary_clicked() {
        if let Some(at) = pointer {
            v.error = None;
            v.node = node_at(g, at);
            v.wire = if v.node.is_none() { wire_at(g, at) } else { None };
            v.at = resp.secondary_clicked().then(|| ((at.x - origin.x) / z, (at.y - origin.y) / z));
        }
    }
    let delete = resp.hovered() && ui.memory(|m| m.focused().is_none()) && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete));
    if delete {
        remove_selected(g, v, c);
    }
    resp.context_menu(|ui| {
        if v.wire.is_some() || v.node.is_some_and(|n| !matches!(g.node(n).map(|n| &n.kind), Some(Kind::In | Kind::Out))) {
            if ui.button("Remove").clicked() {
                remove_selected(g, v, c);
                ui.close();
            }
            ui.separator();
        }
        add_menu(ui, sh, g, v, c);
    });

    // ---- drawing
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::graph());
    for w in &g.wires {
        let (Some(a), Some(b)) = (port_at(g, w.from, true), port_at(g, w.to, false)) else { continue };
        let on = v.wire == Some((w.from, w.to));
        let col = if on { pal::handle() } else { pal::accent().gamma_multiply(0.35 + 0.5 * w.gain.abs().min(1.0)) };
        p.add(egui::epaint::CubicBezierShape::from_points_stroke(line(a, b), false, egui::Color32::TRANSPARENT, Stroke::new(lw(if on { 3.0 } else { 2.0 }), col)));
    }
    if let (Some(Drag::Wire(q, out)), Some(at)) = (v.drag, pointer) {
        if let Some(a) = port_at(g, q, out) {
            p.add(egui::epaint::CubicBezierShape::from_points_stroke(if out { line(a, at) } else { line(at, a) }, false, egui::Color32::TRANSPARENT, Stroke::new(lw(2.0), pal::handle())));
        }
    }
    for n in &g.nodes {
        let q = rect(n);
        let sel = v.node == Some(n.id);
        p.rect_filled(q, cr(6.0), pal::bg_raised());
        p.rect_stroke(q, cr(6.0), Stroke::new(lw(if sel { 2.0 } else { 1.0 }), if sel { pal::accent() } else { pal::graph_strong() }), egui::StrokeKind::Inside);
        let text = p.layout_no_wrap(crop(n.kind.name(), 19), fid(11.0 * z), if n.on { pal::text() } else { pal::text_dim() });
        p.galley(pos2(q.left() + 8.0 * z, q.top() + 6.0 * z), text, pal::text());
        // a dot on effects the chosen source moves
        if v.map.is_some_and(|m| g.links.iter().any(|l| l.source == m && l.node == n.id)) {
            p.circle_filled(pos2(q.right() - 9.0 * z, q.top() + 12.0 * z), 4.0 * z, pal::target());
        }
        for (out, names) in [(false, n.kind.ins()), (true, n.kind.outs())] {
            for (i, name) in names.iter().enumerate() {
                let Some(at) = port_at(g, (n.id, i as u8), out) else { continue };
                p.circle_filled(at, 4.5 * z.max(0.7), if name.is_empty() || *name != "Key" { pal::accent() } else { pal::target() });
                let (x, al) = if out { (at.x - 9.0 * z, egui::Align2::RIGHT_CENTER) } else { (at.x + 9.0 * z, egui::Align2::LEFT_CENTER) };
                p.text(pos2(x, at.y), al, *name, fid(9.0 * z), pal::text_dim());
            }
        }
    }
}

fn crop(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n - 1).chain(['…']).collect() }
}

fn remove_selected(g: &mut Graph, v: &mut View, c: &mut Change) {
    if let Some(w) = v.wire.take() {
        g.wires.retain(|x| (x.from, x.to) != w);
        c.edited = true;
    } else if let Some(n) = v.node {
        match g.remove(n, true) {
            Ok(()) => (v.node, c.edited) = (None, true),
            Err(e) => v.error = Some(e),
        }
    }
}

/// Splits, Karvus's effects, then the plugins that were found.
fn add_menu(ui: &mut Ui, sh: &Shared, g: &mut Graph, v: &mut View, c: &mut Change) {
    ui.set_width(280.0);
    let mut kind: Option<Result<Kind, String>> = None;
    ui.horizontal_wrapped(|ui| {
        for (k, name, hint) in [
            (Kind::Bands { low: 200.0, high: 2500.0 }, "Bands", "Low, mid and high on wires of their own"),
            (Kind::MidSide, "Mid / side", "The middle and the sides on wires of their own"),
            (Kind::LeftRight, "Left / right", "Each side on its own wire"),
        ] {
            if ui.button(name).hint(hint).clicked() {
                kind = Some(Ok(k));
            }
        }
    });
    ui.menu_button("Start from…", |ui| {
        for (i, (name, hint)) in graph::STARTS.iter().enumerate() {
            if ui.button(*name).hint(format!("{hint}. It takes the place of this graph.")).clicked() {
                match graph::start(i, sh.sample_rate() as f64) {
                    Ok(new) => (*g, *v) = (new, View::default()),
                    Err(e) => v.error = Some(e),
                }
                c.edited = true;
                ui.close();
            }
        }
    });
    ui.add(egui::TextEdit::singleline(&mut v.search).hint_text("search effects…").desired_width(f32::INFINITY));
    let all = crate::plugins::db::known();
    let common = crate::ui::plugins::common(ui.ctx());
    let mut list: Vec<(i32, &PluginRef)> = all.iter().filter(|e| e.instrument != Some(true) && e.r.sub_id.as_deref() != Some(graph::ID)).filter_map(|e| Some((crate::plugins::db::score(e, &v.search)?, &e.r))).collect();
    list.sort_by_key(|x| -x.0);
    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for (_, r) in list.into_iter().take(300) {
            let own = r.format == crate::plugins::Format::Builtin;
            let text = if own { r.name.clone() } else { format!("{}  ({})", r.name, r.format.label()) };
            let lack = common.as_ref().map(|c| (c.strict, crate::collab::common::why(&c.lacking(r)))).filter(|l| !l.1.is_empty());
            let row = ui.add_enabled(!lack.as_ref().is_some_and(|l| l.0), egui::Button::selectable(false, text));
            let row = if let Some((_, why)) = &lack { row.on_disabled_hover_text(why).hint(why) } else { row };
            if row.clicked() {
                // (picked by the user from what was found on this computer)
                let fx = graph::load_fx(r, sh.sample_rate() as f64);
                if fx.is_ok() {
                    crate::plugins::trust(&r.path);
                }
                kind = Some(fx.map(Kind::Fx));
            }
        }
    });
    if let Some(k) = kind {
        let into = match v.wire {
            Some(w) => g.wires.iter().position(|x| (x.from, x.to) == w),
            None if v.at.is_some() => None,
            None => g.wires.iter().position(|w| matches!(g.node(w.to.0).map(|n| &n.kind), Some(Kind::Out))),
        };
        let pos = v.at.take().unwrap_or_else(|| match into.and_then(|i| Some((g.node(g.wires[i].from.0)?.pos, g.node(g.wires[i].to.0)?.pos))) {
            Some((a, b)) => free_place(g, ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)),
            None => free_place(g, (200.0, 20.0)),
        });
        match k.and_then(|k| g.add(k, pos, into)) {
            Ok(id) => (v.node, v.wire, v.error, c.edited) = (Some(id), None, None, true),
            Err(e) => v.error = Some(e),
        }
        ui.close();
    }
}

/// Near `at`, under anything already there.
fn free_place(g: &Graph, at: (f32, f32)) -> (f32, f32) {
    let mut at = at;
    while g.nodes.iter().any(|n| (n.pos.0 - at.0).abs() < W + 8.0 && (n.pos.1 - at.1).abs() < 64.0) && at.1 < 2000.0 {
        at.1 += 20.0;
    }
    at
}

// ------------------------------------------------------------------------------ settings

fn settings(ui: &mut Ui, g: &mut Graph, v: &mut View, c: &mut Change) {
    if let Some(m) = v.map {
        map_header(ui, g, v, m, c);
    }
    if let Some(w) = v.wire {
        if let Some(w) = g.wires.iter_mut().find(|x| (x.from, x.to) == w) {
            ui.horizontal(|ui| {
                ui.label("Wire level");
                let mut pc = w.gain * 100.0;
                if ui.add(egui::Slider::new(&mut pc, -100.0..=200.0).suffix("%")).hint("How loud this wire is. Below zero it is upside down.").changed() {
                    w.gain = pc / 100.0;
                    c.edited = true;
                }
            });
        }
        if ui.button("Remove wire").clicked() {
            remove_selected(g, v, c);
        }
        return;
    }
    let Some(n) = v.node.and_then(|n| g.node_mut(n)) else {
        if v.map.is_none() {
            ui.label(RichText::new("Select a node or a wire to change it.").small().color(pal::text_dim()));
        }
        return;
    };
    let id = n.id;
    let fixed = matches!(n.kind, Kind::In | Kind::Out);
    let mut gone = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(n.kind.name()).strong().color(pal::accent()));
        if matches!(n.kind, Kind::Fx(_)) {
            c.edited |= ui.checkbox(&mut n.on, "On").changed();
            ui.spacing_mut().slider_width = 90.0;
            let mut m = n.mix * 100.0;
            if ui.add(egui::Slider::new(&mut m, 0.0..=100.0).suffix("%").text("mix")).changed() {
                n.mix = m / 100.0;
                c.edited = true;
            }
        }
        if !fixed {
            gone = ui.button("Remove").hint("What went in goes on to where it went (Delete)").clicked();
        }
    });
    if gone {
        remove_selected(g, v, c);
        return;
    }
    match &mut n.kind {
        Kind::Bands { low, high } => {
            ui.horizontal(|ui| {
                c.edited |= ui.add(egui::Slider::new(low, 30.0..=2000.0).logarithmic(true).suffix(" Hz").text("low to mid")).changed();
                c.edited |= ui.add(egui::Slider::new(high, 200.0..=16000.0).logarithmic(true).suffix(" Hz").text("mid to high")).changed();
                *high = high.max(*low * 1.2);
            });
        }
        Kind::Fx(f) => {
            let f = f.clone();
            match (&f.builtin, v.map) {
                (_, Some(m)) => params(ui, g, id, &f, Some(m), c),
                (Some(sh), None) => super::builtin::panel(ui, sh, &format!("graph_node{id}")),
                (None, None) => {
                    window_button(ui, v, &f);
                    params(ui, g, id, &f, None, c);
                }
            }
        }
        _ => {}
    }
}

fn window_button(ui: &mut Ui, v: &mut View, f: &Fx) {
    if !crate::plugins::caps(&f.plugin).has_editor {
        return;
    }
    let open = f.plugin.try_lock().is_some_and(|p| p.editor_open());
    if ui.add(egui::Button::new(if open { "Close plugin window" } else { "Open plugin window" }).selected(open)).clicked() {
        let mut p = f.plugin.lock();
        if open {
            p.close_editor();
        } else if let Err(e) = crate::plugins::open_editor(&mut **p) {
            v.error = Some(format!("Could not open the plugin window: {e:#}"));
        }
    }
}

/// The chosen source: its name (macros) and all it moves.
fn map_header(ui: &mut Ui, g: &mut Graph, v: &mut View, m: Source, c: &mut Change) {
    ui.horizontal(|ui| {
        match m {
            Source::Macro(i) => {
                ui.label(RichText::new(format!("Macro {} moves", i + 1)).strong().color(pal::target()));
                if ui.add(egui::TextEdit::singleline(&mut g.names[i as usize]).hint_text("its name").char_limit(40).desired_width(110.0)).changed() {
                    c.moved = true;
                }
            }
            Source::Mod(id) => {
                let i = g.mods.iter().position(|x| x.id == id).unwrap_or(0);
                let name = g.mods.get(i).map_or("", |x| x.kind.name());
                ui.label(RichText::new(format!("{name} {} moves", i + 1)).strong().color(pal::target()));
            }
        }
        if ui.small_button("Done").clicked() {
            v.map = None;
        }
    });
    let mut any = false;
    for l in g.links.iter_mut().filter(|l| l.source == m) {
        any = true;
        let Some(Kind::Fx(f)) = g.nodes.iter().find(|n| n.id == l.node).map(|n| &n.kind) else { continue };
        let Some(name) = param_name(f, l.param as usize) else { continue };
        ui.horizontal(|ui| {
            c.edited |= amount(ui, &mut l.amount);
            if ui.selectable_label(v.node == Some(l.node), format!("{}: {name}", f.name)).clicked() {
                (v.node, v.wire) = (Some(l.node), None);
            }
            if ui.small_button("×").hint("Don't move this").clicked() {
                l.amount = 0.0;
                c.edited = true;
            }
        });
    }
    // (an amount dragged through 0 stays while it is held)
    if !ui.input(|i| i.pointer.any_down()) {
        g.links.retain(|l| l.amount != 0.0);
    }
    if !any {
        ui.label(RichText::new("Nothing yet: select an effect in the graph, then drag the amount next to a parameter.").small().color(pal::text_dim()));
    }
}

fn amount(ui: &mut Ui, a: &mut f32) -> bool {
    let mut pc = *a * 100.0;
    let r = ui.add_sized([58.0, 18.0], egui::DragValue::new(&mut pc).range(-100.0..=100.0).speed(0.5).max_decimals(1).suffix("%")).hint("How far it goes, of the parameter's whole range. Below zero: the other way.");
    if r.changed() {
        *a = pc / 100.0;
    }
    r.changed()
}

fn param_name(f: &Fx, i: usize) -> Option<String> {
    match &f.builtin {
        Some(sh) => sh.desc.params.get(i).map(|p| p.name.to_string()),
        None => f.plugin.lock().param_info(i).map(|p| p.name),
    }
}

/// Every parameter of an effect as a row, with how far `map` moves it.
fn params(ui: &mut Ui, g: &mut Graph, node: u32, f: &Fx, map: Option<Source>, c: &mut Change) {
    let rows: Vec<(String, f64, String)> = match &f.builtin {
        Some(sh) => sh.desc.params.iter().enumerate().map(|(i, p)| (p.name.to_string(), sh.norm(i), sh.text(i))).collect(),
        None => {
            let mut p = f.plugin.lock();
            let n = p.param_count().min(400);
            (0..n).filter_map(|i| p.param_info(i).map(|x| (x.name, x.value, p.param_text(i)))).collect()
        }
    };
    let cols = ((ui.available_width() / 330.0) as usize).clamp(1, 3);
    ui.columns(cols, |ui| {
        for (i, (name, value, text)) in rows.into_iter().enumerate() {
            let ui = &mut ui[i % cols];
            ui.horizontal(|ui| {
                if let Some(m) = map {
                    let at = g.links.iter().position(|l| l.source == m && l.node == node && l.param == i as u32);
                    let mut a = at.map_or(0.0, |i| g.links[i].amount);
                    if amount(ui, &mut a) {
                        match at {
                            Some(i) => g.links[i].amount = a,
                            None => {
                                let _ = g.link(m, node, i as u32, a);
                            }
                        }
                        c.edited = true;
                    }
                }
                let driven = g.links.iter().any(|l| l.node == node && l.param == i as u32);
                ui.add_sized([96.0, 18.0], egui::Label::new(RichText::new(&name).small().color(if driven { pal::target() } else { pal::text_dim() })).truncate()).hint(&name);
                // (a parameter that is being moved shows where it rests)
                let mut x = g.base(node, i as u32).filter(|_| f.builtin.is_none()).map_or(value, |b| b as f64);
                ui.spacing_mut().slider_width = 80.0;
                if ui.add(egui::Slider::new(&mut x, 0.0..=1.0).show_value(false)).changed() {
                    g.set_param(node, i as u32, x);
                    c.edited |= driven;
                }
                ui.label(RichText::new(text).small().monospace());
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};
    use std::sync::Arc;

    fn device() -> (Box<dyn crate::plugins::Plugin>, Arc<Shared>) {
        let p = crate::plugins::builtin::create(graph::ID, 48000.0).unwrap();
        let sh = p.builtin_shared().unwrap();
        (p, sh)
    }

    /// One frame; returns the painted texts with their places.
    fn frame(ctx: &egui::Context, sh: &Shared, w: f32, events: Vec<Event>) -> Vec<(String, Rect)> {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w, 900.0))), events, ..Default::default() };
        let out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| panel(ui, sh));
        });
        let mut v = Vec::new();
        fn walk(s: &egui::Shape, v: &mut Vec<(String, Rect)>) {
            match s {
                egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                _ => {}
            }
        }
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut v));
        v
    }
    fn at(t: &[(String, Rect)], s: &str) -> Pos2 {
        t.iter().find(|x| x.0 == s).unwrap_or_else(|| panic!("no {s} in {:?}", t.iter().map(|x| &x.0).collect::<Vec<_>>())).1.center()
    }
    fn button(p: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() }
    }
    fn drag(ctx: &egui::Context, sh: &Shared, a: Pos2, b: Pos2) {
        frame(ctx, sh, 900.0, vec![Event::PointerMoved(a)]);
        frame(ctx, sh, 900.0, vec![button(a, true)]);
        frame(ctx, sh, 900.0, vec![Event::PointerMoved(a.lerp(b, 0.5))]);
        frame(ctx, sh, 900.0, vec![Event::PointerMoved(b)]);
        frame(ctx, sh, 900.0, vec![button(b, false)]);
        frame(ctx, sh, 900.0, vec![]);
    }

    /// Wires are drawn from port to port and pulled off, nodes are dragged and deleted.
    #[test]
    fn wiring_by_hand() {
        let (_p, sh) = device();
        let mut g = sh.graph().unwrap();
        let fx = graph::load_fx(&crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::utility::DESC), 48000.0).unwrap();
        let u = g.add(Kind::Fx(fx), (240.0, 10.0), None).unwrap();
        sh.set_graph(g).unwrap();
        let ctx = egui::Context::default();
        frame(&ctx, &sh, 900.0, vec![]);
        let t = frame(&ctx, &sh, 900.0, vec![]);
        // a node's title starts 8, 6 inside it
        let corner = |t: &[(String, Rect)], s: &str| t.iter().rfind(|x| x.0 == s).unwrap().1.min - vec2(8.0, 6.0);
        let (input, util) = (corner(&t, "Input"), corner(&t, "Utility"));
        let y = HEAD + PORT * 0.5;
        drag(&ctx, &sh, input + vec2(W, y), util + vec2(1.0, y));
        assert!(sh.graph().unwrap().wires.iter().any(|w| w.from == (1, 0) && w.to == (u, 0)), "{:?}", sh.graph().unwrap().wires);
        // off again, dropped on nothing
        drag(&ctx, &sh, util + vec2(1.0, y), util + vec2(-40.0, 120.0));
        assert!(!sh.graph().unwrap().wires.iter().any(|w| w.to == (u, 0)));
        // a node by its title
        let before = sh.graph().unwrap().node(u).unwrap().pos;
        drag(&ctx, &sh, util + vec2(60.0, 10.0), util + vec2(90.0, 60.0));
        let after = sh.graph().unwrap().node(u).unwrap().pos;
        assert!((after.0 - before.0 - 30.0).abs() < 2.0 && (after.1 - before.1 - 50.0).abs() < 2.0, "{before:?} {after:?}");
        // it is selected now: Delete takes it out
        frame(&ctx, &sh, 900.0, vec![Event::Key { key: egui::Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        assert!(sh.graph().unwrap().node(u).is_none());
    }

    /// Everything is in view at any width, and Map shows what a macro can move.
    #[test]
    fn panel_fits_and_maps() {
        for w in [420.0, 760.0, 1400.0] {
            let (_p, sh) = device();
            let ctx = egui::Context::default();
            frame(&ctx, &sh, w, vec![]);
            let t = frame(&ctx, &sh, w, vec![]);
            for s in ["Macro 1", "Macro 8", "+ LFO", "+ Node", "Input", "Output"] {
                let p = at(&t, s);
                assert!(p.x > 0.0 && p.x < w && p.y < 900.0, "{s} at {p:?} in {w}");
            }
            let p = at(&t, "Map");
            frame(&ctx, &sh, w, vec![Event::PointerMoved(p), button(p, true)]);
            frame(&ctx, &sh, w, vec![button(p, false)]);
            let t = frame(&ctx, &sh, w, vec![]);
            at(&t, "Macro 1 moves");
        }
    }
}
