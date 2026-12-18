//! Search latency benchmark: scans a directory into a temporary index, then times queries.
//!
//! `cargo run --release -p wm-search --example search_bench -- <directory> [repeats]`
//! Read-only on the scanned tree.

#![allow(clippy::print_stdout)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rusqlite::params;
use wm_database::Database;
use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_search::{Context, Sort, parse, search};
use wm_windows_api::volume::DeviceKind;

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("directory"));
    let repeats: usize = std::env::args().nth(2).and_then(|r| r.parse().ok()).unwrap_or(20);
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("bench.db");
    let db = Database::open(&db_path).unwrap();
    let volume_id: i64 = db
        .connection()
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms) VALUES (?1, 'NTFS', 0, 0) RETURNING id",
            params![format!("bench:{}", root.display())],
            |r| r.get(0),
        )
        .unwrap();
    let target = ScanTarget {
        volume_id,
        root_path: wm_windows_api::fs::verbatim(&root).to_string_lossy().into_owned(),
        display_root: root.to_string_lossy().into_owned(),
        physical_disk: Some(0),
        device_kind: DeviceKind::Ssd,
    };
    let started = Instant::now();
    start_scan(&db_path, vec![target], ScanOptions { query_journal: false, ..ScanOptions::default() }).unwrap().wait().unwrap();
    let entries = wm_search::entry_count(db.connection()).unwrap();
    println!("Indexed {} entries from {} in {:.1} s", entries, root.display(), started.elapsed().as_secs_f64());
    drop(db);

    let conn = wm_search::open(&db_path).unwrap();
    let clock = wm_search::Clock { now_ft: 134_100_000_000_000_000, utc_offset_minutes: 0 };
    let ctx = Context { current_user_sid: None };
    println!("{:<32} {:>8} {:>10} {:>10} {:>10}", "query (limit 2000)", "results", "median ms", "p95 ms", "max ms");
    for text in [
        "notepad",
        "kernel32.dll",
        "*.exe",
        "ext:dll size:>1mb",
        "system32 ext:exe",
        "\"windows defender\"",
        "regex:^api-ms-win-.*\\.dll$",
        "modified:>2025-01-01",
        "a",
        "zzzz-not-there",
    ] {
        let q = parse(text, &clock).unwrap();
        let mut times: Vec<Duration> = Vec::new();
        let mut n = 0;
        for _ in 0..repeats {
            let t = Instant::now();
            let o = search(conn.connection(), &q, Sort::default(), 2000, &ctx).unwrap();
            times.push(t.elapsed());
            n = o.hits.len();
        }
        times.sort();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!(
            "{:<32} {:>8} {:>10.2} {:>10.2} {:>10.2}",
            text,
            n,
            ms(times[times.len() / 2]),
            ms(times[(times.len() * 95 / 100).min(times.len() - 1)]),
            ms(*times.last().unwrap())
        );
    }
}
