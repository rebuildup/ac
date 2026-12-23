//! `ac init --mise`: project-local mise configuration that makes
//! bare `ac` work inside the project.
//!
//! Two files, each with a single owner:
//!
//! - `mise.toml` — the `[tools]` pin for `github:rebuildup/ac` at
//!   the running version. User-facing and committable; `mise use`
//!   keeps managing it.
//! - `mise.local.toml` — the managed PowerShell `hooks.enter` /
//!   `hooks.leave` region from [`hooks`]. `mise.local.toml` is
//!   mise's designated machine-local override file, so the hooks
//!   stay out of the committable config and need no `include`.
//!
//! Managed regions are delimited by marker comments so re-runs
//! replace them in place and unrelated user content is preserved
//! byte-for-byte. ac never invokes `mise`: trust and install stay
//! the user's standard `mise trust` / `mise install` steps.

mod hooks;

#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{self, Result};

const TOOL_KEY: &str = "\"github:rebuildup/ac\"";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const MISE_TOML: &str = "mise.toml";
const MISE_LOCAL_TOML: &str = "mise.local.toml";
const MARK_BEGIN: &str = "# >>> ac mise hooks (managed by `ac init --mise`)";
const MARK_END: &str = "# <<< ac mise hooks";

/// Result of ensuring the project mise configuration.
#[derive(Debug)]
pub struct MiseOutcome {
    /// `mise.toml` carrying the `[tools]` pin.
    pub toml_path: PathBuf,
    /// Whether `mise.toml` did not exist before.
    pub toml_created: bool,
    /// `mise.local.toml` carrying the managed hook region.
    pub local_path: PathBuf,
    /// Whether `mise.local.toml` did not exist before.
    pub local_created: bool,
    /// Pinned `ac` version written to `[tools]`.
    pub version: String,
}

/// Ensure `<dir>/mise.toml` pins `ac` at [`VERSION`] and
/// `<dir>/mise.local.toml` carries the managed hook region.
/// Existing unrelated content is preserved; existing unmarked
/// `ac` hooks in either file abort instead of duplicating.
pub fn ensure(dir: &Path) -> Result<MiseOutcome> {
    // mise.toml first: its unmarked-hook check guards against
    // duplicating hooks that would also fire from mise.local.toml.
    let toml = ensure_file(dir, MISE_TOML, merge_toml)?;
    let local = ensure_file(dir, MISE_LOCAL_TOML, merge_local)?;
    Ok(MiseOutcome {
        toml_path: toml.path,
        toml_created: toml.created,
        local_path: local.path,
        local_created: local.created,
        version: VERSION.to_string(),
    })
}

struct FileOutcome {
    path: PathBuf,
    created: bool,
}

/// Read → merge → write-if-changed for one config file. The merge
/// is a pure line-based transformation; the file is never parsed,
/// so unrelated TOML survives untouched.
fn ensure_file(
    dir: &Path,
    name: &str,
    merge: fn(&str, &str) -> Result<String>,
) -> Result<FileOutcome> {
    let path = dir.join(name);
    let created = !path.exists();
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(error::io(&path, err)),
    };
    // UTF-8 BOM (common from Windows editors) is not `char::is_whitespace`,
    // so it would hide the first line's table header from every check below.
    let (content, bom) = match raw.strip_prefix('\u{feff}') {
        Some(stripped) => (stripped, true),
        None => (raw.as_str(), false),
    };
    if path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return Err(error::AppError::usage(format!(
            "{} is a symlink; refusing to write through it",
            path.display()
        )));
    }
    let merged = merge(name, content)?;
    let out = if bom {
        format!("\u{feff}{merged}")
    } else {
        merged
    };
    if out != raw {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| error::io(parent, e))?;
        }
        fs::write(&path, out).map_err(|e| error::io(&path, e))?;
    }
    Ok(FileOutcome { path, created })
}

fn to_lines(content: &str) -> Vec<String> {
    content.lines().map(str::to_string).collect()
}

