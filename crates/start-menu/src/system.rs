//! What the menu reads from and asks of Windows: the application list, icons, the user's
//! folders and picture, starting things, the Run dialog, power actions, and starting with
//! Windows. Everything runs as the signed-in user; nothing here needs or uses elevation.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Recent,
    IEnumShellItems, IShellDispatch, IShellItem, IShellItemImageFactory, KF_FLAG_DEFAULT, SEE_MASK_FLAG_LOG_USAGE, SEE_MASK_NOASYNC,
    SHCreateItemFromParsingName, SHELLEXECUTEINFOW, SHGetKnownFolderItem, SHGetKnownFolderPath, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, Shell, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
use wm_windows_api::registry::{self, Root, View};

use crate::catalog::Program;
use crate::model::Folders;
use crate::userassist::{self, Usage};

pub use wm_windows_api::shell::ComApartment;

fn take_pwstr(p: PWSTR) -> String {
    // SAFETY: a shell-allocated, NUL-terminated string, freed here exactly once.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0.cast()));
        s
    }
}

fn known(id: &GUID) -> Option<PathBuf> {
    // SAFETY: valid folder id; the returned string is freed by take_pwstr.
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok().map(|p| PathBuf::from(take_pwstr(p)))
}

/// Every application Windows lists in its Applications folder (desktop programs and Store
/// apps), by name. Needs COM on the calling thread.
pub fn programs() -> Vec<Program> {
    let mut out = Vec::new();
    // SAFETY: COM calls on interfaces the shell returned; strings are freed by take_pwstr.
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) else { return out };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        loop {
            let mut batch: [Option<IShellItem>; 32] = Default::default();
            let mut fetched = 0u32;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            for item in batch.iter().take(fetched as usize).flatten() {
                let (Ok(name), Ok(id)) = (item.GetDisplayName(SIGDN_NORMALDISPLAY), item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)) else {
                    continue;
                };
                let (name, app_id) = (take_pwstr(name), take_pwstr(id));
                // Help files, uninstallers and web links that installers drop in the Start menu.
                let lower = app_id.to_lowercase();
                if name.is_empty() || app_id.is_empty() || lower.starts_with("http") || lower.ends_with(".chm") || lower.ends_with(".txt") {
                    continue;
                }
                out.push(Program { name, app_id });
            }
        }
    }
    out.sort_by_cached_key(|p| p.name.to_lowercase());
    out
}

/// The Start Menu program folders: the current user's, then all users'.
pub fn start_menu_roots() -> Vec<PathBuf> {
    use wm_windows_api::known_folders::{KnownFolder, known_folder};
    [KnownFolder::Programs, KnownFolder::CommonPrograms].into_iter().filter_map(|f| known_folder(f).ok()).collect()
}

/// What Windows recorded about programs the user started (see [`userassist`]).
pub fn windows_usage() -> Vec<Usage> {
    let path = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist\{}\Count", userassist::PROGRAMS_GUID);
    let Ok(Some(key)) = registry::open(Root::CurrentUser, &path, View::Native) else { return Vec::new() };
    key.values().unwrap_or_default().iter().filter_map(|v| userassist::decode(&v.name, &v.data)).collect()
}

/// The folders on the right, and Windows Manager if it is installed beside this program.
pub fn folders() -> Folders {
    let windows_manager = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("windows-manager.exe"))).filter(|p| p.is_file());
    Folders {
        documents: known(&FOLDERID_Documents),
        pictures: known(&FOLDERID_Pictures),
        music: known(&FOLDERID_Music),
        downloads: known(&FOLDERID_Downloads),
        windows_manager,
    }
}

/// Recently used documents and folders, newest first: (name, shortcut path).
pub fn recent_items(limit: usize) -> Vec<(String, String)> {
    let Some(dir) = known(&FOLDERID_Recent) else { return Vec::new() };
    let Ok(read) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut items: Vec<(std::time::SystemTime, String, String)> = read
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?;
            let path = e.path();
            Some((modified, path.file_stem()?.to_string_lossy().into_owned(), path.to_string_lossy().into_owned()))
        })
        .collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.0));
    items.into_iter().take(limit).map(|(_, n, p)| (n, p)).collect()
}

