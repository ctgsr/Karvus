//! Audikus in the song: what a clip gives it, and where its result goes.

use super::midi_import::{self, MidiFile, Part};
use super::project::{AudioClip, Clip, ClipData, InstKind, Note, Project, TrackKind, VideoAt};
use super::DawState;
use crate::audikus::settings::Band;
use crate::audikus::{to_notes, Rendered, Sound, TNote, Target};
use crate::audio::AudioBuf;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a clip played when it was taken: it is only muted if it still does.
#[derive(Clone)]
enum Was {
    Sound(Arc<AudioBuf>, usize),
    Notes(Vec<Note>),
}

/// Where a target comes from.
#[derive(Clone)]
pub struct Source {
    pub name: String,
    /// Where it starts in the song.
    pub beat: f64,
    clip: Option<(u64, Was)>,
    /// A file with a picture of its own.
    video: Option<PathBuf>,
}

impl Source {
    pub fn clip(&self) -> Option<u64> {
        self.clip.as_ref().map(|c| c.0)
    }
}

/// A sound or notes on their way to Audikus. `target` and `sound` take a moment: not on the
/// UI thread.
pub enum Raw {
    Audio(Arc<AudioBuf>, usize, usize),
    Notes(Vec<TNote>, f64, f64),
    /// With the sample rate for its notes.
    File(PathBuf, f64),
}

impl Raw {
    fn read(self) -> Result<Raw, String> {
        let Raw::File(p, sr) = self else { return Ok(self) };
        if midi_import::is_midi(&p) {
            let f = midi_import::read(&p).map_err(|e| format!("{e:#}"))?;
            let (notes, secs) = seconds_of(&f);
            return Ok(Raw::Notes(notes, secs, sr));
        }
        let (b, _) = crate::audio::load_file(&p).map_err(|e| format!("{e:#}"))?;
        let n = b.len();
        Ok(Raw::Audio(Arc::new(b), 0, n))
    }

    pub fn target(self) -> Result<Target, String> {
        match self.read()? {
            Raw::Notes(n, secs, sr) => Target::notes(n, secs, sr),
            Raw::Audio(b, from, to) => Target::sound(&b.slice(from, to)),
            Raw::File(..) => Err("not a sound".into()),
        }
    }

    pub fn sound(self, name: &str) -> Result<Sound, String> {
        match self.read()? {
            Raw::Audio(b, from, to) => Sound::new(name, &b.slice(from, to)),
            _ => Err("Notes have no sound to build with: use them as the target.".into()),
        }
    }
}

/// The notes of a MIDI file in seconds, and how long it is.
fn seconds_of(f: &MidiFile) -> (Vec<TNote>, f64) {
    let secs = |beat: f64| {
        let (mut t, mut at, mut bpm) = (0.0, 0.0, 120.0);
        for &(b, v) in f.tempos.iter().take_while(|x| x.0 < beat) {
            t += (b - at) * 60.0 / bpm;
            (at, bpm) = (b, v.max(1.0));
        }
        t + (beat - at) * 60.0 / bpm
    };
    let all = f.parts.iter().flat_map(|p| p.notes.iter().map(move |n| (p.channel == 9, n)));
    let notes: Vec<TNote> = all.map(|(drum, n)| TNote { t0: secs(n.start), t1: secs(n.start + n.len), key: n.pitch(), vel: n.vel as f64, drum }).collect();
    let end = notes.iter().map(|n| n.t1).fold(0.0, f64::max) + 0.5;
    (notes, end)
}

fn heard(c: &Clip) -> Vec<Note> {
    c.played_notes().into_iter().filter(|n| !n.slide && !n.mute).collect()
}

/// The part of a sound an audio clip plays.
fn part_of(p: &Project, c: &Clip, a: &AudioClip) -> (usize, usize) {
    let secs = p.tempo().dur(c.start, c.end());
    (a.offset.min(a.buf.len()), (a.offset + (secs * a.buf.sample_rate as f64).ceil() as usize).min(a.buf.len()))
}

