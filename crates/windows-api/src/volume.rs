//! Local volume discovery: mount points, file system, capacity, physical disk and device kind,
//! and the NTFS/ReFS change journal state.

use std::os::windows::io::OwnedHandle;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_FILES};
use windows::Win32::Storage::FileSystem::{
    BusTypeNvme, CreateFileW, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE, FindFirstVolumeW,
    FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, GetVolumePathNamesForVolumeNameW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, FSCTL_QUERY_USN_JOURNAL, IOCTL_STORAGE_QUERY_PROPERTY,
    PropertyStandardQuery, STORAGE_ADAPTER_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageAdapterProperty, StorageDeviceSeekPenaltyProperty, USN_JOURNAL_DATA_V0,
    VOLUME_DISK_EXTENTS,
};

use crate::fs::{FileIdentity, file_identity};
use crate::{Context, OsError, handle, wide};

/// `GetDriveTypeW` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveType {
    Unknown,
    NoRootDirectory,
    Removable,
    Fixed,
    Remote,
    CdRom,
    RamDisk,
}

impl DriveType {
    fn from_raw(value: u32) -> Self {
        match value {
            1 => Self::NoRootDirectory,
            2 => Self::Removable,
            3 => Self::Fixed,
            4 => Self::Remote,
            5 => Self::CdRom,
            6 => Self::RamDisk,
            _ => Self::Unknown,
        }
    }
}

/// Storage class used to choose scan concurrency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    Hdd,
    Ssd,
    Nvme,
    Removable,
    Unknown,
}

impl DeviceKind {
    /// The value stored in `volumes.device_kind`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hdd => "hdd",
            Self::Ssd => "ssd",
            Self::Nvme => "nvme",
            Self::Removable => "removable",
            Self::Unknown => "unknown",
        }
    }
}

/// `GetVolumeInformationW` file-system flags used by the indexer.
pub mod fs_flags {
    pub const FILE_FILE_COMPRESSION: u32 = 0x0000_0010;
    pub const FILE_SUPPORTS_SPARSE_FILES: u32 = 0x0000_0040;
    pub const FILE_SUPPORTS_REPARSE_POINTS: u32 = 0x0000_0080;
    pub const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
    pub const FILE_SUPPORTS_HARD_LINKS: u32 = 0x0040_0000;
    pub const FILE_SUPPORTS_OPEN_BY_FILE_ID: u32 = 0x0100_0000;
    pub const FILE_SUPPORTS_USN_JOURNAL: u32 = 0x0200_0000;
}

/// A local volume as reported by the system. Fields that could not be read are `None`, and the
/// reason is kept in `problems` rather than aborting discovery.
#[derive(Debug, Clone)]
pub struct VolumeInfo {
    /// `\\?\Volume{GUID}\`
    pub guid_path: String,
    /// Drive letters and folder mount points, e.g. `C:\`, `D:\Mounts\Data\`.
    pub mount_paths: Vec<String>,
    pub drive_type: DriveType,
    pub filesystem: Option<String>,
    pub label: Option<String>,
    pub filesystem_flags: u32,
    /// Root directory identity; its `volume_serial` is the 64-bit serial number.
    pub root: Option<FileIdentity>,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub physical_disks: Vec<u32>,
    pub device_kind: DeviceKind,
    pub problems: Vec<String>,
}

/// Lists every local volume, including volumes without a drive letter.
/// The `\\?\Volume{GUID}\` path of the volume holding `path`.
pub fn volume_of_path(path: &Path) -> Result<String, OsError> {
    let name = wide::WideZ::new(path);
    let mut mount = vec![0u16; 1024];
    // SAFETY: both buffers are valid for their lengths; `name` is NUL-terminated.
    unsafe { GetVolumePathNameW(name.as_pcwstr(), &mut mount) }.context("GetVolumePathNameW")?;
    let mut guid = vec![0u16; 64];
    // SAFETY: `mount` is NUL-terminated by the previous call; `guid` holds 50 characters plus NUL.
    unsafe { GetVolumeNameForVolumeMountPointW(windows::core::PCWSTR(mount.as_ptr()), &mut guid) }
        .context("GetVolumeNameForVolumeMountPointW")?;
    let len = guid.iter().position(|c| *c == 0).unwrap_or(guid.len());
    Ok(String::from_utf16_lossy(&guid[..len]))
}

pub fn enumerate_volumes() -> Result<Vec<VolumeInfo>, OsError> {
    let mut volumes = Vec::new();
    let mut name = [0u16; 64];
    // SAFETY: the buffer is writable; the search handle is closed below.
    let search = unsafe { FindFirstVolumeW(&mut name) }.context("FindFirstVolumeW")?;
    loop {
        let guid_path = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())]);
        volumes.push(describe_volume(&guid_path));
        // SAFETY: valid search handle and writable buffer.
        match unsafe { FindNextVolumeW(search, &mut name) } {
            Ok(()) => continue,
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => break,
            Err(e) => {
                // SAFETY: the search handle is valid and closed once.
                let _ = unsafe { FindVolumeClose(search) };
                return Err(OsError::new("FindNextVolumeW", e));
            }
        }
    }
    // SAFETY: the search handle is valid and closed once.
    unsafe { FindVolumeClose(search) }.context("FindVolumeClose")?;
    Ok(volumes)
}

