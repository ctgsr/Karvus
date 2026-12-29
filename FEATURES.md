# Karvus features

Everything Karvus does. See [README.md](README.md) for supported systems, building and the command line.

## DAW

### Tutorials
- A tour when Karvus opens for the first time: make a tiny song from a sound, a few notes and a picture, and render it. Skip it with one click.
- A short tutorial the first time you use each part: piano roll, instrument, devices, mixer, automation, patterns, Session, Video panel, render, Video page, sample editor, Find sounds, chorus builder, Convert to MIDI and Separate stems. A card next to the panel or button explains one thing at a time; where there is something to try, it moves on once you've done it (Next always works too).
- They stay out of the way: everything can be used while a card is open, one shows at a time, and none opens while something plays or records.
- Settings > Tutorials has all of them to start again, a switch to turn them off, and "Show all again".

### Workspace
- A dock along the bottom of the arrangement with panels as tabs (Devices, Piano roll, Instrument, Mixer, Automation, Video by default): click a tab to show it or fold the dock, Maximise to let it fill the arrangement's place (Ctrl+Shift+D), Shift+Tab to switch between Devices and the piano roll.
- Any panel can be a floating window instead (Patterns is by default; the video Preview and Render always float, and the Preview keeps the size you give it): drag a tab up out of the dock, or Pop out; drop a window's title bar on the dock's tabs to dock it again, or right-click a panel's button. The layout is remembered. Panels are shown and hidden with their buttons or F4, F6–F12 (F5 opens Render).
- Devices panel: the selected track's instruments then its inserts, left to right, each as a card with its own controls (on / bypass, dry / wet, remove; drag a card's title to reorder); with no track selected, the master chain.
- Hint bar: hovering any control explains it in the status bar at the bottom as well as in its tooltip.
- Keyboard shortcuts (Settings > Shortcuts): every command lists its keys; click a key to record a new one, × removes it, + adds another, Reset puts the default back. Keys used twice in the same place are shown in a warning colour. Reset all, and Save… / Load… to keep a set of shortcuts in a file or take it to another computer.
- Knobs and faders don't react to the mouse wheel, so scrolling a panel never changes a value by accident.
- Floating windows can be dragged partly off the screen, past the bottom and the sides, like a tiling compositor's windows; part of the title bar always stays on screen.
- Inspector on the left (Ctrl+I): the selected track's name, colour, output, mute / solo / polarity / record arm, fader with meter and pan, inserts, sends and a comment; under it the selected clip with its number key, gain, its own effects and video effects.
- Browser on the right (Ctrl+B) with three tabs:
  - Files: preview on click, drag and drop onto tracks and the sampler, drops from the system file manager. Back / forward / up / home, a clickable path, Places (saved folders and the project's folder), a type filter (audio, video, pictures, projects), file sizes, and it reopens in the folder used last. Right-click a file to preview it, put it on a track as a clip at the playhead (the selected track, any audio track or a new one), load it into a sampler (the selected track's, any sampler's main sample or sub-samplers, a new sub-sampler, or a new sampler track), open it in the sample editor, add it to the bin, find sounds in it, rename it, show it in the file manager or copy its path; a project to open it or add its tracks to this one; a folder to add it to Places; the empty space below for a new folder, refresh, sort by name / newest / largest, hidden files and the folder's own options.
  - Project bin: media and samples gathered for the project (Import…, Gather the project's own files, or drag from Files), in folders, with preview, rename, and drag onto tracks and samplers. Saved with the project.
  - Preview panel under Files and Project bin: the clicked sound's waveform, length, bars at the song's tempo, sample rate and channels. Click or drag in the waveform to play from there, Play / Stop next to it, and a speaker button for whether a click on a file plays it at once or only shows it. Clicking the playing file again stops it, as does leaving the browser. Long files load in the background.
  - Plugins: search, then click to make an instrument track or add an effect to the selected track.
- Transport with digital displays (bar.beat.tick, time, tempo you click to type or drag up / down, time signature), Play, Stop and Record.
- Status bar: audio backend and device, buffer size and its latency, sample rate, plugin delay compensation and DSP load.
- Markers: Ctrl+M adds one at the playhead; click a marker on the ruler to jump there, drag it to move it, right-click to rename or remove.
- Recording: arm an audio track (R in the inspector) and press Rec (Ctrl+R): the audio input becomes a clip where recording started. Arm instrument tracks to record MIDI inputs: the notes (with the sustain pedal applied) become a clip on each armed track, from the bar where recording started to the bar line after the last note, through tempo and signature changes. One undo step per take.
- Themes (Settings > Customise…, Ctrl+Shift+T): 43 built-in ones (dark, pure black, light, retro, neon, pastel, and easy to see: high contrast, colour-blind-friendly, large print) in a gallery with pictures and a search. Every colour can be set by itself (about 100: buttons, arrangement, piano roll, keys, meters, faders, knobs, waveforms, graphs, video, plus the 12 track colours); the ones you don't set follow 11 main colours. Fonts (also your own .ttf / .otf), text sizes, spacing, corners, line width, outlines, shadows, grid strength, and the shape of knobs, faders, meters, notes and clips. A picture behind the arrangement and piano roll, with dim and blur. Save, rename, duplicate and delete your own themes, undo, a random theme ("Surprise me"), a warning when text is hard to read, and export / import as one file with its font and picture. Themes don't change projects or rendered videos, and plugins' own windows keep their look.
- Settings window (Ctrl+,), in tabs: General, Appearance, Audio, MIDI, Plugins, Video, Models, Sample editor, Shortcuts, Nostr, Sharing and Tutorials. In it: theme (see Themes below), interface size, how the window opens (maximized by default, fullscreen or a window; Shift+F11 switches fullscreen at any time), VST2 / VST3 / CLAP plugin folders, an opt-out of the installed-plugins check for projects, model folder and downloads, GPU / CPU default, MuScriptor helper path, autosave on / off and interval, Follow at start, note naming, computer keyboard, audio devices (backend: ALSA, JACK or WASAPI; output and input device; sample rate; buffer size; applied without restarting, a new sample rate at the next start), sample-editor export options.
- Recent projects: the last 20 projects (`.karvus`, `.flp`, `.als`, `.dawproject`), with missing ones greyed out and removable.
- About window (click KARVUS in the top-left corner): version, the commit it was built from, a "Copy build info" button for bug reports, and the licence.
- Metronome, with bar accents and clicks on the time signature's beat unit.
- The computer keyboard plays the selected track (Z–M and Q–I rows); a number key with a clip on it places that clip instead.

### Tracks and arrangement
- Instrument tracks, audio tracks and group tracks.
- Per track: volume, pan, mute, solo, a meter and an FX chain. The master has an FX chain too.
- Reorder tracks by dragging their headers or with Move up / Move down.
- Group tracks are buses with their own effects, volume and pan. Groups can nest and fold. Soloing reaches into and out of groups. Drag a track onto a group to move it in; Ungroup keeps the tracks.
- Clips: move (with grid snap or between tracks), resize, trim. Trimming a MIDI clip's left edge hides the notes before the new start without moving them (they come back when you drag the edge out again, and linked copies keep theirs); the piano roll shades the trimmed part.
- Arrange (clip right-click menu, on the selection): Legato (each clip reaches the next one on its track: no limit, at most a beat or at most a bar), Select interval (every 2nd, 3rd or 4th selected clip, from the first or second), Spacing (move the selected clips apart or together, a beat or a grid step at a time).
- Multi-clip selection with Shift+click, Ctrl+drag box, Shift+Ctrl+drag to add, and Ctrl+A.
- Copy, cut, paste, duplicate and delete clips (Ctrl+C / X / V / D, Del). Paste goes at the pointer and keeps the spacing between clips. Pressing paste again places the next copy right after. After a paste or duplicate the playhead moves to the end of the new clips.
- Vibrato and scratch on audio clips, as in the sampler: a turntable wobble and a scratch curve over the clip (in the inspector). The clip keeps its length, its waveform shows what plays, and its video moves along. A split clip carries on where it was.
- Number keys, for sparta-style choruses: give a clip a key with Alt+1–9 (or the clip menu / inspector), then press 1–9 to drop a copy at the playhead; the playhead jumps to its end, so pressing 1 1 2 1 lays the clips out one after another. Clips show their key in a badge.
- Chorus builder (Edit menu, or a clip's Number key menu): type a whole sparta chorus as a pattern (`11_11_111_1_1_11222_2_222_222_2_`) and it's laid out at the playhead from the clips on number keys, each copy trimmed to its step, as one undo step.
  - Two notations, on their own or mixed, and a button that converts between them: `--` 4th, `-` 8th, `+` 32nd, `++` 64th, `_` rest; or `1*` 8th, `1'` / `1#` 32nd, `/` 32nd rest. `1x` fills the note with 32nds, `1x6` plays six.
  - Marks on a step, in any order: `~` vibrato, `(50%)` volume and opacity, `<` backwards (picture too), `^3` / `^-5` / `^(12)` pitch at the same length, `!` picture flipped. `[11_1]x4` repeats a group; `&` starts another part that plays together with the first (a backing, for example). Line breaks, spaces and `|` are ignored.
  - The pattern shows as coloured blocks: click one to change its clip, length and marks, drag its right edge for the length. Mistakes are marked in the text.
  - Listen loops the pattern with your clips without changing the project, and follows your edits. Variation changes a few steps and keeps the length; Reverse; Undo. "Replace the old chorus" takes out earlier copies where the new one goes.
  - Normal, triplet or swung rhythm, built-in and saved presets, and a Random tab that writes chorus-style patterns (runs, X+_+ bursts, 1+4+4+4+ stutters).
- Flip video effect: turns the picture left to right, upside down or both.
- Clip effects: an audio clip can have its own effect chain (its tail rings past the clip's end) and its own video effects, on top of the track's; MIDI clips can have video effects too.
- Double-click an instrument track to create a MIDI clip.
- Loop region (Ctrl+drag on the ruler).
- Zoom (Ctrl+wheel, buttons), Shift+wheel scrolling, and the view scrolls when you drag past its edge. Zooming out goes as far as the whole song, and the ruler thins its bar numbers to fit.
- Shift or Alt while dragging anything turns grid snapping off.
- Freeze a track (right-click its header): its sound after the inserts is rendered in the background and played in place of its instruments, clips and effects, to save CPU. The fader, pan, sends and their automation stay live, and the video still follows the notes. A frozen track's notes, instruments and inserts are locked until you Unfreeze it; if what it was rendered from changes (a linked pattern edited elsewhere, the tempo), it shows "out of date" with Refreeze. Frozen audio is saved with the project.
- Bounce to audio track (right-click a track header): renders the track after its inserts (the new track takes over its fader, pan, sends and group), after its fader, or through the mix, onto a new audio track right under it, with the silence at both ends trimmed. The original can become **video only** (V in the inspector and mixer): no sound, but its video keeps playing from its notes. One undo step.
- Split at playhead (Ctrl+E, the Edit menu or the clip menu): the selected clips, or the clip under the playhead on the selected track, are cut in two. Notes go to the part they start in (cut at the split) and both halves become their own patterns; audio plays on from the same place.
- Strip silence (audio clip menu): cuts a clip into one clip per sound and leaves out the silence between, with a threshold, the shortest gap, the shortest sound and faded padding, showing how many sounds it finds before you apply it.
- Track templates (Track menu): save the selected track's instruments, effects and settings (a group takes its tracks along) under a name, and add it to any project later.
- Audio clip fades: fade-in and fade-out handles with an adjustable curve (fast, straight, slow), and an automatic 4 ms anti-click fade on trimmed edges.

### Session (clip launcher)
- The Session panel (F3, or its button) is a dock tab or a floating window, so it can be open under or beside the arrangement: Pop out in the dock floats it, and Dock in its toolbar (or dropping its title bar on the dock's tabs) docks it again. It has a column of clip slots per track and a row per scene (8 to start, + Scene adds more).
- Filling it:
  - Drag clips from the arrangement onto a slot (a selection goes down its tracks; the arrangement keeps them), or right-click them: Send to Session (a new scene).
  - Drag a pattern from Patterns, a MIDI file, or an audio file from the browser or project bin onto a slot.
  - Double-click an empty slot on an instrument track for a new MIDI clip (opens the piano roll).
  - From arrangement: a scene per marker, or every 1, 2, 4 or 8 bars, with each track's notes of that stretch as one clip (a clip that fits exactly stays linked to its pattern) and the audio clip playing at its start.
  - Drag a slot to another slot to move it (Ctrl: copy), or onto the arrangement for a copy there.
- Playing: click a clip (or its play triangle) to launch it; it starts on the next launch point (1/16 to 4 bars, or at once; per clip or for the whole session) and loops. From the first launch, every track's arrangement is silent and only session clips play, until Back to arrangement (highlighted while the Session is in charge) or Stop. A queued clip blinks; Alt+click takes a launch back before it starts. An empty slot, or the button under a column, stops that track; Stop clips stops them all.
- Launch modes per clip: Trigger, Gate (plays while held), Toggle (click again to stop) and Repeat (restarts on every launch point while held). Legato takes over at the same point in the loop as the clip it replaces.
- Follow actions: after one pass (or any number of beats) a clip goes on to the next, previous, first, last, any, any other clip of the track, plays again, stops, or jumps to a scene; two actions with a chance between them, a Hold switch per clip, and Follow actions on / off for the whole session.
- Scenes launch every track's clip in their row (empty slots stop their track) and can go on to the next scene by themselves after a number of beats. Rename, insert, duplicate or delete them from their right-click menu; copy a clip or a scene to the arrangement at the playhead.
- Write to arrangement: records what you launch, at the times it plays, as clips in the arrangement (one undo step).
- Slots, scenes and their settings are saved with the project and undoable. Renders, freeze and bounce use the arrangement (write a performance to it first); the video follows the arrangement too.

### Tempo map
- Tempo changes, either as steps or as glides (accelerando / ritardando).
- Time signature changes at any bar (7/8, 6/8, 5/4…).
- Bar lines, bar numbers, the metronome and the bar.beat display follow the map.
- Notes, audio clips, automation, plugin tempo, video and cues all play and render through the map.

### Instrument rack
- Any number of layered instruments per track: the Karvus Sampler and VST2 / VST3 / CLAP instruments.
- Per layer: on / off, volume, pan, transpose, key range (for keyboard splits) and pitch-bend range.

### Plugin hosting
- VST2, VST3, CLAP and LV2 instruments and effects, with their native editors (LV2: X11 editors on Linux, Windows ones on Windows).
- LADSPA effects (Linux), with Karvus's own knobs.
- JSFX, the scripts REAPER uses: compiled to machine code, with their sliders, `@gfx` drawing, mouse and keyboard, files and a sidechain on channels 3 / 4. Found in REAPER's `Effects` folder, `~/.local/share/karvus/jsfx` and `JSFX_PATH`. MIDI a script sends out is not passed on.
- LV2 presets aren't listed, and LV2 plugins that need a fixed block length or only process MIDI are refused with the reason.
- Edits made in a plugin's own editor reach the audio thread.
- Plugins receive the tempo and song position.
- Fuzzy plugin search over name, vendor and type, with Instruments / Effects / All tabs. The Formats menu shows or hides each format and Karvus's own devices, and remembers the choice.
- A plugin available in several formats is listed once, with clickable format badges.
- Favorites and recently used plugins appear at the top.
- Plugins are scanned in a separate child process, so a crashing plugin can't take Karvus down, and the results are cached. Rescan and full rescan.
- A plugin that crashes Karvus while loading or opening its editor is put aside at the next start and listed under "Not loadable" in the plugin browser with Retry, instead of crashing again.
- Plugin state is saved with the project.

### Piano roll
- Draw, move, resize and duplicate notes. Box select, erase with right-click or right-drag.
- Keyboard editing: transpose (by semitone or octave), move, change length, copy / cut / paste / duplicate / delete.
- Notes paste at the pointer and paste repeatedly. Copied notes go on the system clipboard, so they paste into other clips, projects or Karvus windows.
- Toolbar: length and velocity of the selected notes, quantize starts / ends, legato, ×2 / ÷2, default note length.
- Note tools with a live preview and one undo step: Quantize (strength, swing, ends), Humanize (with a seed), Strum, Flam, Arpeggiate (triplets, five directions, gate, octaves), Chop (stutters and retriggers), Velocity (set, scale, ramps), Length (staccato / legato, legato at most half a beat, a beat, two beats or a bar), Reverse, Mirror pitches. Each tool remembers its settings.
- Transform tools (same menu): Time signature rewrites bars from one signature to another (2/4 to 12/8, eighths included: 4/4 to 3/4, 3/4 to 4/4, 4/4 to 7/8…) by dropping or repeating a beat of every bar (pick which one, or the last) or by squeezing / stretching whole bars, and can set the song's signature too; Swing / straighten moves every other 1/8, 1/16 or 1/32 from one swing amount to another (50% straight, 66% triplet shuffle, 75% dotted; from 66 to 50 straightens a swung part); Half / double time scales time (200% half time, 50% double time); Change scale moves notes to the same degree of another key and scale (C major to C minor, to A minor, or any of the named scales). Time signature and half / double time resize the clip.
- Transform notes on several clips: right-click a MIDI clip in the arrangement > Transform notes opens the tool on it, previewed in the piano roll; with more MIDI clips selected, Apply transforms them all (linked copies stay linked), and Time signature and half / double time move them to keep their places in the bars.
- Pitch lines (Pitch, Alt+P): draw how a note's pitch moves right on the note. Draw freehand, click for points, drag points and bend the lines between them; points land on keys (of the scale) and the grid unless Shift or Alt is held. Ready-made moves: Scoop, Fall, Glide to next, Flatten, Simplify. Vibrato for each note: depth, rate in Hz or following the tempo, start and fade. Curves follow a note when it is moved, stretched, cut, copied or changed by a tool. The Sampler, Karvus's instruments, CLAP plugins and VST3 plugins with note expression bend every note by itself; the others (VST2, LV2, most VST3 synths) have one pitch bend for all notes, which the piano roll says, unless they know MPE.
- More line tools: Points (select several, drag, stretch in a box, bend the handles), Brush, Cut across notes, and Perform, which records a line, or a pressure, slide or pan curve in the lane below, while the song plays. Copy a line to other notes, smooth it, or pull the vibrato up from its handle.
- Tools for whole phrases: Join, Repeat, Unison, Transform pitches, Timing, Ramp, Polish a take, Bake vibrato, Steps (a line as plain notes), Voicing, Glide to the next chord, Just intonation.
- Chords: put one with a click or build it on the selected notes (inversions, bass, open, strummed or as an arpeggio), chords that fit next in the key, chords and patterns of your own, a strip with chord names, and the key that a pattern fits best.
- View: only the scale's rows, rows numbered by scale step, notes coloured by their place in the key, interval over the bass or expression, the spectrum of a track or a picture behind the notes to draw over, and a player view.
- Beyond equal steps (Tuning menu): another reference than A = 440 Hz, Scala files (.scl with .kbm), just intonation while it plays, and MTS-ESP for synths that take their tuning from it.
- Lanes for release velocity and any MIDI controller, and articulations (key switches or controllers) for orchestral instruments.
- Voice: sing or hum into the audio input and play the instrument, with bends and loudness; recorded like a keyboard, and pulled to the key as far as you like.
- Formula: notes from a formula (`5 * sin(x)`) or a small script, shown as you type, with sliders and starting points. Scripts can only make notes.
- Triggers: keys that play stretches of a pattern, held or once through. Saves: eight versions of a pattern (A to H); each copy in the arrangement can play another one, and a lane can choose between them.
- Plugins that make notes (arpeggiators, sequencers) can play the instruments below them in the rack.
- Expression: the lane under the notes shows velocity, or a curve in each note for pressure, slide or pan (click its name). Draw over the notes, drag points, right-click removes one; clear, simplify, or copy a curve to another lane. In the Sampler and Wave ROM pressure is loudness, slide opens and closes the filter and pan moves the note; Modal follows pressure and pan; CLAP plugins and VST3 plugins with note expression get that; the others get pressure, CC 74 and pan.
- MPE for plugin instruments (a switch in the rack): every note goes out on a channel of its own, so each has its own pitch line and expression.
- Copies of a synth (in the rack, 2 to 16): for synths that bend all their notes together and know no MPE. Each note goes to a copy of its own, so each has its own pitch, pressure and slide. The copies follow the synth you see, its automation and its window.
- LFO (Tools): waves written into the notes' pitch, pressure, slide or pan (sine, triangle, saws, square, random, pluck), with speed and depth that can change over each note.
- Tunings (Tuning menu): any number of equal steps in an octave from 5 to 96 (EDO), with 12, 17, 19, 22, 24, 31, 41, 53 and 72 at hand; pointing at one tells how close its fifth, third and seventh are to pure ones. Every row is a step, C stays C, and rows have names (in 31 EDO sharps, flats and half steps like D+). Notes keep their pitch when the tuning changes; Fit notes to tuning moves them to the nearest row. MIDI and computer keyboards play the nearest steps, or one step per key, and are recorded that way.
- Over 640 scales by name, with a search over names, other names and groups: modes, jazz, blues, symmetric, pentatonic and world scales, ragas and the 72 melakartas, Arabic maqamat, Persian dastgahs, Turkish makams, Byzantine and ancient Greek scales, gamelan tunings, and scales made for one tuning (Porcupine, Pajara, Orwell, Miracle, Magic, Mavila, Blackwood, the oneirotonic modes of 13 EDO…) in more than fifty tunings. Those of 12 are spelled right in every other tuning; one of another tuning brings that along. Own scales are typed as step sizes (5 5 3 5 5 5 3), and Previous / Next turn a scale into its other modes. Steps are what theory writes down: players of maqam, makam and gamelan differ by place and school.
- Trace pitch (right-click an audio clip): writes a voice as notes with its slides and vibrato as pitch lines, on the scale if you like; the traced line stays visible behind the notes.
- Key and scale: lit scale rows, snap new notes to the scale, Up/Down steps along the scale, fit off-scale notes onto it.
- Slide notes, as in FL Studio: they glide overlapping notes to their key and chain. The Karvus Sampler bends its voices, plugins get per-note tuning, or pitch bend where they have none.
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
- Automation lanes for master volume, track volume / pan, rack-slot volume / pan, any plugin parameter (clip effects too), any video effect parameter, and the Karvus Sampler's volume, pan, pitch, filter cutoff and resonance, attack, decay, sustain, release, sample start, vibrato depth and rate, glide, pitch and filter envelope amounts, unison detune, drive, FM amount, ring modulation, note distortion and the live voices' formant.
- Right-click any knob to type its value (`50%`, `-6 dB`, `1.2 s`, `2.5k`, `L30`).
- Right-click a sampler knob: also Automation lane, or modulate it with a new LFO, envelope or step sequence.
- Automation clips: a stretch of automation as a clip on its lane ("+ Clip", or a lane's right-click menu), named, looped, trimmed, muted, copied and moved like other clips. Clips of the same pattern are linked: editing one changes all, Make unique separates one. Turn points into a clip and back. Between clips the lane's own points count.
- Session clips can carry automation patterns that play along when they are launched and are written into the arrangement with them (video effects follow the arrangement's automation only).
- Faders and balance knobs show what their lane does. Moving one by hand (or with a MIDI controller) turns its lane off, so what you set is what you hear; **A** in the mixer strip (Auto in the inspector) turns it on again.
- Points with bendable curves, or keyframe easing per segment (right-click a segment: linear, ease in / out / in-out, overshoot, bounce, elastic, steps). Video effect lanes are keyframes: Zoom / pan / rotate for position, scale and rotation, Opacity, Mask and every other effect parameter.
- Lanes are edited in the Automation window or under each track in the arrangement. In the window the wheel scrolls the lanes, Shift+wheel or sideways scrolling moves through time, Ctrl+wheel zooms, and a time bar along the bottom (drag or click) shows where you are in the song and follows the playhead.
- Bitwig-style modulators routed to any number of targets, each with its own bipolar amount, adding on top of lanes, with a live display:
  - LFO: sine, triangle, saw up / down, pulse, sample & hold, smooth random. Tempo sync (1/32 to 16 bars) or a rate in Hz, phase, skew / pulse width, bipolar or unipolar.
  - Triggers: Free, Retrigger, Single. Delay and fade-in.
  - ADSR envelope opened by notes.
  - Steps: up to 32 steps, with glide.
  - Expression: velocity, key, or a gate while a note is held.
  - Notes come from the target tracks or from any track you pick, including notes played live.
- Gains are ramped across each block, so automation has no zipper noise.

### Karvus Sampler
- Per-key pitching with any algorithm: resample / varispeed, stretch + resample (with any stretch engine), PSOLA, spectral with formant control, frequency shift, Rubber Band, and engines made for voices: Keep consonants (words stay clear), WORLD vocoder (with breath control), Harmonics + breath, Source + filter.
- Live voice engines (grains, or source + filter): nothing is rendered, every key plays at once. The sample is taken apart once; slides, glide, vibrato and the pitch envelope then change only the pitch, so the words (and the video) keep their speed. They stretch and shift the formants while they play, too.
- Note warp: frequency modulation, ring modulation and distortion (warm, clip, fold, crush) on each note by itself, before a chord comes together, so distorted chords stay clear. The modulators follow each note's pitch, also through slides; the FM can fall away over the note.
- Stretch without changing the pitch: by an amount, to a number of beats (follows the tempo), or to fit each note, so the sample ends where the note does. Any stretch engine, also for resampled keys. The video slows down or speeds up with it.
- Glide with every pitch engine: always, from notes that still sound, or only between overlapping notes; smooth, even over a set time, or at a set speed. Legato carries on through the sample (and its video) at the new pitch.
- Volume envelope with hold; a pitch envelope (drops, scoops, rises) and a filter envelope.
- Unison: up to 8 copies of each note, detuned and spread. Drive. A little random pitch, start, volume and pan for each note, the same in every render.
- Presets: ready-made sounds and your own. The sample, its root and region stay.
- Keys are rendered in the background, many at once on all but two of the processor's cores, and cached, with an optional resampled preview while they render. A key you play goes first, the two octaves around the root of the selected track's sampler are made ahead of time, and going back to earlier settings (undo, trying engines) brings their renders back at once. Song renders wait for every key.
- Root note from pitch detection, read from the WAV `smpl` chunk, or set by hand: right-click a key on the keyboard, step, drag, or type it (`C#5`, `A4 -20`, `440 Hz`).
- Optional flatten (autotune) of the sample before mapping, with the pitch shifter or one of the WORLD vocoder engines (hard, soft, vocal tract, harmonic + noise) with formant shift and breathiness.
- Clean-up before mapping, as in the sample editor: smart low cut, cleanliness, harmonic limiter and normalize.
- Filter on every voice: low-pass, high-pass, band-pass or notch, 12 or 24 dB per octave, with cutoff and resonance (automatable without re-rendering), following the keys and the velocity.
- Sub-samplers: up to 15 more samples (each with its own settings and video) in one sampler. Pick one for notes in the piano roll with Shift+0–9 or the toolbar's Sample menu; notes show it in colour.
- Waveform with start / end / loop / fade handles that snap to zero crossings, and playheads. Ctrl+wheel zooms at the pointer down to single samples, the wheel or a drag moves along, buttons show the region or the loop, and a small overview shows where you are. Drop a file to replace the sample.
- Syllables, for sentence mixing: split the sample into numbered parts with text (double-click the waveform to add a marker, drag it, right-click to remove, or Auto-split at word and syllable starts). Each note plays its syllable (or the whole region), optionally from part-way in; the syllable is its own loop. The video follows.
- Vibrato like a wobbling turntable: depth in cents, rate in Hz or synced to the tempo, five shapes, phase and a fade-in delay.
- Scratch: a curve of playback speed over each note (below 0 = backwards), timed by the note's length, seconds or beats, with silence, wrap or ping-pong when it runs off the part. Presets: normal, stop, reverse, baby scratch (any number of strokes over 1/16 to 1/2), tape stop, chirp and rewind. A curve that starts backwards starts from the end. The video scrubs along.
- Envelope graphs to drag (volume, pitch, filter; the volume envelope's is beside its knobs, or on the Envelopes tab in low panels), knobs, reverse, loop (forward / ping-pong, both with a crossfade, Find a loop, and leaving the loop when the note is let go), one-shot, cut-itself, mono, velocity, key tracking, and which channels to use (left, right, mono, swapped, sides).
- The panel fits itself to its room. Wide: flatten, root, the pitch engine and all its options in one column, stretch with all its options in the next, and the waveform, loop, filter, volume envelope, notes and glide beside them; tabs only hold finer things (a dot marks the ones in use). Narrow or low: the same common controls in compact rows that stay in view, with the waveform and the finer settings on tabs above them. Maximised: everything at once, no tabs.
- Keyboard strip showing the root and the rendered keys, which auditions the whole rack.
- Send the sample to the sample editor, send it as a clip, or convert it to MIDI.

### Mixer and effects
- Mixer strips in group order, the master pinned at the right: colour bar and name (dimmed when muted), output (the master or a group), inserts, sends, balance knob, fader with a dB scale (up to +6 dB), a stereo meter whose peak markers hold 1.5 s and then fall, level and held-peak readouts (red over 0 dB; click to reset), and mute / solo / polarity / record chips.
- Inserts and Sends fold in every strip at once and keep the same height in all of them (the longest chain plus an empty slot), so the faders line up however many effects a track has; in a short window the lists scroll in place instead of squeezing the faders.
- Monitor section on the master: Mono, Dim (-20 dB) and Mute for the speakers only (renders are untouched), with Reset.
- Sends: any track can send part of its sound to group tracks (reverb buses…), after or before its fader.
- Plugin delay compensation: plugins that report latency (look-ahead limiters, linear-phase EQs…) are lined up across rack layers, tracks, groups and sends.
- FX chains with bypass, dry/wet and a generic slider panel (for plugins without a window too).
- Copy and paste effects or whole chains between strips (as new instances with the same state), or Copy to a track.
- Saved effect chains: keep any chain under a name, with all its settings and outside plugins' states, and load it on any track, the master or an audio clip, after what is there or in its place. A few ready-made ones are there to start from.
- Effect Graph (a device): effects as nodes on a canvas, wired as you like: branches side by side, splits into bands, mid / side or left / right, a level on every wire, and sidechain inputs. Eight macro knobs (named, automatable) and up to 12 modulators (LFOs, envelopes opened by the track's notes or by loudness, followers) each move as many parameters as you like, by their own amount and direction. Branches of different latency are lined up. Works with Karvus's effects and outside plugins; four ready-made graphs.
- Sidechain inputs for Karvus's own Compressor, Gate and Vocoder (and Clampdown, Pressbox and Carrier), taken post-fader and working even from a muted track.

### Built-in devices
- OTT compressor: three bands, each turned down when loud and brought up when quiet, with depth, time, and gains per band; the graph shows what each band does.
- Guitar amp: six amps (clean to high gain) with tone controls and seven speaker cabinets with a microphone to move, or a cabinet impulse of your own (kept in the project).
- Mixing: Glue, Opto, FET and Vari-Mu compressors (each with its own character: a stepped bus compressor with auto release, one-knob slow programme-dependent release, a very fast fixed-threshold one with all-buttons mode and grit, and one whose ratio rises with the level with warm harmonics; all take a sidechain), Tonal Balancer (four slow bands pull the sound towards a smooth spectrum), Widener (mid / side width, a mono-safe spread for mono sources, mono bass), EQ (8 bands over a live spectrum), Compressor (soft knee, auto makeup, peak / RMS, detector high-pass, sidechain), Limiter (3 ms lookahead brickwall), Gate (hysteresis, hold, range, sidechain), Filter (five types, resonance, drive, LFO or envelope cutoff modulation), Utility (gain, pan, width, mono, phase, swap, DC filter).
- Space and modulation: Reverse Echo (each slice of the sound comes back backwards, a reverse swell; tempo-synced), Reverb (8-line FDN, real RT60, freeze), Delay (tempo-synced, ping-pong, tape saturation, diffusion, wow, ducking, freeze), Chorus (Classic, Ensemble, Vibrato), Flanger, Phaser (2–12 stages), Tremolo, Auto-pan.
- Glitch and voice: Beat repeat (manual or by chance on the grid), Tape stop, Bitcrusher, Vintage PCM (old sample-ROM sound: linear, µ-law, A-law, 4-bit ADPCM or 1-bit delta coding at a low rate, with or without anti-aliasing, a DAC with uneven bit weights, a noise floor, clock drift and the output filter; presets for typical drum machines, samplers, wave synths, game and speech chips), Distortion (6 modes, 4× oversampling), Ring mod, Frequency shifter, Pitch shifter (±24 semitones), Robotize, Vocoder (8–32 bands, built-in carrier with chords, or a sidechain carrier).
- SoundFont player: plays .sf2, .sf3 and .sfz files with their own zones, envelopes, filters, loops and vibrato; search their instruments by name. Drag a file from the Files tab onto a track, or drop it on the player. A project keeps the file's path, not a copy.
- MIDI out: sends a track's notes to a MIDI port, as MPE if you like.
- Instruments: Wave ROM (two oscillators on 32 single-cycle 8-bit waves, read raw with their steps and aliasing or smoothed; a wave scan by envelope and LFO, smooth or stepped; resonant filter with envelope and key tracking, two envelopes, vibrato, stereo spread and a low DAC rate; 16 voices) and Modal percussion (a mallet and a noise burst strike up to 12 tuned resonators: marimba, free bar, vibraphone, glass, bell, drum head, plate, string and pipe partials, with decay, damping, brightness, inharmonicity, strike position, hardness, release damping and stereo spread; 8 voices). Both follow pitch bend and slide notes.
- Analysis: Spectrum (peak hold, note readout), Oscilloscope (zero-crossing trigger, freeze), Tuner (adjustable A reference), Loudness meter (EBU R128 momentary, short-term and integrated loudness, loudness range and true peak, a minute of history against a target, reset), Correlation meter (phase correlation, balance, width and a goniometer).
- Device panels: devices with many controls (the FL-compatible engines, the synths) show them in titled cards (Osc 1, Filter, Envelope, LFO…) with an envelope graph wherever a card has attack / decay / sustain / release and a filter curve wherever it has a cutoff; drag the points to edit. Wave ROM draws both oscillators' waves at the scan position, Modal percussion its partials, Vintage PCM what its converter does to a tone.
- All of them work in FX chains and racks, can be automated and modulated, and are saved with the project.
- Tempo-synced LFOs follow the song position, so renders match playback.
- Presets: factory presets and your own user presets for the built-in devices.

### Find sounds
- Scans a long video or recording, even a whole film, for sounds to sample.
- Sorts them into kick, snare, clap, hat, cymbal, tom, impact, noise, long note, bass, mid, high, pluck and held note.
- Measures each sound: cleanliness, attack, length, brightness, noisiness, percussiveness, note, voicing, pitch steadiness.
- Strictness per category, with Loose / Default / Strict presets for all of them.
- Filters that apply without a new scan, and detection settings that need a rescan. All settings are remembered.
- Video thumbnails. Play a sound, or send it to a sampler (the selected sampler or sub-sampler, a new sub-sampler, any other sampler or a new track; tuned to its note), as a clip, or to the sample editor (unsaved work there is one undo away). Drag sounds onto tracks. Export them as WAVs with root notes. The sound's video comes along, cut to match.
- Scans are cached.

### MIDI
- MIDI inputs (keyboards and controllers, ALSA on Linux and Windows' MIDI): every input by default, including ones plugged in later, or the ones ticked in Settings, each with an activity light. Notes play the selected instrument track, or the armed instrument tracks, with velocity; pitch bend, pressure and controllers reach plugins. Karvus handles the sustain pedal itself, so it works on every instrument, the Karvus Sampler too. Notes play the sub-sampler picked in the piano roll.
- MIDI learn: right-click a sampler knob (or a track header for its volume, pan and plugin parameters, or Automation > MIDI mappings > Learn… for anything automatable) > Learn MIDI controller, then move a knob, fader or the pitch wheel. A mapped controller only takes over once it reaches the knob's value, so nothing jumps, and it no longer reaches the instrument. Mappings are saved with the project and listed (and removed) under Automation > MIDI mappings.
- Import MIDI files as a track per MIDI track and channel, with General MIDI names, tempo changes and time signatures.
- Import a MIDI file into one clip.
- Export a clip as a MIDI file.
- Convert audio to MIDI:
  - Melody engine (built in) for single lines.
  - MuScriptor for whole mixes, many instruments plus drums, one track per instrument or all in one. Runs on the GPU (Vulkan) or the CPU. Models download inside the app (Small / Medium / Large) with resume and checksum checks.

### DAWproject and Ableton Live
- **DAWproject** (`.dawproject`, the open format of Bitwig Studio, Studio One, Cubase and others): opens and exports. Tracks, groups, sends, mixer settings, note and audio clips (loops, warping, clips inside clips), fades, session clips and scenes, automation, tempo and signature changes, markers, and VST2 / VST3 / CLAP plugins with their settings, when they are installed.
- Export: project menu > *Export as DAWproject*. Karvus's own instruments don't exist in other programs, so a track that plays one is rendered to audio, with its notes on a muted track beside it. The equalizer, compressor, gate and limiter become the format's own; other Karvus effects, LFOs, slide notes and the video are left out, and a message says what was.
- **Ableton Live sets** (`.als`, Live 9 and later): import only. Tracks, groups, returns, mixer, arrangement and session clips with their launch settings, warped audio, tempo changes, automation with its curves, locators; Simpler, Sampler and Drum Racks become Karvus Samplers (keys, envelopes, loops, slices); VST2 / VST3 plugins keep their settings.
- Live's EQ Eight, Channel EQ, Compressor, Glue Compressor, Limiter, Gate, Utility, Reverb, Delay, Auto Filter, Saturator, Overdrive, Chorus, Redux and Auto Pan become the nearest Karvus device: close, not the same sound.
- Not brought over, and listed after the import: Live's synths (Operator, Wavetable…), MIDI effects, Max for Live devices, effect racks with several chains, envelopes inside clips.
- Samples are looked for where the set says, then by file name in its folder.

### FL Studio import
- Opens `.flp` projects from FL Studio 12 and later.
- Keeps tempo, time signature and channel names.
- Sampler channels become Karvus Samplers with the sample, root, pitch, region, reverse, loop, volume and pan.
- Playlist patterns become linked clips. Audio clips are placed on audio tracks. Layer channels are expanded.
- Samples are found by file name next to the `.flp`.
- VST / CLAP plugins are matched by name, with VST2 presets restored.
- The mixer comes along: each used insert becomes a group track with its fader, pan, routing (other routes become sends) and effects in slot order, with each slot's on / off and mix. Insert effects of the master go on the master.
- FL's native effects open as Karvus devices that follow FL's own maths and take its saved settings: Fruity Balance as Poise, Fast Dist as Snapclip, Flangus as Swarm, Flanger as Jetstream, Delay 2 as Echoline, Reeverb 2 as Plateau, Limiter as Clampdown, Compressor as Pressbox, Parametric EQ 2 as Contour (its linear-phase mode plays through HQ), Phaser as Orbit, Stereo Enhancer as Splay, Transient Processor as Strike, PanOMatic as Sway, Blood Overdrive as Bloodline, WaveShaper as Bend (with the project's drawn curve; Bend keeps its curve in saved projects), Effector as Gadget (all 12 effects), Distructor as Wrecker (four modules of distortion, filters and amp / cabinet with synthetic cabinet impulses; its Chorus module passes through) and Love Philter as Sieve (eight filter units with the project's envelopes, LFOs and X / Y maps), Gross Beat as Timebender (time and volume envelopes following the transport, with LYNX's own slot bank), Vocodex as Carrier (a vocoder: the modulator comes from the sidechain, or the left channel with the carrier on the right), and Fruity Convolver as Impulse (the project's embedded impulse; without one, a generated room). FL's 3x Osc channels open as Trio, a Karvus synth with FL's own oscillators and the channel's envelopes, LFOs and filter (tuned like 3x Osc: C5 sounds at 523 Hz; the HQ oscillators and custom waves play the plain tables). PoiZone channels open as Viper, a two-oscillator synth with PoiZone's filter, envelopes, LFO, unison, glide, arpeggiator, 16-step gate, chorus and tape delay. Morphine channels open as Chimera, an additive morphing synth (four generators on a morph line, 128 partials per voice, mod envelopes and matrix, overdrive, chorus, delay, reverb and EQ); new Chimeras pick from built-in patch designs, and a noise layer plays generated noise in place of Morphine's sample files. Harmless channels open as Halcyon, a subtractive-style additive synth with Harmless's filter, envelopes, LFO, unison, phaser, harmonizer, pluck, vibrato and its chorus, delay and plate reverb (the rack compressor is off). Plucked! opens as Twang (a plucked string), Fruit Kick as Thump (a kick with click and distortion) and DX10 as Ferro (two-operator FM with LYNX's 15 patches as presets); Thump and Ferro use the channel's envelopes and filter like Trio. SimSynth opens as Primer (three oscillators, filter, envelopes, LFO and chorus) and BeepMap as Raster, which plays a picture as a spectrogram (the project's picture, uncompressed BMP; a new Raster plays a built-in additive saw picture). Sytrus channels open as Lattice: Sytrus's six operators (FM, RM, noise, pluck), articulators, three filter units, unison, portamento and its chorus, delays, reverb and EQ, with the patch's main knobs as parameters (tuned like Sytrus: key 69 sounds at 880 Hz); a new Lattice plays an electric-piano patch. They're ordinary devices, usable in any project.
- Slide notes stay slide notes.
- Anything skipped is reported.

### Stem separation
- Separate stems… (right-click an audio clip, or Stems… in the sample editor) splits a sound into vocals, instrumental, drums, bass, guitar, piano and so on, depending on the model; the stems land on their own tracks under the clip. Runs in the background on the graphics card (Vulkan) or the CPU.
- Shares its models with Ultimate Vocal Remover: models UVR has downloaded are found and used where they are, and downloads go to UVR's folder when it is installed (or chosen in Settings; on Linux UVR has no fixed place), laid out as UVR expects. UVR's own files are never changed.
- Three suggested models, and a searchable list of every model UVR offers that can be downloaded without an account, with its licence. Karvus runs the plain RoFormers (BS and Mel-Band, stereo, 44.1 kHz); the other kinds (VR, MDX-Net, MDX23C, Demucs, SCNet…) can be downloaded for UVR and are marked so.
- Models have their own licences, some of them non-commercial.

### Projects
- `.karvus` JSON plus a `_files/` folder with the audio and plugin states.
- Opening a project is safe with files from others: it only loads plugins that are installed (standard plugin folders, scanned folders, or ones you loaded this session; others are skipped with a warning, unless Settings allows any plugin), only reads files inside its own `_files/` folder, and never touches network paths.
- Missing files: when a project's audio, plugin settings, videos, pictures, LUTs, fonts, 3D models, SoundFonts or bin files aren't where they were, a window lists them with what uses them before the project opens. Locate one by hand (others missing are taken from the same folder), or search a folder and everything in it by name; then open with what was found, open without the rest, or cancel and keep the project that is open.
- Asks before throwing away unsaved changes, including unsaved changes in the sample editor.
- Undo / redo of every project change, built-in device knobs included.
- Autosave every minute while there are unsaved changes, and crash recovery that keeps the original file path.
- Clean up project (Project menu): lists files in the project's folder it no longer uses, videos the sample editor cut that it doesn't point at, and caches that are made again when needed (video proxies, sound scans), with their sizes; only what you tick is deleted.
- Snapshots (Project menu): save a copy of the project as it is now under a name (the date by default) in a `NAME snapshots/` folder next to it, and open any of them later.

### Render
- Video + audio: MP4 (H.264 / H.265 + AAC), WebM (VP9 + Opus), MOV (ProRes + PCM).
- Video sizes: 480p, 720p, 1080p, 1440p, square and vertical, at 24–60 fps, with quality and audio bitrate settings.
- Audio only: WAV (16 / 24-bit, 32-bit float), FLAC, MP3, Ogg Vorbis, Opus.
- Range: the whole song plus tails, or the loop region.
- Stems (audio renders): one file per track that plays, all the same length, in a `NAME stems/` folder as `01 Track.wav`… Either through the mix (each track soloed through its groups and the master effects, so the stems add up to the song) or the track only (its own output after the fader). Group tracks can get stems of their own.
- Loudness: every mixdown is measured (EBU R128 integrated loudness, true peak, loudness range) and the result shown after the render. Normalise brings it to a target (-14 LUFS streaming, -16 podcast, -23 EBU or any value) without the true peak going over a ceiling.
- Render settings are saved with the project.
- Renders only write to local files, and temporary files are private.
- Mixdown straight into the sample editor.

### Multiplayer
- Several people (as many as you invite) work on one song at the same time, each in their own Karvus. The Multiplayer panel (Shift+F3) hosts the song that is open or joins someone's.
- Invitations go over Nostr: the host names a person's account (npub), and only that account can read and use the invitation, once let in by the host. It is good for a day, can be copied and sent in any chat, and is taken back when the session ends or you remove the person: it goes away on their side, too. One you ignore doesn't come back. People you worked with stay in a list, under names of your own.
- Everything between you is encrypted from end to end. Karvus connects your computers directly, so the others see your IP address; when that fails a relay passes on the encrypted data, and when no connection works at all, edits and chat go over Nostr relays (slower, and files wait).
- Everyone plays, edits, records and undoes for themselves: changes arrive as each person finishes them, and Undo only takes back your own. Two people can change the same clip; for the very same value the last one counts. You see who is where: their playhead, their pointer over the arrangement (it can be turned off), the clips they have selected, the track they are on. Go to shows the place where someone is, Follow keeps your view there, and Listen along plays, stops and jumps when they do.
- Solo and mute of tracks are only for your own ears (someone who joins starts with the mutes the song had). Muting a clip changes the song.
- Editors change the song, viewers watch, listen and chat. The host sets the role, can remove people, and ends the session. After a dropout Karvus reconnects by itself and catches up, with what you did meanwhile. The song stays with everyone.
- Sounds, videos and pictures of the song go to everyone in it. Plugins don't: a plugin someone lacks keeps its place and settings, and someone who has it can right-click the track and send how it sounds. Settings that others made for a plugin that isn't Karvus's own are only loaded once you say yes to that plugin; Karvus remembers the yes.
- Plugins that not everyone in the session has are gray in the plugin lists, with who lacks them, and can't be added; a format that everyone has is taken before one that someone lacks. The Multiplayer panel shows which plugins of the song someone is missing, and “Only plugins everyone has” turns the rule off for you. The others can only tell whether you have a plugin they have too: the rest of your list stays unreadable.
- Click someone's picture or name (in the list, the chat, an invitation or a knock) to read their Nostr profile. The picture shown is the one they sent into the session: addresses in other people's profiles aren't opened.
- Session bin: put in files for everyone. Drop them on the Multiplayer panel (several at once, from outside too), or right-click them in the Files tab or the project bin. What others share also lands in your project bin, in the folder Shared (this can be turned off), and “Share what I add here” in the project bin sends everything you add from then on.
- Files go on where they stopped after a dropout, are passed on while they still come in, and aren't sent again when an earlier session left them here. Progress and speed show beside each. Shared folder: let the others look into a folder you choose (your samples, say) and get sounds, videos and pictures out of it (one by one, or all of a folder), read-only, until the session ends. Files keep their names, with a number when two are called the same (“kick (2).wav”). Nothing else on your computer can be seen, home folders and whole drives can't be shared, and the place of the folder isn't told.
- Chat for the people in the session, gone when it ends: with their pictures, who is writing, shared files to listen to and drag, and links to places in the song (the @ button). It is a column of the Multiplayer panel, a tab of it when that is narrow, or a window of its own (Shift+F4) that can be docked.
- While the panels are closed, small cards show who wants to join, what was said and what was shared.
- Limits on the size of files and of a session, and a question before large files, in Settings > Sharing, where an iroh relay of your own can be set too. The same page lists how much the files of each session take up and clears them, one session or all; what the open song, an autosave or a running session uses stays, and a saved song has its own copies of the files it plays.

### Share on Nostr
- After a render, "Share on Nostr…" uploads the file to a Blossom media server and posts it to your relays: as a note with the link, which every Nostr app shows, or as a video event (NIP-71; vertical videos become shorts).
- Title, description and hashtags; the file is tried on each media server in turn, and the window shows which relays took the post, with links to the file and the post.
- Several accounts: pick the one to post as, and Manage… to add (create a key or bring your own nsec), name, lock, back up (show the secret key, after a question whether you are sure) or remove them. A password is optional and can be of any length; it can be changed, set or taken away later. With one, the key is kept encrypted (NIP-49) in `~/.config/karvus/nostr-keys/` and stays unlocked for the session once opened, so switching accounts doesn't ask again; without one there is nothing to unlock, but whoever can read your files can take the key. A key saved by an older version becomes the account “Main”.
- Comes with a list of public media servers (Primal, nostr.download, blossom.band, nostrcheck, nostr.media, f7z, oxtr) and three relays; add, remove or restore them in the window.
- Nothing is sent until you click Publish, and the window says where the file will go.
- Settings has a Nostr page: accounts (add, name, back up, remove, the one to post as), media servers, relays, whether videos go out as notes or video events, and the default hashtags.
- Profile, on the same page: choose a picture (cut to a square, without what else the file says about you), and set your name, a few words, website, address and Lightning address. “Get my published profile” reads what your relays have; Publish changes only the fields you changed and keeps what other apps wrote. The picture is also what people in a multiplayer session see, published or not.

### Assistants (MCP)

- `karvus --mcp` is an MCP server, so Claude Code, Claude Desktop and other MCP clients can work on projects: read the project; add, change and remove tracks (instrument, audio, group; name, volume, pan, mute, solo, colour, output); add MIDI clips with notes (MIDI numbers or note names), replace or append notes, run note tools on clips (quantize, swing, time signature, half / double time, change scale…), move, resize and remove clips; put audio or video files on tracks; load samples into samplers and their sub-samplers (and pick a note's sub-sampler); find sounds in a video or recording by category (kick, snare, hat, bass, held note…; the scan runs in the background) and cut one into a sampler, a sub-sampler or an audio clip with its video; read and change any sampler setting (flatten, loop / ping-pong loop and loop points, region, one-shot, envelope, pitch engine, filter…) on the main sample or the sub-samplers; build the video: size and frame rate, scenes (grids with gaps, tracks placed on cells by name, sub-scenes over an area), cues with transitions and easing, each track's flip / fit / note end, and video effects by parameter name; edit the film of the Video mode with every edit the page has (many in one undo step), build 3D scenes object by object (own meshes, lights, cameras, keyframes, movement from notes), see the finished video at any beat as a picture, and look into media files (length, size, a frame); list, add and remove instruments and effects (Karvus devices and installed plugins); read and set device parameters by name or index; set tempo and time signature and their changes along the song; play, stop and seek; undo and redo; save; render to WAV, FLAC, MP3, Ogg, Opus, MP4, WebM or MOV.
- Assistants can set the exact pitch, curve, vibrato and expression of notes, the song's tuning and own scales, fit notes to the tuning, and trace a voice's pitch into notes.
- Assistants can separate stems, list and download separation models and edit automation clips.
- Assistants can save and load effect chains, build effect graphs (nodes, wires, macros, modulators), give a guitar amp a cabinet file, and set a clip's vibrato and scratch.
- Assistants also reach the rest of the song: loop region, markers, key and scale, master volume; split, copy and import (MIDI) clips, clip gain, fades, number keys and effects; sends, sidechains, an effect's on / mix / place in the chain; an instrument's volume, pan, transpose and key range in the rack; automation lanes and modulators for anything that can be automated; freeze and bounce; and renders of any part, with quality, loudness and stems.
- Live: with Settings > Sharing > Assistants (MCP) on, it works on the project open in the Karvus window, changes appear at once and each is one undo step. Otherwise it works headless on a project file.
- The live link only accepts programs that can read a private token file; it is off until turned on.

### Sample editor link
- Open audio clips and sampler samples in the sample editor and send them back.
- Send the open sample or the selection to the DAW as a sampler, as a clip, or converted to MIDI.

## Video

- Every note plays its instrument's video in a grid cell, previewed live and rendered.
- Sources: video files (mp4, mkv, webm, mov, avi…), pictures (PNG, JPEG, WebP, BMP, TIFF, animated GIF), solid colours or text (titles, lyrics: any number of lines, size, colour, outline, a box behind, alignment, built-in or any .ttf / .otf font; see-through around the letters, so it sits over other layers), for any instrument (plugins too). Each rack layer sends its own video. Audio clips imported from video show their picture.
- Editing a video's sound in the sample editor (cuts, crops, reverses, stretches, sample-rate changes) produces a matching cut video in the background, with undo. Cuts are cached and reused. The video comes along however the sound goes back: Send back to DAW, Send to DAW, or a sampler's (or sub-sampler's) From editor, also for sounds opened from a clip or Find sounds.
- Per track: follow the sampler's region, reverse, syllables and scratch, offset, speed (follow pitch, normal, or a still picture of each note's first frame), flips (alternate, cycle, by pitch, by beat or bar position), chords (notes starting within a few milliseconds of each other, window adjustable, count as one chord: the picture shows its top, bottom, loudest or last note, and flips and rhythm effects step once per chord, or per note if you prefer), opacity from the notes (velocity, with the range of velocities and of opacities to choose, and / or the sampler's volume envelope with its release), note-end behaviour (freeze, keep playing, hide, smart: freezes through short rests inside phrases and hides in rests between them, never freezing through two beats or more; a long note keeps showing when a shorter one inside it ends), fit (fill, fit, stretch).
- Video effects: zoom / pan / rotate, note pulse, hit zoom, spin per note, shake, mirror, pixelate, colour, tint, invert, posterize, scanlines, old TV / VHS, chroma key, opacity (optionally following note velocity), note fade, colour grade (exposure, contrast, temperature / tint, saturation, vibrance, lift / gamma / gain), vibrato swirl (follows the sampler's vibrato, or wobbles by itself), scratch wave (ripples and smears sideways while a scratch moves, flipped when it goes backwards), outline and drop shadow (around the picture's shape, a chroma-keyed cut-out too), echo (up to 8 fading, optionally zooming copies trailing by a delay in beats), blur, glow (bright parts bloom), sharpen, RGB split, vignette, film grain, kaleidoscope (2–16 mirrored slices), LUT (a 3D .cube colour table, any size up to 129³, with an amount), mask (rectangle, ellipse or diamond: position, size, feather, invert), blend mode (normal, add, screen, multiply, subtract, lighten, darken: how the cell mixes with what is under it); warps: bulge / pinch (fish-eye), ripple (rings spreading from a point), polar (tiny planet, or unwrap a round picture), tile (repeat, optionally mirrored), glitch (bands torn sideways with split colours, changing in jumps); zoom blur and motion blur; looks: edges / toon (cartoon lines, lines only, or neon), halftone (print dots in black or colour), gradient map (duotone); and Pattern, a moving generator (plasma, rings, stripes, checker, tunnel, spiral, gradient) that replaces, multiplies, adds or screens over the picture: on a colour source it makes backgrounds. Rhythm (per note), the PV rhythm looks that step along on every note, on pitch changes only or on same-pitch repeats: flip left / right or up / down, flip around (four steps, either way), turn 90° either way or 180°, mirror left / right, up / down or around, negative, invert brightness, invert hue, hue steps (3–8), colour / grey, ping-pong (every other note plays backwards), whirl (flip and backwards), stretch up / squash down (with or without bouncing back), bounce, puyo (squash and stretch), pendulum, blur that clears, zoom blur that clears, zoom out and in. A chain per track, with every parameter automatable and modulatable.
- Video effect presets (Worn VHS, Arcade screen, Black and white film, Tiny planet, Comic book, Neon lines, Datamosh glitch, Fish-eye bounce, Video wall, Warp speed, Duotone, Plasma background, Hypno spiral, Water drop…) and user presets.
- An audio clip's fade-in and fade-out fade its picture too.
- Gradient across tracks (Video panel): one colour effect per track with video, graded from the first track to the last (or the other way): trippy colours, negative every other, grey every other, rainbow, gradually saturated, gradually contrasted, threshold.
- Scenes: grid layouts from 1×1 to 16×16 with gap and background. A track can fill several cells. With no scenes, tracks get an automatic grid.
- Layers (sub-scenes): grids stacked over areas of the frame, with opacity, show switch, fill colour and reordering.
- Cells: show all notes, one voice (chords spread over cells, Spread voices), a trail delay in beats, and opacity. A lens (zoom, move, turn, mirror the picture) and roam (move, scale, turn, crop and drift the cell).
- Copy and paste scenes and layers, also between projects (tracks matched by name).
- Arpeggio mode steps the picture through held notes like an arpeggiator.
- Cues: switch scenes at a beat with cut, crossfade, morph, land, grow, push, wipe, diagonal wipe, clock wipe, iris, zoom, blinds, dissolve, glitch or flash transitions, each with an easing (auto, linear, ease in / out / in-out, overshoot, bounce, elastic, steps). A cue can land on its beat (a lead-in: the transition runs before the beat, so cells arrive on the hit). Edited in a scene lane under the ruler and the Video window's Cues tab.
- Motion blur (2–16 samples per frame, adjustable shutter).
- Preview window, and a Video window with Track, Scenes and Cues tabs.
- Proxies: the preview's small frames of each video are kept in the cache, so a project's videos show at once the next time it opens (Settings > Video; renders read the originals).
- Scopes over the preview's corner: waveform, RGB parade, histogram and vectorscope (with a skin-tone line), picked in the Preview window.
- Preview quality (the Preview window's Quality menu, or Settings > Video): presets from Draft to Full, or decode height, frame rate, resolution, maximum width and smooth / pixel scaling one by one. Renders always use the full size.
- GPU compositing: the preview and video renders are drawn on the graphics card (Vulkan, Metal, DirectX 12 or OpenGL), several times faster than the CPU with many cells and effects. Same picture as the CPU compositor, which takes over when there is no usable GPU or it fails (Settings > Video preview > Draw the video on the GPU). Masks, mattes, clips inside clips, outlines, shadows and the screens of 3D scenes are made on the card too, without a trip through main memory.
- Big projects: a render draws several frames at once, long videos are read in pieces instead of whole, only a few files are decoded at a time, and decoded frames share a fixed amount of memory however many files a project uses.
- Hardware encoding: MP4 renders (H.264 / H.265) use NVIDIA NVENC, Intel Quick Sync, AMD AMF or VA-API when ffmpeg can use one here (probed with a one-frame test encode); the Render window says which. If it fails mid-render, the render starts over in software. Off in Settings.
- Video files stay where they are. Decoding and encoding use ffmpeg.

### Video mode (film timeline)

- The **Video** page (next to DAW) is a video editor on the same song: media browser on the left, the finished picture in the middle, the selected clip's settings (its place and look, its effects) on the right, video tracks below, under the song's bars, markers, clips and notes.
- **Hide, solo and lock** with a switch on every video track: the eye (Ctrl-click: only this one), S (only solo tracks show) and the lock. H and S hide or solo what is selected, Alt+H shows everything again. Nothing on a locked track can be selected, in the timeline or in the picture; Ctrl+L locks what is selected, Ctrl+Shift+L unlocks everything, Ctrl-click a lock locks all the other tracks. Double-click a name to rename the track, drag it to reorder, click it to select its clips. *+ Add* makes tracks, footage, text, colours, note layers and 3D scenes.
- **Thinner or taller tracks:** the slider under the track names, Alt+wheel over the timeline or Ctrl+wheel over the names (remembered between sessions). The slider beside it, or Ctrl+wheel over the clips, shows more or less time.
- **Keyframe rows:** the arrow beside a track's name folds out one row per animated value (the clips' own, and everything in a 3D scene: objects, camera shots, world). Drag the diamonds, right-click them for their easing. In the settings, each value has arrows to its keyframes, a diamond to set one and an arrow back to normal.
- **Effects** tab on the left: every video effect, by kind and searchable; click one or drag it onto a clip.
- Clips: footage of any length (read in pieces as needed, so an hour-long recording opens at once), pictures, text, plain colours, and the **song picture**: the project's own scenes and note-driven cells, live, as a clip. Footage on tracks below it shows behind the cells, on tracks above it covers them. The first clip you add puts the song picture in for you; without a film, projects look and render as before.
- **Note layers:** *Unpack into layers* on the song picture turns every cell of its scenes into a clip of its own, in the same place and looking the same (scene transitions become cuts); *+ Add* adds one track's video as a layer. A layer shows its track's clips and notes and keeps playing them live, wherever it is moved on screen; moving or trimming it on the timeline changes when it shows, not the notes. Double-click it to edit those notes.
- **Song tracks** and **Notes** open the arrangement and the piano roll over the timeline, so clips and notes are edited without leaving the page.
- In the picture: click a clip to pick it, drag it to move it, drag a corner to resize it.
- **Keyframes** on place, size, box width / height, turn, opacity, and the picture inside the box (zoom, place, turn), each with nine kinds of easing. They show as diamonds on the clip and in the keyframe rows; cuts, trims, moves and speed changes keep them on their pictures.
- **Moves with notes:** each note of any track (a kick, say) pushes a clip's size, place, turn or opacity, and it settles back; every other note the other way if you like. Works on footage, pictures and text too.
- Tools: Select (V: move, trim edges, drag the top corners to fade), Ripple (B), Roll (N), Slip (Y), Slide (U), Cut (C); split (Ctrl+E), delete, delete and close the gap (Shift+Backspace), start / end to the playhead (Q / W), copy, paste, duplicate, close a gap. Drags snap to the grid, other clips, markers and the playhead (Shift or Alt: free) and stop at the end of the footage. Ctrl while moving or dropping makes room instead of covering. *Ripple all tracks* keeps the tracks in line.
- Each clip: speed (10–1000 %) and backwards, fit, position, size, turn, crop, mirror, opacity, seven blend modes, fades, and every video effect (keying, grading, LUTs, masks…) in a chain.
- A clip's own sound is an audio clip on a DAW audio track that follows it (cuts, moves, speed, backwards), so it can be mixed and take effects. Moving that audio clip by hand doesn't move the picture.
- **3D scenes** (under *+ Add*): a clip that is a world of its own, empty or from a starting point (wall of screens, tunnel, temple, forest, planet), drawn on the graphics card. Everything in it can be made and changed by hand:
  - Objects: screens that play tracks' note-driven video, any video or picture, text, cubes, balls, cylinders, cones, rings, shapes turned or cut out from an outline you draw, .obj models, lights, and groups that move what belongs to them. Video, pictures or text can go on any solid, and each side can be different (*Sides*): a cube with a screen on every side or on one, a video that only shows on the front of a screen, a plain or see-through back, open boxes, any face of an own shape, the ends of a cylinder. A side's picture can fill it, fit in, turn, mirror, shine by itself or be lit by the scene.
  - *To own shape* turns a solid into points and faces: pick points in the picture, drag them, join them into faces, pull faces out, divide, flip or delete them.
  - Click a side in the picture to pick it. A side's picture can be moved and zoomed; its opacity, brightness and glow have keyframes and move with notes.
  - More modelling: round edges, cuts that go round the shape, mirrored editing, and shapes joined with, cut out of or kept where they meet another.
  - Models from `.obj` (with the colours and pictures of its `.mtl`) and glTF (`.gltf`, `.glb`); their materials are sides, to be changed one by one.
  - Light: shadows, screens that light what is around them, depth of field (focus and blur of each camera shot), motion blur, and a floor that only shows shadows, for objects in footage.
  - Copies of an object in a row, grid, curved wall, ring, tunnel or scattered, each a bit later than the one before if you like.
  - Every place, turn, size and glow has keyframes, a steady change per beat, and movement from any track's notes (or the notes the screen itself plays).
  - Cameras: shots with cuts or glides, each with its own movement; they can repeat. The world (sky, stars, sun, light, fog, a mirroring floor with squares) has keyframes too, for a day that turns to night.
  - The **Scene** list on the left shows the camera, the world and every object as a tree, each with an eye, solo and lock (Ctrl-click S: this one alone; Shift-click the eye: with what belongs to it). A locked object or group can't be selected in the list or the picture, nor can anything in it. Drag an object onto another to make it belong to that; duplicate, group, rename, find.
  - **Handles** in the picture: arrows to move along an axis (E), rings to turn (R), sides to size (T); F looks at the selected object.
  - **Free view** (O): look around and work from anywhere, or from the front, side or top, while the scene's own camera stays as it is; *Put the camera here* makes the view the shot. The clip's effects can be switched off while you work.
  - In the picture: drag objects (Shift: nearer / farther), drag beside them to turn the camera, right-drag to slide it, wheel to go nearer.
  - The clip's effects, blending, masks, fades and place on screen work on top. *Posterize* has a dither, for old-computer looks.
- **Over 230 more video effects**, for clips, tracks and notes alike, from the [EffectCraft](https://github.com/storytold/effectcraft) library: blurs, colour correction, curves and levels, keying and spill, distortions and warps, generators (lightning, beams, lens flare, fractals, light rays), particles, rain, snow, shatter, water, stylize, transitions, time effects, audio spectrum and waveform. The effect menu is one window with groups, a search and what you used lately. Effects that look at a track, a mask or a sound have a list for it; the ones that draw the sound listen to the song first (*Listen to the song*; renders do it by themselves). Many run on the graphics card when that is faster; the CPU does the rest, and what doesn't change between frames is kept.
- **Keyframes on every effect parameter**, with the same buttons as the clip's own values, and rows on the timeline.
- **Formulas** (the `=` button beside a value of a clip or effect): `value + hit("Kick") * 0.2` jumps with every kick, `value + wiggle(2, 0.05)` shakes, `clip("Title", x)` follows another clip. They know the time, the notes of any track (`hit`, `count`, `since`, `next`), where the clip is in its length, and the usual maths. Renamed tracks keep working; a mistake is explained and changes nothing.
- **Graph editor** (*Graph* over the timeline): the values of the selected clip, its effects, and the objects, cameras and world of a 3D scene as curves over time. Drag points in time and value (Shift: one way only), bend the way between them with handles, double-click for a new point, right-click to take one away; Smooth, Snap, Overshoot and the other easings by a click.
- **Time** is a value with keyframes too: speed ramps, freezes, back and forth. The clip's sound follows it at its own pitch or like a tape, or plays on as it was.
- **Masks**, as many as you like per clip: rectangle, ellipse, star or drawn with a pen in the picture, with curve handles; add, subtract, intersect, difference; soft edge, opacity, invert; the shape can have keyframes. A path can also hide nothing and only lead effects such as Stroke, Scribble or Vegas.
- **Mattes**: a clip only shows where another track does, or where that is bright (video inside letters, and so on).
- **Adjustment layers**: their effects work on everything under them, with their own masks, blending and opacity.
- **Groups**: several clips as one, to move, mask, colour and cut together. Open one (double-click) to work inside it, use it several times, put groups in groups, or take it apart again. The sound of its clips goes with it: moved, trimmed, and heard every time the group is shown.
- **Text that moves** by letters, words or lines: comes in, goes out, keeps moving, or follows the notes of a track (each note brings the next letter, or makes it jump). Eleven ready-made movements, each with everything to change: place, size, turn, opacity, colour, order, timing, easing; several add up.
- **Motion tracking**: put a mask around something and *Follow what is in it*. Then the mask moves with it, the picture is held still (stabilizing), another clip moves, turns and grows with it, or another clip's corners are pinned to it (screens and signs). It makes ordinary keyframes.
- **Faces and cameras:** tracking can follow a face, its eyes or its mouth, and *find the camera* of a moving shot: a 3D scene over the footage is then seen by the same camera, so its objects stand in the picture.
- **Drawing in the picture** for effects: Paint strokes, Roto Brush (mark what to keep and what to drop), the pins of Puppet and the grid of Mesh Warp.
- **Effects that look at the whole clip first:** Warp Stabilizer, Object Matte and Roto Brush study it in the background; the clip shows without them until they are done, and renders wait.
- **Effects with two files** (Lumetri's camera table and look), and OpenColorIO configurations.
- **Subtitles** (.srt, .vtt) come in as text clips on a track of their own.
- Frame by frame with Left / Right, cut to cut with Up / Down. Render (F5) includes the film.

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
- Time stretch: resample / tape, OLA, WSOLA, phase vocoder, phase-locked PV, PV with transients, PaulStretch, granular, TD-PSOLA (pitched sounds, exact timbre), cyclic (early hardware samplers), hits + tone (hits stay sharp), multi-resolution vocoder, slices (cut at the hits), three for voices (WORLD, pitch grains, and keep consonants short), and Rubber Band (R3 / R2 with every option). Stretch by a factor, to a length, or to beats at a BPM.
- Pitch shift: resample (nearest / linear / cubic / sinc), stretch + resample, PSOLA, spectral with formant preservation and shift, harmonic shift (moves each harmonic peak with its phase, optional formants), a zero-padded phase vocoder (fine frequency resolution for low notes), frequency shift, Rubber Band, and four for voices (WORLD vocoder, harmonics + breath, source + filter, keep consonants). All but stretch + resample can follow an autotune curve.
- Effects chain: 47 built-in effects mixed freely with VST2 / VST3 / CLAP / LV2 / LADSPA / JSFX plugins, each with dry/wet, bypass and tail length. Native editors or generic sliders.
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
- Sandbox tab: try a stack of steps on the sample (pitch, stretch, autotune to a scale, formant, reverse, slice) without touching it until Apply. Steps can be reordered, changed or removed and only what follows a change is rendered again; a spectrogram with the pitch line on the same note axis shows the result, Play listens to it, and Apply puts it in the selection or over the whole sample (its video follows).
- Import raw / ROM (File menu): opens headerless sample data such as your own EPROM and mask-ROM dumps or game sound banks. 8-bit signed / unsigned, µ-law, A-law, 16-bit either byte order, 4-bit IMA ADPCM or 4-bit linear; mono or stereo; any rate (common chip rates listed); a byte offset and length; bit reversal and inversion; a second chip joined as low / high bytes, alternate bytes or appended. Guess picks the encoding that sounds least like noise. The sounds in it are found at silences: click one to open it, open everything, or save each as a WAV.
- Audition keyboard (mouse or computer keys) relative to the root note.
- Find sounds in the open file, and send to the DAW.

## Command line

- Pitch info and tuning: `--info`, `--tune`.
- Plugins: `--list-plugins`, `--scan-plugins`, `--plugin-test`, `--plugin-gui`, `--synth-test`.
- Audio: `--audio-devices` lists the backends and their devices.
- DAW checks: `--daw-test`, `--rack-test`, `--make-demo`, `--play-test`.
- FL Studio: `--flp-info`, `--flp-import`.
- Other DAWs: `--import` (`.als`, `.dawproject`), `--export-dawproject`.
- MIDI: `--midi-info`, `--download-model`, `--transcribe`.
- Video: `--video-test`.
- Assistants: `--mcp [PROJECT]` (MCP server on stdin / stdout).
- Multiplayer: `--multiplayer-test host DIR [PROJECT]` and `--multiplayer-test join DIR` are two people in one session on this computer, without the network.
- Nostr: `--nostr-test` signs and checks posts and the encrypted key without the network.

## Platforms

- Linux x86-64 (X11 and Wayland; ALSA or JACK, including PipeWire's JACK) and Windows 10 / 11 x86-64 (WASAPI or ASIO). With ASIO, Karvus plays through the chosen driver's outputs 1 and 2 and records its inputs 1 and 2, has a button for the driver's own settings window, and opens the driver again by itself when they change. The driver runs in a process of its own, so one that crashes or hangs can't take Karvus down: Karvus says so and opens it again (one that keeps crashing stays closed until you press Apply in Settings).
- Builds with plain cargo. Rubber Band is optional, with built-in fallbacks.
- Program icon: on Windows built into `karvus.exe`; on Linux `karvus --install-desktop` adds the app-menu entry and icon.
