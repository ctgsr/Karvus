//! The profile of the current Nostr account in Settings: picture, name and a few words. The
//! picture works in multiplayer as soon as it is chosen; the rest goes out with Publish.

use super::faces::{self, Faces};
use crate::app::App;
use crate::nostr::profile::{self, Job, Profile};
use crate::ui::dialog::{self, Pending};
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use egui::{RichText, Ui};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

#[derive(Default)]
pub struct ProfileUi {
    /// The account that is shown, and what is known of it.
    id: String,
    known: Profile,
    /// Fields as they were typed.
    edits: HashMap<&'static str, String>,
    picture: Option<Arc<Vec<u8>>>,
    /// It was changed here and isn't published (None in it: taken away).
    changed: bool,
    pick: Option<Pending<Option<Vec<PathBuf>>>>,
    reading: Option<Receiver<Result<Vec<u8>, String>>>,
    job: Option<Job>,
    said: Option<(bool, String)>,
    faces: Faces,
}

impl ProfileUi {
    fn open(&mut self, id: &str) {
        if self.id != id {
            *self = Self { id: id.into(), known: profile::saved(id), picture: profile::picture(id).map(Arc::new), job: self.job.take(), ..Default::default() };
        }
    }

    fn changes(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m: serde_json::Map<_, _> = self.edits.iter().filter(|(k, v)| v.trim() != self.known.get(k)).map(|(k, v)| (k.to_string(), v.trim().into())).collect();
        if self.changed && self.picture.is_none() {
            m.insert("picture".into(), "".into());
        }
        m
    }
}

pub fn section(app: &mut App, ui: &mut Ui) {
    let n = app.prefs.nostr.clone();
    let Some(a) = n.accounts.iter().find(|a| a.id == n.current) else {
        ui.label(RichText::new("Create or add an account first.").color(pal::text_dim()));
        return;
    };
    let keys = app.daw.share.keys(&n);
    let mut p = std::mem::take(&mut app.daw.share.profile);
    p.open(&a.id);
    let had = p.picture.clone();
    body(&mut p, a, keys, &n, ui);
    let new = match (&had, &p.picture) {
        (None, None) => false,
        (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
        _ => true,
    };
    app.daw.share.profile = p;
    if new {
        // people in the session see it right away
        if let Some(c) = &mut app.daw.collab {
            c.settings(&app.prefs, profile::face(&n.current).unwrap_or_default());
        }
    }
}

fn body(p: &mut ProfileUi, a: &crate::settings::NostrAccount, keys: Option<Arc<crate::nostr::Keys>>, n: &crate::settings::NostrSettings, ui: &mut Ui) {
    results(p, ui);
    let busy = p.job.is_some();
    let shown = [p.known.get("display_name"), p.known.get("name"), &a.name].into_iter().find(|x| !x.trim().is_empty()).unwrap_or("Someone").to_string();
    ui.horizontal(|ui| {
        let tex = p.faces.get(ui.ctx(), faces::key(&a.id), p.picture.as_ref());
        faces::face(ui, tex.as_ref(), &shown, pal::accent(), ts(72.0));
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(&shown).strong().size(ts(16.0))).truncate());
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(!busy && p.pick.is_none() && p.reading.is_none(), egui::Button::new(if p.picture.is_some() { "Change picture…" } else { "Choose a picture…" })).hint("The middle of it is used, as a square. Nothing else that is in the file goes along").clicked() {
                    p.pick = Some(dialog::pick_files(dialog::new().add_filter("Pictures", &["png", "jpg", "jpeg", "webp"])));
                }
                if p.picture.is_some() && ui.add_enabled(!busy, egui::Button::new("Remove")).clicked() {
                    match profile::set_picture(&a.id, None) {
                        Ok(()) => (p.picture, p.changed) = (None, true),
                        Err(e) => p.said = Some((false, format!("{e:#}"))),
                    }
                }
                if p.reading.is_some() {
                    ui.spinner();
                }
            });
            ui.add(egui::Label::new(RichText::new(if p.changed && p.picture.is_some() { "Used in multiplayer now. Publish puts it on Nostr too." } else { "Shown to people you work with in multiplayer." }).small().color(pal::text_dim())).wrap());
        });
    });
    if let Some(f) = dialog::take(&mut p.pick, ui.ctx()).flatten().and_then(|v| v.into_iter().next()) {
        let (tx, rx) = channel();
        let ctx = ui.ctx().clone();
        std::thread::spawn(move || {
            let _ = tx.send(profile::read_picture(&f).map_err(|e| format!("{e:#}")));
            ctx.request_repaint();
        });
        p.reading = Some(rx);
    }
    ui.add_space(4.0);
    ui.add_enabled_ui(!busy, |ui| {
        for (k, label, what, most) in profile::FIELDS {
            let known = p.known.get(k).to_string();
            let v = p.edits.entry(k).or_insert(known);
            ui.horizontal(|ui| {
                let w = ts(90.0).min(ui.available_width() * 0.35);
                let (r, _) = ui.allocate_exact_size(egui::vec2(w, ui.spacing().interact_size.y), egui::Sense::hover());
                ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, label, fid(12.0), pal::text_dim());
                let e = if k == "about" { egui::TextEdit::multiline(v).desired_rows(2) } else { egui::TextEdit::singleline(v) };
                ui.add(e.hint_text(what).char_limit(most).desired_width(f32::INFINITY)).hint(what);
            });
        }
    });
    let changes = p.changes();
    let any = !changes.is_empty() || p.changed;
    ui.horizontal_wrapped(|ui| {
        let why = if keys.is_none() { "Unlock the account first (above)" } else if n.relays.is_empty() { "Add a relay first (below)" } else if !any { "Nothing was changed" } else { "Send the changes to your relays, and a new picture to the first media server that takes it. What other apps wrote into your profile stays" };
        let b = egui::Button::new(RichText::new("Publish profile").strong().color(pal::primary_text())).fill(pal::primary());
        if ui.add_enabled(keys.is_some() && !n.relays.is_empty() && any && !busy, b).hint(why).on_disabled_hover_text(why).clicked() {
            if let Some(k) = &keys {
                p.said = None;
                let pic = p.picture.as_ref().filter(|_| p.changed).map(|b| b.to_vec());
                p.job = Some(profile::publish(&a.id, k.clone(), changes, pic, n.servers.clone(), n.relays.clone()));
            }
        }
        let why = if keys.is_none() { "Unlock the account first (above)" } else { "Ask your relays for the profile this account has already, with its picture" };
        if ui.add_enabled(keys.is_some() && !n.relays.is_empty() && !busy, egui::Button::new("Get my published profile")).hint(why).on_disabled_hover_text(why).clicked() {
            if let Some(k) = &keys {
                p.said = None;
                p.job = Some(profile::get(&a.id, k.clone(), n.relays.clone()));
            }
        }
        if let Some(j) = &p.job {
            ui.spinner();
            ui.label(j.stage.lock().clone());
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    });
    if let Some((ok, t)) = &p.said {
        ui.add(egui::Label::new(RichText::new(t).color(if *ok { pal::good() } else { pal::warn() })).wrap());
    }
    ui.add(egui::Label::new(RichText::new("A profile on Nostr is public. Nothing is sent before you press Publish.").small().color(pal::text_dim())).wrap());
}

