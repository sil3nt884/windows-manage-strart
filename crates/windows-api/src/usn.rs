//! Reading the NTFS/ReFS change journal (`FSCTL_READ_USN_JOURNAL`). Requires administrator
//! rights. The journal is durable: changes made while the application was stopped can be replayed
//! from a saved position, unless the journal wrapped or was recreated meanwhile.

use std::os::windows::io::OwnedHandle;

use windows::Win32::Foundation::{ERROR_OPERATION_ABORTED, GENERIC_READ};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Ioctl::{FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1};

use crate::event::{Event, wait_handles};
use crate::{Context, OsError, handle, wide};

/// Reason flags (subset used for filtering).
pub mod reason {
    pub const DATA_OVERWRITE: u32 = 0x0000_0001;
    pub const DATA_EXTEND: u32 = 0x0000_0002;
    pub const DATA_TRUNCATION: u32 = 0x0000_0004;
    pub const FILE_CREATE: u32 = 0x0000_0100;
    pub const FILE_DELETE: u32 = 0x0000_0200;
    pub const RENAME_OLD_NAME: u32 = 0x0000_1000;
    pub const RENAME_NEW_NAME: u32 = 0x0000_2000;
    pub const BASIC_INFO_CHANGE: u32 = 0x0000_8000;
    pub const HARD_LINK_CHANGE: u32 = 0x0001_0000;
    pub const SECURITY_CHANGE: u32 = 0x0000_0800;
    pub const CLOSE: u32 = 0x8000_0000;
}

/// One change-journal record (V2 or V3), ids widened to 128 bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnRecord {
    pub usn: i64,
    pub file_id: [u8; 16],
    pub parent_id: [u8; 16],
    pub reason: u32,
    pub attributes: u32,
    pub name: String,
}

impl UsnRecord {
    /// Whether the record can change what the index holds (security-only and close-only records
    /// cannot).
    pub fn affects_index(&self) -> bool {
        self.reason & !(reason::CLOSE | reason::SECURITY_CHANGE) != 0
    }
}

/// Outcome of one read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalRead {
    Records { next_usn: i64, records: Vec<UsnRecord> },
    Stopped,
}

/// Error codes callers treat as "incremental recovery impossible, reconcile instead".
pub mod errors {
    /// The requested position has been overwritten (journal wrapped).
    pub const JOURNAL_ENTRY_DELETED: u32 = 1181;
    pub const JOURNAL_NOT_ACTIVE: u32 = 1179;
    pub const JOURNAL_DELETE_IN_PROGRESS: u32 = 1178;
    /// Returned when the journal id no longer matches (journal recreated).
    pub const INVALID_PARAMETER: u32 = 87;
}

const BUFFER_BYTES: usize = 256 * 1024;

#[derive(Debug)]
pub struct JournalReader {
    volume: OwnedHandle,
    buffer: Vec<u64>,
    completion: Event,
    journal_id: u64,
}

