//! `ac init`: scaffold the single-package workspace.

use std::path::PathBuf;

use serde_json::json;

use crate::commands::emit;
use crate::error::Result;
use crate::workspace::init_project;

/// Runs `ac init [dir] [--mise]`.
///
/// With `--mise`, also ensures `<root>/mise.toml` pins `ac` at the
/// running version and carries the PowerShell bare-`ac` hooks —
/// the single-command install path for Windows PowerShell.
///
/// # Errors
///
/// Existing project markers, mise.toml conflicts, or I/O failures.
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
        "mise_toml": mise_outcome.as_ref().map(|m| m.path.display().to_string()),
        "mise_created": mise_outcome.as_ref().map(|m| m.created),
        "mise_version": mise_outcome.as_ref().map(|m| m.version.clone()),
        "mise_trusted": mise_outcome.as_ref().map(|m| m.trusted),
        "mise_installed": mise_outcome.as_ref().map(|m| m.installed),
    });
    emit(json, &value, || {
        if outcome.created {
            println!("initialized ac workspace at {}", outcome.root.display());
        } else {
            println!("ac workspace already present at {}", outcome.root.display());
        }
        if let Some(m) = &mise_outcome {
            println!(
                "mise.toml: {} (pin ac {}, pwsh hooks)",
                m.path.display(),
                m.version
            );
            if m.trusted && m.installed {
                println!(
                    "next: cd out and back in (or open a new shell), then `ac doctor && ac login`"
                );
            } else {
                println!(
                    "next: mise trust && mise install, cd out and back in, then `ac doctor && ac login`"
                );
            }
        } else {
            println!("next: ac doctor && ac login");
        }
    });
    Ok(())
}
