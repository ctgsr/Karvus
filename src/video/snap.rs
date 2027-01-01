//! Everything the compositor needs, as plain data built from the project. Cheap enough to
//! rebuild every preview frame; Send, so the export thread can own one.

use super::fx::VideoFx;
use super::model::*;
use crate::daw::project::{ClipData, Note, Project, TrackKind};
use crate::daw::pulse::{waves, Clock, SEEN_HZ};
use crate::dsp::pitch::PitchAlgo;
use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

/// One note (or audio clip) showing video, times in seconds of the song.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub start: f64,
    pub end: f64,
    /// Position among the track's events (drives flips and spins).
    pub index: u32,
    /// How many times the pitch changed before this event, and how many same-pitch repeats
    /// (the Rhythm effect's other ways to step).
    pub steps: [u32; 2],
    pub key: u8,
    pub vel: u8,
    /// Index into `Layer::sources`.
    pub source: usize,
    /// Seconds into the file at `start`.
    pub src_start: f64,
    /// Seconds of file per second of song (negative plays backwards).
    pub rate: f64,
    /// The file position stays within these bounds (the sampler's region).
    pub src_lo: f64,
    pub src_hi: f64,
    pub flip: (bool, bool),
    /// How its clip flips, if not as the track does.
    pub own_flip: Option<super::model::FlipMode>,
    /// Voice among overlapping notes (1 = the lowest of a chord), for voice cells.
    pub voice: u32,
    /// The sampler's vibrato and scratch, when this note plays through them.
    pub mods: Option<Arc<VoiceMods>>,
    /// The video effects of the clip this event comes from (after the track's).
    pub fx: Option<Arc<Vec<VideoFx>>>,
    /// How see-through the note makes its picture.
    pub shade: Shade,
}

/// Opacity from a note: its velocity's, and the sampler's envelope if the picture follows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shade {
    pub level: f32,
    pub env: Option<NoteEnv>,
}

impl Default for Shade {
    fn default() -> Self {
        Self { level: 1.0, env: None }
    }
}

/// A sampler's volume envelope, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteEnv {
    pub attack: f64,
    pub hold: f64,
    pub decay: f64,
    pub sustain: f64,
    /// From full level to silence; None: a note's end changes nothing (one-shot).
    pub release: Option<f64>,
    /// How far into it the note starts (legato).
    pub from: f64,
}

impl NoteEnv {
    fn of(s: &crate::daw::sampler::SamplerSettings) -> Self {
        let secs = |ms: f64| if ms.is_finite() { ms.max(0.0) * 1e-3 } else { 0.0 };
        // (the same notes as `SamplerVoices` lets go of)
        let looping = s.loop_mode != crate::daw::sampler::LoopMode::Off;
        let lets_go = !s.one_shot || (looping && !s.loop_exit) || s.scratch.active();
        Self { attack: secs(s.attack_ms), hold: secs(s.hold_ms), decay: secs(s.decay_ms), sustain: s.sustain.clamp(0.0, 1.0), release: lets_go.then(|| secs(s.release_ms.max(1.0))), from: 0.0 }
    }
    /// The level `x` seconds after the key went down, still held.
    fn held(&self, x: f64) -> f64 {
        let past = x - self.attack - self.hold;
        if x < self.attack {
            (x / self.attack).max(0.0)
        } else if past <= 0.0 || self.decay <= 0.0 {
            // (without a decay the sampler stays at full level)
            1.0
        } else {
            1.0 - (1.0 - self.sustain) * (past / self.decay).min(1.0)
        }
    }
    /// The level `dt` seconds into a note `len` long.
    pub fn at(&self, dt: f64, len: f64) -> f64 {
        match self.release {
            Some(r) if dt > len => (self.held(len + self.from) - (dt - len) / r.max(1e-3)).max(0.0),
            _ => self.held(dt + self.from),
        }
    }
}

/// A sampler's per-voice shaping, as the video sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceMods {
    pub vibrato: crate::daw::voicemod::Vibrato,
    pub scratch: crate::daw::voicemod::Scratch,
    /// Seconds per beat at the note (synced vibrato, scratch curves in beats).
    pub spb: f64,
    /// Seconds per scratch-curve unit for this note.
    pub unit: f64,
    /// An audio clip's vibrato and scratch: where in its sound it is (`src_start` is the video
    /// time of the sound's start), and how far into them the clip starts.
    pub way: Option<crate::daw::clipmove::Path>,
    pub from: f64,
    /// The sampler as an oscillator: when each wave starts, in seconds from the note's start.
    pub waves: Vec<f64>,
}

impl VoiceMods {
    fn none() -> Self {
        Self { vibrato: Default::default(), scratch: Default::default(), spb: 0.5, unit: 1.0, way: None, from: 0.0, waves: Vec::new() }
    }
}

impl Event {
    /// How much of the picture the note shows at song time `t` (0..1).
    pub fn opacity(&self, t: f64) -> f32 {
        self.shade.level * self.shade.env.map_or(1.0, |e| e.at(t - self.start, self.end - self.start) as f32)
    }
    /// Whether the note's envelope still fades out at `t`, after its end.
    fn fading(&self, t: f64) -> bool {
        self.shade.env.is_some_and(|e| e.release.is_some() && e.at(t - self.start, self.end - self.start) > 0.0)
    }
    /// File position at song time `t`: a scratch moves it back and forth.
    pub fn src_time(&self, t: f64) -> f64 {
        let dt = t - self.start;
        if let Some(w) = self.mods.as_ref().and_then(|m| m.way.as_ref()) {
            return self.src_start + self.rate * w.held(dt.max(0.0));
        }
        match &self.mods {
            Some(m) if m.scratch.active() => {
                let pos = self.src_start + m.scratch.offset(dt, m.unit) * self.rate;
                let (lo, hi) = (self.src_lo, self.src_hi.min(self.src_lo + 1e7));
                // a scratch past the part's edge wraps or bounces like the sound; else it holds
                let p = crate::daw::voicemod::fold(pos * 1000.0, lo * 1000.0, hi * 1000.0, m.scratch.edge).map(|p| p / 1000.0);
                p.unwrap_or(pos).clamp(self.src_lo, self.src_hi)
            }
            m => {
                // each wave shows the picture from the start again
                let from = m.as_ref().map_or(0.0, |m| m.waves[..m.waves.partition_point(|w| *w <= dt)].last().copied().unwrap_or(0.0));
                (self.src_start + (dt - from) * self.rate).clamp(self.src_lo, self.src_hi)
            }
        }
    }
    /// The vibrato's LFO (-1..1) at song time `t`, 0 without one.
    pub fn vibrato(&self, t: f64) -> f64 {
        self.mods.as_ref().map(|m| m.vibrato.lfo(t - self.start + m.from, m.spb)).unwrap_or(0.0)
    }
    /// The scratch's playback rate at song time `t` (1 = normal), and how far it has moved.
    pub fn scratch(&self, t: f64) -> Option<(f64, f64)> {
        let m = self.mods.as_ref().filter(|m| m.scratch.active())?;
        let dt = t - self.start + m.from;
        Some((m.scratch.rate(dt, m.unit), m.scratch.offset(dt, m.unit)))
    }
}

