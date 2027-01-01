//! The Multiplayer window: host a song or join one, who is in it, the shared files and
//! folders; the chat is `super::chat`. The session itself is `crate::collab::live`.

use crate::collab::live::{self, Coming, Config, Live, Spot};
use crate::collab::net::{Invite, Way};
use crate::collab::proto::*;
use crate::collab::{blobs, folders, kept};
use super::who::Who;
use crate::daw::{file::shared, DawState, Win};
use super::faces::{self, Faces};
use crate::nostr::{self, person::{self, Person}, relay::Inbox, Keys};
use crate::settings::{Contact, Settings};
use crate::ui::color;
use crate::ui::dialog::{self, Pending as Asked};
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use crate::ui::widgets::{drag_source, label_leaving};
use egui::{vec2, Color32, RichText, Ui};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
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
    /// A name (NIP-05) that is being looked up, to invite who has it.
    looking: Option<Looking>,
    pub(super) text: String,
    error: Option<String>,
    pick_files: Option<Asked<Option<Vec<PathBuf>>>>,
    pick_folder: Option<Asked<Option<PathBuf>>>,
    /// A folder to be shared, once its files are counted and the user says yes.
    offer: Option<(PathBuf, Receiver<usize>, Option<usize>)>,
    /// Asked before ending or leaving.
    leaving: bool,
    pub(super) faces: Faces,
    /// My own picture, by account.
    own_face: Option<(String, Option<Arc<Vec<u8>>>)>,
    /// A narrow window shows the chat (else people and files).
    talk: bool,
    /// "Not now" was said to loading settings for these plugins.
    later: Vec<String>,
    ctx: Option<egui::Context>,
    /// Whose profile is open (`super::who`).
    pub who: Option<Who>,
    /// Invitations to sessions that are over, not in the settings yet.
    pub ended: Vec<String>,
    /// Invitations whose host didn't answer.
    pub silent: HashSet<String>,
    kept: KeptUi,
    /// The list of warnings is unfolded; the ones hidden in this session.
    warnings_open: bool,
    hidden: HashSet<(u64, String)>,
}

struct Looking {
    rx: Receiver<Result<Person, String>>,
    nick: String,
    role: Role,
}

/// What sessions left on this computer, in the settings.
#[derive(Default)]
struct KeptUi {
    job: Option<Receiver<Vec<kept::Kept>>>,
    list: Option<Vec<kept::Kept>>,
    at: Option<std::time::Instant>,
    /// Asked about: these.
    sure: Vec<PathBuf>,
    error: Option<String>,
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
    /// The Nostr page of the settings.
    Profile,
}

pub fn view(app: &mut crate::app::App, ui: &mut Ui) {
    app.daw.multi.ctx.get_or_insert_with(|| ui.ctx().clone());
    if let Some(a) = body(&mut app.daw, &mut app.prefs, ui) {
        act(app, ui, a);
    }
}

