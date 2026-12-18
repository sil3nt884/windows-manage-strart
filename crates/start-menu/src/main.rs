//! `windows-manager-start.exe`: the Start menu replacement.
//!
//! * no arguments: runs in the background and opens on the Windows key, Ctrl+Esc or the Start
//!   button (started again while running, it opens the menu);
//! * `--show`: as above, and opens the menu at once;
//! * `--no-takeover`: leaves the Windows key and Start button to Windows (opens with `--show`
//!   or by starting the program again);
//! * `--exit`: closes the running copy (Windows' own Start menu is then back);
//! * `--install` / `--uninstall`: start (or stop starting) it when you sign in;
//! * `--preview <file.png> [--dark|--light] [--query <text>] [--all-programs [--scroll <dips>]]
//!   [--scale <n>]`: draws the menu
//!   into a PNG and exits.

#![windows_subsystem = "windows"]

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MESSAGEBOX_STYLE, MessageBoxW, PostMessageW, WM_CLOSE};
use windows::core::{HSTRING, w};
use wm_start::{system, ui};

fn say(text: &str, style: MESSAGEBOX_STYLE) {
    // SAFETY: plain message box.
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Windows Manager Start menu"), MB_OK | style) };
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    let value = |a: &str| args.iter().position(|x| x == a).and_then(|i| args.get(i + 1)).cloned();

    if let Some(png) = value("--preview") {
        let dark = if has("--dark") { Some(true) } else if has("--light") { Some(false) } else { None };
        let scale = value("--scale").and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.5).clamp(0.5, 4.0);
        let query = value("--query");
        let options = ui::PreviewOptions {
            dark,
            query: query.as_deref(),
            all_programs: has("--all-programs"),
            scroll: value("--scroll").and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0),
            scale,
        };
        match ui::preview(std::path::Path::new(&png), options) {
            Ok(()) => println!("wrote {png}"),
            Err(e) => {
                eprintln!("preview failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if system::elevated() {
        say(
            "The Start menu must run as you, without administrator rights: everything it opens would otherwise run as administrator too.\n\nStart it normally (not with \"Run as administrator\").",
            MB_ICONWARNING,
        );
        std::process::exit(1);
    }
    if has("--exit") {
        if let Some(h) = ui::running_window() {
            // SAFETY: asking the running copy's window to close.
            let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        return;
    }
    if has("--install") {
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(e) => {
                say(&format!("Could not find this program's own path:\n{e}"), MB_ICONWARNING);
                return;
            }
        };
        let mut lines = Vec::new();
        let mut warn = false;
        match system::install(&exe) {
            Ok(()) => lines.push("The Start menu will start when you sign in.".to_owned()),
            Err(e) => {
                warn = true;
                lines.push(format!("Could not set the Start menu to start when you sign in:\n{e}"));
            }
        }
        match system::add_manager_shortcut(&exe) {
            Ok(Some(_)) => lines.push("Windows Manager is in the Start menu's programs.".to_owned()),
            Ok(None) => {}
            Err(e) => {
                warn = true;
                lines.push(format!("Could not add Windows Manager to the Start menu's programs:\n{e}"));
            }
        }
        lines.push("To undo this, run it with --uninstall.".to_owned());
        say(&lines.join("\n\n"), if warn { MB_ICONWARNING } else { MB_ICONINFORMATION });
        return;
    }
    if has("--install-service") {
        install_service();
        return;
    }
    if has("--uninstall") {
        if let Err(e) = system::remove_manager_shortcut() {
            say(&format!("Could not remove Windows Manager from the Start menu's programs:\n{e}"), MB_ICONWARNING);
        }
        match system::uninstall() {
            Ok(_) => say("The Start menu will no longer start when you sign in.\nRun it with --exit (or sign out) to get Windows' Start menu back now.", MB_ICONINFORMATION),
            Err(e) => say(&format!("Could not change the sign-in setting:\n{e}"), MB_ICONWARNING),
        }
        return;
    }

    // One copy per user session; starting it again opens the menu.
    // SAFETY: a named mutex held for the life of the process.
    let _single = unsafe { CreateMutexW(None, false, w!("Local\\WindowsManager.StartMenu")) };
    // SAFETY: reads the error of the call just made.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if let Some(h) = ui::running_window() {
            // SAFETY: posting to the running copy's window.
            let _ = unsafe { PostMessageW(Some(h), ui::WM_APP_SHOW, WPARAM(0), LPARAM(0)) };
        }
        return;
    }
    let options = ui::Options { show: has("--show"), take_over: !has("--no-takeover") };
    if let Err(e) = ui::run(options) {
        say(&format!("The Start menu stopped:\n{e}"), MB_ICONWARNING);
        std::process::exit(1);
    }
}

/// Installs and starts Windows Manager's indexing service (Windows asks for administrator
/// permission), so search works while the application is closed.
fn install_service() {
    let Some(svc) = std::env::current_exe().ok().and_then(|exe| system::service_beside(&exe)) else {
        say("windows-manager-svc.exe is not in this program's folder, so the indexing service cannot be installed from here.", MB_ICONWARNING);
        return;
    };
    match system::run_as_administrator_and_wait(&svc, "--install") {
        Ok(None) => say("The indexing service was not installed: administrator permission was not given.", MB_ICONWARNING),
        Ok(Some(code)) => {
            // The service may still fail just after starting (no scope chosen yet, for example).
            std::thread::sleep(std::time::Duration::from_secs(3));
            match (code, system::service_running()) {
                (0, Some(true)) => say(
                    "The indexing service is installed and running. Start menu search now works while Windows Manager is closed.\n\nIt does not start by itself after a restart: run this again, or start \"Windows Manager indexing engine\" in Services.",
                    MB_ICONINFORMATION,
                ),
                (_, Some(_)) => say(
                    &format!("The indexing service is installed but not running (exit code {code}).\n\nOpen Windows Manager once to choose what to index, then run this again. The Status page shows the service's messages."),
                    MB_ICONWARNING,
                ),
                (_, None) => say(&format!("The indexing service could not be installed (exit code {code})."), MB_ICONWARNING),
            }
        }
        Err(e) => say(&format!("The indexing service could not be installed:\n{e}"), MB_ICONWARNING),
    }
}
