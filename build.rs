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
    // ffmpeg / ffprobe from the nix shell (src/video/mod.rs falls back to PATH)
    println!("cargo:rustc-env=KARVUS_FFMPEG_DIR={}", std::env::var("KARVUS_FFMPEG_DIR").unwrap_or_default());
    let linux = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux");
    let paths = std::env::var("KARVUS_RPATH").or_else(|_| std::env::var("LD_LIBRARY_PATH")).unwrap_or_default();
    let dirs: Vec<&str> = if linux { paths.split(':').filter(|p| p.starts_with("/nix/store/")).collect() } else { Vec::new() };
    // also exported to the program: plugins with their own RUNPATH ignore our RPATH when
    // they dlopen() X11 helpers, so main() puts these on LD_LIBRARY_PATH (see lib.rs)
    println!("cargo:rustc-env=KARVUS_LIB_DIRS={}", dirs.join(":"));
    if !dirs.is_empty() {
        println!("cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags,-rpath,{}", dirs.join(":"));
    }
    build_info();
    windows_icon();
    ysfx();
    signalsmith();
    bungee();
    muscriptor();
    cxx_runtime();
}

/// The JSFX runtime (third_party/ysfx, C and C++), compiled and linked into karvus
/// (src/plugins/jsfx.rs). Scripts are compiled to machine code; with MSVC that needs nasm,
/// and without it they are interpreted, about four times slower. macOS gets no `@gfx`
/// drawing (`cfg(jsfx_gfx)`): it would need SWELL's Cocoa files.
fn ysfx() {
    use std::path::{Path, PathBuf};
    println!("cargo:rustc-check-cfg=cfg(jsfx_gfx)");
    println!("cargo:rerun-if-changed=third_party/ysfx");
    let root = Path::new("third_party/ysfx");
    let wdl = root.join("thirdparty/WDL/source/WDL");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let x64 = std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64");
    // (Android has no window system SWELL could use)
    let (windows, gfx) = (os == "windows", os != "macos" && os != "android");
    if gfx {
        println!("cargo:rustc-cfg=jsfx_gfx");
    }
    let mut asm: Option<PathBuf> = None;
    if msvc && x64 {
        let obj = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("asm-nseel-x64-sse.obj");
        let made = ["nasm", r"C:\Program Files\NASM\nasm.exe"].iter().any(|n| {
            std::process::Command::new(n).args(["-f", "win64", "-o"]).arg(&obj).arg(wdl.join("eel2/asm-nseel-x64-sse.asm")).status().is_ok_and(|s| s.success())
        });
        if made {
            asm = Some(obj);
        } else {
            println!("cargo:warning=nasm isn't installed: JSFX scripts will be interpreted, which is slower");
        }
    }
    let portable = msvc && asm.is_none();
    let set = |b: &mut cc::Build| {
        b.warnings(false).opt_level(2).include(root.join("include")).include(root.join("sources")).include(root.join("thirdparty/WDL/source"));
        b.include(root.join("thirdparty/dr_libs")).include(root.join("thirdparty/stb"));
        b.define("WDL_FFT_REALSIZE", "8").define("WDL_LINEPARSE_ATOF", "ysfx_wdl_atof").define("NSEEL_ATOF", "ysfx_wdl_atof").define("YSFX_API", "");
        if portable {
            b.define("EEL_TARGET_PORTABLE", None);
        }
        if gfx {
            if os != "windows" {
                b.define("SWELL_LICE_GDI", None);
            }
        } else {
            b.define("YSFX_NO_GFX", None);
        }
        if windows {
            b.define("NOMINMAX", None).define("YSFX_NO_FTS", None).define("_USE_MATH_DEFINES", None);
            b.define("_CRT_SECURE_NO_WARNINGS", None).define("_CRT_NONSTDC_NO_WARNINGS", None);
        } else {
            b.define("_FILE_OFFSET_BITS", "64");
        }
        // (WDL wants a signed char, which ARM doesn't have by default)
        b.flag_if_supported("-fsigned-char").flag_if_supported("-w");
    };
    let mut c = cc::Build::new();
    set(&mut c);
    c.file(wdl.join("fft.c"));
    for f in ["caltab", "cfunc", "compiler", "eval", "lextab", "ram", "yylex"] {
        c.file(wdl.join(format!("eel2/nseel-{f}.c")));
    }
    if windows {
        c.file(wdl.join("win32_utf8.c"));
    }
    if !msvc {
        c.file(root.join("sources/eel2-gas/sources/asm-nseel-x64-sse.S"));
    }
    if let Some(o) = asm {
        c.object(o);
    }
    let mut cpp = cc::Build::new();
    set(&mut cpp);
    // (cxx_runtime links the C++ library, once, after everything that needs it)
    cpp.cpp(true).std("c++17").cpp_link_stdlib(None);
    if msvc {
        cpp.flag("/EHsc");
    }
    let add = |b: &mut cc::Build, dir: PathBuf, keep: &dyn Fn(&str) -> bool| {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "cpp") && keep(&p.file_stem().unwrap().to_string_lossy())).collect();
        v.sort();
        b.files(v);
    };
    add(&mut cpp, root.join("sources"), &|_| true);
    if gfx {
        add(&mut cpp, wdl.join("lice"), &|n| n != "lice_import");
        add(&mut cpp, root.join("sources/lice_stb"), &|_| true);
        if !windows {
            add(&mut cpp, wdl.join("swell"), &|_| true);
        }
    }
    // C++ first: it uses the C part
    cpp.compile("karvus_ysfx");
    c.compile("karvus_eel2");
    if windows {
        for l in ["comdlg32", "shell32", "ole32", "user32", "gdi32", "msimg32", "advapi32"] {
            println!("cargo:rustc-link-lib={l}");
        }
    }
}

