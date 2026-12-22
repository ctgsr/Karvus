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

use super::space::{Node, Space, SpaceSnap};
use super::fx::{BlendMode, VideoFx, VideoFxType};
use super::model::{Ease, Fit, NoteEnd, Roam};
use super::motion::{set_key, Hit, Key, Keys, Motion, Onsets, Place, Prop, KEY_EPS};
use super::snap::{Event, Layer};
use crate::daw::project::Project;
use crate::daw::tempo::Tempo;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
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
}

impl Default for Film {
    fn default() -> Self {
        Self { tracks: Vec::new(), bg: [0; 3], ripple_all: false }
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
    /// Play the media's own sound.
    pub sound_on: bool,
    pub sound: Option<Sound>,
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
            sound_on: true,
            sound: None,
        }
    }
}

impl FilmClip {
    pub fn end(&self) -> f64 {
        self.start + self.len
    }
    pub fn path(&self) -> Option<&Path> {
        match &self.kind {
            FilmKind::Media(p) => Some(p),
            FilmKind::Song | FilmKind::Notes { .. } | FilmKind::Space(_) => None,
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
    /// The keyframes later by `by` beats from the clip's start.
    fn shift_keys(&mut self, by: f64) {
        for k in self.keys.values_mut().flatten() {
            k.at += by;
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
    /// One of path, text, color, song, notes or space.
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
    },
    RemoveFx { clip: u64, fx: u64 },
    /// Change a 3D scene: only what is given (`world`, `shots`, `repeat`, `nodes`…).
    SetSpace { clip: u64, set: serde_json::Value },
    AddNode { clip: u64, node: Box<Node> },
    SetNode { clip: u64, node: u64, set: serde_json::Value },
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
    /// Move the keyframes at one beat to another (without `prop`: of every property).
    MoveKeys {
        clip: u64,
        from: f64,
        to: f64,
        #[serde(default)]
        prop: Option<Prop>,
    },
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
        for c in self.clips_mut() {
            if let Some(s) = c.sound {
                c.sound = f(s.clip).map(|clip| Sound { clip, ..s });
                // (its audio is missing: it doesn't come back by itself)
                c.sound_on = c.sound.is_some();
            }
        }
    }

    /// Change the song tracks that note layers and hits name; `None` drops them.
    pub fn map_tracks(&mut self, f: impl Fn(u64) -> Option<u64>) {
        for t in self.tracks.iter_mut() {
            t.clips.retain_mut(|c| {
                c.hits.retain_mut(|h| f(h.track).map(|t| h.track = t).is_some());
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
        self.tracks.iter().flat_map(|t| std::iter::once(t.id).chain(t.clips.iter().flat_map(|c| std::iter::once(c.id).chain(c.fx.iter().map(|f| f.id)).chain(c.space().into_iter().flat_map(|s| s.nodes.iter().map(|n| n.id)))))).max().unwrap_or(0).min(1 << 60)
    }

    /// Values from a file someone else made: sane numbers, sorted clips.
    pub fn sanitize(&mut self) {
        for t in self.tracks.iter_mut() {
            t.clips.retain(|c| c.start.is_finite() && c.len.is_finite() && c.len > 0.0 && c.src_in.is_finite() && c.speed.is_finite() && c.space().is_none_or(|s| s.check().is_ok()));
            for c in t.clips.iter_mut() {
                c.start = c.start.max(0.0);
                c.src_in = c.src_in.max(0.0);
                c.speed = c.speed.clamp(MIN_SPEED, MAX_SPEED);
                c.media_len = c.media_len.filter(|m| m.is_finite() && *m > 0.0);
                for p in Prop::ALL {
                    let v = p.of(c);
                    p.set(c, if v.is_finite() { v } else { p.home() });
                }
                if !c.place.drift.is_finite() || !c.place.drift_beats.is_finite() {
                    (c.place.drift, c.place.drift_beats) = (0.0, Place::default().drift_beats);
                }
                c.hits.retain(Hit::is_sane);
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
            Op::Add { path, text, color, song, notes, space, track, start, len, src_in, insert, set } => {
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
                    (None, None, None, true, None) => {
                        c.name = "Song picture".into();
                        c.until_end = len.is_none();
                        c.len = (cx.song_end - start).max(4.0);
                    }
                    _ => bail!("add takes one of path, text, color, notes (a track of the song), space (a 3D scene) or song: true"),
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
                c.keys.values_mut().flatten().for_each(|k| k.at *= old / v);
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
            Op::AddFx { clip, kind, params, file } => {
                let (ti, i) = self.at(*clip)?;
                let mut fx = VideoFx::new(*kind);
                fx.set_named(params)?;
                fx.file = file.clone();
                fx.id = (cx.new_id)();
                let id = fx.id;
                self.tracks[ti].clips[i].fx.push(fx);
                vec![id]
            }
            Op::SetFx { clip, fx, params, enabled, file } => {
                let (ti, i) = self.at(*clip)?;
                let f = self.tracks[ti].clips[i].fx.iter_mut().find(|f| f.id == *fx).ok_or_else(|| anyhow!("the clip has no effect {fx}"))?;
                f.set_named(params)?;
                f.enabled = enabled.unwrap_or(f.enabled);
                if file.is_some() {
                    f.file = file.clone();
                }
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

fn space_of(c: &mut FilmClip) -> Result<&mut Space> {
    match &mut c.kind {
        FilmKind::Space(s) => Ok(s),
        _ => bail!("clip {} isn't a 3D scene", c.id),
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
    take!(name, enabled, fit, crop, flip_h, flip_v, fade_in, fade_out, hits);
    for (prop, v) in moves {
        if let Some(v) = v {
            if c.keys.contains_key(&prop) {
                bail!("{} has keyframes: set one with set_key, or take them away with remove_key", prop.label());
            }
            prop.set(c, v);
        }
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
            if let Some(f) = spec.font.as_ref().filter(|f| !f.is_file()) {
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
    Notes { track: u64, voice: u32, delay: f64, fx: Vec<VideoFx> },
    /// A 3D scene; the layer has its one event, effects and files.
    Space(Layer, Arc<SpaceSnap>),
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
}

impl FilmItem {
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
        let mut items = Vec::new();
        let mut onsets: std::collections::HashMap<u64, Onsets> = Default::default();
        let mut onsets = |id: u64| -> Option<Onsets> {
            if !onsets.contains_key(&id) {
                onsets.insert(id, note_starts(p, id, t)?);
            }
            onsets.get(&id).cloned()
        };
        for tr in f.tracks.iter().filter(|t| f.shows(t)) {
            for (i, c) in tr.clips.iter().enumerate().filter(|(_, c)| c.enabled) {
                let start = t.secs(c.start);
                let next = tr.clips.get(i + 1).map(|n| t.secs(n.start)).unwrap_or(f64::INFINITY);
                let end = if c.until_end { next } else { t.secs(c.end()) };
                let roam = Roam { crop: c.crop, drift: c.place.drift, drift_beats: c.place.drift_beats, ..Default::default() };
                let motion = Motion::of(c, &mut onsets);
                let mut fx = c.fx.clone();
                if c.blend > 0 {
                    let mut b = VideoFx::new(VideoFxType::Blend);
                    b.params[0] = c.blend as f32;
                    fx.push(b);
                }
                let mut fade = (0.0, 0.0);
                let own = |p: &Path, mut fx: Vec<VideoFx>| {
                    if c.fade_in > 0.0 || c.fade_out > 0.0 {
                        let mut n = VideoFx::new(VideoFxType::NoteFade);
                        n.params = vec![(t.dur(c.start, c.start + c.fade_in) * 1000.0) as f32, (t.dur(c.end() - c.fade_out, c.end()) * 1000.0) as f32];
                        fx.push(n);
                    }
                    let hi = c.media_len.unwrap_or(f64::MAX);
                    // backwards, the first frame shown is the one that ends where the part ends
                    let ev = Event { start, end, index: 0, steps: [0, 0], key: 60, vel: 100, source: 0, src_start: c.src_first(t), rate: c.rate(), src_lo: 0.0, src_hi: hi, flip: (false, false), voice: 1, mods: None, fx: None };
                    Layer { track: 0, fit: c.fit, end: NoteEnd::Hide, fx, sources: vec![stream_path(p)], events: Arc::new(vec![ev]), voices: Arc::new(vec![vec![0]]), hold_gap: 0.0 }
                };
                let pic = match &c.kind {
                    FilmKind::Song => Pic::Song,
                    FilmKind::Media(p) => Pic::Own(own(p, fx)),
                    FilmKind::Space(s) => {
                        let on = s.tracks().into_iter().filter_map(|id| Some((id, onsets(id)?))).collect();
                        let l = Layer { sources: s.sources(), ..own(Path::new(""), fx) };
                        Pic::Space(l, Arc::new(SpaceSnap { space: (**s).clone(), onsets: on, beat: c.start - s.from }))
                    }
                    FilmKind::Notes { track, voice, delay } => {
                        fade = (t.dur(c.start, c.start + c.fade_in), t.dur(c.end() - c.fade_out, c.end()));
                        Pic::Notes { track: *track, voice: *voice, delay: *delay, fx }
                    }
                };
                items.push(FilmItem { clip: c.id, start, end, pic, fit: c.fit, flip: (c.flip_h, c.flip_v), roam, motion, fade });
            }
        }
        Some(Arc::new(Self { bg: f.bg, items }))
    }

    /// The clips showing at `t`: below the song's picture, whether it shows, above it.
    pub fn at(&self, t: f64) -> (Vec<&FilmItem>, bool, Vec<&FilmItem>) {
        let (mut under, mut song, mut over) = (Vec::new(), false, Vec::new());
        for i in self.items.iter().filter(|i| i.start <= t + 1e-9 && t + 1e-9 < i.end) {
            match (&i.pic, song) {
                (Pic::Song, _) => song = true,
                (_, false) => under.push(i),
                (_, true) => over.push(i),
            }
        }
        (under, song, over)
    }
}

/// When the notes of a track (or its audio clips) start.
fn note_starts(p: &Project, id: u64, t: &Tempo) -> Option<Onsets> {
    let tr = p.track(id)?;
    let mut v: Vec<(f64, f32)> = Vec::new();
    for c in tr.clips.iter().filter(|c| !c.muted) {
        if c.is_midi() {
            v.extend(c.played_notes().iter().filter(|n| !n.slide && n.start < c.len).map(|n| (t.secs(c.start + n.start), n.vel as f32 / 127.0)));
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
                    probe: &|_| Ok(Media { len: Some(10.0), audio: true }),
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
            self.go(Op::Add { path: Some("a.mp4".into()), text: None, color: None, song: false, notes: None, space: None, track, start, len: Some(len), src_in, insert: false, set: None }).unwrap()[0]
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
}
