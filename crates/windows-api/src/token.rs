//! Access-token inspection: elevation, integrity level, privileges and group membership.

use std::os::windows::io::OwnedHandle;

use windows::Win32::Foundation::{ERROR_BAD_LENGTH, ERROR_INSUFFICIENT_BUFFER, HANDLE, LUID};
use windows::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    LookupPrivilegeNameW, PSID, SE_PRIVILEGE_ENABLED, SE_PRIVILEGE_ENABLED_BY_DEFAULT, SE_PRIVILEGE_REMOVED,
    SECURITY_MAX_SID_SIZE, TOKEN_ACCESS_MASK, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_INFORMATION_CLASS,
    TOKEN_MANDATORY_LABEL, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenElevation, TokenElevationType,
    TokenElevationTypeFull, TokenElevationTypeLimited, TokenIntegrityLevel,
    TokenPrivileges, WinBuiltinAdministratorsSid,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::{Context, OsError, handle};

/// How the token was produced with respect to User Account Control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevationType {
    /// UAC disabled, or a standard user, or the built-in Administrator: no linked token.
    Default,
    /// The elevated half of a split admin token.
    Full,
    /// The filtered (unelevated) half of a split admin token.
    Limited,
}

/// Mandatory integrity level of a token, ordered from least to most trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IntegrityLevel {
    Untrusted,
    Low,
    Medium,
    MediumPlus,
    High,
    System,
    Protected,
}

impl IntegrityLevel {
    /// Maps a mandatory-label RID to a level; RIDs between the well-known values round down.
    pub fn from_rid(rid: u32) -> Self {
        match rid {
            0x0000..0x1000 => Self::Untrusted,
            0x1000..0x2000 => Self::Low,
            0x2000..0x2100 => Self::Medium,
            0x2100..0x3000 => Self::MediumPlus,
            0x3000..0x4000 => Self::High,
            0x4000..0x5000 => Self::System,
            _ => Self::Protected,
        }
    }
}

/// One privilege present in a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivilegeState {
    pub name: String,
    pub enabled: bool,
    pub enabled_by_default: bool,
}

/// Facts about the current process token that decide whether the manager may initialise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElevationStatus {
    pub elevated: bool,
    pub elevation_type: ElevationType,
    pub integrity: IntegrityLevel,
    pub administrators_member: bool,
}

/// Why the current token is not acceptable for the elevated manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ElevationRefusal {
    #[error("the process is not running with administrator rights (token is not elevated)")]
    NotElevated,
    #[error("the administrator token is filtered by User Account Control")]
    FilteredToken,
    #[error("the process integrity level is below High")]
    IntegrityTooLow,
    #[error("the token is not an active member of the Administrators group")]
    NotAdministrator,
}

impl ElevationStatus {
    /// Decides whether these facts describe a fully elevated administrator token.
    pub fn verdict(&self) -> Result<(), ElevationRefusal> {
        if self.elevation_type == ElevationType::Limited {
            return Err(ElevationRefusal::FilteredToken);
        }
        if !self.elevated {
            return Err(ElevationRefusal::NotElevated);
        }
        if self.integrity < IntegrityLevel::High {
            return Err(ElevationRefusal::IntegrityTooLow);
        }
        if !self.administrators_member {
            return Err(ElevationRefusal::NotAdministrator);
        }
        Ok(())
    }
}

/// Reads the current process token's elevation facts.
pub fn current_elevation_status() -> Result<ElevationStatus, OsError> {
    let token = Token::current_process()?;
    Ok(ElevationStatus {
        elevated: token.is_elevated()?,
        elevation_type: token.elevation_type()?,
        integrity: token.integrity_level()?,
        administrators_member: current_thread_is_administrators_member()?,
    })
}

/// An open access token, closed on drop.
#[derive(Debug)]
pub struct Token {
    handle: OwnedHandle,
}

impl Token {
    /// Opens the current process token for querying.
    pub fn current_process() -> Result<Self, OsError> {
        Self::open_current_process(TOKEN_QUERY)
    }

