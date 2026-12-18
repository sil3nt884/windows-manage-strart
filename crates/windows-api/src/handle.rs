//! Ownership helpers for kernel handles and `LocalAlloc`-ed memory returned by Win32.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};

/// Takes ownership of a valid kernel handle so it is closed exactly once.
///
/// # Safety
/// `handle` must be a valid, open handle that no other owner will close.
pub(crate) unsafe fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: guaranteed by the caller.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

/// Borrows an owned handle as the `windows` crate's `HANDLE` type.
pub(crate) fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// Memory allocated by the system with `LocalAlloc` (security descriptors, SDDL strings),
/// released with `LocalFree` on drop.
pub(crate) struct LocalBox(pub(crate) *mut core::ffi::c_void);

impl Drop for LocalBox {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer was returned by an API documented to allocate with LocalAlloc,
            // and this is its only owner.
            unsafe {
                LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}
