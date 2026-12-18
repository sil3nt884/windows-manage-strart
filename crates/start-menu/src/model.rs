//! What the menu shows, decided without touching Windows: the Windows XP layout (pinned and
//! frequently used programs on the left, places on the right), and program search.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::catalog::Program;
use crate::store::{Store, fold};
use crate::userassist::Usage;

/// A row on the left: something to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub target: String,
}

/// How many programs the frequently-used list holds at most.
pub const FREQUENT: usize = 8;

/// The frequently-used list: what this menu started most, together with what Windows
/// recorded before (UserAssist), most used first. Pinned and removed items are left out;
/// so is anything no longer installed.
pub fn frequent(store: &Store, windows_usage: &[Usage], programs: &[Program], limit: usize) -> Vec<Entry> {
    use std::collections::HashMap;
    let by_target: HashMap<String, &Program> = programs.iter().map(|p| (fold(&p.target()), p)).collect();
    let mut tally: HashMap<String, (u32, i64, String, String)> = HashMap::new();
    let mut add = |target: &str, name: String, count: u32, last: i64| {
        let e = tally.entry(fold(target)).or_insert((0, 0, name, target.to_owned()));
        e.0 = e.0.saturating_add(count);
        e.1 = e.1.max(last);
    };
    for u in windows_usage {
        let target = crate::catalog::apps_folder_target(&u.app_id);
        if let Some(p) = by_target.get(&fold(&target)) {
            add(&target, p.name.clone(), u.count, u.last_ft);
        }
    }
    for (folded, &(count, last)) in &store.uses {
        if let Some(p) = by_target.get(folded) {
            add(&p.target(), p.name.clone(), count, last);
        } else if let Some(name) = path_item_name(folded) {
            add(folded, name, count, last);
        }
    }
    let pinned: HashSet<String> = store.pins.iter().map(|p| fold(&p.target)).collect();
    let mut rows: Vec<_> = tally.into_iter().filter(|(k, _)| !pinned.contains(k) && !store.hidden.contains(k)).collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(b.1.1.cmp(&a.1.1)).then(a.1.2.to_lowercase().cmp(&b.1.2.to_lowercase())));
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter(|(_, v)| seen.insert(v.2.to_lowercase()))
        .take(limit)
        .map(|(_, (_, _, name, target))| Entry { name, target })
        .collect()
}

/// A program started from a path (a shortcut in All Programs) that still exists.
fn path_item_name(target: &str) -> Option<String> {
    let p = std::path::Path::new(target);
    (p.is_absolute() && p.exists()).then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned())).flatten()
}

/// How well `name` matches the query words: 0 starts with the first word, 1 a word of the
/// name starts with it, 2 contains it. Every other word must appear somewhere.
pub fn rank(name: &str, words: &[String]) -> Option<u8> {
    let n = name.to_lowercase();
    let (first, rest) = words.split_first()?;
    if !rest.iter().all(|w| n.contains(w.as_str())) {
        return None;
    }
    if n.starts_with(first.as_str()) {
        Some(0)
    } else if n.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(first.as_str())) {
        Some(1)
    } else if n.contains(first.as_str()) {
        Some(2)
    } else {
        None
    }
}

pub fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

/// Programs matching the query, best first; among equals, the more used, then the shorter name.
pub fn search_programs(programs: &[Program], query: &str, store: &Store, limit: usize) -> Vec<Entry> {
    let w = words(query);
    let mut hits: Vec<(u8, u32, &Program)> = programs
        .iter()
        .filter_map(|p| rank(&p.name, &w).map(|r| (r, store.uses.get(&fold(&p.target())).map_or(0, |u| u.0), p)))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.name.len().cmp(&b.2.name.len())).then(a.2.name.cmp(&b.2.name)));
    let mut seen = HashSet::new();
    hits.into_iter()
        .filter(|h| seen.insert(h.2.name.to_lowercase()))
        .take(limit)
        .map(|(_, _, p)| Entry { name: p.name.clone(), target: p.target() })
        .collect()
}

/// A row on the right, as on the Windows XP Start menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Open { label: String, target: String },
    /// "Recent items", opening a list of recently used documents.
    Recent,
    /// The Run dialog.
    Run,
    Separator,
}

