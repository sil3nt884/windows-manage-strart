//! Search over a real scanned fixture tree plus registry and application rows.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::params;
use wm_database::Database;
use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_search::{Category, Clock, Context, Request, Searcher, Sort, SortKey, parse, search};
use wm_windows_api::volume::DeviceKind;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db_path: PathBuf,
}

fn now_clock() -> Clock {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    Clock { now_ft: (secs + 11_644_473_600) * 10_000_000, utc_offset_minutes: 0 }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Root");
    let w = |rel: &str, bytes: usize| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![b'x'; bytes]).unwrap();
    };
    w(r"Apps\Contoso Chrome\chrome.exe", 3000);
    w(r"Apps\Contoso Chrome\chrome_elf.dll", 1000);
    w(r"Apps\Contoso Chrome\Locales\en-US.pak", 10);
    w(r"Users\Dana\AppData\Local\Temp\setup-chrome.log", 50);
    w(r"Users\Dana\Documents\Report [final].docx", 2_000_000);
    w(r"Users\Dana\Documents\notes_100%.txt", 5);
    w(r"Games\Steam\steam.exe", 4000);
    w(r"Games\Steam\steamapps\common\game.dll", 7000);
    w(r"Programme\ÜBERSETZER\übersetzer.dat", 100);
    std::fs::create_dir_all(root.join(r"Users\Dana\Chromebook Backups")).unwrap();
    let db_path = dir.path().join("index.sqlite3");
    let db = Database::open(&db_path).unwrap();
    let c = db.connection();
    let volume_id: i64 = c
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms) VALUES (?1, 'NTFS', 0, 0) RETURNING id",
            params![format!("fixture:{}", root.display())],
            |r| r.get(0),
        )
        .unwrap();
    let target = ScanTarget {
        volume_id,
        root_path: wm_windows_api::fs::verbatim(&root).to_string_lossy().into_owned(),
        display_root: root.to_string_lossy().into_owned(),
        physical_disk: Some(0),
        device_kind: DeviceKind::Ssd,
    };
    start_scan(&db_path, vec![target], ScanOptions { query_journal: false, ..ScanOptions::default() }).unwrap().wait().unwrap();
    let steam_dir = root.join(r"Games\Steam").to_string_lossy().into_owned();
    c.execute(
        "INSERT INTO applications (identity_key, display_name, display_name_folded, publisher, version, scope, install_kind,
            install_location, first_seen_ms, last_seen_ms)
         VALUES ('t:steam', 'Steam', 'steam', 'Valve', '2.10', 'machine', 'win32', ?1, 0, 0),
                ('t:chrome', 'Contoso Chrome', 'contoso chrome', 'Contoso', '120.0', 'machine', 'win32', NULL, 0, 0),
                ('t:dict', 'Wörterbuch', 'wörterbuch', 'ÄRZTE-VERLAG ÖSTERREICH', '1.0', 'machine', 'win32', ?2, 0, 0)",
        [steam_dir, root.join("Programme").join("ÜBERSETZER").to_string_lossy().into_owned()],
    )
    .unwrap();
    let root_key: i64 = c
        .query_row("INSERT INTO registry_keys (parent_id, hive, user_sid, view, name, name_folded, path_folded) VALUES (NULL, 'HKU', 'S-1-5-21-9', 0, '', '', '') RETURNING id", [], |r| r.get(0))
        .unwrap();
    let key: i64 = c
        .query_row(
            "INSERT INTO registry_keys (parent_id, hive, user_sid, view, name, name_folded, path_folded) VALUES (?1, 'HKU', 'S-1-5-21-9', 0, 'Discord', 'discord', 'discord') RETURNING id",
            [root_key],
            |r| r.get(0),
        )
        .unwrap();
    c.execute(
        "INSERT INTO registry_values (key_id, name, name_folded, value_type, data_size, searchable_data, is_protected) VALUES
           (?1, 'InstallPath', 'installpath', 1, 40, 'C:\\Users\\Dana\\Discord', 0),
           (?1, 'AuthToken', 'authtoken', 1, 30, NULL, 1),
           (?1, 'Title', 'title', 1, 30, 'ÜBERSICHT ΣΟΦΊΑ', 0)",
        [key],
    )
    .unwrap();
    Fixture { _dir: dir, root, db_path }
}

