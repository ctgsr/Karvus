# Karvus features

Everything Karvus does. See [README.md](README.md) for supported systems, building and the command line.

## DAW

### Workspace
- Floating windows for Instrument, Piano roll, Patterns, Mixer, Automation, Video and Preview, shown and hidden with buttons or F6–F12 (F5 opens Render).
- File browser with preview on click, drag and drop onto tracks and the sampler, and drops from the system file manager.
- Settings window (Ctrl+,): themes (Karvus, Ocean, Forest, Sunset, Violet, Mono, Light, High contrast), every colour editable, theme export / import (.json), interface size, VST2 / VST3 / CLAP plugin folders, an opt-out of the installed-plugins check for projects, model folder and downloads, GPU / CPU default, MuScriptor helper path, autosave on / off and interval, Follow at start, note naming, computer keyboard, audio device, sample-editor export options.
- Recent projects: the last 20 `.karvus` and `.flp` files, with missing ones greyed out and removable.
- About window (click KARVUS in the top-left corner): version, the commit it was built from, a "Copy build info" button for bug reports, and the licence.
- Metronome, with bar accents and clicks on the time signature's beat unit.
- The computer keyboard plays the selected track (Z–M and Q–I rows).

### Tracks and arrangement
- Instrument tracks, audio tracks and group tracks.
- Per track: volume, pan, mute, solo, a meter and an FX chain. The master has an FX chain too.
- Reorder tracks by dragging their headers or with Move up / Move down.
- Group tracks are buses with their own effects, volume and pan. Groups can nest and fold. Soloing reaches into and out of groups. Drag a track onto a group to move it in; Ungroup keeps the tracks.
- Clips: move (with grid snap or between tracks), resize, trim.
- Multi-clip selection with Shift+click, Ctrl+drag box, Shift+Ctrl+drag to add, and Ctrl+A.
- Copy, cut, paste, duplicate and delete clips (Ctrl+C / X / V / D, Del). Paste goes at the pointer and keeps the spacing between clips. Pressing paste again places the next copy right after.
- Double-click an instrument track to create a MIDI clip.
- Loop region (Ctrl+drag on the ruler).
- Zoom (Ctrl+wheel, buttons), Shift+wheel scrolling, and the view scrolls when you drag past its edge. Zooming out goes as far as the whole song, and the ruler thins its bar numbers to fit.
- Shift or Alt while dragging anything turns grid snapping off.
- Audio clip fades: fade-in and fade-out handles with an adjustable curve (fast, straight, slow), and an automatic 4 ms anti-click fade on trimmed edges.

### Tempo map
- Tempo changes, either as steps or as glides (accelerando / ritardando).
- Time signature changes at any bar (7/8, 6/8, 5/4…).
- Bar lines, bar numbers, the metronome and the bar.beat display follow the map.
- Notes, audio clips, automation, plugin tempo, video and cues all play and render through the map.

### Instrument rack
- Any number of layered instruments per track: the Karvus Sampler and VST2 / VST3 / CLAP instruments.
- Per layer: on / off, volume, pan, transpose, key range (for keyboard splits) and pitch-bend range.

### Plugin hosting
- VST2, VST3 and CLAP instruments and effects, with their native editors.
- Edits made in a plugin's own editor reach the audio thread.
- Plugins receive the tempo and song position.
- Fuzzy plugin search over name, vendor and type, with Instruments / Effects / All tabs and format filters.
- A plugin available in several formats is listed once, with clickable format badges.
- Favorites and recently used plugins appear at the top.
- Plugins are scanned in a separate child process, so a crashing plugin can't take Karvus down, and the results are cached. Rescan and full rescan.
- Plugin state is saved with the project.

