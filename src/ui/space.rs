//! Editing a 3D scene (`video::space`) in the Video mode: its objects, cameras and world in the
//! properties, and everything by hand in the picture.

use super::theme::*;
use super::HintExt;
use crate::daw::DawState;
use crate::video::film::FilmKind;
use crate::video::model::Ease;
use crate::video::motion::KEY_EPS;
use crate::video::space::{self, mesh, Copies, Layout, Moves, Node, Now, Push, Shot, Space, View, What, World, WorldKey, M34, P3, V3};
use egui::{pos2, vec2, Color32, Pos2, Rect, RichText, Sense, Stroke, Ui};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Objects,
    Camera,
    World,
}

#[derive(Clone, Debug)]
enum Grab {
    /// The selected object, or points of it.
    Object { points: bool },
    Orbit,
    Pan,
}

#[derive(Clone, Debug)]
struct Drag {
    grab: Grab,
    /// The scene when it began, and where.
    was: Space,
    from: Pos2,
}

pub struct SpaceUi {
    pub sel: Option<u64>,
    pub tab: Tab,
    /// Drags in the picture go into the scene (else they move the clip).
    pub inside: bool,
    /// Points of the selected own shape.
    points: Vec<usize>,
    drag: Option<Drag>,
    /// Sizes of the meshes of the scene, for picking.
    bounds: HashMap<String, (V3, V3)>,
}

impl Default for SpaceUi {
    fn default() -> Self {
        Self { sel: None, tab: Tab::Objects, inside: true, points: Vec::new(), drag: None, bounds: HashMap::new() }
    }
}

/// The scene of a clip and the beat of it at the playhead.
fn scene(d: &DawState, clip: u64) -> Option<(Space, f64)> {
    let c = d.project.video.film.clip(clip)?;
    let s = c.space()?;
    let beat = d.position_beats().clamp(c.start, c.end().max(c.start)) - c.start + s.from;
    Some((s.clone(), beat))
}

/// Put a changed scene back (nothing happens when it can't be drawn: the status says why).
fn put(d: &mut DawState, clip: u64, s: Space) {
    if let Err(e) = s.check() {
        d.status = Some(format!("{e:#}"));
        return;
    }
    let v = &mut d.project.video;
    if let Some(c) = v.film.clip_mut(clip) {
        c.kind = FilmKind::Space(Box::new(s));
    }
    v.next_id = v.next_id.max(v.film.max_id() + 1);
    d.invalidate_video();
}

fn new_id(s: &Space, d: &DawState) -> u64 {
    s.nodes.iter().map(|n| n.id + 1).max().unwrap_or(1).max(d.project.video.next_id).max(d.project.video.film.max_id() + 1)
}

// ---------------------------------------------------------------- values

/// A keyframe button. (pressed, right-clicked)
fn diamond(ui: &mut Ui, any: bool, here: bool) -> (bool, bool) {
    let (r, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    let col = if resp.hovered() || any { pal::accent() } else { pal::text_dim() };
    let (m, k) = (r.center(), 5.0);
    ui.painter().add(egui::Shape::convex_polygon(vec![m - vec2(0.0, k), m + vec2(k, 0.0), m + vec2(0.0, k), m - vec2(k, 0.0)], if here { col } else { Color32::TRANSPARENT }, Stroke::new(lw(1.3), col)));
    let resp = resp.hint(if here { "Take away the keyframe at the playhead (right-click: all of them)" } else { "Keyframe at the playhead: from then on, changing the value at another place moves it between them" });
    (resp.clicked(), resp.secondary_clicked())
}

fn ease_box(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, e: &mut Ease) {
    egui::ComboBox::from_id_salt(id).width(76.0).selected_text(e.label()).show_ui(ui, |ui| {
        for x in Ease::ALL {
            ui.selectable_value(e, x, x.label());
        }
    })
    .response
    .hint("How it goes from this keyframe to the next one");
}

fn num(ui: &mut Ui, v: &mut f32, speed: f64, range: std::ops::RangeInclusive<f32>) -> egui::Response {
    ui.add(egui::DragValue::new(v).speed(speed).range(range).max_decimals(3))
}

fn xyz(ui: &mut Ui, v: &mut V3) {
    for (x, n) in v.iter_mut().zip(["x ", "y ", "z "]) {
        ui.add(egui::DragValue::new(x).speed(0.02).max_decimals(3).prefix(n));
    }
}

/// Every value of `m`: what it is at `beat`, keyframes, its steady change, and what notes do.
/// `own`: "its own notes" is a choice.
fn moves(ui: &mut Ui, m: &mut Moves, props: &[P3], beat: f64, tracks: &[(u64, String)], own: bool) {
    egui::Grid::new("space_moves").num_columns(4).spacing([6.0, 3.0]).show(ui, |ui| {
        for &p in props {
            let l = ui.add(egui::Label::new(p.label()).sense(Sense::click())).hint("Double-click: back to normal");
            let (lo, hi) = p.range();
            let mut v = m.value(p, beat);
            let r = ui.add(egui::DragValue::new(&mut v).range(lo..=hi).speed(if p.is_angle() { 0.5 } else { 0.02 }).suffix(if p.is_angle() { "°" } else { "" }).max_decimals(3));
            if r.changed() {
                m.set(p, beat, v);
            }
            if l.double_clicked() {
                m.unkey(p, None);
                m.at.remove(&p);
                m.per_beat.remove(&p);
            }
            let any = m.keys.contains_key(&p);
            let at = m.keys.get(&p).and_then(|k| k.iter().position(|k| (k.at - beat).abs() <= KEY_EPS));
            ui.horizontal(|ui| {
                let (click, all) = diamond(ui, any, at.is_some());
                if click && at.is_some() {
                    m.unkey(p, Some(beat));
                } else if click {
                    let raw = v - m.per_beat.get(&p).copied().unwrap_or(0.0) * beat as f32;
                    m.key(p, beat, raw, None);
                } else if all && any {
                    m.unkey(p, None);
                } else if let Some(k) = at.and_then(|i| m.keys.get_mut(&p)?.get_mut(i)) {
                    ease_box(ui, ("ease", p), &mut k.ease);
                }
            });
            let mut r = m.per_beat.get(&p).copied().unwrap_or(0.0);
            if ui.add(egui::DragValue::new(&mut r).speed(if p.is_angle() { 0.2 } else { 0.005 }).suffix(" / beat").max_decimals(3)).hint("Changes by this much every beat, all the time").changed() {
                // (what it is now stays)
                if r == 0.0 {
                    m.per_beat.remove(&p);
                } else {
                    m.per_beat.insert(p, r);
                }
            }
            ui.end_row();
        }
    });
    egui::CollapsingHeader::new("Moves with notes").default_open(!m.hits.is_empty()).show(ui, |ui| {
        let mut gone = None;
        for (i, h) in m.hits.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                ui.horizontal(|ui| {
                    let name = h.track.map(|t| tracks.iter().find(|x| x.0 == t).map(|x| x.1.as_str()).unwrap_or("?")).unwrap_or("its own");
                    egui::ComboBox::from_id_salt("push_track").width(84.0).selected_text(name).show_ui(ui, |ui| {
                        if own {
                            ui.selectable_value(&mut h.track, None, "its own").hint("The notes each screen plays itself");
                        }
                        for (id, n) in tracks {
                            ui.selectable_value(&mut h.track, Some(*id), n);
                        }
                    });
                    egui::ComboBox::from_id_salt("push_prop").width(84.0).selected_text(h.prop.label()).show_ui(ui, |ui| {
                        for q in props {
                            ui.selectable_value(&mut h.prop, *q, q.label());
                        }
                    });
                    if ui.small_button("×").clicked() {
                        gone = Some(i);
                    }
                });
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut h.amount).speed(0.01).max_decimals(3)).hint("How far each note pushes it (sizes and distances: a share of it)");
                    let mut ms = h.secs * 1000.0;
                    if ui.add(egui::DragValue::new(&mut ms).range(10.0..=10_000.0).speed(5.0).suffix(" ms").max_decimals(0)).hint("Until it is back").changed() {
                        h.secs = ms / 1000.0;
                    }
                    ui.checkbox(&mut h.alternate, "Both ways").hint("Every other note pushes the other way");
                });
            });
        }
        if let Some(i) = gone {
            m.hits.remove(i);
        }
        let first = if own { Some(None) } else { tracks.first().map(|t| Some(t.0)) };
        if ui.add_enabled(first.is_some(), egui::Button::new("+ Hit")).clicked() {
            m.hits.extend(first.map(|track| Push { track, prop: props[0], amount: 0.2, secs: 0.25, alternate: false }));
        }
    });
}

