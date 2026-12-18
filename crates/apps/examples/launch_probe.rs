//! Test helper: writes its arguments to the file named by the first one. Built with the tests;
//! never shipped.
#![windows_subsystem = "windows"]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(path) = args.first() {
        let _ = std::fs::write(path, args[1..].join(" "));
    }
}
