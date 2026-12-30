use super::*;
use crate::dsp::stretch::Rng;

const SR: u32 = 44_100;

/// A snare-like hit as it comes out of a show: 40 ms late, quiet, with rumble and hiss around it.
pub fn raw_hit() -> AudioBuf {
    let mut r = Rng(5);
    let on = (0.04 * SR as f32) as usize;
    let x: Vec<f32> = (0..SR as usize * 9 / 10)
        .map(|i| {
            let t = i as f32 / SR as f32;
            let back = 0.0015 * r.bi() + 0.05 * (std::f32::consts::TAU * 24.0 * t).sin();
            if i < on {
                return back;
            }
            let u = t - 0.04;
            back + 0.25 * (-u * 22.0).exp() * (u * 90.0).min(1.0) * (0.6 * r.bi() + 0.5 * (std::f32::consts::TAU * 190.0 * u).sin())
        })
        .collect();
    AudioBuf::from_channels(vec![x], SR)
}

/// A held note over the whole length.
fn sung(secs: f32) -> AudioBuf {
    let x = (0..(secs * SR as f32) as usize)
        .map(|i| {
            let t = i as f32 / SR as f32;
            (1..12).map(|k| 0.3 / k as f32 * (std::f32::consts::TAU * 262.0 * k as f32 * t).sin()).sum::<f32>() * (t * 60.0).min(1.0)
        })
        .collect();
    AudioBuf::from_channels(vec![x], SR)
}

fn low_energy(b: &AudioBuf) -> f32 {
    let c = measure::curve_of(&b.mono(), b.sample_rate);
    10.0 * (0..5).map(|i| 10f32.powf(c[i] / 10.0)).sum::<f32>().log10()
}

