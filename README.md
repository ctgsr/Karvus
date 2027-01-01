<h1 align="center">
  <img src="assets/karvus-logo.svg" alt="Karvus" width="480">
</h1>

<p align="center">
  <a href="https://matrix.to/#/#karvus:matrix.org">
    <img alt="Join Karvus on Matrix" src="https://img.shields.io/matrix/karvus%3Amatrix.org?link=https%3A%2F%2Fmatrix.to%2F%23%2F%23karvus%3Amatrix.org">
  </a>
  <a href="https://spartaremix.net/">
    <img alt="Sparta Remix!" src="https://img.shields.io/badge/spartaremix-.net-blue">
  </a>
</p>



A DAW and sample editor for YTPMV work, written in Rust.

- **DAW mode:** arrange sampler / VST instrument / audio tracks, write notes in a piano roll, mix them with plugin FX chains, automate and modulate anything, and render to audio or video.
- **Video:** every note plays its sample's video in a grid cell, with flips, effects and scene changes, previewed live and rendered to MP4, WebM or MOV.
- **Video mode:** a film timeline on the same song: footage, pictures and text with the note-driven video, whole or one layer per track, with keyframes, movement from notes, trimming tools, blending and effects, and 3D scenes you model, light and animate yourself.
- **Sample editor:** tune samples to C5 (or any note), stretch and pitch them with many algorithms (including Rubber Band), run them through built-in effects and plugins, and fix drum hits.

See **[FEATURES.md](FEATURES.md)** for the full list of features.

## Supported systems

