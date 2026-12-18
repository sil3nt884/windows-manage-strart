//! Repository policy: Windows Manager must not use shells, scripting runtimes, command-line
//! delegation or browser engines anywhere — production code, build scripts or tests.
//!
//! `tests/workspace.rs` runs these checks over the whole workspace on every `cargo test`.
//! This crate is the only place allowed to spell out the prohibited names, so it is excluded
//! from the scan and is reviewed instead.

use std::path::{Path, PathBuf};

/// A policy violation at a location in the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub file: PathBuf,
    pub line: usize,
    pub rule: &'static str,
    pub excerpt: String,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {} — {}", self.file.display(), self.line, self.rule, self.excerpt.trim())
    }
}

/// Text fragments that indicate a shell, script host or process-spawning shortcut. Matched
/// case-insensitively against every line of every checked file.
const PROHIBITED_TEXT: &[(&str, &str)] = &[
    ("powershell", "PowerShell is prohibited"),
    ("pwsh", "PowerShell is prohibited"),
    ("system.management.automation", "embedded PowerShell engine is prohibited"),
    ("cmd.exe", "the command interpreter is prohibited"),
    ("command.com", "the command interpreter is prohibited"),
    ("cscript", "Windows Script Host is prohibited"),
    ("wscript", "Windows Script Host is prohibited"),
    ("mshta", "HTML application host is prohibited"),
    ("process::command", "std::process::Command is prohibited; use the audited CreateProcessW wrapper"),
    ("command::new", "std::process::Command is prohibited; use the audited CreateProcessW wrapper"),
    ("winexec", "WinExec is prohibited"),
    ("libc::system", "C runtime system() is prohibited"),
    ("_wsystem", "C runtime system() is prohibited"),
    ("_popen", "C runtime popen() is prohibited"),
    ("_wpopen", "C runtime popen() is prohibited"),
];

/// Programs that only run other code (interpreters, script hosts, DLL entry points). Windows
/// Manager refuses any registered command that would start one of these. Listed here, the one
/// reviewed place allowed to name them; the application imports the list.
pub const REFUSED_PROGRAMS: &[&str] = &[
    "cmd.exe", "powershell.exe", "pwsh.exe", "powershell_ise.exe", "wscript.exe", "cscript.exe", "mshta.exe",
    "rundll32.exe", "regsvr32.exe", "bash.exe", "wsl.exe", "conhost.exe", "forfiles.exe", "schtasks.exe",
    "explorer.exe", "msbuild.exe", "installutil.exe", "regasm.exe", "regsvcs.exe", "certutil.exe", "bitsadmin.exe",
];

/// Hostile uninstall commands used by tests to prove they are refused (built here so test code
/// elsewhere never spells out an interpreter invocation).
pub fn hostile_commands() -> Vec<String> {
    vec![
        r"C:\Windows\System32\cmd.exe /c del C:\ /s".to_owned(),
        r"cmd /c rd /s /q C:\".to_owned(),
        "powershell -enc AAAA".to_owned(),
        r#""C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe" -File x.ps1"#.to_owned(),
        r"C:\Windows\System32\rundll32.exe shell32.dll,Control_RunDLL".to_owned(),
        "wscript.exe uninstall.vbs".to_owned(),
        "mshta.exe http://example.invalid/x.hta".to_owned(),
        "regsvr32 /u /s scrobj.dll".to_owned(),
    ]
}

