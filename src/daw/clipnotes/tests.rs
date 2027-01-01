use super::*;

/// A tone with overtones on middle C.
fn tone(d: &DawState, hz: f64, secs: f64) -> Arc<AudioBuf> {
    let sr = d.engine.sample_rate();
    Arc::new(AudioBuf::from_channels(vec![(0..(secs * sr as f64) as usize).map(|i| {
        let t = i as f64 / sr as f64 * hz * std::f64::consts::TAU;
        ((t.sin() + 0.5 * (2.0 * t).sin()) * 0.3) as f32
    }).collect()], sr))
}

const C5: f64 = 261.6256;

/// A song at 60 bpm with an audio track of clips: (sound, start, length, offset in seconds, shift).
fn song(clips: &[(Arc<AudioBuf>, f64, f64, f64, Shift)], mut d: DawState) -> (DawState, u64) {
    d.engine.unplug();
    d.project.bpm = 60.0;
    let t = d.project.add_track(TrackKind::Audio, "A");
    for (buf, start, len, off, shift) in clips {
        let id = d.project.new_id();
        let offset = (off * buf.sample_rate as f64) as usize;
        let a = AudioClip { buf: buf.clone(), offset, gain: 1.0, path: None, video: None, video_at: Default::default(), moves: Default::default(), shift: (*shift).into(), fade_in: Default::default(), fade_out: Default::default() };
        d.project.track_mut(t).unwrap().clips.push(Clip { id, name: "pitch1".into(), start: *start, len: *len, data: ClipData::Audio(a), ..Default::default() });
    }
    d.clear_history();
    d.checkpoint();
    (d, t)
}

fn st(semis: f64) -> Shift {
    Shift::default().with_cents(semis * 100.0)
}

fn notes(d: &DawState, t: u64) -> Vec<Note> {
    d.project.track(t).unwrap().clips.iter().flat_map(|c| c.played_notes().into_iter().map(|n| Note { start: n.start + c.start, ..n })).collect()
}

fn audio(d: &DawState, t: u64) -> Vec<(f64, f64, Shift, f32)> {
    let mut v: Vec<_> = d.project.track(t).unwrap().clips.iter().map(|c| {
        let ClipData::Audio(a) = &c.data else { panic!() };
        (c.start, c.len, a.shift.want, a.gain)
    }).collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v
}

fn render(d: &mut DawState, secs: f64) -> Vec<f32> {
    d.finish_clips();
    d.settle();
    let sr = d.engine.sample_rate();
    crate::daw::engine::Shared::offline(sr).render_offline(&d.project.snapshot(), (secs * sr as f64) as u64, &|_| {}).channels[0].clone()
}

