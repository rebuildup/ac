//! Lenient JSON decoding for `.atc/` state files.
//!
//! `serde_json` rejects a leading UTF-8 BOM, but Windows editors
//! (Notepad, PowerShell `Set-Content -Encoding UTF8`) write one.
//! Without stripping it, a BOM'd `config.json` silently resets every
//! setting to defaults, `session.json` looks logged-out, and
//! `state.json` fails to parse. Only file-backed reads go through
//! here; HTTP/API bodies keep strict decoding.

use serde::de::DeserializeOwned;

/// `serde_json::from_str` that tolerates one leading `\u{feff}`.
///
/// # Errors
///
/// Same as [`serde_json::from_str`].
pub(crate) fn from_str<T: DeserializeOwned>(text: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn bom_prefixed_json_parses() {
        let text = "\u{feff}{\"a\":1}";
        let value: Value = from_str(text).expect("bom json");
        assert_eq!(value["a"], 1);
    }

    #[test]
    fn plain_and_empty_still_behave() {
        let value: Value = from_str("{\"a\":1}").expect("plain");
        assert_eq!(value["a"], 1);
        assert!(from_str::<Value>("\u{feff}not json").is_err());
        assert!(from_str::<Value>("").is_err());
    }
}
