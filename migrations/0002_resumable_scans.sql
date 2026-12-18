-- Migration 2: resumable filesystem scans.
-- Runs with foreign keys disabled (the runner checks foreign_key_check before committing),
-- because the volumes table is rebuilt; dropping it with foreign keys on would cascade.

-- volumes: add the 'indexed' status (scanned, not yet continuously monitored) and a
-- human-readable status_detail, e.g. why a volume is unsupported.
CREATE TABLE volumes_rebuilt (
    id                INTEGER PRIMARY KEY,
    volume_guid_path  TEXT    NOT NULL UNIQUE,
    serial_number     INTEGER,
    filesystem        TEXT,
    label             TEXT,
    capabilities      INTEGER NOT NULL DEFAULT 0,
    device_kind       TEXT    NOT NULL DEFAULT 'unknown'
                      CHECK (device_kind IN ('hdd', 'ssd', 'nvme', 'removable', 'unknown')),
    physical_disk     INTEGER,
    total_bytes       INTEGER,
    free_bytes        INTEGER,
    is_present        INTEGER NOT NULL DEFAULT 1 CHECK (is_present IN (0, 1)),
    index_status      TEXT    NOT NULL DEFAULT 'not_indexed'
                      CHECK (index_status IN ('not_indexed', 'scanning', 'indexed', 'monitored',
                                              'needs_reconcile', 'unsupported', 'offline')),
    status_detail     TEXT,
    first_seen_ms     INTEGER NOT NULL,
    last_seen_ms      INTEGER NOT NULL
) STRICT;

INSERT INTO volumes_rebuilt (id, volume_guid_path, serial_number, filesystem, label, capabilities,
                             device_kind, physical_disk, total_bytes, free_bytes, is_present,
                             index_status, first_seen_ms, last_seen_ms)
SELECT id, volume_guid_path, serial_number, filesystem, label, capabilities,
       device_kind, physical_disk, total_bytes, free_bytes, is_present,
       index_status, first_seen_ms, last_seen_ms
FROM volumes;

DROP TABLE volumes;
ALTER TABLE volumes_rebuilt RENAME TO volumes;

-- Entries carry the id of the scan job that last saw them; after a directory is enumerated,
-- children with an older generation no longer exist and are removed.
ALTER TABLE filesystem_entries ADD COLUMN scan_generation INTEGER NOT NULL DEFAULT 0;

-- When a name is re-pointed at a different object (file replaced), release the old object if
-- nothing else names it.
CREATE TRIGGER filesystem_entries_release_replaced_object
AFTER UPDATE OF object_id ON filesystem_entries
WHEN OLD.object_id <> NEW.object_id
 AND NOT EXISTS (SELECT 1 FROM filesystem_entries WHERE object_id = OLD.object_id)
BEGIN
    DELETE FROM filesystem_objects WHERE id = OLD.object_id;
END;

ALTER TABLE scan_jobs ADD COLUMN root_path TEXT;               -- path the scan opens (\\?\ form)
ALTER TABLE scan_jobs ADD COLUMN display_root TEXT;            -- path shown to users (C:\)
ALTER TABLE scan_jobs ADD COLUMN directories_processed INTEGER NOT NULL DEFAULT 0;

CREATE UNIQUE INDEX scan_jobs_active ON scan_jobs(volume_id, ifnull(root_path, ''))
    WHERE status IN ('pending', 'running', 'paused', 'interrupted');

-- The durable work queue of a scan: directories discovered but not yet enumerated. A directory's
-- children and its removal from this table commit in the same transaction, so a crash never
-- loses or duplicates work.
CREATE TABLE scan_pending_directories (
    scan_job_id  INTEGER NOT NULL REFERENCES scan_jobs(id) ON DELETE CASCADE,
    entry_id     INTEGER NOT NULL REFERENCES filesystem_entries(id) ON DELETE CASCADE,
    path         TEXT    NOT NULL,                        -- exact path used to open it
    depth        INTEGER NOT NULL CHECK (depth >= 0),
    PRIMARY KEY (scan_job_id, entry_id)
) STRICT, WITHOUT ROWID;
