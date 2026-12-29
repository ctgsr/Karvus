//! The Multiplayer window: host a song or join one, who is in it, the shared files and
//! folders, and the chat. The session itself is `crate::collab::live`.

use crate::collab::live::{self, Coming, Config, Live, Spot};
use crate::collab::net::{Invite, Way};
use crate::collab::proto::*;
use crate::collab::{blobs, folders};
use crate::daw::{file::shared, DawState};
use crate::nostr::{self, relay::Inbox, Keys};
use crate::settings::{Contact, Settings};
use crate::ui::color;
use crate::ui::dialog::{self, Pending as Asked};
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use crate::ui::widgets::{drag_source, label_leaving};
use egui::{vec2, Color32, RichText, Ui};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

/// An invitation that came in.
pub struct Letter {
    /// Public key (hex) of who sent it.
    from: String,
    invite: Invite,
}

#[derive(Default)]
pub struct MultiUi {
    /// Listening for invitations to this account.
    inbox: Option<(String, Inbox)>,
    letters: Vec<Letter>,
    /// The one being joined, while the project is asked about.
    pub joining: Option<Invite>,
    code: String,
    npub: String,
    nick: String,
    role: Role,
    text: String,
    error: Option<String>,
    pick_files: Option<Asked<Option<Vec<PathBuf>>>>,
    pick_folder: Option<Asked<Option<PathBuf>>>,
    /// A folder to be shared, once its files are counted and the user says yes.
    offer: Option<(PathBuf, Receiver<usize>, Option<usize>)>,
    /// Asked before ending or leaving.
    leaving: bool,
    /// Files of the session under readable names.
    named: HashMap<String, PathBuf>,
    ctx: Option<egui::Context>,
}

/// What needs the rest of the app.
#[derive(Debug, PartialEq)]
pub enum Act {
    Host,
    Join,
    Preview(PathBuf),
    Add(PathBuf),
    /// The settings changed.
    Save,
}

pub fn view(app: &mut crate::app::App, ui: &mut Ui) {
    app.daw.multi.ctx.get_or_insert_with(|| ui.ctx().clone());
    let act = body(&mut app.daw, &mut app.prefs, ui);
    match act {
        Some(Act::Host) => {
            let r = keys(&app.daw, &app.prefs).ok_or_else(|| anyhow::anyhow!("Unlock an account first")).and_then(|(k, name)| {
                let cfg = Config::of(&app.prefs, &name, wake(ui.ctx()));
                Live::host(&app.daw, k, cfg, live::new_dir()?)
            });
            match r {
                Ok(l) => app.daw.collab = Some(Box::new(l)),
                Err(e) => app.daw.multi.error = Some(format!("Couldn't start: {e:#}")),
            }
        }
        // (asks about unsaved work, then `join`)
        Some(Act::Join) => super::replace_project(app, crate::app::Pending::Join),
        Some(Act::Preview(p)) => {
            if super::is_audio(&p) {
                app.daw.audition.click(&app.daw.engine.shared, ui.ctx(), &p, true);
            }
        },
        Some(Act::Add(p)) => {
            let beat = app.daw.position_beats();
            super::import_audio(app, &p, None, beat);
        }
        Some(Act::Save) => {
            app.prefs.sanitize();
            if let Err(e) = crate::settings::save(&app.prefs) {
                app.daw.multi.error = Some(format!("Couldn't save the settings: {e}"));
            }
        }
        None => {}
    }
}

fn wake(ctx: &egui::Context) -> crate::collab::net::Wake {
    let ctx = ctx.clone();
    Arc::new(move || ctx.request_repaint())
}

/// Go through the door of the invitation that was chosen; the project here was let go.
pub fn join(app: &mut crate::app::App) {
    let (Some(inv), Some(ctx)) = (app.daw.multi.joining.take(), app.daw.multi.ctx.clone()) else { return };
    app.daw.new_project();
    let r = keys(&app.daw, &app.prefs).ok_or_else(|| anyhow::anyhow!("Unlock an account first")).and_then(|(k, name)| Live::join(inv, k, Config::of(&app.prefs, &name, wake(&ctx)), live::new_dir()?));
    match r {
        Ok(l) => app.daw.collab = Some(Box::new(l)),
        Err(e) => app.daw.multi.error = Some(format!("Couldn't join: {e:#}")),
    }
}

/// The unlocked account, and its name.
fn keys(d: &DawState, p: &Settings) -> Option<(Arc<Keys>, String)> {
    let k = d.share.keys(&p.nostr)?;
    let name = p.nostr.accounts.iter().find(|a| a.id == p.nostr.current).map(|a| a.name.clone()).unwrap_or_default();
    Some((k, name))
}

fn dim(t: impl Into<String>) -> RichText {
    RichText::new(t).small().color(pal::text_dim())
}

fn note(ui: &mut Ui, t: impl Into<String>) {
    ui.add(egui::Label::new(dim(t)).wrap());
}

fn short(npub: &str) -> String {
    super::share::short(npub)
}

/// The colour of someone in the session.
pub fn color_of(who: u32) -> Color32 {
    color::track_hue_color((35.0 + who as f64 * 137.5) % 360.0, color::is_dark(pal::bg()))
}

/// Someone else in the song, to be drawn into the arrangement.
pub struct Other {
    pub name: String,
    pub color: Color32,
    pub here: Here,
}

