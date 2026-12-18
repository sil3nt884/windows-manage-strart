-- Migration 5: removed scheduled tasks can be restored. A task's complete definition (Task
-- Scheduler XML) is saved before it is deleted, recorded as a 'task_definition' recovery entry.
-- recovery_entries is rebuilt to extend its kind list; nothing references it.

CREATE TABLE recovery_entries_rebuilt (
    id               INTEGER PRIMARY KEY,
    removal_item_id  INTEGER NOT NULL REFERENCES removal_items(id) ON DELETE CASCADE,
    kind             TEXT    NOT NULL
                     CHECK (kind IN ('file_quarantine', 'registry_backup', 'security_descriptor',
                                     'service_config', 'task_definition')),
    original_path    TEXT    NOT NULL,
    backup_path      TEXT,
    metadata         TEXT    NOT NULL CHECK (json_valid(metadata)),
    is_restorable    INTEGER NOT NULL CHECK (is_restorable IN (0, 1)),
    created_ms       INTEGER NOT NULL,
    restored_ms      INTEGER
) STRICT;

INSERT INTO recovery_entries_rebuilt (id, removal_item_id, kind, original_path, backup_path, metadata,
                                      is_restorable, created_ms, restored_ms)
SELECT id, removal_item_id, kind, original_path, backup_path, metadata, is_restorable, created_ms, restored_ms
FROM recovery_entries;

DROP TABLE recovery_entries;
ALTER TABLE recovery_entries_rebuilt RENAME TO recovery_entries;
CREATE INDEX recovery_entries_item ON recovery_entries(removal_item_id);
