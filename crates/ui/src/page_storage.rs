//! Storage page: the drive (or isolated folder) at a glance, by kind, with shortcuts to the Disk
//! views where space can be freed. It shows the Disk page's measurement; nothing is measured twice.
//! Each measurement's summary is kept in the index, so the page opens with the last one at once
//! and measures again only on Refresh (or when a row needs the full measurement).

use std::path::Path;

use wm_disk::sort::Kind;

use crate::app::{App, PAGE_DISK, queue_then};
use crate::gui;
use crate::page_disk::{VIEW_DUPLICATES, VIEW_FREE, VIEW_KINDS, VIEW_LARGEST_FILES};
use crate::storage_view::{self, Drive, Summary, Target};

/// The setting that holds a folder's last measurement.
pub(crate) fn summary_key(root: &Path) -> String {
    format!("storage.summary.{}", root.to_string_lossy().trim_end_matches('\\').to_lowercase())
}

/// "Local Disk (C:)" for a volume with no label mounted at `C:\`.
pub(crate) fn drive_name(label: Option<&str>, mount: Option<&str>) -> String {
    let label = label.map(str::trim).filter(|l| !l.is_empty()).unwrap_or("Local Disk");
    match mount.map(|m| m.trim_end_matches('\\')).filter(|m| !m.is_empty()) {
        Some(m) => format!("{label} ({m})"),
        None => label.to_owned(),
    }
}

impl App {
    /// Shows the page: this session's measurement, else the saved one, else it measures.
    pub(crate) fn storage_show(&mut self) {
        if self.disk.summary.is_some() || self.storage.requested {
            self.storage_refresh();
            return;
        }
        self.storage.requested = true;
        self.storage.loading = true;
        self.storage_refresh();
        let root = self.disk.root.clone();
        let key = summary_key(&root);
        queue_then(
            &self.jobs.reads,
            self.hwnd,
            move |db| db.ok().and_then(|db| wm_core::settings::get(db, &key).ok().flatten()).and_then(|text| Summary::decode(&text)),
            move |app, saved| {
                app.storage.loading = false;
                if app.disk.root != root || app.disk.summary.is_some() {
                    // The folder changed, or a measurement finished first.
                } else if let Some(s) = saved {
                    app.disk.summary = Some(s);
                } else {
                    app.storage_measure();
                    return;
                }
                app.storage_refresh();
            },
        );
    }

    /// Keeps a measurement's summary in the index (queued; the window does not wait).
    pub(crate) fn storage_save(&self, root: &Path, summary: &Summary) {
        let (key, text) = (summary_key(root), summary.encode());
        self.jobs.writes.push(move |db| {
            if let Ok(db) = db {
                let _ = wm_core::settings::set(db, &key, &text);
            }
        });
    }

    /// Measures the Disk page's folder again (the Refresh button).
    pub(crate) fn storage_measure(&mut self) {
        self.storage.requested = true;
        self.disk_analyse();
        self.storage_refresh();
    }

    /// Redraws the page from the current measurement.
    pub(crate) fn storage_refresh(&mut self) {
        let root = self.disk.root.clone();
        let drive = wm_windows_api::volume::volume_of_path(&root).ok().map(|guid| wm_windows_api::volume::describe_volume(&guid)).and_then(|v| {
            Some(Drive { name: drive_name(v.label.as_deref(), v.mount_paths.first().map(String::as_str)), total: v.total_bytes?, free: v.free_bytes? })
        });
        let root_is_drive = root.parent().is_none();
        let status = match (&self.disk.tree, &self.disk.summary) {
            (Some(_), _) => None,
            (None, Some(s)) => Some(format!(
                "Measured {}. Refresh measures again.",
                crate::model::unix_ms_text(s.measured_ms, self.utc_offset)
            )),
            (None, None) if self.storage.loading => Some("Loading the last measurement…".to_owned()),
            (None, None) => Some(gui::text(self.disk.status)),
        };
        let model = storage_view::build(drive.as_ref(), &root, root_is_drive, self.disk.summary.as_ref(), status.as_deref());
        storage_view::set_model(self.storage.view, model);
    }

    /// A row of the page was clicked: open the matching Disk view.
    pub(crate) fn storage_pick(&mut self, code: usize) {
        let Some(target) = Target::from_code(code) else { return };
        let (view, kind): (usize, Option<Kind>) = match target {
            Target::Kind(k) => (VIEW_KINDS, Some(k)),
            Target::Free => (VIEW_FREE, None),
            Target::Largest => (VIEW_LARGEST_FILES, None),
            Target::Duplicates => (VIEW_DUPLICATES, None),
        };
        self.disk_show_view(view, kind);
        self.go_to(PAGE_DISK);
        // A saved summary is shown without the full measurement the Disk lists need.
        if self.disk.tree.is_none() && gui::text(self.disk.status) != "Measuring from the index…" {
            self.disk_analyse();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{drive_name, summary_key};
    use std::path::Path;

    #[test]
    fn a_folder_has_one_saved_measurement_whatever_its_spelling() {
        assert_eq!(summary_key(Path::new(r"C:\")), "storage.summary.c:");
        assert_eq!(summary_key(Path::new(r"D:\Work\")), summary_key(Path::new(r"d:\work")));
        assert_ne!(summary_key(Path::new(r"D:\Work")), summary_key(Path::new(r"D:\Work2")));
    }

    #[test]
    fn drives_are_named_like_explorer_names_them() {
        assert_eq!(drive_name(None, Some("C:\\")), "Local Disk (C:)");
        assert_eq!(drive_name(Some("  "), Some("C:\\")), "Local Disk (C:)");
        assert_eq!(drive_name(Some("Data"), Some("D:\\")), "Data (D:)");
        assert_eq!(drive_name(Some("Data"), Some("C:\\Mounts\\Data\\")), "Data (C:\\Mounts\\Data)");
        assert_eq!(drive_name(Some("Data"), None), "Data");
    }
}
