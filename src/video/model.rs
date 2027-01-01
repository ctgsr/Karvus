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
    /// Mirrored on every other beat of the song (by where the note starts, not by count).
    ByBeat,
    /// Mirrored on every other bar.
    ByBar,
    /// The same way round on every note.
    AlwaysH,
    AlwaysV,
    AlwaysBoth,
}

impl FlipMode {
    pub const ALL: [FlipMode; 10] = [Self::Off, Self::AlwaysH, Self::AlwaysV, Self::AlwaysBoth, Self::AlternateH, Self::AlternateV, Self::Cycle, Self::ByPitch, Self::ByBeat, Self::ByBar];
    /// What a clip can choose for itself (an audio clip is one picture: nothing to alternate).
    pub fn for_clip(midi: bool) -> &'static [FlipMode] {
        if midi { &Self::ALL } else { &Self::ALL[..4] }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::AlternateH => "Alternate left/right",
            Self::AlternateV => "Alternate up/down",
            Self::Cycle => "Cycle all four",
            Self::ByPitch => "By pitch (above/below root)",
            Self::ByBeat => "Every other beat (by position)",
            Self::ByBar => "Every other bar (by position)",
            Self::AlwaysH => "Left/right",
            Self::AlwaysV => "Up/down",
            Self::AlwaysBoth => "Both ways",
        }
    }
    /// (flip horizontally, flip vertically) for the `index`th note of a track, starting at
    /// song beat `beat` (bars of `bpb` beats).
    pub fn flips(self, index: u32, key: u8, root: f64, beat: f64, bpb: f64) -> (bool, bool) {
        match self {
            Self::Off => (false, false),
            Self::AlternateH => (index % 2 == 1, false),
            Self::AlternateV => (false, index % 2 == 1),
            Self::Cycle => [(false, false), (true, false), (true, true), (false, true)][index as usize % 4],
            Self::ByPitch => ((key as f64) < root.round(), false),
            // a hair of slack so notes a tick early still count as on the beat
            Self::ByBeat => ((beat + 1e-3).floor() as i64 % 2 == 1, false),
            Self::ByBar => (((beat + 1e-3) / bpb.max(1.0)).floor() as i64 % 2 == 1, false),
            Self::AlwaysH => (true, false),
            Self::AlwaysV => (false, true),
            Self::AlwaysBoth => (true, true),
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
    /// Freeze through the short rests inside a phrase, go blank in the long rests between
    /// phrases (the track's own rhythm decides which is which).
    Smart,
    /// Like Smart, but keep playing through the short rests.
    SmartPlay,
}

impl NoteEnd {
    pub const ALL: [NoteEnd; 5] = [Self::Hold, Self::Play, Self::Hide, Self::Smart, Self::SmartPlay];
    pub fn label(self) -> &'static str {
        match self {
            Self::Hold => "Freeze on the last frame",
            Self::Play => "Keep playing",
            Self::Hide => "Hide",
            Self::Smart => "Smart: freeze in short rests, hide in long ones",
            Self::SmartPlay => "Smart: play in short rests, hide in long ones",
        }
    }
}

/// The longest rest (in beats) that still counts as part of a phrase, from the lengths of
/// a track's rests: sort them and cut at the widest jump between neighbouring lengths (at
/// least 2×, the longer one at least a beat). Without such a jump: all rests are held when
/// they are all under a beat, otherwise those under a bar.
pub fn phrase_gap(mut gaps: Vec<f64>) -> f64 {
    gaps.retain(|g| *g > 1e-6 && g.is_finite());
    if gaps.is_empty() {
        return f64::INFINITY;
    }
    gaps.sort_by(f64::total_cmp);
    let mut best: Option<(f64, f64)> = None;
    for w in gaps.windows(2) {
        let (lo, hi) = (w[0].max(1.0 / 16.0), w[1]);
        if hi < 1.0 {
            continue;
        }
        let ratio = hi / lo;
        if ratio >= 2.0 && best.is_none_or(|(r, _)| ratio > r) {
            best = Some((ratio, (lo * hi).sqrt()));
        }
    }
    // a rest of two beats or more is never held: the picture would sit frozen through it
    match best {
        Some((_, cut)) => cut.min(2.0),
        None if *gaps.last().unwrap() < 1.0 => f64::INFINITY,
        None => 1.0,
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
    /// Every note shows the first frame of its part, still.
    Still,
}

impl Speed {
    pub const ALL: [Speed; 4] = [Self::Auto, Self::Normal, Self::FollowPitch, Self::Still];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (like the sampler)",
            Self::Normal => "Normal speed",
            Self::FollowPitch => "Follow pitch",
            Self::Still => "Still picture (first frame)",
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
    /// Step through held notes (for a track played through an arpeggiator plugin).
    pub arp: Arp,
    /// Beats per arpeggio step.
    pub arp_rate: f64,
    /// How chords (notes starting together) show.
    pub chords: Chords,
    /// What the notes do to how see-through the picture is.
    pub opacity: NoteOpacity,
}

/// Opacity from the notes: how hard they are played (mapped as OtomadHelper does it, from a
/// range of velocities to a range of opacities), and the sampler's volume envelope.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteOpacity {
    pub velocity: bool,
    pub vel_low: f32,
    pub vel_high: f32,
    /// Opacity at `vel_low` and at `vel_high`.
    pub low: f32,
    pub high: f32,
    pub envelope: bool,
}

impl Default for NoteOpacity {
    fn default() -> Self {
        Self { velocity: false, vel_low: 0.0, vel_high: 127.0, low: 0.0, high: 1.0, envelope: false }
    }
}

