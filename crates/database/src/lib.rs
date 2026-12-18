//! The persistent SQLite system index.
//!
//! This crate owns the connection policy (WAL, foreign keys, synchronous mode), the versioned
//! migrations embedded from `migrations/`, and integrity checks. Every other crate obtains its
//! connection through [`Database`] so the policy cannot be forgotten.
//!
//! Versioning: `PRAGMA user_version` holds the number of the last applied migration, and
//! `PRAGMA application_id` marks the file as ours. Each migration runs in one `IMMEDIATE`
//! transaction together with the version bump.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

/// `PRAGMA application_id` value identifying an index file: ASCII "WMGR".
pub const APPLICATION_ID: i32 = 0x574D_4752;

/// One versioned schema migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Version reached after applying this migration. Versions start at 1 and are contiguous.
    pub version: i64,
    /// Short name, used in error reports.
    pub name: &'static str,
    /// SQL executed inside the migration transaction.
    pub sql: &'static str,
    /// Table rebuilds need foreign keys off (SQLite's documented procedure); the runner then
    /// verifies `foreign_key_check` inside the transaction before committing.
    pub disable_foreign_keys: bool,
}

/// The migrations shipped with this build, in order. Shipped migrations are never edited.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial",
        sql: include_str!("../../../migrations/0001_initial.sql"),
        disable_foreign_keys: false,
    },
    Migration {
        version: 2,
        name: "resumable_scans",
        sql: include_str!("../../../migrations/0002_resumable_scans.sql"),
        disable_foreign_keys: true,
    },
    Migration {
        version: 3,
        name: "settings_and_activity",
        sql: include_str!("../../../migrations/0003_settings_and_activity.sql"),
        disable_foreign_keys: false,
    },
    Migration {
        version: 4,
        name: "name_trigrams",
        sql: include_str!("../../../migrations/0004_name_trigrams.sql"),
        disable_foreign_keys: false,
    },
    Migration {
        version: 5,
        name: "task_recovery",
        sql: include_str!("../../../migrations/0005_task_recovery.sql"),
        disable_foreign_keys: false,
    },
];

/// Schema version produced by [`MIGRATIONS`].
pub const LATEST_SCHEMA_VERSION: i64 = MIGRATIONS[MIGRATIONS.len() - 1].version;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const WRITER_CACHE_KIB: i64 = 64 * 1024;
const READER_CACHE_KIB: i64 = 16 * 1024;

/// Errors raised while opening, migrating or checking the index.
#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A non-database step inside a write transaction failed; the transaction was rolled back.
    #[error("{0}")]
    Aborted(String),

    #[error("the file is not a Windows Manager index (application_id {application_id})")]
    ForeignDatabase { application_id: i32 },

    #[error("index schema version {found} is newer than this build supports ({supported})")]
    SchemaTooNew { found: i64, supported: i64 },

    #[error("index schema version {found} is older than required ({required}); open it read-write to migrate")]
    SchemaTooOld { found: i64, required: i64 },

    #[error("migration list is not contiguous: expected version {expected}, found {found}")]
    InvalidMigrationSequence { expected: i64, found: i64 },

    #[error("migration {version} ({name}) failed: {source}")]
    Migration {
        version: i64,
        name: &'static str,
        #[source]
        source: rusqlite::Error,
    },

    #[error("integrity check failed: {0}")]
    Integrity(String),
}

/// A connection to the index with the project's connection policy applied.
#[derive(Debug)]
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Opens (creating if needed) and migrates the index read-write with the shipped migrations.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        Self::open_with_migrations(path, MIGRATIONS)
    }

    /// Opens read-write and applies `migrations`. Exposed so tests can exercise the runner with
    /// their own migration lists; production code uses [`Database::open`].
    pub fn open_with_migrations(path: &Path, migrations: &[Migration]) -> Result<Self, DatabaseError> {
        validate_sequence(migrations)?;
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_EXRESCODE,
        )?;
        apply_common_policy(&conn, WRITER_CACHE_KIB)?;
        check_identity(&conn)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&mut conn, migrations)?;
        Ok(Self { conn })
    }

    /// Opens an existing, fully migrated index read-only. Used by search and browsing, which run
    /// beside the single writer thanks to WAL.
    pub fn open_read_only(path: &Path) -> Result<Self, DatabaseError> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_EXRESCODE,
        )?;
        apply_common_policy(&conn, READER_CACHE_KIB)?;
        check_identity(&conn)?;
        let found = user_version(&conn)?;
        if found > LATEST_SCHEMA_VERSION {
            return Err(DatabaseError::SchemaTooNew { found, supported: LATEST_SCHEMA_VERSION });
        }
        if found < LATEST_SCHEMA_VERSION {
            return Err(DatabaseError::SchemaTooOld { found, required: LATEST_SCHEMA_VERSION });
        }
        Ok(Self { conn })
    }

    /// The underlying connection, for queries and prepared statements.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Current `user_version`.
    pub fn schema_version(&self) -> Result<i64, DatabaseError> {
        Ok(user_version(&self.conn)?)
    }

    /// Runs `f` in an `IMMEDIATE` transaction, committing on `Ok` and rolling back on `Err`.
    pub fn write<T, F>(&mut self, f: F) -> Result<T, DatabaseError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, DatabaseError>,
    {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// `PRAGMA quick_check`: fast structural check run at every startup.
    pub fn quick_check(&self) -> Result<(), DatabaseError> {
        run_check(&self.conn, "quick_check")
    }

    /// `PRAGMA integrity_check` plus `foreign_key_check`: thorough check for maintenance windows.
    pub fn integrity_check(&self) -> Result<(), DatabaseError> {
        run_check(&self.conn, "integrity_check")?;
        let mut stmt = self.conn.prepare("PRAGMA foreign_key_check")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            let table: String = row.get(0)?;
            return Err(DatabaseError::Integrity(format!("foreign key violation in table {table}")));
        }
        Ok(())
    }
}

