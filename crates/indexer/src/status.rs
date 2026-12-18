//! Read-only summaries of volumes and scan jobs for display.

use rusqlite::OptionalExtension;
use wm_database::{Database, DatabaseError};

/// One volume as the index knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeStatus {
    pub id: i64,
    /// Drive letter or mount point if any, otherwise the volume GUID path.
    pub display: String,
    pub label: Option<String>,
    pub filesystem: Option<String>,
    pub device_kind: String,
    pub index_status: String,
    pub status_detail: Option<String>,
    pub entries: i64,
    pub last_job: Option<JobStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStatus {
    pub id: i64,
    pub status: String,
    pub directories: i64,
    pub entries: i64,
    pub issues: i64,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
}

/// Every volume in the index, online first, by display name.
pub fn volume_statuses(db: &Database) -> Result<Vec<VolumeStatus>, DatabaseError> {
    let c = db.connection();
    let mut stmt = c.prepare(
        "SELECT v.id,
                coalesce((SELECT mount_path FROM volume_mount_points m WHERE m.volume_id = v.id
                          ORDER BY length(mount_path), mount_path LIMIT 1), v.volume_guid_path),
                v.label, v.filesystem, v.device_kind, v.index_status, v.status_detail,
                (SELECT count(*) FROM filesystem_entries e WHERE e.volume_id = v.id)
         FROM volumes v ORDER BY v.index_status = 'offline', 2",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(VolumeStatus {
            id: r.get(0)?,
            display: r.get(1)?,
            label: r.get(2)?,
            filesystem: r.get(3)?,
            device_kind: r.get(4)?,
            index_status: r.get(5)?,
            status_detail: r.get(6)?,
            entries: r.get(7)?,
            last_job: None,
        })
    })?;
    let mut volumes = rows.collect::<Result<Vec<_>, _>>()?;
    let mut job = c.prepare(
        "SELECT id, status, directories_processed, items_processed, issue_count, started_ms, finished_ms
         FROM scan_jobs WHERE volume_id = ?1 AND kind <> 'reconcile' ORDER BY id DESC LIMIT 1",
    )?;
    for v in &mut volumes {
        v.last_job = job
            .query_row([v.id], |r| {
                Ok(JobStatus {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    directories: r.get(2)?,
                    entries: r.get(3)?,
                    issues: r.get(4)?,
                    started_ms: r.get(5)?,
                    finished_ms: r.get(6)?,
                })
            })
            .optional()?;
    }
    Ok(volumes)
}

impl VolumeStatus {
    /// A one-line description for status views.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{}, {}, {}",
            self.filesystem.as_deref().unwrap_or("unknown file system"),
            self.device_kind,
            self.index_status.replace('_', " ")
        );
        if let Some(detail) = &self.status_detail {
            s.push_str(&format!(" ({detail})"));
        }
        s.push_str(&format!("; {} entries", self.entries));
        if let Some(job) = &self.last_job {
            s.push_str(&format!("; last scan #{} {}", job.id, job.status));
            if let (Some(start), Some(end)) = (job.started_ms, job.finished_ms) {
                s.push_str(&format!(" in {:.1} s", (end - start) as f64 / 1000.0));
            }
            if job.issues > 0 {
                s.push_str(&format!(", {} locations not indexed", job.issues));
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_include_mount_points_and_last_job() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("i.db")).unwrap();
        let c = db.connection();
        c.execute_batch(
            "INSERT INTO volumes (id, volume_guid_path, filesystem, device_kind, index_status, first_seen_ms, last_seen_ms)
                VALUES (1, '\\\\?\\Volume{a}\\', 'NTFS', 'nvme', 'indexed', 0, 0),
                       (2, '\\\\?\\Volume{b}\\', 'FAT32', 'removable', 'offline', 0, 0);
             INSERT INTO volume_mount_points (volume_id, mount_path) VALUES (1, 'D:\\mnt\\'), (1, 'C:\\');
             INSERT INTO scan_jobs (kind, volume_id, status, created_ms, started_ms, finished_ms, items_processed, issue_count)
                VALUES ('filesystem', 1, 'completed', 0, 1000, 3500, 42, 2);",
        )
        .unwrap();
        let v = volume_statuses(&db).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].display, "C:\\");
        assert_eq!(v[1].index_status, "offline");
        let s = v[0].summary();
        assert!(s.starts_with("NTFS, nvme, indexed; 0 entries; last scan #1 completed in 2.5 s"), "{s}");
        assert!(s.contains("2 locations not indexed"));
    }
}