/// Signalsmith Stretch (third_party/signalsmith-stretch, C++ headers) and the C functions
/// src/dsp/signalsmith.rs calls.
fn signalsmith() {
    println!("cargo:rerun-if-changed=third_party/signalsmith-stretch");
    let mut b = cc::Build::new();
    b.cpp(true).std("c++14").cpp_link_stdlib(None).warnings(false).opt_level(3).define("_USE_MATH_DEFINES", None);
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        b.flag("/EHsc");
    }
    b.include("third_party/signalsmith-stretch").file("third_party/signalsmith-stretch/karvus.cpp").compile("karvus_signalsmith");
}

/// Bungee (third_party/bungee, C++20, with its FFT and the headers of Eigen) and the C function
/// src/dsp/bungee.rs calls.
fn bungee() {
    let root = std::path::Path::new("third_party/bungee");
    println!("cargo:rerun-if-changed=third_party/bungee");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let mut c = cc::Build::new();
    c.warnings(false).opt_level(3).file(root.join("pffft/pffft.c")).file(root.join("pffft/fftpack.c"));
    if msvc {
        c.define("_USE_MATH_DEFINES", None);
    }
    let mut b = cc::Build::new();
    b.cpp(true).std("c++20").cpp_link_stdlib(None).warnings(false).opt_level(3);
    b.define("BUNGEE_SELF_TEST", "0").define("BUNGEE_VERSION", "\"f52feaf\"").define("BUNGEE_VISIBILITY", "").define("eigen_assert", "BUNGEE_ASSERT1").define("EIGEN_DONT_PARALLELIZE", "1").define("_USE_MATH_DEFINES", None);
    if msvc {
        b.flag("/EHsc");
    } else {
        b.flag("-fwrapv");
    }
    b.include(root).include(root.join("pffft")).include(root.join("eigen"));
    let mut files: Vec<_> = std::fs::read_dir(root.join("src")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "cpp")).collect();
    files.sort();
    b.files(files).file(root.join("karvus.cpp"));
    // (C++ first: it uses the C part)
    b.compile("karvus_bungee");
    c.compile("karvus_pffft");
}

