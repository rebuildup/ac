//! `atc logout`: discard the stored `AtCoder` session.

use serde_json::json;

use crate::commands::emit;
use crate::error::Result;
use crate::http::Client;

/// Runs `atc logout`.
///
/// # Errors
///
/// Missing project or store failures.
pub fn run(json: bool) -> Result<()> {
    let project = crate::workspace::require_root()?;
    logout_session(&project)?;
    let value = json!({ "logged_out": true });
    emit(json, &value, || {
        println!("logged out; stored session removed");
    });
    Ok(())
}

/// Core logout shared by the CLI and the TUI worker.
///
/// # Errors
///
/// Store failures.
pub(crate) fn logout_session(project: &crate::state::WorkspaceRoot) -> Result<()> {
    let client = Client::new(project.clone());
    client.logout()
}