/// The user's folders the right column links to.
#[derive(Debug, Clone, Default)]
pub struct Folders {
    pub documents: Option<PathBuf>,
    pub pictures: Option<PathBuf>,
    pub music: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    /// `windows-manager.exe`, if it is installed beside this program.
    pub windows_manager: Option<PathBuf>,
}

pub const THIS_PC: &str = r"shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
pub const NETWORK: &str = r"shell:::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";
pub const CONTROL_PANEL: &str = r"shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}";
pub const PRINTERS: &str = r"shell:::{A8A91A66-3A7D-4424-8D24-04E180695C7A}";
pub const SETTINGS: &str = r"shell:AppsFolder\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";
pub const DEFAULT_APPS: &str = "ms-settings:defaultapps";

/// The right column: My Documents … My Network Places, then Control Panel and printers, then
/// Search (here: Windows Manager) and Run, in Windows XP's order and with today's names.
pub fn places(f: &Folders) -> Vec<Place> {
    let open = |label: &str, target: String| Place::Open { label: label.to_owned(), target };
    let folder = |label: &str, p: &Option<PathBuf>| p.as_ref().map(|p| open(label, p.to_string_lossy().into_owned()));
    let mut v = Vec::new();
    v.extend(folder("Documents", &f.documents));
    v.push(Place::Recent);
    v.extend(folder("Pictures", &f.pictures));
    v.extend(folder("Music", &f.music));
    v.extend(folder("Downloads", &f.downloads));
    v.push(open("This PC", THIS_PC.into()));
    v.push(open("Network", NETWORK.into()));
    v.push(Place::Separator);
    v.push(open("Control Panel", CONTROL_PANEL.into()));
    v.push(open("Settings", SETTINGS.into()));
    v.push(open("Default apps", DEFAULT_APPS.into()));
    v.push(open("Devices and Printers", PRINTERS.into()));
    v.push(Place::Separator);
    v.extend(folder("Windows Manager", &f.windows_manager));
    v.push(Place::Run);
    v
}

/// One line of the All programs list: a folder (open or closed) or a program, indented by depth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeItem {
    pub name: String,
    pub depth: usize,
    pub kind: TreeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeKind {
    /// `key` names the folder by its path from the top (names joined by `\`).
    Folder { key: String, open: bool },
    Program { target: String },
}

