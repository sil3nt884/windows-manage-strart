//! Disk page: treemap and lists measured from the index, duplicates, and reviewed cleanup.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use wm_core::Scope;
use wm_disk::sort::{ADVICE, Advice, Sorted};
use wm_disk::{Tree, category, duplicates, human};
use wm_removal::model::{Confidence, Mode, Plan, PlanItem, Strategy, TargetKind};
use wm_removal::planner::within;

use crate::app::{App, DiskRow, Done, spawn};
use crate::gui;
use crate::model;
use crate::treemap_view::{self, Tile};

const VIEW_CONTENTS: usize = 0;
pub(crate) const VIEW_FREE: usize = 1;
pub(crate) const VIEW_KINDS: usize = 2;
pub(crate) const VIEW_LARGEST_FILES: usize = 3;
const VIEW_LARGEST_FOLDERS: usize = 4;
const VIEW_EXTENSIONS: usize = 5;
const VIEW_APPLICATIONS: usize = 6;
const VIEW_EMPTY: usize = 7;
const VIEW_TEMPORARY: usize = 8;
pub(crate) const VIEW_DUPLICATES: usize = 9;

/// "Safe 1.2 GB · Check 300 MB", leaving out advice with nothing in it.
fn advice_split(by_advice: &[u64; 4]) -> String {
    ADVICE.iter().filter(|a| by_advice[**a as usize] > 0).map(|a| format!("{} {}", a.label(), human(by_advice[*a as usize]))).collect::<Vec<_>>().join(" · ")
}

fn share(part: u64, whole: u64) -> String {
    if whole == 0 { String::new() } else { format!("{:.1}%", part as f64 * 100.0 / whole as f64) }
}

impl App {
    pub(crate) fn disk_show_root(&mut self) {
        let mut text = format!("Folder: {}", self.disk.root.display());
        if let Ok(guid) = wm_windows_api::volume::volume_of_path(&self.disk.root) {
            let v = wm_windows_api::volume::describe_volume(&guid);
            if let (Some(total), Some(free)) = (v.total_bytes, v.free_bytes) {
                text += &format!(
                    "   —   Volume {}: {} free of {} ({} used){}",
                    v.mount_paths.first().cloned().unwrap_or_default(),
                    human(free),
                    human(total),
                    share(total - free, total),
                    v.filesystem.map(|f| format!(", {f}")).unwrap_or_default()
                );
            }
        }
        gui::set_text(self.disk.root_label, &text);
    }

    pub(crate) fn disk_choose(&mut self) {
        let Some(folder) = gui::pick_folder(self.hwnd, "Choose a folder to analyse") else { return };
        if let Scope::Folder(f) = &self.scope
            && !within(&folder, &f.folder)
        {
            gui::info(self.hwnd, &format!("Windows Manager is isolated to {}. Choose a folder inside it.", f.folder.display()));
            return;
        }
        self.disk.root = folder;
        self.disk.tree = None;
        self.disk.sorted = None;
        self.disk.kind = None;
        self.disk_show_root();
        self.disk_analyse();
        self.storage_refresh();
    }

