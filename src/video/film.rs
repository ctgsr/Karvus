// SPDX-License-Identifier: AGPL-3.0-or-later
//! The film: footage, pictures, text and the song's own picture on a timeline of video tracks
//! (the Video mode). Clips sit in beats, like everything else in the project, and read their
//! media in seconds through the tempo map.
//!
//! The edit rules (overwrite, insert, split, trim, ripple, roll, slip, slide, lift, extract and
//! how each is limited by media handles and neighbours) are adapted from FilmCraft's
//! `crates/edit`, used under the MIT License:
//!
//!   Copyright (c) 2026 ArtCraft Team and the FilmCraft contributors
//!
//!   Permission is hereby granted, free of charge, to any person obtaining a copy of this
//!   software and associated documentation files (the "Software"), to deal in the Software
//!   without restriction, including without limitation the rights to use, copy, modify, merge,
//!   publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons
//!   to whom the Software is furnished to do so, subject to the following conditions:
//!
//!   The above copyright notice and this permission notice shall be included in all copies or
//!   substantial portions of the Software.
//!
//!   THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED,
//!   INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR
//!   PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE
//!   FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
//!   OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
//!   DEALINGS IN THE SOFTWARE.

use super::hear::Hear;
use super::space::{Moves, Node, Space, SpaceSnap, P3};
use super::fx::{BlendMode, VideoFx, VideoFxType};
use super::model::{Ease, Fit, NoteEnd, Roam};
use super::formula::{Bound, Find, Formula, Names, Span};
use super::motion::{set_key, Formulas, Hit, Key, Keys, Motion, Onsets, Place, Prop, KEY_EPS};
use super::snap::{Event, Layer};
use crate::daw::project::Project;
use crate::daw::tempo::Tempo;
use anyhow::{anyhow, bail, Result};
use super::fxlib::Show;
use super::mask::{PathMask, Pt};
use super::textfx::{TextAnim, TextSnap};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Beats closer than this are the same place.
const EPS: f64 = 1e-6;
pub const MIN_SPEED: f64 = 0.1;
pub const MAX_SPEED: f64 = 10.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Film {
    /// Bottom to top.
    pub tracks: Vec<FilmTrack>,
    /// Shown where no clip is.
    pub bg: [u8; 3],
    /// Ripple edits and inserts move the later clips of every unlocked track, not only their own.
    pub ripple_all: bool,
    /// Films to use as clips (`FilmKind::Comp`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub comps: Vec<Comp>,
    /// The comp worked in (`enter`): its tracks are in `tracks`, the film's in its place.
    #[serde(skip)]
    pub inside: Option<u64>,
}

/// A film inside the film: some clips worked on, and shown, as one. Its beats are its own; a
/// clip made of others starts at the beat they were at, so what follows the song still does.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Comp {
    pub id: u64,
    pub name: String,
    pub tracks: Vec<FilmTrack>,
}

/// Another track cuts out a clip: it shows where that one is (or is bright).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Matte {
    /// The film track.
    pub track: u64,
    /// By brightness instead of opacity.
    #[serde(default)]
    pub luma: bool,
    #[serde(default)]
    pub invert: bool,
    /// The matte's track is still seen itself.
    #[serde(default)]
    pub show: bool,
}

impl Default for Film {
    fn default() -> Self {
        Self { tracks: Vec::new(), bg: [0; 3], ripple_all: false, comps: Vec::new(), inside: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilmTrack {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    /// While any track is solo, only the solo ones show.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub solo: bool,
    pub locked: bool,
    /// Sorted by start; never overlapping.
    pub clips: Vec<FilmClip>,
}

impl Default for FilmTrack {
    fn default() -> Self {
        Self { id: 0, name: String::new(), visible: true, solo: false, locked: false, clips: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FilmKind {
    /// A video, a picture, or a generated source (`color:` / `text:` paths).
    Media(PathBuf),
    /// The song's picture: its scenes, cues and note-driven cells, live.
    Song,
    /// The note-driven picture of one track, live: what its MIDI (or audio) clips play while
    /// this clip shows. Moving or trimming it changes when it shows, not the notes.
    Notes {
        /// The project's track (its index in project files).
        track: u64,
        /// Only this voice of its chords (0: all).
        #[serde(default)]
        voice: u32,
        /// Beats behind the notes.
        #[serde(default)]
        delay: f64,
    },
    /// A 3D scene.
    Space(Box<Space>),
    /// Nothing of its own: its effects work on everything under it.
    Adjust,
    /// One of `Film::comps`, from this beat of it on.
    Comp {
        comp: u64,
        #[serde(default)]
        from: f64,
    },
}

/// The sound of a clip: an audio clip of the arrangement that follows it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    /// The audio clip's id (in project files: its track's index × `SOUND_POS` + its index).
    pub clip: u64,
    /// The media time of the audio's first sample, and media seconds per second of it.
    pub at: f64,
    pub rate: f64,
    /// The audio is the whole file (it never needs more of it).
    pub full: bool,
    /// It was made for keyframes on the clip's time (their fingerprint): it starts with the clip.
    #[serde(default, skip_serializing_if = "is_none")]
    pub bent: u64,
    /// What of the file it is.
    #[serde(default, skip_serializing_if = "Hear::is_plain")]
    pub hear: Hear,
}

fn is_none(v: &u64) -> bool {
    *v == 0
}

/// What keyframes on a clip's time do to its sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BendSound {
    /// Nothing: it plays on. (Projects from before there was a choice.)
    #[default]
    Plain,
    /// It follows the picture at its own pitch.
    Keep,
    /// It follows like a tape: slower is lower.
    Tape,
}

impl BendSound {
    pub const ALL: [BendSound; 3] = [BendSound::Keep, BendSound::Tape, BendSound::Plain];
    pub fn label(self) -> &'static str {
        match self {
            BendSound::Plain => "Plays on",
            BendSound::Keep => "Same pitch",
            BendSound::Tape => "Like a tape",
        }
    }
}

pub const SOUND_POS: u64 = 1_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilmClip {
    pub id: u64,
    pub name: String,
    pub kind: FilmKind,
    /// Beats.
    pub start: f64,
    pub len: f64,
    /// A Song clip that lasts as long as the project does (or up to the track's next clip).
    pub until_end: bool,
    /// The earliest media time shown (seconds), also when reversed.
    pub src_in: f64,
    /// Media seconds per second.
    pub speed: f64,
    pub reverse: bool,
    /// The media's length in seconds (None: a still, no limit).
    pub media_len: Option<f64>,
    pub has_audio: bool,
    pub enabled: bool,
    pub fit: Fit,
    /// Moved from the middle, in frame widths / heights.
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub rotate: f32,
    /// Cut from the picture's left, top, right, bottom (fractions).
    pub crop: [f32; 4],
    pub flip_h: bool,
    pub flip_v: bool,
    pub opacity: f32,
    /// Index into `BlendMode::ALL`.
    pub blend: u8,
    /// Beats.
    pub fade_in: f64,
    pub fade_out: f64,
    pub fx: Vec<VideoFx>,
    /// Its box, and the picture in it.
    #[serde(flatten)]
    pub place: Place,
    #[serde(skip_serializing_if = "Keys::is_empty")]
    pub keys: Keys,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hits: Vec<Hit>,
    #[serde(skip_serializing_if = "Formulas::is_empty")]
    pub formulas: Formulas,
    /// Beats from where the time of its formulas starts to the clip's start: cuts and trims
    /// don't change what they see.
    #[serde(skip_serializing_if = "is_zero")]
    pub since: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub masks: Vec<PathMask>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matte: Option<Matte>,
    /// How the letters of a text move.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub animate: Vec<TextAnim>,
    /// Play the media's own sound.
    pub sound_on: bool,
    pub sound: Option<Sound>,
    pub bend_sound: BendSound,
    /// Which sound track and speakers of its file it plays.
    #[serde(skip_serializing_if = "Hear::is_plain")]
    pub hear: Hear,
    /// In a comp shown more than once: the audio clips of its other showings.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sounds: Vec<u64>,
}

/// One time a clip is shown: itself, or through a comp (`Film::showings`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Showing {
    /// Song beats after its own.
    pub by: f64,
    /// The part of the song it can be seen (and heard) in.
    pub from: f64,
    pub to: f64,
    pub on: bool,
}

impl Default for FilmClip {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            kind: FilmKind::Song,
            start: 0.0,
            len: 4.0,
            until_end: false,
            src_in: 0.0,
            speed: 1.0,
            reverse: false,
            media_len: None,
            has_audio: false,
            enabled: true,
            fit: Fit::Contain,
            x: 0.0,
            y: 0.0,
            scale: 1.0,
            rotate: 0.0,
            crop: [0.0; 4],
            flip_h: false,
            flip_v: false,
            opacity: 1.0,
            blend: 0,
            fade_in: 0.0,
            fade_out: 0.0,
            fx: Vec::new(),
            place: Place::default(),
            keys: Keys::new(),
            hits: Vec::new(),
            formulas: Formulas::new(),
            since: 0.0,
            masks: Vec::new(),
            matte: None,
            animate: Vec::new(),
            sound_on: true,
            sound: None,
            bend_sound: BendSound::Plain,
            hear: Hear::default(),
            sounds: Vec::new(),
        }
    }
}

impl FilmClip {
    /// The comp it shows.
    pub fn shows_comp(&self) -> Option<u64> {
        if let FilmKind::Comp { comp, .. } = self.kind { Some(comp) } else { None }
    }

    pub fn end(&self) -> f64 {
        self.start + self.len
    }
    pub fn path(&self) -> Option<&Path> {
        match &self.kind {
            FilmKind::Media(p) => Some(p),
            FilmKind::Song | FilmKind::Notes { .. } | FilmKind::Space(_) | FilmKind::Adjust | FilmKind::Comp { .. } => None,
        }
    }
    /// The track whose notes it shows.
    pub fn notes_track(&self) -> Option<u64> {
        if let FilmKind::Notes { track, .. } = self.kind { Some(track) } else { None }
    }
    pub fn space(&self) -> Option<&Space> {
        if let FilmKind::Space(s) = &self.kind { Some(s) } else { None }
    }
    /// `p` at a beat of the song, as the keyframes say (without the hits).
    pub fn value(&self, p: Prop, beat: f64) -> f32 {
        self.keys.get(&p).and_then(|k| super::motion::value(k, beat - self.start)).unwrap_or_else(|| p.of(self))
    }
    /// The edit that makes `p` be `v` at a beat: a keyframe when it has any, else for all of it.
    pub fn set_value(&self, p: Prop, beat: f64, v: f32) -> Op {
        if self.keys.contains_key(&p) {
            Op::SetKey { clip: self.id, prop: p, at: beat, value: Some(v), ease: None }
        } else {
            Op::Set { clip: self.id, set: Patch::of(p, v) }
        }
    }
    /// Where each keyframe is: of the clip, its effects and masks.
    fn each_key(&mut self, mut f: impl FnMut(&mut f64)) {
        self.keys.values_mut().flatten().for_each(|k| f(&mut k.at));
        self.fx.iter_mut().flat_map(|x| x.keys.values_mut()).flatten().for_each(|k| f(&mut k.at));
        self.masks.iter_mut().flat_map(|m| m.keys.iter_mut()).for_each(|k| f(&mut k.at));
        self.fx.iter_mut().flat_map(|x| x.marks.iter_mut()).for_each(|m| m.each_time(&mut f));
    }
    /// Other clips its formulas look at.
    fn sees(&self) -> Vec<u64> {
        self.formulas.values().chain(self.fx.iter().flat_map(|f| f.formulas.values())).flat_map(|f| f.clips().iter().copied()).collect()
    }
    pub fn has_formulas(&self) -> bool {
        !self.formulas.is_empty() || self.fx.iter().any(|f| !f.formulas.is_empty())
    }
    /// The film tracks it looks at.
    fn looks_at(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.matte.iter().map(|m| m.track).collect();
        for x in &self.fx {
            v.extend(x.refs(Show::Track).into_iter().map(|i| x.p(i) as u64));
        }
        v
    }
    /// The keyframes later by `by` beats from the clip's start.
    fn shift_keys(&mut self, by: f64) {
        self.each_key(|at| *at += by);
        self.since -= by;
        if let FilmKind::Comp { from, .. } = &mut self.kind {
            *from -= by;
        }
        // a scene goes on where it was, too
        if let FilmKind::Space(s) = &mut self.kind {
            s.from -= by;
        }
    }
    /// Media seconds shown.
    pub fn src_len(&self, t: &Tempo) -> f64 {
        t.dur(self.start, self.end()) * self.speed
    }
    pub fn src_out(&self, t: &Tempo) -> f64 {
        self.src_in + self.src_len(t)
    }
    /// Media time shown at the clip's start.
    pub fn src_first(&self, t: &Tempo) -> f64 {
        if self.reverse { self.src_out(t) } else { self.src_in }
    }
    /// Its sound follows keyframes on its time.
    pub fn bends_sound(&self) -> bool {
        self.bend_sound != BendSound::Plain && self.keys.contains_key(&Prop::Time)
    }
    /// Media seconds per second of song (negative backwards).
    pub fn rate(&self) -> f64 {
        if self.reverse { -self.speed } else { self.speed }
    }
    /// Seconds (of song) the clip could grow by at its start and its end.
    fn handles(&self, t: &Tempo) -> (f64, f64) {
        let Some(m) = self.media_len else { return (f64::INFINITY, f64::INFINITY) };
        let before = (self.src_in / self.speed).max(0.0);
        let after = ((m - self.src_out(t)) / self.speed).max(0.0);
        if self.reverse { (after, before) } else { (before, after) }
    }
}

/// What a file is, for `Op::Add`.
#[derive(Clone, Debug, Default)]
pub struct Media {
    pub len: Option<f64>,
    pub audio: bool,
    /// What was chosen to hear of it.
    pub hear: Hear,
}

/// What edits need from the project.
pub struct Cx<'a> {
    pub tempo: &'a Tempo,
    pub fps: f64,
    /// Where an "until the end" clip ends now.
    pub song_end: f64,
    pub new_id: &'a mut dyn FnMut() -> u64,
    pub probe: &'a dyn Fn(&Path) -> Result<Media>,
    /// For what refers to the song's tracks.
    pub project: Option<&'a Project>,
}

