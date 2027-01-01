//! Choosing video effects and setting them, wherever a picture has some: a clip of the film, a
//! track's video, a clip's notes. The picker is one searchable window however many effects
//! there are; the settings know points, colours, curves and tracks from plain numbers.

use super::film::{key_nav, KeyClick};
use super::theme::*;
use super::{widgets, HintExt};
use crate::video::fx::{VideoFx, VideoFxType};
use crate::video::fxlib::{LibFx, LibParam, Show};
use crate::video::film::put_formula;
use crate::video::formula::{Formula, Names};
use crate::video::motion::{put_key, Key, KEY_EPS};
use eframe::egui::{self, pos2, vec2, RichText, Sense, Stroke, Ui};

/// What an effect can point at, and where its keyframes go.
#[derive(Clone, Default)]
pub struct FxCx {
    /// Tracks of the film, and of the song.
    pub tracks: Vec<(u64, String)>,
    pub song: Names,
    pub masks: Vec<String>,
    /// The playhead, in beats from the clip's start (None: no keyframes here).
    pub at: Option<f64>,
}

/// Categories in the order they are listed, with their effects by name.
pub fn catalog() -> &'static [(&'static str, Vec<VideoFxType>)] {
    static C: std::sync::OnceLock<Vec<(&'static str, Vec<VideoFxType>)>> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let mut v: Vec<(&str, Vec<VideoFxType>)> = Vec::new();
        for k in VideoFxType::every() {
            match v.iter_mut().find(|c| c.0 == k.category()) {
                Some(c) => c.1.push(k),
                None => v.push((k.category(), vec![k])),
            }
        }
        // Karvus's own groups stay first, in their order
        let own = VideoFxType::ALL.iter().map(|k| k.category()).collect::<std::collections::HashSet<_>>().len();
        let (a, b) = v.split_at_mut(own);
        a.iter_mut().chain(b.iter_mut()).for_each(|c| c.1.sort_by_key(|k| k.name().to_lowercase()));
        b.sort_by_key(|c| c.0);
        v
    })
}

/// Whether all words of `find` (lower case) are in the effect's name, group or help.
pub fn matches(k: VideoFxType, find: &str) -> bool {
    let all = format!("{} {} {}", k.name(), k.category(), k.help()).to_lowercase();
    find.split_whitespace().all(|w| all.contains(w))
}

#[derive(Clone, Default)]
struct Pick {
    find: String,
    group: usize,
    recent: Vec<VideoFxType>,
}

/// Set to true: the next such button opens its list by itself (GUI checks).
pub fn open_id() -> egui::Id {
    egui::Id::NULL.with("fx_open")
}

/// A button that opens the effect picker. Returns the one chosen.
pub fn add_button(ui: &mut Ui, label: &str) -> Option<VideoFxType> {
    // (menus close on any click: groups and the search have to stay open)
    let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let (response, inner) = egui::containers::menu::MenuButton::new(label).config(stay).ui(ui, picker);
    if ui.data_mut(|d| d.remove_temp::<bool>(open_id())).is_some() {
        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&response));
    }
    response.hint("Every video effect, by kind; type to search");
    inner.and_then(|r| r.inner)
}

