//! `ac-spec`: canonical Problem Spec DSL and deterministic statement
//! extraction (issue #139, RA1-1).
//!
//! Three-layer pipeline per design doc §4.3:
//!
//! 1. [`atcoder::parse_task_html`] — layer-1 structural extraction:
//!    `AtCoder` HTML → [`document::StatementDocument`] (sections, `<pre>`
//!    blocks, prose lines, all span-tracked).
//! 2. [`extract::extract_spec`] — layer-2 deterministic rules:
//!    document → [`spec::ProblemSpec`] (schema + constraints +
//!    provenance). Uninterpretable input is preserved in
//!    [`spec::ProblemSpec::unparsed`]; nothing is guessed.
//! 3. Layer-3 AI-assisted extraction is *not* implemented here and never
//!    counts as deterministic success ([`spec::ExtractionMethod::
//!    AssistedUnverified`]).
//!
//! [`expr`] is the canonical expression layer: statement spelling
//! variants (`frac{a}{b}`, `min(...)`, whitespace, `\le` vs `<=`,
//! implicit multiplication) normalize to one [`expr::Expr`] AST whose
//! [`expr::Expr::key`] gives an equivalence-decidable serialization for
//! the supported fragment. It deliberately does not claim full
//! mathematical equivalence.
//!
//! [`validate`] checks referential integrity of a spec (symbol
//! references, duplicate ids, contradictory literal bounds).

#![forbid(unsafe_code)]

pub mod atcoder;
pub mod document;
pub mod expr;
pub mod extract;
pub mod limits;
pub mod spec;
pub mod validate;

pub use atcoder::parse_task_html;
pub use document::{ContentLine, LanguageBlock, SectionBlock, StatementDocument};
pub use expr::{Expr, ExprError, LengthUnit, VarRef};
pub use extract::extract_spec;
pub use spec::{
    ChoiceArm, Constraint, Encoding, ExtractionMethod, FactProvenance, IndexRange, OutputLine,
    OutputSpec, PredicateKind, ProblemSpec, RelOp, ResourceLimits, SPEC_SCHEMA_VERSION, Schema,
    Symbol, SymbolId, SymbolType, UnparsedItem, UnparsedStage, VerificationState,
};
pub use validate::{Diagnostic, Severity, validate_spec};
