//! Video effects. Each type has a parameter table; the UI and defaults come from it.
//!
//! Effects run in list order. Motion effects (Transform, Pulse, Spin, Shake, Mirror,
//! Pixelate) change where the cell samples its video, colour effects change the pixels,
//! and Chroma key, Opacity and Note fade change the cell's transparency.

use crate::dsp::effects::{choice, int, lin, ParamDesc};
use super::motion::Key;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoFxType {
    Transform,
    Pulse,
    Hit,
    Spin,
    Shake,
    Mirror,
    Pixelate,
    Color,
    Tint,
    Invert,
    Posterize,
    Scanlines,
    Tv,
    ChromaKey,
    Opacity,
    NoteFade,
    Grade,
    Swirl,
    Wave,
    Outline,
    Shadow,
    Echo,
    Blend,
    Blur,
    Glow,
    Sharpen,
    RgbSplit,
    Vignette,
    Grain,
    Kaleidoscope,
    Lut,
    Mask,
    Bulge,
    Ripple,
    Polar,
    Tile,
    Glitch,
    ZoomBlur,
    MotionBlur,
    Edges,
    Halftone,
    GradientMap,
    Pattern,
    Rhythm,
    Flip,
    /// One of the library (`fxlib`).
    Lib(super::fxlib::LibId),
}

/// The Rhythm effect's looks: each steps along on every note (or pitch change / repeat).
pub const RHYTHM: &[&str] = &[
    "Flip left / right",
    "Flip up / down",
    "Flip around (anticlockwise)",
    "Flip around (clockwise)",
    "Turn 90° anticlockwise",
    "Turn 90° clockwise",
    "Turn 180°",
    "Mirror left / right",
    "Mirror up / down",
    "Mirror around",
    "Negative",
    "Invert brightness",
    "Invert hue",
    "Hue steps",
    "Colour / grey",
    "Ping-pong (backwards)",
    "Whirl (flip + backwards)",
    "Stretch up",
    "Stretch up and back",
    "Squash down",
    "Squash down and back",
    "Bounce",
    "Puyo (squash and stretch)",
    "Pendulum",
    "Blur out",
    "Zoom blur out",
    "Zoom out and in",
];

