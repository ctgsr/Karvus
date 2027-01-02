//! The project's samples: sounds with a category (Kick, Pitch, Quote…), kept in the project bin.
//! Everything that plays a sample stays with it: `change_sample` changes the sound of all its clips
//! and samplers at once. What plays a sample is found by the sound itself (`same_sound`), so copies,
//! splits, saved songs and undo need nothing extra; a clip that got a sound of its own is no
//! longer one of them.

use super::project::{AudioClip, Clip, ClipData, Project, TrackKind, VideoAt};
use super::tempo::Tempo;
use super::{DawState, VideoTarget};
use crate::audio::AudioBuf;
use crate::video::timemap::{Seg, TimeMap};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The categories there always are.
pub const LABELS: [&str; 6] = ["Kick", "Snare", "Hi-hat", "Crash", "Pitch", "Quote"];
/// Quieter than this (-50 dB) is silence around a sample.
pub const SILENCE: f32 = 0.00316;
/// The most samples of a song from someone else.
pub const MOST: usize = 5000;
/// Clips this close to a sample's length (seconds) play all of it.
const CLOSE: f64 = 0.01;

/// Where a sample was cut out of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub path: PathBuf,
    /// Seconds.
    pub start: f64,
    pub len: f64,
    /// Which sound track and speakers of it.
    #[serde(default, skip_serializing_if = "crate::video::hear::Hear::is_plain")]
    pub hear: crate::video::hear::Hear,
}

#[derive(Clone)]
pub struct Sample {
    pub id: u64,
    pub name: String,
    /// "" is shown as Other.
    pub label: String,
    /// At the engine's sample rate, as clips have it.
    pub buf: Arc<AudioBuf>,
    /// Its picture, from the sample's start.
    pub video: Option<PathBuf>,
    /// The note it has (key, cents).
    pub root: Option<(u8, f32)>,
    pub from: Option<Source>,
}

/// A sample on its way from the bin to a track.
pub struct SampleDrag(pub u64);

/// What a new sample is made of.
pub struct NewSample {
    pub label: String,
    /// "": the category and a number.
    pub name: String,
    pub buf: Arc<AudioBuf>,
    pub root: Option<(u8, f32)>,
    pub from: Option<Source>,
}

/// The same sound: the same memory, or (loaded twice) the same content. (What is still on its way
/// in a multiplayer session is a single silent sample: those are only the same as themselves.)
pub fn same_sound(a: &Arc<AudioBuf>, b: &Arc<AudioBuf>) -> bool {
    Arc::ptr_eq(a, b) || (a.len() > 1 && a.len() == b.len() && a.sample_rate == b.sample_rate && a.channels == b.channels)
}

/// The part of a sound (in samples) that isn't silence, with a little room around it.
pub fn sounding(b: &AudioBuf) -> Option<(usize, usize)> {
    let loud = |x: &f32| x.abs() > SILENCE;
    let a = b.channels.iter().filter_map(|c| c.iter().position(loud)).min()?;
    let e = b.channels.iter().filter_map(|c| c.iter().rposition(loud)).max()? + 1;
    let sr = b.sample_rate as usize;
    Some((a.saturating_sub(sr / 500), (e + sr / 50).min(b.len())))
}

/// Is there nothing to hear in a file? (A video without a sound track counts.)
pub fn is_silent(path: &Path) -> anyhow::Result<bool> {
    use crate::video::media;
    use std::io::Read;
    use std::process::{Command, Stdio};
    if !media::probe(path)?.has_audio {
        return Ok(true);
    }
    let mut child = Command::new(crate::video::tool("ffmpeg"))
        .args(["-v", "error", "-nostdin"])
        .args(media::LOCAL_ONLY)
        .arg("-i")
        .arg(media::local_input(path)?)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut out = std::io::BufReader::with_capacity(1 << 16, child.stdout.take().ok_or_else(|| anyhow::anyhow!("no output"))?);
    let (mut silent, mut any, mut x) = (true, false, [0u8; 4]);
    while silent && out.read_exact(&mut x).is_ok() {
        any = true;
        silent = f32::from_le_bytes(x).abs() < 0.001;
    }
    // (one sound is enough: no need to hear the rest of a film)
    let _ = child.kill();
    let _ = child.wait();
    anyhow::ensure!(any, "it can't be read");
    Ok(silent)
}