// ---------------------------------------------------------------- properties

pub fn props(d: &mut DawState, ui: &mut Ui, clip: u64) {
    let Some((mut s, beat)) = scene(d, clip) else { return };
    let was = s.clone();
    if !space::draw::works() {
        ui.label(RichText::new("This computer has no graphics adapter that can draw 3D scenes: the clip shows nothing").color(pal::accent()));
    }
    let tracks: Vec<(u64, String)> = d.project.tracks.iter().filter(|t| !t.clips.is_empty()).map(|t| (t.id, t.name.clone())).collect();
    ui.horizontal(|ui| {
        for (t, n) in [(Tab::Objects, "Objects"), (Tab::Camera, "Camera"), (Tab::World, "World")] {
            if ui.add(egui::Button::new(n).selected(d.film_ui.space.tab == t)).clicked() {
                d.film_ui.space.tab = t;
            }
        }
    });
    ui.checkbox(&mut d.film_ui.space.inside, "Edit in the picture").hint("Drag objects in the picture to move them (Shift: nearer / farther), drag beside them to turn the camera, right-drag to slide it, wheel to go nearer. Off: drags move the clip itself");
    match d.film_ui.space.tab {
        Tab::Objects => objects(d, ui, &mut s, beat, &tracks),
        Tab::Camera => cameras(ui, &mut s, beat, &tracks),
        Tab::World => world(ui, &mut s, beat),
    }
    if s != was {
        put(d, clip, s);
    }
}

fn what_menu(ui: &mut Ui, d: &DawState) -> Option<What> {
    let mut out = None;
    let video: Vec<u64> = d.picture_tracks().iter().map(|t| t.0).collect();
    let square = vec![[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
    let tetra = What::Mesh { points: vec![[-0.5, 0.0, 0.4], [0.5, 0.0, 0.4], [0.0, 0.0, -0.5], [0.0, 0.8, 0.0]], faces: vec![vec![0, 1, 3], vec![1, 2, 3], vec![2, 0, 3], vec![2, 1, 0]], smooth: false };
    let list = [
        ("Screens that play tracks", What::Screens { tracks: video.clone(), voice: 0, dim: 0.4 }),
        ("Text", What::Text(crate::video::text::TextSpec { text: "Text".into(), size: 0.3, ..Default::default() })),
        ("Cube", What::Cube),
        ("Ball", What::Ball { sides: 32 }),
        ("Cylinder", What::Cylinder { top: 1.0, sides: 24 }),
        ("Cone", What::Cylinder { top: 0.0, sides: 24 }),
        ("Ring", What::Ring { thick: 0.1 }),
        ("Turned shape", What::Lathe { points: vec![[0.0, 0.0], [0.3, 0.0], [0.15, 0.3], [0.3, 0.8], [0.0, 1.0]], sides: 24, smooth: true }),
        ("Cut-out shape", What::Extrude { points: square }),
        ("Own shape", tetra),
        ("Light", What::Light),
        ("Group", What::Group),
    ];
    for (n, w) in list {
        let ok = !matches!(w, What::Screens { .. }) || !video.is_empty();
        if ui.add_enabled(ok, egui::Button::new(n)).clicked() {
            out = Some(w);
            ui.close();
        }
    }
    if ui.button("Video or picture…").clicked() {
        out = pick_picture();
        ui.close();
    }
    if ui.button("Model (.obj)…").clicked() {
        out = rfd::FileDialog::new().add_filter("Model", &["obj", "OBJ"]).pick_file().map(|path| What::Model { path });
        ui.close();
    }
    out
}

fn pick_picture() -> Option<What> {
    rfd::FileDialog::new().add_filter("Video or picture", &crate::video::picture_ext()).pick_file().map(|path| What::Picture { path, from: 0.0 })
}

/// The objects in the order they are listed: each one before what belongs to it.
fn tree(s: &Space) -> Vec<(usize, usize)> {
    fn under(s: &Space, p: Option<u64>, depth: usize, out: &mut Vec<(usize, usize)>) {
        for (i, n) in s.nodes.iter().enumerate().filter(|(_, n)| n.parent == p) {
            out.push((i, depth));
            if depth < 32 {
                under(s, Some(n.id), depth + 1, out);
            }
        }
    }
    let mut v = Vec::new();
    under(s, None, 0, &mut v);
    v
}

fn copy_node(s: &mut Space, id: u64, parent: Option<u64>, next: &mut u64) -> Option<u64> {
    let mut n = s.node(id)?.clone();
    let kids: Vec<u64> = s.nodes.iter().filter(|x| x.parent == Some(id)).map(|x| x.id).collect();
    n.id = *next;
    n.parent = parent;
    *next += 1;
    let new = n.id;
    s.nodes.push(n);
    for k in kids {
        copy_node(s, k, Some(new), next);
    }
    Some(new)
}

fn objects(d: &mut DawState, ui: &mut Ui, s: &mut Space, beat: f64, tracks: &[(u64, String)]) {
    let mut sel = d.film_ui.space.sel.filter(|id| s.node(*id).is_some());
    ui.horizontal(|ui| {
        ui.menu_button("+ Object", |ui| {
            if let Some(what) = what_menu(ui, d) {
                let id = new_id(s, d);
                let v = space::view(s, &Now { t: 0.0, beat, spb: 0.5, onsets: &HashMap::new() });
                // where the camera looks, standing on the floor when it does
                let at = [0, 1, 2].map(|k| v.eye[k] - v.back[k] * 6.0);
                let mut n = Node::new(what.label(), what, Moves::of(&[(P3::X, at[0]), (P3::Y, at[1].max(s.world.floor_y)), (P3::Z, at[2])]));
                n.id = id;
                s.nodes.push(n);
                sel = Some(id);
            }
        });
        if ui.add_enabled(sel.is_some(), egui::Button::new("Duplicate")).hint("With everything that belongs to it").clicked() {
            let mut next = new_id(s, d);
            sel = sel.and_then(|id| copy_node(s, id, s.node(id)?.parent, &mut next));
        }
        if ui.add_enabled(sel.is_some(), egui::Button::new("Delete")).clicked() {
            sel.take().into_iter().for_each(|id| s.remove(id));
        }
    });
    egui::ScrollArea::vertical().id_salt("space_tree").max_height(150.0).auto_shrink([false, true]).show(ui, |ui| {
        for (i, depth) in tree(s) {
            let n = &mut s.nodes[i];
            ui.push_id(n.id, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(depth as f32 * 12.0);
                    ui.checkbox(&mut n.visible, "").hint("Show it (and what belongs to it)");
                    let label = if n.name.is_empty() { n.what.label() } else { &n.name };
                    if ui.add(egui::Button::new(RichText::new(label).small()).selected(sel == Some(n.id)).truncate()).clicked() {
                        sel = if sel == Some(n.id) { None } else { Some(n.id) };
                    }
                });
            });
        }
    });
    if sel != d.film_ui.space.sel {
        d.film_ui.space.sel = sel;
        d.film_ui.space.points.clear();
    }
    let Some(id) = sel else { return };
    let others: Vec<(u64, String)> = s.nodes.iter().filter(|n| n.id != id).map(|n| (n.id, if n.name.is_empty() { n.what.label().into() } else { n.name.clone() })).collect();
    let Some(i) = s.nodes.iter().position(|n| n.id == id) else { return };
    let before = s.nodes[i].parent;
    ui.push_id(("node", id), |ui| node(d, ui, &mut s.nodes[i], beat, tracks, &others));
    if s.nodes[i].parent != before && s.check().is_err() {
        s.nodes[i].parent = before;
        d.status = Some("That object belongs to this one already".into());
    }
}

