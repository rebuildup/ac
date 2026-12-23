//! `ac init`: scaffold the single-package workspace.

use std::path::PathBuf;

use serde_json::json;

use crate::commands::emit;
use crate::error::Result;
use crate::workspace::init_project;

/// Runs `ac init [dir] [--mise]`.
///
/// With `--mise`, also ensures `<root>/mise.toml` pins `ac` at the
/// running version and `<root>/mise.local.toml` carries the
/// PowerShell bare-`ac` hooks — the project-local install path for
/// Windows PowerShell. ac never invokes `mise`; trust and install
/// remain the user's standard `mise trust` / `mise install` steps.
///
/// # Errors
///
/// Existing project markers, mise config conflicts, or I/O failures.
pub fn run(dir: Option<PathBuf>, mise: bool, json: bool) -> Result<()> {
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
    let mise_outcome = if mise {
        Some(crate::mise::ensure(&outcome.root)?)
    } else {
        None
    };
    let value = json!({
        "root": outcome.root.display().to_string(),
        "created": outcome.created,
        "mise_toml": mise_outcome.as_ref().map(|m| m.toml_path.display().to_string()),
        "mise_toml_created": mise_outcome.as_ref().map(|m| m.toml_created),
        "mise_local_toml": mise_outcome.as_ref().map(|m| m.local_path.display().to_string()),
        "mise_local_toml_created": mise_outcome.as_ref().map(|m| m.local_created),
        "mise_version": mise_outcome.as_ref().map(|m| m.version.clone()),
    });
    emit(json, &value, || {
        if outcome.created {
            println!("initialized ac workspace at {}", outcome.root.display());
        } else {
            println!("ac workspace already present at {}", outcome.root.display());
        }
        if let Some(m) = &mise_outcome {
            println!(
                "mise.toml: {} (pin ac {})",
                m.toml_path.display(),
                m.version
            );
            println!("mise.local.toml: {} (pwsh hooks)", m.local_path.display());
            println!(
                "next: mise trust && mise install, cd out and back in, then `ac doctor && ac login`"
            );
        } else {
            println!("next: ac doctor && ac login");
        }
    });
    Ok(())
}
