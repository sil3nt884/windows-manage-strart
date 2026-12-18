//! File and directory handles, native file identity, and long-path handling.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::OwnedHandle;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HANDLE};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows::core::PCWSTR;

use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ACCESS_RIGHTS, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
    FILE_ATTRIBUTE_TAG_INFO, FILE_NAME_NORMALIZED, FileAttributeTagInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, OPEN_EXISTING, SYNCHRONIZE, VOLUME_NAME_DOS,
};

use crate::{Context, OsError, handle, wide};

/// Native identity of a file: the 64-bit volume serial number and the 128-bit file id.
/// On NTFS the file id is the 64-bit file reference number zero-extended; ReFS uses all 128 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub volume_serial: u64,
    pub file_id: [u8; 16],
}

/// The stored form of a file id: 8 bytes when the upper half is zero (NTFS), else 16 bytes.
/// Deterministic, so the same file always maps to the same database key.
pub fn compact_file_id(id: &[u8; 16]) -> Vec<u8> {
    if id[8..].iter().all(|b| *b == 0) { id[..8].to_vec() } else { id.to_vec() }
}

/// Converts an absolute path to the `\\?\` form that bypasses `MAX_PATH` and path normalisation.
/// Already-verbatim paths are returned unchanged; `\\server\share` becomes `\\?\UNC\server\share`.
pub fn verbatim(path: &Path) -> PathBuf {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    let has_prefix = |prefix: &str| {
        let p: Vec<u16> = prefix.encode_utf16().collect();
        wide.starts_with(&p)
    };
    if has_prefix(r"\\?\") || has_prefix(r"\\.\") {
        return path.to_path_buf();
    }
    // Verbatim paths are not normalised, so forward slashes must become separators here.
    let slash = u16::from(b'/');
    let backslash = u16::from(b'\\');
    let normalised = |w: &[u16]| w.iter().map(|&c| if c == slash { backslash } else { c }).collect::<Vec<_>>();
    let mut out: Vec<u16>;
    if has_prefix(r"\\") || has_prefix("//") {
        out = r"\\?\UNC\".encode_utf16().collect();
        out.extend(normalised(&wide[2..]));
    } else {
        out = r"\\?\".encode_utf16().collect();
        out.extend(normalised(&wide));
    }
    PathBuf::from(OsString::from_wide(&out))
}

