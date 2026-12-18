//! Windows Manager setup: puts the programs in their folder, starts the Start menu when anyone
//! signs in, lists the application in Settings › Apps, and takes all of it away again.
//!
//! The steps that need an administrator (the service, Program Files, HKEY_LOCAL_MACHINE) take
//! their places from [`Places`], so tests run them against a temporary folder and a disposable
//! key under HKEY_CURRENT_USER. The service itself is handled by `main` with the reviewed
//! wrappers in `wm_windows_api::service`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use wm_windows_api::registry::{self, Root, Value, View};

include!(concat!(env!("OUT_DIR"), "/payload.rs"));

/// The programs setup installs.
pub const PROGRAMS: [&str; 3] = [MANAGER_EXE, START_EXE, SERVICE_EXE];
pub const MANAGER_EXE: &str = "windows-manager.exe";
pub const START_EXE: &str = "windows-manager-start.exe";
pub const SERVICE_EXE: &str = "windows-manager-svc.exe";
/// Setup keeps a copy of itself beside the programs, to remove them later.
pub const SETUP_EXE: &str = "windows-manager-setup.exe";
/// The settings file, read beside the programs.
pub const SETTINGS_FILE: &str = wm_core::config::FILE_NAME;
/// The Run value that starts the Start menu at sign-in (the same name the Start menu's own
/// `--install` uses in the user's Run key).
pub const RUN_VALUE: &str = "WindowsManagerStartMenu";
pub const DISPLAY_NAME: &str = "Windows Manager";
const SHORTCUT: &str = "Windows Manager.lnk";
const FOLDER_NAME: &str = "Windows Manager";

/// The programs to install, with their contents.
#[derive(Debug)]
pub struct Payload {
    files: Vec<(&'static str, Cow<'static, [u8]>)>,
}

impl Payload {
    /// The programs built into this setup, if it was built with them.
    pub fn embedded() -> Option<Self> {
        EMBEDDED.map(|files| Self { files: files.iter().map(|(n, b)| (*n, Cow::Borrowed(*b))).collect() })
    }

    /// The programs in `folder` (a setup built without them, run from where they were built).
    pub fn beside(folder: &Path) -> Result<Self, String> {
        let mut files = Vec::new();
        for name in PROGRAMS {
            let path = folder.join(name);
            let bytes = std::fs::read(&path).map_err(|e| format!("{name} is not in {}: {e}", folder.display()))?;
            files.push((name, Cow::Owned(bytes)));
        }
        Ok(Self { files })
    }

