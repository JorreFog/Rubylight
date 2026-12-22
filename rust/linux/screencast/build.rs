fn main() {
    println!("cargo:rerun-if-changed=csrc");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let pipewire = pkg_config::Config::new()
            .atleast_version("0.3.65")
            .probe("libpipewire-0.3")
            .expect("libpipewire-0.3 development files are needed for screen sharing");
        cc::Build::new()
            .file("csrc/cast.c")
            .file("csrc/early.c")
            .includes(&pipewire.include_paths)
            .flag("-std=gnu11")
            .warnings(true)
            // PipeWire's own headers.
            .flag_if_supported("-Wno-missing-field-initializers")
            .flag_if_supported("-Wno-pedantic")
            .compile("rubylight_cast");
    }
}
