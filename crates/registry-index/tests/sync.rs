//! Registry indexing against a disposable key under HKCU\Software\WindowsManagerTests.

use std::time::{SystemTime, UNIX_EPOCH};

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