impl VideoFxType {
    /// Karvus's own and the library's.
    pub fn every() -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().chain(super::fxlib::all().map(Self::Lib))
    }

    /// The menu it is under.
    pub fn category(self) -> &'static str {
        use VideoFxType::*;
        match self {
            Pulse | Hit | Spin | Shake | NoteFade | Rhythm | Swirl | Wave => "With the notes",
            Transform | Mirror | Flip | Tile | Kaleidoscope | Bulge | Ripple | Polar => "Move and bend",
            Color | Tint | Invert | Posterize | Grade | Lut | GradientMap => "Colour",
            Blur | Glow | Sharpen | ZoomBlur | MotionBlur => "Blur and glow",
            ChromaKey | Mask | Opacity | Blend | Outline | Shadow | Echo => "Keys and edges",
            Pixelate | Scanlines | Tv | RgbSplit | Vignette | Grain | Glitch | Edges | Halftone | Pattern => "Looks",
            Lib(l) => l.category(),
        }
    }

    pub const ALL: [VideoFxType; 45] = [
        Self::Transform,
        Self::Pulse,
        Self::Hit,
        Self::Spin,
        Self::Shake,
        Self::Mirror,
        Self::Pixelate,
        Self::Color,
        Self::Tint,
        Self::Invert,
        Self::Posterize,
        Self::Scanlines,
        Self::Tv,
        Self::ChromaKey,
        Self::Opacity,
        Self::NoteFade,
        Self::Grade,
        Self::Swirl,
        Self::Wave,
        Self::Outline,
        Self::Shadow,
        Self::Echo,
        Self::Blend,
        Self::Blur,
        Self::Glow,
        Self::Sharpen,
        Self::RgbSplit,
        Self::Vignette,
        Self::Grain,
        Self::Kaleidoscope,
        Self::Lut,
        Self::Mask,
        Self::Bulge,
        Self::Ripple,
        Self::Polar,
        Self::Tile,
        Self::Glitch,
        Self::ZoomBlur,
        Self::MotionBlur,
        Self::Edges,
        Self::Halftone,
        Self::GradientMap,
        Self::Pattern,
        Self::Rhythm,
        Self::Flip,
    ];

    pub fn name(self) -> &'static str {
        use VideoFxType::*;
        match self {
            Transform => "Zoom / pan / rotate",
            Pulse => "Note pulse",
            Hit => "Hit zoom",
            Spin => "Spin per note",
            Shake => "Shake",
            Mirror => "Mirror",
            Pixelate => "Pixelate",
            Color => "Colour",
            Tint => "Tint",
            Invert => "Invert",
            Posterize => "Posterize",
            Scanlines => "Scanlines",
            Tv => "Old TV / VHS",
            ChromaKey => "Chroma key",
            Opacity => "Opacity",
            NoteFade => "Note fade",
            Grade => "Colour grade",
            Swirl => "Vibrato swirl",
            Wave => "Scratch wave",
            Outline => "Outline",
            Shadow => "Drop shadow",
            Echo => "Echo",
            Blend => "Blend mode",
            Blur => "Blur",
            Glow => "Glow",
            Sharpen => "Sharpen",
            RgbSplit => "RGB split",
            Vignette => "Vignette",
            Grain => "Film grain",
            Kaleidoscope => "Kaleidoscope",
            Lut => "LUT (.cube)",
            Mask => "Mask",
            Bulge => "Bulge / pinch",
            Ripple => "Ripple",
            Polar => "Polar",
            Tile => "Tile",
            Glitch => "Glitch",
            ZoomBlur => "Zoom blur",
            MotionBlur => "Motion blur",
            Edges => "Edges / toon",
            Halftone => "Halftone",
            GradientMap => "Gradient map",
            Pattern => "Pattern",
            Rhythm => "Rhythm (per note)",
            Flip => "Flip",
            Lib(l) => l.name(),
        }
    }

    pub fn help(self) -> &'static str {
        use VideoFxType::*;
        match self {
            Transform => "Zoom, move and rotate the video inside its cell",
            Pulse => "Zoom in on every note, then settle back",
            Hit => "A zoom curve on every note: punch, punch and drift in, or swell to the middle of the note",
            Spin => "Turn the video a step further on every note",
            Shake => "Shake the video on every note, dying away",
            Flip => "Turn the picture around, left to right or upside down",
            Mirror => "Reflect one half of the video onto the other",
            Pixelate => "Big square pixels",
            Color => "Brightness, contrast, saturation and hue",
            Tint => "Colour the video with one hue",
            Invert => "Negative image",
            Posterize => "Fewer colour levels, with a dot pattern in between (Dither) like an old 16-colour screen",
            Scanlines => "Dark horizontal lines, like an old screen",
            Tv => "Wobbling lines, colour bleed, noise, a dark border and a rolling picture, like a worn tape on an old set",
            ChromaKey => "Make one colour (green screen) transparent",
            Opacity => "See-through cell",
            NoteFade => "Fade every note's video in and out",
            Grade => "Exposure, contrast, white balance, saturation and vibrance, then lift / gamma / gain",
            Swirl => "Twists the middle of the picture back and forth: with the sampler's vibrato, or its own wobble",
            Wave => "Ripples and smears the picture sideways while a scratch moves it (backwards flips the ripple), or all the time",
            Outline => "A line around the picture's shape: around a chroma-keyed cut-out, or the cell's edge",
            Shadow => "A soft shadow behind the picture's shape",
            Echo => "Older copies of the cell fade out behind it, like a delay for the picture",
            Blend => "How the cell mixes with what is under it: add light, screen, multiply, subtract, keep the lighter or the darker",
            Blur => "Soften the picture",
            Glow => "Bright parts bloom into a soft haze",
            Sharpen => "Crisper edges",
            RgbSplit => "Red and blue drift apart from green, like a misaligned lens",
            Vignette => "Darken towards the cell's edges",
            Grain => "Moving film grain",
            Kaleidoscope => "Fold the picture into mirrored slices around its middle",
            Lut => "A colour look from a .cube file (film emulations, camera log to video…)",
            Mask => "Show only a rectangle, ellipse or diamond of the cell (or everything but it), with a soft edge",
            Bulge => "Swell the picture out from a point like a fish-eye lens, or pinch it in",
            Ripple => "Rings of waves spreading from a point, like a drop in water",
            Polar => "Wrap the picture around its middle (tiny planet), or unroll a round picture into a strip",
            Tile => "Repeat the picture across the cell, optionally mirroring every other copy",
            Glitch => "Bands of the picture torn sideways with their colours split, changing in jumps",
            ZoomBlur => "Streaks rushing towards (or from) a point",
            MotionBlur => "Smear along a direction, as if moving fast",
            Edges => "Find the outlines: cartoon lines over the colours, lines alone, or glowing neon lines",
            Halftone => "Print-style dots, big where the picture is dark",
            GradientMap => "Recolour from a dark colour to a light one by brightness (duotone)",
            Rhythm => "A look that steps along on every note, as in PVs: flips and turns, mirrors, negative, hue steps, grey, ping-pong, stretches and squashes, puyo, pendulum, blurs that clear",
            Pattern => "Draw a moving pattern (plasma, rings, stripes, checker, tunnel, spiral, gradient) over or instead of the picture: with a colour source it makes backgrounds",
            Lib(l) => l.help(),
        }
    }

    pub fn params(self) -> &'static [ParamDesc] {
        use VideoFxType::*;
        match self {
            Lib(l) => l.descs(),
            Transform => {
                const P: &[ParamDesc] = &[lin("Zoom", 0.1, 4.0, 1.0, "×"), lin("Pan X", -1.0, 1.0, 0.0, ""), lin("Pan Y", -1.0, 1.0, 0.0, ""), lin("Rotate", -180.0, 180.0, 0.0, "°")];
                P
            }
            Pulse => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 0.15, ""), lin("Decay", 10.0, 2000.0, 180.0, "ms")];
                P
            }
            Hit => {
                const P: &[ParamDesc] = &[choice("Curve", &["Punch", "Punch + drift", "Swell"], 0.0), lin("Amount", 0.0, 1.0, 0.35, ""), lin("Time", 10.0, 1000.0, 90.0, "ms")];
                P
            }
            Spin => {
                const P: &[ParamDesc] = &[lin("Step", -180.0, 180.0, 15.0, "°")];
                P
            }
            Shake => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 0.3, 0.04, ""), lin("Decay", 10.0, 2000.0, 250.0, "ms")];
                P
            }
            Flip => {
                const P: &[ParamDesc] = &[choice("Way", &["Left / right", "Up / down", "Both"], 0.0)];
                P
            }
            Mirror => {
                const P: &[ParamDesc] = &[choice("Mode", &["Left onto right", "Right onto left", "Top onto bottom", "Bottom onto top", "Four ways"], 0.0)];
                P
            }
            Pixelate => {
                const P: &[ParamDesc] = &[lin("Size", 1.0, 64.0, 8.0, "px")];
                P
            }
            Color => {
                const P: &[ParamDesc] = &[
                    lin("Brightness", -1.0, 1.0, 0.0, ""),
                    lin("Contrast", 0.0, 3.0, 1.0, "×"),
                    lin("Saturation", 0.0, 3.0, 1.0, "×"),
                    lin("Hue", -180.0, 180.0, 0.0, "°"),
                ];
                P
            }
            Tint => {
                const P: &[ParamDesc] = &[lin("Hue", 0.0, 360.0, 330.0, "°"), lin("Amount", 0.0, 1.0, 0.6, "")];
                P
            }
            Invert => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 1.0, "")];
                P
            }
            Posterize => {
                const P: &[ParamDesc] = &[int("Levels", 2.0, 16.0, 4.0), lin("Dither", 0.0, 1.0, 0.0, ""), lin("Dither size", 1.0, 16.0, 3.0, "px")];
                P
            }
            Scanlines => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 0.4, ""), lin("Spacing", 2.0, 16.0, 3.0, "px")];
                P
            }
            Tv => {
                const P: &[ParamDesc] = &[
                    lin("Noise", 0.0, 1.0, 0.15, ""),
                    lin("Jitter", 0.0, 1.0, 0.2, ""),
                    lin("Bleed", 0.0, 16.0, 3.0, "px"),
                    lin("Vignette", 0.0, 1.0, 0.4, ""),
                    lin("Roll", -2.0, 2.0, 0.0, "/s"),
                ];
                P
            }
            ChromaKey => {
                const P: &[ParamDesc] = &[lin("Key hue", 0.0, 360.0, 120.0, "°"), lin("Tolerance", 0.0, 1.0, 0.25, ""), lin("Softness", 0.0, 1.0, 0.1, ""), lin("Spill", 0.0, 1.0, 0.5, "")];
                P
            }
            Opacity => {
                const P: &[ParamDesc] = &[lin("Opacity", 0.0, 1.0, 1.0, ""), lin("By velocity", 0.0, 1.0, 0.0, "")];
                P
            }
            NoteFade => {
                const P: &[ParamDesc] = &[lin("Fade in", 0.0, 2000.0, 20.0, "ms"), lin("Fade out", 0.0, 2000.0, 120.0, "ms")];
                P
            }
            Grade => {
                const P: &[ParamDesc] = &[
                    lin("Exposure", -4.0, 4.0, 0.0, "st"),
                    lin("Contrast", 0.0, 2.0, 1.0, "×"),
                    lin("Temperature", -1.0, 1.0, 0.0, ""),
                    lin("Tint", -1.0, 1.0, 0.0, ""),
                    lin("Saturation", 0.0, 2.0, 1.0, "×"),
                    lin("Vibrance", -1.0, 1.0, 0.0, ""),
                    lin("Lift", -0.5, 0.5, 0.0, ""),
                    lin("Gamma", 0.2, 3.0, 1.0, ""),
                    lin("Gain", 0.0, 2.0, 1.0, "×"),
                ];
                P
            }
            Swirl => {
                const P: &[ParamDesc] = &[
                    choice("Follow", &["Sampler vibrato", "Own wobble"], 0.0),
                    lin("Amount", 0.0, 1.0, 0.25, ""),
                    lin("Radius", 0.05, 1.5, 0.45, ""),
                    lin("Rate", 0.1, 20.0, 5.0, "Hz"),
                    lin("Centre X", 0.0, 1.0, 0.5, ""),
                    lin("Centre Y", 0.0, 1.0, 0.5, ""),
                ];
                P
            }
            Wave => {
                const P: &[ParamDesc] = &[
                    choice("Follow", &["Sampler scratch", "Always"], 0.0),
                    lin("Amount", 0.0, 0.3, 0.08, ""),
                    lin("Waves", 0.25, 64.0, 8.0, ""),
                    lin("Smear", 0.0, 1.0, 0.3, ""),
                    lin("Speed", 0.0, 8.0, 1.0, "/s"),
                ];
                P
            }
            Outline => {
                const P: &[ParamDesc] = &[
                    lin("Thickness", 0.0, 40.0, 6.0, "px"),
                    lin("Hue", 0.0, 360.0, 0.0, "°"),
                    lin("Saturation", 0.0, 1.0, 0.0, ""),
                    lin("Brightness", 0.0, 1.0, 1.0, ""),
                    lin("Softness", 0.0, 1.0, 0.2, ""),
                    lin("Opacity", 0.0, 1.0, 1.0, ""),
                ];
                P
            }
            Shadow => {
                const P: &[ParamDesc] = &[
                    lin("Distance", 0.0, 80.0, 12.0, "px"),
                    lin("Angle", -180.0, 180.0, 45.0, "°"),
                    lin("Blur", 0.0, 40.0, 8.0, "px"),
                    lin("Opacity", 0.0, 1.0, 0.6, ""),
                    lin("Brightness", 0.0, 1.0, 0.0, ""),
                ];
                P
            }
            Echo => {
                const P: &[ParamDesc] = &[int("Copies", 1.0, 8.0, 3.0), lin("Delay", 0.0625, 4.0, 0.25, "beats"), lin("Fade", 0.05, 1.0, 0.55, "×"), lin("Zoom", 0.5, 1.5, 1.0, "×")];
                P
            }
            Blend => {
                const P: &[ParamDesc] = &[choice("Mode", &BlendMode::LABELS, 1.0)];
                P
            }
            Blur => {
                const P: &[ParamDesc] = &[lin("Radius", 0.0, 40.0, 6.0, "px")];
                P
            }
            Glow => {
                const P: &[ParamDesc] = &[lin("Radius", 2.0, 60.0, 16.0, "px"), lin("Amount", 0.0, 2.0, 0.8, ""), lin("Threshold", 0.0, 0.95, 0.6, "")];
                P
            }
            Sharpen => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 3.0, 1.0, "")];
                P
            }
            RgbSplit => {
                const P: &[ParamDesc] = &[lin("Distance", 0.0, 40.0, 6.0, "px"), lin("Angle", -180.0, 180.0, 0.0, "°")];
                P
            }
            Vignette => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 0.5, ""), lin("Size", 0.2, 1.5, 0.8, ""), lin("Softness", 0.05, 1.0, 0.5, "")];
                P
            }
            Grain => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 0.25, "")];
                P
            }
            Kaleidoscope => {
                const P: &[ParamDesc] = &[int("Slices", 2.0, 16.0, 6.0), lin("Turn", -180.0, 180.0, 0.0, "°")];
                P
            }
            Lut => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 1.0, "")];
                P
            }
            Mask => {
                const P: &[ParamDesc] = &[
                    choice("Shape", &["Rectangle", "Ellipse", "Diamond"], 1.0),
                    lin("Centre X", -1.0, 1.0, 0.0, ""),
                    lin("Centre Y", -1.0, 1.0, 0.0, ""),
                    lin("Width", 0.0, 2.0, 0.7, ""),
                    lin("Height", 0.0, 2.0, 0.7, ""),
                    lin("Feather", 0.0, 1.0, 0.2, ""),
                    choice("Invert", &["Off", "On"], 0.0),
                ];
                P
            }
            Bulge => {
                const P: &[ParamDesc] = &[lin("Amount", -1.0, 1.0, 0.5, ""), lin("Radius", 0.05, 1.5, 0.6, ""), lin("Centre X", 0.0, 1.0, 0.5, ""), lin("Centre Y", 0.0, 1.0, 0.5, "")];
                P
            }
            Ripple => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 0.2, 0.03, ""), lin("Waves", 1.0, 40.0, 10.0, ""), lin("Speed", -8.0, 8.0, 2.0, "/s"), lin("Centre X", 0.0, 1.0, 0.5, ""), lin("Centre Y", 0.0, 1.0, 0.5, "")];
                P
            }
            Polar => {
                const P: &[ParamDesc] = &[choice("Mode", &["Wrap (tiny planet)", "Unwrap"], 0.0), lin("Amount", 0.0, 1.0, 1.0, ""), lin("Turn", -180.0, 180.0, 0.0, "°")];
                P
            }
            Tile => {
                const P: &[ParamDesc] = &[int("Across", 1.0, 16.0, 3.0), int("Down", 1.0, 16.0, 3.0), choice("Mirror", &["Off", "On"], 1.0)];
                P
            }
            Glitch => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 0.4, ""), lin("Band height", 2.0, 120.0, 24.0, "px"), lin("Rate", 1.0, 30.0, 12.0, "/s"), lin("Colour shift", 0.0, 40.0, 8.0, "px")];
                P
            }
            ZoomBlur => {
                const P: &[ParamDesc] = &[lin("Amount", 0.0, 1.0, 0.3, ""), lin("Centre X", 0.0, 1.0, 0.5, ""), lin("Centre Y", 0.0, 1.0, 0.5, "")];
                P
            }
            MotionBlur => {
                const P: &[ParamDesc] = &[lin("Length", 0.0, 120.0, 24.0, "px"), lin("Angle", -180.0, 180.0, 0.0, "°")];
                P
            }
            Edges => {
                const P: &[ParamDesc] = &[
                    choice("Look", &["Toon lines", "Lines only", "Neon"], 0.0),
                    lin("Amount", 0.0, 2.0, 1.0, ""),
                    lin("Thickness", 0.5, 8.0, 1.5, "px"),
                    lin("Hue", 0.0, 360.0, 190.0, "°"),
                    lin("Saturation", 0.0, 1.0, 0.0, ""),
                ];
                P
            }
            Halftone => {
                const P: &[ParamDesc] = &[lin("Dot size", 3.0, 40.0, 8.0, "px"), lin("Angle", -90.0, 90.0, 45.0, "°"), lin("Amount", 0.0, 1.0, 1.0, ""), choice("Ink", &["Black", "Colour"], 0.0)];
                P
            }
            GradientMap => {
                const P: &[ParamDesc] = &[
                    lin("Dark hue", 0.0, 360.0, 260.0, "°"),
                    lin("Dark brightness", 0.0, 1.0, 0.15, ""),
                    lin("Light hue", 0.0, 360.0, 40.0, "°"),
                    lin("Light brightness", 0.0, 1.0, 1.0, ""),
                    lin("Saturation", 0.0, 1.0, 0.8, ""),
                    lin("Amount", 0.0, 1.0, 1.0, ""),
                ];
                P
            }
            Pattern => {
                const P: &[ParamDesc] = &[
                    choice("Pattern", &PATTERNS, 0.0),
                    lin("Scale", 0.1, 8.0, 1.0, "×"),
                    lin("Speed", -4.0, 4.0, 0.5, "/s"),
                    lin("Hue A", 0.0, 360.0, 300.0, "°"),
                    lin("Hue B", 0.0, 360.0, 190.0, "°"),
                    lin("Saturation", 0.0, 1.0, 0.8, ""),
                    lin("Amount", 0.0, 1.0, 1.0, ""),
                    choice("Mix", &["Replace", "Multiply", "Add", "Screen"], 0.0),
                ];
                P
            }
            Rhythm => {
                const P: &[ParamDesc] = &[
                    choice("Look", RHYTHM, 0.0),
                    choice("Step on", &["Every note", "Pitch changes", "Same-pitch repeats"], 0.0),
                    int("Hue steps", 3.0, 8.0, 6.0),
                    lin("Amount", 0.0, 1.0, 0.5, ""),
                    int("Start at step", 0.0, 7.0, 0.0),
                ];
                P
            }
        }
    }

    pub fn defaults(self) -> Vec<f32> {
        self.params().iter().map(|p| p.default).collect()
    }
}

