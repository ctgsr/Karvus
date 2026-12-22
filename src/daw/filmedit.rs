//! Edits of the film (`video::film`) in the project: the Video mode and the MCP tools go
//! through `DawState::film_edit`. A clip's own sound is an audio clip on an ordinary audio
//! track (so it mixes, renders and takes effects like any other) that follows the clip.

use super::project::{AudioClip, Clip, ClipData, TrackKind};
use super::DawState;
use crate::audio::AudioBuf;
use crate::video::film::{Cx, Film, FilmClip, Media, Op, Sound};
use crate::video::media::{self, Image};
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

/// Files up to this long (seconds) keep their whole sound; longer ones the part used, with
/// this much around it so a trim doesn't have to read the file again.
const WHOLE: f64 = 120.0;
const ROOM: f64 = 15.0;

/// What a file is, for adding it to the film.
pub fn probe(p: &Path) -> Result<Media> {
    if crate::video::is_generated(p) {
        return Ok(Media::default());
    }
    if !p.is_file() {
        bail!("{} is not a file", p.display());
    }
    let i = media::probe(p)?;
    if !i.has_video {
        bail!("{} has no picture: put it on an audio track instead", p.display());
    }
    if crate::video::is_image(p) {
        return Ok(Media::default());
    }
    if i.duration <= 0.0 {
        bail!("{} has no length", p.display());
    }
    Ok(Media { len: Some(i.duration), audio: i.has_audio })
}

/// The sound of `c`'s part of its file, sped up / reversed like the picture.
fn render_sound(c: &FilmClip, src_out: f64, sr: u32) -> Result<(Arc<AudioBuf>, Sound)> {
    let p = c.path().ok_or_else(|| anyhow!("no file"))?;
    let total = c.media_len.unwrap_or(0.0);
    let full = total <= WHOLE;
    let (lo, hi) = if full { (0.0, total) } else { ((c.src_in - ROOM).max(0.0), (src_out + ROOM).min(total)) };
    // the sound track may start after the picture
    let lead = (media::probe(p)?.audio_offset - lo).clamp(0.0, hi - lo);
    let n = ((hi - lo) * 48_000.0).round() as usize;
    let mut buf = if lead < hi - lo { media::extract_audio_range(p, lo + lead, hi - lo - lead).unwrap_or_else(|_| AudioBuf::new(2, 0, 48_000)) } else { AudioBuf::new(2, 0, 48_000) };
    let pad = (lead * 48_000.0).round() as usize;
    for ch in buf.channels.iter_mut() {
        if pad > 0 {
            ch.splice(0..0, std::iter::repeat_n(0.0, pad));
        }
        ch.resize(n.max(1), 0.0);
        if c.reverse {
            ch.reverse();
        }
    }
    if (c.speed - 1.0).abs() > 1e-9 {
        let prm = crate::dsp::stretch::StretchParams { algo: crate::dsp::stretch::StretchAlgo::RubberBand, ..Default::default() };
        buf = crate::dsp::stretch::stretch(&buf, 1.0 / c.speed, &prm);
    }
    let len = (((hi - lo) / c.speed * sr as f64).round() as usize).max(1);
    if buf.sample_rate != sr {
        buf = buf.map_channels(|_, x| crate::dsp::resample::resample_to_len(x, len, crate::dsp::resample::Interp::Sinc));
        buf.sample_rate = sr;
    }
    buf.resize(len);
    Ok((Arc::new(buf), Sound { clip: 0, at: if c.reverse { hi } else { lo }, rate: c.rate(), full }))
}

impl DawState {
    /// Do `ops` in order, all or nothing. Returns the ids each one made or acted on.
    pub fn film_edit(&mut self, ops: &[Op]) -> Result<Vec<Vec<u64>>> {
        self.film_edit_with(ops.len(), &mut |i, _| Ok(ops[i].clone()))
    }

