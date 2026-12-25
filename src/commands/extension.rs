//! `atc extension`: export the bundled MV3 extension into
//! `.atc/browser-extension/` without login or network access.
//!
//! This is the same export `atc login` performs before printing the
//! pairing URL, exposed as a standalone command so users can load,
//! reload, or update the extension on their own schedule. The
//! directory is project-local; there is no global install path.

use serde_json::json;

use crate::browser;
use crate::commands::emit;
use crate::error::Result;

/// Runs `atc extension`.
///
/// # Errors
///
/// Outside an atc workspace, or on filesystem failures.
pub fn run(json: bool) -> Result<()> {
    let project = crate::workspace::require_root()?;
    let dir = browser::export_extension(&project)?;
    let files: Vec<&str> = browser::extension_files()
        .iter()
        .map(|(name, _)| *name)
        .collect();
    emit(json, &json!({ "path": dir, "files": files }), || {
        println!("extension exported to {}", dir.display());
        println!("load it once at chrome://extensions → Developer mode → Load unpacked");
        println!(
            "after updating atc, run `atc extension` again and press Reload on the same entry"
        );
    });
    Ok(())
}
