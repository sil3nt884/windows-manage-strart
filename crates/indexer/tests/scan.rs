//! Phase 2 acceptance tests: the scanner against fixture trees on the local NTFS volume.

mod support;

use std::time::{Duration, Instant};

use support::{Fixture, count, indexed_tree, reference_walk};
use wm_indexer::scanner::{ScanOptions, start_scan};
use wm_indexer::writer::JobEnd;
use wm_windows_api::token::current_elevation_status;

fn options() -> ScanOptions {
    ScanOptions { query_journal: false, ..ScanOptions::default() }
}

fn elevated() -> bool {
    current_elevation_status().unwrap().elevated
}

#[test]
fn full_scan_matches_the_reference_walk() {
    let f = Fixture::standard();
    let summary = start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let job = &summary.jobs[0];
    assert_eq!(job.end, JobEnd::Completed, "{job:?}");
    assert!(!job.resumed);

    let (reference, unreadable) = reference_walk(&f.root);
    let mut indexed = indexed_tree(&f.db_path, f.volume_id);
    if elevated() {
        // With SeBackupPrivilege the scanner also reads the protected directory.
        indexed.retain(|path, _| !path.starts_with("denied\\"));
    }
    assert_eq!(indexed, reference);
    assert_eq!(unreadable, vec!["denied".to_string()]);
    assert_eq!(job.entries as usize, reference.len());
    eprintln!("case-sensitive directory exercised: {}", f.case_sensitive);
}

#[test]
fn junctions_are_indexed_but_never_followed() {
    let f = Fixture::standard();
    start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let indexed = indexed_tree(&f.db_path, f.volume_id);
    assert!(indexed.contains_key("dir3\\loop"));
    assert!(indexed.contains_key("to-outside"));
    assert!(!indexed.keys().any(|k| k.starts_with("dir3\\loop\\") || k.starts_with("to-outside\\")));
    assert!(!indexed.keys().any(|k| k.contains("must-not-be-indexed")));
    let surrogates = count(
        &f.db_path,
        "SELECT count(*) FROM filesystem_objects WHERE reparse_tag IS NOT NULL AND (reparse_tag & 536870912) <> 0",
    );
    assert_eq!(surrogates, 2);
}

#[test]
fn hard_links_are_one_object_with_two_names() {
    let f = Fixture::standard();
    start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let names = count(
        &f.db_path,
        "SELECT count(*) FROM filesystem_entries WHERE object_id =
           (SELECT object_id FROM filesystem_entries WHERE name = 'original.bin')",
    );
    assert_eq!(names, 2);
    let orphans = count(
        &f.db_path,
        "SELECT count(*) FROM filesystem_objects o WHERE NOT EXISTS
           (SELECT 1 FROM filesystem_entries e WHERE e.object_id = o.id)",
    );
    assert_eq!(orphans, 0);
}

#[test]
fn inaccessible_locations_are_recorded_not_fatal() {
    let f = Fixture::standard();
    let summary = start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let denied = count(&f.db_path, "SELECT count(*) FROM scan_issues WHERE kind = 'access_denied' AND location LIKE '%\\denied'");
    if elevated() {
        assert_eq!(denied, 0, "SeBackupPrivilege should have opened the directory");
    } else {
        assert_eq!(denied, 1);
        assert!(summary.jobs[0].issues >= 1);
    }
    assert_eq!(summary.jobs[0].end, JobEnd::Completed);
}

