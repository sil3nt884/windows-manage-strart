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

#[test]
fn a_window_is_shown_only_once_it_is_drawn() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowRect, IsWindowVisible, RegisterClassExW, SW_SHOWNA, ShowWindow, WNDCLASSEXW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP, WS_THICKFRAME,
    };
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::core::w;
    unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: the default handling of this test window's messages.
        let default = |m, w, l| unsafe { DefWindowProcW(hwnd, m, w, l) };
        system::frameless(msg, w, default).unwrap_or_else(|| default(msg, w, l))
    }
    // SAFETY: a test window of this test's own class, off screen and never activated; destroyed below.
    let hwnd = unsafe {
        let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            lpszClassName: w!("WindowsManager.StartMenu.ShowTest"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class.lpszClassName, w!(""), WS_POPUP | WS_THICKFRAME, -32000, -32000, 60, 60, None, None, Some(instance.into()), None)
            .unwrap()
    };
    // Really drawn with Direct2D, as the menu draws: hidden (the menu makes its device then) and cloaked.
    let draw = || -> windows::core::Result<()> {
        use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
        use windows::Win32::Graphics::Direct2D::{D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1CreateFactory, ID2D1Factory};
        // SAFETY: a factory and target for the test window, drawn once and released.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let props = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd, pixelSize: D2D_SIZE_U { width: 10, height: 10 }, ..Default::default() };
            let target = factory.CreateHwndRenderTarget(&Default::default(), &props)?;
            target.BeginDraw();
            target.Clear(None);
            target.EndDraw(None, None)
        }
    };
    let started = std::time::Instant::now();
    draw().expect("drawn while hidden");
    eprintln!("first Direct2D frame (factory, device and target made) in {:?}", started.elapsed());
    let mut while_drawing = None;
    // SAFETY: the test window above.
    let visible = || unsafe { IsWindowVisible(hwnd) }.as_bool();
    system::show_drawn(
        hwnd,
        // SAFETY: as above.
        || unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        },
        || while_drawing = Some((visible(), system::cloaked(hwnd), draw().map_err(|e| e.message()))),
    );
    assert_eq!(while_drawing, Some((true, true, Ok(()))), "drawn while shown but kept out of sight");
    assert!(visible() && !system::cloaked(hwnd), "in sight once drawn");
    let (mut window, mut client) = (RECT::default(), RECT::default());
    // SAFETY: as above; the rectangles are out-parameters.
    unsafe {
        GetWindowRect(hwnd, &mut window).unwrap();
        GetClientRect(hwnd, &mut client).unwrap();
    }
    assert_eq!((client.right, client.bottom), (window.right - window.left, window.bottom - window.top), "no frame, from creation on");
    // SAFETY: as above.
    unsafe { DestroyWindow(hwnd).unwrap() };
}
