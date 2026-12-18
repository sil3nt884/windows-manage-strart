//! Volume inventory: records discovered volumes, decides which are indexable, and groups scan
//! targets so that volumes on the same physical disk are scanned one after another.

use rusqlite::{OptionalExtension, params};
use wm_database::Database;
use wm_windows_api::volume::{DriveType, VolumeInfo};

use crate::IndexerError;
use crate::model::now_ms;
use crate::scanner::ScanTarget;

const SUPPORTED_FILESYSTEMS: &[&str] = &["NTFS", "ReFS", "FAT", "FAT32", "exFAT"];

/// Whether a volume can be indexed, with the reason when it cannot.
pub fn assess(info: &VolumeInfo) -> Result<(), String> {
    match info.drive_type {
        DriveType::Remote => return Err("network volumes are not indexed".into()),
        DriveType::CdRom => return Err("optical media are not indexed".into()),
        DriveType::NoRootDirectory => return Err("the volume has no root directory".into()),
        _ => {}
    }
    let Some(fs) = info.filesystem.as_deref() else {
        return Err(format!("no readable file system ({})", info.problems.join("; ")));
    };
    if !SUPPORTED_FILESYSTEMS.iter().any(|s| s.eq_ignore_ascii_case(fs)) {
        return Err(format!("file system {fs} is not supported"));
    }
    if info.root.is_none() {
        return Err(format!("the root directory could not be opened ({})", info.problems.join("; ")));
    }
    Ok(())
}

/// The status a volume moves to when it is seen again.
pub fn next_status(previous: Option<&str>, supported: bool) -> &'static str {
    if !supported {
        return "unsupported";
    }
    match previous {
        None | Some("unsupported" | "not_indexed") => "not_indexed",
        Some("offline") => "needs_reconcile",
        Some("scanning") => "scanning",
        Some("indexed") => "indexed",
        Some("monitored") => "monitored",
        Some(_) => "needs_reconcile",
    }
}

/// A volume as stored in the index.
#[derive(Debug, Clone)]
pub struct VolumeRecord {
    pub id: i64,
    pub info: VolumeInfo,
    pub support: Result<(), String>,
}

impl VolumeRecord {
    /// The path shown to users for the volume root: the drive letter if there is one, then any
    /// folder mount point, then the volume GUID path.
    pub fn display_root(&self) -> String {
        let mounts = &self.info.mount_paths;
        mounts
            .iter()
            .find(|m| m.len() == 3)
            .or_else(|| mounts.first())
            .cloned()
            .unwrap_or_else(|| self.info.guid_path.clone())
    }

    /// The scan target for this volume, if it is supported.
    pub fn scan_target(&self) -> Option<ScanTarget> {
        self.support.as_ref().ok()?;
        Some(ScanTarget {
            volume_id: self.id,
            root_path: self.info.guid_path.clone(),
            display_root: self.display_root(),
            physical_disk: self.info.physical_disks.first().copied(),
            device_kind: self.info.device_kind,
        })
    }
}

