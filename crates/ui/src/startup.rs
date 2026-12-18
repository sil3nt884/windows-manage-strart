//! The elevated startup sequence. Nothing that touches the system or the index runs before the
//! token has been verified.

use std::path::{Path, PathBuf};

use wm_database::{Database, DatabaseError};
use wm_windows_api::OsError;
use wm_indexer::status::VolumeStatus;
use wm_indexer::store::{self, LocationError};
use wm_windows_api::security::DirectoryOutcome;
use wm_windows_api::token::{ElevationRefusal, ElevationStatus, Token, current_elevation_status};

pub use wm_indexer::store::{DATA_DIRECTORY_NAME, INDEX_FILE_NAME};

#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error("Windows Manager must run as an administrator: {0}.")]
    NotElevated(ElevationRefusal),
    #[error("The access token could not be inspected: {0}")]
    Token(OsError),
    #[error(transparent)]
    Location(#[from] LocationError),
    #[error("The index database {path} could not be opened: {source}")]
    Database { path: PathBuf, source: DatabaseError },
    #[error("A system path could not be resolved: {0}")]
    Path(OsError),
}

/// Facts gathered during startup, shown in the status view.
#[derive(Debug)]
pub struct Startup {
    pub elevation: ElevationStatus,
    pub enabled_privileges: Vec<String>,
    pub available_privileges: Vec<String>,
    pub data_directory: PathBuf,
    pub data_directory_outcome: DirectoryOutcome,
    pub index_path: PathBuf,
    pub schema_version: i64,
    pub database: Database,
}

/// Step 1: refuse to continue unless the token is a fully elevated administrator token.
pub fn verify_elevation() -> Result<ElevationStatus, StartupError> {
    let status = current_elevation_status().map_err(StartupError::Token)?;
    status.verdict().map_err(StartupError::NotElevated)?;
    Ok(status)
}

/// Steps 2–3: secure the data directory and open the index. Its integrity check runs in the
/// background once the window is up (`jobs::Jobs::start`): on a large index it takes seconds.
pub fn initialise(elevation: ElevationStatus, program_data: &Path) -> Result<Startup, StartupError> {
    let store::IndexLocation { data_directory, outcome: data_directory_outcome, index_path } = store::prepare(program_data)?;
    let database_error = |source| StartupError::Database { path: index_path.clone(), source };
    let database = Database::open(&index_path).map_err(database_error)?;
    let schema_version = database.schema_version().map_err(database_error)?;

    let privileges = Token::current_process().and_then(|t| t.privileges()).map_err(StartupError::Token)?;
    let (enabled, available): (Vec<_>, Vec<_>) = privileges.into_iter().partition(|p| p.enabled);

    Ok(Startup {
        elevation,
        enabled_privileges: enabled.into_iter().map(|p| p.name).collect(),
        available_privileges: available.into_iter().map(|p| p.name).collect(),
        data_directory,
        data_directory_outcome,
        index_path,
        schema_version,
        database,
    })
}

/// Where the index's integrity check (`PRAGMA quick_check`) stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Integrity {
    Checking,
    Passed(std::time::Duration),
    Failed(String),
}

impl Integrity {
    pub fn describe(&self) -> String {
        match self {
            Self::Checking => "checking in the background (quick_check); changes wait for it".to_owned(),
            Self::Passed(took) => format!("passed (quick_check, {:.1} s)", took.as_secs_f64()),
            Self::Failed(why) => format!("failed: {why}"),
        }
    }
}

/// One row of the status view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusRow {
    pub item: String,
    pub value: String,
}

