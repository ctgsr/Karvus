//! Share on Nostr: post a finished render. The file goes to a Blossom media server and a
//! signed post with its link goes to the relays. Opened from the Render window; nothing is
//! sent before the user clicks Publish.

use crate::ui::HintExt as _;
use crate::app::App;
use crate::nostr::{self, Keys, PostKind};
use crate::ui::theme::*;
use egui::{RichText, Ui};
use std::collections::HashMap;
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

/// Is the secret key on the screen?
#[derive(Clone, Copy, Default, PartialEq)]
enum Secret {
    #[default]
    Hidden,
    /// "Are you sure?"
    Asked,
    Shown,
}

#[derive(Default)]
pub struct ShareUi {
    /// The file being shared (the window is open while set).
    pub file: Option<PathBuf>,
    /// The current account's profile, in Settings.
    pub(super) profile: super::profile::ProfileUi,
    /// Width and height, for a video.
    pub dim: Option<(u32, u32)>,
    /// Unlocked keys by account id, kept for the session.
    unlocked: HashMap<String, Arc<Keys>>,
    /// The account manager is open.
    manage: bool,
    /// Name for the account being added.
    new_name: String,
    /// Account asking to be removed (Remove / Keep).
    confirm_remove: Option<String>,
    /// Account names being edited in the manager.
    names: HashMap<String, String>,
    /// Old settings were brought up to date (`nostr::migrate`).
    migrated: bool,
    password: String,
    password2: String,
    nsec: String,
    setup: KeySetup,
    secret: Secret,
    /// A new password is being typed for the current account.
    new_password: bool,
    /// The current account was just made.
    fresh: bool,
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

    /// The unlocked key of the account posts go out from.
    pub(crate) fn keys(&self, prefs: &crate::settings::NostrSettings) -> Option<Arc<Keys>> {
        self.unlocked.get(&prefs.current).cloned()
    }

    #[cfg(test)]
    pub(crate) fn unlock_for_test(&mut self, id: &str, k: Arc<Keys>) {
        self.unlocked.insert(id.into(), k);
    }