fn results(p: &mut ProfileUi, ui: &Ui) {
    if let Some(r) = p.reading.as_ref().and_then(|r| r.try_recv().ok()) {
        p.reading = None;
        match r.and_then(|b| profile::set_picture(&p.id, Some(&b)).map(|()| b).map_err(|e| format!("{e:#}"))) {
            Ok(b) => (p.picture, p.changed, p.said) = (Some(Arc::new(b)), true, None),
            Err(e) => p.said = Some((false, e)),
        }
        ui.ctx().request_repaint();
    }
    let Some(r) = p.job.as_ref().and_then(|j| j.rx.try_recv().ok()) else { return };
    let Some(j) = p.job.take() else { return };
    // (another account was chosen meanwhile: it is saved, and shows when that one is back)
    if j.id != p.id {
        return;
    }
    match r {
        Ok(d) => {
            let first = !j.publishes;
            let old = std::mem::replace(&mut p.known, d.profile);
            // (what is typed stays when only looking)
            p.edits.retain(|k, v| first && v.trim() != old.get(k));
            let got = d.picture.map(Arc::new);
            p.changed &= first && got.is_none();
            p.picture = got.or(p.picture.take());
            p.said = Some((d.notes.is_empty(), [vec![d.said], d.notes].concat().join(". ")));
        }
        Err(e) => p.said = Some((false, e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2, RawInput, Rect};

    /// It fits a narrow panel, and only what was changed is offered for publishing.
    #[test]
    fn fits_and_knows_what_changed() {
        let a = crate::settings::NostrAccount { id: "ab".into(), name: "Mika".into(), npub: String::new(), open: false };
        let mut p = ProfileUi::default();
        p.known.fields = serde_json::json!({ "name": "mika", "about": "hi" }).as_object().unwrap().clone();
        let ctx = egui::Context::default();
        for w in [300.0, 700.0] {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, 600.0))), ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                body(&mut p, &a, None, &Default::default(), ui);
                assert!(ui.min_rect().width() <= w + 1.0, "{} in {w}", ui.min_rect().width());
            });
        }
        assert!(p.changes().is_empty());
        p.edits.insert("about", "  ".into());
        p.edits.insert("website", "https://x.example ".into());
        assert_eq!(serde_json::Value::Object(p.changes()), serde_json::json!({ "about": "", "website": "https://x.example" }));
        p.changed = true;
        assert_eq!(p.changes()["picture"], "");
    }
}
