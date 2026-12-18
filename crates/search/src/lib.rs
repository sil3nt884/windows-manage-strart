//! Search over the shared index: files and folders, registry keys and values, applications.
//! Read-only; one dedicated connection per searcher, interrupted when a newer query arrives.

#[cfg(not(all(windows, target_arch = "x86_64", target_env = "msvc")))]
compile_error!("Windows Manager supports only the x86_64-pc-windows-msvc target.");

pub mod query;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rusqlite::functions::FunctionFlags;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params};
use wm_database::Database;

pub use query::{Clock, EntryType, Query, Range, Term, parse};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Application,
    Folder,
    File,
    Registry,
}

impl Category {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Application => "Application",
            Self::Folder => "Folder",
            Self::File => "File",
            Self::Registry => "Registry",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Relevance,
    Name,
    Path,
    Size,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub category: Category,
    /// Row id in the category's table (entry, registry key, application).
    pub id: i64,
    pub name: String,
    /// Containing folder (files), key path (registry), install location (applications).
    pub location: String,
    pub size: Option<i64>,
    pub modified_ft: Option<i64>,
    /// Value data or publisher/version; never protected registry data.
    pub detail: String,
}

impl Hit {
    /// The full path of a file or folder hit.
    pub fn full_path(&self) -> String {
        match self.category {
            Category::File | Category::Folder => join(&self.location, &self.name),
            Category::Registry => self.location.clone(),
            Category::Application => self.location.clone(),
        }
    }
}

fn join(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else if parent.ends_with('\\') {
        format!("{parent}{name}")
    } else {
        format!("{parent}\\{name}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    pub hits: Vec<Hit>,
    /// More matches exist than were returned.
    pub truncated: bool,
    pub elapsed: Duration,
}

/// Context for rendering paths.
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// The current user's SID, to show `HKEY_USERS\<sid>` as `HKEY_CURRENT_USER`.
    pub current_user_sid: Option<String>,
}

fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn contains_pattern(s: &str) -> String {
    format!("%{}%", like_escape(s))
}

fn glob_pattern(s: &str) -> String {
    s.replace('[', "[[]")
}

struct Sql {
    conditions: Vec<String>,
    params: Vec<Value>,
}

impl Sql {
    fn new() -> Self {
        Self { conditions: Vec::new(), params: Vec::new() }
    }

    fn param(&mut self, v: impl Into<Value>) -> String {
        self.params.push(v.into());
        format!("?{}", self.params.len())
    }
}

/// Narrows a name condition with the trigram index when the pattern has a run of at least three
/// literal characters (the index cannot help otherwise). `glob` is a GLOB pattern over folded
/// names; the exact condition still decides, so the index only has to find a superset.
fn with_trigrams(sql: &mut Sql, exact: String, glob: Option<String>) -> String {
    let literal_run = glob.as_deref().map_or(0, |g| g.split(['*', '?', '[', ']']).map(|r| r.chars().count()).max().unwrap_or(0));
    match glob {
        Some(g) if literal_run >= 3 => {
            let p = sql.param(g);
            format!("({exact} AND e.id IN (SELECT rowid FROM entry_names WHERE entry_names.name_folded GLOB {p}))")
        }
        _ => exact,
    }
}

fn folded_contains_glob(t: &str) -> Option<String> {
    (!t.contains(['*', '?', '[', ']'])).then(|| format!("*{}*", t.to_lowercase()))
}

fn term_condition(sql: &mut Sql, term: &Term, case_sensitive: bool) -> String {
    match term {
        Term::Contains(t) if case_sensitive => {
            let p = sql.param(t.clone());
            with_trigrams(sql, format!("instr(e.name, {p}) > 0"), folded_contains_glob(t))
        }
        Term::Contains(t) => {
            let p = sql.param(contains_pattern(t));
            with_trigrams(sql, format!("e.name_folded LIKE {p} ESCAPE '\\'"), folded_contains_glob(t))
        }
        Term::Wildcard(t) if case_sensitive => {
            let p = sql.param(glob_pattern(t));
            let folded = (!t.contains('[')).then(|| t.to_lowercase());
            with_trigrams(sql, format!("e.name GLOB {p}"), folded)
        }
        Term::Wildcard(t) => {
            let p = sql.param(glob_pattern(t));
            let folded = (!t.contains('[')).then(|| t.clone());
            with_trigrams(sql, format!("e.name_folded GLOB {p}"), folded)
        }
        Term::PathContains(t) => {
            let p = sql.param(contains_pattern(&t.to_lowercase()));
            format!("(ifnull(dp.path_folded, '') || '\\' || e.name_folded) LIKE {p} ESCAPE '\\'")
        }
    }
}

/// `wm_fold(text)`: the index's case folding (full Unicode lowercase, as names are stored), for
/// text kept with its original case. SQLite's own `lower()` folds ASCII letters only.
fn register_fold(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function("wm_fold", 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
        Ok(ctx.get::<Option<String>>(0)?.map(|t| t.to_lowercase()))
    })
}