pub(super) fn act(app: &mut crate::app::App, ui: &mut Ui, a: Act) {
    match a {
        Act::Host => {
            let r = keys(&app.daw, &app.prefs).ok_or_else(|| anyhow::anyhow!("Unlock an account first")).and_then(|(k, name)| {
                let cfg = Config::of(&app.prefs, &name, wake(ui.ctx()));
                {
                    let dir = kept::new_dir(if app.daw.project.path.is_some() { &app.daw.project.name } else { "Untitled song" })?;
                    Live::host(&app.daw, k, cfg, dir)
                }
            });
            match r {
                Ok(l) => app.daw.collab = Some(Box::new(l)),
                Err(e) => app.daw.multi.error = Some(format!("Couldn't start: {e:#}")),
            }
        }
        // (asks about unsaved work, then `join`)
        Act::Join => super::replace_project(app, crate::app::Pending::Join),
        Act::Preview(p) => {
            if super::is_audio(&p) {
                app.daw.audition.click(&app.daw.engine.shared, ui.ctx(), &p, true);
            }
        },
        Act::Add(p) => {
            let beat = app.daw.position_beats();
            super::import_audio(app, &p, None, beat);
        }
        Act::Save => {
            app.prefs.sanitize();
            if let Some(c) = &mut app.daw.collab {
                c.cfg.common_plugins = app.prefs.multiplayer.common_plugins;
            }
            if let Err(e) = crate::settings::save(&app.prefs) {
                app.daw.multi.error = Some(format!("Couldn't save the settings: {e}"));
            }
        }
        Act::Profile => {
            app.settings_open = true;
            app.settings_tab = crate::ui::settings::Tab::Nostr;
        }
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
    let r = keys(&app.daw, &app.prefs).ok_or_else(|| anyhow::anyhow!("Unlock an account first")).and_then(|(k, name)| {
        let dir = kept::new_dir(&clean_name(&inv.title))?;
        Live::join(inv, k, Config::of(&app.prefs, &name, wake(&ctx)), dir)
    });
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

pub(super) fn dim(t: impl Into<String>) -> RichText {
    RichText::new(t).small().color(pal::text_dim())
}

pub(super) fn note(ui: &mut Ui, t: impl Into<String>) {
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
    /// Where they are now (it goes on while they play).
    pub beat: f64,
}

pub fn others(d: &DawState) -> Vec<Other> {
    let Some(c) = d.collab.as_ref() else { return Vec::new() };
    let tempo = d.project.tempo();
    let now = |w: &u32, h: &Here| match c.here_when.get(w).filter(|_| h.playing) {
        Some(t) => tempo.add_secs(h.beat, t.elapsed().as_secs_f64().min(3.0)),
        None => h.beat,
    };
    c.here.iter().filter(|(w, _)| **w != c.me()).filter_map(|(w, h)| Some(Other { name: c.person(*w)?.name.clone(), color: color_of(*w), here: h.clone(), beat: now(w, h) })).collect()
}

/// The name the user gave someone, or the one they gave themselves.
pub(super) fn called(p: &Settings, hex: &str, own: &str) -> String {
    let npub = nostr::npub_of(hex);
    p.multiplayer.contacts.iter().find(|c| c.npub == npub && !c.name.is_empty()).map_or_else(|| own.to_string(), |c| c.name.clone())
}

fn remember(p: &mut Settings, hex: &str, name: &str) -> bool {
    let npub = nostr::npub_of(hex);
    if name.trim().is_empty() || p.multiplayer.contacts.iter().any(|c| c.npub == npub && c.name == name) {
        return false;
    }
    let l = &mut p.multiplayer.contacts;
    let relays = l.iter().position(|c| c.npub == npub).map(|i| l.remove(i).relays).unwrap_or_default();
    l.push(Contact { npub, name: clean_name(name), relays });
    true
}

/// Invite someone, and keep their name and where they're found. True: the settings changed.
fn ask_in(c: &mut Live, prefs: &mut Settings, mut to: Person, nick: &str, role: Role) -> anyhow::Result<bool> {
    let npub = nostr::npub_of(&to.key);
    let said = to.relays.clone();
    if let Some(k) = prefs.multiplayer.contacts.iter().find(|k| k.npub == npub && said.is_empty()) {
        to.relays.clone_from(&k.relays);
    }
    let key = to.key.clone();
    c.invite_person(to, role)?;
    let mut changed = remember(prefs, &key, nick);
    if let Some(k) = prefs.multiplayer.contacts.iter_mut().find(|k| k.npub == npub && !said.is_empty() && k.relays != said) {
        k.relays = said;
        changed = true;
    }
    Ok(changed)
}

/// The name that was looked up, once there is an answer. True: the settings changed.
fn looked_up(m: &mut MultiUi, c: &mut Live, prefs: &mut Settings) -> bool {
    let Some(r) = m.looking.as_ref().and_then(|l| l.rx.try_recv().ok()) else { return false };
    let Some(l) = m.looking.take() else { return false };
    match r.map_err(|e| anyhow::anyhow!(e)).and_then(|p| ask_in(c, prefs, p, &l.nick, l.role)) {
        Ok(changed) => changed,
        Err(e) => {
            m.error = Some(format!("{e:#}"));
            false
        }
    }
}

pub(super) fn size(b: u64) -> String {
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
    m.hidden.clear();
    egui::ScrollArea::vertical().id_salt("multi_lobby").auto_shrink([false, false]).show(ui, |ui| {
        ui.set_max_width(ui.available_width().min(ts(560.0)));
        note(ui, "Work on one song together, live. The host invites people by their Nostr account; the song, files and chat then go straight between your computers, encrypted. Invite only people you trust: they see your IP address, and keep what you share.");
        error(m, ui);
        super::render::heading(ui, "You");
        if super::share::account_body(&mut d.share, &mut prefs.nostr, ui, false) {
            act = Some(Act::Save);
        }
        ui.horizontal(|ui| {
            let id = &prefs.nostr.current;
            if m.own_face.as_ref().is_none_or(|f| f.0 != *id) || ui.ctx().cumulative_pass_nr() % 120 == 0 {
                let new = nostr::profile::picture(id);
                let same = m.own_face.as_ref().is_some_and(|f| f.0 == *id && f.1.as_deref() == new.as_ref());
                if !same {
                    m.own_face = Some((id.clone(), new.map(Arc::new)));
                }
            }
            let pic = m.own_face.as_ref().and_then(|f| f.1.clone());
            let tex = m.faces.get(ui.ctx(), faces::key(id), pic.as_ref());
            faces::face(ui, tex.as_ref(), &prefs.multiplayer.name, pal::accent(), ts(30.0));
            if ui.button("Picture…").hint("Your picture and profile, in the settings").clicked() {
                act = Some(Act::Profile);
            }
        });
        ui.horizontal(|ui| {
            ui.label(dim("Name the others see"));
            let own = prefs.nostr.accounts.iter().find(|a| a.id == prefs.nostr.current).map(|a| a.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Someone".into());
            if ui.add(egui::TextEdit::singleline(&mut prefs.multiplayer.name).hint_text(own).desired_width(ts(160.0)).char_limit(40)).lost_focus() {
                act = Some(Act::Save);
            }
        });
        let key = keys(d, prefs);
        if listen(m, key.as_ref().map(|k| &k.0), prefs) {
            act = Some(Act::Save);
        }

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
                (_, 0) => "When a host invites your npub, it shows here. Connecting to the relays…".to_string(),
                (_, n) => format!("When a host invites your npub, it shows here. Listening on {n} relay{}.", if n == 1 { "" } else { "s" }),
            });
        }
        let (mut gone, mut who) = (None, None);
        for (i, l) in m.letters.iter().enumerate() {
            let npub = nostr::npub_of(&l.from);
            let known = prefs.multiplayer.contacts.iter().any(|c| c.npub == npub);
            card(ui, |ui| {
                let name = called(prefs, &l.from, &l.invite.name);
                ui.add(egui::Label::new(RichText::new(format!("{name} invites you to “{}”", l.invite.title)).strong()).wrap());
                ui.add(egui::Label::new(dim(&npub).monospace()).wrap());
                if m.silent.contains(&live::invite_id(&l.invite.secret)) {
                    ui.add(egui::Label::new(RichText::new("The host didn't answer the last time: the session may be over.").small().color(pal::warn())).wrap());
                }
                if !known {
                    ui.add(egui::Label::new(RichText::new("You haven't worked with this account before: check with them that it is theirs.").small().color(pal::warn())).wrap());
                }
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Join").strong()).hint("Close the project here and open theirs").clicked() {
                        gone = Some((i, true));
                    }
                    if ui.button("Ignore").hint("Take this invitation away for good").clicked() {
                        gone = Some((i, false));
                    }
                    if ui.button("Profile").hint("What this account says about itself on Nostr").clicked() {
                        who = Some(Who::new(&l.from, &name, pal::accent(), None));
                    }
                });
            });
        }
        if who.is_some() {
            m.who = who;
        }
        if let Some((i, yes)) = gone {
            let l = m.letters.remove(i);
            if yes {
                if remember(prefs, &l.from, &called(prefs, &l.from, &l.invite.name)) {
                    let _ = crate::settings::save(prefs);
                }
                m.joining = Some(l.invite);
                act = Some(Act::Join);
            } else {
                forget(prefs, live::invite_id(&l.invite.secret));
                act = Some(Act::Save);
            }
        }
        egui::CollapsingHeader::new(dim("Didn't get it? Paste an invitation")).id_salt("multi_paste").show(ui, |ui| {
            note(ui, "If the relays lose it, the host can copy the invitation next to your name and send it to you in any chat.");
            ui.horizontal(|ui| {
                let w = (ui.available_width() - ts(70.0)).clamp(60.0, ts(300.0));
                ui.add(egui::TextEdit::singleline(&mut m.code).hint_text("karvus-invite:…").desired_width(w));
                if ui.add_enabled(key.is_some() && !m.code.trim().is_empty(), egui::Button::new("Open")).clicked() {
                    let r = live::read_code(&m.code).and_then(|e| live::open_invite(&key.as_ref().ok_or_else(|| anyhow::anyhow!("Unlock an account first"))?.0, &e));
                    match r {
                        Ok((_, i)) if is_over(prefs, &i) => m.error = Some("That session is over: ask for a new invitation".into()),
                        Ok((from, invite)) => {
                            m.code.clear();
                            add_letter(m, from, invite);
                        }
                        Err(e) => m.error = Some(format!("{e:#}")),
                    }
                }
            });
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

fn is_over(prefs: &Settings, i: &Invite) -> bool {
    let id = live::invite_id(&i.secret);
    prefs.multiplayer.over.iter().any(|o| o.0 == id)
}

/// Don't show this invitation again (relays keep it for a while). True: that is new.
fn forget(prefs: &mut Settings, id: String) -> bool {
    let l = &mut prefs.multiplayer.over;
    l.retain(|o| o.1 > nostr::now());
    let new = !l.iter().any(|o| o.0 == id);
    if new {
        // (longer than any invitation is good for)
        l.push((id, nostr::now() + 3 * 24 * 3600));
    }
    new
}

/// Returns true when the settings changed.
fn listen(m: &mut MultiUi, key: Option<&Arc<Keys>>, prefs: &mut Settings) -> bool {
    let mut save = false;
    for id in std::mem::take(&mut m.ended) {
        save |= forget(prefs, id);
    }
    let Some(k) = key else {
        m.inbox = None;
        m.letters.clear();
        return save;
    };
    let me = k.pubkey_hex();
    // (a test never talks to real relays)
    if m.inbox.as_ref().is_none_or(|i| i.0 != me) && !cfg!(test) {
        m.letters.clear();
        m.inbox = Some((me, Inbox::start(k.clone(), &prefs.nostr.relays)));
    }
    let new: Vec<_> = m.inbox.iter().flat_map(|i| i.1.rx.try_iter().take(50)).collect();
    for e in new {
        match live::open_invite(k, &e) {
            Ok((f, i)) if !is_over(prefs, &i) => add_letter(m, f, i),
            Ok(_) => {}
            Err(_) => {
                for id in live::open_over(k, &e).unwrap_or_default() {
                    save |= forget(prefs, id);
                }
            }
        }
    }
    m.letters.retain(|l| l.invite.until > nostr::now() && !is_over(prefs, &l.invite));
    save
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
    let all = ui.available_rect_before_wrap();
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
    let mut warn = Vec::new();
    if c.people.iter().any(|p| p.id != c.me() && c.way(p.id) == Some(Way::Nostr)) {
        warn.push(((0, "nostr".into()), "Some of the connections go over Nostr: changes and chat work, files wait.".into()));
    }
    let n = c.waiting(d);
    if n > 0 {
        note(ui, format!("{n} sound{} still on the way", if n == 1 { "" } else { "s" }));
    }
    for t in &d.project.tracks {
        let l = shared::not_installed(t);
        if !l.is_empty() && t.frozen.is_none() {
            let names = l.join(", ");
            let text = format!("{names} isn't installed here, so “{}” plays without it. Someone who has it can right-click the track and send its sound.", t.name);
            warn.push(((t.id, names), text));
        }
    }
    warnings(m, warn, ui);
    plugins(m, c, prefs, ui, &mut act);
    ui.add_space(2.0);
    // side by side when there is room, else one of the two in all the room there is
    let apart = d.windows.is_open(Win::Chat);
    if ui.available_width() >= ts(720.0) {
        ui.columns(if apart { 2 } else { 3 }, |u| {
            for (i, u) in u.iter_mut().enumerate() {
                u.push_id(("multi_col", i), |ui| match i {
                    0 => scroll(ui, "multi_people", |ui| {
                        people(m, c, d, prefs, ui, &mut act);
                        common_plugins(c, d, prefs, ui, &mut act);
                    }),
                    1 => scroll(ui, "multi_files", |ui| files(m, c, ui, &mut act)),
                    _ => chat(m, c, d, prefs, ui, &mut act, true),
                });
            }
        });
    } else {
        if !apart {
            ui.horizontal(|ui| {
                let knocks = c.knocks.len();
                ui.selectable_value(&mut m.talk, false, if knocks > 0 { format!("People & files ({knocks})") } else { "People & files".into() });
                let t = if c.unread > 0 && !m.talk { format!("Chat ({})", c.unread) } else { "Chat".into() };
                ui.selectable_value(&mut m.talk, true, t);
                if m.talk {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| own_window(d, ui));
                }
            });
            ui.separator();
        }
        if m.talk && !apart {
            chat(m, c, d, prefs, ui, &mut act, false);
        } else {
            scroll(ui, "multi_all", |ui| {
                people(m, c, d, prefs, ui, &mut act);
                files(m, c, ui, &mut act);
                common_plugins(c, d, prefs, ui, &mut act);
            });
        }
    }
    drops(m, c, ui, all);
    act
}

/// What doesn't work fully, as one line that unfolds. Hidden ones stay away until the session
/// ends; a new one shows.
fn warnings(m: &mut MultiUi, mut all: Vec<((u64, String), String)>, ui: &mut Ui) {
    all.retain(|w| !m.hidden.contains(&w.0));
    if all.is_empty() {
        return;
    }
    ui.horizontal(|ui| {
        let (r, arrow) = ui.allocate_exact_size(egui::vec2(14.0, 18.0), egui::Sense::click());
        crate::ui::icons::fold(ui.painter(), r, m.warnings_open, pal::warn());
        let title = if all.len() == 1 { "1 warning".to_string() } else { format!("{} warnings", all.len()) };
        let line = label_leaving(ui, 60.0, egui::Label::new(RichText::new(title).color(pal::warn())).sense(egui::Sense::click()));
        if (arrow | line).hint("Show or fold away what doesn't work fully here").clicked() {
            m.warnings_open = !m.warnings_open;
        }
        if ui.small_button("Hide").hint("Put these away for this session. New ones still show.").clicked() {
            m.hidden.extend(all.iter().map(|w| w.0.clone()));
        }
    });
    if m.warnings_open {
        // (many of them leave room for the rest)
        egui::ScrollArea::vertical().id_salt("multi_warnings").max_height(ts(130.0)).auto_shrink([false, true]).show(ui, |ui| {
            for (_, text) in all {
                note(ui, text);
            }
        });
    }
}

fn scroll(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(ui, add);
}

/// Room for what is in a scroll area, beside its bar.
pub(super) fn scroll_size(ui: &Ui) -> f32 {
    (ui.available_width() - 8.0).max(20.0)
}

fn own_window(d: &mut DawState, ui: &mut Ui) {
    if ui.small_button("Own window").hint("The chat in a window of its own, which can go into the dock too").clicked() {
        d.show(Win::Chat);
    }
}

fn chat(m: &mut MultiUi, c: &mut Live, d: &mut DawState, prefs: &Settings, ui: &mut Ui, act: &mut Option<Act>, head: bool) {
    if head {
        ui.horizontal(|ui| {
            super::render::heading(ui, "Chat");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| own_window(d, ui));
        });
    }
    super::chat::talk(m, c, d, prefs, ui, act);
}

