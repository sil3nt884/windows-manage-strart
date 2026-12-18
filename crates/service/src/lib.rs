//! Command-line handling of the index host. The executable itself is in `main.rs`.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

use std::time::Duration;

use wm_indexer::scanner::{ScanOptions, ScanTarget};

pub const USAGE: &str = "\
Windows Manager index host

Usage:
  windows-manager-svc --console volumes
      Record this computer's volumes in the index and list them.
  windows-manager-svc --console scan [--volume <C: | mount path | \\\\?\\Volume{...}\\>]... [--low-impact]
      Index the supported volumes (or only the ones named). An unfinished scan resumes.
      Ctrl+C stops the scan so that it resumes next time.

  windows-manager-svc --console run
      Run the indexing engine in this console for the configured scope until Ctrl+C:
      scan if needed, then keep the index current. Serves the control pipe.
  windows-manager-svc --console status
      Ask a running engine (service or console) for its status.
  windows-manager-svc --install
      Register the engine as the service \"WindowsManagerEngine\" (LocalSystem) if it is not
      registered yet, set it to start with Windows (delayed automatic start), and start it
      (restart it if it runs).
  windows-manager-svc --uninstall
      Stop and remove the service. The index is kept.

The scope (folder isolation or the whole computer) is chosen in Windows Manager and stored in
the index; the engine refuses to start until one has been chosen.
";

pub const SERVICE_NAME: &str = "WindowsManagerEngine";
pub const SERVICE_DISPLAY_NAME: &str = "Windows Manager indexing engine";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    Install,
    Uninstall,
    /// Started by the service control manager.
    Service,
    Run,
    Status,
    Volumes,
    Scan { volumes: Vec<String>, low_impact: bool },
}

/// Parses the arguments after the program name.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Command, String> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        None | Some("--help" | "-h" | "/?") => return Ok(Command::Help),
        Some(flag @ ("--install" | "--uninstall" | "--service")) => {
            if let Some(extra) = args.next() {
                return Err(format!("Unexpected argument {extra:?}."));
            }
            return Ok(match flag {
                "--install" => Command::Install,
                "--uninstall" => Command::Uninstall,
                _ => Command::Service,
            });
        }
        Some("--console") => {}
        Some(other) => return Err(format!("Unknown argument {other:?}.")),
    }
    let command = match args.next().as_deref() {
        Some("run") => Command::Run,
        Some("status") => Command::Status,
        Some("volumes") => Command::Volumes,
        Some("scan") => Command::Scan { volumes: Vec::new(), low_impact: false },
        Some("--help" | "-h") | None => return Ok(Command::Help),
        Some(other) => return Err(format!("Unknown command {other:?}.")),
    };
    let mut command = command;
    while let Some(arg) = args.next() {
        match (&mut command, arg.as_str()) {
            (Command::Scan { volumes, .. }, "--volume") => {
                volumes.push(args.next().ok_or("--volume needs a value")?);
            }
            (Command::Scan { low_impact, .. }, "--low-impact") => *low_impact = true,
            (_, other) => return Err(format!("Unexpected argument {other:?}.")),
        }
    }
    Ok(command)
}

/// Normalises a volume selector for comparison: case-insensitive, trailing backslash.
fn normalise(selector: &str) -> String {
    let mut s = selector.replace('/', "\\").to_lowercase();
    if !s.ends_with('\\') {
        s.push('\\');
    }
    s
}

/// Chooses the targets named by `selectors` (all targets when empty). `mounts` gives each target's
/// mount paths by volume id. Unknown selectors are an error, so a typo never scans everything.
pub fn select_targets(
    targets: Vec<ScanTarget>,
    selectors: &[String],
    mounts: impl Fn(i64) -> Vec<String>,
) -> Result<Vec<ScanTarget>, String> {
    if selectors.is_empty() {
        return Ok(targets);
    }
    let mut chosen = Vec::new();
    for selector in selectors {
        let wanted = normalise(selector);
        let found = targets.iter().find(|t| {
            normalise(&t.root_path) == wanted
                || normalise(&t.display_root) == wanted
                || mounts(t.volume_id).iter().any(|m| normalise(m) == wanted)
        });
        match found {
            Some(t) if !chosen.contains(t) => chosen.push(t.clone()),
            Some(_) => {}
            None => return Err(format!("{selector} is not a supported volume on this computer.")),
        }
    }
    Ok(chosen)
}

/// Scan options for the console host.
pub fn scan_options(low_impact: bool) -> ScanOptions {
    if low_impact {
        ScanOptions { workers: Some(1), pace: Duration::from_millis(2), ..ScanOptions::default() }
    } else {
        ScanOptions::default()
    }
}

/// `1234567` → `1,234,567`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wm_windows_api::volume::DeviceKind;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    fn target(id: i64, display: &str) -> ScanTarget {
        ScanTarget {
            volume_id: id,
            root_path: format!("\\\\?\\Volume{{{id}}}\\"),
            display_root: display.to_owned(),
            physical_disk: None,
            device_kind: DeviceKind::Ssd,
        }
    }

    #[test]
    fn parses_commands() {
        assert_eq!(parse(args("")), Ok(Command::Help));
        assert_eq!(parse(args("--console volumes")), Ok(Command::Volumes));
        assert_eq!(
            parse(args("--console scan --volume C: --volume D:\\ --low-impact")),
            Ok(Command::Scan { volumes: vec!["C:".into(), "D:\\".into()], low_impact: true })
        );
        assert!(parse(args("scan")).unwrap_err().contains("Unknown argument"));
        assert_eq!(parse(args("--install")), Ok(Command::Install));
        assert_eq!(parse(args("--uninstall")), Ok(Command::Uninstall));
        assert_eq!(parse(args("--service")), Ok(Command::Service));
        assert_eq!(parse(args("--console run")), Ok(Command::Run));
        assert_eq!(parse(args("--console status")), Ok(Command::Status));
        assert!(parse(args("--install now")).is_err());
        assert!(parse(args("--console scan --volume")).is_err());
        assert!(parse(args("--console volumes --low-impact")).is_err());
        assert!(parse(args("--console delete")).is_err());
    }

    #[test]
    fn selects_targets_by_any_name() {
        let all = vec![target(1, "C:\\"), target(2, "\\\\?\\Volume{2}\\")];
        let mounts = |id| if id == 2 { vec!["D:\\Data\\".to_owned()] } else { vec!["C:\\".to_owned()] };
        assert_eq!(select_targets(all.clone(), &[], mounts).unwrap().len(), 2);
        let c = select_targets(all.clone(), &["c:".into()], mounts).unwrap();
        assert_eq!(c.iter().map(|t| t.volume_id).collect::<Vec<_>>(), [1]);
        let d = select_targets(all.clone(), &["d:/data".into(), "\\\\?\\volume{2}".into()], mounts).unwrap();
        assert_eq!(d.iter().map(|t| t.volume_id).collect::<Vec<_>>(), [2]);
        assert!(select_targets(all, &["Z:".into()], mounts).is_err());
    }

    #[test]
    fn formats_thousands() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }
}