    /// `film_edit` with `n` edits made one by one from the film as the ones before left it.
    pub fn film_edit_with(&mut self, n: usize, op: &mut dyn FnMut(usize, &Film) -> Result<Op>) -> Result<Vec<Vec<u64>>> {
        let (film, next, out) = self.film_apply(n, op)?;
        let before = std::mem::replace(&mut self.project.video.film, film);
        self.project.video.next_id = next;
        self.sync_film_sounds(&before);
        self.invalidate_video();
        self.forget_unused_video();
        Ok(out)
    }

    /// What `ops` would make of the film (nothing changes).
    pub fn film_try(&self, ops: &[Op]) -> Result<Film> {
        self.film_apply(ops.len(), &mut |i, _| Ok(ops[i].clone())).map(|r| r.0)
    }

    fn film_apply(&self, n: usize, op: &mut dyn FnMut(usize, &Film) -> Result<Op>) -> Result<(Film, u64, Vec<Vec<u64>>)> {
        let tempo = self.project.tempo();
        let before = &self.project.video.film;
        let mut film = before.clone();
        let mut next = self.project.video.next_id;
        let song_end = self.project.song_end();
        let fps = self.project.video.fps as f64;
        let mut out = Vec::new();
        {
            let mut cx = Cx {
                tempo: &tempo,
                fps,
                song_end,
                new_id: &mut || {
                    next += 1;
                    next - 1
                },
                probe: &probe,
                project: Some(&self.project),
            };
            for i in 0..n {
                let step = |e: anyhow::Error| if n > 1 { e.context(format!("edit {}", i + 1)) } else { e };
                let op = op(i, &film).map_err(step)?;
                // the first clip of a film would replace the picture the song already has: keep
                // that, on a track of its own that later tracks go over or under
                let first = match &op {
                    Op::Add { song, notes, .. } => !song && notes.is_none() && film.is_empty(),
                    Op::AddTrack { .. } => film.tracks.is_empty(),
                    _ => false,
                };
                if first && self.song_has_picture() {
                    let t = film.apply(&Op::AddTrack { name: Some("Song".into()), index: Some(0) }, &mut cx)?;
                    film.apply(&Op::Add { path: None, text: None, color: None, song: true, notes: None, space: None, track: t.first().copied(), start: 0.0, len: None, src_in: 0.0, insert: false, set: None }, &mut cx)?;
                }
                out.push(film.apply(&op, &mut cx).map_err(step)?);
            }
        }
        Ok((film, next, out))
    }

    /// Whether the song has a picture of its own (tracks with video, whatever they play).
    fn song_has_picture(&self) -> bool {
        !self.picture_tracks().is_empty()
    }

    /// The song's tracks that play video, with their names.
    pub fn picture_tracks(&self) -> Vec<(u64, String)> {
        self.project.picture_tracks()
    }

    /// `film_edit` for the window: an error goes to the status line.
    pub fn film_do(&mut self, ops: &[Op]) -> Option<Vec<Vec<u64>>> {
        match self.film_edit(ops) {
            Ok(r) => Some(r),
            Err(e) => {
                self.status = Some(format!("{e:#}"));
                None
            }
        }
    }

    fn audio_clip_mut(&mut self, id: u64) -> Option<&mut Clip> {
        self.project.tracks.iter_mut().flat_map(|t| t.clips.iter_mut()).find(|c| c.id == id)
    }

