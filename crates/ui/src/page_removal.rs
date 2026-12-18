//! Removal and recovery page: plan review, execution with quarantine, history, lock
//! resolution and restore.

use std::path::{Path, PathBuf};

use wm_core::settings::Level;
use wm_core::{PathGuard, RegistryGuard, Scope};
use wm_removal::execute::{Executor, HistoryItem, history, human, save_plan};
use wm_removal::model::{Confidence, Mode, Plan, Strategy, TargetKind};
use wm_removal::planner::{AppFacts, Environment, plan};
use wm_windows_api::known_folders::{KnownFolder, known_folder};

use crate::app::{App, queue_then};
use crate::gui;
use crate::model;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resolve {
    Retry,
    Close,
    End,
    Ownership,
    Restart,
}

/// Builds a plan on a background thread with its own connection.
pub(crate) fn plan_now(
    index: &Path,
    scope: &Scope,
    data_dir: &Path,
    facts: &AppFacts,
    other_locations: Vec<(String, PathBuf)>,
    mode: Mode,
    strategy: Strategy,
) -> Result<Plan, String> {
    let _com = wm_windows_api::shell::ComApartment::initialise().map_err(|e| e.to_string())?;
    let db = wm_database::Database::open(index).map_err(|e| e.to_string())?;
    let paths = PathGuard::new(scope, Some(data_dir)).map_err(|e| e.to_string())?;
    let registry = RegistryGuard::new(scope);
    let folders = |list: &[KnownFolder]| list.iter().filter_map(|k| known_folder(*k).ok()).collect::<Vec<_>>();
    let env = Environment {
        scope,
        paths: &paths,
        registry: &registry,
        index: db.connection(),
        other_locations,
        processes: wm_windows_api::manage::processes().unwrap_or_default(),
        services: wm_windows_api::manage::services().unwrap_or_default(),
        data_roots: folders(&[KnownFolder::RoamingAppData, KnownFolder::LocalAppData, KnownFolder::ProgramData]),
        user_data_roots: folders(&[KnownFolder::Documents]),
    };
    plan(facts, &env, mode, strategy)
}

fn mode_index(m: Mode) -> usize {
    match m {
        Mode::Standard => 0,
        Mode::Advanced => 1,
        Mode::Force => 2,
    }
}

impl App {
    /// Shows a plan for review. File targets the guard refuses are kept in view as protected.
    pub(crate) fn show_plan(&mut self, mut plan: Plan, facts: Option<AppFacts>) {
        if let Ok(guard) = PathGuard::new(&self.scope, Some(&self.data_dir())) {
            for item in &mut plan.items {
                if matches!(item.kind, TargetKind::File | TargetKind::Directory | TargetKind::Shortcut)
                    && item.confidence.selectable()
                    && let Err(r) = guard.check(Path::new(&item.target))
                {
                    *item = item.clone().excluded(r.to_string(), Confidence::Protected);
                }
            }
        }
        gui::set_combo_index(self.removal.mode, mode_index(plan.mode));
        self.removal.plan = Some(plan);
        self.removal.facts = facts;
        self.render_plan(None);
        self.go_to(2);
    }

    fn render_plan(&mut self, keep: Option<usize>) {
        match &self.removal.plan {
            Some(p) => {
                gui::set_text(self.removal.summary, &model::plan_summary(p));
                let rows = p.items.iter().map(model::plan_row).collect();
                let icons: Vec<i32> = p.items.iter().map(|i| crate::icons::for_target(Some(i.kind), &i.target)).collect();
                let checks = p.items.iter().map(|i| i.selected).collect();
                if keep.is_some() {
                    self.removal.plan_table.update_rows_with_icons(rows, Some(icons));
                } else {
                    self.removal.plan_table.set_rows_with_icons(rows, icons);
                }
                self.removal.plan_table.set_checks(checks);
            }
            None => {
                gui::set_text(self.removal.summary, "No removal plan. Plan one from Applications (Review leftovers / Manual removal), Search or Disk.");
                self.removal.plan_table.set_rows(Vec::new());
            }
        }
        self.update_buttons();
    }

