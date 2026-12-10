# Karvus

A DAW and sample editor for YTPMV work, written in Rust.

- **DAW mode:** arrange sampler / VST instrument / audio tracks, write notes in a piano roll, mix them with plugin FX chains, automate and modulate anything, and render to audio or video.
- **Video:** every note plays its sample's video in a grid cell, with flips, effects and scene changes, previewed live and rendered to MP4, WebM or MOV.
- **Sample editor:** tune samples to C5 (or any note), stretch and pitch them with many algorithms (including Rubber Band), run them through built-in effects and VST2 / VST3 / CLAP plugins, and fix drum hits.

## DAW

- **Windows:** Instrument, Piano roll, Patterns, Mixer, Automation, Video and Preview are floating windows. Show or hide them with the buttons under the transport or F6–F12 (F6 Instrument, F7 Piano roll, F8 Patterns, F9 Mixer, F10 Automation, F11 Video, F12 Preview). Move and resize them freely; opening one brings it to the front.
- **Tracks:** instrument tracks and audio tracks. Each has volume, pan, mute, solo, a meter and an FX chain of plugins; there is a master FX chain too. Drag a track's header up or down to move it (or Move up / Move down in its right-click menu).
- **Tempo map:** the "Tempo map" button shows the tempo lane under the ruler (it stays while the song has changes). Double-click it to add a tempo change, drag a point sideways to move it and up / down to set the tempo (Shift: no snap, Ctrl: fine); right-click a point for its BPM, "Glide from the previous tempo" (a smooth accelerando / ritardando) and Delete. Right-click empty space to add a time signature at that bar (7/8, 6/8, 5/4…); the bar lines, bar numbers, metronome (accent on each bar, clicks on the signature's beat unit) and bar.beat display follow it. The BPM and Bar boxes in the transport set the tempo and signature at the start. Everything plays and renders through the map: notes, audio clips, automation, plugins' tempo, video and cues.
- **Snapping:** hold **Shift** (or Alt) while dragging anything (notes, clips, clip edges and fades, the playhead and loop, tempo points, cues, automation points) to ignore the grid.
- **Arrangement:** drag clips to move them (snap to grid, or between tracks), drag their edges to resize or trim, right-click for more. Select several clips with Shift+click, Ctrl+drag a box over empty space (Shift+Ctrl+drag adds to the selection) or Ctrl+A; Esc deselects. Dragging one of them moves them all, and Ctrl+C / X / V / D and Del (also in the Edit menu) copy, cut, paste, duplicate and delete them together. Ctrl+V pastes where the pointer is (that track and beat; the clips keep their spacing in time and across tracks) or, from the menu, at the playhead; pressing it again pastes right after the last paste. Pasted pattern clips stay linked. Double-click an empty spot on an instrument track to create a MIDI clip. Ctrl+drag on the ruler sets the loop. Ctrl+wheel (or the Zoom − / + buttons) zooms, and Shift+wheel scrolls. Dragging the playhead, a loop or a clip past the edge scrolls the timeline.
- **Instrument rack:** every instrument track has one rack. "+ Add instrument" opens a single list with the Karvus Sampler first, then every VST2 / VST3 / CLAP instrument. Add as many as you like and they play together (layering). Each layer has on/off, volume, pan, transpose and a key range, so you can split the keyboard (for example, a bass below C5 and a lead above it). Click a layer to edit it on the right.
- **Plugin search:** a fuzzy search over name, vendor and type ("pad synth", "reverb", "valhalla"). It has Instruments / Effects / All tabs and format toggles. A plugin that exists in several formats is shown once, with CLAP / VST3 / VST2 badges you can click, and the best format is used by default. Favorites (the star) and recently used plugins stay on top. Up/Down + Enter picks. Plugins are described in a background child process (so a crashing plugin can't take Karvus down) and cached in `~/.cache/karvus/plugins.json`. Rescan / Full rescan buttons are in the list.
- **Piano roll:**
  - Click to add a note. Keep the button held and drag right to draw its length.
  - Drag a note's body to move it, its right edge to change the length, and its left edge to move the start.
  - Ctrl+drag a note to duplicate it, Shift+click to add to the selection, Ctrl+drag empty space to box-select, and right-click or right-drag to erase. Shift (or Alt) while dragging turns snapping off.
  - Keys: Up/Down transposes (Shift = octave), Left/Right moves, Shift+Left/Right changes the length, Ctrl+C / X / V / D copy, cut, paste and duplicate, Del deletes, Esc deselects.
  - Paste (Ctrl+V) puts the notes where the pointer is (else at the playhead), and again right after on the next Ctrl+V. Copied notes go on the system clipboard too, so they paste into another clip, another project or another Karvus window.
  - The toolbar edits the length and velocity of the selected notes, and has Quantize starts / ends, Legato, ×2 / ÷2 and the new-note length. Clicking a note makes its length the default for new notes.
  - **Tools** (toolbar menu) work on the selected notes, or all of them: Quantize (strength, swing, ends), Humanize (timing, length, velocity, repeatable by seed), Strum (time, up / down / alternate, curve), Flam, Arpeggiate (rate incl. triplets, up / down / up and down / random / as played, gate, octaves), Chop (stutters and retriggers that build up or die away), Velocity (set, scale, or a crescendo / diminuendo ramp with a curve), Length (staccato, or legato up to the next note), Reverse and Mirror pitches. A tool opens a bar above the notes: you see and hear the result while you change its settings, then Apply (one undo step) or Cancel. Each tool remembers its last settings.
  - **Key and scale:** pick the song's key and scale in the toolbar (saved with the project). Its rows are lit and the root rows tinted, also on the keyboard. "On scale" puts new and dragged notes on the scale (Shift or Alt: free) and makes Up/Down step along it. "Fit to scale" moves notes that are off the scale (selected, or all) to the nearest scale note.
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
  - Lanes also show in the arrangement, under their track (like Bitwig): the "A" button on a track's header shows or hides them, "+ Lane" under them (or right-click the track > Automate) adds one. They follow the arrangement's zoom, scroll and snap, and edit the same way. Master lanes are in the Automation window.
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
- **Group tracks:** "+ Group" (under the tracks) makes a group with the selected track in it; right-click a track > Group to make a new group, move it into one or take it out, and "Ungroup" deletes a group but keeps its tracks. The tracks in a group play through the group's effects, volume and pan, then on to the master (groups can sit inside groups). Soloing a group plays everything in it; soloing a track in a group keeps the group playing. The arrow on a group's header folds it, and its row shows where its tracks play. Dragging a track's header onto a group's tracks moves it into that group.
- **Mixer & FX:** the master strip comes first, then the tracks in group order; each strip's "to" menu picks where it plays into (the master or a group). "+ FX" on any strip (or master) adds an effect and opens its window. Click an effect in a strip to edit it in the panel on the right: open or close its window, bypass it, set dry/wet, and change every parameter with sliders. This also covers plugins with no window of their own, such as Airwindows. "Edit" on the strip toggles the window, and double-clicking the name does too. To copy effects between strips: "Copy" next to a strip's FX label copies its whole chain and "Paste" adds the copied effects to another strip (right-click Paste to replace that chain instead); right-click an effect to copy just that one, or "Copy to" a track (or the master) directly. Copies are new instances with the same settings and plugin state.
- **Plugins:** instruments get MIDI and every plugin opens its native editor. Edits made in the editor reach the audio thread. Plugins get the project tempo and song position (VST2, VST3 and CLAP), so tempo-synced delays and arpeggiators follow the song.
- **Built-in devices:** Karvus's own effects and instruments appear at the top of the plugin lists with a KARVUS badge. They work like plugins (FX chains, racks, automation, LFOs, saved with the project), with their own knob panel and meters. Mixing devices:
  - **EQ:** 8 bands (bell, low / high shelf, low / high cut at 12–48 dB/oct, notch, band pass) on a graph over the live spectrum. Click the graph to add a band, drag a dot to move it, wheel over a dot for Q, right-click a dot to turn it off.
  - **Compressor:** threshold, ratio, soft knee, attack, release, makeup (or auto), dry/wet, peak or RMS detection and a high-pass on the detector. Its detector can listen to another track (sidechain), for ducking. It shows its curve, the signal's level on it, and gain reduction.
  - **Limiter:** a 3 ms lookahead brickwall (input gain, ceiling, release); peaks never pass the ceiling.
  - **Gate:** threshold, hysteresis, attack, hold, release and range. It can open on another track's sound (sidechain).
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
  - **Vocoder:** 8–32 bands with a built-in saw carrier at a note, chords (fifth, octave, major, minor, sus4, power), noise, formant shift and sibilance pass-through. With Carrier on Sidechain, another track plays the synth it speaks through.
- **Sidechain:** the Compressor, Gate and Vocoder show a "Sidechain" picker in the mixer's effect panel. Pick a track and its output (after its effects and fader, even when the track is muted, so a muted ghost kick can pump a pad) drives the effect. The engine runs that track first, so the key is never late.
- **Presets:** built-in devices have a Preset menu with factory presets (compressor glue, drum smash, sidechain pump, rooms and halls, slapback and tape echo, wobble filter, 8-bit crush…) and your own: type a name and press Save. Video effects have a Presets menu with ready-made chains (Worn VHS, Arcade screen, Black and white film…): click one to use it instead of the track's effects, Shift+click to add it after them, or save the track's chain under a name. User presets are kept in `~/.local/share/karvus/presets/`.
- **Analysis devices** (the sound passes through untouched):
  - **Spectrum:** smoothed analyser with peak hold, three resolutions, C notes marked along the bottom, and the frequency, note, cents and level under the mouse.
  - **Oscilloscope:** triggered on rising or falling zero crossings so steady notes stand still, with time per division, zoom and freeze.
  - **Tuner:** the note (C5 = middle C), a cents needle and the frequency, with an adjustable A reference (415–466 Hz).
- **Find sounds** (top bar; also right-click a file in the browser, or "Find sounds…" in the sample editor): looks through a long video or recording (a whole film works: it's read in pieces) for sounds to sample, and sorts them into kick, snare, clap, hat, cymbal, tom, impact, noise, long note, bass, mid, high, pluck and held note.
  - Every hit is measured: how clean it is (louder than what's just before it), attack, length, brightness, noisiness, how percussive, and for pitched ones the note, how much of it has a pitch and how much the pitch wobbles. "Held notes" also finds steady notes with no clear hit (inside music, singing, hums).
  - **Categories:** each has a strictness slider (loose finds more and less certain sounds, strict only the clearest), plus Loose / Default / Strict for all at once. A sound shows in the category it fits best (or in every one it fits).
  - **Filters:** results per category, how clean, length, how voiced and how steady pitched sounds must be, their note range, and the spacing between picks. They apply at once, without a new scan.
  - **Detection** (needs "Scan again"): sensitivity, quietest level, gap between hits, where a hit ends, longest hit, pitch range, pitch tracker and its certainty, and the held-note steadiness and length. All settings are remembered.
  - Each sound has a thumbnail of its video frame, Play, Sampler (a new track with a sampler tuned to its note), Clip (on an audio track at the playhead) and Editor; drag it onto an instrument track to load its sampler, or elsewhere for an audio clip. The video comes along, cut to the sound. Export… saves the shown sounds as WAVs (with their root notes). Scans are cached, so opening the same file again is instant.
- **Settings** (top bar, or Ctrl+,; saved in `~/.config/karvus/settings.json`):
  - Appearance: themes (Karvus, Ocean, Forest, Sunset, Violet, Mono, High contrast), every colour editable with a colour picker (it shows at once; "Reset colours" goes back to the theme), and the interface size.
  - Convert to MIDI: the folder the MuScriptor models are kept in (choose another one and move the installed models there, or just use it; Open folder), download / delete the models, GPU or CPU by default, and the `karvus-muscriptor` helper to use.
  - Projects: autosave on / off and how often, and whether Follow is on at start.
  - Note naming, the computer keyboard, the audio device and the sample editor's export options.
- **Browser:** click a file to preview it. Drag it onto an audio track to make a clip, onto an instrument track or the sampler to load it as the sample. You can also drop files from your file manager.
- **Recent projects:** Project > Recent projects lists the last 20 projects you opened or saved (`.karvus` and `.flp`), newest first; missing files are greyed out and can be removed from the list.
- **Sample editor link:** double-click an audio clip (or use "Edit in sample editor" on a sampler) to open it in the sample editor, then press "Send back to DAW". The "To DAW:" buttons in the editor's toolbar send the open sample (or just the selection) on, like the buttons in Find sounds: **Sampler** makes a new sampler track, **Clip** puts it on an audio track at the playhead (with its video when it has one), **MIDI…** converts it to notes. A sampler's **Send as clip** does the same with its sample: an audio clip at the playhead, with the slot's video.
- **Projects:** `name.karvus` (JSON) plus a `name_files/` folder holding the audio and the plugin state chunks, so plugins reopen exactly as you left them. Closing the window (or Quit, New project, opening another project) asks whether to save when the project has changed since it was last saved or opened, and also mentions unsaved changes to the sample in the sample editor.
- **Undo:** Ctrl+Z / Ctrl+Shift+Z (or the Edit menu) undo and redo every change to the project: notes and clips, tracks, the mixer and effects (built-in device knobs included), instruments and samplers, automation, scenes and video settings. One drag or one typed name is one step. A plugin's own internal state (changed in its window) isn't undone.
- **Autosave:** while a project has unsaved changes, Karvus saves a copy every minute in `~/.local/share/karvus/autosave/` (audio is written once and reused). If Karvus crashes or is killed, the next start offers to recover the work: the recovered project keeps its own file, so Save writes back there. Saving or closing normally removes the copy.
- **Clip fades:** audio clips have fade-in / fade-out handles at their top corners: drag one sideways for the fade length, Ctrl+drag up / down for its curve (fast, straight or slow start), double-click it to remove the fade. The clip's right-click menu has the same under Fades. A clip that starts or ends inside its audio gets a 4 ms fade anyway, so trims don't click.
- **MIDI files:** Project > Import MIDI file (.mid)… (or drop a `.mid` on the arrangement) adds a track per MIDI track and channel, named after them and their General MIDI instrument. Into an empty project it also takes the file's tempo changes and time signatures. Drop a `.mid` on an instrument track to put all its notes in one clip there. A MIDI clip's right-click menu has "Export as MIDI file…".
- **Convert to MIDI (audio to notes):** right-click an audio clip > Convert to MIDI…, "To MIDI…" on a sampler, or "MIDI…" in the sample editor's toolbar. Two engines:
  - **Melody** (built in): one voice, for a sung line, a lead or a bass. It tracks pitch and splits notes on re-attacks, with a minimum length and a level gate.
  - **MuScriptor:** a whole mix, many instruments at once plus drums, as in [NeuralNote](https://github.com/DamRsn/NeuralNote). Every instrument it finds becomes its own track (drums too), or all the notes go into one track you pick. Choose which instruments to look for, and run it on the GPU (Vulkan) or the CPU. The models download from inside the window, the way NeuralNote does it: Small (209 MB, fastest), Medium (618 MB) or Large (2.7 GB, most accurate), with progress, Cancel, resume after a broken download, a checksum check, and Delete. They're kept in `~/.local/share/karvus/models/`. The model weights (by Kyutai and Mirelo) are CC BY-NC 4.0: free for non-commercial use. MuScriptor runs in a separate helper program (`karvus-muscriptor`, built by the nix shell from `tools/muscriptor/`), so a GPU driver problem can't take Karvus down. A 45 s song takes about 6 s on a mid-range GPU.
- **FL Studio import:** Project > Open project… (or drop an `.flp`) builds a new project from it. Supports FL Studio 12 and later; the file reader is ported from [DawVert](https://github.com/DawVert/DawVert).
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
  - Renders only write to a local file in an existing folder (a project shared with you can't send a render anywhere else), and temporary files are private.
  - Project > Mixdown -> sample editor still sends the song straight into the sample editor.
- **Also:** a metronome, and the computer keyboard plays the selected track (Z–M and Q–I rows).

## Video

Made for YTPMV: the picture follows the notes.

- **Sources:** the instrument sends the video. Load a video file (mp4, mkv, webm, mov, avi…) into a sampler, or drop one on an instrument track: its sound becomes the sample and every note it plays shows its picture. Any instrument, a plugin sampler too, can get a video by hand: "Video: Set…" on its rack card or "Set video…" in the Video window (× / Clear stops the picture and keeps the sound). With several instruments layered on a track, each sends its own video for the notes in its key range. Without a Karvus sample, the video plays from its start for each note, and "follow the pitch" takes C5 as normal speed. Editing the sample in the sample editor and sending it back keeps the video. Import a video as an audio clip and the clip shows its picture. Instruments can also show a **picture** (PNG, JPEG, WebP, BMP, TIFF, or an animated GIF) or a **solid colour** ("Colour…"); drop a picture from the file browser onto an instrument track to use it.
- **Editing a video's sound:** open a video in the sample editor (or "Edit in editor" on a sampler or clip that has one) and edit it. Cuts, crops, deletes, pastes, reverses, stretches and sample-rate changes are tracked, undo included. With **Video** ticked in the editor toolbar (File menu: "Send with the video"), sending the sample to the DAW also sends a video cut / reversed / stretched to match, made by ffmpeg in the background (the instrument shows no video for those few seconds). Untick it to send the audio only, which leaves the instrument's video as it was. Cut videos are kept in `~/.local/share/karvus/edited-video/`, and sending the same edit again reuses its cut. Effects that change the length in other ways (trim silence, pad) spread the picture evenly over the new length.
- **Per track (Video window, "Track video"):** follow the sampler's region and reverse; extra offset; speed (follow the pitch like resampling does, or normal speed); flip per note (alternate left/right, alternate up/down, cycle all four, by pitch, or by position: every other beat or bar, so notes on the same beat face the same way); what shows after a note ends (freeze on the last frame, keep playing, hide, or **smart**: freeze or keep playing through the short rests inside a phrase and go blank in the long rests between phrases, the cut found from the track's own rhythm); fit (fill, fit with bars, stretch). New tracks start with alternate left/right flips and smart (freeze) note ends; projects saved earlier keep their settings.
- **Video effects:** zoom / pan / rotate, note pulse, hit zoom (punch, punch + drift, or swell to the middle of each note), spin per note, shake, mirror, pixelate, colour (brightness, contrast, saturation, hue), tint, invert, posterize, scanlines, old TV / VHS (line wobble and tearing, colour bleed, noise, vignette, rolling picture), chroma key, opacity and note fade. Each track has its own chain, run in order. Every effect parameter can be automated: pick it under the track's "Video effects" in the automation target menu, for a lane or as a modulator route (note-triggered modulators follow the notes in the picture too). Automating a track's zoom / pan / rotate makes it fly in, out or around.
- **Scenes:** a scene is a grid layout (1×1 to 16×16, with gap and background). Drag scenes in the list to reorder them (the top one shows until the first cue). **Copy / Paste:** "Copy" copies a scene and right-clicking a layer copies that sub-scene; "Paste" puts it in as a new scene, as layers on top of the selected scene, or over the selected scene (which keeps its name and cues) or layer (which keeps its place). Copies also paste into another project: their tracks are found by name. Pick a track and drag over the grid to place it over one or more cells; a track can sit in several cells. Right-click a cell (or use the eraser) to clear it. Without scenes, every track with video gets a cell of an automatic grid.
- **Layers (sub-scenes):** "+ Layer" adds another grid on top of the scene's own, e.g. a full-frame video at the bottom, a 3×3 above it and a 4×4 above that. Each layer has its own size and gap, an area (all or part of the frame, in %), opacity, a show switch and an optional fill colour; empty cells show the layers below. Pick the layer to edit in the layer bar; drag a layer sideways (or use Down / Up) to change what draws on top; the grid shows the other layers faintly.
- **Arpeggio:** for a track played through an arpeggiator plugin, "Arpeggio" (Up, Down, Up and down, Random at 1/4 to 1/32 or triplets) makes the picture step through the held notes like the sound does, restarting the video on each step.
- **Motion blur** (Render window): blend 2 to 16 moments into each frame, over an adjustable shutter.
- **Cells:** the Cells list under the grid sets what each cell shows: *all notes*, or one **voice** (overlapping notes are numbered from the lowest, so a chord spreads over several cells; "Spread voices" makes one cell per voice of the picked track), a **trail** delay in beats (the cell replays the track that much later, for echo / clone patterns) and an opacity. **Frame** opens the cell's **lens** (zoom, move, turn and mirror the picture inside the cell) and **roam** (move, scale and turn the cell itself, crop the source, and let it drift around its place every few beats).
- **Scene lane:** under the ruler, each cue is a block until the next one. Drag a block's start to move it, click a block to edit its scene, double-click to add a cue, right-click to change its scene or transition or delete it.
- **Cues:** switch to a scene at a beat, with a cut, crossfade, morph (cells glide from their old place to the new one), land (like morph, but new cells fly in from the nearest edge and leaving ones fly out), push left / up, wipe or flash, over a length in beats.
- **Preview window:** the composited picture at the playhead, live while playing.
- **Video window:** three tabs. Track (pick the track, its instruments' videos, speed / flip / fit options and the effect chain, each effect folding open to its settings), Scenes (scene list beside the layer bar, grid and cell list) and Cues. Rendering is in the Render window.
- Video files stay where they are (projects store their paths). Decoding and encoding use `ffmpeg` / `ffprobe`: the nix shell provides them; otherwise they are taken from `KARVUS_FFMPEG_DIR` or `PATH`.

## Supported systems

- **Linux, x86-64:** supported. Developed and tested on NixOS; other distributions work too (see Run).
- **Windows 10 / 11, x86-64:** supported. Audio through WASAPI; plugin editors open in their own windows.
- **Desktops (Linux):** X11 and Wayland. Plugin editor windows open through X11 (XWayland on Wayland).
- **Plugins:** builds of VST2, VST3 and CLAP plugins for your system (`.so` / `.dll` VST2s, `.vst3` bundles or files, `.clap`).
- **macOS:** not supported yet.

## Run

Karvus builds with plain `cargo` and **Rust 1.96 or newer** (install it with [rustup](https://rustup.rs); distribution packages are often older). **[BUILDING.md](BUILDING.md)** has the steps for Debian / Ubuntu, Fedora, Arch, openSUSE, NixOS, other distributions and Windows.

**NixOS / nix:**

```sh
nix-shell --run 'cargo build --release'   # provides ALSA, X11/Wayland, GL, Rubber Band, ffmpeg
./target/release/karvus [file.wav]
```

**Other Linux distributions:** install a C compiler, `pkg-config` and the ALSA headers to build, plus ffmpeg and (optionally) Rubber Band to run. **Windows:** install Rust with rustup (it sets up the Visual Studio C++ build tools) and ffmpeg (`winget install Gyan.FFmpeg`). Then:

```sh
cargo build --release
./target/release/karvus [file.wav]
```

Rubber Band is loaded when Karvus starts and ffmpeg is run as a program, so neither is needed to build. Without the Rubber Band library, the Rubber Band choices use Karvus's own phase vocoder (stretching) and spectral shifter (pitch) instead, and say so in their panel. `KARVUS_RUBBERBAND=/path/to/library` picks a specific file. On Windows, settings and data go to `%APPDATA%\karvus` and caches to `%LOCALAPPDATA%\karvus` (the `~/.config`, `~/.local/share` and `~/.cache` folders mentioned in this README).

When you build inside `nix-shell`, the library paths are baked into the binary, so afterwards `./target/release/karvus` runs on its own. The nix shell also builds the MuScriptor helper (`tools/muscriptor/default.nix`, from pinned sources of [muscriptor.cpp](https://github.com/DamRsn/muscriptor.cpp), MIT) and bakes in its path. Elsewhere, see [BUILDING.md](BUILDING.md#audio-to-midi-helper-optional).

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
karvus --midi-info FILE.mid                      # list a MIDI file's tracks, channels, instruments, tempos
karvus --download-model small|medium|large      # download a MuScriptor model (as the Convert to MIDI window does)
karvus --transcribe FILE [melody|small|medium|large] [OUT.mid]   # audio to MIDI, printing the notes per instrument
```

## Limitations

- No plugin delay compensation, and no audio recording yet. Audio clips aren't stretched by tempo changes: they play at their own speed from where they start.
- Audio to MIDI: NeuralNote's older Basic Pitch model isn't included (NeuralNote itself moved to MuScriptor); the built-in Melody engine covers single lines. MuScriptor models are for non-commercial use.
- FL Studio import: FL's own instruments and effects and automation clips aren't converted, and audio clip offsets ignore FL's time-stretching.
- Undo doesn't cover a plugin's internal state, changed in its own window.
- Sidechain inputs are for Karvus's own devices; VST3 / CLAP sidechain buses aren't connected yet.
- Video is composited on the CPU; very large grids at 1440p export slowly.
- Rendering non-resample sampler keys takes a moment the first time each key is used: a key played live before that is silent (or resampled, if you chose the preview).

## License

Karvus is free software under the GNU General Public License, version 3 or (at your option) any later version. See [LICENSE](LICENSE). The FL Studio project reader in `src/daw/flp/parse.rs` is ported from [DawVert](https://github.com/DawVert/DawVert) (GPL-3.0-or-later).
