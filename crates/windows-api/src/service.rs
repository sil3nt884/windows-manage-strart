//! Windows service registration and the service control dispatcher.

use std::sync::OnceLock;

use windows::Win32::Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, NO_ERROR};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, ENUM_SERVICE_TYPE,
    QUERY_SERVICE_CONFIGW, QueryServiceConfig2W, QueryServiceConfigW, SERVICE_AUTO_START, SERVICE_CHANGE_CONFIG,
    SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_DELAYED_AUTO_START_INFO, SERVICE_ERROR, SERVICE_NO_CHANGE,
    SERVICE_QUERY_CONFIG, SERVICE_START_TYPE, DeleteService, OpenSCManagerW, OpenServiceW,
    QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_ERROR_NORMAL, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP, SERVICE_STOP_PENDING,
    SERVICE_START, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
    StartServiceW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::event::Event;
use crate::{Context, OsError, wide};

struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: handle opened by this module, closed once.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager(access: u32) -> Result<Sc, OsError> {
    // SAFETY: local SCM, default database.
    Ok(Sc(unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }.context("OpenSCManagerW")?))
}

/// Registers a service running as LocalSystem that starts with Windows (see
/// [`set_automatic_start`]). `command_line` is the complete, quoted command line. Returns
/// `false` when a service of that name was already registered (it is left as it is).
pub fn install(name: &str, display: &str, command_line: &str) -> Result<bool, OsError> {
    let scm = manager(SC_MANAGER_CREATE_SERVICE)?;
    let (n, d, c) = (wide::WideZ::new(name), wide::WideZ::new(display), wide::WideZ::new(command_line));
    // SAFETY: strings are NUL-terminated; the handle is closed by Sc.
    let svc = unsafe {
        CreateServiceW(
            scm.0,
            n.as_pcwstr(),
            d.as_pcwstr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            c.as_pcwstr(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    };
    match svc {
        Ok(h) => {
            drop(Sc(h));
            Ok(true)
        }
        Err(e) if e.code() == ERROR_SERVICE_EXISTS.to_hresult() => Ok(false),
        Err(e) => Err(OsError::new("CreateServiceW", e)),
    }
}

/// Makes a service start with Windows, as a delayed automatic start: Windows starts it shortly
/// after the services needed to sign in, so it does not slow down starting the computer.
pub fn set_automatic_start(name: &str) -> Result<(), OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let n = wide::WideZ::new(name);
    // SAFETY: NUL-terminated name; handle closed by Sc.
    let svc = Sc(unsafe { OpenServiceW(scm.0, n.as_pcwstr(), SERVICE_CHANGE_CONFIG) }.context("OpenServiceW")?);
    // SAFETY: valid handle; every other setting is left unchanged.
    unsafe {
        ChangeServiceConfigW(
            svc.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            SERVICE_AUTO_START,
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .context("ChangeServiceConfigW")?;
    let delayed = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: true.into() };
    // SAFETY: valid handle; the structure lives for the call.
    unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DELAYED_AUTO_START_INFO, Some((&raw const delayed).cast())) }
        .context("ChangeServiceConfig2W")?;
    Ok(())
}

/// Opens a service to read its configuration; `None` if it is not installed.
fn open_for_query(scm: &Sc, name: &str) -> Result<Option<Sc>, OsError> {
    let n = wide::WideZ::new(name);
    // SAFETY: NUL-terminated name.
    match unsafe { OpenServiceW(scm.0, n.as_pcwstr(), SERVICE_QUERY_CONFIG) } {
        Ok(h) => Ok(Some(Sc(h))),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(e) => Err(OsError::new("OpenServiceW", e)),
    }
}