    /// A checkbox click, the space bar or a double-click: ticks the rows, or clears them if
    /// they are all ticked already.
    pub(crate) fn removal_toggle_rows(&mut self, rows: &[usize]) {
        let Some(p) = self.removal.plan.as_mut() else { return };
        if rows.is_empty() {
            return;
        }
        let (changed, refused) = model::toggle_included(p, rows);
        self.after_plan_change(changed, &refused);
    }

    /// The Include and Exclude buttons: apply to every selected row.
    pub(crate) fn removal_include(&mut self, include: bool) {
        let rows = self.removal.plan_table.selected_all();
        if rows.is_empty() {
            gui::info(self.hwnd, "Select the rows first: click a row, Shift or Ctrl+click for several, Ctrl+A for all. Or tick the boxes directly.");
            return;
        }
        let Some(p) = self.removal.plan.as_mut() else { return };
        let (changed, refused) = model::set_included(p, &rows, include);
        self.after_plan_change(changed, &refused);
    }

    fn after_plan_change(&mut self, changed: usize, refused: &[String]) {
        self.render_plan(Some(0));
        if let Some(text) = model::refused_text(changed, refused) {
            gui::info(self.hwnd, &text);
        }
    }

    /// The selected history items.
    fn history_selection(&self) -> Vec<HistoryItem> {
        self.removal.history_table.selected_all().into_iter().filter_map(|i| self.removal.history.get(i).cloned()).collect()
    }

    pub(crate) fn removal_mode_changed(&mut self) {
        let mode = [Mode::Standard, Mode::Advanced, Mode::Force][gui::combo_index(self.removal.mode).min(2)];
        let Some(p) = self.removal.plan.as_ref() else { return };
        if p.mode == mode {
            return;
        }
        if mode == Mode::Force
            && !gui::confirm(self.hwnd, "Force mode can end programs that keep the application's files open, after you approve each case. Critical Windows processes are never ended. Use Force mode?")
        {
            gui::set_combo_index(self.removal.mode, mode_index(p.mode));
            return;
        }
        let strategy = p.strategy;
        match self.removal.facts.clone() {
            Some(facts) => self.plan_in_background(facts, mode, strategy),
            None => {
                if let Some(p) = self.removal.plan.as_mut() {
                    p.mode = mode;
                }
                self.render_plan(None);
            }
        }
    }

    pub(crate) fn removal_discard(&mut self) {
        self.removal.plan = None;
        self.removal.facts = None;
        self.render_plan(None);
    }

