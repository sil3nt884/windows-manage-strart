//! Removal end to end in an isolated temporary folder and a disposable registry key: plan with
//! evidence and confidence, approval rules, quarantine and backup, junction safety, lock
//! diagnosis, history and restore.

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::params;
use wm_core::{FolderScope, PathGuard, RegistryGuard, RegistryPath, Scope};
use wm_database::Database;
use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_removal::execute::{Executor, Problem, history, save_plan};
use wm_removal::model::{Confidence, Mode, Strategy, TargetKind};
use wm_removal::planner::{AppFacts, Environment, plan};
use wm_windows_api::registry::{self, Root, Value, View};
use wm_windows_api::tasks::TaskScheduler;
use wm_windows_api::volume::DeviceKind;

struct Fixture {
    _dir: tempfile::TempDir,
    scope_dir: PathBuf,
    outside: PathBuf,
    data: PathBuf,
    db: Database,
    scope: Scope,
    key: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = registry::delete_tree(Root::CurrentUser, &self.key, View::Native);
    }
}

fn write(p: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let scope_dir = std::fs::canonicalize(dir.path()).map(|p| wm_windows_api::fs::strip_verbatim(&p)).unwrap().join("Scope");
    let outside = scope_dir.parent().unwrap().join("Outside");
    let data = scope_dir.parent().unwrap().join("Data");
    std::fs::create_dir_all(&data).unwrap();
    write(&outside.join("canary.txt"), b"keep me");
    let tool = scope_dir.join(r"Tools\Contoso Tool");
    write(&tool.join("contoso-tool.exe"), b"MZ tool");
    write(&tool.join("data.bin"), &[7u8; 4096]);
    write(&scope_dir.join(r"AppData\Roaming\Contoso Tool\settings.ini"), b"[x]");
    write(&scope_dir.join(r"Docs\Contoso Tool\my notes.txt"), b"mine");
    write(&scope_dir.join(r"Shared\common.exe"), b"MZ common");
    write(&scope_dir.join(r"Shared\other.exe"), b"MZ other");
    {
        let _com = wm_windows_api::shell::ComApartment::initialise().unwrap();
        std::fs::create_dir_all(scope_dir.join("Desktop")).unwrap();
        wm_windows_api::shell::create_shortcut(&scope_dir.join(r"Desktop\Contoso Tool.lnk"), &tool.join("contoso-tool.exe"), "", None, "").unwrap();
    }
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let key = format!(r"Software\WindowsManagerTests\rm-{n}-{}-{seq}", std::process::id());
    let k = registry::create(Root::CurrentUser, &format!(r"{key}\Contoso Tool"), View::Native).unwrap();
    k.set_value(&Value::string("InstallDir", &tool.to_string_lossy())).unwrap();
    k.set_value(&Value::dword("Runs", 3)).unwrap();
    registry::create(Root::CurrentUser, &format!(r"{key}\Contoso Tool\Window"), View::Native).unwrap().set_value(&Value::dword("X", 10)).unwrap();
    registry::create(Root::CurrentUser, &format!(r"{key}\Launcher"), View::Native)
        .unwrap()
        .set_value(&Value::string("Recent", &tool.join("contoso-tool.exe").to_string_lossy()))
        .unwrap();
    registry::create(Root::CurrentUser, &format!(r"{key}\Unrelated"), View::Native).unwrap().set_value(&Value::string("A", "b")).unwrap();

    let db_path = data.join("index.sqlite3");
    let db = Database::open(&db_path).unwrap();
    let volume_id: i64 = db
        .connection()
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms) VALUES (?1, 'NTFS', 0, 0) RETURNING id",
            params![format!("fixture:{}", scope_dir.display())],
            |r| r.get(0),
        )
        .unwrap();
    let target = ScanTarget {
        volume_id,
        root_path: wm_windows_api::fs::verbatim(&scope_dir).to_string_lossy().into_owned(),
        display_root: scope_dir.to_string_lossy().into_owned(),
        physical_disk: Some(0),
        device_kind: DeviceKind::Ssd,
    };
    start_scan(&db_path, vec![target], ScanOptions { query_journal: false, ..ScanOptions::default() }).unwrap().wait().unwrap();
    let scope = Scope::Folder(FolderScope { folder: scope_dir.clone(), registry_key: RegistryPath::parse(&format!(r"HKCU\{key}")).unwrap() });
    Fixture { _dir: dir, scope_dir, outside, data, db, scope, key }
}

