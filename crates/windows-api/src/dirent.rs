//! Directory enumeration with `GetFileInformationByHandleEx`.
//!
//! One open directory handle returns names, sizes, timestamps, attributes, reparse tags and
//! 128-bit file ids for all children in 64 KiB batches: no per-file open is needed.
//! `FileIdExtdDirectoryInfo` is used where the file system supports it (NTFS, ReFS); otherwise the
//! reader falls back to `FileFullDirectoryInfo`, which has no file ids (FAT, exFAT).

use std::ffi::OsString;
use std::mem::offset_of;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::OwnedHandle;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED};
use windows::Win32::Storage::FileSystem::{
    FILE_FULL_DIR_INFO, FILE_ID_EXTD_DIR_INFO, FILE_INFO_BY_HANDLE_CLASS, FileFullDirectoryInfo,
    FileFullDirectoryRestartInfo, FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo,
    GetFileInformationByHandleEx,
};

use crate::fs::open_directory;
use crate::{OsError, handle};

const BUFFER_BYTES: usize = 64 * 1024;

/// Name-surrogate bit of a reparse tag: junctions, symbolic links, mount points and similar
/// entries that *redirect to another name*. These are never traversed by the indexer. Other
/// reparse points (cloud files, deduplication, WOF compression) are ordinary data.
pub const fn is_name_surrogate(tag: u32) -> bool {
    tag & 0x2000_0000 != 0
}

/// One child of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDirEntry {
    pub name: OsString,
    /// `None` when the file system has no stable file ids.
    pub file_id: Option<[u8; 16]>,
    pub attributes: u32,
    pub size: u64,
    pub allocated_size: u64,
    pub created_ft: i64,
    pub accessed_ft: i64,
    pub modified_ft: i64,
    pub changed_ft: i64,
    /// Zero unless `FILE_ATTRIBUTE_REPARSE_POINT` is set (and always zero in the fallback mode).
    pub reparse_tag: u32,
}

/// Which information class the reader uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnumerationMode {
    IdExtended,
    Full,
}

impl EnumerationMode {
    fn classes(self) -> (FILE_INFO_BY_HANDLE_CLASS, FILE_INFO_BY_HANDLE_CLASS) {
        match self {
            Self::IdExtended => (FileIdExtdDirectoryRestartInfo, FileIdExtdDirectoryInfo),
            Self::Full => (FileFullDirectoryRestartInfo, FileFullDirectoryInfo),
        }
    }
}

/// Reads one directory in batches.
#[derive(Debug)]
pub struct DirectoryReader {
    handle: OwnedHandle,
    buffer: Vec<u64>,
    mode: EnumerationMode,
    started: bool,
    finished: bool,
}

impl DirectoryReader {
    /// Opens `path` (not following a reparse point at `path` itself).
    pub fn open(path: &Path) -> Result<Self, OsError> {
        Ok(Self {
            handle: open_directory(path)?,
            buffer: vec![0u64; BUFFER_BYTES / 8],
            mode: EnumerationMode::IdExtended,
            started: false,
            finished: false,
        })
    }

    pub fn mode(&self) -> EnumerationMode {
        self.mode
    }

    /// Appends the next batch of entries to `out`. Returns `false` once the directory is exhausted
    /// (the final call may still have appended entries).
    pub fn next_batch(&mut self, out: &mut Vec<RawDirEntry>) -> Result<bool, OsError> {
        if self.finished {
            return Ok(false);
        }
        let result = self.fill();
        let result = match result {
            Err(e) if !self.started && self.mode == EnumerationMode::IdExtended && unsupported_class(&e) => {
                self.mode = EnumerationMode::Full;
                self.fill()
            }
            other => other,
        };
        self.started = true;
        match result {
            Ok(()) => {
                // SAFETY: the buffer was filled by the system with records of the current mode.
                let bytes = unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), BUFFER_BYTES) };
                match self.mode {
                    EnumerationMode::IdExtended => parse_id_extd(bytes, out),
                    EnumerationMode::Full => parse_full(bytes, out),
                }
                Ok(true)
            }
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => {
                self.finished = true;
                Ok(false)
            }
            Err(e) => Err(OsError::new("GetFileInformationByHandleEx(directory)", e)),
        }
    }

    fn fill(&mut self) -> windows::core::Result<()> {
        let (restart, next) = self.mode.classes();
        let class = if self.started { next } else { restart };
        // SAFETY: the buffer is writable for BUFFER_BYTES and 8-byte aligned, as the records require.
        unsafe {
            GetFileInformationByHandleEx(
                handle::raw(&self.handle),
                class,
                self.buffer.as_mut_ptr().cast(),
                BUFFER_BYTES as u32,
            )
        }
    }
}

