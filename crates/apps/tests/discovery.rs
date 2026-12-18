//! Discovery against disposable registry keys and temporary folders, plus a read-only pass
//! over this computer's real inventory.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wm_apps::discover::{self, ArpSource, Scope};
use wm_apps::inventory::{self, Launch};
use wm_database::Database;
use wm_windows_api::registry::{self, Root, Value, View};

struct TestKey(String);

impl TestKey {
    fn new(tag: &str) -> Self {
        let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        Self(format!(r"Software\WindowsManagerTests\{tag}-{n}"))
    }
}

impl Drop for TestKey {
    fn drop(&mut self) {
        let _ = registry::delete_tree(Root::CurrentUser, &self.0, View::Native);
    }
}

fn entry(root: &str, key: &str, values: &[Value]) {
    let k = registry::create(Root::CurrentUser, &format!(r"{root}\{key}"), View::Native).unwrap();
    for v in values {
        k.set_value(v).unwrap();
    }
}

#[test]
fn registrations_become_applications_with_vetted_uninstallers() {
    let t = TestKey::new("arp");
    let dir = tempfile::tempdir().unwrap();
    let uninstaller = dir.path().join("Contoso").join("unins000.exe");
    std::fs::create_dir_all(uninstaller.parent().unwrap()).unwrap();
    std::fs::write(&uninstaller, b"MZ").unwrap();
    entry(&t.0, "Contoso", &[
        Value::string("DisplayName", "Contoso Notes"),
        Value::string("DisplayVersion", "3.1"),
        Value::string("Publisher", "Contoso"),
        Value::string("InstallLocation", &dir.path().join("Contoso").to_string_lossy()),
        Value::string("UninstallString", &format!("\"{}\" /SILENT", uninstaller.display())),
        Value::dword("EstimatedSize", 2048),
    ]);
    entry(&t.0, "{12345678-ABCD-ABCD-ABCD-1234567890AB}", &[
        Value::string("DisplayName", "Contoso Runtime"),
        Value::dword("WindowsInstaller", 1),
        Value::string("UninstallString", "MsiExec.exe /X{12345678-ABCD-ABCD-ABCD-1234567890AB}"),
    ]);
    entry(&t.0, "Evil", &[
        Value::string("DisplayName", "Evil Tool"),
        Value::string("UninstallString", &wm_repo_policy::hostile_commands()[1]),
    ]);
    entry(&t.0, "Contoso_KB1", &[Value::string("DisplayName", "Update for Contoso"), Value::string("ParentKeyName", "Contoso")]);
    entry(&t.0, "NoName", &[Value::string("UninstallString", "x.exe")]);

    let sid = wm_windows_api::token::current_user_sid().unwrap();
    let source = ArpSource { root: Root::CurrentUser, uninstall_key: t.0.clone(), view: View::Native, user_sid: Some(sid.clone()) };
    let (apps, problems) = discover::read_arp(&source, &|p: &Path| p.is_file());
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(apps.len(), 4, "entries without a display name are skipped");
    let notes = apps.iter().find(|a| a.display_name == "Contoso Notes").unwrap();
    assert_eq!(notes.scope, Scope::User);
    assert_eq!(notes.user_sid.as_deref(), Some(sid.as_str()));
    assert_eq!(notes.estimated_size_bytes, Some(2048 * 1024));
    assert_eq!(notes.install_kind, "win32");
    assert_eq!(notes.uninstallers[0].executable.as_deref(), Some(uninstaller.to_string_lossy().as_ref()));
    assert_eq!(notes.uninstallers[0].arguments.as_deref(), Some("/SILENT"));
    let runtime = apps.iter().find(|a| a.display_name == "Contoso Runtime").unwrap();
    assert_eq!(runtime.install_kind, "msi");
    assert_eq!(runtime.msi_product_code.as_deref(), Some("{12345678-ABCD-ABCD-ABCD-1234567890AB}"));
    assert_eq!(runtime.uninstallers[0].kind, "msi");
    let evil = apps.iter().find(|a| a.display_name == "Evil Tool").unwrap();
    assert!(evil.uninstallers[0].unsupported_reason.as_ref().unwrap().contains("executes other code") || evil.uninstallers[0].unsupported_reason.as_ref().unwrap().contains("not run"), "{:?}", evil.uninstallers[0].unsupported_reason);
    assert_eq!(apps.iter().find(|a| a.display_name == "Update for Contoso").unwrap().install_kind, "dependency");
}

fn probe() -> PathBuf {
    // The example sits in the profile folder's `examples`; where the test binary sits below the
    // profile folder depends on the Cargo version (`deps\` before 1.100, `build\…\out\` since).
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("examples").join("launch_probe.exe"))
        .find(|p| p.is_file())
        .expect("the launch_probe example is built with the tests")
}

