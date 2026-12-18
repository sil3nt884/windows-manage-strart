//! Removal: dry-run plans with ownership evidence and confidence, execution with quarantine
//! and registry backups, lock diagnosis and mode-gated resolution, history and restore, and
//! the official uninstaller.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod backup;
mod classes;
pub mod execute;
pub mod model;
pub mod official;
pub mod planner;
mod scheduled;

pub(crate) use wm_apps::json as apps_json;
