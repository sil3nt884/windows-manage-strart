//! Applications page: the library, launching, shortcuts, uninstalling and removal planning.

use std::path::{Path, PathBuf};

use wm_apps::inventory::Launch;
use wm_core::Scope;
use wm_core::settings::Level;
use wm_removal::model::{Mode, Strategy};

use crate::app::{App, Done, queue_then, spawn};
use crate::gui;
use crate::widgets;
use crate::model;

/// The program's own icon: its packaged-app entry, its registered icon, or its executable.
fn app_icon(e: &wm_apps::inventory::LibraryEntry) -> i32 {
    use crate::icons;
    use wm_apps::inventory::Launch;
    let found = |i: i32| (i >= 0).then_some(i);
    let by_id = match &e.launch {
        Some(Launch::AppUserModelId(id)) => found(icons::for_app_id(id)),
        _ => None,
    };
    by_id
        .or_else(|| e.icon_source.as_deref().and_then(icons::icon_file).and_then(|f| found(icons::for_file(std::path::Path::new(f)))))
        .or_else(|| match &e.launch {
            Some(Launch::Executable { path, .. }) => found(icons::for_file(std::path::Path::new(path))),
            _ => None,
        })
        .unwrap_or_else(|| icons::stock(icons::SIID_APPLICATION))
}

impl App {
    /// Reloads the library; with `rescan`, reads the computer's applications again first.
    pub(crate) fn refresh_apps(&mut self, rescan: bool) {
        let include_hidden = gui::is_checked(self.apps.hidden);
        let scope = self.scope.clone();
        gui::set_text(self.apps.status, if rescan { "Reading installed applications…" } else { "Loading…" });
        // Reading the computer's applications writes the inventory: it waits its turn with the
        // other changes. Only showing the library again is a read.
        let queue = if rescan { &self.jobs.work } else { &self.jobs.reads };
        type Loaded = (Vec<wm_apps::inventory::LibraryEntry>, Vec<i32>, Vec<String>);
        queue_then(
            queue,
            self.hwnd,
            move |db| -> Result<Loaded, String> {
                let db = db.map_err(str::to_owned)?;
                let problems = if rescan { wm_apps::refresh(db, &scope)?.problems } else { Vec::new() };
                let lib = wm_apps::inventory::library(db.connection(), include_hidden).map_err(|e| e.to_string())?;
                // Icon lookups read program files and the shell: done here, off the window's thread.
                let _com = wm_windows_api::shell::ComApartment::initialise();
                let icons = lib.iter().map(app_icon).collect();
                Ok((lib, icons, problems))
            },
            |app, result| match result {
                Ok((lib, icons, problems)) => {
                    app.apps.all = lib;
                    app.apps.icons = icons;
                    app.apps_filter();
                    if !problems.is_empty() {
                        app.log(Level::Warning, "applications", &format!("Some sources could not be read: {}", problems.join("; ")));
                    }
                }
                Err(e) => gui::set_text(app.apps.status, &format!("The application list could not be read: {e}")),
            },
        );
    }

    pub(crate) fn apps_filter(&mut self) {
        let filter = gui::text(self.apps.filter);
        let shown: Vec<usize> = model::filter_apps(&self.apps.all, &filter).into_iter().filter_map(|e| self.apps.all.iter().position(|a| a.id == e.id)).collect();
        let rows = shown.iter().map(|&i| model::app_row(&self.apps.all[i])).collect();
        gui::set_text(
            self.apps.status,
            &format!(
                "{} of {} applications. Launch runs programs as you (not as administrator).{}",
                shown.len(),
                self.apps.all.len(),
                if self.scope.is_isolated() { " Isolated to a folder: uninstallers are off; removal changes only the folder and the test key." } else { "" }
            ),
        );
        let icons = shown.iter().map(|&i| self.apps.icons.get(i).copied().unwrap_or(-1)).collect();
        self.apps.shown = shown;
        self.apps.table.set_rows_with_icons(rows, icons);
    }

    fn selected_app(&self) -> Option<usize> {
        self.apps.table.selected().and_then(|r| self.apps.shown.get(r).copied())
    }

    pub(crate) fn app_launch(&mut self, elevated: bool) {
        if let Some(i) = self.selected_app() {
            self.launch_entry(i, elevated);
        }
    }

