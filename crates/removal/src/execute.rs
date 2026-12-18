//! Carrying out an approved plan: every target is validated again just before it is touched;
//! files go to quarantine, registry data is backed up before deletion, and everything is
//! recorded for history and restore.

use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use wm_core::{PathGuard, RegistryGuard, TaskGuard};
use wm_database::{Database, DatabaseError};
use wm_windows_api::manage;
use wm_windows_api::registry::{self, View};
use wm_windows_api::tasks::{TaskScheduler, action_program};

use crate::apps_json as json;
use crate::backup::{self, Backup};
use crate::model::{Action, Mode, Plan, TargetKind};
use crate::planner::{parse_registry_target, within};

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Why an item could not be removed, and what may resolve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Open in another program (sharing violation or lock).
    InUse { lockers: Vec<manage::Locker> },
    /// Windows denied access (permissions or ownership).
    AccessDenied,
    /// The guard refused the target when it was checked again.
    Refused(String),
    /// The target no longer exists (counts as done).
    Gone,
    Other(String),
}

impl Problem {
    pub fn describe(&self) -> String {
        match self {
            Self::InUse { lockers } if lockers.is_empty() => "in use by another program (Restart Manager could not name it)".into(),
            Self::InUse { lockers } => format!(
                "in use by {}",
                lockers
                    .iter()
                    .map(|l| format!("{} (pid {}{}{})", l.name, l.pid, l.service.as_ref().map(|s| format!(", service {s}")).unwrap_or_default(), if l.critical { ", critical" } else { "" }))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::AccessDenied => "access denied (permissions or ownership)".into(),
            Self::Refused(r) => format!("refused: {r}"),
            Self::Gone => "already gone".into(),
            Self::Other(e) => e.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemOutcome {
    pub item_id: i64,
    pub kind: TargetKind,
    pub target: String,
    pub done: bool,
    pub problem: Option<Problem>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub job_id: i64,
    pub items: Vec<ItemOutcome>,
    pub restart_required: bool,
}

impl Report {
    pub fn status(&self) -> &'static str {
        let done = self.items.iter().filter(|i| i.done).count();
        if self.restart_required {
            "restart_pending"
        } else if done == self.items.len() {
            "completed"
        } else if done == 0 {
            "failed"
        } else {
            "partial"
        }
    }
}

/// What the executor needs.
#[derive(Debug)]
pub struct Executor<'a> {
    pub paths: &'a PathGuard,
    pub registry: &'a RegistryGuard,
    /// Admin-only folder for quarantined files and registry backups.
    pub quarantine_root: PathBuf,
}

/// Stores the plan (all items, with what was approved) and returns the job id.
pub fn save_plan(db: &mut Database, plan: &Plan) -> Result<i64, DatabaseError> {
    let now = now_ms();
    db.write(|tx| {
        let job: i64 = tx.query_row(
            "INSERT INTO removal_jobs (application_id, application_name, mode, strategy, status, created_ms, approved_ms)
             VALUES (?1, ?2, ?3, ?4, 'approved', ?5, ?5) RETURNING id",
            params![plan.application_id, plan.application_name, plan.mode.as_str(), plan.strategy.as_str(), now],
            |r| r.get(0),
        )?;
        for item in &plan.items {
            let approved = item.selected && item.action != Action::Skip;
            tx.execute(
                "INSERT INTO removal_items (job_id, target_kind, target, confidence, action, approved, status, evidence, size_bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    job,
                    item.kind.as_str(),
                    item.target,
                    item.confidence.as_str(),
                    item.action.as_str(),
                    approved,
                    if approved { "pending" } else { "skipped" },
                    json::string_array(&item.evidence.iter().cloned().chain(item.note.clone()).collect::<Vec<_>>()),
                    item.size.map(|s| s as i64)
                ],
            )?;
        }
        Ok(job)
    })
}

fn classify(e: &std::io::Error, path: &Path) -> Problem {
    match e.raw_os_error() {
        Some(2 | 3) => Problem::Gone,
        Some(32 | 33) => Problem::InUse { lockers: lockers_below(path) },
        Some(5) => {
            // Deleting a file that is open with delete sharing also reports access denied.
            let l = lockers_below(path);
            if l.is_empty() { Problem::AccessDenied } else { Problem::InUse { lockers: l } }
        }
        _ => Problem::Other(e.to_string()),
    }
}

/// Programs holding files at or below `path` open (up to 500 files examined).
pub fn lockers_below(path: &Path) -> Vec<manage::Locker> {
    let mut files = Vec::new();
    if path.is_dir() {
        let mut stack = vec![path.to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() && !ft.is_symlink() {
                    stack.push(e.path());
                } else if ft.is_file() {
                    files.push(e.path());
                }
                if files.len() >= 500 {
                    break;
                }
            }
        }
    } else {
        files.push(path.to_path_buf());
    }
    let refs: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
    if refs.is_empty() {
        return Vec::new();
    }
    let mut l = manage::lockers(&refs).unwrap_or_default();
    l.sort_by_key(|x| x.pid);
    l.dedup_by_key(|x| x.pid);
    l
}

