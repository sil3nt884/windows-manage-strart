//! Narrow, documented wrappers over the Win32 APIs used by Windows Manager.
//!
//! Every `unsafe` block in this crate carries a `SAFETY:` comment stating the invariant it relies
//! on. Modules expose safe functions with owned Rust types; raw handles, pointers and buffers do
//! not escape.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod dirent;
pub mod event;
pub mod fs;
pub mod known_folders;
pub mod manage;
pub mod pipe;
pub mod privilege;
pub mod process;
pub mod registry;
pub mod security;
pub mod service;
pub mod shell;
pub mod tasks;
pub mod time;
pub mod token;
pub mod usn;
pub mod volume;
pub mod watch;

mod handle;
mod wide;

/// An operating-system error together with the operation that produced it.
#[derive(Debug, thiserror::Error)]
#[error("{operation} failed: {source}")]
pub struct OsError {
    pub operation: &'static str,
    #[source]
    pub source: windows::core::Error,
}

impl OsError {
    pub fn new(operation: &'static str, source: windows::core::Error) -> Self {
        Self { operation, source }
    }

    pub fn from_win32(operation: &'static str, code: windows::Win32::Foundation::WIN32_ERROR) -> Self {
        Self::new(operation, windows::core::Error::from_hresult(code.to_hresult()))
    }

    /// An error from a raw Win32 error code.
    pub fn from_code(operation: &'static str, code: u32) -> Self {
        Self::from_win32(operation, windows::Win32::Foundation::WIN32_ERROR(code))
    }

    /// An error from the calling thread's last-error value.
    pub fn last(operation: &'static str) -> Self {
        Self::new(operation, windows::core::Error::from_thread())
    }

    /// The Win32 error code, when the error carries one.
    pub fn win32_code(&self) -> Option<u32> {
        let hr = self.source.code().0 as u32;
        // HRESULT_FROM_WIN32: facility 7 with the severity bit set.
        (hr & 0xFFFF_0000 == 0x8007_0000).then_some(hr & 0xFFFF)
    }
}

/// Attaches the failed operation's name to a `windows` result.
pub trait Context<T> {
    fn context(self, operation: &'static str) -> Result<T, OsError>;
}

impl<T> Context<T> for windows::core::Result<T> {
    fn context(self, operation: &'static str) -> Result<T, OsError> {
        self.map_err(|e| OsError::new(operation, e))
    }
}
