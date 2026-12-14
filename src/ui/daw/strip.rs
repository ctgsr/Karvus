// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The fader curve, fader, meter, balance knob and channel-state chips are ported to Rust from
// Zrythm (https://www.zrythm.org): `utils/math_utils.h` (fader curve), and the QML components
// `FaderControl.qml`, `Meter.qml`, `BalanceControl.qml`, `basic/Knob.qml` and
// `basic/ChannelStateButton.qml`. Copyright (C) 2018-2026 Alexandros Theodotou
// <alex@zrythm.org>, AGPL-3.0-or-later with the Zrythm trademark terms. Changes for Karvus:
// drawn with the egui painter, colours from the runtime palette.

//! Mixer-style controls shared by the mixer, the inspector and the transport: a fader with
//! a dB scale, a stereo meter with peak markers, a balance knob, channel-state chips, and
//! a digital readout.

use crate::ui::HintExt as _;
use crate::ui::color;
use crate::ui::theme::*;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, Response, Sense, Stroke, StrokeKind, Ui};

/// Linear gain (0..2, +6 dB at the top) -> fader position (0..1).
pub fn to_pos(amp: f32) -> f32 {
    // 192 ln 2, and (198 ln 2)^8
    const C1: f64 = 133.084258667509499408;
    const C2: f64 = 1.25870863180257576e17;
    if amp <= 0.00001 {
        return 0.0;
    }
    let amp = if (amp - 1.0).abs() < 1e-6 { 1.0 + 1e-20 } else { amp as f64 };
    (((6.0 * amp.ln()) + C1).max(0.0).powi(8) / C2).clamp(0.0, 1.0) as f32
}

/// Fader position (0..1) -> linear gain (0..2).
pub fn from_pos(p: f32) -> f32 {
    if p <= 0.0 {
        return 0.0;
    }
    2f32.powf((1.0 / 6.0) * (-192.0 + 198.0 * p.clamp(0.0, 1.0).powf(1.0 / 8.0)))
}

/// Gain as dB text.
pub fn db_text(v: f32) -> String {
    if v <= 1e-5 { "-inf".into() } else { format!("{:+.1}", 20.0 * v.log10()) }
}

/// dB stops drawn as ticks in the groove and labels beside it.
const DB_STOPS: [f32; 6] = [6.0, 0.0, -6.0, -12.0, -24.0, -48.0];
const LEGEND_W: f32 = 14.0;
/// The fader's width (scale, groove and cap).
pub const FADER_W: f32 = LEGEND_W + 4.0 + 36.0;

/// A vertical fader for a linear gain (up to +6 dB) with a dB scale; double-click resets
/// to 0 dB, Shift drags finely, the wheel nudges.
pub fn fader(ui: &mut Ui, v: &mut f32, height: f32, _col: Color32) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(FADER_W, height), Sense::click_and_drag());
    let groove = Rect::from_min_max(pos2(rect.left() + LEGEND_W + 4.0 + 7.0, rect.top()), pos2(rect.right() - 7.0, rect.bottom()));
    const HANDLE_H: f32 = 12.0;
    // the travel: the cap's centre stays inside the groove
    let (top, bot) = (groove.top() + HANDLE_H / 2.0, groove.bottom() - HANDLE_H / 2.0);
    let y_of = |p: f32| bot - p * (bot - top);
    if r.dragged() {
        let fine = ui.input(|i| i.modifiers.shift);
        let p = to_pos(*v) - r.drag_delta().y / (bot - top) * if fine { 0.2 } else { 1.0 };
        *v = from_pos(p.clamp(0.0, 1.0));
        r.mark_changed();
    }
    if r.double_clicked() {
        *v = 1.0;
        r.mark_changed();
    }
    // no mouse wheel: scrolling a panel past a fader must not move it
    let p = ui.painter();
    let ink = pal::text();
    p.rect(groove, 4.0, pal::bg_deep(), Stroke::new(1.0, ink.gamma_multiply(0.1)), StrokeKind::Inside);
    for db in DB_STOPS {
        let y = y_of(to_pos(10f32.powf(db / 20.0)));
        let unity = db == 0.0;
        let (w, c) = if unity { (groove.width(), pal::accent().gamma_multiply(0.55)) } else { (groove.width() - 8.0, ink.gamma_multiply(0.12)) };
        p.line_segment([pos2(groove.center().x - w / 2.0, y), pos2(groove.center().x + w / 2.0, y)], Stroke::new(1.0, c));
        let label = if db > 0.0 { format!("+{db:.0}") } else { format!("{db:.0}") };
        let ly = y.clamp(rect.top() + 4.0, rect.bottom() - 4.0);
        p.text(pos2(rect.left() + LEGEND_W, ly), Align2::RIGHT_CENTER, label, FontId::proportional(8.0), if unity { pal::accent().gamma_multiply(0.8) } else { ink.gamma_multiply(0.4) });
    }
    // the cap
    let cy = y_of(to_pos(*v));
    let cap = Rect::from_center_size(pos2(groove.center().x, cy), vec2(30.0, HANDLE_H));
    let base = pal::dk(0x50, 0x50, 0x50);
    let fill = if r.dragged() { color::pressed(base) } else if r.hovered() { color::hovered(base) } else { base };
    p.rect_filled(cap.translate(vec2(0.0, 2.0)), 3.0, Color32::from_black_alpha(110));
    p.rect_filled(cap, 3.0, fill);
    p.rect_filled(Rect::from_center_size(cap.center(), vec2(16.0, 2.0)), 1.0, pal::bg());
    r.hint(format!("{} dB (double-click: 0 dB, Shift: fine)", db_text(*v)))
}

