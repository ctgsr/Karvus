//! The layout for phones. Everything that is used all the time is at the bottom, where the
//! thumbs are, and nothing is on top:
//!
//! - lowest, in every mode: the menu, undo, play / stop / record, the place in the song
//! - over it the pages (down the left side when the phone lies on its side)
//! - the song, with what a keyboard would do under it; a page opens under the song, or to the
//!   right of it on a phone on its side, with a line between them to drag, or takes the whole
//!   screen (the notes do)
//! - the picture of the video is no page: switched on, it stays over whatever else is open
//!
//! The pages are the panels of the desktop (`daw::panel_body`), so whatever is added there is
//! here too.

use super::shortcuts::Cmd;
use super::theme::*;
use super::touch::{self, Hold};
use super::HintExt as _;
use crate::app::{App, Mode};
use crate::daw::project::ClipData;
use crate::daw::{DawState, Page, Win};
use egui::{vec2, Button, Margin, Panel, RichText, ScrollArea, Ui};
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

/// Is the phone layout in use? (Worked out once a frame.)
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Before each frame. A tablet is large enough for the desktop's layout, but has fingers too.
pub fn input(ctx: &egui::Context, raw: &mut egui::RawInput) {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| std::env::var_os("KARVUS_PHONE").is_some());
    let small = raw.screen_rect.unwrap_or_else(|| ctx.viewport_rect()).size().min_elem() < 600.0;
    ON.store(asked || (cfg!(target_os = "android") && small), Ordering::Relaxed);
    if asked || cfg!(target_os = "android") {
        touch::input(ctx, raw);
    }
}

/// What the bar shows; the rest is under More.
const MAIN: [(Page, &str); 6] = [(Page::Song, "Song"), (Page::Win(Win::PianoRoll), "Notes"), (Page::Keys, "Keys"), (Page::Win(Win::Instrument), "Sound"), (Page::Win(Win::Mixer), "Mixer"), (Page::Files, "Files")];
const MORE: [(Page, &str); 9] = [
    (Page::Track, "Track"),
    (Page::Win(Win::Devices), "Effects"),
    (Page::Win(Win::Automation), "Automation"),
    (Page::Win(Win::Patterns), "Patterns"),
    (Page::Win(Win::Session), "Session"),
    (Page::Win(Win::Video), "Video"),
    (Page::Win(Win::Render), "Render"),
    (Page::Win(Win::Multiplayer), "Multiplayer"),
    (Page::Win(Win::Chat), "Chat"),
];

fn title(p: Page) -> &'static str {
    MAIN.iter().chain(&MORE).find(|m| m.0 == p).map_or("", |m| m.1)
}

/// Pages that need the whole screen, until told otherwise; the others open under the song.
fn full_by_default(p: Page) -> bool {
    matches!(p, Page::Win(Win::PianoRoll | Win::Automation | Win::Session | Win::Video | Win::Render | Win::Multiplayer))
}

/// A row of tools: it wraps in the desktop's layout; on a phone it is one long row, for a view
/// that scrolls sideways.
pub fn row<R>(ui: &mut Ui, body: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    if on() { ui.horizontal(body) } else { ui.horizontal_wrapped(body) }
}

fn margin(x: i8, y: i8) -> Margin {
    Margin::symmetric(x, y)
}

#[derive(Clone, Copy, PartialEq)]
enum Sign {
    Undo,
    Redo,
    Stop,
    Play,
    Pause,
    Rec,
}

