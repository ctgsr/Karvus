//! Share on Nostr: post a finished render. The file goes to a Blossom media server and a
//! signed post with its link goes to the relays. Opened from the Render window; nothing is
//! sent before the user clicks Publish.

use crate::app::App;
use crate::nostr::{self, Keys, PostKind};
use crate::ui::theme::*;
use egui::{RichText, Ui};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Making or bringing a key.
#[derive(Default, PartialEq)]
enum KeySetup {
    #[default]
    No,
    Create,
    Import,
}

#[derive(Default)]
pub struct ShareUi {
    /// The file being shared (the window is open while set).
    pub file: Option<PathBuf>,
    /// Width and height, for a video.
    pub dim: Option<(u32, u32)>,
    /// The unlocked key, kept for the session.
    keys: Option<Arc<Keys>>,
    password: String,
    password2: String,
    nsec: String,
    setup: KeySetup,
    show_secret: bool,
    confirm_forget: bool,
    title: String,
    text: String,
    new_relay: String,
    new_server: String,
    error: Option<String>,
    job: Option<nostr::Job>,
    done: Option<Result<nostr::Done, String>>,
}

impl ShareUi {
    /// Open the window on `file`.
    pub fn open(&mut self, file: PathBuf, dim: Option<(u32, u32)>, title: &str) {
        if self.file.as_ref() != Some(&file) {
            self.done = None;
            self.title = title.to_string();
        }
        self.file = Some(file);
        self.dim = dim;
        self.error = None;
    }

