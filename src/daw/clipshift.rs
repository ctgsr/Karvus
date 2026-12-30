//! Pitch and stretch of audio clips. A clip keeps the sound it was made from and says what
//! it wants (`Shift`); the shifted sound is made in the background and put in its place, with
//! the clip's offset and its place in the video, so everything that plays or draws a clip
//! just reads `buf`. Files, undo and shared songs only ever see the original (`plain`).

use super::project::{AudioClip, Clip, ClipData, Project, VideoAt};
use super::tempo::Tempo;
use crate::audio::AudioBuf;
use crate::dsp::pitch::{shift_constant, PitchAlgo, PitchParams};
use crate::dsp::resample::{resample_to_len, Interp};
use crate::dsp::stretch::{stretch, StretchAlgo, StretchParams};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Weak};

/// Most a clip can be shifted (cents) and how many times as long it can get.
pub const MOST_CENTS: f64 = 4800.0;
pub const STRETCH: std::ops::RangeInclusive<f64> = 0.1..=20.0;

/// Seconds of shifted sound up to which all of a sound is shifted, not only what the clip
/// uses; the room kept on both sides of that part; and the most one clip can have.
const WHOLE: f64 = 120.0;
const ROOM: f64 = 30.0;
const MOST_SECS: f64 = 3600.0;
/// Bytes of finished sounds kept for a clip that comes back to them.
const KEPT: usize = 256 << 20;

/// What shifts a clip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Engine {
    #[default]
    RubberBand,
    /// Voices whose consonants stay clear.
    Voice,
    World,
    Psola,
    /// Full mixes.
    Vocoder,
    /// Hits stay sharp.
    Drums,
    Grains,
    /// Like a tape: faster is higher, so pitch and length are one setting.
    Tape,
    // (saved by name)
    /// Smooth, small changes.
    Signalsmith,
    /// Quick.
    Bungee,
}

impl Engine {
    /// Whether keeping the formants is a choice.
    pub fn formants(self) -> bool {
        matches!(self, Engine::RubberBand | Engine::Signalsmith)
    }
    pub const ALL: [Engine; 10] = [Engine::RubberBand, Engine::Signalsmith, Engine::Bungee, Engine::Voice, Engine::World, Engine::Psola, Engine::Vocoder, Engine::Drums, Engine::Grains, Engine::Tape];
    pub fn label(self) -> &'static str {
        match self {
            Engine::RubberBand => "Rubber Band (anything)",
            Engine::Signalsmith => "Signalsmith (small changes)",
            Engine::Bungee => "Bungee (quick)",
            Engine::Voice => "Voice: clear consonants",
            Engine::World => "Voice: WORLD vocoder",
            Engine::Psola => "PSOLA (one voice or note)",
            Engine::Vocoder => "Phase vocoder (full mixes)",
            Engine::Drums => "Hits + tone (drums)",
            Engine::Grains => "Grains (rough)",
            Engine::Tape => "Tape (pitch and speed together)",
        }
    }
}

/// How a clip is shifted.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shift {
    pub cents: f64,
    /// How many times as long.
    pub stretch: f64,
    pub engine: Engine,
    /// Keep the formants (Rubber Band and Signalsmith; the voice engines always do).
    pub formants: bool,
    /// Played backwards. The clip's offset and place in the video are then those in the
    /// sound turned round (its end is 0), so that trims, splits and stretches need nothing extra.
    #[serde(skip_serializing_if = "is_false")]
    pub back: bool,
}

fn is_false(x: &bool) -> bool {
    !x
}

impl Default for Shift {
    fn default() -> Self {
        Self { cents: 0.0, stretch: 1.0, engine: Engine::RubberBand, formants: false, back: false }
    }
}

