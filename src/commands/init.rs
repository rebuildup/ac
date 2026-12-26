//! `atc init`: scaffold the single-package workspace.

use std::path::PathBuf;

use serde_json::json;

use crate::commands::emit;
use crate::error::Result;
use crate::workspace::init_project;

/// Runs `atc init [dir]`.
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
            atc_dir: outcome.root.join(".atc"),
        };
        let _ = crate::config::save_config(&project, &crate::config::Config::default());
    }
    let value = json!({
        "root": outcome.root.display().to_string(),
        "created": outcome.created,
    });
    emit(json, &value, || {
        if outcome.created {
            println!("initialized atc workspace at {}", outcome.root.display());
        } else {
            println!(
                "atc workspace already present at {}",
                outcome.root.display()
            );
        }
        println!("from the workspace directory:");
        println!("  atc doctor          check your setup");
        println!("  atc join abc350_a   start a practice problem without signing in");
        println!("  atc extension      export the browser extension for login");
    });
    Ok(())
}