/// Reads a service's configuration and passes it to `read` while its strings are alive.
fn with_config<T>(svc: &Sc, read: impl FnOnce(&QUERY_SERVICE_CONFIGW) -> T) -> Result<T, OsError> {
    // The configuration is followed by its strings; 8 KiB holds any of them (aligned for the structure).
    let mut buffer = vec![0u64; 1024];
    let mut needed = 0u32;
    // SAFETY: valid handle; the buffer is as large as stated and aligned for the structure.
    unsafe { QueryServiceConfigW(svc.0, Some(buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>()), 8192, &mut needed) }
        .context("QueryServiceConfigW")?;
    // SAFETY: filled by the call above; its string pointers point into `buffer`, alive here.
    Ok(read(unsafe { &*buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>() }))
}

/// The complete command line Windows runs for a service; `None` if it is not installed.
pub fn command_line(name: &str) -> Result<Option<String>, OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let Some(svc) = open_for_query(&scm, name)? else { return Ok(None) };
    // SAFETY: a NUL-terminated string inside the configuration buffer (or null).
    with_config(&svc, |c| if c.lpBinaryPathName.is_null() { None } else { unsafe { c.lpBinaryPathName.to_string() }.ok() })
}

/// Changes the command line Windows runs for a service (a program moved to a new folder).
/// Every other setting is left unchanged.
pub fn set_command_line(name: &str, command_line: &str) -> Result<(), OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let (n, c) = (wide::WideZ::new(name), wide::WideZ::new(command_line));
    // SAFETY: NUL-terminated name; handle closed by Sc.
    let svc = Sc(unsafe { OpenServiceW(scm.0, n.as_pcwstr(), SERVICE_CHANGE_CONFIG) }.context("OpenServiceW")?);
    // SAFETY: valid handle; NUL-terminated command line; nothing else changes.
    unsafe {
        ChangeServiceConfigW(
            svc.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            SERVICE_START_TYPE(SERVICE_NO_CHANGE),
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            c.as_pcwstr(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .context("ChangeServiceConfigW")
}

/// How a service starts: `None` if it is not installed, else (starts with Windows, delayed).
pub fn start_settings(name: &str) -> Result<Option<(bool, bool)>, OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let Some(svc) = open_for_query(&scm, name)? else { return Ok(None) };
    let automatic = with_config(&svc, |c| c.dwStartType == SERVICE_AUTO_START)?;
    let mut needed = 0u32;
    let mut delayed = SERVICE_DELAYED_AUTO_START_INFO::default();
    // SAFETY: valid handle; the structure's size is given.
    unsafe {
        QueryServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
            Some(std::slice::from_raw_parts_mut((&raw mut delayed).cast::<u8>(), size_of::<SERVICE_DELAYED_AUTO_START_INFO>())),
            &mut needed,
        )
    }
    .context("QueryServiceConfig2W")?;
    Ok(Some((automatic, delayed.fDelayedAutostart.as_bool())))
}

/// Starts a service. Starting one that already runs is not an error.
pub fn start(name: &str) -> Result<(), OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let n = wide::WideZ::new(name);
    // SAFETY: NUL-terminated name; handle closed by Sc.
    let svc = Sc(unsafe { OpenServiceW(scm.0, n.as_pcwstr(), SERVICE_START) }.context("OpenServiceW")?);
    // SAFETY: valid handle; no arguments.
    match unsafe { StartServiceW(svc.0, None) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => Ok(()),
        Err(e) => Err(OsError::new("StartServiceW", e)),
    }
}

/// Stops (if running) and deletes a service. `Ok(false)` if it was not installed.
pub fn uninstall(name: &str) -> Result<bool, OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let n = wide::WideZ::new(name);
    // SAFETY: NUL-terminated name.
    let svc = match unsafe { OpenServiceW(scm.0, n.as_pcwstr(), SERVICE_STOP | SERVICE_QUERY_STATUS | 0x0001_0000) } {
        Ok(h) => Sc(h),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => return Ok(false),
        Err(e) => return Err(OsError::new("OpenServiceW", e)),
    };
    let mut status = SERVICE_STATUS::default();
    // SAFETY: valid handle; a stop failure (already stopped) is not an error here.
    let _ = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
    // SAFETY: valid handle opened with DELETE access.
    unsafe { DeleteService(svc.0) }.context("DeleteService")?;
    Ok(true)
}

