//! Security descriptors for the manager's own data directories.
//!
//! The index, backups and quarantine must be readable and writable only by LocalSystem and
//! Administrators. `%ProgramData%` lets standard users create folders, so a pre-existing
//! directory at our path is treated as hostile until proven otherwise: it must be a real
//! directory (not a junction or symbolic link), and its owner and DACL are reset when they are
//! not exactly ours.

use std::os::windows::io::OwnedHandle;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetSecurityInfo,
};
use windows::Win32::Security::{
    ACL, CreateWellKnownSid, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, IsWellKnownSid,
    OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, WinBuiltinAdministratorsSid,
    WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    WRITE_OWNER,
};
use windows::core::{BOOL, HSTRING, PWSTR};

use crate::handle::{self, LocalBox};
use crate::privilege::{Privilege, PrivilegeGuard};
use crate::{Context, OsError, wide};

/// Protected DACL (no inheritance from the parent): full control for SYSTEM and Administrators,
/// inherited by all files and subdirectories. Nobody else has any access.
pub const ADMIN_ONLY_DACL_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// The S-1-5-80 service SID of TrustedInstaller.
const TRUSTED_INSTALLER_SID: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryOutcome {
    /// Newly created with the admin-only descriptor.
    Created,
    /// Existed with a trusted owner and exactly the admin-only DACL.
    AlreadySecure,
    /// Existed with an untrusted owner or a different DACL; owner and DACL were reset.
    Repaired,
}

#[derive(Debug, thiserror::Error)]
pub enum SecureDirectoryError {
    #[error("the path is a junction or symbolic link, not a directory")]
    ReparsePoint,
    #[error("the path exists but is not a directory")]
    NotADirectory,
    #[error("the directory could not be secured: owner is still {0}")]
    UntrustedOwner(String),
    #[error(transparent)]
    Os(#[from] OsError),
}

/// Owner of a file-system object, classified for trust decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerKind {
    LocalSystem,
    Administrators,
    TrustedInstaller,
    /// Any other SID, in string form.
    Other(String),
}

