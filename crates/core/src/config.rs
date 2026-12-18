//! The settings file, `windows-manager.ini`, beside the programs.
//!
//! A plain text file of `key = value` lines that the desktop application and the service both
//! read at start. It holds only the isolation choice and the theme: nothing secret. The file
//! wins over the choice saved in the index; the command line wins over the file. When the
//! choice is changed in the window the file is rewritten, keeping its comments and any line it
//! does not manage, so the next start agrees with what was last chosen.

use std::path::{Path, PathBuf};

use crate::scope::Scope;

pub const FILE_NAME: &str = "windows-manager.ini";

/// What a settings file says. A key that is absent leaves the saved choice alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// `isolation = on | off`.
    pub isolation: Option<bool>,
    /// `folder = <path>`: the folder to isolate to. Kept while isolation is off, so turning it
    /// back on returns to the same folder.
    pub folder: Option<PathBuf>,
    /// `theme = system | light | dark`.
    pub theme: Option<String>,
}

/// What the file asks for the scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRequest {
    /// The file says nothing about the scope.
    Unspecified,
    /// Isolation on, to this folder (not yet validated).
    Folder(PathBuf),
    /// Isolation on, but no folder is named: the user must choose one.
    NeedFolder,
    /// Isolation off: the whole computer.
    Computer,
}

impl Config {
    pub fn scope_request(&self) -> ScopeRequest {
        match (self.isolation, &self.folder) {
            (Some(false), _) => ScopeRequest::Computer,
            (Some(true) | None, Some(f)) => ScopeRequest::Folder(f.clone()),
            (Some(true), None) => ScopeRequest::NeedFolder,
            (None, None) => ScopeRequest::Unspecified,
        }
    }
}

/// The file's default place: beside the running program.
pub fn default_path() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|d| d.join(FILE_NAME))
}

fn parse_switch(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// Splits a `key = value` line; `None` for blank lines, comments and `[section]` headers.
fn key_value(line: &str) -> Option<Result<(String, &str), ()>> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with(';') || (t.starts_with('[') && t.ends_with(']')) {
        return None;
    }
    let Some((k, v)) = t.split_once('=') else { return Some(Err(())) };
    let v = v.trim();
    let v = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(v);
    Some(Ok((k.trim().to_ascii_lowercase(), v)))
}

/// Reads the text of a settings file. Mistakes are reported with their line number rather than
/// skipped, so a typing error never silently leaves isolation in an unexpected state.
pub fn parse(text: &str) -> Result<Config, String> {
    let mut c = Config::default();
    for (n, line) in text.lines().enumerate() {
        let line_no = n + 1;
        let Some(kv) = key_value(line.trim_start_matches('\u{feff}')) else { continue };
        let (key, value) = kv.map_err(|()| format!("line {line_no}: expected key = value"))?;
        match key.as_str() {
            "isolation" => {
                c.isolation = Some(parse_switch(value).ok_or_else(|| format!("line {line_no}: isolation must be on or off, not {value:?}"))?);
            }
            "folder" => c.folder = (!value.is_empty()).then(|| PathBuf::from(value)),
            "theme" => {
                let v = value.to_ascii_lowercase();
                if !matches!(v.as_str(), "system" | "light" | "dark") {
                    return Err(format!("line {line_no}: theme must be system, light or dark, not {value:?}"));
                }
                c.theme = Some(v);
            }
            other => return Err(format!("line {line_no}: unknown setting {other:?} (known: isolation, folder, theme)")),
        }
    }
    if c.isolation == Some(true)
        && let Some(f) = &c.folder
        && !f.is_absolute()
    {
        return Err(format!("folder must be a full path such as C:\\WMTest, not {:?}", f.display().to_string()));
    }
    Ok(c)
}

/// Text for a new settings file.
pub const TEMPLATE: &str = "\
# Windows Manager settings. Read by windows-manager.exe and the service when they start.
# The command line (--scope, --computer) wins over this file; this file wins over the choice
# saved by the window. Changing isolation or the theme in the window updates this file.
#
# isolation = on   keeps indexing, search, disk analysis and removal inside `folder`, and
#                  registry work inside HKEY_CURRENT_USER\\Software\\WindowsManagerTest.
# isolation = off  works on the whole computer: all fixed drives and the registry (the default).
isolation = off
# The folder to isolate to (a full path). Kept when isolation is off.
folder =
# theme = system | light | dark
theme = system
";

/// Sets `key = value` lines in `text`: an existing line for the key is replaced in place (the
/// first one; later duplicates are removed), a missing key is appended. Everything else stays.
pub fn update(text: &str, changes: &[(&str, &str)]) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for (key, value) in changes {
        let mut found = false;
        lines.retain_mut(|line| {
            let matches = matches!(key_value(line), Some(Ok((k, _))) if k == *key);
            if !matches {
                return true;
            }
            if found {
                return false;
            }
            found = true;
            *line = format!("{key} = {value}");
            true
        });
        if !found {
            lines.push(format!("{key} = {value}"));
        }
    }
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}

/// Reads the file; `Ok(None)` if there is none.
pub fn read(path: &Path) -> Result<Option<Config>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).map(Some).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} could not be read: {e}", path.display())),
    }
}

