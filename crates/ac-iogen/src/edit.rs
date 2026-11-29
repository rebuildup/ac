//! Edit-boundary judge (design doc §9.3, §10 `plan_rewrite` /
//! `validate_rewrite`; ADR-0010 D-4).
//!
//! The judge decides whether a *planned* local edit is safe to apply,
//! from an explicit [`EditFacts`] model supplied by the caller. It is
//! frontend-independent: no analysis frontend, Charon, or Program IR is
//! required — facts may come from a frontend, manual annotation, or any
//! other path, and the judge holds even when no analyzer is installed
//! (design doc §10: `problem_opt`/`diagnostics_opt` both `None`).
//!
//! Covered rules (E5 spike scope, issue #141):
//!
//! - **Output-variable inlining** ([`EditKind::InlineOutputVar`]):
//!   single use as a `println!` argument, top-level definition scope,
//!   pure expression, no `RefCell`-style borrow hazard (§9.3 example).
//! - **Reader swap** ([`EditKind::SwapReader`]): identical logical
//!   consumption order, and the target style must express the schema's
//!   physical contract — `proconio` rejects interleaved I/O,
//!   `line` requires declared line structure, whitespace-token styles
//!   reject whitespace-bearing (line-semantic) tokens.
//!
//! Every plan first passes the staleness gate: the recorded file hash
//! must match [`EditFacts::file_hash`], so edits planned against an
//! older file state are refused rather than applied.

use serde::{Deserialize, Serialize};

use crate::style::IoStyle;

/// Scope a symbol was defined in. Only [`DefScope::TopLevel`] permits
/// output-variable inlining; loop/conditional definitions can change
/// evaluation count or ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefScope {
    /// Function top level.
    TopLevel,
    /// Inside a loop body.
    Loop,
    /// Inside a conditional branch.
    Conditional,
}

/// Purity of the expression bound to a symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purity {
    /// No I/O or other observable side effects.
    Pure,
    /// Contains I/O or other side effects; duplicating or reordering it
    /// changes observable behavior.
    Impure,
    /// Holds a borrow across a mutation (the §9.3 `RefCell` example:
    /// `borrow().len()` then `borrow_mut().push()` then `println!(x)`).
    BorrowHazard,
}

/// Facts about one symbol in the edited file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolFacts {
    /// Symbol name as it appears in the source.
    pub name: String,
    /// Scope of its definition.
    pub def_scope: DefScope,
    /// Number of uses. Inlining requires exactly one.
    pub uses: u32,
    /// Purity of its defining expression.
    pub purity: Purity,
    /// Whether its single use is a `println!`/output argument.
    pub used_as_output_arg: bool,
}

/// Explicit facts model an edit plan is judged against (ADR-0010 D-4
/// input contract). All fields are supplied by the caller; the judge
/// performs no source analysis itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditFacts {
    /// Hash of the file the facts describe. Plans recorded against a
    /// different hash are stale and refused.
    pub file_hash: u64,
    /// Current I/O style of the file.
    pub style: IoStyle,
    /// Logical input consumption order observed in the file (schema
    /// slot/symbol names).
    pub consume_order: Vec<String>,
    /// Whether read and write events interleave (blocks `proconio`,
    /// whose `input!` is a single up-front block).
    pub interleaved_io: bool,
    /// Whether the file's I/O contract includes physical line
    /// structure.
    pub line_structured: bool,
    /// Whether any token may contain whitespace (line-semantic
    /// tokens); blocks swaps to whitespace-separator styles.
    pub needs_line_tokens: bool,
    /// Symbol facts for inlining candidates.
    pub symbols: Vec<SymbolFacts>,
}

/// The edit a plan requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EditKind {
    /// Inline a single-use output-bound variable into its `println!`.
    InlineOutputVar {
        /// Symbol to inline.
        symbol: String,
    },
    /// Replace the input reader with another [`IoStyle`].
    SwapReader {
        /// Target style.
        target: IoStyle,
    },
}

/// A recorded edit plan plus the contract it was validated against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditPlan {
    /// File hash recorded when the plan was made.
    pub file_hash: u64,
    /// Requested edit.
    pub kind: EditKind,
    /// Logical consumption order the schema requires; a reader swap is
    /// refused when the file's observed order differs.
    pub expected_consume_order: Vec<String>,
    /// Whether the target schema declares line structure. Required to
    /// select [`IoStyle::Line`]; irrelevant for other targets.
    pub schema_line_structured: bool,
}

