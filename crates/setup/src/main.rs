//! `windows-manager-setup.exe`: installs Windows Manager for everyone on this computer.
//!
//! * no arguments: installs (or updates) the application, the Start menu and the indexing
//!   service in Program Files; the Start menu starts when anyone signs in and the service with
//!   Windows; the application appears in Settings › Apps;
//! * `--uninstall`: removes all of that again. The index and the quarantine
//!   (`%ProgramData%\WindowsManager`) are kept;
//! * `--quiet`: asks nothing and reports only failures.
//!
//! It runs as administrator (its manifest asks Windows for that).

#![windows_subsystem = "windows"]

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW,
    PostMessageW, WM_CLOSE,
};
use windows::core::{HSTRING, PCWSTR, w};

use wm_service::{SERVICE_DISPLAY_NAME, SERVICE_NAME};
use wm_setup::{DISPLAY_NAME, Payload, Places, SERVICE_EXE, START_EXE};
use wm_windows_api::service;

fn say(text: &str, style: MESSAGEBOX_STYLE) -> bool {
    // SAFETY: plain message box.
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Windows Manager setup"), style) == IDYES }
}

fn main() {
    if let Err(e) = wm_windows_api::process::restrict_dll_search_to_system32() {
        say(&format!("Setup could not start safely: {e}"), MB_OK | MB_ICONERROR);
        std::process::exit(1);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    let quiet = has("--quiet");
    if let Some(unknown) = args.iter().find(|a| !matches!(a.as_str(), "--uninstall" | "--quiet")) {
        say(&format!("Unknown option {unknown}.\n\nUse no option to install, --uninstall to remove, and --quiet to ask nothing."), MB_OK | MB_ICONERROR);
        std::process::exit(2);
    }
    if let Err(e) = wm_windows_api::token::current_elevation_status().map_err(|e| e.to_string()).and_then(|s| s.verdict().map_err(|r| r.to_string())) {
        say(&format!("Setup must run as an administrator: {e}."), MB_OK | MB_ICONERROR);
        std::process::exit(740);
    }
    let result = if has("--uninstall") { uninstall(quiet) } else { install(quiet) };
    match result {
        Ok(Some(report)) if !quiet => {
            say(&report, MB_OK | MB_ICONINFORMATION);
        }
        Ok(_) => {}
        Err(e) => {
            say(&e, MB_OK | MB_ICONERROR);
            std::process::exit(1);
        }
    }
}

fn install(quiet: bool) -> Result<Option<String>, String> {
    let me = std::env::current_exe().map_err(|e| format!("Setup could not find its own path: {e}"))?;
    let payload = match Payload::embedded() {
        Some(p) => p,
        None => Payload::beside(me.parent().unwrap_or(Path::new("."))).map_err(|e| format!("This setup carries no programs, and they are not beside it: {e}"))?,
    };
    let places = Places::this_computer()?;
    let version = env!("CARGO_PKG_VERSION");
    if !quiet
        && !say(
            &format!(
                "Install {DISPLAY_NAME} {version} in {}?\n\n\
                 • Windows Manager (it runs as administrator)\n\
                 • the Start menu, which starts when anyone signs in\n\
                 • the indexing service, which starts with Windows\n\n\
                 Windows Manager and its Start menu close while they are updated. Your index and settings are kept.",
                places.folder.display()
            ),
            MB_YESNO | MB_ICONQUESTION,
        )
    {
        return Ok(None);
    }

    // Where the programs ran from before (an older setup, or copies started by hand).
    let previous = service::command_line(SERVICE_NAME).ok().flatten().as_deref().and_then(wm_setup::program_folder).or_else(wm_setup::per_user_start_menu_folder);

    close_running();
    let had_service = service::command_line(SERVICE_NAME).map_err(|e| e.to_string())?.is_some();
    if had_service && service::is_running(SERVICE_NAME).ok().flatten() == Some(true) {
        service::stop(SERVICE_NAME).map_err(|e| format!("The indexing service did not stop for the update: {e}"))?;
    }

    let placed = payload.put(&places.folder, &me)?;
    let mut notes = Vec::new();
    for old in &placed.left_behind {
        match wm_windows_api::manage::delete_on_restart(old) {
            Ok(()) => notes.push(format!("{} was in use; it is deleted when Windows restarts.", old.display())),
            Err(e) => notes.push(format!("{} was in use and could not be scheduled for deletion: {e}", old.display())),
        }
    }
    if wm_setup::bring_settings(&places.folder, previous.as_deref())? {
        notes.push(format!("Settings were copied from {}.", previous.as_deref().map(Path::display).map(|d| d.to_string()).unwrap_or_default()));
    }

    let line = format!("\"{}\" --service", places.program(SERVICE_EXE).display());
    let text = |e: wm_windows_api::OsError| e.to_string();
    if had_service {
        service::set_command_line(SERVICE_NAME, &line).map_err(|e| format!("The indexing service could not be moved to the new folder: {e}"))?;
    } else {
        service::install(SERVICE_NAME, SERVICE_DISPLAY_NAME, &line).map_err(|e| format!("The indexing service could not be installed: {e}"))?;
    }
    service::set_automatic_start(SERVICE_NAME).map_err(text)?;

    let _com = wm_windows_api::shell::ComApartment::initialise().map_err(text)?;
    places.register(version)?;
    if let Err(e) = wm_setup::remove_per_user_entries() {
        notes.push(format!("Your older sign-in entry for the Start menu could not be removed: {e}"));
    }

    let service_note = match service::start(SERVICE_NAME) {
        Ok(()) => "The indexing service is running.".to_owned(),
        Err(e) => format!("The indexing service is installed but did not start: {e}\nOpen Windows Manager once to choose what to index; the Status page shows the service's messages."),
    };
    // The Start menu must run as the signed-in user, not as administrator: started through
    // the desktop's own shell.
    let start = places.program(START_EXE);
    let start_note = match wm_windows_api::shell::launch_as_user(&start.to_string_lossy(), "", Some(&places.folder)) {
        Ok(()) => "The Start menu is running.".to_owned(),
        Err(e) => format!("The Start menu starts the next time you sign in (it could not be started now: {e})."),
    };

    let mut report = format!(
        "{DISPLAY_NAME} {version} is installed in {}.\n\n{start_note}\n{service_note}\n\nWindows Manager is in the Start menu's programs. Remove it from Settings › Apps.",
        places.folder.display()
    );
    if !notes.is_empty() {
        report += &format!("\n\n{}", notes.join("\n"));
    }
    if quiet && placed.left_behind.is_empty() {
        return Ok(None);
    }
    Ok(Some(report))
}

fn uninstall(quiet: bool) -> Result<Option<String>, String> {
    let places = Places::this_computer()?;
    if !quiet
        && !say(
            &format!(
                "Remove {DISPLAY_NAME} from this computer?\n\nThe application, the Start menu and the indexing service are removed. The index and the quarantine in %ProgramData%\\WindowsManager are kept: delete that folder yourself to remove them too."
            ),
            MB_YESNO | MB_ICONQUESTION,
        )
    {
        return Ok(None);
    }
    close_running();
    service::uninstall(SERVICE_NAME).map_err(|e| format!("The indexing service could not be removed: {e}"))?;
    let _com = wm_windows_api::shell::ComApartment::initialise().map_err(|e| e.to_string())?;
    places.unregister()?;
    let mut notes = Vec::new();
    if let Err(e) = wm_setup::remove_per_user_entries() {
        notes.push(format!("Your own sign-in entry for the Start menu could not be removed: {e}"));
    }
    let later = wm_setup::remove_programs(&places.folder)?;
    if !later.is_empty() {
        notes.push(format!("{} file(s) in use are deleted when Windows restarts.", later.len()));
    }
    let mut report = format!("{DISPLAY_NAME} was removed. Windows' own Start menu is back.");
    if !notes.is_empty() {
        report += &format!("\n\n{}", notes.join("\n"));
    }
    Ok(Some(report))
}

/// Asks the running Start menu and Windows Manager windows to close (each finishes what it is
/// doing), and waits up to 15 seconds for their programs to end: a Start menu started while the
/// old one is still ending would find it running and leave.
fn close_running() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let classes: [PCWSTR; 2] = [wm_start::ui::CLASS, wm_ui::app::CLASS_NAME];
    let mut processes = Vec::new();
    for class in classes {
        // SAFETY: looking up a top-level window by class.
        let Ok(window) = (unsafe { FindWindowW(class, None) }) else { continue };
        let mut pid = 0u32;
        // SAFETY: a window handle just found; pid is written by the call.
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        // SAFETY: a handle that only allows waiting for the process to end; closed below.
        if let Ok(process) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            processes.push(process);
        }
        // SAFETY: asking a window to close, as its close button does.
        let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    for process in processes {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
        // SAFETY: a process handle opened above, waited on and closed once.
        unsafe {
            // A program still ending after that has its files moved aside instead.
            let _ = WaitForSingleObject(process, left);
            let _ = CloseHandle(process);
        }
    }
}