    pub(crate) fn removal_execute(&mut self) {
        let Some(p) = self.removal.plan.clone() else { return };
        let count = p.selected().count();
        if count == 0 {
            gui::info(self.hwnd, "Nothing is ticked. Tick the items to remove, or select rows and press Include.");
            return;
        }
        let services = p.selected().filter(|i| i.kind == TargetKind::Service).count();
        let processes = p.selected().filter(|i| i.kind == TargetKind::Process).count();
        let mut text = format!(
            "Remove {count} item{} for {}?\n\nFiles and folders ({}) move to quarantine and can be restored. Registry keys and values are backed up before deletion and can be restored.",
            if count == 1 { "" } else { "s" },
            p.application_name,
            human(p.selected_bytes())
        );
        if processes > 0 {
            text += &format!("\n\n{processes} running program(s) will be asked to close{}.", if p.mode == Mode::Force { " and ended if they do not" } else { "" });
        }
        if services > 0 {
            text += &format!("\n\n{services} service(s) will be stopped (not deleted).");
        }
        text += "\n\nEvery item is checked again just before it is touched.";
        if !gui::confirm(self.hwnd, &text) {
            return;
        }
        let (scope, data) = (self.scope.clone(), self.data_dir());
        let ahead = self.jobs.work.waiting();
        let waiting = if ahead > 0 { format!(" (after {ahead} earlier operation{})", if ahead == 1 { "" } else { "s" }) } else { String::new() };
        gui::set_text(self.removal.summary, &format!("Removing {count} items for {}{waiting}…", p.application_name));
        gui::enable(self.removal.execute, false);
        queue_then(
            &self.jobs.work,
            self.hwnd,
            move |db| -> Result<wm_removal::execute::Report, String> {
                let db = db.map_err(str::to_owned)?;
                let _com = wm_windows_api::shell::ComApartment::initialise().map_err(|e| e.to_string())?;
                let paths = PathGuard::new(&scope, Some(&data)).map_err(|e| e.to_string())?;
                let registry = RegistryGuard::new(&scope);
                let ex = Executor { paths: &paths, registry: &registry, quarantine_root: data.join("Quarantine") };
                let job = save_plan(db, &p).map_err(|e| e.to_string())?;
                ex.run(db, job).map_err(|e| e.to_string())
            },
            |app, result| {
                match result {
                    Ok(report) => {
                        let done = report.items.iter().filter(|i| i.done).count();
                        let failed: Vec<String> = report.items.iter().filter(|i| !i.done).map(|i| format!("• {} — {}", i.target, i.message)).collect();
                        app.log(Level::Info, "removal", &format!("Job {}: {done} of {} items removed ({})", report.job_id, report.items.len(), report.status()));
                        let mut msg = format!("{done} of {} items were removed.", report.items.len());
                        if !failed.is_empty() {
                            msg += &format!(
                                "\n\nNot removed:\n{}\n\nSelect a failed item in History to retry, ask the programs holding it to close, take ownership (Advanced) or delete it at restart (Advanced).",
                                failed.into_iter().take(12).collect::<Vec<_>>().join("\n")
                            );
                        }
                        gui::info(app.hwnd, &msg);
                        app.removal_discard();
                    }
                    Err(e) => {
                        gui::error(app.hwnd, &format!("Removal stopped: {e}"));
                        app.render_plan(None);
                    }
                }
                app.refresh_history();
                app.refresh_apps(false);
            },
        );
    }

    pub(crate) fn refresh_history(&mut self) {
        queue_then(
            &self.jobs.reads,
            self.hwnd,
            |db| db.map_err(str::to_owned).and_then(|db| history(db.connection(), 1000).map_err(|e| e.to_string())),
            |app, result| match result {
                Ok(h) => {
                    let rows = h.iter().map(|x| model::history_row(x, app.utc_offset)).collect();
                    let icons = h.iter().map(|x| crate::icons::for_target(wm_removal::model::TargetKind::parse(&x.kind), &x.target)).collect();
                    app.removal.history = h;
                    app.removal.history_table.set_rows_with_icons(rows, icons);
                }
                Err(e) => gui::set_text(app.removal.history_label, &format!("History could not be read: {e}")),
            },
        );
    }

