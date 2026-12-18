# 7. Scanner benchmarks

Recorded 2026-12-17 in phase 2. Re-run whenever the scanner, the writer or the schema changes.

## 7.1 Conditions

| | |
|---|---|
| Machine | AMD Ryzen 9 3900X (12 cores, 24 threads), one NVMe disk holding every volume |
| OS | Windows 11 Pro 10.0.26300 x64, NTFS system volume |
| Build | Rust 1.98.0, `--release` (thin LTO, `panic=abort`), static CRT |
| Token | **unelevated** (split administrator token, Medium integrity): no `SeBackupPrivilege`, so some system directories are unreadable and recorded as issues |
| Cache | warm: each run starts with a discarded warm-up enumeration of the same tree |
| Index | a new temporary database per run; size measured after `wal_checkpoint(TRUNCATE)` |

Tool: `cargo run --release -p wm-indexer --example scan_bench -- <directory> [workers...]`. It only
reads the scanned tree. For each worker count it measures:

* **enumerate**: native enumeration alone (`FileIdExtdDirectoryInfo`, 64 KiB buffers, the scanner's
  traversal rules, no database): the upper bound for the scanner;
* **index**: a complete scan into the index (`start_scan`, default options apart from the worker
  count, no USN journal query).

## 7.2 Results

`C:\Program Files`: 7 862 directories, 88 834 entries, 2 unreadable.

| Workers | Enumerate (entries/s) | Index (entries/s) | Index time | Index size |
|---:|---:|---:|---:|---:|
| 1 | 121 520 | 26 156 | 3.40 s | 34.4 MB |
| 2 | 158 542 | 26 884 | 3.30 s | 34.5 MB |
| 4 | 260 172 | 26 702 | 3.33 s | 34.2 MB |
| 8 | 452 355 | 25 776 | 3.45 s | 34.1 MB |

`C:\Windows`: 84 207 directories, 262 433 entries (one directory per three entries, mostly
WinSxS), 51 unreadable.

| Workers | Enumerate (entries/s) | Index (entries/s) | Index time | Index size |
|---:|---:|---:|---:|---:|
| 1 | 26 270 | 13 096 | 20.04 s | 140.5 MB |
| 4 | 67 264 | 17 498 | 15.00 s | 140.1 MB |
| 8 | 110 485 | 18 145 | 14.46 s | 140.0 MB |

Generated fixture (`hundred_thousand_entries_match_the_reference_walk`, 5 001 directories,
103 600 entries, 4 workers): 3.27 s, 31 682 entries/s.

## 7.3 Findings

* **Enumeration scales with workers** (×3.7 from 1 to 8 workers on Program Files, ×4.2 on
  Windows). Opening a directory costs far more than reading its entries, so directory-heavy trees
  enumerate several times slower per entry.
* **Indexing is bound by the single writer**: about 26 000 entries/s on a typical tree and
  18 000 entries/s on a directory-heavy one, so extra workers help only until the writer is
  saturated (4 workers on these trees). At these rates a volume with 2 million entries indexes
  in about 1.5–2 minutes on this machine. The NVMe default of 8 workers stays because it costs
  nothing here and helps on cold caches, where enumeration waits on I/O.
* Three writer changes made during phase 2 came from these measurements (Program Files, 4 workers:
  14 300 → about 19 000 → 26 700 entries/s):
  1. When workers had run out of directories, the writer still waited for its full flush interval
     before committing the results that would give them more. It now wakes on that deadline.
  2. Statements are cached and the writer checkpoints the WAL every 64 MB instead of 4 MB, so hot
     index pages are copied into the database less often.
  3. Results are applied inside an open write transaction and the directories they reveal go to
     workers at once; commits happen every 100 ms or 20 000 entries. Before, workers received new
     directories only after each commit, which forced about 30 small commits a second
     (C:\Windows, 8 workers: 8 700 → 18 100 entries/s). Atomicity per directory is unchanged: a
     directory, its children and its removal from the pending queue always commit together.
* Where the writer's time goes (C:\Windows, before change 3): inserting objects and entries about
  30 µs per entry (eight B-trees per entry: the two tables and their indexes), and commit overhead
  about 6 ms per commit. A bulk-load mode (building secondary indexes after a first full scan)
  is the next lever if phase 4 needs faster first scans; it is not implemented.
* **Index size** is about 390 bytes per entry on Program Files and 535 bytes per entry on
  C:\Windows, where long folded directory paths (`directory_paths`) dominate. Phase 4 reviews this
  together with the search indexes.

## 7.4 Memory bound

Directories held in memory per job are limited to `queue_per_job` (64) queued directories, plus
one listing per worker, plus `results_capacity` (32) finished listings waiting for the writer:
at most 64 + workers + 32. The rest of the frontier lives in `scan_pending_directories`, so
memory does not grow with the size of the tree. The tests measure the largest number of in-memory
directories (`max_in_flight`): exactly 100 (64 + 4 + 32) on the 100 000-entry fixture, and at most
16 with the reduced settings of `memory_held_for_queued_directories_is_bounded`. A listing holds a
whole directory, so the largest single directory still determines peak memory (about 100 bytes
plus the name per entry).

## 7.5 Not measured

* **`FSCTL_ENUM_USN_DATA`** (reading the MFT through the change journal) was not benchmarked: it
  requires an elevated token and the test session runs unelevated. The brief's comparison stays
  open; it moves to phase 3, where the USN journal is used anyway.
* **HDD, SATA SSD and removable devices**: this machine has only an NVMe disk, so their worker
  defaults (HDD/removable 2, SSD 4) are still the initial estimates.
* **Cold cache**: every figure is warm-cache. A cold first scan will be slower, mainly in
  enumeration.
* **Elevated scans**: with `SeBackupPrivilege` enabled, the directories reported as unreadable
  here would be indexed too.
