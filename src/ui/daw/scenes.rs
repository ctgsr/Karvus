//! The Scenes page: which scene, its layers, and the picture itself, where clips are taken by hand
//! and moved, sized, turned, swapped and stacked. (The Preview takes them too while this is open.)
//! What a drag does is worked out in `scenemove`.

use super::scenemove::{apply, corners, inside, shown, to_box, Drag, Grab, Stage};
use super::{track_color, video::enum_combo};
use crate::app::App;
use crate::daw::project::{ClipData, TrackKind};
use crate::daw::{DawState, Win};
use crate::settings::VideoPreview;
use crate::ui::icons::{self, Icon};
use crate::ui::theme::*;
use crate::ui::{color, touch, widgets, HintExt as _};
use crate::video::media::Image;
use crate::video::model::*;
use crate::video::snap::VideoSnap;
use egui::{pos2, vec2, Align2, Color32, CursorIcon, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::sync::Arc;

/// How far above its clip the round grip that turns it is.
const STEM: f32 = 22.0;
/// Width of the list beside the picture.
const LIST: f32 = 176.0;

/// A track taken from the list, to put in the picture.
#[derive(Clone, Copy)]
struct TrackDrag(u64);

/// (id, name, colour)
type Named = (u64, String, usize);

fn dim(t: impl Into<String>) -> RichText {
    RichText::new(t).small().color(pal::text_dim())
}

/// Tracks that can show video, in track order.
fn video_tracks(d: &DawState) -> Vec<(u64, String, usize)> {
    d.project
        .tracks
        .iter()
        .filter(|t| match t.kind {
            TrackKind::Instrument => t.instruments.iter().any(|s| s.video.is_some()),
            TrackKind::Audio | TrackKind::Group => t.clips.iter().any(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some())),
        })
        .map(|t| (t.id, t.name.clone(), t.color))
        .collect()
}

/// `room`: the height there is for the whole page.
pub fn page(app: &mut App, ui: &mut Ui, room: f32) {
    let q = app.prefs.video_preview;
    view(&mut app.daw, ui, room, Some(&q));
}

/// Without `q` no picture is drawn, only what lies over it (tests).
fn view(d: &mut DawState, ui: &mut Ui, room: f32, q: Option<&VideoPreview>) {
    let tracks = video_tracks(d);
    let ids: Vec<u64> = tracks.iter().map(|t| t.0).collect();
    settle(d, &ids);
    let v = &d.project.video;
    let shape = v.width.max(1) as f32 / v.height.max(1) as f32;
    let all = ui.available_width();
    // in a low panel the picture stands beside everything else, as tall as the panel
    if room < 560.0 && all > 620.0 && d.video.scene.is_some() {
        let h = (room - 4.0).max(150.0).min(all * 0.58 / shape);
        let size = vec2(h * shape, h);
        ui.horizontal_top(|ui| {
            let w = all - size.x - ui.spacing().item_spacing.x - 4.0;
            ui.allocate_ui_with_layout(vec2(w, room - 4.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(w);
                egui::ScrollArea::vertical().id_salt("scene_side").max_height(room - 4.0).auto_shrink([false, false]).show(ui, |ui| {
                    scene_row(d, ui, &ids);
                    let Some(sid) = d.video.scene else { return };
                    layer_row(d, ui, sid);
                    grid_row(d, ui, sid, &ids);
                    clip_rows(d, ui, sid);
                    ui.add_space(4.0);
                    clip_list(d, ui, sid, &tracks);
                });
            });
            if let Some(sid) = d.video.scene {
                canvas(d, ui, sid, size, q);
            }
        });
        return;
    }
    let top = ui.cursor().top();
    scene_row(d, ui, &ids);
    let Some(sid) = d.video.scene else {
        ui.label(dim("No scenes yet: every track with video gets a cell of an automatic grid. Press New, then drag the clips in the picture where you want them."));
        return;
    };
    layer_row(d, ui, sid);
    grid_row(d, ui, sid, &ids);
    ui.add_space(3.0);
    if all > 460.0 {
        // the picture takes what is left, over the rows of the selected clip
        let left = room - (ui.cursor().top() - top) - 96.0;
        ui.horizontal_top(|ui| {
            let h = ((ui.available_width() - LIST - 12.0) / shape).min(left.max(170.0));
            let size = vec2(h * shape, h);
            ui.allocate_ui_with_layout(vec2(LIST, size.y), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(LIST);
                egui::ScrollArea::vertical().id_salt("scene_clips").max_height(size.y).auto_shrink([false, true]).show(ui, |ui| clip_list(d, ui, sid, &tracks));
            });
            canvas(d, ui, sid, size, q);
        });
        clip_rows(d, ui, sid);
    } else {
        // (narrow: as wide as it goes, and the page scrolls)
        let h = (all / shape).min((room * 0.75).max(170.0));
        canvas(d, ui, sid, vec2(h * shape, h), q);
        clip_rows(d, ui, sid);
        ui.add_space(4.0);
        clip_list(d, ui, sid, &tracks);
    }
}

/// What is selected may be gone (undo, others' edits).
fn settle(d: &mut DawState, ids: &[u64]) {
    if d.video.scene.and_then(|s| d.project.video.scene(s)).is_none() {
        d.video.scene = d.project.video.scenes.first().map(|s| s.id);
        d.video.layer = None;
        d.video.cell = None;
    }
    let sc = d.video.scene.and_then(|s| d.project.video.scene(s));
    if d.video.layer.is_some_and(|i| sc.is_none_or(|s| i >= s.layers.len())) {
        d.video.layer = None;
        d.video.cell = None;
    }
    if d.video.cell.is_some_and(|i| grid(d).is_none_or(|g| i >= g.slots.len())) {
        d.video.cell = None;
    }
    if !d.video.paint.is_some_and(|p| ids.contains(&p)) {
        d.video.paint = ids.first().copied();
    }
}

/// The grid being edited.
fn grid(d: &DawState) -> Option<&Grid> {
    let sc = d.project.video.scene(d.video.scene?)?;
    match d.video.layer {
        None => Some(&sc.grid),
        Some(i) => sc.layers.get(i).map(|l| &l.grid),
    }
}

fn grid_mut(d: &mut DawState) -> Option<&mut Grid> {
    d.project.video.scene_mut(d.video.scene?)?.grid_mut(d.video.layer)
}

fn selected(d: &mut DawState) -> Option<&mut Slot> {
    let i = d.video.cell?;
    grid_mut(d)?.slots.get_mut(i)
}

/// The Scenes page is on screen.
fn open(d: &DawState) -> bool {
    d.video.page == 1 && d.is_open(Win::Video)
}

/// Delete is for the clip selected in the scene.
pub fn has_keys(d: &DawState) -> bool {
    matches!(d.windows.focus, Win::Video | Win::Preview) && open(d) && d.video.cell.is_some_and(|i| grid(d).is_some_and(|g| i < g.slots.len()))
}

/// Take the selected clip out of the scene.
pub fn remove(d: &mut DawState) {
    if let (Some(i), Some(g)) = (d.video.cell.take(), grid_mut(d)) {
        if i < g.slots.len() {
            g.slots.remove(i);
        }
    }
}

fn select_scene(d: &mut DawState, id: u64) {
    if d.video.scene != Some(id) {
        d.video.scene = Some(id);
        d.video.layer = None;
        d.video.cell = None;
    }
}

// ---------------------------------------------------------------- rows over the picture

/// Scenes side by side, and what can be done with them.
fn scene_row(d: &mut DawState, ui: &mut Ui, ids: &[u64]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        if ui.small_button("New").hint("A scene with one clip for each track with video").clicked() {
            let v = &mut d.project.video;
            let id = v.new_id();
            let n = v.scenes.len() + 1;
            v.scenes.push(Scene::auto(id, &format!("Scene {n}"), ids));
            select_scene(d, id);
        }
        let cur = d.video.scene;
        if let Some(id) = cur {
            if ui.small_button("Duplicate").hint("A copy of this scene, right after it").clicked() {
                d.copy_scene(id, None);
                d.paste_scene(crate::daw::ScenePaste::NewScene);
            }
            if ui.small_button("Copy").hint("Copy this scene, to paste as a new scene, as layers of another scene, or over one (also in another project: tracks are found by name)").clicked() {
                d.copy_scene(id, None);
            }
        }
        paste_button(d, ui);
        if let Some(id) = cur {
            if ui.small_button("Delete").hint("Delete this scene, and the cues showing it").clicked() {
                d.project.video.remove_scene(id);
                d.video.scene = None;
                settle(d, ids);
            }
        }
        if let Some(sc) = d.video.scene.and_then(|s| d.project.video.scene_mut(s)) {
            ui.add(egui::TextEdit::singleline(&mut sc.name).desired_width(110.0)).hint("The scene's name");
            ui.color_edit_button_srgb(&mut sc.bg).hint("Background");
        }
    });
    if !d.project.video.scenes.is_empty() {
        egui::ScrollArea::horizontal().id_salt("scene_tabs").show(ui, |ui| ui.horizontal(|ui| scene_tabs(d, ui)));
    }
}

