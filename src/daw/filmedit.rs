//! Edits of the film (`video::film`) in the project: the Video mode and the MCP tools go
//! through `DawState::film_edit`. A clip's own sound is an audio clip on an ordinary audio
//! track (so it mixes, renders and takes effects like any other) that follows the clip.

use super::project::{AudioClip, Clip, ClipData, TrackKind};
use super::DawState;
use crate::audio::AudioBuf;
use crate::daw::tempo::Tempo;
use crate::video::hear::Hear;
use crate::video::film::{BendSound, Cx, Film, FilmClip, Media, Op, Showing, Sound};
use crate::video::media::{self, Image};
use crate::video::sound::SongSound;
use crate::video::track;
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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
    if !crate::platform::is_project_file(p) {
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
    Ok(Media { len: Some(i.duration), audio: i.has_audio, hear: crate::video::hear::of(p) })
}

/// The sound of `c`'s part of its file, sped up / reversed like the picture.
fn render_sound(c: &FilmClip, src_out: f64, sr: u32) -> Result<(Arc<AudioBuf>, Sound)> {
    let p = c.path().ok_or_else(|| anyhow!("no file"))?;
    let total = c.media_len.unwrap_or(0.0);
    let full = total <= WHOLE;
    let (lo, hi) = if full { (0.0, total) } else { ((c.src_in - ROOM).max(0.0), (src_out + ROOM).min(total)) };
    let mut buf = (*file_sound(p, lo, hi, c.hear)?).clone();
    if c.reverse {
        buf.channels.iter_mut().for_each(|ch| ch.reverse());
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
    Ok((Arc::new(buf), Sound { clip: 0, at: if c.reverse { hi } else { lo }, rate: c.rate(), full, bent: 0, hear: c.hear }))
}

/// The sound of a stretch of a file, silent where it has none. The last few are kept: a drag
/// asks for the same one again and again.
fn file_sound(p: &Path, lo: f64, hi: f64, hear: Hear) -> Result<Arc<AudioBuf>> {
    type Kept = Vec<((std::path::PathBuf, u64, u64, Hear, Option<std::time::SystemTime>), Arc<AudioBuf>)>;
    static LAST: parking_lot::Mutex<Kept> = parking_lot::Mutex::new(Vec::new());
    let key = (p.to_path_buf(), lo.to_bits(), hi.to_bits(), hear, crate::platform::stat(p).and_then(|m| m.modified()).ok());
    if let Some(x) = LAST.lock().iter().find(|x| x.0 == key) {
        return Ok(x.1.clone());
    }
    // the sound track may start after the picture
    let info = media::probe(p)?;
    if info.has_audio {
        hear.of(&info.tracks)?;
    }
    let lead = (info.offset_of(hear) - lo).clamp(0.0, hi - lo);
    let n = ((hi - lo) * 48_000.0).round() as usize;
    let mut buf = if lead < hi - lo { media::extract_audio_range(p, lo + lead, hi - lo - lead, hear).unwrap_or_else(|_| AudioBuf::new(2, 0, 48_000)) } else { AudioBuf::new(2, 0, 48_000) };
    let pad = (lead * 48_000.0).round() as usize;
    for ch in buf.channels.iter_mut() {
        if pad > 0 {
            ch.splice(0..0, std::iter::repeat_n(0.0, pad));
        }
        ch.resize(n.max(1), 0.0);
    }
    let buf = Arc::new(buf);
    let mut last = LAST.lock();
    if last.len() >= 3 {
        last.remove(0);
    }
    last.push((key, buf.clone()));
    Ok(buf)
}

/// A clip being looked at for an effect.
pub struct StudyJob {
    key: u64,
    pub fx: u64,
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl StudyJob {
    pub fn progress(&self) -> f32 {
        self.progress.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

/// Which second of the file shows `s` seconds into a clip with keyframes on its time.
fn bent_time(c: &FilmClip, t: &Tempo) -> impl Fn(f64) -> f64 {
    let (keys, start, from, t) = (c.keys.get(&crate::video::motion::Prop::Time).cloned().unwrap_or_default(), c.start, t.secs(c.start), t.clone());
    let first = c.src_in;
    move |s| crate::video::motion::value(&keys, t.beat(from + s) - start).map_or(first, |v| v as f64)
}

/// Changes when the sound of bent time has to be made again (never 0).
fn bent_print(c: &FilmClip, t: &Tempo) -> u64 {
    use std::hash::{Hash, Hasher};
    if !c.bends_sound() {
        return 0;
    }
    let (secs, at) = (t.dur(c.start, c.end()), bent_time(c, t));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let round = |v: f64| (v * 1e4).round() as i64;
    (round(secs), c.bend_sound as u8, c.path()).hash(&mut h);
    let keys = c.keys.get(&crate::video::motion::Prop::Time).map_or(0, |k| k.len());
    (0..=(keys * 16).clamp(64, 4096)).map(|i| i as f64 / (keys * 16).clamp(64, 4096) as f64 * secs).for_each(|s| round(at(s)).hash(&mut h));
    h.finish().max(1)
}

/// The sound of a clip whose time is bent, just as long as the clip.
fn render_bent(c: &FilmClip, t: &Tempo, sr: u32) -> Result<(Arc<AudioBuf>, Sound)> {
    let p = c.path().ok_or_else(|| anyhow!("no file"))?;
    let (secs, at) = (t.dur(c.start, c.end()), bent_time(c, t));
    let total = c.media_len.unwrap_or(0.0);
    let (mut lo, mut hi) = (0.0, total);
    if total > WHOLE {
        let n = (secs * 50.0).ceil().max(1.0) as usize;
        (lo, hi) = (0..=n).map(|i| at(secs * i as f64 / n as f64)).fold((f64::MAX, f64::MIN), |a, v| (a.0.min(v), a.1.max(v)));
        (lo, hi) = ((lo / ROOM).floor() * ROOM, ((hi + 0.2) / ROOM).ceil() * ROOM);
        (lo, hi) = (lo.clamp(0.0, total), hi.clamp(0.0, total));
    }
    if hi - lo < 1e-3 {
        bail!("its keyframes are past the end of the file");
    }
    let src = file_sound(p, lo, hi, c.hear)?;
    let buf = crate::dsp::bend::bend(&src, sr, secs, c.bend_sound == BendSound::Keep, &|s| at(s) - lo);
    Ok((Arc::new(buf), Sound { clip: 0, at: c.src_in, rate: c.rate(), full: false, bent: bent_print(c, t), hear: c.hear }))
}

/// Something being followed through a video (`video::track`), and what for.
pub struct TrackJob {
    /// What is followed and what for (None: the camera itself is looked for).
    ask: Option<(Arc<track::Ask>, track::Use)>,
    pub clip: u64,
    rx: std::sync::mpsc::Receiver<Result<Found>>,
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
}

enum Found {
    Way(track::Path),
    Camera(crate::video::matchmove::Found),
}

impl TrackJob {
    pub fn progress(&self) -> f32 {
        self.progress.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

impl DawState {
    /// Follow what is in a mask of a clip, from beat `at` on (or back), in the background.
    pub fn track_motion(&mut self, clip: u64, mask: usize, at: f64, back: bool, how: track::How, what: track::Use) -> Result<()> {
        if self.tracking.is_some() {
            bail!("something is being followed already");
        }
        let v = &self.project.video;
        // (what it is for has to work before the wait)
        if let track::Use::Pin(id) = what {
            let kind = crate::video::fx::VideoFxType::every().find(|k| k.name() == "Corner Pin").ok_or_else(|| anyhow!("no Corner Pin effect"))?;
            if !v.film.all_clips().any(|c| c.id == id && c.fx.iter().any(|f| f.kind == kind)) {
                self.film_edit(&[Op::AddFx { clip: id, kind, params: Default::default(), file: None, files: Default::default() }])?;
            }
        }
        let v = &self.project.video;
        let ask = Arc::new(track::Ask::new(&v.film, clip, mask, at, back, how, &self.project.tempo(), [v.width as f64, v.height as f64])?);
        ask.ops(&v.film, &Vec::new(), what)?;
        let (tx, rx) = std::sync::mpsc::channel();
        let (progress, cancel) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (a, p, c) = (ask.clone(), progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let _ = tx.send(a.run(&p, &c).map(Found::Way));
        });
        self.tracking = Some(TrackJob { ask: Some((ask, what)), clip, rx, progress, cancel });
        Ok(())
    }

    /// Work out how the camera of a clip was moved, in the background: a 3D scene seen by the
    /// same one is put over it.
    pub fn match_camera(&mut self, clip: u64) -> Result<()> {
        if self.tracking.is_some() {
            bail!("something is being followed already");
        }
        let c = self.project.video.film.clip(clip).ok_or_else(|| anyhow!("no clip {clip}"))?;
        let ask = crate::video::matchmove::Ask::new(&crate::video::snap::VideoSnap::build(&self.project), c)?;
        let (tx, rx) = std::sync::mpsc::channel();
        let (progress, cancel) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (p, c) = (progress.clone(), cancel.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask.run(&p, &c)));
            let _ = tx.send(r.unwrap_or_else(|_| Err(anyhow!("the camera can't be worked out"))).map(Found::Camera));
        });
        self.tracking = Some(TrackJob { ask: None, clip, rx, progress, cancel });
        Ok(())
    }

    pub fn stop_tracking(&mut self) {
        if let Some(j) = self.tracking.take() {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn poll_tracking(&mut self) {
        if let Some(r) = self.tracking.as_ref().and_then(|j| match j.rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            r => Some(r.unwrap_or_else(|_| Err(anyhow!("following it failed")))),
        }) {
            let r = self.tracked(r);
            self.status = Some(match r {
                Ok(s) => s,
                Err(e) => format!("{e:#}"),
            });
        }
    }

    /// Look at the clips whose effects need it, one at a time, once their settings rest.
    pub(super) fn poll_study(&mut self) {
        let any = self.project.video.film.all_clips().any(|c| c.fx.iter().any(|f| f.enabled && crate::video::study::kind(f).is_some()));
        if !any && self.study.is_none() {
            return;
        }
        if self.study_checked.is_some_and(|t| t.elapsed().as_millis() < 250) {
            return;
        }
        self.study_checked = Some(std::time::Instant::now());
        let asks = crate::video::study::asks(&self.video_snap());
        if let Some(j) = &self.study {
            let over = j.done.load(Ordering::Acquire);
            if !over && asks.iter().all(|a| a.need.key != j.key) {
                j.cancel.store(true, Ordering::Relaxed);
            }
            if !over {
                return;
            }
            if let Some(crate::video::study::Study::Failed(e)) = crate::video::study::get(j.key).as_deref() {
                self.status = Some(e.clone());
            }
            self.study = None;
            self.invalidate_video();
        }
        let first = asks.into_iter().next();
        let key = first.as_ref().map_or(0, |a| a.need.key);
        if self.study_next.is_none_or(|n| n.0 != key) {
            self.study_next = Some((key, std::time::Instant::now()));
        }
        let Some(a) = first.filter(|_| self.study_next.is_some_and(|n| n.1.elapsed().as_millis() > 600)) else { return };
        let job = StudyJob { key, fx: a.need.fx, progress: Default::default(), cancel: Default::default(), done: Default::default() };
        let (p, c, d) = (job.progress.clone(), job.cancel.clone(), job.done.clone());
        std::thread::spawn(move || {
            let _ = a.run(&|x| p.store((x * 1000.0) as u32, Ordering::Relaxed), &c);
            d.store(true, Ordering::Release);
        });
        self.study = Some(job);
    }

    /// Wait for it (headless).
    pub fn finish_tracking(&mut self) -> Result<String> {
        let r = self.tracking.as_ref().ok_or_else(|| anyhow!("nothing is being followed"))?.rx.recv();
        self.tracked(r.unwrap_or_else(|_| Err(anyhow!("following it failed"))))
    }

    fn tracked(&mut self, r: Result<Found>) -> Result<String> {
        let Some(j) = self.tracking.take() else { bail!("nothing is being followed") };
        let (path, (ask, what)) = match (r?, j.ask) {
            (Found::Way(p), Some(a)) => (p, a),
            (Found::Camera(f), _) => {
                if self.project.video.film.clip(j.clip).is_none() {
                    bail!("the clip is gone");
                }
                self.push_undo();
                let id = self.film_edit(&f.ops)?[0][0];
                self.film_ui.sel = vec![id];
                return Ok(format!("Found the camera ({:.1} pixels off): clip {id} is a 3D scene seen by it. Drag its cube in place, or put other things there", f.off));
            }
            _ => bail!("nothing is being followed"),
        };
        let ops = ask.ops(&self.project.video.film, &path, what)?;
        self.push_undo();
        self.film_edit(&ops)?;
        let lost = if ask.whole(&path) { "" } else { ", then lost it: go on from there after moving the mask" };
        Ok(format!("Followed it for {:.1} s ({} keyframes){lost}", path.last().map_or(0.0, |p| self.project.tempo().dur(p.0.min(path[0].0), p.0.max(path[0].0))), path.len()))
    }

    /// Subtitles as text clips on a track of their own, the first second of the file at `at`.
    pub fn add_captions(&mut self, file: &Path, at: f64) -> Result<Vec<u64>> {
        let list = crate::video::captions::read(file)?;
        let t = self.project.tempo();
        let name = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Captions".into());
        let track = self.film_edit(&[Op::AddTrack { name: Some(name), index: None }])?[0][0];
        let mut from = at;
        let ops = list.iter().map(|(a, b, text)| {
            let start = t.add_secs(at, *a).max(from);
            let end = t.add_secs(at, *b);
            from = end.max(start);
            (start, end, text)
        }).filter(|(a, b, _)| b - a > 0.01).map(|(start, end, text)| serde_json::from_value(serde_json::json!({ "op": "add", "text": text, "track": track, "start": start, "len": end - start, "set": { "y": 0.36, "scale": 0.6 } }))).collect::<Result<Vec<Op>, _>>()?;
        Ok(self.film_edit(&ops)?.into_iter().flatten().collect())
    }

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
                    film.apply(&Op::Add { path: None, text: None, color: None, song: true, notes: None, space: None, adjust: false, comp: None, track: t.first().copied(), start: 0.0, len: None, src_in: 0.0, insert: false, set: None }, &mut cx)?;
                }
                out.push(film.apply(&op, &mut cx).map_err(step)?);
            }
            film.check_size()?;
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
        let inside = film.inside;
        film.enter(None);
        let mut was = before.clone();
        was.enter(None);
        let before = &was;
        let (shown, shown_before) = (film.showings(), before.showings());
        let none = Vec::new();
        let tempo = self.project.tempo();
        let sr = self.engine.sample_rate();
        let timing = |c: &FilmClip| ((c.start, c.len, c.src_in, c.speed, c.reverse, c.sound_on, c.enabled, c.hear), bent_print(c, &tempo));
        let mut used: HashSet<u64> = HashSet::new();
        let mut dirty = false;
        for t in film.all_tracks_mut() {
            // sounds of one video track share an audio track
            let mut home = t.clips.iter().filter_map(|c| c.sound).find_map(|s| self.project.tracks.iter().find(|t| t.clips.iter().any(|c| c.id == s.clip)).map(|t| t.id));
            for c in t.clips.iter_mut() {
                let old = before.all_clips().find(|x| x.id == c.id);
                if !(c.sound_on && c.has_audio && c.path().is_some()) {
                    c.sound = None;
                    c.sounds.clear();
                    continue;
                }
                let (shows, shows_before) = (shown.get(&c.id).unwrap_or(&none), shown_before.get(&c.id).unwrap_or(&none));
                if old.is_some_and(|o| timing(o) == timing(c)) && shows == shows_before {
                    used.extend(c.sound.map(|s| s.clip));
                    used.extend(&c.sounds);
                    continue;
                }
                dirty = true;
                let own = c.sound.is_some() && old.and_then(|o| o.sound).map(|s| s.clip) == c.sound.map(|s| s.clip);
                if !own {
                    c.sounds.clear();
                }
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
                let bent = bent_print(c, &tempo);
                let covers = c.sound.is_some_and(|s| {
                    if s.hear != c.hear {
                        return false;
                    }
                    if bent != 0 || s.bent != 0 {
                        return s.bent == bent;
                    }
                    let dur = self.audio_clip_mut(s.clip).and_then(|a| if let ClipData::Audio(a) = &a.data { Some(a.original().duration_secs()) } else { None }).unwrap_or(0.0);
                    let (a, b) = (s.at, s.at + s.rate * dur);
                    s.rate == c.rate() && (s.full || (a.min(b) <= c.src_in + 1e-3 && a.max(b) >= src_out - 1e-3))
                });
                if !covers {
                    match if bent != 0 { render_bent(c, &tempo, sr) } else { render_sound(c, src_out, sr) } {
                        Ok((buf, s)) => {
                            let id = match c.sound {
                                Some(o) => {
                                    if let Some(ClipData::Audio(a)) = self.audio_clip_mut(o.clip).map(|x| &mut x.data) {
                                        a.set_original(buf, 0);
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
                                    let data = ClipData::Audio(AudioClip { buf, offset: 0, gain: 1.0, path: None, video: None, moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() });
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
                // one audio clip for each time it is shown
                c.sounds.truncate(shows.len().saturating_sub(1));
                c.sounds.retain(|id| self.project.clip(*id).is_some());
                while c.sounds.len() + 1 < shows.len() {
                    let Some(a) = self.audio_clip_mut(s.clip).cloned() else { break };
                    let mut a = self.fresh_clip(&a);
                    a.id = self.project.new_id();
                    c.sounds.push(a.id);
                    if let Some(tr) = self.project.tracks.iter_mut().find(|t| t.clips.iter().any(|x| x.id == s.clip)) {
                        tr.clips.push(a);
                    }
                }
                let main = self.audio_clip_mut(s.clip).and_then(|a| if let ClipData::Audio(a) = &a.data { Some(a.original().clone()) } else { None });
                let part = |c: &FilmClip, w: Option<&Showing>| w.map(|w| ((c.start + w.by).max(w.from), (c.end() + w.by).min(w.to), w.by)).filter(|p| c.enabled && w.is_some_and(|w| w.on) && p.1 - p.0 > 1e-6);
                for (k, id) in std::iter::once(s.clip).chain(c.sounds.iter().copied()).enumerate() {
                    used.insert(id);
                    let now = part(c, shows.get(k));
                    let heard = old.filter(|o| o.sound_on && (k == 0 || o.sounds.get(k - 1) == Some(&id))).map(|o| part(o, shows_before.get(k)).is_some());
                    let Some(a) = self.audio_clip_mut(id) else { continue };
                    // (muting it in the arrangement stays, unless the film turns it on or off)
                    if heard != Some(now.is_some()) {
                        a.muted = now.is_none();
                    }
                    let (from, to, by) = now.unwrap_or((c.start, c.end(), 0.0));
                    (a.start, a.len) = (from, to - from);
                    if let ClipData::Audio(a) = &mut a.data {
                        let first = first + s.rate * tempo.dur(c.start + by, from);
                        let into = if s.bent != 0 { tempo.dur(c.start + by, from) } else { (first - s.at) / s.rate };
                        let from = (into * sr as f64).round().max(0.0) as usize;
                        a.set_original(main.clone().unwrap_or_else(|| a.original().clone()), from);
                    }
                }
            }
        }
        // sounds whose film clip went away
        let gone: HashSet<u64> = before.all_clips().flat_map(|c| c.sound.map(|s| s.clip).into_iter().chain(c.sounds.iter().copied())).filter(|id| !used.contains(id)).collect();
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
        film.enter(inside);
        self.project.video.film = film;
        self.snap_dirty |= dirty;
    }

    /// What the video's effects listen to (`fxlib::Show::Sound`): -1 the song, else a track.
    fn sounds_asked(&self) -> Vec<i64> {
        use crate::video::fxlib::Show;
        let p = &self.project;
        let own = p.tracks.iter().flat_map(|t| t.video.fx.iter().chain(t.clips.iter().flat_map(|c| c.video_fx.iter())));
        let mut v: Vec<i64> = p.video.film.all_clips().flat_map(|c| c.fx.iter()).chain(own).filter(|f| f.enabled).flat_map(|f| f.refs(Show::Sound).into_iter().map(|i| f.p(i).round() as i64)).filter(|v| *v < 0).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// A job that renders what they listen to (None: nothing). Stops playback.
    pub fn sound_job(&self) -> Option<impl FnOnce() -> SongSound + Send + 'static> {
        let asked = self.sounds_asked();
        if asked.is_empty() {
            return None;
        }
        type Job = Box<dyn FnOnce(&dyn Fn(f32)) -> AudioBuf + Send>;
        let song: Option<Job> = asked.contains(&-1).then(|| Box::new(self.mixdown_range(0.0, self.project.song_end(), false)) as Job);
        let tracks: Vec<(u64, Job)> = asked.iter().filter(|v| **v < -1).map(|v| (-v - 1) as u64).filter_map(|id| Some((id, Box::new(self.bounce_render(id, super::BounceFrom::Fader).ok()?) as Job))).collect();
        Some(move || SongSound { song: song.map(|f| Arc::new(f(&|_| {}))), tracks: tracks.into_iter().map(|(id, f)| (id, Arc::new(f(&|_| {})))).collect() })
    }

    /// Listen to the song in the background, for effects that draw its sound.
    pub fn listen(&mut self) {
        let Some(job) = self.sound_job().filter(|_| !self.listening()) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
        self.listen_job = Some(rx);
    }

    pub fn listening(&self) -> bool {
        self.listen_job.is_some()
    }

    pub(super) fn poll_listen(&mut self) {
        match self.listen_job.as_ref().map(|j| j.try_recv()) {
            Some(Ok(s)) => {
                self.song_sound = Some(Arc::new(s));
                self.listen_job = None;
                self.invalidate_video();
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => self.listen_job = None,
            _ => {}
        }
    }

    /// The finished picture `secs` into the song, `w` pixels wide. Without `wait`, files that
    /// are still being decoded are an error saying so instead of a long pause.
    pub fn video_still(&mut self, secs: f64, w: u32, wait: bool) -> Result<Image> {
        self.project.video.film.enter(None);
        // effects that draw the sound need to have heard it
        if self.song_sound.is_none() {
            if wait {
                self.song_sound = self.sound_job().map(|j| Arc::new(j()));
            } else if !self.sounds_asked().is_empty() {
                self.listen();
                bail!("listening to the song for its effects: try again in a few seconds");
            }
        }
        if wait {
            crate::video::study::all(&crate::video::snap::VideoSnap::build(&self.project), &|_, _| {}, &AtomicBool::new(false))?;
        } else if !crate::video::study::asks(&crate::video::snap::VideoSnap::build(&self.project)).is_empty() {
            bail!("still looking at a clip for its effects: try again in a few seconds");
        }
        let snap = crate::video::snap::VideoSnap { sound: self.song_sound.clone(), ..crate::video::snap::VideoSnap::build(&self.project) };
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
            crate::video::render(&snap, secs, &mut img, &|p: &std::path::Path| sources.get(p).cloned());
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
    use crate::video::fx::VideoFxType;
    use crate::video::motion::Prop;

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

    /// Masks, mattes, adjustment layers, groups and moving text, in the finished picture.
    #[test]
    fn layers_in_the_picture() {
        use serde_json::json;
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        let go = |d: &mut DawState, v: serde_json::Value| d.film_edit(&[serde_json::from_value(v).unwrap()]).map(|r| r[0].clone());
        let px = |d: &mut DawState, beat: f64, x: f32, y: f32| {
            let i = d.video_still(beat, 320, true).unwrap();
            let k = ((y * i.h as f32) as usize * i.w as usize + (x * i.w as f32) as usize) * 4;
            [i.px[k], i.px[k + 1], i.px[k + 2]]
        };
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) < 6);
        let blue = go(&mut d, json!({ "op": "add", "color": [0, 0, 200], "start": 0, "len": 8 })).unwrap()[0];
        let red = go(&mut d, json!({ "op": "add", "color": [200, 0, 0], "start": 0, "len": 8 })).unwrap()[0];
        go(&mut d, json!({ "op": "add_mask", "clip": red, "mask": "rectangle" })).unwrap();
        assert!(near(px(&mut d, 1.0, 0.5, 0.5), [200, 0, 0]) && near(px(&mut d, 1.0, 0.1, 0.5), [0, 0, 200]), "the mask cuts red out");
        // an adjustment layer inverts all of it
        let adj = go(&mut d, json!({ "op": "add", "adjust": true, "start": 4, "len": 4 })).unwrap()[0];
        go(&mut d, json!({ "op": "add_fx", "clip": adj, "kind": "Invert", "params": { VideoFxType::Invert.params()[0].name: 1 } })).unwrap();
        assert!(near(px(&mut d, 1.0, 0.5, 0.5), [200, 0, 0]) && near(px(&mut d, 5.0, 0.5, 0.5), [55, 255, 255]) && near(px(&mut d, 5.0, 0.1, 0.5), [255, 255, 55]));
        // the two as one, half its size
        let g = go(&mut d, json!({ "op": "group", "clips": [blue, red] })).unwrap()[0];
        assert!(near(px(&mut d, 1.0, 0.5, 0.5), [200, 0, 0]) && near(px(&mut d, 1.0, 0.1, 0.5), [0, 0, 200]), "looks the same");
        go(&mut d, json!({ "op": "set", "clip": g, "set": { "scale": 0.5 } })).unwrap();
        assert!(near(px(&mut d, 1.0, 0.1, 0.5), [0, 0, 0]) && near(px(&mut d, 1.0, 0.3, 0.5), [0, 0, 200]) && near(px(&mut d, 1.0, 0.5, 0.5), [200, 0, 0]));
        // a glow from the library reaches past it
        let lib = |n: &str| VideoFxType::every().find(|k| k.name() == n).unwrap();
        go(&mut d, json!({ "op": "add_fx", "clip": g, "kind": lib("Gaussian Blur"), "params": { "Blurriness": 60 } })).unwrap();
        let p = px(&mut d, 1.0, 0.24, 0.5);
        assert!(p[2] > 20 && p[2] < 150, "soft edge outside its box: {p:?}");
        // cut by a text's letters that come in one by one
        let t = go(&mut d, json!({ "op": "add", "text": "HHHHHH", "start": 0, "len": 8, "set": { "animate": [{ "opacity": 0.0, "beats": 0.01, "stagger": 1.0 }] } })).unwrap()[0];
        let track = d.project.video.film.tracks.iter().find(|x| x.clips.iter().any(|c| c.id == t)).unwrap().id;
        go(&mut d, json!({ "op": "set", "clip": g, "set": { "scale": 1.0 } })).unwrap();
        go(&mut d, json!({ "op": "set_matte", "clip": g, "matte": { "track": track } })).unwrap();
        let lit = |d: &mut DawState, beat: f64| d.video_still(beat, 320, true).unwrap().px.chunks_exact(4).filter(|p| p[0] as u32 + p[2] as u32 > 60).count();
        let (a, b, c) = (lit(&mut d, 0.0), lit(&mut d, 1.5), lit(&mut d, 3.9));
        assert!(a < b && b < c && c < 320 * 180 / 3, "{a} {b} {c}");
        // it all comes back from a file
        let before = d.video_still(3.5, 320, true).unwrap().px;
        let dir = std::env::temp_dir().join(format!("karvus_layers_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("p.karvus");
        crate::daw::file::save(&mut d, &f).unwrap();
        let mut e = DawState::new();
        crate::daw::file::load(&mut e, &f).unwrap();
        assert!(e.video_still(3.5, 320, true).unwrap().px == before);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A square that wanders and grows is followed: by its mask, another clip, corners pinned
    /// to it, and by the picture itself so it stands still.
    #[test]
    fn motion_is_followed() {
        use crate::video::track::{How, Use};
        use serde_json::json;
        let file = crate::video::TempFile::new("karvus_track", "mp4").unwrap();
        // a patterned square on grey, 40 px a second to the right and 20 down
        let made = std::process::Command::new(crate::video::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=0x606060:s=640x360:r=25:d=2", "-f", "lavfi", "-i", "testsrc=s=120x120:r=25:d=2,loop=-1:1", "-filter_complex", "[0][1]overlay=x=100+40*t:y=80+20*t:shortest=1", "-t", "2", "-c:v", "mpeg4", "-q:v", "2"])
            .arg(&file.0)
            .status()
            .unwrap();
        assert!(made.success());
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        (d.project.video.width, d.project.video.height) = (640, 360);
        let go = |d: &mut DawState, v: serde_json::Value| d.film_edit(&[serde_json::from_value(v).unwrap()]).unwrap()[0].clone();
        let c = go(&mut d, json!({ "op": "add", "path": file.0, "start": 1 }))[0];
        let sq = |x: f32, y: f32| json!({ "x": x / 640.0, "y": y / 360.0 });
        go(&mut d, json!({ "op": "add_mask", "clip": c, "mask": { "mode": "path", "points": [sq(100.0, 80.0), sq(220.0, 80.0), sq(220.0, 200.0), sq(100.0, 200.0)] } }));
        let on = go(&mut d, json!({ "op": "add", "color": [255, 0, 0], "start": 0, "len": 4, "set": { "w": 0.1, "h": 0.1, "x": 0.1 } }))[0];
        let run = |d: &mut DawState, at: f64, back: bool, what: Use| {
            d.track_motion(c, 0, at, back, How::Turn, what).unwrap();
            d.finish_tracking().unwrap()
        };
        run(&mut d, 1.0, false, Use::Mask);
        let v = |d: &DawState, id: u64| d.project.video.film.clip(id).unwrap().clone();
        let p = v(&d, c).masks[0].shape(1.5);
        let near = |a: f32, b: f32, by: f32| (a - b).abs() < by;
        assert!(near(p[0].x * 640.0, 160.0, 2.0) && near(p[0].y * 360.0, 110.0, 2.0) && near(p[2].x * 640.0, 280.0, 2.0), "{p:?}");
        // back from the end gives the same way
        let mut back = v(&d, c);
        run(&mut d, 2.9, true, Use::Mask);
        std::mem::swap(&mut back.masks, &mut d.project.video.film.clip_mut(c).unwrap().masks);
        let q = back.masks[0].shape(0.1);
        assert!(near(q[0].x * 640.0, 104.0, 3.0) && near(q[0].y * 360.0, 82.0, 3.0), "{q:?}");
        run(&mut d, 1.0, false, Use::Follow(on));
        let k = v(&d, on);
        assert!(near(k.value(Prop::X, 2.5) * 640.0, 64.0 + 60.0, 2.0) && near(k.value(Prop::Y, 2.5) * 360.0, 30.0, 2.0) && near(k.value(Prop::Scale, 2.5), 1.0, 0.03));
        // pinned: a full picture on the square's corners
        let full = go(&mut d, json!({ "op": "add", "color": [0, 255, 0], "start": 0, "len": 4 }))[0];
        run(&mut d, 1.0, false, Use::Pin(full));
        let i = d.video_still(2.5, 640, true).unwrap();
        let px = |x: usize, y: usize| { let k = (y * 640 + x) * 4; [i.px[k], i.px[k + 1], i.px[k + 2]] };
        assert!(px(220, 170) == [0, 255, 0] && px(150, 170)[1] < 130 && px(220, 240)[1] < 130, "{:?} {:?}", px(220, 170), px(150, 170));
        go(&mut d, json!({ "op": "delete", "clips": [full, on] }));
        run(&mut d, 1.0, false, Use::Stabilize);
        let k = v(&d, c);
        assert!(near(k.value(Prop::X, 2.5) * 640.0, -60.0, 2.0) && near(k.value(Prop::Y, 2.5) * 360.0, -30.0, 2.0), "{} {}", k.value(Prop::X, 2.5) * 640.0, k.value(Prop::Y, 2.5) * 360.0);
        // flat grey has nothing to follow
        go(&mut d, json!({ "op": "add_mask", "clip": c, "mask": { "points": [sq(400.0, 10.0), sq(500.0, 10.0), sq(500.0, 60.0)] } }));
        d.track_motion(c, 1, 1.0, false, How::Turn, Use::Mask).unwrap();
        assert!(d.finish_tracking().is_err() && d.tracking.is_none());
    }

    #[test]
    fn captions_become_text() {
        let f = crate::video::TempFile::new("karvus_caps", "srt").unwrap();
        std::fs::write(&f.0, "1\n00:00:01,000 --> 00:00:02,000\nOne\n\n2\n00:00:02,000 --> 00:00:04,000\nTwo\nlines\n").unwrap();
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let ids = d.add_captions(&f.0, 4.0).unwrap();
        let c = d.project.video.film.clip(ids[1]).unwrap();
        assert_eq!((ids.len(), c.start, c.len), (2, 8.0, 4.0));
        assert_eq!(crate::video::text::source_text(c.path().unwrap()).unwrap().text, "Two\nlines");
    }

    /// Effects that draw the sound hear the song.
    #[test]
    fn effects_hear_the_song() {
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        let sr = d.engine.sample_rate();
        let mut b = AudioBuf::new(2, sr as usize * 4, sr);
        b.channels.iter_mut().for_each(|c| c.iter_mut().enumerate().for_each(|(i, v)| *v = (i as f32 * 440.0 * std::f32::consts::TAU / sr as f32).sin() * 0.8));
        d.add_audio_clip(None, 0.0, Arc::new(b), "tone", None);
        let wave = VideoFxType::every().find(|k| k.name() == "Audio Waveform").unwrap();
        let ops = [serde_json::json!({ "op": "add", "color": [0, 0, 0], "start": 0, "len": 8 })].map(|v| serde_json::from_value(v).unwrap());
        let id = d.film_edit(&ops).unwrap()[0][0];
        d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add_fx", "clip": id, "kind": wave })).unwrap()]).unwrap();
        let shown = |d: &mut DawState, beat: f64| d.video_still(beat, 320, true).unwrap().px;
        assert!(shown(&mut d, 2.0) != shown(&mut d, 6.0), "the tone, then silence");
        assert!(d.song_sound.is_some());
    }

    /// The sound of a clip in a group goes where the group goes, plays as often as it is shown,
    /// and is silent when the group is gone.
    #[test]
    fn sound_follows_the_group() {
        let Some(f) = footage() else { return };
        let mut d = DawState::new();
        d.project.bpm = 120.0;
        let id = d.film_edit(&[add(&f.0, 0.0)]).unwrap()[0][0];
        let r = d.film_edit(&[Op::Group { clips: vec![id], name: None }]).unwrap();
        let (g, comp) = (r[0][0], r[0][1]);
        assert_eq!((audio(&d).len(), audio(&d)[0].0), (1, 0.0));
        let start = |clip: u64, to: f64| Op::Move { moves: vec![MoveTo { clip, start: to, track: None }], insert: false };
        d.film_edit(&[start(g, 20.0)]).unwrap();
        assert_eq!(audio(&d)[0].0, 20.0);
        // trimmed at its start by 4 s: the tone at once
        d.film_edit(&[Op::Trim { clip: g, edge: Edge::Start, to: 28.0, ripple: false }]).unwrap();
        let a = audio(&d);
        assert!(a[0].0 == 28.0 && (a[0].1 - 8.0).abs() < 0.2 && a[0].2 == 4.0 && a[0].3, "{a:?}");
        // shown again
        let again = d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add", "comp": comp, "start": 50.0 })).unwrap()]).unwrap()[0][0];
        let a = audio(&d);
        assert_eq!((a.len(), a[0].0, a[1].0, a[1].2), (2, 28.0, 50.0, 0.0), "{a:?}");
        // saved and loaded, both still follow
        let dir = std::env::temp_dir().join(format!("karvus-groupsound-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::daw::file::save(&mut d, &dir.join("a.karvus")).unwrap();
        let mut d = DawState::new();
        crate::daw::file::load(&mut d, &dir.join("a.karvus")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        d.film_edit(&[start(again, 60.0)]).unwrap();
        assert_eq!(audio(&d).iter().map(|a| a.0).collect::<Vec<_>>(), [28.0, 60.0]);
        let muted = |d: &DawState| d.project.tracks.iter().flat_map(|t| &t.clips).map(|c| c.muted).collect::<Vec<_>>();
        assert_eq!(muted(&d), [false, false]);
        d.film_edit(&[Op::Delete { clips: vec![again], ripple: false }]).unwrap();
        assert_eq!(muted(&d), [false]);
        d.film_edit(&[Op::Delete { clips: vec![g], ripple: false }]).unwrap();
        assert_eq!(muted(&d), [true], "kept for when the group is used again");
        d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add", "comp": comp, "start": 4.0 })).unwrap()]).unwrap();
        assert_eq!((muted(&d), audio(&d)[0].0), (vec![false], 4.0));
    }

    /// Reversing a film clip's sound in the arrangement turns the film clip, picture and all.
    #[test]
    fn reversed_in_the_arrangement() {
        let Some(f) = footage() else { return };
        let mut d = DawState::new();
        let id = d.film_edit(&[add(&f.0, 0.0)]).unwrap()[0][0];
        let film = |d: &DawState| d.project.video.film.clips().find(|c| c.id == id).unwrap().clone();
        let heard = film(&d).sound.unwrap().clip;
        for back in [true, false] {
            assert_eq!(d.reverse_clips(&[heard]), 1);
            assert!(film(&d).reverse == back && !d.project.clip(heard).unwrap().1.shift().unwrap().back);
        }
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

    /// Formulas are saved with their tracks, undone, and know when one is gone.
    #[test]
    fn formulas_are_saved() {
        let mut d = DawState::new();
        d.project.add_track(TrackKind::Instrument, "Bass");
        let kick = d.project.add_track(TrackKind::Instrument, "Kick");
        let op = |v: serde_json::Value| serde_json::from_value::<Op>(v).unwrap();
        let id = d.film_edit(&[op(serde_json::json!({ "op": "add", "color": [9, 9, 9], "start": 0, "len": 8 }))]).unwrap()[0][0];
        d.checkpoint();
        d.film_edit(&[op(serde_json::json!({ "op": "add_fx", "clip": id, "kind": "Blur" })), op(serde_json::json!({ "op": "set_formula", "clip": id, "prop": "scale", "formula": "value + hit(\"kick\")" })), op(serde_json::json!({ "op": "split", "at": 2.0 }))]).unwrap();
        let dir = std::env::temp_dir().join(format!("karvus_formula_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.karvus");
        crate::daw::file::save(&mut d, &path).unwrap();
        let mut e = DawState::new();
        crate::daw::file::load(&mut e, &path).unwrap();
        let c = e.project.video.film.clips().nth(1).unwrap().clone();
        assert_eq!((c.formulas[&Prop::Scale].show(&e.project.names()), c.since), ("value + hit(\"Kick\")".into(), 2.0));
        let k = e.project.tracks.iter().find(|t| t.name == "Kick").unwrap().id;
        e.remove_track(k);
        assert!(e.project.video.film.clips().all(|c| c.formulas[&Prop::Scale].is_lost()));
        let _ = std::fs::remove_dir_all(&dir);
        d.checkpoint();
        d.undo();
        assert!(d.project.track(kick).is_some() && d.project.video.film.clips().all(|c| !c.has_formulas()));
    }

    /// Keyframes on a clip's time bend its sound, and are followed by motion tracking.
    #[test]
    fn bent_time_is_heard() {
        let file = crate::video::TempFile::new("karvus_bent", "mp4").unwrap();
        let made = std::process::Command::new(crate::video::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=0x606060:s=640x360:r=25:d=2", "-f", "lavfi", "-i", "testsrc=s=120x120:r=25:d=2,drawbox=color=red:t=6,loop=-1:1", "-f", "lavfi", "-i", "sine=frequency=440:duration=2:sample_rate=48000", "-filter_complex", "[0][1]overlay=x=100+40*t:y=80+20*t:shortest=1", "-t", "2", "-c:v", "mpeg4", "-q:v", "2"])
            .arg(&file.0)
            .status()
            .unwrap();
        assert!(made.success());
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        (d.project.video.width, d.project.video.height) = (640, 360);
        let go = |d: &mut DawState, v: serde_json::Value| d.film_edit(&[serde_json::from_value(v).unwrap()]).unwrap()[0].clone();
        let c = go(&mut d, serde_json::json!({ "op": "add", "path": file.0, "start": 1 }))[0];
        let key = |d: &mut DawState, at: f64, v: f64| go(d, serde_json::json!({ "op": "set_key", "clip": c, "prop": "time", "at": at, "value": v, "ease": "Linear" }));
        // there at double speed, a stop, and back
        key(&mut d, 1.0, 0.0);
        key(&mut d, 1.75, 1.5);
        key(&mut d, 2.25, 1.5);
        key(&mut d, 2.98, 0.4);
        let heard = |d: &DawState| {
            let id = d.project.video.film.clip(c).unwrap().sound.unwrap().clip;
            let k = d.project.clip(id).unwrap().1;
            let ClipData::Audio(a) = &k.data else { panic!() };
            let sr = a.buf.sample_rate as f64;
            let part = |s: f64, e: f64| a.buf.channels[0][a.offset + (s * sr) as usize..a.offset + (e * sr) as usize].to_vec();
            let hz = |x: &[f32]| x.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64 / x.len() as f64 * sr;
            let loud = |x: &[f32]| x.iter().fold(0.0f32, |a, v| a.max(v.abs()));
            (hz(&part(0.2, 0.7)), loud(&part(0.85, 1.15)), hz(&part(1.4, 1.8)), k.start)
        };
        let h = heard(&d);
        assert!((h.0 - 440.0).abs() < 8.0 && h.1 < 0.01 && (h.2 - 440.0).abs() < 8.0 && h.3 == 1.0, "{h:?}");
        // its sound can be pitched, not stretched, and stays so when the film changes
        let sound = d.project.video.film.clip(c).unwrap().sound.unwrap().clip;
        d.shift_clips(&[sound], |s| s.with_cents(1200.0).with_stretch(3.0));
        d.finish_clips();
        let h = heard(&d);
        assert!((h.0 - 880.0).abs() < 12.0 && d.project.clip(sound).unwrap().1.shift().unwrap().stretch == 1.0, "{h:?}");
        key(&mut d, 2.98, 0.41);
        d.finish_clips();
        let h = heard(&d);
        assert!((h.0 - 880.0).abs() < 12.0 && h.3 == 1.0, "{h:?}");
        d.shift_clips(&[sound], |_| Default::default());
        key(&mut d, 2.98, 0.4);
        d.finish_clips();
        go(&mut d, serde_json::json!({ "op": "set", "clip": c, "set": { "bend_sound": "tape" } }));
        let h = heard(&d);
        assert!((h.0 - 880.0).abs() < 8.0 && (h.2 - 663.0).abs() < 12.0, "{h:?}");
        // cut: each half has its own; whole again without keyframes
        let half = go(&mut d, serde_json::json!({ "op": "split", "at": 1.5 }))[0];
        assert_eq!(audio(&d).iter().map(|a| a.0).collect::<Vec<_>>(), [1.0, 1.5]);
        d.film_edit(&[Op::Delete { clips: vec![half], ripple: false }, Op::Trim { clip: c, edge: Edge::End, to: 3.0, ripple: false }]).unwrap();
        // followed through all of that, cropped, zoomed, turned and moved in its box
        go(&mut d, serde_json::json!({ "op": "set", "clip": c, "set": { "crop": [0.05, 0.0, 0.2, 0.1], "zoom": 0.8, "inner_x": 0.05, "inner_y": -0.03, "w": 0.9, "flip_h": true, "sound": false } }));
        go(&mut d, serde_json::json!({ "op": "set_key", "clip": c, "prop": "inner_rotate", "at": 1, "value": 0, "ease": "Linear" }));
        go(&mut d, serde_json::json!({ "op": "set_key", "clip": c, "prop": "inner_rotate", "at": 3, "value": 20, "ease": "Linear" }));
        // the middle of the square (the only colourful thing) in a frame, in pixels
        let square = |d: &mut DawState, at: f64| {
            let i = d.video_still(at, 640, true).unwrap();
            let on = i.px.chunks_exact(4).enumerate().filter(|(_, p)| p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap() > 60).map(|(k, _)| [(k % 640) as f32, (k / 640) as f32]).collect::<Vec<_>>();
            let r = |k: usize| on.iter().fold((f32::MAX, f32::MIN), |a, p| (a.0.min(p[k]), a.1.max(p[k])));
            [(r(0).0 + r(0).1) / 2.0, (r(1).0 + r(1).1) / 2.0]
        };
        let m = square(&mut d, 1.0);
        let bx = |x: f32, y: f32| serde_json::json!({ "x": ((m[0] + x) / 640.0 - 0.5) / 0.9 + 0.5, "y": (m[1] + y) / 360.0 });
        go(&mut d, serde_json::json!({ "op": "add_mask", "clip": c, "mask": { "mode": "path", "points": [bx(-45.0, -45.0), bx(45.0, -45.0), bx(45.0, 45.0), bx(-45.0, 45.0)] } }));
        let on = go(&mut d, serde_json::json!({ "op": "add", "color": [0, 0, 0], "start": 0, "len": 4, "set": { "enabled": false, "x": m[0] / 640.0 - 0.5, "y": m[1] / 360.0 - 0.5 } }))[0];
        d.track_motion(c, 0, 1.0, false, crate::video::track::How::Turn, crate::video::track::Use::Follow(on)).unwrap();
        d.finish_tracking().unwrap();
        for at in [1.4, 1.75, 2.0, 2.9] {
            let k = d.project.video.film.clip(on).unwrap();
            let there = [(k.value(Prop::X, at) + 0.5) * 640.0, (k.value(Prop::Y, at) + 0.5) * 360.0];
            let is = square(&mut d, at);
            assert!((there[0] - is[0]).abs() < 5.0 && (there[1] - is[1]).abs() < 5.0, "at {at}: {there:?}, but it is at {is:?}");
        }
    }

    /// Effects that look at the whole clip: a shaky one held still, a thing cut out by a point
    /// and by a stroke, found again after a move; what is drawn in the picture shows.
    #[test]
    fn effects_that_look_at_the_clip() {
        let film = |name: &str, graph: &str| {
            let f = crate::video::TempFile::new(name, "mp4").unwrap();
            let ok = std::process::Command::new(crate::video::tool("ffmpeg")).args(["-v", "error", "-y", "-f", "lavfi", "-i", graph, "-t", "0.8", "-c:v", "mpeg4", "-q:v", "2"]).arg(&f.0).status().unwrap().success();
            assert!(ok);
            f
        };
        let shaky = film("karvus_shaky", "mandelbrot=s=480x320:r=25:maxiter=60:end_scale=2:start_scale=2.2,setpts=PTS,crop=320:180:80+12*sin(n*1.9):60+9*cos(n*2.7)");
        let disk = film("karvus_disk", "color=c=0x203060:s=320x180:r=25,geq=r='if(lt(hypot(X-(90+3*N),Y-90),30),220,30+10*mod(X/16,2))':g='if(lt(hypot(X-(90+3*N),Y-90),30),60,60)':b='if(lt(hypot(X-(90+3*N),Y-90),30),40,120+10*mod(Y/16,2))'");
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        (d.project.video.width, d.project.video.height, d.project.video.fps) = (320, 180, 25);
        let go = |d: &mut DawState, v: serde_json::Value| d.film_edit(&[serde_json::from_value(v).unwrap()]).unwrap()[0].clone();
        let lib = |id: &str| serde_json::json!({ "Lib": id });
        let c = go(&mut d, serde_json::json!({ "op": "add", "path": disk.0, "start": 0 }))[0];
        let red = |i: &Image, x: u32, y: u32| i.px[((y * i.w + x) * 4) as usize];
        // the point is on the disk on the fifth frame
        let m = go(&mut d, serde_json::json!({ "op": "add_fx", "clip": c, "kind": lib("ec.matte.objectmatte"), "params": { "Reference Frame": 5, "Object Point X": 105.0 / 320.0, "Object Point Y": 0.5 } }))[0];
        let disk_only = |d: &mut DawState, on: f64, what: &str| {
            for f in [0u32, 9, 18] {
                let i = d.video_still(on + f as f64 / 25.0 + 0.01, 320, true).unwrap();
                let x = 90 + 3 * f;
                assert!(red(&i, x, 90) > 150 && red(&i, x + 60, 90) < 12 && red(&i, 20, 20) < 12, "{what}, frame {f}: {} {} {}", red(&i, x, 90), red(&i, x + 60, 90), red(&i, 20, 20));
            }
        };
        disk_only(&mut d, 0.0, "object");
        let need = |d: &DawState| crate::video::study::needs(d.project.video.film.clip(c).unwrap(), &d.project.tempo(), &d.project)[0];
        let was = need(&d);
        go(&mut d, serde_json::json!({ "op": "move", "moves": [{ "clip": c, "start": 3 }] }));
        go(&mut d, serde_json::json!({ "op": "set", "clip": c, "set": { "opacity": 0.99 } }));
        assert_eq!(need(&d), was);
        disk_only(&mut d, 3.0, "moved");
        go(&mut d, serde_json::json!({ "op": "remove_fx", "clip": c, "fx": m }));
        let r = go(&mut d, serde_json::json!({ "op": "add_fx", "clip": c, "kind": lib("ec.matte.rotobrush") }))[0];
        go(&mut d, serde_json::json!({ "op": "set_marks", "clip": c, "fx": r, "marks": [
            { "kind": "keep", "at": 0.0, "size": 0.05, "points": [[75.0 / 320.0, 0.5], [105.0 / 320.0, 0.5]] },
            { "kind": "drop", "at": 0.0, "size": 0.05, "points": [[0.05, 0.1], [0.95, 0.1], [0.95, 0.9], [0.05, 0.9]] }] }));
        disk_only(&mut d, 3.0, "roto");
        // strokes, a pin and the grid
        go(&mut d, serde_json::json!({ "op": "remove_fx", "clip": c, "fx": r }));
        let p = go(&mut d, serde_json::json!({ "op": "add_fx", "clip": c, "kind": lib("ec.paint.paint") }))[0];
        go(&mut d, serde_json::json!({ "op": "set_marks", "clip": c, "fx": p, "marks": [{ "kind": "paint", "points": [[0.1, 0.9], [0.9, 0.9]], "size": 0.1, "color": [1, 1, 1], "at": 0.2, "write": 0.2 }] }));
        let at = |d: &mut DawState, s: f64, x: u32| red(&d.video_still(3.0 + s, 320, true).unwrap(), x, 162);
        assert!(at(&mut d, 0.1, 60) < 60 && at(&mut d, 0.3, 60) > 200 && at(&mut d, 0.3, 270) < 60 && at(&mut d, 0.5, 270) > 200);
        assert!(d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "set_marks", "clip": c, "fx": p, "marks": [{ "kind": "pin", "points": [[0.1, 0.9]] }] })).unwrap()]).is_err());
        for (id, marks, x) in [
            ("ec.distort.puppet", serde_json::json!([{ "kind": "pin", "points": [[0.02, 0.5]] }, { "kind": "pin", "points": [[90.0 / 320.0, 0.5]], "keys": [{ "at": 0, "points": [[150.0 / 320.0, 0.5]] }] }, { "kind": "pin", "points": [[0.98, 0.5]] }]), 150),
            ("ec.distort.meshwarp", serde_json::json!([{ "kind": "mesh", "points": vec![[0.2, 0.0]; 64] }]), 154),
        ] {
            let e = go(&mut d, serde_json::json!({ "op": "add_fx", "clip": c, "kind": lib(id) }))[0];
            go(&mut d, serde_json::json!({ "op": "set_marks", "clip": c, "fx": e, "marks": marks }));
            let i = d.video_still(3.01, 320, true).unwrap();
            assert!(red(&i, x, 90) > 150 && red(&i, 75, 90) < 80, "{id}: {} {}", red(&i, x, 90), red(&i, 75, 90));
            go(&mut d, serde_json::json!({ "op": "remove_fx", "clip": c, "fx": e }));
        }
        // how much changes from one frame to the next, with and without the stabilizer
        let s = go(&mut d, serde_json::json!({ "op": "add", "path": shaky.0, "start": 6 }))[0];
        let shake = |d: &mut DawState| {
            let f: Vec<Image> = (3..9).map(|f| d.video_still(6.01 + f as f64 / 25.0, 320, true).unwrap()).collect();
            f.windows(2).map(|w| (40..140u32).flat_map(|y| (80..240u32).map(move |x| (x, y))).map(|(x, y)| (red(&w[0], x, y) as f64 - red(&w[1], x, y) as f64).abs()).sum::<f64>()).sum::<f64>()
        };
        let before = shake(&mut d);
        go(&mut d, serde_json::json!({ "op": "add_fx", "clip": s, "kind": lib("ec.distort.warpstabilizer") }));
        let after = shake(&mut d);
        assert!(after < before * 0.6, "{before} -> {after}");
        let _ = std::fs::remove_dir_all(crate::video::study::dir());
    }

    /// A camera flown past a street of posts is found again: a thing put on one of them in the
    /// scene that comes out stays on it.
    #[test]
    fn camera_of_a_shot() {
        if !crate::video::space::draw::works() {
            return;
        }
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        (d.project.video.width, d.project.video.height, d.project.video.fps) = (640, 360, 25);
        // the shot: made here, saved as a video
        let mut s = 7u32;
        let mut r = |lo: f64, hi: f64| {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            lo + (hi - lo) * ((s >> 16) & 0x7fff) as f64 / 32767.0
        };
        let cube = |x: f64, y: f64, z: f64, size: f64, c: [u8; 3]| serde_json::json!({ "what": "cube", "color": c, "move": { "at": { "x": x, "y": y, "z": z, "size": size, "yaw": x * 40.0 } } });
        let mut nodes: Vec<serde_json::Value> = vec![cube(0.0, 0.0, 0.0, 0.5, [255, 0, 0])];
        for _ in 0..70 {
            let (x, z) = (r(-6.0, 6.0), r(-7.0, 3.0));
            // (none in front of the red one)
            if z < -1.0 || x.abs() > 2.5 {
                nodes.push(cube(x, r(-1.5, 2.5), z, r(0.2, 0.7), [r(60.0, 120.0) as u8, r(100.0, 255.0) as u8, r(100.0, 255.0) as u8]));
            }
        }
        nodes.iter_mut().enumerate().for_each(|(i, n)| n["id"] = (i + 1).into());
        let shot = serde_json::json!({ "world": { "sky": true, "stars": 0.0, "floor": false, "fog": 0.0, "ambient": 0.5 }, "nodes": nodes, "shots": [{ "at": 0, "move": { "at": { "x": -0.8, "y": 0.4, "z": 0.5, "dist": 8, "yaw": -14, "pitch": 6, "fov": 50 }, "per_beat": { "yaw": 14, "x": 0.9, "pitch": 3, "dist": -0.8 } } }] });
        let made = d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add", "space": shot, "start": 0, "len": 2 })).unwrap()]).unwrap()[0][0];
        let file = crate::video::TempFile::new("karvus_shot", "mp4").unwrap();
        let snap = crate::video::snap::VideoSnap::build(&d.project);
        let codec = ["-c:v", "mpeg4", "-q:v", "1", "-an"].map(String::from);
        crate::video::export::render_to_file(&snap, &AudioBuf::new(2, 4800, 48_000), &file.0, &d.video_cache, &AtomicBool::new(false), 0.0, 2.0, &codec, &|_, _| {}).unwrap();
        d.film_edit(&[Op::Delete { clips: vec![made], ripple: false }]).unwrap();
        let c = d.film_edit(&[add(&file.0, 0.0)]).unwrap()[0][0];
        d.match_camera(c).unwrap();
        d.finish_tracking().unwrap();
        let id = d.film_ui.sel[0];
        // where the red cube is seen, and where a place of the new scene is
        let red = |d: &mut DawState, at: f64| {
            let i = d.video_still(at, 640, true).unwrap();
            let on: Vec<[f32; 2]> = i.px.chunks_exact(4).enumerate().filter(|(_, p)| p[0] as i32 > 2 * p[1].max(p[2]) as i32 + 30).map(|(k, _)| [(k % 640) as f32, (k / 640) as f32]).collect();
            let n = on.len().max(1) as f32;
            [on.iter().map(|p| p[0]).sum::<f32>() / n, on.iter().map(|p| p[1]).sum::<f32>() / n]
        };
        d.film_edit(&[Op::Set { clip: id, set: crate::video::film::Patch { enabled: Some(false), ..Default::default() } }]).unwrap();
        let times = [0.1, 0.7, 1.3, 1.9];
        let seen = times.map(|t| red(&mut d, t));
        let space = d.project.video.film.clip(id).unwrap().space().unwrap().clone();
        let none = Default::default();
        let views = times.map(|t| crate::video::space::view(&space, &crate::video::space::Now { t, beat: t, spb: 1.0, onsets: &none }));
        // the place both the first and the last picture see there
        let (a, b) = (views[0].ray([seen[0][0] / 640.0, seen[0][1] / 360.0], 16.0 / 9.0), views[3].ray([seen[3][0] / 640.0, seen[3][1] / 360.0], 16.0 / 9.0));
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let w = [0, 1, 2].map(|k| views[0].eye[k] - views[3].eye[k]);
        let (aa, ab, bb, aw, bw) = (dot(a, a), dot(a, b), dot(b, b), dot(a, w), dot(b, w));
        let along = (ab * bw - bb * aw) / (aa * bb - ab * ab);
        let p = [0, 1, 2].map(|k| views[0].eye[k] + a[k] * along);
        for (v, s) in views.iter().zip(&seen) {
            let q = v.project(p, 16.0 / 9.0).unwrap().0;
            let off = (q[0] * 640.0 - s[0]).hypot(q[1] * 360.0 - s[1]);
            assert!(off < 6.0, "{off} pixels off: {q:?} {s:?}");
        }
    }

    /// A mouth is followed by finding the face it is in.
    #[test]
    fn faces_are_followed() {
        use effectcraft_track::face::{landmark, render_synthetic, synth_landmarks, FaceParams};
        let file = crate::video::TempFile::new("karvus_face", "mp4").unwrap();
        let face = |f: i32| FaceParams { center: [260.0 + 3.0 * f as f64, 170.0 + 1.5 * f as f64], height: 80.0 + 0.6 * f as f64, roll: 0.5 * f as f64, mouth_open: 0.3, ..Default::default() };
        let mut ff = std::process::Command::new(crate::video::tool("ffmpeg")).args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "640x360", "-r", "25", "-i", "-", "-c:v", "mpeg4", "-q:v", "2"]).arg(&file.0).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let mut to = ff.stdin.take().unwrap();
        for f in 0..25 {
            let i = render_synthetic(640, 360, &face(f), 3);
            let px: Vec<u8> = i.data.iter().flat_map(|p| [p[0], p[1], p[2]].map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8)).collect();
            std::io::Write::write_all(&mut to, &px).unwrap();
        }
        drop(to);
        assert!(ff.wait().unwrap().success());
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        (d.project.video.width, d.project.video.height) = (640, 360);
        let go = |d: &mut DawState, v: serde_json::Value| d.film_edit(&[serde_json::from_value(v).unwrap()]).unwrap()[0].clone();
        let c = go(&mut d, serde_json::json!({ "op": "add", "path": file.0, "start": 0 }))[0];
        let mouth = |f: i32| {
            let l = synth_landmarks(&face(f));
            let at: Vec<[f64; 2]> = ["mouthLeft", "mouthRight", "mouthTop", "mouthBottom"].iter().map(|n| l[landmark(n).unwrap()]).collect();
            [at.iter().map(|p| p[0]).sum::<f64>() / 4.0, at.iter().map(|p| p[1]).sum::<f64>() / 4.0]
        };
        let pt = |x: f64, y: f64| serde_json::json!({ "x": x / 640.0, "y": y / 360.0 });
        go(&mut d, serde_json::json!({ "op": "add_mask", "clip": c, "mask": { "mode": "path", "points": [pt(195.0, 85.0), pt(325.0, 85.0), pt(325.0, 255.0), pt(195.0, 255.0)] } }));
        let m = mouth(0);
        let on = go(&mut d, serde_json::json!({ "op": "add", "color": [255, 0, 0], "start": 0, "len": 1, "set": { "scale": 0.1, "x": m[0] / 640.0 - 0.5, "y": m[1] / 360.0 - 0.5 } }))[0];
        d.track_motion(c, 0, 0.0, false, crate::video::track::How::Mouth, crate::video::track::Use::Follow(on)).unwrap();
        d.finish_tracking().unwrap();
        for f in [8, 16, 23] {
            let k = d.project.video.film.clip(on).unwrap();
            let at = f as f64 / 25.0;
            let is = [(k.value(Prop::X, at) as f64 + 0.5) * 640.0, (k.value(Prop::Y, at) as f64 + 0.5) * 360.0];
            let to = mouth(f);
            assert!((is[0] - to[0]).hypot(is[1] - to[1]) < 5.0, "frame {f}: {is:?}, but the mouth is at {to:?}");
        }
    }

    /// A formula looks at another clip: it follows that one's keyframes and formulas, never
    /// round in a circle, and does nothing once that one is gone.
    #[test]
    fn clips_look_at_clips() {
        let mut d = DawState::new();
        let go = |d: &mut DawState, v: serde_json::Value| d.film_edit(&[serde_json::from_value(v).unwrap()]).map(|r| r[0].first().copied().unwrap_or(0));
        let mut ids = Vec::new();
        for n in ["Leader", "Middle", "Last"] {
            ids.push(go(&mut d, serde_json::json!({ "op": "add", "color": [255, 0, 0], "start": 0, "len": 4, "set": { "name": n } })).unwrap());
        }
        for (at, v) in [(0.0, 0.0), (4.0, 0.4)] {
            go(&mut d, serde_json::json!({ "op": "set_key", "clip": ids[0], "prop": "x", "at": at, "value": v, "ease": "Linear" })).unwrap();
        }
        let set = |d: &mut DawState, c: u64, f: &str| go(d, serde_json::json!({ "op": "set_formula", "clip": c, "prop": "x", "formula": f }));
        set(&mut d, ids[1], "clip(\"Leader\", x) + 0.1").unwrap();
        set(&mut d, ids[2], "clip('middle', x) * 2").unwrap();
        let x = |d: &DawState, id: u64, beat: f64| {
            let s = crate::video::snap::VideoSnap::build(&d.project);
            let i = s.film.as_ref().unwrap().items.iter().find(|i| i.clip == id).unwrap().clone();
            i.motion.at(Prop::X, s.tempo.secs(beat), beat)
        };
        assert!((x(&d, ids[1], 2.0) - 0.3).abs() < 1e-5 && (x(&d, ids[2], 2.0) - 0.6).abs() < 1e-5);
        for (c, f) in [(ids[0], "clip(\"Last\", y)"), (ids[1], "clip(\"Middle\", y)"), (ids[1], "clip(\"Nobody\", x)"), (ids[1], "clip(\"Leader\", time)"), (ids[1], "clip(\"Leader\")")] {
            assert!(set(&mut d, c, f).is_err(), "{f}");
        }
        // a new name is followed
        go(&mut d, serde_json::json!({ "op": "set", "clip": ids[0], "set": { "name": "Boss" } })).unwrap();
        assert_eq!(d.project.video.film.clip(ids[1]).unwrap().formulas[&Prop::X].show(&d.project.names()), "clip(\"Boss\", x) + 0.1");
        // too much work: each looks at the one before many times
        let mut last = ids[2];
        let f = |n: &str| (0..20).map(|_| format!("clip(\"{n}\", x)")).collect::<Vec<_>>().join("+");
        let mut name = "Last".to_string();
        for i in 0..8 {
            let n = format!("C{i}");
            last = go(&mut d, serde_json::json!({ "op": "add", "color": [0, 0, 0], "start": 0, "len": 4, "set": { "name": n } })).unwrap();
            set(&mut d, last, &f(&name)).unwrap();
            name = n;
        }
        assert_eq!(x(&d, last, 2.0), 0.0);
        go(&mut d, serde_json::json!({ "op": "delete", "clips": [ids[0]] })).unwrap();
        assert_eq!(x(&d, ids[1], 2.0), 0.0);
    }
}