    pub(crate) fn open_current_process(access: TOKEN_ACCESS_MASK) -> Result<Self, OsError> {
        let mut raw = HANDLE::default();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; `raw` receives a new handle on success.
        unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut raw) }.context("OpenProcessToken")?;
        // SAFETY: OpenProcessToken succeeded, so `raw` is a fresh handle owned by nobody else.
        Ok(Self { handle: unsafe { handle::owned(raw) } })
    }

    /// Opens another process's token for querying (used to check named-pipe clients).
    pub fn of_process(pid: u32) -> Result<Self, OsError> {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        // SAFETY: plain query-only open; the handle is wrapped immediately.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.context("OpenProcess")?;
        // SAFETY: OpenProcess succeeded.
        let process = unsafe { handle::owned(process) };
        let mut raw = HANDLE::default();
        // SAFETY: valid process handle; `raw` receives a new handle on success.
        unsafe { OpenProcessToken(handle::raw(&process), TOKEN_QUERY, &mut raw) }.context("OpenProcessToken")?;
        // SAFETY: as above.
        Ok(Self { handle: unsafe { handle::owned(raw) } })
    }

    pub(crate) fn raw(&self) -> HANDLE {
        handle::raw(&self.handle)
    }

    /// `TokenElevation`: whether the token has elevated rights.
    pub fn is_elevated(&self) -> Result<bool, OsError> {
        let buf = self.information(TokenElevation)?;
        // SAFETY: the buffer holds a TOKEN_ELEVATION written by GetTokenInformation and is aligned to 8.
        let value = unsafe { &*(buf.as_ptr().cast::<TOKEN_ELEVATION>()) };
        Ok(value.TokenIsElevated != 0)
    }

    /// `TokenElevationType`.
    pub fn elevation_type(&self) -> Result<ElevationType, OsError> {
        let buf = self.information(TokenElevationType)?;
        // SAFETY: the buffer holds a TOKEN_ELEVATION_TYPE written by GetTokenInformation.
        let value = unsafe { *(buf.as_ptr().cast::<TOKEN_ELEVATION_TYPE>()) };
        Ok(if value == TokenElevationTypeFull {
            ElevationType::Full
        } else if value == TokenElevationTypeLimited {
            ElevationType::Limited
        } else {
            ElevationType::Default
        })
    }

    /// `TokenIntegrityLevel`, from the last sub-authority of the mandatory label SID.
    pub fn integrity_level(&self) -> Result<IntegrityLevel, OsError> {
        let buf = self.information(TokenIntegrityLevel)?;
        // SAFETY: the buffer holds a TOKEN_MANDATORY_LABEL whose SID points into the same buffer,
        // which stays alive for this whole function.
        let rid = unsafe {
            let label = &*(buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>());
            let sid = label.Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            *GetSidSubAuthority(sid, u32::from(count.saturating_sub(1)))
        };
        Ok(IntegrityLevel::from_rid(rid))
    }

    /// `TokenPrivileges`: every privilege held, with names and state. Removed privileges are omitted.
    pub fn privileges(&self) -> Result<Vec<PrivilegeState>, OsError> {
        let buf = self.information(TokenPrivileges)?;
        // SAFETY: the buffer holds a TOKEN_PRIVILEGES with PrivilegeCount trailing entries,
        // all inside the buffer GetTokenInformation sized.
        let entries = unsafe {
            let header = &*(buf.as_ptr().cast::<TOKEN_PRIVILEGES>());
            std::slice::from_raw_parts(header.Privileges.as_ptr(), header.PrivilegeCount as usize)
        };
        let mut result = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.Attributes.contains(SE_PRIVILEGE_REMOVED) {
                continue;
            }
            result.push(PrivilegeState {
                name: privilege_name(&entry.Luid)?,
                enabled: entry.Attributes.contains(SE_PRIVILEGE_ENABLED),
                enabled_by_default: entry.Attributes.contains(SE_PRIVILEGE_ENABLED_BY_DEFAULT),
            });
        }
        Ok(result)
    }

    /// The token user's SID as a string (`S-1-5-21-…`).
    pub fn user_sid(&self) -> Result<String, OsError> {
        let buf = self.information(windows::Win32::Security::TokenUser)?;
        // SAFETY: the buffer holds a TOKEN_USER written by GetTokenInformation, 8-byte aligned;
        // its SID pointer points into the same buffer, which is alive for the conversion.
        unsafe {
            let user = &*(buf.as_ptr().cast::<windows::Win32::Security::TOKEN_USER>());
            sid_to_string(user.User.Sid)
        }
    }

    /// Calls `GetTokenInformation` twice (size, then data) into an 8-byte-aligned buffer.
    fn information(&self, class: TOKEN_INFORMATION_CLASS) -> Result<Vec<u64>, OsError> {
        let mut needed = 0u32;
        // SAFETY: a null buffer with length 0 asks only for the required size.
        let probe = unsafe { GetTokenInformation(self.raw(), class, None, 0, &mut needed) };
        // Variable-size classes report ERROR_INSUFFICIENT_BUFFER, fixed-size ones ERROR_BAD_LENGTH.
        if let Err(e) = probe {
            let code = e.code();
            if code != ERROR_INSUFFICIENT_BUFFER.to_hresult() && code != ERROR_BAD_LENGTH.to_hresult() {
                return Err(OsError::new("GetTokenInformation", e));
            }
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        let length = needed;
        // SAFETY: buf is writable for at least `length` bytes. Fixed-size classes require the
        // exact length, so `length` (not the rounded-up capacity) is passed.
        unsafe { GetTokenInformation(self.raw(), class, Some(buf.as_mut_ptr().cast()), length, &mut needed) }
        .context("GetTokenInformation")?;
        Ok(buf)
    }
}

