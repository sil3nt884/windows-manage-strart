-- Migration 4: a trigram index over folded entry names, so substring searches ("notepad",
-- "*.exe") read matching rows from an index instead of scanning every name. It is an
-- external-content FTS5 table over filesystem_entries, kept in step by triggers, so every
-- writer path (scans, monitors, removal updates) maintains it without code changes.

CREATE VIRTUAL TABLE entry_names USING fts5(
    name_folded,
    content = 'filesystem_entries',
    content_rowid = 'id',
    tokenize = 'trigram',
    detail = 'none'
);

INSERT INTO entry_names (entry_names) VALUES ('rebuild');

CREATE TRIGGER entry_names_after_insert AFTER INSERT ON filesystem_entries BEGIN
    INSERT INTO entry_names (rowid, name_folded) VALUES (new.id, new.name_folded);
END;

CREATE TRIGGER entry_names_after_delete AFTER DELETE ON filesystem_entries BEGIN
    INSERT INTO entry_names (entry_names, rowid, name_folded) VALUES ('delete', old.id, old.name_folded);
END;

CREATE TRIGGER entry_names_after_update AFTER UPDATE OF name_folded ON filesystem_entries BEGIN
    INSERT INTO entry_names (entry_names, rowid, name_folded) VALUES ('delete', old.id, old.name_folded);
    INSERT INTO entry_names (rowid, name_folded) VALUES (new.id, new.name_folded);
END;

