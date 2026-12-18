//! Windows Manager Start menu: a separate program, running as the signed-in user, that opens
//! instead of Windows' Start menu (Windows key, Ctrl+Esc, the Start button). Windows 11's look,
//! Windows XP's layout, and Windows Manager's own index for search.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod catalog;
pub mod keys;
pub mod model;
pub mod store;
pub mod userassist;
pub mod system;
pub mod hooks;
pub mod layout;
pub mod menus;
pub mod paint;
pub mod ui;
