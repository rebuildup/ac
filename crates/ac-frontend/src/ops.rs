//! Operand-level operation vocabulary: unary/binary operators, constants,
//! aggregate construction, projections, and match patterns.
//!
//! Operators here are *kinds*; the meaning of each is completed by the
//! [`crate::OpSemantics`] carried on the instruction (width, signedness,
//! overflow, float format). This split keeps the operator set small and
//! language-neutral while preserving per-operation semantics (design doc
//! §5.1).

use serde::{Deserialize, Serialize};

use crate::values::ValueId;

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnaryOp {
    /// Arithmetic negation (`-x`). Integer semantics include overflow
    /// behavior (`iN::MIN` negation); float semantics are IEEE negate.
    Neg,
    /// Bitwise/complement not (`!x`) for integers, or logical not for `bool`
    /// — disambiguated by [`crate::OpSemantics`].
    Not,
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryOp {
    /// `+` — integer add (wrapping/panicking per semantics) or float add.
    Add,
    /// `-` — integer subtract or float subtract.
    Sub,
    /// `*` — integer multiply or float multiply.
    Mul,
    /// `/` — integer division (truncating; division by zero and `MIN / -1`
    /// overflow follow [`crate::OverflowPolicy`]/language panic semantics)
    /// or float division (IEEE, `x/0 = ±inf`, `0/0 = NaN`).
    Div,
    /// `%` — integer remainder (sign follows dividend) or float remainder.
    Rem,
    /// `&` — integer bitwise and.
    BitAnd,
    /// `|` — integer bitwise or.
    BitOr,
    /// `^` — integer bitwise xor.
    BitXor,
    /// `<<` — shift left. Shift amount semantics (masked vs checked) follow
    /// the integer semantics of the operation.
    Shl,
    /// `>>` — shift right; arithmetic for signed, logical for unsigned,
    /// per the operand [`crate::IntTy`].
    Shr,
    /// `==` — equality; for floats, IEEE equality (`NaN != NaN`).
    Eq,
    /// `!=` — inequality.
    Ne,
    /// `<` — less-than; float `<` is IEEE partial (false if NaN).
    Lt,
    /// `<=` — less-or-equal.
    Le,
    /// `>` — greater-than.
    Gt,
    /// `>=` — greater-or-equal.
    Ge,
}

/// A compile-time constant operand.
///
/// Integer constants record signedness and width so the analyzer can reason
/// about ranges without re-deriving them from the value table. The payload is
/// [`IntLiteral`] — canonical decimal text rather than a binary integer — so
/// the full `i128`/`u128` range survives JSON serialization without
/// `arbitrary_precision` (same convention as `ac-analysis`'s `IntegerText`
/// numeric payloads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConstValue {
    /// `()`.
    Unit,
    /// `true`/`false`.
    Bool(bool),
    /// A `char` literal.
    Char(char),
    /// An integer literal of type `ty`.
    Int {
        /// Integer type of the constant.
        ty: crate::types::IntTy,
        /// The constant's value in canonical decimal text.
        value: IntLiteral,
    },
    /// A float literal.
    Float {
        /// Float type of the constant.
        ty: crate::types::FloatTy,
        /// The constant's value.
        value: f64,
    },
    /// A `&'static str` literal; stored as text.
    Str(String),
}

/// A validated canonical integer literal: optional `-`, then digits, no
/// leading zeros (`"0"` itself excepted, `"-0"` rejected). Covers the full
/// `i128`/`u128` range via text, matching `ac-analysis`'s `IntegerText`
/// convention.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct IntLiteral(String);

/// Error returned when text is not a canonical integer literal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid integer literal {input:?}: expected {expected}")]
pub struct InvalidIntLiteral {
    /// The rejected input.
    pub input: String,
    /// What was expected.
    pub expected: &'static str,
}