/// Builds the MuScriptor helper (tools/muscriptor, CMake) for audio to MIDI and links it
/// into karvus (`cfg(muscriptor)`; lib.rs runs it for `--muscriptor-helper`). It's
/// optional: when it can't be built (no CMake or C++23 compiler, no network for the
/// sources), Karvus builds without it and the cargo warning says why. Cross-compiling works
/// for Windows from Linux with MinGW (CPU only: MinGW can't delay-load vulkan-1.dll).
/// `KARVUS_NO_MUSCRIPTOR=1` skips it. The nix shell passes the pinned sources in
/// KARVUS_MUSCRIPTOR_SRC / KARVUS_GGML_SRC; elsewhere CMake fetches the same commits.
fn muscriptor() {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    println!("cargo:rustc-check-cfg=cfg(muscriptor)");
    println!("cargo:rerun-if-changed=tools/muscriptor");
    println!("cargo:rerun-if-changed=tools/separate");
    println!("cargo:rerun-if-changed=third_party/bsroformer");
    for v in ["KARVUS_NO_MUSCRIPTOR", "KARVUS_REQUIRE_MUSCRIPTOR", "KARVUS_MUSCRIPTOR_SRC", "KARVUS_GGML_SRC", "CC_x86_64_pc_windows_gnu", "CXX_x86_64_pc_windows_gnu"] {
        println!("cargo:rerun-if-env-changed={v}");
    }
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    if var("KARVUS_NO_MUSCRIPTOR").is_some_and(|v| v != "0") {
        return;
    }
    // CI sets KARVUS_REQUIRE_MUSCRIPTOR=1 so a build without it fails instead of shipping
    let require = var("KARVUS_REQUIRE_MUSCRIPTOR").is_some_and(|v| v != "0");
    let warn = |msg: &str| {
        if require {
            panic!("MuScriptor (Convert to MIDI) could not be built in: {msg}");
        }
        println!("cargo:warning=MuScriptor (Convert to MIDI) is not built in: {msg}");
    };
    let ok = |c: &str| Command::new(c).arg("--version").output().is_ok_and(|o| o.status.success());
    let (target, host) = (var("TARGET").unwrap_or_default(), var("HOST").unwrap_or_default());
    // CMake settings for a cross build
    let mut cross: Vec<String> = Vec::new();
    if target != host {
        if !(target == "x86_64-pc-windows-gnu" && host.contains("linux")) {
            return warn(&format!("cross-compiling to {target} (only Windows from Linux is supported)"));
        }
        let cc = var("CC_x86_64_pc_windows_gnu").unwrap_or_else(|| "x86_64-w64-mingw32-gcc".into());
        let cxx = var("CXX_x86_64_pc_windows_gnu").unwrap_or_else(|| "x86_64-w64-mingw32-g++".into());
        if !ok(&cxx) {
            return warn(&format!("the MinGW C++ compiler {cxx} isn't installed"));
        }
        cross = vec![
            "-DCMAKE_SYSTEM_NAME=Windows".into(),
            "-DCMAKE_SYSTEM_PROCESSOR=AMD64".into(),
            format!("-DCMAKE_C_COMPILER={cc}"),
            format!("-DCMAKE_CXX_COMPILER={cxx}"),
            // no delay-load in MinGW: a Vulkan build wouldn't start without vulkan-1.dll
            "-DMUSCRIPTOR_VULKAN=OFF".into(),
            // the CPU variants need LLVM tools for COFF; one portable ggml-cpu instead
            "-DMUSCRIPTOR_CPU_VARIANTS=OFF".into(),
        ];
    }
    if !ok("cmake") {
        return warn("CMake 3.24+ isn't installed");
    }
    let out = PathBuf::from(var("OUT_DIR").unwrap());
    let build = out.join("muscriptor");
    let log_path = out.join("muscriptor.log");
    let Ok(log) = std::fs::File::create(&log_path) else { return };
    let run = |cmd: &mut Command| -> bool {
        let (Ok(o), Ok(e)) = (log.try_clone(), log.try_clone()) else { return false };
        cmd.stdout(o).stderr(e).status().is_ok_and(|s| s.success())
    };
    // ask CMake's file API for the targets' link lines
    let query = build.join(".cmake/api/v1/query/codemodel-v2");
    let _ = std::fs::create_dir_all(query.parent().unwrap()).and_then(|_| std::fs::write(&query, ""));
    let mut configure = Command::new("cmake");
    configure.arg("-S").arg("tools/muscriptor").arg("-B").arg(&build).arg("-DCMAKE_BUILD_TYPE=Release");
    // the generator can't change once a build folder has one
    if !build.join("CMakeCache.txt").exists() && ok("ninja") {
        configure.args(["-G", "Ninja"]);
    }
    if let Some(src) = var("KARVUS_MUSCRIPTOR_SRC") {
        configure.arg(format!("-DMUSCRIPTOR_SOURCE_DIR={src}"));
    }
    if let Some(src) = var("KARVUS_GGML_SRC") {
        configure.arg(format!("-DFETCHCONTENT_SOURCE_DIR_GGML={src}"));
    }
    configure.args(&cross);
    let jobs = var("NUM_JOBS").unwrap_or_else(|| "4".into());
    // the standalone program: it needs everything karvus needs, and checks that it links
    let built = run(&mut configure)
        && run(Command::new("cmake").arg("--build").arg(&build).args(["--config", "Release", "--target", "karvus-muscriptor", "--parallel", &jobs]));
    if !built {
        return warn(&format!("CMake failed, see {}", log_path.display()));
    }
    let Some(libs) = link_line(&build, "karvus-muscriptor") else {
        return warn("CMake's file API gave no link line for karvus-muscriptor");
    };
    // a fragment can hold several items ("-lkernel32 -luser32 …", "kernel32.lib user32.lib …"):
    // split it unless it's a file
    let libs = libs.into_iter().flat_map(|l| {
        let file = Path::new(&l).is_absolute() && Path::new(&l).is_file() || build.join(&l).is_file();
        if file { vec![l] } else { l.split_whitespace().map(String::from).collect() }
    });
    // as libraries (not link args), so rustc puts them before the C runtime they use
    let mut dirs = std::collections::BTreeSet::new();
    for l in libs {
        let path = if Path::new(&l).is_absolute() { PathBuf::from(&l) } else { build.join(&l) };
        if let Some(name) = l.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={name}");
        } else if !l.starts_with('-') && path.extension().is_some_and(|e| e == "a" || e == "lib") && path.is_file() {
            // an archive: by its own name from its folder
            let (Some(dir), Some(file)) = (path.parent(), path.file_name()) else { continue };
            if dirs.insert(dir.to_path_buf()) {
                println!("cargo:rustc-link-search=native={}", dir.display());
            }
            println!("cargo:rustc-link-lib=static:+verbatim={}", file.to_string_lossy());
        } else if !l.starts_with('-') && l.ends_with(".lib") {
            println!("cargo:rustc-link-lib={}", l.trim_end_matches(".lib")); // delayimp.lib
        } else {
            println!("cargo:rustc-link-arg={l}"); // -pthread, /DELAYLOAD:…
        }
    }
    println!("cargo:rustc-cfg=muscriptor");
}

