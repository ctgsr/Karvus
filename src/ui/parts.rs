// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The standard fader cap and groove, the gradient meter and its colour stops are ported to Rust
// from Zrythm (https://www.zrythm.org): the QML components `FaderControl.qml` and `Meter.qml`.
// Copyright (C) 2018-2026 Alexandros Theodotou <alex@zrythm.org>, AGPL-3.0-or-later with the
// Zrythm trademark terms. Changes for Karvus: drawn with the egui painter, colours from the
// theme, other shapes added.

//! The shapes of knobs, faders, meters and notes a theme can pick from (`theme::Style`), beside
//! the standard ones drawn where they are used (`widgets::knob`, `daw::strip`).

use super::color;
use super::theme::*;
use egui::{pos2, vec2, Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2};

/// A knob's round part. Angles in radians, `zero` and `t` as positions (0..1) between `from`
/// and `to`: the value runs from `zero` to `t`.
pub struct Knob {
    pub centre: Pos2,
    pub radius: f32,
    pub from: f32,
    pub to: f32,
    pub zero: f32,
    pub t: f32,
    /// The colour of the value.
    pub value: Color32,
}

impl Knob {
    fn at(&self, t: f32, r: f32) -> Pos2 {
        let a = self.from + (self.to - self.from) * t;
        self.centre + vec2(a.cos(), a.sin()) * r
    }
    /// Draw it in a theme's shape; false for the standard one, which the caller draws.
    pub fn draw(&self, p: &Painter, look: KnobLook) -> bool {
        let (c, r) = (self.centre, self.radius);
        let pointer = Stroke::new(lw((r / 9.0).clamp(1.5, 2.5)), pal::knob_pointer());
        let (lo, hi) = (self.zero.min(self.t), self.zero.max(self.t));
        // the further from its rest, the brighter
        backdrop::glow(p, Glows::Knobs, Rect::from_center_size(c, Vec2::splat(r * 2.0)), r, self.value.gamma_multiply((hi - lo).sqrt().min(1.0)));
        match look {
            KnobLook::Arc => return false,
            KnobLook::Dial => {
                p.circle(c, r * 0.88, pal::knob_body(), Stroke::new(lw(1.0), pal::knob_track()));
                for t in [0.0, self.zero, 1.0] {
                    p.line_segment([self.at(t, r * 0.95), self.at(t, r * 1.1)], Stroke::new(lw(1.0), pal::knob_label()));
                }
                p.line_segment([self.at(self.t, r * 0.25), self.at(self.t, r * 0.8)], pointer);
                p.circle_filled(self.at(self.t, r * 0.72), (r * 0.13).max(1.5), self.value);
            }
            KnobLook::Ticks => {
                let n = if r > 14.0 { 15 } else { 11 };
                for i in 0..=n {
                    let t = i as f32 / n as f32;
                    let on = t >= lo - 1e-3 && t <= hi + 1e-3 && hi - lo > 1e-3;
                    p.line_segment([self.at(t, r * 0.78), self.at(t, r * 1.08)], Stroke::new(lw(1.5), if on { self.value } else { pal::knob_track() }));
                }
                p.circle_filled(c, r * 0.62, pal::knob_body());
                p.line_segment([self.at(self.t, r * 0.15), self.at(self.t, r * 0.6)], pointer);
            }
            KnobLook::Pie => {
                p.circle_filled(c, r, pal::knob_track());
                // a fan from the centre: the sector may be wider than half a circle
                let n = 32;
                let mut m = Mesh::default();
                m.colored_vertex(c, self.value);
                for i in 0..=n {
                    m.colored_vertex(self.at(lo + (hi - lo) * i as f32 / n as f32, r * 0.92), self.value);
                }
                for i in 1..=n {
                    m.add_triangle(0, i, i + 1);
                }
                p.add(m);
                p.line_segment([c, self.at(self.t, r * 0.95)], pointer);
            }
        }
        true
    }
}