impl Shift {
    /// Does it change nothing?
    pub fn is_plain(&self) -> bool {
        !self.back && self.in_tune()
    }
    /// Its own pitch and length, backwards or not?
    pub fn in_tune(&self) -> bool {
        self.cents.abs() < 1e-6 && (self.stretch - 1.0).abs() < 1e-9
    }
    /// Within limits, whatever a file says.
    pub fn checked(self) -> Self {
        let cents = if self.cents.is_finite() { self.cents.clamp(-MOST_CENTS, MOST_CENTS) } else { 0.0 };
        let stretch = if self.stretch.is_finite() { self.stretch.clamp(*STRETCH.start(), *STRETCH.end()) } else { 1.0 };
        let s = Self { cents, stretch, ..self };
        if s.engine == Engine::Tape { s.with_stretch(stretch) } else { s }
    }
    pub fn with_cents(self, cents: f64) -> Self {
        let cents = if cents.is_finite() { cents.clamp(-MOST_CENTS, MOST_CENTS) } else { self.cents };
        if self.engine == Engine::Tape {
            return self.with_stretch((-cents / 1200.0).exp2());
        }
        Self { cents, ..self }
    }
    pub fn with_stretch(self, stretch: f64) -> Self {
        let stretch = if stretch.is_finite() { stretch.clamp(*STRETCH.start(), *STRETCH.end()) } else { self.stretch };
        // (a whole number of cents stays one)
        let cents = if self.engine == Engine::Tape { (-1200.0 * stretch.log2() * 1e6).round() / 1e6 } else { self.cents };
        Self { stretch, cents: cents + 0.0, ..self }
    }
    pub fn with_engine(self, engine: Engine) -> Self {
        let s = Self { engine, ..self };
        if engine != Engine::Tape || self.engine == Engine::Tape {
            s
        } else if (self.stretch - 1.0).abs() > 1e-9 {
            s.with_stretch(self.stretch)
        } else {
            s.with_cents(self.cents)
        }
    }
    /// The same sound?
    fn same(&self, o: &Shift) -> bool {
        self.back == o.back && (self.in_tune() && o.in_tune() || (self.cents, self.stretch, self.engine) == (o.cents, o.stretch, o.engine) && (!self.engine.formants() || self.formants == o.formants))
    }
    /// For the clip: "reversed · +3 st · 150%".
    pub fn text(&self) -> String {
        let mut v = Vec::new();
        if self.back {
            v.push("reversed".to_string());
        }
        if self.cents.abs() >= 0.5 {
            let s = format!("{:+.2}", self.cents / 100.0);
            v.push(format!("{} st", s.trim_end_matches('0').trim_end_matches('.')));
        }
        if (self.stretch - 1.0).abs() > 1e-9 {
            v.push(format!("{:.0}%", self.stretch * 100.0));
        }
        v.join(" · ")
    }
}

/// What a clip wants to be, and what the sound it plays now was made from.
#[derive(Clone, Default)]
pub struct Shifted {
    pub want: Shift,
    done: Option<Done>,
}

impl From<Shift> for Shifted {
    fn from(want: Shift) -> Self {
        Self { want, done: None }
    }
}

#[derive(Clone)]
struct Done {
    orig: Arc<AudioBuf>,
    /// The part of `orig` that was shifted.
    lo: usize,
    hi: usize,
    shift: Shift,
    out: Arc<AudioBuf>,
    /// The clip's offset and place in the video when it was put in, here and in the original:
    /// going back is exact.
    offset: (usize, usize),
    video: (VideoAt, VideoAt),
}

/// A place in the video, seen from the other end of a sound `secs` long.
pub fn turned(v: VideoAt, secs: f64) -> VideoAt {
    VideoAt { secs: v.time(secs), back: !v.back, ..v }
}

