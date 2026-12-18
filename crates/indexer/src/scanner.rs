//! The multithreaded scan engine.
//!
//! ```text
//!   writer thread (owns the database)            worker threads (per job, per device kind)
//!   ─────────────────────────────────            ────────────────────────────────────────
//!   scan_pending_directories ──refill──► bounded work channel ──► DirectoryReader::open/next_batch
//!            ▲                                                           │
//!            └──── apply batch (one transaction) ◄── bounded results channel
//! ```
//!
//! * The durable queue lives in SQLite, so memory holds at most `queue_per_job` + workers
//!   directories per job, whatever the size of the tree.
//! * A full results channel blocks workers (backpressure); the writer never blocks on workers
//!   (it only uses `try_send`), so the pipeline cannot deadlock.
//! * Volumes on the same physical disk are scanned one after another; different disks in parallel.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use wm_windows_api::dirent::DirectoryReader;
use wm_windows_api::fs::file_identity;
use wm_windows_api::privilege::{Privilege, PrivilegeGuard};
use wm_windows_api::volume::{DeviceKind, query_usn_journal};

use crate::IndexerError;
use crate::model::default_workers;
use crate::volumes::plan_groups;
use crate::writer::{DirectoryOutcome, DirectoryResult, IndexWriter, Issue, IssueKind, JobContext, JobEnd, WorkItem};

/// What to scan: a volume root (or, for tests and reconciliation, a directory treated as one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanTarget {
    pub volume_id: i64,
    /// Openable verbatim path, e.g. `\\?\Volume{GUID}\`.
    pub root_path: String,
    /// Path shown to users, e.g. `C:\`.
    pub display_root: String,
    pub physical_disk: Option<u32>,
    pub device_kind: DeviceKind,
}

/// Tuning knobs. Defaults are documented starting points pending benchmarks.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Worker threads per job; `None` chooses by device kind.
    pub workers: Option<usize>,
    /// Directories queued in memory per job.
    pub queue_per_job: usize,
    /// Directory results the workers may hold ahead of the writer.
    pub results_capacity: usize,
    /// Entries applied before a commit.
    pub batch_entries: usize,
    /// Longest time applied results wait for a commit (readers see them only then; a scan
    /// stopped abruptly repeats at most this much work).
    pub flush_interval: Duration,
    /// Record the USN journal position before scanning (needs elevation; skipped if unavailable).
    pub query_journal: bool,
    /// Enable SeBackupPrivilege for the scan if the token holds it.
    pub enable_backup_privilege: bool,
    /// Pause each worker for this long after every directory: a low-impact mode that limits
    /// disk load while the computer is in use. Zero by default.
    pub pace: Duration,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            workers: None,
            queue_per_job: 64,
            results_capacity: 32,
            batch_entries: 20_000,
            flush_interval: Duration::from_millis(100),
            query_journal: true,
            enable_backup_privilege: true,
            pace: Duration::ZERO,
        }
    }
}

const RUNNING: u8 = 0;
const CANCEL: u8 = 1;
const INTERRUPT: u8 = 2;

/// Shared state between the caller, the writer and the workers.
#[derive(Debug, Default)]
struct Control {
    stop: AtomicU8,
    paused: Mutex<bool>,
    wake: Condvar,
    directories: AtomicU64,
    entries: AtomicU64,
    bytes: AtomicU64,
    issues: AtomicU64,
    jobs_finished: AtomicU64,
    jobs_total: AtomicU64,
}

