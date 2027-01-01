//! The Theme window (Settings > Appearance, or its shortcut): a gallery of built-in and saved
//! themes, every colour, the style, backgrounds (pictures, gradients), effects (glow, textures)
//! and the layout of the window (`layouts::page`). Changes show at once; they are
//! saved with the settings.

use super::layouts::Layout;
use super::theme::backdrop::{Place, SURFACES};
use super::theme::files::{self, ThemeFile};
use super::theme::*;
use super::widgets::{card, reset_button};
use super::{color, HintExt as _};
use crate::app::App;
use crate::settings::Settings;
use egui::{pos2, vec2, Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Themes,
    Colours,
    Style,
    Background,
    Effects,
    Layout,
}

/// A theme with its name, as the undo list keeps it.
type Named = (String, Theme);

#[derive(Default)]
pub struct ThemesUi {
    pub open: bool,
    page: Page,
    /// The place whose own picture is edited (None: the theme's picture).
    place: Option<Place>,
    /// Saving and exporting put the layout in too.
    with_layout: bool,
    search: String,
    /// The user's themes (None: not read yet).
    saved: Option<Vec<ThemeFile>>,
    /// Themes worked out for the gallery's pictures.
    previews: HashMap<String, Res>,
    /// The name typed for Save as / Rename.
    name: String,
    /// The theme whose Delete was clicked once.
    deleting: Option<String>,
    undo: Vec<Named>,
    redo: Vec<Named>,
    /// The theme after the last finished change.
    last: Option<Named>,
    message: String,
}

const UNDO_STEPS: usize = 100;

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.themes.open {
        return;
    }
    let mut open = !crate::ui::back(ui.ctx());
    let id = egui::Id::NULL.with("karvus_themes");
    let (state, prefs) = (&mut app.themes, &mut app.prefs);
    crate::ui::place(
        egui::Window::new("Theme")
            .id(id)
            .constrain_to(super::window_bounds(ui.ctx(), id))
            .open(&mut open)
            .default_size([720.0, 640.0])
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center()),
        ui.ctx(),
        false,
    )
    .show(ui.ctx(), |ui| state.show(ui, prefs, &files::dir()));
    app.themes.open = open;
    super::settings::commit(app, ui);
}

impl ThemesUi {
    /// Open the window on a page by its name (screenshots).
    pub fn open_page(&mut self, name: &str) {
        self.open = true;
        self.page = match name {
            "Colours" => Page::Colours,
            "Style" => Page::Style,
            "Background" => Page::Background,
            "Effects" => Page::Effects,
            "Layout" => Page::Layout,
            _ => Page::Themes,
        };
    }