fn head(ui: &mut Ui, t: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(t).color(pal::accent()));
}

fn color(ui: &mut Ui, c: &mut [u8; 3]) {
    egui::color_picker::color_edit_button_srgb(ui, c);
}

fn sources(ui: &mut Ui, tracks: &mut Vec<u64>, video: &[(u64, String)]) {
    ui.horizontal_wrapped(|ui| {
        for (id, name) in video {
            let on = tracks.contains(id);
            if ui.add(egui::Button::new(RichText::new(name).small()).selected(on)).hint("The copies share these tracks: the first shows the first one, and so on round").clicked() {
                if !on {
                    tracks.push(*id);
                } else if tracks.len() > 1 {
                    tracks.retain(|t| t != id);
                }
            }
        }
    });
}

/// What an object is made of (or the picture on it).
fn made_of(ui: &mut Ui, w: &mut What, video: &[(u64, String)], points: &mut Vec<usize>) {
    let count = |ui: &mut Ui, n: &mut u32, lo: u32| {
        ui.label("Sides");
        ui.add(egui::DragValue::new(n).range(lo..=128).speed(0.1));
    };
    match w {
        What::Screens { tracks, voice, dim } => {
            sources(ui, tracks, video);
            ui.horizontal(|ui| {
                ui.label("Voice");
                ui.add(egui::DragValue::new(voice).range(0..=16).speed(0.05).custom_formatter(|v, _| if v < 1.0 { "all".into() } else { format!("{v:.0}") })).hint("Only one note of each chord: 1 is the lowest");
                ui.label("Between notes");
                ui.add(egui::Slider::new(dim, 0.0..=1.0).show_value(false)).hint("How bright it is when no note plays");
            });
        }
        What::Picture { path, from } => {
            ui.horizontal(|ui| {
                if ui.button("Other file…").hint(path.display().to_string()).clicked() {
                    if let Some(What::Picture { path: p, .. }) = pick_picture() {
                        *path = p;
                    }
                }
                ui.label("From");
                ui.add(egui::DragValue::new(from).speed(0.05).suffix(" s").max_decimals(2)).hint("The part of the video it starts at");
            });
        }
        What::Text(t) => {
            ui.add(egui::TextEdit::multiline(&mut t.text).desired_rows(2).desired_width(f32::INFINITY));
            super::daw::video::text_style(ui, 77, t);
        }
        What::Ball { sides } => {
            ui.horizontal(|ui| count(ui, sides, 6));
        }
        What::Cylinder { top, sides } => {
            ui.horizontal(|ui| {
                ui.label("Upper width");
                num(ui, top, 0.01, 0.0..=4.0).hint("0: a cone");
                count(ui, sides, 3);
            });
        }
        What::Ring { thick } => {
            ui.horizontal(|ui| {
                ui.label("Thickness");
                num(ui, thick, 0.002, 0.002..=0.5);
            });
        }
        What::Lathe { points: p, sides, smooth } => {
            outline(ui, p, true);
            ui.horizontal(|ui| {
                count(ui, sides, 3);
                ui.checkbox(smooth, "Rounded");
            });
        }
        What::Extrude { points: p } => outline(ui, p, false),
        What::Mesh { points: p, faces, smooth } => own_shape(ui, p, faces, smooth, points),
        What::Model { path } => {
            if ui.button("Other file…").hint(path.display().to_string()).clicked() {
                if let Some(p) = rfd::FileDialog::new().add_filter("Model", &["obj", "OBJ"]).pick_file() {
                    *path = p;
                }
            }
        }
        What::Cube | What::Light | What::Group => {}
    }
}

/// An outline drawn by hand: drag its points, double-click the line for another, right-click
/// one to take it out. `turned`: it goes round the middle line.
fn outline(ui: &mut Ui, pts: &mut Vec<[f32; 2]>, turned: bool) {
    let side = ui.available_width().min(260.0);
    let (r, resp) = ui.allocate_exact_size(vec2(side, side), Sense::click_and_drag());
    let resp = resp.hint(if turned { "Half of the shape's outline, turned round the middle line. Drag points, double-click to add one, right-click one to take it out" } else { "The shape's outline. Drag points, double-click to add one, right-click one to take it out" });
    let half = pts.iter().flatten().fold(0.5f32, |a, v| a.max(v.abs())) * 1.15;
    let (cx, cy) = (r.center().x, if turned { r.bottom() - side * 0.06 } else { r.center().y });
    let k = if turned { (side * 0.88 / half).min(side * 0.5 / half * 2.0) * 0.5 } else { side * 0.5 / half };
    let to = |p: [f32; 2]| pos2(cx + p[0] * k, cy - p[1] * k);
    let back = |p: Pos2| [(p.x - cx) / k, (cy - p.y) / k].map(|v| (v * 200.0).round() / 200.0);
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(4.0), pal::bg_deep());
    p.line_segment([pos2(cx, r.top()), pos2(cx, r.bottom())], Stroke::new(lw(1.0), pal::bar_line()));
    p.line_segment([pos2(r.left(), cy), pos2(r.right(), cy)], Stroke::new(lw(1.0), pal::bar_line()));
    let id = resp.id.with("point");
    let near = |q: Pos2, pts: &[[f32; 2]]| (0..pts.len()).filter(|&i| to(pts[i]).distance(q) < 9.0).min_by(|a, b| to(pts[*a]).distance(q).total_cmp(&to(pts[*b]).distance(q)));
    if resp.drag_started() {
        let i = ui.input(|i| i.pointer.press_origin()).and_then(|q| near(q, pts));
        ui.data_mut(|m| m.insert_temp(id, i));
    }
    if let (true, Some(q)) = (resp.dragged(), resp.interact_pointer_pos()) {
        if let Some(x) = ui.data(|m| m.get_temp::<Option<usize>>(id)).flatten().and_then(|i| pts.get_mut(i)) {
            *x = back(q);
            if turned {
                x[0] = x[0].abs();
            }
        }
    }
    if let (true, Some(q)) = (resp.double_clicked(), resp.interact_pointer_pos()) {
        if near(q, pts).is_none() {
            // into the side it is nearest to
            let n = pts.len();
            let away = |i: usize| {
                let (a, b) = (to(pts[i]), to(pts[(i + 1) % n]));
                let t = ((q - a).dot(b - a) / (b - a).length_sq().max(1e-6)).clamp(0.0, 1.0);
                (a + (b - a) * t).distance(q)
            };
            let sides = if turned { n - 1 } else { n };
            if let Some(i) = (0..sides).min_by(|a, b| away(*a).total_cmp(&away(*b))) {
                let mut x = back(q);
                if turned {
                    x[0] = x[0].abs();
                }
                pts.insert(i + 1, x);
            }
        }
    }
    if let (true, Some(q)) = (resp.secondary_clicked(), resp.interact_pointer_pos()) {
        if let Some(i) = near(q, pts).filter(|_| pts.len() > if turned { 2 } else { 3 }) {
            pts.remove(i);
        }
    }
    let line: Vec<Pos2> = pts.iter().map(|v| to(*v)).collect();
    let pen = Stroke::new(lw(1.5), pal::accent());
    if turned {
        p.add(egui::Shape::line(line.iter().map(|q| pos2(2.0 * cx - q.x, q.y)).collect(), Stroke::new(lw(1.0), pal::text_dim())));
        p.add(egui::Shape::line(line.clone(), pen));
    } else {
        p.add(egui::Shape::closed_line(line.clone(), pen));
    }
    for q in line {
        p.circle_filled(q, 4.0, pal::accent());
    }
}