    fn wipe_secrets(&mut self) {
        self.password.clear();
        self.password2.clear();
        self.nsec.clear();
        self.new_password = false;
        self.fresh = false;
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if app.daw.share.file.is_none() {
        return;
    }
    let mut open = !crate::ui::back(ui.ctx());
    crate::ui::place(
        egui::Window::new("Share on Nostr")
            .id(egui::Id::NULL.with("karvus_share"))
            .constrain_to(crate::ui::window_bounds(ui.ctx(), egui::Id::NULL.with("karvus_share")))
            .open(&mut open)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center())
            .collapsible(false)
            .resizable(false)
            .default_width(440.0),
        ui.ctx(),
        true,
    )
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
        s.secret = Secret::Hidden;
        s.confirm_remove = None;
        s.names.clear();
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
    ui.label(RichText::new(file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).strong()).hint(file.display().to_string());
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
    let keys = s.keys(n);
    let ready = keys.is_some() && server.is_some() && !n.relays.is_empty() && !busy;
    let b = egui::Button::new(RichText::new("Publish").strong().size(ts(15.0)).color(pal::primary_text())).fill(pal::primary()).min_size(egui::vec2(ui.available_width(), 30.0));
    let hint = if keys.is_none() { "Unlock or create a key first" } else { "Upload the file and post it" };
    if ui.add_enabled(ready, b).hint(hint).on_disabled_hover_text(hint).clicked() {
        let s = &mut app.daw.share;
        let n = &app.prefs.nostr;
        let post = nostr::Post { kind: if video { n.post_kind } else { PostKind::Note }, title: s.title.clone(), text: s.text.clone(), hashtags: nostr::parse_hashtags(&n.hashtags), dim: if video { s.dim } else { None } };
        if let Some(k) = keys {
            s.done = None;
            s.job = Some(nostr::start(k, file.clone(), post, n.servers.clone(), n.relays.clone()));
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
                    ui.label(RichText::new(e).small().color(pal::warn())).hint(r);
                }
            }
            ui.horizontal(|ui| {
                ui.label(dim_label("File"));
                crate::ui::widgets::label_leaving(ui, 56.0, egui::Label::new(RichText::new(&d.url).monospace().small()));
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(d.url.clone());
                }
            });
            ui.horizontal(|ui| {
                ui.label(dim_label("Post"));
                crate::ui::widgets::label_leaving(ui, 56.0, egui::Label::new(RichText::new(&d.note).monospace().small()));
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

/// The accounts: pick the one to post as, unlock it, and manage them (add, rename, remove,
/// back up).
fn account(app: &mut App, ui: &mut Ui) {
    super::render::heading(ui, "Account");
    let s = &mut app.daw.share;
    let mut save = false;
    if !s.migrated {
        s.migrated = true;
        save |= nostr::migrate(&mut app.prefs.nostr);
    }
    save |= account_body(s, &mut app.prefs.nostr, ui, false);
    if save {
        save_prefs(app);
    }
}

/// The accounts in the Settings window (the manager always open).
pub fn settings_accounts(app: &mut App, ui: &mut Ui) {
    let s = &mut app.daw.share;
    let mut save = false;
    if !s.migrated {
        s.migrated = true;
        save |= nostr::migrate(&mut app.prefs.nostr);
    }
    save |= account_body(s, &mut app.prefs.nostr, ui, true);
    if save {
        save_prefs(app);
    }
}

/// How renders are posted, in the Settings window. Nothing is sent from here.
pub fn settings_posts(app: &mut App, ui: &mut Ui) {
    let n = &mut app.prefs.nostr;
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(dim_label("Videos go out as"));
        changed |= ui.selectable_value(&mut n.post_kind, PostKind::Note, "Note").hint("A text note with the link: every Nostr app shows it").changed();
        changed |= ui.selectable_value(&mut n.post_kind, PostKind::Video, "Video event").hint("A NIP-71 video (vertical videos as shorts): shown by video apps").changed();
    });
    ui.horizontal(|ui| {
        ui.label(dim_label("Hashtags"));
        changed |= ui.add(egui::TextEdit::singleline(&mut n.hashtags).hint_text("karvus music").desired_width(f32::INFINITY)).lost_focus();
    });
    ui.label(dim_label("Share a render from the Render window once it's done."));
    if changed {
        save_prefs(app);
    }
}

/// The Settings window closed: forget typed passwords and half-done key setups (unless the
/// Share window still uses them).
pub fn settings_closed(app: &mut App) {
    let s = &mut app.daw.share;
    if s.file.is_none() {
        s.wipe_secrets();
        s.setup = KeySetup::No;
        s.secret = Secret::Hidden;
        s.confirm_remove = None;
        s.names.clear();
    }
}

fn account_label(s: &ShareUi, a: &crate::settings::NostrAccount) -> String {
    let name = if a.name.trim().is_empty() { short(&a.npub) } else { a.name.clone() };
    if s.unlocked.contains_key(&a.id) { format!("{name} · unlocked") } else { name }
}