impl AudioClip {
    /// Play the same part of the sound the other way round, as a clip `secs` long. Returns how
    /// long it can be: silence after the sound's end doesn't move to the front.
    fn turn(&mut self, secs: f64) -> f64 {
        self.unshift();
        let (n, sr, k) = (self.buf.len(), self.buf.sample_rate.max(1) as f64, self.shift.want.stretch);
        let played = (secs / k * sr).round() as usize;
        let (left, past) = (n.saturating_sub(self.offset), self.offset.saturating_add(played).saturating_sub(n));
        let cut = past > 1 && left > 0;
        self.offset = left.saturating_sub(if cut { left } else { played });
        self.video_at = turned(self.video_at, n as f64 / sr);
        self.shift.want.back = !self.shift.want.back;
        if cut { left as f64 / sr * k } else { secs }
    }
    /// The part of the original (forwards, in samples) that a clip `secs` long plays.
    pub fn plays(&self, secs: f64) -> (usize, usize) {
        let (offset, n) = (self.plain().0, self.original().len());
        let end = offset.saturating_add((secs / self.shift.want.stretch * self.original().sample_rate as f64).round() as usize);
        if self.shift.want.back { (n.saturating_sub(end), n.saturating_sub(offset)) } else { (offset.min(n), end.min(n)) }
    }
    /// (a clip that was given another sound since has a new original)
    fn done(&self) -> Option<&Done> {
        self.shift.done.as_ref().filter(|d| Arc::ptr_eq(&d.out, &self.buf))
    }
    /// The sound the clip was made from.
    pub fn original(&self) -> &Arc<AudioBuf> {
        self.done().map_or(&self.buf, |d| &d.orig)
    }
    /// How many times as long the clip wants what plays now to be (1 once its sound is made).
    pub fn ahead(&self) -> f64 {
        self.shift.want.stretch / self.done().map_or(1.0, |d| d.shift.stretch)
    }
    /// Samples of `buf` that go with `secs` of the clip.
    pub fn samples(&self, secs: f64) -> f64 {
        secs / self.ahead() * self.buf.sample_rate as f64
    }
    /// Its offset and place in the video, in terms of the original.
    pub fn plain(&self) -> (usize, VideoAt) {
        let Some(d) = self.done() else { return (self.offset, self.video_at) };
        let s = d.shift.stretch;
        let offset = if self.offset == d.offset.0 { d.offset.1 } else { d.lo + (self.offset as f64 / s).round() as usize };
        let video = if self.video_at == d.video.0 {
            d.video.1
        } else {
            let v = VideoAt { speed: self.video_at.speed * s, ..self.video_at };
            VideoAt { secs: v.time(-(d.lo as f64) / d.orig.sample_rate.max(1) as f64), ..v }
        };
        (offset, video)
    }
    /// Back to the original sound; what it wants stays.
    pub fn unshift(&mut self) {
        (self.offset, self.video_at) = self.plain();
        self.buf = self.original().clone();
        self.shift.done = None;
    }
    /// Another original, from its sample `offset`.
    pub fn set_original(&mut self, buf: Arc<AudioBuf>, offset: usize) {
        self.unshift();
        (self.buf, self.offset) = (buf, offset);
    }
    /// Begin at another sample of the original.
    pub fn set_plain_offset(&mut self, to: usize) {
        let done = self.done().cloned();
        self.unshift();
        self.offset = to;
        // (outside the part that is made: the original until the next one is)
        if let Some(d) = done.filter(|d| d.shift.same(&self.shift.want) && (d.lo..=d.hi).contains(&to)) {
            self.put(&d.orig, (d.lo, d.hi), d.shift, d.out);
        }
    }
    fn put(&mut self, orig: &Arc<AudioBuf>, (lo, hi): (usize, usize), shift: Shift, out: Arc<AudioBuf>) {
        let (offset, video) = self.plain();
        let s = shift.stretch;
        let at = (offset.saturating_sub(lo) as f64 * s).round() as usize;
        let v = VideoAt { secs: video.time(lo as f64 / orig.sample_rate.max(1) as f64), speed: video.speed / s, ..video };
        (self.buf, self.offset, self.video_at) = (out.clone(), at, v);
        self.shift.done = Some(Done { orig: orig.clone(), lo, hi, shift, out, offset: (at, offset), video: (v, video) });
    }
    /// Take over the shifted sound of the clip this one replaces, if it is the same.
    pub fn carry(&mut self, had: &AudioClip) {
        if let Some(d) = had.done().filter(|d| Arc::ptr_eq(&d.orig, &self.buf) && d.shift.same(&self.shift.want)) {
            self.put(&d.orig, (d.lo, d.hi), d.shift, d.out.clone());
        }
    }
    /// `carry`, for a clip that may play a shifted sound already: that stays otherwise.
    pub fn keep_sound(&mut self, had: &AudioClip) {
        let mut a = self.clone();
        a.unshift();
        a.carry(had);
        if a.done().is_some() {
            *self = a;
        }
    }
    /// The part of the original that `secs` of the clip need, and the part to shift for it.
    fn parts(&self, secs: f64) -> ((usize, usize), (usize, usize)) {
        let (offset, _) = self.plain();
        let (n, sr, s) = (self.original().len(), self.original().sample_rate.max(1) as f64, self.shift.want.stretch);
        // (a movement of a split clip begins before it)
        let (before, whole) = if self.moves.active() { (self.moves.from.max(0.0), self.moves.whole.max(secs)) } else { (0.0, secs) };
        let of = |secs: f64| (secs / s * sr) as usize;
        let lo = offset.saturating_sub(of(before)).min(n);
        let hi = lo.saturating_add(of(whole)).saturating_add(1).min(n);
        if n as f64 * s <= WHOLE * sr {
            return ((lo, hi), (0, n));
        }
        // in steps, so that clips cut from one sound share its parts
        let step = of(ROOM / 2.0).max(1);
        let from = lo.saturating_sub(of(ROOM)) / step * step;
        let to = (hi.saturating_add(of(ROOM)).div_ceil(step).saturating_mul(step)).min(n).min(from.saturating_add(of(MOST_SECS)));
        ((lo, hi), (from, to))
    }
    /// The part of the original to shift, if the clip doesn't play what it wants yet.
    fn missing(&self, secs: f64) -> Option<(usize, usize)> {
        let ((lo, hi), part) = self.parts(secs);
        match self.done() {
            Some(d) if d.shift.same(&self.shift.want) && (d.lo <= lo && d.hi >= hi || (d.lo, d.hi) == part) => None,
            _ => Some(part),
        }
    }
}

