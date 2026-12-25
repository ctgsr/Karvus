fn main() {
    let world_dir:    &str = "World";
    let world_src:    &str = &format!("{}/{}", world_dir, "src");
    let _world_header: &str = &format!("{}/{}", world_src, "world");

    let file_names = [
        "cheaptrick",
        "codec",
        "common",
        "d4c",
        "dio",
        "fft",
        "harvest",
        "matlabfunctions",
        "stonemask",
        "synthesis",
        "synthesisrealtime"
    ];
    // KARVUS: built again when a source changes
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", world_dir);
    for file_name in &file_names {
        cc::Build::new()
	    .cpp(true)
            // .warnings(true)
            // KARVUS: was -O1
            .flag("-O2")
            .flag("-w")
            .file(&format!("{}/{}.cpp", world_src, file_name))
            .include(world_src)
            .compile(&format!("{}", file_name));
    }
}

