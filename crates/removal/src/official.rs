//! Strategy A: the application's own uninstaller (vendor program, Windows Installer API or
//! MSIX package removal). The result is verified by checking the installation state again;
//! a failure never leads to manual removal by itself.

use std::path::Path;

use rusqlite::params;
use wm_core::{RegistryPath, Scope};
use wm_database::Database;
use wm_windows_api::registry::{self, Root, View};

use crate::backup::api_root;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Verified gone.
    Removed,
    /// Verified gone; Windows needs a restart to finish.
    RemovedRestartRequired,
    /// The uninstaller finished but the application is still registered.
    StillInstalled { exit_code: Option<u32> },
    /// The user cancelled the uninstaller.
    Cancelled,
    /// Started as the signed-in user; verify after it finishes.
    StartedAsUser,
    Failed(String),
}

impl Outcome {
    pub fn describe(&self) -> String {
        match self {
            Self::Removed => "Removed; the registration is gone.".into(),
            Self::RemovedRestartRequired => "Removed; restart Windows to finish.".into(),
            Self::StillInstalled { exit_code } => format!(
                "The uninstaller finished{} but the application is still registered. Review leftovers or try manual removal (Advanced mode).",
                exit_code.map(|c| format!(" (exit code {c})")).unwrap_or_default()
            ),
            Self::Cancelled => "The uninstaller was cancelled.".into(),
            Self::StartedAsUser => "The uninstaller was started as you (it is a per-user program). Use Verify when it has finished.".into(),
            Self::Failed(e) => format!("The uninstaller could not run: {e}"),
        }
    }
    fn status(&self) -> &'static str {
        match self {
            Self::Removed => "completed",
            Self::RemovedRestartRequired => "restart_pending",
            Self::StillInstalled { .. } | Self::Failed(_) => "failed",
            Self::Cancelled => "cancelled",
            Self::StartedAsUser => "running",
        }
    }
}

/// The Apps & Features key an inventory identity refers to (`arp:<Root>:<sid>:<view>:<key>`).
pub fn registration_of(identity_key: &str) -> Option<(RegistryPath, View)> {
    let rest = identity_key.strip_prefix("arp:")?;
    let mut parts = rest.splitn(4, ':');
    let (root, sid, view, key) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let view = if view == "32" { View::Wow32 } else { View::Native };
    let base = wm_apps::discover::UNINSTALL_KEY;
    let text = match root {
        "LocalMachine" => format!(r"HKLM\{base}\{key}"),
        "CurrentUser" => format!(r"HKCU\{base}\{key}"),
        "Users" => format!(r"HKU\{sid}\{base}\{key}"),
        _ => return None,
    };
    RegistryPath::parse(&text).ok().map(|p| (p, view))
}

pub fn registration_exists(path: &RegistryPath, view: View) -> bool {
    matches!(registry::open(api_root(path.hive), &path.subkey(), view), Ok(Some(_)))
}

/// What to run, from the inventory.
#[derive(Debug, Clone)]
pub struct Request {
    pub application_id: i64,
    pub application_name: String,
    pub identity_key: String,
    pub scope_is_user: bool,
    pub uninstall: wm_apps::inventory::UninstallEntry,
}

fn record(db: &mut Database, req: &Request, outcome: &Outcome) -> Result<i64, String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    db.write(|tx| {
        let id: i64 = tx.query_row(
            "INSERT INTO removal_jobs (application_id, application_name, mode, strategy, status, restart_required, created_ms, approved_ms, finished_ms)
             VALUES (?1, ?2, 'standard', 'official', ?3, ?4, ?5, ?5, ?5) RETURNING id",
            params![req.application_id, req.application_name, outcome.status(), matches!(outcome, Outcome::RemovedRestartRequired), now],
            |r| r.get(0),
        )?;
        Ok(id)
    })
    .map_err(|e| e.to_string())
}