/// The meter colour at a position along the bar (0 = bottom, 1 = full): green, through
/// yellow at three quarters, to orange at the top.
fn meter_color(pos: f32) -> Color32 {
    let (g, y, o) = (Color32::from_rgb(0x2B, 0xD7, 0x00), Color32::from_rgb(0xF7, 0xFF, 0x11), Color32::from_rgb(0xFF, 0x9C, 0x11));
    let p = pos.clamp(0.0, 1.0);
    if p < 0.75 { lerp(g, y, p / 0.75) } else { lerp(y, o, (p - 0.75) / 0.25) }
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// A vertical stereo meter (levels and peak markers as linear amplitude). Over full
/// scale the marker turns red.
pub fn vmeter_peak(ui: &mut Ui, m: [f32; 2], peak: [f32; 2], height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(11.0, height), Sense::hover());
    let p = ui.painter();
    for (i, v) in m.iter().enumerate() {
        let bar = Rect::from_min_size(pos2(rect.left() + i as f32 * 6.0, rect.top()), vec2(5.0, rect.height()));
        p.rect_filled(bar, 2.0, pal::bg_deep());
        let t = to_pos(*v);
        if t > 0.0 {
            // a gradient: the hot colour at the top of the bar's range
            let top = bar.bottom() - t * bar.height();
            let mut mesh = egui::Mesh::default();
            let steps = 4;
            for k in 0..=steps {
                let f = k as f32 / steps as f32 * t;
                let y = bar.bottom() - f * bar.height();
                let c = meter_color(f);
                mesh.colored_vertex(pos2(bar.left(), y.max(top)), c);
                mesh.colored_vertex(pos2(bar.right(), y.max(top)), c);
            }
            for k in 0..steps as u32 {
                let a = k * 2;
                mesh.add_triangle(a, a + 1, a + 2);
                mesh.add_triangle(a + 1, a + 3, a + 2);
            }
            p.add(mesh);
        }
        let pk = peak[i].max(*v);
        if pk > 1e-4 {
            let over = pk > 1.0;
            let y = bar.bottom() - to_pos(pk) * bar.height();
            let h = if over { 2.0 } else { 1.5 };
            let c = if over { Color32::from_rgb(0xFF, 0x47, 0x47) } else { pal::text().gamma_multiply(0.25 + 0.6 * pk.min(1.0)) };
            p.rect_filled(Rect::from_min_size(pos2(bar.left(), y), vec2(bar.width(), h)), 0.0, c);
        }
    }
}

/// The held peak as a readout box (red over full scale); a click resets it.
pub fn peak_box(ui: &mut Ui, hold: f32, width: f32) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 16.0), Sense::click());
    let over = hold > 1.0;
    let p = ui.painter();
    p.rect_filled(rect, 4.0, if over { Color32::from_rgb(0xFF, 0x47, 0x47) } else { pal::bg_deep() });
    let txt = if hold <= 1e-5 { "-inf".to_string() } else { format!("{:.1}", 20.0 * hold.log10()) };
    p.text(rect.center(), Align2::CENTER_CENTER, txt, FontId::monospace(9.5), if over { color::DARK_INK } else { pal::text().gamma_multiply(0.8) });
    r.hint("Highest peak (click to reset)").clicked()
}

