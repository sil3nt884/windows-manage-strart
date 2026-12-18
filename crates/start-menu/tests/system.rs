//! Reads this computer's real application list, Start Menu folders and icons. Read-only.

use wm_start::catalog::{NodeKind, add_packaged, start_menu_tree};
use wm_start::system;

#[test]
fn the_application_list_start_menu_and_icons_are_read() {
    let _com = system::ComApartment::initialise().unwrap();
    let programs = system::programs();
    assert!(programs.len() > 5, "only {} programs", programs.len());
    // Every Windows 10/11 installation lists Settings among its applications.
    assert!(
        programs.iter().any(|p| p.app_id.eq_ignore_ascii_case("windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel")),
        "Settings missing"
    );

    let mut tree = start_menu_tree(&system::start_menu_roots());
    add_packaged(&mut tree, &programs);
    assert!(tree.iter().any(|n| matches!(n.kind, NodeKind::Folder(_))), "no folders in All Programs");

    let icon = system::icon(&programs[0].target(), 32).expect("an icon for the first application");
    assert_eq!(icon.data.len() as u32, icon.width * icon.height * 4);
    assert!(icon.width >= 32);
    for target in [wm_start::model::THIS_PC, wm_start::model::CONTROL_PANEL, wm_start::model::SETTINGS] {
        assert!(system::icon(target, 24).is_some(), "no icon for {target}");
    }

    let f = system::folders();
    assert!(f.documents.is_some());
    assert!(!system::user_name().is_empty());
    // UserAssist may legitimately be empty (it can be turned off); it must parse.
    let _ = system::windows_usage();
    let _ = system::recent_items(15);
}

#[test]
fn this_test_and_the_menu_run_without_elevation() {
    // The menu refuses to start elevated; the test runner is a normal user process.
    assert!(!system::elevated());
}

#[test]
fn the_start_button_is_found_on_the_taskbar() {
    let _ = wm_windows_api::shell::keep_com_loaded();
    let started = std::time::Instant::now();
    let buttons = wm_start::hooks::find_start_buttons();
    eprintln!("Start buttons: {buttons:?} in {:?}", started.elapsed());
    assert!(!buttons.is_empty(), "no Start button found (is a taskbar shown?)");
    for b in &buttons {
        assert!(b.right - b.left >= 16 && b.right - b.left <= 400, "{b:?}");
    }
}

#[test]
fn the_menu_draws_into_an_image_in_both_themes() {
    let dir = tempfile::tempdir().unwrap();
    for (name, dark, query, all_programs) in [("light.png", false, None, false), ("dark.png", true, Some("settings"), false), ("all.png", false, None, true)] {
        let path = dir.path().join(name);
        let options = wm_start::ui::PreviewOptions { dark: Some(dark), query, all_programs, scroll: 100.0, scale: 1.0 };
        wm_start::ui::preview(&path, options).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[1..4], b"PNG");
        assert!(bytes.len() > 10_000, "{name}: {} bytes", bytes.len());
    }
}
