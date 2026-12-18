//! The Start menu's search pipe, end to end: a real index, a real pipe, the caller's identity.

use std::time::Duration;

use rusqlite::params;
use wm_database::Database;
use wm_engine::user_search::{self, MAX_RESULTS, search_files_at, serve};
use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_windows_api::event::Event;
use wm_windows_api::volume::DeviceKind;

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    db_path: std::path::PathBuf,
}

/// Indexes a small folder: two reports, a folder named like them, and other files.
fn indexed() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(root.join("Reports 2026")).unwrap();
    std::fs::write(root.join("Reports 2026").join("quarterly report.pdf"), b"x").unwrap();
    std::fs::write(root.join("annual report.txt"), b"x").unwrap();
    std::fs::write(root.join("notes.txt"), b"x").unwrap();
    for i in 0..60 {
        std::fs::write(root.join(format!("many-{i:02}.log")), b"x").unwrap();
    }
    let db_path = dir.path().join("index.sqlite3");
    let volume_id: i64 = Database::open(&db_path)
        .unwrap()
        .connection()
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms) VALUES (?1, 'NTFS', 0, 0) RETURNING id",
            params![format!("fixture:{}", root.display())],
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
    start_scan(&db_path, vec![target], ScanOptions::default()).unwrap().wait().unwrap();
    Fixture { _dir: dir, root, db_path }
}

struct Server {
    name: String,
    stop: Event,
    thread: Option<std::thread::JoinHandle<Result<(), wm_windows_api::OsError>>>,
}

impl Server {
    /// Serves on a unique pipe that admits the current user (the test runs unelevated).
    fn start(tag: &str, db_path: &std::path::Path) -> Self {
        let name = format!(r"\\.\pipe\WindowsManager.Test.{tag}.{}", std::process::id());
        let sid = wm_windows_api::token::current_user_sid().unwrap();
        let sddl = format!("D:P(A;;GRGW;;;{sid})");
        let stop = Event::new().unwrap();
        let (n2, s2, p2) = (name.clone(), stop.clone(), db_path.to_path_buf());
        let thread = std::thread::spawn(move || serve(&n2, &sddl, &s2, &p2));
        std::thread::sleep(Duration::from_millis(100));
        Self { name, stop, thread: Some(thread) }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(t) = self.thread.take() {
            t.join().unwrap().unwrap();
        }
    }
}

#[test]
fn files_and_folders_come_back_and_vanished_ones_do_not() {
    let f = indexed();
    let server = Server::start("us-basic", &f.db_path);

    let (found, more) = search_files_at(&server.name, "report", 2000).unwrap();
    let mut paths: Vec<(bool, String)> = found.iter().map(|x| (x.folder, x.path.clone())).collect();
    paths.sort();
    let root = f.root.to_string_lossy().into_owned();
    assert_eq!(
        paths,
        vec![
            (false, format!(r"{root}\Reports 2026\quarterly report.pdf")),
            (false, format!(r"{root}\annual report.txt")),
            (true, format!(r"{root}\Reports 2026")),
        ]
    );
    assert!(!more);

    // Our query syntax works here too.
    let (found, _) = search_files_at(&server.name, "report ext:pdf", 2000).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].path.ends_with("quarterly report.pdf"));

    // A file the index still lists but that no longer exists is not visible to the caller.
    std::fs::remove_file(f.root.join("annual report.txt")).unwrap();
    let (found, _) = search_files_at(&server.name, "annual", 2000).unwrap();
    assert!(found.is_empty(), "{found:?}");

    // The answer is capped.
    let (found, more) = search_files_at(&server.name, "many-", 2000).unwrap();
    assert_eq!(found.len(), MAX_RESULTS);
    assert!(more);

    // An empty query finds nothing; it is not an error.
    assert_eq!(search_files_at(&server.name, "", 2000).unwrap(), (vec![], false));
}

#[test]
fn registry_and_malformed_requests_are_refused() {
    let f = indexed();
    let server = Server::start("us-refuse", &f.db_path);
    let err = search_files_at(&server.name, "reg:Run", 2000).unwrap_err();
    assert_eq!(err, "only files and folders can be searched from the Start menu");
    let reply = wm_windows_api::pipe::call(&server.name, b"status", 2000).unwrap();
    assert_eq!(user_search::parse_reply(&reply).unwrap_err(), "unknown request");
    let reply = wm_windows_api::pipe::call(&server.name, b"run\tC:\\Windows\\notepad.exe", 2000).unwrap();
    assert!(user_search::parse_reply(&reply).is_err());
    // Still serving afterwards.
    assert_eq!(search_files_at(&server.name, "notes", 2000).unwrap().0.len(), 1);
}

#[test]
fn the_production_descriptor_admits_interactive_users_only_to_query() {
    // The real DACL: an interactive user may read and write, nothing more (no WRITE_DAC etc.).
    assert!(user_search::PIPE_SDDL.starts_with("D:P"));
    assert!(user_search::PIPE_SDDL.contains("(A;;GRGW;;;IU)"));
    assert!(!user_search::PIPE_SDDL.contains(";;;WD)"), "Everyone must not be admitted");
    assert!(!user_search::PIPE_SDDL.contains(";;;AC)"), "app containers must not be admitted");
}