/// The picker itself: groups on the left, their effects on the right, a search over both.
pub fn picker(ui: &mut Ui) -> Option<VideoFxType> {
    let id = egui::Id::NULL.with("fx_picker");
    let mut p: Pick = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let mut out = None;
    // never higher than the window
    let h = (ui.ctx().content_rect().height() * 0.6).clamp(160.0, 420.0);
    ui.set_width(crate::ui::fit(ui, 400.0));
    let r = ui.add(egui::TextEdit::singleline(&mut p.find).hint_text("Search all effects…").desired_width(f32::INFINITY));
    // (typing works at once; with fingers the keyboard would be in the way, and come back for ever)
    if !crate::ui::touch::used(ui.ctx()) && !r.has_focus() && ui.memory(|m| m.focused().is_none()) {
        r.request_focus();
    }
    let find = p.find.trim().to_lowercase();
    ui.separator();
    ui.horizontal_top(|ui| {
        ui.set_height(h);
        let cat = catalog();
        ui.vertical(|ui| {
            ui.set_width(140.0);
            egui::ScrollArea::vertical().id_salt("fx_groups").auto_shrink([false, false]).max_height(h).show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                    let mut row = |ui: &mut Ui, i: usize, name: &str| {
                        if {
                            let on = find.is_empty() && p.group == i;
                            ui.add(egui::Button::new(RichText::new(name).color(if on { pal::accent() } else { pal::text() })).fill(if on { pal::sel() } else { egui::Color32::TRANSPARENT })).clicked()
                        } {
                            p.group = i;
                            p.find.clear();
                        }
                    };
                    if !p.recent.is_empty() {
                        row(ui, usize::MAX, "Used lately");
                    }
                    for (i, c) in cat.iter().enumerate() {
                        row(ui, i, c.0);
                    }
                });
            });
        });
        ui.separator();
        ui.vertical(|ui| {
            egui::ScrollArea::vertical().id_salt("fx_list").auto_shrink([false, false]).max_height(h).show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                    let mut n = 0;
                    let mut row = |ui: &mut Ui, k: VideoFxType| {
                        n += 1;
                        if ui.add(egui::Button::new(k.name()).frame_when_inactive(false)).hint(k.help()).clicked() {
                            out = Some(k);
                        }
                    };
                    if !find.is_empty() {
                        for (g, list) in cat {
                            let mut head = false;
                            for k in list.iter().filter(|k| matches(**k, &find)) {
                                if !head {
                                    ui.label(RichText::new(*g).small().color(pal::text_dim()));
                                    head = true;
                                }
                                row(ui, *k);
                            }
                        }
                    } else if p.group == usize::MAX {
                        p.recent.iter().for_each(|k| row(ui, *k));
                    } else if let Some(c) = cat.get(p.group) {
                        c.1.iter().for_each(|k| row(ui, *k));
                    }
                    if n == 0 {
                        ui.label(RichText::new("No effect by that name").color(pal::text_dim()));
                    }
                });
            });
        });
    });
    // Enter takes the first one found
    if !find.is_empty() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        out = out.or_else(|| cat_first(&find));
    }
    if let Some(k) = out {
        p.recent.retain(|x| *x != k);
        p.recent.insert(0, k);
        p.recent.truncate(12);
        p.find.clear();
        ui.close();
    }
    ui.data_mut(|d| d.insert_temp(id, p));
    out
}

fn cat_first(find: &str) -> Option<VideoFxType> {
    let all = || catalog().iter().flat_map(|c| c.1.iter().copied());
    all().find(|k| k.name().to_lowercase().starts_with(find)).or_else(|| all().find(|k| matches(*k, find)))
}

/// Results of a frame of settings.
#[derive(Default)]
pub struct Did {
    pub changed: bool,
    /// Beats from the clip's start to go to.
    pub go: Option<f64>,
}

/// Parameters `at..at + n` as they are now, and written back as keyframes where they have some.
struct Values<'a> {
    fx: &'a mut VideoFx,
    at: Option<f64>,
}

