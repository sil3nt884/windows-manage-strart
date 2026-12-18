-- Migration 3: application settings (including the isolation scope) and the activity log.

CREATE TABLE settings (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
) STRICT, WITHOUT ROWID;

-- What the application did and what failed, for the activity view. Never holds file contents,
-- registry data or command lines with arguments.
CREATE TABLE activity_log (
    id           INTEGER PRIMARY KEY,
    recorded_ms  INTEGER NOT NULL,
    category     TEXT    NOT NULL
                 CHECK (category IN ('scope', 'scan', 'monitor', 'registry', 'applications',
                                     'launch', 'removal', 'recovery', 'disk', 'service')),
    level        TEXT    NOT NULL CHECK (level IN ('info', 'warning', 'error')),
    message      TEXT    NOT NULL
) STRICT;

CREATE INDEX activity_log_recent ON activity_log(recorded_ms);
