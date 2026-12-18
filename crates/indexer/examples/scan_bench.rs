//! Scanner benchmark. Read-only towards the scanned tree; the index is written to a temporary
//! directory that is deleted afterwards.
//!
//! cargo run --release -p wm-indexer --example scan_bench -- <directory> [workers...]
//!
//! For each worker count it measures:
//! * `enumerate`: native enumeration alone (FileIdExtdDirectoryInfo, same traversal rules as the
//!   scanner, no database), the upper bound for the scanner;
//! * `index`: a full scan into a fresh index (enumeration + SQLite writes).
//!
//! Runs are warm-cache: the first pass is a discarded warm-up so later passes compare fairly.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use wm_database::Database;
use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_windows_api::dirent::{DirectoryReader, is_name_surrogate};
use wm_windows_api::fs::verbatim;
use wm_windows_api::volume::DeviceKind;

fn main() {
    let mut args = std::env::args().skip(1);
    let root = PathBuf::from(args.next().expect("usage: scan_bench <directory> [workers...]"));
    let mut workers: Vec<usize> = args.map(|a| a.parse().expect("worker count")).collect();
    if workers.is_empty() {
        workers = vec![1, 2, 4, 8];
    }
    let root = verbatim(&root);
    println!("root: {}", root.display());
    let warm = enumerate(&root, 4);
    println!("warm-up: {} directories, {} entries, {} unreadable in {:.2?}", warm.0, warm.1, warm.2, warm.3);
    println!("{:>7} | {:>13} | {:>13} | {:>9} | {:>10}", "workers", "enumerate/s", "index/s", "index", "db size");
    for &w in &workers {
        let (_, entries, _, e_time) = enumerate(&root, w);
        let (i_entries, i_time, db_bytes) = index(&root, w);
        println!(
            "{w:>7} | {:>13.0} | {:>13.0} | {:>8.2}s | {:>7.1} MB",
            entries as f64 / e_time.as_secs_f64(),
            i_entries as f64 / i_time.as_secs_f64(),
            i_time.as_secs_f64(),
            db_bytes as f64 / 1_048_576.0
        );
    }
}

/// Parallel enumeration with the scanner's traversal rules, without a database.
fn enumerate(root: &Path, workers: usize) -> (u64, u64, u64, Duration) {
    let queue = Mutex::new(vec![root.to_path_buf()]);
    let busy = AtomicUsize::new(0);
    let (dirs, entries, unreadable) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let started = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let mut batch = Vec::new();
                loop {
                    let next = {
                        let mut q = queue.lock().unwrap();
                        let item = q.pop();
                        if item.is_some() {
                            busy.fetch_add(1, Ordering::AcqRel);
                        }
                        item
                    };
                    let Some(dir) = next else {
                        if busy.load(Ordering::Acquire) == 0 {
                            return;
                        }
                        std::thread::yield_now();
                        continue;
                    };
                    match DirectoryReader::open(&dir) {
                        Ok(mut reader) => {
                            batch.clear();
                            loop {
                                match reader.next_batch(&mut batch) {
                                    Ok(true) => {}
                                    Ok(false) => break,
                                    Err(_) => {
                                        unreadable.fetch_add(1, Ordering::Relaxed);
                                        break;
                                    }
                                }
                            }
                            dirs.fetch_add(1, Ordering::Relaxed);
                            entries.fetch_add(batch.len() as u64, Ordering::Relaxed);
                            let subdirs: Vec<PathBuf> = batch
                                .iter()
                                .filter(|e| {
                                    e.attributes & 0x10 != 0
                                        && !is_name_surrogate(e.reparse_tag)
                                        && e.attributes & 0x0004_0000 == 0
                                })
                                .map(|e| dir.join(&e.name))
                                .collect();
                            queue.lock().unwrap().extend(subdirs);
                        }
                        Err(_) => {
                            unreadable.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    busy.fetch_sub(1, Ordering::AcqRel);
                }
            });
        }
    });
    (dirs.into_inner(), entries.into_inner(), unreadable.into_inner(), started.elapsed())
}

fn index(root: &Path, workers: usize) -> (u64, Duration, u64) {
    let tmp = std::env::temp_dir().join(format!("wm-scan-bench-{}-{workers}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let db_path = tmp.join("index.sqlite3");
    let volume_id: i64 = Database::open(&db_path)
        .unwrap()
        .connection()
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms)
             VALUES ('bench', 'NTFS', 0, 0) RETURNING id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let target = ScanTarget {
        volume_id,
        root_path: root.to_string_lossy().into_owned(),
        display_root: root.to_string_lossy().trim_start_matches(r"\\?\").to_owned(),
        physical_disk: Some(0),
        device_kind: DeviceKind::Unknown,
    };
    let options = ScanOptions { workers: Some(workers), query_journal: false, ..ScanOptions::default() };
    let started = Instant::now();
    let summary = start_scan(&db_path, vec![target], options).unwrap().wait().unwrap();
    let elapsed = started.elapsed();
    // Fold the WAL into the database so the size is the index itself.
    Database::open(&db_path)
        .unwrap()
        .connection()
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let size = std::fs::metadata(&db_path).unwrap().len();
    let _ = std::fs::remove_dir_all(&tmp);
    (summary.jobs[0].entries as u64, elapsed, size)
}
