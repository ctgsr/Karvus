#!/usr/bin/env bash
# Builds Karvus for Linux and / or Windows (release builds).
#
#   ./build.sh                 both: Linux natively, Windows cross-compiled with MinGW
#   ./build.sh linux           just Linux
#   ./build.sh windows         just Windows
#   ./build.sh --nix | --no-nix [...]   use the nix shells or the system's tools
#                              (default: nix on NixOS or inside a nix shell, else the system)
#
# On Linux, the Windows build is cross-compiled (x86_64-pc-windows-gnu); its MuScriptor runs
# on the CPU (a native Windows build can use Vulkan). On Windows (Git Bash / MSYS2), the Windows build is native
# (MSVC) and the Linux one is skipped: use WSL for that. See BUILDING.md for the details.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"

WIN_TARGET=x86_64-pc-windows-gnu
MINGW=x86_64-w64-mingw32
TARGET_DIR=${CARGO_TARGET_DIR:-target}

say()  { printf '\033[1m==> %s\033[0m\n' "$*"; }
warn() { printf '\033[33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[31merror:\033[0m %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

usage() { sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

# ---- arguments ----------------------------------------------------------------
want_linux=0 want_windows=0 nix=auto
for a in "$@"; do
    case "$a" in
        linux) want_linux=1 ;;
        windows) want_windows=1 ;;
        all) want_linux=1 want_windows=1 ;;
        --nix) nix=1 ;;
        --no-nix) nix=0 ;;
        -h|--help) usage ;;
        *) warn "unknown argument: $a"; usage 1 ;;
    esac
done
[ $want_linux = 0 ] && [ $want_windows = 0 ] && want_linux=1 want_windows=1

case "$(uname -s)" in
    Linux) host=linux ;;
    MINGW*|MSYS*|CYGWIN*) host=windows ;;
    *) die "unsupported system $(uname -s): Karvus builds on Linux and Windows" ;;
esac

if [ "$nix" = auto ]; then
    if [ $host = linux ] && { [ -e /etc/NIXOS ] || [ -n "${IN_NIX_SHELL:-}" ]; } && have nix-shell; then nix=1; else nix=0; fi
fi
[ "$nix" = 1 ] && ! have nix-shell && die "--nix: nix-shell isn't installed"

# the project's nix shell bakes Linux paths into the binary: keep them out of other builds
CLEAN_ENV=(-u KARVUS_FFMPEG_DIR -u KARVUS_RPATH -u KARVUS_MUSCRIPTOR_SRC -u KARVUS_GGML_SRC -u LD_LIBRARY_PATH)

need_cargo() {
    have cargo || die "cargo isn't installed: get Rust from https://rustup.rs (BUILDING.md, \"Rust\")"
}

# ---- Linux --------------------------------------------------------------------
build_linux() {
    say "Linux build$([ "$nix" = 1 ] && echo ' (nix shell)')"
    if [ "$nix" = 1 ]; then
        if [ -n "${IN_NIX_SHELL:-}" ] && [ -n "${KARVUS_FFMPEG_DIR:-}" ]; then
            cargo build --release || return 1    # already in the project's shell
        else
            nix-shell shell.nix --run 'cargo build --release' || return 1
        fi
    else
        need_cargo
        have cc || have gcc || have clang || die "no C compiler: install gcc or clang (BUILDING.md)"
        have pkg-config || have pkgconf || die "pkg-config isn't installed (BUILDING.md)"
        pkg-config --exists alsa 2>/dev/null || die "the ALSA development files are missing (alsa-lib-devel / libasound2-dev, BUILDING.md)"
        have cmake || warn "CMake isn't installed: building without MuScriptor (audio to MIDI)"
        local features=()
        if ! pkg-config --exists jack 2>/dev/null; then
            warn "the JACK development files are missing (libjack-jackd2-dev / pipewire-jack-audio-connection-kit-devel): building without the JACK backend"
            features=(--no-default-features)
        fi
        env "${CLEAN_ENV[@]}" cargo build --release "${features[@]}" || return 1
    fi
    linux_out=$TARGET_DIR/release/karvus
}

# ---- Windows ------------------------------------------------------------------
build_windows_native() {
    say "Windows build (native)"
    need_cargo
    cargo build --release || return 1
    windows_out=$TARGET_DIR/release/karvus.exe
}

build_windows_cross() {
    say "Windows build (cross-compiled, $WIN_TARGET)$([ "$nix" = 1 ] && echo ' (nix shell)')"
    # run where the build runs (the nix shell has its own rustup)
    local cross="
        if command -v rustup >/dev/null; then
            rustup target list --installed | grep -qx $WIN_TARGET || rustup target add $WIN_TARGET
        else
            echo 'warning: no rustup: make sure your Rust has the $WIN_TARGET standard library' >&2
        fi
        export CC_x86_64_pc_windows_gnu=$MINGW-gcc CXX_x86_64_pc_windows_gnu=$MINGW-g++
        export AR_x86_64_pc_windows_gnu=$MINGW-ar CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=$MINGW-gcc
        cargo build --release --target $WIN_TARGET"
    if [ "$nix" = 1 ]; then
        # MuScriptor's pinned, hash-checked sources (as shell.nix has them)
        local src ggml
        src=$(nix-build tools/muscriptor/sources.nix -A muscriptor --no-out-link) || return 1
        ggml=$(nix-build tools/muscriptor/sources.nix -A ggml --no-out-link) || return 1
        # the MinGW cross compiler, not the project's shell (it bakes Linux paths in)
        env "${CLEAN_ENV[@]}" KARVUS_MUSCRIPTOR_SRC="$src" KARVUS_GGML_SRC="$ggml" nix-shell \
            -p pkgsCross.mingw-msvcrt-x86_64.stdenv.cc pkgsCross.mingw-msvcrt-x86_64.windows.pthreads \
            pkgsCross.mingw-msvcrt-x86_64.windows.mcfgthreads rustup cmake ninja \
            --run "$cross" || return 1
    else
        need_cargo
        have $MINGW-gcc || die "the MinGW-w64 cross compiler ($MINGW-gcc) isn't installed:
    Debian / Ubuntu: sudo apt install gcc-mingw-w64-x86-64 g++-mingw-w64-x86-64
    Fedora:          sudo dnf install mingw64-gcc mingw64-gcc-c++ mingw64-winpthreads-static
    Arch:            sudo pacman -S mingw-w64-gcc"
        have cmake || warn "CMake isn't installed: building without MuScriptor (audio to MIDI)"
        env "${CLEAN_ENV[@]}" bash -c "set -e; $cross" || return 1
    fi
    windows_out=$TARGET_DIR/$WIN_TARGET/release/karvus.exe
}

# ---- run (the builds are called with ||, where set -e is off: they return 1 themselves) ------------------------------------------------------------------------
linux_out='' windows_out='' failed=()
if [ $want_linux = 1 ]; then
    if [ $host = linux ]; then
        build_linux || failed+=(Linux)
    else
        warn "the Linux build needs Linux: run ./build.sh linux in WSL"
    fi
fi
if [ $want_windows = 1 ]; then
    if [ $host = windows ]; then build_windows_native || failed+=(Windows); else build_windows_cross || failed+=(Windows); fi
fi

echo
[ -n "$linux_out" ] && [ -f "$linux_out" ] && say "Linux:   $linux_out"
[ -n "$windows_out" ] && [ -f "$windows_out" ] && say "Windows: $windows_out"
[ ${#failed[@]} = 0 ] || die "failed: ${failed[*]}"