impl Values<'_> {
    fn get(&self, i: usize) -> f32 {
        let k = self.fx.keys.get(&(i as u16)).zip(self.at);
        k.and_then(|(k, at)| crate::video::motion::value(k, at)).unwrap_or_else(|| self.fx.p(i))
    }
    fn set(&mut self, i: usize, v: f32) {
        let v = self.fx.limit(i, v);
        match (self.fx.keys.get_mut(&(i as u16)), self.at) {
            (Some(k), Some(at)) => {
                let ease = k.iter().rev().find(|k| k.at <= at + KEY_EPS).map(|k| k.ease).unwrap_or_default();
                put_key(k, Key { at, v, ease });
            }
            _ => self.fx.set(i, v),
        }
    }
    /// The keyframe buttons of these parameters together.
    fn keys(&mut self, ui: &mut Ui, i: usize, n: usize, did: &mut Did) {
        let Some(at) = self.at else { return };
        let beats: Vec<f64> = self.fx.keys.get(&(i as u16)).map(|k| k.iter().map(|k| k.at).collect()).unwrap_or_default();
        match key_nav(ui, &beats, at) {
            KeyClick::Toggle => {
                let here = beats.iter().any(|b| (b - at).abs() <= KEY_EPS);
                for j in i..i + n {
                    let v = self.get(j);
                    if here {
                        let list = self.fx.keys.entry(j as u16).or_default();
                        list.retain(|k| (k.at - at).abs() > KEY_EPS);
                        if list.is_empty() {
                            self.fx.keys.remove(&(j as u16));
                            self.fx.set(j, v);
                        }
                    } else {
                        let list = self.fx.keys.entry(j as u16).or_default();
                        let ease = list.iter().rev().find(|k| k.at <= at).map(|k| k.ease).unwrap_or_default();
                        put_key(list, Key { at, v, ease });
                    }
                }
                did.changed = true;
            }
            KeyClick::Clear => {
                for j in i..i + n {
                    let v = self.get(j);
                    self.fx.keys.remove(&(j as u16));
                    self.fx.set(j, v);
                }
                did.changed = true;
            }
            KeyClick::Go(b) => did.go = Some(b),
            KeyClick::None => {}
        }
    }
}

/// The `=` of a value: opens the line for its formula. `on`: it has one.
pub fn formula_button(ui: &mut Ui, id: egui::Id, on: bool) {
    let open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let (r, resp) = ui.allocate_exact_size(vec2(14.0, 18.0), Sense::click());
    let col = if on || resp.hovered() { pal::accent() } else if open { pal::text() } else { pal::text_dim() };
    for y in [-2.5, 2.5] {
        let m = r.center() + vec2(0.0, y);
        ui.painter().line_segment([m - vec2(4.5, 0.0), m + vec2(4.5, 0.0)], Stroke::new(lw(if on { 2.2 } else { 1.4 }), col));
    }
    if resp.hint("Work this value out with a formula: value + hit(\"Kick\") * 0.2").clicked() {
        ui.data_mut(|d| d.insert_temp(id, !open));
    }
}

/// The line of text for a formula, while it is open. Returns what was typed when it makes
/// sense (nothing: take it away); a mistake is shown and the formula before it stays.
pub fn formula_line(ui: &mut Ui, id: egui::Id, label: &str, now: Option<&Formula>, names: &Names) -> Option<String> {
    if !ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false) {
        return None;
    }
    let edit = id.with(("formula", label));
    let wrong = |s: &str| if s.trim().is_empty() { None } else { Formula::new(s, names, now).err() };
    let mut s = ui.data(|d| d.get_temp::<String>(edit)).filter(|s| ui.memory(|m| m.has_focus(edit)) || wrong(s).is_some()).unwrap_or_else(|| now.map(|f| f.show(names)).unwrap_or_default());
    let mut out = None;
    ui.vertical(|ui| {
        let bad = wrong(&s).is_some();
        let mut line = egui::TextEdit::singleline(&mut s).id(edit).font(egui::TextStyle::Monospace).desired_width(ui.available_width().clamp(120.0, 260.0)).hint_text(if label.is_empty() { "value + …" } else { label });
        if bad {
            line = line.text_color(pal::warn());
        }
        let r = ui.add(line).hint(FORMULA_HELP);
        if r.changed() && wrong(&s).is_none() {
            out = Some(s.clone());
        }
        if let Some(e) = wrong(&s) {
            ui.label(RichText::new(format!("{e}")).small().color(pal::warn()));
        } else if now.is_some_and(|f| f.is_lost() || f.clips().iter().any(|c| names.clips.iter().all(|n| n.0 != *c))) && out.is_none() {
            ui.label(RichText::new("what it names is gone: the value is as without it").small().color(pal::warn()));
        }
    });
    ui.data_mut(|d| d.insert_temp(edit, s));
    out
}

