//! Process, lock, service and installer-engine operations used by removal. Every call here is
//! a narrow native API; callers decide whether an operation is allowed (scope, mode, approval).

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, HLOCAL, LocalFree, WIN32_ERROR};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, ACL,
};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources, RmShutdown, RmStartSession,
    RmCritical, RmService,
};
use windows::Win32::System::Threading::{
    IsProcessCritical, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::{Context, OsError, handle, wide};

/// A running process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    /// Full image path when this process may query it.
    pub image: Option<PathBuf>,
}

/// Lists running processes (Tool Help snapshot).
pub fn processes() -> Result<Vec<ProcessInfo>, OsError> {
    // SAFETY: snapshot handle wrapped immediately; entries are plain structs.
    unsafe {
        let snap = handle::owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).context("CreateToolhelp32Snapshot")?);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut out = Vec::new();
        let mut more = Process32FirstW(handle::raw(&snap), &mut entry).is_ok();
        while more {
            let name_end = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            out.push(ProcessInfo {
                pid: entry.th32ProcessID,
                parent_pid: entry.th32ParentProcessID,
                name: String::from_utf16_lossy(&entry.szExeFile[..name_end]),
                image: image_path(entry.th32ProcessID),
            });
            more = Process32NextW(handle::raw(&snap), &mut entry).is_ok();
        }
        Ok(out)
    }
}

/// A process's full image path, if it can be queried.
pub fn image_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 || pid == 4 {
        return None;
    }
    // SAFETY: query-only open; buffer sized as passed.
    unsafe {
        let h = handle::owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(handle::raw(&h), PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// Whether Windows marks the process critical (terminating it would stop the system).
/// Unqueryable processes are treated as critical.
pub fn is_critical(pid: u32) -> bool {
    // SAFETY: query-only open; out parameter valid.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true };
        let h = handle::owned(h);
        let mut critical = BOOL(1);
        IsProcessCritical(handle::raw(&h), &mut critical).is_err() || critical.as_bool()
    }
}

/// Terminates a process. Callers must have checked eligibility (non-critical, application
/// owned, Force mode, approved) — this function refuses only critical processes itself.
pub fn terminate(pid: u32) -> Result<(), OsError> {
    if pid <= 4 || pid == std::process::id() || is_critical(pid) {
        return Err(OsError::from_code("TerminateProcess(refused: system or critical process)", 5));
    }
    // SAFETY: handle wrapped; terminate only this process.
    unsafe {
        let h = handle::owned(OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid).context("OpenProcess")?);
        TerminateProcess(handle::raw(&h), 1).context("TerminateProcess")?;
        let _ = windows::Win32::System::Threading::WaitForSingleObject(handle::raw(&h), 5000);
    }
    Ok(())
}

/// Something holding a file open, as reported by Restart Manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locker {
    pub pid: u32,
    pub name: String,
    pub service: Option<String>,
    pub critical: bool,
    pub restartable: bool,
}

struct RmSession(u32);

impl Drop for RmSession {
    fn drop(&mut self) {
        // SAFETY: session started by RmStartSession.
        unsafe {
            let _ = RmEndSession(self.0);
        }
    }
}

fn rm_session(paths: &[&Path]) -> Result<RmSession, OsError> {
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: out parameters valid.
    let r = unsafe { RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) };
    if r != ERROR_SUCCESS {
        return Err(OsError::from_win32("RmStartSession", r));
    }
    let s = RmSession(session);
    let names: Vec<wide::WideZ> = paths.iter().map(|p| wide::WideZ::new(p.as_os_str())).collect();
    let ptrs: Vec<PCWSTR> = names.iter().map(wide::WideZ::as_pcwstr).collect();
    // SAFETY: the name array and strings outlive the call.
    let r = unsafe { RmRegisterResources(s.0, Some(&ptrs), None, None) };
    if r != ERROR_SUCCESS {
        return Err(OsError::from_win32("RmRegisterResources", r));
    }
    Ok(s)
}