    pub(crate) fn disk_analyse(&mut self) {
        let (index, root) = (self.index_path(), self.disk.root.clone());
        gui::set_text(self.disk.status, "Measuring from the index…");
        spawn(self.hwnd, move || {
            let started = std::time::Instant::now();
            let result = wm_database::Database::open_read_only(&index).map_err(|e| e.to_string()).and_then(|db| Tree::load(db.connection(), &root)).map(|tree| {
                let sorted = Sorted::new(&tree);
                (tree, sorted)
            });
            let elapsed = started.elapsed();
            Box::new(move |app: &mut App| match result {
                Ok((tree, sorted)) => {
                    let t = &tree;
                    let advice = sorted.by_advice(t);
                    let notes = format!(
                        "{} files, {} ({} on disk) measured in {} ms. {} safe to delete, {} probably safe: see Where to free space.{}{}{}{}{}",
                        t.root().files,
                        human(t.root().size),
                        human(t.root().allocated),
                        elapsed.as_millis(),
                        human(advice[Advice::Safe as usize]),
                        human(advice[Advice::Probably as usize]),
                        if t.hard_links_skipped > 0 { format!(" {} hard-link names counted once.", t.hard_links_skipped) } else { String::new() },
                        if t.allocation_estimated > 0 { format!(" On-disk size estimated for {} files.", t.allocation_estimated) } else { String::new() },
                        if t.compressed_files > 0 { format!(" {} compressed.", t.compressed_files) } else { String::new() },
                        if t.sparse_files > 0 { format!(" {} sparse.", t.sparse_files) } else { String::new() },
                        if t.reparse_points > 0 { format!(" {} links or junctions not followed.", t.reparse_points) } else { String::new() },
                    );
                    gui::set_text(app.disk.status, &notes);
                    app.disk.tree = Some(Arc::new(tree));
                    app.disk.sorted = Some(Arc::new(sorted));
                    app.disk.kind = None;
                    app.disk.current = 0;
                    app.disk.duplicates = None;
                    app.disk_render();
                    app.storage_refresh();
                }
                Err(e) => {
                    gui::set_text(app.disk.status, &format!("{e}. Wait for indexing to finish (Status page), then Analyse or Refresh again."));
                    app.storage_refresh();
                }
            }) as Done
        });
    }

    pub(crate) fn disk_up(&mut self) {
        if gui::combo_index(self.disk.view) == VIEW_KINDS && self.disk.kind.take().is_some() {
            self.disk_render();
            return;
        }
        let Some(t) = &self.disk.tree else { return };
        if let Some(p) = t.nodes[self.disk.current].parent {
            self.disk.current = p;
            self.disk_render();
        }
    }

    /// Opens a view (and, in "By kind", one kind's files), as the Storage page's rows do.
    pub(crate) fn disk_show_view(&mut self, view: usize, kind: Option<wm_disk::sort::Kind>) {
        gui::set_combo_index(self.disk.view, view);
        self.disk_view_changed();
        if kind.is_some() {
            self.disk.kind = kind;
            self.disk_render();
        }
    }

    pub(crate) fn disk_view_changed(&mut self) {
        self.disk.kind = None;
        if gui::combo_index(self.disk.view) == VIEW_DUPLICATES && self.disk.duplicates.is_none() {
            self.disk_find_duplicates();
        }
        self.disk_render();
    }

    fn disk_find_duplicates(&mut self) {
        let Some(tree) = self.disk.tree.clone() else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        self.disk.cancel = Arc::clone(&cancel);
        gui::set_text(self.disk.status, "Looking for duplicate files (comparing content)… Cancel stops it.");
        spawn(self.hwnd, move || {
            let (groups, progress) = duplicates::find(&tree, 1, &cancel);
            Box::new(move |app: &mut App| {
                let reclaim: u64 = groups.iter().map(duplicates::Group::reclaimable).sum();
                gui::set_text(
                    app.disk.status,
                    &format!(
                        "{}{} group{} of identical files; {} could be freed by keeping one copy of each. {} read.{}",
                        if progress.cancelled { "Cancelled — partial result: " } else { "" },
                        groups.len(),
                        if groups.len() == 1 { "" } else { "s" },
                        human(reclaim),
                        human(progress.bytes_read),
                        if progress.unreadable.is_empty() { String::new() } else { format!(" {} files could not be read.", progress.unreadable.len()) }
                    ),
                );
                app.disk.duplicates = Some(groups);
                app.disk_render();
            }) as Done
        });
    }

