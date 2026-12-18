//! Builds a dry-run removal plan from several ownership signals. Nothing is changed here.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use wm_core::{PathGuard, RegistryGuard, RegistryPath, Scope};
use wm_windows_api::manage::{ProcessInfo, ServiceInfo};
use wm_windows_api::registry::View;

use crate::model::{Confidence, Mode, Plan, PlanItem, Strategy, TargetKind};

/// What is known about the application being removed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppFacts {
    pub id: Option<i64>,
    pub name: String,
    pub publisher: Option<String>,
    pub install_location: Option<PathBuf>,
    /// `win32`, `msi`, `msix`, `portable`, …
    pub install_kind: String,
    /// The program a shortcut or the inventory launches.
    pub primary_exe: Option<PathBuf>,
    /// The Apps & Features registration (`HKEY_…\…\Uninstall\<key>`), if any.
    pub registration: Option<(RegistryPath, View)>,
}

/// The surroundings the planner consults.
pub struct Environment<'a> {
    pub scope: &'a Scope,
    pub paths: &'a PathGuard,
    pub registry: &'a RegistryGuard,
    /// Index connection (sizes, name matches, shortcuts).
    pub index: &'a Connection,
    /// Install locations of every other present application.
    pub other_locations: Vec<(String, PathBuf)>,
    pub processes: Vec<ProcessInfo>,
    pub services: Vec<ServiceInfo>,
    /// Where application data usually lives (computer scope): AppData, ProgramData, …
    pub data_roots: Vec<PathBuf>,
    /// User document folders, never planned for removal.
    pub user_data_roots: Vec<PathBuf>,
}

impl std::fmt::Debug for Environment<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Environment").field("scope", &self.scope).finish_non_exhaustive()
    }
}

fn fold(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

/// `inner` is `outer` or below it.
pub fn within(inner: &Path, outer: &Path) -> bool {
    let (i, o) = (fold(inner), fold(outer));
    !o.is_empty() && (i == o || i.starts_with(&format!("{o}\\")))
}

pub(crate) fn names_match(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let (a, b) = (norm(a), norm(b));
    a.len() >= 3 && a == b
}

/// Bytes stored below a directory, from the index (`None` if it is not indexed).
pub fn indexed_size(conn: &Connection, dir: &Path) -> Option<u64> {
    let f = fold(dir);
    conn.query_row(
        "SELECT sum(o.size), count(*) FROM filesystem_entries e
         JOIN filesystem_objects o ON o.id = e.object_id
         JOIN directory_paths dp ON dp.entry_id = e.parent_id
         WHERE o.is_directory = 0 AND (dp.path_folded = ?1 OR substr(dp.path_folded, 1, length(?1) + 1) = ?1 || '\\')",
        [&f],
        |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?)),
    )
    .ok()
    .and_then(|(s, n)| (n > 0).then(|| s.unwrap_or(0) as u64))
}

/// Bytes stored at or below a path on disk, not following links.
pub fn indexed_size_fs(p: &Path) -> u64 {
    let Ok(m) = std::fs::symlink_metadata(p) else { return 0 };
    if !m.is_dir() {
        return m.len();
    }
    let mut total = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
            if m.is_dir() {
                stack.push(e.path());
            } else if m.is_file() {
                total += m.len();
            }
        }
    }
    total
}