/// The libraries (and delay-load options) on the link line of `target` in CMake build
/// folder `build`, from the file API's codemodel-v2 reply, in order.
fn link_line(build: &std::path::Path, target: &str) -> Option<Vec<String>> {
    use serde_json::Value;
    let reply = build.join(".cmake/api/v1/reply");
    let read = |f: &str| -> Option<Value> { serde_json::from_slice(&std::fs::read(reply.join(f)).ok()?).ok() };
    // the newest index file
    let mut index: Vec<String> = std::fs::read_dir(&reply).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("index-")).collect();
    index.sort();
    let index = read(index.last()?)?;
    let codemodel = read(index["reply"]["codemodel-v2"]["jsonFile"].as_str()?)?;
    let config = codemodel["configurations"].as_array()?.iter().find(|c| c["name"] == "Release").or_else(|| codemodel["configurations"].get(0))?;
    let t = config["targets"].as_array()?.iter().find(|t| t["name"] == target)?;
    let t = read(t["jsonFile"].as_str()?)?;
    let fragments = t["link"]["commandFragments"].as_array()?;
    Some(
        fragments
            .iter()
            .filter_map(|f| {
                let frag = f["fragment"].as_str()?.trim();
                let keep = f["role"] == "libraries" || (f["role"] == "flags" && frag.contains("DELAYLOAD"));
                (keep && !frag.is_empty()).then(|| frag.to_string())
            })
            .collect(),
    )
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
            // (a file that isn't there would count as changed at every build)
            if std::path::Path::new(&dir).join(f).exists() {
                println!("cargo:rerun-if-changed={dir}/{f}");
            }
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

