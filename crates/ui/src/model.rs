//! The window-independent half of the user interface: command-line options, row formatting and
//! turning library entries into removal facts. Unit-tested without a window.

use std::path::{Path, PathBuf};

use wm_apps::inventory::{Launch, LibraryEntry};
use wm_removal::execute::{HistoryItem, human};
use wm_removal::model::{Action, Plan, PlanItem};
use wm_removal::planner::AppFacts;
use wm_search::Hit;

/// Command-line options of the desktop application.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Args {
    /// Isolate to this folder (saved, replacing any earlier scope).
    pub scope_folder: Option<PathBuf>,
    /// Work on the whole computer (saved).
    pub computer: bool,
    /// Use this settings file instead of `windows-manager.ini` beside the program.
    pub config: Option<PathBuf>,
}

pub const USAGE: &str = "windows-manager [--scope <folder> | --computer] [--config <file>]\n\n\
--scope <folder>  Isolate Windows Manager to one folder (and the test registry key).\n\
--computer        Work on the whole computer (isolation off).\n\
--config <file>   Use this settings file instead of windows-manager.ini beside the program.\n\n\
Without options windows-manager.ini decides (isolation = on/off, folder = ..., theme = ...),\n\
then the saved choice; with none, the whole computer (isolation off).";

/// The window title: names the scope, so an isolated session is obvious at a glance.
pub fn window_title(scope: &wm_core::scope::Scope) -> String {
    match scope.folder_path() {
        Some(f) => format!("{} — isolated to {}", crate::APP_TITLE, f.display()),
        None => format!("{} — whole computer", crate::APP_TITLE),
    }
}

/// The scope badge on the navigation pane: a heading and the place it covers.
pub fn scope_badge(scope: &wm_core::scope::Scope) -> String {
    match scope.folder_path() {
        Some(f) => format!("Isolated to a folder\n{}", f.display()),
        None => "Whole computer\nAll drives and the registry".to_owned(),
    }
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--scope" => {
                let folder = it.next().ok_or("--scope needs a folder")?;
                out.scope_folder = Some(PathBuf::from(folder));
            }
            "--computer" => out.computer = true,
            "--config" => out.config = Some(PathBuf::from(it.next().ok_or("--config needs a file")?)),
            "--help" | "-h" | "/?" => return Err(USAGE.into()),
            other => return Err(format!("Unknown option {other}.\n\n{USAGE}")),
        }
    }
    if out.computer && out.scope_folder.is_some() {
        return Err("Choose either --scope or --computer.".into());
    }
    Ok(out)
}

/// Days since 1970-01-01 to a civil date (proleptic Gregorian).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Unix milliseconds as local `YYYY-MM-DD HH:MM`.
pub fn unix_ms_text(ms: i64, utc_offset_minutes: i64) -> String {
    let minutes = ms.div_euclid(60_000) + utc_offset_minutes;
    let (days, rest) = (minutes.div_euclid(1440), minutes.rem_euclid(1440));
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rest / 60, rest % 60)
}

/// A FILETIME (100 ns since 1601 UTC) as local `YYYY-MM-DD HH:MM`.
pub fn filetime_text(ft: i64, utc_offset_minutes: i64) -> String {
    unix_ms_text(ft / 10_000 - 11_644_473_600_000, utc_offset_minutes)
}

pub fn size_text(bytes: Option<i64>) -> String {
    bytes.map(|b| human(b.max(0) as u64)).unwrap_or_default()
}

pub fn hit_row(h: &Hit, offset: i64) -> Vec<String> {
    vec![
        h.name.clone(),
        h.location.clone(),
        h.category.label().to_owned(),
        size_text(h.size),
        h.modified_ft.map(|f| filetime_text(f, offset)).unwrap_or_default(),
        h.detail.clone(),
    ]
}

pub fn app_row(a: &LibraryEntry) -> Vec<String> {
    vec![
        format!("{}{}", if a.is_favourite { "★ " } else { "" }, a.name),
        a.publisher.clone(),
        a.version.clone(),
        kind_text(&a.install_kind).to_owned(),
        if a.scope == "user" { "This user".into() } else { "All users".into() },
        size_text(a.size_bytes),
        a.install_location.clone(),
        match &a.uninstall {
            Some(u) if u.supported => "Available".into(),
            Some(u) => format!("Not supported: {}", u.reason.clone().unwrap_or_default()),
            None => "—".into(),
        },
    ]
}

