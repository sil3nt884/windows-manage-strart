//! Registry backups in a plain, versioned text format of this application (no external tool):
//! hex-encoded key paths, value names and data, so any byte content round-trips.

use wm_core::{Hive, RegistryPath};
use wm_windows_api::OsError;
use wm_windows_api::registry::{self, Root, Value, View};

const HEADER: &str = "WMREG1";

/// A key tree (or single values) captured before deletion.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Backup {
    /// Key paths relative to the backed-up key ("" = the key itself), with their values.
    pub keys: Vec<(String, Vec<Value>)>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

impl Backup {
    pub fn serialize(&self) -> String {
        let mut out = format!("{HEADER}\n");
        for (path, values) in &self.keys {
            out += &format!("K\t{}\n", hex(path.as_bytes()));
            for v in values {
                out += &format!("V\t{}\t{}\t{}\n", hex(v.name.as_bytes()), v.kind, hex(&v.data));
            }
        }
        out
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) {
            return Err("not a Windows Manager registry backup".into());
        }
        let mut b = Self::default();
        for (n, line) in lines.enumerate() {
            let bad = || format!("backup line {} is damaged", n + 2);
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["K", p] => b.keys.push((String::from_utf8(unhex(p).ok_or_else(bad)?).map_err(|_| bad())?, Vec::new())),
                ["V", name, kind, data] => {
                    let v = Value {
                        name: String::from_utf8(unhex(name).ok_or_else(bad)?).map_err(|_| bad())?,
                        kind: kind.parse().map_err(|_| bad())?,
                        data: unhex(data).ok_or_else(bad)?,
                    };
                    b.keys.last_mut().ok_or_else(bad)?.1.push(v);
                }
                [""] => {}
                _ => return Err(bad()),
            }
        }
        Ok(b)
    }
}

pub fn api_root(hive: Hive) -> Root {
    match hive {
        Hive::LocalMachine => Root::LocalMachine,
        Hive::CurrentUser => Root::CurrentUser,
        Hive::Users => Root::Users,
        Hive::ClassesRoot => Root::ClassesRoot,
    }
}

/// Captures a key and everything below it.
pub fn capture_key(path: &RegistryPath, view: View) -> Result<Option<Backup>, OsError> {
    let root = api_root(path.hive);
    let base = path.subkey();
    if registry::open(root, &base, view)?.is_none() {
        return Ok(None);
    }
    let mut b = Backup::default();
    let mut stack = vec![String::new()];
    while let Some(rel) = stack.pop() {
        let full = if rel.is_empty() { base.clone() } else { format!("{base}\\{rel}") };
        let Some(k) = registry::open(root, &full, view)? else { continue };
        b.keys.push((rel.clone(), k.values()?));
        for (name, _) in k.subkeys()? {
            stack.push(if rel.is_empty() { name } else { format!("{rel}\\{name}") });
        }
    }
    Ok(Some(b))
}

/// Captures one value.
pub fn capture_value(key: &RegistryPath, name: &str, view: View) -> Result<Option<Backup>, OsError> {
    let Some(k) = registry::open(api_root(key.hive), &key.subkey(), view)? else { return Ok(None) };
    Ok(k.value(name)?.map(|v| Backup { keys: vec![(String::new(), vec![v])] }))
}

/// Recreates what is missing; existing values are never overwritten. Returns how many values
/// were written.
pub fn restore(path: &RegistryPath, view: View, backup: &Backup) -> Result<usize, OsError> {
    let root = api_root(path.hive);
    let base = path.subkey();
    let mut written = 0;
    for (rel, values) in &backup.keys {
        let full = if rel.is_empty() { base.clone() } else { format!("{base}\\{rel}") };
        let k = registry::create(root, &full, view)?;
        for v in values {
            if k.value(&v.name)?.is_none() {
                k.set_value(v)?;
                written += 1;
            }
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip_and_damage_detection() {
        let b = Backup {
            keys: vec![
                (String::new(), vec![Value::string("a\tb", "x\ny"), Value { name: String::new(), kind: 3, data: vec![0, 255, 9] }]),
                ("Sub\\Deeper".into(), vec![Value::dword("n", 7)]),
                ("Empty".into(), vec![]),
            ],
        };
        assert_eq!(Backup::parse(&b.serialize()).unwrap(), b);
        assert!(Backup::parse("nope").is_err());
        assert!(Backup::parse("WMREG1\nV\t00\t1\t00\n").is_err(), "value before any key");
        assert!(Backup::parse("WMREG1\nK\tzz\n").is_err());
    }
}