#[derive(Clone, Debug)]
pub struct Layer {
    pub track: u64,
    pub fit: Fit,
    pub end: NoteEnd,
    pub fx: Vec<VideoFx>,
    pub sources: Vec<PathBuf>,
    /// Sorted by start (shared: `VideoSnap::at` copies layers every frame).
    pub events: Arc<Vec<Event>>,
    /// Per voice (from 1): indices into `events`, sorted by start.
    pub voices: Arc<Vec<Vec<usize>>>,
    /// Smart note ends: rests up to this long (seconds) are held.
    pub hold_gap: f64,
}

impl Layer {
    /// The event showing at `t` and the song time to take its frame from, or None when
    /// the cell is empty.
    pub fn active(&self, t: f64) -> Option<(&Event, f64)> {
        let n = self.events.partition_point(|e| e.start <= t);
        let e = self.events.get(n.checked_sub(1)?)?;
        // a shorter note ended inside a longer one that still sounds: show the long one
        if t >= e.end {
            if let Some(h) = self.events[..n].iter().rev().take(64).find(|h| h.end > t) {
                return Some((h, t));
            }
        }
        self.after(e, t, self.events.get(n).map(|x| x.start))
    }

    /// Like `active`, for the notes of one voice (0: all notes).
    pub fn active_voice(&self, t: f64, voice: u32) -> Option<(&Event, f64)> {
        if voice == 0 {
            return self.active(t);
        }
        let list = self.voices.get(voice as usize - 1)?;
        let n = list.partition_point(|&i| self.events[i].start <= t);
        let e = &self.events[*list.get(n.checked_sub(1)?)?];
        self.after(e, t, list.get(n).map(|&i| self.events[i].start))
    }

    /// What `e` shows at `t` (the next note starts at `next`).
    fn after<'a>(&self, e: &'a Event, t: f64, next: Option<f64>) -> Option<(&'a Event, f64)> {
        if t < e.end {
            return Some((e, t));
        }
        // after the track's last note there is nothing to bridge to: never hold (even when
        // every rest of the track is short and `hold_gap` is unlimited)
        let short = || next.is_some_and(|n| n - e.end <= self.hold_gap);
        match self.end {
            NoteEnd::Hold => Some((e, e.end)),
            NoteEnd::Play => Some((e, t)),
            // (a picture that follows the envelope stays for the release)
            NoteEnd::Hide => e.fading(t).then_some((e, t)),
            NoteEnd::Smart => (short() || e.fading(t)).then_some((e, e.end)),
            NoteEnd::SmartPlay => (short() || e.fading(t)).then_some((e, t)),
        }
    }
}

/// Group notes starting together into chords, order each chord so the note it shows is
/// drawn (the last to start; the others start with it), and number the events for the flips
/// and rhythm looks: per chord (the shown note's key counts for pitch changes) or per note.
/// `events` are sorted by start, then key.
pub fn number_chords(events: &mut [Event], ch: &super::model::Chords, flip: impl Fn(u32, &Event) -> (bool, bool)) {
    use super::model::ChordShow;
    let win = (ch.window_ms.max(0.0) as f64 / 1000.0).max(1e-9);
    let (mut prev, mut steps, mut index) = (None::<u8>, [0u32; 2], 0u32);
    let mut i = 0;
    while i < events.len() {
        let mut j = i + 1;
        while j < events.len() && events[j].start - events[i].start < win {
            j += 1;
        }
        let chord = &mut events[i..j];
        if chord.len() > 1 && ch.show != ChordShow::Last {
            // the shown note last, everyone starting with the first
            let t0 = chord[0].start;
            let key = |e: &Event| -> (i32, i32) {
                match ch.show {
                    ChordShow::Top => (e.key as i32, 0),
                    ChordShow::Bottom => (-(e.key as i32), 0),
                    _ => (e.vel as i32, e.key as i32),
                }
            };
            chord.sort_by_key(key);
            for e in chord.iter_mut() {
                e.start = t0;
            }
        }
        let per_chord = ch.step_per_chord;
        for (k, e) in chord.iter_mut().enumerate() {
            let last = k + 1 == j - i;
            if per_chord && !last {
                continue;
            }
            match prev {
                Some(p) if p != e.key => steps[0] += 1,
                Some(_) => steps[1] += 1,
                None => {}
            }
            prev = Some(e.key);
            if !per_chord {
                e.index = index;
                e.steps = steps;
                index += 1;
            }
        }
        if per_chord {
            for e in chord.iter_mut() {
                e.index = index;
                e.steps = steps;
            }
            index += 1;
        }
        for e in chord.iter_mut() {
            e.flip = flip(e.index, e);
        }
        i = j;
    }
}

/// Give overlapping events their voices: each takes the lowest voice that is free when it
/// starts (events sorted by start, then key). Returns the events of each voice.
pub fn assign_voices(events: &mut [Event]) -> Vec<Vec<usize>> {
    let mut busy: Vec<f64> = Vec::new();
    let mut voices: Vec<Vec<usize>> = Vec::new();
    // by start, then key (a chord's draw order may differ: voice 1 is still its lowest note)
    let mut order: Vec<usize> = (0..events.len()).collect();
    order.sort_by(|&a, &b| events[a].start.total_cmp(&events[b].start).then(events[a].key.cmp(&events[b].key)));
    for i in order {
        let e = &mut events[i];
        let k = match busy.iter().position(|end| *end <= e.start + 1e-9) {
            Some(k) => k,
            None => {
                busy.push(0.0);
                voices.push(Vec::new());
                busy.len() - 1
            }
        };
        busy[k] = e.end;
        e.voice = k as u32 + 1;
        voices[k].push(i);
    }
    voices
}

/// Split held notes into steps of `step` seconds on the song's grid: each step shows one
/// of the notes sounding then (chosen by `mode`), restarted like a retriggered sample.
pub fn arpeggiate(events: &[Event], mode: Arp, step: f64) -> Vec<Event> {
    let mut out = Vec::new();
    let Some(first) = events.first() else { return out };
    let end = events.iter().map(|e| e.end).fold(0.0, f64::max);
    let mut k = (first.start / step + 1e-9).floor() as u64;
    loop {
        let t0 = k as f64 * step;
        if t0 >= end {
            break;
        }
        let t1 = t0 + step;
        // notes sounding in this step (started before its end, not yet over)
        let mut held: Vec<&Event> = events.iter().filter(|e| e.start < t1 - 1e-9 && e.end > t0 + 1e-9).collect();
        if !held.is_empty() {
            held.sort_by_key(|e| e.key);
            let e = held[mode.pick(k, held.len())];
            let start = t0.max(e.start);
            out.push(Event { start, end: t1.min(e.end), ..e.clone() });
        }
        k += 1;
    }
    out
}

/// Rests between the merged events, in beats.
fn rests(events: &[Event], spb: f64) -> Vec<f64> {
    let mut out = Vec::new();
    let mut end = f64::NEG_INFINITY;
    for e in events {
        if end.is_finite() && e.start > end {
            out.push((e.start - end) / spb);
        }
        end = end.max(e.end);
    }
    out
}

#[derive(Clone, Copy, Debug)]
pub struct CueSnap {
    pub start: f64,
    pub len: f64,
    pub scene: usize,
    pub transition: Transition,
    pub ease: Ease,
}

