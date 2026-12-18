//! The isolation scope: what the application may index, watch and change.
//!
//! * [`Scope::Folder`] (the default for a first run): files are indexed, watched, analysed and
//!   removed only inside one folder; the registry only inside one key; official vendor
//!   uninstallers are not run (they can change anything); processes may be stopped only when
//!   their executable lies inside the folder. Inventories of installed applications, processes
//!   and services are still read, because reading changes nothing.
//! * [`Scope::Computer`]: every supported volume and the registry, with the same protection rules.

use std::fmt;
use std::path::{Path, PathBuf};

/// A registry root that a path can start with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hive {
    LocalMachine,
    CurrentUser,
    Users,
    ClassesRoot,
}

impl Hive {
    pub const fn long_name(self) -> &'static str {
        match self {
            Self::LocalMachine => "HKEY_LOCAL_MACHINE",
            Self::CurrentUser => "HKEY_CURRENT_USER",
            Self::Users => "HKEY_USERS",
            Self::ClassesRoot => "HKEY_CLASSES_ROOT",
        }
    }

    pub const fn short_name(self) -> &'static str {
        match self {
            Self::LocalMachine => "HKLM",
            Self::CurrentUser => "HKCU",
            Self::Users => "HKU",
            Self::ClassesRoot => "HKCR",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_uppercase().as_str() {
            "HKEY_LOCAL_MACHINE" | "HKLM" => Some(Self::LocalMachine),
            "HKEY_CURRENT_USER" | "HKCU" => Some(Self::CurrentUser),
            "HKEY_USERS" | "HKU" => Some(Self::Users),
            "HKEY_CLASSES_ROOT" | "HKCR" => Some(Self::ClassesRoot),
            _ => None,
        }
    }
}

/// A registry key path: a hive and the key names below it (no empty names, no `..`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RegistryPath {
    pub hive: Hive,
    pub components: Vec<String>,
}

impl RegistryPath {
    /// Parses `HKEY_CURRENT_USER\Software\X` or `HKCU\Software\X`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let trimmed = text.trim().trim_end_matches('\\');
        let mut parts = trimmed.split('\\');
        let hive = parts.next().and_then(Hive::parse).ok_or_else(|| format!("{text:?} does not start with a registry hive"))?;
        let mut components = Vec::new();
        for part in parts {
            if part.is_empty() || part == "." || part == ".." || part.contains('\0') {
                return Err(format!("{text:?} has an empty or relative component"));
            }
            components.push(part.to_owned());
        }
        Ok(Self { hive, components })
    }

    /// The key path below the hive, `\`-separated.
    pub fn subkey(&self) -> String {
        self.components.join("\\")
    }

    pub fn depth(&self) -> usize {
        self.components.len()
    }

    /// Whether `self` is `other` or lies below it (case-insensitive, like the registry).
    pub fn is_within(&self, other: &RegistryPath) -> bool {
        self.hive == other.hive
            && self.components.len() >= other.components.len()
            && self.components.iter().zip(&other.components).all(|(a, b)| a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase())
    }

    pub fn child(&self, name: &str) -> Self {
        let mut components = self.components.clone();
        components.push(name.to_owned());
        Self { hive: self.hive, components }
    }
}

impl fmt::Display for RegistryPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.hive.long_name())?;
        for c in &self.components {
            write!(f, "\\{c}")?;
        }
        Ok(())
    }
}

/// Folder isolation settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderScope {
    /// The only folder indexed, watched and changed. Stored as the user chose it.
    pub folder: PathBuf,
    /// The only registry key indexed, watched and changed.
    pub registry_key: RegistryPath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Folder(FolderScope),
    Computer,
}

/// The registry key used in folder isolation unless the user chooses another.
pub const DEFAULT_TEST_REGISTRY_KEY: &str = r"HKEY_CURRENT_USER\Software\WindowsManagerTest";

/// The Task Scheduler folder whose tasks may change in folder isolation.
pub const TEST_TASK_FOLDER: &str = r"\WindowsManagerTest";

impl Scope {
    pub fn folder(folder: impl Into<PathBuf>) -> Self {
        Self::Folder(FolderScope {
            folder: folder.into(),
            registry_key: RegistryPath::parse(DEFAULT_TEST_REGISTRY_KEY).expect("valid constant"),
        })
    }

    pub fn is_isolated(&self) -> bool {
        matches!(self, Self::Folder(_))
    }

    pub fn folder_path(&self) -> Option<&Path> {
        match self {
            Self::Folder(f) => Some(&f.folder),
            Self::Computer => None,
        }
    }

    /// Whether official (vendor) uninstallers may run. They are arbitrary programs that can
    /// change anything, so folder isolation never runs them.
    pub fn allows_vendor_uninstallers(&self) -> bool {
        !self.is_isolated()
    }

    /// One line for status displays.
    pub fn describe(&self) -> String {
        match self {
            Self::Folder(f) => format!(
                "Isolated to the folder {} and the registry key {}",
                f.folder.display(),
                f.registry_key
            ),
            Self::Computer => "Whole computer".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_paths_parse_and_compare() {
        let p = RegistryPath::parse(r"HKCU\Software\WindowsManagerTest\").unwrap();
        assert_eq!(p.hive, Hive::CurrentUser);
        assert_eq!(p.subkey(), r"Software\WindowsManagerTest");
        assert_eq!(p.to_string(), r"HKEY_CURRENT_USER\Software\WindowsManagerTest");
        let child = RegistryPath::parse(r"HKEY_CURRENT_USER\SOFTWARE\windowsmanagertest\A").unwrap();
        assert!(child.is_within(&p));
        assert!(!p.is_within(&child));
        assert!(!RegistryPath::parse(r"HKLM\Software\WindowsManagerTest").unwrap().is_within(&p));
        assert!(!RegistryPath::parse(r"HKCU\Software\WindowsManagerTestX").unwrap().is_within(&p));
        assert!(RegistryPath::parse(r"HKCU\Software\..\X").is_err());
        assert!(RegistryPath::parse(r"HKCU\\X").is_err());
        assert!(RegistryPath::parse(r"HKXX\X").is_err());
    }

    #[test]
    fn folder_scope_forbids_vendor_uninstallers() {
        let s = Scope::folder(r"C:\WMTest");
        assert!(s.is_isolated());
        assert!(!s.allows_vendor_uninstallers());
        assert!(s.describe().contains(r"C:\WMTest"));
        assert!(Scope::Computer.allows_vendor_uninstallers());
    }
}