/// A button of the transport, with its sign painted (the font has none of them).
fn sign(ui: &mut Ui, s: Sign, w: f32, on: bool, enabled: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 40.0), if enabled { egui::Sense::click() } else { egui::Sense::hover() });
    let fill = match s {
        Sign::Rec if on => pal::record(),
        _ if on => pal::accent(),
        _ => pal::bg_raised(),
    };
    let p = ui.painter();
    p.rect_filled(r, cr(5.0), if resp.is_pointer_button_down_on() { fill.gamma_multiply(1.4) } else { fill });
    let col = if on { super::color::polarity_text(fill) } else if s == Sign::Rec { pal::record_text() } else { pal::text() };
    let col = if enabled { col } else { col.gamma_multiply(0.3) };
    let c = r.center();
    match s {
        Sign::Stop => _ = p.rect_filled(egui::Rect::from_center_size(c, vec2(13.0, 13.0)), 1.0, col),
        Sign::Play => _ = p.add(egui::Shape::convex_polygon(vec![c + vec2(-6.0, -9.0), c + vec2(9.0, 0.0), c + vec2(-6.0, 9.0)], col, egui::Stroke::NONE)),
        Sign::Pause => {
            for x in [-4.5, 4.5] {
                p.rect_filled(egui::Rect::from_center_size(c + vec2(x, 0.0), vec2(5.0, 16.0)), 1.0, col);
            }
        }
        Sign::Rec => _ = p.circle_filled(c, 7.5, col),
        Sign::Undo | Sign::Redo => {
            // three quarters of a circle, and a head on its end
            let k = if s == Sign::Undo { 1.0 } else { -1.0 };
            let at = |a: f32| c + vec2(-a.cos() * 7.0 * k, -a.sin() * 7.0 + 1.0);
            let pen = egui::Stroke::new(2.0, col);
            p.add(egui::Shape::line((0..=20).map(|i| at(0.35 + i as f32 / 20.0 * 3.6)).collect(), pen));
            let e = at(0.35);
            p.add(egui::Shape::convex_polygon(vec![e + vec2(-4.5 * k, -5.0), e + vec2(4.0 * k, -0.5), e + vec2(-4.5 * k, 4.0)], col, egui::Stroke::NONE));
        }
    }
    resp
}

/// The lowest row, in every mode, and over it (with "…") the tempo, loop, snap and volume.
fn transport(app: &mut App, ui: &mut Ui) {
    let more = egui::Id::NULL.with("phone_more_transport");
    let mut open = ui.data(|d| d.get_temp::<bool>(more)).unwrap_or(false);
    let editor = app.mode == Mode::Editor;
    backdrop::panel(ui, Panel::bottom("phone_transport").resizable(false).exact_size(48.0), backdrop::Place::Top, pal::top_bar(), margin(6, 4), |ui| {
        let full = ui.available_rect_before_wrap();
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut part = |x0: f32, x1: f32, body: &mut dyn FnMut(&mut Ui)| {
            let r = egui::Rect::from_x_y_ranges(x0..=x1, full.y_range());
            ui.scope_builder(egui::UiBuilder::new().id_salt(x0 as i32).max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| body(ui)).response.rect.right()
        };
        let left = part(full.left(), full.right(), &mut |ui| {
            let b = Button::new(RichText::new("Menu").size(ts(13.0))).min_size(vec2(46.0, 40.0));
            egui::containers::menu::MenuButton::from_button(b).ui(ui, |ui| menu(app, ui));
            let (undo, redo) = if editor { (!app.undo.is_empty(), !app.redo.is_empty()) } else { (app.daw.can_undo(), app.daw.can_redo()) };
            if sign(ui, Sign::Undo, 34.0, false, undo).hint("Undo").clicked() {
                super::shortcuts::ask(Cmd::Undo);
            }
            if sign(ui, Sign::Redo, 34.0, false, redo).hint("Redo").clicked() {
                super::shortcuts::ask(Cmd::Redo);
            }
        });
        // in the middle, where there is room for that
        let w = if editor { 116.0 } else { 160.0 };
        let x = (full.center().x - w / 2.0).max(left + 10.0);
        part(x, full.right(), &mut |ui| {
            let playing = if editor { app.is_playing() } else { app.daw.engine.shared.is_playing() };
            if sign(ui, Sign::Stop, 44.0, false, true).hint("Stop: back to where playback started; again: back to the start").clicked() {
                if editor { app.stop() } else { app.daw.stop() }
            }
            if sign(ui, if playing { Sign::Pause } else { Sign::Play }, 64.0, playing, true).hint("Play / pause").clicked() {
                super::shortcuts::ask(Cmd::Play);
            }
            if !editor && sign(ui, Sign::Rec, 44.0, app.daw.recording.is_some() || app.daw.midi_take.is_some(), true).hint("Record: the armed track, or what is played on the keys").clicked() {
                app.daw.record();
            }
        });
        let r = egui::Rect::from_min_max(egui::pos2(x + w, full.top()), full.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
            if ui.add(Button::new("…").selected(open).min_size(vec2(30.0, 40.0))).hint("Tempo, loop, snap, volume").clicked() {
                open = !open;
            }
            if !editor {
                let beats = app.daw.position_beats();
                let tempo = app.daw.project.tempo();
                let (bar, start) = tempo.bar_at(beats);
                let beat = ((beats - start) * tempo.sig(beats).1 as f64 / 4.0 + 1e-9).floor() as i64 + 1;
                ui.label(RichText::new(format!("{}.{beat}", bar + 1)).monospace().size(ts(15.0)).color(pal::accent()));
            }
        });
    });
    if open {
        backdrop::panel(ui, Panel::bottom("phone_transport_more").resizable(false), backdrop::Place::Top, pal::bg(), margin(6, 3), |ui| {
            ScrollArea::horizontal().id_salt("phone_transport").show(ui, |ui| match app.mode {
                Mode::Editor => super::layout::transport(app, ui),
                _ => _ = ui.horizontal(|ui| super::daw::transport_parts(app, ui, &["loop", "tempo", "snap", "master", "bar", "position"])),
            });
        });
    }
    ui.data_mut(|d| d.insert_temp(more, open));
}

