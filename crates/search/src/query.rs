//! The search language. Pure: parsing needs only the current time and the local UTC offset.
//!
//! ```text
//! chrome                 name contains "chrome" (case-insensitive unless case:yes)
//! "program files"        a phrase
//! -setup                 exclude names containing "setup"
//! *.dll  setup?.exe      wildcards on the name
//! appdata\local          a partial path (any term containing a backslash)
//! ext:exe,dll            extensions
//! type:file | type:folder
//! size:>1GB size:<=10MB size:1MB..2GB
//! drive:C
//! modified:today | yesterday | week | month | year | 2024-05-01 | >2024-05-01 | 2024-01-01..2024-02-01
//! path:AppData           the containing folder's path contains "appdata"
//! name:*.dll             wildcard on the name (same as a bare wildcard)
//! regex:^lib.*\.so$      bounded regular expression on the name
//! app:steam              applications named "steam" and files inside their install folders
//! reg:discord            registry keys and values only
//! case:yes               case-sensitive matching
//! ```

/// One condition on the name or path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    Contains(String),
    Wildcard(String),
    PathContains(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryType {
    File,
    Folder,
}

/// Inclusive bounds; `None` is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Range {
    pub min: Option<i64>,
    pub max: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    pub include: Vec<Term>,
    pub exclude: Vec<Term>,
    pub extensions: Vec<String>,
    pub entry_type: Option<EntryType>,
    pub size: Option<Range>,
    /// FILETIME bounds.
    pub modified: Option<Range>,
    pub drives: Vec<char>,
    pub path: Vec<String>,
    pub regex: Option<String>,
    pub app: Option<String>,
    /// Registry search term, if the query is registry-only.
    pub registry: Option<String>,
    pub case_sensitive: bool,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether files are searched (registry-only queries skip them).
    pub fn searches_files(&self) -> bool {
        self.registry.is_none()
    }

    pub fn searches_registry(&self) -> bool {
        self.registry.is_some()
            || (self.app.is_none()
                && self.extensions.is_empty()
                && self.entry_type.is_none()
                && self.size.is_none()
                && self.modified.is_none()
                && self.drives.is_empty()
                && self.path.is_empty()
                && self.regex.is_none()
                && !self.include.is_empty())
    }

    pub fn searches_applications(&self) -> bool {
        self.registry.is_none()
            && self.extensions.is_empty()
            && self.entry_type.is_none()
            && self.size.is_none()
            && self.modified.is_none()
            && self.drives.is_empty()
            && self.path.is_empty()
            && self.regex.is_none()
            && (self.app.is_some() || !self.include.is_empty())
    }
}

/// The time context for relative dates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    /// Now, as a FILETIME (100 ns since 1601, UTC).
    pub now_ft: i64,
    /// Local time minus UTC, in minutes.
    pub utc_offset_minutes: i64,
}

const FT_PER_SECOND: i64 = 10_000_000;
const FT_PER_DAY: i64 = 86_400 * FT_PER_SECOND;
/// Days from 1601-01-01 to 1970-01-01.
const DAYS_1601_TO_1970: i64 = 134_774;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    // Howard Hinnant's algorithm; days since 1970-01-01.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

impl Clock {
    /// FILETIME of local midnight starting the local day `days` (since 1970-01-01 local).
    fn local_midnight(&self, local_day: i64) -> i64 {
        (local_day + DAYS_1601_TO_1970) * FT_PER_DAY - self.utc_offset_minutes * 60 * FT_PER_SECOND
    }

    fn today(&self) -> i64 {
        let local_ft = self.now_ft + self.utc_offset_minutes * 60 * FT_PER_SECOND;
        local_ft.div_euclid(FT_PER_DAY) - DAYS_1601_TO_1970
    }
}

fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1601..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    // Reject 2024-02-31 and the like.
    (civil_from_days(days) == (y, m, d)).then_some(days)
}

