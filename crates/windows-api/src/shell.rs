//! Shell integration through native COM interfaces: shortcuts, launching programs as the
//! signed-in user or elevated, opening folders and property sheets. No command interpreter or
//! external utility is involved.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, MAX_PATH};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize, IDispatch, IPersistFile, IServiceProvider, STGM_READ,
};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellLinkW, IShellWindows, SHObjectProperties,
    SHOP_FILEPATH, SHOpenFolderAndSelectItems, SHParseDisplayName, SID_STopLevelBrowser, SLGP_RAWPATH,
    SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellLink, ShellWindows,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{BSTR, HSTRING, Interface, PCWSTR, PWSTR};

use crate::{Context, OsError, handle, wide};

fn hs(s: &std::ffi::OsStr) -> HSTRING {
    use std::os::windows::ffi::OsStrExt;
    HSTRING::from_wide(&s.encode_wide().collect::<Vec<u16>>())
}

/// Initialises COM (single-threaded apartment) for the current thread while alive.
#[derive(Debug)]
pub struct ComApartment(bool);

/// Keeps COM's process-wide multithreaded apartment alive for the life of the process, so a
/// thread that ends its own apartment can never unload COM servers (such as the package
/// manager's) that another thread is still using. Idempotent.
pub fn keep_com_loaded() -> Result<(), OsError> {
    static KEPT: std::sync::OnceLock<Result<(), windows::core::Error>> = std::sync::OnceLock::new();
    KEPT.get_or_init(|| {
        // SAFETY: the cookie is intentionally never released (process lifetime).
        unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() }.map(|_| ())
    })
    .clone()
    .map_err(|e| OsError::new("CoIncrementMTAUsage", e))
}

impl ComApartment {
    pub fn initialise() -> Result<Self, OsError> {
        keep_com_loaded()?;
        // SAFETY: balanced by CoUninitialize in Drop when this call succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // RPC_E_CHANGED_MODE: the thread already has another apartment; usable, not ours to end.
        if hr.0 == 0x8001_0106_u32 as i32 {
            return Ok(Self(false));
        }
        hr.ok().context("CoInitializeEx")?;
        Ok(Self(true))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx above on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// What a `.lnk` file points to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShortcutInfo {
    pub target: Option<PathBuf>,
    pub arguments: String,
    pub working_directory: Option<PathBuf>,
    pub icon_location: Option<(PathBuf, i32)>,
    pub description: String,
}

fn buf_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Reads a shortcut without resolving (no search, no UI, no tracking-service lookups).
pub fn read_shortcut(path: &Path) -> Result<ShortcutInfo, OsError> {
    // SAFETY: COM calls on interfaces we created; buffers sized as passed.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).context("CoCreateInstance(ShellLink)")?;
        let file: IPersistFile = link.cast().context("IPersistFile")?;
        file.Load(&hs(path.as_os_str()), STGM_READ).context("IPersistFile::Load")?;
        let mut buf = vec![0u16; 32_768];
        let mut info = ShortcutInfo::default();
        if link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).is_ok() {
            let raw = buf_string(&buf);
            if !raw.is_empty() {
                info.target = Some(PathBuf::from(expand_environment(&raw)));
            }
        }
        if link.GetArguments(&mut buf).is_ok() {
            info.arguments = buf_string(&buf);
        }
        if link.GetWorkingDirectory(&mut buf).is_ok() {
            let w = buf_string(&buf);
            if !w.is_empty() {
                info.working_directory = Some(PathBuf::from(expand_environment(&w)));
            }
        }
        let mut index = 0i32;
        if link.GetIconLocation(&mut buf, &mut index).is_ok() {
            let icon = buf_string(&buf);
            if !icon.is_empty() {
                info.icon_location = Some((PathBuf::from(expand_environment(&icon)), index));
            }
        }
        if link.GetDescription(&mut buf).is_ok() {
            info.description = buf_string(&buf);
        }
        Ok(info)
    }
}

/// Creates (or overwrites) a shortcut.
pub fn create_shortcut(lnk: &Path, target: &Path, arguments: &str, working_directory: Option<&Path>, description: &str) -> Result<(), OsError> {
    // SAFETY: COM calls on interfaces we created; strings outlive the calls.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).context("CoCreateInstance(ShellLink)")?;
        link.SetPath(&hs(target.as_os_str())).context("IShellLinkW::SetPath")?;
        link.SetArguments(&HSTRING::from(arguments)).context("IShellLinkW::SetArguments")?;
        if let Some(dir) = working_directory {
            link.SetWorkingDirectory(&hs(dir.as_os_str())).context("IShellLinkW::SetWorkingDirectory")?;
        }
        link.SetDescription(&HSTRING::from(description)).context("IShellLinkW::SetDescription")?;
        let file: IPersistFile = link.cast().context("IPersistFile")?;
        file.Save(&hs(lnk.as_os_str()), true).context("IPersistFile::Save")?;
    }
    Ok(())
}