### Piano roll
- Draw, move, resize and duplicate notes. Box select, erase with right-click or right-drag.
- Keyboard editing: transpose (by semitone or octave), move, change length, copy / cut / paste / duplicate / delete.
- Notes paste at the pointer and paste repeatedly. Copied notes go on the system clipboard, so they paste into other clips, projects or Karvus windows.
- Toolbar: length and velocity of the selected notes, quantize starts / ends, legato, ×2 / ÷2, default note length.
- Note tools with a live preview and one undo step: Quantize (strength, swing, ends), Humanize (with a seed), Strum, Flam, Arpeggiate (triplets, five directions, gate, octaves), Chop (stutters and retriggers), Velocity (set, scale, ramps), Length (staccato / legato), Reverse, Mirror pitches. Each tool remembers its settings.
- Key and scale: lit scale rows, snap new notes to the scale, Up/Down steps along the scale, fit off-scale notes onto it.
- Slide notes, as in FL Studio: they glide overlapping notes to their key and chain. The Karvus Sampler bends its voices, CLAP / VST3 get per-note tuning, VST2 gets pitch bend.
- Ruler with bar numbers, the playhead and a clip-length marker.
- Time zoom, key-height zoom, Fit, edge scrolling, Follow playback.
- Ghost note preview under the cursor, and a velocity lane.
- Syllables: keys 0–9 give the selected notes a syllable of the sampler's sample (Alt+0–9 sets it for new notes only). Notes show their syllable's number and text; clicking a note picks up its length, velocity and syllable for the pencil.
- Quick notation (Type…): type a phrase and place it after the clip's notes, phrase after phrase.
  - Syllables, on a 1/16 grid: `1`–`9` a syllable, `*` doubles a length, `'` or `#` a 1/32 starting part-way into the syllable, `x` two of those; `_` rests a 1/16 (`_*` an 1/8), `/` a 1/32.
  - Chords, one beat each: symbols like `C Am7 F#m7b5 G7/B Dsus4 C6/9 Cadd9 C7#9`, or letters (`ceg`); `*` doubles, `_` rests. Slash chords put the bass below the root. A phrase with a mistake places nothing and lists what's wrong.

### Patterns
- MIDI clips are linked patterns, as in FL Studio. Editing one copy edits all of them.
- Make unique, clone, insert, copy, paste, delete, rename.
- Patterns window listing every pattern with a preview, its track and its number of copies. Drag a pattern onto a track to place it.

### Automation and modulators
- Automation lanes for master volume, track volume / pan, rack-slot volume / pan, any plugin parameter and any video effect parameter.
- Points with bendable curves.
- Lanes are edited in the Automation window or under each track in the arrangement.
- Bitwig-style modulators routed to any number of targets, each with its own bipolar amount, adding on top of lanes, with a live display:
  - LFO: sine, triangle, saw up / down, pulse, sample & hold, smooth random. Tempo sync (1/32 to 16 bars) or a rate in Hz, phase, skew / pulse width, bipolar or unipolar.
  - Triggers: Free, Retrigger, Single. Delay and fade-in.
  - ADSR envelope opened by notes.
  - Steps: up to 32 steps, with glide.
  - Expression: velocity, key, or a gate while a note is held.
  - Notes come from the target tracks or from any track you pick, including notes played live.
- Gains are ramped across each block, so automation has no zipper noise.

### Karvus Sampler
- Per-key pitching with any algorithm: resample / varispeed, stretch + resample (WSOLA, phase vocoder, PaulStretch, granular, Rubber Band…), PSOLA, spectral with formant control, frequency shift, Rubber Band.
- Keys are rendered in the background and cached, with an optional resampled preview while they render. Song renders wait for every key.
- Root note from pitch detection, set by hand, or read from the WAV `smpl` chunk.
- Optional flatten (autotune) of the sample before mapping.
- Waveform with start / end / loop handles. Drop a file to replace the sample.
- Syllables, for sentence mixing: split the sample into numbered parts with text (double-click the waveform to add a marker, drag it, right-click to remove, or Auto-split at word and syllable starts). Each note plays its syllable (or the whole region), optionally from part-way in; the syllable is its own loop. The video follows.
- Vibrato like a wobbling turntable: depth in cents, rate in Hz or synced to the tempo, five shapes, phase and a fade-in delay.
- Scratch: a curve of playback speed over each note (below 0 = backwards), timed by the note's length, seconds or beats, with silence, wrap or ping-pong when it runs off the part. Presets: normal, stop, reverse, baby scratch (any number of strokes over 1/16 to 1/2), tape stop, chirp and rewind. A curve that starts backwards starts from the end. The video scrubs along.
- ADSR graph, knobs, reverse, loop (forward / ping-pong), one-shot, cut-itself, mono + glide, velocity, key tracking.
- Keyboard strip showing the root and the rendered keys, which auditions the whole rack.
- Send the sample to the sample editor, send it as a clip, or convert it to MIDI.

### Mixer and effects
- Mixer strips in group order, each with routing to the master or a group.
- FX chains with bypass, dry/wet and a generic slider panel (for plugins without a window too).
- Copy and paste effects or whole chains between strips (as new instances with the same state), or Copy to a track.
- Sidechain inputs for Karvus's own Compressor, Gate and Vocoder, taken post-fader and working even from a muted track.