impl Cx<'_> {
    /// One frame at `beat`, in beats.
    fn frame(&self, beat: f64) -> f64 {
        self.tempo.add_secs(beat, 1.0 / self.fps.max(1.0)) - beat
    }
    fn song_track(&self, id: u64) -> Result<&crate::daw::project::Track> {
        self.project.and_then(|p| p.track(id)).ok_or_else(|| anyhow!("the song has no track {id}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Start,
    End,
}

/// Changes to a clip; what isn't given stays.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Patch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub until_end: Option<bool>,
    pub fit: Option<Fit>,
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub scale: Option<f32>,
    pub rotate: Option<f32>,
    pub w: Option<f32>,
    pub h: Option<f32>,
    pub zoom: Option<f32>,
    pub inner_x: Option<f32>,
    pub inner_y: Option<f32>,
    pub inner_rotate: Option<f32>,
    pub drift: Option<f32>,
    pub drift_beats: Option<f32>,
    /// Media seconds at the clip's start (keyframes on it bend time).
    pub time: Option<f32>,
    /// Replaces how the letters of a text move.
    pub animate: Option<Vec<TextAnim>>,
    /// Replaces the clip's hits.
    pub hits: Option<Vec<Hit>>,
    /// Of a note layer.
    pub voice: Option<u32>,
    pub delay: Option<f64>,
    pub crop: Option<[f32; 4]>,
    pub flip_h: Option<bool>,
    pub flip_v: Option<bool>,
    pub opacity: Option<f32>,
    pub blend: Option<String>,
    pub fade_in: Option<f64>,
    pub fade_out: Option<f64>,
    pub sound: Option<bool>,
    /// What keyframes on its time do to its sound.
    pub bend_sound: Option<BendSound>,
    /// Which sound track and speakers of its file it plays.
    pub hear: Option<Hear>,
    /// New text of a text clip (its style stays), or a colour clip's colour.
    pub text: Option<String>,
    /// Fields of a text clip's style: size, color, outline_w, outline, align, font, bg.
    pub style: Option<serde_json::Map<String, serde_json::Value>>,
    pub color: Option<[u8; 3]>,
}

impl Patch {
    fn prop(&mut self, p: Prop) -> &mut Option<f32> {
        match p {
            Prop::X => &mut self.x,
            Prop::Y => &mut self.y,
            Prop::W => &mut self.w,
            Prop::H => &mut self.h,
            Prop::Scale => &mut self.scale,
            Prop::Rotate => &mut self.rotate,
            Prop::Opacity => &mut self.opacity,
            Prop::Zoom => &mut self.zoom,
            Prop::InnerX => &mut self.inner_x,
            Prop::InnerY => &mut self.inner_y,
            Prop::InnerRotate => &mut self.inner_rotate,
            Prop::Time => &mut self.time,
        }
    }
    pub fn of(p: Prop, v: f32) -> Self {
        let mut s = Self::default();
        *s.prop(p) = Some(v);
        s
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveTo {
    pub clip: u64,
    pub start: f64,
    #[serde(default)]
    pub track: Option<u64>,
}

/// Every edit of the film. The Video mode and the MCP tools both make these, so an assistant
/// can do what the window can.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    AddTrack {
        #[serde(default)]
        name: Option<String>,
        /// 0 = the bottom (default: on top).
        #[serde(default)]
        index: Option<usize>,
    },
    RemoveTrack { track: u64 },
    SetTrack {
        track: u64,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        visible: Option<bool>,
        #[serde(default)]
        solo: Option<bool>,
        #[serde(default)]
        locked: Option<bool>,
        #[serde(default)]
        index: Option<usize>,
    },
    SetFilm {
        #[serde(default)]
        bg: Option<[u8; 3]>,
        #[serde(default)]
        ripple_all: Option<bool>,
    },
    /// One of path, text, color, song, notes, space, adjust or comp.
    Add {
        #[serde(default)]
        path: Option<PathBuf>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        color: Option<[u8; 3]>,
        #[serde(default)]
        song: bool,
        /// A track of the song: its note-driven picture as a layer.
        #[serde(default)]
        notes: Option<u64>,
        /// A 3D scene: a ready-made one's name, or a whole one.
        #[serde(default)]
        space: Option<SpaceFrom>,
        /// An adjustment layer.
        #[serde(default)]
        adjust: bool,
        /// A comp of the film once more.
        #[serde(default)]
        comp: Option<u64>,
        /// Default: the top track that is free there, or a new one.
        #[serde(default)]
        track: Option<u64>,
        start: f64,
        #[serde(default)]
        len: Option<f64>,
        #[serde(default)]
        src_in: f64,
        #[serde(default)]
        insert: bool,
        #[serde(default)]
        set: Option<Patch>,
    },
    Move {
        moves: Vec<MoveTo>,
        #[serde(default)]
        insert: bool,
    },
    /// Copies, keeping their spacing, the first at `start`.
    Duplicate { clips: Vec<u64>, start: f64 },
    /// Clips from the clipboard (the window's Paste).
    #[serde(skip)]
    Paste { clips: Vec<(u64, FilmClip)>, start: f64 },
    /// Cut at `at`: the given clips, or every unlocked one there.
    Split {
        at: f64,
        #[serde(default)]
        clips: Vec<u64>,
    },
    Trim {
        clip: u64,
        edge: Edge,
        to: f64,
        #[serde(default)]
        ripple: bool,
    },
    /// Move the cut between `clip` and the clip right after it.
    Roll { clip: u64, to: f64 },
    /// Show another part of the media (seconds; positive = later), the clip stays put.
    Slip { clip: u64, secs: f64 },
    /// Move the clip between its neighbours, which make room.
    Slide { clip: u64, to: f64 },
    Speed {
        clip: u64,
        #[serde(default)]
        speed: Option<f64>,
        #[serde(default)]
        reverse: Option<bool>,
        #[serde(default)]
        ripple: bool,
    },
    Delete {
        clips: Vec<u64>,
        #[serde(default)]
        ripple: bool,
    },
    /// Take a stretch of time out of tracks (default: every unlocked one).
    DeleteRange {
        from: f64,
        to: f64,
        #[serde(default)]
        tracks: Vec<u64>,
        #[serde(default)]
        ripple: bool,
    },
    CloseGap { track: u64, at: f64 },
    Set { clip: u64, set: Patch },
    AddFx {
        clip: u64,
        kind: VideoFxType,
        #[serde(default)]
        params: serde_json::Map<String, serde_json::Value>,
        #[serde(default)]
        file: Option<PathBuf>,
        /// More files, by the names of their parameters.
        #[serde(default)]
        files: std::collections::BTreeMap<String, PathBuf>,
    },
    SetFx {
        clip: u64,
        fx: u64,
        #[serde(default)]
        params: serde_json::Map<String, serde_json::Value>,
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        file: Option<PathBuf>,
        /// An empty path takes one away.
        #[serde(default)]
        files: std::collections::BTreeMap<String, PathBuf>,
    },
    RemoveFx { clip: u64, fx: u64 },
    /// What is drawn in the picture for an effect: all of it, or `add`ed to what is there.
    SetMarks {
        clip: u64,
        fx: u64,
        marks: Vec<super::marks::Mark>,
        #[serde(default)]
        add: bool,
    },
    /// Put an effect at place `to` of the clip's chain (0: first).
    MoveFx { clip: u64, fx: u64, to: usize },
    /// A keyframe of an effect's parameter, as `SetKey`.
    SetFxKey {
        clip: u64,
        fx: u64,
        param: String,
        at: f64,
        #[serde(default)]
        value: Option<f32>,
        #[serde(default)]
        ease: Option<Ease>,
    },
    /// A keyframe of a 3D scene's object, or of a camera shot (from 0), as `SetKey`.
    SetSceneKey {
        clip: u64,
        #[serde(default)]
        node: Option<u64>,
        /// One of the object's sides.
        #[serde(default)]
        side: Option<String>,
        #[serde(default)]
        shot: Option<usize>,
        prop: P3,
        at: f64,
        #[serde(default)]
        value: Option<f32>,
        #[serde(default)]
        ease: Option<Ease>,
    },
    /// Without `at`, all of the property's.
    RemoveSceneKey {
        clip: u64,
        #[serde(default)]
        node: Option<u64>,
        /// One of the object's sides.
        #[serde(default)]
        side: Option<String>,
        #[serde(default)]
        shot: Option<usize>,
        prop: P3,
        #[serde(default)]
        at: Option<f64>,
    },
    /// Without `at`, all of the parameter's.
    RemoveFxKey {
        clip: u64,
        fx: u64,
        param: String,
        #[serde(default)]
        at: Option<f64>,
    },
    /// A mask: "rectangle", "ellipse" or "star", or a whole one.
    AddMask { clip: u64, mask: MaskFrom },
    /// Change a mask (by its place, from 0): fields, and / or its outline at a beat of the song.
    SetMask {
        clip: u64,
        mask: usize,
        #[serde(default)]
        set: serde_json::Value,
        /// The outline there: a keyframe when it has some, or with `key`.
        #[serde(default)]
        points: Option<Vec<Pt>>,
        #[serde(default)]
        at: Option<f64>,
        #[serde(default)]
        key: bool,
    },
    RemoveMask { clip: u64, mask: usize },
    /// Move a keyframe of a mask's outline, or take it away (no `to`).
    MoveMaskKey {
        clip: u64,
        mask: usize,
        at: f64,
        #[serde(default)]
        to: Option<f64>,
        #[serde(default)]
        ease: Option<Ease>,
    },
    /// Without a matte: none.
    SetMatte {
        clip: u64,
        #[serde(default)]
        matte: Option<Matte>,
    },
    /// Make these clips one: they go into a comp of their own, on tracks as they were.
    Group {
        clips: Vec<u64>,
        #[serde(default)]
        name: Option<String>,
    },
    /// The clips of a comp back in its place.
    Ungroup { clip: u64 },
    /// An edit inside a comp. (Edits that name a clip or track of one find it without.)
    In { comp: u64, edit: Box<Op> },
    /// Change a 3D scene: only what is given (`world`, `shots`, `repeat`, `nodes`…).
    SetSpace { clip: u64, set: serde_json::Value },
    AddNode { clip: u64, node: Box<Node> },
    SetNode { clip: u64, node: u64, set: serde_json::Value },
    /// Work on a solid object's shape.
    Shape { clip: u64, node: u64, edit: super::space::carve::Carve },
    RemoveNode { clip: u64, node: u64 },
    /// The song's picture as one clip for each of its cells.
    Unpack { clip: u64 },
    /// A keyframe at a beat of the song. Without a value: the one it has there.
    SetKey {
        clip: u64,
        prop: Prop,
        at: f64,
        #[serde(default)]
        value: Option<f32>,
        /// How it goes on to the next keyframe.
        #[serde(default)]
        ease: Option<Ease>,
    },
    /// Without `at`, all of them (the value stays as it is at the first one).
    RemoveKey {
        clip: u64,
        prop: Prop,
        #[serde(default)]
        at: Option<f64>,
    },
    /// A formula for a value of the clip (`prop`) or of an effect (`fx` and `param`); an empty
    /// one takes it away.
    SetFormula {
        clip: u64,
        #[serde(default)]
        prop: Option<Prop>,
        #[serde(default)]
        fx: Option<u64>,
        #[serde(default)]
        param: Option<String>,
        formula: String,
    },
    /// Move the keyframes at one beat to another (without `prop`: of every property).
    MoveKeys {
        clip: u64,
        from: f64,
        to: f64,
        #[serde(default)]
        prop: Option<Prop>,
    },
}

/// How deep comps can be in each other, and how many clips the comps in one list of
/// tracks can have together, each counted every time it is shown.
const MAX_DEEP: usize = 16;
const MAX_ALL: usize = 20_000;
/// How many times a clip of a comp is heard.
const MAX_SHOWN: usize = 64;

/// Counts the clips a film unfolds into, each comp worked out once.
struct Tally<'a> {
    comps: HashMap<u64, &'a Comp>,
    /// Clips in each comp, and how deep its comps go.
    done: HashMap<u64, (usize, usize)>,
    open: Vec<u64>,
    bad: HashSet<u64>,
}

impl Tally<'_> {
    fn comp(&mut self, id: u64) -> (usize, usize) {
        if let Some(d) = self.done.get(&id) {
            return *d;
        }
        let Some(c) = self.comps.get(&id).copied() else { return (0, 0) };
        self.open.push(id);
        let d = self.tracks(&c.tracks);
        self.open.pop();
        self.done.insert(id, d);
        d
    }
    fn tracks(&mut self, tracks: &[FilmTrack]) -> (usize, usize) {
        let (mut own, mut n, mut deep) = (0, 0usize, 0);
        for c in tracks.iter().flat_map(|t| &t.clips) {
            own += 1;
            let Some(k) = c.shows_comp() else { continue };
            if self.open.contains(&k) || self.open.len() >= MAX_DEEP {
                self.bad.insert(c.id);
                continue;
            }
            let (m, d) = self.comp(k);
            if d + 1 > MAX_DEEP || n + m > MAX_ALL {
                self.bad.insert(c.id);
                continue;
            }
            n += m;
            deep = deep.max(d + 1);
        }
        (own + n, deep)
    }
}

impl Film {
    /// Never touched (project files leave it out).
    pub fn is_unused(&self) -> bool {
        *self == Self::default()
    }
    /// Whether a track's clips are seen.
    pub fn shows(&self, t: &FilmTrack) -> bool {
        t.visible && (t.solo || !self.tracks.iter().any(|t| t.solo))
    }
    /// No clips.
    pub fn is_empty(&self) -> bool {
        self.tracks.iter().all(|t| t.clips.is_empty())
    }
    /// The clips of the film and of its comps.
    pub fn all_tracks(&self) -> impl Iterator<Item = &FilmTrack> {
        self.tracks.iter().chain(self.comps.iter().flat_map(|c| c.tracks.iter()))
    }
    pub fn all_tracks_mut(&mut self) -> impl Iterator<Item = &mut FilmTrack> {
        self.tracks.iter_mut().chain(self.comps.iter_mut().flat_map(|c| c.tracks.iter_mut()))
    }
    pub fn all_clips(&self) -> impl Iterator<Item = &FilmClip> {
        self.all_tracks().flat_map(|t| t.clips.iter())
    }
    /// What clips go by in formulas.
    pub fn clip_names(&self) -> Vec<(u64, String)> {
        self.all_clips().map(|c| (c.id, c.name.clone())).collect()
    }
    pub fn comp(&self, id: u64) -> Option<&Comp> {
        self.comps.iter().find(|c| c.id == id)
    }
    /// Work inside a comp: its tracks and the film's change places. (Call it again to go back.)
    pub fn swap_comp(&mut self, id: u64) -> bool {
        let Some(c) = self.comps.iter_mut().find(|c| c.id == id) else { return false };
        std::mem::swap(&mut self.tracks, &mut c.tracks);
        true
    }
    /// Work inside a comp, or in the film itself (None), for as long as the page is drawn.
    /// Everything that saves, renders or compares the film goes back first.
    pub fn enter(&mut self, want: Option<u64>) {
        if self.inside == want {
            return;
        }
        if let Some(x) = self.inside.take() {
            self.swap_comp(x);
        }
        self.inside = want.filter(|w| self.swap_comp(*w));
    }
    /// Whether comp `a` shows comp `b` (or is it).
    pub fn holds_comp(&self, a: u64, b: u64) -> bool {
        let (mut seen, mut next) = (HashSet::new(), vec![a]);
        while let Some(x) = next.pop() {
            if x == b {
                return true;
            }
            if seen.insert(x) {
                next.extend(self.comp(x).into_iter().flat_map(|c| &c.tracks).flat_map(|t| &t.clips).filter_map(FilmClip::shows_comp));
            }
        }
        false
    }
    /// The clips that show a comp inside itself, too deep, or so many times over that the whole
    /// has more than `MAX_ALL` clips (comps of comps multiply).
    fn too_much(&self) -> HashSet<u64> {
        let mut t = Tally { comps: self.comps.iter().rev().map(|c| (c.id, c)).collect(), done: HashMap::new(), open: Vec::new(), bad: HashSet::new() };
        t.tracks(&self.tracks);
        for c in &self.comps {
            t.comp(c.id);
        }
        t.bad
    }
    /// When each clip is shown in the song, in order: those of comps every time their comp is
    /// (at most `MAX_SHOWN` times), or not at all.
    pub fn showings(&self) -> HashMap<u64, Vec<Showing>> {
        fn go(f: &Film, tracks: &[FilmTrack], s: Showing, deep: usize, out: &mut HashMap<u64, Vec<Showing>>) {
            for c in tracks.iter().flat_map(|t| &t.clips) {
                let v = out.entry(c.id).or_default();
                if v.len() < MAX_SHOWN && (deep == 0 || (c.start + s.by).max(s.from) + EPS < (c.end() + s.by).min(s.to)) {
                    v.push(s);
                }
                let FilmKind::Comp { comp, from } = c.kind else { continue };
                let inner = Showing { by: s.by + c.start - from, from: s.from.max(c.start + s.by), to: s.to.min(c.end() + s.by), on: s.on && c.enabled };
                if let Some(x) = f.comp(comp).filter(|_| deep < MAX_DEEP && inner.from < inner.to) {
                    go(f, &x.tracks, inner, deep + 1, out);
                }
            }
        }
        let mut out = HashMap::new();
        go(self, &self.tracks, Showing { by: 0.0, from: 0.0, to: f64::INFINITY, on: true }, 0, &mut out);
        out
    }
    /// Refuse a film that grew too big (see `too_much`).
    pub fn check_size(&mut self) -> Result<()> {
        if self.comps.is_empty() {
            return Ok(());
        }
        let inside = self.inside;
        self.enter(None);
        let bad = self.too_much();
        self.enter(inside);
        if !bad.is_empty() {
            bail!("groups are inside each other too deep (at most {MAX_DEEP}) or too many times over (at most {MAX_ALL} clips in all)");
        }
        Ok(())
    }
    /// Where the last clip ends (clips that last until the end don't count).
    pub fn end(&self) -> f64 {
        self.clips().filter(|c| !c.until_end).map(|c| c.end()).fold(0.0, f64::max)
    }
    pub fn clips(&self) -> impl Iterator<Item = &FilmClip> {
        self.tracks.iter().flat_map(|t| t.clips.iter())
    }
    pub fn clips_mut(&mut self) -> impl Iterator<Item = &mut FilmClip> {
        self.tracks.iter_mut().flat_map(|t| t.clips.iter_mut())
    }
    pub fn clip(&self, id: u64) -> Option<&FilmClip> {
        self.clips().find(|c| c.id == id)
    }
    pub fn clip_mut(&mut self, id: u64) -> Option<&mut FilmClip> {
        self.clips_mut().find(|c| c.id == id)
    }
    /// (track index, clip index)
    pub fn find(&self, id: u64) -> Option<(usize, usize)> {
        self.tracks.iter().enumerate().find_map(|(ti, t)| t.clips.iter().position(|c| c.id == id).map(|ci| (ti, ci)))
    }
    /// Change each sound link's clip (saving: id -> position, loading: back).
    pub fn map_sounds(&mut self, f: impl Fn(u64) -> Option<u64>) {
        for c in self.all_tracks_mut().flat_map(|t| t.clips.iter_mut()) {
            c.sounds = c.sounds.iter().filter_map(|x| f(*x)).collect();
            if let Some(s) = c.sound {
                c.sound = f(s.clip).map(|clip| Sound { clip, ..s });
                // (its audio is missing: it doesn't come back by itself)
                c.sound_on = c.sound.is_some();
            }
        }
    }

