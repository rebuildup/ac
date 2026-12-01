//! Structured errors and compiler-diagnostic mapping for extraction.
//!
//! Every failure mode the issue requires — missing Charon binary, missing
//! or mismatched pinned toolchain, compile failure, `has_errors` LLBC,
//! missing `.llbc` output — surfaces as a typed [`ExtractError`] variant.
//! Nothing panics and nothing is silently skipped: an absent analyzer is a
//! first-class error the caller (RA2-4 CLI/TUI integration) can render.

use std::path::PathBuf;
use std::time::Duration;

use ac_llbc_lowering::LoweringError;

use crate::process::StopReason;
use crate::snapshot::SnapshotError;

/// Errors that abort a source → LLBC → Program IR extraction.
#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    /// No usable `charon` binary was found. The analyzer is lazily required:
    /// this is the expected error on machines that never installed it.
    #[error("charon binary not found (probed: {searched:?}); {hint}")]
    CharonUnavailable {
        /// Locations that were probed, for diagnostics.
        searched: Vec<String>,
        /// Human-readable remediation hint.
        hint: String,
    },
    /// `charon` was found but a probe subcommand (`version` /
    /// `toolchain-version`) failed or timed out.
    #[error("charon probe failed: {0}")]
    CharonProbe(String),
    /// The resolved Charon version differs from the pinned release.
    #[error("charon version mismatch: expected {expected}, found {found}")]
    CharonVersionMismatch {
        /// Pinned version prefix (e.g. `0.1.331`).
        expected: String,
        /// Version string reported by the binary.
        found: String,
    },
    /// The toolchain Charon resolved differs from the pinned nightly. This
    /// usually means the pinned `nightly-2026-11-25` rustup toolchain is not
    /// installed.
    #[error(
        "analysis toolchain mismatch: expected {expected}, found {found}; install it with `rustup toolchain install {expected}`"
    )]
    ToolchainMismatch {
        /// Pinned toolchain channel.
        expected: String,
        /// Channel reported by `charon toolchain-version`.
        found: String,
    },
    /// The source snapshot itself is invalid (bad paths, ambiguous entry).
    #[error("invalid source snapshot: {0}")]
    Snapshot(#[from] SnapshotError),
    /// Filesystem or process I/O failure. `path` is the file or executable
    /// involved when known.
    #[error("io error at {}: {source}", path.display())]
    Io {
        /// Path involved in the failure.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The extraction was cancelled through the request's [`CancelToken`].
    #[error("extraction cancelled")]
    Cancelled,
    /// Charon (or a probe) exceeded its wall-clock budget.
    #[error("charon run timed out after {timeout:?}")]
    Timeout {
        /// Budget that was exceeded.
        timeout: Duration,
    },
    /// Charon output exceeded the configured byte cap and the run was
    /// aborted.
    #[error("charon output exceeded {limit} bytes")]
    OutputLimitExceeded {
        /// Configured cap.
        limit: u64,
    },
    /// Charon exited non-zero. `diagnostics` carries best-effort parsed
    /// rustc-style spans; `stderr_tail` preserves the raw tail for display.
    /// The `Display` form embeds a short summary of the first diagnostics
    /// so consumers that only keep `to_string()` (logs, eval drivers)
    /// still see *what* failed, not just how many.
    #[error(
        "charon failed to compile the snapshot ({} diagnostics){}",
        .diagnostics.len(),
        diagnostic_brief(.diagnostics)
    )]
    CompileFailed {
        /// Parsed diagnostics, in emission order.
        diagnostics: Vec<CompileDiagnostic>,
        /// Last bytes of stderr, lossy UTF-8.
        stderr_tail: String,
    },
    /// Charon exited successfully but produced no `.llbc` where expected.
    #[error("charon produced no .llbc at {}", expected.display())]
    MissingLlbc {
        /// Path that was expected to contain the artifact.
        expected: PathBuf,
        /// Last bytes of stderr, lossy UTF-8.
        stderr_tail: String,
    },
    /// Charon exited successfully but the output directory held several
    /// `.llbc` candidates and none matched the requested target.
    #[error("ambiguous .llbc output; candidates: {candidates:?}")]
    AmbiguousLlbc {
        /// `.llbc` file names found in the output directory.
        candidates: Vec<String>,
    },
    /// The produced `.llbc` embeds a `charon_version` different from the
    /// binary that (ostensibly) produced it — e.g. a stale or hand-placed
    /// cache file.
    #[error("llbc charon_version mismatch: expected {expected}, found {found}")]
    LlbcVersionMismatch {
        /// Version reported by the probed binary.
        expected: String,
        /// `charon_version` field inside the document.
        found: String,
    },
    /// The produced `.llbc` has `has_errors` set (crate- or item-level) and
    /// the request did not opt into tolerant extraction.
    #[error("llbc reports has_errors: {}", .diagnostics.join("; "))]
    LlbcHasErrors {
        /// Human-readable list of errored items/crate flag.
        diagnostics: Vec<String>,
    },
    /// The `.llbc` document failed schema deserialization.
    #[error("invalid LLBC document: {0}")]
    LlbcParse(#[from] serde_json::Error),
    /// LLBC → Program IR lowering failed.
    #[error("lowering failed: {0}")]
    Lowering(#[from] LoweringError),
    /// The supervised child run ended in an unexpected stop state that is
    /// not timeout/cancel/output-limit (defensive; should not occur).
    #[error("charon run stopped abnormally: {reason:?}")]
    RunStopped {
        /// Why the runner stopped the child.
        reason: StopReason,
    },
}

impl ExtractError {
    /// Whether this error means "the analyzer is not installed", as opposed
    /// to a failure of an installed analyzer. Callers use this to render a
    /// distinct "install Charon to enable analysis" hint.
    #[must_use]
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::CharonUnavailable { .. })
    }
}