pub fn others(d: &DawState) -> Vec<Other> {
    let Some(c) = d.collab.as_ref() else { return Vec::new() };
    c.here.iter().filter(|(w, _)| **w != c.me()).filter_map(|(w, h)| Some(Other { name: c.person(*w)?.name.clone(), color: color_of(*w), here: h.clone() })).collect()
}

/// The name the user gave someone, or the one they gave themselves.
fn called(p: &Settings, hex: &str, own: &str) -> String {
    let npub = nostr::npub_of(hex);
    p.multiplayer.contacts.iter().find(|c| c.npub == npub && !c.name.is_empty()).map_or_else(|| own.to_string(), |c| c.name.clone())
}

fn remember(p: &mut Settings, hex: &str, name: &str) -> bool {
    let npub = nostr::npub_of(hex);
    if name.trim().is_empty() || p.multiplayer.contacts.iter().any(|c| c.npub == npub && c.name == name) {
        return false;
    }
    p.multiplayer.contacts.retain(|c| c.npub != npub);
    p.multiplayer.contacts.push(Contact { npub, name: clean_name(name) });
    true
}

fn size(b: u64) -> String {
    if b >= 1_000_000_000 { format!("{:.1} GB", b as f64 / 1e9) } else if b >= 1_000_000 { format!("{:.0} MB", b as f64 / 1e6) } else { format!("{} KB", b.div_ceil(1000)) }
}

pub fn body(d: &mut DawState, prefs: &mut Settings, ui: &mut Ui) -> Option<Act> {
    let mut m = std::mem::take(&mut d.multi);
    let mut c = d.collab.take();
    let act = match &mut c {
        Some(c) => session(&mut m, c, d, prefs, ui),
        None => lobby(&mut m, d, prefs, ui),
    };
    d.multi = m;
    d.collab = c;
    if d.multi.leaving && d.collab.is_none() {
        d.multi.leaving = false;
    }
    act
}

fn error(m: &mut MultiUi, ui: &mut Ui) {
    if let Some(e) = m.error.clone() {
        ui.horizontal(|ui| {
            label_leaving(ui, 40.0, egui::Label::new(RichText::new(&e).color(pal::warn()))).hint(&e);
            if ui.small_button("OK").clicked() {
                m.error = None;
            }
        });
    }
}

// ------------------------------------------------------------------- before a session

fn lobby(m: &mut MultiUi, d: &mut DawState, prefs: &mut Settings, ui: &mut Ui) -> Option<Act> {
    let mut act = None;
    egui::ScrollArea::vertical().id_salt("multi_lobby").auto_shrink([false, false]).show(ui, |ui| {
        ui.set_max_width(ui.available_width().min(ts(560.0)));
        note(ui, "Work on one song together, live. The host invites people by their Nostr account; the song, files and chat then go straight between your computers, encrypted. Invite only people you trust: they see your IP address, and keep what you share.");
        error(m, ui);
        super::render::heading(ui, "You");
        if super::share::account_body(&mut d.share, &mut prefs.nostr, ui, false) {
            act = Some(Act::Save);
        }
        ui.horizontal(|ui| {
            ui.label(dim("Name the others see"));
            let own = prefs.nostr.accounts.iter().find(|a| a.id == prefs.nostr.current).map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Someone".into());
            if ui.add(egui::TextEdit::singleline(&mut prefs.multiplayer.name).hint_text(own).desired_width(ts(160.0)).char_limit(40)).lost_focus() {
                act = Some(Act::Save);
            }
        });
        let key = keys(d, prefs);
        listen(m, key.as_ref().map(|k| &k.0), prefs);

        super::render::heading(ui, "Host");
        let b = egui::Button::new(RichText::new("Host this song").strong().color(pal::primary_text())).fill(pal::primary()).min_size(vec2(ts(180.0), 26.0));
        let why = if key.is_none() { "Create or unlock an account first" } else { "Open the song to people you invite next" };
        if ui.add_enabled(key.is_some(), b).hint(why).on_disabled_hover_text(why).clicked() {
            act = Some(Act::Host);
        }
        note(ui, "People you let in get the song with all its sounds, videos and pictures. Plugins stay on each computer: who lacks one hears the track without it.");

        super::render::heading(ui, "Invitations");
        if m.letters.is_empty() {
            let up = m.inbox.as_ref().map_or(0, |i| i.1.up.lock().len());
            note(ui, match (&key, up) {
                (None, _) => "Unlock your account to see invitations.".into(),
                (_, 0) => "Looking for invitations…".to_string(),
                (_, n) => format!("No invitations yet. Listening on {n} relay{}.", if n == 1 { "" } else { "s" }),
            });
        }
        let mut gone = None;
        for (i, l) in m.letters.iter().enumerate() {
            let npub = nostr::npub_of(&l.from);
            let known = prefs.multiplayer.contacts.iter().any(|c| c.npub == npub);
            card(ui, |ui| {
                ui.label(RichText::new(format!("{} invites you to “{}”", called(prefs, &l.from, &l.invite.name), l.invite.title)).strong());
                ui.add(egui::Label::new(dim(&npub).monospace()).wrap());
                if !known {
                    ui.add(egui::Label::new(RichText::new("You haven't worked with this account before: check with them that it is theirs.").small().color(pal::warn())).wrap());
                }
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Join").strong()).hint("Close the project here and open theirs").clicked() {
                        gone = Some((i, true));
                    }
                    if ui.button("Ignore").clicked() {
                        gone = Some((i, false));
                    }
                });
            });
        }
        if let Some((i, yes)) = gone {
            let l = m.letters.remove(i);
            if yes {
                if remember(prefs, &l.from, &called(prefs, &l.from, &l.invite.name)) {
                    let _ = crate::settings::save(prefs);
                }
                m.joining = Some(l.invite);
                act = Some(Act::Join);
            }
        }
        ui.horizontal(|ui| {
            let w = (ui.available_width() - ts(70.0)).clamp(60.0, ts(300.0));
            ui.add(egui::TextEdit::singleline(&mut m.code).hint_text("or paste an invitation").desired_width(w));
            if ui.add_enabled(key.is_some() && !m.code.trim().is_empty(), egui::Button::new("Open")).clicked() {
                let r = live::read_code(&m.code).and_then(|e| live::open_invite(&key.as_ref().ok_or_else(|| anyhow::anyhow!("Unlock an account first"))?.0, &e));
                match r {
                    Ok((from, invite)) => {
                        m.code.clear();
                        add_letter(m, from, invite);
                    }
                    Err(e) => m.error = Some(format!("{e:#}")),
                }
            }
        });
    });
    act
}

