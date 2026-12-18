//! File associations, context-menu entries and COM registrations that refer to the application,
//! found below the file-association roots (`…\Software\Classes`). Only what names the
//! application's own files is proposed; shared file types keep their keys and lose only the
//! values that name a removed ProgID.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use wm_core::{RegistryPath, Scope};
use wm_windows_api::registry::{self, Key, View};

use crate::model::{Confidence, PlanItem, TargetKind};
use crate::planner::{AppFacts, Environment, guarded_registry, registry_target, within};

/// Shell registrations that apply to every file, folder or drive; applications add verbs and
/// handlers below them.
const SHARED_SUBTREES: &[&str] = &["*", "AllFilesystemObjects", "Directory", r"Directory\Background", "Drive", "Folder", "DesktopBackground"];

/// Registration containers that are not ProgIDs.
const CONTAINERS: &[&str] = &["CLSID", "TypeLib", "AppID", "Interface", "MIME", "Installer", "Applications", "SystemFileAssociations"];

/// Paths that count as the application's, and other applications' install locations.
#[derive(Debug)]
pub(crate) struct References {
    /// Folded path and whether it is a file (a space may follow it in a command line).
    own: Vec<(String, bool)>,
    others: Vec<(String, String)>,
}

fn fold(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

/// Whether `text` names `root` or a path below it (not a longer name that starts the same).
fn mentions(text: &str, root: &str, file: bool) -> bool {
    if root.len() < 4 {
        return false;
    }
    let t = wm_windows_api::shell::expand_environment(text).to_lowercase().replace('/', "\\");
    let mut start = 0;
    while let Some(pos) = t[start..].find(root) {
        let end = start + pos + root.len();
        match t[end..].chars().next() {
            None | Some('\\' | '"' | ',' | ';' | '\'') => return true,
            Some(' ') if file => return true,
            _ => {}
        }
        start = end;
    }
    false
}

impl References {
    pub(crate) fn new(app: &AppFacts, location: Option<&Path>, others: &[(String, PathBuf)]) -> Self {
        let mut own = Vec::new();
        if let Some(l) = location {
            own.push((fold(l), false));
        }
        if let Some(exe) = &app.primary_exe
            && !location.is_some_and(|l| within(exe, l))
        {
            own.push((fold(exe), true));
        }
        // Locations that hold the application, or that it holds, say nothing about others.
        let others = others
            .iter()
            .filter(|(_, o)| !own.iter().any(|(p, _)| within(o, Path::new(p)) || within(Path::new(p), o)))
            .map(|(n, o)| (fold(o), n.clone()))
            .collect();
        Self { own, others }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.own.is_empty()
    }

    pub(crate) fn own(&self, text: &str) -> bool {
        self.own.iter().any(|(p, file)| mentions(text, p, *file))
    }

    pub(crate) fn other(&self, text: &str) -> Option<&str> {
        self.others.iter().find(|(p, _)| mentions(text, p, false)).map(|(_, n)| n.as_str())
    }
}

/// One file-association root and the view it is read in.
struct Root<'a> {
    path: RegistryPath,
    view: View,
    /// The 32-bit view only adds the redirected COM registrations; the rest is shared.
    com_only: bool,
    env: &'a Environment<'a>,
}

impl Root<'_> {
    fn path_of(&self, rel: &str) -> RegistryPath {
        rel.split('\\').filter(|c| !c.is_empty()).fold(self.path.clone(), |p, c| p.child(c))
    }

    fn open(&self, rel: &str) -> Option<Key> {
        let p = self.path_of(rel);
        registry::open(crate::backup::api_root(p.hive), &p.subkey(), self.view).ok().flatten()
    }

    fn subkeys(&self, rel: &str) -> Vec<String> {
        self.open(rel).and_then(|k| k.subkeys().ok()).unwrap_or_default().into_iter().map(|(n, _)| n).collect()
    }

    fn text(&self, rel: &str, value: &str) -> Option<String> {
        self.open(rel)?.value(value).ok().flatten()?.as_text()
    }

    fn key_item(&self, rel: &str, confidence: Confidence, evidence: String) -> PlanItem {
        let path = self.path_of(rel);
        let item = PlanItem::new(TargetKind::RegistryKey, registry_target(&path, self.view), confidence, vec![evidence]);
        guarded_registry(self.env, item, &path, true)
    }

    fn value_item(&self, rel: &str, value: &str, evidence: String) -> PlanItem {
        let path = self.path_of(rel);
        let target = format!("{} [value: {value}]", registry_target(&path, self.view));
        let item = PlanItem::new(TargetKind::RegistryValue, target, Confidence::High, vec![evidence]);
        guarded_registry(self.env, item, &path, false)
    }
}

/// The file-association roots consulted for a scope.
fn roots<'a>(env: &'a Environment<'a>) -> Vec<Root<'a>> {
    let parse = |t: &str| RegistryPath::parse(t).expect("valid constant");
    match env.scope {
        Scope::Folder(f) => vec![Root { path: f.registry_key.child("Classes"), view: View::Native, com_only: false, env }],
        Scope::Computer => vec![
            Root { path: parse(r"HKCU\Software\Classes"), view: View::Native, com_only: false, env },
            Root { path: parse(r"HKLM\SOFTWARE\Classes"), view: View::Native, com_only: false, env },
            Root { path: parse(r"HKLM\SOFTWARE\Classes"), view: View::Wow32, com_only: true, env },
        ],
    }
}

