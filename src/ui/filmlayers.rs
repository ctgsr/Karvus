//! What a film clip is cut by and made of: masks (drawn in the picture), another track as a
//! matte, groups of clips, and text whose letters move.

use super::film::{key_beat, key_nav, KeyClick};
use super::fxpanel::note;
use super::theme::*;
use super::{icons, icons::Icon, HintExt};
use crate::daw::DawState;
use crate::video::film::{FilmClip, FilmKind, MaskFrom, Matte, Op, Patch};
use crate::video::mask::{flatten, MaskMode, PathMask, Pt};
use crate::video::model::Ease;
use crate::video::motion::KEY_EPS;
use crate::video::track::{How, Use};
use crate::video::textfx::{preset, Order, Part, TextAnim, When, PRESETS};
use eframe::egui::{self, vec2, CursorIcon, Pos2, Rect, RichText, Stroke, StrokeKind, Ui, Vec2};
use serde_json::{json, Value};

#[derive(Default)]
pub struct LayerUi {
    /// The mask being edited in the picture: clip and place.
    pub mask: Option<(u64, usize)>,
    /// Clicks in the picture add points to it.
    pub pen: bool,
    track: TrackUi,
    point: Option<usize>,
    drag: Option<MaskDrag>,
}

#[derive(Default)]
struct TrackUi {
    what: Use,
    how: How,
}

#[derive(Clone, Copy, PartialEq)]
enum Grab {
    Point(usize),
    /// Its handle before or after it; the other one turns along (`both`).
    Handle(usize, bool, bool),
    All,
}

struct MaskDrag {
    what: Grab,
    from: Pos2,
    pts: Vec<Pt>,
}

fn set_mask(clip: u64, mask: usize, set: Value) -> Op {
    Op::SetMask { clip, mask, set, points: None, at: None, key: false }
}