fn add_letter(m: &mut MultiUi, from: String, invite: Invite) {
    // (the newest of each person counts)
    if m.letters.iter().any(|l| l.from == from && l.invite.until >= invite.until) {
        return;
    }
    m.letters.retain(|l| l.from != from);
    if m.letters.len() < 50 {
        m.letters.push(Letter { from, invite });
    }
}

fn listen(m: &mut MultiUi, key: Option<&Arc<Keys>>, prefs: &Settings) {
    let Some(k) = key else {
        m.inbox = None;
        m.letters.clear();
        return;
    };
    let me = k.pubkey_hex();
    // (a test never talks to real relays)
    if m.inbox.as_ref().is_none_or(|i| i.0 != me) && !cfg!(test) {
        m.letters.clear();
        m.inbox = Some((me, Inbox::start(k.clone(), &prefs.nostr.relays)));
    }
    let new: Vec<_> = m.inbox.iter().flat_map(|i| i.1.rx.try_iter().take(50)).filter_map(|e| live::open_invite(k, &e).ok()).collect();
    new.into_iter().for_each(|(f, i)| add_letter(m, f, i));
    m.letters.retain(|l| l.invite.until > nostr::now());
}

fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new().fill(pal::card()).corner_radius(cr(5.0)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    }).inner
}

// ------------------------------------------------------------------- in a session

fn session(m: &mut MultiUi, c: &mut Live, d: &mut DawState, prefs: &mut Settings, ui: &mut Ui) -> Option<Act> {
    // (invitations can wait; the relays needn't know who is at work)
    m.inbox = None;
    c.unread = 0;
    let mut act = None;
    ui.horizontal(|ui| {
        let host = c.is_host();
        let what = if host { "Hosting" } else if c.sync.is_some() { "In" } else { "Joining" };
        let t = RichText::new(format!("{what} “{}”", c.title)).strong();
        label_leaving(ui, if m.leaving { 230.0 } else { 110.0 }, egui::Label::new(t));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !m.leaving {
                if ui.button(if host { "End session" } else { "Leave" }).hint("The song stays here, and with everyone else").clicked() {
                    m.leaving = true;
                }
                return;
            }
            if ui.button(RichText::new(if host { "End it" } else { "Leave" }).color(pal::error())).clicked() {
                c.over = true;
            }
            if ui.button("Stay").clicked() {
                m.leaving = false;
            }
            ui.label(dim(if host { "For everyone?" } else { "Sure?" }));
        });
    });
    if !c.state.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(RichText::new(&c.state).color(pal::warn()));
        });
    }
    if c.viewer() {
        note(ui, "You are here as a viewer: you can look, listen and talk. Changes you make go back.");
    }
    error(m, ui);
    if (0..8).any(|i| i != c.me() && c.way(i) == Some(Way::Nostr)) {
        note(ui, "Some of the connections go over Nostr: changes and chat work, files wait.");
    }
    let n = c.waiting(d);
    if n > 0 {
        note(ui, format!("{n} sound{} still on the way", if n == 1 { "" } else { "s" }));
    }
    for t in &d.project.tracks {
        let l = shared::not_here(t);
        if !l.is_empty() && t.frozen.is_none() {
            note(ui, format!("{} isn't installed here, so “{}” plays without it. Someone who has it can right-click the track and send its sound.", l.join(", "), t.name));
        }
    }
    ui.add_space(2.0);
    // side by side when there is room, else below each other with the chat always in reach
    let (w, h) = (ui.available_width(), ui.available_height());
    if w >= ts(720.0) {
        ui.columns(3, |u| {
            for (i, u) in u.iter_mut().enumerate() {
                u.push_id(("multi_col", i), |ui| match i {
                    0 => scroll(ui, "multi_people", |ui| people(m, c, prefs, ui, &mut act)),
                    1 => scroll(ui, "multi_files", |ui| files(m, c, ui, &mut act)),
                    _ => chat(m, c, prefs, ui),
                });
            }
        });
    } else {
        let talk = (h * 0.4).clamp(ts(90.0), ts(260.0));
        ui.allocate_ui(vec2(w, (h - talk).max(60.0)), |ui| {
            scroll(ui, "multi_all", |ui| {
                people(m, c, prefs, ui, &mut act);
                files(m, c, ui, &mut act);
            })
        });
        chat(m, c, prefs, ui);
    }
    act
}