impl NoteOpacity {
    /// The opacity of a note played this hard.
    pub fn of(&self, vel: u8) -> f32 {
        if !self.velocity {
            return 1.0;
        }
        let (v, span) = (vel as f32, self.vel_high - self.vel_low);
        // (no range: all or nothing at that velocity)
        let k = if span.abs() < 1e-3 { (v >= self.vel_high) as u8 as f32 } else { ((v - self.vel_low) / span).clamp(0.0, 1.0) };
        let o = self.low + (self.high - self.low) * k;
        if o.is_finite() { o.clamp(0.0, 1.0) } else { 1.0 }
    }
}

/// How a track's chords show in a cell (as OtomadHelper does it: the chord's top note shows
/// and the flips and rhythm looks step once per chord).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chords {
    /// Which note of a chord a single cell shows (voice cells still show one note each).
    pub show: ChordShow,
    /// Flips, spins and rhythm looks move on once per chord, not once per note.
    pub step_per_chord: bool,
    /// Notes starting within this many milliseconds of each other make one chord.
    pub window_ms: f32,
}

impl Default for Chords {
    fn default() -> Self {
        Self { show: ChordShow::Top, step_per_chord: true, window_ms: 15.0 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChordShow {
    /// The highest note (the melody, usually).
    #[default]
    Top,
    /// The lowest note (the bass).
    Bottom,
    /// The loudest note (the highest of equals).
    Loudest,
    /// The note that starts last (the old behaviour: the highest on a tie).
    Last,
}

impl ChordShow {
    pub const ALL: [ChordShow; 4] = [Self::Top, Self::Bottom, Self::Loudest, Self::Last];
    pub fn label(self) -> &'static str {
        match self {
            Self::Top => "Top note",
            Self::Bottom => "Bottom note",
            Self::Loudest => "Loudest note",
            Self::Last => "Last to start",
        }
    }
}

/// How the picture steps through held notes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arp {
    #[default]
    Off,
    Up,
    Down,
    UpDown,
    Random,
}

impl Arp {
    pub const ALL: [Arp; 5] = [Self::Off, Self::Up, Self::Down, Self::UpDown, Self::Random];
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (notes as written)",
            Self::Up => "Up",
            Self::Down => "Down",
            Self::UpDown => "Up and down",
            Self::Random => "Random",
        }
    }

    /// Which of `n` held notes (sorted low to high) step `k` shows.
    pub fn pick(self, k: u64, n: usize) -> usize {
        let n64 = n.max(1) as u64;
        match self {
            Self::Off | Self::Up => (k % n64) as usize,
            Self::Down => n - 1 - (k % n64) as usize,
            Self::UpDown => {
                if n < 2 {
                    return 0;
                }
                let period = 2 * n64 - 2;
                let i = k % period;
                (if i < n64 { i } else { period - i }) as usize
            }
            Self::Random => {
                let mut x = k.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                x ^= x >> 29;
                (x % n64) as usize
            }
        }
    }
}

impl TrackVideo {
    /// Add an effect at the end of the chain, with a fresh id. Returns the id.
    pub fn add_fx(&mut self, mut fx: super::fx::VideoFx) -> u64 {
        fx.id = crate::collab::ids::after(self.fx.iter().map(|f| f.id).max().unwrap_or(0));
        let id = fx.id;
        self.fx.push(fx);
        id
    }

    /// Give effects from older files (id 0) or duplicated ids ids of their own.
    pub fn fix_ids(&mut self) {
        let mut next = self.fx.iter().map(|f| f.id).max().unwrap_or(0);
        let mut seen = std::collections::HashSet::new();
        for f in self.fx.iter_mut() {
            if f.id == 0 || !seen.insert(f.id) {
                next += 1;
                f.id = next;
                seen.insert(next);
            }
        }
    }
}

impl Default for TrackVideo {
    fn default() -> Self {
        Self { legacy_source: None, enabled: true, sync_sampler: true, offset: 0.0, speed: Speed::Auto, flip: FlipMode::AlternateH, end: NoteEnd::Smart, fit: Fit::Cover, fx: Vec::new(), arp: Arp::Off, arp_rate: 0.25, chords: Chords::default(), opacity: NoteOpacity::default() }
    }
}

/// What a new track's picture starts with (Settings > Video).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewTrack {
    pub speed: Speed,
    pub flip: FlipMode,
    pub end: NoteEnd,
    pub fit: Fit,
    pub flip_per_chord: bool,
}

impl Default for NewTrack {
    fn default() -> Self {
        let v = TrackVideo::default();
        Self { speed: v.speed, flip: v.flip, end: v.end, fit: v.fit, flip_per_chord: v.chords.step_per_chord }
    }
}

impl NewTrack {
    pub fn apply(&self, v: &mut TrackVideo) {
        (v.speed, v.flip, v.end, v.fit, v.chords.step_per_chord) = (self.speed, self.flip, self.end, self.fit, self.flip_per_chord);
    }
    pub fn video(&self) -> TrackVideo {
        let mut v = TrackVideo::default();
        self.apply(&mut v);
        v
    }
}

/// A track's place in a grid, in cells. Later slots draw on top.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub track: u64,
    pub col: u32,
    pub row: u32,
    pub w: u32,
    pub h: u32,
    /// 0: the track's latest note. k ≥ 1: only the notes of voice k, so a chord (or any
    /// overlapping notes) spreads over several cells. Voice 1 takes the lowest note.
    #[serde(default)]
    pub voice: u32,
    /// Trail: show the track this many beats late (an echo of the cell).
    #[serde(default)]
    pub delay: f64,
    #[serde(default = "one")]
    pub opacity: f32,
    /// The picture inside the cell: zoom, move, turn, mirror.
    #[serde(default, skip_serializing_if = "Lens::is_default")]
    pub lens: Lens,
    /// The cell itself: move, scale, turn, crop the source, drift around.
    #[serde(default, skip_serializing_if = "Roam::is_default")]
    pub roam: Roam,
    /// Off the grid: where it sits instead (x0, y0, x1, y1), as fractions of its layer's area.
    /// `None`: in its cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free: Option<[f32; 4]>,
    /// In parts of cells: column, row, width and height in eighths of one. `None`: whole cells, as
    /// `col`, `row`, `w` and `h` say (which are then the cells around it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eighths: Option<[u32; 4]>,
    /// Its own gap instead of the grid's: the share of its size left empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<f32>,
}

