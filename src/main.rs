mod app;
mod audio;
mod chain;
mod daw;
mod dsp;
mod playback;
mod plugins;
mod ui;

use std::path::PathBuf;

/// Hosted plugins (built with their own RUNPATH) dlopen() X11 helpers like libXrandr by
/// name; on NixOS nothing is on the default search path and our RPATH doesn't apply to
/// them, so JUCE editors crash without screens. Re-exec once with LD_LIBRARY_PATH set.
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
    let Ok(exe) = std::env::current_exe() else { return };
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env("LD_LIBRARY_PATH", parts.join(":"))
        .env("KARVUS_LIBPATH_SET", "1")
        .exec();
    eprintln!("note: could not re-exec with plugin library path: {err}");
}

fn main() {
    ensure_plugin_lib_path();
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 3 && args[1] == "--describe-plugin" {
        std::process::exit(plugins::db::describe_main(&args[2], std::path::Path::new(&args[3])));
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
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Karvus")
            .with_app_id("karvus")
            .with_inner_size([1400.0, 860.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native("Karvus", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, file))))) {
        eprintln!("failed to start UI: {e}");
    }
    quick_exit(0);
}

/// Exit without running library destructors: some plugins (e.g. Cardinal) crash in their
/// static destructors at process exit. Everything of ours is already saved/flushed here.
fn quick_exit(code: i32) -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    unsafe { libc::_exit(code) }
}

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
            println!("karvus --plugin-test PATH [ID]         load a plugin, run a test tone through it");
            println!("karvus --scan-plugins                  describe every plugin (vendor, instrument/effect) and cache it");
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
        "--list-plugins" => {
            for p in plugins::scan(&[]) {
                println!("{:5} {}  {}", p.format.label(), p.name, p.path.display());
            }
            Ok(())
        }
        "--plugin-test" => {
            let path = PathBuf::from(args.get(1).ok_or_else(|| anyhow!("missing PATH"))?);
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let format = match ext {
                "clap" => plugins::Format::Clap,
                "vst3" => plugins::Format::Vst3,
                _ => plugins::Format::Vst2,
            };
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
            println!("processed: in peak {:.3}, out peak {:.3}, out rms {:.3}, {} ch, {} samples", buf.peak(), out.peak(), out.rms(), out.num_channels(), out.len());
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
                let notes: Vec<Note> = keys.iter().enumerate().map(|(i, k)| Note { start: i as f64, len: 0.9, key: *k, vel: 127, selected: false }).collect();
                t.clips.push(Clip { id: 99, name: "riff".into(), start: 0.0, len: 4.0, data: ClipData::Midi(notes), muted: false });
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
            if let Some(plug) = args.get(3) {
                let path = PathBuf::from(plug);
                let format = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
                    "clap" => plugins::Format::Clap,
                    "vst3" => plugins::Format::Vst3,
                    _ => plugins::Format::Vst2,
                };
                let r = plugins::PluginRef { format, path, sub_id: None, name: String::new() };
                let mut pl = plugins::load(&r, sr as f64)?;
                pl.activate(sr as f64, plugins::BLOCK)?;
                let shared_pl = plugins::share(pl);
                let mut p = Project { bpm: 120.0, ..Default::default() };
                let tid = p.add_track(TrackKind::Instrument, "synth");
                let t = p.track_mut(tid).unwrap();
                t.instruments = vec![InstSlot::new(78, InstKind::Plugin(PluginSlot { id: 5, plugin: shared_pl.clone(), r: r.clone(), name: "synth".into(), enabled: true, mix: 1.0 }))];
                t.clips.push(Clip { id: 9, name: "c".into(), start: 0.0, len: 4.0, data: ClipData::Midi(vec![Note { start: 0.0, len: 1.5, key: 60, vel: 110, selected: false }]), muted: false });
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
            let notes = vec![Note { start: 0.0, len: 0.9, key: 55, vel: 127, selected: false }, Note { start: 1.0, len: 0.9, key: 64, vel: 127, selected: false }];
            t.clips.push(Clip { id: 99, name: "c".into(), start: 0.0, len: 4.0, data: ClipData::Midi(notes), muted: false });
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
                    n.push(Note { start: i as f64 * 0.5, len: 0.45, key: *k, vel: 90 + (i as u8 % 3) * 15, selected: false });
                }
            }
            d.duplicate_clip(cid);
            let (b2, _) = daw::DawState::load_audio(&sample, d.engine.sample_rate()).map_err(|e| anyhow!(e))?;
            let aud = d.project.tracks[1].id;
            d.add_audio_clip(Some(aud), 4.0, b2.clone(), "tone", Some(sample.clone()));
            d.add_audio_clip(Some(aud), 10.0, b2, "tone", Some(sample.clone()));
            if let Some(plug) = args.get(3) {
                let path = PathBuf::from(plug);
                let format = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
                    "clap" => plugins::Format::Clap,
                    "vst3" => plugins::Format::Vst3,
                    _ => plugins::Format::Vst2,
                };
                let r = plugins::PluginRef { format, path, sub_id: None, name: "synth".into() };
                let t = d.add_track(TrackKind::Instrument);
                d.add_instrument_plugin(t, &r);
                let c = d.add_midi_clip(t, 8.0, 8.0).unwrap();
                let _ = c;
                if let Some(n) = d.selected_notes_mut() {
                    for (i, k) in [48u8, 48, 55, 51].iter().enumerate() {
                        n.push(Note { start: i as f64 * 2.0, len: 1.8, key: *k, vel: 100, selected: false });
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
            let format = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
                "clap" => plugins::Format::Clap,
                "vst3" => plugins::Format::Vst3,
                _ => plugins::Format::Vst2,
            };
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
            let format = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
                "clap" => plugins::Format::Clap,
                "vst3" => plugins::Format::Vst3,
                _ => plugins::Format::Vst2,
            };
            let r = plugins::PluginRef { format, path, sub_id: None, name: String::new() };
            let mut p = plugins::load(&r, 44100.0)?;
            let wait: f64 = std::env::var("KARVUS_GUI_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(0.0);
            std::thread::sleep(std::time::Duration::from_secs_f64(wait));
            p.open_editor()?;
            println!("editor open for '{}'", p.name());
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs_f64() < secs && p.editor_open() {
                p.idle();
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            p.close_editor();
            println!("editor closed cleanly");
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
