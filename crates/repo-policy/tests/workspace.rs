//! Fails the test run if anything in the workspace references a shell, a scripting runtime, a
//! process-spawning shortcut or a browser engine, or if such a crate enters Cargo.lock.

use std::path::Path;

#[test]
fn workspace_contains_no_prohibited_runtimes_or_invocations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    assert!(root.join("Cargo.lock").is_file(), "workspace root not found at {}", root.display());
    let violations = wm_repo_policy::check_workspace(&root);
    let report: Vec<String> = violations.iter().map(ToString::to_string).collect();
    assert!(violations.is_empty(), "repository policy violations:\n{}", report.join("\n"));
}