/// Returns true when the settings changed.
/// `always_manage`: the manager shows without its Manage… switch (Settings).
pub(super) fn account_body(s: &mut ShareUi, prefs: &mut crate::settings::NostrSettings, ui: &mut Ui, always_manage: bool) -> bool {
    let mut save = false;
    if let Some(e) = &s.error {
        ui.label(RichText::new(e).small().color(pal::warn()));
    }
    if prefs.accounts.is_empty() {
        ui.label(dim_label("A Nostr key is your account: posts are signed with it."));
        if s.setup == KeySetup::No {
            s.setup = KeySetup::Create;
        }
        return add_account(s, prefs, ui);
    }

    // the account posts go out from
    ui.horizontal_wrapped(|ui| {
        ui.label(dim_label("Post as"));
        let cur = prefs.accounts.iter().find(|a| a.id == prefs.current).map(|a| account_label(s, a)).unwrap_or_default();
        egui::ComboBox::from_id_salt("nostr_account").selected_text(cur).width(220.0).show_ui(ui, |ui| {
            for a in &prefs.accounts {
                if ui.selectable_label(a.id == prefs.current, account_label(s, a)).hint(&a.npub).clicked() && a.id != prefs.current {
                    prefs.current = a.id.clone();
                    s.secret = Secret::Hidden;
                    s.wipe_secrets();
                    save = true;
                }
            }
        });
        if !always_manage && ui.selectable_label(s.manage, "Manage…").hint("Add, rename, back up or remove accounts").clicked() {
            s.manage = !s.manage;
            s.names.clear();
            s.confirm_remove = None;
        }
    });

    let id = prefs.current.clone();
    save |= open_ones(s, prefs);
    if let Some(k) = s.unlocked.get(&id).cloned() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(short(&k.npub())).monospace()).hint(k.npub());
            if ui.small_button("Copy").hint("Copy the public key (npub)").clicked() {
                ui.ctx().copy_text(k.npub());
            }
            // (without a password there is nothing to lock it with)
            let open = prefs.accounts.iter().any(|a| a.id == id && a.open);
            if ui.small_button(if open { "Set a password…" } else { "Password…" }).hint("Change the password of this account's key here, or do without one").clicked() {
                let on = !s.new_password;
                s.wipe_secrets();
                (s.new_password, s.setup) = (on, KeySetup::No);
            }
            if !open && ui.small_button("Lock").hint("Forget the unlocked key until you enter the password again").clicked() {
                s.unlocked.remove(&id);
                s.secret = Secret::Hidden;
            }
            if ui.small_button(if s.secret == Secret::Shown { "Hide secret key" } else { "Show secret key…" }).hint("For a backup, or to use the same account in another app").clicked() {
                s.secret = if s.secret == Secret::Hidden { Secret::Asked } else { Secret::Hidden };
            }
        });
        if s.new_password {
            save |= change_password(s, prefs, &id, &k, ui);
        }
        if s.secret == Secret::Asked {
            if s.fresh {
                ui.add(egui::Label::new("Your account is made. Its secret key is the only way to get it back, so keep a copy somewhere safe.").wrap());
            }
            ui.add(egui::Label::new(RichText::new("Are you sure you want to show your secret key (nsec)? Whoever sees it has your account for good: make sure nobody is looking, and that you aren't streaming or recording.").color(pal::warn())).wrap());
            ui.horizontal(|ui| {
                if ui.button("Yes, show it").clicked() {
                    (s.secret, s.fresh) = (Secret::Shown, false);
                }
                if ui.button(if s.fresh { "Later" } else { "Cancel" }).clicked() {
                    (s.secret, s.fresh) = (Secret::Hidden, false);
                }
            });
        }
        if s.secret == Secret::Shown {
            ui.label(RichText::new("Anyone with this key can post as you. Keep it private.").small().color(pal::warn()));
            ui.horizontal_wrapped(|ui| {
                crate::ui::widgets::label_leaving(ui, 56.0, egui::Label::new(RichText::new(k.nsec()).monospace().small()));
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(k.nsec());
                }
            });
        }
    } else if let Some(enc) = nostr::saved_key(&id) {
        let npub = prefs.accounts.iter().find(|a| a.id == id).map(|a| a.npub.clone()).unwrap_or_default();
        let mut go = false;
        ui.horizontal_wrapped(|ui| {
            if !npub.is_empty() {
                ui.label(RichText::new(short(&npub)).monospace()).hint(&npub);
            }
            let r = ui.add(egui::TextEdit::singleline(&mut s.password).password(true).hint_text("Password").desired_width(160.0));
            go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            go |= ui.button("Unlock").clicked();
        });
        if go {
            match nostr::decrypt_key(&enc, &s.password) {
                Ok(k) => {
                    s.error = None;
                    let pk = k.npub();
                    s.unlocked.insert(id.clone(), Arc::new(k));
                    let open = s.password.is_empty();
                    s.wipe_secrets();
                    if let Some(a) = prefs.accounts.iter_mut().find(|a| a.id == id) {
                        if a.npub != pk {
                            a.npub = pk;
                            save = true;
                        }
                        save |= std::mem::replace(&mut a.open, open) != open;
                    }
                }
                Err(e) => {
                    s.error = Some(format!("{e:#}"));
                    s.password.clear();
                }
            }
        }
    } else {
        ui.label(RichText::new("This account's key file is missing: remove the account or add its key again.").small().color(pal::warn()));
    }

    if s.manage || always_manage {
        save |= manager(s, prefs, ui);
    }
    save
}