    fn wipe_secrets(&mut self) {
        self.password.clear();
        self.password2.clear();
        self.nsec.clear();
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if app.daw.share.file.is_none() {
        return;
    }
    let mut open = true;
    egui::Window::new("Share on Nostr")
        .id(egui::Id::NULL.with("karvus_share"))
        .open(&mut open)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ui.ctx().content_rect().center())
        .collapsible(false)
        .resizable(false)
        .default_width(440.0)
        .show(ui.ctx(), |ui| body(app, ui));
    let s = &mut app.daw.share;
    if let Some(job) = &s.job {
        if let Ok(r) = job.rx.try_recv() {
            s.done = Some(r);
            s.job = None;
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
    if !open {
        if let Some(j) = &s.job {
            j.cancel.store(true, Ordering::Relaxed);
        }
        s.file = None;
        s.wipe_secrets();
        s.setup = KeySetup::No;
        s.show_secret = false;
        s.confirm_forget = false;
    }
}

fn save_prefs(app: &mut App) {
    app.prefs.sanitize();
    if let Err(e) = crate::settings::save(&app.prefs) {
        app.daw.share.error = Some(format!("Couldn't save the settings: {e}"));
    }
}

fn dim_label(t: &str) -> RichText {
    RichText::new(t).small().color(pal::text_dim())
}

fn body(app: &mut App, ui: &mut Ui) {
    let Some(file) = app.daw.share.file.clone() else { return };
    let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    let video = nostr::is_video(&file);
    ui.label(RichText::new(file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).strong()).on_hover_text(file.display().to_string());
    let what = match (video, app.daw.share.dim) {
        (true, Some((w, h))) => format!("video {w}×{h}"),
        (true, None) => "video".into(),
        _ => "audio".into(),
    };
    ui.label(dim_label(&format!("{what} · {:.1} MB", size as f64 / 1e6)));
    if !file.exists() {
        ui.label(RichText::new("The file isn't there any more: render it again.").color(pal::warn()));
        return;
    }

    account(app, ui);
    let busy = app.daw.share.job.is_some();
    ui.add_enabled_ui(!busy, |ui| {
        post(app, ui, video);
        destinations(app, ui);
    });

    ui.add_space(8.0);
    let s = &app.daw.share;
    let n = &app.prefs.nostr;
    let server = n.servers.first().cloned();
    match &server {
        Some(sv) => ui.label(dim_label(&format!("The file will be uploaded to {sv} and the post sent to {} relay{}. Posts on Nostr are public, and deleting them later is only a request that relays may ignore.", n.relays.len(), if n.relays.len() == 1 { "" } else { "s" }))),
        None => ui.label(RichText::new("Add a media server to upload the file to.").small().color(pal::warn())),
    };
    let ready = s.keys.is_some() && server.is_some() && !n.relays.is_empty() && !busy;
    let b = egui::Button::new(RichText::new("Publish").strong().size(15.0).color(egui::Color32::BLACK)).fill(pal::accent()).min_size(egui::vec2(ui.available_width(), 30.0));
    let hint = if s.keys.is_none() { "Unlock or create a key first" } else { "Upload the file and post it" };
    if ui.add_enabled(ready, b).on_hover_text(hint).on_disabled_hover_text(hint).clicked() {
        let s = &mut app.daw.share;
        let n = &app.prefs.nostr;
        let post = nostr::Post { kind: if video { n.post_kind } else { PostKind::Note }, title: s.title.clone(), text: s.text.clone(), hashtags: nostr::parse_hashtags(&n.hashtags), dim: if video { s.dim } else { None } };
        if let Some(k) = &s.keys {
            s.done = None;
            s.job = Some(nostr::start(k.clone(), file.clone(), post, n.servers.clone(), n.relays.clone()));
        }
    }
    let s = &mut app.daw.share;
    if let Some(job) = &s.job {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(job.stage.lock().clone());
            if ui.small_button("Cancel").clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        });
    }
    match &s.done {
        Some(Ok(d)) => {
            let ok = d.relays.iter().filter(|r| r.1.is_ok()).count();
            let c = if ok > 0 { pal::good() } else { pal::warn() };
            ui.label(RichText::new(format!("Posted to {ok} of {} relays", d.relays.len())).color(c));
            for (r, res) in &d.relays {
                if let Err(e) = res {
                    ui.label(RichText::new(e).small().color(pal::warn())).on_hover_text(r);
                }
            }
            ui.horizontal(|ui| {
                ui.label(dim_label("File"));
                ui.add(egui::Label::new(RichText::new(&d.url).monospace().small()).truncate());
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(d.url.clone());
                }
            });
            ui.horizontal(|ui| {
                ui.label(dim_label("Post"));
                ui.add(egui::Label::new(RichText::new(&d.note).monospace().small()).truncate());
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(d.note.clone());
                }
            });
        }
        Some(Err(e)) => {
            ui.label(RichText::new(format!("Not shared: {e}")).color(pal::warn()));
        }
        None => {}
    }
}

/// The key: create, bring, unlock, lock, back up, forget.
fn account(app: &mut App, ui: &mut Ui) {
    super::render::heading(ui, "Account");
    if account_body(&mut app.daw.share, &mut app.prefs.nostr, ui) {
        save_prefs(app);
    }
}