fn scroll(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, add);
}

fn dot(ui: &mut Ui, col: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, col);
}

fn role_name(r: Role) -> &'static str {
    match r {
        Role::Editor => "Editor",
        Role::Viewer => "Viewer",
    }
}

fn role_box(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, r: &mut Role) -> bool {
    let was = *r;
    egui::ComboBox::from_id_salt(id).selected_text(role_name(*r)).width(ts(64.0)).show_ui(ui, |ui| {
        ui.selectable_value(r, Role::Editor, "Editor").hint("Changes the song and shares files");
        ui.selectable_value(r, Role::Viewer, "Viewer").hint("Watches, listens, talks and gets files");
    });
    was != *r
}

fn people(m: &mut MultiUi, c: &mut Live, prefs: &mut Settings, ui: &mut Ui, act: &mut Option<Act>) {
    super::render::heading(ui, "People");
    let mut answer = None;
    for k in &c.knocks {
        card(ui, |ui| {
            ui.label(RichText::new(format!("{} wants to join", called(prefs, &k.npub, &k.name))).strong());
            ui.add(egui::Label::new(dim(nostr::npub_of(&k.npub)).monospace()).wrap());
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Let in").strong()).hint("They get the song and all its files").clicked() {
                    answer = Some((k.npub.clone(), true));
                }
                if ui.button("Refuse").clicked() {
                    answer = Some((k.npub.clone(), false));
                }
            });
        });
    }
    if let Some((who, yes)) = answer {
        if let Err(e) = c.answer(&who, yes) {
            m.error = Some(format!("{e:#}"));
        }
    }
    let (me, host) = (c.me(), c.is_host());
    let mut put_out = None;
    let mut role = None;
    for p in &c.people {
        ui.horizontal(|ui| {
            dot(ui, color_of(p.id));
            let name = if p.id == me { format!("{} (you)", p.name) } else { called(prefs, &p.npub, &p.name) };
            let conn = match c.way(p.id) {
                Some(Way::Direct) => " · direct",
                Some(Way::Relayed) => " · relayed",
                Some(Way::Nostr) => " · over Nostr",
                None => "",
            };
            let who = nostr::npub_of(&p.npub);
            let own = p.id != me && host;
            let what = if p.id == 0 { "host" } else if p.role == Role::Viewer { "viewer" } else { "editor" };
            let t = if own { name } else { format!("{name} · {what}{conn}") };
            let tip = format!("{who}\n{}{}", p.name, match conn {
                " · direct" => ", connected directly",
                " · relayed" => ", connected through a relay (it only passes on encrypted data)",
                " · over Nostr" => ". No connection could be made, so changes and chat go over Nostr relays, encrypted: slower, and without files. Karvus keeps trying to connect",
                _ => "",
            });
            label_leaving(ui, if own { 160.0 } else { 4.0 }, egui::Label::new(t)).hint(tip);
            if own {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Remove").hint("End their connection. They keep the song as it is now, and need a new invitation to come back").clicked() {
                        put_out = Some(p.id);
                    }
                    let mut r = p.role;
                    if role_box(ui, ("role", p.id), &mut r) {
                        role = Some((p.id, r));
                    }
                });
            }
        });
    }
    if let Some(w) = put_out {
        c.remove(w);
    }
    if let Some((w, r)) = role {
        c.set_role(w, r);
    }
    if !host {
        return;
    }
    super::render::heading(ui, "Invite");
    ui.horizontal(|ui| {
        let w = (ui.available_width() - ts(70.0)).max(60.0);
        ui.add(egui::TextEdit::singleline(&mut m.npub).hint_text("npub1…").desired_width(w)).hint("The public key of their Nostr account: they find it in their own Multiplayer window");
        ui.menu_button("Known", |ui| {
            if prefs.multiplayer.contacts.is_empty() {
                ui.label(dim("People you've worked with show here"));
            }
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for k in &prefs.multiplayer.contacts {
                    if ui.button(&k.name).hint(&k.npub).clicked() {
                        m.npub.clone_from(&k.npub);
                        m.nick.clone_from(&k.name);
                        ui.close();
                    }
                }
            });
        });
    });
    ui.horizontal(|ui| {
        let w = (ui.available_width() - ts(160.0)).max(50.0);
        ui.add(egui::TextEdit::singleline(&mut m.nick).hint_text("name").desired_width(w).char_limit(40)).hint("What you call them, kept on this computer");
        role_box(ui, "invite_role", &mut m.role);
        if ui.add_enabled(!m.npub.trim().is_empty(), egui::Button::new("Invite")).hint("Send an invitation only they can read. It is good for a day").clicked() {
            match c.invite(&m.npub, m.role) {
                Ok(()) => {
                    if let Ok(hex) = nostr::npub_to_hex(m.npub.trim().trim_start_matches("nostr:")) {
                        if remember(prefs, &hex, &m.nick) {
                            *act = Some(Act::Save);
                        }
                    }
                    m.npub.clear();
                    m.nick.clear();
                }
                Err(e) => m.error = Some(format!("{e:#}")),
            }
        }
    });
    for g in c.guestlist.iter().filter(|g| !c.people.iter().any(|p| p.npub == g.npub)) {
        let npub = nostr::npub_of(&g.npub);
        ui.horizontal(|ui| {
            let (t, col, tip) = match &g.sent {
                None => ("sending…".to_string(), pal::text_dim(), String::new()),
                Some(Ok(n)) => ("invited".into(), pal::good(), format!("{n} relay{} took the invitation", if *n == 1 { "" } else { "s" })),
                Some(Err(e)) => ("not sent".into(), pal::warn(), format!("{e}\nCopy the invitation and send it to them another way")),
            };
            label_leaving(ui, 110.0, egui::Label::new(dim(called(prefs, &g.npub, &short(&npub))))).hint(&npub);
            ui.label(RichText::new(t).small().color(col)).hint(tip);
            if !g.code.is_empty() && ui.small_button("Copy").hint("Copy the invitation, to send it in any chat: only they can read it").clicked() {
                ui.ctx().copy_text(g.code.clone());
            }
        });
    }
}