fn menu(app: &mut App, ui: &mut Ui) {
    for (m, l) in [(Mode::Daw, "DAW"), (Mode::Video, "Video"), (Mode::Editor, "Sample editor")] {
        if ui.add(Button::new(RichText::new(l).strong()).selected(app.mode == m)).clicked() {
            app.mode = m;
            ui.close();
        }
    }
    ui.separator();
    match app.mode {
        Mode::Daw => super::daw::menus(app, ui),
        Mode::Video => super::film::menus(app, ui),
        Mode::Editor => super::layout::menus(app, ui),
    }
    ui.separator();
    if ui.button("Find sounds").clicked() {
        app.finder.open = true;
        ui.close();
    }
    #[cfg(target_os = "android")]
    if ui.button("Rotate the screen").clicked() {
        crate::android::rotate();
        ui.close();
    }
    if ui.button("Settings").clicked() {
        app.settings_open = true;
        ui.close();
    }
    if ui.button("About Karvus").clicked() {
        app.about_open = true;
        ui.close();
    }
}

/// The bar with the pages.
fn pages(app: &mut App, ui: &mut Ui, wide: bool) {
    let page = app.daw.windows.page.unwrap_or_default();
    let n = MAIN.len() as f32 + 1.0;
    let gap = 3.0;
    ui.spacing_mut().item_spacing = vec2(gap, gap);
    let room = ui.available_size();
    let size = if wide { vec2(room.x, ((room.y - gap * (n - 1.0)) / n).clamp(30.0, 60.0)) } else { vec2((room.x - gap * (n - 1.0)) / n, 44.0) };
    let one = |text: RichText, on: bool| Button::new(text.size(ts(12.5))).selected(on).min_size(size).truncate();
    let mut go = None;
    let mut body = |ui: &mut Ui| {
        for (p, l) in MAIN {
            if ui.add_sized(size, one(RichText::new(l), p == page)).clicked() {
                go = Some(p);
            }
        }
        let news = app.daw.collab.as_ref().map_or(0, |c| c.knocks.len() + c.unread);
        let other = MORE.iter().find(|m| m.0 == page);
        let text = match other {
            // (its name is over the page)
            Some(_) => RichText::new("More"),
            None if news > 0 => RichText::new(format!("More ({news})")).color(pal::accent()),
            None => RichText::new("More"),
        };
        egui::containers::menu::MenuButton::from_button(one(text, other.is_some())).ui(ui, |ui| {
            let mut on = pinned(&app.daw, ui);
            if ui.add(Button::new(RichText::new("Video picture").size(ts(14.0))).selected(on).min_size(vec2(130.0, 0.0))).hint("Keep the video's picture on screen, next to everything else").clicked() {
                on = !on;
                pin(ui, on);
                ui.close();
            }
            for (p, l) in MORE {
                if p == Page::Win(Win::Chat) && app.daw.collab.is_none() {
                    continue;
                }
                if ui.add(Button::new(RichText::new(l).size(ts(14.0))).selected(p == page).min_size(vec2(130.0, 0.0))).clicked() {
                    go = Some(p);
                    ui.close();
                }
            }
        });
    };
    if wide {
        ui.vertical(&mut body);
    } else {
        ui.horizontal(&mut body);
    }
    if let Some(p) = go {
        open(app, p);
    }
}

