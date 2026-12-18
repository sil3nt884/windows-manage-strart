//! Discovery sources. Each produces [`Discovered`] records; [`crate::inventory`] stores them.

use std::path::{Path, PathBuf};

use wm_windows_api::registry::{self, Root, Value, View};

use crate::command::{self, Uninstaller};
use crate::json;

pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Machine,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRecord {
    pub kind: &'static str,
    pub shortcut_path: Option<PathBuf>,
    pub target: Option<String>,
    pub arguments: String,
    pub working_directory: Option<String>,
    pub app_user_model_id: Option<String>,
    pub is_primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallRecord {
    pub kind: &'static str,
    pub raw_command: Option<String>,
    pub executable: Option<String>,
    pub arguments: Option<String>,
    pub unsupported_reason: Option<String>,
    /// Registry location of the registration (display path).
    pub source_key: Option<String>,
}

/// One discovered application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub identity_key: String,
    pub display_name: String,
    pub publisher: Option<String>,
    pub version: Option<String>,
    pub architecture: &'static str,
    pub scope: Scope,
    pub user_sid: Option<String>,
    pub install_kind: &'static str,
    pub install_location: Option<String>,
    pub install_date: Option<String>,
    pub estimated_size_bytes: Option<i64>,
    pub icon_source: Option<String>,
    pub package_full_name: Option<String>,
    pub msi_product_code: Option<String>,
    pub shortcuts: Vec<ShortcutRecord>,
    pub uninstallers: Vec<UninstallRecord>,
    pub evidence: Vec<String>,
}

impl Discovered {
    pub fn evidence_json(&self) -> String {
        json::string_array(&self.evidence)
    }
}

fn text(values: &[Value], name: &str) -> Option<String> {
    values
        .iter()
        .find(|v| v.name.eq_ignore_ascii_case(name))
        .and_then(Value::as_text)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn number(values: &[Value], name: &str) -> Option<i64> {
    text(values, name).and_then(|t| t.parse().ok())
}

/// Where an Apps & Features registration was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArpSource {
    pub root: Root,
    /// Subkey of the Uninstall key (below `root`), e.g. `Software\…\Uninstall`.
    pub uninstall_key: String,
    pub view: View,
    pub user_sid: Option<String>,
}

impl ArpSource {
    fn label(&self) -> String {
        let hive = match (self.root, &self.user_sid) {
            (Root::LocalMachine, _) => "HKEY_LOCAL_MACHINE".to_owned(),
            (Root::CurrentUser, _) => "HKEY_CURRENT_USER".to_owned(),
            (Root::Users, Some(s)) => format!("HKEY_USERS\\{s}"),
            (Root::Users, None) => "HKEY_USERS".to_owned(),
            (Root::ClassesRoot, _) => "HKEY_CLASSES_ROOT".to_owned(),
        };
        let view = if self.view == View::Wow32 { " (32-bit view)" } else { "" };
        format!("{hive}\\{}{view}", self.uninstall_key)
    }
}

