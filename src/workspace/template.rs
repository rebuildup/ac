//! The workspace's editable Rust solution template.

use std::borrow::Cow;
use std::fs;
use std::io::{ErrorKind, Write};

use crate::error::{AppError, Result, io};
use crate::state::WorkspaceRoot;

pub(crate) const DEFAULT: &str = "use std::io::{self, Read};\n\nfn main() {\n    let mut input = String::new();\n    io::stdin().read_to_string(&mut input).unwrap();\n    // TODO: read the problem input and solve it.\n}\n";

pub(super) fn initialize(root: &WorkspaceRoot) -> Result<()> {
    let path = root.atc_dir.join("template.rs");
    root.check_state_path(&path)?;
    let mut staged = tempfile::NamedTempFile::new_in(&root.atc_dir).map_err(|e| io(&path, e))?;
    staged
        .write_all(DEFAULT.as_bytes())
        .map_err(|e| io(&path, e))?;
    match staged.persist_noclobber(&path).map_err(|e| e.error) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => check_regular_file(
            &path,
            &fs::symlink_metadata(&path).map_err(|e| io(&path, e))?,
        ),
        Err(e) => Err(io(&path, e)),
    }
}

/// Takes one UTF-8 snapshot before join starts writing the contest.
pub(crate) fn load(root: &WorkspaceRoot) -> Result<Cow<'static, str>> {
    let path = root.atc_dir.join("template.rs");
    super::boundary::reject_linked_components(&root.root, &path)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) => check_regular_file(&path, &meta)?,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Cow::Borrowed(DEFAULT)),
        Err(e) => return Err(io(&path, e)),
    }
    fs::read_to_string(&path)
        .map(Cow::Owned)
        .map_err(|e| io(&path, e))
}

fn check_regular_file(path: &std::path::Path, meta: &fs::Metadata) -> Result<()> {
    if !meta.is_file() {
        return Err(AppError::usage(format!(
            "solution template `{}` must be a regular file",
            path.display()
        )));
    }
    Ok(())
}