/// Points and faces: the selected points are moved, joined and pulled out.
fn own_shape(ui: &mut Ui, pts: &mut Vec<V3>, faces: &mut Vec<Vec<u32>>, smooth: &mut bool, sel: &mut Vec<usize>) {
    sel.retain(|i| *i < pts.len());
    ui.label(RichText::new(format!("{} points, {} faces, {} selected. Click points in the picture (Shift: more of them) and drag them.", pts.len(), faces.len(), sel.len())).small().color(pal::text_dim()));
    if !sel.is_empty() {
        let n = sel.len() as f32;
        let mid: V3 = [0, 1, 2].map(|k| sel.iter().map(|i| pts[*i][k]).sum::<f32>() / n);
        let mut to = mid;
        ui.horizontal(|ui| xyz(ui, &mut to));
        ui.horizontal(|ui| {
            let mut k = 100.0f32;
            ui.label("Spread");
            if ui.add(egui::DragValue::new(&mut k).speed(0.5).range(1.0..=400.0).suffix(" %")).hint("Closer together or farther apart").changed() {
                for i in sel.iter() {
                    for c in 0..3 {
                        pts[*i][c] = mid[c] + (pts[*i][c] - mid[c]) * k / 100.0;
                    }
                }
            }
        });
        for i in sel.iter() {
            for c in 0..3 {
                pts[*i][c] += to[c] - mid[c];
            }
        }
    }
    let inside = |f: &Vec<u32>, sel: &[usize]| f.iter().all(|i| sel.contains(&(*i as usize)));
    ui.horizontal_wrapped(|ui| {
        if ui.button("All").hint("Select every point (again: none)").clicked() {
            *sel = if sel.len() == pts.len() { Vec::new() } else { (0..pts.len()).collect() };
        }
        if ui.button("+ Point").hint("Another point, beside the selected ones").clicked() {
            let from = sel.last().map(|i| pts[*i]).unwrap_or_default();
            pts.push([from[0] + 0.3, from[1], from[2]]);
            *sel = vec![pts.len() - 1];
        }
        if ui.add_enabled(sel.len() >= 3, egui::Button::new("Join")).hint("A face over the selected points, in the order they were selected").clicked() {
            faces.push(sel.iter().map(|i| *i as u32).collect());
        }
        let any = faces.iter().any(|f| inside(f, sel));
        if ui.add_enabled(any, egui::Button::new("Pull out")).hint("The selected faces grow out of the shape: then drag them").clicked() {
            pull_out(pts, faces, sel, 0.25);
        }
        if ui.add_enabled(any, egui::Button::new("Divide")).hint("Each selected face into smaller ones, round a new point in its middle").clicked() {
            let (cut, keep): (Vec<_>, Vec<_>) = std::mem::take(faces).into_iter().partition(|f| inside(f, sel));
            *faces = keep;
            sel.clear();
            for f in cut {
                let mid = [0, 1, 2].map(|k| f.iter().map(|i| pts[*i as usize][k]).sum::<f32>() / f.len() as f32);
                pts.push(mid);
                sel.push(pts.len() - 1);
                let m = pts.len() as u32 - 1;
                faces.extend((0..f.len()).map(|i| vec![f[i], f[(i + 1) % f.len()], m]));
            }
        }
        if ui.add_enabled(any, egui::Button::new("Flip")).hint("Turn the selected faces round, when they are lit from the wrong side").clicked() {
            faces.iter_mut().filter(|f| inside(f, sel)).for_each(|f| f.reverse());
        }
        if ui.add_enabled(any, egui::Button::new("Delete faces")).clicked() {
            faces.retain(|f| !inside(f, sel));
        }
        if ui.add_enabled(!sel.is_empty() && sel.len() < pts.len(), egui::Button::new("Delete points")).hint("And the faces on them").clicked() {
            faces.retain(|f| !f.iter().any(|i| sel.contains(&(*i as usize))));
            let at: Vec<Option<u32>> = (0..pts.len()).scan(0, |n, i| Some(if sel.contains(&i) { None } else { *n += 1; Some(*n - 1) })).collect();
            faces.iter_mut().flatten().for_each(|i| *i = at[*i as usize].unwrap_or(0));
            let mut i = 0;
            pts.retain(|_| {
                i += 1;
                at[i - 1].is_some()
            });
            sel.clear();
        }
    });
    ui.checkbox(smooth, "Rounded").hint("Smooth shading over the edges");
}

/// The faces whose points are all selected move `by` along the way they face, with walls round
/// their outer edge; their new points are selected.
fn pull_out(pts: &mut Vec<V3>, faces: &mut Vec<Vec<u32>>, sel: &mut Vec<usize>, by: f32) {
    let top: Vec<usize> = (0..faces.len()).filter(|&i| faces[i].iter().all(|p| sel.contains(&(*p as usize)))).collect();
    let mut way = [0.0f32; 3];
    // edges with only one of the faces on them get a wall
    let mut edges: Vec<(u32, u32)> = Vec::new();
    for &i in &top {
        let f = &faces[i];
        for k in 0..f.len() {
            let (a, b) = (f[k], f[(k + 1) % f.len()]);
            let c = mesh::cross(pts[a as usize], pts[b as usize]);
            way = [0, 1, 2].map(|k| way[k] + c[k]);
            edges.push((a, b));
        }
    }
    let way = mesh::norm(way);
    let mut new: HashMap<u32, u32> = HashMap::new();
    for i in top.iter().flat_map(|i| faces[*i].clone()) {
        new.entry(i).or_insert_with(|| {
            let p = pts[i as usize];
            pts.push([0, 1, 2].map(|k| p[k] + way[k] * by));
            pts.len() as u32 - 1
        });
    }
    let walls: Vec<Vec<u32>> = edges.iter().filter(|(a, b)| !edges.contains(&(*b, *a))).map(|(a, b)| vec![*a, *b, new[b], new[a]]).collect();
    for &i in &top {
        faces[i].iter_mut().for_each(|p| *p = new[p]);
    }
    faces.extend(walls);
    *sel = new.values().map(|v| *v as usize).collect();
    sel.sort_unstable();
}

