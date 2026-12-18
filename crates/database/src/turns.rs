//! Fair turns at the index's write lock.
//!
//! SQLite lets one connection write at a time; a connection that finds the lock taken sleeps
//! and tries again. A long run of write batches (a scan, a registry mirror) commits often, but
//! takes the lock again at once, so a writer sleeping in between almost never gets it and
//! fails after the busy timeout. Here a waiting writer says so through a named event, shared
//! by the service and the application, and a long run that sees it after a commit pauses long
//! enough for the waiter's next try.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use wm_windows_api::event::Event;

/// How long a writer waits for the lock before giving up ("database is locked").
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Time between a waiting writer's tries.
const RETRY: Duration = Duration::from_millis(1);
/// A long run's pause for a waiting writer: more than one try of the waiter, even with the
/// default 15.6 ms system timer.
const PAUSE: Duration = Duration::from_millis(30);

/// SYSTEM, administrators and the creator. Shared by the service (SYSTEM) and the elevated
/// application; nothing else can make a long run pause.
const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)";

fn waiting() -> Option<&'static Event> {
    static EVENT: OnceLock<Option<Event>> = OnceLock::new();
    EVENT
        .get_or_init(|| {
            // Global needs SeCreateGlobalPrivilege (the service, an elevated application); a
            // process without it (tests) shares turns within its own session.
            Event::named(r"Global\WindowsManager.IndexWriteWaiting", SDDL)
                .or_else(|_| Event::named(r"Local\WindowsManager.IndexWriteWaiting", SDDL))
                .ok()
        })
        .as_ref()
}

thread_local! {
    static WAITING_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// SQLite's busy handler for every connection: retries for [`BUSY_TIMEOUT`], asking long runs
/// to give way meanwhile. `attempts` is 0 at the start of each wait.
pub(crate) fn busy(attempts: i32) -> bool {
    let now = Instant::now();
    let since = WAITING_SINCE.with(|s| {
        if attempts == 0 || s.get().is_none() {
            s.set(Some(now));
        }
        s.get().unwrap_or(now)
    });
    if now.duration_since(since) >= BUSY_TIMEOUT {
        WAITING_SINCE.with(|s| s.set(None));
        return false;
    }
    if attempts % 4 == 0
        && let Some(e) = waiting()
    {
        e.set();
    }
    std::thread::sleep(RETRY);
    true
}

/// Called by a long run of write batches after each commit: pauses if a writer is waiting.
pub fn give_way() {
    if let Some(e) = waiting()
        && e.is_set()
    {
        e.reset();
        std::thread::sleep(PAUSE);
    }
}
