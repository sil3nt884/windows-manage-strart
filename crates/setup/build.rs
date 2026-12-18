//! Embeds the setup manifest with the MSVC linker, and the programs setup installs when
//! `WM_SETUP_PAYLOAD` names the folder they were built in (a release build: see
//! docs/10-installation-and-releases.md). Without it, setup installs the programs found beside itself. No
//! resource compiler or script is used.

use std::path::{Path, PathBuf};

const PROGRAMS: [&str; 3] = ["windows-manager.exe", "windows-manager-start.exe", "windows-manager-svc.exe"];

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let manifest = dir.join("setup.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        panic!("only the MSVC toolchain is supported");
    }
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    // The manifest file carries the trustInfo section; stop the linker from adding a second one.
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");

    println!("cargo:rerun-if-env-changed=WM_SETUP_PAYLOAD");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir")).join("payload.rs");
    let code = match std::env::var_os("WM_SETUP_PAYLOAD") {
        Some(folder) => embedded(Path::new(&folder)),
        None => "pub(crate) const EMBEDDED: Option<&[(&str, &[u8])]> = None;\n".to_owned(),
    };
    std::fs::write(&out, code).expect("write payload.rs");
}

fn embedded(folder: &Path) -> String {
    let mut code = "pub(crate) const EMBEDDED: Option<&[(&str, &[u8])]> = Some(&[\n".to_owned();
    for name in PROGRAMS {
        let file = folder.join(name);
        assert!(file.is_file(), "WM_SETUP_PAYLOAD names {}, which has no {name}: build the programs first", folder.display());
        println!("cargo:rerun-if-changed={}", file.display());
        code += &format!("    ({name:?}, include_bytes!({:?})),\n", file.display().to_string());
    }
    code + "]);\n"
}