fn facts(f: &Fixture, exe_rel: &str) -> AppFacts {
    let exe = f.scope_dir.join(exe_rel);
    let name = exe.file_stem().unwrap().to_string_lossy().replace('-', " ");
    AppFacts {
        id: None,
        name: if name == "contoso tool" { "Contoso Tool".into() } else { name },
        publisher: Some("Contoso".into()),
        install_location: exe.parent().map(Path::to_path_buf),
        install_kind: "portable".into(),
        primary_exe: Some(exe),
        registration: None,
    }
}

fn env<'a>(f: &'a Fixture, paths: &'a PathGuard, reg: &'a RegistryGuard) -> Environment<'a> {
    Environment {
        scope: &f.scope,
        paths,
        registry: reg,
        index: f.db.connection(),
        other_locations: vec![("common".into(), f.scope_dir.join("Shared")), ("other".into(), f.scope_dir.join("Shared"))],
        processes: vec![],
        services: vec![],
        data_roots: vec![],
        user_data_roots: vec![],
    }
}

fn find<'a>(p: &'a wm_removal::model::Plan, suffix: &str) -> &'a wm_removal::model::PlanItem {
    p.items.iter().find(|i| i.target.ends_with(suffix)).unwrap_or_else(|| panic!("{suffix} not in {:#?}", p.items))
}