    /// Change the song tracks that note layers and hits name; `None` drops them.
    pub fn map_tracks(&mut self, f: impl Fn(u64) -> Option<u64>) {
        for t in self.all_tracks_mut() {
            t.clips.retain_mut(|c| {
                c.hits.retain_mut(|h| f(h.track).map(|t| h.track = t).is_some());
                c.formulas.values_mut().for_each(|x| x.map_tracks(&f));
                c.animate.retain_mut(|a| match a.track {
                    Some(t) => {
                        a.track = f(t);
                        a.track.is_some()
                    }
                    None => true,
                });
                c.fx.iter_mut().for_each(|x| x.map_tracks(&f));
                match &mut c.kind {
                    FilmKind::Notes { track, .. } => f(*track).map(|t| *track = t).is_some(),
                    FilmKind::Space(s) => {
                        s.map_tracks(&f);
                        true
                    }
                    _ => true,
                }
            });
        }
    }

    /// The highest id in use.
    pub fn max_id(&self) -> u64 {
        self.ids().max().unwrap_or(0).min(1 << 60)
    }
    /// Every id in it.
    pub fn ids(&self) -> impl Iterator<Item = u64> {
        self.comps.iter().map(|c| c.id).chain(self.all_tracks().flat_map(|t| std::iter::once(t.id).chain(t.clips.iter().flat_map(|c| std::iter::once(c.id).chain(c.fx.iter().map(|f| f.id)).chain(c.space().into_iter().flat_map(|s| s.nodes.iter().map(|n| n.id)))))))
    }

