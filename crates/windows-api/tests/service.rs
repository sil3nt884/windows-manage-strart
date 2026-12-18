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
