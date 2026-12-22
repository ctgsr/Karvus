//! Plugin browser / picker: fuzzy search over every plugin (sub-plugins included), grouped
//! across formats, with instrument/effect filter, favorites, recents and keyboard control.

use crate::ui::HintExt as _;
use super::theme::*;
use crate::app::{App, KindFilter};
use crate::plugins::db::{format_rank, key_of, score, Entry};
use crate::plugins::{Format, PluginRef};
use egui::{Color32, Key, RichText, Sense, Ui};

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
        Format::Builtin => (pal::accent(), "KARVUS"),
    }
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
}

/// Searchable plugin list; returns what the user picked.
pub fn picker(app: &mut App, ui: &mut Ui, mode: PickerMode, id: &str) -> Option<Pick> {
    let mut pick = None;
    let b = &mut app.browser;
    // ---- search row
    let search = ui.add(egui::TextEdit::singleline(&mut b.filter).hint_text("search name, vendor, type (reverb, synth, eq…)").desired_width(f32::INFINITY).id_salt(("plugin_search", id)));
    if !search.has_focus() && ui.memory(|m| m.focused().is_none()) {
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
        ui.toggle_value(&mut b.show_clap, RichText::new("CLAP").small());
        ui.toggle_value(&mut b.show_vst3, RichText::new("VST3").small());
        ui.toggle_value(&mut b.show_vst2, RichText::new("VST2").small());
        ui.toggle_value(&mut b.favorites_only, RichText::new("Favorites").small()).hint("Show favorites only");
    });
    let kind = *kind;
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
    let (show_clap, show_vst3, show_vst2, fav_only) = (b.show_clap, b.show_vst3, b.show_vst2, b.favorites_only);
    let entries: Vec<Entry> = b.db.entries().to_vec();
    let mut groups: Vec<Group> = Vec::new();
    let mut index: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    for e in &entries {
        let shown = match e.r.format {
            Format::Clap => show_clap,
            Format::Vst3 => show_vst3,
            Format::Vst2 => show_vst2,
            Format::Builtin => true,
        };
        if !shown {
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
                groups.push(Group { name: e.r.name.clone(), vendor: e.vendor.clone(), category: e.category.clone(), instrument: e.instrument, refs: vec![e.r.clone()], score: sc, fav });
            }
        }
    }
    if fav_only {
        groups.retain(|g| g.fav);
    }
    for g in groups.iter_mut() {
        g.refs.sort_by_key(|r| format_rank(r.format));
    }
    let recent_rank = |g: &Group| g.refs.iter().filter_map(|r| recent.iter().position(|k| *k == key_of(r))).min().unwrap_or(usize::MAX);
    groups.sort_by(|a, b| {
        b.fav
            .cmp(&a.fav)
            .then(if q.is_empty() { recent_rank(a).cmp(&recent_rank(b)) } else { std::cmp::Ordering::Equal })
            .then(b.score.cmp(&a.score))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let builtin = mode == PickerMode::Instruments && kind != KindFilter::Effects && (q.is_empty() || "karvus sampler built-in sample".contains(&q.to_lowercase()) || "karvus sampler".split(' ').any(|w| q.to_lowercase().split_whitespace().all(|t| w.contains(t) || "karvus sampler built-in".contains(t))));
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
                    ui.label(RichText::new(&g.name).strong().color(col));
                    if !g.vendor.is_empty() {
                        ui.label(RichText::new(&g.vendor).small().color(pal::text_dim()));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        for r in g.refs.iter().rev() {
                            let (c, t) = badge(r.format);
                            if ui.add(egui::Button::new(RichText::new(t).small().monospace().color(c)).small().frame(false)).hint(format!("Load the {t} version\n{}", r.path.display())).clicked() {
                                chosen = Some(r.clone());
                            }
                        }
                    });
                });
                if !g.category.is_empty() {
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
                chosen = Some(g.refs[0].clone());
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
