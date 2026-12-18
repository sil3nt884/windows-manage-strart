//! The indexing engine: brings the index up to date for the configured scope, then keeps it
//! current with monitors until stopped.
//!
//! Start-up per file-system target:
//! * never scanned → full scan;
//! * change journal available → no scan; the monitor replays the journal from its checkpoint
//!   (it falls back to a scan itself if the journal wrapped or was recreated);
//! * directory notifications only → a reconcile scan, because changes made while nothing was
//!   watching cannot be known any other way.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod ipc;
pub mod user_search;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};
use wm_core::Scope;
use wm_database::Database;
use wm_indexer::scanner::{ScanOptions, ScanProgress, ScanTarget, start_scan};
use wm_indexer::volumes::{folder_target, scan_targets, sync_volumes};
use wm_indexer::writer::IndexWriter;
use wm_monitor::{FileMode, FileMonitor, MonitorStatus, RegistryMonitor, journal_available};
use wm_registry::{RegistryRoot, roots_for_scope};
use wm_windows_api::registry::{self, Root, View};

/// One file-system target and how it is monitored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTarget {
    pub target: ScanTarget,
    /// `\\?\Volume{…}\`, used for the change journal.
    pub guid_path: String,
    pub mode: FileMode,
}

/// What the engine indexes and watches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub targets: Vec<PlannedTarget>,
    pub registry: Vec<RegistryRoot>,
    /// Minimum time between re-reads of one registry subtree.
    pub registry_interval: Duration,
    pub low_impact: bool,
    /// Answer the signed-in user's Start menu on [`user_search::PIPE_NAME`].
    pub user_search: bool,
}

fn journal_capable(fs: Option<&str>) -> bool {
    matches!(fs.map(str::to_ascii_uppercase).as_deref(), Some("NTFS" | "REFS"))
}

/// Builds the plan for a scope from the volumes Windows reports (and records them).
pub fn plan_for_scope(db: &mut Database, scope: &Scope) -> Result<Plan, String> {
    let infos = wm_windows_api::volume::enumerate_volumes().map_err(|e| e.to_string())?;
    let records = sync_volumes(db, &infos).map_err(|e| e.to_string())?;
    let targets: Vec<ScanTarget> = match scope {
        Scope::Folder(f) => vec![folder_target(&records, &f.folder)?],
        Scope::Computer => scan_targets(&records),
    };
    let planned = targets
        .into_iter()
        .map(|target| {
            let record = records.iter().find(|r| r.id == target.volume_id);
            let guid_path = record.map(|r| r.info.guid_path.clone()).unwrap_or_default();
            let fs = record.and_then(|r| r.info.filesystem.as_deref());
            let mode = if journal_capable(fs) && journal_available(&guid_path) { FileMode::Journal } else { FileMode::Notifications };
            PlannedTarget { target, guid_path, mode }
        })
        .collect();
    let (registry, registry_interval) = match scope {
        Scope::Folder(_) => (roots_for_scope(scope), Duration::ZERO),
        Scope::Computer => (roots_for_scope(scope), Duration::from_secs(30)),
    };
    Ok(Plan { targets: planned, registry, registry_interval, low_impact: false, user_search: true })
}

