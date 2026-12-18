//! The search pipe for the signed-in user's Start menu (`windows-manager-start.exe`, which runs
//! without administrator rights).
//!
//! Closed and read-only: one request, `files<TAB><query>`, answered with at most
//! [`MAX_RESULTS`] files and folders from the index. Never registry keys or values, never
//! applications, and nothing that runs or deletes anything. Every path is checked while
//! impersonating the caller and left out unless the caller could see it itself, so the index
//! (which an elevated engine builds over the whole computer) does not reveal other users'
//! files. The DACL admits interactive users only to send a query and read the answer.

use std::path::Path;

use rusqlite::Connection;
use wm_windows_api::OsError;
use wm_windows_api::event::Event;
use wm_windows_api::pipe::{self, PipeServer};

pub const PIPE_NAME: &str = r"\\.\pipe\WindowsManager.UserSearch";
/// SYSTEM and Administrators: full access. Interactive users: read and write (a query and its
/// answer). No one else; app containers and low-integrity callers are not admitted.
pub const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)";
/// Longest query accepted, in characters.
pub const MAX_QUERY_CHARS: usize = 256;
/// Most results in one answer.
pub const MAX_RESULTS: usize = 40;
/// Longest path returned; longer ones are left out.
const MAX_PATH_CHARS: usize = 1024;
const PREFIX: &str = "files\t";

/// One result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub folder: bool,
    pub path: String,
}

/// The query text of a request, or why it is refused.
pub fn parse_request(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > PREFIX.len() + MAX_QUERY_CHARS * 4 {
        return Err("request too long".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "request is not UTF-8".to_owned())?;
    let query = text.strip_prefix(PREFIX).ok_or_else(|| "unknown request".to_owned())?;
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err("query too long".into());
    }
    if query.chars().any(char::is_control) {
        return Err("query contains control characters".into());
    }
    Ok(query.to_owned())
}

pub fn request_bytes(query: &str) -> Vec<u8> {
    format!("{PREFIX}{query}").into_bytes()
}

/// `ok`, then `more` if results were left out, then `F<TAB>path` or `D<TAB>path` lines.
pub fn format_reply(found: &[Found], more: bool) -> String {
    let mut out = String::from("ok\n");
    if more {
        out += "more\n";
    }
    for f in found {
        out += if f.folder { "D\t" } else { "F\t" };
        out += &f.path;
        out.push('\n');
    }
    out
}

/// The results and whether more exist, or the server's error.
pub fn parse_reply(bytes: &[u8]) -> Result<(Vec<Found>, bool), String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines();
    match lines.next() {
        Some("ok") => {}
        Some("error") => return Err(lines.collect::<Vec<_>>().join(" ")),
        _ => return Err("malformed reply".into()),
    }
    let (mut found, mut more) = (Vec::new(), false);
    for line in lines {
        match line.split_once('\t') {
            Some(("F", p)) => found.push(Found { folder: false, path: p.to_owned() }),
            Some(("D", p)) => found.push(Found { folder: true, path: p.to_owned() }),
            _ if line == "more" => more = true,
            _ => return Err("malformed reply".into()),
        }
    }
    Ok((found, more))
}

/// Candidates from the index for `query`: files and folders only. Registry-only queries are
/// refused rather than answered with nothing, so the caller can say why.
pub fn candidates(conn: &Connection, query: &str, clock: &wm_search::Clock) -> Result<(Vec<Found>, bool), String> {
    let q = wm_search::parse(query, clock)?;
    if q.is_empty() {
        return Ok((Vec::new(), false));
    }
    if !q.searches_files() {
        return Err("only files and folders can be searched from the Start menu".into());
    }
    // Room for results the caller cannot see.
    let outcome = wm_search::search_filesystem(conn, &q, MAX_RESULTS * 4).map_err(|e| e.to_string())?;
    let found = outcome
        .hits
        .iter()
        .filter(|h| matches!(h.category, wm_search::Category::File | wm_search::Category::Folder))
        .map(|h| Found { folder: h.category == wm_search::Category::Folder, path: h.full_path() })
        .filter(|f| f.path.chars().count() <= MAX_PATH_CHARS)
        .collect();
    Ok((found, outcome.truncated))
}

/// Keeps the first [`MAX_RESULTS`] candidates the caller can see.
pub fn keep_visible(candidates: Vec<Found>, more: bool, mut visible: impl FnMut(&Path) -> bool) -> (Vec<Found>, bool) {
    let mut kept = Vec::new();
    let mut more = more;
    for c in candidates {
        if kept.len() == MAX_RESULTS {
            more = true;
            break;
        }
        if visible(Path::new(&c.path)) {
            kept.push(c);
        }
    }
    (kept, more)
}