impl Clip {
    pub fn shift(&self) -> Option<Shift> {
        if let ClipData::Audio(a) = &self.data { Some(a.shift.want) } else { None }
    }
    /// Shift an audio clip another way. A stretch changes its length, from its start or (with
    /// `keep_end`) its end, and its fades and movements with it.
    pub fn reshape(&mut self, want: Shift, tempo: &Tempo, keep_end: bool) {
        let ClipData::Audio(a) = &mut self.data else { return };
        let want = want.checked();
        let by = want.stretch / a.shift.want.stretch;
        a.shift.want = want;
        if (by - 1.0).abs() < 1e-12 {
            return;
        }
        let (end, was) = (self.start + self.len, self.len);
        let secs = tempo.dur(self.start, end) * by;
        if keep_end {
            self.start = tempo.add_secs(end, -secs).clamp(0.0, end);
            self.len = end - self.start;
        } else {
            self.len = tempo.add_secs(self.start, secs) - self.start;
        }
        let beats = self.len / was.max(1e-9);
        a.fade_in.len *= beats;
        a.fade_out.len *= beats;
        a.moves.from *= by;
        a.moves.whole *= by;
    }
    /// Stretch it to reach from `start` to `end` (beats), as far as it goes.
    pub fn stretch_between(&mut self, start: f64, end: f64, tempo: &Tempo) {
        let Some(s) = self.shift() else { return };
        let keep_end = start != self.start;
        let by = tempo.dur(start, end) / tempo.dur(self.start, self.end()).max(1e-9);
        self.reshape(s.with_stretch(s.stretch * by), tempo, keep_end);
    }
}

