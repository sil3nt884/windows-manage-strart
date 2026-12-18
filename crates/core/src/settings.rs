//! Settings stored in the protected index database, and the activity log.

use rusqlite::{OptionalExtension, params};
use wm_database::{Database, DatabaseError};

use crate::scope::{FolderScope, RegistryPath, Scope};

const SCOPE_KIND: &str = "scope.kind";
const SCOPE_FOLDER: &str = "scope.folder";
const SCOPE_REGISTRY: &str = "scope.registry";

pub fn get(db: &Database, key: &str) -> Result<Option<String>, DatabaseError> {
    Ok(db.connection().query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?)
}

pub fn set(db: &Database, key: &str, value: &str) -> Result<(), DatabaseError> {
    db.connection().execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// The configured scope, or `None` before the first configuration. A damaged setting is
/// reported, never silently widened to the whole computer.
pub fn load_scope(db: &Database) -> Result<Option<Scope>, String> {
    let kind = get(db, SCOPE_KIND).map_err(|e| e.to_string())?;
    match kind.as_deref() {
        None => Ok(None),
        Some("computer") => Ok(Some(Scope::Computer)),
        Some("folder") => {
            let folder = get(db, SCOPE_FOLDER).map_err(|e| e.to_string())?.ok_or("the scope folder is missing")?;
            let key = get(db, SCOPE_REGISTRY).map_err(|e| e.to_string())?.ok_or("the scope registry key is missing")?;
            Ok(Some(Scope::Folder(FolderScope { folder: folder.into(), registry_key: RegistryPath::parse(&key)? })))
        }
        Some(other) => Err(format!("unknown scope kind {other:?}")),
    }
}

/// Stores the scope atomically.
pub fn save_scope(db: &mut Database, scope: &Scope) -> Result<(), DatabaseError> {
    db.write(|tx| {
        let put = |k: &str, v: &str| {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
        };
        match scope {
            Scope::Computer => {
                put(SCOPE_KIND, "computer")?;
                tx.execute("DELETE FROM settings WHERE key IN (?1, ?2)", params![SCOPE_FOLDER, SCOPE_REGISTRY])?;
            }
            Scope::Folder(f) => {
                put(SCOPE_KIND, "folder")?;
                put(SCOPE_FOLDER, &f.folder.to_string_lossy())?;
                put(SCOPE_REGISTRY, &f.registry_key.to_string())?;
            }
        }
        Ok(())
    })
}

/// Saves `scope` and logs `note` unless it is already the saved scope. Returns whether it
/// was saved.
pub fn save_scope_if_changed(db: &mut Database, scope: &Scope, note: &str) -> Result<bool, String> {
    if load_scope(db).ok().flatten().as_ref() == Some(scope) {
        return Ok(false);
    }
    save_scope(db, scope).map_err(|e| e.to_string())?;
    let _ = log(db, "scope", Level::Info, note);
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// Appends to the activity log. `category` must be one the schema allows.
pub fn log(db: &Database, category: &str, level: Level, message: &str) -> Result<(), DatabaseError> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    db.connection().execute(
        "INSERT INTO activity_log (recorded_ms, category, level, message) VALUES (?1, ?2, ?3, ?4)",
        params![now, category, level.as_str(), message],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityEntry {
    pub recorded_ms: i64,
    pub category: String,
    pub level: String,
    pub message: String,
}

pub fn recent_activity(db: &Database, limit: usize) -> Result<Vec<ActivityEntry>, DatabaseError> {
    let mut stmt = db
        .connection()
        .prepare("SELECT recorded_ms, category, level, message FROM activity_log ORDER BY id DESC LIMIT ?1")?;
    let rows = stmt.query_map([limit as i64], |r| {
        Ok(ActivityEntry { recorded_ms: r.get(0)?, category: r.get(1)?, level: r.get(2)?, message: r.get(3)? })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_round_trips_and_starts_unset() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = Database::open(&tmp.path().join("i.db")).unwrap();
        assert_eq!(load_scope(&db).unwrap(), None);
        let folder = Scope::folder(r"D:\Test Folder");
        save_scope(&mut db, &folder).unwrap();
        assert_eq!(load_scope(&db).unwrap(), Some(folder));
        save_scope(&mut db, &Scope::Computer).unwrap();
        assert_eq!(load_scope(&db).unwrap(), Some(Scope::Computer));
        assert_eq!(get(&db, SCOPE_FOLDER).unwrap(), None);
    }

    #[test]
    fn a_scope_is_saved_and_logged_only_when_it_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = Database::open(&tmp.path().join("i.db")).unwrap();
        let folder = Scope::folder(r"D:\Test Folder");
        assert!(save_scope_if_changed(&mut db, &folder, "Isolated.").unwrap());
        assert_eq!(load_scope(&db).unwrap(), Some(folder.clone()));
        assert!(!save_scope_if_changed(&mut db, &folder, "Isolated again.").unwrap());
        assert!(save_scope_if_changed(&mut db, &Scope::Computer, "Whole computer.").unwrap());
        let logged: Vec<String> = recent_activity(&db, 10).unwrap().into_iter().map(|e| e.message).collect();
        assert_eq!(logged, ["Whole computer.", "Isolated."]);
    }

    #[test]
    fn damaged_scope_is_an_error_not_the_whole_computer() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("i.db")).unwrap();
        set(&db, SCOPE_KIND, "folder").unwrap();
        assert!(load_scope(&db).is_err());
        set(&db, SCOPE_KIND, "everything").unwrap();
        assert!(load_scope(&db).is_err());
    }

    #[test]
    fn activity_is_logged_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("i.db")).unwrap();
        log(&db, "scope", Level::Info, "first").unwrap();
        log(&db, "removal", Level::Error, "second").unwrap();
        let a = recent_activity(&db, 10).unwrap();
        assert_eq!(a.iter().map(|e| e.message.as_str()).collect::<Vec<_>>(), ["second", "first"]);
        assert!(log(&db, "nonsense", Level::Info, "x").is_err());
    }
}
