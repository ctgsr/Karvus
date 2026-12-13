//! Video effects. Each type has a parameter table; the UI and defaults come from it.
//!
//! Effects run in list order. Motion effects (Transform, Pulse, Spin, Shake, Mirror,
//! Pixelate) change where the cell samples its video, colour effects change the pixels,
//! and Chroma key, Opacity and Note fade change the cell's transparency.

use crate::dsp::effects::{choice, int, lin, ParamDesc};
use serde::{Deserialize, Serialize};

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
}

impl VideoFxType {
    pub const ALL: [VideoFxType; 22] = [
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
            Mirror => "Reflect one half of the video onto the other",
            Pixelate => "Big square pixels",
            Color => "Brightness, contrast, saturation and hue",
            Tint => "Colour the video with one hue",
            Invert => "Negative image",
            Posterize => "Fewer colour levels",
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
        }
    }

    pub fn params(self) -> &'static [ParamDesc] {
        use VideoFxType::*;
        match self {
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
                const P: &[ParamDesc] = &[int("Levels", 2.0, 16.0, 4.0)];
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
                const P: &[ParamDesc] = &[lin("Opacity", 0.0, 1.0, 1.0, "")];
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
        }
    }

    pub fn defaults(self) -> Vec<f32> {
        self.params().iter().map(|p| p.default).collect()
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
}

impl VideoFx {
    pub fn new(kind: VideoFxType) -> Self {
        Self { id: 0, kind, enabled: true, params: kind.defaults() }
    }
    /// Parameter `i`, falling back to the default (older files may have fewer values).
    pub fn p(&self, i: usize) -> f32 {
        self.params.get(i).copied().unwrap_or_else(|| self.kind.params().get(i).map(|d| d.default).unwrap_or(0.0))
    }
}
