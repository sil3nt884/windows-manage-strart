//! What may be stored about a registry value (threat model 5.4). Pure; changes need a test change.

use wm_windows_api::registry::kind;

/// How much of a value the index keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    /// Name, type, size and searchable text.
    Searchable(String),
    /// Name, type and size only (data too large or not text).
    SizeOnly,
    /// Name, type and size only, and the value is marked protected (never shown or searched).
    Protected,
}

const CREDENTIAL_WORDS: &[&str] = &["password", "pwd", "secret", "token", "key", "credential", "auth", "cookie", "license"];
const SENSITIVE_KEYS: &[&str] = &[r"hklm\security", r"hklm\sam", r"hklm\system\currentcontrolset\control\lsa"];
const MAX_TEXT_BYTES: usize = 1024;

/// `key_path_folded` is the full folded path including the hive's short name (`hklm\software\…`).
pub fn classify(key_path_folded: &str, value_name: &str, value_kind: u32, size: usize, text: Option<String>) -> Stored {
    if SENSITIVE_KEYS.iter().any(|k| key_path_folded == *k || key_path_folded.starts_with(&format!("{k}\\"))) {
        return Stored::Protected;
    }
    if key_path_folded.contains(r"\lsa\") || key_path_folded.ends_with(r"\lsa") {
        return Stored::Protected;
    }
    if matches!(value_kind, kind::BINARY | kind::NONE | kind::RESOURCE_LIST) || value_kind == 9 || value_kind == 10 {
        return Stored::Protected;
    }
    let name = value_name.to_lowercase();
    if CREDENTIAL_WORDS.iter().any(|w| name.contains(w)) {
        return Stored::Protected;
    }
    if size > MAX_TEXT_BYTES {
        return Stored::SizeOnly;
    }
    match text {
        Some(t) => Stored::Searchable(t),
        None => Stored::SizeOnly,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Option<String> {
        Some(s.to_owned())
    }

    #[test]
    fn ordinary_strings_are_searchable() {
        assert_eq!(classify(r"hkcu\software\contoso", "DisplayName", kind::SZ, 20, text("Contoso")), Stored::Searchable("Contoso".into()));
        assert_eq!(classify(r"hklm\software\contoso", "Version", kind::DWORD, 4, text("3")), Stored::Searchable("3".into()));
    }

    #[test]
    fn secret_locations_and_names_are_protected() {
        assert_eq!(classify(r"hklm\security\policy", "x", kind::SZ, 2, text("a")), Stored::Protected);
        assert_eq!(classify(r"hklm\sam\domains", "x", kind::SZ, 2, text("a")), Stored::Protected);
        assert_eq!(classify(r"hklm\system\currentcontrolset\control\lsa", "x", kind::SZ, 2, text("a")), Stored::Protected);
        assert_eq!(classify(r"hklm\system\currentcontrolset\control\lsa\kerberos", "x", kind::SZ, 2, text("a")), Stored::Protected);
        for name in ["Password", "db_pwd", "ClientSecret", "AccessToken", "ProductKey", "Credentials", "AuthHeader", "SessionCookie", "LicenseCode"] {
            assert_eq!(classify(r"hkcu\software\x", name, kind::SZ, 10, text("v")), Stored::Protected, "{name}");
        }
    }

    #[test]
    fn binary_and_large_values_keep_only_size() {
        assert_eq!(classify(r"hkcu\software\x", "Blob", kind::BINARY, 10, None), Stored::Protected);
        assert_eq!(classify(r"hkcu\software\x", "Nothing", kind::NONE, 0, None), Stored::Protected);
        assert_eq!(classify(r"hkcu\software\x", "Res", kind::RESOURCE_LIST, 8, None), Stored::Protected);
        assert_eq!(classify(r"hkcu\software\x", "Long", kind::SZ, 1025, text("…")), Stored::SizeOnly);
        assert_eq!(classify(r"hkcu\software\x", "Link", kind::LINK, 10, None), Stored::SizeOnly);
    }
}