fn run(f: &Fixture, q: &str) -> Vec<(Category, String, String)> {
    let db = wm_search::open(&f.db_path).unwrap();
    let query = parse(q, &now_clock()).unwrap();
    let ctx = Context { current_user_sid: Some("S-1-5-21-9".into()) };
    search(db.connection(), &query, Sort::default(), 100, &ctx)
        .unwrap()
        .hits
        .into_iter()
        .map(|h| (h.category, h.name.clone(), h.full_path()))
        .collect()
}

fn names(v: &[(Category, String, String)], c: Category) -> Vec<String> {
    let mut n: Vec<String> = v.iter().filter(|h| h.0 == c).map(|h| h.1.clone()).collect();
    n.sort();
    n
}

#[test]
fn names_rank_exact_then_prefix_and_paths_keep_case() {
    let f = fixture();
    let r = run(&f, "chrome");
    let files: Vec<&(Category, String, String)> = r.iter().filter(|h| h.0 != Category::Application && h.0 != Category::Registry).collect();
    assert_eq!(files[0].1, "Chromebook Backups", "folders with a prefix match first: {files:?}");
    assert!(files.iter().any(|h| h.1 == "chrome.exe" && h.2 == f.root.join(r"Apps\Contoso Chrome\chrome.exe").to_string_lossy()));
    assert!(files.iter().any(|h| h.1 == "setup-chrome.log"));
    assert_eq!(names(&r, Category::Application), ["Contoso Chrome"]);
}

#[test]
fn filters_combine() {
    let f = fixture();
    assert_eq!(names(&run(&f, "ext:exe"), Category::File), ["chrome.exe", "steam.exe"]);
    assert_eq!(names(&run(&f, "chrome ext:dll"), Category::File), ["chrome_elf.dll"]);
    assert_eq!(names(&run(&f, "type:folder steam"), Category::Folder), ["Steam", "steamapps"]);
    assert_eq!(names(&run(&f, "size:>1MB"), Category::File), ["Report [final].docx"]);
    assert_eq!(names(&run(&f, "size:1KB..4000"), Category::File), ["chrome.exe", "steam.exe"]);
    assert_eq!(names(&run(&f, r"path:dana\appdata"), Category::File), ["setup-chrome.log"]);
    assert_eq!(names(&run(&f, r"dana\documents"), Category::File), ["Report [final].docx", "notes_100%.txt"]);
    assert_eq!(names(&run(&f, "name:*.pak"), Category::File), ["en-US.pak"]);
    assert_eq!(names(&run(&f, "*[final]*"), Category::File), ["Report [final].docx"]);
    assert_eq!(names(&run(&f, "100%"), Category::File), ["notes_100%.txt"]);
    assert_eq!(names(&run(&f, "_100"), Category::File), ["notes_100%.txt"]);
    assert_eq!(names(&run(&f, r"regex:^chrome(_elf)?\.(exe|dll)$"), Category::File), ["chrome.exe", "chrome_elf.dll"]);
    assert_eq!(names(&run(&f, "chrome -setup ext:log"), Category::File), Vec::<String>::new());
    assert_eq!(names(&run(&f, "modified:today ext:pak"), Category::File), ["en-US.pak"]);
    assert_eq!(names(&run(&f, "modified:yesterday ext:pak"), Category::File), Vec::<String>::new());
    let drive = f.root.to_string_lossy().chars().next().unwrap();
    assert_eq!(names(&run(&f, &format!("drive:{drive} ext:pak")), Category::File), ["en-US.pak"]);
    let other = if drive.eq_ignore_ascii_case(&'Q') { 'R' } else { 'Q' };
    assert!(names(&run(&f, &format!("drive:{other} ext:pak")), Category::File).is_empty());
}

