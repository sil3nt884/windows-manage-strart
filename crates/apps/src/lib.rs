//! Application discovery: installed programs (Apps & Features registrations in both registry
//! views, machine and per-user; MSI; MSIX packages), Start menu shortcuts and portable programs;
//! uninstall command vetting; the stored inventory.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod command;
pub mod discover;
pub mod inventory;
pub mod json;

use std::path::Path;

use wm_core::Scope;
use wm_database::Database;

/// Result of one discovery pass.
#[derive(Debug, Clone, Default)]
pub struct Refresh {
    pub stats: inventory::StoreStats,
    pub problems: Vec<String>,
}

/// Discovers applications and stores the inventory. Reading the system's registrations is
/// allowed in every scope; in folder isolation, programs inside the folder are added from the
/// index.
pub fn refresh(db: &mut Database, scope: &Scope) -> Result<Refresh, String> {
    use wm_windows_api::known_folders::{KnownFolder, known_folder};
    let _com = wm_windows_api::shell::ComApartment::initialise().map_err(|e| e.to_string())?;
    let sid = wm_windows_api::token::current_user_sid().map_err(|e| e.to_string())?;
    let is_file = |p: &Path| p.is_file();
    let mut apps = Vec::new();
    let mut problems = Vec::new();
    for source in discover::arp_sources(&sid) {
        let (mut found, mut issues) = discover::read_arp(&source, &is_file);
        apps.append(&mut found);
        problems.append(&mut issues);
    }
    match wm_windows_api::shell::current_user_packages() {
        Ok(p) => apps.extend(discover::from_packages(p, &sid)),
        Err(e) => problems.push(format!("MSIX packages: {e}")),
    }
    let mut folders = Vec::new();
    for (f, s) in [(KnownFolder::CommonPrograms, discover::Scope::Machine), (KnownFolder::Programs, discover::Scope::User)] {
        if let Ok(p) = known_folder(f) {
            folders.push((p, s));
        }
    }
    let shortcuts = discover::read_shortcuts(&folders);
    discover::attach_shortcuts(&mut apps, shortcuts, &sid);
    if let Scope::Folder(f) = scope {
        match discover::portable_in_index(db.connection(), &f.folder, &apps, Some(&sid)) {
            Ok(mut p) => apps.append(&mut p),
            Err(e) => problems.push(format!("programs in the folder: {e}")),
        }
    }
    let stats = inventory::store(db, &apps).map_err(|e| e.to_string())?;
    Ok(Refresh { stats, problems })
}
