//! Windows' own record of which programs the user starts most (Explorer's UserAssist, under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist`), used to fill the
//! "frequently used" list from the first day, as the Windows XP Start menu did.
//!
//! Value names are ROT13-encoded application IDs, the same IDs the Applications folder uses
//! (`Microsoft.WindowsNotepad_8wekyb3d8bbwe!App`, `{6D809377-…}\7-Zip\7zFM.exe`). The data
//! (72 bytes since Windows 7) holds the run count at offset 4 and the last run time at 60.

/// The UserAssist GUID whose entries are programs (the other holds shortcuts).
pub const PROGRAMS_GUID: &str = "{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// The application ID (as the Applications folder parses it).
    pub app_id: String,
    pub count: u32,
    /// FILETIME of the last start; 0 if unknown.
    pub last_ft: i64,
}

pub fn rot13(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'a'..='z' => (((c as u8 - b'a') + 13) % 26 + b'a') as char,
            'A'..='Z' => (((c as u8 - b'A') + 13) % 26 + b'A') as char,
            _ => c,
        })
        .collect()
}

/// Decodes one value. Session counters and entries never started are left out.
pub fn decode(value_name: &str, data: &[u8]) -> Option<Usage> {
    let app_id = rot13(value_name);
    if app_id.starts_with("UEME_") || data.len() < 68 {
        return None;
    }
    let count = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let last_ft = i64::from_le_bytes(data[60..68].try_into().ok()?);
    (count > 0).then_some(Usage { app_id, count, last_ft })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(count: u32, last: i64) -> Vec<u8> {
        let mut d = vec![0u8; 72];
        d[4..8].copy_from_slice(&count.to_le_bytes());
        d[60..68].copy_from_slice(&last.to_le_bytes());
        d
    }

    #[test]
    fn rot13_round_trips_and_leaves_other_characters() {
        assert_eq!(rot13("Zvpebfbsg.JvaqbjfAbgrcnq!Ncc"), "Microsoft.WindowsNotepad!App");
        let id = r"{6D809377-6AF0-444B-8957-A3773F02200E}\7-Zip\7zFM.exe";
        assert_eq!(rot13(&rot13(id)), id);
    }

    #[test]
    fn values_decode_to_usage() {
        let u = decode(&rot13("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), &data(7, 133_000_000_000_000_000)).unwrap();
        assert_eq!(u, Usage { app_id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(), count: 7, last_ft: 133_000_000_000_000_000 });
        // Session counters, never-run entries and short (pre-Windows 7) data are skipped.
        assert!(decode(&rot13("UEME_CTLSESSION"), &data(3, 1)).is_none());
        assert!(decode(&rot13("App"), &data(0, 1)).is_none());
        assert!(decode(&rot13("App"), &[0u8; 16]).is_none());
    }
}
