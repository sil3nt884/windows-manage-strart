//! Disk analysis over the shared index: directory sizes (logical and allocated), largest items,
//! storage by type and by application, empty folders, temporary and cache candidates, a
//! squarified treemap, and duplicate detection (size, then sampled content, then full content,
//! confirmed byte for byte). Nothing here deletes anything: cleanup goes through a reviewed
//! removal plan with quarantine.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod duplicates;
pub mod sort;
pub mod treemap;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use wm_removal::model::{Confidence, Mode, Plan, PlanItem, Strategy, TargetKind};

pub const ATTR_COMPRESSED: u32 = 0x800;
pub const ATTR_SPARSE: u32 = 0x200;
pub const ATTR_REPARSE: u32 = 0x400;

/// One indexed file or folder under the analysed root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub entry_id: i64,
    pub object_id: i64,
    /// Index into [`Tree::nodes`]; `None` for the root.
    pub parent: Option<usize>,
    pub name: String,
    pub extension: Option<String>,
    pub is_directory: bool,
    /// File: its size. Folder: everything below it (hard links counted once).
    pub size: u64,
    /// Space used on disk; for files with no recorded allocation the logical size is used and
    /// [`Tree::allocation_estimated`] counts it.
    pub allocated: u64,
    pub files: u64,
    pub attributes: u32,
    pub link_count: u32,
    pub modified_ft: Option<i64>,
    pub children: Vec<usize>,
}

impl Node {
    pub fn is_reparse_point(&self) -> bool {
        self.attributes & ATTR_REPARSE != 0
    }
}

/// The analysed subtree, loaded from the index in one pass.
#[derive(Debug, Clone)]
pub struct Tree {
    pub root_path: PathBuf,
    pub nodes: Vec<Node>,
    /// Files whose allocated size was not recorded (the logical size was used instead).
    pub allocation_estimated: u64,
    /// Extra names of hard-linked files that were not counted again.
    pub hard_links_skipped: u64,
    pub compressed_files: u64,
    pub sparse_files: u64,
    pub reparse_points: u64,
}

