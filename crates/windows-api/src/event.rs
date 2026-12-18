//! Manual-reset events, used to stop blocking waits without polling.

use std::os::windows::io::OwnedHandle;
use std::sync::Arc;

use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects};

use crate::{Context, OsError, handle, wide};

/// A manual-reset event shared between threads.
#[derive(Debug, Clone)]
pub struct Event(Arc<OwnedHandle>);

impl Event {
    pub fn new() -> Result<Self, OsError> {
        // SAFETY: no name, default security; the handle is wrapped immediately.
        let raw = unsafe { CreateEventW(None, true, false, None) }.context("CreateEventW")?;
        // SAFETY: CreateEventW succeeded; the handle has no other owner.
        Ok(Self(Arc::new(unsafe { handle::owned(raw) })))
    }

    /// Creates, or opens if it exists, a named event shared between processes (`Global\…` or
    /// `Local\…`). `sddl` is the DACL given to it when this call creates it.
    pub fn named(name: &str, sddl: &str) -> Result<Self, OsError> {
        let sddl_w = wide::WideZ::new(sddl);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: NUL-terminated SDDL; the descriptor is LocalAlloc-ed and freed below.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl_w.as_pcwstr(), SDDL_REVISION_1, &mut descriptor, None) }
            .context("ConvertStringSecurityDescriptorToSecurityDescriptorW")?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let name_w = wide::WideZ::new(name);
        // SAFETY: valid name and attributes; manual reset, not set.
        let created = unsafe { CreateEventW(Some(&attributes), true, false, name_w.as_pcwstr()) };
        // SAFETY: the descriptor came from the conversion above and is no longer needed.
        let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        let raw = created.context("CreateEventW")?;
        // SAFETY: CreateEventW succeeded; the handle has no other owner.
        Ok(Self(Arc::new(unsafe { handle::owned(raw) })))
    }

    pub fn set(&self) {
        // SAFETY: the handle is a valid event for the lifetime of self.
        let _ = unsafe { SetEvent(self.raw()) };
    }

    pub fn reset(&self) {
        // SAFETY: as above.
        let _ = unsafe { ResetEvent(self.raw()) };
    }

    pub fn is_set(&self) -> bool {
        matches!(wait_any(&[self], Some(0)), Ok(Some(0)))
    }

    pub fn raw(&self) -> HANDLE {
        handle::raw(&self.0)
    }
}

/// Waits until one of `events` is set. Returns its index, or `None` on timeout.
pub fn wait_any(events: &[&Event], timeout_ms: Option<u32>) -> Result<Option<usize>, OsError> {
    let handles: Vec<HANDLE> = events.iter().map(|e| e.raw()).collect();
    wait_handles(&handles, timeout_ms)
}

pub(crate) fn wait_handles(handles: &[HANDLE], timeout_ms: Option<u32>) -> Result<Option<usize>, OsError> {
    // SAFETY: every handle is valid for the duration of the call.
    let r = unsafe { WaitForMultipleObjects(handles, false, timeout_ms.unwrap_or(INFINITE)) };
    if r == WAIT_TIMEOUT {
        Ok(None)
    } else if r == WAIT_FAILED {
        Err(OsError::last("WaitForMultipleObjects"))
    } else {
        Ok(Some((r.0 - WAIT_OBJECT_0.0) as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_wake_waiters() {
        let a = Event::new().unwrap();
        let b = Event::new().unwrap();
        assert_eq!(wait_any(&[&a, &b], Some(10)).unwrap(), None);
        let b2 = b.clone();
        let t = std::thread::spawn(move || b2.set());
        assert_eq!(wait_any(&[&a, &b], Some(5000)).unwrap(), Some(1));
        t.join().unwrap();
        assert!(b.is_set());
        b.reset();
        assert!(!b.is_set());
    }
}
