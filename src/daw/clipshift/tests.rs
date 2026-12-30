use super::*;
use crate::daw::project::{Fade, TrackKind};
use crate::daw::{file, DawState};

/// `secs` of a tone that jumps from `a` to `b` Hz in the middle.
fn two_tones(sr: u32, secs: f64, a: f64, b: f64) -> Arc<AudioBuf> {
    let n = (secs * sr as f64) as usize;
    let mut ph = 0.0f64;
    let x = (0..n)
        .map(|i| {
            ph += if i < n / 2 { a } else { b } / sr as f64;
            (ph * std::f64::consts::TAU).sin() as f32 * 0.5
        })
        .collect();
    Arc::new(AudioBuf::from_channels(vec![x], sr))
}

fn hz(x: &[f32], sr: f64) -> f64 {
    let up: Vec<usize> = x.windows(2).enumerate().filter(|(_, w)| w[0] <= 0.0 && w[1] > 0.0).map(|(i, _)| i).collect();
    (up.len() as f64 - 1.0) / (up[up.len() - 1] - up[0]) as f64 * sr
}

/// A song at 60 bpm (a beat is a second) with a clip on beat 2: 4 s of 300 then 600 Hz.
fn song() -> (DawState, u64) {
    let mut d = DawState::new();
    d.project.bpm = 60.0;
    let sr = d.engine.sample_rate();
    let t = d.project.add_track(TrackKind::Audio, "A");
    let id = d.project.new_id();
    let a = AudioClip { buf: two_tones(sr, 4.0, 300.0, 600.0), offset: 0, gain: 1.0, path: None, video: Some("v.mp4".into()), video_at: VideoAt { secs: 10.0, ..Default::default() }, moves: Default::default(), shift: Default::default(), fade_in: Fade { len: 0.5, curve: 0.0 }, fade_out: Default::default() };
    d.project.track_mut(t).unwrap().clips.push(Clip { id, name: "c".into(), start: 2.0, len: 4.0, data: ClipData::Audio(a), ..Default::default() });
    (d, id)
}

fn audio(d: &DawState, id: u64) -> &AudioClip {
    let ClipData::Audio(a) = &d.project.clip(id).unwrap().1.data else { panic!() };
    a
}

/// The pitch heard in the song from `a` to `b` seconds.
fn heard(d: &DawState, a: f64, b: f64) -> f64 {
    let sr = d.engine.sample_rate();
    let out = crate::daw::engine::Shared::offline(sr).render_offline(&d.project.snapshot(), (b * sr as f64) as u64, &|_| {});
    hz(&out.channels[0][(a * sr as f64) as usize..], sr as f64)
}

/// The video's time shown at `t` seconds of the song.
fn shown(d: &DawState, t: f64) -> f64 {
    let s = crate::video::snap::VideoSnap::build(&d.project);
    let e = s.layers.iter().flat_map(|l| l.events.iter()).find(|e| e.start <= t && e.end > t).unwrap().clone();
    e.src_start + (t - e.start) * e.rate
}

fn near(a: f64, b: f64, by: f64) {
    assert!((a - b).abs() <= by, "{a} is not {b}");
}

/// Every engine makes the length asked for, at the pitch asked for.
#[test]
fn engines_reach_pitch_and_length() {
    let src = two_tones(44100, 2.0, 220.0, 220.0);
    let mut off = Vec::new();
    for e in Engine::ALL {
        let s = Shift { engine: e, ..Default::default() }.with_stretch(1.5).with_cents(if e == Engine::Tape { -700.0 } else { 300.0 });
        let out = render(&src, (0, src.len()), &s);
        near(out.len() as f64, src.len() as f64 * s.stretch, 1.0);
        let n = out.len();
        let got = 1200.0 * (hz(&out.channels[0][n / 4..n * 3 / 4], 44100.0) / 220.0).log2();
        // (grains are rough by nature)
        if e != Engine::Grains && (got - s.cents).abs() > 12.0 {
            off.push((e, got));
        }
        assert!(out.peak() > 0.2 && out.channels[0].iter().all(|x| x.is_finite()), "{e:?}");
    }
    assert!(off.is_empty(), "{off:?}");
}

