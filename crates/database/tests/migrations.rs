//! Acceptance tests for the index database: migrations, connection policy and recovery.

use rusqlite::{Connection, params};
use tempfile::TempDir;
use wm_database::{APPLICATION_ID, Database, DatabaseError, LATEST_SCHEMA_VERSION, Migration};

fn temp_db() -> (TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("index.sqlite3");
    (dir, path)
}

#[test]
fn fresh_database_is_migrated_to_latest_version() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).expect("open");
    assert_eq!(db.schema_version().unwrap(), LATEST_SCHEMA_VERSION);
    let id: i64 = db.connection().pragma_query_value(None, "application_id", |r| r.get(0)).unwrap();
    assert_eq!(id, i64::from(APPLICATION_ID));
}

#[test]
fn all_tables_from_the_design_exist() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    for table in [
        "volumes", "volume_mount_points", "filesystem_objects", "filesystem_entries",
        "directory_paths", "registry_keys", "registry_values", "registry_snapshots",
        "applications", "application_files", "application_registry", "application_shortcuts",
        "application_uninstallers", "journal_checkpoints", "scan_jobs", "scan_issues",
        "removal_jobs", "removal_items", "recovery_entries", "scan_pending_directories", "settings", "activity_log",
    ] {
        let n: i64 = db
            .connection()
            .query_row("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name=?1", [table], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "missing table {table}");
    }
}

#[test]
fn reopening_is_idempotent_and_keeps_data() {
    let (_dir, path) = temp_db();
    {
        let db = Database::open(&path).unwrap();
        insert_volume(db.connection(), 1);
    }
    let db = Database::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), LATEST_SCHEMA_VERSION);
    let n: i64 = db.connection().query_row("SELECT count(*) FROM volumes", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

#[test]
fn connection_policy_is_applied() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    let journal: String = c.pragma_query_value(None, "journal_mode", |r| r.get(0)).unwrap();
    assert_eq!(journal.to_ascii_lowercase(), "wal");
    let fk: i64 = c.pragma_query_value(None, "foreign_keys", |r| r.get(0)).unwrap();
    assert_eq!(fk, 1);
    let sync: i64 = c.pragma_query_value(None, "synchronous", |r| r.get(0)).unwrap();
    assert_eq!(sync, 1, "synchronous=NORMAL");
}

#[test]
fn newer_schema_is_refused() {
    let (_dir, path) = temp_db();
    drop(Database::open(&path).unwrap());
    {
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "user_version", LATEST_SCHEMA_VERSION + 1).unwrap();
    }
    match Database::open(&path) {
        Err(DatabaseError::SchemaTooNew { found, supported }) => {
            assert_eq!(found, LATEST_SCHEMA_VERSION + 1);
            assert_eq!(supported, LATEST_SCHEMA_VERSION);
        }
        other => panic!("expected SchemaTooNew, got {other:?}"),
    }
}

#[test]
fn foreign_database_file_is_refused_and_left_untouched() {
    let (_dir, path) = temp_db();
    {
        let c = Connection::open(&path).unwrap();
        c.execute_batch("CREATE TABLE someone_elses(x); PRAGMA application_id = 1234;").unwrap();
    }
    assert!(matches!(Database::open(&path), Err(DatabaseError::ForeignDatabase { application_id: 1234 })));
    let c = Connection::open(&path).unwrap();
    let v: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(v, 0, "foreign file must not be migrated");
}

#[test]
fn unmarked_non_empty_database_is_refused() {
    let (_dir, path) = temp_db();
    {
        let c = Connection::open(&path).unwrap();
        c.execute_batch("CREATE TABLE unrelated(x);").unwrap();
    }
    assert!(matches!(Database::open(&path), Err(DatabaseError::ForeignDatabase { application_id: 0 })));
}

