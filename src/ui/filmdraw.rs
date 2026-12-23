//! Drawing in the picture for an effect of a film clip: brush strokes, what Roto Brush keeps,
//! Puppet pins and the grid of Mesh Warp (`video::marks`); and how far Karvus is with looking at
//! a clip for the effects that need it (`video::study`).

use super::film::key_beat;
use super::filmlayers::Frame;
use super::fxpanel::note;
use super::theme::*;
use super::HintExt;
use crate::daw::DawState;
use crate::video::film::{FilmClip, Op};
use crate::video::fx::VideoFx;
use crate::video::marks::{self, Mark, MarkKind};
use crate::video::study;
use egui::{pos2, vec2, Color32, CursorIcon, Pos2, Rect, Stroke, Ui};

/// The tool in hand: for which effect of which clip, and how it draws.
pub struct Draw {
    pub clip: u64,
    pub fx: u64,
    pub kind: MarkKind,
    size: f32,
    color: [f32; 3],
    amount: f32,
    hard: f32,
    /// Beats a new stroke takes to draw itself, from the playhead on.
    write: f64,
    /// Moving a pin makes a keyframe at the playhead.
    pub animate: bool,
    /// Where a clone looks (box fractions), until the first stroke says how far that is.
    source: Option<[f32; 2]>,
    from: [f32; 2],
    /// The stroke being drawn, or what is being moved: its mark and point, and how it was.
    line: Vec<[f32; 2]>,
    grab: Option<(usize, usize, Pos2, Vec<[f32; 2]>)>,
}

impl Draw {
    pub fn new(clip: u64, fx: u64, kind: MarkKind) -> Self {
        Self { clip, fx, kind, size: 0.05, color: [1.0, 0.2, 0.2], amount: 1.0, hard: 0.8, write: 0.0, animate: false, source: None, from: [0.0; 2], line: Vec::new(), grab: None }
    }
}

/// The tools of a clip's effects that are drawn in the picture.
pub fn tools(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    for fx in c.fx.iter().filter(|f| f.enabled) {
        let kinds = marks::kinds(fx.lib_id());
        if let Some(k) = study::kind(fx) {
            state(d, ui, c, fx, k);
        }
        if kinds.is_empty() {
            continue;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(fx.kind.name()).strong()).hint("Drawn in the picture");
            for k in kinds {
                let on = d.film_ui.draw.as_ref().is_some_and(|t| (t.clip, t.fx, t.kind) == (c.id, fx.id, *k));
                if ui.selectable_label(on, k.label()).hint(k.help()).clicked() {
                    d.film_ui.layers.mask = None;
                    d.film_ui.draw = match d.film_ui.draw.take() {
                        _ if on => None,
                        Some(t) if t.fx == fx.id && t.clip == c.id => Some(Draw { kind: *k, line: vec![], grab: None, ..t }),
                        _ => Some(Draw::new(c.id, fx.id, *k)),
                    };
                }
            }
        });
        let Some(mut t) = d.film_ui.draw.take_if(|t| t.clip == c.id && t.fx == fx.id) else { continue };
        let k = t.kind;
        ui.horizontal_wrapped(|ui| {
            let slide = |ui: &mut Ui, v: &mut f32, lo: f32, hi: f32, n: &str, h: &str| {
                ui.label(n);
                let mut x = *v * 100.0;
                if ui.add(egui::DragValue::new(&mut x).range(lo..=hi).speed(0.3).max_decimals(1).suffix("%")).hint(h).changed() {
                    *v = x / 100.0;
                }
            };
            if k != MarkKind::Pin && k != MarkKind::Mesh {
                slide(ui, &mut t.size, 0.2, 100.0, "Size", "How wide it is, of the clip's height");
            }
            if k == MarkKind::Paint {
                egui::color_picker::color_edit_button_rgb(ui, &mut t.color);
            }
            if matches!(k, MarkKind::Paint | MarkKind::Clone | MarkKind::Erase) {
                slide(ui, &mut t.hard, 0.0, 100.0, "Hard", "How sharp its edge is");
                slide(ui, &mut t.amount, 1.0, 100.0, "Opacity", "How much of it there is");
                ui.label("Draws itself in");
                ui.add(egui::DragValue::new(&mut t.write).range(0.0..=256.0).speed(0.05).max_decimals(2).suffix(" beats")).hint("0: it is there all the time. Else new strokes draw themselves from the playhead on, over this long");
            }
            if matches!(k, MarkKind::Stiff | MarkKind::Front) {
                slide(ui, &mut t.amount, 0.0, 100.0, "Amount", if k == MarkKind::Stiff { "How stiff" } else { "Above 50%: in front; below: behind" });
            }
            if matches!(k, MarkKind::Pin | MarkKind::Mesh) {
                ui.checkbox(&mut t.animate, "Keyframes").hint("Moving a point sets where it is at the playhead; it travels from one to the next");
            }
        });
        let mut v = fx.marks.clone();
        let was = v.len();
        ui.horizontal(|ui| {
            let shown = if v.is_empty() { k.help().to_string() } else { format!("{} drawn", v.len()) };
            note(ui, &shown);
            if !v.is_empty() && ui.small_button("Take back the last").clicked() {
                v.pop();
            }
            if !v.is_empty() && ui.small_button("Clear").clicked() {
                v.clear();
            }
            if v.iter().any(|m| m.keys.len() > 1) && ui.small_button("Forget keyframes").hint("Everything stays where it is at the playhead").clicked() {
                let b = key_beat(d, c) - c.start;
                for m in v.iter_mut().filter(|m| m.keys.len() > 1) {
                    let p = m.shape(b);
                    m.keys.clear();
                    m.put(b, p, false);
                }
            }
        });
        if v.len() != was || v != fx.marks {
            d.film_do(&[Op::SetMarks { clip: c.id, fx: fx.id, marks: v, add: false }]);
        }
        d.film_ui.draw = Some(t);
    }
}