/// The note of a sound that has a clear one.
pub fn note_of(b: &AudioBuf) -> Option<(u8, f32)> {
    use crate::dsp::pitch_detect::{analyze, DetectSettings, Summary};
    let n = b.len().min(b.sample_rate as usize * 10);
    let t = analyze(&b.mono()[..n], b.sample_rate, &DetectSettings::default());
    let m = crate::dsp::notes::hz_to_midi(t.summary(Summary::Median).filter(|_| t.voiced_ratio() > 0.2)? as f64, 440.0);
    (0.0..=127.0).contains(&m.round()).then(|| (m.round() as u8, ((m - m.round()) * 100.0) as f32))
}

/// Give a clip that plays `old` the sound `new`. One that played all of it still does (up to the
/// next clip in `others`, the starts of its track's clips), one that played a part keeps it.
fn swap(c: &mut Clip, old: &Arc<AudioBuf>, new: &Arc<AudioBuf>, tempo: &Tempo, others: &[f64]) -> bool {
    let (start, end) = (c.start, c.start + c.len);
    let ClipData::Audio(a) = &mut c.data else { return false };
    if !same_sound(a.original(), old) {
        return false;
    }
    let (k, back) = (a.shift.want.stretch, a.shift.want.back);
    let secs = tempo.secs(end) - tempo.secs(start);
    let played = secs / k;
    // (forwards, also for a clip that plays it backwards)
    let offset = a.plays(secs).0;
    let whole = (offset == 0 || back && (offset as f64) < CLOSE * old.sample_rate as f64) && (played - old.duration_secs()).abs() < CLOSE;
    let offset = if whole { 0 } else { offset };
    let offset = if offset < new.len() { offset } else { 0 };
    let left = new.duration_secs() - offset as f64 / new.sample_rate.max(1) as f64;
    let secs = if whole { left } else { played.min(left) };
    let end_at = offset + (secs * new.sample_rate as f64).round() as usize;
    a.set_original(new.clone(), if back { new.len().saturating_sub(end_at) } else { offset });
    a.path = None;
    c.len = tempo.add_secs(start, secs * k) - start;
    if let Some(next) = others.iter().copied().filter(|s| *s > start + 1e-6 && *s >= end - 1e-6).min_by(f64::total_cmp) {
        c.len = c.len.min(next - start);
    }
    true
}

impl Project {
    pub fn sample(&self, id: u64) -> Option<&Sample> {
        self.samples.iter().find(|s| s.id == id)
    }
    pub fn sample_mut(&mut self, id: u64) -> Option<&mut Sample> {
        self.samples.iter_mut().find(|s| s.id == id)
    }
    /// The sample whose sound this is.
    pub fn sample_of(&self, b: &Arc<AudioBuf>) -> Option<&Sample> {
        self.samples.iter().find(|s| same_sound(&s.buf, b))
    }
    /// How many clips and samplers play this sound.
    pub fn uses_of(&self, b: &Arc<AudioBuf>) -> usize {
        self.tracks
            .iter()
            .map(|t| {
                let clips = t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip)).filter(|c| matches!(&c.data, ClipData::Audio(a) if same_sound(a.original(), b))).count();
                let units = t.instruments.iter().filter_map(|i| i.sampler()).flat_map(|s| (0..=s.subs.len()).filter_map(|n| s.unit(n))).filter(|u| u.sample.as_ref().is_some_and(|x| same_sound(x, b))).count();
                clips + units
            })
            .sum()
    }
    /// "Kick 3".
    pub fn next_sample_name(&self, label: &str) -> String {
        let label = if label.is_empty() { "Sample" } else { label };
        let mut n = 1 + self.samples.iter().filter(|s| s.name.starts_with(label)).count();
        while self.samples.iter().any(|s| s.name == format!("{label} {n}")) {
            n += 1;
        }
        format!("{label} {n}")
    }
}

impl DawState {
    /// Put a sound in the bin. One that is there already only gets the category.
    pub fn add_sample(&mut self, new: NewSample) -> u64 {
        self.push_undo();
        let buf = self.at_engine_rate(new.buf);
        let label: String = new.label.trim().chars().take(40).collect();
        let old = self.project.sample_of(&buf).map(|s| s.id);
        if let Some(s) = old.and_then(|id| self.project.sample_mut(id)) {
            s.label = label;
            if !new.name.trim().is_empty() {
                s.name = new.name.trim().chars().take(120).collect();
            }
            return s.id;
        }
        let name = match new.name.trim() {
            "" => self.project.next_sample_name(&label),
            n => n.chars().take(120).collect(),
        };
        let id = self.project.new_id();
        self.project.samples.push(Sample { id, name, label, buf, video: None, root: new.root, from: new.from });
        id
    }

