//! Local clipboard access for `ac problem copy` (UC-05).
//!
//! The daemon renders the payload; this module only moves text into the
//! OS clipboard. Tool resolution order:
//!
//! 1. `$AC_CLIPBOARD` — explicit command override (receives text on
//!    stdin), for environments none of the defaults cover.
//! 2. Platform defaults: `pbcopy` on macOS; `clip` on Windows;
//!    `wl-copy` (Wayland), `xclip`, `xsel` (X11) elsewhere.
//!
//! Clipboard helpers are spawned with inherited environment — they are
//! interactive user-facing tools, not managed jobs, so the job
//! env-scrubbing rules (ADR-0005) do not apply.

use crate::client::CommandError;

/// Copies `text` to the system clipboard.
///
/// # Errors
///
/// Returns [`CommandError::Failure`] when no clipboard tool is
/// available or the tool exits non-zero.
pub fn copy(text: &str) -> Result<(), CommandError> {
    if let Ok(command) = std::env::var("AC_CLIPBOARD") {
        let command = command.trim();
        if !command.is_empty() {
            return run_clipboard(command, text);
        }
    }
    let mut last_err = None;
    for (program, args) in candidates() {
        match run_clipboard_args(program, args, text) {
            Ok(()) => return Ok(()),
            // Tool absent → try the next candidate; a present-but-failing
            // tool is a real error only when nothing else works, so keep
            // the last error and continue.
            Err(err) if is_not_found(&err) => last_err = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        CommandError::failure(
            "no clipboard tool found; install wl-copy/xclip/xsel or set AC_CLIPBOARD",
        )
    }))
}

#[cfg(target_os = "macos")]
fn candidates() -> &'static [(&'static str, &'static [&'static str])] {
    &[("pbcopy", &[])]
}

#[cfg(target_os = "windows")]
fn candidates() -> &'static [(&'static str, &'static [&'static str])] {
    // `clip.exe` ships with Windows and reads the clipboard text from
    // stdin.
    &[("clip", &[])]
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn candidates() -> &'static [(&'static str, &'static [&'static str])] {
    &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ]
}

/// True when `err` means the program could not be spawned at all.
fn is_not_found(err: &CommandError) -> bool {
    matches!(err, CommandError::Failure(msg) if msg.starts_with("clipboard tool not found"))
}

/// Runs `command` (possibly with arguments) as a clipboard writer.
fn run_clipboard(command: &str, text: &str) -> Result<(), CommandError> {
    let mut parts = command.split_whitespace();
    let program = parts.next().unwrap_or(command);
    let args: Vec<&str> = parts.collect();
    run_clipboard_args(program, &args, text)
}

fn run_clipboard_args(program: &str, args: &[&str], text: &str) -> Result<(), CommandError> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                CommandError::failure(format!("clipboard tool not found: {program}"))
            } else {
                CommandError::failure(format!("cannot spawn clipboard tool {program}: {err}"))
            }
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        // Best-effort: a closed pipe (tool exited early) surfaces via the
        // exit status check below.
        let _ = stdin.write_all(text.as_bytes());
    }
    let status = child
        .wait()
        .map_err(|err| CommandError::failure(format!("clipboard tool {program}: {err}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(CommandError::failure(format!(
            "clipboard tool {program} exited with {status}"
        )))
    }
}