    pub(crate) fn launch_entry(&mut self, i: usize, elevated: bool) {
        let entry = &self.apps.all[i];
        let result = match (&entry.launch, elevated) {
            (Some(Launch::Executable { path, arguments, working_directory }), false) => {
                wm_windows_api::shell::launch_as_user(path, arguments, working_directory.as_deref().map(Path::new))
            }
            (Some(Launch::Executable { path, arguments, working_directory }), true) => {
                if !gui::confirm(self.hwnd, &format!("Run {} with full administrator rights?\n\n{path}", entry.name)) {
                    return;
                }
                wm_windows_api::shell::launch_elevated(Path::new(path), arguments, working_directory.as_deref().map(Path::new)).map(|_| ())
            }
            (Some(Launch::AppUserModelId(aumid)), false) => wm_windows_api::shell::launch_as_user(&format!("shell:AppsFolder\\{aumid}"), "", None),
            (Some(Launch::AppUserModelId(_)), true) => {
                gui::info(self.hwnd, "Store apps start through Windows and cannot be run as administrator from here.");
                return;
            }
            (None, _) => {
                gui::info(self.hwnd, "No program to start was found for this application.");
                return;
            }
        };
        let name = entry.name.clone();
        match result {
            Ok(()) => self.log(Level::Info, "launch", &format!("Started {name}{}", if elevated { " as administrator" } else { "" })),
            Err(e) => gui::error(self.hwnd, &format!("{name} could not be started: {e}")),
        }
    }

    fn app_target(&self, i: usize) -> Option<PathBuf> {
        let e = &self.apps.all[i];
        match &e.launch {
            Some(Launch::Executable { path, .. }) => Some(PathBuf::from(path)),
            _ => (!e.install_location.is_empty()).then(|| PathBuf::from(&e.install_location)),
        }
    }

    pub(crate) fn app_open_folder(&mut self) {
        let Some(i) = self.selected_app() else { return };
        let e = &self.apps.all[i];
        let folder = if !e.install_location.is_empty() {
            Some(e.install_location.clone())
        } else {
            self.app_target(i).and_then(|p| p.parent().map(|p| p.to_string_lossy().into_owned()))
        };
        match folder {
            Some(f) => {
                if let Err(err) = wm_windows_api::shell::launch_as_user(&f, "", None) {
                    gui::error(self.hwnd, &format!("The folder could not be opened: {err}"));
                }
            }
            None => gui::info(self.hwnd, "This application has no known folder."),
        }
    }

    pub(crate) fn app_properties(&mut self) {
        let Some(i) = self.selected_app() else { return };
        match self.app_target(i) {
            Some(p) => {
                if let Err(e) = wm_windows_api::shell::show_properties(self.hwnd, &p) {
                    gui::error(self.hwnd, &format!("Properties could not be shown: {e}"));
                }
            }
            None => gui::info(self.hwnd, "This application has no file to show properties for."),
        }
    }

    /// Creates a shortcut: inside the isolated folder, or on the desktop for the whole computer.
    pub(crate) fn app_shortcut(&mut self) {
        let Some(i) = self.selected_app() else { return };
        let e = self.apps.all[i].clone();
        let Some(Launch::Executable { path, arguments, working_directory }) = &e.launch else {
            gui::info(self.hwnd, "Shortcuts can be created for desktop programs only.");
            return;
        };
        let folder = match &self.scope {
            Scope::Folder(f) => f.folder.clone(),
            Scope::Computer => match wm_windows_api::known_folders::known_folder(wm_windows_api::known_folders::KnownFolder::Desktop) {
                Ok(d) => d,
                Err(err) => {
                    gui::error(self.hwnd, &format!("The desktop folder could not be found: {err}"));
                    return;
                }
            },
        };
        let safe: String = e.name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
        let lnk = folder.join(format!("{safe}.lnk"));
        if lnk.exists() {
            gui::info(self.hwnd, &format!("{} already exists.", lnk.display()));
            return;
        }
        if !gui::confirm(self.hwnd, &format!("Create a shortcut to {}?\n\n{}", e.name, lnk.display())) {
            return;
        }
        match wm_windows_api::shell::create_shortcut(&lnk, Path::new(path), arguments, working_directory.as_deref().map(Path::new), &e.name) {
            Ok(()) => self.log(Level::Info, "launch", &format!("Created the shortcut {}", lnk.display())),
            Err(err) => gui::error(self.hwnd, &format!("The shortcut could not be created: {err}")),
        }
    }