    /// For tests: the given contents.
    pub fn from_files(files: Vec<(&'static str, Vec<u8>)>) -> Self {
        Self { files: files.into_iter().map(|(n, b)| (n, Cow::Owned(b))).collect() }
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.files.iter().map(|(n, _)| *n).collect()
    }

    /// Total size in bytes.
    pub fn size(&self) -> u64 {
        self.files.iter().map(|(_, b)| b.len() as u64).sum()
    }

    /// Writes the programs, and a copy of `setup` as [`SETUP_EXE`], into `folder` (created if
    /// needed). A program in use (running) cannot be overwritten but can be renamed: it is moved
    /// aside, and deleted now if possible, otherwise listed in [`Placed::left_behind`].
    pub fn put(&self, folder: &Path, setup: &Path) -> Result<Placed, String> {
        std::fs::create_dir_all(folder).map_err(|e| format!("{} could not be created: {e}", folder.display()))?;
        let setup_bytes = if same_file(setup, &folder.join(SETUP_EXE)) {
            None
        } else {
            Some(std::fs::read(setup).map_err(|e| format!("{} could not be read: {e}", setup.display()))?)
        };
        let mut placed = Placed::default();
        let files = self.files.iter().map(|(n, b)| (*n, b.as_ref())).chain(setup_bytes.as_deref().map(|b| (SETUP_EXE, b)));
        for (name, bytes) in files {
            replace(folder, name, bytes, &mut placed)?;
        }
        Ok(placed)
    }
}

/// What [`Payload::put`] could not finish at once.
#[derive(Debug, Default)]
pub struct Placed {
    /// Old versions moved aside because they were in use; delete them at the next restart.
    pub left_behind: Vec<PathBuf>,
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Writes `name` through a temporary file and a rename, so a program is never half written.
fn replace(folder: &Path, name: &str, bytes: &[u8], placed: &mut Placed) -> Result<(), String> {
    let target = folder.join(name);
    let new = folder.join(format!("{name}.new"));
    std::fs::write(&new, bytes).map_err(|e| format!("{} could not be written: {e}", new.display()))?;
    if target.exists() && std::fs::remove_file(&target).is_err() {
        let aside = (1..)
            .map(|n| folder.join(format!("{name}.old{n}")))
            .find(|p| !p.exists())
            .unwrap_or_else(|| folder.join(format!("{name}.old")));
        if let Err(e) = std::fs::rename(&target, &aside) {
            let _ = std::fs::remove_file(&new);
            return Err(format!("{} is in use and could not be replaced: {e}", target.display()));
        }
        if std::fs::remove_file(&aside).is_err() {
            placed.left_behind.push(aside);
        }
    }
    std::fs::rename(&new, &target).map_err(|e| format!("{} could not be put in place: {e}", target.display()))
}

/// Copies the settings file from the folder the programs ran from before, unless the new
/// folder already has one. Returns whether it was copied.
pub fn bring_settings(folder: &Path, previous: Option<&Path>) -> Result<bool, String> {
    let Some(previous) = previous else { return Ok(false) };
    let (from, to) = (previous.join(SETTINGS_FILE), folder.join(SETTINGS_FILE));
    if to.exists() || !from.is_file() || same_file(previous, folder) {
        return Ok(false);
    }
    std::fs::copy(&from, &to).map_err(|e| format!("{} could not be copied: {e}", from.display()))?;
    Ok(true)
}

/// The folder of the program a command line starts (quoted or not).
pub fn program_folder(command_line: &str) -> Option<PathBuf> {
    let line = command_line.trim();
    let program = match line.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => line.split(".exe").next().map(|p| p.trim())?,
    };
    if program.is_empty() {
        return None;
    }
    Path::new(program).parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
}

/// Deletes what setup put in `folder` (the programs, its own copy, the settings file), then
/// the folder if it is empty. Files in use are scheduled for deletion at the next restart and
/// returned. Anything else in the folder is left alone.
pub fn remove_programs(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let mut later = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else { return Ok(later) };
    let ours = |name: &str| {
        PROGRAMS.iter().chain([&SETUP_EXE, &SETTINGS_FILE]).any(|p| name.eq_ignore_ascii_case(p) || name.to_ascii_lowercase().starts_with(&format!("{}.", p.to_ascii_lowercase())))
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !ours(&name) {
            continue;
        }
        let path = entry.path();
        if std::fs::remove_file(&path).is_err() {
            wm_windows_api::manage::delete_on_restart(&path).map_err(|e| format!("{} could not be deleted: {e}", path.display()))?;
            later.push(path);
        }
    }
    let empty = std::fs::read_dir(folder).map(|mut d| d.next().is_none()).unwrap_or(false);
    if empty {
        let _ = std::fs::remove_dir(folder);
    } else if !later.is_empty() && std::fs::read_dir(folder).map(|d| d.count() == later.len()).unwrap_or(false) {
        let _ = wm_windows_api::manage::delete_on_restart(folder);
    }
    Ok(later)
}

/// Where setup puts things.
#[derive(Debug, Clone)]
pub struct Places {
    /// The programs' folder.
    pub folder: PathBuf,
    /// Where `run_key` and `uninstall_key` are.
    pub registry: Root,
    /// The Run key whose value starts the Start menu when anyone signs in.
    pub run_key: String,
    /// The application's entry in Settings › Apps (and Programs and Features).
    pub uninstall_key: String,
    /// The Start menu programs folder that gets the Windows Manager shortcut.
    pub shortcuts: PathBuf,
}

impl Places {
    /// This computer: Program Files, HKEY_LOCAL_MACHINE and all users' Start menu.
    pub fn this_computer() -> Result<Self, String> {
        use wm_windows_api::known_folders::{KnownFolder, known_folder};
        Ok(Self {
            folder: known_folder(KnownFolder::ProgramFiles).map_err(|e| e.to_string())?.join(FOLDER_NAME),
            registry: Root::LocalMachine,
            run_key: RUN_KEY.to_owned(),
            uninstall_key: format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{UNINSTALL_ID}"),
            shortcuts: known_folder(KnownFolder::CommonPrograms).map_err(|e| e.to_string())?,
        })
    }