const FORMULA_HELP: &str = "Values: value (without the formula), beat, time, b and t (from the clip's start), len, p (0 to 1 through the clip), pi.\n\
Notes of a track: hit(\"Kick\", secs), count(\"Kick\"), since(\"Kick\"), next(\"Kick\").\n\
Another clip: clip(\"Title\", x) (or y, scale, rotate, opacity…) is where that one is.\n\
Maths: + - * / % ^, < > <= >= == !=, && || !, if(a, b, c), sin cos tan abs floor ceil round fract sqrt exp log pow min max clamp mix step smooth tri saw square random noise wiggle.\n\
Sizes, places and opacity: 1 is 100 %. Turns are in degrees.";

/// The formula button and lines of parameters `i..`, one for each label.
struct Lines<'a> {
    id: egui::Id,
    i: usize,
    labels: &'a [&'a str],
}

impl Lines<'_> {
    fn button(&self, ui: &mut Ui, fx: &VideoFx, cx: &FxCx) {
        if cx.at.is_some() {
            formula_button(ui, self.id, (self.i..self.i + self.labels.len()).any(|i| fx.formulas.contains_key(&(i as u16))));
        }
    }
    fn show(&self, ui: &mut Ui, fx: &mut VideoFx, cx: &FxCx, did: &mut Did) {
        for (k, l) in self.labels.iter().enumerate().filter(|_| cx.at.is_some()) {
            let i = (self.i + k) as u16;
            if let Some(s) = formula_line(ui, self.id, l, fx.formulas.get(&i), &cx.song) {
                did.changed |= put_formula(&mut fx.formulas, i, &s, &cx.song).is_ok();
            }
        }
    }
}

/// An effect's settings.
pub fn settings(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, fx: &mut VideoFx, cx: &FxCx) -> Did {
    let mut did = Did::default();
    let descs = fx.kind.params();
    // (an effect that got new parameters since it was saved)
    if fx.params.len() < descs.len() {
        fx.params = (0..descs.len()).map(|i| fx.p(i)).collect();
    }
    ui.push_id(salt, |ui| {
        did.changed |= super::daw::video::fx_file(ui, fx);
        let VideoFxType::Lib(id) = fx.kind else {
            for i in 0..descs.len() {
                number(ui, fx, cx, i, &mut did);
            }
            return;
        };
        let Some(l) = id.get() else {
            ui.label(RichText::new(id.help()).small().color(pal::warn()));
            return;
        };
        // what isn't in a group first, then each group, folded
        for p in l.params.iter().filter(|p| p.group.is_empty()) {
            one(ui, fx, cx, l, p, &mut did);
        }
        let mut groups: Vec<&str> = Vec::new();
        for p in l.params.iter().filter(|p| !p.group.is_empty()) {
            if !groups.contains(&p.group.as_str()) {
                groups.push(&p.group);
            }
        }
        for g in groups {
            egui::CollapsingHeader::new(RichText::new(g).small()).id_salt(("fx_group", g)).show(ui, |ui| {
                for p in l.params.iter().filter(|p| p.group == g) {
                    one(ui, fx, cx, l, p, &mut did);
                }
            });
        }
    });
    did
}

fn number(ui: &mut Ui, fx: &mut VideoFx, cx: &FxCx, i: usize, did: &mut Did) {
    let lines = Lines { id: ui.scope_id().with(("fx_formula", fx.id, i)), i, labels: &[""] };
    let mut vs = Values { fx, at: cx.at };
    ui.horizontal(|ui| {
        let mut v = vs.get(i);
        let mut d = vs.fx.kind.params()[i];
        // (a typed number may go past the slider)
        (d.min, d.max) = (d.min.min(v), d.max.max(v));
        if widgets::param(ui, ("vp", i), &d, &mut v) {
            vs.set(i, v);
            did.changed = true;
        }
        vs.keys(ui, i, 1, did);
        lines.button(ui, vs.fx, cx);
    });
    lines.show(ui, fx, cx, did);
}

