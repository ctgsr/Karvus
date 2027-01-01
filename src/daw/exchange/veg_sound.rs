//! The audio half of a VEGAS project: its tracks with their clips. A clip keeps its whole
//! sound and is pitched and stretched as any other (`AudioClip::shift`). One whose file is
//! missing plays a silent stand-in (`Project::lost`) until the file turns up.

use super::veg::{self, Curve, Event, Key, Line, SoundFx, Source, Veg};
use super::*;
use crate::daw::automation::{pan_to_norm, vol_to_norm, VOL_MAX};
use crate::daw::clipshift::{Engine, Shift, STRETCH};
use crate::video::model::Ease;

/// What `load` found out about a project's files.
pub struct Opened {
    pub veg: Veg,
    /// Where the files are that are on this computer, by the name in the project.
    pub files: HashMap<PathBuf, PathBuf>,
    /// How long the videos among them are, in seconds (None: a picture).
    pub lens: HashMap<PathBuf, Option<f64>>,
}

/// The sounds to decode, by the name in the project.
pub(super) fn sounds(v: &Opened) -> Vec<(String, Src)> {
    let heard = v.veg.tracks.iter().filter(|t| !t.video).flat_map(|t| &t.events).filter_map(|e| v.veg.media.get(&e.take()?.media)?.path());
    let all: std::collections::BTreeSet<&Path> = heard.collect();
    all.into_iter().filter_map(|p| Some((p.to_string_lossy().into_owned(), Src::File(v.files.get(p)?.clone())))).collect()
}

/// The same curve between two points of a lane, or two keyframes.
pub(super) fn ease(c: Curve) -> Ease {
    match c {
        Curve::Linear => Ease::Linear,
        Curve::Hold => Ease::Hold,
        // (a parabola has its one handle at the middle; these are the two of a cubic)
        Curve::Slow => Ease::Curve([333, 0, 667, 333]),
        Curve::Fast => Ease::Curve([333, 667, 667, 1000]),
        Curve::Smooth => Ease::Curve([333, 0, 667, 1000]),
        Curve::Sharp => Ease::Curve([333, 1000, 667, 0]),
    }
}

/// A fade's bend in Karvus: `fast` at its start or not, seen from its silent end.
fn bend(c: Curve, out: bool) -> f32 {
    match (c, out) {
        (Curve::Fast, false) | (Curve::Slow, true) => -0.5,
        (Curve::Slow, false) | (Curve::Fast, true) => 0.5,
        _ => 0.0,
    }
}

/// The pitch and length of an event's sound, and the gain of its effects.
fn shift(e: &Event) -> (Shift, f64) {
    // effects that pitch like a tape make it play faster, too
    let (mut speed, mut semis, mut gain) = (e.rate, e.semis, 1.0);
    let mut tape = 0.0;
    for f in &e.sound_fx {
        match f {
            SoundFx::Gain(g) => gain *= g,
            SoundFx::Pitch { semis: s, keep_length: true } => semis += s,
            SoundFx::Pitch { semis: s, keep_length: false } => tape += s,
            SoundFx::Other(_) => {}
        }
    }
    let fx_speed = 2f64.powf(tape / 12.0);
    speed *= fx_speed;
    let cents = semis * 100.0 + 1200.0 * if e.keeps_pitch { fx_speed } else { speed }.log2();
    let stretch = 1.0 / speed;
    let cents = (cents * 1e4).round() / 1e4;
    let like_tape = (cents + 1200.0 * stretch.log2()).abs() < 0.5 && (speed - 1.0).abs() > 1e-9;
    let s = if like_tape { Shift { stretch, engine: Engine::Tape, ..Default::default() } } else { Shift { cents, stretch, ..Default::default() } };
    (s.checked(), gain)
}