#[test]
fn failing_migration_rolls_back_completely() {
    let (_dir, path) = temp_db();
    let migrations = [
        Migration { version: 1, name: "good", sql: "CREATE TABLE a(x INTEGER);", disable_foreign_keys: false },
        Migration { version: 2, name: "bad", sql: "CREATE TABLE b(x INTEGER); THIS IS NOT SQL;", disable_foreign_keys: false },
    ];
    let err = Database::open_with_migrations(&path, &migrations).unwrap_err();
    assert!(matches!(err, DatabaseError::Migration { version: 2, .. }), "{err:?}");
    let c = Connection::open(&path).unwrap();
    let v: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
    assert_eq!(v, 1, "version 1 committed, version 2 rolled back");
    let b: i64 = c
        .query_row("SELECT count(*) FROM sqlite_schema WHERE name='b'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(b, 0, "partial migration 2 must not be visible");
}

#[test]
fn migrations_must_be_contiguous() {
    let (_dir, path) = temp_db();
    let migrations = [
        Migration { version: 1, name: "one", sql: "CREATE TABLE a(x);", disable_foreign_keys: false },
        Migration { version: 3, name: "three", sql: "CREATE TABLE c(x);", disable_foreign_keys: false },
    ];
    assert!(matches!(
        Database::open_with_migrations(&path, &migrations),
        Err(DatabaseError::InvalidMigrationSequence { .. })
    ));
}

#[test]
fn quick_check_passes_on_fresh_database() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    db.quick_check().expect("quick_check");
    db.integrity_check().expect("integrity_check");
}

#[test]
fn corrupted_file_is_reported_not_silently_used() {
    let (_dir, path) = temp_db();
    drop(Database::open(&path).unwrap());
    // Overwrite the middle of the file (past the 100-byte header) with garbage.
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 8192);
    for b in &mut bytes[4096..8192] {
        *b = 0xA5;
    }
    std::fs::write(&path, bytes).unwrap();
    let wal = path.with_extension("sqlite3-wal");
    let _ = std::fs::remove_file(wal);
    let result = Database::open(&path).and_then(|db| db.quick_check());
    assert!(result.is_err(), "corruption must be detected");
}

#[test]
fn read_only_connection_cannot_write() {
    let (_dir, path) = temp_db();
    let _writer = Database::open(&path).unwrap();
    let reader = Database::open_read_only(&path).unwrap();
    let err = reader.connection().execute(
        "INSERT INTO volumes(volume_guid_path, first_seen_ms, last_seen_ms) VALUES ('x', 0, 0)",
        [],
    );
    assert!(err.is_err());
}

#[test]
fn read_only_open_requires_migrated_database() {
    let (_dir, path) = temp_db();
    assert!(Database::open_read_only(&path).is_err(), "missing file");
    drop(Connection::open(&path).unwrap());
    assert!(matches!(Database::open_read_only(&path), Err(DatabaseError::SchemaTooOld { found: 0, .. })));
}

// ───────────── schema behaviour ─────────────

fn insert_volume(c: &Connection, id: i64) {
    c.execute(
        "INSERT INTO volumes(id, volume_guid_path, filesystem, first_seen_ms, last_seen_ms)
         VALUES (?1, ?2, 'NTFS', 0, 0)",
        params![id, format!("\\\\?\\Volume{{{id}}}\\")],
    )
    .unwrap();
}

fn insert_object(c: &Connection, id: i64, file_id: &[u8], dir: bool) {
    c.execute(
        "INSERT INTO filesystem_objects(id, volume_id, file_id, is_directory, size) VALUES (?1, 1, ?2, ?3, 10)",
        params![id, file_id, dir],
    )
    .unwrap();
}

fn insert_entry(c: &Connection, id: i64, object: i64, parent: Option<i64>, name: &str) {
    c.execute(
        "INSERT INTO filesystem_entries(id, object_id, volume_id, parent_id, name, name_folded)
         VALUES (?1, ?2, 1, ?3, ?4, lower(?4))",
        params![id, object, parent, name],
    )
    .unwrap();
}

#[test]
fn hard_links_share_one_object_and_object_lives_until_last_name_is_gone() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    insert_object(c, 1, &[1; 16], true);
    insert_entry(c, 1, 1, None, "");
    insert_object(c, 2, &[2; 16], false);
    insert_entry(c, 2, 2, Some(1), "a.txt");
    insert_entry(c, 3, 2, Some(1), "b.txt");

    c.execute("DELETE FROM filesystem_entries WHERE id = 2", []).unwrap();
    let objects: i64 = c.query_row("SELECT count(*) FROM filesystem_objects WHERE id=2", [], |r| r.get(0)).unwrap();
    assert_eq!(objects, 1, "one name left");

    c.execute("DELETE FROM filesystem_entries WHERE id = 3", []).unwrap();
    let objects: i64 = c.query_row("SELECT count(*) FROM filesystem_objects WHERE id=2", [], |r| r.get(0)).unwrap();
    assert_eq!(objects, 0, "last name gone");
}