#[test]
fn the_plan_grades_evidence() {
    let f = fixture();
    let paths = PathGuard::new(&f.scope, Some(&f.data)).unwrap();
    let reg = RegistryGuard::new(&f.scope);
    let e = env(&f, &paths, &reg);
    assert!(plan(&facts(&f, r"Tools\Contoso Tool\contoso-tool.exe"), &e, Mode::Standard, Strategy::Manual).is_err(), "manual needs Advanced");
    let p = plan(&facts(&f, r"Tools\Contoso Tool\contoso-tool.exe"), &e, Mode::Advanced, Strategy::Manual).unwrap();
    let folder = find(&p, r"Tools\Contoso Tool");
    assert_eq!((folder.kind, folder.confidence, folder.selected), (TargetKind::Directory, Confidence::High, true));
    assert_eq!(folder.size, Some(4096 + 7));
    let appdata = find(&p, r"Roaming\Contoso Tool");
    assert_eq!((appdata.confidence, appdata.selected), (Confidence::Medium, false));
    let docs = find(&p, r"Docs\Contoso Tool");
    assert_eq!(docs.confidence, Confidence::Low, "a name match alone is display-only");
    let lnk = find(&p, "Contoso Tool.lnk");
    assert_eq!((lnk.kind, lnk.confidence), (TargetKind::Shortcut, Confidence::High));
    let key: Vec<_> = p.items.iter().filter(|i| i.kind == TargetKind::RegistryKey && !i.target.contains(r"\Classes\")).collect();
    assert_eq!(key.len(), 2, "{key:#?}");
    assert!(p.items.iter().any(|i| i.kind == TargetKind::RegistryKey && i.target.ends_with(r"\Contoso Tool") && i.confidence == Confidence::High), "{key:?}");
    assert!(p.items.iter().any(|i| i.kind == TargetKind::RegistryKey && i.target.ends_with(r"\Launcher") && i.confidence == Confidence::Medium));
    assert!(!p.items.iter().any(|i| i.target.ends_with("Unrelated")));
    assert!(!p.items.iter().any(|i| i.target.contains("Shared")));

    // A portable program named after its file ("contoso-tool") still finds "Contoso Tool" data.
    let mut by_file_name = facts(&f, r"Tools\Contoso Tool\contoso-tool.exe");
    by_file_name.name = "contoso-tool".into();
    let p = plan(&by_file_name, &e, Mode::Standard, Strategy::Leftovers).unwrap();
    assert_eq!(find(&p, r"Roaming\Contoso Tool").confidence, Confidence::Medium);

    // A program in a folder shared with other programs: only its own file.
    let p = plan(&facts(&f, r"Shared\common.exe"), &Environment { other_locations: vec![("other".into(), f.scope_dir.join("Shared"))], ..env(&f, &paths, &reg) }, Mode::Advanced, Strategy::Manual).unwrap();
    let shared = find(&p, "Shared");
    assert_eq!((shared.confidence, shared.selected), (Confidence::Shared, false));
    assert_eq!(find(&p, "common.exe").confidence, Confidence::Confirmed);
}

const CLSID: &str = "{7D1E5A11-0000-4C5B-AB00-C66DE400274E}";
const LIBID: &str = "{7D1E5A12-0000-4C5B-AB00-C66DE400274E}";
const APPID: &str = "{7D1E5A13-0000-4C5B-AB00-C66DE400274E}";

/// File associations, context-menu entries and COM registrations of Contoso Tool, plus
/// neighbours that are shared or belong to others, below `<test key>\Classes`.
fn register_classes(f: &Fixture) {
    let tool = f.scope_dir.join(r"Tools\Contoso Tool");
    let exe = tool.join("contoso-tool.exe").display().to_string();
    let set = |sub: &str, name: &str, text: &str| {
        registry::create(Root::CurrentUser, &format!(r"{}\Classes\{sub}", f.key), View::Native).unwrap().set_value(&Value::string(name, text)).unwrap();
    };
    set(r"ContosoTool.Document\shell\open\command", "", &format!("\"{exe}\" \"%1\""));
    set(r"ContosoTool.Document\DefaultIcon", "", &format!("{exe},0"));
    set(".ctd", "", "ContosoTool.Document");
    set(r".ctd\OpenWithProgids", "ContosoTool.Document", "");
    set(r".txt\OpenWithProgids", "ContosoTool.Document", "");
    set(r".txt\OpenWithProgids", "txtfile", "");
    set(r"Applications\contoso-tool.exe\shell\open\command", "", &format!("\"{exe}\" \"%1\""));
    set(r"*\shell\ContosoScan\command", "", &format!("\"{exe}\" --scan \"%1\""));
    set(&format!(r"CLSID\{CLSID}\InprocServer32"), "", &tool.join("contoso-ext.dll").display().to_string());
    set(&format!(r"CLSID\{CLSID}"), "AppID", APPID);
    set(&format!(r"CLSID\{CLSID}\TypeLib"), "", LIBID);
    set(&format!(r"AppID\{APPID}"), "", "Contoso Tool helper");
    set(&format!(r"TypeLib\{LIBID}\1.0\0\win64"), "", &tool.join("contoso.tlb").display().to_string());
    set(r"*\shellex\ContextMenuHandlers\ContosoMenu", "", CLSID);
    // Opens with Contoso Tool and with another application's program: shared.
    set(r"Multi.Document\shell\open\command", "", &format!("\"{exe}\" \"%1\""));
    set(r"Multi.Document\shell\edit\command", "", &format!("\"{}\" \"%1\"", f.scope_dir.join(r"Shared\other.exe").display()));
    // Unrelated, and a folder whose name only starts like the application's.
    set(r"Other.Document\shell\open\command", "", r"C:\Other\other.exe");
    set(r"Lookalike.Document\shell\open\command", "", &format!("{} Old\\x.exe", tool.display()));
}

#[test]
fn associations_and_com_registrations_are_planned_removed_and_restored() {
    let mut f = fixture();
    register_classes(&f);
    let paths = PathGuard::new(&f.scope, Some(&f.data)).unwrap();
    let reg = RegistryGuard::new(&f.scope);
    let p = plan(&facts(&f, r"Tools\Contoso Tool\contoso-tool.exe"), &env(&f, &paths, &reg), Mode::Standard, Strategy::Leftovers).unwrap();
    let high = |suffix: &str, kind: TargetKind| {
        let i = find(&p, suffix);
        assert_eq!((i.kind, i.confidence, i.selected), (kind, Confidence::High, true), "{i:#?}");
        assert!(!i.evidence.is_empty());
    };
    high(r"\Classes\ContosoTool.Document", TargetKind::RegistryKey);
    high(r"\Classes\.ctd [value: ]", TargetKind::RegistryValue);
    high(r"\Classes\.ctd\OpenWithProgids [value: ContosoTool.Document]", TargetKind::RegistryValue);
    high(r"\Classes\.txt\OpenWithProgids [value: ContosoTool.Document]", TargetKind::RegistryValue);
    high(r"\Classes\Applications\contoso-tool.exe", TargetKind::RegistryKey);
    high(r"\Classes\*\shell\ContosoScan", TargetKind::RegistryKey);
    high(&format!(r"\Classes\CLSID\{CLSID}"), TargetKind::RegistryKey);
    high(&format!(r"\Classes\TypeLib\{LIBID}"), TargetKind::RegistryKey);
    high(&format!(r"\Classes\AppID\{APPID}"), TargetKind::RegistryKey);
    high(r"\Classes\*\shellex\ContextMenuHandlers\ContosoMenu", TargetKind::RegistryKey);
    let multi = find(&p, r"\Classes\Multi.Document");
    assert_eq!((multi.confidence, multi.selected), (Confidence::Shared, false));
    for i in &p.items {
        for unrelated in ["Other.Document", "Lookalike.Document", "txtfile", "InprocServer32"] {
            assert!(!i.target.contains(unrelated), "{unrelated} must not be planned: {i:#?}");
        }
        // Keys below a planned key, and shared file types, are never separate key items.
        for whole in [r"\command", r"\Classes\.txt", r"\Classes\.ctd", r"\Classes\.txt\OpenWithProgids", r"\Classes\.ctd\OpenWithProgids"] {
            assert!(!i.target.ends_with(whole), "{whole} must not be planned as a key: {i:#?}");
        }
    }

    let job = save_plan(&mut f.db, &p).unwrap();
    let ex = Executor { paths: &paths, registry: &reg, quarantine_root: f.data.join("Quarantine") };
    let report = ex.run(&mut f.db, job).unwrap();
    assert!(report.items.iter().all(|i| i.done), "{:#?}", report.items);
    let classes = format!(r"{}\Classes", f.key);
    let open = |sub: &str| registry::open(Root::CurrentUser, &format!(r"{classes}\{sub}"), View::Native).unwrap();
    assert!(open("ContosoTool.Document").is_none());
    assert!(open(&format!(r"CLSID\{CLSID}")).is_none());
    assert!(open(r"*\shell\ContosoScan").is_none());
    let txt = open(r".txt\OpenWithProgids").unwrap();
    assert!(txt.value("ContosoTool.Document").unwrap().is_none());
    assert!(txt.value("txtfile").unwrap().is_some(), "other programs' entries stay");
    assert!(open(".ctd").unwrap().value("").unwrap().is_none());
    assert!(open("Multi.Document").is_some() && open("Other.Document").is_some());

    for item in history(f.db.connection(), 100).unwrap() {
        ex.restore(&mut f.db, item.item_id).unwrap();
    }
    assert!(open(r"ContosoTool.Document\shell\open\command").is_some());
    assert!(open(&format!(r"TypeLib\{LIBID}\1.0\0\win64")).is_some());
    assert_eq!(open(".ctd").unwrap().value("").unwrap().unwrap().as_text().as_deref(), Some("ContosoTool.Document"));
    assert!(open(r".txt\OpenWithProgids").unwrap().value("ContosoTool.Document").unwrap().is_some());
}

/// A task that never runs: disabled, no triggers, cannot be started on demand.
fn task_xml(program: &str, arguments: &str) -> String {
    let esc = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Windows Manager test fixture</Description></RegistrationInfo>
  <Principals><Principal id="Author"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings><Enabled>false</Enabled><AllowStartOnDemand>false</AllowStartOnDemand></Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>{}</Arguments></Exec></Actions>
</Task>"#,
        esc(program),
        esc(arguments)
    )
}

/// A per-test folder below the isolation task folder, removed with its tasks at the end.
struct TaskFolder(String);

impl Drop for TaskFolder {
    fn drop(&mut self) {
        let ts = TaskScheduler::connect().unwrap();
        for t in ts.tasks(&self.0).map(|(t, _)| t).unwrap_or_default() {
            let _ = ts.delete(&t.path);
        }
        let _ = ts.delete_folder(&self.0);
        // The shared parent goes once no other test uses it (deleting a non-empty folder fails).
        let _ = ts.delete_folder(wm_core::TEST_TASK_FOLDER);
    }
}

#[test]
fn scheduled_tasks_are_planned_removed_and_restored() {
    let mut f = fixture();
    let ts = TaskScheduler::connect().unwrap();
    let folder = TaskFolder(format!(r"{}\{}", wm_core::TEST_TASK_FOLDER, f.key.rsplit('\\').next().unwrap()));
    let tool = f.scope_dir.join(r"Tools\Contoso Tool");
    let exe = tool.join("contoso-tool.exe").display().to_string();
    let other = f.scope_dir.join(r"Shared\other.exe").display().to_string();
    let path = |name: &str| format!(r"{}\{name}", folder.0);
    ts.register(&path("Contoso Updater"), &task_xml(&exe, "--update")).unwrap();
    ts.register(&path("Contoso Report"), &task_xml(&other, &format!(r#"--input "{}\data.bin""#, tool.display()))).unwrap();
    ts.register(&path("Contoso Shell"), &task_xml("rundll32.exe", &format!(r#""{}\contoso-ext.dll",Run"#, tool.display()))).unwrap();
    ts.register(&path("Unrelated"), &task_xml(r"C:\Other\x.exe", "")).unwrap();

    let paths = PathGuard::new(&f.scope, Some(&f.data)).unwrap();
    let reg = RegistryGuard::new(&f.scope);
    let p = plan(&facts(&f, r"Tools\Contoso Tool\contoso-tool.exe"), &env(&f, &paths, &reg), Mode::Standard, Strategy::Leftovers).unwrap();
    let updater = find(&p, r"\Contoso Updater");
    assert_eq!((updater.kind, updater.confidence, updater.selected), (TargetKind::ScheduledTask, Confidence::High, true), "{updater:#?}");
    let report = find(&p, r"\Contoso Report");
    assert_eq!((report.confidence, report.selected), (Confidence::Shared, false), "runs another application's program: {report:#?}");
    let shell = find(&p, r"\Contoso Shell");
    assert_eq!((shell.confidence, shell.selected), (Confidence::Protected, false), "starts a Windows program: {shell:#?}");
    assert!(!p.items.iter().any(|i| i.target.ends_with(r"\Unrelated")));

    let job = save_plan(&mut f.db, &p).unwrap();
    let ex = Executor { paths: &paths, registry: &reg, quarantine_root: f.data.join("Quarantine") };
    let done = ex.run(&mut f.db, job).unwrap();
    assert!(done.items.iter().all(|i| i.done), "{:#?}", done.items);
    assert!(ts.task(&path("Contoso Updater")).unwrap().is_none());
    assert!(ts.task(&path("Contoso Report")).unwrap().is_some() && ts.task(&path("Contoso Shell")).unwrap().is_some());

    let item = history(f.db.connection(), 100).unwrap().into_iter().find(|i| i.kind == "scheduled_task").unwrap();
    assert!(item.restorable);
    ex.restore(&mut f.db, item.item_id).unwrap();
    let back = ts.task(&path("Contoso Updater")).unwrap().unwrap();
    assert_eq!((back.actions[0].path.as_str(), back.actions[0].arguments.as_str(), back.enabled), (exe.as_str(), "--update", false));
    assert!(ex.restore(&mut f.db, item.item_id).is_err(), "restored once");
}

#[test]
fn removal_quarantines_backs_up_and_restores() {
    let mut f = fixture();
    let paths = PathGuard::new(&f.scope, Some(&f.data)).unwrap();
    let reg = RegistryGuard::new(&f.scope);
    let mut p = plan(&facts(&f, r"Tools\Contoso Tool\contoso-tool.exe"), &env(&f, &paths, &reg), Mode::Advanced, Strategy::Manual).unwrap();
    let appdata = p.items.iter().position(|i| i.target.ends_with(r"Roaming\Contoso Tool")).unwrap();
    p.select(appdata, true).unwrap();
    let docs = p.items.iter().position(|i| i.target.ends_with(r"Docs\Contoso Tool")).unwrap();
    assert!(p.select(docs, true).is_err());
    let job = save_plan(&mut f.db, &p).unwrap();
    let ex = Executor { paths: &paths, registry: &reg, quarantine_root: f.data.join("Quarantine") };
    let report = ex.run(&mut f.db, job).unwrap();
    for i in &report.items {
        assert!(i.done, "{i:?}");
    }
    assert_eq!(report.status(), "completed");
    assert!(!f.scope_dir.join(r"Tools\Contoso Tool").exists());
    assert!(!f.scope_dir.join(r"AppData\Roaming\Contoso Tool").exists());
    assert!(!f.scope_dir.join(r"Desktop\Contoso Tool.lnk").exists());
    assert!(f.scope_dir.join(r"Docs\Contoso Tool\my notes.txt").exists(), "user data kept");
    assert!(registry::open(Root::CurrentUser, &format!(r"{}\Contoso Tool", f.key), View::Native).unwrap().is_none());
    assert!(registry::open(Root::CurrentUser, &format!(r"{}\Unrelated", f.key), View::Native).unwrap().is_some());
    let status: String = f.db.connection().query_row("SELECT status FROM removal_jobs WHERE id = ?1", [job], |r| r.get(0)).unwrap();
    assert_eq!(status, "completed");

    let h = history(f.db.connection(), 100).unwrap();
    assert!(h.iter().all(|i| i.restorable && i.job_id == job), "{h:#?}");
    for item in &h {
        ex.restore(&mut f.db, item.item_id).unwrap();
    }
    assert_eq!(std::fs::read(f.scope_dir.join(r"Tools\Contoso Tool\data.bin")).unwrap(), vec![7u8; 4096]);
    assert!(f.scope_dir.join(r"AppData\Roaming\Contoso Tool\settings.ini").exists());
    assert!(f.scope_dir.join(r"Desktop\Contoso Tool.lnk").exists());
    let k = registry::open(Root::CurrentUser, &format!(r"{}\Contoso Tool\Window", f.key), View::Native).unwrap().unwrap();
    assert_eq!(k.value("X").unwrap().unwrap().as_text().as_deref(), Some("10"));
    assert!(history(f.db.connection(), 100).unwrap().iter().all(|i| !i.restorable && i.status == "restored"));
}

#[test]
fn junctions_never_lead_outside_the_scope() {
    let mut f = fixture();
    let paths = PathGuard::new(&f.scope, Some(&f.data)).unwrap();
    let reg = RegistryGuard::new(&f.scope);
    let mut p = plan(&facts(&f, r"Tools\Contoso Tool\contoso-tool.exe"), &env(&f, &paths, &reg), Mode::Advanced, Strategy::Manual).unwrap();
    let appdata = p.items.iter().position(|i| i.target.ends_with(r"Roaming\Contoso Tool")).unwrap();
    p.select(appdata, true).unwrap();
    // After planning, the folder is swapped for a junction to a folder outside the scope, and a
    // junction is planted in the middle of another planned path.
    let swapped = f.scope_dir.join(r"AppData\Roaming\Contoso Tool");
    std::fs::remove_dir_all(&swapped).unwrap();
    wm_windows_api::fs::create_junction(&swapped, &f.outside).unwrap();
    let tools = f.scope_dir.join("Tools");
    std::fs::rename(&tools, f.scope_dir.join("Tools-real")).unwrap();
    wm_windows_api::fs::create_junction(&tools, &f.outside).unwrap();
    std::fs::create_dir_all(f.outside.join("Contoso Tool")).unwrap();
    std::fs::write(f.outside.join(r"Contoso Tool\outside.txt"), b"outside").unwrap();

    let job = save_plan(&mut f.db, &p).unwrap();
    let ex = Executor { paths: &paths, registry: &reg, quarantine_root: f.data.join("Quarantine") };
    let report = ex.run(&mut f.db, job).unwrap();
    let through = report.items.iter().find(|i| i.target.ends_with(r"Tools\Contoso Tool")).unwrap();
    assert!(matches!(through.problem, Some(Problem::Refused(_))), "{through:?}");
    let link = report.items.iter().find(|i| i.target.ends_with(r"Roaming\Contoso Tool")).unwrap();
    assert!(link.done, "the junction itself is moved, not what it points to: {link:?}");
    assert_eq!(std::fs::read(f.outside.join("canary.txt")).unwrap(), b"keep me");
    assert_eq!(std::fs::read(f.outside.join(r"Contoso Tool\outside.txt")).unwrap(), b"outside");
}

#[test]
fn locked_files_are_diagnosed_and_retried() {
    let mut f = fixture();
    let paths = PathGuard::new(&f.scope, Some(&f.data)).unwrap();
    let reg = RegistryGuard::new(&f.scope);
    let p = plan(&facts(&f, r"Tools\Contoso Tool\contoso-tool.exe"), &env(&f, &paths, &reg), Mode::Advanced, Strategy::Manual).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(f.scope_dir.join(r"Tools\Contoso Tool\data.bin")).unwrap();
    let job = save_plan(&mut f.db, &p).unwrap();
    let ex = Executor { paths: &paths, registry: &reg, quarantine_root: f.data.join("Quarantine") };
    let report = ex.run(&mut f.db, job).unwrap();
    let folder = report.items.iter().find(|i| i.target.ends_with(r"Tools\Contoso Tool")).unwrap();
    match &folder.problem {
        Some(Problem::InUse { lockers }) => assert!(lockers.iter().any(|l| l.pid == std::process::id()), "{lockers:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(report.status(), "partial");
    // Windows Manager never asks itself to close.
    let refused = ex.close_lockers_and_retry(&mut f.db, folder.item_id).unwrap();
    assert!(matches!(refused.problem, Some(Problem::Refused(_))));
    assert!(ex.end_lockers_and_retry(&mut f.db, folder.item_id).unwrap().problem.is_some(), "Advanced mode cannot end programs");
    drop(held);
    let retried = ex.retry(&mut f.db, folder.item_id).unwrap();
    assert!(retried.done, "{retried:?}");
    assert!(!f.scope_dir.join(r"Tools\Contoso Tool").exists());
}

/// Reads (never changes) this computer's file associations, COM registrations and scheduled
/// tasks while planning for an application that does not exist: nothing may be proposed, and
/// the time is printed. Slow and machine-dependent, so run on request.
#[test]
#[ignore = "reads this computer's whole registry and task list"]
fn planning_on_this_computer_reads_only_and_finds_nothing_for_an_unknown_app() {
    let f = fixture();
    let scope = Scope::Computer;
    let paths = PathGuard::new(&scope, Some(&f.data)).unwrap();
    let reg = RegistryGuard::new(&scope);
    let e = Environment { scope: &scope, ..env(&f, &paths, &reg) };
    let app = AppFacts {
        name: format!("Nonexistent {}", f.key.rsplit('\\').next().unwrap()),
        install_location: Some(f.scope_dir.join(r"Tools\Contoso Tool")),
        install_kind: "win32".into(),
        primary_exe: Some(f.scope_dir.join(r"Tools\Contoso Tool\contoso-tool.exe")),
        ..AppFacts::default()
    };
    let started = std::time::Instant::now();
    let p = plan(&app, &e, Mode::Standard, Strategy::Leftovers).unwrap();
    println!("planned on this computer in {:.2} s", started.elapsed().as_secs_f64());
    let unexpected: Vec<_> = p.items.iter().filter(|i| matches!(i.kind, TargetKind::RegistryKey | TargetKind::RegistryValue | TargetKind::ScheduledTask)).collect();
    assert!(unexpected.is_empty(), "{unexpected:#?}");
}