/// The account manager: one row per account, then adding one.
fn manager(s: &mut ShareUi, prefs: &mut crate::settings::NostrSettings, ui: &mut Ui) -> bool {
    let mut save = false;
    let mut remove = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for a in prefs.accounts.iter_mut() {
            let current = a.id == prefs.current;
            let has_key = nostr::account_key_path(&a.id).is_some_and(|p| p.exists());
            ui.horizontal(|ui| {
                let name = s.names.entry(a.id.clone()).or_insert_with(|| a.name.clone());
                let r = ui.add(egui::TextEdit::singleline(name).hint_text("Name").desired_width(110.0));
                if r.lost_focus() && name.trim() != a.name {
                    a.name = name.trim().to_string();
                    save = true;
                }
                let npub = if a.npub.is_empty() { "locked".to_string() } else { short(&a.npub) };
                ui.label(RichText::new(npub).monospace().small().color(pal::text_dim())).hint(if a.npub.is_empty() { "Unlock it once to see its public key" } else { &a.npub });
                if !a.npub.is_empty() && ui.small_button("Copy").hint("Copy the public key (npub)").clicked() {
                    ui.ctx().copy_text(a.npub.clone());
                }
                if !has_key {
                    ui.label(RichText::new("no key file").small().color(pal::warn()));
                } else if a.open {
                    ui.label(RichText::new("no password").small().color(pal::text_dim()));
                } else if s.unlocked.contains_key(&a.id) {
                    if ui.small_button("Lock").clicked() {
                        s.unlocked.remove(&a.id);
                        if current {
                            s.secret = Secret::Hidden;
                        }
                    }
                } else {
                    ui.label(RichText::new("locked").small().color(pal::text_dim()));
                }
                if current {
                    ui.label(RichText::new("posting").small().color(pal::accent()));
                } else if ui.small_button("Use").hint("Post as this account").clicked() {
                    prefs.current = a.id.clone();
                    s.secret = Secret::Hidden;
                    s.wipe_secrets();
                    save = true;
                }
                if s.confirm_remove.as_deref() == Some(a.id.as_str()) {
                    if ui.small_button("Remove").clicked() {
                        remove = Some(a.id.clone());
                    }
                    if ui.small_button("Keep").clicked() {
                        s.confirm_remove = None;
                    }
                } else if ui.small_button("Remove…").hint("Delete this account's key and picture from this computer").clicked() {
                    s.confirm_remove = Some(a.id.clone());
                }
            });
            if s.confirm_remove.as_deref() == Some(a.id.as_str()) {
                ui.label(RichText::new("Without a backup of its secret key the account is gone.").small().color(pal::warn()));
            }
        }
        ui.horizontal(|ui| {
            if s.setup == KeySetup::No && ui.small_button("Add account…").clicked() {
                s.setup = KeySetup::Create;
                s.wipe_secrets();
                s.secret = Secret::Hidden;
                s.new_name.clear();
            }
            if prefs.accounts.iter().filter(|a| !a.open && s.unlocked.contains_key(&a.id)).count() > 1 && ui.small_button("Lock all").clicked() {
                s.unlocked.clear();
                s.secret = Secret::Hidden;
            }
        });
        if s.setup != KeySetup::No {
            ui.separator();
            save |= add_account(s, prefs, ui);
        }
    });
    if let Some(id) = remove {
        match nostr::forget_key(&id) {
            Ok(()) => {
                nostr::profile::forget(&id);
                prefs.accounts.retain(|a| a.id != id);
                s.unlocked.remove(&id);
                s.names.remove(&id);
                if prefs.current == id {
                    prefs.current = prefs.accounts.first().map(|a| a.id.clone()).unwrap_or_default();
                    s.secret = Secret::Hidden;
                }
                save = true;
            }
            Err(e) => s.error = Some(format!("Couldn't remove the key: {e}")),
        }
        s.confirm_remove = None;
    }
    save
}