### Built-in devices
- Mixing: EQ (8 bands over a live spectrum), Compressor (soft knee, auto makeup, peak / RMS, detector high-pass, sidechain), Limiter (3 ms lookahead brickwall), Gate (hysteresis, hold, range, sidechain), Filter (five types, resonance, drive, LFO or envelope cutoff modulation), Utility (gain, pan, width, mono, phase, swap, DC filter).
- Space and modulation: Reverb (8-line FDN, real RT60, freeze), Delay (tempo-synced, ping-pong, tape saturation, diffusion, wow, ducking, freeze), Chorus (Classic, Ensemble, Vibrato), Flanger, Phaser (2–12 stages), Tremolo, Auto-pan.
- Glitch and voice: Beat repeat (manual or by chance on the grid), Tape stop, Bitcrusher, Distortion (6 modes, 4× oversampling), Ring mod, Frequency shifter, Pitch shifter (±24 semitones), Robotize, Vocoder (8–32 bands, built-in carrier with chords, or a sidechain carrier).
- Analysis: Spectrum (peak hold, note readout), Oscilloscope (zero-crossing trigger, freeze), Tuner (adjustable A reference).
- All of them work in FX chains and racks, can be automated and modulated, and are saved with the project.
- Tempo-synced LFOs follow the song position, so renders match playback.
- Presets: factory presets and your own user presets for the built-in devices.

### Find sounds
- Scans a long video or recording, even a whole film, for sounds to sample.
- Sorts them into kick, snare, clap, hat, cymbal, tom, impact, noise, long note, bass, mid, high, pluck and held note.
- Measures each sound: cleanliness, attack, length, brightness, noisiness, percussiveness, note, voicing, pitch steadiness.
- Strictness per category, with Loose / Default / Strict presets for all of them.
- Filters that apply without a new scan, and detection settings that need a rescan. All settings are remembered.
- Video thumbnails. Play a sound, or send it to a new sampler (tuned to its note), as a clip, or to the sample editor. Drag sounds onto tracks. Export them as WAVs with root notes. The sound's video comes along, cut to match.
- Scans are cached.

### MIDI
- Import MIDI files as a track per MIDI track and channel, with General MIDI names, tempo changes and time signatures.
- Import a MIDI file into one clip.
- Export a clip as a MIDI file.
- Convert audio to MIDI:
  - Melody engine (built in) for single lines.
  - MuScriptor for whole mixes, many instruments plus drums, one track per instrument or all in one. Runs on the GPU (Vulkan) or the CPU. Models download inside the app (Small / Medium / Large) with resume and checksum checks.

### FL Studio import
- Opens `.flp` projects from FL Studio 12 and later.
- Keeps tempo, time signature and channel names.
- Sampler channels become Karvus Samplers with the sample, root, pitch, region, reverse, loop, volume and pan.
- Playlist patterns become linked clips. Audio clips are placed on audio tracks. Layer channels are expanded.
- Samples are found by file name next to the `.flp`.
- VST / CLAP plugins are matched by name, with VST2 presets restored.
- Slide notes stay slide notes.
- Anything skipped is reported.

### Projects
- `.karvus` JSON plus a `_files/` folder with the audio and plugin states.
- Opening a project is safe with files from others: it only loads plugins that are installed (standard plugin folders, scanned folders, or ones you loaded this session; others are skipped with a warning, unless Settings allows any plugin), only reads files inside its own `_files/` folder, and never touches network paths.
- Asks before throwing away unsaved changes, including unsaved changes in the sample editor.
- Undo / redo of every project change, built-in device knobs included.
- Autosave every minute while there are unsaved changes, and crash recovery that keeps the original file path.

### Render
- Video + audio: MP4 (H.264 / H.265 + AAC), WebM (VP9 + Opus), MOV (ProRes + PCM).
- Video sizes: 480p, 720p, 1080p, 1440p, square and vertical, at 24–60 fps, with quality and audio bitrate settings.
- Audio only: WAV (16 / 24-bit, 32-bit float), FLAC, MP3, Ogg Vorbis, Opus.
- Range: the whole song plus tails, or the loop region.
- Render settings are saved with the project.
- Renders only write to local files, and temporary files are private.
- Mixdown straight into the sample editor.

### Sample editor link
- Open audio clips and sampler samples in the sample editor and send them back.
- Send the open sample or the selection to the DAW as a sampler, as a clip, or converted to MIDI.

## Video

