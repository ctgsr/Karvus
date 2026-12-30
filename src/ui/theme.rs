//! Colours, fonts, shapes and the egui style. A `Theme` is the main colours (`Palette`) plus a
//! `Look`: overrides of single colours, track colours, style (fonts, corners, knob shapes…) and a
//! background pictures, gradients, glow and a texture (drawn by `backdrop`). `Res` is a theme worked out: every colour of the `tokens!` table, unset
//! ones derived from the main colours. Draw with `pal::name()` for colours, `fid` / `fmono` for
//! painted text, `ts` for sizes, `lw` for line widths and `cr` for corner radii; those read the
//! current theme (Settings > Appearance, the Theme window in `ui/themes.rs`).

use super::color;
use egui::{Color32, CornerRadius, FontId, Stroke, Visuals};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

pub mod backdrop;
pub mod files;
pub mod presets;

/// The main colours, as RGB: every other colour follows them until it is set by itself.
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
        presets::AMBER
    }
}

impl Palette {
    /// The main colours for the editor: name, field, what it is.
    pub fn rows(&mut self) -> [(&'static str, &mut [u8; 3], &'static str); 11] {
        [
            ("Accent", &mut self.accent, "Highlights, selections, switched-on things"),
            ("Windows", &mut self.bg_raised, "Windows and cards"),
            ("Panels", &mut self.bg, "Panels: most other backgrounds follow this"),
            ("Editors", &mut self.bg_deep, "Behind graphs, fields and editors"),
            ("Dim text", &mut self.text_dim, "Secondary text"),
            ("Waveform", &mut self.wave, "Waveforms and second highlights"),
            ("Playhead", &mut self.playhead, "The playhead"),
            ("Markers", &mut self.target, "Targets, roots, scenes"),
            ("Contour", &mut self.contour, "Pitch contours"),
            ("Good", &mut self.good, "OK messages"),
            ("Warning", &mut self.warn, "Warnings"),
        ]
    }
}

/// An RGBA colour, saved as `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hex(pub [u8; 4]);

impl Hex {
    pub fn color(self) -> Color32 {
        let [r, g, b, a] = self.0;
        Color32::from_rgba_unmultiplied(r, g, b, a)
    }
    pub fn text(self) -> String {
        let [r, g, b, a] = self.0;
        if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
    }
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('#');
        if !s.is_ascii() || !matches!(s.len(), 6 | 8) {
            return None;
        }
        let mut c = [255u8; 4];
        for (i, v) in c.iter_mut().enumerate().take(s.len() / 2) {
            *v = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Hex(c))
    }
}

impl Serialize for Hex {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.text())
    }
}

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Hex::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("bad colour {s:?} (want #rrggbb or #rrggbbaa)")))
    }
}

/// Which font a kind of text uses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Face {
    /// Ubuntu Light for text, Hack for numbers.
    #[default]
    Standard,
    Ubuntu,
    Hack,
    /// A font file kept with the themes (`files::add_font`).
    File(String),
}

macro_rules! looks {
    ($(#[$m:meta])* $name:ident { $first:ident = $fl:literal, $($v:ident = $l:literal),* }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { #[default] $first, $($v),* }
        impl $name {
            pub const ALL: &'static [($name, &'static str)] = &[($name::$first, $fl), $(($name::$v, $l)),*];
        }
    };
}
looks!(KnobLook { Arc = "Arc", Dial = "Dial", Ticks = "Ticks", Pie = "Pie" });
looks!(FaderLook { Cap = "Cap", Round = "Round", Bar = "Bar", Slim = "Slim" });
looks!(MeterLook { Gradient = "Gradient", Segments = "Segments", Solid = "Solid" });
looks!(NoteLook { Flat = "Flat", Gloss = "Gloss", Outline = "Outline" });
looks!(ClipLook { Quiet = "Quiet", Solid = "Solid", Outline = "Outline" });
looks!(PictureFit { Fill = "Fill", Whole = "Whole picture", Stretch = "Stretch", Tile = "Tiles" });
looks!(TextureKind { None = "None", Scanlines = "Scanlines", Grain = "Film grain", Paper = "Paper", Brushed = "Brushed metal", Dots = "Dots" });

/// Everything about a theme that isn't a colour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    pub font: Face,
    /// Numbers and code.
    pub mono: Face,
    /// Size of text in buttons, menus and panels (1 = normal).
    pub text: f32,
    /// Size of the small text painted on clips, notes, rulers, knobs and graphs.
    pub labels: f32,
    pub corner: f32,
    pub window_corner: f32,
    pub clip_corner: f32,
    pub note_corner: f32,
    /// Line widths (1 = normal).
    pub line: f32,
    /// Outline around buttons, in points (0 = none).
    pub outline: f32,
    pub spacing: f32,
    pub shadow: f32,
    /// Strength of grid lines (0 = none, 1 = normal).
    pub grid: f32,
    pub knob: KnobLook,
    pub fader: FaderLook,
    pub meter: MeterLook,
    pub note: NoteLook,
    pub clip: ClipLook,
    /// How solid windows and menus, cards, and buttons are (1 = nothing shows through).
    pub windows: f32,
    pub cards: f32,
    pub buttons: f32,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            font: Face::Standard,
            mono: Face::Standard,
            text: 1.0,
            labels: 1.0,
            corner: 6.0,
            window_corner: 9.0,
            clip_corner: 6.0,
            note_corner: 2.0,
            line: 1.0,
            outline: 0.0,
            spacing: 1.0,
            shadow: 1.0,
            grid: 1.0,
            knob: Default::default(),
            fader: Default::default(),
            meter: Default::default(),
            note: Default::default(),
            clip: Default::default(),
            windows: 1.0,
            cards: 1.0,
            buttons: 1.0,
        }
    }
}

