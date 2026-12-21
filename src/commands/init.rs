//! `ac init`: scaffold the single-package workspace.

use std::path::PathBuf;

use serde_json::json;

use crate::commands::emit;
use crate::error::Result;
use crate::workspace::init_project;

/// Runs `ac init [dir]`.
///
/// # Errors
///
/// Existing project markers or I/O failures.
pub fn run(dir: Option<PathBuf>, json: bool) -> Result<()> {
    let target =
        dir.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let outcome = init_project(&target)?;
    if outcome.created {
        let project = crate::state::WorkspaceRoot {
            root: outcome.root.clone(),
            ac_dir: outcome.root.join(".ac"),
        };
        let _ = crate::config::save_config(&project, &crate::config::Config::default());
    }
    let value = json!({
        "root": outcome.root.display().to_string(),
        "created": outcome.created,
    });
    emit(json, &value, || {
        if outcome.created {
            println!("initialized ac workspace at {}", outcome.root.display());
            println!("next: ac doctor && ac login");
        } else {
            println!("ac workspace already present at {}", outcome.root.display());
        }
    });
    Ok(())
}
