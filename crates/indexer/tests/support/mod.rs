//! Fixture trees, a reference walk, and index read-back for scanner tests. Native APIs only.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rusqlite::params;
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FileCaseSensitiveInfo, OPEN_EXISTING, SetFileInformationByHandle,
};
use windows::core::{BOOL, PCWSTR};
use wm_database::Database;
use wm_indexer::scanner::ScanTarget;
use wm_windows_api::volume::DeviceKind;

pub use wm_windows_api::fs::create_junction;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Replaces the DACL of `path` (protected, no inheritance).
pub fn set_dacl(path: &Path, sddl: &str) {
    let sddl_w: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let name = wide(path);
    // SAFETY: test helper; all buffers outlive the calls. The descriptor is leaked (test only).
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl_w.as_ptr()), SDDL_REVISION_1, &mut sd, None)
            .unwrap();
        let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
        let mut dacl: *mut ACL = std::ptr::null_mut();
        GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted).unwrap();
        let status = SetNamedSecurityInfoW(
            PCWSTR(name.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl),
            None,
        );
        assert!(status.is_ok(), "SetNamedSecurityInfoW: {status:?}");
    }
}

/// Tries to make a directory case-sensitive. Returns false where the system does not allow it.
pub fn make_case_sensitive(path: &Path) -> bool {
    let name = wide(path);
    // SAFETY: test helper; the handle is closed below.
    unsafe {
        let Ok(h) = CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        ) else {
            return false;
        };
        let info = FILE_CASE_SENSITIVE_INFO { Flags: 1 };
        let ok = SetFileInformationByHandle(
            h,
            FileCaseSensitiveInfo,
            (&info as *const FILE_CASE_SENSITIVE_INFO).cast(),
            size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(h);
        ok
    }
}

/// A temporary fixture tree registered as its own synthetic volume in a temporary index.
pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub db_path: PathBuf,
    pub volume_id: i64,
    pub denied: Option<PathBuf>,
    pub case_sensitive: bool,
}

impl Fixture {
    pub fn empty() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let db_path = dir.path().join("index.sqlite3");
        let db = Database::open(&db_path).unwrap();
        let volume_id = db
            .connection()
            .query_row(
                "INSERT INTO volumes (volume_guid_path, filesystem, first_seen_ms, last_seen_ms)
                 VALUES (?1, 'NTFS', 0, 0) RETURNING id",
                params![format!("fixture:{}", root.display())],
                |r| r.get(0),
            )
            .unwrap();
        Self { dir, root, db_path, volume_id, denied: None, case_sensitive: false }
    }

    /// The tree used by the correctness tests: nesting, hidden/system files, hard links, a
    /// junction loop and a junction elsewhere, a long path, Unicode, an access-denied directory,
    /// and (where the system allows it) a case-sensitive directory.
    pub fn standard() -> Self {
        let mut f = Self::empty();
        let r = f.root.clone();
        for d in 0..5 {
            let dir = r.join(format!("dir{d}"));
            std::fs::create_dir(&dir).unwrap();
            for s in 0..4 {
                let sub = dir.join(format!("Sub {s}"));
                std::fs::create_dir(&sub).unwrap();
                for i in 0..6 {
                    std::fs::write(sub.join(format!("file{i}.{}", ["txt", "EXE", "dll", "log"][i % 4])), vec![b'x'; i * 10])
                        .unwrap();
                }
            }
        }
        std::fs::write(r.join("dir0").join(".gitignore"), b"target").unwrap();
        // Hidden + system file.
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create_new(true).attributes(0x2 | 0x4).open(r.join("hidden.sys")).unwrap();
        // Hard links in two directories.
        std::fs::write(r.join("dir1").join("original.bin"), vec![1u8; 4096]).unwrap();
        std::fs::hard_link(r.join("dir1").join("original.bin"), r.join("dir2").join("linked.bin")).unwrap();
        // Junction loop (points at the root) and a junction outside the tree.
        create_junction(&r.join("dir3").join("loop"), &r).unwrap();
        let outside = f.dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("must-not-be-indexed.txt"), b"no").unwrap();
        create_junction(&r.join("to-outside"), &outside).unwrap();
        // Long path and Unicode.
        let mut deep = r.join("deep");
        for i in 0..10 {
            deep.push(format!("level-{i:02}-a-fairly-long-directory-name-ünï-名前"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("leaf-😀.txt"), b"leaf").unwrap();
        // Case-sensitive directory with names differing only in case.
        let cs = r.join("case");
        std::fs::create_dir(&cs).unwrap();
        if make_case_sensitive(&cs) {
            std::fs::write(cs.join("Readme"), b"1").unwrap();
            std::fs::write(cs.join("README"), b"22").unwrap();
            f.case_sensitive = true;
        }
        // Access-denied directory (last, after its contents exist).
        let denied = r.join("denied");
        std::fs::create_dir(&denied).unwrap();
        std::fs::write(denied.join("inside.txt"), b"secret").unwrap();
        set_dacl(&denied, "D:P");
        f.denied = Some(denied);
        f
    }

    /// A wide tree of `dirs` directories with `files_per_dir` files each, spread over two levels.
    pub fn wide(dirs: usize, files_per_dir: usize) -> Self {
        let f = Self::empty();
        let groups = (dirs as f64).sqrt().ceil() as usize;
        let mut made = 0;
        'outer: for g in 0..groups {
            let group = f.root.join(format!("g{g:04}"));
            std::fs::create_dir(&group).unwrap();
            made += 1;
            for d in 0..groups {
                if made >= dirs {
                    break 'outer;
                }
                let dir = group.join(format!("d{d:04}"));
                std::fs::create_dir(&dir).unwrap();
                made += 1;
                for i in 0..files_per_dir {
                    std::fs::write(dir.join(format!("f{i:03}.dat")), b"").unwrap();
                }
            }
        }
        f
    }

    pub fn target(&self) -> ScanTarget {
        ScanTarget {
            volume_id: self.volume_id,
            root_path: wm_windows_api::fs::verbatim(&self.root).to_string_lossy().into_owned(),
            display_root: self.root.to_string_lossy().into_owned(),
            physical_disk: Some(0),
            device_kind: DeviceKind::Ssd,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(denied) = &self.denied {
            set_dacl(denied, "D:P(A;OICI;FA;;;WD)");
        }
    }
}

