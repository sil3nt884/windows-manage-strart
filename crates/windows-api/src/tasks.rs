//! Scheduled tasks through the Task Scheduler 2.0 COM interfaces (`ITaskService`): listing
//! tasks with the programs they run, saving a task's definition, deleting it and registering
//! it again from the saved definition. No `schtasks.exe` or other utility is involved.

use windows::Win32::Foundation::VARIANT_FALSE;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::TaskScheduler::{
    IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_ACTION_TYPE, TASK_CREATE,
    TASK_ENUM_HIDDEN, TASK_LOGON_NONE, TaskScheduler as TaskSchedulerClass,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface};

use crate::shell::ComApartment;
use crate::{Context, OsError};

/// A program a task starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExecAction {
    /// As stored: may contain environment variables or quotes, or be a bare program name.
    pub path: String,
    pub arguments: String,
    pub working_directory: String,
}

/// A registered task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskInfo {
    /// Full path, for example `\Contoso\Updater`.
    pub path: String,
    pub name: String,
    pub enabled: bool,
    /// Only the "start a program" actions; other kinds (e-mail, message, COM handler) are not
    /// listed.
    pub actions: Vec<ExecAction>,
    /// Number of actions of other kinds.
    pub other_actions: usize,
}

/// A connection to the local Task Scheduler. Use it on the thread that created it.
pub struct TaskScheduler {
    // Declared before the apartment so it is released first.
    service: ITaskService,
    _com: ComApartment,
}

impl std::fmt::Debug for TaskScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskScheduler").finish_non_exhaustive()
    }
}

const NOT_FOUND: [u32; 2] = [0x8007_0002, 0x8007_0003];

fn is_not_found(e: &windows::core::Error) -> bool {
    NOT_FOUND.contains(&(e.code().0 as u32))
}

/// Splits `\A\B\Name` into the folder `\A\B` and the name.
fn split_path(path: &str) -> Option<(&str, &str)> {
    let (folder, name) = path.rsplit_once('\\')?;
    if !path.starts_with('\\') || name.is_empty() {
        return None;
    }
    Some((if folder.is_empty() { "\\" } else { folder }, name))
}

fn invalid(path: &str) -> OsError {
    OsError::new("task path", windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, format!("not a task path: {path}")))
}

impl TaskScheduler {
    /// Connects to the local Task Scheduler as the current user.
    pub fn connect() -> Result<Self, OsError> {
        let com = ComApartment::initialise()?;
        // SAFETY: COM is initialised on this thread for the life of `com`, which outlives the
        // interface (field order).
        let service = unsafe {
            let service: ITaskService = CoCreateInstance(&TaskSchedulerClass, None, CLSCTX_INPROC_SERVER).context("CoCreateInstance(TaskScheduler)")?;
            let empty = VARIANT::default();
            service.Connect(&empty, &empty, &empty, &empty).context("ITaskService::Connect")?;
            service
        };
        Ok(Self { service, _com: com })
    }

    fn folder(&self, path: &str) -> Result<Option<ITaskFolder>, OsError> {
        // SAFETY: COM call on a connected service.
        match unsafe { self.service.GetFolder(&BSTR::from(path)) } {
            Ok(f) => Ok(Some(f)),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(OsError::new("ITaskService::GetFolder", e)),
        }
    }