fn unsupported_class(e: &windows::core::Error) -> bool {
    [ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_INVALID_FUNCTION].iter().any(|c| e.code() == c.to_hresult())
}

fn is_dot_entry(name: &[u16]) -> bool {
    name == [u16::from(b'.')] || name == [u16::from(b'.'), u16::from(b'.')]
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn read_i64(bytes: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

fn read_name(bytes: &[u8], at: usize, length_bytes: usize) -> Vec<u16> {
    bytes[at..at + length_bytes].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

/// Parses a chain of `FILE_ID_EXTD_DIR_INFO` records. Bounds are checked against `bytes`, so a
/// malformed buffer ends parsing instead of reading out of range.
pub fn parse_id_extd(bytes: &[u8], out: &mut Vec<RawDirEntry>) {
    type R = FILE_ID_EXTD_DIR_INFO;
    let name_at = offset_of!(R, FileName);
    let mut base = 0usize;
    loop {
        if base + name_at > bytes.len() {
            return;
        }
        let next = read_u32(bytes, base + offset_of!(R, NextEntryOffset)) as usize;
        let name_len = read_u32(bytes, base + offset_of!(R, FileNameLength)) as usize;
        if base + name_at + name_len > bytes.len() {
            return;
        }
        let name = read_name(bytes, base + name_at, name_len);
        if !is_dot_entry(&name) {
            let id_at = base + offset_of!(R, FileId);
            let file_id: [u8; 16] = bytes[id_at..id_at + 16].try_into().expect("16 bytes");
            out.push(RawDirEntry {
                name: OsString::from_wide(&name),
                file_id: Some(file_id),
                attributes: read_u32(bytes, base + offset_of!(R, FileAttributes)),
                size: read_i64(bytes, base + offset_of!(R, EndOfFile)).max(0) as u64,
                allocated_size: read_i64(bytes, base + offset_of!(R, AllocationSize)).max(0) as u64,
                created_ft: read_i64(bytes, base + offset_of!(R, CreationTime)),
                accessed_ft: read_i64(bytes, base + offset_of!(R, LastAccessTime)),
                modified_ft: read_i64(bytes, base + offset_of!(R, LastWriteTime)),
                changed_ft: read_i64(bytes, base + offset_of!(R, ChangeTime)),
                reparse_tag: read_u32(bytes, base + offset_of!(R, ReparsePointTag)),
            });
        }
        if next == 0 {
            return;
        }
        base += next;
    }
}

/// Parses a chain of `FILE_FULL_DIR_INFO` records (no file ids; the reparse tag is in `EaSize`
/// when the reparse attribute is set).
pub fn parse_full(bytes: &[u8], out: &mut Vec<RawDirEntry>) {
    type R = FILE_FULL_DIR_INFO;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let name_at = offset_of!(R, FileName);
    let mut base = 0usize;
    loop {
        if base + name_at > bytes.len() {
            return;
        }
        let next = read_u32(bytes, base + offset_of!(R, NextEntryOffset)) as usize;
        let name_len = read_u32(bytes, base + offset_of!(R, FileNameLength)) as usize;
        if base + name_at + name_len > bytes.len() {
            return;
        }
        let name = read_name(bytes, base + name_at, name_len);
        if !is_dot_entry(&name) {
            let attributes = read_u32(bytes, base + offset_of!(R, FileAttributes));
            let ea_or_tag = read_u32(bytes, base + offset_of!(R, EaSize));
            out.push(RawDirEntry {
                name: OsString::from_wide(&name),
                file_id: None,
                attributes,
                size: read_i64(bytes, base + offset_of!(R, EndOfFile)).max(0) as u64,
                allocated_size: read_i64(bytes, base + offset_of!(R, AllocationSize)).max(0) as u64,
                created_ft: read_i64(bytes, base + offset_of!(R, CreationTime)),
                accessed_ft: read_i64(bytes, base + offset_of!(R, LastAccessTime)),
                modified_ft: read_i64(bytes, base + offset_of!(R, LastWriteTime)),
                changed_ft: read_i64(bytes, base + offset_of!(R, ChangeTime)),
                reparse_tag: if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 { ea_or_tag } else { 0 },
            });
        }
        if next == 0 {
            return;
        }
        base += next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds one FILE_ID_EXTD_DIR_INFO record (8-byte aligned length).
    fn record(name: &str, next_present: bool, size: i64, attributes: u32, tag: u32, id: u8) -> Vec<u8> {
        type R = FILE_ID_EXTD_DIR_INFO;
        let wide: Vec<u16> = name.encode_utf16().collect();
        let len = (offset_of!(R, FileName) + wide.len() * 2).next_multiple_of(8);
        let mut b = vec![0u8; len];
        let put32 = |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |b: &mut Vec<u8>, at: usize, v: i64| b[at..at + 8].copy_from_slice(&v.to_le_bytes());
        put32(&mut b, offset_of!(R, NextEntryOffset), if next_present { len as u32 } else { 0 });
        put64(&mut b, offset_of!(R, EndOfFile), size);
        put64(&mut b, offset_of!(R, LastWriteTime), 1234);
        put32(&mut b, offset_of!(R, FileAttributes), attributes);
        put32(&mut b, offset_of!(R, FileNameLength), (wide.len() * 2) as u32);
        put32(&mut b, offset_of!(R, ReparsePointTag), tag);
        b[offset_of!(R, FileId)] = id;
        for (i, c) in wide.iter().enumerate() {
            let at = offset_of!(R, FileName) + i * 2;
            b[at..at + 2].copy_from_slice(&c.to_le_bytes());
        }
        b
    }

    #[test]
    fn parses_chains_and_skips_dot_entries() {
        let mut buf = record(".", true, 0, 0x10, 0, 1);
        buf.extend(record("..", true, 0, 0x10, 0, 2));
        buf.extend(record("file.txt", true, 42, 0x20, 0, 3));
        buf.extend(record("link", false, 0, 0x410, 0xA000_0003, 4));
        let mut out = Vec::new();
        parse_id_extd(&buf, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].name, "file.txt");
        assert_eq!(out[0].size, 42);
        assert_eq!(out[0].modified_ft, 1234);
        assert_eq!(out[0].file_id.unwrap()[0], 3);
        assert_eq!(out[1].reparse_tag, 0xA000_0003);
        assert!(is_name_surrogate(out[1].reparse_tag));
    }

    #[test]
    fn truncated_buffers_do_not_read_out_of_bounds() {
        let full = record("abcdef", false, 1, 0, 0, 1);
        let complete = offset_of!(FILE_ID_EXTD_DIR_INFO, FileName) + 12;
        for cut in 0..complete {
            let mut out = Vec::new();
            parse_id_extd(&full[..cut], &mut out);
            assert!(out.is_empty(), "cut at {cut}");
        }
    }

    #[test]
    fn a_bogus_next_offset_ends_parsing() {
        let mut buf = record("a", true, 0, 0, 0, 1);
        buf[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut out = Vec::new();
        parse_id_extd(&buf, &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn surrogate_tags() {
        assert!(is_name_surrogate(0xA000_0003)); // mount point / junction
        assert!(is_name_surrogate(0xA000_000C)); // symbolic link
        assert!(!is_name_surrogate(0x9000_601A)); // cloud files
        assert!(!is_name_surrogate(0x8000_0013)); // deduplication
        assert!(!is_name_surrogate(0));
    }
}
