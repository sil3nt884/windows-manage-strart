//! Setup's steps against a temporary folder and a disposable key under
//! `HKEY_CURRENT_USER\Software\WindowsManagerTests`. Nothing here touches Program Files,
//! HKEY_LOCAL_MACHINE, the service or the user's own Run key and Start menu.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use wm_setup::{Payload, Places, PROGRAMS, SETTINGS_FILE, SETUP_EXE};
use wm_windows_api::registry::{self, Root, View};

/// A disposable registry key, deleted when dropped.
struct TestKey(String);

impl TestKey {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        Self(format!(r"Software\WindowsManagerTests\Setup-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
    }
}

impl Drop for TestKey {
    fn drop(&mut self) {
        let _ = registry::delete_tree(Root::CurrentUser, &self.0, View::Native);
    }
}

fn places(dir: &Path, key: &TestKey) -> Places {
    Places {
        folder: dir.join("Program Files").join("Windows Manager"),
        registry: Root::CurrentUser,
        run_key: format!(r"{}\Run", key.0),
        uninstall_key: format!(r"{}\Uninstall\WindowsManager", key.0),
        shortcuts: dir.join("Programs"),
    }
}

fn payload(tag: &str) -> Payload {
    Payload::from_files(PROGRAMS.iter().map(|name| (*name, format!("{tag} {name}").into_bytes())).collect())
}

fn text(key: &registry::Key, name: &str) -> Option<String> {
    key.value(name).unwrap().and_then(|v| v.as_text())
}

#[test]
fn a_payload_needs_every_program() {
    let dir = tempfile::tempdir().unwrap();
    let missing = Payload::beside(dir.path()).unwrap_err();
    assert!(missing.contains(PROGRAMS[0]), "{missing}");
    for name in PROGRAMS {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    let found = Payload::beside(dir.path()).unwrap();
    assert_eq!(found.names(), PROGRAMS.to_vec());
}

#[test]
fn programs_are_put_in_place_and_replaced_by_a_newer_version() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::new();
    let p = places(dir.path(), &key);
    let setup = dir.path().join("downloaded-setup.exe");
    std::fs::write(&setup, b"setup").unwrap();
    payload("v1").put(&p.folder, &setup).unwrap();
    for name in PROGRAMS {
        assert_eq!(std::fs::read_to_string(p.folder.join(name)).unwrap(), format!("v1 {name}"));
    }
    assert_eq!(std::fs::read(p.folder.join(SETUP_EXE)).unwrap(), b"setup");

    // A running program is mapped into memory: it cannot be deleted, but it can be renamed, so
    // it is moved aside and reported for deletion at the next restart.
    let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    std::fs::write(p.folder.join(PROGRAMS[0]), &program).unwrap();
    let running = Mapped::new(&p.folder.join(PROGRAMS[0]));
    assert!(std::fs::remove_file(p.folder.join(PROGRAMS[0])).is_err(), "a mapped file cannot be deleted");
    let placed = payload("v2").put(&p.folder, &setup).unwrap();
    for name in PROGRAMS {
        assert_eq!(std::fs::read_to_string(p.folder.join(name)).unwrap(), format!("v2 {name}"));
    }
    assert_eq!(placed.left_behind, vec![p.folder.join(format!("{}.old1", PROGRAMS[0]))]);
    drop(running);
    assert_eq!(std::fs::read(&placed.left_behind[0]).unwrap(), program);
    let leftovers: Vec<_> = std::fs::read_dir(&p.folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(leftovers.iter().all(|n| !n.ends_with(".new")), "{leftovers:?}");
}

/// A program file mapped as an image, as Windows maps the file of a running program.
struct Mapped {
    view: windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    _mapping: windows::Win32::Foundation::HANDLE,
    _file: std::fs::File,
}

impl Mapped {
    fn new(path: &Path) -> Self {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, SEC_IMAGE};
        let file = std::fs::File::open(path).unwrap();
        // SAFETY: a read-only mapping of a file this test owns, unmapped and closed on drop.
        unsafe {
            let mapping = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY | SEC_IMAGE, 0, 0, None).unwrap();
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            assert!(!view.Value.is_null());
            Self { view, _mapping: mapping, _file: file }
        }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: the view and mapping made in `new`, released once.
        unsafe {
            let _ = windows::Win32::System::Memory::UnmapViewOfFile(self.view);
            let _ = windows::Win32::Foundation::CloseHandle(self._mapping);
        }
    }
}

