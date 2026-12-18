//! Task Scheduler wrapper against the real Task Scheduler. Fixtures are disabled tasks without
//! triggers (they never run) in a per-process folder below `\WindowsManagerTest`, removed at the
//! end.

use wm_windows_api::tasks::{TaskScheduler, action_program};

/// A task that never runs: disabled, no triggers, cannot be started on demand.
pub fn fixture_xml(program: &str, arguments: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Windows Manager test fixture</Description></RegistrationInfo>
  <Principals><Principal id="Author"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings><Enabled>false</Enabled><AllowStartOnDemand>false</AllowStartOnDemand></Settings>
  <Actions Context="Author"><Exec><Command>{program}</Command><Arguments>{arguments}</Arguments></Exec></Actions>
</Task>"#
    )
}

#[test]
fn list_save_delete_and_register_again() {
    let ts = TaskScheduler::connect().unwrap();
    let folder = format!(r"\WindowsManagerTest\api-{}", std::process::id());
    // A standard user may create folders and tasks of their own (verified unelevated).
    ts.create_folder(&folder).unwrap();
    let path = format!(r"{folder}\Contoso Updater");
    let program = r"C:\WMTest\Contoso\updater.exe";
    ts.register(&path, &fixture_xml(program, "--check")).unwrap();
    assert!(ts.register(&path, &fixture_xml(program, "")).is_err(), "never overwrites");

    let (all, _) = ts.tasks(&folder).unwrap();
    assert_eq!(all.len(), 1);
    let t = &all[0];
    assert_eq!((t.path.as_str(), t.name.as_str(), t.enabled), (path.as_str(), "Contoso Updater", false));
    assert_eq!(action_program(&t.actions[0]).to_string_lossy(), program);
    assert_eq!(t.actions[0].arguments, "--check");

    let xml = ts.definition_xml(&path).unwrap().unwrap();
    assert!(xml.contains("updater.exe"));
    assert!(ts.delete(&path).unwrap());
    assert!(!ts.delete(&path).unwrap(), "already gone");
    assert!(ts.task(&path).unwrap().is_none());
    ts.register(&path, &xml).unwrap();
    assert_eq!(ts.task(&path).unwrap().unwrap().actions[0].arguments, "--check");

    assert!(ts.delete(&path).unwrap());
    assert!(ts.delete_folder(&folder).unwrap());
    let _ = ts.delete_folder(r"\WindowsManagerTest");
}
