use super::settings::*;
use super::*;
use std::f64::consts::TAU;

const SR: f64 = 44100.0;

fn buf(x: Vec<f32>) -> AudioBuf {
    AudioBuf::from_channels(vec![x], SR as u32)
}

/// Four notes with eight harmonics each, two seconds.
fn tones() -> Arc<Target> {
    let x = (0..88200).map(|i| {
        let t = i as f64 / SR;
        let f = if t < 1.0 { 220.0 } else { 330.0 };
        let v: f64 = (1..=8).map(|h| h as f64).map(|h| (TAU * f * h * t + h).sin() * 0.25 / h).sum();
        (v * (t % 0.5 * 50.0).min(1.0) * (-(t % 0.5) * 2.0).exp()) as f32
    });
    Arc::new(Target::sound(&buf(x.collect())).unwrap())
}

/// Half a second of a G with twelve harmonics.
fn clip() -> Wave {
    let x = (0..22050).map(|i| {
        let t = i as f64 / SR;
        let v: f64 = (1..=12).map(|h| h as f64).map(|h| (TAU * 196.0 * h * t).sin() * (-h * 0.3).exp()).sum();
        (v * 0.3 * (-t).exp()) as f32
    });
    Wave::Sound(Arc::new(Sound::new("clip", &buf(x.collect())).unwrap()))
}

fn request(target: &Arc<Target>, wave: Wave, mode: Mode, f: impl FnOnce(&mut Setup)) -> Request {
    let mut setup = Setup { mode, ..Default::default() };
    setup.knobs.partials = 200.0;
    f(&mut setup);
    Request { range: (0, target.len()), target: target.clone(), wave, zones: vec![], setup, band: None, song: None }
}

fn run(r: &Request) -> Rendered {
    render(r, &Cache::default(), &Ctl::default()).unwrap().unwrap()
}

/// A sine with the phases followed gives the sound back.
#[test]
fn sine_rebuilds_a_tone() {
    let r = run(&request(&tones(), Wave::Shape(Shape::Sine), Mode::Cycle, |_| {}));
    let m = r.close.unwrap();
    assert!(m.snr > 20.0 && m.spectral > 90.0, "{m:?}");
    let same = compare(&r.mix.channels[0], &r.mix.channels[0], SR);
    assert!(same.spectral > 99.99, "{same:?}");
}