/// Settings from the others for plugins that aren't Karvus's own wait for a yes.
fn plugins(m: &mut MultiUi, c: &mut Live, prefs: &mut Settings, ui: &mut Ui, act: &mut Option<Act>) {
    let names: Vec<String> = c.plugins_asked().into_iter().map(String::from).collect();
    if names.is_empty() {
        return;
    }
    let list = names.join(", ");
    let mut yes = false;
    if m.later == names {
        ui.horizontal(|ui| {
            label_leaving(ui, 70.0, egui::Label::new(dim(format!("Settings of {list} are waiting")))).hint(&list);
            yes = ui.small_button("Load").hint("Put in the settings the others sent for these plugins").clicked();
        });
    } else {
        card(ui, |ui| {
            ui.add(egui::Label::new(format!("Load the settings the others sent for {list}?")).wrap());
            ui.add(egui::Label::new(dim("A plugin reads these with its own code, so only say yes when you trust everyone here. Until then the song plays without them. Karvus remembers a yes.")).wrap());
            ui.horizontal(|ui| {
                yes = ui.button(RichText::new("Load").strong()).clicked();
                if ui.button("Not now").clicked() {
                    m.later = names;
                }
            });
        });
    }
    if yes {
        let new = c.allow_plugins();
        prefs.multiplayer.plugins.extend(new);
        *act = Some(Act::Save);
    }
}

