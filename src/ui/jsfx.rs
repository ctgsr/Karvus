//! The windows of JSFX scripts that draw (`@gfx`): pictures made by `plugins::jsfx` on a
//! thread of their own, with the mouse and keys sent back to it.

use super::theme::*;
use crate::plugins::jsfx::{views, MenuItem, View};
use egui::{pos2, vec2, Event, Key, PointerButton, Rect, Sense, Ui};
use std::collections::HashMap;
use std::sync::Arc;

type Textures = HashMap<u64, egui::TextureHandle>;

/// Draw the open ones. Costs nothing when there are none.
pub fn windows(ctx: &egui::Context) {
    let open = views(ctx);
    let key = egui::Id::NULL.with("jsfx_textures");
    if open.is_empty() {
        return;
    }
    let mut textures: Textures = ctx.data(|d| d.get_temp(key)).unwrap_or_default();
    textures.retain(|id, _| open.iter().any(|v| v.id == *id));
    for v in &open {
        let mut stay = true;
        let id = egui::Id::NULL.with(("jsfx", v.id));
        egui::Window::new(&v.title)
            .id(id)
            .open(&mut stay)
            .resizable(true)
            .default_size(vec2(v.wants.0 as f32, v.wants.1 as f32))
            .min_size(vec2(80.0, 60.0))
            .constrain_to(super::window_bounds(ctx, id))
            .show(ctx, |ui| picture(ui, v, &mut textures));
        if !stay {
            v.close();
        }
    }
    ctx.data_mut(|d| d.insert_temp(key, textures));
}

fn picture(ui: &mut Ui, v: &Arc<View>, textures: &mut Textures) {
    let size = ui.available_size().round();
    let (rect, r) = ui.allocate_exact_size(size, Sense::click_and_drag());
    v.set_size((size.x as u32, size.y as u32), ui.ctx().pixels_per_point() as f64);
    if let Some(img) = v.take_frame() {
        match textures.get_mut(&v.id) {
            Some(t) => t.set(img, egui::TextureOptions::LINEAR),
            None => {
                textures.insert(v.id, ui.ctx().load_texture("jsfx", img, egui::TextureOptions::LINEAR));
            }
        }
    }
    match textures.get(&v.id) {
        Some(t) => ui.painter().image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE),
        None => ui.painter().rect_filled(rect, 0.0, pal::bg()),
    };
    if r.is_pointer_button_down_on() {
        r.request_focus();
    }
    // keys belong to the script while it is in front, Tab and the arrows too
    if r.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(r.id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false }));
    }
    if v.menu().is_none() {
        input(ui, v, rect, &r);
    }
    menu(ui, v, rect);
}

fn mods(m: &egui::Modifiers) -> u32 {
    m.shift as u32 | (m.ctrl as u32) << 1 | (m.alt as u32) << 2 | ((m.mac_cmd) as u32) << 3
}

