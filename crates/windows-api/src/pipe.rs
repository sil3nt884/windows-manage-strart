//! Local named pipes in message mode, with an explicit security descriptor.

use std::os::windows::io::OwnedHandle;

use windows::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, SetNamedPipeHandleState,
    WaitNamedPipeW,
};

use crate::event::{Event, wait_handles};
use crate::{Context, OsError, handle, wide};

/// Largest message either side accepts.
pub const MAX_MESSAGE: usize = 64 * 1024;

/// The server end of one pipe instance.
#[derive(Debug)]
pub struct PipeServer {
    pipe: OwnedHandle,
    completion: Event,
}

impl PipeServer {
    /// Creates a pipe instance. `first` makes creation fail if the name exists already (so no
    /// other process can pre-create it with a weaker descriptor). `sddl` is the pipe's DACL.
    pub fn create(name: &str, sddl: &str, first: bool) -> Result<Self, OsError> {
        let sddl_w = wide::WideZ::new(sddl);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: sddl_w is NUL-terminated; the descriptor is LocalAlloc-ed and freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl_w.as_pcwstr(), SDDL_REVISION_1, &mut descriptor, None)
        }
        .context("ConvertStringSecurityDescriptorToSecurityDescriptorW")?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let name_w = wide::WideZ::new(name);
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: valid name and attributes; the handle is wrapped immediately.
        let raw = unsafe {
            CreateNamedPipeW(
                name_w.as_pcwstr(),
                open_mode,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                MAX_MESSAGE as u32,
                MAX_MESSAGE as u32,
                0,
                Some(&attributes),
            )
        };
        // SAFETY: the descriptor came from the conversion above and is no longer needed.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        if raw.is_invalid() {
            return Err(OsError::last("CreateNamedPipeW"));
        }
        // SAFETY: CreateNamedPipeW succeeded.
        let pipe = unsafe { handle::owned(raw) };
        Ok(Self { pipe, completion: Event::new()? })
    }

    /// Waits for a client. `Ok(false)` if `stop` was set first.
    pub fn accept(&self, stop: &Event) -> Result<bool, OsError> {
        self.completion.reset();
        let mut overlapped = OVERLAPPED { hEvent: self.completion.raw(), ..Default::default() };
        let pipe = handle::raw(&self.pipe);
        // SAFETY: overlapped stays alive until the operation completes or is cancelled below.
        match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
            Ok(()) => return Ok(true),
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => return Ok(true),
            Err(e) if e.code() == windows::Win32::Foundation::ERROR_IO_PENDING.to_hresult() => {}
            Err(e) => return Err(OsError::new("ConnectNamedPipe", e)),
        }
        let which = wait_handles(&[self.completion.raw(), stop.raw()], None)?;
        let mut n = 0u32;
        if which == Some(1) {
            // SAFETY: cancel and drain before `overlapped` goes out of scope.
            unsafe {
                let _ = CancelIoEx(pipe, Some(&overlapped));
                let _ = GetOverlappedResult(pipe, &overlapped, &mut n, true);
            }
            return Ok(false);
        }
        // SAFETY: completed operation.
        unsafe { GetOverlappedResult(pipe, &overlapped, &mut n, true) }.context("ConnectNamedPipe")?;
        Ok(true)
    }

    pub fn client_process_id(&self) -> Result<u32, OsError> {
        let mut pid = 0u32;
        // SAFETY: connected pipe; out parameter valid.
        unsafe { GetNamedPipeClientProcessId(handle::raw(&self.pipe), &mut pid) }.context("GetNamedPipeClientProcessId")?;
        Ok(pid)
    }

    /// Runs `f` while impersonating the connected client, then reverts. Call only after a
    /// message has been read from the client (Windows requires it). If reverting fails the
    /// process aborts: it must never go on running with the caller's identity.
    pub fn as_client<T>(&self, f: impl FnOnce() -> T) -> Result<T, OsError> {
        // SAFETY: connected pipe handle owned by self.
        unsafe { windows::Win32::System::Pipes::ImpersonateNamedPipeClient(handle::raw(&self.pipe)) }
            .context("ImpersonateNamedPipeClient")?;
        let result = f();
        // SAFETY: ends the impersonation started above on this thread.
        if unsafe { windows::Win32::Security::RevertToSelf() }.is_err() {
            std::process::abort();
        }
        Ok(result)
    }

    /// Reads one message; `Ok(None)` if it is larger than [`MAX_MESSAGE`] or the client left.
    pub fn read(&self, stop: &Event) -> Result<Option<Vec<u8>>, OsError> {
        overlapped_io(handle::raw(&self.pipe), &self.completion, stop, IoKind::Read, &mut vec![0u8; MAX_MESSAGE])
    }

    pub fn write(&self, data: &[u8], stop: &Event) -> Result<(), OsError> {
        let mut buf = data.to_vec();
        overlapped_io(handle::raw(&self.pipe), &self.completion, stop, IoKind::Write, &mut buf).map(|_| ())
    }

    /// Ends the conversation. Gives the client up to two seconds to read the last reply and
    /// close its end first: disconnecting at once would discard a reply not yet read.
    pub fn disconnect(&self) {
        if let Ok(never) = Event::new() {
            let mut scratch = vec![0u8; 1];
            let _ = overlapped_io_timeout(handle::raw(&self.pipe), &self.completion, &never, IoKind::Read, &mut scratch, 2_000);
        }
        // SAFETY: valid pipe handle.
        let _ = unsafe { DisconnectNamedPipe(handle::raw(&self.pipe)) };
    }
}