fn parse_modified(value: &str, clock: &Clock) -> Result<Range, String> {
    let day = |d: i64| (clock.local_midnight(d), clock.local_midnight(d + 1) - 1);
    let today = clock.today();
    let v = value.to_ascii_lowercase();
    let (min, max) = match v.as_str() {
        "today" => day(today),
        "yesterday" => day(today - 1),
        "week" => (clock.local_midnight(today - 6), clock.local_midnight(today + 1) - 1),
        "month" => (clock.local_midnight(today - 29), clock.local_midnight(today + 1) - 1),
        "year" => (clock.local_midnight(today - 364), clock.local_midnight(today + 1) - 1),
        _ => {
            let bad = || format!("modified:{value} is not a date (use today, week, 2024-05-01, >2024-05-01, 2024-01-01..2024-02-01)");
            if let Some((a, b)) = v.split_once("..") {
                let (a, b) = (parse_date(a).ok_or_else(bad)?, parse_date(b).ok_or_else(bad)?);
                return Ok(Range { min: Some(day(a).0), max: Some(day(b).1) });
            }
            if let Some(rest) = v.strip_prefix(">=") {
                return Ok(Range { min: Some(day(parse_date(rest).ok_or_else(bad)?).0), max: None });
            }
            if let Some(rest) = v.strip_prefix('>') {
                return Ok(Range { min: Some(day(parse_date(rest).ok_or_else(bad)?).1 + 1), max: None });
            }
            if let Some(rest) = v.strip_prefix("<=") {
                return Ok(Range { min: None, max: Some(day(parse_date(rest).ok_or_else(bad)?).1) });
            }
            if let Some(rest) = v.strip_prefix('<') {
                return Ok(Range { min: None, max: Some(day(parse_date(rest).ok_or_else(bad)?).0 - 1) });
            }
            day(parse_date(&v).ok_or_else(bad)?)
        }
    };
    Ok(Range { min: Some(min), max: Some(max) })
}

/// `10`, `1.5GB`, `200kb` → bytes (binary units).
pub fn parse_size(text: &str) -> Option<i64> {
    let t = text.trim().to_ascii_lowercase();
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mult: f64 = match unit {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1024.0 * 1024.0,
        "g" | "gb" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let v = n * mult;
    (v.is_finite() && (0.0..9.0e18).contains(&v)).then_some(v.round() as i64)
}

fn parse_size_filter(value: &str) -> Result<Range, String> {
    let bad = || format!("size:{value} is not a size (use >1GB, <=10MB, 1MB..2GB)");
    if let Some((a, b)) = value.split_once("..") {
        return Ok(Range { min: Some(parse_size(a).ok_or_else(bad)?), max: Some(parse_size(b).ok_or_else(bad)?) });
    }
    for (prefix, f) in [
        (">=", (|n| Range { min: Some(n), max: None }) as fn(i64) -> Range),
        ("<=", |n| Range { min: None, max: Some(n) }),
        (">", |n| Range { min: Some(n + 1), max: None }),
        ("<", |n| Range { min: None, max: Some(n - 1) }),
        ("=", |n| Range { min: Some(n), max: Some(n) }),
    ] {
        if let Some(rest) = value.strip_prefix(prefix) {
            return Ok(f(parse_size(rest).ok_or_else(bad)?));
        }
    }
    let n = parse_size(value).ok_or_else(bad)?;
    Ok(Range { min: Some(n), max: Some(n) })
}

fn tokens(input: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut had_quotes = false;
    for c in input.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                had_quotes = true;
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() || had_quotes {
                    out.push(std::mem::take(&mut current));
                }
                had_quotes = false;
            }
            c => current.push(c),
        }
    }
    if quoted {
        return Err("a quotation mark is not closed".into());
    }
    if !current.is_empty() || had_quotes {
        out.push(current);
    }
    Ok(out.into_iter().filter(|t| !t.is_empty()).collect())
}

fn term(text: &str, case_sensitive: bool) -> Term {
    let t = if case_sensitive { text.to_owned() } else { text.to_lowercase() };
    if t.contains('\\') {
        Term::PathContains(t)
    } else if t.contains('*') || t.contains('?') {
        Term::Wildcard(t)
    } else {
        Term::Contains(t)
    }
}