/// In a session, and allowed to share.
pub fn can_share(d: &DawState) -> bool {
    d.collab.as_ref().is_some_and(|c| c.sync.is_some() && !c.viewer())
}

/// Share files with everyone in the session, or ask about a folder.
pub fn share(d: &mut DawState, paths: &[PathBuf], ctx: &egui::Context) {
    let Some(c) = d.collab.as_mut() else { return };
    let r = give(&mut d.multi, c, paths, ctx);
    if d.multi.offer.is_some() {
        d.multi.talk = false;
        d.windows.show(Win::Multiplayer);
    }
    d.status = Some(match r {
        Ok(0) if d.multi.offer.is_some() => "Share this folder? See Multiplayer".into(),
        Ok(0) => "That is in the session already".into(),
        Ok(n) => format!("Sharing {n} file{} with the session", if n == 1 { "" } else { "s" }),
        Err(e) => format!("{e:#}"),
    });
}

/// Returns how many files are new to the session.
fn give(m: &mut MultiUi, c: &mut Live, paths: &[PathBuf], ctx: &egui::Context) -> anyhow::Result<usize> {
    let mut files: Vec<PathBuf> = Vec::new();
    for p in paths {
        if crate::platform::stat(p).is_ok_and(|s| s.is_dir()) {
            offer(m, p, ctx)?;
        } else if !c.is_shared(p) {
            files.push(p.clone());
        }
    }
    c.share(&files)?;
    Ok(files.len())
}

fn offer(m: &mut MultiUi, p: &Path, ctx: &egui::Context) -> anyhow::Result<()> {
    let p = folders::may_share(p)?;
    let (tx, rx) = channel();
    let (q, ctx) = (p.clone(), ctx.clone());
    std::thread::spawn(move || {
        let _ = tx.send(folders::count(&q, 100_000));
        ctx.request_repaint();
    });
    m.offer = Some((p, rx, None));
    Ok(())
}

/// Files dropped anywhere on the panel are shared: from outside, the Files tab or the bin.
fn drops(m: &mut MultiUi, c: &mut Live, ui: &mut Ui, all: egui::Rect) {
    let mut files = super::dropped_on(ui, all);
    let r = ui.interact(all, ui.scope_id().with("multi_drop"), egui::Sense::hover());
    let ready = c.sync.is_some() && !c.viewer();
    if ready && r.dnd_hover_payload::<PathBuf>().is_some_and(|p| !c.is_shared(&p)) {
        ui.painter().rect_stroke(all, cr(6.0), egui::Stroke::new(lw(2.0), pal::accent()), egui::StrokeKind::Inside);
    }
    files.extend(crate::ui::widgets::dropped::<PathBuf>(&r).filter(|p| !p.as_os_str().is_empty()).map(|p| (*p).clone()));
    if !files.is_empty() {
        if let Err(e) = give(m, c, &files, ui.ctx()) {
            m.error = Some(format!("{e:#}"));
        }
    }
}

/// The session's line in the project bin: what is on its way, and sharing what is added.
pub fn in_the_bin(d: &mut DawState, ui: &mut Ui) {
    let Some(mut c) = d.collab.take() else { return };
    if c.sync.is_some() {
        if !c.viewer() {
            let mut on = c.shares_adds();
            if ui.checkbox(&mut on, "Share what I add here").hint("Everyone in the multiplayer session gets a copy of what you add to this bin from now on").changed() {
                c.share_adds(d, on);
            }
        }
        let on_way: Vec<(f32, Option<f64>)> = c.bin.iter().filter_map(|b| match c.coming.get(&b.file)? {
            Coming::Part { done, size } => Some((*done as f32 / (*size).max(1) as f32, c.pace(&b.file))),
            Coming::Asked => Some((0.0, None)),
            _ => None,
        }).collect();
        if !on_way.is_empty() {
            let rate: f64 = on_way.iter().filter_map(|x| x.1).sum();
            let n = on_way.len();
            let t = format!("{n} shared file{} coming{}", if n == 1 { "" } else { "s" }, if rate > 0.0 { format!(", {}/s", size(rate as u64)) } else { String::new() });
            ui.add(egui::ProgressBar::new(on_way.iter().map(|x| x.0).sum::<f32>() / n as f32).text(t));
        }
    }
    d.collab = Some(c);
}

