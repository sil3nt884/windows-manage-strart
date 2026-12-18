//! Storing the discovered inventory, and reading it back for the application library.

use rusqlite::{OptionalExtension, params};
use wm_database::{Database, DatabaseError};

use crate::discover::{Discovered, Scope};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoreStats {
    pub present: usize,
    pub new: usize,
    pub gone: usize,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Replaces the inventory with `apps` in one transaction. Favourites survive; applications no
/// longer found are kept but marked as not present.
pub fn store(db: &mut Database, apps: &[Discovered]) -> Result<StoreStats, DatabaseError> {
    let now = now_ms();
    db.write(|tx| {
        let mut stats = StoreStats::default();
        tx.execute("UPDATE applications SET is_present = 0 WHERE is_present = 1", [])?;
        let before: i64 = tx.query_row("SELECT count(*) FROM applications", [], |r| r.get(0))?;
        let mut seen = std::collections::HashSet::new();
        for a in apps {
            if !seen.insert(a.identity_key.clone()) {
                continue;
            }
            let existed: Option<i64> =
                tx.query_row("SELECT id FROM applications WHERE identity_key = ?1", [&a.identity_key], |r| r.get(0)).optional()?;
            let id: i64 = tx.query_row(
                "INSERT INTO applications (identity_key, display_name, display_name_folded, publisher, version, architecture, scope,
                    user_sid, install_kind, install_location, install_date, estimated_size_bytes, icon_source, package_full_name,
                    msi_product_code, is_present, first_seen_ms, last_seen_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 1, ?16, ?16)
                 ON CONFLICT(identity_key) DO UPDATE SET display_name = excluded.display_name,
                    display_name_folded = excluded.display_name_folded, publisher = excluded.publisher, version = excluded.version,
                    architecture = excluded.architecture, scope = excluded.scope, user_sid = excluded.user_sid,
                    install_kind = excluded.install_kind, install_location = excluded.install_location,
                    install_date = excluded.install_date,
                    estimated_size_bytes = coalesce(excluded.estimated_size_bytes, applications.estimated_size_bytes),
                    icon_source = excluded.icon_source, package_full_name = excluded.package_full_name,
                    msi_product_code = excluded.msi_product_code, is_present = 1, last_seen_ms = excluded.last_seen_ms
                 RETURNING id",
                params![
                    a.identity_key,
                    a.display_name,
                    a.display_name.to_lowercase(),
                    a.publisher,
                    a.version,
                    a.architecture,
                    if a.scope == Scope::Machine { "machine" } else { "user" },
                    if a.scope == Scope::User { a.user_sid.clone().or(Some(String::new())) } else { None },
                    a.install_kind,
                    a.install_location,
                    a.install_date,
                    a.estimated_size_bytes,
                    a.icon_source,
                    a.package_full_name,
                    a.msi_product_code,
                    now,
                ],
                |r| r.get(0),
            )?;
            if existed.is_none() {
                stats.new += 1;
            }
            stats.present += 1;
            tx.execute("DELETE FROM application_shortcuts WHERE application_id = ?1", [id])?;
            for s in &a.shortcuts {
                tx.execute(
                    "INSERT INTO application_shortcuts (application_id, kind, target_path, arguments, working_directory,
                        app_user_model_id, is_primary) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        id,
                        s.kind,
                        s.target.clone().or(s.shortcut_path.as_ref().map(|p| p.to_string_lossy().into_owned())),
                        s.arguments,
                        s.working_directory,
                        s.app_user_model_id,
                        s.is_primary
                    ],
                )?;
            }
            tx.execute("DELETE FROM application_uninstallers WHERE application_id = ?1", [id])?;
            for u in &a.uninstallers {
                tx.execute(
                    "INSERT INTO application_uninstallers (application_id, kind, raw_command, executable_path, arguments,
                        is_supported, unsupported_reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![id, u.kind, u.raw_command, u.executable, u.arguments, u.unsupported_reason.is_none(), u.unsupported_reason],
                )?;
            }
        }
        let after_present: i64 = tx.query_row("SELECT count(*) FROM applications WHERE is_present = 1", [], |r| r.get(0))?;
        let total: i64 = tx.query_row("SELECT count(*) FROM applications", [], |r| r.get(0))?;
        stats.gone = (total - after_present).max(0) as usize;
        let _ = before;
        Ok(stats)
    })
}

