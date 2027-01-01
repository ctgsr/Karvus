# Building Karvus

Karvus builds with plain `cargo` on Linux and Windows. It needs **Rust 1.96 or newer**:
install Rust with [rustup](https://rustup.rs), because distribution packages are often
older.

To **build** Karvus you need:

- Rust (with rustup)
- a C and C++20 compiler (the WORLD vocoder, the JSFX engine in `third_party/ysfx` and Signalsmith Stretch and Bungee in `third_party` are compiled from source)
- on Linux: `pkg-config`, the ALSA headers (audio and MIDI input) and the JACK headers (`jack.pc`: only checked for, nothing is linked; build with `--no-default-features` to leave the JACK backend out)

To **run** it, you can also install:

- **ffmpeg** (and `ffprobe`): needed for anything with video, and for MP3 / Ogg / Opus / FLAC renders. Karvus runs it as a program, so it is found on the `PATH` or in `KARVUS_FFMPEG_DIR`.
- **JACK** (optional, Linux): JACK itself or PipeWire's JACK (`pipewire-jack`). Karvus loads `libjack` when you pick the JACK backend in Settings > Audio; without it only ALSA is offered.
- **Rubber Band 3.0 or newer** (optional): Karvus loads it when it starts. Without it, the Rubber Band choices use Karvus's own phase vocoder (stretching) and spectral shifter (pitch), and their panel says so. `KARVUS_RUBBERBAND=/path/to/library` picks a specific file.

The build takes a few minutes the first time. Always build with `--release`: the DSP is
far too slow in a debug build.

**`./build.sh`** does it all in one go once the tools below are installed: the Linux build
and a Windows build cross-compiled with MinGW (`./build.sh linux` or `./build.sh windows`
for one). It uses the nix shells on NixOS (or inside a nix shell) and the system's tools
elsewhere (`--nix` / `--no-nix` to choose), checks for what's missing and says what to
install. In Git Bash on Windows it makes the native Windows build.

- [Debian, Ubuntu, Linux Mint, Pop!_OS](#debian-ubuntu-linux-mint-pop_os)
- [Fedora](#fedora)
- [Arch, Manjaro, EndeavourOS](#arch-manjaro-endeavouros)
- [openSUSE](#opensuse)
- [NixOS / nix](#nixos--nix)
- [Other Linux distributions](#other-linux-distributions)
- [Windows](#windows)
- [Windows build from Linux](#windows-build-from-linux)
- [After building](#after-building)
- [Audio to MIDI (MuScriptor)](#audio-to-midi-muscriptor)
- [Troubleshooting](#troubleshooting)

## Rust

On any Linux:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
rustc --version        # 1.96 or newer; `rustup update` if not
```

`rust-toolchain.toml` asks rustup for the stable toolchain, which it installs by itself
the first time if it's missing.

## Debian, Ubuntu, Linux Mint, Pop!_OS

```sh
sudo apt install build-essential pkg-config libasound2-dev libjack-jackd2-dev git curl
sudo apt install ffmpeg librubberband-dev        # to run: video, and Rubber Band
```

`librubberband-dev` pulls in the library under whatever name your release uses
(`librubberband2`, `librubberband3`). Releases with Rubber Band older than 3.0 (such as Ubuntu
22.04) fall back to Karvus's own algorithms.

Then [get Rust](#rust) and [build](#after-building).

## Fedora

```sh
sudo dnf install gcc gcc-c++ pkgconf-pkg-config alsa-lib-devel pipewire-jack-audio-connection-kit-devel git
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
sudo pacman -S --needed base-devel alsa-lib pipewire-jack git ffmpeg rubberband
```

Arch's `rust` package is usually recent enough, but `rustup` (also in the repositories) is the
safer choice: `sudo pacman -S rustup && rustup default stable`. Then [build](#after-building).

## openSUSE

```sh
sudo zypper install gcc gcc-c++ pkgconf alsa-devel libjack-devel git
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

The shell provides Rust (through rustup, which downloads the stable toolchain into
`~/.rustup` on the first build), ALSA, JACK (PipeWire's), X11 / Wayland, GL, Rubber Band and ffmpeg. Their paths
are baked into the binary, so afterwards `./target/release/karvus` runs without the shell.
It also provides CMake, the Vulkan headers and the pinned sources that MuScriptor (audio to
MIDI) is built from, so it's built into Karvus without a download.

### As a package (flakes)

`flake.nix` has two packages for x86-64 Linux, both with ffmpeg, Rubber Band and the app menu entry:

| Package | What it builds |
|---|---|
| `latest` (also `default`) | the commit the flake is taken from: the newest on `main` |
| `release` | the newest release |

```sh
nix run github:ctgsr/Karvus                  # the newest commit
nix run github:ctgsr/Karvus#release          # the newest release
nix run github:ctgsr/Karvus/COMMIT           # one commit (any since flake.nix came)
nix profile install github:ctgsr/Karvus#release
```

(Without flakes turned on, add `--extra-experimental-features 'nix-command flakes'`. Nix looks
for new commits once an hour; `--refresh` looks now.)

In a NixOS or Home Manager flake, add the input and pick a package:

```nix
{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.karvus.url = "github:ctgsr/Karvus";

  outputs = { nixpkgs, karvus, ... }: {
    nixosConfigurations.HOSTNAME = nixpkgs.lib.nixosSystem {
      modules = [
        ./configuration.nix
        { environment.systemPackages = [ karvus.packages.x86_64-linux.release ]; }  # or .latest
      ];
    };
  };
}
```

It stays at the version in your `flake.lock` until `nix flake update karvus`. Karvus brings its own
nixpkgs; with `inputs.karvus.inputs.nixpkgs.follows = "nixpkgs"` it uses yours, which then
needs Rust 1.96 or newer. There are no ready-made builds for Nix, so your computer compiles
Karvus at every update.

## Other Linux distributions

Install the equivalents of:

- **Build:** a C and C++ compiler (gcc and g++, or clang), `pkg-config` (or `pkgconf`), the ALSA development files (`alsa-lib-devel`, `alsa-devel`, `libasound2-dev`…), the JACK development files (`jack.pc`; or build with `--no-default-features`) and git. The first build fetches the EffectCraft crates (video effects, motion tracking) from GitHub at a pinned commit; after that it works offline.
- **Run:** ffmpeg, and optionally Rubber Band 3.0+.
- **Optional, for audio to MIDI:** CMake and a C++23 compiler, see [below](#audio-to-midi-muscriptor).

Then [get Rust](#rust) and [build](#after-building).

### What the desktop has to provide

Karvus loads these when it starts. Any desktop install already has them; on a minimal
system, install them if the window doesn't open:

- the X11 libraries (`libX11`, `libXcursor`, `libXrandr`, `libXi`) or Wayland (`libwayland-client`)
- `libxkbcommon`
- OpenGL (Mesa) or Vulkan (the video is composited on the GPU through Vulkan or OpenGL; without a working driver it is drawn on the CPU)

File dialogs go through the **XDG desktop portal**. GNOME and KDE ship one. On a bare
window manager (sway, i3, niri, Hyprland…), install `xdg-desktop-portal` with a backend
such as `xdg-desktop-portal-gtk`. Karvus reaches the portal through `libdbus-1` (loaded at
run time; every desktop has it).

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

4. Optional, **audio to MIDI**: see [below](#audio-to-midi-muscriptor) (the build tools from step 1 include CMake).
5. Optional, **Rubber Band**: put `rubberband.dll` next to `karvus.exe` or on the `PATH`, or point `KARVUS_RUBBERBAND` at it. You can build it with [vcpkg](https://vcpkg.io): `vcpkg install rubberband:x64-windows`.

Settings and data go to `%APPDATA%\karvus`, caches to `%LOCALAPPDATA%\karvus`. The README calls these `~/.config/karvus`, `~/.local/share/karvus` and `~/.cache/karvus`. Plugins are
found in `C:\Program Files\Common Files\VST3` and `\CLAP`, `C:\Program Files\VSTPlugins`,
`C:\Program Files\Steinberg\VSTPlugins` and `C:\Program Files\Common Files\VST2`, plus
`VST_PATH`, `VST3_PATH` and `CLAP_PATH`.

## Windows build from Linux

You can cross-compile a Windows `karvus.exe` on Linux with the MinGW toolchain
(the `x86_64-pc-windows-gnu` target). The result needs no extra DLLs: copy the `.exe` to
a Windows PC with ffmpeg installed (see [Windows](#windows), step 2). With CMake installed,
MuScriptor (audio to MIDI) is built in too, for the CPU: MinGW can't delay-load Vulkan, so
the GPU backend is only in native Windows builds.

`./build.sh windows` does the steps below (the rust target, the MinGW variables, the nix
shell). By hand:

1. Add the Rust target:

   ```sh
   rustup target add x86_64-pc-windows-gnu
   ```

2. Install the MinGW-w64 cross compiler:

   | system | package |
   |---|---|
   | Debian, Ubuntu | `sudo apt install gcc-mingw-w64-x86-64 g++-mingw-w64-x86-64` |
   | Fedora | `sudo dnf install mingw64-gcc mingw64-gcc-c++ mingw64-winpthreads-static` |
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
   nix-shell -p pkgsCross.mingw-msvcrt-x86_64.stdenv.cc pkgsCross.mingw-msvcrt-x86_64.windows.pthreads \
     pkgsCross.mingw-msvcrt-x86_64.windows.mcfgthreads cmake ninja --run '
     export KARVUS_MUSCRIPTOR_SRC=$(nix-build tools/muscriptor/sources.nix -A muscriptor --no-out-link)
     export KARVUS_GGML_SRC=$(nix-build tools/muscriptor/sources.nix -A ggml --no-out-link)
     export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
     export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
     cargo build --release --target x86_64-pc-windows-gnu'
   ```

   The `CC_…` variables matter: without them, C dependencies (`aws-lc-sys`) are compiled
   with the Linux `gcc` and the build fails. MuScriptor is compiled with `CXX_…` and its
   C++ runtime and thread library are linked in statically. The icon is embedded with MinGW's
   `x86_64-w64-mingw32-windres`, which comes with the cross compiler. In the nix shell, a
   `rust-lld: … libpthread.a … is neither ET_REL nor LLVM bitcode` warning while linking
   the build script is harmless: the Linux side sees the Windows pthreads library and skips it.

4. The program is `target/x86_64-pc-windows-gnu/release/karvus.exe`. For a quick check
   without Windows, [Wine](https://www.winehq.org) runs the command-line tools:
   `wine target/x86_64-pc-windows-gnu/release/karvus.exe --info some.wav`. Check the GUI,
   audio and plugins on real Windows.

## Android (phones and tablets)

Being made: songs, videos, renders and multiplayer are there; stem separation and MuScriptor are not. With Nix:

```sh
android/build.sh            # target/android/karvus.apk, 64-bit ARM, for Android 10 and newer
android/check.sh            # only checks that it compiles
```

The first time Nix downloads Google's SDK and NDK, whose licence you accept by that, and builds ffmpeg for
the phone (`nix/android-ffmpeg.nix`, about a quarter of an hour). Without Nix, give `KARVUS_ANDROID_PROGRAMS`
a folder with `arm64-v8a/libffmpeg.so` and `libffprobe.so` (programs under the names Android wants).
For the emulator: `android/build.sh x86_64`. Copy the APK to the
phone and open it (Android asks to allow installing from there), or `adb install target/android/karvus.apk`.
It is signed with a key made on your computer (`target/android/debug.keystore`): an APK signed with
another key only installs after the old one is removed. Projects are in `Documents/Karvus` on the phone.

The Build workflow on GitHub makes the APK, too, and puts it into releases. It signs with a key from two
secrets of the repository. Make one once (`keytool` comes with a JDK), and keep the file and its password
somewhere safe: without them no update installs over the app.

```sh
keytool -genkeypair -keystore karvus-release.keystore -alias karvus -keyalg RSA -keysize 4096 -validity 10000 -dname CN=Karvus
base64 -w0 karvus-release.keystore | gh secret set KARVUS_KEYSTORE_BASE64
gh secret set KARVUS_KEYSTORE_PASS     # asks for the password
```

Don't give that key to `android/build.sh` on your computer: the code of every crate it compiles could read it.
On GitHub a job that compiles nothing signs.

Karvus sees only that folder until you tap "Allow all files…" (in its file dialog or on the Files page) and
switch it on in Android's settings. Opening a project needs it: an XLETH, Ableton, FL Studio or Karvus
project names sounds and videos beside it, and Android's own file picker gives an app one file at a time.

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

## JSFX

The JSFX engine is always built in and needs nothing beyond the C++ compiler. With Visual
Studio's compiler, install **nasm** (`winget install NASM.NASM`) too: without it scripts are
interpreted, about four times slower, and cargo prints a warning.

## ASIO (Windows)

ASIO is built in on Windows and needs nothing extra: the SDK files are in
`third_party/asio-sys`. `cargo build --release --no-default-features --features jack` leaves it
out. To try it without a sound card that has an ASIO driver, install ASIO4ALL or FlexASIO; under
Wine, WineASIO (run it with JACK or `pw-jack`).

## Audio to MIDI (MuScriptor)

(Stem separation is built along with it, from `tools/separate` and `third_party/bsroformer`
on the same ggml, and is missing when it is.)

**Convert to MIDI** with the MuScriptor models needs
[muscriptor.cpp](https://github.com/DamRsn/muscriptor.cpp) (MIT), which `cargo build` compiles
into `karvus` (`tools/muscriptor`, through `build.rs`). Karvus runs it in a child process
of itself (`karvus --muscriptor-helper`), so a crash or a GPU driver problem can't take the
app down. The built-in Melody engine works without it.

It needs, at build time:

- **CMake 3.24+** and a **C++23 compiler** (GCC 13+, Clang 17+ or Visual Studio 2022)
- **git** and the network on the first build: CMake fetches muscriptor.cpp and ggml at pinned
  commits (the nix shell passes them in instead)
- optional, for the GPU (Vulkan) backend: the Vulkan headers, `glslc` (shaderc) and the
  SPIR-V headers.
  Without them it runs on the CPU. On Windows, Vulkan also needs a Visual Studio developer
  prompt (or `CC` / `CXX` set)
- optional, faster CPU code: `llvm-objcopy` and the other LLVM tools, which let it build
  for several CPU generations and pick the best one when it runs

| system | packages |
|---|---|
| Debian, Ubuntu | `sudo apt install cmake g++ libvulkan-dev glslc spirv-headers` |
| Fedora | `sudo dnf install cmake gcc-c++ vulkan-headers glslc spirv-headers-devel` |
| Arch | `sudo pacman -S cmake vulkan-headers shaderc spirv-headers` |
| openSUSE | `sudo zypper install cmake gcc-c++ vulkan-devel shaderc spirv-headers` |
| Windows | CMake comes with the Visual Studio C++ build tools; the [Vulkan SDK](https://vulkan.lunarg.com) for the GPU |

The first build takes a few minutes longer; later ones reuse it. If something is missing,
Karvus still builds, with a cargo warning that names the log, and the Convert to MIDI
window says MuScriptor isn't there. `KARVUS_NO_MUSCRIPTOR=1 cargo build --release` leaves it
out on purpose. A Windows build cross-compiled from Linux has it for the CPU only ([above](#windows-build-from-linux)).

A standalone `karvus-muscriptor` program can still be built from `tools/muscriptor`
(`cmake -S tools/muscriptor -B build-muscriptor && cmake --build build-muscriptor`) and
chosen in Settings, or set in `KARVUS_MUSCRIPTOR`. Then Karvus uses it instead of its own.

The models download from inside the app.

## Troubleshooting

| Problem | Fix |
|---|---|
| `package … requires rustc 1.96` or `rust-version` errors | Your Rust is too old: `rustup update`, and make sure `rustc --version` is the rustup one (`which rustc`). |
| `The system library 'alsa' required by crate 'alsa-sys' was not found` | Install the ALSA development package and `pkg-config` (see your distribution above). |
| `jack-sys` build fails: `The system library 'jack' … was not found` | Install the JACK development package (see your distribution above), or build without the JACK backend: `cargo build --release --no-default-features`. |
| `linker 'cc' not found` | Install a C and C++ compiler (`build-essential`, `gcc gcc-c++`, `base-devel`). |
| Windows: `link.exe not found` | Install the Visual Studio C++ build tools (step 1). |
| "ffmpeg not found", or video doesn't load | Install ffmpeg, or set `KARVUS_FFMPEG_DIR` to the folder with `ffmpeg` and `ffprobe`. |
| MP4 render fails, WebM works | Your ffmpeg has no H.264 / H.265 encoder: see Fedora / openSUSE above. |
| cargo warning: `MuScriptor (Convert to MIDI) is not built in` | Install CMake and a C++23 compiler ([above](#audio-to-midi-muscriptor)); the warning names a log with CMake's output. |
| Rubber Band panel says the library isn't installed | Install Rubber Band 3.0+, or set `KARVUS_RUBBERBAND` to the library file. |
| Open / Save dialogs don't appear (Linux) | Install `xdg-desktop-portal` and a backend (see [above](#what-the-desktop-has-to-provide)). |
| No sound | Karvus plays through the device picked in **Settings > Audio** (Ctrl+,): by default the system's default output, through ALSA (PipeWire or PulseAudio behind it) on Linux and WASAPI on Windows. Pick another backend (JACK), device or buffer size there and press **Apply**. `karvus --audio-devices` lists what it finds. |
| A MIDI keyboard does nothing | Check **Settings > MIDI**: "All inputs" uses every port (`karvus --midi-inputs` lists them). Notes play the selected instrument track, or the armed ones. |