/// The C++ library, for everything C++ linked before.
fn cxx_runtime() {
    use std::process::Command;
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let (target, host) = (var("TARGET").unwrap_or_default(), var("HOST").unwrap_or_default());
    let windows = var("CARGO_CFG_TARGET_OS").as_deref() == Some("windows");
    let gnu = var("CARGO_CFG_TARGET_ENV").as_deref() == Some("gnu");
    // the C++ runtime (rustc links with the C driver)
    match (var("CARGO_CFG_TARGET_ENV").as_deref(), var("CARGO_CFG_TARGET_OS").as_deref()) {
        (Some("msvc"), _) => {}
        (_, Some("macos")) => println!("cargo:rustc-link-lib=c++"),
        // (static: one library to load, no libc++_shared.so beside it)
        (_, Some("android")) => {
            println!("cargo:rustc-link-lib=static=c++_static");
            println!("cargo:rustc-link-lib=static=c++abi");
            // the compiler's own functions (JSFX needs __clear_cache), which rustc leaves out
            let cc = var(&format!("CC_{}", target.replace('-', "_"))).unwrap_or_else(|| "clang".into());
            let lib = Command::new(&cc).arg("--print-libgcc-file-name").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
            if let (Some(dir), Some(file)) = (std::path::Path::new(&lib).parent(), std::path::Path::new(&lib).file_name()) {
                println!("cargo:rustc-link-search=native={}", dir.display());
                println!("cargo:rustc-link-lib=static:+verbatim={}", file.to_string_lossy());
            }
        }
        // MinGW: static, so karvus.exe needs no libstdc++ / thread-library DLLs
        _ if windows && gnu => {
            // by file name: rustc puts -l libraries between -Bdynamic, which would pick the DLLs
            println!("cargo:rustc-link-lib=static:+verbatim,-bundle=libstdc++.a");
            // the threads libstdc++ was built on ("Thread model: mcf" in Nix's MinGW, posix in most others)
            let cxx = var("CXX_x86_64_pc_windows_gnu").unwrap_or_else(|| if target == host { "g++".into() } else { "x86_64-w64-mingw32-g++".into() });
            let info = Command::new(&cxx).arg("-v").output().map(|o| String::from_utf8_lossy(&o.stderr).into_owned()).unwrap_or_default();
            // as a library for libstdc++, and again at the end for libgcc, which rustc adds after
            // the libraries (with the system DLLs it calls)
            let threads = match info.lines().find_map(|l| l.strip_prefix("Thread model: ")).map(str::trim) {
                Some("mcf") => Some("mcfgthread"),
                Some("posix") => Some("winpthread"),
                _ => None,
            };
            if let Some(t) = threads {
                println!("cargo:rustc-link-lib=static:+verbatim,-bundle=lib{t}.a");
                for a in [format!("-l:lib{t}.a"), "-lkernel32".into(), "-lntdll".into()] {
                    println!("cargo:rustc-link-arg={a}");
                }
            }
        }
        _ => println!("cargo:rustc-link-lib=stdc++"),
    }
}