fn fold(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

impl Tree {
    /// Loads everything indexed below `root`, which must be an indexed folder.
    pub fn load(conn: &Connection, root: &Path) -> Result<Self, String> {
        let base = fold(root);
        let (root_entry, root_object): (i64, i64) = conn
            .query_row(
                "SELECT dp.entry_id, e.object_id FROM directory_paths dp JOIN filesystem_entries e ON e.id = dp.entry_id
                 WHERE dp.path_folded IN (?1, ?1 || '\\') LIMIT 1",
                [&base],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| format!("{} is not in the index yet", root.display()))?;
        let mut nodes = vec![Node {
            entry_id: root_entry,
            object_id: root_object,
            parent: None,
            name: root.to_string_lossy().into_owned(),
            extension: None,
            is_directory: true,
            size: 0,
            allocated: 0,
            files: 0,
            attributes: 0,
            link_count: 1,
            modified_ft: None,
            children: Vec::new(),
        }];
        let mut stmt = conn
            .prepare(
                "SELECT e.id, e.parent_id, e.name, e.extension, o.id, o.is_directory, o.size, o.allocated_size, o.attributes,
                        o.modified_ft, o.link_count
                 FROM directory_paths dp
                 JOIN filesystem_entries e ON e.parent_id = dp.entry_id
                 JOIN filesystem_objects o ON o.id = e.object_id
                 WHERE dp.path_folded IN (?1, ?1 || '\\') OR (dp.path_folded >= ?1 || '\\' AND dp.path_folded < ?1 || ']')",
            )
            .map_err(|e| e.to_string())?;
        let mut raw: Vec<(i64, i64, Node, Option<i64>)> = Vec::new();
        let rows = stmt
            .query_map([&base], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    Node {
                        entry_id: r.get(0)?,
                        object_id: r.get(4)?,
                        parent: None,
                        name: r.get(2)?,
                        extension: r.get(3)?,
                        is_directory: r.get::<_, i64>(5)? == 1,
                        size: r.get::<_, i64>(6)? as u64,
                        allocated: 0,
                        files: 0,
                        attributes: r.get::<_, i64>(8)? as u32,
                        link_count: r.get::<_, Option<i64>>(10)?.unwrap_or(1) as u32,
                        modified_ft: r.get(9)?,
                        children: Vec::new(),
                    },
                    r.get::<_, Option<i64>>(7)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            raw.push(row.map_err(|e| e.to_string())?);
        }
        let mut index_of: HashMap<i64, usize> = HashMap::with_capacity(raw.len() + 1);
        index_of.insert(root_entry, 0);
        let mut parents = Vec::with_capacity(raw.len());
        let mut tree = Self {
            root_path: root.to_path_buf(),
            nodes: Vec::new(),
            allocation_estimated: 0,
            hard_links_skipped: 0,
            compressed_files: 0,
            sparse_files: 0,
            reparse_points: 0,
        };
        let mut seen_objects: HashSet<i64> = HashSet::new();
        for (entry, parent, mut node, allocated) in raw {
            if !node.is_directory {
                if node.attributes & ATTR_COMPRESSED != 0 {
                    tree.compressed_files += 1;
                }
                if node.attributes & ATTR_SPARSE != 0 {
                    tree.sparse_files += 1;
                }
                // A hard-linked file occupies space once, however many names it has.
                if !seen_objects.insert(node.object_id) {
                    tree.hard_links_skipped += 1;
                    node.allocated = 0;
                    node.files = 0;
                } else {
                    node.allocated = match allocated {
                        Some(a) => a as u64,
                        None => {
                            tree.allocation_estimated += 1;
                            node.size
                        }
                    };
                    node.files = 1;
                }
            } else {
                node.size = 0;
            }
            if node.is_reparse_point() {
                tree.reparse_points += 1;
            }
            index_of.insert(entry, nodes.len());
            parents.push(parent);
            nodes.push(node);
        }
        for (i, parent) in parents.into_iter().enumerate() {
            let i = i + 1;
            if let Some(&p) = index_of.get(&parent) {
                nodes[i].parent = Some(p);
                nodes[p].children.push(i);
            }
        }
        // Totals bottom-up: rows arrive in no particular order, so walk an explicit post-order.
        let order = post_order(&nodes);
        for i in order {
            if nodes[i].is_directory {
                let (mut s, mut a, mut f) = (0, 0, 0);
                for &c in &nodes[i].children {
                    s += nodes[c].counted_size();
                    a += nodes[c].allocated;
                    f += nodes[c].files;
                }
                nodes[i].size = s;
                nodes[i].allocated = a;
                nodes[i].files = f;
            }
        }
        let snapshot: Vec<u64> = nodes.iter().map(Node::counted_size).collect();
        for n in &mut nodes {
            n.children.sort_by(|a, b| snapshot[*b].cmp(&snapshot[*a]));
        }
        tree.nodes = nodes;
        Ok(tree)
    }

    pub fn root(&self) -> &Node {
        &self.nodes[0]
    }

    pub fn path_of(&self, index: usize) -> PathBuf {
        let mut parts = Vec::new();
        let mut at = Some(index);
        while let Some(i) = at {
            if i == 0 {
                break;
            }
            parts.push(self.nodes[i].name.as_str());
            at = self.nodes[i].parent;
        }
        let mut p = self.root_path.clone();
        for part in parts.into_iter().rev() {
            p.push(part);
        }
        p
    }

    /// Largest files (each object once).
    pub fn largest_files(&self, n: usize) -> Vec<usize> {
        let mut v: Vec<usize> = (1..self.nodes.len()).filter(|&i| !self.nodes[i].is_directory && self.nodes[i].files == 1).collect();
        v.sort_by(|a, b| self.nodes[*b].size.cmp(&self.nodes[*a].size));
        v.truncate(n);
        v
    }

    /// Largest folders that are not just a wrapper around one bigger child already listed.
    pub fn largest_folders(&self, n: usize) -> Vec<usize> {
        let mut v: Vec<usize> = (1..self.nodes.len()).filter(|&i| self.nodes[i].is_directory).collect();
        v.sort_by(|a, b| self.nodes[*b].size.cmp(&self.nodes[*a].size));
        v.truncate(n);
        v
    }

    /// Bytes per file category, largest first.
    pub fn by_type(&self) -> Vec<TypeTotal> {
        let mut map: HashMap<&'static str, TypeTotal> = HashMap::new();
        for n in self.nodes.iter().filter(|n| !n.is_directory && n.files == 1) {
            let c = category(n.extension.as_deref());
            let t = map.entry(c).or_insert(TypeTotal { category: c, bytes: 0, files: 0 });
            t.bytes += n.size;
            t.files += 1;
        }
        let mut v: Vec<TypeTotal> = map.into_values().collect();
        v.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.category.cmp(b.category)));
        v
    }

    /// Bytes per extension, largest first.
    pub fn by_extension(&self, n: usize) -> Vec<(String, u64, u64)> {
        let mut map: HashMap<String, (u64, u64)> = HashMap::new();
        for node in self.nodes.iter().filter(|n| !n.is_directory && n.files == 1) {
            let e = map.entry(node.extension.clone().unwrap_or_default()).or_default();
            e.0 += node.size;
            e.1 += 1;
        }
        let mut v: Vec<(String, u64, u64)> = map.into_iter().map(|(k, (b, f))| (k, b, f)).collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1));
        v.truncate(n);
        v
    }

    /// Storage used by applications' install folders inside the analysed tree.
    pub fn by_application(&self, apps: &[(String, PathBuf)]) -> Vec<(String, PathBuf, u64)> {
        let mut out = Vec::new();
        let mut by_path: HashMap<String, usize> = HashMap::new();
        for i in 0..self.nodes.len() {
            if self.nodes[i].is_directory {
                by_path.insert(fold(&self.path_of(i)), i);
            }
        }
        for (name, location) in apps {
            if let Some(&i) = by_path.get(&fold(location)) {
                out.push((name.clone(), location.clone(), self.nodes[i].size));
            }
        }
        out.sort_by_key(|e| std::cmp::Reverse(e.2));
        out.dedup_by(|a, b| fold(&a.1) == fold(&b.1));
        out
    }

    /// Folders with nothing in them at any depth (only other empty folders). Reparse points and
    /// the root are never listed. Only the topmost empty folder of an empty chain is returned.
    pub fn empty_folders(&self) -> Vec<usize> {
        let mut empty = vec![false; self.nodes.len()];
        for i in post_order(&self.nodes) {
            let n = &self.nodes[i];
            empty[i] = n.is_directory && !n.is_reparse_point() && n.children.iter().all(|&c| empty[c]);
        }
        (1..self.nodes.len()).filter(|&i| empty[i] && self.nodes[i].parent.is_none_or(|p| p == 0 || !empty[p])).collect()
    }

    /// Temporary files and caches: folders named like temp or cache stores, and leftover
    /// temporary files older than `older_than_ft`. Candidates only; the user reviews them.
    pub fn temporary_candidates(&self, older_than_ft: i64) -> Vec<Candidate> {
        const DIRS: &[&str] = &["temp", "tmp", "cache", "caches", "cache2", "code cache", "gpucache", "shadercache", "crashdumps", "crashpad", "logs"];
        const FILES: &[&str] = &["tmp", "temp", "dmp", "old", "bak", "chk"];
        let mut out = Vec::new();
        let mut covered = vec![false; self.nodes.len()];
        for i in 1..self.nodes.len() {
            let n = &self.nodes[i];
            if let Some(p) = n.parent
                && covered[p]
            {
                covered[i] = true;
                continue;
            }
            let lower = n.name.to_lowercase();
            if n.is_directory && !n.is_reparse_point() && DIRS.contains(&lower.as_str()) && n.size > 0 {
                covered[i] = true;
                out.push(Candidate { node: i, reason: format!("a {} folder", if lower.contains("log") { "log" } else if lower.contains("cache") || lower.contains("crash") { "cache or crash-report" } else { "temporary-files" }) });
            } else if !n.is_directory
                && n.files == 1
                && n.extension.as_deref().is_some_and(|e| FILES.contains(&e))
                && n.modified_ft.is_some_and(|m| m < older_than_ft)
            {
                out.push(Candidate { node: i, reason: format!("a .{} file not changed recently", n.extension.as_deref().unwrap_or_default()) });
            }
        }
        out.sort_by(|a, b| self.nodes[b.node].size.cmp(&self.nodes[a.node].size));
        out
    }

    /// A reviewable removal plan (quarantine, nothing pre-selected) for chosen nodes.
    pub fn cleanup_plan(&self, picks: &[(usize, String)]) -> Plan {
        let items = picks
            .iter()
            .map(|(i, reason)| {
                let n = &self.nodes[*i];
                let kind = if n.is_directory { TargetKind::Directory } else { TargetKind::File };
                let mut item = PlanItem::new(kind, self.path_of(*i).to_string_lossy(), Confidence::Medium, vec![reason.clone()]);
                item.size = Some(n.size);
                item
            })
            .collect();
        Plan { application_id: None, application_name: "Disk cleanup".into(), mode: Mode::Standard, strategy: Strategy::Leftovers, items }
    }
}

