//! The control pipe's two gates: the DACL, and the elevated-caller check.

use std::time::Duration;

use wm_engine::ipc::{PIPE_SDDL, parse_reply, serve};
use wm_engine::{Control, EngineState, EngineStatus};
use wm_windows_api::event::Event;
use wm_windows_api::pipe;

fn status() -> EngineStatus {
    EngineStatus { state: EngineState::Monitoring, scan: None, last_scan: None, targets: vec![], registry: None }
}

fn unique(tag: &str) -> String {
    format!(r"\\.\pipe\WindowsManager.Test.{tag}.{}", std::process::id())
}

fn elevated() -> bool {
    wm_windows_api::token::Token::current_process().unwrap().is_elevated().unwrap()
}

#[test]
fn an_unelevated_caller_is_refused_by_the_dacl() {
    if elevated() {
        return; // An elevated test runner is admitted; covered by the ignored test below.
    }
    let name = unique("dacl");
    let stop = Event::new().unwrap();
    let (n2, s2) = (name.clone(), stop.clone());
    let server = std::thread::spawn(move || serve(&n2, PIPE_SDDL, &s2, status, |_| {}));
    std::thread::sleep(Duration::from_millis(100));
    let err = pipe::call(&name, b"status", 1000).unwrap_err();
    assert_eq!(err.win32_code(), Some(5), "{err}");
    stop.set();
    server.join().unwrap().unwrap();
}

#[test]
fn an_unelevated_caller_admitted_by_the_dacl_is_still_refused() {
    if elevated() {
        return;
    }
    // A deliberately weak DACL (the current user) to reach the second gate.
    let sid = wm_windows_api::token::current_user_sid().unwrap();
    let sddl = format!("D:P(A;;GA;;;{sid})");
    let name = unique("elev");
    let stop = Event::new().unwrap();
    let (n2, s2) = (name.clone(), stop.clone());
    let controlled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let c2 = controlled.clone();
    let server = std::thread::spawn(move || serve(&n2, &sddl, &s2, status, move |_| c2.store(true, std::sync::atomic::Ordering::SeqCst)));
    std::thread::sleep(Duration::from_millis(100));
    let reply = pipe::call(&name, b"rescan", 1000).unwrap();
    assert_eq!(parse_reply(&reply).unwrap_err(), "the caller is not an elevated administrator");
    assert!(!controlled.load(std::sync::atomic::Ordering::SeqCst));
    stop.set();
    server.join().unwrap().unwrap();
}

#[test]
fn a_second_server_cannot_take_over_the_name() {
    let name = unique("first");
    let sid = wm_windows_api::token::current_user_sid().unwrap();
    let sddl = format!("D:P(A;;GA;;;{sid})");
    let _a = pipe::PipeServer::create(&name, &sddl, true).unwrap();
    assert!(pipe::PipeServer::create(&name, &sddl, true).is_err());
}

#[test]
#[ignore = "requires elevation"]
fn elevated_round_trip() {
    let name = unique("round");
    let stop = Event::new().unwrap();
    let (n2, s2) = (name.clone(), stop.clone());
    let got = std::sync::Arc::new(std::sync::Mutex::new(None));
    let g2 = got.clone();
    let server = std::thread::spawn(move || serve(&n2, PIPE_SDDL, &s2, status, move |c| *g2.lock().unwrap() = Some(c)));
    std::thread::sleep(Duration::from_millis(100));
    let lines = parse_reply(&pipe::call(&name, b"status", 1000).unwrap()).unwrap();
    assert_eq!(lines[0].1, "Up to date, watching for changes");
    parse_reply(&pipe::call(&name, b"pause", 1000).unwrap()).unwrap();
    assert_eq!(*got.lock().unwrap(), Some(Control::Pause));
    assert!(parse_reply(&pipe::call(&name, b"format c:", 1000).unwrap()).is_err());
    stop.set();
    server.join().unwrap().unwrap();
}