pub fn kind_text(kind: &str) -> &'static str {
    match kind {
        "msi" => "Windows Installer",
        "msix" => "Store / MSIX",
        "win32" => "Desktop program",
        "portable" => "Portable",
        "dependency" => "Update or dependency",
        "system_component" => "System component",
        _ => "Other",
    }
}

/// Applications whose name, publisher or folder contains `filter` (case-insensitive).
pub fn filter_apps<'a>(apps: &'a [LibraryEntry], filter: &str) -> Vec<&'a LibraryEntry> {
    let f = filter.trim().to_lowercase();
    apps.iter()
        .filter(|a| f.is_empty() || a.name.to_lowercase().contains(&f) || a.publisher.to_lowercase().contains(&f) || a.install_location.to_lowercase().contains(&f))
        .collect()
}

/// Plan columns: Target (with the item's icon), Include, Kind, Confidence, Size, Evidence, Note.
pub fn plan_row(i: &PlanItem) -> Vec<String> {
    vec![
        i.target.clone(),
        if i.selected { "Yes".into() } else if i.confidence.selectable() { "No".into() } else { "—".into() },
        i.kind.label().to_owned(),
        i.confidence.label().to_owned(),
        i.size.map(human).unwrap_or_default(),
        i.evidence.join("; "),
        i.note.clone().unwrap_or_default(),
    ]
}

/// Includes or excludes several plan rows at once. Returns how many rows changed and, for each
/// row that could not change, its target and the reason.
pub fn set_included(plan: &mut Plan, rows: &[usize], include: bool) -> (usize, Vec<String>) {
    let mut changed = 0;
    let mut refused = Vec::new();
    for &i in rows {
        let Some(before) = plan.items.get(i).map(|x| x.selected) else { continue };
        if before == include {
            continue;
        }
        match plan.select(i, include) {
            Ok(()) => changed += 1,
            Err(e) => refused.push(format!("{} — {e}", plan.items[i].target)),
        }
    }
    (changed, refused)
}

/// A checkbox click or the space bar: includes the rows unless every one that can be included
/// already is, in which case they are excluded.
pub fn toggle_included(plan: &mut Plan, rows: &[usize]) -> (usize, Vec<String>) {
    let all_in = rows.iter().filter_map(|&i| plan.items.get(i)).filter(|x| x.confidence.selectable() && x.action != Action::Skip).all(|x| x.selected);
    set_included(plan, rows, !all_in)
}

/// The message after a multi-row change that was partly refused.
pub fn refused_text(changed: usize, refused: &[String]) -> Option<String> {
    if refused.is_empty() {
        return None;
    }
    let mut text = format!("{changed} item{} changed. {} could not be:\n\n", if changed == 1 { "" } else { "s" }, refused.len());
    for r in refused.iter().take(10) {
        text += &format!("• {r}\n");
    }
    if refused.len() > 10 {
        text += &format!("… and {} more.", refused.len() - 10);
    }
    Some(text.trim_end().to_owned())
}

/// Which of the selected applications can be uninstalled one after another: those with a
/// supported uninstaller, each once, in the order selected. Returns their positions in
/// `entries` and, for the rest, "Name — why not".
pub fn uninstall_queue(entries: &[&LibraryEntry]) -> (Vec<usize>, Vec<String>) {
    let mut queued: Vec<usize> = Vec::new();
    let mut skipped = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        if queued.iter().any(|&q| entries[q].id == e.id) {
            continue;
        }
        match &e.uninstall {
            None => skipped.push(format!("{} — no uninstaller is registered", e.name)),
            Some(u) if !u.supported => skipped.push(format!("{} — {}", e.name, u.reason.clone().unwrap_or_else(|| "its uninstaller is not supported".into()))),
            Some(_) => queued.push(i),
        }
    }
    (queued, skipped)
}

fn uninstall_how(e: &LibraryEntry) -> &'static str {
    match e.uninstall.as_ref().map(|u| u.kind.as_str()) {
        Some("msi") => "Windows Installer",
        Some("msix") => "app package",
        _ if e.scope == "user" => "its uninstaller, as you",
        _ => "its uninstaller",
    }
}