    /// Every task at or below `folder` (`\` for all), hidden ones included. Folders the
    /// current user may not read are skipped and counted.
    pub fn tasks(&self, folder: &str) -> Result<(Vec<TaskInfo>, usize), OsError> {
        let mut out = Vec::new();
        let mut unreadable = 0;
        let Some(root) = self.folder(folder)? else { return Ok((out, 0)) };
        let mut stack = vec![root];
        while let Some(f) = stack.pop() {
            // SAFETY: COM calls on folder and collection interfaces from this service.
            unsafe {
                match f.GetTasks(TASK_ENUM_HIDDEN.0) {
                    Ok(tasks) => {
                        let n = tasks.Count().unwrap_or(0);
                        for i in 1..=n {
                            if let Ok(t) = tasks.get_Item(&VARIANT::from(i)) {
                                match describe(&t) {
                                    Ok(info) => out.push(info),
                                    Err(_) => unreadable += 1,
                                }
                            }
                        }
                    }
                    Err(_) => unreadable += 1,
                }
                match f.GetFolders(0) {
                    Ok(subs) => {
                        let n = subs.Count().unwrap_or(0);
                        for i in 1..=n {
                            if let Ok(s) = subs.get_Item(&VARIANT::from(i)) {
                                stack.push(s);
                            }
                        }
                    }
                    Err(_) => unreadable += 1,
                }
            }
        }
        out.sort_by_key(|t| t.path.to_lowercase());
        Ok((out, unreadable))
    }

    fn registered(&self, path: &str) -> Result<Option<IRegisteredTask>, OsError> {
        let (folder, name) = split_path(path).ok_or_else(|| invalid(path))?;
        let Some(f) = self.folder(folder)? else { return Ok(None) };
        // SAFETY: COM call on a folder from this service.
        match unsafe { f.GetTask(&BSTR::from(name)) } {
            Ok(t) => Ok(Some(t)),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(OsError::new("ITaskFolder::GetTask", e)),
        }
    }

    /// One task by its full path.
    pub fn task(&self, path: &str) -> Result<Option<TaskInfo>, OsError> {
        match self.registered(path)? {
            Some(t) => describe(&t).map(Some),
            None => Ok(None),
        }
    }

    /// The task's complete definition (Task Scheduler XML), for a backup.
    pub fn definition_xml(&self, path: &str) -> Result<Option<String>, OsError> {
        let Some(t) = self.registered(path)? else { return Ok(None) };
        // SAFETY: COM call on a registered task.
        let xml = unsafe { t.Xml() }.context("IRegisteredTask::Xml")?;
        Ok(Some(text(&xml)))
    }

    /// Deletes a task. `Ok(false)` if it does not exist.
    pub fn delete(&self, path: &str) -> Result<bool, OsError> {
        let (folder, name) = split_path(path).ok_or_else(|| invalid(path))?;
        let Some(f) = self.folder(folder)? else { return Ok(false) };
        // SAFETY: COM call on a folder from this service.
        match unsafe { f.DeleteTask(&BSTR::from(name), 0) } {
            Ok(()) => Ok(true),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => Err(OsError::new("ITaskFolder::DeleteTask", e)),
        }
    }

    /// Registers a task from its XML definition, creating its folders. Fails if a task with that
    /// path exists (never overwrites). The account and logon type come from the definition.
    pub fn register(&self, path: &str, xml: &str) -> Result<(), OsError> {
        let (folder, name) = split_path(path).ok_or_else(|| invalid(path))?;
        self.create_folder(folder)?;
        let f = self.folder(folder)?.ok_or_else(|| invalid(folder))?;
        let empty = VARIANT::default();
        // SAFETY: COM call on a folder from this service; the BSTRs and VARIANTs outlive it.
        unsafe { f.RegisterTask(&BSTR::from(name), &BSTR::from(xml), TASK_CREATE.0, &empty, &empty, TASK_LOGON_NONE, &empty) }
            .context("ITaskFolder::RegisterTask")?;
        Ok(())
    }

    /// Creates a folder and its parents (existing ones are fine).
    pub fn create_folder(&self, path: &str) -> Result<(), OsError> {
        let mut current = String::new();
        for part in path.split('\\').filter(|p| !p.is_empty()) {
            let parent = if current.is_empty() { "\\".to_owned() } else { current.clone() };
            current = format!("{current}\\{part}");
            if self.folder(&current)?.is_some() {
                continue;
            }
            let p = self.folder(&parent)?.ok_or_else(|| invalid(&parent))?;
            // SAFETY: COM call on a folder from this service.
            match unsafe { p.CreateFolder(&BSTR::from(part), &VARIANT::default()) } {
                Ok(_) => {}
                // Created meanwhile.
                Err(e) if e.code().0 as u32 == 0x8007_00B7 => {}
                Err(e) => return Err(OsError::new("ITaskFolder::CreateFolder", e)),
            }
        }
        Ok(())
    }