/// Severity of a parsed compiler diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    /// `error[...]` / `error:` diagnostic.
    Error,
    /// `warning[...]` / `warning:` diagnostic.
    Warning,
}

/// A source location as printed by rustc (`file:line:column`, 1-based).
///
/// This is deliberately *not* an [`ac_frontend::SourceSpan`]: pre-lowering
/// diagnostics have no `Program::files` table to index, so they carry the
/// producer-facing file name instead. Once a [`ac_frontend::Program`] exists,
/// spans live in the IR proper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    /// File path as printed by the compiler (snapshot-relative for our runs).
    pub file: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub column: u32,
}

/// A best-effort diagnostic parsed from rustc/charon stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileDiagnostic {
    /// Error or warning.
    pub severity: DiagnosticSeverity,
    /// Lint/error code such as `E0308`, when present.
    pub code: Option<String>,
    /// First line of the diagnostic message.
    pub message: String,
    /// Primary span, when a `--> file:line:col` line followed.
    pub span: Option<SourceLocation>,
}

/// One-line `; `-joined summary of the first few diagnostics, for
/// [`ExtractError::CompileFailed`]'s `Display`. Empty when there are none.
fn diagnostic_brief(diagnostics: &[CompileDiagnostic]) -> String {
    const MAX_SHOWN: usize = 3;
    const MAX_MESSAGE_CHARS: usize = 160;
    if diagnostics.is_empty() {
        return String::new();
    }
    let mut out = String::from(": ");
    for (index, diagnostic) in diagnostics.iter().take(MAX_SHOWN).enumerate() {
        if index > 0 {
            out.push_str("; ");
        }
        out.push_str(match diagnostic.severity {
            DiagnosticSeverity::Error => "error",
            DiagnosticSeverity::Warning => "warning",
        });
        if let Some(code) = &diagnostic.code {
            out.push('[');
            out.push_str(code);
            out.push(']');
        }
        out.push_str(": ");
        let message: String = diagnostic.message.chars().take(MAX_MESSAGE_CHARS).collect();
        out.push_str(&message);
    }
    if diagnostics.len() > MAX_SHOWN {
        use std::fmt::Write as _;
        let _ = write!(out, "; … +{} more", diagnostics.len() - MAX_SHOWN);
    }
    out
}

/// Parses rustc-style human diagnostics from captured stderr.
///
/// Recognizes headers of the form `error[EXXX]: msg`, `error: msg`,
/// `warning[EXXX]: msg`, `warning: msg` and associates the first
/// `--> file:line:col` line within the next few lines. This is intentionally
/// shallow — it exists to give structured spans for the common case, not to
/// reimplement rustc's diagnostic renderer. Unparsed output is still
/// preserved verbatim in [`ExtractError::CompileFailed::stderr_tail`].
#[must_use]
pub fn parse_rustc_diagnostics(stderr: &str) -> Vec<CompileDiagnostic> {
    let lines: Vec<&str> = stderr.lines().collect();
    let mut diagnostics = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let (severity, rest) = if let Some(rest) = trimmed.strip_prefix("error") {
            (DiagnosticSeverity::Error, rest)
        } else if let Some(rest) = trimmed.strip_prefix("warning") {
            (DiagnosticSeverity::Warning, rest)
        } else {
            continue;
        };
        // Require a separator so `error:`/`error[` boundaries are exact and
        // words like `errors:` are not misparsed.
        let (bracketed, rest) = if let Some(rest) = rest.strip_prefix('[') {
            (true, rest)
        } else if let Some(rest) = rest.strip_prefix(':') {
            (false, rest.trim_start())
        } else {
            continue;
        };
        let (code, message) = split_code(rest, bracketed);
        let span = lines[index + 1..]
            .iter()
            .take(4)
            .find_map(|candidate| parse_span_line(candidate));
        diagnostics.push(CompileDiagnostic {
            severity,
            code,
            message: message.to_owned(),
            span,
        });
    }
    diagnostics
}