#[derive(Clone, Debug)]
pub struct VideoSnap {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Never empty: an automatic grid stands in when the project has no scenes.
    pub scenes: Vec<Scene>,
    pub cues: Vec<CueSnap>,
    pub layers: Vec<Layer>,
    pub end_secs: f64,
    /// Seconds per beat at the start (trail delays and drifts, in beats, use it).
    pub spb: f64,
    /// The tempo map (song seconds <-> beats).
    pub tempo: Arc<crate::daw::tempo::Tempo>,
    /// Automation of video effect parameters.
    pub auto: Option<Arc<VideoAuto>>,
    /// Motion blur: (frames averaged, seconds they span).
    pub blur: (u32, f64),
    /// The Video mode's timeline, if there is one (the scenes then show where it says).
    pub film: Option<Arc<super::film::FilmSnap>>,
    /// The song's sound, for effects that draw it (put in by who has it).
    pub sound: Option<Arc<super::sound::SongSound>>,
}

/// Automated video effect parameters: lanes and modulators routed to them.
#[derive(Debug)]
pub struct VideoAuto {
    pub snap: crate::daw::automation::AutoSnap,
    /// (layer, effect index, parameter, target index in `snap`)
    pub links: Vec<(usize, usize, usize, usize)>,
}

impl VideoAuto {
    fn build(p: &Project, layers: &[Layer]) -> Option<Arc<Self>> {
        use crate::daw::automation::{AutoSnap, Target};
        let snap = AutoSnap::build(&p.automation, p.automation.out.0.clone(), |t| p.target_base(t), |t| t.is_video());
        let mut links = Vec::new();
        for (ti, t) in snap.targets.iter().enumerate() {
            let Target::VideoFx { track, fx, param } = t.target else { continue };
            let Some(li) = layers.iter().position(|l| l.track == track) else { continue };
            let Some(fi) = layers[li].fx.iter().position(|f| f.id == fx) else { continue };
            links.push((li, fi, param as usize, ti));
        }
        (!links.is_empty()).then(|| Arc::new(Self { snap, links }))
    }

    /// Each modulator's output at song time `t` (note modulators replay the notes so far).
    fn mods(&self, layers: &[Layer], t: f64, tempo: &crate::daw::tempo::Tempo) -> Vec<f32> {
        use crate::daw::automation::{note_event, NoteState};
        let beat = tempo.beat(t);
        let bpm = tempo.bpm(beat);
        self.snap
            .lfos
            .iter()
            .zip(&self.snap.sources)
            .map(|(l, src)| match src {
                None => l.output(&NoteState::default(), beat, t, t, bpm).1,
                Some(tracks) => {
                    let mut evs: Vec<(f64, bool, u8, u8)> = Vec::new();
                    for layer in layers.iter().filter(|x| tracks.is_empty() || tracks.contains(&x.track)) {
                        let n = layer.events.partition_point(|e| e.start <= t);
                        for e in &layer.events[..n] {
                            evs.push((e.start, true, e.key, e.vel));
                            if e.end <= t {
                                evs.push((e.end, false, e.key, e.vel));
                            }
                        }
                    }
                    // offs before ons at the same time (a note ending as the next starts)
                    evs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                    let mut n = NoteState::default();
                    for (time, on, key, vel) in evs {
                        note_event(l, &mut n, time, on, key, vel);
                    }
                    l.output(&n, beat, t, t, bpm).1
                }
            })
            .collect()
    }
}

