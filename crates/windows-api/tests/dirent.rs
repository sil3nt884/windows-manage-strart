//! Native directory enumeration against temporary NTFS fixtures.

use std::collections::HashMap;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use wm_windows_api::dirent::{DirectoryReader, EnumerationMode, RawDirEntry, is_name_surrogate};
use wm_windows_api::fs::{file_identity, verbatim};

mod support;

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

fn read_all(path: &Path) -> HashMap<String, RawDirEntry> {
    let mut reader = DirectoryReader::open(&verbatim(path)).expect("open");
    let mut out = Vec::new();
    while reader.next_batch(&mut out).expect("read") {}
    out.into_iter().map(|e| (e.name.clone().into_string().unwrap(), e)).collect()
}

#[test]
fn lists_files_and_directories_with_metadata_and_no_dot_entries() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), vec![7u8; 1234]).unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    let entries = read_all(tmp.path());
    assert_eq!(entries.len(), 2, "{entries:?}");
    let a = &entries["a.txt"];
    assert_eq!(a.size, 1234);
    assert!(a.attributes & FILE_ATTRIBUTE_DIRECTORY == 0);
    assert!(a.modified_ft > 0 && a.created_ft > 0);
    assert!(entries["sub"].attributes & FILE_ATTRIBUTE_DIRECTORY != 0);
}

#[test]
fn ntfs_entries_carry_the_same_file_id_as_a_direct_query() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.bin");
    std::fs::write(&file, b"x").unwrap();
    let mut reader = DirectoryReader::open(&verbatim(tmp.path())).unwrap();
    let mut out = Vec::new();
    while reader.next_batch(&mut out).unwrap() {}
    assert_eq!(reader.mode(), EnumerationMode::IdExtended);
    assert_eq!(out[0].file_id, Some(file_identity(&file).unwrap().file_id));
}

#[test]
fn hidden_and_system_entries_are_listed() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("secret.dat");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .attributes(FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)
        .open(&path)
        .unwrap();
    let entries = read_all(tmp.path());
    let e = &entries["secret.dat"];
    assert!(e.attributes & FILE_ATTRIBUTE_HIDDEN != 0 && e.attributes & FILE_ATTRIBUTE_SYSTEM != 0);
}

#[test]
fn hard_links_share_a_file_id() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("one"), b"data").unwrap();
    std::fs::hard_link(tmp.path().join("one"), tmp.path().join("two")).unwrap();
    let entries = read_all(tmp.path());
    assert_eq!(entries["one"].file_id, entries["two"].file_id);
    assert!(entries["one"].file_id.is_some());
}

#[test]
fn junctions_are_reported_as_name_surrogate_reparse_points() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("target");
    std::fs::create_dir(&target).unwrap();
    support::create_junction(&tmp.path().join("link"), &target).unwrap();
    let entries = read_all(tmp.path());
    let link = &entries["link"];
    assert!(link.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0);
    assert!(is_name_surrogate(link.reparse_tag), "tag {:#x}", link.reparse_tag);
    assert!(!is_name_surrogate(entries["target"].reparse_tag));
}

#[test]
fn large_directories_span_several_buffers() {
    let tmp = tempfile::tempdir().unwrap();
    // 3000 names of ~60 UTF-16 units each need well over one 64 KiB buffer.
    for i in 0..3000 {
        std::fs::write(tmp.path().join(format!("file-with-a-reasonably-long-name-for-buffer-tests-{i:05}.txt")), b"")
            .unwrap();
    }
    let mut reader = DirectoryReader::open(&verbatim(tmp.path())).unwrap();
    let mut out = Vec::new();
    let mut calls = 0;
    while reader.next_batch(&mut out).unwrap() {
        calls += 1;
    }
    assert_eq!(out.len(), 3000);
    assert!(calls > 1, "expected several buffer fills, got {calls}");
}

#[test]
fn unicode_and_long_paths_are_supported() {
    let tmp = tempfile::tempdir().unwrap();
    let mut deep = tmp.path().to_path_buf();
    for i in 0..12 {
        deep.push(format!("nested-directory-level-{i:02}-ünïcödé-名前"));
    }
    assert!(deep.as_os_str().len() > 260);
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("leaf-😀.txt"), b"z").unwrap();
    let entries = read_all(&deep);
    assert!(entries.contains_key("leaf-😀.txt"), "{entries:?}");
}

#[test]
fn empty_directory_yields_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(read_all(tmp.path()).is_empty());
}

#[test]
fn opening_a_missing_directory_fails() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(DirectoryReader::open(&verbatim(&tmp.path().join("missing"))).is_err());
}
