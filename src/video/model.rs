//! Video settings of a project: per-track video, scenes (grid layouts) and cues.

use super::fx::VideoFx;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How each new note flips the video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlipMode {
    #[default]
    Off,
    /// Every other note mirrored left/right.
    AlternateH,
    /// Every other note upside down.
    AlternateV,
    /// Normal, left/right, both, upside down, repeat.
    Cycle,
    /// Notes above the root face one way, notes below it the other.
    ByPitch,
}

impl FlipMode {
    pub const ALL: [FlipMode; 5] = [Self::Off, Self::AlternateH, Self::AlternateV, Self::Cycle, Self::ByPitch];
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::AlternateH => "Alternate left/right",
            Self::AlternateV => "Alternate up/down",
            Self::Cycle => "Cycle all four",
            Self::ByPitch => "By pitch (above/below root)",
        }
    }
    /// (flip horizontally, flip vertically) for the `index`th note of a track.
    pub fn flips(self, index: u32, key: u8, root: f64) -> (bool, bool) {
        match self {
            Self::Off => (false, false),
            Self::AlternateH => (index % 2 == 1, false),
            Self::AlternateV => (false, index % 2 == 1),
            Self::Cycle => [(false, false), (true, false), (true, true), (false, true)][index as usize % 4],
            Self::ByPitch => ((key as f64) < root.round(), false),
        }
    }
}

/// What a cell shows after its note ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoteEnd {
    /// Freeze on the frame where the note ended.
    #[default]
    Hold,
    /// Keep playing the video until the next note.
    Play,
    /// Show nothing until the next note.
    Hide,
}

impl NoteEnd {
    pub const ALL: [NoteEnd; 3] = [Self::Hold, Self::Play, Self::Hide];
    pub fn label(self) -> &'static str {
        match self {
            Self::Hold => "Freeze on the last frame",
            Self::Play => "Keep playing",
            Self::Hide => "Hide",
        }
    }
}

/// Playback speed of the video for a note.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Speed {
    /// Follow the pitch when the sampler resamples (pitch and length change together),
    /// normal speed for the other pitch algorithms.
    #[default]
    Auto,
    Normal,
    FollowPitch,
}

impl Speed {
    pub const ALL: [Speed; 3] = [Self::Auto, Self::Normal, Self::FollowPitch];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (like the sampler)",
            Self::Normal => "Normal speed",
            Self::FollowPitch => "Follow pitch",
        }
    }
}

/// How the video fills its cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fit {
    /// Fill the cell, cropping the overflow.
    #[default]
    Cover,
    /// Show the whole video, with bars.
    Contain,
    /// Fill the cell, distorting the picture.
    Stretch,
}

impl Fit {
    pub const ALL: [Fit; 3] = [Self::Cover, Self::Contain, Self::Stretch];
    pub fn label(self) -> &'static str {
        match self {
            Self::Cover => "Fill (crop)",
            Self::Contain => "Fit (bars)",
            Self::Stretch => "Stretch",
        }
    }
}

/// Video settings of one track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackVideo {
    /// Older projects kept the video here; it now belongs to the sampler (moved on load).
    #[serde(rename = "source", skip_serializing)]
    pub legacy_source: Option<PathBuf>,
    pub enabled: bool,
    /// Start where the sampler's sample region starts, stop at its end (and play
    /// backwards when it's reversed).
    pub sync_sampler: bool,
    /// Extra offset into the video, in seconds.
    pub offset: f64,
    pub speed: Speed,
    pub flip: FlipMode,
    pub end: NoteEnd,
    pub fit: Fit,
    pub fx: Vec<VideoFx>,
}

impl Default for TrackVideo {
    fn default() -> Self {
        Self { legacy_source: None, enabled: true, sync_sampler: true, offset: 0.0, speed: Speed::Auto, flip: FlipMode::Off, end: NoteEnd::Hold, fit: Fit::Cover, fx: Vec::new() }
    }
}

/// A track's place in a scene, in grid cells. Later slots draw on top.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub track: u64,
    pub col: u32,
    pub row: u32,
    pub w: u32,
    pub h: u32,
}

/// A grid layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: u64,
    pub name: String,
    pub cols: u32,
    pub rows: u32,
    /// Space around cells, as a fraction of a cell.
    pub gap: f32,
    pub bg: [u8; 3],
    pub slots: Vec<Slot>,
}

impl Scene {
    /// Canvas rectangle (x0, y0, x1, y1) of a slot on a `w`×`h` canvas.
    pub fn slot_rect(&self, s: &Slot, w: f32, h: f32) -> [f32; 4] {
        let cw = w / self.cols.max(1) as f32;
        let ch = h / self.rows.max(1) as f32;
        let g = self.gap.clamp(0.0, 0.45) * cw.min(ch) * 0.5;
        [s.col as f32 * cw + g, s.row as f32 * ch + g, (s.col + s.w) as f32 * cw - g, (s.row + s.h) as f32 * ch - g]
    }

    /// Topmost slot covering a cell.
    pub fn slot_at(&self, col: u32, row: u32) -> Option<usize> {
        self.slots.iter().rposition(|s| col >= s.col && col < s.col + s.w && row >= s.row && row < s.row + s.h)
    }

    /// A near-square grid with one cell per track, in order.
    pub fn auto(id: u64, name: &str, tracks: &[u64]) -> Self {
        let n = tracks.len().max(1) as u32;
        let cols = (n as f64).sqrt().ceil() as u32;
        let rows = n.div_ceil(cols);
        let slots = tracks.iter().enumerate().map(|(i, t)| Slot { track: *t, col: i as u32 % cols, row: i as u32 / cols, w: 1, h: 1 }).collect();
        Self { id, name: name.to_string(), cols, rows, gap: 0.0, bg: [0, 0, 0], slots }
    }

