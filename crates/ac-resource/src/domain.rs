//! Abstract domains for the resource analysis (design doc §6.2.1).
//!
//! The lattice mirrors the design doc's size/aggregate domain:
//! [`ScalarRange`] for integer ranges, [`SExpr`] for symbolic sizes,
//! [`AllocInfo`] for tracked allocations (the `Vec`-like containers this
//! increment models), and [`AbsValue`] as the per-`ValueId`/per-place
//! abstract value.
//!
//! # Tracking discipline (soundness contract)
//!
//! - Every tracked allocation records `len` as a [`ScalarRange`] **and**
//!   `len_expr` as an [`SExpr`]; the expr is the precise symbolic value
//!   when known, the range is always a sound over-approximation. Expr
//!   and range may disagree in precision — never in coverage.
//! - Mutation ops apply §6.2.1's delta rules: `push`/`insert` = +1,
//!   successful `pop`/`swap_remove`/`remove` = −1, failed `pop` = 0,
//!   `clear` = reset, `retain` = unknown decrease. Operations whose
//!   success is uncertain widen the range and drop the expr.
//! - Escape: an allocation whose value flows into an unrecognized call,
//!   return, or unresolvable store is marked `escaped`; its length upper
//!   bound and symbolic expr are then invalidated because external code
//!   may mutate it arbitrarily. This is the §6.2.1 "escape" propagation —
//!   coarse but sound.
//! - Elements of a container-of-containers are tracked as *families*:
//!   `g[u]` yields [`AbsValue::Member`]; pushes to any member accumulate
//!   into `member_delta`, giving `sum(len(g[i])) = base + delta` under
//!   the recorded assumptions (valid indices, normal completion, no
//!   other mutation — see `report.rs`).

use std::collections::BTreeSet;

use ac_frontend::{Projection, Type, ValueId};

use crate::range::ScalarRange;
use crate::sexpr::SExpr;

/// Identity of a tracked allocation within one function analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AllocId(pub u32);

/// What kind of container an [`AllocInfo`] describes.
#[derive(Debug, Clone, PartialEq)]
pub enum AllocKind {
    /// Vec-like resizable sequence (`Vec`, `VecDeque`-ish). `elem` is the
    /// element type when known.
    VecLike {
        /// Element type, when the producer preserved it.
        elem: Option<Type>,
    },
    /// Fixed-size array/tuple storage; length is exact.
    ArrayLike {
        /// Element type when uniform.
        elem: Option<Type>,
        /// Exact element count.
        len: u64,
    },
    /// Container-of-containers whose *elements* are themselves tracked
    /// allocations accessed via [`AbsValue::Member`]. `elem` describes
    /// the member element type.
    Nested {
        /// Member element type when known.
        elem: Option<Type>,
    },
}