    /// Make the sound clips follow the film clips changed since `before`.
    fn sync_film_sounds(&mut self, before: &Film) {
        let mut film = std::mem::take(&mut self.project.video.film);
        let tempo = self.project.tempo();
        let sr = self.engine.sample_rate();
        let timing = |c: &FilmClip| (c.start, c.len, c.src_in, c.speed, c.reverse, c.sound_on, c.enabled);
        let mut used: HashSet<u64> = HashSet::new();
        let mut dirty = false;
        for t in film.tracks.iter_mut() {
            // sounds of one video track share an audio track
            let mut home = t.clips.iter().filter_map(|c| c.sound).find_map(|s| self.project.tracks.iter().find(|t| t.clips.iter().any(|c| c.id == s.clip)).map(|t| t.id));
            for c in t.clips.iter_mut() {
                let old = before.clip(c.id);
                if !(c.sound_on && c.has_audio && c.path().is_some()) {
                    c.sound = None;
                    continue;
                }
                if old.is_some_and(|o| timing(o) == timing(c)) {
                    used.extend(c.sound.map(|s| s.clip));
                    continue;
                }
                dirty = true;
                let own = c.sound.is_some() && old.and_then(|o| o.sound).map(|s| s.clip) == c.sound.map(|s| s.clip);
                let there = c.sound.and_then(|s| self.audio_clip_mut(s.clip).map(|c| c.clone()));
                match (own, there) {
                    // its audio clip was deleted in the arrangement: it stays silent
                    (true, None) => {
                        c.sound = None;
                        c.sound_on = false;
                        continue;
                    }
                    (true, Some(_)) => {}
                    // a copy (split, paste) gets an audio clip of its own
                    (false, Some(a)) => {
                        let mut a = self.fresh_clip(&a);
                        a.id = self.project.new_id();
                        let id = a.id;
                        let from = c.sound.map(|s| s.clip);
                        if let Some(tr) = self.project.tracks.iter_mut().find(|t| t.clips.iter().any(|x| Some(x.id) == from)) {
                            tr.clips.push(a);
                        }
                        c.sound = c.sound.map(|s| Sound { clip: id, ..s });
                    }
                    (false, None) => c.sound = None,
                }
                let src_out = c.src_out(&tempo).min(c.media_len.unwrap_or(f64::MAX));
                let covers = c.sound.is_some_and(|s| {
                    let dur = self.audio_clip_mut(s.clip).and_then(|a| if let ClipData::Audio(a) = &a.data { Some(a.buf.duration_secs()) } else { None }).unwrap_or(0.0);
                    let (a, b) = (s.at, s.at + s.rate * dur);
                    s.rate == c.rate() && (s.full || (a.min(b) <= c.src_in + 1e-3 && a.max(b) >= src_out - 1e-3))
                });
                if !covers {
                    match render_sound(c, src_out, sr) {
                        Ok((buf, s)) => {
                            let id = match c.sound {
                                Some(o) => {
                                    if let Some(ClipData::Audio(a)) = self.audio_clip_mut(o.clip).map(|x| &mut x.data) {
                                        a.buf = buf;
                                    }
                                    o.clip
                                }
                                None => {
                                    let tid = match home.filter(|h| self.project.track(*h).is_some()) {
                                        Some(h) => h,
                                        None => {
                                            let id = self.project.add_track(TrackKind::Audio, &format!("{} sound", t.name));
                                            home = Some(id);
                                            id
                                        }
                                    };
                                    let id = self.project.new_id();
                                    let data = ClipData::Audio(AudioClip { buf, offset: 0, gain: 1.0, path: None, video: None, video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() });
                                    if let Some(tr) = self.project.track_mut(tid) {
                                        tr.clips.push(Clip { id, name: c.name.clone(), data, ..Default::default() });
                                    }
                                    id
                                }
                            };
                            c.sound = Some(Sound { clip: id, ..s });
                        }
                        Err(e) => {
                            self.status = Some(format!("{}: no sound: {e:#}", c.name));
                            c.sound = None;
                            c.sound_on = false;
                            continue;
                        }
                    }
                }
                let Some(s) = c.sound else { continue };
                used.insert(s.clip);
                let first = c.src_first(&tempo);
                let mute = old.is_none_or(|o| o.enabled != c.enabled || !o.sound_on).then_some(!c.enabled);
                if let Some(a) = self.audio_clip_mut(s.clip) {
                    a.start = c.start;
                    a.len = c.len;
                    a.muted = mute.unwrap_or(a.muted);
                    if let ClipData::Audio(a) = &mut a.data {
                        a.offset = ((first - s.at) / s.rate * sr as f64).round().max(0.0) as usize;
                    }
                }
            }
        }
        // sounds whose film clip went away
        let gone: HashSet<u64> = before.clips().filter_map(|c| c.sound).map(|s| s.clip).filter(|id| !used.contains(id)).collect();
        if !gone.is_empty() {
            dirty = true;
            let mut dead = Vec::new();
            for t in self.project.tracks.iter_mut() {
                for c in t.clips.iter_mut().filter(|c| gone.contains(&c.id)) {
                    dead.append(&mut c.fx);
                }
                t.clips.retain(|c| !gone.contains(&c.id));
            }
            for s in dead {
                self.bury(s.plugin);
            }
            self.clip_sel.retain(|c| !gone.contains(c));
            if self.selected_clip.is_some_and(|c| gone.contains(&c)) {
                self.selected_clip = None;
            }
        }
        self.project.video.film = film;
        self.snap_dirty |= dirty;
    }