pub(super) fn build(b: &mut Builder, v: &Opened) {
    // one silent stand-in for each sound that isn't there
    let mut lost: HashMap<PathBuf, Arc<AudioBuf>> = HashMap::new();
    for (i, t) in v.veg.tracks.iter().enumerate().filter(|(_, t)| !t.video) {
        let Some(id) = b.add_track(TrackKind::Audio, &veg::track_name(t, i), None) else { return };
        let mut volume = t.level;
        let mut pan = t.pan;
        for (line, keys) in &t.lines {
            lane(b, id, *line, keys, &mut volume, &mut pan);
        }
        if let Some(x) = b.d.project.track_mut(id) {
            (x.volume, x.pan, x.mute) = (volume as f32, pan as f32, t.muted);
        }
        for f in &t.sound_fx {
            match f {
                SoundFx::Gain(g) => {
                    if let Some(x) = b.d.project.track_mut(id) {
                        x.volume = (x.volume as f64 * g).clamp(0.0, 16.0) as f32;
                    }
                }
                SoundFx::Pitch { .. } => b.lost("a track's Pitch Shift"),
                SoundFx::Other(n) => b.lost(format!("the audio effect {n}")),
            }
        }
        for e in &t.events {
            clip(b, v, id, e, &mut lost);
        }
    }
    b.d.project.lost = lost.into_iter().map(|(path, buf)| crate::daw::project::Lost { path, buf }).collect();
    b.d.project.lost.sort_by(|a, b| a.path.cmp(&b.path));
}

fn lane(b: &mut Builder, id: u64, line: Line, keys: &[Key<f64>], volume: &mut f64, pan: &mut f64) {
    let Some(first) = keys.first() else { return };
    let moves = keys.iter().any(|k| (k.v - first.v).abs() > 1e-4);
    let (target, value): (Target, Box<dyn Fn(f64) -> f32>) = match line {
        Line::Volume if !moves => {
            *volume *= first.v.clamp(0.0, 16.0);
            return;
        }
        // (up is left)
        Line::Pan if !moves => {
            if first.v.abs() > 1e-4 {
                *pan = -first.v.clamp(-1.0, 1.0);
            }
            return;
        }
        Line::Volume => {
            let by = *volume;
            if keys.iter().any(|k| k.v * by > VOL_MAX as f64 + 1e-3) {
                b.lost("the loudest part of a volume envelope");
            }
            (Target::TrackVolume(id), Box::new(move |v| vol_to_norm((v * by) as f32)))
        }
        Line::Pan => (Target::TrackPan(id), Box::new(|v| pan_to_norm(-v as f32))),
        _ => return,
    };
    let points = keys.iter().map(|k| Point { beat: b.tempo.beat(k.t.max(0.0)), value: value(k.v), curve: 0.0, ease: if k.curve == Curve::Linear { Ease::Auto } else { ease(k.curve) } }).collect();
    b.lane(target, points);
}