/// Builds an application from one Apps & Features registration. `None` for entries Windows
/// itself does not list (no display name).
pub fn from_arp(source: &ArpSource, key_name: &str, values: &[Value], is_file: &dyn Fn(&Path) -> bool) -> Option<Discovered> {
    let display_name = text(values, "DisplayName")?;
    let scope = if source.root == Root::LocalMachine { Scope::Machine } else { Scope::User };
    let windows_installer = number(values, "WindowsInstaller") == Some(1);
    let system_component = number(values, "SystemComponent") == Some(1);
    let release_type = text(values, "ReleaseType").unwrap_or_default().to_ascii_lowercase();
    let is_dependency = text(values, "ParentKeyName").is_some()
        || ["update", "hotfix", "security update", "service pack"].contains(&release_type.as_str());
    let install_kind = if system_component {
        "system_component"
    } else if is_dependency {
        "dependency"
    } else if windows_installer {
        "msi"
    } else {
        "win32"
    };
    let msi_product_code = (windows_installer && key_name.len() == 38 && key_name.starts_with('{')).then(|| key_name.to_ascii_uppercase());
    let architecture = match (source.root, source.view) {
        (Root::LocalMachine, View::Wow32) => "x86",
        (Root::LocalMachine, View::Native) => "x64",
        _ => "unknown",
    };
    let key_path = format!("{}\\{key_name}", source.label());
    let expand = |s: String| wm_windows_api::shell::expand_environment(&s);
    let mut uninstallers = Vec::new();
    for (kind, name) in [("registry_command", "UninstallString"), ("registry_quiet_command", "QuietUninstallString")] {
        if let Some(raw) = text(values, name) {
            let expanded = expand(raw.clone());
            let rec = match command::parse(&expanded, is_file) {
                Ok(Uninstaller::Executable { exe, args }) => UninstallRecord {
                    kind,
                    raw_command: Some(raw),
                    executable: Some(exe.to_string_lossy().into_owned()),
                    arguments: Some(args),
                    unsupported_reason: None,
                    source_key: Some(key_path.clone()),
                },
                Ok(Uninstaller::Msi { product_code }) => UninstallRecord {
                    kind: "msi",
                    raw_command: Some(raw),
                    executable: None,
                    arguments: Some(product_code),
                    unsupported_reason: None,
                    source_key: Some(key_path.clone()),
                },
                Err(reason) => UninstallRecord {
                    kind,
                    raw_command: Some(raw),
                    executable: None,
                    arguments: None,
                    unsupported_reason: Some(reason),
                    source_key: Some(key_path.clone()),
                },
            };
            uninstallers.push(rec);
        }
    }
    if let Some(code) = &msi_product_code
        && !uninstallers.iter().any(|u| u.kind == "msi")
    {
        uninstallers.push(UninstallRecord {
            kind: "msi",
            raw_command: None,
            executable: None,
            arguments: Some(code.clone()),
            unsupported_reason: None,
            source_key: Some(key_path.clone()),
        });
    }
    if number(values, "NoRemove") == Some(1) {
        for u in &mut uninstallers {
            u.unsupported_reason.get_or_insert_with(|| "the publisher marked this program as not removable".into());
        }
    }
    let sid_part = source.user_sid.as_deref().unwrap_or("");
    let view = if source.view == View::Wow32 { "32" } else { "64" };
    Some(Discovered {
        identity_key: format!("arp:{:?}:{sid_part}:{view}:{}", source.root, key_name.to_lowercase()),
        display_name,
        publisher: text(values, "Publisher"),
        version: text(values, "DisplayVersion"),
        architecture,
        scope,
        user_sid: (scope == Scope::User).then(|| source.user_sid.clone()).flatten(),
        install_kind,
        install_location: text(values, "InstallLocation").map(expand).map(|s| s.trim_matches('"').trim_end_matches('\\').to_owned()),
        install_date: text(values, "InstallDate"),
        estimated_size_bytes: number(values, "EstimatedSize").map(|kb| kb.saturating_mul(1024)),
        icon_source: text(values, "DisplayIcon").map(expand),
        package_full_name: None,
        msi_product_code,
        shortcuts: Vec::new(),
        uninstallers,
        evidence: vec![format!("Apps & Features registration {key_path}")],
    })
}

/// Reads every registration below one Uninstall key. Unreadable entries are skipped and
/// reported in the second list.
pub fn read_arp(source: &ArpSource, is_file: &dyn Fn(&Path) -> bool) -> (Vec<Discovered>, Vec<String>) {
    let mut apps = Vec::new();
    let mut problems = Vec::new();
    let key = match registry::open(source.root, &source.uninstall_key, source.view) {
        Ok(Some(k)) => k,
        Ok(None) => return (apps, problems),
        Err(e) => {
            problems.push(format!("{}: {e}", source.label()));
            return (apps, problems);
        }
    };
    let subkeys = match key.subkeys() {
        Ok(s) => s,
        Err(e) => {
            problems.push(format!("{}: {e}", source.label()));
            return (apps, problems);
        }
    };
    for (name, _) in subkeys {
        match registry::open(source.root, &format!("{}\\{name}", source.uninstall_key), source.view).and_then(|k| match k {
            Some(k) => k.values().map(Some),
            None => Ok(None),
        }) {
            Ok(Some(values)) => {
                if let Some(app) = from_arp(source, &name, &values, is_file) {
                    apps.push(app);
                }
            }
            Ok(None) => {}
            Err(e) => problems.push(format!("{}\\{name}: {e}", source.label())),
        }
    }
    (apps, problems)
}

/// The Apps & Features locations of this computer: machine (both views), the current user, and
/// other loaded user profiles.
pub fn arp_sources(current_sid: &str) -> Vec<ArpSource> {
    let mut v = vec![
        ArpSource { root: Root::LocalMachine, uninstall_key: UNINSTALL_KEY.into(), view: View::Native, user_sid: None },
        ArpSource { root: Root::LocalMachine, uninstall_key: UNINSTALL_KEY.into(), view: View::Wow32, user_sid: None },
        ArpSource { root: Root::CurrentUser, uninstall_key: UNINSTALL_KEY.into(), view: View::Native, user_sid: Some(current_sid.to_owned()) },
    ];
    if let Ok(Some(users)) = registry::open(Root::Users, "", View::Native)
        && let Ok(sids) = users.subkeys()
    {
        for (sid, _) in sids {
            if sid.starts_with("S-1-5-21-") && !sid.ends_with("_Classes") && !sid.eq_ignore_ascii_case(current_sid) {
                v.push(ArpSource {
                    root: Root::Users,
                    uninstall_key: format!("{sid}\\{UNINSTALL_KEY}"),
                    view: View::Native,
                    user_sid: Some(sid),
                });
            }
        }
    }
    v
}