fn open(app: &mut App, p: Page) {
    match p {
        Page::Win(w) => app.daw.show(w),
        p => app.daw.windows.page = Some(p),
    }
}

/// What a keyboard would do, in the arrangement and the piano roll. True when "With song" was
/// tapped (offered with `half`).
fn edit_row(app: &mut App, ui: &mut Ui, notes: bool, half: bool) -> bool {
    let mut turn = false;
    let clip = app.daw.selected_clip.filter(|_| !notes);
    let any = if notes { app.daw.selected_notes_mut().is_some_and(|n| n.iter().any(|n| n.selected)) } else { !app.daw.selected_clips().is_empty() };
    ScrollArea::horizontal().id_salt("phone_edit").show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let size = vec2(0.0, 30.0);
            let mut h = touch::hold();
            let was = h;
            let switch = |ui: &mut Ui, on: &mut bool, l: &str, help: &str| {
                if ui.add(Button::new(l).selected(*on).min_size(size)).hint(help).clicked() {
                    *on = !*on;
                }
            };
            switch(ui, &mut h.select, "Select", "Drag a box around things to select them; drag something to copy it");
            if notes {
                switch(ui, &mut h.draw, "Draw", "Drag on empty ground to draw long notes (off: that moves the view; a tap adds a note either way)");
            }
            switch(ui, &mut h.free, "No snap", "Off the grid; tapping adds to the selection");
            if h.select && !was.select {
                h.draw = false;
            } else if h.draw && !was.draw {
                h.select = false;
            }
            touch::set_hold(h);
            ui.separator();
            if let Some(c) = clip {
                if ui.add(Button::new(RichText::new("Edit").strong()).min_size(size)).hint("Open the clip (or tap it twice)").clicked() {
                    super::daw::arrange::open_clip_in_editor(app, c);
                }
            }
            // (what needs a selection comes with one)
            for (c, l, needs) in [(Cmd::Delete, "Delete", true), (Cmd::Duplicate, "Duplicate", true), (Cmd::Copy, "Copy", true), (Cmd::Cut, "Cut", true), (Cmd::Paste, "Paste", false), (Cmd::Split, "Split", true), (Cmd::SelectAll, "All", false), (Cmd::Deselect, "None", true)] {
                if (needs && !any) || (notes && matches!(c, Cmd::Split)) {
                    continue;
                }
                if ui.add(Button::new(l).min_size(size)).hint(c.label()).clicked() {
                    super::shortcuts::ask(c);
                }
            }
            // (no line with the page's name there: a phone on its side is low)
            if half {
                ui.separator();
                turn = ui.add(Button::new("With song").min_size(size)).hint("Show the notes together with the song").clicked();
            }
        });
    });
    turn
}

/// The last message, for a few seconds, or what the button under the finger does.
pub fn message(app: &App, ui: &mut Ui) {
    let msg = if app.mode == Mode::Editor { app.status.clone() } else { app.daw.status.clone().unwrap_or_else(|| app.status.clone()) };
    let id = egui::Id::NULL.with("phone_message");
    let now = ui.input(|i| i.time);
    let (last, since) = ui.data(|d| d.get_temp::<(String, f64)>(id)).unwrap_or_default();
    let since = if last == msg { since } else { now };
    ui.data_mut(|d| d.insert_temp(id, (msg.clone(), since)));
    let left = since + 6.0 - now;
    let hint = super::current_hint(ui.ctx());
    if hint.is_none() && (msg.is_empty() || left <= 0.0) {
        return;
    }
    if hint.is_none() {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(left.max(0.05)));
    }
    // (over the page: nothing jumps when it comes and goes)
    let text = hint.unwrap_or(msg);
    let r = ui.ctx().content_rect();
    egui::Area::new(id).order(egui::Order::Tooltip).interactable(false).pivot(egui::Align2::CENTER_BOTTOM).fixed_pos(r.center_bottom() - vec2(0.0, if r.width() > r.height() { 92.0 } else { 140.0 })).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_max_width(r.width() - 40.0);
            // (one line: it is only there for a moment)
            ui.add(egui::Label::new(text).truncate());
        });
    });
}

