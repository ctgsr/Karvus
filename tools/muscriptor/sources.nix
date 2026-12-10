# The sources of the MuScriptor helper, hash-checked: the muscriptor.cpp commit pinned in
# CMakeLists.txt and the ggml commit it pins. shell.nix passes them to build.rs
# (KARVUS_MUSCRIPTOR_SRC / KARVUS_GGML_SRC); build.sh builds them for the Windows cross build.
{ pkgs ? import <nixpkgs> {} }:
{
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
}
