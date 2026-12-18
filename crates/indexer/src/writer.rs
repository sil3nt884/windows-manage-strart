//! The index writer: the only code that writes scan results. It owns the read-write connection
//! and applies whole directories atomically, together with their removal from the durable work
//! queue (`scan_pending_directories`), so an interrupted scan resumes without losing or
//! duplicating work.

use std::collections::HashSet;
use std::path::Path;

use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};
use wm_database::{Database, DatabaseError};
use wm_windows_api::dirent::{RawDirEntry, is_name_surrogate};
use wm_windows_api::fs::{FileIdentity, compact_file_id};
use wm_windows_api::volume::UsnJournalState;

use crate::IndexerError;
use crate::model::{display_path, extension_of, fold, is_executable_extension, join_display, now_ms};
use crate::scanner::ScanTarget;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;

/// Journal id and next USN recorded when a completed full scan started.
pub type ScanStart = (Option<u64>, Option<i64>);

/// Kinds stored in `scan_issues.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]

pub enum IssueKind {
    AccessDenied,
    Unsupported,
    SharingViolation,
    PathTooLong,
    Other,
}

impl IssueKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AccessDenied => "access_denied",
            Self::Unsupported => "unsupported",
            Self::SharingViolation => "sharing_violation",
            Self::PathTooLong => "path_too_long",
            Self::Other => "other",
        }
    }

    /// Classifies a Win32 error code.
    pub fn from_win32(code: Option<u32>) -> Self {
        match code {
            Some(5) => Self::AccessDenied,
            Some(32 | 33) => Self::SharingViolation,
            Some(206) => Self::PathTooLong,
            Some(50 | 1 | 87) => Self::Unsupported,
            _ => Self::Other,
        }
    }
}

/// A location that could not be indexed completely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub location: String,
    pub kind: IssueKind,
    pub error_code: Option<u32>,
}

/// A directory to enumerate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkItem {
    pub job_id: i64,
    pub entry_id: i64,
    /// Verbatim path used to open the directory.
    pub path: String,
    pub depth: i64,
}

/// What a worker found in one directory.
#[derive(Debug)]
pub enum DirectoryOutcome {
    Listed(Vec<RawDirEntry>),
    /// The directory no longer exists (removed during the scan).
    Vanished,
    Failed(Issue),
}

#[derive(Debug)]
pub struct DirectoryResult {
    pub item: WorkItem,
    pub outcome: DirectoryOutcome,
}

/// Per-job facts the writer needs to process results.
#[derive(Debug, Clone)]
pub struct JobContext {
    pub job_id: i64,
    pub volume_id: i64,
    pub root_path: String,
    pub display_root: String,
    /// Stamped on every entry this job (or this refresh) sees; children of a listed directory
    /// with another generation no longer exist. Scans use their job id; refreshes use fresh
    /// negative numbers, so two refreshes of one directory never share a generation.
    pub generation: i64,
    /// Refreshes queue only directories that are new (or replaced), not every subdirectory.
    pub new_directories_only: bool,
}

/// Outcome of [`IndexWriter::begin_job`].
#[derive(Debug, Clone)]
pub struct JobStart {
    pub context: JobContext,
    pub resumed: bool,
}

/// Totals added by one applied batch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BatchTotals {
    pub directories: u64,
    pub entries: u64,
    pub bytes: u64,
    pub issues: u64,
}

/// Final state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEnd {
    Completed,
    Cancelled,
    Interrupted,
    Failed,
}

impl JobEnd {
    fn status(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
        }
    }
}

/// WAL size (in 4 KiB pages) that triggers a checkpoint on the writer connection.
const SCAN_WAL_CHECKPOINT_PAGES: i64 = 16_384;

/// Writes scan results. Directory results accumulate in one open write transaction that the
/// caller commits by size or age ([`IndexWriter::commit`]): directories discovered in it can be
/// handed to workers at once, without waiting for a commit, because their results are applied
/// later on this same connection. Every directory is still atomic with its removal from the
/// pending queue, so a scan stopped before a commit resumes from the last commit.
pub struct IndexWriter {
    db: Database,
    transaction: Option<OpenTransaction>,
}

