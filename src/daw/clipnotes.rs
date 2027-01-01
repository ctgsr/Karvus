//! A track of pitched audio clips as notes of a sampler, and the notes of a sampler as audio
//! clips, each with its own pitch. Nothing is guessed but the note of a sound by itself: the
//! melody is what the clips (or notes) say. The old track stays, muted.

use super::clipshift::{turned, Engine, Shift};
use super::project::{AudioClip, Clip, ClipData, InstKind, Note, SubSampler, Track, TrackKind, TrackSend, VideoAt};
use super::sampler::{prepare_source, LoopMode, SamplerSettings, MAX_SUBS};
use super::samples::{note_of, same_sound};
use super::voicing::{Channels, SampleStretch, StretchMode};
use super::{DawState, VideoTarget};
use crate::audio::AudioBuf;
use crate::dsp::pitch::{PitchAlgo, PitchParams};
use crate::dsp::stretch::{StretchAlgo, StretchParams};
use crate::video::timemap::{Seg, TimeMap};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

/// What to turn.
#[derive(Clone, Debug)]
pub enum Take {
    /// All of a track.
    Track(u64),
    /// Some clips, of any tracks.
    Clips(Vec<u64>),
}

/// A sound for notes that have no sampler to take one from.
#[derive(Clone)]
pub struct Sound {
    pub buf: Arc<AudioBuf>,
    pub name: String,
    pub path: Option<PathBuf>,
}

/// What came of it.
#[derive(Default, Debug)]
pub struct Turned {
    /// The new tracks that hold clips.
    pub tracks: Vec<u64>,
    /// The groups around them, where one track wasn't enough.
    pub groups: Vec<u64>,
    pub made: usize,
    /// What couldn't come along.
    pub lost: BTreeSet<&'static str>,
}

/// Seconds after a note's end: a clip just stops, too.
const RELEASE_MS: f64 = 5.0;

/// One sound, or one cut of it, that clips play: a unit of the sampler.
struct Unit {
    buf: Arc<AudioBuf>,
    name: String,
    video: Option<(PathBuf, VideoAt)>,
    /// Where the clips begin in it (backwards: counted from its end).
    from: usize,
    /// The part they play, forwards.
    part: (usize, usize),
    shift: Shift,
    /// Semitones from the sound as it is.
    span: (f64, f64),
    gain: f32,
    root: f64,
}

/// The stretch that isn't the pitch's own doing.
fn own_stretch(s: &Shift) -> f64 {
    if s.engine == Engine::Tape { 1.0 } else { s.stretch }
}

impl Unit {
    fn fits(&self, a: &AudioClip) -> bool {
        let (from, at) = a.plain();
        let w = a.shift.want;
        from.abs_diff(self.from) <= self.buf.sample_rate as usize / 1000
            && w.back == self.shift.back
            && (own_stretch(&w) - own_stretch(&self.shift)).abs() < 1e-6
            // (what isn't shifted sounds the same through every engine)
            && (w.in_tune() || self.shift.in_tune() || (w.engine, w.formants) == (self.shift.engine, self.shift.formants))
            && match (&a.video, &self.video) {
                (None, None) => true,
                (Some(p), Some((q, v))) => p == q && (at.secs - v.secs).abs() < 0.02 && at.back == v.back && (at.speed - v.speed).abs() < 1e-6,
                _ => false,
            }
            && same_sound(a.original(), &self.buf)
    }

    fn settings(&self) -> SamplerSettings {
        let n = self.buf.len().max(1);
        // (in the middle of a sample, so that rounding can't miss it)
        let at = |i: usize| if i == 0 { 0.0 } else if i >= n { 1.0 } else { (i as f64 + 0.5) / n as f64 };
        let (algo, stretch) = algos(self.shift.engine);
        let engine = StretchParams { algo: stretch, ..Default::default() };
        let mut pitch = PitchParams { algo, stretch: engine.clone(), preserve_formants: self.shift.formants, ..Default::default() };
        pitch.stretch.rb.preserve_formants = self.shift.formants;
        let by = own_stretch(&self.shift);
        let mode = if (by - 1.0).abs() > 1e-9 { StretchMode::Amount } else { StretchMode::Off };
        SamplerSettings {
            root: self.root,
            pitch,
            start: at(self.part.0),
            end: at(self.part.1),
            reverse: self.shift.back,
            stretch: SampleStretch { mode, amount: by, engine, ..Default::default() },
            release_ms: RELEASE_MS,
            vel_sens: 1.0,
            volume_db: if self.gain > 0.0 { 20.0 * (self.gain as f64).log10() } else { 0.0 },
            ..Default::default()
        }
    }
}