fn one() -> f32 {
    1.0
}

impl Slot {
    pub fn new(track: u64, col: u32, row: u32, w: u32, h: u32) -> Self {
        Self { track, col, row, w, h, voice: 0, delay: 0.0, opacity: 1.0, lens: Lens::default(), roam: Roam::default(), free: None, eighths: None, gap: None }
    }

    /// Its own box, if it is off the grid (kept to sizes that can be drawn: files can say anything).
    pub fn free_box(&self) -> Option<[f32; 4]> {
        let b = self.free.filter(|b| b.iter().all(|v| v.is_finite()))?;
        let (x, y) = (b[0].min(b[2]).clamp(-8.0, 8.0), b[1].min(b[3]).clamp(-8.0, 8.0));
        Some([x, y, x + (b[2] - b[0]).abs().clamp(MIN_BOX, 8.0), y + (b[3] - b[1]).abs().clamp(MIN_BOX, 8.0)])
    }

    /// Where it is in the grid (column, row, width, height in eighths of a cell), or None off it.
    pub fn cells(&self) -> Option<[u32; 4]> {
        // (files can say anything)
        self.free.is_none().then(|| self.eighths.map_or([self.col, self.row, self.w, self.h].map(|v| v.saturating_mul(8)), |e| e.map(|v| v.min(4096))))
    }

    /// Put it at `b` (fractions of its layer's area, before the gap: `Grid::around`): what moved and
    /// scaled it before is then part of that box.
    pub fn set_free(&mut self, b: [f32; 4]) {
        self.free = Some(b);
        (self.roam.x, self.roam.y, self.roam.scale) = (0.0, 0.0, 1.0);
    }

    /// To this place in the grid (in eighths of a cell), and no longer moved or scaled (it stays
    /// turned).
    pub fn set_cells(&mut self, e: [u32; 4]) {
        let [col, row, w, h] = e;
        self.free = None;
        self.eighths = e.iter().any(|v| v % 8 != 0).then_some(e);
        (self.col, self.row) = (col / 8, row / 8);
        (self.w, self.h) = ((col + w).div_ceil(8) - self.col, (row + h).div_ceil(8) - self.row);
        (self.roam.x, self.roam.y, self.roam.scale) = (0.0, 0.0, 1.0);
    }
}

/// The smallest side of a free box, as a fraction of its layer's area.
pub const MIN_BOX: f32 = 0.01;

/// How a cell frames its picture; the cell stays where it is.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lens {
    /// 1 = the track's fit.
    pub zoom: f32,
    /// Moves the picture, in cell widths / heights.
    pub x: f32,
    pub y: f32,
    /// Degrees.
    pub rotate: f32,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Default for Lens {
    fn default() -> Self {
        Self { zoom: 1.0, x: 0.0, y: 0.0, rotate: 0.0, flip_h: false, flip_v: false }
    }
}

impl Lens {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Moves the cell itself (its picture goes along).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Roam {
    /// Offset in cell widths / heights.
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    /// Degrees (the cell turns, not only its picture).
    pub rotate: f32,
    /// Cut from the source's left, top, right, bottom (fractions).
    pub crop: [f32; 4],
    /// Wander around its place, in cell sizes…
    pub drift: f32,
    /// …once per this many beats.
    pub drift_beats: f32,
}

impl Default for Roam {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, scale: 1.0, rotate: 0.0, crop: [0.0; 4], drift: 0.0, drift_beats: 8.0 }
    }
}

impl Roam {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The cell rectangle moved and scaled (rotation and drift are applied when drawing).
    pub fn apply(&self, r: [f32; 4]) -> [f32; 4] {
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        let (cx, cy) = ((r[0] + r[2]) * 0.5 + self.x * w, (r[1] + r[3]) * 0.5 + self.y * h);
        let s = self.scale.max(0.01) * 0.5;
        [cx - w * s, cy - h * s, cx + w * s, cy + h * s]
    }

    /// How far the drift has it from its place at `t`, in widths and heights of its box.
    pub fn wander(&self, t: f64, spb: f64) -> (f32, f32) {
        if self.drift <= 0.0 {
            return (0.0, 0.0);
        }
        let ph = (t / (self.drift_beats.max(0.25) as f64 * spb).max(1e-3) * std::f64::consts::TAU) as f32;
        (self.drift * ph.sin(), self.drift * (ph * 0.73 + 1.3).sin())
    }

    /// Source rectangle left after the crop, as fractions (u0, v0, u1, v1).
    pub fn crop_rect(&self) -> [f32; 4] {
        let c = self.crop.map(|v| v.clamp(0.0, 0.95));
        let (u0, v0) = (c[0], c[1]);
        let (u1, v1) = ((1.0 - c[2]).max(u0 + 0.05), (1.0 - c[3]).max(v0 + 0.05));
        [u0, v0, u1.min(1.0), v1.min(1.0)]
    }
}

/// Cells and the tracks placed on them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Grid {
    pub cols: u32,
    pub rows: u32,
    /// Space around cells: see `gap_each`.
    pub gap: f32,
    /// The gap is a share of each clip's own width and height. Off (files from before this was
    /// so): one width all around, a share of a cell's shorter side.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gap_each: bool,
    /// Into how many parts cells are divided for placing clips (1, 2, 4 or 8).
    #[serde(default = "whole", skip_serializing_if = "is_whole")]
    pub sub: u32,
    pub slots: Vec<Slot>,
}