/// The masks of a clip: a list, and the settings of the chosen one.
pub fn masks(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    let at = key_beat(d, c);
    let mut ops = Vec::new();
    ui.horizontal_wrapped(|ui| {
        let mut add = None;
        for (n, shape) in [("Rectangle", "rectangle"), ("Ellipse", "ellipse"), ("Star", "star")] {
            if ui.small_button(n).hint("Add a mask of this shape; then drag it in the picture").clicked() {
                add = Some(MaskFrom::Shape(shape.into()));
            }
        }
        if ui.small_button("Draw").hint("Click points in the picture; drag while clicking for curves. Click the first point to close it, Enter to leave it open").clicked() {
            add = Some(MaskFrom::Own(Box::new(PathMask { name: format!("Mask {}", c.masks.len() + 1), closed: false, ..Default::default() })));
        }
        if let Some(m) = add {
            d.film_ui.layers.pen = matches!(m, MaskFrom::Own(_));
            if d.film_do(&[Op::AddMask { clip: c.id, mask: m }]).is_some() {
                d.film_ui.layers.mask = Some((c.id, c.masks.len()));
                d.film_ui.layers.point = None;
            }
        }
    });
    for (i, m) in c.masks.iter().enumerate() {
        let open = d.film_ui.layers.mask == Some((c.id, i));
        ui.push_id(("mask", i), |ui| {
            egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let mut on = m.enabled;
                    if ui.checkbox(&mut on, "").hint("On").changed() {
                        ops.push(set_mask(c.id, i, json!({ "enabled": on })));
                    }
                    if ui.add(egui::Button::new(if open { "Done" } else { "Edit" }).small().selected(open)).hint("Show its outline in the picture to change it there").clicked() {
                        d.film_ui.layers.mask = (!open).then_some((c.id, i));
                        d.film_ui.layers.pen = false;
                        d.film_ui.layers.point = None;
                    }
                    let mut name = m.name.clone();
                    if ui.add(egui::TextEdit::singleline(&mut name).desired_width(90.0)).changed() {
                        ops.push(set_mask(c.id, i, json!({ "name": name })));
                    }
                    if ui.small_button("×").hint("Remove").clicked() {
                        ops.push(Op::RemoveMask { clip: c.id, mask: i });
                        d.film_ui.layers.mask = None;
                    }
                });
                if !open {
                    return;
                }
                ui.horizontal(|ui| {
                    let mut mode = m.mode;
                    egui::ComboBox::from_id_salt("mask_mode").width(90.0).selected_text(mode.label()).show_ui(ui, |ui| {
                        for x in MaskMode::ALL {
                            if ui.selectable_value(&mut mode, x, x.label()).changed() {
                                ops.push(set_mask(c.id, i, json!({ "mode": x })));
                            }
                        }
                    })
                    .response
                    .hint("How it counts with the masks above it. Path only: hides nothing, for effects that follow a line (Stroke, Scribble…)");
                    for (label, field, v) in [("Invert", "invert", m.invert), ("Closed", "closed", m.closed)] {
                        let mut v = v;
                        if ui.checkbox(&mut v, label).changed() {
                            ops.push(set_mask(c.id, i, json!({ field: v })));
                        }
                    }
                });
                ui.horizontal(|ui| {
                    for (label, field, v, hi) in [("Soft edge", "feather", m.feather, 2.0), ("Opacity", "opacity", m.opacity, 1.0)] {
                        ui.label(label);
                        let mut x = v * 100.0;
                        if ui.add(egui::DragValue::new(&mut x).range(0.0..=hi * 100.0).speed(0.3).suffix(" %").max_decimals(1)).changed() {
                            ops.push(set_mask(c.id, i, json!({ field: x / 100.0 })));
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Shape");
                    let keys: Vec<f64> = m.keys.iter().map(|k| c.start + k.at).collect();
                    match key_nav(ui, &keys, at) {
                        KeyClick::Toggle if keys.iter().any(|k| (k - at).abs() <= KEY_EPS) => {
                            let mut left = m.clone();
                            left.keys.retain(|k| (c.start + k.at - at).abs() > KEY_EPS);
                            ops.push(set_mask(c.id, i, json!({ "keys": left.keys, "points": m.shape(at - c.start) })));
                        }
                        KeyClick::Toggle => ops.push(Op::SetMask { clip: c.id, mask: i, set: Value::Null, points: None, at: Some(at), key: true }),
                        KeyClick::Clear => ops.push(set_mask(c.id, i, json!({ "keys": [], "points": m.shape(at - c.start) }))),
                        KeyClick::Go(b) => d.seek_beat(b.max(0.0)),
                        KeyClick::None => {}
                    }
                    if !d.film_ui.layers.pen && ui.small_button("Go on drawing").hint("Clicks in the picture add points at its end").clicked() {
                        d.film_ui.layers.pen = true;
                    }
                });
                follow(d, ui, c, i, at);
                note(ui, if d.film_ui.layers.pen { "Click in the picture to add points; drag for a curve. The first point closes it; Enter ends." } else { "Drag points in the picture. Click the line for a new point, double-click one to make it round or sharp, right-click takes it away." });
            });
        });
        ui.add_space(2.0);
    }
    if !ops.is_empty() {
        d.film_do(&ops);
    }
}