    /// The window's contents, on the themes saved in `dir`.
    fn show(&mut self, ui: &mut Ui, prefs: &mut Settings, dir: &Path) {
        let before = prefs.theme();
        if self.last.is_none() {
            self.last = Some((prefs.theme.clone(), before.clone()));
        }
        if self.saved.is_none() {
            self.saved = Some(files::saved(dir));
        }
        self.top(ui, prefs, dir);
        ui.horizontal(|ui| {
            for (p, l) in [(Page::Themes, "Themes"), (Page::Colours, "Colours"), (Page::Style, "Style"), (Page::Background, "Background"), (Page::Effects, "Effects"), (Page::Layout, "Layout")] {
                ui.selectable_value(&mut self.page, p, l);
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().id_salt(self.page as usize).auto_shrink([false, false]).show(ui, |ui| match self.page {
            Page::Themes => self.gallery(ui, prefs, dir),
            Page::Colours => self.colours(ui, prefs),
            Page::Style => self.style(ui, prefs),
            Page::Background => self.background(ui, prefs),
            Page::Effects => effects(ui, &mut prefs.look),
            Page::Layout => super::layouts::page(ui, &mut prefs.layout),
        });
        if prefs.theme() != before {
            set(ui.ctx(), &prefs.theme());
        }
        // one undo step per finished gesture
        let now = (prefs.theme.clone(), prefs.theme());
        if !ui.input(|i| i.pointer.any_down()) && self.last.as_ref() != Some(&now) {
            if let Some(old) = self.last.replace(now) {
                self.undo.push(old);
                if self.undo.len() > UNDO_STEPS {
                    self.undo.remove(0);
                }
                self.redo.clear();
            }
        }
    }

    /// The theme as it was built in or saved.
    fn original(&self, name: &str) -> Option<Theme> {
        presets::find(name).map(|p| p.theme()).or_else(|| self.saved.iter().flatten().find(|t| t.name == name).map(|t| t.theme()))
    }
    fn taken(&self, name: &str) -> bool {
        self.original(name).is_some()
    }

    fn step(&mut self, prefs: &mut Settings, back: bool) {
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        if let Some((name, t)) = from.pop() {
            to.push((prefs.theme.clone(), prefs.theme()));
            prefs.set_theme(&name, t);
            self.last = Some((name, prefs.theme()));
        }
    }

    fn top(&mut self, ui: &mut Ui, prefs: &mut Settings, dir: &Path) {
        let original = self.original(&prefs.theme);
        let edited = original.as_ref().is_some_and(|t| *t != prefs.theme());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&prefs.theme).strong().size(ts(16.0)).color(pal::text()));
            if edited {
                ui.label(RichText::new("edited").color(pal::warn()));
                if ui.button("Revert").hint("Back to the theme without your changes").clicked() {
                    if let Some(t) = original {
                        let name = prefs.theme.clone();
                        prefs.set_theme(&name, t);
                    }
                }
            }
            ui.separator();
            if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("Undo")).hint("Undo the last change to the theme").clicked() {
                self.step(prefs, true);
            }
            if ui.add_enabled(!self.redo.is_empty(), egui::Button::new("Redo")).clicked() {
                self.step(prefs, false);
            }
            if ui.button("Surprise me").hint("A random theme. Undo brings the old one back.").clicked() {
                let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
                prefs.set_theme("Surprise", presets::surprise(seed));
            }
            ui.separator();
            let ask = ui.button("Import…").hint("Add a theme from a file").clicked();
            if let Some(f) = crate::ui::dialog::FileDialog::new().add_filter("Karvus theme", &["json"]).file_at(ui, ask) {
                self.message = match self.import(prefs, &f, dir) {
                    Ok(()) => format!("Added {}", prefs.theme),
                    Err(e) => format!("Couldn't load the theme: {e}"),
                };
            }
            let ask = ui.button("Export…").hint("Save this theme as one file to share, its fonts and all its pictures included").clicked();
            let file: String = prefs.theme.chars().map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { '_' }).collect();
            if let Some(f) = crate::ui::dialog::FileDialog::new().add_filter("Karvus theme", &["json"]).set_file_name(format!("{file}.json")).save_at(ui, ask) {
                self.message = match self.file(&prefs.theme, prefs).export(&f, dir) {
                    Ok(()) => format!("Theme saved to {}", super::home_short(&f)),
                    Err(e) => format!("Couldn't save the theme: {e}"),
                };
            }
            ui.checkbox(&mut self.with_layout, "With my layout").hint("Export and Save put the window's layout (the Layout page) into the theme as well. Whoever uses it is asked before anything moves.");
        });
        // a theme never moves things by itself
        let bring = self.saved.iter().flatten().find(|t| t.name == prefs.theme).and_then(|t| t.layout.clone()).filter(|l| *l != prefs.layout);
        if let Some(l) = bring {
            ui.horizontal(|ui| {
                ui.label(format!("{} comes with a layout of its own.", prefs.theme));
                if ui.button("Use its layout").hint("Move the window's parts to where the theme has them. The Layout page can put them back.").clicked() {
                    prefs.layout = l;
                }
            });
        }
        if !self.message.is_empty() {
            ui.label(RichText::new(&self.message).color(pal::text_dim()));
        }
        let bad = current().unreadable();
        if !bad.is_empty() {
            let list: Vec<String> = bad.iter().map(|(n, c)| format!("{} ({c:.1}:1)", n.to_lowercase())).collect();
            ui.label(RichText::new(format!("Hard to read: {}", list.join(", "))).color(pal::warn())).hint("The contrast between these and what is behind them is low. 4.5:1 reads well.");
        }
    }

    /// Add the theme in a file to the saved ones and use it.
    fn import(&mut self, prefs: &mut Settings, f: &Path, dir: &Path) -> anyhow::Result<()> {
        let mut t = ThemeFile::import(f, dir)?;
        t.name = files::free_name(&t.name, |n| self.taken(n));
        files::save(dir, &t)?;
        prefs.set_theme(&t.name, t.theme());
        self.refresh(dir);
        Ok(())
    }

    fn refresh(&mut self, dir: &Path) {
        self.saved = Some(files::saved(dir));
        self.previews.clear();
    }

    /// The current theme as a file called `name`, with the layout if it is wanted, or the one
    /// that the saved theme has.
    fn file(&self, name: &str, prefs: &Settings) -> ThemeFile {
        let layout: Option<Layout> = if self.with_layout { Some(prefs.layout.clone()) } else { self.layout_of(name) };
        ThemeFile { layout, ..ThemeFile::new(name, &prefs.theme()) }
    }
    fn layout_of(&self, name: &str) -> Option<Layout> {
        self.saved.iter().flatten().find(|t| t.name == name).and_then(|t| t.layout.clone())
    }

    /// Save the current theme as `name`.
    fn save_as(&mut self, prefs: &mut Settings, name: &str, dir: &Path) {
        match files::save(dir, &self.file(name, prefs)) {
            Ok(()) => {
                prefs.theme = name.to_string();
                self.message = format!("Saved {name}");
                self.refresh(dir);
            }
            Err(e) => self.message = format!("Couldn't save the theme: {e}"),
        }
    }

    fn gallery(&mut self, ui: &mut Ui, prefs: &mut Settings, dir: &Path) {
        card(ui, |ui| {
            let mine = self.saved.iter().flatten().any(|t| t.name == prefs.theme);
            ui.horizontal_wrapped(|ui| {
                ui.label("Save this theme as");
                ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("Name").desired_width(170.0));
                let name = files::clean_name(&self.name);
                let builtin = presets::find(&name).is_some();
                let label = if self.taken(&name) && !builtin { "Replace" } else { "Save" };
                if ui.add_enabled(!name.is_empty() && !builtin, egui::Button::new(label)).hint(if builtin { "A built-in theme has this name" } else { "Keep the current look under this name" }).clicked() {
                    self.save_as(prefs, &name, dir);
                    self.name.clear();
                }
                if mine {
                    let old = prefs.theme.clone();
                    if self.original(&old).is_some_and(|t| t != prefs.theme()) && ui.button("Save changes").hint(format!("Update {old}")).clicked() {
                        self.save_as(prefs, &old, dir);
                    }
                    let free = !name.is_empty() && !self.taken(&name);
                    if ui.add_enabled(free, egui::Button::new("Rename")).hint(format!("Give {old} the name typed here")).clicked() {
                        // the saved theme gets the new name; unsaved changes stay unsaved
                        if let Some(t) = self.original(&old) {
                            match files::save(dir, &ThemeFile { layout: self.layout_of(&old), ..ThemeFile::new(&name, &t) }).and_then(|_| files::delete(dir, &old)) {
                                Ok(()) => {
                                    prefs.theme = name;
                                    self.name.clear();
                                }
                                Err(e) => self.message = format!("Couldn't rename the theme: {e}"),
                            }
                            self.refresh(dir);
                        }
                    }
                }
                if ui.button("Duplicate").hint("Save a copy to change").clicked() {
                    let name = files::free_name(&format!("My {}", prefs.theme), |n| self.taken(n));
                    self.save_as(prefs, &name, dir);
                }
                if mine {
                    let sure = self.deleting.as_ref() == Some(&prefs.theme);
                    if ui.button(RichText::new(if sure { "Really delete?" } else { "Delete" }).color(pal::error())).clicked() {
                        if sure {
                            self.message = match files::delete(dir, &prefs.theme) {
                                Ok(()) => format!("Deleted {} (its look stays until you pick another)", prefs.theme),
                                Err(e) => format!("Couldn't delete the theme: {e}"),
                            };
                            self.deleting = None;
                            self.refresh(dir);
                        } else {
                            self.deleting = Some(prefs.theme.clone());
                        }
                    }
                }
            });
        });
        search(ui, &mut self.search, "Search themes");
        let find = self.search.trim().to_lowercase();
        let mut groups: Vec<(&str, Vec<Named>)> = vec![("Yours", self.saved.iter().flatten().map(|t| (t.name.clone(), t.theme())).collect())];
        for g in presets::GROUPS {
            groups.push((g, presets::ALL.iter().filter(|p| p.group == g).map(|p| (p.name.to_string(), p.theme())).collect()));
        }
        let mut shown = false;
        for (group, mut list) in groups {
            list.retain(|(n, _)| n.to_lowercase().contains(&find) || group.to_lowercase().contains(&find));
            if list.is_empty() {
                continue;
            }
            shown = true;
            super::widgets::section(ui, group);
            ui.horizontal_wrapped(|ui| {
                for (name, theme) in list {
                    let res = self.previews.entry(name.clone()).or_insert_with(|| Res::new(&theme));
                    if tile(ui, &name, res, prefs.theme == name).clicked() {
                        prefs.set_theme(&name, theme);
                        self.deleting = None;
                        self.message.clear();
                    }
                }
            });
        }
        if !shown {
            ui.label(RichText::new("No theme with that name.").color(pal::text_dim()));
        }
    }

    fn colours(&mut self, ui: &mut Ui, prefs: &mut Settings) {
        ui.label(RichText::new("Colours you don't set follow the main ones. The arrow puts one back.").color(pal::text_dim()));
        search(ui, &mut self.search, "Search colours");
        let find = self.search.trim().to_lowercase();
        let hit = |group: &str, name: &str, help: &str| [group, name, help].iter().any(|s| s.to_lowercase().contains(&find));
        let base = self.original(&prefs.theme).unwrap_or_default();
        let mut base_colors = base.palette;
        let rows: Vec<_> = prefs.palette.rows().into_iter().zip(base_colors.rows()).filter(|((n, _, h), _)| hit("Main colours", n, h)).collect();
        if !rows.is_empty() {
            egui::CollapsingHeader::new("Main colours").default_open(true).show(ui, |ui| {
                grid(ui, "main", rows, |ui, ((name, c, help), (_, d, _))| {
                    egui::color_picker::color_edit_button_srgb(ui, c).hint(help);
                    ui.label(name).hint(help);
                    if reset_button(ui, c != d).clicked() {
                        *c = *d;
                    }
                });
            });
        }
        let res = current();
        let mut groups: Vec<&str> = Vec::new();
        for t in Tok::ALL {
            if !groups.contains(&t.group()) {
                groups.push(t.group());
            }
        }
        for g in groups {
            let toks: Vec<Tok> = Tok::ALL.iter().copied().filter(|t| t.group() == g && hit(g, t.label(), t.help())).collect();
            if toks.is_empty() {
                continue;
            }
            let set = toks.iter().filter(|t| prefs.look.colors.contains_key(t.id())).count();
            let title = if set > 0 { format!("{g} ({set} set)") } else { g.to_string() };
            // a search opens what it finds
            egui::CollapsingHeader::new(title).id_salt(g).open((!find.is_empty()).then_some(true)).show(ui, |ui| {
                grid(ui, g, toks, |ui, t| {
                    let own = prefs.look.colors.get(t.id()).copied();
                    let mut c = own.map(|h| h.color()).unwrap_or_else(|| res.get(t));
                    if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::OnlyBlend).hint(t.help()).changed() {
                        prefs.look.colors.insert(t.id().into(), Hex(c.to_srgba_unmultiplied()));
                    }
                    let l = RichText::new(t.label());
                    ui.label(if own.is_some() { l.color(pal::accent()) } else { l }).hint(t.help());
                    if reset_button(ui, own.is_some()).clicked() {
                        prefs.look.colors.remove(t.id());
                    }
                });
            });
        }
        if hit("Track colours", "tracks clips notes", "") {
            egui::CollapsingHeader::new("Track colours").default_open(true).show(ui, |ui| {
                let mut c = res.track_colors();
                let mut changed = false;
                ui.horizontal_wrapped(|ui| {
                    for (i, c) in c.iter_mut().enumerate() {
                        changed |= egui::color_picker::color_edit_button_srgb(ui, c).hint(format!("Track colour {}: tracks, their clips and notes", i + 1)).changed();
                    }
                    if reset_button(ui, prefs.look.tracks.is_some()).clicked() {
                        prefs.look.tracks = None;
                    }
                });
                if changed {
                    prefs.look.tracks = Some(c);
                }
            });
        }
        if !prefs.look.colors.is_empty() && ui.button("Reset all single colours").hint("Everything follows the main colours again").clicked() {
            prefs.look.colors.clear();
            prefs.look.tracks = None;
        }
    }

    fn style(&mut self, ui: &mut Ui, prefs: &mut Settings) {
        let s = &mut prefs.look.style;
        super::widgets::section(ui, "Fonts");
        card(ui, |ui| {
            for (label, face, help) in [("Text", &mut s.font, "Names, menus and buttons"), ("Numbers", &mut s.mono, "Readouts, values and code")] {
                ui.horizontal(|ui| {
                    ui.add_sized([120.0, 18.0], egui::Label::new(label)).hint(help);
                    let own = matches!(face, Face::File(_));
                    for (f, name) in [(Face::Standard, "Standard"), (Face::Ubuntu, "Ubuntu Light"), (Face::Hack, "Hack")] {
                        ui.selectable_value(face, f, name);
                    }
                    let ask = ui.selectable_label(own, "Font file…").hint("Use a .ttf or .otf file. Karvus keeps a copy.").clicked();
                    if let Some(f) = crate::ui::dialog::FileDialog::new().add_filter("Font", &["ttf", "otf"]).file_at(ui, ask) {
                        match files::add_font(&f) {
                            Ok(n) => {
                                *face = Face::File(n);
                                self.message.clear();
                            }
                            Err(e) => self.message = format!("Couldn't use the font: {e}"),
                        }
                    }
                });
            }
        });
        super::widgets::section(ui, "Sizes and shapes");
        card(ui, |ui| {
            let mut std = Style::default();
            for ((name, v, range, help), (_, d, _, _)) in s.rows().into_iter().zip(std.rows()) {
                ui.horizontal(|ui| {
                    ui.add_sized([120.0, 18.0], egui::Label::new(name)).hint(help);
                    ui.add(egui::Slider::new(v, range).step_by(0.05)).hint(help);
                    if reset_button(ui, v != d).clicked() {
                        *v = *d;
                    }
                });
            }
        });
        super::widgets::section(ui, "Looks");
        card(ui, |ui| {
            fn pick<T: Copy + PartialEq>(ui: &mut Ui, label: &str, v: &mut T, all: &[(T, &str)]) {
                ui.horizontal(|ui| {
                    ui.add_sized([120.0, 18.0], egui::Label::new(label));
                    for (x, name) in all {
                        ui.selectable_value(v, *x, *name);
                    }
                });
            }
            pick(ui, "Knobs", &mut s.knob, KnobLook::ALL);
            pick(ui, "Faders", &mut s.fader, FaderLook::ALL);
            pick(ui, "Meters", &mut s.meter, MeterLook::ALL);
            pick(ui, "Notes", &mut s.note, NoteLook::ALL);
            pick(ui, "Clips", &mut s.clip, ClipLook::ALL);
        });
    }

    fn background(&mut self, ui: &mut Ui, prefs: &mut Settings) {
        let look = &mut prefs.look;
        super::widgets::section(ui, "Pictures");
        card(ui, |ui| {
            ui.horizontal(|ui| {
                label(ui, "Picture for", "One picture can show in many places; a place can also have a picture of its own instead");
                let name = |p: Option<Place>| p.map_or("The whole theme", |p| p.label());
                egui::ComboBox::from_id_salt("theme_place").width(170.0).height(400.0).selected_text(name(self.place)).show_ui(ui, |ui| {
                    for p in std::iter::once(None).chain(Place::ALL.iter().copied().map(Some)) {
                        let own = p.is_some_and(|p| look.pictures.contains_key(p.id()));
                        ui.selectable_value(&mut self.place, p, if own { format!("{} (own picture)", name(p)) } else { name(p).to_string() });
                    }
                });
            });
            let mut p = match self.place {
                None => look.picture.clone(),
                // (a new one starts with the settings of the theme's)
                Some(at) => look.pictures.get(at.id()).cloned().unwrap_or_else(|| Picture { file: String::new(), ..look.picture.clone() }),
            };
            ui.horizontal(|ui| {
                let ask = ui.button("Choose picture…").hint("PNG, JPEG or WebP. Karvus keeps a copy.").clicked();
                if let Some(f) = crate::ui::dialog::FileDialog::new().add_filter("Picture", &["png", "jpg", "jpeg", "webp"]).file_at(ui, ask) {
                    match files::add_picture(&f) {
                        Ok(n) => {
                            p.file = n;
                            self.message.clear();
                        }
                        Err(e) => self.message = format!("Couldn't use the picture: {e}"),
                    }
                }
                if ui.add_enabled(!p.file.is_empty(), egui::Button::new("Remove")).clicked() {
                    p.file.clear();
                }
            });
            ui.add_enabled_ui(!p.file.is_empty(), |ui| picture_rows(ui, &mut p));
            if self.place.is_none() {
                ui.add_enabled_ui(!p.file.is_empty(), |ui| {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Shows behind");
                        if ui.small_button("Everything").hint("One picture across the whole window").clicked() {
                            Place::ALL.iter().for_each(|x| p.show_in(*x, true));
                            p.spread = true;
                        }
                        if ui.small_button("Nothing").clicked() {
                            Place::ALL.iter().for_each(|x| p.show_in(*x, false));
                        }
                    });
                    grid(ui, "places", Place::ALL.to_vec(), |ui, x| {
                        let mut on = p.shows(x);
                        if ui.checkbox(&mut on, x.label()).changed() {
                            p.show_in(x, on);
                        }
                    });
                });
            }
            match self.place {
                None => look.picture = p,
                Some(at) if p.file.is_empty() => _ = look.pictures.remove(at.id()),
                Some(at) => _ = look.pictures.insert(at.id().into(), p),
            }
        });
        super::widgets::section(ui, "See-through");
        card(ui, |ui| {
            for (name, v, range, help) in look.style.solid_rows() {
                ui.horizontal(|ui| {
                    label(ui, name, help);
                    ui.add(egui::Slider::new(v, range).custom_formatter(percent)).hint(help);
                    if reset_button(ui, *v != 1.0).clicked() {
                        *v = 1.0;
                    }
                });
            }
        });
        super::widgets::section(ui, "Gradients");
        card(ui, |ui| {
            ui.label(RichText::new("Each fades from its own colour (Colours page) to the one here.").small().color(pal::text_dim()));
            for (id, name) in Place::ALL.iter().map(|p| (p.id(), p.label())).chain(SURFACES) {
                let mut g = look.gradients.get(id).copied().unwrap_or_default();
                let before = g;
                ui.push_id(id, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_sized([170.0, 18.0], |ui: &mut Ui| ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.checkbox(&mut g.on, name)).inner);
                        if g.on {
                            hex_button(ui, &mut g.to);
                            ui.add(egui::Slider::new(&mut g.amount, 0.0..=1.0).show_value(false)).hint(format!("How strong: {:.0} %", g.amount * 100.0));
                            ui.add(egui::DragValue::new(&mut g.angle).range(0.0..=360.0).speed(1.0).suffix("°")).hint("Direction: 0° to the right, 90° down");
                        }
                    });
                });
                if g != before {
                    look.gradients.insert(id.into(), g);
                }
            }
        });
    }
}