#[derive(Debug, Clone, Copy)]
struct OpenTransaction {
    started: Instant,
    entries: u64,
}

impl std::fmt::Debug for IndexWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexWriter").finish_non_exhaustive()
    }
}

impl IndexWriter {
    /// Opens the index read-write. Jobs left `running` or `paused` by a previous process that
    /// stopped without finishing are marked `interrupted`, so they resume.
    pub fn open(path: &Path) -> Result<Self, IndexerError> {
        let mut db = Database::open(path)?;
        // Scans rewrite the same index pages in many small commits. Checkpointing every 64 MB of
        // WAL instead of SQLite's default 4 MB copies each page to the database far less often.
        db.connection().pragma_update(None, "wal_autocheckpoint", SCAN_WAL_CHECKPOINT_PAGES)?;
        db.write(|tx| {
            tx.execute("UPDATE scan_jobs SET status = 'interrupted' WHERE status IN ('running', 'paused')", [])?;
            Ok(())
        })?;
        Ok(Self { db, transaction: None })
    }

    /// Age and size (entries) of the uncommitted batch, if any.
    pub fn uncommitted(&self) -> Option<(Duration, u64)> {
        self.transaction.map(|t| (t.started.elapsed(), t.entries))
    }

    /// Commits the open batch, if any, then lets a writer that waits for the lock go first.
    pub fn commit(&mut self) -> Result<(), IndexerError> {
        if self.transaction.take().is_some() {
            if let Err(e) = self.db.connection().execute_batch("COMMIT") {
                let _ = self.db.connection().execute_batch("ROLLBACK");
                return Err(e.into());
            }
            wm_database::give_way();
        }
        Ok(())
    }

    /// Discards the open batch, if any.
    pub fn rollback(&mut self) -> Result<(), IndexerError> {
        if self.transaction.take().is_some() {
            self.db.connection().execute_batch("ROLLBACK")?;
        }
        Ok(())
    }

    pub fn database(&self) -> &Database {
        &self.db
    }

