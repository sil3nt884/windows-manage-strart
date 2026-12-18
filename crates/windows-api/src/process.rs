//! Process-wide hardening applied at startup.

use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};

use crate::{Context, OsError};

/// Restricts implicit DLL loading to System32, so a DLL planted next to the executable or in the
/// current directory is never loaded by a later `LoadLibrary` call (threat T7).
pub fn restrict_dll_search_to_system32() -> Result<(), OsError> {
    // SAFETY: plain flag argument, no pointers.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.context("SetDefaultDllDirectories")
}

#[cfg(test)]
mod tests {
    #[test]
    fn dll_search_restriction_succeeds() {
        super::restrict_dll_search_to_system32().unwrap();
    }
}
