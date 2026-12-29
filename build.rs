//! The video goes through libavcodec, by a small part in C (its structures change with each
//! version, and only its headers know them).
fn main() {
    println!("cargo:rerun-if-changed=src/video.c");
    cc::Build::new().file("src/video.c").warnings(true).flag("-Wno-missing-field-initializers").compile("glove_video");
    // Only glove-nearby-screen uses them: the service does not load them.
    println!("cargo:rustc-link-arg-bins=-Wl,--as-needed");
    println!("cargo:rustc-link-lib=avcodec");
    println!("cargo:rustc-link-lib=avutil");
}