/// `part` of a sound, shifted.
fn render(orig: &AudioBuf, (lo, hi): (usize, usize), s: &Shift) -> AudioBuf {
    let cut;
    let src = if s.back {
        let mut b = orig.slice(orig.len() - hi, orig.len() - lo);
        b.channels.iter_mut().for_each(|c| c.reverse());
        if s.in_tune() {
            return b;
        }
        cut = b;
        &cut
    } else if (lo, hi) == (0, orig.len()) {
        orig
    } else {
        cut = orig.slice(lo, hi);
        &cut
    };
    let len = ((src.len() as f64 * s.stretch).round() as usize).max(1);
    let ratio = (s.cents / 1200.0).exp2();
    let apart = |st: StretchAlgo, p: PitchAlgo| {
        let st = StretchParams { algo: st, ..Default::default() };
        let long = stretch(src, s.stretch, &st);
        shift_constant(&long, ratio, &PitchParams { algo: p, stretch: st, ..Default::default() })
    };
    // stretched further than wanted, and played faster
    let at_once = |st: StretchAlgo| {
        let long = stretch(src, s.stretch * ratio, &StretchParams { algo: st, ..Default::default() });
        long.map_channels(|_, c| resample_to_len(c, len, Interp::Sinc))
    };
    let mut out = match s.engine {
        Engine::RubberBand => crate::dsp::rubberband::process(src, s.stretch, ratio, &crate::dsp::rubberband::RbOptions { preserve_formants: s.formants, ..Default::default() }),
        Engine::Signalsmith => crate::dsp::signalsmith::process(src, s.stretch, &|_| ratio, crate::dsp::signalsmith::Formants { keep: s.formants, by: 1.0 }),
        Engine::Bungee => crate::dsp::bungee::process(src, s.stretch, &|_| ratio),
        Engine::Voice => apart(StretchAlgo::VoiceSpeech, PitchAlgo::VoiceClear),
        Engine::World => {
            let shape = crate::dsp::voice::Shape { formant: 0.0, breath: 1.0, harmonics: false };
            crate::dsp::voice::world(src, s.stretch, &|_| ratio, shape).unwrap_or_else(|| apart(StretchAlgo::VoiceWorld, PitchAlgo::VoiceWorld))
        }
        Engine::Psola => crate::dsp::pitch::psola_both(src, s.stretch, ratio),
        Engine::Vocoder => at_once(StretchAlgo::MultiRes),
        Engine::Drums => at_once(StretchAlgo::HitsTone),
        Engine::Grains => at_once(StretchAlgo::Granular),
        Engine::Tape => src.map_channels(|_, c| resample_to_len(c, len, Interp::Sinc)),
    };
    out.resize(len);
    out
}

/// What a finished sound was made from. (The `Weak` keeps the address from being used again.)
#[derive(Clone)]
struct Key {
    orig: Weak<AudioBuf>,
    part: (usize, usize),
    shift: Shift,
}

impl Key {
    fn is(&self, orig: &Arc<AudioBuf>, part: (usize, usize), shift: &Shift) -> bool {
        std::ptr::eq(self.orig.as_ptr(), Arc::as_ptr(orig)) && self.part == part && self.shift.same(shift)
    }
}

/// The shifted sounds of a project: those being made, and those there are.
#[derive(Default)]
pub struct Renders {
    jobs: Vec<(Key, Receiver<AudioBuf>)>,
    made: Vec<(Key, Weak<AudioBuf>)>,
    recent: VecDeque<Arc<AudioBuf>>,
    failed: Vec<Key>,
}

/// What `Renders::poll` did and what is left.
#[derive(Default)]
pub struct Polled {
    pub changed: bool,
    pub waiting: bool,
    pub failed: bool,
}