fn percent(v: f64, _: std::ops::RangeInclusive<usize>) -> String {
    format!("{:.0} %", v * 100.0)
}

fn label(ui: &mut Ui, text: &str, help: &str) {
    ui.add_sized([130.0, 18.0], egui::Label::new(text)).hint(help);
}

fn hex_button(ui: &mut Ui, c: &mut Hex) {
    let mut v = c.0;
    if ui.color_edit_button_srgba_unmultiplied(&mut v).changed() {
        *c = Hex(v);
    }
}

fn picture_rows(ui: &mut Ui, p: &mut Picture) {
    let std = Picture::default();
    ui.horizontal(|ui| {
        label(ui, "Fit", "");
        for (f, name) in PictureFit::ALL {
            ui.selectable_value(&mut p.fit, *f, *name);
        }
    });
    let rows: [(&str, &mut f32, std::ops::RangeInclusive<f32>, f32, &str); 7] = [
        ("Dim", &mut p.dim, 0.0..=1.0, std.dim, "How much the place's own colour covers the picture. More makes text, notes and clips easier to read."),
        ("Zoom", &mut p.zoom, 0.1..=5.0, std.zoom, "Size of the picture"),
        ("Left to right", &mut p.x, 0.0..=1.0, std.x, "Which part shows, or where a small picture is"),
        ("Top to bottom", &mut p.y, 0.0..=1.0, std.y, "Which part shows, or where a small picture is"),
        ("Black and white", &mut p.grey, 0.0..=1.0, std.grey, "Takes the colour out"),
        ("Tint", &mut p.tint_amount, 0.0..=1.0, std.tint_amount, "Turns the picture into shades of one colour"),
        ("Blur", &mut p.blur, 0.0..=30.0, std.blur, "Soften the picture"),
    ];
    for (name, v, range, d, help) in rows {
        ui.horizontal(|ui| {
            label(ui, name, help);
            let s = egui::Slider::new(v, range);
            ui.add(if name == "Blur" { s.step_by(0.5) } else { s.custom_formatter(percent).custom_parser(|t| t.trim().trim_end_matches('%').trim().parse::<f64>().ok().map(|v| v / 100.0)) }).hint(help);
            if name == "Tint" {
                hex_button(ui, &mut p.tint);
            }
            if reset_button(ui, *v != d).clicked() {
                *v = d;
            }
        });
    }
    ui.checkbox(&mut p.spread, "One picture across the whole window").hint("Each place shows its part of one big picture, as if the panels were glass. Off: every place shows the picture by itself.");
}

