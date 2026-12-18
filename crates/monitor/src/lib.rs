//! Continuous monitoring after the initial scan.
//!
//! * [`FileMonitor`] keeps one scan target current. With the change journal (NTFS/ReFS,
//!   elevated) it replays from a committed checkpoint after a stop, so nothing is missed; with
//!   directory notifications (other file systems, or no journal access) changes made while
//!   stopped are recovered by the reconcile scan the engine runs at start, and a notification
//!   overflow triggers a reconcile of the target.
//! * Both modes turn events into "re-list these directories" (the parents of whatever changed),
//!   coalesced per batch and applied in one transaction with the journal checkpoint.
//! * [`RegistryMonitor`] re-reads watched registry subtrees when Windows reports a change and
//!   re-arms the notification after each one.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_indexer::writer::{IndexWriter, JobContext};
use wm_registry::RegistryRoot;
use wm_windows_api::event::{Event, wait_any};
use wm_windows_api::usn::{JournalRead, JournalReader, errors};
use wm_windows_api::volume::query_usn_journal;
use wm_windows_api::watch::{DirectoryWatcher, WatchEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMode {
    /// NTFS/ReFS change journal: durable, replays changes made while stopped.
    Journal,
    /// `ReadDirectoryChangesW`: live only; overflow and restarts need a reconcile.
    Notifications,
}

impl FileMode {
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Journal => "change journal",
            Self::Notifications => "directory notifications",
        }
    }
}

/// What a monitor reports to the status view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorStatus {
    pub mode: Option<FileMode>,
    pub running: bool,
    pub batches_applied: u64,
    pub directories_refreshed: u64,
    pub full_reconciles: u64,
    /// Time from an event batch arriving to its commit, for the last batch.
    pub last_latency_ms: Option<u64>,
    pub last_change_unix_ms: Option<i64>,
    pub last_error: Option<String>,
}

pub type SharedStatus = Arc<Mutex<MonitorStatus>>;

fn update(status: &SharedStatus, f: impl FnOnce(&mut MonitorStatus)) {
    f(&mut status.lock().unwrap_or_else(PoisonError::into_inner));
}

fn unix_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Whether the change journal can be used for a volume (it exists and this process may read it).
pub fn journal_available(guid_path: &str) -> bool {
    query_usn_journal(guid_path).is_ok()
}

/// A running file monitor.
#[derive(Debug)]
pub struct FileMonitor {
    stop: Event,
    status: SharedStatus,
    thread: Option<JoinHandle<()>>,
}

