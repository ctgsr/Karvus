#!/usr/bin/env bash
# Builds the Android app:  android/build.sh [arm64|x86_64|all] [OUT.apk]
# (x86_64 is for the emulator.) With Nix it fetches its tools by itself (nix/android.nix, which
# accepts the Android SDK licence); else set ANDROID_NDK_ROOT, KARVUS_BUILD_TOOLS (the SDK's
# build-tools/VERSION folder) and KARVUS_ANDROID_JAR (platforms/android-36/android.jar).
# KARVUS_ANDROID_PROGRAMS: a folder with arm64-v8a/libffmpeg.so and libffprobe.so (Nix builds them).
# Signed with KARVUS_KEYSTORE (password in KARVUS_KEYSTORE_PASS), or a key for trying it out;
# KARVUS_UNSIGNED=1 leaves that to someone else (GitHub's builds sign where nothing is compiled).
set -euo pipefail
cd "$(dirname "$0")/.."
# (GitHub's machines have an NDK of their own, and none of the rest)
if [ -z "${ANDROID_NDK_ROOT:-}" ] || [ -z "${KARVUS_BUILD_TOOLS:-}" ] || [ -z "${KARVUS_ANDROID_JAR:-}" ]; then
    exec nix-shell nix/android.nix --run "$(printf '%q ' android/build.sh "$@")"
fi
API=29
case "${1:-arm64}" in
    arm64) archs=(aarch64) ;;
    x86_64) archs=(x86_64) ;;
    all) archs=(aarch64 x86_64) ;;
    *) echo "arm64, x86_64 or all" >&2; exit 1 ;;
esac
out=target/android
apk=${2:-$out/karvus.apk}
bin=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin
work=$out/apk
rm -rf "$work"
mkdir -p "$work/lib" "$work/classes"

for a in "${archs[@]}"; do
    t=$a-linux-android
    u=${t//-/_}
    export "CC_$u=$bin/$t$API-clang" "CXX_$u=$bin/$t$API-clang++" "AR_$u=$bin/llvm-ar" "RANLIB_$u=$bin/llvm-ranlib"
    export "CARGO_TARGET_${u^^}_LINKER=$bin/$t$API-clang"
    # (16 KB pages: phones since Android 15 may have them. no-undefined: a function that Android
    # doesn't have is an error here, not a crash at the start)
    # (the paths of sources end up in the program: without the name of whoever builds it)
    export "CARGO_TARGET_${u^^}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,--no-undefined --remap-path-prefix=$HOME=~"
    export "CFLAGS_$u=-ffile-prefix-map=$HOME=~" "CXXFLAGS_$u=-ffile-prefix-map=$HOME=~"
    KARVUS_RPATH='' KARVUS_FFMPEG_DIR='' cargo rustc --release --lib --crate-type cdylib --no-default-features --target "$t"
    abi=$([ "$a" = aarch64 ] && echo arm64-v8a || echo x86_64)
    mkdir -p "$work/lib/$abi"
    "$bin/llvm-strip" -o "$work/lib/$abi/libkarvus.so" "target/$t/release/libkarvus.so"
    if grep -qaF "$HOME/" "$work/lib/$abi/libkarvus.so"; then echo "$HOME is named in libkarvus.so" >&2; exit 1; fi
    # programs it runs (ffmpeg…): Android only starts files that are packed as libraries
    programs=${KARVUS_ANDROID_PROGRAMS:+$KARVUS_ANDROID_PROGRAMS/$abi}
    if [ -z "$programs" ] && command -v nix-build >/dev/null; then
        # (built once, a quarter of an hour; its own shell's variables would get in the way)
        programs=$(nix-build --no-out-link nix/android.nix -A "$([ "$a" = aarch64 ] && echo arm64 || echo x86_64)")
    fi
    if [ -n "$programs" ]; then install -m 755 "$programs"/lib*.so "$work/lib/$abi/"; else echo "no ffmpeg: the app can't open videos (KARVUS_ANDROID_PROGRAMS)" >&2; fi
done

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
IFS=. read -r x y z <<<"$version"
"$KARVUS_BUILD_TOOLS/aapt2" compile --dir android/res -o "$work/res.zip"
"$KARVUS_BUILD_TOOLS/aapt2" link -o "$work/base.apk" -I "$KARVUS_ANDROID_JAR" --manifest android/AndroidManifest.xml \
    --min-sdk-version $API --target-sdk-version 36 --version-name "$version" --version-code $((x * 10000 + y * 100 + z)) "$work/res.zip"
find android/java -name '*.java' -print0 | xargs -0 javac -nowarn --release 17 -classpath "$KARVUS_ANDROID_JAR" -d "$work/classes"
find "$work/classes" -name '*.class' -print0 | xargs -0 "$KARVUS_BUILD_TOOLS/d8" --release --min-api $API --lib "$KARVUS_ANDROID_JAR" --output "$work"
(cd "$work" && zip -qr base.apk classes.dex lib)
"$KARVUS_BUILD_TOOLS/zipalign" -f -P 16 4 "$work/base.apk" "$work/aligned.apk"

if [ -n "${KARVUS_UNSIGNED:-}" ]; then
    cp "$work/aligned.apk" "$apk"
    echo "$apk, not signed ($(du -h "$apk" | cut -f1))"
    exit
fi

# a key for trying it out stays the same, so that a new build installs over the old one
key=${KARVUS_KEYSTORE:-$out/debug.keystore}
pass=${KARVUS_KEYSTORE_PASS:-karvus}
if [ ! -f "$key" ]; then
    keytool -genkeypair -keystore "$key" -storepass "$pass" -keypass "$pass" -alias karvus -keyalg RSA -keysize 2048 -validity 10000 -dname CN=Karvus >/dev/null 2>&1
fi
KS_PASS=$pass "$KARVUS_BUILD_TOOLS/apksigner" sign --ks "$key" --ks-pass env:KS_PASS --out "$apk" "$work/aligned.apk"
echo "$apk ($(du -h "$apk" | cut -f1))"