/// The user's name as Windows shows it (full name if set, else the account name).
pub fn user_name() -> String {
    use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameDisplay};
    let mut buf = vec![0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer is writable for `len` characters.
    if unsafe { GetUserNameExW(NameDisplay, Some(PWSTR(buf.as_mut_ptr())), &mut len) } != 0 && len > 0 {
        return String::from_utf16_lossy(&buf[..len as usize]);
    }
    std::env::var("USERNAME").unwrap_or_else(|_| "User".into())
}

/// The account picture Windows shows on the Start menu, if there is one.
pub fn user_picture() -> Option<PathBuf> {
    let sid = wm_windows_api::token::current_user_sid().ok()?;
    let key = registry::open(Root::LocalMachine, &format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\AccountPicture\Users\{sid}"), View::Native)
        .ok()??;
    ["Image96", "Image64", "Image192", "Image208", "Image240", "Image448"]
        .iter()
        .find_map(|n| key.value(n).ok().flatten().and_then(|v| v.as_text()).map(PathBuf::from).filter(|p| p.is_file()))
}

/// Image pixels: premultiplied BGRA, top row first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Premultiplies straight alpha in place unless the pixels already are premultiplied (no
/// colour channel above its alpha).
pub fn premultiply_if_straight(data: &mut [u8]) {
    let straight = data.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in data.chunks_exact_mut(4) {
            let a = u32::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
}

/// The shell's icon for a target (path, `shell:AppsFolder\…`, `shell:::{…}`), `size` pixels
/// square. Needs COM on the calling thread.
pub fn icon(target: &str, size: u32) -> Option<Pixels> {
    // SAFETY: COM calls on interfaces the shell returned; the bitmap is deleted below.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()?;
        let factory: IShellItemImageFactory = windows::core::Interface::cast(&item).ok()?;
        let bitmap = factory.GetImage(SIZE { cx: size as i32, cy: size as i32 }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let pixels = bitmap_pixels(bitmap);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        pixels
    }
}

/// Reads a 32-bit bitmap's pixels.
///
/// # Safety
/// `bitmap` must be a valid bitmap handle not selected into a device context.
unsafe fn bitmap_pixels(bitmap: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<Pixels> {
    // SAFETY: per the function contract; out-structures are correctly sized.
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(bitmap.0), size_of::<BITMAP>() as i32, Some((&raw mut bm).cast())) == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth as u32, bm.bmHeight.unsigned_abs());
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut data = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, bitmap, 0, h, Some(data.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines == 0 {
            return None;
        }
        // A bitmap without any alpha is opaque.
        if data.chunks_exact(4).all(|p| p[3] == 0) {
            for p in data.chunks_exact_mut(4) {
                p[3] = 255;
            }
        } else {
            premultiply_if_straight(&mut data);
        }
        Some(Pixels { width: w, height: h, data })
    }
}

/// Decodes an image file (the account picture) to `size`×`size` premultiplied pixels.
pub fn image_file(path: &Path, size: u32) -> Option<Pixels> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
        WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::Foundation::GENERIC_READ;
    // SAFETY: COM calls on WIC objects; the pixel buffer is sized for the request.
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = wic.CreateDecoderFromFilename(&HSTRING::from(path.to_string_lossy().as_ref()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, size, size, WICBitmapInterpolationModeFant).ok()?;
        let converter = wic.CreateFormatConverter().ok()?;
        converter.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut).ok()?;
        let mut data = vec![0u8; (size * size * 4) as usize];
        converter.CopyPixels(std::ptr::null(), size * 4, &mut data).ok()?;
        Some(Pixels { width: size, height: size, data })
    }
}

/// Starts or opens a target as the user, or as administrator (Windows asks first). Starts are
/// recorded by Windows like starts from its own Start menu.
pub fn launch(target: &str, as_administrator: bool) -> Result<(), String> {
    let file = HSTRING::from(target);
    let verb = HSTRING::from(if as_administrator { "runas" } else { "open" });
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_LOG_USAGE,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // Shell folders and apps have no "runas"; let the shell pick their default verb.
    if !as_administrator {
        info.lpVerb = PCWSTR::null();
    }
    // SAFETY: the strings outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| e.message())
}

/// Opens Explorer at a file and selects it.
pub fn open_location(path: &str) -> Result<(), String> {
    wm_windows_api::shell::open_containing_folder(Path::new(path)).map_err(|e| e.to_string())
}

