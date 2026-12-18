//! Volume inventory and the resumable, multithreaded filesystem scanner.
//!
//! Entry points: [`volumes::sync_volumes`] records the machine's volumes, and
//! [`scanner::start_scan`] indexes scan targets into the SQLite index.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod model;
pub mod scanner;
pub mod status;
pub mod store;
pub mod volumes;
pub mod writer;

#[derive(Debug, thiserror::Error)]
pub enum IndexerError {
    #[error(transparent)]
    Database(#[from] wm_database::DatabaseError),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Os(#[from] wm_windows_api::OsError),
    #[error("a scan thread could not be started: {0}")]
    Thread(std::io::Error),
    #[error("a scan thread panicked")]
    WorkerPanicked,
}
