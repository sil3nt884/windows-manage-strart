//! Status and activity page, and changing the scope.

use std::path::{Path, PathBuf};

use wm_core::Scope;
use wm_core::settings::{self, Level};

use crate::app::{App, EngineLink, queue_then};
use crate::gui;
use crate::widgets;
use crate::model;
use crate::startup::{IndexCounts, status_rows};

/// Asks for a scope: a folder (recommended for testing) or the whole computer. `None` if the
/// user cancelled.
pub(crate) fn choose_scope(owner: windows::Win32::Foundation::HWND, data_dir: &Path, allow_computer: bool) -> Option<Result<Scope, String>> {
    if allow_computer {
        let folder = gui::confirm(
            owner,
            "Isolate Windows Manager to one folder?\n\nYes (recommended for testing): indexing, search, disk analysis and removal stay inside a folder you choose, and registry changes stay inside HKEY_CURRENT_USER\\Software\\WindowsManagerTest. Vendor uninstallers are disabled.\n\nNo: work on the whole computer.",
        );
        if !folder {
            if gui::confirm(owner, "Work on the whole computer?\n\nIndexing covers every fixed drive and removal can change installed applications (always after review and confirmation).") {
                return Some(Ok(Scope::Computer));
            }
            return None;
        }
    }
    let picked = gui::pick_folder(owner, "Choose the folder Windows Manager is isolated to")?;
    Some(wm_core::guard::validate_scope_folder(&picked, Some(data_dir)).map(Scope::folder).map_err(|e| format!("{} cannot be used: {e}", picked.display())))
}

/// The folder last isolated to, offered again when isolation is turned back on.
const LAST_FOLDER: &str = "scope.last_folder";

impl App {
    pub(crate) fn refresh_status(&mut self) {
        self.refresh_engine_rows();
        // Read behind the queued writes, so the activity just logged is there.
        queue_then(
            &self.jobs.writes,
            self.hwnd,
            |db| db.map_err(str::to_owned).and_then(|db| settings::recent_activity(db, 500).map_err(|e| e.to_string())),
            |app, result| match result {
                Ok(entries) => {
                    let rows = entries
                        .iter()
                        .map(|e| vec![model::unix_ms_text(e.recorded_ms, app.utc_offset), e.category.clone(), e.level.clone(), e.message.clone()])
                        .collect();
                    let icons = entries.iter().map(|e| crate::icons::for_level(&e.level)).collect();
                    app.status.activity.set_rows_with_icons(rows, icons);
                }
                Err(e) => gui::set_text(app.status.activity_label, &format!("Activity could not be read: {e}")),
            },
        );
    }

    pub(crate) fn refresh_engine_rows(&mut self) {
        let mut rows = vec![vec!["Scope".to_owned(), self.scope.describe()]];
        rows.push(vec![
            "Indexing runs in".to_owned(),
            match &self.engine {
                EngineLink::Embedded(_) => "this application (it stops when the window closes)".to_owned(),
                EngineLink::Service => "the Windows Manager service".to_owned(),
                EngineLink::Stopped(_) => "nowhere — not running".to_owned(),
            },
        ]);
        for (k, v) in self.engine_lines() {
            rows.push(vec![format!("Index {k}"), v]);
        }
        rows.extend(self.background.counts.iter().map(|(a, b)| vec![a.clone(), b.clone()]));
        self.status.table.update_rows(rows);
        self.measure_counts();
    }