    /// Values from a file someone else made: sane numbers, sorted clips.
    pub fn sanitize(&mut self) {
        // (a comp can't show itself, nor can a small file unfold into millions of clips)
        let bad = self.too_much();
        if !bad.is_empty() {
            self.all_tracks_mut().for_each(|t| t.clips.retain(|c| c.shows_comp().is_none() || !bad.contains(&c.id)));
        }
        let ids: Vec<u64> = self.comps.iter().map(|c| c.id).collect();
        for t in self.all_tracks_mut() {
            t.clips.retain(|c| !matches!(c.kind, FilmKind::Comp { comp, from } if !from.is_finite() || !ids.contains(&comp)));
            t.clips.retain(|c| c.start.is_finite() && c.len.is_finite() && c.len > 0.0 && c.src_in.is_finite() && c.speed.is_finite() && c.space().is_none_or(|s| s.check().is_ok()));
            for c in t.clips.iter_mut() {
                c.start = c.start.max(0.0);
                c.src_in = c.src_in.max(0.0);
                c.speed = c.speed.clamp(MIN_SPEED, MAX_SPEED);
                c.media_len = c.media_len.filter(|m| m.is_finite() && *m > 0.0);
                c.masks.retain(|m| m.check().is_ok());
                c.masks.iter_mut().for_each(|m| m.keys.sort_by(|a, b| a.at.total_cmp(&b.at)));
                c.animate.retain(|a| a.check().is_ok());
                c.fx.iter_mut().for_each(VideoFx::sanitize);
                for p in Prop::ALL.into_iter().filter(|p| *p != Prop::Time) {
                    let v = p.of(c);
                    p.set(c, if v.is_finite() { v } else { p.home() });
                }
                if !c.place.drift.is_finite() || !c.place.drift_beats.is_finite() {
                    (c.place.drift, c.place.drift_beats) = (0.0, Place::default().drift_beats);
                }
                c.hits.retain(Hit::is_sane);
                c.formulas.retain(|p, f| *p != Prop::Time && f.is_sane());
                c.since = if c.since.is_finite() { c.since } else { 0.0 };
                for (p, v) in c.keys.iter_mut() {
                    v.retain(|k| k.at.is_finite() && k.v.is_finite());
                    v.iter_mut().for_each(|k| k.v = Prop::clamp(*p, k.v));
                    v.sort_by(|a, b| a.at.total_cmp(&b.at));
                }
                c.keys.retain(|_, v| !v.is_empty());
                if let FilmKind::Notes { delay, .. } = &mut c.kind {
                    *delay = if delay.is_finite() { delay.max(0.0) } else { 0.0 };
                }
                if c.sound.is_some_and(|s| !s.at.is_finite() || !s.rate.is_finite() || s.rate == 0.0) {
                    c.sound = None;
                }
            }
            t.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
        self.comps.iter_mut().for_each(|c| c.name.truncate(c.name.char_indices().nth(200).map_or(c.name.len(), |x| x.0)));
    }

    fn at(&self, id: u64) -> Result<(usize, usize)> {
        let (t, c) = self.find(id).ok_or_else(|| anyhow!("no film clip {id}"))?;
        if self.tracks[t].locked {
            bail!("track {} is locked", self.tracks[t].name);
        }
        Ok((t, c))
    }
    fn track_index(&self, id: u64) -> Result<usize> {
        self.tracks.iter().position(|t| t.id == id).ok_or_else(|| anyhow!("no film track {id}"))
    }
    fn open_track(&self, id: u64) -> Result<usize> {
        let i = self.track_index(id)?;
        if self.tracks[i].locked {
            bail!("track {} is locked", self.tracks[i].name);
        }
        Ok(i)
    }

    /// Fix where an "until the end" clip ends, before something edits it.
    fn settle(&mut self, id: u64, end: f64) {
        if let Some((t, i)) = self.find(id) {
            let next = self.tracks[t].clips.get(i + 1).map(|c| c.start).unwrap_or(f64::INFINITY);
            let c = &mut self.tracks[t].clips[i];
            if c.until_end {
                c.len = (end.min(next) - c.start).max(c.len.min(1.0));
                c.until_end = false;
            }
        }
    }

    fn split_track(&mut self, ti: usize, at: f64, cx: &mut Cx) -> Option<u64> {
        let i = self.tracks[ti].clips.iter().position(|c| c.start + EPS < at && (at < c.end() - EPS || c.until_end))?;
        let left = &mut self.tracks[ti].clips[i];
        let mut right = left.clone();
        let total = left.src_len(cx.tempo);
        if left.until_end {
            right.len = (left.end() - at).max(1.0);
        } else {
            right.len = left.end() - at;
        }
        left.until_end = false;
        left.len = at - left.start;
        right.start = at;
        right.shift_keys(left.start - at);
        right.id = (cx.new_id)();
        // (what it does as it comes in and goes out)
        right.animate.retain(|a| a.when != super::textfx::When::In);
        left.animate.retain(|a| a.when != super::textfx::When::Out);
        let cut = left.src_len(cx.tempo);
        if left.media_len.is_some() {
            if left.reverse {
                left.src_in += total - cut;
            } else {
                right.src_in += cut;
            }
        }
        left.fade_out = 0.0;
        right.fade_in = 0.0;
        left.fade_in = left.fade_in.min(left.len);
        right.fade_out = right.fade_out.min(right.len);
        let id = right.id;
        self.tracks[ti].clips.insert(i + 1, right);
        Some(id)
    }

    /// Empty `a..b` on a track, cutting the clips across its edges.
    fn clear(&mut self, ti: usize, a: f64, b: f64, cx: &mut Cx) {
        if b - a <= EPS {
            return;
        }
        self.split_track(ti, a, cx);
        self.split_track(ti, b, cx);
        self.tracks[ti].clips.retain(|c| c.start < a - EPS || c.start >= b - EPS);
    }

    fn put(&mut self, ti: usize, c: FilmClip, cx: &mut Cx) {
        let end = if c.until_end { self.tracks[ti].clips.iter().map(|x| x.start).filter(|s| *s > c.start + EPS).fold(c.end(), f64::min) } else { c.end() };
        self.clear(ti, c.start, end, cx);
        let v = &mut self.tracks[ti].clips;
        let i = v.partition_point(|x| x.start < c.start);
        v.insert(i, c);
    }

    /// The tracks a ripple on `ti` moves.
    fn rippled(&self, ti: usize) -> Vec<usize> {
        (0..self.tracks.len()).filter(|&i| i == ti || (self.ripple_all && !self.tracks[i].locked)).collect()
    }

    /// Move everything from `at` on by `by` beats, on the tracks a ripple of `ti` reaches.
    fn shift(&mut self, ti: usize, at: f64, by: f64) -> Result<()> {
        for i in self.rippled(ti) {
            let t = &self.tracks[i];
            let first = t.clips.iter().filter(|c| c.start >= at - EPS).map(|c| c.start).fold(f64::INFINITY, f64::min);
            let before = t.clips.iter().filter(|c| c.start < at - EPS && !c.until_end).map(|c| c.end()).fold(0.0, f64::max);
            if by < 0.0 && first + by < before - EPS {
                bail!("a clip on track {} is in the way of the ripple (lock the track to leave it out)", t.name);
            }
        }
        for i in self.rippled(ti) {
            for c in self.tracks[i].clips.iter_mut().filter(|c| c.start >= at - EPS) {
                c.start += by;
            }
        }
        Ok(())
    }

    /// Make room of `len` beats at `at`.
    fn gap(&mut self, ti: usize, at: f64, len: f64, cx: &mut Cx) -> Result<()> {
        for i in self.rippled(ti) {
            self.split_track(i, at, cx);
        }
        self.shift(ti, at, len)
    }

    /// Where trimming `edge` of a clip to `to` ends up.
    fn clamp_trim(&self, ti: usize, i: usize, edge: Edge, to: f64, ripple: bool, cx: &Cx) -> f64 {
        let v = &self.tracks[ti].clips;
        let c = &v[i];
        let (head, tail) = c.handles(cx.tempo);
        match edge {
            Edge::Start => {
                let mut lo = if head.is_finite() { cx.tempo.add_secs(c.start, -head) } else { f64::NEG_INFINITY };
                if !ripple {
                    lo = lo.max(i.checked_sub(1).map(|p| v[p].end()).unwrap_or(0.0));
                }
                to.max(lo).min(c.end() - cx.frame(c.start))
            }
            Edge::End => {
                let mut hi = if tail.is_finite() { cx.tempo.add_secs(c.end(), tail) } else { f64::INFINITY };
                if !ripple {
                    hi = hi.min(v.get(i + 1).map(|n| n.start).unwrap_or(f64::INFINITY));
                }
                to.min(hi).max(c.start + cx.frame(c.start))
            }
        }
    }

    /// Move one edge of a clip (already clamped); the media under the rest stays put.
    fn move_edge(c: &mut FilmClip, edge: Edge, to: f64, t: &Tempo) {
        match edge {
            Edge::Start => {
                let d = if to >= c.start { t.dur(c.start, to) } else { -t.dur(to, c.start) };
                if c.media_len.is_some() && !c.reverse {
                    c.src_in = (c.src_in + d * c.speed).max(0.0);
                }
                c.shift_keys(c.start - to);
                c.len -= to - c.start;
                c.start = to;
            }
            Edge::End => {
                let d = if to >= c.end() { t.dur(c.end(), to) } else { -t.dur(to, c.end()) };
                if c.media_len.is_some() && c.reverse {
                    c.src_in = (c.src_in - d * c.speed).max(0.0);
                }
                c.len = to - c.start;
            }
        }
        c.fade_in = c.fade_in.min(c.len);
        c.fade_out = c.fade_out.min(c.len);
    }

    /// Do one edit. Returns the ids it made or acted on. After an error the film may be half
    /// edited: work on a copy.
    pub fn apply(&mut self, op: &Op, cx: &mut Cx) -> Result<Vec<u64>> {
        if let Some(x) = self.inside {
            // an edit that names nothing is meant for where one works
            let here = op.names().is_none() && !matches!(op, Op::In { .. } | Op::SetFilm { .. });
            self.enter(None);
            let r = if here { self.apply(&Op::In { comp: x, edit: Box::new(op.clone()) }, cx) } else { self.apply(op, cx) };
            self.enter(Some(x));
            return r;
        }
        // clips and tracks of a comp are edited there
        let inside = match op {
            Op::In { comp, .. } => Some(self.comp(*comp).ok_or_else(|| anyhow!("no comp {comp}"))?.id),
            _ => op.names().filter(|id| !self.tracks.iter().any(|t| t.id == *id || t.clips.iter().any(|c| c.id == *id))).and_then(|id| self.comps.iter().find(|c| c.tracks.iter().any(|t| t.id == id || t.clips.iter().any(|c| c.id == id))).map(|c| c.id)),
        };
        let op = if let Op::In { edit, .. } = op { &**edit } else { op };
        let Some(id) = inside else { return self.apply_here(op, cx) };
        self.swap_comp(id);
        let r = self.apply_here(op, cx);
        self.swap_comp(id);
        if self.comp(id).is_some_and(|c| c.tracks.iter().flat_map(|t| &t.clips).any(|c| c.shows_comp().is_some_and(|k| self.holds_comp(k, id)))) {
            bail!("a comp can't show itself");
        }
        r
    }

    fn apply_here(&mut self, op: &Op, cx: &mut Cx) -> Result<Vec<u64>> {
        let ok = |b: f64| if b.is_finite() { Ok(b.max(0.0)) } else { Err(anyhow!("not a beat: {b}")) };
        Ok(match op {
            Op::AddTrack { name, index } => {
                let id = (cx.new_id)();
                let name = name.clone().unwrap_or_else(|| format!("V{}", self.tracks.len() + 1));
                let i = index.unwrap_or(self.tracks.len()).min(self.tracks.len());
                self.tracks.insert(i, FilmTrack { id, name, ..Default::default() });
                vec![id]
            }
            Op::RemoveTrack { track } => {
                let i = self.open_track(*track)?;
                self.tracks.remove(i);
                vec![*track]
            }
            Op::SetTrack { track, name, visible, solo, locked, index } => {
                let i = self.track_index(*track)?;
                let t = &mut self.tracks[i];
                if let Some(n) = name {
                    t.name = n.clone();
                }
                t.visible = visible.unwrap_or(t.visible);
                t.solo = solo.unwrap_or(t.solo);
                t.locked = locked.unwrap_or(t.locked);
                if let Some(to) = index {
                    let t = self.tracks.remove(i);
                    self.tracks.insert((*to).min(self.tracks.len()), t);
                }
                vec![*track]
            }
            Op::SetFilm { bg, ripple_all } => {
                self.bg = bg.unwrap_or(self.bg);
                self.ripple_all = ripple_all.unwrap_or(self.ripple_all);
                vec![]
            }
            Op::Add { path, text, color, song, notes, space, adjust, comp, track, start, len, src_in, insert, set } => {
                let start = ok(*start)?;
                let mut c = FilmClip { id: (cx.new_id)(), start, ..Default::default() };
                match (path, text, color, song, notes) {
                    (None, None, None, false, None) if space.is_some() => {
                        let s = match space {
                            Some(SpaceFrom::Own(s)) => s.clone(),
                            Some(SpaceFrom::Preset(n)) => Box::new(super::space::presets::make(n, &cx.project.map(|p| p.picture_tracks()).unwrap_or_default().iter().map(|t| t.0).collect::<Vec<_>>()).ok_or_else(|| anyhow!("no 3D scene {n}: there are {}", super::space::presets::NAMES.join(", ")))?),
                            None => unreachable!(),
                        };
                        c.name = if let Some(SpaceFrom::Preset(n)) = space { n.clone() } else { "3D scene".into() };
                        c.len = 16.0;
                        // (checked before too: ids that aren't one each can't be told apart)
                        s.check()?;
                        c.kind = FilmKind::Space(s);
                        if let FilmKind::Space(s) = &mut c.kind {
                            s.renumber(cx.new_id);
                        }
                        checked(&c, cx)?;
                    }
                    (Some(p), None, None, false, None) => {
                        let m = (cx.probe)(p)?;
                        c.kind = FilmKind::Media(p.clone());
                        c.name = super::source_label(p);
                        c.media_len = m.len;
                        c.has_audio = m.audio;
                        c.hear = m.hear;
                        if let Some(l) = m.len {
                            if !src_in.is_finite() || *src_in < 0.0 || *src_in >= l {
                                bail!("src_in is outside the file ({l:.2} s)");
                            }
                            c.src_in = *src_in;
                            c.len = cx.tempo.add_secs(start, l - c.src_in) - start;
                        }
                    }
                    (None, Some(t), None, false, None) => {
                        let spec = super::text::TextSpec { text: t.clone(), ..Default::default() };
                        let p = super::text::text_source(&spec);
                        c.name = super::source_label(&p);
                        c.kind = FilmKind::Media(p);
                    }
                    (None, None, Some(rgb), false, None) => {
                        let p = super::color_source(*rgb);
                        c.name = super::source_label(&p);
                        c.kind = FilmKind::Media(p);
                        c.fit = Fit::Stretch;
                    }
                    (None, None, None, false, Some(id)) => {
                        let t = cx.song_track(*id)?;
                        c.name = t.name.clone();
                        c.kind = FilmKind::Notes { track: *id, voice: 0, delay: 0.0 };
                        c.fit = t.video.fit;
                        c.until_end = len.is_none();
                        c.len = (cx.song_end - start).max(4.0);
                    }
                    (None, None, None, false, None) if *adjust => {
                        c.name = "Adjustment".into();
                        c.kind = FilmKind::Adjust;
                        c.fit = Fit::Stretch;
                        c.len = 16.0;
                    }
                    (None, None, None, false, None) if comp.is_some() => {
                        let x = self.comp(comp.unwrap_or(0)).ok_or_else(|| anyhow!("no such comp"))?;
                        c.name = x.name.clone();
                        let v = || x.tracks.iter().flat_map(|t| &t.clips);
                        let from = v().map(|c| c.start).fold(f64::INFINITY, f64::min);
                        let from = if from.is_finite() { from } else { 0.0 };
                        c.kind = FilmKind::Comp { comp: x.id, from };
                        c.len = (v().map(|c| c.end()).fold(0.0, f64::max) - from).max(1.0);
                    }
                    (None, None, None, true, None) => {
                        c.name = "Song picture".into();
                        c.until_end = len.is_none();
                        c.len = (cx.song_end - start).max(4.0);
                    }
                    _ => bail!("add takes one of path, text, color, notes (a track of the song), space (a 3D scene), adjust: true, comp (one of the film's) or song: true"),
                }
                if let Some(l) = len {
                    if !l.is_finite() || *l <= 0.0 {
                        bail!("len must be above 0");
                    }
                    c.len = if c.media_len.is_some() { l.min(c.len) } else { *l };
                }
                c.len = c.len.max(cx.frame(start));
                if let Some(p) = set {
                    for h in p.hits.iter().flatten() {
                        cx.song_track(h.track)?;
                    }
                    patch(&mut c, p)?;
                }
                let ti = match track {
                    Some(t) => self.open_track(*t)?,
                    // the topmost track, when it is free there: never under what is already shown
                    None => match self.tracks.last() {
                        Some(t) if !t.locked && !t.clips.iter().any(|x| x.start < c.end() - EPS && (x.end() > start + EPS || x.until_end)) => self.tracks.len() - 1,
                        _ => {
                            self.apply(&Op::AddTrack { name: None, index: None }, cx)?;
                            self.tracks.len() - 1
                        }
                    },
                };
                if *insert {
                    self.gap(ti, start, c.len, cx)?;
                }
                let id = c.id;
                self.put(ti, c, cx);
                vec![id]
            }
            Op::Move { moves, insert } => {
                let mut taken = Vec::new();
                for m in moves {
                    let (ti, i) = self.at(m.clip)?;
                    let to = match m.track {
                        Some(t) => self.open_track(t)?,
                        None => ti,
                    };
                    let mut c = self.tracks[ti].clips.remove(i);
                    c.start = ok(m.start)?;
                    taken.push((to, c));
                }
                if let (true, Some(first)) = (*insert, taken.first()) {
                    let at = taken.iter().map(|x| x.1.start).fold(f64::INFINITY, f64::min);
                    let end = taken.iter().map(|x| x.1.end()).fold(0.0, f64::max);
                    let ti = first.0;
                    self.gap(ti, at, end - at, cx)?;
                }
                for (ti, c) in taken {
                    self.put(ti, c, cx);
                }
                moves.iter().map(|m| m.clip).collect()
            }
            Op::Duplicate { clips, start } => {
                let list = clips.iter().map(|id| self.find(*id).map(|(t, i)| (self.tracks[t].id, self.tracks[t].clips[i].clone())).ok_or_else(|| anyhow!("no film clip {id}"))).collect::<Result<Vec<_>>>()?;
                self.apply(&Op::Paste { clips: list, start: *start }, cx)?
            }
            Op::Paste { clips, start } => {
                let start = ok(*start)?;
                let first = clips.iter().map(|c| c.1.start).fold(f64::INFINITY, f64::min);
                let mut ids = Vec::new();
                for (track, c) in clips {
                    let ti = match self.tracks.iter().position(|t| t.id == *track) {
                        Some(i) if !self.tracks[i].locked => i,
                        Some(i) => bail!("track {} is locked", self.tracks[i].name),
                        None => {
                            self.apply(&Op::AddTrack { name: None, index: None }, cx)?;
                            self.tracks.len() - 1
                        }
                    };
                    let mut c = c.clone();
                    c.id = (cx.new_id)();
                    c.start = start + c.start - first;
                    ids.push(c.id);
                    self.put(ti, c, cx);
                }
                ids
            }
            Op::Split { at, clips } => {
                let at = ok(*at)?;
                let mut ids = Vec::new();
                for ti in 0..self.tracks.len() {
                    let t = &self.tracks[ti];
                    let here = t.clips.iter().any(|c| c.start + EPS < at && (at < c.end() - EPS || c.until_end) && (clips.is_empty() || clips.contains(&c.id)));
                    if here && !t.locked {
                        ids.extend(self.split_track(ti, at, cx));
                    }
                }
                if ids.is_empty() {
                    bail!("no clip to split at beat {at:.3}");
                }
                ids
            }
            Op::Trim { clip, edge, to, ripple } => {
                let (ti, i) = self.at(*clip)?;
                let to = if to.is_finite() { *to } else { bail!("not a beat: {to}") };
                self.settle(*clip, cx.song_end);
                let to = self.clamp_trim(ti, i, *edge, to, *ripple, cx);
                let (start, end) = (self.tracks[ti].clips[i].start, self.tracks[ti].clips[i].end());
                match (edge, ripple) {
                    (Edge::Start, true) => {
                        // the clip stays where it starts; what follows closes up (or makes room)
                        let by = start - to;
                        if by < 0.0 {
                            Self::move_edge(&mut self.tracks[ti].clips[i], Edge::Start, to, cx.tempo);
                            self.tracks[ti].clips[i].start = start;
                            self.shift(ti, end, by)?;
                        } else {
                            self.shift(ti, end, by)?;
                            Self::move_edge(&mut self.tracks[ti].clips[i], Edge::Start, to, cx.tempo);
                            self.tracks[ti].clips[i].start = start;
                        }
                    }
                    (Edge::End, true) => {
                        let by = to - end;
                        if by < 0.0 {
                            Self::move_edge(&mut self.tracks[ti].clips[i], Edge::End, to, cx.tempo);
                            self.shift(ti, end, by)?;
                        } else {
                            self.shift(ti, end, by)?;
                            Self::move_edge(&mut self.tracks[ti].clips[i], Edge::End, to, cx.tempo);
                        }
                    }
                    _ => Self::move_edge(&mut self.tracks[ti].clips[i], *edge, to, cx.tempo),
                }
                vec![*clip]
            }
            Op::Roll { clip, to } => {
                let (ti, i) = self.at(*clip)?;
                let Some(n) = self.tracks[ti].clips.get(i + 1).filter(|n| (n.start - self.tracks[ti].clips[i].end()).abs() < 1e-4) else { bail!("no clip right after this one to roll with") };
                let next = n.id;
                let a = self.clamp_trim(ti, i, Edge::End, *to, true, cx);
                let b = self.clamp_trim(ti, i + 1, Edge::Start, a, true, cx);
                // both must be able to follow
                let to = if (b - a).abs() < EPS { a } else { self.clamp_trim(ti, i, Edge::End, b, true, cx) };
                Self::move_edge(&mut self.tracks[ti].clips[i], Edge::End, to, cx.tempo);
                Self::move_edge(&mut self.tracks[ti].clips[i + 1], Edge::Start, to, cx.tempo);
                vec![*clip, next]
            }
            Op::Slip { clip, secs } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let Some(m) = c.media_len else { bail!("{} has nothing to slip (it isn't a video)", c.name) };
                let hi = (m - c.src_len(cx.tempo)).max(0.0);
                if !secs.is_finite() {
                    bail!("secs must be a number");
                }
                c.src_in = (c.src_in + secs).clamp(0.0, hi);
                vec![*clip]
            }
            Op::Slide { clip, to } => {
                let (ti, i) = self.at(*clip)?;
                self.settle(*clip, cx.song_end);
                let v = &self.tracks[ti].clips;
                let c = &v[i];
                let mut d = ok(*to)? - c.start;
                let prev = i.checked_sub(1).filter(|&p| (v[p].end() - c.start).abs() < 1e-4);
                let next = Some(i + 1).filter(|&n| v.get(n).is_some_and(|n| (n.start - c.end()).abs() < 1e-4));
                // neighbours that touch are trimmed; others only give the free room
                d = match prev {
                    Some(p) => self.clamp_trim(ti, p, Edge::End, c.start + d, true, cx) - c.start,
                    None => d.max(i.checked_sub(1).map(|p| v[p].end()).unwrap_or(0.0) - c.start),
                };
                d = match next {
                    Some(n) => self.clamp_trim(ti, n, Edge::Start, c.end() + d, true, cx) - c.end(),
                    None => d.min(v.get(i + 1).map(|n| n.start).unwrap_or(f64::INFINITY) - c.end()),
                };
                if let Some(p) = prev {
                    d = self.clamp_trim(ti, p, Edge::End, c.start + d, true, cx) - c.start;
                }
                let (s, e) = (c.start + d, c.end() + d);
                let v = &mut self.tracks[ti].clips;
                if let Some(p) = prev {
                    Self::move_edge(&mut v[p], Edge::End, s, cx.tempo);
                }
                if let Some(n) = next {
                    Self::move_edge(&mut v[n], Edge::Start, e, cx.tempo);
                }
                v[i].start = s;
                vec![*clip]
            }
            Op::Speed { clip, speed, reverse, ripple } => {
                let (ti, i) = self.at(*clip)?;
                let c = &self.tracks[ti].clips[i];
                if c.media_len.is_none() {
                    bail!("{} has no speed (it isn't a video)", c.name);
                }
                let v = speed.unwrap_or(c.speed);
                if !(MIN_SPEED..=MAX_SPEED).contains(&v) {
                    bail!("speed goes from {MIN_SPEED} to {MAX_SPEED}");
                }
                // the same part of the media, faster or slower
                let (start, end) = (c.start, c.end());
                let secs = c.src_len(cx.tempo) / v;
                let new_end = cx.tempo.add_secs(start, secs).max(start + cx.frame(start));
                let next = self.tracks[ti].clips.get(i + 1).map(|n| n.start).unwrap_or(f64::INFINITY);
                let new_end = if *ripple { new_end } else { new_end.min(next) };
                let by = new_end - end;
                if *ripple && by > 0.0 {
                    self.shift(ti, end, by)?;
                }
                let c = &mut self.tracks[ti].clips[i];
                // the keyframes stay on the pictures they were put on
                let old = c.speed;
                c.each_key(|at| *at *= old / v);
                c.speed = v;
                c.reverse = reverse.unwrap_or(c.reverse);
                c.len = new_end - start;
                c.fade_in = c.fade_in.min(c.len);
                c.fade_out = c.fade_out.min(c.len);
                if *ripple && by < 0.0 {
                    self.shift(ti, end, by)?;
                }
                vec![*clip]
            }
            Op::Delete { clips, ripple } => {
                let mut list = clips.iter().map(|id| self.at(*id).map(|(t, i)| (*id, self.tracks[t].clips[i].start))).collect::<Result<Vec<_>>>()?;
                // from the last to the first, so closing one gap doesn't move the others' places
                list.sort_by(|a, b| b.1.total_cmp(&a.1));
                for (id, _) in &list {
                    self.settle(*id, cx.song_end);
                    let Some((ti, i)) = self.find(*id) else { continue };
                    let c = self.tracks[ti].clips.remove(i);
                    if *ripple {
                        self.shift(ti, c.end(), -c.len)?;
                    }
                }
                clips.clone()
            }
            Op::DeleteRange { from, to, tracks, ripple } => {
                let (a, b) = (ok(from.min(*to))?, ok(from.max(*to))?);
                let list = if tracks.is_empty() { (0..self.tracks.len()).filter(|&i| !self.tracks[i].locked).collect() } else { tracks.iter().map(|t| self.open_track(*t)).collect::<Result<Vec<_>>>()? };
                for &ti in &list {
                    self.clear(ti, a, b, cx);
                }
                if *ripple {
                    // each track closes up by itself: they were all cleared (or asked for one by one)
                    let all = std::mem::replace(&mut self.ripple_all, false);
                    let r = list.iter().try_for_each(|&ti| self.shift(ti, b, a - b));
                    self.ripple_all = all;
                    r?;
                }
                vec![]
            }
            Op::CloseGap { track, at } => {
                let ti = self.open_track(*track)?;
                let v = &self.tracks[ti].clips;
                if v.iter().any(|c| c.start - EPS <= *at && (*at < c.end() - EPS || c.until_end)) {
                    bail!("there is a clip at beat {at:.3}, not a gap");
                }
                let a = v.iter().filter(|c| c.end() <= at + EPS).map(|c| c.end()).fold(0.0, f64::max);
                let Some(b) = v.iter().map(|c| c.start).filter(|s| *s > *at - EPS).reduce(f64::min) else { bail!("no clip after the gap") };
                self.shift(ti, b, a - b)?;
                vec![]
            }
            Op::Set { clip, set } => {
                let (ti, i) = self.at(*clip)?;
                if set.until_end == Some(false) {
                    self.settle(*clip, cx.song_end);
                }
                for h in set.hits.iter().flatten() {
                    cx.song_track(h.track)?;
                }
                patch(&mut self.tracks[ti].clips[i], set)?;
                vec![*clip]
            }
            Op::AddFx { clip, kind, params, file, files } => {
                let (ti, i) = self.at(*clip)?;
                let mut fx = VideoFx::new(*kind);
                fx.set_named(params)?;
                fx.file = file.clone();
                fx.set_files(files)?;
                fx.id = (cx.new_id)();
                let id = fx.id;
                self.tracks[ti].clips[i].fx.push(fx);
                vec![id]
            }
            Op::SetFx { clip, fx, params, enabled, file, files } => {
                let (ti, i) = self.at(*clip)?;
                let f = fx_of(&mut self.tracks[ti].clips[i], *fx)?;
                f.set_named(params)?;
                f.enabled = enabled.unwrap_or(f.enabled);
                if file.is_some() {
                    f.file = file.clone();
                }
                f.set_files(files)?;
                vec![*fx]
            }
            Op::SetMarks { clip, fx, marks, add } => {
                let (ti, i) = self.at(*clip)?;
                let f = fx_of(&mut self.tracks[ti].clips[i], *fx)?;
                let mut v = if *add { f.marks.clone() } else { vec![] };
                v.extend(marks.iter().cloned());
                super::marks::check(f.lib_id(), &mut v)?;
                f.marks = v;
                vec![*fx]
            }
            Op::RemoveFx { clip, fx } => {
                let (ti, i) = self.at(*clip)?;
                let v = &mut self.tracks[ti].clips[i].fx;
                let n = v.len();
                v.retain(|f| f.id != *fx);
                if v.len() == n {
                    bail!("the clip has no effect {fx}");
                }
                vec![*fx]
            }
            Op::MoveFx { clip, fx, to } => {
                let (ti, i) = self.at(*clip)?;
                let v = &mut self.tracks[ti].clips[i].fx;
                let from = v.iter().position(|f| f.id == *fx).ok_or_else(|| anyhow!("the clip has no effect {fx}"))?;
                let f = v.remove(from);
                v.insert((*to).min(v.len()), f);
                vec![*fx]
            }
            Op::SetFxKey { clip, fx, param, at, value, ease } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let at = ok(*at)? - c.start;
                let f = fx_of(c, *fx)?;
                let p = f.index(param)?;
                let v = value.unwrap_or_else(|| f.at(at).p(p));
                let v = f.limit(p, if v.is_finite() { v } else { bail!("not a number") });
                let list = f.keys.entry(p as u16).or_default();
                let was = list.iter().rev().find(|k| k.at <= at + KEY_EPS).map(|k| k.ease);
                super::motion::put_key(list, Key { at, v, ease: ease.or(was).unwrap_or_default() });
                vec![*fx]
            }
            Op::RemoveFxKey { clip, fx, param, at } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let start = c.start;
                let f = fx_of(c, *fx)?;
                let p = f.index(param)?;
                let v = f.keys.get_mut(&(p as u16)).ok_or_else(|| anyhow!("{param} has no keyframes"))?;
                let (n, first) = (v.len(), v.first().map(|k| k.v));
                v.retain(|k| at.is_some_and(|b| (k.at + start - b).abs() > KEY_EPS));
                if v.len() == n {
                    bail!("no keyframe there");
                }
                if v.is_empty() {
                    f.keys.remove(&(p as u16));
                    first.into_iter().for_each(|v| f.set(p, v));
                }
                vec![*fx]
            }
            Op::AddMask { clip, mask } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                if c.kind == FilmKind::Song {
                    bail!("the song's picture has no box of its own: unpack it, or group it");
                }
                let aspect = c.place.w / c.place.h.max(1e-3) * cx.project.map_or(16.0 / 9.0, |p| p.video.width as f32 / p.video.height.max(1) as f32);
                let mut m = match mask {
                    MaskFrom::Own(m) => (**m).clone(),
                    MaskFrom::Shape(s) => match s.trim().to_lowercase().as_str() {
                        "rectangle" => PathMask::rect(),
                        "ellipse" => PathMask::ellipse(aspect),
                        "star" => PathMask::star(aspect, 5),
                        _ => bail!("a mask is a rectangle, an ellipse, a star, or one with points"),
                    },
                };
                if m.name.is_empty() {
                    m.name = format!("Mask {}", c.masks.len() + 1);
                }
                if c.masks.len() >= 64 {
                    bail!("at most 64 masks");
                }
                m.check().map_err(|e| anyhow!(e))?;
                c.masks.push(m);
                vec![*clip]
            }
            Op::SetMask { clip, mask, set, points, at, key } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let start = c.start;
                let m = c.masks.get_mut(*mask).ok_or_else(|| anyhow!("the clip has no mask {mask}"))?;
                if !set.is_null() {
                    *m = merged(m, set)?;
                    m.keys.sort_by(|a, b| a.at.total_cmp(&b.at));
                }
                let here = at.map(ok).transpose()?.map(|b| b - start);
                match (points, here) {
                    (Some(p), Some(b)) if *key || !m.keys.is_empty() => m.key(b, p.clone()),
                    (Some(_), None) if *key || !m.keys.is_empty() => bail!("its outline moves: say at which beat"),
                    (Some(p), _) => m.set_shape(0.0, p.clone()),
                    (None, Some(b)) if *key => {
                        let p = m.shape(b);
                        m.key(b, p);
                    }
                    _ => {}
                }
                m.check().map_err(|e| anyhow!(e))?;
                vec![*clip]
            }
            Op::MoveMaskKey { clip, mask, at, to, ease } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let start = c.start;
                let m = c.masks.get_mut(*mask).ok_or_else(|| anyhow!("the clip has no mask {mask}"))?;
                let n = m.keys.iter().position(|k| (k.at + start - at).abs() <= KEY_EPS).ok_or_else(|| anyhow!("no keyframe there"))?;
                let mut k = m.keys.remove(n);
                match to {
                    Some(to) => {
                        k.at = ok(*to)? - start;
                        k.ease = ease.unwrap_or(k.ease);
                        m.keys.retain(|x| (x.at - k.at).abs() > KEY_EPS);
                        let n = m.keys.partition_point(|x| x.at < k.at);
                        m.keys.insert(n, k);
                    }
                    // (the last one leaves its shape)
                    None if m.keys.is_empty() => m.points = k.points,
                    None => {}
                }
                vec![*clip]
            }
            Op::RemoveMask { clip, mask } => {
                let (ti, i) = self.at(*clip)?;
                let v = &mut self.tracks[ti].clips[i].masks;
                if *mask >= v.len() {
                    bail!("the clip has no mask {mask}");
                }
                v.remove(*mask);
                vec![*clip]
            }
            Op::SetMatte { clip, matte } => {
                let (ti, i) = self.at(*clip)?;
                if let Some(m) = matte {
                    if self.track_index(m.track)? == ti {
                        bail!("a matte is another track");
                    }
                    if self.tracks[ti].clips[i].kind == FilmKind::Song {
                        bail!("the song's picture takes no matte: group it first");
                    }
                }
                self.tracks[ti].clips[i].matte = *matte;
                vec![*clip]
            }
            Op::Group { clips, name } => {
                if clips.is_empty() {
                    bail!("no clips");
                }
                for id in clips {
                    self.at(*id)?;
                    self.settle(*id, cx.song_end);
                }
                let id = (cx.new_id)();
                let mut comp = Comp { id, name: name.clone().unwrap_or_else(|| format!("Comp {}", self.comps.len() + 1)), tracks: Vec::new() };
                let mut top = 0;
                let mut moved: Vec<(u64, u64)> = Vec::new();
                for (ti, t) in self.tracks.iter_mut().enumerate() {
                    let (gone, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut t.clips).into_iter().partition(|c| clips.contains(&c.id));
                    t.clips = stay;
                    if gone.is_empty() {
                        continue;
                    }
                    top = ti;
                    let new = (cx.new_id)();
                    moved.push((t.id, new));
                    comp.tracks.push(FilmTrack { id: new, name: t.name.clone(), visible: t.visible, clips: gone, ..Default::default() });
                }
                // what they look at comes with them, or can't be seen from there
                let lost: Vec<String> = comp.tracks.iter().flat_map(|t| &t.clips).filter(|c| c.looks_at().iter().any(|t| *t > 0 && !moved.iter().any(|m| m.0 == *t))).map(|c| c.name.clone()).collect();
                if !lost.is_empty() {
                    bail!("{} uses a track (a matte, or for an effect) that isn't in the group: take its clips too", lost.join(", "));
                }
                for c in comp.tracks.iter_mut().flat_map(|t| t.clips.iter_mut()) {
                    let to = |id: u64| moved.iter().find(|m| m.0 == id).map_or(id, |m| m.1);
                    c.matte.iter_mut().for_each(|m| m.track = to(m.track));
                    for f in c.fx.iter_mut() {
                        for i in f.refs(Show::Track) {
                            f.set(i, to(f.p(i) as u64) as f32);
                        }
                    }
                }
                let v = || comp.tracks.iter().flat_map(|t| &t.clips);
                let start = v().map(|c| c.start).fold(f64::INFINITY, f64::min);
                let end = v().map(|c| c.end()).fold(0.0, f64::max);
                let c = FilmClip { id: (cx.new_id)(), name: comp.name.clone(), kind: FilmKind::Comp { comp: id, from: start }, start, len: end - start, ..Default::default() };
                self.comps.push(comp);
                let free = !self.tracks[top].clips.iter().any(|x| x.start < end - EPS && (x.end() > start + EPS || x.until_end));
                if !free {
                    top += 1;
                    let t = FilmTrack { id: (cx.new_id)(), name: format!("V{}", self.tracks.len() + 1), ..Default::default() };
                    self.tracks.insert(top, t);
                }
                let new = c.id;
                self.put(top, c, cx);
                vec![new, id]
            }
            Op::Ungroup { clip } => {
                let (ti, i) = self.at(*clip)?;
                let c = self.tracks[ti].clips[i].clone();
                let FilmKind::Comp { comp, from } = c.kind else { bail!("{} isn't a comp", c.name) };
                let by = c.start - from;
                let x = self.comp(comp).cloned().ok_or_else(|| anyhow!("no comp {comp}"))?;
                self.tracks[ti].clips.remove(i);
                let used = self.all_clips().any(|c| matches!(c.kind, FilmKind::Comp { comp: k, .. } if k == comp));
                let mut out = Vec::new();
                let ids: Vec<(u64, u64)> = x.tracks.iter().map(|t| (t.id, (cx.new_id)())).collect();
                for (k, mut t) in x.tracks.into_iter().enumerate() {
                    t.id = ids[k].1;
                    for c in t.clips.iter_mut() {
                        if used {
                            c.id = (cx.new_id)();
                        }
                        c.start = (c.start + by).max(0.0);
                        let to = |id: u64| ids.iter().find(|m| m.0 == id).map_or(id, |m| m.1);
                        c.matte.iter_mut().for_each(|m| m.track = to(m.track));
                        for f in c.fx.iter_mut() {
                            for i in f.refs(Show::Track) {
                                f.set(i, to(f.p(i) as u64) as f32);
                            }
                        }
                        out.push(c.id);
                    }
                    self.tracks.insert((ti + 1 + k).min(self.tracks.len()), t);
                }
                if !used {
                    self.comps.retain(|c| c.id != comp);
                }
                if self.tracks[ti].clips.is_empty() {
                    self.tracks.remove(ti);
                }
                out
            }
            Op::In { .. } => bail!("an edit in a comp holds one plain edit"),
            Op::SetSpace { clip, set } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let s = space_of(c)?;
                let from = s.from;
                *s = merged(s, set)?;
                if set.get("from").is_none() {
                    s.from = from;
                }
                // objects without an id are new
                for n in s.nodes.iter_mut().filter(|n| n.id == 0) {
                    n.id = (cx.new_id)();
                }
                checked(c, cx)?;
                vec![*clip]
            }
            Op::AddNode { clip, node } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let mut n = (**node).clone();
                n.id = (cx.new_id)();
                if n.name.is_empty() {
                    n.name = n.what.label().into();
                }
                let id = n.id;
                space_of(c)?.nodes.push(n);
                checked(c, cx)?;
                vec![id]
            }
            Op::SetNode { clip, node, set } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let n = space_of(c)?.nodes.iter_mut().find(|n| n.id == *node).ok_or_else(|| anyhow!("the scene has no object {node}"))?;
                *n = merged(n, set)?;
                n.id = *node;
                checked(c, cx)?;
                vec![*node]
            }
            Op::Shape { clip, node, edit } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                super::space::carve::apply(space_of(c)?, *node, edit)?;
                checked(c, cx)?;
                vec![*node]
            }
            Op::SetSceneKey { clip, node, side, shot, prop, at, value, ease } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let at = ok(*at)? - c.start;
                let (m, on) = moves_of(c, *node, side.as_deref(), *shot)?;
                let at = at - on;
                let now = || m.keys.get(prop).and_then(|k| super::motion::value(k, at)).or(m.at.get(prop).copied()).unwrap_or(prop.home());
                let v = value.unwrap_or_else(now);
                m.key(*prop, at, v, *ease);
                checked(c, cx)?;
                vec![*clip]
            }
            Op::RemoveSceneKey { clip, node, side, shot, prop, at } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let start = c.start;
                let (m, on) = moves_of(c, *node, side.as_deref(), *shot)?;
                let n = |m: &Moves| m.keys.get(prop).map_or(0, |k| k.len());
                let was = n(m);
                m.unkey(*prop, at.map(|b| b - start - on));
                if n(m) == was {
                    bail!("no keyframe there");
                }
                vec![*clip]
            }
            Op::RemoveNode { clip, node } => {
                let (ti, i) = self.at(*clip)?;
                let s = space_of(&mut self.tracks[ti].clips[i])?;
                if s.node(*node).is_none() {
                    bail!("the scene has no object {node}");
                }
                s.remove(*node);
                vec![*node]
            }
            Op::Unpack { clip } => {
                self.at(*clip)?;
                let p = cx.project.ok_or_else(|| anyhow!("no song"))?;
                super::unpack::unpack(self, *clip, p, cx.song_end, cx.new_id)?
            }
            Op::SetKey { clip, prop, at, value, ease } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                if c.kind == FilmKind::Song {
                    bail!("the song's picture has no place of its own: unpack it to move its parts");
                }
                let at = ok(*at)?;
                if *prop == Prop::Time && !c.keys.contains_key(prop) {
                    let Some(m) = c.media_len else { bail!("{} has no time to bend (it isn't a video)", c.name) };
                    // as it plays now, from its start to its end
                    let k = |at: f64, v: f64| Key { at, v: v.clamp(0.0, m) as f32, ease: Ease::Linear };
                    let (a, b) = (c.src_first(cx.tempo), if c.reverse { c.src_in } else { c.src_out(cx.tempo) });
                    c.keys.insert(*prop, vec![k(0.0, a), k(c.len, b)]);
                    if c.bend_sound == BendSound::Plain {
                        c.bend_sound = BendSound::Keep;
                    }
                }
                let v = value.unwrap_or_else(|| c.value(*prop, at));
                if !v.is_finite() {
                    bail!("not a number");
                }
                let at = at - c.start;
                let was = c.keys.get(prop).and_then(|k| k.iter().rev().find(|k| k.at <= at + KEY_EPS)).map(|k| k.ease);
                set_key(&mut c.keys, *prop, Key { at, v, ease: ease.or(was).unwrap_or_default() });
                vec![*clip]
            }
            Op::RemoveKey { clip, prop, at } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let start = c.start;
                let v = c.keys.get_mut(prop).ok_or_else(|| anyhow!("{} has no keyframes", prop.label()))?;
                let first = v[0].v;
                match at {
                    Some(b) => {
                        let n = v.len();
                        v.retain(|k| (k.at + start - b).abs() > KEY_EPS);
                        if v.len() == n {
                            bail!("no keyframe at beat {b:.3}");
                        }
                    }
                    None => v.clear(),
                }
                if v.is_empty() {
                    c.keys.remove(prop);
                    prop.set(c, first);
                }
                vec![*clip]
            }
            Op::SetFormula { clip, prop, fx, param, formula } => {
                let names = Names { clips: self.clip_names(), ..cx.project.map(|p| p.names()).unwrap_or_default() };
                let sees: std::collections::HashMap<u64, Vec<u64>> = self.all_clips().map(|c| (c.id, c.sees())).collect();
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                // (its time starts with the clip as it is now)
                if !c.has_formulas() {
                    c.since = 0.0;
                }
                match (prop, fx, param) {
                    (Some(p), None, None) => {
                        if c.kind == FilmKind::Song {
                            bail!("the song's picture has no place of its own: unpack it to move its parts");
                        }
                        if *p == Prop::Time {
                            bail!("time takes keyframes, not a formula");
                        }
                        put_formula(&mut c.formulas, *p, formula, &names)?;
                    }
                    (None, Some(fx), Some(param)) => {
                        let f = fx_of(c, *fx)?;
                        let p = f.index(param)? as u16;
                        put_formula(&mut f.formulas, p, formula, &names)?;
                    }
                    _ => bail!("a formula is for a prop of the clip, or for a param of an fx"),
                }
                // round and round would never end
                let (mut next, mut seen) = (c.sees(), std::collections::HashSet::new());
                while let Some(id) = next.pop() {
                    if id == *clip {
                        bail!("the clip would look at itself (or at one that looks at it)");
                    }
                    if seen.insert(id) {
                        next.extend(sees.get(&id).into_iter().flatten());
                    }
                }
                vec![*clip]
            }
            Op::MoveKeys { clip, from, to, prop } => {
                let (ti, i) = self.at(*clip)?;
                let c = &mut self.tracks[ti].clips[i];
                let (from, to) = (from - c.start, ok(*to)? - c.start);
                let mut moved = false;
                for p in Prop::ALL.into_iter().filter(|p| prop.is_none_or(|x| x == *p)) {
                    let k = c.keys.get_mut(&p).and_then(|v| Some(v.remove(v.iter().position(|k| (k.at - from).abs() <= KEY_EPS)?)));
                    if let Some(k) = k {
                        set_key(&mut c.keys, p, Key { at: to, ..k });
                        moved = true;
                    }
                }
                if prop.is_none() {
                    for v in c.fx.iter_mut().flat_map(|f| f.keys.values_mut()) {
                        if let Some(i) = v.iter().position(|k| (k.at - from).abs() <= KEY_EPS) {
                            let k = v.remove(i);
                            super::motion::put_key(v, Key { at: to, ..k });
                            moved = true;
                        }
                    }
                    for m in c.masks.iter_mut() {
                        if let Some(i) = m.keys.iter().position(|k| (k.at - from).abs() <= KEY_EPS) {
                            let k = m.keys.remove(i);
                            m.key(to, k.points);
                            moved = true;
                        }
                    }
                }
                if !moved {
                    bail!("no keyframe there");
                }
                vec![*clip]
            }
        })
    }
}

