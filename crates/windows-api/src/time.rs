//! The current time as Windows keeps it.

use windows::Win32::Foundation::FILETIME;
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

fn ft(f: FILETIME) -> i64 {
    (i64::from(f.dwHighDateTime) << 32) | i64::from(f.dwLowDateTime)
}

/// Now as a FILETIME (100 ns since 1601, UTC) and the local offset from UTC in minutes.
pub fn now_and_utc_offset() -> (i64, i64) {
    // SAFETY: plain out-parameters.
    unsafe {
        let utc = GetSystemTimeAsFileTime();
        let mut local = FILETIME::default();
        let _ = FileTimeToLocalFileTime(&utc, &mut local);
        let now = ft(utc);
        (now, (ft(local) - now) / 600_000_000)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn now_is_after_2024_and_the_offset_is_within_a_day() {
        let (now, offset) = super::now_and_utc_offset();
        assert!(now > 133_485_408_000_000_000, "{now}");
        assert!(offset.abs() <= 14 * 60, "{offset}");
    }
}