/// Everything in the song that has a sound: clips, then the samples of samplers.
pub fn sounds(p: &Project) -> Vec<(String, Arc<AudioBuf>, usize, usize)> {
    let mut out: Vec<(String, Arc<AudioBuf>, usize, usize)> = Vec::new();
    let mut add = |name: &str, b: &Arc<AudioBuf>, from: usize, to: usize| {
        if to > from && !out.iter().any(|o| Arc::ptr_eq(&o.1, b) && (o.2, o.3) == (from, to)) {
            out.push((name.into(), b.clone(), from, to));
        }
    };
    for t in &p.tracks {
        for c in t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip)) {
            if let ClipData::Audio(a) = &c.data {
                let (from, to) = part_of(p, c, a);
                add(&c.name, &a.buf, from, to);
            }
        }
    }
    for s in p.tracks.iter().flat_map(|t| &t.instruments) {
        if let InstKind::Sampler(s) = &s.kind {
            for u in (0..).map_while(|i| s.unit(i)) {
                if let Some(b) = &u.sample {
                    add(&u.sample_name, b, 0, b.len());
                }
            }
        }
    }
    out
}

impl DawState {
    /// A clip as a target.
    pub fn audikus_clip(&self, id: u64) -> Result<(Source, Raw), String> {
        let (_, c) = self.project.clip(id).ok_or_else(|| format!("There is no clip {id}."))?;
        let tempo = self.project.tempo();
        // (one of the session has no place in the song)
        let placed = self.project.tracks.iter().any(|t| t.clips.iter().any(|c| c.id == id));
        let beat = if placed { c.start } else { self.position_beats() };
        let (was, raw) = match &c.data {
            ClipData::Audio(a) => {
                let (from, to) = part_of(&self.project, c, a);
                (Was::Sound(a.buf.clone(), a.offset), Raw::Audio(a.buf.clone(), from, to))
            }
            ClipData::Midi(_) => {
                let notes = heard(c);
                let at = |b: f64| tempo.dur(c.start, c.start + b);
                let list = notes.iter().map(|n| TNote { t0: at(n.start), t1: at((n.start + n.len).min(c.len)), key: n.pitch(), vel: n.vel as f64, drum: false }).collect();
                (Was::Notes(notes), Raw::Notes(list, at(c.len), self.sr()))
            }
        };
        Ok((Source { name: c.name.clone(), beat, clip: Some((id, was)), video: None }, raw))
    }

    /// A file as a target: its result goes to the playhead.
    pub fn audikus_file(&self, p: &Path) -> (Source, Raw) {
        let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let video = crate::video::is_video(p).then(|| p.to_path_buf());
        (Source { name, beat: self.position_beats().max(0.0), clip: None, video }, Raw::File(p.to_path_buf(), self.sr()))
    }

    /// The tempo a target starts at and the beat it starts on, for a grid that follows the song.
    pub fn audikus_song(&self, s: &Source) -> (f64, f64) {
        let beat = self.audikus_source(s).map_or(s.beat, |(_, c)| c.start);
        (self.project.tempo().bpm(beat), beat)
    }

    /// The clip of a target, if it is still what it was.
    fn audikus_source(&self, s: &Source) -> Option<(u64, Clip)> {
        let (id, was) = s.clip.as_ref()?;
        let t = self.project.tracks.iter().find(|t| t.clips.iter().any(|c| c.id == *id))?;
        let c = t.clips.iter().find(|c| c.id == *id)?;
        let same = match (was, &c.data) {
            (Was::Sound(b, o), ClipData::Audio(a)) => Arc::ptr_eq(b, &a.buf) && *o == a.offset,
            (Was::Notes(n), ClipData::Midi(_)) => *n == heard(c),
            _ => false,
        };
        same.then(|| (t.id, c.clone()))
    }

