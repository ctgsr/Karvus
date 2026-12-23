//! The big effect library: the effects of EffectCraft (MIT / Apache-2.0, ArtCraft Team and the
//! EffectCraft contributors), used as a crate. Each one is a `VideoFxType::Lib`, so sliders,
//! keyframes, automation, presets and MCP treat them like Karvus's own: every value of an effect
//! (each part of a point or a colour too) is a number in `VideoFx::params`, what isn't one is in
//! `VideoFx::texts` and `VideoFx::file`.
//!
//! They work on a clip's whole picture, transparent where there is none, and can look at other
//! tracks, other moments and the song's sound (`EffectHost`, in `compose`).

use super::fx::VideoFx;
use crate::dsp::effects::{ParamDesc, PK};
use effectcraft_effects::{self as ec, Buf, EffectCtx, EffectEnv, EffectHost, EffectSpec, MaskShape, Params};
use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// An effect of the library, by its place in `list()`; saved by its id.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct LibId(u16);

/// What a parameter is, for its control.
#[derive(Clone, Debug, PartialEq)]
pub enum Show {
    /// One number (its `ParamDesc` says how).
    Value,
    /// x and y, in fractions of the picture.
    Point,
    /// Red, green, blue.
    Color,
    /// A video track (by id; 0: none).
    Track,
    /// What is heard: -1 the whole song, -2 on: the song's track with id 1 on. 0: nothing.
    Sound,
    /// A mask of the clip (from 1; 0: none).
    Mask,
    /// Text (in `VideoFx::texts`).
    Text,
    /// A curve: "x,y x,y…" (in `VideoFx::texts`).
    Curve,
    File(Vec<String>),
}

pub struct LibParam {
    pub id: &'static str,
    pub name: &'static str,
    /// The foldable groups it is in.
    pub group: String,
    pub show: Show,
    /// Its first number in `VideoFx::params`, and how many.
    pub at: usize,
    pub n: usize,
    pub text: String,
    kind: Value,
}

pub struct LibFx {
    pub spec: &'static EffectSpec,
    pub category: &'static str,
    pub help: String,
    pub params: Vec<LibParam>,
    descs: Vec<ParamDesc>,
    /// The numbers' hard limits (the descriptions have the slider's).
    limits: Vec<(f32, f32)>,
}

/// Left out: what needs strokes, meshes or an analysis made in an editor of its own, what only
/// changes sound or holds a number, and what needs 3D renders' extra channels.
fn usable(s: &EffectSpec) -> bool {
    !matches!(s.category, "3D Channel" | "Audio" | "Expression Controls" | "Paint")
        && !["puppet", "meshwarp", "reshape", "warpstabilizer", "objectmatte", "rotobrush", "mochashape", "cameratracker", "facemeasurements", "facetrackpoints", "growbounds", "psarbitrarymap", "ociocdl", "ociofile", "ociolook", "ociodisplay", "ociocolorspace", "innerouter", "colorprofileconverter", "upscale", "twirllegacy", "gaussianlegacy", "medianlegacy", "camerashakedeblur", "rollingshutterrepair", "obsolete.lightning", "vr.converter", "vr.spheretoplane"]
            .iter()
            .any(|x| s.id.ends_with(x))
}

fn group_name(path: &str) -> String {
    path.split('/').map(|g| ec::PARAM_GROUPS.iter().find(|x| x.0 == g).map(|x| x.1.to_string()).unwrap_or_else(|| {
        let mut s = String::new();
        for (i, c) in g.chars().enumerate() {
            match i {
                0 => s.extend(c.to_uppercase()),
                _ if c.is_uppercase() => s.extend([' ', c.to_ascii_lowercase()]),
                _ => s.push(c),
            }
        }
        s
    })).collect::<Vec<_>>().join(" / ")
}

