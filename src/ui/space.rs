//! Editing a 3D scene (`video::space`) in the Video mode: its objects in a tree on the left, the
//! settings of the selected one (or the camera, or the world) on the right, and everything by hand
//! in the picture, seen through the scene's camera or from anywhere.

use super::film::{key_nav, KeyClick};
use super::icons::{self, Icon};
use super::shortcuts::{on, with_key, Cmd};
use super::theme::*;
use super::HintExt;
use crate::daw::DawState;
use crate::video::film::FilmKind;
use crate::video::model::{Ease, Fit};
use crate::video::motion::{Key, KEY_EPS};
use crate::video::film::Pic as FilmPic;
use crate::video::snap::VideoSnap;
use crate::video::space::carve::{self, Carve};
use crate::video::space::{self, mesh, Copies, Layout, Moves, Node, Now, Push, Shot, Side, Space, SpaceSnap, View, What, World, WorldKey, M34, P3, V3};
use egui::{pos2, vec2, Align2, Color32, Pos2, Rect, RichText, Sense, Stroke, Ui};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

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
    /// Along (or round) one of the handles: x, y, z, or all of them (sizes).
    Handle(usize),
    Orbit,
    Pan,
}

#[derive(Clone, Debug)]
struct Drag {
    grab: Grab,
    /// The scene (and the free view) when it began, and where.
    was: Space,
    free: Option<Moves>,
    from: Pos2,
}

/// What the handles in the picture change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Move,
    Turn,
    Scale,
}

/// A keyframe of a scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SceneKey {
    Node(u64, P3),
    /// Of one side of an object: its place in the object's list.
    Side(u64, usize, P3),
    Shot(usize, P3),
    /// Where the shots begin.
    Shots,
    World,
    /// One of the world's numbers (`World::NUMBERS`), in the graph.
    WorldNum(usize),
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
    pub tool: Tool,
    /// Looking around without touching the scene's camera: the view.
    pub free: Option<Moves>,
    /// Without the clip's effects, to see what one does.
    pub plain: bool,
    grid: bool,
    folded: HashSet<u64>,
    find: String,
    rename: Option<(u64, String)>,
    /// The chosen side of the selected object.
    pub side: String,
    /// The faces of the last shape that was looked at, by side, and the outline of a side.
    solid: Option<(What, Arc<(mesh::Mesh, Vec<usize>)>)>,
    mark: Option<(What, String, Vec<[V3; 2]>)>,
    /// What to do with the selected object's shape, once its settings are drawn.
    carve: Option<Carve>,
    bevel: (f32, u32),
}

impl SpaceUi {
    fn solid(&mut self, w: &What) -> Option<Arc<(mesh::Mesh, Vec<usize>)>> {
        if self.solid.as_ref().is_none_or(|s| s.0 != *w) {
            self.solid = Some((w.clone(), Arc::new(mesh::with_sides(w).unwrap_or_default())));
        }
        self.solid.as_ref().map(|s| s.1.clone()).filter(|m| !m.0.is_empty())
    }

    /// The side of a shape at `m` that a ray meets first.
    fn side_at(&mut self, w: &What, m: &M34, eye: V3, ray: V3) -> Option<String> {
        if !w.has_sides() {
            return None;
        }
        let solid = self.solid(w)?;
        let i = m.inverse()?;
        let o = i.point(eye);
        let to = mesh::sub(i.point([0, 1, 2].map(|k| eye[k] + ray[k])), o);
        let dot = |a: V3, b: V3| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let hit = |t: &[mesh::Vertex]| -> Option<f32> {
            let (a, b) = (mesh::sub(t[1].pos, t[0].pos), mesh::sub(t[2].pos, t[0].pos));
            let p = mesh::cross(to, b);
            let d = dot(a, p);
            if d.abs() < 1e-12 {
                return None;
            }
            let s = mesh::sub(o, t[0].pos);
            let u = dot(s, p) / d;
            let q = mesh::cross(s, a);
            let v = dot(to, q) / d;
            let at = dot(b, q) / d;
            (u >= 0.0 && v >= 0.0 && u + v <= 1.0 && at > 0.0).then_some(at)
        };
        let k = solid.0.chunks_exact(3).zip(&solid.1).filter_map(|(t, k)| Some((hit(t)?, *k))).min_by(|a, b| a.0.total_cmp(&b.0))?.1;
        w.side_names().get(k).cloned()
    }

    /// The lines round the chosen side.
    fn outline(&mut self, w: &What) -> Vec<[V3; 2]> {
        let Some(k) = w.side(&self.side).filter(|_| w.has_sides()) else { return Vec::new() };
        if let Some(m) = self.mark.as_ref().filter(|m| m.0 == *w && m.1 == self.side) {
            return m.2.clone();
        }
        let mut lines = Vec::new();
        if let Some(solid) = self.solid(w) {
            let id = |p: V3| p.map(|v| (v * 20_000.0).round() as i64);
            let mut n: HashMap<[[i64; 3]; 2], ([V3; 2], usize)> = HashMap::new();
            for (t, _) in solid.0.chunks_exact(3).zip(&solid.1).filter(|x| *x.1 == k) {
                for i in 0..3 {
                    let (a, b) = (t[i].pos, t[(i + 1) % 3].pos);
                    let mut e = [id(a), id(b)];
                    e.sort_unstable();
                    n.entry(e).or_insert(([a, b], 0)).1 += 1;
                }
            }
            // (edges between two of its triangles are inside it)
            lines = n.into_values().filter(|x| x.1 == 1).map(|x| x.0).take(4000).collect();
        }
        self.mark = Some((w.clone(), self.side.clone(), lines.clone()));
        lines
    }
}

