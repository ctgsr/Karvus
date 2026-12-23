//! 3D scenes: a film clip that is a world of its own. Screens play the notes of the song's
//! tracks (or any footage), next to solids, turned and extruded shapes, models from files and text,
//! each one or many copies laid out in rows, walls, rings, tunnels or scattered; cameras cut
//! and glide between shots. Everything moves by keyframes, steadily per beat, or with notes.

pub mod carve;
pub mod draw;
pub mod mesh;
pub mod model;
pub mod presets;

use super::film::stream_path;
use super::model::{Ease, Fit};
use super::motion::{self, Key, Onsets};
use super::text::TextSpec;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

pub type V3 = [f32; 3];
/// Copies of everything in one scene at most.
const MAX_COPIES: usize = 20_000;
const MAX_NODES: usize = 2_000;

/// What can move in a scene (of an object, or of a camera).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P3 {
    X,
    Y,
    Z,
    Yaw,
    Pitch,
    Roll,
    Size,
    W,
    H,
    D,
    /// Each copy about itself.
    Spin,
    Tilt,
    /// How far apart the copies are.
    Spread,
    /// The share of the copies there are.
    Show,
    Opacity,
    Glow,
    Edge,
    /// Camera: how far from what it looks at, and its angle of view.
    Dist,
    Fov,
    /// How far behind what it looks at it is sharp, and how blurred it is where it isn't.
    Focus,
    Blur,
    /// Brightness of the colours and pictures.
    Bright,
    /// The colour over time (0 to 1), instead of the plain one.
    Red,
    Green,
    Blue,
}

impl P3 {
    pub const OBJECT: [P3; 18] = [P3::X, P3::Y, P3::Z, P3::Yaw, P3::Pitch, P3::Roll, P3::Size, P3::W, P3::H, P3::D, P3::Spin, P3::Tilt, P3::Spread, P3::Show, P3::Opacity, P3::Bright, P3::Glow, P3::Edge];
    pub const COLOR: [P3; 3] = [P3::Red, P3::Green, P3::Blue];
    /// Of one side: where its picture is, and how it looks.
    pub const SIDE: [P3; 6] = [P3::X, P3::Y, P3::Size, P3::Opacity, P3::Bright, P3::Glow];
    pub const CAMERA: [P3; 10] = [P3::Dist, P3::Yaw, P3::Pitch, P3::X, P3::Y, P3::Z, P3::Roll, P3::Fov, P3::Focus, P3::Blur];
    pub fn label(self) -> &'static str {
        match self {
            P3::X => "X",
            P3::Y => "Y (up)",
            P3::Z => "Z (near)",
            P3::Yaw => "Turn",
            P3::Pitch => "Tip",
            P3::Roll => "Lean",
            P3::Size => "Size",
            P3::W => "Width",
            P3::H => "Height",
            P3::D => "Depth",
            P3::Spin => "Spin each",
            P3::Tilt => "Tip each",
            P3::Spread => "Spread",
            P3::Show => "How many",
            P3::Opacity => "Opacity",
            P3::Glow => "Glow",
            P3::Edge => "Edge light",
            P3::Dist => "Distance",
            P3::Fov => "View angle",
            P3::Focus => "Sharp at",
            P3::Blur => "Blur",
            P3::Bright => "Brightness",
            P3::Red => "Red",
            P3::Green => "Green",
            P3::Blue => "Blue",
        }
    }
    pub fn is_angle(self) -> bool {
        matches!(self, P3::Yaw | P3::Pitch | P3::Roll | P3::Spin | P3::Tilt | P3::Fov)
    }
    pub fn home(self) -> f32 {
        match self {
            P3::Size | P3::W | P3::H | P3::D | P3::Spread | P3::Show | P3::Opacity | P3::Bright | P3::Red | P3::Green | P3::Blue => 1.0,
            P3::Dist => 10.0,
            P3::Fov => 50.0,
            _ => 0.0,
        }
    }
    /// Hits on these are a share of the value.
    fn scales(self) -> bool {
        matches!(self, P3::Size | P3::W | P3::H | P3::D | P3::Spread | P3::Dist | P3::Bright)
    }
    pub fn range(self) -> (f32, f32) {
        match self {
            P3::Size | P3::W | P3::H | P3::D => (0.0, 1000.0),
            P3::Spread => (0.0, 100.0),
            P3::Show | P3::Opacity | P3::Blur | P3::Red | P3::Green | P3::Blue => (0.0, 1.0),
            P3::Glow | P3::Edge | P3::Bright => (0.0, 20.0),
            P3::Dist => (0.01, 1000.0),
            P3::Fov => (5.0, 150.0),
            _ => (-100_000.0, 100_000.0),
        }
    }
}

/// The notes of a track push a value, which settles back.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Push {
    /// None: the notes the screen itself plays (each copy its own).
    #[serde(default)]
    pub track: Option<u64>,
    pub prop: P3,
    pub amount: f32,
    #[serde(default = "push_secs")]
    pub secs: f32,
    #[serde(default)]
    pub alternate: bool,
}

fn push_secs() -> f32 {
    0.25
}

/// Values and how they move. What isn't given has its normal value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Moves {
    pub at: BTreeMap<P3, f32>,
    /// Added every beat.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub per_beat: BTreeMap<P3, f32>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<P3, Vec<Key>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hits: Vec<Push>,
}

