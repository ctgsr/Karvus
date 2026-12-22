//! The song's picture taken apart: every cell of its scenes as a clip of its own on the film's
//! timeline, in the same place and still playing the same notes, free to move and change.

use super::film::{Film, FilmClip, FilmKind, FilmTrack};
use super::model::{Cell, Fit};
use super::motion::Place;
use super::snap::VideoSnap;
use crate::daw::project::Project;
use anyhow::{anyhow, bail, Result};

/// The clip that shows what `cell` shows (its time not set yet).
fn clip_of(p: &Project, c: &Cell, w: f32, h: f32) -> Option<FilmClip> {
    let r = c.rect;
    let mut out = FilmClip {
        x: (r[0] + r[2]) * 0.5 / w - 0.5,
        y: (r[1] + r[3]) * 0.5 / h - 0.5,
        opacity: c.alpha.clamp(0.0, 1.0),
        place: Place { w: (r[2] - r[0]) / w, h: (r[3] - r[1]) / h, ..Default::default() },
        ..Default::default()
    };
    let Some(s) = c.slot else {
        let path = super::color_source(c.fill);
        out.name = super::source_label(&path);
        out.kind = FilmKind::Media(path);
        out.fit = Fit::Stretch;
        return Some(out);
    };
    let t = p.track(s.track)?;
    out.name = if s.voice > 0 { format!("{} (voice {})", t.name, s.voice) } else { t.name.clone() };
    out.kind = FilmKind::Notes { track: s.track, voice: s.voice, delay: s.delay.max(0.0) };
    out.fit = t.video.fit;
    out.rotate = s.roam.rotate;
    out.crop = s.roam.crop;
    (out.flip_h, out.flip_v) = (s.lens.flip_h, s.lens.flip_v);
    out.place = Place { zoom: s.lens.zoom, inner_x: s.lens.x, inner_y: s.lens.y, inner_rotate: s.lens.rotate, drift: s.roam.drift, drift_beats: s.roam.drift_beats, ..out.place };
    Some(out)
}

/// Replace the Song clip `id` by one clip for each cell, on tracks named after what they show.
pub fn unpack(film: &mut Film, id: u64, p: &Project, song_end: f64, new_id: &mut dyn FnMut() -> u64) -> Result<Vec<u64>> {
    let (ti, ci) = film.find(id).ok_or_else(|| anyhow!("no film clip {id}"))?;
    let song = film.tracks[ti].clips[ci].clone();
    if song.kind != FilmKind::Song {
        bail!("only the song's picture can be unpacked");
    }
    let next = film.tracks[ti].clips.get(ci + 1).map(|c| c.start).unwrap_or(f64::INFINITY);
    let end = if song.until_end { song_end.max(song.start + 4.0).min(next) } else { song.end() };
    let snap = VideoSnap::build(p);
    let (w, h) = (snap.width as f32, snap.height as f32);
    // the scenes one after another (a lead-in's transition lands on its beat too)
    let mut cues: Vec<(f64, usize)> = p.video.cues.iter().filter_map(|c| Some((c.beat, snap.scenes.iter().position(|s| s.id == c.scene)?))).collect();
    cues.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut parts: Vec<(f64, usize)> = vec![(song.start, cues.iter().rev().find(|c| c.0 <= song.start).map(|c| c.1).unwrap_or(0))];
    for (beat, scene) in cues.into_iter().filter(|c| c.0 > song.start && c.0 < end) {
        if (beat - parts[parts.len() - 1].0).abs() < 1e-6 {
            parts.pop();
        }
        if parts.last().is_none_or(|l| l.1 != scene) {
            parts.push((beat, scene));
        }
    }
    let covered = film.tracks[..ti].iter().any(|t| film.shows(t) && !t.clips.is_empty());
    let mut lanes: Vec<FilmTrack> = Vec::new();
    for (i, (start, scene)) in parts.iter().enumerate() {
        let stop = parts.get(i + 1).map(|n| n.0).unwrap_or(end);
        let last = i + 1 == parts.len();
        let sc = &snap.scenes[*scene];
        let mut cells = sc.cells(w, h);
        // with nothing under it, the scene's background shows
        if !covered && sc.bg != film.bg {
            cells.insert(0, Cell { slot: None, fill: sc.bg, rect: [0.0, 0.0, w, h], alpha: 1.0, layer: 0 });
        }
        // each cell goes on the first track of its name above the cells drawn before it, so
        // what covers what stays the same
        let mut above = 0;
        for c in cells.iter().filter(|c| c.slot.is_none_or(|s| snap.layer(s.track).is_some() || p.track(s.track).is_some_and(|t| t.mute))) {
            let Some(mut x) = clip_of(p, c, w, h) else { continue };
            let name = if c.slot.is_some() { x.name.clone() } else { "Colour".into() };
            let li = match (above..lanes.len()).find(|&l| lanes[l].name == name && lanes[l].clips.last().is_none_or(|x| x.start < *start - 1e-9)) {
                Some(l) => l,
                None => {
                    lanes.insert(above, FilmTrack { id: new_id(), name, ..Default::default() });
                    above
                }
            };
            above = li + 1;
            (x.start, x.len, x.until_end) = (*start, stop - start, song.until_end && last);
            x.enabled = song.enabled;
            // the same cell again in the next scene is one longer clip
            if let Some(b) = lanes[li].clips.last_mut().filter(|b| (b.end() - start).abs() < 1e-6) {
                let same = FilmClip { id: b.id, start: b.start, len: b.len, until_end: b.until_end, ..x.clone() };
                if same == *b {
                    b.len = stop - b.start;
                    b.until_end = x.until_end;
                    continue;
                }
            }
            x.id = new_id();
            lanes[li].clips.push(x);
        }
    }
    if lanes.is_empty() {
        bail!("the song has no picture to unpack: load a video into a sampler first");
    }
    film.tracks[ti].clips.remove(ci);
    let at = if film.tracks[ti].clips.is_empty() {
        film.tracks.remove(ti);
        ti
    } else {
        ti + 1
    };
    let ids = lanes.iter().flat_map(|t| t.clips.iter().map(|c| c.id)).collect();
    film.tracks.splice(at..at, lanes);
    Ok(ids)
}