fn node(d: &mut DawState, ui: &mut Ui, n: &mut Node, beat: f64, tracks: &[(u64, String)], others: &[(u64, String)]) {
    let video = d.picture_tracks();
    head(ui, n.what.label());
    ui.horizontal(|ui| {
        ui.label("Name");
        ui.text_edit_singleline(&mut n.name);
    });
    ui.horizontal(|ui| {
        ui.menu_button("Make it…", |ui| {
            if let Some(w) = what_menu(ui, d) {
                n.what = w;
            }
        });
        if n.what.is_solid() && !matches!(n.what, What::Mesh { .. }) && ui.button("To own shape").hint("Points and faces to change by hand").clicked() {
            match mesh::to_own(&n.what) {
                Ok(w) => n.what = w,
                Err(e) => d.status = Some(format!("{e:#}")),
            }
        }
        let name = n.parent.and_then(|p| others.iter().find(|o| o.0 == p)).map(|o| o.1.as_str()).unwrap_or("nothing");
        egui::ComboBox::from_id_salt("parent").width(90.0).selected_text(format!("In {name}")).show_ui(ui, |ui| {
            ui.selectable_value(&mut n.parent, None, "nothing");
            for (id, o) in others {
                ui.selectable_value(&mut n.parent, Some(*id), o);
            }
        })
        .response
        .hint("The object it belongs to: it moves, turns and is copied with it");
    });
    made_of(ui, &mut n.what, &video, &mut d.film_ui.space.points);
    if n.what != What::Group {
        head(ui, "Look");
        ui.horizontal(|ui| {
            ui.label("Colour");
            color(ui, &mut n.color);
            if n.what.is_solid() {
                ui.label("Shine");
                ui.add(egui::Slider::new(&mut n.shine, 0.0..=1.0).show_value(false));
            }
            if n.what.is_screen() {
                ui.label("Frame");
                color(ui, &mut n.edge);
                num(ui, &mut n.edge_width, 0.001, 0.0..=0.5).hint("Its width");
                num(ui, &mut n.edge_hue, 1.0, -360.0..=360.0).hint("The frame of each track turned this many degrees round the colour circle from the one before");
            }
        });
        if n.what.is_solid() {
            ui.horizontal(|ui| {
                ui.label("On it");
                if ui.add(egui::Button::new("Nothing").selected(n.skin.is_none())).clicked() {
                    n.skin = None;
                }
                if ui.add_enabled(!video.is_empty(), egui::Button::new("Tracks").selected(matches!(n.skin, Some(What::Screens { .. })))).hint("The note-driven video of tracks, all over it").clicked() {
                    n.skin = Some(What::Screens { tracks: video.iter().map(|t| t.0).collect(), voice: 0, dim: 0.4 });
                }
                if ui.add(egui::Button::new("File…").selected(matches!(n.skin, Some(What::Picture { .. })))).clicked() {
                    n.skin = pick_picture().or(n.skin.take());
                }
                if ui.add(egui::Button::new("Text").selected(matches!(n.skin, Some(What::Text(_))))).clicked() {
                    n.skin = Some(What::Text(crate::video::text::TextSpec { text: "Text".into(), size: 0.3, ..Default::default() }));
                }
            });
            if let Some(s) = &mut n.skin {
                ui.push_id("skin", |ui| made_of(ui, s, &video, &mut Vec::new()));
            }
        }
    }
    head(ui, "Copies");
    copies(ui, &mut n.copies);
    head(ui, "Place and motion");
    let own = matches!(n.shows(), What::Screens { .. });
    moves(ui, &mut n.place, &P3::OBJECT, beat, tracks, own);
}

fn copies(ui: &mut Ui, c: &mut Copies) {
    ui.horizontal(|ui| {
        ui.add(egui::DragValue::new(&mut c.n).range(1..=5000).speed(0.1)).hint("How many there are");
        egui::ComboBox::from_id_salt("layout").width(100.0).selected_text(c.layout.label()).show_ui(ui, |ui| {
            for l in Layout::ALL {
                ui.selectable_value(&mut c.layout, l, l.label());
            }
        });
        if matches!(c.layout, Layout::Grid | Layout::Wall | Layout::Tunnel) {
            ui.add(egui::DragValue::new(&mut c.cols).range(1..=500).speed(0.05).suffix(" across"));
        }
    });
    if c.n < 2 && c.layout == Layout::Row {
        return;
    }
    ui.horizontal(|ui| {
        ui.label("Gap");
        xyz(ui, &mut c.gap);
    });
    ui.horizontal(|ui| {
        if matches!(c.layout, Layout::Wall | Layout::Ring | Layout::Tunnel | Layout::Scatter) {
            ui.label(if c.layout == Layout::Scatter { "Free path" } else { "Radius" });
            num(ui, &mut c.radius, 0.05, 0.0..=10_000.0);
        }
        if c.layout == Layout::Scatter {
            ui.label("Roll of the dice");
            ui.add(egui::DragValue::new(&mut c.seed).speed(0.1));
        }
        ui.label("Late by");
        ui.add(egui::DragValue::new(&mut c.late).speed(0.01).range(-64.0..=64.0).suffix(" beats").max_decimals(3)).hint("Each copy moves this much after the one before: waves");
    });
}

fn cameras(ui: &mut Ui, s: &mut Space, beat: f64, tracks: &[(u64, String)]) {
    let b = if s.repeat > 1e-3 { beat.rem_euclid(s.repeat) } else { beat };
    ui.horizontal(|ui| {
        if ui.button("+ Shot here").hint("A cut at the playhead: another camera, starting from this view").clicked() && !s.shots.iter().any(|x| (x.at - b).abs() < KEY_EPS) {
            add_shot(s, beat, b);
        }
        ui.label("Start over every");
        ui.add(egui::DragValue::new(&mut s.repeat).range(0.0..=4096.0).speed(0.25).suffix(" beats")).hint("The shots repeat (0: once)");
    });
    let now = s.shot_at(beat).map(|x| x.0);
    let mut gone = None;
    for (i, x) in s.shots.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}", i + 1)).color(if now == Some(i) { pal::accent() } else { pal::text_dim() }));
                ui.label("at");
                ui.add(egui::DragValue::new(&mut x.at).range(0.0..=100_000.0).speed(0.05).max_decimals(3)).hint("Beats from the scene's start");
                ui.label("glide");
                ui.add(egui::DragValue::new(&mut x.glide).range(0.0..=1024.0).speed(0.05).max_decimals(2)).hint("Beats it takes to get there from the shot before (0: a cut)");
                if ui.small_button("×").clicked() {
                    gone = Some(i);
                }
            });
        });
    }
    if let Some(i) = gone {
        s.shots.remove(i);
    }
    if !ui.input(|i| i.pointer.any_down()) {
        s.shots.sort_by(|a, b| a.at.total_cmp(&b.at));
    }
    match s.shot_at(beat) {
        Some((i, b)) => {
            head(ui, &format!("Shot {}, at the playhead", i + 1));
            ui.push_id(("shot", i), |ui| moves(ui, &mut s.shots[i].place, &P3::CAMERA, b, tracks, false));
        }
        None => {
            ui.label("No shots yet: add one, or drag in the picture");
        }
    }
}