/// What the index or the reference walk knows about one path (relative to the root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub is_dir: bool,
    pub size: u64,
}

/// Walks the tree with the standard library, never following junctions or symbolic links.
/// Directories that cannot be listed are returned separately.
pub fn reference_walk(root: &Path) -> (BTreeMap<String, Node>, Vec<String>) {
    let mut nodes = BTreeMap::new();
    let mut unreadable = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            unreadable.push(rel);
            continue;
        };
        for entry in entries {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let child_rel = if rel.is_empty() { name } else { format!("{rel}\\{name}") };
            let meta = std::fs::symlink_metadata(entry.path()).unwrap();
            let is_link = meta.file_type().is_symlink();
            // A junction or directory symbolic link carries FILE_ATTRIBUTE_DIRECTORY itself.
            let is_dir = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x10 != 0;
            nodes.insert(child_rel.clone(), Node { is_dir, size: if is_dir { 0 } else { meta.len() } });
            if meta.is_dir() && !is_link {
                stack.push((entry.path(), child_rel));
            }
        }
    }
    (nodes, unreadable)
}

/// Reads back every entry of a volume as relative paths.
pub fn indexed_tree(db_path: &Path, volume_id: i64) -> BTreeMap<String, Node> {
    let db = Database::open_read_only(db_path).unwrap();
    let mut stmt = db
        .connection()
        .prepare(
            "WITH RECURSIVE t(id, path) AS (
                 SELECT id, '' FROM filesystem_entries WHERE volume_id = ?1 AND parent_id IS NULL
                 UNION ALL
                 SELECT e.id, CASE WHEN t.path = '' THEN e.name ELSE t.path || '\\' || e.name END
                 FROM filesystem_entries e JOIN t ON e.parent_id = t.id)
             SELECT t.path, o.is_directory, o.size FROM t
             JOIN filesystem_entries e ON e.id = t.id JOIN filesystem_objects o ON o.id = e.object_id
             WHERE t.path <> ''",
        )
        .unwrap();
    stmt.query_map([volume_id], |r| {
        Ok((r.get::<_, String>(0)?, Node { is_dir: r.get(1)?, size: r.get::<_, i64>(2)? as u64 }))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

pub fn count(db_path: &Path, sql: &str) -> i64 {
    let db = Database::open_read_only(db_path).unwrap();
    db.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}