/// What happens in the session while its panels are closed: small cards at the lower right.
pub fn toasts(app: &mut crate::app::App, ui: &mut Ui) {
    const SECS: u64 = 7;
    let open = app.daw.is_open(Win::Multiplayer) && app.mode != crate::app::Mode::Video;
    let chat = open || (app.daw.is_open(Win::Chat) && app.mode != crate::app::Mode::Video);
    let Some(c) = &mut app.daw.collab else {
        app.daw.multi.looking = None;
        return;
    };
    if looked_up(&mut app.daw.multi, c, &mut app.prefs) {
        let _ = crate::settings::save(&app.prefs);
    }
    c.news.retain(|(t, _)| !chat && t.elapsed().as_secs() < SECS);
    if c.news.is_empty() && (open || c.knocks.is_empty()) {
        return;
    }
    let (mut answer, mut show) = (None, None);
    let m = &mut app.daw.multi;
    let prefs = &app.prefs;
    egui::Area::new(egui::Id::NULL.with("multi_toasts")).order(egui::Order::Foreground).anchor(egui::Align2::RIGHT_BOTTOM, vec2(-12.0, -36.0)).show(ui.ctx(), |ui| {
        ui.set_width(ts(270.0));
        for k in c.knocks.iter().filter(|_| !open).take(3) {
            toast(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(format!("{} wants to join", called(prefs, &k.npub, &k.name))).strong()).wrap());
                ui.add(egui::Label::new(dim(short(&nostr::npub_of(&k.npub))).monospace()).truncate()).hint(nostr::npub_of(&k.npub));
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
        for (_, l) in &c.news {
            let name = c.person(l.who).map_or_else(|| l.name.clone(), |p| called(prefs, &p.npub, &p.name));
            let text = match l.what {
                What::Said => l.text.clone(),
                What::Files => format!("shared {} file{}", l.files.len(), if l.files.len() == 1 { "" } else { "s" }),
                What::Came => "joined".into(),
                What::Went => "left".into(),
            };
            let r = toast(ui, |ui| {
                ui.horizontal(|ui| {
                    let tex = m.faces.get(ui.ctx(), l.who as u64, c.faces.get(&l.who));
                    faces::face(ui, tex.as_ref(), &name, color_of(l.who), ts(28.0));
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(RichText::new(&name).strong().color(color_of(l.who))).selectable(false).truncate());
                        ui.add(egui::Label::new(text).selectable(false).truncate());
                    });
                });
            });
            if r.clicked() {
                show = Some(l.what);
            }
        }
    });
    if let Some((who, yes)) = answer {
        if let Err(e) = c.answer(&who, yes) {
            m.error = Some(format!("{e:#}"));
        }
    }
    if let Some(what) = show {
        c.news.clear();
        m.talk = what == What::Said;
        // (the Video mode has no such panels)
        if app.mode == crate::app::Mode::Video {
            app.mode = crate::app::Mode::Daw;
        }
        app.daw.show(Win::Multiplayer);
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
}

