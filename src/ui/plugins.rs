//! Plugin browser / picker: fuzzy search over every plugin (sub-plugins included), grouped
//! across formats, with instrument/effect filter, favorites, recents and keyboard control.

use crate::ui::HintExt as _;
use super::theme::*;
use crate::app::{App, KindFilter};
use crate::plugins::db::{format_rank, key_of, score, Entry};
use crate::plugins::{Format, PluginRef};
use crate::collab::common::{self, Common};
use egui::{Color32, Key, RichText, Sense, Ui};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PickerMode {
    Instruments,
    Effects,
}

pub enum Pick {
    Sampler,
    Plugin(PluginRef),
}

/// The Plugins tab of the sample editor: add effects to the chain.
pub fn panel(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Extra folders").color(pal::text_dim()).small());
        let r = ui.add(egui::TextEdit::singleline(&mut app.browser.extra_dir).hint_text("/path/one:/path/two").desired_width(220.0));
        if r.lost_focus() {
            rescan(app, false);
        }
    });
    ui.label(RichText::new("Click a plugin to add it to the effects chain.").small().color(pal::text_dim()));
    ui.separator();
    if let Some(Pick::Plugin(r)) = picker(app, ui, PickerMode::Effects, "editor_tab") {
        app.add_plugin(&r);
    }
}

pub fn rescan(app: &mut App, force: bool) {
    let extra: Vec<std::path::PathBuf> = app.browser.extra_dir.split(':').filter(|s| !s.is_empty()).map(Into::into).collect();
    app.browser.db.rescan(extra, force);
}

fn badge(f: Format) -> (Color32, &'static str) {
    match f {
        Format::Clap => (pal::good(), "CLAP"),
        Format::Vst3 => (pal::wave(), "VST3"),
        Format::Vst2 => (pal::warn(), "VST2"),
        Format::Lv2 => (pal::text_dim(), "LV2"),
        Format::Ladspa => (pal::text_dim(), "LADSPA"),
        Format::Jsfx => (pal::warn(), "JSFX"),
        Format::Builtin => (pal::accent(), "KARVUS"),
    }
}

fn common_id() -> egui::Id {
    egui::Id::NULL.with("plugins_everyone_has")
}

/// Who has which plugins, while in a session.
pub fn common(ctx: &egui::Context) -> Option<Arc<Common>> {
    ctx.data(|d| d.get_temp(common_id()))
}

/// Keep that up to date for the lists of plugins (once a frame).
pub fn set_common(ctx: &egui::Context, now: Option<Common>) {
    ctx.data_mut(|d| match now {
        Some(c) => {
            d.insert_temp(common_id(), Arc::new(c));
        }
        None => d.remove::<Arc<Common>>(common_id()),
    });
}

/// A plugin shown once, with every format it exists in.
struct Group {
    name: String,
    vendor: String,
    category: String,
    instrument: Option<bool>,
    refs: Vec<PluginRef>,
    score: i32,
    fav: bool,
    /// In a session: who lacks each of `refs` (empty: nobody).
    lack: Vec<String>,
}

impl Group {
    /// The versions that can be added, best first.
    fn usable(&self, strict: bool) -> impl Iterator<Item = &PluginRef> {
        self.refs.iter().zip(&self.lack).filter(move |(_, l)| !strict || l.is_empty()).map(|(r, _)| r)
    }

    fn sort(&mut self, common: Option<&Common>) {
        self.refs.sort_by_key(|r| format_rank(r.format));
        self.lack = self.refs.iter().map(|r| common.map_or(String::new(), |c| common::why(&c.lacking(r)))).collect();
    }

    /// Someone lacks it, in every format.
    fn lacked(&self) -> bool {
        !self.lack.is_empty() && self.lack.iter().all(|l| !l.is_empty())
    }
}

