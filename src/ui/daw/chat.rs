//! The chat of a multiplayer session: in the Multiplayer panel, or in a panel of its own.

use super::faces;
use super::multiplayer::{called, color_of, dim, file_row, note, scroll_size, Act, MultiUi};
use crate::collab::live::Live;
use crate::collab::proto::*;
use crate::daw::{DawState, Win};
use crate::nostr;
use crate::settings::Settings;
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use egui::{RichText, Ui};
use std::time::{Duration, Instant};

/// The panel.
pub fn view(app: &mut crate::app::App, ui: &mut Ui) {
    let mut m = std::mem::take(&mut app.daw.multi);
    let mut c = app.daw.collab.take();
    let mut act = None;
    match &mut c {
        Some(c) => talk(&mut m, c, &mut app.daw, &app.prefs, ui, &mut act),
        None => {
            note(ui, "This is where the people in a multiplayer session talk.");
            if ui.button("Open Multiplayer").hint("Host the song or join someone's").clicked() {
                app.daw.show(Win::Multiplayer);
            }
        }
    }
    app.daw.multi = m;
    app.daw.collab = c;
    if let Some(a) = act {
        super::multiplayer::act(app, ui, a);
    }
}

/// Everything that was said, and the field to say something.
pub fn talk(m: &mut MultiUi, c: &mut Live, d: &mut DawState, prefs: &Settings, ui: &mut Ui, act: &mut Option<Act>) {
    c.unread = 0;
    let line = ui.spacing().interact_size.y;
    let writes: Vec<String> = c.here.iter().filter(|(w, h)| **w != c.me() && h.typing && c.here_when.get(w).is_some_and(|t| t.elapsed().as_secs() < 8)).filter_map(|(w, _)| c.person(*w)).map(|p| called(prefs, &p.npub, &p.name)).collect();
    let foot = line + 8.0 + if writes.is_empty() { 0.0 } else { ts(16.0) };
    let h = (ui.available_height() - foot).max(30.0);
    egui::ScrollArea::vertical().id_salt("multi_chat").max_height(h).min_scrolled_height(30.0).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        ui.set_max_width(scroll_size(ui));
        if !c.chat.iter().any(|l| l.what == What::Said) {
            note(ui, "Only the people in the session can read this. It is gone when the session ends.");
        }
        let lines = c.chat.clone();
        for (i, l) in lines.iter().enumerate() {
            // (what one person says in a row stands together)
            let first = i == 0 || lines[i - 1].who != l.who || lines[i - 1].what != What::Said || l.what != What::Said || l.at.saturating_sub(lines[i - 1].at) > 300;
            one(m, c, d, prefs, ui, l, first, act);
        }
    });
    if !writes.is_empty() {
        ui.add(egui::Label::new(dim(format!("{} {} writing…", writes.join(", "), if writes.len() == 1 { "is" } else { "are" }))).truncate());
    }
    ui.horizontal(|ui| {
        let w = (ui.available_width() - ts(94.0)).max(40.0);
        let r = ui.add_enabled(c.sync.is_some(), egui::TextEdit::singleline(&mut m.text).hint_text("Message").desired_width(w).char_limit(MAX_CHAT));
        if r.changed() {
            c.typing = Some(Instant::now());
        }
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui.add_enabled(c.sync.is_some(), egui::Button::new("@")).hint("Add where the playhead is: a click on it takes the others there").clicked() {
            if !m.text.is_empty() && !m.text.ends_with(' ') {
                m.text.push(' ');
            }
            m.text.push_str(&format!("@{} ", d.project.tempo().bar_beat_label(d.position_beats())));
            r.request_focus();
        }
        let send = ui.add_enabled(!m.text.trim().is_empty() && c.sync.is_some(), egui::Button::new("Send")).clicked();
        if (enter || send) && !m.text.trim().is_empty() {
            c.say(&m.text);
            c.typing = None;
            m.text.clear();
        }
        if enter {
            r.request_focus();
        }
    });
    if !writes.is_empty() {
        ui.ctx().request_repaint_after(Duration::from_secs(2));
    }
}

