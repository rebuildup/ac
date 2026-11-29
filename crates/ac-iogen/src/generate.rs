//! `generate_io`: Problem Spec → I/O skeleton source (design doc §9.1,
//! §10 `generate_io(problem, language, style) -> GeneratedSkeleton`).

use std::fmt::Write as _;

use ac_spec::ProblemSpec;

use crate::bindings::{self, Binding};
use crate::inspect::has_line_structure;
use crate::style::IoStyle;
use crate::template;

/// Why a schema/style combination cannot be generated. Every variant is
/// an explicit refusal — the generator never guesses structure it does
/// not understand (conservative fallback contract).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GenerateError {
    /// A schema node outside the supported fragment (`choice`,
    /// `until_eof`, `repeat_until`, `unknown`).
    #[error("unsupported schema node: {0}")]
    UnsupportedNode(&'static str),
    /// `line` style requested for a schema with no [`Schema::Line`]
    /// nodes. Line structure is never inferred.
    #[error("schema has no declared line structure")]
    NoLineStructure,
    /// Scalar encoding a whitespace-token style cannot consume
    /// (`line`/`string` tokens may contain whitespace).
    #[error("unsupported token encoding for whitespace-token styles: {0}")]
    UnsupportedEncoding(String),
    /// Symbol type the generator cannot map to a Rust type.
    #[error("unsupported symbol type for symbol `{0}`")]
    UnsupportedSymbolType(String),
    /// Count expression references a symbol that is not bound earlier.
    #[error("unbound count variable `{0}`")]
    UnboundCountVar(String),
    /// Count expression outside the supported arithmetic fragment.
    #[error("unsupported count expression: {0}")]
    UnsupportedExpr(String),
    /// `line` style content the `read_vi()`/`read_s()` fragment cannot
    /// express (mixed strings, non-flat repeats, ...).
    #[error("unsupported line content: {0}")]
    LineContentUnsupported(String),
    /// A [`Schema::Scalar`] references an undeclared symbol id.
    #[error("unknown symbol id `{0}`")]
    UnknownSymbol(String),
}

/// A generated skeleton: complete Rust source plus the style used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedSkeleton {
    /// Complete `.rs` source: vendored reader prefix + generated `main`.
    pub source: String,
    /// Style the skeleton was generated for.
    pub style: IoStyle,
}

/// Generates an I/O skeleton for `spec`'s input schema under `style`.
///
/// Std-only styles produce self-contained sources compilable with
/// `rustc --edition 2021`; `proconio` output requires the external
/// crate and is emitted only when explicitly selected. The solve body
/// is always `unimplemented!("solve is not implemented")` (§9.1); the
/// output is not a required input format for later analysis.
///
/// # Errors
///
/// [`GenerateError`] when the schema is outside the supported fragment
/// or the style's physical contract is not met (e.g. `line` on a flat
/// token schema).
pub fn generate_io(spec: &ProblemSpec, style: IoStyle) -> Result<GeneratedSkeleton, GenerateError> {
    if style == IoStyle::Line && !has_line_structure(&spec.input) {
        return Err(GenerateError::NoLineStructure);
    }

    let body = match style {
        IoStyle::Line => bindings::lower_line_schema(&spec.input, spec)?.concat(),
        IoStyle::Proconio => {
            let bindings = bindings::lower_token_schema(&spec.input, spec, style)?;
            proconio_body(&bindings)
        }
        _ => {
            let bindings = bindings::lower_token_schema(&spec.input, spec, style)?;
            token_body(&bindings, style)
        }
    };

    let source = format!(
        "{}fn main() {{\n{body}    unimplemented!(\"solve is not implemented\");\n}}\n",
        template::reader_prefix(style)
    );
    Ok(GeneratedSkeleton { source, style })
}

/// `let` statements for token/scanner styles.
fn token_body(bindings: &[Binding], style: IoStyle) -> String {
    let mut out = String::new();
    if style == IoStyle::Scanner {
        out.push_str("    let mut sc = Scanner::new();\n");
    }
    for b in bindings {
        let _ = writeln!(out, "    let {}: {} = {};", b.name, b.ty.std(), b.init);
    }
    out
}

/// `input! { .. }` block for the proconio style.
fn proconio_body(bindings: &[Binding]) -> String {
    let mut out = String::from("    input! {\n");
    for b in bindings {
        let _ = writeln!(out, "        {}: {},", b.name, b.ty.proconio());
    }
    out.push_str("    }\n");
    out
}