/// What a sampler uses for a clip's engine.
fn algos(e: Engine) -> (PitchAlgo, StretchAlgo) {
    match e {
        Engine::RubberBand => (PitchAlgo::RubberBand, StretchAlgo::RubberBand),
        Engine::Signalsmith => (PitchAlgo::Signalsmith, StretchAlgo::Signalsmith),
        Engine::Bungee => (PitchAlgo::Bungee, StretchAlgo::Bungee),
        Engine::Voice => (PitchAlgo::VoiceClear, StretchAlgo::VoiceSpeech),
        Engine::World => (PitchAlgo::VoiceWorld, StretchAlgo::VoiceWorld),
        Engine::Psola => (PitchAlgo::Psola, StretchAlgo::Psola),
        Engine::Vocoder => (PitchAlgo::StretchResample, StretchAlgo::MultiRes),
        Engine::Drums => (PitchAlgo::StretchResample, StretchAlgo::HitsTone),
        Engine::Grains => (PitchAlgo::StretchResample, StretchAlgo::Granular),
        Engine::Tape => (PitchAlgo::Resample, StretchAlgo::RubberBand),
    }
}

/// The engine of clips that comes nearest to a sampler's, and whether it keeps the formants.
fn engine_of(p: &PitchParams) -> (Engine, bool) {
    let keep = p.preserve_formants || p.stretch.rb.preserve_formants;
    match p.algo {
        PitchAlgo::Resample => (Engine::Tape, false),
        PitchAlgo::StretchResample => match p.stretch.algo {
            StretchAlgo::RubberBand => (Engine::RubberBand, false),
            StretchAlgo::Signalsmith => (Engine::Signalsmith, false),
            StretchAlgo::Bungee => (Engine::Bungee, false),
            StretchAlgo::HitsTone | StretchAlgo::Slices | StretchAlgo::PvTransient => (Engine::Drums, false),
            StretchAlgo::Granular | StretchAlgo::Ola | StretchAlgo::Cyclic => (Engine::Grains, false),
            _ => (Engine::Vocoder, false),
        },
        PitchAlgo::Psola | PitchAlgo::LiveGrains => (Engine::Psola, false),
        PitchAlgo::Spectral | PitchAlgo::Harmonic | PitchAlgo::ZeroPadded if !keep => (Engine::Vocoder, false),
        PitchAlgo::VoiceWorld | PitchAlgo::VoiceHarmonics | PitchAlgo::VoiceFilter | PitchAlgo::LiveFilter => (Engine::World, false),
        PitchAlgo::VoiceClear => (Engine::Voice, false),
        PitchAlgo::Signalsmith => (Engine::Signalsmith, keep),
        PitchAlgo::Bungee => (Engine::Bungee, false),
        _ => (Engine::RubberBand, keep),
    }
}

/// What a note plays: a sampler's sample (or sub-sampler's), ready to be cut into clips.
struct Voice {
    buf: Arc<AudioBuf>,
    name: String,
    path: Option<PathBuf>,
    video: Option<PathBuf>,
    s: SamplerSettings,
}

/// A clip on its way to a track.
struct Made {
    start: f64,
    len: f64,
    clip: Clip,
}

/// Which track each of `v` (sorted by start) goes on so that none overlap.
fn lanes(v: &[Made]) -> Vec<usize> {
    let mut ends: Vec<f64> = Vec::new();
    v.iter()
        .map(|m| {
            let i = ends.iter().position(|e| *e <= m.start + 1e-6).unwrap_or(ends.len());
            if i == ends.len() {
                ends.push(0.0);
            }
            ends[i] = m.start + m.len;
            i
        })
        .collect()
}