/// Writes `changes` into the file (creating it from [`TEMPLATE`] if needed), through a
/// temporary file and a rename so a crash never leaves half a file.
pub fn write(path: &Path, changes: &[(&str, &str)]) -> Result<(), String> {
    let current = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TEMPLATE.to_owned(),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    let text = update(&current, changes);
    let temp = path.with_extension("ini.tmp");
    std::fs::write(&temp, text.as_bytes()).map_err(|e| format!("{} could not be written: {e}", temp.display()))?;
    std::fs::rename(&temp, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        format!("{} could not be replaced: {e}", path.display())
    })
}

/// The scope the file asks for, checked exactly as one chosen in the window; `None` when the
/// file leaves the choice to the saved setting or to the user. Touches nothing.
pub fn requested_scope(request: &ScopeRequest, data_directory: Option<&Path>) -> Result<Option<Scope>, String> {
    Ok(match request {
        ScopeRequest::Unspecified | ScopeRequest::NeedFolder => None,
        ScopeRequest::Computer => Some(Scope::Computer),
        ScopeRequest::Folder(f) => {
            let checked = crate::guard::validate_scope_folder(f, data_directory).map_err(|e| format!("The folder in {FILE_NAME}, {}, cannot be used: {e}", f.display()))?;
            Some(Scope::folder(checked))
        }
    })
}

/// The note logged when the file changes the saved scope.
pub fn scope_note(scope: &Scope) -> String {
    format!("Scope set from {FILE_NAME}. {}", scope.describe())
}

/// Applies what the file asks for the scope to the index's saved choice. Returns the scope now
/// in force, or `None` when the file leaves the choice to the saved setting or to the user.
pub fn apply(db: &mut wm_database::Database, request: &ScopeRequest, data_directory: Option<&Path>) -> Result<Option<Scope>, String> {
    let Some(scope) = requested_scope(request, data_directory)? else { return Ok(None) };
    crate::settings::save_scope_if_changed(db, &scope, &scope_note(&scope))?;
    Ok(Some(scope))
}

/// What to do at start when neither the command line nor the file has settled the scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartChoice {
    /// Use this scope; `record` writes it to the settings file.
    Use { scope: Scope, record: bool },
    /// The file asks for isolation but names no folder, and none is saved: ask for one.
    AskForFolder,
}

/// Isolation is off unless something asks for it: with nothing saved and nothing in the file,
/// the whole computer is used (and written to the file, so the choice can be seen and changed).
pub fn start_choice(request: &ScopeRequest, saved: Option<Scope>, file_exists: bool) -> StartChoice {
    match (request, saved) {
        (ScopeRequest::NeedFolder, Some(s)) if s.is_isolated() => StartChoice::Use { scope: s, record: true },
        (ScopeRequest::NeedFolder, _) => StartChoice::AskForFolder,
        (_, Some(s)) => StartChoice::Use { scope: s, record: !file_exists },
        (_, None) => StartChoice::Use { scope: Scope::Computer, record: true },
    }
}

