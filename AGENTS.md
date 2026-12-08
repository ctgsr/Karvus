# AGENTS.md

Guide for coding agents working on **Karvus**, a Rust sample editor + DAW for YTPMV work
(tuning samples, every kind of pitch shifting / stretching, a sampler, VST2 / VST3 / CLAP
hosting). See `README.md` for the user-facing feature list.

## Build, run, test

The dev machine is **NixOS**. Always build inside the nix shell, which provides ALSA,
Rubber Band, X11/Wayland/GL and the libraries that plugins dlopen:

```sh
nix-shell --run 'cargo build --release'
nix-shell --run 'cargo test --release'
./target/release/karvus [FILE.wav | PROJECT.karvus]   # runs without the shell (see "Runtime library path")
```

- Use release builds. The DSP is far too slow in debug for the tests and CLIs.
- Keep the build at **zero warnings**.
- `egui::Id::new` and `Ui::id` are deprecated in egui 0.38. Use `ui.scope_id().with(..)` or `Id::NULL.with(..)`.
- Add a new runtime library to `runtimeLibs` in `shell.nix`. `build.rs` bakes those directories into the binary's RPATH and into `KARVUS_LIB_DIRS`.

### Tests

`cargo test --release` covers:
- stretch lengths, pitch and tuning DSP;
- sampler envelope (rendered and fallback keys, and during a pending rebuild);
- headless piano-roll interaction tests.

The piano-roll tests (`ui::daw::pianoroll::tests`) drive the real UI code with synthetic egui events: press, drag, Ctrl+drag, right-click, Ctrl+wheel and edge-scroll. When you change editing behaviour, extend them. Notes on the harness:
- Pass held modifiers as `Event::ModifiersChanged`; egui ignores the modifiers on button events.
- Ctrl+wheel arrives as `zoom_delta()`, not as scrolling.

### Headless verification CLIs (`src/main.rs`)

| command | checks |
|---|---|
| `--daw-test SAMPLE [OUT_PREFIX] [PLUGIN]` | renders a riff with every sampler pitch algorithm and prints the cents error per note (all within ±2.5 c except frequency shift, which is inharmonic by design) |
| `--rack-test SAMPLE [PROJECT]` | two layered samplers (key split, transpose, volume); optionally loads a project and lists the racks |
| `--make-demo OUT.karvus SAMPLE [PLUGIN]` | builds a project, saves it and loads it again |
| `--play-test PROJECT [secs]` | realtime playback through the sound card (**audible**: ask first) |
| `--synth-test PLUGIN [ID] [OUT]`, `--plugin-test PATH`, `--plugin-gui PATH [secs]` | plugin hosting checks (`--plugin-gui` opens a window) |
| `--scan-plugins [--force]`, `--list-plugins` | plugin database |
| `--info FILE`, `--tune IN OUT [NOTE] [ALGO]` | pitch detection / tuning |

Put scratch output (WAVs, screenshots, test projects) in a temp or scratch directory, never in the repo.

### GUI checks

- The compositor is **niri**. Screenshot a window with `niri msg action screenshot-window --id <ID> --path <ABS_PATH>`, getting the id from `niri msg -j windows` (`app_id == "karvus"`).
- **Always pass `--id`** to niri window actions, so they never touch the user's focused window.
- Kill test instances by PID (`pgrep -x karvus`), never with `pkill -f`.
- No input-injection tool is installed, and you must not move the user's mouse. For interaction, write a headless egui test like the piano-roll harness.

## Layout