/// The All programs list as shown: the tree's items in order, with the contents of the open
/// folders (`open` holds their keys) below them.
pub fn visible_tree(nodes: &[crate::catalog::Node], open: &HashSet<String>) -> Vec<TreeItem> {
    fn walk(nodes: &[crate::catalog::Node], parent: &str, depth: usize, open: &HashSet<String>, out: &mut Vec<TreeItem>) {
        for n in nodes {
            match &n.kind {
                crate::catalog::NodeKind::Folder(children) => {
                    let key = if parent.is_empty() { n.name.clone() } else { format!("{parent}\\{}", n.name) };
                    let is_open = open.contains(&key);
                    out.push(TreeItem { name: n.name.clone(), depth, kind: TreeKind::Folder { key: key.clone(), open: is_open } });
                    if is_open {
                        walk(children, &key, depth + 1, open, out);
                    }
                }
                crate::catalog::NodeKind::Item(target) => out.push(TreeItem { name: n.name.clone(), depth, kind: TreeKind::Program { target: target.clone() } }),
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, "", 0, open, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(name: &str, id: &str) -> Program {
        Program { name: name.into(), app_id: id.into() }
    }

    fn usage(id: &str, count: u32, last: i64) -> Usage {
        Usage { app_id: id.into(), count, last_ft: last }
    }

    #[test]
    fn frequent_combines_windows_and_own_counts_and_skips_pinned_hidden_and_gone() {
        let programs = [program("Notepad", "notepad!App"), program("Paint", "paint!App"), program("Calculator", "calc!App"), program("Mail", "mail!App")];
        let mut store = Store::default();
        store.pin(&programs[3].target(), "Mail");
        store.uses.insert(fold(&programs[1].target()), (4, 50));
        store.hide(&programs[2].target());
        let windows = [usage("notepad!App", 3, 10), usage("paint!App", 1, 5), usage("calc!App", 9, 9), usage("mail!App", 20, 1), usage("uninstalled!App", 50, 1)];
        let f = frequent(&store, &windows, &programs, FREQUENT);
        assert_eq!(f.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Paint", "Notepad"]);
        assert_eq!(f[0].target, programs[1].target());
        assert_eq!(frequent(&store, &windows, &programs, 1).len(), 1);
    }

    #[test]
    fn ties_go_to_the_most_recent() {
        let programs = [program("A", "a!x"), program("B", "b!x")];
        let windows = [usage("a!x", 2, 1), usage("b!x", 2, 7)];
        let f = frequent(&Store::default(), &windows, &programs, FREQUENT);
        assert_eq!(f.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["B", "A"]);
    }

    #[test]
    fn program_search_ranks_starts_before_word_starts_before_contains() {
        let programs = [
            program("Windows PowerToys", "pt!x"),
            program("Paint", "paint!x"),
            program("Paint 3D", "p3d!x"),
            program("Snipping Tool", "snip!x"),
            program("WordPad", "wordpad!x"),
            program("paint", "duplicate!x"),
        ];
        let names = |q: &str| search_programs(&programs, q, &Store::default(), 10).into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names("pa"), ["Paint", "Paint 3D", "WordPad"]);
        assert_eq!(names("TO"), ["Snipping Tool", "Windows PowerToys"]);
        assert_eq!(names("paint 3"), ["Paint 3D"]);
        assert!(names("zzz").is_empty());
        assert!(names("   ").is_empty());
    }

    #[test]
    fn program_search_prefers_what_was_started_more() {
        let programs = [program("Paint", "a!x"), program("Paint 3D", "b!x")];
        let mut store = Store::default();
        store.uses.insert(fold(&programs[1].target()), (5, 0));
        let r = search_programs(&programs, "paint", &store, 10);
        assert_eq!(r[0].name, "Paint 3D");
    }

    #[test]
    fn the_right_column_follows_windows_xp() {
        let f = Folders {
            documents: Some(r"C:\Users\u\Documents".into()),
            pictures: Some(r"C:\Users\u\Pictures".into()),
            music: None,
            downloads: Some(r"C:\Users\u\Downloads".into()),
            windows_manager: Some(r"C:\WM\windows-manager.exe".into()),
        };
        let labels: Vec<String> = places(&f)
            .iter()
            .map(|p| match p {
                Place::Open { label, .. } => label.clone(),
                Place::Recent => "Recent items".into(),
                Place::Run => "Run…".into(),
                Place::Separator => "—".into(),
            })
            .collect();
        assert_eq!(
            labels,
            [
                "Documents", "Recent items", "Pictures", "Downloads", "This PC", "Network", "—", "Control Panel", "Settings",
                "Default apps", "Devices and Printers", "—", "Windows Manager", "Run…"
            ]
        );
    }

    #[test]
    fn the_all_programs_list_shows_open_folders_contents_indented() {
        use crate::catalog::{Node, NodeKind};
        let item = |n: &str| Node { name: n.into(), kind: NodeKind::Item(format!(r"C:\{n}.lnk")) };
        let tree = vec![
            Node { name: "Accessories".into(), kind: NodeKind::Folder(vec![Node { name: "Tools".into(), kind: NodeKind::Folder(vec![item("Deep")]) }, item("Paint")]) },
            Node { name: "Games".into(), kind: NodeKind::Folder(vec![item("Chess")]) },
            item("Notepad"),
        ];
        let closed = visible_tree(&tree, &HashSet::new());
        let names: Vec<&str> = closed.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Accessories", "Games", "Notepad"]);
        assert_eq!(closed[0].kind, TreeKind::Folder { key: "Accessories".into(), open: false });

        let open: HashSet<String> = ["Accessories".to_owned(), r"Accessories\Tools".to_owned()].into();
        let shown = visible_tree(&tree, &open);
        let lines: Vec<(usize, &str)> = shown.iter().map(|t| (t.depth, t.name.as_str())).collect();
        assert_eq!(lines, [(0, "Accessories"), (1, "Tools"), (2, "Deep"), (1, "Paint"), (0, "Games"), (0, "Notepad")]);
        assert_eq!(shown[2].kind, TreeKind::Program { target: r"C:\Deep.lnk".into() });
        // A subfolder stays hidden while its parent is closed, even if it was left open.
        let only_child: HashSet<String> = [r"Accessories\Tools".to_owned()].into();
        assert_eq!(visible_tree(&tree, &only_child).len(), 3);
    }
}