    /// Resize the grid, dropping slots that no longer fit.
    pub fn set_size(&mut self, cols: u32, rows: u32) {
        self.cols = cols.clamp(1, 12);
        self.rows = rows.clamp(1, 12);
        let (c, r) = (self.cols, self.rows);
        self.slots.retain(|s| s.col < c && s.row < r);
        for s in self.slots.iter_mut() {
            s.w = s.w.min(c - s.col).max(1);
            s.h = s.h.min(r - s.row).max(1);
        }
    }

    /// Put `track` on the cells from (c0, r0) to (c1, r1) inclusive, replacing whatever
    /// slots those cells were fully covering.
    pub fn place(&mut self, track: u64, c0: u32, r0: u32, c1: u32, r1: u32) {
        let (col, row) = (c0.min(c1).min(self.cols - 1), r0.min(r1).min(self.rows - 1));
        let w = (c0.max(c1).min(self.cols - 1) - col) + 1;
        let h = (r0.max(r1).min(self.rows - 1) - row) + 1;
        self.slots.retain(|s| !(s.col >= col && s.row >= row && s.col + s.w <= col + w && s.row + s.h <= row + h));
        self.slots.push(Slot { track, col, row, w, h });
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transition {
    #[default]
    Cut,
    Crossfade,
    /// Tracks in both scenes glide from their old cell to the new one; the others fade.
    Morph,
    PushLeft,
    PushUp,
    Wipe,
    /// Cut with a white flash that fades out.
    Flash,
}

impl Transition {
    pub const ALL: [Transition; 7] = [Self::Cut, Self::Crossfade, Self::Morph, Self::PushLeft, Self::PushUp, Self::Wipe, Self::Flash];
    pub fn label(self) -> &'static str {
        match self {
            Self::Cut => "Cut",
            Self::Crossfade => "Crossfade",
            Self::Morph => "Morph (cells glide)",
            Self::PushLeft => "Push left",
            Self::PushUp => "Push up",
            Self::Wipe => "Wipe",
            Self::Flash => "Flash",
        }
    }
}

/// From `beat` on, show `scene`, getting there with `transition` over `len` beats.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    pub id: u64,
    pub beat: f64,
    pub scene: u64,
    pub transition: Transition,
    pub len: f64,
}

/// Video settings of the project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Empty: every track with video gets a cell of an automatic grid.
    pub scenes: Vec<Scene>,
    /// Sorted by beat. Before the first cue, the first scene shows.
    pub cues: Vec<Cue>,
    pub next_id: u64,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self { width: 1280, height: 720, fps: 30, scenes: Vec::new(), cues: Vec::new(), next_id: 1 }
    }
}

impl VideoSettings {
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
    pub fn scene(&self, id: u64) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.id == id)
    }
    pub fn scene_mut(&mut self, id: u64) -> Option<&mut Scene> {
        self.scenes.iter_mut().find(|s| s.id == id)
    }
    pub fn sort_cues(&mut self) {
        self.cues.sort_by(|a, b| a.beat.total_cmp(&b.beat));
    }
    /// Remove a scene and the cues that show it.
    pub fn remove_scene(&mut self, id: u64) {
        self.scenes.retain(|s| s.id != id);
        self.cues.retain(|c| c.scene != id);
    }
    /// Remove a track from every scene.
    pub fn forget_track(&mut self, track: u64) {
        for s in self.scenes.iter_mut() {
            s.slots.retain(|x| x.track != track);
        }
    }
    /// Map track ids (saving: id -> index, loading: index -> id).
    pub fn map_tracks(&mut self, f: impl Fn(u64) -> Option<u64>) {
        for s in self.scenes.iter_mut() {
            s.slots.retain_mut(|x| match f(x.track) {
                Some(t) => {
                    x.track = t;
                    true
                }
                None => false,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_and_resize() {
        let mut s = Scene::auto(1, "A", &[10, 11, 12]);
        assert_eq!((s.cols, s.rows), (2, 2));
        // a 2x1 slot over the top row replaces the two 1x1 slots there
        s.place(12, 1, 0, 0, 0);
        assert_eq!(s.slots.len(), 2);
        assert_eq!(s.slots.last().copied(), Some(Slot { track: 12, col: 0, row: 0, w: 2, h: 1 }));
        assert_eq!(s.slot_at(1, 0).map(|i| s.slots[i].track), Some(12));
        // a track may sit in several cells (clones)
        assert_eq!(s.slot_at(0, 1).map(|i| s.slots[i].track), Some(12));
        s.set_size(1, 1);
        assert_eq!(s.slots, vec![Slot { track: 12, col: 0, row: 0, w: 1, h: 1 }]);
    }

    /// Old projects stored the video on the track; it's read (to move it to the sampler)
    /// but never written back.
    #[test]
    fn legacy_track_source() {
        let v: TrackVideo = serde_json::from_str(r#"{"source":"a.mp4","flip":"Cycle"}"#).unwrap();
        assert_eq!(v.legacy_source.as_deref(), Some(std::path::Path::new("a.mp4")));
        assert_eq!(v.flip, FlipMode::Cycle);
        assert!(!serde_json::to_string(&v).unwrap().contains("source"));
    }

    #[test]
    fn flips() {
        assert_eq!((0..4).map(|i| FlipMode::Cycle.flips(i, 60, 60.0)).collect::<Vec<_>>(), vec![(false, false), (true, false), (true, true), (false, true)]);
        assert_eq!(FlipMode::AlternateH.flips(3, 60, 60.0), (true, false));
        assert_eq!(FlipMode::ByPitch.flips(0, 59, 60.0), (true, false));
        assert_eq!(FlipMode::ByPitch.flips(0, 64, 60.0), (false, false));
    }
}
