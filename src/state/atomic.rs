//! Atomic file writes shared by state, config, cache, and activity
//! persistence: sibling tmp file + rename, with a Windows-safe retry
//! because `MoveFileEx` semantics differ when the destination exists.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Result, io};

/// Process-unique tmp suffix so concurrent writers never share a
/// tmp file (parallel test workers, TUI + CLI in the same project).
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to `path` via a sibling tmp file + rename. When
/// `secret` is set the file is created with mode 0600 on Unix.
///
/// # Errors
///
/// I/O failures.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8], secret: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    let tmp = tmp_path(path);
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if secret {
                options.mode(0o600);
            }
        }
        #[cfg(not(unix))]
        let _ = secret;
        let mut file = options.open(&tmp).map_err(|e| io(&tmp, e))?;
        file.write_all(bytes).map_err(|e| io(&tmp, e))?;
        file.sync_all().map_err(|e| io(&tmp, e))?;
    }
    rename_over(&tmp, path)?;
    Ok(())
}

/// `<name>.<pid>-<seq>.tmp` next to `path`, collision-free across
/// threads and processes.
fn tmp_path(path: &Path) -> std::path::PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => path.with_file_name(format!("{name}.{pid}-{seq}.tmp")),
        None => path.with_extension(format!("tmp.{pid}-{seq}")),
    }
}

/// Renames `tmp` onto `path`. On Windows a rename can transiently
/// fail while antivirus/indexers hold the destination open, so a
/// bounded retry follows a short pause; a still-locked destination
/// is removed once and the rename retried.
fn rename_over(tmp: &Path, path: &Path) -> Result<()> {
    for attempt in 0..3 {
        match fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(_) if attempt < 2 => {
                std::thread::sleep(std::time::Duration::from_millis(20 * (attempt + 1)));
            }
            Err(err) => {
                #[cfg(windows)]
                if path.exists() {
                    let _ = fs::remove_file(path);
                    return fs::rename(tmp, path).map_err(|e| io(path, e));
                }
                return Err(io(path, err));
            }
        }
    }
    unreachable!()
}
