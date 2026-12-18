//! Developer preview: opens the real main window without elevation, against a temporary index
//! and a temporary isolated folder, then saves a picture of each page and closes. Used to check
//! the interface during development; it is not part of the product and is not packaged.
//!
//! Usage: `cargo run -p wm-ui --example preview -- <output folder>`

#![allow(clippy::print_stderr)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDC, GetDIBits, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetDlgItem, GetWindowRect, PostMessageW, SetWindowTextW, WM_CLOSE};
use windows::core::PCWSTR;

use wm_core::Scope;
use wm_database::Database;

fn snapshot(hwnd: HWND, file: &Path) {
    // SAFETY: GDI capture of our own window into a DIB we allocate.
    unsafe {
        // The whole window, title bar included (the Mica backdrop shows there).
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        let screen = GetDC(Some(hwnd));
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        let _ = PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(2));
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 24, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let stride = ((w * 3 + 3) & !3) as usize;
        let mut pixels = vec![0u8; stride * h as usize];
        GetDIBits(dc, bmp, 0, h as u32, Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(dc);
        ReleaseDC(Some(hwnd), screen);
        let _ = std::fs::write(file, png(w as u32, h as u32, &pixels, stride));
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// A PNG with uncompressed (stored) deflate blocks, from top-down BGR rows.
fn png(w: u32, h: u32, bgr: &[u8], stride: usize) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0);
        for x in 0..w as usize {
            let p = &bgr[y * stride + x * 3..y * stride + x * 3 + 3];
            raw.extend([p[2], p[1], p[0]]);
        }
    }
    let mut z = vec![0x78, 0x01];
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    let chunks: Vec<&[u8]> = raw.chunks(65535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push(u8::from(i == chunks.len() - 1));
        z.extend((c.len() as u16).to_le_bytes());
        z.extend((!(c.len() as u16)).to_le_bytes());
        z.extend(*c);
    }
    z.extend(((b << 16) | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend(data);
        out.extend(&body);
        out.extend(crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn write(p: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).expect("output folder"));
    std::fs::create_dir_all(&out).unwrap();
    let work = tempfile::tempdir().unwrap();
    let base = wm_windows_api::fs::strip_verbatim(&std::fs::canonicalize(work.path()).unwrap());
    let scope_dir = base.join("WM Test Folder");
    let video: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
    write(&scope_dir.join(r"Videos\holiday.mp4"), &video);
    write(&scope_dir.join(r"Backup\holiday copy.mp4"), &video);
    write(&scope_dir.join(r"Tools\Contoso Tool\contoso-tool.exe"), &[0x4D; 800_000]);
    write(&scope_dir.join(r"AppData\Roaming\Contoso Tool\settings.ini"), b"[x]");
    write(&scope_dir.join(r"Docs\report.docx"), &[1; 120_000]);
    write(&scope_dir.join(r"Docs\notes.txt"), b"notes");
    write(&scope_dir.join(r"Temp\old.tmp"), &[2; 50_000]);
    write(&scope_dir.join(r"Downloads\ContosoSetup.exe"), &[0x4D; 400_000]);
    write(&scope_dir.join(r"Downloads\photos.zip"), &[3; 250_000]);
    write(&scope_dir.join(r"Pictures\beach.jpg"), &[4; 600_000]);
    write(&scope_dir.join(r"Browser\Cache\data_1"), &[5; 900_000]);
    write(&scope_dir.join(r"Logs\app.log"), &[6; 30_000]);
    std::fs::create_dir_all(scope_dir.join("Empty")).unwrap();

    let data = base.join("Data");
    std::fs::create_dir_all(&data).unwrap();
    let index = data.join("index.sqlite3");
    let mut db = Database::open(&index).unwrap();
    let scope = Scope::folder(scope_dir.clone());
    wm_core::settings::save_scope(&mut db, &scope).unwrap();
    let schema_version = db.schema_version().unwrap();
    let startup = wm_ui::startup::Startup {
        elevation: wm_windows_api::token::current_elevation_status().unwrap(),
        enabled_privileges: vec![],
        available_privileges: vec![],
        data_directory: data.clone(),
        data_directory_outcome: wm_windows_api::security::DirectoryOutcome::Created,
        index_path: index,
        schema_version,
        database: db,
    };
    let _com = wm_windows_api::shell::ComApartment::initialise().unwrap();

    let out2 = out.clone();
    let config = base.join("windows-manager.ini");
    let (config2, scope2) = (config.clone(), scope_dir.clone());
    std::thread::spawn(move || {
        let find = || {
            // SAFETY: finding our own top-level window by class.
            unsafe { FindWindowW(wm_ui::app::CLASS_NAME, PCWSTR::null()).ok() }
        };
        let mut hwnd = None;
        for _ in 0..100 {
            hwnd = find();
            if hwnd.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let hwnd = hwnd.expect("window");
        std::thread::sleep(Duration::from_secs(6));
        let post = |msg: u32, w: usize, l: isize| {
            // SAFETY: posting to our own window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), msg, WPARAM(w), LPARAM(l));
            }
        };
        // SAFETY: setting the text of our own edit control (raises EN_CHANGE).
        unsafe {
            if let Ok(edit) = GetDlgItem(Some(hwnd), 100) {
                let q: Vec<u16> = "holiday".encode_utf16().chain([0]).collect();
                let _ = SetWindowTextW(edit, PCWSTR(q.as_ptr()));
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        snapshot(hwnd, &out2.join("1-search.png"));
        post(wm_ui::app::WM_APP_PAGE, 1, 0);
        std::thread::sleep(Duration::from_secs(4));
        snapshot(hwnd, &out2.join("2-applications.png"));
        // Storage measures the folder when first shown.
        post(wm_ui::app::WM_APP_PAGE, 3, 0);
        std::thread::sleep(Duration::from_secs(3));
        snapshot(hwnd, &out2.join("3b-storage.png"));
        post(wm_ui::app::WM_APP_PAGE, 4, 0);
        // Analyse (button 401, BN_CLICKED = 0).
        post(windows::Win32::UI::WindowsAndMessaging::WM_COMMAND, 401, 0);
        std::thread::sleep(Duration::from_secs(3));
        snapshot(hwnd, &out2.join("4-disk.png"));
        // Other Disk views: select an item in the view combo and notify the window.
        let view = |index: usize| {
            // SAFETY: messages to our own controls.
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{CB_SETCURSEL, SendMessageW};
                if let Ok(combo) = GetDlgItem(Some(hwnd), 403) {
                    SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(index)), Some(LPARAM(0)));
                }
            }
            post(windows::Win32::UI::WindowsAndMessaging::WM_COMMAND, (1 << 16) | 403, 0);
            std::thread::sleep(Duration::from_secs(2));
        };
        view(1);
        snapshot(hwnd, &out2.join("4a-free-space.png"));
        view(2);
        snapshot(hwnd, &out2.join("4c-by-kind.png"));
        // Double-click the first kind to list its files.
        // SAFETY: messages to our own list view; the rectangle outlives the call.
        unsafe {
            use windows::Win32::UI::Controls::LVM_GETITEMRECT;
            use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP};
            if let Ok(table) = GetDlgItem(Some(hwnd), 404) {
                let mut rc = RECT::default();
                SendMessageW(table, LVM_GETITEMRECT, Some(WPARAM(0)), Some(LPARAM(&mut rc as *mut _ as isize)));
                let at = LPARAM((((rc.top + rc.bottom) / 2) << 16 | (rc.left + 40)) as isize);
                for msg in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_LBUTTONUP] {
                    let _ = PostMessageW(Some(table), msg, WPARAM(usize::from(msg != WM_LBUTTONUP)), at);
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        snapshot(hwnd, &out2.join("4d-kind-files.png"));
        view(9);
        snapshot(hwnd, &out2.join("4b-duplicates.png"));
        // Plan leftover review for the portable test program found in the folder.
        post(wm_ui::app::WM_APP_PAGE, 1, 0);
        // SAFETY: messages to our own controls.
        unsafe {
            use windows::Win32::UI::Controls::{LIST_VIEW_ITEM_STATE_FLAGS, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW, LVM_SETITEMSTATE};
            use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
            if let Ok(filter) = GetDlgItem(Some(hwnd), 200) {
                let q: Vec<u16> = "contoso".encode_utf16().chain([0]).collect();
                let _ = SetWindowTextW(filter, PCWSTR(q.as_ptr()));
            }
            std::thread::sleep(Duration::from_millis(500));
            if let Ok(table) = GetDlgItem(Some(hwnd), 203) {
                let both = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
                let item = LVITEMW { stateMask: both, state: both, ..Default::default() };
                SendMessageW(table, LVM_SETITEMSTATE, Some(WPARAM(0)), Some(LPARAM(&item as *const _ as isize)));
            }
        }
        post(windows::Win32::UI::WindowsAndMessaging::WM_COMMAND, 211, 0);
        std::thread::sleep(Duration::from_secs(3));
        snapshot(hwnd, &out2.join("3-removal.png"));
        post(wm_ui::app::WM_APP_PAGE, 5, 0);
        std::thread::sleep(Duration::from_secs(2));
        snapshot(hwnd, &out2.join("5-status.png"));
        // The same pages in the dark theme.
        post(wm_ui::app::WM_APP_THEME, 2, 0);
        std::thread::sleep(Duration::from_secs(1));
        snapshot(hwnd, &out2.join("6-dark-status.png"));
        for (page, name) in [(0, "6-dark-search.png"), (1, "6-dark-applications.png"), (2, "6-dark-removal.png"), (3, "6-dark-storage.png"), (4, "6-dark-disk.png")] {
            post(wm_ui::app::WM_APP_PAGE, page, 0);
            std::thread::sleep(Duration::from_millis(1200));
            snapshot(hwnd, &out2.join(name));
        }
        post(wm_ui::app::WM_APP_THEME, 1, 0);
        for (page, name) in [(0, "7-light-search.png"), (1, "7-light-applications.png"), (2, "7-light-removal.png"), (3, "7-light-storage.png"), (4, "7-light-disk.png"), (5, "7-light-status.png")] {
            post(wm_ui::app::WM_APP_PAGE, page, 0);
            std::thread::sleep(Duration::from_millis(1200));
            snapshot(hwnd, &out2.join(name));
        }
        post(wm_ui::app::WM_APP_THEME, 0, 0);
        std::thread::sleep(Duration::from_millis(500));
        let report = interact(hwnd, &config2, &scope2);
        std::fs::write(out2.join("interaction.txt"), &report).unwrap();
        eprint!("{report}");
        post(WM_CLOSE, 0, 0);
    });
    let user_sid = wm_windows_api::token::current_user_sid().ok();
    if let Err(e) = wm_ui::app::run(wm_ui::app::Launch { startup, scope, user_sid, config_path: Some(config), config_theme: None, scope_note: None, notes: Vec::new() }) {
        eprintln!("{e}");
    }
    let _ = scope_dir;
}

/// Drives the removal list and the isolation switch the way a user would (clicks, keys,
/// buttons) and reports what the window did.
fn interact(hwnd: HWND, config: &Path, scope_dir: &Path) -> String {
    use windows::Win32::UI::Controls::{LIST_VIEW_ITEM_STATE_FLAGS, LVIS_SELECTED, LVITEMW, LVM_GETITEMRECT, LVM_GETITEMTEXTW, LVM_SETITEMSTATE};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, SendMessageW, WM_COMMAND, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP};
    let mut out = String::new();
    let mut check = |what: &str, ok: bool, detail: String| out += &format!("{} {what}: {detail}\n", if ok { "PASS" } else { "FAIL" });
    let post = |h: HWND, msg: u32, w: usize, l: isize| {
        // SAFETY: posting to our own windows.
        unsafe {
            let _ = PostMessageW(Some(h), msg, WPARAM(w), LPARAM(l));
        }
    };
    let pause = || std::thread::sleep(Duration::from_millis(700));
    // SAFETY: messages to our own controls.
    let item = |id: i32| unsafe { GetDlgItem(Some(hwnd), id).unwrap() };
    let table = item(304);
    let include = |row: usize| -> String {
        let mut buf = [0u16; 16];
        let lv = LVITEMW { iSubItem: 1, pszText: windows::core::PWSTR(buf.as_mut_ptr()), cchTextMax: 16, ..Default::default() };
        // SAFETY: the buffer outlives the call.
        let n = unsafe { SendMessageW(table, LVM_GETITEMTEXTW, Some(WPARAM(row)), Some(LPARAM(&lv as *const _ as isize))) }.0 as usize;
        String::from_utf16_lossy(&buf[..n])
    };
    let state = || format!("{} / {}", include(0), include(1));
    post(hwnd, wm_ui::app::WM_APP_PAGE, 2, 0);
    pause();
    let before = state();
    // One click on the second row's checkbox.
    let mut rc = windows::Win32::Foundation::RECT::default();
    // SAFETY: the rectangle outlives the call; left = LVIR_BOUNDS.
    unsafe { SendMessageW(table, LVM_GETITEMRECT, Some(WPARAM(1)), Some(LPARAM(&mut rc as *mut _ as isize))) };
    let at = (((rc.top + rc.bottom) / 2) << 16 | (rc.left + 10)) as isize;
    post(table, WM_LBUTTONDOWN, 1, at);
    post(table, WM_LBUTTONUP, 0, at);
    pause();
    check("one click ticks a row", state() == "Yes / Yes", format!("{before} -> {}", state()));
    // Select both rows and press Exclude.
    let sel = LVITEMW { stateMask: LVIS_SELECTED, state: LVIS_SELECTED, ..Default::default() };
    // SAFETY: as above.
    unsafe { SendMessageW(table, LVM_SETITEMSTATE, Some(WPARAM(usize::MAX)), Some(LPARAM(&sel as *const _ as isize))) };
    post(hwnd, WM_COMMAND, 313, 0);
    pause();
    check("Exclude applies to every selected row", state() == "No / No", state());
    // Space bar with both rows selected ticks them again.
    post(table, WM_KEYDOWN, 0x20, 0);
    post(table, WM_KEYUP, 0x20, 0);
    pause();
    check("Space ticks the selected rows", state() == "Yes / Yes", state());
    let _ = LIST_VIEW_ITEM_STATE_FLAGS(0);

    // Isolated: several applications selected, Uninstall starts nothing and says why.
    post(hwnd, wm_ui::app::WM_APP_PAGE, 1, 0);
    // SAFETY: messages to our own controls.
    let selected = unsafe {
        use windows::Win32::UI::Controls::LVM_GETSELECTEDCOUNT;
        if let Ok(filter) = GetDlgItem(Some(hwnd), 200) {
            let _ = SetWindowTextW(filter, PCWSTR([0u16].as_ptr()));
        }
        std::thread::sleep(Duration::from_millis(800));
        let apps = item(203);
        for row in 0..3usize {
            let sel = LVITEMW { stateMask: LVIS_SELECTED, state: LVIS_SELECTED, ..Default::default() };
            SendMessageW(apps, LVM_SETITEMSTATE, Some(WPARAM(row)), Some(LPARAM(&sel as *const _ as isize)));
        }
        SendMessageW(apps, LVM_GETSELECTEDCOUNT, None, None).0
    };
    let reply = std::thread::spawn(|| answer_own_dialog(2, 10)); // IDCANCEL closes an OK-only box
    post(hwnd, WM_COMMAND, 210, 0);
    let text = reply.join().unwrap().unwrap_or_default();
    std::thread::sleep(Duration::from_secs(1)); // let the box close before the next one
    check("isolated: Uninstall with 3 selected runs nothing", selected == 3 && text.starts_with("Vendor uninstallers are disabled"), format!("{selected} selected | {}", text.lines().next().unwrap_or("")));

    // The isolation switch: off (answering Yes to the question), then on again.
    let title = || {
        let mut buf = [0u16; 512];
        // SAFETY: our own window; the buffer outlives the call.
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
        String::from_utf16_lossy(&buf[..n])
    };
    let file = || std::fs::read_to_string(config).unwrap_or_default();
    let switch = item(32);
    let answered = std::thread::spawn(|| answer_own_dialog(6, 10));
    post(hwnd, WM_COMMAND, 32, switch.0 as isize);
    let asked = answered.join().unwrap().unwrap_or_else(|| "no question".into());
    std::thread::sleep(Duration::from_secs(3));
    check("switch off: whole computer", title().ends_with("whole computer") && file().contains("isolation = off"), format!("asked {:?} | {} | {:?}", asked.lines().next().unwrap_or(""), title(), file().lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>()));
    snapshot(hwnd, &PathBuf::from(std::env::args().nth(1).unwrap()).join("8-isolation-off.png"));
    post(hwnd, WM_COMMAND, 32, switch.0 as isize);
    std::thread::sleep(Duration::from_secs(3));
    let folder_line = format!("folder = {}", scope_dir.display());
    check("switch on: back to the same folder", title().contains("isolated to") && file().contains("isolation = on") && file().contains(&folder_line), format!("{} | {:?}", title(), file().lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>()));
    out
}

/// Waits for this process's own message box (never another program's), presses `button`
/// (1 OK, 6 Yes) and returns the box's text.
fn answer_own_dialog(button: usize, seconds: u64) -> Option<String> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowTextW, GetWindowThreadProcessId, WM_COMMAND};
    for _ in 0..seconds * 10 {
        std::thread::sleep(Duration::from_millis(100));
        let mut after = None;
        // SAFETY: enumerating top-level dialogs, reading their process and label, pressing a button of ours.
        unsafe {
            while let Ok(d) = FindWindowExW(None, after, windows::core::w!("#32770"), PCWSTR::null()) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(d, Some(&mut pid));
                if pid == std::process::id() {
                    let mut buf = [0u16; 4096];
                    let n = GetDlgItem(Some(d), 0xFFFF).map_or(0, |label| GetWindowTextW(label, &mut buf)) as usize;
                    let _ = PostMessageW(Some(d), WM_COMMAND, WPARAM(button), LPARAM(0));
                    return Some(String::from_utf16_lossy(&buf[..n]));
                }
                after = Some(d);
            }
        }
    }
    None
}
