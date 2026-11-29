//! `ac-frontend`: the Program IR — the internal contract consumed by the
//! static resource analyzer (issue #195, RA2-1a; design doc
//! `docs/requirements/static-resource-analysis-design-v0.2.1.md` §5.1–5.2;
//! ADR-0008/0009).
//!
//! # Boundary (R9, architecture.md §8)
//!
//! This crate is a **pure contract and model library**. It defines the
//! typed, serializable representation of an analyzed program that the
//! resource analyzer (RA2-3) consumes. It must not depend on the OJ/session/
//! CLI/TUI/database/AI crates, on the frontend schema crate (`ac-llbc`,
//! built in parallel under RA2-1b), or on `std::process`/filesystem/network
//! APIs. The lowering layer (RA2-1c) maps LLBC bodies onto this IR; this
//! crate never sees LLBC types.
//!
//! # What the IR preserves (design doc §5.1)
//!
//! - **Typed instructions over structured blocks**: [`InstrKind`] covers
//!   constants, arithmetic with explicit integer width/sign/overflow
//!   semantics ([`OpSemantics`]/[`IntSemantics`]), casts, aggregates,
//!   projections, memory read/store, calls, drops, `if`/`loop`/`match`,
//!   `break`/`continue`/`return`/`abort`. Structured-with-blocks was chosen
//!   over a flat CFG because LLBC bodies are structured — see the
//!   [`instr`] module docs for the full rationale.
//! - **SSA def-use**: every definition (parameter, instruction `produces`,
//!   or φ-node) owns a fresh [`ValueId`]; uses refer to ids, never names.
//!   [`InstrKind::Phi`] merges values at loop headers and `if`/`match`
//!   joins. [`Program::validate`] enforces uniqueness and in-range
//!   integrity.
//! - **Value classification**: [`ValueClass`] distinguishes scalar /
//!   aggregate / reference / length / capacity / allocation roles that
//!   resource reasoning needs (design doc §6.2.1).
//! - **Side effects**: every instruction declares an [`EffectSet`]
//!   (`Read`/`Write`/`Parse`/`Buffer`/`Iterator`/`ExternalEffect`/`Unknown`).
//! - **Provenance**: [`SourceSpan`]s (file + position), per-instruction
//!   `macro_origin` flags, resolved call targets ([`CallTarget`]), function
//!   display paths, and library name/version ([`LibraryRef`]).
//!
//! # The Opaque contract
//!
//! Instructions and calls the IR cannot classify are represented as
//! [`InstrKind::Opaque`] carrying declared side effects on the instruction
//! (possibly including [`Effect::Unknown`]) plus an [`OpaqueOp`] whose
//! [`OpaqueCost`]/[`OpaqueTermination`] claims have **no unconditional
//! finite or terminating variant** — a bounded cost or termination proof is only
//! expressible as `Assumed { assumption }`, pinned to a named assumption
//! discharged elsewhere. No unconditional finite upper bound can be derived
//! across an opaque effect; this is enforced by the type shape and by
//! [`Program::validate`] (unknown effects are rejected on non-opaque
//! instructions, and opaque instructions must declare effects).
//!
//! # Serialization
//!
//! All types implement `serde::Serialize`/`Deserialize` for snapshot testing
//! and for transport between the lowering layer and the analyzer. The
//! [`PROGRAM_IR_SCHEMA_VERSION`] constant versions the [`Program`] shape.

pub mod effects;
pub mod function;
pub mod instr;
pub mod ops;
pub mod program;
pub mod semantics;
pub mod span;
pub mod types;
pub mod values;

pub use effects::{Effect, EffectSet};
pub use function::{Block, Function, Param, Signature};
pub use instr::{
    AbortKind, CallTarget, Instr, InstrKind, Label, LoopKind, MatchArm, OpaqueCall, OpaqueCost,
    OpaqueOp, OpaqueTermination, PhiEdge, PhiInput, Place, block_effects,
};
pub use ops::{
    AggregateKind, BinaryOp, ConstValue, IntLiteral, InvalidIntLiteral, Pattern, Projection,
    UnaryOp,
};
pub use program::{
    FunctionId, LibraryRef, PROGRAM_IR_SCHEMA_VERSION, Program, SourceFile, ValidationError,
};
pub use semantics::{CastSemantics, IntSemantics, OpSemantics, OverflowPolicy};
pub use span::{FileId, Position, SourceSpan};
pub use types::{FloatTy, IntTy, Type};
pub use values::{ValueClass, ValueId, ValueInfo, ValueOrigin};