/// Returns true when the settings changed (the npub).
fn account_body(s: &mut ShareUi, prefs: &mut crate::settings::NostrSettings, ui: &mut Ui) -> bool {
    let saved = nostr::saved_key();
    let npub = prefs.npub.clone();
    let mut save = false;
    if let Some(e) = &s.error {
        ui.label(RichText::new(e).small().color(pal::warn()));
    }
    if let Some(k) = s.keys.clone() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(short(&k.npub())).monospace()).on_hover_text(k.npub());
            if ui.small_button("Copy").on_hover_text("Copy your public key (npub)").clicked() {
                ui.ctx().copy_text(k.npub());
            }
            if ui.small_button("Lock").on_hover_text("Forget the unlocked key until you enter the password again").clicked() {
                s.keys = None;
                s.show_secret = false;
            }
        });
        ui.horizontal(|ui| {
            if ui.small_button(if s.show_secret { "Hide secret key" } else { "Show secret key…" }).on_hover_text("For a backup, or to use the same account in another app").clicked() {
                s.show_secret = !s.show_secret;
            }
            if !s.confirm_forget {
                if ui.small_button("Forget key…").clicked() {
                    s.confirm_forget = true;
                }
            } else {
                ui.label(RichText::new("Without a backup the account is gone.").small().color(pal::warn()));
                if ui.small_button("Forget").clicked() {
                    match nostr::forget_key() {
                        Ok(()) => {
                            s.keys = None;
                            s.show_secret = false;
                            prefs.npub.clear();
                            save = true;
                        }
                        Err(e) => s.error = Some(format!("Couldn't remove the key: {e}")),
                    }
                    s.confirm_forget = false;
                }
                if ui.small_button("Keep").clicked() {
                    s.confirm_forget = false;
                }
            }
        });
        if s.show_secret && s.keys.is_some() {
            ui.label(RichText::new("Anyone with this key can post as you. Keep it private.").small().color(pal::warn()));
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(k.nsec()).monospace().small()).truncate());
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(k.nsec());
                }
            });
        }
        return save;
    }
    if let Some(enc) = saved {
        if !npub.is_empty() {
            ui.label(RichText::new(short(&npub)).monospace()).on_hover_text(&npub);
        }
        let mut go = false;
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut s.password).password(true).hint_text("Password").desired_width(200.0));
            go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            go |= ui.add_enabled(!s.password.is_empty(), egui::Button::new("Unlock")).clicked();
        });
        if go {
            match nostr::decrypt_key(&enc, &s.password) {
                Ok(k) => {
                    s.error = None;
                    let pk = k.npub();
                    s.keys = Some(Arc::new(k));
                    s.wipe_secrets();
                    if prefs.npub != pk {
                        prefs.npub = pk;
                        save = true;
                    }
                }
                Err(e) => {
                    s.error = Some(format!("{e:#}"));
                    s.password.clear();
                }
            }
        }
        return save;
    }
    // no key yet
    ui.horizontal(|ui| {
        ui.selectable_value(&mut s.setup, KeySetup::Create, "Create a key");
        ui.selectable_value(&mut s.setup, KeySetup::Import, "Use my key (nsec)");
    });
    if s.setup == KeySetup::No {
        ui.label(dim_label("A Nostr key is your account: posts are signed with it."));
        return save;
    }
    if s.setup == KeySetup::Import {
        ui.add(egui::TextEdit::singleline(&mut s.nsec).password(true).hint_text("nsec1…").desired_width(f32::INFINITY));
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut s.password).password(true).hint_text("New password").desired_width(150.0));
        ui.add(egui::TextEdit::singleline(&mut s.password2).password(true).hint_text("Repeat it").desired_width(150.0));
    });
    ui.label(dim_label(&format!("The key is saved encrypted with this password (NIP-49) in {}. Karvus can't recover a forgotten password.", crate::ui::home_short(&nostr::key_path()))));
    let mismatch = !s.password2.is_empty() && s.password != s.password2;
    if mismatch {
        ui.label(RichText::new("The passwords differ.").small().color(pal::warn()));
    }
    let can = s.password.chars().count() >= 8 && s.password == s.password2 && (s.setup == KeySetup::Create || !s.nsec.trim().is_empty());
    if s.password.chars().count() < 8 && !s.password.is_empty() {
        ui.label(dim_label("Use at least 8 characters."));
    }
    if ui.add_enabled(can, egui::Button::new("Save key")).clicked() {
        let r = (|| -> anyhow::Result<Keys> {
            let k = if s.setup == KeySetup::Create { Keys::generate()? } else { Keys::from_secret(&s.nsec)? };
            nostr::save_key(&nostr::encrypt_key(&k, &s.password, nostr::LOG_N)?)?;
            Ok(k)
        })();
        match r {
            Ok(k) => {
                s.error = None;
                s.wipe_secrets();
                s.setup = KeySetup::No;
                // a new key: offer the backup right away
                s.show_secret = true;
                prefs.npub = k.npub();
                s.keys = Some(Arc::new(k));
                save = true;
            }
            Err(e) => s.error = Some(format!("{e:#}")),
        }
    }
    save
}