fn name(ui: &mut Ui, n: &str) {
    ui.add_sized([118.0, 18.0], egui::Label::new(RichText::new(n).color(pal::text_dim())).truncate());
}

fn one(ui: &mut Ui, fx: &mut VideoFx, cx: &FxCx, l: &LibFx, p: &LibParam, did: &mut Did) {
    let combo = |ui: &mut Ui, fx: &mut VideoFx, list: &[(f32, String)], did: &mut Did| {
        ui.horizontal(|ui| {
            name(ui, p.name);
            let v = fx.p(p.at).round();
            let now = list.iter().find(|x| x.0 == v).map_or("(gone)", |x| x.1.as_str());
            egui::ComboBox::from_id_salt(p.id).width(150.0).selected_text(now).show_ui(ui, |ui| {
                for (x, n) in list {
                    if ui.selectable_label(*x == v, n).clicked() {
                        fx.set(p.at, *x);
                        did.changed = true;
                    }
                }
            });
        });
    };
    match &p.show {
        Show::Value => (p.at..p.at + p.n).for_each(|i| number(ui, fx, cx, i, did)),
        Show::Point => {
            let lines = Lines { id: ui.scope_id().with(("fx_formula", fx.id, p.at)), i: p.at, labels: &["across", "down"] };
            let mut vs = Values { fx, at: cx.at };
            ui.horizontal(|ui| {
                name(ui, p.name);
                for (i, s) in [(p.at, "% across"), (p.at + 1, "% down")] {
                    let mut v = vs.get(i) * 100.0;
                    if ui.add(egui::DragValue::new(&mut v).speed(0.3).max_decimals(1).suffix(s)).changed() {
                        vs.set(i, v / 100.0);
                        did.changed = true;
                    }
                }
                let ds = l.spec.name;
                if ui.small_button("Set…").hint(format!("Pick the point of {ds} on a small picture of the frame")).clicked() {
                    ui.data_mut(|d| {
                        let id = egui::Id::NULL.with(("fx_point", vs.fx.id, p.at));
                        let on = d.get_temp::<bool>(id).unwrap_or(false);
                        d.insert_temp(id, !on);
                    });
                }
                vs.keys(ui, p.at, 2, did);
                lines.button(ui, vs.fx, cx);
            });
            lines.show(ui, vs.fx, cx, did);
            let open = ui.data(|d| d.get_temp::<bool>(egui::Id::NULL.with(("fx_point", vs.fx.id, p.at)))).unwrap_or(false);
            if open {
                let (r, resp) = ui.allocate_exact_size(vec2(192.0, 108.0), Sense::click_and_drag());
                let f = r.shrink(10.0);
                ui.painter().rect_filled(r, cr(3.0), pal::bg_raised());
                ui.painter().rect_stroke(f, 0.0, Stroke::new(lw(1.0), pal::text_dim()), egui::StrokeKind::Inside);
                let q = pos2(f.left() + vs.get(p.at) * f.width(), f.top() + vs.get(p.at + 1) * f.height());
                let q = r.clamp(q);
                ui.painter().circle_stroke(q, 5.0, Stroke::new(lw(1.5), pal::accent()));
                ui.painter().circle_filled(q, 1.5, pal::accent());
                if let Some(m) = resp.interact_pointer_pos() {
                    vs.set(p.at, (m.x - f.left()) / f.width());
                    vs.set(p.at + 1, (m.y - f.top()) / f.height());
                    did.changed = true;
                }
            }
        }
        Show::Color => {
            let lines = Lines { id: ui.scope_id().with(("fx_formula", fx.id, p.at)), i: p.at, labels: &["red", "green", "blue"] };
            let mut vs = Values { fx, at: cx.at };
            ui.horizontal(|ui| {
                name(ui, p.name);
                let was = [0, 1, 2].map(|k| (vs.get(p.at + k).clamp(0.0, 1.0) * 255.0).round() as u8);
                let mut c = was;
                egui::color_picker::color_edit_button_srgb(ui, &mut c);
                if c != was {
                    (0..3).for_each(|k| vs.set(p.at + k, c[k] as f32 / 255.0));
                    did.changed = true;
                }
                vs.keys(ui, p.at, 3, did);
                lines.button(ui, vs.fx, cx);
            });
            lines.show(ui, vs.fx, cx, did);
        }
        Show::Track => {
            let mut v = vec![(0.0, "Nothing".to_string())];
            v.extend(cx.tracks.iter().map(|t| (t.0 as f32, t.1.clone())));
            combo(ui, fx, &v, did);
            if cx.tracks.is_empty() {
                ui.label(RichText::new("Other tracks can be used on clips in the Video mode").small().color(pal::text_dim()));
            }
        }
        Show::Sound => {
            let mut v = vec![(0.0, "Nothing".to_string()), (-1.0, "The whole song".to_string())];
            v.extend(cx.song.tracks.iter().map(|t| (-(t.0 as f32) - 1.0, t.1.clone())));
            combo(ui, fx, &v, did);
        }
        Show::Mask => {
            let mut v = vec![(0.0, "None".to_string())];
            v.extend(cx.masks.iter().enumerate().map(|(i, m)| (i as f32 + 1.0, m.clone())));
            combo(ui, fx, &v, did);
            if cx.masks.is_empty() {
                ui.label(RichText::new("Draw a mask on the clip for it to follow").small().color(pal::text_dim()));
            }
        }
        Show::Text => {
            let mut t = fx.texts.get(p.id).cloned().unwrap_or_else(|| p.text.clone());
            ui.horizontal(|ui| {
                name(ui, p.name);
                if ui.add(egui::TextEdit::multiline(&mut t).desired_rows(1).desired_width(170.0)).changed() {
                    fx.texts.insert(p.id.into(), t);
                    did.changed = true;
                }
            });
        }
        Show::Curve => {
            let mut t = fx.texts.get(p.id).cloned().unwrap_or_else(|| p.text.clone());
            name(ui, p.name);
            if curve(ui, p.id, &mut t) {
                fx.texts.insert(p.id.into(), t);
                did.changed = true;
            }
        }
        Show::File(ext) => {
            ui.horizontal(|ui| {
                name(ui, p.name);
                let n = fx.file_for(p.id).and_then(|f| f.file_name()).map_or("Load…".into(), |n| n.to_string_lossy().to_string());
                let ask = ui.button(n).clicked();
                let ext: Vec<&str> = ext.iter().map(|e| e.trim_start_matches(['*', '.'])).collect();
                if let Some(f) = crate::ui::dialog::FileDialog::new().add_filter("File", &ext).file_at(ui, ask) {
                    fx.set_file(p.id, Some(f));
                    did.changed = true;
                }
                if fx.file_for(p.id).is_some() && ui.small_button("×").hint("Without the file").clicked() {
                    fx.set_file(p.id, None);
                    did.changed = true;
                }
            });
        }
    }
}