impl Default for SpaceUi {
    fn default() -> Self {
        Self { sel: None, tab: Tab::Objects, inside: true, points: Vec::new(), drag: None, bounds: HashMap::new(), tool: Tool::Move, free: None, plain: false, grid: true, folded: HashSet::new(), find: String::new(), rename: None, side: String::new(), solid: None, mark: None, carve: None, bevel: (0.05, 1) }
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
pub fn put(d: &mut DawState, clip: u64, s: Space) {
    if let Err(e) = s.check() {
        d.status = Some(format!("{e:#}"));
        return;
    }
    let_go(&mut d.film_ui.space, &s);
    let v = &mut d.project.video;
    if let Some(c) = v.film.clip_mut(clip) {
        c.kind = FilmKind::Space(Box::new(s));
    }
    v.next_id = crate::collab::ids::raise(v.next_id, v.film.ids());
    d.invalidate_video();
}

/// A locked object can't stay selected.
fn let_go(u: &mut SpaceUi, s: &Space) {
    if u.sel.and_then(|id| s.node(id)).is_some_and(|n| s.in_lock(n)) {
        u.sel = None;
        u.points.clear();
    }
}

/// Lock the selected object, or unlock them all.
pub fn set_locks(d: &mut DawState, clip: u64, lock: bool) {
    let Some((mut s, _)) = scene(d, clip) else { return };
    let sel = d.film_ui.space.sel;
    s.nodes.iter_mut().filter(|n| !lock || Some(n.id) == sel).for_each(|n| n.locked = lock);
    put(d, clip, s);
}

/// The scene as the picture shows it: from the free view, if that is on.
fn seen(u: &SpaceUi, s: &Space) -> Space {
    match &u.free {
        Some(v) => Space { shots: vec![Shot { at: 0.0, glide: 0.0, place: v.clone() }], repeat: 0.0, ..s.clone() },
        None => s.clone(),
    }
}

/// The preview's picture of the selected scene: from the free view, without effects.
pub fn look(d: &DawState, snap: Arc<VideoSnap>) -> Arc<VideoSnap> {
    let u = &d.film_ui.space;
    let (Some(id), true) = (d.film_ui.sel.last(), u.free.is_some() || u.plain) else { return snap };
    let mut v = (*snap).clone();
    if let Some(f) = v.film.as_mut() {
        for i in Arc::make_mut(f).items.iter_mut().filter(|i| i.clip == *id) {
            if let FilmPic::Space(l, s) = &mut i.pic {
                *s = Arc::new(SpaceSnap { space: seen(u, &s.space), onsets: s.onsets.clone(), beat: s.beat });
                if u.plain {
                    l.fx.clear();
                }
            }
        }
    }
    Arc::new(v)
}

// ---------------------------------------------------------------- keyframes in rows

type Lane = (SceneKey, String, Vec<(f64, Option<Ease>)>);

/// Everything with keyframes, in beats of the scene.
pub fn lanes(s: &Space) -> Vec<Lane> {
    let mut v: Vec<Lane> = Vec::new();
    if s.shots.len() > 1 {
        v.push((SceneKey::Shots, "Camera shots".into(), s.shots.iter().map(|x| (x.at, None)).collect()));
    }
    for (i, x) in s.shots.iter().enumerate() {
        v.extend(x.place.keys.iter().map(|(p, k)| (SceneKey::Shot(i, *p), format!("Shot {}: {}", i + 1, p.label()), k.iter().map(|k| (x.at + k.at, Some(k.ease))).collect())));
    }
    if !s.worlds.is_empty() {
        v.push((SceneKey::World, "World".into(), s.worlds.iter().map(|k| (k.at, Some(k.ease))).collect()));
    }
    for n in &s.nodes {
        v.extend(n.place.keys.iter().map(|(p, k)| (SceneKey::Node(n.id, *p), format!("{}: {}", title(n), p.label()), k.iter().map(|k| (k.at, Some(k.ease))).collect())));
        for (i, side) in n.sides.iter().enumerate() {
            v.extend(side.place.keys.iter().map(|(p, k)| (SceneKey::Side(n.id, i, *p), format!("{}, {}: {}", title(n), side.side, p.label()), k.iter().map(|k| (k.at, Some(k.ease))).collect())));
        }
    }
    v
}

/// The values a row is of, and where its time begins.
fn row_of(s: &mut Space, k: SceneKey) -> Option<(&mut Moves, P3, f64)> {
    match k {
        SceneKey::Node(id, p) => s.nodes.iter_mut().find(|n| n.id == id).map(|n| (&mut n.place, p, 0.0)),
        SceneKey::Side(id, i, p) => s.nodes.iter_mut().find(|n| n.id == id)?.sides.get_mut(i).map(|x| (&mut x.place, p, 0.0)),
        SceneKey::Shot(i, p) => s.shots.get_mut(i).map(|x| (x.at, &mut x.place)).map(|(at, m)| (m, p, at)),
        _ => None,
    }
}

const NEAR: f64 = 1e-3;

/// The world's numbers and the shots as keyframes, in beats of the scene.
pub fn number_keys(s: &Space, k: SceneKey) -> Option<Vec<Key>> {
    match k {
        SceneKey::WorldNum(i) if !s.worlds.is_empty() && i < World::NUMBERS.len() => Some(s.worlds.iter().map(|k| { let mut w = k.world; Key { at: k.at, v: *w.numbers()[i], ease: k.ease } }).collect()),
        // (a shot's height in the graph is how long it glides)
        SceneKey::Shots if !s.shots.is_empty() => Some(s.shots.iter().map(|x| Key { at: x.at, v: x.glide as f32, ease: Ease::Hold }).collect()),
        _ => None,
    }
}

/// Set one of those: at `at`, what was at `from` when it is moved.
pub fn set_number(s: &mut Space, k: SceneKey, from: Option<f64>, at: f64, v: Option<f32>, ease: Option<Ease>) {
    let at = if k == SceneKey::Shots { at.max(0.0) } else { at };
    if let Some(from) = from.filter(|f| (f - at).abs() > NEAR) {
        move_key(s, k, from, at);
    }
    match k {
        SceneKey::Shots => {
            if !s.shots.iter().any(|x| (x.at - at).abs() < NEAR) {
                add_shot(s, at, at);
            }
            if let (Some(x), Some(v)) = (s.shots.iter_mut().find(|x| (x.at - at).abs() < NEAR), v) {
                x.glide = v.clamp(0.0, 1024.0) as f64;
            }
        }
        SceneKey::WorldNum(i) => {
            if !s.worlds.iter().any(|x| (x.at - at).abs() < NEAR) {
                let w = s.world_at(at);
                world_key(s, at, w);
            }
            if let Some(x) = s.worlds.iter_mut().find(|x| (x.at - at).abs() < NEAR) {
                if let (Some(v), Some(n)) = (v, x.world.numbers().into_iter().nth(i)) {
                    // (light can come from below; nothing else goes under 0 but the floor)
                    *n = if matches!(i, 2 | 3 | 6) { v } else { v.max(0.0) };
                }
                x.ease = ease.unwrap_or(x.ease);
            }
        }
        _ => {}
    }
}

pub fn move_key(s: &mut Space, k: SceneKey, from: f64, to: f64) {
    match k {
        SceneKey::Shots => {
            if let Some(x) = s.shots.iter_mut().find(|x| (x.at - from).abs() < NEAR) {
                x.at = to.max(0.0);
            }
            s.shots.sort_by(|a, b| a.at.total_cmp(&b.at));
        }
        SceneKey::World | SceneKey::WorldNum(_) => {
            if let Some(i) = s.worlds.iter().position(|x| (x.at - from).abs() < NEAR) {
                let x = s.worlds.remove(i);
                s.worlds.retain(|y| (y.at - to).abs() > NEAR);
                let i = s.worlds.partition_point(|y| y.at < to);
                s.worlds.insert(i, WorldKey { at: to, ..x });
            }
        }
        _ => {
            let Some((m, p, on)) = row_of(s, k) else { return };
            let Some(v) = m.keys.get_mut(&p) else { return };
            if let Some(i) = v.iter().position(|x| (x.at + on - from).abs() < NEAR) {
                let x = v.remove(i);
                m.key(p, to - on, x.v, Some(x.ease));
            }
        }
    }
}

pub fn ease_key(s: &mut Space, k: SceneKey, at: f64, e: Ease) {
    if matches!(k, SceneKey::World | SceneKey::WorldNum(_)) {
        s.worlds.iter_mut().filter(|x| (x.at - at).abs() < NEAR).for_each(|x| x.ease = e);
    } else if let Some((m, p, on)) = row_of(s, k) {
        m.keys.get_mut(&p).into_iter().flatten().filter(|x| (x.at + on - at).abs() < NEAR).for_each(|x| x.ease = e);
    }
}

pub fn delete_key(s: &mut Space, k: SceneKey, at: f64) {
    match k {
        SceneKey::Shots => s.shots.retain(|x| (x.at - at).abs() > NEAR),
        SceneKey::World | SceneKey::WorldNum(_) => {
            if s.worlds.len() == 1 {
                s.world = s.worlds[0].world;
            }
            s.worlds.retain(|x| (x.at - at).abs() > NEAR);
        }
        _ => {
            if let Some((m, p, on)) = row_of(s, k) {
                m.unkey(p, Some(at - on));
            }
        }
    }
}

// ---------------------------------------------------------------- the objects

fn title(n: &Node) -> &str {
    if n.name.is_empty() { n.what.label() } else { &n.name }
}

fn icon(w: &What) -> Icon {
    match w {
        What::Screens { .. } => Icon::Screen,
        What::Picture { .. } => Icon::Picture,
        What::Text(_) => Icon::Text,
        What::Cube => Icon::Cube,
        What::Ball { .. } => Icon::Ball,
        What::Cylinder { .. } | What::Lathe { .. } => Icon::Cylinder,
        What::Ring { .. } => Icon::Ring,
        What::Extrude { .. } | What::Mesh { .. } | What::Model { .. } => Icon::Shape,
        What::Light => Icon::Light,
        What::Group => Icon::Group,
    }
}

/// Hide or show, or solo, an object.
pub fn switch(d: &mut DawState, clip: u64, id: u64, solo: bool) {
    let Some((mut s, _)) = scene(d, clip) else { return };
    if let Some(n) = s.nodes.iter_mut().find(|n| n.id == id) {
        if solo {
            n.solo = !n.solo;
        } else {
            n.visible = !n.visible;
        }
    }
    put(d, clip, s);
}

pub fn show_all(d: &mut DawState, clip: u64) {
    let Some((mut s, _)) = scene(d, clip) else { return };
    s.nodes.iter_mut().for_each(|n| (n.visible, n.solo) = (true, false));
    put(d, clip, s);
}

/// Shortcuts while a 3D scene is selected. Whether one was taken that the timeline has too.
pub fn keys(d: &mut DawState, ui: &Ui, clip: u64) -> bool {
    for (c, t) in [(Cmd::SpaceMove, Tool::Move), (Cmd::SpaceTurn, Tool::Turn), (Cmd::SpaceScale, Tool::Scale)] {
        if on(ui, c) {
            d.film_ui.space.tool = t;
        }
    }
    if on(ui, Cmd::SpaceFree) {
        toggle_free(d, clip);
    }
    if on(ui, Cmd::SpaceFocus) {
        focus(d, clip);
    }
    // an object is picked: Delete and Duplicate are for it, not for the whole scene
    let Some(id) = d.film_ui.space.sel.filter(|_| d.film_ui.left == super::film::Left::Scene) else { return false };
    if on(ui, Cmd::Deselect) {
        d.film_ui.space.sel = None;
        return true;
    }
    let (gone, twice) = (on(ui, Cmd::Delete), on(ui, Cmd::Duplicate));
    if gone || twice {
        if let Some((mut s, _)) = scene(d, clip) {
            act(d, &mut s, id, if gone { Act::Delete } else { Act::Duplicate });
            put(d, clip, s);
        }
        return true;
    }
    false
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Delete,
    Duplicate,
    Group,
}

fn act(d: &mut DawState, s: &mut Space, id: u64, a: Act) {
    let mut next = new_id(s, d);
    match a {
        Act::Delete => {
            s.remove(id);
            d.film_ui.space.sel = None;
        }
        Act::Duplicate => {
            let parent = s.node(id).and_then(|n| n.parent);
            d.film_ui.space.sel = copy_node(s, id, parent, &mut next);
        }
        Act::Group => {
            let Some(n) = s.nodes.iter_mut().find(|n| n.id == id) else { return };
            let g = Node { id: next, parent: n.parent, ..Node::new("Group", What::Group, Moves::default()) };
            n.parent = Some(next);
            s.nodes.push(g);
            d.film_ui.space.sel = Some(next);
        }
    }
}

pub fn toggle_free(d: &mut DawState, clip: u64) {
    let Some((s, beat)) = scene(d, clip) else { return };
    d.film_ui.space.free = match d.film_ui.space.free {
        Some(_) => None,
        None => Some(camera_now(&s, beat)),
    };
}

/// The camera's values at a beat, as a still view.
fn camera_now(s: &Space, beat: f64) -> Moves {
    match s.shot_at(beat) {
        Some((i, b)) => Moves::of(&P3::CAMERA.map(|p| (p, s.shots[i].place.value(p, b)))),
        None => Moves::of(&[(P3::Y, 1.5), (P3::Pitch, 8.0), (P3::Dist, 10.0)]),
    }
}

/// Turn the view to the selected object, close enough to fill much of it.
fn focus(d: &mut DawState, clip: u64) {
    let (Some((mut s, beat)), Some(id)) = (scene(d, clip), d.film_ui.space.sel) else { return };
    let none = HashMap::new();
    let now = Now { t: 0.0, beat, spb: 0.5, onsets: &none };
    let Some(n) = s.node(id) else { return };
    let (at, size) = match space::items(&s, &now).iter().find(|i| s.nodes[i.node].id == id) {
        Some(i) => {
            let (lo, hi) = bounds_of(&mut d.film_ui.space, &n.what);
            let (a, b) = (i.m.point(lo), i.m.point(hi));
            ([0, 1, 2].map(|k| (a[k] + b[k]) * 0.5), mesh::len(mesh::sub(a, b)))
        }
        None => {
            let v = |q| n.place.value(q, beat);
            (space::above(&s, &now, id).mul(&M34::at(v(P3::X), v(P3::Y), v(P3::Z))).pos(), 2.0)
        }
    };
    with_camera(&mut d.film_ui.space, &mut s, beat, |m, b| {
        for (q, v) in [(P3::X, at[0]), (P3::Y, at[1]), (P3::Z, at[2]), (P3::Dist, (size * 1.6).max(0.3))] {
            m.set(q, b, v);
        }
    });
    put(d, clip, s);
}

/// Change the view that is looked through: the free one, or the shot at the playhead (the
/// first is made when there is none).
fn with_camera(u: &mut SpaceUi, s: &mut Space, beat: f64, f: impl FnOnce(&mut Moves, f64)) {
    if let Some(m) = &mut u.free {
        return f(m, 0.0);
    }
    if s.shots.is_empty() {
        add_shot(s, beat, 0.0);
    }
    if let Some((i, b)) = s.shot_at(beat) {
        f(&mut s.shots[i].place, b);
    }
}

const ROW: f32 = 22.0;

/// The left panel's tree: the camera, the world, and every object with its switches.
pub fn outliner(d: &mut DawState, ui: &mut Ui, clip: u64) {
    let Some((mut s, beat)) = scene(d, clip) else { return };
    let was = s.clone();
    let_go(&mut d.film_ui.space, &s);
    let sel = d.film_ui.space.sel.filter(|id| s.node(*id).is_some());
    let mut todo: Option<(u64, Act)> = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let mut what = None;
        ui.menu_button("+ Object", |ui| {
            what = what_menu(ui, d, &ADD);
        });
        if let Some(what) = what.or_else(|| what_chosen(&ADD)) {
            let id = new_id(&s, d);
            let v = space::view(&seen(&d.film_ui.space, &s), &Now { t: 0.0, beat, spb: 0.5, onsets: &HashMap::new() });
            // where the camera looks, standing on the floor when it does
            let at = [0, 1, 2].map(|k| v.eye[k] - v.back[k] * 6.0);
            let mut n = Node::new(what.label(), what, Moves::of(&[(P3::X, at[0]), (P3::Y, at[1].max(s.world.floor_y)), (P3::Z, at[2])]));
            n.id = id;
            s.nodes.push(n);
            (d.film_ui.space.sel, d.film_ui.space.tab) = (Some(id), Tab::Objects);
        }
        ui.add_enabled_ui(sel.is_some(), |ui| {
            for (i, a, h) in [(Icon::Copy, Act::Duplicate, with_key("Duplicate, with everything that belongs to it", Cmd::Duplicate)), (Icon::Group, Act::Group, "Put it in a new group".into()), (Icon::Bin, Act::Delete, with_key("Delete, with everything that belongs to it", Cmd::Delete))] {
                if icons::button(ui, i, false, h).clicked() {
                    todo = sel.map(|id| (id, a));
                }
            }
            if icons::button(ui, Icon::Focus, false, with_key("Look at it", Cmd::SpaceFocus)).clicked() {
                focus(d, clip);
                if let Some((n, _)) = scene(d, clip) {
                    s = n;
                }
            }
        });
        ui.add_enabled_ui(s.nodes.iter().any(|n| n.solo || !n.visible), |ui| {
            if icons::button(ui, Icon::Eye, false, with_key("Show everything: nothing hidden, nothing solo", Cmd::FilmShowAll)).clicked() {
                s.nodes.iter_mut().for_each(|n| (n.visible, n.solo) = (true, false));
            }
        });
        ui.add_enabled_ui(s.nodes.iter().any(|n| n.locked), |ui| {
            if icons::button(ui, Icon::Unlock, false, with_key("Unlock everything", Cmd::FilmUnlockAll)).clicked() {
                s.nodes.iter_mut().for_each(|n| n.locked = false);
            }
        });
    });
    ui.add(egui::TextEdit::singleline(&mut d.film_ui.space.find).hint_text("Find an object…").desired_width(f32::INFINITY));
    let find = d.film_ui.space.find.to_lowercase();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        let u = &mut d.film_ui.space;
        for (t, i, name, help) in [(Tab::Camera, Icon::Camera, "Camera", "The shots: where the scene is seen from"), (Tab::World, Icon::World, "World", "Sky, light, fog and floor")] {
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
            row_back(ui, r, u.tab == t, resp.hovered());
            i.paint(ui.painter(), Rect::from_min_size(r.min + vec2(16.0, 0.0), vec2(18.0, ROW)), 13.0, pal::accent());
            ui.painter().text(pos2(r.left() + 38.0, r.center().y), Align2::LEFT_CENTER, name, fid(12.0), pal::text());
            // (an object can be dropped here to belong to nothing)
            if let (Tab::World, Some(p)) = (t, crate::ui::widgets::dropped::<u64>(&resp)) {
                s.nodes.iter_mut().filter(|n| n.id == *p).for_each(|n| n.parent = None);
            }
            if resp.hint(help).clicked() {
                (u.tab, u.sel) = (t, None);
            }
        }
        let any_solo = s.nodes.iter().any(|n| n.solo);
        for (i, depth) in tree(&s, if find.is_empty() { Some(&d.film_ui.space.folded) } else { None }) {
            if find.is_empty() || title(&s.nodes[i]).to_lowercase().contains(&find) {
                object_row(d, ui, &mut s, i, if find.is_empty() { depth } else { 0 }, any_solo, &mut todo);
            }
        }
        if s.nodes.is_empty() {
            ui.label(RichText::new("Nothing here yet: + Object").color(pal::text_dim()));
        }
    });
    if let Some((id, a)) = todo {
        act(d, &mut s, id, a);
    }
    if s != was {
        put(d, clip, s);
    }
}

