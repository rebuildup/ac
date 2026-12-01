//! Structured function bodies: the statement tree of LLBC.
//!
//! Upstream `Body::Structured` contains an [`ExprBody`] (a `GExprBody`
//! over [`Block`]): locals plus a tree of [`Block`]s and [`Statement`]s.
//! [`StatementKind`] mirrors Charon's statement enum; payloads that reach
//! into places, rvalues, operands, calls and switches are preserved as raw
//! JSON (see crate docs) while nested control-flow blocks stay typed, so
//! consumers can walk the whole structured tree without losing information.

use serde::{Deserialize, Serialize};

use crate::dedup::{Dedup, Ty};
use crate::span::SerializedSpan;

/// An expression body: locals plus a root [`Block`] of statements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExprBody {
    /// Span covering the whole body.
    pub span: Dedup<SerializedSpan>,
    /// Number of regions existentially bound in this body.
    #[serde(default)]
    pub bound_body_regions: u64,
    /// The local variables of the body.
    pub locals: Locals,
    /// The root block of statements.
    pub body: Block,
    /// Whole-line comments found inside the body, as `(line, texts)`
    /// pairs recorded by Charon's late comment-recovery pass.
    #[serde(default)]
    pub comments: Vec<(u64, Vec<String>)>,
}

/// The local variables of a body.
///
/// Upstream ordering invariant: index 0 is the return-value local, then
/// the `arg_count` input arguments, then intermediate locals.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Locals {
    /// Number of leading locals used for the input arguments.
    #[serde(default)]
    pub arg_count: u64,
    /// The local variables, in index order.
    #[serde(default)]
    pub locals: Vec<Local>,
}

/// A single local variable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Local {
    /// Unique index identifying the variable within the body.
    pub index: u64,
    /// Variable name, `None` for compiler-introduced temporaries.
    #[serde(default)]
    pub name: Option<String>,
    /// Span of the variable declaration.
    pub span: Dedup<SerializedSpan>,
    /// The variable's type (deduplicated `Ty`).
    pub ty: Dedup<Ty>,
    /// Whether the local was declared `mut` (anonymous locals are always
    /// mutable).
    #[serde(default)]
    pub mutable: bool,
    /// Borrow-checking constraints applying to this local.
    #[serde(default)]
    pub borrowck_constraints: Vec<serde_json::Value>,
    /// For drop flags, the place whose initialization state is tracked.
    #[serde(default)]
    pub drop_flag_for: Option<serde_json::Value>,
}

/// A sequence of statements with its own span and id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    /// Span covering the block.
    pub span: Dedup<SerializedSpan>,
    /// Globally-unique identifier of this block.
    #[serde(default)]
    pub id: u64,
    /// The statements of the block, in order.
    pub statements: Vec<Statement>,
}

/// A single statement. May contain nested [`Block`]s (loops, switches,
/// unwind handlers).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Statement {
    /// Span of the statement — the diagnostic span consumers should
    /// propagate.
    pub span: Dedup<SerializedSpan>,
    /// Globally-unique identifier of this statement.
    #[serde(default)]
    pub id: u64,
    /// What the statement does.
    pub kind: StatementKind,
    /// Whole-line comments preceding this statement.
    #[serde(default)]
    pub comments_before: Vec<String>,
}

/// The kind of a [`Statement`].
///
/// Deserialization is deliberately two-layered (untagged):
/// [`StatementKind::Known`] covers every statement kind Charon 0.1.331 can
/// emit, and [`StatementKind::Unknown`] catches kinds introduced by newer
/// Charon versions so schema drift degrades gracefully instead of failing
/// the whole file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StatementKind {
    /// A statement kind modeled by this crate version. Boxed: the known
    /// variants are much larger than the `Unknown` payload.
    Known(Box<KnownStatementKind>),
    /// A statement kind unknown to this crate version (beta schema
    /// drift). The raw `{"Variant": payload}` object or `"Variant"` string
    /// is preserved verbatim for forward compatibility.
    Unknown(serde_json::Value),
}

impl StatementKind {
    /// The upstream variant name of this statement kind, e.g. `"Assign"`.
    ///
    /// For [`StatementKind::Unknown`] this is the single key of the
    /// preserved object, or the string itself for unit-like kinds.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match self {
            StatementKind::Known(kind) => Some(kind.name()),
            StatementKind::Unknown(value) => match value {
                serde_json::Value::String(name) => Some(name.as_str()),
                serde_json::Value::Object(map) if map.len() == 1 => {
                    map.keys().next().map(String::as_str)
                }
                _ => None,
            },
        }
    }
}