/// The Pattern effect's patterns, in its parameter's order.
pub const PATTERNS: [&str; 7] = ["Plasma", "Rings", "Stripes", "Checker", "Tunnel", "Spiral", "Gradient"];

/// How a cell mixes with what is under it. Each one is exact with the GPU's fixed blending
/// (see `gpu::blend_state`), so both compositors draw the same.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    #[default]
    Normal,
    Add,
    Screen,
    Multiply,
    Subtract,
    Lighten,
    Darken,
}

impl BlendMode {
    pub const ALL: [BlendMode; 7] = [Self::Normal, Self::Add, Self::Screen, Self::Multiply, Self::Subtract, Self::Lighten, Self::Darken];
    pub const LABELS: [&'static str; 7] = ["Normal", "Add", "Screen", "Multiply", "Subtract", "Lighten", "Darken"];
    pub fn from_param(v: f32) -> Self {
        Self::ALL[(v.round().max(0.0) as usize).min(Self::ALL.len() - 1)]
    }
    /// `dst` (0..1) with a cell's premultiplied colour `pc` and coverage `pa` mixed in.
    pub fn apply(self, dst: f32, pc: f32, pa: f32) -> f32 {
        match self {
            Self::Normal => dst * (1.0 - pa) + pc,
            Self::Add => dst + pc,
            Self::Screen => dst + pc * (1.0 - dst),
            Self::Multiply => dst * (1.0 - pa + pc),
            Self::Subtract => dst - pc,
            Self::Lighten => dst.max(pc),
            // the picture faded towards white by its transparency, then the darker one
            Self::Darken => dst.min(pc + 1.0 - pa),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoFx {
    /// Unique within its track (automation finds the effect by it); 0 until it is added.
    #[serde(default)]
    pub id: u64,
    pub kind: VideoFxType,
    pub enabled: bool,
    pub params: Vec<f32>,
    /// A file the effect reads (the LUT's .cube).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<std::path::PathBuf>,
    /// Its other files, by the id of what they are for.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, std::path::PathBuf>,
    /// Parameters over time (by index), in beats from the clip's start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<u16, Vec<Key>>,
    /// Parameters worked out by a formula (by index), on clips of the film.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub formulas: BTreeMap<u16, super::formula::Formula>,
    /// Text and curves of a library effect, by parameter id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub texts: BTreeMap<String, String>,
    /// What is drawn in the picture for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<super::marks::Mark>,
}

impl VideoFx {
    pub fn new(kind: VideoFxType) -> Self {
        Self { id: 0, kind, enabled: true, params: kind.defaults(), file: None, files: BTreeMap::new(), keys: BTreeMap::new(), formulas: BTreeMap::new(), texts: BTreeMap::new(), marks: Vec::new() }
    }
    /// Set parameters by name: numbers, booleans for switches, or a choice's label.
    pub fn set_named(&mut self, ps: &serde_json::Map<String, serde_json::Value>) -> anyhow::Result<()> {
        use crate::dsp::effects::PK;
        use anyhow::anyhow;
        use serde_json::Value;
        let kind = self.kind;
        for (name, val) in ps {
            if let Some(t) = self.text_param(name) {
                let v = val.as_str().ok_or_else(|| anyhow!("{name} is text"))?;
                if v.len() > 20_000 {
                    return Err(anyhow!("{name} is too long"));
                }
                self.texts.insert(t.into(), v.into());
                continue;
            }
            let i = kind.params().iter().position(|p| p.name.eq_ignore_ascii_case(name)).ok_or_else(|| anyhow!("{} has no parameter {name}", kind.name()))?;
            let d = &kind.params()[i];
            let x = match (val, d.kind) {
                (Value::String(s), PK::Choice(opts)) => opts.iter().position(|o| o.eq_ignore_ascii_case(s)).ok_or_else(|| anyhow!("{name} is one of {}", opts.join(", ")))? as f32,
                (Value::Bool(b), _) => *b as u8 as f32,
                (v, _) => v.as_f64().ok_or_else(|| anyhow!("{name} needs a number"))? as f32,
            };
            if self.params.len() <= i {
                self.params = (0..=i).map(|k| self.p(k)).collect();
            }
            if self.keys.contains_key(&(i as u16)) {
                return Err(anyhow!("{name} has keyframes: set one with set_fx_key"));
            }
            self.params[i] = self.limit(i, x);
        }
        Ok(())
    }

    /// The file for one of a library effect's parameters: the first one's is `file`.
    pub fn file_for(&self, id: &str) -> Option<&std::path::PathBuf> {
        if self.first_file() == Some(id) { self.file.as_ref() } else { self.files.get(id) }
    }
    pub fn set_file(&mut self, id: &str, f: Option<std::path::PathBuf>) {
        match f {
            f if self.first_file() == Some(id) => self.file = f,
            Some(f) => drop(self.files.insert(id.into(), f)),
            None => drop(self.files.remove(id)),
        }
    }
    fn first_file(&self) -> Option<&'static str> {
        let VideoFxType::Lib(l) = self.kind else { return None };
        l.get()?.params.iter().find(|p| matches!(p.show, super::fxlib::Show::File(_))).map(|p| p.id)
    }
    /// Files by the names of their parameters.
    pub fn set_files(&mut self, v: &BTreeMap<String, std::path::PathBuf>) -> anyhow::Result<()> {
        for (name, f) in v {
            let VideoFxType::Lib(l) = self.kind else { anyhow::bail!("give the effect's file as file") };
            let all: Vec<_> = l.get().into_iter().flat_map(|l| &l.params).filter(|p| matches!(p.show, super::fxlib::Show::File(_))).collect();
            let p = all.iter().find(|p| p.name.eq_ignore_ascii_case(name)).ok_or_else(|| anyhow::anyhow!("{} takes these files: {}", self.kind.name(), all.iter().map(|p| p.name).collect::<Vec<_>>().join(", ")))?;
            self.set_file(p.id, (!f.as_os_str().is_empty()).then(|| f.clone()));
        }
        Ok(())
    }

    /// Parameter `i` within what the effect takes.
    pub fn limit(&self, i: usize, x: f32) -> f32 {
        let (lo, hi) = match self.kind {
            VideoFxType::Lib(l) => l.limits(i),
            _ => None,
        }
        .unwrap_or_else(|| self.kind.params().get(i).map_or((f32::MIN, f32::MAX), |d| (d.min.min(d.max), d.max.max(d.min))));
        if x.is_finite() { x.clamp(lo, hi) } else { lo }
    }

    /// A parameter's place by its name.
    pub fn index(&self, name: &str) -> anyhow::Result<usize> {
        let ds = self.kind.params();
        ds.iter().position(|d| d.name.eq_ignore_ascii_case(name.trim())).ok_or_else(|| anyhow::anyhow!("{} has no parameter {name}: {}", self.kind.name(), ds.iter().map(|d| d.name).collect::<Vec<_>>().join(", ")))
    }

    /// Where parameters of one sort are (none for Karvus's own effects).
    pub fn refs(&self, of: super::fxlib::Show) -> Vec<usize> {
        let VideoFxType::Lib(l) = self.kind else { return vec![] };
        l.get().into_iter().flat_map(|l| &l.params).filter(|p| p.show == of).map(|p| p.at).collect()
    }

    /// Change the song's tracks it listens to; `None` drops them.
    pub fn map_tracks(&mut self, f: &impl Fn(u64) -> Option<u64>) {
        self.formulas.values_mut().for_each(|x| x.map_tracks(f));
        for i in self.refs(super::fxlib::Show::Sound) {
            // (-1 is the whole song, -2 the track with id 1)
            let v = self.p(i).round();
            if v <= -2.0 {
                self.set(i, f((-v) as u64 - 1).map_or(-1.0, |t| -(t as f32 + 1.0)));
            }
        }
    }

    /// Values from a file someone else made.
    pub fn sanitize(&mut self) {
        let n = self.kind.params().len();
        self.keys.retain(|i, v| {
            v.retain(|k| k.at.is_finite() && k.v.is_finite());
            v.sort_by(|a, b| a.at.total_cmp(&b.at));
            (*i as usize) < n && !v.is_empty()
        });
        self.formulas.retain(|i, f| (*i as usize) < n && f.is_sane());
        self.texts.retain(|_, v| v.len() <= 20_000);
        if super::marks::check(self.lib_id(), &mut self.marks).is_err() {
            self.marks.clear();
        }
        for i in 0..self.params.len().min(n) {
            if !self.params[i].is_finite() {
                self.params[i] = self.kind.params()[i].default;
            }
        }
    }

    /// The library's name for it ("": one of Karvus's own).
    pub fn lib_id(&self) -> &'static str {
        match self.kind {
            VideoFxType::Lib(l) => l.get().map_or("", |l| l.spec.id),
            _ => "",
        }
    }

    /// The id of a text parameter by its name.
    fn text_param(&self, name: &str) -> Option<&'static str> {
        use super::fxlib::Show;
        let VideoFxType::Lib(l) = self.kind else { return None };
        l.get()?.params.iter().find(|p| matches!(p.show, Show::Text | Show::Curve) && p.name.eq_ignore_ascii_case(name)).map(|p| p.id)
    }

    /// Set parameter `i` (all of them are there afterwards).
    pub fn set(&mut self, i: usize, v: f32) {
        if self.params.len() <= i {
            self.params = (0..=i).map(|k| self.p(k)).collect();
        }
        self.params[i] = v;
    }

    /// As it is `beat` beats into its clip: the keyframes worked out.
    pub fn at(&self, beat: f64) -> Self {
        let mut f = self.clone();
        for (i, k) in &self.keys {
            if let Some(v) = super::motion::value(k, beat) {
                f.set(*i as usize, self.limit(*i as usize, v));
            }
        }
        f.keys.clear();
        f
    }

    /// Parameter `i`, falling back to the default (older files may have fewer values).
    pub fn p(&self, i: usize) -> f32 {
        self.params.get(i).copied().unwrap_or_else(|| self.kind.params().get(i).map(|d| d.default).unwrap_or(0.0))
    }
}