/// Per-allocation abstract state.
#[derive(Debug, Clone)]
pub struct AllocInfo {
    /// Container kind.
    pub kind: AllocKind,
    /// Current length range (sound over-approximation).
    pub len: ScalarRange,
    /// Current length as a symbolic expression (`Unknown` when not
    /// precisely tracked).
    pub len_expr: SExpr,
    /// Symbolic *upper* bound on the current length (#352). Tracks the
    /// same quantity as `len_expr` but under may-semantics: conditional
    /// inserts, `if`/`match` arm joins, and unknown-sign deltas
    /// contribute their non-negative part, so the result always
    /// over-approximates the true length even where `len_expr` would
    /// under-approximate. `Unknown` once tracking is lost.
    pub len_ub_expr: SExpr,
    /// Capacity lower bound: `capacity >= len` always holds for Vec-like
    /// containers; the upper bound is unknown without a pinned library
    /// contract (design doc §7.5 — growth policy is not a guarantee).
    pub cap_lo: ScalarRange,
    /// Whether the allocation escaped to code the analyzer cannot see
    /// (opaque call, return, dynamic call). Escaped allocations lose
    /// their upper bounds and symbolic exprs.
    pub escaped: bool,
    /// Total signed delta applied to *member* elements of a
    /// [`AllocKind::Nested`] container (`g[u].push(..)` etc.). This is
    /// the `sum(len(g[i])) - base` quantity of §6.2.1.
    pub member_delta: ScalarRange,
    /// Symbolic member delta when precisely tracked.
    pub member_delta_expr: SExpr,
    /// Sum of member lengths before tracked mutations began (0 for
    /// freshly created empty-member containers).
    pub member_base: SExpr,
    /// Interval counterpart of [`AllocInfo::member_base`], used to bound
    /// `sum(len(g[i])) = member_base + member_delta` from below/above.
    pub member_base_range: ScalarRange,
    /// Element size in bytes when derivable from the type; `None` makes
    /// byte-level claims impossible (recorded as unresolved).
    pub elem_size: Option<u64>,
    /// Whether a `Drop` of a place holding this allocation was observed.
    /// Once set, the allocation no longer contributes to the certain-live
    /// byte floor (it *may* still be live through other references, so it
    /// is excluded rather than subtracted — sound for a lower bound).
    pub drop_seen: bool,
    /// Historical maximum of this allocation's certain-live payload
    /// bytes (`multiplicity * len.lo * elem_size`), tracked for the
    /// [`crate::state::AbsState::peak_bytes_lower`] lower bound.
    pub peak_bytes: i128,
    /// Parameter indices the allocation's tracked content may derive
    /// from (#390): the union of every mutating call's argument
    /// dependencies, retained even after the precise length/member
    /// exprs are poisoned — an over-approximation that keeps input
    /// provenance honest where expr-level deps were lost.
    pub arg_deps: BTreeSet<usize>,
}

impl AllocInfo {
    /// A fresh Vec-like allocation of length `len`.
    #[must_use]
    pub fn vec_like(elem: Option<Type>, len: ScalarRange, len_expr: SExpr) -> Self {
        let elem_size = elem.as_ref().and_then(type_size_bytes);
        Self {
            kind: AllocKind::VecLike { elem },
            cap_lo: len.clone(),
            len,
            len_expr: len_expr.clone(),
            len_ub_expr: len_expr,
            escaped: false,
            member_delta: ScalarRange::point(0),
            member_delta_expr: SExpr::Const(0),
            member_base: SExpr::Const(0),
            member_base_range: ScalarRange::point(0),
            elem_size,
            drop_seen: false,
            peak_bytes: 0,
            arg_deps: BTreeSet::new(),
        }
    }

    /// A fresh array-like allocation.
    #[must_use]
    pub fn array_like(elem: Option<Type>, len: u64) -> Self {
        let n = i128::from(len);
        let elem_size = elem.as_ref().and_then(type_size_bytes);
        Self {
            kind: AllocKind::ArrayLike { elem, len },
            cap_lo: ScalarRange::point(n),
            len: ScalarRange::point(n),
            len_expr: SExpr::Const(n),
            len_ub_expr: SExpr::Const(n),
            escaped: false,
            member_delta: ScalarRange::point(0),
            member_delta_expr: SExpr::Const(0),
            member_base: SExpr::Const(0),
            member_base_range: ScalarRange::point(0),
            elem_size,
            drop_seen: false,
            peak_bytes: 0,
            arg_deps: BTreeSet::new(),
        }
    }

    /// A fresh nested container whose members start empty.
    #[must_use]
    pub fn nested(elem: Option<Type>, len: ScalarRange, len_expr: SExpr) -> Self {
        let mut info = Self::vec_like(elem.clone(), len, len_expr);
        info.kind = AllocKind::Nested { elem };
        info
    }

    /// Invalidates upper bounds and exprs after escape/unknown mutation.
    pub fn invalidate_upper(&mut self) {
        self.len.hi = None;
        self.len_expr = SExpr::unknown();
        self.len_ub_expr = SExpr::unknown();
        self.member_delta_expr = SExpr::unknown();
        self.member_delta.hi = None;
    }
}