/// Whether a shortcut target is not itself an application (uninstallers, documents, links).
pub fn is_launchable_target(target: &Path) -> bool {
    let name = target.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ext = target.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let lower = target.to_string_lossy().to_lowercase();
    ext == "exe"
        && !name.starts_with("unins")
        && !name.starts_with("uninstall")
        && !name.contains("uninst")
        && !lower.contains(r"\windows\installer\")
}

/// Start menu shortcuts (`.lnk`) under the given folders, read without resolving.
pub fn read_shortcuts(folders: &[(PathBuf, Scope)]) -> Vec<(PathBuf, Scope, wm_windows_api::shell::ShortcutInfo)> {
    let mut out = Vec::new();
    for (folder, scope) in folders {
        let mut stack = vec![folder.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for e in entries.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                let p = e.path();
                if ft.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
                    && let Ok(info) = wm_windows_api::shell::read_shortcut(&p)
                {
                    out.push((p, *scope, info));
                }
            }
        }
    }
    out
}

fn folded(p: &str) -> String {
    p.trim_end_matches('\\').to_lowercase()
}

/// Attaches shortcuts to the applications installed where they point; shortcuts to programs
/// no registration covers become applications of their own.
pub fn attach_shortcuts(
    apps: &mut Vec<Discovered>,
    shortcuts: Vec<(PathBuf, Scope, wm_windows_api::shell::ShortcutInfo)>,
    current_sid: &str,
) {
    for (lnk, scope, info) in shortcuts {
        let Some(target) = info.target.clone() else { continue };
        if !is_launchable_target(&target) {
            continue;
        }
        let target_folded = target.to_string_lossy().to_lowercase();
        let record = ShortcutRecord {
            kind: "lnk",
            shortcut_path: Some(lnk.clone()),
            target: Some(target.to_string_lossy().into_owned()),
            arguments: info.arguments.clone(),
            working_directory: info.working_directory.as_ref().map(|w| w.to_string_lossy().into_owned()),
            app_user_model_id: None,
            is_primary: false,
        };
        let owner = apps
            .iter_mut()
            .filter(|a| a.install_kind != "dependency")
            .filter_map(|a| {
                let loc = folded(a.install_location.as_deref()?);
                (loc.len() > 3 && target_folded.starts_with(&format!("{loc}\\"))).then_some((loc.len(), a))
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, a)| a);
        match owner {
            Some(app) => {
                let primary = app.shortcuts.is_empty();
                app.evidence.push(format!("Start menu shortcut {}", lnk.display()));
                app.shortcuts.push(ShortcutRecord { is_primary: primary, ..record });
            }
            None => {
                let name = lnk.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let key = format!("lnk:{target_folded}");
                if let Some(existing) = apps.iter_mut().find(|a| a.identity_key == key) {
                    existing.shortcuts.push(record);
                    continue;
                }
                apps.push(Discovered {
                    identity_key: key,
                    display_name: name,
                    publisher: None,
                    version: None,
                    architecture: "unknown",
                    scope,
                    user_sid: (scope == Scope::User).then(|| current_sid.to_owned()),
                    install_kind: "portable",
                    install_location: target.parent().map(|p| p.to_string_lossy().into_owned()),
                    install_date: None,
                    estimated_size_bytes: None,
                    icon_source: info.icon_location.as_ref().map(|(p, _)| p.to_string_lossy().into_owned()).or(Some(target.to_string_lossy().into_owned())),
                    package_full_name: None,
                    msi_product_code: None,
                    shortcuts: vec![ShortcutRecord { is_primary: true, ..record }],
                    uninstallers: Vec::new(),
                    evidence: vec![format!("Start menu shortcut {} (no installer registration found)", lnk.display())],
                });
            }
        }
    }
    // An application without a shortcut launches its icon's executable when that is a program.
    for app in apps.iter_mut() {
        if app.shortcuts.is_empty()
            && let Some(icon) = &app.icon_source
        {
            let exe = icon.split(',').next().unwrap_or(icon).trim().trim_matches('"').to_owned();
            if is_launchable_target(Path::new(&exe)) && Path::new(&exe).is_file() {
                app.shortcuts.push(ShortcutRecord {
                    kind: "executable",
                    shortcut_path: None,
                    target: Some(exe),
                    arguments: String::new(),
                    working_directory: None,
                    app_user_model_id: None,
                    is_primary: true,
                });
            }
        }
    }
}