/// Accounts without a password need no unlocking. Returns true when the settings changed.
fn open_ones(s: &mut ShareUi, prefs: &mut crate::settings::NostrSettings) -> bool {
    let mut save = false;
    for a in prefs.accounts.iter_mut().filter(|a| a.open) {
        if s.unlocked.contains_key(&a.id) {
            continue;
        }
        match nostr::saved_key(&a.id).map(|k| nostr::decrypt_key(&k, "")) {
            Some(Ok(k)) => {
                s.unlocked.insert(a.id.clone(), Arc::new(k));
            }
            // (it has one after all: ask for it)
            Some(Err(_)) => (a.open, save) = (false, true),
            None => {}
        }
    }
    save
}

/// Two fields for a password, which may stay empty. True: they agree.
fn password_fields(s: &mut ShareUi, ui: &mut Ui) -> bool {
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::TextEdit::singleline(&mut s.password).password(true).hint_text("Password (optional)").desired_width(150.0));
        if !s.password.is_empty() || !s.password2.is_empty() {
            ui.add(egui::TextEdit::singleline(&mut s.password2).password(true).hint_text("Repeat it").desired_width(150.0));
        }
    });
    let place = crate::ui::home_short(&nostr::keys_dir());
    ui.label(dim_label(&if s.password.is_empty() {
        format!("Without a password you never have to unlock it, but any program or person that can read your files can take the key from {place}.")
    } else {
        format!("The key is saved encrypted with this password (NIP-49) in {place}. Karvus can't recover a forgotten password.")
    }));
    let same = s.password == s.password2;
    if !s.password2.is_empty() && !same {
        ui.label(RichText::new("The passwords differ.").small().color(pal::warn()));
    }
    same
}

/// A new password for an unlocked account, or none.
fn change_password(s: &mut ShareUi, prefs: &mut crate::settings::NostrSettings, id: &str, k: &Keys, ui: &mut Ui) -> bool {
    let same = password_fields(s, ui);
    let (mut save, mut done) = (false, false);
    ui.horizontal(|ui| {
        if ui.add_enabled(same, egui::Button::new(if s.password.is_empty() { "Use no password" } else { "Save password" })).clicked() {
            match nostr::lock_key(k, &s.password).and_then(|e| nostr::save_key(id, &e)) {
                Ok(()) => {
                    prefs.accounts.iter_mut().filter(|a| a.id == id).for_each(|a| a.open = s.password.is_empty());
                    (s.error, save, done) = (None, true, true);
                }
                Err(e) => s.error = Some(format!("{e:#}")),
            }
        }
        done |= ui.button("Cancel").clicked();
    });
    if done {
        s.wipe_secrets();
    }
    save
}

