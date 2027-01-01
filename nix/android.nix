# Shell for the Android build (android/build.sh uses it).  By hand:  nix-shell nix/android.nix
# It fetches Google's NDK, build tools and platform: using them means accepting the Android SDK
# licence (https://developer.android.com/studio/terms).
{ pkgs ? import <nixpkgs> {} }:
let
  from = name: sha1: pkgs.fetchurl { url = "https://dl.google.com/android/repository/${name}"; inherit sha1; };
  # one archive of the SDK, unpacked, its programs made to run on NixOS
  part = name: src: more: pkgs.stdenv.mkDerivation ({
    inherit name src;
    nativeBuildInputs = with pkgs; [ unzip autoPatchelfHook ];
    buildInputs = with pkgs; [ stdenv.cc.cc.lib zlib ];
    # (debuggers and tools for other things than building want more)
    autoPatchelfIgnoreMissingDeps = [ "*" ];
    dontConfigure = true;
    dontBuild = true;
    dontStrip = true;
    installPhase = "cp -r . $out";
  } // more);
  # patching only what runs here: the NDK holds libraries for phones, too
  ndk = part "karvus-android-ndk-r29" (from "android-ndk-r29-linux.zip" "87e2bb7e9be5d6a1c6cdf5ec40dd4e0c6d07c30b") {
    dontAutoPatchelf = true;
    postFixup = ''
      patchShebangs $out/toolchains/llvm/prebuilt/linux-x86_64/bin
      addAutoPatchelfSearchPath $out/toolchains/llvm/prebuilt/linux-x86_64/lib
      autoPatchelf --no-recurse $out/toolchains/llvm/prebuilt/linux-x86_64/bin
      autoPatchelf --no-recurse $out/toolchains/llvm/prebuilt/linux-x86_64/lib
    '';
  };
  tools = part "karvus-android-build-tools-37" (from "build-tools_r37_linux.zip" "70954e99f4c3d9d46ee70fa32624672fe7cd6ebe") {
    postInstall = "rm -rf $out/renderscript";
  };
  jar = part "karvus-android-platform-36" (from "platform-36_r02.zip" "2c1a80dd4d9f7d0e6dd336ec603d9b5c55a6f576") {
    dontAutoPatchelf = true;
    installPhase = "mkdir $out; cp android.jar $out";
  };
  ffmpeg = arch: import ./android-ffmpeg.nix { inherit pkgs ndk arch; };
in pkgs.mkShell {
  passthru = { arm64 = ffmpeg "aarch64"; x86_64 = ffmpeg "x86_64"; };
  nativeBuildInputs = with pkgs; [ rustup pkg-config cmake ninja python3 zip jdk21_headless android-tools ];
  ANDROID_NDK_ROOT = "${ndk}";
  KARVUS_BUILD_TOOLS = "${tools}";
  KARVUS_ANDROID_JAR = "${jar}/android.jar";
}
