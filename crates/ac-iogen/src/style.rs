//! I/O style selection for skeleton generation and edit judging.

use serde::{Deserialize, Serialize};

/// Input-reader style a skeleton or edit targets.
///
/// `Token`, `Scanner`, and `Line` are the std-only baseline styles (S0):
/// their generated skeletons compile with `rustc --edition 2021` and no
/// external crates. `Proconio` is an optional compatible path emitted
/// only on explicit selection; it is never a substitute for the std-only
/// baseline (issue #141, ADR-0009 D-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IoStyle {
    /// `stdin().lock().bytes()` whitespace-token reader (kit `contest.rs`).
    Token,
    /// `read_to_string` + index cursor `Scanner` (kit `abc.rs`).
    Scanner,
    /// `read_line` per physical line (kit `line_input.rs`).
    Line,
    /// `proconio::input!` macro; requires the external crate.
    Proconio,
}

impl IoStyle {
    /// Stable lowercase name used in diagnostics and file naming.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Token => "token",
            Self::Scanner => "scanner",
            Self::Line => "line",
            Self::Proconio => "proconio",
        }
    }

    /// Whether the style builds with the standard library alone.
    #[must_use]
    pub fn is_std_only(self) -> bool {
        !matches!(self, Self::Proconio)
    }
}

impl std::fmt::Display for IoStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}
