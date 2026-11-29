//! Function-level structure: signatures, parameters, bodies.
//!
//! A [`Function`] owns its value table ([`Function::values`], indexed by
//! [`crate::ValueId`]) and a structured [`Block`] body. Parameters are values
//! too: each [`Param`] binds a `ValueId` whose [`crate::ValueInfo::origin`] is
//! [`crate::ValueOrigin::Param`], keeping the def-use model uniform — every
//! name the analyzer sees is an id, never a source identifier.
//!
//! The body is a sequence of [`Instr`]s; control-flow instructions
//! ([`crate::InstrKind::If`], [`crate::InstrKind::Loop`],
//! [`crate::InstrKind::Match`]) nest [`Block`]s recursively. See
//! [`crate::instr`] module docs for why the IR is structured rather than a
//! flat CFG.

use serde::{Deserialize, Serialize};

use crate::instr::Instr;
use crate::span::SourceSpan;
use crate::types::Type;
use crate::values::{ValueId, ValueInfo};

/// A sequence of instructions — the body of a function or a nested control
/// region ([`crate::InstrKind::If`] arm, [`crate::InstrKind::Loop`] body,
/// [`crate::InstrKind::Match`] arm).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Block {
    /// Instructions executed in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instrs: Vec<Instr>,
}

impl Block {
    /// An empty block.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A block wrapping `instrs`.
    #[must_use]
    pub fn of(instrs: Vec<Instr>) -> Self {
        Self { instrs }
    }
}

/// A function parameter: binds a name (diagnostics only) to a [`ValueId`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    /// Source-level parameter name, preserved for diagnostics. Identity is
    /// `value`, never `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The SSA value bound to this parameter.
    pub value: ValueId,
}

/// A function signature: parameters and return type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    /// Parameters in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<Param>,
    /// Return type; [`Type::Never`] for diverging functions.
    pub return_ty: Type,
}

/// One analyzed function.
///
/// `values` is the function's value table: index `i` describes the value
/// named by [`ValueId(i)`]. Entries with [`crate::ValueOrigin::Param`]
/// correspond to [`Signature::params`]; entries with
/// [`crate::ValueOrigin::Instruction`] must each be produced by exactly one
/// instruction (validated).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Function {
    /// Human-readable resolved path, e.g. `"my_crate::solve::main"` or
    /// `"<std[abc123]::vec::Vec<T>>::push"`. Diagnostics and evidence use this;
    /// identity is the function's index in [`crate::Program::functions`]
    /// ([`crate::program::FunctionId`]).
    pub name: String,
    /// Library identity when this function was lowered from a dependency
    /// crate rather than the analyzed submission (design doc §5.1
    /// "ライブラリ版").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<crate::program::LibraryRef>,
    /// Signature.
    pub signature: Signature,
    /// Value table; see type docs.
    pub values: Vec<ValueInfo>,
    /// Structured body.
    pub body: Block,
    /// Source span of the function item (for diagnostics).
    pub span: SourceSpan,
}