impl JournalReader {
    /// Opens the journal of a volume given as `\\?\Volume{GUID}\`.
    pub fn open(guid_path: &str, journal_id: u64) -> Result<Self, OsError> {
        let name = wide::WideZ::new(crate::volume::device_path(guid_path));
        // SAFETY: name is NUL-terminated; the handle is wrapped immediately.
        let raw = unsafe {
            CreateFileW(
                name.as_pcwstr(),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .context("CreateFileW(volume)")?;
        // SAFETY: CreateFileW succeeded; the handle has no other owner.
        let volume = unsafe { handle::owned(raw) };
        Ok(Self { volume, buffer: vec![0u64; BUFFER_BYTES / 8], completion: Event::new()?, journal_id })
    }

    /// Reads records from `start_usn`. With `wait`, blocks until at least one record exists or
    /// `stop` is set; without, returns at once (possibly with no records).
    pub fn read(&mut self, start_usn: i64, wait: bool, stop: &Event) -> Result<JournalRead, OsError> {
        let input = READ_USN_JOURNAL_DATA_V1 {
            StartUsn: start_usn,
            ReasonMask: u32::MAX,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: u64::from(wait),
            UsnJournalID: self.journal_id,
            MinMajorVersion: 2,
            MaxMajorVersion: 3,
        };
        self.completion.reset();
        let mut overlapped = OVERLAPPED { hEvent: self.completion.raw(), ..Default::default() };
        let volume = handle::raw(&self.volume);
        let mut transferred = 0u32;
        // SAFETY: input and the 8-byte-aligned output buffer stay alive and unmoved until the
        // operation completes or is cancelled and drained below.
        let started = unsafe {
            DeviceIoControl(
                volume,
                FSCTL_READ_USN_JOURNAL,
                Some((&input as *const READ_USN_JOURNAL_DATA_V1).cast()),
                size_of::<READ_USN_JOURNAL_DATA_V1>() as u32,
                Some(self.buffer.as_mut_ptr().cast()),
                BUFFER_BYTES as u32,
                None,
                Some(&mut overlapped),
            )
        };
        if let Err(e) = started {
            // ERROR_IO_PENDING is the normal start of an asynchronous read.
            if e.code() != windows::Win32::Foundation::ERROR_IO_PENDING.to_hresult() {
                return Err(OsError::new("FSCTL_READ_USN_JOURNAL", e));
            }
        }
        let which = wait_handles(&[self.completion.raw(), stop.raw()], None)?;
        if which == Some(1) {
            // SAFETY: cancel this handle's read and wait for it to finish before returning.
            unsafe {
                let _ = CancelIoEx(volume, Some(&overlapped));
                let _ = GetOverlappedResult(volume, &overlapped, &mut transferred, true);
            }
            return Ok(JournalRead::Stopped);
        }
        // SAFETY: the operation completed.
        match unsafe { GetOverlappedResult(volume, &overlapped, &mut transferred, true) } {
            Ok(()) => {
                // SAFETY: the system wrote `transferred` bytes.
                let bytes = unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), transferred as usize) };
                let (next_usn, records) = parse_records(bytes);
                Ok(JournalRead::Records { next_usn: next_usn.unwrap_or(start_usn), records })
            }
            Err(e) if e.code() == ERROR_OPERATION_ABORTED.to_hresult() => Ok(JournalRead::Stopped),
            Err(e) => Err(OsError::new("FSCTL_READ_USN_JOURNAL", e)),
        }
    }
}

