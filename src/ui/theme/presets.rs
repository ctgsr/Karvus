//! The built-in themes, and the random one.

use super::*;

/// A built-in theme: its main colours and what it changes on top.
pub struct Preset {
    pub name: &'static str,
    pub group: &'static str,
    pub palette: Palette,
    look: fn(&mut Look),
}

impl Preset {
    pub fn theme(&self) -> Theme {
        let mut look = Look::default();
        (self.look)(&mut look);
        Theme { palette: self.palette, look }
    }
}

pub fn find(name: &str) -> Option<&'static Preset> {
    ALL.iter().find(|p| p.name == name)
}

/// `0xRRGGBB`.
const fn h(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

const fn p(accent: [u8; 3], wave: [u8; 3], playhead: [u8; 3], bg_deep: [u8; 3], bg: [u8; 3], bg_raised: [u8; 3], text_dim: [u8; 3]) -> Palette {
    Palette { accent, wave, playhead, target: [255, 160, 60], contour: [170, 255, 120], good: [120, 230, 140], warn: [255, 190, 90], bg_deep, bg, bg_raised, text_dim }
}

/// Main colours of a light theme: its markers and messages are dark enough to read.
const fn light(accent: u32, wave: u32, bg_deep: u32, bg: u32, bg_raised: u32, text_dim: u32) -> Palette {
    Palette {
        accent: h(accent),
        wave: h(wave),
        playhead: h(0xC05000),
        target: h(0xC85A10),
        contour: h(0x28862C),
        good: h(0x1E8A46),
        warn: h(0xA85A00),
        bg_deep: h(bg_deep),
        bg: h(bg),
        bg_raised: h(bg_raised),
        text_dim: h(text_dim),
    }
}

const fn dark(accent: u32, wave: u32, playhead: u32, bg_deep: u32, bg: u32, bg_raised: u32, text_dim: u32) -> Palette {
    p(h(accent), h(wave), h(playhead), h(bg_deep), h(bg), h(bg_raised), h(text_dim))
}

fn put(l: &mut Look, colors: &[(Tok, u32)]) {
    for (t, c) in colors {
        let [r, g, b] = h(*c);
        l.colors.insert(t.id().into(), Hex([r, g, b, 255]));
    }
}

/// Track colours at one lightness and chroma around the circle, `from` + `span` degrees, in an
/// order that keeps neighbours apart.
fn hues(l: &mut Look, lightness: f64, chroma: f64, from: f64, span: f64) {
    const ORDER: [usize; TRACKS] = [0, 6, 3, 9, 1, 7, 4, 10, 2, 8, 5, 11];
    l.tracks = Some(ORDER.map(|k| {
        let c = color::oklch(lightness, chroma, (from + span * k as f64 / TRACKS as f64).rem_euclid(360.0));
        [c.r(), c.g(), c.b()]
    }));
}

/// Track colours of one hue, told apart by lightness.
fn shades(l: &mut Look, chroma: f64, hue: f64, from: f64, to: f64) {
    const ORDER: [usize; TRACKS] = [11, 4, 8, 1, 10, 3, 7, 0, 9, 5, 2, 6];
    l.tracks = Some(ORDER.map(|k| {
        let c = color::oklch(from + (to - from) * k as f64 / 11.0, chroma, hue);
        [c.r(), c.g(), c.b()]
    }));
}

fn corners(l: &mut Look, all: f32) {
    let s = &mut l.style;
    (s.corner, s.window_corner, s.clip_corner, s.note_corner) = (all, all * 1.4, all, (all * 0.5).min(10.0));
}

fn looks(l: &mut Look, knob: KnobLook, fader: FaderLook, meter: MeterLook, note: NoteLook, clip: ClipLook) {
    let s = &mut l.style;
    (s.knob, s.fader, s.meter, s.note, s.clip) = (knob, fader, meter, note, clip);
}

fn meter(l: &mut Look, low: u32, mid: u32, high: u32, over: u32) {
    put(l, &[(Tok::MeterLow, low), (Tok::MeterMid, mid), (Tok::MeterHigh, high), (Tok::MeterOver, over)]);
}

fn mono(l: &mut Look) {
    l.style.font = Face::Hack;
    l.style.text = 0.92;
    l.style.labels = 0.92;
}

/// Main colours of a pure black theme: greys and one accent.
const fn black(accent: u32, wave: u32, playhead: u32) -> Palette {
    Palette { target: h(0xD8D8D8), contour: h(0xFFFFFF), good: h(0xE0E0E0), warn: h(0xFF7A70), ..dark(accent, wave, playhead, 0x000000, 0x000000, 0x121212, 0x8C8C8C) }
}

/// The shapes of the Blackout family: square, thin outlines, slim faders.
fn blackout(l: &mut Look) {
    corners(l, 0.0);
    looks(l, KnobLook::Dial, FaderLook::Slim, MeterLook::Solid, NoteLook::Flat, ClipLook::Outline);
    l.style.outline = 1.0;
    put(l, &[(Tok::Folder, 0xD8D8D8), (Tok::Record, 0xE0201A), (Tok::RecordText, 0xFF6A60)]);
}

/// Colours people with red-green colour blindness tell apart (after Okabe and Ito), then
/// lighter and darker ones.
const SAFE: [[u8; 3]; TRACKS] = [
    h(0xE69F00), h(0x56B4E9), h(0xF0E442), h(0x3A8FD0), h(0xE8743B), h(0xA9D8F5), h(0xCC79A7), h(0x00B08A), h(0xFFD08A), h(0x8C9BFF), h(0xBFBFBF), h(0xF7B6D8),
];

// the dark tokens and amber accent of Zrythm's design (DESIGN.md, FSFAP)
pub const AMBER: Palette = Palette { accent: [0xFF, 0xAE, 0x00], wave: [0x40, 0xB4, 0xFF], playhead: [0xFF, 0xAE, 0x00], target: [0xFF, 0x55, 0x00], contour: [0x40, 0xFF, 0xA0], good: [0x00, 0xB8, 0x9F], warn: [0xFF, 0xD1, 0x00], bg_deep: [0x0F, 0x0F, 0x0F], bg: [0x16, 0x16, 0x16], bg_raised: [0x21, 0x21, 0x21], text_dim: [0x96, 0x96, 0x96] };

const fn preset(name: &'static str, group: &'static str, palette: Palette, look: fn(&mut Look)) -> Preset {
    Preset { name, group, palette, look }
}

pub const GROUPS: [&str; 7] = ["Dark", "Black", "Light", "Retro", "Neon", "Pastel", "Easy to see"];

/// The built-in themes. The first is the default.
pub static ALL: &[Preset] = &[
    preset("Amber", "Dark", AMBER, |_| {}),
    preset("Karvus", "Dark", p([255, 79, 154], [86, 214, 255], [255, 230, 90], [16, 17, 22], [24, 25, 32], [34, 36, 46], [140, 145, 165]), |_| {}),
    preset("Ocean", "Dark", p([70, 160, 255], [90, 235, 210], [255, 220, 110], [12, 17, 24], [18, 25, 34], [27, 36, 48], [130, 150, 175]), |_| {}),
    preset("Forest", "Dark", p([120, 220, 110], [230, 210, 120], [255, 240, 150], [14, 19, 15], [21, 27, 22], [31, 39, 32], [140, 160, 140]), |_| {}),
    preset("Sunset", "Dark", p([255, 120, 60], [255, 200, 90], [255, 245, 170], [22, 15, 15], [31, 21, 22], [43, 30, 31], [170, 145, 145]), |_| {}),
    preset("Violet", "Dark", p([175, 110, 255], [255, 120, 210], [255, 225, 110], [16, 14, 24], [24, 21, 34], [35, 31, 48], [150, 140, 175]), |_| {}),
    preset("Mono", "Dark", p([235, 235, 240], [170, 180, 195], [255, 210, 80], [14, 14, 15], [22, 22, 24], [33, 33, 36], [140, 140, 148]), |_| {}),
    preset("Midnight", "Dark", dark(0x7AA2FF, 0x9CE0FF, 0xFFD166, 0x070912, 0x0D101C, 0x171C2E, 0x8A93B5), |l| {
        corners(l, 8.0);
        hues(l, 0.72, 0.13, 180.0, 200.0);
        l.style.knob = KnobLook::Dial;
    }),
    preset("Graphite", "Dark", dark(0x5AC8C0, 0xB8C4CC, 0xF2F2F2, 0x202325, 0x2A2E31, 0x363B3F, 0xA4ADB3), |l| {
        corners(l, 3.0);
        hues(l, 0.68, 0.09, 0.0, 360.0);
        looks(l, KnobLook::Dial, FaderLook::Cap, MeterLook::Segments, NoteLook::Flat, ClipLook::Solid);
    }),
    preset("Arctic night", "Dark", dark(0x88C8DC, 0xA8D8B0, 0xF0D890, 0x1C222C, 0x252C38, 0x323B4A, 0xA0ACC0), |l| {
        hues(l, 0.75, 0.08, 150.0, 330.0);
        meter(l, 0x8CC8A0, 0xE8D090, 0xE0A080, 0xE07078);
    }),
    preset("Ember", "Dark", dark(0xFF5A36, 0xFFB03A, 0xFFF0B0, 0x100A08, 0x1A110E, 0x281A15, 0xB09488), |l| {
        hues(l, 0.7, 0.17, 0.0, 110.0);
        looks(l, KnobLook::Pie, FaderLook::Bar, MeterLook::Gradient, NoteLook::Gloss, ClipLook::Quiet);
        meter(l, 0xB83A10, 0xFF8A1E, 0xFFD24A, 0xFFFFFF);
    }),
    preset("Cherry", "Dark", dark(0xF23D5E, 0xFF9DB0, 0xFFFFFF, 0x140A0E, 0x1E1016, 0x2E1A22, 0xB8929E), |l| {
        corners(l, 10.0);
        hues(l, 0.7, 0.16, 300.0, 130.0);
    }),
    preset("Coffee", "Dark", dark(0xD9A066, 0xE8D8B8, 0xFFE0A0, 0x1A1410, 0x241C17, 0x342921, 0xB09C88), |l| {
        hues(l, 0.7, 0.08, 20.0, 360.0);
        looks(l, KnobLook::Ticks, FaderLook::Round, MeterLook::Solid, NoteLook::Flat, ClipLook::Quiet);
        meter(l, 0xA8B060, 0xE0B850, 0xE08848, 0xE85040);
    }),
    preset("Blackout", "Black", black(0xFFFFFF, 0x9A9A9A, 0xFF3B30), |l| {
        blackout(l);
        shades(l, 0.0, 0.0, 0.45, 0.95);
        meter(l, 0xB0B0B0, 0xE0E0E0, 0xFFFFFF, 0xFF3B30);
    }),
    preset("Blackout red", "Black", black(0xFF3B30, 0xC8C8C8, 0xFFFFFF), |l| {
        blackout(l);
        shades(l, 0.19, 27.0, 0.5, 0.85);
        meter(l, 0x8A1C16, 0xFF3B30, 0xFF9A90, 0xFFFFFF);
    }),
    preset("Blackout blue", "Black", black(0x4DA3FF, 0xC8C8C8, 0xFFFFFF), |l| {
        blackout(l);
        shades(l, 0.14, 250.0, 0.5, 0.88);
        meter(l, 0x1C5A9C, 0x4DA3FF, 0xB8DCFF, 0xFF3B30);
    }),
    preset("Blackout violet", "Black", black(0xB07CFF, 0xC8C8C8, 0xFFFFFF), |l| {
        blackout(l);
        shades(l, 0.17, 300.0, 0.5, 0.86);
        meter(l, 0x5A34A0, 0xB07CFF, 0xE0CCFF, 0xFF3B30);
    }),
    preset("Blackout gold", "Black", black(0xE8B84A, 0xC8C8C8, 0xFFFFFF), |l| {
        blackout(l);
        shades(l, 0.12, 85.0, 0.5, 0.9);
        meter(l, 0x86682A, 0xE8B84A, 0xFFE8B0, 0xFF3B30);
    }),
    preset("Blackout colour", "Black", black(0xFFFFFF, 0xC8C8C8, 0xFF3B30), |l| {
        blackout(l);
        hues(l, 0.75, 0.18, 0.0, 360.0);
    }),
    preset("Blackout soft", "Black", black(0xD8D8D8, 0x9A9A9A, 0xFFFFFF), |l| {
        blackout(l);
        shades(l, 0.0, 0.0, 0.5, 0.88);
        corners(l, 10.0);
        looks(l, KnobLook::Arc, FaderLook::Round, MeterLook::Solid, NoteLook::Flat, ClipLook::Quiet);
        l.style.outline = 0.0;
        put(l, &[(Tok::Text, 0xE4E4E4), (Tok::Button, 0x1E1E1E)]);
        meter(l, 0x808080, 0xB8B8B8, 0xE8E8E8, 0xFF6A60);
    }),
    preset("Whiteout", "Black", Palette { playhead: h(0xE0201A), target: h(0x303030), contour: h(0x000000), good: h(0x303030), warn: h(0xB02018), ..light(0x000000, 0x505050, 0xFFFFFF, 0xFFFFFF, 0xF2F2F2, 0x646464) }, |l| {
        blackout(l);
        shades(l, 0.0, 0.0, 0.2, 0.62);
        put(l, &[(Tok::Text, 0x000000), (Tok::Folder, 0x202020), (Tok::RecordText, 0xC0201A), (Tok::Selected, 0x000000), (Tok::SelectedText, 0xFFFFFF)]);
        meter(l, 0x909090, 0x505050, 0x000000, 0xE0201A);
    }),
    preset("Light", "Light", Palette { accent: [214, 40, 120], wave: [20, 120, 190], playhead: [220, 140, 0], target: [220, 110, 20], contour: [40, 150, 40], good: [30, 150, 70], warn: [200, 110, 0], bg_deep: [250, 250, 252], bg: [236, 237, 241], bg_raised: [224, 226, 232], text_dim: [95, 100, 115] }, |_| {}),
    preset("Paper", "Light", light(0x2458C8, 0x3A4A5A, 0xFFFFFF, 0xF6F5F2, 0xE9E7E2, 0x64625C), |l| {
        corners(l, 3.0);
        l.style.shadow = 0.5;
        l.style.outline = 1.0;
        l.style.knob = KnobLook::Dial;
    }),
    preset("Sepia", "Light", light(0xA04A18, 0x7A5A30, 0xFBF3E0, 0xF1E6CD, 0xE5D7B8, 0x6E5C42), |l| {
        hues(l, 0.58, 0.1, 20.0, 360.0);
        put(l, &[(Tok::Text, 0x33261A), (Tok::Button, 0xDBC9A2), (Tok::KeyWhite, 0xFBF3E0), (Tok::KeyBlack, 0x4A3826)]);
        looks(l, KnobLook::Ticks, FaderLook::Round, MeterLook::Solid, NoteLook::Flat, ClipLook::Quiet);
        meter(l, 0x7A8A3A, 0xC89020, 0xC05A18, 0xB02018);
    }),
    preset("Daylight", "Light", light(0x0077CC, 0x0A8F8A, 0xFFFFFF, 0xEAF1F8, 0xD9E5F0, 0x506478), |l| {
        corners(l, 9.0);
        hues(l, 0.62, 0.15, 180.0, 330.0);
        put(l, &[(Tok::Button, 0xCADBEA)]);
        l.style.clip = ClipLook::Solid;
        l.style.note = NoteLook::Gloss;
    }),
    preset("Terminal", "Retro", Palette { target: h(0x7CFFA0), contour: h(0xB8FFC8), good: h(0x39FF6A), warn: h(0xE4FF6A), ..dark(0x39FF6A, 0x2BC052, 0xD8FFE0, 0x020602, 0x050B06, 0x0C180F, 0x4FA866) }, |l| {
        mono(l);
        corners(l, 0.0);
        shades(l, 0.2, 148.0, 0.5, 0.9);
        put(l, &[(Tok::Text, 0xB8FFC8), (Tok::RecordText, 0xE4FF6A), (Tok::KeyWhite, 0x8FD8A0), (Tok::KeyBlack, 0x0C2412), (Tok::KeyText, 0x04140A)]);
        looks(l, KnobLook::Ticks, FaderLook::Slim, MeterLook::Segments, NoteLook::Outline, ClipLook::Outline);
        l.style.outline = 1.0;
        l.style.shadow = 0.0;
        meter(l, 0x1E9040, 0x39FF6A, 0xB8FFC8, 0xFFFFFF);
    }),
    preset("Phosphor", "Retro", Palette { target: h(0xFFC860), contour: h(0xFFE8B0), good: h(0xFFB000), warn: h(0xFF8A30), ..dark(0xFFB000, 0xD08A00, 0xFFE8B0, 0x080400, 0x100900, 0x1E1200, 0xB88438) }, |l| {
        mono(l);
        corners(l, 0.0);
        shades(l, 0.15, 75.0, 0.5, 0.9);
        put(l, &[(Tok::Text, 0xFFD88A), (Tok::RecordText, 0xFF8A30), (Tok::KeyWhite, 0xE0B060), (Tok::KeyBlack, 0x2A1800), (Tok::KeyText, 0x201000)]);
        looks(l, KnobLook::Ticks, FaderLook::Slim, MeterLook::Segments, NoteLook::Outline, ClipLook::Outline);
        l.style.outline = 1.0;
        l.style.shadow = 0.0;
        meter(l, 0x8A5C00, 0xFFB000, 0xFFE0A0, 0xFFFFFF);
    }),
    preset("Pocket game", "Retro", Palette { playhead: h(0x0F380F), target: h(0x0F380F), contour: h(0x0F380F), good: h(0x1E4A20), warn: h(0x0F2A12), ..light(0x2C5A30, 0x306230, 0xA8BC50, 0x9BB04A, 0x8AA040, 0x26482A) }, |l| {
        mono(l);
        corners(l, 0.0);
        shades(l, 0.09, 140.0, 0.3, 0.5);
        put(l, &[(Tok::Text, 0x0F2A12), (Tok::Selected, 0x1E4A20), (Tok::SelectedText, 0xD0E480), (Tok::Record, 0x0F380F), (Tok::RecordText, 0x0F2A12), (Tok::Solo, 0x306230), (Tok::Label, 0x0F2A12), (Tok::Section, 0x0F2A12), (Tok::Error, 0x0F2A12), (Tok::NoteText, 0xC8DC70), (Tok::KeyWhite, 0xC0D468), (Tok::KeyBlack, 0x0F380F)]);
        looks(l, KnobLook::Dial, FaderLook::Bar, MeterLook::Segments, NoteLook::Flat, ClipLook::Solid);
        l.style.outline = 1.0;
        l.style.shadow = 0.0;
        meter(l, 0x4A7A30, 0x306230, 0x0F380F, 0x000000);
    }),
    preset("Beige box", "Retro", light(0x000088, 0x006E6E, 0xFFFFFF, 0xC6C3BC, 0xD2CFC8, 0x4A4A48), |l| {
        corners(l, 0.0);
        hues(l, 0.6, 0.13, 0.0, 360.0);
        put(l, &[(Tok::Button, 0xDAD7D0), (Tok::ButtonBorder, 0x6C6A64), (Tok::Border, 0x4A4A48), (Tok::Selected, 0x000088), (Tok::SelectedText, 0xFFFFFF), (Tok::Section, 0x000088), (Tok::Lcd, 0xDCE8C8)]);
        looks(l, KnobLook::Dial, FaderLook::Cap, MeterLook::Segments, NoteLook::Gloss, ClipLook::Solid);
        l.style.outline = 1.0;
        l.style.shadow = 0.6;
    }),
    preset("Cassette", "Retro", dark(0xF2703A, 0x4FB8A8, 0xF6E3B4, 0x241C1C, 0x30262A, 0x40343A, 0xC0AA9C), |l| {
        corners(l, 5.0);
        l.tracks = Some([h(0xF2703A), h(0x4FB8A8), h(0xF2B544), h(0xD84C4C), h(0x7FB069), h(0x5C9EAD), h(0xE8D8A0), h(0xC06C84), h(0xE59866), h(0x9AC4B0), h(0xB08D57), h(0xA98BC0)]);
        put(l, &[(Tok::Text, 0xFBEFD5), (Tok::KeyWhite, 0xF6E8C8), (Tok::KeyBlack, 0x3A2A28)]);
        looks(l, KnobLook::Dial, FaderLook::Cap, MeterLook::Segments, NoteLook::Gloss, ClipLook::Solid);
        meter(l, 0x4FB8A8, 0xF2B544, 0xF2703A, 0xFF3A3A);
    }),
    preset("Neon city", "Neon", dark(0xFF2E97, 0x00F0FF, 0xFFF200, 0x06040F, 0x0C0819, 0x181030, 0x9C8CCB), |l| {
        hues(l, 0.76, 0.24, 180.0, 210.0);
        looks(l, KnobLook::Arc, FaderLook::Bar, MeterLook::Gradient, NoteLook::Gloss, ClipLook::Outline);
        put(l, &[(Tok::Section, 0x00F0FF), (Tok::Border, 0xFF2E97), (Tok::BarLine, 0x3A2470)]);
        meter(l, 0x00B8FF, 0xB040FF, 0xFF2E97, 0xFFF200);
    }),
    preset("Mall at night", "Neon", dark(0xFF71CE, 0x7DF5F0, 0xFFFB96, 0x1C1232, 0x281A45, 0x38265E, 0xBBA6DC), |l| {
        corners(l, 10.0);
        hues(l, 0.8, 0.14, 170.0, 220.0);
        looks(l, KnobLook::Pie, FaderLook::Round, MeterLook::Gradient, NoteLook::Gloss, ClipLook::Solid);
        put(l, &[(Tok::Section, 0x7DF5F0)]);
        meter(l, 0x7DF5F0, 0xB9A0FF, 0xFF71CE, 0xFFFB96);
    }),
    preset("Laser", "Neon", Palette { target: h(0xFF8A80), contour: h(0xFFC0C0), good: h(0xFF9A9A), warn: h(0xFFB060), ..dark(0xFF1744, 0xFF6E6E, 0xFFFFFF, 0x050000, 0x0C0304, 0x1C080B, 0xB8747C) }, |l| {
        corners(l, 2.0);
        hues(l, 0.65, 0.22, 340.0, 100.0);
        looks(l, KnobLook::Ticks, FaderLook::Slim, MeterLook::Segments, NoteLook::Outline, ClipLook::Outline);
        meter(l, 0x8A0A20, 0xFF1744, 0xFF8A80, 0xFFFFFF);
    }),
    preset("Radioactive", "Neon", dark(0xC6FF00, 0x00FFA0, 0xFF4DFF, 0x060803, 0x0D1008, 0x1A2010, 0x9AAA78), |l| {
        hues(l, 0.82, 0.2, 90.0, 240.0);
        looks(l, KnobLook::Pie, FaderLook::Bar, MeterLook::Solid, NoteLook::Flat, ClipLook::Outline);
        l.style.grid = 1.4;
    }),
    preset("Cotton candy", "Pastel", light(0xC2407F, 0x3E84B8, 0xFFFAFD, 0xFBEDF5, 0xF2DDEB, 0x755C70), |l| {
        corners(l, 12.0);
        hues(l, 0.74, 0.11, 200.0, 330.0);
        put(l, &[(Tok::Button, 0xF0CFE2)]);
        looks(l, KnobLook::Pie, FaderLook::Round, MeterLook::Gradient, NoteLook::Gloss, ClipLook::Solid);
        meter(l, 0x7CC4E8, 0xC8A0E0, 0xF088B8, 0xD83060);
    }),
    preset("Lavender milk", "Pastel", light(0x6A4FC0, 0x8060A8, 0xFDFBFF, 0xF1EDFA, 0xE4DDF3, 0x625A7C), |l| {
        corners(l, 9.0);
        hues(l, 0.7, 0.1, 230.0, 330.0);
        put(l, &[(Tok::Button, 0xDCD2F0)]);
        looks(l, KnobLook::Arc, FaderLook::Round, MeterLook::Solid, NoteLook::Flat, ClipLook::Quiet);
    }),
    preset("Peach fizz", "Pastel", light(0xBC4A26, 0x2E8078, 0xFFFBF6, 0xFDF0E4, 0xF6E0CE, 0x755E50), |l| {
        corners(l, 11.0);
        hues(l, 0.74, 0.12, 0.0, 200.0);
        put(l, &[(Tok::Button, 0xF5D3B8)]);
        looks(l, KnobLook::Dial, FaderLook::Round, MeterLook::Gradient, NoteLook::Gloss, ClipLook::Solid);
    }),
    preset("Dusk pastel", "Pastel", dark(0xF5B8D0, 0xB0D8F0, 0xFFF0B8, 0x23202E, 0x2D293A, 0x3B364B, 0xB4AAC8), |l| {
        corners(l, 10.0);
        hues(l, 0.82, 0.08, 0.0, 360.0);
        l.style.note = NoteLook::Gloss;
        meter(l, 0xA8E0C0, 0xF5E6A8, 0xF5B8A0, 0xF58098);
    }),
    preset("High contrast", "Easy to see", p([255, 230, 0], [0, 230, 255], [255, 60, 60], [0, 0, 0], [8, 8, 10], [22, 22, 26], [200, 200, 210]), |_| {}),
    preset("Blue and orange", "Easy to see", Palette { target: h(0xE8743B), contour: h(0xF0E442), good: h(0x56B4E9), warn: h(0xF0E442), ..dark(0xE69F00, 0x56B4E9, 0xFFFFFF, 0x0E1116, 0x161A21, 0x232934, 0xA4AFC0) }, |l| {
        l.tracks = Some(SAFE);
        put(l, &[(Tok::Error, 0xFF9A6A), (Tok::Solo, 0x3A8FD0), (Tok::Record, 0xD55E00), (Tok::RecordText, 0xFF9A6A)]);
        meter(l, 0x2C6FB0, 0x8CCBF0, 0xF0C040, 0xFFFFFF);
    }),
    preset("Blue and orange, light", "Easy to see", Palette { playhead: h(0xB04A00), target: h(0xB04A00), contour: h(0x0060A0), good: h(0x0060A0), warn: h(0x9A5200), ..light(0x0060A8, 0x0072B2, 0xFFFFFF, 0xF0F2F5, 0xE1E5EA, 0x4E5966) }, |l| {
        l.tracks = Some([h(0xD58A00), h(0x0072B2), h(0xD55E00), h(0x3A9AD0), h(0x8A6D00), h(0x2F4B8F), h(0xB8588C), h(0x008A6A), h(0xE0A030), h(0x6A78D0), h(0x707070), h(0x9A3C70)]);
        put(l, &[(Tok::Error, 0xA83C00), (Tok::Button, 0xD3DAE2), (Tok::Solo, 0x0072B2), (Tok::Record, 0xC04A00), (Tok::RecordText, 0xA83C00)]);
        meter(l, 0x0072B2, 0x6AB8E8, 0xE69F00, 0xA02000);
    }),
    preset("Red and teal", "Easy to see", Palette { target: h(0xFF8C8C), contour: h(0x7FE8E0), good: h(0x40C8C0), warn: h(0xFF9A9A), ..dark(0xFF6B6B, 0x40D0C8, 0xFFFFFF, 0x101314, 0x191D1F, 0x272D30, 0xA8B4B8) }, |l| {
        shades(l, 0.13, 20.0, 0.55, 0.85);
        let red = l.tracks.unwrap_or(SAFE);
        shades(l, 0.1, 195.0, 0.55, 0.88);
        // reds and teals in turn
        if let Some(t) = &mut l.tracks {
            for i in (0..TRACKS).step_by(2) {
                t[i] = red[i];
            }
        }
        meter(l, 0x2AA8A0, 0xD8F4F0, 0xFF7A7A, 0xFF2020);
    }),
    preset("Large print", "Easy to see", dark(0xFFD23F, 0x7FD8FF, 0xFFFFFF, 0x080808, 0x101010, 0x202020, 0xD0D0D0), |l| {
        let s = &mut l.style;
        (s.text, s.labels, s.line, s.spacing, s.outline, s.grid) = (1.25, 1.2, 1.5, 1.2, 1.0, 1.5);
        s.clip = ClipLook::Solid;
    }),
];

/// A random theme that reads well. The same seed gives the same theme.
pub fn surprise(seed: u64) -> Theme {
    let mut x = seed;
    // splitmix64
    let mut next = move || {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    };
    for _ in 0..60 {
        let t = random(&mut next);
        if Res::new(&t).unreadable().is_empty() {
            return t;
        }
    }
    ALL[0].theme()
}

fn random(next: &mut impl FnMut() -> f64) -> Theme {
    let is_light = next() < 0.25;
    let hue = next() * 360.0;
    // the accent against the background's hue: near, opposite or a third round
    let accent_hue = hue + [30.0, 180.0, 120.0, 240.0][(next() * 4.0) as usize % 4] + next() * 30.0;
    let tint = next() * if is_light { 0.03 } else { 0.05 };
    let c = |l: f64, ch: f64, h: f64| {
        let c = color::oklch(l, ch, h.rem_euclid(360.0));
        [c.r(), c.g(), c.b()]
    };
    let vivid = 0.1 + next() * 0.15;
    let palette = if is_light {
        Palette {
            accent: c(0.5, vivid, accent_hue),
            wave: c(0.52, vivid, accent_hue + 90.0),
            playhead: c(0.5, 0.17, accent_hue + 180.0),
            bg_deep: c(0.985, tint * 0.4, hue),
            bg: c(0.95, tint, hue),
            bg_raised: c(0.9, tint, hue),
            text_dim: c(0.47, tint, hue),
            ..light(0, 0, 0, 0, 0, 0)
        }
    } else {
        let l = 0.16 + next() * 0.1;
        Palette {
            accent: c(0.75, vivid, accent_hue),
            wave: c(0.8, vivid * 0.8, accent_hue + 90.0),
            playhead: c(0.92, 0.12, accent_hue + 180.0),
            bg_deep: c(l - 0.05, tint, hue),
            bg: c(l, tint, hue),
            bg_raised: c(l + 0.07, tint, hue),
            text_dim: c(0.71, tint, hue),
            ..dark(0, 0, 0, 0, 0, 0, 0)
        }
    };
    let mut look = Look::default();
    let l = &mut look;
    hues(l, if is_light { 0.62 } else { 0.72 }, 0.07 + next() * 0.16, next() * 360.0, if next() < 0.5 { 360.0 } else { 200.0 });
    corners(l, (next() * 13.0).round() as f32);
    macro_rules! pick {
        ($e:ident) => {
            $e::ALL[(next() * $e::ALL.len() as f64) as usize % $e::ALL.len()].0
        };
    }
    looks(l, pick!(KnobLook), pick!(FaderLook), pick!(MeterLook), pick!(NoteLook), pick!(ClipLook));
    if is_light {
        // halfway to white is about the panel colour: buttons a step darker instead
        let [r, g, b] = c(0.87, tint * 1.3, hue);
        l.colors.insert(Tok::Button.id().into(), Hex([r, g, b, 255]));
    }
    if next() < 0.25 {
        l.style.outline = 1.0;
    }
    if next() < 0.12 {
        mono(l);
    }
    Theme { palette, look }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every built-in theme has its own name, a known group, readable text, and values in range.
    #[test]
    fn presets_are_sound() {
        assert_eq!(ALL[0].name, "Amber");
        assert!(ALL.len() >= 30);
        let mut bad = Vec::new();
        for (i, p) in ALL.iter().enumerate() {
            assert!(GROUPS.contains(&p.group), "{}", p.name);
            assert!(ALL[..i].iter().all(|q| q.name != p.name), "{} twice", p.name);
            let t = p.theme();
            let mut clean = t.look.clone();
            clean.sanitize();
            assert_eq!(clean, t.look, "{}", p.name);
            let r = Res::new(&t);
            let apart = color::contrast(r.get(Tok::Button), rgb(p.palette.bg));
            if apart < 1.12 && r.style.outline == 0.0 && p.name != "Light" {
                bad.push(format!("{}: buttons look like the panel, {apart:.2}", p.name));
            }
            for (what, c) in r.unreadable() {
                bad.push(format!("{}: {what} {c:.1}", p.name));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// Random themes read well too, and differ.
    #[test]
    fn surprises_read_well() {
        for s in 0..150 {
            let t = surprise(s);
            assert_ne!(t.palette, AMBER, "seed {s} found nothing");
            assert!(Res::new(&t).unreadable().is_empty(), "seed {s}");
            assert_ne!(t, surprise(s + 1));
        }
    }
}
