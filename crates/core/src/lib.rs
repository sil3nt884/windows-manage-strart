//! Shared rules: settings, the isolation scope, and the guards every destructive action passes.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod config;
pub mod guard;
pub mod scope;
pub mod settings;

pub use guard::{CheckedPath, PathGuard, Refusal, RegistryGuard, TaskGuard, classes_relative, validate_scope_folder};
pub use scope::{FolderScope, Hive, RegistryPath, Scope, TEST_TASK_FOLDER};
