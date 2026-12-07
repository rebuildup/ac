//! Layer-1 statement document model (issue #139, design doc §4.3).
//!
//! [`StatementDocument`] is the canonical, language-tagged representation
//! of a problem statement produced by structural extraction (HTML →
//! sections, `<pre>` blocks, prose lines) or loaded from a plain-text
//! equivalent. Every content line carries a [`SourceSpan`] into
//! [`StatementDocument::canonical_text`], which is what makes fact-level
//! provenance possible — the gap the E4 spike recorded (§6 of
//! `docs/spikes/evaluation/125-e4-spec-extraction.md`).
//!
//! The canonical text is a line-oriented serialization: one document line
//! per [`ContentLine`], `PRE|` prefixed for verbatim blocks with embedded
//! newlines escaped as `\u{1}`. Byte offsets in spans index into this
//! text, so spans stay valid across re-serialization.

use ac_analysis::{SourceSpan, VersionedRef};
use serde::{Deserialize, Serialize};

/// A parsed problem statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatementDocument {
    /// Problem identifier (e.g. `abc477_b`).
    pub problem: String,
    /// Identity/version/digest of the source statement.
    pub source: VersionedRef,
    /// Canonical line-oriented text; span offsets index into this.
    pub canonical_text: String,
    /// Per-language statement blocks in document order.
    pub languages: Vec<LanguageBlock>,
}

/// One language's statement (`ja`, `en`, ...).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LanguageBlock {
    /// Language tag as declared by the source (`ja`, `en`).
    pub lang: String,
    /// Sections in document order.
    pub sections: Vec<SectionBlock>,
}

/// A titled section (問題文 / Constraints / 入力 / ...).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionBlock {
    /// Section title as written.
    pub title: String,
    /// Content lines in document order.
    pub lines: Vec<ContentLine>,
}

/// One content line: prose or a verbatim `<pre>` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentLine {
    /// A prose line (markup-normalized, whitespace collapsed).
    Prose {
        /// Line text.
        text: String,
        /// Span into `canonical_text`.
        span: SourceSpan,
    },
    /// A verbatim `<pre>` block; embedded newlines are real `\n` in
    /// `text` and `\u{1}` in the canonical serialization.
    Pre {
        /// Verbatim block text.
        text: String,
        /// Span into `canonical_text`.
        span: SourceSpan,
    },
}

impl ContentLine {
    /// The line text (pre blocks return their full verbatim text).
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Prose { text, .. } | Self::Pre { text, .. } => text,
        }
    }

    /// The source span.
    #[must_use]
    pub fn span(&self) -> &SourceSpan {
        match self {
            Self::Prose { span, .. } | Self::Pre { span, .. } => span,
        }
    }
}

/// Builds a [`SourceSpan`] for `line_no`/`byte range` inside
/// `canonical_text`.
#[must_use]
pub fn span_for(problem: &str, line_no: u32, start: u64, end: u64) -> SourceSpan {
    SourceSpan {
        path: problem.to_owned(),
        start: ac_analysis::Position {
            line: line_no,
            column: 1,
            offset: Some(start),
        },
        end: ac_analysis::Position {
            line: line_no,
            column: 1,
            offset: Some(end),
        },
    }
}