/// Formats startup facts and index counters for display.
pub fn status_rows(startup: &Startup, integrity: &Integrity, counts: &IndexCounts, volumes: &[VolumeStatus]) -> Vec<StatusRow> {
    let row = |item: &str, value: String| StatusRow { item: item.to_owned(), value };
    let e = &startup.elevation;
    let mut rows = vec![
        row(
            "Elevation",
            format!(
                "{} ({:?} token, {:?} integrity)",
                if e.elevated { "Elevated administrator" } else { "Not elevated" },
                e.elevation_type,
                e.integrity
            ),
        ),
        row("Privileges enabled", join_or_none(&startup.enabled_privileges)),
        row("Privileges available on request", join_or_none(&startup.available_privileges)),
        row(
            "Data directory",
            format!(
                "{} ({})",
                startup.data_directory.display(),
                match startup.data_directory_outcome {
                    DirectoryOutcome::Created => "created, restricted to SYSTEM and Administrators",
                    DirectoryOutcome::AlreadySecure => "restricted to SYSTEM and Administrators",
                    DirectoryOutcome::Repaired => "permissions were reset to SYSTEM and Administrators",
                }
            ),
        ),
        row("Index database", startup.index_path.display().to_string()),
        row("Schema version", startup.schema_version.to_string()),
        row("Integrity check", integrity.describe()),
        row("Volumes in index", counts.volumes.to_string()),
        row("Filesystem entries in index", counts.filesystem_entries.to_string()),
        row("Registry keys in index", counts.registry_keys.to_string()),
        row("Applications in index", counts.applications.to_string()),
    ];
    if volumes.is_empty() {
        rows.push(row("Volumes", "none recorded yet; run windows-manager-svc --console scan".to_owned()));
    }
    for v in volumes {
        let name = match &v.label {
            Some(label) if !label.is_empty() => format!("Volume {} \u{201c}{label}\u{201d}", v.display),
            _ => format!("Volume {}", v.display),
        };
        rows.push(StatusRow { item: name, value: v.summary() });
    }
    rows
}

fn join_or_none(names: &[String]) -> String {
    if names.is_empty() { "none".to_owned() } else { names.join(", ") }
}

/// Row counts of the main index tables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexCounts {
    pub volumes: i64,
    pub filesystem_entries: i64,
    pub registry_keys: i64,
    pub applications: i64,
}

impl IndexCounts {
    pub fn read(db: &Database) -> Result<Self, DatabaseError> {
        let count = |table: &str| -> Result<i64, DatabaseError> {
            Ok(db.connection().query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
        };
        Ok(Self {
            volumes: count("volumes")?,
            filesystem_entries: count("filesystem_entries")?,
            registry_keys: count("registry_keys")?,
            applications: count("applications")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wm_windows_api::token::{ElevationType, IntegrityLevel};

    fn sample(dir: &Path) -> Startup {
        let index_path = dir.join(INDEX_FILE_NAME);
        Startup {
            elevation: ElevationStatus {
                elevated: true,
                elevation_type: ElevationType::Full,
                integrity: IntegrityLevel::High,
                administrators_member: true,
            },
            enabled_privileges: vec!["SeChangeNotifyPrivilege".into()],
            available_privileges: vec![],
            data_directory: dir.to_path_buf(),
            data_directory_outcome: DirectoryOutcome::Repaired,
            database: Database::open(&index_path).unwrap(),
            index_path,
            schema_version: wm_database::LATEST_SCHEMA_VERSION,
        }
    }

    #[test]
    fn status_rows_report_facts_and_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let startup = sample(tmp.path());
        let counts = IndexCounts::read(&startup.database).unwrap();
        assert_eq!(counts, IndexCounts::default());
        let rows = status_rows(&startup, &Integrity::Checking, &counts, &[]);
        let get = |item: &str| rows.iter().find(|r| r.item == item).map(|r| r.value.clone()).unwrap();
        assert!(get("Elevation").starts_with("Elevated administrator"));
        assert_eq!(get("Privileges available on request"), "none");
        assert!(get("Data directory").contains("permissions were reset"));
        assert_eq!(get("Schema version"), wm_database::LATEST_SCHEMA_VERSION.to_string());
        assert_eq!(get("Volumes in index"), "0");
        assert!(get("Volumes").contains("none recorded"));
        assert!(get("Integrity check").starts_with("checking"));
        let integrity = |i: Integrity| status_rows(&startup, &i, &counts, &[]).into_iter().find(|r| r.item == "Integrity check").unwrap().value;
        assert_eq!(integrity(Integrity::Passed(std::time::Duration::from_millis(3140))), "passed (quick_check, 3.1 s)");
        assert_eq!(integrity(Integrity::Failed("damaged".into())), "failed: damaged");
    }

    #[test]
    fn verify_elevation_matches_the_token_verdict() {
        let status = current_elevation_status().unwrap();
        assert_eq!(verify_elevation().is_ok(), status.verdict().is_ok());
    }
}