/// Create a key or bring one (nsec) as a new account, saved with a password or without.
fn add_account(s: &mut ShareUi, prefs: &mut crate::settings::NostrSettings, ui: &mut Ui) -> bool {
    let mut save = false;
    ui.horizontal(|ui| {
        ui.selectable_value(&mut s.setup, KeySetup::Create, "Create a key");
        ui.selectable_value(&mut s.setup, KeySetup::Import, "Use my key (nsec)");
        if !prefs.accounts.is_empty() && ui.small_button("Cancel").clicked() {
            s.setup = KeySetup::No;
            s.wipe_secrets();
        }
    });
    if s.setup == KeySetup::No {
        return false;
    }
    ui.add(egui::TextEdit::singleline(&mut s.new_name).hint_text(format!("Name (e.g. Account {})", prefs.accounts.len() + 1)).desired_width(200.0));
    if s.setup == KeySetup::Import {
        ui.add(egui::TextEdit::singleline(&mut s.nsec).password(true).hint_text("nsec1…").desired_width(f32::INFINITY));
    }
    let can = password_fields(s, ui) && (s.setup == KeySetup::Create || !s.nsec.trim().is_empty());
    if ui.add_enabled(can, egui::Button::new("Save key")).clicked() {
        let r = (|| -> anyhow::Result<(String, Keys)> {
            let k = if s.setup == KeySetup::Create { Keys::generate()? } else { Keys::from_secret(&s.nsec)? };
            if prefs.accounts.iter().any(|a| a.npub == k.npub()) {
                anyhow::bail!("that key is already an account here");
            }
            let id = nostr::new_account_id()?;
            nostr::save_key(&id, &nostr::lock_key(&k, &s.password)?)?;
            Ok((id, k))
        })();
        match r {
            Ok((id, k)) => {
                s.error = None;
                let (open, made) = (s.password.is_empty(), s.setup == KeySetup::Create);
                s.wipe_secrets();
                s.setup = KeySetup::No;
                // a new key: offer the backup right away
                (s.secret, s.fresh) = (if made { Secret::Asked } else { Secret::Hidden }, made);
                let name = if s.new_name.trim().is_empty() { format!("Account {}", prefs.accounts.len() + 1) } else { s.new_name.trim().to_string() };
                s.new_name.clear();
                prefs.accounts.push(crate::settings::NostrAccount { id: id.clone(), name, npub: k.npub(), open });
                prefs.current = id.clone();
                s.unlocked.insert(id, Arc::new(k));
                save = true;
            }
            Err(e) => s.error = Some(format!("{e:#}")),
        }
    }
    save
}

pub(super) fn short(npub: &str) -> String {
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
            changed |= ui.selectable_value(&mut n.post_kind, PostKind::Note, "Note").hint("A text note with the link: every Nostr app shows it").changed();
            changed |= ui.selectable_value(&mut n.post_kind, PostKind::Video, "Video event").hint("A NIP-71 video (vertical videos as shorts): shown by video apps").changed();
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
        let r = ui.add(egui::TextEdit::singleline(new).hint_text(hint).desired_width(260f32.min(ui.available_width() - ts(60.0))));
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
    destinations_body(app, ui);
}