/// Take a file of the session to a track, or listen to it.
fn file_row(m: &mut MultiUi, c: &Live, ui: &mut Ui, file: &str, name: &str, tip: String, act: &mut Option<Act>) {
    let here = c.store.file(file).is_some();
    let path = match (here, m.named.get(file)) {
        (true, Some(p)) => Some(p.clone()),
        (true, None) => c.named(file, name).inspect(|p| {
            m.named.insert(file.into(), p.clone());
        }),
        _ => None,
    };
    let Some(path) = path else {
        ui.label(dim(name)).hint(tip);
        return;
    };
    let id = ui.scope_id().with(("multi_file", file));
    let r = drag_source(ui, id, path.clone(), |ui| ui.add(egui::Label::new(RichText::new(name).color(pal::wave())).selectable(false).truncate())).response;
    let r = r.hint(format!("{tip}\nClick: listen. Drag onto a track or sampler."));
    if r.clicked() {
        *act = Some(Act::Preview(path.clone()));
    }
    r.context_menu(|ui| {
        if ui.button("Put on a track at the playhead").clicked() {
            *act = Some(Act::Add(path.clone()));
            ui.close();
        }
    });
}

fn files(m: &mut MultiUi, c: &mut Live, ui: &mut Ui, act: &mut Option<Act>) {
    let top = ui.next_widget_position();
    super::render::heading(ui, "Session bin");
    let ready = c.sync.is_some() && !c.viewer();
    let mut err = None;
    ui.horizontal(|ui| {
        if ui.add_enabled(ready && m.pick_files.is_none(), egui::Button::new("Share files…")).hint("Send everyone a copy of sounds, videos or pictures. Nothing else on your computer can be seen").clicked() {
            m.pick_files = Some(dialog::pick_files(dialog::new().add_filter("Sounds, videos, pictures", &blobs::KINDS)));
        }
        if c.busy_sharing() {
            ui.spinner();
        }
    });
    for p in dialog::take(&mut m.pick_files, ui.ctx()).flatten().unwrap_or_default() {
        if let Err(e) = c.share_file(&p) {
            err = Some(format!("{e:#}"));
        }
    }
    let mut off = None;
    let mut allow = None;
    for b in c.bin.clone() {
        ui.horizontal(|ui| {
            let mine = b.who == c.me();
            let by = c.person(b.who).map_or("someone who left", |p| p.name.as_str()).to_string();
            let room = if mine || c.is_host() { 84.0 } else { 60.0 };
            let w = (ui.available_width() - ts(room)).max(30.0);
            ui.allocate_ui(vec2(w, ui.spacing().interact_size.y), |ui| {
                ui.set_max_width(w);
                file_row(m, c, ui, &b.file, &b.name, format!("{} · {} · from {by}", b.name, size(b.size)), act);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if (mine || c.is_host()) && ui.small_button("×").hint("Take it out of the bin. Who has it keeps it").clicked() {
                    off = Some(b.file.clone());
                }
                coming(c, ui, &b.file, &size(b.size), &mut allow);
            });
        });
    }
    if c.bin.is_empty() {
        note(ui, "Files shared or dropped here go to everyone in the session.");
    }
    // (from the Files tab, or a folder of someone's)
    let area = egui::Rect::from_min_max(top, egui::pos2(ui.max_rect().right(), ui.next_widget_position().y));
    if let Some(p) = ui.interact(area, ui.scope_id().with("multi_drop"), egui::Sense::hover()).dnd_release_payload::<PathBuf>() {
        if let Err(e) = c.share_file(&p) {
            err = Some(format!("{e:#}"));
        }
    }
    // the song's own files that need a word
    let more: Vec<(String, Coming)> = c.coming.iter().filter(|(f, s)| matches!(s, Coming::Big(_)) && !c.bin.iter().any(|b| b.file == **f)).map(|(f, s)| (f.clone(), s.clone())).collect();
    for (f, _) in more {
        ui.horizontal(|ui| {
            ui.label(dim(format!("A {} file of the song", f.rsplit('.').next().unwrap_or(""))));
            coming(c, ui, &f, "", &mut allow);
        });
    }
    if let Some(f) = off {
        c.unshare_file(&f);
    }
    if let Some(f) = allow {
        c.allow(&f);
    }

    super::render::heading(ui, "Folders");
    if ui.add_enabled(ready && m.pick_folder.is_none(), egui::Button::new("Share a folder…")).hint("Let the others look into a folder and get sounds, videos and pictures out of it. Read-only, until the session ends").clicked() {
        m.pick_folder = Some(dialog::pick_folder(dialog::new()));
    }
    if let Some(p) = dialog::take(&mut m.pick_folder, ui.ctx()).flatten() {
        match folders::may_share(&p) {
            Ok(p) => {
                let (tx, rx) = channel();
                let (q, ctx) = (p.clone(), ui.ctx().clone());
                std::thread::spawn(move || {
                    let _ = tx.send(folders::count(&q, 100_000));
                    ctx.request_repaint();
                });
                m.offer = Some((p, rx, None));
            }
            Err(e) => err = Some(format!("{e:#}")),
        }
    }
    let mut done = None;
    if let Some((p, rx, n)) = &mut m.offer {
        if n.is_none() {
            *n = rx.try_recv().ok();
        }
        card(ui, |ui| {
            let what = match n {
                Some(n) => format!("its {n}{} sounds, videos and pictures", if *n >= 100_000 { " or more" } else { "" }),
                None => "its sounds, videos and pictures (counting…)".into(),
            };
            ui.add(egui::Label::new(format!("Let everyone in the session see and get {what}, in all folders below?")).wrap());
            ui.add(egui::Label::new(dim(crate::ui::home_short(p))).wrap());
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Share it").strong()).clicked() {
                    done = Some(Some(p.clone()));
                }
                if ui.button("Cancel").clicked() {
                    done = Some(None);
                }
            });
        });
    }
    if let Some(yes) = done {
        m.offer = None;
        if let Some(Err(e)) = yes.map(|p| c.share_folder(&p)) {
            err = Some(format!("{e:#}"));
        }
    }
    let mut stop = None;
    for (id, name, p) in &c.mine {
        ui.horizontal(|ui| {
            label_leaving(ui, 90.0, egui::Label::new(format!("{name} (yours)"))).hint(format!("{}\nThe others only see its name, not where it is", crate::ui::home_short(p)));
            if ui.small_button("Stop sharing").clicked() {
                stop = Some(*id);
            }
        });
    }
    if let Some(id) = stop {
        c.unshare_folder(id);
    }
    let me = c.me();
    for f in c.folders.iter().filter(|f| f.who != me).cloned().collect::<Vec<_>>() {
        let by = c.person(f.who).map(|p| p.name.clone()).unwrap_or_default();
        folder(m, c, ui, (f.who, f.id, Vec::new()), &format!("{} · {by}", f.name), act);
    }
    if err.is_some() {
        m.error = err;
    }
}