impl OwnerKind {
    /// Only these owners cannot be impersonated by unelevated code. An ordinary user (even an
    /// administrator's unelevated session) as owner could rewrite the DACL.
    pub fn is_trusted(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

/// Creates a single directory with the admin-only descriptor. Fails if anything exists at `path`.
pub fn create_admin_only_directory(path: &Path) -> Result<(), OsError> {
    let descriptor = parse_sddl(ADMIN_ONLY_DACL_SDDL)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: BOOL(0),
    };
    // SAFETY: the path HSTRING and the descriptor live until the call returns.
    unsafe { CreateDirectoryW(wide::WideZ::new(path).as_pcwstr(), Some(&attributes)) }.context("CreateDirectoryW")
}

/// Makes `path` a real directory owned by a trusted principal with exactly [`ADMIN_ONLY_DACL_SDDL`].
/// The parent directory must exist. Requires an elevated token to change the owner.
pub fn ensure_admin_only_directory(path: &Path) -> Result<DirectoryOutcome, SecureDirectoryError> {
    let created = match create_admin_only_directory(path) {
        Ok(()) => true,
        Err(e) if e.win32_code() == Some(ERROR_ALREADY_EXISTS.0) => false,
        Err(e) => return Err(e.into()),
    };

    // Open without following reparse points, so a planted junction is inspected, not traversed.
    let dir = open_for_security(path, READ_CONTROL.0)?;
    check_is_plain_directory(&dir)?;
    let owner = owner_of_handle(&dir)?;
    let dacl = dacl_sddl_of_handle(&dir)?;
    if owner.is_trusted() && dacl == ADMIN_ONLY_DACL_SDDL {
        return Ok(if created { DirectoryOutcome::Created } else { DirectoryOutcome::AlreadySecure });
    }
    drop(dir);

    // Taking ownership of a directory someone else owns needs SeTakeOwnershipPrivilege; setting
    // the owner to Administrators needs SeRestorePrivilege unless the group is the token owner.
    // Both are held by elevated administrators and are absent from unelevated tokens.
    let _take = PrivilegeGuard::enable(Privilege::TakeOwnership).ok();
    let _restore = PrivilegeGuard::enable(Privilege::Restore).ok();
    let dir = open_for_security(path, READ_CONTROL.0 | WRITE_DAC.0 | WRITE_OWNER.0)?;
    // Re-check on the handle that is modified: the path may have been swapped meanwhile.
    check_is_plain_directory(&dir)?;
    reset_owner_and_dacl(&dir)?;
    let owner = owner_of_handle(&dir)?;
    if !owner.is_trusted() {
        return Err(SecureDirectoryError::UntrustedOwner(format!("{owner:?}")));
    }
    Ok(if created { DirectoryOutcome::Created } else { DirectoryOutcome::Repaired })
}

/// The DACL of `path` in SDDL form (e.g. `D:P(A;OICI;FA;;;SY)`), for reporting and verification.
///
/// Uses `GetNamedSecurityInfoW`, which needs only `READ_CONTROL` (implicitly granted to the
/// owner) but follows reparse points. Decisions that must not follow links use the handle-based
/// checks inside [`ensure_admin_only_directory`].
pub fn dacl_sddl(path: &Path) -> Result<String, OsError> {
    let descriptor = named_security_info(path, DACL_SECURITY_INFORMATION, None)?;
    descriptor_to_sddl(&descriptor, DACL_SECURITY_INFORMATION)
}

/// The owner of `path`, for reporting and verification. Follows reparse points like [`dacl_sddl`].
pub fn owner_kind(path: &Path) -> Result<OwnerKind, OsError> {
    let mut owner = PSID::default();
    let _descriptor = named_security_info(path, OWNER_SECURITY_INFORMATION, Some(&mut owner))?;
    // SAFETY: `owner` points into `_descriptor`, which is alive.
    unsafe { classify_sid(owner) }
}

fn named_security_info(
    path: &Path,
    info: OBJECT_SECURITY_INFORMATION,
    owner: Option<&mut PSID>,
) -> Result<LocalBox, OsError> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let name = wide::WideZ::new(path);
    // SAFETY: name is NUL-terminated and alive; out-parameters are valid; the descriptor is
    // LocalAlloc-ed and owned by the returned LocalBox (the owner SID points into it).
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_pcwstr(),
            SE_FILE_OBJECT,
            info,
            owner.map(|o| o as *mut PSID),
            None,
            None,
            None,
            &mut descriptor,
        )
    };
    if status.is_err() {
        return Err(OsError::from_win32("GetNamedSecurityInfoW", status));
    }
    Ok(LocalBox(descriptor.0))
}

fn descriptor_to_sddl(descriptor: &LocalBox, info: OBJECT_SECURITY_INFORMATION) -> Result<String, OsError> {
    let mut text = PWSTR::null();
    // SAFETY: descriptor is valid; the output string is LocalAlloc-ed and freed by LocalBox.
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            PSECURITY_DESCRIPTOR(descriptor.0),
            SDDL_REVISION_1,
            info,
            &mut text,
            None,
        )
    }
    .context("ConvertSecurityDescriptorToStringSecurityDescriptorW")?;
    let _free = LocalBox(text.0.cast());
    // SAFETY: the API returned a NUL-terminated string.
    Ok(unsafe { wide::from_pwstr(text) })
}

fn open_for_security(path: &Path, access: u32) -> Result<OwnedHandle, OsError> {
    // SAFETY: path HSTRING lives for the call; the returned handle is wrapped immediately.
    let raw = unsafe {
        CreateFileW(
            wide::WideZ::new(path).as_pcwstr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .context("CreateFileW")?;
    // SAFETY: CreateFileW succeeded and returned a new handle with no other owner.
    Ok(unsafe { handle::owned(raw) })
}

fn check_is_plain_directory(dir: &OwnedHandle) -> Result<(), SecureDirectoryError> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `info` is a valid out-parameter; the handle is open.
    unsafe { GetFileInformationByHandle(handle::raw(dir), &mut info) }.context("GetFileInformationByHandle")?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(SecureDirectoryError::ReparsePoint);
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Err(SecureDirectoryError::NotADirectory);
    }
    Ok(())
}