/// The menu with a tick for every kind of plugin (Karvus's own first). It stays open while
/// ticking.
fn formats_menu(ui: &mut Ui, hidden: &mut std::collections::HashSet<Format>) -> egui::Response {
    use egui::containers::menu;
    let text = RichText::new(if hidden.is_empty() { "Formats" } else { "Formats (some hidden)" }).small();
    let stay = menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let list = |ui: &mut Ui| {
        for f in std::iter::once(Format::Builtin).chain(Format::FILES) {
            let mut on = !hidden.contains(&f);
            let name = if f == Format::Builtin { "Karvus (built in)" } else { f.label() };
            if ui.checkbox(&mut on, name).changed() {
                if on { hidden.remove(&f) } else { hidden.insert(f) };
            }
        }
        ui.separator();
        if ui.add_enabled(!hidden.is_empty(), egui::Button::new("Show all")).clicked() {
            hidden.clear();
        }
    };
    if menu::is_in_menu(ui) { menu::SubMenuButton::new(text).config(stay).ui(ui, list).0 } else { menu::MenuButton::new(text).config(stay).ui(ui, list).0 }
}

/// Kinds of effects, and the words by which other makers' plugins tell theirs.
const KINDS: &[(&str, &[&str])] = &[
    ("Voice", &["voice", "vocal", "pitch", "formant", "vocoder", "deesser", "de-esser"]),
    ("Mixing", &["mixing", "eq", "equalizer", "dynamics", "compressor", "limiter", "gate", "mastering", "filter", "tools", "utility"]),
    ("Space", &["space", "reverb", "delay", "spatial"]),
    ("Modulation", &["modulation", "chorus", "flanger", "phaser", "tremolo"]),
    ("Glitch", &["glitch", "granular", "multi"]),
    ("Distortion", &["distortion", "drive", "saturation", "amp", "amplifier", "simulator"]),
    ("Lo-fi", &["lo-fi", "lofi", "tape", "vinyl", "bitcrusher"]),
    ("Spectral", &["spectral"]),
    ("Analysis", &["analysis", "analyzer", "analyser", "meter"]),
];

fn is_kind(kind: &str, category: &str) -> bool {
    let words = KINDS.iter().find(|k| k.0 == kind).map_or(&[][..], |k| k.1);
    category.split(|c: char| c.is_whitespace() || c == '|' || c == ',').any(|w| words.iter().any(|k| w.eq_ignore_ascii_case(k)))
}

/// The kinds, to click one (again: all). True when that changed.
fn kinds_row(ui: &mut Ui, now: &mut Option<&'static str>) -> bool {
    let before = *now;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for (k, _) in KINDS {
            let on = *now == Some(*k);
            if ui.selectable_label(on, RichText::new(*k).small()).hint("Show only effects of this kind; click again for all").clicked() {
                *now = (!on).then_some(*k);
            }
        }
    });
    *now != before
}