pub fn destinations_body(app: &mut App, ui: &mut Ui) {
    let n = &mut app.prefs.nostr;
    let s = &mut app.daw.share;
    let mut changed = false;
    ui.label(RichText::new("Media servers (Blossom)").strong()).hint("The file is uploaded to the first one that takes it. Servers have their own size limits and rules; some need an account.");
    changed |= url_list(ui, &mut n.servers, &mut s.new_server, "https://…", nostr::check_server, &mut s.error);
    if n.servers.is_empty() && ui.small_button("Add the default servers").hint(nostr::DEFAULT_SERVERS.join("\n")).clicked() {
        n.servers = nostr::DEFAULT_SERVERS.iter().map(|s| s.to_string()).collect();
        changed = true;
    }
    ui.label(RichText::new("Relays").strong()).hint("Where posts, your profile and multiplayer invitations are sent");
    changed |= url_list(ui, &mut n.relays, &mut s.new_relay, "wss://…", nostr::check_relay, &mut s.error);
    if n.relays.is_empty() && ui.small_button("Add the default relays").hint(nostr::DEFAULT_RELAYS.join("\n")).clicked() {
        n.relays = nostr::DEFAULT_RELAYS.iter().map(|s| s.to_string()).collect();
        changed = true;
    }
    if changed {
        save_prefs(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::NostrSettings;
    use egui::{Event, PointerButton, RawInput, Rect};

    fn frame(ctx: &egui::Context, s: &mut ShareUi, p: &mut NostrSettings, events: Vec<Event>) -> Vec<(String, Rect)> {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(560.0, 700.0))), events, ..Default::default() };
        let out = ctx.run_ui(input, |ui| {
            account_body(s, p, ui, true);
        });
        fn walk(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match s {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut t = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut t));
        t
    }

    fn click(ctx: &egui::Context, s: &mut ShareUi, p: &mut NostrSettings, text: &str) -> Vec<(String, Rect)> {
        frame(ctx, s, p, vec![]);
        let t = frame(ctx, s, p, vec![]);
        let pos = t.iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("no {text:?} in {t:?}")).1.center();
        frame(ctx, s, p, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(ctx, s, p, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        frame(ctx, s, p, vec![])
    }

    #[test]
    fn a_password_is_optional_and_the_key_is_asked_about() {
        let ctx = egui::Context::default();
        let (mut s, mut p) = (ShareUi::default(), NostrSettings::default());
        let shows = |t: &[(String, Rect)]| t.iter().any(|t| t.0.starts_with("nsec1") && t.0.len() > 20);
        // without a password, at once; the key isn't shown before a yes
        let t = click(&ctx, &mut s, &mut p, "Save key");
        assert_eq!((p.accounts.len(), p.accounts[0].open), (1, true));
        assert!(!shows(&t) && t.iter().any(|t| t.0.starts_with("Are you sure")), "{t:?}");
        assert!(!shows(&click(&ctx, &mut s, &mut p, "Later")));
        click(&ctx, &mut s, &mut p, "Show secret key…");
        assert!(!shows(&click(&ctx, &mut s, &mut p, "Cancel")));
        click(&ctx, &mut s, &mut p, "Show secret key…");
        assert!(shows(&click(&ctx, &mut s, &mut p, "Yes, show it")));
        assert!(!shows(&click(&ctx, &mut s, &mut p, "Hide secret key")));
        // the next start needs no unlocking
        let me = s.keys(&p).unwrap().npub();
        let mut s = ShareUi::default();
        frame(&ctx, &mut s, &mut p, vec![]);
        assert_eq!(s.keys(&p).unwrap().npub(), me);
        // a short password, then it has to be typed
        click(&ctx, &mut s, &mut p, "Set a password…");
        (s.password, s.password2) = ("x".into(), "y".into());
        click(&ctx, &mut s, &mut p, "Save password");
        assert!(p.accounts[0].open, "they differ");
        s.password2 = "x".into();
        click(&ctx, &mut s, &mut p, "Save password");
        assert!(!p.accounts[0].open && s.password.is_empty());
        let mut s = ShareUi::default();
        click(&ctx, &mut s, &mut p, "Unlock");
        assert!(s.keys(&p).is_none() && s.error.is_some());
        s.password = "x".into();
        click(&ctx, &mut s, &mut p, "Unlock");
        assert_eq!(s.keys(&p).unwrap().npub(), me);
        // and none again
        click(&ctx, &mut s, &mut p, "Password…");
        click(&ctx, &mut s, &mut p, "Use no password");
        assert!(p.accounts[0].open && nostr::decrypt_key(&nostr::saved_key(&p.accounts[0].id).unwrap(), "").is_ok());
        nostr::forget_key(&p.accounts[0].id).unwrap();
    }
}