impl Renders {
    fn take_finished(&mut self) -> bool {
        let mut failed = false;
        let mut i = 0;
        while i < self.jobs.len() {
            match self.jobs[i].1.try_recv() {
                Err(TryRecvError::Empty) => {
                    i += 1;
                    continue;
                }
                Ok(b) => {
                    let b = Arc::new(b);
                    self.made.push((self.jobs[i].0.clone(), Arc::downgrade(&b)));
                    self.recent.push_back(b);
                }
                Err(TryRecvError::Disconnected) => {
                    self.failed.push(self.jobs[i].0.clone());
                    failed = true;
                }
            }
            self.jobs.swap_remove(i);
        }
        let mut size: usize = self.recent.iter().map(|b| crate::dsp::memo::buf_bytes(b)).sum();
        while size > KEPT && self.recent.len() > 1 {
            size -= self.recent.pop_front().map_or(0, |b| crate::dsp::memo::buf_bytes(&b));
        }
        self.made.retain(|m| m.1.strong_count() > 0);
        self.failed.retain(|k| k.orig.strong_count() > 0);
        failed
    }

    /// Give the clips of `p` the sounds they want, as far as those are made; with `start`,
    /// begin making the others.
    pub fn poll(&mut self, p: &mut Project, start: bool) -> Polled {
        let mut did = Polled { failed: self.take_finished(), ..Default::default() };
        let shifted = |a: &AudioClip| a.shift.done.is_some() || !a.shift.want.is_plain();
        let clips = |p: &Project| p.tracks.iter().any(|t| t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip)).any(|c| matches!(&c.data, ClipData::Audio(a) if shifted(a))));
        if !clips(p) {
            return did;
        }
        let tempo = p.tempo();
        let most = (crate::dsp::memo::cores() / 2).clamp(1, 4);
        for c in p.tracks.iter_mut().flat_map(|t| t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip))) {
            let secs = tempo.dur(c.start, c.end()).max(0.0);
            let ClipData::Audio(a) = &mut c.data else { continue };
            if !shifted(a) {
                continue;
            }
            if a.shift.want.is_plain() {
                if a.done().is_some() {
                    a.unshift();
                    did.changed = true;
                }
                a.shift.done = None;
                continue;
            }
            let Some(part) = a.missing(secs) else { continue };
            let (orig, want) = (a.original().clone(), a.shift.want);
            if part.0 >= part.1 || self.failed.iter().any(|k| k.is(&orig, part, &want)) {
                continue;
            }
            if let Some(out) = self.made.iter().find(|m| m.0.is(&orig, part, &want)).and_then(|m| m.1.upgrade()) {
                a.put(&orig, part, want, out);
                did.changed = true;
                continue;
            }
            did.waiting = true;
            if start && self.jobs.len() < most && !self.jobs.iter().any(|j| j.0.is(&orig, part, &want)) {
                let (tx, rx) = channel();
                self.jobs.push((Key { orig: Arc::downgrade(&orig), part, shift: want }, rx));
                std::thread::spawn(move || {
                    let _ = tx.send(render(&orig, part, &want));
                });
            }
        }
        did
    }
}

impl Project {
    /// Let go of the shifted sounds (the undo history would keep one for every step).
    pub fn unshift_clips(&mut self) {
        for c in self.tracks.iter_mut().flat_map(|t| t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip))) {
            if let ClipData::Audio(a) = &mut c.data {
                a.unshift();
            }
        }
    }
    /// Does the clip carry the sound of a film clip? Its length is the film's.
    pub fn is_film_sound(&self, clip: u64) -> bool {
        self.video.film.all_clips().any(|c| c.sound.is_some_and(|s| s.clip == clip) || c.sounds.contains(&clip))
    }
}

impl super::DawState {
    /// Make and hand out the clips' shifted sounds. True while some are missing.
    pub(super) fn poll_shifts(&mut self, start: bool) -> bool {
        let did = self.shifts.poll(&mut self.project, start);
        if did.failed {
            self.status = Some("A clip's sound couldn't be pitched or stretched; try another engine".into());
            crate::log::say!("clips", "an engine stopped while shifting a clip");
        }
        self.snap_dirty |= did.changed;
        did.waiting
    }

