# Karvus

A DAW and sample editor for YTPMV work, written in Rust.

- **DAW mode:** arrange sampler / VST instrument / audio tracks, write notes in a piano roll, mix them with plugin FX chains, and export.
- **Sample editor:** tune samples to C5 (or any note), stretch and pitch them with many algorithms (including Rubber Band), run them through built-in effects and VST2 / VST3 / CLAP plugins, and fix drum hits.

## DAW

- **Tracks:** instrument tracks and audio tracks. Each has volume, pan, mute, solo, a meter and an FX chain of plugins; there is a master FX chain too.
- **Arrangement:** drag clips to move them (snap to grid, or between tracks), drag their edges to resize or trim, Ctrl+D duplicates, Del deletes, right-click for more. Double-click an empty spot on an instrument track to create a MIDI clip. Ctrl+drag on the ruler sets the loop. Ctrl+wheel (or the Zoom − / + buttons) zooms, and Shift+wheel scrolls. Dragging the playhead, a loop or a clip past the edge scrolls the timeline.
- **Instrument rack:** every instrument track has one rack. "+ Add instrument" opens a single list with the Karvus Sampler first, then every VST2 / VST3 / CLAP instrument. Add as many as you like and they play together (layering). Each layer has on/off, volume, pan, transpose and a key range, so you can split the keyboard (for example, a bass below C5 and a lead above it). Click a layer to edit it on the right.
- **Plugin search:** a fuzzy search over name, vendor and type ("pad synth", "reverb", "valhalla"). It has Instruments / Effects / All tabs and format toggles. A plugin that exists in several formats is shown once, with CLAP / VST3 / VST2 badges you can click, and the best format is used by default. Favorites (the star) and recently used plugins stay on top. Up/Down + Enter picks. Plugins are described in a background child process (so a crashing plugin can't take Karvus down) and cached in `~/.cache/karvus/plugins.json`. Rescan / Full rescan buttons are in the list.
- **Piano roll:**
  - Click to add a note. Keep the button held and drag right to draw its length.
  - Drag a note's body to move it, its right edge to change the length, and its left edge to move the start.
  - Ctrl+drag a note to duplicate it, Shift+click to add to the selection, Ctrl+drag empty space to box-select, and right-click or right-drag to erase. Alt turns snapping off.
  - Keys: Up/Down transposes (Shift = octave), Left/Right moves, Shift+Left/Right changes the length, Ctrl+C / X / V / D copy, cut, paste and duplicate, Del deletes, Esc deselects.
  - The toolbar edits the length and velocity of the selected notes, and has Quantize starts / ends, Legato, ×2 / ÷2 and the new-note length. Clicking a note makes its length the default for new notes.
  - The ruler shows bar numbers: click it to move the playhead, or drag its coloured marker to change the clip length.
  - Zoom: Ctrl+wheel (or a trackpad pinch) for time, Alt+wheel for key height, plus the Zoom − / + and Keys − / + buttons, and Fit to show the whole clip.
  - Dragging a note, a selection box or the playhead past the edge scrolls the view, and the view follows the playhead during playback when Follow is on.
  - Also: a ghost preview of the note under the cursor, and a velocity lane.
- **Karvus Sampler:** every key can be pitched with any algorithm: resample/varispeed, stretch+resample (WSOLA, phase vocoder, PaulStretch, granular, Rubber Band...), PSOLA, spectral with formant control, frequency shift, and Rubber Band.
  - Non-realtime algorithms render each key in the background and cache it; until a key is ready it plays with realtime resampling.
  - Root note: detect it with any pitch-detection algorithm, set it by hand, or take it from the WAV's `smpl` chunk.
  - Optional flatten (autotune) of the sample onto its root before it's mapped to keys.
  - Big waveform with draggable start / end and loop handles. Drop a file on it to replace the sample.
  - Knobs (drag, Shift = fine, double-click = reset) and a draggable ADSR graph.
  - Reverse, loop (forward / ping-pong), one-shot, cut-itself, mono + glide, velocity, and key tracking on/off (for drums).
  - A keyboard strip shows the root key and the keys already rendered; click it to audition the whole rack.
- **Mixer & FX:** "+ FX" on any strip (or master) adds an effect and opens its window. Click an effect in a strip to edit it in the panel on the right: open or close its window, bypass it, set dry/wet, and change every parameter with sliders. This also covers plugins with no window of their own, such as Airwindows. "Edit" on the strip toggles the window, and double-clicking the name does too.
- **Plugins:** instruments get MIDI and every plugin opens its native editor. Edits made in the editor reach the audio thread.
- **Browser:** click a file to preview it. Drag it onto an audio track to make a clip, onto an instrument track or the sampler to load it as the sample. You can also drop files from your file manager.
- **Sample editor link:** double-click an audio clip (or use "Edit in sample editor" on a sampler) to open it in the sample editor, then press "Send back to DAW". "To DAW sampler" turns the open sample into a new sampler track.
- **Projects:** `name.karvus` (JSON) plus a `name_files/` folder holding the audio and the plugin state chunks, so plugins reopen exactly as you left them.
- **Export:** mixdown to WAV, or straight into the sample editor.
- **Also:** a metronome, and the computer keyboard plays the selected track (Z–M and Q–I rows).

## Run

```sh
nix-shell                 # provides ALSA, X11/Wayland, GL, Rubber Band libs
cargo run --release -- [file.wav]
```

When you build inside `nix-shell`, the library paths are baked into the binary, so afterwards `./target/release/karvus` runs on its own.

## Sample editor

**Tuning (Tune tab)**
- Pitch detection: YIN, McLeod/MPM, autocorrelation, harmonic product spectrum, cepstrum, zero-crossing. You set the range, threshold, silence gate, frame size and hop.
- How the sample's pitch is summarized: median, mean, most common note, loudest frame, or the attack. You can also type in the pitch yourself and nudge it by octaves, semitones or cents.
- Target options:
  - Any note. The octave naming follows **FL Studio (C5 = middle C)**, scientific (C4) or Ableton (C3).
  - The nearest note of a scale (12 scales).
  - Any frequency.
- Octave handling: exact, closest, only down, only up. Plus a fine offset in cents and an A4 reference (440, 432, …).
- Correction modes: static shift, flatten/autotune (strength, retune speed, vibrato kept), or root note only (the audio is untouched).
- A reference sine tone at the target, and a pitch contour drawn over the waveform.
- Saving writes a WAV `smpl` chunk (root note + loop points), so samplers pick up the root automatically.

**Time stretch:** resample/tape, OLA, WSOLA, phase vocoder, phase-locked PV, PV with transient preservation, PaulStretch, granular, and **Rubber Band** (R3 "finer" / R2 "faster" engines, with every option: transients, detector, phase, window, smoothing, formants, pitch mode, channel handling). You can stretch by a factor, to a length in seconds, or to beats at a BPM.

**Pitch shift:** resample (with nearest/linear/cubic/sinc interpolation), stretch+resample (with any stretch algorithm), PSOLA, spectral with formant preservation and formant shift, a frequency shifter, and Rubber Band. All of these except stretch+resample can follow an autotune curve.

**Effects chain:** 40 built-in effects (EQ/filters, dynamics, distortion, bitcrusher, modulation, delay, reverb, reverse reverb, stutter, tape stop, pitch envelope, make-loopable, robotize, whisperize, …). Hosted VST2, VST3 and CLAP plugins can be mixed into the same chain in any order, each with dry/wet, bypass and a tail length. Plugins can be edited in their native editor or with generic sliders.

**Drums:** one-click fixes (trim, punch, tighten, kick drop, crunch, …), hit detection, and exporting every hit to its own WAV.

**Editing:** undo/redo, cut/copy/paste, crop, silence, loop points, and sample-rate conversion. The audition keyboard (mouse, or the Z–M / Q–I key rows) plays the sample relative to its root note.

## CLI

```
karvus --info FILE
karvus [project.karvus | sample.wav]
karvus --tune IN.wav OUT.wav C5 [resample|stretch|psola|spectral|freqshift|rubberband]
karvus --list-plugins
karvus --plugin-test PATH [ID]
karvus --plugin-gui PATH [SECONDS]
karvus --synth-test PLUGIN [ID] [OUT.wav]        # play a C5 chord through an instrument
karvus --daw-test SAMPLE.wav [OUT_PREFIX] [PLUGIN]  # render a riff with every sampler pitch algorithm
karvus --rack-test SAMPLE.wav [PROJECT]          # two layered samplers (key split + transpose); load a project
karvus --scan-plugins [--force]                  # build the plugin database
karvus --make-demo OUT.karvus SAMPLE.wav [PLUGIN]   # build and save a small demo project
karvus --play-test PROJECT.karvus [SECONDS]      # play a project through the sound card
```

## Limitations

- No plugin delay compensation. Tempo is fixed per project (no tempo automation), and there is no automation lanes or audio recording yet.
- DAW undo covers clips and notes, not track, plugin or mixer changes.
- Rendering non-resample sampler keys takes a moment the first time each key is used, which is why the realtime fallback exists.
