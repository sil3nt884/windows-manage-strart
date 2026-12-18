//! Search page: instant results from the index as you type.

use std::path::PathBuf;

use wm_search::{Category, Request, Sort, SortKey};

use crate::app::{App, post};
use crate::gui;
use crate::model;

const LIMIT: usize = 2000;

fn hit_icon(h: &wm_search::Hit) -> i32 {
    use crate::icons;
    match h.category {
        wm_search::Category::File => icons::for_name(&h.name, false),
        wm_search::Category::Folder => icons::stock(icons::SIID_FOLDER),
        wm_search::Category::Registry => icons::registry(),
        wm_search::Category::Application => icons::stock(icons::SIID_APPLICATION),
    }
}

impl App {
    pub(crate) fn start_searcher(&mut self) {
        let target = self.hwnd.0 as isize;
        let ctx = wm_search::Context { current_user_sid: self.user_sid.clone() };
        match wm_search::Searcher::start(&self.index_path(), ctx, move |response| {
            post(target, Box::new(move |app: &mut App| app.search_result(response)));
        }) {
            Ok(s) => self.search.searcher = Some(s),
            Err(e) => gui::set_text(self.search.status, &format!("Search is unavailable: {e}")),
        }
    }

    pub(crate) fn search_changed(&mut self) {
        let text = gui::text(self.search.edit);
        self.search.generation += 1;
        if text.trim().is_empty() {
            self.search.hits.clear();
            self.search.table.set_rows(Vec::new());
            gui::set_text(self.search.status, &format!("Type to search. {}", self.engine_line()));
            return;
        }
        match wm_search::parse(&text, &crate::app::clock()) {
            Ok(query) => {
                if let Some(s) = &self.search.searcher {
                    s.submit(Request { generation: self.search.generation, query, sort: self.search.sort, limit: LIMIT });
                }
            }
            Err(e) => gui::set_text(self.search.status, &format!("Query: {e}")),
        }
    }

    fn search_result(&mut self, response: wm_search::Response) {
        if response.generation != self.search.generation {
            return;
        }
        match response.result {
            Ok(outcome) => {
                let rows = outcome.hits.iter().map(|h| model::hit_row(h, self.utc_offset)).collect();
                gui::set_text(
                    self.search.status,
                    &format!(
                        "{} result{}{} in {} ms. Filters: ext: type: size: modified: path: name: regex: app: reg: drive: case:yes, -exclude, \"phrase\", wildcards * ?",
                        outcome.hits.len(),
                        if outcome.hits.len() == 1 { "" } else { "s" },
                        if outcome.truncated { format!(" (first {LIMIT} shown)") } else { String::new() },
                        outcome.elapsed.as_millis()
                    ),
                );
                self.search.hits = outcome.hits;
                let icons = self.search.hits.iter().map(hit_icon).collect();
                self.search.table.set_rows_with_icons(rows, icons);
            }
            Err(e) => gui::set_text(self.search.status, &format!("Search failed: {e}")),
        }
    }

    pub(crate) fn search_sort(&mut self, column: i32) {
        let key = match column {
            0 => SortKey::Name,
            1 => SortKey::Path,
            3 => SortKey::Size,
            4 => SortKey::Modified,
            _ => SortKey::Relevance,
        };
        let descending = if self.search.sort.key == key { !self.search.sort.descending } else { matches!(key, SortKey::Size | SortKey::Modified) };
        self.search.sort = Sort { key, descending };
        wm_search::sort_hits(&mut self.search.hits, self.search.sort);
        let rows = self.search.hits.iter().map(|h| model::hit_row(h, self.utc_offset)).collect();
        let icons = self.search.hits.iter().map(hit_icon).collect();
        self.search.table.set_rows_with_icons(rows, icons);
    }

    fn selected_hit(&self) -> Option<&wm_search::Hit> {
        self.search.table.selected().and_then(|i| self.search.hits.get(i))
    }

    pub(crate) fn search_open(&mut self) {
        let Some(hit) = self.selected_hit().cloned() else { return };
        match hit.category {
            Category::File | Category::Folder => {
                if let Err(e) = wm_windows_api::shell::launch_as_user(&hit.full_path(), "", None) {
                    gui::error(self.hwnd, &format!("It could not be opened: {e}"));
                }
            }
            Category::Application => {
                if let Some(i) = self.apps.all.iter().position(|a| a.id == hit.id) {
                    self.launch_entry(i, false);
                }
            }
            Category::Registry => gui::info(self.hwnd, &format!("{}\n\nRegistry values are shown here read-only.", hit.full_path())),
        }
    }

    pub(crate) fn search_open_folder(&mut self) {
        let Some(hit) = self.selected_hit() else { return };
        if matches!(hit.category, Category::File | Category::Folder)
            && let Err(e) = wm_windows_api::shell::open_containing_folder(&PathBuf::from(hit.full_path()))
        {
            gui::error(self.hwnd, &format!("The folder could not be opened: {e}"));
        }
    }

    pub(crate) fn search_copy(&mut self) {
        let paths: Vec<String> = self.search.table.selected_all().into_iter().filter_map(|i| self.search.hits.get(i)).map(wm_search::Hit::full_path).collect();
        if !paths.is_empty() {
            gui::copy_to_clipboard(self.hwnd, &paths.join("\r\n"));
        }
    }

    pub(crate) fn search_properties(&mut self) {
        let Some(hit) = self.selected_hit() else { return };
        if matches!(hit.category, Category::File | Category::Folder)
            && let Err(e) = wm_windows_api::shell::show_properties(self.hwnd, &PathBuf::from(hit.full_path()))
        {
            gui::error(self.hwnd, &format!("Properties could not be shown: {e}"));
        }
    }

    /// Selected files and folders become a reviewable removal plan (nothing pre-selected).
    pub(crate) fn search_review_removal(&mut self) {
        use wm_removal::model::{Confidence, Mode, Plan, PlanItem, Strategy, TargetKind};
        let items: Vec<PlanItem> = self
            .search
            .table
            .selected_all()
            .into_iter()
            .filter_map(|i| self.search.hits.get(i))
            .filter(|h| matches!(h.category, Category::File | Category::Folder))
            .map(|h| {
                let kind = if h.category == Category::Folder { TargetKind::Directory } else { TargetKind::File };
                let mut item = PlanItem::new(kind, h.full_path(), Confidence::Medium, vec!["chosen in Search".into()]);
                item.size = h.size.map(|s| s.max(0) as u64);
                item
            })
            .collect();
        if items.is_empty() {
            gui::info(self.hwnd, "Select one or more files or folders first.");
            return;
        }
        let plan = Plan { application_id: None, application_name: "Selected search results".into(), mode: Mode::Standard, strategy: Strategy::Leftovers, items };
        self.show_plan(plan, None);
    }
}
