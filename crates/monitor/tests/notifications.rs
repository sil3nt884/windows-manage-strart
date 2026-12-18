//! The directory-notification monitor against a temporary folder: every kind of change must
//! reach the index within a second, and the index must then match the folder exactly.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::params;
use wm_database::Database;
use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_monitor::{FileMode, FileMonitor};
use wm_windows_api::volume::DeviceKind;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db_path: PathBuf,
    target: ScanTarget,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(root.join("a").join("b")).unwrap();
    std::fs::create_dir_all(root.join("c")).unwrap();
    std::fs::write(root.join("a").join("one.txt"), b"1").unwrap();
    std::fs::write(root.join("a").join("b").join("two.txt"), b"22").unwrap();
    let db_path = dir.path().join("index.sqlite3");
    let db = Database::open(&db_path).unwrap();
    let volume_id: i64 = db
        .connection()
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms) VALUES (?1, 'NTFS', 0, 0) RETURNING id",
            params![format!("fixture:{}", root.display())],
            |r| r.get(0),
        )
        .unwrap();
    drop(db);
    let target = ScanTarget {
        volume_id,
        root_path: wm_windows_api::fs::verbatim(&root).to_string_lossy().into_owned(),
        display_root: root.to_string_lossy().into_owned(),
        physical_disk: Some(0),
        device_kind: DeviceKind::Ssd,
    };
    start_scan(&db_path, vec![target.clone()], ScanOptions { query_journal: false, ..ScanOptions::default() })
        .unwrap()
        .wait()
        .unwrap();
    Fixture { _dir: dir, root, db_path, target }
}

fn walk(root: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() { name } else { format!("{rel}\\{name}") };
            let md = e.metadata().unwrap();
            if md.is_dir() {
                out.insert(r.clone(), 0);
                stack.push((e.path(), r));
            } else {
                out.insert(r, md.len());
            }
        }
    }
    out
}

fn indexed(db_path: &Path, volume_id: i64) -> BTreeMap<String, u64> {
    let db = Database::open_read_only(db_path).unwrap();
    let mut stmt = db
        .connection()
        .prepare(
            "WITH RECURSIVE t(id, path) AS (
                 SELECT id, '' FROM filesystem_entries WHERE volume_id = ?1 AND parent_id IS NULL
                 UNION ALL
                 SELECT e.id, CASE WHEN t.path = '' THEN e.name ELSE t.path || '\\' || e.name END
                 FROM filesystem_entries e JOIN t ON e.parent_id = t.id)
             SELECT t.path, CASE WHEN o.is_directory THEN 0 ELSE o.size END FROM t
             JOIN filesystem_entries e ON e.id = t.id JOIN filesystem_objects o ON o.id = e.object_id
             WHERE t.path <> ''",
        )
        .unwrap();
    stmt.query_map([volume_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Waits until the index matches the folder; returns how long that took.
fn converge(f: &Fixture, limit: Duration) -> Duration {
    let started = Instant::now();
    loop {
        let want = walk(&f.root);
        let have = indexed(&f.db_path, f.target.volume_id);
        if want == have {
            return started.elapsed();
        }
        assert!(started.elapsed() < limit, "index did not converge within {limit:?}\nwant {want:#?}\nhave {have:#?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn every_kind_of_change_reaches_the_index_within_a_second() {
    let f = fixture();
    converge(&f, Duration::from_secs(1));
    let monitor = FileMonitor::start_now(&f.db_path, f.target.clone(), String::new(), FileMode::Notifications).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let r = &f.root;

    type Step<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let steps: Vec<Step<'_>> = vec![
        ("create file", Box::new(|| std::fs::write(r.join("c").join("new.txt"), b"hello").unwrap())),
        ("create directory tree", Box::new(|| {
            std::fs::create_dir_all(r.join("c").join("x").join("y")).unwrap();
            std::fs::write(r.join("c").join("x").join("y").join("deep.bin"), [0u8; 100]).unwrap();
        })),
        ("modify", Box::new(|| std::fs::write(r.join("a").join("one.txt"), b"now longer").unwrap())),
        ("rename file", Box::new(|| std::fs::rename(r.join("c").join("new.txt"), r.join("c").join("renamed.txt")).unwrap())),
        ("rename directory", Box::new(|| std::fs::rename(r.join("c").join("x"), r.join("c").join("x2")).unwrap())),
        ("move directory across parents", Box::new(|| std::fs::rename(r.join("a").join("b"), r.join("c").join("b-moved")).unwrap())),
        ("hard link", Box::new(|| std::fs::hard_link(r.join("a").join("one.txt"), r.join("c").join("one-link.txt")).unwrap())),
        ("delete file", Box::new(|| std::fs::remove_file(r.join("c").join("renamed.txt")).unwrap())),
        ("delete tree", Box::new(|| std::fs::remove_dir_all(r.join("c").join("x2")).unwrap())),
    ];
    let mut worst = Duration::ZERO;
    for (name, step) in steps {
        step();
        let took = converge(&f, Duration::from_secs(1));
        eprintln!("{name}: {took:?}");
        worst = worst.max(took);
    }
    let status = monitor.status();
    assert!(status.running, "{status:?}");
    assert_eq!(status.last_error, None);
    assert!(status.batches_applied >= 9);
    eprintln!("worst event-to-index latency {worst:?}, status {status:?}");
    monitor.stop();
}

#[test]
fn a_burst_that_overflows_is_reconciled() {
    let f = fixture();
    let monitor = FileMonitor::start_now(&f.db_path, f.target.clone(), String::new(), FileMode::Notifications).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    // Thousands of long names overflow the 64 KB notification buffer while the monitor is busy.
    let burst = f.root.join("burst");
    std::fs::create_dir(&burst).unwrap();
    for i in 0..4000 {
        std::fs::write(burst.join(format!("{i:05}-{}.dat", "n".repeat(60))), b"x").unwrap();
    }
    converge(&f, Duration::from_secs(20));
    let status = monitor.status();
    assert_eq!(status.last_error, None, "{status:?}");
    eprintln!("{status:?}");
    monitor.stop();
}

#[test]
fn changes_while_stopped_are_recovered_by_a_reconcile_scan() {
    let f = fixture();
    let monitor = FileMonitor::start_now(&f.db_path, f.target.clone(), String::new(), FileMode::Notifications).unwrap();
    monitor.stop();
    std::fs::write(f.root.join("while-stopped.txt"), b"abc").unwrap();
    std::fs::remove_dir_all(f.root.join("a").join("b")).unwrap();
    // The engine runs a scan of the target before restarting notification monitors.
    start_scan(&f.db_path, vec![f.target.clone()], ScanOptions { query_journal: false, ..ScanOptions::default() })
        .unwrap()
        .wait()
        .unwrap();
    converge(&f, Duration::from_secs(1));
}