    pub(crate) fn executor_task(&mut self, label: &'static str, work: impl FnOnce(&Executor<'_>, &mut wm_database::Database) -> Result<String, String> + Send + 'static) {
        let (scope, data) = (self.scope.clone(), self.data_dir());
        queue_then(
            &self.jobs.work,
            self.hwnd,
            move |db| -> Result<String, String> {
                let db = db.map_err(str::to_owned)?;
                let paths = PathGuard::new(&scope, Some(&data)).map_err(|e| e.to_string())?;
                let registry = RegistryGuard::new(&scope);
                let ex = Executor { paths: &paths, registry: &registry, quarantine_root: data.join("Quarantine") };
                work(&ex, db)
            },
            move |app, result| {
                match result {
                    Ok(m) => {
                        app.log(Level::Info, "recovery", &format!("{label}: {m}"));
                        gui::info(app.hwnd, &m);
                    }
                    Err(e) => gui::error(app.hwnd, &e),
                }
                app.refresh_history();
            },
        );
    }

    pub(crate) fn history_restore(&mut self) {
        let selection = self.history_selection();
        if selection.is_empty() {
            gui::info(self.hwnd, "Select the items to restore: Shift or Ctrl+click for several, Ctrl+A for all.");
            return;
        }
        let items: Vec<HistoryItem> = selection.into_iter().filter(|i| i.restorable).collect();
        if items.is_empty() {
            gui::info(self.hwnd, "The selected items have nothing to restore (they were restored already, or they were not removed).");
            return;
        }
        if !gui::confirm(self.hwnd, &format!("Restore {}?\n\nNothing that exists again at that place is overwritten.", several(&items))) {
            return;
        }
        let ids: Vec<i64> = items.iter().map(|i| i.item_id).collect();
        self.executor_task("Restore", move |ex, db| {
            let lines: Vec<String> = ids.iter().map(|&id| ex.restore(db, id).unwrap_or_else(|e| format!("Not restored: {e}"))).collect();
            Ok(lines.join("\n"))
        });
    }

    pub(crate) fn history_resolve(&mut self, how: Resolve) {
        let items: Vec<HistoryItem> = self.history_selection().into_iter().filter(|i| i.status == "failed").collect();
        if items.is_empty() {
            gui::info(self.hwnd, "Select one or more items whose status is Failed.");
            return;
        }
        let item = HistoryItem { target: several(&items), ..items[0].clone() };
        let question = match how {
            Resolve::Retry => None,
            Resolve::Close => Some(format!("Ask the programs that have {} open to close, then try again?\n\nThey may ask to save work.", item.target)),
            Resolve::End => Some(format!(
                "End the programs that keep {} open, then try again?\n\nUnsaved work in those programs is lost. Only application programs inside what Windows Manager may change are ended; services and critical processes never are. This needs Force mode.",
                item.target
            )),
            Resolve::Ownership => Some(format!(
                "Take ownership of {} and give administrators full control, then try again?\n\nThe previous owner and permissions are saved and restored with the item. This needs Advanced or Force mode.",
                item.target
            )),
            Resolve::Restart => Some(format!(
                "Delete {} when Windows next restarts?\n\nThis cannot be undone and the item does not go to quarantine. This needs Advanced or Force mode.",
                item.target
            )),
        };
        if let Some(q) = question
            && !gui::confirm(self.hwnd, &q)
        {
            return;
        }
        let ids: Vec<i64> = items.iter().map(|i| i.item_id).collect();
        self.executor_task("Resolve", move |ex, db| {
            let mut lines = Vec::new();
            for id in ids {
                let r = match how {
                    Resolve::Retry => ex.retry(db, id),
                    Resolve::Close => ex.close_lockers_and_retry(db, id),
                    Resolve::End => ex.end_lockers_and_retry(db, id),
                    Resolve::Ownership => ex.take_ownership_and_retry(db, id),
                    Resolve::Restart => ex.delete_at_restart(db, id),
                };
                lines.push(match r {
                    Ok(r) if r.done => format!("{}: {}", r.target, r.message),
                    Ok(r) => format!("{} was not removed: {}", r.target, r.message),
                    Err(e) => format!("Item {id}: {e}"),
                });
            }
            Ok(lines.join("\n"))
        });
    }
}

/// "C:\\x" for one item, "3 items (C:\\x, C:\\y, …)" for several.
fn several(items: &[HistoryItem]) -> String {
    match items {
        [one] => one.target.clone(),
        _ => {
            let mut names: Vec<&str> = items.iter().take(3).map(|i| i.target.as_str()).collect();
            if items.len() > 3 {
                names.push("…");
            }
            format!("{} items ({})", items.len(), names.join(", "))
        }
    }
}
