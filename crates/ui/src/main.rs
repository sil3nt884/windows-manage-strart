//! Windows Manager — elevated native desktop application.
//!
//! Startup order matters: DLL search hardening, then the elevation gate, and only then any access
//! to system state or the index.

#![windows_subsystem = "windows"]

use std::process::ExitCode;

use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::PCWSTR;

use wm_core::Scope;
use wm_core::config::{self, StartChoice};
use wm_core::settings::{self, Level};
use wm_ui::startup::{self, StartupError};
use wm_ui::{APP_TITLE, app, model};

/// ERROR_ELEVATION_REQUIRED: the process exit code when the elevation gate refuses to start.
const EXIT_ELEVATION_REQUIRED: i32 = 740;

fn main() -> ExitCode {
    // Failure here means an old system without KB2533623, which Windows 10/11 always include;
    // continuing would silently drop a hardening step, so treat it as fatal.
    if let Err(e) = wm_windows_api::process::restrict_dll_search_to_system32() {
        show_error(&format!("Startup hardening failed: {e}"));
        return ExitCode::FAILURE;
    }

    let elevation = match startup::verify_elevation() {
        Ok(status) => status,
        Err(e) => {
            show_error(&e.to_string());
            // Windows exit codes are 32-bit; ExitCode only carries a byte.
            std::process::exit(EXIT_ELEVATION_REQUIRED);
        }
    };

    match run(elevation) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            show_error(&e);
            ExitCode::FAILURE
        }
    }
}

fn run(elevation: wm_windows_api::token::ElevationStatus) -> Result<(), String> {
    let args = model::parse_args(&std::env::args().skip(1).collect::<Vec<_>>())?;
    // The user interface thread is a single-threaded COM apartment (shell dialogs, shortcuts).
    let _com = wm_windows_api::shell::ComApartment::initialise().map_err(|e| e.to_string())?;
    let program_data = wm_windows_api::known_folders::program_data().map_err(|e| StartupError::Path(e).to_string())?;
    let mut startup = startup::initialise(elevation, &program_data).map_err(|e| e.to_string())?;

    let chosen = if let Some(folder) = &args.scope_folder {
        let folder = wm_core::guard::validate_scope_folder(folder, Some(&startup.data_directory)).map_err(|e| format!("{} cannot be used: {e}", folder.display()))?;
        Some(Scope::folder(folder))
    } else if args.computer {
        Some(Scope::Computer)
    } else {
        None
    };
    // The settings file: a mistake in it stops the start rather than being guessed around.
    let config_path = args.config.clone().or_else(config::default_path);
    let file = match &config_path {
        Some(p) => config::read(p).map_err(|e| format!("{e}\n\nCorrect the file, or delete it to use the choice saved by the window."))?,
        None => None,
    };
    let file_exists = file.is_some();
    let file = file.unwrap_or_default();
    let request = file.scope_request();

    // Order: command line, then the settings file, then the saved choice, then ask.
    let (scope, record) = if let Some(s) = chosen {
        settings::save_scope(&mut startup.database, &s).map_err(|e| e.to_string())?;
        let _ = settings::log(&startup.database, "scope", Level::Info, &format!("Scope set from the command line. {}", s.describe()));
        (s, true)
    } else if let Some(s) = config::apply(&mut startup.database, &request, Some(&startup.data_directory))? {
        (s, false)
    } else {
        let saved = settings::load_scope(&startup.database)?;
        let had_saved = saved.is_some();
        match config::start_choice(&request, saved, file_exists) {
            StartChoice::Use { scope, record } => {
                if !had_saved {
                    settings::save_scope(&mut startup.database, &scope).map_err(|e| e.to_string())?;
                    let _ = settings::log(&startup.database, "scope", Level::Info, &format!("First start: isolation is off by default. {}", scope.describe()));
                }
                (scope, record)
            }
            StartChoice::AskForFolder => match wm_ui::choose_scope_for_first_start(&startup.data_directory) {
                Some(Ok(s)) => {
                    settings::save_scope(&mut startup.database, &s).map_err(|e| e.to_string())?;
                    let _ = settings::log(&startup.database, "scope", Level::Info, &format!("Isolation folder chosen at start. {}", s.describe()));
                    (s, true)
                }
                Some(Err(e)) => return Err(e),
                None => return Ok(()),
            },
        }
    };
    // Keep the file in step with the scope in force, so it can be read and edited.
    if record && let Some(p) = &config_path {
        let changes = config::scope_changes(&scope);
        let changes: Vec<(&str, &str)> = changes.iter().map(|(k, v)| (*k, v.as_str())).collect();
        if let Err(e) = config::write(p, &changes) {
            let _ = settings::log(&startup.database, "settings", Level::Warning, &e);
        }
    }
    let user_sid = wm_windows_api::token::current_user_sid().ok();
    app::run(app::Launch { startup, scope, user_sid, config_path, config_theme: file.theme })
}

fn show_error(message: &str) {
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let caption: Vec<u16> = APP_TITLE.encode_utf16().chain([0]).collect();
    // SAFETY: both strings are NUL-terminated and alive for the call.
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(caption.as_ptr()), MB_OK | MB_ICONERROR);
    }
}