fn whole() -> u32 {
    1
}

fn is_whole(n: &u32) -> bool {
    *n == 1
}

impl Default for Grid {
    fn default() -> Self {
        Self { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: Vec::new() }
    }
}

impl Grid {
    pub fn new(cols: u32, rows: u32) -> Self {
        Self { cols: cols.clamp(1, 16), rows: rows.clamp(1, 16), ..Default::default() }
    }

    /// Rectangle (x0, y0, x1, y1) of a slot when the grid covers `area` (x0, y0, x1, y1).
    pub fn slot_rect_in(&self, s: &Slot, area: [f32; 4]) -> [f32; 4] {
        let (w, h) = (area[2] - area[0], area[3] - area[1]);
        let share = self.share(s);
        let inset = |r: [f32; 4]| {
            let (x, y) = ((r[2] - r[0]) * share.unwrap_or(0.0) * 0.5, (r[3] - r[1]) * share.unwrap_or(0.0) * 0.5);
            [r[0] + x, r[1] + y, r[2] - x, r[3] - y]
        };
        if let Some(b) = s.free_box() {
            return inset([area[0] + b[0] * w, area[1] + b[1] * h, area[0] + b[2] * w, area[1] + b[3] * h]);
        }
        let cw = w / self.cols.max(1) as f32;
        let ch = h / self.rows.max(1) as f32;
        if let Some(e) = s.cells().filter(|_| share.is_some() || s.eighths.is_some()) {
            let [c, r, sw, sh] = e.map(|v| v as f32 / 8.0);
            return inset([area[0] + c * cw, area[1] + r * ch, area[0] + (c + sw.max(0.125)) * cw, area[1] + (r + sh.max(0.125)) * ch]);
        }
        let g = self.gap.clamp(0.0, 0.45) * cw.min(ch) * 0.5;
        [area[0] + s.col as f32 * cw + g, area[1] + s.row as f32 * ch + g, area[0] + (s.col + s.w) as f32 * cw - g, area[1] + (s.row + s.h) as f32 * ch - g]
    }

    /// The share of its size a clip leaves empty (None: the gap is one width for all).
    fn share(&self, s: &Slot) -> Option<f32> {
        let g = s.gap.or(self.gap_each.then_some(self.gap))?;
        Some(if g.is_finite() { g.clamp(0.0, 0.95) } else { 0.0 })
    }

    /// The box whose clip shows at `r`: the gap around it added (in any unit).
    pub fn around(&self, s: &Slot, r: [f32; 4]) -> [f32; 4] {
        let k = self.share(s).map_or(0.0, |g| (1.0 / (1.0 - g) - 1.0) * 0.5);
        let (x, y) = ((r[2] - r[0]) * k, (r[3] - r[1]) * k);
        [r[0] - x, r[1] - y, r[2] + x, r[3] + y]
    }

    /// How many eighths of a cell one step is, with cells divided as they are.
    pub fn step(&self) -> u32 {
        8 / if matches!(self.sub, 2 | 4 | 8) { self.sub } else { 1 }
    }

    /// Rectangle of a slot on a `w`×`h` canvas the grid fills.
    pub fn slot_rect(&self, s: &Slot, w: f32, h: f32) -> [f32; 4] {
        self.slot_rect_in(s, [0.0, 0.0, w, h])
    }

    /// Topmost slot covering a cell (those off the grid don't count).
    pub fn slot_at(&self, col: u32, row: u32) -> Option<usize> {
        self.slots.iter().rposition(|s| s.cells().is_some_and(|[c, r, w, h]| (col + 1) * 8 > c && col * 8 < c + w && (row + 1) * 8 > r && row * 8 < r + h))
    }

    /// Resize the grid, dropping slots that no longer fit (those off the grid stay).
    pub fn set_size(&mut self, cols: u32, rows: u32) {
        self.cols = cols.clamp(1, 16);
        self.rows = rows.clamp(1, 16);
        let (c, r) = (self.cols, self.rows);
        self.slots.retain(|s| s.free.is_some() || (s.col < c && s.row < r));
        for s in self.slots.iter_mut() {
            (s.col, s.row) = (s.col.min(c - 1), s.row.min(r - 1));
            s.w = s.w.min(c - s.col).max(1);
            s.h = s.h.min(r - s.row).max(1);
            if let Some([x, y, sw, sh]) = s.eighths {
                let one = |at: u32, size: u32, n: u32| {
                    let size = size.clamp(1, n * 8);
                    (at.min(n * 8 - size), size)
                };
                let ((x, sw), (y, sh)) = (one(x, sw, c), one(y, sh, r));
                s.eighths = Some([x, y, sw, sh]);
            }
        }
    }

    /// Put `track` on the cells from (c0, r0) to (c1, r1) inclusive, replacing whatever
    /// slots those cells were fully covering.
    #[cfg(test)]
    pub fn place(&mut self, track: u64, c0: u32, r0: u32, c1: u32, r1: u32) {
        let (col, row) = (c0.min(c1).min(self.cols - 1), r0.min(r1).min(self.rows - 1));
        let w = (c0.max(c1).min(self.cols - 1) - col) + 1;
        let h = (r0.max(r1).min(self.rows - 1) - row) + 1;
        self.place_at(track, [col, row, w, h].map(|v| v * 8));
    }

