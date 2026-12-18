//! Library half of the Windows Manager application. The executable (`main.rs`) carries the
//! `requireAdministrator` manifest; keeping the logic here lets its unit tests run without
//! elevation, while the manifest itself is verified against the built executable.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub const APP_TITLE: &str = "Windows Manager";

pub mod app;
pub mod gui;
pub mod icons;
mod jobs;
pub mod model;
mod page_apps;
mod page_disk;
mod page_removal;
mod page_search;
mod page_status;
mod page_storage;
pub mod startup;
pub mod storage_view;
pub mod theme;
pub mod treemap_view;
pub mod widgets;

pub use page_status::choose_scope_for_first_start;
