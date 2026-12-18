//! Registry indexing: mirrors chosen registry subtrees into the index, applying the
//! sensitive-data policy, and reconciles them incrementally (values are reread only for keys
//! whose last-write time changed).
//!
//! The registry is read outside any write transaction: only keys that changed are written, in
//! short batches, so a mirror of a large subtree (HKLM\SOFTWARE takes tens of seconds to read)
//! never holds the index's write lock for long, and one where nothing changed never takes it.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod policy;

use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};
use wm_core::{Hive, RegistryPath, Scope};
use wm_database::{Database, DatabaseError};
use wm_windows_api::OsError;
use wm_windows_api::registry::{self, Key, Root, View};

use crate::policy::{Stored, classify};

#[derive(Debug, thiserror::Error)]
pub enum RegistryIndexError {
    #[error(transparent)]
    Database(#[from] DatabaseError),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Os(#[from] OsError),
}

/// A registry subtree to index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryRoot {
    pub path: RegistryPath,
    pub view: View,
}

/// The registry subtrees a scope indexes.
pub fn roots_for_scope(scope: &Scope) -> Vec<RegistryRoot> {
    match scope {
        Scope::Folder(f) => vec![RegistryRoot { path: f.registry_key.clone(), view: View::Native }],
        Scope::Computer => {
            let p = |s: &str| RegistryPath::parse(s).expect("valid constant");
            vec![
                RegistryRoot { path: p(r"HKLM\SOFTWARE"), view: View::Native },
                RegistryRoot { path: p(r"HKLM\SOFTWARE"), view: View::Wow32 },
                RegistryRoot { path: p(r"HKLM\SYSTEM\CurrentControlSet\Services"), view: View::Native },
                RegistryRoot { path: p(r"HKCU\Software"), view: View::Native },
            ]
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncStats {
    pub keys: u64,
    pub values: u64,
    pub keys_reread: u64,
    pub inaccessible: u64,
    pub removed_keys: u64,
    /// The root key itself does not exist.
    pub root_missing: bool,
}

/// How a root is stored: the schema's hive code, user SID, view, and the API root to open.
struct Location {
    db_hive: &'static str,
    user_sid: Option<String>,
    view: i64,
    api_root: Root,
    /// Components opened below `api_root`.
    open_components: Vec<String>,
    /// Components stored below the schema root row.
    stored_components: Vec<String>,
    /// Folded prefix for the policy (`hklm`, `hkcu`, …).
    policy_prefix: String,
}

fn locate(root: &RegistryRoot, current_sid: &str) -> Location {
    let view_code = match root.view {
        View::Native => 64,
        View::Wow32 => 32,
    };
    let c = root.path.components.clone();
    match root.path.hive {
        Hive::LocalMachine => Location {
            db_hive: "HKLM",
            user_sid: None,
            view: view_code,
            api_root: Root::LocalMachine,
            open_components: c.clone(),
            stored_components: c,
            policy_prefix: "hklm".into(),
        },
        Hive::CurrentUser => Location {
            db_hive: "HKU",
            user_sid: Some(current_sid.to_owned()),
            view: 0,
            api_root: Root::CurrentUser,
            open_components: c.clone(),
            stored_components: c,
            policy_prefix: "hkcu".into(),
        },
        Hive::Users => Location {
            db_hive: "HKU",
            user_sid: c.first().cloned(),
            view: 0,
            api_root: Root::Users,
            open_components: c.clone(),
            stored_components: c.iter().skip(1).cloned().collect(),
            policy_prefix: format!("hku\\{}", c.first().map(|s| s.to_lowercase()).unwrap_or_default()),
        },
        Hive::ClassesRoot => Location {
            db_hive: "HKCR",
            user_sid: None,
            view: 0,
            api_root: Root::ClassesRoot,
            open_components: c.clone(),
            stored_components: c,
            policy_prefix: "hkcr".into(),
        },
    }
}

fn fold(s: &str) -> String {
    s.to_lowercase()
}

fn join_folded(components: &[String]) -> String {
    components.iter().map(|c| fold(c)).collect::<Vec<_>>().join("\\")
}

/// How long a mirror keeps its write transaction open before committing and giving way.
const BATCH: Duration = Duration::from_millis(50);

/// The mirror's transaction. Reads share one read transaction (which never blocks writers)
/// instead of one per statement; the first change switches to a write transaction. Either is
/// ended when [`BATCH`] old, so the write lock is held briefly and checkpoints can proceed.
#[derive(Default)]
struct Batch {
    open: Option<(Instant, bool)>,
}

impl Batch {
    fn reading(&mut self, c: &Connection) -> Result<(), rusqlite::Error> {
        if self.open.is_none() {
            c.execute_batch("BEGIN DEFERRED")?;
            self.open = Some((Instant::now(), false));
        }
        Ok(())
    }

    fn writing(&mut self, c: &Connection) -> Result<(), rusqlite::Error> {
        match self.open {
            Some((_, true)) => return Ok(()),
            // A read transaction cannot safely become a write one once others have written.
            Some((_, false)) => {
                self.open = None;
                c.execute_batch("COMMIT")?;
            }
            None => {}
        }
        c.execute_batch("BEGIN IMMEDIATE")?;
        self.open = Some((Instant::now(), true));
        Ok(())
    }

    fn commit_if_old(&mut self, c: &Connection) -> Result<(), rusqlite::Error> {
        if self.open.is_some_and(|(t, _)| t.elapsed() >= BATCH) {
            self.commit(c)?;
        }
        self.reading(c)
    }

    fn commit(&mut self, c: &Connection) -> Result<(), rusqlite::Error> {
        if let Some((_, wrote)) = self.open.take() {
            c.execute_batch("COMMIT")?;
            if wrote {
                wm_database::give_way();
            }
        }
        Ok(())
    }

    fn rollback(&mut self, c: &Connection) {
        if self.open.take().is_some() {
            let _ = c.execute_batch("ROLLBACK");
        }
    }
}

fn root_row(c: &Connection, batch: &mut Batch, loc: &Location) -> Result<i64, rusqlite::Error> {
    if let Some(id) = c
        .query_row(
            "SELECT id FROM registry_keys WHERE parent_id IS NULL AND hive = ?1 AND ifnull(user_sid, '') = ?2 AND view = ?3",
            params![loc.db_hive, loc.user_sid.clone().unwrap_or_default(), loc.view],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    batch.writing(c)?;
    c.query_row(
        "INSERT INTO registry_keys (parent_id, hive, user_sid, view, name, name_folded, path_folded)
         VALUES (NULL, ?1, ?2, ?3, '', '', '') RETURNING id",
        params![loc.db_hive, loc.user_sid, loc.view],
        |r| r.get(0),
    )
}

/// The row of a subkey, added (or its name's case updated) only when needed.
fn child_row(c: &Connection, batch: &mut Batch, parent: i64, loc: &Location, name: &str, path_folded: &str) -> Result<i64, rusqlite::Error> {
    let found: Option<(i64, String)> = c
        .prepare_cached("SELECT id, name FROM registry_keys WHERE parent_id = ?1 AND name_folded = ?2")?
        .query_row(params![parent, fold(name)], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((id, stored)) = found
        && stored == name
    {
        return Ok(id);
    }
    batch.writing(c)?;
    c.prepare_cached(
        "INSERT INTO registry_keys (parent_id, hive, user_sid, view, name, name_folded, path_folded)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(parent_id, name_folded) WHERE parent_id IS NOT NULL DO UPDATE SET name = excluded.name
         RETURNING id",
    )?
    .query_row(params![parent, loc.db_hive, loc.user_sid, loc.view, name, fold(name), path_folded], |r| r.get(0))
}

/// Mirrors one registry subtree into the index. Each key's changes are written together; a
/// mirror that stops part-way keeps what it wrote, and the next one continues from there.
pub fn sync(db: &mut Database, root: &RegistryRoot) -> Result<SyncStats, RegistryIndexError> {
    let sid = wm_windows_api::token::current_user_sid()?;
    let loc = locate(root, &sid);
    let opened = registry::open(loc.api_root, &loc.open_components.join("\\"), root.view)?;
    let c = db.connection();
    let mut batch = Batch::default();
    match mirror(c, &mut batch, &loc, opened) {
        Ok(stats) => {
            batch.commit(c)?;
            Ok(stats)
        }
        Err(e) => {
            batch.rollback(c);
            Err(e)
        }
    }
}

fn mirror(c: &Connection, batch: &mut Batch, loc: &Location, opened: Option<Key>) -> Result<SyncStats, RegistryIndexError> {
    let mut stats = SyncStats::default();
    batch.reading(c)?;
    let mut parent = root_row(c, batch, loc)?;
    let mut so_far: Vec<String> = Vec::new();
    let n = loc.stored_components.len();
    for (i, name) in loc.stored_components.iter().enumerate() {
        so_far.push(name.clone());
        if i + 1 == n && opened.is_none() {
            let gone: Option<i64> = c
                .query_row("SELECT id FROM registry_keys WHERE parent_id = ?1 AND name_folded = ?2", params![parent, fold(name)], |r| r.get(0))
                .optional()?;
            if let Some(id) = gone {
                batch.writing(c)?;
                stats.removed_keys += c.execute("DELETE FROM registry_keys WHERE id = ?1", [id])? as u64;
            }
            stats.root_missing = true;
            return Ok(stats);
        }
        parent = child_row(c, batch, parent, loc, name, &join_folded(&so_far))?;
    }
    let Some(key) = opened else {
        stats.root_missing = true;
        return Ok(stats);
    };
    walk(c, batch, loc, parent, so_far, key, &mut stats).map_err(|e| match e {
        WalkError::Sql(e) => RegistryIndexError::Database(DatabaseError::from(e)),
        WalkError::Os(e) => RegistryIndexError::Database(DatabaseError::Aborted(format!("reading the registry failed: {e}"))),
    })?;
    Ok(stats)
}

enum WalkError {
    Sql(rusqlite::Error),
    Os(OsError),
}

impl From<rusqlite::Error> for WalkError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sql(e)
    }
}

fn walk(
    c: &Connection,
    batch: &mut Batch,
    loc: &Location,
    root_id: i64,
    root_components: Vec<String>,
    root_key: Key,
    stats: &mut SyncStats,
) -> Result<(), WalkError> {
    let mut stack: Vec<(i64, Vec<String>, Key)> = vec![(root_id, root_components, root_key)];
    while let Some((key_id, components, key)) = stack.pop() {
        // Between keys: each key's changes are committed together.
        batch.commit_if_old(c)?;
        stats.keys += 1;
        let path_folded = join_folded(&components);
        let ft = key.last_write_time().map_err(WalkError::Os)?;
        let stored: Option<i64> = c.query_row("SELECT last_write_ft FROM registry_keys WHERE id = ?1", [key_id], |r| r.get(0))?;
        if stored != Some(ft) {
            stats.keys_reread += 1;
            let values = key.values().map_err(WalkError::Os)?;
            batch.writing(c)?;
            c.prepare_cached("DELETE FROM registry_values WHERE key_id = ?1")?.execute([key_id])?;
            let policy_path = format!("{}\\{}", loc.policy_prefix, path_folded);
            let mut insert = c.prepare_cached(
                "INSERT INTO registry_values (key_id, name, name_folded, value_type, data_size, searchable_data, is_protected)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(key_id, name_folded) DO NOTHING",
            )?;
            for v in values {
                let stored = classify(&policy_path, &v.name, v.kind, v.data.len(), v.as_text());
                let (text, protected) = match stored {
                    Stored::Searchable(t) => (Some(t), false),
                    Stored::SizeOnly => (None, false),
                    Stored::Protected => (None, true),
                };
                insert.execute(params![key_id, v.name, fold(&v.name), v.kind, v.data.len() as i64, text, protected])?;
                stats.values += 1;
            }
            c.prepare_cached("UPDATE registry_keys SET last_write_ft = ?2, is_accessible = 1 WHERE id = ?1")?
                .execute(params![key_id, ft])?;
        } else {
            stats.values += c.query_row("SELECT count(*) FROM registry_values WHERE key_id = ?1", [key_id], |r| r.get::<_, i64>(0))? as u64;
        }

        let subkeys = key.subkeys().map_err(WalkError::Os)?;
        let present: std::collections::HashSet<String> = subkeys.iter().map(|(n, _)| fold(n)).collect();
        let existing: Vec<(i64, String)> = c
            .prepare_cached("SELECT id, name_folded FROM registry_keys WHERE parent_id = ?1")?
            .query_map([key_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (id, name) in existing {
            if !present.contains(&name) {
                batch.writing(c)?;
                c.prepare_cached("DELETE FROM registry_keys WHERE id = ?1")?.execute([id])?;
                stats.removed_keys += 1;
            }
        }
        for (name, _) in subkeys {
            // Each subkey's row stands on its own, so a key with thousands of them is split too.
            batch.commit_if_old(c)?;
            let mut child_components = components.clone();
            child_components.push(name.clone());
            let child_id = child_row(c, batch, key_id, loc, &name, &join_folded(&child_components))?;
            let full = loc
                .open_components
                .iter()
                .take(loc.open_components.len() - (loc.stored_components.len().min(loc.open_components.len())))
                .cloned()
                .chain(child_components.iter().cloned())
                .collect::<Vec<_>>()
                .join("\\");
            let view = if loc.view == 32 { View::Wow32 } else { View::Native };
            match registry::open(loc.api_root, &full, view) {
                Ok(Some(k)) => stack.push((child_id, child_components, k)),
                Ok(None) => {
                    batch.writing(c)?;
                    c.prepare_cached("DELETE FROM registry_keys WHERE id = ?1")?.execute([child_id])?;
                }
                Err(_) => {
                    stats.inaccessible += 1;
                    let marked: bool = c.prepare_cached("SELECT is_accessible = 0 FROM registry_keys WHERE id = ?1")?.query_row([child_id], |r| r.get(0))?;
                    if !marked {
                        batch.writing(c)?;
                        c.prepare_cached("UPDATE registry_keys SET is_accessible = 0 WHERE id = ?1")?.execute([child_id])?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// The full display path of an indexed key, for results (`HKEY_CURRENT_USER\…` for the
/// current user's hive).
pub fn display_path(db_hive: &str, user_sid: Option<&str>, path: &str, current_sid: &str) -> String {
    let prefix = match (db_hive, user_sid) {
        ("HKU", Some(sid)) if sid.eq_ignore_ascii_case(current_sid) => "HKEY_CURRENT_USER".to_owned(),
        ("HKU", Some(sid)) => format!("HKEY_USERS\\{sid}"),
        ("HKLM", _) => "HKEY_LOCAL_MACHINE".to_owned(),
        ("HKCR", _) => "HKEY_CLASSES_ROOT".to_owned(),
        (other, _) => other.to_owned(),
    };
    if path.is_empty() { prefix } else { format!("{prefix}\\{path}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_paths() {
        assert_eq!(display_path("HKU", Some("S-1-5-21-1"), r"Software\X", "S-1-5-21-1"), r"HKEY_CURRENT_USER\Software\X");
        assert_eq!(display_path("HKU", Some("S-1-5-21-2"), "", "S-1-5-21-1"), r"HKEY_USERS\S-1-5-21-2");
        assert_eq!(display_path("HKLM", None, "SOFTWARE", "x"), r"HKEY_LOCAL_MACHINE\SOFTWARE");
    }

    #[test]
    fn folder_scope_indexes_only_its_key() {
        let roots = roots_for_scope(&Scope::folder(r"C:\T"));
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path.to_string(), wm_core::scope::DEFAULT_TEST_REGISTRY_KEY);
        assert!(roots_for_scope(&Scope::Computer).len() > 1);
    }
}