/// Expands `%VAR%` with this process's environment.
pub fn expand_environment(text: &str) -> String {
    let src = wide::WideZ::new(text);
    let mut buf = vec![0u16; 32_768];
    // SAFETY: src is NUL-terminated; buf is writable for its length.
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(src.as_pcwstr(), Some(&mut buf)) };
    if n == 0 || n as usize > buf.len() { text.to_owned() } else { buf_string(&buf) }
}

/// Starts `file` (a program, document, folder or `shell:AppsFolder\<AUMID>`) through the
/// desktop's own shell, so it runs as the signed-in user without administrator rights even
/// though Windows Manager is elevated.
pub fn launch_as_user(file: &str, arguments: &str, directory: Option<&Path>) -> Result<(), OsError> {
    // SAFETY: COM calls on interfaces obtained from the shell; VARIANT/BSTR values outlive them.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).context("ShellWindows")?;
        let mut hwnd = 0i32;
        let desktop = windows
            .FindWindowSW(&VARIANT::default(), &VARIANT::default(), SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
            .context("IShellWindows::FindWindowSW(desktop)")?;
        let provider: IServiceProvider = desktop.cast().context("IServiceProvider")?;
        let browser: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser).context("QueryService(TopLevelBrowser)")?;
        let view = browser.QueryActiveShellView().context("QueryActiveShellView")?;
        let background: IDispatch = view.GetItemObject(SVGIO_BACKGROUND).context("IShellView::GetItemObject")?;
        let folder_view: IShellFolderViewDual = background.cast().context("IShellFolderViewDual")?;
        let app: IShellDispatch2 = folder_view.Application().context("Application")?.cast().context("IShellDispatch2")?;
        let dir = directory.map(|d| VARIANT::from(BSTR::from(d.to_string_lossy().as_ref()))).unwrap_or_default();
        app.ShellExecute(
            &BSTR::from(file),
            &VARIANT::from(BSTR::from(arguments)),
            &dir,
            &VARIANT::from(BSTR::from("open")),
            &VARIANT::from(SW_SHOWNORMAL.0),
        )
        .context("IShellDispatch2::ShellExecute")?;
    }
    Ok(())
}

/// Quotes one program path for a command line.
fn quote(path: &str) -> String {
    format!("\"{}\"", path.replace('"', ""))
}

/// Starts an executable directly (no shell, no file associations) with this process's
/// (administrator) rights. Returns the process id.
pub fn launch_elevated(exe: &Path, arguments: &str, directory: Option<&Path>) -> Result<u32, OsError> {
    let app = wide::WideZ::new(exe.as_os_str());
    let mut line: Vec<u16> = format!("{} {arguments}", quote(&exe.to_string_lossy())).encode_utf16().chain([0]).collect();
    let dir = directory.map(|d| wide::WideZ::new(d.as_os_str()));
    let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: application name given explicitly (no search path ambiguity); the command line
    // buffer is writable as CreateProcessW requires; out structure valid.
    unsafe {
        CreateProcessW(
            app.as_pcwstr(),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            None,
            dir.as_ref().map_or(PCWSTR::null(), wide::WideZ::as_pcwstr),
            &startup,
            &mut info,
        )
    }
    .context("CreateProcessW")?;
    // SAFETY: CreateProcessW returned fresh handles we own.
    unsafe {
        drop(handle::owned(info.hThread));
        drop(handle::owned(info.hProcess));
    }
    Ok(info.dwProcessId)
}

/// Starts an executable directly and returns a handle to wait on (used for uninstallers).
pub fn spawn_and_wait(exe: &Path, arguments: &str, directory: Option<&Path>, timeout_ms: u32) -> Result<Option<u32>, OsError> {
    let app = wide::WideZ::new(exe.as_os_str());
    let mut line: Vec<u16> = format!("{} {arguments}", quote(&exe.to_string_lossy())).encode_utf16().chain([0]).collect();
    let dir = directory.map(|d| wide::WideZ::new(d.as_os_str()));
    let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: as in launch_elevated.
    unsafe {
        CreateProcessW(
            app.as_pcwstr(),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            None,
            dir.as_ref().map_or(PCWSTR::null(), wide::WideZ::as_pcwstr),
            &startup,
            &mut info,
        )
    }
    .context("CreateProcessW")?;
    // SAFETY: fresh handles we own.
    let (process, thread) = unsafe { (handle::owned(info.hProcess), handle::owned(info.hThread)) };
    drop(thread);
    // SAFETY: valid process handle.
    let waited = unsafe { windows::Win32::System::Threading::WaitForSingleObject(handle::raw(&process), timeout_ms) };
    if waited != windows::Win32::Foundation::WAIT_OBJECT_0 {
        return Ok(None);
    }
    let mut code = 0u32;
    // SAFETY: the process has exited.
    unsafe { windows::Win32::System::Threading::GetExitCodeProcess(handle::raw(&process), &mut code) }.context("GetExitCodeProcess")?;
    Ok(Some(code))
}

