//! The registry monitor against a disposable key.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wm_core::RegistryPath;
use wm_database::Database;
use wm_monitor::RegistryMonitor;
use wm_registry::RegistryRoot;
use wm_windows_api::registry::{self, Root, Value, View};

#[test]
fn registry_changes_reach_the_index_within_a_second() {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let subkey = format!(r"Software\WindowsManagerTests\mon-{n}");
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = registry::delete_tree(Root::CurrentUser, &self.0, View::Native);
        }
    }
    let _cleanup = Cleanup(subkey.clone());
    registry::create(Root::CurrentUser, &subkey, View::Native).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("i.db");
    drop(Database::open(&db_path).unwrap());
    let root = RegistryRoot { path: RegistryPath::parse(&format!(r"HKCU\{subkey}")).unwrap(), view: View::Native };
    let monitor = RegistryMonitor::start(&db_path, vec![root], Duration::ZERO).unwrap();

    let count = |sql: &str| -> i64 {
        Database::open_read_only(&db_path).unwrap().connection().query_row(sql, [], |r| r.get(0)).unwrap()
    };
    let wait_for = |sql: &str| {
        let started = Instant::now();
        while count(sql) != 1 {
            assert!(started.elapsed() < Duration::from_secs(1), "timed out: {sql}");
            std::thread::sleep(Duration::from_millis(10));
        }
        started.elapsed()
    };
    wait_for("SELECT count(*) FROM registry_keys WHERE name LIKE 'mon-%'");
    let k = registry::create(Root::CurrentUser, &format!(r"{subkey}\Child"), View::Native).unwrap();
    k.set_value(&Value::string("Colour", "Teal")).unwrap();
    let t1 = wait_for("SELECT count(*) FROM registry_values WHERE searchable_data = 'Teal'");
    k.set_value(&Value::string("Colour", "Amber")).unwrap();
    let t2 = wait_for("SELECT count(*) FROM registry_values WHERE searchable_data = 'Amber'");
    drop(k);
    registry::delete_tree(Root::CurrentUser, &format!(r"{subkey}\Child"), View::Native).unwrap();
    let started = Instant::now();
    while count("SELECT count(*) FROM registry_keys WHERE name = 'Child'") != 0 {
        assert!(started.elapsed() < Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("registry latencies: {t1:?} {t2:?} {:?}", started.elapsed());
    assert_eq!(monitor.status().last_error, None);
}
