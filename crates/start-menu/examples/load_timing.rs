//! Times each part of what the Start menu loads when it opens. Read-only.
//! `cargo run --release -p wm-start --example load_timing`

use std::time::Instant;

use wm_start::{catalog, system};

fn time<T>(label: &str, f: impl FnOnce() -> T) -> T {
    let s = Instant::now();
    let v = f();
    println!("{label:<24} {:>7.1} ms", s.elapsed().as_secs_f64() * 1000.0);
    v
}

fn main() {
    let _com = system::ComApartment::initialise().expect("COM");
    for round in 1..=2 {
        println!("round {round}");
        let programs = time("programs", system::programs);
        let roots = time("start_menu_roots", system::start_menu_roots);
        let mut tree = time("start_menu_tree", || catalog::start_menu_tree(&roots));
        time("add_packaged", || catalog::add_packaged(&mut tree, &programs));
        time("user_picture", || system::user_picture().and_then(|p| system::image_file(&p, 48)));
        time("windows_usage", system::windows_usage);
        time("folders", system::folders);
        time("user_name", system::user_name);
        let targets: Vec<String> = programs.iter().take(20).map(|p| p.target()).collect();
        time("20 icons", || targets.iter().filter(|t| system::icon(t, 48).is_some()).count());
        println!("  {} programs", programs.len());
    }
}