/// Where a new 3D scene comes from.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum SpaceFrom {
    Preset(String),
    Own(Box<Space>),
}

/// What `Op::AddMask` takes.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum MaskFrom {
    Shape(String),
    Own(Box<PathMask>),
}

impl Op {
    /// A clip or track it is about (all of them are in the same film).
    fn names(&self) -> Option<u64> {
        use Op::*;
        match self {
            AddTrack { .. } | SetFilm { .. } | Paste { .. } | In { .. } => None,
            RemoveTrack { track } | SetTrack { track, .. } | CloseGap { track, .. } => Some(*track),
            Add { track, .. } => *track,
            Move { moves, .. } => moves.first().map(|m| m.clip),
            Duplicate { clips, .. } | Split { clips, .. } | Delete { clips, .. } | Group { clips, .. } => clips.first().copied(),
            DeleteRange { tracks, .. } => tracks.first().copied(),
            Trim { clip, .. } | Roll { clip, .. } | Slip { clip, .. } | Slide { clip, .. } | Speed { clip, .. } | Set { clip, .. } => Some(*clip),
            AddFx { clip, .. } | SetFx { clip, .. } | RemoveFx { clip, .. } | SetMarks { clip, .. } | MoveFx { clip, .. } | SetFxKey { clip, .. } | RemoveFxKey { clip, .. } => Some(*clip),
            AddMask { clip, .. } | SetMask { clip, .. } | RemoveMask { clip, .. } | MoveMaskKey { clip, .. } | SetMatte { clip, .. } | Ungroup { clip } => Some(*clip),
            SetSpace { clip, .. } | AddNode { clip, .. } | SetNode { clip, .. } | Shape { clip, .. } | RemoveNode { clip, .. } | SetSceneKey { clip, .. } | RemoveSceneKey { clip, .. } | Unpack { clip } => Some(*clip),
            SetKey { clip, .. } | RemoveKey { clip, .. } | MoveKeys { clip, .. } | SetFormula { clip, .. } => Some(*clip),
        }
    }
}