/// Searchable plugin list; returns what the user picked.
pub fn picker(app: &mut App, ui: &mut Ui, mode: PickerMode, id: &str) -> Option<Pick> {
    let mut pick = None;
    let mut shown: Vec<Format> = app.browser.hidden.iter().copied().collect();
    shown.sort_by_key(|f| f.label());
    if shown != app.prefs.hidden_formats {
        // (remembered, whichever picker it was changed in)
        app.prefs.hidden_formats = shown.clone();
        let mut s = crate::settings::get();
        s.hidden_formats = shown;
        if let Err(e) = crate::settings::save(&s) {
            app.status = format!("Could not save the settings: {e}");
        }
    }
    let everyone = common(ui.ctx());
    let strict = everyone.as_ref().is_some_and(|c| c.strict);
    let b = &mut app.browser;
    // ---- search row
    let search = ui.add(egui::TextEdit::singleline(&mut b.filter).hint_text("search name, vendor, type (reverb, synth, eq…)").desired_width(f32::INFINITY).id_salt(("plugin_search", id)));
    if !crate::ui::touch::used(ui.ctx()) && !search.has_focus() && ui.memory(|m| m.focused().is_none()) {
        search.request_focus();
    }
    if search.changed() {
        b.highlight = 0;
    }
    let kind = match mode {
        PickerMode::Instruments => &mut b.inst_kind,
        PickerMode::Effects => &mut b.fx_kind,
    };
    ui.horizontal(|ui| {
        for (k, l) in [(KindFilter::Instruments, "Instruments"), (KindFilter::Effects, "Effects"), (KindFilter::All, "All")] {
            if ui.selectable_label(*kind == k, l).clicked() {
                *kind = k;
                b.highlight = 0;
            }
        }
        ui.separator();
        formats_menu(ui, &mut b.hidden).hint("Which kinds of plugins the list shows");
        ui.toggle_value(&mut b.favorites_only, RichText::new("Favorites").small()).hint("Show favorites only");
    });
    let kind = *kind;
    if kind == KindFilter::Effects && kinds_row(ui, &mut b.fx_group) {
        b.highlight = 0;
    }
    let group = b.fx_group.filter(|_| kind == KindFilter::Effects);
    let (done, total, running) = b.db.progress();
    if running {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(format!("Scanning plugins {done}/{total}…")).small().color(pal::warn()));
        });
    }

    // ---- build groups
    let q = b.filter.clone();
    let favs = b.db.favorites.clone();
    let recent = b.db.recent.clone();
    let fav_only = b.favorites_only;
    let entries: Vec<Entry> = b.db.entries().to_vec();
    let mut groups: Vec<Group> = Vec::new();
    let mut index: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    for e in &entries {
        if b.hidden.contains(&e.r.format) {
            continue;
        }
        match (kind, e.instrument) {
            (KindFilter::Instruments, Some(false)) | (KindFilter::Effects, Some(true)) => continue,
            _ => {}
        }
        let Some(sc) = score(e, &q) else { continue };
        let k = (e.r.name.to_lowercase(), e.vendor.to_lowercase());
        let fav = favs.contains(&key_of(&e.r));
        match index.get(&k) {
            Some(&i) => {
                let g = &mut groups[i];
                g.refs.push(e.r.clone());
                g.score = g.score.max(sc);
                g.fav |= fav;
                if g.category.len() < e.category.len() {
                    g.category = e.category.clone();
                }
            }
            None => {
                index.insert(k, groups.len());
                groups.push(Group { name: e.r.name.clone(), vendor: e.vendor.clone(), category: e.category.clone(), instrument: e.instrument, refs: vec![e.r.clone()], score: sc, fav, lack: Vec::new() });
            }
        }
    }
    if fav_only {
        groups.retain(|g| g.fav);
    }
    if let Some(k) = group {
        groups.retain(|g| is_kind(k, &g.category));
    }
    for g in groups.iter_mut() {
        g.sort(everyone.as_deref());
    }
    let recent_rank = |g: &Group| g.refs.iter().filter_map(|r| recent.iter().position(|k| *k == key_of(r))).min().unwrap_or(usize::MAX);
    groups.sort_by(|a, b| {
        // (what not everyone in the session has comes last)
        a.lacked()
            .cmp(&b.lacked())
            .then(b.fav.cmp(&a.fav))
            .then(if q.is_empty() { recent_rank(a).cmp(&recent_rank(b)) } else { std::cmp::Ordering::Equal })
            .then(b.score.cmp(&a.score))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let builtin = !b.hidden.contains(&Format::Builtin) && mode == PickerMode::Instruments && kind != KindFilter::Effects && (q.is_empty() || "karvus sampler built-in sample".contains(&q.to_lowercase()) || "karvus sampler".split(' ').any(|w| q.to_lowercase().split_whitespace().all(|t| w.contains(t) || "karvus sampler built-in".contains(t))));
    let n_rows = groups.len() + builtin as usize;

    // ---- keyboard
    let (down, up, enter) = ui.input(|i| (i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowUp), i.key_pressed(Key::Enter)));
    let mut moved = false;
    if down && b.highlight + 1 < n_rows {
        b.highlight += 1;
        moved = true;
    }
    if up && b.highlight > 0 {
        b.highlight -= 1;
        moved = true;
    }
    b.highlight = b.highlight.min(n_rows.saturating_sub(1));
    let highlight = b.highlight;
    if everyone.is_some() {
        let n = groups.iter().filter(|g| g.lacked()).count();
        if n > 0 {
            ui.label(RichText::new(format!("{n} aren't on everyone's computer in this session{}", if strict { " and can't be added" } else { "" })).small().color(pal::text_dim()));
        }
    }
    ui.label(RichText::new(format!("{} plugins{}", groups.len(), if q.is_empty() { "" } else { " match" })).small().color(pal::text_dim()));

    let mut toggle_fav: Option<String> = None;
    egui::ScrollArea::vertical().id_salt(("plugin_list", id)).auto_shrink([false, true]).max_height(ui.available_height().max(200.0)).show(ui, |ui| {
        let mut row = 0usize;
        if builtin {
            let hl = highlight == row;
            // row click area sits below the row's own widgets (UiBuilder::sense)
            let resp = ui
                .scope_builder(egui::UiBuilder::new().id_salt(("pick_builtin", id)).sense(Sense::click()), |ui| {
                    egui::Frame::new().fill(if hl { pal::bg_raised() } else { Color32::TRANSPARENT }).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(4, 3)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            star(ui, true, pal::accent());
                            ui.label(RichText::new("Karvus Sampler").strong().color(pal::accent()));
                            ui.label(RichText::new("built-in · every pitch algorithm, root detection, flatten").small().color(pal::text_dim()));
                        });
                    });
                })
                .response;
            if hl && moved {
                resp.scroll_to_me(None);
            }
            if resp.clicked() || (hl && enter) {
                pick = Some(Pick::Sampler);
            }
            row += 1;
        }
        for g in groups.iter().take(400) {
            let hl = highlight == row;
            let off = g.usable(strict).next().is_none();
            let mut chosen: Option<PluginRef> = None;
            let resp = ui.scope_builder(egui::UiBuilder::new().id_salt(("pick_row", id, row)).sense(Sense::click()), |ui| {
            egui::Frame::new().fill(if hl { pal::bg_raised() } else { Color32::TRANSPARENT }).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(4, 3)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if star(ui, g.fav, if g.fav { pal::target() } else { pal::text_dim() }).hint("Favorite (favorites stay on top)").clicked() {
                        toggle_fav = Some(key_of(&g.refs[0]));
                    }
                    let col = match g.instrument {
                        Some(true) => pal::accent(),
                        Some(false) => pal::text(),
                        None => pal::text_dim(),
                    };
                    let col = if off { col.gamma_multiply(0.4) } else { col };
                    ui.label(RichText::new(&g.name).strong().color(col));
                    if !g.vendor.is_empty() {
                        ui.label(RichText::new(&g.vendor).small().color(pal::text_dim()));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        for (r, lack) in g.refs.iter().zip(&g.lack).rev() {
                            let (c, t) = badge(r.format);
                            let ok = !strict || lack.is_empty();
                            let c = if lack.is_empty() { c } else { c.gamma_multiply(0.4) };
                            let tip = if lack.is_empty() { format!("Load the {t} version\n{}", r.path.display()) } else { format!("{t}: {lack}") };
                            if ui.add(egui::Button::new(RichText::new(t).small().monospace().color(c)).small().frame(false)).hint(tip).clicked() && ok {
                                chosen = Some(r.clone());
                            }
                        }
                    });
                });
                if g.lacked() {
                    ui.label(RichText::new(&g.lack[0]).small().color(pal::warn()));
                } else if !g.category.is_empty() {
                    let tags: String = g.category.split_whitespace().filter(|t| !["stereo", "mono", "Stereo", "Mono", "Fx", "Instrument"].contains(t)).take(5).collect::<Vec<_>>().join(" · ");
                    if !tags.is_empty() {
                        ui.label(RichText::new(tags).small().color(pal::text_dim().gamma_multiply(0.8)));
                    }
                }
            });
            })
            .response;
            if hl && moved {
                resp.scroll_to_me(None);
            }
            if chosen.is_none() && (resp.clicked() || (hl && enter)) {
                chosen = g.usable(strict).next().cloned();
            }
            if let Some(r) = chosen {
                pick = Some(Pick::Plugin(r));
            }
            row += 1;
        }
        if groups.len() > 400 {
            ui.label(RichText::new(format!("… {} more, refine the search", groups.len() - 400)).small().color(pal::text_dim()));
        }
    });
    ui.horizontal(|ui| {
        if ui.small_button("Rescan").hint("Look for new plugins").clicked() {
            rescan(app, false);
        }
        if ui.small_button("Full rescan").hint("Describe every plugin again").clicked() {
            rescan(app, true);
        }
        ui.label(RichText::new("Up / Down + Enter to pick · click the star to favorite").small().color(pal::text_dim()));
    });
    quarantine(app, ui, id);
    if let Some(k) = toggle_fav {
        app.browser.db.toggle_favorite(&k);
    }
    if let Some(Pick::Plugin(r)) = &pick {
        app.browser.db.mark_used(r);
        app.browser.filter.clear();
    }
    pick
}