    /// `place` by eighths of a cell: column, row, width, height.
    pub fn place_at(&mut self, track: u64, e: [u32; 4]) {
        let [col, row, w, h] = e;
        self.slots.retain(|s| s.cells().is_none_or(|c| !(c[0] >= col && c[1] >= row && c[0] + c[2] <= col + w && c[1] + c[3] <= row + h)));
        let mut s = Slot::new(track, 0, 0, 1, 1);
        s.set_cells(e);
        self.slots.push(s);
    }

    /// Change each slot's track with `f`; slots it maps to None are dropped.
    pub fn map_tracks(&mut self, mut f: impl FnMut(u64) -> Option<u64>) {
        self.slots.retain_mut(|x| match f(x.track) {
            Some(t) => {
                x.track = t;
                true
            }
            None => false,
        });
    }

    /// A near-square grid with one cell per track, in order.
    pub fn auto(tracks: &[u64]) -> Self {
        let n = tracks.len().max(1) as u32;
        let cols = (n as f64).sqrt().ceil() as u32;
        let rows = n.div_ceil(cols);
        let slots = tracks.iter().enumerate().map(|(i, t)| Slot::new(*t, i as u32 % cols, i as u32 / cols, 1, 1)).collect();
        Self { cols, rows, slots, ..Default::default() }
    }
}

/// A sub-scene: another grid drawn on top of the scene's own, over part or all of the
/// frame. Its empty cells are see-through, so a full-frame video can sit behind a 3×3 of
/// samples with a 4×4 above that.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubScene {
    pub id: u64,
    pub name: String,
    #[serde(flatten)]
    pub grid: Grid,
    /// Where it sits, as fractions of the frame (x0, y0, x1, y1).
    #[serde(default = "full")]
    pub area: [f32; 4],
    #[serde(default = "one")]
    pub opacity: f32,
    #[serde(default = "yes")]
    pub visible: bool,
    /// Fill its area with a colour first (otherwise the layers below show through).
    #[serde(default)]
    pub bg: Option<[u8; 3]>,
}

fn full() -> [f32; 4] {
    [0.0, 0.0, 1.0, 1.0]
}
fn yes() -> bool {
    true
}

/// One thing to draw: a slot's track (with its cell rectangle and opacity), or a colour fill.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub slot: Option<Slot>,
    pub fill: [u8; 3],
    pub rect: [f32; 4],
    pub alpha: f32,
    /// Which layer (0 = the base grid, then the sub-scenes): transitions match cells by
    /// track, voice and layer.
    pub layer: usize,
}

/// A scene: a grid layout, with sub-scenes on top.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: u64,
    pub name: String,
    /// The base grid (it always fills the frame).
    #[serde(flatten)]
    pub grid: Grid,
    pub bg: [u8; 3],
    /// Drawn above the base grid, in order.
    #[serde(default)]
    pub layers: Vec<SubScene>,
}

impl Scene {
    /// A near-square grid with one cell per track, in order.
    pub fn auto(id: u64, name: &str, tracks: &[u64]) -> Self {
        Self { id, name: name.to_string(), grid: Grid::auto(tracks), bg: [0, 0, 0], layers: Vec::new() }
    }

    /// The base grid (`None`) or sub-scene `i`.
    pub fn grid_mut(&mut self, layer: Option<usize>) -> Option<&mut Grid> {
        match layer {
            None => Some(&mut self.grid),
            Some(i) => self.layers.get_mut(i).map(|l| &mut l.grid),
        }
    }

    /// Everything to draw on a `w`×`h` canvas, bottom to top (the background not included).
    pub fn cells(&self, w: f32, h: f32) -> Vec<Cell> {
        let mut out: Vec<Cell> = self.grid.slots.iter().map(|s| Cell { slot: Some(*s), fill: [0; 3], rect: s.roam.apply(self.grid.slot_rect(s, w, h)), alpha: s.opacity, layer: 0 }).collect();
        for (li, l) in self.layers.iter().enumerate().filter(|(_, l)| l.visible && l.opacity > 0.0) {
            let a = l.area;
            let area = [a[0].min(a[2]) * w, a[1].min(a[3]) * h, a[0].max(a[2]) * w, a[1].max(a[3]) * h];
            if let Some(bg) = l.bg {
                out.push(Cell { slot: None, fill: bg, rect: area, alpha: l.opacity, layer: li + 1 });
            }
            for s in &l.grid.slots {
                out.push(Cell { slot: Some(*s), fill: [0; 3], rect: s.roam.apply(l.grid.slot_rect_in(s, area)), alpha: s.opacity * l.opacity, layer: li + 1 });
            }
        }
        out
    }

    /// Change every slot's track with `f` (base grid and sub-scenes); None drops the slot.
    pub fn map_tracks(&mut self, mut f: impl FnMut(u64) -> Option<u64>) {
        self.grid.map_tracks(&mut f);
        for l in self.layers.iter_mut() {
            l.grid.map_tracks(&mut f);
        }
    }

    /// This scene as sub-scenes to stack on another one: its grid over the whole frame
    /// (filled with its background), then its own sub-scenes. `id` gives each a new id.
    pub fn to_layers(&self, mut id: impl FnMut() -> u64) -> Vec<SubScene> {
        let base = SubScene { id: id(), name: self.name.clone(), grid: self.grid.clone(), area: full(), opacity: 1.0, visible: true, bg: None };
        let mut out = vec![base];
        out.extend(self.layers.iter().map(|l| SubScene { id: id(), name: format!("{} {}", self.name, l.name), ..l.clone() }));
        out
    }

    /// A sub-scene as a scene of its own (its grid over the whole frame).
    pub fn from_layer(id: u64, l: &SubScene) -> Self {
        Self { id, name: l.name.clone(), grid: l.grid.clone(), bg: l.bg.unwrap_or([0, 0, 0]), layers: Vec::new() }
    }