/// The question before several uninstallers run.
pub fn uninstall_confirmation(entries: &[&LibraryEntry], queued: &[usize], skipped: &[String]) -> String {
    let mut text = format!("Uninstall {} applications, one after another?\n\n", queued.len());
    for &i in queued.iter().take(15) {
        text += &format!("• {} ({})\n", entries[i].name, uninstall_how(entries[i]));
    }
    if queued.len() > 15 {
        text += &format!("… and {} more\n", queued.len() - 15);
    }
    if !skipped.is_empty() {
        text += &format!("\nNot included ({}):\n", skipped.len());
        for r in skipped.iter().take(8) {
            text += &format!("• {r}\n");
        }
        if skipped.len() > 8 {
            text += &format!("… and {} more\n", skipped.len() - 8);
        }
    }
    text += "\nEach uninstaller may show its own window and questions. The next one starts when the current one has finished; \
             \"Stop after this one\" ends the queue early. This cannot be undone by Windows Manager. Afterwards each application is checked; \
             Windows Manager never switches to manual removal by itself.";
    text
}

/// One finished queue item: its name and what happened.
pub type QueueResult = (String, Result<String, String>);

/// Runs a queue one item at a time. `stop` is checked before each item, so "stop after this
/// one" lets the current item finish and starts no more. `progress` gets (position from 1,
/// total, name) before each item. Returns each item's result and the names never started.
pub fn run_queue<R>(
    items: &[R],
    name: impl Fn(&R) -> String,
    stop: &std::sync::atomic::AtomicBool,
    mut progress: impl FnMut(usize, usize, &str),
    mut run: impl FnMut(&R) -> Result<String, String>,
) -> (Vec<QueueResult>, Vec<String>) {
    let mut results = Vec::new();
    let mut not_started = Vec::new();
    for (n, item) in items.iter().enumerate() {
        let label = name(item);
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            not_started.push(label);
            continue;
        }
        progress(n + 1, items.len(), &label);
        results.push((label, run(item)));
    }
    (results, not_started)
}

/// The report after a queue: one line per application, and what was not started.
pub fn uninstall_report(results: &[QueueResult], not_started: &[String]) -> String {
    let done = results.iter().filter(|(_, r)| r.is_ok()).count();
    let mut text = format!("{done} of {} uninstallers ran.\n\n", results.len() + not_started.len());
    for (name, r) in results {
        match r {
            Ok(m) => text += &format!("• {name}: {m}\n"),
            Err(e) => text += &format!("• {name}: not run — {e}\n"),
        }
    }
    if !not_started.is_empty() {
        text += &format!("\nStopped before: {}.", not_started.join(", "));
    }
    text.trim_end().to_owned()
}

pub fn plan_summary(p: &Plan) -> String {
    let selected = p.selected().count();
    format!(
        "{} — {} ({} mode). {} of {} items ticked, {} to quarantine. Tick the boxes, or select several rows (Shift or Ctrl+click, Ctrl+A for all) and use Include or Exclude; low-confidence, shared and protected items cannot be ticked.",
        p.application_name,
        p.strategy.label(),
        p.mode.label(),
        selected,
        p.items.len(),
        human(p.selected_bytes())
    )
}

/// History columns: Target (with the item's icon), Status, Application, When, Kind, Job, Restorable.
pub fn history_row(h: &HistoryItem, offset: i64) -> Vec<String> {
    vec![
        h.target.clone(),
        status_text(&h.status).to_owned(),
        h.application.clone(),
        unix_ms_text(h.when_ms, offset),
        h.kind.clone(),
        h.job_id.to_string(),
        if h.restorable { "Yes".into() } else { "No".into() },
    ]
}

pub fn status_text(s: &str) -> &'static str {
    match s {
        "done" => "Removed (in quarantine)",
        "failed" => "Failed",
        "restored" => "Restored",
        "restart_pending" => "Deleted at restart",
        "pending" => "Pending",
        "skipped" => "Skipped",
        _ => "Unknown",
    }
}