fn scene_tabs(d: &mut DawState, ui: &mut Ui) {
    ui.spacing_mut().item_spacing.x = 3.0;
    // drag a scene to move it: cues keep their scenes; the first one shows before the first cue
    let mut order = widgets::Reorder::new(false);
    let mut pick = None;
    for s in &d.project.video.scenes {
        let r = ui.add(egui::Button::new(&s.name).selected(d.video.scene == Some(s.id)).min_size(vec2(64.0, 20.0)).sense(Sense::click_and_drag())).hint("Click to edit, drag to move. The first scene shows until the first cue.");
        if r.clicked() || r.drag_started() {
            pick = Some(s.id);
        }
        order.item(&r);
    }
    if let Some((from, to)) = order.finish(ui) {
        widgets::move_item(&mut d.project.video.scenes, from, to);
    }
    if let Some(id) = pick {
        select_scene(d, id);
    }
}

/// The base grid and the sub-scenes over it, and the settings of the one being edited.
fn layer_row(d: &mut DawState, ui: &mut Ui, sid: u64) {
    let has_clip = d.video.clipboard.is_some();
    let mut cmd: Option<(Option<usize>, MenuCmd)> = None;
    let mut to: Option<Option<usize>> = None;
    let mut moved = None;
    let mut new = false;
    let now = d.video.layer;
    let Some(sc) = d.project.video.scene_mut(sid) else { return };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.label(dim("Layers")).hint("Clicks in the picture stay in the layer chosen here, and the others are darkened. Alt+click goes to clips of other layers.");
        let base = ui.add(egui::Button::new(RichText::new("Base").small()).selected(now.is_none())).hint("The scene's own grid, over the whole frame (right-click: copy / paste)");
        if base.clicked() {
            to = Some(None);
        }
        base.context_menu(|ui| {
            if ui.button("Copy scene").clicked() {
                cmd = Some((None, MenuCmd::Copy));
                ui.close();
            }
            if ui.add_enabled(has_clip, egui::Button::new("Paste over the base grid")).clicked() {
                cmd = Some((None, MenuCmd::Paste));
                ui.close();
            }
        });
        // drag a layer sideways to change what draws on top (right = above)
        let mut order = widgets::Reorder::new(false);
        for (i, l) in sc.layers.iter().enumerate() {
            let txt = RichText::new(&l.name).small();
            let txt = if l.visible { txt } else { txt.strikethrough() };
            let r = ui.add(egui::Button::new(txt).selected(now == Some(i)).sense(Sense::click_and_drag())).hint("A sub-scene drawn above the layers to its left. Drag to move it.");
            if r.clicked() || r.drag_started() {
                to = Some(Some(i));
            }
            r.context_menu(|ui| {
                if ui.button("Copy").hint("Paste it into any scene, as a layer or over one").clicked() {
                    cmd = Some((Some(i), MenuCmd::Copy));
                    ui.close();
                }
                if ui.add_enabled(has_clip, egui::Button::new("Paste over this layer")).hint("Its cells become the copied ones; it keeps its place and name").clicked() {
                    cmd = Some((Some(i), MenuCmd::Paste));
                    ui.close();
                }
                if ui.button("Delete").clicked() {
                    cmd = Some((Some(i), MenuCmd::Delete));
                    ui.close();
                }
            });
            order.item(&r);
        }
        moved = order.finish(ui);
        new = ui.small_button("+ Layer").hint("A sub-scene above the others: its own grid, over all or part of the frame; its empty cells show the layers below").clicked();
        let Some(i) = now.filter(|i| *i < sc.layers.len()) else { return };
        ui.separator();
        let n = sc.layers.len();
        let l = &mut sc.layers[i];
        ui.add(egui::TextEdit::singleline(&mut l.name).desired_width(80.0)).hint("The layer's name");
        if icons::button(ui, if l.visible { Icon::Eye } else { Icon::EyeOff }, false, "Show this layer").clicked() {
            l.visible = !l.visible;
        }
        ui.label(dim("opacity"));
        ui.spacing_mut().slider_width = 60.0;
        ui.add(egui::Slider::new(&mut l.opacity, 0.0..=1.0).show_value(false));
        let mut fill = l.bg.is_some();
        if ui.checkbox(&mut fill, "fill").hint("Fill the layer's area with a colour first (otherwise the layers below show through its empty cells)").changed() {
            l.bg = fill.then_some([0, 0, 0]);
        }
        if let Some(bg) = l.bg.as_mut() {
            ui.color_edit_button_srgb(bg);
        }
        ui.label(dim("area"));
        for (k, tip) in ["Left edge of the layer", "Top edge of the layer", "Right edge of the layer", "Bottom edge of the layer"].iter().enumerate() {
            percent(ui, &mut l.area[k], 0.0, 1.0, tip);
        }
        if ui.small_button("Full").hint("Over the whole frame").clicked() {
            l.area = [0.0, 0.0, 1.0, 1.0];
        }
        if ui.small_button("Centre").hint("The middle half of the frame").clicked() {
            l.area = [0.25, 0.25, 0.75, 0.75];
        }
        if ui.add_enabled(i > 0, egui::Button::new("Down").small()).hint("Draw below the layer before it").clicked() {
            moved = Some((i, i - 1));
        }
        if ui.add_enabled(i + 1 < n, egui::Button::new("Up").small()).hint("Draw above the layer after it").clicked() {
            moved = Some((i, i + 1));
        }
        if ui.small_button("Delete").hint("Delete this layer").clicked() {
            cmd = Some((Some(i), MenuCmd::Delete));
        }
    });
    if let Some((from, into)) = moved {
        widgets::move_item(&mut sc.layers, from, into);
        // (the clip stays selected if it is its layer that moved)
        if now == Some(from) {
            d.video.layer = Some(into);
        } else {
            to = Some(Some(into));
        }
    }
    if let Some((layer, cmd)) = cmd {
        match cmd {
            MenuCmd::Copy => d.copy_scene(sid, layer),
            MenuCmd::Paste => {
                d.video.layer = layer;
                d.video.cell = None;
                d.paste_scene(crate::daw::ScenePaste::Replace);
            }
            MenuCmd::Delete => {
                if let (Some(i), Some(sc)) = (layer, d.project.video.scene_mut(sid)) {
                    if i < sc.layers.len() {
                        sc.layers.remove(i);
                    }
                }
                d.video.layer = None;
                d.video.cell = None;
            }
        }
    }
    if new {
        let id = d.project.video.new_id();
        let Some(sc) = d.project.video.scene_mut(sid) else { return };
        // each new layer gets a finer grid than the one below
        let c = (sc.layers.last().map(|l| l.grid.cols).unwrap_or(sc.grid.cols) + 1).min(16);
        to = Some(Some(sc.add_layer(id, c, c)));
    }
    if let Some(l) = to.filter(|l| *l != d.video.layer) {
        d.video.layer = l;
        d.video.cell = None;
    }
}

/// The grid's size, snapping, and what fills it by itself.
fn grid_row(d: &mut DawState, ui: &mut Ui, sid: u64, ids: &[u64]) {
    let pick = d.video.paint;
    let name = pick.and_then(|p| d.project.track(p)).map(|t| t.name.clone()).unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        ui.toggle_value(&mut d.video.snap, RichText::new("Snap").small()).hint("Clips you drag are caught by the grid's cells, the picture's edges and middle, and each other. Hold Alt to place one freely.");
        let Some(g) = d.project.video.scene_mut(sid).and_then(|sc| sc.grid_mut(d.video.layer)) else { return };
        let (mut c, mut r) = (g.cols, g.rows);
        ui.label(dim("grid"));
        let ch = ui.add(egui::DragValue::new(&mut c).range(1..=16)).hint("Columns").changed();
        ui.label("×");
        let rh = ui.add(egui::DragValue::new(&mut r).range(1..=16)).hint("Rows").changed();
        if ch || rh {
            g.set_size(c, r);
        }
        ui.label(dim("subdivision"));
        for n in [1, 2, 4, 8] {
            ui.selectable_value(&mut g.sub, n, RichText::new(format!("{n}×")).small()).hint(if n == 1 { "Clips go into whole cells".to_string() } else { format!("Clips can go on, and be as small as, a {} of a cell", ["half", "quarter", "", "eighth"][n as usize / 2 - 1]) });
        }
        // (a gap from an old project looks as it did until it is changed)
        if percent_named(ui, &mut g.gap, 0.0, 0.5, "gap ", "Space around the clips: this share of each clip's own width and height is left empty") {
            g.gap_each = true;
        }
        ui.separator();
        if ui.small_button("Auto fill").hint("One cell for each track with video, in place of what is here").clicked() {
            let auto = Grid::auto(ids);
            (g.cols, g.rows, g.slots) = (auto.cols, auto.rows, auto.slots);
            d.video.cell = None;
        }
        if ui.small_button("Clear").hint("Take every clip out of this layer").clicked() {
            g.slots.clear();
            d.video.cell = None;
        }
        if let Some(p) = pick {
            if ui.small_button("Spread voices").hint(format!("One cell for each voice of {name} (its chords and overlapping notes), in the first free cells")).clicked() {
                let n = voice_count(&d.project, p);
                if let Some(g) = grid_mut(d) {
                    spread_voices(g, p, n);
                }
            }
        }
    });
}

// ---------------------------------------------------------------- the list

