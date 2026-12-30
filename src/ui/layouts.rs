//! Where the parts of the window are: which side the inspector and the browser are on, where
//! the dock goes, what is in the transport bar and in what order… (`settings.layout`, on the
//! Theme window's Layout page). A saved or exported theme can bring one along; it is only used
//! when the user says so.

use super::theme::*;
use super::widgets::{card, move_item, reset_button, section, Reorder};
use super::HintExt as _;
use crate::daw::Win;
use egui::{pos2, vec2, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    #[default]
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Edge {
    Top,
    #[default]
    Bottom,
    Left,
    Right,
}

/// A strip along the top or the bottom that can go away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Strip {
    Top,
    #[default]
    Bottom,
    Hidden,
}

const SIDES: [(Side, &str); 2] = [(Side::Left, "Left"), (Side::Right, "Right")];
const EDGES: [(Edge, &str); 4] = [(Edge::Bottom, "Bottom"), (Edge::Top, "Top"), (Edge::Left, "Left"), (Edge::Right, "Right")];
const ENDS: [(Edge, &str); 2] = [(Edge::Top, "Top"), (Edge::Bottom, "Bottom")];
const STRIPS: [(Strip, &str); 3] = [(Strip::Bottom, "Bottom"), (Strip::Top, "Top"), (Strip::Hidden, "Hidden")];

/// Parts of the transport bar and of the inspector: id (saved: keep stable) and name.
pub const BAR: [(&str, &str); 7] = [("play", "Play, Stop, Rec"), ("position", "Position and time"), ("tempo", "Tempo and signature"), ("bar", "Bar and tempo map"), ("loop", "Loop, Metronome, Follow"), ("snap", "Snap and zoom"), ("master", "Master volume")];
pub const INSPECTOR: [(&str, &str); 5] = [("track", "Track"), ("fader", "Fader"), ("inserts", "Inserts"), ("sends", "Sends"), ("comment", "Comment")];

/// An order of parts (by id), and the ones left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Parts {
    pub order: Vec<String>,
    pub hidden: BTreeSet<String>,
}