/// Runs the official uninstaller after the user confirmed it. Interactive unless `quiet` (only
/// offered where a supported quiet command exists).
pub fn run(db: &mut Database, scope: &Scope, req: &Request, quiet: bool) -> Result<(i64, Outcome), String> {
    if !scope.allows_vendor_uninstallers() {
        return Err("Vendor uninstallers are disabled while Windows Manager is isolated to one folder: they change the whole computer.".into());
    }
    let u = &req.uninstall;
    if !u.supported {
        return Err(u.reason.clone().unwrap_or_else(|| "this uninstaller is not supported".into()));
    }
    let registration = registration_of(&req.identity_key);
    let outcome = match u.kind.as_str() {
        "msi" => {
            let code = u.arguments.clone().unwrap_or_default();
            match wm_windows_api::manage::msi_uninstall(&code, quiet) {
                1602 => Outcome::Cancelled,
                c if wm_windows_api::manage::msi_is_installed(&code) => Outcome::StillInstalled { exit_code: Some(c) },
                3010 | 1641 => Outcome::RemovedRestartRequired,
                _ => Outcome::Removed,
            }
        }
        "msix" => {
            let name = u.arguments.clone().unwrap_or_default();
            match wm_windows_api::manage::remove_package(&name) {
                Ok(()) if !wm_windows_api::manage::package_installed(&name) => Outcome::Removed,
                Ok(()) => Outcome::StillInstalled { exit_code: None },
                Err(e) => Outcome::Failed(e.to_string()),
            }
        }
        _ => {
            let exe = u.executable.clone().ok_or("no executable")?;
            let exe = Path::new(&exe);
            // Re-validate at execution time: the file may have changed since discovery.
            match wm_apps::command::parse(&format!("\"{}\" {}", exe.display(), u.arguments.clone().unwrap_or_default()), |p: &Path| p.is_file()) {
                Ok(wm_apps::command::Uninstaller::Executable { .. }) => {}
                Ok(_) => return Err("the uninstaller changed since it was checked".into()),
                Err(e) => return Err(e),
            }
            let user_dirs: Vec<String> = [wm_windows_api::known_folders::KnownFolder::UserProfiles]
                .into_iter()
                .filter_map(|k| wm_windows_api::known_folders::known_folder(k).ok())
                .map(|p| p.to_string_lossy().into_owned())
                .chain(std::env::var("TEMP").ok())
                .collect();
            if req.scope_is_user {
                // Per-user programs are removed as the user, not with administrator rights.
                match wm_windows_api::shell::launch_as_user(&exe.to_string_lossy(), u.arguments.as_deref().unwrap_or(""), exe.parent()) {
                    Ok(()) => Outcome::StartedAsUser,
                    Err(e) => Outcome::Failed(e.to_string()),
                }
            } else if wm_apps::command::in_user_writable_location(exe, &user_dirs) {
                return Err("This machine-wide uninstaller lives in a folder ordinary users can change; it is not run with administrator rights.".into());
            } else {
                match wm_windows_api::shell::spawn_and_wait(exe, u.arguments.as_deref().unwrap_or(""), exe.parent(), 60 * 60 * 1000) {
                    Ok(code) => match &registration {
                        Some((p, v)) if registration_exists(p, *v) => Outcome::StillInstalled { exit_code: code },
                        _ if code == Some(3010) => Outcome::RemovedRestartRequired,
                        _ => Outcome::Removed,
                    },
                    Err(e) => Outcome::Failed(e.to_string()),
                }
            }
        }
    };
    let job = record(db, req, &outcome)?;
    Ok((job, outcome))
}

/// Checks again whether an application is still registered (after a per-user uninstaller).
pub fn verify(identity_key: &str) -> Option<bool> {
    registration_of(identity_key).map(|(p, v)| !registration_exists(&p, v))
}

/// The root a registration path is opened from (for tests).
pub fn root_of(path: &RegistryPath) -> Root {
    api_root(path.hive)
}