impl Style {
    /// How solid things are, for the editor (as `rows`).
    #[allow(clippy::type_complexity)]
    pub fn solid_rows(&mut self) -> [(&'static str, &mut f32, std::ops::RangeInclusive<f32>, &'static str); 3] {
        [
            ("Windows and menus", &mut self.windows, 0.5..=1.0, "Less than 100 %: what is behind a window shows through"),
            ("Cards", &mut self.cards, 0.0..=1.0, "Boxes inside panels, mixer strips, track names and devices: less shows the panel's picture or gradient through them"),
            ("Buttons", &mut self.buttons, 0.1..=1.0, "Less shows what is behind buttons"),
        ]
    }
    /// The number settings for the editor: name, field, range, what it does.
    #[allow(clippy::type_complexity)]
    pub fn rows(&mut self) -> [(&'static str, &mut f32, std::ops::RangeInclusive<f32>, &'static str); 11] {
        [
            ("Text size", &mut self.text, 0.8..=1.5, "Buttons, menus and panels"),
            ("Small label size", &mut self.labels, 0.8..=1.5, "Names on clips and notes, rulers, knobs, graphs"),
            ("Spacing", &mut self.spacing, 0.6..=1.6, "Room between and inside buttons"),
            ("Button corners", &mut self.corner, 0.0..=14.0, "Buttons, cards and small parts"),
            ("Window corners", &mut self.window_corner, 0.0..=20.0, "Floating windows"),
            ("Clip corners", &mut self.clip_corner, 0.0..=14.0, "Clips in the arrangement"),
            ("Note corners", &mut self.note_corner, 0.0..=10.0, "Notes in the piano roll"),
            ("Line width", &mut self.line, 0.5..=2.5, "Outlines, grid lines and curves"),
            ("Button outline", &mut self.outline, 0.0..=3.0, "An outline around every button"),
            ("Shadows", &mut self.shadow, 0.0..=2.0, "Behind windows and menus"),
            ("Grid strength", &mut self.grid, 0.0..=2.5, "How much grid lines stand out"),
        ]
    }

    fn sanitize(&mut self) {
        let mut std = Style::default();
        for ((_, v, range, _), (_, d, _, _)) in self.rows().into_iter().zip(std.rows()) {
            *v = if v.is_finite() { v.clamp(*range.start(), *range.end()) } else { *d };
        }
        for ((_, v, range, _), _) in self.solid_rows().into_iter().zip(0..) {
            *v = if v.is_finite() { v.clamp(*range.start(), *range.end()) } else { 1.0 };
        }
        for f in [&mut self.font, &mut self.mono] {
            if matches!(f, Face::File(n) if !files::is_asset(n)) {
                *f = Face::Standard;
            }
        }
    }
}

/// A picture behind the arrangement and the piano roll.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picture {
    /// The file kept with the themes (`files::add_picture`), empty for none.
    pub file: String,
    /// How much the lanes cover it (1 = completely).
    pub dim: f32,
    pub blur: f32,
    pub arrangement: bool,
    pub piano_roll: bool,
    /// The other places it shows (ids of `backdrop::Place`).
    pub more: BTreeSet<String>,
    /// One picture across the whole window, each place showing its part of it.
    pub spread: bool,
    pub fit: PictureFit,
    pub zoom: f32,
    /// Which part shows when there is more than fits (0 = left / top, 1 = right / bottom).
    pub x: f32,
    pub y: f32,
    /// Towards black and white, 0..1.
    pub grey: f32,
    /// Towards shades of a colour.
    pub tint: Hex,
    pub tint_amount: f32,
}

impl Default for Picture {
    fn default() -> Self {
        Self { file: String::new(), dim: 0.75, blur: 0.0, arrangement: true, piano_roll: true, more: BTreeSet::new(), spread: false, fit: PictureFit::Fill, zoom: 1.0, x: 0.5, y: 0.5, grey: 0.0, tint: Hex([255, 140, 40, 255]), tint_amount: 0.0 }
    }
}

impl Picture {
    pub fn shows(&self, p: backdrop::Place) -> bool {
        match p {
            backdrop::Place::Arrangement => self.arrangement,
            backdrop::Place::PianoRoll => self.piano_roll,
            p => self.more.contains(p.id()),
        }
    }
    pub fn show_in(&mut self, p: backdrop::Place, on: bool) {
        match p {
            backdrop::Place::Arrangement => self.arrangement = on,
            backdrop::Place::PianoRoll => self.piano_roll = on,
            p if on => _ = self.more.insert(p.id().into()),
            p => _ = self.more.remove(p.id()),
        }
    }
    fn sanitize(&mut self) {
        let std = Picture::default();
        let fix = |v: &mut f32, lo: f32, hi: f32, std: f32| *v = if v.is_finite() { v.clamp(lo, hi) } else { std };
        fix(&mut self.dim, 0.0, 1.0, std.dim);
        fix(&mut self.blur, 0.0, 30.0, std.blur);
        fix(&mut self.zoom, 0.1, 5.0, std.zoom);
        for v in [&mut self.x, &mut self.y] {
            fix(v, 0.0, 1.0, 0.5);
        }
        for v in [&mut self.grey, &mut self.tint_amount] {
            fix(v, 0.0, 1.0, 0.0);
        }
        self.more.retain(|id| backdrop::Place::ALL.iter().any(|p| p.id() == id));
        if !files::is_asset(&self.file) || self.file.ends_with(".ttf") {
            self.file.clear();
        }
    }
}

/// A second colour that a surface fades into, from its own.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gradient {
    pub on: bool,
    pub to: Hex,
    /// How far it gets there, 0..1.
    pub amount: f32,
    /// Degrees: 0 = to the right, 90 = down.
    pub angle: f32,
}

impl Default for Gradient {
    fn default() -> Self {
        Self { on: false, to: Hex([120, 60, 220, 255]), amount: 0.5, angle: 90.0 }
    }
}

/// What can glow: id (saved: keep stable) and name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glows {
    Playhead,
    Buttons,
    Selected,
    Meters,
    Knobs,
    Curves,
}