/// Converts a SID to its string form.
///
/// # Safety
/// `sid` must point to a valid SID for the duration of the call.
pub unsafe fn sid_to_string(sid: windows::Win32::Security::PSID) -> Result<String, OsError> {
    let mut text = PWSTR::null();
    // SAFETY: guaranteed by the caller; the output is LocalAlloc-ed and freed below.
    unsafe {
        windows::Win32::Security::Authorization::ConvertSidToStringSidW(sid, &mut text).context("ConvertSidToStringSidW")?;
        let s = crate::wide::from_pwstr(text);
        let _guard = handle::LocalBox(text.0.cast());
        Ok(s)
    }
}

/// The current process user's SID string.
pub fn current_user_sid() -> Result<String, OsError> {
    Token::current_process()?.user_sid()
}

/// Resolves a privilege LUID to its programmatic name (e.g. `SeBackupPrivilege`).
fn privilege_name(luid: &LUID) -> Result<String, OsError> {
    let mut buf = [0u16; 128];
    let mut len = buf.len() as u32;
    // SAFETY: buf is writable for `len` characters; the API writes a NUL-terminated name.
    unsafe { LookupPrivilegeNameW(PCWSTR::null(), luid, Some(PWSTR(buf.as_mut_ptr())), &mut len) }
        .context("LookupPrivilegeNameW")?;
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Whether the calling thread's effective token is an *enabled* member of BUILTIN\Administrators.
/// For a filtered UAC token the group is deny-only, so this is `false`.
pub fn current_thread_is_administrators_member() -> Result<bool, OsError> {
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = sid.len() as u32;
    let psid = PSID(sid.as_mut_ptr().cast());
    // SAFETY: `sid` is a writable buffer of SECURITY_MAX_SID_SIZE bytes.
    unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, None, Some(psid), &mut size) }
        .context("CreateWellKnownSid")?;
    let mut member = BOOL(0);
    // SAFETY: psid points to a valid SID in `sid`, alive for the call; None means the caller's token.
    unsafe { CheckTokenMembership(None, psid, &mut member) }.context("CheckTokenMembership")?;
    Ok(member.as_bool())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(elevated: bool, t: ElevationType, i: IntegrityLevel, admin: bool) -> ElevationStatus {
        ElevationStatus { elevated, elevation_type: t, integrity: i, administrators_member: admin }
    }

    #[test]
    fn integrity_rids_map_to_levels() {
        assert_eq!(IntegrityLevel::from_rid(0x0000), IntegrityLevel::Untrusted);
        assert_eq!(IntegrityLevel::from_rid(0x1000), IntegrityLevel::Low);
        assert_eq!(IntegrityLevel::from_rid(0x2000), IntegrityLevel::Medium);
        assert_eq!(IntegrityLevel::from_rid(0x2100), IntegrityLevel::MediumPlus);
        assert_eq!(IntegrityLevel::from_rid(0x3000), IntegrityLevel::High);
        assert_eq!(IntegrityLevel::from_rid(0x4000), IntegrityLevel::System);
        assert_eq!(IntegrityLevel::from_rid(0x5000), IntegrityLevel::Protected);
        assert!(IntegrityLevel::High > IntegrityLevel::Medium);
    }

    #[test]
    fn fully_elevated_admin_is_accepted() {
        assert_eq!(status(true, ElevationType::Full, IntegrityLevel::High, true).verdict(), Ok(()));
        // UAC disabled / built-in Administrator: no split token.
        assert_eq!(status(true, ElevationType::Default, IntegrityLevel::High, true).verdict(), Ok(()));
        // Running as SYSTEM.
        assert_eq!(status(true, ElevationType::Default, IntegrityLevel::System, true).verdict(), Ok(()));
    }

    #[test]
    fn filtered_and_standard_tokens_are_refused() {
        assert_eq!(
            status(false, ElevationType::Limited, IntegrityLevel::Medium, false).verdict(),
            Err(ElevationRefusal::FilteredToken)
        );
        assert_eq!(
            status(false, ElevationType::Default, IntegrityLevel::Medium, false).verdict(),
            Err(ElevationRefusal::NotElevated)
        );
        assert_eq!(
            status(true, ElevationType::Full, IntegrityLevel::Medium, true).verdict(),
            Err(ElevationRefusal::IntegrityTooLow)
        );
        assert_eq!(
            status(true, ElevationType::Full, IntegrityLevel::High, false).verdict(),
            Err(ElevationRefusal::NotAdministrator)
        );
    }
}