enum IoKind {
    Read,
    Write,
}

fn overlapped_io(
    h: windows::Win32::Foundation::HANDLE,
    completion: &Event,
    stop: &Event,
    kind: IoKind,
    buf: &mut Vec<u8>,
) -> Result<Option<Vec<u8>>, OsError> {
    overlapped_io_timeout(h, completion, stop, kind, buf, 10_000)
}

fn overlapped_io_timeout(
    h: windows::Win32::Foundation::HANDLE,
    completion: &Event,
    stop: &Event,
    kind: IoKind,
    buf: &mut Vec<u8>,
    timeout_ms: u32,
) -> Result<Option<Vec<u8>>, OsError> {
    completion.reset();
    let mut overlapped = OVERLAPPED { hEvent: completion.raw(), ..Default::default() };
    // SAFETY: buf and overlapped stay alive until completion or cancellation below.
    let started = unsafe {
        match kind {
            IoKind::Read => ReadFile(h, Some(buf.as_mut_slice()), None, Some(&mut overlapped)),
            IoKind::Write => WriteFile(h, Some(buf.as_slice()), None, Some(&mut overlapped)),
        }
    };
    if let Err(e) = started
        && e.code() != windows::Win32::Foundation::ERROR_IO_PENDING.to_hresult()
    {
        if e.code() == ERROR_MORE_DATA.to_hresult() {
            return Ok(None);
        }
        return Err(OsError::new("pipe I/O", e));
    }
    let which = wait_handles(&[completion.raw(), stop.raw()], Some(timeout_ms))?;
    let mut n = 0u32;
    if which != Some(0) {
        // SAFETY: cancel and drain before the buffers go out of scope.
        unsafe {
            let _ = CancelIoEx(h, Some(&overlapped));
            let _ = GetOverlappedResult(h, &overlapped, &mut n, true);
        }
        return Ok(None);
    }
    // SAFETY: completed operation.
    match unsafe { GetOverlappedResult(h, &overlapped, &mut n, true) } {
        Ok(()) => {
            buf.truncate(n as usize);
            Ok(Some(std::mem::take(buf)))
        }
        Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => Ok(None),
        Err(e) => Err(OsError::new("pipe I/O", e)),
    }
}

/// Sends one request and returns the reply. Fails with access denied if the pipe's DACL
/// does not admit the caller.
pub fn call(name: &str, request: &[u8], timeout_ms: u32) -> Result<Vec<u8>, OsError> {
    let name_w = wide::WideZ::new(name);
    // SAFETY: NUL-terminated name. A missing pipe is reported by CreateFileW below.
    let _ = unsafe { WaitNamedPipeW(name_w.as_pcwstr(), timeout_ms) };
    // SAFETY: as above; the handle is wrapped immediately.
    let raw = unsafe {
        CreateFileW(
            name_w.as_pcwstr(),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .context("CreateFileW(pipe)")?;
    // SAFETY: CreateFileW succeeded.
    let pipe = unsafe { handle::owned(raw) };
    let mode = PIPE_READMODE_MESSAGE;
    // SAFETY: valid handle; mode is a valid pipe mode.
    unsafe { SetNamedPipeHandleState(handle::raw(&pipe), Some(&mode), None, None) }.context("SetNamedPipeHandleState")?;
    let completion = Event::new()?;
    let never = Event::new()?;
    let mut out = request.to_vec();
    overlapped_io(handle::raw(&pipe), &completion, &never, IoKind::Write, &mut out)?;
    overlapped_io(handle::raw(&pipe), &completion, &never, IoKind::Read, &mut vec![0u8; MAX_MESSAGE])?
        .ok_or_else(|| OsError::from_code("pipe reply", 234))
}
