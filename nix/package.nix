# Karvus as a Nix package. flake.nix calls it for the newest commit and for the newest release:
# `src` is the source tree to build, `rev` and `date` (YYYY-MM-DD) are what About shows.
{ pkgs, src, rev, date, unstable ? false }:
let
  inherit (pkgs) lib;
  runtimeLibs = import ./runtime-libs.nix pkgs;
  muscriptorSources = import "${src}/tools/muscriptor/sources.nix" { inherit pkgs; };
  version = (lib.importTOML "${src}/Cargo.toml").package.version;

  # EffectCraft's text crate reads fonts from its repository's assets folder, and Nix vendors
  # the crates alone: the repository at the commit Cargo.lock has
  effectcraft =
    let
      crate = lib.findFirst (p: p.name == "effectcraft-text") (throw "effectcraft-text isn't in Cargo.lock")
        (lib.importTOML "${src}/Cargo.lock").package;
      # git+https://…?rev=COMMIT#COMMIT
      parts = builtins.match "git\\+([^?#]+)[^#]*#([0-9a-f]+)" crate.source;
    in
    builtins.fetchGit {
      url = builtins.elemAt parts 0;
      rev = builtins.elemAt parts 1;
      allRefs = true;
    };
in
pkgs.rustPlatform.buildRustPackage {
  pname = "karvus";
  version = version + lib.optionalString unstable "-unstable-${date}";
  inherit src;

  # From Cargo.lock itself, without a hash of all crates to keep in step: every commit builds.
  cargoLock = {
    lockFile = "${src}/Cargo.lock";
    allowBuiltinFetchGit = true;
  };

  nativeBuildInputs = with pkgs; [ pkg-config cmake ninja shaderc python3 llvm ];
  buildInputs = runtimeLibs ++ [ pkgs.vulkan-headers pkgs.spirv-headers pkgs.libjack2 ];
  # build.rs runs CMake for MuScriptor; the package itself is built by cargo
  dontUseCmakeConfigure = true;
  dontUseNinjaBuild = true;
  dontUseNinjaInstall = true;
  dontUseNinjaCheck = true;

  env = {
    KARVUS_RPATH = lib.makeLibraryPath runtimeLibs;
    KARVUS_FFMPEG_DIR = "${pkgs.ffmpeg}/bin";
    KARVUS_MUSCRIPTOR_SRC = "${muscriptorSources.muscriptor}";
    KARVUS_GGML_SRC = "${muscriptorSources.ggml}";
    # fail instead of quietly building without audio to MIDI
    KARVUS_REQUIRE_MUSCRIPTOR = "1";
    KARVUS_COMMIT = rev;
    KARVUS_COMMIT_DATE = date;
  };

  # nixpkgs asks for its own AWS-LC (TLS); build the one the crate brings, as cargo does elsewhere
  preBuild = ''
    export AWS_LC_SYS_USE_SYSTEM=0
    # where ../../../assets leads to from a vendored crate's src
    ln -s ${effectcraft}/assets "$NIX_BUILD_TOP/assets"
  '';

  # without the Vulkan or SPIR-V headers MuScriptor is quietly built for the CPU only
  postBuild = ''
    grep -rq "MUSCRIPTOR_VULKAN:BOOL=ON" --include=CMakeCache.txt target || {
      echo "MuScriptor was built without its GPU backend"
      exit 1
    }
  '';

  # GitHub runs the tests for every commit
  doCheck = false;
  # keep the whole RPATH: most of these libraries are only loaded at run time
  dontPatchELF = true;

  # The app menu entry and icons, as Karvus writes them itself
  postInstall = ''
    XDG_DATA_HOME=$out/share HOME=$TMPDIR $out/bin/karvus --install-desktop
    sed -i 's|^Exec=.*|Exec=karvus %f|' $out/share/applications/karvus.desktop
    install -Dm644 LICENSE -t $out/share/licenses/karvus
  '';

  meta = {
    description = "Sample editor and DAW for YTPMV work";
    homepage = "https://github.com/ctgsr/Karvus";
    license = lib.licenses.agpl3Plus;
    mainProgram = "karvus";
    platforms = [ "x86_64-linux" ];
  };
}
