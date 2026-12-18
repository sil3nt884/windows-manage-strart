//! Scheduled tasks that start the application. In folder isolation only the isolation task
//! folder is read; on the whole computer every task folder the user can read.

use std::path::PathBuf;

use wm_core::TaskGuard;
use wm_windows_api::tasks::{TaskInfo, TaskScheduler, action_program};

use crate::classes::References;
use crate::model::{Confidence, PlanItem, TargetKind};
use crate::planner::{AppFacts, Environment, names_match};

/// How strongly a task belongs to the application, and why; `shared` names another
/// application whose program it also starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grade {
    pub confidence: Confidence,
    pub evidence: String,
    pub shared: Option<String>,
}

/// Pure: grades one task against the application's paths and name.
pub(crate) fn grade(task: &TaskInfo, refs: &References, app_name: &str) -> Option<Grade> {
    let programs: Vec<String> = task.actions.iter().map(|a| action_program(a).to_string_lossy().into_owned()).collect();
    let runs_own = programs.iter().find(|p| refs.own(p));
    let other = programs.iter().find_map(|p| refs.other(p)).map(str::to_owned);
    let mentions_own = task.actions.iter().any(|a| refs.own(&a.arguments) || refs.own(&a.working_directory));
    let named = names_match(&task.name, app_name);
    let state = if task.enabled { "" } else { " (disabled)" };
    let (confidence, evidence) = if let Some(p) = runs_own {
        (Confidence::High, format!("the task starts {p}{state}"))
    } else if mentions_own {
        (Confidence::Medium, format!("the task's command line refers to the application's folder{state}"))
    } else if named {
        (Confidence::Low, format!("named after the application; a matching name alone does not prove ownership{state}"))
    } else {
        return None;
    };
    Some(Grade { confidence, evidence, shared: other })
}

/// Adds the application's scheduled tasks to `items`.
pub(crate) fn plan(app: &AppFacts, env: &Environment<'_>, refs: &References, items: &mut Vec<PlanItem>) {
    let guard = TaskGuard::new(env.scope);
    let folder = guard.scope_folder().unwrap_or("\\");
    let tasks = match TaskScheduler::connect().and_then(|ts| ts.tasks(folder)) {
        Ok((tasks, _unreadable)) => tasks,
        Err(e) => {
            let mut note = PlanItem::new(TargetKind::ScheduledTask, folder, Confidence::Low, vec![format!("scheduled tasks could not be read: {e}")]);
            note = note.excluded("scheduled tasks could not be checked", Confidence::Low);
            items.push(note);
            return;
        }
    };
    for task in tasks {
        let Some(g) = grade(&task, refs, &app.name) else { continue };
        let mut item = PlanItem::new(TargetKind::ScheduledTask, task.path.clone(), g.confidence, vec![g.evidence]);
        if let Some(other) = g.shared {
            item = item.excluded(format!("also starts {other}"), Confidence::Shared);
        }
        let programs: Vec<PathBuf> = task.actions.iter().map(action_program).collect();
        if let Err(r) = guard.check(&task.path, &programs, env.paths) {
            item = item.excluded(r.to_string(), Confidence::Protected);
        }
        items.push(item);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use wm_windows_api::tasks::ExecAction;

    use super::*;

    fn task(name: &str, program: &str, arguments: &str) -> TaskInfo {
        TaskInfo {
            path: format!(r"\Vendor\{name}"),
            name: name.into(),
            enabled: true,
            actions: vec![ExecAction { path: program.into(), arguments: arguments.into(), working_directory: String::new() }],
            other_actions: 0,
        }
    }

    #[test]
    fn tasks_are_graded_by_what_they_start() {
        let app = AppFacts { name: "Contoso Tool".into(), primary_exe: Some(r"C:\Apps\Contoso\tool.exe".into()), ..AppFacts::default() };
        let refs = References::new(&app, Some(Path::new(r"C:\Apps\Contoso")), &[("Fabrikam".into(), r"C:\Apps\Fabrikam".into())]);
        let g = |t: TaskInfo| grade(&t, &refs, &app.name);
        assert_eq!(g(task("Updater", r#""C:\Apps\Contoso\update.exe""#, "")).unwrap().confidence, Confidence::High);
        assert_eq!(g(task("Report", r"C:\Tools\report.exe", r"C:\Apps\Contoso\data")).unwrap().confidence, Confidence::Medium);
        assert_eq!(g(task("contoso-tool", r"C:\Tools\x.exe", "")).unwrap().confidence, Confidence::Low);
        let shared = g(task("Sync", r"C:\Apps\Fabrikam\sync.exe", r"C:\Apps\Contoso\x")).unwrap();
        assert_eq!(shared.shared.as_deref(), Some("Fabrikam"));
        assert!(g(task("Backup", r"C:\Apps\Contoso Old\b.exe", "")).is_none(), "a longer folder name is not the application's");
        let mut disabled = task("Updater", r"C:\Apps\Contoso\update.exe", "");
        disabled.enabled = false;
        assert!(g(disabled).unwrap().evidence.ends_with("(disabled)"));
    }
}