/// Plugins kept out of the list: ones that crashed Karvus (loading or opening their editor)
/// and ones that couldn't be described, each with why and Retry.
fn quarantine(app: &mut App, ui: &mut Ui, id: &str) {
    let bad = app.browser.db.failed();
    if bad.is_empty() {
        return;
    }
    let mut retry = None;
    egui::CollapsingHeader::new(RichText::new(format!("Not loadable ({})", bad.len())).small().color(pal::warn()))
        .id_salt(ui.scope_id().with(id).with("quarantine"))
        .show(ui, |ui| {
            ui.label(RichText::new("Hidden from the list. Retry describes the plugin again (in a separate process, so a crash can't take Karvus down).").small().color(pal::text_dim()));
            egui::ScrollArea::vertical().max_height(140.0).id_salt("quarantine_list").show(ui, |ui| {
                for (path, why) in &bad {
                    ui.horizontal(|ui| {
                        if ui.small_button("Retry").clicked() {
                            retry = Some(path.clone());
                        }
                        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
                        ui.label(RichText::new(name).small()).hint(path.as_str());
                        ui.add(egui::Label::new(RichText::new(why).small().color(pal::text_dim())).truncate());
                    });
                }
            });
        });
    if let Some(p) = retry {
        app.browser.db.retry(&p);
    }
}

