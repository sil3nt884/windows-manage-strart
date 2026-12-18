//! Registry access: reading keys and values with explicit 32/64-bit views, change
//! notifications, and the few writes removal and restore need.

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, FILETIME, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_ALL_ACCESS, KEY_NOTIFY, KEY_READ,
    KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_CREATE_KEY_DISPOSITION, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
    REG_NOTIFY_THREAD_AGNOSTIC, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
    RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

use crate::OsError;
use crate::event::Event;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Root {
    LocalMachine,
    CurrentUser,
    Users,
    ClassesRoot,
}

impl Root {
    fn hkey(self) -> HKEY {
        match self {
            Self::LocalMachine => HKEY_LOCAL_MACHINE,
            Self::CurrentUser => HKEY_CURRENT_USER,
            Self::Users => HKEY_USERS,
            Self::ClassesRoot => HKEY_CLASSES_ROOT,
        }
    }
}

/// Which registry view to open on 64-bit Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    /// The native 64-bit view.
    Native,
    /// The 32-bit view (`WOW6432Node` redirection).
    Wow32,
}

impl View {
    fn flag(self) -> REG_SAM_FLAGS {
        match self {
            Self::Native => KEY_WOW64_64KEY,
            Self::Wow32 => KEY_WOW64_32KEY,
        }
    }
}

pub mod kind {
    pub const NONE: u32 = 0;
    pub const SZ: u32 = 1;
    pub const EXPAND_SZ: u32 = 2;
    pub const BINARY: u32 = 3;
    pub const DWORD: u32 = 4;
    pub const DWORD_BIG_ENDIAN: u32 = 5;
    pub const LINK: u32 = 6;
    pub const MULTI_SZ: u32 = 7;
    pub const RESOURCE_LIST: u32 = 8;
    pub const QWORD: u32 = 11;
}

/// A value with its raw data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Value {
    pub name: String,
    pub kind: u32,
    pub data: Vec<u8>,
}

impl Value {
    /// Text for string types and numbers; `None` for binary and other kinds.
    pub fn as_text(&self) -> Option<String> {
        let utf16 = |d: &[u8]| -> Vec<u16> { d.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect() };
        match self.kind {
            kind::SZ | kind::EXPAND_SZ => {
                let units = utf16(&self.data);
                let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
                Some(String::from_utf16_lossy(&units[..end]))
            }
            kind::MULTI_SZ => {
                let units = utf16(&self.data);
                let parts: Vec<String> =
                    units.split(|u| *u == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect();
                Some(parts.join("; "))
            }
            kind::DWORD if self.data.len() >= 4 => Some(u32::from_le_bytes(self.data[..4].try_into().ok()?).to_string()),
            kind::QWORD if self.data.len() >= 8 => Some(u64::from_le_bytes(self.data[..8].try_into().ok()?).to_string()),
            _ => None,
        }
    }

    pub fn string(name: &str, text: &str) -> Self {
        let data = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        Self { name: name.to_owned(), kind: kind::SZ, data }
    }

    pub fn dword(name: &str, v: u32) -> Self {
        Self { name: name.to_owned(), kind: kind::DWORD, data: v.to_le_bytes().to_vec() }
    }
}

/// An open registry key, closed on drop.
#[derive(Debug)]
pub struct Key {
    hkey: HKEY,
}

// SAFETY: registry key handles may be used and closed from any thread.
unsafe impl Send for Key {}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key was opened by this wrapper and is closed exactly once.
        let _ = unsafe { RegCloseKey(self.hkey) };
    }
}

fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn check(operation: &'static str, code: WIN32_ERROR) -> Result<(), OsError> {
    if code.is_ok() { Ok(()) } else { Err(OsError::from_win32(operation, code)) }
}

fn filetime_to_i64(ft: FILETIME) -> i64 {
    ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i64
}

/// Opens a key for reading. `Ok(None)` if it does not exist.
pub fn open(root: Root, subkey: &str, view: View) -> Result<Option<Key>, OsError> {
    open_with(root, subkey, view, KEY_READ)
}

/// Opens a key for any change (used by removal and restore, after the guards).
pub fn open_writable(root: Root, subkey: &str, view: View) -> Result<Option<Key>, OsError> {
    open_with(root, subkey, view, KEY_ALL_ACCESS)
}