/// Upserts every discovered volume and its mount points, and marks volumes that were not
/// discovered as offline. Index data of offline volumes is kept.
pub fn sync_volumes(db: &mut Database, infos: &[VolumeInfo]) -> Result<Vec<VolumeRecord>, IndexerError> {
    let now = now_ms();
    db.write(|tx| {
        let mut records = Vec::with_capacity(infos.len());
        for info in infos {
            let support = assess(info);
            let previous: Option<String> = tx
                .query_row("SELECT index_status FROM volumes WHERE volume_guid_path = ?1", [&info.guid_path], |r| r.get(0))
                .optional()?;
            let status = next_status(previous.as_deref(), support.is_ok());
            let detail = support.as_ref().err().cloned();
            let id: i64 = tx.query_row(
                "INSERT INTO volumes (volume_guid_path, serial_number, filesystem, label, capabilities, device_kind,
                                      physical_disk, total_bytes, free_bytes, is_present, index_status,
                                      status_detail, first_seen_ms, last_seen_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?12, ?12)
                 ON CONFLICT(volume_guid_path) DO UPDATE SET
                     serial_number = excluded.serial_number, filesystem = excluded.filesystem,
                     label = excluded.label, capabilities = excluded.capabilities,
                     device_kind = excluded.device_kind, physical_disk = excluded.physical_disk,
                     total_bytes = excluded.total_bytes, free_bytes = excluded.free_bytes, is_present = 1,
                     index_status = excluded.index_status, status_detail = excluded.status_detail,
                     last_seen_ms = excluded.last_seen_ms
                 RETURNING id",
                params![
                    info.guid_path,
                    info.root.map(|r| r.volume_serial as i64),
                    info.filesystem,
                    info.label,
                    i64::from(info.filesystem_flags),
                    info.device_kind.as_str(),
                    info.physical_disks.first().map(|d| i64::from(*d)),
                    info.total_bytes.map(|b| b as i64),
                    info.free_bytes.map(|b| b as i64),
                    status,
                    detail,
                    now,
                ],
                |r| r.get(0),
            )?;
            tx.execute("DELETE FROM volume_mount_points WHERE volume_id = ?1", [id])?;
            for mount in &info.mount_paths {
                tx.execute("INSERT INTO volume_mount_points (volume_id, mount_path) VALUES (?1, ?2)", params![id, mount])?;
            }
            records.push(VolumeRecord { id, info: info.clone(), support });
        }
        // Volumes not seen now are offline.
        let seen: Vec<&str> = infos.iter().map(|i| i.guid_path.as_str()).collect();
        let mut stmt = tx.prepare("SELECT id, volume_guid_path FROM volumes WHERE is_present = 1")?;
        let present: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        for (id, guid) in present {
            if !seen.contains(&guid.as_str()) {
                tx.execute(
                    "UPDATE volumes SET is_present = 0, index_status = 'offline', status_detail = 'volume not present' WHERE id = ?1",
                    [id],
                )?;
            }
        }
        Ok(records)
    })
    .map_err(IndexerError::from)
}

/// Groups targets so that targets sharing a physical disk are scanned sequentially, while
/// different disks are scanned concurrently. Targets with an unknown disk form their own group.
pub fn plan_groups(targets: Vec<ScanTarget>) -> Vec<Vec<ScanTarget>> {
    let mut groups: Vec<(Option<u32>, Vec<ScanTarget>)> = Vec::new();
    for target in targets {
        match target.physical_disk {
            Some(disk) => match groups.iter_mut().find(|(d, _)| *d == Some(disk)) {
                Some((_, group)) => group.push(target),
                None => groups.push((Some(disk), vec![target])),
            },
            None => groups.push((None, vec![target])),
        }
    }
    groups.into_iter().map(|(_, g)| g).collect()
}

/// Volume records ready to scan, in a stable order.
pub fn scan_targets(records: &[VolumeRecord]) -> Vec<ScanTarget> {
    records.iter().filter_map(VolumeRecord::scan_target).collect()
}