fn row_back(ui: &Ui, r: Rect, on: bool, hover: bool) {
    if on {
        ui.painter().rect_filled(r, cr(3.0), pal::accent().gamma_multiply(0.28));
        ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(2.5, r.height())), 0.0, pal::accent());
    } else if hover {
        ui.painter().rect_filled(r, cr(3.0), pal::bg_raised());
    }
}

fn object_row(d: &mut DawState, ui: &mut Ui, s: &mut Space, i: usize, depth: usize, any_solo: bool, todo: &mut Option<(u64, Act)>) {
    let id = s.nodes[i].id;
    let kids = s.nodes.iter().any(|n| n.parent == Some(id));
    let locked = s.in_lock(&s.nodes[i]);
    // (by what it belongs to, not by itself)
    let held = locked && !s.nodes[i].locked;
    let shows = {
        // (hidden with what holds it)
        let mut at = Some(&s.nodes[i]);
        let mut v = true;
        while let Some(n) = at {
            v &= n.visible;
            at = n.parent.and_then(|p| s.node(p));
        }
        v && (!any_solo || s.nodes[i].what == What::Light || s.in_solo(&s.nodes[i]))
    };
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    let base = ui.scope_id().with(("space_row", id));
    let resp = ui.interact(r, base, Sense::click_and_drag());
    let on = d.film_ui.space.sel == Some(id) && d.film_ui.space.tab == Tab::Objects;
    row_back(ui, r, on, resp.hovered());
    let x = r.left() + 2.0 + depth as f32 * 13.0;
    if kids {
        let f = Rect::from_min_size(pos2(x, r.top()), vec2(14.0, ROW));
        let open = !d.film_ui.space.folded.contains(&id);
        icons::fold(ui.painter(), f, open, pal::text_dim());
        if ui.interact(f, base.with("fold"), Sense::click()).clicked() && !d.film_ui.space.folded.remove(&id) {
            d.film_ui.space.folded.insert(id);
        }
    }
    let n = &mut s.nodes[i];
    let c = Color32::from_rgb(n.color[0], n.color[1], n.color[2]);
    let col = if shows { pal::text() } else { pal::text_dim().gamma_multiply(0.7) };
    icon(&n.what).paint(ui.painter(), Rect::from_min_size(pos2(x + 14.0, r.top()), vec2(18.0, ROW)), 13.0, if shows && n.what.is_solid() { if super::color::contrast(c, pal::bg()) > 2.0 { c } else { col } } else { col });
    let sq = |i: usize| Rect::from_min_size(pos2(r.right() - 20.0 * (i + 1) as f32, r.top()), vec2(20.0, ROW));
    let name = Rect::from_min_max(pos2(x + 35.0, r.top()), pos2(sq(2).left() - 2.0, r.bottom()));
    match d.film_ui.space.rename.clone().filter(|x| x.0 == id) {
        Some((_, mut t)) => {
            let e = ui.put(name, egui::TextEdit::singleline(&mut t));
            if e.lost_focus() {
                n.name = t;
                d.film_ui.space.rename = None;
            } else {
                e.request_focus();
                d.film_ui.space.rename = Some((id, t));
            }
        }
        None => {
            ui.painter().with_clip_rect(name.intersect(ui.clip_rect())).text(pos2(name.left(), name.center().y), Align2::LEFT_CENTER, title(n), fid(12.0), col);
        }
    }
    let only = ui.input(|i| i.modifiers.command);
    let eye = icons::toggle(ui, sq(2), base.with("eye"), if n.visible { Icon::Eye } else { Icon::EyeOff }, n.visible && shows, pal::text(), "Show it, and what belongs to it. Shift-click: what belongs to it too").clicked();
    let solo = icons::toggle(ui, sq(1), base.with("solo"), Icon::Solo, n.solo, pal::warn(), "Solo: only solo objects (with what belongs to them, and the lights) show. Ctrl-click: this one alone").clicked();
    let (lock, help) = if held { (pal::accent().gamma_multiply(0.45), "Locked with what it belongs to") } else { (pal::accent(), "Lock: it can't be selected, here or in the picture, nor can what belongs to it") };
    if icons::toggle(ui, sq(0), base.with("lock"), if locked { Icon::Lock } else { Icon::Unlock }, locked, lock, help).clicked() {
        if held {
            d.status = Some("Locked with what it belongs to: unlock that".into());
        } else {
            n.locked = !n.locked;
        }
    }
    if eye {
        n.visible = !n.visible;
        let v = n.visible;
        if ui.input(|i| i.modifiers.shift) {
            under(s, id).into_iter().for_each(|k| s.nodes[k].visible = v);
        }
    }
    if solo {
        let to = only || !s.nodes[i].solo;
        if only {
            s.nodes.iter_mut().for_each(|n| n.solo = false);
        }
        s.nodes[i].solo = to;
    }
    if locked {
        if resp.clicked() {
            d.status = Some(format!("{} is locked", title(&s.nodes[i])));
        }
        resp.hint(if held { "Locked with what it belongs to" } else { "Locked: it can't be selected. Its lock or a right-click unlocks it" }).context_menu(|ui| {
            // (the one that holds it, when it isn't locked itself)
            let mut at = Some(id);
            while let Some(n) = at.and_then(|x| s.nodes.iter_mut().find(|n| n.id == x)) {
                if n.locked {
                    if ui.button(if held { format!("Unlock {}", title(n)) } else { "Unlock".into() }).clicked() {
                        n.locked = false;
                        ui.close();
                    }
                    break;
                }
                at = n.parent;
            }
        });
        return;
    }
    if resp.clicked() || resp.secondary_clicked() {
        if d.film_ui.space.sel != Some(id) {
            d.film_ui.space.points.clear();
        }
        (d.film_ui.space.sel, d.film_ui.space.tab) = (Some(id), Tab::Objects);
        d.film_ui.props = super::film::PropTab::Scene;
    }
    if resp.double_clicked() {
        d.film_ui.space.rename = Some((id, title(&s.nodes[i]).to_string()));
    }
    // dropped on another one, it belongs to that
    resp.dnd_set_drag_payload(id);
    if resp.dnd_hover_payload::<u64>().is_some_and(|p| *p != id) {
        ui.painter().rect_stroke(r, cr(3.0), Stroke::new(lw(1.5), pal::accent()), egui::StrokeKind::Inside);
    }
    if let Some(p) = crate::ui::widgets::dropped::<u64>(&resp).filter(|p| **p != id) {
        if let Some(k) = s.nodes.iter().position(|n| n.id == *p) {
            let before = s.nodes[k].parent;
            s.nodes[k].parent = Some(id);
            if s.check().is_err() {
                s.nodes[k].parent = before;
                d.status = Some("That object belongs to this one already".into());
            }
        }
    }
    let has_parent = s.nodes[i].parent.is_some();
    resp.hint("Click: its settings. Double-click: rename. Drag onto another: it belongs to that one (onto World: to nothing)").context_menu(|ui| {
        for (l, a) in [(with_key("Duplicate", Cmd::Duplicate), Act::Duplicate), ("Put in a new group".into(), Act::Group), (with_key("Delete", Cmd::Delete), Act::Delete)] {
            if ui.button(l).clicked() {
                *todo = Some((id, a));
                ui.close();
            }
        }
        if ui.add_enabled(has_parent, egui::Button::new("Take out of its group")).clicked() {
            s.nodes[i].parent = None;
            ui.close();
        }
        if ui.button("Rename").clicked() {
            d.film_ui.space.rename = Some((id, title(&s.nodes[i]).to_string()));
            ui.close();
        }
    });
}

/// Everything that belongs to an object, at any depth.
fn under(s: &Space, id: u64) -> Vec<usize> {
    let mut ids = vec![id];
    let mut out = Vec::new();
    let mut k = 0;
    while k < ids.len() {
        let of = Some(ids[k]);
        for (i, n) in s.nodes.iter().enumerate().filter(|(_, n)| n.parent == of) {
            out.push(i);
            ids.push(n.id);
        }
        k += 1;
    }
    out
}

fn new_id(s: &Space, d: &DawState) -> u64 {
    crate::collab::ids::raise(d.project.video.next_id.max(1), s.nodes.iter().map(|n| n.id).chain(d.project.video.film.ids()))
}