/// A fader's groove; `y` is where the cap is. Slim faders have a narrow one.
pub fn fader_groove(p: &Painter, look: FaderLook, groove: Rect, y: f32) {
    let edge = Stroke::new(lw(1.0), pal::text().gamma_multiply(0.1));
    let g = if look == FaderLook::Slim { groove.shrink2(vec2((groove.width() - 5.0).max(0.0) / 2.0, 0.0)) } else { groove };
    p.rect(g, cr(4.0), pal::groove(), edge, StrokeKind::Inside);
    if matches!(look, FaderLook::Slim | FaderLook::Bar) {
        let fill = Rect::from_min_max(pos2(g.left() + 1.0, y.min(g.bottom())), g.max - vec2(1.0, 1.0));
        p.rect_filled(fill, cr(3.0), pal::fader_fill().gamma_multiply(if look == FaderLook::Bar { 0.55 } else { 1.0 }));
    }
}

/// A fader's cap in `cap`, filled with `fill` (which follows hover and press).
pub fn fader_cap(p: &Painter, look: FaderLook, cap: Rect, fill: Color32) {
    let shadow = Color32::from_black_alpha(110);
    let c = cap.center();
    match look {
        FaderLook::Cap => {
            p.rect_filled(cap.translate(vec2(0.0, 2.0)), cr(3.0), shadow);
            p.rect_filled(cap, cr(3.0), fill);
            p.rect_filled(Rect::from_center_size(c, vec2(16.0, 2.0)), cr(1.0), pal::fader_mark());
        }
        FaderLook::Round => {
            p.circle_filled(c + vec2(0.0, 1.5), 9.0, shadow);
            p.circle_filled(c, 9.0, fill);
            p.circle_filled(c, 3.0, pal::fader_mark());
        }
        FaderLook::Bar => {
            p.rect_filled(Rect::from_center_size(c, vec2(cap.width() - 8.0, 3.0)), 1.0, fill);
        }
        FaderLook::Slim => {
            p.rect_filled(Rect::from_center_size(c, vec2(18.0, 7.0)), 3.5, fill);
        }
    }
}

/// A level meter's bar filled to `t` (0..1); `at` gives the colour at a height.
pub fn meter(p: &Painter, look: MeterLook, bar: Rect, t: f32, at: impl Fn(f32) -> Color32) {
    if t <= 0.0 {
        return;
    }
    let y_of = |f: f32| bar.bottom() - f * bar.height();
    backdrop::glow(p, Glows::Meters, Rect::from_min_max(pos2(bar.left(), y_of(t)), bar.max), 2.0, at(t));
    match look {
        MeterLook::Gradient => {
            let steps = 4u32;
            let mut mesh = Mesh::default();
            for k in 0..=steps {
                let f = k as f32 / steps as f32 * t;
                mesh.colored_vertex(pos2(bar.left(), y_of(f)), at(f));
                mesh.colored_vertex(pos2(bar.right(), y_of(f)), at(f));
            }
            for a in (0..steps).map(|k| k * 2) {
                mesh.add_triangle(a, a + 1, a + 2);
                mesh.add_triangle(a + 1, a + 3, a + 2);
            }
            p.add(mesh);
        }
        MeterLook::Solid => {
            p.rect_filled(Rect::from_min_max(pos2(bar.left(), y_of(t)), bar.max), cr(1.0), at(t));
        }
        MeterLook::Segments => {
            let n = (bar.height() / 4.0).floor().max(1.0);
            for k in 0..(t * n).ceil() as usize {
                let (a, b) = (k as f32 / n, (k + 1) as f32 / n);
                p.rect_filled(Rect::from_min_max(pos2(bar.left(), y_of(b) + 1.0), pos2(bar.right(), y_of(a))), 0.0, at(b));
            }
        }
    }
}

/// The meter colour at a height (0 = bottom, 1 = full) in a theme: low to middle over the
/// first three quarters, then to high.
pub fn meter_color(r: &Res, pos: f32) -> Color32 {
    let p = pos.clamp(0.0, 1.0);
    if p < 0.75 {
        color::blend(r.get(Tok::MeterLow), r.get(Tok::MeterMid), p / 0.75)
    } else {
        color::blend(r.get(Tok::MeterMid), r.get(Tok::MeterHigh), (p - 0.75) / 0.25)
    }
}

/// A light sheen over the top half of a note or clip.
pub fn gloss(p: &Painter, r: Rect, round: f32) {
    let top = Rect::from_min_max(r.min, pos2(r.right(), r.center().y));
    let c = round.round() as u8;
    p.add(Shape::rect_filled(top, egui::CornerRadius { nw: c, ne: c, sw: 0, se: 0 }, Color32::from_white_alpha(56)));
}
