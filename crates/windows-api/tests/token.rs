//! Integration tests against the real process token. They pass whether or not the test runner
//! is elevated; the assertions adapt to the token actually present and say which case ran.

use wm_windows_api::privilege::{Privilege, PrivilegeError, PrivilegeGuard};
use wm_windows_api::token::{ElevationType, IntegrityLevel, Token, current_elevation_status};

#[test]
fn elevation_status_is_internally_consistent() {
    let status = current_elevation_status().expect("elevation status");
    eprintln!("test runner token: {status:?}");
    if status.elevated {
        assert!(status.integrity >= IntegrityLevel::High);
        assert!(status.verdict().is_ok());
    } else {
        assert!(status.verdict().is_err());
        assert_ne!(status.elevation_type, ElevationType::Full);
    }
}

#[test]
fn privileges_are_listed_with_names() {
    let token = Token::current_process().unwrap();
    let privileges = token.privileges().unwrap();
    assert!(!privileges.is_empty());
    let change_notify = privileges
        .iter()
        .find(|p| p.name == "SeChangeNotifyPrivilege")
        .expect("every token holds SeChangeNotifyPrivilege");
    assert!(change_notify.enabled);
}

#[test]
fn guard_on_an_already_enabled_privilege_leaves_it_enabled() {
    {
        let guard = PrivilegeGuard::enable(Privilege::ChangeNotify).unwrap();
        assert!(guard.was_already_enabled());
    }
    assert!(is_enabled("SeChangeNotifyPrivilege"));
}

#[test]
fn guard_enables_a_held_disabled_privilege_and_restores_it() {
    // SeShutdownPrivilege is held but disabled in both standard and elevated desktop tokens.
    let name = Privilege::Shutdown.name();
    let token = Token::current_process().unwrap();
    let Some(state) = token.privileges().unwrap().into_iter().find(|p| p.name == name) else {
        eprintln!("{name} not held by this token; skipping");
        return;
    };
    if state.enabled {
        eprintln!("{name} already enabled in this token; restore-to-disabled not observable");
        return;
    }
    {
        let _guard = PrivilegeGuard::enable(Privilege::Shutdown).unwrap();
        assert!(is_enabled(name), "enabled inside the guard");
        // A nested guard must not disable it when dropped first.
        drop(PrivilegeGuard::enable(Privilege::Shutdown).unwrap());
        assert!(is_enabled(name), "still enabled while the outer guard lives");
    }
    assert!(!is_enabled(name), "restored after the last guard");
}

#[test]
fn guard_reports_privileges_the_token_does_not_hold() {
    let token = Token::current_process().unwrap();
    let held: Vec<String> = token.privileges().unwrap().into_iter().map(|p| p.name).collect();
    let missing = Privilege::ALL.iter().copied().find(|p| !held.iter().any(|h| h == p.name()));
    match missing {
        Some(p) => assert!(matches!(PrivilegeGuard::enable(p), Err(PrivilegeError::NotHeld(q)) if q == p)),
        None => eprintln!("token holds every privilege in Privilege::ALL (elevated); covered by unit test"),
    }
}

fn is_enabled(name: &str) -> bool {
    Token::current_process()
        .unwrap()
        .privileges()
        .unwrap()
        .into_iter()
        .any(|p| p.name == name && p.enabled)
}