/// How far a file is.
fn coming(c: &Live, ui: &mut Ui, file: &str, size_text: &str, allow: &mut Option<String>) {
    match c.coming.get(file) {
        None if c.store.file(file).is_some() => {
            ui.label(dim(size_text));
        }
        None | Some(Coming::Asked) => {
            ui.label(dim("…"));
        }
        Some(Coming::Part { done, size }) => {
            ui.label(dim(format!("{:.0}%", *done as f64 / (*size).max(1) as f64 * 100.0)));
        }
        Some(Coming::Big(n)) => {
            if ui.small_button(format!("Get {}", size(*n))).hint("It is large, so it waits for you to say so").clicked() {
                *allow = Some(file.into());
            }
        }
        Some(Coming::Later(_, why)) => {
            ui.label(RichText::new("waiting").small().color(pal::warn())).hint(why);
        }
    }
}

/// A folder of someone else's, unfolded as far as it was looked into.
fn folder(m: &mut MultiUi, c: &mut Live, ui: &mut Ui, at: Spot, name: &str, act: &mut Option<Act>) {
    let open = c.listings.contains_key(&at);
    let r = ui.add(egui::Button::new(RichText::new(format!("{} {name}", if open { "–" } else { "+" })).color(pal::folder())).frame(false).truncate());
    if r.clicked() {
        if open {
            c.listings.retain(|s, _| !(s.0 == at.0 && s.1 == at.1 && s.2.starts_with(&at.2)));
        } else {
            c.look(at.clone());
        }
    }
    let list = match c.listings.get(&at).map(|l| &l.entries) {
        None => return,
        Some(None) => {
            ui.spinner();
            return;
        }
        Some(Some(Err(e))) => {
            ui.label(RichText::new(e).small().color(pal::warn()));
            return;
        }
        Some(Some(Ok(l))) => l.clone(),
    };
    ui.indent(("multi_folder", &at), |ui| {
        if list.is_empty() {
            ui.label(dim("Nothing to share in here"));
        }
        for e in list {
            let mut here = at.clone();
            here.2.push(e.name.clone());
            if e.dir {
                folder(m, c, ui, here, &e.name, act);
                continue;
            }
            ui.horizontal(|ui| {
                let got = c.fetched.get(&here).cloned();
                let w = (ui.available_width() - ts(60.0)).max(30.0);
                ui.allocate_ui(vec2(w, ui.spacing().interact_size.y), |ui| {
                    ui.set_max_width(w);
                    match &got {
                        Some(Ok(f)) => file_row(m, c, ui, f, &e.name, format!("{} · {}", e.name, size(e.size)), act),
                        _ => {
                            ui.add(egui::Label::new(&e.name).truncate()).hint(format!("{} · {}", e.name, size(e.size)));
                        }
                    }
                });
                match got {
                    Some(Ok(_)) => {}
                    _ if c.fetching(&here) => {
                        ui.spinner();
                    }
                    g => {
                        let why = g.and_then(|r| r.err());
                        let b = ui.small_button(if why.is_some() { "Try again" } else { "Get" });
                        if b.hint(why.unwrap_or_else(|| format!("Get a copy ({})", size(e.size)))).clicked() {
                            c.fetch(here);
                        }
                    }
                }
            });
        }
    });
}

