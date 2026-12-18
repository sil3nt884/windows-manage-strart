//! ReadDirectoryChangesW wrapper against a temporary folder.

use std::time::{Duration, Instant};

use wm_windows_api::event::Event;
use wm_windows_api::watch::{ChangeAction, DirectoryWatcher, WatchEvent};

fn collect_until(watcher: &mut DirectoryWatcher, stop: &Event, want: impl Fn(&[wm_windows_api::watch::Change]) -> bool) -> Vec<wm_windows_api::watch::Change> {
    let mut all = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match watcher.wait(stop).unwrap() {
            WatchEvent::Changes(c) => all.extend(c),
            WatchEvent::Overflow => panic!("unexpected overflow"),
            WatchEvent::Stopped => break,
        }
        if want(&all) {
            break;
        }
    }
    all
}

#[test]
fn reports_creates_renames_and_deletes_in_the_subtree() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    let mut watcher = DirectoryWatcher::open(tmp.path()).unwrap();
    let stop = Event::new().unwrap();
    let root = tmp.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(root.join("sub").join("a.txt"), b"1").unwrap();
        std::fs::rename(root.join("sub").join("a.txt"), root.join("sub").join("b.txt")).unwrap();
        std::fs::remove_file(root.join("sub").join("b.txt")).unwrap();
    });
    let changes = collect_until(&mut watcher, &stop, |c| c.iter().any(|x| x.action == ChangeAction::Removed));
    writer.join().unwrap();
    let has = |a: ChangeAction, name: &str| changes.iter().any(|c| c.action == a && c.relative == *name);
    assert!(has(ChangeAction::Added, r"sub\a.txt"), "{changes:?}");
    assert!(has(ChangeAction::RenamedFrom, r"sub\a.txt"), "{changes:?}");
    assert!(has(ChangeAction::RenamedTo, r"sub\b.txt"), "{changes:?}");
    assert!(has(ChangeAction::Removed, r"sub\b.txt"), "{changes:?}");
}

#[test]
fn stop_ends_a_wait_promptly() {
    let tmp = tempfile::tempdir().unwrap();
    let mut watcher = DirectoryWatcher::open(tmp.path()).unwrap();
    let stop = Event::new().unwrap();
    let s = stop.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        s.set();
    });
    let started = Instant::now();
    assert_eq!(watcher.wait(&stop).unwrap(), WatchEvent::Stopped);
    assert!(started.elapsed() < Duration::from_secs(2));
    t.join().unwrap();
}