/// Back, or Escape: close what lies on top, then go back to the song. False when there is
/// nothing left to go back from.
fn back(app: &mut App) -> bool {
    for open in [&mut app.settings_open, &mut app.themes.open, &mut app.about_open, &mut app.finder.open, &mut app.raw.open] {
        if std::mem::take(open) {
            return true;
        }
    }
    if app.mode != Mode::Daw {
        app.mode = Mode::Daw;
        return true;
    }
    app.daw.windows.page.replace(Page::Song) != Some(Page::Song)
}

/// The song; for pictures of the layout the page named in KARVUS_PAGE, as in the bar.
fn first_page() -> Page {
    let name = std::env::var("KARVUS_PAGE").unwrap_or_default();
    MAIN.iter().chain(&MORE).find(|p| p.1 == name).map_or(if name == "Preview" { Page::Win(Win::Preview) } else { Page::Song }, |p| p.0)
}

/// Every frame, before the pages of any mode.
pub fn begin(app: &mut App, ui: &mut Ui) {
    let page = app.daw.windows.page.get_or_insert_with(first_page);
    // (Escape in a text field or with a menu open is theirs)
    let theirs = ui.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ui.ctx());
    let song = app.mode == Mode::Daw && *page == Page::Song;
    if !theirs && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        let went = back(app);
        if went {
            ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        }
        #[cfg(target_os = "android")]
        if !went && song {
            crate::android::to_back();
        }
    }
    let _ = song;
    let s = ui.spacing_mut();
    s.interact_size.y = s.interact_size.y.max(26.0);
    transport(app, ui);
    #[cfg(target_os = "android")]
    if crate::android::tilted() {
        let r = ui.ctx().content_rect();
        egui::Area::new(egui::Id::NULL.with("phone_rotate")).order(egui::Order::Foreground).pivot(egui::Align2::RIGHT_BOTTOM).fixed_pos(r.right_bottom() - vec2(10.0, if r.width() > r.height() { 104.0 } else { 160.0 })).show(ui.ctx(), |ui| {
            if ui.add(Button::new(RichText::new("Rotate").size(ts(15.0)).strong()).min_size(vec2(84.0, 44.0))).clicked() {
                crate::android::rotate();
            }
        });
    }
}

/// How the pane of the page is: how much of the height (and, on a phone on its side, of the
/// width) it takes, and the pages told to be otherwise than `full_by_default`.
#[derive(Clone, Debug)]
struct Zone {
    part: f32,
    side: f32,
    other: Vec<Page>,
}

impl Zone {
    fn full(&self, p: Page) -> bool {
        full_by_default(p) != self.other.contains(&p)
    }
    fn turn(&mut self, p: Page) {
        match self.other.iter().position(|x| *x == p) {
            Some(i) => _ = self.other.remove(i),
            None => self.other.push(p),
        }
    }
}

fn pin_id() -> egui::Id {
    egui::Id::NULL.with("phone_pinned_picture")
}

/// Is the video's picture on screen? As switched by hand, else as soon as the song has any.
fn pinned(d: &DawState, ui: &Ui) -> bool {
    ui.data(|m| m.get_temp(pin_id())).unwrap_or_else(|| std::env::var_os("KARVUS_PIN").is_some() || has_video(d))
}

fn has_video(d: &DawState) -> bool {
    let p = &d.project;
    !p.video.film.is_empty() || p.tracks.iter().any(|t| t.instruments.iter().any(|s| s.video.is_some()) || t.clips.iter().any(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some())))
}

fn pin(ui: &Ui, on: bool) {
    ui.data_mut(|d| d.insert_temp(pin_id(), on));
}

/// The video's picture, without anything round it. A tap shows it large, and again small.
fn picture(app: &mut App, ui: &mut Ui) {
    let r = ui.available_rect_before_wrap();
    super::daw::video::preview_with(app, ui, false);
    if ui.interact(r, ui.scope_id().with("phone_picture"), egui::Sense::click()).clicked() {
        app.daw.windows.page = Some(if app.daw.windows.page == Some(Page::Win(Win::Preview)) { Page::Song } else { Page::Win(Win::Preview) });
    }
}

