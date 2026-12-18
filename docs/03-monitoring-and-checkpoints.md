# 3. Event and checkpoint strategy

## 3.1 Principles

1. A checkpoint is only ever written in the same transaction as the index changes it covers.
   After a crash the index and checkpoint agree, and replay resumes from the checkpoint.
2. When the tool cannot prove continuity it reconciles (targeted rescan) rather than guessing.
3. Reconciliation is scoped as narrowly as the evidence allows: directory, then subtree, then
   volume. A full volume rescan happens only when the journal identity changed or the gap cannot
   be bounded, never on a timer.

## 3.2 NTFS / ReFS volumes (USN journal)

Initial scan:

1. `FSCTL_QUERY_USN_JOURNAL` → record `(journal_id, next_usn)` as the *scan start checkpoint*
   in `scan_jobs` **before** enumeration begins. If no journal exists, create one with
   `FSCTL_CREATE_USN_JOURNAL` (default size) only with the user's consent recorded in settings;
   otherwise treat the volume as "directory notification" class.
2. Enumerate and write batches.
3. Replay the journal from the scan start USN to "now" and apply it. Records for files already
   seen with a newer state are idempotent upserts keyed on file id, so changes during the scan
   converge.
4. Commit `journal_checkpoints(volume, journal_id, next_usn)`.

Steady state: one thread per volume calls `FSCTL_READ_USN_JOURNAL` with
`BytesToWaitFor`/`Timeout` so it blocks (no polling). Records pass to the coalescer:

* Key: `(volume, file_id)`. Reasons are OR-ed over a 250 ms window or 4 096 records.
* `RENAME_OLD_NAME` + `RENAME_NEW_NAME` → a move: update the entry's parent and name; for
  directories rewrite `directory_paths` for the subtree in the same transaction.
* `FILE_DELETE` after `FILE_CREATE` in one window → dropped.
* Metadata changes (`DATA_EXTEND`, `BASIC_INFO_CHANGE`, …) → one targeted metadata read by
  file id (`OpenFileById`) at flush time, skipped if the object is already deleted.
* Hard links: `HARD_LINK_CHANGE` → re-read the object's names with `FindFirstFileNameW`.

Failure handling:

| Condition | Detection | Response |
|---|---|---|
| Journal wrapped past checkpoint | `ERROR_JOURNAL_ENTRY_DELETED`, or checkpoint < `LowestValidUsn` | Reconcile volume: re-enumerate, compare by file id, keep unchanged rows |
| Journal deleted / recreated | `journal_id` differs, `ERROR_JOURNAL_NOT_ACTIVE`, `ERROR_JOURNAL_DELETE_IN_PROGRESS` | Same as above, then new checkpoint |
| Service was stopped | On start, checkpoint present and valid | Replay from checkpoint; no rescan |
| Volume removed | `WM_DEVICECHANGE`-equivalent service notification (`RegisterDeviceNotificationW` with `DBT_DEVICEREMOVECOMPLETE`) | Mark `volumes.is_present = 0`; keep rows; searches mark results offline |
| Volume returned | `DBT_DEVICEARRIVAL`, matched by volume GUID path + serial | Validate checkpoint, replay or reconcile |
| Volume serial matches but journal unknown (offline edit elsewhere) | journal id differs | Reconcile volume |

## 3.3 Other volumes (FAT32, exFAT, network excluded)

Use `ReadDirectoryChangesW` (overlapped, recursive, per volume root) with a 64 KiB buffer.
A zero-length completion means overflow → reconcile the watched subtree. Because these
notifications are not durable, every service start reconciles these volumes incrementally:
compare directory last-write times first and re-enumerate only directories whose time changed
(FAT updates directory timestamps on entry changes; this is **verified** in phase 3 fixtures and
otherwise falls back to subtree enumeration).

Network drives are out of scope for indexing in the initial implementation.

## 3.4 Registry

* `RegNotifyChangeKeyValue(REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, watch subtree,
  REG_NOTIFY_THREAD_AGNOSTIC)` on a small set of roots: both views of `HKLM\SOFTWARE`,
  `HKLM\SYSTEM\CurrentControlSet\Services`, and `HKU\<sid>\Software` for each loaded user hive.
* On a signal: wait a 500 ms quiet period, re-arm first (so changes during the reread are not
  lost), then walk the subtree comparing `RegQueryInfoKeyW` last-write times with stored values
  and reread only keys whose time changed.
* Startup: the same last-write comparison runs for every indexed root, because notifications are
  not a durable journal.
* Hive load/unload (user sign-in/out): service session-change notifications trigger indexing or
  marking offline of the `HKU\<sid>` subtree.

## 3.5 Application changes

Application installation and removal are inferred from the index deltas above (uninstall keys,
MSI product registrations, package repository changes via `PackageCatalog` events where
available) and trigger a targeted rediscovery of the affected application only.

## 3.6 Queue bounds and backpressure

| Queue | Bound | When full |
|---|---|---|
| Scanner directory jobs | 65 536 per disk | Workers process before enqueuing more (depth-first spill) |
| Writer batches | 8 batches | Producers block |
| Monitor coalescer | 100 000 keys | Flush immediately; if the writer is blocked, the journal reader stops reading (the journal itself is the buffer) |
| RDCW events | 100 000 keys | Mark the subtree for reconciliation and drop detail |

## 3.7 Freshness reporting

The UI shows per volume: monitoring mode (journal / directory notifications / none),
last applied change time, pending reconciliation, and coverage gaps from `scan_issues`.
