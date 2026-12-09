//! Colours and egui style. The palette is set at runtime (Settings > Appearance): draw with
//! `pal::accent()` etc., which read the current palette.

use egui::{Color32, CornerRadius, Stroke, Visuals};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

/// The editable colours, as RGB.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Palette {
    /// Highlights, selections, notes.
    pub accent: [u8; 3],
    /// Waveforms and secondary highlights.
    pub wave: [u8; 3],
    pub playhead: [u8; 3],
    /// Orange markers (targets, roots, scenes).
    pub target: [u8; 3],
    pub contour: [u8; 3],
    pub good: [u8; 3],
    pub warn: [u8; 3],
    /// Grids and editors.
    pub bg_deep: [u8; 3],
    /// Panels.
    pub bg: [u8; 3],
    /// Windows and cards.
    pub bg_raised: [u8; 3],
    /// Secondary text.
    pub text_dim: [u8; 3],
}

impl Default for Palette {
    fn default() -> Self {
        PRESETS[0].1
    }
}

const fn p(accent: [u8; 3], wave: [u8; 3], playhead: [u8; 3], bg_deep: [u8; 3], bg: [u8; 3], bg_raised: [u8; 3], text_dim: [u8; 3]) -> Palette {
    Palette { accent, wave, playhead, target: [255, 160, 60], contour: [170, 255, 120], good: [120, 230, 140], warn: [255, 190, 90], bg_deep, bg, bg_raised, text_dim }
}

/// Built-in themes.
pub const PRESETS: &[(&str, Palette)] = &[
    ("Karvus", p([255, 79, 154], [86, 214, 255], [255, 230, 90], [16, 17, 22], [24, 25, 32], [34, 36, 46], [140, 145, 165])),
    ("Ocean", p([70, 160, 255], [90, 235, 210], [255, 220, 110], [12, 17, 24], [18, 25, 34], [27, 36, 48], [130, 150, 175])),
    ("Forest", p([120, 220, 110], [230, 210, 120], [255, 240, 150], [14, 19, 15], [21, 27, 22], [31, 39, 32], [140, 160, 140])),
    ("Sunset", p([255, 120, 60], [255, 200, 90], [255, 245, 170], [22, 15, 15], [31, 21, 22], [43, 30, 31], [170, 145, 145])),
    ("Violet", p([175, 110, 255], [255, 120, 210], [255, 225, 110], [16, 14, 24], [24, 21, 34], [35, 31, 48], [150, 140, 175])),
    ("Mono", p([235, 235, 240], [170, 180, 195], [255, 210, 80], [14, 14, 15], [22, 22, 24], [33, 33, 36], [140, 140, 148])),
    ("High contrast", p([255, 230, 0], [0, 230, 255], [255, 60, 60], [0, 0, 0], [8, 8, 10], [22, 22, 26], [200, 200, 210])),
];

static PALETTE: RwLock<Palette> = RwLock::new(PRESETS[0].1);

/// The current colours. (A module, so locals called `sel` or `target` don't clash.)
pub mod pal {
    use super::*;
    fn c(f: impl Fn(&Palette) -> [u8; 3]) -> Color32 {
        let [r, g, b] = f(&PALETTE.read());
        Color32::from_rgb(r, g, b)
    }
    pub fn accent() -> Color32 {
        c(|p| p.accent)
    }
    pub fn wave() -> Color32 {
        c(|p| p.wave)
    }
    pub fn wave_dim() -> Color32 {
        let w = wave();
        Color32::from_rgb((w.r() as u16 * 45 / 100) as u8, (w.g() as u16 * 52 / 100) as u8, (w.b() as u16 * 55 / 100) as u8)
    }
    /// A translucent selection fill.
    pub fn sel() -> Color32 {
        let a = accent();
        Color32::from_rgba_unmultiplied(a.r(), a.g(), a.b(), 40)
    }
    pub fn playhead() -> Color32 {
        c(|p| p.playhead)
    }
    pub fn contour() -> Color32 {
        c(|p| p.contour)
    }
    pub fn target() -> Color32 {
        c(|p| p.target)
    }
    pub fn bg_deep() -> Color32 {
        c(|p| p.bg_deep)
    }
    pub fn bg() -> Color32 {
        c(|p| p.bg)
    }
    pub fn bg_raised() -> Color32 {
        c(|p| p.bg_raised)
    }
    pub fn text_dim() -> Color32 {
        c(|p| p.text_dim)
    }
    pub fn good() -> Color32 {
        c(|p| p.good)
    }
    pub fn warn() -> Color32 {
        c(|p| p.warn)
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Use `p` from now on and restyle egui with it.
pub fn set(ctx: &egui::Context, p: Palette) {
    *PALETTE.write() = p;
    apply(ctx);
}

pub fn apply(ctx: &egui::Context) {
    use pal::*;
    let mut v = Visuals::dark();
    let (accent, bg, raised) = (accent(), bg(), bg_raised());
    let white = Color32::from_rgb(255, 255, 255);
    v.panel_fill = bg;
    v.window_fill = raised;
    v.extreme_bg_color = bg_deep();
    v.faint_bg_color = mix(bg, white, 0.03);
    v.selection.bg_fill = mix(accent, Color32::BLACK, 0.42);
    v.selection.stroke = Stroke::new(1.0, accent);
    v.hyperlink_color = accent;
    let r = CornerRadius::same(5);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    v.widgets.open.corner_radius = r;
    let idle = mix(raised, white, 0.04);
    let hover = mix(raised, white, 0.12);
    let active = mix(accent, Color32::BLACK, 0.53);
    v.widgets.inactive.weak_bg_fill = idle;
    v.widgets.inactive.bg_fill = idle;
    v.widgets.hovered.weak_bg_fill = hover;
    v.widgets.hovered.bg_fill = hover;
    v.widgets.active.weak_bg_fill = active;
    v.widgets.active.bg_fill = active;
    v.window_corner_radius = CornerRadius::same(8);
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(6.0, 5.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        s.spacing.slider_width = 170.0;
    });
}
