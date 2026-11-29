//! `ac-iogen`: std-only I/O skeleton generation and the edit-boundary
//! judge (issue #141, RA1-4; design doc §9, §12.1 E5, §12.3, §12.4;
//! ADR-0009 D-5, ADR-0010 D-3/D-4).
//!
//! Two independent capabilities share this crate:
//!
//! - [`generate_io`] projects a confirmed [`ac_spec::ProblemSpec`] input
//!   schema onto a Rust I/O skeleton. Three std-only styles
//!   ([`IoStyle::Token`], [`IoStyle::Scanner`], [`IoStyle::Line`]) compile
//!   standalone with `rustc --edition 2021` and zero dependencies (S0);
//!   [`IoStyle::Proconio`] is emitted only on explicit selection and
//!   requires the external `proconio` crate. The unimplemented solve body
//!   is left as `unimplemented!("solve is not implemented")` (§9.1). The
//!   `line` style applies only to schemas that declare line structure
//!   ([`Schema::Line`] nodes); it never infers line structure.
//! - [`judge_edit`] decides whether a local edit (output-variable
//!   inlining, reader swap) is safe, from an explicit [`EditFacts`]
//!   model. It is frontend-independent (ADR-0010 D-4): facts are an input
//!   contract and no analysis frontend or Charon is required.
//!
//! # Kit templates (ADR-0010 D-3)
//!
//! `templates/` vendors the reader substrates byte-identical to
//! atcoder-kit `27c79d7f9dffd5fd382f019ae778d8a1097f37bd`
//! (`rust/templates/{contest,abc,line_input,proconio}.rs`). They are
//! compat-verified assets, not a build or runtime dependency: generated
//! skeletons are self-contained. `tests/fixtures/atcoder-kit-27c79d7/`
//! holds the pinned upstream copies and the test suite asserts byte
//! identity of the generated reader prefix as a permanent regression
//! check. Byte identity is a compatibility check, not the product
//! contract; the kit repository has no standard license set, so
//! diverging from the pinned text requires re-verification.
//!
//! # Supported schema fragment
//!
//! Generation accepts the fragment the extractor emits for ordinary
//! batch I/O: [`Schema::Sequence`], [`Schema::Record`],
//! [`Schema::Scalar`], [`Schema::Repeat`] (including nesting),
//! [`Schema::Line`], with count expressions over integer literals and
//! previously bound variables. [`Schema::Choice`],
//! [`Schema::UntilEof`], [`Schema::RepeatUntil`], and
//! [`Schema::Unknown`] are refused explicitly. String/line-encoded
//! scalars are refused by whitespace-token styles; per-line content
//! restricted to integer tokens (or a single string token) is all the
//! `line` style reads.
//!
//! # Known limits (carried from E5, issue #141)
//!
//! proconio marker conversion (`Usize1` etc.), multiple `input!` calls,
//! use inside conditional branches, `fastout`, non-ASCII tokens,
//! multiple test cases, special output formats, and streaming-required
//! huge inputs are unverified. Facts extraction from source is a
//! separate concern; this crate only judges supplied facts.

#![forbid(unsafe_code)]

mod bindings;
mod edit;
mod generate;
mod inspect;
mod style;
mod template;

pub use ac_spec::ProblemSpec;
pub use edit::{
    DefScope, EditFacts, EditKind, EditPlan, EditRejection, Purity, SymbolFacts, judge_edit,
};
pub use generate::{GenerateError, GeneratedSkeleton, generate_io};
pub use inspect::{consume_order, has_line_structure};
pub use style::IoStyle;
