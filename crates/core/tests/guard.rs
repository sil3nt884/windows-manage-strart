//! The path guard against a real temporary folder (never against system locations, which are
//! only inspected).

use wm_windows_api::fs::create_junction;

use std::path::Path;

use wm_core::{PathGuard, Refusal, Scope, validate_scope_folder};
use wm_windows_api::known_folders::{KnownFolder, known_folder};

struct Fixture {
    _dir: tempfile::TempDir,
    scope: std::path::PathBuf,
    outside: std::path::PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let scope = dir.path().join("scope");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(scope.join("app").join("bin")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(scope.join("app").join("bin").join("tool.exe"), b"MZ").unwrap();
    std::fs::write(outside.join("precious.txt"), b"keep").unwrap();
    create_junction(&scope.join("escape"), &outside).unwrap();
    Fixture { _dir: dir, scope, outside }
}

#[test]
fn targets_inside_the_scope_pass_with_their_final_path() {
    let f = fixture();
    let guard = PathGuard::new(&Scope::folder(&f.scope), None).unwrap();
    let checked = guard.check(&f.scope.join("app").join("bin").join("tool.exe")).unwrap();
    assert!(checked.final_path.ends_with(Path::new("scope").join("app").join("bin").join("tool.exe")));
    assert!(!checked.info.is_directory());
    assert!(guard.check(&f.scope.join("app")).unwrap().info.is_directory());
}

#[test]
fn the_scope_folder_itself_and_outside_targets_are_refused() {
    let f = fixture();
    let guard = PathGuard::new(&Scope::folder(&f.scope), None).unwrap();
    assert!(matches!(guard.check(&f.scope), Err(Refusal::OutsideScope { .. })));
    assert!(matches!(guard.check(&f.outside.join("precious.txt")), Err(Refusal::OutsideScope { .. })));
}

#[test]
fn a_junction_cannot_carry_a_target_out_of_the_scope() {
    let f = fixture();
    let guard = PathGuard::new(&Scope::folder(&f.scope), None).unwrap();
    // Through the junction: resolves to the outside folder.
    let through = guard.check(&f.scope.join("escape").join("precious.txt"));
    assert!(matches!(through, Err(Refusal::OutsideScope { .. })), "{through:?}");
    // The junction itself is inside and is reported as a link (removed as a link only).
    let link = guard.check(&f.scope.join("escape")).unwrap();
    assert!(link.info.is_reparse_point());
}

#[test]
fn missing_and_relative_targets_are_refused() {
    let f = fixture();
    let guard = PathGuard::new(&Scope::folder(&f.scope), None).unwrap();
    assert!(matches!(guard.check(&f.scope.join("nope.txt")), Err(Refusal::Missing(_))));
    assert!(matches!(guard.check(Path::new(r"relative\x")), Err(Refusal::NotAbsolute(_))));
    let sneaky = f.scope.join("app").join("..").join("..").join("outside");
    assert!(matches!(guard.check(&sneaky), Err(Refusal::RelativeComponent(_))));
}

#[test]
fn unsafe_scope_folders_are_refused() {
    let f = fixture();
    assert!(validate_scope_folder(&f.scope, None).is_ok());
    assert!(matches!(validate_scope_folder(&f.scope.join("escape"), None), Err(Refusal::ScopeIsLink(_))));
    for folder in [KnownFolder::Windows, KnownFolder::ProgramFiles, KnownFolder::UserProfiles, KnownFolder::Profile] {
        let p = known_folder(folder).unwrap();
        assert!(matches!(validate_scope_folder(&p, None), Err(Refusal::Protected { .. })), "{p:?}");
    }
    let system_drive = std::env::var("SystemDrive").unwrap() + "\\";
    assert!(matches!(validate_scope_folder(Path::new(&system_drive), None), Err(Refusal::Protected { .. })));
    // The data directory is protected too.
    assert!(matches!(validate_scope_folder(&f.scope, Some(&f.scope)), Err(Refusal::Protected { .. })));
}

#[test]
fn whole_computer_mode_still_protects_system_locations() {
    let guard = PathGuard::new(&Scope::Computer, None).unwrap();
    let windows = known_folder(KnownFolder::Windows).unwrap();
    assert!(matches!(guard.check(&windows.join("System32").join("kernel32.dll")), Err(Refusal::Protected { .. })));
    assert!(matches!(guard.check(&known_folder(KnownFolder::ProgramFiles).unwrap()), Err(Refusal::Protected { .. })));
    let f = fixture();
    assert!(guard.check(&f.outside.join("precious.txt")).is_ok(), "ordinary files pass in computer mode");
}

#[test]
fn quick_textual_filter_matches_the_scope() {
    let f = fixture();
    let guard = PathGuard::new(&Scope::folder(&f.scope), None).unwrap();
    let real_scope = validate_scope_folder(&f.scope, None).unwrap();
    assert!(guard.looks_in_scope(&real_scope.join("x")));
    assert!(!guard.looks_in_scope(&real_scope));
    assert!(!guard.looks_in_scope(&f.outside.join("x")));
}