/// The file-association roots as registry paths, so other passes can leave them alone.
pub(crate) fn root_paths(scope: &Scope) -> Vec<RegistryPath> {
    match scope {
        Scope::Folder(f) => vec![f.registry_key.child("Classes")],
        Scope::Computer => [r"HKCU\Software\Classes", r"HKLM\SOFTWARE\Classes", r"HKLM\SOFTWARE\WOW6432Node\Classes"]
            .into_iter()
            .map(|t| RegistryPath::parse(t).expect("valid constant"))
            .collect(),
    }
}

/// Adds the application's associations and COM registrations to `items`.
pub(crate) fn plan(app: &AppFacts, env: &Environment<'_>, refs: &References, items: &mut Vec<PlanItem>) {
    if refs.is_empty() {
        return;
    }
    let exe_name = app.primary_exe.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
    for root in roots(env) {
        if root.open("").is_none() {
            continue;
        }
        let clsids = com_classes(&root, refs, items);
        if root.com_only {
            continue;
        }
        type_libraries(&root, refs, &clsids, items);
        let names = root.subkeys("");
        // ProgIDs that open the application's files.
        let mut progids: HashSet<String> = HashSet::new();
        for name in &names {
            if name.starts_with('.') || is_one_of(name, CONTAINERS) || SHARED_SUBTREES.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                continue;
            }
            let mut texts: Vec<String> = verbs(&root, name).into_iter().map(|(_, c)| c).collect();
            texts.extend(root.text(&format!(r"{name}\DefaultIcon"), ""));
            let own_text = texts.iter().any(|t| refs.own(t));
            let clsid = root.text(&format!(r"{name}\CLSID"), "").map(|c| c.to_lowercase());
            let own_class = clsid.as_ref().is_some_and(|c| clsids.contains_key(c));
            if !own_text && !own_class {
                continue;
            }
            let evidence = if own_text {
                format!("the file type {name} opens with the application's program")
            } else {
                format!("the ProgID {name} names a COM class being removed")
            };
            let mut item = root.key_item(name, Confidence::High, evidence);
            if let Some(other) = texts.iter().find_map(|t| refs.other(t)) {
                item = item.excluded(format!("also opens with {other}"), Confidence::Shared);
            } else {
                progids.insert(name.to_lowercase());
            }
            items.push(item);
        }
        // "Open with" registration under the program's file name.
        if let Some(exe) = &exe_name
            && root.open(&format!(r"Applications\{exe}")).is_some()
        {
            let rel = format!(r"Applications\{exe}");
            let commands: Vec<String> = verbs(&root, &rel).into_iter().map(|(_, c)| c).collect();
            if commands.iter().any(|c| refs.own(c)) && !commands.iter().any(|c| refs.other(c).is_some()) {
                items.push(root.key_item(&rel, Confidence::High, format!("registers {exe} in Open with")));
            }
        }
        // Context-menu verbs and handlers in shared registrations, and in file types.
        let mut shared: Vec<String> = SHARED_SUBTREES.iter().map(|s| (*s).to_owned()).collect();
        shared.extend(root.subkeys("SystemFileAssociations").into_iter().map(|n| format!(r"SystemFileAssociations\{n}")));
        shared.extend(names.iter().filter(|n| n.starts_with('.')).cloned());
        for base in &shared {
            for (verb, command) in verbs(&root, base) {
                if refs.own(&command) && refs.other(&command).is_none() {
                    items.push(root.key_item(&format!(r"{base}\shell\{verb}"), Confidence::High, format!("the context-menu command {verb} runs the application's program")));
                }
            }
            for kind in root.subkeys(&format!(r"{base}\shellex")) {
                for handler in root.subkeys(&format!(r"{base}\shellex\{kind}")) {
                    let rel = format!(r"{base}\shellex\{kind}\{handler}");
                    let class = root.text(&rel, "").filter(|c| c.starts_with('{')).unwrap_or_else(|| handler.clone()).to_lowercase();
                    if clsids.contains_key(&class) {
                        items.push(root.key_item(&rel, Confidence::High, format!("the shell extension {handler} is a COM class being removed")));
                    }
                }
            }
        }
        // File types that name a removed ProgID: only those values go.
        for ext in names.iter().filter(|n| n.starts_with('.')) {
            if root.text(ext, "").is_some_and(|d| progids.contains(&d.to_lowercase())) {
                let progid = root.text(ext, "").unwrap_or_default();
                items.push(root.value_item(ext, "", format!("{ext} files open with {progid}, which is being removed")));
            }
            let open_with = format!(r"{ext}\OpenWithProgids");
            if let Some(k) = root.open(&open_with) {
                for v in k.values().unwrap_or_default() {
                    if progids.contains(&v.name.to_lowercase()) {
                        items.push(root.value_item(&open_with, &v.name, format!("{ext} lists {} in Open with, which is being removed", v.name)));
                    }
                }
            }
        }
    }
}