/// Statement kinds emitted by Charon 0.1.331, mirroring upstream
/// `llbc_ast::StatementKind` variant-for-variant.
///
/// Payload conventions: leaf values that reach into places, rvalues,
/// operands, calls, switch data, asserts, asm blocks, fn pointers and drop
/// glue are kept as raw JSON ([`serde_json::Value`]); nested control-flow
/// blocks ([`Block`]) are fully typed so the statement tree can be walked.
/// Field order in `serde_json::Value` payloads is upstream's; consumers
/// should treat payload contents as opaque until RA2-1c types them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum KnownStatementKind {
    /// `place = rvalue`. Payload: `[place, rvalue]`.
    Assign(serde_json::Value, serde_json::Value),
    /// Set the discriminant of an enum place. Payload: `[place, variant]`.
    SetDiscriminant(serde_json::Value, u64),
    /// The local should be allocated.
    StorageLive(u64),
    /// The local is deallocated.
    StorageDead(u64),
    /// A place is mentioned but not accessed.
    PlaceMention(serde_json::Value),
    /// Borrow-checking-only statement (fake reads, type constraints,
    /// outlives requirements).
    Borrowck(serde_json::Value),
    /// Drop the value at a place, calling `drop_glue`.
    Drop {
        /// The place being dropped.
        place: serde_json::Value,
        /// Reference to the `drop_glue` function.
        fn_ptr: serde_json::Value,
        /// `Precise` vs `Conditional` drop.
        kind: serde_json::Value,
        /// Cleanup block run when unwinding.
        on_unwind: Block,
    },
    /// Deallocate a `Box` whose pointee was already moved out.
    DropEmptyBox {
        /// The box place being deallocated.
        place: serde_json::Value,
        /// Cleanup block run when unwinding.
        on_unwind: Block,
    },
    /// Check a condition and abort on failure.
    Assert {
        /// The assertion itself (condition, expected value, panic call).
        assert: serde_json::Value,
        /// What to do when the check fails (`Panic`, `UndefinedBehavior`,
        /// `UnwindTerminate`).
        on_failure: serde_json::Value,
        /// Cleanup block run when unwinding.
        on_unwind: Block,
    },
    /// An inline assembly block.
    InlineAsm {
        /// The asm block description and operands.
        asm: serde_json::Value,
        /// Block executed when control flow continues.
        #[serde(default)]
        fallthrough: Option<Block>,
        /// Targets of `AsmOperand::Label` operands.
        #[serde(default)]
        labels: Vec<Block>,
        /// Cleanup block run when unwinding.
        on_unwind: Block,
    },
    /// A function call.
    Call {
        /// The call itself: function operand, arguments, safety.
        call: serde_json::Value,
        /// Where the return value is written.
        dest: serde_json::Value,
        /// Cleanup block run when unwinding.
        on_unwind: Block,
    },
    /// A multi-way branch.
    Switch {
        /// Scrutinee and per-value branch targets.
        data: serde_json::Value,
        /// The target blocks, indexed like upstream `BranchId`s.
        #[serde(default)]
        branches: Vec<Block>,
    },
    /// A structured loop body.
    Loop(Block),
    /// Break out of `n` enclosing loops (0 = innermost).
    Break(u64),
    /// Continue `n` enclosing loops (0 = innermost).
    Continue(u64),
    /// Call to a built-in panicking function.
    Panic {
        /// The panic call.
        call: serde_json::Value,
        /// Cleanup block run when unwinding.
        on_unwind: Block,
    },
    /// Unwinding must stop for ABI reasons or re-panicked cleanup.
    /// Payload: `[reason, function]`.
    UnwindTerminate(serde_json::Value, serde_json::Value),
    /// Unwind out of the current function into its caller.
    UnwindResume,
    /// Return from the function.
    Return,
    /// Reaching this point is undefined behavior.
    UndefinedBehavior,
    /// No-op.
    Nop,
}

impl KnownStatementKind {
    /// The upstream variant name, matching the JSON tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            KnownStatementKind::Assign(..) => "Assign",
            KnownStatementKind::SetDiscriminant(..) => "SetDiscriminant",
            KnownStatementKind::StorageLive(_) => "StorageLive",
            KnownStatementKind::StorageDead(_) => "StorageDead",
            KnownStatementKind::PlaceMention(_) => "PlaceMention",
            KnownStatementKind::Borrowck(_) => "Borrowck",
            KnownStatementKind::Drop { .. } => "Drop",
            KnownStatementKind::DropEmptyBox { .. } => "DropEmptyBox",
            KnownStatementKind::Assert { .. } => "Assert",
            KnownStatementKind::InlineAsm { .. } => "InlineAsm",
            KnownStatementKind::Call { .. } => "Call",
            KnownStatementKind::Switch { .. } => "Switch",
            KnownStatementKind::Loop(_) => "Loop",
            KnownStatementKind::Break(_) => "Break",
            KnownStatementKind::Continue(_) => "Continue",
            KnownStatementKind::Panic { .. } => "Panic",
            KnownStatementKind::UnwindTerminate(..) => "UnwindTerminate",
            KnownStatementKind::UnwindResume => "UnwindResume",
            KnownStatementKind::Return => "Return",
            KnownStatementKind::UndefinedBehavior => "UndefinedBehavior",
            KnownStatementKind::Nop => "Nop",
        }
    }
}
