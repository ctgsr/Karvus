// Karvus needs no system libraries at build time on any OS: Rubber Band is loaded at run
// time (src/dsp/rubberband.rs) and ffmpeg is run as a program.
//
// Inside `nix-shell` (NixOS) the GUI/audio libraries (libxkbcommon, libGL, wayland, X11,
// ALSA, Rubber Band) are dlopen()ed at runtime and are not on any default search path, so
// we bake their directories into the binary (DT_RPATH, which also applies to dlopen) and
// into KARVUS_LIB_DIRS, so `./target/release/karvus` runs without the shell. Elsewhere
// both stay empty.
fn main() {
    println!("cargo:rerun-if-env-changed=KARVUS_RPATH");
    println!("cargo:rerun-if-env-changed=LD_LIBRARY_PATH");
    println!("cargo:rerun-if-env-changed=KARVUS_FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=KARVUS_MUSCRIPTOR");
    // the MuScriptor helper from the nix shell (src/models.rs also looks next to the binary and on PATH)
    println!("cargo:rustc-env=KARVUS_MUSCRIPTOR={}", std::env::var("KARVUS_MUSCRIPTOR").unwrap_or_default());
    // ffmpeg / ffprobe from the nix shell (src/video/mod.rs falls back to PATH)
    println!("cargo:rustc-env=KARVUS_FFMPEG_DIR={}", std::env::var("KARVUS_FFMPEG_DIR").unwrap_or_default());
    let linux = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
    let paths = std::env::var("KARVUS_RPATH").or_else(|_| std::env::var("LD_LIBRARY_PATH")).unwrap_or_default();
    let dirs: Vec<&str> = if linux { paths.split(':').filter(|p| p.starts_with("/nix/store/")).collect() } else { Vec::new() };
    // also exported to the program: plugins with their own RUNPATH ignore our RPATH when
    // they dlopen() X11 helpers, so main() puts these on LD_LIBRARY_PATH (see main.rs)
    println!("cargo:rustc-env=KARVUS_LIB_DIRS={}", dirs.join(":"));
    if !dirs.is_empty() {
        println!("cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags,-rpath,{}", dirs.join(":"));
    }
}