/// Windows' own Run dialog.
pub fn run_dialog() -> Result<(), String> {
    // SAFETY: COM call on the shell's automation object.
    unsafe {
        let shell: IShellDispatch = CoCreateInstance(&Shell, None, CLSCTX_INPROC_SERVER).map_err(|e| e.message())?;
        shell.FileRun().map_err(|e| e.message())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Lock,
    SignOut,
    Sleep,
    Restart,
    ShutDown,
}

impl Power {
    pub const ALL: [Self; 5] = [Self::Lock, Self::SignOut, Self::Sleep, Self::Restart, Self::ShutDown];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Lock => "Lock",
            Self::SignOut => "Sign out",
            Self::Sleep => "Sleep",
            Self::Restart => "Restart",
            Self::ShutDown => "Shut down",
        }
    }
}

/// Does what the power menu offers, with Windows' own functions. Called only for the user's click.
pub fn power(action: Power) -> Result<(), String> {
    use windows::Win32::System::Shutdown::{
        EWX_LOGOFF, ExitWindowsEx, InitiateShutdownW, LockWorkStation, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_OTHER, SHUTDOWN_HYBRID,
        SHUTDOWN_POWEROFF, SHUTDOWN_RESTART,
    };
    let reason = SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
    // SAFETY: plain calls; strings are null.
    unsafe {
        match action {
            Power::Lock => LockWorkStation().map_err(|e| e.message()),
            Power::SignOut => ExitWindowsEx(EWX_LOGOFF, reason).map_err(|e| e.message()),
            Power::Sleep => {
                if windows::Win32::System::Power::SetSuspendState(0, 0, 0) != 0 {
                    Ok(())
                } else {
                    Err(windows::core::Error::from_thread().message())
                }
            }
            Power::Restart | Power::ShutDown => {
                use wm_windows_api::privilege::{Privilege, PrivilegeGuard};
                let _privilege = PrivilegeGuard::enable(Privilege::Shutdown).map_err(|e| e.to_string())?;
                // Shut down like Windows' Start menu: with fast startup (hybrid) where enabled.
                let flags = if action == Power::Restart { SHUTDOWN_RESTART } else { SHUTDOWN_POWEROFF | SHUTDOWN_HYBRID };
                match InitiateShutdownW(PCWSTR::null(), PCWSTR::null(), 0, flags, reason) {
                    0 => Ok(()),
                    code => Err(windows::core::Error::from(windows::Win32::Foundation::WIN32_ERROR(code)).message()),
                }
            }
        }
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "WindowsManagerStartMenu";

/// Starts the menu when this user signs in (the user's own Run key; no administrator rights).
pub fn install(exe: &Path) -> Result<(), String> {
    let key = registry::create(Root::CurrentUser, RUN_KEY, View::Native).map_err(|e| e.to_string())?;
    key.set_value(&registry::Value::string(RUN_VALUE, &format!("\"{}\"", exe.display()))).map_err(|e| e.to_string())
}

pub fn uninstall() -> Result<bool, String> {
    match registry::open_writable(Root::CurrentUser, RUN_KEY, View::Native).map_err(|e| e.to_string())? {
        Some(key) => key.delete_value(RUN_VALUE).map_err(|e| e.to_string()),
        None => Ok(false),
    }
}

/// The Windows Manager application kept beside this program, if it is there.
pub fn manager_beside(exe: &Path) -> Option<PathBuf> {
    let manager = exe.parent()?.join(MANAGER_EXE);
    manager.is_file().then_some(manager)
}

const MANAGER_EXE: &str = "windows-manager.exe";
const MANAGER_SHORTCUT: &str = "Windows Manager.lnk";

/// The user's Start menu shortcut to Windows Manager.
pub fn manager_shortcut() -> Result<PathBuf, String> {
    use wm_windows_api::known_folders::{KnownFolder, known_folder};
    known_folder(KnownFolder::Programs).map(|p| p.join(MANAGER_SHORTCUT)).map_err(|e| e.to_string())
}

/// Puts Windows Manager in the user's Start menu programs. Returns the shortcut made, or `None`
/// when the application is not beside this program.
pub fn add_manager_shortcut(exe: &Path) -> Result<Option<PathBuf>, String> {
    let Some(manager) = manager_beside(exe) else { return Ok(None) };
    let lnk = manager_shortcut()?;
    let _com = ComApartment::initialise().map_err(|e| e.to_string())?;
    wm_windows_api::shell::create_shortcut(&lnk, &manager, "", manager.parent(), "Search, disk space, applications and removal")
        .map_err(|e| e.to_string())?;
    Ok(Some(lnk))
}

/// Takes the shortcut made by [`add_manager_shortcut`] away again.
pub fn remove_manager_shortcut() -> Result<bool, String> {
    let lnk = manager_shortcut()?;
    match std::fs::remove_file(&lnk) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", lnk.display())),
    }
}

const SERVICE_EXE: &str = "windows-manager-svc.exe";

/// Windows Manager's indexing service program kept beside this program, if it is there.
pub fn service_beside(exe: &Path) -> Option<PathBuf> {
    let svc = exe.parent()?.join(SERVICE_EXE);
    svc.is_file().then_some(svc)
}

/// Runs a program as administrator without a window, after Windows asks the user, and waits up
/// to two minutes for it. Returns its exit code, or `None` when the user said no.
pub fn run_as_administrator_and_wait(exe: &Path, arguments: &str) -> Result<Option<u32>, String> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::SEE_MASK_NOCLOSEPROCESS;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let (file, args, verb) = (HSTRING::from(exe.to_string_lossy().as_ref()), HSTRING::from(arguments), HSTRING::from("runas"));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; the process handle is closed below.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return if e.code() == ERROR_CANCELLED.to_hresult() { Ok(None) } else { Err(e.message()) };
        }
        let process = info.hProcess;
        if process.is_invalid() {
            return Err("Windows started no process to wait for".into());
        }
        let waited = WaitForSingleObject(process, 120_000);
        let mut code = 0u32;
        let got = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        if waited != WAIT_OBJECT_0 {
            return Err("it did not finish within two minutes".into());
        }
        got.map_err(|e| e.message())?;
        Ok(Some(code))
    }
}

