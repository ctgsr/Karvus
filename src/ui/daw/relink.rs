//! Opening a project: when some of its files aren't where it says, a window asks for them
//! (one by one, or by looking through a folder) before anything is loaded.

use crate::app::App;
use crate::daw::relink::{found, Named, Relink, Source};
use crate::daw::{file, relink::Found};
use crate::ui::theme::*;
use crate::ui::{home_short, HintExt};
use egui::{Id, RichText, Ui};
use std::sync::atomic::Ordering;

/// Open a project or an autosave, first asking for files that are missing.
pub fn open(app: &mut App, source: Source) {
    app.relink = None;
    let missing = match &source {
        Source::Import(p) => crate::daw::exchange::veg::missing(p),
        s => file::missing(s.file()),
    };
    match missing {
        Ok(m) if !m.is_empty() => app.relink = Some(Relink::new(source, m)),
        // (a file that can't be read says so when it is loaded)
        _ => load(app, source, &Found::default()),
    }
}

fn load(app: &mut App, source: Source, found: &Found) {
    let list = |w: Vec<String>| w.join("; ");
    app.daw.status = Some(match source {
        Source::Import(p) => {
            app.daw.exchange_open = Some(crate::daw::exchange::OpenJob::start(&p, app.daw.engine.sample_rate(), found.clone()));
            return;
        }
        Source::Project(p) => match file::load_with(&mut app.daw, &p, found) {
            Ok(w) => {
                crate::recent::add(&p);
                match (w.is_empty(), found.is_empty()) {
                    (false, _) => format!("Opened with problems: {}", list(w)),
                    (_, true) => format!("Opened {}", p.display()),
                    _ => format!("Opened {}: save it to keep where its files are now", p.display()),
                }
            }
            Err(e) => format!("Open failed: {e:#}"),
        },
        Source::Autosave(a) => match file::recover(&mut app.daw, &a, found) {
            Ok(w) => {
                app.daw.recovered = Some(a.file.clone());
                if w.is_empty() { format!("Recovered “{}”: save it to keep it", a.name) } else { format!("Recovered “{}” with warnings: {}", a.name, list(w)) }
            }
            Err(e) => format!("Couldn't recover: {e:#}"),
        },
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Locate(usize),
    Clear(usize),
    Search,
    Stop,
    Open,
    Cancel,
}

pub fn dialog(app: &mut App, ui: &mut Ui) {
    if app.confirm.is_some() {
        return;
    }
    let Some(r) = &mut app.relink else { return };
    let Some(act) = window(r, ui) else { return };
    let home = r.source.project().and_then(|p| p.parent()).filter(|p| p.is_dir()).map(|p| p.to_path_buf());
    let picker = |title: &str| {
        let d = crate::ui::dialog::FileDialog::new().set_title(title);
        match &home {
            Some(h) => d.set_directory(h),
            None => d,
        }
    };
    match act {
        Act::Locate(i) => {
            let name = r.items[i].name();
            let mut d = picker(&format!("Find {name}"));
            if let Some((_, ext)) = name.rsplit_once('.') {
                d = d.add_filter(format!(".{ext} files"), &[ext, &ext.to_lowercase(), &ext.to_uppercase()]);
            }
            // (the window stays open behind the dialog, so the list is the same one)
            d.add_filter("All files", &["*"]).file_then(move |app, p| {
                if let Some(r) = app.relink.as_mut().filter(|r| r.items.get(i).is_some_and(|m| m.name() == name)) {
                    r.locate(i, p);
                }
            });
        }
        Act::Clear(i) => r.items[i].new = None,
        Act::Search => {
            picker("Folder to look for the missing files in").folder_then(|app, d| {
                if let Some(r) = &mut app.relink {
                    r.look_in(&d);
                }
            });
        }
        Act::Stop => r.search = None,
        Act::Open if r.ask_more() => r.note = "The files that were found use more that are missing.".into(),
        Act::Open => {
            if let Some(r) = app.relink.take() {
                let f = found(&r.items);
                load(app, r.source, &f);
            }
        }
        Act::Cancel => {
            app.relink = None;
            app.daw.status = Some("The project wasn't opened".into());
        }
    }
}

fn window(r: &mut Relink, ui: &mut Ui) -> Option<Act> {
    r.poll();
    let mut act = None;
    let name = match &r.source {
        Source::Project(p) | Source::Import(p) => p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        Source::Autosave(a) => a.name.clone(),
    };
    let room = ui.ctx().content_rect().size();
    let m = egui::Modal::new(Id::NULL.with("relink")).show(ui.ctx(), |ui| {
        ui.set_width((room.x - 60.0).clamp(240.0, 580.0));
        let n = r.items.len();
        ui.label(RichText::new("Some files can't be found").strong());
        ui.label(RichText::new(format!("“{name}” uses {} no longer where {} when it was saved.", if n == 1 { "a file that is".into() } else { format!("{n} files that are") }, if n == 1 { "it was" } else { "they were" })).color(pal::text_dim()));
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height((room.y - 260.0).clamp(60.0, 360.0)).auto_shrink([false, true]).show(ui, |ui| {
            for (i, m) in r.items.iter().enumerate() {
                ui.push_id(i, |ui| {
                    ui.horizontal(|ui| {
                        // (the buttons take their room first, long names what is left)
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Locate…").hint("Choose the file yourself. Others that are missing are taken from the same folder if they are there").clicked() {
                                act = Some(Act::Locate(i));
                            }
                            if m.new.is_some() && ui.button("Clear").hint("Not this file").clicked() {
                                act = Some(Act::Clear(i));
                            }
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                let old = match &m.named {
                                    Named::Path(p) => home_short(p),
                                    Named::Audio(n) => format!("{n}, audio in the project's files folder"),
                                    Named::State(n) => format!("{n}, plugin settings in the project's files folder"),
                                };
                                ui.add(egui::Label::new(RichText::new(m.name()).strong()).truncate()).hint(old);
                                let used = match m.used.as_slice() {
                                    [a] => a.clone(),
                                    [a, rest @ ..] => format!("{a} and {} more", rest.len()),
                                    [] => String::new(),
                                };
                                ui.add(egui::Label::new(RichText::new(used).small().color(pal::text_dim())).truncate()).hint(m.used.join("\n"));
                                match &m.new {
                                    Some(p) => ui.add(egui::Label::new(RichText::new(format!("Found: {}", home_short(p))).small().color(pal::primary())).truncate()).hint(p.display().to_string()),
                                    None => ui.label(RichText::new("Not found").small().color(pal::warn())),
                                };
                            });
                        });
                    });
                    ui.separator();
                });
            }
        });
        ui.horizontal_wrapped(|ui| match &r.search {
            Some(s) => {
                ui.spinner();
                ui.label(format!("Looking in {}… {} files", home_short(&s.root), s.seen.load(Ordering::Relaxed)));
                if ui.button("Stop").clicked() {
                    act = Some(Act::Stop);
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
            }
            None => {
                if ui.add_enabled(r.left() > 0, egui::Button::new("Search a folder…")).hint("Look for all missing files, by name, in a folder and the folders in it").clicked() {
                    act = Some(Act::Search);
                }
                ui.label(&r.note);
            }
        });
        ui.add_space(6.0);
        let left = r.left();
        if r.items.iter().any(|m| m.new.is_none() && matches!(m.named, Named::Audio(_))) {
            ui.label(RichText::new("Audio clips without their audio are left out of the opened project.").small().color(pal::warn()));
        }
        if left > 0 && matches!(r.source, Source::Import(_)) {
            ui.label(RichText::new("Clips without their file keep their place, silent or empty. The project asks for them again when you open it later.").small().color(pal::text_dim()));
        }
        ui.horizontal(|ui| {
            let text = match left {
                0 => "Open project",
                _ if left < n => "Open without the rest",
                _ => "Open without them",
            };
            if ui.add_enabled(r.search.is_none(), egui::Button::new(RichText::new(text).strong())).clicked() {
                act = Some(Act::Open);
            }
            if ui.button("Cancel").hint("Don't open the project").clicked() {
                act = Some(Act::Cancel);
            }
        });
    });
    // (a click beside the window doesn't throw away what was found)
    if act.is_none() && m.should_close() && !m.backdrop_response.clicked() {
        act = Some(Act::Cancel);
    }
    act
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::relink::Missing;
    use egui::{pos2, vec2, Event, PointerButton, RawInput, Rect};

    fn frame(ctx: &egui::Context, r: &mut Relink, size: egui::Vec2, events: Vec<Event>) -> (Option<Act>, Vec<(String, Rect)>) {
        let mut act = None;
        let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)), events, ..Default::default() };
        let out = ctx.run_ui(input, |ui| act = window(r, ui).or(act));
        fn walk(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match s {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut texts = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut texts));
        (act, texts)
    }

    fn click(ctx: &egui::Context, r: &mut Relink, size: egui::Vec2, text: &str) -> Option<Act> {
        for _ in 0..3 {
            frame(ctx, r, size, vec![]);
        }
        let texts = frame(ctx, r, size, vec![]).1;
        let pos = texts.iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("no {text:?} in {texts:?}")).1.center();
        assert!(Rect::from_min_size(pos2(0.0, 0.0), size).contains(pos), "{text} is off the screen");
        frame(ctx, r, size, vec![Event::PointerMoved(pos)]);
        [true, false].into_iter().find_map(|pressed| frame(ctx, r, size, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]).0)
    }

    /// Every button is reached in a small window with many files, and says what it does.
    #[test]
    fn asks_for_missing_files() {
        for size in [vec2(1280.0, 800.0), vec2(480.0, 360.0)] {
            let ctx = egui::Context::default();
            let long = "a_long_folder_name/".repeat(20);
            let items = (0..40).map(|i| Missing { named: Named::Path(format!("/{long}{i}.mp4").into()), used: vec!["Voice: Hello".into(), "Project bin".into()], new: None }).collect();
            let mut r = Relink::new(Source::Project("/p/song.karvus".into()), items);
            assert_eq!(click(&ctx, &mut r, size, "Locate…"), Some(Act::Locate(0)));
            assert_eq!(click(&ctx, &mut r, size, "Search a folder…"), Some(Act::Search));
            assert_eq!(click(&ctx, &mut r, size, "Open without them"), Some(Act::Open));
            r.items[0].new = Some(format!("/{long}new/0.mp4").into());
            assert_eq!(click(&ctx, &mut r, size, "Clear"), Some(Act::Clear(0)));
            assert_eq!(click(&ctx, &mut r, size, "Open without the rest"), Some(Act::Open));
            r.items.iter_mut().for_each(|m| m.new = Some("/x".into()));
            assert_eq!(click(&ctx, &mut r, size, "Open project"), Some(Act::Open));
            assert_eq!(click(&ctx, &mut r, size, "Cancel"), Some(Act::Cancel));
            // beside the window: nothing happens
            let at = pos2(2.0, 2.0);
            for pressed in [true, false] {
                assert_eq!(frame(&ctx, &mut r, size, vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() }]).0, None);
            }
            let esc = Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
            assert_eq!(frame(&ctx, &mut r, size, vec![esc]).0, Some(Act::Cancel));
        }
    }
}