/// Searches with an open connection (see [`Searcher`] for the cancellable worker).
pub fn search(conn: &Connection, q: &Query, sort: Sort, limit: usize, ctx: &Context) -> rusqlite::Result<Outcome> {
    register_fold(conn)?;
    let started = Instant::now();
    let mut hits = Vec::new();
    let mut truncated = false;
    if q.is_empty() {
        return Ok(Outcome::default());
    }
    if q.searches_applications() {
        let (mut h, t) = search_applications(conn, q, limit)?;
        truncated |= t;
        hits.append(&mut h);
    }
    if q.searches_files() {
        let (mut h, t) = search_files(conn, q, sort, limit)?;
        truncated |= t;
        hits.append(&mut h);
    }
    if q.searches_registry() {
        let (mut h, t) = search_registry(conn, q, limit, ctx)?;
        truncated |= t;
        hits.append(&mut h);
    }
    if sort.key != SortKey::Relevance {
        sort_hits(&mut hits, sort);
    }
    Ok(Outcome { hits, truncated, elapsed: started.elapsed() })
}

/// Searches files and folders only (no registry, no applications), for callers that must not
/// see anything else, such as the Start menu's search pipe.
pub fn search_filesystem(conn: &Connection, q: &Query, limit: usize) -> rusqlite::Result<Outcome> {
    register_fold(conn)?;
    let started = Instant::now();
    if q.is_empty() || !q.searches_files() {
        return Ok(Outcome::default());
    }
    let (hits, truncated) = search_files(conn, q, Sort::default(), limit)?;
    Ok(Outcome { hits, truncated, elapsed: started.elapsed() })
}

/// Sorts hits in memory (used for mixed categories and by the UI on column clicks).
pub fn sort_hits(hits: &mut [Hit], sort: Sort) {
    match sort.key {
        SortKey::Relevance => {}
        SortKey::Name => hits.sort_by_cached_key(|h| h.name.to_lowercase()),
        SortKey::Path => hits.sort_by_cached_key(|h| h.full_path().to_lowercase()),
        SortKey::Size => hits.sort_by_key(|h| h.size.unwrap_or(-1)),
        SortKey::Modified => hits.sort_by_key(|h| h.modified_ft.unwrap_or(0)),
    }
    if sort.descending && sort.key != SortKey::Relevance {
        hits.reverse();
    }
}