/// What is in this layer, front first, then the tracks that aren't in the scene.
fn clip_list(d: &mut DawState, ui: &mut Ui, sid: u64, tracks: &[Named]) {
    let Some(sc) = d.project.video.scene(sid) else { return };
    let placed: Vec<u64> = sc.grid.slots.iter().chain(sc.layers.iter().flat_map(|l| &l.grid.slots)).map(|s| s.track).collect();
    let rows: Vec<(usize, Slot)> = grid(d).into_iter().flat_map(|g| g.slots.iter().copied().enumerate().rev()).collect();
    touch::list(ui.max_rect().intersect(ui.clip_rect()));
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.label(dim("In front"));
    if rows.is_empty() {
        ui.label(dim("Nothing in this layer yet."));
    }
    let mut order = widgets::Reorder::new(true);
    let (mut pick, mut gone) = (None, None);
    for (i, s) in &rows {
        ui.push_id(("clip", i), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let (name, col) = named(d, s.track);
                let on = d.video.cell == Some(*i);
                let text = RichText::new(format!("{name}{}", tag(s))).small().color(if on { color::polarity_text(col) } else { col });
                let b = egui::Button::new(text).truncate().fill(if on { col } else { pal::bg_raised() }).min_size(vec2(ui.available_width() - 24.0, 20.0)).sense(Sense::click_and_drag());
                let r = ui.add_sized([ui.available_width() - 24.0, 20.0], b).hint("Click to select it in the picture, drag up or down to put it in front of others or behind them");
                if r.clicked() || r.drag_started() {
                    pick = Some(*i);
                }
                order.item(&r);
                if ui.add_sized([20.0, 20.0], egui::Button::new("–")).hint(format!("Take {name} out of the picture")).clicked() {
                    gone = Some(*i);
                }
            });
        });
    }
    if let Some(i) = pick {
        d.video.cell = Some(i);
        d.video.paint = grid(d).and_then(|g| g.slots.get(i)).map(|s| s.track).or(d.video.paint);
    }
    if let Some((from, to)) = order.finish(ui) {
        let n = rows.len();
        let (from, to) = (n - 1 - from, n - 1 - to);
        if let Some(g) = grid_mut(d) {
            widgets::move_item(&mut g.slots, from, to);
        }
        d.video.cell = Some(to);
    }
    if let Some(i) = gone {
        d.video.cell = Some(i);
        remove(d);
    }
    let rest: Vec<&Named> = tracks.iter().filter(|t| !placed.contains(&t.0)).collect();
    if !rest.is_empty() {
        ui.add_space(4.0);
        ui.label(dim("Not in the picture"));
    }
    let mut add = None;
    for (id, name, col) in rest {
        ui.push_id(("track", id), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let on = d.video.paint == Some(*id);
                let w = ui.available_width() - 24.0;
                let r = widgets::drag_source(ui, ui.scope_id().with("drag"), TrackDrag(*id), |ui| {
                    ui.add_sized([w, 20.0], egui::Button::new(RichText::new(name).small().color(track_color(*col))).truncate().selected(on).sense(Sense::hover()))
                });
                if r.response.hint("Drag it into the picture, or click it and then drag over empty cells").clicked() {
                    d.video.paint = Some(*id);
                }
                if ui.add_sized([20.0, 20.0], egui::Button::new("+")).hint(format!("Put {name} in the picture: in the first free cell, or in the middle")).clicked() {
                    add = Some(*id);
                }
            });
        });
    }
    if let Some(t) = add {
        put(d, t, None);
    }
}

fn named(d: &DawState, track: u64) -> (String, Color32) {
    d.project.track(track).map(|t| (t.name.clone(), track_color(t.color))).unwrap_or(("?".into(), pal::text_dim()))
}

/// What a clip shows other than its track's latest note.
fn tag(s: &Slot) -> String {
    let v = if s.voice > 0 { format!("  v{}", s.voice) } else { String::new() };
    let t = if s.delay > 0.0 { format!("  +{}", (s.delay * 100.0).round() / 100.0) } else { String::new() };
    v + &t
}

/// Put a track into the edited grid: into cell `at`, or the first free one; into the middle (or
/// around `at`) if that is taken. It gets selected.
fn put(d: &mut DawState, track: u64, at: Option<(u32, u32, [f32; 2])>) {
    let Some(g) = grid_mut(d) else { return };
    let free = match at {
        Some((c, r, _)) => g.slot_at(c, r).is_none().then_some((c, r)),
        None => (0..g.rows).flat_map(|r| (0..g.cols).map(move |c| (c, r))).find(|(c, r)| g.slot_at(*c, *r).is_none()),
    };
    let mut s = Slot::new(track, 0, 0, 1, 1);
    match free {
        Some((c, r)) => (s.col, s.row) = (c, r),
        None => {
            let (w, h) = (1.0 / g.cols.max(2) as f32, 1.0 / g.rows.max(2) as f32);
            let [x, y] = at.map_or([0.5, 0.5], |a| a.2);
            s.set_free([x - w * 0.5, y - h * 0.5, x + w * 0.5, y + h * 0.5]);
        }
    }
    g.slots.push(s);
    d.video.cell = Some(g.slots.len() - 1);
    d.video.paint = Some(track);
}

/// Put a track over the steps of the grid from `a` to `b`, and select it.
fn draw(d: &mut DawState, track: u64, a: (u32, u32), b: (u32, u32)) {
    let Some(g) = grid_mut(d) else { return };
    let k = g.step();
    g.place_at(track, [a.0.min(b.0) * k, a.1.min(b.1) * k, (a.0.abs_diff(b.0) + 1) * k, (a.1.abs_diff(b.1) + 1) * k]);
    d.video.cell = Some(g.slots.len() - 1);
}

// ---------------------------------------------------------------- the picture

/// The Scenes page's picture, kept while nothing changes.
#[derive(Default)]
pub struct Picture {
    tex: Option<egui::TextureHandle>,
    img: Option<Image>,
    /// The song, the scene, the time, whether the song rests, and the size it was drawn from.
    of: Option<(Arc<VideoSnap>, Scene, u64, bool, [u32; 2])>,
}

/// The scene as it shows at `t`. While the song rests, a track with nothing to show gives the
/// picture of its next note (or its last), so that there is something to take hold of.
fn scene_snap(snap: &VideoSnap, sc: &Scene, t: f64, resting: bool) -> VideoSnap {
    let mut s = snap.at(t).into_owned();
    s.scenes = vec![sc.clone()];
    s.cues.clear();
    s.film = None;
    s.auto = None;
    if resting {
        let cells: Vec<Slot> = sc.cells(1.0, 1.0).iter().filter_map(|c| c.slot).collect();
        for l in &mut s.layers {
            if cells.iter().any(|c| c.track == l.track && l.active_voice(t - c.delay.max(0.0) * s.spb, c.voice).is_some()) {
                continue;
            }
            let n = l.events.partition_point(|e| e.start < t);
            let Some(e) = l.events.get(n).or(l.events.last()) else { continue };
            // (from long ago, so that nothing is still coming in)
            let still = crate::video::snap::Event { start: t - 600.0, end: t + 600.0, rate: 0.0, index: 0, steps: [0, 0], flip: (false, false), voice: 1, mods: None, fx: None, shade: Default::default(), ..e.clone() };
            l.events = Arc::new(vec![still]);
            l.voices = Arc::new(vec![vec![0]; 16]);
        }
    }
    s
}

/// The scene as its page shows it while `layer` is worked on: that layer over all others, and they
/// darkened. As it is when there is nothing on the layer yet, or nothing else to tell it from.
fn focused(sc: &Scene, layer: Option<usize>) -> Scene {
    let mut out = sc.clone();
    let shows = |l: &SubScene| l.visible && (l.bg.is_some() || !l.grid.slots.is_empty());
    let others = (layer.is_some() && !sc.grid.slots.is_empty()) || sc.layers.iter().enumerate().any(|(i, l)| Some(i) != layer && shows(l));
    let whole = SubScene { id: 0, name: String::new(), grid: Grid::default(), area: [0.0, 0.0, 1.0, 1.0], opacity: 1.0, visible: true, bg: None };
    let top = match layer {
        None => SubScene { grid: std::mem::take(&mut out.grid), ..whole.clone() },
        Some(i) if i < out.layers.len() => out.layers.remove(i),
        Some(_) => return out,
    };
    if !others || !top.visible || top.grid.slots.is_empty() {
        return sc.clone();
    }
    out.layers.push(SubScene { bg: Some([0, 0, 0]), opacity: 0.65, ..whole });
    out.layers.push(top);
    out
}