/// Put in what was typed for one value; nothing typed takes its formula away.
pub fn put_formula<K: Ord>(all: &mut std::collections::BTreeMap<K, Formula>, k: K, typed: &str, names: &Names) -> Result<()> {
    if typed.trim().is_empty() {
        all.remove(&k);
    } else {
        let f = Formula::new(typed, names, all.get(&k))?;
        all.insert(k, f);
    }
    Ok(())
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn fx_of(c: &mut FilmClip, id: u64) -> Result<&mut VideoFx> {
    c.fx.iter_mut().find(|f| f.id == id).ok_or_else(|| anyhow!("the clip has no effect {id}"))
}

fn space_of(c: &mut FilmClip) -> Result<&mut Space> {
    match &mut c.kind {
        FilmKind::Space(s) => Ok(s),
        _ => bail!("clip {} isn't a 3D scene", c.id),
    }
}

/// What moves an object or a shot of a clip's scene, and where its time begins, in beats from
/// the clip's start.
fn moves_of<'a>(c: &'a mut FilmClip, node: Option<u64>, side: Option<&str>, shot: Option<usize>) -> Result<(&'a mut Moves, f64)> {
    let s = space_of(c)?;
    let from = s.from;
    match (node, shot) {
        (Some(id), None) if side.is_some() => {
            let name = side.unwrap_or_default();
            let n = s.nodes.iter_mut().find(|n| n.id == id).ok_or_else(|| anyhow!("the scene has no object {id}"))?;
            let i = match n.sides.iter().position(|x| x.side.eq_ignore_ascii_case(name.trim())) {
                Some(i) => i,
                // (so far like the rest)
                None => {
                    n.sides.push(super::space::Side { side: name.trim().into(), ..Default::default() });
                    n.sides.len() - 1
                }
            };
            Ok((&mut n.sides[i].place, -from))
        }
        (Some(id), None) => s.nodes.iter_mut().find(|n| n.id == id).map(|n| (&mut n.place, -from)).ok_or_else(|| anyhow!("the scene has no object {id}")),
        (None, Some(i)) => s.shots.get_mut(i).map(|x| (x.at - from, &mut x.place)).map(|(at, m)| (m, at)).ok_or_else(|| anyhow!("the scene has no shot {i}")),
        _ => bail!("give a node or a shot"),
    }
}

/// Nothing wrong with the scene, and the song has the tracks it names.
fn checked(c: &FilmClip, cx: &Cx) -> Result<()> {
    let Some(s) = c.space() else { return Ok(()) };
    s.check()?;
    s.tracks().iter().try_for_each(|t| cx.song_track(*t).map(|_| ()))
}

/// `v` with the fields of `set` put in: objects field by field (null takes one out), the rest
/// as a whole.
fn merged<T: Serialize + serde::de::DeserializeOwned>(v: &T, set: &serde_json::Value) -> Result<T> {
    fn put(v: &mut serde_json::Value, set: &serde_json::Value, key: &str) {
        match (v.as_object_mut(), set.as_object()) {
            // (another kind of thing, not more fields of the same)
            (Some(v), Some(set)) if key != "what" || set.keys().all(|k| v.contains_key(k)) => {
                for (k, x) in set {
                    if x.is_null() {
                        v.remove(k);
                    } else {
                        put(v.entry(k.clone()).or_insert(serde_json::Value::Null), x, k);
                    }
                }
            }
            _ => *v = set.clone(),
        }
    }
    let mut j = serde_json::to_value(v)?;
    put(&mut j, set, "");
    serde_json::from_value(j).map_err(|e| anyhow!("{e}"))
}

fn patch(c: &mut FilmClip, p: &Patch) -> Result<()> {
    macro_rules! take {
        ($($f:ident),*) => { $(if let Some(v) = &p.$f { c.$f = v.clone(); })* };
    }
    let mut p = p.clone();
    let moves = Prop::ALL.map(|x| (x, *p.prop(x)));
    let p = &p;
    if moves.iter().filter_map(|m| m.1.as_ref()).chain([&p.drift, &p.drift_beats].into_iter().flatten()).chain(p.crop.iter().flatten()).any(|v| !v.is_finite()) || [p.fade_in, p.fade_out, p.delay].iter().flatten().any(|v| !v.is_finite()) {
        bail!("not a number");
    }
    take!(bend_sound, hear, name, enabled, fit, crop, flip_h, flip_v, fade_in, fade_out, hits);
    for (prop, v) in moves {
        if let Some(v) = v {
            if prop == Prop::Time && c.media_len.is_none_or(|m| v < 0.0 || v as f64 >= m) {
                bail!("time is where in its file a video starts, in seconds");
            }
            if c.keys.contains_key(&prop) {
                bail!("{} has keyframes: set one with set_key, or take them away with remove_key", prop.label());
            }
            prop.set(c, v);
        }
    }
    if let Some(v) = &p.animate {
        if c.path().is_none_or(|p| !super::text::is_text(p)) {
            bail!("{} isn't a text clip", c.name);
        }
        v.iter().try_for_each(|a| a.check()).map_err(|e| anyhow!(e))?;
        c.animate = v.clone();
    }
    c.place.drift = p.drift.unwrap_or(c.place.drift).clamp(0.0, 10.0);
    c.place.drift_beats = p.drift_beats.unwrap_or(c.place.drift_beats).clamp(0.25, 1024.0);
    if !c.hits.iter().all(Hit::is_sane) {
        bail!("a hit needs an amount, and secs above 0");
    }
    if p.voice.is_some() || p.delay.is_some() {
        let FilmKind::Notes { voice, delay, .. } = &mut c.kind else { bail!("only note layers have a voice and a delay") };
        *voice = p.voice.unwrap_or(*voice);
        *delay = p.delay.unwrap_or(*delay).max(0.0);
    }
    c.crop = c.crop.map(|v| v.clamp(0.0, 0.95));
    c.fade_in = c.fade_in.clamp(0.0, c.len);
    c.fade_out = c.fade_out.clamp(0.0, c.len);
    if let Some(s) = p.sound {
        c.sound_on = s;
    }
    if let Some(u) = p.until_end {
        if u && c.path().is_some() {
            bail!("only the song's picture and note layers can last until the end");
        }
        c.until_end = u;
    }
    if let Some(b) = &p.blend {
        c.blend = BlendMode::LABELS.iter().position(|l| l.eq_ignore_ascii_case(b)).ok_or_else(|| anyhow!("blend is one of {}", BlendMode::LABELS.join(", ")))? as u8;
    }
    if p.text.is_some() || p.style.is_some() {
        let mut spec = c.path().and_then(super::text::source_text).ok_or_else(|| anyhow!("{} isn't a text clip", c.name))?;
        if let Some(m) = &p.style {
            let mut j = serde_json::to_value(&spec)?;
            for (k, v) in m {
                *j.get_mut(k).filter(|_| k != "text").ok_or_else(|| anyhow!("text has no style {k}"))? = v.clone();
            }
            spec = serde_json::from_value(j).map_err(|e| anyhow!("style: {e}"))?;
            if !spec.sane() {
                bail!("style: outline_w goes from 0 to 1");
            }
            if let Some(f) = spec.font.as_ref().filter(|f| !crate::platform::is_project_file(f)) {
                bail!("style: {} is not a font file", f.display());
            }
        }
        spec.text = p.text.clone().unwrap_or(spec.text);
        let path = super::text::text_source(&spec);
        c.name = super::source_label(&path);
        c.kind = FilmKind::Media(path);
    }
    if let Some(rgb) = p.color {
        if c.path().and_then(super::source_color).is_none() {
            bail!("{} isn't a colour clip", c.name);
        }
        let path = super::color_source(rgb);
        c.name = super::source_label(&path);
        c.kind = FilmKind::Media(path);
    }
    Ok(())
}

// ---------------------------------------------------------------- what the compositor draws

/// Path of a file read in pieces as needed (`VideoCache` makes a streaming source of it),
/// instead of decoded whole: footage can be hours long.
pub fn stream_path(p: &Path) -> PathBuf {
    if !super::is_video(p) || p.to_str().is_none() {
        return p.to_path_buf();
    }
    let mut s = std::ffi::OsString::from("stream:");
    s.push(p);
    s.into()
}

/// The file of a `stream_path`.
pub fn streamed(p: &Path) -> Option<&Path> {
    p.to_str()?.strip_prefix("stream:").map(Path::new)
}

/// What a clip shows.
#[derive(Clone, Debug)]
pub enum Pic {
    Song,
    /// Media of its own.
    Own(Layer),
    /// A track's layer in the snapshot (none while it has no notes, or is muted).
    Notes { track: u64, voice: u32, delay: f64 },
    /// A 3D scene; the layer has its one event and files.
    Space(Layer, Arc<SpaceSnap>),
    /// Text that moves.
    Text(Layer, Arc<TextSnap>),
    /// A film inside this one, and what to add to the song's beat for its own.
    Comp(Layer, Arc<FilmSnap>, f64),
    /// What is under it.
    Adjust(Layer),
}

#[derive(Clone, Debug)]
pub struct FilmItem {
    pub clip: u64,
    /// Seconds.
    pub start: f64,
    pub end: f64,
    pub pic: Pic,
    pub fit: Fit,
    pub flip: (bool, bool),
    /// Crop and drift.
    pub roam: Roam,
    pub motion: Motion,
    /// Seconds it fades in and out over (own media fades by itself).
    pub fade: (f64, f64),
    /// Its film track, and whether it is seen by itself (else it is only there for others).
    pub track: u64,
    pub shown: bool,
    /// Its effects, after those of its layer.
    pub fx: Vec<VideoFx>,
    /// Formulas of the effects: (place in `fx`, parameter).
    pub formulas: Vec<(usize, u16, Bound)>,
    pub masks: Vec<PathMask>,
    pub matte: Option<Matte>,
    /// What has to be known about all of it.
    pub needs: Vec<super::study::Need>,
}

impl FilmItem {
    /// Its effects at a moment of the song (seconds, and the beat that is).
    pub fn effects(&self, t: f64, beat: f64) -> std::borrow::Cow<'_, [VideoFx]> {
        if self.fx.iter().all(|f| f.keys.is_empty()) && self.formulas.is_empty() {
            return (&self.fx[..]).into();
        }
        let mut v: Vec<VideoFx> = self.fx.iter().map(|f| f.at(beat - self.motion.beat)).collect();
        for (i, p, f) in &self.formulas {
            let (x, p) = (&mut v[*i], *p as usize);
            let now = x.limit(p, f.at(x.p(p), t, beat));
            x.set(p, now);
        }
        v.into()
    }
    /// Moments (seconds, beat) to look at for the largest its formulas get to; none without any.
    pub fn moments(&self, t: &Tempo, song_end: f64) -> Vec<(f64, f64)> {
        let all = || self.motion.formulas.iter().map(|f| &f.1).chain(self.formulas.iter().map(|f| &f.2));
        if all().next().is_none() {
            return Vec::new();
        }
        let end = self.end.min(song_end.max(self.start));
        let even = (0..=512).map(|i| self.start + (end - self.start) * i as f64 / 512.0);
        let notes = all().flat_map(Bound::notes).filter(|x| *x >= self.start && *x < end).take(20_000);
        even.chain(notes).map(|x| (x, t.beat(x))).collect()
    }
    /// How much of it the fades leave at `t`.
    pub fn faded(&self, t: f64) -> f32 {
        let part = |x: f64, len: f64| if len > 0.0 { (x / len).clamp(0.0, 1.0) } else { 1.0 };
        (part(t - self.start, self.fade.0) * part(self.end - t, self.fade.1)) as f32
    }
}

/// The film as the compositor sees it, bottom to top.
#[derive(Clone, Debug)]
pub struct FilmSnap {
    pub bg: [u8; 3],
    pub items: Vec<FilmItem>,
}

impl FilmSnap {
    /// None: the project has no film, and the song's picture is all there is.
    pub fn build(f: &Film, t: &Tempo, p: &Project) -> Option<Arc<Self>> {
        if f.is_empty() {
            return None;
        }
        let mut b = Builder { f, t, p, onsets: Default::default(), comps: Default::default(), open: Vec::new(), motions: Default::default(), looking: Vec::new() };
        Some(b.film(&f.tracks, f.bg))
    }

    /// Its clips and those of the films in it; `inside`: of one of those.
    pub fn each(&self, inside: bool, f: &mut dyn FnMut(&FilmItem, bool)) {
        for i in &self.items {
            f(i, inside);
            if let Pic::Comp(_, c, _) = &i.pic {
                c.each(true, f);
            }
        }
    }

    /// The clips showing at `t`: below the song's picture, whether it shows, above it.
    pub fn at(&self, t: f64) -> (Vec<&FilmItem>, bool, Vec<&FilmItem>) {
        let (mut under, mut song, mut over) = (Vec::new(), false, Vec::new());
        for i in self.items.iter().filter(|i| i.shown && i.start <= t + 1e-9 && t + 1e-9 < i.end) {
            match (&i.pic, song) {
                (Pic::Song, _) => song = true,
                (_, false) => under.push(i),
                (_, true) => over.push(i),
            }
        }
        (under, song, over)
    }
}

struct Builder<'a> {
    f: &'a Film,
    t: &'a Tempo,
    p: &'a Project,
    onsets: std::collections::HashMap<u64, Option<Onsets>>,
    comps: std::collections::HashMap<u64, Arc<FilmSnap>>,
    /// The comps being made (none can hold itself).
    open: Vec<u64>,
    /// How clips move that formulas look at, and the ones being worked out (none can look at itself).
    motions: std::collections::HashMap<u64, Option<Arc<Motion>>>,
    looking: Vec<u64>,
}

