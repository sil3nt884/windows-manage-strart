//! Where the index lives and how its location is secured. Shared by the UI and the scan host so
//! both refuse the same unsafe states.

use std::path::{Path, PathBuf};

use wm_windows_api::security::{DirectoryOutcome, SecureDirectoryError, ensure_admin_only_directory, owner_kind};

/// Directory under `%ProgramData%` holding the index and, later, backups and quarantine.
pub const DATA_DIRECTORY_NAME: &str = "WindowsManager";
/// Index file name inside the data directory.
pub const INDEX_FILE_NAME: &str = "index.sqlite3";

#[derive(Debug, thiserror::Error)]
pub enum LocationError {
    #[error("The data directory {path} could not be secured: {source}")]
    DataDirectory { path: PathBuf, source: SecureDirectoryError },
    #[error("The index file {0} is owned by an untrusted account and was not opened.")]
    UntrustedIndexOwner(PathBuf),
}

/// A secured index location.
#[derive(Debug, Clone)]
pub struct IndexLocation {
    pub data_directory: PathBuf,
    pub outcome: DirectoryOutcome,
    pub index_path: PathBuf,
}

/// Creates or repairs the data directory (SYSTEM and Administrators only, no reparse point) and
/// refuses an existing index file whose owner is not SYSTEM, Administrators or TrustedInstaller.
/// Requires an elevated administrator token.
pub fn prepare(program_data: &Path) -> Result<IndexLocation, LocationError> {
    let data_directory = program_data.join(DATA_DIRECTORY_NAME);
    let outcome = ensure_admin_only_directory(&data_directory)
        .map_err(|source| LocationError::DataDirectory { path: data_directory.clone(), source })?;
    let index_path = data_directory.join(INDEX_FILE_NAME);
    if index_path.exists() {
        let trusted = owner_kind(&index_path).map(|o| o.is_trusted()).unwrap_or(false);
        if !trusted {
            return Err(LocationError::UntrustedIndexOwner(index_path));
        }
    }
    Ok(IndexLocation { data_directory, outcome, index_path })
}
