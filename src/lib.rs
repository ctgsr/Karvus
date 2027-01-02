#[cfg(target_os = "android")]
mod android;
mod app;
mod archive;
#[cfg(all(windows, feature = "asio"))]
mod asio_host;
mod audikus;
mod audio;
mod audio_dev;
mod chain;
mod collab;
mod daw;
mod desktop;
mod dsp;
mod playback;
mod plugins;
mod midi2;
mod midi_in;
mod voice_in;
mod models;
mod multisample;
mod nostr;
mod platform;
mod prof;
mod presets;
mod rawimport;
mod finder;
mod improve;
mod log;
mod mcp;
mod recent;
mod sandbox;
mod separate;
mod soundfont;
mod settings;
mod ui;
mod video;

use std::path::PathBuf;

/// Hosted plugins (built with their own RUNPATH) dlopen() X11 helpers like libXrandr by
/// name; on NixOS nothing is on the default search path and our RPATH doesn't apply to
/// them, so JUCE editors crash without screens. Re-exec once with LD_LIBRARY_PATH set.
/// (Only builds from the nix shell have directories to add.)
#[cfg(target_os = "linux")]
fn ensure_plugin_lib_path() {
    const DIRS: &str = env!("KARVUS_LIB_DIRS");
    if DIRS.is_empty() || std::env::var_os("KARVUS_LIBPATH_SET").is_some() {
        return;
    }
    let cur = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
    let mut parts: Vec<&str> = DIRS.split(':').filter(|d| std::path::Path::new(d).is_dir()).collect();
    // system-wide libraries (NixOS profile) as a last resort
    parts.extend(cur.split(':').filter(|s| !s.is_empty()));
    parts.push("/run/current-system/sw/lib");
    let Ok(exe) = platform::self_exe() else { return };
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env("LD_LIBRARY_PATH", parts.join(":"))
        .env("KARVUS_LIBPATH_SET", "1")
        .exec();
    eprintln!("note: could not re-exec with plugin library path: {err}");
}

#[cfg(not(target_os = "linux"))]
fn ensure_plugin_lib_path() {}

/// The desktop program (src/main.rs). On Android `android::android_main` starts the app.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn main() {
    // the MuScriptor helper (a child process of the Convert to MIDI window)
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if raw.get(1).is_some_and(|a| a == models::HELPER_ARG || a == models::SEPARATE_ARG) {
        quick_exit(models::helper_main(&raw[1..]));
    }
    ensure_plugin_lib_path();
    platform::init_thread();
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 3 && args[1] == "--describe-plugin" {
        std::process::exit(plugins::db::describe_main(&args[2], std::path::Path::new(&args[3])));
    }
    #[cfg(all(windows, feature = "asio"))]
    if args.get(1).is_some_and(|a| a == asio_host::ARG) {
        quick_exit(asio_host::main(&args[2..]));
    }
    if args.len() > 1 && args[1].starts_with("--") {
        let code = match cli(&args[1..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e:#}");
                1
            }
        };
        quick_exit(code);
    }
    let file = args.get(1).map(PathBuf::from);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Karvus")
        .with_app_id("karvus")
        .with_inner_size([1400.0, 860.0])
        .with_min_inner_size([900.0, 560.0]);
    // GUI checks on a virtual screen, where nothing makes a window full size: KARVUS_SIZE=1920x1080
    if let Some((w, h)) = std::env::var("KARVUS_SIZE").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))) {
        viewport = viewport.with_inner_size([w, h]);
    }
    viewport = match settings::load().window {
        settings::WindowMode::Fullscreen => viewport.with_fullscreen(true),
        settings::WindowMode::Maximized => viewport.with_maximized(true),
        settings::WindowMode::Window => viewport,
    };
    // the window / taskbar icon (assets/karvus-icon.svg, rendered to PNG)
    if let Ok(icon) = eframe::icon_data::from_png_bytes(ui::about::ICON_PNG) {
        viewport = viewport.with_icon(icon);
    }
    log::catch_panics();
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    if let Err(e) = eframe::run_native("Karvus", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, file))))) {
        eprintln!("failed to start UI: {e}");
    }
    quick_exit(0);
}

use platform::quick_exit;