fn join_lines(content: &str, lines: Vec<String>) -> String {
    let mut out = lines.join("\n");
    if content.is_empty() || content.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Drop every managed region; a lone marker is malformed input.
fn strip_managed_regions(lines: &mut Vec<String>, file: &str) -> Result<()> {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() == MARK_BEGIN {
            let end = lines[i + 1..]
                .iter()
                .position(|l| l.trim() == MARK_END)
                .map(|p| i + 1 + p);
            match end {
                Some(end) => {
                    lines.drain(i..=end);
                }
                None => {
                    return Err(error::AppError::usage(format!(
                        "unterminated managed region in {file} ({MARK_BEGIN} without {MARK_END})"
                    )));
                }
            }
        } else if lines[i].trim() == MARK_END {
            return Err(error::AppError::usage(format!(
                "orphaned managed-region end marker in {file} ({MARK_END})"
            )));
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// Abort on unmarked ac hooks so a hand-copied README snippet or a
/// previous manual setup never duplicates alongside the managed one.
fn reject_unmarked_ac_hooks(lines: &[String], file: &str) -> Result<()> {
    let mut j = 0;
    while j < lines.len() {
        let t = lines[j].trim_start();
        if t.starts_with("[[hooks.enter]]")
            || t.starts_with("[[hooks.leave]]")
            || t.starts_with("[hooks.enter]")
            || t.starts_with("[hooks.leave]")
        {
            let mut end = j + 1;
            while end < lines.len() && !lines[end].trim_start().starts_with('[') {
                end += 1;
            }
            let block = lines[j..end].join("\n");
            if block.contains("AC_HOOK") || (block.contains("ac.exe") && block.contains("Alias")) {
                return Err(error::AppError::usage(format!(
                    "{file} already contains unmarked ac PowerShell hooks; \
                     remove them or wrap them in the managed region markers"
                )));
            }
            j = end;
        } else {
            j += 1;
        }
    }
    Ok(())
}

/// `mise.toml` merge: strip stale managed regions (including ones
/// written by older `ac init --mise` versions), reject unmarked ac
/// hooks, upsert the `[tools]` pin. Hooks live in `mise.local.toml`.
fn merge_toml(file: &str, content: &str) -> Result<String> {
    let mut lines = to_lines(content);
    strip_managed_regions(&mut lines, file)?;
    reject_unmarked_ac_hooks(&lines, file)?;

    // Upsert the pin inside `[tools]`; append the section when absent.
    let pin = format!("{TOOL_KEY} = \"{VERSION}\"");
    let tools_hdr = lines.iter().position(|l| l.trim() == "[tools]");
    if let Some(h) = tools_hdr {
        let sec_end = lines[h + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .map_or(lines.len(), |p| h + 1 + p);
        let key_pos = lines[h + 1..sec_end].iter().position(|l| {
            let t = l.trim_start();
            t.starts_with(TOOL_KEY) && t[TOOL_KEY.len()..].trim_start().starts_with('=')
        });
        match key_pos {
            Some(p) => lines[h + 1 + p] = pin,
            None => lines.insert(h + 1, pin),
        }
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("[tools]".to_string());
        lines.push(pin);
    }

    Ok(join_lines(content, lines))
}

/// `mise.local.toml` merge: strip managed regions, reject unmarked
/// ac hooks, append the managed hook region at EOF.
fn merge_local(file: &str, content: &str) -> Result<String> {
    let mut lines = to_lines(content);
    strip_managed_regions(&mut lines, file)?;
    reject_unmarked_ac_hooks(&lines, file)?;

    if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.push(String::new());
    }
    lines.push(MARK_BEGIN.to_string());
    lines.push("[[hooks.enter]]".to_string());
    lines.push("shell = \"pwsh\"".to_string());
    lines.push("script = '''".to_string());
    lines.extend(hooks::ENTER_SCRIPT.lines().map(str::to_string));
    lines.push("'''".to_string());
    lines.push(String::new());
    lines.push("[[hooks.leave]]".to_string());
    lines.push("shell = \"pwsh\"".to_string());
    lines.push("script = '''".to_string());
    lines.extend(hooks::LEAVE_SCRIPT.lines().map(str::to_string));
    lines.push("'''".to_string());
    lines.push(MARK_END.to_string());

    Ok(join_lines(content, lines))
}
