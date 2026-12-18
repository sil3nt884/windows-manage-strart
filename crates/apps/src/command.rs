//! Uninstall commands as registered by installers are untrusted text. They are parsed into an
//! executable and arguments (or an MSI product code) and vetted; nothing is ever handed to a
//! command interpreter, and commands that need one are refused.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Uninstaller {
    /// Run this executable directly with these arguments.
    Executable { exe: PathBuf, args: String },
    /// Remove through the Windows Installer API (`MsiConfigureProductEx`), not msiexec.exe.
    Msi { product_code: String },
}

use wm_repo_policy::REFUSED_PROGRAMS;

/// Expands `%NAME%` references with `lookup`; unknown names are left as written.
pub fn expand_vars(text: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 && after[..end].chars().all(|c| c.is_ascii_alphanumeric() || "_()".contains(c)) => {
                let name = &after[..end];
                match lookup(name) {
                    Some(v) => out.push_str(&v),
                    None => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_guid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && s[1..37].char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

fn msi_product_code(args: &str) -> Option<String> {
    let mut tokens = args.split_whitespace().peekable();
    while let Some(t) = tokens.next() {
        let lower = t.to_ascii_lowercase();
        for flag in ["/x", "/i", "-x", "-i", "/uninstall", "/package"] {
            if let Some(rest) = lower.strip_prefix(flag) {
                let candidate = if rest.is_empty() { tokens.peek().map(|s| s.to_string()) } else { Some(t[flag.len()..].to_owned()) };
                if let Some(c) = candidate.filter(|c| is_guid(c)) {
                    return Some(c.to_ascii_uppercase());
                }
            }
        }
    }
    None
}

/// Parses an (already expanded) command line. `is_file` says whether a path names an existing
/// regular file; it resolves unquoted paths with spaces the way Windows does (shortest existing
/// prefix ending in `.exe`).
pub fn parse(command: &str, is_file: impl Fn(&Path) -> bool) -> Result<Uninstaller, String> {
    let command = command.trim();
    if command.is_empty() {
        return Err("no uninstall command is registered".into());
    }
    let (exe, args) = if let Some(rest) = command.strip_prefix('"') {
        let end = rest.find('"').ok_or("the command has an unclosed quotation mark")?;
        (rest[..end].to_owned(), rest[end + 1..].trim().to_owned())
    } else {
        let mut found = None;
        for (i, _) in command.match_indices(' ').chain(std::iter::once((command.len(), ""))) {
            let candidate = &command[..i];
            if candidate.to_ascii_lowercase().ends_with(".exe") && is_file(Path::new(candidate)) {
                found = Some((candidate.to_owned(), command[i..].trim().to_owned()));
                break;
            }
        }
        match found {
            Some(f) => f,
            None => {
                let first = command.split_whitespace().next().unwrap_or(command).to_owned();
                let rest = command[first.len()..].trim().to_owned();
                (first, rest)
            }
        }
    };
    let file_name = Path::new(&exe).file_name().map(|f| f.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if file_name == "msiexec.exe" || file_name == "msiexec" {
        return msi_product_code(&args)
            .map(|product_code| Uninstaller::Msi { product_code })
            .ok_or_else(|| "a Windows Installer command without a product code is not run".to_owned());
    }
    let bare = file_name.trim_end_matches(".exe");
    if REFUSED_PROGRAMS.iter().any(|p| p.trim_end_matches(".exe") == bare) {
        return Err(format!("the command runs {file_name}, which executes other code; it is not run"));
    }
    if exe.starts_with(r"\\") {
        return Err("uninstallers on network paths are not run".into());
    }
    let p = Path::new(&exe);
    if !(p.is_absolute() && exe.as_bytes().get(1) == Some(&b':')) {
        return Err(format!("the uninstaller path {exe:?} is not a full local path"));
    }
    if !file_name.ends_with(".exe") {
        return Err(format!("{file_name} is not an executable program"));
    }
    if args.contains(['|', '&', '<', '>', '^']) || args.contains("%COMSPEC%") {
        return Err("the arguments contain command-interpreter operators".into());
    }
    if !is_file(p) {
        return Err(format!("the uninstaller {exe} does not exist"));
    }
    Ok(Uninstaller::Executable { exe: PathBuf::from(exe), args })
}

/// Whether a machine-wide uninstaller lives somewhere a standard user could have replaced it
/// (running it elevated would then run their code). `user_dirs` are folded profile/temp roots.
pub fn in_user_writable_location(exe: &Path, user_dirs: &[String]) -> bool {
    let folded = exe.to_string_lossy().to_lowercase();
    user_dirs.iter().any(|d| {
        let d = d.trim_end_matches('\\').to_lowercase();
        folded.starts_with(&format!("{d}\\"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exists(paths: &[&str]) -> impl Fn(&Path) -> bool {
        let set: Vec<String> = paths.iter().map(|p| p.to_lowercase()).collect();
        move |p: &Path| set.contains(&p.to_string_lossy().to_lowercase())
    }

    #[test]
    fn quoted_and_unquoted_paths() {
        let files = exists(&[r"C:\Program Files\Contoso App\unins000.exe", r"C:\Program.exe"]);
        assert_eq!(
            parse(r#""C:\Program Files\Contoso App\unins000.exe" /SILENT"#, &files),
            Ok(Uninstaller::Executable { exe: r"C:\Program Files\Contoso App\unins000.exe".into(), args: "/SILENT".into() })
        );
        assert_eq!(
            parse(r"C:\Program Files\Contoso App\unins000.exe /S /norestart", exists(&[r"C:\Program Files\Contoso App\unins000.exe"])),
            Ok(Uninstaller::Executable { exe: r"C:\Program Files\Contoso App\unins000.exe".into(), args: "/S /norestart".into() })
        );
        // The first prefix ending in .exe that exists wins, as with CreateProcess; a planted
        // C:\Program.exe is not a prefix ending at a space here, so it is not picked.
        let planted = exists(&[r"C:\Program.exe", r"C:\Program Files\Contoso App\unins000.exe"]);
        assert_eq!(
            parse(r"C:\Program Files\Contoso App\unins000.exe /S", &planted),
            Ok(Uninstaller::Executable { exe: r"C:\Program Files\Contoso App\unins000.exe".into(), args: "/S".into() })
        );
    }

    #[test]
    fn msi_commands_become_product_codes() {
        let none = exists(&[]);
        let code = "{12345678-ABCD-ABCD-ABCD-1234567890AB}";
        for cmd in [format!("MsiExec.exe /X{code}"), format!("MsiExec.exe /I{code}"), format!(r"C:\Windows\System32\msiexec.exe /x {code} /qn")] {
            assert_eq!(parse(&cmd, &none), Ok(Uninstaller::Msi { product_code: code.into() }), "{cmd}");
        }
        assert!(parse("MsiExec.exe /X", &none).is_err());
        assert!(parse("MsiExec.exe /X{not-a-guid}", &none).is_err());
    }

    #[test]
    fn interpreters_and_indirect_execution_are_refused() {
        let interpreter = format!(r"C:\Windows\System32\{}", REFUSED_PROGRAMS[0]);
        let dll_host = format!(r"C:\Windows\System32\{}", REFUSED_PROGRAMS[7]);
        let names = [interpreter.as_str(), dll_host.as_str()];
        let files = exists(&names);
        for cmd in wm_repo_policy::hostile_commands() {
            let cmd = cmd.as_str();
            let e = parse(cmd, &files).unwrap_err();
            assert!(e.contains("not run") || e.contains("executes other code"), "{cmd}: {e}");
        }
    }

    #[test]
    fn malformed_or_unsafe_paths_are_refused() {
        let files = exists(&[r"C:\Apps\u.exe", r"\\server\share\u.exe"]);
        assert!(parse("", &files).is_err());
        assert!(parse(r#""C:\Apps\u.exe"#, &files).unwrap_err().contains("unclosed"));
        assert!(parse(r"\\server\share\u.exe /S", &files).unwrap_err().contains("network"));
        assert!(parse(r"u.exe /S", &files).unwrap_err().contains("full local path"));
        assert!(parse(r"C:\Apps\missing.exe", &files).unwrap_err().contains("does not exist"));
        assert!(parse(r#""C:\Apps\u.exe" /S & del C:\x"#, &files).unwrap_err().contains("operators"));
        assert!(parse(r"C:\Apps\readme.txt", &files).is_err());
    }

    #[test]
    fn variables_and_user_writable_locations() {
        let lookup = |n: &str| (n.eq_ignore_ascii_case("ProgramFiles")).then(|| r"C:\Program Files".to_owned());
        assert_eq!(expand_vars(r"%ProgramFiles%\X\u.exe %UNKNOWN% 100%", lookup), r"C:\Program Files\X\u.exe %UNKNOWN% 100%");
        let dirs = vec![r"C:\Users".to_owned(), r"C:\Windows\Temp\".to_owned()];
        assert!(in_user_writable_location(Path::new(r"C:\Users\Dana\AppData\Local\X\u.exe"), &dirs));
        assert!(in_user_writable_location(Path::new(r"c:\windows\temp\setup\u.exe"), &dirs));
        assert!(!in_user_writable_location(Path::new(r"C:\Program Files\X\u.exe"), &dirs));
        assert!(!in_user_writable_location(Path::new(r"C:\UsersX\u.exe"), &dirs));
    }
}