impl FileMonitor {
    /// Starts monitoring `target`. `guid_path` is the volume's `\\?\Volume{…}\` path (used for
    /// the journal). Returns once changes are being collected; they are applied only after
    /// `release` is set, so a scan can run in between without losing what changes during it.
    pub fn start(db_path: &Path, target: ScanTarget, guid_path: String, mode: FileMode, release: Event) -> Result<Self, String> {
        let stop = Event::new().map_err(|e| e.to_string())?;
        let status: SharedStatus = Arc::new(Mutex::new(MonitorStatus { mode: Some(mode), running: true, ..Default::default() }));
        let (db_path, s2, st2) = (db_path.to_path_buf(), stop.clone(), Arc::clone(&status));
        let (armed_tx, armed_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("wm-file-monitor".into())
            .spawn(move || {
                let result = match mode {
                    FileMode::Notifications => match DirectoryWatcher::open(&PathBuf::from(&target.display_root)) {
                        Ok(watcher) => {
                            let _ = armed_tx.send(Ok(()));
                            run_notifications(&db_path, &target, watcher, &release, &s2, &st2)
                        }
                        Err(e) => {
                            let _ = armed_tx.send(Err(e.to_string()));
                            Err(e.to_string())
                        }
                    },
                    FileMode::Journal => {
                        // The journal is durable: nothing to arm.
                        let _ = armed_tx.send(Ok(()));
                        run_journal(&db_path, &target, &guid_path, &release, &s2, &st2)
                    }
                };
                update(&st2, |s| {
                    s.running = false;
                    if let Err(e) = result {
                        s.last_error = Some(e);
                    }
                });
            })
            .map_err(|e| e.to_string())?;
        let monitor = Self { stop, status, thread: Some(thread) };
        armed_rx.recv().map_err(|_| "the monitor thread ended during start-up".to_owned())??;
        Ok(monitor)
    }

    /// Starts and releases at once (no scan in between).
    pub fn start_now(db_path: &Path, target: ScanTarget, guid_path: String, mode: FileMode) -> Result<Self, String> {
        let release = Event::new().map_err(|e| e.to_string())?;
        release.set();
        Self::start(db_path, target, guid_path, mode, release)
    }

    pub fn status(&self) -> MonitorStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Stops and waits for the monitor thread.
    pub fn stop(mut self) {
        self.stop.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for FileMonitor {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn full_reconcile(db_path: &Path, target: &ScanTarget, query_journal: bool, stop: &Event, status: &SharedStatus) -> Result<bool, String> {
    let handle = start_scan(db_path, vec![target.clone()], ScanOptions { query_journal, ..ScanOptions::default() })
        .map_err(|e| e.to_string())?;
    while !handle.is_finished() {
        if wait_any(&[stop], Some(100)).map_err(|e| e.to_string())?.is_some() {
            handle.interrupt();
            let _ = handle.wait();
            return Ok(false);
        }
    }
    handle.wait().map_err(|e| e.to_string())?;
    update(status, |s| s.full_reconciles += 1);
    Ok(true)
}

fn refresh(
    writer: &mut IndexWriter,
    job: &JobContext,
    ids: &BTreeSet<i64>,
    checkpoint: Option<(i64, u64, i64)>,
    started: Instant,
    status: &SharedStatus,
) -> Result<(), String> {
    let ids: Vec<i64> = ids.iter().copied().collect();
    writer.refresh(job, &ids, checkpoint).map_err(|e| e.to_string())?;
    update(status, |s| {
        s.batches_applied += 1;
        s.directories_refreshed += ids.len() as u64;
        s.last_latency_ms = Some(started.elapsed().as_millis() as u64);
        if !ids.is_empty() {
            s.last_change_unix_ms = Some(unix_ms());
        }
    });
    Ok(())
}

/// Parent directory components of a notification path relative to the watched root.
pub fn parent_components(relative: &Path) -> Vec<String> {
    let mut parts: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    parts.pop();
    parts
}

/// Waits for `release` or `stop`; true if released.
fn released(release: &Event, stop: &Event) -> Result<bool, String> {
    Ok(wait_any(&[release, stop], None).map_err(|e| e.to_string())? == Some(0))
}

fn run_notifications(
    db_path: &Path,
    target: &ScanTarget,
    mut watcher: DirectoryWatcher,
    release: &Event,
    stop: &Event,
    status: &SharedStatus,
) -> Result<(), String> {
    if !released(release, stop)? {
        return Ok(());
    }
    let mut writer = IndexWriter::open(db_path).map_err(|e| e.to_string())?;
    let job = writer.begin_reconcile_job(target).map_err(|e| e.to_string())?;
    // Finish a refresh queue left by an interrupted run.
    writer.refresh(&job, &[], None).map_err(|e| e.to_string())?;
    loop {
        match watcher.wait(stop).map_err(|e| e.to_string())? {
            WatchEvent::Stopped => break,
            WatchEvent::Overflow => {
                if !full_reconcile(db_path, target, false, stop, status)? {
                    break;
                }
            }
            WatchEvent::Changes(changes) => {
                let started = Instant::now();
                let mut ids = BTreeSet::new();
                for change in &changes {
                    let parent = parent_components(Path::new(&change.relative));
                    let parts: Vec<&str> = parent.iter().map(String::as_str).collect();
                    if let Some((id, _matched)) = writer.deepest_directory(target.volume_id, &parts).map_err(|e| e.to_string())? {
                        ids.insert(id);
                    }
                }
                refresh(&mut writer, &job, &ids, None, started, status)?;
            }
        }
    }
    writer.suspend_reconcile_job(&job).map_err(|e| e.to_string())?;
    Ok(())
}

fn run_journal(db_path: &Path, target: &ScanTarget, guid_path: &str, release: &Event, stop: &Event, status: &SharedStatus) -> Result<(), String> {
    if !released(release, stop)? {
        return Ok(());
    }
    let mut writer = IndexWriter::open(db_path).map_err(|e| e.to_string())?;
    let job = writer.begin_reconcile_job(target).map_err(|e| e.to_string())?;
    writer.refresh(&job, &[], None).map_err(|e| e.to_string())?;
    'restart: loop {
        let journal = query_usn_journal(guid_path).map_err(|e| e.to_string())?;
        let saved = writer.journal_checkpoint(target.volume_id).map_err(|e| e.to_string())?;
        let from_scan = writer
            .completed_scan_start(target.volume_id, &target.root_path)
            .map_err(|e| e.to_string())?
            .and_then(|(id, usn)| Some((id?, usn?)));
        let start = saved.or(from_scan);
        // Recovery impossible: no position, journal recreated, or position overwritten.
        let usable = matches!(start, Some((id, usn)) if id == journal.journal_id && usn >= journal.first_usn);
        let mut usn = if usable {
            start.map_or(journal.next_usn, |(_, u)| u)
        } else {
            if !full_reconcile(db_path, target, true, stop, status)? {
                break 'restart;
            }
            writer
                .completed_scan_start(target.volume_id, &target.root_path)
                .map_err(|e| e.to_string())?
                .and_then(|(_, u)| u)
                .unwrap_or(journal.next_usn)
        };
        let mut reader = JournalReader::open(guid_path, journal.journal_id).map_err(|e| e.to_string())?;
        let mut last_checkpoint = Instant::now();
        loop {
            let first = match reader.read(usn, true, stop) {
                Ok(JournalRead::Stopped) => break 'restart,
                Ok(r) => r,
                Err(e) if matches!(
                    e.win32_code(),
                    Some(errors::JOURNAL_ENTRY_DELETED | errors::JOURNAL_NOT_ACTIVE | errors::JOURNAL_DELETE_IN_PROGRESS | errors::INVALID_PARAMETER)
                ) =>
                {
                    update(status, |s| s.last_error = Some(format!("change journal reset ({e}); reconciling")));
                    writer.journal_checkpoint(target.volume_id).ok();
                    continue 'restart;
                }
                Err(e) => return Err(e.to_string()),
            };
            let started = Instant::now();
            let mut parents = BTreeSet::new();
            let mut next = usn;
            let mut batch = Some(first);
            let mut records = 0usize;
            while let Some(JournalRead::Records { next_usn, records: recs }) = batch.take() {
                records += recs.len();
                for r in recs.iter().filter(|r| r.affects_index()) {
                    parents.insert(r.parent_id);
                }
                next = next_usn;
                if recs.is_empty() || records > 20_000 {
                    break;
                }
                batch = Some(reader.read(next, false, stop).map_err(|e| e.to_string())?);
            }
            let mut ids = BTreeSet::new();
            for p in &parents {
                for id in writer.directories_with_file_id(target.volume_id, p).map_err(|e| e.to_string())? {
                    ids.insert(id);
                }
            }
            // Persist the position with every relevant batch, and at least every few seconds
            // otherwise, so a restart replays little.
            if !ids.is_empty() || last_checkpoint.elapsed() >= Duration::from_secs(5) {
                refresh(&mut writer, &job, &ids, Some((target.volume_id, journal.journal_id, next)), started, status)?;
                last_checkpoint = Instant::now();
            }
            usn = next;
        }
    }
    writer.suspend_reconcile_job(&job).map_err(|e| e.to_string())?;
    Ok(())
}

/// Keeps registry subtrees current.
#[derive(Debug)]
pub struct RegistryMonitor {
    stop: Event,
    status: SharedStatus,
    thread: Option<JoinHandle<()>>,
}

impl RegistryMonitor {
    /// Syncs every root, then re-syncs a root whenever Windows reports a change below it.
    /// `min_interval` limits how often one root is re-read (large subtrees in whole-computer mode).
    pub fn start(db_path: &Path, roots: Vec<RegistryRoot>, min_interval: Duration) -> Result<Self, String> {
        let stop = Event::new().map_err(|e| e.to_string())?;
        let status: SharedStatus = Arc::new(Mutex::new(MonitorStatus { running: true, ..Default::default() }));
        let (db_path, s2, st2) = (db_path.to_path_buf(), stop.clone(), Arc::clone(&status));
        let thread = std::thread::Builder::new()
            .name("wm-registry-monitor".into())
            .spawn(move || {
                let result = run_registry(&db_path, &roots, &s2, &st2, min_interval);
                update(&st2, |s| {
                    s.running = false;
                    if let Err(e) = result {
                        s.last_error = Some(e);
                    }
                });
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { stop, status, thread: Some(thread) })
    }

    pub fn status(&self) -> MonitorStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for RegistryMonitor {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn registry_api_root(root: &RegistryRoot) -> (wm_windows_api::registry::Root, String) {
    use wm_core::Hive;
    use wm_windows_api::registry::Root;
    let r = match root.path.hive {
        Hive::LocalMachine => Root::LocalMachine,
        Hive::CurrentUser => Root::CurrentUser,
        Hive::Users => Root::Users,
        Hive::ClassesRoot => Root::ClassesRoot,
    };
    (r, root.path.subkey())
}

fn run_registry(db_path: &Path, roots: &[RegistryRoot], stop: &Event, status: &SharedStatus, min_interval: Duration) -> Result<(), String> {
    let mut db = wm_database::Database::open(db_path).map_err(|e| e.to_string())?;
    let mut watches = Vec::new();
    for root in roots {
        // Watch before the first read, so a change made while it runs is not missed.
        let (api_root, subkey) = registry_api_root(root);
        let key = wm_windows_api::registry::open_for_notify(api_root, &subkey, root.view).map_err(|e| e.to_string())?;
        let event = Event::new().map_err(|e| e.to_string())?;
        if let Some(k) = &key {
            k.notify(&event).map_err(|e| e.to_string())?;
        }
        let started = Instant::now();
        wm_registry::sync(&mut db, root).map_err(|e| format!("{}: {e}", root.path))?;
        update(status, |s| {
            s.batches_applied += 1;
            s.last_latency_ms = Some(started.elapsed().as_millis() as u64);
        });
        watches.push((root.clone(), key, event, Instant::now()));
    }
    loop {
        let mut events: Vec<&Event> = watches.iter().map(|w| &w.2).collect();
        events.push(stop);
        let Some(index) = wait_any(&events, None).map_err(|e| e.to_string())? else { continue };
        if index == watches.len() {
            return Ok(());
        }
        let since = watches[index].3.elapsed();
        if since < min_interval && wait_any(&[stop], Some((min_interval - since).as_millis() as u32)).map_err(|e| e.to_string())?.is_some() {
            return Ok(());
        }
        let (root, key, event, last) = &mut watches[index];
        event.reset();
        let started = Instant::now();
        // Re-arm before reading, so a change during the read is not missed.
        if let Some(k) = key.as_ref() {
            k.notify(event).map_err(|e| e.to_string())?;
        }
        match wm_registry::sync(&mut db, root) {
            Ok(_) => update(status, |s| {
                s.batches_applied += 1;
                s.last_latency_ms = Some(started.elapsed().as_millis() as u64);
                s.last_change_unix_ms = Some(unix_ms());
            }),
            Err(e) => update(status, |s| s.last_error = Some(format!("{}: {e}", root.path))),
        }
        *last = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parents_of_notification_paths() {
        assert_eq!(parent_components(Path::new(r"a\b\c.txt")), ["a", "b"]);
        assert!(parent_components(Path::new("top.txt")).is_empty());
    }
}
