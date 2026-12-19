//! `ac logout`: discard the stored `AtCoder` session.

use serde_json::json;

use crate::commands::emit;
use crate::error::Result;
use crate::http::Client;
use crate::state::require_project;

/// Runs `ac logout`.
///
/// # Errors
///
/// Missing project or store failures.
pub fn run(json: bool) -> Result<()> {
    let project = require_project()?;
    let client = Client::new(project);
    client.logout()?;
    let value = json!({ "logged_out": true });
    emit(json, &value, || {
        println!("logged out; stored session removed");
    });
    Ok(())
}
