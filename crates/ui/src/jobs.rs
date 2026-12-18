//! Queues that keep database work, deletion and other slow work off the window's thread.
//!
//! Each queue is one thread with its own connection to the index. Jobs run one at a time, in
//! the order they were queued, so writes never wait on each other inside the window and never
//! hold the window up while SQLite waits for another writer (the indexing engine). A job hands
//! its result back to the window by posting it (`app::post`); the window never waits for a job.
//!
//! The index's integrity check runs here too, on its own thread, so the window appears at once
//! however large the index is. The queues that change the index wait behind a [`Gate`] until it
//! passes; if it fails they refuse every job, so the window never writes to a damaged index.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wm_database::Database;

/// What a job is given: the queue's connection, or why it could not be opened (the next job
/// tries again).
pub(crate) type Db<'a> = Result<&'a mut Database, &'a str>;

type Job = (u64, Box<dyn FnOnce(Db<'_>) + Send>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    ReadWrite,
    ReadOnly,
}

/// The outcome of the integrity check, which the queues that change the index wait for.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    outcome: Mutex<Option<Result<(), String>>>,
    settled: Condvar,
}

impl Gate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Records the outcome and wakes the waiting queues. The first outcome stands.
    pub(crate) fn settle(&self, outcome: Result<(), String>) {
        let mut o = self.outcome.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if o.is_none() {
            *o = Some(outcome);
            self.settled.notify_all();
        }
    }

    /// Waits for the outcome.
    fn wait(&self) -> Result<(), String> {
        let mut o = self.outcome.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(outcome) = o.as_ref() {
                return outcome.clone();
            }
            o = self.settled.wait(o).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// Settles the gate as failed if the check ends without an outcome (a panic), so the queues
/// never wait forever.
struct Unsettled(Arc<Gate>);

impl Drop for Unsettled {
    fn drop(&mut self) {
        self.0.settle(Err("The index's integrity check stopped before it finished.".into()));
    }
}

pub(crate) struct Queue {
    tx: Option<mpsc::Sender<Job>>,
    /// Jobs queued or running.
    waiting: Arc<AtomicUsize>,
    /// Number given to the next job.
    next: AtomicU64,
    /// Jobs numbered below this that have not started are dropped.
    cancel_below: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl Queue {
    /// Starts the queue's thread. The connection is opened by the first job that runs; with a
    /// `gate`, not before the gate has opened, and a gate that failed refuses every job.
    pub(crate) fn start(name: &str, index: PathBuf, access: Access, gate: Option<Arc<Gate>>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let cancel_below = Arc::new(AtomicU64::new(0));
        let (w, c) = (Arc::clone(&waiting), Arc::clone(&cancel_below));
        let thread = std::thread::Builder::new()
            .name(format!("wm-{name}"))
            .spawn(move || {
                let mut db: Option<Database> = None;
                for (number, job) in rx {
                    if number < c.load(Ordering::Acquire) {
                        drop(job);
                    } else if let Some(Err(why)) = gate.as_deref().map(Gate::wait) {
                        job(Err(&why));
                    } else {
                        let mut failure = String::new();
                        if db.is_none() {
                            let opened = match access {
                                Access::ReadWrite => Database::open(&index),
                                Access::ReadOnly => Database::open_read_only(&index),
                            };
                            match opened {
                                Ok(d) => db = Some(d),
                                Err(e) => failure = format!("The index {} could not be opened: {e}", index.display()),
                            }
                        }
                        match db.as_mut() {
                            Some(d) => job(Ok(d)),
                            None => job(Err(&failure)),
                        }
                    }
                    w.fetch_sub(1, Ordering::AcqRel);
                }
            })
            .ok();
        Self { tx: Some(tx), waiting, next: AtomicU64::new(0), cancel_below, thread }
    }

    /// Queues `job` behind the jobs already waiting.
    pub(crate) fn push(&self, job: impl FnOnce(Db<'_>) + Send + 'static) {
        let Some(tx) = &self.tx else { return };
        let number = self.next.fetch_add(1, Ordering::AcqRel);
        self.waiting.fetch_add(1, Ordering::AcqRel);
        if tx.send((number, Box::new(job))).is_err() {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Jobs queued or running.
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Acquire)
    }

    /// Drops the jobs still waiting; the one running finishes. Jobs queued afterwards run.
    pub(crate) fn cancel_waiting(&self) {
        self.cancel_below.fetch_max(self.next.load(Ordering::Acquire), Ordering::AcqRel);
    }

    /// Runs every job already queued, then ends the thread.
    pub(crate) fn finish(mut self) {
        self.close();
    }

    fn close(&mut self) {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.close();
    }
}

/// The window's queues.
pub(crate) struct Jobs {
    /// Small writes: activity log, settings, scope, favourites; starting and stopping indexing.
    pub writes: Queue,
    /// Reads that may take a while (index counts, the service's status) so the window never waits.
    pub reads: Queue,
    /// Deleting, restoring, uninstalling and reading the installed applications: one at a time.
    pub work: Queue,
}

impl Jobs {
    /// Starts the queues and checks the index (`PRAGMA quick_check`) in the background;
    /// `checked` gets the outcome and how long the check took. Reads start at once; the queues
    /// that change the index wait for the check to pass.
    pub(crate) fn start(index: &std::path::Path, checked: impl FnOnce(Result<Duration, String>) + Send + 'static) -> Self {
        let gate = Gate::new();
        let (g, path) = (Arc::clone(&gate), index.to_path_buf());
        let spawned = std::thread::Builder::new().name("wm-check".into()).spawn(move || {
            let unsettled = Unsettled(Arc::clone(&g));
            let began = Instant::now();
            let outcome = Database::open_read_only(&path)
                .and_then(|db| db.quick_check())
                .map(|()| began.elapsed())
                .map_err(|e| format!("The index database {} could not be opened: {e}", path.display()));
            g.settle(outcome.as_ref().map(|_| ()).map_err(String::clone));
            drop(unsettled);
            checked(outcome);
        });
        if let Err(e) = spawned {
            gate.settle(Err(format!("The index's integrity check could not start: {e}")));
        }
        Self {
            writes: Queue::start("writes", index.to_path_buf(), Access::ReadWrite, Some(Arc::clone(&gate))),
            reads: Queue::start("reads", index.to_path_buf(), Access::ReadOnly, None),
            work: Queue::start("work", index.to_path_buf(), Access::ReadWrite, Some(gate)),
        }
    }

    /// Lets the running operation finish, drops queued ones, and writes everything queued for
    /// writing. Used when the window closes.
    pub(crate) fn finish(self) {
        self.work.cancel_waiting();
        self.reads.cancel_waiting();
        self.work.finish();
        self.reads.finish();
        self.writes.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("index.db");
        let db = Database::open(&path).unwrap();
        db.connection().execute_batch("CREATE TABLE IF NOT EXISTS t (n INTEGER)").unwrap();
        path
    }

    #[test]
    fn jobs_run_in_order_on_one_thread_that_is_not_the_callers() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::start("test", index(dir.path()), Access::ReadWrite, None);
        let seen = Arc::new(Mutex::new(Vec::new()));
        for n in 0..50 {
            let s = Arc::clone(&seen);
            q.push(move |db| {
                db.unwrap().connection().execute("INSERT INTO t (n) VALUES (?1)", [n]).unwrap();
                s.lock().unwrap().push((n, std::thread::current().id()));
            });
        }
        q.finish();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.iter().map(|(n, _)| *n).collect::<Vec<_>>(), (0..50).collect::<Vec<_>>());
        assert!(seen.iter().all(|(_, t)| *t == seen[0].1));
        assert_ne!(seen[0].1, std::thread::current().id());
        let db = Database::open(&dir.path().join("index.db")).unwrap();
        let count: i64 = db.connection().query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 50);
    }

    #[test]
    fn push_returns_at_once_while_a_job_runs() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::start("test", index(dir.path()), Access::ReadWrite, None);
        let (release, wait) = mpsc::channel::<()>();
        q.push(move |_| {
            let _ = wait.recv();
        });
        let start = std::time::Instant::now();
        q.push(|_| {});
        assert!(start.elapsed() < Duration::from_millis(200));
        assert_eq!(q.waiting(), 2);
        release.send(()).unwrap();
        q.finish();
    }

    #[test]
    fn waiting_counts_queued_and_running_jobs_until_they_finish() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::start("test", index(dir.path()), Access::ReadWrite, None);
        let (release, wait) = mpsc::channel::<()>();
        let (ran, done) = mpsc::channel::<()>();
        q.push(move |_| {
            let _ = wait.recv();
            ran.send(()).unwrap();
        });
        assert_eq!(q.waiting(), 1);
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while q.waiting() != 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(q.waiting(), 0);
    }

    #[test]
    fn cancelling_drops_waiting_jobs_but_not_the_running_one_or_later_ones() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::start("test", index(dir.path()), Access::ReadWrite, None);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let (release, wait) = mpsc::channel::<()>();
        let (started, has_started) = mpsc::channel::<()>();
        let r = Arc::clone(&ran);
        q.push(move |_| {
            started.send(()).unwrap();
            let _ = wait.recv();
            r.lock().unwrap().push("running");
        });
        has_started.recv_timeout(Duration::from_secs(5)).unwrap();
        let r = Arc::clone(&ran);
        q.push(move |_| r.lock().unwrap().push("waiting"));
        q.cancel_waiting();
        release.send(()).unwrap();
        let r = Arc::clone(&ran);
        q.push(move |_| r.lock().unwrap().push("later"));
        q.finish();
        assert_eq!(*ran.lock().unwrap(), vec!["running", "later"]);
    }

    #[test]
    fn a_connection_that_cannot_be_opened_is_reported_and_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not yet").join("index.db");
        let q = Queue::start("test", missing.clone(), Access::ReadWrite, None);
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let t = tx.clone();
        q.push(move |db| t.send(db.map(|_| ()).map_err(str::to_owned)).unwrap());
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(first.is_err_and(|e| e.contains("could not be opened")));
        std::fs::create_dir(dir.path().join("not yet")).unwrap();
        q.push(move |db| tx.send(db.map(|_| ()).map_err(str::to_owned)).unwrap());
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().is_ok());
        q.finish();
    }

    #[test]
    fn a_read_only_queue_reads_but_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = index(dir.path());
        Database::open(&path).unwrap().connection().execute("INSERT INTO t (n) VALUES (7)", []).unwrap();
        let q = Queue::start("test", path, Access::ReadOnly, None);
        let out = Arc::new(Mutex::new(None));
        let o = Arc::clone(&out);
        q.push(move |db| {
            let db = db.unwrap();
            let n: i64 = db.connection().query_row("SELECT n FROM t", [], |r| r.get(0)).unwrap();
            let write = db.connection().execute("INSERT INTO t (n) VALUES (8)", []);
            *o.lock().unwrap() = Some((n, write.is_err()));
        });
        q.finish();
        assert_eq!(*out.lock().unwrap(), Some((7, true)));
    }

    #[test]
    fn dropping_the_queue_runs_what_was_queued() {
        let dir = tempfile::tempdir().unwrap();
        let path = index(dir.path());
        {
            let q = Queue::start("test", path.clone(), Access::ReadWrite, None);
            for n in 0..10 {
                q.push(move |db| {
                    db.unwrap().connection().execute("INSERT INTO t (n) VALUES (?1)", [n]).unwrap();
                });
            }
        }
        let count: i64 = Database::open(&path).unwrap().connection().query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 10);
    }

    fn count(path: &std::path::Path) -> i64 {
        Database::open_read_only(path).unwrap().connection().query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn a_gated_queue_waits_for_the_gate_and_an_ungated_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = index(dir.path());
        let gate = Gate::new();
        let gated = Queue::start("gated", path.clone(), Access::ReadWrite, Some(Arc::clone(&gate)));
        let free = Queue::start("free", path, Access::ReadOnly, None);
        let (tx, rx) = mpsc::channel();
        let t = tx.clone();
        gated.push(move |db| t.send(("gated", db.is_ok())).unwrap());
        free.push(move |db| tx.send(("free", db.is_ok())).unwrap());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), ("free", true));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the gated job waits for the gate");
        gate.settle(Ok(()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), ("gated", true));
    }

    #[test]
    fn a_closed_gate_refuses_every_job_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = index(dir.path());
        let gate = Gate::new();
        gate.settle(Err("the index failed its check".into()));
        gate.settle(Ok(()));
        let q = Queue::start("gated", path.clone(), Access::ReadWrite, Some(gate));
        let (tx, rx) = mpsc::channel();
        for n in 0..3 {
            let t = tx.clone();
            q.push(move |db| {
                let refused = match db {
                    Ok(d) => d.connection().execute("INSERT INTO t (n) VALUES (?1)", [n]).map(|_| String::new()).unwrap_or_default(),
                    Err(why) => why.to_owned(),
                };
                t.send(refused).unwrap();
            });
        }
        q.finish();
        let reasons: Vec<String> = rx.try_iter().collect();
        assert_eq!(reasons, vec!["the index failed its check".to_owned(); 3], "the first outcome stands");
        assert_eq!(count(&path), 0);
    }

    #[test]
    fn the_jobs_check_the_index_in_the_background_then_let_changes_through() {
        let dir = tempfile::tempdir().unwrap();
        let path = index(dir.path());
        let (tx, rx) = mpsc::channel();
        let jobs = Jobs::start(&path, move |outcome| tx.send(outcome).unwrap());
        jobs.writes.push(|db| {
            db.unwrap().connection().execute("INSERT INTO t (n) VALUES (1)", []).unwrap();
        });
        jobs.work.push(|db| {
            db.unwrap().connection().execute("INSERT INTO t (n) VALUES (2)", []).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap().is_ok());
        jobs.finish();
        assert_eq!(count(&path), 2);
    }

    #[test]
    fn a_damaged_index_is_reported_and_no_change_reaches_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = index(dir.path());
        // Overwrite the middle of the file (past the 100-byte header) with garbage.
        let mut bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() > 8192);
        bytes[4096..8192].fill(0xA5);
        std::fs::write(&path, &bytes).unwrap();
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let (tx, rx) = mpsc::channel();
        let jobs = Jobs::start(&path, move |outcome| tx.send(outcome).unwrap());
        let refused = Arc::new(Mutex::new(Vec::new()));
        for queue in [&jobs.writes, &jobs.work] {
            let r = Arc::clone(&refused);
            queue.push(move |db| {
                if let Err(why) = db {
                    r.lock().unwrap().push(why.to_owned());
                }
            });
        }
        let outcome = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let why = outcome.unwrap_err();
        assert!(why.contains(&path.display().to_string()), "{why}");
        jobs.finish();
        assert_eq!(*refused.lock().unwrap(), vec![why.clone(), why]);
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the damaged file is left as it was");
    }
}
