//! The programs the menu offers: Windows' list of applications (the Applications folder,
//! which includes Store apps) for search and the frequently-used list, and the Start Menu
//! folders as a tree for "All Programs", like Windows XP showed it.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// A program as the Applications folder lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    /// Its application ID (the folder's parsing name).
    pub app_id: String,
}

impl Program {
    /// What the shell opens to start it.
    pub fn target(&self) -> String {
        apps_folder_target(&self.app_id)
    }

    /// Packaged (Store) apps have IDs of the form `<package family>!<app>`.
    pub fn is_packaged(&self) -> bool {
        self.app_id.contains('!') && !self.app_id.contains('\\')
    }
}

pub fn apps_folder_target(app_id: &str) -> String {
    format!(r"shell:AppsFolder\{app_id}")
}

/// One entry of "All Programs".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub kind: NodeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Folder(Vec<Node>),
    /// What the shell opens: a shortcut file, or `shell:AppsFolder\…`.
    Item(String),
}

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
/// Kinds of file the Start Menu folders hold that are worth listing.
const LISTED: &[&str] = &["lnk", "url", "appref-ms", "exe", "msc"];

fn sort_key(n: &Node) -> (bool, String) {
    (matches!(n.kind, NodeKind::Item(_)), n.name.to_lowercase())
}

fn merge_into(nodes: &mut Vec<Node>, dir: &Path, depth: usize) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
            continue;
        }
        let path = entry.path();
        if meta.is_dir() {
            if depth >= 8 {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let folded = name.to_lowercase();
            let i = match nodes.iter().position(|n| matches!(n.kind, NodeKind::Folder(_)) && n.name.to_lowercase() == folded) {
                Some(i) => i,
                None => {
                    nodes.push(Node { name, kind: NodeKind::Folder(Vec::new()) });
                    nodes.len() - 1
                }
            };
            if let NodeKind::Folder(children) = &mut nodes[i].kind {
                merge_into(children, &path, depth + 1);
            }
        } else {
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !LISTED.contains(&ext.as_str()) {
                continue;
            }
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let folded = name.to_lowercase();
            // The current user's shortcut wins over the all-users one of the same name.
            if nodes.iter().any(|n| matches!(n.kind, NodeKind::Item(_)) && n.name.to_lowercase() == folded) {
                continue;
            }
            nodes.push(Node { name, kind: NodeKind::Item(path.to_string_lossy().into_owned()) });
        }
    }
}

fn finish(nodes: &mut Vec<Node>) {
    for n in nodes.iter_mut() {
        if let NodeKind::Folder(children) = &mut n.kind {
            finish(children);
        }
    }
    nodes.retain(|n| !matches!(&n.kind, NodeKind::Folder(c) if c.is_empty()));
    nodes.sort_by_cached_key(sort_key);
}

/// Merges Start Menu program folders (the current user's first, then all users'): folders of
/// the same name become one, folders come before programs, both alphabetical, empty folders
/// are left out.
pub fn start_menu_tree(roots: &[PathBuf]) -> Vec<Node> {
    let mut nodes = Vec::new();
    for r in roots {
        merge_into(&mut nodes, r, 0);
    }
    finish(&mut nodes);
    nodes
}

fn names(nodes: &[Node], out: &mut std::collections::HashSet<String>) {
    for n in nodes {
        match &n.kind {
            NodeKind::Folder(c) => names(c, out),
            NodeKind::Item(_) => {
                out.insert(n.name.to_lowercase());
            }
        }
    }
}

/// Adds Store apps, which have no shortcut files, at the top level of the tree, unless a
/// shortcut of the same name is already listed somewhere.
pub fn add_packaged(tree: &mut Vec<Node>, programs: &[Program]) {
    let mut known = std::collections::HashSet::new();
    names(tree, &mut known);
    for p in programs.iter().filter(|p| p.is_packaged()) {
        if known.insert(p.name.to_lowercase()) {
            tree.push(Node { name: p.name.clone(), kind: NodeKind::Item(p.target()) });
        }
    }
    tree.sort_by_cached_key(sort_key);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"").unwrap();
    }

    fn shape(nodes: &[Node]) -> Vec<String> {
        nodes
            .iter()
            .map(|n| match &n.kind {
                NodeKind::Folder(c) => format!("{}/[{}]", n.name, shape(c).join(", ")),
                NodeKind::Item(_) => n.name.clone(),
            })
            .collect()
    }

    #[test]
    fn user_and_common_folders_merge_like_windows_xp() {
        let d = tempfile::tempdir().unwrap();
        let (user, common) = (d.path().join("user"), d.path().join("common"));
        touch(&user.join("Accessories").join("Notepad.lnk"));
        touch(&common.join("accessories").join("Paint.lnk"));
        touch(&common.join("Accessories").join("System Tools").join("Character Map.lnk"));
        touch(&user.join("zeta.lnk"));
        touch(&common.join("Alpha.url"));
        touch(&common.join("Zeta.lnk")); // same name as the user's: the user's wins
        touch(&common.join("Empty").join("readme.txt")); // nothing listable: folder dropped
        touch(&common.join("desktop.ini"));
        let hidden = common.join("Hidden.lnk");
        touch(&hidden);
        set_hidden(&hidden);

        let tree = start_menu_tree(&[user.clone(), common]);
        assert_eq!(shape(&tree), ["Accessories/[System Tools/[Character Map], Notepad, Paint]", "Alpha", "zeta"]);
        let NodeKind::Item(zeta) = &tree[2].kind else { panic!() };
        assert!(zeta.starts_with(&*user.to_string_lossy()), "{zeta}");
    }

    fn set_hidden(p: &Path) {
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated path.
        unsafe {
            windows::Win32::Storage::FileSystem::SetFileAttributesW(
                windows::core::PCWSTR(w.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN,
            )
        }
        .unwrap();
    }

    #[test]
    fn store_apps_join_the_top_level_unless_a_shortcut_has_their_name() {
        let mut tree = vec![
            Node { name: "Games".into(), kind: NodeKind::Folder(vec![Node { name: "Solitaire".into(), kind: NodeKind::Item("s.lnk".into()) }]) },
            Node { name: "Notepad".into(), kind: NodeKind::Item("n.lnk".into()) },
        ];
        let programs = [
            Program { name: "Calculator".into(), app_id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() },
            Program { name: "solitaire".into(), app_id: "Microsoft.MicrosoftSolitaireCollection_8wekyb3d8bbwe!App".into() },
            Program { name: "7-Zip File Manager".into(), app_id: r"{6D809377-6AF0-444B-8957-A3773F02200E}\7-Zip\7zFM.exe".into() },
        ];
        add_packaged(&mut tree, &programs);
        assert_eq!(shape(&tree), ["Games/[Solitaire]", "Calculator", "Notepad"]);
        assert_eq!(tree[1].kind, NodeKind::Item(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
    }
}