fn chat(m: &mut MultiUi, c: &mut Live, prefs: &Settings, ui: &mut Ui) {
    super::render::heading(ui, "Chat");
    let h = (ui.available_height() - ui.spacing().interact_size.y - 10.0).max(30.0);
    let me = c.me();
    egui::ScrollArea::vertical().id_salt("multi_chat").max_height(h).min_scrolled_height(30.0).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        if c.chat.is_empty() {
            note(ui, "Only the people in the session can read this. It is gone when the session ends.");
        }
        for l in &c.chat {
            let name = match c.person(l.who) {
                Some(p) if p.id == me => "You".into(),
                Some(p) => called(prefs, &p.npub, &p.name),
                None => l.name.clone(),
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(RichText::new(name).strong().color(color_of(l.who)));
                ui.label(dim(clock(l.at)));
                ui.add(egui::Label::new(&l.text).wrap());
            });
        }
    });
    ui.horizontal(|ui| {
        let w = (ui.available_width() - ts(56.0)).max(40.0);
        let r = ui.add_enabled(c.sync.is_some(), egui::TextEdit::singleline(&mut m.text).hint_text("Message").desired_width(w).char_limit(MAX_CHAT));
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let send = ui.add_enabled(!m.text.trim().is_empty() && c.sync.is_some(), egui::Button::new("Send")).clicked();
        if (enter || send) && !m.text.trim().is_empty() {
            c.say(&m.text);
            m.text.clear();
        }
        if enter {
            r.request_focus();
        }
    });
}

/// Hours and minutes here.
fn clock(at: u64) -> String {
    let ago = nostr::now().saturating_sub(at);
    match ago {
        0..=59 => "now".into(),
        60..=3599 => format!("{} min", ago / 60),
        _ => format!("{} h", ago / 3600),
    }
}