/// MSIX/AppX packages of the current user.
pub fn from_packages(packages: Vec<wm_windows_api::shell::Package>, current_sid: &str) -> Vec<Discovered> {
    packages
        .into_iter()
        .filter(|p| !p.is_framework && !p.display_name.is_empty() && !p.display_name.starts_with("ms-resource:"))
        .map(|p| Discovered {
            identity_key: format!("msix:{}:{}", current_sid, p.full_name.to_lowercase()),
            display_name: p.display_name.clone(),
            publisher: Some(p.publisher.clone()).filter(|s| !s.is_empty()),
            version: Some(p.version.clone()),
            architecture: p.architecture,
            scope: Scope::User,
            user_sid: Some(current_sid.to_owned()),
            install_kind: "msix",
            install_location: p.install_location.clone(),
            install_date: None,
            estimated_size_bytes: None,
            icon_source: p.logo.clone(),
            package_full_name: Some(p.full_name.clone()),
            msi_product_code: None,
            shortcuts: p
                .app_ids
                .iter()
                .enumerate()
                .map(|(i, id)| ShortcutRecord {
                    kind: "aumid",
                    shortcut_path: None,
                    target: None,
                    arguments: String::new(),
                    working_directory: None,
                    app_user_model_id: Some(id.clone()),
                    is_primary: i == 0,
                })
                .collect(),
            uninstallers: vec![UninstallRecord {
                kind: "msix",
                raw_command: None,
                executable: None,
                arguments: Some(p.full_name.clone()),
                unsupported_reason: p.is_system.then(|| "this package is part of Windows".to_owned()),
                source_key: None,
            }],
            evidence: vec![format!("MSIX package {}", p.full_name)],
        })
        .collect()
}

/// Programs inside a folder (used in folder isolation): every `.exe` not inside an
/// installed application's folder, found through the index.
pub fn portable_in_index(conn: &rusqlite::Connection, folder: &Path, apps: &[Discovered], scope_sid: Option<&str>) -> rusqlite::Result<Vec<Discovered>> {
    let prefix = folded(&folder.to_string_lossy());
    let mut stmt = conn.prepare(
        "SELECT dp.path_folded, e.name, o.size FROM filesystem_entries e
         JOIN filesystem_objects o ON o.id = e.object_id
         JOIN directory_paths dp ON dp.entry_id = e.parent_id
         WHERE e.extension = 'exe' AND o.is_directory = 0
           AND (dp.path_folded = ?1 OR substr(dp.path_folded, 1, length(?1) + 1) = ?1 || '\\')",
    )?;
    let installed: Vec<String> = apps.iter().filter_map(|a| a.install_location.as_deref().map(folded)).filter(|l| l.len() > 3).collect();
    let rows: Vec<(String, String, i64)> = stmt.query_map([&prefix], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (dir, name, size) in rows {
        let full_folded = format!("{dir}\\{}", name.to_lowercase());
        if installed.iter().any(|l| full_folded.starts_with(&format!("{l}\\"))) || !is_launchable_target(Path::new(&name)) {
            continue;
        }
        // Rebuild the case-preserving path from the file system.
        let path = Path::new(&dir).join(&name);
        let display = std::fs::canonicalize(&path)
            .map(|p| wm_windows_api::fs::strip_verbatim(&p).to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
        let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name.clone());
        out.push(Discovered {
            identity_key: format!("portable:{full_folded}"),
            display_name: stem,
            publisher: None,
            version: None,
            architecture: "unknown",
            scope: if scope_sid.is_some() { Scope::User } else { Scope::Machine },
            user_sid: scope_sid.map(str::to_owned),
            install_kind: "portable",
            install_location: Path::new(&display).parent().map(|p| p.to_string_lossy().into_owned()),
            install_date: None,
            estimated_size_bytes: Some(size),
            icon_source: Some(display.clone()),
            package_full_name: None,
            msi_product_code: None,
            shortcuts: vec![ShortcutRecord {
                kind: "executable",
                shortcut_path: None,
                target: Some(display.clone()),
                arguments: String::new(),
                working_directory: Path::new(&display).parent().map(|p| p.to_string_lossy().into_owned()),
                app_user_model_id: None,
                is_primary: true,
            }],
            uninstallers: Vec::new(),
            evidence: vec![format!("Program file {display} in the isolated folder")],
        });
    }
    Ok(out)
}
