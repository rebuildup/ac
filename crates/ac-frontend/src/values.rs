//! SSA-style value identity and classification (design doc §5.1, §6.1).
//!
//! The IR uses a deliberately simple def-use model: every value definition —
//! function parameter or instruction `produces` — owns a fresh [`ValueId`],
//! and every use refers to a `ValueId` rather than a source-level name. This
//! is the "SSA or equivalent" representation the issue requires: ids are
//! unique per definition (enforced by [`crate::Program::validate`]), so value
//! tracking never depends on identifier spelling, and the moneymap example of
//! design doc §6.1 (`v0 = ReadScalar …`) translates directly.
//!
//! What this model does **not** do: it does not enforce SSA dominance,
//! liveness, or borrow rules. Those are properties the producing frontend
//! already guarantees (MIR/LLBC bodies are in static-single-assignment-ish
//! form with locals lowered to fresh ids); the analyzer re-checks what it
//! relies on.
//!
//! [`ValueClass`] records the *analysis role* of each value — scalar vs
//! aggregate vs reference vs the resource-relevant Length/Capacity/
//! Allocation distinctions — so the resource analyzer can route values
//! without re-deriving kinds from types alone.

use serde::{Deserialize, Serialize};

use crate::types::Type;

/// Identity of an SSA value: an index into [`crate::Function::values`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ValueId(pub u32);

/// What a value *is* for resource analysis, independent of its [`Type`].
///
/// The classes are the design doc §5.1 distinction
/// `ScalarValue / Aggregate / Reference / Length / Capacity / Allocation`.
/// They are roles, not runtime kinds: a `usize` length and a `usize` counter
/// share a type but differ in class, which is exactly what cardinality
/// reasoning needs (design doc §6.2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueClass {
    /// An ordinary scalar (integer, float, bool, char) with no special
    /// resource role.
    Scalar,
    /// A compound value (tuple, struct, enum, array) treated as a unit.
    Aggregate,
    /// A reference or pointer value. References carry aliasing concerns the
    /// analyzer must respect; they are not themselves storage.
    Reference,
    /// A scalar that denotes a length, cardinality, or count — e.g. the `N`
    /// in "N integers follow". The analyzer's size domain consumes these.
    Length,
    /// A scalar that denotes an allocation capacity (e.g. `Vec::capacity`).
    Capacity,
    /// An owning allocation handle (e.g. a `Vec`, `String`, `HashMap` value
    /// itself). Distinct from `Reference`: the allocation's lifetime and
    /// size are what memory analysis tracks.
    Allocation,
    /// The producer could not classify the value — typical for values
    /// produced by [`crate::InstrKind::Opaque`] operations or unresolved
    /// generics. Analyzers must not promote `Unclassified` to a precise
    /// class without evidence.
    Unclassified,
}

/// Where a [`ValueId`] was defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ValueOrigin {
    /// Bound by a function parameter; `index` is the position in
    /// [`crate::Signature::params`].
    Param {
        /// Parameter position.
        index: usize,
    },
    /// Defined by exactly one instruction's `produces` field.
    Instruction,
}

/// Static metadata for one SSA value, stored at
/// [`crate::Function::values`][index].
///
/// [index]: crate::Function::values
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValueInfo {
    /// The value's type. May be [`Type::Opaque`] when unresolved.
    pub ty: Type,
    /// The value's analysis role.
    pub class: ValueClass,
    /// Where the value was defined.
    pub origin: ValueOrigin,
}