impl Moves {
    pub fn of(v: &[(P3, f32)]) -> Self {
        Self { at: v.iter().copied().collect(), ..Default::default() }
    }
    pub fn rate(mut self, p: P3, v: f32) -> Self {
        self.per_beat.insert(p, v);
        self
    }
    /// `p` at `beat`, without the notes.
    pub fn value(&self, p: P3, beat: f64) -> f32 {
        let v = self.keys.get(&p).and_then(|k| motion::value(k, beat)).or(self.at.get(&p).copied()).unwrap_or(p.home());
        let (lo, hi) = p.range();
        (v + self.per_beat.get(&p).copied().unwrap_or(0.0) * beat as f32).clamp(lo, hi)
    }
    /// Make `p` be `v` at `beat`: a keyframe if it has any.
    pub fn set(&mut self, p: P3, beat: f64, v: f32) {
        let (lo, hi) = p.range();
        let v = (v - self.per_beat.get(&p).copied().unwrap_or(0.0) * beat as f32).clamp(lo, hi);
        if self.keys.contains_key(&p) {
            self.key(p, beat, v, None);
        } else {
            self.at.insert(p, v);
        }
    }
    pub fn key(&mut self, p: P3, at: f64, v: f32, ease: Option<Ease>) {
        let k = self.keys.entry(p).or_default();
        let was = k.iter().rev().find(|k| k.at <= at + motion::KEY_EPS).map(|k| k.ease);
        k.retain(|x| (x.at - at).abs() > motion::KEY_EPS);
        let i = k.partition_point(|x| x.at < at);
        k.insert(i, Key { at, v, ease: ease.or(was).unwrap_or_default() });
    }
    pub fn unkey(&mut self, p: P3, at: Option<f64>) {
        let Some(k) = self.keys.get_mut(&p) else { return };
        let first = k.first().map(|k| k.v).unwrap_or(p.home());
        match at {
            Some(at) => k.retain(|x| (x.at - at).abs() > motion::KEY_EPS),
            None => k.clear(),
        }
        if k.is_empty() {
            self.keys.remove(&p);
            self.at.insert(p, first);
        }
    }
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    /// Whether it says anything about `p`.
    pub fn has(&self, p: P3) -> bool {
        self.at.contains_key(&p) || self.keys.contains_key(&p) || self.per_beat.contains_key(&p) || self.hits.iter().any(|h| h.prop == p)
    }
    fn sane(&self) -> bool {
        self.at.values().chain(self.per_beat.values()).all(|v| v.is_finite()) && self.keys.values().flatten().all(|k| k.at.is_finite() && k.v.is_finite()) && self.keys.values().all(|k| !k.is_empty() && k.windows(2).all(|w| w[0].at <= w[1].at)) && self.hits.iter().all(|h| h.amount.is_finite() && h.secs.is_finite() && h.secs > 0.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum What {
    /// Screens that play the notes of tracks of the song: the first copy the first track, and
    /// so on round.
    Screens {
        tracks: Vec<u64>,
        /// Only this voice of the chords (0: all).
        #[serde(default)]
        voice: u32,
        /// How bright a screen is between its notes.
        #[serde(default = "dim")]
        dim: f32,
    },
    /// A video (from the scene's start, or `from` seconds) or a picture.
    Picture {
        path: PathBuf,
        #[serde(default)]
        from: f64,
    },
    Text(TextSpec),
    Cube,
    Ball {
        #[serde(default = "sides")]
        sides: u32,
    },
    /// Standing on its place, 1 high; `top`: the upper width (0: a cone).
    Cylinder {
        #[serde(default = "one")]
        top: f32,
        #[serde(default = "sides")]
        sides: u32,
    },
    Ring { thick: f32 },
    /// A shape turned on a wheel: `[radius, height]` from the bottom up.
    Lathe {
        points: Vec<[f32; 2]>,
        #[serde(default = "sides")]
        sides: u32,
        #[serde(default)]
        smooth: bool,
    },
    /// An outline `[x, y]`, 1 deep.
    Extrude { points: Vec<[f32; 2]> },
    /// A shape of your own: points, and faces that go round them counter-clockwise.
    Mesh {
        points: Vec<V3>,
        faces: Vec<Vec<u32>>,
        /// Rounded shading.
        #[serde(default)]
        smooth: bool,
        /// Only its right half is given (x above 0): the left one is its mirror image.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mirror: bool,
    },
    /// Lights what is around it, in the object's colour: Glow is its strength (1: normal), Size
    /// how far it reaches.
    Light,
    /// A .obj, .gltf or .glb file, 1 unit big.
    Model { path: PathBuf },
    /// Only holds the objects whose parent it is.
    Group,
}

fn one() -> f32 {
    1.0
}
fn dim() -> f32 {
    0.4
}
fn sides() -> u32 {
    24
}

impl What {
    pub fn label(&self) -> &'static str {
        match self {
            What::Screens { .. } => "Screens",
            What::Picture { .. } => "Picture",
            What::Text(_) => "Text",
            What::Cube => "Cube",
            What::Ball { .. } => "Ball",
            What::Cylinder { .. } => "Cylinder",
            What::Ring { .. } => "Ring",
            What::Lathe { .. } => "Turned shape",
            What::Extrude { .. } => "Cut-out shape",
            What::Mesh { .. } => "Own shape",
            What::Light => "Light",
            What::Model { .. } => "Model",
            What::Group => "Group",
        }
    }
    /// The path its picture is read from.
    pub fn source(&self) -> Option<PathBuf> {
        match self {
            What::Picture { path, .. } => Some(stream_path(path)),
            What::Text(t) => Some(super::text::text_source(t)),
            _ => None,
        }
    }
    pub fn is_screen(&self) -> bool {
        matches!(self, What::Screens { .. } | What::Picture { .. })
    }
    /// A shape with a surface of its own, which can be shiny or have a picture on it.
    pub fn is_solid(&self) -> bool {
        !self.is_screen() && !matches!(self, What::Text(_) | What::Light | What::Group)
    }
}

/// One side of an object by itself: another picture than the rest, none, or left out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Side {
    /// Its name (`What::sides`), or the number of a face of an own shape.
    #[serde(deserialize_with = "side_name")]
    pub side: String,
    /// What it shows: `screens`, `picture` or `text`, as in `what` (none: its plain colour).
    pub skin: Option<What>,
    /// Its colour (none: the object's).
    pub color: Option<[u8; 3]>,
    /// Left out: the shape is open there.
    pub hide: bool,
    pub fit: Fit,
    /// The picture turned by quarters (degrees), and mirrored.
    pub turn: i32,
    pub flip: bool,
    /// The picture shines by itself, as a screen does (else the light falls on it).
    pub lit: bool,
    /// The picture shows from inside the shape too, the wrong way round.
    pub through: bool,
    /// Where the picture is on the side (`x`, `y`: shares of the side; `size`: its zoom), how
    /// open the side is (`opacity`: 0 is open), its `bright`, `glow` and colour, over time.
    #[serde(rename = "move", skip_serializing_if = "Moves::is_empty")]
    pub place: Moves,
}

impl Default for Side {
    fn default() -> Self {
        Self { side: String::new(), skin: None, color: None, hide: false, fit: Fit::Cover, turn: 0, flip: false, lit: true, through: false, place: Moves::default() }
    }
}

fn side_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        Face(u32),
        Name(String),
    }
    Ok(match N::deserialize(d)? {
        N::Face(n) => n.to_string(),
        N::Name(s) => s,
    })
}

/// How many sides of one object can be different.
const MAX_SIDES: usize = 64;