    /// Add a sub-scene over the whole frame.
    pub fn add_layer(&mut self, id: u64, cols: u32, rows: u32) -> usize {
        let n = self.layers.len() + 1;
        self.layers.push(SubScene { id, name: format!("Layer {n}"), grid: Grid::new(cols, rows), area: full(), opacity: 1.0, visible: true, bg: None });
        self.layers.len() - 1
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
    /// Like Morph, but cells that are new fly in from the nearest edge (and the ones that
    /// leave fly out).
    Land,
    /// The new scene grows out of the middle.
    Zoom,
    /// A circle opens from the middle.
    Iris,
    /// A hand sweeps round from twelve o'clock.
    Clock,
    /// Vertical slats turn over.
    Blinds,
    /// Pixel by pixel, in random order.
    Dissolve,
    /// Torn, shifted bands, switching half way.
    Glitch,
    /// A wipe from the top left corner.
    Diagonal,
    /// Like Morph, but new cells grow out of their middles (and leaving ones shrink away).
    Grow,
}

impl Transition {
    pub const ALL: [Transition; 16] = [Self::Cut, Self::Crossfade, Self::Morph, Self::Land, Self::Grow, Self::PushLeft, Self::PushUp, Self::Wipe, Self::Diagonal, Self::Clock, Self::Iris, Self::Zoom, Self::Blinds, Self::Dissolve, Self::Glitch, Self::Flash];
    pub fn label(self) -> &'static str {
        match self {
            Self::Cut => "Cut",
            Self::Crossfade => "Crossfade",
            Self::Morph => "Morph (cells glide)",
            Self::PushLeft => "Push left",
            Self::PushUp => "Push up",
            Self::Wipe => "Wipe",
            Self::Flash => "Flash",
            Self::Land => "Land (cells fly in)",
            Self::Zoom => "Zoom in",
            Self::Iris => "Iris",
            Self::Clock => "Clock wipe",
            Self::Blinds => "Blinds",
            Self::Dissolve => "Dissolve",
            Self::Glitch => "Glitch",
            Self::Diagonal => "Diagonal wipe",
            Self::Grow => "Grow (cells grow in)",
        }
    }
}

/// How a transition moves over its length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ease {
    /// Smooth for moves and wipes, even for fades (as before there was a choice).
    #[default]
    Auto,
    Linear,
    /// Slow start.
    In,
    /// Slow end.
    Out,
    InOut,
    /// Goes a little past the end and settles back.
    Back,
    Bounce,
    Elastic,
    /// Four jumps, no in-between.
    Steps,
    /// Stays until the next one.
    Hold,
    /// A curve pulled by two handles, x and y of each in thousandths (as `cubic-bezier`).
    Curve([i16; 4]),
}