/// Longest accepted regular expression, and the compiled-size limit.
pub const MAX_REGEX_LEN: usize = 256;
pub const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Compiles a query regex with the limits search uses.
pub fn compile_regex(pattern: &str, case_sensitive: bool) -> Result<regex::Regex, String> {
    if pattern.len() > MAX_REGEX_LEN {
        return Err(format!("regular expressions are limited to {MAX_REGEX_LEN} characters"));
    }
    regex::RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_SIZE_LIMIT)
        .nest_limit(32)
        .build()
        .map_err(|e| format!("invalid regular expression: {e}"))
}

pub fn parse(input: &str, clock: &Clock) -> Result<Query, String> {
    let raw = tokens(input)?;
    let mut q = Query { case_sensitive: raw.iter().any(|t| t.eq_ignore_ascii_case("case:yes")), ..Query::default() };
    let cs = q.case_sensitive;
    for token in raw {
        if let Some((key, value)) = token.split_once(':') {
            let known = matches!(
                key.to_ascii_lowercase().as_str(),
                "ext" | "type" | "size" | "drive" | "modified" | "path" | "name" | "regex" | "app" | "reg" | "case"
            );
            if known && value.is_empty() {
                return Err(format!("{key}: needs a value"));
            }
            match key.to_ascii_lowercase().as_str() {
                "ext" => q.extensions.extend(
                    value.split(',').map(|e| e.trim().trim_start_matches('.').to_lowercase()).filter(|e| !e.is_empty()),
                ),
                "type" => {
                    q.entry_type = Some(match value.to_ascii_lowercase().as_str() {
                        "file" | "files" => EntryType::File,
                        "folder" | "folders" | "dir" | "directory" => EntryType::Folder,
                        _ => return Err(format!("type:{value} — use type:file or type:folder")),
                    })
                }
                "size" => q.size = Some(parse_size_filter(value)?),
                "drive" => {
                    let letter = value.trim_end_matches(['\\', ':']);
                    let mut chars = letter.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) if c.is_ascii_alphabetic() => q.drives.push(c.to_ascii_lowercase()),
                        _ => return Err(format!("drive:{value} — use a drive letter, e.g. drive:C")),
                    }
                }
                "modified" => q.modified = Some(parse_modified(value, clock)?),
                "path" => q.path.push(value.to_lowercase()),
                "name" => q.include.push(term(value, cs)),
                "regex" => {
                    compile_regex(value, cs)?;
                    q.regex = Some(value.to_owned());
                }
                "app" => q.app = Some(value.to_lowercase()),
                "reg" => q.registry = Some(value.to_lowercase()),
                "case" => {}
                _ => q.include.push(term(&token, cs)),
            }
        } else if let Some(rest) = token.strip_prefix('-').filter(|r| !r.is_empty()) {
            q.exclude.push(term(rest, cs));
        } else {
            q.include.push(term(&token, cs));
        }
    }
    Ok(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2024-06-15 12:00 UTC.
    fn clock(offset: i64) -> Clock {
        let days = days_from_civil(2024, 6, 15) + DAYS_1601_TO_1970;
        Clock { now_ft: days * FT_PER_DAY + 12 * 3600 * FT_PER_SECOND, utc_offset_minutes: offset }
    }

    fn p(s: &str) -> Query {
        parse(s, &clock(0)).unwrap()
    }

    #[test]
    fn plain_terms_phrases_wildcards_paths_and_exclusions() {
        let q = p(r#"Chrome "Program Files" *.DLL appdata\local -Setup"#);
        assert_eq!(
            q.include,
            vec![
                Term::Contains("chrome".into()),
                Term::Contains("program files".into()),
                Term::Wildcard("*.dll".into()),
                Term::PathContains(r"appdata\local".into()),
            ]
        );
        assert_eq!(q.exclude, vec![Term::Contains("setup".into())]);
        assert!(!q.case_sensitive);
        let cs = p("Chrome case:yes");
        assert!(cs.case_sensitive);
        assert_eq!(cs.include, vec![Term::Contains("Chrome".into())]);
        assert!(p("").is_empty());
        assert!(p("   ").is_empty());
        assert_eq!(p("-").include, vec![Term::Contains("-".into())]);
        assert!(parse("\"open", &clock(0)).is_err());
    }

    #[test]
    fn filters() {
        let q = p("ext:exe,.DLL type:folder drive:c: path:AppData name:*.dll app:Steam");
        assert_eq!(q.extensions, ["exe", "dll"]);
        assert_eq!(q.entry_type, Some(EntryType::Folder));
        assert_eq!(q.drives, ['c']);
        assert_eq!(q.path, ["appdata"]);
        assert_eq!(q.include, vec![Term::Wildcard("*.dll".into())]);
        assert_eq!(q.app.as_deref(), Some("steam"));
        assert_eq!(p("reg:Discord").registry.as_deref(), Some("discord"));
        // Unknown keys and drive paths stay plain terms.
        assert_eq!(p(r"c:\temp").include, vec![Term::PathContains(r"c:\temp".into())]);
        assert_eq!(p("foo:bar").include, vec![Term::Contains("foo:bar".into())]);
        for bad in ["type:car", "drive:CD", "size:huge", "ext:", "modified:someday", "regex:(", "modified:2024-02-31"] {
            assert!(parse(bad, &clock(0)).is_err(), "{bad}");
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1GB"), Some(1 << 30));
        assert_eq!(parse_size("1.5kb"), Some(1536));
        assert_eq!(parse_size("12"), Some(12));
        assert_eq!(parse_size("-1"), None);
        assert_eq!(parse_size("1XB"), None);
        assert_eq!(p("size:>1GB").size, Some(Range { min: Some((1 << 30) + 1), max: None }));
        assert_eq!(p("size:<=10MB").size, Some(Range { min: None, max: Some(10 << 20) }));
        assert_eq!(p("size:1MB..2MB").size, Some(Range { min: Some(1 << 20), max: Some(2 << 20) }));
        assert_eq!(p("size:100").size, Some(Range { min: Some(100), max: Some(100) }));
    }

    #[test]
    fn dates_are_local_days() {
        let utc = parse("modified:today", &clock(0)).unwrap().modified.unwrap();
        let start = (days_from_civil(2024, 6, 15) + DAYS_1601_TO_1970) * FT_PER_DAY;
        assert_eq!(utc, Range { min: Some(start), max: Some(start + FT_PER_DAY - 1) });
        // At UTC+2 local midnight is two hours earlier in UTC.
        let plus2 = parse("modified:today", &clock(120)).unwrap().modified.unwrap();
        assert_eq!(plus2.min, Some(start - 2 * 3600 * FT_PER_SECOND));
        let y = p("modified:yesterday").modified.unwrap();
        assert_eq!(y.max, Some(start - 1));
        let after = p("modified:>2024-06-14").modified.unwrap();
        assert_eq!(after, Range { min: Some(start), max: None });
        let range = p("modified:2024-06-01..2024-06-15").modified.unwrap();
        assert_eq!(range.max, Some(start + FT_PER_DAY - 1));
        assert_eq!(civil_from_days(days_from_civil(2000, 2, 29)), (2000, 2, 29));
    }

    #[test]
    fn regexes_are_bounded() {
        assert!(p(r"regex:^lib.*\.dll$").regex.is_some());
        assert!(compile_regex(&"a".repeat(300), false).is_err());
        assert!(compile_regex("(a{1000}){1000}", false).is_err(), "compiled size limit");
    }

    #[test]
    fn categories_follow_the_filters() {
        assert!(p("chrome").searches_registry());
        assert!(p("chrome").searches_applications());
        assert!(!p("chrome ext:exe").searches_registry());
        assert!(!p("reg:x").searches_files());
        assert!(p("app:steam").searches_applications());
    }
}