- Every note plays its instrument's video in a grid cell, previewed live and rendered.
- Sources: video files (mp4, mkv, webm, mov, avi…), pictures (PNG, JPEG, WebP, BMP, TIFF, animated GIF) or solid colours, for any instrument (plugins too). Each rack layer sends its own video. Audio clips imported from video show their picture.
- Editing a video's sound in the sample editor (cuts, crops, reverses, stretches, sample-rate changes) produces a matching cut video in the background, with undo. Cuts are cached and reused.
- Per track: follow the sampler's region, reverse, syllables and scratch, offset, speed (follow pitch or normal), flips (alternate, cycle, by pitch, by beat or bar position), note-end behaviour (freeze, keep playing, hide, smart), fit (fill, fit, stretch).
- Video effects: zoom / pan / rotate, note pulse, hit zoom, spin per note, shake, mirror, pixelate, colour, tint, invert, posterize, scanlines, old TV / VHS, chroma key, opacity, note fade, colour grade (exposure, contrast, temperature / tint, saturation, vibrance, lift / gamma / gain), vibrato swirl (follows the sampler's vibrato, or wobbles by itself), scratch wave (ripples and smears sideways while a scratch moves, flipped when it goes backwards), outline and drop shadow (around the picture's shape, a chroma-keyed cut-out too), and echo (up to 8 fading, optionally zooming copies trailing by a delay in beats). A chain per track, with every parameter automatable and modulatable.
- Video effect presets (Worn VHS, Arcade screen, Black and white film…) and user presets.
- Scenes: grid layouts from 1×1 to 16×16 with gap and background. A track can fill several cells. With no scenes, tracks get an automatic grid.
- Layers (sub-scenes): grids stacked over areas of the frame, with opacity, show switch, fill colour and reordering.
- Cells: show all notes, one voice (chords spread over cells, Spread voices), a trail delay in beats, and opacity. A lens (zoom, move, turn, mirror the picture) and roam (move, scale, turn, crop and drift the cell).
- Copy and paste scenes and layers, also between projects (tracks matched by name).
- Arpeggio mode steps the picture through held notes like an arpeggiator.
- Cues: switch scenes at a beat with cut, crossfade, morph, land, push, wipe or flash transitions. Edited in a scene lane under the ruler.
- Motion blur (2–16 samples per frame, adjustable shutter).
- Preview window, and a Video window with Track, Scenes and Cues tabs.
- Video files stay where they are. Decoding and encoding use ffmpeg.

## Sample editor

- Tuning:
  - Pitch detection: YIN, McLeod/MPM, autocorrelation, HPS, cepstrum, zero-crossing, all with adjustable settings.
  - Summarising the pitch: median, mean, most common note, loudest frame, attack, or typed in by hand.
  - Targets: any note (FL Studio, scientific or Ableton octave naming), the nearest note of 12 scales, or any frequency.
  - Octave handling, a cents offset and an A4 reference.
  - Correction modes: static shift, flatten / autotune (strength, retune speed, vibrato kept), vocoder, or root note only.
  - Vocoder (WORLD analysis and resynthesis): four engines (hard, soft, vocal tract with a formant warp, harmonic + noise), voicing handling (strict, force voiced, dilate), strength / retune speed / vibrato, formant shift in cents, and breathiness that can favour the highs. Clicks the resynthesis leaves are found and repaired.
  - Stretch & clean up after tuning: a time stretch with any algorithm; a smart low cut under the lowest fundamental; cleanliness (keeps narrow bands around each harmonic and lets the noise between them fall away); a per-harmonic limiter drawn as a graph of the sound's first 20 harmonics (loudest and RMS level, the average spectrum behind), where each harmonic's ceiling is dragged down, with a compression amount that sets knee and release; and normalize to -0.1 dBFS.
  - Preview with A/B: the A key (or the button) switches between the original and the preview.
  - Shortcuts in the Tune tab: Ctrl+Up / Down moves the target a semitone, Ctrl+Shift+Up / Down an octave; Ctrl+E exports (save as), Ctrl+Shift+E quick-exports, Ctrl+M renders the multisample.
  - A reference tone and a pitch contour over the waveform.
  - Saved WAVs carry a `smpl` chunk with the root note and loop points.
  - Loop finder: the period comes from autocorrelation; a template from the middle of the sound is matched in quarter-period steps, the end nudged within a period, and the jump crossfaded (equal power, gain-matched) so it is seamless.
  - Quick export next to the source as `NAME_NOTE_tuned.wav` (never overwrites).
  - Multisample: renders the tuned sample at every note of a range (any step, by default the source note ±2 octaves, in parallel), with a start trim, optionally finding a loop in each note and running the built-in effects chain on each, as WAVs with root notes plus an SFZ map. Runs in the background with progress and cancel.