#[test]
fn settings_stay_sound() {
    let tape = Shift::default().with_engine(Engine::Tape);
    near(tape.with_cents(1200.0).stretch, 0.5, 1e-9);
    near(tape.with_stretch(2.0).cents, -1200.0, 1e-6);
    near(tape.with_cents(4800.0).stretch, 0.1, 1e-9);
    near(Shift { cents: 1200.0, ..Default::default() }.with_engine(Engine::Tape).stretch, 0.5, 1e-9);
    let wild = Shift { cents: f64::NAN, stretch: -3.0, ..Default::default() }.checked();
    assert_eq!((wild.cents, wild.stretch), (0.0, 0.1));
    assert_eq!(Shift { cents: 1e9, stretch: f64::INFINITY, ..Default::default() }.checked(), Shift { cents: 4800.0, ..Default::default() });
    assert_eq!(Shift { cents: 300.0, stretch: 1.5, ..Default::default() }.text(), "+3 st · 150%");
    assert_eq!(Shift { cents: -1225.0, ..Default::default() }.text(), "-12.25 st");
    assert_eq!(Shift::default().text(), "");
}

/// Pitch leaves length and picture alone; a stretch takes both, and reset gives back the very
/// same sound.
#[test]
fn pitched_and_stretched_in_the_song() {
    let (mut d, id) = song();
    let was = audio(&d, id).buf.clone();
    assert_eq!(d.shift_clips(&[id], |s| s.with_cents(1200.0)), 1);
    d.finish_clips();
    assert_eq!(d.project.clip(id).unwrap().1.len, 4.0);
    near(heard(&d, 2.6, 3.8), 600.0, 4.0);
    near(shown(&d, 5.0), 13.0, 1e-6);
    d.shift_clips(&[id], |s| s.with_cents(0.0).with_stretch(2.0));
    d.finish_clips();
    let c = d.project.clip(id).unwrap().1;
    near(c.len, 8.0, 1e-9);
    near(audio(&d, id).fade_in.len, 1.0, 1e-9);
    // (the tone changes 4 s in now)
    near(heard(&d, 4.0, 5.8), 300.0, 3.0);
    near(heard(&d, 6.4, 9.0), 600.0, 4.0);
    near(shown(&d, 6.0), 12.0, 1e-6);
    d.shift_clips(&[id], |_| Shift::default());
    d.finish_clips();
    let a = audio(&d, id);
    assert!(Arc::ptr_eq(&a.buf, &was) && a.offset == 0 && a.video_at == VideoAt { secs: 10.0, ..Default::default() });
    near(d.project.clip(id).unwrap().1.len, 4.0, 1e-9);
}

/// Cutting a clip gives the same whether its stretch is made already or not.
#[test]
fn split_before_and_after_the_render() {
    for made in [false, true] {
        let (mut d, id) = song();
        d.shift_clips(&[id], |s| s.with_stretch(2.0));
        if made {
            d.finish_clips();
        }
        let (t, c) = d.project.clip(id).map(|(t, c)| (t.id, c.clone())).unwrap();
        let right = d.split_one(t, &c, 7.0);
        d.finish_clips();
        near(heard(&d, 6.2, 6.9), 600.0, 5.0);
        near(heard(&d, 7.1, 9.5), 600.0, 4.0);
        let sr = d.engine.sample_rate() as f64;
        near(audio(&d, right).plain().0 as f64 / sr, 2.5, 1e-4);
        near(shown(&d, 8.0), 13.0, 1e-3);
        // the left edge out again, on the original's terms
        let ClipData::Audio(a) = &mut d.project.clip_mut(right).unwrap().data else { panic!() };
        a.set_plain_offset(1000);
        assert_eq!(a.plain().0, 1000);
    }
}