    /// The finished picture `secs` into the song, `w` pixels wide. Without `wait`, files that
    /// are still being decoded are an error saying so instead of a long pause.
    pub fn video_still(&mut self, secs: f64, w: u32, wait: bool) -> Result<Image> {
        let snap = crate::video::snap::VideoSnap::build(&self.project);
        let w = w.clamp(64, 3840) & !1;
        let h = ((w as f64 * snap.height as f64 / snap.width as f64).round() as u32).max(2) & !1;
        let mut sources = std::collections::HashMap::new();
        let mut streams = Vec::new();
        let mut late = Vec::new();
        for p in snap.paths() {
            if crate::video::film::streamed(&p).is_some() {
                let s = self.video_cache.get_exact(&p, h, snap.fps as f64);
                s.wait();
                streams.push(s.clone());
                sources.insert(p, s);
            } else {
                let s = self.video_cache.preview(&p);
                if wait {
                    s.wait();
                } else if !s.done() {
                    late.push(crate::video::source_label(&p));
                }
                sources.insert(p, s);
            }
        }
        let mut img = Image::new(w, h);
        if late.is_empty() {
            crate::video::render(&snap, secs, &mut img, &|p| sources.get(p).cloned());
        }
        for s in streams {
            s.stop();
        }
        if !late.is_empty() {
            bail!("still decoding {}: try again in a few seconds", late.join(", "));
        }
        Ok(img)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::film::{Edge, FilmKind, MoveTo};

    /// An 8 s video: red for 4 s, then blue; the sound is silent for 4 s, then a tone.
    fn footage() -> Option<crate::video::TempFile> {
        let tmp = crate::video::TempFile::new("karvus_film", "mp4").ok()?;
        let ok = std::process::Command::new(crate::video::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=red:s=64x36:r=20:d=4", "-f", "lavfi", "-i", "color=blue:s=64x36:r=20:d=4", "-f", "lavfi", "-i", "aevalsrc='if(gte(t,4),0.5*sin(2*PI*440*t),0)':s=48000:d=8"])
            .args(["-filter_complex", "[0][1]concat=n=2:v=1:a=0[v]", "-map", "[v]", "-map", "2:a", "-pix_fmt", "yuv420p"])
            .arg(&tmp.0)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg: skipped");
        }
        ok.then_some(tmp)
    }

    fn add(p: &Path, start: f64) -> Op {
        serde_json::from_value(serde_json::json!({ "op": "add", "path": p, "start": start })).unwrap()
    }

    fn audio(d: &DawState) -> Vec<(f64, f64, f64, bool)> {
        let sr = d.engine.sample_rate() as f64;
        let mut v: Vec<_> = d
            .project
            .tracks
            .iter()
            .flat_map(|t| t.clips.iter())
            .filter_map(|c| match &c.data {
                ClipData::Audio(a) => {
                    // is there sound a little after the clip starts?
                    let at = a.offset + (sr * 0.1) as usize;
                    let loud = a.buf.channels[0].get(at..at + 400).is_some_and(|s| s.iter().any(|x| x.abs() > 0.2));
                    Some((c.start, c.len, (a.offset as f64 / sr * 100.0).round() / 100.0, loud))
                }
                _ => None,
            })
            .collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        v
    }

    #[test]
    fn sound_follows_the_picture() {
        let Some(f) = footage() else { return };
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        d.checkpoint();
        let id = d.film_edit(&[add(&f.0, 0.0)]).unwrap()[0][0];
        assert_eq!(audio(&d).len(), 1);
        assert!((audio(&d)[0].1 - 16.0).abs() < 0.2, "8 s are 16 beats: {:?}", audio(&d));
        assert!((d.project.song_end() - 16.0).abs() < 0.2);
        d.checkpoint();
        // cut at the colour change: each half has its own sound
        let b = d.film_edit(&[Op::Split { at: 8.0, clips: vec![] }]).unwrap()[0][0];
        let a = audio(&d);
        assert_eq!((a.len(), a[0].3, a[1].0, a[1].2, a[1].3), (2, false, 8.0, 4.0, true), "{a:?}");
        d.film_edit(&[Op::Move { moves: vec![MoveTo { clip: b, start: 20.0, track: None }], insert: false }]).unwrap();
        assert_eq!(audio(&d)[1].0, 20.0);
        // backwards, the first half starts silent and the second with the tone's end
        d.film_edit(&[Op::Speed { clip: b, speed: Some(2.0), reverse: Some(true), ripple: false }]).unwrap();
        let a = audio(&d);
        assert!((a[1].1 - 4.0).abs() < 0.1 && a[1].3, "{a:?}");
        d.film_edit(&[Op::Delete { clips: vec![id], ripple: false }]).unwrap();
        assert_eq!(audio(&d).len(), 1);
        d.checkpoint();
        d.undo();
        assert_eq!((audio(&d).len(), d.project.video.film.clips().count()), (1, 1), "one step back, sound and picture");
        d.undo();
        assert_eq!((audio(&d).len(), d.project.video.film.clips().count()), (0, 0));
        d.redo();
        // silenced, then with its sound again
        let set = |on: bool| serde_json::from_value::<Op>(serde_json::json!({ "op": "set", "clip": id, "set": { "sound": on } })).unwrap();
        d.film_edit(&[set(false)]).unwrap();
        assert!(audio(&d).is_empty());
        d.film_edit(&[set(true)]).unwrap();
        assert_eq!(audio(&d).len(), 1);
        // its audio clip deleted by hand: the picture stays, and the sound doesn't come back
        for t in d.project.tracks.iter_mut() {
            t.clips.clear();
        }
        d.film_edit(&[Op::Trim { clip: id, edge: Edge::End, to: 4.0, ripple: false }]).unwrap();
        assert!(audio(&d).is_empty() && !d.project.video.film.clip(id).unwrap().sound_on);
    }

    #[test]
    fn stills_and_saving() {
        let Some(f) = footage() else { return };
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let id = d.film_edit(&[add(&f.0, 0.0), serde_json::from_value(serde_json::json!({ "op": "add", "color": [0, 255, 0], "start": 2, "len": 2, "set": { "scale": 0.5 } })).unwrap()]).unwrap()[0][0];
        let px = |d: &mut DawState, secs: f64, x: usize, y: usize| {
            let i = d.video_still(secs, 128, true).unwrap();
            let k = (y * i.w as usize + x) * 4;
            [i.px[k] > 128, i.px[k + 1] > 128, i.px[k + 2] > 128]
        };
        assert_eq!(px(&mut d, 0.5, 64, 36), [true, false, false]);
        assert_eq!(px(&mut d, 1.5, 64, 36), [false, true, false], "the colour is on top");
        assert_eq!(px(&mut d, 1.5, 5, 5), [true, false, false], "but only half as big");
        assert_eq!(px(&mut d, 6.0, 64, 36), [false, false, true]);
        d.film_edit(&[Op::Speed { clip: id, speed: None, reverse: Some(true), ripple: false }]).unwrap();
        assert_eq!(px(&mut d, 0.5, 64, 36), [false, false, true], "backwards");
        // saved and opened: same film, sound still linked
        let p = crate::video::TempFile::new("karvus_film_save", "d").unwrap();
        let _ = std::fs::remove_file(&p.0);
        std::fs::create_dir_all(&p.0).unwrap();
        let file = p.0.join("a.karvus");
        crate::daw::file::save(&mut d, &file).unwrap();
        let mut e = DawState::new();
        let w = crate::daw::file::load(&mut e, &file).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(e.project.video.film.clips().count(), 2);
        e.film_edit(&[Op::Move { moves: vec![MoveTo { clip: id, start: 6.0, track: None }], insert: false }]).unwrap();
        assert_eq!(audio(&e).iter().map(|a| a.0).collect::<Vec<_>>(), vec![6.0]);
        std::fs::remove_dir_all(&p.0).unwrap();
    }

    /// The song's own picture stays when footage comes in, and nothing is added when there is
    /// none.
    #[test]
    fn first_clip_keeps_the_song() {
        let green = || serde_json::from_value::<Op>(serde_json::json!({ "op": "add", "color": [0, 255, 0], "start": 0, "len": 4 })).unwrap();
        let mut d = DawState::new();
        d.film_edit(&[green()]).unwrap();
        assert_eq!(d.project.video.film.tracks.len(), 1);
        let mut d = DawState::new();
        let t = d.project.add_track(TrackKind::Instrument, "Lead");
        let slot = d.project.track(t).unwrap().instruments[0].id;
        d.project.track_mut(t).unwrap().instruments.iter_mut().find(|s| s.id == slot).unwrap().video = Some("color:#ff0000".into());
        d.film_edit(&[green()]).unwrap();
        let film = &d.project.video.film;
        assert_eq!((film.tracks.len(), film.tracks[0].clips[0].kind.clone()), (2, FilmKind::Song));
        // a track made for the background goes under the song, not the other way round
        d.project.video.film = Default::default();
        d.film_edit(&[Op::AddTrack { name: Some("Back".into()), index: Some(0) }, green()]).unwrap();
        assert_eq!(d.project.video.film.tracks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Back", "Song", "V3"]);
        // a failed batch changes nothing
        let was = d.project.video.film.clone();
        assert!(d.film_edit(&[green(), Op::RemoveTrack { track: 999 }]).is_err());
        assert_eq!(d.project.video.film, was);
    }

    /// Two tracks playing colours in two scenes (voices, a sub-scene, a turned cell, a trail).
    fn song() -> (DawState, u64, u64) {
        use crate::daw::project::Note;
        use crate::video::fx::{VideoFx, VideoFxType};
        use crate::video::model::{Cue, Scene, Slot};
        let mut d = DawState::new();
        d.project.tracks.clear();
        d.project.bpm = 120.0;
        let mut ids = vec![];
        for (name, c, keys) in [("Lead", "color:#ff4020", [60, 64]), ("Bass", "color:#2060ff", [40, 47])] {
            let t = d.project.add_track(TrackKind::Instrument, name);
            d.project.track_mut(t).unwrap().instruments[0].video = Some(c.into());
            let clip = d.add_midi_clip(t, 0.0, 16.0).unwrap();
            if let Some((t, i)) = d.project.find_clip_mut(clip) {
                if let ClipData::Midi(n) = &mut t.clips[i].data {
                    n.extend((0..16).flat_map(|b| keys.map(|key| Note { key, start: b as f64, len: 0.75, vel: 100, ..Default::default() })));
                }
            }
            let tv = &mut d.project.track_mut(t).unwrap().video;
            tv.fx.push(VideoFx::new(VideoFxType::Vignette));
            tv.fx.push(VideoFx::new(VideoFxType::Hit));
            ids.push(t);
        }
        let (a, b) = (ids[0], ids[1]);
        let mut one = Scene::auto(1, "One", &[a, b]);
        one.bg = [30, 60, 20];
        one.grid.slots[0].roam.rotate = 12.0;
        let mut two = Scene::auto(2, "Two", &[b]);
        two.bg = one.bg;
        let i = two.add_layer(3, 2, 2);
        two.layers[i].area = [0.1, 0.2, 0.7, 0.9];
        two.layers[i].bg = Some([90, 0, 90]);
        let mut s = Slot::new(a, 0, 0, 1, 1);
        (s.voice, s.opacity) = (1, 0.6);
        s.lens.zoom = 1.5;
        two.layers[i].grid.slots.push(s);
        two.layers[i].grid.slots.push(Slot { col: 1, voice: 2, delay: 0.5, ..s });
        let v = &mut d.project.video;
        v.scenes = vec![one, two];
        v.cues = [(0.0, 1), (4.0, 2), (8.0, 1)].map(|(beat, scene)| Cue { id: 10 + beat as u64, beat, scene, transition: crate::video::model::Transition::Cut, len: 0.0, ease: Default::default(), lead: false }).to_vec();
        v.next_id = 100;
        (d, a, b)
    }

    fn differs(a: &Image, b: &Image) -> usize {
        a.px.chunks(4).zip(b.px.chunks(4)).filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > 6)).count()
    }