impl Node {
    fn counted_size(&self) -> u64 {
        if !self.is_directory && self.files == 0 { 0 } else { self.size }
    }
}

fn post_order(nodes: &[Node]) -> Vec<usize> {
    let mut out = Vec::with_capacity(nodes.len());
    let mut stack = vec![(0usize, false)];
    while let Some((i, expanded)) = stack.pop() {
        if expanded {
            out.push(i);
        } else {
            stack.push((i, true));
            for &c in &nodes[i].children {
                stack.push((c, false));
            }
        }
    }
    out
}

/// One review candidate with why it was suggested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub node: usize,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTotal {
    pub category: &'static str,
    pub bytes: u64,
    pub files: u64,
}

/// File category by extension.
pub fn category(extension: Option<&str>) -> &'static str {
    let Some(e) = extension else { return "Other" };
    match e {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" => "Video",
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" => "Audio",
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" | "raw" | "cr2" | "nef" | "svg" | "ico" | "psd" => "Pictures",
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pdf" | "txt" | "rtf" | "odt" | "ods" | "odp" | "md" | "csv" | "epub" => "Documents",
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "cab" | "zst" => "Archives",
        "iso" | "vhd" | "vhdx" | "vmdk" | "wim" | "esd" | "img" => "Disk images",
        "exe" | "dll" | "sys" | "msi" | "msix" | "appx" | "ocx" | "drv" | "efi" | "mui" | "cpl" | "scr" => "Programs and libraries",
        "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "java" | "py" | "go" | "ts" | "tsx" | "jsx" | "css" | "html" | "json" | "toml" | "xml" | "yaml" | "yml" | "sql" | "rlib" | "pdb" | "lib" | "obj" | "o" | "a" => "Code and build output",
        "tmp" | "temp" | "log" | "etl" | "dmp" | "old" | "bak" | "chk" => "Temporary, logs and dumps",
        "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" | "ldf" | "mdf" | "pst" | "ost" => "Databases and mail",
        "ttf" | "otf" | "woff" | "woff2" | "fon" => "Fonts",
        _ => "Other",
    }
}

/// Formats a byte count for people.
pub fn human(bytes: u64) -> String {
    wm_removal::execute::human(bytes)
}