    pub(crate) fn app_favourite(&mut self) {
        let Some(i) = self.selected_app() else { return };
        let (id, fav) = (self.apps.all[i].id, !self.apps.all[i].is_favourite);
        queue_then(
            &self.jobs.writes,
            self.hwnd,
            move |db| db.map_err(str::to_owned).and_then(|db| wm_apps::inventory::set_favourite(db, id, fav).map_err(|e| e.to_string())),
            |app, result| match result {
                Ok(()) => app.refresh_apps(false),
                Err(e) => gui::error(app.hwnd, &e),
            },
        );
    }

    fn identity_of(&self, id: i64) -> Option<(String, bool)> {
        self.startup
            .database
            .connection()
            .query_row("SELECT identity_key, scope FROM applications WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)? == "user")))
            .ok()
    }

    /// Strategy A: the applications' own uninstallers, after confirmation. Several selected
    /// applications are uninstalled one after another; while they run the button stops the queue.
    pub(crate) fn app_uninstall(&mut self) {
        if let Some(stop) = &self.apps.queue_stop {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(b) = self.apps.buttons.get(6) {
                gui::set_text(*b, "Stopping after this one…");
                gui::enable(*b, false);
            }
            return;
        }
        if !self.scope.allows_vendor_uninstallers() {
            gui::info(self.hwnd, "Vendor uninstallers are disabled while Windows Manager is isolated to one folder, because they change the whole computer.\n\nUse Review leftovers or Manual removal to test removal inside the folder.");
            return;
        }
        let selected: Vec<usize> = self.apps.table.selected_all().into_iter().filter_map(|r| self.apps.shown.get(r).copied()).collect();
        match selected.as_slice() {
            [] => {}
            [one] => self.uninstall_one(*one),
            many => self.uninstall_many(many.to_vec()),
        }
    }

    fn uninstall_many(&mut self, selected: Vec<usize>) {
        let entries: Vec<&wm_apps::inventory::LibraryEntry> = selected.iter().map(|&i| &self.apps.all[i]).collect();
        let (queued, mut skipped) = model::uninstall_queue(&entries);
        let mut requests = Vec::new();
        for &q in &queued {
            let e = entries[q];
            match (self.identity_of(e.id), e.uninstall.clone()) {
                (Some((identity_key, scope_is_user)), Some(u)) => {
                    requests.push(wm_removal::official::Request { application_id: e.id, application_name: e.name.clone(), identity_key, scope_is_user, uninstall: u });
                }
                _ => skipped.push(format!("{} — it is no longer in the inventory", e.name)),
            }
        }
        if requests.is_empty() {
            gui::info(self.hwnd, &format!("None of the selected applications can be uninstalled here:\n\n{}", skipped.join("\n")));
            return;
        }
        let kept: Vec<usize> = queued.iter().copied().filter(|&q| requests.iter().any(|r| r.application_id == entries[q].id)).collect();
        if !gui::confirm(self.hwnd, &model::uninstall_confirmation(&entries, &kept, &skipped)) {
            return;
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.apps.queue_stop = Some(std::sync::Arc::clone(&stop));
        if let Some(b) = self.apps.buttons.get(6) {
            gui::set_text(*b, "Stop after this one");
            widgets::set_glyph(*b, Some(crate::app::glyph::STOP));
        }
        let (scope, target) = (self.scope.clone(), self.hwnd.0 as isize);
        self.log(Level::Info, "removal", &format!("Uninstalling {} applications one after another.", requests.len()));
        let ahead = self.jobs.work.waiting();
        if ahead > 0 {
            gui::set_text(self.apps.status, &format!("Waiting for {ahead} earlier operation{} to finish…", if ahead == 1 { "" } else { "s" }));
        }
        queue_then(&self.jobs.work, self.hwnd, move |db| {
            match db {
                Err(e) => (vec![("All".to_owned(), Err(e.to_owned()))], Vec::new()),
                Ok(db) => model::run_queue(
                    &requests,
                    |r| r.application_name.clone(),
                    &stop,
                    |n, total, name| {
                        let line = format!("Uninstalling {n} of {total}: {name}…");
                        crate::app::post(target, Box::new(move |app: &mut App| gui::set_text(app.apps.status, &line)) as Done);
                    },
                    |request| wm_removal::official::run(db, &scope, request, false).map(|(_, outcome)| outcome.describe()),
                ),
            }
        }, |app, (results, not_started)| {
                for (name, r) in &results {
                    match r {
                        Ok(m) => app.log(Level::Info, "removal", &format!("{name}: {m}")),
                        Err(e) => app.log(Level::Warning, "removal", &format!("{name}: the uninstaller did not run: {e}")),
                    }
                }
                app.apps.queue_stop = None;
                if let Some(b) = app.apps.buttons.get(6) {
                    gui::set_text(*b, "Uninstall…");
                    widgets::set_glyph(*b, Some(crate::app::glyph::DELETE));
                    gui::enable(*b, app.scope.allows_vendor_uninstallers());
                }
                gui::info(app.hwnd, &model::uninstall_report(&results, &not_started));
                app.refresh_apps(true);
                app.refresh_history();
        });
    }

    /// One application's uninstaller, with the command shown before it runs.
    fn uninstall_one(&mut self, i: usize) {
        let e = self.apps.all[i].clone();
        let Some(u) = e.uninstall.clone() else {
            gui::info(self.hwnd, "No uninstaller is registered for this application.");
            return;
        };
        if !u.supported {
            gui::info(self.hwnd, &format!("This uninstaller is not run: {}", u.reason.unwrap_or_default()));
            return;
        }
        let Some((identity_key, scope_is_user)) = self.identity_of(e.id) else { return };
        let how = match u.kind.as_str() {
            "msi" => "Windows Installer will remove it.".to_owned(),
            "msix" => "Windows will remove the app package.".to_owned(),
            _ => format!("The vendor's uninstaller will start:\n{} {}", u.executable.clone().unwrap_or_default(), u.arguments.clone().unwrap_or_default()),
        };
        if !gui::confirm(self.hwnd, &format!("Uninstall {}?\n\n{how}\n\nThis cannot be undone by Windows Manager. Afterwards Windows Manager checks whether the application is gone; it never switches to manual removal by itself.", e.name)) {
            return;
        }
        let request = wm_removal::official::Request { application_id: e.id, application_name: e.name.clone(), identity_key, scope_is_user, uninstall: u };
        let scope = self.scope.clone();
        gui::set_text(self.apps.status, &format!("Uninstalling {}…", e.name));
        queue_then(
            &self.jobs.work,
            self.hwnd,
            move |db| (db.map_err(str::to_owned).and_then(|db| wm_removal::official::run(db, &scope, &request, false)), request),
            |app, (result, request)| {
                match result {
                    Ok((_, outcome)) => {
                        app.log(Level::Info, "removal", &format!("{}: {}", request.application_name, outcome.describe()));
                        gui::info(app.hwnd, &format!("{}\n\n{}", request.application_name, outcome.describe()));
                    }
                    Err(e) => gui::error(app.hwnd, &e),
                }
                app.refresh_apps(true);
                app.refresh_history();
            },
        );
    }

    /// Plans leftover review (Standard) or manual removal (Advanced) for the selected application.
    pub(crate) fn app_plan(&mut self, strategy: Strategy) {
        let Some(i) = self.selected_app() else { return };
        let entry = self.apps.all[i].clone();
        let mode = if strategy == Strategy::Manual {
            if !gui::confirm(
                self.hwnd,
                &format!(
                    "Plan manual removal of {} without its uninstaller?\n\nManual removal needs Advanced mode. Nothing is removed until you review the plan and confirm; removed files go to quarantine and registry data is backed up.",
                    entry.name
                ),
            ) {
                return;
            }
            Mode::Advanced
        } else {
            Mode::Standard
        };
        let identity = self.identity_of(entry.id).map(|(k, _)| k);
        let facts = model::facts_for(&entry, identity.as_deref());
        self.plan_in_background(facts, mode, strategy);
    }

    pub(crate) fn plan_in_background(&mut self, facts: wm_removal::planner::AppFacts, mode: Mode, strategy: Strategy) {
        let (index, scope, data) = (self.index_path(), self.scope.clone(), self.data_dir());
        let others: Vec<(String, PathBuf)> = self
            .apps
            .all
            .iter()
            .filter(|a| Some(a.id) != facts.id && !a.install_location.is_empty())
            .map(|a| (a.name.clone(), PathBuf::from(&a.install_location)))
            .collect();
        gui::set_text(self.removal.summary, &format!("Planning removal of {}…", facts.name));
        self.go_to(2);
        spawn(self.hwnd, move || {
            let result = crate::page_removal::plan_now(&index, &scope, &data, &facts, others, mode, strategy);
            Box::new(move |app: &mut App| match result {
                Ok(plan) => app.show_plan(plan, Some(facts)),
                Err(e) => {
                    gui::set_text(app.removal.summary, &format!("No plan: {e}"));
                    gui::error(app.hwnd, &e);
                }
            }) as Done
        });
    }
}