```
src/main.rs            CLI dispatch, runtime-library re-exec, _exit on quit
src/app.rs             App state (editor + DAW), mode switch, editor<->DAW links, per-frame logic
src/audio.rs           AudioBuf, file loading (symphonia), WAV writing incl. smpl root note
src/playback.rs        sample-editor playback
src/chain.rs           sample-editor effect chain (built-in effects + plugins)
src/dsp/               pitch detect, pitch shift (PitchAlgo), stretch (StretchAlgo), tune,
                       resample, effects (EffectType param tables), rubberband FFI, notes
src/plugins/           Plugin trait + VST2 / VST3 / CLAP hosts, x11win (editor windows),
                       db.rs (plugin database: scan, describe, cache, fuzzy search)
src/daw/project.rs     Project model (UI-owned) and the immutable Snap the engine plays
src/daw/engine.rs      cpal realtime engine: BLOCK=512, sample-accurate MIDI, rack mixing,
                       track/master FX, metronome, offline render (export)
src/daw/sampler.rs     SamplerSettings, SamplerRt (per-key render cache), SamplerVoices (ADSR...)
src/daw/mod.rs         DawState: transport, undo, tracks/clips, racks, FX, sampler sync, export
src/daw/file.rs        .karvus JSON save/load (+ NAME_files/ with WAVs and plugin state)
src/ui/                egui UI. ui/daw/{arrange,pianoroll,instrument,mixer}.rs for the DAW,
                       ui/plugins.rs is the shared plugin picker, widgets.rs has knob/combo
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
  - Non-resample algorithms render each key on a worker thread and cache it. Uncached keys fall back to realtime resampling.
  - Playback settings (ADSR, loop, volume, pan, voices...) must reach the playing rt **immediately**, also while a rebuild is pending. `with_play_settings` merges them and keeps the render fields of the existing renders.
- **Plugin database** (`plugins/db.rs`):
  - Each plugin file is described in a child process (`karvus --describe-plugin FORMAT PATH`, 20 s timeout), so a crashing plugin can't take Karvus down.
  - Results are cached in `~/.cache/karvus/plugins.json`, keyed by mtime, together with favorites and recents.
  - Don't clear `DISPLAY` for the child: JUCE plugins fail to load without it.
- **Runtime library path:** NixOS-built plugins have their own RUNPATH and ignore our RPATH when they dlopen `libXrandr`, `libXinerama` and the like. JUCE then sees no screens and segfaults in `createEditor`.
  - `main()` re-execs once with `LD_LIBRARY_PATH` set from `KARVUS_LIB_DIRS` (guarded by `KARVUS_LIBPATH_SET`).
  - The process ends with `libc::_exit` because some plugins (Cardinal) crash in their static destructors.
- **Effects:** add built-in effects to the `EffectType` param tables in `dsp/effects.rs`. The UI and presets are generated from them.

## UI conventions (egui 0.38)

- **Hit-test at the press position** (`pointer.press_origin()`), not where `drag_started` fires. Drags only start after a threshold, and the old code missed note and clip edges because of this.
- **Clickable containers:** never make a card or row clickable with `ui.interact(rect, ...)` *after* drawing its contents. That area sits on top and swallows the clicks of the buttons inside (this broke Remove in the instrument rack). Use `ui.scope_builder(UiBuilder::new().sense(Sense::click()), ...)` instead, which registers the click area below the children. The headless test in `ui::daw::instrument::tests` finds buttons by their painted labels.
- **Zoom input:** Ctrl+wheel and trackpad pinch only appear in `i.zoom_delta()`; egui removes them from `smooth_scroll_delta`.
- **Glyphs:** the UI font has no `★ ⏻ ↑↓ ←→` glyphs (they render as boxes). Paint icons or use words. `× ÷ – … ·` are fine.
- **Theme:** colours are in `ui/theme.rs` (ACCENT pink, WAVE cyan, TARGET orange…). Reuse the `knob`, `combo` and `module` card helpers.
- **Note names:** the default naming is FL Studio (**C5 = middle C**, 261.63 Hz), via `OctaveConvention`.
- **Undo:** DAW undo snapshots clips only (`push_undo` before the first real change of an edit).

## Working agreements

- **Git:** commit only when asked. Never commit `target/` or scratch output (WAVs, screenshots, test projects).
- **Verify before claiming:** build, run the tests and the relevant CLI, and take a screenshot for UI work. Report failures honestly.
- **Docs:** update `README.md` when user-facing behaviour changes.