fn noise_db(b: &AudioBuf, from: f32, to: f32) -> f32 {
    let at = |s: f32| (s * SR as f32) as usize;
    let x = clean::filtfilt_highpass(&b.mono()[at(from)..at(to)], SR, 1000.0);
    db((x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt())
}

#[test]
fn a_raw_hit_is_improved() {
    let b = raw_hit();
    let (out, r, p) = improve(&b, &Settings::default(), None).unwrap();
    assert!(p.kind.is_drum(), "{:?}", p.kind);
    assert!(r.noisy, "the hiss is found ({})", r.floor_db);
    // starts at the hit, and the empty end is gone
    let start = cut(&p, b.len(), SR).0 as f32 / SR as f32;
    assert!((0.036..0.045).contains(&start), "starts at {start}");
    assert!(out.len() < b.len() * 3 / 4);
    assert!(low_energy(&out) < low_energy(&b) - 15.0, "{} -> {}", low_energy(&b), low_energy(&out));
    assert!((db(out.peak()) + 1.0).abs() < 0.1, "peak {}", db(out.peak()));
    assert!(out.channels[0][0].abs() < 0.05, "no click at the start");
}

#[test]
fn background_goes_the_hit_stays() {
    let b = raw_hit();
    let (_, r, mut p) = improve(&b, &Settings::default(), None).unwrap();
    p.values[TRIM] = 0.0;
    p.values[RUMBLE] = 0.0;
    p.values[DENOISE_AMT] = 80.0;
    p.values[DENOISE_DEPTH] = 24.0;
    let out = clean_up(&b, &p);
    assert_eq!(out.len(), b.len());
    let (was, is) = (noise_db(&b, 0.6, 0.85), noise_db(&out, 0.6, 0.85));
    assert!(is < was - 10.0, "background {was} -> {is}");
    let (was, is) = (noise_db(&b, 0.042, 0.08), noise_db(&out, 0.042, 0.08));
    assert!((is - was).abs() < 1.0, "hit {was} -> {is}");
    assert_eq!(r.len, b.len());
}

/// What is usual already hardly changes.
#[test]
fn a_finished_sound_is_left_alone() {
    let mut r = Rng(9);
    // noise given the envelopes and the balance of the usual snare
    let to = Kind::Snare.usual();
    let x: Vec<f32> = (0..SR as usize * 35 / 100).map(|i| if i < 2 { 0.0 } else { 0.5 * r.bi() }).collect();
    let mut b = AudioBuf::from_channels(vec![x], SR);
    for _ in 0..4 {
        b = equalize(&b, &tone_gains(&measure::curve_of(&b.mono(), SR), to, 1.0, 40.0, 40.0, 0.0, true));
        b = reshape(&b, 0, to, 1.0, 1.0);
    }
    clean::normalize(&mut b, -1.0);
    let (_, _, p) = improve(&b, &Settings { kind: Some(Kind::Snare), ..Default::default() }, None).unwrap();
    assert!(p.values[TONE_AMT] < 12.0 && p.values[SHAPE_AMT] < 10.0 && p.values[PUNCH_DB] < 3.0 && p.values[PUSH] <= 1.0 && p.values[DENOISE_AMT] == 0.0, "{:?}\n{:?}", p.values, p.why);
}

#[test]
fn a_held_note_is_no_background() {
    let b = sung(0.8);
    let (out, r, p) = improve(&b, &Settings::default(), None).unwrap();
    assert_eq!(p.kind, Kind::Voice);
    assert!(!r.noisy, "floor {}", r.floor_db);
    assert!(!p.on(SHAPE) && !p.on(PUNCH));
    let level = |b: &AudioBuf| b.rms() / b.peak();
    assert!((db(level(&out)) - db(level(&b))).abs() < 2.0);
    let hz = measure::measure(&out).unwrap().hz.unwrap();
    assert!((hz - 262.0).abs() < 2.0, "{hz}");
}

#[test]
fn odd_sounds_are_no_panic() {
    let one = |v: Vec<f32>| AudioBuf::from_channels(vec![v], SR);
    let s = Settings { amount: 100.0, ..Default::default() };
    for b in [one(vec![]), one(vec![0.5]), one(vec![0.0; 5000]), one(vec![f32::NAN; 5000])] {
        assert!(improve(&b, &s, None).is_err());
    }
    let long = AudioBuf::new(1, SR as usize * 61, SR);
    assert!(improve(&long, &s, None).unwrap_err().contains("60 seconds"));
    let mut wild = raw_hit();
    wild.channels[0][3000] = f32::INFINITY;
    wild.channels[0][3001] = f32::NAN;
    for b in [wild, one(vec![1.0; 64]), one((0..200).map(|i| (i % 7) as f32 - 3.0).collect()), AudioBuf { sample_rate: 8000, ..raw_hit() }, AudioBuf { sample_rate: 192_000, ..raw_hit() }] {
        for kind in Kind::ALL {
            // everything on, at both ends of its range
            for top in [false, true] {
                let mut s = Settings { kind: Some(kind), ..s.clone() };
                for (i, (_, d)) in PARAMS.iter().enumerate() {
                    s.set(i, if d.kind == PK::Toggle || top { d.max } else { d.min });
                }
                if let Ok((out, _, _)) = improve(&b, &s, None) {
                    assert!(!out.is_empty() && out.channels[0].iter().all(|v| v.is_finite() && v.abs() <= 100.0));
                }
            }
        }
    }
}

#[test]
fn values_set_by_hand_stay() {
    let r = measure::measure(&raw_hit()).unwrap();
    let mut s = Settings::default();
    s.set(PUNCH_DB, 11.0);
    s.set(RUMBLE, 0.0);
    s.set(TONE_AMT, f32::NAN);
    for (kind, amount) in [(None, 10.0), (Some(Kind::Hat), 100.0), (Some(Kind::Voice), 50.0)] {
        (s.kind, s.amount) = (kind, amount);
        let p = plan(&r, &s, None);
        assert!(p.values[PUNCH_DB] == 11.0 && !p.on(RUMBLE));
    }
    assert!(!s.is_own(TONE_AMT));
    // more of it: the automatic ones go further
    let at = |amount| plan(&r, &Settings { amount, ..Default::default() }, None).values;
    let (lo, hi) = (at(30.0), at(100.0));
    assert!(hi[TONE_AMT] > lo[TONE_AMT] && hi[SHAPE_AMT] >= lo[SHAPE_AMT] && hi[DENOISE_AMT] > lo[DENOISE_AMT]);
}

#[test]
fn stereo_stays_in_place() {
    let m = raw_hit();
    let b = AudioBuf::from_channels(vec![m.channels[0].clone(), m.channels[0].iter().map(|s| s * 0.5).collect()], SR);
    let (_, r, mut p) = improve(&b, &Settings { amount: 100.0, ..Default::default() }, None).unwrap();
    // (saturation and the harsh spots work on each side alone)
    p.values[WARMTH] = 0.0;
    p.values[HARSH] = 0.0;
    let out = render(&b, &r, &p, None);
    let side = |c: usize| (out.channels[c].iter().map(|s| s * s).sum::<f32>()).sqrt();
    assert!((side(0) / side(1) - 2.0).abs() < 0.02, "{}", side(0) / side(1));
}

#[test]
fn a_search_comes_closer() {
    let b = raw_hit();
    let r = measure::measure(&b).unwrap();
    let p = plan(&r, &Settings::default(), None);
    let run = || search::find(&b, &r, &p, None, &Default::default(), &Default::default()).unwrap();
    let (a, c) = (run(), run());
    assert!(a.after < a.before * 0.95, "{} -> {}", a.before, a.after);
    assert_eq!(a.values, c.values, "the same every time");
    let mut s = Settings::default();
    a.values.iter().for_each(|(i, v)| s.set(*i, *v));
    let out = render(&b, &r, &plan(&r, &s, None), None);
    let p2 = plan(&r, &s, None);
    let d = distance(&measure::shape_of(&out.mono()[onset(&r, &p2)..], SR), p.kind.usual());
    assert!((d - a.after).abs() < 0.6, "what it found is what is heard: {d} {}", a.after);
    let stop = std::sync::atomic::AtomicBool::new(true);
    assert!(search::find(&b, &r, &p, None, &Default::default(), &stop).is_none());
}

/// Toward a sound of one's own: its balance and length are followed.
#[test]
fn a_reference_is_followed() {
    let to = {
        let mut r = Rng(3);
        let x: Vec<f32> = (0..SR as usize / 4).map(|i| 0.7 * (-(i as f32) / SR as f32 * 60.0).exp() * r.bi()).collect();
        reference(&AudioBuf::from_channels(vec![clean::filtfilt_highpass(&x, SR, 3000.0)], SR)).unwrap()
    };
    let b = raw_hit();
    let r = measure::measure(&b).unwrap();
    let s = Settings { amount: 100.0, ..Default::default() };
    let shape = |to: Option<&Shape>| {
        let p = plan(&r, &s, to);
        measure::shape_of(&render(&b, &r, &p, to).mono()[onset(&r, &p)..], SR)
    };
    assert!(distance(&shape(Some(&to)), &to) < distance(&shape(None), &to) - 2.0);
}

#[test]
fn table_and_presets_are_sound() {
    assert_eq!(PARAMS.len(), COUNT);
    let mut seen: Vec<usize> = Step::ALL.iter().flat_map(|s| [s.params().0, s.params().1].into_iter().chain(s.params().2.iter().copied())).collect();
    seen.sort();
    assert_eq!(seen, (0..COUNT).collect::<Vec<_>>(), "every value has its place");
    for p in crate::presets::factory_improvers() {
        for (k, v) in &p.settings.own {
            let d = &PARAMS[param(k).unwrap_or_else(|| panic!("{}: no {k}", p.name))].1;
            assert!((d.min..=d.max).contains(v), "{}: {k}", p.name);
        }
    }
    let mut s: Settings = serde_json::from_str(r#"{"amount":1e9,"own":{"punch_db":900,"nonsense":3}}"#).unwrap();
    s.sanitize();
    assert_eq!((s.amount, s.own.len(), s.own["punch_db"]), (100.0, 1, 18.0));
    let mut now = Settings { kind: Some(Kind::Clap), ..Default::default() };
    now.set(END, 300.0);
    let s = crate::presets::apply_improver(&now, &crate::presets::factory_improvers()[1]);
    assert_eq!((s.kind, s.own["end_ms"], s.own["tone"]), (Some(Kind::Clap), 300.0, 0.0));
}

/// Its own result isn't improved again, and a new sound starts afresh.
#[test]
fn the_studio_waits_after_apply() {
    use std::sync::Arc;
    let mut st = studio::Studio::default();
    let b = Arc::new(raw_hit());
    let settle = |st: &mut studio::Studio, b: &Arc<AudioBuf>, generation, range| {
        for _ in 0..3000 {
            st.tick(b, generation, range, false);
            if !st.busy() && (st.is_current() || st.note.is_some()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("never done");
    };
    settle(&mut st, &b, 1, None);
    st.settings.set(END, 200.0);
    st.settings.set(PUNCH_DB, 6.0);
    settle(&mut st, &b, 1, None);
    let o = st.output.as_ref().unwrap();
    assert_eq!(o.buf.len(), o.cut.1 - o.cut.0);
    let out = o.buf.clone();
    st.applied = Some(2);
    for _ in 0..20 {
        assert!(!st.tick(&out, 2, None, false) && !st.busy());
    }
    // a part of the next sound: the cut is found anew, the punch stays
    settle(&mut st, &b, 3, Some((1000, 20_000)));
    assert_eq!(st.input.as_ref().unwrap().buf.len(), 19_000);
    assert!(!st.settings.is_own(END) && st.settings.is_own(PUNCH_DB));
    let silent = Arc::new(AudioBuf::new(1, 10_000, SR));
    settle(&mut st, &silent, 4, None);
    assert!(st.note.is_some() && st.output.is_none());
}

/// Noise from before the hit goes, however long the way up to it seems.
#[test]
fn a_late_hit_starts_at_the_hit() {
    let mut b = raw_hit();
    let mut r = Rng(8);
    for v in &mut b.channels[0][..1700] {
        *v += 0.02 * r.bi();
    }
    let r = measure::measure(&b).unwrap();
    let ms = r.hit.0 as f32 * 1000.0 / SR as f32;
    assert!((35.0..46.0).contains(&ms), "{ms}");
}

/// The picture of an improved part of a sound is cut as the sound is.
#[test]
fn the_picture_follows_the_cut() {
    use crate::video::timemap::TimeMap;
    let mut map = TimeMap::identity(100_000, 1000);
    let part = studio::picture(&map, (20_000, 60_000), (5000, 15_000));
    assert_eq!(part.segs.iter().map(|s| s.len).sum::<usize>(), 10_000);
    assert_eq!(part.segs[0].src, Some((25.0, 35.0)));
    map.splice(20_000, 60_000, part);
    let after = map.slice(30_000, 70_000);
    assert_eq!((after.segs[0].src, after.segs[0].len), (Some((60.0, 100.0)), 40_000));
}