/// One application as the library shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryEntry {
    pub id: i64,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub architecture: String,
    pub scope: String,
    pub install_kind: String,
    pub install_location: String,
    pub install_date: String,
    pub size_bytes: Option<i64>,
    pub icon_source: Option<String>,
    pub is_favourite: bool,
    pub launch: Option<Launch>,
    pub uninstall: Option<UninstallEntry>,
}

/// How to start an application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    Executable { path: String, arguments: String, working_directory: Option<String> },
    AppUserModelId(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallEntry {
    pub kind: String,
    pub raw_command: Option<String>,
    pub executable: Option<String>,
    pub arguments: Option<String>,
    pub supported: bool,
    pub reason: Option<String>,
}

/// Present applications (dependencies and system components excluded unless asked).
pub fn library(conn: &rusqlite::Connection, include_hidden: bool) -> rusqlite::Result<Vec<LibraryEntry>> {
    let mut stmt = conn.prepare(
        "SELECT a.id, a.display_name, ifnull(a.publisher, ''), ifnull(a.version, ''), a.architecture, a.scope, a.install_kind,
                ifnull(a.install_location, ''), ifnull(a.install_date, ''), a.estimated_size_bytes, a.icon_source, a.is_favourite
         FROM applications a
         WHERE a.is_present = 1 AND (?1 OR a.install_kind NOT IN ('dependency', 'system_component'))
         ORDER BY a.is_favourite DESC, a.display_name_folded",
    )?;
    let mut out: Vec<LibraryEntry> = stmt
        .query_map([include_hidden], |r| {
            Ok(LibraryEntry {
                id: r.get(0)?,
                name: r.get(1)?,
                publisher: r.get(2)?,
                version: r.get(3)?,
                architecture: r.get(4)?,
                scope: r.get(5)?,
                install_kind: r.get(6)?,
                install_location: r.get(7)?,
                install_date: r.get(8)?,
                size_bytes: r.get(9)?,
                icon_source: r.get(10)?,
                is_favourite: r.get(11)?,
                launch: None,
                uninstall: None,
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut launch = conn.prepare(
        "SELECT kind, target_path, ifnull(arguments, ''), working_directory, app_user_model_id FROM application_shortcuts
         WHERE application_id = ?1 ORDER BY is_primary DESC, id LIMIT 1",
    )?;
    let mut uninstall = conn.prepare(
        "SELECT kind, raw_command, executable_path, arguments, is_supported, unsupported_reason FROM application_uninstallers
         WHERE application_id = ?1 ORDER BY is_supported DESC, CASE kind WHEN 'msi' THEN 0 WHEN 'msix' THEN 0
            WHEN 'registry_command' THEN 1 ELSE 2 END LIMIT 1",
    )?;
    for e in &mut out {
        e.launch = launch
            .query_row([e.id], |r| {
                let kind: String = r.get(0)?;
                Ok(if kind == "aumid" {
                    r.get::<_, Option<String>>(4)?.map(Launch::AppUserModelId)
                } else {
                    r.get::<_, Option<String>>(1)?.map(|path| Launch::Executable {
                        path,
                        arguments: r.get(2).unwrap_or_default(),
                        working_directory: r.get(3).unwrap_or_default(),
                    })
                })
            })
            .optional()?
            .flatten();
        e.uninstall = uninstall
            .query_row([e.id], |r| {
                Ok(UninstallEntry {
                    kind: r.get(0)?,
                    raw_command: r.get(1)?,
                    executable: r.get(2)?,
                    arguments: r.get(3)?,
                    supported: r.get(4)?,
                    reason: r.get(5)?,
                })
            })
            .optional()?;
    }
    Ok(out)
}

pub fn set_favourite(db: &mut Database, id: i64, favourite: bool) -> Result<(), DatabaseError> {
    db.write(|tx| {
        tx.execute("UPDATE applications SET is_favourite = ?2 WHERE id = ?1", params![id, favourite])?;
        Ok(())
    })
}