/// Splits `E0308]: mismatched types` (bracketed form) or a plain message
/// into `(code, message)`.
fn split_code(rest: &str, bracketed: bool) -> (Option<String>, &str) {
    if !bracketed {
        return (None, rest);
    }
    // After `strip_prefix('[')` the remainder looks like `E0308]: msg`.
    if let Some(close) = rest.find("]:") {
        let candidate = &rest[..close];
        if !candidate.is_empty()
            && candidate
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return (Some(candidate.to_owned()), rest[close + 2..].trim_start());
        }
    }
    (None, rest.trim_start())
}

/// Parses `--> path:line:col` span lines.
fn parse_span_line(line: &str) -> Option<SourceLocation> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("-->")?.trim_start();
    // rustc prints `path:line:col`; paths may contain ':' on Windows, so
    // parse from the right.
    let (file, line, column) = rsplit_span(rest)?;
    Some(SourceLocation {
        file: file.to_owned(),
        line,
        column,
    })
}

fn rsplit_span(rest: &str) -> Option<(&str, u32, u32)> {
    let (head, column) = rest.rsplit_once(':')?;
    let (file, line) = head.rsplit_once(':')?;
    if file.is_empty() {
        return None;
    }
    Some((file, line.parse().ok()?, column.parse().ok()?))
}

/// Returns the last `max_bytes` of `stderr` as lossy UTF-8 for error reports.
#[must_use]
pub fn stderr_tail(stderr: &[u8], max_bytes: usize) -> String {
    let start = stderr.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&stderr[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typed_error_with_span() {
        let stderr = "error[E0308]: mismatched types\n --> bad.rs:2:18\n  |\n2 |     let x: u32 = \"nope\";\n  |            ---   ^^^^^^ expected `u32`, found `&str`\n\nerror: aborting due to 1 previous error\n";
        let diagnostics = parse_rustc_diagnostics(stderr);
        assert_eq!(diagnostics.len(), 2);
        let first = &diagnostics[0];
        assert_eq!(first.severity, DiagnosticSeverity::Error);
        assert_eq!(first.code.as_deref(), Some("E0308"));
        assert_eq!(first.message, "mismatched types");
        let span = first.span.as_ref().expect("span");
        assert_eq!(span.file, "bad.rs");
        assert_eq!(span.line, 2);
        assert_eq!(span.column, 18);
        // The trailing `error: aborting...` line also parses, without span.
        assert_eq!(diagnostics[1].message, "aborting due to 1 previous error");
        assert!(diagnostics[1].span.is_none());
    }

    #[test]
    fn parses_warning_without_code() {
        let stderr = "warning: unused variable: `x`\n --> w.rs:1:9\n";
        let diagnostics = parse_rustc_diagnostics(stderr);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Warning);
        assert_eq!(diagnostics[0].code, None);
        assert_eq!(diagnostics[0].span.as_ref().unwrap().line, 1);
    }

    #[test]
    fn ignores_non_diagnostic_lines() {
        let stderr = "   Compiling foo v0.1.0\n    Finished dev profile\n";
        assert_eq!(parse_rustc_diagnostics(stderr).len(), 0);
    }

    #[test]
    fn compile_failed_display_keeps_diagnostic_summary() {
        // Consumers that only keep `to_string()` (eval drivers, logs) must
        // still see what failed — the count alone hid the abc486_e
        // diagnostics during the RA2-5 evaluation (issue #202).
        let err = ExtractError::CompileFailed {
            diagnostics: vec![
                CompileDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    code: Some("E0308".to_owned()),
                    message: "mismatched types".to_owned(),
                    span: None,
                },
                CompileDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    code: None,
                    message: "aborting due to 1 previous error".to_owned(),
                    span: None,
                },
            ],
            stderr_tail: String::new(),
        };
        let text = err.to_string();
        assert!(text.contains("2 diagnostics"), "{text}");
        assert!(text.contains("error[E0308]: mismatched types"), "{text}");
        assert!(
            text.contains("error: aborting due to 1 previous error"),
            "{text}"
        );
    }

    #[test]
    fn stderr_tail_keeps_end() {
        let data = vec![b'x'; 100];
        let tail = stderr_tail(&data, 10);
        assert_eq!(tail.len(), 10);
        assert!(tail.chars().all(|c| c == 'x'));
    }
}
