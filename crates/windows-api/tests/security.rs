//! Secure directory creation and validation against real NTFS directories in a temp folder.

use std::path::Path;

use wm_windows_api::security::{
    ADMIN_ONLY_DACL_SDDL, DirectoryOutcome, OwnerKind, SecureDirectoryError, create_admin_only_directory,
    dacl_sddl, ensure_admin_only_directory, owner_kind,
};
use wm_windows_api::token::current_elevation_status;

mod support;

#[test]
fn created_directory_carries_exactly_the_protected_admin_only_dacl() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("secure");
    create_admin_only_directory(&dir).unwrap();
    assert_eq!(dacl_sddl(&dir).unwrap(), ADMIN_ONLY_DACL_SDDL);
}

#[test]
fn creating_over_an_existing_directory_fails() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(create_admin_only_directory(tmp.path()).is_err());
}

#[test]
fn ensure_reaches_a_trusted_owner_or_fails_without_claiming_success() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data");
    let elevated = current_elevation_status().unwrap().elevated;
    let result = ensure_admin_only_directory(&dir);
    if elevated {
        assert!(matches!(result, Ok(DirectoryOutcome::Created | DirectoryOutcome::Repaired)), "{result:?}");
        assert!(owner_kind(&dir).unwrap().is_trusted());
        assert_eq!(dacl_sddl(&dir).unwrap(), ADMIN_ONLY_DACL_SDDL);
        assert_eq!(ensure_admin_only_directory(&dir).unwrap(), DirectoryOutcome::AlreadySecure);
    } else {
        // Unelevated: the directory is created with the right DACL, but the owner is the user and
        // cannot be changed to Administrators, so ensure must report failure.
        assert!(matches!(owner_kind(&dir).unwrap(), OwnerKind::Other(_)));
        assert!(result.is_err(), "unelevated ensure must not report success: {result:?}");
        assert_eq!(dacl_sddl(&dir).unwrap(), ADMIN_ONLY_DACL_SDDL);
    }
}

#[test]
fn existing_directory_with_open_dacl_is_not_accepted_as_secure() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("open");
    std::fs::create_dir(&dir).unwrap();
    let result = ensure_admin_only_directory(&dir);
    assert_ne!(result.as_ref().ok(), Some(&DirectoryOutcome::AlreadySecure));
    if result.is_ok() {
        assert_eq!(dacl_sddl(&dir).unwrap(), ADMIN_ONLY_DACL_SDDL);
    }
}

#[test]
fn a_junction_in_place_of_the_directory_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    let link = tmp.path().join("data");
    support::create_junction(&link, &target).unwrap();
    assert!(matches!(ensure_admin_only_directory(&link), Err(SecureDirectoryError::ReparsePoint)));
    // The junction target must be untouched.
    assert_ne!(dacl_sddl(&target).unwrap(), ADMIN_ONLY_DACL_SDDL);
}

#[test]
fn a_file_in_place_of_the_directory_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("data");
    std::fs::write(&path, b"x").unwrap();
    assert!(matches!(ensure_admin_only_directory(&path), Err(SecureDirectoryError::NotADirectory)));
}

#[test]
fn owner_of_system_directory_is_trusted() {
    let windir = std::env::var_os("SystemRoot").expect("SystemRoot");
    let system32 = Path::new(&windir).join("System32");
    let owner = owner_kind(&system32).unwrap();
    assert_eq!(owner, OwnerKind::TrustedInstaller);
    assert!(owner.is_trusted());
}
