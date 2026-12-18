//! Volume discovery against the real machine (read-only).

use wm_windows_api::token::current_elevation_status;
use wm_windows_api::volume::{DriveType, enumerate_volumes, query_usn_journal};

#[test]
fn the_system_volume_is_discovered_with_complete_information() {
    let volumes = enumerate_volumes().unwrap();
    let system_drive = std::env::var("SystemDrive").unwrap().to_ascii_uppercase() + "\\";
    let system = volumes
        .iter()
        .find(|v| v.mount_paths.iter().any(|m| m.eq_ignore_ascii_case(&system_drive)))
        .unwrap_or_else(|| panic!("{system_drive} not found in {volumes:#?}"));
    eprintln!("{system:#?}");
    assert!(system.guid_path.starts_with(r"\\?\Volume{") && system.guid_path.ends_with('\\'));
    assert_eq!(system.drive_type, DriveType::Fixed);
    assert_eq!(system.filesystem.as_deref(), Some("NTFS"));
    assert!(system.total_bytes.unwrap() > system.free_bytes.unwrap());
    assert!(system.root.is_some());
    assert!(!system.physical_disks.is_empty(), "{:?}", system.problems);
}

#[test]
fn every_volume_has_a_unique_guid_path() {
    let volumes = enumerate_volumes().unwrap();
    let mut paths: Vec<_> = volumes.iter().map(|v| v.guid_path.clone()).collect();
    paths.sort();
    paths.dedup();
    assert_eq!(paths.len(), volumes.len());
}

#[test]
fn usn_journal_query_needs_elevation() {
    let volumes = enumerate_volumes().unwrap();
    let system_drive = std::env::var("SystemDrive").unwrap() + "\\";
    let system = volumes.iter().find(|v| v.mount_paths.iter().any(|m| m.eq_ignore_ascii_case(&system_drive))).unwrap();
    let result = query_usn_journal(&system.guid_path);
    if current_elevation_status().unwrap().elevated {
        let state = result.unwrap();
        assert!(state.next_usn >= state.first_usn);
    } else {
        assert!(result.is_err(), "unelevated query unexpectedly succeeded");
    }
}