/// The numbers of the web page's engine (dsp.js) for the same sounds and settings.
#[test]
fn matches_the_web_page() {
    let t = tones();
    let shape = |s| Wave::Shape(s);
    type Case = (&'static str, Wave, Mode, fn(&mut Setup), [f64; 3], [f32; 5]);
    let cases: Vec<Case> = vec![
        ("sine", shape(Shape::Sine), Mode::Cycle, |_| {}, [93.2170, 21.0871, 0.322449], [0.478576, -0.380742, 0.252887, -0.098894, -0.323148]),
        ("square", shape(Shape::Square), Mode::Cycle, |_| {}, [75.8409, 12.0736, 0.326347], [0.470401, -0.294981, 0.283416, -0.101873, -0.286408]),
        ("multires", shape(Shape::Saw), Mode::Cycle, |s| (s.knobs.multires, s.knobs.win) = (true, Window::Bh), [74.8781, 11.7310, 0.295480], [0.425557, -0.293407, 0.229368, -0.094010, -0.270828]),
        ("morph", Wave::Morph, Mode::Scan, |_| {}, [64.9200, 7.8104, 0.265931], [0.428115, -0.122290, 0.216287, -0.120158, -0.214449]),
        ("cycle", clip(), Mode::Cycle, |_| {}, [76.4685, 12.2704, 0.285668], [0.402770, -0.359997, 0.172482, -0.055482, -0.212697]),
        ("sine-like", clip(), Mode::Cycle, |s| s.cycle_from = CycleFrom::Sine, [76.4656, 12.2694, 0.285670], [0.402751, -0.359982, 0.172478, -0.055478, -0.212693]),
        ("pitch-tracked", clip(), Mode::Scan, |s| (s.knobs.frame_size, s.knobs.frames, s.knobs.scan_by) = (FrameSize::Pitch, 16, ScanBy::Lfo), [76.4685, 12.2721, 0.285585], [0.401584, -0.361562, 0.172384, -0.055484, -0.212884]),
        ("loop", clip(), Mode::Loop, |s| (s.pos, s.knobs.loop_ms) = (0.2, 100.0), [63.6974, 0.0328, 0.273708], [-0.154668, 0.006648, 0.067749, 0.171318, -0.063482]),
        ("one-shot", clip(), Mode::Oneshot, |_| {}, [22.0389, 1.5442, 0.158228], [0.531080, -0.000617, 0.165705, 0.000000, 0.000137]),
        ("formants", clip(), Mode::Loop, |s| s.knobs.formant = true, [76.9431, 0.0201, 0.249824], [-0.348576, -0.095703, -0.041510, -0.246392, 0.292146]),
        ("grid", clip(), Mode::Oneshot, |s| (s.knobs.grid, s.knobs.gate) = (Grid::N16, 60.0), [41.5772, 0.0166, 0.223890], [-0.168571, 0.000000, 0.000000, -0.112987, 0.254264]),
        ("melody", clip(), Mode::Loop, |s| (s.knobs.amode, s.knobs.glide) = (Follow::Melody, 1.5), [73.4337, 0.1564, 0.234100], [0.523998, -0.206472, 0.388743, -0.376565, 0.262509]),
    ];
    for (name, wave, mode, set, [spectral, snr, rms], at) in cases {
        let r = run(&request(&t, wave, mode, set));
        let x = &r.mix.channels[0];
        let m = r.close.unwrap();
        let level = (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
        let got = [1000, 20000, 44100, 61000, 80001].map(|i: usize| x[i]);
        let all = format!("{name}: {m:?} {level} {got:?}, wanted {spectral} {snr} {rms} {at:?}");
        assert!((m.spectral - spectral).abs() < 0.05 && (m.snr - snr).abs() < 0.05 && (level - rms).abs() < 1e-3, "{all}");
        assert!(got.iter().zip(&at).all(|(a, b)| (a - b).abs() < 3e-3), "{all}");
    }
    let e = rhythm::Onsets::of(&t.mono, SR);
    assert_eq!(e.pick(&t.mono, 1.0), [21984, 44032, 65696, 87744]);
    let (bpm, beat) = e.tempo();
    assert!(bpm == 120.0 && (beat - 0.499229).abs() < 1e-5, "{bpm} {beat}");
    let r = run(&request(&t, Wave::Target, Mode::Cycle, |_| {}));
    let notes: Vec<_> = to_notes(&r.an, 2, None).iter().map(|n| (n.key as u8, n.vel as u8, (n.t0 * 1e4).round(), (n.t1 * 1e4).round())).collect();
    assert_eq!(notes, [(57, 127, 0.0, 10217.0), (69, 111, 0.0, 9985.0), (64, 127, 9985.0, 20434.0), (76, 111, 10217.0, 20434.0)]);
    let (x, found) = carrier::timbre(&t.mono, SR, 1, &Ctl::default()).unwrap().unwrap();
    assert_eq!(found, 43);
    for (i, v) in [(100, 0.56835), (500, 0.01088), (900, -0.53620), (1500, -0.65887)] {
        assert!((x[i] - v).abs() < 1e-3, "{i}: {} {v}", x[i]);
    }
}

fn loud(r: &Rendered) -> bool {
    r.mix.channels.iter().all(|c| c.iter().all(|v| v.is_finite() && v.abs() <= 1.0) && c.iter().any(|v| v.abs() > 0.05))
}

#[test]
fn every_mode_and_preset_sounds() {
    let mono = tones();
    // the same with sides: one tone left, the other right
    let (l, r) = (mono.mono.clone(), (0..mono.len()).map(|i| (TAU * 550.0 * i as f64 / SR).sin() as f32 * 0.3).collect());
    let wide = Arc::new(Target::sound(&AudioBuf::from_channels(vec![l, r], SR as u32)).unwrap());
    for mode in Mode::ALL {
        for i in 0..PRESETS.len() {
            for wave in [Wave::Shape(Shape::Pulse), Wave::Morph, Wave::Target, clip()] {
                if matches!(wave, Wave::Morph) && *mode != Mode::Scan {
                    continue; // a table to go through, nothing else
                }
                let q = request(&wide, wave.clone(), *mode, |s| {
                    s.knobs = s.knobs.with_preset(i);
                    // (fewer partials: this is about all the ways, not the detail)
                    s.knobs.partials = s.knobs.partials.min(150.0);
                });
                let r = render(&q, &Cache::default(), &Ctl::default()).unwrap_or_else(|e| panic!("{mode:?} {} {}: {e}", PRESETS[i], wave.name())).unwrap();
                assert!(loud(&r), "{mode:?} {} {}", PRESETS[i], wave.name());
                assert_eq!((r.mix.channels.len(), r.stems.len()), if i == 1 { (2, 3) } else if i == 2 { (2, 2) } else { (1, 1) });
            }
        }
    }
    for by in ScanBy::ALL {
        assert!(loud(&run(&request(&mono, Wave::Morph, Mode::Scan, |s| (s.knobs.scan_by, s.knobs.flip) = (*by, true)))), "{by:?}");
    }
    // zones, a band, attacks of the original
    let mut r = request(&mono, clip(), Mode::Loop, |s| (s.knobs.trans, s.knobs.trans_from) = (100.0, TransFrom::Original));
    r.zones = vec![Zone { wave: Wave::Shape(Shape::Saw), mode: Mode::Cycle, lo: 20.0, hi: 300.0 }];
    r.band = Some(Band { lo: 200.0, hi: 700.0, solo: true });
    assert!(loud(&run(&r)));
    // muting everything there is leaves silence
    r.setup.knobs.trans = 0.0;
    r.band = Some(Band { lo: 1.0, hi: 30000.0, solo: false });
    assert!(run(&r).mix.channels[0].iter().all(|v| *v == 0.0));
}

#[test]
fn notes_as_the_target() {
    let n = |t0, t1, key, drum| TNote { t0, t1, key, vel: 100.0, drum };
    let t = Arc::new(Target::notes(vec![n(0.1, 0.6, 60.0, false), n(0.5, 1.2, 67.5, false), n(1.5, 1.6, 40.0, true)], 2.0, SR).unwrap());
    let r = run(&request(&t, clip(), Mode::Loop, |_| {}));
    assert!(loud(&r) && r.close.is_none());
    assert!(r.mix.channels[0][(1.4 * SR) as usize..].iter().all(|v| *v == 0.0), "no drums");
    let p = analyze::detect_pitch(&r.mix.channels[0], SR, (0.8 * SR) as usize, 40.0, 2000.0, 2048).unwrap().freq;
    assert!((1200.0 * (p / t.notes.as_ref().unwrap()[1].hz()).log2()).abs() < 5.0, "between two keys: {p}");
    // a part of it, and waveforms that can't be
    let mut q = request(&t, Wave::Target, Mode::Cycle, |_| {});
    assert!(render(&q, &Cache::default(), &Ctl::default()).err().unwrap().contains("timbre"));
    (q.wave, q.range) = (Wave::Shape(Shape::Sine), (SR as usize / 2, SR as usize));
    assert_eq!(run(&q).mix.channels[0].len(), 22050);
}

/// One thread or many: the same to the bit, noise and unlocked phases too.
#[test]
fn same_on_any_core_count() {
    let r = request(&tones(), clip(), Mode::Oneshot, |s| (s.knobs.noise, s.knobs.lock, s.knobs.retrig, s.knobs.grid) = (100.0, false, 50.0, Grid::N8));
    let on = |n| rayon::ThreadPoolBuilder::new().num_threads(n).build().unwrap().install(|| run(&r).mix.channels.clone());
    assert!(on(1) == on(7));
}

/// The grid follows the song: a target that starts half a step in is cut half a step later.
#[test]
fn grid_follows_the_song() {
    let mut r = request(&tones(), Wave::Shape(Shape::Sine), Mode::Cycle, |s| (s.knobs.grid, s.knobs.gate) = (Grid::N4, 50.0));
    r.song = Some((120.0, 7.75));
    let x = &run(&r).mix.channels[0];
    // steps start at 0.125 s and every 0.5 s from there, and sound for 0.25 s
    let level = |s: f64| x[(s * SR) as usize..][..441].iter().fold(0f32, |m, v| m.max(v.abs()));
    assert!(level(0.13) > 0.05 && level(0.36) > 0.05, "{} {}", level(0.13), level(0.36));
    assert_eq!((level(0.05), level(0.40), level(0.6)), (0.0, 0.0, 0.0));
}

#[test]
fn odd_input_is_no_panic() {
    let ctl = Ctl::default();
    let sound = |x: Vec<f32>, sr| AudioBuf::from_channels(vec![x], sr);
    assert!(Target::sound(&sound(vec![], 44100)).is_err() && Target::sound(&sound(vec![0.1; 1000], 100)).is_err());
    assert!(Sound::new("", &sound(vec![], 44100)).is_err());
    let targets = [vec![0.0; 9000], vec![f32::NAN; 9000], vec![1e30; 64], vec![0.5; 9000]].map(|x| Arc::new(Target::sound(&sound(x, 8000)).unwrap()));
    let mut waves: Vec<Wave> = [vec![0.0; 9000], vec![f32::INFINITY; 9000], vec![0.5; 9000], vec![1.0], vec![1.0, -1.0, 0.0], vec![-0.5; 4097]].into_iter().map(|x| Wave::Sound(Arc::new(Sound::new("odd", &sound(x, 8000)).unwrap()))).collect();
    waves.extend([Wave::Target, Wave::Shape(Shape::Square), clip()]);
    // a spike at the very end
    let mut x = vec![0.0; 9000];
    x[8999] = 1.0;
    waves.push(Wave::Sound(Arc::new(Sound::new("spike", &sound(x, 8000)).unwrap())));
    for t in &targets {
        for w in &waves {
            for mode in Mode::ALL {
                for (follow, pos) in [(Follow::Partials, 0.0), (Follow::Melody, 1.0)] {
                    let r = request(t, w.clone(), *mode, |s| (s.knobs.amode, s.pos, s.cycle_from, s.knobs.multires, s.knobs.noise, s.knobs.trans, s.knobs.loop_ms) = (follow, pos, CycleFrom::Manual, true, 50.0, 50.0, 5.0));
                    if let Ok(Some(r)) = render(&r, &Cache::default(), &ctl) {
                        assert!(r.mix.channels.iter().flatten().all(|v| v.is_finite()));
                    }
                }
            }
        }
    }
    let t = tones();
    let mut r = request(&t, clip(), Mode::Cycle, |_| {});
    for range in [(5, 5), (9, 3), (usize::MAX, usize::MAX), (t.len() - 10, t.len() + 10)] {
        r.range = range;
        assert!(render(&r, &Cache::default(), &ctl).is_err());
    }
}

#[test]
fn wild_settings() {
    let v = serde_json::json!({ "app": "Audikus", "version": 3, "mode": "loop", "root": "220", "cycleFrom": 7, "pos": 500, "knobs": {
        "partials": 1e99, "fft": 77, "over": "lots", "win": "bh", "frameSize": 1024, "grid": "1/8T", "fmin": -5, "midiPoly": 900, "fmt": "wav", "gate": null, "xfadeMs": 20 } });
    let s = Setup::from_file(&v).unwrap();
    let k = &s.knobs;
    assert_eq!((s.mode, s.root, s.pos, s.cycle_from), (Mode::Loop, 220.0, 0.5, CycleFrom::Loudest));
    assert_eq!((k.partials, k.fft, k.over, k.win, k.frame_size), (300.0, 4096, 4, Window::Bh, FrameSize::Size(1024)));
    assert_eq!((k.grid, k.fmin, k.midi_poly, k.gate, k.xfade_ms), (Grid::T8, 20.0, 16, 100.0, 20.0));
    assert_eq!(Setup::from_file(&s.to_file()).unwrap(), s, "there and back");
    assert!(Setup::from_file(&serde_json::json!([1])).is_err());
    assert_eq!(Knobs::default().read(&serde_json::json!({ "wobble": 1, "zp": 4 })), ["wobble"]);
    // a preset leaves nothing of the one before
    let k = Knobs::default();
    assert_eq!(k.with_preset(1).with_preset(0), k);
}

/// A stopped render ends soon and gives nothing; dropping a job stops it.
#[test]
fn cancelling() {
    let long = Arc::new(Target::sound(&buf(tones().mono.repeat(60))).unwrap());
    let r = request(&long, clip(), Mode::Loop, |s| (s.knobs.partials, s.knobs.over, s.knobs.formant) = (300.0, 16, true));
    let ctl = Arc::new(Ctl::default());
    let (c, q) = (ctl.clone(), r.clone());
    let h = std::thread::spawn(move || render(&q, &Cache::default(), &c).unwrap().is_none());
    std::thread::sleep(std::time::Duration::from_millis(100));
    ctl.stop.store(true, Ordering::Relaxed);
    let t = std::time::Instant::now();
    assert!(h.join().unwrap() && t.elapsed().as_secs_f64() < 2.0, "{:?}", t.elapsed());
    let (tx, rx) = std::sync::mpsc::channel();
    drop(Job::start(r, Default::default(), move || tx.send(()).unwrap()));
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
}

/// How long a song takes. `cargo test --release audikus_speed -- --ignored --nocapture`
#[test]
#[ignore]
fn audikus_speed() {
    let song = Arc::new(Target::sound(&buf(tones().mono.repeat(90))).unwrap());
    for (name, mode) in [("table", Mode::Cycle), ("sampler", Mode::Loop)] {
        let t = std::time::Instant::now();
        run(&request(&song, clip(), mode, |s| s.knobs.partials = 230.0));
        println!("{name}: {:.0} s of sound in {:.2} s", song.secs(), t.elapsed().as_secs_f64());
    }
}