/// Loudness and pitch of a part, in seconds.
fn heard(d: &DawState, x: &[f32], a: f64, b: f64) -> (f64, f64) {
    let sr = d.engine.sample_rate();
    let x = &x[(a * sr as f64) as usize..(b * sr as f64) as usize];
    let rms = (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
    let note = note_of(&AudioBuf::from_channels(vec![x.to_vec()], sr)).map_or(0.0, |(n, c)| n as f64 + c as f64 / 100.0);
    (rms, note)
}

fn same(d: &DawState, x: &[f32], y: &[f32], parts: &[(f64, f64)]) {
    for (a, b) in parts {
        let (p, q) = (heard(d, x, *a, *b), heard(d, y, *a, *b));
        assert!((p.1 - q.1).abs() < 0.1, "pitch at {a}: {p:?} {q:?}");
        assert!(p.0 > 0.01 && (p.0 / q.0 - 1.0).abs() < 0.1, "level at {a}: {p:?} {q:?}");
    }
}

/// The user's row of clips: each is a note at the pitch it was set to, and sounds the same.
#[test]
fn clips_become_notes() {
    let d = DawState::new();
    let b = tone(&d, C5, 1.0);
    let row = [0.0, 2.0, 3.0, -3.0, 1.5];
    let clips: Vec<_> = row.iter().enumerate().map(|(i, s)| (b.clone(), i as f64, 1.0, 0.0, st(*s))).collect();
    let (mut d, t) = song(&clips, d);
    d.project.track_mut(t).unwrap().volume = 0.5;
    if let ClipData::Audio(a) = &mut d.project.track_mut(t).unwrap().clips[1].data {
        a.gain = 0.5;
    }
    let before = render(&mut d, 5.0);
    d.checkpoint();
    let (n, undo) = (d.project.tracks.len(), d.undo.len());
    let r = d.clips_to_notes(&Take::Track(t)).unwrap();
    d.checkpoint();
    assert_eq!(d.undo.len(), undo + 1, "one step");
    assert_eq!((r.made, r.tracks.len(), r.groups.len()), (5, 1, 0));
    assert!(r.lost.is_empty(), "{:?}", r.lost);
    let new = r.tracks[0];
    let at = |d: &DawState, t: u64| d.project.tracks.iter().position(|x| x.id == t).unwrap();
    assert_eq!(at(&d, new), at(&d, t) + 1, "right under it");
    let ns = notes(&d, new);
    assert_eq!(ns.iter().map(|n| n.pitch()).collect::<Vec<_>>(), [60.0, 62.0, 63.0, 57.0, 61.5]);
    assert_eq!(ns.iter().map(|n| (n.start, n.len)).collect::<Vec<_>>(), [(0.0, 1.0), (1.0, 1.0), (2.0, 1.0), (3.0, 1.0), (4.0, 1.0)]);
    assert_eq!(ns.iter().map(|n| n.vel).collect::<Vec<_>>(), [127, 64, 127, 127, 127]);
    let tr = d.project.track(new).unwrap();
    assert!(tr.volume == 0.5 && tr.instruments[0].sampler().unwrap().subs.is_empty());
    assert!(Arc::ptr_eq(tr.instruments[0].sampler().unwrap().sample.as_ref().unwrap(), &b), "the very sound, so the bin stays with it");
    assert!(d.project.track(t).unwrap().mute && d.project.track(t).unwrap().clips.len() == 5);
    let after = render(&mut d, 5.0);
    same(&d, &before, &after, &[(0.2, 0.8), (1.2, 1.8), (2.2, 2.8), (3.2, 3.8), (4.2, 4.8)]);
    d.undo();
    assert!(d.project.tracks.len() == n && !d.project.track(t).unwrap().mute);
}

/// Only some clips: those fall silent, the track plays on.
#[test]
fn some_clips_only() {
    let d = DawState::new();
    let b = tone(&d, C5, 1.0);
    let (mut d, t) = song(&[(b.clone(), 0.0, 1.0, 0.0, st(0.0)), (b.clone(), 1.0, 1.0, 0.0, st(4.0)), (b, 2.0, 1.0, 0.0, st(5.0))], d);
    let ids: Vec<u64> = d.project.track(t).unwrap().clips.iter().skip(1).map(|c| c.id).collect();
    let r = d.clips_to_notes(&Take::Clips(ids)).unwrap();
    assert_eq!(notes(&d, r.tracks[0]).iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(1.0, 64), (2.0, 65)]);
    let old = d.project.track(t).unwrap();
    assert!(!old.mute);
    assert_eq!(old.clips.iter().map(|c| c.muted).collect::<Vec<_>>(), [false, true, true]);
    assert!(d.clips_to_notes(&Take::Clips(vec![])).is_err());
    assert!(d.clips_to_notes(&Take::Track(r.tracks[0])).is_err(), "no audio on it");
}

