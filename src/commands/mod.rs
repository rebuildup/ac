//! Command implementations. Each `run` returns [`Result<()>`];
//! `--json` switches human output to a single JSON document on
//! stdout.

pub mod doctor;
pub mod env;
pub mod extension;
pub mod get;
pub mod init;
pub mod join;
pub mod login;
pub mod logout;
pub mod submit;
pub mod test;

use serde_json::Value;

/// Prints `value` as pretty JSON when `json` is set, otherwise runs
/// the human formatter.
pub(crate) fn emit(json: bool, value: &Value, human: impl FnOnce()) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(value).unwrap_or_default()
        );
    } else {
        human();
    }
}