    /// Deletes an empty folder. `Ok(false)` if it does not exist.
    pub fn delete_folder(&self, path: &str) -> Result<bool, OsError> {
        let (parent, name) = split_path(path).ok_or_else(|| invalid(path))?;
        let Some(p) = self.folder(parent)? else { return Ok(false) };
        // SAFETY: COM call on a folder from this service.
        match unsafe { p.DeleteFolder(&BSTR::from(name), 0) } {
            Ok(()) => Ok(true),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => Err(OsError::new("ITaskFolder::DeleteFolder", e)),
        }
    }
}

fn text(b: &BSTR) -> String {
    String::from_utf16_lossy(b)
}

fn describe(t: &IRegisteredTask) -> Result<TaskInfo, OsError> {
    // SAFETY: COM calls on a registered task and its definition; out-pointers are local.
    unsafe {
        let path = text(&t.Path().context("IRegisteredTask::Path")?);
        let name = text(&t.Name().context("IRegisteredTask::Name")?);
        let enabled = t.Enabled().context("IRegisteredTask::Enabled")? != VARIANT_FALSE;
        let definition = t.Definition().context("IRegisteredTask::Definition")?;
        let actions = definition.Actions().context("ITaskDefinition::Actions")?;
        let mut count = 0;
        actions.Count(&mut count).context("IActionCollection::Count")?;
        let mut list = Vec::new();
        let mut other = 0;
        for i in 1..=count {
            let action = actions.get_Item(i).context("IActionCollection::Item")?;
            let mut kind = TASK_ACTION_TYPE::default();
            action.Type(&mut kind).context("IAction::Type")?;
            if kind != TASK_ACTION_EXEC {
                other += 1;
                continue;
            }
            let exec: IExecAction = action.cast().context("IExecAction")?;
            let (mut p, mut a, mut w) = (BSTR::new(), BSTR::new(), BSTR::new());
            exec.Path(&mut p).context("IExecAction::Path")?;
            exec.Arguments(&mut a).context("IExecAction::Arguments")?;
            exec.WorkingDirectory(&mut w).context("IExecAction::WorkingDirectory")?;
            list.push(ExecAction { path: text(&p), arguments: text(&a), working_directory: text(&w) });
        }
        Ok(TaskInfo { path, name, enabled, actions: list, other_actions: other })
    }
}

/// The program an action starts, as a path: quotes removed and environment variables expanded.
/// A bare name (no folder) is returned as it is; Windows looks it up on the search path.
pub fn action_program(action: &ExecAction) -> std::path::PathBuf {
    let trimmed = action.path.trim().trim_matches('"');
    std::path::PathBuf::from(crate::shell::expand_environment(trimmed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_paths_split_into_folder_and_name() {
        assert_eq!(split_path(r"\Updater"), Some(("\\", "Updater")));
        assert_eq!(split_path(r"\Contoso\Tools\Updater"), Some((r"\Contoso\Tools", "Updater")));
        assert_eq!(split_path(r"Updater"), None);
        assert_eq!(split_path(r"\Contoso\"), None);
    }

    #[test]
    fn action_programs_lose_quotes_and_expand_variables() {
        let a = ExecAction { path: r#""%SystemRoot%\System32\notepad.exe""#.into(), ..Default::default() };
        let p = action_program(&a).to_string_lossy().to_lowercase();
        assert!(p.ends_with(r"\system32\notepad.exe") && !p.contains('%'), "{p}");
    }
}
