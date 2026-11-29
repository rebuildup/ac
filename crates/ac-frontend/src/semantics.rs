//! Operation semantics carried by value-producing instructions.
//!
//! The IR preserves *how* each operation computes, not just which operands it
//! takes (design doc §5.1: "整数幅・符号・演算意味(overflow 含む)を命令
//! 意味として保持"). Width, signedness, and overflow behavior are therefore
//! part of the instruction payload: `Add` on `i32` with wrapping semantics
//! and `Add` on `u64` with panicking semantics are different instructions to
//! the analyzer, exactly as they are different `MIR`/`LLVM` operations.
//!
//! These semantics describe the operation's meaning under the analyzed
//! program's own build configuration. Whether overflow *checks* are enabled
//! is a property of the build, recorded per operation by the producer —
//! the IR does not guess.

use serde::{Deserialize, Serialize};

use crate::types::{FloatTy, IntTy};

/// How an integer operation behaves on overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverflowPolicy {
    /// Two's-complement wraparound (Rust release mode, `overflow-checks=off`).
    Wrapping,
    /// Overflow panics (Rust debug mode / `overflow-checks=on`). The panic
    /// itself is an effect the producer records on the instruction's
    /// [`crate::EffectSet`] (typically [`crate::Effect::ExternalEffect`]).
    Panicking,
}

/// Integer arithmetic meaning: result type (width + signedness) and overflow
/// behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IntSemantics {
    /// Result integer type; also determines operand interpretation for
    /// arithmetic (operands are the same type in the IR's flat model).
    pub ty: IntTy,
    /// Overflow behavior.
    pub overflow: OverflowPolicy,
}

/// The semantic class of a value-producing operation.
///
/// Carried on [`crate::InstrKind::Unary`], [`crate::InstrKind::Binary`], and
/// related arithmetic instructions so the analyzer never has to infer
/// semantics from operand types alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpSemantics {
    /// Integer arithmetic/bitwise operation. Width, signedness, and overflow
    /// are explicit.
    Int(IntSemantics),
    /// IEEE-754 floating-point operation. Rounding follows the operand
    /// [`FloatTy`]; NaN propagation is IEEE default.
    Float {
        /// Operand/result float type.
        ty: FloatTy,
    },
    /// Boolean logic (`&&`, `||`, `!` on `bool`). Short-circuit behavior is
    /// *not* implied by this tag — the producer lowers short-circuiting
    /// operators to control flow (`If`) and reserves `Bool` semantics for
    /// non-short-circuit boolean ops.
    Bool,
    /// Ordered comparison (`==`, `!=`, `<`, `<=`, `>`, `>=`). Signedness for
    /// integer operands comes from the operand [`Type`]s; float comparisons
    /// are IEEE partial orders (NaN compares false except `!=`).
    Compare,
}

/// Meaning of a [`crate::InstrKind::Cast`] instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CastSemantics {
    /// Integer → integer `as` cast: sign/zero extension or truncation per the
    /// operand and target [`Type::Int`] types; the bit pattern is preserved
    /// modulo width.
    IntToInt {
        /// Overflow behavior of the truncation, matching the source
        /// language's `as` semantics (always wrapping in Rust).
        overflow: OverflowPolicy,
    },
    /// Integer → float `as` cast: rounds to nearest representable value.
    IntToFloat,
    /// Float → integer `as` cast: saturating (Rust `as` semantics — NaN → 0,
    /// out-of-range clamps to min/max).
    FloatToInt,
    /// Float → float `as` cast: `f64`→`f32` may round.
    FloatToFloat,
    /// Reference/raw-pointer → integer cast: yields an address value; the
    /// numeric result is platform-dependent and analyzers must treat it as
    /// opaque data, not a resource quantity.
    PtrToInt,
    /// Integer → pointer cast.
    IntToPtr,
    /// Pointer → pointer cast (e.g. `*const T` → `*const u8`).
    PtrToPtr,
}

impl OpSemantics {
    /// Whether the operation can trap/panic (integer overflow under
    /// [`OverflowPolicy::Panicking`], division by zero, invalid shift).
    ///
    /// This is a semantic property only; whether a trap is *reachable* is
    /// the analyzer's job. Float and boolean ops never trap.
    #[must_use]
    pub fn may_trap(&self) -> bool {
        match self {
            Self::Int(int) => int.overflow == OverflowPolicy::Panicking,
            Self::Float { .. } | Self::Bool | Self::Compare => false,
        }
    }
}

impl CastSemantics {
    /// Whether this cast is between two integer types (the only cast family
    /// whose result range the analyzer can bound precisely from types).
    #[must_use]
    pub fn is_int_to_int(&self) -> bool {
        matches!(self, Self::IntToInt { .. })
    }
}