fn keep(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn make(spec: &'static EffectSpec) -> LibFx {
    let mut f = LibFx { spec, category: spec.category, help: format!("{}: works on the clip's whole picture", spec.category), params: Vec::new(), descs: Vec::new(), limits: Vec::new() };
    let add = |f: &mut LibFx, name: String, d: (f64, f64), hard: (f64, f64), default: f64, kind: PK| {
        // (names tell them apart in presets, automation and MCP)
        let taken = |n: &str, f: &LibFx| f.descs.iter().any(|x| x.name.eq_ignore_ascii_case(n));
        let mut n = name.clone();
        let mut i = 2;
        while taken(&n, f) {
            n = format!("{name} {i}");
            i += 1;
        }
        let (lo, hi) = (d.0.min(default), d.1.max(default));
        f.descs.push(ParamDesc { name: keep(n), min: lo as f32, max: if hi > lo { hi } else { lo + 1.0 } as f32, default: default as f32, kind });
        f.limits.push((hard.0.min(lo).max(-1e6) as f32, hard.1.max(hi).min(1e6) as f32));
    };
    for p in &spec.params {
        let (path, _) = p.id.rsplit_once('/').unwrap_or(("", p.id));
        let curve = matches!(&p.default, Value::Str(s) if s == "0,0 1,1");
        if matches!(p.ui, ParamUi::Hidden) && !curve {
            continue;
        }
        // (an effect here has one file)
        if matches!(p.ui, ParamUi::File { .. }) && f.params.iter().any(|q| matches!(q.show, Show::File(_))) {
            continue;
        }
        let at = f.descs.len();
        let mut text = String::new();
        let group = group_name(path);
        let twin = spec.params.iter().filter(|q| q.name.eq_ignore_ascii_case(p.name)).count() > 1;
        let name = if twin && !group.is_empty() { format!("{group}: {}", p.name) } else { p.name.to_string() };
        let show = match (&p.ui, &p.default) {
            (_, Value::Str(s)) => {
                text = s.clone();
                match &p.ui {
                    ParamUi::File { filters } => Show::File(filters.clone()),
                    _ if curve => Show::Curve,
                    _ => Show::Text,
                }
            }
            (ParamUi::Layer, _) => {
                let sound = p.id.starts_with("audio");
                add(&mut f, name, (-1.0, 1.0), (-1e6, 1e6), if sound { -1.0 } else { 0.0 }, PK::Int);
                if sound { Show::Sound } else { Show::Track }
            }
            (ParamUi::Mask, v) => {
                add(&mut f, name, (0.0, 16.0), (0.0, 64.0), v.as_f64(), PK::Int);
                Show::Mask
            }
            (_, Value::Vec2(v)) => {
                // (a point is given in fractions of the picture already)
                let point = matches!(p.ui, ParamUi::Point);
                let r = if point { (-0.5, 1.5) } else { (-1000.0, 1000.0) };
                add(&mut f, format!("{name} X"), r, (-1e5, 1e5), v[0], PK::Lin(""));
                add(&mut f, format!("{name} Y"), r, (-1e5, 1e5), v[1], PK::Lin(""));
                if point { Show::Point } else { Show::Value }
            }
            (_, Value::Vec3(v)) => {
                for (k, a) in ["X", "Y", "Z"].iter().enumerate() {
                    add(&mut f, format!("{name} {a}"), (-1000.0, 1000.0), (-1e5, 1e5), v[k], PK::Lin(""));
                }
                Show::Value
            }
            (_, Value::Color(v)) => {
                for (k, a) in ["red", "green", "blue"].iter().enumerate() {
                    add(&mut f, format!("{name} {a}"), (0.0, 1.0), (0.0, 1.0), v[k], PK::Lin(""));
                }
                Show::Color
            }
            (_, Value::Bool(b)) => {
                add(&mut f, name, (0.0, 1.0), (0.0, 1.0), *b as u8 as f64, PK::Toggle);
                Show::Value
            }
            (ParamUi::Popup { options }, v) => {
                let opts: &'static [&'static str] = Box::leak(options.iter().map(|o| keep(o.clone())).collect::<Vec<_>>().into_boxed_slice());
                let n = opts.len().max(1) as f64 - 1.0;
                add(&mut f, name, (0.0, n), (0.0, n), v.as_enum() as f64, PK::Choice(opts));
                Show::Value
            }
            (ui, Value::Scalar(v)) => {
                let (d, hard, k) = match ui {
                    ParamUi::Slider { min, max, slider_min, slider_max, decimals } => ((*slider_min, *slider_max), (*min, *max), if *decimals == 0 { PK::Int } else { PK::Lin("") }),
                    ParamUi::Percent => ((0.0, 100.0), (-1e4, 1e4), PK::Lin("%")),
                    ParamUi::Angle => ((-360.0, 360.0), (-1e6, 1e6), PK::Lin("°")),
                    ParamUi::Pixels => ((-200.0, 200.0), (-1e5, 1e5), PK::Lin("px")),
                    _ => ((-100.0, (v.abs() * 4.0).max(100.0)), (-1e6, 1e6), PK::Lin("")),
                };
                add(&mut f, name, d, hard, *v, k);
                Show::Value
            }
            _ => continue,
        };
        f.params.push(LibParam { id: p.id, name: p.name, group, show, at, n: f.descs.len() - at, text, kind: p.default.clone() });
    }
    f
}

