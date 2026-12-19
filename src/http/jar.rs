//! Cookie jar and credential normalization for the `AtCoder` client.

use std::collections::HashMap;

use super::SESSION_COOKIE;

/// Minimal cookie jar: name → value, `Set-Cookie` aware.
#[derive(Default)]
pub(crate) struct CookieJar {
    cookies: HashMap<String, String>,
}

impl CookieJar {
    /// `Cookie` header value, or `None` when empty.
    pub(crate) fn header_value(&self) -> Option<String> {
        if self.cookies.is_empty() {
            return None;
        }
        Some(
            self.cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    /// Stores one cookie parsed from a `Set-Cookie` value
    /// (`name=value; Attr=...` — attributes are ignored).
    pub(crate) fn apply_set_cookie(&mut self, value: &str) {
        let pair = value.split(';').next().unwrap_or(value).trim();
        let Some((name, val)) = pair.split_once('=') else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if val.trim().is_empty() {
            self.cookies.remove(name);
        } else {
            self.cookies.insert(name.to_owned(), val.trim().to_owned());
        }
    }

    /// Direct insert used by session import/logout.
    pub(crate) fn insert(&mut self, name: &str, value: &str) {
        self.cookies.insert(name.to_owned(), value.to_owned());
    }

    /// Direct remove used by session import/logout.
    pub(crate) fn remove(&mut self, name: &str) {
        self.cookies.remove(name);
    }

    /// Current `REVEL_SESSION` value.
    pub(crate) fn session(&self) -> Option<&str> {
        self.cookies.get(SESSION_COOKIE).map(String::as_str)
    }
}

/// Normalizes a pasted `REVEL_SESSION` value: bare value,
/// `REVEL_SESSION=<v>`, `Cookie: REVEL_SESSION=<v>`, or a full
/// `Set-Cookie` string.
pub(crate) fn normalize_cookie(raw: &str) -> Option<String> {
    let mut value = raw.trim();
    if value.len() >= "cookie:".len() && value[.."cookie:".len()].eq_ignore_ascii_case("cookie:") {
        value = value["cookie:".len()..].trim();
    }
    if let Some((name, rest)) = value.split_once('=') {
        if name.trim().eq_ignore_ascii_case(SESSION_COOKIE) {
            value = rest;
        }
    }
    value = value.split(';').next().unwrap_or(value).trim();
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_jar_roundtrip() {
        let mut jar = CookieJar::default();
        jar.apply_set_cookie("REVEL_SESSION=abc%3D; Path=/; HttpOnly");
        jar.apply_set_cookie("other=1; Path=/");
        assert_eq!(jar.session(), Some("abc%3D"));
        let header = jar.header_value().expect("header");
        assert!(header.contains("REVEL_SESSION=abc%3D"));
        assert!(header.contains("other=1"));
    }

    #[test]
    fn cookie_normalization() {
        assert_eq!(
            normalize_cookie("Cookie: REVEL_SESSION=abc; Path=/").as_deref(),
            Some("abc")
        );
        assert!(normalize_cookie("  ").is_none());
        assert!(normalize_cookie("REVEL_SESSION=has space").is_none());
    }
}
