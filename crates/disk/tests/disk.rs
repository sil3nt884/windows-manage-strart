//! Disk analysis over a real scan of a temporary folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use rusqlite::params;
use wm_database::Database;
use wm_disk::{Tree, duplicates};
use wm_indexer::scanner::{ScanOptions, ScanTarget, start_scan};
use wm_windows_api::volume::DeviceKind;

fn write(p: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

fn scan(root: &Path, db_path: &Path) -> Database {
    let db = Database::open(db_path).unwrap();
    let volume_id: i64 = db
        .connection()
        .query_row(
            "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms) VALUES (?1, 'NTFS', 0, 0) RETURNING id",
            params![format!("fixture:{}", root.display())],
            |r| r.get(0),
        )
        .unwrap();
    let target = ScanTarget {
        volume_id,
        root_path: wm_windows_api::fs::verbatim(root).to_string_lossy().into_owned(),
        display_root: root.to_string_lossy().into_owned(),
        physical_disk: Some(0),
        device_kind: DeviceKind::Ssd,
    };
    start_scan(db_path, vec![target], ScanOptions { query_journal: false, ..ScanOptions::default() }).unwrap().wait().unwrap();
    db
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: Database,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let base = wm_windows_api::fs::strip_verbatim(&std::fs::canonicalize(dir.path()).unwrap());
    let root = base.join("Scope");
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    write(&root.join(r"Videos\holiday.mp4"), &big);
    write(&root.join(r"Backup\holiday copy.mp4"), &big);
    let mut almost = big.clone();
    almost[100_000] ^= 1; // differs only in the middle sample… and the full hash
    write(&root.join(r"Backup\holiday edited.mp4"), &almost);
    let mut tail = big.clone();
    *tail.last_mut().unwrap() ^= 1;
    write(&root.join(r"Backup\holiday tail.mp4"), &tail);
    write(&root.join(r"Docs\a.txt"), b"same small text");
    write(&root.join(r"Docs\b.txt"), b"same small text");
    write(&root.join(r"Docs\c.txt"), b"other small txt");
    write(&root.join(r"Apps\Contoso\contoso.exe"), &[1u8; 5000]);
    write(&root.join(r"Apps\Contoso\cache\blob.bin"), &[2u8; 3000]);
    write(&root.join(r"Apps\Contoso\old.tmp"), &[3u8; 10]);
    std::fs::create_dir_all(root.join(r"Empty\Deeper\Deepest")).unwrap();
    std::fs::create_dir_all(root.join(r"NotEmpty\Sub")).unwrap();
    write(&root.join(r"NotEmpty\Sub\x.txt"), b"x");
    std::fs::hard_link(root.join(r"Videos\holiday.mp4"), root.join(r"Videos\holiday link.mp4")).unwrap();
    let db = scan(&root, &base.join("index.db"));
    Fx { _dir: dir, root, db }
}

#[test]
fn sizes_types_applications_and_candidates() {
    let f = fixture();
    let t = Tree::load(f.db.connection(), &f.root).unwrap();
    let total = 200_000 * 4 + 15 * 3 + 5000 + 3000 + 10 + 1;
    assert_eq!(t.root().size, total, "the hard link is counted once");
    assert_eq!(t.root().files, 11);
    assert_eq!(t.hard_links_skipped, 1);
    assert!(t.root().allocated >= total, "allocation is whole clusters");
    let videos = t.nodes.iter().position(|n| n.name == "Videos").unwrap();
    assert_eq!(t.nodes[videos].size, 200_000);
    assert_eq!(t.path_of(videos), f.root.join("Videos"));
    let first = t.root().children[0];
    assert_eq!(t.nodes[first].name, "Backup", "children are largest first");

    let largest = t.largest_files(3);
    assert!(largest.iter().all(|&i| t.nodes[i].size == 200_000));
    let types = t.by_type();
    assert_eq!(types[0].category, "Video");
    assert_eq!(types[0].files, 4);
    let apps = t.by_application(&[("Contoso".into(), f.root.join(r"Apps\Contoso")), ("Elsewhere".into(), PathBuf::from(r"C:\Nope"))]);
    assert_eq!(apps, vec![("Contoso".into(), f.root.join(r"Apps\Contoso"), 8010)]);

    let empty: Vec<PathBuf> = t.empty_folders().into_iter().map(|i| t.path_of(i)).collect();
    assert_eq!(empty, vec![f.root.join("Empty")]);

    let far_future = i64::MAX;
    let cands: Vec<(PathBuf, String)> = t.temporary_candidates(far_future).into_iter().map(|c| (t.path_of(c.node), c.reason)).collect();
    assert_eq!(cands.len(), 2, "{cands:?}");
    assert_eq!(cands[0].0, f.root.join(r"Apps\Contoso\cache"));
    assert_eq!(cands[1].0, f.root.join(r"Apps\Contoso\old.tmp"));
    assert!(t.temporary_candidates(0).iter().all(|c| t.nodes[c.node].is_directory), "recent .tmp files are left alone");

    let plan = t.cleanup_plan(&[(t.temporary_candidates(far_future)[0].node, "cache".into())]);
    assert_eq!(plan.items.len(), 1);
    assert!(!plan.items[0].selected, "nothing is pre-selected");
    assert_eq!(plan.items[0].size, Some(3000));
}

#[test]
fn duplicates_are_confirmed_by_content() {
    let f = fixture();
    let t = Tree::load(f.db.connection(), &f.root).unwrap();
    let (groups, progress) = duplicates::find(&t, 1, &AtomicBool::new(false));
    assert!(!progress.cancelled && progress.unreadable.is_empty());
    assert_eq!(groups.len(), 2, "{groups:#?}");
    // One copy in Videos (whichever of the hard link's two names) and the backup copy.
    assert_eq!(groups[0].files.len(), 2, "a hard link is not a duplicate: {groups:#?}");
    assert_eq!(groups[0].files[0], f.root.join(r"Backup\holiday copy.mp4"));
    assert!(groups[0].files[1].starts_with(f.root.join("Videos")));
    assert_eq!(groups[0].reclaimable(), 200_000);
    assert_eq!(groups[1].files, vec![f.root.join(r"Docs\a.txt"), f.root.join(r"Docs\b.txt")]);
    let (none, _) = duplicates::find(&t, 1_000_000, &AtomicBool::new(false));
    assert!(none.is_empty());
    let (_, p) = duplicates::find(&t, 1, &AtomicBool::new(true));
    assert!(p.cancelled);
}

#[test]
fn unindexed_folders_are_reported() {
    let f = fixture();
    assert!(Tree::load(f.db.connection(), &f.root.join("Missing")).unwrap_err().contains("not in the index"));
}

#[test]
fn files_are_sorted_into_kinds_with_advice() {
    use wm_disk::sort::{Advice, Kind, Sorted};
    let f = fixture();
    write(&f.root.join(r"Downloads\ToolSetup.exe"), &[4u8; 700]);
    write(&f.root.join(r"Build\target\CACHEDIR.TAG"), b"Signature: 8a477f597d28d172789f06886806bc55");
    write(&f.root.join(r"Build\target\out.rlib"), &[5u8; 900]);
    let db = scan(&f.root, &f.root.parent().unwrap().join("index2.db"));
    let t = Tree::load(db.connection(), &f.root).unwrap();
    let s = Sorted::new(&t);
    let class = |rel: &str| *s.class((0..t.nodes.len()).find(|&i| t.path_of(i) == f.root.join(rel)).unwrap()).unwrap();
    let total: u64 = s.kinds(&t).iter().map(|k| k.bytes).sum();
    assert_eq!(total, t.root().size, "every counted file has exactly one kind");
    let in_temp = f.root.components().any(|c| c.as_os_str().eq_ignore_ascii_case("temp"));
    if in_temp {
        // The fixture lives in %TEMP%: the whole analysed folder is one safe place to clean.
        assert_eq!(class(r"Backup\holiday copy.mp4").kind, Kind::Temporary);
        assert_eq!(s.spots(&t).len(), 1);
        assert_eq!(s.spots(&t)[0].node, 0);
    } else {
        assert_eq!(class(r"Backup\holiday copy.mp4").kind, Kind::Videos);
        assert_eq!(class(r"Downloads\ToolSetup.exe").advice, Advice::Probably);
        assert_eq!(class(r"Build\target\out.rlib").advice, Advice::Safe);
        assert!(s.spots(&t).iter().any(|p| t.path_of(p.node) == f.root.join(r"Build\target")));
    }
}