impl Parts {
    /// All of `all` in this order; ones the order doesn't name come after the one they
    /// normally follow.
    fn all(&self, all: &[&'static str]) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = Vec::new();
        for o in &self.order {
            if let Some(id) = all.iter().find(|a| *a == o).filter(|a| !v.contains(a)) {
                v.push(id);
            }
        }
        for (i, id) in all.iter().enumerate() {
            if !v.contains(id) {
                let at = i.checked_sub(1).and_then(|k| v.iter().position(|x| *x == all[k])).map_or(0, |k| k + 1);
                v.insert(at, id);
            }
        }
        v
    }
    /// The ones to show, in order.
    pub fn shown(&self, all: &[(&'static str, &str)]) -> Vec<&'static str> {
        let ids: Vec<&'static str> = all.iter().map(|a| a.0).collect();
        self.all(&ids).into_iter().filter(|id| !self.hidden.contains(*id)).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub inspector: Side,
    pub browser: Side,
    pub dock: Edge,
    /// The dock goes along the whole window, under (or over) the inspector and the browser.
    pub wide_dock: bool,
    /// Top or bottom.
    pub transport: Edge,
    pub status: Strip,
    /// The row of window buttons under the transport.
    pub window_row: bool,
    /// The track names in the arrangement.
    pub headers: Side,
    /// The master in the mixer.
    pub master: Side,
    pub bar: Parts,
    pub inspector_parts: Parts,
    /// The dock's tabs, by the panels' names.
    pub tabs: Vec<String>,
    /// The sample editor.
    pub editor_side: Side,
    pub keyboard: Strip,
    /// The Video page.
    pub film_browser: Side,
    pub film_settings: Side,
    pub timeline: Edge,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            inspector: Side::Left,
            browser: Side::Right,
            dock: Edge::Bottom,
            wide_dock: false,
            transport: Edge::Top,
            status: Strip::Bottom,
            window_row: true,
            headers: Side::Left,
            master: Side::Right,
            bar: Parts::default(),
            inspector_parts: Parts::default(),
            tabs: Vec::new(),
            editor_side: Side::Right,
            keyboard: Strip::Bottom,
            film_browser: Side::Left,
            film_settings: Side::Right,
            timeline: Edge::Bottom,
        }
    }
}

impl Layout {
    /// Ready-made ones: name, what it is, the layout.
    pub fn presets() -> [(&'static str, &'static str, Layout); 6] {
        let std = Layout::default;
        [
            ("Standard", "As Karvus comes", std()),
            ("Mirrored", "Everything on the other side", Layout { inspector: Side::Right, browser: Side::Left, headers: Side::Right, master: Side::Left, editor_side: Side::Left, film_browser: Side::Right, film_settings: Side::Left, ..std() }),
            ("Browser left", "Files on the left, the inspector on the right", Layout { inspector: Side::Right, browser: Side::Left, ..std() }),
            ("Wide dock", "The mixer and piano roll use the window's whole width", Layout { wide_dock: true, ..std() }),
            ("Side by side", "The dock beside the arrangement, for wide screens", Layout { dock: Edge::Right, browser: Side::Left, ..std() }),
            ("Low controls", "The transport at the bottom, the dock at the top", Layout { transport: Edge::Bottom, status: Strip::Top, dock: Edge::Top, ..std() }),
        ]
    }

    /// Put right what can't be (a file made by hand).
    pub fn sanitize(&mut self) {
        for e in [&mut self.transport, &mut self.timeline] {
            if matches!(e, Edge::Left | Edge::Right) {
                *e = Edge::Bottom;
            }
        }
        for v in [&mut self.bar.order, &mut self.inspector_parts.order, &mut self.tabs] {
            v.truncate(64);
        }
        self.bar.hidden.retain(|h| BAR.iter().any(|b| b.0 == h));
        self.inspector_parts.hidden.retain(|h| INSPECTOR.iter().any(|b| b.0 == h));
    }

    /// The panels in the order of the dock's tabs.
    pub fn tab_order(&self) -> Vec<Win> {
        order_of(&self.tabs)
    }
}

fn order_of(names: &[String]) -> Vec<Win> {
    let mut v: Vec<Win> = names.iter().filter_map(|n| Win::ALL.into_iter().find(|w| format!("{w:?}") == *n)).collect();
    v.extend(Win::ALL);
    let mut seen = Vec::new();
    v.retain(|w| !seen.contains(w) && {
        seen.push(*w);
        true
    });
    v
}

/// A panel along one side.
pub fn side(id: &str, s: Side) -> egui::Panel {
    match s {
        Side::Left => egui::Panel::left(egui::Id::NULL.with(id)),
        Side::Right => egui::Panel::right(egui::Id::NULL.with((id, "right"))),
    }
}

/// A panel along one edge (each keeps its own size).
pub fn edge(id: &str, e: Edge) -> egui::Panel {
    match e {
        Edge::Top => egui::Panel::top(egui::Id::NULL.with((id, "top"))),
        Edge::Bottom => egui::Panel::bottom(egui::Id::NULL.with(id)),
        Edge::Left => egui::Panel::left(egui::Id::NULL.with((id, "left"))),
        Edge::Right => egui::Panel::right(egui::Id::NULL.with((id, "right"))),
    }
}

/// A panel for a strip (None: hidden).
pub fn strip(id: &str, s: Strip) -> Option<egui::Panel> {
    match s {
        Strip::Top => Some(edge(id, Edge::Top)),
        Strip::Bottom => Some(edge(id, Edge::Bottom)),
        Strip::Hidden => None,
    }
}

// ---------------------------------------------------------------- the page

fn pick<T: Copy + PartialEq>(ui: &mut Ui, label: &str, help: &str, v: &mut T, std: T, all: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.add_sized([150.0, 18.0], egui::Label::new(label)).hint(help);
        ui.push_id(label, |ui| {
            for (x, name) in all {
                ui.selectable_value(v, *x, *name);
            }
        });
        if reset_button(ui, *v != std).clicked() {
            *v = std;
        }
    });
}

/// Rows to drag up and down, with a tick for each to show it.
fn parts(ui: &mut Ui, p: &mut Parts, all: &[(&'static str, &str)]) {
    let ids: Vec<&'static str> = all.iter().map(|a| a.0).collect();
    let mut now = p.all(&ids);
    let mut order = Reorder::new(true);
    for id in &now {
        let name = all.iter().find(|a| a.0 == *id).map_or(*id, |a| a.1);
        ui.horizontal(|ui| {
            let mut on = !p.hidden.contains(*id);
            if ui.checkbox(&mut on, "").hint("Show it").changed() {
                if on { p.hidden.remove(*id); } else { p.hidden.insert(id.to_string()); }
            }
            let r = ui.add_sized([210.0, 20.0], egui::Button::new(name).sense(Sense::click_and_drag())).hint("Drag up or down to move it");
            order.item(&r);
        });
    }
    if let Some((from, to)) = order.finish(ui) {
        move_item(&mut now, from, to);
        p.order = now.iter().map(|s| s.to_string()).collect();
    }
}

/// The Layout page of the Theme window.
pub fn page(ui: &mut Ui, l: &mut Layout) {
    let std = Layout::default();
    section(ui, "Ready-made");
    ui.horizontal_wrapped(|ui| {
        for (name, help, p) in Layout::presets() {
            let on = *l == p;
            let (rect, r) = ui.allocate_exact_size(vec2(118.0, 92.0), Sense::click());
            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
            let pic = Rect::from_min_size(rect.min, vec2(118.0, 72.0));
            map(ui.painter(), pic, &p);
            let line = if on { Stroke::new(2.0, pal::accent()) } else if r.hovered() { Stroke::new(1.0, pal::text()) } else { Stroke::new(1.0, pal::border()) };
            ui.painter().rect_stroke(pic, cr(4.0), line, StrokeKind::Outside);
            ui.painter().text(pos2(rect.left() + 2.0, rect.bottom() - 8.0), egui::Align2::LEFT_CENTER, name, fid(12.0), if on { pal::accent() } else { pal::text() });
            if r.hint(help).clicked() {
                *l = p;
            }
        }
    });
    ui.add_space(4.0);
    section(ui, "Main window");
    card(ui, |ui| {
        pick(ui, "Inspector", "The selected track's and clip's settings", &mut l.inspector, std.inspector, &SIDES);
        pick(ui, "Browser", "Files, the project bin and plugins", &mut l.browser, std.browser, &SIDES);
        pick(ui, "Dock", "The tabs with the mixer, piano roll, devices…", &mut l.dock, std.dock, &EDGES);
        ui.checkbox(&mut l.wide_dock, "The dock takes the whole window's length").hint("Under (or beside) the inspector and the browser too, instead of between them");
        pick(ui, "Transport", "Play, tempo, snap… and the row of window buttons", &mut l.transport, std.transport, &ENDS);
        ui.checkbox(&mut l.window_row, "Row of window buttons").hint(format!("Inspector, Browser and a button for each panel. Without it, use the dock's tabs and the keys ({}: inspector, {}: browser)", super::shortcuts::label(super::shortcuts::Cmd::Inspector), super::shortcuts::label(super::shortcuts::Cmd::Browser)));
        pick(ui, "Status bar", "Messages, hints, and how busy the sound engine is", &mut l.status, std.status, &STRIPS);
        pick(ui, "Track names", "In the arrangement", &mut l.headers, std.headers, &SIDES);
        pick(ui, "Master in the mixer", "", &mut l.master, std.master, &SIDES);
    });
    section(ui, "Sample editor and Video page");
    card(ui, |ui| {
        pick(ui, "Tools", "The sample editor's tabs", &mut l.editor_side, std.editor_side, &SIDES);
        pick(ui, "Keyboard", "In the sample editor", &mut l.keyboard, std.keyboard, &STRIPS);
        pick(ui, "Video media", "Files, effects and scenes", &mut l.film_browser, std.film_browser, &SIDES);
        pick(ui, "Video settings", "Settings of the selected clip", &mut l.film_settings, std.film_settings, &SIDES);
        pick(ui, "Video timeline", "", &mut l.timeline, std.timeline, &ENDS);
    });
    section(ui, "Order");
    ui.label(RichText::new("Drag the names to move them; untick what you never use.").small().color(pal::text_dim()));
    ui.horizontal_wrapped(|ui| {
        for (title, k) in [("Transport", 0), ("Inspector", 1), ("Dock tabs", 2)] {
            ui.push_id(k, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(245.0);
                    ui.label(RichText::new(title).strong());
                    match k {
                        0 => parts(ui, &mut l.bar, &BAR),
                        1 => parts(ui, &mut l.inspector_parts, &INSPECTOR),
                        _ => tabs(ui, &mut l.tabs),
                    }
                });
            });
        }
    });
    if *l != std && ui.button("Reset the layout").clicked() {
        *l = std;
    }
}