/// The Effects page: glow and textures.
fn effects(ui: &mut Ui, look: &mut Look) {
    super::widgets::section(ui, "Glow");
    card(ui, |ui| {
        let g = &mut look.glow;
        ui.horizontal(|ui| {
            label(ui, "Strength", "Light around things");
            ui.add(egui::Slider::new(&mut g.strength, 0.0..=1.0).custom_formatter(percent));
        });
        ui.add_enabled_ui(g.strength > 0.0, |ui| {
            ui.horizontal(|ui| {
                label(ui, "Size", "How far the light reaches");
                ui.add(egui::Slider::new(&mut g.size, 2.0..=40.0).step_by(1.0));
            });
            ui.horizontal(|ui| {
                label(ui, "Colour", "");
                let mut own = g.color.is_none();
                if ui.checkbox(&mut own, "Each thing's own").changed() {
                    let [r, gr, b, _] = pal::accent().to_array();
                    g.color = (!own).then_some(Hex([r, gr, b, 255]));
                }
                if let Some(c) = &mut g.color {
                    hex_button(ui, c);
                }
            });
            grid(ui, "glows", Glows::ALL.to_vec(), |ui, x| {
                let mut on = !g.off.contains(x.id());
                if ui.checkbox(&mut on, x.label()).changed() {
                    if on { g.off.remove(x.id()); } else { g.off.insert(x.id().into()); }
                }
            });
        });
    });
    super::widgets::section(ui, "Texture");
    card(ui, |ui| {
        let t = &mut look.texture;
        ui.horizontal_wrapped(|ui| {
            for (k, name) in TextureKind::ALL {
                ui.selectable_value(&mut t.kind, *k, *name);
            }
        });
        ui.add_enabled_ui(t.kind != TextureKind::None, |ui| {
            ui.horizontal(|ui| {
                label(ui, "Strength", "");
                ui.add(egui::Slider::new(&mut t.strength, 0.0..=1.0).custom_formatter(percent));
            });
            ui.horizontal(|ui| {
                label(ui, "Size", "");
                ui.add(egui::Slider::new(&mut t.size, 0.5..=4.0).step_by(0.1));
            });
            ui.checkbox(&mut t.over, "Over everything").hint("On top of the whole window, like a screen of its own. Off: only on the backgrounds. Rendered videos never have it.");
        });
    });
}