/// Creates the isolated test registry key if it does not exist yet (only ever the scope key).
pub fn ensure_scope_registry_key(scope: &Scope) -> Result<(), String> {
    if let Scope::Folder(f) = scope
        && f.registry_key.hive == wm_core::Hive::CurrentUser
    {
        registry::create(Root::CurrentUser, &f.registry_key.subkey(), View::Native).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineState {
    Starting,
    Scanning,
    Paused,
    Monitoring,
    Stopped,
    Failed(String),
}

impl EngineState {
    pub fn describe(&self) -> String {
        match self {
            Self::Starting => "Starting".into(),
            Self::Scanning => "Scanning".into(),
            Self::Paused => "Scan paused".into(),
            Self::Monitoring => "Up to date, watching for changes".into(),
            Self::Stopped => "Stopped".into(),
            Self::Failed(e) => format!("Failed: {e}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetStatus {
    pub display_root: String,
    pub mode: FileMode,
    pub monitor: MonitorStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineStatus {
    pub state: EngineState,
    pub scan: Option<ScanProgress>,
    pub last_scan: Option<String>,
    pub targets: Vec<TargetStatus>,
    pub registry: Option<MonitorStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Pause,
    Resume,
    /// Stops the running scan; it resumes on the next start or rescan.
    CancelScan,
    /// Full rescan of every target, then monitoring again.
    Rescan,
    Stop,
}

#[derive(Debug)]
pub struct Engine {
    control: Sender<Control>,
    status: Arc<Mutex<EngineStatus>>,
    thread: Option<JoinHandle<()>>,
    /// The Start menu's search pipe, if the plan asks for it.
    user_search: Option<(wm_windows_api::event::Event, JoinHandle<()>)>,
}

impl Engine {
    pub fn start(db_path: &Path, plan: Plan) -> Self {
        let (tx, rx) = unbounded();
        let status = Arc::new(Mutex::new(EngineStatus {
            state: EngineState::Starting,
            scan: None,
            last_scan: None,
            targets: Vec::new(),
            registry: None,
        }));
        let user_search = if plan.user_search { start_user_search(db_path) } else { None };
        let (db_path, st) = (db_path.to_path_buf(), Arc::clone(&status));
        let thread = std::thread::Builder::new()
            .name("wm-engine".into())
            .spawn(move || {
                let result = run(&db_path, &plan, &rx, &st);
                let mut s = st.lock().unwrap_or_else(PoisonError::into_inner);
                s.state = match result {
                    Ok(()) => EngineState::Stopped,
                    Err(e) => EngineState::Failed(e),
                };
            })
            .ok();
        Self { control: tx, status, thread, user_search }
    }

    pub fn control(&self, c: Control) {
        let _ = self.control.send(c);
    }

    pub fn status(&self) -> EngineStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let _ = self.control.send(Control::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some((stop, t)) = self.user_search.take() {
            stop.set();
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Serves the Start menu's search pipe on its own thread. If another engine already owns the
/// pipe name, this one simply does not serve it.
fn start_user_search(db_path: &Path) -> Option<(wm_windows_api::event::Event, JoinHandle<()>)> {
    let stop = wm_windows_api::event::Event::new().ok()?;
    let (s2, path) = (stop.clone(), db_path.to_path_buf());
    let thread = std::thread::Builder::new()
        .name("wm-user-search".into())
        .spawn(move || {
            let _ = user_search::serve(user_search::PIPE_NAME, user_search::PIPE_SDDL, &s2, &path);
        })
        .ok()?;
    Some((stop, thread))
}

fn set(status: &Arc<Mutex<EngineStatus>>, f: impl FnOnce(&mut EngineStatus)) {
    f(&mut status.lock().unwrap_or_else(PoisonError::into_inner));
}

enum ScanEnd {
    Done,
    Stop,
}

/// Runs a scan of `targets`, applying control requests. A cancelled scan is left resumable.
fn scan(db_path: &Path, targets: Vec<ScanTarget>, plan: &Plan, rx: &Receiver<Control>, status: &Arc<Mutex<EngineStatus>>) -> Result<ScanEnd, String> {
    if targets.is_empty() {
        return Ok(ScanEnd::Done);
    }
    set(status, |s| s.state = EngineState::Scanning);
    let pace = if plan.low_impact { Duration::from_millis(2) } else { Duration::ZERO };
    let options = ScanOptions { pace, ..ScanOptions::default() };
    let handle = start_scan(db_path, targets, options).map_err(|e| e.to_string())?;
    let mut stop = false;
    while !handle.is_finished() {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Control::Pause) => {
                handle.pause();
                set(status, |s| s.state = EngineState::Paused);
            }
            Ok(Control::Resume) => {
                handle.resume();
                set(status, |s| s.state = EngineState::Scanning);
            }
            Ok(Control::CancelScan) => handle.interrupt(),
            Ok(Control::Stop) => {
                handle.interrupt();
                stop = true;
            }
            Ok(Control::Rescan) | Err(_) => {}
        }
        let p = handle.progress();
        set(status, |s| s.scan = Some(p));
    }
    let summary = handle.wait().map_err(|e| e.to_string())?;
    let text = summary
        .jobs
        .iter()
        .map(|j| format!("{}: {:?}, {} entries, {} issues", j.display_root, j.end, j.entries, j.issues))
        .collect::<Vec<_>>()
        .join("; ");
    set(status, |s| {
        s.last_scan = Some(text);
        s.scan = None;
    });
    Ok(if stop { ScanEnd::Stop } else { ScanEnd::Done })
}

fn run(db_path: &Path, plan: &Plan, rx: &Receiver<Control>, status: &Arc<Mutex<EngineStatus>>) -> Result<(), String> {
    let mut force_full = false;
    loop {
        // 1. Start collecting changes first, so nothing that changes during the scan is lost.
        let release = wm_windows_api::event::Event::new().map_err(|e| e.to_string())?;
        let monitors: Vec<(PlannedTarget, FileMonitor)> = plan
            .targets
            .iter()
            .map(|p| FileMonitor::start(db_path, p.target.clone(), p.guid_path.clone(), p.mode, release.clone()).map(|m| (p.clone(), m)))
            .collect::<Result<_, _>>()?;

        // 2. Bring the index up to date.
        let needs_scan: Vec<ScanTarget> = {
            let writer = IndexWriter::open(db_path).map_err(|e| e.to_string())?;
            let mut v = Vec::new();
            for p in &plan.targets {
                let scanned = writer
                    .completed_scan_start(p.target.volume_id, &p.target.root_path)
                    .map_err(|e| e.to_string())?
                    .is_some();
                if force_full || !scanned || p.mode == FileMode::Notifications {
                    v.push(p.target.clone());
                }
            }
            v
        };
        if let ScanEnd::Stop = scan(db_path, needs_scan, plan, rx, status)? {
            return Ok(());
        }

        // 3. Apply what changed meanwhile, then keep watching.
        release.set();
        let registry = if plan.registry.is_empty() {
            None
        } else {
            Some(RegistryMonitor::start(db_path, plan.registry.clone(), plan.registry_interval)?)
        };
        loop {
            set(status, |s| {
                s.state = EngineState::Monitoring;
                s.targets = monitors
                    .iter()
                    .map(|(p, m)| TargetStatus { display_root: p.target.display_root.clone(), mode: p.mode, monitor: m.status() })
                    .collect();
                s.registry = registry.as_ref().map(RegistryMonitor::status);
            });
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Control::Stop) => return Ok(()),
                Ok(Control::Rescan) => {
                    force_full = true;
                    break;
                }
                _ => {}
            }
        }
        drop(monitors);
        drop(registry);
    }
}

/// Where the index lives for a data directory.
pub fn index_path(data_dir: &Path) -> PathBuf {
    data_dir.join(wm_indexer::store::INDEX_FILE_NAME)
}

/// Runs the engine for the scope saved in the index, serving the control pipe, until `stop`
/// is set. Used by the Windows service and by `--console run`.
pub fn host(index_path: &Path, stop: &wm_windows_api::event::Event) -> Result<(), String> {
    let mut db = Database::open(index_path).map_err(|e| e.to_string())?;
    // windows-manager.ini beside the service wins over the saved choice, as for the window.
    if let Some(path) = wm_core::config::default_path()
        && let Some(file) = wm_core::config::read(&path)?
    {
        wm_core::config::apply(&mut db, &file.scope_request(), index_path.parent())?;
    }
    let scope = wm_core::settings::load_scope(&db)?
        .ok_or("No scope is configured yet. Start Windows Manager once and choose the folder to work in.")?;
    ensure_scope_registry_key(&scope)?;
    let plan = plan_for_scope(&mut db, &scope)?;
    let _ = wm_core::settings::log(&db, "service", wm_core::settings::Level::Info, &format!("Engine started: {}", scope.describe()));
    drop(db);
    let engine = Engine::start(index_path, plan);
    let pipe_result = std::thread::scope(|s| {
        let server = s.spawn(|| ipc::serve(ipc::PIPE_NAME, ipc::PIPE_SDDL, stop, || engine.status(), |c| engine.control(c)));
        server.join().map_err(|_| "the control pipe thread panicked".to_owned())?.map_err(|e| e.to_string())
    });
    engine.stop();
    pipe_result
}