/// A curve from (0,0) to (1,1) by its points: drag them, click for a new one, right-click takes
/// one away.
fn curve(ui: &mut Ui, id: &str, t: &mut String) -> bool {
    let read = |t: &str| -> Vec<[f32; 2]> { t.split_whitespace().filter_map(|p| p.split_once(',')).filter_map(|(x, y)| Some([x.parse().ok()?, y.parse().ok()?])).filter(|p: &[f32; 2]| p.iter().all(|v| v.is_finite())).collect() };
    let mut v = read(t);
    if v.len() < 2 {
        v = vec![[0.0, 0.0], [1.0, 1.0]];
    }
    let (r, resp) = ui.allocate_exact_size(vec2(200.0, 130.0), Sense::click_and_drag());
    let to = |p: [f32; 2]| pos2(r.left() + p[0] * r.width(), r.bottom() - p[1] * r.height());
    let from = |q: egui::Pos2| [((q.x - r.left()) / r.width()).clamp(0.0, 1.0), ((r.bottom() - q.y) / r.height()).clamp(0.0, 1.0)];
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(3.0), pal::bg_raised());
    for i in 1..4 {
        let k = i as f32 / 4.0;
        p.line_segment([to([k, 0.0]), to([k, 1.0])], Stroke::new(lw(1.0), pal::bg()));
        p.line_segment([to([0.0, k]), to([1.0, k])], Stroke::new(lw(1.0), pal::bg()));
    }
    p.add(egui::Shape::line(v.iter().map(|q| to(*q)).collect(), Stroke::new(lw(1.5), pal::accent())));
    v.iter().for_each(|q| {
        p.circle_filled(to(*q), 3.5, pal::accent());
    });
    let held = ui.scope_id().with(("curve", id));
    let near = |v: &[[f32; 2]], q: egui::Pos2| v.iter().position(|x| to(*x).distance(q) < 9.0);
    let mut changed = false;
    if resp.drag_started() || resp.clicked() {
        if let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()) {
            let i = near(&v, q).unwrap_or_else(|| {
                let i = v.partition_point(|x| x[0] < from(q)[0]);
                v.insert(i, from(q));
                changed = true;
                i
            });
            ui.data_mut(|d| d.insert_temp(held, i));
        }
    }
    if resp.dragged() {
        if let (Some(i), Some(q)) = (ui.data(|d| d.get_temp::<usize>(held)), resp.interact_pointer_pos()) {
            if i < v.len() {
                let lo = if i > 0 { v[i - 1][0] + 0.004 } else { 0.0 };
                let hi = v.get(i + 1).map_or(1.0, |n| n[0] - 0.004);
                let q = from(q);
                v[i] = [q[0].clamp(lo.min(hi), hi.max(lo)), q[1]];
                changed = true;
            }
        }
    }
    if resp.secondary_clicked() {
        if let Some(i) = resp.interact_pointer_pos().and_then(|q| near(&v, q)).filter(|_| v.len() > 2) {
            v.remove(i);
            changed = true;
        }
    }
    if changed {
        *t = v.iter().map(|p| format!("{:.4},{:.4}", p[0], p[1])).collect::<Vec<_>>().join(" ");
    }
    resp.hint("Dark to bright, from left to right. Drag a point; click for a new one; right-click takes one away");
    changed
}