fn file_size(p: &Path) -> Option<u64> {
    std::fs::symlink_metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// Applies the path guard: refused paths stay in the plan as protected, with the reason.
fn guarded(env: &Environment<'_>, item: PlanItem) -> PlanItem {
    match env.paths.check(Path::new(&item.target)) {
        Ok(_) => {
            if env.user_data_roots.iter().any(|u| within(Path::new(&item.target), u)) {
                item.excluded("user documents are kept", Confidence::Protected)
            } else {
                item
            }
        }
        Err(r) => item.excluded(r.to_string(), Confidence::Protected),
    }
}

pub(crate) fn guarded_registry(env: &Environment<'_>, item: PlanItem, path: &RegistryPath, deleting_key: bool) -> PlanItem {
    match env.registry.check(path, deleting_key) {
        Ok(()) => item,
        Err(r) => item.excluded(r.to_string(), Confidence::Protected),
    }
}

pub fn plan(app: &AppFacts, env: &Environment<'_>, mode: Mode, strategy: Strategy) -> Result<Plan, String> {
    if strategy == Strategy::Manual && !mode.allows_manual() {
        return Err("manual removal needs Advanced or Force mode".into());
    }
    if strategy == Strategy::Official {
        return Err("the official uninstaller is run directly, not planned".into());
    }
    let mut items: Vec<PlanItem> = Vec::new();
    let location = app.install_location.clone().filter(|l| l.as_os_str().len() > 3 && l.is_dir());

    // 1. The installation folder.
    if let Some(loc) = &location {
        let others: Vec<&(String, PathBuf)> =
            env.other_locations.iter().filter(|(_, o)| within(o, loc) || within(loc, o)).collect();
        let mut evidence = vec![format!("registered install location of {}", app.name)];
        let confidence = if app.install_kind == "portable" {
            evidence = vec![format!("folder of the program {}", app.primary_exe.as_deref().unwrap_or(loc).display())];
            let named = loc.file_name().is_some_and(|n| names_match(&n.to_string_lossy(), &app.name));
            if named { Confidence::High } else { Confidence::Medium }
        } else {
            Confidence::Confirmed
        };
        let mut item = PlanItem::new(TargetKind::Directory, loc.to_string_lossy(), confidence, evidence);
        item.size = indexed_size(env.index, loc);
        if let Some((name, _)) = others.first() {
            item = item.excluded(format!("also holds {name}"), Confidence::Shared);
        }
        let folder_item = guarded(env, item);
        let folder_selectable = folder_item.confidence.selectable();
        items.push(folder_item);
        // A portable program whose folder cannot be taken whole: the program file itself.
        if app.install_kind == "portable"
            && let Some(exe) = &app.primary_exe
            && (!folder_selectable || confidence != Confidence::High)
        {
            let mut f = PlanItem::new(TargetKind::File, exe.to_string_lossy(), Confidence::Confirmed, vec!["the application's program file".into()]);
            f.size = file_size(exe);
            items.push(guarded(env, f));
        }
    } else if let Some(exe) = &app.primary_exe
        && exe.is_file()
    {
        let mut f = PlanItem::new(TargetKind::File, exe.to_string_lossy(), Confidence::Confirmed, vec!["the application's program file".into()]);
        f.size = file_size(exe);
        items.push(guarded(env, f));
    }

    // 2. Data folders named after the application (never by name alone).
    let mut roots: Vec<PathBuf> = match env.scope {
        Scope::Folder(f) => vec![f.folder.clone()],
        Scope::Computer => env.data_roots.clone(),
    };
    roots.retain(|r| r.is_dir());
    // "contoso-tool" also finds folders named "contoso tool" and "contosotool".
    let lower = app.name.to_lowercase();
    let spaced = lower.replace(['-', '_', '.'], " ");
    let joined: String = lower.chars().filter(|c| c.is_alphanumeric()).collect();
    for root in &roots {
        let mut stmt = env
            .index
            .prepare(
                "SELECT dp.path_folded, e.name FROM filesystem_entries e
                 JOIN filesystem_objects o ON o.id = e.object_id
                 JOIN directory_paths dp ON dp.entry_id = e.parent_id
                 WHERE o.is_directory = 1 AND e.name_folded IN (?1, ?3, ?4)
                   AND (dp.path_folded = ?2 OR substr(dp.path_folded, 1, length(?2) + 1) = ?2 || '\\')
                 LIMIT 50",
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<(String, String)> = stmt
            .query_map(rusqlite::params![app.name.to_lowercase(), fold(root), spaced, joined], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        for (parent, name) in rows {
            let path = PathBuf::from(&parent).join(&name);
            let path = std::fs::canonicalize(&path).map(|p| wm_windows_api::fs::strip_verbatim(&p)).unwrap_or(path);
            if location.as_ref().is_some_and(|l| within(&path, l)) || items.iter().any(|i| within(&path, Path::new(&i.target))) {
                continue;
            }
            let parent_name = Path::new(&parent).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            let data_parent = ["appdata", "roaming", "local", "locallow", "programdata", "application data"].contains(&parent_name.as_str());
            let publisher_parent = app.publisher.as_deref().is_some_and(|p| names_match(p, &parent_name));
            let (confidence, evidence) = if data_parent || publisher_parent {
                (Confidence::Medium, vec![format!("named {name} inside an application-data folder ({parent_name})")])
            } else {
                (Confidence::Low, vec![format!("named {name}; a matching name alone does not prove ownership")])
            };
            let mut item = PlanItem::new(TargetKind::Directory, path.to_string_lossy(), confidence, evidence);
            item.size = indexed_size(env.index, &path);
            if let Some((other, _)) = env.other_locations.iter().find(|(_, o)| within(o, &path)) {
                item = item.excluded(format!("also holds {other}"), Confidence::Shared);
            }
            items.push(guarded(env, item));
        }
    }

    // 3. Shortcuts pointing at the application (indexed .lnk files in the scope).
    let _com = wm_windows_api::shell::ComApartment::initialise().ok();
    if let Some(target_root) = location.clone().or_else(|| app.primary_exe.clone()) {
        let shortcut_roots: Vec<PathBuf> = match env.scope {
            Scope::Folder(f) => vec![f.folder.clone()],
            Scope::Computer => {
                use wm_windows_api::known_folders::{KnownFolder, known_folder};
                [KnownFolder::Programs, KnownFolder::CommonPrograms, KnownFolder::Desktop, KnownFolder::PublicDesktop]
                    .into_iter()
                    .filter_map(|k| known_folder(k).ok())
                    .collect()
            }
        };
        for root in shortcut_roots {
            let mut stmt = env
                .index
                .prepare(
                    "SELECT dp.path_folded, e.name FROM filesystem_entries e
                     JOIN directory_paths dp ON dp.entry_id = e.parent_id
                     WHERE e.extension = 'lnk' AND (dp.path_folded = ?1 OR substr(dp.path_folded, 1, length(?1) + 1) = ?1 || '\\')
                     LIMIT 2000",
                )
                .map_err(|e| e.to_string())?;
            let rows: Vec<(String, String)> = stmt
                .query_map([fold(&root)], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?;
            for (dir, name) in rows {
                let lnk = PathBuf::from(&dir).join(&name);
                let Ok(info) = wm_windows_api::shell::read_shortcut(&lnk) else { continue };
                let Some(target) = info.target else { continue };
                if within(&target, &target_root) && !items.iter().any(|i| within(&lnk, Path::new(&i.target))) {
                    let lnk = std::fs::canonicalize(&lnk).map(|p| wm_windows_api::fs::strip_verbatim(&p)).unwrap_or(lnk);
                    let mut item = PlanItem::new(TargetKind::Shortcut, lnk.to_string_lossy(), Confidence::High, vec![format!("shortcut to {}", target.display())]);
                    item.size = file_size(&lnk);
                    items.push(guarded(env, item));
                }
            }
        }
    }

    // 4. File associations, context-menu entries and COM registrations.
    let refs = crate::classes::References::new(app, location.as_deref(), &env.other_locations);
    crate::classes::plan(app, env, &refs, &mut items);
    // Scheduled tasks that start it.
    crate::scheduled::plan(app, env, &refs, &mut items);
    let class_roots = crate::classes::root_paths(env.scope);

    // 5. Other registry keys.
    let loc_text = location.as_ref().map(|l| fold(l));
    let mut registry_candidates: Vec<(RegistryPath, View)> = Vec::new();
    match env.scope {
        // Keys below the association root were judged above, by what they register.
        Scope::Folder(f) => registry_candidates
            .extend(scope_keys(&f.registry_key).into_iter().filter(|(p, _)| !class_roots.iter().any(|r| p.is_within(r)))),
        Scope::Computer => {
            // Names that are not a single key name (empty, or containing a separator) are skipped.
            let single = |n: &str| !n.trim().is_empty() && !n.contains('\\');
            for hive in ["HKCU", "HKLM"] {
                if let Some(p) = &app.publisher
                    && single(p)
                    && single(&app.name)
                    && let Ok(path) = RegistryPath::parse(&format!(r"{hive}\Software\{p}\{}", app.name))
                {
                    registry_candidates.push((path, View::Native));
                }
                if single(&app.name)
                    && let Ok(path) = RegistryPath::parse(&format!(r"{hive}\Software\{}", app.name))
                {
                    registry_candidates.push((path, View::Native));
                }
            }
        }
    }
    for (path, view) in registry_candidates {
        let root = crate::backup::api_root(path.hive);
        let Ok(Some(key)) = wm_windows_api::registry::open(root, &path.subkey(), view) else { continue };
        let named = path.components.last().is_some_and(|n| names_match(n, &app.name));
        let references = loc_text.as_ref().is_some_and(|l| {
            key.values().unwrap_or_default().iter().any(|v| v.as_text().is_some_and(|t| t.to_lowercase().contains(l.as_str())))
        });
        if !named && !references {
            continue;
        }
        let (confidence, evidence) = match (named, references) {
            (true, true) => (Confidence::High, vec!["named after the application and refers to its folder".to_owned()]),
            (false, true) => (Confidence::Medium, vec!["a value refers to the application's folder".to_owned()]),
            _ => (Confidence::Low, vec!["named after the application; a matching name alone does not prove ownership".to_owned()]),
        };
        let item = PlanItem::new(TargetKind::RegistryKey, registry_target(&path, view), confidence, evidence);
        items.push(guarded_registry(env, item, &path, true));
    }
    if strategy == Strategy::Manual
        && let Some((reg, view)) = &app.registration
    {
        let item = PlanItem::new(TargetKind::RegistryKey, registry_target(reg, *view), Confidence::Confirmed, vec!["the application's Apps & Features registration".into()]);
        items.push(guarded_registry(env, item, reg, true));
    }

    // 6. Running programs from the installation.
    if let Some(root) = location.clone().or_else(|| app.primary_exe.clone()) {
        for p in &env.processes {
            if let Some(image) = &p.image
                && within(image, &root)
            {
                let mut item = PlanItem::new(TargetKind::Process, p.pid.to_string(), Confidence::Confirmed, vec![format!("{} runs from {}", p.name, image.display())]);
                item.note = Some(image.to_string_lossy().into_owned());
                items.push(guarded_process(env, item, image));
            }
        }
        // 7. Services that run the application's programs.
        for s in &env.services {
            let image = s.image_path.as_deref().map(|i| i.trim_start_matches('"').split('"').next().unwrap_or(i).to_owned());
            if let Some(image) = image
                && within(Path::new(&image), &root)
            {
                let mut item = PlanItem::new(TargetKind::Service, s.name.clone(), Confidence::High, vec![format!("service {} runs {image}", s.display_name)]);
                if !mode.allows_services() {
                    item = item.excluded("stopping services needs Advanced or Force mode", Confidence::Low);
                }
                items.push(guarded_process(env, item, Path::new(&image)));
            }
        }
    }

    items.sort_by_key(|i| (i.kind.order(), i.confidence, i.target.to_lowercase()));
    Ok(Plan { application_id: app.id, application_name: app.name.clone(), mode, strategy, items })
}

fn guarded_process(env: &Environment<'_>, item: PlanItem, image: &Path) -> PlanItem {
    match env.paths.check(image) {
        Ok(_) => item,
        Err(r) => item.excluded(format!("the program is outside what may be changed: {r}"), Confidence::Protected),
    }
}

fn scope_keys(root: &RegistryPath) -> Vec<(RegistryPath, View)> {
    // Every key below the isolated test key (bounded).
    let mut out = Vec::new();
    let api = crate::backup::api_root(root.hive);
    let mut stack = vec![root.clone()];
    while let Some(p) = stack.pop() {
        if out.len() > 10_000 {
            break;
        }
        let Ok(Some(k)) = wm_windows_api::registry::open(api, &p.subkey(), View::Native) else { continue };
        for (name, _) in k.subkeys().unwrap_or_default() {
            let child = p.child(&name);
            stack.push(child.clone());
            out.push((child, View::Native));
        }
    }
    out
}

/// Display form of a registry target (with the view when it is the 32-bit one).
pub fn registry_target(path: &RegistryPath, view: View) -> String {
    if view == View::Wow32 { format!("{path} (32-bit view)") } else { path.to_string() }
}

/// Parses [`registry_target`] back.
pub fn parse_registry_target(text: &str) -> Result<(RegistryPath, View), String> {
    match text.strip_suffix(" (32-bit view)") {
        Some(rest) => Ok((RegistryPath::parse(rest)?, View::Wow32)),
        None => Ok((RegistryPath::parse(text)?, View::Native)),
    }
}