/// What the removal planner needs to know about a library entry.
pub fn facts_for(entry: &LibraryEntry, identity_key: Option<&str>) -> AppFacts {
    let primary_exe = match &entry.launch {
        Some(Launch::Executable { path, .. }) => Some(PathBuf::from(path)),
        _ => None,
    };
    let install_location = (!entry.install_location.is_empty())
        .then(|| PathBuf::from(&entry.install_location))
        .or_else(|| (entry.install_kind == "portable").then(|| primary_exe.as_deref().and_then(Path::parent).map(Path::to_path_buf)).flatten());
    AppFacts {
        id: Some(entry.id),
        name: entry.name.clone(),
        publisher: (!entry.publisher.is_empty()).then(|| entry.publisher.clone()),
        install_location,
        install_kind: entry.install_kind.clone(),
        primary_exe,
        registration: identity_key.and_then(wm_removal::official::registration_of),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn arguments() {
        assert_eq!(parse_args(&[]).unwrap(), Args::default());
        assert_eq!(parse_args(&s(&["--scope", r"C:\Test"])).unwrap().scope_folder, Some(PathBuf::from(r"C:\Test")));
        assert!(parse_args(&s(&["--computer"])).unwrap().computer);
        assert!(parse_args(&s(&["--scope"])).is_err());
        assert!(parse_args(&s(&["--scope", "x", "--computer"])).is_err());
        assert!(parse_args(&s(&["--delete-everything"])).unwrap_err().contains("Unknown option"));
        let a = parse_args(&s(&["--config", r"D:\wm.ini", "--computer"])).unwrap();
        assert_eq!((a.config, a.computer), (Some(PathBuf::from(r"D:\wm.ini")), true));
        assert!(parse_args(&s(&["--config"])).is_err());
    }

    #[test]
    fn times() {
        assert_eq!(unix_ms_text(0, 0), "1970-01-01 00:00");
        assert_eq!(unix_ms_text(1_798_243_200_000, 60), "2026-12-26 01:00");
        assert_eq!(unix_ms_text(951_782_400_000, 0), "2000-02-29 00:00");
        assert_eq!(filetime_text(116_444_736_000_000_000, 0), "1970-01-01 00:00");
        assert_eq!(unix_ms_text(-60_000, 0), "1969-12-31 23:59");
    }

    fn entry(kind: &str, location: &str, launch: Option<Launch>) -> LibraryEntry {
        LibraryEntry {
            id: 7,
            name: "Contoso".into(),
            publisher: String::new(),
            version: "1".into(),
            architecture: "x64".into(),
            scope: "user".into(),
            install_kind: kind.into(),
            install_location: location.into(),
            install_date: String::new(),
            size_bytes: Some(2048),
            icon_source: None,
            is_favourite: true,
            launch,
            uninstall: None,
        }
    }

    #[test]
    fn several_applications_queue_for_uninstalling() {
        use wm_apps::inventory::UninstallEntry;
        let with = |id: i64, name: &str, kind: &str, supported: bool, scope: &str| LibraryEntry {
            id,
            name: name.into(),
            scope: scope.into(),
            uninstall: Some(UninstallEntry {
                kind: kind.into(),
                raw_command: None,
                executable: None,
                arguments: None,
                supported,
                reason: (!supported).then(|| "the command line could not be checked".into()),
            }),
            ..entry("installed", "", None)
        };
        let a = with(1, "Alpha", "msi", true, "machine");
        let b = LibraryEntry { id: 2, name: "Beta".into(), ..entry("installed", "", None) };
        let c = with(3, "Gamma", "executable", false, "machine");
        let d = with(4, "Delta", "executable", true, "user");
        let e = with(5, "Epsilon", "msix", true, "user");
        let list = [&a, &b, &c, &d, &a, &e];
        let (queued, skipped) = uninstall_queue(&list);
        assert_eq!(queued, [0, 3, 5], "supported ones, each once, in order");
        assert_eq!(skipped, ["Beta — no uninstaller is registered", "Gamma — the command line could not be checked"]);
        let q = uninstall_confirmation(&list, &queued, &skipped);
        assert!(q.starts_with("Uninstall 3 applications, one after another?"), "{q}");
        assert!(q.contains("• Alpha (Windows Installer)") && q.contains("• Delta (its uninstaller, as you)") && q.contains("• Epsilon (app package)"), "{q}");
        assert!(q.contains("Not included (2):") && q.contains("Stop after this one"), "{q}");
        // The queue runs in order and "stop after this one" lets the current one finish.
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut seen = Vec::new();
        let (results, not_started) = run_queue(&["A", "B", "C"], |s| s.to_string(), &stop, |n, t, s| seen.push(format!("{n}/{t} {s}")), |s| if *s == "B" { Err("no".into()) } else { Ok("gone".into()) });
        assert_eq!(seen, ["1/3 A", "2/3 B", "3/3 C"]);
        assert_eq!((results.len(), results[1].1.clone(), not_started.len()), (3, Err("no".to_string()), 0));
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (results, not_started) = run_queue(&["A", "B", "C"], |s| s.to_string(), &stop, |_, _, _| {}, |_| {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok("gone".into())
        });
        assert_eq!((results.len(), not_started), (1, vec!["B".to_string(), "C".to_string()]));
        let r = uninstall_report(&[("Alpha".into(), Ok("Removed; the registration is gone.".into())), ("Delta".into(), Err("no executable".into()))], &["Epsilon".into()]);
        assert_eq!(r, "1 of 3 uninstallers ran.\n\n• Alpha: Removed; the registration is gone.\n• Delta: not run — no executable\n\nStopped before: Epsilon.");
    }

    #[test]
    fn facts_and_rows() {
        let portable = entry("portable", "", Some(Launch::Executable { path: r"C:\Tools\c.exe".into(), arguments: String::new(), working_directory: None }));
        let f = facts_for(&portable, None);
        assert_eq!(f.install_location, Some(PathBuf::from(r"C:\Tools")));
        assert_eq!(f.primary_exe, Some(PathBuf::from(r"C:\Tools\c.exe")));
        assert_eq!(f.publisher, None);
        let installed = entry("win32", r"C:\Program Files\Contoso", None);
        let f = facts_for(&installed, Some(r"arp:CurrentUser:S-1-5-21-1:64:Contoso"));
        assert_eq!(f.install_location, Some(PathBuf::from(r"C:\Program Files\Contoso")));
        assert!(f.registration.is_some());
        let row = app_row(&installed);
        assert_eq!(row[0], "★ Contoso");
        assert_eq!(row[4], "This user");
        assert_eq!(row[5], "2.0 KB");
        let apps = vec![installed.clone(), entry("msi", r"D:\Other", None)];
        assert_eq!(filter_apps(&apps, "other").len(), 1);
        assert_eq!(filter_apps(&apps, "").len(), 2);
    }

    #[test]
    fn several_plan_rows_change_at_once() {
        use wm_removal::model::{Confidence, Mode, Strategy, TargetKind};
        let mut plan = Plan {
            application_id: None,
            application_name: "X".into(),
            mode: Mode::Standard,
            strategy: Strategy::Manual,
            items: vec![
                PlanItem::new(TargetKind::Directory, r"C:\T\X", Confidence::Confirmed, vec![]),
                PlanItem::new(TargetKind::Directory, r"C:\T\Data\X", Confidence::Medium, vec![]),
                PlanItem::new(TargetKind::Directory, r"C:\T\Common", Confidence::Low, vec![]),
                PlanItem::new(TargetKind::File, r"C:\T\x.log", Confidence::Medium, vec![]),
            ],
        };
        let selected = |p: &Plan| p.items.iter().map(|i| i.selected).collect::<Vec<_>>();
        assert_eq!(selected(&plan), [true, false, false, false]);
        // Include everything: the low-confidence row is refused and named.
        let (changed, refused) = set_included(&mut plan, &[0, 1, 2, 3, 99], true);
        assert_eq!((changed, refused.len()), (2, 1));
        assert!(refused[0].starts_with(r"C:\T\Common — "), "{refused:?}");
        assert_eq!(selected(&plan), [true, true, false, true]);
        let text = refused_text(changed, &refused).unwrap();
        assert!(text.starts_with("2 items changed. 1 could not be:"), "{text}");
        assert_eq!(refused_text(3, &[]), None);
        // Toggling rows that are all in takes them out; a mixed set comes in.
        assert_eq!(toggle_included(&mut plan, &[0, 1, 2]), (2, vec![]));
        assert_eq!(selected(&plan), [false, false, false, true]);
        assert_eq!(toggle_included(&mut plan, &[1, 3]).0, 1);
        assert_eq!(selected(&plan), [false, true, false, true]);
        assert_eq!(set_included(&mut plan, &[0, 1, 2, 3], false), (2, vec![]));
        assert_eq!(plan.selected().count(), 0);
    }

    #[test]
    fn removal_rows_lead_with_the_target() {
        let item = HistoryItem {
            item_id: 1,
            job_id: 7,
            application: "Contoso".into(),
            mode: "standard".into(),
            strategy: "leftovers".into(),
            when_ms: 0,
            kind: "directory".into(),
            target: r"C:\WMTest\Contoso".into(),
            status: "done".into(),
            restorable: true,
        };
        let row = history_row(&item, 0);
        assert_eq!(row.len(), 7);
        assert_eq!((row[0].as_str(), row[1].as_str(), row[5].as_str()), (r"C:\WMTest\Contoso", "Removed (in quarantine)", "7"));
    }

    #[test]
    fn title_names_the_scope() {
        assert!(window_title(&wm_core::scope::Scope::Computer).ends_with("whole computer"));
        let isolated = wm_core::scope::Scope::folder(r"C:\WMTest");
        assert!(window_title(&isolated).ends_with(r"isolated to C:\WMTest"));
        assert_eq!(scope_badge(&isolated), "Isolated to a folder\nC:\\WMTest");
        assert!(scope_badge(&wm_core::scope::Scope::Computer).starts_with("Whole computer\n"));
    }
}
