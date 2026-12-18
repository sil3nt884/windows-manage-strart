//! Windows service registration and the service control dispatcher.

use std::sync::OnceLock;

use windows::Win32::Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, NO_ERROR};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW,
    QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_DEMAND_START, SERVICE_ERROR_NORMAL, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING,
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

/// Registers a demand-start service running as LocalSystem. `command_line` is the complete,
/// quoted command line. Returns `false` when a service of that name was already registered (it
/// is left as it is).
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
            SERVICE_DEMAND_START,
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