/// Script file extensions, flagged when they end a string literal (`".ps1"`, `"x.bat"`).
const SCRIPT_EXTENSIONS: &[&str] =
    &["ps1", "psm1", "psd1", "bat", "cmd", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta"];

/// Crates that provide shells, process-spawning shortcuts, scripting runtimes or browser engines.
const PROHIBITED_CRATES: &[&str] = &[
    "powershell_script",
    "powershell-script",
    "run_script",
    "run-script",
    "duct",
    "xshell",
    "cmd_lib",
    "subprocess",
    "rhai",
    "mlua",
    "rlua",
    "boa_engine",
    "deno_core",
    "v8",
    "wry",
    "webview2",
    "webview2-com",
    "webview2-com-sys",
    "tauri",
    "cef",
];

/// Files checked line by line.
const CHECKED_EXTENSIONS: &[&str] = &["rs", "toml", "sql", "manifest", "json", "yml", "yaml", "xml"];

/// Paths relative to the workspace root that are not scanned, with the reason.
const EXCLUDED: &[(&str, &str)] = &[
    ("target", "build output"),
    (".git", "version control metadata"),
    ("docs", "documentation describes the prohibitions in prose"),
    ("crates/repo-policy", "defines the prohibited names; reviewed instead of scanned"),
    ("clippy.toml", "configures the Command prohibition"),
];

/// Checks one source file's text.
pub fn check_source(file: &Path, text: &str) -> Vec<Violation> {
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let lower = line.to_ascii_lowercase();
        let mut push = |rule: &'static str| {
            found.push(Violation { file: file.to_path_buf(), line: index + 1, rule, excerpt: line.to_owned() });
        };
        for (needle, rule) in PROHIBITED_TEXT {
            if contains_word(&lower, needle) {
                push(rule);
            }
        }
        if ends_string_with_script_extension(&lower) {
            push("script files are prohibited");
        }
    }
    found
}

/// Checks `Cargo.lock` for prohibited packages (direct or transitive).
pub fn check_lockfile(file: &Path, text: &str) -> Vec<Violation> {
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let Some(name) = line.strip_prefix("name = \"").and_then(|rest| rest.strip_suffix('"')) else {
            continue;
        };
        if PROHIBITED_CRATES.contains(&name) {
            found.push(Violation {
                file: file.to_path_buf(),
                line: index + 1,
                rule: "prohibited dependency (shell, scripting runtime or browser engine)",
                excerpt: line.to_owned(),
            });
        }
    }
    found
}

/// Walks the workspace and returns every violation. Unreadable files are violations too, so a
/// file cannot escape the check by being unreadable.
pub fn check_workspace(root: &Path) -> Vec<Violation> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                found.push(unreadable(&dir, &e));
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path);
            if is_excluded(relative) {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() {
                // Never follow links out of the workspace; a link is itself suspicious here.
                found.push(Violation {
                    file: relative.to_path_buf(),
                    line: 0,
                    rule: "links are not allowed in the workspace",
                    excerpt: String::new(),
                });
            } else if kind.is_dir() {
                stack.push(path);
            } else if let Some(violations) = check_file(root, &path) {
                found.extend(violations);
            }
        }
    }
    found.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    found
}

fn check_file(root: &Path, path: &Path) -> Option<Vec<Violation>> {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    let extension = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();

    if SCRIPT_EXTENSIONS.contains(&extension.as_str()) {
        return Some(vec![Violation {
            file: relative.to_path_buf(),
            line: 0,
            rule: "script files are prohibited in the repository",
            excerpt: name,
        }]);
    }
    let is_lock = name == "cargo.lock";
    if !is_lock && !CHECKED_EXTENSIONS.contains(&extension.as_str()) {
        return None;
    }
    Some(match std::fs::read_to_string(path) {
        Ok(text) if is_lock => check_lockfile(relative, &text),
        Ok(text) => check_source(relative, &text),
        Err(e) => vec![unreadable(relative, &e)],
    })
}

fn unreadable(path: &Path, e: &std::io::Error) -> Violation {
    Violation { file: path.to_path_buf(), line: 0, rule: "file could not be checked", excerpt: e.to_string() }
}

fn is_excluded(relative: &Path) -> bool {
    let normalized = relative.to_string_lossy().replace('\\', "/");
    EXCLUDED.iter().any(|(prefix, _)| normalized == *prefix || normalized.starts_with(&format!("{prefix}/")))
}