/// Headless commands, handy for batch work and testing.
fn cli(args: &[String]) -> anyhow::Result<()> {
    use anyhow::anyhow;
    use dsp::notes::OctaveConvention;
    match args[0].as_str() {
        "--help" | "-h" => {
            println!("karvus [FILE]                          open the editor");
            println!("karvus --info FILE                     detect pitch and print it");
            println!("karvus --tune IN OUT [NOTE] [ALGO]     tune IN to NOTE (default C5, FL naming) and write OUT");
            println!("                                       ALGO: resample|stretch|psola|spectral|freqshift");
            println!("karvus --list-plugins                  list plugin files found");
            println!("karvus --audio-devices                 list audio backends (ALSA, JACK…) and their devices");
            println!("karvus --plugin-test PATH [ID]         load a plugin, run a test tone through it");
            println!("karvus --scan-plugins                  describe every plugin (vendor, instrument/effect) and cache it");
            println!("karvus --nostr-test                    sign / verify Nostr posts and the encrypted key (no network)");
            println!("karvus --install-desktop               Linux: add Karvus and its icon to the app menu (~/.local/share)");
            println!("karvus --uninstall-desktop             Linux: remove them again");
            println!("see README for --synth-test, --daw-test, --make-demo, --play-test");
            Ok(())
        }
        "--info" => {
            let path = args.get(1).ok_or_else(|| anyhow!("missing FILE"))?;
            let (buf, meta) = audio::load_file(path.as_ref())?;
            let s = dsp::tune::TuneSettings::default();
            let a = s.analyze(&buf);
            println!("{} ch, {} Hz, {:.3} s", buf.num_channels(), buf.sample_rate, buf.duration_secs());
            if let Some(r) = meta.root_note {
                println!("smpl root note: {} ({})", r, OctaveConvention::FlStudio.midi_to_name(r as i32));
            }
            match a.source_hz {
                Some(h) => println!(
                    "pitch: {:.2} Hz = {}  (voiced {:.0}%)",
                    h,
                    dsp::notes::describe_hz(h, 440.0, OctaveConvention::FlStudio),
                    a.track.voiced_ratio() * 100.0
                ),
                None => println!("pitch: not detected (unpitched?)"),
            }
            Ok(())
        }
        "--tune" => {
            let inp = args.get(1).ok_or_else(|| anyhow!("missing IN"))?;
            let out = args.get(2).ok_or_else(|| anyhow!("missing OUT"))?;
            let note = args.get(3).map(|s| s.as_str()).unwrap_or("C5");
            let midi = parse_note(note, OctaveConvention::FlStudio).ok_or_else(|| anyhow!("bad note {note}"))?;
            let (buf, _) = audio::load_file(inp.as_ref())?;
            let mut s = dsp::tune::TuneSettings { target: dsp::tune::Target::Note(midi), ..Default::default() };
            if let Some(a) = args.get(4) {
                s.pitch.algo = match a.as_str() {
                    "resample" => dsp::pitch::PitchAlgo::Resample,
                    "stretch" => dsp::pitch::PitchAlgo::StretchResample,
                    "psola" => dsp::pitch::PitchAlgo::Psola,
                    "freqshift" => dsp::pitch::PitchAlgo::FrequencyShift,
                    "rubberband" | "rb" => dsp::pitch::PitchAlgo::RubberBand,
                    "signalsmith" => dsp::pitch::PitchAlgo::Signalsmith,
                    "bungee" => dsp::pitch::PitchAlgo::Bungee,
                    "harmonic" => dsp::pitch::PitchAlgo::Harmonic,
                    "zeropad" => dsp::pitch::PitchAlgo::ZeroPadded,
                    _ => dsp::pitch::PitchAlgo::Spectral,
                };
            }
            let a = s.analyze(&buf);
            let src = a.source_hz.ok_or_else(|| anyhow!("could not detect pitch"))?;
            let (tuned, root) = s.apply(&buf, &a);
            let meta = audio::SampleMeta { root_note: root.map(|r| r.0), fine_cents: 0.0, loop_points: None };
            audio::save_wav(out.as_ref(), &tuned, audio::WavFormat::Pcm24, &meta)?;
            println!("{:.2} Hz -> {:.2} Hz ({:+.2} st), wrote {}", src, a.target_hz.unwrap_or(0.0), a.shift_semitones(), out);
            Ok(())
        }
        "--improve" => {
            let (Some(inp), Some(out)) = (args.get(1), args.get(2)) else { return Err(anyhow!("--improve IN OUT [TYPE] [AMOUNT] [match] [ref=FILE]")) };
            let (buf, _) = audio::load_file(inp.as_ref())?;
            let mut s = improve::Settings::default();
            let mut to = None;
            for a in &args[3..] {
                if let Some(f) = a.strip_prefix("ref=") {
                    to = Some(improve::reference(&audio::load_file(f.as_ref())?.0).ok_or_else(|| anyhow!("nothing to hear in {f}"))?);
                } else if let Some(k) = improve::Kind::ALL.into_iter().find(|k| format!("{k:?}").eq_ignore_ascii_case(a)) {
                    s.kind = Some(k);
                } else if let Ok(v) = a.parse() {
                    s.amount = v;
                }
            }
            let (mut b, r, mut p) = improve::improve(&buf, &s, to.as_ref()).map_err(|e| anyhow!(e))?;
            if args.iter().any(|a| a == "match") {
                let t = std::time::Instant::now();
                let f = improve::search::find(&buf, &r, &p, to.as_ref(), &Default::default(), &Default::default()).ok_or_else(|| anyhow!("nothing found"))?;
                f.values.iter().for_each(|(i, v)| s.set(*i, *v));
                println!("best match: {:.1} -> {:.1} in {:.1} s", f.before, f.after, t.elapsed().as_secs_f32());
                p = improve::plan(&r, &s, to.as_ref());
                b = improve::render(&buf, &r, &p, to.as_ref());
            }
            println!("{:?}, {:.0} ms -> {:.0} ms", p.kind, buf.duration_secs() * 1000.0, b.duration_secs() * 1000.0);
            for (st, why) in improve::Step::ALL.iter().zip(&p.why) {
                let (sw, main, more) = st.params();
                let show = |i: &usize| format!("{} {:.1}", improve::PARAMS[*i].0, p.values[*i]);
                println!("  [{}] {:<11} {:<28} {why}", if p.on(sw) { 'x' } else { ' ' }, st.name(), std::iter::once(&main).chain(more).map(show).collect::<Vec<_>>().join(", "));
            }
            audio::save_wav(out.as_ref(), &b, audio::WavFormat::Pcm24, &Default::default())?;
            Ok(())
        }
        "--improve-measure" => {
            // one line of numbers for each file: what `improve/targets.rs` is made of
            use std::io::BufRead;
            let files: Vec<String> = std::io::stdin().lock().lines().map_while(Result::ok).collect();
            let next = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
                    s.spawn(|| {
                        while let Some(f) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                            let Some(r) = audio::load_file(f.as_ref()).ok().filter(|b| b.0.duration_secs() < 30.0).and_then(|b| improve::measure::measure(&b.0)) else { continue };
                            println!("{}", serde_json::json!({ "file": f, "curve": r.shape.curve.to_vec(), "env": r.shape.env.map(|e| e.to_vec()).to_vec(), "d20": r.shape.d20, "snap": r.shape.snap, "crest": r.shape.crest, "features": r.features.to_vec(), "hit": [r.hit.0, r.hit.1], "all": [r.all.0, r.all.1], "sr": r.sr, "floor": r.floor_db, "noisy": r.noisy, "voiced": r.voiced, "hz": r.hz, "main": r.main_hz, "harsh": r.harsh.0, "peak": r.peak_db }));
                        }
                    });
                }
            });
            Ok(())
        }
        "--multiplayer-test" => collab::check::run(&args),
        "--nostr-test" => nostr::self_test(),
        "--mcp" => mcp::run_stdio(args.get(1).map(PathBuf::from)),
        "--midi-inputs" => {
            for p in midi_in::ports() {
                println!("{p}");
            }
            Ok(())
        }
        "--gpu-info" => {
            println!("video compositor: {}", video::gpu::adapter_name().unwrap_or_else(|| "CPU (no usable GPU)".into()));
            let f = video::hwenc::found();
            let name = |h: Option<video::hwenc::Hw>| h.map(|h| h.label()).unwrap_or("software");
            println!("H.264 encoder: {}", name(f.h264));
            println!("H.265 encoder: {}", name(f.hevc));
            Ok(())
        }
        "--audio-devices" => {
            settings::load();
            for h in audio_dev::hosts() {
                println!("{h}");
                for d in audio_dev::outputs(&h) {
                    println!("  out  {d}");
                }
                for d in audio_dev::inputs(&h) {
                    println!("  in   {d}");
                }
            }
            Ok(())
        }
        "--audio-test" => {
            // open the devices as the app does: --audio-test SECS [HOST [DEVICE]] [tone]
            let secs: f64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(2.0);
            let tone = args.iter().any(|a| a == "tone");
            let rest: Vec<&String> = args.iter().skip(2).filter(|a| *a != "tone").collect();
            let mut s = settings::load();
            if let Some(h) = rest.first() {
                s.audio.host = h.to_string();
                s.audio.output = rest.get(1).map(|d| d.to_string()).unwrap_or_default();
            }
            settings::set(s);
            let mut e = daw::engine::Engine::new();
            if let Some(err) = &e.error {
                return Err(anyhow!("{err}"));
            }
            println!("engine: {} through {}, {} Hz, buffer {}", e.device_name, e.host, e.sample_rate(), e.buffer);
            // silent unless asked: a sound of zeros, whose position still moves
            let mut p = playback::Player::new()?;
            println!("player: {}, {} Hz", p.device_name, p.device_rate);
            match e.open_input() {
                Ok(sr) => println!("input: {sr} Hz"),
                Err(err) => println!("input: {err:#}"),
            }
            e.shared.rec_on.store(true, std::sync::atomic::Ordering::Relaxed);
            let sr = p.device_rate;
            p.play(std::sync::Arc::new(audio::AudioBuf::new(2, sr as usize * 600, sr)), 0, sr as usize * 600, 1.0, false);
            if tone {
                p.state.lock().tone = Some(440.0);
                let mut project = daw::project::Project::default();
                project.metronome = true;
                *e.shared.snap.lock() = std::sync::Arc::new(project.snapshot());
            }
            e.shared.transport.lock().playing = true;
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs_f64() < secs {
                plugins::editor::pump_messages();
                std::thread::sleep(std::time::Duration::from_millis(10));
                // as the app does
                if let Some(why) = audio_dev::take_lost() {
                    println!("{:.2} s: {why}", t0.elapsed().as_secs_f64());
                    drop(p);
                    e.reopen()?;
                    p = playback::Player::new()?;
                    println!("{:.2} s: opened again", t0.elapsed().as_secs_f64());
                }
            }
            let t = t0.elapsed().as_secs_f64();
            println!("in {t:.2} s: engine played {:.2} s, player {:.2} s, input gave {:.2} s", e.shared.transport.lock().pos as f64 / e.sample_rate() as f64, p.position().unwrap_or(0) as f64 / sr as f64, e.shared.rec_buf.lock().len() as f64 / 2.0 / sr as f64);
            // everything closed and opened again, as after a driver's reset request
            drop(p);
            let at = e.shared.transport.lock().pos;
            e.reopen()?;
            let p = playback::Player::new()?;
            std::thread::sleep(std::time::Duration::from_millis(500));
            println!("opened again: {}, {} Hz, engine played {:.2} s more", p.device_name, p.device_rate, (e.shared.transport.lock().pos - at) as f64 / e.sample_rate() as f64);
            Ok(())
        }
        "--list-plugins" => {
            for p in plugins::scan(&[]) {
                println!("{:5} {}  {}", p.format.label(), p.name, p.path.display());
            }
            Ok(())
        }
        "--plugin-test" => {
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing PATH"))?);
            let format = plugins::Format::of(&path);
            let r = plugins::PluginRef { format, path: path.clone(), sub_id: args.get(2).cloned(), name: String::new() };
            for sub in plugins::enumerate(&r)? {
                println!("contains: {} ({:?})", sub.name, sub.sub_id);
            }
            let mut p = plugins::load(&r, 44100.0)?;
            println!("loaded '{}' ({}), {} params", p.name(), p.format().label(), p.param_count());
            for i in 0..p.param_count().min(8) {
                let info = p.param_info(i).unwrap();
                println!("  [{i}] {} = {:.3} ({})", info.name, info.value, p.param_text(i));
            }
            let sr = 44100;
            let tone: Vec<f32> = (0..sr).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / sr as f32).sin() * 0.5).collect();
            let buf = audio::AudioBuf::from_channels(vec![tone.clone(), tone], sr as u32);
            let out = plugins::render(p.as_mut(), &buf, 0.5)?;
            println!("main bus channels (in, out): {:?}", p.main_channels());
            p.activate(sr as f64, plugins::BLOCK)?;
            println!("processed: in peak {:.3}, out peak {:.3}, out rms {:.3}, {} ch, {} samples", buf.peak(), out.peak(), out.rms(), out.num_channels(), out.len());
            // how much of a core it takes while it plays, in the engine's blocks
            let (n, t0) = (60 * sr / plugins::BLOCK, std::time::Instant::now());
            let (il, ir) = (vec![0.1f32; plugins::BLOCK], vec![0.1f32; plugins::BLOCK]);
            let (mut ol, mut or) = (il.clone(), ir.clone());
            for _ in 0..n {
                p.process_block([&il, &ir], [&mut ol, &mut or], &[]);
            }
            println!("speed: {:.3} % of a core", t0.elapsed().as_secs_f64() / 60.0 * 100.0);
            println!("has editor: {}", p.has_editor());
            Ok(())
        }
        "--daw-test" => {
            // render a 3-note riff through the sampler with every pitch algorithm and
            // measure the pitch of each rendered note; optionally a plugin instrument too
            use daw::project::*;
            use daw::sampler::*;
            let sample = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing SAMPLE"))?);
            let (buf, _) = audio::load_file(&sample)?;
            let sr = 44100u32;
            let tr = dsp::pitch_detect::analyze(&buf.mono(), buf.sample_rate, &Default::default());
            let src_hz = tr.summary(dsp::pitch_detect::Summary::Median).ok_or_else(|| anyhow!("no pitch in sample"))? as f64;
            let root = dsp::notes::hz_to_midi(src_hz, 440.0);
            println!("sample root: {:.2} Hz = {}", src_hz, dsp::notes::describe_hz(src_hz, 440.0, dsp::notes::OctaveConvention::FlStudio));
            let keys = [60u8, 64, 67];
            for algo in dsp::pitch::PitchAlgo::ALL {
                let mut p = Project { bpm: 120.0, ..Default::default() };
                let tid = p.add_track(TrackKind::Instrument, "s");
                let mut st = SamplerSettings { root, ..Default::default() };
                st.pitch.algo = algo;
                st.release_ms = 5.0;
                let rt = SamplerRt::new(st.clone(), prepare_source(&buf, &st));
                for k in keys {
                    rt.request(k);
                }
                let t0 = std::time::Instant::now();
                while rt.pending() > 0 && t0.elapsed().as_secs() < 120 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                let render_ms = t0.elapsed().as_millis();
                let t = p.track_mut(tid).unwrap();
                t.instruments = vec![InstSlot::new(77, InstKind::Sampler(Box::new(Sampler { rt: Some(rt), ..Default::default() })))];
                let notes: Vec<Note> = keys.iter().enumerate().map(|(i, k)| Note { start: i as f64, len: 0.9, key: *k, vel: 127, selected: false, slide: false, ..Default::default() }).collect();
                t.clips.push(Clip { id: 99, name: "riff".into(), start: 0.0, len: 4.0, data: ClipData::Midi(notes), muted: false, pattern: 0, ..Default::default() });
                let shared = daw::engine::Shared::offline(sr);
                let out = shared.render_offline(&p.snapshot(), sr as u64 * 2, &|_| {});
                let mut line = format!("{:<34} keys ready in {:>5} ms:", algo.label(), render_ms);
                for (i, k) in keys.iter().enumerate() {
                    let a = (i as f64 * 0.5 * sr as f64) as usize + 2000;
                    let seg = out.slice(a, a + 14000);
                    let tr = dsp::pitch_detect::analyze(&seg.mono(), sr, &Default::default());
                    match tr.summary(dsp::pitch_detect::Summary::Median) {
                        Some(h) => {
                            let cents = (dsp::notes::hz_to_midi(h as f64, 440.0) - *k as f64) * 100.0;
                            line += &format!("  {} {:+.1}c", dsp::notes::OctaveConvention::FlStudio.midi_to_name(*k as i32), cents);
                        }
                        None => line += "  (no pitch)",
                    }
                }
                println!("{line}  peak {:.2}", out.peak());
                if let Some(o) = args.get(2) {
                    let path = format!("{o}_{:?}.wav", algo);
                    audio::save_wav(std::path::Path::new(&path), &out, audio::WavFormat::Pcm16, &Default::default())?;
                }
            }
            // every stretch engine, fitting the sample to a note: does it end there, on pitch?
            println!("fitted to a note of 1.5 s:");
            for algo in dsp::stretch::StretchAlgo::ALL {
                let mut st = SamplerSettings { root, release_ms: 5.0, ..Default::default() };
                st.stretch.mode = daw::voicing::StretchMode::Note;
                st.stretch.engine.algo = algo;
                let key = root.round() as u8;
                let rt = SamplerRt::new(st.clone(), prepare_source(&buf, &st));
                let mut p = Project { bpm: 120.0, ..Default::default() };
                let tid = p.add_track(TrackKind::Instrument, "s");
                let t = p.track_mut(tid).unwrap();
                t.instruments = vec![InstSlot::new(77, InstKind::Sampler(Box::new(Sampler { rt: Some(rt), ..Default::default() })))];
                let notes = vec![Note { start: 0.0, len: 3.0, key, vel: 127, ..Default::default() }];
                t.clips.push(Clip { id: 99, name: "note".into(), start: 0.0, len: 4.0, data: ClipData::Midi(notes), ..Default::default() });
                let t0 = std::time::Instant::now();
                let out = daw::engine::Shared::offline(sr).render_offline(&p.snapshot(), sr as u64 * 2, &|_| {});
                let ms = t0.elapsed().as_millis();
                let x = out.mono();
                let end = x.iter().rposition(|v| v.abs() > 0.01 * out.peak()).unwrap_or(0) as f64 / sr as f64;
                let cents = dsp::pitch_detect::analyze(&x, sr, &Default::default()).summary(dsp::pitch_detect::Summary::Median).map(|h| format!("{:+.1}c", (dsp::notes::hz_to_midi(h as f64, 440.0) - key as f64) * 100.0));
                println!("{:<40} {ms:>5} ms, sounds until {end:.2} s, {}, peak {:.2}", algo.label(), cents.unwrap_or("no pitch".into()), out.peak());
                if let Some(o) = args.get(2) {
                    audio::save_wav(std::path::Path::new(&format!("{o}_fit_{algo:?}.wav")), &out, audio::WavFormat::Pcm16, &Default::default())?;
                }
            }
            if let Some(plug) = args.get(3) {
                let path = PathBuf::from(plug);
                let format = plugins::Format::of(&path);
                let r = plugins::PluginRef { format, path, sub_id: None, name: String::new() };
                let mut pl = plugins::load(&r, sr as f64)?;
                pl.activate(sr as f64, plugins::BLOCK)?;
                let shared_pl = plugins::share(pl);
                let mut p = Project { bpm: 120.0, ..Default::default() };
                let tid = p.add_track(TrackKind::Instrument, "synth");
                let t = p.track_mut(tid).unwrap();
                t.instruments = vec![InstSlot::new(78, InstKind::Plugin(PluginSlot { sidechain: None, id: 5, plugin: shared_pl.clone(), r: r.clone(), name: "synth".into(), enabled: true, mix: 1.0, builtin: None }))];
                t.clips.push(Clip { id: 9, name: "c".into(), start: 0.0, len: 4.0, data: ClipData::Midi(vec![Note { start: 0.0, len: 1.5, key: 60, vel: 110, selected: false, slide: false, ..Default::default() }]), muted: false, pattern: 0, ..Default::default() });
                let shared = daw::engine::Shared::offline(sr);
                let out = shared.render_offline(&p.snapshot(), sr as u64 * 2, &|_| {});
                let seg = out.slice(4000, 30000);
                let tr = dsp::pitch_detect::analyze(&seg.mono(), sr, &Default::default());
                println!("plugin instrument in arrangement: peak {:.3}, pitch {:?}", out.peak(), tr.summary(dsp::pitch_detect::Summary::Median).map(|h| dsp::notes::describe_hz(h as f64, 440.0, dsp::notes::OctaveConvention::FlStudio)));
                let st = shared_pl.lock().save_state();
                println!("plugin state chunk: {:?} bytes", st.as_ref().map(|s| s.len()));
                if let Some(s) = st {
                    println!("state reload ok: {}", shared_pl.lock().load_state(&s));
                }
            }
            Ok(())
        }
        "--rack-test" => {
            // two sampler layers split across the keyboard (upper one transposed +12, half
            // volume); optionally load an old single-instrument project too
            use daw::project::*;
            use daw::sampler::*;
            let sample = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing SAMPLE"))?);
            let (buf, _) = audio::load_file(&sample)?;
            let sr = 44100u32;
            let tr = dsp::pitch_detect::analyze(&buf.mono(), buf.sample_rate, &Default::default());
            let root = dsp::notes::hz_to_midi(tr.summary(dsp::pitch_detect::Summary::Median).ok_or_else(|| anyhow!("no pitch"))? as f64, 440.0);
            let st = SamplerSettings { root, release_ms: 5.0, ..Default::default() };
            let mk = |id: u64| {
                let rt = SamplerRt::new(st.clone(), prepare_source(&buf, &st));
                InstSlot::new(id, InstKind::Sampler(Box::new(Sampler { rt: Some(rt), ..Default::default() })))
            };
            let mut p = Project { bpm: 120.0, ..Default::default() };
            let tid = p.add_track(TrackKind::Instrument, "rack");
            let t = p.track_mut(tid).unwrap();
            let mut lo = mk(1);
            lo.key_hi = 59;
            let mut hi = mk(2);
            hi.key_lo = 60;
            hi.transpose = 12;
            hi.volume = 0.5;
            t.instruments = vec![lo, hi];
            let notes = vec![Note { start: 0.0, len: 0.9, key: 55, vel: 127, selected: false, slide: false, ..Default::default() }, Note { start: 1.0, len: 0.9, key: 64, vel: 127, selected: false, slide: false, ..Default::default() }];
            t.clips.push(Clip { id: 99, name: "c".into(), start: 0.0, len: 4.0, data: ClipData::Midi(notes), muted: false, pattern: 0, ..Default::default() });
            let shared = daw::engine::Shared::offline(sr);
            let out = shared.render_offline(&p.snapshot(), sr as u64 * 2, &|_| {});
            for (i, want) in [(0usize, 55i32), (1, 76)] {
                let a = (i as f64 * 0.5 * sr as f64) as usize + 2000;
                let seg = out.slice(a, a + 14000);
                let tr = dsp::pitch_detect::analyze(&seg.mono(), sr, &Default::default());
                let got = tr.summary(dsp::pitch_detect::Summary::Median).map(|h| dsp::notes::hz_to_midi(h as f64, 440.0));
                println!("note {i}: want {} got {:?}  peak {:.3}", dsp::notes::OctaveConvention::FlStudio.midi_to_name(want), got.map(|m| format!("{:.2}", m)), seg.peak());
            }
            if let Some(old) = args.get(2) {
                let mut d = daw::DawState::new();
                let w = daw::file::load(&mut d, std::path::Path::new(old))?;
                for t in &d.project.tracks {
                    println!("track '{}': {} instrument(s) {:?}", t.name, t.instruments.len(), t.instruments.iter().map(|s| s.name()).collect::<Vec<_>>());
                }
                println!("warnings: {w:?}");
            }
            Ok(())
        }
        "--make-demo" => {
            // build a small project (sampler riff + audio clip + optional plugin synth) and save it
            use daw::project::*;
            let out = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing OUT.karvus"))?);
            let sample = PathBuf::from(args.get(2).ok_or_else(|| anyhow!("missing SAMPLE"))?);
            let mut d = daw::DawState::new();
            let (buf, _) = audio::load_file(&sample)?;
            let tr = dsp::pitch_detect::analyze(&buf.mono(), buf.sample_rate, &Default::default());
            let root = tr.summary(dsp::pitch_detect::Summary::Median).map(|h| dsp::notes::hz_to_midi(h as f64, 440.0)).unwrap_or(60.0);
            let tid = d.project.tracks[0].id;
            d.load_sample_into(tid, None, std::sync::Arc::new(buf), "tone", Some(sample.clone()), None);
            if let Some(s) = d.project.track_mut(tid).and_then(|t| t.instruments.first_mut()).and_then(|s| s.sampler_mut()) {
                s.settings.root = root;
                s.settings.pitch.algo = dsp::pitch::PitchAlgo::Psola;
                s.settings.cut_itself = true;
            }
            let cid = d.add_midi_clip(tid, 0.0, 8.0).unwrap();
            if let Some(n) = d.selected_notes_mut() {
                for (i, k) in [60u8, 63, 67, 70, 72, 70, 67, 63, 60, 60, 67, 65].iter().enumerate() {
                    n.push(Note { start: i as f64 * 0.5, len: 0.45, key: *k, vel: 90 + (i as u8 % 3) * 15, selected: false, slide: false, ..Default::default() });
                }
            }
            d.duplicate_clip(cid);
            let (b2, _) = daw::DawState::load_audio(&sample, d.engine.sample_rate()).map_err(|e| anyhow!(e))?;
            let aud = d.project.tracks[1].id;
            d.add_audio_clip(Some(aud), 4.0, b2.clone(), "tone", Some(sample.clone()));
            d.add_audio_clip(Some(aud), 10.0, b2, "tone", Some(sample.clone()));
            if let Some(plug) = args.get(3) {
                // a plugin file, or builtin:ID for one of Karvus's own devices
                let r = if let Some(id) = plug.strip_prefix("builtin:") {
                    plugins::builtin::plugin_ref(&plugins::builtin::find(id).ok_or_else(|| anyhow!("unknown device {id}"))?)
                } else {
                    let path = PathBuf::from(plug);
                    let format = plugins::Format::of(&path);
                    plugins::PluginRef { format, path, sub_id: None, name: "synth".into() }
                };
                let t = d.add_track(TrackKind::Instrument);
                d.add_instrument_plugin(t, &r);
                let c = d.add_midi_clip(t, 8.0, 8.0).unwrap();
                let _ = c;
                if let Some(n) = d.selected_notes_mut() {
                    for (i, k) in [48u8, 48, 55, 51].iter().enumerate() {
                        n.push(Note { start: i as f64 * 2.0, len: 1.8, key: *k, vel: 100, selected: false, slide: false, ..Default::default() });
                    }
                }
            }
            d.project.loop_on = true;
            d.project.loop_start = 0.0;
            d.project.loop_end = 8.0;
            daw::file::save(&d, &out)?;
            println!("saved {}", out.display());
            // round trip
            let w = daw::file::load(&mut d, &out)?;
            println!("reloaded: {} tracks, {} clips, warnings {:?}", d.project.tracks.len(), d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>(), w);
            Ok(())
        }
        "--download-model" => {
            // download a MuScriptor model the way the Convert to MIDI window does
            // (or one that separates stems)
            let size: models::Model = match args.get(1).map(|s| s.to_lowercase()).as_deref() {
                Some("small") => models::ModelSize::Small.into(),
                Some("medium") => models::ModelSize::Medium.into(),
                Some("large") => models::ModelSize::Large.into(),
                Some("duo") => separate::StemModel::Duo.into(),
                Some("vocals") => separate::StemModel::Vocals.into(),
                Some("six") => separate::StemModel::Six.into(),
                _ => return Err(anyhow!("usage: --download-model small|medium|large (notes) or duo|vocals|six (stems)")),
            };
            if let models::Model::Stems(_) = size {
                separate::refresh();
            }
            let mut dl = models::Downloads::default();
            dl.start(size);
            let j = dl.get(size);
            while j.busy() {
                eprint!("\r{:?} {:.1} / {:.1} MB   ", j.phase(), j.done() as f64 / 1e6, size.entry().bytes as f64 / 1e6);
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            eprintln!();
            if j.phase() == models::Phase::Failed {
                return Err(anyhow!("download failed: {}", j.error()));
            }
            println!("installed: {}", size.path().display());
            Ok(())
        }
        "--transcribe" => {
            // audio -> MIDI: --transcribe FILE [melody|trace|small|medium|large] [OUT.mid]
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing FILE"))?);
            let engine = match args.get(2).map(|s| s.to_lowercase()).as_deref() {
                Some("trace") => daw::transcribe::Engine::Trace(Default::default()),
                None | Some("melody") => daw::transcribe::Engine::Melody,
                Some("small") => daw::transcribe::Engine::MuScriptor(models::ModelSize::Small),
                Some("medium") => daw::transcribe::Engine::MuScriptor(models::ModelSize::Medium),
                Some("large") => daw::transcribe::Engine::MuScriptor(models::ModelSize::Large),
                Some(e) => return Err(anyhow!("unknown engine {e}")),
            };
            let (buf, _) = audio::load_file(&path)?;
            let len = buf.len();
            let t0 = std::time::Instant::now();
            let job = daw::transcribe::start(std::sync::Arc::new(buf), 0, len, daw::transcribe::Options { engine, ..Default::default() });
            let r = loop {
                if let Ok(r) = job.rx.recv_timeout(std::time::Duration::from_millis(500)) {
                    break r;
                }
                eprint!("\r{} {:.0}%   ", job.phase.lock().unwrap(), job.fraction() * 100.0);
            };
            eprintln!();
            let t = r?;
            println!("{} notes in {:.1} s on {}", t.trace.as_ref().map_or(t.notes.len(), |t| t.notes.len()), t0.elapsed().as_secs_f64(), t.device);
            if let Some(t) = &t.trace {
                for n in &t.notes {
                    println!("  {:7.2} s  {:5.2} s  {:6.2}  {} points", n.start, n.len, n.pitch(), n.bend.as_ref().map_or(0, |b| b.points.len()));
                }
            }
            let parts = match &t.trace {
                Some(t) => vec![("Pitch line".to_string(), t.notes_in(&daw::transcribe::at_bpm(120.0), &Default::default(), false))],
                None => daw::transcribe::to_parts(&t, &daw::transcribe::at_bpm(120.0)),
            };
            for (name, notes) in &parts {
                println!("  {name:<24} {} notes", notes.len());
            }
            if let Some(out) = args.get(3) {
                let all: Vec<daw::project::Note> = parts.into_iter().flat_map(|p| p.1).collect();
                std::fs::write(out, daw::midi_import::write(&all, 120.0, 480))?;
                println!("wrote {out}");
            }
            Ok(())
        }
        "--separate-models" => {
            // the stem separation models found, and where they are looked for
            for d in separate::dirs() {
                println!("folder {}", d.display());
            }
            for f in separate::scan() {
                match &f.config {
                    Ok(_) => println!("{:<44} {}", f.name, f.stems().join(", ")),
                    Err(e) => println!("{:<44} can't run: {e}", f.name),
                }
            }
            Ok(())
        }
        "--uvr-models" => {
            // UVR's list: --uvr-models [WORDS], or --uvr-models get NAME to download one
            if args.get(1).is_some_and(|a| a == "get") {
                let i = separate::catalog::find(args.get(2).ok_or_else(|| anyhow!("missing NAME"))?).ok_or_else(|| anyhow!("no such model"))?;
                let mut dl = models::Downloads::default();
                dl.start_uvr(i);
                loop {
                    let s = dl.uvr(i);
                    if !s.busy {
                        return s.error.map_or_else(|| { println!("installed in {}", separate::dir().display()); Ok(()) }, |e| Err(anyhow!("{e}")));
                    }
                    eprint!("\r{:.1} / {:.1} MB   ", s.done as f64 / 1e6, s.total as f64 / 1e6);
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
            }
            let found = separate::scan();
            for m in separate::catalog::all().iter().filter(|m| args.get(1).is_none_or(|w| m.matches(w))) {
                println!("{:<66} {:<18} {:>6} MB  {}{}", m.label(), m.net, m.bytes() / 1_000_000, if m.runs() { "runs here" } else { "UVR only" }, if m.installed(&found) { ", installed" } else { "" });
            }
            Ok(())
        }
        "--separate" => {
            // stem separation: --separate FILE OUTDIR [MODEL] [cpu]
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing FILE"))?);
            let out = PathBuf::from(args.get(2).ok_or_else(|| anyhow!("missing OUTDIR"))?);
            let all = separate::scan();
            let model = separate::pick(&all, args.get(3).map(|s| s.as_str()))?.clone();
            let (buf, _) = audio::load_file(&path)?;
            println!("{:.1} s of audio with {}", buf.duration_secs(), model.name);
            let t0 = std::time::Instant::now();
            let job = separate::Job::start(buf, model, args.get(4).is_none_or(|a| a != "cpu"));
            let r = loop {
                if let Ok(r) = job.rx.recv_timeout(std::time::Duration::from_millis(500)) {
                    break r;
                }
                eprint!("\r{} {:.0}%   ", job.phase.lock().unwrap(), job.fraction() * 100.0);
            };
            eprintln!();
            let r = r?;
            println!("{} stems in {:.1} s on {}", r.stems.len(), t0.elapsed().as_secs_f64(), r.device);
            std::fs::create_dir_all(&out)?;
            for (name, b) in &r.stems {
                let p = out.join(format!("{name}.wav"));
                audio::save_wav(&p, b, audio::WavFormat::Float32, &Default::default())?;
                println!("  {:<16} rms {:.4}  {}", name, b.rms(), p.display());
            }
            Ok(())
        }
        "--find-sounds" => {
            // source finder: --find-sounds FILE [PER_CATEGORY] [strict|loose]
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing FILE"))?);
            let mut f = finder::Filter { per_role: args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5), ..Default::default() };
            match args.get(3).map(|s| s.as_str()) {
                Some("strict") => f.roles.iter_mut().for_each(|r| r.strict = 0.8),
                Some("loose") => f.roles.iter_mut().for_each(|r| r.strict = 0.2),
                _ => {}
            }
            let t0 = std::time::Instant::now();
            let job = finder::start(path, finder::Detect::default(), Default::default());
            let r = loop {
                if let Ok(r) = job.rx.recv_timeout(std::time::Duration::from_millis(500)) {
                    break r;
                }
                eprint!("\r{} {:.0}%   ", job.phase.lock().unwrap(), job.fraction() * 100.0);
            };
            eprintln!();
            let scan = r?;
            println!("{} candidates in {} of sound, {:.1} s", scan.cands.len(), finder::clock(scan.duration), t0.elapsed().as_secs_f64());
            let counts = finder::counts(&scan.cands, &f);
            let picks = finder::select(&scan.cands, &f);
            let conv = dsp::notes::OctaveConvention::FlStudio;
            for (i, role) in finder::Role::ALL.iter().enumerate() {
                println!("{:<10} {:>5} fit", role.label(), counts[i]);
                for p in picks.iter().filter(|p| p.role == *role) {
                    let c = &scan.cands[p.cand];
                    let note = c.pitch.filter(|_| role.tonal()).map(|p| format!("{} {:+.0}c ±{:.0}c", conv.midi_to_name(p.midi.round() as i32), (p.midi - p.midi.round()) * 100.0, p.spread / 2.0)).unwrap_or_default();
                    println!("    {:>10}  {:5.2} s  clean {:3.0} dB  score {:.2}  {note}", finder::clock(c.t), c.dur, c.clean, p.score);
                }
            }
            Ok(())
        }
        "--midi-info" => {
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing FILE.mid"))?);
            print!("{}", daw::midi_import::describe(&daw::midi_import::read(&path)?));
            Ok(())
        }
        "--import" => {
            // open another DAW's project (.als, .dawproject, .veg, an XLETH project.json) and save it as a Karvus project
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing FILE.als, FILE.dawproject, FILE.veg or project.json (XLETH)"))?);
            let mut db = plugins::db::PluginDb::new();
            db.rescan(Vec::new(), false);
            while db.progress().2 {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let mut d = daw::DawState::new();
            let w = daw::exchange::open(&mut d, &path, Some(&mut db))?;
            print!("{}", daw::exchange::describe(&d));
            for x in &w {
                println!("warning: {x}");
            }
            if let Some(out) = args.get(2).map(PathBuf::from) {
                daw::file::save(&d, &out)?;
                println!("saved {}", out.display());
            }
            Ok(())
        }
        "--export-dawproject" => {
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing PROJECT.karvus"))?);
            let out = PathBuf::from(args.get(2).ok_or_else(|| anyhow!("missing OUT.dawproject"))?);
            let mut d = daw::DawState::new();
            for x in daw::file::load(&mut d, &path)? {
                println!("warning: {x}");
            }
            d.finish_clips();
            let pack = daw::exchange::write::package(&d);
            for x in &pack.warnings {
                println!("note: {x}");
            }
            daw::exchange::write::write(pack, &out, &|_| {})?;
            println!("wrote {}", out.display());
            Ok(())
        }
        "--flp-info" => {
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing FILE.flp"))?);
            print!("{}", daw::flp::describe(&daw::flp::read(&path)?));
            Ok(())
        }
        "--flp-import" => {
            // import an FL Studio project and save it as a Karvus project
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing FILE.flp"))?);
            let out = PathBuf::from(args.get(2).ok_or_else(|| anyhow!("missing OUT.karvus"))?);
            let mut db = plugins::db::PluginDb::new();
            db.rescan(Vec::new(), false);
            while db.progress().2 {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let mut d = daw::DawState::new();
            let w = daw::flp::import(&mut d, &path, Some(&mut db))?;
            for t in &d.project.tracks {
                let slots: Vec<String> = t.instruments.iter().map(|s| s.name()).collect();
                println!("{:<24} {:?} {} clips  {:?}", t.name, t.kind, t.clips.len(), slots);
            }
            println!("{} bpm, {}/4, loop to beat {:.1}", d.project.bpm, d.project.beats_per_bar, d.project.loop_end);
            for x in &w {
                println!("warning: {x}");
            }
            daw::file::save(&d, &out)?;
            println!("saved {}", out.display());
            Ok(())
        }
        "--video-test" => video_test(args),
        "--render" => render_cli(args),
        "--video-bench" => video_bench(args),
        "--play-test" => {
            // play a project through the sound card for a few seconds (realtime path)
            let proj = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing PROJECT"))?);
            let secs: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(3.0);
            let mut d = daw::DawState::new();
            if let Some(e) = &d.engine.error {
                return Err(anyhow!("audio: {e}"));
            }
            let w = daw::file::load(&mut d, &proj)?;
            println!("loaded ({} warnings), device {} @ {} Hz", w.len(), d.engine.device_name, d.engine.sample_rate());
            // let samplers build
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs_f64() < 5.0 {
                d.update(false);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            d.play();
            let t0 = std::time::Instant::now();
            let mut peak = 0.0f32;
            while t0.elapsed().as_secs_f64() < secs {
                d.update(false);
                peak = peak.max(d.master_meter[0]);
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            let beats = d.position_beats();
            d.stop();
            println!("played {:.2} s: position {:.2} beats (expected ~{:.2} with loop 0-8), master peak {:.3}", secs, beats, (secs * d.project.bpm / 60.0) % 8.0, peak);
            Ok(())
        }
        "--scan-plugins" => {
            let mut db = plugins::db::PluginDb::new();
            db.rescan(Vec::new(), args.get(1).map(|s| s == "--force").unwrap_or(false));
            loop {
                std::thread::sleep(std::time::Duration::from_millis(200));
                let (d, t, running) = db.progress();
                eprint!("\rdescribing {d}/{t}   ");
                if !running {
                    break;
                }
            }
            eprintln!();
            let e = db.entries();
            let inst = e.iter().filter(|e| e.instrument == Some(true)).count();
            let fx = e.iter().filter(|e| e.instrument == Some(false)).count();
            println!("{} plugins: {inst} instruments, {fx} effects, {} unknown", e.len(), e.len() - inst - fx);
            for e in e.iter().filter(|e| e.instrument == Some(true)).take(60) {
                println!("  [{}] {} — {} ({})", e.r.format.label(), e.r.name, e.vendor, e.category);
            }
            for (p, err) in db.failed().iter().take(20) {
                println!("  failed: {p}: {err}");
            }
            Ok(())
        }
        "--synth-test" => {
            // play a C major chord (FL C5 = MIDI 60) through an instrument plugin
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing PATH"))?);
            let format = plugins::Format::of(&path);
            let r = plugins::PluginRef { format, path: path.clone(), sub_id: args.get(2).cloned(), name: String::new() };
            let mut p = plugins::load(&r, 44100.0)?;
            println!("loaded '{}' ({}), instrument: {}", p.name(), p.format().label(), p.is_instrument());
            let silence = audio::AudioBuf::new(2, 44100, 44100);
            let mut ev = Vec::new();
            for k in [60u8, 64, 67] {
                ev.push((0usize, plugins::MidiEvent::note_on(0, k, 100)));
                ev.push((33075usize, plugins::MidiEvent::note_off(0, k)));
            }
            let out = p.process_with_events(&silence, 0.5, &ev)?;
            println!("rendered: peak {:.3}, rms {:.4}, {} samples", out.peak(), out.rms(), out.len());
            if let Some(o) = args.get(3) {
                audio::save_wav(std::path::Path::new(o), &out, audio::WavFormat::Pcm16, &Default::default())?;
                println!("wrote {o}");
            }
            Ok(())
        }
        "--plugin-gui" => {
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing PATH"))?);
            let secs: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5.0);
            let format = plugins::Format::of(&path);
            let r = plugins::PluginRef { format, path, sub_id: None, name: String::new() };
            let mut p = plugins::load(&r, 44100.0)?;
            let wait: f64 = std::env::var("KARVUS_GUI_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(0.0);
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
            p.open_editor()?;
            println!("editor open for '{}'", p.name());
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs_f64() < secs && p.editor_open() {
                plugins::editor::pump_messages();
                p.idle();
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            p.close_editor();
            println!("editor closed cleanly");
            Ok(())
        }
        "--install-desktop" | "--uninstall-desktop" => {
            if !cfg!(target_os = "linux") {
                return Err(anyhow!("desktop entries are for Linux; on Windows the icon is in karvus.exe"));
            }
            let base = platform::data_base();
            if args[0] == "--install-desktop" {
                let exe = platform::canonicalize(&std::env::current_exe()?)?;
                for f in desktop::install(&base, &exe)? {
                    println!("wrote {}", f.display());
                }
                println!("launches {}; run this again if you move the program", exe.display());
            } else {
                for f in desktop::uninstall(&base)? {
                    println!("removed {}", f.display());
                }
            }
            desktop::refresh(&base);
            Ok(())
        }
        other => Err(anyhow!("unknown option {other} (try --help)")),
    }
}

/// Parse "C5", "F#3", "Bb4" into MIDI.
pub fn parse_note(s: &str, conv: dsp::notes::OctaveConvention) -> Option<i32> {
    let s = s.trim();
    let mut chars = s.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    let mut pc: i32 = match letter {
        'C' => 0, 'D' => 2, 'E' => 4, 'F' => 5, 'G' => 7, 'A' => 9, 'B' => 11,
        _ => return None,
    };
    let rest: String = chars.collect();
    let mut rest = rest.as_str();
    if let Some(r) = rest.strip_prefix('#') { pc += 1; rest = r; }
    else if let Some(r) = rest.strip_prefix('b') { pc -= 1; rest = r; }
    let oct: i32 = rest.parse().ok()?;
    Some(conv.note_to_midi(0, oct) + pc)
}

/// Write an RGBA image as PNG (through ffmpeg).
fn write_png(img: &video::media::Image, path: &std::path::Path) -> anyhow::Result<()> {
    use std::io::Write;
    let mut c = std::process::Command::new(video::tool("ffmpeg"))
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{}x{}", img.w, img.h), "-i", "-"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    c.stdin.take().unwrap().write_all(&img.px)?;
    c.wait()?;
    Ok(())
}

/// `--render PROJECT OUTDIR [audio|video|stems [FROM TO]|frames SECS...]`: render a project headless.
/// `audio` (default) writes `<name>.flac`, `video` an MP4 with the project's video settings,
/// `stems` one FLAC per track (each soloed in turn), `frames` a PNG of the picture at each
/// time in seconds. Sampler keys are rendered first.
/// `--video-bench PROJECT [PLACES] [FRAMES] [WIDTH] [OUTDIR]`
fn video_bench(args: &[String]) -> anyhow::Result<()> {
    let proj = PathBuf::from(args.get(1).ok_or_else(|| anyhow::anyhow!("missing PROJECT"))?);
    let num = |i: usize, d: usize| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (parts, run) = (num(2, 24).max(1), num(3, 8).max(2));
    let mut d = daw::DawState::new();
    for w in daw::file::load(&mut d, &proj)? {
        println!("warning: {w}");
    }
    let snap = video::snap::VideoSnap::build(&d.project);
    let w = (num(4, snap.width as usize) as u32).clamp(32, 8192) & !1;
    let h = (w * snap.height / snap.width.max(1)).max(2) & !1;
    let dir = args.get(5).map(PathBuf::from);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d)?;
    }
    println!("{w} × {h}, {}", if video::gpu_in_use() { "on the graphics card" } else { "on the CPU" });
    video::export::bench(&snap, &video::media::VideoCache::default(), (w, h), parts, run, |t, img| match &dir {
        Some(d) => write_png(img, &d.join(format!("{t:07.2}.png"))),
        None => Ok(()),
    })
}

fn render_cli(args: &[String]) -> anyhow::Result<()> {
    use anyhow::anyhow;
    let proj = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing PROJECT"))?);
    let dir = PathBuf::from(args.get(2).ok_or_else(|| anyhow!("missing OUTDIR"))?);
    let mode = args.get(3).map(|s| s.as_str()).unwrap_or("audio");
    std::fs::create_dir_all(&dir)?;
    let mut d = daw::DawState::new();
    let w = daw::file::load(&mut d, &proj)?;
    for x in &w {
        println!("warning: {x}");
    }
    if mode == "frames" {
        let p = &d.project;
        let snap = video::snap::VideoSnap::build(p);
        let cache = video::media::VideoCache::default();
        let get = |p: &std::path::Path| Some(cache.preview(p));
        // previews decode in the background: wait for every video first
        let videos: std::collections::BTreeSet<PathBuf> = p.tracks.iter().flat_map(|t| t.instruments.iter().filter_map(|s| s.video.clone())).collect();
        for v in &videos {
            if let Some(e) = cache.preview(v).wait() {
                println!("warning: {}: {e}", v.display());
            }
        }
        for s in &args[4..] {
            let t: f64 = s.parse()?;
            let mut img = video::media::Image::new(p.video.width, p.video.height);
            video::compose::render(&snap, t, &mut img, &get);
            let out = dir.join(format!("frame_{t:07.2}.png"));
            write_png(&img, &out)?;
            println!("{}", out.display());
        }
        return Ok(());
    }
    // let every sampler build its keys
    let t0 = std::time::Instant::now();
    loop {
        d.update(false);
        let busy = d.project.tracks.iter().flat_map(|t| t.instruments.iter()).filter_map(|s| s.sampler()).any(|s| s.sample.is_some() && (s.building.is_some() || s.rt.is_none()));
        if !busy && t0.elapsed().as_secs_f64() > 0.5 {
            break;
        }
        if t0.elapsed().as_secs() > 600 {
            return Err(anyhow!("samplers did not finish building"));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    println!("samplers ready in {:.1} s", t0.elapsed().as_secs_f64());
    d.project.render.folder = Some(dir.clone());
    d.project.render.range = daw::render::Range::Song;
    let render = |d: &mut daw::DawState| -> anyhow::Result<PathBuf> {
        d.start_render();
        let job = d.render.take().ok_or_else(|| anyhow!("render did not start: {:?}", d.status))?;
        job.rx.recv()?.map_err(|e| anyhow!(e))
    };
    match mode {
        "audio" | "video" => {
            if mode == "audio" {
                d.project.render.what = daw::render::What::Audio;
                d.project.render.audio = daw::render::AudioFormat::Flac;
            } else {
                d.project.render.what = daw::render::What::Video;
            }
            let t0 = std::time::Instant::now();
            let out = render(&mut d)?;
            println!("{} ({:.1} s)", out.display(), t0.elapsed().as_secs_f64());
        }
        "stems" => {
            d.project.render.what = daw::render::What::Audio;
            d.project.render.audio = daw::render::AudioFormat::Flac;
            let n = d.project.tracks.len();
            let muted: Vec<Vec<bool>> = d.project.tracks.iter().map(|t| t.clips.iter().map(|c| c.muted).collect()).collect();
            // optional 1-based track range: `stems FROM TO`
            let from = args.get(4).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).max(1) - 1;
            let to = args.get(5).and_then(|s| s.parse::<usize>().ok()).unwrap_or(n).min(n);
            for i in from..to {
                // solo the track, and mute the others' clips so their instruments sit idle (faster)
                for (j, t) in d.project.tracks.iter_mut().enumerate() {
                    t.solo = i == j;
                    for (c, m) in t.clips.iter_mut().zip(&muted[j]) {
                        c.muted = *m || i != j;
                    }
                }
                d.snap_dirty = true;
                d.update(false);
                let name = d.project.tracks[i].name.clone();
                d.project.render.name = format!("{:02} {}", i + 1, name);
                let out = render(&mut d)?;
                println!("{}", out.display());
            }
        }
        m => return Err(anyhow!("unknown mode {m} (audio, video, stems or frames)")),
    }
    Ok(())
}

/// `--video-test OUTDIR [VIDEO]`: a sampler and an audio track playing a video, two scenes
/// with a morph, flips and effects. Checks pixels of rendered frames, exports an MP4 and
/// round-trips the project file.
fn video_test(args: &[String]) -> anyhow::Result<()> {
    use anyhow::{anyhow, ensure};
    use daw::project::*;
    use video::model::*;
    let dir = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing OUTDIR"))?);
    std::fs::create_dir_all(&dir)?;
    let src = match args.get(2) {
        Some(v) => PathBuf::from(v),
        None => {
            // left half red, right half blue, with a tone
            let p = dir.join("halves.mp4");
            let st = std::process::Command::new(video::tool("ffmpeg"))
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=320x180:d=2:r=30", "-f", "lavfi", "-i", "color=c=blue:s=320x180:d=2:r=30"])
                .args(["-f", "lavfi", "-i", "sine=frequency=261.63:duration=2", "-filter_complex", "[0][1]hstack[v]", "-map", "[v]", "-map", "2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
                .arg(&p)
                .status()?;
            ensure!(st.success(), "ffmpeg could not make the test video");
            p
        }
    };
    let mut d = daw::DawState::new();
    let (buf, _) = audio::load_file(&src)?;
    println!("audio from video: {:.2} s, {} ch", buf.duration_secs(), buf.num_channels());
    let tid = d.project.tracks[0].id;
    d.load_sample_into(tid, None, std::sync::Arc::new(buf), "clip", Some(src.clone()), Some((60, 0.0)));
    let sampler_video = |d: &daw::DawState| d.project.track(tid).and_then(|t| t.instruments.iter().find_map(|s| s.video.clone()));
    ensure!(sampler_video(&d).as_deref() == Some(src.as_path()), "sampler did not pick up the video");
    // an edit coming back from the sample editor (no path) keeps the video
    let back = d.project.track(tid).and_then(|t| t.instruments[0].sampler()).and_then(|s| s.sample.clone()).unwrap();
    d.load_sample_into(tid, None, back, "clip", None, None);
    ensure!(sampler_video(&d).as_deref() == Some(src.as_path()), "editor round trip lost the video");
    d.add_midi_clip(tid, 0.0, 8.0).unwrap();
    if let Some(n) = d.selected_notes_mut() {
        for (i, k) in [60u8, 60, 67, 65, 60, 72, 67, 60].iter().enumerate() {
            n.push(Note { start: i as f64, len: 0.9, key: *k, vel: 100, selected: false, slide: false, ..Default::default() });
        }
    }
    {
        let t = d.project.track_mut(tid).unwrap();
        t.video.flip = FlipMode::AlternateH;
        t.video.add_fx(video::fx::VideoFx::new(video::fx::VideoFxType::NoteFade));
    }
    let (b2, _) = daw::DawState::load_audio(&src, d.engine.sample_rate()).map_err(|e| anyhow!(e))?;
    let aud = d.project.tracks[1].id;
    d.add_audio_clip(Some(aud), 0.0, b2, "clip", Some(src.clone()));
    {
        let t = d.project.track_mut(aud).unwrap();
        let mut c = video::fx::VideoFx::new(video::fx::VideoFxType::Color);
        c.params[2] = 0.0; // greyscale
        t.video.add_fx(c);
    }
    d.project.bpm = 120.0;
    let v = &mut d.project.video;
    let (a, b) = (v.new_id(), v.new_id());
    v.scenes.push(Scene::auto(a, "Both", &[tid, aud]));
    v.scenes.push(Scene { id: b, name: "Solo".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(tid, 0, 0, 1, 1)] }, bg: [0, 0, 0], layers: vec![] });
    let cid = v.new_id();
    v.cues.push(Cue { id: cid, beat: 4.0, scene: b, transition: Transition::Morph, len: 1.0, ease: Default::default(), lead: false });
    // not cued: a full-frame clip behind a 3×3 of the sampler, with a 4×4 of voice and
    // trail cells in the top-right quarter (for screenshots of the layer editor)
    let (c, l1, l2) = (v.new_id(), v.new_id(), v.new_id());
    let mut sc = Scene { id: c, name: "Layers".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(aud, 0, 0, 1, 1)] }, bg: [0, 0, 0], layers: vec![] };
    sc.add_layer(l1, 3, 3);
    for (col, row) in [(0, 0), (2, 0), (1, 1), (0, 2), (2, 2)] {
        sc.layers[0].grid.slots.push(Slot::new(tid, col, row, 1, 1));
    }
    sc.layers[0].grid.gap = 0.1;
    // the centre cell turned and zoomed in (roam + lens)
    sc.layers[0].grid.slots[2].roam.rotate = 12.0;
    sc.layers[0].grid.slots[2].roam.scale = 1.2;
    sc.layers[0].grid.slots[2].lens.zoom = 1.5;
    sc.add_layer(l2, 4, 4);
    sc.layers[1].area = [0.5, 0.0, 1.0, 0.5];
    sc.layers[1].bg = Some([20, 20, 30]);
    for k in 0..4u32 {
        let mut s = Slot::new(tid, k, 0, 1, 1);
        s.voice = k + 1;
        sc.layers[1].grid.slots.push(s);
        let mut s = Slot::new(tid, k, 3, 1, 1);
        s.delay = 0.25 * (k + 1) as f64;
        s.opacity = 1.0 - 0.2 * k as f32;
        sc.layers[1].grid.slots.push(s);
    }
    v.scenes.push(sc);

    let snap = video::snap::VideoSnap::build(&d.project);
    let cache = video::media::VideoCache::default();
    let s = cache.preview(&src);
    if let Some(e) = s.wait() {
        return Err(anyhow!("decode: {e}"));
    }
    println!("decoded {} frames at {:.1} fps ({:.2} s)", s.frame_count(), s.fps(), s.duration());
    let get = |p: &std::path::Path| Some(cache.preview(p));
    let mut img = video::media::Image::new(640, 360);
    let px = |img: &video::media::Image, x: u32, y: u32| {
        let i = ((y * img.w + x) * 4) as usize;
        [img.px[i], img.px[i + 1], img.px[i + 2]]
    };
    let mut fails = Vec::new();
    // beat 0.25 / 1.25 (0.125 s / 0.625 s): the sampler cell is the left half; its left
    // quarter shows red unflipped, blue flipped. The audio cell is greyscale.
    for (t, want_red) in [(0.125, true), (0.625, false), (1.125, true)] {
        video::compose::render(&snap, t, &mut img, &get);
        write_png(&img, &dir.join(format!("frame_{t:.3}.png")))?;
        let c = px(&img, 60, 180);
        let red = c[0] > 150 && c[2] < 100;
        let blue = c[2] > 150 && c[0] < 100;
        let g = px(&img, 380, 180);
        let grey = (g[0] as i32 - g[2] as i32).abs() < 12;
        println!("t={t:.3}: sampler cell {c:?} ({}), audio cell {g:?} ({})", if red { "red" } else if blue { "blue" } else { "?" }, if grey { "grey" } else { "colour" });
        if red != want_red || (!red && !blue) {
            fails.push(format!("flip wrong at {t}"));
        }
        if !grey {
            fails.push(format!("colour effect missing at {t}"));
        }
    }
    // after the morph: the sampler fills the frame
    video::compose::render(&snap, 3.1, &mut img, &get);
    write_png(&img, &dir.join("frame_solo.png"))?;
    let c = px(&img, 600, 180);
    println!("t=3.1: right edge {c:?}");
    if c[0] < 100 && c[2] < 100 {
        fails.push("solo scene does not fill the frame".into());
    }
    // halfway through the morph
    video::compose::render(&snap, 2.25, &mut img, &get);
    write_png(&img, &dir.join("frame_morph.png"))?;

    // export
    let mp4 = dir.join("export.mp4");
    let t0 = std::time::Instant::now();
    // through the Render window's path: settings saved in the project, background job
    let render = |d: &mut daw::DawState| -> anyhow::Result<std::path::PathBuf> {
        d.start_render();
        let job = d.render.take().ok_or_else(|| anyhow::anyhow!("render did not start: {:?}", d.status))?;
        job.rx.recv()?.map_err(|e| anyhow::anyhow!(e))
    };
    d.project.render.folder = Some(dir.clone());
    d.project.render.name = "export".into();
    let got = render(&mut d)?;
    ensure!(got == mp4, "rendered to {} instead of {}", got.display(), mp4.display());
    let info = video::media::probe(&mp4)?;
    println!("export: {}x{} {:.1} fps, {:.2} s, audio {} ({:.1} s to render)", info.width, info.height, info.fps, info.duration, info.has_audio, t0.elapsed().as_secs_f64());
    if info.width != 1280 || info.height != 720 || !info.has_audio || info.duration < 4.0 {
        fails.push("export has the wrong format".into());
    }
    // the other video formats (short: the loop region)
    d.project.render.range = daw::render::Range::Loop;
    d.project.loop_start = 0.0;
    d.project.loop_end = 2.0;
    for f in [daw::render::VideoFormat::Mp4H265, daw::render::VideoFormat::WebmVp9, daw::render::VideoFormat::MovProRes] {
        d.project.render.video = f;
        let out = render(&mut d)?;
        let i = video::media::probe(&out)?;
        println!("{:?}: {} {:.2} s, video {} audio {}", f, out.file_name().unwrap().to_string_lossy(), i.duration, i.has_video, i.has_audio);
        if !i.has_video || !i.has_audio || (i.duration - 1.0).abs() > 0.1 {
            fails.push(format!("{f:?} render is wrong"));
        }
    }
    // audio only, the loop region (2 bars at 120 BPM = 4 s, no tail), as FLAC
    d.project.render.what = daw::render::What::Audio;
    d.project.render.audio = daw::render::AudioFormat::Flac;
    d.project.render.range = daw::render::Range::Loop;
    d.project.loop_start = 0.0;
    d.project.loop_end = 8.0;
    let flac = render(&mut d)?;
    let ai = video::media::probe(&flac)?;
    println!("audio render: {} {:.2} s", flac.display(), ai.duration);
    if flac.extension().and_then(|e| e.to_str()) != Some("flac") || ai.has_video || (ai.duration - 4.0).abs() > 0.05 {
        fails.push(format!("loop render to FLAC is wrong ({:.2} s)", ai.duration));
    }

    // automation, an LFO and a linked pattern copy, so the saved project shows them all
    {
        use daw::automation::*;
        let a = &mut d.project.automation;
        a.lanes.push(Lane { id: 1, target: Target::TrackVolume(tid), enabled: true, clips: Vec::new(), points: vec![Point { beat: 0.0, value: 0.3, curve: 0.0, ease: Default::default() }, Point { beat: 4.0, value: 0.66, curve: 0.4, ease: Default::default() }, Point { beat: 6.0, value: 0.5, curve: 0.0, ease: Default::default() }] });
        a.lfos.push(Lfo { id: 2, name: "Wobble".into(), shape: Shape::Triangle, beats: 0.5, routes: vec![Route { target: Target::TrackPan(tid), amount: 0.6, base: 0.5 }], ..Default::default() });
        a.next_id = 3;
        if let Some(c) = d.project.track(tid).and_then(|t| t.clips.first()).map(|c| c.pattern) {
            d.insert_pattern(c, Some(tid), 8.0);
        }
    }
    // sample editor -> DAW with video: cut the middle out and reverse the rest, as the
    // editor's time map would, then let the DAW cut a matching video
    {
        use video::timemap::TimeMap;
        let (tsid, sbuf) = {
            let t = d.project.track(tid).unwrap();
            let sl = t.instruments.iter().find(|s| s.video.is_some()).unwrap();
            (sl.id, sl.sampler().unwrap().sample.clone().unwrap())
        };
        let sr = sbuf.sample_rate;
        let n = sbuf.len();
        let mut map = TimeMap::identity(n, sr);
        map.splice(n / 4, n / 2, TimeMap::default());
        let m = map.len();
        let rev = map.reversed();
        map.splice(0, m, rev);
        let mut edited = (*sbuf).clone();
        edited.splice(n / 4, n / 2, &audio::AudioBuf::new(edited.num_channels(), 0, sr));
        let edited_secs = edited.duration_secs();
        d.load_sample_into(tid, Some(tsid), std::sync::Arc::new(edited), "clip", None, None);
        d.set_edited_video(daw::VideoTarget::Slot(tid, tsid), src.clone(), map, sr);
        let t0 = std::time::Instant::now();
        while !d.bakes.is_empty() && t0.elapsed().as_secs() < 60 {
            d.update(false);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let v = d.project.track(tid).unwrap().instruments.iter().find(|s| s.id == tsid).unwrap().video.clone();
        match v {
            Some(p) if p != src => {
                let i = video::media::probe(&p)?;
                println!("edited video: {} {:.2} s (sample {:.2} s)", p.file_name().unwrap().to_string_lossy(), i.duration, edited_secs);
                if (i.duration - edited_secs).abs() > 0.1 || i.has_audio {
                    fails.push("the cut video doesn't match the edited sample".into());
                }
                // sending the same edit again reuses the cut
                let mut again = TimeMap::identity(n, sr);
                again.splice(n / 4, n / 2, TimeMap::default());
                let m = again.len();
                let rev = again.reversed();
                again.splice(0, m, rev);
                d.set_edited_video(daw::VideoTarget::Slot(tid, tsid), src.clone(), again, sr);
                if !d.bakes.is_empty() {
                    fails.push("the same edit was cut twice".into());
                }
                // put the original back for the rest of the test
                let orig = video::timemap::TimeMap::identity(n, sr);
                d.load_sample_into(tid, Some(tsid), sbuf.clone(), "clip", None, None);
                d.set_edited_video(daw::VideoTarget::Slot(tid, tsid), src.clone(), orig, sr);
                // the cut lives in the user's data folder: don't leave test files there
                let _ = std::fs::remove_file(&p);
            }
            other => fails.push(format!("no cut video: {other:?} {:?}", d.status)),
        }
    }
    // project round trip
    let proj = dir.join("video_test.karvus");
    let before = (d.project.video.clone(), d.project.tracks.iter().map(|t| t.video.clone()).collect::<Vec<_>>());
    daw::file::save(&d, &proj)?;
    let w = daw::file::load(&mut d, &proj)?;
    let ids: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
    let mut after_v = d.project.video.clone();
    // ids change on load; compare by track position
    after_v.map_tracks(|id| ids.iter().position(|x| *x == id).map(|i| i as u64));
    let mut before_v = before.0.clone();
    let old_ids = [tid, aud];
    before_v.map_tracks(|id| old_ids.iter().position(|x| *x == id).map(|i| i as u64));
    let after_t: Vec<_> = d.project.tracks.iter().map(|t| t.video.clone()).collect();
    let reloaded_video = d.project.tracks[0].instruments.iter().find_map(|s| s.video.clone());
    if reloaded_video.as_deref() != Some(src.as_path()) {
        fails.push("the sampler's video was not saved".into());
    }
    let clip_video = d.project.tracks[1].clips.first().and_then(|c| if let ClipData::Audio(a) = &c.data { a.video.clone() } else { None });
    println!("reloaded with warnings {w:?}");
    if before_v != after_v || before.1 != after_t || clip_video.as_deref() != Some(src.as_path()) {
        fails.push("project round trip lost video settings".into());
    }
    if fails.is_empty() {
        println!("video test OK ({})", dir.display());
        Ok(())
    } else {
        Err(anyhow!("video test failed: {}", fails.join("; ")))
    }
}