    #[test]
    fn unpacked_song_looks_the_same() {
        let (mut d, a, b) = song();
        let times = [0.1, 0.9, 2.1, 2.6, 3.3, 4.2, 7.0];
        let was: Vec<Image> = times.iter().map(|t| d.video_still(*t, 320, true).unwrap()).collect();
        assert!(differs(&was[0], &was[2]) > 1000, "the scenes differ");
        let id = d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add", "song": true, "start": 0 })).unwrap()]).unwrap()[0][0];
        let ids = d.film_edit(&[Op::Unpack { clip: id }]).unwrap().remove(0);
        for (t, w) in times.iter().zip(&was) {
            let n = d.video_still(*t, 320, true).unwrap();
            assert!(differs(w, &n) < 400, "at {t} s: {} of {} pixels differ", differs(w, &n), w.px.len() / 4);
        }
        let film = &d.project.video.film;
        assert!(film.clips().all(|c| c.kind != FilmKind::Song) && ids.len() == film.clips().count());
        assert!(film.tracks.iter().any(|t| t.name == "Lead" && t.clips.len() == 2), "one track for a cell that comes back: {:?}", film.tracks.iter().map(|t| (&t.name, t.clips.len())).collect::<Vec<_>>());
        // layers follow the notes: without them there is nothing to see
        let lead = film.clips().find(|c| c.notes_track() == Some(a)).unwrap().id;
        for c in d.project.track_mut(a).unwrap().clips.iter_mut() {
            c.data = ClipData::Midi(vec![]);
        }
        assert!(differs(&was[0], &d.video_still(0.1, 320, true).unwrap()) > 1000);
        // saved and opened: the layers still name their tracks
        let p = crate::video::TempFile::new("karvus_layers", "d").unwrap();
        std::fs::remove_file(&p.0).unwrap();
        std::fs::create_dir_all(&p.0).unwrap();
        d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "set_key", "clip": lead, "prop": "scale", "at": 2, "value": 0.5 })).unwrap(), serde_json::from_value(serde_json::json!({ "op": "set", "clip": lead, "set": { "hits": [{ "track": b, "prop": "rotate", "amount": 20 }] } })).unwrap()]).unwrap();
        let file = p.0.join("a.karvus");
        crate::daw::file::save(&mut d, &file).unwrap();
        let mut e = DawState::new();
        crate::daw::file::load(&mut e, &file).unwrap();
        std::fs::remove_dir_all(&p.0).unwrap();
        let c = e.project.video.film.clip(lead).unwrap().clone();
        let name = |id: u64| e.project.track(id).unwrap().name.clone();
        assert_eq!((name(c.notes_track().unwrap()), name(c.hits[0].track), c.keys.len()), ("Lead".into(), "Bass".into(), 1));
        // a deleted track takes its layers with it
        let bass = c.hits[0].track;
        e.remove_track(bass);
        assert!(e.project.video.film.clips().all(|c| c.notes_track() != Some(bass) && c.hits.is_empty()));
        assert!(e.project.video.film.clip(lead).is_some());
    }

    #[test]
    fn scenes_are_cut_saved_and_drawn() {
        let (mut d, a, b) = song();
        let one = |d: &mut DawState, v: serde_json::Value| d.film_edit(&[serde_json::from_value(v).unwrap()]);
        let id = one(&mut d, serde_json::json!({ "op": "add", "start": 4, "len": 8, "space": { "world": { "sky": true, "top": [0, 0, 0], "bottom": [0, 0, 0], "stars": 0, "floor": false, "fog": 0 },
            "shots": [{ "move": { "at": { "dist": 1.2 } } }],
            "nodes": [{ "id": 1, "name": "s", "what": { "screens": { "tracks": [a, b], "dim": 1 } }, "copies": { "n": 2, "gap": [30, 0, 0] }, "move": { "at": { "x": 15 }, "keys": { "x": [{ "at": 0, "v": 15 }, { "at": 8, "v": 23 }] }, "hits": [{ "track": b, "prop": "edge", "amount": 1 }] } }] } })).unwrap()[0][0];
        // a cut leaves both halves as they were
        let at = |b: f64| d.project.tempo().secs(b);
        let (t1, t2) = (at(5.0), at(9.0));
        let was = [t1, t2].map(|t| d.video_still(t, 320, true).unwrap());
        assert!(one(&mut d, serde_json::json!({ "op": "add_node", "clip": id, "node": { "what": { "screens": { "tracks": [77777] } } } })).is_err(), "no such track");
        assert!(one(&mut d, serde_json::json!({ "op": "set_node", "clip": id, "node": 5555, "set": { "name": "x" } })).is_err());
        one(&mut d, serde_json::json!({ "op": "split", "at": 7 })).unwrap();
        for (t, w) in [t1, t2].iter().zip(&was) {
            assert!(differs(w, &d.video_still(*t, 320, true).unwrap()) < 50, "at {t}");
        }
        if crate::video::space::draw::works() {
            assert!(was[0].px.chunks_exact(4).filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 60).count() > 5000, "the screen shows the track");
        }
        // changed by parts
        let n = d.project.video.film.clip(id).unwrap().space().unwrap().nodes[0].id;
        one(&mut d, serde_json::json!({ "op": "set_node", "clip": id, "node": n, "set": { "move": { "at": { "y": 2 } }, "what": { "screens": { "dim": 0.5 } } } })).unwrap();
        one(&mut d, serde_json::json!({ "op": "set_space", "clip": id, "set": { "world": { "fog": 0.5 } } })).unwrap();
        let s = d.project.video.film.clip(id).unwrap().space().unwrap().clone();
        assert_eq!((s.world.fog, s.world.floor, s.nodes[0].place.at.len(), s.tracks()), (0.5, false, 2, { let mut v = vec![a, b]; v.sort(); v }));
        // saved and opened: it still names its tracks
        let p = crate::video::TempFile::new("karvus_space", "d").unwrap();
        std::fs::remove_file(&p.0).unwrap();
        std::fs::create_dir_all(&p.0).unwrap();
        let file = p.0.join("a.karvus");
        crate::daw::file::save(&mut d, &file).unwrap();
        let mut e = DawState::new();
        crate::daw::file::load(&mut e, &file).unwrap();
        std::fs::remove_dir_all(&p.0).unwrap();
        let scenes: Vec<_> = e.project.video.film.clips().filter_map(|c| c.space()).collect();
        assert_eq!((scenes.len(), scenes[1].from), (2, 3.0));
        let names: Vec<String> = scenes[0].tracks().iter().map(|t| e.project.track(*t).unwrap().name.clone()).collect();
        assert!(names.contains(&"Lead".to_string()) && names.contains(&"Bass".to_string()));
        let bass = e.project.tracks.iter().find(|t| t.name == "Bass").unwrap().id;
        e.remove_track(bass);
        assert!(e.project.video.film.clips().filter_map(|c| c.space()).all(|s| s.tracks().len() == 1 && s.nodes[0].place.hits.is_empty()));
    }

    #[test]
    fn notes_push_a_clip() {
        let (mut d, _, b) = song();
        let j = |v| serde_json::from_value::<Op>(v).unwrap();
        d.film_edit(&[j(serde_json::json!({ "op": "add", "song": true, "start": 100, "len": 1 })), j(serde_json::json!({ "op": "add", "color": [255, 255, 255], "start": 0, "len": 8, "set": { "scale": 0.4, "hits": [{ "track": b, "prop": "scale", "amount": 1.0, "secs": 0.3 }] } }))]).unwrap();
        let mut lit = |t: f64| d.video_still(t, 160, true).unwrap().px.chunks(4).filter(|p| p[0] > 200).count();
        let (hit, rest, again) = (lit(0.01), lit(0.45), lit(0.51));
        assert!(hit > rest * 2 && again > rest * 2, "{hit} {rest} {again}");
    }
}
