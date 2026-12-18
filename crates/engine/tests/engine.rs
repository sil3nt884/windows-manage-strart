//! The engine on a temporary folder target: initial scan, monitoring, rescan, stop and restart.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::params;
use wm_core::RegistryPath;
use wm_database::Database;
use wm_engine::{Control, Engine, EngineState, Plan, PlannedTarget};
use wm_indexer::scanner::ScanTarget;
use wm_monitor::FileMode;
use wm_registry::RegistryRoot;
use wm_windows_api::registry::{self, Root, Value, View};
use wm_windows_api::volume::DeviceKind;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db_path: PathBuf,
    plan: Plan,
    subkey: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = registry::delete_tree(Root::CurrentUser, &self.subkey, View::Native);
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("seed.txt"), b"seed").unwrap();
    let db_path = dir.path().join("index.sqlite3");
    let volume_id: i64 = Database::open(&db_path)
        .unwrap()
        .connection()
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms) VALUES (?1, 'NTFS', 0, 0) RETURNING id",
            params![format!("fixture:{}", root.display())],
            |r| r.get(0),
        )
        .unwrap();
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let subkey = format!(r"Software\WindowsManagerTests\eng-{n}");
    registry::create(Root::CurrentUser, &subkey, View::Native).unwrap();
    let plan = Plan {
        targets: vec![PlannedTarget {
            target: ScanTarget {
                volume_id,
                root_path: wm_windows_api::fs::verbatim(&root).to_string_lossy().into_owned(),
                display_root: root.to_string_lossy().into_owned(),
                physical_disk: Some(0),
                device_kind: DeviceKind::Ssd,
            },
            guid_path: String::new(),
            mode: FileMode::Notifications,
        }],
        registry: vec![RegistryRoot { path: RegistryPath::parse(&format!(r"HKCU\{subkey}")).unwrap(), view: View::Native }],
        registry_interval: Duration::ZERO,
        low_impact: false,
        user_search: false,
    };
    Fixture { _dir: dir, root, db_path, plan, subkey }
}

fn count(f: &Fixture, sql: &str) -> i64 {
    Database::open_read_only(&f.db_path).unwrap().connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn wait_until(what: &str, limit: Duration, mut ok: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ok() {
        assert!(started.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn scans_then_keeps_files_and_registry_current() {
    let f = fixture();
    let engine = Engine::start(&f.db_path, f.plan.clone());
    wait_until("monitoring", Duration::from_secs(10), || engine.status().state == EngineState::Monitoring);
    assert_eq!(count(&f, "SELECT count(*) FROM filesystem_entries WHERE name = 'seed.txt'"), 1);
    assert!(engine.status().last_scan.unwrap().contains("Completed"));

    std::fs::write(f.root.join("sub").join("live.txt"), b"x").unwrap();
    wait_until("file change", Duration::from_secs(1), || count(&f, "SELECT count(*) FROM filesystem_entries WHERE name = 'live.txt'") == 1);

    let k = registry::open_writable(Root::CurrentUser, &f.subkey, View::Native).unwrap().unwrap();
    k.set_value(&Value::string("Probe", "engine-probe")).unwrap();
    wait_until("registry change", Duration::from_secs(1), || {
        count(&f, "SELECT count(*) FROM registry_values WHERE searchable_data = 'engine-probe'") == 1
    });

    let s = engine.status();
    assert_eq!(s.targets.len(), 1);
    assert!(s.targets[0].monitor.running);
    assert!(s.registry.unwrap().running);

    engine.control(Control::Rescan);
    wait_until("rescan", Duration::from_secs(10), || {
        let s = engine.status();
        s.state == EngineState::Monitoring && count(&f, "SELECT count(*) FROM scan_jobs WHERE kind = 'filesystem' AND status = 'completed'") >= 2
    });
    engine.stop();
}

#[test]
fn changes_made_while_stopped_are_picked_up_at_the_next_start() {
    let f = fixture();
    let engine = Engine::start(&f.db_path, f.plan.clone());
    wait_until("monitoring", Duration::from_secs(10), || engine.status().state == EngineState::Monitoring);
    engine.stop();
    std::fs::remove_file(f.root.join("sub").join("seed.txt")).unwrap();
    std::fs::write(f.root.join("offline.txt"), b"y").unwrap();
    let engine = Engine::start(&f.db_path, f.plan.clone());
    wait_until("monitoring again", Duration::from_secs(10), || engine.status().state == EngineState::Monitoring);
    assert_eq!(count(&f, "SELECT count(*) FROM filesystem_entries WHERE name = 'seed.txt'"), 0);
    assert_eq!(count(&f, "SELECT count(*) FROM filesystem_entries WHERE name = 'offline.txt'"), 1);
}
