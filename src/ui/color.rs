// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Ported to Rust from Zrythm (https://www.zrythm.org): `utils/color.cpp` (OKLCH conversion,
// WCAG contrast), `frontends/gui/qml/ZrythmStyle/ZrythmTheme.qml` (state derivation, the
// arranger colour recipe, polarity text) and `frontends/gui/qquick/track_colors.h` (track
// hues). Copyright (C) 2018-2026 Alexandros Theodotou <alex@zrythm.org>, AGPL-3.0-or-later
// with the Zrythm trademark terms. Changes for Karvus: egui `Color32` in and out, track
// hues indexed by colour slot instead of track type.

//! Colour maths for the interface: OKLCH, contrast, hover / press states, clip colours.

use egui::Color32;

/// WCAG 2.x linear-light value of an sRGB channel (0..1).
fn linear_channel(v: f64) -> f64 {
    if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// A linear-light channel back to sRGB, clamped to 0..1.
fn srgb_channel(v: f64) -> f64 {
    (if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }).clamp(0.0, 1.0)
}

fn rgb(c: Color32) -> [f64; 3] {
    [c.r() as f64 / 255.0, c.g() as f64 / 255.0, c.b() as f64 / 255.0]
}

/// (lightness, chroma, hue in degrees 0..360).
pub fn to_oklch(c: Color32) -> (f64, f64, f64) {
    let [r, g, b] = rgb(c).map(linear_channel);
    let l0 = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let l1 = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let l2 = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    let a = 1.9779984951 * l0 - 2.4285922050 * l1 + 0.4505937099 * l2;
    let bb = 0.0259040371 * l0 + 0.7827717662 * l1 - 0.8086757660 * l2;
    let mut hue = bb.atan2(a).to_degrees();
    if hue < 0.0 {
        hue += 360.0;
    }
    (0.2104542553 * l0 + 0.7936177850 * l1 - 0.0040720468 * l2, a.hypot(bb), hue)
}