/// Parses the output of FSCTL_READ_USN_JOURNAL: the next USN, then USN_RECORD_V2/V3 entries.
/// Malformed records end the parse.
pub fn parse_records(bytes: &[u8]) -> (Option<i64>, Vec<UsnRecord>) {
    let Some(next) = bytes.get(0..8).map(|b| i64::from_le_bytes(b.try_into().expect("8 bytes"))) else {
        return (None, Vec::new());
    };
    let u16_at = |o: usize| bytes.get(o..o + 2).map(|b| u16::from_le_bytes(b.try_into().expect("2")));
    let u32_at = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().expect("4")));
    let i64_at = |o: usize| bytes.get(o..o + 8).map(|b| i64::from_le_bytes(b.try_into().expect("8")));
    let mut out = Vec::new();
    let mut offset = 8usize;
    while offset + 8 <= bytes.len() {
        let (Some(len), Some(major)) = (u32_at(offset), u16_at(offset + 4)) else { break };
        let len = len as usize;
        if len < 8 || offset + len > bytes.len() {
            break;
        }
        let rec = &bytes[offset..offset + len];
        let parsed = match major {
            2 => (|| {
                let file = u64::from_le_bytes(rec.get(8..16)?.try_into().ok()?);
                let parent = u64::from_le_bytes(rec.get(16..24)?.try_into().ok()?);
                let mut f = [0u8; 16];
                f[..8].copy_from_slice(&file.to_le_bytes());
                let mut p = [0u8; 16];
                p[..8].copy_from_slice(&parent.to_le_bytes());
                Some((f, p, 24usize))
            })(),
            3 => (|| {
                let f: [u8; 16] = rec.get(8..24)?.try_into().ok()?;
                let p: [u8; 16] = rec.get(24..40)?.try_into().ok()?;
                Some((f, p, 40usize))
            })(),
            _ => None,
        };
        let Some((file_id, parent_id, at)) = parsed else { break };
        let base = offset + at;
        let (Some(usn), Some(reason), Some(attributes), Some(name_len), Some(name_off)) = (
            i64_at(base),
            u32_at(base + 16),
            u32_at(base + 28),
            u16_at(base + 32),
            u16_at(base + 34),
        ) else {
            break;
        };
        let Some(name_bytes) = rec.get(name_off as usize..name_off as usize + name_len as usize) else { break };
        let units: Vec<u16> = name_bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        out.push(UsnRecord { usn, file_id, parent_id, reason, attributes, name: String::from_utf16_lossy(&units) });
        offset += len;
    }
    (Some(next), out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2(file: u64, parent: u64, usn: i64, reason: u32, name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let name_off = 60u16;
        let mut r = Vec::new();
        let len = (60 + units.len() * 2).div_ceil(8) * 8;
        r.extend_from_slice(&(len as u32).to_le_bytes());
        r.extend_from_slice(&2u16.to_le_bytes());
        r.extend_from_slice(&0u16.to_le_bytes());
        r.extend_from_slice(&file.to_le_bytes());
        r.extend_from_slice(&parent.to_le_bytes());
        r.extend_from_slice(&usn.to_le_bytes());
        r.extend_from_slice(&0i64.to_le_bytes()); // timestamp
        r.extend_from_slice(&reason.to_le_bytes());
        r.extend_from_slice(&0u32.to_le_bytes()); // source info
        r.extend_from_slice(&0u32.to_le_bytes()); // security id
        r.extend_from_slice(&0x20u32.to_le_bytes()); // attributes
        r.extend_from_slice(&((units.len() * 2) as u16).to_le_bytes());
        r.extend_from_slice(&name_off.to_le_bytes());
        for u in units {
            r.extend_from_slice(&u.to_le_bytes());
        }
        r.resize(len, 0);
        r
    }

    #[test]
    fn parses_v2_records_and_the_next_usn() {
        let mut buf = 4242i64.to_le_bytes().to_vec();
        buf.extend(v2(7, 5, 100, reason::FILE_CREATE, "a.txt"));
        buf.extend(v2(8, 5, 120, reason::CLOSE, "b.txt"));
        let (next, recs) = parse_records(&buf);
        assert_eq!(next, Some(4242));
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].name, "a.txt");
        assert_eq!(recs[0].file_id[..8], 7u64.to_le_bytes());
        assert_eq!(recs[0].parent_id[..8], 5u64.to_le_bytes());
        assert_eq!(recs[0].attributes, 0x20);
        assert!(recs[0].affects_index());
        assert!(!recs[1].affects_index(), "close-only");
    }

    #[test]
    fn truncated_and_empty_buffers_are_safe() {
        assert_eq!(parse_records(&[]), (None, vec![]));
        let mut buf = 1i64.to_le_bytes().to_vec();
        let rec = v2(1, 2, 3, 1, "name.txt");
        buf.extend_from_slice(&rec[..rec.len() - 9]);
        assert_eq!(parse_records(&buf).1.len(), 0);
        let mut bad = 1i64.to_le_bytes().to_vec();
        bad.extend_from_slice(&4u32.to_le_bytes());
        bad.extend_from_slice(&[0; 4]);
        assert_eq!(parse_records(&bad).1.len(), 0);
    }
}