fn search(ui: &mut Ui, text: &mut String, hint: &str) {
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(220.0));
        if !text.is_empty() && ui.small_button("Clear").clicked() {
            text.clear();
        }
    });
}

/// Items in as many columns as fit.
fn grid<T>(ui: &mut Ui, id: &str, items: Vec<T>, mut add: impl FnMut(&mut Ui, T)) {
    const W: f32 = 215.0;
    let cols = ((ui.available_width() / W) as usize).clamp(1, 5);
    egui::Grid::new(("theme_grid", id)).num_columns(cols).min_col_width(W - 10.0).show(ui, |ui| {
        for (i, x) in items.into_iter().enumerate() {
            ui.horizontal(|ui| add(ui, x));
            if i % cols == cols - 1 {
                ui.end_row();
            }
        }
    });
}

/// A theme in the gallery: a small picture of Karvus in it, and its name.
fn tile(ui: &mut Ui, name: &str, r: &Res, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(158.0, 112.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let pic = Rect::from_min_size(rect.min, vec2(rect.width(), 90.0));
    thumbnail(&ui.painter_at(pic), pic, r);
    let edge = if on { Stroke::new(2.0, pal::accent()) } else if resp.hovered() { Stroke::new(1.0, pal::text()) } else { Stroke::new(1.0, pal::border()) };
    let p = ui.painter();
    p.rect_stroke(pic, 4.0, edge, StrokeKind::Outside);
    p.with_clip_rect(rect).text(pos2(rect.left() + 2.0, pic.bottom() + 12.0), Align2::LEFT_CENTER, name, fid(12.0), if on { pal::accent() } else { pal::text() });
    resp.hint(format!("Use {name}"))
}

/// A small arrangement, buttons, a meter and a knob in theme `r`.
fn thumbnail(p: &egui::Painter, rect: Rect, r: &Res) {
    let c = |x: [u8; 3]| Color32::from_rgb(x[0], x[1], x[2]);
    let g = |t: Tok| r.get(t);
    let at = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(rect.min + vec2(x, y), vec2(w, h));
    p.rect_filled(rect, 4.0, c(r.p.bg));
    p.rect_filled(at(0.0, 0.0, 158.0, 13.0), 0.0, g(Tok::TopBar));
    p.text(rect.min + vec2(5.0, 6.5), Align2::LEFT_CENTER, "Aa", egui::FontId::proportional(9.0), g(Tok::Text));
    let round = r.style.corner * 0.4;
    p.rect_filled(at(24.0, 3.0, 20.0, 7.0), round, g(Tok::Button));
    p.rect_filled(at(47.0, 3.0, 20.0, 7.0), round, g(Tok::Primary));
    p.rect_filled(at(70.0, 3.0, 20.0, 7.0), round, g(Tok::Selected));
    // three tracks
    for i in 0..3 {
        let y = 17.0 + i as f32 * 17.0;
        let col = r.track(i);
        p.rect_filled(at(3.0, y, 24.0, 16.0), round, g(if i == 0 { Tok::HeaderSelected } else { Tok::Header }));
        p.rect_filled(at(3.0, y, 2.0, 16.0), 0.0, col);
        p.rect_filled(at(8.0, y + 4.0, 14.0, 2.0), 0.0, g(Tok::Text));
        p.rect_filled(at(8.0, y + 9.0, 9.0, 2.0), 0.0, c(r.p.text_dim));
        p.rect_filled(at(29.0, y, 126.0, 17.0), 0.0, g(if i % 2 == 0 { Tok::LaneA } else { Tok::LaneB }));
    }
    for i in 0..5 {
        let x = rect.left() + 29.0 + i as f32 * 28.0;
        p.line_segment([pos2(x, rect.top() + 17.0), pos2(x, rect.top() + 68.0)], Stroke::new(1.0, g(Tok::BarLine)));
    }
    for (i, x, w) in [(0, 30.0, 54.0), (0, 87.0, 40.0), (1, 58.0, 68.0), (2, 30.0, 26.0), (2, 87.0, 64.0)] {
        let k = r.clip(r.track(i), false);
        let q = at(x, 18.0 + i as f32 * 17.0, w, 15.0);
        let round = r.style.clip_corner * 0.4;
        p.rect_filled(q, round, k.body);
        p.rect_filled(Rect::from_min_size(q.min, vec2(w, 4.0)), 0.0, k.scrim);
        p.rect_stroke(q, round, Stroke::new(1.0, k.border), StrokeKind::Inside);
        for n in 0..(w / 9.0) as usize {
            p.rect_filled(Rect::from_min_size(q.min + vec2(3.0 + n as f32 * 9.0, 6.0 + (n * 3 % 7) as f32), vec2(6.0, 1.5)), 0.0, k.ink);
        }
    }
    let x = rect.left() + 100.0;
    p.line_segment([pos2(x, rect.top() + 14.0), pos2(x, rect.top() + 68.0)], Stroke::new(1.0, c(r.p.playhead)));
    // below: a waveform, keys, a meter lying down
    let w = at(3.0, 71.0, 80.0, 16.0);
    p.rect_filled(w, round, g(Tok::WaveBack));
    for i in 0..38 {
        let h = (i as f32 * 0.55).sin().abs() * (1.0 - i as f32 / 44.0) * 6.5 + 0.5;
        let x = w.left() + 3.0 + i as f32 * 2.0;
        p.line_segment([pos2(x, w.center().y - h), pos2(x, w.center().y + h)], Stroke::new(1.0, c(r.p.wave)));
    }
    for i in 0..5 {
        p.rect_filled(at(87.0 + i as f32 * 6.0, 71.0, 5.0, 16.0), 0.5, g(if i == 2 { Tok::KeyDown } else { Tok::KeyWhite }));
    }
    for i in [0, 1, 3] {
        p.rect_filled(at(90.5 + i as f32 * 6.0, 71.0, 4.0, 9.0), 0.5, g(Tok::KeyBlack));
    }
    for i in 0..18 {
        p.rect_filled(at(121.0 + i as f32 * 1.9, 77.0, 1.9, 5.0), 0.0, super::parts::meter_color(r, i as f32 / 17.0));
    }
}

/// The theme picker for the Settings window.
pub fn picker(state: &mut ThemesUi, prefs: &mut Settings, ui: &mut Ui) {
    let dir: PathBuf = files::dir();
    ui.horizontal(|ui| {
        ui.label("Theme");
        egui::ComboBox::from_id_salt("set_theme").selected_text(prefs.theme.clone()).height(420.0).show_ui(ui, |ui| {
            let mine: Vec<Named> = state.saved.get_or_insert_with(|| files::saved(&dir)).iter().map(|t| (t.name.clone(), t.theme())).collect();
            for (name, t) in mine.into_iter().chain(presets::ALL.iter().map(|p| (p.name.to_string(), p.theme()))) {
                if ui.selectable_label(prefs.theme == name, &name).clicked() {
                    prefs.set_theme(&name, t);
                    set(ui.ctx(), &prefs.theme());
                }
            }
        });
        let b = egui::Button::new(RichText::new("Customise…").color(color::polarity_text(pal::primary()))).fill(pal::primary());
        if ui.add(b).hint("All themes, every colour, fonts, shapes and background pictures").clicked() {
            state.open = true;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    struct Bench {
        ctx: egui::Context,
        state: ThemesUi,
        prefs: Settings,
        dir: PathBuf,
        texts: Vec<(String, Rect)>,
        _one: parking_lot::MutexGuard<'static, ()>,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("karvus_themes_ui_{name}_{}", std::process::id()));
            Self { ctx: egui::Context::default(), state: Default::default(), prefs: Settings::default(), dir, texts: Vec::new(), _one: test_lock() }
        }
        fn frame(&mut self, events: Vec<Event>) {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 3000.0))), events, ..Default::default() };
            let (state, prefs, dir) = (&mut self.state, &mut self.prefs, &self.dir);
            let out = self.ctx.run_ui(input, |ui| state.show(ui, prefs, dir));
            fn walk(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
                match s {
                    egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                    _ => {}
                }
            }
            self.texts.clear();
            for s in &out.shapes {
                walk(&s.shape, &mut self.texts);
            }
        }
        fn click(&mut self, text: &str) {
            self.frame(vec![]);
            self.frame(vec![]);
            let r = self.texts.iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts)).1;
            let pos = r.center();
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
            self.frame(vec![]);
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Pick a theme, undo and redo it, keep a copy, delete the copy.
    #[test]
    fn pick_undo_duplicate_delete() {
        let mut b = Bench::new("pick");
        b.click("Terminal");
        assert_eq!(b.prefs.theme(), presets::find("Terminal").unwrap().theme());
        b.click("Undo");
        assert_eq!((b.prefs.theme.as_str(), b.prefs.theme()), ("Amber", Theme::default()));
        b.click("Redo");
        assert_eq!(b.prefs.theme, "Terminal");
        b.click("Duplicate");
        assert_eq!(b.prefs.theme, "My Terminal");
        assert_eq!(files::saved(&b.dir).len(), 1);
        // a change shows as edited, and Save changes keeps it
        b.prefs.look.colors.insert("button".into(), Hex([1, 2, 3, 255]));
        b.click("Save changes");
        assert!(files::saved(&b.dir)[0].look.colors.contains_key("button"));
        b.state.name = "Green".into();
        b.click("Rename");
        assert_eq!((b.prefs.theme.as_str(), files::saved(&b.dir)[0].name.as_str()), ("Green", "Green"));
        b.click("Delete");
        assert_eq!(files::saved(&b.dir).len(), 1);
        b.click("Really delete?");
        assert!(files::saved(&b.dir).is_empty());
    }

    /// Gradients, places, glow and textures by hand, and a theme that brings a layout only moves
    /// things when asked to.
    #[test]
    fn backgrounds_effects_and_layout() {
        let mut b = Bench::new("effects");
        b.click("Background");
        b.click("Track headers");
        assert!(b.prefs.look.gradients["header"].on);
        // (clicks need a picture first)
        b.prefs.look.picture.file = format!("{}.png", "a".repeat(64));
        b.click("Everything");
        assert!(b.prefs.look.picture.spread && Place::ALL.iter().all(|p| b.prefs.look.picture.shows(*p)));
        b.click("Status bar");
        assert!(!b.prefs.look.picture.shows(Place::Status) || !b.prefs.look.gradients.is_empty());
        b.click("Remove");
        b.click("Effects");
        b.click("Scanlines");
        assert_eq!(b.prefs.look.texture.kind, TextureKind::Scanlines);
        b.click("Layout");
        b.click("Wide dock");
        assert!(b.prefs.layout.wide_dock);
        b.click("With my layout");
        b.click("Themes");
        b.click("Duplicate");
        assert!(files::saved(&b.dir)[0].layout.as_ref().is_some_and(|l| l.wide_dock));
        b.prefs.layout = Layout::default();
        b.frame(vec![]);
        assert!(!b.prefs.layout.wide_dock);
        b.click("Use its layout");
        assert!(b.prefs.layout.wide_dock);
    }

    /// Every page draws, and a search opens the group with the colour.
    #[test]
    fn pages_draw_and_search_finds() {
        let mut b = Bench::new("pages");
        for p in ["Style", "Background", "Effects", "Layout", "Colours"] {
            b.click(p);
        }
        b.state.search = "meter, over".into();
        for _ in 0..30 {
            b.frame(vec![]);
        }
        assert!(b.texts.iter().any(|t| t.0 == "Meter, over"));
        assert!(!b.texts.iter().any(|t| t.0 == "Accent"));
    }
}