fn apply_common_policy(conn: &Connection, cache_kib: i64) -> Result<(), DatabaseError> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    // Negative cache_size is in KiB.
    conn.pragma_update(None, "cache_size", -cache_kib)?;
    Ok(())
}

fn user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "user_version", |r| r.get(0))
}

/// Accepts a file that carries our application id, or a brand-new empty file.
fn check_identity(conn: &Connection) -> Result<(), DatabaseError> {
    let application_id: i32 = conn.pragma_query_value(None, "application_id", |r| r.get(0))?;
    if application_id == APPLICATION_ID {
        return Ok(());
    }
    let objects: i64 = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
    if application_id == 0 && objects == 0 && user_version(conn)? == 0 {
        return Ok(());
    }
    Err(DatabaseError::ForeignDatabase { application_id })
}

fn validate_sequence(migrations: &[Migration]) -> Result<(), DatabaseError> {
    for (index, migration) in migrations.iter().enumerate() {
        let expected = index as i64 + 1;
        if migration.version != expected {
            return Err(DatabaseError::InvalidMigrationSequence { expected, found: migration.version });
        }
    }
    Ok(())
}

fn migrate(conn: &mut Connection, migrations: &[Migration]) -> Result<(), DatabaseError> {
    let latest = migrations.last().map_or(0, |m| m.version);
    let current = user_version(conn)?;
    if current > latest {
        return Err(DatabaseError::SchemaTooNew { found: current, supported: latest });
    }
    for migration in migrations.iter().filter(|m| m.version > current) {
        let failed = |source| DatabaseError::Migration { version: migration.version, name: migration.name, source };
        // foreign_keys cannot change inside a transaction, so it is switched around it.
        if migration.disable_foreign_keys {
            conn.pragma_update(None, "foreign_keys", false).map_err(failed)?;
        }
        let result = apply_one(conn, migration);
        if migration.disable_foreign_keys {
            conn.pragma_update(None, "foreign_keys", true).map_err(failed)?;
        }
        result?;
    }
    Ok(())
}

fn apply_one(conn: &mut Connection, migration: &Migration) -> Result<(), DatabaseError> {
    let failed = |source| DatabaseError::Migration { version: migration.version, name: migration.name, source };
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(failed)?;
    // Re-read inside the write lock: another process may have migrated meanwhile.
    if user_version(&tx).map_err(failed)? >= migration.version {
        return Ok(());
    }
    tx.execute_batch(migration.sql).map_err(failed)?;
    if migration.disable_foreign_keys {
        let violations: i64 = tx
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))
            .map_err(failed)?;
        if violations > 0 {
            return Err(DatabaseError::Integrity(format!(
                "migration {} ({}) would leave {violations} foreign key violations",
                migration.version, migration.name
            )));
        }
    }
    tx.pragma_update(None, "application_id", APPLICATION_ID).map_err(failed)?;
    tx.pragma_update(None, "user_version", migration.version).map_err(failed)?;
    tx.commit().map_err(failed)?;
    Ok(())
}

fn run_check(conn: &Connection, pragma: &str) -> Result<(), DatabaseError> {
    let mut stmt = conn.prepare(&format!("PRAGMA {pragma}"))?;
    let messages: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    match messages.as_slice() {
        [only] if only == "ok" => Ok(()),
        _ => Err(DatabaseError::Integrity(messages.join("; "))),
    }
}