    /// Put a result on a new track under its target, where that is now. `mute` mutes the part of
    /// the target it was made of, and its picture goes with the result then; `level` makes it as
    /// loud as the target was. Returns the track and what there is to say about it.
    pub fn place_audikus(&mut self, src: &Source, r: &Rendered, wave: &str, level: bool, mute: bool) -> (u64, String) {
        self.push_undo();
        const NEAR: f64 = 1e-3;
        let tempo = self.project.tempo();
        let found = self.audikus_source(src);
        let at = found.as_ref().map_or(src.beat, |f| f.1.start);
        let beat = |s: usize| tempo.add_secs(at, s as f64 / r.sr);
        let (mut from, mut to) = (beat(r.range.0), beat(r.range.1));
        // the clip may have been cut shorter, or in two by a result placed before
        let mut found = found.filter(|f| to <= f.1.end() + NEAR);
        if let Some((tid, c)) = &mut found {
            if r.range == (0, r.target.len()) {
                (from, to) = (c.start, c.end());
            }
            // the part of the clip that is replaced
            let (tid, whole) = (*tid, c.clone());
            if whole.end() - to > NEAR {
                if mute {
                    self.split_one(tid, &whole, to);
                }
                *c = cut(c, &tempo, c.start, to);
            }
            if from - whole.start > NEAR {
                if mute {
                    let left = self.project.track(tid).and_then(|t| t.clips.iter().find(|x| x.id == whole.id)).cloned();
                    let id = left.map(|l| self.split_one(tid, &l, from));
                    *c = cut(c, &tempo, from, to);
                    c.id = id.unwrap_or(c.id);
                } else {
                    *c = cut(c, &tempo, from, to);
                }
            }
            if mute {
                if let Some((t, i)) = self.project.find_clip_mut(c.id) {
                    t.clips[i].muted = true;
                }
            }
        }
        let name = format!("{} – {wave}", src.name);
        let gain = if level && r.target.notes.is_none() { r.level.min(4.0) } else { 1.0 };
        let mut new = AudioClip { buf: r.mix.clone(), offset: 0, gain, path: None, video: None, video_at: VideoAt::default(), moves: Default::default(), shift: Default::default(), fade_in: Default::default(), fade_out: Default::default() };
        let (mut clip, mut picture_stays) = (Clip::default(), false);
        match &found {
            Some((_, c)) => {
                if let ClipData::Audio(a) = &c.data {
                    clip = self.fresh_clip(c);
                    (new.gain, new.fade_in, new.fade_out, new.moves) = (gain * a.gain, a.fade_in, a.fade_out, a.moves.clone());
                    if mute {
                        let secs = a.offset as f64 / a.buf.sample_rate.max(1) as f64;
                        (new.video, new.video_at) = (a.video.clone(), VideoAt { secs: a.video_at.time(secs), ..a.video_at });
                    }
                } else {
                    picture_stays = mute;
                }
            }
            None => (new.video, new.video_at.secs) = (src.video.clone(), r.range.0 as f64 / r.sr),
        }
        (clip.id, clip.name, clip.start, clip.len, clip.muted, clip.data) = (self.project.new_id(), name.clone(), from, to - from, false, ClipData::Audio(new));
        let id = self.project.add_track(TrackKind::Audio, &name);
        let like = found.as_ref().and_then(|f| self.project.track(f.0)).map(|t| (t.id, t.parent, t.volume, t.pan));
        if let Some(t) = self.project.track_mut(id) {
            if let Some((_, parent, volume, pan)) = like {
                (t.parent, t.volume, t.pan) = (parent, volume, pan);
            }
            t.clips.push(clip);
        }
        if let Some((above, ..)) = like {
            self.move_track(id, above, true);
        }
        self.fit_slots();
        self.selected_track = Some(id);
        self.snap_dirty = true;
        self.invalidate_video();
        let mut say = format!("Placed \"{name}\" on a new track");
        if src.clip.is_some() && found.is_none() {
            say += "; the original has changed since, so it wasn't muted";
        } else if picture_stays {
            say += "; the notes are muted, and so is the picture they showed";
        } else if mute && found.is_some() {
            say += " and muted the original";
        }
        (id, say)
    }

    /// The loudest partials of a result as notes, on a new track. Returns the track and how many.
    pub fn audikus_notes(&mut self, src: &Source, r: &Rendered, voices: usize, band: Option<Band>) -> Option<(u64, usize)> {
        let at = self.audikus_source(src).map_or(src.beat, |f| f.1.start);
        let tempo = self.project.tempo();
        let start = tempo.add_secs(at, r.range.0 as f64 / r.sr);
        let beats = |s: f64| tempo.add_secs(start, s) - start;
        let notes: Vec<Note> = to_notes(&r.an, voices, band)
            .into_iter()
            .map(|n| Note { start: beats(n.t0), len: beats(n.t1) - beats(n.t0), key: n.key as u8, vel: n.vel as u8, ..Default::default() })
            .collect();
        let count = notes.len();
        if count == 0 {
            return None;
        }
        let f = MidiFile { parts: vec![Part { name: format!("{} – notes", src.name), notes, ..Default::default() }], ..Default::default() };
        midi_import::import_tracks(self, &f, &src.name, start).first().map(|t| (*t, count))
    }
}

