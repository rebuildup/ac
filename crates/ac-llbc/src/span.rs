//! Source-file table and span types.
//!
//! [`File`] entries form the `files` table that every [`crate::SerializedSpan`]
//! `file_id` refers to. [`SerializedSpan`] is the payload inside
//! [`crate::Dedup`] at span positions; upstream `Span` is a packed `u64`
//! in memory but always serializes through this readable form.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A file identifier. Upstream this is a `u32`-backed index type; we widen
/// to `u64` for platform independence.
pub type FileId = u64;

/// The path/name under which a source file is known to rustc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileName {
    /// A remapped path (e.g. paths into the standard library sysroot).
    Virtual(String),
    /// A local path: a file of the current crate or a dependency.
    Local(String),
    /// A "not real" file name (macro expansion, query result, etc.).
    NotReal(String),
}

/// A source file known to the translation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct File {
    /// The file identifier referenced by [`SpanData::file_id`].
    pub id: FileId,
    /// The path to the file.
    pub name: FileName,
    /// Name of the crate this file comes from.
    pub crate_name: String,
    /// The file contents as seen by rustc, if available.
    pub contents: Option<String>,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A position in a source file: 1-based line, 0-based column.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loc {
    /// The (1-based) line number.
    pub line: u64,
    /// The (0-based) column offset.
    pub col: u64,
}

/// A snippet of source code within a [`File`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanData {
    /// The file this span points into.
    pub file_id: FileId,
    /// Start of the span.
    pub beg: Loc,
    /// End of the span.
    pub end: Loc,
}

/// The serialized form of a span: the span itself plus, for code produced
/// by macro expansion, the span of the macro call site.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerializedSpan {
    /// The source code span; for macro-generated code, the location of the
    /// macro call.
    pub data: SpanData,
    /// Where the code actually comes from, in case of macro
    /// expansion/inlining. `None` for ordinary source spans.
    pub generated_from_span: Option<SpanData>,
}