/// The scan target for folder isolation: the folder (given as its final path) on its volume.
/// The folder becomes the root entry of that volume's index; indexing a different folder later
/// replaces it, and the scan removes everything that was below the old root.
pub fn folder_target(records: &[VolumeRecord], folder: &std::path::Path) -> Result<ScanTarget, String> {
    let guid = wm_windows_api::volume::volume_of_path(folder).map_err(|e| e.to_string())?;
    let record = records
        .iter()
        .find(|r| r.info.guid_path.eq_ignore_ascii_case(&guid))
        .ok_or_else(|| format!("the volume holding {} is not in the inventory", folder.display()))?;
    record.support.clone().map_err(|reason| format!("{} is on an unsupported volume: {reason}", folder.display()))?;
    let base = record.scan_target().ok_or_else(|| "the volume cannot be scanned".to_owned())?;
    let display = wm_windows_api::fs::strip_verbatim(folder).to_string_lossy().into_owned();
    Ok(ScanTarget {
        root_path: wm_windows_api::fs::verbatim(std::path::Path::new(&display)).to_string_lossy().into_owned(),
        display_root: display,
        ..base
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wm_windows_api::fs::FileIdentity;
    use wm_windows_api::volume::DeviceKind;

    fn info(guid: &str, fs: Option<&str>, drive: DriveType, disks: &[u32]) -> VolumeInfo {
        VolumeInfo {
            guid_path: guid.into(),
            mount_paths: vec![],
            drive_type: drive,
            filesystem: fs.map(Into::into),
            label: None,
            filesystem_flags: 0,
            root: fs.map(|_| FileIdentity { volume_serial: 1, file_id: [5; 16] }),
            total_bytes: Some(100),
            free_bytes: Some(50),
            physical_disks: disks.to_vec(),
            device_kind: DeviceKind::Ssd,
            problems: vec!["detail".into()],
        }
    }

    fn target(volume_id: i64, disk: Option<u32>) -> ScanTarget {
        ScanTarget {
            volume_id,
            root_path: format!("r{volume_id}"),
            display_root: String::new(),
            physical_disk: disk,
            device_kind: DeviceKind::Ssd,
        }
    }

    #[test]
    fn support_assessment() {
        assert!(assess(&info("a", Some("NTFS"), DriveType::Fixed, &[0])).is_ok());
        assert!(assess(&info("a", Some("exFAT"), DriveType::Removable, &[1])).is_ok());
        assert!(assess(&info("a", Some("CDFS"), DriveType::CdRom, &[])).unwrap_err().contains("optical"));
        assert!(assess(&info("a", Some("UDF"), DriveType::Fixed, &[])).unwrap_err().contains("UDF"));
        assert!(assess(&info("a", None, DriveType::Fixed, &[])).unwrap_err().contains("detail"));
        assert!(assess(&info("a", Some("NTFS"), DriveType::Remote, &[])).is_err());
    }

    #[test]
    fn status_transitions() {
        assert_eq!(next_status(None, true), "not_indexed");
        assert_eq!(next_status(Some("offline"), true), "needs_reconcile");
        assert_eq!(next_status(Some("indexed"), true), "indexed");
        assert_eq!(next_status(Some("indexed"), false), "unsupported");
        assert_eq!(next_status(Some("unsupported"), true), "not_indexed");
    }

    #[test]
    fn groups_by_physical_disk() {
        let groups = plan_groups(vec![target(1, Some(0)), target(2, Some(1)), target(3, Some(0)), target(4, None), target(5, None)]);
        let ids: Vec<Vec<i64>> = groups.iter().map(|g| g.iter().map(|t| t.volume_id).collect()).collect();
        assert_eq!(ids, vec![vec![1, 3], vec![2], vec![4], vec![5]]);
    }

    #[test]
    fn sync_records_volumes_mounts_and_offline_state() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = Database::open(&tmp.path().join("i.sqlite3")).unwrap();
        let mut c = info(r"\\?\Volume{c}\", Some("NTFS"), DriveType::Fixed, &[0]);
        c.mount_paths = vec![r"C:\".into(), r"D:\Mnt\".into()];
        let cd = info(r"\\?\Volume{cd}\", Some("CDFS"), DriveType::CdRom, &[]);
        let records = sync_volumes(&mut db, &[c.clone(), cd]).unwrap();
        assert_eq!(records[0].display_root(), r"C:\");
        assert!(records[0].scan_target().is_some());
        assert!(records[1].scan_target().is_none());
        let (status, detail): (String, Option<String>) = db
            .connection()
            .query_row("SELECT index_status, status_detail FROM volumes WHERE id = ?1", [records[1].id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(status, "unsupported");
        assert!(detail.unwrap().contains("optical"));
        let mounts: i64 =
            db.connection().query_row("SELECT count(*) FROM volume_mount_points", [], |r| r.get(0)).unwrap();
        assert_eq!(mounts, 2);

        // Next discovery without the CD: it goes offline, C keeps its id.
        let again = sync_volumes(&mut db, &[c]).unwrap();
        assert_eq!(again[0].id, records[0].id);
        let offline: String = db
            .connection()
            .query_row("SELECT index_status FROM volumes WHERE id = ?1", [records[1].id], |r| r.get(0))
            .unwrap();
        assert_eq!(offline, "offline");
    }
}