fn draw_scene(d: &mut DawState, ui: &Ui, sid: u64, r: Rect, q: &VideoPreview) {
    let Some(sc) = d.project.video.scene(sid).map(|s| focused(s, d.video.layer)) else { return };
    let snap = d.video_snap();
    let t = d.project.beats_to_secs(d.position_beats());
    let w = ((r.width() * ui.ctx().pixels_per_point() * q.scale) as u32).clamp(32, q.max_width.clamp(32, 1280)) & !1;
    let h = ((w as f32 * r.height() / r.width().max(1.0)) as u32).max(2) & !1;
    let resting = !d.engine.shared.is_playing();
    let cache = d.video_cache.clone();
    let busy = snap.layers.iter().flat_map(|l| &l.sources).any(|p| {
        let s = cache.preview(p);
        s.error().is_none() && (!s.done() || s.fetching())
    });
    let same = d.video.stage.of.as_ref().is_some_and(|(a, b, c, e, f)| Arc::ptr_eq(a, &snap) && *b == sc && *c == t.to_bits() && *e == resting && *f == [w, h]);
    if !same || busy {
        let _p = crate::prof::scope("scenes: render");
        let mut img = d.video.stage.img.take().filter(|i| (i.w, i.h) == (w, h)).unwrap_or_else(|| Image::new(w, h));
        let get = |p: &std::path::Path| Some(cache.preview(p));
        crate::video::render(&scene_snap(&snap, &sc, t, resting), t, &mut img, &get);
        let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &img.px);
        let how = if q.smooth { egui::TextureOptions::LINEAR } else { egui::TextureOptions::NEAREST };
        match &mut d.video.stage.tex {
            Some(t) => t.set(ci, how),
            None => d.video.stage.tex = Some(ui.ctx().load_texture("scene_picture", ci, how)),
        }
        d.video.stage.img = Some(img);
        d.video.stage.of = Some((snap, sc, t.to_bits(), resting, [w, h]));
    }
    if busy {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    if let Some(t) = &d.video.stage.tex {
        ui.painter().image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
}

/// The picture of the scene, with its clips to take hold of. Returns where it is.
fn canvas(d: &mut DawState, ui: &mut Ui, sid: u64, size: egui::Vec2, q: Option<&VideoPreview>) -> Rect {
    // (handles may lie past the edge: some room around it)
    let (all, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let pic = all.shrink2(vec2(10.0, 10.0 * size.y / size.x.max(1.0)));
    ui.painter().rect_filled(all, cr(4.0), pal::stage());
    touch::block(all);
    hands(d, ui, pic, &resp);
    let bg = d.project.video.scene(sid).map(|s| s.bg).unwrap_or_default();
    ui.painter().rect_filled(pic, 0.0, Color32::from_rgb(bg[0], bg[1], bg[2]));
    if let Some(q) = q {
        draw_scene(d, ui, sid, pic, q);
    }
    marks(d, ui, pic, all, resp.id, true);
    pic
}

/// Clips can be taken in the Preview too, while the Scenes page is open.
pub fn on_preview(d: &mut DawState, ui: &mut Ui, pic: Rect) {
    if !open(d) || d.project.video.scenes.is_empty() || !d.project.video.film.tracks.is_empty() {
        return;
    }
    let snap = d.video_snap();
    let (_, now, _, done) = snap.scene_at(d.project.beats_to_secs(d.position_beats()));
    let Some(shows) = snap.scenes.get(now).map(|s| s.id).filter(|id| done >= 1.0 && d.project.video.scene(*id).is_some()) else { return };
    let resp = ui.interact(pic, ui.scope_id().with("scene_hands"), Sense::click_and_drag());
    if d.video.scene != Some(shows) {
        // another scene is being edited: a click goes to the one that shows
        if !(resp.clicked() || resp.drag_started()) {
            return;
        }
        select_scene(d, shows);
    }
    touch::block(pic);
    let ids: Vec<u64> = video_tracks(d).iter().map(|t| t.0).collect();
    settle(d, &ids);
    hands(d, ui, pic, &resp);
    marks(d, ui, pic, pic, resp.id, false);
}

/// The part of the picture a layer covers.
fn area_of(sc: &Scene, layer: Option<usize>, pic: Rect) -> Rect {
    let a = layer.and_then(|i| sc.layers.get(i)).map_or([0.0, 0.0, 1.0, 1.0], |l| l.area);
    let at = |x: f32, y: f32| pic.min + vec2(x * pic.width(), y * pic.height());
    Rect::from_min_max(at(a[0].min(a[2]), a[1].min(a[3])), at(a[0].max(a[2]), a[1].max(a[3])))
}

/// Everything in the picture, front first: layer, place in its grid, where it shows, its turn.
fn clips(sc: &Scene, pic: Rect) -> Vec<(Option<usize>, usize, Rect, f32)> {
    let mut out = Vec::new();
    let layers = (0..sc.layers.len()).rev().filter(|i| sc.layers[*i].visible).map(Some).chain([None]);
    for l in layers {
        let g = l.map_or(&sc.grid, |i| &sc.layers[i].grid);
        let area = area_of(sc, l, pic);
        out.extend(g.slots.iter().enumerate().rev().map(|(i, s)| (l, i, shown(g, s, area), s.roam.rotate)));
    }
    out
}

/// The grip that turns a clip, and where its stem starts.
fn grip(r: Rect, turn: f32, all: Rect) -> [egui::Pos2; 2] {
    let c = corners(r, turn);
    let top = c[0] + (c[1] - c[0]) * 0.5;
    let up = (top - r.center()).normalized() * STEM;
    // (inside the clip if there is no room over it)
    [top, if all.shrink(4.0).contains(top + up) { top + up } else { top - up }]
}

/// The handle of a clip at `p`.
fn handle(r: Rect, turn: f32, all: Rect, p: egui::Pos2, near: f32) -> Option<Grab> {
    if grip(r, turn, all)[1].distance(p) <= near {
        return Some(Grab::Turn);
    }
    let c = corners(r, turn);
    let corner = (0..4).filter(|k| c[*k].distance(p) <= near).min_by(|a, b| c[*a].distance(p).total_cmp(&c[*b].distance(p)));
    if let Some(k) = corner {
        return Some(Grab::Corner(k));
    }
    // (left, top, right, bottom; not where a small clip is all handles)
    let mid = [(3, 0), (0, 1), (1, 2), (2, 3)].map(|(a, b)| c[a] + (c[b] - c[a]) * 0.5);
    (0..4).filter(|k| if k % 2 == 0 { r.height() > 4.0 * near } else { r.width() > 4.0 * near }).find(|k| mid[*k].distance(p) <= near).map(Grab::Side)
}

/// Selecting and dragging clips in the picture `pic`.
fn hands(d: &mut DawState, ui: &mut Ui, pic: Rect, resp: &egui::Response) {
    let Some(sc) = d.video.scene.and_then(|s| d.project.video.scene(s)) else { return };
    let near = if touch::used(ui.ctx()) { 20.0 } else { 9.0 };
    let all = clips(sc, pic);
    let now = d.video.layer;
    let area = area_of(sc, now, pic);
    let sel = d.video.cell.and_then(|i| all.iter().find(|c| (c.0, c.1) == (now, i)).copied());
    let (cols, rows) = grid(d).map_or((1, 1), |g| (g.cols.max(1), g.rows.max(1)));
    let cell_at = |p: egui::Pos2, parts: u32| {
        let one = |x: f32, lo: f32, size: f32, n: u32| (((x - lo) / size.max(1.0) * n as f32).floor().clamp(0.0, n as f32 - 1.0)) as u32;
        (one(p.x, area.left(), area.width(), cols * parts), one(p.y, area.top(), area.height(), rows * parts))
    };
    let parts = grid(d).map_or(1, |g| 8 / g.step());
    // what a press takes: clips of the layer being worked on, never those of another
    let over = |c: &&(Option<usize>, usize, Rect, f32)| c.0 == now;
    let under = |p: egui::Pos2| all.iter().filter(move |c| inside(c.2, c.3, p));
    let take = |p: egui::Pos2| -> Option<(Option<usize>, usize, Grab)> {
        if let Some(s) = sel {
            if let Some(g) = handle(s.2, s.3, resp.rect, p, near) {
                return Some((s.0, s.1, g));
            }
        }
        let top = under(p).find(over)?;
        // the selected one first where it is all hidden: there is no other way to it
        let hidden = sel.filter(|s| (s.0, s.1) != (top.0, top.1) && inside(s.2, s.3, p) && corners(s.2, s.3).iter().all(|c| inside(top.2.expand(1.0), top.3, *c)));
        let c = hidden.unwrap_or(*top);
        Some((c.0, c.1, Grab::Move))
    };
    let (alt, shift) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
    if resp.is_pointer_button_down_on() || resp.clicked() {
        d.windows.focus = Win::Video;
    }
    let mut pick = None;
    if resp.drag_started_by(egui::PointerButton::Primary) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            let got = take(p).or_else(|| area.contains(p).then(|| cell_at(p, parts)).map(|(c, r)| (now, usize::MAX, Grab::Draw(c, r))));
            if let Some((layer, slot, grab)) = got {
                if slot != usize::MAX {
                    pick = Some(Some((layer, slot)));
                }
                let start = layer.and_then(|i| sc.layers.get(i)).map_or(&sc.grid, |l| &l.grid).clone();
                d.video.drag = Some(Drag { owner: resp.id, grab, slot, start, from: p, last: p, by: egui::Vec2::ZERO });
            }
        }
    } else if resp.clicked() || resp.secondary_clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            // (with Alt those of every layer, one after the other)
            let here: Vec<(Option<usize>, usize)> = under(p).filter(|c| alt || over(c)).map(|c| (c.0, c.1)).collect();
            let at = sel.and_then(|s| here.iter().position(|c| *c == (s.0, s.1)));
            let on_handle = sel.is_some_and(|s| handle(s.2, s.3, resp.rect, p, near).is_some());
            if resp.double_clicked() && !under(p).any(|c| over(&c)) && area.contains(p) {
                if let Some(t) = d.video.paint {
                    let (c, r) = cell_at(p, parts);
                    draw(d, t, (c, r), (c, r));
                }
                return;
            }
            // with Alt, what lies under the selected one (and round again)
            if alt && resp.clicked() {
                pick = Some(here.get(at.map_or(0, |i| (i + 1) % here.len())).copied());
            } else if !(resp.secondary_clicked() && at.is_some()) && !on_handle {
                pick = Some(here.first().copied());
            }
        }
    }
    if let Some(p) = pick {
        d.video.cell = p.map(|x| x.1);
        if let Some((layer, _)) = p {
            d.video.layer = layer;
        }
        if let Some(t) = selected(d).map(|s| s.track) {
            d.video.paint = Some(t);
        }
    }
    menu(d, resp);
    if let Some(t) = widgets::dropped::<TrackDrag>(resp) {
        if let Some(p) = ui.input(|i| i.pointer.latest_pos()).filter(|_| d.project.track(t.0).is_some()) {
            let (c, r) = cell_at(p, 1);
            let b = to_box(Rect::from_min_max(p, p), area);
            put(d, t.0, Some((c, r, [b[0], b[1]])));
        }
    }
    drag(d, ui, pic, resp.id, alt, shift, |p| cell_at(p, parts));
    // what the pointer would do
    if d.video.drag.is_none() {
        if let Some(p) = resp.hover_pos() {
            let g = take(p).map(|t| t.2);
            ui.ctx().set_cursor_icon(match g {
                Some(g) => cursor(g, sel.map_or(0.0, |s| s.3)),
                None if area.contains(p) => CursorIcon::Crosshair,
                None => CursorIcon::Default,
            });
        }
    }
}