/// `None` if not installed, else whether it is running.
pub fn is_running(name: &str) -> Result<Option<bool>, OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let n = wide::WideZ::new(name);
    // SAFETY: NUL-terminated name.
    let svc = match unsafe { OpenServiceW(scm.0, n.as_pcwstr(), SERVICE_QUERY_STATUS) } {
        Ok(h) => Sc(h),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => return Ok(None),
        Err(e) => return Err(OsError::new("OpenServiceW", e)),
    };
    let mut status = SERVICE_STATUS::default();
    // SAFETY: valid handle.
    unsafe { QueryServiceStatus(svc.0, &mut status) }.context("QueryServiceStatus")?;
    Ok(Some(status.dwCurrentState == SERVICE_RUNNING))
}

type Body = Box<dyn Fn(Event) + Send + Sync>;
static BODY: OnceLock<(Vec<u16>, Body)> = OnceLock::new();
static STOP: OnceLock<Event> = OnceLock::new();
static STATUS_HANDLE: OnceLock<isize> = OnceLock::new();

fn report(state: SERVICE_STATUS_CURRENT_STATE, wait_hint: u32) {
    let Some(h) = STATUS_HANDLE.get() else { return };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: NO_ERROR.0,
        dwWaitHint: wait_hint,
        ..Default::default()
    };
    // SAFETY: handle from RegisterServiceCtrlHandlerExW.
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(*h as _), &status) };
}

unsafe extern "system" fn handler(control: u32, _: u32, _: *mut core::ffi::c_void, _: *mut core::ffi::c_void) -> u32 {
    if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
        report(SERVICE_STOP_PENDING, 10_000);
        if let Some(e) = STOP.get() {
            e.set();
        }
    }
    NO_ERROR.0
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let Some((name, body)) = BODY.get() else { return };
    // SAFETY: name is NUL-terminated and static; handler has the required signature.
    let Ok(h) = (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(handler), None) }) else { return };
    let _ = STATUS_HANDLE.set(h.0 as isize);
    report(SERVICE_START_PENDING, 10_000);
    let Some(stop) = STOP.get() else { return };
    report(SERVICE_RUNNING, 0);
    body(stop.clone());
    report(SERVICE_STOPPED, 0);
}

/// Runs `body` as the service `name` under the service control manager; returns when it
/// stops. `body` receives an event set when the SCM asks the service to stop.
pub fn run_dispatcher(name: &str, body: impl Fn(Event) + Send + Sync + 'static) -> Result<(), OsError> {
    let name_w: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let _ = STOP.set(Event::new()?);
    let _ = BODY.set((name_w, Box::new(body)));
    let mut name_buf: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name_buf.as_mut_ptr()), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table is terminated by a null entry and outlives the call.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.context("StartServiceCtrlDispatcherW")?;
    let _ = SERVICE_STOPPED;
    Ok(())
}

/// Stops a service and waits up to 30 seconds for it to stop.
pub fn stop(name: &str) -> Result<(), OsError> {
    let scm = manager(SC_MANAGER_CONNECT)?;
    let n = wide::WideZ::new(name);
    // SAFETY: NUL-terminated name; handle closed by Sc.
    let svc = Sc(unsafe { OpenServiceW(scm.0, n.as_pcwstr(), SERVICE_STOP | SERVICE_QUERY_STATUS) }.context("OpenServiceW")?);
    let mut status = SERVICE_STATUS::default();
    // SAFETY: valid handle; an already-stopped service reports an error we ignore below.
    let _ = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
    for _ in 0..300 {
        // SAFETY: valid handle.
        unsafe { QueryServiceStatus(svc.0, &mut status) }.context("QueryServiceStatus")?;
        if status.dwCurrentState == SERVICE_STOPPED {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(OsError::from_code("stopping the service timed out", 1053))
}