/// Gathers everything known about one volume; failures become `problems`.
pub fn describe_volume(guid_path: &str) -> VolumeInfo {
    let mut problems = Vec::new();
    let root = wide::WideZ::new(guid_path);

    let mount_paths = mount_paths(guid_path).unwrap_or_else(|e| {
        problems.push(e.to_string());
        Vec::new()
    });
    // SAFETY: root is NUL-terminated.
    let drive_type = DriveType::from_raw(unsafe { GetDriveTypeW(root.as_pcwstr()) });

    let mut label = [0u16; 261];
    let mut fs_name = [0u16; 261];
    let mut serial = 0u32;
    let mut max_component = 0u32;
    let mut flags = 0u32;
    // SAFETY: all buffers are writable and sized as declared.
    let info = unsafe {
        GetVolumeInformationW(
            root.as_pcwstr(),
            Some(&mut label),
            Some(&mut serial),
            Some(&mut max_component),
            Some(&mut flags),
            Some(&mut fs_name),
        )
    };
    let (filesystem, label) = match info {
        Ok(()) => (Some(from_buffer(&fs_name)), Some(from_buffer(&label)).filter(|l| !l.is_empty())),
        Err(e) => {
            problems.push(format!("GetVolumeInformationW failed: {e}"));
            (None, None)
        }
    };

    let root_identity = if filesystem.is_some() {
        file_identity(Path::new(guid_path)).map_err(|e| problems.push(e.to_string())).ok()
    } else {
        None
    };

    let (mut total_bytes, mut free_bytes) = (None, None);
    if filesystem.is_some() {
        let (mut total, mut free) = (0u64, 0u64);
        // SAFETY: out-parameters are valid.
        match unsafe { GetDiskFreeSpaceExW(root.as_pcwstr(), None, Some(&mut total), Some(&mut free)) } {
            Ok(()) => (total_bytes, free_bytes) = (Some(total), Some(free)),
            Err(e) => problems.push(format!("GetDiskFreeSpaceExW failed: {e}")),
        }
    }

    let physical_disks = disk_numbers(guid_path).unwrap_or_else(|e| {
        problems.push(e.to_string());
        Vec::new()
    });
    let device_kind = if drive_type == DriveType::Removable {
        DeviceKind::Removable
    } else {
        physical_disks.first().map_or(DeviceKind::Unknown, |&disk| device_kind_of_disk(disk))
    };

    VolumeInfo {
        guid_path: guid_path.to_owned(),
        mount_paths,
        drive_type,
        filesystem,
        label,
        filesystem_flags: flags,
        root: root_identity,
        total_bytes,
        free_bytes,
        physical_disks,
        device_kind,
        problems,
    }
}

fn from_buffer(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())])
}