fn search_files(conn: &Connection, q: &Query, sort: Sort, limit: usize) -> rusqlite::Result<(Vec<Hit>, bool)> {
    let mut sql = Sql::new();
    sql.conditions.push("e.parent_id IS NOT NULL".into());
    for t in &q.include {
        let c = term_condition(&mut sql, t, q.case_sensitive);
        sql.conditions.push(c);
    }
    for t in &q.exclude {
        let c = term_condition(&mut sql, t, q.case_sensitive);
        sql.conditions.push(format!("NOT ({c})"));
    }
    if !q.extensions.is_empty() {
        let ps: Vec<String> = q.extensions.iter().map(|e| sql.param(e.clone())).collect();
        sql.conditions.push(format!("e.extension IN ({})", ps.join(", ")));
    }
    match q.entry_type {
        Some(EntryType::File) => sql.conditions.push("o.is_directory = 0".into()),
        Some(EntryType::Folder) => sql.conditions.push("o.is_directory = 1".into()),
        None => {}
    }
    for (col, range) in [("o.size", q.size), ("o.modified_ft", q.modified)] {
        if let Some(r) = range {
            if let Some(min) = r.min {
                let p = sql.param(min);
                sql.conditions.push(format!("{col} >= {p}"));
            }
            if let Some(max) = r.max {
                let p = sql.param(max);
                sql.conditions.push(format!("{col} <= {p}"));
            }
        }
    }
    if !q.drives.is_empty() {
        let parts: Vec<String> = q
            .drives
            .iter()
            .map(|d| {
                let p = sql.param(format!("{d}:\\%"));
                let exact = sql.param(format!("{d}:\\"));
                format!("(dp.path_folded LIKE {p} ESCAPE '|' OR dp.path_folded = {exact})")
            })
            .collect();
        sql.conditions.push(format!("({})", parts.join(" OR ")));
    }
    for p in &q.path {
        let p = sql.param(contains_pattern(p));
        sql.conditions.push(format!("dp.path_folded LIKE {p} ESCAPE '\\'"));
    }
    if let Some(re) = &q.regex {
        let re = query::compile_regex(re, q.case_sensitive).map_err(|e| rusqlite::Error::UserFunctionError(e.into()))?;
        conn.create_scalar_function("wm_regex", 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, move |ctx| {
            let text: String = ctx.get(0)?;
            Ok(re.is_match(&text))
        })?;
        sql.conditions.push("wm_regex(e.name)".into());
    }
    if let Some(app) = &q.app {
        let p = sql.param(contains_pattern(app));
        sql.conditions.push(format!(
            "EXISTS (SELECT 1 FROM applications a WHERE a.is_present = 1 AND a.display_name_folded LIKE {p} ESCAPE '\\'
               AND length(ifnull(a.install_location, '')) > 3
               AND substr(ifnull(dp.path_folded, '') || '\\', 1, length(rtrim(wm_fold(a.install_location), '\\')) + 1)
                   = rtrim(wm_fold(a.install_location), '\\') || '\\')"
        ));
    }
    let first = q.include.iter().find_map(|t| match t {
        Term::Contains(s) if !q.case_sensitive => Some(s.clone()),
        _ => None,
    });
    let dir = if sort.descending { "DESC" } else { "ASC" };
    let order = match sort.key {
        SortKey::Relevance => match first {
            Some(t) => {
                let exact = sql.param(t.clone());
                let prefix = sql.param(format!("{}%", like_escape(&t)));
                format!("(e.name_folded = {exact}) DESC, (e.name_folded LIKE {prefix} ESCAPE '\\') DESC, o.is_directory DESC, length(e.name), e.name_folded")
            }
            None => "o.is_directory DESC, e.name_folded".into(),
        },
        SortKey::Name => format!("e.name_folded {dir}"),
        SortKey::Path => format!("dp.path_folded {dir}, e.name_folded {dir}"),
        SortKey::Size => format!("o.size {dir}"),
        SortKey::Modified => format!("o.modified_ft {dir}"),
    };
    let lim = sql.param((limit + 1) as i64);
    let text = format!(
        "SELECT e.id, e.name, e.parent_id, o.is_directory, o.size, o.modified_ft
         FROM filesystem_entries e
         JOIN filesystem_objects o ON o.id = e.object_id
         LEFT JOIN directory_paths dp ON dp.entry_id = e.parent_id
         WHERE {}
         ORDER BY {order}
         LIMIT {lim}",
        sql.conditions.join(" AND ")
    );
    let mut stmt = conn.prepare(&text)?;
    let rows: Vec<(i64, String, i64, bool, i64, Option<i64>)> = stmt
        .query_map(rusqlite::params_from_iter(sql.params.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<Result<_, _>>()?;
    let truncated = rows.len() > limit;
    let mut paths = PathCache::default();
    let mut hits = Vec::with_capacity(rows.len().min(limit));
    for (id, name, parent, is_dir, size, modified) in rows.into_iter().take(limit) {
        hits.push(Hit {
            category: if is_dir { Category::Folder } else { Category::File },
            id,
            name,
            location: paths.directory(conn, parent)?,
            size: (!is_dir).then_some(size),
            modified_ft: modified,
            detail: String::new(),
        });
    }
    Ok((hits, truncated))
}

/// Builds case-preserving display paths of directories, caching each.
#[derive(Default)]
struct PathCache {
    dirs: HashMap<i64, String>,
    roots: HashMap<i64, String>,
}

impl PathCache {
    fn directory(&mut self, conn: &Connection, entry_id: i64) -> rusqlite::Result<String> {
        if let Some(p) = self.dirs.get(&entry_id) {
            return Ok(p.clone());
        }
        let (name, parent, volume): (String, Option<i64>, i64) = conn.query_row(
            "SELECT name, parent_id, volume_id FROM filesystem_entries WHERE id = ?1",
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let path = match parent {
            None => self.root(conn, volume)?,
            Some(p) => {
                let parent_path = self.directory(conn, p)?;
                join(&parent_path, &name)
            }
        };
        self.dirs.insert(entry_id, path.clone());
        Ok(path)
    }

    fn root(&mut self, conn: &Connection, volume: i64) -> rusqlite::Result<String> {
        if let Some(r) = self.roots.get(&volume) {
            return Ok(r.clone());
        }
        let root = root_display(conn, volume)?;
        self.roots.insert(volume, root.clone());
        Ok(root)
    }
}

/// The display path of a volume's indexed root: the scanned folder, or the volume's drive.
pub fn root_display(conn: &Connection, volume_id: i64) -> rusqlite::Result<String> {
    let root: Option<String> = conn
        .query_row(
            "SELECT root_path FROM scan_jobs WHERE volume_id = ?1 AND kind = 'filesystem' AND root_path IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            [volume_id],
            |r| r.get(0),
        )
        .optional()?;
    let mount = || -> rusqlite::Result<Option<String>> {
        conn.query_row(
            "SELECT mount_path FROM volume_mount_points WHERE volume_id = ?1 ORDER BY length(mount_path), mount_path LIMIT 1",
            [volume_id],
            |r| r.get(0),
        )
        .optional()
    };
    Ok(match root {
        Some(r) if r.to_ascii_lowercase().starts_with(r"\\?\volume{") => mount()?.unwrap_or(r),
        Some(r) => {
            if let Some(rest) = r.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{rest}")
            } else {
                r.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(r)
            }
        }
        None => mount()?.unwrap_or_default(),
    })
}

fn hive_name(hive: &str, sid: Option<&str>, ctx: &Context) -> String {
    match (hive, sid) {
        ("HKU", Some(s)) if ctx.current_user_sid.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(s)) => "HKEY_CURRENT_USER".into(),
        ("HKU", Some(s)) => format!("HKEY_USERS\\{s}"),
        ("HKU", None) => "HKEY_USERS".into(),
        ("HKLM", _) => "HKEY_LOCAL_MACHINE".into(),
        ("HKCR", _) => "HKEY_CLASSES_ROOT".into(),
        ("HKCC", _) => "HKEY_CURRENT_CONFIG".into(),
        (h, _) => h.into(),
    }
}