- **Linux, x86-64:** supported. Developed and tested on NixOS; other distributions work too (see Run). Audio through ALSA or JACK (including PipeWire's JACK), picked in Settings.
- **Windows 10 / 11, x86-64:** supported. Audio through WASAPI or ASIO, picked in Settings; plugin editors open in their own windows.
- **Desktops (Linux):** X11 and Wayland. Plugin editor windows open through X11 (XWayland on Wayland).
- **Plugins:** builds of VST2, VST3, CLAP and LV2 plugins for your system (`.so` / `.dll` VST2s, `.vst3` bundles or files, `.clap`, `.lv2` bundles), LADSPA on Linux, and JSFX scripts everywhere.
- **macOS:** not supported yet.

## Run

Ready-made builds for Linux and Windows are on the [releases page](https://github.com/ctgsr/Karvus/releases/latest). Install ffmpeg for video.

To build it yourself: Karvus builds with plain `cargo` and **Rust 1.96 or newer** (install it with [rustup](https://rustup.rs); distribution packages are often older). **[BUILDING.md](BUILDING.md)** has the steps for Debian / Ubuntu, Fedora, Arch, openSUSE, NixOS, other distributions and Windows.

**NixOS / nix, with flakes:** try it with `nix run github:ctgsr/Karvus` (the newest commit) or `nix run github:ctgsr/Karvus#release` (the newest release). To install it, add it to your flake:

```nix
inputs.karvus.url = "github:ctgsr/Karvus";

# in your NixOS configuration (home.packages in Home Manager):
environment.systemPackages = [
  inputs.karvus.packages.x86_64-linux.latest     # the newest commit
  # inputs.karvus.packages.x86_64-linux.release  # or the newest release
];
```

`nix flake update karvus` brings the newest one. Karvus is built on your computer, which takes a while. More in [BUILDING.md](BUILDING.md#nixos--nix).

**NixOS / nix, from a clone:**

```sh
nix-shell --run 'cargo build --release'   # provides ALSA, JACK, X11/Wayland, GL, Rubber Band, ffmpeg
./target/release/karvus [file.wav]
```

**Other Linux distributions:** install a C and C++ compiler, `pkg-config` and the ALSA and JACK headers to build (or build with `--no-default-features` to leave JACK out), plus ffmpeg and (optionally) Rubber Band to run. **Windows:** install Rust with rustup (it sets up the Visual Studio C++ build tools) and ffmpeg (`winget install Gyan.FFmpeg`). Then:

```sh
cargo build --release
./target/release/karvus [file.wav]
```

`./build.sh` builds Linux and a cross-compiled Windows `karvus.exe` in one go, with or without nix (see [BUILDING.md](BUILDING.md)).

Rubber Band is loaded when Karvus starts and ffmpeg is run as a program, so neither is needed to build. Without the Rubber Band library, the Rubber Band choices use Karvus's own phase vocoder (stretching) and spectral shifter (pitch) instead, and say so in their panel. `KARVUS_RUBBERBAND=/path/to/library` picks a specific file. Karvus keeps its settings in `~/.config/karvus/`, its data (presets, autosaves, MuScriptor models, edited videos) in `~/.local/share/karvus/` and its caches (plugin database, sound scans) in `~/.cache/karvus/`. On Windows these are `%APPDATA%\karvus` for settings and data and `%LOCALAPPDATA%\karvus` for caches.

When you build inside `nix-shell`, the library paths are baked into the binary, so afterwards `./target/release/karvus` runs on its own. MuScriptor for audio to MIDI ([muscriptor.cpp](https://github.com/DamRsn/muscriptor.cpp), MIT, from pinned sources) is built into `karvus` by `cargo build` when CMake and a C++23 compiler are installed (the nix shell has them); see [BUILDING.md](BUILDING.md#audio-to-midi-muscriptor).

## CLI

```
karvus --info FILE
karvus [project.karvus | sample.wav]
karvus --tune IN.wav OUT.wav C5 [resample|stretch|psola|spectral|freqshift|rubberband]
karvus --install-desktop                         # Linux: add Karvus and its icon to the app menu (--uninstall-desktop removes them)
karvus --list-plugins
karvus --gpu-info                                # the GPU used for video, and the hardware H.264 / H.265 encoders
karvus --audio-devices                           # audio backends (ALSA, JACK, WASAPI, ASIO) and their devices
karvus --midi-inputs                             # MIDI input ports (keyboards, controllers)
karvus --plugin-test PATH [ID]
karvus --plugin-gui PATH [SECONDS]
karvus --synth-test PLUGIN [ID] [OUT.wav]        # play a C5 chord through an instrument
karvus --daw-test SAMPLE.wav [OUT_PREFIX] [PLUGIN]  # render a riff with every sampler pitch algorithm
karvus --rack-test SAMPLE.wav [PROJECT]          # two layered samplers (key split + transpose); load a project
karvus --scan-plugins [--force]                  # build the plugin database
karvus --make-demo OUT.karvus SAMPLE.wav [PLUGIN]   # build and save a small demo project (PLUGIN may be builtin:ID)
karvus --play-test PROJECT.karvus [SECONDS]      # play a project through the sound card
karvus --flp-info FILE.flp                        # list the channels, patterns and playlist of an FL Studio project
karvus --flp-import FILE.flp OUT.karvus          # import an FL Studio project and save it as a Karvus project
karvus --import FILE.als|FILE.dawproject|FILE.veg|project.json [OUT.karvus]   # import an Ableton Live set, a DAWproject, a VEGAS or an XLETH project: list its tracks, save it
karvus --export-dawproject PROJECT.karvus OUT.dawproject   # write a project for other DAWs
karvus --video-test OUTDIR [VIDEO]               # video: flips, effects, scenes, every render format, project round trip
karvus --midi-info FILE.mid                      # list a MIDI file's tracks, channels, instruments, tempos
karvus --download-model small|medium|large      # download a MuScriptor model (as the Convert to MIDI window does)
karvus --audio-test SECS [BACKEND [DEVICE]] [tone]      # open the audio devices and say how much they played (silent without `tone`)
karvus --separate FILE OUTDIR [MODEL] [cpu]          # split into stems (WAVs) with a separation model
karvus --separate-models                              # the separation models found, and where they are looked for
karvus --uvr-models [WORDS]                           # the models Ultimate Vocal Remover offers; `--uvr-models get NAME` downloads one
karvus --transcribe FILE [melody|small|medium|large] [OUT.mid]   # audio to MIDI, printing the notes per instrument
karvus --multiplayer-test host DIR [PROJECT]     # with `join DIR` in another terminal: a session on this computer
karvus --nostr-test                              # sign / verify Nostr posts and the encrypted key (no network)
karvus --video-bench PROJECT [PLACES] [FRAMES] [WIDTH] [OUTDIR]  # how fast a project's video draws, and where the time goes
karvus --mcp [PROJECT.karvus]                    # MCP server on stdin / stdout for assistants (see below)
```

## Assistants (MCP)

`karvus --mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server, so an assistant such as
Claude Code or Claude Desktop can build and change projects: tracks, MIDI clips and notes, samples, instruments
and effects (Karvus devices and installed plugins), device parameters, automation, sends, video, tempo, loop and
markers, transport, freeze and bounce, undo, save and render.

- With **Settings > Sharing > Let assistants work on the open project** on, `karvus --mcp` works on the
  project open in the running Karvus window: changes show up live and each one is an undo step there.
- Otherwise, or with a project file given, it works headless on that file (`save` writes it; renders finish
  before the call returns).

Claude Code:

```sh
claude mcp add karvus -- karvus --mcp
```

Claude Desktop (`claude_desktop_config.json`), or any client that starts a server by command:

```json
{ "mcpServers": { "karvus": { "command": "/path/to/karvus", "args": ["--mcp"] } } }
```

The link to a running window is a socket on 127.0.0.1 guarded by a random token in a file only you can read
(`$XDG_RUNTIME_DIR/karvus-mcp.json`); it is off until you turn it on.

## Limitations

- Recording is audio only (no MIDI input yet), one take at a time. Audio clips aren't stretched by tempo changes: they play at their own speed from where they start.
- Audio to MIDI: NeuralNote's older Basic Pitch model isn't included (NeuralNote itself moved to MuScriptor); the built-in Melody engine covers single lines. MuScriptor models are for non-commercial use.
- Ableton Live import: Live's own synths, MIDI effects and Max for Live devices aren't converted, and its effects become the nearest Karvus device.
- XLETH import: automation, sampler modulation and slide notes aren't converted.
- VEGAS import: 3D track motion, shadows and glows, most audio effects, and effects of other makers (Sapphire, BCC…) aren't converted. Clips that loop past the end of their file stop there.
- FL Studio import: FL's own instruments and effects and automation clips aren't converted, and audio clip offsets ignore FL's time-stretching.
- Undo doesn't cover a plugin's internal state, changed in its own window.
- Sidechain inputs are for Karvus's own devices; VST3 / CLAP sidechain buses aren't connected yet.
- Without a graphics card that works with Vulkan, DirectX 12, Metal or OpenGL, video is drawn on the CPU, and very large grids at 1440p export slowly.
- Rendering non-resample sampler keys takes a moment the first time each key is used: a key played live before that is silent (or resampled, if you chose the preview).

## License

Karvus is free software under the GNU Affero General Public License, version 3 or (at your option) any later version. See [LICENSE](LICENSE). Parts of the DAW interface (theme, mixer strips, faders, meters, clip colours, monitor section) are ported from [Zrythm](https://www.zrythm.org) by Alexandros Theodotou (AGPL-3.0-or-later); the ported files say so in their headers. Zrythm is a trademark of Alexandros Theodotou; Karvus is not affiliated with it. The FL Studio project reader in `src/daw/flp/parse.rs` is ported from [DawVert](https://github.com/DawVert/DawVert) (GPL-3.0-or-later); the Ableton Live reader in `src/daw/exchange/` follows DawVert and LYNX (AGPL-3.0-or-later). Many video effects and the motion tracking come from [EffectCraft](https://github.com/storytold/effectcraft) (MIT or Apache-2.0), built from pinned sources by cargo; Karvus is not affiliated with it. ASIO support contains files of the ASIO SDK, used under the GPL version 3 (`third_party/asio-sys`); ASIO is a trademark and software of Steinberg Media Technologies GmbH. JSFX run on [ysfx](https://github.com/JoepVanlier/ysfx) (Apache-2.0) with parts of Cockos WDL (zlib licence). Stem separation runs on [BSRoformer.cpp](third_party/bsroformer/README-KARVUS.md) and uses the model tables and folder layout of [Ultimate Vocal Remover](https://github.com/Anjok07/ultimatevocalremovergui) (MIT, © 2022 Ultimate Vocal Remover) by Anjok07 and aufr33; the models are by their own authors, under their own licences. The vocoder tuning uses [WORLD](https://github.com/mmorise/World) by Masanori Morise (modified BSD licence), built from source by the `rsworld-sys` crate (MIT; `third_party/rsworld-sys`).