fn page_body(app: &mut App, ui: &mut Ui, page: Page) {
    ui.push_id(("phone_page", page), |ui| match page {
        Page::Song => super::daw::arrange::view(app, ui),
        Page::Files => super::daw::side_browser(app, ui),
        Page::Track => super::daw::inspector::view(app, ui),
        Page::Keys => super::playkeys::view(app, ui),
        Page::Win(w) => super::daw::panel_body(app, ui, w),
    });
}

/// The DAW: the song, and the chosen page under it, beside it or in its place.
pub fn daw(app: &mut App, ui: &mut Ui) {
    let screen = ui.ctx().content_rect();
    let wide = screen.width() > screen.height();
    let bar = if wide { Panel::left("phone_pages_side").exact_size(66.0) } else { Panel::bottom("phone_pages").exact_size(50.0) };
    backdrop::panel(ui, bar.resizable(false), backdrop::Place::Status, pal::bg_deep(), 4, |ui| pages(app, ui, wide));
    let page = app.daw.windows.page.unwrap_or_default();
    if page != Page::Keys {
        super::playkeys::silence(app);
    }
    let id = egui::Id::NULL.with("phone_zone");
    let mut zone = ui.data(|d| d.get_temp::<Zone>(id)).unwrap_or(Zone { part: 0.6, side: 0.45, other: Vec::new() });
    let large = page == Page::Win(Win::Preview);
    let picture_on = pinned(&app.daw, ui) && !large;
    // (the keys are wide and low: under the song either way)
    let split = page != Page::Song && !large && !zone.full(page);
    let full = ui.available_rect_before_wrap();
    let mut pane = egui::Rect::NOTHING;
    if split && (!wide || page == Page::Keys) {
        let h = if wide { 150.0 } else { (full.height() * zone.part).clamp(120.0, (full.height() - 130.0).max(121.0)) };
        pane = backdrop::panel(ui, Panel::bottom("phone_zone").resizable(false).exact_size(h), backdrop::Place::Dock, pal::bg(), margin(4, 2), |ui| {
            if !wide {
                header(app, ui, page, &mut zone, true, full.height());
            }
            page_body(app, ui, page);
        })
        .response
        .rect;
    }
    let beside = wide && split && page != Page::Keys;
    if wide && (beside || picture_on) {
        // the picture alone needs less
        let w = (full.width() * zone.side).clamp(200.0, (full.width() - 220.0).max(201.0));
        let r = backdrop::panel(ui, Panel::right("phone_side").resizable(false).exact_size(w), backdrop::Place::Dock, pal::bg(), margin(4, 2), |ui| {
            if picture_on {
                let h = if beside { ((w - 8.0) * 9.0 / 16.0).min(ui.available_height() * 0.36) } else { ui.available_height() };
                ui.allocate_ui(vec2(ui.available_width(), h), |ui| picture(app, ui));
            }
            if beside {
                header(app, ui, page, &mut zone, false, full.height());
                page_body(app, ui, page);
            }
        })
        .response
        .rect;
        if beside {
            pane = r;
        }
        // the line between them
        backdrop::panel(ui, Panel::right("phone_side_line").resizable(false).exact_size(12.0), backdrop::Place::Status, pal::bg_deep(), 0, |ui| {
            let (r, resp) = ui.allocate_exact_size(ui.available_size(), egui::Sense::drag());
            ui.painter().rect_filled(egui::Rect::from_center_size(r.center(), vec2(4.0, 40.0)), cr(2.0), pal::text_dim());
            zone.side = (zone.side - resp.drag_delta().x / full.width().max(1.0)).clamp(0.2, 0.75);
        });
    } else if picture_on {
        backdrop::panel(ui, Panel::top("phone_picture_strip").resizable(false).exact_size((full.height() * if split { 0.18 } else { 0.24 }).clamp(90.0, 200.0)), backdrop::Place::Dock, pal::bg_deep(), 0, |ui| picture(app, ui));
    }
    // what was touched last has the "keyboard"
    let focus = match page {
        Page::Win(w) => w,
        _ => Win::Session,
    };
    let on_song = page == Page::Song || (split && ui.input(|i| i.pointer.press_origin()).map_or(app.daw.windows.focus != focus, |p| !pane.contains(p)));
    app.daw.windows.focus = if on_song { Win::Session } else { focus };
    let notes = page == Page::Win(Win::PianoRoll) && !on_song;
    let notes_full = page == Page::Win(Win::PianoRoll) && !split;
    // (over a list of files it would only take room)
    if page == Page::Song || (split && page != Page::Files && !(wide && page == Page::Keys)) || notes_full {
        backdrop::panel(ui, Panel::bottom("phone_edit_row").resizable(false), backdrop::Place::Status, pal::bg(), margin(4, 3), |ui| {
            if edit_row(app, ui, notes, wide && notes_full) {
                zone.turn(page);
            }
        });
    } else if touch::hold() != Hold::default() {
        // (a switch out of sight would change what a tap does elsewhere)
        touch::set_hold(Hold::default());
    }
    let main = if split { Page::Song } else { page };
    egui::CentralPanel::default().frame(egui::Frame::new().fill(pal::bg_deep()).inner_margin(if main == Page::Song { 0 } else { 4 })).show(ui, |ui| {
        if large {
            picture(app, ui);
            return;
        }
        if main != Page::Song && !(wide && notes_full) {
            header(app, ui, page, &mut zone, false, full.height());
        }
        page_body(app, ui, main);
    });
    ui.data_mut(|d| d.insert_temp(id, zone));
    message(app, ui);
}