/// Which applications and services hold the files open.
pub fn lockers(paths: &[&Path]) -> Result<Vec<Locker>, OsError> {
    let s = rm_session(paths)?;
    let mut needed = 0u32;
    let mut count;
    let mut reasons = 0u32;
    let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
    loop {
        count = infos.len() as u32;
        // SAFETY: infos has `count` elements.
        let r = unsafe {
            RmGetList(s.0, &mut needed, &mut count, if infos.is_empty() { None } else { Some(infos.as_mut_ptr()) }, &mut reasons)
        };
        if r == ERROR_MORE_DATA {
            infos.resize(needed as usize + 4, RM_PROCESS_INFO::default());
            continue;
        }
        if r != ERROR_SUCCESS {
            return Err(OsError::from_win32("RmGetList", r));
        }
        break;
    }
    Ok(infos
        .iter()
        .take(count as usize)
        .map(|i| {
            let s = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]);
            Locker {
                pid: i.Process.dwProcessId,
                name: s(&i.strAppName),
                service: (i.ApplicationType == RmService).then(|| s(&i.strServiceShortName)),
                critical: i.ApplicationType == RmCritical,
                restartable: i.bRestartable.as_bool(),
            }
        })
        .collect())
}

/// Asks the applications holding the files to close (graceful; no forced shutdown).
pub fn request_graceful_shutdown(paths: &[&Path]) -> Result<(), OsError> {
    let s = rm_session(paths)?;
    // SAFETY: valid session; flags 0 = graceful only.
    let r = unsafe { RmShutdown(s.0, 0, None) };
    if r == ERROR_SUCCESS { Ok(()) } else { Err(OsError::from_win32("RmShutdown", r)) }
}

/// Schedules a file or empty directory for deletion at the next restart (administrators only).
pub fn delete_on_restart(path: &Path) -> Result<(), OsError> {
    let p = wide::WideZ::new(crate::fs::verbatim(path).as_os_str());
    // SAFETY: NUL-terminated path; null destination means delete.
    unsafe { MoveFileExW(p.as_pcwstr(), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT) }.context("MoveFileExW(delay until reboot)")
}

/// The owner and DACL of a file or folder in SDDL, for restoring later.
pub fn security_sddl(path: &Path) -> Result<String, OsError> {
    let p = wide::WideZ::new(path.as_os_str());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: out descriptor LocalAlloc-ed and freed below.
    unsafe {
        let r = GetNamedSecurityInfoW(
            p.as_pcwstr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut sd,
        );
        if r != ERROR_SUCCESS {
            return Err(OsError::from_win32("GetNamedSecurityInfoW", r));
        }
        let mut text = PWSTR::null();
        let conv = ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut text,
            None,
        );
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        conv.context("ConvertSecurityDescriptorToStringSecurityDescriptorW")?;
        let s = crate::wide::from_pwstr(text);
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(s)
    }
}

/// Applies the owner and DACL from SDDL (used to take ownership and to restore it). Requires
/// SeTakeOwnership/SeRestore privileges to be enabled by the caller where needed.
pub fn set_security_sddl(path: &Path, sddl: &str) -> Result<(), OsError> {
    let p = wide::WideZ::new(path.as_os_str());
    let s = wide::WideZ::new(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: descriptor LocalAlloc-ed and freed below; owner/DACL pointers point into it.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(s.as_pcwstr(), SDDL_REVISION_1, &mut sd, None)
            .context("ConvertStringSecurityDescriptorToSecurityDescriptorW")?;
        let mut owner = PSID::default();
        let mut defaulted = BOOL(0);
        let _ = GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted);
        let mut present = BOOL(0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let _ = GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted);
        let mut info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        if !owner.is_invalid() {
            info |= OWNER_SECURITY_INFORMATION;
        }
        let r: WIN32_ERROR = SetNamedSecurityInfoW(
            p.as_pcwstr(),
            SE_FILE_OBJECT,
            info,
            (!owner.is_invalid()).then_some(owner),
            None,
            (present.as_bool() && !dacl.is_null()).then_some(dacl as *const ACL),
            None,
        );
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        if r != ERROR_SUCCESS {
            return Err(OsError::from_win32("SetNamedSecurityInfoW", r));
        }
    }
    Ok(())
}

