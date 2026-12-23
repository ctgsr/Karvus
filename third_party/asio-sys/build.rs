// KARVUS: compiles the SDK files in sdk/; no download, no LLVM.
fn main() {
    for f in ["sdk", "karvus.cpp"] {
        println!("cargo:rerun-if-changed={f}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    cc::Build::new()
        .cpp(true)
        // (Karvus links the C++ library itself: see cxx_runtime in its build.rs)
        .cpp_link_stdlib(None)
        .warnings(false)
        .includes(["sdk", "sdk/common", "sdk/host"])
        .files(["karvus.cpp", "sdk/host/asiodrivers.cpp", "sdk/host/pc/asiolist.cpp"])
        .compile("karvus_asio");
    for l in ["advapi32", "ole32", "user32"] {
        println!("cargo:rustc-link-lib={l}");
    }
}