- Time stretch: resample / tape, OLA, WSOLA, phase vocoder, phase-locked PV, PV with transients, PaulStretch, granular, TD-PSOLA (pitched sounds, exact timbre), and Rubber Band (R3 / R2 with every option). Stretch by a factor, to a length, or to beats at a BPM.
- Pitch shift: resample (nearest / linear / cubic / sinc), stretch + resample, PSOLA, spectral with formant preservation and shift, harmonic shift (moves each harmonic peak with its phase, optional formants), a zero-padded phase vocoder (fine frequency resolution for low notes), frequency shift, Rubber Band. All but stretch + resample can follow an autotune curve.
- Effects chain: 47 built-in effects mixed freely with VST2 / VST3 / CLAP plugins, each with dry/wet, bypass and tail length. Native editors or generic sliders.
  - Shaping: Stack (pitched copies by resampling, linear or ×1.5 spacing, mirrored below, linear / exponential taper), oversampled Saturation (soft, hard, tube; 2× / 4× / 8×), Noise blur (white / pink / brown noise shaped by the sound's envelope, with a tail, width and tone), and a Resonance suppressor (dynamic spectral notches with depth, sharpness, selectivity, attack / release, and a "listen to what's removed" switch with its own gain).
  - The Compressor has mix and lookahead; the Frequency shifter shifts in Hz (inharmonic) or in cents (resampled).
  - Harmonics (for pitched sounds, following the detected pitch): Harmonic cleanup (cleanliness and smart low cut, as in the Tune tab), Harmonic limiter (a ceiling per harmonic for the first 20, with a compression amount), and Breathiness (WORLD aperiodicity raised up to 5×, optionally only in the highs).
- Drums: one-click fixes (trim, punch, tighten, kick drop, crunch…), hit detection, and exporting each hit to its own WAV.
  - Kit: up to 16 pads. A pad mixes layers (from the editor or files), each with gain, start offset, tape-style pitch, mute and solo; pads have volume, mute and solo too.
  - Each layer has a trim (drag the handles, detect silence, snap to zero crossings) and a chain of nodes; each pad has a chain after the mix. Nodes: a volume envelope and a pitch envelope (points with curve tension drawn over the waveform, pre-gain / pre-shift, fade to silence, snap to semitones), a 12-band EQ (peak, shelves, low / high pass) drawn as a response curve, Blur with its own noise EQ or a loaded impulse response, a Resonance suppressor with a sensitivity curve and a heatmap of what it cuts, a Compressor showing its gain reduction, a Frequency shifter showing the input's pitch, Stack listing its voices (interval and level), and any other built-in effect. Nodes can be bypassed, reordered and listened to at any point of the chain; Freeze renders a layer's trim and chain into it.
  - Open a layer in the editor, shape it with the effects, and store it back; merge a pad's layers to shape the whole hit. Undo / redo for every kit change.
  - Compare a pad with its dry layers and with a reference hit (A switches pad / dry, Shift+R plays the reference).
  - Analysis: the pad's spectrum (whole hit or the first 100 ms) against the dry layers and the reference, the crest factor, and the layers' phase agreement.
  - A 16-step loop at a tempo (20–300 BPM) plays the pads together and follows every change (K starts and stops it); hits are cut at the bar end. Rhythm presets fill the first three pads: basic beat, four on the floor, half time, clear.
  - Export one pad, quick export next to the source (`NAME_shaped.wav`: 24-bit, -1 dBFS, tail trimmed, mono), or the whole kit as one-shot WAVs (16 / 24-bit or 32-bit float; normalize as is / 0 / -1 / -3 dBFS; trim the silent tail; mono or stereo; a file suffix; numbered new files or replace) with an SFZ map on consecutive keys from a root. Kits save as `.karvuskit` files with their audio.
- Editing: undo / redo, cut / copy / paste, crop, silence, loop points, sample-rate conversion.
- Audition keyboard (mouse or computer keys) relative to the root note.
- Find sounds in the open file, and send to the DAW.

## Command line

- Pitch info and tuning: `--info`, `--tune`.
- Plugins: `--list-plugins`, `--scan-plugins`, `--plugin-test`, `--plugin-gui`, `--synth-test`.
- DAW checks: `--daw-test`, `--rack-test`, `--make-demo`, `--play-test`.
- FL Studio: `--flp-info`, `--flp-import`.
- MIDI: `--midi-info`, `--download-model`, `--transcribe`.
- Video: `--video-test`.

## Platforms

- Linux x86-64 (X11 and Wayland) and Windows 10 / 11 x86-64 (WASAPI).
- Builds with plain cargo. Rubber Band is optional, with built-in fallbacks.
- Program icon: on Windows built into `karvus.exe`; on Linux `karvus --install-desktop` adds the app-menu entry and icon.
