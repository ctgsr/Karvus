#!/usr/bin/env bash
# `cargo check` (or clippy…) for Android, without packing an app:  android/check.sh [check]
set -euo pipefail
cd "$(dirname "$0")/.."
[ -n "${ANDROID_NDK_ROOT:-}" ] || exec nix-shell nix/android.nix --run "$(printf '%q ' android/check.sh "$@")"
bin=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android=$bin/aarch64-linux-android29-clang CXX_aarch64_linux_android=$bin/aarch64-linux-android29-clang++
export AR_aarch64_linux_android=$bin/llvm-ar RANLIB_aarch64_linux_android=$bin/llvm-ranlib CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$bin/aarch64-linux-android29-clang
exec cargo "${1:-check}" --release --lib --no-default-features --target aarch64-linux-android