fn clock() -> wm_search::Clock {
    let (now_ft, utc_offset_minutes) = wm_windows_api::time::now_and_utc_offset();
    wm_search::Clock { now_ft, utc_offset_minutes }
}

/// Serves queries until `stop` is set. One client at a time; each query takes milliseconds.
pub fn serve(name: &str, sddl: &str, stop: &Event, index_path: &Path) -> Result<(), OsError> {
    let mut db: Option<wm_database::Database> = None;
    let mut next = PipeServer::create(name, sddl, true)?;
    loop {
        let server = next;
        if !server.accept(stop)? {
            return Ok(());
        }
        // The next instance listens before this one answers, so a caller arriving meanwhile
        // finds the pipe instead of "not found".
        next = PipeServer::create(name, sddl, false)?;
        let reply = match server.read(stop)? {
            None => "error\nrequest too large".to_owned(),
            Some(bytes) => match parse_request(&bytes) {
                Err(e) => format!("error\n{e}"),
                Ok(query) => {
                    if db.is_none() {
                        db = wm_search::open(index_path).ok();
                    }
                    match db.as_ref().map(|d| candidates(d.connection(), &query, &clock())) {
                        None => "error\nthe index cannot be opened".to_owned(),
                        Some(Err(e)) => format!("error\n{e}"),
                        Some(Ok((found, more))) => match server.as_client(|| keep_visible(found, more, wm_windows_api::fs::visible)) {
                            Ok((kept, more)) => format_reply(&kept, more),
                            // Without the caller's identity nothing can be checked, so nothing is shown.
                            Err(e) => format!("error\n{e}"),
                        },
                    }
                }
            },
        };
        let _ = server.write(reply.as_bytes(), stop);
        server.disconnect();
    }
}

/// Client side, as the signed-in user.
pub fn search_files(query: &str, timeout_ms: u32) -> Result<(Vec<Found>, bool), String> {
    search_files_at(PIPE_NAME, query, timeout_ms)
}

/// Client side with a pipe name (tests).
pub fn search_files_at(name: &str, query: &str, timeout_ms: u32) -> Result<(Vec<Found>, bool), String> {
    let reply = pipe::call(name, &request_bytes(query), timeout_ms).map_err(|e| e.to_string())?;
    parse_reply(&reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_file_queries_of_limited_size_parse() {
        assert_eq!(parse_request(b"files\treport ext:pdf").unwrap(), "report ext:pdf");
        assert_eq!(parse_request(b"files\t").unwrap(), "");
        for bad in [&b"status"[..], b"files report", b"run\tx.exe", b"delete\tC:\\", b"\xff\xfe", b"files\ta\nb"] {
            assert!(parse_request(bad).is_err(), "{bad:?}");
        }
        let long = format!("files\t{}", "a".repeat(MAX_QUERY_CHARS + 1));
        assert!(parse_request(long.as_bytes()).is_err());
        let ok = format!("files\t{}", "ü".repeat(MAX_QUERY_CHARS));
        assert!(parse_request(ok.as_bytes()).is_ok());
    }

    #[test]
    fn replies_round_trip() {
        let found = vec![Found { folder: false, path: r"C:\a\b.txt".into() }, Found { folder: true, path: r"C:\a".into() }];
        assert_eq!(parse_reply(format_reply(&found, true).as_bytes()).unwrap(), (found.clone(), true));
        assert_eq!(parse_reply(format_reply(&found, false).as_bytes()).unwrap(), (found, false));
        assert_eq!(parse_reply(b"error\nnope").unwrap_err(), "nope");
        assert!(parse_reply(b"ok\nX\tC:\\").is_err());
        assert!(parse_reply(b"garbage").is_err());
    }

    #[test]
    fn only_what_the_caller_can_see_is_kept() {
        let c: Vec<Found> = (0..100).map(|i| Found { folder: false, path: format!(r"C:\f\{i}.txt") }).collect();
        let (kept, more) = keep_visible(c.clone(), false, |p| !p.to_string_lossy().contains('3'));
        assert_eq!(kept.len(), MAX_RESULTS);
        assert!(more);
        assert!(kept.iter().all(|f| !f.path.contains('3')));
        let (kept, more) = keep_visible(c[..5].to_vec(), false, |_| false);
        assert!(kept.is_empty() && !more);
    }
}
