//! Reading how services start. Read-only: no service is installed, changed or started here.

use wm_windows_api::service::start_settings;

#[test]
fn a_service_that_is_not_installed_has_no_start_settings() {
    assert_eq!(start_settings("WindowsManagerTestServiceThatDoesNotExist").unwrap(), None);
}

#[test]
fn windows_own_event_log_starts_with_windows_without_delay() {
    assert_eq!(start_settings("EventLog").unwrap(), Some((true, false)));
}

#[test]
fn the_command_line_of_a_service_is_read_back() {
    use wm_windows_api::service::command_line;
    assert_eq!(command_line("WindowsManagerTestServiceThatDoesNotExist").unwrap(), None);
    let line = command_line("EventLog").unwrap().unwrap().to_ascii_lowercase();
    assert!(line.contains("svchost.exe"), "{line}");
}
