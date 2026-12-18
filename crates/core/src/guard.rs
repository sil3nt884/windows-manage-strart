//! Target validation for every action that changes the file system or the registry.
//!
//! A file target is checked *just before* it is acted on: the path is opened without following
//! a final link, and Windows resolves every ancestor junction, symbolic link and mount point to
//! give the final path. That final path, not the text the caller gave, must lie strictly inside
//! the scope folder (folder isolation) and outside protected locations (always). A junction
//! inside the scope that points elsewhere therefore cannot carry a deletion out of the scope;
//! the junction itself can still be removed as a link.

use std::path::{Component, Path, PathBuf, Prefix};

use wm_windows_api::fs::{PathInfo, inspect_no_follow};
use wm_windows_api::known_folders::{KnownFolder, known_folder};

use crate::scope::{Hive, RegistryPath, Scope, TEST_TASK_FOLDER};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("{0} is not an absolute local path")]
    NotAbsolute(String),
    #[error("{0} contains a relative component")]
    RelativeComponent(String),
    #[error("{0} does not exist")]
    Missing(String),
    #[error("{path} is outside the isolation folder {scope}")]
    OutsideScope { path: String, scope: String },
    #[error("{path} is a protected location ({reason})")]
    Protected { path: String, reason: &'static str },
    #[error("{0} is a link or junction; the scope folder must be a real folder")]
    ScopeIsLink(String),
    #[error("{path} could not be inspected: {detail}")]
    Inspect { path: String, detail: String },
    #[error("{path} is outside the isolation registry key {scope}")]
    OutsideRegistryScope { path: String, scope: String },
    #[error("{path} is a protected registry location ({reason})")]
    ProtectedRegistry { path: String, reason: &'static str },
    #[error("{0} is not a scheduled task path")]
    InvalidTask(String),
    #[error("the scheduled task {path} is outside the isolation task folder {scope}")]
    OutsideTaskScope { path: String, scope: String },
    #[error("the scheduled task {path} is protected ({reason})")]
    ProtectedTask { path: String, reason: String },
}

/// A target that passed the guard, with what was found when it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedPath {
    /// The final path Windows resolved the target to.
    pub final_path: PathBuf,
    pub info: PathInfo,
}

fn fold(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while s.ends_with('\\') && s.len() > 3 {
        s.pop();
    }
    s
}

fn within(path: &str, root: &str) -> bool {
    path == root || (path.starts_with(root) && (root.ends_with('\\') || path[root.len()..].starts_with('\\')))
}

fn strictly_within(path: &str, root: &str) -> bool {
    path != root && within(path, root)
}

/// Locations that are never targets themselves (removing them would break Windows or remove
/// whole user profiles), and subtrees that are never touched at all.
#[derive(Debug, Clone)]
struct Protected {
    exact: Vec<(String, &'static str)>,
    subtree: Vec<(String, &'static str)>,
}

impl Protected {
    fn discover(data_directory: Option<&Path>) -> Self {
        let mut exact = Vec::new();
        let mut subtree = Vec::new();
        let mut add_exact = |f: KnownFolder, why: &'static str| {
            if let Ok(p) = known_folder(f) {
                exact.push((fold(&p), why));
            }
        };
        add_exact(KnownFolder::ProgramFiles, "Program Files");
        add_exact(KnownFolder::ProgramFilesX86, "Program Files (x86)");
        add_exact(KnownFolder::ProgramData, "ProgramData");
        add_exact(KnownFolder::UserProfiles, "the user profiles folder");
        add_exact(KnownFolder::Profile, "your user profile");
        add_exact(KnownFolder::Desktop, "your desktop");
        add_exact(KnownFolder::PublicDesktop, "the public desktop");
        add_exact(KnownFolder::Documents, "your documents");
        add_exact(KnownFolder::RoamingAppData, "AppData");
        add_exact(KnownFolder::LocalAppData, "AppData");
        add_exact(KnownFolder::Programs, "the Start menu");
        add_exact(KnownFolder::CommonPrograms, "the Start menu");
        if let Ok(w) = known_folder(KnownFolder::Windows) {
            subtree.push((fold(&w), "the Windows folder"));
        }
        if let Some(d) = data_directory {
            subtree.push((fold(d), "Windows Manager's own data"));
        }
        Self { exact, subtree }
    }

    fn check(&self, folded: &str) -> Option<&'static str> {
        // A drive root such as c:\ is never a target.
        if folded.len() <= 3 && folded.as_bytes().get(1) == Some(&b':') {
            return Some("a drive root");
        }
        for (dir, why) in &self.subtree {
            if within(folded, dir) {
                return Some(why);
            }
        }
        for (dir, why) in &self.exact {
            if folded == dir {
                return Some(why);
            }
        }
        // Anything directly holding these folders (for example C:\Users) is also refused.
        for (dir, why) in self.exact.iter().chain(&self.subtree) {
            if strictly_within(dir, folded) {
                return Some(why);
            }
        }
        if folded.ends_with("\\system volume information") || folded.contains("\\system volume information\\") {
            return Some("System Volume Information");
        }
        None
    }
}

