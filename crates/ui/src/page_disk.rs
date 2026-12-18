//! Disk page: treemap and lists measured from the index, duplicates, and reviewed cleanup.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use wm_core::Scope;
use wm_disk::sort::{ADVICE, Advice, Sorted};
use wm_disk::{Tree, category, duplicates, human};
use wm_core::settings::Level;
use wm_core::{PathGuard, RegistryGuard};
use wm_removal::execute::{Executor, ItemOutcome, Problem, Report, save_plan};
use wm_removal::model::{Action, Confidence, Mode, Plan, PlanItem, Strategy, TargetKind};
use wm_removal::planner::within;

use crate::app::{App, DiskRow, Done, queue_then, spawn};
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

/// Whether `path`, or a folder it is in, was deleted from the lists.
pub(crate) fn is_hidden(path: &Path, hidden: &HashSet<PathBuf>) -> bool {
    !hidden.is_empty() && path.ancestors().any(|a| hidden.contains(a))
}

/// What a deletion from the Disk page did.
#[derive(Debug, PartialEq)]
pub(crate) struct Deleted {
    /// Deleted, or set to be deleted at restart: they stay out of the lists.
    pub gone: Vec<PathBuf>,
    /// Still there: they come back into the lists.
    pub kept: Vec<PathBuf>,
    /// Not deleted now, for a reason a deletion at restart can get past (in use, access
    /// denied): their removal item ids and targets.
    pub retry: Vec<(i64, String)>,
    /// One line for the page's status.
    pub line: String,
}