fn tabs(ui: &mut Ui, names: &mut Vec<String>) {
    let mut now: Vec<Win> = order_of(names).into_iter().filter(|w| crate::daw::Windows::dockable(*w)).collect();
    let mut order = Reorder::new(true);
    for w in &now {
        order.item(&ui.add_sized([210.0, 20.0], egui::Button::new(w.title()).sense(Sense::click_and_drag())).hint("Drag up or down to move its tab"));
    }
    if let Some((from, to)) = order.finish(ui) {
        move_item(&mut now, from, to);
        *names = now.iter().map(|w| format!("{w:?}")).collect();
    }
}

/// A small map of the main window.
fn map(p: &egui::Painter, rect: Rect, l: &Layout) {
    let (line, dim) = (Stroke::new(1.0, pal::separator()), pal::text_dim().gamma_multiply(0.35));
    p.rect_filled(rect, cr(4.0), pal::bg_deep());
    let mut left = rect.shrink(3.0);
    let mut cut = |e: Edge, size: f32, fill: egui::Color32| {
        let (part, rest) = match e {
            Edge::Top => left.split_top_bottom_at_y(left.top() + size),
            Edge::Bottom => {
                let (a, b) = left.split_top_bottom_at_y(left.bottom() - size);
                (b, a)
            }
            Edge::Left => left.split_left_right_at_x(left.left() + size),
            Edge::Right => {
                let (a, b) = left.split_left_right_at_x(left.right() - size);
                (b, a)
            }
        };
        p.rect(part.shrink(0.75), 1.5, fill, line, StrokeKind::Inside);
        left = rest;
        part
    };
    let of = |s: Side| if s == Side::Left { Edge::Left } else { Edge::Right };
    let dock_size = if matches!(l.dock, Edge::Left | Edge::Right) { 36.0 } else { 22.0 };
    let accent = pal::accent().gamma_multiply(0.55);
    cut(l.transport, 9.0, dim);
    match l.status {
        Strip::Top => _ = cut(Edge::Top, 4.0, dim),
        Strip::Bottom => _ = cut(Edge::Bottom, 4.0, dim),
        Strip::Hidden => {}
    }
    if l.wide_dock {
        cut(l.dock, dock_size, accent);
    }
    cut(of(l.inspector), 16.0, pal::wave().gamma_multiply(0.45));
    cut(of(l.browser), 16.0, pal::card());
    if !l.wide_dock {
        cut(l.dock, dock_size, accent);
    }
    let heads = cut(of(l.headers), 9.0, dim);
    for i in 0..3 {
        let y = heads.top() + 4.0 + i as f32 * 7.0;
        if y + 4.0 < left.bottom() {
            let w = left.width() * [0.7, 0.45, 0.85][i];
            p.rect_filled(Rect::from_min_size(pos2(left.left() + 2.0, y), vec2(w - 3.0, 4.0)), 1.0, current().track(i));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_keep_their_order() {
        let all = [("a", "A"), ("b", "B"), ("c", "C")];
        let mut p = Parts::default();
        assert_eq!(p.shown(&all), ["a", "b", "c"]);
        p.order = ["c", "zzz", "a", "c"].map(String::from).to_vec();
        assert_eq!(p.shown(&all), ["c", "a", "b"], "a part it doesn't name follows the one it normally does");
        p.hidden.insert("a".into());
        assert_eq!(p.shown(&all), ["c", "b"]);
    }

    /// Any file gives a layout one can work with, and every panel has a tab.
    #[test]
    fn layouts_are_sound() {
        let mut l: Layout = serde_json::from_str(r#"{"transport": "Left", "tabs": ["Mixer", "Nothing", "Mixer"], "bar": {"hidden": ["play", "x"]}}"#).unwrap();
        l.sanitize();
        assert_eq!((l.transport, l.bar.hidden.len(), l.browser), (Edge::Bottom, 1, Side::Right));
        let t = l.tab_order();
        assert_eq!((t[0], t.len()), (Win::Mixer, Win::ALL.len()));
        for (name, _, p) in Layout::presets() {
            let mut q: Layout = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
            q.sanitize();
            assert_eq!(p, q, "{name}");
        }
    }

    /// The page: a click on a ready-made layout uses it, dragging a name moves the part.
    #[test]
    fn page_by_hand() {
        use egui::{Event, PointerButton, Pos2, RawInput};
        let ctx = egui::Context::default();
        let mut l = Layout::default();
        let frame = |l: &mut Layout, events: Vec<Event>| -> Vec<(String, Pos2)> {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 1400.0))), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| page(ui, l));
            fn walk(s: &egui::Shape, v: &mut Vec<(String, Pos2)>) {
                match s {
                    egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect().center())),
                    egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                    _ => {}
                }
            }
            let mut v = Vec::new();
            out.shapes.iter().for_each(|s| walk(&s.shape, &mut v));
            v
        };
        let press = |p: Pos2, pressed: bool| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(&mut l, vec![]);
        let t = frame(&mut l, vec![]);
        let at = |t: &[(String, Pos2)], s: &str| t.iter().find(|x| x.0 == s).unwrap_or_else(|| panic!("no {s}")).1;
        let p = at(&t, "Mirrored");
        frame(&mut l, vec![Event::PointerMoved(p)]);
        frame(&mut l, vec![press(p, true)]);
        frame(&mut l, vec![press(p, false)]);
        assert_eq!((l.inspector, l.headers), (Side::Right, Side::Right));
        let t = frame(&mut l, vec![]);
        let (a, b) = (at(&t, "Master volume"), at(&t, "Play, Stop, Rec") - vec2(0.0, 6.0));
        frame(&mut l, vec![Event::PointerMoved(a)]);
        frame(&mut l, vec![press(a, true)]);
        frame(&mut l, vec![Event::PointerMoved(a.lerp(b, 0.5))]);
        frame(&mut l, vec![Event::PointerMoved(b)]);
        frame(&mut l, vec![press(b, false)]);
        assert_eq!(l.bar.shown(&BAR)[..2], ["master", "play"]);
    }
}
