# karvus-muscriptor, built from pinned sources (the muscriptor.cpp and ggml commits that
# NeuralNote 2.2 uses). CPU and Vulkan backends; libvulkan is loaded at run time.
{ pkgs ? import <nixpkgs> {} }:
let
  muscriptor = pkgs.fetchFromGitHub {
    owner = "DamRsn";
    repo = "muscriptor.cpp";
    rev = "6edb16425d1d6b4c2a13f062659777066a2424c9";
    sha256 = "0b8z6mljfyg8xwp4ah7qqx1hcls9py4fdwca4f7s9ig1jmsb8580";
  };
  ggml = pkgs.fetchFromGitHub {
    owner = "DamRsn";
    repo = "ggml";
    rev = "b01bbb837ebb3a211e133566324fa7631ee723de";
    sha256 = "13kqjk31lcwxkpbaw8y38iqyigl785al7k9iasn6zvvywcnm313j";
  };
in pkgs.stdenv.mkDerivation {
  pname = "karvus-muscriptor";
  version = "1";
  src = ./.;
  nativeBuildInputs = with pkgs; [ cmake ninja shaderc python3 llvm ];
  buildInputs = with pkgs; [ vulkan-headers vulkan-loader ];
  cmakeFlags = [
    "-DMUSCRIPTOR_SOURCE_DIR=${muscriptor}"
    "-DFETCHCONTENT_SOURCE_DIR_GGML=${ggml}"
    "-DFETCHCONTENT_FULLY_DISCONNECTED=ON"
    "-DMUSCRIPTOR_VULKAN=ON"
    "-DMUSCRIPTOR_CPU_VARIANTS=ON"
  ];
  # only the helper (ggml's own install rules want its static libraries)
  installPhase = ''
    mkdir -p $out/bin
    cp karvus-muscriptor $out/bin/
  '';
}