impl What {
    /// Its sides by name (an own shape has numbered faces instead).
    pub fn sides(&self) -> &'static [&'static str] {
        match self {
            What::Cube => &["right", "left", "top", "bottom", "front", "back"],
            What::Screens { .. } | What::Picture { .. } => &["rim", "front", "back"],
            What::Cylinder { .. } => &["around", "top", "bottom"],
            What::Extrude { .. } => &["around", "front", "back"],
            What::Ball { .. } => &["front", "back"],
            What::Ring { .. } => &["outside", "front", "inside", "back"],
            _ => &[],
        }
    }
    /// All of them: faces and bands of the outline by number, a model's by its materials.
    pub fn side_names(&self) -> Vec<String> {
        match self {
            What::Mesh { faces, .. } => (0..faces.len()).map(|i| i.to_string()).collect(),
            What::Lathe { points, .. } => (0..points.len().saturating_sub(1)).map(|i| i.to_string()).collect(),
            What::Model { path } => model::load(path).map(|m| m.mats.iter().map(|m| m.name.clone()).collect()).unwrap_or_default(),
            w => w.sides().iter().map(|s| s.to_string()).collect(),
        }
    }
    pub fn has_sides(&self) -> bool {
        !self.sides().is_empty() || matches!(self, What::Mesh { .. } | What::Lathe { .. } | What::Model { .. })
    }
    /// The number of a side.
    pub fn side(&self, name: &str) -> Option<usize> {
        match self {
            What::Mesh { faces, .. } => name.trim().parse().ok().filter(|i| *i < faces.len()),
            What::Lathe { points, .. } => name.trim().parse().ok().filter(|i| i + 1 < points.len()),
            What::Model { path } => model::load(path).ok()?.mats.iter().position(|m| m.name.eq_ignore_ascii_case(name.trim())),
            w => w.sides().iter().position(|s| s.eq_ignore_ascii_case(name.trim())),
        }
    }
    /// The colour `m` gives `base` at a moment.
    pub fn tint(m: &Moves, base: [u8; 3], now: &Now, late: f64, own: Option<u64>) -> [f32; 3] {
        let k = if m.has(P3::Bright) { now.at(m, P3::Bright, late, own) } else { 1.0 };
        [0, 1, 2].map(|i| if m.has(P3::COLOR[i]) { now.at(m, P3::COLOR[i], late, own) } else { base[i] as f32 / 255.0 } * k)
    }
    /// The track copy `i` plays.
    pub fn track(&self, i: u32) -> Option<u64> {
        if let What::Screens { tracks, .. } = self { tracks.get(i as usize % tracks.len().max(1)).copied() } else { None }
    }
}

/// How the copies are laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// One after another, `gap` apart.
    #[default]
    Row,
    /// `cols` wide, from the top left.
    Grid,
    /// Like Grid, bent round the viewer at `radius`.
    Wall,
    /// Round the upright axis, facing out (each `gap` y higher: a spiral).
    Ring,
    /// Rings of `cols` round the way ahead, `gap` z apart, facing in.
    Tunnel,
    /// Anywhere in a box of `gap`, at least `radius` from the middle line (x), turned and
    /// sized by chance.
    Scatter,
}