/// Substring match that does not fire inside a longer identifier (e.g. "pwsh" in "upwshift").
fn contains_word(haystack: &str, needle: &str) -> bool {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let at = start + pos;
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + needle.len()..].chars().next();
        let needle_starts_ident = needle.chars().next().is_some_and(is_ident);
        let needle_ends_ident = needle.chars().next_back().is_some_and(is_ident);
        let left_ok = !needle_starts_ident || !before.is_some_and(is_ident);
        let right_ok = !needle_ends_ident || !after.is_some_and(is_ident);
        if left_ok && right_ok {
            return true;
        }
        start = at + needle.len();
    }
    false
}

fn ends_string_with_script_extension(lower_line: &str) -> bool {
    SCRIPT_EXTENSIONS.iter().any(|ext| {
        let dotted = format!(".{ext}");
        [format!("{dotted}\""), format!("{dotted}'"), format!("{dotted}`")]
            .iter()
            .any(|pattern| lower_line.contains(pattern.as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Vec<&'static str> {
        check_source(Path::new("sample.rs"), text).into_iter().map(|v| v.rule).collect()
    }

    #[test]
    fn prohibited_invocations_are_detected() {
        for sample in [
            r#"let p = "powershell.exe";"#,
            r#"let p = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\PowerShell.exe";"#,
            r#"spawn("pwsh", args)"#,
            r#"let shell = "cmd.exe /c del";"#,
            r#"run("CSCRIPT //nologo x")"#,
            r#"use std::process::Command;"#,
            r#"let child = Command::new("x").spawn();"#,
            r#"unsafe { libc::system(cmd) }"#,
            r#"let f = "cleanup.bat";"#,
            r#"let s = "install.PS1";"#,
            r#"let v = 'run.vbs';"#,
            r#"WinExec(cmd, SW_HIDE)"#,
        ] {
            assert!(!rules(sample).is_empty(), "not detected: {sample}");
        }
    }

    #[test]
    fn ordinary_code_is_not_flagged() {
        for sample in [
            "let commander = Commands::default();",
            "fn upwshift() {}",
            "let cmd = parse(uninstall_string);",
            "let p = Path::new(\"setup.exe\");",
            "let name = \"report.json\";",
            "CreateProcessW(app, cmdline)",
            "let batch = writer.next_batch();",
        ] {
            assert!(rules(sample).is_empty(), "false positive: {sample} -> {:?}", rules(sample));
        }
    }

    #[test]
    fn line_numbers_are_reported() {
        let v = check_source(Path::new("a.rs"), "fn a() {}\nlet x = \"pwsh\";\n");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].line, 2);
    }

    #[test]
    fn prohibited_crates_in_lockfile_are_detected() {
        let lock = "[[package]]\nname = \"rusqlite\"\nversion = \"0.44.0\"\n\n[[package]]\nname = \"duct\"\nversion = \"1\"\n\n[[package]]\nname = \"wry\"\n";
        let names: Vec<_> = check_lockfile(Path::new("Cargo.lock"), lock).into_iter().map(|v| v.excerpt).collect();
        assert_eq!(names, vec!["name = \"duct\"", "name = \"wry\""]);
    }

    #[test]
    fn similar_crate_names_are_not_flagged() {
        let lock = "name = \"v8-utils-not\"\nname = \"ductile\"\nname = \"windows\"\n";
        assert!(check_lockfile(Path::new("Cargo.lock"), lock).is_empty());
    }

    #[test]
    fn workspace_scan_finds_script_files_and_respects_exclusions() {
        let root = std::env::temp_dir().join(format!("wm-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("crates/x/src")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("crates/x/src/lib.rs"), "fn ok() {}\n").unwrap();
        std::fs::write(root.join("crates/x/helper.ps1"), "x").unwrap();
        std::fs::write(root.join("docs/notes.md"), "We never use cmd.exe.\n").unwrap();
        std::fs::write(root.join("target/gen.rs"), "let s = \"cmd.exe\";\n").unwrap();
        std::fs::write(root.join("crates/x/build.rs"), "let s = \"cmd.exe\";\n").unwrap();

        let found = check_workspace(&root);
        let files: Vec<String> = found.iter().map(|v| v.file.to_string_lossy().replace('\\', "/")).collect();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(files, vec!["crates/x/build.rs", "crates/x/helper.ps1"], "{found:#?}");
    }
}