#[test]
fn deleting_a_directory_removes_its_subtree_and_orphaned_objects() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    insert_object(c, 1, &[1; 8], true);
    insert_entry(c, 1, 1, None, "");
    insert_object(c, 2, &[2; 8], true);
    insert_entry(c, 2, 2, Some(1), "dir");
    insert_object(c, 3, &[3; 8], false);
    insert_entry(c, 3, 3, Some(2), "file");
    c.execute("INSERT INTO directory_paths(entry_id, path_folded) VALUES (2, 'c:\\dir')", []).unwrap();

    c.execute("DELETE FROM filesystem_entries WHERE id = 2", []).unwrap();
    let left: i64 = c.query_row("SELECT count(*) FROM filesystem_entries", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 1, "only the root remains");
    let objs: i64 = c.query_row("SELECT count(*) FROM filesystem_objects", [], |r| r.get(0)).unwrap();
    assert_eq!(objs, 1);
    let paths: i64 = c.query_row("SELECT count(*) FROM directory_paths", [], |r| r.get(0)).unwrap();
    assert_eq!(paths, 0);
}

#[test]
fn names_differing_only_in_case_may_coexist_in_one_directory() {
    // NTFS supports per-directory case sensitivity.
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    insert_object(c, 1, &[1; 8], true);
    insert_entry(c, 1, 1, None, "");
    insert_object(c, 2, &[2; 8], false);
    insert_object(c, 3, &[3; 8], false);
    insert_entry(c, 2, 2, Some(1), "Readme");
    insert_entry(c, 3, 3, Some(1), "README");
}

#[test]
fn duplicate_file_identity_on_one_volume_is_rejected() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    insert_object(c, 1, &[9; 16], false);
    let dup = c.execute(
        "INSERT INTO filesystem_objects(volume_id, file_id, is_directory) VALUES (1, ?1, 0)",
        params![[9u8; 16].as_slice()],
    );
    assert!(dup.is_err());
    // Volumes without file ids (FAT) may have any number of NULL identities.
    for _ in 0..2 {
        c.execute("INSERT INTO filesystem_objects(volume_id, file_id, is_directory) VALUES (1, NULL, 0)", [])
            .unwrap();
    }
}

#[test]
fn only_one_root_entry_per_volume() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    insert_object(c, 1, &[1; 8], true);
    insert_object(c, 2, &[2; 8], true);
    insert_entry(c, 1, 1, None, "");
    let second = c.execute(
        "INSERT INTO filesystem_entries(object_id, volume_id, parent_id, name, name_folded) VALUES (2, 1, NULL, '', '')",
        [],
    );
    assert!(second.is_err());
}

#[test]
fn foreign_keys_are_enforced() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let r = db.connection().execute(
        "INSERT INTO filesystem_objects(volume_id, is_directory) VALUES (999, 0)",
        [],
    );
    assert!(r.is_err());
}

#[test]
fn protected_registry_values_cannot_carry_data() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    c.execute(
        "INSERT INTO registry_keys(id, hive, view, name, name_folded, path_folded) VALUES (1, 'HKLM', 64, '', '', '')",
        [],
    )
    .unwrap();
    let r = c.execute(
        "INSERT INTO registry_values(key_id, name, name_folded, value_type, data_size, searchable_data, is_protected)
         VALUES (1, 'Password', 'password', 1, 8, 'secret', 1)",
        [],
    );
    assert!(r.is_err(), "protected value with data must be rejected");
    c.execute(
        "INSERT INTO registry_values(key_id, name, name_folded, value_type, data_size, is_protected)
         VALUES (1, 'Password', 'password', 1, 8, 1)",
        [],
    )
    .unwrap();
}

#[test]
fn registry_view_and_user_scope_roots_are_distinct() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    let ins = |hive: &str, sid: Option<&str>, view: i64| {
        c.execute(
            "INSERT INTO registry_keys(hive, user_sid, view, name, name_folded, path_folded) VALUES (?1, ?2, ?3, '', '', '')",
            params![hive, sid, view],
        )
    };
    ins("HKLM", None, 64).unwrap();
    ins("HKLM", None, 32).unwrap();
    ins("HKU", Some("S-1-5-21-1"), 64).unwrap();
    ins("HKU", Some("S-1-5-21-2"), 64).unwrap();
    assert!(ins("HKLM", None, 64).is_err(), "duplicate root");
    assert!(ins("HKXX", None, 64).is_err(), "unknown hive");
}