    /// Wait until every clip plays what it wants (before renders and tools that take its sound).
    pub fn finish_clips(&mut self) {
        while self.poll_shifts(true) {
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }

    /// Change how clips are shifted. Returns how many changed; says why others can't.
    pub fn shift_clips(&mut self, ids: &[u64], f: impl Fn(Shift) -> Shift) -> usize {
        let tempo = self.project.tempo();
        let (mut n, mut frozen) = (0, false);
        for id in ids {
            let film = self.project.is_film_sound(*id);
            if self.project.clip(*id).is_some_and(|(t, _)| t.frozen.is_some()) {
                frozen = true;
                continue;
            }
            let Some(c) = self.project.clip_mut(*id) else { continue };
            let Some(was) = c.shift() else { continue };
            let mut want = f(was).checked();
            if film {
                // (its speed is the film clip's)
                want.stretch = 1.0;
                want.back = was.back;
                if want.engine == Engine::Tape {
                    want.engine = was.engine;
                }
            }
            if want != was {
                c.reshape(want, &tempo, false);
                n += 1;
            }
        }
        if frozen {
            self.status = Some("That track is frozen: unfreeze it (right-click its header) to change its clips".into());
        }
        self.snap_dirty |= n > 0;
        n
    }

    /// Turn audio clips round: each plays the same part of its sound (and picture) backwards, or
    /// forwards again. Returns how many turned.
    pub fn reverse_clips(&mut self, ids: &[u64]) -> usize {
        let tempo = self.project.tempo();
        self.push_undo();
        let (mut n, mut frozen, mut films) = (0, false, Vec::new());
        for id in ids {
            if self.project.clip(*id).is_none_or(|(_, c)| c.is_midi()) {
                continue;
            }
            if self.project.clip(*id).is_some_and(|(t, _)| t.frozen.is_some()) {
                frozen = true;
                continue;
            }
            // (the sound of a film clip is made from the film's)
            if let Some(c) = self.project.video.film.all_clips().find(|c| c.sound.is_some_and(|s| s.clip == *id) || c.sounds.contains(id)) {
                if !films.iter().any(|(f, _)| *f == c.id) {
                    films.push((c.id, !c.reverse));
                }
                continue;
            }
            let Some(c) = self.project.clip_mut(*id) else { continue };
            let (start, end) = (c.start, c.end());
            let ClipData::Audio(a) = &mut c.data else { continue };
            let secs = tempo.dur(start, end);
            let now = a.turn(secs);
            if now != secs {
                c.len = tempo.add_secs(start, now) - start;
            }
            n += 1;
        }
        for (clip, reverse) in films {
            n += self.film_do(&[crate::video::film::Op::Speed { clip, speed: None, reverse: Some(reverse), ripple: false }]).is_some() as usize;
        }
        if frozen {
            self.status = Some("That track is frozen: unfreeze it (right-click its header) to change its clips".into());
        } else if n > 0 {
            self.status = Some(format!("Reversed {n} clip{}", if n == 1 { "" } else { "s" }));
        }
        self.snap_dirty |= n > 0;
        n
    }

    /// Turn the selected audio clips round.
    pub fn reverse_selected(&mut self) {
        let ids = self.selected_clips();
        if ids.iter().any(|c| self.project.clip(*c).is_some_and(|(_, c)| !c.is_midi())) {
            self.reverse_clips(&ids);
        } else {
            self.status = Some("Select an audio clip to reverse".into());
        }
    }

    /// Shift the selected audio clips up or down.
    pub fn pitch_clips(&mut self, cents: f64) {
        let ids: Vec<u64> = self.selected_clips().into_iter().filter(|c| self.project.clip(*c).is_some_and(|(_, c)| !c.is_midi())).collect();
        if ids.is_empty() {
            return;
        }
        self.push_undo();
        // (in steps from a whole cent, so up and down come back to the same)
        if self.shift_clips(&ids, |s| s.with_cents((s.cents + cents).round())) > 0 {
            let now = self.project.clip(ids[0]).and_then(|(_, c)| c.shift()).unwrap_or_default();
            let text = now.text();
            self.status = Some(format!("Clip pitch: {}", if text.is_empty() { "as it was" } else { &text }));
        }
    }
}

#[cfg(test)]
mod tests;
