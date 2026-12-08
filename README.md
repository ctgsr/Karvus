# Karvus

A DAW and sample editor for YTPMV work, written in Rust.

- **DAW mode:** arrange sampler / VST instrument / audio tracks, write notes in a piano roll, mix them with plugin FX chains, automate and modulate anything, and render to audio or video.
- **Video:** every note plays its sample's video in a grid cell, with flips, effects and scene changes, previewed live and rendered to MP4, WebM or MOV.
- **Sample editor:** tune samples to C5 (or any note), stretch and pitch them with many algorithms (including Rubber Band), run them through built-in effects and VST2 / VST3 / CLAP plugins, and fix drum hits.

## DAW

- **Windows:** Instrument, Piano roll, Patterns, Mixer, Automation, Video and Preview are floating windows. Show or hide them with the buttons under the transport or F6–F12 (F6 Instrument, F7 Piano roll, F8 Patterns, F9 Mixer, F10 Automation, F11 Video, F12 Preview). Move and resize them freely; opening one brings it to the front.
- **Tracks:** instrument tracks and audio tracks. Each has volume, pan, mute, solo, a meter and an FX chain of plugins; there is a master FX chain too. Drag a track's header up or down to move it (or Move up / Move down in its right-click menu).
- **Arrangement:** drag clips to move them (snap to grid, or between tracks), drag their edges to resize or trim, Ctrl+D duplicates, Del deletes, right-click for more. Double-click an empty spot on an instrument track to create a MIDI clip. Ctrl+drag on the ruler sets the loop. Ctrl+wheel (or the Zoom − / + buttons) zooms, and Shift+wheel scrolls. Dragging the playhead, a loop or a clip past the edge scrolls the timeline.
- **Instrument rack:** every instrument track has one rack. "+ Add instrument" opens a single list with the Karvus Sampler first, then every VST2 / VST3 / CLAP instrument. Add as many as you like and they play together (layering). Each layer has on/off, volume, pan, transpose and a key range, so you can split the keyboard (for example, a bass below C5 and a lead above it). Click a layer to edit it on the right.
- **Plugin search:** a fuzzy search over name, vendor and type ("pad synth", "reverb", "valhalla"). It has Instruments / Effects / All tabs and format toggles. A plugin that exists in several formats is shown once, with CLAP / VST3 / VST2 badges you can click, and the best format is used by default. Favorites (the star) and recently used plugins stay on top. Up/Down + Enter picks. Plugins are described in a background child process (so a crashing plugin can't take Karvus down) and cached in `~/.cache/karvus/plugins.json`. Rescan / Full rescan buttons are in the list.
- **Piano roll:**
  - Click to add a note. Keep the button held and drag right to draw its length.
  - Drag a note's body to move it, its right edge to change the length, and its left edge to move the start.
  - Ctrl+drag a note to duplicate it, Shift+click to add to the selection, Ctrl+drag empty space to box-select, and right-click or right-drag to erase. Alt turns snapping off.
  - Keys: Up/Down transposes (Shift = octave), Left/Right moves, Shift+Left/Right changes the length, Ctrl+C / X / V / D copy, cut, paste and duplicate, Del deletes, Esc deselects.
  - The toolbar edits the length and velocity of the selected notes, and has Quantize starts / ends, Legato, ×2 / ÷2 and the new-note length. Clicking a note makes its length the default for new notes.
  - Slide notes, as in FL Studio: turn on Slide in the toolbar to draw them, or tick "slide" for the selected notes. They are drawn as wedges and make no sound. A slide note glides every note it overlaps on the same track (the ones already playing when it starts) to its own key over its own length, and the note stays at that pitch. Several slides in a row chain.
    - The Karvus Sampler bends its voices. CLAP and VST3 instruments get a per-note tuning expression (if the plugin supports note expressions). VST2 instruments get pitch bend, so set "Bend" in the rack card to the plugin's own bend range (2 semitones by default).
    - The video doesn't follow slides yet: a note's clip keeps the speed it started with.
  - The ruler shows bar numbers: click it to move the playhead, or drag its coloured marker to change the clip length.
  - Zoom: Ctrl+wheel (or a trackpad pinch) for time, Alt+wheel for key height, plus the Zoom − / + and Keys − / + buttons, and Fit to show the whole clip.
  - Dragging a note, a selection box or the playhead past the edge scrolls the view, and the view follows the playhead during playback when Follow is on.
  - Also: a ghost preview of the note under the cursor, and a velocity lane.
- **Patterns:** MIDI clips are patterns, as in FL Studio. Duplicating a clip (or pasting / inserting a pattern) makes a linked copy: editing the notes of one copy edits all of them. "Make unique" (clip right-click menu or the Patterns window) unlinks a copy.
  - The Patterns window lists every pattern with a preview, its track and its number of copies. Click a pattern to edit it in the piano roll (double-click opens the piano roll), drag it onto a track to place a copy, or use Insert / Copy / Paste / Clone / Make unique / Delete. Right-click to rename.
  - In the arrangement, Ctrl+C copies the selected clip and Ctrl+V pastes it at the playhead on the selected track.
- **Automation & modulators (Automation window):**
  - "+ Automation lane" automates master volume, track volume / pan, a rack slot's volume / pan, or any parameter of any instrument or FX plugin. Click to add a point (hold to drag it), drag points (Alt: no snapping), Ctrl+drag a segment to bend it, right-click a point to delete it. Ctrl+wheel zooms.
  - "+ Modulator" adds a Bitwig-style modulator. Route one to any number of targets, each with its own bipolar amount; it adds on top of the target's lane (or its static value). Each has a live display.
    - **LFO:** sine, triangle, saw up / down, pulse, sample & hold and smooth random ("drift") shapes. Tempo sync (1/32 to 16 bars) or a free rate in Hz, phase, skew / pulse width, bipolar or unipolar.
    - **Trigger:** *Free* runs along the song (the same on every play and render). *Retrigger* restarts the LFO on every note. *Single* plays one cycle per note, then holds. Triggered LFOs have a delay and a fade-in (in beats when synced).
    - **ADSR:** an envelope opened by notes (attack, decay, sustain, release).
    - **Steps:** up to 32 drawn steps, one per sync step, with glide. Free or retriggered like an LFO.
    - **Expression:** the last note's velocity, its key (around C5) or a gate while a note is held.
    - Notes come from the tracks the modulator targets, or from a track you pick ("Notes from"), including notes you play live.
  - The engine applies automation every block and ramps gains across the block, so there is no zipper noise.
- **Karvus Sampler:** every key can be pitched with any algorithm: resample/varispeed, stretch+resample (WSOLA, phase vocoder, PaulStretch, granular, Rubber Band...), PSOLA, spectral with formant control, frequency shift, and Rubber Band.
  - Non-realtime algorithms render each key in the background and cache it (the keys used in the song start rendering as soon as they're written). Until a key is ready it stays silent, so you never hear the wrong pitch engine; "Keys not rendered yet: Preview with resampling" plays it resampled instead. Rendering always waits for every key.
  - Root note: detect it with any pitch-detection algorithm, set it by hand, or take it from the WAV's `smpl` chunk.
  - Optional flatten (autotune) of the sample onto its root before it's mapped to keys.
  - Big waveform with draggable start / end and loop handles. Drop a file on it to replace the sample.
  - Knobs (drag, Shift = fine, double-click = reset) and a draggable ADSR graph.
  - Reverse, loop (forward / ping-pong), one-shot, cut-itself, mono + glide, velocity, and key tracking on/off (for drums).
  - A keyboard strip shows the root key and the keys already rendered; click it to audition the whole rack.
- **Mixer & FX:** "+ FX" on any strip (or master) adds an effect and opens its window. Click an effect in a strip to edit it in the panel on the right: open or close its window, bypass it, set dry/wet, and change every parameter with sliders. This also covers plugins with no window of their own, such as Airwindows. "Edit" on the strip toggles the window, and double-clicking the name does too. To copy effects between strips: "Copy" next to a strip's FX label copies its whole chain and "Paste" adds the copied effects to another strip (right-click Paste to replace that chain instead); right-click an effect to copy just that one, or "Copy to" a track (or the master) directly. Copies are new instances with the same settings and plugin state.
- **Plugins:** instruments get MIDI and every plugin opens its native editor. Edits made in the editor reach the audio thread. Plugins get the project tempo and song position (VST2, VST3 and CLAP), so tempo-synced delays and arpeggiators follow the song.
- **Built-in devices:** Karvus's own effects and instruments appear at the top of the plugin lists with a KARVUS badge. They work like plugins (FX chains, racks, automation, LFOs, saved with the project), with their own knob panel and meters. Mixing devices:
  - **EQ:** 8 bands (bell, low / high shelf, low / high cut at 12–48 dB/oct, notch, band pass) on a graph over the live spectrum. Click the graph to add a band, drag a dot to move it, wheel over a dot for Q, right-click a dot to turn it off.
  - **Compressor:** threshold, ratio, soft knee, attack, release, makeup (or auto), dry/wet, peak or RMS detection and a high-pass on the detector. It shows its curve, the signal's level on it, and gain reduction.
  - **Limiter:** a 3 ms lookahead brickwall (input gain, ceiling, release); peaks never pass the ceiling.
  - **Gate:** threshold, hysteresis, attack, hold, release and range.
  - **Filter:** low / high pass (12 or 24 dB/oct), band pass, notch and peak, with resonance, drive, and cutoff modulation from an LFO (free or tempo-synced) or the input's loudness. The graph shows the response at the moving cutoff.
  - **Utility:** gain, pan, width, mono, phase invert, swap and a DC filter.
- **Space and modulation devices:**
  - **Reverb:** an 8-line feedback-delay network with a diffuser and early reflections. Decay is the real RT60; high decay, damping, size, pre-delay, modulation, low / high cut, width, ducking and freeze.
  - **Delay:** tempo-synced (or ms) stereo or ping-pong echoes. Low / high cut, tape saturation (stronger with more feedback) and diffusion act on every repeat. Time changes crossfade cleanly or glide like tape. Also wow, ducking, width and freeze.
  - **Chorus** (Classic, three-voice Ensemble, Vibrato), **Flanger** and **Phaser** (2–12 stages, with its response drawn live). Each has a tempo-syncable LFO, and 50 % mix gives the deepest effect. With negative feedback the flanger and phaser turn hollow instead of cancelling.
  - **Tremolo** and **Auto-pan:** LFO shapes with sharpening and tempo sync. Square at 1/16 makes a trance gate.
  - Tempo-synced and free LFOs follow the song position, so a render sweeps exactly like playback.
- **Glitch and voice devices:**
  - **Beat repeat:** loops a slice (1/64 to 1 bar, triplets too) from where it was triggered. Automate its Repeat switch, or give it an Interval and a Chance so it fires by itself on the grid (the same way on every play). Each repeat can drop in pitch and fade; Replace or Add mode.
  - **Tape stop:** automate Stop and the sound slows to a halt, then spins back up when it goes off. Separate stop and start times, and a curve from linear to a sudden brake.
  - **Bitcrusher** (fractional bit depth, sample rate with jitter, optional smoothing), **Distortion** (soft / hard clip, fold, tube, rectify, bit flip, with 4× oversampling, bias and tone), **Ring mod** (sine / triangle / square with drift and stereo offset) and **Frequency shifter** (±2 kHz, stereo spread, feedback spirals).
  - **Pitch shifter:** realtime, ±24 semitones with a grain window, stereo detune and feedback cascades.
  - **Robotize:** flattens a voice onto one pitch (automate Pitch for robot melodies).
  - **Vocoder:** 8–32 bands with a built-in saw carrier at a note, chords (fifth, octave, major, minor, sus4, power), noise, formant shift and sibilance pass-through.
- **Analysis devices** (the sound passes through untouched):
  - **Spectrum:** smoothed analyser with peak hold, three resolutions, C notes marked along the bottom, and the frequency, note, cents and level under the mouse.
  - **Oscilloscope:** triggered on rising or falling zero crossings so steady notes stand still, with time per division, zoom and freeze.
  - **Tuner:** the note (C5 = middle C), a cents needle and the frequency, with an adjustable A reference (415–466 Hz).
- **Browser:** click a file to preview it. Drag it onto an audio track to make a clip, onto an instrument track or the sampler to load it as the sample. You can also drop files from your file manager.
- **Sample editor link:** double-click an audio clip (or use "Edit in sample editor" on a sampler) to open it in the sample editor, then press "Send back to DAW". "To DAW sampler" turns the open sample into a new sampler track.
- **Projects:** `name.karvus` (JSON) plus a `name_files/` folder holding the audio and the plugin state chunks, so plugins reopen exactly as you left them. Closing the window (or Quit, New project, opening another project) asks whether to save when the project has changed since it was last saved or opened, and also mentions unsaved changes to the sample in the sample editor.
- **FL Studio import:** Project > Import FL Studio project (.flp)… (or open / drop an `.flp`) builds a new project from it. Supports FL Studio 12 and later; the file reader is ported from [DawVert](https://github.com/DawVert/DawVert).
  - The project's tempo and time signature are kept. Each sampler or plugin channel becomes an instrument track, named after the channel.
  - Sampler channels get a Karvus Sampler with the channel's sample, root note, pitch, sample region, reverse, loop, volume and pan. Channels played mostly with step-sequencer hits become one-shot.
  - Every pattern placed on the playlist becomes a clip on the track of each channel it plays, at the same position and length, muted if muted in FL. Copies of one pattern are linked. Patterns cut to start later in FL become their own pattern.
  - Audio clips go on one audio track per channel. Layer channels send their notes to their child channels.
  - FL saves full Windows paths, so samples are found by file name in the `.flp`'s folder and its subfolders.
  - VST and CLAP plugins are matched by name with the installed ones, and VST2 presets are restored. FL's own synths and effects (3x Osc, Sytrus, GMS…) keep their track and notes but get an empty sampler: load a sample or plugin into it.
  - Slide notes stay slide notes. Not imported: automation clips, mixer routing and effects. The status bar lists what was skipped or not found.
- **Render (F5, or the Render… button next to the window buttons):** one window for every render.
  - Video + audio: MP4 (H.264 or H.265, with AAC), WebM (VP9 + Opus) or MOV (ProRes + PCM, for editing), at 720p, 1080p, 1440p, 480p, square or vertical, 24–60 fps, with a quality setting and the audio bitrate.
  - Audio only: WAV (16 / 24-bit or 32-bit float), FLAC, MP3, Ogg Vorbis or Opus, with the bitrate for the lossy ones.
  - Range: the whole song (plus 2 s for tails) or exactly the loop region. Choose the folder and file name (by default the project's folder and name). The settings are saved with the project.
  - Project > Mixdown -> sample editor still sends the song straight into the sample editor.
- **Also:** a metronome, and the computer keyboard plays the selected track (Z–M and Q–I rows).

## Video

Made for YTPMV: the picture follows the notes.

- **Sources:** the instrument sends the video. Load a video file (mp4, mkv, webm, mov, avi…) into a sampler, or drop one on an instrument track: its sound becomes the sample and every note it plays shows its picture. Any instrument, a plugin sampler too, can get a video by hand: "Video: Set…" on its rack card or "Set video…" in the Video window (× / Clear stops the picture and keeps the sound). With several instruments layered on a track, each sends its own video for the notes in its key range. Without a Karvus sample, the video plays from its start for each note, and "follow the pitch" takes C5 as normal speed. Editing the sample in the sample editor and sending it back keeps the video. Import a video as an audio clip and the clip shows its picture.
- **Editing a video's sound:** open a video in the sample editor (or "Edit in editor" on a sampler or clip that has one) and edit it. Cuts, crops, deletes, pastes, reverses, stretches and sample-rate changes are tracked, undo included. With **Video** ticked in the editor toolbar (File menu: "Send with the video"), sending the sample to the DAW also sends a video cut / reversed / stretched to match, made by ffmpeg in the background (the instrument shows no video for those few seconds). Untick it to send the audio only, which leaves the instrument's video as it was. Cut videos are kept in `~/.local/share/karvus/edited-video/`, and sending the same edit again reuses its cut. Effects that change the length in other ways (trim silence, pad) spread the picture evenly over the new length.
- **Per track (Video window, "Track video"):** follow the sampler's region and reverse; extra offset; speed (follow the pitch like resampling does, or normal speed); flip per note (alternate left/right, alternate up/down, cycle all four, by pitch, or by position: every other beat or bar, so notes on the same beat face the same way); what shows after a note ends (freeze on the last frame, keep playing, hide, or **smart**: freeze or keep playing through the short rests inside a phrase and go blank in the long rests between phrases, the cut found from the track's own rhythm); fit (fill, fit with bars, stretch). New tracks start with alternate left/right flips and smart (freeze) note ends; projects saved earlier keep their settings.
- **Video effects:** zoom / pan / rotate, note pulse, hit zoom (punch, punch + drift, or swell to the middle of each note), spin per note, shake, mirror, pixelate, colour (brightness, contrast, saturation, hue), tint, invert, posterize, scanlines, chroma key, opacity and note fade. Each track has its own chain, run in order.
- **Scenes:** a scene is a grid layout (1×1 to 16×16, with gap and background). Drag scenes in the list to reorder them (the top one shows until the first cue). **Copy / Paste:** "Copy" copies a scene and right-clicking a layer copies that sub-scene; "Paste" puts it in as a new scene, as layers on top of the selected scene, or over the selected scene (which keeps its name and cues) or layer (which keeps its place). Copies also paste into another project: their tracks are found by name. Pick a track and drag over the grid to place it over one or more cells; a track can sit in several cells. Right-click a cell (or use the eraser) to clear it. Without scenes, every track with video gets a cell of an automatic grid.
- **Layers (sub-scenes):** "+ Layer" adds another grid on top of the scene's own, e.g. a full-frame video at the bottom, a 3×3 above it and a 4×4 above that. Each layer has its own size and gap, an area (all or part of the frame, in %), opacity, a show switch and an optional fill colour; empty cells show the layers below. Pick the layer to edit in the layer bar; drag a layer sideways (or use Down / Up) to change what draws on top; the grid shows the other layers faintly.
- **Cells:** the Cells list under the grid sets what each cell shows: *all notes*, or one **voice** (overlapping notes are numbered from the lowest, so a chord spreads over several cells; "Spread voices" makes one cell per voice of the picked track), a **trail** delay in beats (the cell replays the track that much later, for echo / clone patterns) and an opacity.
- **Cues:** switch to a scene at a beat, with a cut, crossfade, morph (cells glide from their old place to the new one), land (like morph, but new cells fly in from the nearest edge and leaving ones fly out), push left / up, wipe or flash, over a length in beats. Cues show as orange flags on the arrangement ruler.
- **Preview window:** the composited picture at the playhead, live while playing.
- **Video window:** three tabs. Track (pick the track, its instruments' videos, speed / flip / fit options and the effect chain, each effect folding open to its settings), Scenes (scene list beside the layer bar, grid and cell list) and Cues. Rendering is in the Render window.
- Video files stay where they are (projects store their paths). Decoding and encoding use `ffmpeg` / `ffprobe`: the nix shell provides them; otherwise they are taken from `PATH` (or `KARVUS_FFMPEG_DIR`).

## Supported systems

- **Linux, x86-64:** supported. Developed and tested on NixOS; other distributions work with ALSA, Rubber Band and ffmpeg installed.
- **Desktops:** X11 and Wayland. Plugin editor windows open through X11 (XWayland on Wayland).
- **Plugins:** Linux builds of VST2, VST3 and CLAP plugins.
- **Windows and macOS:** not supported yet.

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
karvus --flp-info FILE.flp                        # list the channels, patterns and playlist of an FL Studio project
karvus --flp-import FILE.flp OUT.karvus          # import an FL Studio project and save it as a Karvus project
karvus --video-test OUTDIR [VIDEO]               # video: flips, effects, scenes, every render format, project round trip
```

## Limitations

- No plugin delay compensation. Tempo is fixed per project (no tempo automation), and there is no audio recording yet.
- FL Studio import: FL's own instruments and effects and automation clips aren't converted, and audio clip offsets ignore FL's time-stretching.
- DAW undo covers clips and notes, not track, plugin, mixer, automation or video changes.
- Video is composited on the CPU; very large grids at 1440p export slowly.
- Rendering non-resample sampler keys takes a moment the first time each key is used: a key played live before that is silent (or resampled, if you chose the preview).

## License

Karvus is free software under the GNU General Public License, version 3 or (at your option) any later version. See [LICENSE](LICENSE). The FL Studio project reader in `src/daw/flp/parse.rs` is ported from [DawVert](https://github.com/DawVert/DawVert) (GPL-3.0-or-later).