/// Motion tracking of what is in a mask.
fn follow(d: &mut DawState, ui: &mut Ui, c: &FilmClip, mask: usize, at: f64) {
    if c.media_len.is_none() {
        return;
    }
    if let Some(j) = &d.tracking {
        let (k, mine) = (j.progress(), j.clip == c.id);
        ui.horizontal(|ui| {
            ui.add(egui::ProgressBar::new(k).desired_width(130.0).text(if mine { "Following…" } else { "Busy with another" }));
            if ui.small_button("Stop").clicked() {
                d.stop_tracking();
            }
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    egui::CollapsingHeader::new("Follow what is in it").id_salt("follow").show(ui, |ui| {
        let film = &d.project.video.film;
        let others: Vec<(u64, String)> = film.clips().filter(|x| x.id != c.id && x.kind != FilmKind::Song).map(|x| (x.id, x.name.clone())).collect();
        let mut l = std::mem::take(&mut d.film_ui.layers.track);
        ui.horizontal(|ui| {
            ui.label("Then");
            let named = |id: u64| others.iter().find(|o| o.0 == id).map_or("a clip", |o| o.1.as_str());
            let now = match l.what {
                Use::Mask => "move the mask".to_string(),
                Use::Stabilize => "hold it still".to_string(),
                Use::Follow(id) => format!("move {}", named(id)),
                Use::Pin(id) => format!("pin {}", named(id)),
            };
            egui::ComboBox::from_id_salt("track_use").width(170.0).selected_text(now).show_ui(ui, |ui| {
                ui.selectable_value(&mut l.what, Use::Mask, "move the mask with it");
                ui.selectable_value(&mut l.what, Use::Stabilize, "hold it still (move the picture against it)");
                for (id, n) in &others {
                    ui.selectable_value(&mut l.what, Use::Follow(*id), format!("move {n} with it"));
                }
                for (id, n) in &others {
                    ui.selectable_value(&mut l.what, Use::Pin(*id), format!("pin the corners of {n} to it"));
                }
            });
        });
        ui.horizontal(|ui| {
            ui.label("It can");
            pick(ui, "track_how", &mut l.how, &[(How::Move, "move"), (How::Turn, "move, turn, grow"), (How::Flat, "tilt (flat)"), (How::Face, "is a face"), (How::Eyes, "is a face: its eyes"), (How::Mouth, "is a face: its mouth")], "Less is steadier. Tilt: a flat thing seen from the side, like a screen; pin corners with this. A face is found inside the mask");
        });
        ui.horizontal(|ui| {
            for (n, back, h) in [("< Back to the start", true, "From the playhead back to the clip's start"), ("On to the end >", false, "From the playhead to the clip's end")] {
                if ui.button(n).hint(h).clicked() {
                    if let Err(e) = d.track_motion(c.id, mask, at, back, l.how, l.what) {
                        d.status = Some(format!("{e:#}"));
                    }
                }
            }
        });
        d.film_ui.layers.track = l;
    });
}

/// Another track that cuts the clip out.
pub fn matte(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    let film = &d.project.video.film;
    let own = film.find(c.id).map(|(t, _)| film.tracks[t].id);
    let tracks: Vec<(u64, String)> = film.tracks.iter().filter(|t| Some(t.id) != own).map(|t| (t.id, t.name.clone())).collect();
    let mut m = c.matte;
    ui.horizontal(|ui| {
        ui.label("Cut out by");
        let now = m.map_or("nothing", |m| tracks.iter().find(|t| t.0 == m.track).map_or("(gone)", |t| t.1.as_str()));
        egui::ComboBox::from_id_salt("matte_track").width(120.0).selected_text(now).show_ui(ui, |ui| {
            if ui.selectable_label(m.is_none(), "nothing").clicked() {
                m = None;
            }
            for (id, n) in &tracks {
                if ui.selectable_label(m.is_some_and(|m| m.track == *id), n).clicked() {
                    m = Some(Matte { track: *id, ..m.unwrap_or(Matte { track: 0, luma: false, invert: false, show: false }) });
                }
            }
        })
        .response
        .hint("A track of the film: this clip only shows where that one has something (a text, a shape, a keyed video)");
    });
    if let Some(m) = &mut m {
        ui.horizontal(|ui| {
            ui.checkbox(&mut m.luma, "By brightness").hint("Where it is bright, instead of where it is solid");
            ui.checkbox(&mut m.invert, "Invert");
            ui.checkbox(&mut m.show, "Show it too").hint("The matte's track is normally not seen itself");
        });
    }
    if m != c.matte {
        d.film_do(&[Op::SetMatte { clip: c.id, matte: m }]);
    }
}

/// How the letters of a text move.
pub fn text_moves(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    let mut v = c.animate.clone();
    let song: Vec<(u64, String)> = d.project.tracks.iter().filter(|t| !t.clips.is_empty()).map(|t| (t.id, t.name.clone())).collect();
    ui.menu_button("+ Movement", |ui| {
        for n in PRESETS {
            let a = preset(n, song.first().map(|t| t.0));
            if let Some(a) = a {
                let needs = a.check().is_err();
                if ui.add_enabled(!needs, egui::Button::new(n)).clicked() {
                    v.push(a);
                    ui.close();
                }
            }
        }
    })
    .response
    .hint("Letters, words or lines that come in, go out, keep moving or follow the notes of a track. Several add up; change everything about them below");
    let mut gone = None;
    for (i, a) in v.iter_mut().enumerate() {
        ui.push_id(("anim", i), |ui| {
            egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if one_move(ui, a, &song) {
                    gone = Some(i);
                }
            });
        });
        ui.add_space(2.0);
    }
    if let Some(i) = gone {
        v.remove(i);
    }
    if v != c.animate {
        d.film_do(&[Op::Set { clip: c.id, set: Patch { animate: Some(v), ..Default::default() } }]);
    }
}

fn pick<T: Copy + PartialEq>(ui: &mut Ui, id: &str, v: &mut T, list: &[(T, &str)], hint: &str) {
    let now = list.iter().find(|x| x.0 == *v).map_or("?", |x| x.1);
    egui::ComboBox::from_id_salt(id).width(96.0).selected_text(now).show_ui(ui, |ui| {
        for (x, n) in list {
            ui.selectable_value(v, *x, *n);
        }
    })
    .response
    .hint(hint);
}

fn one_move(ui: &mut Ui, a: &mut TextAnim, song: &[(u64, String)]) -> bool {
    let mut gone = false;
    ui.horizontal(|ui| {
        pick(ui, "part", &mut a.part, &[(Part::Letters, "Letters"), (Part::Words, "Words"), (Part::Lines, "Lines"), (Part::All, "All of it")], "What moves");
        pick(ui, "when", &mut a.when, &[(When::In, "come in"), (When::Out, "go out"), (When::Loop, "keep moving"), (When::Notes, "come per note"), (When::Hits, "jump per note")], "When it moves");
        if ui.small_button("×").hint("Remove").clicked() {
            gone = true;
        }
    });
    if matches!(a.when, When::Notes | When::Hits) {
        a.track = a.track.or(song.first().map(|t| t.0));
        ui.horizontal(|ui| {
            ui.label("Notes of");
            let now = song.iter().find(|t| Some(t.0) == a.track).map_or("(gone)", |t| t.1.as_str());
            egui::ComboBox::from_id_salt("anim_track").width(120.0).selected_text(now).show_ui(ui, |ui| {
                for (id, n) in song {
                    ui.selectable_value(&mut a.track, Some(*id), n);
                }
            });
        });
    }
    egui::Grid::new("move_grid").num_columns(4).spacing([6.0, 4.0]).show(ui, |ui| {
        let beats = |ui: &mut Ui, n: &str, v: &mut f64, hint: &str| {
            ui.label(n);
            ui.add(egui::DragValue::new(v).range(0.0..=256.0).speed(0.01).suffix(" b").max_decimals(3)).hint(hint);
        };
        beats(ui, "Takes", &mut a.beats, "Beats for each part");
        beats(ui, "Apart", &mut a.stagger, "The next part starts this many beats later");
        ui.end_row();
        beats(ui, "Wait", &mut a.delay, "Before the first one");
        ui.label("Order");
        pick(ui, "order", &mut a.order, &[(Order::Forward, "First on"), (Order::Backward, "Last on"), (Order::Middle, "Middle out"), (Order::Random, "Random")], "Which part goes first");
        ui.end_row();
        for (n, v, speed, hint) in [("Across", &mut a.x, 0.02, "How far away, in letter heights"), ("Down", &mut a.y, 0.02, "How far away, in letter heights")] {
            ui.label(n);
            ui.add(egui::DragValue::new(v).range(-100.0..=100.0).speed(speed).max_decimals(2)).hint(hint);
        }
        ui.end_row();
        for (n, v, hi) in [("Size", &mut a.scale, 2000.0), ("Opacity", &mut a.opacity, 100.0)] {
            ui.label(n);
            let mut x = *v * 100.0;
            if ui.add(egui::DragValue::new(&mut x).range(0.0..=hi).speed(0.5).suffix(" %").max_decimals(0)).changed() {
                *v = x / 100.0;
            }
        }
        ui.end_row();
        ui.label("Turn");
        ui.add(egui::DragValue::new(&mut a.turn).range(-3600.0..=3600.0).speed(0.5).suffix("°").max_decimals(1));
        ui.label("Ease");
        let list: Vec<(Ease, &str)> = Ease::ALL.iter().map(|e| (*e, e.label())).collect();
        pick(ui, "ease", &mut a.ease, &list, "How it gets there");
        ui.end_row();
        ui.label("Colour");
        ui.horizontal(|ui| {
            let mut on = a.color.is_some();
            if ui.checkbox(&mut on, "").hint("From / to another colour").changed() {
                a.color = on.then_some([255, 80, 80]);
            }
            if let Some(c) = &mut a.color {
                egui::color_picker::color_edit_button_srgb(ui, c);
            }
        });
        ui.end_row();
    });
    gone
}

/// Where the timeline is: in the film, or inside a group of it.
pub fn crumbs(d: &mut DawState, ui: &mut Ui) {
    let Some(id) = d.film_ui.comp else { return };
    let name = d.project.video.film.comp(id).map(|c| c.name.clone()).unwrap_or_default();
    ui.horizontal(|ui| {
        if ui.button("< Whole film").hint("Leave the group").clicked() {
            leave(d);
        }
        ui.label(RichText::new(format!("Inside {name}")).strong().color(pal::accent()));
        note(ui, "The picture shows only this group. Its beats are those of the song where it was made.");
    });
}

/// Work inside the group a clip shows (from the next frame on), at the same moment of it.
pub fn enter(d: &mut DawState, c: &FilmClip) {
    let FilmKind::Comp { comp, from } = c.kind else { return };
    let at = d.position_beats();
    d.film_ui.comp_back = Some(at);
    d.film_ui.comp = Some(comp);
    d.film_ui.sel.clear();
    if at >= c.start && at < c.end() {
        d.seek_beat((from + at - c.start).max(0.0));
    }
    d.invalidate_video();
}

pub fn leave(d: &mut DawState) {
    d.film_ui.comp = None;
    d.film_ui.sel.clear();
    if let Some(b) = d.film_ui.comp_back.take() {
        d.seek_beat(b);
    }
    d.invalidate_video();
}

/// The settings of a group.
pub fn comp_props(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    ui.horizontal(|ui| {
        if ui.button("Open it").hint("Edit the clips inside (or double-click it on the timeline)").clicked() {
            enter(d, c);
        }
        if ui.button("Take it apart").hint("Its clips come back in its place").clicked() {
            d.film_do(&[Op::Ungroup { clip: c.id }]);
        }
    });
    note(ui, "Several clips as one: what you do here moves, cuts and colours them together. A copy of it shows the same clips.");
}

// ---------------------------------------------------------------- in the picture

/// The clip's box on screen: a fraction of it to a place, and back.
pub struct Frame {
    pub o: Pos2,
    pub u: Vec2,
    pub v: Vec2,
}

impl Frame {
    pub fn to(&self, x: f32, y: f32) -> Pos2 {
        self.o + self.u * x + self.v * y
    }
    pub fn back(&self, d: Vec2) -> (f32, f32) {
        (d.dot(self.u) / self.u.length_sq().max(1e-6), d.dot(self.v) / self.v.length_sq().max(1e-6))
    }
}

/// Split the piece after point `i` at `t` without changing the line. Returns the new point.
fn insert_at(pts: &mut Vec<Pt>, i: usize, t: f32) -> usize {
    let j = (i + 1) % pts.len();
    let (a, b) = (pts[i], pts[j]);
    let mix = |p: [f32; 2], q: [f32; 2]| [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t];
    let (p0, p1, p2, p3) = ([a.x, a.y], [a.x + a.ox, a.y + a.oy], [b.x + b.ix, b.y + b.iy], [b.x, b.y]);
    let straight = a.ox == 0.0 && a.oy == 0.0 && b.ix == 0.0 && b.iy == 0.0;
    let (q0, q1, q2) = (mix(p0, p1), mix(p1, p2), mix(p2, p3));
    let (r0, r1) = (mix(q0, q1), mix(q1, q2));
    let m = if straight { mix(p0, p3) } else { mix(r0, r1) };
    let mut new = Pt::at(m[0], m[1]);
    if !straight {
        (pts[i].ox, pts[i].oy) = (q0[0] - a.x, q0[1] - a.y);
        (pts[j].ix, pts[j].iy) = (q2[0] - b.x, q2[1] - b.y);
        (new.ix, new.iy, new.ox, new.oy) = (r0[0] - m[0], r0[1] - m[1], r1[0] - m[0], r1[1] - m[1]);
    }
    pts.insert(i + 1, new);
    i + 1
}

/// A sharp point gets handles along its neighbours; a round one loses them.
fn round(pts: &mut [Pt], i: usize) {
    let n = pts.len();
    let p = pts[i];
    if p.ix != 0.0 || p.iy != 0.0 || p.ox != 0.0 || p.oy != 0.0 {
        pts[i] = Pt::at(p.x, p.y);
        return;
    }
    let (a, b) = (pts[(i + n - 1) % n], pts[(i + 1) % n]);
    let (dx, dy) = ((b.x - a.x) / 6.0, (b.y - a.y) / 6.0);
    pts[i] = Pt { ix: -dx, iy: -dy, ox: dx, oy: dy, ..p };
}

/// Show and change the open mask in the picture. `q`: the clip's corners. True: the pointer was
/// for the mask.
pub fn on_picture(d: &mut DawState, ui: &Ui, c: &FilmClip, q: [Pos2; 4], resp: &egui::Response) -> bool {
    let Some((_, i)) = d.film_ui.layers.mask.filter(|m| m.0 == c.id) else { return false };
    let Some(m) = c.masks.get(i).cloned() else {
        d.film_ui.layers.mask = None;
        return false;
    };
    let f = Frame { o: q[0], u: q[1] - q[0], v: q[3] - q[0] };
    let at = key_beat(d, c);
    let mut pts = m.shape(at - c.start);
    let mut close = m.closed;
    let mut mine = false;
    let mut changed = false;
    let (pressed, down, released, alt, end) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released(), i.modifiers.alt, i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape)));
    let mouse = ui.input(|i| i.pointer.latest_pos());
    let spot = |p: &Pt| f.to(p.x, p.y);
    let hands = |p: &Pt| [(false, p.ix, p.iy), (true, p.ox, p.oy)].map(|(out, x, y)| (out, (x != 0.0 || y != 0.0).then(|| f.to(p.x + x, p.y + y))));
    let near = |pts: &[Pt], p: Pos2| pts.iter().position(|k| spot(k).distance(p) <= 8.0);
    if d.film_ui.layers.pen && end {
        d.film_ui.layers.pen = false;
    }
    let pen = d.film_ui.layers.pen;
    if let (true, true, Some(p)) = (pressed, resp.contains_pointer(), mouse) {
        let mut grab = None;
        if pen {
            if pts.len() > 2 && near(&pts, p) == Some(0) {
                close = true;
                changed = true;
                mine = true;
                d.film_ui.layers.pen = false;
            } else {
                let (x, y) = f.back(p - f.o);
                pts.push(Pt::at(x, y));
                changed = true;
                grab = Some(Grab::Handle(pts.len() - 1, true, true));
            }
        } else {
            let hand = d.film_ui.layers.point.and_then(|k| Some((k, hands(pts.get(k)?)))).and_then(|(k, h)| h.into_iter().find(|h| h.1.is_some_and(|q| q.distance(p) <= 7.0)).map(|h| Grab::Handle(k, h.0, !alt)));
            grab = hand.or_else(|| near(&pts, p).map(|k| if alt { Grab::Handle(k, true, true) } else { Grab::Point(k) }));
            if grab.is_none() && pts.len() > 1 {
                // on the line: a new point there
                let n = if m.closed { pts.len() } else { pts.len() - 1 };
                let hit = (0..n).find_map(|k| {
                    let (a, b) = (pts[k], pts[(k + 1) % pts.len()]);
                    let cubic = |t: f32| {
                        let u = 1.0 - t;
                        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                        f.to(w[0] * a.x + w[1] * (a.x + a.ox) + w[2] * (b.x + b.ix) + w[3] * b.x, w[0] * a.y + w[1] * (a.y + a.oy) + w[2] * (b.y + b.iy) + w[3] * b.y)
                    };
                    let straight = a.ox == 0.0 && a.oy == 0.0 && b.ix == 0.0 && b.iy == 0.0;
                    let t = (0..=64).map(|s| s as f32 / 64.0).min_by(|s, t| cubic(*s).distance(p).total_cmp(&cubic(*t).distance(p)))?;
                    // (a straight piece is even along its length, its cubic isn't)
                    let t2 = if straight { let v = spot(&b) - spot(&a); ((p - spot(&a)).dot(v) / v.length_sq().max(1e-6)).clamp(0.0, 1.0) } else { t };
                    let q = if straight { spot(&a) + (spot(&b) - spot(&a)) * t2 } else { cubic(t) };
                    (q.distance(p) <= 6.0).then_some((k, t2))
                });
                if let Some((k, t)) = hit {
                    grab = Some(Grab::Point(insert_at(&mut pts, k, t)));
                    changed = true;
                } else if inside(&line(&f, &pts), p) {
                    grab = Some(Grab::All);
                }
            }
        }
        if let Some(what) = grab {
            if let Grab::Point(k) | Grab::Handle(k, ..) = what {
                d.film_ui.layers.point = Some(k);
            }
            d.film_ui.layers.drag = Some(MaskDrag { what, from: p, pts: pts.clone() });
            mine = true;
        }
    } else if let (Some(g), Some(p)) = (&d.film_ui.layers.drag, mouse) {
        mine = true;
        // (a click that shakes a little is no drag)
        if (down || released) && p.distance(g.from) > 2.0 {
            pts = g.pts.clone();
            let (dx, dy) = f.back(p - g.from);
            match g.what {
                Grab::Point(k) => (pts[k].x, pts[k].y) = (pts[k].x + dx, pts[k].y + dy),
                Grab::All => pts.iter_mut().for_each(|k| (k.x, k.y) = (k.x + dx, k.y + dy)),
                Grab::Handle(k, out, both) => {
                    let (x, y) = f.back(p - spot(&pts[k]));
                    let q = &mut pts[k];
                    if out || both {
                        (q.ox, q.oy) = if out { (x, y) } else { (-x, -y) };
                    }
                    if !out || both {
                        (q.ix, q.iy) = if out { (-x, -y) } else { (x, y) };
                    }
                }
            }
            changed = true;
        }
        if released || !down {
            d.film_ui.layers.drag = None;
        }
    }
    if let Some(k) = mouse.filter(|_| !pen && resp.contains_pointer()).and_then(|p| near(&pts, p)) {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        if resp.double_clicked() && pts.len() > 2 {
            round(&mut pts, k);
            (changed, mine) = (true, true);
        } else if resp.secondary_clicked() && pts.len() > 1 {
            pts.remove(k);
            d.film_ui.layers.point = None;
            (changed, mine) = (true, true);
        }
    }
    if pen && resp.contains_pointer() {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        mine = true;
    }
    if changed {
        let set = if close != m.closed { json!({ "closed": close }) } else { Value::Null };
        d.film_do(&[Op::SetMask { clip: c.id, mask: i, set, points: Some(pts.clone()), at: Some(at), key: false }]);
    }
    // drawn as it is now
    let p = ui.painter_at(resp.rect);
    let mut l: Vec<Pos2> = flatten(&pts, close, f.u.length(), f.v.length()).iter().map(|q| f.to(q[0] / f.u.length().max(1e-6), q[1] / f.v.length().max(1e-6))).collect();
    if close {
        l.extend(l.first().copied());
    } else if let (true, Some(m)) = (pen && !down, mouse) {
        l.push(m);
    }
    p.add(egui::Shape::line(l.clone(), Stroke::new(lw(3.0), pal::bg_deep().gamma_multiply(0.6))));
    p.add(egui::Shape::line(l, Stroke::new(lw(1.5), pal::warn())));
    for (k, q) in pts.iter().enumerate() {
        let on = d.film_ui.layers.point == Some(k);
        if on {
            for h in hands(q).into_iter().filter_map(|h| h.1) {
                p.line_segment([spot(q), h], Stroke::new(lw(1.0), pal::warn()));
                p.circle(h, 3.5, pal::bg_deep(), Stroke::new(lw(1.5), pal::warn()));
            }
        }
        p.rect(Rect::from_center_size(spot(q), vec2(7.0, 7.0)), 0.0, if on { pal::text() } else { pal::warn() }, Stroke::new(lw(1.0), pal::bg_deep()), StrokeKind::Outside);
    }
    mine
}

