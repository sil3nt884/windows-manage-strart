//! Storage page: the drive (or isolated folder) at a glance, by kind, with shortcuts to the Disk
//! views where space can be freed. It shows the Disk page's measurement; nothing is measured twice.

use wm_disk::sort::Kind;

use crate::app::{App, PAGE_DISK};
use crate::gui;
use crate::page_disk::{VIEW_DUPLICATES, VIEW_FREE, VIEW_KINDS, VIEW_LARGEST_FILES};
use crate::storage_view::{self, Drive, Target};

/// "Local Disk (C:)" for a volume with no label mounted at `C:\`.
pub(crate) fn drive_name(label: Option<&str>, mount: Option<&str>) -> String {
    let label = label.map(str::trim).filter(|l| !l.is_empty()).unwrap_or("Local Disk");
    match mount.map(|m| m.trim_end_matches('\\')).filter(|m| !m.is_empty()) {
        Some(m) => format!("{label} ({m})"),
        None => label.to_owned(),
    }
}

impl App {
    /// Shows the page, measuring first if nothing has been measured yet.
    pub(crate) fn storage_show(&mut self) {
        if self.disk.tree.is_none() && !self.storage.requested {
            self.storage_measure();
        } else {
            self.storage_refresh();
        }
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
        let status = if self.disk.tree.is_none() { Some(gui::text(self.disk.status)) } else { None };
        let data = self.disk.tree.as_deref().zip(self.disk.sorted.as_deref());
        let model = storage_view::build(drive.as_ref(), &root, root_is_drive, data, status.as_deref());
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
    }
}

#[cfg(test)]
mod tests {
    use super::drive_name;

    #[test]
    fn drives_are_named_like_explorer_names_them() {
        assert_eq!(drive_name(None, Some("C:\\")), "Local Disk (C:)");
        assert_eq!(drive_name(Some("  "), Some("C:\\")), "Local Disk (C:)");
        assert_eq!(drive_name(Some("Data"), Some("D:\\")), "Data (D:)");
        assert_eq!(drive_name(Some("Data"), Some("C:\\Mounts\\Data\\")), "Data (C:\\Mounts\\Data)");
        assert_eq!(drive_name(Some("Data"), None), "Data");
    }
}