fn cursor(g: Grab, turn: f32) -> CursorIcon {
    match g {
        Grab::Move => CursorIcon::Move,
        Grab::Turn => CursorIcon::Grab,
        Grab::Draw(..) => CursorIcon::Crosshair,
        _ => {
            let a = (g.toward().angle().to_degrees() + turn).rem_euclid(180.0);
            [CursorIcon::ResizeHorizontal, CursorIcon::ResizeNwSe, CursorIcon::ResizeVertical, CursorIcon::ResizeNeSw][((a / 45.0).round() as usize) % 4]
        }
    }
}

/// Go on with a drag: the grid is worked out anew from how it was when it began.
fn drag(d: &mut DawState, ui: &mut Ui, pic: Rect, owner: egui::Id, alt: bool, shift: bool, cell_at: impl Fn(egui::Pos2) -> (u32, u32)) {
    if d.video.drag.as_ref().is_none_or(|g| g.owner != owner) {
        return;
    }
    let (Some(mut g), Some(sid)) = (d.video.drag.take(), d.video.scene) else { return };
    let (pos, up, esc) = ui.input_mut(|i| (i.pointer.latest_pos(), !i.pointer.primary_down(), i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)));
    if esc {
        if let Some(now) = grid_mut(d) {
            *now = g.start;
        }
        return;
    }
    let Some(p) = pos else { return };
    g.by += (p - g.last) * if shift { 0.25 } else { 1.0 };
    g.last = p;
    ui.ctx().set_cursor_icon(match g.grab {
        Grab::Turn => CursorIcon::Grabbing,
        other => cursor(other, g.start.slots.get(g.slot).map_or(0.0, |s| s.roam.rotate)),
    });
    if let Grab::Draw(c0, r0) = g.grab {
        if up {
            let (c1, r1) = cell_at(p);
            if let Some(t) = d.video.paint {
                draw(d, t, (c0, r0), (c1, r1));
            }
            return;
        }
    } else {
        let (layer, snap) = (d.video.layer, d.video.snap && !alt);
        let Some(sc) = d.project.video.scene_mut(sid) else { return };
        // (where the others were: one that trades places is not to be caught by itself)
        let area = area_of(sc, layer, pic);
        let mut others: Vec<Rect> = clips(sc, pic).iter().filter(|c| c.0 != layer && c.3 == 0.0).map(|c| c.2).collect();
        others.extend(g.start.slots.iter().enumerate().filter(|(i, s)| *i != g.slot && s.roam.rotate == 0.0).map(|(_, s)| shown(&g.start, s, area)));
        let (new, guides) = apply(&g, p, shift, &Stage { pic, area, snap, others: &others });
        if let Some(now) = sc.grid_mut(layer) {
            *now = new;
        }
        if up {
            return;
        }
        let line = Stroke::new(lw(1.0), pal::accent());
        let top = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, owner));
        if let Some(x) = guides[0] {
            top.line_segment([pos2(x, pic.top()), pos2(x, pic.bottom())], line);
        }
        if let Some(y) = guides[1] {
            top.line_segment([pos2(pic.left(), y), pos2(pic.right(), y)], line);
        }
    }
    d.video.drag = Some(g);
}

/// Right-click on a clip (which selects it first).
fn menu(d: &mut DawState, resp: &egui::Response) {
    let Some(i) = d.video.cell else { return };
    let Some((n, s)) = grid(d).and_then(|g| Some((g.slots.len(), *g.slots.get(i)?))) else { return };
    let (name, _) = named(d, s.track);
    resp.context_menu(|ui| {
        ui.label(dim(name));
        let mut to = None;
        for (label, at, can) in [("To the front", n - 1, i + 1 < n), ("Forward", i + 1, i + 1 < n), ("Backward", i.wrapping_sub(1), i > 0), ("To the back", 0, i > 0)] {
            if ui.add_enabled(can, egui::Button::new(label)).clicked() {
                to = Some(at);
            }
        }
        ui.separator();
        if let Some(at) = to {
            if let Some(g) = grid_mut(d) {
                widgets::move_item(&mut g.slots, i, at);
            }
            d.video.cell = Some(at);
        }
        if ui.button("Fill the frame").hint("Over the whole layer").clicked() {
            fill(d);
        }
        if ui.add_enabled(off_grid(&s), egui::Button::new("Back to its cell")).clicked() {
            back(d);
        }
        if ui.button("Duplicate").hint("The same clip once more, beside it").clicked() {
            twice(d);
        }
        ui.separator();
        if ui.button(crate::ui::shortcuts::with_key("Take out", crate::ui::shortcuts::Cmd::Delete)).clicked() {
            remove(d);
        }
    });
}

fn off_grid(s: &Slot) -> bool {
    s.free.is_some() || (s.roam.x, s.roam.y, s.roam.scale, s.roam.rotate) != (0.0, 0.0, 1.0, 0.0)
}

fn back(d: &mut DawState) {
    if let Some(s) = selected(d) {
        s.set_cells(s.eighths.unwrap_or([s.col, s.row, s.w, s.h].map(|v| v * 8)));
        s.roam.rotate = 0.0;
    }
}

fn fill(d: &mut DawState) {
    let Some(size) = grid(d).map(|g| [0, 0, g.cols * 8, g.rows * 8]) else { return };
    if let Some(s) = selected(d) {
        s.set_cells(size);
        s.roam.rotate = 0.0;
    }
}

fn twice(d: &mut DawState) {
    let Some(mut s) = selected(d).map(|s| *s) else { return };
    let Some(g) = grid_mut(d) else { return };
    let b = g.around(&s, to_box(shown(g, &s, UNIT), UNIT));
    let (x, y) = (0.5 / g.cols.max(2) as f32, 0.5 / g.rows.max(2) as f32);
    s.set_free([b[0] + x, b[1] + y, b[2] + x, b[3] + y]);
    g.slots.push(s);
    d.video.cell = Some(g.slots.len() - 1);
}

/// A layer's area when only shares of it matter.
const UNIT: Rect = Rect { min: egui::Pos2::ZERO, max: egui::Pos2 { x: 1.0, y: 1.0 } };

