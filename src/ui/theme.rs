use egui::{Color32, CornerRadius, Stroke, Visuals};

pub const ACCENT: Color32 = Color32::from_rgb(255, 79, 154); // hot pink
pub const WAVE: Color32 = Color32::from_rgb(86, 214, 255); // cyan
pub const WAVE_DIM: Color32 = Color32::from_rgb(40, 110, 140);
pub const SEL: Color32 = Color32::from_rgba_premultiplied(255, 79, 154, 40);
pub const PLAYHEAD: Color32 = Color32::from_rgb(255, 230, 90);
pub const CONTOUR: Color32 = Color32::from_rgb(170, 255, 120);
pub const TARGET: Color32 = Color32::from_rgb(255, 160, 60);
pub const BG_DEEP: Color32 = Color32::from_rgb(16, 17, 22);
pub const BG: Color32 = Color32::from_rgb(24, 25, 32);
pub const BG_RAISED: Color32 = Color32::from_rgb(34, 36, 46);
pub const TEXT_DIM: Color32 = Color32::from_rgb(140, 145, 165);
pub const GOOD: Color32 = Color32::from_rgb(120, 230, 140);
pub const WARN: Color32 = Color32::from_rgb(255, 190, 90);

pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = BG_RAISED;
    v.extreme_bg_color = BG_DEEP;
    v.faint_bg_color = Color32::from_rgb(30, 31, 40);
    v.selection.bg_fill = Color32::from_rgb(150, 40, 95);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    let r = CornerRadius::same(5);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.corner_radius = r;
    v.widgets.open.corner_radius = r;
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(42, 44, 56);
    v.widgets.inactive.bg_fill = Color32::from_rgb(42, 44, 56);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(58, 60, 76);
    v.widgets.hovered.bg_fill = Color32::from_rgb(58, 60, 76);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(120, 36, 80);
    v.widgets.active.bg_fill = Color32::from_rgb(120, 36, 80);
    v.window_corner_radius = CornerRadius::same(8);
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(6.0, 5.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        s.spacing.slider_width = 170.0;
    });
}
