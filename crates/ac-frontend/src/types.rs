//! Type representation for the Program IR (design doc §5.1).
//!
//! [`Type`] is the IR's own type algebra: it deliberately does **not** depend
//! on any frontend schema crate (e.g. the sibling `ac-llbc` crate built in
//! parallel under RA2-1b). The lowering layer maps frontend types onto this
//! enum; the analyzer consumes only this representation.
//!
//! The enum is intentionally shallow: nominal types (structs, enums, traits)
//! are carried as resolved def paths in [`Type::Adt`] rather than expanded
//! layouts, because layout and field meaning belong to library contracts, not
//! to the IR. [`Type::Opaque`] exists so that unresolved generics or
//! unrepresentable types degrade gracefully instead of being guessed.

use serde::{Deserialize, Serialize};

/// A type as seen by the analyzer.
///
/// Serializes with external tagging, e.g. `"i32"`-carrying
/// `{"int":"i32"}` or `{"ref":{"mutable":true,"pointee":"i32"}}`-style
/// payloads for compound variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    /// The unit type `()`.
    Unit,
    /// The never type `!` — produced only by diverging computations.
    Never,
    /// `bool`.
    Bool,
    /// `char` (Unicode scalar value).
    Char,
    /// A fixed-width integer; see [`IntTy`].
    Int(IntTy),
    /// An IEEE-754 binary float; see [`FloatTy`].
    Float(FloatTy),
    /// A shared (`mutable: false`) or exclusive (`mutable: true`) reference.
    /// Lifetimes are erased: borrow checking is the frontend's job, not the
    /// analyzer's.
    Ref {
        /// Whether the reference allows mutation through it.
        mutable: bool,
        /// The referenced type.
        pointee: Box<Type>,
    },
    /// The unsized `str` type; always reached through [`Type::Ref`].
    Str,
    /// `[T]` — an unsized slice; always reached through [`Type::Ref`].
    Slice {
        /// Element type.
        element: Box<Type>,
    },
    /// `[T; N]` — an array with a statically known length.
    Array {
        /// Element type.
        element: Box<Type>,
        /// Element count. `None` when the producer could not preserve the
        /// constant (e.g. lowered from an opaque source); analyzers must not
        /// assume a length in that case.
        len: Option<u64>,
    },
    /// `(T1, T2, ...)`.
    Tuple(Vec<Type>),
    /// A nominal type resolved to a def path (struct, enum, union, or type
    /// alias target), e.g. `"alloc::vec::Vec"` with type arguments.
    Adt {
        /// Resolved definition path of the nominal type.
        path: String,
        /// Generic type arguments, in declaration order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<Type>,
    },
    /// A function/item signature type, preserved when a function value or
    /// fn-pointer-like value flows through the IR.
    Function {
        /// Parameter types.
        params: Vec<Type>,
        /// Return type.
        ret: Box<Type>,
    },
    /// A type the lowering could not represent (unresolved generic
    /// parameter, associated type, or foreign type system concept).
    ///
    /// `Opaque` types poison precise reasoning locally but never block the
    /// rest of the program; the analyzer treats operations on them through
    /// their [`crate::EffectSet`] and instruction semantics instead.
    Opaque(String),
}

/// Fixed-width integer types, covering every Rust primitive integer type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntTy {
    /// `i8`.
    I8,
    /// `i16`.
    I16,
    /// `i32`.
    I32,
    /// `i64`.
    I64,
    /// `i128`.
    I128,
    /// `isize`.
    Isize,
    /// `u8`.
    U8,
    /// `u16`.
    U16,
    /// `u32`.
    U32,
    /// `u64`.
    U64,
    /// `u128`.
    U128,
    /// `usize`.
    Usize,
}

impl IntTy {
    /// Bit width of the type.
    #[must_use]
    pub const fn bits(self) -> u32 {
        match self {
            Self::I8 | Self::U8 => 8,
            Self::I16 | Self::U16 => 16,
            Self::I32 | Self::U32 => 32,
            Self::I64 | Self::U64 => 64,
            Self::I128 | Self::U128 => 128,
            Self::Isize | Self::Usize => usize::BITS,
        }
    }

    /// Whether the type is signed.
    #[must_use]
    pub const fn is_signed(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::I128 | Self::Isize
        )
    }

    /// The unsigned counterpart with the same width, used when reasoning
    /// about bit patterns (e.g. `as` casts preserve bits).
    #[must_use]
    pub const fn unsigned_counterpart(self) -> Self {
        match self {
            Self::I8 => Self::U8,
            Self::I16 => Self::U16,
            Self::I32 => Self::U32,
            Self::I64 => Self::U64,
            Self::I128 => Self::U128,
            Self::Isize => Self::Usize,
            unsigned => unsigned,
        }
    }
}

/// IEEE-754 binary floating-point types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatTy {
    /// `f32`.
    F32,
    /// `f64`.
    F64,
}

impl FloatTy {
    /// Bit width of the type.
    #[must_use]
    pub const fn bits(self) -> u32 {
        match self {
            Self::F32 => 32,
            Self::F64 => 64,
        }
    }
}