/// The line over a page: its name, half or whole screen, close; and, over a pane under the
/// song (`drag`), more or less room for it.
fn header(app: &mut App, ui: &mut Ui, page: Page, zone: &mut Zone, drag: bool, height: f32) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), if drag { egui::Sense::drag() } else { egui::Sense::hover() });
    if drag {
        zone.part = (zone.part - resp.drag_delta().y / height.max(1.0)).clamp(0.2, 0.85);
        ui.painter().rect_filled(egui::Rect::from_center_size(r.center(), vec2(40.0, 4.0)), cr(2.0), pal::text_dim());
    }
    if page == Page::Files {
        let mut t = ui.new_child(egui::UiBuilder::new().id_salt("tabs").max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
        super::daw::browser_tabs(app, &mut t);
    } else {
        ui.painter().text(r.left_center() + vec2(4.0, 0.0), egui::Align2::LEFT_CENTER, title(page), fid(12.0), pal::accent());
    }
    let mut b = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(egui::Align::Center)));
    if b.add(Button::new("Close").small()).clicked() {
        app.daw.windows.page = Some(Page::Song);
    }
    let whole = zone.full(page);
    if b.add(Button::new(if whole { "With song" } else { "Whole" }).small()).hint(if whole { "Show it together with the song" } else { "Give it the whole screen" }).clicked() {
        zone.turn(page);
    }
}

/// The pages of the Video mode, besides its picture and timeline.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FilmPage {
    #[default]
    Timeline,
    Media,
    Clip,
}

/// The Video mode's bar; which page is open.
pub fn film_bar(ui: &mut Ui, wide: bool) -> FilmPage {
    let id = egui::Id::NULL.with("phone_film_page");
    let mut now = ui.data(|d| d.get_temp::<FilmPage>(id)).unwrap_or_default();
    let bar = if wide { Panel::left("phone_film_side").exact_size(66.0) } else { Panel::bottom("phone_film_pages").exact_size(50.0) };
    backdrop::panel(ui, bar.resizable(false), backdrop::Place::Status, pal::bg_deep(), 4, |ui| {
        let size = if wide { vec2(ui.available_width(), 56.0) } else { vec2((ui.available_width() - 12.0) / 3.0, 40.0) };
        let mut body = |ui: &mut Ui| {
            for (p, l) in [(FilmPage::Timeline, "Timeline"), (FilmPage::Media, "Media"), (FilmPage::Clip, "Clip")] {
                if ui.add_sized(size, Button::new(RichText::new(l).size(ts(if wide { 11.0 } else { 12.5 }))).selected(now == p)).clicked() {
                    now = p;
                }
            }
        };
        if wide { ui.vertical(&mut body) } else { ui.horizontal(&mut body) }
    });
    ui.data_mut(|d| d.insert_temp(id, now));
    now
}
