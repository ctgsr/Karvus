// - Links librubberband (found through pkg-config).
// - On NixOS the GUI/audio libraries (libxkbcommon, libGL, wayland, X11, ALSA) are
//   dlopen()ed at runtime and are not on any default search path. When building inside
//   `nix-shell` we bake their directories into the binary (DT_RPATH, which also applies
//   to dlopen) so `./target/release/karvus` runs without the shell.
fn main() {
    println!("cargo:rerun-if-env-changed=KARVUS_RPATH");
    println!("cargo:rerun-if-env-changed=LD_LIBRARY_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=KARVUS_FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=KARVUS_MUSCRIPTOR");
    // the MuScriptor helper from the nix shell (src/models.rs also looks next to the binary and on PATH)
    println!("cargo:rustc-env=KARVUS_MUSCRIPTOR={}", std::env::var("KARVUS_MUSCRIPTOR").unwrap_or_default());
    // ffmpeg / ffprobe from the nix shell (src/video/mod.rs falls back to PATH)
    println!("cargo:rustc-env=KARVUS_FFMPEG_DIR={}", std::env::var("KARVUS_FFMPEG_DIR").unwrap_or_default());
    if let Ok(out) = std::process::Command::new("pkg-config").args(["--libs-only-L", "rubberband"]).output() {
        for tok in String::from_utf8_lossy(&out.stdout).split_whitespace() {
            if let Some(dir) = tok.strip_prefix("-L") {
                println!("cargo:rustc-link-search=native={dir}");
            }
        }
    }
    println!("cargo:rustc-link-lib=dylib=rubberband");
    let paths = std::env::var("KARVUS_RPATH").or_else(|_| std::env::var("LD_LIBRARY_PATH")).unwrap_or_default();
    let dirs: Vec<&str> = paths.split(':').filter(|p| p.starts_with("/nix/store/")).collect();
    // also exported to the program: plugins with their own RUNPATH ignore our RPATH when
    // they dlopen() X11 helpers, so main() puts these on LD_LIBRARY_PATH (see main.rs)
    println!("cargo:rustc-env=KARVUS_LIB_DIRS={}", dirs.join(":"));
    if !dirs.is_empty() {
        println!("cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags,-rpath,{}", dirs.join(":"));
    }
}