fn line(f: &Frame, pts: &[Pt]) -> Vec<Pos2> {
    flatten(pts, true, 1000.0, 1000.0).iter().map(|q| f.to(q[0] / 1000.0, q[1] / 1000.0)).collect()
}

fn inside(l: &[Pos2], p: Pos2) -> bool {
    let mut c = false;
    for i in 0..l.len() {
        let (a, b) = (l[i], l[(i + 1) % l.len()]);
        if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) / (b.y - a.y) * (b.x - a.x) {
            c = !c;
        }
    }
    c
}

/// The layers of a clip in its settings.
pub fn sections(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    let name = if c.masks.is_empty() { "Masks".to_string() } else { format!("Masks ({})", c.masks.len()) };
    icons::section(ui, "masks", Icon::Focus, &name, !c.masks.is_empty(), |ui| masks(d, ui, c));
    if c.kind != FilmKind::Adjust {
        icons::section(ui, "matte", Icon::Eye, "Matte", c.matte.is_some(), |ui| matte(d, ui, c));
    }
    if c.media_len.is_some() {
        icons::section(ui, "shot_camera", Icon::Focus, "3D objects in the shot", false, |ui| camera(d, ui, c));
    }
}

/// A 3D scene seen by the camera that filmed the clip.
fn camera(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    if let Some(j) = &d.tracking {
        let mine = j.clip == c.id;
        let k = j.progress();
        ui.horizontal(|ui| {
            ui.add(egui::ProgressBar::new(k).desired_width(150.0).text(if !mine { "Busy with another" } else if k < 0.8 { "Looking at the shot…" } else { "Working it out…" }));
            if ui.small_button("Stop").clicked() {
                d.stop_tracking();
            }
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    if ui.button("Find the camera").hint("Works out how the camera was moved and puts a 3D scene over the clip that is seen by the same one: what you put in it stands in the shot. For shots that move past things that stand still").clicked() {
        if let Err(e) = d.match_camera(c.id) {
            d.status = Some(format!("{e:#}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    /// A new point leaves the line as it was; round points turn sharp and back.
    #[test]
    fn points_on_the_line() {
        let e = PathMask::ellipse(1.0);
        let mut pts = e.points.clone();
        let area = |p: &[Pt]| {
            let l = flatten(p, true, 500.0, 500.0);
            (0..l.len()).map(|i| { let (a, b) = (l[i], l[(i + 1) % l.len()]); a[0] * b[1] - b[0] * a[1] }).sum::<f32>().abs() / 2.0
        };
        let was = area(&pts);
        assert_eq!(insert_at(&mut pts, 3, 0.3), 4);
        assert!(pts.len() == 5 && (area(&pts) / was - 1.0).abs() < 0.01, "{} {was}", area(&pts));
        round(&mut pts, 0);
        assert!(pts[0].ox == 0.0 && area(&pts) < was);
        round(&mut pts, 0);
        assert!(pts[0].ox > 0.0);
        let f = Frame { o: pos2(10.0, 10.0), u: vec2(0.0, 100.0), v: vec2(-50.0, 0.0) };
        let (x, y) = f.back(f.to(0.3, 0.6) - f.o);
        assert!((x - 0.3).abs() < 1e-5 && (y - 0.6).abs() < 1e-5, "turned boxes too");
    }
}