impl Glows {
    pub const ALL: [Glows; 6] = [Glows::Playhead, Glows::Buttons, Glows::Selected, Glows::Meters, Glows::Knobs, Glows::Curves];
    pub fn id(self) -> &'static str {
        match self {
            Glows::Playhead => "playhead",
            Glows::Buttons => "buttons",
            Glows::Selected => "selected",
            Glows::Meters => "meters",
            Glows::Knobs => "knobs",
            Glows::Curves => "curves",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Glows::Playhead => "Playhead",
            Glows::Buttons => "Buttons that are on",
            Glows::Selected => "Selected clips and notes",
            Glows::Meters => "Meters",
            Glows::Knobs => "Knobs",
            Glows::Curves => "Curves",
        }
    }
}

/// Light around things.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Glow {
    /// 0 = none.
    pub strength: f32,
    /// How far it reaches, in points.
    pub size: f32,
    /// None: each thing in its own colour.
    pub color: Option<Hex>,
    /// The kinds of things without it (ids of `Glows`).
    pub off: BTreeSet<String>,
}

impl Default for Glow {
    fn default() -> Self {
        Self { strength: 0.0, size: 12.0, color: None, off: BTreeSet::new() }
    }
}

/// A fine pattern on the backgrounds, or over everything.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Texture {
    pub kind: TextureKind,
    pub strength: f32,
    pub size: f32,
    pub over: bool,
}

impl Default for Texture {
    fn default() -> Self {
        Self { kind: TextureKind::None, strength: 0.25, size: 1.0, over: false }
    }
}

/// What a theme changes besides the main colours.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// Colours set by themselves, by `Tok::id`.
    pub colors: BTreeMap<String, Hex>,
    /// The twelve track colours, in the order new tracks get them (None: the usual hues).
    pub tracks: Option<[[u8; 3]; TRACKS]>,
    pub style: Style,
    pub picture: Picture,
    /// Pictures of single places (by `backdrop::Place::id`), instead of that one.
    pub pictures: BTreeMap<String, Picture>,
    /// By the id of a place or of one of `backdrop::SURFACES`.
    pub gradients: BTreeMap<String, Gradient>,
    pub glow: Glow,
    pub texture: Texture,
}

impl Look {
    pub fn sanitize(&mut self) {
        self.style.sanitize();
        self.picture.sanitize();
        self.pictures.retain(|id, p| {
            p.sanitize();
            !p.file.is_empty() && backdrop::Place::ALL.iter().any(|p| p.id() == id)
        });
        let fix = |v: &mut f32, lo: f32, hi: f32, std: f32| *v = if v.is_finite() { v.clamp(lo, hi) } else { std };
        self.gradients.retain(|id, g| {
            fix(&mut g.amount, 0.0, 1.0, 0.5);
            fix(&mut g.angle, 0.0, 360.0, 90.0);
            backdrop::is_surface(id)
        });
        fix(&mut self.glow.strength, 0.0, 1.0, 0.0);
        fix(&mut self.glow.size, 2.0, 40.0, 12.0);
        self.glow.off.retain(|id| Glows::ALL.iter().any(|g| g.id() == id));
        fix(&mut self.texture.strength, 0.0, 1.0, 0.25);
        fix(&mut self.texture.size, 0.5, 4.0, 1.0);
    }
}

/// A whole theme.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Theme {
    pub palette: Palette,
    pub look: Look,
}

/// How many track colours there are.
pub const TRACKS: usize = 12;