    /// Redraws the treemap (children of the current folder) and the chosen list.
    pub(crate) fn disk_render(&mut self) {
        let Some(t) = self.disk.tree.clone() else {
            self.disk.table.set_rows(Vec::new());
            return;
        };
        let current = self.disk.current;
        let cur = &t.nodes[current];
        let tiles: Vec<Tile> = cur
            .children
            .iter()
            .map(|&c| {
                let n = &t.nodes[c];
                Tile {
                    label: format!("{}  {}", n.name, human(n.size)),
                    size: n.size,
                    color: treemap_view::color_for(if n.is_directory { None } else { Some(category(n.extension.as_deref())) }),
                }
            })
            .collect();
        self.disk.map_nodes = cur.children.clone();
        treemap_view::set_tiles(self.disk.map, tiles, crate::theme::fonts().small);
        gui::set_text(self.disk.root_label, &format!("Folder: {}", t.path_of(current).display()));
        let total = t.root().size;
        let node_row = |i: usize, detail: String| -> Vec<String> {
            let n = &t.nodes[i];
            vec![
                if n.is_directory { format!("{}\\", n.name) } else { n.name.clone() },
                human(n.size),
                human(n.allocated),
                n.files.to_string(),
                share(n.size, total),
                detail,
            ]
        };
        let modified = |i: usize| t.nodes[i].modified_ft.map(|f| model::filetime_text(f, self.utc_offset)).unwrap_or_default();
        let sorted = self.disk.sorted.clone();
        let info = |text: String| vec![text, String::new(), String::new(), String::new(), String::new(), String::new()];
        let mut rows = Vec::new();
        let mut map = Vec::new();
        match gui::combo_index(self.disk.view) {
            VIEW_CONTENTS => {
                for &c in &cur.children {
                    let n = &t.nodes[c];
                    let detail = match (&sorted, n.is_directory) {
                        (Some(s), true) => match s.mix(&t, c).first() {
                            Some((kind, bytes)) if n.size > 0 => format!("Folder — mostly {} ({})", kind.label().to_lowercase(), share(*bytes, n.size)),
                            _ => "Folder".into(),
                        },
                        (Some(s), false) => match s.class(c) {
                            Some(class) => format!("{} — {}: {} — {}", class.kind.label(), class.advice.label(), class.reason, modified(c)),
                            None => format!("{} — {}", category(n.extension.as_deref()), modified(c)),
                        },
                        (None, true) => "Folder".into(),
                        (None, false) => format!("{} — {}", category(n.extension.as_deref()), modified(c)),
                    };
                    rows.push(node_row(c, detail));
                    map.push(DiskRow::Node(c, "chosen in Disk".into()));
                }
            }
            VIEW_FREE => {
                let spots = sorted.as_ref().map(|s| s.spots(&t)).unwrap_or_default();
                for advice in [Advice::Safe, Advice::Probably] {
                    let group: Vec<_> = spots.iter().filter(|p| p.advice == advice).collect();
                    if group.is_empty() {
                        continue;
                    }
                    let bytes: u64 = group.iter().map(|p| p.bytes).sum();
                    rows.push(info(format!(
                        "{} — {} in {} place{}",
                        advice.label(),
                        human(bytes),
                        group.len(),
                        if group.len() == 1 { "" } else { "s" }
                    )));
                    map.push(DiskRow::Info);
                    for p in group {
                        let mut row = node_row(p.node, format!("{}: {} — {}", p.kind.label(), p.reason, t.path_of(p.node).display()));
                        row[1] = human(p.bytes);
                        row[3] = p.files.to_string();
                        row[4] = share(p.bytes, total);
                        rows.push(row);
                        map.push(DiskRow::Node(p.node, format!("{}: {}", p.advice.label(), p.reason)));
                    }
                }
                if rows.is_empty() {
                    rows.push(info("Nothing here is clearly safe to delete. Look through By kind or Largest files.".into()));
                    map.push(DiskRow::Info);
                }
            }
            VIEW_KINDS => match (&sorted, self.disk.kind) {
                (Some(s), None) => {
                    for k in s.kinds(&t) {
                        rows.push(vec![k.kind.label().to_owned(), human(k.bytes), String::new(), k.files.to_string(), share(k.bytes, total), advice_split(&k.by_advice)]);
                        map.push(DiskRow::Kind(k.kind));
                    }
                    rows.push(info("Double-click a kind to see its files, largest first.".into()));
                    map.push(DiskRow::Info);
                }
                (Some(s), Some(kind)) => {
                    let files = s.files_of(&t, kind, 2000);
                    let bytes: u64 = s.kinds(&t).iter().filter(|k| k.kind == kind).map(|k| k.bytes).sum();
                    rows.push(info(format!(
                        "{}: {} — largest {} shown. Up goes back to all kinds.",
                        kind.label(),
                        human(bytes),
                        files.len()
                    )));
                    map.push(DiskRow::Info);
                    // Grouped under their advice, so it shows without scrolling to the Detail column.
                    for advice in ADVICE {
                        let group: Vec<usize> = files.iter().copied().filter(|&i| s.class(i).is_some_and(|c| c.advice == advice)).collect();
                        if group.is_empty() {
                            continue;
                        }
                        let bytes: u64 = group.iter().map(|&i| t.nodes[i].size).sum();
                        rows.push(info(format!("{} — {} in {} file{}", advice.label(), human(bytes), group.len(), if group.len() == 1 { "" } else { "s" })));
                        map.push(DiskRow::Info);
                        for i in group {
                            let Some(class) = s.class(i) else { continue };
                            rows.push(node_row(i, format!("{}: {} — {}", class.advice.label(), class.reason, t.path_of(i).display())));
                            map.push(DiskRow::Node(i, format!("{}: {}", class.advice.label(), class.reason)));
                        }
                    }
                }
                (None, _) => {}
            },
            VIEW_LARGEST_FILES => {
                for i in t.largest_files(500) {
                    rows.push(node_row(i, t.path_of(i).display().to_string()));
                    map.push(DiskRow::Node(i, "a large file chosen in Disk".into()));
                }
            }
            VIEW_LARGEST_FOLDERS => {
                for i in t.largest_folders(500) {
                    rows.push(node_row(i, t.path_of(i).display().to_string()));
                    map.push(DiskRow::Node(i, "a large folder chosen in Disk".into()));
                }
            }
            VIEW_EXTENSIONS => {
                for (ext, bytes, files) in t.by_extension(500) {
                    rows.push(vec![if ext.is_empty() { "(none)".into() } else { format!(".{ext}") }, human(bytes), String::new(), files.to_string(), share(bytes, total), category(Some(&ext)).to_owned()]);
                    map.push(DiskRow::Info);
                }
            }
            VIEW_APPLICATIONS => {
                let apps: Vec<(String, PathBuf)> = self.apps.all.iter().filter(|a| !a.install_location.is_empty()).map(|a| (a.name.clone(), PathBuf::from(&a.install_location))).collect();
                for (name, location, bytes) in t.by_application(&apps) {
                    rows.push(vec![name, human(bytes), String::new(), String::new(), share(bytes, total), location.display().to_string()]);
                    map.push(DiskRow::Info);
                }
                if rows.is_empty() {
                    rows.push(vec!["No application folders inside this folder.".into(), String::new(), String::new(), String::new(), String::new(), String::new()]);
                    map.push(DiskRow::Info);
                }
            }
            VIEW_EMPTY => {
                for i in t.empty_folders() {
                    rows.push(node_row(i, t.path_of(i).display().to_string()));
                    map.push(DiskRow::Node(i, "an empty folder".into()));
                }
            }
            VIEW_TEMPORARY => {
                let week_ago = crate::app::clock().now_ft - 7 * 24 * 3600 * 10_000_000;
                for c in t.temporary_candidates(week_ago) {
                    rows.push(node_row(c.node, format!("{} — {}", c.reason, t.path_of(c.node).display())));
                    map.push(DiskRow::Node(c.node, c.reason));
                }
            }
            _ => {
                for (g, group) in self.disk.duplicates.iter().flatten().enumerate() {
                    for f in &group.files {
                        rows.push(vec![
                            f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                            human(group.size),
                            String::new(),
                            String::new(),
                            String::new(),
                            format!("Group {} ({} copies): {}", g + 1, group.files.len(), f.display()),
                        ]);
                        map.push(DiskRow::Path(f.clone(), format!("one of {} identical copies (group {})", group.files.len(), g + 1)));
                    }
                }
            }
        }
        let icons = map
            .iter()
            .map(|r| match r {
                DiskRow::Node(i, _) => crate::icons::for_name(&t.nodes[*i].name, t.nodes[*i].is_directory),
                DiskRow::Path(p, _) => crate::icons::for_name(&p.to_string_lossy(), false),
                DiskRow::Kind(_) => crate::icons::for_name("", true),
                DiskRow::Info => -1,
            })
            .collect();
        self.disk.rows = map;
        self.disk.table.set_rows_with_icons(rows, icons);
    }