/// Opens Explorer at the item's folder with the item selected.
pub fn open_containing_folder(path: &Path) -> Result<(), OsError> {
    let name = wide::WideZ::new(path.as_os_str());
    // SAFETY: the ID list is allocated by the shell and freed with CoTaskMemFree below.
    unsafe {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(name.as_pcwstr(), None, &mut pidl, 0, None).context("SHParseDisplayName")?;
        let result = SHOpenFolderAndSelectItems(pidl, None, 0).context("SHOpenFolderAndSelectItems");
        windows::Win32::System::Com::CoTaskMemFree(Some(pidl.cast()));
        result
    }
}

/// Shows the shell's Properties dialog for a file or folder.
pub fn show_properties(owner: HWND, path: &Path) -> Result<(), OsError> {
    // SAFETY: path is NUL-terminated for the call.
    let ok = unsafe { SHObjectProperties(Some(owner), SHOP_FILEPATH, &hs(path.as_os_str()), PCWSTR::null()) };
    if ok.as_bool() { Ok(()) } else { Err(OsError::last("SHObjectProperties")) }
}

/// The 32-bit file name limit (shell APIs that still use MAX_PATH buffers).
pub const SHELL_MAX_PATH: u32 = MAX_PATH;

/// An installed MSIX/AppX package for the current user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub full_name: String,
    pub family_name: String,
    pub display_name: String,
    pub publisher: String,
    pub version: String,
    pub architecture: &'static str,
    pub install_location: Option<String>,
    pub is_framework: bool,
    pub is_system: bool,
    /// Launchable entries (AppUserModelIDs).
    pub app_ids: Vec<String>,
    pub logo: Option<String>,
}

/// Packages installed for the current user (main packages, not frameworks or resources).
pub fn current_user_packages() -> Result<Vec<Package>, OsError> {
    use windows::ApplicationModel::PackageSignatureKind;
    use windows::Management::Deployment::{PackageManager, PackageTypes};
    use windows::System::ProcessorArchitecture;
    keep_com_loaded()?;
    let manager = PackageManager::new().context("PackageManager")?;
    let packages = manager
        .FindPackagesByUserSecurityIdWithPackageTypes(&HSTRING::new(), PackageTypes::Main)
        .context("FindPackagesForUserWithPackageTypes")?;
    let mut out = Vec::new();
    for p in packages {
        let Ok(id) = p.Id() else { continue };
        let v = id.Version().unwrap_or_default();
        let architecture = match id.Architecture() {
            Ok(ProcessorArchitecture::X64) => "x64",
            Ok(ProcessorArchitecture::X86) => "x86",
            Ok(ProcessorArchitecture::Arm64) => "arm64",
            Ok(ProcessorArchitecture::Neutral) => "neutral",
            _ => "unknown",
        };
        let app_ids = p
            .GetAppListEntries()
            .map(|entries| entries.into_iter().filter_map(|e| e.AppUserModelId().ok().map(|s| s.to_string_lossy())).collect())
            .unwrap_or_default();
        out.push(Package {
            full_name: id.FullName().map(|s| s.to_string_lossy()).unwrap_or_default(),
            family_name: id.FamilyName().map(|s| s.to_string_lossy()).unwrap_or_default(),
            display_name: p.DisplayName().map(|s| s.to_string_lossy()).unwrap_or_default(),
            publisher: p.PublisherDisplayName().map(|s| s.to_string_lossy()).unwrap_or_default(),
            version: format!("{}.{}.{}.{}", v.Major, v.Minor, v.Build, v.Revision),
            architecture,
            install_location: p.InstalledPath().ok().map(|s| s.to_string_lossy()),
            is_framework: p.IsFramework().unwrap_or(false),
            is_system: matches!(p.SignatureKind(), Ok(PackageSignatureKind::System)),
            app_ids,
            logo: p.Logo().ok().and_then(|u| u.RawUri().ok()).map(|s| s.to_string_lossy()),
        });
    }
    Ok(out)
}