fn is_one_of(name: &str, list: &[&str]) -> bool {
    list.iter().any(|s| s.eq_ignore_ascii_case(name))
}

/// `(verb, command line)` of every `shell\<verb>\command` below `rel`.
fn verbs(root: &Root<'_>, rel: &str) -> Vec<(String, String)> {
    root.subkeys(&format!(r"{rel}\shell"))
        .into_iter()
        .filter_map(|verb| {
            let command = root.text(&format!(r"{rel}\shell\{verb}\command"), "")?;
            Some((verb, command))
        })
        .collect()
}

/// COM classes served by the application's files. Adds their keys, and the AppIDs only they
/// use, and returns them (folded CLSID → AppID as stored).
fn com_classes(root: &Root<'_>, refs: &References, items: &mut Vec<PlanItem>) -> HashMap<String, Option<String>> {
    let mut ours: HashMap<String, Option<String>> = HashMap::new();
    let mut appid_users: HashMap<String, usize> = HashMap::new();
    for clsid in root.subkeys("CLSID") {
        let rel = format!(r"CLSID\{clsid}");
        let appid = root.text(&rel, "AppID");
        if let Some(a) = &appid {
            *appid_users.entry(a.to_lowercase()).or_default() += 1;
        }
        let servers: Vec<String> =
            ["InprocServer32", "LocalServer32", "InprocHandler32"].iter().filter_map(|s| root.text(&format!(r"{rel}\{s}"), "")).collect();
        if !servers.iter().any(|s| refs.own(s)) {
            continue;
        }
        let mut item = root.key_item(&rel, Confidence::High, format!("COM class served by {}", servers.iter().find(|s| refs.own(s)).cloned().unwrap_or_default()));
        if let Some(other) = servers.iter().find_map(|s| refs.other(s)) {
            item = item.excluded(format!("also served by {other}"), Confidence::Shared);
        } else {
            ours.insert(clsid.to_lowercase(), appid);
        }
        items.push(item);
    }
    if !root.com_only {
        let mut done: HashSet<String> = HashSet::new();
        for (clsid, appid) in &ours {
            let Some(appid) = appid else { continue };
            let folded = appid.to_lowercase();
            let users_of_ours = ours.values().filter(|a| a.as_ref().is_some_and(|a| a.to_lowercase() == folded)).count();
            if !done.insert(folded.clone()) || root.open(&format!(r"AppID\{appid}")).is_none() {
                continue;
            }
            let mut item = root.key_item(&format!(r"AppID\{appid}"), Confidence::High, format!("the AppID of the COM class {}", clsid.to_uppercase()));
            if appid_users.get(&folded).copied().unwrap_or(0) > users_of_ours {
                item = item.excluded("other COM classes use the same AppID", Confidence::Shared);
            }
            items.push(item);
        }
    }
    ours
}

/// Type libraries stored in the application's files, or registered by its COM classes.
fn type_libraries(root: &Root<'_>, refs: &References, clsids: &HashMap<String, Option<String>>, items: &mut Vec<PlanItem>) {
    let of_classes: HashSet<String> = clsids.keys().filter_map(|c| root.text(&format!(r"CLSID\{c}\TypeLib"), "")).map(|l| l.to_lowercase()).collect();
    for libid in root.subkeys("TypeLib") {
        let rel = format!(r"TypeLib\{libid}");
        let mut files = Vec::new();
        for version in root.subkeys(&rel) {
            for lcid in root.subkeys(&format!(r"{rel}\{version}")) {
                for platform in ["win32", "win64"] {
                    files.extend(root.text(&format!(r"{rel}\{version}\{lcid}\{platform}"), ""));
                }
            }
        }
        let own = files.iter().any(|f| refs.own(f));
        let other = files.iter().find_map(|f| refs.other(f));
        let item = if own {
            root.key_item(&rel, Confidence::High, format!("type library stored in {}", files.iter().find(|f| refs.own(f)).cloned().unwrap_or_default()))
        } else if of_classes.contains(&libid.to_lowercase()) && files.is_empty() {
            root.key_item(&rel, Confidence::Medium, "type library of a COM class being removed".to_owned())
        } else {
            continue;
        };
        items.push(match other {
            Some(o) => item.excluded(format!("also used by {o}"), Confidence::Shared),
            None => item,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_respect_name_boundaries() {
        let root = r"c:\tools\contoso tool";
        assert!(mentions(r#""C:\Tools\Contoso Tool\x.exe" "%1""#, root, false));
        assert!(mentions(r"C:\Tools\Contoso Tool", root, false));
        assert!(mentions(r"C:\Tools\Contoso Tool,0", root, false));
        assert!(!mentions(r"C:\Tools\Contoso Tool Old\x.exe", root, false));
        assert!(!mentions(r"C:\Tools\Contoso Tools\x.exe", root, false));
        let exe = r"c:\tools\tool.exe";
        assert!(mentions(r"C:\Tools\tool.exe %1", exe, true));
        assert!(!mentions(r"C:\Tools\tool.exe2", exe, true));
    }
}