fn copy_tree(from: &Path, to: &Path, skipped: &mut Vec<String>) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() || is_reparse(from) {
        skipped.push(from.display().to_string());
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()), skipped)?;
        }
    } else {
        std::fs::copy(from, to)?;
    }
    Ok(())
}

fn is_reparse(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & 0x400 != 0)
}

fn record_recovery(db: &mut Database, item_id: i64, kind: &str, original: &str, backup_path: Option<&str>, metadata: &str, restorable: bool) -> Result<(), DatabaseError> {
    let now = now_ms();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO recovery_entries (removal_item_id, kind, original_path, backup_path, metadata, is_restorable, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![item_id, kind, original, backup_path, metadata, restorable, now],
        )?;
        Ok(())
    })
}

fn set_item(db: &mut Database, item_id: i64, status: &str, code: Option<i32>) -> Result<(), DatabaseError> {
    db.write(|tx| {
        tx.execute("UPDATE removal_items SET status = ?2, error_code = ?3 WHERE id = ?1", params![item_id, status, code])?;
        Ok(())
    })
}

impl Executor<'_> {
    fn quarantine_dir(&self, job: i64, item: i64) -> PathBuf {
        self.quarantine_root.join(format!("job-{job}")).join(format!("item-{item}"))
    }

    /// Runs every approved, pending item of a job.
    pub fn run(&self, db: &mut Database, job_id: i64) -> Result<Report, DatabaseError> {
        let mode = Mode::parse(&db.connection().query_row("SELECT mode FROM removal_jobs WHERE id = ?1", [job_id], |r| r.get::<_, String>(0))?)
            .unwrap_or(Mode::Standard);
        db.write(|tx| {
            tx.execute("UPDATE removal_jobs SET status = 'running' WHERE id = ?1", [job_id])?;
            Ok(())
        })?;
        let mut rows: Vec<(i64, TargetKind, String, Action)> = db
            .connection()
            .prepare("SELECT id, target_kind, target, action FROM removal_items WHERE job_id = ?1 AND approved = 1 AND status = 'pending'")?
            .query_map([job_id], |r| {
                Ok((
                    r.get(0)?,
                    TargetKind::parse(&r.get::<_, String>(1)?).unwrap_or(TargetKind::File),
                    r.get(2)?,
                    Action::parse(&r.get::<_, String>(3)?).unwrap_or(Action::Skip),
                ))
            })?
            .collect::<Result<_, _>>()?;
        rows.sort_by_key(|(_, k, t, _)| (k.order(), std::cmp::Reverse(t.len())));
        let mut items = Vec::new();
        for (id, kind, target, action) in rows {
            let outcome = self.run_item(db, job_id, id, kind, &target, action, mode)?;
            items.push(outcome);
        }
        let report = Report { job_id, items, restart_required: false };
        self.finish(db, job_id)?;
        Ok(report)
    }

    fn finish(&self, db: &mut Database, job_id: i64) -> Result<(), DatabaseError> {
        let now = now_ms();
        db.write(|tx| {
            let (total, done, failed, restart): (i64, i64, i64, i64) = tx.query_row(
                "SELECT count(*), sum(status IN ('done', 'restored')), sum(status = 'failed'), sum(status = 'restart_pending')
                 FROM removal_items WHERE job_id = ?1 AND approved = 1",
                [job_id],
                |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get::<_, Option<i64>>(2)?.unwrap_or(0), r.get::<_, Option<i64>>(3)?.unwrap_or(0))),
            )?;
            let status = if restart > 0 {
                "restart_pending"
            } else if done == total {
                "completed"
            } else if failed == total {
                "failed"
            } else {
                "partial"
            };
            tx.execute(
                "UPDATE removal_jobs SET status = ?2, restart_required = ?3, finished_ms = ?4 WHERE id = ?1",
                params![job_id, status, restart > 0, now],
            )?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn run_item(&self, db: &mut Database, job: i64, id: i64, kind: TargetKind, target: &str, action: Action, mode: Mode) -> Result<ItemOutcome, DatabaseError> {
        let mut out = ItemOutcome { item_id: id, kind, target: target.to_owned(), done: false, problem: None, message: String::new() };
        let result: Result<String, Problem> = match (kind, action) {
            (TargetKind::File | TargetKind::Directory | TargetKind::Shortcut, Action::Quarantine) => self.quarantine(db, job, id, target),
            (TargetKind::RegistryKey, Action::Delete) => self.delete_key(db, job, id, target),
            (TargetKind::RegistryValue, Action::Delete) => self.delete_value(db, job, id, target),
            (TargetKind::ScheduledTask, Action::Delete) => self.delete_task(db, job, id, target),
            (TargetKind::Process, Action::Stop) => self.stop_process(db, id, target, mode),
            (TargetKind::Service, Action::Stop) => {
                if mode.allows_services() {
                    wm_windows_api::service::stop(target).map(|()| format!("stopped the service {target} (not removed)")).map_err(|e| Problem::Other(e.to_string()))
                } else {
                    Err(Problem::Refused("stopping services needs Advanced or Force mode".into()))
                }
            }
            _ => Err(Problem::Refused("this action does not apply to this item".into())),
        };
        match result {
            Ok(msg) => {
                set_item(db, id, "done", None)?;
                out.done = true;
                out.message = msg;
            }
            Err(Problem::Gone) => {
                set_item(db, id, "done", None)?;
                out.done = true;
                out.message = "already gone".into();
            }
            Err(p) => {
                let code = match &p {
                    Problem::InUse { .. } => Some(32),
                    Problem::AccessDenied => Some(5),
                    _ => None,
                };
                set_item(db, id, "failed", code)?;
                out.message = p.describe();
                out.problem = Some(p);
            }
        }
        Ok(out)
    }

    fn quarantine(&self, db: &mut Database, job: i64, id: i64, target: &str) -> Result<String, Problem> {
        let path = PathBuf::from(target);
        if std::fs::symlink_metadata(&path).is_err() {
            return Err(Problem::Gone);
        }
        // Validate again now: scope, protected locations, and links that changed since planning.
        let checked = self.paths.check(&path).map_err(|r| Problem::Refused(r.to_string()))?;
        let original = wm_windows_api::fs::strip_verbatim(&checked.final_path);
        let link_itself = checked.info.is_reparse_point();
        let dest_dir = self.quarantine_dir(job, id);
        std::fs::create_dir_all(&dest_dir).map_err(|e| Problem::Other(format!("cannot create the quarantine folder: {e}")))?;
        let name = original.file_name().map(|n| n.to_os_string()).unwrap_or_else(|| "item".into());
        let dest = dest_dir.join(&name);
        let size = crate::planner::indexed_size_fs(&original);
        let metadata = format!(
            "{{\"is_directory\":{},\"is_link\":{},\"bytes\":{}}}",
            checked.info.is_directory(),
            link_itself,
            size
        );
        match std::fs::rename(&original, &dest) {
            Ok(()) => {
                record_recovery(db, id, "file_quarantine", &original.to_string_lossy(), Some(&dest.to_string_lossy()), &metadata, true)
                    .map_err(|e| Problem::Other(e.to_string()))?;
                Ok(format!("moved to quarantine ({})", human(size)))
            }
            Err(e) if e.raw_os_error() == Some(17) => {
                // Another volume: copy, then remove the original.
                let mut skipped = Vec::new();
                copy_tree(&original, &dest, &mut skipped).map_err(|e| Problem::Other(format!("copying to quarantine failed: {e}")))?;
                if !skipped.is_empty() {
                    let _ = std::fs::remove_dir_all(&dest_dir);
                    return Err(Problem::Refused(format!(
                        "it contains links ({}) that cannot be quarantined across volumes",
                        skipped.join(", ")
                    )));
                }
                let removed = if checked.info.is_directory() && !link_itself { std::fs::remove_dir_all(&original) } else { std::fs::remove_file(&original) };
                match removed {
                    Ok(()) => {
                        record_recovery(db, id, "file_quarantine", &original.to_string_lossy(), Some(&dest.to_string_lossy()), &metadata, true)
                            .map_err(|e| Problem::Other(e.to_string()))?;
                        Ok(format!("copied to quarantine and removed ({})", human(size)))
                    }
                    Err(e) => {
                        let _ = std::fs::remove_dir_all(&dest_dir);
                        Err(classify(&e, &original))
                    }
                }
            }
            Err(e) => {
                let _ = std::fs::remove_dir(&dest_dir);
                Err(classify(&e, &original))
            }
        }
    }

    fn delete_key(&self, db: &mut Database, job: i64, id: i64, target: &str) -> Result<String, Problem> {
        let (path, view) = parse_registry_target(target).map_err(Problem::Refused)?;
        self.registry.check(&path, true).map_err(|r| Problem::Refused(r.to_string()))?;
        let Some(b) = backup::capture_key(&path, view).map_err(|e| Problem::Other(e.to_string()))? else { return Err(Problem::Gone) };
        let file = self.write_backup(job, id, &b)?;
        record_recovery(db, id, "registry_backup", target, Some(&file.to_string_lossy()), "{\"scope\":\"key\"}", true)
            .map_err(|e| Problem::Other(e.to_string()))?;
        match registry::delete_tree(backup::api_root(path.hive), &path.subkey(), view) {
            Ok(_) => Ok(format!("deleted after a backup ({} keys)", b.keys.len())),
            Err(e) if e.win32_code() == Some(5) => Err(Problem::AccessDenied),
            Err(e) => Err(Problem::Other(e.to_string())),
        }
    }

    fn delete_value(&self, db: &mut Database, job: i64, id: i64, target: &str) -> Result<String, Problem> {
        let (key_text, value) = target.rsplit_once(" [value: ").and_then(|(k, v)| Some((k, v.strip_suffix(']')?))).ok_or(Problem::Refused("malformed value target".into()))?;
        let (path, view) = parse_registry_target(key_text).map_err(Problem::Refused)?;
        self.registry.check(&path, false).map_err(|r| Problem::Refused(r.to_string()))?;
        let Some(b) = backup::capture_value(&path, value, view).map_err(|e| Problem::Other(e.to_string()))? else { return Err(Problem::Gone) };
        let file = self.write_backup(job, id, &b)?;
        record_recovery(db, id, "registry_backup", key_text, Some(&file.to_string_lossy()), "{\"scope\":\"value\"}", true)
            .map_err(|e| Problem::Other(e.to_string()))?;
        let k = registry::open_writable(backup::api_root(path.hive), &path.subkey(), view).map_err(|e| Problem::Other(e.to_string()))?.ok_or(Problem::Gone)?;
        k.delete_value(value).map_err(|e| Problem::Other(e.to_string()))?;
        Ok("value deleted after a backup".into())
    }

    /// The task guard for this executor's scope: the registry guard is isolated exactly when
    /// the scope is a folder.
    fn task_guard(&self) -> TaskGuard {
        TaskGuard::isolated(self.registry.scope_key().is_some())
    }

    fn delete_task(&self, db: &mut Database, job: i64, id: i64, target: &str) -> Result<String, Problem> {
        let ts = TaskScheduler::connect().map_err(|e| Problem::Other(e.to_string()))?;
        let Some(task) = ts.task(target).map_err(|e| Problem::Other(e.to_string()))? else { return Err(Problem::Gone) };
        // Validate again now: what the task starts may have changed since planning.
        let programs: Vec<PathBuf> = task.actions.iter().map(action_program).collect();
        self.task_guard().check(target, &programs, self.paths).map_err(|r| Problem::Refused(r.to_string()))?;
        let xml = ts.definition_xml(target).map_err(|e| Problem::Other(e.to_string()))?.ok_or(Problem::Gone)?;
        // A task that stores a password cannot be registered again without it.
        let restorable = !xml.contains("<LogonType>Password</LogonType>");
        let dir = self.quarantine_dir(job, id);
        std::fs::create_dir_all(&dir).map_err(|e| Problem::Other(e.to_string()))?;
        let file = dir.join("task.xml");
        std::fs::write(&file, &xml).map_err(|e| Problem::Other(format!("the task definition could not be saved: {e}")))?;
        let metadata = format!("{{\"enabled\":{}}}", task.enabled);
        record_recovery(db, id, "task_definition", target, Some(&file.to_string_lossy()), &metadata, restorable).map_err(|e| Problem::Other(e.to_string()))?;
        match ts.delete(target) {
            Ok(true) if restorable => Ok("deleted after saving its definition".into()),
            Ok(true) => Ok("deleted (it stores a password, so it cannot be restored automatically)".into()),
            Ok(false) => Err(Problem::Gone),
            Err(e) if e.win32_code() == Some(5) => Err(Problem::AccessDenied),
            Err(e) => Err(Problem::Other(e.to_string())),
        }
    }

    fn write_backup(&self, job: i64, id: i64, b: &Backup) -> Result<PathBuf, Problem> {
        let dir = self.quarantine_dir(job, id);
        std::fs::create_dir_all(&dir).map_err(|e| Problem::Other(e.to_string()))?;
        let file = dir.join("registry.wmreg");
        std::fs::write(&file, b.serialize()).map_err(|e| Problem::Other(format!("the backup could not be written: {e}")))?;
        Ok(file)
    }

    fn stop_process(&self, db: &mut Database, id: i64, target: &str, mode: Mode) -> Result<String, Problem> {
        let pid: u32 = target.parse().map_err(|_| Problem::Refused("not a process id".into()))?;
        let Some(image) = manage::image_path(pid) else { return Err(Problem::Gone) };
        // The process must still be the application's (ids are reused).
        let expected: Option<String> = db
            .connection()
            .query_row("SELECT evidence FROM removal_items WHERE id = ?1", [id], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        if !expected.as_deref().is_some_and(|e| e.to_lowercase().contains(&image.to_string_lossy().to_lowercase().replace('\\', "\\\\"))) {
            return Err(Problem::Refused(format!("process {pid} is now {} — not the planned program", image.display())));
        }
        self.paths.check(&image).map_err(|r| Problem::Refused(r.to_string()))?;
        let _ = manage::request_graceful_shutdown(&[image.as_path()]);
        std::thread::sleep(std::time::Duration::from_millis(500));
        if manage::image_path(pid).is_none() {
            return Ok("closed".into());
        }
        if mode.allows_termination() {
            manage::terminate(pid).map_err(|e| Problem::Other(e.to_string()))?;
            return Ok("ended (Force mode)".into());
        }
        Err(Problem::Other("the program did not close; Force mode can end it".into()))
    }

    /// Retries a failed item as it is (after the user closed the program holding it).
    pub fn retry(&self, db: &mut Database, item_id: i64) -> Result<ItemOutcome, DatabaseError> {
        let (job, kind, target, action, mode) = self.item(db, item_id)?;
        set_item(db, item_id, "pending", None)?;
        let r = self.run_item(db, job, item_id, kind, &target, action, mode)?;
        self.finish(db, job)?;
        Ok(r)
    }

    /// Resolution step 4–5: asks the programs holding a failed item to close, then retries.
    pub fn close_lockers_and_retry(&self, db: &mut Database, item_id: i64) -> Result<ItemOutcome, DatabaseError> {
        let (job, kind, target, action, mode) = self.item(db, item_id)?;
        let path = PathBuf::from(&target);
        let lockers = lockers_below(&path);
        let refs: Vec<PathBuf> = vec![path.clone()];
        if lockers.iter().any(|l| l.critical) {
            return Ok(self.failed(item_id, kind, &target, Problem::Refused("a critical system process holds it".into())));
        }
        if lockers.iter().any(|l| l.pid == std::process::id()) {
            return Ok(self.failed(item_id, kind, &target, Problem::Refused("Windows Manager itself holds it open".into())));
        }
        let _ = manage::request_graceful_shutdown(&refs.iter().map(PathBuf::as_path).collect::<Vec<_>>());
        set_item(db, item_id, "pending", None)?;
        let r = self.run_item(db, job, item_id, kind, &target, action, mode)?;
        self.finish(db, job)?;
        Ok(r)
    }

    /// Resolution step 6 (Force mode, approved): ends eligible application processes holding
    /// the item — never critical ones, and only programs that are themselves within what may be
    /// changed — then retries.
    pub fn end_lockers_and_retry(&self, db: &mut Database, item_id: i64) -> Result<ItemOutcome, DatabaseError> {
        let (job, kind, target, action, mode) = self.item(db, item_id)?;
        if !mode.allows_termination() {
            return Ok(self.failed(item_id, kind, &target, Problem::Refused("ending programs needs Force mode".into())));
        }
        for l in lockers_below(Path::new(&target)) {
            let eligible = !l.critical
                && l.service.is_none()
                && l.pid != std::process::id()
                && manage::image_path(l.pid).is_some_and(|img| self.paths.check(&img).is_ok());
            if !eligible {
                return Ok(self.failed(item_id, kind, &target, Problem::Refused(format!("{} (pid {}) is not an application program inside what may be changed", l.name, l.pid))));
            }
            if let Err(e) = manage::terminate(l.pid) {
                return Ok(self.failed(item_id, kind, &target, Problem::Other(e.to_string())));
            }
        }
        set_item(db, item_id, "pending", None)?;
        let r = self.run_item(db, job, item_id, kind, &target, action, mode)?;
        self.finish(db, job)?;
        Ok(r)
    }

    /// Resolution step 3 (Advanced/Force, approved): takes ownership and grants
    /// administrators full control, saving the previous owner and permissions, then retries.
    pub fn take_ownership_and_retry(&self, db: &mut Database, item_id: i64) -> Result<ItemOutcome, DatabaseError> {
        use wm_windows_api::privilege::{Privilege, PrivilegeGuard};
        let (job, kind, target, action, mode) = self.item(db, item_id)?;
        if !mode.allows_ownership_changes() {
            return Ok(self.failed(item_id, kind, &target, Problem::Refused("ownership changes need Advanced or Force mode".into())));
        }
        let path = PathBuf::from(&target);
        if let Err(r) = self.paths.check(&path) {
            return Ok(self.failed(item_id, kind, &target, Problem::Refused(r.to_string())));
        }
        let _own = PrivilegeGuard::enable(Privilege::TakeOwnership);
        let _restore = PrivilegeGuard::enable(Privilege::Restore);
        let previous = match manage::security_sddl(&path) {
            Ok(s) => s,
            Err(e) => return Ok(self.failed(item_id, kind, &target, Problem::Other(e.to_string()))),
        };
        if let Err(e) = record_recovery(db, item_id, "security_descriptor", &target, None, &format!("{{\"sddl\":{}}}", json::string(&previous)), true) {
            return Ok(self.failed(item_id, kind, &target, Problem::Other(e.to_string())));
        }
        if let Err(e) = manage::set_security_sddl(&path, "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)") {
            return Ok(self.failed(item_id, kind, &target, Problem::Other(e.to_string())));
        }
        set_item(db, item_id, "pending", None)?;
        let r = self.run_item(db, job, item_id, kind, &target, action, mode)?;
        self.finish(db, job)?;
        Ok(r)
    }

    /// Resolution step 8 (Advanced/Force): schedules deletion at restart. Not restorable.
    pub fn delete_at_restart(&self, db: &mut Database, item_id: i64) -> Result<ItemOutcome, DatabaseError> {
        let (job, kind, target, _, mode) = self.item(db, item_id)?;
        if !mode.allows_delete_on_restart() {
            return Ok(self.failed(item_id, kind, &target, Problem::Refused("deletion at restart needs Advanced or Force mode".into())));
        }
        let path = PathBuf::from(&target);
        if let Err(r) = self.paths.check(&path) {
            return Ok(self.failed(item_id, kind, &target, Problem::Refused(r.to_string())));
        }
        // Children first, then their folders (MoveFileEx removes only empty folders).
        let mut all = Vec::new();
        let mut stack = vec![path.clone()];
        while let Some(p) = stack.pop() {
            all.push(p.clone());
            if p.is_dir() && !is_reparse(&p)
                && let Ok(rd) = std::fs::read_dir(&p)
            {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        }
        all.reverse();
        for p in &all {
            if let Err(e) = manage::delete_on_restart(p) {
                return Ok(self.failed(item_id, kind, &target, Problem::Other(e.to_string())));
            }
        }
        set_item(db, item_id, "restart_pending", None)?;
        self.finish(db, job)?;
        Ok(ItemOutcome { item_id, kind, target, done: false, problem: None, message: "will be deleted when Windows restarts (cannot be restored)".into() })
    }

    fn failed(&self, item_id: i64, kind: TargetKind, target: &str, p: Problem) -> ItemOutcome {
        ItemOutcome { item_id, kind, target: target.to_owned(), done: false, message: p.describe(), problem: Some(p) }
    }

    fn item(&self, db: &Database, item_id: i64) -> Result<(i64, TargetKind, String, Action, Mode), DatabaseError> {
        Ok(db.connection().query_row(
            "SELECT i.job_id, i.target_kind, i.target, i.action, j.mode FROM removal_items i JOIN removal_jobs j ON j.id = i.job_id WHERE i.id = ?1",
            [item_id],
            |r| {
                Ok((
                    r.get(0)?,
                    TargetKind::parse(&r.get::<_, String>(1)?).unwrap_or(TargetKind::File),
                    r.get(2)?,
                    Action::parse(&r.get::<_, String>(3)?).unwrap_or(Action::Skip),
                    Mode::parse(&r.get::<_, String>(4)?).unwrap_or(Mode::Standard),
                ))
            },
        )?)
    }

    /// Restores one removed item from its recovery entries.
    pub fn restore(&self, db: &mut Database, item_id: i64) -> Result<String, String> {
        let entries: Vec<(i64, String, String, Option<String>, String, bool)> = db
            .connection()
            .prepare("SELECT id, kind, original_path, backup_path, metadata, is_restorable FROM recovery_entries WHERE removal_item_id = ?1 AND restored_ms IS NULL ORDER BY id DESC")
            .and_then(|mut s| s.query_map([item_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect())
            .map_err(|e| e.to_string())?;
        if entries.is_empty() {
            return Err("nothing to restore for this item".into());
        }
        let mut done = Vec::new();
        for (rid, kind, original, backup_path, metadata, restorable) in entries {
            if !restorable {
                return Err("this item cannot be restored".into());
            }
            match kind.as_str() {
                "file_quarantine" => {
                    let from = PathBuf::from(backup_path.ok_or("the quarantine copy is missing")?);
                    let to = PathBuf::from(&original);
                    if std::fs::symlink_metadata(&to).is_ok() {
                        return Err(format!("{original} exists again; restore would overwrite it"));
                    }
                    if let Some(parent) = to.parent() {
                        self.paths.check(parent).map_err(|r| format!("cannot restore into {}: {r}", parent.display()))?;
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    if std::fs::rename(&from, &to).is_err() {
                        let mut skipped = Vec::new();
                        copy_tree(&from, &to, &mut skipped).map_err(|e| e.to_string())?;
                        let _ = if from.is_dir() { std::fs::remove_dir_all(&from) } else { std::fs::remove_file(&from) };
                    }
                    done.push(format!("restored {original}"));
                }
                "registry_backup" => {
                    let text = std::fs::read_to_string(backup_path.ok_or("the backup is missing")?).map_err(|e| e.to_string())?;
                    let b = Backup::parse(&text)?;
                    let (path, view) = parse_registry_target(&original)?;
                    self.registry.check(&path, false).map_err(|r| r.to_string())?;
                    let n = backup::restore(&path, view, &b).map_err(|e| e.to_string())?;
                    done.push(format!("restored {n} registry values under {original}"));
                }
                "task_definition" => {
                    let xml = std::fs::read_to_string(backup_path.ok_or("the saved task definition is missing")?).map_err(|e| e.to_string())?;
                    self.task_guard().check(&original, &[], self.paths).map_err(|r| r.to_string())?;
                    let ts = TaskScheduler::connect().map_err(|e| e.to_string())?;
                    if ts.task(&original).map_err(|e| e.to_string())?.is_some() {
                        return Err(format!("the task {original} exists again; restore would overwrite it"));
                    }
                    ts.register(&original, &xml).map_err(|e| e.to_string())?;
                    done.push(format!("registered the task {original} again"));
                }
                "security_descriptor" => {
                    let sddl = metadata.split("\"sddl\":\"").nth(1).and_then(|s| s.strip_suffix("\"}")).ok_or("the saved permissions are damaged")?;
                    let path = PathBuf::from(&original);
                    if path.exists() {
                        manage::set_security_sddl(&path, &sddl.replace("\\\\", "\\")).map_err(|e| e.to_string())?;
                        done.push("restored owner and permissions".into());
                    }
                }
                _ => return Err(format!("unknown recovery kind {kind}")),
            }
            let now = now_ms();
            db.write(|tx| {
                tx.execute("UPDATE recovery_entries SET restored_ms = ?2 WHERE id = ?1", params![rid, now])?;
                tx.execute("UPDATE removal_items SET status = 'restored' WHERE id = ?1", [item_id])?;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        }
        Ok(done.join("; "))
    }
}

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{bytes} bytes") } else { format!("{v:.1} {}", UNITS[u]) }
}

/// One entry of the removal history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryItem {
    pub item_id: i64,
    pub job_id: i64,
    pub application: String,
    pub mode: String,
    pub strategy: String,
    pub when_ms: i64,
    pub kind: String,
    pub target: String,
    pub status: String,
    pub restorable: bool,
}

pub fn history(conn: &rusqlite::Connection, limit: usize) -> rusqlite::Result<Vec<HistoryItem>> {
    conn.prepare(
        "SELECT i.id, j.id, j.application_name, j.mode, j.strategy, j.created_ms, i.target_kind, i.target, i.status,
                EXISTS (SELECT 1 FROM recovery_entries r WHERE r.removal_item_id = i.id AND r.is_restorable = 1 AND r.restored_ms IS NULL)
         FROM removal_items i JOIN removal_jobs j ON j.id = i.job_id
         WHERE i.approved = 1 ORDER BY j.id DESC, i.id LIMIT ?1",
    )?
    .query_map([limit as i64], |r| {
        Ok(HistoryItem {
            item_id: r.get(0)?,
            job_id: r.get(1)?,
            application: r.get(2)?,
            mode: r.get(3)?,
            strategy: r.get(4)?,
            when_ms: r.get(5)?,
            kind: r.get(6)?,
            target: r.get(7)?,
            status: r.get(8)?,
            restorable: r.get(9)?,
        })
    })?
    .collect()
}

pub fn is_within(inner: &Path, outer: &Path) -> bool {
    within(inner, outer)
}

pub fn view_label(v: View) -> &'static str {
    if v == View::Wow32 { "32-bit" } else { "64-bit" }
}