    /// Counts the index in the background, at most every five seconds: on a whole computer
    /// that reads millions of rows, which the window must never wait for.
    fn measure_counts(&mut self) {
        let b = &self.background;
        if b.counting || b.counted.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5)) {
            return;
        }
        self.background.counting = true;
        queue_then(
            &self.jobs.reads,
            self.hwnd,
            |db| -> Result<_, String> {
                let db = db.map_err(str::to_owned)?;
                Ok((IndexCounts::read(db).map_err(|e| e.to_string())?, wm_indexer::status::volume_statuses(db).map_err(|e| e.to_string())?))
            },
            |app, result| {
                app.background.counting = false;
                app.background.counted = Some(std::time::Instant::now());
                if let Ok((counts, volumes)) = result {
                    app.background.counts = status_rows(&app.startup, &app.integrity, &counts, &volumes).into_iter().map(|r| (r.item, r.value)).collect();
                    if app.page == crate::app::PAGE_STATUS {
                        app.refresh_engine_rows();
                    }
                }
            },
        );
    }

    pub(crate) fn change_scope(&mut self) {
        let Some(choice) = choose_scope(self.hwnd, &self.data_dir(), true) else { return };
        let scope = match choice {
            Ok(s) => s,
            Err(e) => {
                gui::error(self.hwnd, &e);
                return;
            }
        };
        self.apply_scope(scope, "Scope changed");
    }

    /// The isolation switch on the navigation pane (already flipped by the click).
    pub(crate) fn toggle_isolation(&mut self) {
        if widgets::is_selected(self.isolation) != Some(true) {
            let off = gui::confirm(
                self.hwnd,
                "Turn isolation off and work on the whole computer?\n\nIndexing and search then cover every fixed drive and the registry, the disk view starts at C:\\, and removal and vendor uninstallers can change installed applications. Every removal is still shown for review and asks before it changes anything.",
            );
            if off {
                self.apply_scope(Scope::Computer, "Isolation turned off");
            } else {
                widgets::set_selected(self.isolation, true);
            }
            return;
        }
        // Back to the folder used last, if it is still usable; otherwise ask for one.
        let data = self.data_dir();
        let remembered = settings::get(&self.startup.database, LAST_FOLDER).ok().flatten().map(PathBuf::from).and_then(|f| wm_core::guard::validate_scope_folder(&f, Some(&data)).ok());
        let folder = match remembered {
            Some(f) => Some(f),
            None => gui::pick_folder(self.hwnd, "Choose the folder Windows Manager is isolated to").and_then(|picked| {
                wm_core::guard::validate_scope_folder(&picked, Some(&data))
                    .map_err(|e| gui::error(self.hwnd, &format!("{} cannot be used: {e}", picked.display())))
                    .ok()
            }),
        };
        match folder {
            Some(f) => self.apply_scope(Scope::folder(f), "Isolation turned on"),
            None => widgets::set_selected(self.isolation, false),
        }
    }

    /// Puts a new scope in force: saved in the index and the settings file, and indexing,
    /// applications and the disk view restarted for it.
    pub(crate) fn apply_scope(&mut self, scope: Scope, why: &str) {
        // The folder isolated to last (the new one, or the one being left) is offered again
        // when isolation is turned back on, and stays in the settings file.
        let last = scope.folder_path().or(self.scope.folder_path()).map(|f| f.display().to_string());
        let (saved, remembered) = (scope.clone(), last.clone());
        queue_then(
            &self.jobs.writes,
            self.hwnd,
            move |db| -> Result<(), String> {
                let db = db.map_err(str::to_owned)?;
                settings::save_scope(db, &saved).map_err(|e| e.to_string())?;
                if let Some(f) = &remembered {
                    let _ = settings::set(db, LAST_FOLDER, f);
                }
                Ok(())
            },
            |app, result| {
                if let Err(e) = result {
                    gui::error(app.hwnd, &format!("The scope could not be saved: {e}\n\nIt applies until Windows Manager closes."));
                }
            },
        );
        self.log(Level::Info, "scope", &format!("{why}. {}", scope.describe()));
        let mut changes = wm_core::config::scope_changes(&scope);
        if let Some(f) = last
            && !scope.is_isolated()
        {
            changes.push(("folder", f));
        }
        let changes: Vec<(&str, &str)> = changes.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.write_config(&changes);
        self.scope = scope;
        match std::mem::replace(&mut self.engine, EngineLink::Stopped("restarting".into())) {
            EngineLink::Embedded(e) => self.start_engine(Some(e)),
            EngineLink::Service => {
                self.engine = EngineLink::Service;
                gui::info(self.hwnd, "The Windows Manager service reads the scope when it starts. Restart the service to apply the new scope to indexing.");
            }
            EngineLink::Stopped(_) => self.start_engine(None),
        }
        self.disk.root = match &self.scope {
            Scope::Folder(f) => f.folder.clone(),
            Scope::Computer => std::path::PathBuf::from(r"C:\"),
        };
        self.disk.tree = None;
        self.disk.sorted = None;
        self.disk.kind = None;
        self.disk.summary = None;
        self.disk.hidden.clear();
        self.storage.requested = false;
        self.disk_show_root();
        self.disk_render();
        if self.page == crate::app::PAGE_STORAGE {
            self.storage_show();
        } else {
            self.storage_refresh();
        }
        self.refresh_apps(true);
        self.update_buttons();
        self.refresh_status();
    }
}

/// Asks for the folder to isolate to when the settings file turns isolation on without naming one.
pub fn choose_scope_for_first_start(data_dir: &Path) -> Option<Result<Scope, String>> {
    let owner = windows::Win32::Foundation::HWND::default();
    gui::info(
        owner,
        "windows-manager.ini turns isolation on but names no folder.\n\nChoose the folder to isolate to. Indexing, search, disk analysis and removal then stay inside it, and registry work stays inside HKEY_CURRENT_USER\\Software\\WindowsManagerTest.\n\nTo work on the whole computer instead, cancel and set isolation = off in the file, or use the Isolate switch at the bottom of the side pane.",
    );
    choose_scope(owner, data_dir, false)
}