/// What lies over the picture: the grid, the clips' outlines and names, the selected one's handles.
fn marks(d: &DawState, ui: &Ui, pic: Rect, all: Rect, owner: egui::Id, page: bool) {
    let Some(sc) = d.video.scene.and_then(|s| d.project.video.scene(s)) else { return };
    let now = d.video.layer;
    let Some(g) = grid(d) else { return };
    let area = area_of(sc, now, pic);
    let p = ui.painter_at(all);
    let drag = d.video.drag.as_ref().filter(|g| g.owner == owner);
    if page || drag.is_some() {
        let line = Stroke::new(lw(1.0), pal::stage_grid().gamma_multiply(0.7));
        // (the parts of cells fainter, and only where they don't run together)
        let parts = 8 / g.step();
        let each = |n: u32, size: f32| {
            let all = n * parts;
            (1..all).filter(move |k| k % parts == 0 || size / all as f32 > 5.0).map(move |k| (size * k as f32 / all as f32, if k % parts == 0 { line } else { Stroke::new(line.width, line.color.gamma_multiply(0.45)) }))
        };
        for (x, line) in each(g.cols, area.width()) {
            p.line_segment([pos2(area.left() + x, area.top()), pos2(area.left() + x, area.bottom())], line);
        }
        for (y, line) in each(g.rows, area.height()) {
            p.line_segment([pos2(area.left(), area.top() + y), pos2(area.right(), area.top() + y)], line);
        }
        if now.is_some() {
            p.rect_stroke(area, 0.0, Stroke::new(lw(1.0), pal::accent().gamma_multiply(0.6)), StrokeKind::Inside);
        }
    }
    let dark = Color32::from_black_alpha(170);
    for (layer, i, r, turn) in clips(sc, pic).into_iter().rev() {
        let mine = layer == now;
        let s = layer.map_or(&sc.grid, |l| &sc.layers[l].grid).slots[i];
        let (name, col) = named(d, s.track);
        let c = corners(r, turn);
        if page || (mine && d.video.cell == Some(i)) {
            p.add(egui::Shape::closed_line(c.to_vec(), Stroke::new(lw(1.0), col.gamma_multiply(if mine { 0.8 } else { 0.3 }))));
        }
        if page && mine {
            // the name in the corner, as far as it fits
            let text = ui.fonts_mut(|f| f.layout_no_wrap(format!("{name}{}", tag(&s)), fid(10.0), Color32::WHITE));
            let at = Rect::from_min_size(c[0] + vec2(3.0, 3.0), text.size() + vec2(6.0, 2.0));
            if turn == 0.0 && at.height() < r.height() {
                let clip = p.with_clip_rect(r.intersect(p.clip_rect()));
                clip.rect_filled(at, cr(2.0), dark);
                clip.galley(at.min + vec2(3.0, 1.0), text, Color32::WHITE);
            }
        }
    }
    if let (Some(Grab::Draw(c0, r0)), Some(to)) = (drag.map(|g| g.grab), drag.map(|g| g.last)) {
        let parts = vec2(g.cols as f32, g.rows as f32) * (8 / g.step()) as f32;
        let cell = area.size() / parts;
        let at = ((to - area.min) / cell).floor().clamp(egui::Vec2::ZERO, parts - vec2(1.0, 1.0));
        let (a, b) = (vec2(c0 as f32, r0 as f32).min(at), vec2(c0 as f32, r0 as f32).max(at) + vec2(1.0, 1.0));
        let r = Rect::from_min_max(area.min + a * cell, area.min + b * cell);
        p.rect(r, cr(2.0), pal::accent().gamma_multiply(0.15), Stroke::new(lw(2.0), pal::accent()), StrokeKind::Inside);
        if let Some(t) = d.video.paint {
            p.text(r.center(), Align2::CENTER_CENTER, named(d, t).0, fid(11.0), Color32::WHITE);
        }
        return;
    }
    // the selected one, over everything
    let Some(s) = d.video.cell.and_then(|i| g.slots.get(i)) else { return };
    let (r, turn) = (shown(g, s, area), s.roam.rotate);
    let c = corners(r, turn);
    p.add(egui::Shape::closed_line(c.to_vec(), Stroke::new(lw(3.5), dark)));
    p.add(egui::Shape::closed_line(c.to_vec(), Stroke::new(lw(1.5), pal::accent())));
    let knob = |at: egui::Pos2| {
        p.rect(Rect::from_center_size(at, vec2(8.0, 8.0)), 0.0, pal::accent(), Stroke::new(lw(1.0), Color32::BLACK), StrokeKind::Outside);
    };
    c.iter().for_each(|k| knob(*k));
    for (k, (a, b)) in [(3, 0), (0, 1), (1, 2), (2, 3)].into_iter().enumerate() {
        if (if k % 2 == 0 { r.height() } else { r.width() }) > 36.0 {
            let (m, along) = (c[a] + (c[b] - c[a]) * 0.5, (c[b] - c[a]).normalized() * 7.0);
            p.line_segment([m - along, m + along], Stroke::new(lw(5.0), dark));
            p.line_segment([m - along, m + along], Stroke::new(lw(3.0), pal::accent()));
        }
    }
    let [top, end] = grip(r, turn, all);
    p.line_segment([top, end], Stroke::new(lw(1.5), pal::accent()));
    p.circle(end, 5.0, pal::bg_deep(), Stroke::new(lw(2.0), pal::accent()));
}

// ---------------------------------------------------------------- the selected clip

/// A share as a percentage.
fn percent(ui: &mut Ui, v: &mut f32, lo: f32, hi: f32, tip: &str) -> bool {
    percent_named(ui, v, lo, hi, "", tip)
}

fn percent_named(ui: &mut Ui, v: &mut f32, lo: f32, hi: f32, name: &str, tip: &str) -> bool {
    let mut x = *v * 100.0;
    let r = ui.add(egui::DragValue::new(&mut x).range(lo * 100.0..=hi * 100.0).speed(0.5).prefix(name).suffix("%").max_decimals(1)).hint(tip);
    if r.changed() {
        *v = x / 100.0;
    }
    r.changed()
}

/// Everything about the selected clip: where it is, then what it shows and how.
fn clip_rows(d: &mut DawState, ui: &mut Ui, sid: u64) {
    ui.add_space(3.0);
    let Some(s) = selected(d).map(|s| *s) else {
        ui.label(dim("Click a clip to select it. Drag over empty cells to put a new one there. Hold Alt to place freely, Shift to move slowly, Escape to cancel."));
        return;
    };
    let (name, col) = named(d, s.track);
    let (Some(sc), Some(g)) = (d.project.video.scene(sid), grid(d)) else { return };
    // in shares of the whole frame, whatever its layer covers
    let area = area_of(sc, d.video.layer, UNIT);
    let r = shown(g, &s, area);
    let gap = g.gap;
    let (mut at, mut size) = (r.min, r.size());
    let (mut to_cell, mut whole, mut out) = (false, false, false);
    let mut moved = false;
    let mut n = s;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(name).small().strong().color(col));
        moved |= percent_named(ui, &mut at.x, -4.0, 4.0, "X ", "Its left edge, from the left of the frame");
        moved |= percent_named(ui, &mut at.y, -4.0, 4.0, "Y ", "Its top edge, from the top of the frame");
        moved |= percent_named(ui, &mut size.x, 0.01, 4.0, "W ", "Width, of the frame's");
        moved |= percent_named(ui, &mut size.y, 0.01, 4.0, "H ", "Height, of the frame's");
        ui.add(egui::DragValue::new(&mut n.roam.rotate).range(-360.0..=360.0).speed(0.5).prefix("Turn ").suffix("°").max_decimals(1)).hint("Turn the clip");
        percent_named(ui, &mut n.opacity, 0.0, 1.0, "Opacity ", "How solid it is");
        let mut own = n.gap.is_some();
        if ui.checkbox(&mut own, "own gap").hint("A gap for this clip alone, instead of the grid's").changed() {
            n.gap = own.then_some(if gap.is_finite() { gap.clamp(0.0, 0.5) } else { 0.0 });
        }
        if let Some(g) = n.gap.as_mut() {
            percent(ui, g, 0.0, 0.5, "The share of its width and height left empty");
        }
        to_cell = ui.add_enabled(off_grid(&s), egui::Button::new("Back to cell").small()).hint("Back into its cell of the grid, not turned").clicked();
        whole = ui.small_button("Fill frame").hint("Over the whole layer").clicked();
        out = ui.small_button("Take out").hint("Take it out of the picture").clicked();
    });
    ui.horizontal_wrapped(|ui| {
        let all = voices(s.voice);
        ui.push_id("voice", |ui| {
            ui.scope(|ui| {
                ui.spacing_mut().combo_width = 80.0;
                enum_combo(ui, "voice", &mut n.voice, &all, voice_name);
            })
            .response
            .hint("Every note of the track, or only the k-th of overlapping notes (1 = the lowest of a chord)");
        });
        ui.add(egui::DragValue::new(&mut n.delay).range(0.0..=16.0).speed(0.05).prefix("trail ").suffix(" b")).hint("Show the track this many beats late: an echo of it");
        ui.separator();
        ui.label(dim("picture inside")).hint("Moves the picture in its box; the box stays put");
        ui.add(egui::DragValue::new(&mut n.lens.zoom).range(0.1..=8.0).speed(0.01).prefix("zoom ").suffix("×").max_decimals(2)).hint("Zoom into the picture");
        percent_named(ui, &mut n.lens.x, -2.0, 2.0, "x ", "Move the picture left / right (in widths of the clip)");
        percent_named(ui, &mut n.lens.y, -2.0, 2.0, "y ", "Move the picture up / down (in heights of the clip)");
        ui.add(egui::DragValue::new(&mut n.lens.rotate).range(-360.0..=360.0).speed(0.5).prefix("turn ").suffix("°").max_decimals(0)).hint("Turn the picture");
        ui.toggle_value(&mut n.lens.flip_h, RichText::new("Flip H").small()).hint("Mirror left / right (on top of the track's flips)");
        ui.toggle_value(&mut n.lens.flip_v, RichText::new("Flip V").small()).hint("Mirror up / down");
        ui.separator();
        ui.label(dim("crop"));
        for (k, tip) in ["Cut from the left of the source", "Cut from the top", "Cut from the right", "Cut from the bottom"].iter().enumerate() {
            percent(ui, &mut n.roam.crop[k], 0.0, 0.95, tip);
        }
        ui.separator();
        ui.label(dim("drift"));
        percent(ui, &mut n.roam.drift, 0.0, 1.0, "Wander around its place, this far (of its size)");
        ui.add_enabled(n.roam.drift > 0.0, egui::DragValue::new(&mut n.roam.drift_beats).range(0.25..=64.0).speed(0.1).prefix("every ").suffix(" b").max_decimals(2)).hint("One round of the drift, in beats");
        if (n.lens, n.roam.crop, n.roam.drift) != (Lens::default(), [0.0; 4], 0.0) && ui.small_button("Reset").hint("The picture as it was, without crop and drift").clicked() {
            n.lens = Lens::default();
            (n.roam.crop, n.roam.drift) = ([0.0; 4], 0.0);
        }
    });
    if moved {
        let b = to_box(Rect::from_min_size(at, size), area);
        n.set_free(grid(d).map_or(b, |g| g.around(&n, b)));
    }
    if let Some(x) = selected(d).filter(|x| **x != n) {
        *x = n;
    }
    match (to_cell, whole, out) {
        (true, ..) => back(d),
        (_, true, _) => fill(d),
        (_, _, true) => remove(d),
        _ => {}
    }
}