fn input(ui: &Ui, v: &View, rect: Rect, r: &egui::Response) {
    let focus = r.has_focus();
    let held = r.is_pointer_button_down_on();
    v.window(focus, r.hovered());
    ui.input(|i| {
        let m = mods(&i.modifiers);
        let bit = |b: PointerButton| match b {
            PointerButton::Primary => 1,
            PointerButton::Middle => 2,
            PointerButton::Secondary => 4,
            _ => 0,
        };
        // every press and release, in order: a click may start and end in one frame
        let at = |p: egui::Pos2| ((p.x - rect.left()) as i32, (p.y - rect.top()) as i32);
        for e in &i.events {
            if let Event::PointerButton { pos, button, pressed, .. } = e {
                if (*pressed && r.contains_pointer()) || !pressed {
                    let (x, y) = at(*pos);
                    let down = [PointerButton::Primary, PointerButton::Middle, PointerButton::Secondary].iter().filter(|b| **b != *button && held && i.pointer.button_down(**b)).map(|b| bit(*b)).sum::<u32>();
                    v.mouse(x, y, down | if *pressed { bit(*button) } else { 0 }, m, (0.0, 0.0));
                }
            }
        }
        if let Some(p) = i.pointer.latest_pos().filter(|_| r.hovered() || held) {
            let (x, y) = at(p);
            let down = if held { [PointerButton::Primary, PointerButton::Middle, PointerButton::Secondary].iter().filter(|b| i.pointer.button_down(**b)).map(|b| bit(*b)).sum() } else { 0 };
            // a notch of the wheel is 1
            let w = if r.hovered() { i.smooth_scroll_delta() / 50.0 } else { egui::Vec2::ZERO };
            v.mouse(x, y, down, m, (w.y as f64, w.x as f64));
        }
        if !focus {
            return;
        }
        for e in &i.events {
            match e {
                Event::Text(t) => t.chars().for_each(|c| v.key(m, c as u32, true)),
                Event::Key { key, pressed, modifiers, .. } => {
                    if let Some(k) = special(*key) {
                        v.key(mods(modifiers), k, *pressed);
                    } else if let Some(c) = key.name().chars().next().filter(|c| key.name().len() == 1 && c.is_ascii_alphanumeric()) {
                        // (letters by themselves come as text)
                        if !pressed || modifiers.ctrl || modifiers.alt {
                            v.key(mods(modifiers), c.to_ascii_lowercase() as u32, *pressed);
                        }
                    }
                }
                _ => {}
            }
        }
    });
    if r.hovered() {
        // the wheel is the script's
        ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    }
}

/// ysfx's numbers for the keys that aren't characters.
fn special(k: Key) -> Option<u32> {
    Some(match k {
        Key::Backspace => 8,
        Key::Tab => 9,
        Key::Enter => 13,
        Key::Escape => 27,
        Key::Delete => 0x7f,
        Key::F1 => 0xe000,
        Key::F2 => 0xe001,
        Key::F3 => 0xe002,
        Key::F4 => 0xe003,
        Key::F5 => 0xe004,
        Key::F6 => 0xe005,
        Key::F7 => 0xe006,
        Key::F8 => 0xe007,
        Key::F9 => 0xe008,
        Key::F10 => 0xe009,
        Key::F11 => 0xe00a,
        Key::F12 => 0xe00b,
        Key::ArrowLeft => 0xe00c,
        Key::ArrowUp => 0xe00d,
        Key::ArrowRight => 0xe00e,
        Key::ArrowDown => 0xe00f,
        Key::PageUp => 0xe010,
        Key::PageDown => 0xe011,
        Key::Home => 0xe012,
        Key::End => 0xe013,
        Key::Insert => 0xe014,
        _ => return None,
    })
}

/// The script's own menu (`gfx_showmenu`), where it asked for it.
fn menu(ui: &Ui, v: &View, rect: Rect) {
    let Some((items, x, y)) = v.menu() else { return };
    let mut chosen = None;
    let area = egui::Area::new(ui.scope_id().with("jsfx_menu")).order(egui::Order::Foreground).fixed_pos(rect.min + vec2(x as f32, y as f32)).constrain(true).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(ui.ctx().content_rect().height() * 0.8).show(ui, |ui| list(ui, &items, &mut chosen));
        });
    });
    let away = ui.input(|i| i.key_pressed(Key::Escape)) || (area.response.clicked_elsewhere() && !egui::Popup::is_any_open(ui.ctx()));
    if let Some(id) = chosen {
        v.answer_menu(id);
    } else if away {
        v.answer_menu(0);
    }
}

fn list(ui: &mut Ui, items: &[MenuItem], chosen: &mut Option<i32>) {
    for i in items {
        match i {
            MenuItem::Separator => {
                ui.separator();
            }
            MenuItem::Item { id, name, disabled, checked } => {
                if ui.add_enabled(!disabled, egui::Button::selectable(*checked, name)).clicked() {
                    *chosen = Some(*id);
                }
            }
            MenuItem::Sub { name, disabled, items } => {
                ui.add_enabled_ui(!disabled, |ui| {
                    // (folded in place: a script's menu is no egui menu, so nothing closes it early)
                    egui::CollapsingHeader::new(name).show(ui, |ui| list(ui, items, chosen));
                });
            }
        }
    }
}
