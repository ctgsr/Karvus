# AGENTS.md

Guide for coding agents working on **Karvus**, a Rust sample editor + DAW for YTPMV work
(tuning samples, every kind of pitch shifting / stretching, a sampler, VST2 / VST3 / CLAP
hosting, automation and LFOs, and note-driven video with MP4 / WebM / MOV and audio renders). See `FEATURES.md` for the user-facing feature list.
It runs on **Linux and Windows**: keep both building (see "Platforms" below).

## Build, run, test

The dev machine is **NixOS**. Always build inside the nix shell, which provides ALSA,
Rubber Band, X11/Wayland/GL, ffmpeg (baked in as `KARVUS_FFMPEG_DIR`), the libraries that plugins dlopen, and CMake with the
pinned MuScriptor sources (built into karvus; the first build takes a few minutes longer):

```sh
nix-shell --run 'cargo build --release'
nix-shell --run 'cargo test --release'
./target/release/karvus [FILE.wav | PROJECT.karvus]   # runs without the shell (see "Runtime library path")
```

- `./build.sh [linux|windows] [--nix|--no-nix]` builds Linux and the MinGW Windows cross build (`target/x86_64-pc-windows-gnu/release/karvus.exe`, MuScriptor on the CPU only: `build.rs` passes CMake the MinGW compilers and links libstdc++ and the thread library statically; check with `wine … --muscriptor-helper --devices`); it keeps the project shell's Linux paths out of the Windows build.
- Rust 1.96+ (`rust-version` in `Cargo.toml`; eframe's font provider needs it). Outside nix, plain `cargo build --release` works on any Linux (with a C and C++ compiler for WORLD, `pkg-config` and the ALSA headers: the only system library linked at build time) and on Windows (MSVC build tools). Rubber Band is loaded at run time and ffmpeg run as a program. `BUILDING.md` has the per-distribution steps: keep it in step when build or runtime dependencies change.
- Use release builds. The DSP is far too slow in debug for the tests and CLIs.
- Keep the build at **zero warnings**.
- `egui::Id::new` and `Ui::id` are deprecated in egui 0.38. Use `ui.scope_id().with(..)` or `Id::NULL.with(..)`.
- Add a new runtime library to `runtimeLibs` in `shell.nix`. `build.rs` bakes those directories into the binary's RPATH and into `KARVUS_LIB_DIRS` (only on Linux, only for `/nix/store` paths: elsewhere both stay empty).

### Platforms

- OS differences live in `src/platform.rs` (config / data / cache folders, `quick_exit`, file locks, "is this pid a Karvus", private temp files, `canonicalize` without Windows' `\\?\` prefix, hidden files, COM setup in `init_thread`). Use it instead of `HOME`, `/proc`, `libc` or `std::os::unix` in shared code. The XDG variables are honoured on every OS (so tests can point at scratch folders); otherwise Windows uses `%APPDATA%` / `%LOCALAPPDATA%`.
- `libc` and `x11rb` are Unix-only dependencies and `windows-sys` is Windows-only, so a stray use breaks the other build: put such code behind `#[cfg(...)]`.
- Plugin editors: `plugins/editor.rs` picks `x11win.rs` (Linux) or `win32win.rs` (Windows) and the matching CLAP window API / VST3 platform type. On Windows the editor window's messages are dispatched by winit's loop; loops without a GUI call `editor::pump_messages`. Plugins only register fds (CLAP posix-fd, VST3 run loop) on Linux; `poll_fds` is a no-op elsewhere.
- VST3 bundles: `Contents/x86_64-linux/NAME.so` (`ModuleEntry`) or `Contents/x86_64-win/NAME.vst3` (`InitDll`). VST2 files are `.so` / `.dll`. Search paths per OS are in `plugins::search_paths`.
- Rubber Band is loaded at run time (`dsp/rubberband.rs`, `available()`); without it the Rubber Band algorithms fall back to the built-in PV / spectral shifter, so tests pass either way.
- On Windows, scratch dirs for the CLIs: set `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_CACHE_HOME` as on Linux. The app scans plugins on start; for screenshots without a scan, point `CommonProgramFiles`, `ProgramFiles` and `LOCALAPPDATA` at an empty folder for that process.

### Tests

`cargo test --release` covers:
- stretch lengths, pitch and tuning DSP;
- sampler envelope (rendered and preview-fallback keys, and during a pending rebuild); unrendered keys silent live, awaited offline;
- headless piano-roll interaction tests;
- the source finder: a synthetic "film" (kick, hat, held tone, pluck, noise) found and sorted, strictness / filters, chunk edges, and the streamed ffmpeg scan matching the in-memory one;
- video: snapshot events / flips / cues, smart hold, arpeggio steps, lens / roam, TV effect, motion blur, video effect automation, pictures and colour sources, the scene lane (headless), compositor colour maths and pixel tests (sub-scene layers, voice and trail cells; `Source::still` is a solid test frame), blend modes and the look effects (`blend_modes`, `look_effects`), scopes (`scopes_place_colours`), LUTs (`cube_files`, `lut_effect`), masks (`mask_effect`), text sources (`text_pictures`, `text_cells_are_transparent`), transitions and easing (`per_pixel_transitions`, `keyframe_easing`, lead-in cues in `snap::tests`), proxies (`proxies_are_reused`), the GPU compositor against the CPU one (`gpu_matches_cpu`: every effect, blend mode, roam / lens, layers, each transition, motion blur; skipped without an adapter; `gpu_speed` is an ignored benchmark), hardware encoder arguments (`hwenc`), JPEG splitting, scene grid and layer editing (headless);
- MCP (`mcp::tests`: a session that builds a track, notes, an effect and a parameter, with errors and undo; the live link refuses a wrong token);
- Nostr sharing (`nostr::tests`): NIP-19 keys, event ids / signatures, NIP-49's test vector, posts, address checks, and `share_end_to_end` (a local Blossom server and relay on 127.0.0.1, never the real network);
- groups: routing through a group's fader, mute / solo, nesting, save / load, fold not counted as an edit (`group_tracks_mix_through_the_group`); lanes under tracks take their clicks (`lane_under_track_takes_clicks`); the Automation window keeps its size (`window_keeps_its_size`); windows go past the screen edges (`windows_go_past_the_screen_edges`), the dock (`dock_and_float_round_trip`, `drag_a_tab_out_of_the_dock`);
- automation: envelopes, LFO shapes, rendered fades / LFO gating, note-triggered modulators (retrigger, single, delay / fade, steps, ADSR, velocity; rendered), lane editing (headless), save / load of automation and pattern links (`KARVUS_MOD_PROJECT=FILE` saves a project with one of each modulator, for screenshots);
- linked patterns (copies, make unique, clone, paste);
- unsaved-change detection (`unsaved_changes`), track moves, drag-to-reorder (`widgets::tests`, the scene list);
- undo of every kind of change (`undo_everything`), autosave and recovery, sidechain ducking and track order, render outputs locked to local files (`output_is_local`), factory presets;
- clip number keys and the playhead after paste / duplicate (`number_keys_and_playhead_after_paste`), clip effects rendered and saved with their automation (`clip_effects_render_and_save`), sends pre / post fader and polarity (`sends_reach_their_group`), plugin delay compensation (`delay_compensation`), sub-samplers rendered and saved (`sub_samplers_play_and_save`), sends / comments / bin / markers / sampler automation saved (`mixer_bin_markers_round_trip`), sampler modulation and filter (`modulated_volume_pitch_and_filter`);
- copy / paste of FX (`copy_fx_between_tracks`) and of scenes / sub-scenes (`copy_paste_scenes`, incl. tracks found by name in another project);
- syllables, vibrato and scratch (`daw::voicemod`: curve rate / integral, baby scratch, edges, syllable detection; `sampler::tests::syllables_and_scratch` renders them; `video::snap` maps syllables and scratch onto the video), quick notation (`daw::notation`: syllable digits, chord symbols; `pianoroll::tests::quick_notation`, `syllable_keys`), new video effects (`grade_outline_shadow`, `swirl_and_wave`, `echo_copies_trail_behind`, `scratch_moves_the_video`);
- slide notes: the bend curve, a rendered glide (zero-crossing pitch before / during / after), VST2 pitch bend conversion, drawing slides in the piano roll;
- FL Studio import (a hand-written .flp: tempo, sample search by name, step notes, linked / muted / offset clips);
- MIDI files (round trip, type 1 with running status, tempo / signature changes into the tempo map), audio to MIDI (melody engine on a synthetic line, MuScriptor helper output), the model manifest;
- note tools (`notefn`), the tool panel's preview / apply / cancel / undo, scale snap (headless);
- clip and note copy / paste (`clip_clipboard`: rows, spacing, repeat paste, cut, duplicate, undo; `copy_paste_notes`: at the pointer, chained, from clipboard text), Shift-drag without snap, settings round trip, moving models;
- stems, freeze, bounce (`tap_points`, `stem_names`, `stems_line_up`, `stem_track_selection`, `freeze_matches_live`, `freeze_saves_and_undoes`, `freeze_goes_out_of_date`, `video_only_is_silent`, `bounce_track_matches`);
- MIDI input (`midi_in::tests`: parsing, sustain pedal, routing to the target tracks, ports coming and going), MIDI recording (`midi_take_to_clip`, `sustain_and_stop_close_notes`, `midi_take_empty_adds_nothing`) and MIDI learn (`midi_learn_maps_and_takes_over`, `midi_learn_replaces`, `midi_map_round_trip`);
- clip fades and the anti-click (rendered, saved), the tempo map (ramps, inverse, bars across signatures, metronome clicks) and rendered timing through it;
- shaping and harmonic effects (`dsp::shape`: stack voices / taper, noise blur incl. an IR, resonance suppressor and its sensitivity, oversampled saturation, the loop finder), `dsp::clean` (low cut, cleanliness, harmonic limiter), `dsp::harmonic` and `dsp::world` (pitch accuracy of the shifters and vocoder engines), `dsp::shaper` (envelopes, pitch curve, EQ, trim, analysis), multisample render + SFZ (`multisample`), the own devices (`pcm`: companding, ADPCM / delta coders; `waverom`: 8-bit waves, tuning, release; `modal`: pitch and decay), raw / ROM import (`rawimport`: G.711 tables, format guess, two-chip combine, ADPCM decoder = encoder, split at silences), the preview's decode size (`preview_quality_changes_the_decode_size`), R128 loudness (`dsp::loudness`: EBU 1 kHz reference, gating, true peak) and render normalisation (`loudness_normalisation`), the meter devices (`meters`), device panels (`devpanel`: every parameter in one card, panels draw, envelope drag), split / strip silence / templates / snapshots (`daw::edit`), the character compressors and mix tools (`character`, `mixtools`), plugin crash quarantine (`crash_guard_quarantines`), project clean-up (`finds_unused_project_files`), the sample sandbox (`sandbox::tests`: render cache, autotune), shortcuts (`ui::shortcuts`: table, rebinding in Settings, exact modifiers, save / load files), the clip launcher (`daw::session`: quantum, cancel, follow actions, legato, written spans; `launched_clips_replace_the_arrangement` renders (incl. the arrangement going silent) and saves; `filling_the_session`: drops, send, move / copy, scenes from the arrangement, copy back; `ui::daw::session::tests` clicks and drags in the page), and the drum kit (`ui::kit`: layer mix with solo, trim, chains and listen points, no-wrap step loop and presets, undo, save / load, export).

The piano-roll tests (`ui::daw::pianoroll::tests`) drive the real UI code with synthetic egui events: press, drag, Ctrl+drag, right-click, Ctrl+wheel and edge-scroll. When you change editing behaviour, extend them. Notes on the harness:
- Pass held modifiers as `Event::ModifiersChanged`; egui ignores the modifiers on button events.
- Ctrl+wheel arrives as `zoom_delta()`, not as scrolling.

### Headless verification CLIs (`src/main.rs`)

| command | checks |
|---|---|
| `--daw-test SAMPLE [OUT_PREFIX] [PLUGIN]` | renders a riff with every sampler pitch algorithm and prints the cents error per note (all within ±2.5 c except frequency shift, which is inharmonic by design) |
| `--rack-test SAMPLE [PROJECT]` | two layered samplers (key split, transpose, volume); optionally loads a project and lists the racks |
| `--make-demo OUT.karvus SAMPLE [PLUGIN]` | builds a project, saves it and loads it again (PLUGIN: a plugin file, or `builtin:ID` for a Karvus device, e.g. `builtin:karvus.trio`) |
| `--play-test PROJECT [secs]` | realtime playback through the sound card (**audible**: ask first) |
| `--synth-test PLUGIN [ID] [OUT]`, `--plugin-test PATH`, `--plugin-gui PATH [secs]` | plugin hosting checks (`--plugin-gui` opens a window) |
| `--scan-plugins [--force]`, `--list-plugins` | plugin database |
| `--gpu-info` | the video compositor's GPU adapter and the hardware encoders ffmpeg can use (`video::hwenc`) |
| `--audio-devices` | audio backends (ALSA, JACK, WASAPI) and their output / input devices |
| `--midi-inputs` | MIDI input ports (midir) |
| `--info FILE`, `--tune IN OUT [NOTE] [ALGO]` | pitch detection / tuning |
| `--flp-info FILE.flp`, `--flp-import FILE.flp OUT.karvus` | FL Studio import: dump the parsed project, or import it and print tracks, clips and warnings |
| `--midi-info FILE.mid` | MIDI file parts, channels, programs, tempos |
| `--find-sounds FILE [N] [strict\|loose]` | the source finder: scans a video / recording and prints the best N per category (set `XDG_CACHE_HOME` to a scratch folder: scans are cached) |
| `--download-model small\|medium\|large` | the MuScriptor downloader (network: ~209 MB for small; use a scratch `XDG_DATA_HOME`) |
| `--transcribe FILE [melody\|small\|medium\|large] [OUT.mid]` | audio to MIDI with the timing and the notes per instrument |
| `--mcp [PROJECT]` | MCP server on stdin / stdout: proxies to a running Karvus with `settings.mcp_live` on, else headless on PROJECT (pipe JSON-RPC lines in to test; use scratch `XDG_*` folders) |
| `--nostr-test` | Nostr without the network: signs and verifies a note and a video post, round-trips the encrypted key, builds the upload auth header |
| `--video-test OUTDIR [VIDEO]` | makes a test video (red/blue halves), checks flips and effects on rendered frames, a morph, renders through the Render path (MP4, H.265, WebM, ProRes MOV, and a loop-region FLAC) and round-trips the project (it also saves `OUTDIR/video_test.karvus` with automation, an LFO and linked patterns: handy for GUI screenshots) |

Put scratch output (WAVs, screenshots, test projects) in a temp or scratch directory, never in the repo.

### GUI checks

- The compositor is **niri**. Screenshot a window with `niri msg action screenshot-window --id <ID> --path <ABS_PATH>`, getting the id from `niri msg -j windows` (`app_id == "karvus"`).
- **Always pass `--id`** to niri window actions, so they never touch the user's focused window.
- Kill test instances by PID (`pgrep -x karvus`), never with `pkill -f`.
- `KARVUS_WINDOWS=Video,Preview` (any window titles or names, comma separated) opens exactly those panels at start (`none` opens none; a docked panel opens as the dock's tab, so name one docked panel); with `PianoRoll` in the list, the first pattern of the opened project is selected (add `NoteTool` for a note tool open on it, `Type` for the quick notation bar). `Transcribe` opens Convert to MIDI on the first audio clip, `Settings` the Settings window, `About` the About window, `Tune` / `Drums` the sample editor on that tab (`KARVUS_KIT=FILE.karvuskit` opens a drum kit), `Share` the Share on Nostr window on the file in `KARVUS_SHARE`, `Finder` the Find sounds window (scanning `KARVUS_FINDER=FILE` if set), `Raw` the Import raw / ROM window (on `KARVUS_RAW=FILE`, plus `KARVUS_RAW2=FILE` as the second chip). Point `XDG_CONFIG_HOME` at a scratch folder so the real settings aren't touched. With `Mixer`, the first effect's panel is open. `KARVUS_TRACK=N` selects track N (from 1), e.g. for `Instrument`. With `Video,Scenes`, the video editor opens on its Scenes page with the first scene's top layer selected. `Sandbox` opens the sample editor's Sandbox tab (`KARVUS_SANDBOX_DEMO` adds steps); `Session` opens the Session panel (`KARVUS_SESSION_DEMO` copies each track's first clips into slots).
- No input-injection tool is installed, and you must not move the user's mouse. For interaction, write a headless egui test like the piano-roll harness.

## Layout

```
src/main.rs            CLI dispatch, runtime-library re-exec (Linux), quick exit on quit
src/platform.rs        OS differences: folders, exit, locks, process check, temp files
src/app.rs             App state (editor + DAW), mode switch, editor<->DAW links, per-frame logic
src/audio.rs           AudioBuf, file loading (symphonia), WAV writing incl. smpl root note
src/playback.rs        sample-editor playback
src/chain.rs           sample-editor effect chain (built-in effects + plugins)
src/dsp/               pitch detect, pitch shift (PitchAlgo), stretch (StretchAlgo), tune,
                       resample, effects (EffectType param tables), rubberband FFI, notes,
                       shape (stack, noise blur with noise EQ / IR, resonance suppressor with a sensitivity
                       curve, saturation, loop finder), clean (smart low cut, cleanliness, per-harmonic
                       limiter, harmonic analysis), harmonic (harmonic-peak shift, zero-padded PV),
                       world (WORLD vocoder via rsworld-sys: pitch, envelopes, tuning engines, breathiness),
                       shaper (volume / pitch envelopes, EQ bands, trim helpers, spectrum / crest / correlation)
src/plugins/           Plugin trait + VST2 / VST3 / CLAP hosts, editor (x11win / win32win editor windows),
                       db.rs (plugin database: scan, describe, cache, fuzzy search),
                       builtin/ (Karvus's own devices, Format::Builtin: registry, BuiltinPlugin, one file per device;
                       synth.rs has the shared instrument pieces: event loop `run`, ADSR, voice picking, bend / slide tuning)
src/daw/project.rs     Project model (UI-owned) and the immutable Snap the engine plays
src/daw/engine.rs      cpal realtime engine: BLOCK=512, sample-accurate MIDI, rack mixing,
                       track/master FX, metronome, offline render (export)
src/daw/sampler.rs     SamplerSettings, SamplerRt (per-key render cache), SamplerVoices (ADSR...)
src/daw/mod.rs         DawState: transport, undo, tracks/clips, racks, FX, sampler sync, export
src/daw/file.rs        .karvus JSON save/load (+ NAME_files/ with WAVs and plugin state)
src/daw/render.rs      render settings (saved in the project), formats -> ffmpeg args, the background render job
src/daw/flp/           FL Studio .flp import: parse.rs (event reader, ported from DawVert, GPL-3.0-or-later),
                       mod.rs (FLP -> Project: channel tracks, linked pattern clips, audio clips, sample search)
src/daw/edit.rs        split at playhead, strip silence, track templates (`data_dir()/templates`, added with
                       `file::append_tracks`), snapshots (`NAME snapshots/` next to the project)
src/daw/session.rs     clip launcher: Session (scenes, quantum), SlotSettings (launch mode, follow actions), the
                       runtime Launcher (playing / queued per track, follow actions, writing to the arrangement)
                       and the DawState side (launch, live_snapshot); page in ui/daw/session.rs
src/daw/cleanup.rs     Clean up project: unused files, stray edited videos, caches
src/sandbox.rs         sample sandbox: op stack with prefix-hash render cache, spectrogram + pitch (tab: ui/sandbox.rs)
src/ui/shortcuts.rs    the shortcut table (`Cmd`), rebinding (`settings.shortcuts`), its Settings editor and files
src/dsp/loudness.rs    EBU R128 (K-weighting, gated integrated, LRA, true peak): the Loudness meter and render normalisation
src/daw/tempo.rs       TempoMap (tempo points, ramps, signatures; saved) and Tempo (compiled: beats <-> secs, bars)
src/daw/notefn.rs      piano-roll note tools (NoteFn table: quantize, strum, arpeggiate, chop…)
src/daw/midi_import.rs .mid read / write, import as tracks or a clip
src/daw/transcribe.rs  audio -> notes: built-in melody tracker, MuScriptor via the helper process
src/models.rs          MuScriptor model manifest + resumable, verified downloader; finds / runs the helper
src/multisample.rs     tuned sample rendered over a note range (+ loops) and SFZ maps; free file names for quick exports
src/rawimport.rs       raw / ROM import: encodings (G.711 µ-law / A-law, IMA ADPCM…), two-chip combine, guess, split at silences
                       (window: ui/rawimport.rs, sample editor File menu, state on `App::raw`)
src/finder.rs          source finder: chunked ffmpeg scan (onsets, features, held notes), categories, select
src/ui/color.rs        OKLCH colour maths, contrast / polarity text, hover and press states, the clip colour recipe, track hues
src/daw/meter.rs       meter peak markers (hold, then fall) and held maxima; the UI feeds them each frame
src/ui/about.rs        About window (click KARVUS): version, commit (baked in by build.rs), licence
src/settings.rs        app settings (theme, UI scale, models folder, helper, autosave, audio devices…), saved in ~/.config/karvus
src/midi_in.rs         MIDI inputs (midir): parse, sustain pedal, `Router` (midir thread -> engine live queue for
                       `Shared::midi_targets`, and a copy to the UI for recording / MIDI learn), ports refreshed by `tick`
src/audio_dev.rs       audio backends / devices (cpal hosts incl. JACK, feature `jack`): the engine, the editor's player and
                       recording open their streams through it, from `settings.audio`
assets/                the logo: karvus-logo.svg is the source. karvus-icon.svg (the K mark on a square) and
                       karvus-logo-clear.svg (no background, for docs/) copy its paths; the window icon is
                       karvus-icon-256.png (`magick -background none assets/karvus-icon.svg -resize 256x256
                       -depth 8 PNG32:assets/karvus-icon-256.png`). docs/ has copies of both SVGs.
                       karvus.ico + karvus.rc: the .exe icon, embedded by build.rs (embed-resource; `magick
                       -background none assets/karvus-icon.svg -define icon:auto-resize=256,64,48,32,24,16
                       assets/karvus.ico`)
src/mcp/               MCP: mod.rs (JSON-RPC handling, `--mcp` stdio server, the live link `LiveServer` polled by
                       `App::mcp_requests`), tools.rs (the tool table over `DawState`)
src/nostr.rs           Nostr: keys, events, NIP-49 key file, Blossom upload, relay publish, the share Job
                       (window: ui/daw/share.rs, opened from the Render window)
src/desktop.rs         Linux `--install-desktop` / `--uninstall-desktop`: desktop entry + icons in data_base()
tools/muscriptor/      the MuScriptor helper (C++ over muscriptor.cpp), built and linked into karvus by build.rs
src/daw/voicemod.rs    syllables (+ onset auto-split), vibrato, scratch curves (rate and its integral): per voice, shared by sampler and video
src/daw/notation.rs    quick notation parsers: syllable digits and chord symbols
src/daw/automation.rs  automation lanes, LFOs, targets; AutoSnap (evaluated by the engine per block)
src/video/             media (ffmpeg I/O, JPEG frame cache), model (track video, scenes, cues),
                       fx (video effect table), snap (notes -> timed events), compose (CPU
                       compositor and the plan both compositors use), gpu/ (wgpu compositor + WGSL),
                       hwenc (hardware encoder probe and arguments), scopes (preview scopes), lut (.cube tables, cached per file; `VideoFx::file`), export (frames + mixdown -> ffmpeg)
src/ui/                egui UI. ui/daw/{arrange,pianoroll,instrument,mixer,patterns,automation,video,render,devices}.rs
                       for the DAW (all but arrange are dock tabs or floating windows, see `Win` and ui/daw/dock.rs); ui/daw/inspector.rs (left panel:
                       track, fader, inserts, sends, comment, clip with key / effects), ui/daw/bin.rs (project bin tab of
                       the right-hand browser), ui/daw/strip.rs (fader curve and fader, meter, balance knob, channel-state chips, peak and LCD readouts shared by them),
                       ui/daw/devpanel.rs groups a device's knobs into cards (by name or a hand-made `layout`)
                       with envelope / filter graphs and the Wave ROM / Modal / PCM / meter displays; ui/plugins.rs is the shared plugin picker, widgets.rs has knob/combo
                       sample editor tabs: tune.rs (+ tune_clean.rs: stretch and clean-up, harmonic graph;
                       tune_export.rs: loop finder, quick export, multisample), drums.rs (+ kit.rs: the kit
                       model: pads of layers, node chains, render cache, step loop, undo, save / export;
                       kit_ui.rs: its UI), curves.rs (point editors, plots, reduction heatmap)
```

## Architecture rules

- **UI thread owns the `Project`.** The audio thread only sees `Arc<Snap>`. After changing anything that affects sound, set `daw.snap_dirty = true`, and `DawState::update` publishes a new snapshot.
- **Plugins** are `SharedPlugin = Arc<parking_lot::Mutex<Box<dyn Plugin>>>`:
  - Load and activate them on the UI thread. The audio thread calls `process_block`.
  - Keep UI-side locks **short**: copy the values out, then draw. The audio thread blocks on the same mutex.
  - Never drop a plugin on the audio thread. Removed plugins go to `DawState.graveyard` (`bury*`) and are dropped on the UI thread once unreferenced.
  - Any new plugin format implements the block API in `plugins/mod.rs`.
- **Instrument rack:** `Track.instruments: Vec<InstSlot>`, where each slot is a `Sampler` or a `Plugin`.
  - Slots layer together and each has enabled, volume, pan, transpose and key range. The engine filters and transposes MIDI per slot and keeps `SamplerVoices` per slot id.
  - Old projects with a single `instrument` field load as one slot. Keep that compatibility in `file.rs`.
- **Sampler:**
  - `render_key()` lists the settings that change rendered audio. A different key means `SamplerRt` is rebuilt: in the background when flatten is on, synchronously otherwise.
  - Non-resample algorithms render each key on a worker thread and cache it. Uncached keys are silent live by default (`SamplerSettings::unrendered`, or resampled when set to `Resample`); offline renders (`SamplerVoices::offline`, set by `render_offline`) wait for each key.
  - Playback settings (ADSR, loop, volume, pan, voices...) must reach the playing rt **immediately**, also while a rebuild is pending. `with_play_settings` merges them and keeps the render fields of the existing renders.
- **Plugin database** (`plugins/db.rs`):
  - Each plugin file is described in a child process (`karvus --describe-plugin FORMAT PATH`, 20 s timeout), so a crashing plugin can't take Karvus down.
  - Results are cached in `~/.cache/karvus/plugins.json`, keyed by mtime, together with favorites and recents.
  - Don't clear `DISPLAY` for the child: JUCE plugins fail to load without it.
- **Runtime library path (Linux / nix):** NixOS-built plugins have their own RUNPATH and ignore our RPATH when they dlopen `libXrandr`, `libXinerama` and the like. JUCE then sees no screens and segfaults in `createEditor`.
  - `main()` re-execs once with `LD_LIBRARY_PATH` set from `KARVUS_LIB_DIRS` (guarded by `KARVUS_LIBPATH_SET`).
  - The process ends with `platform::quick_exit` (`_exit`, or `TerminateProcess` on Windows) because some plugins (Cardinal) crash in their static destructors.
- **Built-in devices** (`plugins/builtin/`): a device is a `Desc` (id, param table of `effects::ParamDesc`, meters) plus a `Dsp`; add it to `builtin::ALL`. They implement `Plugin`, so chains, racks, automation and saving need nothing extra. Params live in the lock-free `Shared` (`PluginSlot::builtin`): the UI (`ui/daw/builtin.rs`) reads and writes it and never locks the plugin. State is saved by parameter *name*, so keep names stable. The `Dsp` must not allocate in `process`. Every plugin gets `set_transport` (tempo, beat, playing) before each block. Panels: a device without its own panel in `builtin::panel` gets `devpanel` cards when it has more than 10 parameters (or a `devpanel::layout`); name parameters `Group thing` ("Osc 1 level", "Filter attack") and they sort themselves. Meter slots can also carry a command from the panel (the Loudness meter's reset: the panel sets it, the `Dsp` clears it).
- **Groups:** `TrackKind::Group` tracks are buses: `Track::parent` names the group a track plays into (saved by index; `Project::set_parent` refuses loops and non-groups, `parent_of` checks both). The order of `project.tracks` doesn't have to keep groups together: `Project::tree` gives the display order (each group followed by its tracks; `folded` hides them) for the arrangement and mixer. The engine adds each audible track's output into its group's `TrackRt::gl/gr` (else the master); `track_order` runs a group's tracks before it, and `snapshot` makes solo reach into and out of groups. `folded` and `show_auto` are view state, left out of the fingerprints (no unsaved mark, no undo step).
- **Sends and PDC:** `Track::sends` (`TrackSend`: group, gain, pre / post fader) add a track's output into a group's `gl/gr` besides its own output; `track_order` runs senders before their groups. `project::compensate` (called by `snapshot`) sets `InstSlotSnap::delay`, `TrackSnap::delay` and `Snap::latency` from each plugin's `latency()` (read with a short lock when the snapshot is built); the engine runs `Delay` lines (`MAX_PDC`, allocated on first use).
- **Clips:** `Clip::key` is a number key (1–9, unique: `set_clip_key`; `place_clip_key` drops a copy at the playhead and moves the playhead after it, as `paste_clips` / `duplicate_clips` do through `playhead_after`). `Clip::fx` is an audio clip's own chain (rendered into `TrackRt::cl/cr`, run until `CLIP_FX_TAIL_SECS` after the clip; copies get new instances through `fresh_clip`; saved as `CLIP_FX + clip * 1000 + i` in automation targets) and `Clip::video_fx` runs after the layer's effects (`Event::fx`). Bury clip plugins wherever clips go away.
- **Sub-samplers:** `Sampler::subs` (max `MAX_SUBS`); `unit(i)` / `unit_mut(i)` (0 = main). `InstSnap::Sampler` holds one `SamplerRt` per unit; a note's `sub` reaches the sampler as `MidiEvent::sub` (pseudo status `SUB`, sampler slots only, like `SLICE`) just before the note on. `Target::Sampler { param }` indexes `automation::SParam` (append only: saved by index); the engine passes the values as `SamplerVoices::mods`, smoothed per sample.
- **Taps, freeze, bounce, stems:** `Snap::tap` (`TapPoint::PreFader` / `PostFader`) makes the engine output one track's signal instead of the master; stems (`DawState::stem_renders`, Through the mix = `Project::snapshot_soloed`), freeze (`Track::frozen`, played by the engine in place of instruments, clips and inserts; `Project::freeze_key` says when it's out of date) and bounce (`apply_bounce`; `Track::video_only` silences a track but keeps its video) all use it. Freeze / bounce render on a thread (`FreezeJob`, `BounceJob`).
- **MIDI input and learn:** `App::midi` (`midi_in::MidiIn`); the UI sets `Shared::midi_targets` (armed instrument tracks, else the selected one) and `midi_sub`, and passes the polled messages to `DawState::midi_in` (MIDI takes, `midi_cc`). `Project::midi_map` (saved with targets mapped like automation's) drives `Project::set_target_base` with soft takeover; learned (channel, CC) pairs are kept from the instruments by the router.
- **Sidechain:** `PluginSlot::sidechain` names a source track (saved by track index). The snapshot carries `Snap::order` (`track_order`: sources before the tracks they key; loops hear the previous block) and the engine copies each source's post-fader output (`TrackRt::ol/or`) into `Rt::keys` before calling `set_sidechain` on the effect. Built-ins read it as `Cx::key`; list them in `builtin::takes_sidechain`.
- **Presets** (`src/presets.rs`): device presets by parameter name (factory table + user JSON in `data_dir()/presets/<id>/`), and video effect chains (`presets/video/`). `factory_presets_are_valid` checks the factory names.
- **Effects:** add built-in effects to the `EffectType` param tables in `dsp/effects.rs`. The UI and presets are generated from them. Video effects work the same way (`VideoFxType` in `video/fx.rs`, applied in `video/compose.rs`).
- **Windows and the dock:** the DAW panels are keyed by `Win`; each is a tab of the bottom dock (`ui/daw/dock.rs`, `Windows::docked`, saved as `settings.docked`) or a floating `egui::Window`. Render and Preview always float (`Windows::dockable`). Knobs and faders take no mouse wheel (accidental changes while scrolling). Open one with `DawState::show(Win::X)` (a window comes to the front, a docked panel becomes the dock's tab; either gets the keyboard); `windows.focus` decides where piano-roll shortcuts go. `ui::daw::panel_body` draws a panel in either place, so a panel's view must work at any size. Floating windows use `ui::window_bounds` so they can go past the screen edges. The Devices panel (`ui/daw/devices.rs`) shows the selected track's chain.
- **Patterns:** MIDI clips sharing a non-zero `Clip::pattern` are linked copies. `DawState::sync_patterns` (every frame) copies the selected clip's notes and name to the other copies, so edit the selected clip and the rest follow. New MIDI clips get a fresh pattern id; `make_unique` gives one a new id.
- **Automation:** every target is a normalised 0..1 value (`automation::Target`). Lanes are drawn by `ui::daw::automation::lane` with a `LaneView` (the window's own view, or the arrangement's, where `arrange::automation_rows` puts a track's lanes under it when `Track::show_auto` is on). The `Snap` carries an `AutoSnap`; the engine evaluates it at the start and end of each block, ramps gains, and sets plugin parameters only when they change. Project files store tracks by index and plugins by position (instrument slot i, FX 1000 + i), so keep `file.rs` mapping both ways when adding targets. Modulators (`automation::Lfo`: LFO, ADSR, steps, expression) that use notes keep a `NoteState` in the engine: every block first collects all tracks' events, feeds the note ons / offs to the modulators (by `AutoSnap::sources`), and only then evaluates the targets. Their times are on `Rt::clock`, which runs while stopped too. The engine writes each modulator's output to `ModOut` (lock-free) for the displays. A modulator's `source` is a track id, so map it in `Automation::map`.
- **Tempo:** never turn beats into time with `project.bpm` directly. Use `Project::tempo()` (a compiled `tempo::Tempo`: `secs`, `beat`, `bpm`, `dur`, `add_secs`, `bar_at`, `bar_lines`), `Snap::tempo` in the engine, `VideoSnap::tempo` in video, or `DawState::beat_to_sample` / `sample_to_beat`. `project.bpm` and `beats_per_bar` are the values at the start; `tempo_map` holds the changes (a signature at beat 0 overrides `beats_per_bar`, for 6/8 starts). Beats are quarter notes everywhere. Audio clips play at their own speed from their start.
- **Session (clip launcher):** `Track::slots` (one `Option<SlotClip>` per `Session::scenes` row; `fit_slots` pads them) and `Project::session` are saved and undoable; what plays is `DawState::launcher` (not saved). Launches are in song beats on the UI thread: `Launcher::tick` (from `DawState::update`) starts queued clips, fires follow actions half a beat early so they land on time, and records spans while writing to the arrangement. Publish with `DawState::live_snapshot()` (never `project.snapshot()` for the live engine): it adds `TrackSnap::launch` (playing and queued clips, `LaunchSnap::passes` loops them without allocating) and, while `Launcher::engaged` (from the first launch until Back to arrangement or stop), `Snap::session_only` (every track's arrangement silent) with the loop off. In the engine a track skips its arrangement clips when `session_only` or a launch is live in the block, and switching flushes held notes. The page is a panel (`Win::Session`, `ui/daw/session.rs`; `page` draws it on a bare `DawState` for tests); it records its slot rects in `DawState::session_slots` each frame so the arrangement's clip drag can drop onto them (arrange.rs, at `drag_stopped`), and slot drags are `SlotDrag` egui DnD payloads that the arrangement takes too. `Project::clip` / `clip_mut` also find slot clips (the piano roll edits them; `sync_patterns` covers them). Offline renders and freeze use the arrangement only.
- **Drum kit** (`ui/kit.rs`, UI in `ui/kit_ui.rs`, state on `App::drums`): a layer renders `input` -> trim -> its `chain` of `Node`s; a pad mixes its audible layers (pitch, gain, offset) and runs its own chain. Renders go through `RenderCache`, keyed by a hash of the input `Arc` and each node's settings, so listening at node *i* or redrawing reuses the prefix. View state (`open`, `sel`, `chain_open`) stays out of `sound_key`, which drives undo (`Kit::checkpoint` after each gesture) and the loop restart. Kit files store nodes by type with effect params by name; audio paths must stay inside the kit's folder.
- **Find sounds** (`finder.rs`, window in `ui/finder.rs`, state on `App::finder`): the scan streams mono 44.1 kHz out of ffmpeg in 60 s chunks to worker threads (`scan_chunk`; a chunk only keeps sounds that start in its own minute, so overlaps don't double them). Changing `Detect` needs a new scan (and changes the cache key; bump `VERSION` when the analysis changes); `Filter` only re-runs `select` / `counts`. Category conditions are soft ramps (`gt` / `lt`) around the old `sampfind` thresholds and `fit` takes their minimum, so strictness 0.5 means "meets every threshold". Cuts come from `media::extract_audio_range`, and their video goes through `set_edited_video` with a one-segment `TimeMap`. Both live in `settings` (`finder_detect`, `finder_filter`).
- **MCP** (`src/mcp/`): tools run on the UI thread (headless: the `--mcp` loop; live: `App::mcp_requests` answers what `LiveServer`'s listener thread queued, then repaints). `tools::call` checkpoints before and after an editing tool, so each call is one undo step. Add a tool to `tools::all()` with a JSON schema; return errors with `bail!` (they reach the model as `isError` results, not protocol errors). Paths from a client are made absolute; render outputs go through `video::local_output`. `--mcp` swaps stdout for stderr (`platform::take_stdout`) so nothing else can print into the protocol. The live link (127.0.0.1, random token in a 0600 file in `platform::private_runtime_dir`: `XDG_RUNTIME_DIR` or a 0700 folder in the cache, never the shared temp folder) is off unless `settings.mcp_live`; clients trust the file only if `platform::is_own_private_file`, and the server reads the token line with a 5 s timeout and a size cap, at most `MAX_PENDING` connections at a time, and caps message lines. Tests: `mcp::tests` (a session; the token).
- **Nostr sharing** (`nostr.rs`, window `ui/daw/share.rs`, state on `DawState::share`): nothing goes out until the user clicks Publish. The secret key is only on disk as NIP-49 `ncryptsec` (`nostr::key_path`, private file) and in memory once unlocked; never put it in `settings.json`, logs or the status line. Relays must be `wss://` and servers `https://` (plain only to localhost, for tests). Tests use local mock servers: never publish to real relays from tests or CLIs.
- **Audio to MIDI:** the MuScriptor helper is linked into karvus (`build.rs` runs CMake on `tools/muscriptor`, links the archives from CMake's file API and sets `cfg(muscriptor)`; skipped with a cargo warning when CMake fails, or with `KARVUS_NO_MUSCRIPTOR=1`) and runs as a child process, `karvus --muscriptor-helper …` (`models::helper()`; a separate `karvus-muscriptor` from Settings / `KARVUS_MUSCRIPTOR` wins): raw 16 kHz mono f32 in a private temp file, `progress …` lines on stderr, JSON notes on stdout, cancelled by closing its stdin. It must exit with `_Exit` (a thread blocked reading stdin would deadlock `exit`). Models are downloaded at a pinned Hugging Face revision and checked by sha256 (`models.rs`); never bundle them (CC BY-NC).
- **Syllables, vibrato, scratch** (`daw/voicemod.rs`): `SamplerSettings::syllables` are fractions of the whole sample; `syllable_span` maps one onto the prepared (trimmed, reversed) source. A note's `syl` / `syl_off` reach the sampler as a `MidiEvent::slice` (pseudo status `SLICE`, sent just before the note on, key-ranged and transposed like notes, only to sampler slots: never let one reach a plugin). Vibrato and scratch are playback settings (not in `render_key`) evaluated from the voice's own time; `SamplerVoices::spb` carries the tempo. The video reads the same settings: `Event::mods` holds them and `Event::src_time` integrates the scratch, so audio and picture stay in step; keep the two in agreement (e.g. a curve starting backwards starts from the part's far end in both).
- **Slide notes** (`Note::slide`): they make no sound. The engine turns them into `MidiEvent::tuning` events (status `TUNING`, per key, every 32 samples while a slide moves a note; the curve is `project::slide_bend`). Samplers bend voices, CLAP / VST3 get tuning note expressions (VST3 note id = key), VST2 slots get pitch bend over `InstSlot::bend_range`. Skip slide notes wherever notes mean sound (key renders, video events).
- **Video edits:** the sample editor keeps a `video::timemap::TimeMap` (sample ranges -> source-video seconds) next to `App::buf`, in the undo stack and the clipboard. Every edit must update it: splice / slice / reverse (`MapHint::Reverse`, or `Job::reverse` for effect jobs) / scale; `set_buffer` spreads it over the new length as a fallback. `DawState::set_edited_video` bakes it with ffmpeg in a background `BakeJob` (or uses the source if unedited) and `poll_bakes` sets the slot / clip video.
- **GPU video:** `video::render` draws a frame on the GPU (`video/gpu/`: wgpu, own headless device, `cell.wgsl` per cell and `post.wgsl` for transitions) when `settings.video_gpu` is on and an adapter works, else with `compose::render`; after one GPU error it stays on the CPU. Both compositors draw from `compose::plan` and `compose::prepare_list`, so a new effect goes into `prepare` / `shade` (CPU) **and** `cell.wgsl` (an `Op` or a `Cell` field, encoded in `gpu::cell_u`), and `gpu_matches_cpu` must keep passing. Always call `video::render` from the preview and exports, never `compose::render` directly. Hardware encoders (`video/hwenc.rs`) are probed once per run by encoding one frame; the render job falls back to the software arguments when one fails.
- **Video:** each rack slot sends its own video (`InstSlot::video`, any instrument kind). `load_sample_into` sets it from a video path (a `None` path keeps it); users can set it by hand for plugins. `TrackVideo` only holds how it's shown (flip, effects, fit…); its old `source` field is read as `legacy_source` and moved to the first sampler (or slot) on load, and a `video` inside a saved sampler is moved to its slot. UI-thread only (no audio-thread work). `VideoSnap::build(&project)` is cheap and rebuilt every preview frame; `compose::render` draws any size. A `Scene` is a base `Grid` plus `layers: Vec<SubScene>` (grids over an area, drawn in order); `Scene::cells` lists everything to draw bottom to top, so use it (not `grid.slots`) wherever all cells matter. A `Slot` can show one voice (`Layer::voices`, from `assign_voices`) and a trail delay in beats. Its `lens` transforms the picture and its `roam` the cell (`Roam::apply` moves / scales the rect in `Scene::cells`; turn, crop and drift are applied in `compose::prepare`). Video effects have ids per track (`TrackVideo::add_fx`, `fix_ids` on load); `Target::VideoFx` automates their parameters and `VideoSnap::at(t)` applies lanes and modulators (note ones replay the layer events) before drawing, so call `compose::render`, never draw from a snapshot without it. `Layer::events` is an `Arc` so that copy is cheap. Colour sources are `color:#rrggbb` paths (`video::color_source`) and text sources `text:{json}` paths (`video::text`, drawn with ab_glyph into a transparent picture; `Prepared::src_alpha` makes both compositors use its alpha), made by `VideoCache` without ffmpeg (`video::is_generated`: not files); pictures (`IMAGE_EXT`) decode like one-frame videos. Decoded frames come from `VideoCache` (one decode per file and size, background thread, JPEG in memory; the preview's size comes from `settings.video_preview` through `VideoCache::set_preview`, called by `App::apply_settings`); the export decodes at the size each file is drawn at, then drops those sizes. Preview-size decodes (up to 720 lines) are saved as proxies (`media::proxy_path`: the JPEG stream, named by the file's path / size / date and the decode size) and read back instead of decoding; tests use a temp proxy folder. Transitions: `compose::plan` eases the cue's progress (`model::Ease`) once; per-pixel ones go through `compose::pick` (CPU) and `pick` in post.wgsl (GPU).

## UI conventions (egui 0.38)

- **Hit-test at the press position** (`pointer.press_origin()`), not where `drag_started` fires. Drags only start after a threshold, and the old code missed note and clip edges because of this.
- **Clickable containers:** never make a card or row clickable with `ui.interact(rect, ...)` *after* drawing its contents. That area sits on top and swallows the clicks of the buttons inside (this broke Remove in the instrument rack). Use `ui.scope_builder(UiBuilder::new().sense(Sense::click()), ...)` instead, which registers the click area below the children. The headless test in `ui::daw::instrument::tests` finds buttons by their painted labels.
- **Zoom input:** Ctrl+wheel and trackpad pinch only appear in `i.zoom_delta()`; egui removes them from `smooth_scroll_delta`.
- **Hints and shortcuts:** use `.hint(text)` (`ui::HintExt`) instead of `on_hover_text`, so the status bar's hint line shows it too. Keyboard commands go in the `commands!` table in `ui/shortcuts.rs` (id, label, scope, default keys; ids are saved in `settings.shortcuts`, so keep them stable) and are checked with `shortcuts::pressed(i, Cmd::X)` / `on(ui, ..)`; show keys in menus with `with_key` / `label`, never typed by hand.
- **Plugin crashes:** loading and opening an editor go through `plugins::load` / `plugins::open_editor`, which leave a marker in `cache/karvus/inflight` while they run; a marker left by a crash quarantines that plugin at the next start (`db::take_crash_markers`, Retry in the browser).
- **Glyphs:** the UI font has no `★ ⏻ ↑↓ ←→` glyphs (they render as boxes). Paint icons or use words. `× ÷ – … ·` are fine.
- **Theme:** the palette is set at runtime (Settings), so draw with `pal::accent()`, `pal::wave()`, `pal::target()`, `pal::text_dim()`, `pal::bg()`… from `ui/theme.rs` (glob-imported with `theme::*`), never with fixed copies of those colours. `theme::set` restyles egui. Reuse the `knob`, `combo` and `module` card helpers.
- **Settings:** `crate::settings` (`get`, `save`, `config_dir`; `~/.config/karvus/settings.json`, every field `serde(default)`). Code reads values through `settings::get()` when it needs them (`models::dir`, `models::helper`, autosave), so a change applies at once. `App::prefs` is the copy the Settings window edits; `ui/settings.rs` saves it when it differs and the pointer is up, then calls `App::apply_settings`.
- **Snapping:** a drag ignores the grid while Shift or Alt is held: use `ui::daw::free(ui)` / `drag_snap(ui, snap)` in new drags.
- **Clip selection:** `selected_clip` is the main clip (piano roll, menus); `clip_sel` holds the whole selection. Use `selected_clips()`, `select_clips`, `copy_clips` / `paste_clips(at)` / `cut_clips` / `duplicate_clips` / `delete_clips`. `arrange_hover` and `pr.hover_beat` say where Ctrl+V pastes.
- **Note names:** the default naming is FL Studio (**C5 = middle C**, 261.63 Hz), via `OctaveConvention`.
- **Undo:** DAW undo is whole-project: an `UndoState` is a clone of the `Project` (audio and plugin instances shared by `Arc`) plus the values of built-in devices. `DawState::checkpoint` compares `file::edit_fingerprint` (no plugin locks) with the last checkpoint and pushes the old state if it changed; `App::logic` calls it after a finished gesture (button released, key, drop; not while a text field has focus). `push_undo` before an edit is still right (it checkpoints first). `restore` keeps the path / name, reuses matching sampler renders and buries plugins that went away. New project-level state only needs to be in `Project` (and `Clone`) to be undoable; anything outside it, like built-in params, must be added to `UndoState`.
- **Reordering lists:** use `widgets::Reorder` (give it each item's drag-sensing response, then `finish` returns `(from, to)`; `widgets::move_item` applies it). Tracks move with `DawState::move_track`. Effects copy as `FxCopy` (plugin ref + state + params, `DawState::copy_fx` / `paste_fx`, new instances via `load_plugin`); scenes and sub-scenes copy as `SceneCopy` (`copy_scene` / `paste_scene` with `ScenePaste`), which remembers track names to remap ids.
- **Autosave:** `file::Autosave` (on `DawState`, set up by `App::new` unless `KARVUS_NO_AUTOSAVE` is set) saves every minute while unsaved to `data_dir()/autosave/<pid>.karvus`: plugin states on the UI thread, audio (once per `Arc`) and the JSON on a thread. A clean close, `mark_saved` or a clean project removes it; `find_recoverable` lists the ones of dead processes and `recover` opens one keeping its original path.
- **ffmpeg:** inputs go through `media::local_input` and outputs through `video::local_output` (`file:` protocol, `-protocol_whitelist file`); temporary files are `video::TempFile` (new, private). Project files are untrusted: never hand ffmpeg a path from a project without these.
- **Unsaved changes:** `file::fingerprint` hashes what `save` would write (samples by `Arc` identity, plugin states by content); `DawState::saved` is the fingerprint at the last save / open / new, and `unsaved()` compares. Anything the UI changes just by being drawn shows up as an unsaved change, so normalise such fields in the model (e.g. `SamplerSettings::sync_interp`, also called on load). Anything that throws the project away goes through `ui::daw::replace_project(app, Pending::…)`; the window close is caught in `App::logic`.

## Ported code

Karvus is AGPL-3.0-or-later. Parts are ported from Zrythm (AGPL-3.0-or-later, © Alexandros Theodotou): `ui/color.rs`, `ui/daw/strip.rs`, `daw/meter.rs` and the monitor section in `daw/engine.rs`. Ported files start with an SPDX line and a header naming the Zrythm files and the copyright; keep it when editing, and add one when porting more. Never use the Zrythm name or logo for Karvus or its features (it is a trademark): name themes and features in our own words. GPL-2.0-only code can't be used.

## Working agreements

- **Git:** commit only when asked. Never commit `target/` or scratch output (WAVs, screenshots, test projects).
- **Verify before claiming:** build, run the tests and the relevant CLI, and take a screenshot for UI work. Report failures honestly.
- **Docs:** update `FEATURES.md` when user-facing behaviour changes (`README.md` for supported systems, running and the CLI), and `BUILDING.md` when dependencies or build steps do.
- **Privacy:** never put the user's Linux username, hostname or home directory path (`/home/<user>/…`) in the codebase, docs, tests, comments or commit messages. Use `~`, `$HOME`, `dirs`-style lookups or placeholders like `/path/to/file` instead.