    pub(crate) fn treemap_pick(&mut self, tile: usize, open: bool) {
        let Some(&node) = self.disk.map_nodes.get(tile) else { return };
        let Some(t) = self.disk.tree.clone() else { return };
        if open && t.nodes[node].is_directory && !t.nodes[node].children.is_empty() {
            self.disk.current = node;
            self.disk_render();
        } else if gui::combo_index(self.disk.view) == VIEW_CONTENTS {
            self.disk.table.select(Some(tile));
        }
    }

    fn disk_row_path(&self, row: usize) -> Option<PathBuf> {
        match self.disk.rows.get(row)? {
            DiskRow::Node(i, _) => self.disk.tree.as_ref().map(|t| t.path_of(*i)),
            DiskRow::Path(p, _) => Some(p.clone()),
            DiskRow::Kind(_) | DiskRow::Info => None,
        }
    }

    pub(crate) fn disk_activate(&mut self) {
        let Some(row) = self.disk.table.selected() else { return };
        if let Some(DiskRow::Kind(kind)) = self.disk.rows.get(row).cloned() {
            self.disk.kind = Some(kind);
            self.disk_render();
            return;
        }
        if let Some(DiskRow::Node(i, _)) = self.disk.rows.get(row).cloned()
            && let Some(t) = self.disk.tree.clone()
            && t.nodes[i].is_directory
            && !t.nodes[i].children.is_empty()
        {
            self.disk.current = i;
            gui::set_combo_index(self.disk.view, VIEW_CONTENTS);
            self.disk_render();
            return;
        }
        self.disk_open(false);
    }

