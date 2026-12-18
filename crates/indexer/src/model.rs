//! Pure naming and path rules shared by the scanner and, later, search.

/// Case folding used for case-insensitive search: Unicode lowercase. Deterministic and
/// independent of the volume's upcase table; exact names are stored alongside.
pub fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// Windows extension semantics: the text after the last dot, folded. `.gitignore` has the
/// extension `gitignore`; `name.` and `name` have none.
pub fn extension_of(name: &str) -> Option<String> {
    let dot = name.rfind('.')?;
    let ext = &name[dot + 1..];
    (!ext.is_empty()).then(|| fold(ext))
}

const EXECUTABLE_EXTENSIONS: &[&str] = &[
    "exe", "dll", "sys", "com", "scr", "cpl", "ocx", "efi", "drv", "msi", "msix", "appx", "msixbundle", "appxbundle",
];

/// Classification by extension only. Inspecting PE headers happens during application discovery
/// (phase 5), where it is worth the extra read.
pub fn is_executable_extension(extension: Option<&str>) -> bool {
    extension.is_some_and(|e| EXECUTABLE_EXTENSIONS.contains(&e))
}

/// Joins a display path and a child name with exactly one separator.
pub fn join_display(parent: &str, name: &str) -> String {
    if parent.ends_with('\\') { format!("{parent}{name}") } else { format!("{parent}\\{name}") }
}

/// Maps an openable (verbatim) path under `root_path` to the path shown to users.
pub fn display_path(root_path: &str, display_root: &str, path: &str) -> String {
    match path.strip_prefix(root_path) {
        Some("") => display_root.to_owned(),
        Some(rest) => join_display(display_root, rest.trim_start_matches('\\')),
        None => path.to_owned(),
    }
}

/// Default worker threads per device kind. Initial values to be replaced by the phase-2
/// benchmark results; see docs/07-scanner-benchmarks.md.
pub fn default_workers(kind: wm_windows_api::volume::DeviceKind) -> usize {
    use wm_windows_api::volume::DeviceKind;
    match kind {
        DeviceKind::Hdd | DeviceKind::Removable => 2,
        DeviceKind::Ssd | DeviceKind::Unknown => 4,
        DeviceKind::Nvme => 8,
    }
}

/// Current time in Unix milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_is_case_insensitive_and_unicode_aware() {
        assert_eq!(fold("Program Files"), "program files");
        assert_eq!(fold("ÄÖÜ"), "äöü");
        assert_eq!(fold("ΣΊΣΥΦΟΣ"), "σίσυφος");
    }

    #[test]
    fn extensions_follow_windows_rules() {
        assert_eq!(extension_of("setup.EXE").as_deref(), Some("exe"));
        assert_eq!(extension_of("archive.tar.gz").as_deref(), Some("gz"));
        assert_eq!(extension_of(".gitignore").as_deref(), Some("gitignore"));
        assert_eq!(extension_of("README"), None);
        assert_eq!(extension_of("trailing."), None);
    }

    #[test]
    fn executables_by_extension() {
        assert!(is_executable_extension(Some("exe")));
        assert!(is_executable_extension(Some("dll")));
        assert!(!is_executable_extension(Some("txt")));
        assert!(!is_executable_extension(None));
    }

    #[test]
    fn display_paths() {
        assert_eq!(join_display(r"C:\", "Windows"), r"C:\Windows");
        assert_eq!(join_display(r"C:\Windows", "System32"), r"C:\Windows\System32");
        let root = r"\\?\Volume{1}\";
        assert_eq!(display_path(root, r"C:\", root), r"C:\");
        assert_eq!(display_path(root, r"C:\", r"\\?\Volume{1}\Users\a"), r"C:\Users\a");
        let fixture = r"\\?\C:\tmp\fx";
        assert_eq!(display_path(fixture, r"C:\tmp\fx", r"\\?\C:\tmp\fx\a\b"), r"C:\tmp\fx\a\b");
    }
}
