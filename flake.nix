{
  description = "Karvus, a sample editor and DAW for YTPMV work";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # The newest release. The Build workflow moves this on after each one.
    karvus-release = {
      url = "github:ctgsr/Karvus/v1.1.0";
      flake = false;
    };
  };

  outputs = { self, nixpkgs, karvus-release }:
    let
      system = "x86_64-linux";
      pkgs = nixpkgs.legacyPackages.${system};
      # 20261225131510 -> 2026-12-25
      day = t: "${builtins.substring 0 4 t}-${builtins.substring 4 2 t}-${builtins.substring 6 2 t}";
      build = from: unstable: import ./nix/package.nix {
        inherit pkgs unstable;
        src = from.outPath;
        rev = if from ? rev then builtins.substring 0 10 from.rev else from.dirtyShortRev or "";
        date = day from.lastModifiedDate;
      };
      latest = build self true;
    in
    {
      packages.${system} = {
        # the commit this flake is taken from: the newest one on main, unless another is named
        inherit latest;
        default = latest;
        release = build karvus-release false;
      };
    };
}
