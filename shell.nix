# Dev shell for Karvus.  Usage:  nix-shell   (then)  cargo run --release
{ pkgs ? import <nixpkgs> {} }:
let
  runtimeLibs = with pkgs; [
    alsa-lib libGL libxkbcommon wayland vulkan-loader rubberband
    libx11 libxcursor libxrandr libxi libxcb
    # dlopen()ed by hosted plugins (JUCE, DPF, ...) for their editor windows
    libxext libxinerama libxrender libxfixes freetype fontconfig curl
  ];
in pkgs.mkShell {
  # ffmpeg / ffprobe decode and encode video (baked into the binary by build.rs)
  nativeBuildInputs = [ pkgs.pkg-config pkgs.ffmpeg ];
  buildInputs = runtimeLibs;
  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
  KARVUS_RPATH = pkgs.lib.makeLibraryPath runtimeLibs;
  KARVUS_FFMPEG_DIR = "${pkgs.ffmpeg}/bin";
}