fn add_shot(s: &mut Space, beat: f64, at: f64) {
    let place = match s.shot_at(beat) {
        Some((i, b)) => Moves::of(&P3::CAMERA.map(|p| (p, s.shots[i].place.value(p, b)))),
        None => Moves::of(&[(P3::Y, 1.5), (P3::Pitch, 8.0), (P3::Dist, 10.0)]),
    };
    let i = s.shots.partition_point(|x| x.at < at);
    s.shots.insert(i, Shot { at, glide: 0.0, place });
}

fn world(ui: &mut Ui, s: &mut Space, beat: f64) {
    let here = s.worlds.iter().position(|k| (k.at - beat).abs() <= KEY_EPS);
    let mut w = s.world_at(beat);
    let was = w;
    ui.horizontal(|ui| {
        ui.label("Changes over time");
        let (click, all) = diamond(ui, !s.worlds.is_empty(), here.is_some());
        if (click && here.is_some() && s.worlds.len() == 1) || (all && !s.worlds.is_empty()) {
            s.world = w;
            s.worlds.clear();
        } else if click {
            match here {
                Some(i) => {
                    s.worlds.remove(i);
                }
                None => world_key(s, beat, w),
            }
        } else if let Some(i) = here {
            ease_box(ui, "world_ease", &mut s.worlds[i].ease);
        }
    });
    egui::Grid::new("space_world").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        ui.label("Sky");
        ui.horizontal(|ui| {
            ui.checkbox(&mut w.sky, "").hint("Off: what is under the clip shows behind the scene");
            color(ui, &mut w.top);
            color(ui, &mut w.bottom);
        });
        ui.end_row();
        for (n, h, v, hi) in [("Stars", "", &mut w.stars, 4.0f32), ("Glow in the sky", "Where the light comes from", &mut w.sun, 4.0)] {
            ui.label(n);
            ui.add(egui::Slider::new(v, 0.0..=hi).show_value(false)).hint(h);
            ui.end_row();
        }
        ui.label("Its colour");
        color(ui, &mut w.sun_color);
        ui.end_row();
        ui.label("Light from");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut w.light_yaw).suffix("° round"));
            ui.add(egui::DragValue::new(&mut w.light_pitch).range(-90.0..=90.0).suffix("° up"));
        });
        ui.end_row();
        ui.label("Light in the shade");
        ui.add(egui::Slider::new(&mut w.ambient, 0.0..=1.0).show_value(false));
        ui.end_row();
        ui.label("Fog");
        num(ui, &mut w.fog, 0.0005, 0.0..=2.0);
        ui.end_row();
        ui.label("Floor");
        ui.horizontal(|ui| {
            ui.checkbox(&mut w.floor, "");
            color(ui, &mut w.floor_color);
            ui.add(egui::DragValue::new(&mut w.floor_y).speed(0.02).prefix("height "));
        });
        ui.end_row();
        ui.label("Mirror");
        ui.add(egui::Slider::new(&mut w.mirror, 0.0..=1.0).show_value(false)).hint("How much of the scene the floor shows");
        ui.end_row();
        ui.label("Squares");
        ui.horizontal(|ui| {
            num(ui, &mut w.grid, 0.02, 0.0..=1000.0).hint("0: none");
            color(ui, &mut w.grid_color);
        });
        ui.end_row();
    });
    if w != was {
        if s.worlds.is_empty() {
            s.world = w;
        } else {
            world_key(s, beat, w);
        }
    }
}

fn world_key(s: &mut Space, at: f64, world: World) {
    match s.worlds.iter_mut().find(|k| (k.at - at).abs() <= KEY_EPS) {
        Some(k) => k.world = world,
        None => {
            let i = s.worlds.partition_point(|k| k.at < at);
            let ease = i.checked_sub(1).map(|i| s.worlds[i].ease).unwrap_or(Ease::Linear);
            s.worlds.insert(i, WorldKey { at, ease, world });
        }
    }
}

// ---------------------------------------------------------------- in the picture

struct Pic {
    r: Rect,
    v: View,
}

impl Pic {
    fn aspect(&self) -> f32 {
        self.r.width() / self.r.height().max(1.0)
    }
    fn at(&self, p: V3) -> Option<Pos2> {
        let (q, _) = self.v.project(p, self.aspect())?;
        Some(self.r.min + vec2(q[0], q[1]) * self.r.size())
    }
    fn ray(&self, p: Pos2) -> V3 {
        let q = (p - self.r.min) / self.r.size();
        self.v.ray([q.x, q.y], self.aspect())
    }
}

/// How far along the ray it meets the box, if it does.
fn meets(m: &M34, (lo, hi): (V3, V3), eye: V3, ray: V3) -> Option<f32> {
    let i = m.inverse()?;
    let (o, e) = (i.point(eye), i.point([0, 1, 2].map(|k| eye[k] + ray[k])));
    let (mut a, mut b) = (0.0f32, f32::MAX);
    for k in 0..3 {
        let dir = e[k] - o[k];
        let (lo, hi) = (lo[k] - 0.02, hi[k] + 0.02);
        if dir.abs() < 1e-9 {
            if o[k] < lo || o[k] > hi {
                return None;
            }
            continue;
        }
        let (x, y) = ((lo - o[k]) / dir, (hi - o[k]) / dir);
        a = a.max(x.min(y));
        b = b.min(x.max(y));
    }
    (a <= b).then_some(a)
}

fn bounds_of(u: &mut SpaceUi, w: &What) -> (V3, V3) {
    if matches!(w, What::Light | What::Group) {
        return ([-0.15; 3], [0.15; 3]);
    }
    if u.bounds.len() > 400 {
        u.bounds.clear();
    }
    let key = if let What::Mesh { points, .. } = w { format!("{points:?}") } else { format!("{w:?}") };
    *u.bounds.entry(key).or_insert_with(|| mesh::build(w).ok().filter(|m| !m.is_empty()).map(|m| mesh::bounds(&m)).unwrap_or(([-0.5; 3], [0.5; 3])))
}

