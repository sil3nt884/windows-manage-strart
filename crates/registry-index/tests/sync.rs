//! Registry indexing against a disposable key under HKCU\Software\WindowsManagerTests.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wm_core::RegistryPath;
use wm_database::Database;
use wm_registry::{RegistryRoot, sync};
use wm_windows_api::registry::{self, Root, Value, View, kind};

struct Fixture {
    _dir: tempfile::TempDir,
    db: Database,
    subkey: String,
    root: RegistryRoot,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = registry::delete_tree(Root::CurrentUser, &self.subkey, View::Native);
    }
}

fn fixture() -> Fixture {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let subkey = format!(r"Software\WindowsManagerTests\idx-{n}-{}", std::process::id());
    let k = registry::create(Root::CurrentUser, &subkey, View::Native).unwrap();
    k.set_value(&Value::string("DisplayName", "Contoso Widget")).unwrap();
    k.set_value(&Value::string("ApiToken", "do-not-store")).unwrap();
    k.set_value(&Value { name: "Blob".into(), kind: kind::BINARY, data: vec![9; 16] }).unwrap();
    let c = registry::create(Root::CurrentUser, &format!(r"{subkey}\Settings"), View::Native).unwrap();
    c.set_value(&Value::dword("Level", 7)).unwrap();
    registry::create(Root::CurrentUser, &format!(r"{subkey}\Settings\Deep"), View::Native).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("i.db")).unwrap();
    let root = RegistryRoot { path: RegistryPath::parse(&format!(r"HKCU\{subkey}")).unwrap(), view: View::Native };
    Fixture { _dir: dir, db, subkey, root }
}

fn q(db: &Database, sql: &str) -> i64 {
    db.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn indexes_keys_and_values_with_the_policy() {
    let mut f = fixture();
    let stats = sync(&mut f.db, &f.root).unwrap();
    assert_eq!(stats.keys, 3, "{stats:?}");
    assert_eq!(stats.values, 4);
    assert!(!stats.root_missing);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_values WHERE searchable_data = 'Contoso Widget'"), 1);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_values WHERE searchable_data = '7'"), 1);
    // The token and the binary blob keep name, type and size only.
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_values WHERE name = 'ApiToken' AND is_protected = 1 AND searchable_data IS NULL"), 1);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_values WHERE name = 'Blob' AND is_protected = 1 AND data_size = 16"), 1);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_values WHERE searchable_data LIKE '%do-not-store%'"), 0);
    // HKCU is stored under HKU with the user's SID.
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_keys WHERE parent_id IS NULL AND hive = 'HKU' AND user_sid LIKE 'S-1-5-%'"), 1);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_keys WHERE name = 'Deep' AND path_folded LIKE 'software\\windowsmanagertests\\idx-%\\settings\\deep'"), 1);
}

#[test]
fn resync_applies_changes_and_rereads_only_changed_keys() {
    let mut f = fixture();
    sync(&mut f.db, &f.root).unwrap();
    let unchanged = sync(&mut f.db, &f.root).unwrap();
    assert_eq!(unchanged.keys_reread, 0, "{unchanged:?}");

    registry::delete_tree(Root::CurrentUser, &format!(r"{}\Settings\Deep", f.subkey), View::Native).unwrap();
    let k = registry::open_writable(Root::CurrentUser, &format!(r"{}\Settings", f.subkey), View::Native).unwrap().unwrap();
    k.set_value(&Value::string("Theme", "Dark")).unwrap();
    registry::create(Root::CurrentUser, &format!(r"{}\NewKey", f.subkey), View::Native).unwrap();

    let changed = sync(&mut f.db, &f.root).unwrap();
    assert_eq!(changed.removed_keys, 1, "{changed:?}");
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_keys WHERE name = 'Deep'"), 0);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_keys WHERE name = 'NewKey'"), 1);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_values WHERE searchable_data = 'Dark'"), 1);
}

#[test]
fn a_deleted_root_is_removed_from_the_index() {
    let mut f = fixture();
    sync(&mut f.db, &f.root).unwrap();
    registry::delete_tree(Root::CurrentUser, &f.subkey, View::Native).unwrap();
    let stats = sync(&mut f.db, &f.root).unwrap();
    assert!(stats.root_missing);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_values"), 0);
    assert_eq!(q(&f.db, "SELECT count(*) FROM registry_keys WHERE name LIKE 'idx-%'"), 0);
}

fn data_version(db: &Database) -> i64 {
    db.connection().pragma_query_value(None, "data_version", |r| r.get(0)).unwrap()
}

#[test]
fn an_unchanged_resync_writes_nothing_and_needs_no_write_lock() {
    let mut f = fixture();
    sync(&mut f.db, &f.root).unwrap();
    // Another connection holds the write lock for the whole resync.
    let holder = Database::open(&f._dir.path().join("i.db")).unwrap();
    holder.connection().execute_batch("BEGIN IMMEDIATE").unwrap();
    let before = data_version(&holder);
    let t = Instant::now();
    let stats = sync(&mut f.db, &f.root).unwrap();
    assert!(t.elapsed() < Duration::from_secs(1), "the resync waited {:?} for the lock", t.elapsed());
    assert_eq!(stats.keys, 3, "{stats:?}");
    assert_eq!(stats.keys_reread, 0, "{stats:?}");
    holder.connection().execute_batch("COMMIT").unwrap();
    assert_eq!(data_version(&holder), before, "an unchanged registry was written again");
}

#[test]
fn a_long_mirror_lets_another_writer_in() {
    let mut f = fixture();
    for i in 0..6000 {
        let k = registry::create(Root::CurrentUser, &format!(r"{}\Many\K{i:04}", f.subkey), View::Native).unwrap();
        k.set_value(&Value::string("DisplayName", &format!("Item {i}"))).unwrap();
        k.set_value(&Value::dword("Size", i)).unwrap();
    }
    let path = f._dir.path().join("i.db");
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let d = done.clone();
    let other = std::thread::spawn(move || {
        let db = Database::open(&path).unwrap();
        db.connection().execute_batch("CREATE TABLE IF NOT EXISTS probe (n INTEGER)").unwrap();
        let mut worst = Duration::ZERO;
        while !d.load(std::sync::atomic::Ordering::Relaxed) {
            let t = Instant::now();
            db.connection().execute("INSERT INTO probe (n) VALUES (1)", []).unwrap();
            worst = worst.max(t.elapsed());
            std::thread::sleep(Duration::from_millis(20));
        }
        worst
    });
    std::thread::sleep(Duration::from_millis(100));
    let t = Instant::now();
    let stats = sync(&mut f.db, &f.root).unwrap();
    let took = t.elapsed();
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst = other.join().unwrap();
    assert!(stats.keys > 6000, "{stats:?}");
    assert!(took > Duration::from_millis(500), "the mirror took only {took:?}: too short to show anything");
    assert!(worst < Duration::from_millis(300), "another write waited {worst:?} during a {took:?} mirror");
}