impl Control {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire) != RUNNING
    }

    fn is_paused(&self) -> bool {
        *self.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks while paused; returns early when a stop is requested.
    fn wait_while_paused(&self) {
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        while *paused && !self.stopping() {
            paused = self.wake.wait_timeout(paused, Duration::from_millis(100)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Sleeps for `duration`, waking early when a stop is requested.
    fn sleep_unless_stopped(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let mut paused = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
        while !self.stopping() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            paused = self.wake.wait_timeout(paused, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn set_paused(&self, value: bool) {
        *self.paused.lock().unwrap_or_else(PoisonError::into_inner) = value;
        self.wake.notify_all();
    }

    fn request_stop(&self, kind: u8) {
        let _ = self.stop.compare_exchange(RUNNING, kind, Ordering::AcqRel, Ordering::Acquire);
        self.wake.notify_all();
    }
}

/// A snapshot of scan progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanProgress {
    pub directories: u64,
    pub entries: u64,
    pub bytes: u64,
    pub issues: u64,
    pub jobs_finished: u64,
    pub jobs_total: u64,
    pub paused: bool,
}

/// Result of one job.
#[derive(Debug, Clone)]
pub struct JobSummary {
    pub job_id: Option<i64>,
    pub volume_id: i64,
    pub display_root: String,
    pub end: JobEnd,
    pub resumed: bool,
    pub directories: i64,
    pub entries: i64,
    pub bytes: i64,
    pub issues: i64,
    /// Largest number of directories held in memory for this job at any time.
    pub max_in_flight: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ScanSummary {
    pub jobs: Vec<JobSummary>,
}

/// A running scan.
#[derive(Debug)]
pub struct ScanHandle {
    control: Arc<Control>,
    thread: Option<JoinHandle<Result<ScanSummary, IndexerError>>>,
}

impl ScanHandle {
    pub fn pause(&self) {
        self.control.set_paused(true);
    }

    pub fn resume(&self) {
        self.control.set_paused(false);
    }

    /// Stops the scan; the jobs end `cancelled` and their queues are discarded.
    pub fn cancel(&self) {
        self.control.request_stop(CANCEL);
    }

    /// Stops the scan so that it resumes next time (service shutdown); jobs end `interrupted`.
    pub fn interrupt(&self) {
        self.control.request_stop(INTERRUPT);
    }

    pub fn progress(&self) -> ScanProgress {
        let c = &self.control;
        ScanProgress {
            directories: c.directories.load(Ordering::Relaxed),
            entries: c.entries.load(Ordering::Relaxed),
            bytes: c.bytes.load(Ordering::Relaxed),
            issues: c.issues.load(Ordering::Relaxed),
            jobs_finished: c.jobs_finished.load(Ordering::Relaxed),
            jobs_total: c.jobs_total.load(Ordering::Relaxed),
            paused: c.is_paused(),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Waits for the scan to end.
    pub fn wait(mut self) -> Result<ScanSummary, IndexerError> {
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(IndexerError::WorkerPanicked),
            None => Ok(ScanSummary::default()),
        }
    }
}

impl Drop for ScanHandle {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.control.request_stop(INTERRUPT);
            let _ = thread.join();
        }
    }
}

/// Starts scanning `targets` into the index at `db_path`.
pub fn start_scan(db_path: &Path, targets: Vec<ScanTarget>, options: ScanOptions) -> Result<ScanHandle, IndexerError> {
    let writer = IndexWriter::open(db_path)?;
    let control = Arc::new(Control::default());
    control.jobs_total.store(targets.len() as u64, Ordering::Relaxed);
    let groups = plan_groups(targets);
    let thread_control = Arc::clone(&control);
    let thread = std::thread::Builder::new()
        .name("wm-index-writer".into())
        .spawn(move || Coordinator::new(writer, options, thread_control).run(groups))
        .map_err(IndexerError::Thread)?;
    Ok(ScanHandle { control, thread: Some(thread) })
}

struct ActiveJob {
    context: JobContext,
    target: ScanTarget,
    group: usize,
    resumed: bool,
    work_tx: Option<Sender<WorkItem>>,
    in_flight: HashSet<i64>,
    max_in_flight: usize,
    workers: Vec<JoinHandle<()>>,
}

struct Coordinator {
    writer: IndexWriter,
    options: ScanOptions,
    control: Arc<Control>,
    results_tx: Sender<DirectoryResult>,
    results_rx: Receiver<DirectoryResult>,
    queues: Vec<VecDeque<ScanTarget>>,
    active: Vec<ActiveJob>,
    summary: ScanSummary,
    buffer: Vec<DirectoryResult>,
}

impl Coordinator {
    fn new(writer: IndexWriter, options: ScanOptions, control: Arc<Control>) -> Self {
        let (results_tx, results_rx) = bounded(options.results_capacity.max(1));
        Self {
            writer,
            options,
            control,
            results_tx,
            results_rx,
            queues: Vec::new(),
            active: Vec::new(),
            summary: ScanSummary::default(),
            buffer: Vec::new(),
        }
    }

    fn run(mut self, groups: Vec<Vec<ScanTarget>>) -> Result<ScanSummary, IndexerError> {
        // Process-wide while the scan runs: lets backup semantics read directories whose ACLs
        // would otherwise deny administrators.
        let _backup = self.options.enable_backup_privilege.then(|| PrivilegeGuard::enable(Privilege::Backup).ok());
        self.queues = groups.into_iter().map(VecDeque::from).collect();
        let result = self.drive();
        if result.is_err() {
            self.control.request_stop(INTERRUPT);
        }
        let shutdown = self.shutdown(result.is_err());
        result.and(shutdown).map(|()| self.summary)
    }

    fn drive(&mut self) -> Result<(), IndexerError> {
        for group in 0..self.queues.len() {
            self.start_next(group)?;
        }
        while !self.active.is_empty() && !self.control.stopping() {
            // Results are applied as they arrive, inside the writer's open batch, and the
            // directories they reveal go to the workers at once; commits happen by size or age.
            let wait = match self.writer.uncommitted() {
                Some((age, _)) => self.options.flush_interval.saturating_sub(age),
                None => self.options.flush_interval,
            };
            match self.results_rx.recv_timeout(wait) {
                Ok(result) => {
                    self.buffer.push(result);
                    while let Ok(more) = self.results_rx.try_recv() {
                        self.buffer.push(more);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => unreachable!("the coordinator holds a sender"),
            }
            if !self.buffer.is_empty() {
                self.flush()?;
                self.refill_all()?;
                self.complete_finished_jobs()?;
            }
            if let Some((age, entries)) = self.writer.uncommitted() {
                if age >= self.options.flush_interval || entries >= self.options.batch_entries as u64 {
                    self.writer.commit()?;
                }
            }
        }
        Ok(())
    }

    /// Applies buffered results to the writer's open batch (not yet committed).
    fn flush(&mut self) -> Result<(), IndexerError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.buffer);
        let contexts: Vec<JobContext> = self.active.iter().map(|j| j.context.clone()).collect();
        // Many results can arrive at once; committing between them keeps each batch near the
        // flush interval, so other writers get the lock in between. Every directory is applied
        // whole, so a commit between two of them is consistent.
        let mut totals = crate::writer::BatchTotals::default();
        for chunk in results.chunks(8) {
            let t = self.writer.apply(&contexts, chunk)?;
            totals.directories += t.directories;
            totals.entries += t.entries;
            totals.bytes += t.bytes;
            totals.issues += t.issues;
            if let Some((age, entries)) = self.writer.uncommitted()
                && (age >= self.options.flush_interval || entries >= self.options.batch_entries as u64)
            {
                self.writer.commit()?;
            }
        }
        for result in &results {
            if let Some(job) = self.active.iter_mut().find(|j| j.context.job_id == result.item.job_id) {
                job.in_flight.remove(&result.item.entry_id);
            }
        }
        let c = &self.control;
        c.directories.fetch_add(totals.directories, Ordering::Relaxed);
        c.entries.fetch_add(totals.entries, Ordering::Relaxed);
        c.bytes.fetch_add(totals.bytes, Ordering::Relaxed);
        c.issues.fetch_add(totals.issues, Ordering::Relaxed);
        Ok(())
    }

    fn refill_all(&mut self) -> Result<(), IndexerError> {
        let capacity = self.options.queue_per_job.max(1);
        for job in &mut self.active {
            let Some(tx) = &job.work_tx else { continue };
            let free = capacity.saturating_sub(tx.len());
            if free == 0 {
                continue;
            }
            for item in self.writer.next_work(job.context.job_id, &job.in_flight, free)? {
                let id = item.entry_id;
                if tx.try_send(item).is_err() {
                    break;
                }
                job.in_flight.insert(id);
            }
            job.max_in_flight = job.max_in_flight.max(job.in_flight.len());
        }
        Ok(())
    }

    fn complete_finished_jobs(&mut self) -> Result<(), IndexerError> {
        let mut index = 0;
        while index < self.active.len() {
            let job = &self.active[index];
            let done = job.in_flight.is_empty() && self.writer.pending_count(job.context.job_id)? == 0;
            if done {
                let job = self.active.remove(index);
                let group = job.group;
                self.end_job(job, JobEnd::Completed)?;
                self.start_next(group)?;
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    fn start_next(&mut self, group: usize) -> Result<(), IndexerError> {
        while let Some(target) = self.queues.get_mut(group).and_then(VecDeque::pop_front) {
            let root = match file_identity(Path::new(&target.root_path)) {
                Ok(root) => root,
                Err(e) => {
                    self.skip_target(&target, e.to_string())?;
                    continue;
                }
            };
            let journal = if self.options.query_journal { query_usn_journal(&target.root_path).ok() } else { None };
            let start = self.writer.begin_job(&target, root, journal)?;
            let workers = self.options.workers.unwrap_or_else(|| default_workers(target.device_kind)).max(1);
            let (work_tx, work_rx) = bounded(self.options.queue_per_job.max(1));
            let handles = (0..workers)
                .map(|n| {
                    let rx = work_rx.clone();
                    let tx = self.results_tx.clone();
                    let control = Arc::clone(&self.control);
                    let pace = self.options.pace;
                    std::thread::Builder::new()
                        .name(format!("wm-scan-{}-{n}", start.context.job_id))
                        .spawn(move || worker(&rx, &tx, &control, pace))
                        .map_err(IndexerError::Thread)
                })
                .collect::<Result<Vec<_>, _>>()?;
            self.active.push(ActiveJob {
                context: start.context,
                target,
                group,
                resumed: start.resumed,
                work_tx: Some(work_tx),
                in_flight: HashSet::new(),
                max_in_flight: 0,
                workers: handles,
            });
            self.refill_all()?;
            return Ok(());
        }
        Ok(())
    }

    fn skip_target(&mut self, target: &ScanTarget, error: String) -> Result<(), IndexerError> {
        self.writer.mark_volume(target.volume_id, "needs_reconcile", &format!("root could not be opened: {error}"))?;
        self.control.jobs_finished.fetch_add(1, Ordering::Relaxed);
        self.summary.jobs.push(JobSummary {
            job_id: None,
            volume_id: target.volume_id,
            display_root: target.display_root.clone(),
            end: JobEnd::Failed,
            resumed: false,
            directories: 0,
            entries: 0,
            bytes: 0,
            issues: 0,
            max_in_flight: 0,
            error: Some(error),
        });
        Ok(())
    }

    fn end_job(&mut self, mut job: ActiveJob, end: JobEnd) -> Result<(), IndexerError> {
        job.work_tx = None;
        for handle in job.workers.drain(..) {
            let _ = handle.join();
        }
        self.writer.finish_job(&job.context, end, None)?;
        let totals = self.writer.job_totals(job.context.job_id)?;
        self.control.jobs_finished.fetch_add(1, Ordering::Relaxed);
        self.summary.jobs.push(JobSummary {
            job_id: Some(job.context.job_id),
            volume_id: job.context.volume_id,
            display_root: job.target.display_root,
            end,
            resumed: job.resumed,
            directories: totals.0,
            entries: totals.1,
            bytes: totals.2,
            issues: totals.3,
            max_in_flight: job.max_in_flight,
            error: None,
        });
        Ok(())
    }

    /// Stops workers, commits every finished directory, and records the jobs' end state.
    fn shutdown(&mut self, failed: bool) -> Result<(), IndexerError> {
        for job in &mut self.active {
            job.work_tx = None;
        }
        // Drain results while workers wind down, so none stays blocked on a full channel.
        while self.active.iter().any(|j| j.workers.iter().any(|w| !w.is_finished())) {
            if let Ok(result) = self.results_rx.recv_timeout(Duration::from_millis(10)) {
                self.buffer.push(result);
            }
        }
        while let Ok(result) = self.results_rx.try_recv() {
            self.buffer.push(result);
        }
        let flushed = if failed {
            self.writer.rollback()
        } else {
            self.flush().and_then(|()| self.writer.commit())
        };
        let end = match self.control.stop.load(Ordering::Acquire) {
            CANCEL => JobEnd::Cancelled,
            _ if failed => JobEnd::Failed,
            _ => JobEnd::Interrupted,
        };
        let active = std::mem::take(&mut self.active);
        for job in active {
            self.end_job(job, end)?;
        }
        flushed
    }
}

fn worker(work: &Receiver<WorkItem>, results: &Sender<DirectoryResult>, control: &Control, pace: Duration) {
    loop {
        control.wait_while_paused();
        if control.stopping() {
            return;
        }
        let item = match work.recv_timeout(Duration::from_millis(50)) {
            Ok(item) => item,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let Some(outcome) = enumerate(&item, control) else { return };
        if results.send(DirectoryResult { item, outcome }).is_err() {
            return;
        }
        if !pace.is_zero() {
            control.sleep_unless_stopped(pace);
        }
    }
}

/// Lists one directory. Returns `None` if a stop was requested part-way (nothing is reported
/// for a partially read directory; it stays queued).
fn enumerate(item: &WorkItem, control: &Control) -> Option<DirectoryOutcome> {
    list_directory(item, || {
        if control.is_paused() {
            control.wait_while_paused();
        }
        control.stopping()
    })
}

/// Lists one directory, asking `should_stop` between buffers.
pub(crate) fn list_directory(item: &WorkItem, should_stop: impl Fn() -> bool) -> Option<DirectoryOutcome> {
    let path = PathBuf::from(&item.path);
    let failed = |e: &wm_windows_api::OsError| {
        let code = e.win32_code();
        if matches!(code, Some(2 | 3)) {
            DirectoryOutcome::Vanished
        } else {
            DirectoryOutcome::Failed(Issue { location: item.path.clone(), kind: IssueKind::from_win32(code), error_code: code })
        }
    };
    let mut reader = match DirectoryReader::open(&path) {
        Ok(reader) => reader,
        Err(e) => return Some(failed(&e)),
    };
    let mut entries = Vec::new();
    loop {
        match reader.next_batch(&mut entries) {
            Ok(true) => {}
            Ok(false) => return Some(DirectoryOutcome::Listed(entries)),
            Err(e) => return Some(failed(&e)),
        }
        if should_stop() {
            return None;
        }
    }
}