/// Why an edit plan was refused. Every rejection is safe-side: the plan
/// is not applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditRejection {
    /// File hash mismatch: the plan was made against a different file
    /// state (§9.3 stale-edit rule).
    #[error("stale edit plan: file hash mismatch")]
    StalePlan,
    /// Inline target is not a known symbol.
    #[error("unknown symbol `{0}`")]
    UnknownSymbol(String),
    /// Symbol is used more than once; inlining would duplicate
    /// evaluation.
    #[error("symbol `{symbol}` is used {uses} times; inlining would duplicate evaluation")]
    MultipleUse {
        /// Symbol name.
        symbol: String,
        /// Observed use count.
        uses: u32,
    },
    /// Symbol is defined inside a loop or conditional, not at top
    /// level.
    #[error("symbol `{symbol}` is defined in {scope:?} scope")]
    NonTopLevelDefinition {
        /// Symbol name.
        symbol: String,
        /// Observed definition scope.
        scope: DefScope,
    },
    /// The bound expression has side effects.
    #[error("symbol `{symbol}` expression has side effects")]
    ImpureExpression {
        /// Symbol name.
        symbol: String,
    },
    /// The bound expression holds a borrow across a mutation
    /// (RefCell-style hazard, §9.3).
    #[error("symbol `{symbol}` holds a borrow across a mutation")]
    BorrowHazard {
        /// Symbol name.
        symbol: String,
    },
    /// The symbol's use is not an output (`println!`) argument.
    #[error("symbol `{symbol}` use is not an output argument")]
    NotOutputArgument {
        /// Symbol name.
        symbol: String,
    },
    /// `proconio`'s `input!` is a single block and cannot express
    /// interleaved read/write.
    #[error("proconio input! is a single block; cannot express interleaved read/write")]
    InterleavedIo,
    /// `line` style requires the schema to declare line structure.
    #[error("line style requires declared line structure")]
    MissingLineStructure,
    /// Target style treats whitespace as a separator but the schema has
    /// line-semantic (whitespace-bearing) tokens.
    #[error("target style treats whitespace as a separator; schema has whitespace-bearing tokens")]
    WhitespaceTokenConflict,
    /// The file's logical consumption order differs from the schema's.
    #[error("consumption order mismatch: expected {expected:?}, found {actual:?}")]
    ConsumptionOrderMismatch {
        /// Schema-required order.
        expected: Vec<String>,
        /// Observed order.
        actual: Vec<String>,
    },
}

/// Judges `plan` against `facts`. Returns `Ok(())` when every
/// precondition holds, or the first [`EditRejection`] otherwise.
///
/// The staleness gate runs before any rule check: a plan recorded
/// against a different file hash is always refused.
///
/// # Errors
///
/// Returns the first [`EditRejection`] whose precondition fails.
pub fn judge_edit(facts: &EditFacts, plan: &EditPlan) -> Result<(), EditRejection> {
    if facts.file_hash != plan.file_hash {
        return Err(EditRejection::StalePlan);
    }
    match &plan.kind {
        EditKind::InlineOutputVar { symbol } => judge_inline(facts, symbol),
        EditKind::SwapReader { target } => judge_swap(facts, plan, *target),
    }
}

fn judge_inline(facts: &EditFacts, name: &str) -> Result<(), EditRejection> {
    let sym = facts
        .symbols
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| EditRejection::UnknownSymbol(name.to_owned()))?;
    if sym.uses != 1 {
        return Err(EditRejection::MultipleUse {
            symbol: name.to_owned(),
            uses: sym.uses,
        });
    }
    if sym.def_scope != DefScope::TopLevel {
        return Err(EditRejection::NonTopLevelDefinition {
            symbol: name.to_owned(),
            scope: sym.def_scope,
        });
    }
    match sym.purity {
        Purity::Impure => {
            return Err(EditRejection::ImpureExpression {
                symbol: name.to_owned(),
            });
        }
        Purity::BorrowHazard => {
            return Err(EditRejection::BorrowHazard {
                symbol: name.to_owned(),
            });
        }
        Purity::Pure => {}
    }
    if !sym.used_as_output_arg {
        return Err(EditRejection::NotOutputArgument {
            symbol: name.to_owned(),
        });
    }
    Ok(())
}

fn judge_swap(facts: &EditFacts, plan: &EditPlan, target: IoStyle) -> Result<(), EditRejection> {
    if facts.consume_order != plan.expected_consume_order {
        return Err(EditRejection::ConsumptionOrderMismatch {
            expected: plan.expected_consume_order.clone(),
            actual: facts.consume_order.clone(),
        });
    }
    match target {
        IoStyle::Proconio => {
            if facts.interleaved_io {
                return Err(EditRejection::InterleavedIo);
            }
        }
        IoStyle::Line => {
            if !plan.schema_line_structured {
                return Err(EditRejection::MissingLineStructure);
            }
        }
        IoStyle::Token | IoStyle::Scanner => {
            if facts.needs_line_tokens {
                return Err(EditRejection::WhitespaceTokenConflict);
            }
        }
    }
    Ok(())
}
