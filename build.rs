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
    build_info();
    windows_icon();
}

/// The icon Explorer shows for karvus.exe (assets/karvus.ico, made from karvus-icon.svg).
/// Uses rc.exe from the Windows SDK, or MinGW's windres when cross-compiling.
fn windows_icon() {
    println!("cargo:rerun-if-changed=assets/karvus.rc");
    println!("cargo:rerun-if-changed=assets/karvus.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if let Err(e) = embed_resource::compile("assets/karvus.rc", embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=karvus.exe gets no icon: {e}");
    }
}

/// The commit Karvus is built from, for the About window (src/ui/about.rs). Builds outside
/// a git checkout (a source tarball) can set KARVUS_COMMIT / KARVUS_COMMIT_DATE instead.
fn build_info() {
    println!("cargo:rerun-if-env-changed=KARVUS_COMMIT");
    println!("cargo:rerun-if-env-changed=KARVUS_COMMIT_DATE");
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let (commit, date, dirty) = match std::env::var("KARVUS_COMMIT").ok().filter(|c| !c.is_empty()) {
        Some(c) => (c, std::env::var("KARVUS_COMMIT_DATE").unwrap_or_default(), false),
        None => (
            git(&["rev-parse", "--short=10", "HEAD"]).unwrap_or_default(),
            git(&["log", "-1", "--format=%cs"]).unwrap_or_default(),
            // changes to tracked files: the binary isn't exactly that commit
            git(&["status", "--porcelain", "--untracked-files=no"]).map(|s| !s.is_empty()).unwrap_or(false),
        ),
    };
    // rebuild the info when the commit or the working tree changes
    if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
        for f in ["HEAD", "index", "packed-refs", "refs/heads"] {
            println!("cargo:rerun-if-changed={dir}/{f}");
        }
        for f in ["src", "build.rs", "Cargo.toml", "Cargo.lock"] {
            println!("cargo:rerun-if-changed={f}");
        }
    }
    println!("cargo:rustc-env=KARVUS_COMMIT={commit}");
    println!("cargo:rustc-env=KARVUS_COMMIT_DATE={date}");
    println!("cargo:rustc-env=KARVUS_DIRTY={}", if dirty { "1" } else { "" });
    println!("cargo:rustc-env=KARVUS_TARGET={}", std::env::var("TARGET").unwrap_or_default());
    println!("cargo:rustc-env=KARVUS_PROFILE={}", std::env::var("PROFILE").unwrap_or_default());
}