/// Case-preserving full path of a registry key.
pub fn registry_key_path(conn: &Connection, key_id: i64, ctx: &Context) -> rusqlite::Result<String> {
    let mut names = Vec::new();
    let mut current = Some(key_id);
    let mut root = String::new();
    while let Some(id) = current {
        let (name, parent, hive, sid, view): (String, Option<i64>, String, Option<String>, i64) = conn.query_row(
            "SELECT name, parent_id, hive, user_sid, view FROM registry_keys WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        if parent.is_none() {
            root = hive_name(&hive, sid.as_deref(), ctx);
            if view == 32 {
                root.push_str(" (32-bit view)");
            }
        } else {
            names.push(name);
        }
        current = parent;
    }
    names.reverse();
    Ok(if names.is_empty() { root } else { format!("{root}\\{}", names.join("\\")) })
}

fn search_registry(conn: &Connection, q: &Query, limit: usize, ctx: &Context) -> rusqlite::Result<(Vec<Hit>, bool)> {
    let mut terms: Vec<String> = q.registry.iter().cloned().collect();
    terms.extend(q.include.iter().filter_map(|t| match t {
        Term::Contains(s) | Term::PathContains(s) => Some(s.to_lowercase()),
        Term::Wildcard(_) => None,
    }));
    if terms.is_empty() {
        return Ok((Vec::new(), false));
    }
    let mut key_sql = Sql::new();
    let mut val_sql = Sql::new();
    for t in &terms {
        let p = key_sql.param(contains_pattern(t));
        key_sql.conditions.push(format!("k.name_folded LIKE {p} ESCAPE '\\'"));
        let p = val_sql.param(contains_pattern(t));
        val_sql.conditions.push(format!(
            "(k.name_folded LIKE {p} ESCAPE '\\' OR v.name_folded LIKE {p} ESCAPE '\\'
              OR (v.is_protected = 0 AND wm_fold(v.searchable_data) LIKE {p} ESCAPE '\\'))"
        ));
    }
    let lim = (limit + 1) as i64;
    let mut hits = Vec::new();
    let key_text = format!(
        "SELECT k.id, k.name FROM registry_keys k WHERE k.parent_id IS NOT NULL AND {} ORDER BY length(k.name), k.name_folded LIMIT {lim}",
        key_sql.conditions.join(" AND ")
    );
    let keys: Vec<(i64, String)> = conn
        .prepare(&key_text)?
        .query_map(rusqlite::params_from_iter(key_sql.params.iter()), |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let val_text = format!(
        "SELECT k.id, v.name, v.value_type, v.data_size, CASE WHEN v.is_protected THEN NULL ELSE v.searchable_data END, v.is_protected
         FROM registry_values v JOIN registry_keys k ON k.id = v.key_id
         WHERE {} ORDER BY length(v.name), v.name_folded LIMIT {lim}",
        val_sql.conditions.join(" AND ")
    );
    type ValueRow = (i64, String, i64, i64, Option<String>, bool);
    let values: Vec<ValueRow> = conn
        .prepare(&val_text)?
        .query_map(rusqlite::params_from_iter(val_sql.params.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<Result<_, _>>()?;
    let truncated = keys.len() > limit || values.len() > limit;
    let mut paths: HashMap<i64, String> = HashMap::new();
    let mut path_of = |id: i64| -> rusqlite::Result<String> {
        if let Some(p) = paths.get(&id) {
            return Ok(p.clone());
        }
        let p = registry_key_path(conn, id, ctx)?;
        paths.insert(id, p.clone());
        Ok(p)
    };
    for (id, name) in keys.into_iter().take(limit) {
        hits.push(Hit { category: Category::Registry, id, name, location: path_of(id)?, size: None, modified_ft: None, detail: "key".into() });
    }
    for (id, name, kind, size, data, protected) in values.into_iter().take(limit) {
        let shown = if name.is_empty() { "(Default)".to_owned() } else { name };
        let detail = if protected {
            format!("{} — {size} bytes, contents hidden (protected)", type_name(kind))
        } else {
            match data {
                Some(d) => format!("{} = {d}", type_name(kind)),
                None => format!("{} — {size} bytes", type_name(kind)),
            }
        };
        hits.push(Hit { category: Category::Registry, id, name: shown, location: path_of(id)?, size: Some(size), modified_ft: None, detail });
    }
    Ok((hits, truncated))
}

pub fn type_name(kind: i64) -> &'static str {
    match kind {
        0 => "REG_NONE",
        1 => "REG_SZ",
        2 => "REG_EXPAND_SZ",
        3 => "REG_BINARY",
        4 => "REG_DWORD",
        5 => "REG_DWORD_BIG_ENDIAN",
        6 => "REG_LINK",
        7 => "REG_MULTI_SZ",
        8 => "REG_RESOURCE_LIST",
        11 => "REG_QWORD",
        _ => "REG_?",
    }
}

fn search_applications(conn: &Connection, q: &Query, limit: usize) -> rusqlite::Result<(Vec<Hit>, bool)> {
    let mut sql = Sql::new();
    sql.conditions.push("a.is_present = 1".into());
    let mut terms: Vec<String> = q.app.iter().cloned().collect();
    terms.extend(q.include.iter().filter_map(|t| match t {
        Term::Contains(s) => Some(s.to_lowercase()),
        _ => None,
    }));
    for t in &terms {
        let p = sql.param(contains_pattern(t));
        sql.conditions.push(format!("(a.display_name_folded LIKE {p} ESCAPE '\\' OR wm_fold(ifnull(a.publisher, '')) LIKE {p} ESCAPE '\\')"));
    }
    for t in &q.exclude {
        if let Term::Contains(s) = t {
            let p = sql.param(contains_pattern(&s.to_lowercase()));
            sql.conditions.push(format!("a.display_name_folded NOT LIKE {p} ESCAPE '\\'"));
        }
    }
    let text = format!(
        "SELECT a.id, a.display_name, ifnull(a.install_location, ''), a.estimated_size_bytes, ifnull(a.publisher, ''), ifnull(a.version, '')
         FROM applications a WHERE {} ORDER BY length(a.display_name), a.display_name_folded LIMIT {}",
        sql.conditions.join(" AND "),
        limit + 1
    );
    let rows: Vec<Hit> = conn
        .prepare(&text)?
        .query_map(rusqlite::params_from_iter(sql.params.iter()), |r| {
            let publisher: String = r.get(4)?;
            let version: String = r.get(5)?;
            Ok(Hit {
                category: Category::Application,
                id: r.get(0)?,
                name: r.get(1)?,
                location: r.get(2)?,
                size: r.get(3)?,
                modified_ft: None,
                detail: [publisher, version].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
            })
        })?
        .collect::<Result<_, _>>()?;
    let truncated = rows.len() > limit;
    Ok((rows.into_iter().take(limit).collect(), truncated))
}

/// Opens a connection for searching.
pub fn open(db_path: &Path) -> Result<Database, wm_database::DatabaseError> {
    let db = Database::open_read_only(db_path)?;
    // Names are stored folded, so case-sensitive LIKE is correct and lets prefix patterns use
    // the name index.
    db.connection().pragma_update(None, "case_sensitive_like", true)?;
    Ok(db)
}

#[derive(Debug, Clone)]
pub struct Request {
    pub generation: u64,
    pub query: Query,
    pub sort: Sort,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct Response {
    pub generation: u64,
    pub result: Result<Outcome, String>,
}

/// A background searcher: each submitted query supersedes the previous one, which is
/// interrupted if still running.
pub struct Searcher {
    requests: Sender<Request>,
    interrupt: Arc<rusqlite::InterruptHandle>,
    busy: Arc<AtomicBool>,
    latest: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Searcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Searcher").finish_non_exhaustive()
    }
}

impl Searcher {
    pub fn start(db_path: &Path, ctx: Context, on_result: impl Fn(Response) + Send + 'static) -> Result<Self, String> {
        let db = open(db_path).map_err(|e| e.to_string())?;
        let interrupt = Arc::new(db.connection().get_interrupt_handle());
        let (tx, rx): (Sender<Request>, Receiver<Request>) = unbounded();
        let busy = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(AtomicU64::new(0));
        let (b2, l2) = (Arc::clone(&busy), Arc::clone(&latest));
        let thread = std::thread::Builder::new()
            .name("wm-search".into())
            .spawn(move || {
                while let Ok(mut req) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        req = newer;
                    }
                    if req.generation < l2.load(Ordering::Acquire) {
                        continue;
                    }
                    b2.store(true, Ordering::Release);
                    let result = search(db.connection(), &req.query, req.sort, req.limit, &ctx);
                    b2.store(false, Ordering::Release);
                    // An interrupted query was superseded; its result is not reported.
                    if req.generation < l2.load(Ordering::Acquire) {
                        continue;
                    }
                    on_result(Response { generation: req.generation, result: result.map_err(|e| e.to_string()) });
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { requests: tx, interrupt, busy, latest, thread: Some(thread) })
    }

    pub fn submit(&self, request: Request) {
        self.latest.fetch_max(request.generation, Ordering::AcqRel);
        if self.busy.load(Ordering::Acquire) {
            self.interrupt.interrupt();
        }
        let _ = self.requests.send(request);
    }
}

impl Drop for Searcher {
    fn drop(&mut self) {
        self.latest.store(u64::MAX, Ordering::Release);
        self.interrupt.interrupt();
        let (dead, _) = unbounded();
        self.requests = dead;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Number of indexed file-system entries (for status text).
pub fn entry_count(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM filesystem_entries", params![], |r| r.get(0))
}