/// What is known about the clip for an effect that needs it.
fn state(d: &mut DawState, ui: &mut Ui, c: &FilmClip, fx: &VideoFx, k: study::Kind) {
    if k == study::Kind::Object {
        ui.horizontal(|ui| {
            if ui.small_button("Its point is for this moment").hint("Object Matte: the frame at the playhead is the one its point (and box) are on; it is followed from there both ways").clicked() {
                let t = d.project.tempo();
                let f = (t.dur(c.start, key_beat(d, c)) * d.project.video.fps as f64).floor();
                let mut ps = serde_json::Map::new();
                ps.insert("Reference Frame".into(), serde_json::json!(f));
                d.film_do(&[Op::SetFx { clip: c.id, fx: fx.id, params: ps, enabled: None, file: None, files: Default::default() }]);
            }
        });
    }
    if let Some(j) = d.study.as_ref().filter(|j| j.fx == fx.id) {
        ui.add(egui::ProgressBar::new(j.progress()).desired_width(220.0).text(format!("{}: looking at the clip…", fx.kind.name())));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    let need = crate::video::study::needs(c, &d.project.tempo(), &d.project).into_iter().find(|n| n.fx == fx.id);
    match need.map(|n| study::get(n.key)) {
        Some(Some(s)) => {
            if let study::Study::Failed(e) = &*s {
                ui.label(egui::RichText::new(format!("{}: {e}", fx.kind.name())).small().color(pal::warn()));
            }
        }
        Some(None) => {
            note(ui, &format!("{} looks at the clip first…", fx.kind.name()));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
        None => note(ui, &format!("{} works on videos, pictures and groups", fx.kind.name())),
    }
}

fn whole(fx: &VideoFx, n: &str) -> usize {
    fx.index(n).map_or(1, |i| fx.p(i).round().max(1.0) as usize)
}

/// Show and change what is drawn for the open effect. True: the pointer was for it.
pub fn on_picture(d: &mut DawState, ui: &Ui, c: &FilmClip, q: [Pos2; 4], resp: &egui::Response) -> bool {
    let Some(mut t) = d.film_ui.draw.take_if(|t| t.clip == c.id) else { return false };
    let Some(fx) = c.fx.iter().find(|f| f.id == t.fx && f.enabled) else { return false };
    let f = Frame { o: q[0], u: q[1] - q[0], v: q[3] - q[0] };
    let beat = key_beat(d, c) - c.start;
    let (pressed, down, released, second, alt, end) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released(), i.pointer.secondary_pressed(), i.modifiers.alt, i.key_pressed(egui::Key::Escape)));
    if end {
        return false;
    }
    let mouse = ui.input(|i| i.pointer.latest_pos());
    let over = resp.contains_pointer();
    let at = |p: Pos2| {
        let (x, y) = f.back(p - f.o);
        [x, y]
    };
    let to = |p: [f32; 2]| f.to(p[0], p[1]);
    let mut v = fx.marks.clone();
    let mut changed = false;
    let p = ui.painter_at(resp.rect);
    let r = t.size * f.v.length() * 0.5;
    let line = |pts: &[[f32; 2]], w: f32, c: Color32| {
        if let [one] = pts {
            p.circle_filled(to(*one), w * 0.5, c);
        } else {
            p.add(egui::Shape::line(pts.iter().map(|q| to(*q)).collect(), Stroke::new(w, c)));
        }
    };
    let tint = |k: MarkKind| match k {
        MarkKind::Keep => pal::good(),
        MarkKind::Drop | MarkKind::Erase => pal::accent(),
        _ => pal::warn(),
    };
    if t.kind.is_stroke() {
        if let (true, true, Some(m)) = (pressed, over, mouse) {
            if t.kind == MarkKind::Clone && alt {
                t.source = Some(at(m));
            } else if t.kind == MarkKind::Clone && t.source.is_none() && t.from == [0.0; 2] {
                d.status = Some("Alt+click where the picture is to come from first".into());
            } else {
                t.line = vec![at(m)];
                if let Some(s) = t.source.take() {
                    t.from = [s[0] - t.line[0][0], s[1] - t.line[0][1]];
                }
            }
        } else if let (true, Some(m)) = (!t.line.is_empty() && (down || released), mouse) {
            if t.line.last().is_some_and(|l| to(*l).distance(m) > 2.0) && t.line.len() < marks::MAX_POINTS {
                t.line.push(at(m));
            }
        }
        if released && !t.line.is_empty() {
            let roto = matches!(t.kind, MarkKind::Keep | MarkKind::Drop | MarkKind::Edge);
            v.push(Mark { kind: t.kind, points: std::mem::take(&mut t.line), at: (roto || t.write > 0.0).then_some(beat), write: if roto { 0.0 } else { t.write }, size: t.size, color: t.color, amount: t.amount, hard: t.hard, from: if t.kind == MarkKind::Clone { t.from } else { [0.0; 2] }, ..Default::default() });
            changed = true;
        }
        // (paint is in the picture itself; what Roto Brush is told isn't, and only counts on
        // the frame it was drawn on)
        for m in v.iter().filter(|m| matches!(m.kind, MarkKind::Keep | MarkKind::Drop | MarkKind::Edge)) {
            let now = m.at.is_none_or(|a| (a - beat).abs() < 0.1);
            line(&m.points, lw(if now { 3.0 } else { 1.0 }), tint(m.kind).gamma_multiply(if now { 0.9 } else { 0.35 }));
        }
        if !t.line.is_empty() {
            let c = if t.kind == MarkKind::Paint { Color32::from_rgb((t.color[0] * 255.0) as u8, (t.color[1] * 255.0) as u8, (t.color[2] * 255.0) as u8) } else { tint(t.kind) };
            line(&t.line, r * 2.0, c.gamma_multiply(0.6));
        }
        if let (true, Some(m)) = (over, mouse) {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
            p.circle_stroke(m, r.max(1.0), Stroke::new(lw(1.0), pal::text()));
            let s = t.source.map(to).or_else(|| (t.kind == MarkKind::Clone && t.from != [0.0; 2]).then(|| m + f.u * t.from[0] + f.v * t.from[1]));
            if let Some(s) = s {
                p.circle_stroke(s, r.max(1.0), Stroke::new(lw(1.0), pal::warn()));
                p.line_segment([s - vec2(5.0, 0.0), s + vec2(5.0, 0.0)], Stroke::new(lw(1.0), pal::warn()));
                p.line_segment([s - vec2(0.0, 5.0), s + vec2(0.0, 5.0)], Stroke::new(lw(1.0), pal::warn()));
            }
        }
    } else {
        let (cols, rows) = (whole(fx, "Columns"), whole(fx, "Rows"));
        let mesh = t.kind == MarkKind::Mesh;
        if mesh && v.first().is_none_or(|m| m.points.len() != (cols + 1) * (rows + 1)) {
            v = vec![Mark { kind: MarkKind::Mesh, points: vec![[0.0; 2]; (cols + 1) * (rows + 1)], ..Default::default() }];
        }
        // every point there is: its mark, its place in it, where it is
        let rest = |i: usize| if mesh { [(i % (cols + 1)) as f32 / cols as f32, (i / (cols + 1)) as f32 / rows as f32] } else { [0.0; 2] };
        let spots = |v: &[Mark]| v.iter().enumerate().flat_map(|(k, m)| m.shape(beat).into_iter().enumerate().map(move |(i, p)| (k, i, p)).collect::<Vec<_>>()).map(|(k, i, p)| (k, i, to([rest(i)[0] + p[0], rest(i)[1] + p[1]]))).collect::<Vec<_>>();
        let near = |v: &[Mark], m: Pos2| spots(v).into_iter().filter(|s| s.2.distance(m) <= 9.0).min_by(|a, b| a.2.distance(m).total_cmp(&b.2.distance(m)));
        if let (true, true, Some(m)) = (pressed, over, mouse) {
            let mut hit = near(&v, m);
            if hit.is_none() && !mesh {
                v.push(Mark { kind: t.kind, points: vec![at(m)], size: t.size, amount: t.amount, ..Default::default() });
                changed = true;
                hit = Some((v.len() - 1, 0, m));
            }
            if let Some((k, i, _)) = hit {
                t.grab = Some((k, i, m, v[k].shape(beat)));
            }
        } else if let (Some((k, i, from, was)), Some(m)) = (&t.grab, mouse) {
            if (down || released) && m.distance(*from) > 1.5 && *k < v.len() {
                let (dx, dy) = f.back(m - *from);
                let mut s = was.clone();
                s[*i] = [s[*i][0] + dx, s[*i][1] + dy];
                v[*k].put(beat, s, t.animate);
                changed = true;
            }
        } else if let (true, true, Some(m)) = (second && !mesh, over, mouse) {
            if let Some((k, ..)) = near(&v, m) {
                v.remove(k);
                changed = true;
            }
        }
        if released || !down {
            t.grab = None;
        }
        let all = spots(&v);
        if mesh {
            for (k, s) in all.iter().enumerate() {
                let next = |n: usize| all.get(n).map(|n| n.2);
                if k % (cols + 1) < cols {
                    next(k + 1).into_iter().for_each(|n| { p.line_segment([s.2, n], Stroke::new(lw(1.0), pal::warn().gamma_multiply(0.6))); });
                }
                next(k + cols + 1).into_iter().for_each(|n| { p.line_segment([s.2, n], Stroke::new(lw(1.0), pal::warn().gamma_multiply(0.6))); });
            }
        }
        for (k, _, s) in &all {
            let m = &v[*k];
            if matches!(m.kind, MarkKind::Stiff | MarkKind::Front) {
                p.circle_stroke(*s, m.size * f.v.length(), Stroke::new(lw(1.0), pal::text_dim()));
            }
            let col = match m.kind {
                MarkKind::Stiff => pal::accent(),
                MarkKind::Front => pal::good(),
                _ => pal::warn(),
            };
            p.circle(*s, if mesh { 3.0 } else { 5.0 }, col, Stroke::new(lw(1.0), pal::bg_deep()));
        }
        if let (true, Some(m)) = (over, mouse) {
            ui.ctx().set_cursor_icon(if near(&v, m).is_some() { CursorIcon::Grab } else if mesh { CursorIcon::Default } else { CursorIcon::Crosshair });
        }
    }
    if changed {
        d.film_do(&[Op::SetMarks { clip: c.id, fx: t.fx, marks: v, add: false }]);
    }
    let b = Rect::from_points(&q);
    p.text(pos2(b.left() + 6.0, b.top() + 6.0), egui::Align2::LEFT_TOP, format!("{} · {}  (Esc ends)", fx.kind.name(), t.kind.label()), fid(11.0), pal::text());
    d.film_ui.draw = Some(t);
    true
}