/// A knob for a value in `min..max` drawn as an arc from `zero` (the colour runs from the
/// text colour at zero to the accent at the ends), with a pointer; double-click resets to
/// `zero`. Returns the response (changed when moved).
pub fn knob(ui: &mut Ui, v: &mut f32, min: f32, max: f32, zero: f32, size: f32) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
    if r.dragged() {
        let d = r.drag_delta();
        let fine = if ui.input(|i| i.modifiers.shift) { 0.2 } else { 1.0 };
        *v = (*v + (d.x - d.y) / 120.0 * (max - min) * fine).clamp(min, max);
        r.mark_changed();
    }
    if r.double_clicked() {
        *v = zero;
        r.mark_changed();
    }
    let p = ui.painter();
    let c = rect.center();
    let scale = size;
    let norm = |x: f32| ((x - min) / (max - min)).clamp(0.0, 1.0);
    let (start, end) = (120f32.to_radians(), 420f32.to_radians());
    let ang = |t: f32| start + t * (end - start);
    let (inner, outer) = (scale * 0.38, scale * 0.48);
    let (w, rad) = (outer - inner, inner + (outer - inner) / 2.0);
    let arc = |a: f32, b: f32, col: Color32| {
        let n = 24;
        let pts: Vec<egui::Pos2> = (0..=n).map(|i| a + (b - a) * i as f32 / n as f32).map(|t| c + vec2(t.cos(), t.sin()) * rad).collect();
        p.add(egui::Shape::line(pts, Stroke::new(w, col)));
    };
    arc(start, end, color::hovered(pal::bg()));
    let (nz, nv) = (norm(zero), norm(*v));
    let intensity = (nv - nz).abs() / nz.max(1.0 - nz).max(1e-6);
    arc(ang(nz.min(nv)), ang(nz.max(nv)), lerp(color::hovered(pal::text_dim()), pal::accent(), intensity));
    let body = scale * 0.33;
    p.circle_filled(c, body, ui.visuals().widgets.inactive.bg_fill);
    let a = ang(nv);
    let dir = vec2(a.cos(), a.sin());
    p.line_segment([c + dir * body, c + dir * body * 0.4], Stroke::new((3.0 * scale / 80.0).max(1.5), pal::text()));
    if r.hovered() {
        p.circle_filled(c, body, Color32::from_white_alpha(30));
    }
    r
}

/// The balance control: a centre-detent knob between L and R, with the position as text.
pub fn balance(ui: &mut Ui, v: &mut f32) -> Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let dim = pal::text().gamma_multiply(0.4);
        ui.label(egui::RichText::new("L").size(8.0).color(dim));
        let r = knob(ui, v, -1.0, 1.0, 0.0, 26.0);
        ui.label(egui::RichText::new("R").size(8.0).color(dim));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(egui::RichText::new(pan_text(*v)).size(10.0)));
        r.hint("Balance (double-click: centre)")
    })
    .inner
}

/// Pan as text.
pub fn pan_text(v: f32) -> String {
    let pct = (v.abs() * 100.0).round();
    if pct == 0.0 { "C".to_string() } else if v < 0.0 { format!("L{pct:.0}") } else { format!("R{pct:.0}") }
}

/// A digital readout: a dark box with a small caption over large monospace digits.
pub fn lcd(ui: &mut Ui, caption: &str, text: &str, width: f32, col: Color32) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, 4.0, pal::bg_deep());
    p.rect_stroke(rect, 4.0, Stroke::new(1.0, pal::bg_raised()), StrokeKind::Inside);
    p.text(pos2(rect.left() + 6.0, rect.top() + 3.0), Align2::LEFT_TOP, caption, FontId::proportional(8.5), pal::text_dim());
    p.text(pos2(rect.right() - 6.0, rect.bottom() - 2.0), Align2::RIGHT_BOTTOM, text, FontId::monospace(17.0), col);
    r
}

/// How a channel-state chip looks when set.
#[derive(Clone, Copy)]
pub enum ChipKind {
    /// The accent fill.
    Accent,
    /// Solo: green.
    Solo,
    /// Mute: the text colour (an inverted chip).
    Mute,
    /// Record: pink.
    Record,
    /// Transparent with dim ink until set or hovered.
    Ghost,
}

/// One chip of a pill: label, set, kind, help.
pub struct Chip<'a>(pub &'a str, pub bool, pub ChipKind, pub &'a str);

pub const SOLO_GREEN: Color32 = Color32::from_rgb(0x00, 0x9B, 0x86);
pub const RECORD_PINK: Color32 = Color32::from_rgb(0xD9, 0x03, 0x68);