/// Multiplayer in the Settings window.
pub fn settings(prefs: &mut Settings, ui: &mut Ui) {
    let s = &mut prefs.multiplayer;
    ui.horizontal(|ui| {
        ui.label(dim("Largest file"));
        ui.add(egui::DragValue::new(&mut s.max_file_mb).range(1..=16384).suffix(" MB"));
        ui.label(dim("all of a session"));
        ui.add(egui::DragValue::new(&mut s.room_gb).range(1..=500).suffix(" GB"));
    });
    ui.horizontal(|ui| {
        ui.label(dim("Ask before getting files over"));
        ui.add(egui::DragValue::new(&mut s.ask_mb).range(1..=16384).suffix(" MB"));
    });
    ui.horizontal(|ui| {
        ui.label(dim("Relay"));
        ui.add(egui::TextEdit::singleline(&mut s.relay).hint_text("the public ones of iroh").desired_width(f32::INFINITY)).hint("An iroh relay of your own (https://…), for connections that can't be direct. Relays only pass on encrypted data");
    });
    if !s.contacts.is_empty() {
        egui::CollapsingHeader::new(format!("People you know ({})", s.contacts.len())).id_salt("multi_contacts").show(ui, |ui| {
            let mut gone = None;
            for (i, k) in s.contacts.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut k.name).desired_width(ts(120.0)).char_limit(40));
                    label_leaving(ui, 60.0, egui::Label::new(dim(&k.npub).monospace())).hint(&k.npub);
                    if ui.small_button("Forget").clicked() {
                        gone = Some(i);
                    }
                });
            }
            if let Some(i) = gone {
                s.contacts.remove(i);
            }
        });
    }
    let used = std::fs::read_dir(live::sessions_dir()).map(|r| r.flatten().count()).unwrap_or(0);
    if used > 0 {
        ui.horizontal_wrapped(|ui| {
            ui.label(dim(format!("Files of {used} session{} are kept: songs saved from them play their videos from there.", if used == 1 { "" } else { "s" })));
            if ui.small_button("Show").clicked() {
                let _ = crate::platform::show_in_file_manager(&live::sessions_dir());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collab::live::tests::{session as start, until};
    use crate::daw::file::shared::tests::{scratch, tone};
    use egui::{pos2, Event, PointerButton, RawInput, Rect};

    fn frame(ctx: &egui::Context, d: &mut DawState, p: &mut Settings, size: egui::Vec2, events: Vec<Event>) -> (Option<Act>, Vec<(String, Rect)>) {
        let mut act = None;
        let area = Rect::from_min_size(pos2(0.0, 0.0), size);
        let input = RawInput { screen_rect: Some(area), events, ..Default::default() };
        let out = ctx.run_ui(input, |ui| {
            act = body(d, p, ui).or(act.take());
            assert!(ui.min_rect().width() <= size.x + 1.0, "too wide: {} in {size:?}", ui.min_rect().width());
        });
        fn walk(s: &egui::Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
            match s {
                egui::Shape::Text(t) if clip.intersects(t.visual_bounding_rect()) => out.push((t.galley.text().to_string(), t.visual_bounding_rect().intersect(clip))),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, clip, out)),
                _ => {}
            }
        }
        let mut texts = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, s.clip_rect.intersect(area), &mut texts));
        (act, texts)
    }

    fn click(ctx: &egui::Context, d: &mut DawState, p: &mut Settings, size: egui::Vec2, text: &str) -> Option<Act> {
        for _ in 0..3 {
            frame(ctx, d, p, size, vec![]);
        }
        let texts = frame(ctx, d, p, size, vec![]).1;
        let pos = texts.iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("no {text:?} in {texts:?}")).1.center();
        frame(ctx, d, p, size, vec![Event::PointerMoved(pos)]);
        [true, false].into_iter().find_map(|pressed| frame(ctx, d, p, size, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]).0)
    }

    #[test]
    fn before_a_session() {
        for size in [vec2(900.0, 500.0), vec2(300.0, 400.0)] {
            let ctx = egui::Context::default();
            let (mut d, mut p) = (DawState::new(), Settings::default());
            // no account: nothing can be started
            assert_eq!(click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Host this song"), None);
            let k = Arc::new(Keys::generate().unwrap());
            p.nostr.accounts.push(crate::settings::NostrAccount { id: "aa".into(), name: "Me".into(), npub: k.npub() });
            p.nostr.current = "aa".into();
            d.share.unlock_for_test("aa", k);
            assert_eq!(click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Host this song"), Some(Act::Host));
            let addr = iroh::SecretKey::from_bytes(&[5; 32]).public().into();
            let from = Keys::generate().unwrap().pubkey_hex();
            add_letter(&mut d.multi, from.clone(), Invite { v: 1, secret: String::new(), title: "summer collab".into(), name: "Mika".into(), addr, until: u64::MAX, post: String::new(), relays: Vec::new() });
            assert_eq!(click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Join"), Some(Act::Join));
            assert!(d.multi.joining.is_some() && d.multi.letters.is_empty());
            frame(&ctx, &mut d, &mut p, size, vec![]);
        }
    }

    #[test]
    fn in_a_session() {
        let dir = scratch("multi_ui");
        let (mut h, mut g) = start(&dir, &[Role::Editor]);
        let mut a = g.remove(0);
        let mut p = Settings::default();
        let kick = dir.join("kick.wav");
        crate::audio::save_wav(&kick, &tone(60.0, 44100), crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
        a.collab.as_mut().unwrap().share_file(&kick).unwrap();
        std::fs::create_dir_all(dir.join("Samples/drums")).unwrap();
        std::fs::copy(&kick, dir.join("Samples/drums/snare.wav")).unwrap();
        a.collab.as_mut().unwrap().share_folder(&dir.join("Samples")).unwrap();
        until(&mut [&mut h, &mut a], "bin and folder", |x| x.iter().all(|d| d.collab.as_ref().unwrap().bin.len() == 1 && !d.collab.as_ref().unwrap().folders.is_empty()));
        until(&mut [&mut h, &mut a], "the file", |x| {
            let c = x[0].collab.as_ref().unwrap();
            c.store.file(&c.bin[0].file).is_some()
        });
        let ctx = egui::Context::default();
        for size in [vec2(1200.0, 700.0), vec2(330.0, 700.0)] {
            // (every part shows at a glance in both)
            let t = frame(&ctx, &mut h, &mut p, size, vec![]).1;
            let t = if t.iter().any(|t| t.0 == "Send") { t } else { frame(&ctx, &mut h, &mut p, size, vec![]).1 };
            for want in ["End session", "Remove", "Invite", "Send"] {
                assert!(t.iter().any(|t| t.0 == want), "no {want} at {size:?}: {t:?}");
            }
        }
        let size = vec2(1200.0, 700.0);
        assert!(matches!(click(&ctx, &mut h, &mut p, size, "kick.wav"), Some(Act::Preview(f)) if f.exists()));
        // into the folder, and a file out of it
        let name = frame(&ctx, &mut h, &mut p, size, vec![]).1.into_iter().find(|t| t.0.starts_with("+ Samples")).unwrap().0;
        click(&ctx, &mut h, &mut p, size, &name);
        until(&mut [&mut h, &mut a], "a look", |x| x[0].collab.as_ref().unwrap().listings.values().all(|l| l.entries.is_some()));
        click(&ctx, &mut h, &mut p, size, "+ drums");
        until(&mut [&mut h, &mut a], "a look", |x| x[0].collab.as_ref().unwrap().listings.values().all(|l| l.entries.is_some()));
        click(&ctx, &mut h, &mut p, size, "Get");
        until(&mut [&mut h, &mut a], "the snare", |x| x[0].collab.as_ref().unwrap().fetched.values().any(|r| r.is_ok()));
        assert!(matches!(click(&ctx, &mut h, &mut p, size, "snare.wav"), Some(Act::Preview(_))));
        // a word, typed and sent
        click(&ctx, &mut a, &mut p, size, "Message");
        frame(&ctx, &mut a, &mut p, size, vec![Event::Text("on it".into())]);
        click(&ctx, &mut a, &mut p, size, "Send");
        until(&mut [&mut h, &mut a], "chat", |x| x[0].collab.as_ref().unwrap().chat.len() == 1);
        assert!(frame(&ctx, &mut h, &mut p, size, vec![]).1.iter().any(|t| t.0 == "on it"));
        // nothing to undo of the host's while the guest works; then out they go
        assert!(!h.can_undo());
        click(&ctx, &mut h, &mut p, size, "Remove");
        until(&mut [&mut h, &mut a], "removal", |x| x[1].collab.is_none());
        click(&ctx, &mut h, &mut p, size, "End session");
        click(&ctx, &mut h, &mut p, size, "End it");
        h.collab_tick(false);
        assert!(h.collab.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