/// Cuts of one recording, backwards and stretched clips are sub-samplers that play what the clips did.
#[test]
fn cuts_reversed_and_stretched() {
    let d = DawState::new();
    let sr = d.engine.sample_rate();
    let parts: Vec<f32> = [C5, C5 * 1.5, C5 * 2.0].iter().flat_map(|hz| tone(&d, *hz, 1.0).channels[0].clone()).collect();
    let b = Arc::new(AudioBuf::from_channels(vec![parts], sr));
    let back = Shift { back: true, ..st(2.0) };
    // (backwards from its end: the last second first)
    let (mut d, t) = song(&[(b.clone(), 0.0, 1.0, 1.0, st(0.0)), (b.clone(), 1.0, 1.0, 1.0, st(-2.0)), (b.clone(), 2.0, 1.0, 0.0, back), (b, 3.0, 2.0, 0.0, st(0.0).with_stretch(2.0))], d);
    let before = render(&mut d, 5.0);
    let r = d.clips_to_notes(&Take::Track(t)).unwrap();
    assert_eq!(notes(&d, r.tracks[0]).iter().map(|n| n.sub).collect::<Vec<_>>(), [0, 0, 1, 2]);
    let after = render(&mut d, 5.0);
    let all = [(0.2, 0.8), (1.2, 1.8), (2.2, 2.8), (3.2, 4.7)];
    same(&d, &before, &after, &all);
    // and back into clips
    let c = d.notes_to_clips(&Take::Track(r.tracks[0]), None).unwrap();
    assert!(c.lost.is_empty() && c.tracks.len() == 1, "{:?}", c);
    let got = audio(&d, c.tracks[0]);
    assert_eq!(got.iter().map(|c| (c.2.cents, c.2.stretch, c.2.back)).collect::<Vec<_>>(), [(0.0, 1.0, false), (-200.0, 1.0, false), (200.0, 1.0, true), (0.0, 2.0, false)]);
    let again = render(&mut d, 5.0);
    same(&d, &before, &again, &all);
}

/// More sounds than a sampler holds: another track, in a group with the old one's fader.
#[test]
fn many_sounds() {
    let d = DawState::new();
    let clips: Vec<_> = (0..20).map(|i| (tone(&d, 200.0 + 20.0 * i as f64, 0.2), i as f64, 0.2, 0.0, st(0.0))).collect();
    let (mut d, t) = song(&clips, d);
    d.project.track_mut(t).unwrap().volume = 0.25;
    let r = d.clips_to_notes(&Take::Track(t)).unwrap();
    assert_eq!((r.made, r.tracks.len(), r.groups.len()), (20, 2, 1));
    assert_eq!((notes(&d, r.tracks[0]).len(), notes(&d, r.tracks[1]).len()), (16, 4));
    assert_eq!(notes(&d, r.tracks[1])[0].start, 16.0);
    assert!(d.project.track(r.groups[0]).unwrap().volume == 0.25 && d.project.track(r.tracks[1]).unwrap().volume == 1.0);
    assert_eq!(d.project.parent_of(r.tracks[1]), Some(r.groups[0]));
}

fn sampler(d: &mut DawState, buf: Arc<AudioBuf>, ns: Vec<Note>, f: impl Fn(&mut SamplerSettings)) -> u64 {
    d.engine.unplug();
    d.project.bpm = 60.0;
    let t = d.project.add_track(TrackKind::Instrument, "S");
    d.load_sample_into(t, None, buf, "ah", None, Some((60, 0.0)));
    f(&mut d.project.track_mut(t).unwrap().instruments[0].sampler_mut().unwrap().settings);
    let id = d.project.new_id();
    d.project.track_mut(t).unwrap().clips.push(Clip { id, name: "p".into(), start: 1.0, len: 8.0, data: ClipData::Midi(ns), pattern: id, ..Default::default() });
    t
}

fn note(start: f64, len: f64, key: u8) -> Note {
    Note { start, len, key, vel: 127, ..Default::default() }
}

