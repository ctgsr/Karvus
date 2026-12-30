//! Arrangement editing after Ardour: split clips at the playhead, strip the silence out of
//! audio clips, track templates (a track, or a group with its tracks, saved for reuse) and
//! snapshots (copies of the project kept next to it).

use super::project::{Clip, ClipData, Project};
use super::{file, DawState};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Strip silence settings (kept on `DawState` for the session).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StripSilence {
    /// Quieter than this is silence (dBFS).
    pub thresh_db: f32,
    /// Silence shorter than this doesn't split (seconds).
    pub min_gap: f32,
    /// Sounds shorter than this are dropped (seconds).
    pub min_len: f32,
    /// Kept before and after each sound (seconds), faded.
    pub pad: f32,
}

impl Default for StripSilence {
    fn default() -> Self {
        Self { thresh_db: -45.0, min_gap: 0.08, min_len: 0.02, pad: 0.01 }
    }
}

/// The sounds of an audio clip, as (start, end) samples of its buffer.
pub fn sound_ranges(c: &Clip, tempo: &super::tempo::Tempo, s: &StripSilence) -> Vec<(usize, usize)> {
    let ClipData::Audio(a) = &c.data else { return Vec::new() };
    let sr = a.buf.sample_rate as f64;
    let secs = tempo.secs(c.end()) - tempo.secs(c.start);
    let end = (a.offset + (secs * sr) as usize).min(a.buf.len());
    if end <= a.offset {
        return Vec::new();
    }
    let part = a.buf.slice(a.offset, end);
    let pad = (s.pad as f64 * sr) as usize;
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (x, y) in crate::rawimport::split(&part, s.thresh_db, s.min_gap, s.min_len) {
        let (x, y) = (a.offset + x.saturating_sub(pad), (a.offset + y + pad).min(end));
        match out.last_mut() {
            Some(l) if x <= l.1 => l.1 = y,
            _ => out.push((x, y)),
        }
    }
    out
}

/// Where track templates live.
pub fn template_dir() -> PathBuf {
    file::data_dir().join("templates")
}

/// Saved templates: (name, file), by name.
pub fn templates() -> Vec<(String, PathBuf)> {
    templates_in(&template_dir())
}

pub fn templates_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "karvus"))
        .map(|p| (p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), p))
        .collect();
    v.sort_by_key(|a| a.0.to_lowercase());
    v
}

/// The folder a project's snapshots go in: `NAME snapshots` next to it.
pub fn snapshot_dir(project: &Path) -> PathBuf {
    let stem = project.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "project".into());
    project.with_file_name(format!("{stem} snapshots"))
}

/// A project's snapshots: (name, file), newest first.
pub fn snapshots(project: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(std::time::SystemTime, String, PathBuf)> = std::fs::read_dir(snapshot_dir(project))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "karvus"))
        .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(), p))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|(_, n, p)| (n, p)).collect()
}

/// The looks of `DawState::gradient_tracks`.
pub const GRADIENTS: &[(&str, &str)] = &[
    ("Trippy colours", "Strong colours, the hue turned a step further on each track"),
    ("Negative every other", "Every second track in negative"),
    ("Grey every other", "Every second track in black and white"),
    ("Rainbow", "A rainbow tint across the tracks"),
    ("Gradually saturated", "From grey on the first track to full colour on the last"),
    ("Gradually contrasted", "From flat on the first track to hard contrast on the last"),
    ("Threshold", "Black and white cut-outs, the threshold moving across the tracks"),
];