fn clip(b: &mut Builder, v: &Opened, track: u64, e: &Event, lost: &mut HashMap<PathBuf, Arc<AudioBuf>>) {
    let Some(take) = e.take() else { return };
    let (path, part) = match v.veg.media.get(&take.media) {
        Some(Source::File(p)) => (p, None),
        Some(Source::Part(p, from, len, back)) => (p, Some((*from, *len, *back))),
        Some(_) => return b.lost("a sound VEGAS makes itself"),
        None => return b.lost("a clip whose file the project doesn't name"),
    };
    let sr = b.d.engine.sample_rate();
    let real = match b.audio.get(&*path.to_string_lossy()) {
        Some(Ok(m)) => Some(m.buf.clone()),
        _ => None,
    };
    let secs = real.as_ref().map(|x| x.len() as f64 / x.sample_rate.max(1) as f64);
    let buf = match real {
        Some(x) => x,
        None => lost.entry(path.clone()).or_insert_with(|| Arc::new(AudioBuf::new(1, 1, sr))).clone(),
    };
    let (mut want, gain) = shift(e);
    if !STRETCH.contains(&(1.0 / e.rate)) {
        b.lost("a speed out of reach");
    }
    // where in the sound it starts: an offset is in the song's time
    let mut at = take.offset * e.rate;
    if let Some((from, len, back)) = part {
        want.back = back;
        // (seen from the sound's end when it plays backwards)
        at += if back { secs.map_or(0.0, |s| (s - from - len).max(0.0)) } else { from };
    }
    let speed = 1.0 / want.stretch;
    let (mut start, mut len) = (e.start, e.len);
    if at < 0.0 {
        let skip = -at / speed;
        (start, len, at) = (start + skip, len - skip, 0.0);
    }
    if let Some(s) = secs {
        let left = (s - at) / speed;
        if left < len - 0.05 {
            b.lost("the rest of a clip that is longer than its sound (VEGAS starts it again)");
        }
        len = len.min(left);
    }
    if len < 1e-4 || start >= MAX_BEATS {
        return;
    }
    let tempo = b.tempo.clone();
    let (from, to) = (tempo.beat(start), tempo.beat(start + len));
    let beats = |s: f64| (tempo.beat(start + s.min(len)) - from).max(0.0);
    let level = (e.level * e.normal * gain).clamp(0.0, 16.0) as f32;
    for f in &e.sound_fx {
        if let SoundFx::Other(n) = f {
            b.lost(format!("the audio effect {n}"));
        }
    }
    let name = if take.name.trim().is_empty() { path.to_string_lossy().rsplit(['/', '\\']).next().unwrap_or_default().to_string() } else { take.name.clone() };
    let data = AudioClip {
        buf,
        offset: (at * sr as f64).round() as usize,
        gain: level,
        path: None,
        // (what is seen is on the film)
        video: None,
        video_at: Default::default(),
        moves: Default::default(),
        shift: want.into(),
        fade_in: Fade { len: beats(e.fade_in.0), curve: bend(e.fade_in.1, false) },
        fade_out: Fade { len: beats(e.fade_out.0), curve: bend(e.fade_out.1, true) },
    };
    let clip = Clip { id: b.d.project.new_id(), name: name.chars().filter(|c| !c.is_control()).take(120).collect(), start: from, len: to - from, muted: e.muted, data: ClipData::Audio(data), ..Default::default() };
    b.put(track, None, clip);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(rate: f64, keeps_pitch: bool, semis: f64, fx: Vec<SoundFx>) -> Event {
        Event { rate, keeps_pitch, semis, sound_fx: fx, ..Default::default() }
    }

    #[test]
    fn speed_and_pitch() {
        let (s, _) = shift(&event(1.0, true, 0.0, vec![]));
        assert!(s.is_plain());
        // stretched at its own pitch; like a tape without a method
        let (s, _) = shift(&event(2.0, true, 3.0, vec![]));
        assert_eq!((s.cents, s.stretch, s.engine), (300.0, 0.5, Engine::RubberBand));
        let (s, _) = shift(&event(2.0, false, 0.0, vec![]));
        assert_eq!((s.cents, s.stretch, s.engine), (1200.0, 0.5, Engine::Tape));
        // the plug-in makes it faster or not
        let up = |keep_length| vec![SoundFx::Pitch { semis: 12.0, keep_length }, SoundFx::Gain(2.0)];
        let (s, g) = shift(&event(1.0, true, 0.0, up(false)));
        assert_eq!((s.cents, s.stretch, s.engine, g), (1200.0, 0.5, Engine::Tape, 2.0));
        let (s, _) = shift(&event(0.5, true, 0.0, up(true)));
        assert_eq!((s.cents, s.stretch, s.engine), (1200.0, 2.0, Engine::RubberBand));
    }

    /// The curves keyframes get are VEGAS's own.
    #[test]
    fn curves_are_the_same() {
        for c in [Curve::Linear, Curve::Slow, Curve::Fast, Curve::Smooth, Curve::Sharp] {
            for i in 0..=20 {
                let u = i as f64 / 20.0;
                let (a, b) = (c.at(u), ease(c).apply(u, false));
                assert!((a - b).abs() < 0.005, "{c:?} at {u}: {a} and {b}");
            }
        }
    }
}
