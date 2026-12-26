//! Cargo config discovery, in Cargo's precedence order.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use toml_edit::DocumentMut;

use crate::error::{AppError, Result, io};

pub(crate) fn visit(
    dir: &Path,
    mut inspect: impl FnMut(&Path, &DocumentMut) -> Result<()>,
) -> Result<()> {
    let home = env::var_os("CARGO_HOME")
        .map(|path| dir.join(path))
        .or_else(|| {
            env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| PathBuf::from(home).join(".cargo"))
        });
    for cargo_dir in dir.ancestors().map(|path| path.join(".cargo")).chain(home) {
        let base = cargo_dir.parent().unwrap_or(dir);
        for file in ["config", "config.toml"] {
            let path = cargo_dir.join(file);
            match fs::metadata(&path) {
                Ok(meta) if meta.is_file() => (),
                Ok(_) => {
                    return Err(AppError::usage(format!(
                        "Cargo config `{}` must be a regular file",
                        path.display()
                    )));
                }
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(io(&path, err)),
            }
            let input = fs::read_to_string(&path).map_err(|err| io(&path, err))?;
            let doc = input.parse().map_err(|_| {
                AppError::usage(format!("cannot parse Cargo config `{}`", path.display()))
            })?;
            inspect(base, &doc)?;
            break;
        }
    }
    Ok(())
}