/// What a clip plays between two beats, as a clip of its own (as `split_one` cuts it).
fn cut(c: &Clip, tempo: &super::tempo::Tempo, from: f64, to: f64) -> Clip {
    let mut n = c.clone();
    (n.start, n.len) = (from, to - from);
    if let ClipData::Audio(a) = &mut n.data {
        let (skip, all) = (tempo.dur(c.start, from), tempo.dur(c.start, c.end()));
        if to < c.end() {
            a.fade_out = Default::default();
            if a.moves.active() {
                a.moves = a.moves.split(all, tempo.dur(c.start, to)).0;
            }
        }
        if from > c.start {
            a.fade_in = Default::default();
            if a.moves.active() {
                a.moves = a.moves.split(tempo.dur(c.start, to), skip).1;
            }
        }
        a.offset += a.samples(skip).round() as usize;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audikus::{render, Request, Shape, Wave};

    const SR: usize = 48_000;

    fn made(raw: Raw, range: Option<(usize, usize)>) -> Rendered {
        let t = Arc::new(raw.target().unwrap());
        let r = Request { range: range.unwrap_or((0, t.len())), target: t, wave: Wave::Shape(Shape::Saw), zones: vec![], setup: Default::default(), band: None, song: None };
        render(&r, &Default::default(), &Default::default()).unwrap().unwrap()
    }

    /// A tone on a trimmed clip with a picture, at beat 4 for 4 beats (2 s), between two tracks.
    fn song() -> (DawState, [u64; 3], u64) {
        let mut d = DawState::new();
        d.project.tracks.clear();
        d.project.bpm = 120.0;
        let ids = [d.add_track(TrackKind::Group), d.add_track(TrackKind::Audio), d.add_track(TrackKind::Audio)];
        let x: Vec<f32> = (0..SR * 4).map(|i| (i as f32 * 0.05).sin() * 0.2).collect();
        let buf = Arc::new(AudioBuf::from_channels(vec![x], SR as u32));
        let c = d.project.new_id();
        let t = d.project.track_mut(ids[1]).unwrap();
        (t.parent, t.volume) = (Some(ids[0]), 0.7);
        let data = AudioClip { buf, offset: SR, gain: 0.8, path: None, video: Some("v.mp4".into()), moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() };
        t.clips.push(Clip { id: c, name: "Song".into(), start: 4.0, len: 4.0, data: ClipData::Audio(data), ..Default::default() });
        (d, ids, c)
    }

    fn audio(c: &Clip) -> &AudioClip {
        let ClipData::Audio(a) = &c.data else { panic!("no audio") };
        a
    }

    #[test]
    fn a_result_takes_the_place_of_its_clip() {
        let (mut d, [g, t, last], c) = song();
        let (src, raw) = d.audikus_clip(c).unwrap();
        let r = made(raw, None);
        assert_eq!(r.target.len(), SR * 2, "4 beats are 2 s");
        let (id, _) = d.place_audikus(&src, &r, "Saw", true, true);
        assert_eq!(d.project.tracks.iter().map(|t| t.id).collect::<Vec<_>>(), [g, t, id, last]);
        let tr = d.project.track(id).unwrap();
        let k = &tr.clips[0];
        let a = audio(k);
        assert_eq!((tr.parent, tr.volume, k.start, k.len, k.name.as_str()), (Some(g), 0.7, 4.0, 4.0, "Song – Saw"));
        assert!((a.gain - 0.8 * r.level).abs() < 1e-6 && (a.buf.rms() * a.gain / 0.8 - r.orig.rms()).abs() < 1e-3, "as loud as it was");
        assert_eq!((a.video.is_some(), a.video_at.secs), (true, 1.0), "the picture goes on from the same place");
        assert!(d.project.clip(c).unwrap().1.muted);
        d.checkpoint();
        d.undo();
        assert_eq!(d.project.tracks.len(), 3);
        assert!(!d.project.clip(c).unwrap().1.muted, "one undo step");
        // next to the original, which stays as it is
        let (id, _) = d.place_audikus(&src, &r, "Saw", false, false);
        assert!(!d.project.clip(c).unwrap().1.muted && audio(&d.project.track(id).unwrap().clips[0]).video.is_none());
    }

    /// Only a part was rebuilt: the clip plays on around it.
    #[test]
    fn a_part_leaves_the_rest() {
        let (mut d, [_, t, _], c) = song();
        let (src, raw) = d.audikus_clip(c).unwrap();
        // half a second from the first half second on: beats 5 to 6
        let r = made(raw, Some((SR / 2, SR)));
        let (id, _) = d.place_audikus(&src, &r, "Saw", true, true);
        let mut parts: Vec<_> = d.project.track(t).unwrap().clips.iter().map(|c| (c.start, c.len, c.muted, audio(c).offset)).collect();
        parts.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(parts, [(4.0, 1.0, false, SR), (5.0, 1.0, true, SR * 3 / 2), (6.0, 2.0, false, SR * 2)]);
        let k = &d.project.track(id).unwrap().clips[0];
        assert!((k.start - 5.0).abs() < 1e-9 && (k.len - 1.0).abs() < 1e-9 && (audio(k).video_at.secs - 1.5).abs() < 1e-9);
        // once more, now that the clip is in pieces: at its place, nothing else touched
        let (id, say) = d.place_audikus(&src, &r, "Saw", true, true);
        assert!((d.project.track(id).unwrap().clips[0].start - 5.0).abs() < 1e-9 && say.contains("changed"), "{say}");
        assert_eq!(d.project.track(t).unwrap().clips.len(), 3);
    }

    /// The clip moved while the result was made, or is gone.
    #[test]
    fn a_clip_that_moved_or_went() {
        let (mut d, [_, t, _], c) = song();
        let (src, raw) = d.audikus_clip(c).unwrap();
        let r = made(raw, None);
        d.project.track_mut(t).unwrap().clips[0].start = 9.0;
        let (id, _) = d.place_audikus(&src, &r, "Saw", true, true);
        assert_eq!(d.project.track(id).unwrap().clips[0].start, 9.0);
        d.project.track_mut(t).unwrap().clips.clear();
        let (id, say) = d.place_audikus(&src, &r, "Saw", true, true);
        assert!(d.project.track(id).unwrap().clips[0].start == 4.0 && say.contains("changed"), "{say}");
        assert!(d.audikus_clip(c).is_err());
    }

    /// Notes in, sound out, and notes out of that again.
    #[test]
    fn notes_there_and_back() {
        let mut d = DawState::new();
        d.project.tracks.clear();
        d.project.bpm = 120.0;
        let t = d.add_track(TrackKind::Instrument);
        let c = d.project.new_id();
        let n = |start, key| Note { start, len: 1.0, key, vel: 100, ..Default::default() };
        let notes = vec![n(0.0, 60), n(2.0, 67), Note { mute: true, ..n(1.0, 80) }, Note { slide: true, ..n(1.0, 81) }];
        d.project.track_mut(t).unwrap().clips.push(Clip { id: c, name: "Tune".into(), start: 8.0, len: 4.0, data: ClipData::Midi(notes), ..Default::default() });
        let (src, raw) = d.audikus_clip(c).unwrap();
        let r = made(raw, None);
        let list = r.target.notes.clone().unwrap();
        assert_eq!(list.iter().map(|n| (n.t0, n.t1, n.key)).collect::<Vec<_>>(), [(0.0, 0.5, 60.0), (1.0, 1.5, 67.0)]);
        let (id, say) = d.place_audikus(&src, &r, "Saw", true, true);
        assert!(d.project.clip(c).unwrap().1.muted && say.contains("picture"), "{say}");
        assert_eq!(audio(&d.project.track(id).unwrap().clips[0]).gain, 1.0);
        let (id, count) = d.audikus_notes(&src, &r, 4, None).unwrap();
        let k = &d.project.track(id).unwrap().clips[0];
        let got: Vec<_> = k.played_notes().iter().map(|n| (n.key, n.start.round())).collect();
        assert_eq!((count, k.start, got), (2, 8.0, vec![(60, 0.0), (67, 2.0)]));
        // a MIDI file: through its own tempo changes
        let f = MidiFile { tempos: vec![(0.0, 60.0), (2.0, 120.0)], parts: vec![Part { channel: 9, notes: vec![n(1.0, 40), n(4.0, 41)], ..Default::default() }], ..Default::default() };
        let (l, end) = seconds_of(&f);
        assert_eq!((l[0].t0, l[1].t0, l[1].t1, l[0].drum, end), (1.0, 3.0, 3.5, true, 4.0));
    }
}