/// Work on the scene of `clip` in the picture (`pic`: where the clip is). Its answer: whether it
/// took the mouse.
pub fn on_picture(d: &mut DawState, ui: &mut Ui, clip: u64, pic: Rect, resp: &egui::Response) -> bool {
    if !d.film_ui.space.inside {
        return false;
    }
    let Some((s, beat)) = scene(d, clip) else { return false };
    let none = HashMap::new();
    let now = Now { t: 0.0, beat, spb: 0.5, onsets: &none };
    let list = space::items(&s, &now);
    let view = Pic { r: pic, v: space::view(&s, &now) };
    let sel = d.film_ui.space.sel;
    let first = |id: u64| list.iter().find(|i| s.nodes[i.node].id == id);
    let own = sel.and_then(|id| s.node(id)).and_then(|n| if let What::Mesh { points, .. } = &n.what { Some(points) } else { None });
    let dots: Vec<(usize, Pos2)> = match (own, sel.and_then(first)) {
        (Some(p), Some(i)) if d.film_ui.space.tab == Tab::Objects => p.iter().enumerate().filter_map(|(k, p)| Some((k, view.at(i.m.point(*p))?))).collect(),
        _ => Vec::new(),
    };
    let dot_at = |p: Pos2| dots.iter().filter(|x| x.1.distance(p) < 9.0).min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p))).map(|x| x.0);
    let pick = |u: &mut SpaceUi, p: Pos2| {
        let ray = view.ray(p);
        list.iter().filter_map(|i| Some((meets(&i.m, bounds_of(u, &s.nodes[i.node].what), view.v.eye, ray)?, s.nodes[i.node].id))).min_by(|a, b| a.0.total_cmp(&b.0)).map(|x| x.1)
    };
    let u: &mut SpaceUi = &mut d.film_ui.space;
    let more = ui.input(|i| i.modifiers.shift || i.modifiers.command);
    let primary = resp.drag_started_by(egui::PointerButton::Primary);
    if primary || resp.drag_started_by(egui::PointerButton::Secondary) || resp.drag_started_by(egui::PointerButton::Middle) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            let grab = if !primary {
                Grab::Pan
            } else if let Some(k) = dot_at(p) {
                if !u.points.contains(&k) {
                    u.points = vec![k];
                }
                Grab::Object { points: true }
            } else {
                match pick(u, p) {
                    Some(id) => {
                        if u.sel != Some(id) {
                            u.points.clear();
                        }
                        (u.sel, u.tab) = (Some(id), Tab::Objects);
                        Grab::Object { points: false }
                    }
                    None => Grab::Orbit,
                }
            };
            u.drag = Some(Drag { grab, was: s.clone(), from: p });
        }
    } else if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            if let Some(k) = dot_at(p) {
                match u.points.iter().position(|x| *x == k) {
                    Some(i) if more => {
                        u.points.remove(i);
                    }
                    _ if more => u.points.push(k),
                    _ => u.points = vec![k],
                }
            } else {
                u.sel = pick(u, p);
                u.points.clear();
                if u.sel.is_some() {
                    u.tab = Tab::Objects;
                }
            }
        }
    }
    let wheel = if resp.contains_pointer() { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
    let mut next: Option<Space> = None;
    if let (Some(g), Some(p)) = (d.film_ui.space.drag.clone(), ui.input(|i| i.pointer.latest_pos())) {
        let by = p - g.from;
        let mut n = g.was.clone();
        match g.grab {
            Grab::Object { points } => {
                if let Some(id) = d.film_ui.space.sel {
                    let depth = ui.input(|i| i.modifiers.shift);
                    drag_object(&mut n, &now, &view, id, by, depth, points.then_some(&d.film_ui.space.points[..]));
                }
            }
            Grab::Orbit | Grab::Pan => {
                if n.shots.is_empty() {
                    add_shot(&mut n, beat, 0.0);
                }
                if let Some((i, b)) = n.shot_at(beat) {
                    let m = &mut n.shots[i].place;
                    let v = |m: &Moves, q| m.value(q, b);
                    if matches!(g.grab, Grab::Orbit) {
                        let (yaw, pitch) = (v(m, P3::Yaw) - by.x * 0.3, v(m, P3::Pitch) + by.y * 0.3);
                        m.set(P3::Yaw, b, yaw);
                        m.set(P3::Pitch, b, pitch.clamp(-89.0, 89.0));
                    } else {
                        let k = v(m, P3::Dist) * (v(m, P3::Fov).to_radians() * 0.5).tan() * 2.0 / pic.height().max(1.0);
                        for (c, q) in [P3::X, P3::Y, P3::Z].into_iter().enumerate() {
                            let x = v(m, q) + (-view.v.right[c] * by.x + view.v.up[c] * by.y) * k;
                            m.set(q, b, x);
                        }
                    }
                }
            }
        }
        next = Some(n);
    } else if wheel != 0.0 {
        let mut n = s.clone();
        if n.shots.is_empty() {
            add_shot(&mut n, beat, 0.0);
        }
        if let Some((i, b)) = n.shot_at(beat) {
            let m = &mut n.shots[i].place;
            let x = m.value(P3::Dist, b) * (-wheel * 0.003).exp();
            m.set(P3::Dist, b, x);
        }
        next = Some(n);
    }
    if let Some(n) = next.filter(|n| *n != s) {
        put(d, clip, n);
    }
    if ui.input(|i| i.pointer.any_released()) {
        d.film_ui.space.drag = None;
    }

    // the selected object's boxes, and its points
    let p = ui.painter_at(pic);
    if let Some(id) = d.film_ui.space.sel {
        let what = s.node(id).map(|n| n.what.clone()).unwrap_or(What::Group);
        let (lo, hi) = bounds_of(&mut d.film_ui.space, &what);
        let group = [space::above(&s, &now, id)];
        let of: Vec<M34> = if what == What::Group { s.node(id).map(|n| { let v = |q| n.place.value(q, beat); group[0].mul(&M34::at(v(P3::X), v(P3::Y), v(P3::Z))) }).into_iter().collect() } else { list.iter().filter(|i| s.nodes[i.node].id == id).take(60).map(|i| i.m).collect() };
        for m in of {
            let c: Vec<Option<Pos2>> = (0..8).map(|k| view.at(m.point([if k & 1 > 0 { hi[0] } else { lo[0] }, if k & 2 > 0 { hi[1] } else { lo[1] }, if k & 4 > 0 { hi[2] } else { lo[2] }]))).collect();
            for (a, b) in (0..8usize).flat_map(|a| [1, 2, 4].map(|x| (a, a ^ x))).filter(|(a, b)| a < b) {
                if let (Some(a), Some(b)) = (c[a], c[b]) {
                    p.line_segment([a, b], Stroke::new(lw(1.2), pal::accent()));
                }
            }
        }
    }
    for (k, q) in &dots {
        let on = d.film_ui.space.points.contains(k);
        p.circle(*q, if on { 5.0 } else { 3.5 }, if on { pal::accent() } else { pal::bg_deep() }, Stroke::new(lw(1.2), pal::accent()));
    }
    true
}

/// Move an object (or points of it) with the pointer, as far away as it is; `depth`: up and
/// down goes away and nearer.
fn drag_object(s: &mut Space, now: &Now, view: &Pic, id: u64, by: egui::Vec2, depth: bool, points: Option<&[usize]>) {
    let list = space::items(s, now);
    let item = list.iter().find(|i| s.nodes[i.node].id == id).map(|i| i.m);
    let base = space::above(s, now, id);
    let Some(n) = s.nodes.iter_mut().find(|n| n.id == id) else { return };
    let at = item.unwrap_or_else(|| base.mul(&M34::at(n.place.value(P3::X, now.beat), n.place.value(P3::Y, now.beat), n.place.value(P3::Z, now.beat)))).pos();
    let e = mesh::sub(at, view.v.eye);
    let ahead = -(e[0] * view.v.back[0] + e[1] * view.v.back[1] + e[2] * view.v.back[2]);
    let k = ahead.max(0.1) * (view.v.fov.to_radians() * 0.5).tan() * 2.0 / view.r.height().max(1.0);
    let way: V3 = [0, 1, 2].map(|c| if depth { view.v.right[c] * by.x * k + view.v.back[c] * by.y * k * 2.0 } else { view.v.right[c] * by.x * k - view.v.up[c] * by.y * k });
    // into what it is placed in
    let turned = |m: &M34| m.inverse().map(|i| mesh::sub(i.point(way), i.point([0.0; 3])));
    match points {
        Some(sel) => {
            if let (What::Mesh { points, .. }, Some(w)) = (&mut n.what, item.as_ref().and_then(turned)) {
                for i in sel {
                    if let Some(p) = points.get_mut(*i) {
                        *p = [0, 1, 2].map(|c| p[c] + w[c]);
                    }
                }
            }
        }
        None => {
            if let Some(w) = turned(&base) {
                for (c, q) in [P3::X, P3::Y, P3::Z].into_iter().enumerate() {
                    if w[c].abs() > 1e-6 {
                        let v = n.place.value(q, now.beat) + w[c];
                        n.place.set(q, now.beat, v);
                    }
                }
            }
        }
    }
}