#[test]
fn shared_or_protected_removal_items_cannot_be_approved() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    c.execute(
        "INSERT INTO removal_jobs(id, application_name, mode, strategy, status, created_ms)
         VALUES (1, 'Test', 'force', 'manual', 'planned', 0)",
        [],
    )
    .unwrap();
    for confidence in ["shared", "protected"] {
        let r = c.execute(
            "INSERT INTO removal_items(job_id, target_kind, target, confidence, action, approved, evidence)
             VALUES (1, 'file', 'C:\\Windows\\x.dll', ?1, 'delete', 1, '[]')",
            [confidence],
        );
        assert!(r.is_err(), "{confidence} item approved");
    }
    c.execute(
        "INSERT INTO removal_items(job_id, target_kind, target, confidence, action, approved, evidence)
         VALUES (1, 'file', 'C:\\Program Files\\Test\\t.exe', 'confirmed', 'quarantine', 1, '[]')",
        [],
    )
    .unwrap();
}

#[test]
fn user_scoped_applications_require_a_sid() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    let ins = |key: &str, scope: &str, sid: Option<&str>| {
        c.execute(
            "INSERT INTO applications(identity_key, display_name, display_name_folded, scope, user_sid,
                                      install_kind, first_seen_ms, last_seen_ms)
             VALUES (?1, 'App', 'app', ?2, ?3, 'win32', 0, 0)",
            params![key, scope, sid],
        )
    };
    assert!(ins("a", "user", None).is_err());
    assert!(ins("b", "machine", Some("S-1-5-21-1")).is_err());
    ins("c", "user", Some("S-1-5-21-1")).unwrap();
    ins("d", "machine", None).unwrap();
}

#[test]
fn evidence_must_be_valid_json() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    c.execute(
        "INSERT INTO removal_jobs(id, application_name, mode, strategy, status, created_ms)
         VALUES (1, 'Test', 'standard', 'leftovers', 'planned', 0)",
        [],
    )
    .unwrap();
    let r = c.execute(
        "INSERT INTO removal_items(job_id, target_kind, target, confidence, action, evidence)
         VALUES (1, 'file', 'x', 'low', 'skip', 'not json')",
        [],
    );
    assert!(r.is_err());
}