/// The lines that record `scope` (the folder line only when isolated, so the last folder is
/// remembered when isolation is turned off).
pub fn scope_changes(scope: &Scope) -> Vec<(&'static str, String)> {
    match scope.folder_path() {
        Some(f) => vec![("isolation", "on".into()), ("folder", f.display().to_string())],
        None => vec![("isolation", "off".into())],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_settings_and_ignores_comments() {
        let c = parse("\u{feff}# comment\n[general]\n; also a comment\n\nIsolation = OFF\nfolder = \"C:\\WM Test\"\ntheme=Dark\n").unwrap();
        assert_eq!(c, Config { isolation: Some(false), folder: Some(PathBuf::from(r"C:\WM Test")), theme: Some("dark".into()) });
        assert_eq!(c.scope_request(), ScopeRequest::Computer);
        assert_eq!(parse(TEMPLATE).unwrap().scope_request(), ScopeRequest::Computer, "isolation is off by default");
        assert_eq!(parse("isolation = on").unwrap().scope_request(), ScopeRequest::NeedFolder);
        assert_eq!(parse("").unwrap().scope_request(), ScopeRequest::Unspecified);
        assert_eq!(parse("folder = C:\\T").unwrap().scope_request(), ScopeRequest::Folder(PathBuf::from(r"C:\T")));
        assert_eq!(parse("isolation = yes\nfolder = C:\\T").unwrap().scope_request(), ScopeRequest::Folder(PathBuf::from(r"C:\T")));
    }

    #[test]
    fn mistakes_are_reported_with_the_line() {
        assert_eq!(parse("isolation = maybe").unwrap_err(), "line 1: isolation must be on or off, not \"maybe\"");
        assert!(parse("# x\nisolaton = off").unwrap_err().starts_with("line 2: unknown setting \"isolaton\""));
        assert!(parse("theme = blue").unwrap_err().contains("system, light or dark"));
        assert!(parse("isolation off").unwrap_err().contains("key = value"));
        assert!(parse("isolation = on\nfolder = WMTest").unwrap_err().contains("full path"));
    }

    #[test]
    fn updating_keeps_comments_and_other_lines() {
        let before = "# my notes\nisolation = on # not a comment: part of the value\nfolder = C:\\A\n[x]\n";
        let after = update("# my notes\nisolation = on\nfolder = C:\\A\nisolation = on\n[x]\n", &[("isolation", "off"), ("theme", "light")]);
        assert_eq!(after, "# my notes\r\nisolation = off\r\nfolder = C:\\A\r\n[x]\r\ntheme = light\r\n");
        let c = parse(&update(before, &[("isolation", "off")])).unwrap();
        assert_eq!((c.isolation, c.folder), (Some(false), Some(PathBuf::from(r"C:\A"))));
        // A commented-out key is not a setting: the value is appended.
        assert!(update("# isolation = on\n", &[("isolation", "off")]).ends_with("isolation = off\r\n"));
    }

    #[test]
    fn the_file_sets_the_saved_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = wm_database::Database::open(&tmp.path().join("i.db")).unwrap();
        let folder = tmp.path().join("Test");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(apply(&mut db, &ScopeRequest::Unspecified, None).unwrap(), None);
        assert_eq!(crate::settings::load_scope(&db).unwrap(), None);
        let s = apply(&mut db, &ScopeRequest::Folder(folder.clone()), None).unwrap().unwrap();
        assert!(s.is_isolated());
        assert_eq!(crate::settings::load_scope(&db).unwrap(), Some(s));
        assert_eq!(apply(&mut db, &ScopeRequest::NeedFolder, None).unwrap(), None, "the user is asked");
        assert_eq!(apply(&mut db, &ScopeRequest::Computer, None).unwrap(), Some(Scope::Computer));
        assert_eq!(crate::settings::load_scope(&db).unwrap(), Some(Scope::Computer));
        let missing = apply(&mut db, &ScopeRequest::Folder(tmp.path().join("missing")), None).unwrap_err();
        assert!(missing.contains("cannot be used"), "{missing}");
        assert_eq!(crate::settings::load_scope(&db).unwrap(), Some(Scope::Computer), "a bad folder changes nothing");
    }

    #[test]
    fn the_requested_scope_is_checked_without_touching_the_index() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("Test");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(requested_scope(&ScopeRequest::Unspecified, None).unwrap(), None);
        assert_eq!(requested_scope(&ScopeRequest::NeedFolder, None).unwrap(), None);
        assert_eq!(requested_scope(&ScopeRequest::Computer, None).unwrap(), Some(Scope::Computer));
        assert!(requested_scope(&ScopeRequest::Folder(folder), None).unwrap().unwrap().is_isolated());
        let missing = requested_scope(&ScopeRequest::Folder(tmp.path().join("missing")), None).unwrap_err();
        assert!(missing.contains("cannot be used"), "{missing}");
    }

    #[test]
    fn isolation_is_off_unless_asked_for() {
        let folder = Scope::folder(r"C:\WMTest");
        let use_ = |scope: Scope, record: bool| StartChoice::Use { scope, record };
        // First start, no file: the whole computer, written to a new file.
        assert_eq!(start_choice(&ScopeRequest::Unspecified, None, false), use_(Scope::Computer, true));
        // A saved choice stays; it is written out only if there is no file yet.
        assert_eq!(start_choice(&ScopeRequest::Unspecified, Some(folder.clone()), true), use_(folder.clone(), false));
        assert_eq!(start_choice(&ScopeRequest::Unspecified, Some(folder.clone()), false), use_(folder.clone(), true));
        // "isolation = on" without a folder: the saved folder, else ask.
        assert_eq!(start_choice(&ScopeRequest::NeedFolder, Some(folder.clone()), true), use_(folder, true));
        assert_eq!(start_choice(&ScopeRequest::NeedFolder, Some(Scope::Computer), true), StartChoice::AskForFolder);
        assert_eq!(start_choice(&ScopeRequest::NeedFolder, None, true), StartChoice::AskForFolder);
    }

    #[test]
    fn writes_through_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert_eq!(read(&path).unwrap(), None);
        let scope = Scope::folder(r"C:\WMTest");
        let changes = scope_changes(&scope);
        let changes: Vec<(&str, &str)> = changes.iter().map(|(k, v)| (*k, v.as_str())).collect();
        write(&path, &changes).unwrap();
        let c = read(&path).unwrap().unwrap();
        assert_eq!(c.scope_request(), ScopeRequest::Folder(PathBuf::from(r"C:\WMTest")));
        assert_eq!(c.theme.as_deref(), Some("system"), "new files start from the template");
        write(&path, &[("isolation", "off")]).unwrap();
        let c = read(&path).unwrap().unwrap();
        assert_eq!((c.scope_request(), c.folder), (ScopeRequest::Computer, Some(PathBuf::from(r"C:\WMTest"))));
        assert!(std::fs::read_to_string(&path).unwrap().contains("# Windows Manager settings."));
        assert!(!path.with_extension("ini.tmp").exists());
        std::fs::write(&path, "isolation = sometimes").unwrap();
        assert!(read(&path).unwrap_err().contains("isolation must be on or off"));
    }
}
