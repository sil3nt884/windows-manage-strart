-- Migration 1: initial schema.
-- Conventions: *_ft = Windows FILETIME (100 ns ticks since 1601-01-01 UTC),
--              *_ms = Unix epoch milliseconds, booleans are INTEGER 0/1.
-- The migration runner wraps this file in a transaction and sets user_version.

-- ───────────────────────────── Volumes ─────────────────────────────

CREATE TABLE volumes (
    id                INTEGER PRIMARY KEY,
    volume_guid_path  TEXT    NOT NULL UNIQUE,          -- \\?\Volume{GUID}\
    serial_number     INTEGER,                          -- 64-bit where available
    filesystem        TEXT,                             -- NTFS, ReFS, FAT32, exFAT, ...
    label             TEXT,
    capabilities      INTEGER NOT NULL DEFAULT 0,       -- bit flags, see crates/core
    device_kind       TEXT    NOT NULL DEFAULT 'unknown'
                      CHECK (device_kind IN ('hdd', 'ssd', 'nvme', 'removable', 'unknown')),
    physical_disk     INTEGER,                          -- disk number used to group scan concurrency
    total_bytes       INTEGER,
    free_bytes        INTEGER,
    is_present        INTEGER NOT NULL DEFAULT 1 CHECK (is_present IN (0, 1)),
    index_status      TEXT    NOT NULL DEFAULT 'not_indexed'
                      CHECK (index_status IN ('not_indexed', 'scanning', 'monitored',
                                              'needs_reconcile', 'unsupported', 'offline')),
    first_seen_ms     INTEGER NOT NULL,
    last_seen_ms      INTEGER NOT NULL
) STRICT;

CREATE TABLE volume_mount_points (
    volume_id   INTEGER NOT NULL REFERENCES volumes(id) ON DELETE CASCADE,
    mount_path  TEXT    NOT NULL,                       -- C:\  or  D:\Mounts\Data\
    PRIMARY KEY (volume_id, mount_path)
) STRICT, WITHOUT ROWID;

CREATE INDEX volume_mount_points_path ON volume_mount_points(mount_path);

-- ─────────────────────────── Filesystem ────────────────────────────

-- One row per native file identity. Hard links share one object.
CREATE TABLE filesystem_objects (
    id              INTEGER PRIMARY KEY,
    volume_id       INTEGER NOT NULL REFERENCES volumes(id) ON DELETE CASCADE,
    file_id         BLOB    CHECK (file_id IS NULL OR length(file_id) IN (8, 16)),
    is_directory    INTEGER NOT NULL CHECK (is_directory IN (0, 1)),
    size            INTEGER NOT NULL DEFAULT 0 CHECK (size >= 0),
    allocated_size  INTEGER CHECK (allocated_size IS NULL OR allocated_size >= 0),
    attributes      INTEGER NOT NULL DEFAULT 0,
    created_ft      INTEGER,
    modified_ft     INTEGER,
    accessed_ft     INTEGER,
    changed_ft      INTEGER,
    reparse_tag     INTEGER,
    link_count      INTEGER,
    last_usn        INTEGER,
    is_executable   INTEGER NOT NULL DEFAULT 0 CHECK (is_executable IN (0, 1))
) STRICT;

CREATE UNIQUE INDEX filesystem_objects_identity
    ON filesystem_objects(volume_id, file_id) WHERE file_id IS NOT NULL;
CREATE INDEX filesystem_objects_size     ON filesystem_objects(size);
CREATE INDEX filesystem_objects_modified ON filesystem_objects(modified_ft);

