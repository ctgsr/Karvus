# Dev shell for Karvus.  Usage:  nix-shell   (then)  cargo run --release
{ pkgs ? import <nixpkgs> {} }:
let
  runtimeLibs = import ./nix/runtime-libs.nix pkgs;
  # sources of the MuScriptor helper ("Convert to MIDI"), which build.rs builds with CMake
  muscriptorSources = import ./tools/muscriptor/sources.nix { inherit pkgs; };
in pkgs.mkShell {
  # ffmpeg / ffprobe decode and encode video (baked into the binary by build.rs)
  # cmake ... llvm build the MuScriptor helper (CPU and Vulkan backends; libvulkan is loaded at run time)
  # rustup installs the toolchain in rust-toolchain.toml (and build.sh the Windows target)
  nativeBuildInputs = with pkgs; [ rustup pkg-config ffmpeg cmake ninja shaderc python3 llvm ];
  # libjack2: jack.pc for the JACK backend's build check (nothing is linked against it)
  buildInputs = runtimeLibs ++ [ pkgs.vulkan-headers pkgs.libjack2 ];
  LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
  KARVUS_RPATH = pkgs.lib.makeLibraryPath runtimeLibs;
  KARVUS_FFMPEG_DIR = "${pkgs.ffmpeg}/bin";
  KARVUS_MUSCRIPTOR_SRC = "${muscriptorSources.muscriptor}";
  KARVUS_GGML_SRC = "${muscriptorSources.ggml}";
}