impl DawState {
    /// Split every selected clip the beat `at` falls inside (else the clip under the playhead
    /// on the selected track): the part after `at` becomes a new clip. Notes go to the part
    /// they start in (cut at the split); audio plays on from the same place. Returns how many
    /// clips were split.
    pub fn split_clips_at(&mut self, at: f64) -> usize {
        let mut ids = self.selected_clips();
        if ids.is_empty() {
            if let Some(t) = self.selected_track.and_then(|t| self.project.track(t)) {
                ids = t.clips.iter().filter(|c| c.start < at && c.end() > at).map(|c| c.id).collect();
            }
        }
        let todo: Vec<(u64, Clip)> = ids
            .iter()
            .filter_map(|id| self.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == *id).map(|c| (t.id, c.clone()))))
            .filter(|(_, c)| c.start + 1e-6 < at && c.end() - 1e-6 > at)
            .collect();
        if todo.is_empty() {
            return 0;
        }
        self.push_undo();
        let mut right_ids = Vec::new();
        for (tid, c) in todo {
            right_ids.push(self.split_one(tid, &c, at));
        }
        let n = right_ids.len();
        self.select_clips(right_ids);
        self.snap_dirty = true;
        n
    }

    /// Split clip `c` of track `tid` at beat `at` (inside it), without an undo step. Returns
    /// the id of the part after `at`.
    pub fn split_one(&mut self, tid: u64, c: &Clip, at: f64) -> u64 {
        let tempo = self.project.tempo();
        {
            let c = c.clone();
            let cut = at - c.start;
            let mut left = c.clone();
            let mut right = self.fresh_clip(&c);
            right.id = self.project.new_id();
            right.start = at;
            right.len = c.len - cut;
            left.len = cut;
            match (&mut left.data, &mut right.data) {
                (ClipData::Midi(ln), ClipData::Midi(rn)) => {
                    // what the clip plays, from its own start
                    *ln = c.played_notes();
                    *rn = ln.clone();
                    left.offset = 0.0;
                    right.offset = 0.0;
                    ln.retain(|n| n.start < cut);
                    for n in ln.iter_mut() {
                        n.trim(n.len.min(cut - n.start));
                    }
                    rn.retain(|n| n.start >= cut);
                    for n in rn.iter_mut() {
                        n.start -= cut;
                    }
                    // both halves are their own patterns now (linked copies keep the whole one)
                    left.pattern = self.project.new_id();
                    right.pattern = self.project.new_id();
                    right.name = format!("{} (2)", c.name);
                }
                (ClipData::Audio(la), ClipData::Audio(ra)) => {
                    let secs = tempo.secs(at) - tempo.secs(c.start);
                    (la.moves, ra.moves) = if la.moves.active() { la.moves.split(tempo.dur(c.start, c.end()), secs) } else { Default::default() };
                    ra.offset = la.offset + la.samples(secs).round() as usize;
                    la.fade_out = Default::default();
                    ra.fade_in = Default::default();
                }
                _ => {}
            }
            let rid = right.id;
            if let Some(t) = self.project.track_mut(tid) {
                if let Some(i) = t.clips.iter().position(|x| x.id == c.id) {
                    t.clips[i] = left;
                }
                t.clips.push(right);
            }
            self.snap_dirty = true;
            rid
        }
    }

    /// Legato clips: each selected clip reaches to the next clip on its track (at most
    /// `longest` beats; a longer clip keeps its length up to the next one). The last clip
    /// of a track stays. Returns how many changed.
    pub fn legato_clips(&mut self, ids: &[u64], longest: f64) -> usize {
        let mut changed = 0;
        for t in self.project.tracks.iter_mut() {
            let mut starts: Vec<f64> = t.clips.iter().map(|c| c.start).collect();
            starts.sort_by(f64::total_cmp);
            for c in t.clips.iter_mut().filter(|c| ids.contains(&c.id)) {
                let Some(next) = starts.iter().copied().find(|s| *s > c.start + 1e-9) else { continue };
                let len = (next - c.start).min(longest.max(c.len));
                if (len - c.len).abs() > 1e-9 {
                    c.len = len;
                    changed += 1;
                }
            }
        }
        if changed > 0 {
            self.snap_dirty = true;
        }
        changed
    }

    /// Gradient across tracks: one colour effect per track that shows video (in the
    /// arrangement's order, or the other way round), graded from the first to the last:
    /// `look` indexes `GRADIENTS`. Returns how many tracks got one.
    pub fn gradient_tracks(&mut self, look: usize, reversed: bool) -> usize {
        use crate::video::fx::{VideoFx, VideoFxType};
        let mut ids: Vec<u64> = self.project.tree(false).into_iter().map(|(id, _)| id).filter(|id| {
            self.project.track(*id).is_some_and(|t| t.video.enabled && (t.instruments.iter().any(|s| s.video.is_some()) || t.clips.iter().any(|c| matches!(&c.data, ClipData::Audio(a) if a.video.is_some()))))
        }).collect();
        if reversed {
            ids.reverse();
        }
        let n = ids.len();
        let fx = |kind: VideoFxType, ps: &[(usize, f32)]| {
            let mut f = VideoFx::new(kind);
            for &(i, v) in ps {
                f.params[i] = v;
            }
            f
        };
        for (i, id) in ids.iter().enumerate() {
            // 0 at the first track, 1 at the last
            let x = if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 };
            let odd = i % 2 == 1;
            let add: Vec<VideoFx> = match look {
                // hues spread round the wheel, strong and contrasty
                0 => vec![fx(VideoFxType::Color, &[(1, 1.3), (2, 1.8), (3, -180.0 + 360.0 * i as f32 / n.max(1) as f32)])],
                1 if odd => vec![fx(VideoFxType::Invert, &[])],
                2 if odd => vec![fx(VideoFxType::Color, &[(2, 0.0)])],
                3 => vec![fx(VideoFxType::Tint, &[(0, 360.0 * i as f32 / n.max(1) as f32), (1, 0.55)])],
                4 => vec![fx(VideoFxType::Color, &[(2, x)])],
                5 => vec![fx(VideoFxType::Color, &[(1, 0.3 + 1.5 * x)])],
                6 => vec![fx(VideoFxType::Color, &[(0, 0.45 - 0.9 * x), (1, 3.0), (2, 0.0)]), fx(VideoFxType::Posterize, &[(0, 2.0)])],
                _ => vec![],
            };
            if let Some(t) = self.project.track_mut(*id) {
                for f in add {
                    t.video.add_fx(f);
                }
            }
        }
        self.snap_dirty = true;
        n
    }

    /// Select interval: of the selected clips (in time order), keep every `every`-th from
    /// the `from`-th (0-based) selected.
    pub fn select_interval(&mut self, every: usize, from: usize) -> usize {
        let mut sel: Vec<(f64, u64)> = self.selected_clips().into_iter().filter_map(|id| self.project.clip(id).map(|(_, c)| (c.start, id))).collect();
        sel.sort_by(|a, b| a.0.total_cmp(&b.0));
        let keep: Vec<u64> = sel.iter().enumerate().filter(|(i, _)| *i >= from && (i - from) % every.max(1) == 0).map(|(_, c)| c.1).collect();
        let n = keep.len();
        self.select_clips(keep);
        n
    }

    /// Increase spacing: the selected clips move apart so each later one (in time order)
    /// starts `by` beats further from the one before (negative: closer, never before 0).
    pub fn space_clips(&mut self, by: f64) -> usize {
        let mut sel: Vec<(f64, u64)> = self.selected_clips().into_iter().filter_map(|id| self.project.clip(id).map(|(_, c)| (c.start, id))).collect();
        sel.sort_by(|a, b| a.0.total_cmp(&b.0));
        // clips starting together move together
        let mut k = 0usize;
        let mut prev = f64::NAN;
        for (start, id) in &sel {
            if !prev.is_nan() && *start > prev + 1e-9 {
                k += 1;
            }
            prev = *start;
            if let Some(c) = self.project.clip_mut(*id) {
                c.start = (c.start + by * k as f64).max(0.0);
            }
        }
        self.snap_dirty = true;
        sel.len()
    }

    /// Cut audio clip `cid` into one clip per sound, leaving out the silences (short fades
    /// at each cut). Returns the number of clips made.
    pub fn strip_silence(&mut self, cid: u64, s: &StripSilence) -> Result<usize, String> {
        self.finish_clips();
        let tempo = self.project.tempo();
        let (tid, c) = self.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.id == cid).map(|c| (t.id, c.clone()))).ok_or("no such clip")?;
        let ClipData::Audio(a) = &c.data else { return Err("only audio clips have silence to strip".into()) };
        if a.moves.active() {
            return Err("turn off the clip's vibrato and scratch first (or bounce it)".into());
        }
        let sr = a.buf.sample_rate as f64;
        let ranges = sound_ranges(&c, &tempo, s);
        if ranges.is_empty() {
            return Err("no sound above the threshold".into());
        }
        self.push_undo();
        let t0 = tempo.secs(c.start);
        let mut new = Vec::new();
        for (k, (x, y)) in ranges.iter().enumerate() {
            let mut n = if k == 0 { c.clone() } else { self.fresh_clip(&c) };
            if k > 0 {
                n.id = self.project.new_id();
            }
            let start = tempo.beat(t0 + (*x - a.offset) as f64 / sr);
            let end = tempo.beat(t0 + (*y - a.offset) as f64 / sr);
            n.start = start;
            n.len = (end - start).max(1e-4);
            if let ClipData::Audio(na) = &mut n.data {
                na.offset = *x;
                let fade = super::project::Fade { len: (tempo.beat(t0 + (*x - a.offset) as f64 / sr + s.pad as f64) - start).min(n.len / 3.0), curve: 0.0 };
                na.fade_in = if *x > a.offset || a.fade_in.len == 0.0 { fade } else { a.fade_in };
                na.fade_out = fade;
            }
            new.push(n);
        }
        let ids: Vec<u64> = new.iter().map(|n| n.id).collect();
        if let Some(t) = self.project.track_mut(tid) {
            t.clips.retain(|x| x.id != cid);
            t.clips.extend(new);
        }
        self.select_clips(ids.clone());
        self.snap_dirty = true;
        Ok(ids.len())
    }

    /// Save track `tid` (with its instruments, effects and settings, no clips) as template
    /// `name`; a group takes the tracks inside it along.
    pub fn save_track_template(&mut self, tid: u64, name: &str) -> Result<PathBuf> {
        self.save_track_template_in(tid, name, &template_dir())
    }

    pub fn save_track_template_in(&mut self, tid: u64, name: &str, dir: &Path) -> Result<PathBuf> {
        let name = super::render::safe_name(name.trim());
        if name.is_empty() {
            return Err(anyhow!("give the template a name"));
        }
        let keep: Vec<u64> = self.project.tracks.iter().filter(|t| self.project.contains(tid, t.id)).map(|t| t.id).collect();
        if keep.is_empty() {
            return Err(anyhow!("no such track"));
        }
        let mut tracks = Vec::new();
        for t in self.project.tracks.iter().filter(|t| keep.contains(&t.id)) {
            let mut t = t.clone();
            t.clips.clear();
            t.frozen = None;
            t.armed = false;
            if t.id == tid {
                t.parent = None;
            }
            t.sends.retain(|s| keep.contains(&s.to));
            for f in t.fx.iter_mut() {
                f.sidechain = f.sidechain.filter(|s| keep.contains(s));
            }
            tracks.push(t);
        }
        let tpl = Project { bpm: self.project.bpm, beats_per_bar: self.project.beats_per_bar, tracks, next_id: self.project.next_id, ..Default::default() };
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{name}.karvus"));
        let cur = std::mem::replace(&mut self.project, tpl);
        let r = file::save(self, &path);
        self.project = cur;
        r.map(|_| path)
    }

    /// Add the tracks of template `path` at the end. Returns the warnings.
    pub fn add_from_template(&mut self, path: &Path) -> Result<Vec<String>> {
        self.push_undo();
        let (ids, w) = file::append_tracks(self, path)?;
        if ids.is_empty() {
            return Err(anyhow!("the template has no tracks"));
        }
        Ok(w)
    }

    /// Save a copy of the project as snapshot `name` (in `snapshot_dir`); the open project
    /// keeps its own file.
    pub fn save_snapshot(&mut self, name: &str) -> Result<PathBuf> {
        let Some(project) = self.project.path.clone() else { return Err(anyhow!("save the project first: snapshots go next to it")) };
        let name = super::render::safe_name(name.trim());
        if name.is_empty() {
            return Err(anyhow!("give the snapshot a name"));
        }
        let dir = snapshot_dir(&project);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{name}.karvus"));
        file::save(self, &path)?;
        Ok(path)
    }
}

