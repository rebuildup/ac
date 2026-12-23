//! `ac init --mise`: project-local mise configuration that makes
//! bare `ac` work inside the project with a single install command.
//!
//! The generated `mise.toml` pins `github:rebuildup/ac` to the
//! running `ac` version and embeds the PowerShell `hooks.enter` /
//! `hooks.leave` pair from [`hooks`]. The managed region is
//! delimited by marker comments so re-runs replace it in place and
//! unrelated user content is preserved byte-for-byte.

mod hooks;

#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{self, Result};

const TOOL_KEY: &str = "\"github:rebuildup/ac\"";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const MARK_BEGIN: &str = "# >>> ac mise hooks (managed by `ac init --mise`)";
const MARK_END: &str = "# <<< ac mise hooks";

/// Result of ensuring `<dir>/mise.toml`.
#[derive(Debug)]
pub struct MiseOutcome {
    /// Path of the managed file.
    pub path: PathBuf,
    /// Whether the file did not exist before.
    pub created: bool,
    /// Pinned `ac` version written to `[tools]`.
    pub version: String,
    /// `mise trust` succeeded (or `mise` is unavailable).
    pub trusted: bool,
    /// `mise install` of the pinned `ac` succeeded (or `mise` is
    /// unavailable / already satisfied).
    pub installed: bool,
}

/// Ensure `<dir>/mise.toml` pins `ac` at [`VERSION`] and carries the
/// managed hook region. Existing unrelated content is preserved;
/// existing unmarked `ac` hooks abort instead of duplicating.
pub fn ensure(dir: &Path) -> Result<MiseOutcome> {
    let mut outcome = ensure_file(dir)?;
    let (trusted, installed) = activate(dir, VERSION);
    outcome.trusted = trusted;
    outcome.installed = installed;
    Ok(outcome)
}

fn ensure_file(dir: &Path) -> Result<MiseOutcome> {
    let path = dir.join("mise.toml");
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
    let merged = merge(content)?;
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
    Ok(MiseOutcome {
        path,
        created,
        version: VERSION.to_string(),
        trusted: false,
        installed: false,
    })
}

/// Best-effort activation: trust the config and install the pinned
/// `ac` so the hooks resolve from the next prompt. Both steps are
/// no-ops when `mise` is not on PATH or when they fail — the caller
/// reports the flags and prints the manual fallback.
fn activate(dir: &Path, version: &str) -> (bool, bool) {
    let trusted = run_mise(dir, &["trust", "mise.toml"]);
    let installed = run_mise(dir, &["install", &format!("github:rebuildup/ac@{version}")]);
    (trusted, installed)
}

fn run_mise(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("mise")
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Line-based merge: drop managed regions, reject conflicting
/// unmarked `ac` hooks, upsert the `[tools]` pin, append the managed
/// region. Pure string transformation — `mise.toml` is never parsed,
/// so unrelated TOML survives untouched.
fn merge(content: &str) -> Result<String> {
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();

    // Remove every managed region; a lone marker is malformed input.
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
                        "unterminated managed region in mise.toml ({MARK_BEGIN} without {MARK_END})"
                    )));
                }
            }
        } else if lines[i].trim() == MARK_END {
            return Err(error::AppError::usage(format!(
                "orphaned managed-region end marker in mise.toml ({MARK_END})"
            )));
        } else {
            i += 1;
        }
    }

    // Abort on unmarked ac hooks so a hand-copied README snippet or a
    // previous manual setup never duplicates alongside the managed one.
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
                return Err(error::AppError::usage(
                    "mise.toml already contains unmarked ac PowerShell hooks; \
                     remove them or wrap them in the managed region markers",
                ));
            }
            j = end;
        } else {
            j += 1;
        }
    }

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

    // Append the managed hook region at EOF.
    if !lines.last().is_some_and(|l| l.trim().is_empty()) {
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

    let mut out = lines.join("\n");
    if content.is_empty() || content.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}