/// A chain of effects: each folds open to its settings. The ids of those taken away go to
/// `removed`.
pub fn chain(ui: &mut Ui, fx: &mut Vec<VideoFx>, cx: &FxCx, removed: &mut Vec<u64>) -> Did {
    let mut did = Did::default();
    let mut act: Option<(usize, i32)> = None;
    let n = fx.len();
    for (i, f) in fx.iter_mut().enumerate() {
        let id = ui.scope_id().with(("vfx", if f.id > 0 { f.id } else { i as u64 }, f.kind));
        egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // (one just added is open)
            let fresh = ui.data(|d| d.get_temp::<u64>(egui::Id::NULL.with("fx_fresh"))) == Some(f.id) && f.id > 0;
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, fresh)
                .show_header(ui, |ui| {
                    did.changed |= ui.checkbox(&mut f.enabled, "").hint("On").changed();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("×").hint("Remove").clicked() {
                            act = Some((i, 0));
                        }
                        if i + 1 < n && ui.small_button("v").hint("Move down").clicked() {
                            act = Some((i, 1));
                        }
                        if i > 0 && ui.small_button("^").hint("Move up").clicked() {
                            act = Some((i, -1));
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let t = RichText::new(f.kind.name()).color(if f.enabled { pal::text() } else { pal::text_dim() });
                            ui.add(egui::Label::new(t).truncate()).hint(f.kind.help());
                        });
                    });
                })
                .body(|ui| {
                    let d = settings(ui, ("fx", i), f, cx);
                    did.changed |= d.changed;
                    did.go = did.go.or(d.go);
                });
        });
        ui.add_space(2.0);
    }
    match act {
        Some((i, 0)) => removed.push(fx.remove(i).id),
        Some((i, dir)) => fx.swap(i, (i as i32 + dir) as usize),
        None => return did,
    }
    did.changed = true;
    did
}