    pub(crate) fn disk_open(&mut self, folder: bool) {
        let Some(path) = self.disk.table.selected().and_then(|r| self.disk_row_path(r)) else { return };
        let r = if folder { wm_windows_api::shell::open_containing_folder(&path) } else { wm_windows_api::shell::launch_as_user(&path.to_string_lossy(), "", None) };
        if let Err(e) = r {
            gui::error(self.hwnd, &format!("{} could not be opened: {e}", path.display()));
        }
    }

    /// Selected rows become a reviewable cleanup plan (quarantine; nothing pre-selected).
    pub(crate) fn disk_cleanup(&mut self) {
        let Some(t) = self.disk.tree.clone() else { return };
        let mut items = Vec::new();
        for row in self.disk.table.selected_all() {
            match self.disk.rows.get(row) {
                Some(DiskRow::Node(i, reason)) => items.extend(t.cleanup_plan(&[(*i, reason.clone())]).items),
                Some(DiskRow::Path(p, reason)) => {
                    let mut item = PlanItem::new(TargetKind::File, p.to_string_lossy(), Confidence::Medium, vec![reason.clone()]);
                    item.size = std::fs::metadata(p).ok().map(|m| m.len());
                    items.push(item);
                }
                _ => {}
            }
        }
        if items.is_empty() {
            gui::info(self.hwnd, "Select files or folders in the list first (Contents, Where to free space, a kind's files, Largest, Empty folders, Temporary files or Duplicates).");
            return;
        }
        if gui::combo_index(self.disk.view) == VIEW_DUPLICATES {
            // Never allow every copy of a group to be removed by accident: keep the first copy.
            if let Some(groups) = &self.disk.duplicates {
                for g in groups {
                    if g.files.iter().all(|f| items.iter().any(|i| Path::new(&i.target) == f.as_path()))
                        && let Some(keep) = items.iter_mut().find(|i| Path::new(&i.target) == g.files[0].as_path())
                    {
                        *keep = keep.clone().excluded("kept: the last copy of this content", Confidence::Protected);
                    }
                }
            }
        }
        let plan = Plan { application_id: None, application_name: "Disk cleanup".into(), mode: Mode::Standard, strategy: Strategy::Leftovers, items };
        self.show_plan(plan, None);
        // The index follows the changes through monitoring; measure again after removal.
        self.disk.duplicates = None;
        gui::set_text(self.disk.status, "After removing, press Analyse to measure again.");
    }
}