/// Best-effort byte size of a type's payload. `None` = unknown
/// (aggregates with opaque layout, unsized types).
#[must_use]
pub fn type_size_bytes(ty: &Type) -> Option<u64> {
    match ty {
        Type::Unit => Some(0),
        Type::Bool => Some(1),
        Type::Char => Some(4),
        Type::Int(int) => Some(u64::from(int.bits() / 8)),
        Type::Float(float) => Some(u64::from(float.bits() / 8)),
        Type::Str | Type::Slice { .. } => Some(16), // fat pointer
        Type::Ref { .. } | Type::Function { .. } => Some(8), // pointer width
        // Target pointer width is an environment assumption; recorded by
        // the caller where it matters. 8 is the common case and only
        // feeds *lower-bound* byte estimates.
        Type::Array { element, len } => {
            let n = (*len)?;
            type_size_bytes(element)?.checked_mul(n)
        }
        Type::Tuple(items) => items
            .iter()
            .try_fold(0u64, |acc, t| acc.checked_add(type_size_bytes(t)?)),
        _ => None,
    }
}

/// A normalized memory place: root value plus projection path.
///
/// `Index` projections record either a constant index or the producing
/// [`ValueId`]; stores through dynamic indices conservatively kill all
/// matching-prefix cells (may-analysis).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlaceKey {
    /// Root SSA value (frame aggregate, reference, ...).
    pub root: ValueId,
    /// Projection path, outermost first.
    pub path: Vec<PlaceProj>,
}

/// A projection step in a [`PlaceKey`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PlaceProj {
    /// Struct/tuple field index.
    Field(u32),
    /// Constant index (resolved from a constant `ValueId`).
    Index(i128),
    /// Dynamic index; identified by the index `ValueId` for prefix
    /// matching during invalidation.
    IndexValue(ValueId),
    /// Reference dereference.
    Deref,
}

impl PlaceKey {
    /// Builds a key from an IR [`ac_frontend::Place`], resolving constant
    /// index projections when `index_const` supplies the value.
    #[must_use]
    pub fn of(place: &ac_frontend::Place, index_const: &dyn Fn(ValueId) -> Option<i128>) -> Self {
        Self {
            root: place.root,
            path: place
                .projections
                .iter()
                .map(|p| match p {
                    Projection::Field(i) => PlaceProj::Field(*i),
                    Projection::Index(v) => {
                        index_const(*v).map_or(PlaceProj::IndexValue(*v), PlaceProj::Index)
                    }
                    Projection::Deref => PlaceProj::Deref,
                })
                .collect(),
        }
    }

    /// The *skeleton* of this key: dynamic index projections are replaced
    /// by a sentinel and everything past the first dynamic step is
    /// dropped (stores through dynamic indices already kill the whole
    /// suffix). Two places share a skeleton iff writes to one may affect
    /// reads of the other — used by loop write-set/dirty tracking.
    #[must_use]
    pub fn skeleton(&self) -> Self {
        const DYNAMIC: ValueId = ValueId(u32::MAX);
        let mut path = Vec::with_capacity(self.path.len());
        for p in &self.path {
            match p {
                PlaceProj::IndexValue(_) => {
                    path.push(PlaceProj::IndexValue(DYNAMIC));
                    break;
                }
                other => path.push(other.clone()),
            }
        }
        Self {
            root: self.root,
            path,
        }
    }
}