// ---------------------------------------------------------------- values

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
#[must_use = "beats to move the playhead by, after a click on a keyframe arrow"]
fn moves(ui: &mut Ui, m: &mut Moves, props: &[P3], beat: f64, tracks: &[(u64, String)], own: bool) -> Option<f64> {
    let groups: [(&str, &[P3]); 7] = [
        ("Position", &[P3::X, P3::Y, P3::Z]),
        ("Turn", &[P3::Yaw, P3::Pitch, P3::Roll]),
        ("View", &[P3::Dist, P3::Fov, P3::Focus, P3::Blur]),
        ("Size", &[P3::Size, P3::W, P3::H, P3::D]),
        ("Copies", &[P3::Spin, P3::Tilt, P3::Spread, P3::Show]),
        ("Look", &[P3::Opacity, P3::Bright, P3::Glow, P3::Edge]),
        ("", &[]),
    ];
    let mut go = None;
    egui::Grid::new("space_moves").num_columns(5).spacing([4.0, 3.0]).show(ui, |ui| {
        for (name, list) in groups {
            let list: Vec<P3> = list.iter().copied().filter(|p| props.contains(p)).collect();
            if list.is_empty() {
                continue;
            }
            ui.label(RichText::new(name).small().color(pal::text_dim()));
            ui.label("");
            ui.label("");
            if name == "Position" {
                ui.label(RichText::new("each beat").small().color(pal::text_dim()));
            }
            ui.end_row();
            for p in list {
                ui.horizontal(|ui| {
                    // the axes in the colours of the handles
                    if let Some(k) = [P3::X, P3::Y, P3::Z].iter().position(|q| *q == p) {
                        let (r, _) = ui.allocate_exact_size(vec2(4.0, 14.0), Sense::hover());
                        ui.painter().rect_filled(r, 1.0, axis_color(k));
                    }
                    ui.label(p.label());
                });
                let (lo, hi) = p.range();
                let mut v = m.value(p, beat);
                if ui.add_sized(vec2(66.0, 20.0), egui::DragValue::new(&mut v).range(lo..=hi).speed(if p.is_angle() { 0.5 } else { 0.02 }).suffix(if p.is_angle() { "°" } else { "" }).max_decimals(3)).changed() {
                    m.set(p, beat, v);
                }
                let keys: Vec<f64> = m.keys.get(&p).map(|k| k.iter().map(|k| k.at).collect()).unwrap_or_default();
                match key_nav(ui, &keys, beat) {
                    KeyClick::Toggle if keys.iter().any(|k| (k - beat).abs() <= KEY_EPS) => m.unkey(p, Some(beat)),
                    KeyClick::Toggle => {
                        let raw = v - m.per_beat.get(&p).copied().unwrap_or(0.0) * beat as f32;
                        m.key(p, beat, raw, None);
                    }
                    KeyClick::Clear => m.unkey(p, None),
                    KeyClick::Go(b) => go = Some(b - beat),
                    KeyClick::None => {}
                }
                let mut r = m.per_beat.get(&p).copied().unwrap_or(0.0);
                if ui.add_sized(vec2(52.0, 20.0), egui::DragValue::new(&mut r).speed(if p.is_angle() { 0.2 } else { 0.005 }).max_decimals(3)).hint("Changes by this much every beat, all the time").changed() {
                    if r == 0.0 {
                        m.per_beat.remove(&p);
                    } else {
                        m.per_beat.insert(p, r);
                    }
                }
                let changed = !keys.is_empty() || m.per_beat.contains_key(&p) || (m.value(p, beat) - p.home()).abs() > 1e-6;
                let (rr, resp) = ui.allocate_exact_size(vec2(14.0, 18.0), Sense::click());
                if changed {
                    Icon::Reset.paint(ui.painter(), rr, 12.0, if resp.hovered() { pal::accent() } else { pal::text_dim() });
                    if resp.hint("Back to normal").clicked() {
                        m.unkey(p, None);
                        m.at.remove(&p);
                        m.per_beat.remove(&p);
                    }
                }
                ui.end_row();
                // how it goes on from the keyframe at the playhead
                if let Some(k) = m.keys.get_mut(&p).and_then(|k| k.iter_mut().find(|k| (k.at - beat).abs() <= KEY_EPS)) {
                    ui.label(RichText::new("then").small().color(pal::text_dim()));
                    ease_box(ui, ("ease", p), &mut k.ease);
                    ui.end_row();
                }
            }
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
    go
}

// ---------------------------------------------------------------- properties

pub fn props(d: &mut DawState, ui: &mut Ui, clip: u64) {
    let Some((mut s, beat)) = scene(d, clip) else { return };
    let was = s.clone();
    if !space::draw::works() {
        ui.label(RichText::new("This computer has no graphics adapter that can draw 3D scenes: the clip shows nothing").color(pal::accent()));
    }
    let tracks: Vec<(u64, String)> = d.project.tracks.iter().filter(|t| !t.clips.is_empty()).map(|t| (t.id, t.name.clone())).collect();
    let go = match d.film_ui.space.tab {
        Tab::Objects => object(d, ui, &mut s, beat, &tracks),
        Tab::Camera => cameras(ui, &mut s, beat, &tracks),
        Tab::World => {
            world(ui, &mut s, beat);
            None
        }
    };
    if let Some(by) = go {
        let at = d.position_beats() + by;
        d.seek_beat(at.max(0.0));
    }
    if s != was {
        put(d, clip, s);
    }
}

/// What the files asked for in a `what_menu` are for: (a picture, a model).
type Keys = (&'static str, &'static str);
const ADD: Keys = ("new object: picture", "new object: model");
const MAKE: Keys = ("make it: picture", "make it: model");

fn what_menu(ui: &mut Ui, d: &DawState, keys: &Keys) -> Option<What> {
    let mut out = None;
    let video: Vec<u64> = d.picture_tracks().iter().map(|t| t.0).collect();
    let square = vec![[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
    let tetra = What::Mesh { points: vec![[-0.5, 0.0, 0.4], [0.5, 0.0, 0.4], [0.0, 0.0, -0.5], [0.0, 0.8, 0.0]], faces: vec![vec![0, 1, 3], vec![1, 2, 3], vec![2, 0, 3], vec![2, 1, 0]], smooth: false, mirror: false };
    let list = [
        ("Screens that play tracks", What::Screens { tracks: Vec::new(), voice: 0, dim: 0.4 }),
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
    // (the menu closes: the answer is taken by `what_chosen`)
    if ui.button("Video or picture…").clicked() {
        picture_dialog().ask_for(keys.0);
        ui.close();
    }
    if ui.button("Model (.obj, .gltf, .glb)…").clicked() {
        model_dialog().ask_for(keys.1);
        ui.close();
    }
    out
}

/// The file asked for in `what_menu`, once it was chosen.
fn what_chosen(keys: &Keys) -> Option<What> {
    let picture = super::dialog::answer(keys.0).map(|path| What::Picture { path, from: 0.0 });
    picture.or_else(|| super::dialog::answer(keys.1).map(|path| What::Model { path }))
}

fn model_dialog() -> super::dialog::FileDialog {
    let ext: Vec<String> = space::model::EXT.iter().flat_map(|e| [e.to_string(), e.to_uppercase()]).collect();
    crate::ui::dialog::FileDialog::new().add_filter("Model", &ext)
}

fn picture_dialog() -> super::dialog::FileDialog {
    crate::ui::dialog::FileDialog::new().add_filter("Video or picture", &crate::video::picture_ext())
}

/// The objects in the order they are listed: each one before what belongs to it (unless
/// that is folded away).
fn tree(s: &Space, folded: Option<&HashSet<u64>>) -> Vec<(usize, usize)> {
    fn under(s: &Space, folded: Option<&HashSet<u64>>, p: Option<u64>, depth: usize, out: &mut Vec<(usize, usize)>) {
        for (i, n) in s.nodes.iter().enumerate().filter(|(_, n)| n.parent == p) {
            out.push((i, depth));
            if depth < 32 && !folded.is_some_and(|f| f.contains(&n.id)) {
                under(s, folded, Some(n.id), depth + 1, out);
            }
        }
    }
    let mut v = Vec::new();
    under(s, folded, None, 0, &mut v);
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

/// The settings of the selected object.
fn object(d: &mut DawState, ui: &mut Ui, s: &mut Space, beat: f64, tracks: &[(u64, String)]) -> Option<f64> {
    let Some(id) = d.film_ui.space.sel.filter(|id| s.node(*id).is_some()) else {
        d.film_ui.space.sel = None;
        ui.add_space(6.0);
        ui.label(RichText::new("Click an object in the picture or in the Scene list on the left, or add one there with + Object.").color(pal::text_dim()));
        return None;
    };
    let others: Vec<(u64, String, bool)> = s.nodes.iter().filter(|n| n.id != id).map(|n| (n.id, title(n).to_string(), n.what.is_solid())).collect();
    let i = s.nodes.iter().position(|n| n.id == id)?;
    let before = s.nodes[i].parent;
    let go = ui.push_id(("node", id), |ui| node(d, ui, &mut s.nodes[i], beat, tracks, &others)).inner;
    if s.nodes[i].parent != before && s.check().is_err() {
        s.nodes[i].parent = before;
        d.status = Some("That object belongs to this one already".into());
    }
    if let Some(c) = d.film_ui.space.carve.take() {
        match carve::apply(s, id, &c) {
            Ok(new) => d.film_ui.space.points = new.into_iter().map(|i| i as usize).collect(),
            Err(e) => d.status = Some(format!("{e:#}")),
        }
    }
    go
}

fn head(ui: &mut Ui, t: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(t).color(pal::accent()));
}

fn color(ui: &mut Ui, c: &mut [u8; 3]) {
    egui::color_picker::color_edit_button_srgb(ui, c);
}

fn sources(ui: &mut Ui, tracks: &mut Vec<u64>, video: &[(u64, String)]) {
    ui.horizontal(|ui| {
        ui.label(if tracks.is_empty() { RichText::new("Pick the tracks to play").color(pal::accent()) } else { RichText::new(format!("{} of {} tracks", tracks.len(), video.len())) });
        if ui.add_enabled(tracks.len() < video.len(), egui::Button::new("All").small()).clicked() {
            tracks.extend(video.iter().map(|t| t.0).filter(|t| !tracks.contains(t)).collect::<Vec<_>>());
        }
        if ui.add_enabled(!tracks.is_empty(), egui::Button::new("None").small()).clicked() {
            tracks.clear();
        }
    });
    ui.horizontal_wrapped(|ui| {
        for (id, name) in video {
            let on = tracks.contains(id);
            if ui.add(egui::Button::new(RichText::new(name).small()).selected(on)).hint("The copies share these tracks: the first shows the first one, and so on round").clicked() {
                if !on {
                    tracks.push(*id);
                } else {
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
                let ask = ui.button("Other file…").hint(path.display().to_string()).clicked();
                if let Some(p) = picture_dialog().file_at(ui, ask) {
                    *path = p;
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
        What::Mesh { points: p, faces, smooth, mirror } => {
            own_shape(ui, p, faces, smooth, points);
            if *mirror {
                p.iter_mut().for_each(|p| p[0] = p[0].max(0.0));
            }
        }
        What::Model { path } => {
            let ask = ui.button("Other file…").hint(path.display().to_string()).clicked();
            if let Some(p) = model_dialog().file_at(ui, ask) {
                *path = p;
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

fn node(d: &mut DawState, ui: &mut Ui, n: &mut Node, beat: f64, tracks: &[(u64, String)], others: &[(u64, String, bool)]) -> Option<f64> {
    let video = d.picture_tracks();
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
        icon(&n.what).paint(ui.painter(), r, 15.0, pal::accent());
        ui.add(egui::TextEdit::singleline(&mut n.name).hint_text(n.what.label()).desired_width(ui.available_width() - 4.0));
    });
    ui.horizontal(|ui| {
        let mut what = None;
        ui.menu_button("Make it…", |ui| {
            what = what_menu(ui, d, &MAKE);
        });
        if let Some(w) = what.or_else(|| what_chosen(&MAKE)) {
            n.what = w;
            n.sides.retain(|s| n.what.side(&s.side).is_some());
        }
        if n.what.is_solid() && !matches!(n.what, What::Mesh { .. }) && ui.button("To own shape").hint("Points and faces to change by hand").clicked() {
            d.film_ui.space.carve = Some(Carve::Own);
        }
        let name = n.parent.and_then(|p| others.iter().find(|o| o.0 == p)).map(|o| o.1.as_str());
        egui::ComboBox::from_id_salt("parent").width(90.0).selected_text(name.map_or("On its own".into(), |n| format!("In {n}"))).show_ui(ui, |ui| {
            ui.selectable_value(&mut n.parent, None, "On its own");
            for (id, o, _) in others {
                ui.selectable_value(&mut n.parent, Some(*id), o);
            }
        })
        .response
        .hint("The object it belongs to: it moves, turns and is copied with it");
    });
    if !matches!(n.what, What::Group | What::Cube | What::Light) {
        let was = (!n.sides.is_empty()).then(|| n.what.clone());
        icons::section(ui, "shape", icon(&n.what), n.what.label(), true, |ui| made_of(ui, &mut n.what, &video, &mut d.film_ui.space.points));
        if let Some(was) = was.filter(|w| *w != n.what) {
            follow_faces(&was, &n.what, &mut n.sides);
        }
    }
    if n.what.is_solid() {
        icons::section(ui, "work", Icon::Shape, "Work on the shape", false, |ui| work(ui, n, &mut d.film_ui.space, others));
    }
    let own = matches!(n.shows(), What::Screens { .. });
    let mut go = None;
    if n.what.has_sides() {
        let open = !n.sides.is_empty() || n.what == What::Cube;
        icons::section(ui, "sides", Icon::Cube, "Sides", open, |ui| go = sides(ui, n, &video, &mut d.film_ui.space, beat, tracks));
    }
    icons::section(ui, "place", Icon::Move, "Place and motion", true, |ui| go = moves(ui, &mut n.place, &P3::OBJECT, beat, tracks, own).or(go));
    if n.what != What::Group {
        icons::section(ui, "look", Icon::Effects, "Colour and surface", true, |ui| {
        ui.horizontal(|ui| {
            ui.label("Colour");
            go = color_keys(ui, &mut n.place, &mut n.color, beat).or(go);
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
                    n.skin = Some(What::Screens { tracks: Vec::new(), voice: 0, dim: 0.4 });
                }
                let ask = ui.add(egui::Button::new("File…").selected(matches!(n.skin, Some(What::Picture { .. })))).clicked();
                if let Some(path) = picture_dialog().file_at(ui, ask) {
                    n.skin = Some(What::Picture { path, from: 0.0 });
                }
                if ui.add(egui::Button::new("Text").selected(matches!(n.skin, Some(What::Text(_))))).clicked() {
                    n.skin = Some(What::Text(crate::video::text::TextSpec { text: "Text".into(), size: 0.3, ..Default::default() }));
                }
            });
            if let Some(s) = &mut n.skin {
                ui.push_id("skin", |ui| made_of(ui, s, &video, &mut Vec::new()));
            }
        }
        });
    }
    icons::section(ui, "copies", Icon::Grid, "Copies", n.copies.n > 1, |ui| copies(ui, &mut n.copies));
    go
}

/// A colour that can change over time.
fn color_keys(ui: &mut Ui, m: &mut Moves, base: &mut [u8; 3], beat: f64) -> Option<f64> {
    let moved = P3::COLOR.iter().any(|p| m.has(*p));
    let mut c = [0, 1, 2].map(|i| if m.has(P3::COLOR[i]) { (m.value(P3::COLOR[i], beat) * 255.0).round() as u8 } else { base[i] });
    let was = c;
    color(ui, &mut c);
    let set = |m: &mut Moves, c: [u8; 3]| P3::COLOR.iter().zip(c).for_each(|(p, v)| m.key(*p, beat, v as f32 / 255.0, None));
    if c != was {
        if moved { set(m, c) } else { *base = c }
    }
    let mut keys: Vec<f64> = P3::COLOR.iter().filter_map(|p| m.keys.get(p)).flatten().map(|k| k.at).collect();
    keys.sort_by(f64::total_cmp);
    keys.dedup_by(|a, b| (*a - *b).abs() <= KEY_EPS);
    let clear = |m: &mut Moves| P3::COLOR.iter().for_each(|p| {
        m.unkey(*p, None);
        m.at.remove(p);
    });
    match key_nav(ui, &keys, beat) {
        KeyClick::Toggle if keys.iter().any(|k| (k - beat).abs() <= KEY_EPS) => {
            if keys.len() == 1 {
                *base = c;
                clear(m);
            } else {
                P3::COLOR.iter().for_each(|p| m.unkey(*p, Some(beat)));
            }
        }
        KeyClick::Toggle => set(m, c),
        KeyClick::Clear => {
            *base = c;
            clear(m);
        }
        KeyClick::Go(b) => return Some(b - beat),
        KeyClick::None => {}
    }
    None
}

/// Round edges, cuts, mirrored halves, and other shapes joined on or cut out.
fn work(ui: &mut Ui, n: &Node, u: &mut SpaceUi, others: &[(u64, String, bool)]) {
    let own = matches!(n.what, What::Mesh { .. });
    let sel: Vec<u32> = if own { u.points.iter().map(|i| *i as u32).collect() } else { Vec::new() };
    ui.horizontal(|ui| {
        if ui.button("Bevel").hint("Take the edges off: those between the selected points, or all of them when none is selected").clicked() {
            u.carve = Some(Carve::Bevel { points: sel.clone(), width: u.bevel.0, steps: u.bevel.1 });
        }
        num(ui, &mut u.bevel.0, 0.002, 0.001..=2.0).hint("How wide");
        ui.add(egui::DragValue::new(&mut u.bevel.1).range(1..=4).speed(0.03).prefix("round ")).hint("1: flat, more: rounder");
    });
    ui.horizontal(|ui| {
        if ui.add_enabled(sel.len() == 2, egui::Button::new("Cut round")).hint("Select the two points of an edge: a cut goes through its middle and on round the shape. Its new points are selected, to be moved").clicked() {
            u.carve = Some(Carve::Loop { edge: [sel[0], sel[1]], at: 0.5 });
        }
        let on = matches!(n.what, What::Mesh { mirror: true, .. });
        if ui.add(egui::Button::new("Mirror halves").selected(on)).hint("The left half is the mirror image of the right one while you work on it. Off: both halves are the shape's own again").clicked() {
            u.carve = Some(Carve::Mirror(!on));
        }
    });
    ui.horizontal(|ui| {
        ui.add_enabled_ui(others.iter().any(|o| o.2), |ui| {
            type Make = fn(u64) -> Carve;
            for (name, make, hint) in [("Join with", Carve::Join as Make, "One shape of both"), ("Cut out", Carve::CutOut as Make, "Take the other shape, where it is now, out of this one"), ("Keep common", Carve::Common as Make, "Only where both are")] {
                ui.menu_button(name, |ui| {
                    for (id, o, _) in others.iter().filter(|o| o.2) {
                        if ui.button(o).clicked() {
                            u.carve = Some(make(*id));
                            ui.close();
                        }
                    }
                })
                .response
                .hint(hint);
            }
        });
    });
}

/// Sides set by themselves stay on their faces when an own shape was changed.
fn follow_faces(was: &What, now: &What, sides: &mut Vec<Side>) {
    let (What::Mesh { points: p0, faces: f0, .. }, What::Mesh { points: p1, faces: f1, .. }) = (was, now) else {
        sides.retain(|s| now.side(&s.side).is_some());
        return;
    };
    let at = |p: &[V3], f: &[u32]| -> Vec<[u32; 3]> { f.iter().map(|i| p[*i as usize].map(f32::to_bits)).collect() };
    let (old, new): (Vec<_>, Vec<_>) = (f0.iter().map(|f| at(p0, f)).collect(), f1.iter().map(|f| at(p1, f)).collect());
    sides.retain_mut(|s| {
        let Some(i) = was.side(&s.side) else { return false };
        // the same face somewhere else in the list, or the one in its place if that was only moved
        let to = new.iter().position(|f| *f == old[i]).or_else(|| (new.len() >= old.len() && new[i].len() == old[i].len() && !old.contains(&new[i])).then_some(i));
        if let Some(k) = to {
            s.side = k.to_string();
        }
        to.is_some()
    });
}

/// What each side of an object shows.
fn sides(ui: &mut Ui, n: &mut Node, video: &[(u64, String)], u: &mut SpaceUi, beat: f64, tracks_all: &[(u64, String)]) -> Option<f64> {
    let names = n.what.side_names();
    if names.is_empty() {
        ui.label(RichText::new("The model can't be read").color(pal::accent()));
        return None;
    }
    let mut go = None;
    let same = |w: &What, a: &str, b: &str| w.side(a).is_some() && w.side(a) == w.side(b);
    let mut pick = std::mem::take(&mut u.side);
    if n.what.is_screen() {
        ui.horizontal(|ui| {
            ui.label("Shows on");
            let plain = |side: &str| n.sides.iter().any(|s| s.side.eq_ignore_ascii_case(side) && s.skin.is_none());
            let (f, b) = (!plain("front"), !plain("back"));
            for (name, on, off, hint) in [("Both", f && b, vec![], "From behind it is the right way round too"), ("Front", f && !b, vec!["back"], "The back is plain"), ("Back", b && !f, vec!["front"], "The front is plain")] {
                if ui.add(egui::Button::new(name).selected(on)).hint(hint).clicked() {
                    n.sides.retain(|s| s.skin.is_some() || !["front", "back"].contains(&s.side.to_lowercase().as_str()));
                    for o in off {
                        n.sides.retain(|s| !s.side.eq_ignore_ascii_case(o));
                        n.sides.push(Side { side: o.into(), ..Default::default() });
                    }
                }
            }
        });
    }
    ui.horizontal_wrapped(|ui| {
        if let What::Mesh { .. } | What::Lathe { .. } = &n.what {
            let mut i: usize = pick.parse().unwrap_or(0).min(names.len() - 1);
            let face = matches!(n.what, What::Mesh { .. });
            ui.label(if face { "Face" } else { "Band" });
            ui.add(egui::DragValue::new(&mut i).range(0..=names.len() - 1).speed(0.05)).hint(if face { "Or click it in the picture" } else { "From the lowest up. Or click it in the picture" });
            if let What::Mesh { faces, .. } = &n.what {
                let here = faces.iter().position(|f| f.iter().all(|p| u.points.contains(&(*p as usize))));
                if ui.add_enabled(here.is_some(), egui::Button::new("The selected one").small()).hint("The face whose points are selected").clicked() {
                    i = here.unwrap_or(i);
                }
                if ui.add(egui::Button::new("Select its points").small()).clicked() {
                    u.points = faces[i].iter().map(|p| *p as usize).collect();
                }
            }
            pick = i.to_string();
            for s in &n.sides {
                if ui.add(egui::Button::new(RichText::new(&s.side).small().color(pal::accent())).selected(same(&n.what, &pick, &s.side))).clicked() {
                    pick = s.side.clone();
                }
            }
        } else {
            if n.what.side(&pick).is_none() {
                pick = if n.what == What::Cube { "front".into() } else { names.get(1).unwrap_or(&names[0]).clone() };
            }
            for name in names.iter().take(200) {
                let own = n.sides.iter().any(|s| s.side.eq_ignore_ascii_case(name));
                let mut c = name.chars();
                let label: String = c.next().into_iter().flat_map(char::to_uppercase).chain(c).collect();
                let label = RichText::new(label).small();
                if ui.add(egui::Button::new(if own { label.color(pal::accent()) } else { label }).selected(pick.eq_ignore_ascii_case(name))).clicked() {
                    pick = name.to_string();
                }
            }
        }
    });
    u.side = pick.clone();
    let at = n.sides.iter().position(|s| same(&n.what, &s.side, &pick));
    let now = at.map(|i| &n.sides[i]);
    let plain = now.is_some_and(|s| s.skin.is_none() && !s.hide);
    let kind = |f: fn(&What) -> bool| now.is_some_and(|s| !s.hide && s.skin.as_ref().is_some_and(f));
    let (tracks, file, text) = (kind(|w| matches!(w, What::Screens { .. })), kind(|w| matches!(w, What::Picture { .. })), kind(|w| matches!(w, What::Text(_))));
    let mut set: Option<Option<Side>> = None;
    let with = |skin: Option<What>, hide: bool| Some(Some(Side { skin, hide, ..now.cloned().unwrap_or(Side { side: pick.clone(), ..Default::default() }) }));
    ui.horizontal_wrapped(|ui| {
        if ui.add(egui::Button::new("As the rest").selected(now.is_none())).clicked() {
            set = Some(None);
        }
        if ui.add(egui::Button::new("Plain").selected(plain)).hint("Only a colour").clicked() {
            set = with(None, false);
        }
        if ui.add_enabled(!video.is_empty(), egui::Button::new("Tracks").selected(tracks)).hint("A screen for the note-driven video of tracks").clicked() && !tracks {
            set = with(Some(What::Screens { tracks: Vec::new(), voice: 0, dim: 0.4 }), false);
        }
        let ask = ui.add(egui::Button::new("File…").selected(file)).hint("A video or a picture").clicked();
        if let Some(path) = picture_dialog().file_at(ui, ask) {
            set = with(Some(What::Picture { path, from: 0.0 }), false);
        }
        if ui.add(egui::Button::new("Text").selected(text)).clicked() && !text {
            set = with(Some(What::Text(crate::video::text::TextSpec { text: "Text".into(), size: 0.3, ..Default::default() })), false);
        }
        if ui.add(egui::Button::new("Open").selected(now.is_some_and(|s| s.hide))).hint(if n.what.is_screen() { "Leave it out: without a back, the screen can't be seen from behind" } else { "Leave it out, to look inside" }).clicked() {
            set = with(None, true);
        }
    });
    match (set, at) {
        (Some(None), Some(i)) => drop(n.sides.remove(i)),
        (Some(Some(s)), Some(i)) => n.sides[i] = s,
        (Some(Some(s)), None) => n.sides.push(s),
        _ => {}
    }
    let body = n.color;
    if let Some(s) = n.sides.iter_mut().find(|s| same(&n.what, &s.side, &pick)).filter(|s| !s.hide) {
        ui.push_id(("side", &pick), |ui| {
            ui.horizontal(|ui| {
                let mut own = s.color.is_some();
                if ui.checkbox(&mut own, "Own colour").changed() {
                    s.color = own.then_some(body);
                    P3::COLOR.iter().for_each(|p| s.place.unkey(*p, None));
                }
                if let Some(c) = &mut s.color {
                    go = color_keys(ui, &mut s.place, c, beat).or(go);
                }
            });
            let more = egui::CollapsingHeader::new("Over time").default_open(!s.place.is_empty());
            more.show(ui, |ui| {
                let list: &[P3] = if s.skin.is_some() { &P3::SIDE } else { &P3::SIDE[3..] };
                go = moves(ui, &mut s.place, list, beat, tracks_all, false).or(go);
            })
            .header_response
            .hint("Where the picture is on the side and its zoom, how open the side is (opacity), its brightness and glow, with keyframes and notes");
            let Some(skin) = &mut s.skin else { return };
            made_of(ui, skin, video, &mut Vec::new());
            ui.horizontal(|ui| {
                for (f, name, hint) in [(Fit::Cover, "Fill", "Fill the side; what doesn't fit is cut off"), (Fit::Contain, "Whole", "All of the picture"), (Fit::Stretch, "Stretch", "Bent to the side's shape")] {
                    if ui.add(egui::Button::new(name).selected(s.fit == f)).hint(hint).clicked() {
                        s.fit = f;
                    }
                }
                if ui.button("Turn").hint("A quarter to the right").clicked() {
                    s.turn = (s.turn + 90).rem_euclid(360);
                }
                ui.checkbox(&mut s.flip, "Mirror");
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut s.lit, "Shines").hint("Bright by itself, as a screen is; else the scene's light falls on it");
                ui.checkbox(&mut s.through, "From inside too").hint("The picture also shows on the inner side, the wrong way round");
            });
        });
    }
    ui.horizontal(|ui| {
        let many = !n.what.is_screen() && names.len() <= 200 && !video.is_empty();
        if many && ui.button("A track on each side").hint("Every side a screen of its own, sharing out the tracks that have video").clicked() {
            n.sides = names.iter().enumerate().map(|(i, name)| Side { side: name.to_string(), skin: Some(What::Screens { tracks: vec![video[i % video.len()].0], voice: 0, dim: 0.4 }), ..Default::default() }).collect();
        }
        if !n.sides.is_empty() && ui.button("All as the rest").clicked() {
            n.sides.clear();
        }
    });
    go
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

fn cameras(ui: &mut Ui, s: &mut Space, beat: f64, tracks: &[(u64, String)]) -> Option<f64> {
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
            ui.push_id(("shot", i), |ui| moves(ui, &mut s.shots[i].place, &P3::CAMERA, b, tracks, false)).inner
        }
        None => {
            ui.label("No shots yet: add one, or drag in the picture");
            None
        }
    }
}

fn add_shot(s: &mut Space, beat: f64, at: f64) {
    let place = camera_now(s, beat);
    let i = s.shots.partition_point(|x| x.at < at);
    s.shots.insert(i, Shot { at, glide: 0.0, place });
}

fn world(ui: &mut Ui, s: &mut Space, beat: f64) {
    let here = s.worlds.iter().position(|k| (k.at - beat).abs() <= KEY_EPS);
    let mut w = s.world_at(beat);
    let was = w;
    ui.horizontal(|ui| {
        ui.label("Changes over time");
        let keys: Vec<f64> = s.worlds.iter().map(|k| k.at).collect();
        let nav = key_nav(ui, &keys, beat);
        let (click, all) = (matches!(nav, KeyClick::Toggle), matches!(nav, KeyClick::Clear));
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
            ui.checkbox(&mut w.floor_clear, "Only shadows").hint("The floor can't be seen, only the shadows on it: for objects put into footage");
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
        for (n, h, v, hi) in [
            ("Shadows", "Of the light from the sky, on everything", &mut w.shadows, 1.0f32),
            ("Light of screens", "Screens light what is around them in the colours of their picture", &mut w.screen_light, 4.0),
            ("Motion blur", "What moves is smeared: how long the shutter is open, up to a whole frame. Slower to draw", &mut w.motion_blur, 1.0),
        ] {
            ui.label(n);
            ui.add(egui::Slider::new(v, 0.0..=hi).show_value(false)).hint(h);
            ui.end_row();
        }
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
        let r = Rect::from_min_size(pos2(pic.right() - 150.0, pic.top() + 8.0), vec2(142.0, 24.0));
        if ui.put(r, egui::Button::new("Edit the 3D scene")).hint("Drags in the picture move the clip now").clicked() {
            d.film_ui.space.inside = true;
        }
        return false;
    }
    let Some((s, beat)) = scene(d, clip) else { return false };
    let none = HashMap::new();
    let now = Now { t: 0.0, beat, spb: 0.5, onsets: &none };
    let_go(&mut d.film_ui.space, &s);
    let list = space::items(&s, &now);
    let view = Pic { r: pic, v: space::view(&seen(&d.film_ui.space, &s), &now) };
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
        list.iter().filter(|i| !s.in_lock(&s.nodes[i.node])).filter_map(|i| Some((meets(&i.m, bounds_of(u, &s.nodes[i.node].what), view.v.eye, ray)?, s.nodes[i.node].id))).min_by(|a, b| a.0.total_cmp(&b.0)).map(|x| x.1)
    };
    let handles = if dots.is_empty() || d.film_ui.space.points.is_empty() { sel.filter(|_| d.film_ui.space.tab == Tab::Objects).and_then(|id| Handles::of(&s, &now, &view, id, first(id).map(|i| i.m), d.film_ui.space.tool)) } else { None };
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
            } else if let Some(k) = handles.as_ref().and_then(|h| h.hit(p)) {
                Grab::Handle(k)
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
            u.drag = Some(Drag { grab, was: s.clone(), free: u.free.clone(), from: p });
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
            } else if handles.as_ref().is_none_or(|h| h.hit(p).is_none()) {
                u.sel = pick(u, p);
                // and which of its sides
                if let Some(i) = u.sel.and_then(first) {
                    if let Some(side) = u.side_at(&s.nodes[i.node].what, &i.m, view.v.eye, view.ray(p)) {
                        u.side = side;
                    }
                }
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
            Grab::Handle(k) => {
                if let Some(id) = d.film_ui.space.sel {
                    drag_handle(&mut n, &now, &view, id, d.film_ui.space.tool, k, g.from, p);
                }
            }
            Grab::Orbit | Grab::Pan => {
                let u = &mut d.film_ui.space;
                u.free = g.free.clone();
                let pan = matches!(g.grab, Grab::Pan);
                with_camera(u, &mut n, beat, |m, b| {
                    let v = |m: &Moves, q| m.value(q, b);
                    if pan {
                        let k = v(m, P3::Dist) * (v(m, P3::Fov).to_radians() * 0.5).tan() * 2.0 / pic.height().max(1.0);
                        for (c, q) in [P3::X, P3::Y, P3::Z].into_iter().enumerate() {
                            let x = v(m, q) + (-view.v.right[c] * by.x + view.v.up[c] * by.y) * k;
                            m.set(q, b, x);
                        }
                    } else {
                        let (yaw, pitch) = (v(m, P3::Yaw) - by.x * 0.3, v(m, P3::Pitch) + by.y * 0.3);
                        m.set(P3::Yaw, b, yaw);
                        m.set(P3::Pitch, b, pitch.clamp(-89.0, 89.0));
                    }
                });
            }
        }
        next = Some(n);
    } else if wheel != 0.0 {
        let mut n = s.clone();
        with_camera(&mut d.film_ui.space, &mut n, beat, |m, b| {
            let x = m.value(P3::Dist, b) * (-wheel * 0.003).exp();
            m.set(P3::Dist, b, x);
        });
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
    if d.film_ui.space.free.is_some() {
        draw_free(d, &p, &view, &s, &now);
    }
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
    if let (Some(n), Tab::Objects) = (d.film_ui.space.sel.and_then(|id| s.node(id)), d.film_ui.space.tab) {
        for i in list.iter().filter(|i| s.nodes[i.node].id == n.id).take(1) {
            for [a, b] in d.film_ui.space.outline(&n.what) {
                if let (Some(a), Some(b)) = (view.at(i.m.point(a)), view.at(i.m.point(b))) {
                    p.line_segment([a, b], Stroke::new(lw(2.4), pal::warn()));
                }
            }
        }
    }
    for (k, q) in &dots {
        let on = d.film_ui.space.points.contains(k);
        p.circle(*q, if on { 5.0 } else { 3.5 }, if on { pal::accent() } else { pal::bg_deep() }, Stroke::new(lw(1.2), pal::accent()));
    }
    if let Some(h) = &handles {
        let hot = match d.film_ui.space.drag.as_ref().map(|g| &g.grab) {
            Some(Grab::Handle(k)) => Some(*k),
            Some(_) => None,
            None => resp.hover_pos().and_then(|q| h.hit(q)),
        };
        h.draw(&p, hot);
    }
    overlay(d, ui, clip, pic, &view);
    true
}

fn axis_color(k: usize) -> Color32 {
    [Color32::from_rgb(235, 82, 82), Color32::from_rgb(112, 200, 80), Color32::from_rgb(84, 140, 245)][k.min(2)]
}

/// The handles on the selected object, on screen.
struct Handles {
    tool: Tool,
    mid: Pos2,
    /// Arrows: the ends. Rings: points all round.
    lines: [Vec<Pos2>; 3],
}

/// Points along the handles' lengths.
const REACH: f32 = 72.0;

/// What a tool's axes are, in the world: where moves go (in what the object belongs to), what it
/// turns about, or its own sides.
fn axes(base: &M34, n: &Node, beat: f64, tool: Tool) -> [V3; 3] {
    let v = |q| n.place.value(q, beat);
    let (yaw, pitch, roll) = (v(P3::Yaw), v(P3::Pitch), v(P3::Roll));
    let dir = |m: &M34, e: V3| mesh::norm(mesh::sub(m.point(e), m.point([0.0; 3])));
    let (x, y, z) = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    match tool {
        Tool::Move => [dir(base, x), dir(base, y), dir(base, z)],
        // (it leans, then tips, then turns)
        Tool::Turn => [dir(&base.mul(&M34::turn(yaw, 0.0, 0.0)), x), dir(base, y), dir(&base.mul(&M34::turn(yaw, pitch, 0.0)), z)],
        Tool::Scale => {
            let m = base.mul(&M34::turn(yaw, pitch, roll));
            [dir(&m, x), dir(&m, y), dir(&m, z)]
        }
    }
}

/// Where an object is, and how it is placed in the world without its own turns and sizes.
fn origin(s: &Space, now: &Now, id: u64) -> Option<(M34, V3)> {
    let n = s.node(id)?;
    let base = space::above(s, now, id);
    let v = |q| n.place.value(q, now.beat);
    Some((base, base.mul(&M34::at(v(P3::X), v(P3::Y), v(P3::Z))).pos()))
}

impl Handles {
    fn of(s: &Space, now: &Now, view: &Pic, id: u64, _item: Option<M34>, tool: Tool) -> Option<Self> {
        let (base, at) = origin(s, now, id)?;
        let mid = view.at(at)?;
        let ax = axes(&base, s.node(id)?, now.beat, tool);
        // as long on screen wherever it is
        let e = mesh::sub(at, view.v.eye);
        let ahead = -(0..3).map(|k| e[k] * view.v.back[k]).sum::<f32>();
        let len = REACH * ahead.max(0.01) * (view.v.fov.to_radians() * 0.5).tan() * 2.0 / view.r.height().max(1.0);
        let end = |d: V3, k: f32| [0, 1, 2].map(|c| at[c] + d[c] * k);
        let lines = [0, 1, 2].map(|k| {
            if tool == Tool::Turn {
                let (a, b) = (ax[k], if ax[k][1].abs() < 0.9 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] });
                let u = mesh::norm(mesh::cross(a, b));
                let w = mesh::cross(a, u);
                (0..=48).filter_map(|i| {
                    let (s, c) = (i as f32 / 48.0 * std::f32::consts::TAU).sin_cos();
                    view.at([0, 1, 2].map(|k| at[k] + (u[k] * c + w[k] * s) * len * 0.8))
                }).collect()
            } else {
                view.at(end(ax[k], len)).map(|q| vec![mid, q]).unwrap_or_default()
            }
        });
        Some(Self { tool, mid, lines })
    }

    /// The handle under a point: an axis, or 3 for all sizes at once.
    fn hit(&self, p: Pos2) -> Option<usize> {
        if self.tool == Tool::Scale && p.distance(self.mid) < 9.0 {
            return Some(3);
        }
        let away = |l: &Vec<Pos2>| {
            l.windows(2).map(|w| {
                let t = ((p - w[0]).dot(w[1] - w[0]) / (w[1] - w[0]).length_sq().max(1e-6)).clamp(0.0, 1.0);
                (w[0] + (w[1] - w[0]) * t).distance(p)
            }).fold(f32::INFINITY, f32::min)
        };
        // (the middle belongs to the object itself)
        if self.tool == Tool::Move && p.distance(self.mid) < 12.0 {
            return None;
        }
        (0..3).map(|k| (k, away(&self.lines[k]))).filter(|x| x.1 < 7.0).min_by(|a, b| a.1.total_cmp(&b.1)).map(|x| x.0)
    }

    fn draw(&self, p: &egui::Painter, hot: Option<usize>) {
        for (k, l) in self.lines.iter().enumerate().filter(|(_, l)| l.len() > 1) {
            let col = if hot == Some(k) { pal::text() } else { axis_color(k) };
            p.add(egui::Shape::line(l.clone(), Stroke::new(lw(if hot == Some(k) { 3.5 } else { 2.2 }), col)));
            let (a, b) = (l[0], l[l.len() - 1]);
            match self.tool {
                Tool::Move if (b - a).length() > 4.0 => {
                    let d = (b - a).normalized();
                    let n = vec2(-d.y, d.x);
                    p.add(egui::Shape::convex_polygon(vec![b + d * 10.0, b + n * 5.0, b - n * 5.0], col, Stroke::NONE));
                }
                Tool::Scale => {
                    p.rect_filled(Rect::from_center_size(b, vec2(9.0, 9.0)), 1.0, col);
                }
                _ => {}
            }
        }
        if self.tool == Tool::Scale {
            p.rect_filled(Rect::from_center_size(self.mid, vec2(11.0, 11.0)), 1.0, if hot == Some(3) { pal::text() } else { pal::accent() });
        }
    }
}

/// Drag a handle from `from` to `to`.
#[allow(clippy::too_many_arguments)]
fn drag_handle(s: &mut Space, now: &Now, view: &Pic, id: u64, tool: Tool, k: usize, from: Pos2, to: Pos2) {
    let Some(h) = Handles::of(s, now, view, id, None, tool) else { return };
    let Some((base, at)) = origin(s, now, id) else { return };
    let Some(n) = s.nodes.iter_mut().find(|n| n.id == id) else { return };
    let beat = now.beat;
    let ax = axes(&base, n, beat, tool);
    // how far along the handle, as a share of it
    let along = |l: &[Pos2]| match l {
        [a, b] => (to - from).dot(*b - *a) / (*b - *a).length_sq().max(25.0),
        _ => 0.0,
    };
    let e = mesh::sub(at, view.v.eye);
    let ahead = -(0..3).map(|k| e[k] * view.v.back[k]).sum::<f32>();
    let len = REACH * ahead.max(0.01) * (view.v.fov.to_radians() * 0.5).tan() * 2.0 / view.r.height().max(1.0);
    match (tool, k) {
        (Tool::Move, 0..=2) => {
            let q = [P3::X, P3::Y, P3::Z][k];
            let mut unit = [0.0; 3];
            unit[k] = 1.0;
            let one = mesh::len(mesh::sub(base.point(unit), base.point([0.0; 3]))).max(1e-6);
            let v = n.place.value(q, beat) + along(&h.lines[k]) * len / one;
            n.place.set(q, beat, v);
        }
        (Tool::Scale, 0..=2) => {
            let q = [P3::W, P3::H, P3::D][k];
            let v = n.place.value(q, beat) * (1.0 + along(&h.lines[k])).max(0.01);
            n.place.set(q, beat, v);
        }
        (Tool::Scale, _) => {
            let v = n.place.value(P3::Size, beat) * (((to.x - from.x) - (to.y - from.y)) * 0.008).exp();
            n.place.set(P3::Size, beat, v);
        }
        (Tool::Turn, 0..=2) => {
            let q = [P3::Pitch, P3::Yaw, P3::Roll][k];
            let (a, b) = (from - h.mid, to - h.mid);
            let by = (a.x * b.y - a.y * b.x).atan2(a.dot(b)).to_degrees();
            // which way the value turns it, seen from here
            let v = |p| n.place.value(p, beat);
            let turn = |more: f32| {
                let add = |p: P3| v(p) + if p == q { more } else { 0.0 };
                let m = base.mul(&M34::turn(add(P3::Yaw), add(P3::Pitch), add(P3::Roll)));
                let mut side = [0.6, 0.6, 0.6];
                side[k] = 0.0;
                mesh::sub(m.point(side), m.point([0.0; 3]))
            };
            let c = mesh::cross(turn(0.0), turn(1.0));
            let dot = |a: V3, b: V3| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            // (on screen y goes down, so a turn to the left counts below 0)
            let sign = -(dot(c, ax[k]) * dot(ax[k], mesh::sub(view.v.eye, at))).signum();
            let x = v(q) + by * sign;
            n.place.set(q, beat, x);
        }
        _ => {}
    }
}

/// What the free view shows besides the scene: the ground's squares and the scene's camera.
fn draw_free(d: &DawState, p: &egui::Painter, view: &Pic, s: &Space, now: &Now) {
    if d.film_ui.space.grid {
        let y = s.world.floor_y;
        let line = |a: V3, b: V3, col: Color32| {
            if let (Some(a), Some(b)) = (view.at(a), view.at(b)) {
                p.line_segment([a, b], Stroke::new(lw(1.0), col));
            }
        };
        let faint = pal::text_dim().gamma_multiply(0.35);
        for i in -10..=10 {
            for j in -10..10 {
                let (i, j) = (i as f32, j as f32);
                line([i, y, j], [i, y, j + 1.0], if i == 0.0 { axis_color(2) } else { faint });
                line([j, y, i], [j + 1.0, y, i], if i == 0.0 { axis_color(0) } else { faint });
            }
        }
    }
    // the camera: its eye, and the corners of what it sees
    let c = space::view(s, now);
    let far = 1.2;
    let (h, w) = ((c.fov.to_radians() * 0.5).tan() * far, (c.fov.to_radians() * 0.5).tan() * far * view.aspect());
    let k = [(-w, h), (w, h), (w, -h), (-w, -h)].map(|(x, y)| view.at([0, 1, 2].map(|i| c.eye[i] - c.back[i] * far + c.right[i] * x + c.up[i] * y)));
    let pen = Stroke::new(lw(1.5), pal::warn());
    for i in 0..4 {
        if let (Some(a), Some(b)) = (k[i], k[(i + 1) % 4]) {
            p.line_segment([a, b], pen);
        }
        if let (Some(a), Some(b)) = (k[i], view.at(c.eye)) {
            p.line_segment([a, b], pen);
        }
    }
}

/// The buttons over the picture: tools on the left, the view on the right.
fn overlay(d: &mut DawState, ui: &mut Ui, clip: u64, pic: Rect, view: &Pic) {
    if pic.width() < 200.0 || pic.height() < 120.0 {
        return;
    }
    let frame = |ui: &mut Ui, r: Rect| {
        ui.painter().rect_filled(r, cr(5.0), pal::bg().gamma_multiply(0.82));
    };
    let r = Rect::from_min_size(pic.min + vec2(8.0, 8.0), vec2(34.0, 78.0));
    frame(ui, r);
    ui.scope_builder(egui::UiBuilder::new().max_rect(r.shrink(4.0)), |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        for (t, i, h, c) in [(Tool::Move, Icon::Move, "Move: drag an arrow, or the object itself (Shift: nearer / farther)", Cmd::SpaceMove), (Tool::Turn, Icon::Turn, "Turn: drag a ring", Cmd::SpaceTurn), (Tool::Scale, Icon::Scale, "Size: drag a side's handle, or the middle for all of it", Cmd::SpaceScale)] {
            if icons::button(ui, i, d.film_ui.space.tool == t, with_key(h, c)).clicked() {
                d.film_ui.space.tool = t;
            }
        }
    });
    let free = d.film_ui.space.free.is_some();
    let w = if free { 306.0 } else { 158.0 };
    let r = Rect::from_min_size(pos2(pic.right() - w - 8.0, pic.top() + 8.0), vec2(w, 28.0));
    frame(ui, r);
    ui.scope_builder(egui::UiBuilder::new().max_rect(r.shrink(4.0)).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for (to_free, name, help) in [(false, "Camera", "Through the scene's camera: turning the view changes the shot"), (true, "Free", "Look around freely: the scene's camera stays as it is")] {
            if ui.add(egui::Button::new(RichText::new(name).small()).selected(free == to_free)).hint(with_key(help, Cmd::SpaceFree)).clicked() && free != to_free {
                toggle_free(d, clip);
            }
        }
        let plain = d.film_ui.space.plain;
        if icons::button(ui, Icon::Effects, !plain, "Show the clip's effects (only here: renders always have them)").clicked() {
            d.film_ui.space.plain = !plain;
        }
        if icons::button(ui, Icon::Cube, d.film_ui.space.inside, "Drags work on the scene. Off: they move the clip itself").clicked() {
            d.film_ui.space.inside = false;
        }
        if free {
            let grid = d.film_ui.space.grid;
            if icons::button(ui, Icon::Grid, grid, "Squares on the ground, one unit each").clicked() {
                d.film_ui.space.grid = !grid;
            }
            for (name, yaw, pitch) in [("Front", 0.0, 0.0), ("Side", 90.0, 0.0), ("Top", 0.0, 89.0)] {
                if ui.small_button(name).clicked() {
                    if let Some(m) = &mut d.film_ui.space.free {
                        for (q, v) in [(P3::Yaw, yaw), (P3::Pitch, pitch), (P3::Roll, 0.0)] {
                            m.set(q, 0.0, v);
                        }
                    }
                }
            }
        }
    });
    if free {
        let r = Rect::from_min_size(pos2(pic.left() + 8.0, pic.bottom() - 34.0), vec2(324.0, 26.0));
        frame(ui, r);
        ui.scope_builder(egui::UiBuilder::new().max_rect(r.shrink(4.0)).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.label(RichText::new("Free view").small().color(pal::warn()));
            if ui.small_button("Put the camera here").hint("The shot at the playhead gets this view").clicked() {
                if let (Some((mut s, beat)), Some(v)) = (scene(d, clip), d.film_ui.space.free.take()) {
                    with_camera(&mut d.film_ui.space, &mut s, beat, |m, b| P3::CAMERA.iter().for_each(|q| m.set(*q, b, v.value(*q, 0.0))));
                    put(d, clip, s);
                }
            }
            if ui.small_button("Back to the camera").clicked() {
                d.film_ui.space.free = None;
            }
        });
    }
    // which way is which
    let (m, l) = (pos2(pic.right() - 34.0, pic.bottom() - 34.0), 20.0);
    let v = &view.v;
    let p = ui.painter();
    p.circle_filled(m, 28.0, pal::bg().gamma_multiply(0.6));
    let mut ax: Vec<(usize, f32)> = (0..3).map(|k| (k, v.back[k])).collect();
    ax.sort_by(|a, b| a.1.total_cmp(&b.1));
    for (k, _) in ax {
        let e = m + vec2(v.right[k], -v.up[k]) * l;
        p.line_segment([m, e], Stroke::new(lw(2.0), axis_color(k)));
        p.text(e, Align2::CENTER_CENTER, ["X", "Y", "Z"][k], fid(10.0), pal::text());
    }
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
            if let (What::Mesh { points, mirror, .. }, Some(w)) = (&mut n.what, item.as_ref().and_then(turned)) {
                for i in sel {
                    if let Some(p) = points.get_mut(*i) {
                        // (the middle of a mirrored shape stays in the middle)
                        let edge = *mirror && p[0] == 0.0;
                        *p = [0, 1, 2].map(|c| p[c] + w[c]);
                        if *mirror {
                            p[0] = if edge { 0.0 } else { p[0].max(0.0) };
                        }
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
            d.film_ui.sel = vec![clip];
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
                d.film_ui.left = crate::ui::film::Left::Scene;
                let list = Rect::from_min_max(pos2(0.0, 460.0), pos2(300.0, 1400.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(list), |ui| outliner(d, ui, clip));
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
        let row = w.frame(vec![]).into_iter().find(|l| l.0 == "Camera" && l.1.y > PIC.bottom()).unwrap().1;
        w.click(row);
        w.press("+ Shot here");
        assert_eq!(w.s().shots.len(), 1, "there is one at this beat");
        w.press("World");
        assert_eq!(w.d.film_ui.space.tab, Tab::World);
        w.press("c");
        assert_eq!((w.d.film_ui.space.sel, w.d.film_ui.space.tab), (Some(2), Tab::Objects));
        let (ctx, clip) = (w.ctx.clone(), w.clip);
        for (key, m, n) in [(egui::Key::D, Modifiers::COMMAND, 3), (egui::Key::Delete, Modifiers::NONE, 2)] {
            let d = &mut w.d;
            let _ = ctx.run_ui(RawInput { events: vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: m }], ..Default::default() }, |ui| assert!(keys(d, ui, clip)));
            assert_eq!(w.s().nodes.len(), n);
        }
    }

    /// The switches in the list, and dragging one object onto another.
    #[test]
    fn list_switches_and_belonging() {
        let n = |id, name: &str| Node { id, ..Node::new(name, What::Cube, Moves::default()) };
        let mut w = W::new(vec![n(1, "one"), n(2, "two"), n(3, "three")]);
        let at = |w: &mut W, l: &str| w.frame(vec![]).into_iter().find(|x| x.0 == l).unwrap().1;
        let y = at(&mut w, "two").y;
        w.click(pos2(300.0 - 50.0, y));
        assert!(!w.s().nodes[1].visible);
        w.click(pos2(300.0 - 50.0, y));
        w.click(pos2(300.0 - 30.0, y));
        assert!(w.s().nodes[1].solo && w.s().nodes[1].visible);
        w.click(pos2(300.0 - 10.0, y));
        assert!(w.s().nodes[1].locked);
        // (locked: the picture's clicks miss it, and the others aren't drawn)
        w.click(PIC.center());
        assert_eq!(w.d.film_ui.space.sel, None);
        // nor does the list select it
        let p = at(&mut w, "two");
        w.click(p);
        assert_eq!(w.d.film_ui.space.sel, None);
        show_all(&mut w.d, w.clip);
        let (a, b) = (at(&mut w, "three"), at(&mut w, "one"));
        w.drag(a, b, PointerButton::Primary);
        assert_eq!(w.s().nodes[2].parent, Some(1));
        let (a, b) = (at(&mut w, "one"), at(&mut w, "three"));
        w.drag(a, b, PointerButton::Primary);
        assert_eq!(w.s().nodes[0].parent, None, "it would hold itself");
    }

    /// A locked group keeps all in it from being selected; locking lets go of what is selected.
    #[test]
    fn locked_groups() {
        let g = |id, parent, name: &str| Node { id, parent, ..Node::new(name, What::Group, Moves::default()) };
        let mut w = W::new(vec![g(1, None, "outer"), g(2, Some(1), "inner"), Node { id: 3, parent: Some(2), ..Node::new("cube", What::Cube, Moves::default()) }]);
        let at = |w: &mut W, l: &str| w.frame(vec![]).into_iter().find(|x| x.0 == l && x.1.x < 300.0 && x.1.y > PIC.bottom()).unwrap().1;
        w.click(PIC.center());
        assert_eq!(w.d.film_ui.space.sel, Some(3));
        let y = at(&mut w, "outer").y;
        w.click(pos2(300.0 - 10.0, y));
        assert!(w.s().nodes[0].locked && !w.s().nodes[2].locked);
        assert_eq!(w.d.film_ui.space.sel, None, "locked with its group");
        w.click(PIC.center());
        for l in ["outer", "inner", "cube"] {
            let p = at(&mut w, l);
            w.click(p);
            assert_eq!(w.d.film_ui.space.sel, None, "{l}");
        }
        // a drag over it turns the camera instead
        let was = w.s().nodes;
        w.drag(PIC.center(), PIC.center() + vec2(50.0, 0.0), PointerButton::Primary);
        assert!(w.s().nodes == was && w.s().shots[0].place.value(P3::Yaw, 0.0) != 0.0);
        set_locks(&mut w.d, w.clip, false);
        let p = at(&mut w, "cube");
        w.click(p);
        assert_eq!(w.d.film_ui.space.sel, Some(3));
        set_locks(&mut w.d, w.clip, true);
        assert!(w.s().nodes[2].locked && w.d.film_ui.space.sel.is_none());
    }

    /// Arrows move along one axis, rings turn it with the pointer, handles size one side; the
    /// free view leaves the camera alone.
    #[test]
    fn handles_and_the_free_view() {
        let mut w = W::new(vec![Node { id: 1, ..Node::new("c", What::Cube, Moves::of(&[(P3::Yaw, 40.0), (P3::Pitch, 15.0)])) }]);
        w.d.film_ui.space.free = Some(Moves::of(&[(P3::Dist, 6.0), (P3::Yaw, 25.0), (P3::Pitch, 30.0)]));
        w.d.film_ui.space.sel = Some(1);
        let shots = w.s().shots.clone();
        let hs = |w: &W, t| {
            let s = w.s();
            let none = HashMap::new();
            let now = Now { t: 0.0, beat: 0.0, spb: 0.5, onsets: &none };
            let view = Pic { r: PIC, v: space::view(&seen(&w.d.film_ui.space, &s), &now) };
            Handles::of(&s, &now, &view, 1, None, t).unwrap()
        };
        let v = |w: &W, q| w.s().nodes[0].place.value(q, 0.0);
        for (k, q) in [P3::X, P3::Y, P3::Z].into_iter().enumerate() {
            let before = [P3::X, P3::Y, P3::Z].map(|q| v(&w, q));
            let l = hs(&w, Tool::Move).lines[k].clone();
            let m = l[0] + (l[1] - l[0]) * 0.7;
            w.drag(m, m + (l[1] - l[0]) * 0.5, PointerButton::Primary);
            let after = [P3::X, P3::Y, P3::Z].map(|q| v(&w, q));
            assert!(after[k] > before[k] + 0.1, "{q:?}: {before:?} {after:?}");
            assert!((0..3).all(|j| j == k || after[j] == before[j]), "{q:?} only: {before:?} {after:?}");
            // (what was grabbed is still under the pointer)
            let now = hs(&w, Tool::Move).lines[k].clone();
            assert!((now[0] - l[0] - (l[1] - l[0]) * 0.5).length() < 12.0);
        }
        for (k, q) in [P3::Pitch, P3::Yaw, P3::Roll].into_iter().enumerate() {
            w.d.film_ui.space.tool = Tool::Turn;
            let h = hs(&w, Tool::Turn);
            // a point of the ring away from the others, dragged a sixth of the way round
            let i = (0..40).find(|i| h.hit(h.lines[k][*i]) == Some(k) && h.hit(h.lines[k][*i + 1]) == Some(k) && h.lines[k][*i].distance(h.mid) > 25.0).unwrap();
            let (a, b) = (h.lines[k][i], h.lines[k][i + 8]);
            let side = |w: &W| {
                let s = w.s();
                let p = &s.nodes[0].place;
                let m = M34::turn(p.value(P3::Yaw, 0.0), p.value(P3::Pitch, 0.0), p.value(P3::Roll, 0.0));
                let mut e = [0.5, 0.5, 0.5];
                e[k] = 0.0;
                m.point(e)
            };
            let was = side(&w);
            w.drag(a, b, PointerButton::Primary);
            let now = side(&w);
            assert!((v(&w, q)).is_finite() && was != now);
            // it went the way the pointer went round the ring
            let ax = axes(&M34::ID, &w.s().nodes[0], 0.0, Tool::Turn)[k];
            let c = mesh::cross(was, now);
            let turned = c[0] * ax[0] + c[1] * ax[1] + c[2] * ax[2];
            // (the rings' points go round from u to a x u: with the axis)
            assert!(turned > 0.05, "{q:?} turned {turned}");
        }
        w.d.film_ui.space.tool = Tool::Scale;
        let l = hs(&w, Tool::Scale).lines[0].clone();
        w.drag(l[1], l[1] + (l[1] - l[0]), PointerButton::Primary);
        assert!((v(&w, P3::W) - 2.0).abs() < 0.05 && v(&w, P3::H) == 1.0, "{}", v(&w, P3::W));
        // turning the view beside it
        let yaw = w.d.film_ui.space.free.as_ref().unwrap().value(P3::Yaw, 0.0);
        w.drag(pos2(120.0, 380.0), pos2(170.0, 380.0), PointerButton::Primary);
        assert!((w.d.film_ui.space.free.as_ref().unwrap().value(P3::Yaw, 0.0) - yaw + 15.0).abs() < 1e-3);
        assert_eq!(w.s().shots, shots, "the camera stayed");
        w.press("Put the camera here");
        assert!((w.s().shots[0].place.value(P3::Yaw, 0.0) - yaw + 15.0).abs() < 1e-3 && w.d.film_ui.space.free.is_none());
    }

    #[test]
    fn keyframe_rows() {
        let mut m = Moves::default();
        m.key(P3::X, 0.0, 1.0, None);
        m.key(P3::X, 4.0, 2.0, Some(Ease::Linear));
        let mut s = Space { nodes: vec![Node { id: 1, ..Node::new("c", What::Cube, m) }], shots: vec![Shot::default(), Shot { at: 8.0, ..Default::default() }], ..Default::default() };
        s.shots[1].place.key(P3::Yaw, 1.0, 30.0, None);
        assert_eq!(lanes(&s).iter().map(|l| (l.1.clone(), l.2.iter().map(|k| k.0).collect::<Vec<_>>())).collect::<Vec<_>>(), [("Camera shots".to_string(), vec![0.0, 8.0]), ("Shot 2: Turn".into(), vec![9.0]), ("c: X".into(), vec![0.0, 4.0])]);
        move_key(&mut s, SceneKey::Node(1, P3::X), 4.0, 6.0);
        move_key(&mut s, SceneKey::Shot(1, P3::Yaw), 9.0, 10.0);
        ease_key(&mut s, SceneKey::Node(1, P3::X), 6.0, Ease::Steps);
        let k = &s.nodes[0].place.keys[&P3::X][1];
        assert_eq!((k.at, k.v, k.ease, s.shots[1].place.keys[&P3::Yaw][0].at), (6.0, 2.0, Ease::Steps, 2.0));
        delete_key(&mut s, SceneKey::Node(1, P3::X), 6.0);
        delete_key(&mut s, SceneKey::Shots, 8.0);
        assert_eq!((s.nodes[0].place.keys[&P3::X].len(), s.shots.len()), (1, 1));
        s.check().unwrap();
    }

    /// Sides by hand: a video on the front only, a cube's sides, and faces that keep theirs
    /// while the shape is changed.
    #[test]
    fn sides_by_hand() {
        let mut w = W::new(vec![Node { id: 1, ..Node::new("p", What::Picture { path: "/none.png".into(), from: 0.0 }, Moves::default()) }]);
        w.click(PIC.center());
        w.press("Sides");
        for _ in 0..30 {
            w.frame(vec![]);
        }
        w.press("Front");
        let sides = |w: &W| w.s().nodes[0].sides.iter().map(|s| (s.side.clone(), s.skin.is_some(), s.hide)).collect::<Vec<_>>();
        assert_eq!(sides(&w), [("back".to_string(), false, false)]);
        w.press("Both");
        assert!(sides(&w).is_empty());

        let mut w = W::new(vec![Node { id: 1, ..Node::new("c", What::Cube, Moves::default()) }]);
        w.click(PIC.center());
        w.press("Top");
        w.press("Open");
        assert_eq!(sides(&w), [("top".to_string(), false, true)]);
        w.press("Right");
        w.press("Plain");
        w.press("To own shape");
        assert_eq!(sides(&w), [("2".to_string(), false, true), ("0".to_string(), false, false)]);
        // the right one is pulled out and keeps its side; one that goes takes it along
        let right = |w: &W| if let What::Mesh { points, .. } = &w.s().nodes[0].what { (0..points.len()).filter(|i| points[*i][0] > 0.4).collect::<Vec<_>>() } else { panic!() };
        w.d.film_ui.space.points = right(&w);
        w.frame(vec![]);
        w.press("Pull out");
        assert_eq!(sides(&w).len(), 2);
        assert!(w.s().check().is_ok());
        w.press("Delete faces");
        assert_eq!(sides(&w).iter().filter(|s| !s.2).count(), 0);
        w.s().check().unwrap();
    }

    /// A click picks the side it falls on; its colour gets keyframes; shapes are worked on with
    /// the buttons.
    #[test]
    fn sides_and_shapes_by_click() {
        let mut w = W::new(vec![
            Node { id: 1, ..Node::new("c", What::Cube, Moves::default()) },
            Node { id: 2, ..Node::new("ball", What::Ball { sides: 12 }, Moves::of(&[(P3::X, 0.6), (P3::Size, 0.6)])) },
        ]);
        let mut s = w.s();
        s.shots[0].place = Moves::of(&[(P3::Dist, 5.0), (P3::Yaw, 45.0), (P3::Pitch, 35.0)]);
        put(&mut w.d, w.clip, s);
        let mid = PIC.center();
        for (at, side) in [(mid + vec2(0.0, -40.0), "top"), (mid + vec2(-20.0, 45.0), "front")] {
            w.click(at);
            assert_eq!((w.d.film_ui.space.sel, w.d.film_ui.space.side.as_str()), (Some(1), side));
        }
        assert_eq!(w.d.film_ui.space.outline(&What::Cube).len(), 4, "its four edges");
        w.press("Plain");
        let mut s = w.s();
        s.nodes[0].sides[0].place.key(P3::Opacity, 1.0, 0.5, None);
        s.check().unwrap();
        assert!(lanes(&s).iter().any(|l| l.0 == SceneKey::Side(1, 0, P3::Opacity) && l.1 == "c, front: Opacity"));
        w.press("Work on the shape");
        for _ in 0..30 {
            w.frame(vec![]);
        }
        let faces = |w: &W| if let What::Mesh { faces, mirror, .. } = &w.s().nodes[0].what { (faces.len(), *mirror) } else { (0, false) };
        w.press("Bevel");
        assert_eq!(faces(&w), (26, false));
        assert_eq!(w.s().nodes[0].sides[0].side, What::Cube.side("front").unwrap().to_string(), "the side kept its place");
        w.press("Mirror halves");
        assert!(faces(&w).1);
        w.press("Mirror halves");
        assert_eq!(faces(&w).1, false);
        w.press("Cut out");
        let p = w.frame(vec![]).into_iter().filter(|l| l.0 == "ball").max_by(|a, b| a.1.x.total_cmp(&b.1.x)).unwrap().1;
        w.click(p);
        assert_eq!((w.s().nodes.len(), w.d.status.clone()), (1, None));
        assert!(faces(&w).0 > 26);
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