    /// Starts a new job for `target`, or resumes the unfinished one.
    pub fn begin_job(
        &mut self,
        target: &ScanTarget,
        root: FileIdentity,
        journal: Option<UsnJournalState>,
    ) -> Result<JobStart, IndexerError> {
        self.commit()?;
        let now = now_ms();
        let start = self.db.write(|tx| {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM scan_jobs WHERE volume_id = ?1 AND ifnull(root_path, '') = ?2
                       AND status IN ('pending', 'running', 'paused', 'interrupted')",
                    params![target.volume_id, target.root_path],
                    |r| r.get(0),
                )
                .optional()?;
            let resumed = existing.is_some();
            let job_id = match existing {
                Some(id) => {
                    tx.execute("UPDATE scan_jobs SET status = 'running' WHERE id = ?1", [id])?;
                    id
                }
                None => tx.query_row(
                    "INSERT INTO scan_jobs (kind, volume_id, status, root_path, display_root, start_journal_id,
                                            start_usn, created_ms, started_ms)
                     VALUES ('filesystem', ?1, 'running', ?2, ?3, ?4, ?5, ?6, ?6) RETURNING id",
                    params![
                        target.volume_id,
                        target.root_path,
                        target.display_root,
                        journal.map(|j| j.journal_id as i64),
                        journal.map(|j| j.next_usn),
                        now,
                    ],
                    |r| r.get(0),
                )?,
            };
            let context = JobContext {
                job_id,
                volume_id: target.volume_id,
                root_path: target.root_path.clone(),
                display_root: target.display_root.clone(),
                generation: job_id,
                new_directories_only: false,
            };
            if !resumed {
                let root_entry = upsert_root(tx, &context, root)?;
                tx.execute(
                    "INSERT OR REPLACE INTO scan_pending_directories (scan_job_id, entry_id, path, depth)
                     VALUES (?1, ?2, ?3, 0)",
                    params![job_id, root_entry, target.root_path],
                )?;
            }
            tx.execute(
                "UPDATE volumes SET index_status = 'scanning', status_detail = NULL WHERE id = ?1",
                [target.volume_id],
            )?;
            Ok(JobStart { context, resumed })
        })?;
        Ok(start)
    }

    /// Up to `limit` pending directories of a job that are not already in flight, deepest first
    /// (most recently discovered), which keeps the pending set small.
    pub fn next_work(&self, job_id: i64, in_flight: &HashSet<i64>, limit: usize) -> Result<Vec<WorkItem>, IndexerError> {
        let mut stmt = self.db.connection().prepare_cached(
            "SELECT entry_id, path, depth FROM scan_pending_directories WHERE scan_job_id = ?1
             ORDER BY entry_id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![job_id, (limit + in_flight.len()) as i64], |r| {
            Ok(WorkItem { job_id, entry_id: r.get(0)?, path: r.get(1)?, depth: r.get(2)? })
        })?;
        let mut out = Vec::with_capacity(limit);
        for row in rows {
            let item = row?;
            if !in_flight.contains(&item.entry_id) {
                out.push(item);
                if out.len() == limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Number of directories still queued for a job.
    pub fn pending_count(&self, job_id: i64) -> Result<i64, IndexerError> {
        Ok(self.db.connection().query_row(
            "SELECT count(*) FROM scan_pending_directories WHERE scan_job_id = ?1",
            [job_id],
            |r| r.get(0),
        )?)
    }

    /// Applies directory results inside the open batch (starting one if needed). On error the
    /// whole uncommitted batch is rolled back.
    pub fn apply(&mut self, jobs: &[JobContext], results: &[DirectoryResult]) -> Result<BatchTotals, IndexerError> {
        if self.transaction.is_none() {
            self.db.connection().execute_batch("BEGIN IMMEDIATE")?;
            self.transaction = Some(OpenTransaction { started: Instant::now(), entries: 0 });
        }
        let applied = Self::apply_results(self.db.connection(), jobs, results);
        match applied {
            Ok(totals) => {
                if let Some(t) = &mut self.transaction {
                    t.entries += totals.entries.max(totals.directories);
                }
                Ok(totals)
            }
            Err(e) => {
                let _ = self.rollback();
                Err(e.into())
            }
        }
    }

    fn apply_results(tx: &Connection, jobs: &[JobContext], results: &[DirectoryResult]) -> Result<BatchTotals, DatabaseError> {
        {
            let mut totals = BatchTotals::default();
            for result in results {
                let Some(job) = jobs.iter().find(|j| j.job_id == result.item.job_id) else { continue };
                let mut issues = Vec::new();
                let mut dir_totals = BatchTotals::default();
                match &result.outcome {
                    DirectoryOutcome::Listed(children) => {
                        apply_listing(tx, job, &result.item, children, &mut issues, &mut dir_totals)?;
                    }
                    DirectoryOutcome::Vanished => {
                        // Removed between discovery and enumeration: its index rows go too,
                        // unless it is the root, which is kept and reported.
                        if result.item.depth == 0 {
                            issues.push(Issue {
                                location: job.display_root.clone(),
                                kind: IssueKind::Other,
                                error_code: Some(3),
                            });
                        } else {
                            tx.prepare_cached("DELETE FROM filesystem_entries WHERE id = ?1")?
                                .execute([result.item.entry_id])?;
                        }
                    }
                    DirectoryOutcome::Failed(issue) => issues.push(Issue {
                        location: display_path(&job.root_path, &job.display_root, &issue.location),
                        ..issue.clone()
                    }),
                }
                for issue in &issues {
                    tx.prepare_cached(
                        "INSERT INTO scan_issues (scan_job_id, location, kind, error_code, recorded_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )?
                    .execute(params![job.job_id, issue.location, issue.kind.as_str(), issue.error_code, now_ms()])?;
                }
                tx.prepare_cached("DELETE FROM scan_pending_directories WHERE scan_job_id = ?1 AND entry_id = ?2")?
                    .execute(params![job.job_id, result.item.entry_id])?;
                dir_totals.directories = 1;
                dir_totals.issues = issues.len() as u64;
                tx.prepare_cached(
                    "UPDATE scan_jobs SET items_processed = items_processed + ?2, bytes_processed = bytes_processed + ?3,
                         directories_processed = directories_processed + 1, issue_count = issue_count + ?4
                     WHERE id = ?1",
                )?
                .execute(params![job.job_id, dir_totals.entries as i64, dir_totals.bytes as i64, dir_totals.issues as i64])?;
                totals.directories += dir_totals.directories;
                totals.entries += dir_totals.entries;
                totals.bytes += dir_totals.bytes;
                totals.issues += dir_totals.issues;
            }
            Ok(totals)
        }
    }

    /// Starts, or resumes after a restart, the job that applies monitored changes to a target.
    /// Its queue holds new directories still to be listed, so an interrupted refresh continues.
    pub fn begin_reconcile_job(&mut self, target: &ScanTarget) -> Result<JobContext, IndexerError> {
        self.commit()?;
        let key = format!("reconcile:{}", target.root_path);
        let now = now_ms();
        let job_id = self.db.write(|tx| {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM scan_jobs WHERE volume_id = ?1 AND root_path = ?2
                       AND status IN ('pending', 'running', 'paused', 'interrupted')",
                    params![target.volume_id, key],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(match existing {
                Some(id) => {
                    tx.execute("UPDATE scan_jobs SET status = 'running' WHERE id = ?1", [id])?;
                    id
                }
                None => tx.query_row(
                    "INSERT INTO scan_jobs (kind, volume_id, status, root_path, display_root, created_ms, started_ms)
                     VALUES ('reconcile', ?1, 'running', ?2, ?3, ?4, ?4) RETURNING id",
                    params![target.volume_id, key, target.display_root, now],
                    |r| r.get(0),
                )?,
            })
        })?;
        Ok(JobContext {
            job_id,
            volume_id: target.volume_id,
            root_path: target.root_path.clone(),
            display_root: target.display_root.clone(),
            generation: 0,
            new_directories_only: true,
        })
    }

    /// Marks a reconcile job interrupted (on shutdown), keeping its queue.
    pub fn suspend_reconcile_job(&mut self, job: &JobContext) -> Result<(), IndexerError> {
        self.commit()?;
        self.db.write(|tx| {
            tx.execute("UPDATE scan_jobs SET status = 'interrupted' WHERE id = ?1", [job.job_id])?;
            Ok(())
        })?;
        Ok(())
    }

    fn next_generation(&self) -> Result<i64, IndexerError> {
        Ok(self.db.connection().query_row(
            "INSERT INTO settings (key, value) VALUES ('index.refresh_generation', '-1')
             ON CONFLICT(key) DO UPDATE SET value = CAST(CAST(value AS INTEGER) - 1 AS TEXT)
             RETURNING CAST(value AS INTEGER)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Re-lists the given directories (and lists any new directory found, recursively), in one
    /// transaction together with `checkpoint` (volume, journal id, next USN) if given. Directories
    /// that vanished are removed with everything below them. Also continues the job's queue left
    /// by an interrupted refresh.
    pub fn refresh(
        &mut self,
        job: &JobContext,
        directories: &[i64],
        checkpoint: Option<(i64, u64, i64)>,
    ) -> Result<BatchTotals, IndexerError> {
        self.commit()?;
        self.db.connection().execute_batch("BEGIN IMMEDIATE")?;
        self.transaction = Some(OpenTransaction { started: Instant::now(), entries: 0 });
        let result = self.refresh_in_transaction(job, directories, checkpoint);
        match result {
            Ok(totals) => {
                self.commit()?;
                Ok(totals)
            }
            Err(e) => {
                let _ = self.rollback();
                Err(e)
            }
        }
    }

    fn refresh_in_transaction(
        &mut self,
        job: &JobContext,
        directories: &[i64],
        checkpoint: Option<(i64, u64, i64)>,
    ) -> Result<BatchTotals, IndexerError> {
        let mut job = job.clone();
        job.generation = self.next_generation()?;
        let mut queue: std::collections::VecDeque<WorkItem> = std::collections::VecDeque::new();
        for &entry_id in directories {
            if let Some((path, depth)) = self.entry_location(&job, entry_id)? {
                queue.push_back(WorkItem { job_id: job.job_id, entry_id, path, depth });
            }
        }
        let mut totals = BatchTotals::default();
        loop {
            if queue.is_empty() {
                queue.extend(self.next_work(job.job_id, &HashSet::new(), 256)?);
                if queue.is_empty() {
                    break;
                }
            }
            let Some(item) = queue.pop_front() else { break };
            let outcome = crate::scanner::list_directory(&item, || false).unwrap_or(DirectoryOutcome::Vanished);
            let t = Self::apply_results(self.db.connection(), std::slice::from_ref(&job), &[DirectoryResult { item, outcome }])?;
            totals.directories += t.directories;
            totals.entries += t.entries;
            totals.bytes += t.bytes;
            totals.issues += t.issues;
        }
        if let Some((volume_id, journal_id, next_usn)) = checkpoint {
            self.db.connection().execute(
                "INSERT INTO journal_checkpoints (volume_id, journal_id, next_usn, committed_ms) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(volume_id) DO UPDATE SET journal_id = excluded.journal_id, next_usn = excluded.next_usn,
                     committed_ms = excluded.committed_ms",
                params![volume_id, journal_id as i64, next_usn, now_ms()],
            )?;
        }
        Ok(totals)
    }

    /// The openable path of a directory entry and its depth below the job's root, by walking
    /// the exact on-disk names up to the root. `None` if the entry no longer exists.
    pub fn entry_location(&self, job: &JobContext, entry_id: i64) -> Result<Option<(String, i64)>, IndexerError> {
        let mut stmt = self.db.connection().prepare_cached(
            "WITH RECURSIVE up(id, parent_id, name, depth) AS (
                 SELECT id, parent_id, name, 0 FROM filesystem_entries WHERE id = ?1
                 UNION ALL
                 SELECT e.id, e.parent_id, e.name, up.depth + 1 FROM filesystem_entries e JOIN up ON e.id = up.parent_id)
             SELECT name, parent_id IS NULL FROM up ORDER BY depth DESC",
        )?;
        let names: Vec<(String, bool)> =
            stmt.query_map([entry_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        if names.is_empty() || !names[0].1 {
            return Ok(None);
        }
        let mut path = job.root_path.trim_end_matches('\\').to_owned();
        for (name, _) in &names[1..] {
            path.push('\\');
            path.push_str(name);
        }
        if names.len() == 1 {
            path = job.root_path.clone();
        }
        Ok(Some((path, names.len() as i64 - 1)))
    }

    /// The directory entry at `relative` (components below the job's root, exact names first,
    /// then case-insensitively), or the deepest indexed ancestor, with how many components matched.
    pub fn deepest_directory(&self, volume_id: i64, relative: &[&str]) -> Result<Option<(i64, usize)>, IndexerError> {
        let c = self.db.connection();
        let Some(mut current): Option<i64> = c
            .query_row("SELECT id FROM filesystem_entries WHERE volume_id = ?1 AND parent_id IS NULL", [volume_id], |r| r.get(0))
            .optional()?
        else {
            return Ok(None);
        };
        let mut exact = c.prepare_cached(
            "SELECT e.id FROM filesystem_entries e JOIN filesystem_objects o ON o.id = e.object_id
             WHERE e.parent_id = ?1 AND e.name = ?2 AND o.is_directory = 1",
        )?;
        let mut folded = c.prepare_cached(
            "SELECT e.id FROM filesystem_entries e JOIN filesystem_objects o ON o.id = e.object_id
             WHERE e.parent_id = ?1 AND e.name_folded = ?2 AND o.is_directory = 1 LIMIT 1",
        )?;
        for (depth, name) in relative.iter().enumerate() {
            let next: Option<i64> = match exact.query_row(params![current, name], |r| r.get(0)).optional()? {
                Some(id) => Some(id),
                None => folded.query_row(params![current, fold(name)], |r| r.get(0)).optional()?,
            };
            match next {
                Some(id) => current = id,
                None => return Ok(Some((current, depth))),
            }
        }
        Ok(Some((current, relative.len())))
    }

    /// Directory entries of the object with this file id on a volume (the parent directories
    /// named by change-journal records).
    pub fn directories_with_file_id(&self, volume_id: i64, file_id: &[u8; 16]) -> Result<Vec<i64>, IndexerError> {
        let mut stmt = self.db.connection().prepare_cached(
            "SELECT e.id FROM filesystem_objects o JOIN filesystem_entries e ON e.object_id = o.id
             WHERE o.volume_id = ?1 AND o.file_id = ?2 AND o.is_directory = 1",
        )?;
        let rows = stmt.query_map(params![volume_id, compact_file_id(file_id)], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The committed change-journal position of a volume.
    pub fn journal_checkpoint(&self, volume_id: i64) -> Result<Option<(u64, i64)>, IndexerError> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT journal_id, next_usn FROM journal_checkpoints WHERE volume_id = ?1",
                [volume_id],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)),
            )
            .optional()?)
    }

    /// The journal position recorded when the last completed full scan of a target started.
    pub fn completed_scan_start(&self, volume_id: i64, root_path: &str) -> Result<Option<ScanStart>, IndexerError> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT start_journal_id, start_usn FROM scan_jobs WHERE volume_id = ?1 AND root_path = ?2
                   AND kind = 'filesystem' AND status = 'completed' ORDER BY id DESC LIMIT 1",
                params![volume_id, root_path],
                |r| Ok((r.get::<_, Option<i64>>(0)?.map(|v| v as u64), r.get(1)?)),
            )
            .optional()?)
    }

    /// Sets a volume's index status with a reason.
    pub fn mark_volume(&mut self, volume_id: i64, status: &str, detail: &str) -> Result<(), IndexerError> {
        self.commit()?;
        self.db.write(|tx| {
            tx.execute(
                "UPDATE volumes SET index_status = ?2, status_detail = ?3 WHERE id = ?1",
                params![volume_id, status, detail],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    /// (directories, entries, bytes, issues) recorded for a job, including earlier runs of a
    /// resumed job.
    pub fn job_totals(&self, job_id: i64) -> Result<(i64, i64, i64, i64), IndexerError> {
        Ok(self.db.connection().query_row(
            "SELECT directories_processed, items_processed, bytes_processed, issue_count FROM scan_jobs WHERE id = ?1",
            [job_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?)
    }

    /// Records the end of a job and the resulting volume state.
    pub fn finish_job(&mut self, job: &JobContext, end: JobEnd, detail: Option<&str>) -> Result<(), IndexerError> {
        self.commit()?;
        let now = now_ms();
        self.db.write(|tx| {
            if end == JobEnd::Cancelled || end == JobEnd::Failed {
                tx.execute("DELETE FROM scan_pending_directories WHERE scan_job_id = ?1", [job.job_id])?;
            }
            let finished = if end == JobEnd::Interrupted { None } else { Some(now) };
            tx.execute(
                "UPDATE scan_jobs SET status = ?2, finished_ms = ?3 WHERE id = ?1",
                params![job.job_id, end.status(), finished],
            )?;
            let (status, default_detail) = match end {
                JobEnd::Completed => ("indexed", None),
                JobEnd::Cancelled => ("needs_reconcile", Some("scan cancelled; the index is incomplete")),
                JobEnd::Interrupted => ("needs_reconcile", Some("scan interrupted; it resumes on the next scan")),
                JobEnd::Failed => ("needs_reconcile", Some("scan failed")),
            };
            tx.execute(
                "UPDATE volumes SET index_status = ?2, status_detail = ?3 WHERE id = ?1",
                params![job.volume_id, status, detail.or(default_detail)],
            )?;
            Ok(())
        })?;
        Ok(())
    }
}

fn upsert_root(tx: &Connection, job: &JobContext, root: FileIdentity) -> Result<i64, DatabaseError> {
    let file_id = compact_file_id(&root.file_id);
    let existing: Option<(i64, i64)> = tx
        .query_row(
            "SELECT id, object_id FROM filesystem_entries WHERE volume_id = ?1 AND parent_id IS NULL",
            [job.volume_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let object_id: i64 = tx.query_row(
        "INSERT INTO filesystem_objects (volume_id, file_id, is_directory, attributes) VALUES (?1, ?2, 1, 16)
         ON CONFLICT(volume_id, file_id) WHERE file_id IS NOT NULL DO UPDATE SET is_directory = 1
         RETURNING id",
        params![job.volume_id, file_id],
        |r| r.get(0),
    )?;
    let entry_id = match existing {
        Some((id, _)) => {
            tx.execute(
                "UPDATE filesystem_entries SET object_id = ?2, scan_generation = ?3 WHERE id = ?1",
                params![id, object_id, job.generation],
            )?;
            id
        }
        None => tx.query_row(
            "INSERT INTO filesystem_entries (object_id, volume_id, parent_id, name, name_folded, scan_generation)
             VALUES (?1, ?2, NULL, '', '', ?3) RETURNING id",
            params![object_id, job.volume_id, job.generation],
            |r| r.get(0),
        )?,
    };
    tx.execute(
        "INSERT INTO directory_paths (entry_id, path_folded) VALUES (?1, ?2)
         ON CONFLICT(entry_id) DO UPDATE SET path_folded = excluded.path_folded",
        params![entry_id, fold(&job.display_root)],
    )?;
    Ok(entry_id)
}

fn apply_listing(
    tx: &Connection,
    job: &JobContext,
    item: &WorkItem,
    children: &[RawDirEntry],
    issues: &mut Vec<Issue>,
    totals: &mut BatchTotals,
) -> Result<(), DatabaseError> {
    let parent_display = display_path(&job.root_path, &job.display_root, &item.path);
    let mut upsert_object = tx.prepare_cached(
        "INSERT INTO filesystem_objects (volume_id, file_id, is_directory, size, allocated_size, attributes,
                                         created_ft, modified_ft, accessed_ft, changed_ft, reparse_tag, is_executable)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(volume_id, file_id) WHERE file_id IS NOT NULL DO UPDATE SET
             is_directory = excluded.is_directory, size = excluded.size, allocated_size = excluded.allocated_size,
             attributes = excluded.attributes, created_ft = excluded.created_ft, modified_ft = excluded.modified_ft,
             accessed_ft = excluded.accessed_ft, changed_ft = excluded.changed_ft,
             reparse_tag = excluded.reparse_tag, is_executable = excluded.is_executable
         RETURNING id",
    )?;
    let mut existing_object = tx.prepare_cached(
        "SELECT object_id FROM filesystem_entries WHERE parent_id = ?1 AND name = ?2",
    )?;
    let mut update_object = tx.prepare_cached(
        "UPDATE filesystem_objects SET is_directory = ?2, size = ?3, allocated_size = ?4, attributes = ?5,
             created_ft = ?6, modified_ft = ?7, accessed_ft = ?8, changed_ft = ?9, reparse_tag = ?10,
             is_executable = ?11
         WHERE id = ?1",
    )?;
    let mut upsert_entry = tx.prepare_cached(
        "INSERT INTO filesystem_entries (object_id, volume_id, parent_id, name, name_folded, extension, scan_generation)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(parent_id, name) DO UPDATE SET object_id = excluded.object_id,
             name_folded = excluded.name_folded, extension = excluded.extension,
             scan_generation = excluded.scan_generation
         RETURNING id",
    )?;
    let mut upsert_path = tx.prepare_cached(
        "INSERT INTO directory_paths (entry_id, path_folded) VALUES (?1, ?2)
         ON CONFLICT(entry_id) DO UPDATE SET path_folded = excluded.path_folded",
    )?;
    let mut previous_dir = tx.prepare_cached(
        "SELECT e.object_id FROM filesystem_entries e JOIN filesystem_objects o ON o.id = e.object_id
         WHERE e.parent_id = ?1 AND e.name = ?2 AND o.is_directory = 1",
    )?;
    let mut enqueue = tx.prepare_cached(
        "INSERT OR REPLACE INTO scan_pending_directories (scan_job_id, entry_id, path, depth) VALUES (?1, ?2, ?3, ?4)",
    )?;

    for child in children {
        let Ok(name) = child.name.clone().into_string() else {
            issues.push(Issue {
                location: join_display(&parent_display, &child.name.to_string_lossy()),
                kind: IssueKind::Unsupported,
                error_code: None,
            });
            continue;
        };
        let is_dir = child.attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let extension = if is_dir { None } else { extension_of(&name) };
        let executable = !is_dir && is_executable_extension(extension.as_deref());
        let reparse = (child.reparse_tag != 0).then_some(i64::from(child.reparse_tag));
        let size = if is_dir { 0 } else { child.size as i64 };
        let allocated = child.allocated_size as i64;

        let object_id: i64 = match child.file_id {
            Some(id) => upsert_object.query_row(
                params![
                    job.volume_id,
                    compact_file_id(&id),
                    is_dir,
                    size,
                    allocated,
                    i64::from(child.attributes),
                    child.created_ft,
                    child.modified_ft,
                    child.accessed_ft,
                    child.changed_ft,
                    reparse,
                    executable
                ],
                |r| r.get(0),
            )?,
            None => {
                let existing: Option<i64> =
                    existing_object.query_row(params![item.entry_id, name], |r| r.get(0)).optional()?;
                match existing {
                    Some(id) => {
                        update_object.execute(params![
                            id,
                            is_dir,
                            size,
                            allocated,
                            i64::from(child.attributes),
                            child.created_ft,
                            child.modified_ft,
                            child.accessed_ft,
                            child.changed_ft,
                            reparse,
                            executable
                        ])?;
                        id
                    }
                    None => upsert_object.query_row(
                        params![
                            job.volume_id,
                            None::<Vec<u8>>,
                            is_dir,
                            size,
                            allocated,
                            i64::from(child.attributes),
                            child.created_ft,
                            child.modified_ft,
                            child.accessed_ft,
                            child.changed_ft,
                            reparse,
                            executable
                        ],
                        |r| r.get(0),
                    )?,
                }
            }
        };
        let previous_directory: Option<i64> = if job.new_directories_only && is_dir {
            previous_dir
                .query_row(params![item.entry_id, name], |r| r.get(0))
                .optional()?
        } else {
            None
        };
        let entry_id: i64 = upsert_entry.query_row(
            params![object_id, job.volume_id, item.entry_id, name, fold(&name), extension, job.generation],
            |r| r.get(0),
        )?;
        totals.entries += 1;
        totals.bytes += size as u64;

        if is_dir {
            let display = join_display(&parent_display, &name);
            upsert_path.execute(params![entry_id, fold(&display)])?;
            if is_name_surrogate(child.reparse_tag) {
                // Junctions, symbolic links and mount points are indexed as entries but never
                // traversed: no loops, no unintended cross-volume scanning.
                continue;
            }
            if child.attributes & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0 {
                // Enumerating a cloud placeholder directory makes the provider download it.
                issues.push(Issue { location: display, kind: IssueKind::Unsupported, error_code: None });
                continue;
            }
            if job.new_directories_only && previous_directory == Some(object_id) {
                // Already indexed as this same directory: a refresh lists it only if it changed.
                continue;
            }
            let path = format!("{}\\{name}", item.path.trim_end_matches('\\'));
            enqueue.execute(params![job.job_id, entry_id, path, item.depth + 1])?;
        }
    }

    // Children not seen in this enumeration no longer exist.
    tx.prepare_cached("DELETE FROM filesystem_entries WHERE parent_id = ?1 AND scan_generation <> ?2")?
        .execute(params![item.entry_id, job.generation])?;
    // A name that was a directory in an earlier scan may now be a file, a junction or a cloud
    // placeholder, none of which is traversed: its old descendants would otherwise stay forever.
    tx.prepare_cached(
        "DELETE FROM filesystem_entries WHERE parent_id IN (
             SELECT e.id FROM filesystem_entries e JOIN filesystem_objects o ON o.id = e.object_id
             WHERE e.parent_id = ?1
               AND (o.is_directory = 0 OR (ifnull(o.reparse_tag, 0) & 536870912) <> 0 OR (o.attributes & 262144) <> 0))",
    )?
    .execute([item.entry_id])?;
    tx.prepare_cached(
        "DELETE FROM directory_paths WHERE entry_id IN (
             SELECT e.id FROM filesystem_entries e JOIN filesystem_objects o ON o.id = e.object_id
             WHERE e.parent_id = ?1 AND o.is_directory = 0)",
    )?
    .execute([item.entry_id])?;
    Ok(())
}