#[test]
fn write_transaction_is_atomic() {
    let (_dir, path) = temp_db();
    let mut db = Database::open(&path).unwrap();
    let result: Result<(), DatabaseError> = db.write(|tx| {
        tx.execute(
            "INSERT INTO volumes(volume_guid_path, first_seen_ms, last_seen_ms) VALUES ('a', 0, 0)",
            [],
        )?;
        tx.execute("INSERT INTO volumes(volume_guid_path, first_seen_ms, last_seen_ms) VALUES ('a', 0, 0)", [])?;
        Ok(())
    });
    assert!(result.is_err());
    let n: i64 = db.connection().query_row("SELECT count(*) FROM volumes", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn concurrent_reader_sees_committed_snapshot_while_writer_is_open() {
    let (_dir, path) = temp_db();
    let mut writer = Database::open(&path).unwrap();
    let reader = Database::open_read_only(&path).unwrap();
    writer
        .write(|tx| {
            tx.execute("INSERT INTO volumes(volume_guid_path, first_seen_ms, last_seen_ms) VALUES ('v', 0, 0)", [])?;
            Ok(())
        })
        .unwrap();
    let n: i64 = reader.connection().query_row("SELECT count(*) FROM volumes", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}

// ───────────── migration 2 ─────────────

#[test]
fn migration_2_preserves_volume_rows_and_their_dependents() {
    let (_dir, path) = temp_db();
    let v1 = &wm_database::MIGRATIONS[..1];
    {
        let db = Database::open_with_migrations(&path, v1).unwrap();
        let c = db.connection();
        insert_volume(c, 1);
        c.execute("INSERT INTO volume_mount_points(volume_id, mount_path) VALUES (1, 'C:\\')", []).unwrap();
        insert_object(c, 1, &[1; 8], true);
        insert_entry(c, 1, 1, None, "");
    }
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    assert_eq!(db.schema_version().unwrap(), LATEST_SCHEMA_VERSION);
    let (n_vol, n_mp, n_entries): (i64, i64, i64) = c
        .query_row(
            "SELECT (SELECT count(*) FROM volumes), (SELECT count(*) FROM volume_mount_points),
                    (SELECT count(*) FROM filesystem_entries)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((n_vol, n_mp, n_entries), (1, 1, 1), "rebuild must not cascade-delete");
    let fk: i64 = c.pragma_query_value(None, "foreign_keys", |r| r.get(0)).unwrap();
    assert_eq!(fk, 1, "foreign keys re-enabled after the rebuild");
    db.integrity_check().unwrap();
    // Foreign keys from dependents still point at the rebuilt table.
    assert!(c.execute("INSERT INTO volume_mount_points(volume_id, mount_path) VALUES (99, 'X:\\')", []).is_err());
    c.execute("UPDATE volumes SET index_status = 'indexed', status_detail = 'ok' WHERE id = 1", []).unwrap();
    c.execute("DELETE FROM volumes WHERE id = 1", []).unwrap();
    let left: i64 = c.query_row("SELECT count(*) FROM filesystem_entries", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "cascade from the rebuilt volumes table still works");
}

#[test]
fn replacing_an_entrys_object_releases_the_orphaned_object() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    insert_object(c, 1, &[1; 8], true);
    insert_entry(c, 1, 1, None, "");
    insert_object(c, 2, &[2; 8], false);
    insert_object(c, 3, &[3; 8], false);
    insert_entry(c, 2, 2, Some(1), "file");
    c.execute("UPDATE filesystem_entries SET object_id = 3 WHERE id = 2", []).unwrap();
    let old: i64 = c.query_row("SELECT count(*) FROM filesystem_objects WHERE id = 2", [], |r| r.get(0)).unwrap();
    assert_eq!(old, 0);
}

#[test]
fn only_one_active_scan_job_per_volume_root() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    let ins = |status: &str| {
        c.execute(
            "INSERT INTO scan_jobs(kind, volume_id, status, root_path, created_ms) VALUES ('filesystem', 1, ?1, 'R', 0)",
            [status],
        )
    };
    ins("running").unwrap();
    assert!(ins("interrupted").is_err(), "second active job for the same root");
    ins("completed").unwrap();
    ins("cancelled").unwrap();
}

#[test]
fn pending_directories_disappear_with_their_job_or_entry() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    insert_volume(c, 1);
    insert_object(c, 1, &[1; 8], true);
    insert_entry(c, 1, 1, None, "");
    c.execute("INSERT INTO scan_jobs(id, kind, volume_id, status, created_ms) VALUES (7, 'filesystem', 1, 'running', 0)", [])
        .unwrap();
    c.execute("INSERT INTO scan_pending_directories(scan_job_id, entry_id, path, depth) VALUES (7, 1, 'X', 0)", [])
        .unwrap();
    c.execute("DELETE FROM scan_jobs WHERE id = 7", []).unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM scan_pending_directories", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn removed_scheduled_tasks_can_be_recorded_for_restore() {
    let (_dir, path) = temp_db();
    let db = Database::open(&path).unwrap();
    let c = db.connection();
    let job: i64 = c
        .query_row(
            "INSERT INTO removal_jobs (application_name, mode, strategy, status, created_ms) VALUES ('X', 'standard', 'leftovers', 'approved', 0) RETURNING id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let item: i64 = c
        .query_row(
            "INSERT INTO removal_items (job_id, target_kind, target, confidence, action, approved, evidence)
             VALUES (?1, 'scheduled_task', '\\X\\Updater', 'high', 'delete', 1, '[]') RETURNING id",
            [job],
            |r| r.get(0),
        )
        .unwrap();
    let record = |kind: &str| {
        c.execute(
            "INSERT INTO recovery_entries (removal_item_id, kind, original_path, backup_path, metadata, is_restorable, created_ms)
             VALUES (?1, ?2, '\\X\\Updater', NULL, '{}', 1, 0)",
            params![item, kind],
        )
    };
    record("task_definition").unwrap();
    record("file_quarantine").unwrap();
    assert!(record("bogus").is_err(), "the kind list is still enforced");
    let n: i64 = c.query_row("SELECT count(*) FROM recovery_entries WHERE removal_item_id = ?1", [item], |r| r.get(0)).unwrap();
    assert_eq!(n, 2);
    // Deleting the job still removes its recovery entries.
    c.execute("DELETE FROM removal_jobs WHERE id = ?1", [job]).unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM recovery_entries", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}