pub(crate) fn summarise(items: &[ItemOutcome], at_restart: bool, size_of: impl Fn(&str) -> u64) -> Deleted {
    let ok = |i: &ItemOutcome| if at_restart { i.problem.is_none() } else { i.done };
    let gone: Vec<PathBuf> = items.iter().filter(|i| ok(i)).map(|i| PathBuf::from(&i.target)).collect();
    let kept: Vec<PathBuf> = items.iter().filter(|i| !ok(i)).map(|i| PathBuf::from(&i.target)).collect();
    let retry = if at_restart {
        Vec::new()
    } else {
        items
            .iter()
            .filter(|i| !i.done && matches!(i.problem, Some(Problem::InUse { .. } | Problem::AccessDenied | Problem::Other(_))))
            .map(|i| (i.item_id, i.target.clone()))
            .collect()
    };
    let bytes: u64 = items.iter().filter(|i| ok(i)).map(|i| size_of(&i.target)).sum();
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let mut line = if at_restart {
        format!("{} item{} ({}) will be deleted when Windows restarts.", gone.len(), plural(gone.len()), human(bytes))
    } else {
        format!("Deleted {} of {} item{} ({}). They are in quarantine: Removal › History restores them.", gone.len(), items.len(), plural(items.len()), human(bytes))
    };
    if !kept.is_empty() {
        line += &format!(" {} could not be deleted.", kept.len());
    }
    Deleted { gone, kept, retry, line }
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
        self.disk.summary = None;
        self.disk.hidden.clear();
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
                let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
                let summary = crate::storage_view::Summary::of(&tree, &sorted, now_ms);
                (tree, sorted, summary)
            });
            let elapsed = started.elapsed();
            Box::new(move |app: &mut App| match result {
                // Measured for a folder that is no longer the one shown (the scope changed).
                _ if app.disk.root != root => {}
                Ok((tree, sorted, summary)) => {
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
                    app.disk.current = 0;
                    app.disk.duplicates = None;
                    app.disk.hidden.clear();
                    app.storage_save(&root, &summary);
                    app.disk.summary = Some(summary);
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
        if !self.disk.hidden.is_empty() {
            let shown: Vec<bool> = map
                .iter()
                .map(|r| match r {
                    DiskRow::Node(i, _) => !is_hidden(&t.path_of(*i), &self.disk.hidden),
                    DiskRow::Path(p, _) => !is_hidden(p, &self.disk.hidden),
                    DiskRow::Kind(_) | DiskRow::Info => true,
                })
                .collect();
            let (mut a, mut b) = (shown.iter(), shown.iter());
            map.retain(|_| *a.next().unwrap_or(&true));
            rows.retain(|_| *b.next().unwrap_or(&true));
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
        let Some(plan) = self.disk_selection_plan() else { return };
        self.show_plan(plan, None);
        // The index follows the changes through monitoring; measure again after removal.
        self.disk.duplicates = None;
        gui::set_text(self.disk.status, "After removing, press Analyse to measure again.");
    }

    /// The selected rows as a plan (nothing pre-selected), or `None` after saying why not.
    fn disk_selection_plan(&self) -> Option<Plan> {
        let t = self.disk.tree.clone()?;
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
            return None;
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
        Some(Plan { application_id: None, application_name: "Disk cleanup".into(), mode: Mode::Standard, strategy: Strategy::Leftovers, items })
    }

    /// Deletes the selected rows without a review page: now (to quarantine, restorable), or
    /// when Windows next restarts (for files in use; not restorable). The rows leave the list
    /// at once; the deletion waits its turn in the deletion queue.
    pub(crate) fn disk_delete(&mut self, at_restart: bool) {
        let Some(mut plan) = self.disk_selection_plan() else { return };
        // Advanced mode allows deletion at restart. The plan holds only files and folders the
        // user picked, so nothing else changes with the mode.
        plan.mode = Mode::Advanced;
        plan.application_name = if at_restart { "Disk: delete at restart" } else { "Disk: delete now" }.into();
        for item in &mut plan.items {
            item.selected = item.action != Action::Skip;
        }
        let targets: Vec<(String, u64)> = plan.selected().map(|i| (i.target.clone(), i.size.unwrap_or(0))).collect();
        if targets.is_empty() {
            gui::info(self.hwnd, "None of the selected items may be deleted here (the last copy of duplicates is always kept).");
            return;
        }
        let bytes: u64 = targets.iter().map(|(_, b)| b).sum();
        let what = if targets.len() == 1 { targets[0].0.clone() } else { format!("{} items", targets.len()) };
        let question = if at_restart {
            format!(
                "Delete {what} ({}) when Windows next restarts?\n\nThis cannot be undone: they do not go to quarantine. Use it for files that are in use now.",
                human(bytes)
            )
        } else {
            format!(
                "Delete {what} ({}) now?\n\nThey move to quarantine, and Removal › History can restore them. Files that are in use can be deleted at the next restart instead.",
                human(bytes)
            )
        };
        if !gui::confirm(self.hwnd, &question) {
            return;
        }
        self.disk.hidden.extend(targets.iter().map(|(t, _)| PathBuf::from(t)));
        self.disk_render();
        let ahead = self.jobs.work.waiting();
        let waiting = if ahead > 0 { format!(", after {ahead} earlier operation{}", if ahead == 1 { "" } else { "s" }) } else { String::new() };
        gui::set_text(self.disk.status, &format!("Deleting {what} ({}){waiting}…", human(bytes)));
        let (scope, data) = (self.scope.clone(), self.data_dir());
        queue_then(
            &self.jobs.work,
            self.hwnd,
            move |db| -> Result<Report, String> {
                let db = db.map_err(str::to_owned)?;
                let _com = wm_windows_api::shell::ComApartment::initialise().map_err(|e| e.to_string())?;
                let paths = PathGuard::new(&scope, Some(&data)).map_err(|e| e.to_string())?;
                let registry = RegistryGuard::new(&scope);
                let ex = Executor { paths: &paths, registry: &registry, quarantine_root: data.join("Quarantine") };
                let job = save_plan(db, &plan).map_err(|e| e.to_string())?;
                if !at_restart {
                    return ex.run(db, job).map_err(|e| e.to_string());
                }
                let ids: Vec<i64> = {
                    let mut q = db.connection().prepare("SELECT id FROM removal_items WHERE job_id = ?1 AND approved = 1 ORDER BY id").map_err(|e| e.to_string())?;
                    q.query_map([job], |r| r.get(0)).and_then(Iterator::collect).map_err(|e| e.to_string())?
                };
                let items = ids.into_iter().map(|id| ex.delete_at_restart(db, id).map_err(|e| e.to_string())).collect::<Result<Vec<_>, _>>()?;
                Ok(Report { job_id: job, items, restart_required: true })
            },
            move |app, result| app.disk_deleted(result, &targets, at_restart),
        );
    }

    fn disk_deleted(&mut self, result: Result<Report, String>, targets: &[(String, u64)], at_restart: bool) {
        match result {
            Err(e) => {
                for (t, _) in targets {
                    self.disk.hidden.remove(Path::new(t));
                }
                gui::set_text(self.disk.status, &format!("Nothing was deleted: {e}"));
                gui::error(self.hwnd, &format!("Nothing was deleted: {e}"));
            }
            Ok(report) => {
                let size_of = |t: &str| targets.iter().find(|(x, _)| x == t).map_or(0, |(_, b)| *b);
                let d = summarise(&report.items, at_restart, size_of);
                for p in &d.kept {
                    self.disk.hidden.remove(p);
                }
                gui::set_text(self.disk.status, &format!("{} Sizes are updated by Analyse.", d.line));
                self.log(Level::Info, "disk", &d.line);
                if !d.retry.is_empty() {
                    let mut names: Vec<&str> = d.retry.iter().take(8).map(|(_, t)| t.as_str()).collect();
                    if d.retry.len() > 8 {
                        names.push("…");
                    }
                    let ask = format!(
                        "{} could not be deleted now (in use or access denied):\n{}\n\nDelete {} when Windows next restarts? This cannot be undone: they do not go to quarantine.",
                        if d.retry.len() == 1 { "1 item".to_owned() } else { format!("{} items", d.retry.len()) },
                        names.join("\n"),
                        if d.retry.len() == 1 { "it" } else { "them" }
                    );
                    if gui::confirm(self.hwnd, &ask) {
                        self.disk.hidden.extend(d.retry.iter().map(|(_, t)| PathBuf::from(t)));
                        let ids: Vec<i64> = d.retry.iter().map(|(id, _)| *id).collect();
                        self.executor_task("Delete at restart", move |ex, db| {
                            let lines: Vec<String> = ids
                                .iter()
                                .map(|&id| match ex.delete_at_restart(db, id) {
                                    Ok(r) => format!("{}: {}", r.target, r.message),
                                    Err(e) => format!("Item {id}: {e}"),
                                })
                                .collect();
                            Ok(lines.join("\n"))
                        });
                    }
                }
            }
        }
        self.disk_render();
        self.refresh_history();
    }
}

#[cfg(test)]
mod delete_tests {
    use super::*;

    fn outcome(id: i64, target: &str, done: bool, problem: Option<Problem>) -> ItemOutcome {
        ItemOutcome { item_id: id, kind: TargetKind::File, target: target.into(), done, problem, message: String::new() }
    }

    #[test]
    fn a_deleted_folder_hides_what_is_inside_it_but_not_its_neighbours() {
        let hidden: HashSet<PathBuf> = [PathBuf::from(r"C:\T\Cache")].into();
        assert!(is_hidden(Path::new(r"C:\T\Cache"), &hidden));
        assert!(is_hidden(Path::new(r"C:\T\Cache\a\b.bin"), &hidden));
        assert!(!is_hidden(Path::new(r"C:\T\Cache2"), &hidden));
        assert!(!is_hidden(Path::new(r"C:\T"), &hidden));
        assert!(!is_hidden(Path::new(r"C:\T\x"), &HashSet::new()));
    }

    #[test]
    fn deleting_now_offers_a_restart_only_for_what_a_restart_can_delete() {
        let items = vec![
            outcome(1, r"C:\T\a", true, None),
            outcome(2, r"C:\T\b", false, Some(Problem::InUse { lockers: Vec::new() })),
            outcome(3, r"C:\T\c", false, Some(Problem::Refused("outside the scope".into()))),
            outcome(4, r"C:\T\d", false, Some(Problem::AccessDenied)),
        ];
        let d = summarise(&items, false, |t| if t.ends_with('a') { 2048 } else { 1 });
        assert_eq!(d.gone, vec![PathBuf::from(r"C:\T\a")]);
        assert_eq!(d.kept.len(), 3);
        assert_eq!(d.retry, vec![(2, r"C:\T\b".to_owned()), (4, r"C:\T\d".to_owned())]);
        assert!(d.line.starts_with("Deleted 1 of 4 items (2.0 KB)"), "{}", d.line);
        assert!(d.line.ends_with("3 could not be deleted."), "{}", d.line);
    }

    #[test]
    fn deleting_at_restart_keeps_scheduled_items_out_of_the_list() {
        let mut scheduled = outcome(1, r"C:\T\a", false, None);
        scheduled.message = "will be deleted when Windows restarts".into();
        let items = vec![scheduled, outcome(2, r"C:\T\b", false, Some(Problem::Refused("needs Advanced".into())))];
        let d = summarise(&items, true, |_| 10);
        assert_eq!(d.gone, vec![PathBuf::from(r"C:\T\a")]);
        assert_eq!(d.kept, vec![PathBuf::from(r"C:\T\b")]);
        assert!(d.retry.is_empty());
        assert!(d.line.starts_with("1 item (10 bytes) will be deleted when Windows restarts."), "{}", d.line);
    }
}