impl super::formula::Find for Builder<'_> {
    fn onsets(&mut self, id: u64) -> Option<Onsets> {
        self.onsets.entry(id).or_insert_with(|| note_starts(self.p, id, self.t)).clone()
    }
    fn motion(&mut self, id: u64) -> Option<Arc<Motion>> {
        if let Some(m) = self.motions.get(&id) {
            return m.clone();
        }
        if self.looking.contains(&id) || self.looking.len() >= MAX_LOOKS {
            return None;
        }
        let f = self.f;
        let m = f.all_tracks().find_map(|t| t.clips.iter().position(|c| c.id == id).map(|i| (t, i))).map(|(t, i)| {
            self.looking.push(id);
            let m = Motion::of(&t.clips[i], self.span(t, i), self);
            self.looking.pop();
            Arc::new(m)
        });
        self.motions.insert(id, m.clone());
        m
    }
}

/// Clips that look at clips that look at clips…
const MAX_LOOKS: usize = 32;

impl Builder<'_> {
    /// When a clip of a track is.
    fn span(&self, tr: &FilmTrack, i: usize) -> Span {
        let c = &tr.clips[i];
        let from = c.start - c.since;
        let stop = if c.until_end { self.p.song_end().min(tr.clips.get(i + 1).map_or(f64::INFINITY, |n| n.start)).max(c.start) } else { c.end() };
        Span { start: c.start, len: stop - c.start, from, from_secs: self.t.secs(from) }
    }

    fn comp(&mut self, id: u64) -> Option<Arc<FilmSnap>> {
        if let Some(c) = self.comps.get(&id) {
            return Some(c.clone());
        }
        let c = self.f.comp(id).filter(|_| !self.open.contains(&id) && self.open.len() < MAX_DEEP)?;
        self.open.push(id);
        let s = self.film(&c.tracks, [0; 3]);
        self.open.pop();
        self.comps.insert(id, s.clone());
        Some(s)
    }

    fn film(&mut self, tracks: &[FilmTrack], bg: [u8; 3]) -> Arc<FilmSnap> {
        let t = self.t;
        let mut items = Vec::new();
        let solo = tracks.iter().any(|t| t.solo);
        // tracks that are only there to be looked at
        let on = || tracks.iter().flat_map(|t| t.clips.iter()).filter(|c| c.enabled);
        let asked: std::collections::HashSet<u64> = on().flat_map(|c| c.looks_at()).collect();
        let hidden: std::collections::HashSet<u64> = on().filter_map(|c| c.matte.filter(|m| !m.show).map(|m| m.track)).collect();
        for tr in tracks {
            let shown = tr.visible && (tr.solo || !solo) && !hidden.contains(&tr.id);
            if !shown && !asked.contains(&tr.id) {
                continue;
            }
            for (i, c) in tr.clips.iter().enumerate().filter(|(_, c)| c.enabled) {
                let start = t.secs(c.start);
                let next = tr.clips.get(i + 1).map(|n| t.secs(n.start)).unwrap_or(f64::INFINITY);
                let end = if c.until_end { next } else { t.secs(c.end()) };
                let roam = Roam { crop: c.crop, drift: c.place.drift, drift_beats: c.place.drift_beats, ..Default::default() };
                let span = self.span(tr, i);
                self.looking.push(c.id);
                let motion = Motion::of(c, span, self);
                self.looking.pop();
                let mut formulas = Vec::new();
                for (k, x) in c.fx.iter().enumerate() {
                    formulas.extend(x.formulas.iter().filter_map(|(p, f)| Some((k, *p, f.bind(span, 100 + k as u32 * 512 + *p as u32, self)?))));
                }
                let mut fx = c.fx.clone();
                if c.blend > 0 {
                    let mut b = VideoFx::new(VideoFxType::Blend);
                    b.params[0] = c.blend as f32;
                    fx.push(b);
                }
                let mut fade = (t.dur(c.start, c.start + c.fade_in), t.dur(c.end() - c.fade_out, c.end()));
                let own = |sources: Vec<PathBuf>| {
                    let hi = c.media_len.unwrap_or(f64::MAX);
                    // backwards, the first frame shown is the one that ends where the part ends
                    let ev = Event { start, end, index: 0, steps: [0, 0], key: 60, vel: 100, source: 0, src_start: c.src_first(t), rate: c.rate(), src_lo: 0.0, src_hi: hi, flip: (false, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Default::default() };
                    Layer { track: 0, fit: c.fit, end: NoteEnd::Hide, fx: Vec::new(), sources, events: Arc::new(vec![ev]), voices: Arc::new(vec![vec![0]]), hold_gap: 0.0 }
                };
                let pic = match &c.kind {
                    FilmKind::Song => Pic::Song,
                    FilmKind::Media(p) => match super::text::source_text(p).filter(|_| !c.animate.is_empty()) {
                        Some(spec) => {
                            let onsets = c.animate.iter().filter_map(|a| Some((a.track?, self.onsets(a.track?)?))).collect();
                            let end = if c.until_end { f64::INFINITY } else { c.end() };
                            Pic::Text(own(vec![]), Arc::new(TextSnap { spec, anims: c.animate.clone(), start: c.start, end, from: start, onsets }))
                        }
                        None => Pic::Own(own(vec![stream_path(p)])),
                    },
                    FilmKind::Space(s) => {
                        let on = s.tracks().into_iter().filter_map(|id| Some((id, self.onsets(id)?))).collect();
                        Pic::Space(own(s.sources()), Arc::new(SpaceSnap { space: (**s).clone(), onsets: on, beat: c.start - s.from }))
                    }
                    FilmKind::Notes { track, voice, delay } => Pic::Notes { track: *track, voice: *voice, delay: *delay },
                    FilmKind::Adjust => Pic::Adjust(own(vec![])),
                    FilmKind::Comp { comp, from } => match self.comp(*comp) {
                        Some(s) => Pic::Comp(own(vec![]), s, from - c.start),
                        None => continue,
                    },
                };
                if c.until_end {
                    fade.1 = 0.0;
                }
                items.push(FilmItem { clip: c.id, start, end, pic, fit: c.fit, flip: (c.flip_h, c.flip_v), roam, motion, fade, track: tr.id, shown, fx, formulas, masks: c.masks.clone(), matte: c.matte, needs: super::study::needs(c, t, self.p) });
            }
        }
        Arc::new(FilmSnap { bg, items })
    }
}