/// The voices to choose from, with the one there is now. (That one comes out of the file, and can
/// be any number.)
fn voices(now: u32) -> Vec<u32> {
    (0..=8).chain((now > 8).then_some(now)).collect()
}

fn voice_name(v: u32) -> &'static str {
    ["All notes", "Voice 1", "Voice 2", "Voice 3", "Voice 4", "Voice 5", "Voice 6", "Voice 7", "Voice 8"].get(v as usize).copied().unwrap_or("Another voice")
}

#[derive(Clone, Copy)]
enum MenuCmd {
    Copy,
    Paste,
    Delete,
}

/// "Paste" and its choices for the copied scene / sub-scene.
fn paste_button(d: &mut DawState, ui: &mut Ui) {
    use crate::daw::{SceneItem, ScenePaste};
    let what = match d.video.clipboard.as_ref().map(|c| &c.item) {
        Some(SceneItem::Scene(s)) => format!("scene {}", s.name),
        Some(SceneItem::Layer(l)) => l.name.clone(),
        None => String::new(),
    };
    let is_scene = matches!(d.video.clipboard.as_ref().map(|c| &c.item), Some(SceneItem::Scene(_)));
    let has_sel = d.video.scene.and_then(|s| d.project.video.scene(s)).is_some();
    let target = match (d.video.layer, d.video.scene.and_then(|s| d.project.video.scene(s))) {
        (Some(i), Some(sc)) => sc.layers.get(i).map(|l| l.name.clone()).unwrap_or_default(),
        (None, Some(sc)) => sc.name.clone(),
        _ => String::new(),
    };
    let r = ui.add_enabled(!what.is_empty(), egui::Button::new(RichText::new("Paste").small()));
    let r = if what.is_empty() { r.on_disabled_hover_text("Copy a scene or a layer first") } else { r.hint(format!("Paste the copied {what}")) };
    egui::Popup::menu(&r).show(|ui| {
        let mut how = None;
        if ui.button("As a new scene").clicked() {
            how = Some(ScenePaste::NewScene);
        }
        let as_layers = if is_scene { "As layers of this scene" } else { "As a layer of this scene" };
        if ui.add_enabled(has_sel, egui::Button::new(as_layers)).hint("On top of the selected scene's layers").clicked() {
            how = Some(ScenePaste::Layers);
        }
        if ui.add_enabled(has_sel, egui::Button::new(format!("Over {target}"))).hint("Replace the selected scene's layout (it keeps its name and cues), or the selected layer's cells (it keeps its place)").clicked() {
            how = Some(ScenePaste::Replace);
        }
        if let Some(h) = how {
            d.paste_scene(h);
            ui.close();
        }
    });
}

/// Voices the track's notes need (the most notes sounding at once).
fn voice_count(p: &crate::daw::project::Project, track: u64) -> u32 {
    let mut snap = crate::video::snap::VideoSnap::build(p);
    snap.layers.retain(|l| l.track == track);
    snap.layers.first().map(|l| l.voices.len() as u32).unwrap_or(1).max(1)
}

