//! Source-location model for the Program IR (design doc §5.1).
//!
//! Every instruction carries a [`SourceSpan`] so diagnostics and evidence can
//! point back at the analyzed submission. Spans reference a [`FileId`] that
//! indexes [`crate::Program::files`]; they are producer-assigned (e.g. the
//! lowering layer maps LLBC `files` table entries and statement spans onto
//! this model) and are preserved verbatim — the IR never rewrites them.
//!
//! [`crate::Instr::macro_origin`] marks instructions that originate from
//! macro expansion rather than written source. Macro-expanded code keeps its span
//! (the invocation or expansion site, per the producer's choice) but is
//! flagged so the analyzer can treat provenance-sensitive rules accordingly.

use serde::{Deserialize, Serialize};

/// Index into [`crate::Program::files`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FileId(pub u32);

/// A 1-based source position: `line` and `column` count from 1.
///
/// `column` counts characters (Unicode scalar values), matching the convention
/// used by rustc/LLBC diagnostics. Producers that only have byte offsets must
/// convert before constructing a `Position`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Position {
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
}

/// An inclusive-start, exclusive-end source range within one file.
///
/// `end` may equal `start` for zero-width spans (e.g. synthetic instructions
/// introduced by lowering). Both positions must lie in the same file; the
/// invariant is checked by [`crate::Program::validate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceSpan {
    /// File containing the spanned source.
    pub file: FileId,
    /// First character of the span.
    pub start: Position,
    /// One past the last character of the span.
    pub end: Position,
}

impl SourceSpan {
    /// A span covering `start..end` in `file`.
    #[must_use]
    pub const fn new(file: FileId, start: Position, end: Position) -> Self {
        Self { file, start, end }
    }

    /// Whether the span is zero-width (`start == end`).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}
