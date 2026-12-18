//! Registry wrapper against a disposable key under HKCU\Software\WindowsManagerTests.

use std::time::{SystemTime, UNIX_EPOCH};

use wm_windows_api::event::{Event, wait_any};
use wm_windows_api::registry::{self, Root, Value, View, kind};

struct TestKey(String);

impl TestKey {
    fn new() -> Self {
        let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        Self(format!(r"Software\WindowsManagerTests\reg-{n}-{}", std::process::id()))
    }
}

impl Drop for TestKey {
    fn drop(&mut self) {
        let _ = registry::delete_tree(Root::CurrentUser, &self.0, View::Native);
    }
}

#[test]
fn create_read_enumerate_and_delete() {
    let t = TestKey::new();
    let key = registry::create(Root::CurrentUser, &t.0, View::Native).unwrap();
    key.set_value(&Value::string("DisplayName", "Contoso App")).unwrap();
    key.set_value(&Value::dword("EstimatedSize", 1234)).unwrap();
    key.set_value(&Value { name: "Blob".into(), kind: kind::BINARY, data: vec![1, 2, 3] }).unwrap();
    registry::create(Root::CurrentUser, &format!(r"{}\Child A", t.0), View::Native).unwrap();
    registry::create(Root::CurrentUser, &format!(r"{}\Child B", t.0), View::Native).unwrap();

    let read = registry::open(Root::CurrentUser, &t.0, View::Native).unwrap().unwrap();
    let mut names: Vec<String> = read.subkeys().unwrap().into_iter().map(|(n, ft)| {
        assert!(ft > 0);
        n
    }).collect();
    names.sort();
    assert_eq!(names, ["Child A", "Child B"]);
    let values = read.values().unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(read.value("DisplayName").unwrap().unwrap().as_text().as_deref(), Some("Contoso App"));
    assert_eq!(read.value("Missing").unwrap(), None);
    assert!(read.last_write_time().unwrap() > 0);

    assert!(key.delete_value("Blob").unwrap());
    assert!(!key.delete_value("Blob").unwrap());
    drop((key, read));
    assert!(registry::delete_tree(Root::CurrentUser, &t.0, View::Native).unwrap());
    assert!(registry::open(Root::CurrentUser, &t.0, View::Native).unwrap().is_none());
    assert!(!registry::delete_tree(Root::CurrentUser, &t.0, View::Native).unwrap());
}

#[test]
fn hive_roots_are_never_deleted() {
    assert!(registry::delete_tree(Root::CurrentUser, "", View::Native).is_err());
    assert!(registry::delete_tree(Root::CurrentUser, r"\", View::Native).is_err());
}

#[test]
fn notifications_fire_for_subtree_changes() {
    let t = TestKey::new();
    registry::create(Root::CurrentUser, &t.0, View::Native).unwrap();
    let watched = registry::open_for_notify(Root::CurrentUser, &t.0, View::Native).unwrap().unwrap();
    let event = Event::new().unwrap();
    watched.notify(&event).unwrap();
    assert_eq!(wait_any(&[&event], Some(50)).unwrap(), None);
    let child = registry::create(Root::CurrentUser, &format!(r"{}\Deep\Er", t.0), View::Native).unwrap();
    child.set_value(&Value::string("x", "y")).unwrap();
    assert_eq!(wait_any(&[&event], Some(5000)).unwrap(), Some(0));
}
