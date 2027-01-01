//! The About window (click KARVUS in the top-left corner): version, the commit it was built
//! from, and the licence.

use crate::ui::HintExt as _;
use super::theme::*;
use crate::app::App;
use egui::{vec2, RichText, Ui};

const LICENCE: &str = include_str!("../../LICENSE");
/// The program icon: assets/karvus-icon.svg rendered at 256 px (window icon and About).
pub const ICON_PNG: &[u8] = include_bytes!("../../assets/karvus-icon-256.png");
const REPO: &str = "https://github.com/ctgsr/Karvus";

/// The commit this binary was built from (from build.rs), with "(modified)" when the
/// working tree had changes, or "unknown" outside a git checkout.
pub fn commit() -> String {
    let c = env!("KARVUS_COMMIT");
    if c.is_empty() {
        return "unknown".into();
    }
    let date = env!("KARVUS_COMMIT_DATE");
    let mut s = c.to_string();
    if !date.is_empty() {
        s += &format!(" ({date})");
    }
    if !env!("KARVUS_DIRTY").is_empty() {
        s += ", modified";
    }
    s
}

/// One line for bug reports: version, commit, target and build profile.
pub fn build_line() -> String {
    format!("Karvus {} · commit {} · {} · {}", env!("CARGO_PKG_VERSION"), commit(), env!("KARVUS_TARGET"), env!("KARVUS_PROFILE"))
}

/// The icon as a texture, decoded once.
fn icon(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::NULL.with("karvus_icon");
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(t);
    }
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).ok()?;
    let img = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
    let tex = ctx.load_texture("karvus_icon", img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}

pub fn window(app: &mut App, ui: &mut Ui) {
    let mut open = app.about_open;
    if !open {
        app.crab.forget_clicks();
        return;
    }
    crate::ui::place(
        egui::Window::new("About Karvus")
            .id(egui::Id::NULL.with("karvus_about"))
            .constrain_to(crate::ui::window_bounds(ui.ctx(), egui::Id::NULL.with("karvus_about")))
            .open(&mut open)
            .collapsible(false)
            .default_size([560.0, 520.0])
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center()),
        ui.ctx(),
        true,
    )
    .show(ui.ctx(), |ui| body(app, ui));
    app.about_open = open && !crate::ui::back(ui.ctx());
}

fn body(app: &mut App, ui: &mut Ui) {
    ui.vertical_centered(|ui| {
        if let Some(tex) = icon(ui.ctx()) {
            let logo = egui::Image::new((tex.id(), vec2(96.0, 96.0))).sense(egui::Sense::click());
            if let Some(said) = ui.add(logo).clicked().then(|| app.crab.click()).flatten() {
                app.status = said;
            }
        }
        ui.label(RichText::new("KARVUS").size(ts(28.0)).strong().color(pal::accent()));
        ui.label("A DAW and sample editor for YTPMV work.");
        ui.hyperlink_to(REPO, REPO);
    });
    ui.add_space(8.0);
    egui::Grid::new(ui.scope_id().with("build")).num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
        for (k, v) in [
            ("Version", env!("CARGO_PKG_VERSION").to_string()),
            ("Commit", commit()),
            ("Target", env!("KARVUS_TARGET").to_string()),
            ("Build", env!("KARVUS_PROFILE").to_string()),
        ] {
            ui.label(RichText::new(k).color(pal::text_dim()));
            ui.label(v);
            ui.end_row();
        }
    });
    if ui.button("Copy build info").hint("For bug reports").clicked() {
        ui.ctx().copy_text(build_line());
        app.status = "Build info copied.".into();
    }
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Karvus - Copyright (C) 2026 - CTG").strong());
        ui.hyperlink_to("spartaremix.net", "https://spartaremix.net");
    });
    ui.add_space(4.0);
    ui.label(
        "This program is free software: you can redistribute it and/or modify it under the terms of the \
         GNU Affero General Public License as published by the Free Software Foundation, either version 3 \
         of the License, or (at your option) any later version.",
    );
    ui.add_space(4.0);
    ui.label(
        "This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without \
         even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU \
         Affero General Public License for more details.",
    );
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label("You should have received a copy of the GNU Affero General Public License along with this program. If not, see ");
        ui.hyperlink("https://www.gnu.org/licenses/");
        ui.label(".");
    });
    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Parts of the DAW interface (theme, mixer strips, faders, meters, clip colours, the monitor \
             section) are ported from Zrythm by Alexandros Theodotou (AGPL-3.0-or-later; Zrythm is a \
             trademark of Alexandros Theodotou, and Karvus is not affiliated with it). \
             The FL Studio project reader is ported from DawVert (GPL-3.0-or-later); the Ableton Live reader \
             follows DawVert and LYNX (AGPL-3.0-or-later). MuScriptor models, \
             downloaded separately, are CC BY-NC 4.0 (Kyutai and Mirelo). The vocoder uses WORLD \
             (Masanori Morise, modified BSD licence) through rsworld-sys (MIT). The Clean shifter is Signalsmith Stretch \
             (Geraint Luff, Signalsmith Audio, MIT), one of the pitch and stretch engines too, as is Bungee \
             (Parabola Research, MPL-2.0); the De-esser listens for sharpness as Airwindows DeBess does \
             (Chris Johnson, MIT), whose Galactic gave the idea for the Endless Pad; Neuron's cell is that of \
             Surge XT (Jatin Chowdhury and the Surge Synth Team, GPL-3.0-or-later). Crisp Top, Note Glitch, Disperser and \
             Loudness War follow ideas of NIH-plug's effects (Robbert van der Helm, GPL-3.0-or-later), Cloud Reverb \
             that of Cloud Seed (Ghost Note Audio, MIT). Many video effects and the \
             motion tracking come from EffectCraft (MIT or Apache-2.0).",
        )
        .color(pal::text_dim()),
    );
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label("Source code:");
        ui.hyperlink("https://github.com/ctgsr/Karvus");
    });
    egui::CollapsingHeader::new("GNU Affero General Public License, version 3").id_salt(ui.scope_id().with("licence")).show(ui, |ui| {
        egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.label(RichText::new(LICENCE).monospace().size(ts(11.0)));
        });
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn build_info_is_filled_in() {
        let l = super::build_line();
        assert!(l.starts_with(&format!("Karvus {}", env!("CARGO_PKG_VERSION"))), "{l}");
        assert!(!env!("KARVUS_TARGET").is_empty());
        assert!(super::LICENCE.contains("GNU AFFERO GENERAL PUBLIC LICENSE"));
        let icon = eframe::icon_data::from_png_bytes(super::ICON_PNG).expect("icon PNG");
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