/// The + 3D scene menu.
pub fn menu(ui: &mut Ui) -> Option<String> {
    let mut out = None;
    for n in space::presets::NAMES.iter().rev() {
        let (label, help) = if *n == "Empty" { ("Empty scene", "Build your own from scratch") } else { (*n, "A scene to start from: everything in it can be changed") };
        if ui.button(label).hint(help).clicked() {
            out = Some(n.to_string());
            ui.close();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    struct W {
        ctx: egui::Context,
        d: DawState,
        clip: u64,
        t: f64,
    }

    const PIC: Rect = Rect { min: Pos2::ZERO, max: Pos2 { x: 800.0, y: 450.0 } };

    impl W {
        fn new(nodes: Vec<Node>) -> Self {
            let mut d = DawState::new();
            let op = serde_json::from_value(serde_json::json!({ "op": "add", "space": "Empty", "start": 0, "len": 16 })).unwrap();
            let clip = d.film_edit(&[op]).unwrap()[0][0];
            let (mut s, _) = scene(&d, clip).unwrap();
            s.nodes = nodes;
            s.shots = vec![Shot { place: Moves::of(&[(P3::Dist, 5.0)]), ..Default::default() }];
            put(&mut d, clip, s);
            let mut w = Self { ctx: egui::Context::default(), d, clip, t: 0.0 };
            w.frame(vec![]);
            w.frame(vec![]);
            w
        }
        /// The picture on the left, the properties on the right.
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Pos2)> {
            self.t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 1400.0))), time: Some(self.t), events, ..Default::default() };
            let (d, clip) = (&mut self.d, self.clip);
            let out = self.ctx.run_ui(input, |ui| {
                let r = ui.interact(PIC, egui::Id::NULL.with("pic"), Sense::click_and_drag());
                on_picture(d, ui, clip, PIC, &r);
                let side = Rect::from_min_max(pos2(820.0, 0.0), pos2(1200.0, 1400.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(side), |ui| props(d, ui, clip));
            });
            out.shapes.iter().filter_map(|c| if let egui::Shape::Text(t) = &c.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect().center())) } else { None }).collect()
        }
        fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
            self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
        }
        fn drag(&mut self, a: Pos2, b: Pos2, button: PointerButton) {
            self.frame(vec![Event::PointerMoved(a)]);
            self.button(a, button, true);
            for i in 1..=4 {
                self.frame(vec![Event::PointerMoved(a + (b - a) * (i as f32 / 4.0))]);
            }
            self.button(b, button, false);
            self.frame(vec![]);
        }
        fn click(&mut self, p: Pos2) {
            self.frame(vec![Event::PointerMoved(p)]);
            self.button(p, PointerButton::Primary, true);
            self.button(p, PointerButton::Primary, false);
            self.frame(vec![]);
        }
        fn press(&mut self, label: &str) {
            let p = self.frame(vec![]).into_iter().find(|l| l.0 == label).unwrap_or_else(|| panic!("no {label}")).1;
            self.click(p);
        }
        fn s(&self) -> Space {
            scene(&self.d, self.clip).unwrap().0
        }
    }

    #[test]
    fn objects_and_camera_by_hand() {
        let mut parent = Node { id: 1, ..Node::new("g", What::Group, Moves::of(&[(P3::Yaw, 90.0), (P3::Size, 2.0)])) };
        parent.copies.n = 1;
        let mut w = W::new(vec![parent, Node { id: 2, parent: Some(1), ..Node::new("c", What::Cube, Moves::default()) }]);
        let mid = PIC.center();
        // 100 px to the right, 5 away, 50 degrees over 450 px
        w.drag(mid, mid + vec2(100.0, 0.0), PointerButton::Primary);
        let far = 100.0 * 5.0 * 25f32.to_radians().tan() * 2.0 / 450.0;
        let n = w.s().node(2).unwrap().clone();
        assert_eq!(w.d.film_ui.space.sel, Some(2));
        assert!((n.place.value(P3::Z, 0.0) - far / 2.0).abs() < 1e-3 && n.place.value(P3::X, 0.0).abs() < 1e-3, "in its group, turned and twice as big: {:?}", n.place);
        // beside it: the camera turns; right button: it slides
        w.drag(pos2(60.0, 60.0), pos2(160.0, 60.0), PointerButton::Primary);
        assert!((w.s().shots[0].place.value(P3::Yaw, 0.0) + 30.0).abs() < 1e-3);
        w.drag(pos2(60.0, 60.0), pos2(60.0, 160.0), PointerButton::Secondary);
        assert!((w.s().shots[0].place.value(P3::Y, 0.0) - far).abs() < 1e-3);
        // a click on nothing lets go
        w.click(pos2(30.0, 420.0));
        assert_eq!(w.d.film_ui.space.sel, None);
        w.press("Camera");
        w.press("+ Shot here");
        assert_eq!(w.s().shots.len(), 1, "there is one at this beat");
        w.press("World");
        w.press("Objects");
        w.press("c");
        w.press("Duplicate");
        assert_eq!(w.s().nodes.len(), 3);
        w.press("Delete");
        assert_eq!(w.s().nodes.len(), 2);
    }

    #[test]
    fn own_shapes_are_pulled_out() {
        let mut w = W::new(vec![Node { id: 1, ..Node::new("c", What::Cube, Moves::default()) }]);
        w.click(PIC.center());
        w.press("To own shape");
        let shape = |w: &W| if let What::Mesh { points, faces, .. } = &w.s().nodes[0].what { (points.clone(), faces.clone()) } else { panic!() };
        assert_eq!((shape(&w).0.len(), shape(&w).1.len()), (8, 6));
        // the front face, by its points
        let front: Vec<usize> = (0..8).filter(|i| shape(&w).0[*i][2] > 0.0).collect();
        w.d.film_ui.space.points = front;
        w.frame(vec![]);
        w.press("Pull out");
        let (p, f) = shape(&w);
        assert_eq!((p.len(), f.len(), w.d.film_ui.space.points.len()), (12, 10, 4));
        assert!(p[8..].iter().all(|p| (p[2] - 0.75).abs() < 1e-5), "{p:?}");
        // still closed: every edge has a face on both sides
        let e: Vec<(u32, u32)> = f.iter().flat_map(|f| (0..f.len()).map(|i| (f[i], f[(i + 1) % f.len()]))).collect();
        assert!(e.iter().all(|(a, b)| e.contains(&(*b, *a))));
        w.press("Delete points");
        assert_eq!(shape(&w).0.len(), 8);
        // one point, dragged in the picture
        let view = Pic { r: PIC, v: space::view(&w.s(), &Now { t: 0.0, beat: 0.0, spb: 0.5, onsets: &HashMap::new() }) };
        let i = shape(&w).0.iter().position(|p| p[2] > 0.0 && p[0] > 0.0 && p[1] > 0.0).unwrap();
        let at = view.at(shape(&w).0[i]).unwrap();
        w.drag(at, at + vec2(40.0, -20.0), PointerButton::Primary);
        let q = shape(&w).0[i];
        assert!(q[0] > 0.6 && q[1] > 0.55 && (q[2] - 0.5).abs() < 1e-4, "{q:?}");
        assert_eq!(w.d.film_ui.space.sel, Some(1));
    }
}