impl DawState {
    /// The clips to turn, track by track.
    fn clips_to_turn(&self, take: &Take, midi: bool) -> Vec<(u64, Vec<Clip>)> {
        let wanted = |t: &Track, c: &Clip| c.is_midi() == midi && match take {
            Take::Track(id) => t.id == *id,
            Take::Clips(ids) => ids.contains(&c.id),
        };
        let mut out: Vec<(u64, Vec<Clip>)> = self.project.tracks.iter().map(|t| (t.id, t.clips.iter().filter(|c| wanted(t, c)).cloned().collect())).collect();
        out.retain(|(_, c)| !c.is_empty());
        for (_, c) in out.iter_mut() {
            c.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
        out
    }

    /// New tracks right under `src`, with its fader, effects, sends and place in the picture. More
    /// than one go into a group that has those. Returns the tracks and the group.
    fn tracks_like(&mut self, src: &Track, kind: TrackKind, n: usize, what: &str, lost: &mut BTreeSet<&'static str>) -> (Vec<u64>, Option<u64>) {
        let name = format!("{} ({what})", src.name);
        let group = (n > 1).then(|| self.project.add_track(TrackKind::Group, &name));
        let tracks: Vec<u64> = (0..n).map(|i| self.project.add_track(kind, &if n > 1 { format!("{name} {}", i + 1) } else { name.clone() })).collect();
        let mut under = src.id;
        for id in group.iter().chain(&tracks) {
            self.move_track(*id, under, true);
            under = *id;
        }
        let host = group.unwrap_or(tracks[0]);
        self.project.set_parent(host, src.parent);
        for t in tracks.iter().filter(|_| group.is_some()) {
            self.project.set_parent(*t, group);
        }
        let sends: Vec<TrackSend> = src.sends.iter().map(|s| TrackSend { id: self.project.new_id(), ..*s }).collect();
        for id in group.iter().chain(&tracks) {
            let Some(t) = self.project.track_mut(*id) else { continue };
            (t.color, t.volume, t.pan) = (src.color, 1.0, 0.0);
            if *id != host || group.is_none() {
                t.video = src.video.clone();
            }
            if *id == host {
                (t.volume, t.pan, t.invert, t.solo, t.sends) = (src.volume, src.pan, src.invert, src.solo, sends.clone());
            }
        }
        let fx = self.copy_fx(Some(src.id), None);
        if self.paste_fx(Some(host), &fx, false) == src.fx.len() {
            if let Some(t) = self.project.track_mut(host) {
                for (new, old) in t.fx.iter_mut().zip(&src.fx) {
                    new.sidechain = old.sidechain;
                }
            }
        } else {
            lost.insert("effects that didn't load");
        }
        // in the same cells of the picture (muted, the old track shows nothing there)
        for s in self.project.video.scenes.iter_mut() {
            for g in std::iter::once(&mut s.grid).chain(s.layers.iter_mut().map(|l| &mut l.grid)) {
                g.slots = g.slots.iter().flat_map(|s| {
                    let more = if s.track == src.id { &tracks[..] } else { &[] };
                    std::iter::once(*s).chain(more.iter().map(|t| crate::video::model::Slot { track: *t, ..*s }))
                }).collect();
            }
        }
        if src.slots.iter().any(|s| s.is_some()) {
            lost.insert("Session clips");
        }
        if self.project.automation.lanes.iter().any(|l| l.target.track() == Some(src.id)) {
            lost.insert("automation");
        }
        (tracks, group)
    }

    /// The old track (or its clips that were turned) falls silent; says what was done.
    fn turned(&mut self, take: &Take, old: &[(u64, Vec<Clip>)], clips: Vec<u64>, r: &Turned, what: &str) {
        for (id, cs) in old {
            let Some(t) = self.project.track_mut(*id) else { continue };
            match take {
                Take::Track(_) => t.mute = true,
                Take::Clips(_) => t.clips.iter_mut().filter(|c| cs.iter().any(|x| x.id == c.id)).for_each(|c| c.muted = true),
            }
        }
        self.select_clips(clips);
        self.selected_track = r.groups.first().or(r.tracks.first()).copied();
        self.snap_dirty = true;
        self.invalidate_video();
        let lost = if r.lost.is_empty() { String::new() } else { format!(". Left out: {}", r.lost.iter().copied().collect::<Vec<_>>().join(", ")) };
        self.status = Some(format!("Made {} {what}{}{lost}", r.made, if r.made == 1 { "" } else { "s" }));
    }

    /// Audio clips as notes: each sound becomes a sampler (more of them its sub-samplers), each
    /// clip a note at the pitch it is set to.
    pub fn clips_to_notes(&mut self, take: &Take) -> Result<Turned, String> {
        let old = self.clips_to_turn(take, false);
        if old.is_empty() {
            return Err("there are no audio clips to turn into notes".into());
        }
        self.push_undo();
        let (mut r, mut sel) = (Turned::default(), Vec::new());
        for (tid, clips) in &old {
            let Some(src) = self.project.track(*tid).cloned() else { continue };
            let tempo = self.project.tempo();
            let mut units: Vec<Unit> = Vec::new();
            // (unit, start, length, semitones, gain, muted)
            let mut notes: Vec<(usize, f64, f64, f64, f32, bool)> = Vec::new();
            for c in clips {
                let ClipData::Audio(a) = &c.data else { continue };
                let w = a.shift.want;
                let semis = w.cents / 100.0;
                let part = a.plays(tempo.dur(c.start, c.end()));
                let i = units.iter().position(|u| u.fits(a)).unwrap_or_else(|| {
                    let (from, at) = a.plain();
                    units.push(Unit { buf: a.original().clone(), name: c.name.clone(), video: a.video.clone().map(|v| (v, at)), from, part, shift: w, span: (semis, semis), gain: 0.0, root: 60.0 });
                    units.len() - 1
                });
                let u = &mut units[i];
                if u.shift.in_tune() {
                    u.shift = w;
                }
                u.part = (u.part.0.min(part.0), u.part.1.max(part.1));
                u.span = (u.span.0.min(semis), u.span.1.max(semis));
                u.gain = u.gain.max(a.gain);
                notes.push((i, c.start, c.len, semis, a.gain, c.muted || a.gain <= 0.0));
                for (is, what) in [
                    (!c.fx.is_empty(), "clip effects"),
                    (!c.video_fx.is_empty() || c.flip.is_some(), "the clips' own video effects and flips"),
                    (a.moves.active(), "vibrato and scratch of clips"),
                    (a.fade_in.len > 0.0 || a.fade_out.len > 0.0, "fades"),
                ] {
                    if is {
                        r.lost.insert(what);
                    }
                }
            }
            for u in units.iter_mut() {
                let known = self.project.sample_of(&u.buf).and_then(|s| s.root);
                let (lo, hi) = (u.part.0.min(u.buf.len()), u.part.1.min(u.buf.len()));
                let note = known.or_else(|| if hi > lo { note_of(&u.buf.slice(lo, hi)) } else { None });
                // (a whole note: the sound as it is plays there, as in the clip)
                u.root = note.map_or(60.0, |n| n.0 as f64);
                // (48 semitones each way fit the keys from somewhere)
                while u.root + u.span.0 < 0.0 {
                    u.root += 12.0;
                }
                while u.root + u.span.1 > 127.0 {
                    u.root -= 12.0;
                }
            }
            let per = MAX_SUBS + 1;
            let (tracks, group) = self.tracks_like(&src, TrackKind::Instrument, units.len().div_ceil(per), "notes", &mut r.lost);
            for (k, (tr, us)) in tracks.iter().zip(units.chunks(per)).enumerate() {
                let mine: Vec<_> = notes.iter().filter(|n| n.0 / per == k).collect();
                let start = mine.iter().map(|n| n.1).fold(f64::INFINITY, f64::min);
                let end = mine.iter().map(|n| n.1 + n.2).fold(start, f64::max);
                let mut out: Vec<Note> = Vec::new();
                for (i, at, len, semis, gain, mute) in mine {
                    let u = &units[*i];
                    let vel = (gain / u.gain.max(1e-9) * 127.0).round().clamp(1.0, 127.0) as u8;
                    let mut n = Note { start: at - start, len: *len, vel, sub: (i % per) as u8, mute: *mute, ..Default::default() };
                    n.set_pitch(u.root + semis);
                    // (an instrument lets go of a key, whatever sounds on it)
                    if out.iter().any(|o| o.key == n.key && o.start + o.len > n.start + 1e-6) {
                        r.lost.insert("the ends of overlapping clips at the same pitch");
                    }
                    out.push(n);
                }
                r.made += out.len();
                let (id, pattern) = (self.project.new_id(), self.project.new_id());
                sel.push(id);
                let mut videos = Vec::new();
                let Some(t) = self.project.track_mut(*tr) else { continue };
                t.clips.push(Clip { id, name: src.name.clone(), start, len: end - start, data: ClipData::Midi(out), pattern, ..Default::default() });
                let Some(slot) = t.instruments.first_mut() else { continue };
                let sid = slot.id;
                let InstKind::Sampler(s) = &mut slot.kind else { continue };
                for (i, u) in us.iter().enumerate() {
                    if i > 0 {
                        s.subs.push(SubSampler::default());
                    }
                    let Some(x) = s.unit_mut(i) else { continue };
                    (x.sample, x.sample_name, x.settings) = (Some(u.buf.clone()), u.name.clone(), u.settings());
                    if let Some((v, at)) = &u.video {
                        videos.push((if i == 0 { VideoTarget::Slot(*tr, sid) } else { VideoTarget::Sub(*tr, sid, i) }, v.clone(), *at, u));
                    }
                }
                for (to, v, at, u) in videos {
                    let secs = u.buf.duration_secs();
                    let at = if u.shift.back { turned(at, secs) } else { at };
                    let map = TimeMap { segs: vec![Seg { len: u.buf.len(), src: Some((at.time(0.0), at.time(secs))) }] };
                    self.set_edited_video(to, v, map, u.buf.sample_rate);
                }
            }
            r.tracks.extend(tracks);
            r.groups.extend(group);
        }
        self.turned(take, &old, sel, &r, "note");
        Ok(r)
    }

    /// Do the notes need a sound of the user's choice to become clips?
    pub fn notes_need_a_sound(&self, take: &Take) -> bool {
        let old = self.clips_to_turn(take, true);
        !old.is_empty() && !old.iter().filter_map(|(t, _)| self.project.track(*t)).any(has_sample)
    }

    /// Notes as audio clips of the sampler's sample, each at its own pitch. Notes that overlap go
    /// on tracks of their own, in a group. Without a sampler they play `sound`: the first (lowest)
    /// note as it is, the others from there.
    pub fn notes_to_clips(&mut self, take: &Take, sound: Option<Sound>) -> Result<Turned, String> {
        let old = self.clips_to_turn(take, true);
        if old.is_empty() {
            return Err("there are no notes to turn into audio clips".into());
        }
        if sound.is_none() && self.notes_need_a_sound(take) {
            return Err("these notes play no sampler with a sample: choose a sound for the clips, or bounce the track".into());
        }
        let sound = sound.map(|s| Sound { buf: self.at_engine_rate(s.buf), ..s });
        let (tempo, versions) = (self.project.tempo(), self.project.versions());
        let mut r = Turned::default();
        let mut made: Vec<(Track, Vec<Made>)> = Vec::new();
        for (tid, clips) in &old {
            let Some(src) = self.project.track(*tid).cloned() else { continue };
            // (start, end, note, muted), in beats of the song
            let mut notes: Vec<(f64, f64, Note, bool)> = Vec::new();
            for c in clips {
                for n in super::trigger::versioned(c, versions.get(tid)).played_notes() {
                    if n.slide || n.bend.is_some() {
                        r.lost.insert("slides, pitch curves and expression");
                    }
                    if !n.slide && n.len > 0.0 {
                        let at = c.start + n.start;
                        let mute = c.muted || n.mute;
                        notes.push((at, (at + n.len).min(c.end()), n, mute));
                    }
                }
            }
            notes.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.pitch().total_cmp(&b.2.pitch())));
            let mut out = match &sound {
                Some(s) => {
                    let s = Voice {
                        buf: s.buf.clone(),
                        name: s.name.clone(),
                        path: s.path.clone(),
                        video: s.path.clone().filter(|p| crate::video::is_video(p)),
                        s: SamplerSettings {
                            root: notes.first().map_or(60.0, |n| n.2.pitch()),
                            pitch: PitchParams { algo: PitchAlgo::RubberBand, ..Default::default() },
                            vel_sens: 1.0,
                            release_ms: 0.0,
                            ..Default::default()
                        },
                    };
                    let all: Vec<_> = notes.iter().collect();
                    cut(&s, &all, 0, 1.0, &tempo, &mut r.lost)
                }
                None => {
                    let mut out = Vec::new();
                    for slot in src.instruments.iter().filter(|s| s.enabled) {
                        let Some(s) = slot.sampler() else {
                            r.lost.insert("plugin instruments (bounce the track for their sound)");
                            continue;
                        };
                        if slot.pan != 0.0 {
                            r.lost.insert("the pan of instruments");
                        }
                        for sub in 0..=s.subs.len() {
                            let mine: Vec<_> = notes.iter().filter(|n| n.2.sub as usize == sub && (slot.key_lo..=slot.key_hi).contains(&n.2.key)).collect();
                            let Some(u) = s.unit(sub).filter(|_| !mine.is_empty()) else { continue };
                            let Some(buf) = u.sample.clone().filter(|b| !b.is_empty()) else { continue };
                            let video = if sub == 0 { slot.video.clone() } else { s.subs[sub - 1].video.clone() };
                            let v = Voice { buf: self.at_engine_rate(ready(buf, &u.settings)), name: u.sample_name.clone(), path: u.sample_path.clone(), video, s: u.settings.clone() };
                            out.extend(cut(&v, &mine, slot.transpose, slot.volume, &tempo, &mut r.lost));
                        }
                    }
                    out
                }
            };
            out.sort_by(|a, b| a.start.total_cmp(&b.start));
            if !out.is_empty() {
                made.push((src, out));
            }
        }
        if made.is_empty() {
            return Err("none of the notes plays a sample".into());
        }
        self.push_undo();
        let mut sel = Vec::new();
        for (src, out) in made {
            let on = lanes(&out);
            let n = on.iter().max().map_or(1, |m| m + 1);
            let (tracks, group) = self.tracks_like(&src, TrackKind::Audio, n, "clips", &mut r.lost);
            for (m, lane) in out.into_iter().zip(on) {
                let id = self.project.new_id();
                sel.push(id);
                if let Some(t) = self.project.track_mut(tracks[lane]) {
                    t.clips.push(Clip { id, ..m.clip });
                    r.made += 1;
                }
            }
            r.tracks.extend(tracks);
            r.groups.extend(group);
        }
        // (a track whose notes play nothing stays as it is)
        let old: Vec<_> = old.into_iter().filter(|(t, _)| self.project.track(*t).is_some_and(|t| sound.is_some() || has_sample(t))).collect();
        self.turned(take, &old, sel, &r, "clip");
        Ok(r)
    }
}

