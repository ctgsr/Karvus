//! Someone's Nostr profile, opened with a click on their picture or name. The relays are only
//! asked then. What a profile says is its owner's word: nothing in it is fetched (its picture
//! has an address they chose), and the picture shown is the one they sent into the session.

use super::faces::{self, Faces};
use super::multiplayer::{dim, note};
use crate::app::App;
use crate::collab::proto::{clean_name, clean_text};
use crate::nostr::profile::{self, Profile, FIELDS};
use crate::nostr::{self, Keys};
use crate::ui::theme::*;
use crate::ui::widgets::label_leaving;
use crate::ui::HintExt as _;
use egui::{Color32, RichText, Ui};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

pub struct Who {
    /// Public key (hex).
    npub: String,
    /// What they are called here.
    name: String,
    color: Color32,
    picture: Option<Arc<Vec<u8>>>,
    asked: Option<Receiver<Result<Option<Profile>, String>>>,
    got: Option<Result<Option<Profile>, String>>,
    faces: Faces,
}

impl Who {
    pub fn new(npub: &str, name: &str, color: Color32, picture: Option<Arc<Vec<u8>>>) -> Who {
        Who { npub: npub.into(), name: name.into(), color, picture, asked: None, got: None, faces: Faces::default() }
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    let Some(mut w) = app.daw.multi.who.take() else { return };
    let keys = app.daw.share.keys(&app.prefs.nostr);
    let mut open = !crate::ui::back(ui.ctx());
    let id = egui::Id::NULL.with("karvus_who");
    crate::ui::place(
        egui::Window::new("Nostr profile")
            .id(id)
            .constrain_to(crate::ui::window_bounds(ui.ctx(), id))
            .open(&mut open)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center())
            .collapsible(false)
            .resizable(false)
            .default_width(ts(340.0)),
        ui.ctx(),
        true,
    )
    .show(ui.ctx(), |ui| body(&mut w, keys, &app.prefs.nostr.relays, ui));
    if open {
        // (another one may have been clicked meanwhile)
        app.daw.multi.who.get_or_insert(w);
    }
}

fn body(w: &mut Who, keys: Option<Arc<Keys>>, relays: &[String], ui: &mut Ui) {
    ui.set_width(ts(340.0));
    if w.asked.is_none() && w.got.is_none() {
        w.asked = Some(profile::look(&w.npub, keys, relays.to_vec()));
    }
    if let Some(r) = w.asked.as_ref().and_then(|a| a.try_recv().ok()) {
        (w.got, w.asked) = (Some(r), None);
    }
    let npub = nostr::npub_of(&w.npub);
    ui.horizontal(|ui| {
        let tex = w.faces.get(ui.ctx(), faces::key(&w.npub), w.picture.as_ref());
        faces::face(ui, tex.as_ref(), &w.name, w.color, ts(64.0));
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.add(egui::Label::new(RichText::new(&w.name).strong().size(ts(16.0))).truncate());
            ui.horizontal(|ui| {
                label_leaving(ui, 50.0, egui::Label::new(dim(super::share::short(&npub)).monospace())).hint(&npub);
                if ui.small_button("Copy").hint("Copy the public key (npub)").clicked() {
                    ui.ctx().copy_text(npub.clone());
                }
            });
        });
    });
    ui.add_space(4.0);
    match &w.got {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(dim("Asking your relays"));
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(pal::warn())).wrap());
            if ui.button("Try again").clicked() {
                w.got = None;
            }
        }
        Some(Ok(None)) => note(ui, "Your relays have no profile of this account."),
        Some(Ok(Some(p))) => {
            egui::ScrollArea::vertical().max_height(ts(300.0)).show(ui, |ui| {
                ui.set_width(ui.available_width() - 8.0);
                let mut any = false;
                for (k, label, _, most) in FIELDS {
                    let t = clean_text(p.get(k), most);
                    if t.is_empty() {
                        continue;
                    }
                    any = true;
                    ui.label(dim(label));
                    if k == "website" && is_web(&t) {
                        ui.add(egui::Hyperlink::from_label_and_url(egui::RichText::new(&t), &t)).hint(format!("Open {t} in your browser"));
                    } else {
                        ui.add(egui::Label::new(if k.contains("name") { clean_name(&t) } else { t }).wrap());
                    }
                    ui.add_space(2.0);
                }
                if !any {
                    note(ui, "Their profile is empty.");
                }
            });
            note(ui, "This is what they wrote about themselves: nobody has checked it.");
        }
    }
}

/// An address a browser may be sent to.
fn is_web(u: &str) -> bool {
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"));
    rest.is_some_and(|r| !r.is_empty() && !u.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '\\')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nostr::relay::{self, tests::local_relay};

    #[test]
    fn shows_what_they_wrote() {
        let (r, them, me) = (local_relay(), Keys::generate().unwrap(), Arc::new(Keys::generate().unwrap()));
        let about = r#"{"name":"mi\nka","about":"sparta remixes","website":"file:///etc/passwd","picture":"https://example.com/x.png"}"#;
        relay::publish(&r, &them.sign(0, Vec::new(), about.into(), nostr::now()).unwrap(), Some(&them)).unwrap();
        let ctx = egui::Context::default();
        let show = |w: &mut Who, want: &str| {
            let t = std::time::Instant::now();
            loop {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 500.0))), ..Default::default() };
                let out = ctx.run_ui(input, |ui| body(w, Some(me.clone()), std::slice::from_ref(&r), ui));
                let text = format!("{:?}", out.shapes.iter().filter_map(|s| if let egui::Shape::Text(t) = &s.shape { Some(t.galley.text().to_string()) } else { None }).collect::<Vec<_>>());
                if text.contains(want) {
                    return text;
                }
                assert!(t.elapsed().as_secs() < 20, "{text}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let t = show(&mut Who::new(&them.pubkey_hex(), "Mika", Color32::RED, None), "sparta remixes");
        assert!(t.contains("mi ka") && t.contains("file:///etc/passwd") && !t.contains("example.com"), "{t}");
        show(&mut Who::new(&Keys::generate().unwrap().pubkey_hex(), "Kim", Color32::RED, None), "no profile");
        assert!(is_web("https://a.example/x") && ["file:///etc", "https://", "javascript:x", "https://a b", "http"].iter().all(|u| !is_web(u)));
    }
}
