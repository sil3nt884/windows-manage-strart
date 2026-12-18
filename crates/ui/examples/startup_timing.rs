//! Times the manager's start: the steps `main` runs before the window, then how long until the
//! window is on screen and answering. Runs without elevation, against a temporary index and a
//! temporary isolated folder; it is not part of the product and is not packaged.
//!
//! `cargo run --release -p wm-ui --example startup_timing -- [existing index]`
//!
//! With an existing index (a large test index, say), the database steps are also timed against
//! it. That index is opened as the manager opens it but nothing is written to it.

#![allow(clippy::print_stdout)]

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsWindowVisible, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_CLOSE, WM_NULL,
};
use windows::core::PCWSTR;

use wm_core::Scope;
use wm_database::Database;

fn time<T>(label: &str, f: impl FnOnce() -> T) -> T {
    let s = Instant::now();
    let v = f();
    println!("  {label:<34} {:>8.1} ms", ms(s.elapsed()));
    v
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The database steps of `startup::initialise` and the scope choice, on `index`.
fn database_steps(index: &Path) {
    let db = time("open and migrate", || Database::open(index).unwrap());
    time("quick_check", || db.quick_check().unwrap());
    time("schema version and saved scope", || {
        let _ = db.schema_version().unwrap();
        let _ = wm_core::settings::load_scope(&db);
    });
    time("privileges", || wm_windows_api::token::Token::current_process().and_then(|t| t.privileges()).unwrap());
}

fn main() {
    let existing = std::env::args().nth(1).map(PathBuf::from);
    if let Some(index) = &existing {
        println!("{} ({} MB)", index.display(), std::fs::metadata(index).map(|m| m.len() / 1_000_000).unwrap_or(0));
        for round in 1..=2 {
            println!("round {round}");
            database_steps(index);
        }
    }

    let work = tempfile::tempdir().unwrap();
    let base = wm_windows_api::fs::strip_verbatim(&std::fs::canonicalize(work.path()).unwrap());
    let scope_dir = base.join("WM Test Folder");
    std::fs::create_dir_all(&scope_dir).unwrap();
    let data = base.join("Data");
    std::fs::create_dir_all(&data).unwrap();
    let index = data.join("index.sqlite3");
    {
        let mut db = Database::open(&index).unwrap();
        wm_core::settings::save_scope(&mut db, &Scope::folder(scope_dir.clone())).unwrap();
    }

    println!("window (temporary index)");
    let began = Instant::now();
    let _com = time("COM", || wm_windows_api::shell::ComApartment::initialise().unwrap());
    // As `main`: the integrity check runs in the background once the window is up.
    let database = time("open and migrate", || Database::open(&index).unwrap());
    let schema_version = database.schema_version().unwrap();
    let startup = wm_ui::startup::Startup {
        elevation: wm_windows_api::token::current_elevation_status().unwrap(),
        enabled_privileges: vec![],
        available_privileges: vec![],
        data_directory: data.clone(),
        data_directory_outcome: wm_windows_api::security::DirectoryOutcome::AlreadySecure,
        index_path: index,
        schema_version,
        database,
    };
    let scope = Scope::folder(scope_dir);
    let user_sid = wm_windows_api::token::current_user_sid().ok();

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let run_began = Instant::now();
        let deadline = run_began + Duration::from_secs(30);
        let hwnd = loop {
            // SAFETY: finding our own top-level window by class.
            if let Ok(h) = unsafe { FindWindowW(wm_ui::app::CLASS_NAME, PCWSTR::null()) }
                // SAFETY: a window handle just found.
                && unsafe { IsWindowVisible(h) }.as_bool()
            {
                break h;
            }
            assert!(Instant::now() < deadline, "the window did not appear");
            std::thread::sleep(Duration::from_millis(1));
        };
        let visible = run_began.elapsed();
        let mut result = 0usize;
        // SAFETY: a message to our own window; returns once its thread has handled what was queued.
        unsafe {
            SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 30_000, Some(&mut result));
        }
        let answering = run_began.elapsed();
        tx.send((visible, answering)).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        // SAFETY: closing our own window.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    });
    wm_ui::app::run(wm_ui::app::Launch { startup, scope, user_sid, config_path: None, config_theme: None, scope_note: None, notes: Vec::new() }).unwrap();
    let (visible, answering) = rx.recv().unwrap();
    println!("  {:<34} {:>8.1} ms", "window created and shown", ms(visible));
    println!("  {:<34} {:>8.1} ms", "window answering", ms(answering));
    println!("  {:<34} {:>8.1} ms", "closed (queued work finished)", ms(began.elapsed()));
}