fn has_sample(t: &Track) -> bool {
    t.instruments.iter().filter(|s| s.enabled).filter_map(|s| s.sampler()).any(|s| (0..=s.subs.len()).any(|i| s.unit(i).is_some_and(|u| u.sample.as_ref().is_some_and(|b| !b.is_empty()))))
}

/// A sampler's sample as its clips play it: itself, unless it is tuned or cleaned first.
fn ready(buf: Arc<AudioBuf>, s: &SamplerSettings) -> Arc<AudioBuf> {
    if !(s.flatten || s.prep.cleanup.active() || s.channels != Channels::Stereo) {
        return buf;
    }
    // (all of it, forwards: the clips do the rest)
    let s = SamplerSettings { start: 0.0, end: 1.0, reverse: false, fade_in: 0.0, fade_out: 0.0, stretch: Default::default(), ..s.clone() };
    Arc::new(prepare_source(&buf, &s))
}

/// The clips for `notes` (sorted by start) that play `v`.
fn cut(v: &Voice, notes: &[&(f64, f64, Note, bool)], transpose: i32, volume: f32, tempo: &super::tempo::Tempo, lost: &mut BTreeSet<&'static str>) -> Vec<Made> {
    let s = &v.s;
    for (is, what) in [
        (s.attack_ms > 5.0 || s.hold_ms > 0.0 || s.sustain < 1.0 || s.release_ms > 50.0 || s.fade_in > 0.0 || s.fade_out > 0.0, "the sampler's envelope"),
        (s.filter.on || s.drive > 0.0 || s.unison.voices > 1 || s.pitch_env.on || s.filter_env.on || s.vibrato.active() || s.scratch.active() || s.osc.on || s.warp != Default::default(), "the sampler's filter, modulation and effects"),
        (s.pan != 0.0, "the pan of instruments"),
    ] {
        if is {
            lost.insert(what);
        }
    }
    let (n, sr) = (v.buf.len(), v.buf.sample_rate.max(1) as f64);
    let share = |x: f64| ((x.clamp(0.0, 1.0) * n as f64) as usize).min(n);
    let (a, b) = (share(s.start.min(s.end)), share(s.start.max(s.end)));
    let whole = (b - a) as f64 / sr;
    let (engine, formants) = engine_of(&s.pitch);
    let mut out = Vec::new();
    for (i, (start, end, note, mute)) in notes.iter().enumerate() {
        let semis = if s.keytrack { transpose as f64 } else { 0.0 } + s.transpose as f64 + s.fine_cents / 100.0 + if s.keytrack { note.pitch() - s.root } else { 0.0 };
        // the part of the sample: its region, or a syllable of it
        let (lo, hi) = s.syllable_span(note.syl);
        let lo = lo + (hi - lo) * (note.syl_off as f64).clamp(0.0, 1.0);
        let part = (hi - lo) * whole;
        if part <= 0.0 {
            continue;
        }
        let secs = tempo.dur(*start, *end);
        let spb = tempo.dur(*start, *start + 1.0);
        let fitted = s.stretch.factor(secs, spb, part, whole);
        let cents = (semis * 100_000.0).round() / 1000.0;
        let plain = Shift { back: s.reverse, formants, ..Default::default() };
        let want = match (engine, fitted.or(s.stretch.fixed())) {
            (e, None) => Shift { engine: e, ..plain }.with_cents(cents),
            // (the clips' tape can't be stretched apart from its pitch)
            (Engine::Tape, Some(f)) => Shift { engine: Engine::RubberBand, ..plain }.with_cents(cents).with_stretch(if fitted.is_some() { f } else { f / (cents / 1200.0).exp2() }),
            (e, Some(f)) => Shift { engine: e, ..plain }.with_cents(cents).with_stretch(f),
        };
        if (want.cents - cents).abs() > 0.5 {
            lost.insert("pitches further than clips can go");
        }
        let long = part * want.stretch;
        if s.loop_mode != LoopMode::Off && secs > long + 0.001 {
            lost.insert("loops (each clip plays the sample once)");
        }
        let mut play = if s.one_shot && s.loop_mode == LoopMode::Off { long } else { secs.min(long) };
        if s.cut_itself || s.mono {
            if let Some(next) = notes[i + 1..].iter().find(|x| x.0 > *start + 1e-6) {
                play = play.min(tempo.dur(*start, next.0));
            }
        }
        let len = tempo.add_secs(*start, play) - start;
        if len <= 1e-6 {
            continue;
        }
        let skip = (lo * (b - a) as f64).round() as usize;
        let video_at = if s.reverse { turned(VideoAt::default(), n as f64 / sr) } else { VideoAt::default() };
        let gain = volume as f64 * 10f64.powf(s.volume_db / 20.0) * (1.0 - s.vel_sens * (1.0 - note.vel as f64 / 127.0));
        let a = AudioClip {
            buf: v.buf.clone(),
            offset: if s.reverse { n - b } else { a } + skip,
            gain: gain as f32,
            path: v.path.clone(),
            video: v.video.clone(),
            video_at,
            moves: Default::default(),
            shift: want.into(),
            fade_in: Default::default(),
            fade_out: Default::default(),
        };
        out.push(Made { start: *start, len, clip: Clip { name: v.name.clone(), start: *start, len, data: ClipData::Audio(a), muted: *mute, ..Default::default() } });
    }
    out
}

#[cfg(test)]
mod tests;
