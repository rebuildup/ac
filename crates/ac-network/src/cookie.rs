//! Minimal cookie jar for `atcoder.jp`.
//!
//! `AtCoder` issues `REVEL_SESSION` (the session credential) plus auxiliary
//! cookies such as `REVEL_FLASH`. The jar keeps `name -> value` pairs for
//! the single host we talk to; attribute handling (Path/Domain/Secure)
//! is fixed by the site, so only the value matters for the `Cookie`
//! header. Rotation arrives via `Set-Cookie` on every response and must
//! be persisted by the caller ([`crate::credentials`]).

use std::collections::BTreeMap;

/// Cookie name carrying the `AtCoder` session credential.
pub const SESSION_COOKIE: &str = "REVEL_SESSION";

/// Ordered cookie store for one host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CookieJar {
    cookies: BTreeMap<String, String>,
}

impl CookieJar {
    /// Empty jar.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a cookie value.
    pub fn insert(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.cookies.insert(name.into(), value.into());
    }

    /// Removes a cookie.
    pub fn remove(&mut self, name: &str) {
        self.cookies.remove(name);
    }

    /// Cookie value by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }

    /// `true` when the jar holds no cookies.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// All cookies as `(name, value)` pairs, sorted by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.cookies
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// `Cookie` header value, or `None` when empty.
    #[must_use]
    pub fn header_value(&self) -> Option<String> {
        if self.cookies.is_empty() {
            return None;
        }
        Some(
            self.cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    /// Applies one `Set-Cookie` header value.
    ///
    /// Only the `name=value` pair is kept; attributes are parsed only far
    /// enough to honour deletion (`Max-Age=0` or an `Expires` in the past).
    pub fn apply_set_cookie(&mut self, header: &str) {
        let mut segments = header.split(';');
        let Some(first) = segments.next() else {
            return;
        };
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let mut delete = false;
        for attribute in segments {
            let attribute = attribute.trim();
            if attribute.eq_ignore_ascii_case("max-age=0") {
                delete = true;
            }
        }
        if delete {
            self.cookies.remove(name);
        } else {
            self.cookies
                .insert(name.to_owned(), value.trim().to_owned());
        }
    }

    /// Applies every `Set-Cookie` value from a response.
    pub fn apply_response(&mut self, set_cookies: &[String]) {
        for cookie in set_cookies {
            self.apply_set_cookie(cookie);
        }
    }

    /// Serializes the jar for the credential store: a JSON object mapping
    /// cookie names to values. Values are secrets — never log this.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::from("{");
        for (index, (name, value)) in self.cookies.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&serde_json::to_string(name).unwrap_or_default());
            out.push(':');
            out.push_str(&serde_json::to_string(value).unwrap_or_default());
        }
        out.push('}');
        out
    }

    /// Extracts the `_TS` session-expiry hint embedded in a
    /// `REVEL_SESSION` value (spike #7: the URL-encoded payload carries
    /// `csrf_token` and `_TS` as `%00`-separated fields). Returns unix
    /// seconds, or `None` when the marker or digits are absent. Only the
    /// timestamp leaves this function — the cookie value itself must
    /// never be logged or returned.
    #[must_use]
    pub fn session_expiry_unix(value: &str) -> Option<i64> {
        for (index, _) in value.match_indices("_TS") {
            let mut rest = &value[index + "_TS".len()..];
            // The marker is followed by an encoded colon (`%3A`) or a
            // raw one before the digits.
            for prefix in ["%3A", "%3a", ":"] {
                if let Some(stripped) = rest.strip_prefix(prefix) {
                    rest = stripped;
                    break;
                }
            }
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(expiry) = digits.parse::<i64>() {
                return Some(expiry);
            }
        }
        None
    }

    /// Restores a jar previously written by [`CookieJar::to_json`].
    ///
    /// # Errors
    ///
    /// Returns a description when the payload is not a JSON string map.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let map: BTreeMap<String, String> =
            serde_json::from_str(text).map_err(|err| err.to_string())?;
        Ok(Self { cookies: map })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_value_joins_pairs() {
        let mut jar = CookieJar::new();
        assert_eq!(jar.header_value(), None);
        jar.insert("REVEL_SESSION", "abc");
        jar.insert("REVEL_FLASH", "");
        assert_eq!(
            jar.header_value().as_deref(),
            Some("REVEL_FLASH=; REVEL_SESSION=abc")
        );
    }

    #[test]
    fn set_cookie_parses_name_value_and_ignores_attributes() {
        let mut jar = CookieJar::new();
        jar.apply_set_cookie(
            "REVEL_SESSION=xyz%00_TS%3A1; Path=/; HttpOnly; Secure; Max-Age=15552000",
        );
        assert_eq!(jar.get("REVEL_SESSION"), Some("xyz%00_TS%3A1"));
    }

    #[test]
    fn set_cookie_max_age_zero_deletes() {
        let mut jar = CookieJar::new();
        jar.insert("REVEL_SESSION", "abc");
        jar.apply_set_cookie("REVEL_SESSION=; Path=/; Max-Age=0");
        assert_eq!(jar.get("REVEL_SESSION"), None);
    }

    #[test]
    fn json_roundtrip() {
        let mut jar = CookieJar::new();
        jar.insert("REVEL_SESSION", "v%3D");
        let restored = CookieJar::from_json(&jar.to_json()).expect("parse");
        assert_eq!(restored, jar);
    }

    #[test]
    fn session_expiry_extracts_ts_hint() {
        let value = "abc%00csrf_token%3Adeadbeef%00%00_TS%3A1893456000%00";
        assert_eq!(CookieJar::session_expiry_unix(value), Some(1_893_456_000));
        assert_eq!(CookieJar::session_expiry_unix("plain-value"), None);
        assert_eq!(CookieJar::session_expiry_unix("_TS%3A"), None);
        assert_eq!(
            CookieJar::session_expiry_unix("_TS:1700000000"),
            Some(1_700_000_000)
        );
    }

    #[test]
    fn from_json_rejects_garbage() {
        assert!(CookieJar::from_json("not json").is_err());
        assert!(CookieJar::from_json("[1,2]").is_err());
    }
}