#[allow(clippy::too_many_arguments)]
fn one(m: &mut MultiUi, c: &mut Live, d: &mut DawState, prefs: &Settings, ui: &mut Ui, l: &Line, first: bool, act: &mut Option<Act>) {
    let mine = l.who == c.me();
    let name = match c.person(l.who) {
        Some(_) if mine => "You".into(),
        Some(p) => called(prefs, &p.npub, &p.name),
        None => l.name.clone(),
    };
    if matches!(l.what, What::Came | What::Went) {
        ui.vertical_centered(|ui| ui.add(egui::Label::new(dim(format!("{name} {} · {}", if l.what == What::Came { "joined" } else { "left" }, clock(l.at)))).truncate()));
        return;
    }
    let col = color_of(l.who);
    let side = ts(26.0);
    if first {
        ui.add_space(5.0);
    }
    ui.horizontal_top(|ui| {
        if first {
            let tex = m.faces.get(ui.ctx(), l.who as u64, c.faces.get(&l.who));
            match c.person(l.who) {
                Some(p) => {
                    if faces::face_button(ui, tex.as_ref(), &l.name, col, side) {
                        m.who = Some(super::who::Who::new(&p.npub, &p.name, col, c.faces.get(&l.who).cloned()));
                    }
                }
                None => {
                    faces::face(ui, tex.as_ref(), &l.name, col, side);
                }
            }
        } else {
            ui.add_space(side + ui.spacing().item_spacing.x);
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if first {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(name).strong().color(col)).truncate());
                    ui.add(egui::Label::new(dim(clock(l.at))).truncate());
                });
            }
            let fill = if mine { pal::accent().gamma_multiply(0.18) } else { pal::card() };
            egui::Frame::new().fill(fill).corner_radius(cr(6.0)).inner_margin(egui::Margin::symmetric(7, 4)).show(ui, |ui| {
                if l.what == What::Files {
                    shared(c, ui, l, act);
                } else {
                    said(d, ui, &l.text);
                }
            });
        });
    });
}

fn shared(c: &mut Live, ui: &mut Ui, l: &Line, act: &mut Option<Act>) {
    const SHOWN: usize = 6;
    let n = l.files.len();
    ui.add(egui::Label::new(dim(format!("shared {n} file{}", if n == 1 { "" } else { "s" }))).truncate());
    for f in l.files.iter().take(SHOWN) {
        match c.bin.iter().find(|b| b.file == *f).cloned() {
            Some(b) => file_row(c, ui, f, &b.name, super::multiplayer::size(b.size), act),
            None => {
                ui.label(dim("(taken out again)"));
            }
        }
    }
    if n > SHOWN {
        ui.label(dim(format!("and {} more, in the session bin", n - SHOWN)));
    }
}

/// Words, with places in the song (`@12.3`: bar and beat) as links.
fn said(d: &mut DawState, ui: &mut Ui, text: &str) {
    let parts = places(text);
    if parts.iter().all(|p| p.1.is_none()) {
        ui.add(egui::Label::new(text).wrap());
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (t, at) in parts {
            let Some((bar, beat)) = at else {
                ui.label(t);
                continue;
            };
            if ui.link(RichText::new(t).strong()).hint("Go there in the song").clicked() {
                let tempo = d.project.tempo();
                let start = tempo.bar_start(bar - 1);
                go_to(d, start + (beat - 1) as f64 * 4.0 / tempo.sig(start).1 as f64);
            }
        }
    });
}

pub fn go_to(d: &mut DawState, beat: f64) {
    d.show_beat = Some(beat);
    if !d.engine.shared.is_playing() && d.recording.is_none() {
        d.seek_beat(beat);
    }
}

type Part<'a> = (&'a str, Option<(i64, i64)>);

fn places(text: &str) -> Vec<Part<'_>> {
    let (mut out, mut from, mut at) = (Vec::new(), 0, 0);
    while let Some(i) = text[at..].find('@').map(|i| i + at) {
        let len = text[i + 1..].find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len() - i - 1);
        let mark = text[i + 1..i + 1 + len].trim_end_matches('.');
        let (bar, beat) = mark.split_once('.').unwrap_or((mark, "1"));
        let ok = |s: &str, most: i64| s.parse::<i64>().ok().filter(|n| (1..=most).contains(n));
        at = i + 1 + mark.len();
        // (an address like me@1.example is none)
        if let (Some(b), Some(k), false) = (ok(bar, 100_000), ok(beat, 64), text[..i].ends_with(|c: char| c.is_alphanumeric())) {
            if i > from {
                out.push((&text[from..i], None));
            }
            out.push((&text[i..at], Some((b, k))));
            from = at;
        }
    }
    if from < text.len() {
        out.push((&text[from..], None));
    }
    out
}

/// How long ago.
fn clock(at: u64) -> String {
    let ago = nostr::now().saturating_sub(at);
    match ago {
        0..=59 => "now".into(),
        60..=3599 => format!("{} min", ago / 60),
        _ => format!("{} h", ago / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::places;

    #[test]
    fn places_in_the_song() {
        assert_eq!(places("no place"), [("no place", None)]);
        assert_eq!(places("at @12.3, and @5."), [("at ", None), ("@12.3", Some((12, 3))), (", and ", None), ("@5", Some((5, 1))), (".", None)]);
        for t in ["me@1.example", "@", "@@", "@0.1", "@999999999999999999999", "@1.2.3", "ä@é"] {
            assert_eq!(places(t), [(t, None)], "{t}");
        }
        assert!(places("").is_empty());
    }
}