    pub fn program(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// Starts the Start menu at sign-in, lists the application in Settings › Apps, and adds
    /// its Start menu shortcut. Needs COM on this thread (the shortcut).
    pub fn register(&self, version: &str) -> Result<(), String> {
        let text = |e: wm_windows_api::OsError| e.to_string();
        let run = registry::create(self.registry, &self.run_key, View::Native).map_err(text)?;
        run.set_value(&Value::string(RUN_VALUE, &quoted(&self.program(START_EXE)))).map_err(text)?;

        let size_kib = PROGRAMS.iter().chain([&SETUP_EXE]).filter_map(|n| std::fs::metadata(self.program(n)).ok()).map(|m| m.len()).sum::<u64>() / 1024;
        let setup = quoted(&self.program(SETUP_EXE));
        let arp = registry::create(self.registry, &self.uninstall_key, View::Native).map_err(text)?;
        for value in [
            Value::string("DisplayName", DISPLAY_NAME),
            Value::string("DisplayVersion", version),
            Value::string("Publisher", DISPLAY_NAME),
            Value::string("InstallLocation", &self.folder.display().to_string()),
            Value::string("DisplayIcon", &self.program(MANAGER_EXE).display().to_string()),
            Value::string("UninstallString", &format!("{setup} --uninstall")),
            Value::string("QuietUninstallString", &format!("{setup} --uninstall --quiet")),
            Value::dword("NoModify", 1),
            Value::dword("NoRepair", 1),
            Value::dword("EstimatedSize", u32::try_from(size_kib).unwrap_or(u32::MAX)),
        ] {
            arp.set_value(&value).map_err(text)?;
        }

        std::fs::create_dir_all(&self.shortcuts).map_err(|e| format!("{} could not be created: {e}", self.shortcuts.display()))?;
        let manager = self.program(MANAGER_EXE);
        wm_windows_api::shell::create_shortcut(&self.shortcuts.join(SHORTCUT), &manager, "", Some(&self.folder), "Search, disk space, applications and removal")
            .map_err(text)
    }

    /// Undoes [`Places::register`]; what is already gone is not an error.
    pub fn unregister(&self) -> Result<(), String> {
        let text = |e: wm_windows_api::OsError| e.to_string();
        if let Some(run) = registry::open_writable(self.registry, &self.run_key, View::Native).map_err(text)? {
            run.delete_value(RUN_VALUE).map_err(text)?;
        }
        registry::delete_tree(self.registry, &self.uninstall_key, View::Native).map_err(text)?;
        let lnk = self.shortcuts.join(SHORTCUT);
        match std::fs::remove_file(&lnk) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{} could not be deleted: {e}", lnk.display())),
        }
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const UNINSTALL_ID: &str = "WindowsManager";

/// The signed-in user's own sign-in entry and shortcut, made by `windows-manager-start --install`
/// before there was a setup. Setup's entries for everyone replace them.
pub fn remove_per_user_entries() -> Result<(), String> {
    let text = |e: wm_windows_api::OsError| e.to_string();
    if let Some(run) = registry::open_writable(Root::CurrentUser, RUN_KEY, View::Native).map_err(text)? {
        run.delete_value(RUN_VALUE).map_err(text)?;
    }
    let programs = wm_windows_api::known_folders::known_folder(wm_windows_api::known_folders::KnownFolder::Programs).map_err(text)?;
    match std::fs::remove_file(programs.join(SHORTCUT)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// The folder the signed-in user's sign-in entry started the Start menu from, if there is one.
pub fn per_user_start_menu_folder() -> Option<PathBuf> {
    let run = registry::open(Root::CurrentUser, RUN_KEY, View::Native).ok()??;
    program_folder(&run.value(RUN_VALUE).ok()??.as_text()?)
}

fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.display())
}