impl Layout {
    pub const ALL: [Layout; 6] = [Layout::Row, Layout::Grid, Layout::Wall, Layout::Ring, Layout::Tunnel, Layout::Scatter];
    pub fn label(self) -> &'static str {
        match self {
            Layout::Row => "Row",
            Layout::Grid => "Grid",
            Layout::Wall => "Curved wall",
            Layout::Ring => "Ring",
            Layout::Tunnel => "Tunnel",
            Layout::Scatter => "Scattered",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Copies {
    pub n: u32,
    pub layout: Layout,
    pub cols: u32,
    pub gap: V3,
    pub radius: f32,
    pub seed: u32,
    /// Each copy moves this many beats after the one before.
    pub late: f64,
}

impl Default for Copies {
    fn default() -> Self {
        Self { n: 1, layout: Layout::Row, cols: 4, gap: [2.0, 1.2, 2.0], radius: 6.0, seed: 1, late: 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Node {
    /// Given by the editor.
    pub id: u64,
    pub name: String,
    pub visible: bool,
    /// While any object is solo, only the solo ones (and what belongs to them, and the lights) show.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub solo: bool,
    /// Can't be selected in the editor, nor can what belongs to it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// The object it belongs to (it moves, and is copied, with it).
    pub parent: Option<u64>,
    pub what: What,
    pub color: [u8; 3],
    /// A picture on a solid's surface: `screens`, `picture` or `text`, as in `what`.
    pub skin: Option<What>,
    /// The sides that are different from the rest.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sides: Vec<Side>,
    /// How glossy a solid is (0 to 1).
    pub shine: f32,
    /// The frame of a screen: its colour, and width as a share of the height.
    pub edge: [u8; 3],
    pub edge_width: f32,
    /// Each track's frame has its hue turned this much (degrees) from the one before.
    pub edge_hue: f32,
    pub copies: Copies,
    #[serde(rename = "move")]
    pub place: Moves,
}

impl Default for Node {
    fn default() -> Self {
        Self { id: 0, name: String::new(), visible: true, solo: false, locked: false, parent: None, what: What::Group, color: [255; 3], skin: None, sides: Vec::new(), shine: 0.0, edge: [90, 160, 220], edge_width: 0.02, edge_hue: 0.0, copies: Default::default(), place: Default::default() }
    }
}

impl Node {
    /// Where its picture comes from: itself, or what is on it.
    pub fn shows(&self) -> &What {
        self.skin.as_ref().filter(|_| self.what.is_solid()).unwrap_or(&self.what)
    }
    /// All it shows: itself (0), and each of its different sides (from 1).
    pub fn looks(&self) -> impl Iterator<Item = (usize, &What)> {
        std::iter::once((0, self.shows())).chain(self.sides.iter().enumerate().filter(|s| !s.1.hide).filter_map(|(i, s)| Some((i + 1, s.skin.as_ref()?))))
    }
    pub fn new(name: &str, what: What, place: Moves) -> Self {
        Self { name: name.into(), what, place, ..Default::default() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct World {
    /// Off: what is under the clip shows.
    pub sky: bool,
    pub top: [u8; 3],
    pub bottom: [u8; 3],
    pub stars: f32,
    /// A glow in the sky, where the light comes from.
    pub sun: f32,
    pub sun_color: [u8; 3],
    pub light_yaw: f32,
    pub light_pitch: f32,
    pub ambient: f32,
    pub fog: f32,
    pub floor: bool,
    pub floor_y: f32,
    pub floor_color: [u8; 3],
    /// The floor itself isn't there, only the shadows on it (on footage, say).
    pub floor_clear: bool,
    /// How much of the scene the floor mirrors.
    pub mirror: f32,
    /// Size of the floor's squares (0: none).
    pub grid: f32,
    pub grid_color: [u8; 3],
    /// How dark the shadows of the light from the sky are (0: none).
    pub shadows: f32,
    /// How much screens light what is around them.
    pub screen_light: f32,
    /// How long the camera's shutter is open, as a share of a frame: what moves is smeared.
    pub motion_blur: f32,
}

impl Default for World {
    fn default() -> Self {
        Self { sky: true, top: [6, 14, 24], bottom: [10, 40, 62], stars: 0.6, sun: 0.0, sun_color: [255, 150, 80], light_yaw: 30.0, light_pitch: 40.0, ambient: 0.35, fog: 0.02, floor: true, floor_y: 0.0, floor_color: [6, 16, 26], floor_clear: false, mirror: 0.35, grid: 2.0, grid_color: [20, 90, 130], shadows: 0.0, screen_light: 0.0, motion_blur: 0.0 }
    }
}

/// The world as it is at `at` (beats into the scene): it changes over to the next one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldKey {
    pub at: f64,
    #[serde(default)]
    pub ease: Ease,
    pub world: World,
}

impl World {
    /// What its numbers are called, in the order of `numbers`.
    pub const NUMBERS: [&str; 12] = ["Stars", "Glow in the sky", "Light from (round)", "Light from (up)", "Light in the shade", "Fog", "Floor height", "Mirror", "Squares", "Shadows", "Light of screens", "Motion blur"];
    pub fn numbers(&mut self) -> [&mut f32; 12] {
        [&mut self.stars, &mut self.sun, &mut self.light_yaw, &mut self.light_pitch, &mut self.ambient, &mut self.fog, &mut self.floor_y, &mut self.mirror, &mut self.grid, &mut self.shadows, &mut self.screen_light, &mut self.motion_blur]
    }
    fn colors(&mut self) -> [&mut [u8; 3]; 5] {
        [&mut self.top, &mut self.bottom, &mut self.sun_color, &mut self.floor_color, &mut self.grid_color]
    }
    /// Part of the way to `b` (what is only on or off changes at the end).
    pub fn mix(mut self, mut b: World, k: f32) -> World {
        for (a, b) in self.numbers().into_iter().zip(b.numbers()) {
            *a += (*b - *a) * k;
        }
        for (a, b) in self.colors().into_iter().zip(b.colors()) {
            *a = [0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * k).round() as u8);
        }
        self
    }
    fn sane(mut self) -> bool {
        self.numbers().iter().all(|v| v.is_finite())
    }
}

/// A camera, from `at` (beats into the scene) on. Its moves count from there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shot {
    pub at: f64,
    /// Beats it takes to get here from the shot before (0: a cut).
    pub glide: f64,
    #[serde(rename = "move")]
    pub place: Moves,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Space {
    pub world: World,
    /// The world over time, instead of `world` (empty: it stays the same).
    pub worlds: Vec<WorldKey>,
    pub nodes: Vec<Node>,
    pub shots: Vec<Shot>,
    /// The shots start over every so many beats (0: never).
    pub repeat: f64,
    /// Beats of the scene before the clip starts (a cut keeps both halves in step).
    pub from: f64,
}

impl Space {
    /// The world at a beat of the scene.
    pub fn world_at(&self, beat: f64) -> World {
        let n = self.worlds.partition_point(|k| k.at <= beat);
        match (n.checked_sub(1).and_then(|i| self.worlds.get(i)), self.worlds.get(n)) {
            (Some(a), Some(b)) => a.world.mix(b.world, a.ease.apply((beat - a.at) / (b.at - a.at).max(1e-9), false) as f32),
            (Some(k), None) | (None, Some(k)) => k.world,
            _ => self.world,
        }
    }

    pub fn node(&self, id: u64) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Whether everything in it can be drawn; what's wrong else.
    pub fn check(&self) -> Result<()> {
        if self.nodes.len() > MAX_NODES || self.shots.len() > 10_000 {
            bail!("too many objects");
        }
        if !self.world.sane() || self.worlds.iter().any(|k| !k.world.sane() || !k.at.is_finite()) || self.worlds.windows(2).any(|w| w[0].at > w[1].at) || !self.repeat.is_finite() || !self.from.is_finite() {
            bail!("the world has a value that isn't a number, or its changes aren't in order");
        }
        for (i, s) in self.shots.iter().enumerate() {
            if !s.at.is_finite() || !s.glide.is_finite() || !s.place.sane() {
                bail!("shot {i} has a value that isn't right (keyframes go in order, hits need secs above 0)");
            }
        }
        let ids: std::collections::HashSet<u64> = self.nodes.iter().map(|n| n.id).collect();
        if ids.len() < self.nodes.len() {
            bail!("two objects have the same id");
        }
        for n in &self.nodes {
            let c = &n.copies;
            if !n.place.sane() || c.gap.iter().chain([&c.radius, &n.edge_width, &n.edge_hue, &n.shine]).any(|v| !v.is_finite()) || !c.late.is_finite() {
                bail!("{} has a value that isn't right (keyframes go in order, hits need secs above 0)", n.name);
            }
            if c.n as usize > MAX_COPIES {
                bail!("{}: at most {MAX_COPIES} copies", n.name);
            }
            if n.sides.len() > MAX_SIDES {
                bail!("{}: at most {MAX_SIDES} sides can be different", n.name);
            }
            if n.sides.iter().any(|s| !s.place.sane()) {
                bail!("{}: a side has a value that isn't right (keyframes go in order, hits need secs above 0)", n.name);
            }
            for (i, s) in n.sides.iter().enumerate() {
                // (a model's are in its file, which may be somewhere else now)
                if matches!(n.what, What::Model { .. }) {
                    if s.side.trim().is_empty() || n.sides[..i].iter().any(|o| o.side.eq_ignore_ascii_case(&s.side)) {
                        bail!("{}: side \"{}\" is there twice, or has no name", n.name, s.side);
                    }
                    continue;
                }
                let Some(k) = n.what.side(&s.side) else {
                    match &n.what {
                        What::Mesh { faces, .. } => bail!("{}: there is no face {} (they go from 0 to {})", n.name, s.side, faces.len().saturating_sub(1)),
                        What::Lathe { points, .. } => bail!("{}: there is no band {} (they go from 0, the lowest, to {})", n.name, s.side, points.len().saturating_sub(2)),
                        w if w.sides().is_empty() => bail!("{}: this shape has no sides to set by themselves", n.name),
                        w => bail!("{}: no side {}: {}", n.name, s.side, w.sides().join(", ")),
                    }
                };
                if n.sides[..i].iter().any(|o| n.what.side(&o.side) == Some(k)) {
                    bail!("{}: side {} is there twice", n.name, s.side);
                }
            }
            for s in n.skin.iter().chain(n.sides.iter().filter_map(|s| s.skin.as_ref())) {
                if !s.is_screen() && !matches!(s, What::Text(_)) {
                    bail!("{}: a skin is screens, a picture or text", n.name);
                }
            }
            for w in [Some(&n.what), n.skin.as_ref()].into_iter().flatten().chain(n.sides.iter().filter_map(|s| s.skin.as_ref())) {
                match w {
                    What::Mesh { points, faces, .. } if points.len() > 100_000 || faces.len() > 100_000 || points.iter().flatten().any(|v| !v.is_finite()) || faces.iter().any(|f| f.len() < 3 || f.len() > 1000 || f.iter().any(|i| *i as usize >= points.len())) => bail!("{}: faces need 3 or more of the shape's points (numbered from 0)", n.name),
                    What::Mesh { faces, .. } if faces.iter().map(|f| f.len()).sum::<usize>() > 500_000 => bail!("{}: too many corners", n.name),
                    What::Text(t) if !t.sane() => bail!("{}: outline_w goes from 0 to 1", n.name),
                    What::Lathe { points: p, .. } | What::Extrude { points: p } if p.len() < 2 || p.len() > 1000 || p.iter().flatten().any(|v| !v.is_finite()) => bail!("{}: a shape needs 2 to 1000 points", n.name),
                    What::Screens { dim, .. } if !dim.is_finite() => bail!("{}: not a number", n.name),
                    What::Cylinder { top, .. } if !top.is_finite() => bail!("{}: not a number", n.name),
                    What::Ring { thick } if !thick.is_finite() => bail!("{}: not a number", n.name),
                    What::Picture { from, .. } if !from.is_finite() => bail!("{}: not a number", n.name),
                    _ => {}
                }
            }
            // up the parents: they exist, and never come back to it
            let (mut at, mut steps) = (n.parent, 0);
            while let Some(p) = at {
                steps += 1;
                let Some(x) = self.node(p) else { bail!("{}: there is no parent {p}", n.name) };
                if p == n.id || steps > 32 {
                    bail!("{} would hold itself", n.name);
                }
                at = x.parent;
            }
        }
        Ok(())
    }

    /// The object or something it belongs to is solo.
    pub fn in_solo(&self, n: &Node) -> bool {
        self.within(n, |n| n.solo)
    }

    /// The object or something it belongs to is locked.
    pub fn in_lock(&self, n: &Node) -> bool {
        self.within(n, |n| n.locked)
    }

    fn within(&self, n: &Node, is: impl Fn(&Node) -> bool) -> bool {
        let mut at = Some(n);
        for _ in 0..33 {
            match at {
                Some(x) if is(x) => return true,
                Some(x) => at = x.parent.and_then(|p| self.node(p)),
                None => return false,
            }
        }
        false
    }

    /// Change the song's tracks it names; `None` drops them.
    pub fn map_tracks(&mut self, f: &dyn Fn(u64) -> Option<u64>) {
        // screens that lose all of their tracks go; those that never had any stay
        let lost = |w: &mut What| match w {
            What::Screens { tracks, .. } if !tracks.is_empty() => {
                *tracks = tracks.iter().filter_map(|t| f(*t)).collect();
                tracks.is_empty()
            }
            _ => false,
        };
        let mut gone = Vec::new();
        for n in self.nodes.iter_mut() {
            if lost(&mut n.what) {
                gone.push(n.id);
            }
            n.skin.take_if(lost);
            n.sides.iter_mut().for_each(|s| drop(s.skin.take_if(lost)));
        }
        for id in gone {
            self.remove(id);
        }
        for m in self.nodes.iter_mut().flat_map(|n| std::iter::once(&mut n.place).chain(n.sides.iter_mut().map(|s| &mut s.place))).chain(self.shots.iter_mut().map(|s| &mut s.place)) {
            m.hits.retain_mut(|h| match h.track {
                Some(t) => {
                    h.track = f(t);
                    h.track.is_some()
                }
                None => true,
            });
        }
    }

    /// Tracks whose notes it needs.
    pub fn tracks(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.nodes.iter().flat_map(|n| n.looks()).flat_map(|(_, w)| if let What::Screens { tracks, .. } = w { tracks.clone() } else { vec![] }).collect();
        v.extend(self.nodes.iter().flat_map(|n| std::iter::once(&n.place).chain(n.sides.iter().map(|s| &s.place))).chain(self.shots.iter().map(|s| &s.place)).flat_map(|m| m.hits.iter().filter_map(|h| h.track)));
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Take an object away; what it held goes to what held it.
    pub fn remove(&mut self, id: u64) {
        let up = self.node(id).and_then(|n| n.parent);
        self.nodes.retain(|n| n.id != id);
        for n in self.nodes.iter_mut().filter(|n| n.parent == Some(id)) {
            n.parent = up;
        }
    }

    /// Give everything ids of its own (parents follow).
    pub fn renumber(&mut self, new_id: &mut dyn FnMut() -> u64) {
        let ids: HashMap<u64, u64> = self.nodes.iter().map(|n| (n.id, new_id())).collect();
        for n in self.nodes.iter_mut() {
            n.id = ids[&n.id];
            n.parent = n.parent.map(|p| ids.get(&p).copied().unwrap_or(p));
        }
    }

    /// The files (and texts) it shows.
    pub fn sources(&self) -> Vec<PathBuf> {
        self.nodes.iter().flat_map(|n| n.looks()).filter_map(|(_, w)| w.source()).collect()
    }

    /// The shot at a beat of the scene: its index, and the beat it counts from.
    pub fn shot_at(&self, beat: f64) -> Option<(usize, f64)> {
        let b = if self.repeat > 1e-3 { beat.rem_euclid(self.repeat) } else { beat };
        let i = self.shots.iter().rposition(|s| s.at <= b + 1e-9).or((!self.shots.is_empty()).then_some(0))?;
        Some((i, b - self.shots[i].at))
    }
}

/// A scene with the notes it moves to, for the compositor.
#[derive(Clone, Debug)]
pub struct SpaceSnap {
    pub space: Space,
    pub onsets: HashMap<u64, Onsets>,
    /// Beat of the song where the scene starts.
    pub beat: f64,
}

/// A moment of a scene.
#[derive(Clone, Copy)]
pub struct Now<'a> {
    pub t: f64,
    /// Beats into the scene.
    pub beat: f64,
    pub spb: f64,
    pub onsets: &'a HashMap<u64, Onsets>,
}

impl Now<'_> {
    /// `p` of `m`, `late` beats behind; `own`: the track the screen plays.
    pub fn at(&self, m: &Moves, p: P3, late: f64, own: Option<u64>) -> f32 {
        let mut v = m.value(p, self.beat - late);
        let t = self.t - late * self.spb;
        for h in m.hits.iter().filter(|h| h.prop == p) {
            let Some(on) = h.track.or(own).and_then(|t| self.onsets.get(&t)) else { continue };
            let Some(i) = on.partition_point(|o| o.0 <= t + 1e-6).checked_sub(1) else { continue };
            let left = (1.0 - (t - on[i].0).max(0.0) as f32 / h.secs).clamp(0.0, 1.0);
            let by = h.amount * on[i].1 * left * left * if h.alternate && i % 2 == 1 { -1.0 } else { 1.0 };
            v = if p.scales() { v * (1.0 + by) } else { v + by };
        }
        let (lo, hi) = p.range();
        v.clamp(lo, hi)
    }
}

// ---------------------------------------------------------------- places

/// Rows of an affine matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct M34(pub [[f32; 4]; 3]);

impl M34 {
    pub const ID: M34 = M34([[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]);
    pub fn mul(&self, o: &M34) -> M34 {
        let mut m = [[0.0; 4]; 3];
        for (r, row) in m.iter_mut().enumerate() {
            for (c, x) in row.iter_mut().enumerate() {
                *x = (0..3).map(|k| self.0[r][k] * o.0[k][c]).sum::<f32>() + if c == 3 { self.0[r][3] } else { 0.0 };
            }
        }
        M34(m)
    }
    pub fn at(x: f32, y: f32, z: f32) -> M34 {
        M34([[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, y], [0.0, 0.0, 1.0, z]])
    }
    pub fn scale(x: f32, y: f32, z: f32) -> M34 {
        M34([[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, z, 0.0]])
    }
    /// Degrees: turned round y, tipped round x, leant round z.
    pub fn turn(yaw: f32, pitch: f32, roll: f32) -> M34 {
        let (sy, cy) = yaw.to_radians().sin_cos();
        let (sp, cp) = pitch.to_radians().sin_cos();
        let (sr, cr) = roll.to_radians().sin_cos();
        let y = M34([[cy, 0.0, sy, 0.0], [0.0, 1.0, 0.0, 0.0], [-sy, 0.0, cy, 0.0]]);
        let x = M34([[1.0, 0.0, 0.0, 0.0], [0.0, cp, sp, 0.0], [0.0, -sp, cp, 0.0]]);
        let z = M34([[cr, -sr, 0.0, 0.0], [sr, cr, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]);
        y.mul(&x).mul(&z)
    }
    pub fn point(&self, p: V3) -> V3 {
        [0, 1, 2].map(|r| self.0[r][0] * p[0] + self.0[r][1] * p[1] + self.0[r][2] * p[2] + self.0[r][3])
    }
    pub fn inverse(&self) -> Option<M34> {
        let m = &self.0;
        let c = |a: usize, b: usize, x: usize, y: usize| m[a][x] * m[b][y] - m[a][y] * m[b][x];
        let det = m[0][0] * c(1, 2, 1, 2) - m[0][1] * c(1, 2, 0, 2) + m[0][2] * c(1, 2, 0, 1);
        if det.abs() < 1e-12 {
            return None;
        }
        let i = [[c(1, 2, 1, 2), -c(0, 2, 1, 2), c(0, 1, 1, 2)], [-c(1, 2, 0, 2), c(0, 2, 0, 2), -c(0, 1, 0, 2)], [c(1, 2, 0, 1), -c(0, 2, 0, 1), c(0, 1, 0, 1)]].map(|r| r.map(|v| v / det));
        let t = self.pos();
        Some(M34(i.map(|r| [r[0], r[1], r[2], -(r[0] * t[0] + r[1] * t[1] + r[2] * t[2])])))
    }
    pub fn pos(&self) -> V3 {
        [self.0[0][3], self.0[1][3], self.0[2][3]]
    }
}

fn chance(seed: u32, i: u32, k: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9) ^ i.wrapping_mul(0x85EB_CA6B) ^ k.wrapping_mul(0xC2B2_AE35);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x & 0xFF_FFFF) as f32 / 16_777_216.0
}

/// Where copy `i` stands, `spread` times as far out as laid out.
pub fn copy_at(c: &Copies, i: u32, spread: f32) -> M34 {
    let n = c.n.max(1);
    let g = c.gap.map(|v| v * spread);
    let r = c.radius * if matches!(c.layout, Layout::Ring | Layout::Tunnel) { spread } else { 1.0 };
    let cols = c.cols.max(1);
    let (col, row) = (i % cols, i / cols);
    let mid = |i: u32, n: u32| i as f32 - (n as f32 - 1.0) * 0.5;
    // the last row may be short: it is centred too
    let in_row = cols.min(n - row * cols);
    let rows = n.div_ceil(cols);
    match c.layout {
        Layout::Row => {
            let k = mid(i, n);
            if n == 1 { M34::ID } else { M34::at(k * g[0], k * g[1], k * g[2]) }
        }
        Layout::Grid => M34::at(mid(col, in_row) * g[0], -mid(row, rows) * g[1], -(row as f32) * g[2]),
        Layout::Wall => {
            let a = (mid(col, in_row) * g[0] / r.max(0.01)).to_degrees();
            M34::at(0.0, -mid(row, rows) * g[1], r).mul(&M34::turn(-a, 0.0, 0.0)).mul(&M34::at(0.0, 0.0, -r))
        }
        Layout::Ring => M34::turn(i as f32 / n as f32 * 360.0, 0.0, 0.0).mul(&M34::at(0.0, i as f32 * g[1], r)),
        Layout::Tunnel => {
            // walls facing the middle, readable along the way
            let a = col as f32 / cols as f32 * 360.0;
            M34::at(0.0, 0.0, -(row as f32) * g[2]).mul(&M34::turn(0.0, 0.0, a)).mul(&M34::at(0.0, -r, 0.0)).mul(&M34::turn(0.0, 90.0, 0.0)).mul(&M34::turn(0.0, 0.0, 90.0))
        }
        Layout::Scatter => {
            let v = |k| chance(c.seed, i, k) - 0.5;
            let x = v(0) * g[0];
            let x = x + r.copysign(x) * (g[0].abs() > 1e-6) as u8 as f32;
            let s = 0.65 + 0.7 * chance(c.seed, i, 4);
            M34::at(x, v(1) * g[1], v(2) * g[2]).mul(&M34::turn(v(3) * 360.0, 0.0, 0.0)).mul(&M34::scale(s, s, s))
        }
    }
}

/// One thing to draw.
#[derive(Clone, Debug)]
pub struct Item {
    pub node: usize,
    pub m: M34,
    /// The track it plays.
    pub track: Option<u64>,
    /// Which copy it is.
    pub copy: u32,
    pub opacity: f32,
    pub glow: f32,
    pub edge: f32,
}

/// Every copy of every object at a moment.
pub fn items(s: &Space, now: &Now) -> Vec<Item> {
    let mut out = Vec::new();
    let mut left = MAX_COPIES;
    let any = s.nodes.iter().any(|n| n.solo);
    // (one that isn't solo still places what belongs to it)
    let shown: Vec<bool> = s.nodes.iter().map(|n| !any || n.what == What::Light || s.in_solo(n)).collect();
    #[allow(clippy::too_many_arguments)]
    fn under(s: &Space, shown: &[bool], parent: Option<u64>, base: &[(M34, f32)], now: &Now, depth: usize, left: &mut usize, out: &mut Vec<Item>) {
        for (ni, n) in s.nodes.iter().enumerate().filter(|(_, n)| n.parent == parent && n.visible) {
            let v = |p| now.at(&n.place, p, 0.0, None);
            let place = M34::at(v(P3::X), v(P3::Y), v(P3::Z)).mul(&M34::turn(v(P3::Yaw), v(P3::Pitch), v(P3::Roll)));
            let (spread, show) = (v(P3::Spread), v(P3::Show) * n.copies.n.max(1) as f32);
            let mut mine: Vec<(M34, f32)> = Vec::new();
            for i in 0..n.copies.n.max(1) {
                // the last one that shows grows in
                let part = (show - i as f32).clamp(0.0, 1.0);
                if part <= 0.0 {
                    break;
                }
                let track = n.shows().track(i);
                let late = i as f64 * n.copies.late;
                let v = |p| now.at(&n.place, p, late, track);
                let size = v(P3::Size) * part;
                let local = place.mul(&copy_at(&n.copies, i, spread)).mul(&M34::turn(v(P3::Spin), v(P3::Tilt), 0.0)).mul(&M34::scale(size * v(P3::W), size * v(P3::H), size * v(P3::D)));
                let (opacity, glow, edge) = (v(P3::Opacity), v(P3::Glow), v(P3::Edge));
                for (b, o) in base {
                    if *left == 0 {
                        return;
                    }
                    *left -= 1;
                    let m = b.mul(&local);
                    if shown[ni] && n.what != What::Group && opacity * o > 0.003 && size > 1e-4 {
                        out.push(Item { node: ni, m, track, copy: i, opacity: opacity * o, glow, edge });
                    }
                    mine.push((m, opacity * o));
                }
            }
            if depth < 32 && s.nodes.iter().any(|x| x.parent == Some(n.id)) {
                under(s, shown, Some(n.id), &mine, now, depth + 1, left, out);
            }
        }
    }
    under(s, &shown, None, &[(M34::ID, 1.0)], now, 0, &mut left, &mut out);
    out
}

impl Node {
    /// The frame colour of the screen that plays `track`.
    pub fn edge_of(&self, track: Option<u64>) -> [u8; 3] {
        let i = match self.shows() {
            What::Screens { tracks, .. } => tracks.iter().position(|t| Some(*t) == track).unwrap_or(0),
            _ => 0,
        };
        let turn = i as f32 * self.edge_hue;
        if turn == 0.0 {
            return self.edge;
        }
        // round the grey axis
        let (s, c) = turn.to_radians().sin_cos();
        let (k, q) = ((1.0 - c) / 3.0, s / 3f32.sqrt());
        let e = self.edge.map(|v| v as f32);
        [0, 1, 2].map(|i| (e[i] * (c + k) + e[(i + 1) % 3] * (k - q) + e[(i + 2) % 3] * (k + q)).clamp(0.0, 255.0) as u8)
    }
}

/// What the place of an object counts from: its parent's first copy.
pub fn above(s: &Space, now: &Now, id: u64) -> M34 {
    let mut m = M34::ID;
    let mut at = s.node(id).and_then(|n| n.parent);
    for _ in 0..32 {
        let Some(n) = at.and_then(|p| s.node(p)) else { break };
        let v = |p| now.at(&n.place, p, 0.0, None);
        let size = v(P3::Size);
        m = M34::at(v(P3::X), v(P3::Y), v(P3::Z)).mul(&M34::turn(v(P3::Yaw), v(P3::Pitch), v(P3::Roll))).mul(&copy_at(&n.copies, 0, v(P3::Spread))).mul(&M34::turn(v(P3::Spin), v(P3::Tilt), 0.0)).mul(&M34::scale(size * v(P3::W), size * v(P3::H), size * v(P3::D))).mul(&m);
        at = n.parent;
    }
    m
}

/// What the camera sees.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub eye: V3,
    pub right: V3,
    pub up: V3,
    pub back: V3,
    pub fov: f32,
    /// How far away it is sharp, and how large the blur far away gets (0 to 1).
    pub focus: f32,
    pub blur: f32,
}

impl View {
    /// Where a point of the scene is in the picture (0 to 1 across and down), and how far ahead.
    pub fn project(&self, p: V3, aspect: f32) -> Option<([f32; 2], f32)> {
        let d = mesh::sub(p, self.eye);
        let dot = |a: V3| a[0] * d[0] + a[1] * d[1] + a[2] * d[2];
        let ahead = -dot(self.back);
        let f = 1.0 / (self.fov.to_radians() * 0.5).tan();
        (ahead > 0.05).then(|| ([0.5 + dot(self.right) * f / aspect / ahead * 0.5, 0.5 - dot(self.up) * f / ahead * 0.5], ahead))
    }
    /// The way a place in the picture looks (1 long ahead).
    pub fn ray(&self, at: [f32; 2], aspect: f32) -> V3 {
        let k = (self.fov.to_radians() * 0.5).tan();
        let (x, y) = ((at[0] * 2.0 - 1.0) * k * aspect, (1.0 - at[1] * 2.0) * k);
        [0, 1, 2].map(|i| self.right[i] * x + self.up[i] * y - self.back[i])
    }
    fn of(v: &dyn Fn(P3) -> f32) -> Self {
        let at = [v(P3::X), v(P3::Y), v(P3::Z)];
        let m = M34::turn(v(P3::Yaw), v(P3::Pitch), 0.0);
        let col = |m: &M34, c: usize| [m.0[0][c], m.0[1][c], m.0[2][c]];
        let back = col(&m, 2);
        let d = v(P3::Dist);
        let m = m.mul(&M34::turn(0.0, 0.0, v(P3::Roll)));
        View { eye: [0, 1, 2].map(|k| at[k] + back[k] * d), right: col(&m, 0), up: col(&m, 1), back, fov: v(P3::Fov), focus: (d + v(P3::Focus)).max(0.05), blur: v(P3::Blur) }
    }
}

pub fn view(s: &Space, now: &Now) -> View {
    let Some((i, b)) = s.shot_at(now.beat) else {
        return View::of(&|p| match p {
            P3::Y => 1.5,
            P3::Pitch => 8.0,
            _ => p.home(),
        });
    };
    let shot = &s.shots[i];
    let here = |p| Now { beat: b, ..*now }.at(&shot.place, p, 0.0, None);
    let prev = (i > 0 && b < shot.glide).then(|| &s.shots[i - 1]);
    match prev {
        Some(p) => {
            let k = Ease::Auto.apply(b / shot.glide, false) as f32;
            let was = |q| Now { beat: b + shot.at - p.at, ..*now }.at(&p.place, q, 0.0, None);
            View::of(&|q| was(q) + (here(q) - was(q)) * k)
        }
        None => View::of(&here),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_shows_what_belongs_to_it() {
        let n = |id, parent, what| Node { id, parent, ..Node::new("", what, Moves::of(&[(P3::X, 1.0)])) };
        let mut s = Space { nodes: vec![n(1, None, What::Cube), n(2, Some(1), What::Cube), n(3, Some(2), What::Cube), n(4, None, What::Light), n(5, None, What::Cube)], ..Default::default() };
        let on = HashMap::new();
        let ids = |s: &Space| items(s, &Now { t: 0.0, beat: 0.0, spb: 0.5, onsets: &on }).iter().map(|i| (s.nodes[i.node].id, i.m.pos()[0])).collect::<Vec<_>>();
        assert_eq!(ids(&s).len(), 5);
        s.nodes[1].solo = true;
        assert_eq!(ids(&s), [(2, 2.0), (3, 3.0), (4, 1.0)], "where they were, without what holds them");
        s.nodes[1].visible = false;
        assert_eq!(ids(&s), [(4, 1.0)]);
    }

    #[test]
    fn places_and_cameras() {
        // to the picture and back
        let w = View { eye: [1.0, 2.0, 9.0], right: [1.0, 0.0, 0.0], up: [0.0, 1.0, 0.0], back: [0.0, 0.0, 1.0], fov: 60.0, focus: 1.0, blur: 0.0 };
        let (at, ahead) = w.project([2.0, 3.0, 1.0], 1.5).unwrap();
        let r = w.ray(at, 1.5);
        assert!([0, 1, 2].iter().all(|&i| (w.eye[i] + r[i] * ahead - [2.0, 3.0, 1.0][i]).abs() < 1e-3));
        let m = M34::at(1.0, 2.0, 3.0).mul(&M34::turn(30.0, 40.0, 50.0)).mul(&M34::scale(2.0, 3.0, 0.5));
        let p = m.inverse().unwrap().point(m.point([0.3, -0.7, 0.9]));
        assert!([0, 1, 2].iter().all(|&i| (p[i] - [0.3, -0.7, 0.9][i]).abs() < 1e-4));
        // tipping up looks down on things: the camera is above
        let mut s = Space { shots: vec![Shot { place: Moves::of(&[(P3::Dist, 10.0), (P3::Pitch, 90.0)]), ..Default::default() }], ..Default::default() };
        let on = HashMap::new();
        let now = |beat: f64| Now { t: beat * 0.5, beat, spb: 0.5, onsets: &on };
        let v = view(&s, &now(0.0));
        assert!((v.eye[1] - 10.0).abs() < 1e-4 && v.eye[2].abs() < 1e-3, "{v:?}");
        // shots cut, repeat and glide
        s.shots.push(Shot { at: 4.0, glide: 2.0, place: Moves::of(&[(P3::X, 8.0)]) });
        s.repeat = 8.0;
        assert_eq!((s.shot_at(3.9).unwrap().0, s.shot_at(4.0).unwrap().0, s.shot_at(8.5).unwrap()), (0, 1, (0, 0.5)));
        let x = |b: f64| view(&s, &now(b)).eye[0];
        assert!(x(4.0).abs() < 1e-3 && (x(5.0) - 4.0).abs() < 0.1 && (x(6.0) - 8.0).abs() < 1e-3);

        // a group of two, each with a ring of three: six, moving with it
        let mut g = Node { id: 1, copies: Copies { n: 2, gap: [10.0, 0.0, 0.0], ..Default::default() }, ..Default::default() };
        g.place.key(P3::Y, 0.0, 0.0, Some(Ease::Linear));
        g.place.key(P3::Y, 4.0, 8.0, None);
        let r = Node { id: 2, parent: Some(1), what: What::Cube, copies: Copies { n: 3, layout: Layout::Ring, radius: 2.0, gap: [0.0; 3], ..Default::default() }, ..Default::default() };
        s.nodes = vec![g, r];
        s.check().unwrap();
        let it = items(&s, &now(2.0));
        assert_eq!(it.len(), 6);
        assert!(it.iter().all(|i| (i.m.pos()[1] - 4.0).abs() < 1e-4 && (i.m.pos()[0].abs() - 5.0).abs() <= 2.001), "{it:?}");
        s.nodes[0].parent = Some(2);
        assert!(s.check().is_err(), "a loop");
        s.nodes[0].parent = None;
        s.nodes[1].place.at.insert(P3::Show, 0.5);
        assert_eq!(items(&s, &now(0.0)).len(), 4, "half of three, for each of two");
        s.remove(1);
        assert_eq!(s.nodes[0].parent, None);
        // the world changes over from one to the next
        let day = World { top: [100; 3], fog: 0.0, ..Default::default() };
        s.worlds = vec![WorldKey { at: 2.0, ease: Ease::Linear, world: day }, WorldKey { at: 6.0, ease: Ease::Linear, world: World { top: [200; 3], fog: 0.1, ..day } }];
        s.check().unwrap();
        assert_eq!([0.0, 4.0, 9.0].map(|b| s.world_at(b).top[0]), [100, 150, 200]);
        assert!((s.world_at(4.0).fog - 0.05).abs() < 1e-6);
        // copies stay where the layouts say
        let c = Copies { n: 7, layout: Layout::Grid, cols: 3, gap: [2.0, 1.0, 0.0], ..Default::default() };
        assert_eq!((copy_at(&c, 0, 1.0).pos(), copy_at(&c, 6, 1.0).pos()), ([-2.0, 1.0, 0.0], [0.0, -1.0, 0.0]));
        let c = Copies { n: 50, layout: Layout::Scatter, gap: [20.0, 0.0, 20.0], radius: 3.0, ..Default::default() };
        assert!((0..50).all(|i| copy_at(&c, i, 1.0).pos()[0].abs() >= 3.0));
    }

    #[test]
    fn json_is_strict_and_checked() {
        let n: Node = serde_json::from_value(serde_json::json!({ "name": "a", "what": { "screens": { "tracks": [4] } }, "copies": { "n": 6, "layout": "grid" }, "move": { "at": { "x": 2 }, "hits": [{ "prop": "size", "amount": 0.2 }] } })).unwrap();
        assert_eq!((n.place.value(P3::X, 0.0), n.place.value(P3::Size, 0.0)), (2.0, 1.0));
        assert!(serde_json::from_value::<Node>(serde_json::json!({ "what": "cube", "colour": [1, 2, 3] })).is_err());
        let mut s = Space { nodes: vec![n], ..Default::default() };
        s.check().unwrap();
        s.map_tracks(&|_| None);
        assert!(s.nodes.is_empty(), "its only track is gone");
        s.nodes.push(Node { what: What::Extrude { points: vec![[0.0, 0.0]] }, ..Default::default() });
        assert!(s.check().is_err());
    }
}