fn mount_paths(guid_path: &str) -> Result<Vec<String>, OsError> {
    let name = wide::WideZ::new(guid_path);
    let mut buf = vec![0u16; 256];
    loop {
        let mut needed = 0u32;
        // SAFETY: buf is writable for its length; `needed` receives the required length.
        match unsafe { GetVolumePathNamesForVolumeNameW(name.as_pcwstr(), Some(&mut buf), &mut needed) } {
            Ok(()) => break,
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => buf.resize(needed as usize, 0),
            Err(e) => return Err(OsError::new("GetVolumePathNamesForVolumeNameW", e)),
        }
    }
    // A double-NUL-terminated list of strings.
    Ok(buf.split(|&c| c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
}

/// Opens a device for IOCTLs that need no data access (access mask 0).
fn open_device(path: &str) -> Result<OwnedHandle, OsError> {
    let name = wide::WideZ::new(path);
    // SAFETY: name is NUL-terminated; the handle is wrapped immediately.
    let raw = unsafe {
        CreateFileW(
            name.as_pcwstr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .context("CreateFileW(device)")?;
    // SAFETY: CreateFileW succeeded; the handle has no other owner.
    Ok(unsafe { handle::owned(raw) })
}

/// The volume device path without the trailing backslash: `\\.\Volume{GUID}`.
pub(crate) fn device_path(guid_path: &str) -> String {
    guid_path.trim_end_matches('\\').replacen(r"\\?\", r"\\.\", 1)
}

fn disk_numbers(guid_path: &str) -> Result<Vec<u32>, OsError> {
    let device = open_device(&device_path(guid_path))?;
    // Room for 32 extents (spanned/striped volumes); 8-byte aligned.
    let mut buf = vec![0u64; (size_of::<VOLUME_DISK_EXTENTS>() + 32 * 24).div_ceil(8)];
    let mut returned = 0u32;
    // SAFETY: the output buffer is writable for its byte length.
    unsafe {
        DeviceIoControl(
            handle::raw(&device),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            Some(&mut returned),
            None,
        )
    }
    .context("IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS")?;
    // SAFETY: the buffer holds a VOLUME_DISK_EXTENTS with NumberOfDiskExtents entries, bounded
    // by the buffer size checked below.
    let extents = unsafe {
        let header = &*(buf.as_ptr().cast::<VOLUME_DISK_EXTENTS>());
        let count = (header.NumberOfDiskExtents as usize).min(32);
        std::slice::from_raw_parts(header.Extents.as_ptr(), count)
    };
    let mut disks: Vec<u32> = extents.iter().map(|e| e.DiskNumber).collect();
    disks.sort_unstable();
    disks.dedup();
    Ok(disks)
}

/// Classifies a physical disk. Errors map to `Unknown` (the caller then uses SSD defaults).
pub fn device_kind_of_disk(disk: u32) -> DeviceKind {
    let Ok(device) = open_device(&format!(r"\\.\PhysicalDrive{disk}")) else { return DeviceKind::Unknown };
    let mut seek = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let seek_known = storage_property(&device, StorageDeviceSeekPenaltyProperty, &mut seek).is_ok();
    let mut adapter = STORAGE_ADAPTER_DESCRIPTOR::default();
    let adapter_known = storage_property(&device, StorageAdapterProperty, &mut adapter).is_ok();
    classify(
        seek_known.then_some(seek.IncursSeekPenalty != 0),
        adapter_known.then_some(u32::from(adapter.BusType) == BusTypeNvme.0 as u32),
    )
}

/// Pure classification from the two storage queries.
pub fn classify(incurs_seek_penalty: Option<bool>, is_nvme: Option<bool>) -> DeviceKind {
    match (incurs_seek_penalty, is_nvme) {
        (_, Some(true)) => DeviceKind::Nvme,
        (Some(true), _) => DeviceKind::Hdd,
        (Some(false), _) => DeviceKind::Ssd,
        (None, _) => DeviceKind::Unknown,
    }
}

fn storage_property<T>(
    device: &OwnedHandle,
    property: windows::Win32::System::Ioctl::STORAGE_PROPERTY_ID,
    out: &mut T,
) -> Result<(), OsError> {
    let query = STORAGE_PROPERTY_QUERY { PropertyId: property, QueryType: PropertyStandardQuery, ..Default::default() };
    let mut returned = 0u32;
    // SAFETY: input and output buffers are valid for their declared sizes.
    unsafe {
        DeviceIoControl(
            handle::raw(device),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some((out as *mut T).cast()),
            size_of::<T>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .context("IOCTL_STORAGE_QUERY_PROPERTY")
}

/// The change journal's identity and position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsnJournalState {
    pub journal_id: u64,
    pub first_usn: i64,
    pub next_usn: i64,
    pub lowest_valid_usn: i64,
}

/// Queries the USN change journal of a volume. Requires administrator rights; returns the
/// operating-system error otherwise (e.g. access denied, or `ERROR_JOURNAL_NOT_ACTIVE`).
pub fn query_usn_journal(guid_path: &str) -> Result<UsnJournalState, OsError> {
    let name = wide::WideZ::new(device_path(guid_path));
    // SAFETY: name is NUL-terminated; the handle is wrapped immediately.
    let raw = unsafe {
        CreateFileW(
            name.as_pcwstr(),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .context("CreateFileW(volume)")?;
    // SAFETY: CreateFileW succeeded; the handle has no other owner.
    let volume = unsafe { handle::owned(raw) };
    let mut data = USN_JOURNAL_DATA_V0::default();
    let mut returned = 0u32;
    // SAFETY: the output buffer is a USN_JOURNAL_DATA_V0 of the declared size.
    unsafe {
        DeviceIoControl(
            handle::raw(&volume),
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some((&mut data as *mut USN_JOURNAL_DATA_V0).cast()),
            size_of::<USN_JOURNAL_DATA_V0>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .context("FSCTL_QUERY_USN_JOURNAL")?;
    Ok(UsnJournalState {
        journal_id: data.UsnJournalID,
        first_usn: data.FirstUsn,
        next_usn: data.NextUsn,
        lowest_valid_usn: data.LowestValidUsn,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_classification() {
        assert_eq!(classify(Some(true), Some(false)), DeviceKind::Hdd);
        assert_eq!(classify(Some(false), Some(false)), DeviceKind::Ssd);
        assert_eq!(classify(Some(false), Some(true)), DeviceKind::Nvme);
        assert_eq!(classify(None, Some(true)), DeviceKind::Nvme);
        assert_eq!(classify(None, None), DeviceKind::Unknown);
        assert_eq!(classify(None, Some(false)), DeviceKind::Unknown);
    }

    #[test]
    fn device_paths_drop_the_verbatim_prefix_and_trailing_slash() {
        assert_eq!(device_path(r"\\?\Volume{abc}\"), r"\\.\Volume{abc}");
    }
}