fn open_with(root: Root, subkey: &str, view: View, access: REG_SAM_FLAGS) -> Result<Option<Key>, OsError> {
    let name = wz(subkey);
    let mut hkey = HKEY::default();
    // SAFETY: name is NUL-terminated; hkey receives the opened handle.
    let code = unsafe { RegOpenKeyExW(root.hkey(), PCWSTR(name.as_ptr()), None, access | view.flag(), &mut hkey) };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check("RegOpenKeyExW", code)?;
    Ok(Some(Key { hkey }))
}

/// Creates (or opens) a key for writing.
pub fn create(root: Root, subkey: &str, view: View) -> Result<Key, OsError> {
    let name = wz(subkey);
    let mut hkey = HKEY::default();
    let mut disposition = REG_CREATE_KEY_DISPOSITION::default();
    // SAFETY: name is NUL-terminated; out parameters are valid.
    let code = unsafe {
        RegCreateKeyExW(
            root.hkey(),
            PCWSTR(name.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS | view.flag(),
            None,
            &mut hkey,
            Some(&mut disposition),
        )
    };
    check("RegCreateKeyExW", code)?;
    Ok(Key { hkey })
}

/// Deletes a key and everything below it. `Ok(false)` if it did not exist.
pub fn delete_tree(root: Root, subkey: &str, view: View) -> Result<bool, OsError> {
    if subkey.trim_matches('\\').is_empty() {
        return Err(OsError::from_code("RegDeleteTreeW(refused: hive root)", 87));
    }
    let Some(parent_path) = subkey.rsplit_once('\\').map(|(p, _)| p.to_owned()).or(Some(String::new())) else {
        return Ok(false);
    };
    let leaf = subkey.rsplit('\\').next().unwrap_or(subkey);
    let Some(parent) = open_writable(root, &parent_path, view)? else { return Ok(false) };
    let leaf_w = wz(leaf);
    // SAFETY: leaf_w is NUL-terminated; parent is open with write access.
    let code = unsafe { RegDeleteTreeW(parent.hkey, PCWSTR(leaf_w.as_ptr())) };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    check("RegDeleteTreeW", code)?;
    // RegDeleteTreeW leaves the (now empty) key itself; remove it.
    let code = unsafe {
        // SAFETY: as above.
        windows::Win32::System::Registry::RegDeleteKeyExW(parent.hkey, PCWSTR(leaf_w.as_ptr()), view.flag().0, None)
    };
    if code != ERROR_FILE_NOT_FOUND {
        check("RegDeleteKeyExW", code)?;
    }
    Ok(true)
}

impl Key {
    /// Immediate subkeys with their last-write times.
    pub fn subkeys(&self) -> Result<Vec<(String, i64)>, OsError> {
        let mut out = Vec::new();
        let mut buffer = vec![0u16; 256];
        for index in 0.. {
            let mut len = buffer.len() as u32;
            let mut ft = FILETIME::default();
            // SAFETY: buffer has `len` units; out parameters are valid.
            let code = unsafe {
                RegEnumKeyExW(self.hkey, index, Some(windows::core::PWSTR(buffer.as_mut_ptr())), &mut len, None, None, None, Some(&mut ft))
            };
            if code == ERROR_NO_MORE_ITEMS {
                break;
            }
            if code == ERROR_MORE_DATA {
                buffer.resize(buffer.len() * 2, 0);
                continue;
            }
            check("RegEnumKeyExW", code)?;
            out.push((String::from_utf16_lossy(&buffer[..len as usize]), filetime_to_i64(ft)));
        }
        Ok(out)
    }

    /// Every value with its data.
    pub fn values(&self) -> Result<Vec<Value>, OsError> {
        let (mut max_name, mut max_data) = (0u32, 0u32);
        // SAFETY: out parameters are valid.
        check("RegQueryInfoKeyW", unsafe {
            RegQueryInfoKeyW(self.hkey, None, None, None, None, None, None, None, Some(&mut max_name), Some(&mut max_data), None, None)
        })?;
        let mut out = Vec::new();
        let mut name = vec![0u16; max_name as usize + 1];
        let mut data = vec![0u8; max_data as usize + 2];
        let mut index = 0u32;
        loop {
            let mut name_len = name.len() as u32;
            let mut data_len = data.len() as u32;
            let mut ty = 0u32;
            // SAFETY: buffers are valid for the given lengths.
            let code = unsafe {
                RegEnumValueW(
                    self.hkey,
                    index,
                    Some(windows::core::PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut ty),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if code == ERROR_NO_MORE_ITEMS {
                break;
            }
            if code == ERROR_MORE_DATA {
                // A value grew between the size query and the read.
                name.resize(name.len().max(name_len as usize + 1) * 2, 0);
                data.resize(data.len().max(data_len as usize) * 2, 0);
                continue;
            }
            check("RegEnumValueW", code)?;
            out.push(Value {
                name: String::from_utf16_lossy(&name[..name_len as usize]),
                kind: ty,
                data: data[..data_len as usize].to_vec(),
            });
            index += 1;
        }
        Ok(out)
    }

    /// One value, `None` if absent.
    pub fn value(&self, name: &str) -> Result<Option<Value>, OsError> {
        let name_w = wz(name);
        let mut ty = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        // SAFETY: size query with no buffer.
        let code = unsafe { RegQueryValueExW(self.hkey, PCWSTR(name_w.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check("RegQueryValueExW", code)?;
        let mut data = vec![0u8; len as usize];
        // SAFETY: data has `len` bytes.
        let code = unsafe {
            RegQueryValueExW(self.hkey, PCWSTR(name_w.as_ptr()), None, Some(&mut ty), Some(data.as_mut_ptr()), Some(&mut len))
        };
        check("RegQueryValueExW", code)?;
        data.truncate(len as usize);
        Ok(Some(Value { name: name.to_owned(), kind: ty.0, data }))
    }

    pub fn last_write_time(&self) -> Result<i64, OsError> {
        let mut ft = FILETIME::default();
        // SAFETY: out parameter is valid.
        check("RegQueryInfoKeyW", unsafe {
            RegQueryInfoKeyW(self.hkey, None, None, None, None, None, None, None, None, None, None, Some(&mut ft))
        })?;
        Ok(filetime_to_i64(ft))
    }

    pub fn set_value(&self, value: &Value) -> Result<(), OsError> {
        let name = wz(&value.name);
        // SAFETY: name is NUL-terminated; data is a valid slice.
        check("RegSetValueExW", unsafe {
            RegSetValueExW(self.hkey, PCWSTR(name.as_ptr()), None, REG_VALUE_TYPE(value.kind), Some(&value.data))
        })
    }

    /// `Ok(false)` if the value did not exist.
    pub fn delete_value(&self, name: &str) -> Result<bool, OsError> {
        let name_w = wz(name);
        // SAFETY: name_w is NUL-terminated.
        let code = unsafe { RegDeleteValueW(self.hkey, PCWSTR(name_w.as_ptr())) };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        check("RegDeleteValueW", code)?;
        Ok(true)
    }

    /// Arms a one-shot notification on `event` for name and value changes in this key's
    /// subtree. Re-arm after each signal.
    pub fn notify(&self, event: &Event) -> Result<(), OsError> {
        // SAFETY: the event outlives the registration (callers keep it with the key).
        check("RegNotifyChangeKeyValue", unsafe {
            RegNotifyChangeKeyValue(
                self.hkey,
                true,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC,
                Some(event.raw()),
                true,
            )
        })
    }
}

/// Opens a key for notifications only.
pub fn open_for_notify(root: Root, subkey: &str, view: View) -> Result<Option<Key>, OsError> {
    open_with(root, subkey, view, KEY_NOTIFY | KEY_READ)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_text_conversion() {
        assert_eq!(Value::string("a", "hello").as_text().as_deref(), Some("hello"));
        assert_eq!(Value::dword("d", 42).as_text().as_deref(), Some("42"));
        let multi: Vec<u8> = "a\0b\0\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(Value { name: "m".into(), kind: kind::MULTI_SZ, data: multi }.as_text().as_deref(), Some("a; b"));
        assert_eq!(Value { name: "b".into(), kind: kind::BINARY, data: vec![1, 2] }.as_text(), None);
    }
}