/// Every effect of the library that works here, by category then name.
pub fn list() -> &'static [LibFx] {
    static L: OnceLock<Vec<LibFx>> = OnceLock::new();
    L.get_or_init(|| ec::registry().iter().filter(|s| usable(s)).map(make).collect())
}

pub fn all() -> impl Iterator<Item = LibId> {
    (0..list().len()).map(|i| LibId(i as u16))
}

impl LibId {
    /// A project named an effect this version doesn't have: it does nothing.
    const MISSING: Self = Self(u16::MAX);
    pub fn find(id: &str) -> Option<Self> {
        list().iter().position(|f| f.spec.id == id).map(|i| Self(i as u16))
    }
    pub fn get(self) -> Option<&'static LibFx> {
        list().get(self.0 as usize)
    }
    pub fn name(self) -> &'static str {
        self.get().map_or("Missing effect", |f| f.spec.name)
    }
    pub fn help(self) -> &'static str {
        self.get().map_or("This version of Karvus doesn't have the effect", |f| &f.help)
    }
    pub fn category(self) -> &'static str {
        self.get().map_or("", |f| f.category)
    }
    pub fn descs(self) -> &'static [ParamDesc] {
        self.get().map_or(&[], |f| &f.descs)
    }
    pub fn limits(self, i: usize) -> Option<(f32, f32)> {
        self.get()?.limits.get(i).copied()
    }
}

impl std::fmt::Debug for LibId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.get().map_or("missing", |f| f.spec.id))
    }
}

impl Serialize for LibId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.get().map_or("missing", |f| f.spec.id))
    }
}

impl<'de> Deserialize<'de> for LibId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self::find(&String::deserialize(d)?).unwrap_or(Self::MISSING))
    }
}

/// The effect's values for a picture of `size` (project pixels).
pub fn params(fx: &VideoFx, id: LibId, size: [f64; 2]) -> Params {
    let mut out = Params::default();
    let Some(l) = id.get() else { return out };
    for p in &l.spec.params {
        out.values.insert(p.id.into(), ec::default_value(p, size));
    }
    for p in &l.params {
        let v = |k: usize| fx.p(p.at + k) as f64;
        let x = match (&p.show, &p.kind) {
            (Show::Point, _) => Value::Vec2([v(0) * size[0], v(1) * size[1]]),
            (Show::Color, _) => Value::Color([v(0), v(1), v(2), 1.0]),
            (Show::Track, _) => Value::Layer((v(0) >= 1.0).then(|| v(0) as u64)),
            // (told apart from video tracks by the top bit)
            (Show::Sound, _) => Value::Layer(match v(0).round() as i64 {
                0 => None,
                n if n < 0 => Some(SONG | (-n) as u64),
                n => Some(n as u64),
            }),
            (Show::File(_), _) => Value::Str(fx.file.as_ref().and_then(|f| super::media::local_file(f, super::lut::MAX_FILE).ok()).map(|f| f.display().to_string()).unwrap_or_default()),
            (Show::Text | Show::Curve, _) => Value::Str(fx.texts.get(p.id).cloned().unwrap_or_else(|| p.text.clone())),
            (_, Value::Vec2(_)) => Value::Vec2([v(0), v(1)]),
            (_, Value::Vec3(_)) => Value::Vec3([v(0), v(1), v(2)]),
            (_, Value::Bool(_)) => Value::Bool(v(0) >= 0.5),
            (_, Value::Enum(_)) => Value::Enum(v(0).round().max(0.0) as u32),
            _ => Value::Scalar(v(0)),
        };
        out.values.insert(p.id.into(), x);
    }
    out
}

