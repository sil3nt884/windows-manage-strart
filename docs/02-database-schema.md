# 2. Database schema

The SQL in `migrations/` is the source of truth; this document explains the choices.

## 2.1 File, versioning and connection settings

* Location: `%ProgramData%\WindowsManager\index.sqlite3`. The directory is created with a
  protected DACL granting full control to `SYSTEM` and `BUILTIN\Administrators` only; WAL and
  SHM files inherit it. Backups and quarantine live in sibling directories with the same DACL.
* `PRAGMA application_id = 0x574D4752` ("WMGR"): the tool refuses to migrate a file that carries
  a different id, so a wrong path can never be "upgraded" into our schema.
* `PRAGMA user_version` = number of the last applied migration. Each migration runs inside one
  `IMMEDIATE` transaction together with the `user_version` bump, so a crash leaves either the old
  or the new version. A file whose version is newer than the binary knows is refused (no
  downgrade, no partial use).
* Per connection: `foreign_keys = ON`, a busy handler that waits up to 5 s for the write lock
  (see *Write turns* below), `journal_mode = WAL`,
  `synchronous = NORMAL` (WAL makes this crash-safe; at most the last commits are lost on power
  failure, which the journal checkpoints recover), `temp_store = MEMORY`,
  `cache_size` bounded (default 64 MiB writer, 16 MiB per reader).
* Write turns: SQLite lets one connection write at a time, and a writer that finds the lock
  taken sleeps and tries again. Long runs of write batches (scans, the registry mirror) commit
  every 50–100 ms but used to take the lock straight back, so a waiting writer (the window's
  settings, log, removal plans) almost never got it and failed after 5 s. Now a waiting writer
  sets the named event `Global\WindowsManager.IndexWriteWaiting` (SYSTEM and administrators only;
  `Local\…` for a process without SeCreateGlobalPrivilege), and a long run that sees it after a
  commit pauses 30 ms so the waiter goes first (`wm_database::give_way`).
* Startup runs `PRAGMA quick_check`; a failure stops indexing, preserves the file, and offers
  rebuild. `PRAGMA integrity_check` runs in maintenance windows. The service checks before it
  starts indexing. The window checks in the background once it is on screen (the check reads the
  whole file: about 3–6 s for a 613 MB index): searching and reading start at once, while the
  window's queues that change the index (settings, log, removals, the application inventory)
  wait for the check and refuse every job if it fails; the window then reports the failure and
  closes, as it did when the check ran first.

## 2.2 Identity model for the filesystem

A file on NTFS has one identity (volume serial + 128-bit file id) and possibly several names
(hard links). The schema therefore separates:

* `filesystem_objects` – one row per native identity: size, allocation, attributes, timestamps,
  reparse tag, link count, last USN.
* `filesystem_entries` – one row per name: parent entry, name, folded name, extension. A trigger
  deletes an object when its last entry disappears.
* `directory_paths` – the full folded path of each **directory** entry. Files derive their path
  as `directory path + name`, so a directory rename rewrites only descendant directory rows, not
  every file. `path:` queries match directory paths and then select their children.

Volumes without stable file ids (FAT32, exFAT) store `file_id = NULL`; each entry then gets its
own object row and identity is the path.

Uniqueness: `(parent_id, name)` uses the exact name, not the folded one, because NTFS supports
per-directory case sensitivity. Volume roots have `parent_id IS NULL`; a partial unique index
allows one root per volume.

Timestamps from the filesystem are stored as FILETIME (100 ns since 1601, `INTEGER`). Application
bookkeeping timestamps are Unix milliseconds. Column names end in `_ft` or `_ms` accordingly.

## 2.3 Registry

`registry_keys` is a tree (parent pointer) with `hive`, `user_sid` (for `HKU` and per-user
data), and `view` (`64`, `32`, or `0` for keys that are not redirected and therefore exist in
one shared view). Registry names are case-insensitive, so uniqueness is on the folded name.

`registry_values` stores name, type and size for every value, but `searchable_data` only for
types and keys the sensitivity policy allows (see threat model §5.4). `is_protected = 1` means
the value exists but its data is never stored, shown or logged.

## 2.4 Applications and ownership evidence

`applications.identity_key` is a deterministic key that keeps separate what must stay separate:

```
msix:<package full name>
msi:<product code>:<scope>:<user sid or ->
arp:<hive>:<view>:<user sid or ->:<uninstall subkey name>
portable:<volume id>:<file id of main executable>
```

Evidence rows (`application_files`, `application_registry`) carry a `confidence`
(`confirmed`, `high`, `medium`, `low`, `shared`, `protected`) and an `evidence` JSON array of
signals; the ownership model document defines how confidence is computed.

## 2.5 Jobs, checkpoints and recovery

* `journal_checkpoints` – one row per volume: journal id and the next USN to read, written in the
  same transaction as the changes up to that USN.
* `registry_snapshots` – last-write time per watched root, for startup reconciliation.
* `scan_jobs` / `scan_issues` – progress, resumable state, and every location that could not be
  read (access denied, unsupported, sharing violation) so coverage is reported honestly.
* `removal_jobs` / `removal_items` – the reviewed plan, per-item approval and outcome.
* `recovery_entries` – quarantine and backup locations, the SDDL and registry data needed to
  restore, and whether restoration is possible at all.

## 2.6 Indexes and search

Migration 1 creates B-tree indexes for parent relationships, folded names, extensions, size and
modification time. Substring search acceleration (FTS5 `trigram` tokenizer vs. scanning the
compact `name_folded` index) is decided by the phase-4 benchmark on a 10-million-entry
fixture and added as a later migration; token-based FTS alone is not assumed to satisfy substring
search.

## 2.7 Migration 2 — resumable scans (phase 2)

Migration 2 runs with foreign keys switched off for the duration of its transaction (it rebuilds
`volumes`), and `pragma_foreign_key_check` must report nothing before it commits.

* `volumes` is rebuilt to allow the `indexed` status and to add `status_detail`, the reason shown
  for `unsupported` or `needs_reconcile` volumes (for example "scan cancelled; the index is
  incomplete"). Existing rows and everything that references them are preserved.
* `filesystem_entries.scan_generation` holds the id of the scan job that last saw the entry. After
  a directory is enumerated, children whose generation differs were not seen and are deleted in
  the same transaction; the release triggers then drop objects with no remaining name.
* Trigger `filesystem_entries_release_replaced_object`: when a name now refers to a different
  file id (a file replaced by another under the same name), the old object is deleted if nothing
  else refers to it.
* `scan_jobs` gains `root_path`, `display_root` and `directories_processed`; a partial unique index
  allows at most one unfinished job per volume and root, which is what a new scan resumes.
* `scan_pending_directories(scan_job_id, entry_id, path, depth)` is the durable work queue. A row is
  added when a directory is discovered and removed in the transaction that stores that directory's
  children. Cancelling a job clears its rows; an interrupted job keeps them. Rows disappear with
  their job or their entry (`ON DELETE CASCADE`).
* Jobs left `running` or `paused` by a process that stopped are marked `interrupted` when the
  writer opens the index, and resume on the next scan of the same target.