/// Saved as the original and its settings: opened again it is the same song, not an edit.
#[test]
fn saved_with_the_original() {
    let (mut d, id) = song();
    d.shift_clips(&[id], |s| s.with_stretch(0.7).with_cents(-250.0));
    d.finish_clips();
    d.checkpoint();
    d.set_clip_flip(&[id], Some(crate::video::model::FlipMode::AlwaysH));
    d.checkpoint();
    d.undo();
    assert!(d.project.clip(id).unwrap().1.flip.is_none(), "one step");
    d.redo();
    d.finish_clips();
    let (t, c) = d.project.clip(id).map(|(t, c)| (t.id, c.clone())).unwrap();
    d.split_one(t, &c, 3.0);
    let dir = std::env::temp_dir().join(format!("karvus_shift_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("s.karvus");
    file::save(&mut d, &p).unwrap();
    let mut e = DawState::new();
    file::load(&mut e, &p).unwrap();
    e.mark_saved();
    e.settle();
    assert!(!e.unsaved(), "making the sounds is not an edit");
    let find = |d: &DawState| d.project.tracks.iter().flat_map(|t| &t.clips).filter_map(|c| if let ClipData::Audio(a) = &c.data { Some((c.start, c.len, c.flip.unwrap(), a.plain(), a.shift.want, a.original().len(), a.buf.len())) } else { None }).collect::<Vec<_>>();
    assert_eq!(find(&d), find(&e));
    assert_eq!(find(&e).len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Undo and redo, also while a sound is still being made; the history keeps no renders.
#[test]
fn undo_brings_the_sound_back() {
    let (mut d, id) = song();
    d.checkpoint();
    d.shift_clips(&[id], |s| s.with_cents(500.0));
    d.checkpoint();
    d.undo();
    d.finish_clips();
    near(heard(&d, 2.6, 3.8), 300.0, 2.0);
    d.redo();
    d.finish_clips();
    near(heard(&d, 2.6, 3.8), 300.0 * (5.0f64 / 12.0).exp2(), 4.0);
    d.shift_clips(&[id], |s| s.with_cents(700.0));
    d.finish_clips();
    d.checkpoint();
    d.undo();
    d.finish_clips();
    near(heard(&d, 2.6, 3.8), 300.0 * (5.0f64 / 12.0).exp2(), 4.0);
}

/// Of a long recording only the part around the clip is shifted, and more when it grows.
#[test]
fn long_sounds_are_shifted_in_parts() {
    let (mut d, id) = song();
    let sr = 8000u32;
    let ClipData::Audio(a) = &mut d.project.clip_mut(id).unwrap().data else { panic!() };
    (a.buf, a.offset, a.fade_in) = (two_tones(sr, 1200.0, 300.0, 600.0), 598 * sr as usize, Default::default());
    d.shift_clips(&[id], |s| s.with_engine(Engine::Tape).with_stretch(2.0));
    d.finish_clips();
    let a = audio(&d, id);
    assert!(a.buf.duration_secs() < 120.0, "{}", a.buf.duration_secs());
    assert_eq!(a.plain().0, 598 * sr as usize);
    let at = a.offset + 2 * sr as usize;
    near(hz(&a.buf.channels[0][at..at + sr as usize], sr as f64), 150.0, 1.0);
    near(hz(&a.buf.channels[0][at + 3 * sr as usize..at + 4 * sr as usize], sr as f64), 300.0, 1.0);
    near(a.video_at.time(a.offset as f64 / sr as f64), 608.0, 1e-6);
    // longer than what was made
    d.project.clip_mut(id).unwrap().len = 300.0;
    d.finish_clips();
    let a = audio(&d, id);
    assert!(a.buf.len() - a.offset >= 300 * sr as usize && a.plain().0 == 598 * sr as usize);
}

/// The keys work on the selected audio clips, one undo step each.
#[test]
fn keys_pitch_the_selection() {
    let (mut d, id) = song();
    d.select_clips(vec![id]);
    d.pitch_clips(100.0);
    d.pitch_clips(1200.0);
    d.pitch_clips(-1.0);
    assert_eq!(audio(&d, id).shift.want.cents, 1299.0);
    d.checkpoint();
    d.undo();
    assert_eq!(audio(&d, id).shift.want.cents, 1300.0);
}

/// Backwards: the part a clip plays turns round where it is, with its picture, a pitch and a
/// stretch; edits and files keep it, and turning it round again is exact.
#[test]
fn backwards() {
    let (mut d, id) = song();
    let sr = d.engine.sample_rate() as usize;
    if let Some(c) = d.project.clip_mut(id) {
        c.len = 2.0;
        let ClipData::Audio(a) = &mut c.data else { panic!() };
        a.offset = sr;
        a.fade_in = Default::default();
    }
    let was = audio(&d, id).clone();
    assert_eq!(d.reverse_clips(&[id]), 1);
    d.finish_clips();
    assert!(Arc::ptr_eq(audio(&d, id).original(), &was.buf), "still the same sample");
    near(heard(&d, 2.05, 2.95), 600.0, 3.0);
    near(heard(&d, 3.05, 3.95), 300.0, 3.0);
    near(shown(&d, 2.0), 13.0, 1e-3);
    near(shown(&d, 3.5), 11.5, 1e-3);
    // stretched and pitched as well
    d.shift_clips(&[id], |s| s.with_stretch(2.0).with_cents(1200.0));
    d.finish_clips();
    near(heard(&d, 2.2, 3.8), 1200.0, 15.0);
    near(heard(&d, 4.2, 5.8), 600.0, 10.0);
    near(shown(&d, 4.0), 12.0, 1e-3);
    d.shift_clips(&[id], |s| s.with_stretch(1.0).with_cents(0.0));
    // cut in two: the second half goes on
    let (t, c) = d.project.clip(id).map(|(t, c)| (t.id, c.clone())).unwrap();
    let right = d.split_one(t, &c, 3.5);
    d.finish_clips();
    near(heard(&d, 3.55, 3.95), 300.0, 5.0);
    near(shown(&d, 3.75), 11.25, 1e-3);
    // turned round by itself, the second half is the sound's 1 to 1.5 s
    d.reverse_clips(&[right]);
    d.finish_clips();
    let a = audio(&d, right);
    assert!(a.shift.want.is_plain() && a.plain().0.abs_diff(sr) <= 1);
    near(shown(&d, 3.5), 11.0, 1e-3);
    let dir = std::env::temp_dir().join(format!("karvus_back_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("s.karvus");
    file::save(&mut d, &p).unwrap();
    let mut e = DawState::new();
    file::load(&mut e, &p).unwrap();
    e.finish_clips();
    near(heard(&e, 2.05, 2.95), 600.0, 3.0);
    near(shown(&e, 2.5), 12.5, 1e-3);
    let _ = std::fs::remove_dir_all(&dir);
    // there and back
    let (mut d, id) = song();
    let was = audio(&d, id).plain();
    d.reverse_clips(&[id]);
    d.finish_clips();
    d.reverse_clips(&[id]);
    d.finish_clips();
    let now = audio(&d, id).plain();
    assert!(now.0 == was.0 && !now.1.back && (now.1.secs - was.1.secs).abs() < 1e-9);
}

/// Of a long recording only the part around the clip is turned round: the right one.
#[test]
fn backwards_in_a_long_recording() {
    let (mut d, id) = song();
    let sr = d.engine.sample_rate();
    if let Some(c) = d.project.clip_mut(id) {
        c.len = 2.0;
        let ClipData::Audio(a) = &mut c.data else { panic!() };
        (a.buf, a.offset, a.fade_in) = (two_tones(sr, 300.0, 300.0, 600.0), 149 * sr as usize, Default::default());
    }
    d.reverse_clips(&[id]);
    d.finish_clips();
    assert!(audio(&d, id).buf.duration_secs() < 100.0);
    near(heard(&d, 2.05, 2.95), 600.0, 3.0);
    near(heard(&d, 3.05, 3.95), 300.0, 3.0);
}