/// In a sound's layer id: the song (1), or its track (id + 1).
pub const SONG: u64 = 1 << 63;

/// Where and when an effect works.
pub struct At<'a> {
    /// Seconds into the clip (or note), and into the song.
    pub time: f64,
    pub song: f64,
    /// Project pixels.
    pub size: [f64; 2],
    pub fps: f64,
    pub masks: &'a [MaskShape],
    pub host: &'a dyn EffectHost,
    pub index: usize,
}

pub fn run(fx: &VideoFx, id: LibId, buf: Buf, at: &At) -> Buf {
    let Some(l) = id.get() else { return buf };
    let ps = params(fx, id, at.size);
    let ctx = EffectCtx {
        params: &ps,
        time: at.time,
        layer_size: at.size,
        seed: fx.id as u32,
        adjustment: false,
        env: EffectEnv { masks: at.masks, host: Some(at.host), comp_time: at.song, frame_rate: at.fps, effect_index: at.index, ..Default::default() },
    };
    let was = (buf.offset, buf.scale);
    let (w, h) = (buf.img.width, buf.img.height);
    // (a bug in one effect takes that effect away, not Karvus)
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (l.spec.render)(&ctx, buf)));
    match r {
        Ok(b) if b.img.width > 0 && b.img.height > 0 && b.img.width <= 16_384 && b.img.height <= 16_384 => b,
        _ => Buf { img: ec::Image::new(w, h), offset: was.0, scale: was.1 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::fx::VideoFxType;

    struct Alone;
    impl EffectHost for Alone {
        fn layer(&self, _: u64, _: bool) -> Option<ec::LayerPixels> {
            None
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
    }

    /// Every effect: parameters by unique names, saved by id, and drawn at its defaults and at
    /// both ends of its sliders without a crash.
    #[test]
    fn library_effects_work() {
        assert!(list().len() > 230, "{}", list().len());
        let bad = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for part in 0..4 {
                let bad = &bad;
                s.spawn(move || {
                    for id in all().skip(part).step_by(4) {
                        let k = VideoFxType::Lib(id);
                        let d = id.descs();
                        assert!(d.iter().all(|p| p.min < p.max && (p.min..=p.max).contains(&p.default)), "{id:?}");
                        let mut names: Vec<String> = d.iter().map(|p| p.name.to_lowercase()).collect();
                        names.sort();
                        names.dedup();
                        assert_eq!(names.len(), d.len(), "{id:?}");
                        let j = serde_json::to_string(&k).unwrap();
                        assert_eq!(serde_json::from_str::<VideoFxType>(&j).unwrap(), k);
                        for end in 0..3 {
                            let mut fx = VideoFx::new(k);
                            if end > 0 {
                                fx.params = d.iter().map(|p| if end == 1 { p.min } else { p.max }).collect();
                            }
                            let mut img = ec::Image::new(64, 36);
                            img.data.iter_mut().enumerate().for_each(|(i, p)| *p = if i % 64 > 12 { [(i % 7) as f32 / 7.0, 0.3, 0.8, 1.0] } else { [0.0; 4] });
                            let b = run(&fx, id, Buf { img, offset: [0.0; 2], scale: 0.05 }, &At { time: 0.5, song: 3.0, size: [1280.0, 720.0], fps: 30.0, masks: &[], host: &Alone, index: 0 });
                            if b.img.width == 0 || b.scale != 0.05 {
                                bad.lock().unwrap().push(id);
                            }
                        }
                    }
                });
            }
        });
        assert!(bad.lock().unwrap().is_empty(), "{bad:?}");
        assert_eq!(serde_json::from_str::<VideoFxType>("{\"Lib\":\"ec.no.such\"}").unwrap().name(), "Missing effect");
    }
}
