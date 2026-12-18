//! What the menu remembers for the signed-in user: pinned items, how often items were
//! started from it, and items removed from the frequently-used list. A small text file in
//! `%LOCALAPPDATA%\WindowsManager\start-menu.txt`, one item per line:
//!
//! ```text
//! pin<TAB>target<TAB>name
//! use<TAB>target<TAB>count<TAB>last start (FILETIME)
//! hide<TAB>target
//! ```
//!
//! A target is what the shell opens: a path, `shell:AppsFolder\<application ID>` or a shell
//! folder (`shell:::{CLSID}`). Lines that do not parse are dropped.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const MAX_PINS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub target: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Store {
    pub pins: Vec<Pin>,
    /// Folded target → (count, last start).
    pub uses: HashMap<String, (u32, i64)>,
    /// Folded targets removed from the frequently-used list.
    pub hidden: HashSet<String>,
}

pub fn fold(target: &str) -> String {
    target.to_lowercase()
}

fn clean(field: &str) -> Option<&str> {
    (!field.is_empty() && !field.contains(['\t', '\n', '\r'])).then_some(field)
}

impl Store {
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                ["pin", target, name] if !target.is_empty() && !name.is_empty() => {
                    if s.pins.len() < MAX_PINS && !s.is_pinned(target) {
                        s.pins.push(Pin { target: (*target).to_owned(), name: (*name).to_owned() });
                    }
                }
                ["use", target, count, last] if !target.is_empty() => {
                    if let (Ok(c), Ok(l)) = (count.parse::<u32>(), last.parse::<i64>()) {
                        s.uses.insert(fold(target), (c, l));
                    }
                }
                ["hide", target] if !target.is_empty() => {
                    s.hidden.insert(fold(target));
                }
                _ => {}
            }
        }
        s
    }

    pub fn format(&self) -> String {
        let mut out = String::from("# Windows Manager Start menu (this user). Edit only while the menu is closed.\n");
        for p in &self.pins {
            out += &format!("pin\t{}\t{}\n", p.target, p.name);
        }
        let mut uses: Vec<_> = self.uses.iter().collect();
        uses.sort();
        for (t, (c, l)) in uses {
            out += &format!("use\t{t}\t{c}\t{l}\n");
        }
        let mut hidden: Vec<_> = self.hidden.iter().collect();
        hidden.sort();
        for t in hidden {
            out += &format!("hide\t{t}\n");
        }
        out
    }

    pub fn is_pinned(&self, target: &str) -> bool {
        let f = fold(target);
        self.pins.iter().any(|p| fold(&p.target) == f)
    }

    /// Pins at the end of the list. False if already pinned, the list is full or a field
    /// would not survive the file format.
    pub fn pin(&mut self, target: &str, name: &str) -> bool {
        let (Some(target), Some(name)) = (clean(target), clean(name)) else { return false };
        if self.is_pinned(target) || self.pins.len() >= MAX_PINS {
            return false;
        }
        self.pins.push(Pin { target: target.to_owned(), name: name.to_owned() });
        true
    }

    pub fn unpin(&mut self, target: &str) -> bool {
        let f = fold(target);
        let before = self.pins.len();
        self.pins.retain(|p| fold(&p.target) != f);
        self.pins.len() != before
    }

    /// Moves a pin one place up (towards the top of the menu).
    pub fn move_up(&mut self, target: &str) {
        let f = fold(target);
        if let Some(i) = self.pins.iter().position(|p| fold(&p.target) == f)
            && i > 0
        {
            self.pins.swap(i, i - 1);
        }
    }

    pub fn record_use(&mut self, target: &str, now_ft: i64) {
        let Some(target) = clean(target) else { return };
        let f = fold(target);
        self.hidden.remove(&f);
        let e = self.uses.entry(f).or_insert((0, 0));
        e.0 = e.0.saturating_add(1);
        e.1 = now_ft;
    }

    pub fn hide(&mut self, target: &str) {
        if let Some(t) = clean(target) {
            self.hidden.insert(fold(t));
        }
    }
}

/// `%LOCALAPPDATA%\WindowsManager\start-menu.txt`.
pub fn default_path() -> Option<PathBuf> {
    wm_windows_api::known_folders::known_folder(wm_windows_api::known_folders::KnownFolder::LocalAppData)
        .ok()
        .map(|d| d.join("WindowsManager").join("start-menu.txt"))
}

pub fn load(path: &Path) -> Store {
    std::fs::read_to_string(path).map(|t| Store::parse(&t)).unwrap_or_default()
}

/// Writes a new file beside the old one, then replaces it, so a crash never leaves half a file.
pub fn save(path: &Path, store: &Store) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("txt.new");
    std::fs::write(&temp, store.format())?;
    std::fs::rename(&temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_round_trips_and_bad_lines_are_dropped() {
        let mut s = Store::default();
        assert!(s.pin(r"C:\Tools\a.exe", "Tool A"));
        assert!(s.pin(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App", "Calculator"));
        s.record_use(r"C:\Tools\a.exe", 5);
        s.record_use(r"C:\Tools\a.exe", 9);
        s.hide(r"C:\Other\b.exe");
        let text = s.format();
        assert_eq!(Store::parse(&text), s);
        assert_eq!(s.uses[&fold(r"C:\Tools\a.exe")], (2, 9));

        let parsed = Store::parse("pin\tonly-two\nuse\tx\tnot-a-number\t1\nnonsense\n\npin\tC:\\a\tA\nhide\t\n");
        assert_eq!(parsed.pins, vec![Pin { target: r"C:\a".into(), name: "A".into() }]);
        assert!(parsed.uses.is_empty() && parsed.hidden.is_empty());
    }

    #[test]
    fn pins_are_unique_limited_and_ordered() {
        let mut s = Store::default();
        assert!(s.pin(r"C:\A.exe", "A"));
        assert!(!s.pin(r"c:\a.EXE", "A again"), "same target, other case");
        assert!(!s.pin("with\ttab", "x"));
        assert!(!s.pin(r"C:\B.exe", "line\nbreak"));
        assert!(s.pin(r"C:\B.exe", "B"));
        s.move_up(r"C:\B.exe");
        assert_eq!(s.pins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["B", "A"]);
        assert!(s.unpin(r"c:\b.exe"));
        assert!(!s.unpin(r"C:\B.exe"));
        for i in 0..MAX_PINS {
            s.pin(&format!(r"C:\{i}.exe"), "n");
        }
        assert_eq!(s.pins.len(), MAX_PINS);
    }

    #[test]
    fn starting_a_hidden_item_brings_it_back() {
        let mut s = Store::default();
        s.hide(r"C:\A.exe");
        assert!(s.hidden.contains(&fold(r"C:\A.exe")));
        s.record_use(r"C:\a.exe", 1);
        assert!(s.hidden.is_empty());
    }

    #[test]
    fn saving_replaces_the_file_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("start-menu.txt");
        let mut s = Store::default();
        s.pin(r"C:\A.exe", "A");
        save(&path, &s).unwrap();
        s.pin(r"C:\B.exe", "B");
        save(&path, &s).unwrap();
        assert_eq!(load(&path), s);
        assert!(!path.with_extension("txt.new").exists());
        assert_eq!(load(&dir.path().join("missing.txt")), Store::default());
    }
}
