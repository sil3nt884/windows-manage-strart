//! The engine's control pipe. Closed request set — status and scan control only; there is no
//! request that runs a program, deletes anything or touches a path. Only SYSTEM and elevated
//! administrators may open the pipe (DACL), and the server also verifies that the connecting
//! process is elevated, because the DACL alone admits an administrator's filtered token on
//! some configurations.

use wm_windows_api::OsError;
use wm_windows_api::event::Event;
use wm_windows_api::pipe::{self, PipeServer};
use wm_windows_api::token::Token;

use crate::{Control, EngineStatus};

pub const PIPE_NAME: &str = r"\\.\pipe\WindowsManager.Engine";
/// SYSTEM and Administrators: full access. Nobody else.
pub const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";
const MAX_REQUEST: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Status,
    Control(Control),
}

pub fn parse_request(bytes: &[u8]) -> Result<Request, String> {
    if bytes.len() > MAX_REQUEST {
        return Err("request too long".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "request is not UTF-8".to_owned())?;
    match text {
        "status" => Ok(Request::Status),
        "pause" => Ok(Request::Control(Control::Pause)),
        "resume" => Ok(Request::Control(Control::Resume)),
        "cancel-scan" => Ok(Request::Control(Control::CancelScan)),
        "rescan" => Ok(Request::Control(Control::Rescan)),
        other => Err(format!("unknown request {:?}", other.chars().take(32).collect::<String>())),
    }
}

pub fn request_text(r: Request) -> &'static str {
    match r {
        Request::Status => "status",
        Request::Control(Control::Pause) => "pause",
        Request::Control(Control::Resume) => "resume",
        Request::Control(Control::CancelScan) => "cancel-scan",
        Request::Control(Control::Rescan | Control::Stop) => "rescan",
    }
}

/// Status as text lines (`key<TAB>value`).
pub fn format_status(s: &EngineStatus) -> String {
    let mut out = format!("ok\nstate\t{}\n", s.state.describe());
    if let Some(p) = s.scan {
        out += &format!("scan\t{} entries, {} directories, {} issues\n", p.entries, p.directories, p.issues);
    }
    if let Some(l) = &s.last_scan {
        out += &format!("last scan\t{l}\n");
    }
    for t in &s.targets {
        out += &format!(
            "watch\t{} ({}): {} batches, last latency {} ms{}\n",
            t.display_root,
            t.mode.describe(),
            t.monitor.batches_applied,
            t.monitor.last_latency_ms.unwrap_or(0),
            t.monitor.last_error.as_ref().map(|e| format!(", error: {e}")).unwrap_or_default()
        );
    }
    if let Some(r) = &s.registry {
        out += &format!("registry\t{} syncs{}\n", r.batches_applied, r.last_error.as_ref().map(|e| format!(", error: {e}")).unwrap_or_default());
    }
    out
}

/// Parses a reply into lines, or the server's error.
pub fn parse_reply(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.lines();
    match lines.next() {
        Some("ok") => Ok(lines
            .map(|l| {
                let (k, v) = l.split_once('\t').unwrap_or((l, ""));
                (k.to_owned(), v.to_owned())
            })
            .collect()),
        Some("error") => Err(lines.collect::<Vec<_>>().join(" ")),
        _ => Err("malformed reply".into()),
    }
}

/// Serves requests until `stop` is set. One client at a time; requests are tiny.
pub fn serve(
    name: &str,
    sddl: &str,
    stop: &Event,
    status: impl Fn() -> EngineStatus,
    control: impl Fn(Control),
) -> Result<(), OsError> {
    let mut first = true;
    loop {
        let server = PipeServer::create(name, sddl, first)?;
        first = false;
        if !server.accept(stop)? {
            return Ok(());
        }
        let elevated = server
            .client_process_id()
            .and_then(Token::of_process)
            .and_then(|t| t.is_elevated())
            .unwrap_or(false);
        let reply = if !elevated {
            "error\nthe caller is not an elevated administrator".to_owned()
        } else {
            match server.read(stop)? {
                None => "error\nrequest too large".to_owned(),
                Some(bytes) => match parse_request(&bytes) {
                    Ok(Request::Status) => format_status(&status()),
                    Ok(Request::Control(c)) => {
                        control(c);
                        "ok\n".to_owned()
                    }
                    Err(e) => format!("error\n{e}"),
                },
            }
        };
        let _ = server.write(reply.as_bytes(), stop);
        server.disconnect();
    }
}

/// Client side: one request, one reply.
pub fn send(request: Request, timeout_ms: u32) -> Result<Vec<(String, String)>, String> {
    let reply = pipe::call(PIPE_NAME, request_text(request).as_bytes(), timeout_ms).map_err(|e| e.to_string())?;
    parse_reply(&reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_closed_request_set_parses() {
        assert_eq!(parse_request(b"status"), Ok(Request::Status));
        assert_eq!(parse_request(b"rescan"), Ok(Request::Control(Control::Rescan)));
        for bad in [&b"Status"[..], b"status\n", b"delete C:\\", b"run program.exe", b"", b"\xff\xfe"] {
            assert!(parse_request(bad).is_err(), "{bad:?}");
        }
        assert!(parse_request(&[b'a'; 65]).is_err());
        // There is no way to request Stop over the pipe.
        assert_ne!(parse_request(b"stop"), Ok(Request::Control(Control::Stop)));
    }

    #[test]
    fn replies_round_trip() {
        assert_eq!(parse_reply(b"ok\nstate\tUp to date\n").unwrap(), vec![("state".into(), "Up to date".into())]);
        assert_eq!(parse_reply(b"error\nnope").unwrap_err(), "nope");
        assert!(parse_reply(b"garbage").is_err());
    }
}