fn toast(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> egui::Response {
    let r = ui.scope_builder(egui::UiBuilder::new().sense(egui::Sense::click()), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    });
    ui.add_space(4.0);
    r.response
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

fn people(m: &mut MultiUi, c: &mut Live, d: &mut DawState, prefs: &mut Settings, ui: &mut Ui, act: &mut Option<Act>) {
    super::render::heading(ui, "People");
    let mut answer = None;
    let mut who = None;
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
                if ui.button("Profile").hint("What this account says about itself on Nostr").clicked() {
                    who = Some(Who::new(&k.npub, &k.name, pal::accent(), None));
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
    let mut follow = None;
    let tempo = d.project.tempo();
    for p in &c.people {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                let name = if p.id == me { format!("{} (you)", p.name) } else { called(prefs, &p.npub, &p.name) };
                let tex = m.faces.get(ui.ctx(), p.id as u64, c.faces.get(&p.id));
                let mut show = faces::face_button(ui, tex.as_ref(), &p.name, color_of(p.id), ts(34.0));
                ui.vertical(|ui| {
                    let (conn, tip) = match c.way(p.id) {
                        Some(Way::Direct) => (" · direct", ", connected directly"),
                        Some(Way::Relayed) => (" · relayed", ", connected through a relay (it only passes on encrypted data)"),
                        Some(Way::Nostr) => (" · over Nostr", ". No connection could be made, so changes and chat go over Nostr relays, encrypted: slower, and without files. Karvus keeps trying to connect"),
                        None => ("", ""),
                    };
                    let what = if p.id == 0 { "host" } else if p.role == Role::Viewer { "viewer" } else { "editor" };
                    let own = p.id != me && host;
                    let here = c.here.get(&p.id).filter(|_| p.id != me);
                    ui.horizontal(|ui| {
                        show |= label_leaving(ui, if p.id == me { 4.0 } else { 100.0 }, egui::Label::new(RichText::new(&name).strong()).sense(egui::Sense::click())).hint(format!("{}\n{}{tip}\nClick: their Nostr profile", nostr::npub_of(&p.npub), p.name)).clicked();
                        if p.id != me {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let on = c.follow == Some(p.id);
                                if ui.add_enabled(c.can_follow(p.id), egui::Button::new("Follow").small().selected(on)).hint("Keep the arrangement where they are").clicked() {
                                    follow = Some((if on { None } else { Some(p.id) }, c.along));
                                }
                                if ui.add_enabled(here.is_some(), egui::Button::new("Go to").small()).hint("Show the place in the song where they are").clicked() {
                                    if let Some(h) = here {
                                        super::chat::go_to(d, h.beat);
                                        d.selected_track = h.track.filter(|t| d.project.track(*t).is_some()).or(d.selected_track);
                                    }
                                }
                            });
                        }
                    });
                    ui.horizontal(|ui| {
                        let mut t = format!("{}{conn}", if own { "" } else { what });
                        if let Some(h) = here {
                            t += &format!(" · {}bar {}", if h.playing { "playing, " } else { "" }, tempo.bar_beat_label(h.beat));
                            if let Some(n) = h.track.and_then(|t| d.project.track(t)) {
                                t += &format!(" · {}", n.name);
                            }
                        }
                        let t = t.trim_start_matches(" · ").to_string();
                        label_leaving(ui, if own { 150.0 } else { 4.0 }, egui::Label::new(dim(&t))).hint(&t);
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
                    if c.follow == Some(p.id) {
                        let mut along = c.along;
                        if ui.checkbox(&mut along, "Listen along").hint("Play, stop and jump when they do").changed() {
                            follow = Some((Some(p.id), along));
                        }
                    }
                });
                if show {
                    who = Some(Who::new(&p.npub, &called(prefs, &p.npub, &p.name), color_of(p.id), c.faces.get(&p.id).cloned()));
                }
            });
        });
    }
    if who.is_some() {
        m.who = who;
    }
    if let Some((who, along)) = follow {
        c.follow(who, along);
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
        ui.add(egui::TextEdit::singleline(&mut m.npub).hint_text("npub, nprofile or name@domain").desired_width(w)).hint("Their Nostr account: the public key (npub1… or nprofile1…; they find it in their own Multiplayer window), or a Nostr address like mika@example.com, which is looked up at that domain");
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
        if m.looking.is_some() {
            ui.spinner().on_hover_text("Looking up who has that name");
        } else if ui.add_enabled(!m.npub.trim().is_empty(), egui::Button::new("Invite")).hint("Send an invitation only they can read. It is good for a day").clicked() {
            m.error = None;
            if person::is_name(&m.npub) {
                let ctx = ui.ctx().clone();
                let nick = if m.nick.trim().is_empty() { person::nick(&m.npub) } else { m.nick.clone() };
                m.looking = Some(Looking { rx: person::find(&m.npub, move || ctx.request_repaint()), nick, role: m.role });
                m.npub.clear();
                m.nick.clear();
            } else {
                match person::read(&m.npub).and_then(|p| ask_in(c, prefs, p, &m.nick, m.role)) {
                    Ok(changed) => {
                        if changed {
                            *act = Some(Act::Save);
                        }
                        m.npub.clear();
                        m.nick.clear();
                    }
                    Err(e) => m.error = Some(format!("{e:#}")),
                }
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
pub(super) fn file_row(c: &Live, ui: &mut Ui, file: &str, name: &str, tip: String, act: &mut Option<Act>) {
    let Some(path) = c.store.file(file) else {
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

const COMMON_TIP: &str = "Plugins that someone lacks are gray in the lists. Off: they can be added, and are silent for who doesn't have them until you send them the track's sound";

/// Which plugins of the song someone lacks.
fn common_plugins(c: &Live, d: &DawState, prefs: &mut Settings, ui: &mut Ui, act: &mut Option<Act>) {
    if c.people.len() < 2 {
        return;
    }
    ui.add_space(6.0);
    super::render::heading(ui, "Plugins");
    if ui.checkbox(&mut prefs.multiplayer.common_plugins, "Only plugins everyone has").hint(COMMON_TIP).changed() {
        *act = Some(Act::Save);
    }
    let all = c.common();
    let silent: Vec<&str> = all.people.values().filter(|p| p.1.is_none()).map(|p| p.0.as_str()).collect();
    if !silent.is_empty() {
        ui.add(egui::Label::new(dim(format!("Not known yet what is installed at {}'s", silent.join(", ")))).truncate());
    }
    let used = crate::collab::common::plugins_of(&d.project);
    let mut fine = true;
    for r in &used {
        let l = all.lacking(r);
        if !l.is_empty() {
            fine = false;
            ui.horizontal(|ui| {
                label_leaving(ui, 0.0, egui::Label::new(RichText::new(format!("{} ({}): {}", r.name, r.format.label(), crate::collab::common::why(&l))).small().color(pal::warn()))).hint(format!("Without it: {}. Right-click a track that plays it to send them its sound", l.join(", ")));
            });
        }
    }
    if fine && silent.is_empty() {
        ui.label(dim(if used.is_empty() { "The song only uses Karvus's own devices so far." } else { "Everyone has the plugins of this song." }));
    }
}

fn files(m: &mut MultiUi, c: &mut Live, ui: &mut Ui, act: &mut Option<Act>) {
    super::render::heading(ui, "Session bin");
    let ready = c.sync.is_some() && !c.viewer();
    let mut err = None;
    ui.horizontal(|ui| {
        if ui.add_enabled(ready && m.pick_files.is_none(), egui::Button::new("Share files…")).hint("Send everyone a copy of sounds, videos or pictures. Nothing else on your computer can be seen").clicked() {
            m.pick_files = Some(dialog::pick_files(dialog::new().add_filter("Sounds, videos, pictures", &blobs::KINDS)));
        }
        if c.busy_sharing() > 0 {
            ui.spinner();
            ui.label(dim(format!("{} to go", c.busy_sharing())));
        }
    });
    if let Some(l) = dialog::take(&mut m.pick_files, ui.ctx()).flatten() {
        err = give(m, c, &l, ui.ctx()).err().map(|e| format!("{e:#}"));
    }
    let mut off = None;
    let mut allow = None;
    for b in c.bin.clone() {
        ui.horizontal(|ui| {
            let mine = b.who == c.me();
            let by = c.person(b.who).map_or("someone who left", |p| p.name.as_str()).to_string();
            let room = if mine || c.is_host() { 104.0 } else { 80.0 };
            let w = (ui.available_width() - ts(room)).max(30.0);
            ui.allocate_ui(vec2(w, ui.spacing().interact_size.y), |ui| {
                ui.set_max_width(w);
                file_row(c, ui, &b.file, &b.name, format!("{} · {} · from {by}", b.name, size(b.size)), act);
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
        note(ui, "Drop files on this panel, or right-click them in the Files tab: everyone in the session gets a copy, in their project bin too.");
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
    // (in a row, so that it doesn't take all the width in a column)
    let b = ui.horizontal(|ui| ui.add_enabled(ready && m.pick_folder.is_none(), egui::Button::new("Share a folder…"))).inner;
    if b.hint("Let the others look into a folder and get sounds, videos and pictures out of it. Read-only, until the session ends").clicked() {
        m.pick_folder = Some(dialog::pick_folder(dialog::new()));
    }
    if let Some(p) = dialog::take(&mut m.pick_folder, ui.ctx()).flatten() {
        if let Err(e) = offer(m, &p, ui.ctx()) {
            err = Some(format!("{e:#}"));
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
            let k = *done as f32 / (*size).max(1) as f32;
            let r = ui.add(egui::ProgressBar::new(k).desired_width(ts(56.0)).text(RichText::new(format!("{:.0}%", k * 100.0)).small()));
            if let Some(p) = c.pace(file) {
                r.hint(format!("{} a second", self::size(p as u64)));
            }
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
        let left: Vec<Spot> = list.iter().filter(|e| !e.dir).map(|e| {
            let mut s = at.clone();
            s.2.push(e.name.clone());
            s
        }).filter(|s| !c.fetching(s) && !matches!(c.fetched.get(s), Some(Ok(_)))).take(200).collect();
        if left.len() > 1 {
            let bytes: u64 = list.iter().filter(|e| !e.dir && left.iter().any(|s| s.2.last() == Some(&e.name))).map(|e| e.size).sum();
            if ui.small_button(format!("Get these {} ({})", left.len(), size(bytes))).hint("Copies of all files right in this folder").clicked() {
                left.into_iter().for_each(|s| c.fetch(s));
            }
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
                        Some(Ok(f)) => file_row(c, ui, f, &e.name, format!("{} · {}", e.name, size(e.size)), act),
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

/// Multiplayer in the Settings window.
pub fn settings(d: &mut DawState, prefs: &mut Settings, ui: &mut Ui) {
    let s = &mut prefs.multiplayer;
    ui.checkbox(&mut s.to_bin, "Put files that others share into the project bin").hint("In its folder “Shared”");
    ui.checkbox(&mut s.common_plugins, "Only add plugins that everyone in the session has").hint(COMMON_TIP);
    ui.checkbox(&mut s.pointer, "Let the others see my pointer in the arrangement");
    ui.horizontal_wrapped(|ui| {
        ui.label(dim("Largest file"));
        ui.add(egui::DragValue::new(&mut s.max_file_mb).range(1..=16384).suffix(" MB"));
        ui.label(dim("all of a session"));
        ui.add(egui::DragValue::new(&mut s.room_gb).range(1..=500).suffix(" GB"));
    });
    ui.horizontal_wrapped(|ui| {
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
    ui.separator();
    let mut k = std::mem::take(&mut d.multi.kept);
    if k.at.is_none_or(|t| t.elapsed().as_secs() >= 5) && k.job.is_none() {
        k.at = Some(std::time::Instant::now());
        let (used, ctx, (tx, rx)) = (crate::daw::file::used_files(d), ui.ctx().clone(), channel());
        std::thread::spawn(move || {
            let _ = tx.send(kept::list(&kept::sessions_dir(), &used, &crate::daw::file::autosave_dir()));
            ctx.request_repaint();
        });
        k.job = Some(rx);
    }
    if let Some(l) = k.job.as_ref().and_then(|j| j.try_recv().ok()) {
        (k.list, k.job) = (Some(l), None);
    }
    shared_files(&mut k, &kept::sessions_dir(), ui);
    d.multi.kept = k;
}

/// The files sessions left here, and clearing them.
fn shared_files(k: &mut KeptUi, all: &Path, ui: &mut Ui) {
    let Some(list) = k.list.clone() else {
        ui.label(dim("Looking at the files of earlier sessions…"));
        return;
    };
    if let Some(e) = &k.error {
        ui.add(egui::Label::new(RichText::new(e).small().color(pal::warn())).wrap());
    }
    if list.is_empty() {
        ui.label(dim("No files of earlier sessions are kept."));
        return;
    }
    let bytes = |l: &[&kept::Kept]| size(l.iter().map(|k| k.bytes).sum());
    let free: Vec<&kept::Kept> = list.iter().filter(|k| k.busy.is_none()).collect();
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Files of sessions: {}", bytes(&list.iter().collect::<Vec<_>>())));
        if ui.small_button("Show folder").clicked() {
            let _ = crate::platform::show_in_file_manager(all);
        }
        if ui.add_enabled(!free.is_empty(), egui::Button::new("Clear all…").small()).hint("Delete the files of every session that isn't in use").clicked() {
            k.sure = free.iter().map(|k| k.path.clone()).collect();
        }
    });
    let sure: Vec<&kept::Kept> = free.iter().filter(|x| k.sure.contains(&x.path)).copied().collect();
    if !sure.is_empty() {
        let mut done = false;
        card(ui, |ui| {
            let what = match sure.as_slice() {
                [one] => format!("“{}”", one.name),
                l => format!("{} sessions", l.len()),
            };
            ui.add(egui::Label::new(RichText::new(format!("Delete the files of {what} ({})?", bytes(&sure))).strong()).wrap());
            note(ui, "Songs you saved with this version have their own copies. Songs saved with an older one, and other songs you put these files into without saving them from the session, lose their videos and pictures.");
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Delete").color(pal::error())).clicked() {
                    let bad: Vec<String> = sure.iter().filter_map(|x| kept::clear(all, x).err()).map(|e| format!("{e:#}")).collect();
                    k.error = (!bad.is_empty()).then(|| bad.join("; "));
                    done = true;
                }
                if ui.button("Keep").clicked() {
                    k.sure.clear();
                }
            });
        });
        if done {
            k.sure.clear();
            (k.at, k.job) = (None, None);
        }
    }
    egui::ScrollArea::vertical().id_salt("multi_kept").max_height(ts(160.0)).show(ui, |ui| {
        for x in &list {
            ui.horizontal(|ui| {
                label_leaving(ui, 120.0, egui::Label::new(&x.name)).hint(format!("{}\n{} file{}", x.name, x.files, if x.files == 1 { "" } else { "s" }));
                ui.label(dim(size(x.bytes)));
                match x.busy {
                    Some(why) => {
                        ui.label(dim("in use")).hint(why);
                    }
                    None => {
                        if ui.small_button("Clear…").clicked() {
                            k.sure = vec![x.path.clone()];
                        }
                    }
                }
            });
        }
    });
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
        // (a heading may say the same as the button under it)
        let mut same = texts.iter().filter(|t| t.0 == text);
        let pos = if text == "Invite" { same.next_back() } else { same.next() }.unwrap_or_else(|| panic!("no {text:?} in {texts:?}")).1.center();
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
            p.nostr.accounts.push(crate::settings::NostrAccount { id: "aa".into(), name: "Me".into(), npub: k.npub(), open: false });
            p.nostr.current = "aa".into();
            d.share.unlock_for_test("aa", k);
            assert_eq!(click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Host this song"), Some(Act::Host));
            // the box for an invitation as text is folded away until it is wanted
            assert!(!frame(&ctx, &mut d, &mut p, vec2(size.x, 900.0), vec![]).1.iter().any(|t| t.0 == "Open"));
            click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Didn't get it? Paste an invitation");
            d.multi.code = "hello".into();
            click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Open");
            assert!(d.multi.error.take().is_some());
            let addr = iroh::SecretKey::from_bytes(&[5; 32]).public().into();
            let from = Keys::generate().unwrap().pubkey_hex();
            add_letter(&mut d.multi, from.clone(), Invite { v: 1, secret: String::new(), title: "summer collab".into(), name: "Mika".into(), addr, until: u64::MAX, post: String::new(), relays: Vec::new() });
            assert_eq!(click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Join"), Some(Act::Join));
            assert!(d.multi.joining.is_some() && d.multi.letters.is_empty());
            // one that is over, or was turned down, doesn't come back
            let i = |s: &str| Invite { secret: s.into(), ..d.multi.joining.clone().unwrap() };
            let (a, b) = (i("a"), i("b"));
            add_letter(&mut d.multi, from.clone(), a.clone());
            d.multi.ended.push(live::invite_id("a"));
            assert_eq!(frame(&ctx, &mut d, &mut p, size, vec![]).0, Some(Act::Save));
            assert!(d.multi.letters.is_empty() && is_over(&p, &a) && !is_over(&p, &b));
            add_letter(&mut d.multi, from.clone(), b.clone());
            assert_eq!(click(&ctx, &mut d, &mut p, vec2(size.x, 900.0), "Ignore"), Some(Act::Save));
            assert!(is_over(&p, &b));
            frame(&ctx, &mut d, &mut p, size, vec![]);
        }
    }

    #[test]
    fn clearing_the_files_of_sessions() {
        let all = scratch("multi_kept");
        for n in ["one", "two"] {
            std::fs::create_dir_all(all.join(n)).unwrap();
            std::fs::write(all.join(n).join("kick.wav"), [0; 5000]).unwrap();
        }
        let ctx = egui::Context::default();
        let mut k = KeptUi { list: Some(kept::list(&all, &HashSet::from([all.join("two/kick.wav")]), &all.join("none"))), ..Default::default() };
        let click = |k: &mut KeptUi, text: &str| {
            let mut pos = None;
            for i in 0..5 {
                let events = match (i, pos) {
                    (2, Some(p)) => vec![Event::PointerMoved(p)],
                    (3 | 4, Some(pos)) => vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: i == 3, modifiers: Default::default() }],
                    _ => vec![],
                };
                let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 500.0))), events, ..Default::default() };
                let out = ctx.run_ui(input, |ui| shared_files(k, &all, ui));
                pos = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect().center()),
                    _ => None,
                }).or(pos);
            }
            assert!(pos.is_some(), "no {text}");
        };
        click(&mut k, "Clear…");
        click(&mut k, "Keep");
        assert!(all.join("one").exists() && k.sure.is_empty());
        click(&mut k, "Clear all…");
        click(&mut k, "Delete");
        assert!(!all.join("one").exists() && all.join("two/kick.wav").exists() && k.error.is_none());
        let _ = std::fs::remove_dir_all(&all);
    }

    /// Folded at first; Hide puts them away, and only a new one comes back.
    #[test]
    fn warnings_fold_and_hide() {
        let ctx = egui::Context::default();
        let mut m = MultiUi::default();
        let run = |m: &mut MultiUi, n: u64, events: Vec<Event>| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(330.0, 400.0))), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| {
                warnings(m, (0..n).map(|i| ((i, "Synth".to_string()), format!("track {i} lacks it"))).collect(), ui);
                assert!(ui.min_rect().width() <= 331.0 && ui.min_rect().height() < 200.0);
            });
            let texts: Vec<(String, egui::Pos2)> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.visual_bounding_rect().center())),
                _ => None,
            }).collect();
            texts
        };
        let click = |m: &mut MultiUi, n: u64, what: &str| {
            run(m, n, vec![]);
            let pos = run(m, n, vec![]).into_iter().find(|t| t.0 == what).unwrap_or_else(|| panic!("no {what}")).1;
            run(m, n, vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                run(m, n, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
            run(m, n, vec![]).into_iter().map(|t| t.0).collect::<Vec<_>>()
        };
        assert!(click(&mut m, 40, "40 warnings").contains(&"track 0 lacks it".to_string()));
        assert_eq!(click(&mut m, 40, "40 warnings"), ["40 warnings", "Hide"]);
        assert!(click(&mut m, 40, "Hide").is_empty());
        assert_eq!(click(&mut m, 41, "1 warning"), ["1 warning", "Hide", "track 40 lacks it"]);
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
            frame(&ctx, &mut h, &mut p, size, vec![]);
            let t = frame(&ctx, &mut h, &mut p, size, vec![]).1;
            for want in ["End session", "Remove", "Invite", "Follow"] {
                assert!(t.iter().any(|t| t.0 == want), "no {want} at {size:?}: {t:?}");
            }
            assert_eq!(t.iter().any(|t| t.0 == "Send"), size.x > 1000.0);
        }
        // a narrow window has the chat behind a tab, with all the room; or it is a window of its own
        let small = vec2(330.0, 700.0);
        click(&ctx, &mut h, &mut p, small, "Chat");
        let t = frame(&ctx, &mut h, &mut p, small, vec![]).1;
        assert!(t.iter().any(|t| t.0 == "Send" && t.1.top() > 600.0) && !t.iter().any(|t| t.0 == "Remove"), "{t:?}");
        click(&ctx, &mut h, &mut p, small, "Own window");
        assert!(h.windows.is_open(Win::Chat));
        frame(&ctx, &mut h, &mut p, small, vec![]);
        let t = frame(&ctx, &mut h, &mut p, small, vec![]).1;
        assert!(!t.iter().any(|t| t.0 == "Send") && t.iter().any(|t| t.0 == "Remove"), "{t:?}");
        h.windows.hide(Win::Chat);
        h.multi.talk = false;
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
        until(&mut [&mut h, &mut a], "chat", |x| crate::collab::live::tests::said(x[0]).len() == 1);
        assert!(frame(&ctx, &mut h, &mut p, size, vec![]).1.iter().any(|t| t.0 == "on it"));
        // someone else is asked in by their nprofile: where they are found is kept for the next time
        let known = "nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p";
        (h.multi.npub, h.multi.nick) = (format!("nostr:{known}"), "Kim".into());
        assert_eq!(click(&ctx, &mut h, &mut p, size, "Invite"), Some(Act::Save));
        let kim = person::read(known).unwrap();
        assert!(h.multi.npub.is_empty() && h.multi.error.is_none());
        assert!(p.multiplayer.contacts.iter().any(|k| k.name == "Kim" && k.npub == nostr::npub_of(&kim.key) && k.relays == kim.relays));
        assert!(h.collab.as_ref().unwrap().guestlist.iter().any(|g| g.npub == kim.key));
        // a name is looked up first (here: by hand)
        let mut look = |r: Result<Person, String>| {
            let (tx, rx) = channel();
            h.multi.looking = Some(Looking { rx, nick: "mika".into(), role: Role::Viewer });
            assert!(!looked_up(&mut h.multi, h.collab.as_mut().unwrap(), &mut p) && h.multi.looking.is_some());
            tx.send(r).unwrap();
            let saved = looked_up(&mut h.multi, h.collab.as_mut().unwrap(), &mut p);
            assert!(h.multi.looking.is_none());
            (saved, h.multi.error.take())
        };
        let mika = Keys::generate().unwrap().pubkey_hex();
        assert_eq!(look(Ok(Person { key: mika.clone(), relays: vec![] })), (true, None));
        assert_eq!(look(Err("x.com: nobody".into())), (false, Some("x.com: nobody".into())));
        let c = h.collab.as_ref().unwrap();
        assert!(c.guestlist.iter().any(|g| g.npub == mika && g.role == Role::Viewer));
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
