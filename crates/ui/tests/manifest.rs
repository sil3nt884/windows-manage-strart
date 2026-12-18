//! Reads the manifest resource embedded in the built executable (loaded as a data file, never
//! executed) and checks the settings the brief requires.

use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::System::LibraryLoader::{
    FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW, LoadResource,
    LockResource, SizeofResource,
};
use windows::Win32::UI::WindowsAndMessaging::RT_MANIFEST;
use windows::core::PCWSTR;

fn embedded_manifest() -> String {
    let exe = env!("CARGO_BIN_EXE_windows-manager");
    let wide: Vec<u16> = std::ffi::OsStr::new(exe).encode_wide().chain([0]).collect();
    // SAFETY: the module is mapped as a data file only (no code runs) and freed before returning;
    // the resource bytes are copied out while it is mapped.
    unsafe {
        let module = LoadLibraryExW(
            PCWSTR(wide.as_ptr()),
            None,
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        )
        .expect("map executable as data");
        // CREATEPROCESS_MANIFEST_RESOURCE_ID = 1
        let info = FindResourceW(Some(module), PCWSTR(1 as _), RT_MANIFEST);
        assert!(!info.is_invalid(), "no RT_MANIFEST resource with id 1");
        let size = SizeofResource(Some(module), info) as usize;
        let data = LoadResource(Some(module), info).expect("load resource");
        let bytes = std::slice::from_raw_parts(LockResource(data).cast::<u8>(), size).to_vec();
        FreeLibrary(module).expect("free");
        String::from_utf8(bytes).expect("UTF-8 manifest")
    }
}

#[test]
fn manifest_requires_administrator() {
    let m = embedded_manifest();
    assert!(m.contains(r#"level="requireAdministrator""#), "{m}");
    assert!(m.contains(r#"uiAccess="false""#));
    assert_eq!(m.matches("<requestedExecutionLevel").count(), 1, "exactly one execution level:\n{m}");
}

#[test]
fn manifest_enables_modern_native_ui_settings() {
    let m = embedded_manifest();
    assert!(m.contains("PerMonitorV2"), "per-monitor DPI awareness v2");
    assert!(m.contains("Microsoft.Windows.Common-Controls"), "common controls v6");
    assert!(m.contains("{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"), "Windows 10/11 supportedOS");
    assert!(m.contains("longPathAware"));
}

#[test]
fn executable_is_64_bit() {
    let bytes = std::fs::read(env!("CARGO_BIN_EXE_windows-manager")).unwrap();
    let pe = u32::from_le_bytes(bytes[0x3C..0x40].try_into().unwrap()) as usize;
    assert_eq!(&bytes[pe..pe + 4], b"PE\0\0");
    let machine = u16::from_le_bytes(bytes[pe + 4..pe + 6].try_into().unwrap());
    assert_eq!(machine, 0x8664, "IMAGE_FILE_MACHINE_AMD64");
}
