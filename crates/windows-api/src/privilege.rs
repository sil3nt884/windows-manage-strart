//! Scoped enabling of privileges the token already holds.
//!
//! Privileges are a property of the process token, not of a thread, so two threads that need the
//! same privilege must not disable it under each other. A process-wide reference count per
//! privilege ensures it is enabled by the first guard and restored to its original state only
//! when the last guard is dropped.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use windows::Win32::Foundation::{ERROR_NOT_ALL_ASSIGNED, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_PRIVILEGES_ATTRIBUTES, TOKEN_QUERY,
};
use windows::core::{HSTRING, PCWSTR};

use crate::token::Token;
use crate::{Context, OsError};

/// Privileges the manager may enable for specific operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Privilege {
    /// Read any file regardless of its DACL (index protected locations, back up before removal).
    Backup,
    /// Write any file and set any owner (restore quarantined items with their security).
    Restore,
    /// Take ownership of confirmed application-owned targets.
    TakeOwnership,
    /// Open application processes for inspection and approved termination.
    Debug,
    /// Read and back up SACLs.
    Security,
    /// Volume-level metadata access.
    ManageVolume,
    /// Bypass traverse checking (enabled by default in every token).
    ChangeNotify,
    /// Restart the computer when a removal requires it, with the user's approval.
    Shutdown,
}

impl Privilege {
    pub const ALL: [Privilege; 8] = [
        Self::Backup,
        Self::Restore,
        Self::TakeOwnership,
        Self::Debug,
        Self::Security,
        Self::ManageVolume,
        Self::ChangeNotify,
        Self::Shutdown,
    ];

    /// The programmatic privilege name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Backup => "SeBackupPrivilege",
            Self::Restore => "SeRestorePrivilege",
            Self::TakeOwnership => "SeTakeOwnershipPrivilege",
            Self::Debug => "SeDebugPrivilege",
            Self::Security => "SeSecurityPrivilege",
            Self::ManageVolume => "SeManageVolumePrivilege",
            Self::ChangeNotify => "SeChangeNotifyPrivilege",
            Self::Shutdown => "SeShutdownPrivilege",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PrivilegeError {
    #[error("the token does not hold {}", .0.name())]
    NotHeld(Privilege),
    #[error(transparent)]
    Os(#[from] OsError),
}

#[derive(Debug, Default)]
struct Slot {
    holders: usize,
    restore_disabled: bool,
}

static SLOTS: Mutex<Option<HashMap<&'static str, Slot>>> = Mutex::new(None);

fn slots() -> MutexGuard<'static, Option<HashMap<&'static str, Slot>>> {
    // A panic while holding the lock cannot leave the map logically inconsistent: every update
    // is a single field write after the system call succeeded.
    SLOTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps a privilege enabled for its lifetime and restores the original state afterwards.
#[derive(Debug)]
#[must_use = "the privilege is disabled again when the guard is dropped"]
pub struct PrivilegeGuard {
    name: &'static str,
    was_already_enabled: bool,
}

impl PrivilegeGuard {
    /// Enables `privilege` if the token holds it. Never grants a privilege the token lacks.
    pub fn enable(privilege: Privilege) -> Result<Self, PrivilegeError> {
        Self::enable_by_name(privilege.name()).map_err(|e| match e {
            NameError::NotHeld => PrivilegeError::NotHeld(privilege),
            NameError::Os(os) => PrivilegeError::Os(os),
        })
    }

    fn enable_by_name(name: &'static str) -> Result<Self, NameError> {
        let mut map = slots();
        let slots = map.get_or_insert_with(HashMap::new);
        let slot = slots.entry(name).or_default();
        if slot.holders == 0 {
            let previously_enabled = set_enabled(name, true)?;
            slot.restore_disabled = !previously_enabled;
        }
        slot.holders += 1;
        Ok(Self { name, was_already_enabled: !slot.restore_disabled || slot.holders > 1 })
    }

    /// True when the privilege was enabled before this guard (by the token default or another guard).
    pub fn was_already_enabled(&self) -> bool {
        self.was_already_enabled
    }
}

impl Drop for PrivilegeGuard {
    fn drop(&mut self) {
        let mut map = slots();
        let Some(slot) = map.as_mut().and_then(|m| m.get_mut(self.name)) else { return };
        slot.holders -= 1;
        if slot.holders == 0 && slot.restore_disabled {
            // Failure to disable leaves a held privilege enabled; it cannot grant anything new,
            // so it is not escalated to a panic in drop.
            let _ = set_enabled(self.name, false);
        }
    }
}

#[derive(Debug)]
enum NameError {
    NotHeld,
    Os(OsError),
}

impl From<OsError> for NameError {
    fn from(e: OsError) -> Self {
        Self::Os(e)
    }
}

/// Sets the privilege state; returns whether it was enabled before.
fn set_enabled(name: &str, enable: bool) -> Result<bool, NameError> {
    let mut luid = LUID::default();
    // SAFETY: name is converted to a NUL-terminated HSTRING alive for the call.
    unsafe { LookupPrivilegeValueW(PCWSTR::null(), &HSTRING::from(name), &mut luid) }
        .context("LookupPrivilegeValueW")?;
    let token = Token::open_current_process(TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY)?;
    let new_state = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: if enable { SE_PRIVILEGE_ENABLED } else { TOKEN_PRIVILEGES_ATTRIBUTES(0) },
        }],
    };
    let mut previous = TOKEN_PRIVILEGES::default();
    let mut previous_len = 0u32;
    // SAFETY: both structures hold exactly one LUID_AND_ATTRIBUTES, matching their declared size.
    unsafe {
        AdjustTokenPrivileges(
            token.raw(),
            false,
            Some(&new_state),
            size_of::<TOKEN_PRIVILEGES>() as u32,
            Some(&mut previous),
            Some(&mut previous_len),
        )
    }
    .context("AdjustTokenPrivileges")?;
    // AdjustTokenPrivileges reports success even when nothing was assigned.
    if std::io::Error::last_os_error().raw_os_error() == Some(ERROR_NOT_ALL_ASSIGNED.0 as i32) {
        return Err(NameError::NotHeld);
    }
    // When the state did not change, the API returns zero previous entries.
    let was_enabled = if previous.PrivilegeCount == 0 {
        enable
    } else {
        previous.Privileges[0].Attributes.contains(SE_PRIVILEGE_ENABLED)
    };
    Ok(was_enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_privilege_no_administrator_token_holds_is_reported_not_held() {
        // SeTcbPrivilege belongs to LocalSystem, not to administrator tokens.
        assert!(matches!(PrivilegeGuard::enable_by_name("SeTcbPrivilege"), Err(NameError::NotHeld)));
    }

    #[test]
    fn names_are_the_documented_constants() {
        let names: Vec<_> = Privilege::ALL.iter().map(|p| p.name()).collect();
        for expected in [
            "SeBackupPrivilege",
            "SeRestorePrivilege",
            "SeTakeOwnershipPrivilege",
            "SeDebugPrivilege",
            "SeSecurityPrivilege",
            "SeManageVolumePrivilege",
        ] {
            assert!(names.contains(&expected), "{expected}");
        }
    }
}
