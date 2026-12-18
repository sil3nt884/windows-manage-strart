//! Fair turns at the write lock: a long run of batches (a scan, a registry mirror) lets a
//! writer that waits in between, instead of taking the lock straight back after each commit.

use std::time::{Duration, Instant};

use wm_database::{Database, give_way};

#[test]
fn a_waiting_writer_gets_in_between_batches_of_a_long_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("i.db");
    let db = Database::open(&path).unwrap();
    db.connection().execute_batch("CREATE TABLE bulk (n INTEGER); CREATE TABLE small (n INTEGER);").unwrap();
    drop(db);

    let bulk_path = path.clone();
    let bulk = std::thread::spawn(move || {
        let db = Database::open(&bulk_path).unwrap();
        let c = db.connection();
        let end = Instant::now() + Duration::from_secs(4);
        while Instant::now() < end {
            c.execute_batch("BEGIN IMMEDIATE").unwrap();
            c.execute("INSERT INTO bulk (n) VALUES (1)", []).unwrap();
            // A batch holds the lock about as long as a scan batch does.
            std::thread::sleep(Duration::from_millis(100));
            c.execute_batch("COMMIT").unwrap();
            give_way();
        }
    });

    std::thread::sleep(Duration::from_millis(300));
    let db = Database::open(&path).unwrap();
    let mut worst = Duration::ZERO;
    for n in 0..8 {
        let t = Instant::now();
        db.connection().execute("INSERT INTO small (n) VALUES (?1)", [n]).unwrap();
        worst = worst.max(t.elapsed());
        std::thread::sleep(Duration::from_millis(50));
    }
    bulk.join().unwrap();
    // Without turns a waiting write loses every race for the lock and sits through the run.
    assert!(worst < Duration::from_millis(600), "a small write waited {worst:?}");
}

#[test]
fn a_writer_still_gives_up_when_the_lock_is_held_too_long() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("i.db");
    let holder = Database::open(&path).unwrap();
    holder.connection().execute_batch("CREATE TABLE t (n INTEGER); BEGIN IMMEDIATE; INSERT INTO t VALUES (1);").unwrap();
    let other = Database::open(&path).unwrap();
    let t = Instant::now();
    let r = other.connection().execute("INSERT INTO t VALUES (2)", []);
    let waited = t.elapsed();
    assert!(r.is_err(), "the write went through while the lock was held");
    assert!(waited >= Duration::from_millis(4900) && waited < Duration::from_secs(7), "gave up after {waited:?}");
    holder.connection().execute_batch("COMMIT").unwrap();
    // The next wait starts its own count.
    other.connection().execute("INSERT INTO t VALUES (3)", []).unwrap();
}
