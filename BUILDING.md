# Building Karvus

Karvus builds with plain `cargo` on Linux and Windows. It needs **Rust 1.96 or newer**:
install Rust with [rustup](https://rustup.rs), because distribution packages are often
older.

To **build** Karvus you need:

- Rust (with rustup)
- a C compiler
- on Linux: `pkg-config` and the ALSA headers

To **run** it, you can also install:

- **ffmpeg** (and `ffprobe`): needed for anything with video, and for MP3 / Ogg / Opus / FLAC renders. Karvus runs it as a program, so it is found on the `PATH` or in `KARVUS_FFMPEG_DIR`.
- **Rubber Band 3.0 or newer** (optional): Karvus loads it when it starts. Without it, the Rubber Band choices use Karvus's own phase vocoder (stretching) and spectral shifter (pitch), and their panel says so. `KARVUS_RUBBERBAND=/path/to/library` picks a specific file.

The build takes a few minutes the first time. Always build with `--release`: the DSP is
far too slow in a debug build.

- [Debian, Ubuntu, Linux Mint, Pop!_OS](#debian-ubuntu-linux-mint-pop_os)
- [Fedora](#fedora)
- [Arch, Manjaro, EndeavourOS](#arch-manjaro-endeavouros)
- [openSUSE](#opensuse)
- [NixOS / nix](#nixos--nix)
- [Other Linux distributions](#other-linux-distributions)
- [Windows](#windows)
- [Windows build from Linux](#windows-build-from-linux)
- [After building](#after-building)
- [Audio to MIDI helper (optional)](#audio-to-midi-helper-optional)
- [Troubleshooting](#troubleshooting)

## Rust

On any Linux:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
rustc --version        # 1.96 or newer; `rustup update` if not
```

## Debian, Ubuntu, Linux Mint, Pop!_OS

```sh
sudo apt install build-essential pkg-config libasound2-dev git curl
sudo apt install ffmpeg librubberband-dev        # to run: video, and Rubber Band
```

`librubberband-dev` pulls in the library under whatever name your release uses
(`librubberband2`, `librubberband3`). Releases with Rubber Band older than 3.0 (such as Ubuntu
22.04) fall back to Karvus's own algorithms.

Then [get Rust](#rust) and [build](#after-building).

## Fedora

```sh
sudo dnf install gcc pkgconf-pkg-config alsa-lib-devel git
sudo dnf install ffmpeg-free rubberband
```

Fedora's own `ffmpeg-free` can't encode H.264 or H.265, so MP4 renders fail with it (WebM
and ProRes work). For MP4, enable [RPM Fusion](https://rpmfusion.org/Configuration) and
swap in the full ffmpeg:

```sh
sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm
sudo dnf swap ffmpeg-free ffmpeg --allowerasing
```

Then [get Rust](#rust) and [build](#after-building).

## Arch, Manjaro, EndeavourOS

```sh
sudo pacman -S --needed base-devel alsa-lib git ffmpeg rubberband
```

Arch's `rust` package is usually recent enough, but `rustup` (also in the repositories) is the
safer choice: `sudo pacman -S rustup && rustup default stable`. Then [build](#after-building).

## openSUSE

```sh
sudo zypper install gcc pkgconf alsa-devel git
```

openSUSE's own ffmpeg can't encode H.264 or H.265. For MP4 renders, install ffmpeg from
[Packman](https://en.opensuse.org/Additional_package_repositories#Packman). Install Rubber
Band if your repositories have it (search for `rubberband`), or do without it. Then
[get Rust](#rust) and [build](#after-building).

## NixOS / nix

```sh
git clone https://github.com/ctgsr/Karvus && cd Karvus
nix-shell --run 'cargo build --release'
```

The shell provides Rust, ALSA, X11 / Wayland, GL, Rubber Band and ffmpeg. It also builds the
MuScriptor helper for audio to MIDI. Their paths are baked into the binary, so afterwards
`./target/release/karvus` runs without the shell.

## Other Linux distributions

Install the equivalents of:

- **Build:** a C compiler (gcc or clang), `pkg-config` (or `pkgconf`), the ALSA development files (`alsa-lib-devel`, `alsa-devel`, `libasound2-dev`…) and git.
- **Run:** ffmpeg, and optionally Rubber Band 3.0+.

Then [get Rust](#rust) and [build](#after-building).

### What the desktop has to provide

Karvus loads these when it starts. Any desktop install already has them; on a minimal
system, install them if the window doesn't open:

- the X11 libraries (`libX11`, `libXcursor`, `libXrandr`, `libXi`) or Wayland (`libwayland-client`)
- `libxkbcommon`
- OpenGL (Mesa) or Vulkan

File dialogs go through the **XDG desktop portal**. GNOME and KDE ship one. On a bare
window manager (sway, i3, niri, Hyprland…), install `xdg-desktop-portal` with a backend
such as `xdg-desktop-portal-gtk`.

Plugin editors open as X11 windows, under XWayland on Wayland.

## Windows

1. Install Rust with [rustup-init.exe](https://rustup.rs). Choose the default (MSVC) toolchain. When it offers to install the Visual Studio C++ build tools, accept. If you install them yourself instead, pick the **Desktop development with C++** workload, which includes the Windows SDK.
2. Install [Git for Windows](https://git-scm.com/download/win) and ffmpeg:

   ```powershell
   winget install Git.Git
   winget install Gyan.FFmpeg
   ```

   Open a new terminal afterwards so `ffmpeg` is on the `PATH`. Or point `KARVUS_FFMPEG_DIR` at a folder with `ffmpeg.exe` and `ffprobe.exe`.
3. Build:

   ```powershell
   git clone https://github.com/ctgsr/Karvus
   cd Karvus
   cargo build --release
   .\target\release\karvus.exe
   ```

4. Optional, **Rubber Band**: put `rubberband.dll` next to `karvus.exe` or on the `PATH`, or point `KARVUS_RUBBERBAND` at it. You can build it with [vcpkg](https://vcpkg.io): `vcpkg install rubberband:x64-windows`.

Settings and data go to `%APPDATA%\karvus`, caches to `%LOCALAPPDATA%\karvus`. The README calls these `~/.config/karvus`, `~/.local/share/karvus` and `~/.cache/karvus`. Plugins are
found in `C:\Program Files\Common Files\VST3` and `\CLAP`, `C:\Program Files\VSTPlugins`,
`C:\Program Files\Steinberg\VSTPlugins` and `C:\Program Files\Common Files\VST2`, plus
`VST_PATH`, `VST3_PATH` and `CLAP_PATH`.

## Windows build from Linux

You can cross-compile a Windows `karvus.exe` on Linux with the MinGW toolchain
(the `x86_64-pc-windows-gnu` target). The result needs no extra DLLs: copy the `.exe` to
a Windows PC with ffmpeg installed (see [Windows](#windows), step 2).

1. Add the Rust target:

   ```sh
   rustup target add x86_64-pc-windows-gnu
   ```

2. Install the MinGW-w64 cross compiler:

   | system | package |
   |---|---|
   | Debian, Ubuntu | `sudo apt install gcc-mingw-w64-x86-64` |
   | Fedora | `sudo dnf install mingw64-gcc mingw64-winpthreads-static` |
   | Arch | `sudo pacman -S mingw-w64-gcc` |
   | NixOS / nix | provided by the shell in step 3 |

3. Build, telling cargo and the C build scripts to use MinGW:

   ```sh
   export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
   export CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
   export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
   export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
   cargo build --release --target x86_64-pc-windows-gnu
   ```

   On NixOS, run it in a shell with the cross compiler instead of the project's
   `shell.nix` (that one bakes Linux ffmpeg and library paths into the binary):

   ```sh
   nix-shell -p pkgsCross.mingw-msvcrt-x86_64.stdenv.cc pkgsCross.mingw-msvcrt-x86_64.windows.pthreads --run '
     export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
     export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
     cargo build --release --target x86_64-pc-windows-gnu'
   ```

   The `CC_…` variables matter: without them, C dependencies (`aws-lc-sys`) are compiled
   with the Linux `gcc` and the build fails. The icon is embedded with MinGW's
   `x86_64-w64-mingw32-windres`, which comes with the cross compiler. In the nix shell, a
   `rust-lld: … libpthread.a … is neither ET_REL nor LLVM bitcode` warning while linking
   the build script is harmless: the Linux side sees the Windows pthreads library and skips it.

4. The program is `target/x86_64-pc-windows-gnu/release/karvus.exe`. For a quick check
   without Windows, [Wine](https://www.winehq.org) runs the command-line tools:
   `wine target/x86_64-pc-windows-gnu/release/karvus.exe --info some.wav`. Check the GUI,
   audio and plugins on real Windows.

## After building

```sh
git clone https://github.com/ctgsr/Karvus && cd Karvus     # if you haven't yet
cargo build --release
./target/release/karvus [sample.wav | song.karvus]
cargo test --release                                       # optional: run the tests
```

`target/release/karvus` (`karvus.exe` on Windows) is the whole program. You can copy it
anywhere, for example to `~/.local/bin`.

On Linux, `karvus --install-desktop` adds Karvus to the app menu: it writes
`~/.local/share/applications/karvus.desktop` (launching the program you ran it from) and
the icon. Wayland desktops take a window's icon from that entry, so this also gives the
window its icon there. Run it again after moving the program; `--uninstall-desktop`
removes the files. On Windows the icon is built into `karvus.exe`.

The About window (click KARVUS in the top-left corner) shows the commit the binary was built
from, read with `git` at build time. Building from a source archive without `.git`, set
`KARVUS_COMMIT` (and optionally `KARVUS_COMMIT_DATE`) to fill it in; otherwise it says "unknown".

To update:

```sh
git pull
cargo build --release
```

## Audio to MIDI helper (optional)

**Convert to MIDI** with the MuScriptor models runs a separate helper, `karvus-muscriptor`.
The built-in Melody engine works without it. The nix shell builds the helper. Elsewhere,
build it with CMake (3.24+), Ninja and a C++23 compiler. For the GPU backend, you also need
the Vulkan headers and `glslc` (shaderc).

```sh
git clone https://github.com/DamRsn/muscriptor.cpp ../muscriptor.cpp
cmake -S tools/muscriptor -B build-muscriptor -G Ninja -DCMAKE_BUILD_TYPE=Release \
      -DMUSCRIPTOR_SOURCE_DIR=$PWD/../muscriptor.cpp
cmake --build build-muscriptor
cp build-muscriptor/karvus-muscriptor target/release/
```

`tools/muscriptor/default.nix` pins the muscriptor.cpp and ggml commits that are known to
work; check those out for the same results. Karvus looks for the helper:

- in Settings
- in `KARVUS_MUSCRIPTOR`
- next to the `karvus` binary
- on the `PATH`

The models download from inside the app.

## Troubleshooting

| Problem | Fix |
|---|---|
| `package … requires rustc 1.96` or `rust-version` errors | Your Rust is too old: `rustup update`, and make sure `rustc --version` is the rustup one (`which rustc`). |
| `The system library 'alsa' required by crate 'alsa-sys' was not found` | Install the ALSA development package and `pkg-config` (see your distribution above). |
| `linker 'cc' not found` | Install a C compiler (`build-essential`, `gcc`, `base-devel`). |
| Windows: `link.exe not found` | Install the Visual Studio C++ build tools (step 1). |
| "ffmpeg not found", or video doesn't load | Install ffmpeg, or set `KARVUS_FFMPEG_DIR` to the folder with `ffmpeg` and `ffprobe`. |
| MP4 render fails, WebM works | Your ffmpeg has no H.264 / H.265 encoder: see Fedora / openSUSE above. |
| Rubber Band panel says the library isn't installed | Install Rubber Band 3.0+, or set `KARVUS_RUBBERBAND` to the library file. |
| Open / Save dialogs don't appear (Linux) | Install `xdg-desktop-portal` and a backend (see [above](#what-the-desktop-has-to-provide)). |
| No sound | Karvus plays through the system's default output device: ALSA (through PipeWire or PulseAudio) on Linux, WASAPI on Windows. Change the default in your system's sound settings, then press **Reconnect audio device** in Settings (Ctrl+,). |
