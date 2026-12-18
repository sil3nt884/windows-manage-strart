//! Recording this machine's real volumes into a temporary index (read-only towards the system).

use wm_database::Database;
use wm_indexer::volumes::{scan_targets, sync_volumes};
use wm_windows_api::volume::enumerate_volumes;

#[test]
fn real_volumes_are_recorded_and_the_system_volume_is_a_scan_target() {
    let tmp = tempfile::tempdir().unwrap();
    let mut db = Database::open(&tmp.path().join("index.sqlite3")).unwrap();
    let infos = enumerate_volumes().unwrap();
    let records = sync_volumes(&mut db, &infos).unwrap();
    assert_eq!(records.len(), infos.len());
    for r in &records {
        eprintln!("{} {:?} {:?} {:?} -> {:?}", r.display_root(), r.info.filesystem, r.info.device_kind, r.info.physical_disks, r.support);
    }
    let system_drive = std::env::var("SystemDrive").unwrap() + "\\";
    let targets = scan_targets(&records);
    assert!(targets.iter().any(|t| t.display_root.eq_ignore_ascii_case(&system_drive)), "{targets:?}");
    let unsupported_have_reasons: i64 = db
        .connection()
        .query_row("SELECT count(*) FROM volumes WHERE index_status = 'unsupported' AND status_detail IS NULL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(unsupported_have_reasons, 0);
}