/// The abstract value of an SSA value or memory cell.
#[derive(Debug, Clone, PartialEq)]
pub enum AbsValue {
    /// Integer/bool/char scalar with interval range and (when known) an
    /// exact symbolic expression.
    Scalar {
        /// Sound interval over-approximation.
        range: ScalarRange,
        /// Exact symbolic value, or `SExpr::Unknown`.
        expr: SExpr,
    },
    /// A tracked allocation (Vec-like container value).
    Aggregate(AllocId),
    /// An element of a [`AllocKind::Nested`] container reached through
    /// indexing, e.g. `g[u]`. Mutations apply to the parent's
    /// `member_delta`.
    Member {
        /// Parent allocation.
        alloc: AllocId,
        /// Index expression (for evidence; identity is not tracked).
        index: SExpr,
    },
    /// A reference value produced by [`ac_frontend::InstrKind::Ref`]:
    /// the address of a normalized [`PlaceKey`]. Reads/stores/calls
    /// reaching the reference resolve the target place through
    /// [`crate::state::AbsState::resolve_place`].
    Ref(PlaceKey),
    /// A fixed-arity product value whose elements are tracked
    /// individually — produced today by `core::intrinsics::*_with_overflow`
    /// (`(wrapped_value, overflowed)`) and by `Option` payloads of
    /// iterator `next` calls. Field reads through a memory cell
    /// (`mem[{f, Field(i)}]`) project the element via
    /// [`crate::state::AbsState::cell`].
    Tuple(Vec<AbsValue>),
    /// A `core::ops::range::Range` iterator (`for i in a..b` /
    /// `iter.next()`): yields `current`, `current+1`, … while
    /// `current < end`. `current` advances by one per `next` call;
    /// `end - current` at loop entry is the trip count. Payload values
    /// are not tracked symbolically (they vary per iteration).
    IterRange {
        /// Next value `next()` will yield (symbolic).
        current: SExpr,
        /// Exclusive upper bound (symbolic).
        end: SExpr,
    },
    /// A value with no precise abstract meaning (floats, units, opaque
    /// results, unresolved references, ...). Contributes nothing to
    /// size domains but still flows through joins.
    Unknown,
}

impl AbsValue {
    /// Scalar constructor.
    #[must_use]
    pub fn scalar(range: ScalarRange, expr: SExpr) -> Self {
        Self::Scalar { range, expr }
    }

    /// Unknown constructor.
    #[must_use]
    pub fn unknown() -> Self {
        Self::Unknown
    }

    /// May-analysis join of two values. Exprs are kept only when
    /// identical; ranges always hull.
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        match (self, other) {
            (
                Self::Scalar {
                    range: r1,
                    expr: e1,
                },
                Self::Scalar {
                    range: r2,
                    expr: e2,
                },
            ) => Self::Scalar {
                range: r1.join(r2),
                expr: if e1 == e2 {
                    e1.clone()
                } else {
                    SExpr::unknown()
                },
            },
            (Self::Aggregate(a), Self::Aggregate(b)) if a == b => self.clone(),
            (Self::Member { alloc: a1, .. }, Self::Member { alloc: a2, .. }) if a1 == a2 => {
                // Same parent, possibly different index: keep parent,
                // forget the index.
                Self::Member {
                    alloc: *a1,
                    index: SExpr::unknown(),
                }
            }
            (Self::Ref(a), Self::Ref(b)) if a == b => self.clone(),
            (Self::Tuple(a), Self::Tuple(b)) if a.len() == b.len() => {
                Self::Tuple(a.iter().zip(b.iter()).map(|(x, y)| x.join(y)).collect())
            }
            (
                Self::IterRange {
                    current: c1,
                    end: e1,
                },
                Self::IterRange {
                    current: c2,
                    end: e2,
                },
            ) if c1 == c2 && e1 == e2 => self.clone(),
            // Different aggregates may alias the same storage only if they
            // are the same id; distinct ids → unknown which one flows.
            _ => Self::Unknown,
        }
    }
}

/// Which allocation a container-mutating call targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocRef {
    /// The allocation value itself (`v.push(..)` on `v: Vec<T>`).
    Direct(AllocId),
    /// A member of a nested container (`g[u].push(..)`).
    Member(AllocId),
}