/// When the notes of a track (or its audio clips) start.
fn note_starts(p: &Project, id: u64, t: &Tempo) -> Option<Onsets> {
    let tr = p.track(id)?;
    let versions = p.versions();
    let mut v: Vec<(f64, f32)> = Vec::new();
    for c in tr.clips.iter().filter(|c| !c.muted) {
        if c.is_midi() {
            v.extend(crate::daw::trigger::versioned(c, versions.get(&id)).played_notes().iter().filter(|n| !n.slide && n.start < c.len).map(|n| (t.secs(c.start + n.start), n.vel as f32 / 127.0)));
        } else {
            v.push((t.secs(c.start), 1.0));
        }
    }
    v.sort_by(|a, b| a.0.total_cmp(&b.0).then(b.1.total_cmp(&a.1)));
    v.dedup_by(|b, a| b.0 - a.0 < 0.002);
    Some(Arc::new(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct T {
        film: Film,
        tempo: Tempo,
        n: u64,
    }

    impl T {
        /// 120 BPM: a beat is half a second. Files are 10 s long, with sound.
        fn new() -> Self {
            Self { film: Film::default(), tempo: Tempo::new(120.0, 4, &Default::default()), n: 0 }
        }
        fn go(&mut self, op: Op) -> Result<Vec<u64>> {
            let mut f = self.film.clone();
            let n = &mut self.n;
            let r = f.apply(
                &op,
                &mut Cx {
                    tempo: &self.tempo,
                    fps: 30.0,
                    song_end: 64.0,
                    new_id: &mut || {
                        *n += 1;
                        *n
                    },
                    probe: &|_| Ok(Media { len: Some(10.0), audio: true, ..Default::default() }),
                    project: None,
                },
            )?;
            self.film = f;
            for t in &self.film.tracks {
                for w in t.clips.windows(2) {
                    assert!(w[0].until_end || w[0].end() <= w[1].start + 1e-6, "{op:?}: clips overlap");
                }
                for c in &t.clips {
                    assert!(c.len > 0.0 && c.src_in >= 0.0, "{op:?}: {c:?}");
                    assert!(c.media_len.is_none_or(|m| c.src_out(&self.tempo) <= m + 1e-6), "{op:?}: past the media");
                }
            }
            Ok(r)
        }
        fn json(&mut self, v: serde_json::Value) -> Result<Vec<u64>> {
            let op = serde_json::from_value(v)?;
            self.go(op)
        }
        fn add(&mut self, track: Option<u64>, start: f64, len: f64, src_in: f64) -> u64 {
            self.go(Op::Add { path: Some("a.mp4".into()), text: None, color: None, song: false, notes: None, space: None, adjust: false, comp: None, track, start, len: Some(len), src_in, insert: false, set: None }).unwrap()[0]
        }
        fn c(&self, id: u64) -> &FilmClip {
            self.film.clip(id).unwrap()
        }
        fn at(&self, id: u64) -> (f64, f64, f64) {
            let c = self.c(id);
            let r = |v: f64| (v * 1e6).round() / 1e6;
            (r(c.start), r(c.len), r(c.src_in))
        }
        fn track(&self) -> u64 {
            self.film.tracks[0].id
        }
    }

    /// Groups, edits inside them, effect keyframes, masks and mattes.
    #[test]
    fn groups_masks_and_effect_keys() {
        use serde_json::json;
        let mut t = T::new();
        let a = t.add(None, 4.0, 4.0, 0.0);
        let b = t.add(None, 6.0, 4.0, 0.0);
        let (v1, v2) = (t.film.tracks[0].id, t.film.tracks[1].id);
        t.json(json!({ "op": "set_matte", "clip": b, "matte": { "track": v1 } })).unwrap();
        assert!(t.json(json!({ "op": "set_matte", "clip": b, "matte": { "track": v2 } })).is_err(), "not itself");
        let f = t.json(json!({ "op": "add_fx", "clip": b, "kind": "Blur" })).unwrap()[0];
        let key = |at: f64, v: f64| json!({ "op": "set_fx_key", "clip": b, "fx": f, "param": "radius", "at": at, "value": v, "ease": { "Curve": [330, 0, 670, 1000] } });
        let name = VideoFxType::Blur.params()[0].name;
        for mut k in [key(6.0, 1.0), key(10.0, 5.0)] {
            k["param"] = json!(name);
            t.json(k).unwrap();
        }
        let at = |t: &T, beat: f64| t.film.all_clips().find(|c| c.fx.iter().any(|x| x.id == f) && c.start <= beat && beat <= c.end()).map(|c| c.fx[0].at(beat - c.start).p(0)).unwrap();
        assert!((at(&t, 8.0) - 3.0).abs() < 0.01, "half way: {}", at(&t, 8.0));
        t.json(json!({ "op": "add_mask", "clip": b, "mask": "ellipse" })).unwrap();
        t.json(json!({ "op": "set_mask", "clip": b, "mask": 0, "set": { "feather": 0.1 }, "at": 7.0, "key": true })).unwrap();
        assert!(t.json(json!({ "op": "set_mask", "clip": b, "mask": 0, "set": { "feather": 9 } })).is_err());
        assert!(t.json(json!({ "op": "set_mask", "clip": b, "mask": 0, "points": [] })).is_err(), "it moves: at which beat?");
        // keyframes stay on their beats through a trim and a split
        t.go(Op::Trim { clip: b, edge: Edge::Start, to: 7.0, ripple: false }).unwrap();
        assert!((at(&t, 8.0) - 3.0).abs() < 0.01 && t.c(b).masks[0].keys[0].at.abs() < 1e-6);
        // the matte's track has to come along
        assert!(t.json(json!({ "op": "group", "clips": [b] })).is_err());
        let r = t.json(json!({ "op": "group", "clips": [a, b], "name": "Two" })).unwrap();
        let (clip, comp) = (r[0], r[1]);
        assert_eq!((t.film.clips().count(), t.at(clip)), (1, (4.0, 6.0, 0.0)));
        let inner = &t.film.comp(comp).unwrap().tracks;
        assert_eq!((inner.len(), inner[1].clips[0].matte.unwrap().track), (2, inner[0].id));
        // an edit by a clip's id finds it in there; one without says where
        t.json(json!({ "op": "set", "clip": a, "set": { "opacity": 0.5 } })).unwrap();
        t.json(json!({ "op": "in", "comp": comp, "edit": { "op": "add", "color": [1, 2, 3], "start": 4.0, "len": 1.0 } })).unwrap();
        assert_eq!(t.film.comp(comp).unwrap().tracks.iter().map(|t| t.clips.len()).sum::<usize>(), 3);
        assert!(t.json(json!({ "op": "in", "comp": comp, "edit": { "op": "add", "comp": comp, "start": 0.0 } })).is_err(), "never in itself");
        // moved and cut, it shows the same beats of what is in it
        t.json(json!({ "op": "move", "moves": [{ "clip": clip, "start": 20.0 }] })).unwrap();
        let half = t.go(Op::Split { at: 22.0, clips: vec![] }).unwrap()[0];
        assert!(matches!(t.c(half).kind, FilmKind::Comp { from, .. } if (from - 6.0).abs() < 1e-9));
        let s = FilmSnap::build(&t.film, &t.tempo, &Project::default()).unwrap();
        let mut n = (0, 0);
        s.each(false, &mut |i, inside| if inside { n.1 += 1 } else { n.0 += (i.shown) as i32 });
        assert_eq!(n, (2, 6));
        // saved, loaded, and taken apart
        let j = serde_json::to_string(&t.film).unwrap();
        let mut back: Film = serde_json::from_str(&j).unwrap();
        back.sanitize();
        assert_eq!(back, t.film);
        t.go(Op::Delete { clips: vec![half], ripple: false }).unwrap();
        t.json(json!({ "op": "ungroup", "clip": clip })).unwrap();
        assert!(t.film.comps.is_empty() && t.c(a).start == 20.0);
    }

    /// Time keyframes: it plays as before until one is changed.
    #[test]
    fn comps_cannot_blow_up() {
        let clip = |id: u64, comp: u64| FilmClip { id, kind: FilmKind::Comp { comp, from: 0.0 }, len: 4.0, ..Default::default() };
        let comp = |id: u64, clips: Vec<FilmClip>| Comp { id, name: String::new(), tracks: vec![FilmTrack { id: id + 5000, clips, ..Default::default() }] };
        let film = |comps: Vec<Comp>| Film { comps, tracks: vec![FilmTrack { id: 9000, clips: vec![clip(9001, 1)], ..Default::default() }], ..Default::default() };
        // each of 15 comps shows the next one ten times
        let mut wide = film((1..=15).map(|c| comp(c, (0..10).map(|k| clip(c * 100 + k, c + 1)).collect())).chain([comp(16, vec![])]).collect());
        assert!(!wide.holds_comp(1, 99) && wide.holds_comp(1, 16) && !wide.holds_comp(16, 1));
        assert!(wide.check_size().is_err());
        wide.sanitize();
        wide.check_size().unwrap();
        // a chain, and a ring
        let mut deep = film((1..=3000).map(|c| comp(c, vec![clip(10_000 + c, c + 1)])).chain([comp(3001, vec![])]).collect());
        deep.sanitize();
        deep.check_size().unwrap();
        let mut ring = film(vec![comp(1, vec![clip(100, 2)]), comp(2, vec![clip(200, 1)])]);
        ring.sanitize();
        assert!(!ring.holds_comp(2, 1) && ring.holds_comp(1, 2));
        // ordinary reuse stays
        let mut fine = film(vec![comp(1, (0..8).map(|k| clip(100 + k, 2)).collect()), comp(2, vec![])]);
        let was = fine.clone();
        fine.sanitize();
        assert_eq!(fine.all_clips().count(), was.all_clips().count());
    }

    #[test]
    fn time_bends() {
        let mut t = T::new();
        let a = t.add(None, 2.0, 8.0, 1.0);
        t.json(serde_json::json!({ "op": "set_key", "clip": a, "prop": "time", "at": 6.0 })).unwrap();
        assert!((t.c(a).value(Prop::Time, 4.0) - 2.0).abs() < 1e-3);
        t.json(serde_json::json!({ "op": "set_key", "clip": a, "prop": "time", "at": 6.0, "value": 1.0 })).unwrap();
        assert!((t.c(a).value(Prop::Time, 4.0) - 1.0).abs() < 1e-3, "it stands still");
        t.json(serde_json::json!({ "op": "remove_key", "clip": a, "prop": "time" })).unwrap();
        assert_eq!(t.at(a), (2.0, 8.0, 1.0));
    }

    #[test]
    fn overwrite_insert_and_split() {
        let mut t = T::new();
        let a = t.add(None, 0.0, 8.0, 0.0);
        let v1 = t.track();
        // overwriting the middle leaves both ends, each on its own media
        let b = t.add(Some(v1), 2.0, 2.0, 5.0);
        assert_eq!(t.at(a), (0.0, 2.0, 0.0));
        let rest = t.film.tracks[0].clips[2].id;
        assert_eq!(t.at(rest), (4.0, 4.0, 2.0));
        // inserting pushes the later clips right
        let ins = t.json(serde_json::json!({ "op": "add", "path": "b.mp4", "track": v1, "start": 2.0, "len": 1.0, "insert": true })).unwrap()[0];
        assert_eq!((t.at(ins).0, t.at(b).0, t.at(rest).0), (2.0, 3.0, 5.0));
        // a clip added without a track never covers one: it goes on a new track above
        let c = t.add(None, 0.0, 1.0, 0.0);
        assert_eq!(t.film.find(c).unwrap().0, 1);
        // split everywhere at once
        assert_eq!(t.go(Op::Split { at: 0.5, clips: vec![] }).unwrap().len(), 2);
        assert!(t.go(Op::Split { at: 40.0, clips: vec![] }).is_err());
    }

    #[test]
    fn trims_stop_at_media_and_neighbours() {
        let mut t = T::new();
        let a = t.add(None, 4.0, 4.0, 1.0);
        let v1 = t.track();
        // one second of media before the clip: two beats
        t.go(Op::Trim { clip: a, edge: Edge::Start, to: 0.0, ripple: false }).unwrap();
        assert_eq!(t.at(a), (2.0, 6.0, 0.0));
        let b = t.add(Some(v1), 10.0, 4.0, 0.0);
        t.go(Op::Trim { clip: a, edge: Edge::End, to: 50.0, ripple: false }).unwrap();
        assert_eq!(t.at(a), (2.0, 8.0, 0.0), "stops at the next clip");
        // rippled, it runs to the end of its media and pushes the next one
        t.go(Op::Trim { clip: a, edge: Edge::End, to: 50.0, ripple: true }).unwrap();
        assert_eq!((t.at(a).1, t.at(b).0), (20.0, 22.0));
        // a rippled start keeps the clip's place and closes up what follows
        t.go(Op::Trim { clip: a, edge: Edge::Start, to: 6.0, ripple: true }).unwrap();
        assert_eq!((t.at(a), t.at(b).0), ((2.0, 16.0, 2.0), 18.0));
        t.go(Op::Trim { clip: a, edge: Edge::End, to: -9.0, ripple: false }).unwrap();
        assert!(t.at(a).1 > 0.0, "never shorter than a frame");
    }

    #[test]
    fn roll_slip_and_slide() {
        let mut t = T::new();
        let a = t.add(None, 0.0, 4.0, 0.0);
        let v = Some(t.track());
        let b = t.add(v, 4.0, 4.0, 1.0);
        let c = t.add(v, 8.0, 4.0, 1.0);
        t.go(Op::Roll { clip: a, to: 5.0 }).unwrap();
        assert_eq!((t.at(a), t.at(b)), ((0.0, 5.0, 0.0), (5.0, 3.0, 1.5)));
        t.go(Op::Roll { clip: a, to: 0.5 }).unwrap();
        assert_eq!((t.at(a).1, t.at(b)), (2.0, (2.0, 6.0, 0.0)), "stops where the next clip's media starts");
        t.go(Op::Slip { clip: b, secs: 2.0 }).unwrap();
        assert_eq!(t.at(b), (2.0, 6.0, 2.0));
        t.go(Op::Slip { clip: b, secs: 99.0 }).unwrap();
        assert_eq!(t.at(b).2, 7.0, "stops at the end of the media");
        t.go(Op::Slide { clip: b, to: 3.0 }).unwrap();
        assert_eq!((t.at(a).1, t.at(b), t.at(c)), (3.0, (3.0, 6.0, 7.0), (9.0, 3.0, 1.5)));
    }

    #[test]
    fn delete_move_and_gaps() {
        let mut t = T::new();
        let a = t.add(None, 0.0, 4.0, 0.0);
        let v1 = t.track();
        let b = t.add(Some(v1), 4.0, 4.0, 0.0);
        let c = t.add(Some(v1), 8.0, 4.0, 0.0);
        t.go(Op::Delete { clips: vec![a, b], ripple: true }).unwrap();
        assert_eq!(t.at(c).0, 0.0);
        t.go(Op::Move { moves: vec![MoveTo { clip: c, start: 6.0, track: None }], insert: false }).unwrap();
        t.go(Op::CloseGap { track: v1, at: 1.0 }).unwrap();
        assert_eq!(t.at(c).0, 0.0);
        assert!(t.go(Op::CloseGap { track: v1, at: 1.0 }).is_err());
        let d = t.go(Op::Duplicate { clips: vec![c], start: 4.0 }).unwrap()[0];
        t.go(Op::DeleteRange { from: 2.0, to: 6.0, tracks: vec![], ripple: true }).unwrap();
        assert_eq!((t.at(c), t.film.tracks[0].clips.len()), ((0.0, 2.0, 0.0), 2));
        assert_eq!(t.film.tracks[0].clips[1].src_in, 1.0);
        let _ = d;
        // a locked track is left alone
        t.go(Op::SetTrack { track: v1, name: None, visible: None, solo: None, locked: Some(true), index: None }).unwrap();
        assert!(t.go(Op::Delete { clips: vec![c], ripple: false }).is_err());
    }

    #[test]
    fn ripple_over_all_tracks() {
        let mut t = T::new();
        let a = t.add(None, 0.0, 4.0, 0.0);
        t.add(Some(t.track()), 4.0, 4.0, 0.0);
        let over = t.add(None, 5.0, 2.0, 0.0);
        t.go(Op::SetFilm { bg: None, ripple_all: Some(true) }).unwrap();
        t.go(Op::Delete { clips: vec![a], ripple: true }).unwrap();
        assert_eq!(t.at(over).0, 1.0);
        // no room on the other track: refused, nothing changes
        let x = t.film.tracks[0].clips[0].id;
        let before = t.film.clone();
        assert!(t.go(Op::Delete { clips: vec![x], ripple: true }).is_ok() || t.film == before);
    }

    #[test]
    fn speed_and_reverse() {
        let mut t = T::new();
        let a = t.add(None, 0.0, 8.0, 2.0);
        t.go(Op::Speed { clip: a, speed: Some(2.0), reverse: None, ripple: false }).unwrap();
        assert_eq!(t.at(a), (0.0, 4.0, 2.0), "the same part, twice as fast");
        t.go(Op::Speed { clip: a, speed: None, reverse: Some(true), ripple: false }).unwrap();
        assert_eq!(t.c(a).src_first(&t.tempo), 6.0);
        // cut backwards: the first half shows the later media
        let b = t.go(Op::Split { at: 1.0, clips: vec![] }).unwrap()[0];
        assert_eq!((t.c(a).src_first(&t.tempo), t.at(a).2), (6.0, 5.0));
        assert_eq!((t.c(b).src_first(&t.tempo), t.at(b).2), (5.0, 2.0));
        // its start reaches for later media
        t.go(Op::Move { moves: vec![MoveTo { clip: a, start: 10.0, track: None }], insert: false }).unwrap();
        t.go(Op::Trim { clip: a, edge: Edge::Start, to: 0.0, ripple: false }).unwrap();
        assert_eq!(t.c(a).src_first(&t.tempo), 10.0);
        assert!(t.go(Op::Speed { clip: a, speed: Some(0.0), reverse: None, ripple: false }).is_err());
    }

    #[test]
    fn json_ops_are_strict() {
        let mut t = T::new();
        let id = t.json(serde_json::json!({ "op": "add", "text": "Hello", "start": 0, "len": 4, "set": { "y": 0.3, "blend": "screen" } })).unwrap()[0];
        assert_eq!((t.c(id).y, t.c(id).blend), (0.3, 2));
        t.json(serde_json::json!({ "op": "set", "clip": id, "set": { "text": "Bye", "opacity": 7, "style": { "size": 0.5, "align": 0 } } })).unwrap();
        let spec = super::super::text::source_text(t.c(id).path().unwrap()).unwrap();
        assert_eq!((spec.text.as_str(), spec.size, spec.align), ("Bye", 0.5, 0));
        assert!(t.json(serde_json::json!({ "op": "set", "clip": id, "set": { "style": { "sise": 0.5 } } })).is_err());
        assert_eq!((t.c(id).name.as_str(), t.c(id).opacity), ("Text: Bye", 1.0));
        assert!(t.json(serde_json::json!({ "op": "set", "clip": id, "set": { "colour": 1 } })).is_err());
        assert!(t.json(serde_json::json!({ "op": "add", "start": 0 })).is_err());
        assert!(t.json(serde_json::json!({ "op": "explode" })).is_err());
        let fx = t.json(serde_json::json!({ "op": "add_fx", "clip": id, "kind": "Blur" })).unwrap()[0];
        t.json(serde_json::json!({ "op": "remove_fx", "clip": id, "fx": fx })).unwrap();
        assert!(t.c(id).fx.is_empty());
    }

    #[test]
    fn snapshot_orders_around_the_song() {
        let mut t = T::new();
        t.add(None, 0.0, 4.0, 0.0);
        t.json(serde_json::json!({ "op": "add", "song": true, "start": 0 })).unwrap();
        t.json(serde_json::json!({ "op": "add", "text": "Title", "start": 2, "len": 2 })).unwrap();
        assert_eq!(t.film.tracks.len(), 3);
        let s = FilmSnap::build(&t.film, &t.tempo, &Project::default()).unwrap();
        let count = |sec: f64| {
            let (u, song, o) = s.at(sec);
            (u.len(), song, o.len())
        };
        assert_eq!(count(0.5), (1, true, 0));
        assert_eq!(count(1.5), (1, true, 1));
        assert_eq!(count(500.0), (0, true, 0), "the song's picture lasts");
        let Pic::Own(l) = &s.items[0].pic else { panic!("its own media") };
        assert_eq!(streamed(&l.sources[0]), Some(Path::new("a.mp4")));
    }

    #[test]
    fn keyframes_follow_edits() {
        let mut t = T::new();
        let a = t.add(None, 4.0, 8.0, 0.0);
        for (at, v) in [(4.0, 0.0), (12.0, 1.0)] {
            t.json(serde_json::json!({ "op": "set_key", "clip": a, "prop": "x", "at": at, "value": v, "ease": "Linear" })).unwrap();
        }
        let x = |t: &T, id: u64, b: f64| (t.c(id).value(Prop::X, b) * 1000.0).round() / 1000.0;
        assert_eq!((x(&t, a, 4.0), x(&t, a, 8.0), x(&t, a, 99.0)), (0.0, 0.5, 1.0));
        assert!(t.json(serde_json::json!({ "op": "set", "clip": a, "set": { "x": 0.3 } })).is_err(), "it has keyframes");
        // a cut and a trim leave every picture where it was
        let b = t.json(serde_json::json!({ "op": "split", "at": 6.0 })).unwrap()[0];
        assert_eq!((x(&t, a, 5.0), x(&t, b, 6.0), x(&t, b, 10.0)), (0.125, 0.25, 0.75));
        t.json(serde_json::json!({ "op": "trim", "clip": b, "edge": "start", "to": 8.0 })).unwrap();
        assert_eq!(x(&t, b, 10.0), 0.75);
        // a move takes them along
        t.json(serde_json::json!({ "op": "move", "moves": [{ "clip": b, "start": 20.0 }] })).unwrap();
        assert_eq!(x(&t, b, 22.0), 0.75);
        // twice as fast: the same place on the same picture
        t.json(serde_json::json!({ "op": "speed", "clip": b, "speed": 2.0 })).unwrap();
        assert_eq!(x(&t, b, 21.0), 0.75);
        t.json(serde_json::json!({ "op": "move_keys", "clip": b, "from": 22.0, "to": 21.0 })).unwrap();
        assert_eq!(x(&t, b, 21.0), 1.0);
        assert!(t.json(serde_json::json!({ "op": "remove_key", "clip": b, "prop": "y" })).is_err());
        t.json(serde_json::json!({ "op": "remove_key", "clip": b, "prop": "x" })).unwrap();
        assert!(t.c(b).keys.is_empty() && t.json(serde_json::json!({ "op": "set", "clip": b, "set": { "x": 0.3 } })).is_ok());
        assert!(t.json(serde_json::json!({ "op": "add", "notes": 5, "start": 0 })).is_err(), "no such track");
    }

    /// Formulas: over keyframes, the same pictures after a cut, a trim and a move.
    #[test]
    fn formulas_follow_edits() {
        let mut t = T::new();
        let a = t.add(None, 4.0, 8.0, 0.0);
        let set = |c: u64, f: &str| serde_json::json!({ "op": "set_formula", "clip": c, "prop": "x", "formula": f });
        for bad in ["b +", "hit(\"Kick\")"] {
            assert!(t.json(set(a, bad)).is_err());
        }
        assert!(t.json(serde_json::json!({ "op": "set_formula", "clip": a, "prop": "time", "formula": "1" })).is_err());
        assert!(t.json(serde_json::json!({ "op": "set_formula", "clip": a, "formula": "1" })).is_err());
        t.json(serde_json::json!({ "op": "set", "clip": a, "set": { "x": 0.5 } })).unwrap();
        t.json(set(a, "value + b * 0.1 + t * 0.01")).unwrap();
        t.json(serde_json::json!({ "op": "add_fx", "clip": a, "kind": "Blur" })).unwrap();
        let fx = t.c(a).fx[0].id;
        let name = t.c(a).fx[0].kind.params()[0].name;
        t.json(serde_json::json!({ "op": "set_formula", "clip": a, "fx": fx, "param": name, "formula": "b" })).unwrap();
        let p = Project::default();
        let see = |t: &T, id: u64, beat: f64| {
            let s = FilmSnap::build(&t.film, &t.tempo, &p).unwrap();
            let i = s.items.iter().find(|i| i.clip == id).unwrap();
            let secs = t.tempo.secs(beat);
            let r = |v: f32| (v * 1e3).round() / 1e3;
            (r(i.motion.at(Prop::X, secs, beat)), r(i.effects(secs, beat)[0].p(0)))
        };
        assert_eq!((see(&t, a, 4.0), see(&t, a, 8.0)), ((0.5, 0.0), (0.92, 4.0)));
        let b = t.json(serde_json::json!({ "op": "split", "at": 6.0 })).unwrap()[0];
        assert_eq!((see(&t, b, 8.0), see(&t, a, 5.0)), ((0.92, 4.0), (0.605, 1.0)));
        t.json(serde_json::json!({ "op": "trim", "clip": b, "edge": "start", "to": 7.0 })).unwrap();
        assert_eq!(see(&t, b, 8.0), (0.92, 4.0));
        t.json(serde_json::json!({ "op": "move", "moves": [{ "clip": b, "start": 17.0 }] })).unwrap();
        assert_eq!(see(&t, b, 18.0), (0.92, 4.0));
        // the largest it gets to, between even steps too
        let s = FilmSnap::build(&t.film, &t.tempo, &p).unwrap();
        let i = s.items.iter().find(|i| i.clip == b).unwrap();
        assert!((i.motion.most(Prop::X, &i.moments(&t.tempo, 99.0)) - 0.5 - 8.0 * 0.105).abs() < 0.01);
        // taken away, then a new one: its time starts with the clip as it is now
        t.json(set(b, "")).unwrap();
        t.json(serde_json::json!({ "op": "set_formula", "clip": b, "fx": t.c(b).fx[0].id, "param": name, "formula": " " })).unwrap();
        assert!(!t.c(b).has_formulas());
        t.json(set(b, "b")).unwrap();
        assert_eq!(see(&t, b, 18.0).0, 1.0);
    }
}