#[test]
fn names_paths_and_flags_are_derived_correctly() {
    let f = Fixture::standard();
    start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let db = wm_database::Database::open_read_only(&f.db_path).unwrap();
    let c = db.connection();
    let (folded, ext, exe): (String, Option<String>, bool) = c
        .query_row(
            "SELECT e.name_folded, e.extension, o.is_executable FROM filesystem_entries e
             JOIN filesystem_objects o ON o.id = e.object_id WHERE e.name = 'file1.EXE' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((folded.as_str(), ext.as_deref(), exe), ("file1.exe", Some("exe"), true));
    let gitignore: Option<String> =
        c.query_row("SELECT extension FROM filesystem_entries WHERE name = '.gitignore'", [], |r| r.get(0)).unwrap();
    assert_eq!(gitignore.as_deref(), Some("gitignore"));
    let expected = support_fold(&f.root.join("dir0").join("Sub 1"));
    let found: i64 = c.query_row("SELECT count(*) FROM directory_paths WHERE path_folded = ?1", [expected], |r| r.get(0)).unwrap();
    assert_eq!(found, 1, "folded directory path");
    let hidden: i64 = c
        .query_row(
            "SELECT o.attributes FROM filesystem_entries e JOIN filesystem_objects o ON o.id = e.object_id
             WHERE e.name = 'hidden.sys'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hidden & 0x6, 0x6, "hidden and system attributes kept");
}

fn support_fold(p: &std::path::Path) -> String {
    p.to_string_lossy().to_lowercase()
}

#[test]
fn rescans_apply_changes_without_orphans_or_duplicates() {
    let f = Fixture::standard();
    start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let root_entry = count(&f.db_path, "SELECT id FROM filesystem_entries WHERE parent_id IS NULL");

    std::fs::remove_file(f.root.join("dir0").join("Sub 0").join("file0.txt")).unwrap();
    std::fs::write(f.root.join("dir0").join("new.txt"), b"new").unwrap();
    std::fs::rename(f.root.join("dir4"), f.root.join("dir4-renamed")).unwrap();
    std::fs::remove_file(f.root.join("dir2").join("linked.bin")).unwrap();
    std::fs::write(f.root.join("dir1").join("original.bin"), b"short").unwrap();

    let summary = start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    assert_eq!(summary.jobs[0].end, JobEnd::Completed);
    let (reference, _) = reference_walk(&f.root);
    let mut indexed = indexed_tree(&f.db_path, f.volume_id);
    if elevated() {
        indexed.retain(|path, _| !path.starts_with("denied\\"));
    }
    assert_eq!(indexed, reference);
    assert_eq!(count(&f.db_path, "SELECT id FROM filesystem_entries WHERE parent_id IS NULL"), root_entry);
    let orphans = count(
        &f.db_path,
        "SELECT count(*) FROM filesystem_objects o WHERE NOT EXISTS
           (SELECT 1 FROM filesystem_entries e WHERE e.object_id = o.id)",
    );
    assert_eq!(orphans, 0);
    let stale_paths = count(
        &f.db_path,
        "SELECT count(*) FROM directory_paths WHERE path_folded LIKE '%\\dir4' OR path_folded LIKE '%\\dir4\\%'",
    );
    assert_eq!(stale_paths, 0);
}

#[test]
fn a_directory_replaced_by_a_file_or_junction_loses_its_old_descendants() {
    let f = Fixture::standard();
    start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    assert!(indexed_tree(&f.db_path, f.volume_id).contains_key("dir0\\Sub 2\\file3.log"));

    std::fs::remove_dir_all(f.root.join("dir0").join("Sub 2")).unwrap();
    std::fs::write(f.root.join("dir0").join("Sub 2"), b"now a file").unwrap();
    std::fs::remove_dir_all(f.root.join("dir1").join("Sub 0")).unwrap();
    support::create_junction(&f.root.join("dir1").join("Sub 0"), &f.root.join("dir2")).unwrap();

    start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let (reference, _) = reference_walk(&f.root);
    let mut indexed = indexed_tree(&f.db_path, f.volume_id);
    if elevated() {
        indexed.retain(|path, _| !path.starts_with("denied\\"));
    }
    assert_eq!(indexed, reference);
    let stale_paths = count(
        &f.db_path,
        "SELECT count(*) FROM directory_paths d JOIN filesystem_entries e ON e.id = d.entry_id
         JOIN filesystem_objects o ON o.id = e.object_id WHERE o.is_directory = 0",
    );
    assert_eq!(stale_paths, 0);
}

#[test]
fn pause_stops_progress_and_resume_completes() {
    let f = Fixture::wide(400, 2);
    let opts = ScanOptions { workers: Some(2), pace: Duration::from_millis(5), ..options() };
    let scan = start_scan(&f.db_path, vec![f.target()], opts).unwrap();
    wait_for(|| scan.progress().directories >= 20, Duration::from_secs(10));
    let paused_at = Instant::now();
    scan.pause();
    std::thread::sleep(Duration::from_millis(500));
    let a = scan.progress().directories;
    std::thread::sleep(Duration::from_millis(400));
    let b = scan.progress().directories;
    assert_eq!(a, b, "progress continued while paused");
    assert!(paused_at.elapsed() < Duration::from_secs(2));
    assert!(scan.progress().paused);
    scan.resume();
    let summary = scan.wait().unwrap();
    assert_eq!(summary.jobs[0].end, JobEnd::Completed);
    assert_eq!(summary.jobs[0].directories, 401, "every directory processed exactly once (plus root)");
}

#[test]
fn cancel_stops_within_half_a_second() {
    let f = Fixture::wide(400, 2);
    let opts = ScanOptions { workers: Some(2), pace: Duration::from_millis(5), ..options() };
    let scan = start_scan(&f.db_path, vec![f.target()], opts).unwrap();
    wait_for(|| scan.progress().directories >= 10, Duration::from_secs(10));
    let started = Instant::now();
    scan.cancel();
    let summary = scan.wait().unwrap();
    let took = started.elapsed();
    assert!(took < Duration::from_millis(500), "cancel took {took:?}");
    assert_eq!(summary.jobs[0].end, JobEnd::Cancelled);
    assert_eq!(count(&f.db_path, "SELECT count(*) FROM scan_pending_directories"), 0);
    let status: i64 = count(&f.db_path, "SELECT count(*) FROM volumes WHERE index_status = 'needs_reconcile'");
    assert_eq!(status, 1);
}

#[test]
fn an_interrupted_scan_resumes_without_duplicate_work() {
    let f = Fixture::wide(400, 2);
    let opts = ScanOptions { workers: Some(3), pace: Duration::from_millis(5), ..options() };
    let scan = start_scan(&f.db_path, vec![f.target()], opts.clone()).unwrap();
    wait_for(|| scan.progress().directories >= 50, Duration::from_secs(10));
    scan.interrupt();
    let first = scan.wait().unwrap();
    assert_eq!(first.jobs[0].end, JobEnd::Interrupted);
    let pending = count(&f.db_path, "SELECT count(*) FROM scan_pending_directories");
    assert!(pending > 0, "work must remain queued");

    let second = start_scan(&f.db_path, vec![f.target()], ScanOptions { pace: Duration::ZERO, ..opts }).unwrap().wait().unwrap();
    let job = &second.jobs[0];
    assert!(job.resumed);
    assert_eq!(job.job_id, first.jobs[0].job_id, "same job continues");
    assert_eq!(job.end, JobEnd::Completed);
    assert_eq!(job.directories, 401, "each directory enumerated exactly once across both runs");
    let (reference, _) = reference_walk(&f.root);
    assert_eq!(indexed_tree(&f.db_path, f.volume_id), reference);
}

#[test]
fn a_crashed_scan_is_marked_interrupted_and_resumed() {
    let f = Fixture::wide(200, 1);
    let opts = ScanOptions { workers: Some(2), pace: Duration::from_millis(5), ..options() };
    let scan = start_scan(&f.db_path, vec![f.target()], opts.clone()).unwrap();
    wait_for(|| scan.progress().directories >= 20, Duration::from_secs(10));
    scan.interrupt();
    scan.wait().unwrap();
    // Simulate a process that died mid-scan: the row still says running.
    {
        let db = wm_database::Database::open(&f.db_path).unwrap();
        db.connection().execute("UPDATE scan_jobs SET status = 'running'", []).unwrap();
    }
    let summary = start_scan(&f.db_path, vec![f.target()], ScanOptions { pace: Duration::ZERO, ..opts }).unwrap().wait().unwrap();
    assert!(summary.jobs[0].resumed);
    assert_eq!(summary.jobs[0].end, JobEnd::Completed);
    assert_eq!(summary.jobs[0].directories, 201);
}

#[test]
fn memory_held_for_queued_directories_is_bounded() {
    let f = Fixture::wide(900, 0);
    let opts = ScanOptions {
        workers: Some(2),
        queue_per_job: 4,
        results_capacity: 2,
        batch_entries: 8,
        ..options()
    };
    let summary = start_scan(&f.db_path, vec![f.target()], opts).unwrap().wait().unwrap();
    let job = &summary.jobs[0];
    assert_eq!(job.end, JobEnd::Completed);
    assert_eq!(job.directories, 901);
    // Channel (4) + workers (2) + results channel (2) + unflushed buffer (<= 8 directories).
    assert!(job.max_in_flight <= 16, "max in flight {}", job.max_in_flight);
}

#[test]
fn two_targets_are_both_indexed() {
    let a = Fixture::wide(20, 3);
    let b = Fixture::empty();
    std::fs::write(b.root.join("x.txt"), b"x").unwrap();
    // Put both fixtures into a's index as two volumes.
    let second_volume: i64 = {
        let db = wm_database::Database::open(&a.db_path).unwrap();
        db.connection()
            .query_row(
                "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms)
                 VALUES ('fixture:b', 'NTFS', 0, 0) RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let mut tb = b.target();
    tb.volume_id = second_volume;
    tb.physical_disk = Some(1);
    let summary = start_scan(&a.db_path, vec![a.target(), tb], options()).unwrap().wait().unwrap();
    assert_eq!(summary.jobs.len(), 2);
    assert!(summary.jobs.iter().all(|j| j.end == JobEnd::Completed));
    assert_eq!(indexed_tree(&a.db_path, second_volume).len(), 1);
    assert_eq!(indexed_tree(&a.db_path, a.volume_id), reference_walk(&a.root).0);
}

#[test]
fn a_missing_root_is_reported_and_other_targets_continue() {
    let a = Fixture::wide(5, 1);
    let mut missing = a.target();
    missing.root_path.push_str("\\does-not-exist");
    missing.physical_disk = Some(9);
    let summary = start_scan(&a.db_path, vec![missing, a.target()], options()).unwrap().wait().unwrap();
    let failed = summary.jobs.iter().find(|j| j.end == JobEnd::Failed).expect("failed job");
    assert!(failed.error.is_some());
    assert!(summary.jobs.iter().any(|j| j.end == JobEnd::Completed));
}

fn wait_for(condition: impl Fn() -> bool, limit: Duration) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < limit, "condition not reached in {limit:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Phase 2 acceptance size: about 100 000 entries. Slow to build (fixture creation dominates),
/// so it runs with `cargo test -p wm-indexer --release -- --ignored`.
#[test]
#[ignore = "large fixture; run explicitly"]
fn hundred_thousand_entries_match_the_reference_walk() {
    let build = Instant::now();
    let f = Fixture::wide(5_000, 20);
    let built = build.elapsed();
    let scan_started = Instant::now();
    let summary = start_scan(&f.db_path, vec![f.target()], options()).unwrap().wait().unwrap();
    let scanned = scan_started.elapsed();
    let job = &summary.jobs[0];
    assert_eq!(job.end, JobEnd::Completed);
    let (reference, _) = reference_walk(&f.root);
    assert!(reference.len() >= 100_000, "{}", reference.len());
    assert_eq!(indexed_tree(&f.db_path, f.volume_id), reference);
    eprintln!(
        "fixture: {} entries built in {built:?}; scan: {} directories, {} entries in {scanned:?} ({:.0} entries/s), max in flight {}",
        reference.len(),
        job.directories,
        job.entries,
        job.entries as f64 / scanned.as_secs_f64(),
        job.max_in_flight
    );
}