/// Whether Windows Manager's indexing service runs: `None` when it is not installed.
pub fn service_running() -> Option<bool> {
    wm_windows_api::service::is_running("WindowsManagerEngine").ok().flatten()
}

/// Whether this process runs elevated (it must not: everything it starts would be too).
pub fn elevated() -> bool {
    wm_windows_api::token::Token::current_process().and_then(|t| t.is_elevated()).unwrap_or(true)
}

/// Whether `window` belongs to a program running as administrator. Keys this program sends do
/// not reach such a window, and the menu cannot take the keyboard from it. A program whose
/// token may not be read is taken to be one (only higher-integrity programs refuse that).
pub fn window_is_elevated(window: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    // SAFETY: plain query; `pid` lives for the call.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    wm_windows_api::token::Token::of_process(pid).map_or(true, |t| t.is_elevated().unwrap_or(false))
}

/// Windows' light/dark choice for apps, and the accent colour (r, g, b).
pub fn theme() -> (bool, (u8, u8, u8)) {
    let dword = |path: &str, name: &str| {
        registry::open(Root::CurrentUser, path, View::Native).ok().flatten().and_then(|k| k.value(name).ok().flatten()).and_then(|v| {
            (v.data.len() >= 4).then(|| u32::from_le_bytes([v.data[0], v.data[1], v.data[2], v.data[3]]))
        })
    };
    let dark = dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme") == Some(0);
    // AccentColor is 0xAABBGGRR.
    let accent = dword(r"Software\Microsoft\Windows\DWM", "AccentColor").map_or((0, 103, 192), |c| ((c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8));
    (dark, accent)
}

thread_local! {
    /// Windows' own context menu while it is open, for the messages its submenus need.
    static SHELL_MENU: std::cell::RefCell<Option<windows::Win32::UI::Shell::IContextMenu>> = const { std::cell::RefCell::new(None) };
}

/// Shows Windows' own context menu (Explorer's: Open, Send to, Properties…) for a folder, given
/// as a path or a shell name, at `at` in screen pixels, and carries out the chosen command.
/// Returns whether a command was chosen. Holding Shift adds the extended commands, as in Explorer.
pub fn shell_menu(owner: HWND, target: &str, at: windows::Win32::Foundation::POINT) -> Result<bool, String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, IShellFolder, SHBindToParent,
        SHParseDisplayName,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx};
    /// The verb fields hold a command number, and the Unicode ones are filled.
    const CMIC_MASK_UNICODE: u32 = 0x4000;
    const FIRST: u32 = 1;
    struct Pidl(*mut ITEMIDLIST);
    impl Drop for Pidl {
        fn drop(&mut self) {
            // SAFETY: the ID list was allocated by SHParseDisplayName.
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) };
        }
    }
    // SAFETY: COM and menu calls on objects created and released here; the menu is destroyed
    // and the open-menu record cleared before returning.
    unsafe {
        let mut raw = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(target), None, &mut raw, 0, None).map_err(|e| e.message())?;
        let pidl = Pidl(raw);
        let mut child = std::ptr::null_mut();
        let parent: IShellFolder = SHBindToParent(pidl.0, Some(&mut child)).map_err(|e| e.message())?;
        let menu: IContextMenu = parent.GetUIObjectOf(owner, &[child as *const ITEMIDLIST], None).map_err(|e| e.message())?;
        let popup = CreatePopupMenu().map_err(|e| e.message())?;
        let extended = if GetKeyState(i32::from(VK_SHIFT.0)) < 0 { CMF_EXTENDEDVERBS } else { 0 };
        let added = menu.QueryContextMenu(popup, 0, FIRST, 0x7FFF, CMF_NORMAL | extended);
        if added.is_err() {
            let _ = DestroyMenu(popup);
            return Err(windows::core::Error::from(added).message());
        }
        SHELL_MENU.with(|m| *m.borrow_mut() = Some(menu.clone()));
        let chosen = TrackPopupMenuEx(popup, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.x, at.y, owner, None).0;
        SHELL_MENU.with(|m| *m.borrow_mut() = None);
        let _ = DestroyMenu(popup);
        if chosen < FIRST as i32 {
            return Ok(false);
        }
        let verb = (chosen as u32 - FIRST) as usize;
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd: owner,
            lpVerb: windows::core::PCSTR(verb as *const u8),
            lpVerbW: PCWSTR(verb as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: at,
            ..Default::default()
        };
        menu.InvokeCommand((&raw const info).cast::<CMINVOKECOMMANDINFO>()).map_err(|e| e.message())?;
        Ok(true)
    }
}

