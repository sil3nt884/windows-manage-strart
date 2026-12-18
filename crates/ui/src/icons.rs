//! Icons for list rows, as indexes into the shell's system image list (shared by every list,
//! never destroyed). File types are looked up by name without touching the disk; programs by
//! their file; packaged apps through the Applications folder.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::UI::Controls::HIMAGELIST;
use windows::Win32::UI::Shell::{
    ILFree, SHFILEINFOW, SHGFI_FLAGS, SHGFI_PIDL, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGSI_SMALLICON,
    SHGSI_SYSICONINDEX, SHGetFileInfoW, SHGetStockIconInfo, SHParseDisplayName, SHSTOCKICONID, SHSTOCKICONINFO,
};
use windows::core::PCWSTR;

use crate::gui::wide;

pub use windows::Win32::UI::Shell::{SIID_APPLICATION, SIID_DOCNOASSOC, SIID_ERROR, SIID_FOLDER, SIID_INFO, SIID_LINK, SIID_SETTINGS, SIID_WARNING};

/// Cache keyed by what was looked up ("ext:.txt", "file:c:\…", "app:…", "stock:3").
fn cache() -> &'static Mutex<HashMap<String, i32>> {
    static CACHE: OnceLock<Mutex<HashMap<String, i32>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached(key: String, look_up: impl FnOnce() -> Option<i32>) -> i32 {
    if let Some(i) = cache().lock().ok().and_then(|c| c.get(&key).copied()) {
        return i;
    }
    let index = look_up().unwrap_or(-1);
    if let Ok(mut c) = cache().lock() {
        c.insert(key, index);
    }
    index
}

fn file_info(path: &str, attributes: FILE_FLAGS_AND_ATTRIBUTES, flags: SHGFI_FLAGS) -> (usize, i32) {
    let w = wide(path);
    let mut info = SHFILEINFOW::default();
    // SAFETY: a NUL-terminated path and a correctly sized out-structure.
    let r = unsafe { SHGetFileInfoW(PCWSTR(w.as_ptr()), attributes, Some(&mut info), size_of::<SHFILEINFOW>() as u32, flags | SHGFI_SYSICONINDEX | SHGFI_SMALLICON) };
    (r, info.iIcon)
}

/// The system image list of small icons.
pub fn system_list() -> HIMAGELIST {
    let (list, _) = file_info("C:\\", FILE_ATTRIBUTE_DIRECTORY, SHGFI_USEFILEATTRIBUTES);
    HIMAGELIST(list as isize)
}

/// Icon of a file type, from the name only (no disk access).
pub fn for_name(name: &str, directory: bool) -> i32 {
    if directory {
        return stock(SIID_FOLDER);
    }
    let ext = Path::new(name).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
    cached(format!("ext:{ext}"), || {
        let (ok, i) = file_info(&format!("file{ext}"), FILE_ATTRIBUTE_NORMAL, SHGFI_USEFILEATTRIBUTES);
        (ok != 0).then_some(i)
    })
}

/// Icon of an existing file (a program's own icon). Reads the file.
pub fn for_file(path: &Path) -> i32 {
    let p = path.to_string_lossy().into_owned();
    cached(format!("file:{}", p.to_lowercase()), || {
        let (ok, i) = file_info(&p, FILE_ATTRIBUTE_NORMAL, SHGFI_FLAGS(0));
        (ok != 0).then_some(i)
    })
}

/// Icon of a packaged or registered app, by its Application User Model ID.
pub fn for_app_id(aumid: &str) -> i32 {
    cached(format!("app:{}", aumid.to_lowercase()), || {
        let name = wide(&format!("shell:AppsFolder\\{aumid}"));
        let mut pidl = std::ptr::null_mut();
        // SAFETY: parsing a shell name into a PIDL we free below; COM is initialised by callers.
        unsafe {
            SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut pidl, 0, None).ok()?;
            let mut info = SHFILEINFOW::default();
            let r = SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_PIDL | SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
            ILFree(Some(pidl));
            (r != 0).then_some(info.iIcon)
        }
    })
}

/// A stock shell icon.
pub fn stock(id: SHSTOCKICONID) -> i32 {
    cached(format!("stock:{}", id.0), || {
        let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        // SAFETY: a correctly sized out-structure.
        unsafe { SHGetStockIconInfo(id, SHGSI_SYSICONINDEX | SHGSI_SMALLICON, &mut info) }.ok()?;
        Some(info.iSysImageIndex)
    })
}

/// Icon used for registry keys and values: the Registry Editor's.
pub fn registry() -> i32 {
    let windir = std::env::var_os("SystemRoot").map_or_else(|| "C:\\Windows".into(), |v| v.to_string_lossy().into_owned());
    let i = for_file(&Path::new(&windir).join("regedit.exe"));
    if i >= 0 { i } else { stock(SIID_SETTINGS) }
}

/// Icon of a removal target (plan and history rows).
pub fn for_target(kind: Option<wm_removal::model::TargetKind>, target: &str) -> i32 {
    use wm_removal::model::TargetKind;
    #[allow(unreachable_patterns)] // Kinds added later get the generic icon.
    match kind {
        Some(TargetKind::File) => for_name(target, false),
        Some(TargetKind::Directory) => stock(SIID_FOLDER),
        Some(TargetKind::RegistryKey | TargetKind::RegistryValue) => registry(),
        Some(TargetKind::Shortcut) => stock(SIID_LINK),
        Some(TargetKind::Process) => stock(SIID_APPLICATION),
        Some(TargetKind::Service) => stock(SIID_SETTINGS),
        Some(TargetKind::ScheduledTask) => {
            let windir = std::env::var_os("SystemRoot").map_or_else(|| "C:\\Windows".into(), |v| v.to_string_lossy().into_owned());
            let i = for_file(&Path::new(&windir).join("System32").join("taskschd.msc"));
            if i >= 0 { i } else { stock(SIID_SETTINGS) }
        }
        _ => stock(SIID_INFO),
    }
}

/// Icon of an activity entry by its level.
pub fn for_level(level: &str) -> i32 {
    match level {
        "error" => stock(SIID_ERROR),
        "warning" => stock(SIID_WARNING),
        _ => stock(SIID_INFO),
    }
}

/// A `DisplayIcon` value ("C:\app.exe,0", possibly quoted) reduced to its file, when that file
/// carries icons itself.
pub fn icon_file(display_icon: &str) -> Option<&str> {
    let s = display_icon.trim().trim_matches('"');
    let s = match s.rsplit_once(',') {
        Some((file, index)) if index.trim().parse::<i32>().is_ok() => file.trim().trim_matches('"'),
        _ => s,
    };
    let lower = s.to_ascii_lowercase();
    [".exe", ".ico", ".dll"].iter().any(|e| lower.ends_with(e)).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::icon_file;

    #[test]
    fn display_icon_values_are_reduced_to_their_file() {
        assert_eq!(icon_file(r"C:\App\app.exe,0"), Some(r"C:\App\app.exe"));
        assert_eq!(icon_file(r#""C:\App\app.exe",-101"#), Some(r"C:\App\app.exe"));
        assert_eq!(icon_file(r"C:\App\icon.ico"), Some(r"C:\App\icon.ico"));
        assert_eq!(icon_file(r"C:\Program Files\A, B\a.exe"), Some(r"C:\Program Files\A, B\a.exe"));
        assert_eq!(icon_file(r"C:\Pkg\logo.png"), None);
    }
}