/// An OKLCH colour, its chroma reduced (by bisection) until it fits the sRGB gamut.
pub fn oklch(lightness: f64, chroma: f64, hue: f64) -> Color32 {
    const BISECTION_STEPS: usize = 24;
    const GAMUT_TOLERANCE: f64 = 0.001;
    let chroma = chroma.max(0.0);
    let (cb, ca) = hue.to_radians().sin_cos();
    let to_linear = |c: f64| {
        let (aa, bb) = (c * ca, c * cb);
        let l0 = (0.9999999985 * lightness + 0.3963377922 * aa + 0.2158037581 * bb).powi(3);
        let l1 = (1.0000000089 * lightness - 0.1055613423 * aa - 0.0638541748 * bb).powi(3);
        let l2 = (1.0000000547 * lightness - 0.0894841821 * aa - 1.2914855379 * bb).powi(3);
        [
            4.0767416613 * l0 - 3.3077115904 * l1 + 0.2309699287 * l2,
            -1.2684380041 * l0 + 2.6097574007 * l1 - 0.3413193963 * l2,
            -0.0041960865 * l0 - 0.7034186145 * l1 + 1.7076147009 * l2,
        ]
    };
    let in_gamut = |v: &[f64; 3]| v.iter().all(|x| *x >= -GAMUT_TOLERANCE && *x <= 1.0 + GAMUT_TOLERANCE);
    let mut lin = to_linear(chroma);
    if !in_gamut(&lin) {
        let (mut lo, mut hi) = (0.0, chroma);
        for _ in 0..BISECTION_STEPS {
            let mid = (lo + hi) / 2.0;
            if in_gamut(&to_linear(mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lin = to_linear(lo);
    }
    let [r, g, b] = lin.map(|v| (srgb_channel(v) * 255.0).round() as u8);
    Color32::from_rgb(r, g, b)
}

fn luminance(c: Color32) -> f64 {
    let [r, g, b] = rgb(c).map(linear_channel);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2.x contrast ratio (1..21).
pub fn contrast(a: Color32, b: Color32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub const LIGHT_INK: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
pub const DARK_INK: Color32 = Color32::from_rgb(0x16, 0x16, 0x16);

/// Text on a fill: white or #161616, whichever reaches 4.5:1 (the higher ratio if neither).
pub fn polarity_text(fill: Color32) -> Color32 {
    let (w, b) = (contrast(LIGHT_INK, fill), contrast(DARK_INK, fill));
    if w >= 4.5 && w >= b {
        LIGHT_INK
    } else if b >= 4.5 {
        DARK_INK
    } else if w >= b {
        LIGHT_INK
    } else {
        DARK_INK
    }
}

/// HSL lightness below one half.
pub fn is_dark(c: Color32) -> bool {
    let [r, g, b] = rgb(c);
    (r.max(g).max(b) + r.min(g).min(b)) / 2.0 < 0.5
}

/// As Qt's `QColor::lighter(factor * 100)`: the HSV value times `factor` (spilling into
/// less saturation when the value tops out).
pub fn lighter(c: Color32, factor: f64) -> Color32 {
    let (h, mut s, mut v) = hsv(c);
    v *= factor;
    if v > 1.0 {
        s = (s - (v - 1.0)).max(0.0);
        v = 1.0;
    }
    from_hsv(h, s, v)
}

/// As Qt's `QColor::darker(factor * 100)`: the HSV value divided by `factor`.
pub fn darker(c: Color32, factor: f64) -> Color32 {
    let (h, s, v) = hsv(c);
    from_hsv(h, s, v / factor)
}

fn hsv(c: Color32) -> (f64, f64, f64) {
    let [r, g, b] = rgb(c);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let d = mx - mn;
    let h = if d == 0.0 {
        0.0
    } else if mx == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if mx == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if mx == 0.0 { 0.0 } else { d / mx }, mx)
}

fn from_hsv(h: f64, s: f64, v: f64) -> Color32 {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let u = |t: f64| ((t + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgb(u(r), u(g), u(b))
}

/// How much brighter hovered things get (and pressed ones stronger).
pub const LIGHTEN: f64 = 1.3;

/// Hover / keyboard focus: dark colours lighter, light ones darker.
pub fn hovered(c: Color32) -> Color32 {
    if is_dark(c) { lighter(c, LIGHTEN) } else { darker(c, LIGHTEN) }
}

/// Pressed: dark colours darker, light ones lighter (or darker when they can't get lighter).
pub fn pressed(c: Color32) -> Color32 {
    if is_dark(c) {
        return darker(c, LIGHTEN);
    }
    let l = lighter(c, LIGHTEN);
    if l == c { darker(c, LIGHTEN) } else { l }
}

/// `base` with `amount` of `overlay` blended in (opaque).
pub fn blend(base: Color32, overlay: Color32, amount: f32) -> Color32 {
    let inv = 1.0 - amount;
    let m = |a: u8, b: u8| (a as f32 * inv + b as f32 * amount).round() as u8;
    Color32::from_rgb(m(base.r(), overlay.r()), m(base.g(), overlay.g()), m(base.b(), overlay.b()))
}

/// Colours of an arranger object from its source (clip or track) colour, in one OKLCH pass:
/// a quiet body, its border, the header band behind the name, and the content ink (notes,
/// waveforms, curves).
#[derive(Clone, Copy, Debug)]
pub struct Recipe {
    pub body: Color32,
    pub border: Color32,
    pub scrim: Color32,
    pub ink: Color32,
}

/// Body opacity: the lane grid shows through.
pub const BODY_ALPHA: f32 = 0.75;
/// Muted clips fade to this.
pub const MUTED_OPACITY: f32 = 0.5;

/// The clip recipe (`dark`: the dark-mode anchors). Muted (or grey) sources come out grey.
pub fn recipe(source: Color32, achromatic: bool, dark: bool) -> Recipe {
    let (_, _, hue) = to_oklch(source);
    let grey = achromatic || hsl_saturation(source) < 0.05;
    let m = if dark { 0 } else { 1 };
    let (ink_l, ink_c) = ([0.60, 0.44][m], [0.21, 0.18][m]);
    let (body_l, body_c) = ([0.30, 0.89][m], [0.065, 0.06][m]);
    let (border_d, scrim_d) = ([0.08, -0.05][m], [-0.08, -0.08][m]);
    let body_c = if grey { 0.0 } else { body_c };
    let ink_c = if grey { 0.0 } else { ink_c };
    Recipe { body: oklch(body_l, body_c, hue), border: oklch(body_l + border_d, body_c, hue), scrim: oklch(body_l + scrim_d, body_c, hue), ink: oklch(ink_l, ink_c, hue) }
}

fn hsl_saturation(c: Color32) -> f64 {
    let [r, g, b] = rgb(c);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let l = (mx + mn) / 2.0;
    if mx == mn {
        0.0
    } else {
        (mx - mn) / (1.0 - (2.0 * l - 1.0).abs())
    }
}

/// Track colour hues (degrees), in hue order: the track-type hues, at least 20° apart,
/// plus a purple to make twelve slots.
pub const TRACK_HUES: [f64; 12] = [0.0, 40.0, 60.0, 80.0, 100.0, 130.0, 155.0, 180.0, 210.0, 250.0, 285.0, 320.0];

/// A track colour: the hue at lightness 0.70 and chroma 0.25 (in dark themes); in light
/// themes the lightness steps down by 0.02 until it reaches 3:1 against the light page
/// (#E3E3E3), but not below 0.45.
pub fn track_hue_color(hue: f64, dark: bool) -> Color32 {
    let (l0, c) = (0.70, 0.25);
    if dark {
        return oklch(l0, c, hue);
    }
    let page = Color32::from_rgb(0xE3, 0xE3, 0xE3);
    let mut l = l0;
    let mut col = oklch(l, c, hue);
    while contrast(col, page) < 3.0 && l - 0.02 >= 0.45 {
        l -= 0.02;
        col = oklch(l, c, hue);
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(c: Color32) -> String {
        format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
    }

    /// The recipe reproduces the worked examples of the design (teal 185°, orange 70°),
    /// within a step of rounding.
    #[test]
    fn clip_recipe_matches_the_examples() {
        let close = |a: Color32, b: &str| {
            let b = u32::from_str_radix(&b[1..], 16).unwrap();
            let (r, g, bl) = ((b >> 16) as i32, ((b >> 8) & 255) as i32, (b & 255) as i32);
            (a.r() as i32 - r).abs() <= 2 && (a.g() as i32 - g).abs() <= 2 && (a.b() as i32 - bl).abs() <= 2
        };
        let teal = oklch(0.7, 0.12, 185.0);
        let r = recipe(teal, false, true);
        assert!(close(r.body, "#003631"), "{}", hex(r.body));
        assert!(close(r.border, "#054D47"), "{}", hex(r.border));
        assert!(close(r.scrim, "#00211D"), "{}", hex(r.scrim));
        assert!(close(r.ink, "#009488"), "{}", hex(r.ink));
        let orange = oklch(0.7, 0.15, 70.0);
        let r = recipe(orange, false, true);
        assert!(close(r.body, "#422700"), "{}", hex(r.body));
        assert!(close(r.ink, "#B17000"), "{}", hex(r.ink));
        // round trip
        let (l, c, h) = to_oklch(Color32::from_rgb(0xFF, 0xAE, 0x00));
        assert_eq!(oklch(l, c, h), Color32::from_rgb(0xFF, 0xAE, 0x00));
    }

    #[test]
    fn states_and_polarity() {
        let b = Color32::from_rgb(0x32, 0x32, 0x32);
        assert_eq!(hex(hovered(b)), "#414141");
        assert_eq!(hex(pressed(b)), "#262626");
        assert_eq!(polarity_text(Color32::from_rgb(0xFF, 0xAE, 0x00)), DARK_INK);
        assert_eq!(polarity_text(Color32::from_rgb(0xD9, 0x03, 0x68)), LIGHT_INK);
    }
}