/// Passes the messages that fill Windows' context menu's submenus (Send to, Open with…) on to
/// it while it is open. `None` when it is not open or does not handle the message.
pub fn shell_menu_message(msg: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    use windows::Win32::UI::Shell::{IContextMenu2, IContextMenu3};
    use windows::Win32::UI::WindowsAndMessaging::{WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR};
    use windows::core::Interface;
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    let menu = SHELL_MENU.with(|m| m.borrow().clone())?;
    // SAFETY: forwarding a window message to the open menu's handler, as documented.
    unsafe {
        if let Ok(m3) = menu.cast::<IContextMenu3>() {
            let mut result = LRESULT(0);
            return m3.HandleMenuMsg2(msg, w, l, Some(&mut result)).ok().map(|()| result);
        }
        if let Ok(m2) = menu.cast::<IContextMenu2>() {
            return m2.HandleMenuMsg(msg, w, l).ok().map(|()| LRESULT(if msg == WM_INITMENUPOPUP { 0 } else { 1 }));
        }
    }
    None
}

/// The frame messages of a frameless window (its client area is the whole window; DWM draws
/// its border, shadow and backdrop); `None` for other messages. `default` is Windows' own
/// handling (`DefWindowProcW` for the window).
///
/// * The size question is answered "no frame" in both of its forms, also the one asked at
///   creation, so the window never has a frame its drawing does not cover.
/// * Activation keeps Windows' handling but without repainting the frame: for a window with a
///   sizing frame (needed for the shadow and backdrop) Windows would paint a white band over
///   its edge, left there until the window next drew itself.
pub fn frameless(msg: u32, w: WPARAM, mut default: impl FnMut(u32, WPARAM, LPARAM) -> LRESULT) -> Option<LRESULT> {
    use windows::Win32::UI::WindowsAndMessaging::{WM_NCACTIVATE, WM_NCCALCSIZE};
    match msg {
        WM_NCCALCSIZE => Some(LRESULT(0)),
        WM_NCACTIVATE => Some(default(msg, w, LPARAM(-1))),
        _ => None,
    }
}