/// Open the settings of the effect just added.
pub fn show_new(ui: &Ui, id: u64) {
    ui.data_mut(|d| d.insert_temp(egui::Id::NULL.with("fx_fresh"), id));
}

/// A small label for a value that is off.
pub fn note(ui: &mut Ui, t: &str) {
    ui.label(RichText::new(t).small().color(pal::text_dim()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Rect;

    /// However many effects there are, the picker fits in a small window, its search finds one
    /// and Enter takes it.
    #[test]
    fn picker_fits_and_finds() {
        assert_eq!(catalog().iter().map(|c| c.1.len()).sum::<usize>(), VideoFxType::every().count());
        let ctx = egui::Context::default();
        let size = vec2(700.0, 420.0);
        let run = |events: Vec<egui::Event>| {
            let mut got = None;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)), events, ..Default::default() };
            let mut area = Rect::NOTHING;
            let _ = ctx.run_ui(input, |ui| {
                let r = egui::Area::new(egui::Id::NULL.with("p")).fixed_pos(pos2(20.0, 20.0)).show(ui.ctx(), |ui| got = picker(ui));
                area = r.response.rect;
            });
            (got, area)
        };
        run(vec![]);
        let (_, r) = run(vec![]);
        assert!(r.max.y <= size.y && r.max.x <= size.x, "{r:?}");
        run(vec![egui::Event::Text("lens fl".into())]);
        let key = |pressed| egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
        let (got, _) = run(vec![key(true)]);
        assert_eq!(got.map(|k| k.name()), Some("Lens Flare"));
    }

    /// Choosing a group or clicking in the search leaves the list open; an effect closes it.
    #[test]
    fn picker_stays_open_until_an_effect_is_chosen() {
        let ctx = egui::Context::default();
        let run = |events: Vec<egui::Event>| {
            let mut got = None;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 700.0))), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| got = add_button(ui, "+ Add"));
            let mut texts = Vec::new();
            fn walk(s: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
                match s {
                    egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect().center())),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                    _ => {}
                }
            }
            out.shapes.iter().for_each(|s| walk(&s.shape, &mut texts));
            (got, texts)
        };
        let click = |what: &str| {
            run(vec![]);
            let (_, t) = run(vec![]);
            let pos = t.iter().find(|x| x.0 == what).unwrap_or_else(|| panic!("no {what} in {t:?}")).1;
            let b = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            run(vec![egui::Event::PointerMoved(pos)]);
            run(vec![b(true)]);
            run(vec![b(false)]).0
        };
        let open = || {
            run(vec![]);
            run(vec![]).1.iter().any(|x| x.0 == "Looks")
        };
        click("+ Add");
        assert!(open());
        assert!(click("Colour").is_none());
        assert!(open(), "a group closed the list");
        click("Search all effects…");
        assert!(open(), "the search closed the list");
        assert_eq!(click("Posterize").map(|k| k.name()), Some("Posterize"));
        assert!(!open());
    }

    /// Changing a value with keyframes makes one at the playhead.
    #[test]
    fn values_with_keyframes() {
        let mut fx = VideoFx::new(VideoFxType::Blur);
        let mut v = Values { fx: &mut fx, at: Some(2.0) };
        v.set(0, 3.0);
        assert!(v.fx.keys.is_empty() && v.get(0) == 3.0);
        v.fx.keys.insert(0, vec![Key { at: 0.0, v: 1.0, ease: crate::video::model::Ease::Linear }]);
        v.set(0, 5.0);
        v.at = Some(1.0);
        assert_eq!((v.fx.keys[&0].len(), v.get(0)), (2, 3.0));
    }
}