fn spread_voices(g: &mut Grid, track: u64, n: u32) {
    let mut v = 1;
    'cells: for row in 0..g.rows {
        for col in 0..g.cols {
            if v > n {
                break 'cells;
            }
            if g.slot_at(col, row).is_none() {
                let mut s = Slot::new(track, col, row, 1, 1);
                s.voice = v;
                g.slots.push(s);
                v += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput};

    struct Page {
        ctx: egui::Context,
        d: DawState,
        t: f64,
        pic: Rect,
        texts: Vec<(String, Pos2)>,
        /// The whole page instead of the picture alone.
        whole: Option<egui::Vec2>,
    }

    impl Page {
        /// A scene of 4 x 2 cells, with nothing in it.
        fn new() -> Self {
            let mut d = DawState::new();
            let id = d.project.video.new_id();
            d.project.video.scenes.push(Scene { id, name: "S".into(), grid: Grid { cols: 4, rows: 2, gap: 0.0, gap_each: true, sub: 1, slots: vec![] }, bg: [0; 3], layers: vec![] });
            d.video.scene = Some(id);
            d.video.page = 1;
            let mut p = Self { ctx: egui::Context::default(), d, t: 0.0, pic: Rect::NOTHING, texts: vec![], whole: None };
            p.frame(vec![]);
            p
        }
        fn track(&self, i: usize) -> u64 {
            self.d.project.tracks[i].id
        }
        fn frame(&mut self, events: Vec<Event>) {
            self.t += 1.0 / 60.0;
            let size = self.whole.unwrap_or(vec2(600.0, 400.0));
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), time: Some(self.t), events, ..Default::default() };
            let (d, whole) = (&mut self.d, self.whole);
            let mut pic = self.pic;
            let out = self.ctx.run_ui(input, |ui| match whole {
                Some(s) => view(d, ui, s.y, None),
                None => pic = canvas(d, ui, d.video.scene.unwrap(), vec2(420.0, 236.25), None),
            });
            self.pic = pic;
            self.texts = out.shapes.iter().filter_map(|cs| if let egui::Shape::Text(t) = &cs.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect().center())) } else { None }).collect();
        }
        /// The middle of a cell.
        fn cell(&self, c: f32, r: f32) -> Pos2 {
            self.pic.min + vec2((c + 0.5) * self.pic.width() / 4.0, (r + 0.5) * self.pic.height() / 2.0)
        }
        fn press(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
            self.frame(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
        }
        fn go(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![Event::PointerMoved(from)]);
            self.press(from, PointerButton::Primary, true);
            for i in 1..=6 {
                self.frame(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 6.0))]);
            }
        }
        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.go(from, to);
            self.press(to, PointerButton::Primary, false);
            self.frame(vec![]);
        }
        fn click(&mut self, at: Pos2, button: PointerButton) {
            // (far enough apart not to be a double click)
            self.t += 1.0;
            self.frame(vec![Event::PointerMoved(at)]);
            self.press(at, button, true);
            self.press(at, button, false);
            self.frame(vec![]);
        }
        fn hold(&mut self, modifiers: Modifiers) {
            self.frame(vec![Event::ModifiersChanged(modifiers)]);
        }
        fn slots(&self) -> Vec<Slot> {
            self.d.project.video.scenes[0].grid.slots.clone()
        }
        fn press_text(&mut self, t: &str) {
            let at = self.texts.iter().find(|x| x.0 == t).unwrap_or_else(|| panic!("no {t} in {:?}", self.texts)).1;
            self.click(at, PointerButton::Primary);
        }
    }

    /// Over empty cells a drag puts the picked track there; what is there is moved, trades places,
    /// goes free with Alt and comes back with Escape.
    #[test]
    fn clips_are_drawn_and_moved() {
        let mut p = Page::new();
        let (a, b) = (p.track(0), p.track(1));
        p.d.video.paint = Some(a);
        p.drag(p.cell(0.0, 0.0), p.cell(1.0, 1.0));
        assert_eq!(p.slots(), vec![Slot::new(a, 0, 0, 2, 2)]);
        assert_eq!(p.d.video.cell, Some(0), "what was just drawn is selected");
        // a click on nothing lets go of it, a double click puts one cell there
        p.click(p.cell(3.0, 1.0), PointerButton::Primary);
        assert_eq!((p.d.video.cell, p.slots().len()), (None, 1));
        p.d.video.paint = Some(b);
        let at = p.cell(3.0, 1.0);
        for _ in 0..2 {
            p.press(at, PointerButton::Primary, true);
            p.press(at, PointerButton::Primary, false);
        }
        assert_eq!(p.slots()[1], Slot::new(b, 3, 1, 1, 1));
        // with cells in halves, a drag draws halves
        p.d.project.video.scenes[0].grid.sub = 2;
        p.drag(p.cell(1.75, 0.25), p.cell(1.75, 0.75));
        assert_eq!(p.slots()[2].cells(), Some([16, 4, 4, 8]));
        remove(&mut p.d);
        p.d.project.video.scenes[0].grid.sub = 1;
        // moved by a cell, nearly
        p.drag(p.cell(3.0, 1.0), p.cell(3.0, 0.0) + vec2(6.0, -5.0));
        assert_eq!(p.slots()[1], Slot::new(b, 3, 0, 1, 1));
        assert_eq!(p.d.video.paint, Some(b));
        // free with Alt, where the pointer has it
        p.hold(Modifiers::ALT);
        p.drag(p.cell(3.0, 0.0), p.cell(3.0, 0.0) + vec2(-20.0, 31.0));
        p.hold(Modifiers::NONE);
        let free = p.slots()[1].free.expect("off the grid");
        assert!((free[0] - (0.75 - 20.0 / p.pic.width())).abs() < 1e-3 && (free[1] - 31.0 / p.pic.height()).abs() < 1e-3, "{free:?}");
        // Escape: as it was before the drag
        let was = p.slots();
        p.go(p.cell(0.3, 0.3), p.cell(2.0, 1.0));
        assert_ne!(p.slots(), was);
        p.frame(vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        p.frame(vec![Event::PointerMoved(p.cell(1.0, 1.0))]);
        p.press(p.cell(1.0, 1.0), PointerButton::Primary, false);
        assert_eq!(p.slots(), was);
        // right-click selects, and Delete is for what is selected
        p.d.show(Win::Video);
        p.click(p.cell(0.3, 1.3), PointerButton::Secondary);
        assert!(p.d.video.cell == Some(0) && has_keys(&p.d));
        remove(&mut p.d);
        assert_eq!(p.slots().len(), 1);
        assert!(!has_keys(&p.d));
    }

    #[test]
    fn two_trade_places_and_handles_size_and_turn() {
        let mut p = Page::new();
        let (a, b) = (p.track(0), p.track(1));
        p.d.project.video.scenes[0].grid.slots = vec![Slot::new(a, 0, 0, 1, 1), Slot::new(b, 2, 1, 1, 1)];
        p.drag(p.cell(0.0, 0.0), p.cell(2.0, 1.0));
        assert_eq!(p.slots(), vec![Slot::new(a, 2, 1, 1, 1), Slot::new(b, 0, 0, 1, 1)]);
        // its lower left corner, a cell to the left
        p.drag(p.cell(1.5, 1.5) , p.cell(0.5, 1.5));
        assert_eq!(p.slots()[0].cells(), Some([8, 8, 16, 8]));
        // the grip, a quarter round
        let (w, h) = (p.pic.width() / 4.0, p.pic.height() / 2.0);
        let mid = p.pic.min + vec2(2.0 * w, 1.5 * h);
        p.drag(mid - vec2(0.0, h * 0.5 + STEM), mid + vec2(h * 0.5 + STEM, 0.0));
        assert!((p.slots()[0].roam.rotate - 90.0).abs() < 0.01, "{:?}", p.slots()[0]);
        back(&mut p.d);
        assert_eq!(p.slots()[0], Slot::new(a, 1, 1, 2, 1));
        // one over the other: clicks take the upper one, with Alt the one under it
        p.d.project.video.scenes[0].grid.slots[1].set_free([0.3, 0.6, 0.45, 0.9]);
        let at = p.pic.min + vec2(0.37 * p.pic.width(), 0.75 * p.pic.height());
        p.click(at, PointerButton::Primary);
        assert_eq!(p.d.video.cell, Some(1));
        p.hold(Modifiers::ALT);
        p.click(at, PointerButton::Primary);
        assert_eq!(p.d.video.cell, Some(0));
        p.click(at, PointerButton::Primary);
        assert_eq!(p.d.video.cell, Some(1));
    }

    /// With a sub-scene selected a drag draws in that layer, inside its area; what shows over the
    /// edited layer is taken from wherever it is.
    #[test]
    fn layers_are_worked_on_apart() {
        let mut p = Page::new();
        let a = p.track(0);
        let sc = &mut p.d.project.video.scenes[0];
        sc.grid = Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(a, 0, 0, 1, 1)] };
        let id = sc.id + 1;
        let li = sc.add_layer(id, 2, 2);
        sc.layers[li].area = [0.5, 0.0, 1.0, 1.0];
        (p.d.video.layer, p.d.video.paint) = (Some(li), Some(a));
        let at = p.pic.min + p.pic.size() * vec2(0.9, 0.9);
        p.drag(at, at + vec2(8.0, 4.0));
        assert_eq!(p.d.project.video.scenes[0].layers[0].grid.slots, vec![Slot::new(a, 1, 1, 1, 1)]);
        // outside the layer nothing is drawn, and a click stays in the layer: only Alt leaves it
        let out = p.pic.min + p.pic.size() * vec2(0.2, 0.5);
        p.drag(out, out + vec2(20.0, 20.0));
        assert_eq!(p.d.project.video.scenes[0].layers[0].grid.slots.len(), 1);
        p.click(out, PointerButton::Primary);
        assert_eq!((p.d.video.layer, p.d.video.cell), (Some(0), None));
        p.d.video.layer = None;
        p.click(at, PointerButton::Primary);
        assert_eq!((p.d.video.layer, p.d.video.cell), (None, Some(0)), "the layer over it is left alone");
        p.d.video.layer = Some(0);
        p.d.video.cell = None;
        p.drag(at, at - vec2(0.0, 0.5 * p.pic.height()));
        assert_eq!((p.d.video.layer, p.d.video.cell), (Some(0), Some(0)));
        assert_eq!(p.d.project.video.scenes[0].layers[0].grid.slots, vec![Slot::new(a, 1, 0, 1, 1)]);
        assert_eq!(p.slots(), vec![Slot::new(a, 0, 0, 1, 1)]);
    }

    /// The whole page at several sizes: its list adds, takes out and selects, its numbers show.
    #[test]
    fn the_page_by_clicks() {
        for size in [vec2(900.0, 500.0), vec2(1500.0, 800.0), vec2(400.0, 900.0)] {
            let mut p = Page::new();
            let a = p.track(0);
            p.d.project.tracks[0].instruments[0].video = Some("a.mp4".into());
            p.d.project.tracks[0].name = "Arrow".into();
            p.whole = Some(size);
            p.frame(vec![]);
            p.frame(vec![]);
            assert!(p.texts.iter().any(|t| t.0 == "Not in the picture"));
            p.press_text("+");
            assert_eq!(p.slots(), vec![Slot::new(a, 0, 0, 1, 1)]);
            p.frame(vec![]);
            assert!(!p.texts.iter().any(|t| t.0 == "Not in the picture"));
            p.press_text("Fill frame");
            assert_eq!(p.slots()[0].cells(), Some([0, 0, 32, 16]));
            p.press_text("2×");
            assert_eq!(p.d.project.video.scenes[0].grid.sub, 2);
            p.press_text("–");
            assert!(p.slots().is_empty() && p.d.video.cell.is_none());
            assert!(p.texts.iter().all(|t| t.1.x < size.x), "{size}: past the edge: {:?}", p.texts.iter().filter(|t| t.1.x >= size.x).collect::<Vec<_>>());
        }
    }

    /// Dragging a scene in its row moves it; cues keep pointing at the same scene.
    #[test]
    fn wild_voices_make_no_long_list() {
        assert_eq!(voices(3).len(), 9);
        assert_eq!(voices(u32::MAX), [0, 1, 2, 3, 4, 5, 6, 7, 8, u32::MAX]);
    }

    #[test]
    fn scenes_drag_to_reorder() {
        let mut p = Page::new();
        p.d.project.video.scenes.clear();
        for n in ["A", "B", "C"] {
            let id = p.d.project.video.new_id();
            p.d.project.video.scenes.push(Scene::auto(id, n, &[]));
        }
        p.whole = Some(vec2(900.0, 500.0));
        p.frame(vec![]);
        p.frame(vec![]);
        let at = |p: &Page, n: &str| p.texts.iter().rfind(|t| t.0 == n).unwrap().1;
        let (from, to) = (at(&p, "A"), at(&p, "C") + vec2(20.0, 0.0));
        // (the name field shows an A as well: the tab is the lower one)
        let from = pos2(from.x, to.y);
        p.drag(from, to);
        let names: Vec<&str> = p.d.project.video.scenes.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["B", "C", "A"]);
    }

    /// A track that rests gives the picture of its next note, but only while the song does.
    /// The layer being worked on is drawn last, over a veil; nothing of the scene itself changes.
    #[test]
    fn other_layers_are_darkened() {
        let mut sc = Scene::auto(1, "S", &[7]);
        assert_eq!(focused(&sc, None), sc, "nothing else there");
        sc.add_layer(2, 2, 2);
        sc.add_layer(3, 2, 2);
        assert_eq!(focused(&sc, Some(0)), sc, "an empty layer darkens nothing");
        sc.layers[0].grid.place(8, 0, 0, 0, 0);
        sc.layers[1].grid.place(9, 0, 0, 0, 0);
        let order = |l| focused(&sc, l).cells(10.0, 10.0).iter().map(|c| c.slot.map(|s| s.track)).collect::<Vec<_>>();
        assert_eq!(order(None), [Some(8), Some(9), None, Some(7)]);
        assert_eq!(order(Some(0)), [Some(7), Some(9), None, Some(8)]);
        assert_eq!(order(Some(1)), [Some(7), Some(8), None, Some(9)]);
        let at = |sc: &Scene, t| sc.cells(10.0, 10.0).into_iter().find(|c| c.slot.is_some_and(|s| s.track == t)).unwrap().rect;
        assert!([7, 8, 9].iter().all(|t| at(&focused(&sc, None), *t) == at(&sc, *t)));
        assert_eq!(focused(&sc, Some(9)), sc);
    }

    #[test]
    fn resting_clips_show_a_still() {
        let d = DawState::new();
        let t = d.project.tracks[0].id;
        let mut snap = VideoSnap::build(&d.project);
        let e = crate::video::snap::Event { start: 4.0, end: 5.0, index: 3, steps: [0, 0], key: 60, vel: 100, source: 0, src_start: 1.5, rate: 1.0, src_lo: 0.0, src_hi: 9.0, flip: (true, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Default::default() };
        snap.layers = vec![crate::video::snap::Layer { track: t, fit: Fit::Cover, end: NoteEnd::Hide, fx: vec![], sources: vec!["a.mp4".into()], events: Arc::new(vec![e]), voices: Arc::new(vec![vec![0]]), hold_gap: 0.0 }];
        let sc = Scene::auto(1, "S", &[t]);
        let shows = |t0: f64, resting| scene_snap(&snap, &sc, t0, resting).layer(t).unwrap().active(t0).map(|(e, at)| (e.src_time(at), e.flip));
        assert_eq!(shows(0.0, true), Some((1.5, (false, false))));
        assert_eq!(shows(0.0, false), None);
        assert_eq!(shows(4.5, true), Some((2.0, (true, false))), "a note that sounds is left alone");
    }
}