    /// The part a clip plays as a sample. All clips that play the same part stay with it.
    pub fn sample_from_clip(&mut self, cid: u64, label: &str) -> Option<u64> {
        let tempo = self.project.tempo();
        let part = |c: &Clip, a: &AudioClip| a.plays(tempo.secs(c.start + c.len) - tempo.secs(c.start));
        let (_, c) = self.project.clip(cid)?;
        let ClipData::Audio(a) = &c.data else { return None };
        let (orig, name) = (a.original().clone(), c.name.clone());
        let sr = orig.sample_rate.max(1) as f64;
        let (offset, end) = part(c, a);
        if offset >= end {
            return None;
        }
        let at = a.plain().1;
        let (video, at) = (a.video.clone(), if a.shift.want.back { super::clipshift::turned(at, orig.len() as f64 / sr) } else { at });
        let whole = offset == 0 && (orig.len() - end) as f64 / sr < CLOSE;
        self.push_undo();
        let buf = if whole { orig.clone() } else { Arc::new(orig.slice(offset, end)) };
        if !whole {
            for c in self.project.tracks.iter_mut().flat_map(|t| t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip))) {
                let ClipData::Audio(a) = &c.data else { continue };
                let (o, e) = part(c, a);
                let near = a.shift.want.back as usize + 1;
                if same_sound(a.original(), &orig) && o.abs_diff(offset) <= near && (e.abs_diff(end) as f64) < CLOSE * sr {
                    let ClipData::Audio(a) = &mut c.data else { continue };
                    let (from, v) = a.plain();
                    a.set_original(buf.clone(), 0);
                    a.video_at = VideoAt { secs: v.time(from as f64 / sr), ..v };
                    a.path = None;
                }
            }
            self.snap_dirty = true;
        }
        let root = if label == "Pitch" { note_of(&buf) } else { None };
        let len = buf.len();
        let id = self.add_sample(NewSample { label: label.into(), name, buf, root, from: None });
        // (its picture, where it plainly runs along)
        if let Some(v) = video.filter(|_| !at.back && at.speed == 1.0 && self.project.sample(id).is_some_and(|s| s.video.is_none())) {
            let t = at.time(offset as f64 / sr);
            self.set_edited_video(VideoTarget::Sample(id), v, TimeMap { segs: vec![Seg { len, src: Some((t, t + len as f64 / sr)) }] }, sr as u32);
        }
        Some(id)
    }

    /// The sample a sampler (sub-sampler `sub`, 0: its main one) plays.
    pub fn sample_from_sampler(&mut self, track: u64, slot: u64, sub: usize, label: &str) -> Option<u64> {
        let s = self.project.track(track)?.instruments.iter().find(|s| s.id == slot)?;
        let u = s.sampler()?.unit(sub)?;
        let video = if sub == 0 { s.video.clone() } else { s.sampler()?.subs.get(sub - 1)?.video.clone() };
        let (buf, name, r) = (u.sample.clone().filter(|b| !b.is_empty())?, u.sample_name.clone(), u.settings.root);
        let root = Some((r.round().clamp(0.0, 127.0) as u8, ((r - r.round()) * 100.0) as f32));
        self.push_undo();
        let buf = self.at_engine_rate(buf);
        let id = self.add_sample(NewSample { label: label.into(), name, buf: buf.clone(), root, from: None });
        // (the very sound clips have, so that both stay with it)
        if let Some(u) = self.project.track_mut(track).and_then(|t| t.instruments.iter_mut().find(|s| s.id == slot)).and_then(|s| s.sampler_mut()).and_then(|s| s.unit_mut(sub)) {
            u.sample = Some(buf);
        }
        self.snap_dirty = true;
        if let Some(s) = self.project.sample_mut(id).filter(|s| s.video.is_none()) {
            s.video = video;
        }
        Some(id)
    }

    /// Give a sample another sound, everywhere it plays. Says how many clips and samplers changed.
    pub fn change_sample(&mut self, id: u64, buf: Arc<AudioBuf>, root: Option<(u8, f32)>) -> Option<usize> {
        let new = self.at_engine_rate(buf);
        // (one that hasn't arrived yet, in a session, can't be changed)
        let s = self.project.sample(id).filter(|s| !new.is_empty() && s.buf.len() > 1)?;
        let (old, old_root) = (s.buf.clone(), s.root);
        // (a root set by hand in a sampler stays, unless the sound is another note now)
        let tuned = root.filter(|r| Some(*r) != old_root);
        self.push_undo();
        let tempo = self.project.tempo();
        let mut n = 0;
        for t in &mut self.project.tracks {
            let starts: Vec<f64> = t.clips.iter().map(|c| c.start).collect();
            n += t.clips.iter_mut().filter_map(|c| swap(c, &old, &new, &tempo, &starts).then_some(())).count();
            n += t.slots.iter_mut().flatten().filter_map(|s| swap(&mut s.clip, &old, &new, &tempo, &[]).then_some(())).count();
            for s in t.instruments.iter_mut().filter_map(|i| i.sampler_mut()) {
                for k in 0..=s.subs.len() {
                    let Some(u) = s.unit_mut(k).filter(|u| u.sample.as_ref().is_some_and(|x| same_sound(x, &old))) else { continue };
                    u.sample = Some(new.clone());
                    u.sample_path = None;
                    u.detected_hz = None;
                    if let Some((k, c)) = tuned {
                        u.settings.root = k as f64 + c as f64 / 100.0;
                    }
                    n += 1;
                }
            }
        }
        let s = self.project.sample_mut(id)?;
        s.buf = new;
        s.root = root.or(old_root);
        self.snap_dirty = true;
        Some(n)
    }

    /// The picture of a sample, and of all that plays it.
    pub(super) fn set_sample_video(&mut self, id: u64, video: Option<PathBuf>) {
        let Some(s) = self.project.sample_mut(id) else { return };
        s.video = video.clone();
        let buf = s.buf.clone();
        let its = |b: &Option<Arc<AudioBuf>>| b.as_ref().is_some_and(|b| same_sound(b, &buf));
        for t in &mut self.project.tracks {
            for c in t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip)) {
                if let ClipData::Audio(a) = &mut c.data {
                    if same_sound(a.original(), &buf) {
                        // (`video_at` is worked out again with the shifted sound)
                        let (offset, _) = a.plain();
                        a.set_original(buf.clone(), offset);
                        let at = VideoAt::default();
                        (a.video, a.video_at) = (video.clone(), if a.shift.want.back { super::clipshift::turned(at, buf.duration_secs()) } else { at });
                    }
                }
            }
            for i in &mut t.instruments {
                let main = i.sampler().is_some_and(|s| its(&s.sample));
                if main {
                    i.video = video.clone();
                }
                for u in i.sampler_mut().into_iter().flat_map(|s| s.subs.iter_mut()).filter(|u| its(&u.s.sample)) {
                    u.video = video.clone();
                }
            }
        }
        self.snap_dirty = true;
    }

    /// How many other places play what this clip plays: its sample, or its pattern.
    pub fn linked_places(&self, clip: u64) -> usize {
        let Some((_, c)) = self.project.clip(clip) else { return 0 };
        let n = match &c.data {
            ClipData::Audio(a) => self.project.sample_of(a.original()).map_or(0, |s| self.project.uses_of(&s.buf)),
            ClipData::Midi(_) if c.pattern == 0 => 0,
            ClipData::Midi(_) => self.project.tracks.iter().flat_map(|t| t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip))).filter(|x| x.pattern == c.pattern).count(),
        };
        n.saturating_sub(1)
    }

    /// Give clips a sample (or a pattern) of their own, so that changes no longer reach them from
    /// the other places, nor the other way. Clips of one sample or pattern stay together; if there
    /// is no other place, only `main` goes. Returns how many were unlinked.
    pub fn make_clips_unique(&mut self, ids: &[u64], main: u64) -> usize {
        #[derive(PartialEq)]
        enum Link {
            Sample(u64),
            Pattern(u64),
        }
        let mut groups: Vec<(Link, Vec<u64>)> = Vec::new();
        for id in ids {
            let Some((t, c)) = self.project.clip(*id) else { continue };
            let link = match &c.data {
                ClipData::Audio(a) if t.frozen.is_none() => self.project.sample_of(a.original()).map(|s| Link::Sample(s.id)),
                ClipData::Midi(_) if c.pattern != 0 => Some(Link::Pattern(c.pattern)),
                _ => None,
            };
            let Some(link) = link.filter(|_| self.linked_places(*id) > 0) else { continue };
            match groups.iter_mut().find(|g| g.0 == link) {
                Some(g) => g.1.push(*id),
                None => groups.push((link, vec![*id])),
            }
        }
        // (its picture would go to the old one alone)
        if groups.iter().any(|g| matches!(g.0, Link::Sample(id) if self.bakes.iter().any(|b| b.target == VideoTarget::Sample(id)))) {
            self.status = Some("The sample's video is still being cut: try again in a moment".into());
            return 0;
        }
        if groups.is_empty() {
            self.status = Some("Nothing else plays what this clip plays: it is unique already".into());
            return 0;
        }
        self.push_undo();
        let mut n = 0;
        for (link, mut ids) in groups {
            if ids.len() > self.linked_places(ids[0]) {
                ids = vec![if ids.contains(&main) { main } else { ids[0] }];
            }
            n += ids.len();
            match link {
                Link::Sample(s) => self.split_sample(s, &ids),
                Link::Pattern(_) => {
                    self.make_unique(ids[0]);
                    let Some((pattern, name)) = self.project.clip(ids[0]).map(|(_, c)| (c.pattern, c.name.clone())) else { continue };
                    for id in &ids[1..] {
                        if let Some(c) = self.project.clip_mut(*id) {
                            (c.pattern, c.name) = (pattern, name.clone());
                        }
                    }
                }
            }
        }
        self.status = Some(format!("{n} clip{} unique now: changes stay with {}", if n == 1 { " is" } else { "s are" }, if n == 1 { "it" } else { "them" }));
        self.snap_dirty = true;
        n
    }

    /// Put a copy of a sample in the bin and give it to these clips. As the link is the sound
    /// itself, the copy is a silent sample or so longer.
    fn split_sample(&mut self, id: u64, clips: &[u64]) {
        let Some(s) = self.project.sample(id).cloned() else { return };
        let mut buf = (*s.buf).clone();
        let mut more = 0;
        let new = loop {
            more += 1;
            buf.resize(s.buf.len() + more);
            let b = Arc::new(buf);
            if self.project.sample_of(&b).is_none() && self.project.uses_of(&b) == 0 {
                break b;
            }
            buf = Arc::try_unwrap(b).unwrap_or_else(|b| (*b).clone());
        };
        let base = s.name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ');
        let name = self.project.next_sample_name(if base.is_empty() { &s.name } else { base });
        for id in clips {
            let Some(c) = self.project.clip_mut(*id) else { continue };
            c.name = name.clone();
            let ClipData::Audio(a) = &mut c.data else { continue };
            let (offset, v) = a.plain();
            let more = if a.shift.want.back { more } else { 0 };
            a.set_original(new.clone(), offset + more);
            a.video_at = VideoAt { secs: v.time(-(more as f64) / new.sample_rate.max(1) as f64), ..v };
            a.path = None;
        }
        let id = self.project.new_id();
        self.project.samples.push(Sample { id, name, buf: new, ..s });
    }

    /// Put a sample on a track: into the sampler of an instrument track, else as a clip at `beat`
    /// (without a fitting track: on a new one).
    pub fn use_sample(&mut self, id: u64, track: Option<u64>, beat: f64) -> bool {
        let Some(s) = self.project.sample(id).cloned() else { return false };
        if let Some(t) = track.filter(|t| self.project.track(*t).is_some_and(|t| t.kind == TrackKind::Instrument)) {
            return self.sample_to_sampler(id, t, None, 0);
        }
        let c = self.add_audio_clip(track, beat, s.buf, &s.name, None);
        self.set_target_video(VideoTarget::Clip(c), s.video);
        true
    }

    /// Put a sample in a slot of the Session page (audio tracks).
    pub fn sample_to_slot(&mut self, id: u64, track: u64, row: usize) -> bool {
        let Some(s) = self.project.sample(id).cloned() else { return false };
        if self.project.track(track).is_none_or(|t| t.kind != TrackKind::Audio) {
            return false;
        }
        let len = self.project.tempo().add_secs(0.0, s.buf.duration_secs());
        let data = ClipData::Audio(AudioClip { buf: s.buf, offset: 0, gain: 1.0, path: None, video: s.video, video_at: Default::default(), moves: Default::default(), shift: Default::default(), fade_in: Default::default(), fade_out: Default::default() });
        self.push_undo();
        self.put_slot(track, row, &Clip { name: s.name, len, data, ..Default::default() });
        true
    }

    /// Load a sample into a sampler (`slot` None: the track's selected or first one, or a new one).
    pub fn sample_to_sampler(&mut self, id: u64, track: u64, slot: Option<u64>, sub: usize) -> bool {
        let Some(s) = self.project.sample(id).cloned() else { return false };
        self.push_undo();
        let got = match slot {
            Some(slot) => self.load_sample_into_sub(track, slot, sub, s.buf, &s.name, None, s.root),
            None => self.load_sample_into(track, None, s.buf, &s.name, None, s.root),
        };
        let Some(slot) = got else { return false };
        self.set_target_video(if sub == 0 { VideoTarget::Slot(track, slot) } else { VideoTarget::Sub(track, slot, sub) }, s.video);
        self.selected_track = Some(track);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::file;

    fn tone(d: &DawState, hz: f32, secs: f64) -> Arc<AudioBuf> {
        let sr = d.engine.sample_rate();
        Arc::new(AudioBuf::from_channels(vec![(0..(secs * sr as f64) as usize).map(|i| (i as f32 * hz * std::f32::consts::TAU / sr as f32).sin() * 0.5).collect()], sr))
    }

    fn song() -> DawState {
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        d
    }

    fn add(d: &mut DawState, label: &str, buf: Arc<AudioBuf>) -> u64 {
        d.add_sample(NewSample { label: label.into(), name: String::new(), buf, root: None, from: None })
    }

    fn heard(d: &DawState, c: u64) -> (Arc<AudioBuf>, usize, f64) {
        let c = d.project.clip(c).unwrap().1;
        let ClipData::Audio(a) = &c.data else { panic!() };
        (a.original().clone(), a.plain().0, c.len)
    }

    /// A drum on many places: changing the sample changes every clip and sampler that plays it,
    /// in one undo step, and nothing else.
    #[test]
    fn a_change_reaches_every_place() {
        let mut d = song();
        let (kick, other) = (tone(&d, 60.0, 0.5), tone(&d, 300.0, 0.5));
        let k = add(&mut d, "Kick", kick.clone());
        assert_eq!(d.project.sample(k).unwrap().name, "Kick 1");
        assert!(d.use_sample(k, None, 0.0));
        let a = d.selected_clip.unwrap();
        let t = d.selected_track.unwrap();
        assert!(d.use_sample(k, Some(t), 1.0));
        let b = d.selected_clip.unwrap();
        // the same sound loaded again; one that plays only a part; one close behind; another sound
        let again = d.add_audio_clip(Some(t), 2.0, Arc::new((*kick).clone()), "kick", None);
        let part = d.add_audio_clip(Some(t), 4.0, kick.clone(), "kick", None);
        {
            let (t, i) = d.project.find_clip_mut(part).unwrap();
            t.clips[i].len = 0.2;
            let ClipData::Audio(a) = &mut t.clips[i].data else { panic!() };
            a.offset = 4800;
        }
        let snare = d.add_audio_clip(Some(t), 4.5, other.clone(), "snare", None);
        let inst = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        assert!(d.use_sample(k, Some(inst), 0.0));
        assert_eq!(d.project.uses_of(&kick), 5);

        d.checkpoint();
        let new = tone(&d, 90.0, 1.5);
        assert_eq!(d.change_sample(k, new.clone(), Some((40, 0.0))), Some(5));
        assert_eq!(d.project.uses_of(&kick), 0);
        // whole ones play the whole new sound, but not into the next clip
        assert!((heard(&d, a).2 - 1.0).abs() < 1e-6 && (heard(&d, b).2 - 1.0).abs() < 1e-6 && (heard(&d, again).2 - 1.5).abs() < 1e-3);
        assert_eq!(heard(&d, part).1, 4800);
        assert!((heard(&d, part).2 - 0.2).abs() < 1e-3);
        assert!(Arc::ptr_eq(&heard(&d, snare).0, &other));
        let s = d.project.track(inst).unwrap().instruments[0].sampler().unwrap();
        assert!(Arc::ptr_eq(s.sample.as_ref().unwrap(), &new) && s.settings.root == 40.0);
        d.checkpoint();
        d.undo();
        assert_eq!((d.project.uses_of(&kick), d.project.uses_of(&new)), (5, 0));
        assert!(same_sound(&d.project.sample(k).unwrap().buf, &kick));
    }

    /// Clips and samplers still belong to their sample in a song that was saved and opened.
    #[test]
    fn saved_songs_keep_their_samples() {
        let dir = std::env::temp_dir().join(format!("karvus_samples_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut d = song();
        let k = d.add_sample(NewSample { label: "Quote".into(), name: "hello".into(), buf: tone(&d, 200.0, 0.3), root: Some((60, 5.0)), from: Some(Source { path: dir.join("film.mp4"), start: 2.0, len: 0.3, hear: Default::default() }) });
        let inst = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        d.use_sample(k, None, 0.0);
        d.use_sample(k, None, 3.0);
        d.use_sample(k, Some(inst), 0.0);
        file::save(&d, &dir.join("s.karvus")).unwrap();
        assert_eq!(std::fs::read_dir(dir.join("s_files")).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|e| e == "wav")).count(), 1, "one file for all");
        let mut e = DawState::new();
        file::load(&mut e, &dir.join("s.karvus")).unwrap();
        let s = e.project.samples[0].clone();
        assert_eq!((s.name.as_str(), s.label.as_str(), s.root, s.from.as_ref().unwrap().start), ("hello", "Quote", Some((60, 5.0)), 2.0));
        assert_eq!(e.project.uses_of(&s.buf), 3);
        assert!(!e.unsaved());
        let new = tone(&e, 100.0, 0.3);
        assert_eq!(e.change_sample(s.id, new, None), Some(3));
        assert!(e.unsaved());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clip that plays a part of a recording: that part becomes the sample, and its copies
    /// stay with it; the rest of the recording doesn't.
    #[test]
    fn a_part_becomes_a_sample() {
        let mut d = song();
        let long = tone(&d, 200.0, 4.0);
        let sr = d.engine.sample_rate() as usize;
        let c = d.add_audio_clip(None, 0.0, long.clone(), "take", None);
        let t = d.selected_track;
        let copy = d.add_audio_clip(t, 8.0, long.clone(), "take", None);
        let rest = d.add_audio_clip(t, 12.0, long.clone(), "take", None);
        for x in [c, copy] {
            let (t, i) = d.project.find_clip_mut(x).unwrap();
            t.clips[i].len = 0.5;
            let ClipData::Audio(a) = &mut t.clips[i].data else { panic!() };
            a.offset = sr;
        }
        let s = d.sample_from_clip(c, "Pitch").unwrap();
        let s = d.project.sample(s).unwrap().clone();
        assert!((s.buf.duration_secs() - 0.5).abs() < 0.01);
        assert_eq!(s.buf.channels[0][..100], long.channels[0][sr..sr + 100]);
        assert_eq!(s.root.unwrap().0, 55, "G3 is its note");
        assert_eq!(d.project.uses_of(&s.buf), 2);
        assert_eq!(heard(&d, copy).1, 0);
        assert!(Arc::ptr_eq(&heard(&d, rest).0, &long));
        // the same again is the same sample
        d.sample_from_clip(copy, "Kick").unwrap();
        assert_eq!((d.project.samples.len(), d.project.samples[0].label.as_str()), (1, "Kick"));
    }

    #[test]
    fn silence_is_found() {
        let d = song();
        let dir = std::env::temp_dir().join(format!("karvus_silence_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut b = (*tone(&d, 200.0, 1.0)).clone();
        let sr = b.sample_rate as usize;
        let wav = |n: &str, b: &AudioBuf| {
            crate::audio::save_wav(&dir.join(n), b, crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
            dir.join(n)
        };
        assert!(!is_silent(&wav("a.wav", &b)).unwrap());
        b.channels[0][..sr / 4].fill(0.0);
        b.channels[0][sr / 2..].fill(0.0);
        let (s, e) = sounding(&b).unwrap();
        assert!(s <= sr / 4 && s > sr / 5 && e >= sr / 2 && e < sr * 6 / 10, "{s} {e}");
        b.channels[0].fill(0.0);
        assert!(is_silent(&wav("b.wav", &b)).unwrap() && sounding(&b).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Clips made unique get a sample of their own: from then on a change reaches only them, or
    /// only the others, also in a song that was saved and opened.
    #[test]
    fn clips_made_unique() {
        let mut d = song();
        let kick = tone(&d, 60.0, 0.5);
        let k = add(&mut d, "Kick", kick.clone());
        d.use_sample(k, None, 0.0);
        let (a, t) = (d.selected_clip.unwrap(), d.selected_track.unwrap());
        let mut more = |at: f64| {
            d.use_sample(k, Some(t), at);
            d.selected_clip.unwrap()
        };
        let (b, c, e) = (more(1.0), more(2.0), more(3.0));
        d.reverse_clips(&[c]);
        d.checkpoint();
        assert_eq!(d.make_clips_unique(&[b, c], b), 2);
        let (new, name) = (d.project.samples[1].id, d.project.samples[1].name.clone());
        assert_eq!((d.project.samples.len(), name.as_str(), d.project.samples[1].label.as_str()), (2, "Kick 2", "Kick"));
        assert_eq!(d.project.clip(b).unwrap().1.name, "Kick 2");
        assert_eq!((d.project.uses_of(&kick), d.project.uses_of(&heard(&d, b).0)), (2, 2));
        assert!((heard(&d, b).2 - 0.5).abs() < 1e-6);
        d.finish_clips();
        // (backwards it still begins with the sound's end, not with what was added)
        let ClipData::Audio(x) = &d.project.clip(c).unwrap().1.data else { panic!() };
        assert_eq!(x.buf.channels[0][x.offset], *kick.channels[0].last().unwrap());
        // one step back undoes it
        d.checkpoint();
        d.undo();
        assert_eq!((d.project.samples.len(), d.project.uses_of(&kick)), (1, 4));
        d.redo();

        let dir = std::env::temp_dir().join(format!("karvus_unique_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        file::save(&d, &dir.join("s.karvus")).unwrap();
        let mut o = DawState::new();
        file::load(&mut o, &dir.join("s.karvus")).unwrap();
        assert_eq!(o.project.samples.iter().map(|s| o.project.uses_of(&s.buf)).collect::<Vec<_>>(), [2, 2]);
        let _ = std::fs::remove_dir_all(&dir);

        let snare = tone(&d, 300.0, 0.25);
        assert_eq!(d.change_sample(new, snare.clone(), None), Some(2));
        assert!(Arc::ptr_eq(&heard(&d, c).0, &snare) && (heard(&d, c).2 - 0.25).abs() < 1e-3 && heard(&d, c).1 <= 1);
        assert_eq!(d.project.uses_of(&kick), 2);
        // all that is left chosen at once: the one pointed at goes; one alone has nothing to leave
        assert_eq!(d.make_clips_unique(&[a, e], e), 1);
        assert_eq!((d.project.uses_of(&kick), d.project.samples.len()), (1, 3));
        assert_eq!(d.make_clips_unique(&[a], a), 0);
    }

    /// A clip that plays a part backwards keeps that part when its sample changes, and makes the
    /// right part a sample.
    #[test]
    fn a_part_played_backwards() {
        let mut d = song();
        let sr = d.engine.sample_rate() as usize;
        let ramp = |n: usize| Arc::new(AudioBuf::from_channels(vec![(0..n).map(|i| 0.1 + 0.8 * i as f32 / (4 * sr) as f32).collect()], sr as u32));
        let long = ramp(2 * sr);
        let k = add(&mut d, "Quote", long.clone());
        d.use_sample(k, None, 0.0);
        let c = d.selected_clip.unwrap();
        if let Some(x) = d.project.clip_mut(c) {
            x.len = 0.5;
            let ClipData::Audio(a) = &mut x.data else { panic!() };
            a.offset = sr;
        }
        d.reverse_clips(&[c]);
        assert_eq!(d.change_sample(k, ramp(3 * sr), None), Some(1));
        d.finish_clips();
        let first = |d: &DawState| {
            let ClipData::Audio(a) = &d.project.clip(c).unwrap().1.data else { panic!() };
            a.buf.channels[0][a.offset]
        };
        let end = long.channels[0][sr + sr / 2 - 1];
        assert!((first(&d) - end).abs() < 1e-4, "{} {end}", first(&d));
        d.project.samples.clear();
        let part = d.sample_from_clip(c, "Quote").unwrap();
        let b = d.project.sample(part).unwrap().buf.clone();
        assert!(b.len().abs_diff(sr / 2) <= 1 && (b.channels[0][0] - long.channels[0][sr]).abs() < 1e-4, "forwards in the bin");
        d.finish_clips();
        assert!((first(&d) - end).abs() < 1e-4);
        assert_eq!(d.project.uses_of(&b), 1);
    }
}
