//! Directory change notifications (`ReadDirectoryChangesW`, overlapped, whole subtree).
//!
//! Notifications are not durable: changes made while nothing watches are lost, and a burst can
//! overflow the system buffer. Callers reconcile in both cases ([`WatchEvent::Overflow`]).

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::OwnedHandle;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_NOTIFY_ENUM_DIR, ERROR_OPERATION_ABORTED};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::event::{Event, wait_handles};
use crate::{Context, OsError, handle, wide};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeAction {
    Added,
    Removed,
    Modified,
    RenamedFrom,
    RenamedTo,
    Other(u32),
}

/// One change, relative to the watched directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub action: ChangeAction,
    pub relative: OsString,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Changes(Vec<Change>),
    /// The system buffer overflowed; changes were lost and the subtree must be reconciled.
    Overflow,
    /// The stop event was set.
    Stopped,
}

const BUFFER_BYTES: usize = 64 * 1024;

/// Watches a directory and everything below it.
pub struct DirectoryWatcher {
    directory: OwnedHandle,
    buffer: Vec<u32>,
    completion: Event,
    /// Boxed so its address stays fixed while a read is outstanding.
    overlapped: Box<OVERLAPPED>,
    pending: bool,
}

impl std::fmt::Debug for DirectoryWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryWatcher").field("pending", &self.pending).finish_non_exhaustive()
    }
}

// SAFETY: the OVERLAPPED and buffer are owned by the watcher and only touched through &mut self.
unsafe impl Send for DirectoryWatcher {}

impl DirectoryWatcher {
    pub fn open(path: &Path) -> Result<Self, OsError> {
        let name = wide::WideZ::new(crate::fs::verbatim(path));
        // SAFETY: name is NUL-terminated; the handle is wrapped immediately.
        let raw = unsafe {
            CreateFileW(
                name.as_pcwstr(),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .context("CreateFileW(watched directory)")?;
        // SAFETY: CreateFileW succeeded; the handle has no other owner.
        let directory = unsafe { handle::owned(raw) };
        let completion = Event::new()?;
        let overlapped = Box::new(OVERLAPPED { hEvent: completion.raw(), ..Default::default() });
        let mut w = Self { directory, buffer: vec![0u32; BUFFER_BYTES / 4], completion, overlapped, pending: false };
        w.arm()?;
        Ok(w)
    }

    /// Starts collecting changes (done by `open`): from here on, changes are kept by the system
    /// until the next [`wait`](Self::wait), up to the buffer size (then an overflow is reported).
    fn arm(&mut self) -> Result<(), OsError> {
        if self.pending {
            return Ok(());
        }
        self.completion.reset();
        *self.overlapped = OVERLAPPED { hEvent: self.completion.raw(), ..Default::default() };
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_CREATION;
        let dir = handle::raw(&self.directory);
        // SAFETY: the buffer is DWORD-aligned and, like `overlapped`, stays alive and unmoved until
        // the operation has completed or been cancelled and drained below.
        unsafe {
            ReadDirectoryChangesW(
                dir,
                self.buffer.as_mut_ptr().cast(),
                BUFFER_BYTES as u32,
                true,
                filter,
                None,
                Some(&mut *self.overlapped),
                None,
            )
        }
        .context("ReadDirectoryChangesW")?;
        self.pending = true;
        Ok(())
    }

    /// Waits for the next batch of changes or for `stop`. After `Stopped` the watcher keeps
    /// collecting; a later `wait` returns what arrived meanwhile.
    pub fn wait(&mut self, stop: &Event) -> Result<WatchEvent, OsError> {
        self.arm()?;
        let dir = handle::raw(&self.directory);
        let which = wait_handles(&[self.completion.raw(), stop.raw()], None)?;
        if which == Some(1) {
            return Ok(WatchEvent::Stopped);
        }
        let mut transferred = 0u32;
        // SAFETY: the operation completed (its event is set).
        let result = unsafe { GetOverlappedResult(dir, &*self.overlapped, &mut transferred, true) };
        self.pending = false;
        match result {
            Ok(()) if transferred == 0 => Ok(WatchEvent::Overflow),
            Ok(()) => {
                // SAFETY: the system wrote `transferred` bytes into the buffer.
                let bytes = unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), transferred as usize) };
                Ok(WatchEvent::Changes(parse_notifications(bytes)))
            }
            Err(e) if e.code() == ERROR_NOTIFY_ENUM_DIR.to_hresult() => Ok(WatchEvent::Overflow),
            Err(e) if e.code() == ERROR_OPERATION_ABORTED.to_hresult() => Ok(WatchEvent::Stopped),
            Err(e) => Err(OsError::new("ReadDirectoryChangesW result", e)),
        }
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        if self.pending {
            let dir = handle::raw(&self.directory);
            let mut transferred = 0u32;
            // SAFETY: cancel the outstanding read and wait until the system no longer uses the
            // buffer and OVERLAPPED, which are freed after this.
            unsafe {
                let _ = CancelIoEx(dir, Some(&*self.overlapped));
                let _ = GetOverlappedResult(dir, &*self.overlapped, &mut transferred, true);
            }
        }
    }
}