impl VideoSnap {
    /// The snapshot at song time `t`: with automated video effect parameters set (a cheap
    /// copy), or itself when nothing is automated.
    pub fn at(&self, t: f64) -> Cow<'_, VideoSnap> {
        let Some(a) = &self.auto else { return Cow::Borrowed(self) };
        let mods = a.mods(&self.layers, t, &self.tempo);
        let beat = self.tempo.beat(t);
        let mut s = self.clone();
        for &(li, fi, pi, ti) in &a.links {
            let f = &mut s.layers[li].fx[fi];
            let Some(d) = f.kind.params().get(pi) else { continue };
            let v = crate::plugins::builtin::from_norm(d, a.snap.value_with(ti, beat, &mods) as f64);
            if f.params.len() <= pi {
                f.params = (0..=pi).map(|i| f.p(i)).collect();
            }
            f.params[pi] = v;
        }
        Cow::Owned(s)
    }

    pub fn layer(&self, track: u64) -> Option<&Layer> {
        self.layers.iter().find(|l| l.track == track)
    }

    /// Every video file used.
    pub fn paths(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.layers.iter().flat_map(|l| l.sources.iter().cloned()).collect();
        if let Some(f) = &self.film {
            f.each(false, &mut |i, _| {
                if let super::film::Pic::Own(l) | super::film::Pic::Space(l, _) = &i.pic {
                    v.extend(l.sources.iter().cloned());
                }
            });
        }
        v.sort();
        v.dedup();
        v
    }

    pub fn build(p: &Project) -> Self {
        // a clip's own video effects, shared by its events
        let clip_fx = |c: &crate::daw::project::Clip| if c.video_fx.iter().any(|f| f.enabled) { Some(Arc::new(c.video_fx.clone())) } else { None };
        let spb = 60.0 / p.bpm.max(1.0);
        let tempo = Arc::new(p.tempo());
        let tm = &*tempo;
        let versions = p.versions();
        let any_solo = p.tracks.iter().any(|t| t.solo);
        let mut layers = Vec::new();
        for t in &p.tracks {
            let v = &t.video;
            if !v.enabled || t.mute || (any_solo && !t.solo) {
                continue;
            }
            let mut sources: Vec<PathBuf> = Vec::new();
            let mut events = Vec::new();
            match t.kind {
                TrackKind::Instrument => {
                    // every instrument layer sends its own video, for the notes in its key range
                    for slot in t.instruments.iter().filter(|s| s.enabled) {
                        // the main sampler, then its sub-samplers: each sends its own video
                        let nsubs = slot.sampler().map(|s| s.subs.len()).unwrap_or(0);
                        // the sub-sampler a note plays (one without a sample: the main one)
                        let unit_of = |n: &crate::daw::project::Note| match slot.sampler().and_then(|s| s.unit(n.sub as usize)) {
                            Some(u) if n.sub > 0 && u.sample.is_some() => n.sub as usize,
                            _ => 0,
                        };
                        for unit in 0..=nsubs {
                            let video = if unit == 0 { slot.video.as_ref() } else { slot.sampler().and_then(|s| s.subs.get(unit - 1)).and_then(|u| u.video.as_ref()) };
                            let Some(src) = video else { continue };
                            let si = match sources.iter().position(|x| x == src) {
                                Some(i) => i,
                                None => {
                                    sources.push(src.clone());
                                    sources.len() - 1
                                }
                            };
                            // a sampler gives the pitch mapping and the sample region; any other
                            // instrument plays the video from its start, at C5 = normal speed
                            let sm = slot.sampler().and_then(|s| s.unit(unit));
                            let dur = sm.and_then(|sm| sm.sample.as_ref()).map(|b| b.len() as f64 / b.sample_rate.max(1) as f64);
                            let follow = match v.speed {
                                Speed::Auto => sm.is_some_and(|sm| sm.settings.keytrack && sm.settings.pitch.algo == PitchAlgo::Resample),
                                Speed::Normal => false,
                                Speed::FollowPitch => true,
                                Speed::Still => false,
                            };
                            // events of notes that may carry on where the last one was: (event, the note's end)
                            let mut legato: Vec<(usize, f64)> = Vec::new();
                            for c in t.clips.iter().filter(|c| !c.muted) {
                                if !c.is_midi() {
                                    continue;
                                }
                                let notes = crate::daw::trigger::versioned(c, versions.get(&t.id)).played_notes();
                                let cfx = clip_fx(c);
                                for n in notes.iter().filter(|n| !n.slide && n.start < c.len && n.key >= slot.key_lo && n.key <= slot.key_hi && unit_of(n) == unit) {
                                    let start = tm.secs(c.start + n.start);
                                    let end = tm.secs(c.start + (n.start + n.len).min(c.len));
                                    let mut e = Event { start, end, index: 0, steps: [0, 0], key: n.key, vel: n.vel, source: si, src_start: v.offset, rate: 1.0, src_lo: 0.0, src_hi: f64::MAX, flip: (false, false), own_flip: c.flip, voice: 1, mods: None, fx: cfx.clone(), shade: Shade { level: v.opacity.of(n.vel), env: sm.filter(|_| v.opacity.envelope).map(|sm| NoteEnv::of(&sm.settings)) } };
                                    if follow {
                                        let semis = match sm {
                                            Some(sm) => n.key as f64 + slot.transpose as f64 + sm.settings.transpose as f64 + sm.settings.fine_cents / 100.0 - sm.settings.root,
                                            None => n.key as f64 + slot.transpose as f64 - 60.0,
                                        };
                                        e.rate = 2f64.powf(semis / 12.0);
                                    }
                                    // a stretched sample: its picture is slower or faster by as much
                                    if let (true, Some(dur), Some(sm)) = (matches!(v.speed, Speed::Auto | Speed::FollowPitch), dur, sm) {
                                        let st = &sm.settings;
                                        let whole = dur * (st.end - st.start).abs();
                                        let (fa, fb) = st.syllable_span(n.syl);
                                        let spb = 60.0 / tm.bpm(c.start + n.start).max(1.0);
                                        if let Some(f) = st.stretch.fixed() {
                                            e.rate /= f;
                                        } else if let Some(f) = st.stretch.factor(end - start, spb, (fb - fa) * (1.0 - n.syl_off.clamp(0.0, 1.0) as f64) * whole, whole) {
                                            // (made to the length whatever the key)
                                            e.rate = if st.pitch.algo == PitchAlgo::Resample { 1.0 } else { e.rate } / f;
                                        }
                                    }
                                    if let (true, Some(dur), Some(sm)) = (v.sync_sampler, dur, sm) {
                                        let st = &sm.settings;
                                        let (a, b) = (dur * st.start.min(st.end), dur * st.start.max(st.end));
                                        // the note's syllable, as 0..1 of the played region (reversed with it)
                                        let (fa, fb) = st.syllable_span(n.syl);
                                        let f0 = fa + n.syl_off.clamp(0.0, 1.0) as f64 * (fb - fa);
                                        let file = |x: f64| if st.reverse { b - x * (b - a) } else { a + x * (b - a) } + v.offset;
                                        e.src_lo = file(fa).min(file(fb));
                                        e.src_hi = file(fa).max(file(fb));
                                        e.src_start = file(f0);
                                        if st.reverse {
                                            e.rate = -e.rate;
                                        }
                                        if st.one_shot && e.rate != 0.0 && !st.scratch.active() && !st.osc.on {
                                            e.end = end.max(start + (fb - f0) * (b - a) / e.rate.abs());
                                        }
                                    }
                                    if let Some(sm) = sm.filter(|sm| sm.settings.vibrato.active() || sm.settings.scratch.active()) {
                                        let spb = tm.dur(c.start + n.start, c.start + n.start + 1.0);
                                        let st = &sm.settings;
                                        let m = VoiceMods { vibrato: st.vibrato.clone(), scratch: st.scratch.clone(), spb, unit: st.scratch.unit(end - start, spb), way: None, from: 0.0, waves: Vec::new() };
                                        // a scratch that starts backwards starts from the far end (as the sampler does)
                                        if m.scratch.active() && m.scratch.rate(0.0, m.unit) < 0.0 && e.src_hi < 1e9 {
                                            e.src_start = e.src_lo + e.src_hi - e.src_start;
                                        }
                                        e.mods = Some(Arc::new(m));
                                    }
                                    if let Some(osc) = sm.map(|sm| &sm.settings.osc).filter(|o| o.on) {
                                        // too fast to see: the first frame
                                        let mut at = Vec::new();
                                        let up = osc.semis() + slot.transpose as f64;
                                        let len = n.len.min(c.len - n.start);
                                        if 440.0 * 2f64.powf((n.pitch() + up - 69.0) / 12.0) < SEEN_HZ {
                                            let clock = Clock { tempo: &tm, zero: c.start };
                                            at = waves(&Note { len, ..n.clone() }, &notes, up, 440.0, clock, 20_000).unwrap_or_default();
                                            at.iter_mut().for_each(|b| *b = tm.secs(c.start + n.start + *b) - start);
                                        }
                                        if at.is_empty() {
                                            e.rate = 0.0;
                                        }
                                        let mut m = e.mods.take().map_or_else(VoiceMods::none, |m| (*m).clone());
                                        m.scratch.on = false;
                                        m.waves = at;
                                        e.mods = Some(Arc::new(m));
                                    }
                                    if v.speed == Speed::Still {
                                        e.rate = 0.0;
                                        e.mods = None;
                                    }
                                    if sm.is_some_and(|s| s.settings.mono && s.settings.legato && !s.settings.scratch.active()) {
                                        legato.push((events.len(), if n.syl == 0 && n.syl_off <= 0.0 { end } else { -end }));
                                    }
                                    events.push(e);
                                }
                            }
                            // legato: an overlapping note shows the picture on from where it was
                            // (one that picks a syllable starts there: its end is negative here)
                            legato.sort_by(|a, b| events[a.0].start.total_cmp(&events[b.0].start));
                            for w in legato.windows(2) {
                                let ((p, p_end), (i, i_end)) = (w[0], w[1]);
                                let at = events[i].start;
                                if i_end > 0.0 && p_end.abs() > at + 1e-6 && at > events[p].start {
                                    if v.sync_sampler {
                                        events[i].src_start = events[p].src_time(at);
                                    }
                                    // (its envelope goes on as well)
                                    let into = events[p].shade.env.map_or(0.0, |e| e.from + at - events[p].start);
                                    if let Some(e) = &mut events[i].shade.env {
                                        e.from = into;
                                    }
                                }
                            }
                        }
                    }
                }
                TrackKind::Audio | TrackKind::Group => {
                    for c in t.clips.iter().filter(|c| !c.muted) {
                        let ClipData::Audio(a) = &c.data else { continue };
                        let Some(path) = &a.video else { continue };
                        let si = match sources.iter().position(|s| s == path) {
                            Some(i) => i,
                            None => {
                                sources.push(path.clone());
                                sources.len() - 1
                            }
                        };
                        let way = a.way(c.start, c.end(), &tm);
                        let from = if way.is_some() { 0.0 } else { a.offset as f64 / a.buf.sample_rate.max(1) as f64 };
                        let off = a.video_at.time(from) + v.offset;
                        let mods = way.map(|w| {
                            let spb = 60.0 / tm.bpm(c.start).max(1.0);
                            let whole = if a.moves.whole > 0.0 { a.moves.whole } else { tm.dur(c.start, c.end()) };
                            Arc::new(VoiceMods { vibrato: a.moves.vibrato.clone(), scratch: a.moves.scratch.clone(), spb, unit: a.moves.scratch.unit(whole, spb), way: Some(w), from: a.moves.from, waves: Vec::new() })
                        });
                        // the clip's fades fade its picture too (after its own effects)
                        let mut fx = clip_fx(c);
                        if a.fade_in.len > 0.0 || a.fade_out.len > 0.0 {
                            let ms = |from: f64, to: f64| (tm.dur(from, to) * 1000.0) as f32;
                            let mut fade = super::fx::VideoFx::new(super::fx::VideoFxType::NoteFade);
                            fade.params = vec![ms(c.start, c.start + a.fade_in.len.max(0.0)), ms(c.end() - a.fade_out.len.max(0.0), c.end())];
                            let mut list = fx.map(|f| (*f).clone()).unwrap_or_default();
                            list.push(fade);
                            fx = Some(Arc::new(list));
                        }
                        events.push(Event { start: tm.secs(c.start), end: tm.secs(c.end()), index: 0, steps: [0, 0], key: 60, vel: 100, source: si, src_start: off, rate: a.video_at.rate(), src_lo: 0.0, src_hi: f64::MAX, flip: (false, false), own_flip: c.flip, voice: 1, mods, fx, shade: Shade::default() });
                    }
                }
            }
            if events.is_empty() {
                continue;
            }
            events.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
            if v.arp != Arp::Off {
                events = arpeggiate(&events, v.arp, v.arp_rate.max(1.0 / 64.0) * spb);
            }
            let root = t.instruments.iter().find_map(|s| s.sampler()).map(|s| s.settings.root).unwrap_or(60.0);
            let bpb = p.beats_per_bar.max(1) as f64;
            number_chords(&mut events, &v.chords, |i, e| e.own_flip.unwrap_or(v.flip).flips(i, e.key, root, tm.beat(e.start), bpb));
            let voices = assign_voices(&mut events);
            let hold_gap = phrase_gap(rests(&events, spb)) * spb;
            layers.push(Layer { track: t.id, fit: v.fit, end: v.end, fx: v.fx.clone(), sources, events: Arc::new(events), voices: Arc::new(voices), hold_gap });
        }
        let vs = &p.video;
        let scenes = if vs.scenes.is_empty() { vec![Scene::auto(0, "Auto", &layers.iter().map(|l| l.track).collect::<Vec<_>>())] } else { vs.scenes.clone() };
        let mut cues: Vec<CueSnap> = vs
            .cues
            .iter()
            .filter_map(|c| {
                // a lead-in starts its length before the beat and lands on it
                let from = if c.lead && c.transition != Transition::Cut { (c.beat - c.len.max(0.0)).max(0.0) } else { c.beat };
                let to = if c.lead { c.beat } else { c.beat + c.len.max(0.0) };
                Some(CueSnap { start: tm.secs(from), len: tm.dur(from, to), scene: scenes.iter().position(|s| s.id == c.scene)?, transition: c.transition, ease: c.ease })
            })
            .collect();
        cues.sort_by(|a, b| a.start.total_cmp(&b.start));
        let auto = VideoAuto::build(p, &layers);
        VideoSnap { width: vs.width.max(16), height: vs.height.max(16), fps: vs.fps.clamp(1, 120), scenes, cues, layers, end_secs: tm.secs(p.song_end()), spb, tempo: tempo.clone(), auto, blur: (vs.motion_blur.min(16), vs.shutter.clamp(0.0, 1.0) as f64 / vs.fps.clamp(1, 120) as f64), film: super::film::FilmSnap::build(&vs.film, tm, p), sound: None }
    }

    /// Scenes showing at `t`: (previous scene, current scene, transition, progress 0..1).
    /// Progress is 1 when no transition is running.
    pub fn scene_at(&self, t: f64) -> (usize, usize, Transition, f64) {
        let (a, b, tr, p, _) = self.transition_at(t);
        (a, b, tr, p)
    }

    /// `scene_at` and the cue's easing.
    pub fn transition_at(&self, t: f64) -> (usize, usize, Transition, f64, Ease) {
        let n = self.cues.partition_point(|c| c.start <= t);
        let Some(i) = n.checked_sub(1) else { return (0, 0, Transition::Cut, 1.0, Ease::Auto) };
        let c = self.cues[i];
        let prev = if i == 0 { 0 } else { self.cues[i - 1].scene };
        let p = if c.len <= 0.0 { 1.0 } else { ((t - c.start) / c.len).clamp(0.0, 1.0) };
        (prev, c.scene, c.transition, p, c.ease)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::{Clip, Note};

    fn project() -> (Project, u64) {
        let mut p = Project { bpm: 120.0, ..Default::default() };
        let t = p.add_track(TrackKind::Instrument, "A");
        let tr = p.track_mut(t).unwrap();
        tr.instruments[0].video = Some("a.mp4".into());
        let sm = tr.instruments[0].sampler_mut().unwrap();
        sm.sample = Some(std::sync::Arc::new(crate::audio::AudioBuf { channels: vec![vec![0.0; 48_000]], sample_rate: 48_000 }));
        tr.video.flip = FlipMode::AlternateH;
        let notes = vec![
            Note { start: 0.0, len: 1.0, key: 60, vel: 100, selected: false, slide: false, ..Default::default() },
            Note { start: 2.0, len: 0.5, key: 72, vel: 100, selected: false, slide: false, ..Default::default() },
        ];
        tr.clips.push(Clip { id: 99, name: "c".into(), start: 4.0, len: 4.0, data: ClipData::Midi(notes), muted: false, pattern: 0, ..Default::default() });
        (p, t)
    }

    /// A stretched sample slows its picture by as much; legato carries the picture on.
    #[test]
    fn stretch_and_legato_reach_the_video() {
        use crate::daw::voicing::StretchMode;
        let (mut p, t) = project();
        let set = |p: &mut Project, f: &dyn Fn(&mut crate::daw::sampler::SamplerSettings)| f(&mut p.track_mut(t).unwrap().instruments[0].sampler_mut().unwrap().settings);
        let ev = |p: &Project| VideoSnap::build(p).layer(t).unwrap().events.to_vec();
        // the notes last 0.5 and 0.25 s, the sample 1 s: both keys show all of it
        set(&mut p, &|s| s.stretch.mode = StretchMode::Note);
        assert_eq!(ev(&p).iter().map(|e| e.rate).collect::<Vec<_>>(), vec![2.0, 4.0]);
        set(&mut p, &|s| {
            s.stretch.mode = StretchMode::Amount;
            s.stretch.amount = 2.0;
        });
        // resampled keys follow the pitch too: an octave up is twice as fast
        assert_eq!(ev(&p).iter().map(|e| e.rate).collect::<Vec<_>>(), vec![0.5, 1.0]);
        set(&mut p, &|s| {
            s.stretch.mode = StretchMode::Beats;
            s.stretch.beats = 4.0;
            s.reverse = true;
        });
        assert_eq!(ev(&p)[0].rate, -0.5);
        set(&mut p, &|s| {
            *s = Default::default();
            (s.mono, s.legato) = (true, true);
        });
        if let ClipData::Midi(n) = &mut p.track_mut(t).unwrap().clips[0].data {
            n[1].start = 0.5;
        }
        let e = ev(&p);
        assert!((e[1].src_start - 0.25).abs() < 1e-9, "{}", e[1].src_start);
        set(&mut p, &|s| s.legato = false);
        assert_eq!(ev(&p)[1].src_start, 0.0);
    }

    /// An audio clip's fades reach its picture: a note fade as long as each, in seconds.
    #[test]
    fn audio_clip_fades_fade_the_picture() {
        use crate::daw::project::{AudioClip, Fade};
        let mut p = Project { bpm: 120.0, ..Default::default() };
        let t = p.add_track(TrackKind::Audio, "A");
        let buf = std::sync::Arc::new(crate::audio::AudioBuf { channels: vec![vec![0.0; 48_000 * 4]], sample_rate: 48_000 });
        let clip = |fin: f64, fout: f64| Clip {
            id: 7,
            start: 2.0,
            len: 4.0,
            data: ClipData::Audio(AudioClip { buf: buf.clone(), offset: 0, gain: 1.0, path: None, video: Some("a.mp4".into()), moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Fade { len: fin, curve: 0.0 }, fade_out: Fade { len: fout, curve: 0.0 } }),
            ..Default::default()
        };
        p.track_mut(t).unwrap().clips.push(clip(0.0, 0.0));
        let s = VideoSnap::build(&p);
        assert!(s.layer(t).unwrap().events[0].fx.is_none(), "no fades, no effect");
        p.track_mut(t).unwrap().clips[0] = clip(1.0, 0.5);
        let s = VideoSnap::build(&p);
        let fx = s.layer(t).unwrap().events[0].fx.clone().unwrap();
        assert_eq!(fx.len(), 1);
        assert_eq!(fx[0].kind, crate::video::fx::VideoFxType::NoteFade);
        // a beat is half a second at 120 BPM
        assert_eq!(fx[0].params, vec![500.0, 250.0]);
    }

    /// A clip can flip its own way, or not at all; its neighbours follow the track as before.
    #[test]
    fn clips_flip_their_own_way() {
        use crate::daw::project::AudioClip;
        use crate::video::model::FlipMode;
        let mut p = Project::default();
        let t = p.add_track(TrackKind::Audio, "A");
        let buf = std::sync::Arc::new(crate::audio::AudioBuf { channels: vec![vec![0.0; 48_000]], sample_rate: 48_000 });
        for k in 0..4 {
            let a = AudioClip { buf: buf.clone(), offset: 0, gain: 1.0, path: None, video: Some("a.mp4".into()), moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() };
            p.track_mut(t).unwrap().clips.push(Clip { id: 10 + k, start: k as f64 * 2.0, len: 1.0, data: ClipData::Audio(a), ..Default::default() });
        }
        let flips = |p: &Project| VideoSnap::build(p).layer(t).unwrap().events.iter().map(|e| e.flip).collect::<Vec<_>>();
        let (no, h, v) = ((false, false), (true, false), (false, true));
        p.track_mut(t).unwrap().video.flip = FlipMode::Off;
        p.clip_mut(11).unwrap().flip = Some(FlipMode::AlwaysH);
        assert_eq!(flips(&p), [no, h, no, no], "only that one");
        p.track_mut(t).unwrap().video.flip = FlipMode::AlternateH;
        p.clip_mut(11).unwrap().flip = Some(FlipMode::Off);
        p.clip_mut(12).unwrap().flip = Some(FlipMode::AlwaysV);
        assert_eq!(flips(&p), [no, no, v, h]);
        // notes: every note of the clip, or by turns
        let mut p = Project::default();
        let i = p.add_track(TrackKind::Instrument, "I");
        p.track_mut(i).unwrap().instruments[0].video = Some("b.mp4".into());
        p.track_mut(i).unwrap().video.flip = FlipMode::Off;
        let notes = (0..3).map(|k| crate::daw::project::Note { start: k as f64, len: 0.5, key: 60, vel: 100, ..Default::default() }).collect();
        p.track_mut(i).unwrap().clips.push(Clip { id: 20, len: 4.0, data: ClipData::Midi(notes), ..Default::default() });
        for (f, want) in [(None, [no; 3]), (Some(FlipMode::AlwaysBoth), [(true, true); 3]), (Some(FlipMode::AlternateV), [no, v, no])] {
            p.clip_mut(20).unwrap().flip = f;
            let got: Vec<_> = VideoSnap::build(&p).layer(i).unwrap().events.iter().map(|e| e.flip).collect();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn events_and_note_end() {
        let (mut p, t) = project();
        let s = VideoSnap::build(&p);
        let l = s.layer(t).unwrap();
        // beats 4 and 6 at 120 BPM
        assert_eq!(l.events.iter().map(|e| (e.start, e.end, e.flip.0)).collect::<Vec<_>>(), vec![(2.0, 2.5, false), (3.0, 3.25, true)]);
        assert!(l.active(1.9).is_none());
        assert_eq!(l.active(2.2).map(|(e, at)| (e.index, at)), Some((0, 2.2)));
        // after the note: frozen at its end
        assert_eq!(l.active(2.8).map(|(e, at)| (e.index, at)), Some((0, 2.5)));
        p.track_mut(t).unwrap().video.end = NoteEnd::Hide;
        assert!(VideoSnap::build(&p).layer(t).unwrap().active(2.8).is_none());
        p.track_mut(t).unwrap().video.end = NoteEnd::Play;
        assert_eq!(VideoSnap::build(&p).layer(t).unwrap().active(2.8).map(|(_, at)| at), Some(2.8));
        // video-only tracks (no sound) still show
        p.track_mut(t).unwrap().video_only = true;
        assert!(VideoSnap::build(&p).layer(t).is_some());
        // muted tracks show nothing
        p.track_mut(t).unwrap().mute = true;
        assert!(VideoSnap::build(&p).layer(t).is_none());
    }

    /// A note's syllable picks the part of the video it shows (reversed with the sampler), and
    /// a scratch reaches the video.
    #[test]
    fn syllables_and_scratch_in_video() {
        let (mut p, t) = project();
        let st = &mut p.track_mut(t).unwrap().instruments[0].sampler_mut().unwrap().settings;
        st.syllables = crate::daw::voicemod::split_at(&[0.25, 0.5], &[]);
        if let ClipData::Midi(ns) = &mut p.track_mut(t).unwrap().clips[0].data {
            ns[0].syl = 2;
            ns[1].syl = 3;
            ns[1].syl_off = 0.5;
        }
        let s = VideoSnap::build(&p);
        let e = &s.layer(t).unwrap().events;
        // the sample is a second long: syllable 2 is 0.25..0.5 s, syllable 3 starts at 0.5
        assert_eq!((e[0].src_start, e[0].src_lo, e[0].src_hi), (0.25, 0.25, 0.5));
        assert_eq!((e[1].src_start, e[1].src_lo, e[1].src_hi), (0.75, 0.5, 1.0));
        assert!(e[0].mods.is_none());
        let st = &mut p.track_mut(t).unwrap().instruments[0].sampler_mut().unwrap().settings;
        st.reverse = true;
        st.scratch.on = true;
        st.scratch.points = vec![(0.0, -1.0)];
        let s = VideoSnap::build(&p);
        let e = &s.layer(t).unwrap().events;
        // reversed, syllable 2 is still 0.25..0.5 s of the file; reversed playback starts at its
        // end, and the backwards scratch turns that round again: forwards from 0.25
        assert_eq!((e[0].src_lo, e[0].src_hi), (0.25, 0.5));
        assert_eq!(e[0].src_start, 0.25);
        assert!((e[0].src_time(e[0].start + 0.1) - 0.35).abs() < 1e-9, "{}", e[0].src_time(e[0].start + 0.1));
    }

    #[test]
    fn scenes_and_cues() {
        let (mut p, t) = project();
        // no scenes: an automatic one
        let s = VideoSnap::build(&p);
        assert_eq!(s.scenes.len(), 1);
        assert_eq!(s.scenes[0].grid.slots[0].track, t);
        let a = p.video.new_id();
        let b = p.video.new_id();
        p.video.scenes.push(Scene::auto(a, "A", &[t]));
        p.video.scenes.push(Scene { id: b, name: "B".into(), grid: Grid { cols: 2, rows: 2, gap: 0.1, gap_each: true, sub: 1, slots: vec![] }, bg: [0; 3], layers: vec![] });
        p.video.cues.push(Cue { id: 5, beat: 8.0, scene: b, transition: Transition::Crossfade, len: 2.0, ease: Default::default(), lead: false });
        let s = VideoSnap::build(&p);
        assert_eq!(s.scene_at(1.0), (0, 0, Transition::Cut, 1.0));
        // beat 8 = 4 s, two beats = 1 s
        let (from, to, tr, prog) = s.scene_at(4.5);
        assert_eq!((from, to, tr), (0, 1, Transition::Crossfade));
        assert!((prog - 0.5).abs() < 1e-9);
        assert_eq!(s.scene_at(9.0).3, 1.0);
        // a lead-in lands on the beat: half way at 3.5 s, done at 4 s
        p.video.cues[0].lead = true;
        let s = VideoSnap::build(&p);
        let (from, to, _, prog) = s.scene_at(3.5);
        assert_eq!((from, to), (0, 1));
        assert!((prog - 0.5).abs() < 1e-9, "{prog}");
        assert_eq!(s.scene_at(4.0).3, 1.0);
        assert_eq!(s.scene_at(2.9).1, 0, "before the lead-in, the old scene");
    }

    #[test]
    fn src_time_clamps_to_region() {
        let e = Event { start: 1.0, end: 2.0, index: 0, steps: [0, 0], key: 60, vel: 100, source: 0, src_start: 3.0, rate: -2.0, src_lo: 2.0, src_hi: 3.0, flip: (false, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Shade::default() };
        assert_eq!(e.src_time(1.25), 2.5);
        assert_eq!(e.src_time(1.9), 2.0);
    }

    /// An instrument without a sample (e.g. a plugin sampler) sends a video set by hand: it
    /// plays from the start, and following the pitch takes C5 as normal speed.
    #[test]
    fn video_on_an_instrument_without_sample() {
        let mut p = Project { bpm: 120.0, ..Default::default() };
        let t = p.add_track(TrackKind::Instrument, "Synth");
        let tr = p.track_mut(t).unwrap();
        tr.instruments[0].video = Some("v.mp4".into());
        tr.video.speed = Speed::FollowPitch;
        let notes = vec![Note { start: 0.0, len: 1.0, key: 72, vel: 100, selected: false, slide: false, ..Default::default() }];
        tr.clips.push(Clip { id: 7, name: "c".into(), start: 0.0, len: 4.0, data: ClipData::Midi(notes), muted: false, pattern: 0, ..Default::default() });
        let s = VideoSnap::build(&p);
        let l = s.layer(t).expect("layer");
        assert_eq!(l.sources, vec![std::path::PathBuf::from("v.mp4")]);
        assert_eq!(l.events.len(), 1);
        assert!((l.events[0].rate - 2.0).abs() < 1e-9 && l.events[0].src_start == 0.0);
        // a still picture: the first frame, whatever the time
        p.track_mut(t).unwrap().video.speed = Speed::Still;
        let s = VideoSnap::build(&p);
        let e = &s.layer(t).unwrap().events[0];
        assert_eq!((e.rate, e.src_time(0.4)), (0.0, 0.0));
        // and the events count pitch changes and same-pitch repeats
        let tr = p.track_mut(t).unwrap();
        if let ClipData::Midi(n) = &mut tr.clips[0].data {
            for (i, k) in [72u8, 72, 74, 74, 72].into_iter().enumerate().skip(1) {
                n.push(Note { start: i as f64 * 0.75, len: 0.5, key: k, vel: 100, ..Default::default() });
            }
        }
        let s = VideoSnap::build(&p);
        assert_eq!(s.layer(t).unwrap().events.iter().map(|e| e.steps).collect::<Vec<_>>(), vec![[0, 0], [0, 1], [1, 1], [1, 2], [2, 2]]);
    }


    /// The sampler as an oscillator: slow waves start the picture again, fast ones hold it.
    #[test]
    fn oscillator_waves_restart_the_picture() {
        let ev = |waves: Vec<f64>, rate: f64| Event { start: 1.0, end: 2.0, index: 0, steps: [0, 0], key: 60, vel: 100, source: 0, src_start: 3.0, rate, src_lo: 0.0, src_hi: 9.0, flip: (false, false), own_flip: None, voice: 1, mods: Some(Arc::new(VoiceMods { waves, ..VoiceMods::none() })), fx: None, shade: Shade::default() };
        let e = ev(vec![0.0, 0.25, 0.5], 1.0);
        for (t, want) in [(1.1, 3.1), (1.3, 3.05), (1.6, 3.1)] {
            assert!((e.src_time(t) - want).abs() < 1e-9, "{t}");
        }
        assert_eq!(ev(vec![], 0.0).src_time(1.7), 3.0);
    }

    /// Chords flip once, showing their top note (or bottom / loudest); per note they step on
    /// every note as before; voice 1 stays the lowest note.
    #[test]
    fn chords_flip_once() {
        use crate::video::model::{ChordShow, Chords, FlipMode};
        let ev = |start: f64, key: u8, vel: u8| Event { start, end: start + 0.5, index: 0, steps: [0, 0], key, vel, source: 0, src_start: 0.0, rate: 1.0, src_lo: 0.0, src_hi: 9.0, flip: (false, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Shade::default() };
        // three two-note chords, the second note 5 ms late
        let base: Vec<Event> = (0..3).flat_map(|c| [ev(c as f64, 60, 100), ev(c as f64 + 0.005, 67, 80)]).collect();
        let flip = |i: u32, _: &Event| FlipMode::AlternateH.flips(i, 60, 60.0, 0.0, 4.0);
        let shown = |evs: &[Event], t: f64| {
            let l = Layer { track: 1, fit: Default::default(), end: NoteEnd::Hide, fx: vec![], sources: vec![], events: Arc::new(evs.to_vec()), voices: Arc::new(vec![]), hold_gap: 0.0 };
            l.active(t).map(|(e, _)| (e.key, e.flip.0))
        };
        let mut evs = base.clone();
        number_chords(&mut evs, &Chords::default(), flip);
        assert_eq!([0.2, 1.2, 2.2].map(|t| shown(&evs, t)), [Some((67, false)), Some((67, true)), Some((67, false))], "top note, flipping every chord");
        let mut evs = base.clone();
        number_chords(&mut evs, &Chords { show: ChordShow::Bottom, ..Default::default() }, flip);
        assert_eq!(shown(&evs, 1.2), Some((60, true)));
        let mut evs = base.clone();
        number_chords(&mut evs, &Chords { show: ChordShow::Loudest, ..Default::default() }, flip);
        assert_eq!(shown(&evs, 0.2), Some((60, false)));
        // per note (the old way): the top note is always the second, so it never flips
        let mut evs = base.clone();
        number_chords(&mut evs, &Chords { step_per_chord: false, show: ChordShow::Last, ..Default::default() }, flip);
        assert_eq!([0.2, 1.2].map(|t| shown(&evs, t)), [Some((67, true)), Some((67, true))]);
        // voices: 1 is the lowest note, whatever the drawing order
        let mut evs = base.clone();
        number_chords(&mut evs, &Chords { show: ChordShow::Bottom, ..Default::default() }, flip);
        assign_voices(&mut evs);
        assert!(evs.iter().all(|e| e.voice == if e.key == 60 { 1 } else { 2 }));
    }

    /// A held chord turns into steps that walk its notes; a lone note retriggers each step.
    #[test]
    fn arpeggio_steps() {
        let ev = |start: f64, end: f64, key: u8| Event { start, end, index: 0, steps: [0, 0], key, vel: 100, source: 0, src_start: 0.0, rate: 1.0, src_lo: 0.0, src_hi: 9.0, flip: (false, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Shade::default() };
        let chord = vec![ev(0.0, 1.0, 60), ev(0.0, 1.0, 64), ev(0.0, 1.0, 67)];
        let up = arpeggiate(&chord, Arp::Up, 0.25);
        assert_eq!(up.iter().map(|e| (e.start, e.key)).collect::<Vec<_>>(), vec![(0.0, 60), (0.25, 64), (0.5, 67), (0.75, 60)]);
        assert!(up.iter().all(|e| (e.end - e.start - 0.25).abs() < 1e-9));
        let ud = arpeggiate(&chord, Arp::UpDown, 0.125);
        assert_eq!(ud.iter().map(|e| e.key).collect::<Vec<_>>(), vec![60, 64, 67, 64, 60, 64, 67, 64]);
        assert_eq!(arpeggiate(&chord, Arp::Down, 0.5).iter().map(|e| e.key).collect::<Vec<_>>(), vec![67, 64]);
        // a short note keeps its own end; rests stay empty
        let solo = arpeggiate(&[ev(0.1, 0.3, 60), ev(2.0, 2.5, 62)], Arp::Up, 0.25);
        assert_eq!(solo.iter().map(|e| (e.start, e.end)).collect::<Vec<_>>(), vec![(0.1, 0.25), (0.25, 0.3), (2.0, 2.25), (2.25, 2.5)]);
    }

    /// Velocity and the sampler's envelope set how see-through a note's picture is, the
    /// release after its end included; without them nothing changes.
    #[test]
    fn opacity_follows_velocity_and_envelope() {
        use crate::daw::project::InstKind;
        let mut p = Project { bpm: 60.0, ..Default::default() };
        let t = p.add_track(TrackKind::Instrument, "A");
        let tr = p.track_mut(t).unwrap();
        let mut slot = crate::daw::project::InstSlot::new(1, InstKind::Sampler(Default::default()));
        slot.video = Some("a.mp4".into());
        let st = &mut slot.sampler_mut().unwrap().settings;
        (st.attack_ms, st.hold_ms, st.decay_ms, st.sustain, st.release_ms) = (500.0, 250.0, 250.0, 0.5, 400.0);
        tr.instruments = vec![slot];
        let clip = |notes: Vec<Note>| Clip { id: 2, name: "a".into(), len: 16.0, data: ClipData::Midi(notes), ..Default::default() };
        let note = |start: f64, vel: u8| Note { start, len: 2.0, key: 60, vel, ..Default::default() };
        tr.clips.push(clip(vec![note(0.0, 127), note(8.0, 64)]));
        let at = |p: &Project, t: f64| VideoSnap::build(p).layers[0].active(t).map(|(e, _)| (e.opacity(t) * 1000.0).round() / 1000.0);
        let set = |p: &mut Project, o: NoteOpacity| p.track_mut(t).unwrap().video.opacity = o;
        p.track_mut(t).unwrap().video.end = NoteEnd::Hide;
        assert_eq!([0.1, 2.1, 9.0].map(|t| at(&p, t)), [Some(1.0), None, Some(1.0)], "off");
        set(&mut p, NoteOpacity { envelope: true, ..Default::default() });
        assert_eq!([0.25, 0.6, 0.875, 1.5, 2.1, 2.3].map(|t| at(&p, t)), [Some(0.5), Some(1.0), Some(0.75), Some(0.5), Some(0.25), None]);
        set(&mut p, NoteOpacity { velocity: true, vel_low: 1.0, vel_high: 127.0, low: 0.2, high: 0.8, ..Default::default() });
        assert_eq!([1.0, 9.0].map(|t| at(&p, t)), [Some(0.8), Some(0.5)]);
        // both, turned round
        set(&mut p, NoteOpacity { velocity: true, low: 1.0, high: 0.5, envelope: true, ..Default::default() });
        assert_eq!(at(&p, 1.5), Some(0.25));
        // a one-shot isn't let go of; a range of one velocity is all or nothing
        p.track_mut(t).unwrap().instruments[0].sampler_mut().unwrap().settings.one_shot = true;
        set(&mut p, NoteOpacity { velocity: true, vel_low: 100.0, vel_high: 100.0, envelope: true, ..Default::default() });
        assert_eq!([1.5, 2.1, 9.0].map(|t| at(&p, t)), [Some(0.5), None, Some(0.0)]);
        // legato carries the envelope on
        let tr = p.track_mut(t).unwrap();
        let st = &mut tr.instruments[0].sampler_mut().unwrap().settings;
        (st.one_shot, st.mono, st.legato) = (false, true, true);
        tr.clips[0] = clip(vec![note(0.0, 127), note(1.5, 127)]);
        set(&mut p, NoteOpacity { envelope: true, ..Default::default() });
        assert_eq!([1.6, 3.6].map(|t| at(&p, t)), [Some(0.5), Some(0.25)]);
        // saved with the track, and older files have none of it
        let v = p.track(t).unwrap().video.clone();
        assert_eq!(serde_json::from_value::<TrackVideo>(serde_json::to_value(&v).unwrap()).unwrap(), v);
        assert_eq!(serde_json::from_str::<TrackVideo>("{}").unwrap().opacity, NoteOpacity::default());
    }

}