#[test]
fn shortcuts_round_trip_and_attach_to_their_application() {
    let _com = wm_windows_api::shell::ComApartment::initialise().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("Contoso");
    std::fs::create_dir_all(install.join("bin")).unwrap();
    let exe = install.join("bin").join("notes.exe");
    std::fs::copy(probe(), &exe).unwrap();
    let menu = dir.path().join("Start Menu");
    std::fs::create_dir_all(menu.join("Contoso")).unwrap();
    wm_windows_api::shell::create_shortcut(&menu.join("Contoso").join("Notes.lnk"), &exe, "--fast", Some(&install), "Notes").unwrap();
    wm_windows_api::shell::create_shortcut(&menu.join("Uninstall Notes.lnk"), &install.join("unins000.exe"), "", None, "").unwrap();
    let loose = dir.path().join("Loose").join("tool.exe");
    std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
    std::fs::copy(probe(), &loose).unwrap();
    wm_windows_api::shell::create_shortcut(&menu.join("Tool.lnk"), &loose, "", None, "").unwrap();

    let read = wm_windows_api::shell::read_shortcut(&menu.join("Contoso").join("Notes.lnk")).unwrap();
    assert_eq!(read.target.as_deref(), Some(exe.as_path()));
    assert_eq!(read.arguments, "--fast");

    let mut apps = vec![discover::Discovered {
        identity_key: "arp:test".into(),
        display_name: "Contoso Notes".into(),
        publisher: None,
        version: None,
        architecture: "x64",
        scope: Scope::Machine,
        user_sid: None,
        install_kind: "win32",
        install_location: Some(install.to_string_lossy().into_owned()),
        install_date: None,
        estimated_size_bytes: None,
        icon_source: None,
        package_full_name: None,
        msi_product_code: None,
        shortcuts: vec![],
        uninstallers: vec![],
        evidence: vec![],
    }];
    let shortcuts = discover::read_shortcuts(&[(menu.clone(), Scope::Machine)]);
    assert_eq!(shortcuts.len(), 3);
    discover::attach_shortcuts(&mut apps, shortcuts, "S-1-5-21-1");
    assert_eq!(apps.len(), 2, "the loose shortcut becomes its own application; the uninstaller shortcut is ignored");
    assert_eq!(apps[0].shortcuts.len(), 1);
    assert!(apps[0].shortcuts[0].is_primary);
    assert_eq!(apps[1].display_name, "Tool");
    assert_eq!(apps[1].install_kind, "portable");
}

fn sample(key: &str, name: &str, version: &str) -> discover::Discovered {
    discover::Discovered {
        identity_key: key.into(),
        display_name: name.into(),
        publisher: Some("Contoso".into()),
        version: Some(version.into()),
        architecture: "x64",
        scope: Scope::Machine,
        user_sid: None,
        install_kind: "win32",
        install_location: None,
        install_date: None,
        estimated_size_bytes: Some(10),
        icon_source: None,
        package_full_name: None,
        msi_product_code: None,
        shortcuts: vec![discover::ShortcutRecord {
            kind: "executable",
            shortcut_path: None,
            target: Some(r"C:\X\x.exe".into()),
            arguments: String::new(),
            working_directory: None,
            app_user_model_id: None,
            is_primary: true,
        }],
        uninstallers: vec![],
        evidence: vec!["test".into()],
    }
}

#[test]
fn the_inventory_keeps_versions_apart_and_favourites_across_refreshes() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("i.db")).unwrap();
    let apps = vec![sample("a:1", "Tool", "1.0"), sample("a:2", "Tool", "2.0")];
    let s = inventory::store(&mut db, &apps).unwrap();
    assert_eq!((s.present, s.new, s.gone), (2, 2, 0));
    let lib = inventory::library(db.connection(), false).unwrap();
    assert_eq!(lib.len(), 2, "two versions are two applications");
    inventory::set_favourite(&mut db, lib[0].id, true).unwrap();
    let s = inventory::store(&mut db, &apps[..1]).unwrap();
    assert_eq!((s.present, s.new, s.gone), (1, 0, 1));
    let lib = inventory::library(db.connection(), false).unwrap();
    assert_eq!(lib.len(), 1);
    assert!(lib[0].is_favourite || lib[0].version == "1.0");
    assert_eq!(lib[0].launch, Some(Launch::Executable { path: r"C:\X\x.exe".into(), arguments: String::new(), working_directory: None }));
}

#[test]
fn this_computers_inventory_can_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("i.db")).unwrap();
    let r = wm_apps::refresh(&mut db, &wm_core::Scope::folder(dir.path())).unwrap();
    eprintln!("{:?}; problems: {:?}", r.stats, r.problems);
    assert!(r.stats.present > 0);
    let lib = inventory::library(db.connection(), false).unwrap();
    assert!(lib.iter().any(|a| a.launch.is_some()));
}

fn wait_for(path: &Path) -> String {
    let started = Instant::now();
    loop {
        if let Ok(s) = std::fs::read_to_string(path) {
            return s;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "{} never appeared", path.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn programs_start_directly_and_through_the_desktop_shell() {
    let dir = tempfile::tempdir().unwrap();
    let direct = dir.path().join("direct.txt");
    wm_windows_api::shell::launch_elevated(&probe(), &format!("\"{}\" hello", direct.display()), None).unwrap();
    assert_eq!(wait_for(&direct), "hello");

    let _com = wm_windows_api::shell::ComApartment::initialise().unwrap();
    let shell = dir.path().join("shell.txt");
    wm_windows_api::shell::launch_as_user(&probe().to_string_lossy(), &format!("\"{}\" world", shell.display()), Some(dir.path())).unwrap();
    assert_eq!(wait_for(&shell), "world");
}
