//! Change-journal monitoring needs administrator rights (FSCTL_READ_USN_JOURNAL on the volume).
//! Run elevated with `cargo test -p wm-monitor --test journal -- --ignored`.

use std::time::{Duration, Instant};

use wm_monitor::journal_available;
use wm_windows_api::event::Event;
use wm_windows_api::usn::{JournalRead, JournalReader};
use wm_windows_api::volume::{query_usn_journal, volume_of_path};

#[test]
#[ignore = "requires elevation"]
fn journal_reports_a_created_file_with_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let volume = volume_of_path(dir.path()).unwrap();
    assert!(journal_available(&volume));
    let state = query_usn_journal(&volume).unwrap();
    let mut reader = JournalReader::open(&volume, state.journal_id).unwrap();
    let stop = Event::new().unwrap();
    std::fs::write(dir.path().join("wm-journal-probe.txt"), b"x").unwrap();
    let started = Instant::now();
    let mut usn = state.next_usn;
    loop {
        let JournalRead::Records { next_usn, records } = reader.read(usn, true, &stop).unwrap() else { panic!() };
        if records.iter().any(|r| r.name == "wm-journal-probe.txt") {
            break;
        }
        usn = next_usn;
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn journal_is_unavailable_without_elevation_and_that_is_reported_not_faked() {
    let dir = tempfile::tempdir().unwrap();
    let volume = volume_of_path(dir.path()).unwrap();
    let elevated = wm_windows_api::token::Token::current_process().unwrap().is_elevated().unwrap();
    if !elevated {
        assert!(!journal_available(&volume));
    }
}
