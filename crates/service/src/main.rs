//! Windows Manager index host: the indexing engine as a Windows service or in a console, plus
//! the one-off console commands (volumes, scan, status) and service registration.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FALSE, TRUE};
use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler};
use windows::core::BOOL;
use wm_database::Database;
use wm_indexer::scanner::start_scan;
use wm_indexer::status::volume_statuses;
use wm_indexer::store;
use wm_indexer::volumes::{VolumeRecord, scan_targets, sync_volumes};
use wm_service::{Command, SERVICE_DISPLAY_NAME, SERVICE_NAME, USAGE, parse, scan_options, select_targets, thousands};
use wm_windows_api::token::current_elevation_status;
use wm_windows_api::volume::enumerate_volumes;

/// ERROR_ELEVATION_REQUIRED.
const EXIT_ELEVATION_REQUIRED: i32 = 740;

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "system" fn on_console_control(kind: u32) -> BOOL {
    if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT || kind == CTRL_CLOSE_EVENT {
        STOP_REQUESTED.store(true, Ordering::Release);
        TRUE
    } else {
        FALSE
    }
}

fn main() -> ExitCode {
    if let Err(e) = wm_windows_api::process::restrict_dll_search_to_system32() {
        eprintln!("Startup hardening failed: {e}");
        return ExitCode::FAILURE;
    }
    let command = match parse(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match current_elevation_status().map_err(|e| e.to_string()).and_then(|s| s.verdict().map_err(|r| r.to_string())) {
        Ok(()) => {}
        Err(reason) => {
            eprintln!("The index host must run as an administrator: {reason}.");
            std::process::exit(EXIT_ELEVATION_REQUIRED);
        }
    }
    match run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Install => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let line = format!("\"{}\" --service", exe.display());
            let new = wm_windows_api::service::install(SERVICE_NAME, SERVICE_DISPLAY_NAME, &line).map_err(|e| e.to_string())?;
            println!("{}", if new { format!("Installed the service {SERVICE_NAME}.") } else { format!("The service {SERVICE_NAME} was already installed.") });
            // Also for a service installed by an older version, which started only by hand.
            wm_windows_api::service::set_automatic_start(SERVICE_NAME).map_err(|e| format!("It could not be set to start with Windows: {e}"))?;
            println!("It starts with Windows (delayed automatic start).");
            // Already installed: restart it, so it reads windows-manager.ini and the saved scope again.
            if !new {
                wm_windows_api::service::stop(SERVICE_NAME).map_err(|e| format!("It did not stop for a restart: {e}"))?;
                println!("Stopped it to restart it with the current settings.");
            }
            wm_windows_api::service::start(SERVICE_NAME).map_err(|e| format!("Installed, but it did not start: {e}"))?;
            println!("Started it.");
            return Ok(());
        }
        Command::Uninstall => {
            let removed = wm_windows_api::service::uninstall(SERVICE_NAME).map_err(|e| e.to_string())?;
            println!("{}", if removed { "Removed the service. The index was kept." } else { "The service was not installed." });
            return Ok(());
        }
        Command::Status => {
            let lines = wm_engine::ipc::send(wm_engine::ipc::Request::Status, 2000)
                .map_err(|e| format!("No engine answered on the control pipe: {e}"))?;
            for (k, v) in lines {
                println!("{k:<10} {v}");
            }
            return Ok(());
        }
        Command::Service => {
            let index = index_location()?;
            return wm_windows_api::service::run_dispatcher(SERVICE_NAME, move |stop| {
                if let Err(e) = wm_engine::host(&index, &stop)
                    && let Ok(db) = Database::open(&index)
                {
                    let _ = wm_core::settings::log(&db, "service", wm_core::settings::Level::Error, &e);
                }
            })
            .map_err(|e| e.to_string());
        }
        Command::Run => {
            let index = index_location()?;
            // SAFETY: the handler is a plain function that only stores to an atomic.
            unsafe { SetConsoleCtrlHandler(Some(on_console_control), true) }.map_err(|e| e.to_string())?;
            let stop = wm_windows_api::event::Event::new().map_err(|e| e.to_string())?;
            let s2 = stop.clone();
            std::thread::spawn(move || {
                while !STOP_REQUESTED.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                s2.set();
            });
            println!("Engine running; Ctrl+C stops it. Status: windows-manager-svc --console status");
            return wm_engine::host(&index, &stop);
        }
        _ => {}
    }
    let program_data = wm_windows_api::known_folders::program_data().map_err(|e| e.to_string())?;
    let location = store::prepare(&program_data).map_err(|e| e.to_string())?;
    let mut db = Database::open(&location.index_path).map_err(|e| format!("{}: {e}", location.index_path.display()))?;
    db.quick_check().map_err(|e| e.to_string())?;
    let infos = enumerate_volumes().map_err(|e| e.to_string())?;
    let records = sync_volumes(&mut db, &infos).map_err(|e| e.to_string())?;
    println!("Index: {}", location.index_path.display());

    match command {
        Command::Help | Command::Install | Command::Uninstall | Command::Status | Command::Service | Command::Run => {
            unreachable!("handled above")
        }
        Command::Volumes => {
            print_volumes(&db)?;
            Ok(())
        }
        Command::Scan { volumes, low_impact } => {
            let targets = select_targets(scan_targets(&records), &volumes, |id| mounts_of(&records, id))?;
            if targets.is_empty() {
                return Err("No supported volume to scan.".to_owned());
            }
            drop(db);
            scan(&location.index_path, targets, low_impact)?;
            let db = Database::open_read_only(&location.index_path).map_err(|e| e.to_string())?;
            print_volumes(&db)
        }
    }
}