/// Validates file-system targets against the scope and the protected locations.
#[derive(Debug, Clone)]
pub struct PathGuard {
    scope_root: Option<String>,
    scope_display: String,
    protected: Protected,
}

fn require_absolute(path: &Path) -> Result<(), Refusal> {
    let shown = path.display().to_string();
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) => {}
        _ => return Err(Refusal::NotAbsolute(shown)),
    }
    if components.next() != Some(Component::RootDir) {
        return Err(Refusal::NotAbsolute(shown));
    }
    if components.any(|c| matches!(c, Component::CurDir | Component::ParentDir)) {
        return Err(Refusal::RelativeComponent(shown));
    }
    Ok(())
}

fn inspect(path: &Path) -> Result<PathInfo, Refusal> {
    inspect_no_follow(path).map_err(|e| match e.win32_code() {
        Some(2 | 3) => Refusal::Missing(path.display().to_string()),
        _ => Refusal::Inspect { path: path.display().to_string(), detail: e.to_string() },
    })
}

/// Checks a folder proposed as the isolation scope. Returns its final path.
pub fn validate_scope_folder(folder: &Path, data_directory: Option<&Path>) -> Result<PathBuf, Refusal> {
    require_absolute(folder)?;
    let info = inspect(folder)?;
    if info.is_reparse_point() {
        return Err(Refusal::ScopeIsLink(folder.display().to_string()));
    }
    if !info.is_directory() {
        return Err(Refusal::Inspect { path: folder.display().to_string(), detail: "not a folder".into() });
    }
    let folded = fold(&info.final_path);
    if let Some(reason) = Protected::discover(data_directory).check(&folded) {
        return Err(Refusal::Protected { path: info.final_path.display().to_string(), reason });
    }
    Ok(info.final_path)
}

impl PathGuard {
    /// `data_directory` is Windows Manager's own data folder, which is never a target.
    pub fn new(scope: &Scope, data_directory: Option<&Path>) -> Result<Self, Refusal> {
        let protected = Protected::discover(data_directory);
        let (scope_root, scope_display) = match scope {
            Scope::Computer => (None, "the whole computer".to_owned()),
            Scope::Folder(f) => {
                let final_path = validate_scope_folder(&f.folder, data_directory)?;
                (Some(fold(&final_path)), final_path.display().to_string())
            }
        };
        Ok(Self { scope_root, scope_display, protected })
    }

    /// Fast textual check, without touching the disk, for filtering lists. Never sufficient
    /// on its own before acting: use [`PathGuard::check`].
    pub fn looks_in_scope(&self, path: &Path) -> bool {
        match &self.scope_root {
            None => true,
            Some(root) => strictly_within(&fold(&wm_windows_api::fs::strip_verbatim(path)), root),
        }
    }

    /// Validates a target immediately before an action.
    pub fn check(&self, path: &Path) -> Result<CheckedPath, Refusal> {
        require_absolute(path)?;
        let info = inspect(path)?;
        let folded = fold(&info.final_path);
        let shown = info.final_path.display().to_string();
        if let Some(root) = &self.scope_root {
            if !strictly_within(&folded, root) {
                return Err(Refusal::OutsideScope { path: shown, scope: self.scope_display.clone() });
            }
        }
        if let Some(reason) = self.protected.check(&folded) {
            return Err(Refusal::Protected { path: shown, reason });
        }
        Ok(CheckedPath { final_path: info.final_path.clone(), info })
    }

    pub fn scope_description(&self) -> &str {
        &self.scope_display
    }
}