macro_rules! tokens {
    ($($group:literal { $($v:ident $f:ident, $label:literal, $help:literal, $def:expr;)* })*) => {
        /// A colour of the interface that a theme can set by itself.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(usize)]
        pub enum Tok { $($($v),*),* }
        impl Tok {
            pub const ALL: &'static [Tok] = &[$($(Tok::$v),*),*];
            /// Saved in themes: keep stable.
            pub fn id(self) -> &'static str { match self { $($(Tok::$v => stringify!($f)),*),* } }
            pub fn label(self) -> &'static str { match self { $($(Tok::$v => $label),*),* } }
            pub fn help(self) -> &'static str { match self { $($(Tok::$v => $help),*),* } }
            pub fn group(self) -> &'static str { match self { $($(Tok::$v => $group),*),* } }
            /// The colour while the theme doesn't set it: from the main colours and the tokens
            /// listed before this one.
            fn default(self, r: &Res) -> Color32 {
                fn call(f: impl Fn(&Res) -> Color32, r: &Res) -> Color32 { f(r) }
                match self { $($(Tok::$v => call($def, r)),*),* }
            }
        }
        /// The current colours. (A module, so locals called `sel` or `target` don't clash.)
        pub mod pal {
            use super::*;
            // (some are only used by `apply`, which reads them from the theme itself)
            $($(#[allow(dead_code)] #[doc = $help] pub fn $f() -> Color32 { with(|r| r.get(Tok::$v)) })*)*
            pub fn accent() -> Color32 { with(|r| rgb(r.p.accent)) }
            pub fn wave() -> Color32 { with(|r| rgb(r.p.wave)) }
            pub fn playhead() -> Color32 { with(|r| rgb(r.p.playhead)) }
            pub fn contour() -> Color32 { with(|r| rgb(r.p.contour)) }
            pub fn target() -> Color32 { with(|r| rgb(r.p.target)) }
            pub fn bg_deep() -> Color32 { with(|r| rgb(r.p.bg_deep)) }
            pub fn bg() -> Color32 { with(|r| rgb(r.p.bg)) }
            pub fn bg_raised() -> Color32 { with(|r| rgb(r.p.bg_raised)) }
            pub fn text_dim() -> Color32 { with(|r| rgb(r.p.text_dim)) }
            pub fn good() -> Color32 { with(|r| rgb(r.p.good)) }
            pub fn warn() -> Color32 { with(|r| rgb(r.p.warn)) }
            /// Is the theme light (dark text on light panels)?
            pub fn is_light() -> bool { with(|r| r.light) }
            /// A shade given as it looks on the "Karvus" theme's panels, moved to this theme's.
            pub fn dk(r: u8, g: u8, b: u8) -> Color32 { with(|x| x.dk(r, g, b)) }
            /// The colour of band `i` of an equaliser.
            pub fn band(i: usize) -> Color32 { with(|r| r.band(i)) }
        }
    };
}

tokens! {
    "General" {
        Text text, "Text", "Strong text", |r| if r.light { Color32::from_rgb(20, 22, 28) } else { Color32::WHITE };
        Label label, "Labels", "Ordinary text in panels", |r| color::blend(rgb(r.p.text_dim), r.get(Tok::Text), 0.3);
        Section section, "Section titles", "Titles above groups of settings", |r| rgb(r.p.accent);
        Link link, "Links", "Links to the web", |r| rgb(r.p.accent);
        Error error, "Errors", "Error text, clipping, deleting", |r| if r.light { Color32::from_rgb(200, 40, 40) } else { Color32::from_rgb(240, 80, 80) };
        TopBar top_bar, "Top bar", "Behind the menus at the top", |r| rgb(r.p.bg_deep);
        Card card, "Cards", "Boxes inside panels", |r| rgb(r.p.bg_raised);
        Field field, "Text fields", "Behind typed text and in check boxes", |r| rgb(r.p.bg_deep);
        Border border, "Window border", "Around windows and menus", |r| color::blend(rgb(r.p.bg_raised), r.ink(), 0.08);
        Separator separator, "Separators", "Lines between things in a panel", |r| color::blend(rgb(r.p.bg_raised), r.ink(), 0.06);
        Folder folder, "Folders", "Folder names in the Files tab", |r| rgb(r.p.warn);
        Shadow shadow, "Shadow", "Behind windows and menus", |_| Color32::from_black_alpha(96);
        Selected selected, "Chosen items", "Behind the chosen tab, menu item and selected text", |r| color::blend(rgb(r.p.accent), if r.light { Color32::WHITE } else { Color32::BLACK }, if r.light { 0.6 } else { 0.42 });
        SelectedText selected_text, "Chosen item text", "Text of the chosen tab or menu item", |r| r.readable(rgb(r.p.accent), r.get(Tok::Selected));
        Sel sel, "Selected range", "Selected time in the sample editor and arrangement", |r| fade(rgb(r.p.accent), 40);
    }
    "Buttons" {
        Button button, "Button", "Buttons, sliders and boxes", |r| if r.light { color::blend(rgb(r.p.bg_raised), Color32::WHITE, 0.5) } else { color::blend(rgb(r.p.bg_raised), Color32::WHITE, 0.07) };
        ButtonHover button_hover, "Button, pointer over", "A button under the pointer", |r| color::hovered(r.get(Tok::Button));
        ButtonPress button_press, "Button, pressed", "A button held down", |r| color::pressed(r.get(Tok::Button));
        ButtonText button_text, "Button text", "Text on buttons", |r| color::blend(rgb(r.p.text_dim), r.get(Tok::Text), 0.5);
        ButtonBorder button_border, "Button outline", "Drawn when Style > Button outline is above 0", |r| color::blend(rgb(r.p.bg_raised), r.ink(), 0.25);
        Primary primary, "Main button", "Render, Publish and other main buttons", |r| rgb(r.p.accent);
        PrimaryText primary_text, "Main button text", "Text on main buttons and on accent fills", |r| color::polarity_text(r.get(Tok::Primary));
        Apply apply, "Apply button", "Apply and Send back in the sample editor", |r| color::blend(rgb(r.p.accent), Color32::BLACK, 0.42);
        Record record, "Record", "Recording, and armed tracks", |_| Color32::from_rgb(0xD9, 0x03, 0x68);
        RecordText record_text, "Record, off", "The letter on a record button that is off", |r| if r.light { Color32::from_rgb(190, 0, 85) } else { Color32::from_rgb(0xFF, 0x5F, 0x9E) };
        Solo solo, "Solo", "Tracks set to solo", |_| Color32::from_rgb(0x00, 0x9B, 0x86);
        Mute mute, "Mute", "Muted tracks", |r| r.get(Tok::Text);
    }
    "Arrangement" {
        LaneA lane_a, "Lanes, odd", "Every other track's lane", |r| r.dk(22, 23, 30);
        LaneB lane_b, "Lanes, even", "The lanes between", |r| r.dk(26, 27, 35);
        BarLine bar_line, "Bar lines", "Where bars start", |r| r.grid(r.dk(52, 54, 68));
        BeatLine beat_line, "Beat lines", "Beats inside a bar", |r| r.grid(r.dk(34, 35, 45));
        Ruler ruler, "Ruler", "The bar numbers' background", |r| rgb(r.p.bg);
        RulerText ruler_text, "Ruler text", "Bar numbers and their ticks", |r| rgb(r.p.text_dim);
        LoopArea loop_area, "Loop area", "The looped bars", |r| fade(rgb(r.p.accent), 10);
        Header header, "Track header", "Track names on the left", |r| r.dk(28, 29, 37);
        HeaderGroup header_group, "Group header", "Headers of group tracks", |r| r.dk(32, 33, 43);
        HeaderSelected header_selected, "Selected track", "The header of the selected track", |r| rgb(r.p.bg_raised);
        ClipSelected clip_selected, "Selected clip outline", "Around selected clips", |r| r.get(Tok::Text);
        FadeShade fade_shade, "Faded part", "Shade over the silent part of a clip's fade", |_| Color32::from_black_alpha(110);
        FadeLine fade_line, "Fade curve", "A clip's fade curve", |_| Color32::from_rgba_unmultiplied(255, 255, 255, 170);
        AutoLane auto_lane, "Automation lanes", "Behind automation curves", |r| r.dk(24, 25, 32);
    }
    "Piano roll and keys" {
        RowWhite row_white, "White key rows", "Rows of white keys", |r| r.dk(28, 29, 37);
        RowBlack row_black, "Black key rows", "Rows of black keys", |r| r.dk(20, 21, 27);
        RowRoot row_root, "Root rows", "The scale's root note", |r| color::blend(r.dk(32, 33, 43), rgb(r.p.accent), 0.07);
        RowScale row_scale, "Scale rows", "Notes in the scale", |r| r.dk(32, 33, 43);
        RowOff row_off, "Rows off the scale", "Notes outside the scale", |r| r.dk(16, 16, 21);
        RowHover row_hover, "Row under the pointer", "The row under the pointer", |r| r.dk(36, 37, 50);
        OctaveLine octave_line, "Octave lines", "Under every C", |r| r.grid(r.dk(60, 62, 78));
        RollBar roll_bar, "Bar lines", "Where bars start", |r| r.grid(r.dk(70, 72, 92));
        RollBeat roll_beat, "Beat lines", "Beats inside a bar", |r| r.grid(r.dk(46, 48, 62));
        RollStep roll_step, "Step lines", "Steps inside a beat", |r| r.grid(r.dk(34, 35, 46));
        RollOutside roll_outside, "Outside the clip", "Shade before and after the clip", |r| Color32::from_black_alpha(if r.light { 40 } else { 110 });
        NoteEdge note_edge, "Note outline", "Around notes", |r| r.dk(10, 10, 14);
        NoteSelected note_selected, "Selected note outline", "Around selected notes and their velocity", |r| r.get(Tok::Text);
        PitchLine pitch_line, "Pitch lines", "The pitch drawn on notes in the piano roll", |r| rgb(r.p.warn);
        NoteText note_text, "Note names", "Text on notes", |_| Color32::BLACK;
        KeyWhite key_white, "White keys", "White piano keys", |_| Color32::from_rgb(214, 216, 226);
        KeyBlack key_black, "Black keys", "Black piano keys", |_| Color32::from_rgb(30, 30, 38);
        KeyText key_text, "Key names", "Text on white keys", |r| r.readable(Color32::from_rgb(70, 70, 80), r.get(Tok::KeyWhite));
        KeyDown key_down, "Pressed key", "A key that sounds", |r| rgb(r.p.accent);
    }
    "Mixer and meters" {
        MeterLow meter_low, "Meter, low", "The bottom of a level meter", |_| Color32::from_rgb(0x2B, 0xD7, 0x00);
        MeterMid meter_mid, "Meter, middle", "Loud", |_| Color32::from_rgb(0xF7, 0xFF, 0x11);
        MeterHigh meter_high, "Meter, high", "Near full scale", |_| Color32::from_rgb(0xFF, 0x9C, 0x11);
        MeterOver meter_over, "Meter, over", "Over full scale", |_| Color32::from_rgb(0xFF, 0x47, 0x47);
        MeterBack meter_back, "Meter background", "Behind level meters", |r| rgb(r.p.bg_deep);
        Groove groove, "Fader groove", "Behind a fader's cap", |r| rgb(r.p.bg_deep);
        FaderCap fader_cap, "Fader cap", "The part you drag", |r| r.dk(0x50, 0x50, 0x50);
        FaderMark fader_mark, "Fader cap line", "The line on the cap", |r| rgb(r.p.bg);
        FaderFill fader_fill, "Fader level", "The filled part (Bar and Slim faders) and the 0 dB mark", |r| rgb(r.p.accent);
        Lcd lcd, "Readouts", "Behind the position and tempo digits", |r| rgb(r.p.bg_deep);
    }
    "Knobs" {
        KnobTrack knob_track, "Knob track", "The unfilled ring", |r| rgb(r.p.bg_deep);
        KnobValue knob_value, "Knob value", "The filled ring", |r| rgb(r.p.accent);
        KnobHover knob_hover, "Knob value, pointer over", "The ring of the knob under the pointer", |r| color::blend(r.get(Tok::KnobValue), r.ink(), 0.35);
        KnobBody knob_body, "Knob face", "The middle of a knob", |r| r.get(Tok::Button);
        KnobPointer knob_pointer, "Knob pointer", "The line that shows the position", |r| r.get(Tok::Text);
        KnobText knob_text, "Knob number", "The value under a knob", |r| r.get(Tok::Text);
        KnobLabel knob_label, "Knob name", "The name under a knob", |r| rgb(r.p.text_dim);
    }
    "Waveforms" {
        WaveBack wave_back, "Waveform background", "Behind the sample editor's waveform", |r| rgb(r.p.bg_deep);
        WaveDim wave_dim, "Waveform, unselected", "Outside the selection", |r| color::blend(r.get(Tok::WaveBack), rgb(r.p.wave), 0.45);
        WaveGrid wave_grid, "Time lines", "Lines at round times", |r| r.grid(r.dk(30, 32, 40));
        WaveCentre wave_centre, "Centre line", "Silence, and the line between channels", |r| r.grid(r.dk(45, 48, 60));
        WaveCursor wave_cursor, "Cursor", "Where playback starts", |r| fade(r.get(Tok::Text), 153);
        TrimShade trim_shade, "Trimmed part", "Over the parts of a sample that don't play", |r| Color32::from_black_alpha(if r.light { 70 } else { 160 });
    }
    "Devices and graphs" {
        Graph graph, "Graph background", "Behind equaliser, envelope and filter graphs", |r| rgb(r.p.bg_deep);
        GraphGrid graph_grid, "Graph lines", "Fine lines of a graph", |r| r.grid(r.dk(30, 30, 30));
        GraphStrong graph_strong, "Graph main lines", "0 dB, 100 Hz, 1 kHz, 10 kHz", |r| r.grid(r.dk(54, 54, 54));
        Spectrum spectrum, "Live spectrum", "The sound behind an equaliser's curve", |r| fade(rgb(r.p.wave), 90);
        GraphFill graph_fill, "Graph fill", "Under filter and envelope curves", |r| fade(rgb(r.p.accent), 28);
        Handle handle, "Graph points", "Points to drag in graphs and curves", |r| r.get(Tok::Text);
        Band1 band1, "Band 1", "Equaliser band", |_| Color32::from_rgb(255, 99, 132);
        Band2 band2, "Band 2", "Equaliser band", |_| Color32::from_rgb(255, 160, 60);
        Band3 band3, "Band 3", "Equaliser band", |_| Color32::from_rgb(250, 220, 80);
        Band4 band4, "Band 4", "Equaliser band", |_| Color32::from_rgb(120, 230, 140);
        Band5 band5, "Band 5", "Equaliser band", |_| Color32::from_rgb(86, 214, 255);
        Band6 band6, "Band 6", "Equaliser band", |_| Color32::from_rgb(120, 140, 255);
        Band7 band7, "Band 7", "Equaliser band", |_| Color32::from_rgb(190, 120, 255);
        Band8 band8, "Band 8", "Equaliser band", |_| Color32::from_rgb(255, 120, 220);
    }
    "Video" {
        Stage stage, "Scene background", "Around the scene and the preview picture", |r| rgb(r.p.bg_deep);
        StageGrid stage_grid, "Scene grid", "Cell lines in the scene editor", |r| r.grid(r.dk(60, 62, 78));
    }
}

fn rgb([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn fade(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// A theme worked out: every colour, and the style.
#[derive(Clone, Debug)]
pub struct Res {
    pub p: Palette,
    pub light: bool,
    pub style: Style,
    pub picture: Picture,
    pub pictures: BTreeMap<String, Picture>,
    pub gradients: BTreeMap<String, Gradient>,
    pub glow: Glow,
    pub texture: Texture,
    /// The cards' colour when nothing shows through them.
    card: Color32,
    colors: Vec<Color32>,
    tracks: [Color32; TRACKS],
}

impl Res {
    pub fn new(t: &Theme) -> Self {
        let mut look = t.look.clone();
        look.sanitize();
        let [r, g, b] = t.palette.bg;
        let light = (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000 > 140;
        // hues in an order that keeps neighbouring tracks apart
        const ORDER: [usize; TRACKS] = [0, 6, 3, 9, 1, 7, 4, 10, 2, 8, 5, 11];
        let tracks = match look.tracks {
            Some(c) => c.map(rgb),
            None => ORDER.map(|k| color::track_hue_color(color::TRACK_HUES[k], !light)),
        };
        let mut res = Res { p: t.palette, light, style: look.style, picture: look.picture, pictures: look.pictures, gradients: look.gradients, glow: look.glow, texture: look.texture, card: Color32::BLACK, colors: Vec::with_capacity(Tok::ALL.len()), tracks };
        for t in Tok::ALL {
            let c = look.colors.get(t.id()).map(|c| c.color()).unwrap_or_else(|| t.default(&res));
            res.colors.push(c);
        }
        res.card = res.get(Tok::Card);
        res.colors[Tok::Card as usize] = res.card.gamma_multiply(res.style.cards);
        res
    }
    pub fn get(&self, t: Tok) -> Color32 {
        self.colors[t as usize]
    }
    pub fn track(&self, i: usize) -> Color32 {
        self.tracks[i % TRACKS]
    }
    pub fn track_colors(&self) -> [[u8; 3]; TRACKS] {
        self.tracks.map(|c| [c.r(), c.g(), c.b()])
    }
    fn band(&self, i: usize) -> Color32 {
        self.colors[Tok::Band1 as usize + i % 8]
    }
    /// Towards the text: white on dark themes, black on light ones.
    fn ink(&self) -> Color32 {
        if self.light { Color32::BLACK } else { Color32::WHITE }
    }
    /// `c` if it reads well on `on`, else dark or light text.
    fn readable(&self, c: Color32, on: Color32) -> Color32 {
        if color::contrast(c, on) >= 4.5 { c } else { color::polarity_text(on) }
    }
    /// A shade given as it looks on the "Karvus" theme's panels (24, 25, 32), moved to this
    /// theme's: as far from the panel colour, towards the text or away from it.
    fn dk(&self, r: u8, g: u8, b: u8) -> Color32 {
        const PANEL: f32 = 25.5;
        let l = (r as f32 * 299.0 + g as f32 * 587.0 + b as f32 * 114.0) / 1000.0;
        let bg = rgb(self.p.bg);
        if l >= PANEL {
            color::blend(bg, self.ink(), (l - PANEL) / (255.0 - PANEL))
        } else {
            color::blend(bg, if self.light { Color32::WHITE } else { Color32::BLACK }, (PANEL - l) / PANEL)
        }
    }
    /// A grid line at the style's strength.
    fn grid(&self, c: Color32) -> Color32 {
        let s = self.style.grid;
        if s <= 1.0 { color::blend(rgb(self.p.bg), c, s) } else { color::blend(c, self.ink(), (s - 1.0) * 0.25) }
    }
    /// Text that is hard to read in this theme: what, and its contrast (4.5 reads well).
    pub fn unreadable(&self) -> Vec<(&'static str, f64)> {
        let (bg, raised) = (rgb(self.p.bg), rgb(self.p.bg_raised));
        let dim = rgb(self.p.text_dim);
        let g = |t| self.get(t);
        let worst = |c: Color32, on: &[Color32]| on.iter().map(|b| color::contrast(c, *b)).fold(f64::MAX, f64::min);
        [
            ("Text on panels", worst(g(Tok::Text), &[bg, raised, self.card]), 4.5),
            ("Labels on panels", worst(g(Tok::Label), &[bg, raised, self.card]), 4.0),
            ("Dim text on panels", worst(dim, &[bg, raised, self.card]), 3.0),
            ("Button text", worst(g(Tok::ButtonText), &[g(Tok::Button)]), 4.0),
            ("Main button text", worst(g(Tok::PrimaryText), &[g(Tok::Primary)]), 4.0),
            ("Chosen item text", worst(g(Tok::SelectedText), &[g(Tok::Selected)]), 4.0),
            ("Section titles", worst(g(Tok::Section), &[bg, raised]), 2.8),
            ("Ruler text", worst(g(Tok::RulerText), &[g(Tok::Ruler)]), 3.0),
            ("Key names", worst(g(Tok::KeyText), &[g(Tok::KeyWhite)]), 3.0),
            ("Knob names", worst(g(Tok::KnobLabel), &[self.card]), 3.0),
        ]
        .into_iter()
        .filter(|(_, c, min)| c < min)
        .map(|(n, c, _)| (n, c))
        .collect()
    }
    /// The colours of a clip in the track colour `col`.
    pub fn clip(&self, col: Color32, muted: bool) -> color::Recipe {
        let quiet = color::recipe(col, muted, !self.light);
        if muted {
            return quiet;
        }
        match self.style.clip {
            ClipLook::Quiet => quiet,
            ClipLook::Solid => {
                let body = color::blend(col, Color32::BLACK, 0.12);
                color::Recipe { body, border: color::blend(col, self.ink(), 0.3), scrim: color::blend(col, Color32::BLACK, 0.35), ink: color::polarity_text(body) }
            }
            ClipLook::Outline => color::Recipe { body: color::blend(rgb(self.p.bg_deep), col, 0.08), border: col, scrim: color::blend(rgb(self.p.bg_deep), col, 0.22), ink: col },
        }
    }
}

static CURRENT: LazyLock<RwLock<Arc<Res>>> = LazyLock::new(|| RwLock::new(Arc::new(Res::new(&Theme::default()))));

fn with<R>(f: impl FnOnce(&Res) -> R) -> R {
    f(&CURRENT.read())
}

/// The current theme, worked out.
pub fn current() -> Arc<Res> {
    CURRENT.read().clone()
}

/// The font for text painted at `size` (the theme scales it).
pub fn fid(size: f32) -> FontId {
    FontId::proportional(size * with(|r| r.style.labels))
}
/// The number font for text painted at `size`.
pub fn fmono(size: f32) -> FontId {
    FontId::monospace(size * with(|r| r.style.labels))
}
/// How much more room painted labels need (1 at the normal size and below).
pub fn label_room() -> f32 {
    with(|r| r.style.labels.max(1.0))
}
/// A text size in a panel.
pub fn ts(size: f32) -> f32 {
    size * with(|r| r.style.text)
}
/// A line width.
pub fn lw(w: f32) -> f32 {
    w * with(|r| r.style.line)
}
/// A corner radius (6 = a button's).
pub fn cr(radius: f32) -> f32 {
    radius * with(|r| r.style.corner) / 6.0
}

/// How solid mixer strips and devices are (cards painted by hand).
pub fn card_solid() -> f32 {
    with(|r| r.style.cards)
}

/// The current theme is shared by all tests of a run: one that changes it holds this.
#[cfg(test)]
pub fn test_lock() -> parking_lot::MutexGuard<'static, ()> {
    static ONE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    ONE.lock()
}

/// Use `t` from now on and restyle egui with it.
pub fn set(ctx: &egui::Context, t: &Theme) {
    let res = Arc::new(Res::new(t));
    *CURRENT.write() = res.clone();
    apply(ctx, &res);
}

/// The fonts egui was last given.
static FONTS: RwLock<(Face, Face)> = RwLock::new((Face::Standard, Face::Standard));

fn apply_fonts(ctx: &egui::Context, s: &Style) {
    let want = (s.font.clone(), s.mono.clone());
    if *FONTS.read() == want {
        return;
    }
    let mut defs = egui::FontDefinitions::default();
    for (family, face) in [(egui::FontFamily::Proportional, &want.0), (egui::FontFamily::Monospace, &want.1)] {
        let name = match face {
            Face::Standard => continue,
            Face::Ubuntu => "Ubuntu-Light".to_string(),
            Face::Hack => "Hack".to_string(),
            Face::File(f) => {
                // a file that went missing or doesn't load keeps the standard font
                let Some(bytes) = files::font_bytes(f) else { continue };
                defs.font_data.insert(f.clone(), Arc::new(egui::FontData::from_owned(bytes)));
                f.clone()
            }
        };
        let list = defs.families.entry(family).or_default();
        list.retain(|n| *n != name);
        list.insert(0, name);
    }
    ctx.set_fonts(defs);
    *FONTS.write() = want;
}

fn apply(ctx: &egui::Context, r: &Res) {
    let g = |t| r.get(t);
    let s = &r.style;
    let mut v = if r.light { Visuals::light() } else { Visuals::dark() };
    v.panel_fill = rgb(r.p.bg);
    v.window_fill = rgb(r.p.bg_raised).gamma_multiply(s.windows);
    v.extreme_bg_color = g(Tok::Field);
    v.faint_bg_color = color::blend(rgb(r.p.bg), r.ink(), 0.03);
    v.selection.bg_fill = g(Tok::Selected);
    v.selection.stroke = Stroke::new(s.line, g(Tok::SelectedText));
    v.hyperlink_color = g(Tok::Link);
    v.warn_fg_color = rgb(r.p.warn);
    v.error_fg_color = g(Tok::Error);
    let corner = CornerRadius::same(s.corner.round() as u8);
    let w = &mut v.widgets;
    for x in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        x.corner_radius = corner;
    }
    // buttons: hover and press follow the state rules in `ui::color` unless the theme sets them
    let outline = Stroke::new(s.outline, if s.outline > 0.0 { g(Tok::ButtonBorder) } else { Color32::TRANSPARENT });
    for (x, fill) in [(&mut w.inactive, g(Tok::Button)), (&mut w.hovered, g(Tok::ButtonHover)), (&mut w.active, g(Tok::ButtonPress)), (&mut w.open, g(Tok::ButtonPress))] {
        x.weak_bg_fill = fill.gamma_multiply(s.buttons);
        x.bg_fill = x.weak_bg_fill;
        if s.outline > 0.0 {
            x.bg_stroke = outline;
        }
    }
    w.noninteractive.fg_stroke = Stroke::new(s.line, g(Tok::Label));
    w.inactive.fg_stroke = Stroke::new(s.line, g(Tok::ButtonText));
    w.hovered.fg_stroke = Stroke::new(1.5 * s.line, color::blend(g(Tok::ButtonText), r.ink(), 0.6));
    w.open.fg_stroke = Stroke::new(s.line, color::blend(g(Tok::ButtonText), r.ink(), 0.4));
    w.active.fg_stroke = Stroke::new(s.line, rgb(r.p.accent));
    w.noninteractive.bg_stroke = Stroke::new(s.line, g(Tok::Separator));
    v.window_corner_radius = CornerRadius::same(s.window_corner.round() as u8);
    v.menu_corner_radius = corner;
    v.window_stroke = Stroke::new(s.line, g(Tok::Border));
    let shadow = g(Tok::Shadow).gamma_multiply(s.shadow.min(1.0));
    for sh in [&mut v.window_shadow, &mut v.popup_shadow] {
        sh.color = shadow;
        sh.blur = (sh.blur as f32 * s.shadow.max(0.5)).round().min(255.0) as u8;
    }
    apply_fonts(ctx, s);
    let sizes: BTreeMap<_, _> = egui::Style::default().text_styles.into_iter().map(|(k, f)| (k, FontId::new(f.size * s.text, f.family))).collect();
    // both of egui's styles: the desktop switching between dark and light mustn't undo the theme
    ctx.all_styles_mut(|st| {
        st.visuals = v.clone();
        st.text_styles = sizes.clone();
        st.spacing.item_spacing = egui::vec2(6.0, 5.0) * s.spacing;
        st.spacing.button_padding = egui::vec2(8.0, 3.0) * s.spacing;
        st.spacing.slider_width = 170.0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unset colours follow the main ones and the tokens they build on; set ones win.
    #[test]
    fn colours_follow_and_override() {
        let mut t = Theme::default();
        t.palette.accent = [1, 2, 3];
        let r = Res::new(&t);
        assert_eq!(r.get(Tok::Primary), Color32::from_rgb(1, 2, 3));
        t.look.colors.insert("button".into(), Hex([200, 10, 10, 255]));
        t.look.colors.insert("primary".into(), Hex([9, 9, 9, 255]));
        t.look.colors.insert("from_a_newer_version".into(), Hex([0; 4]));
        let r = Res::new(&t);
        assert_eq!(r.get(Tok::ButtonHover), color::hovered(Color32::from_rgb(200, 10, 10)));
        assert_eq!((r.get(Tok::Primary), r.get(Tok::Link)), (Color32::from_rgb(9, 9, 9), Color32::from_rgb(1, 2, 3)));
        // ids are what themes save: no two alike, and in the enum's order
        let mut ids: Vec<_> = Tok::ALL.iter().map(|t| t.id()).collect();
        assert!(Tok::ALL.iter().enumerate().all(|(i, t)| *t as usize == i));
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), Tok::ALL.len());
    }

    /// Wild numbers and names from a file are put right.
    #[test]
    fn wild_values_are_sanitized() {
        let mut l = Look::default();
        l.style.corner = 1e30;
        l.style.text = f32::NAN;
        l.style.font = Face::File("../../etc/passwd".into());
        l.picture = Picture { file: "/etc/passwd".into(), dim: -4.0, blur: f32::INFINITY, ..Default::default() };
        l.sanitize();
        assert_eq!((l.style.corner, l.style.text, l.style.font.clone()), (14.0, 1.0, Face::Standard));
        assert_eq!((l.picture.file.as_str(), l.picture.dim, l.picture.blur), ("", 0.0, 0.0));
        assert_eq!(Hex::parse("#ff8000"), Some(Hex([255, 128, 0, 255])));
        assert_eq!(Hex::parse("ff800040").map(|h| h.text()), Some("#ff800040".into()));
        assert_eq!((Hex::parse("#é1234"), Hex::parse("#12"), Hex::parse("#gg0000")), (None, None, None));
    }

    /// Themes from before pictures in other places, gradients, glow and textures look as they
    /// did, and wild values of those are put right too.
    #[test]
    fn older_and_wild_looks() {
        let l: Look = serde_json::from_str(r#"{"picture": {"dim": 0.5, "piano_roll": false}}"#).unwrap();
        assert!(l.picture.arrangement && !l.picture.piano_roll && l.picture.more.is_empty() && l.picture.fit == PictureFit::Fill);
        assert!(l.pictures.is_empty() && l.gradients.is_empty() && l.glow.strength == 0.0 && l.texture.kind == TextureKind::None);
        assert_eq!((l.style.windows, l.style.cards, l.style.buttons), (1.0, 1.0, 1.0));
        let mut l = Look::default();
        l.style.windows = 0.0;
        l.pictures.insert("mixer".into(), Picture { file: "../x.png".into(), ..Default::default() });
        l.gradients.insert("nowhere".into(), Gradient::default());
        l.gradients.insert("button".into(), Gradient { amount: f32::NAN, angle: 1e9, ..Default::default() });
        (l.glow.strength, l.glow.size, l.texture.size) = (9.0, f32::INFINITY, 0.0);
        l.picture.more.insert("moon".into());
        l.sanitize();
        assert!(l.pictures.is_empty() && l.picture.more.is_empty() && l.gradients.len() == 1);
        assert_eq!((l.gradients["button"].amount, l.gradients["button"].angle), (0.5, 360.0));
        assert_eq!((l.glow.strength, l.glow.size, l.texture.size, l.style.windows), (1.0, 12.0, 0.5, 0.5));
    }

    /// The shades of the "Karvus" theme come out as they were drawn, and light themes flip them.
    #[test]
    fn shades_follow_the_panels() {
        let r = Res::new(&presets::find("Karvus").unwrap().theme());
        let c = r.get(Tok::BarLine);
        assert!((c.r() as i32 - 52).abs() <= 6 && (c.b() as i32 - 68).abs() <= 12, "{c:?}");
        let l = Res::new(&presets::find("Light").unwrap().theme());
        assert!(l.light && l.get(Tok::BarLine).g() < l.p.bg[1]);
    }
}