#[test]
fn settings_are_brought_over_from_the_previous_folder_once() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (dir.path().join("old"), dir.path().join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    assert!(!wm_setup::bring_settings(&new, Some(&old)).unwrap(), "nothing to bring");
    std::fs::write(old.join(SETTINGS_FILE), "theme = dark\n").unwrap();
    assert!(wm_setup::bring_settings(&new, Some(&old)).unwrap());
    assert_eq!(std::fs::read_to_string(new.join(SETTINGS_FILE)).unwrap(), "theme = dark\n");
    std::fs::write(old.join(SETTINGS_FILE), "theme = light\n").unwrap();
    assert!(!wm_setup::bring_settings(&new, Some(&old)).unwrap(), "settings already there are kept");
    assert_eq!(std::fs::read_to_string(new.join(SETTINGS_FILE)).unwrap(), "theme = dark\n");
    assert!(!wm_setup::bring_settings(&new, Some(&new)).unwrap());
}

#[test]
fn registering_starts_the_menu_at_sign_in_and_lists_the_application_and_unregistering_undoes_it() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::new();
    let p = places(dir.path(), &key);
    let setup = dir.path().join("setup.exe");
    std::fs::write(&setup, b"setup").unwrap();
    payload("v1").put(&p.folder, &setup).unwrap();
    let _com = wm_windows_api::shell::ComApartment::initialise().unwrap();
    p.register("1.2.3").unwrap();

    let run = registry::open(Root::CurrentUser, &p.run_key, View::Native).unwrap().unwrap();
    let start = p.folder.join("windows-manager-start.exe");
    assert_eq!(text(&run, wm_setup::RUN_VALUE), Some(format!("\"{}\"", start.display())));

    let arp = registry::open(Root::CurrentUser, &p.uninstall_key, View::Native).unwrap().unwrap();
    assert_eq!(text(&arp, "DisplayName").as_deref(), Some("Windows Manager"));
    assert_eq!(text(&arp, "DisplayVersion").as_deref(), Some("1.2.3"));
    assert_eq!(text(&arp, "InstallLocation"), Some(p.folder.display().to_string()));
    let uninstall = text(&arp, "UninstallString").unwrap();
    assert_eq!(uninstall, format!("\"{}\" --uninstall", p.folder.join(SETUP_EXE).display()));

    let lnk = p.shortcuts.join("Windows Manager.lnk");
    let info = wm_windows_api::shell::read_shortcut(&lnk).unwrap();
    assert_eq!(info.target.as_deref(), Some(p.folder.join("windows-manager.exe").as_path()));

    p.unregister().unwrap();
    assert_eq!(registry::open(Root::CurrentUser, &p.uninstall_key, View::Native).unwrap().map(|_| ()), None);
    let run = registry::open(Root::CurrentUser, &p.run_key, View::Native).unwrap().unwrap();
    assert_eq!(text(&run, wm_setup::RUN_VALUE), None);
    assert!(!lnk.exists());
    p.unregister().unwrap();
}

#[test]
fn removing_the_programs_deletes_only_what_setup_put_there() {
    let dir = tempfile::tempdir().unwrap();
    let key = TestKey::new();
    let p = places(dir.path(), &key);
    let setup = dir.path().join("setup.exe");
    std::fs::write(&setup, b"setup").unwrap();
    payload("v1").put(&p.folder, &setup).unwrap();
    std::fs::write(p.folder.join(SETTINGS_FILE), "theme = dark\n").unwrap();
    std::fs::write(p.folder.join("notes.txt"), "mine").unwrap();
    let left = wm_setup::remove_programs(&p.folder).unwrap();
    assert!(left.is_empty(), "{left:?}");
    for name in PROGRAMS.iter().chain([&SETUP_EXE, &SETTINGS_FILE]) {
        assert!(!p.folder.join(name).exists(), "{name}");
    }
    assert_eq!(std::fs::read_to_string(p.folder.join("notes.txt")).unwrap(), "mine", "a file setup did not put there stays");
    std::fs::remove_file(p.folder.join("notes.txt")).unwrap();
    wm_setup::remove_programs(&p.folder).unwrap();
    assert!(!p.folder.exists(), "an empty folder is removed");
}

#[test]
fn the_folder_of_a_program_is_read_from_a_command_line() {
    assert_eq!(
        wm_setup::program_folder(r#""C:\Tools\Windows Manager\windows-manager-svc.exe" --service"#),
        Some(Path::new(r"C:\Tools\Windows Manager").to_path_buf())
    );
    assert_eq!(wm_setup::program_folder(r"C:\Tools\windows-manager-start.exe"), Some(Path::new(r"C:\Tools").to_path_buf()));
    assert_eq!(wm_setup::program_folder(""), None);
}