impl Ease {
    pub const ALL: [Ease; 10] = [Self::Auto, Self::Linear, Self::In, Self::Out, Self::InOut, Self::Back, Self::Bounce, Self::Elastic, Self::Steps, Self::Hold];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Linear => "Linear",
            Self::In => "Ease in",
            Self::Out => "Ease out",
            Self::InOut => "Ease in-out",
            Self::Back => "Overshoot",
            Self::Bounce => "Bounce",
            Self::Elastic => "Elastic",
            Self::Steps => "Steps",
            Self::Hold => "Hold",
            Self::Curve(_) => "Own curve",
        }
    }
    /// Progress `p` (0..1) through the curve. Back and Elastic go past 1 on the way.
    /// `fade`: the transition blends (Auto is linear there).
    pub fn apply(self, p: f64, fade: bool) -> f64 {
        let p = p.clamp(0.0, 1.0);
        match self {
            Self::Auto if fade => p,
            Self::Auto => p * p * (3.0 - 2.0 * p),
            Self::Linear => p,
            Self::In => p * p * p,
            Self::Out => 1.0 - (1.0 - p).powi(3),
            Self::InOut => {
                if p < 0.5 {
                    4.0 * p * p * p
                } else {
                    1.0 - (-2.0 * p + 2.0).powi(3) / 2.0
                }
            }
            Self::Back => {
                let (c1, c3) = (1.70158, 2.70158);
                1.0 + c3 * (p - 1.0).powi(3) + c1 * (p - 1.0).powi(2)
            }
            Self::Bounce => {
                let (n, d) = (7.5625, 2.75);
                if p < 1.0 / d {
                    n * p * p
                } else if p < 2.0 / d {
                    let q = p - 1.5 / d;
                    n * q * q + 0.75
                } else if p < 2.5 / d {
                    let q = p - 2.25 / d;
                    n * q * q + 0.9375
                } else {
                    let q = p - 2.625 / d;
                    n * q * q + 0.984375
                }
            }
            Self::Elastic => {
                if p <= 0.0 || p >= 1.0 {
                    p
                } else {
                    2f64.powf(-10.0 * p) * ((p * 10.0 - 0.75) * std::f64::consts::TAU / 3.0).sin() + 1.0
                }
            }
            Self::Steps => (p * 4.0).floor().min(4.0) / 4.0,
            Self::Hold => (p >= 1.0) as u8 as f64,
            Self::Curve(c) => {
                let [x1, y1, x2, y2] = c.map(|v| v as f64 / 1000.0);
                let (x1, x2) = (x1.clamp(0.0, 1.0), x2.clamp(0.0, 1.0));
                let at = |a: f64, b: f64, u: f64| 3.0 * a * u * (1.0 - u) * (1.0 - u) + 3.0 * b * u * u * (1.0 - u) + u * u * u;
                // x only ever goes up, so halving finds it
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..40 {
                    let m = (lo + hi) * 0.5;
                    if at(x1, x2, m) < p { lo = m } else { hi = m }
                }
                if p >= 1.0 { 1.0 } else { at(y1, y2, (lo + hi) * 0.5) }
            }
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
    #[serde(default)]
    pub ease: Ease,
    /// The transition runs before the beat and lands on it (a lead-in), instead of after.
    #[serde(default)]
    pub lead: bool,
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
    /// The Video mode's timeline. Empty: the video is the song's picture alone.
    #[serde(skip_serializing_if = "super::film::Film::is_unused")]
    pub film: super::film::Film,
    pub next_id: u64,
    /// Motion blur: frames averaged per output frame (0 or 1: off).
    pub motion_blur: u32,
    /// How much of a frame's time the blur spans (0..1, like a camera shutter).
    pub shutter: f32,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self { width: 1280, height: 720, fps: 30, scenes: Vec::new(), cues: Vec::new(), film: Default::default(), next_id: 1, motion_blur: 0, shutter: 0.5 }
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
        self.film.map_tracks(|t| (t != track).then_some(t));
        for s in self.scenes.iter_mut() {
            s.grid.slots.retain(|x| x.track != track);
            for l in s.layers.iter_mut() {
                l.grid.slots.retain(|x| x.track != track);
            }
        }
    }
    /// Map track ids (saving: id -> index, loading: index -> id).
    pub fn map_tracks(&mut self, f: impl Fn(u64) -> Option<u64>) {
        self.film.map_tracks(&f);
        for s in self.scenes.iter_mut() {
            s.map_tracks(&f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gap is a share of each clip's own size, unless the file is from before that; clips can
    /// have one of their own, and sit on parts of cells.
    #[test]
    fn gaps_and_parts_of_cells() {
        let near = |a: [f32; 4], b: [f32; 4]| assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3), "{a:?} is not {b:?}");
        let old: Grid = serde_json::from_str(r#"{"cols":2,"rows":1,"gap":0.2,"slots":[{"track":1,"col":0,"row":0,"w":2,"h":1}]}"#).unwrap();
        near(old.slot_rect(&old.slots[0], 400.0, 100.0), [10.0, 10.0, 390.0, 90.0]);
        assert!(!serde_json::to_string(&old).unwrap().contains("gap_each"));
        let mut g = Grid { gap_each: true, ..old };
        near(g.slot_rect(&g.slots[0], 400.0, 100.0), [40.0, 10.0, 360.0, 90.0]);
        g.slots[0].gap = Some(0.5);
        near(g.slot_rect(&g.slots[0], 400.0, 100.0), [100.0, 25.0, 300.0, 75.0]);
        near(g.around(&g.slots[0], [100.0, 25.0, 300.0, 75.0]), [0.0, 0.0, 400.0, 100.0]);
        // half a cell to the right, a quarter down
        g.slots[0].gap = None;
        g.gap = 0.0;
        g.slots[0].set_cells([4, 2, 8, 6]);
        near(g.slot_rect(&g.slots[0], 400.0, 100.0), [100.0, 25.0, 300.0, 100.0]);
        assert_eq!((g.slots[0].col, g.slots[0].w, g.slot_at(1, 0), g.slot_at(0, 0)), (0, 2, Some(0), Some(0)));
        let back: Grid = serde_json::from_str(&serde_json::to_string(&g).unwrap()).unwrap();
        assert_eq!(back, g);
        g.set_size(1, 1);
        assert_eq!(g.slots[0].cells(), Some([0, 2, 8, 6]));
        g.slots[0].set_cells([0, 0, 8, 8]);
        assert_eq!(g.slots[0].eighths, None, "whole cells are written as they always were");
        // whatever a file says
        g.slots[0].eighths = Some([u32::MAX; 4]);
        g.slots[0].gap = Some(f32::NAN);
        assert!(g.slot_rect(&g.slots[0], 100.0, 100.0).iter().all(|v| v.is_finite()));
        g.slots[0].gap = Some(7.0);
        g.set_size(3, 3);
        let r = g.slot_rect(&g.slots[0], 100.0, 100.0);
        assert!(r[2] > r[0] && r[2] <= 100.01);
        g.sub = 5;
        assert_eq!(g.step(), 8);
    }

    /// Files from before clips could leave the grid say nothing of it and are written the same;
    /// whatever a file says, a free box can be drawn.
    #[test]
    fn free_boxes() {
        let old = r#"{"track":3,"col":1,"row":0,"w":2,"h":1}"#;
        let s: Slot = serde_json::from_str(old).unwrap();
        assert_eq!(s, Slot::new(3, 1, 0, 2, 1));
        assert!(!serde_json::to_string(&s).unwrap().contains("free"));
        let mut g = Grid { cols: 4, rows: 2, gap: 0.2, gap_each: false, sub: 1, slots: vec![s, s] };
        g.slots[1].set_free([0.1, 0.2, 0.4, 0.6]);
        let back: Grid = serde_json::from_str(&serde_json::to_string(&g).unwrap()).unwrap();
        assert_eq!(back, g);
        let r = g.slot_rect_in(&g.slots[1], [100.0, 0.0, 300.0, 100.0]);
        assert!(r.iter().zip([120.0, 20.0, 180.0, 60.0]).all(|(a, b)| (a - b).abs() < 1e-3), "{r:?}");
        // off the grid it holds no cells, and a smaller grid or a new clip leaves it alone
        g.slots.remove(0);
        assert_eq!(g.slot_at(1, 0), None);
        g.place(7, 0, 0, 3, 1);
        g.set_size(1, 1);
        assert_eq!(g.slots.len(), 2);
        for b in [[f32::NAN; 4], [1e30, -1e30, 1e30, f32::INFINITY], [1e30, -1e30, -1e30, 1e30], [0.5; 4]] {
            let r = g.slot_rect_in(&Slot { free: Some(b), ..s }, [0.0, 0.0, 100.0, 100.0]);
            assert!(r.iter().all(|v| v.abs() <= 1600.0) && r[2] > r[0] && r[3] > r[1], "{b:?} {r:?}");
        }
    }

    #[test]
    fn place_and_resize() {
        let mut s = Scene::auto(1, "A", &[10, 11, 12]).grid;
        assert_eq!((s.cols, s.rows), (2, 2));
        // a 2x1 slot over the top row replaces the two 1x1 slots there
        s.place(12, 1, 0, 0, 0);
        assert_eq!(s.slots.len(), 2);
        assert_eq!(s.slots.last().copied(), Some(Slot::new(12, 0, 0, 2, 1)));
        assert_eq!(s.slot_at(1, 0).map(|i| s.slots[i].track), Some(12));
        // a track may sit in several cells (clones)
        assert_eq!(s.slot_at(0, 1).map(|i| s.slots[i].track), Some(12));
        s.set_size(1, 1);
        assert_eq!(s.slots, vec![Slot::new(12, 0, 0, 1, 1)]);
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

    /// A new track starts with what Settings say; without a choice, with what tracks always had.
    #[test]
    fn new_tracks_start_as_chosen() {
        assert_eq!(NewTrack::default().video(), TrackVideo::default());
        assert_eq!(serde_json::from_str::<NewTrack>("{}").unwrap(), NewTrack::default());
        let v = NewTrack { flip: FlipMode::Off, fit: Fit::Contain, flip_per_chord: false, ..Default::default() }.video();
        assert_eq!((v.flip, v.fit, v.chords.step_per_chord, v.end), (FlipMode::Off, Fit::Contain, false, TrackVideo::default().end));
        // a song from before the choice keeps what it had, whatever Settings say
        assert_eq!(serde_json::from_str::<TrackVideo>("{}").unwrap().flip, FlipMode::AlternateH);
    }

    #[test]
    fn flips() {
        assert_eq!((0..4).map(|i| FlipMode::Cycle.flips(i, 60, 60.0, 0.0, 4.0)).collect::<Vec<_>>(), vec![(false, false), (true, false), (true, true), (false, true)]);
        assert_eq!(FlipMode::AlternateH.flips(3, 60, 60.0, 0.0, 4.0), (true, false));
        assert_eq!(FlipMode::ByPitch.flips(0, 59, 60.0, 0.0, 4.0), (true, false));
        assert_eq!(FlipMode::ByPitch.flips(0, 64, 60.0, 0.0, 4.0), (false, false));
        // by position: two notes on the same beat face the same way, whatever their count
        assert_eq!([0.0, 0.5, 1.0, 1.999, 2.0].map(|b| FlipMode::ByBeat.flips(7, 60, 60.0, b, 4.0).0), [false, false, true, false, false]);
        assert_eq!([0.0, 3.5, 4.0, 8.0].map(|b| FlipMode::ByBar.flips(0, 60, 60.0, b, 4.0).0), [false, false, true, false]);
    }

    /// Sub-scenes draw above the base grid, inside their area, with their opacity; old
    /// project files (no layers, no slot extras) still load, and the file keeps its shape.
    #[test]
    fn sub_scenes() {
        let old = r#"{"id":3,"name":"S","cols":2,"rows":1,"gap":0.0,"bg":[0,0,0],"slots":[{"track":7,"col":1,"row":0,"w":1,"h":1}]}"#;
        let mut s: Scene = serde_json::from_str(old).unwrap();
        assert_eq!((s.grid.cols, s.layers.len(), s.grid.slots[0].opacity), (2, 0, 1.0));
        // a full-frame video behind a 3x3 in the right half, half transparent, with a fill
        s.grid.set_size(1, 1);
        s.grid.place(7, 0, 0, 0, 0);
        let li = s.add_layer(9, 3, 3);
        let l = &mut s.layers[li];
        l.area = [0.5, 0.0, 1.0, 1.0];
        l.opacity = 0.5;
        l.bg = Some([10, 20, 30]);
        l.grid.place(8, 2, 2, 2, 2);
        let c = s.cells(300.0, 300.0);
        assert_eq!(c.len(), 3);
        assert_eq!((c[0].slot.map(|x| x.track), c[0].rect), (Some(7), [0.0, 0.0, 300.0, 300.0]));
        assert_eq!((c[1].slot, c[1].fill, c[1].rect, c[1].alpha), (None, [10, 20, 30], [150.0, 0.0, 300.0, 300.0], 0.5));
        assert_eq!((c[2].slot.map(|x| x.track), c[2].rect, c[2].layer), (Some(8), [250.0, 200.0, 300.0, 300.0], 1));
        s.layers[0].visible = false;
        assert_eq!(s.cells(300.0, 300.0).len(), 1);
        // the base grid's fields stay at the top level of the file
        let j = serde_json::to_value(&s).unwrap();
        assert_eq!(j["cols"], 1);
        assert_eq!(j["layers"][0]["cols"], 3);
        let back: Scene = serde_json::from_value(j).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn phrase_gaps() {
        // eighth rests inside phrases, two-bar rests between them: cut in between
        let cut = phrase_gap(vec![0.5, 0.5, 8.0, 0.5, 8.0, 0.25]);
        assert!(cut > 0.5 && cut < 8.0, "{cut}");
        // all short: hold everything
        assert_eq!(phrase_gap(vec![0.25, 0.5]), f64::INFINITY);
        // all the same length, a bar or more: hold under a beat
        assert_eq!(phrase_gap(vec![4.0, 4.0]), 1.0);
        // never hold two beats or more
        assert!(phrase_gap(vec![1.0, 1.0, 16.0]) <= 2.0);
        assert_eq!(phrase_gap(vec![]), f64::INFINITY);
    }
}
