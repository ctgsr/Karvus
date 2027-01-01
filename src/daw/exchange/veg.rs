//! VEGAS Pro projects (`.veg`), read only: the file as plain values, in seconds. Nothing here
//! knows of Karvus's project (`veg_sound` and `veg_picture` build it).
//!
//! The format isn't documented. It is a tree of chunks (a GUID, a size, a body; lists hold
//! more chunks), known from looking at projects and, for many of the fields and for how VEGAS
//! draws them, from the notes of VegPlayer (https://github.com/HarommelRabbid/VegPlayer).
//! Files are untrusted: every read is checked, and counts and depths are capped.

use anyhow::{bail, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const MAX_FILE: u64 = 512 << 20;
const MAX_DEPTH: usize = 16;
const MAX_EVENTS: usize = super::MAX_CLIPS;
/// Keyframes of one thing.
const MAX_KEYS: usize = 20_000;
/// Keyframes and effects of a whole project.
const MAX_ALL: usize = 4_000_000;
/// Times further out than this are damage (seconds).
const MAX_SECS: f64 = 1_000_000.0;

/// How a value goes from one keyframe to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Curve {
    #[default]
    Linear,
    Hold,
    Slow,
    Fast,
    Smooth,
    Sharp,
}

impl Curve {
    fn of_key(n: u32) -> Self {
        [Self::Linear, Self::Hold, Self::Slow, Self::Fast, Self::Smooth, Self::Sharp].get(n as usize).copied().unwrap_or_default()
    }
    /// Envelopes and fades number them another way.
    fn of_env(n: i32) -> Self {
        match n {
            0 => Self::Hold,
            2 => Self::Fast,
            -2 => Self::Slow,
            4 => Self::Smooth,
            -4 => Self::Sharp,
            _ => Self::Linear,
        }
    }
    /// How far it is at `u` (0..1).
    pub fn at(self, u: f64) -> f64 {
        let u = u.clamp(0.0, 1.0);
        match self {
            Self::Linear => u,
            Self::Hold => 0.0,
            Self::Slow => u * u,
            Self::Fast => u * (2.0 - u),
            Self::Smooth => u * u * (3.0 - 2.0 * u),
            Self::Sharp => 0.5 + 4.0 * (u - 0.5).powi(3),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Key<T> {
    pub t: f64,
    pub v: T,
    pub curve: Curve,
}

/// The part of the picture that is seen, in its pixels: size (negative: mirrored), centre,
/// turn (radians).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub w: f64,
    pub h: f64,
    pub cx: f64,
    pub cy: f64,
    pub rot: f64,
}

/// Where a track's frame is: moved (up is positive), sized and turned, in the track's units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Move {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// Against the clock, in radians.
    pub rot: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Motion {
    /// The width of the whole frame in its units (the height is 1).
    pub base: f64,
    pub keys: Vec<Key<Move>>,
    /// It is turned or moved in depth, too.
    pub deep: bool,
    /// It has a shadow or a glow.
    pub extras: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Param {
    pub v: Vec<f64>,
    /// (seconds from the start of what it is on)
    pub keys: Vec<Key<f64>>,
    pub text: String,
}

/// A video effect or generator, with the parameters that could be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fx {
    /// A short name in lower case ("gaussianblur"), or the effect's own id.
    pub id: String,
    pub params: HashMap<String, Param>,
}

impl Fx {
    pub fn num(&self, name: &str, or: f64) -> f64 {
        self.params.get(name).and_then(|p| p.v.first()).copied().unwrap_or(or)
    }
    pub fn pair(&self, name: &str) -> Option<[f64; 2]> {
        let v = &self.params.get(name)?.v;
        Some([*v.first()?, *v.get(1)?])
    }
    pub fn rgb(&self, name: &str) -> Option<[f64; 3]> {
        let v = &self.params.get(name)?.v;
        Some([*v.first()?, *v.get(1)?, *v.get(2)?])
    }
    pub fn keys(&self, name: &str) -> &[Key<f64>] {
        self.params.get(name).map_or(&[], |p| &p.keys)
    }
}

/// An audio effect that is understood, or the name of one that isn't.
#[derive(Clone, Debug, PartialEq)]
pub enum SoundFx {
    Gain(f64),
    Pitch { semis: f64, keep_length: bool },
    Other(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Take {
    pub media: u32,
    pub offset: f64,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub video: bool,
    pub muted: bool,
    pub start: f64,
    pub len: f64,
    pub rate: f64,
    /// Gain or opacity, and what "normalize" adds to it.
    pub level: f64,
    pub normal: f64,
    pub fade_in: (f64, Curve),
    pub fade_out: (f64, Curve),
    pub(super) takes: Vec<Take>,
    pub(super) active: usize,
    pub crop: Vec<Key<Crop>>,
    /// The size of the picture `crop` is measured in.
    pub size: Option<(f64, f64)>,
    /// Keep the pitch when played faster or slower.
    pub keeps_pitch: bool,
    pub semis: f64,
    pub sound_fx: Vec<SoundFx>,
    pub fx: Vec<Fx>,
}

impl Event {
    /// The take that plays.
    pub fn take(&self) -> Option<&Take> {
        self.takes.get(self.active).or(self.takes.first())
    }
    pub fn end(&self) -> f64 {
        self.start + self.len
    }
}

/// What a track's envelope changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Volume,
    Pan,
    Level,
    Other(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mix {
    #[default]
    Normal,
    Add,
    Subtract,
    Multiply,
    Screen,
    Lighten,
    Darken,
    Other(&'static str),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub video: bool,
    pub muted: bool,
    pub name: String,
    /// Gain or opacity.
    pub level: f64,
    pub pan: f64,
    pub mix: Mix,
    pub parent: bool,
    pub child: bool,
    pub motion: Option<Motion>,
    /// Moves its children, too.
    pub parent_motion: Option<Motion>,
    pub lines: Vec<(Line, Vec<Key<f64>>)>,
    pub fx: Vec<Fx>,
    pub sound_fx: Vec<SoundFx>,
    pub events: Vec<Event>,
}

/// What a media entry is.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    File(PathBuf),
    /// A part of a file (from, seconds), backwards or not.
    Part(PathBuf, f64, f64, bool),
    Color([u8; 3]),
    /// Text with its look.
    Text(Box<Title>),
    /// Something VEGAS draws that Karvus doesn't.
    Drawn(String),
}

impl Source {
    pub fn path(&self) -> Option<&Path> {
        match self {
            Source::File(p) | Source::Part(p, ..) => Some(p),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Title {
    pub text: String,
    /// Height of a letter, as a part of the frame's height.
    pub size: f64,
    pub color: [f64; 3],
    pub outline: f64,
    pub outline_color: [f64; 3],
    pub back: Option<[f64; 3]>,
    /// 0 left, 1 centre, 2 right.
    pub align: u8,
    /// Its middle, in the frame (down is positive).
    pub at: [f64; 2],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Veg {
    pub size: Option<(u32, u32)>,
    pub fps: f64,
    pub bpm: f64,
    pub media: HashMap<u32, Source>,
    /// Top to bottom.
    pub tracks: Vec<Track>,
    /// Name, start, length (0: a marker).
    pub markers: Vec<(String, f64, f64)>,
    /// Something was too much and left out.
    pub cut: bool,
}

// ------------------------------------------------------------------ reading

/// A chunk's body, read at offsets that may not be there.
#[derive(Clone, Copy)]
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn get<const N: usize>(self, at: usize) -> Option<[u8; N]> {
        self.0.get(at..at.checked_add(N)?)?.try_into().ok()
    }
    fn u32(self, at: usize) -> Option<u32> {
        self.get(at).map(u32::from_le_bytes)
    }
    fn i32(self, at: usize) -> Option<i32> {
        self.get(at).map(i32::from_le_bytes)
    }
    fn f32(self, at: usize) -> Option<f64> {
        self.get(at).map(|b| f32::from_le_bytes(b) as f64).filter(|v| v.is_finite())
    }
    fn f64(self, at: usize) -> Option<f64> {
        self.get(at).map(f64::from_le_bytes).filter(|v| v.is_finite())
    }
    /// A time, in seconds (stored in 100 ns).
    fn secs(self, at: usize) -> Option<f64> {
        self.get(at).map(|b| i64::from_le_bytes(b) as f64 * 1e-7).filter(|t| t.abs() < MAX_SECS)
    }
    /// UTF-16 up to a zero, at most `bytes` long.
    fn text(self, at: usize, bytes: usize) -> String {
        let b = self.0.get(at..).unwrap_or_default();
        let b = &b[..b.len().min(bytes)];
        let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&u)
    }
    fn from(self, at: usize) -> Body<'a> {
        Body(self.0.get(at..).unwrap_or_default())
    }
    fn find(self, what: &[u8]) -> Option<usize> {
        self.0.windows(what.len()).position(|w| w == what)
    }
    fn len(self) -> usize {
        self.0.len()
    }
}

struct Chunk<'a> {
    list: bool,
    /// The first part of its GUID (of its kind, for a list): enough to tell them apart.
    id: u32,
    body: Body<'a>,
}

/// The chunks right in `b`; stops at the first that doesn't fit.
fn chunks(b: Body<'_>) -> impl Iterator<Item = Chunk<'_>> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let size = usize::try_from(u64::from_le_bytes(b.get(at.checked_add(16)?)?)).ok()?;
        let whole = b.0.get(at..at.checked_add(size)?)?;
        let list = whole.starts_with(b"riff") || whole.starts_with(b"list");
        let head = if list { 40 } else { 24 };
        let body = Body(whole.get(head..)?);
        let id = Body(whole).u32(if list { 24 } else { 0 })?;
        at = at.checked_add(size)?.checked_add(7)? & !7;
        Some(Chunk { list, id, body })
    })
}

const TRACK: u32 = 0x4d6c_0748;
const TRACK_HEAD: u32 = 0x4d6c_0749;
const EVENT_LIST: u32 = 0x4d6c_074a;
const EVENT: u32 = 0x168d_206a;
const TAKE: u32 = 0x168d_206d;
const CROP: u32 = 0x884b_acff;
const STRETCH: u32 = 0xd54a_d82a;
const EVENT_SOUND_FX: u32 = 0xb66a_95ce;
const TRACK_SOUND_FX: u32 = 0xf792_98f4;
const VIDEO_FX: u32 = 0x1af0_e4e6;
const VIDEO_TRACK: u32 = 0x69d4_6c29;
const AUDIO_TRACK: u32 = 0x69d4_6c27;
const MOTION: u32 = 0xcd69_15d8;
const PARENT_MOTION: u32 = 0xb12f_5229;
const ENVELOPE: u32 = 0x8470_1b5c;
const MARKER: u32 = 0xabf7_6256;
const MEDIA: u32 = 0xb28f_2d5d;
const SETTINGS: u32 = 0xb28f_2d5a;

/// The wrapper every OpenFX effect is in.
const OFX: [u8; 16] = [0x41, 0x1a, 0xfc, 0xa2, 0xf6, 0x01, 0x0e, 0x46, 0xae, 0x5a, 0x2b, 0xe4, 0xaf, 0x57, 0xb9, 0x2e];
const OLD_COLOR: [u8; 16] = [0xfc, 0x0d, 0xdd, 0xd9, 0x4f, 0x27, 0xa7, 0x45, 0xb8, 0x74, 0x3d, 0x2b, 0xcf, 0xa6, 0x1f, 0xe9];
const OLD_TEXT: [u8; 16] = [0x9d, 0x78, 0xe8, 0x0f, 0x47, 0x0c, 0x2a, 0x44, 0xaf, 0xb0, 0x0d, 0xaf, 0x97, 0x66, 0x93, 0x17];

/// Older generators, by the start of their GUID.
const OLD_DRAWN: [(&str, &str); 2] = [("{C55DDAF9-", "Test Pattern"), ("{8B5DEABC-", "Color Gradient")];

pub fn is_veg(b: &[u8]) -> bool {
    b.starts_with(b"riff") && b.len() > 40
}

pub fn read(b: &[u8]) -> Result<Veg> {
    if !is_veg(b) {
        bail!("not a VEGAS project");
    }
    let mut r = Reader { veg: Veg { fps: 30.0, bpm: 120.0, ..Default::default() }, events: 0, all: 0, settings: false };
    for c in chunks(Body(b)).take(1) {
        r.walk(c.body, 0);
    }
    if !r.settings && r.veg.tracks.is_empty() {
        bail!("no VEGAS project in the file (it may be damaged)");
    }
    Ok(r.veg)
}

struct Reader {
    veg: Veg,
    events: usize,
    all: usize,
    settings: bool,
}

impl Reader {
    /// Room for `n` more keyframes or effects?
    fn room(&mut self, n: usize) -> bool {
        self.all += n;
        self.veg.cut |= self.all > MAX_ALL;
        self.all <= MAX_ALL
    }

    fn walk(&mut self, b: Body, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for c in chunks(b) {
            match c.id {
                TRACK if c.list => {
                    if self.veg.tracks.len() >= super::MAX_TRACKS {
                        self.veg.cut = true;
                        return;
                    }
                    let mut t = Track { level: 1.0, ..Default::default() };
                    self.track(c.body, &mut t, false, depth + 1);
                    self.veg.tracks.push(t);
                }
                _ if c.list => self.walk(c.body, depth + 1),
                SETTINGS if !self.settings => {
                    self.settings = true;
                    self.project(c.body);
                }
                MEDIA if self.veg.media.len() < super::MAX_CLIPS => {
                    if let Some((id, s)) = media(c.body, self.veg.fps) {
                        self.veg.media.insert(id, s);
                    }
                }
                MARKER if self.veg.markers.len() < 10_000 => {
                    let b = c.body;
                    if let Some(t) = b.secs(8).filter(|t| *t >= 0.0) {
                        let name = b.text(0x28, b.u32(0x20).unwrap_or(0) as usize);
                        self.veg.markers.push((name, t, b.secs(0x10).unwrap_or(0.0).max(0.0)));
                    }
                }
                _ => {}
            }
        }
    }

    fn project(&mut self, b: Body) {
        let v = &mut self.veg;
        v.fps = b.f64(0x10).filter(|f| (1.0..=1000.0).contains(f)).unwrap_or(v.fps);
        v.bpm = b.f64(0x18).filter(|t| (10.0..=999.0).contains(t)).unwrap_or(v.bpm);
        // (the frame's size has no fixed place: it is two sizes before a 28)
        v.size = (0x100..b.len().min(0x400)).step_by(2).find_map(|i| {
            let (w, h) = (b.u32(i)?, b.u32(i + 4)?);
            ((16..=16384).contains(&w) && (16..=16384).contains(&h) && b.u32(i + 8)? == 0x1c).then_some((w, h))
        });
    }

    /// `event`: in an event's list, whose parts belong to the last event.
    fn track(&mut self, b: Body, t: &mut Track, event: bool, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for c in chunks(b) {
            let b = c.body;
            if c.list {
                match c.id {
                    EVENT_LIST => {
                        let n = t.events.len();
                        self.track(b, t, true, depth + 1);
                        // (an event whose length makes no sense plays nothing)
                        t.events.truncate(n + 1);
                        if t.events.get(n).is_some_and(|e| e.take().is_none() || e.len <= 0.0) {
                            t.events.pop();
                        }
                    }
                    PARENT_MOTION => {
                        for c in chunks(b).filter(|c| !c.list && c.id == MOTION) {
                            t.parent_motion = self.motion(c.body);
                        }
                    }
                    _ => self.track(b, t, event, depth + 1),
                }
                continue;
            }
            match c.id {
                TRACK_HEAD => {
                    t.muted = b.u32(4).unwrap_or(0) & 2 != 0;
                    t.video = b.u32(0xc) == Some(3);
                    t.name = b.text(0x38, 512);
                }
                EVENT => {
                    if self.events >= MAX_EVENTS {
                        self.veg.cut = true;
                        continue;
                    }
                    if let Some(e) = read_event(b) {
                        self.events += 1;
                        t.events.push(e);
                    }
                }
                VIDEO_TRACK => {
                    let f = b.u32(0xc).unwrap_or(0);
                    (t.parent, t.child) = (f & 0x40 != 0, f & 0x20 != 0);
                    t.level = b.f32(0x68).unwrap_or(1.0).clamp(0.0, 1.0);
                    t.mix = mix(b.i32(0x64).unwrap_or(4), b.u32(0x6c).unwrap_or(0));
                }
                AUDIO_TRACK => {
                    t.level = b.f32(0xc).unwrap_or(1.0).clamp(0.0, 16.0);
                    t.pan = b.f32(0x10).unwrap_or(0.0).clamp(-1.0, 1.0);
                }
                MOTION => t.motion = self.motion(b),
                ENVELOPE => {
                    let n = (b.len().saturating_sub(0x38) / 24).min(MAX_KEYS);
                    if b.u32(0x34) != Some(24) || !self.room(n) {
                        continue;
                    }
                    let line = match b.u32(8).unwrap_or(0) {
                        0 => Line::Volume,
                        1 => Line::Pan,
                        29 => Line::Level,
                        n => Line::Other(n),
                    };
                    let mut keys: Vec<Key<f64>> = (0..n).filter_map(|i| {
                        let p = b.from(0x38 + i * 24);
                        Some(Key { t: p.secs(0)?, v: p.f32(8)?, curve: Curve::of_env(p.i32(12)?) })
                    }).collect();
                    keys.sort_by(|a, b| a.t.total_cmp(&b.t));
                    t.lines.push((line, keys));
                }
                TRACK_SOUND_FX => t.sound_fx.extend(sound_fx(b)),
                VIDEO_FX => {
                    if !self.room(1) {
                        continue;
                    }
                    let f = video_fx(b, self.veg.fps);
                    if !self.room(f.params.values().map(|p| p.keys.len()).sum()) {
                        continue;
                    }
                    match t.events.last_mut().filter(|_| event) {
                        Some(e) => e.fx.push(f),
                        None => t.fx.push(f),
                    }
                }
                TAKE | CROP | STRETCH | EVENT_SOUND_FX if event => {
                    let Some(e) = t.events.last_mut() else { continue };
                    match c.id {
                        TAKE if e.takes.len() < 64 => {
                            if let (Some(offset), Some(media)) = (b.secs(0x10), b.u32(0x24)) {
                                e.takes.push(Take { media, offset, name: b.text(0x2a, 1024) });
                            }
                        }
                        CROP => {
                            e.crop = crops(b);
                            e.size = b.u32(64).zip(b.u32(68)).filter(|(w, h)| (1..=65536).contains(w) && (1..=65536).contains(h)).map(|(w, h)| (w as f64, h as f64));
                            let n = e.crop.len();
                            if !self.room(n) {
                                e.crop.clear();
                            }
                        }
                        STRETCH => {
                            let how = b.u32(8).unwrap_or(12);
                            // (0 and 8 stretch; any other number is "none", like a tape)
                            e.keeps_pitch = how == 0 || how == 8;
                            let semis = b.f64(if b.len() < 0x1c { 0x10 } else { 0x14 }).unwrap_or(0.0);
                            e.semis = if e.keeps_pitch { semis.clamp(-48.0, 48.0) } else { 0.0 };
                        }
                        EVENT_SOUND_FX => e.sound_fx.extend(sound_fx(b)),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn motion(&mut self, b: Body) -> Option<Motion> {
        let n = (b.u32(0x24)? as usize).min(MAX_KEYS);
        if !self.room(n) {
            return None;
        }
        let parts = b.u32(4).unwrap_or(0);
        let mut m = Motion { base: b.f64(0x14).filter(|w| (0.05..20.0).contains(w)).unwrap_or(0.0), extras: parts & 24 != 0, ..Default::default() };
        let mut at = 0x28;
        for _ in 0..n {
            let r = b.from(at);
            let Some(size) = r.u32(0).map(|s| s as usize).filter(|s| *s >= 8 && *s <= r.len()) else { break };
            at += size;
            let key = || {
                let near = |o: usize| r.f64(o).filter(|v| v.abs() < 1000.0);
                let q = [near(0x90)?, near(0x98)?, near(0xa0)?, near(0xa8)?];
                let turned = q.iter().any(|v| *v != 0.0);
                let v = Move { x: near(0x30)?, y: near(0x38)?, w: near(0x50)?, h: near(0x58)?, rot: if turned { 2.0 * q[3].atan2(q[0]) } else { 0.0 } };
                let deep = near(0x40)?.abs() > 1e-6 || q[1].abs() > 1e-6 || q[2].abs() > 1e-6;
                Some((Key { t: r.secs(8)?, v, curve: Curve::of_key(r.u32(4)?) }, deep))
            };
            if let Some((k, deep)) = Some(r).filter(|_| size >= 0xb0).and_then(|_| key()) {
                m.deep |= deep;
                m.keys.push(k);
            }
        }
        m.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
        Some(m).filter(|m| !m.keys.is_empty())
    }
}

fn read_event(b: Body) -> Option<Event> {
    let (start, len) = (b.secs(0x10)?, b.secs(0x18)?);
    let flags = b.u32(4)?;
    // (older versions have 8 bytes less in the middle)
    let by = if b.len() >= 184 { 0 } else { 8 };
    let gain = |o: usize| b.f32(o - by).unwrap_or(1.0).clamp(0.0, 64.0);
    let fade = |len_at: usize, curve_at: usize| (b.secs(len_at - by).unwrap_or(0.0).clamp(0.0, len.max(0.0)), Curve::of_env(b.i32(curve_at - by).unwrap_or(1)));
    Some(Event {
        video: b.u32(8) == Some(3),
        muted: flags & 2 != 0,
        start,
        len,
        rate: b.f64(0x28).filter(|r| (0.001..=1000.0).contains(r)).unwrap_or(1.0),
        level: gain(0x6c),
        normal: if flags & 0x200 != 0 { gain(0x70) } else { 1.0 },
        fade_in: fade(0x88, 0x74),
        fade_out: fade(0x90, 0x78),
        active: b.u32(0x20).unwrap_or(0) as usize,
        ..Default::default()
    })
    .filter(|e| e.start >= 0.0)
}

fn crops(b: Body) -> Vec<Key<Crop>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = b.from(at).find(b"POSK") {
        at += i + 4;
        let p = b.from(at + 4);
        let key = || {
            let v = |o: usize| p.f64(o).filter(|v| v.abs() < 1e7);
            Some(Key { t: p.secs(0)?, curve: Curve::of_key(p.u32(16)?), v: Crop { w: v(20)?, h: v(28)?, cx: v(36)?, cy: v(44)?, rot: v(52)? } })
        };
        out.extend(key());
        if out.len() >= MAX_KEYS {
            break;
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

fn mix(mode: i32, plugin: u32) -> Mix {
    match (mode, plugin) {
        (1, _) => Mix::Add,
        (2, _) => Mix::Subtract,
        (3, _) => Mix::Multiply,
        (-1, 0xff88_1323) => Mix::Screen,
        (-1, 0x1218_9503) => Mix::Darken,
        (-1, 0x3e85_b55c) => Mix::Lighten,
        (-1, 0x4d6f_7103) => Mix::Other("Overlay"),
        (-1, 0x7d97_a03f) => Mix::Other("Hard Light"),
        (-1, 0xc7dc_b7e6) => Mix::Other("Dodge"),
        (-1, 0xf738_2d2c) => Mix::Other("Burn"),
        (-1, 0xc8c5_f00a) => Mix::Other("Difference"),
        (-1, 0x7826_f660) => Mix::Other("Difference Squared"),
        (-1, 0x41bb_f5a0) => Mix::Other("Cut"),
        (-1, _) | (1000, _) => Mix::Other("a custom one"),
        _ => Mix::Normal,
    }
}

/// The effects of a chain of audio plug-ins: each record names its class twice, around its name.
fn sound_fx(b: Body) -> Vec<SoundFx> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 24 <= b.len() && out.len() < 64 {
        let r = b.from(at);
        let found = || {
            let class: [u8; 16] = r.get(0)?;
            let n = r.u32(20)? as usize;
            if class == [0; 16] || r.u32(16)? != 0 || !(4..=512).contains(&n) || n % 2 != 0 || r.get::<16>(24 + n)? != class {
                return None;
            }
            let size = r.u32(40 + n)? as usize;
            if size < 16 || r.u32(44 + n)? as usize != size || 48 + n + size > r.len() {
                return None;
            }
            Some((u32::from_le_bytes([class[0], class[1], class[2], class[3]]), r.text(24, n), Body(&r.0[64 + n..48 + n + size]), 48 + n + size))
        };
        let Some((class, name, d, size)) = found() else {
            at += 1;
            continue;
        };
        at += size;
        out.push(match class {
            // the gate, EQ and compressor every track has
            0x8694_19dd | 0x23c9_f225 | 0x8cb6_9a0a if name.contains("Track") => continue,
            0xee38_ca88 => SoundFx::Gain(d.f32(0).unwrap_or(1.0).clamp(0.0, 16.0)),
            0xed1b_4100 => {
                let semis = match d.f64(0x18).filter(|r| (0.01..100.0).contains(r)) {
                    Some(r) => 12.0 * r.log2(),
                    None => d.i32(0).unwrap_or(0) as f64,
                };
                SoundFx::Pitch { semis: semis.clamp(-48.0, 48.0), keep_length: d.i32(12).unwrap_or(0) != 0 }
            }
            _ => {
                let plain = ["Sony ", "VEGAS ", "ExpressFX "].iter().find_map(|p| name.strip_prefix(p)).unwrap_or(&name);
                SoundFx::Other(plain.chars().filter(|c| !c.is_control()).take(60).collect())
            }
        });
    }
    out
}

fn video_fx(b: Body, fps: f64) -> Fx {
    let class = b.u32(4).unwrap_or(0);
    if b.get::<16>(4) == Some(OFX) {
        return ofx(b, fps).unwrap_or_else(|| Fx { id: "an effect that can't be read".into(), ..Default::default() });
    }
    let id = match class {
        0xe876_74d5 => "blackandwhite",
        0xc306_2be7 => "invert",
        0x0bc1_5b73 => "Channel Blend",
        0x300f_2f5f => "Gradient Map",
        0x8dbe_8301 => "Linear Blur",
        0xb432_972d => "HSL Adjust (legacy)",
        0xc306_2be8 => "Threshold",
        0xf420_5ab4 => "Deform",
        0xb3a8_c4cf => "Swirl",
        0xec1a_2314 => "Wave",
        0xc8e2_0570 => "Pinch/Punch",
        0xd766_43c7 => "Cookie Cutter (legacy)",
        0x1485_b954 => "Gaussian Blur (legacy)",
        0xb892_d510 => "TV Simulator",
        _ => "",
    };
    // (what the other ones are called is nowhere in the file, only the name of their preset)
    let other = || {
        let preset = b.text(0x38, (b.u32(0x34).unwrap_or(0) as usize).min(120));
        let preset: String = preset.chars().filter(|c| !c.is_control() && *c != ',').collect();
        if preset.trim().is_empty() { format!("of an unknown kind ({class:08x})") } else { format!("of an unknown kind (preset {preset})") }
    };
    Fx { id: if id.is_empty() { other() } else { id.into() }, ..Default::default() }
}

/// An OpenFX effect: its id, and its parameters by name.
fn ofx(b: Body, fps: f64) -> Option<Fx> {
    let (id_len, preset) = (b.u32(0x28)? as usize, b.u32(0x2c)? as usize);
    if id_len > 1024 || preset > 1024 {
        return None;
    }
    let full = b.text(0x30, id_len);
    // "{Svfx:com.sonycreativesoftware:gaussianblur}"
    let id = full.trim_matches(['{', '}']).rsplit(':').next().unwrap_or_default();
    let id: String = id.chars().filter(|c| !c.is_control()).take(80).collect();
    let mut f = Fx { id, ..Default::default() };
    let mut at = 0x30 + id_len + preset;
    let n = b.u32(at + 4)?;
    at += 8;
    for _ in 0..n.min(2000) {
        let (Some(size), Some(name_len)) = (b.u32(at).map(|v| v as usize), b.u32(at + 4).map(|v| v as usize)) else { break };
        let value = at + 8 + name_len.min(1 << 20);
        let Some(v) = b.0.get(value..value.saturating_add(size)).map(Body) else { break };
        let name = b.text(at + 8, name_len.min(512));
        at = value + size;
        let mut p = Param::default();
        if name == "Text" {
            p.text = rtf(&v.text(4, (v.u32(0).unwrap_or(0) as usize).min(1 << 20))).0;
            // (its size comes from the first letters)
            p.v = vec![rtf(&v.text(4, 1 << 20)).1];
        } else if size == 8 {
            p.v = vec![v.i32(0).unwrap_or(0) as f64];
        } else {
            let keys = v.u32(8).unwrap_or(0) as usize;
            let animated = size >= 64 && keys > 0 && (size - 12) % 52 == 0 && (size - 12) / 52 == keys;
            if animated {
                p.v = v.f64(0).into_iter().collect();
                p.keys = (0..keys.min(MAX_KEYS)).filter_map(|i| {
                    let k = v.from(12 + i * 52);
                    Some(Key { t: k.f64(0).map(|t| t / fps).filter(|t| t.abs() < MAX_SECS)?, v: k.f64(12)?, curve: Curve::of_key(k.u32(8)?.wrapping_sub(1)) })
                }).collect();
                p.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
            } else {
                // (several numbers, each followed by its own keyframes when it has some)
                p.v = (0..(size / 8).min(4)).map_while(|i| v.f64(i * 8)).collect();
            }
        }
        f.params.insert(name, p);
    }
    Some(f)
}

// ------------------------------------------------------------------ media

fn media(b: Body, fps: f64) -> Option<(u32, Source)> {
    // the id follows a marker, which isn't always set where the path has its usual place
    let mark = [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0];
    let usual = b.get(0x30) == Some(mark) || matches!(b.u32(0), Some(0x60 | 0x80));
    let at = if usual { 0x30 } else { b.find(&mark)? };
    let id = b.u32(at + 12)?;
    let first = b.u32(0)? as usize;
    let path_at = if at == 0x30 && (0x40..=0x400).contains(&first) { first } else { at + 0x30 };
    let path = b.text(path_at, 1 << 16);
    if path.is_empty() {
        return None;
    }
    if let Some(rest) = path.strip_prefix("META:\\SubClip\\{") {
        // {C:\file.mp4} (1)[start][length][1: backwards]
        let (file, rest) = rest.rsplit_once('}')?;
        let n: Vec<f64> = rest.split('[').skip(1).filter_map(|x| x.trim_end_matches(']').parse().ok()).collect();
        let [from, len, back] = n[..].try_into().ok()?;
        let (from, len) = (from * 1e-7, len * 1e-7);
        return ((0.0..MAX_SECS).contains(&from) && (0.0..MAX_SECS).contains(&len)).then(|| (id, Source::Part(file.into(), from, len, back != 0.0)));
    }
    if !path.starts_with("META:") {
        return Some((id, Source::File(path.into())));
    }
    Some((id, drawn(b, &path, fps)))
}

fn drawn(b: Body, path: &str, fps: f64) -> Source {
    let name = || {
        if let Some(n) = OLD_DRAWN.iter().find(|n| path.contains(n.0)) {
            return Source::Drawn(n.1.into());
        }
        let inner = path.split('{').nth(1).and_then(|s| s.split('}').next()).unwrap_or("a generator");
        Source::Drawn(inner.rsplit(':').next().unwrap_or(inner).chars().filter(|c| !c.is_control()).take(80).collect())
    };
    if let Some(i) = b.find(&OFX).and_then(|i| i.checked_sub(4)) {
        let Some(f) = ofx(b.from(i), fps) else { return name() };
        return match f.id.as_str() {
            "solidcolor" => Source::Color(bytes(f.rgb("Color").unwrap_or([1.0; 3]))),
            "titlesandtext" => match title(&f) {
                Some(t) => Source::Text(Box::new(t)),
                None => name(),
            },
            _ => name(),
        };
    }
    if b.find(&OLD_COLOR).is_some() {
        // the preset's name, then blue, green, red and opacity
        let mark = [0x0b, 0, 0, 0, 0x06, 0x01, 0, 0, 0x01, 0, 0, 0];
        let color = b.find(&mark).and_then(|i| {
            let n = b.u32(i + 12).filter(|n| *n <= 1024)? as usize;
            let c = b.from(i + 16 + n);
            Some([c.f32(8)?, c.f32(4)?, c.f32(0)?]).filter(|c| c.iter().all(|v| (-0.01..=1.01).contains(v)))
        });
        return color.map_or_else(name, |c| Source::Color(bytes(c)));
    }
    if b.find(&OLD_TEXT).is_some() {
        return old_title(b).map_or_else(name, |t| Source::Text(Box::new(t)));
    }
    name()
}

pub fn bytes(c: [f64; 3]) -> [u8; 3] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// A point of a letter is this much of the frame's height.
const POINT: f64 = 4.0 / 3.0 / 270.0;

fn title(f: &Fx) -> Option<Title> {
    let p = f.params.get("Text")?;
    if p.text.trim().is_empty() {
        return None;
    }
    let at = f.pair("Location").unwrap_or([0.5, 0.5]);
    let back = f.params.get("Background").filter(|p| p.v.get(3).is_some_and(|a| *a > 0.5)).and_then(|_| f.rgb("Background"));
    Some(Title {
        text: p.text.clone(),
        size: p.v.first().copied().unwrap_or(48.0) * POINT * f.num("Scale", 1.0).clamp(0.0, 100.0),
        color: f.rgb("TextColor").unwrap_or([1.0; 3]),
        outline: f.num("OutlineWidth", 0.0).clamp(0.0, 100.0) / 200.0,
        outline_color: f.rgb("OutlineColor").unwrap_or([0.0; 3]),
        back,
        align: 1,
        at: [at[0].clamp(-10.0, 10.0), 1.0 - at[1].clamp(-10.0, 10.0)],
    })
}

/// The text generator before OpenFX: its settings are there once more for the keyframe, and
/// that copy counts.
fn old_title(b: Body) -> Option<Title> {
    let mark = [0x0b, 0, 0, 0, 0xc8, 0x01, 0, 0];
    let mut at = b.find(&OLD_TEXT)?;
    let mut last = None;
    for _ in 0..4 {
        let Some(i) = b.from(at).find(&mark) else { break };
        let s = b.from(at + i);
        if s.from(0x1c8).0.starts_with(b"{\\rtf") {
            last = Some(s);
        }
        at += i + 8;
    }
    let s = last?;
    let n = (s.u32(0x1c4)? as usize).min(1 << 20);
    let raw = s.from(0x1c8).0;
    let (text, points) = rtf(&String::from_utf8_lossy(&raw[..raw.len().min(n)]));
    if text.trim().is_empty() {
        return None;
    }
    let c = |o: usize| s.f32(0x18c + o).unwrap_or(1.0);
    let place = |o: usize| 0.5 * s.f64(o).unwrap_or(0.0).clamp(-20.0, 20.0);
    Some(Title { text, size: points * 4.0 / 3.0 / 450.0, color: [c(8), c(4), c(0)], outline: 0.0, outline_color: [0.0; 3], back: None, align: 1, at: [0.5 + place(0x1b4), 0.5 - place(0x1bc)] })
}

/// The words of a piece of rich text, and the size of its first letters in points.
fn rtf(s: &str) -> (String, f64) {
    /// What a group changes until it ends.
    #[derive(Clone, Copy)]
    struct Group {
        half_points: f64,
        hidden: bool,
        /// Plain characters after a `\u`, for readers that don't know it.
        spare: usize,
    }
    let mut g = Group { half_points: 24.0, hidden: false, spare: 1 };
    let (mut above, mut out, mut size) = (Vec::new(), Vec::<u16>::new(), None);
    let mut skip = 0;
    let mut it = s.chars().take_while(|c| *c != '\0').peekable();
    while let Some(c) = it.next() {
        let mut put = None;
        match c {
            '{' if above.len() < 64 => above.push(g),
            '}' => match above.pop() {
                Some(was) => g = was,
                None => break,
            },
            '\r' | '\n' | '{' => {}
            '\\' => match it.next() {
                Some('\'') => {
                    let hex: String = it.by_ref().take(2).collect();
                    put = u8::from_str_radix(&hex, 16).ok().map(windows_1252);
                }
                Some('*') => g.hidden = true,
                Some('~') => put = Some(0xa0),
                Some(c @ ('\\' | '{' | '}')) => put = Some(c as u16),
                Some(c) if c.is_ascii_alphabetic() => {
                    let mut word = String::from(c);
                    while let Some(c) = it.next_if(|c| c.is_ascii_alphabetic()) {
                        word.push(c);
                    }
                    let mut n = String::new();
                    while let Some(c) = it.next_if(|c| c.is_ascii_digit() || (*c == '-' && n.is_empty())) {
                        n.push(c);
                    }
                    it.next_if_eq(&' ');
                    let n: Option<i32> = n.parse().ok();
                    match word.as_str() {
                        "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "generator" => g.hidden = true,
                        "fs" => g.half_points = n.filter(|n| (1..4000).contains(n)).unwrap_or(24) as f64,
                        "plain" => g.half_points = 24.0,
                        "uc" => g.spare = n.unwrap_or(1).clamp(0, 8) as usize,
                        "par" | "line" => put = Some('\n' as u16),
                        "tab" => put = Some(' ' as u16),
                        "emdash" => put = Some(0x2014),
                        "endash" => put = Some(0x2013),
                        "bullet" => put = Some(0x2022),
                        "lquote" => put = Some(0x2018),
                        "rquote" => put = Some(0x2019),
                        "ldblquote" => put = Some(0x201c),
                        "rdblquote" => put = Some(0x201d),
                        "u" => {
                            if let (Some(n), false) = (n, g.hidden) {
                                out.push(n as u16);
                                size.get_or_insert(g.half_points);
                            }
                            skip = g.spare;
                        }
                        _ => {}
                    }
                }
                _ => {}
            },
            _ if skip > 0 => skip -= 1,
            c => {
                if !g.hidden {
                    size.get_or_insert(g.half_points);
                    out.extend(c.encode_utf16(&mut [0; 2]).iter());
                }
            }
        }
        if let Some(p) = put {
            if skip > 0 && p != '\n' as u16 {
                skip -= 1;
            } else if !g.hidden {
                out.push(p);
            }
        }
        if out.len() > 10_000 {
            break;
        }
    }
    let text = String::from_utf16_lossy(&out);
    (text.trim_end_matches('\n').to_string(), size.unwrap_or(24.0) / 2.0)
}

fn windows_1252(b: u8) -> u16 {
    const HIGH: [u16; 32] = [
        0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039, 0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x2dc, 0x2122, 0x161, 0x203a, 0x153,
        0x9d, 0x17e, 0x178,
    ];
    if (0x80..0xa0).contains(&b) { HIGH[b as usize - 0x80] } else { b as u16 }
}

// ------------------------------------------------------------------ files

/// Where a file a project names is on this computer: where it says, or beside the project (with
/// the last of its folders, or without).
pub fn locate(project: &Path, named: &Path) -> Option<PathBuf> {
    use crate::platform::is_project_file;
    if named.is_absolute() && is_project_file(named) {
        return Some(named.to_path_buf());
    }
    let dir = project.parent()?;
    let whole = named.to_string_lossy();
    let parts: Vec<&str> = whole.split(['/', '\\']).filter(|p| !p.is_empty() && *p != "." && *p != ".." && !p.contains(':')).collect();
    (1..=parts.len().min(4)).map(|n| parts[parts.len() - n..].iter().fold(dir.to_path_buf(), |d, p| d.join(p))).find(|p| is_project_file(p))
}

impl Veg {
    /// The files its events play, each with what plays it.
    pub fn files(&self) -> std::collections::BTreeMap<PathBuf, Vec<String>> {
        let mut out: std::collections::BTreeMap<PathBuf, Vec<String>> = Default::default();
        for (i, t) in self.tracks.iter().enumerate() {
            let name = track_name(t, i);
            for e in &t.events {
                let Some(p) = e.take().and_then(|k| self.media.get(&k.media)).and_then(Source::path) else { continue };
                let used = out.entry(p.to_path_buf()).or_default();
                if used.len() < 100 && used.last() != Some(&name) {
                    used.push(name.clone());
                }
            }
        }
        out
    }
}

pub fn track_name(t: &Track, i: usize) -> String {
    let name: String = t.name.chars().filter(|c| !c.is_control()).take(80).collect();
    if name.trim().is_empty() { format!("{} {}", if t.video { "Video" } else { "Audio" }, i + 1) } else { name }
}

pub fn open(path: &Path) -> Result<Veg> {
    use anyhow::Context;
    let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    read(&super::read_capped(f, MAX_FILE, "the VEGAS project")?)
}

/// The files the project at `path` plays that aren't on this computer.
pub fn missing(path: &Path) -> Result<Vec<crate::daw::relink::Missing>> {
    use crate::daw::relink::{list, Named};
    Ok(list(open(path)?.files().into_iter().filter(|(p, _)| locate(path, p).is_none()).map(|(p, used)| (Named::Path(p), used)).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_text() {
        let s = r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}{\*\generator x;}\qc\fs96 Hi \'e9\u8364?\par {\fs20 two}\{\}\par}";
        assert_eq!(rtf(s), ("Hi é€\ntwo{}".to_string(), 48.0));
        assert_eq!(rtf("{\\rtf1").0, "");
        assert_eq!(rtf("}}}{{{\\u\\'").0, "");
    }
}