/// Clickable star (painted: not every UI font has the glyph).
fn star(ui: &mut Ui, filled: bool, col: Color32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::click());
    let c = r.center();
    let pts: Vec<egui::Pos2> = (0..10)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
            let rad = if i % 2 == 0 { 7.0 } else { 3.0 };
            c + egui::vec2(a.cos(), a.sin()) * rad
        })
        .collect();
    let col = if resp.hovered() { pal::text() } else { col };
    if filled {
        // fill as triangles from the centre (the star isn't convex)
        for i in 0..10 {
            ui.painter().add(egui::Shape::convex_polygon(vec![c, pts[i], pts[(i + 1) % 10]], col, egui::Stroke::NONE));
        }
    } else {
        let mut closed = pts.clone();
        closed.push(pts[0]);
        ui.painter().add(egui::Shape::line(closed, egui::Stroke::new(lw(1.0), col)));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Pos2, RawInput};

    /// In a session, a version that everyone has is taken before one that someone lacks.
    #[test]
    fn plugins_not_everyone_has() {
        let r = |format| PluginRef { format, path: Default::default(), sub_id: None, name: "Verb".into() };
        let mut g = Group { name: "Verb".into(), vendor: String::new(), category: String::new(), instrument: None, refs: vec![r(Format::Vst2), r(Format::Clap)], score: 0, fav: false, lack: Vec::new() };
        g.sort(None);
        assert!(!g.lacked() && g.usable(true).count() == 2);
        let first = g.refs[0].format;
        let other = g.refs[1].clone();
        let entry = |r: &PluginRef| Entry { r: r.clone(), vendor: String::new(), category: String::new(), instrument: None };
        let mut c = Common { strict: true, ..Default::default() };
        let mut have = |l: &[Entry]| {
            c.people.insert(1, ("Mika".into(), Some(common::numbers_for_test(l))));
            g.sort(Some(&c));
            (g.lacked(), g.usable(true).next().map(|r| r.format), g.usable(false).count())
        };
        assert_eq!(have(&[entry(&other)]), (false, Some(other.format), 2));
        assert_eq!(have(&[]), (true, None, 2));
        assert_ne!(first, other.format);
    }

    /// Each effect of Karvus's own is found under one kind at least, and kinds of others by their words.
    #[test]
    fn effects_have_a_kind() {
        for d in crate::plugins::builtin::all().filter(|d| !d.instrument) {
            let c = format!("built-in {}", d.category);
            assert!(KINDS.iter().any(|k| is_kind(k.0, &c)), "{}: {c}", d.id);
        }
        assert!(is_kind("Space", "Fx|Reverb") && is_kind("Mixing", "audio-effect equalizer stereo") && !is_kind("Mixing", "Fx|Reverb"));
    }

    /// A click on a kind shows only that, the next one everything again.
    #[test]
    fn a_kind_by_click() {
        let ctx = egui::Context::default();
        let (mut now, mut t) = (None, 0.0);
        let mut step = |now: &mut Option<&'static str>, events: Vec<Event>| {
            t += 0.1;
            let mut changed = false;
            let input = RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(230.0, 300.0))), time: Some(t), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| changed |= kinds_row(ui, now));
            (out, changed)
        };
        step(&mut now, vec![]);
        let (out, _) = step(&mut now, vec![]);
        // all of them fit a narrow browser
        let at: Vec<(String, Pos2)> = out.shapes.iter().filter_map(|s| if let egui::Shape::Text(t) = &s.shape { Some((t.galley.text().to_string(), t.pos + t.galley.size() / 2.0)) } else { None }).collect();
        assert_eq!(at.len(), KINDS.len());
        assert!(at.iter().all(|a| a.1.x < 230.0), "{at:?}");
        let p = at.iter().find(|a| a.0 == "Space").unwrap().1;
        for want in [Some("Space"), None] {
            let press = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            step(&mut now, vec![Event::PointerMoved(p)]);
            step(&mut now, vec![press(true)]);
            assert!(step(&mut now, vec![press(false)]).1);
            assert_eq!(now, want);
        }
    }

    /// Several kinds can be ticked in one go (Karvus's own too): the menu stays open.
    #[test]
    fn formats_menu_stays_open() {
        let ctx = egui::Context::default();
        let mut hidden = std::collections::HashSet::new();
        let mut t = 0.0;
        let mut step = |hidden: &mut std::collections::HashSet<Format>, events: Vec<Event>| {
            t += 0.1;
            let input = RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 500.0))), time: Some(t), events, ..Default::default() };
            ctx.run_ui(input, |ui| {
                formats_menu(ui, hidden);
            })
        };
        fn find(s: &egui::Shape, label: &str) -> Option<Pos2> {
            match s {
                egui::Shape::Text(t) if t.galley.text().starts_with(label) => Some(t.pos + t.galley.size() / 2.0),
                egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, label)),
                _ => None,
            }
        }
        for label in ["Formats", "Karvus", "LADSPA", "VST2"] {
            step(&mut hidden, vec![]);
            let out = step(&mut hidden, vec![]);
            let p = out.shapes.iter().find_map(|s| find(&s.shape, label)).unwrap_or_else(|| panic!("no {label}: the menu closed"));
            let b = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            step(&mut hidden, vec![Event::PointerMoved(p), b(true)]);
            step(&mut hidden, vec![b(false)]);
        }
        assert_eq!(hidden, [Format::Builtin, Format::Ladspa, Format::Vst2].into());
    }
}