/// "2026-12-14 18.05" for the names of snapshots and folders.
pub fn now_label() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86400);
    let (h, m) = (secs.rem_euclid(86400) / 3600, secs.rem_euclid(3600) / 60);
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + (month <= 2) as i64;
    format!("{year}-{month:02}-{day:02} {h:02}.{m:02} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioBuf;
    use crate::daw::project::{AudioClip, Note, TrackKind};
    use std::sync::Arc;

    fn audio_clip(d: &mut DawState, buf: AudioBuf, start: f64, len: f64) -> (u64, u64) {
        let tid = d.add_track(TrackKind::Audio);
        let cid = d.project.new_id();
        let c = Clip { id: cid, name: "a".into(), start, len, data: ClipData::Audio(AudioClip { buf: Arc::new(buf), offset: 0, gain: 1.0, path: None, video: None, moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() }), ..Default::default() };
        d.project.track_mut(tid).unwrap().clips.push(c);
        (tid, cid)
    }

    #[test]
    fn split_audio_and_midi() {
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        // 4 s of audio at 1 kHz rate: beat 2 is 1 s in
        let (tid, cid) = audio_clip(&mut d, AudioBuf::from_channels(vec![(0..4000).map(|i| i as f32).collect()], 1000), 0.0, 8.0);
        let mid = d.project.new_id();
        let notes = vec![Note { start: 0.0, len: 3.0, key: 60, vel: 100, ..Default::default() }, Note { start: 2.5, len: 1.0, key: 62, vel: 100, ..Default::default() }];
        d.project.track_mut(tid).unwrap().clips.push(Clip { id: mid, name: "m".into(), start: 0.0, len: 4.0, data: ClipData::Midi(notes), pattern: 7, ..Default::default() });
        d.select_clips(vec![cid, mid]);
        assert_eq!(d.split_clips_at(2.0), 2);
        let t = d.project.track(tid).unwrap();
        let get = |id: u64| t.clips.iter().find(|c| c.id == id).unwrap();
        assert_eq!(get(cid).len, 2.0);
        let right_a = t.clips.iter().find(|c| c.start == 2.0 && !c.is_midi()).unwrap();
        let ClipData::Audio(a) = &right_a.data else { panic!() };
        assert_eq!((right_a.len, a.offset), (6.0, 1000));
        let ClipData::Midi(ln) = &get(mid).data else { panic!() };
        assert_eq!((ln.len(), ln[0].len), (1, 2.0), "the long note is cut at the split");
        let right_m = t.clips.iter().find(|c| c.start == 2.0 && c.is_midi()).unwrap();
        let ClipData::Midi(rn) = &right_m.data else { panic!() };
        assert_eq!((rn.len(), rn[0].start), (1, 0.5));
        assert!(get(mid).pattern != 7 && right_m.pattern != get(mid).pattern, "unlinked");
        d.undo();
        assert_eq!(d.project.track(tid).unwrap().clips.len(), 2);
    }

    #[test]
    fn strip_silence_keeps_the_sounds() {
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        // 1 kHz rate: sounds at 0.5–1.0 s and 2.0–2.2 s, silence elsewhere
        let mut x = vec![0f32; 3000];
        for i in (500..1000).chain(2000..2200) {
            x[i] = 0.5 * (i as f32 * 0.3).sin();
        }
        let (tid, cid) = audio_clip(&mut d, AudioBuf::from_channels(vec![x], 1000), 4.0, 3.0);
        let s = StripSilence { pad: 0.0, ..Default::default() };
        assert_eq!(d.strip_silence(cid, &s), Ok(2));
        let mut c: Vec<(f64, f64, usize)> = d.project.track(tid).unwrap().clips.iter().map(|c| match &c.data {
            ClipData::Audio(a) => (c.start, c.len, a.offset),
            _ => panic!(),
        }).collect();
        c.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert!((c[0].0 - 4.5).abs() < 0.01 && (c[0].1 - 0.5).abs() < 0.01 && c[0].2 >= 500 && c[0].2 < 505, "{c:?}");
        assert!((c[1].0 - 6.0).abs() < 0.01 && (c[1].1 - 0.2).abs() < 0.01, "{c:?}");
    }

    #[test]
    fn templates_and_snapshots_round_trip() {
        let tmp = std::env::temp_dir().join(format!("karvus_tpl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let mut d = DawState::new();
        let tid = d.add_track(TrackKind::Instrument);
        d.project.track_mut(tid).unwrap().name = "Lead".into();
        d.project.track_mut(tid).unwrap().volume = 0.5;
        let r = crate::plugins::builtin::plugin_ref(&&crate::plugins::builtin::pcm::DESC);
        let slot = d.load_plugin(&r).unwrap();
        slot.builtin.as_ref().unwrap().set(1, 5.0);
        d.project.track_mut(tid).unwrap().fx.push(slot);
        let path = d.save_track_template_in(tid, "My lead", &tmp.join("templates")).unwrap();
        assert!(templates_in(&tmp.join("templates")).iter().any(|(n, _)| n == "My lead"));
        let before = d.project.tracks.len();
        d.add_from_template(&path).unwrap();
        assert_eq!(d.project.tracks.len(), before + 1);
        let t = d.project.tracks.last().unwrap();
        assert_eq!((t.name.as_str(), t.volume, t.fx.len()), ("Lead", 0.5, 1));
        assert_eq!(t.fx[0].builtin.as_ref().unwrap().get(1), 5.0, "effect settings come along");
        assert_ne!(t.id, tid);
        // snapshots: only for a saved project, next to it
        assert!(d.save_snapshot("first").is_err());
        let proj = tmp.join("song.karvus");
        file::save(&d, &proj).unwrap();
        d.project.path = Some(proj.clone());
        let snap = d.save_snapshot("before mix").unwrap();
        assert_eq!(snapshots(&proj).first().map(|s| s.1.clone()), Some(snap));
        assert_eq!(d.project.path.as_deref(), Some(proj.as_path()), "the open project keeps its file");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn legato_interval_and_spacing() {
        let mut d = DawState::new();
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let ids: Vec<u64> = [0.0, 2.0, 10.0, 11.0].iter().map(|&b| d.add_midi_clip(tid, b, 1.0).unwrap()).collect();
        // legato, at most 4 beats: 0 -> 2, 2 -> 6 (not 10); 10 already meets 11; the last stays
        assert_eq!(d.legato_clips(&ids, 4.0), 2);
        let lens: Vec<f64> = ids.iter().map(|i| d.project.clip(*i).unwrap().1.len).collect();
        assert_eq!(lens, vec![2.0, 4.0, 1.0, 1.0]);
        // every other one
        d.select_clips(ids.clone());
        assert_eq!(d.select_interval(2, 1), 2);
        let mut sel = d.selected_clips();
        sel.sort();
        let mut want = vec![ids[1], ids[3]];
        want.sort();
        assert_eq!(sel, want);
        // two beats more between each
        d.select_clips(ids.clone());
        d.space_clips(2.0);
        let starts: Vec<f64> = ids.iter().map(|i| d.project.clip(*i).unwrap().1.start).collect();
        assert_eq!(starts, vec![0.0, 4.0, 14.0, 17.0]);
        // gradient: only tracks with video, graded first to last
        let t2 = d.project.add_track(TrackKind::Instrument, "B");
        for t in [tid, t2] {
            d.project.track_mut(t).unwrap().instruments[0].video = Some("v.mp4".into());
        }
        assert_eq!(d.gradient_tracks(4, false), 2);
        let sat = |t: u64| d.project.track(t).unwrap().video.fx.last().unwrap().params[2];
        assert_eq!((sat(tid), sat(t2)), (0.0, 1.0));
    }
}