/// Opens a file or directory without following reparse points, with backup semantics (required
/// for directories, and lets SeBackupPrivilege apply when it is enabled).
pub(crate) fn open_no_follow(path: &Path, access: FILE_ACCESS_RIGHTS) -> Result<OwnedHandle, OsError> {
    let name = wide::WideZ::new(path);
    // SAFETY: name is NUL-terminated and alive for the call; the handle is wrapped immediately.
    let raw = unsafe {
        CreateFileW(
            name.as_pcwstr(),
            access.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .context("CreateFileW")?;
    // SAFETY: CreateFileW succeeded; the handle has no other owner.
    Ok(unsafe { handle::owned(raw) })
}

/// Opens a directory for listing its entries.
pub fn open_directory(path: &Path) -> Result<OwnedHandle, OsError> {
    open_no_follow(path, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE)
}

/// The native identity of the object at `path` (not following reparse points).
pub fn file_identity(path: &Path) -> Result<FileIdentity, OsError> {
    identity_of_handle(&open_no_follow(path, FILE_READ_ATTRIBUTES)?)
}

/// The native identity of an open handle.
pub fn identity_of_handle(handle: &OwnedHandle) -> Result<FileIdentity, OsError> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: `info` is a correctly sized out-buffer for FileIdInfo.
    unsafe {
        GetFileInformationByHandleEx(
            handle::raw(handle),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .or_else(|e| {
        // FAT and exFAT do not implement FileIdInfo; their 32-bit serial and 64-bit file index
        // come from the older query. (FAT indexes derive from the directory entry's position, so
        // they are not stable across renames; the scanner treats such volumes as having no ids.)
        let mut basic = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `basic` is a valid out-pointer.
        match unsafe { GetFileInformationByHandle(handle::raw(handle), &mut basic) } {
            Ok(()) => {
                let index = (u64::from(basic.nFileIndexHigh) << 32) | u64::from(basic.nFileIndexLow);
                let mut id = [0u8; 16];
                id[..8].copy_from_slice(&index.to_le_bytes());
                info.VolumeSerialNumber = u64::from(basic.dwVolumeSerialNumber);
                info.FileId.Identifier = id;
                Ok(())
            }
            Err(_) => Err(e),
        }
    })
    .context("GetFileInformationByHandleEx(FileIdInfo)")?;
    Ok(FileIdentity { volume_serial: info.VolumeSerialNumber, file_id: info.FileId.Identifier })
}

/// What a path refers to, inspected without following a final reparse point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathInfo {
    pub identity: FileIdentity,
    pub attributes: u32,
    /// Reparse tag when `attributes` has FILE_ATTRIBUTE_REPARSE_POINT, else 0.
    pub reparse_tag: u32,
    /// The path Windows resolves the object to, with every *ancestor* junction, symbolic link
    /// and mount point resolved (the object itself is not followed), as a drive-letter path
    /// without the `\\?\` prefix where one exists.
    pub final_path: PathBuf,
}

impl PathInfo {
    pub fn is_directory(&self) -> bool {
        self.attributes & 0x10 != 0
    }
    pub fn is_reparse_point(&self) -> bool {
        self.attributes & 0x400 != 0
    }
}

/// Inspects `path` without following it if it is itself a link.
pub fn inspect_no_follow(path: &Path) -> Result<PathInfo, OsError> {
    let handle = open_no_follow(&verbatim(path), FILE_READ_ATTRIBUTES)?;
    let identity = identity_of_handle(&handle)?;
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `tag` is a correctly sized out-buffer for FileAttributeTagInfo.
    unsafe {
        GetFileInformationByHandleEx(
            handle::raw(&handle),
            FileAttributeTagInfo,
            (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    }
    .context("GetFileInformationByHandleEx(FileAttributeTagInfo)")?;
    let final_path = final_path_of_handle(&handle)?;
    Ok(PathInfo { identity, attributes: tag.FileAttributes, reparse_tag: tag.ReparseTag, final_path })
}

/// The normalised final path of an open handle, drive-letter form, without `\\?\`.
pub fn final_path_of_handle(handle: &OwnedHandle) -> Result<PathBuf, OsError> {
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: the buffer is valid for its length.
        let len = unsafe { GetFinalPathNameByHandleW(handle::raw(handle), &mut buffer, windows::Win32::Storage::FileSystem::GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0)) }
            as usize;
        if len == 0 {
            return Err(OsError::last("GetFinalPathNameByHandleW"));
        }
        if len < buffer.len() {
            buffer.truncate(len);
            break;
        }
        buffer.resize(len + 1, 0);
    }
    Ok(strip_verbatim(&PathBuf::from(OsString::from_wide(&buffer))))
}

/// Removes a `\\?\` or `\\?\UNC\` prefix for display and comparison.
pub fn strip_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Creates an NTFS junction (mount-point reparse point) at `link` pointing to `target`.
/// Junctions do not require administrator rights or developer mode. `target` must be absolute.
pub fn create_junction(link: &Path, target: &Path) -> std::io::Result<()> {
    let target = &strip_verbatim(target);
    std::fs::create_dir(link)?;
    // NT namespace form `\??\C:\target` (string concatenation: `Path::join` would drop the
    // prefix because the target is absolute).
    let substitute: Vec<u16> = r"\??\".encode_utf16().chain(target.as_os_str().encode_wide()).collect();
    let print: Vec<u16> = target.as_os_str().encode_wide().collect();

    // REPARSE_DATA_BUFFER, MountPointReparseBuffer variant, built field by field.
    let path_bytes = (substitute.len() + 1 + print.len() + 1) * 2;
    let data_len = 8 + path_bytes; // four u16 offset/length fields + path buffer
    let mut buf: Vec<u8> = Vec::with_capacity(8 + data_len);
    buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend_from_slice(&(data_len as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    buf.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
    buf.extend_from_slice(&((substitute.len() * 2) as u16).to_le_bytes());
    buf.extend_from_slice(&(((substitute.len() + 1) * 2) as u16).to_le_bytes()); // PrintNameOffset
    buf.extend_from_slice(&((print.len() * 2) as u16).to_le_bytes());
    for c in substitute.iter().chain(&[0u16]).chain(print.iter()).chain(&[0u16]) {
        buf.extend_from_slice(&c.to_le_bytes());
    }

    let link_z: Vec<u16> = link.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: link_z is NUL-terminated and outlives the call; the handle is closed below.
    let handle: HANDLE = unsafe {
        CreateFileW(
            PCWSTR(link_z.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(std::io::Error::other)?;
    let mut returned = 0u32;
    // SAFETY: buf is a correctly laid out REPARSE_DATA_BUFFER that outlives the call.
    let result = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            Some(buf.as_ptr().cast()),
            buf.len() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    };
    // SAFETY: the handle was opened above and is not used afterwards.
    unsafe { CloseHandle(handle) }.map_err(std::io::Error::other)?;
    result.map_err(std::io::Error::other)
}

/// Whether the calling thread (or the client it impersonates) can see `path`: its attributes
/// can be read. Used to show a caller only what it could find itself.
pub fn visible(path: &Path) -> bool {
    let w: Vec<u16> = verbatim(path).as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: NUL-terminated path.
    let attributes = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(PCWSTR(w.as_ptr())) };
    attributes != windows::Win32::Storage::FileSystem::INVALID_FILE_ATTRIBUTES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_ids() {
        let mut ntfs = [0u8; 16];
        ntfs[0] = 5;
        assert_eq!(compact_file_id(&ntfs), vec![5, 0, 0, 0, 0, 0, 0, 0]);
        let mut refs = ntfs;
        refs[15] = 1;
        assert_eq!(compact_file_id(&refs).len(), 16);
    }

    #[test]
    fn verbatim_forms() {
        assert_eq!(verbatim(Path::new(r"C:\a\b")), PathBuf::from(r"\\?\C:\a\b"));
        assert_eq!(verbatim(Path::new(r"\\?\C:\a")), PathBuf::from(r"\\?\C:\a"));
        assert_eq!(verbatim(Path::new(r"\\?\Volume{x}\")), PathBuf::from(r"\\?\Volume{x}\"));
        assert_eq!(verbatim(Path::new(r"\\srv\share\x")), PathBuf::from(r"\\?\UNC\srv\share\x"));
        assert_eq!(verbatim(Path::new("C:/a/b")), PathBuf::from(r"\\?\C:\a\b"));
    }

    #[test]
    fn identity_is_stable_and_distinguishes_files() {
        let dir = std::env::temp_dir();
        let a = file_identity(&dir).unwrap();
        let b = file_identity(&dir).unwrap();
        assert_eq!(a, b);
        let windir = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert_ne!(file_identity(&windir).unwrap().file_id, a.file_id);
    }
}