/// Parses a chain of FILE_NOTIFY_INFORMATION records; stops at anything malformed.
pub fn parse_notifications(bytes: &[u8]) -> Vec<Change> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    let u32_at = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")));
    while let (Some(next), Some(action), Some(name_len)) = (u32_at(offset), u32_at(offset + 4), u32_at(offset + 8)) {
        let name_at = offset + 12;
        let Some(name_bytes) = bytes.get(name_at..name_at + name_len as usize) else { break };
        let units: Vec<u16> = name_bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let action = match action {
            a if a == FILE_ACTION_ADDED.0 => ChangeAction::Added,
            a if a == FILE_ACTION_REMOVED.0 => ChangeAction::Removed,
            a if a == FILE_ACTION_MODIFIED.0 => ChangeAction::Modified,
            a if a == FILE_ACTION_RENAMED_OLD_NAME.0 => ChangeAction::RenamedFrom,
            a if a == FILE_ACTION_RENAMED_NEW_NAME.0 => ChangeAction::RenamedTo,
            a => ChangeAction::Other(a),
        };
        out.push(Change { action, relative: OsString::from_wide(&units) });
        if next == 0 {
            break;
        }
        match offset.checked_add(next as usize) {
            Some(n) if n > offset && n < bytes.len() => offset = n,
            _ => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(next: u32, action: u32, name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut b = Vec::new();
        b.extend_from_slice(&next.to_le_bytes());
        b.extend_from_slice(&action.to_le_bytes());
        b.extend_from_slice(&((units.len() * 2) as u32).to_le_bytes());
        for u in units {
            b.extend_from_slice(&u.to_le_bytes());
        }
        while b.len() % 4 != 0 {
            b.push(0);
        }
        b
    }

    #[test]
    fn parses_chains_and_stops_on_garbage() {
        let first = record(0, 1, r"dir\a.txt");
        let len = first.len() as u32;
        let mut chain = record(len, 1, r"dir\a.txt");
        chain.extend(record(0, 4, "old"));
        let parsed = parse_notifications(&chain);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], Change { action: ChangeAction::Added, relative: r"dir\a.txt".into() });
        assert_eq!(parsed[1].action, ChangeAction::RenamedFrom);
        // A next offset pointing outside the buffer ends the chain.
        let bogus = record(10_000, 2, "x");
        assert_eq!(parse_notifications(&bogus).len(), 1);
        // A name length past the end is ignored.
        let mut cut = record(0, 1, "abcdef");
        cut.truncate(16);
        assert!(parse_notifications(&cut).is_empty());
        assert!(parse_notifications(&[]).is_empty());
    }
}
