//! Builds the C side against the system's x264 and FFmpeg.
fn main() {
    println!("cargo:rerun-if-changed=csrc");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let mut build = cc::Build::new();
    build
        .files([
            "csrc/x264.c",
            "csrc/av.c",
            "csrc/convert.c",
            "csrc/cuda.c",
            "csrc/import.c",
            "csrc/nvenc.c",
            "csrc/audio.c",
        ])
        // CUDA's types, the only part of it that is needed to build
        .include("../../windows/abi/include")
        .flag("-std=gnu11")
        .warnings(true)
        .extra_warnings(true)
        .flag("-Wno-unused-parameter");
    for (library, version, package) in [
        ("x264", "0.155", "x264"),
        ("libavcodec", "60", "ffmpeg"),
        ("libavfilter", "9", "ffmpeg"),
        ("libavutil", "58", "ffmpeg"),
    ] {
        let found = pkg_config::Config::new()
            .atleast_version(version)
            .cargo_metadata(false)
            .probe(library)
            .unwrap_or_else(|e| panic!("{library} is needed (Arch: pacman -S {package}): {e}"));
        build.includes(&found.include_paths);
    }
    build.compile("rubylight_encode");
    // After the static library, so that the linker still looks for what it uses.
    for library in ["x264", "avcodec", "avfilter", "avutil", "pthread"] {
        println!("cargo:rustc-link-lib=dylib={library}");
    }
}