fn index_location() -> Result<std::path::PathBuf, String> {
    let program_data = wm_windows_api::known_folders::program_data().map_err(|e| e.to_string())?;
    Ok(store::prepare(&program_data).map_err(|e| e.to_string())?.index_path)
}

fn mounts_of(records: &[VolumeRecord], id: i64) -> Vec<String> {
    records.iter().find(|r| r.id == id).map(|r| r.info.mount_paths.clone()).unwrap_or_default()
}

fn print_volumes(db: &Database) -> Result<(), String> {
    for v in volume_statuses(db).map_err(|e| e.to_string())? {
        println!("  {:<12} {}", v.display, v.summary());
    }
    Ok(())
}

fn scan(index: &std::path::Path, targets: Vec<wm_indexer::scanner::ScanTarget>, low_impact: bool) -> Result<(), String> {
    // SAFETY: the handler is a plain function that only stores to an atomic.
    unsafe { SetConsoleCtrlHandler(Some(on_console_control), true) }.map_err(|e| e.to_string())?;
    for t in &targets {
        println!("Scanning {} ({})", t.display_root, t.device_kind.as_str());
    }
    let started = Instant::now();
    let handle = start_scan(index, targets, scan_options(low_impact)).map_err(|e| e.to_string())?;
    let mut last_print = Instant::now();
    let mut stop_sent = false;
    while !handle.is_finished() {
        std::thread::sleep(Duration::from_millis(50));
        if STOP_REQUESTED.load(Ordering::Acquire) && !stop_sent {
            eprintln!("\nStopping; the scan resumes next time.");
            handle.interrupt();
            stop_sent = true;
        }
        if last_print.elapsed() >= Duration::from_secs(1) {
            let p = handle.progress();
            eprint!(
                "\r  {} directories, {} entries, {} locations not indexed, volume {}/{}   ",
                thousands(p.directories),
                thousands(p.entries),
                thousands(p.issues),
                (p.jobs_finished + 1).min(p.jobs_total),
                p.jobs_total
            );
            last_print = Instant::now();
        }
    }
    let summary = handle.wait().map_err(|e| e.to_string())?;
    eprintln!();
    for job in &summary.jobs {
        println!(
            "{}: {:?}{} - {} directories, {} entries, {} locations not indexed{}",
            job.display_root,
            job.end,
            if job.resumed { " (resumed)" } else { "" },
            thousands(job.directories as u64),
            thousands(job.entries as u64),
            thousands(job.issues as u64),
            job.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()
        );
    }
    println!("Finished in {:.1} s", started.elapsed().as_secs_f64());
    Ok(())
}