fn reset_owner_and_dacl(dir: &OwnedHandle) -> Result<(), OsError> {
    let descriptor = parse_sddl(ADMIN_ONLY_DACL_SDDL)?;
    let mut present = BOOL(0);
    let mut defaulted = BOOL(0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: descriptor is a valid self-relative descriptor; dacl points into it and is used
    // only while `descriptor` is alive.
    unsafe { GetSecurityDescriptorDacl(PSECURITY_DESCRIPTOR(descriptor.0), &mut present, &mut dacl, &mut defaulted) }
        .context("GetSecurityDescriptorDacl")?;

    let mut admins = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = admins.len() as u32;
    let admins_sid = PSID(admins.as_mut_ptr().cast());
    // SAFETY: `admins` is a writable SID buffer of the maximum SID size.
    unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(admins_sid), &mut size) }
        .context("CreateWellKnownSid")?;

    let info: OBJECT_SECURITY_INFORMATION =
        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    // SAFETY: SIDs and ACL are valid for the duration of the call.
    let status = unsafe {
        SetSecurityInfo(handle::raw(dir), SE_FILE_OBJECT, info, Some(admins_sid), None, Some(dacl), None)
    };
    if status.is_err() {
        return Err(OsError::from_win32("SetSecurityInfo", status));
    }
    Ok(())
}

fn dacl_sddl_of_handle(handle: &OwnedHandle) -> Result<String, OsError> {
    let descriptor = security_info(handle::raw(handle), DACL_SECURITY_INFORMATION)?;
    descriptor_to_sddl(&descriptor, DACL_SECURITY_INFORMATION)
}

fn owner_of_handle(handle: &OwnedHandle) -> Result<OwnerKind, OsError> {
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: out-parameters are valid; the descriptor is LocalAlloc-ed and freed below, and
    // `owner` points into it.
    let status = unsafe {
        GetSecurityInfo(
            handle::raw(handle),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut descriptor),
        )
    };
    if status.is_err() {
        return Err(OsError::from_win32("GetSecurityInfo", status));
    }
    let _free = LocalBox(descriptor.0);
    // SAFETY: `owner` points into the descriptor, which is alive.
    unsafe { classify_sid(owner) }
}

/// # Safety
/// `sid` must point to a valid SID.
unsafe fn classify_sid(sid: PSID) -> Result<OwnerKind, OsError> {
    // SAFETY: guaranteed by the caller.
    if unsafe { IsWellKnownSid(sid, WinLocalSystemSid) }.as_bool() {
        return Ok(OwnerKind::LocalSystem);
    }
    // SAFETY: guaranteed by the caller.
    if unsafe { IsWellKnownSid(sid, WinBuiltinAdministratorsSid) }.as_bool() {
        return Ok(OwnerKind::Administrators);
    }
    let mut text = PWSTR::null();
    // SAFETY: valid SID; the output string is LocalAlloc-ed and freed by LocalBox.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.context("ConvertSidToStringSidW")?;
    let _free = LocalBox(text.0.cast());
    // SAFETY: the API returned a NUL-terminated string.
    let text = unsafe { wide::from_pwstr(text) };
    Ok(if text == TRUSTED_INSTALLER_SID { OwnerKind::TrustedInstaller } else { OwnerKind::Other(text) })
}

fn security_info(handle: HANDLE, info: OBJECT_SECURITY_INFORMATION) -> Result<LocalBox, OsError> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: out-parameter is valid; ownership of the allocation passes to LocalBox.
    let status = unsafe { GetSecurityInfo(handle, SE_FILE_OBJECT, info, None, None, None, None, Some(&mut descriptor)) };
    if status.is_err() {
        return Err(OsError::from_win32("GetSecurityInfo", status));
    }
    Ok(LocalBox(descriptor.0))
}

fn parse_sddl(sddl: &str) -> Result<LocalBox, OsError> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the SDDL HSTRING lives for the call; the result is LocalAlloc-ed and owned by LocalBox.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut descriptor, None)
    }
    .context("ConvertStringSecurityDescriptorToSecurityDescriptorW")?;
    Ok(LocalBox(descriptor.0))
}