fn short(npub: &str) -> String {
    if npub.len() > 24 { format!("{}…{}", &npub[..14], &npub[npub.len() - 8..]) } else { npub.to_string() }
}

fn post(app: &mut App, ui: &mut Ui, video: bool) {
    super::render::heading(ui, "Post");
    let mut changed = false;
    let n = &mut app.prefs.nostr;
    let s = &mut app.daw.share;
    if video {
        ui.horizontal(|ui| {
            ui.label(dim_label("Post as"));
            changed |= ui.selectable_value(&mut n.post_kind, PostKind::Note, "Note").on_hover_text("A text note with the link: every Nostr app shows it").changed();
            changed |= ui.selectable_value(&mut n.post_kind, PostKind::Video, "Video event").on_hover_text("A NIP-71 video (vertical videos as shorts): shown by video apps").changed();
        });
    }
    ui.add(egui::TextEdit::singleline(&mut s.title).hint_text("Title").desired_width(f32::INFINITY));
    ui.add(egui::TextEdit::multiline(&mut s.text).hint_text("Description").desired_rows(3).desired_width(f32::INFINITY));
    ui.horizontal(|ui| {
        ui.label(dim_label("Hashtags"));
        let r = ui.add(egui::TextEdit::singleline(&mut n.hashtags).hint_text("karvus music").desired_width(f32::INFINITY));
        changed |= r.lost_focus();
    });
    if changed {
        save_prefs(app);
    }
}

/// Editable list of addresses; returns true when it changed.
fn url_list(ui: &mut Ui, list: &mut Vec<String>, new: &mut String, hint: &str, check: fn(&str) -> anyhow::Result<()>, err: &mut Option<String>) -> bool {
    let mut changed = false;
    let mut remove = None;
    for (i, u) in list.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui.small_button("Remove").clicked() {
                remove = Some(i);
            }
            ui.label(RichText::new(u).monospace().small());
        });
    }
    if let Some(i) = remove {
        list.remove(i);
        changed = true;
    }
    ui.horizontal(|ui| {
        let r = ui.add(egui::TextEdit::singleline(new).hint_text(hint).desired_width(260.0));
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (ui.add_enabled(!new.trim().is_empty(), egui::Button::new("Add")).clicked() || enter) && !new.trim().is_empty() {
            let u = new.trim().trim_end_matches('/').to_string();
            match check(&u) {
                Ok(()) => {
                    if !list.contains(&u) {
                        list.push(u);
                        changed = true;
                    }
                    new.clear();
                    *err = None;
                }
                Err(e) => *err = Some(format!("{e:#}")),
            }
        }
    });
    changed
}

fn destinations(app: &mut App, ui: &mut Ui) {
    super::render::heading(ui, "Where");
    let n = &mut app.prefs.nostr;
    let s = &mut app.daw.share;
    let mut changed = false;
    ui.label(RichText::new("Media servers (Blossom)").strong()).on_hover_text("The file is uploaded to the first one that takes it. Servers have their own size limits and rules; some need an account.");
    changed |= url_list(ui, &mut n.servers, &mut s.new_server, "https://…", nostr::check_server, &mut s.error);
    if n.servers.is_empty() && ui.small_button("Add the default servers").on_hover_text(nostr::DEFAULT_SERVERS.join("\n")).clicked() {
        n.servers = nostr::DEFAULT_SERVERS.iter().map(|s| s.to_string()).collect();
        changed = true;
    }
    ui.label(RichText::new("Relays").strong()).on_hover_text("Where the post is sent");
    changed |= url_list(ui, &mut n.relays, &mut s.new_relay, "wss://…", nostr::check_relay, &mut s.error);
    if n.relays.is_empty() && ui.small_button("Add the default relays").on_hover_text(nostr::DEFAULT_RELAYS.join("\n")).clicked() {
        n.relays = nostr::DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect();
        changed = true;
    }
    if changed {
        save_prefs(app);
    }
}