impl IntLiteral {
    /// Validates and wraps `text`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidIntLiteral`] when `text` is not a canonical integer.
    pub fn new(text: &str) -> Result<Self, InvalidIntLiteral> {
        if is_canonical_integer(text) {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidIntLiteral {
                input: text.to_owned(),
                expected: "canonical integer",
            })
        }
    }

    /// Wraps an `i128` in canonical form.
    #[must_use]
    pub fn from_i128(value: i128) -> Self {
        Self(value.to_string())
    }

    /// Wraps a `u128` in canonical form.
    #[must_use]
    pub fn from_u128(value: u128) -> Self {
        Self(value.to_string())
    }

    /// The canonical text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parses as `i128`; `None` when out of range or negative-for-unsigned
    /// use is intended (callers choose the interpretation).
    #[must_use]
    pub fn as_i128(&self) -> Option<i128> {
        self.0.parse().ok()
    }

    /// Parses as `u128`; `None` when negative or out of range.
    #[must_use]
    pub fn as_u128(&self) -> Option<u128> {
        self.0.parse().ok()
    }
}

impl<'de> Deserialize<'de> for IntLiteral {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        Self::new(&text).map_err(serde::de::Error::custom)
    }
}

/// Canonical-integer check: optional `-`, then digits, no leading zeros.
fn is_canonical_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
        && text != "-0"
}

/// What an [`crate::InstrKind::Aggregate`] constructs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AggregateKind {
    /// `(a, b, …)` tuple construction; `fields` are element values.
    Tuple,
    /// Nominal construction (struct literal, enum variant, union). `path` is
    /// the resolved def path of the nominal type; `variant` is the variant
    /// index for enums (`None` for structs/unions).
    Adt {
        /// Resolved def path of the aggregate type.
        path: String,
        /// Variant index within the enum, declaration order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<u32>,
    },
    /// `[a, b, …]` array construction from explicit elements. Repeated-element
    /// initializers (`[x; N]`) are lowered by the producer — either expanded
    /// or routed through [`crate::InstrKind::Opaque`]; the IR does not guess.
    Array,
}

/// A single projection step applied to a [`crate::Place`] or value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Projection {
    /// Struct/enum-variant field access by declaration-order index.
    /// Tuple fields use the same projection.
    Field(u32),
    /// Array/slice index; the index value must have integer type.
    Index(ValueId),
    /// Reference dereference (`*p`).
    Deref,
}

/// A pattern in a [`crate::InstrKind::Match`] arm.
///
/// Patterns are structural only: bindings do **not** introduce `ValueId`s
/// here. The lowering layer materializes bound values as explicit
/// [`crate::InstrKind::Project`]/[`crate::InstrKind::Read`] instructions at
/// the start of the arm body, keeping the def-use model uniform.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pattern {
    /// `_` — matches anything, binds nothing.
    Wildcard,
    /// A literal constant pattern.
    Const(ConstValue),
    /// A named binding pattern (`x`, `ref x`, `mut x`). `name` is the bound
    /// identifier for diagnostics; the bound value itself is materialized by
    /// lowering (see module docs).
    Bind {
        /// Bound identifier (source name; not used for identity).
        name: String,
    },
    /// Tuple pattern; subpatterns correspond positionally.
    Tuple(Vec<Pattern>),
    /// Nominal pattern (struct/enum variant). `path` is the resolved def
    /// path; `variant` is the enum variant index when applicable; `fields`
    /// are positional subpatterns for bound fields.
    Adt {
        /// Resolved def path of the matched type.
        path: String,
        /// Enum variant index, declaration order (`None` for structs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<u32>,
        /// Field subpatterns in declaration order; `Pattern::Wildcard`
        /// entries mean "matched but not bound".
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<Pattern>,
    },
    /// A pattern shape the lowering could not represent. Matching semantics
    /// are unknown; the analyzer must treat the arm conservatively.
    Opaque {
        /// Producer-supplied description of the unrecognized pattern.
        description: String,
    },
}