/// Removes a Windows Installer product through the installer API (not msiexec.exe), with the
/// installer's full interactive UI unless `quiet`. Returns the installer's result code
/// (0 success, 3010 restart required, 1602 cancelled by the user).
pub fn msi_uninstall(product_code: &str, quiet: bool) -> u32 {
    use windows::Win32::System::ApplicationInstallationAndServicing::{
        INSTALLLEVEL_DEFAULT, INSTALLSTATE_ABSENT, INSTALLUILEVEL_BASIC, INSTALLUILEVEL_FULL, MsiConfigureProductExW,
        MsiSetInternalUI,
    };
    let code = wide::WideZ::new(product_code);
    // SAFETY: NUL-terminated product code; no window handle.
    unsafe {
        MsiSetInternalUI(if quiet { INSTALLUILEVEL_BASIC } else { INSTALLUILEVEL_FULL }, None);
        MsiConfigureProductExW(code.as_pcwstr(), INSTALLLEVEL_DEFAULT, INSTALLSTATE_ABSENT, windows::core::w!("REBOOT=ReallySuppress"))
    }
}

/// Whether Windows Installer still reports the product as installed.
pub fn msi_is_installed(product_code: &str) -> bool {
    use windows::Win32::System::ApplicationInstallationAndServicing::{INSTALLSTATE_DEFAULT, MsiQueryProductStateW};
    let code = wide::WideZ::new(product_code);
    // SAFETY: NUL-terminated product code.
    unsafe { MsiQueryProductStateW(code.as_pcwstr()) == INSTALLSTATE_DEFAULT }
}

/// Removes an MSIX/AppX package for the current user and waits for the result.
pub fn remove_package(full_name: &str) -> Result<(), OsError> {
    use windows::Management::Deployment::PackageManager;
    crate::shell::keep_com_loaded()?;
    let manager = PackageManager::new().context("PackageManager")?;
    let op = manager.RemovePackageAsync(&windows::core::HSTRING::from(full_name)).context("RemovePackageAsync")?;
    let result = op.join().context("RemovePackageAsync result")?;
    let code = result.ExtendedErrorCode().context("ExtendedErrorCode")?;
    code.ok().context("package removal")
}

/// Whether a package (by full name) is installed for the current user.
pub fn package_installed(full_name: &str) -> bool {
    use windows::Management::Deployment::PackageManager;
    if crate::shell::keep_com_loaded().is_err() {
        return true;
    }
    PackageManager::new()
        .and_then(|m| m.FindPackageByUserSecurityIdPackageFullName(&windows::core::HSTRING::new(), &windows::core::HSTRING::from(full_name)))
        .is_ok()
}

/// An installed service (read-only listing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInfo {
    pub name: String,
    pub display_name: String,
    pub image_path: Option<String>,
    pub running: bool,
}

/// Lists Win32 services with their executable path from the registry (read-only).
pub fn services() -> Result<Vec<ServiceInfo>, OsError> {
    use crate::registry::{self, Root, View};
    let Some(root) = registry::open(Root::LocalMachine, r"SYSTEM\CurrentControlSet\Services", View::Native)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, _) in root.subkeys()? {
        let Ok(Some(k)) = registry::open(Root::LocalMachine, &format!(r"SYSTEM\CurrentControlSet\Services\{name}"), View::Native) else {
            continue;
        };
        let kind = k.value("Type").ok().flatten().and_then(|v| v.as_text()).and_then(|t| t.parse::<u32>().ok()).unwrap_or(0);
        if kind & 0x30 == 0 {
            continue; // drivers and file systems
        }
        let text = |n: &str| k.value(n).ok().flatten().and_then(|v| v.as_text());
        let running = crate::service::is_running(&name).ok().flatten().unwrap_or(false);
        out.push(ServiceInfo {
            display_name: text("DisplayName").unwrap_or_else(|| name.clone()),
            image_path: text("ImagePath").map(|p| crate::shell::expand_environment(&p)),
            name,
            running,
        });
    }
    Ok(out)
}
