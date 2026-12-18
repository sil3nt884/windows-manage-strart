//! Embeds the application manifest with the MSVC linker; no resource compiler or script is used.

fn main() {
    let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir")).join("service.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        panic!("only the MSVC toolchain is supported");
    }
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    // The manifest file carries the trustInfo section; stop the linker from adding a second one.
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
}