/// Whether DWM keeps the window out of sight (cloaked): it is still composed, but not seen.
pub fn cloaked(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut value = 0u32;
    // SAFETY: reading a 4-byte attribute into a local.
    let read = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut value).cast(), 4) };
    read.is_ok() && value != 0
}

/// Shows a window so that it is never seen before it is drawn: it is cloaked (DWM composes it
/// but keeps it out of sight), shown by `show`, drawn by `draw`, then uncloaked, so its first
/// visible frame is complete instead of an empty backdrop or what it showed last time.
pub fn show_drawn(hwnd: HWND, show: impl FnOnce(), draw: impl FnOnce()) {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    let cloak = |on: bool| {
        let value: i32 = on.into();
        // SAFETY: valid window; the value lives for the call. If cloaking is refused, the
        // window is simply shown as before.
        let _ = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, (&raw const value).cast(), 4) };
    };
    cloak(true);
    show();
    draw();
    cloak(false);
}

/// A window handle that may cross threads (only ever used to post messages).
#[derive(Debug, Clone, Copy)]
pub struct WindowHandle(pub isize);

impl WindowHandle {
    pub fn hwnd(self) -> HWND {
        HWND(self.0 as *mut core::ffi::c_void)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_window_and_this_programs_own_windows_are_not_administrators() {
        assert!(!window_is_elevated(HWND::default()));
        // The console or desktop window of a test run is not elevated in a normal test run;
        // either way the answer must come back at once without failing.
        // SAFETY: plain query.
        let desktop = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
        let _ = window_is_elevated(desktop);
    }

    #[test]
    fn the_manager_is_found_only_beside_this_program() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("windows-manager-start.exe");
        assert_eq!(manager_beside(&exe), None);
        std::fs::create_dir(dir.path().join(MANAGER_EXE)).unwrap();
        assert_eq!(manager_beside(&exe), None, "a folder of that name is not the program");
        std::fs::remove_dir(dir.path().join(MANAGER_EXE)).unwrap();
        std::fs::write(dir.path().join(MANAGER_EXE), b"MZ").unwrap();
        assert_eq!(manager_beside(&exe), Some(dir.path().join(MANAGER_EXE)));
        assert_eq!(service_beside(&exe), None);
        std::fs::write(dir.path().join(SERVICE_EXE), b"MZ").unwrap();
        assert_eq!(service_beside(&exe), Some(dir.path().join(SERVICE_EXE)));
        assert!(manager_shortcut().unwrap().ends_with(r"Start Menu\Programs\Windows Manager.lnk"));
    }

    #[test]
    fn a_frameless_window_has_no_frame_and_activation_does_not_paint_one() {
        use windows::Win32::UI::WindowsAndMessaging::{WM_NCACTIVATE, WM_NCCALCSIZE, WM_PAINT};
        let forwarded = std::cell::Cell::new(None);
        let forward = |m: u32, w: WPARAM, l: LPARAM| {
            forwarded.set(Some((m, w.0, l.0)));
            LRESULT(1)
        };
        // Both forms of the size question, at creation (FALSE) and later (TRUE): all client.
        assert_eq!(frameless(WM_NCCALCSIZE, WPARAM(0), forward), Some(LRESULT(0)));
        assert_eq!(frameless(WM_NCCALCSIZE, WPARAM(1), forward), Some(LRESULT(0)));
        assert_eq!(forwarded.get(), None);
        // Activation keeps Windows' handling but without its frame painting (lParam -1), which
        // would draw a white band over the menu's edge until the menu next drew itself.
        assert_eq!(frameless(WM_NCACTIVATE, WPARAM(1), forward), Some(LRESULT(1)));
        assert_eq!(forwarded.get(), Some((WM_NCACTIVATE, 1, -1)));
        assert_eq!(frameless(WM_PAINT, WPARAM(0), forward), None);
    }

    #[test]
    fn straight_alpha_is_premultiplied_once() {
        let mut straight = vec![200, 100, 50, 128, 0, 0, 0, 0];
        premultiply_if_straight(&mut straight);
        assert_eq!(straight, [100, 50, 25, 128, 0, 0, 0, 0]);
        let mut already = straight.clone();
        premultiply_if_straight(&mut already);
        assert_eq!(already, straight);
    }
}