#[test]
fn case_sensitivity_is_optional() {
    let f = fixture();
    assert_eq!(names(&run(&f, "REPORT"), Category::File), ["Report [final].docx"]);
    assert!(names(&run(&f, "REPORT case:yes"), Category::File).is_empty());
    assert_eq!(names(&run(&f, "Report case:yes"), Category::File), ["Report [final].docx"]);
}

#[test]
fn app_filter_finds_the_application_and_its_files() {
    let f = fixture();
    let r = run(&f, "app:steam");
    assert_eq!(names(&r, Category::Application), ["Steam"]);
    assert_eq!(names(&r, Category::File), ["game.dll", "steam.exe"]);
}

#[test]
fn registry_search_never_reveals_protected_data() {
    let f = fixture();
    let db = wm_search::open(&f.db_path).unwrap();
    let ctx = Context { current_user_sid: Some("S-1-5-21-9".into()) };
    let q = parse("reg:discord", &now_clock()).unwrap();
    let hits = search(db.connection(), &q, Sort::default(), 100, &ctx).unwrap().hits;
    assert!(hits.iter().all(|h| h.category == Category::Registry));
    assert!(hits.iter().any(|h| h.name == "Discord" && h.location == r"HKEY_CURRENT_USER\Discord"));
    let token = hits.iter().find(|h| h.name == "AuthToken").unwrap();
    assert!(token.detail.contains("hidden"), "{}", token.detail);
    let install = hits.iter().find(|h| h.name == "InstallPath").unwrap();
    assert!(install.detail.contains(r"C:\Users\Dana\Discord"));
    // Data of protected values cannot be found by content.
    let q = parse("reg:secret-token-value", &now_clock()).unwrap();
    assert!(search(db.connection(), &q, Sort::default(), 100, &ctx).unwrap().hits.is_empty());
}

#[test]
fn case_folding_covers_every_alphabet() {
    let f = fixture();
    // Registry value data.
    let r = run(&f, "reg:übersicht");
    assert_eq!(names(&r, Category::Registry), ["Title"]);
    let r = run(&f, "reg:σοφία");
    assert_eq!(names(&r, Category::Registry), ["Title"]);
    // Publisher names.
    let r = run(&f, "ärzte-verlag");
    assert_eq!(names(&r, Category::Application), ["Wörterbuch"]);
    // The app: filter matches install locations whatever their case.
    let r = run(&f, "app:wörterbuch");
    assert_eq!(names(&r, Category::File), ["übersetzer.dat"]);
}

#[test]
fn sorting_and_truncation() {
    let f = fixture();
    let db = wm_search::open(&f.db_path).unwrap();
    let q = parse("type:file", &now_clock()).unwrap();
    let by_size = search(db.connection(), &q, Sort { key: SortKey::Size, descending: true }, 3, &Context::default()).unwrap();
    assert!(by_size.truncated);
    assert_eq!(by_size.hits.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["Report [final].docx", "game.dll", "steam.exe"]);
}

#[test]
fn the_searcher_reports_only_the_latest_query() {
    let f = fixture();
    let (tx, rx) = mpsc::channel();
    let searcher = Searcher::start(&f.db_path, Context::default(), move |r| tx.send(r).unwrap()).unwrap();
    for (generation, text) in [(1, "c"), (2, "ch"), (3, "chrome.exe")] {
        searcher.submit(Request { generation, query: parse(text, &now_clock()).unwrap(), sort: Sort::default(), limit: 50 });
    }
    let mut last = None;
    while let Ok(r) = rx.recv_timeout(Duration::from_secs(2)) {
        let done = r.generation == 3;
        last = Some(r);
        if done {
            break;
        }
    }
    let last = last.unwrap();
    assert_eq!(last.generation, 3);
    assert!(last.result.unwrap().hits.iter().any(|h| h.name == "chrome.exe"));
}