/// A pill of 18×18 channel-state chips (mute, solo, record, phase…) joined with flat inner
/// corners. Returns the index of the chip clicked.
pub fn chips(ui: &mut Ui, chips: &[Chip]) -> Option<usize> {
    const S: f32 = 18.0;
    let n = chips.len();
    // letters are square; words get room
    let font = FontId::proportional(9.0);
    let widths: Vec<f32> = chips.iter().map(|c| if c.0.chars().count() <= 1 { S } else { (ui.fonts_mut(|f| f.layout_no_wrap(c.0.to_string(), font.clone(), Color32::WHITE).size().x) + 10.0).max(S) }).collect();
    // the pill's own id (unique where it sits), so pills side by side in one scope (the
    // mixer's strips) don't share chip ids and click each other
    let (rect, pill) = ui.allocate_exact_size(vec2(widths.iter().sum(), S), Sense::hover());
    let mut x = rect.left();
    let mut clicked = None;
    let button = ui.visuals().widgets.inactive.bg_fill;
    for (i, Chip(label, on, kind, help)) in chips.iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(widths[i], S));
        x += widths[i];
        let resp = ui.interact(r, pill.id.with(("chip", i)), Sense::click());
        let set_fill = match kind {
            ChipKind::Accent | ChipKind::Ghost => pal::accent(),
            ChipKind::Solo => SOLO_GREEN,
            ChipKind::Mute => pal::text(),
            ChipKind::Record => RECORD_PINK,
        };
        let ghost = matches!(kind, ChipKind::Ghost);
        let base = if *on {
            set_fill
        } else if ghost {
            Color32::TRANSPARENT
        } else {
            button
        };
        let fill = if ghost && !*on && resp.hovered() {
            Color32::from_white_alpha(26)
        } else if resp.is_pointer_button_down_on() {
            color::pressed(base)
        } else if resp.hovered() {
            color::hovered(base)
        } else {
            base
        };
        let ink = if *on {
            color::polarity_text(set_fill)
        } else if ghost {
            pal::text().gamma_multiply(0.62)
        } else if matches!(kind, ChipKind::Record) {
            Color32::from_rgb(0xFF, 0x5F, 0x9E)
        } else {
            pal::text()
        };
        let cr = CornerRadius {
            nw: if i == 0 { 4 } else { 0 },
            sw: if i == 0 { 4 } else { 0 },
            ne: if i + 1 == n { 4 } else { 0 },
            se: if i + 1 == n { 4 } else { 0 },
        };
        ui.painter().rect_filled(r, cr, fill);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, *label, font.clone(), ink);
        if resp.hint(*help).clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two pills side by side in one scope (as the mixer's strips are): a click on one
    /// strip's Solo must not reach the other's.
    #[test]
    fn chips_of_two_strips_are_separate() {
        use egui::{Event, PointerButton, RawInput};
        let ctx = egui::Context::default();
        let mut hits: Vec<(usize, Option<usize>)> = Vec::new();
        let mut rects: Vec<Rect> = Vec::new();
        let frame = |t: f64, events: Vec<Event>, hits: &mut Vec<(usize, Option<usize>)>, rects: &mut Vec<Rect>| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0))), time: Some(t), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                ui.horizontal_top(|ui| {
                    for strip in 0..2 {
                        ui.vertical(|ui| {
                            let list = [Chip("M", false, ChipKind::Mute, ""), Chip("S", false, ChipKind::Solo, "")];
                            let r = chips(ui, &list);
                            rects.push(ui.min_rect());
                            hits.push((strip, r));
                        });
                    }
                });
            });
        };
        frame(0.0, vec![], &mut hits, &mut rects);
        // the Solo chip of the second strip: its right half
        let r = rects[1];
        let p = pos2(r.left() + 27.0, r.top() + 9.0);
        hits.clear();
        let mut t = 0.0;
        for ev in [
            vec![Event::PointerMoved(p)],
            vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }],
            vec![Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }],
        ] {
            t += 1.0 / 60.0;
            frame(t, ev, &mut hits, &mut rects);
        }
        let clicked: Vec<_> = hits.iter().filter(|h| h.1.is_some()).copied().collect();
        assert_eq!(clicked, vec![(1, Some(1))], "only strip 2's Solo is clicked");
    }

    /// The fader curve: +6 dB at the top, its inverse round-trips, 0 dB a bit under 0.9.
    #[test]
    fn fader_curve() {
        assert!((from_pos(1.0) - 2.0).abs() < 1e-4);
        assert_eq!(from_pos(0.0), 0.0);
        for amp in [0.01f32, 0.1, 0.5, 1.0, 1.5, 2.0] {
            assert!((from_pos(to_pos(amp)) - amp).abs() < amp * 1e-3, "{amp}");
        }
        let unity = to_pos(1.0);
        assert!((0.75..0.9).contains(&unity), "{unity}");
    }
}