-- One row per name. A hard-linked file has several entries pointing at one object.
CREATE TABLE filesystem_entries (
    id           INTEGER PRIMARY KEY,
    object_id    INTEGER NOT NULL REFERENCES filesystem_objects(id) ON DELETE CASCADE,
    volume_id    INTEGER NOT NULL REFERENCES volumes(id) ON DELETE CASCADE,
    parent_id    INTEGER REFERENCES filesystem_entries(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,                     -- exact on-disk name ('' for a volume root)
    name_folded  TEXT    NOT NULL,                     -- case-folded for case-insensitive search
    extension    TEXT,                                 -- folded, without the dot; NULL if none
    UNIQUE (parent_id, name)
) STRICT;

CREATE UNIQUE INDEX filesystem_entries_volume_root
    ON filesystem_entries(volume_id) WHERE parent_id IS NULL;
CREATE INDEX filesystem_entries_object    ON filesystem_entries(object_id);
CREATE INDEX filesystem_entries_name      ON filesystem_entries(name_folded);
CREATE INDEX filesystem_entries_extension ON filesystem_entries(extension, name_folded);

-- Full folded path of directory entries only; files derive theirs from their parent.
CREATE TABLE directory_paths (
    entry_id     INTEGER PRIMARY KEY REFERENCES filesystem_entries(id) ON DELETE CASCADE,
    path_folded  TEXT    NOT NULL
) STRICT;

CREATE INDEX directory_paths_path ON directory_paths(path_folded);

-- An object without any remaining name no longer exists on disk.
CREATE TRIGGER filesystem_entries_release_object
AFTER DELETE ON filesystem_entries
WHEN NOT EXISTS (SELECT 1 FROM filesystem_entries WHERE object_id = OLD.object_id)
BEGIN
    DELETE FROM filesystem_objects WHERE id = OLD.object_id;
END;

-- ──────────────────────────── Registry ─────────────────────────────

CREATE TABLE registry_keys (
    id             INTEGER PRIMARY KEY,
    parent_id      INTEGER REFERENCES registry_keys(id) ON DELETE CASCADE,
    hive           TEXT    NOT NULL CHECK (hive IN ('HKLM', 'HKU', 'HKCR', 'HKCC')),
    user_sid       TEXT,                              -- set for HKU subtrees
    view           INTEGER NOT NULL CHECK (view IN (0, 32, 64)),  -- 0 = shared (not redirected)
    name           TEXT    NOT NULL,
    name_folded    TEXT    NOT NULL,
    path_folded    TEXT    NOT NULL,                  -- full folded path below the hive
    last_write_ft  INTEGER,
    is_accessible  INTEGER NOT NULL DEFAULT 1 CHECK (is_accessible IN (0, 1))
) STRICT;

CREATE UNIQUE INDEX registry_keys_child ON registry_keys(parent_id, name_folded)
    WHERE parent_id IS NOT NULL;
CREATE UNIQUE INDEX registry_keys_root ON registry_keys(hive, ifnull(user_sid, ''), view)
    WHERE parent_id IS NULL;
CREATE INDEX registry_keys_name ON registry_keys(name_folded);
CREATE INDEX registry_keys_path ON registry_keys(path_folded);

CREATE TABLE registry_values (
    id               INTEGER PRIMARY KEY,
    key_id           INTEGER NOT NULL REFERENCES registry_keys(id) ON DELETE CASCADE,
    name             TEXT    NOT NULL,                -- '' is the default value
    name_folded      TEXT    NOT NULL,
    value_type       INTEGER NOT NULL,
    data_size        INTEGER NOT NULL CHECK (data_size >= 0),
    searchable_data  TEXT,                            -- only when the sensitivity policy allows
    is_protected     INTEGER NOT NULL DEFAULT 0 CHECK (is_protected IN (0, 1)),
    CHECK (is_protected = 0 OR searchable_data IS NULL),
    UNIQUE (key_id, name_folded)
) STRICT;

CREATE INDEX registry_values_name ON registry_values(name_folded);

-- Last-write times of watched roots, for reconciliation on startup.
CREATE TABLE registry_snapshots (
    key_id         INTEGER PRIMARY KEY REFERENCES registry_keys(id) ON DELETE CASCADE,
    last_write_ft  INTEGER NOT NULL,
    reconciled_ms  INTEGER NOT NULL
) STRICT;

-- ────────────────────────── Applications ───────────────────────────

CREATE TABLE applications (
    id                    INTEGER PRIMARY KEY,
    identity_key          TEXT    NOT NULL UNIQUE,
    display_name          TEXT    NOT NULL,
    display_name_folded   TEXT    NOT NULL,
    publisher             TEXT,
    version               TEXT,
    architecture          TEXT    NOT NULL DEFAULT 'unknown'
                          CHECK (architecture IN ('x86', 'x64', 'arm64', 'neutral', 'unknown')),
    scope                 TEXT    NOT NULL CHECK (scope IN ('machine', 'user')),
    user_sid              TEXT,
    install_kind          TEXT    NOT NULL
                          CHECK (install_kind IN ('win32', 'msi', 'msix', 'portable',
                                                  'system_component', 'dependency')),
    install_location      TEXT,
    install_date          TEXT,                       -- as registered (often YYYYMMDD)
    estimated_size_bytes  INTEGER,
    icon_source           TEXT,
    package_full_name     TEXT,
    msi_product_code      TEXT,
    is_favourite          INTEGER NOT NULL DEFAULT 0 CHECK (is_favourite IN (0, 1)),
    is_present            INTEGER NOT NULL DEFAULT 1 CHECK (is_present IN (0, 1)),
    first_seen_ms         INTEGER NOT NULL,
    last_seen_ms          INTEGER NOT NULL,
    CHECK ((scope = 'user') = (user_sid IS NOT NULL))
) STRICT;

CREATE INDEX applications_name      ON applications(display_name_folded);
CREATE INDEX applications_publisher ON applications(publisher);

CREATE TABLE application_files (
    application_id  INTEGER NOT NULL REFERENCES applications(id) ON DELETE CASCADE,
    entry_id        INTEGER NOT NULL REFERENCES filesystem_entries(id) ON DELETE CASCADE,
    confidence      TEXT    NOT NULL
                    CHECK (confidence IN ('confirmed', 'high', 'medium', 'low', 'shared', 'protected')),
    evidence        TEXT    NOT NULL CHECK (json_valid(evidence)),
    PRIMARY KEY (application_id, entry_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX application_files_entry ON application_files(entry_id);

CREATE TABLE application_registry (
    id              INTEGER PRIMARY KEY,
    application_id  INTEGER NOT NULL REFERENCES applications(id) ON DELETE CASCADE,
    key_id          INTEGER NOT NULL REFERENCES registry_keys(id) ON DELETE CASCADE,
    value_id        INTEGER REFERENCES registry_values(id) ON DELETE CASCADE,  -- NULL = whole key
    confidence      TEXT    NOT NULL
                    CHECK (confidence IN ('confirmed', 'high', 'medium', 'low', 'shared', 'protected')),
    evidence        TEXT    NOT NULL CHECK (json_valid(evidence))
) STRICT;

CREATE UNIQUE INDEX application_registry_target
    ON application_registry(application_id, key_id, ifnull(value_id, 0));
CREATE INDEX application_registry_key ON application_registry(key_id);

CREATE TABLE application_shortcuts (
    id                 INTEGER PRIMARY KEY,
    application_id     INTEGER NOT NULL REFERENCES applications(id) ON DELETE CASCADE,
    shortcut_entry_id  INTEGER REFERENCES filesystem_entries(id) ON DELETE SET NULL,
    kind               TEXT    NOT NULL CHECK (kind IN ('lnk', 'advertised', 'aumid', 'executable')),
    target_path        TEXT,
    arguments          TEXT,
    working_directory  TEXT,
    app_user_model_id  TEXT,
    is_primary         INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1))
) STRICT;

CREATE INDEX application_shortcuts_app ON application_shortcuts(application_id);

CREATE TABLE application_uninstallers (
    id                  INTEGER PRIMARY KEY,
    application_id      INTEGER NOT NULL REFERENCES applications(id) ON DELETE CASCADE,
    kind                TEXT    NOT NULL
                        CHECK (kind IN ('registry_command', 'registry_quiet_command', 'msi', 'msix')),
    raw_command         TEXT,                         -- as registered; never executed as-is
    executable_path     TEXT,                         -- parsed and validated
    arguments           TEXT,
    is_supported        INTEGER NOT NULL CHECK (is_supported IN (0, 1)),
    unsupported_reason  TEXT,
    source_key_id       INTEGER REFERENCES registry_keys(id) ON DELETE SET NULL,
    CHECK (is_supported = 1 OR unsupported_reason IS NOT NULL)
) STRICT;

CREATE INDEX application_uninstallers_app ON application_uninstallers(application_id);

-- ──────────────────────── Change tracking ──────────────────────────

CREATE TABLE journal_checkpoints (
    volume_id     INTEGER PRIMARY KEY REFERENCES volumes(id) ON DELETE CASCADE,
    journal_id    INTEGER NOT NULL,
    next_usn      INTEGER NOT NULL CHECK (next_usn >= 0),
    committed_ms  INTEGER NOT NULL
) STRICT;

CREATE TABLE scan_jobs (
    id                INTEGER PRIMARY KEY,
    kind              TEXT    NOT NULL CHECK (kind IN ('filesystem', 'registry', 'applications', 'reconcile')),
    volume_id         INTEGER REFERENCES volumes(id) ON DELETE CASCADE,
    status            TEXT    NOT NULL
                      CHECK (status IN ('pending', 'running', 'paused', 'completed',
                                        'cancelled', 'failed', 'interrupted')),
    start_journal_id  INTEGER,
    start_usn         INTEGER,
    items_processed   INTEGER NOT NULL DEFAULT 0,
    bytes_processed   INTEGER NOT NULL DEFAULT 0,
    issue_count       INTEGER NOT NULL DEFAULT 0,
    resume_state      BLOB,
    created_ms        INTEGER NOT NULL,
    started_ms        INTEGER,
    finished_ms       INTEGER
) STRICT;

CREATE INDEX scan_jobs_status ON scan_jobs(status);

CREATE TABLE scan_issues (
    id           INTEGER PRIMARY KEY,
    scan_job_id  INTEGER NOT NULL REFERENCES scan_jobs(id) ON DELETE CASCADE,
    location     TEXT    NOT NULL,
    kind         TEXT    NOT NULL
                 CHECK (kind IN ('access_denied', 'unsupported', 'sharing_violation',
                                 'path_too_long', 'reparse_skipped', 'other')),
    error_code   INTEGER,
    recorded_ms  INTEGER NOT NULL
) STRICT;

CREATE INDEX scan_issues_job ON scan_issues(scan_job_id);

-- ──────────────────────── Removal and recovery ─────────────────────

CREATE TABLE removal_jobs (
    id                INTEGER PRIMARY KEY,
    application_id    INTEGER REFERENCES applications(id) ON DELETE SET NULL,
    application_name  TEXT    NOT NULL,               -- kept after the application row is gone
    mode              TEXT    NOT NULL CHECK (mode IN ('standard', 'advanced', 'force')),
    strategy          TEXT    NOT NULL CHECK (strategy IN ('official', 'leftovers', 'manual')),
    status            TEXT    NOT NULL
                      CHECK (status IN ('planned', 'approved', 'running', 'completed', 'partial',
                                        'failed', 'cancelled', 'restart_pending')),
    restart_required  INTEGER NOT NULL DEFAULT 0 CHECK (restart_required IN (0, 1)),
    created_ms        INTEGER NOT NULL,
    approved_ms       INTEGER,
    finished_ms       INTEGER
) STRICT;

CREATE TABLE removal_items (
    id            INTEGER PRIMARY KEY,
    job_id        INTEGER NOT NULL REFERENCES removal_jobs(id) ON DELETE CASCADE,
    target_kind   TEXT    NOT NULL
                  CHECK (target_kind IN ('file', 'directory', 'registry_key', 'registry_value',
                                         'service', 'scheduled_task', 'shortcut', 'process')),
    target        TEXT    NOT NULL,
    confidence    TEXT    NOT NULL
                  CHECK (confidence IN ('confirmed', 'high', 'medium', 'low', 'shared', 'protected')),
    action        TEXT    NOT NULL
                  CHECK (action IN ('delete', 'quarantine', 'stop', 'disable',
                                    'delete_on_restart', 'skip')),
    approved      INTEGER NOT NULL DEFAULT 0 CHECK (approved IN (0, 1)),
    status        TEXT    NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending', 'done', 'failed', 'skipped', 'restart_pending', 'restored')),
    error_code    INTEGER,
    evidence      TEXT    NOT NULL CHECK (json_valid(evidence)),
    size_bytes    INTEGER,
    -- Shared or protected items can be listed but never approved for an action.
    CHECK (approved = 0 OR confidence NOT IN ('shared', 'protected'))
) STRICT;

CREATE INDEX removal_items_job ON removal_items(job_id);

CREATE TABLE recovery_entries (
    id               INTEGER PRIMARY KEY,
    removal_item_id  INTEGER NOT NULL REFERENCES removal_items(id) ON DELETE CASCADE,
    kind             TEXT    NOT NULL
                     CHECK (kind IN ('file_quarantine', 'registry_backup', 'security_descriptor',
                                     'service_config')),
    original_path    TEXT    NOT NULL,
    backup_path      TEXT,
    metadata         TEXT    NOT NULL CHECK (json_valid(metadata)),
    is_restorable    INTEGER NOT NULL CHECK (is_restorable IN (0, 1)),
    created_ms       INTEGER NOT NULL,
    restored_ms      INTEGER
) STRICT;

CREATE INDEX recovery_entries_item ON recovery_entries(removal_item_id);