/// Registry subtrees that are never changed, and keys that are never deleted as a whole.
const PROTECTED_REGISTRY_SUBTREES: &[(&str, &str)] = &[
    (r"HKLM\SAM", "account database"),
    (r"HKLM\SECURITY", "security database"),
    (r"HKLM\HARDWARE", "hardware description"),
    (r"HKLM\BCD00000000", "boot configuration"),
    (r"HKLM\SOFTWARE\Microsoft\Windows NT", "Windows configuration"),
    (r"HKLM\SOFTWARE\Microsoft\Cryptography", "cryptography configuration"),
    (r"HKLM\SOFTWARE\Policies", "group policy"),
    (r"HKCU\Software\Policies", "group policy"),
];

const PROTECTED_REGISTRY_KEYS: &[(&str, &str)] = &[
    (r"HKLM\SOFTWARE", "a top-level key"),
    (r"HKLM\SOFTWARE\Microsoft", "a shared vendor root"),
    (r"HKLM\SOFTWARE\Classes", "file associations root"),
    (r"HKLM\SOFTWARE\WOW6432Node", "the 32-bit view root"),
    (r"HKLM\SOFTWARE\Microsoft\Windows", "Windows configuration"),
    (r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion", "Windows configuration"),
    (r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", "the uninstall list"),
    (r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run", "a startup list"),
    (r"HKCU\Software", "a top-level key"),
    (r"HKCU\Software\Microsoft", "a shared vendor root"),
    (r"HKCU\Software\Classes", "file associations root"),
    (r"HKCU\Software\Microsoft\Windows", "Windows configuration"),
    (r"HKCU\Software\Microsoft\Windows\CurrentVersion", "Windows configuration"),
    (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall", "the uninstall list"),
    (r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "a startup list"),
];

/// The components below a file-association root (`HKCR`, `HKLM\SOFTWARE\Classes`,
/// `HKLM\SOFTWARE\WOW6432Node\Classes`, `HKCU\Software\Classes`, `HKU\<sid>\Software\Classes`).
pub fn classes_relative(path: &RegistryPath) -> Option<&[String]> {
    let c = &path.components;
    let eq = |i: usize, name: &str| c.get(i).is_some_and(|x| x.eq_ignore_ascii_case(name));
    let start = match path.hive {
        Hive::ClassesRoot => 0,
        Hive::LocalMachine if eq(0, "SOFTWARE") && eq(1, "Classes") => 2,
        Hive::LocalMachine if eq(0, "SOFTWARE") && eq(1, "WOW6432Node") && eq(2, "Classes") => 3,
        Hive::CurrentUser if eq(0, "Software") && eq(1, "Classes") => 2,
        Hive::Users if eq(1, "Software") && eq(2, "Classes") => 3,
        _ => return None,
    };
    c.get(start..)
}

/// Registration containers shared by every program; their own entries may be removed.
const SHARED_CLASS_CONTAINERS: &[&str] = &["CLSID", "TypeLib", "AppID", "Interface", "Applications", "MIME", "Installer"];

/// Shell registrations that apply to every file, folder or file type: never deleted as keys.
const SHARED_CLASS_SUBTREES: &[&str] =
    &["*", "AllFilesystemObjects", "Directory", "Drive", "Folder", "SystemFileAssociations", "Unknown", "DesktopBackground"];

/// Why a key below a file-association root must not be deleted, if it must not.
fn shared_class(rel: &[String]) -> Option<&'static str> {
    let first = rel.first()?;
    // One program's own entry inside a shared registration: a verb (`…\shell\<verb>`) or a
    // shell extension (`…\shellex\<handler type>\<name>`).
    let own_entry = rel.iter().enumerate().skip(1).any(|(i, c)| {
        (c.eq_ignore_ascii_case("shell") && rel.len() > i + 1) || (c.eq_ignore_ascii_case("shellex") && rel.len() > i + 2)
    });
    if own_entry {
        return None;
    }
    if first.starts_with('.') {
        return Some("a file type shared by every program that opens it (only its values may change)");
    }
    if SHARED_CLASS_SUBTREES.iter().any(|s| first.eq_ignore_ascii_case(s)) {
        return Some("a shell registration shared by every file or folder");
    }
    if rel.len() == 1 && SHARED_CLASS_CONTAINERS.iter().any(|s| first.eq_ignore_ascii_case(s)) {
        return Some("a registration list shared by every program");
    }
    None
}

/// Validates registry targets.
#[derive(Debug, Clone)]
pub struct RegistryGuard {
    scope: Option<RegistryPath>,
}

impl RegistryGuard {
    pub fn new(scope: &Scope) -> Self {
        Self {
            scope: match scope {
                Scope::Folder(f) => Some(f.registry_key.clone()),
                Scope::Computer => None,
            },
        }
    }

    pub fn scope_key(&self) -> Option<&RegistryPath> {
        self.scope.as_ref()
    }

    fn protected(path: &RegistryPath, deleting_key: bool) -> Option<&'static str> {
        if path.hive == Hive::ClassesRoot && path.depth() <= 1 {
            return Some("file associations root");
        }
        if path.hive == Hive::LocalMachine
            && path.components.first().is_some_and(|c| c.eq_ignore_ascii_case("SYSTEM"))
        {
            // Only an individual service's key may be changed: SYSTEM\CurrentControlSet\Services\<name>.
            let is_service_key = path.depth() >= 4
                && path.components[1].eq_ignore_ascii_case("CurrentControlSet")
                && path.components[2].eq_ignore_ascii_case("Services");
            if !is_service_key {
                return Some("system configuration");
            }
        }
        for (text, why) in PROTECTED_REGISTRY_SUBTREES {
            if path.is_within(&RegistryPath::parse(text).expect("valid constant")) {
                return Some(why);
            }
        }
        if deleting_key && let Some(rel) = classes_relative(path) {
            if let Some(why) = shared_class(rel) {
                return Some(why);
            }
        }
        if deleting_key {
            if path.depth() < 2 {
                return Some("a top-level key");
            }
            for (text, why) in PROTECTED_REGISTRY_KEYS {
                let p = RegistryPath::parse(text).expect("valid constant");
                if p.hive == path.hive && p.components.len() == path.components.len() && path.is_within(&p) {
                    return Some(why);
                }
            }
        }
        None
    }

    /// Checks a key that would be deleted (`deleting_key`) or a key whose values would change.
    pub fn check(&self, path: &RegistryPath, deleting_key: bool) -> Result<(), Refusal> {
        if let Some(scope) = &self.scope {
            let inside = if deleting_key { path.is_within(scope) && path != scope } else { path.is_within(scope) };
            if !inside {
                return Err(Refusal::OutsideRegistryScope { path: path.to_string(), scope: scope.to_string() });
            }
        }
        if let Some(reason) = Self::protected(path, deleting_key) {
            return Err(Refusal::ProtectedRegistry { path: path.to_string(), reason });
        }
        Ok(())
    }
}

/// Task Scheduler folders whose tasks are never deleted.
const PROTECTED_TASK_FOLDERS: &[(&str, &str)] = &[(r"\Microsoft", "a Windows task")];

/// Validates scheduled tasks before they are deleted. In folder isolation only tasks in the
/// test task folder may change (as only the test registry key may); everywhere, Windows' own
/// tasks and tasks that start a Windows program are kept.
#[derive(Debug, Clone)]
pub struct TaskGuard {
    isolated: bool,
}

fn task_components(path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix('\\')?;
    let parts: Vec<String> = rest.split('\\').map(str::to_lowercase).collect();
    let valid = !rest.is_empty() && !path.contains('/') && parts.iter().all(|p| !p.is_empty() && p != "." && p != "..");
    valid.then_some(parts)
}

impl TaskGuard {
    pub fn new(scope: &Scope) -> Self {
        Self::isolated(scope.is_isolated())
    }

    /// For callers that know only whether the scope is a folder.
    pub fn isolated(isolated: bool) -> Self {
        Self { isolated }
    }

    /// The only task folder whose tasks may change, in folder isolation.
    pub fn scope_folder(&self) -> Option<&'static str> {
        self.isolated.then_some(TEST_TASK_FOLDER)
    }

    /// Checks a task (full path such as `\Contoso\Updater`) that would be deleted, with the
    /// programs its actions start (quotes removed, variables expanded).
    pub fn check(&self, task_path: &str, programs: &[PathBuf], paths: &PathGuard) -> Result<(), Refusal> {
        let parts = task_components(task_path).ok_or_else(|| Refusal::InvalidTask(task_path.to_owned()))?;
        let starts_with = |folder: &str| {
            let f = task_components(folder).expect("valid constant");
            parts.len() > f.len() && parts[..f.len()] == f[..]
        };
        if let Some(scope) = self.scope_folder()
            && !starts_with(scope)
        {
            return Err(Refusal::OutsideTaskScope { path: task_path.to_owned(), scope: scope.to_owned() });
        }
        let protected = |reason: String| Refusal::ProtectedTask { path: task_path.to_owned(), reason };
        for (folder, why) in PROTECTED_TASK_FOLDERS {
            if starts_with(folder) {
                return Err(protected((*why).to_owned()));
            }
        }
        for program in programs {
            if require_absolute(program).is_err() {
                return Err(protected(format!(
                    "it starts {}, found on the search path (usually a Windows program)",
                    program.display()
                )));
            }
            if let Some(reason) = paths.protected.check(&fold(program)) {
                return Err(protected(format!("it starts {}, in {reason}", program.display())));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(s: &str) -> RegistryPath {
        RegistryPath::parse(s).unwrap()
    }

    #[test]
    fn textual_folding_and_containment() {
        assert!(within(r"c:\a\b", r"c:\a"));
        assert!(!within(r"c:\ab", r"c:\a"));
        assert!(within(r"c:\a", r"c:\"));
        assert!(!strictly_within(r"c:\a", r"c:\a"));
        assert_eq!(fold(Path::new(r"C:\A\B\")), r"c:\a\b");
        assert_eq!(fold(Path::new(r"C:\")), r"c:\");
    }

    #[test]
    fn relative_and_device_paths_are_refused() {
        assert!(matches!(require_absolute(Path::new(r"a\b")), Err(Refusal::NotAbsolute(_))));
        assert!(matches!(require_absolute(Path::new(r"C:a")), Err(Refusal::NotAbsolute(_))));
        assert!(matches!(require_absolute(Path::new(r"\\server\share\x")), Err(Refusal::NotAbsolute(_))));
        assert!(matches!(require_absolute(Path::new(r"\\.\PhysicalDrive0")), Err(Refusal::NotAbsolute(_))));
        assert!(matches!(require_absolute(Path::new(r"C:\a\..\Windows")), Err(Refusal::RelativeComponent(_))));
        assert!(require_absolute(Path::new(r"C:\a\b")).is_ok());
        assert!(require_absolute(Path::new(r"\\?\C:\a\b")).is_ok());
    }

    #[test]
    fn registry_scope_and_protection() {
        let guard = RegistryGuard::new(&Scope::folder(r"C:\T"));
        assert!(guard.check(&reg(r"HKCU\Software\WindowsManagerTest\App"), true).is_ok());
        assert!(guard.check(&reg(r"HKCU\Software\WindowsManagerTest"), false).is_ok(), "values of the root");
        assert!(guard.check(&reg(r"HKCU\Software\WindowsManagerTest"), true).is_err(), "the root itself");
        assert!(matches!(
            guard.check(&reg(r"HKCU\Software\Other"), true),
            Err(Refusal::OutsideRegistryScope { .. })
        ));

        let computer = RegistryGuard::new(&Scope::Computer);
        assert!(computer.check(&reg(r"HKLM\SOFTWARE\Contoso"), true).is_ok());
        assert!(computer.check(&reg(r"HKLM\SOFTWARE\WOW6432Node\Contoso\App"), true).is_ok());
        for bad in [
            r"HKLM\SOFTWARE",
            r"HKLM\SOFTWARE\Microsoft",
            r"HKLM\SAM\Domains",
            r"HKLM\SECURITY\Policy",
            r"HKLM\SYSTEM\CurrentControlSet\Control",
            r"HKLM\SYSTEM\CurrentControlSet\Services",
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            r"HKCR\.txt",
        ] {
            assert!(computer.check(&reg(bad), true).is_err(), "{bad} must be protected");
        }
        assert!(computer.check(&reg(r"HKLM\SYSTEM\CurrentControlSet\Services\ContosoUpdater"), true).is_ok());
        // Values inside a startup list may change; the list key itself may not be deleted.
        assert!(computer.check(&reg(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"), false).is_ok());
        assert!(computer.check(&reg(r"HKLM\SECURITY\Policy"), false).is_err());
    }

    #[test]
    fn shared_association_and_com_keys_are_kept() {
        let computer = RegistryGuard::new(&Scope::Computer);
        for ok in [
            r"HKLM\SOFTWARE\Classes\Contoso.Document",
            r"HKCU\Software\Classes\Contoso.Document\shell\open",
            r"HKLM\SOFTWARE\Classes\CLSID\{0E5AAE11-A475-4C5B-AB00-C66DE400274E}",
            r"HKLM\SOFTWARE\WOW6432Node\Classes\CLSID\{0E5AAE11-A475-4C5B-AB00-C66DE400274E}",
            r"HKU\S-1-5-21-1\Software\Classes\Applications\contoso.exe",
            // An application's own context-menu entries in shared registrations.
            r"HKLM\SOFTWARE\Classes\*\shell\ContosoScan",
            r"HKLM\SOFTWARE\Classes\*\shellex\ContextMenuHandlers\Contoso",
            r"HKCU\Software\Classes\Directory\Background\shell\Contoso",
            r"HKLM\SOFTWARE\Classes\SystemFileAssociations\.jpg\shell\Contoso\command",
            r"HKCU\Software\Classes\.ctd\shell\Contoso",
        ] {
            assert!(computer.check(&reg(ok), true).is_ok(), "{ok}");
        }
        for kept in [
            r"HKLM\SOFTWARE\Classes\.txt",
            r"HKCU\Software\Classes\.txt\OpenWithProgids",
            r"HKLM\SOFTWARE\Classes\CLSID",
            r"HKLM\SOFTWARE\WOW6432Node\Classes\TypeLib",
            r"HKLM\SOFTWARE\Classes\Applications",
            r"HKLM\SOFTWARE\Classes\*",
            r"HKLM\SOFTWARE\Classes\*\shell",
            r"HKLM\SOFTWARE\Classes\*\shellex\ContextMenuHandlers",
            r"HKCU\Software\Classes\Directory\Background",
            r"HKLM\SOFTWARE\Classes\SystemFileAssociations\.jpg",
            r"HKCR\.txt\OpenWithProgids",
            r"HKCR\CLSID",
        ] {
            assert!(matches!(computer.check(&reg(kept), true), Err(Refusal::ProtectedRegistry { .. })), "{kept}");
        }
        // Values in a shared file type (OpenWithProgids entries) may change.
        assert!(computer.check(&reg(r"HKCU\Software\Classes\.txt\OpenWithProgids"), false).is_ok());
    }

    #[test]
    fn scheduled_tasks_scope_and_protection() {
        let dir = tempfile::tempdir().unwrap();
        let isolated = Scope::folder(dir.path());
        let paths = PathGuard::new(&isolated, None).unwrap();
        let app = dir.path().join(r"Contoso\updater.exe");
        let tasks = TaskGuard::new(&isolated);
        assert_eq!(tasks.scope_folder(), Some(r"\WindowsManagerTest"));
        assert!(tasks.check(r"\WindowsManagerTest\Contoso Updater", std::slice::from_ref(&app), &paths).is_ok());
        assert!(tasks.check(r"\windowsmanagertest\Sub\Task", &[], &paths).is_ok(), "case-insensitive");
        assert!(matches!(tasks.check(r"\Contoso Updater", std::slice::from_ref(&app), &paths), Err(Refusal::OutsideTaskScope { .. })));
        assert!(matches!(tasks.check(r"\WindowsManagerTestX\T", &[], &paths), Err(Refusal::OutsideTaskScope { .. })));
        assert!(tasks.check(r"\WindowsManagerTest", &[], &paths).is_err(), "the folder itself");
        for bad in [r"WindowsManagerTest\T", r"\WindowsManagerTest\..\T", r"\WindowsManagerTest\\T", r"\WindowsManagerTest/T", ""] {
            assert!(matches!(tasks.check(bad, &[], &paths), Err(Refusal::InvalidTask(_))), "{bad}");
        }

        let computer = TaskGuard::new(&Scope::Computer);
        let paths = PathGuard::new(&Scope::Computer, None).unwrap();
        assert_eq!(computer.scope_folder(), None);
        assert!(computer.check(r"\Contoso\Updater", &[PathBuf::from(r"C:\Program Files\Contoso\updater.exe")], &paths).is_ok());
        assert!(matches!(computer.check(r"\Microsoft\Windows\Defrag\ScheduledDefrag", &[], &paths), Err(Refusal::ProtectedTask { .. })));
        let windir = known_folder(KnownFolder::Windows).unwrap();
        for program in [windir.join(r"System32\rundll32.exe"), PathBuf::from("rundll32.exe"), PathBuf::from(r"Tools\x.exe")] {
            let r = computer.check(r"\Contoso\Updater", std::slice::from_ref(&program), &paths);
            assert!(matches!(r, Err(Refusal::ProtectedTask { .. })), "{} -> {r:?}", program.display());
        }
    }
}