/// Notes become clips that can still be pitched; chords take more tracks, in a group.
#[test]
fn notes_become_clips() {
    let mut d = DawState::new();
    let b = tone(&d, C5, 2.0);
    let ns = vec![note(0.0, 1.0, 60), note(1.0, 1.0, 64), Note { vel: 64, ..note(2.0, 1.0, 55) }, note(4.0, 1.0, 60), note(4.0, 1.0, 67), note(7.5, 4.0, 62)];
    let t = sampler(&mut d, b, ns, |s| {
        s.pitch.algo = PitchAlgo::RubberBand;
        s.vel_sens = 1.0;
        s.release_ms = 5.0;
    });
    let before = render(&mut d, 9.0);
    let r = d.notes_to_clips(&Take::Track(t), None).unwrap();
    assert!(r.lost.is_empty(), "{:?}", r.lost);
    assert_eq!((r.made, r.tracks.len(), r.groups.len()), (6, 2, 1));
    let a = audio(&d, r.tracks[0]);
    assert_eq!(a.iter().map(|c| (c.0, c.2.cents)).collect::<Vec<_>>(), [(1.0, 0.0), (2.0, 400.0), (3.0, -500.0), (5.0, 0.0), (8.5, 200.0)]);
    assert!((a[2].3 - 64.0 / 127.0).abs() < 1e-4 && (a[4].1 - 0.5).abs() < 1e-6, "{a:?}");
    assert_eq!(audio(&d, r.tracks[1]).iter().map(|c| (c.0, c.2.cents)).collect::<Vec<_>>(), [(5.0, 700.0)]);
    let after = render(&mut d, 9.0);
    same(&d, &before, &after, &[(1.2, 1.8), (2.2, 2.8), (3.2, 3.8)]);
    let (p, q) = (heard(&d, &before, 5.2, 5.8).0, heard(&d, &after, 5.2, 5.8).0);
    assert!((p / q - 1.0).abs() < 0.1, "the chord: {p} {q}");
}

/// Resampled keys change their length, as Tape does; a mono sampler's notes end at the next one.
#[test]
fn resampled_mono_and_layers() {
    let mut d = DawState::new();
    let b = tone(&d, C5, 1.0);
    let t = sampler(&mut d, b, vec![note(0.0, 3.0, 72), note(4.0, 3.0, 60), note(4.5, 1.0, 62)], |s| (s.mono, s.vel_sens) = (true, 0.0));
    let r = d.notes_to_clips(&Take::Track(t), None).unwrap();
    let a = audio(&d, r.tracks[0]);
    assert_eq!((a.len(), a[0].2.engine, r.tracks.len()), (3, Engine::Tape, 1));
    assert!((a[0].1 - 0.5).abs() < 1e-3 && (a[1].1 - 0.5).abs() < 1e-3, "{a:?}");
}

/// No sampler: the sound one picks, unshifted for the first note.
#[test]
fn a_sound_of_ones_own() {
    let mut d = DawState::new();
    let b = tone(&d, C5, 1.0);
    let t = sampler(&mut d, b.clone(), vec![note(0.0, 0.5, 50), note(1.0, 0.5, 53)], |_| ());
    d.project.track_mut(t).unwrap().instruments.clear();
    assert!(d.notes_need_a_sound(&Take::Track(t)));
    assert!(d.notes_to_clips(&Take::Track(t), None).is_err() && !d.project.track(t).unwrap().mute);
    let r = d.notes_to_clips(&Take::Track(t), Some(Sound { buf: b, name: "mine".into(), path: None })).unwrap();
    assert_eq!(audio(&d, r.tracks[0]).iter().map(|c| c.2.cents).collect::<Vec<_>>(), [0.0, 300.0]);
}

/// The picture comes along: the same cells, the same place in the video.
#[test]
fn the_picture_comes_along() {
    let d = DawState::new();
    let b = tone(&d, C5, 1.0);
    let (mut d, t) = song(&[(b, 0.0, 1.0, 0.0, st(1.0))], d);
    if let ClipData::Audio(a) = &mut d.project.track_mut(t).unwrap().clips[0].data {
        a.video = Some("v.mp4".into());
    }
    d.project.video.scenes.push(crate::video::model::Scene::auto(1, "S", &[t]));
    let r = d.clips_to_notes(&Take::Track(t)).unwrap();
    assert_eq!(d.project.track(r.tracks[0]).unwrap().instruments[0].video, Some("v.mp4".into()));
    assert_eq!(d.project.video.scenes[0].grid.slots.iter().map(|s| (s.track, s.col, s.row)).collect::<Vec<_>>(), [(t, 0, 0), (r.tracks[0], 0, 0)]);
    let c = d.notes_to_clips(&Take::Track(r.tracks[0]), None).unwrap();
    let ClipData::Audio(a) = &d.project.track(c.tracks[0]).unwrap().clips[0].data else { panic!() };
    assert_eq!((a.video.clone(), a.video_at), (Some("v.mp4".into()), VideoAt::default()));
}
