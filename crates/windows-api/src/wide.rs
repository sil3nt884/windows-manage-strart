//! UTF-16 string helpers.

use windows::core::PWSTR;

/// Copies a NUL-terminated system string into a Rust `String` (lossy for unpaired surrogates).
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated UTF-16 string.
pub(crate) unsafe fn from_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: guaranteed by the caller.
    unsafe { String::from_utf16_lossy(p.as_wide()) }
}

/// A NUL-terminated UTF-16 copy of an OS string, for passing paths to `W` APIs.
#[derive(Debug)]
pub(crate) struct WideZ(Vec<u16>);

impl WideZ {
    pub(crate) fn new(s: impl AsRef<std::ffi::OsStr>) -> Self {
        use std::os::windows::ffi::OsStrExt;
        Self(s.as_ref().encode_wide().chain(std::iter::once(0)).collect())
    }

    /// Valid while `self` is alive.
    pub(crate) fn as_pcwstr(&self) -> windows::core::PCWSTR {
        windows::core::PCWSTR(self.0.as_ptr())
    }
}
