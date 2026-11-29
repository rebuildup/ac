//! Library cost/effect models for the small set of std container
//! operations this increment recognizes (design doc §7.4, issue #200:
//! "Vec 基本操作まで;それ以外は仮定/opaque として記録").
//!
//! # Recognition
//!
//! Recognized operations are identified by the *resolved callee path* on
//! [`ac_frontend::CallTarget::External`] (or the equivalent
//! [`ac_frontend::OpaqueCall`] inside [`InstrKind::Opaque`]) — never by
//! source-level names. The match is deliberately narrow: only
//! `alloc::vec::Vec` (and `alloc::collections::vec_deque::VecDeque`)
//! methods named `new`, `with_capacity`, `push`/`push_back`/`push_front`,
//! `pop`/`pop_front`/`pop_back`, `clear`, `swap_remove`, `remove`,
//! `insert`, `retain`, `len`, `index`/`index_mut`, `from_elem`/
//! `from_elem_global`. Non-container std calls are handled separately by
//! [`classify`] (panic/abort family and `unwrap`/`expect`).
//!
//! # Contract status
//!
//! Every applied model emits a [`LibraryModelRef`] + [`Evidence`] and an
//! open [`Assumption`] (`library_contract:<api>`), because the IR's
//! [`ac_frontend::OpaqueCost`] deliberately carries no unconditional
//! finite claim: the modeled cost is *conditional* on the pinned
//! contract, exactly as §7.4 requires ("モデルは解決済み API ID・型・
//! ライブラリ版・実行設定に結び付ける"). Results stay conditional
//! until the assumption is discharged.
//!
//! # Delta rules (§6.2.1)
//!
//! `push`/`insert` = +1 element; `pop`/`swap_remove`/`remove` = −1 on
//! success; failed `pop` = 0; `clear` = reset to empty; `retain` =
//! unknown decrease in `[0, len]`; `swap_remove`/`remove`/`insert` can
//! panic on out-of-range index → `may_abort` is set (index validity is
//! not proven here).

use ac_analysis::{
    Assumption, AssumptionPredicate, AssumptionState, AssumptionTier, Evidence, EvidenceKind,
};
use ac_frontend::{CallTarget, Type};

use crate::domain::{AbsValue, AllocId, AllocInfo, AllocKind, AllocRef};
use crate::range::ScalarRange;
use crate::sexpr::SExpr;
use crate::state::AbsState;

/// Which container operation a recognized call performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerOp {
    /// `Vec::new` / `Vec::with_capacity` / `VecDeque` equivalents —
    /// produces a fresh empty container.
    New,
    /// `push` — append one element (+1).
    Push,
    /// `pop` — remove last (−1 on success, 0 on empty).
    Pop,
    /// `clear` — remove all elements.
    Clear,
    /// `swap_remove` — remove element at index (−1; panics on OOB).
    SwapRemove,
    /// `remove` — remove element at index shifting (−1; panics on OOB).
    Remove,
    /// `insert` — insert at index (+1; panics on OOB).
    Insert,
    /// `retain` — keep subset (−k, k unknown in `[0, len]`).
    Retain,
    /// `len` — read the container length (non-mutating).
    Len,
    /// `index`/`index_mut` — element access (panics on OOB; produces a
    /// member reference for nested containers).
    Index,
    /// `from_elem`/`from_elem_global` — `vec![elem; n]` construction.
    FromElem,
}

/// A recognized container call.
#[derive(Debug, Clone)]
pub struct ContainerCall {
    /// The operation.
    pub op: ContainerOp,
    /// Resolved callee path (for evidence/assumption ids).
    pub path: String,
    /// Element type argument when recoverable from the path/type.
    pub elem: Option<Type>,
    /// Whether the callee is `VecDeque` (same delta rules, different
    /// capacity contract — noted in evidence).
    pub deque: bool,
}

/// Recognizes `path` as a modeled container operation. Returns `None`
/// for anything outside the narrow whitelist.
#[must_use]
pub fn recognize(path: &str) -> Option<ContainerCall> {
    let (container, method) = path.rsplit_once("::")?;
    // Both path shapes occur in the wild: `alloc::vec::Vec<T>::push`
    // (type-qualified) and `alloc::vec::push` (module-qualified, as
    // emitted for `OpaqueCall` targets by the llbc lowering).
    let is_vec = container.contains("vec::Vec")
        || container.ends_with("::vec")
        || container == "vec"
        || container.ends_with("::Vec")
        || container == "Vec"
        || container.contains("vec_deque");
    if !is_vec {
        return None;
    }
    let deque = container.contains("vec_deque") || container.contains("VecDeque");
    let op = match method {
        "new" | "with_capacity" => ContainerOp::New,
        "push" | "push_back" | "push_front" => ContainerOp::Push,
        "pop" | "pop_front" | "pop_back" => ContainerOp::Pop,
        "clear" => ContainerOp::Clear,
        "swap_remove" => ContainerOp::SwapRemove,
        "remove" => ContainerOp::Remove,
        "insert" => ContainerOp::Insert,
        "retain" => ContainerOp::Retain,
        "len" => ContainerOp::Len,
        "index" | "index_mut" => ContainerOp::Index,
        "from_elem" | "from_elem_global" => ContainerOp::FromElem,
        _ => return None,
    };
    Some(ContainerCall {
        op,
        path: path.to_owned(),
        elem: None,
        deque,
    })
}

/// How a non-container external call behaves with respect to
/// termination and abnormal exit, per the pinned std contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpleCall {
    /// Never returns: the panic/abort family (`core::panicking::*`,
    /// `unwrap_failed`, `expect_failed`, alloc-error handling,
    /// `std::process::abort`).
    Diverging,
    /// Returns normally or panics (`unwrap`/`expect`): O(1) library
    /// work, `may_abort` set, cost/termination otherwise clean.
    MayAbort,
    /// Pure O(1) intrinsic that never panics and never diverges
    /// (`core::intrinsics::*_with_overflow`): produces an unknown
    /// value, poisons nothing.
    Pure,
}

/// Classifies well-known non-container std calls whose divergence
/// behavior is pinned by the std contract. Returns `None` for anything
/// unrecognized — the caller falls back to opaque handling.
///
/// Only `core::`/`std::`/`alloc::` paths qualify so user symbols with
/// colliding suffixes are never misclassified.
#[must_use]
pub fn classify(path: &str) -> Option<SimpleCall> {
    let std_path =
        path.starts_with("core::") || path.starts_with("std::") || path.starts_with("alloc::");
    if !std_path {
        return None;
    }
    if path.starts_with("core::panicking::")
        || path.ends_with("::unwrap_failed")
        || path.ends_with("::expect_failed")
        || path.ends_with("::handle_alloc_error")
        || path == "std::process::abort"
    {
        return Some(SimpleCall::Diverging);
    }
    if path.ends_with("::unwrap") || path.ends_with("::expect") {
        return Some(SimpleCall::MayAbort);
    }
    // `*_with_overflow` intrinsics return `(value, overflowed)` and
    // never trap — the non-panicking counterpart of checked arithmetic.
    if path.starts_with("core::intrinsics::") && path.ends_with("_with_overflow") {
        return Some(SimpleCall::Pure);
    }
    None
}

/// Records the pinned-contract assumption + evidence for a
/// [`SimpleCall`]-classified external call (same `library_contract:*`
/// discipline as container ops).
pub fn record_simple_contract(
    state: &mut AbsState,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
) {
    let mut params = std::collections::BTreeMap::new();
    params.insert("api".to_owned(), path.to_owned());
    if let Some(lib) = library {
        params.insert(
            "library".to_owned(),
            format!("{}:{}", lib.name, lib.version),
        );
    }
    state.assume(Assumption {
        id: format!("library_contract:{path}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: params,
        },
        state: AssumptionState::Unverified,
        depends_on: Vec::new(),
        residuals: vec!["call is O(1) and may panic per the pinned std contract".to_owned()],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: format!("std call {path} classified as simple (O(1), may panic)"),
        span: None,
    });
}

/// Iterator operations modeled beyond the container whitelist:
/// `into_iter` on `core::ops::range::Range` produces
/// [`AbsValue::IterRange`] (O(1)); `core::iter::range::next` advances
/// the iterator in place and yields an `Option` payload modeled as a
/// one-element [`AbsValue::Tuple`] (O(1), may yield `None` — the
/// `Option` discriminant is not tracked, matching the may-analysis
/// discipline).
///
/// Returns `Some(AbsValue)` for recognized iterator paths, `None`
/// otherwise (caller falls back to opaque handling).
#[must_use]
pub fn iter_apply(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    path: &str,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> Option<AbsValue> {
    match path {
        // `IntoIterator::into_iter` shims: the `Range` specialization
        // plus the Vec/slice container iterators — all produce
        // [`AbsValue::IterRange`] when the source length is known.
        "core::iter::traits::collect::into_iter"
        | "alloc::vec::into_iter"
        | "core::slice::iter::into_iter" => Some(into_iter_value(state, function, args)),
        // `<Range as Iterator>::next` and slice/vec iterator `next`
        // (`core::slice::iter::next`, `…::into_iter::next`): all
        // advance an [`AbsValue::IterRange`] cell by one.
        "core::iter::range::next" => Some(range_next_value(state, function, args, instr)),
        p if is_slice_iter_next_path(p) => Some(range_next_value(state, function, args, instr)),
        // `<[T]>::len` — a pure O(1) read of the slice fat pointer's
        // length. Modeled as a fresh symbolic variable `slen_{id}`
        // (registered in `var_ranges`) so loop-bound recovery can
        // express `while i < xs.len()` trips parametrically. The same
        // name is reconstructed by `loopbound` from the produced
        // `ValueId`, keeping analysis and execution consistent.
        p if is_slice_len_path(p) => Some(slice_len_value(state, function, instr)),
        _ => None,
    }
}

/// Whether `path` is a slice/vec iterator `next` other than the
/// `Range` specialization (`core::slice::iter::next`,
/// `alloc::vec::into_iter::next`, …).
pub(crate) fn is_slice_iter_next_path(path: &str) -> bool {
    path == "core::slice::iter::next" || (path.ends_with("::next") && path.contains("into_iter"))
}

/// Whether `path` is a slice-length query (`core::slice::len`,
/// `<[T]>::len`, …). Only the length read is modeled — `is_empty`
/// stays opaque.
pub(crate) fn is_slice_len_path(path: &str) -> bool {
    path.ends_with("::len") && path.contains("slice")
}

/// `xs.len()` → symbolic usize `slen_{produced_id}` (O(1), pure).
fn slice_len_value(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    instr: &ac_frontend::Instr,
) -> AbsValue {
    let range = instr
        .produces
        .and_then(|id| function.values.get(id.0 as usize))
        .map_or_else(
            || ScalarRange::of_type(ac_frontend::IntTy::Usize),
            |v| crate::state::scalar_range_of(&v.ty),
        );
    let name = instr.produces.map_or_else(
        || state.fresh_sym_var(range.clone()),
        |id| format!("slen_{}", id.0),
    );
    state.var_ranges.insert(name.clone(), range.clone());
    AbsValue::scalar(range, SExpr::var(name))
}

/// `into_iter(range)` → [`AbsValue::IterRange`]; O(1) for any input,
/// so non-`Range` arguments still produce a (unknown) value without
/// poisoning cost.
fn into_iter_value(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    args: &[ac_frontend::ValueId],
) -> AbsValue {
    let Some(&arg) = args.first() else {
        return AbsValue::unknown();
    };
    // Only a `Range` aggregate becomes a tracked iterator — the
    // generic shim serves every `IntoIterator`, so the argument's
    // declared type is the discriminator.
    let is_range = function
        .values
        .get(arg.0 as usize)
        .is_some_and(|v| match &v.ty {
            Type::Adt { path, .. } => {
                path == "core::ops::range::Range"
                    || (path.ends_with("::Range") && path.contains("range"))
            }
            _ => false,
        });
    if is_range {
        if let Some(AbsValue::Tuple(elems)) = state.values.get(&arg) {
            if elems.len() >= 2 {
                let (current, end) = match (&elems[0], &elems[1]) {
                    (AbsValue::Scalar { expr: c, .. }, AbsValue::Scalar { expr: e, .. }) => {
                        (c.clone(), e.clone())
                    }
                    _ => (SExpr::unknown(), SExpr::unknown()),
                };
                return AbsValue::IterRange { current, end };
            }
        }
        return AbsValue::unknown();
    }
    // Vec/slice `into_iter`: the iterator covers the container's
    // tracked length. The argument may be the aggregate itself or a
    // reference to the cell holding it (`&vec`, `&slice`).
    match container_len_expr(state, arg) {
        Some(end) => AbsValue::IterRange {
            current: SExpr::Const(0),
            end,
        },
        None => AbsValue::unknown(),
    }
}

/// The tracked length expression of the container `arg` refers to:
/// `Aggregate(id)` directly, or `Ref(place)` → cell → `Aggregate`.
/// `Member` elements and unresolved receivers yield `None`. When the
/// precise `len_expr` was lost to a join but the length interval is
/// still bounded, a fresh symbolic variable over that interval keeps
/// the trip count expressible (sound: the true length lies inside).
fn container_len_expr(state: &mut AbsState, arg: ac_frontend::ValueId) -> Option<SExpr> {
    let abs = state.values.get(&arg)?;
    let alloc = match abs {
        AbsValue::Aggregate(id) => *id,
        AbsValue::Ref(place) => match state.resolve_place(place) {
            crate::state::PlaceTarget::Cell(key) => match state.cell(&key) {
                Some(AbsValue::Aggregate(id)) => id,
                _ => return None,
            },
            _ => return None,
        },
        _ => return None,
    };
    let info = state.allocs.get(&alloc)?;
    if !info.len_expr.is_unknown() {
        return Some(info.len_expr.clone());
    }
    info.len.hi?;
    let len = info.len.clone();
    let name = state.fresh_sym_var(len);
    Some(SExpr::var(name))
}

/// `range::next(&mut iter)` → `Option<payload>`; advances the tracked
/// iterator's `current` by one when the receiver resolves to a cell.
fn range_next_value(
    state: &mut AbsState,
    function: &ac_frontend::Function,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
) -> AbsValue {
    // Advance the iterator cell when the `&mut self` receiver resolves.
    if let Some(&recv) = args.first() {
        let target = state
            .values
            .get(&recv)
            .and_then(|abs| match abs {
                AbsValue::Ref(key) => Some(key.clone()),
                _ => None,
            })
            .and_then(|key| match state.resolve_place(&key) {
                crate::state::PlaceTarget::Cell(k) => Some(k),
                _ => None,
            });
        if let Some(cell) = target {
            if let Some(AbsValue::IterRange { current, end }) = state.cell(&cell) {
                let next_current = SExpr::Add(Box::new(current), Box::new(SExpr::Const(1)));
                state.mem.insert(
                    cell.clone(),
                    AbsValue::IterRange {
                        current: next_current,
                        end,
                    },
                );
                state.written_places.insert(cell.skeleton());
            }
        }
    }
    // `Option<T>` payload: element type from the produced value's
    // `Option<T>` argument; range is the element type's, expr unknown
    // (the payload varies per iteration — a per-`it` value is not
    // expressible here).
    let payload = instr
        .produces
        .and_then(|id| function.values.get(id.0 as usize))
        .and_then(|v| match &v.ty {
            Type::Adt { args, .. } if args.len() == 1 => Some(args[0].clone()),
            _ => None,
        })
        .and_then(|ty| match &ty {
            Type::Int(t) => Some(ScalarRange::of_type(*t)),
            Type::Bool => Some(ScalarRange::between(Some(0), Some(1))),
            Type::Char => Some(ScalarRange::between(Some(0), Some(0x10_FFFF))),
            _ => None,
        })
        .unwrap_or_else(ScalarRange::full);
    AbsValue::Tuple(vec![AbsValue::scalar(payload, SExpr::unknown())])
}

/// Extracts the callee path from a [`CallTarget`] when it is a resolved
/// external path.
#[must_use]
pub fn external_path(target: &CallTarget) -> Option<&str> {
    match target {
        CallTarget::External { path, .. } => Some(path.as_str()),
        _ => None,
    }
}

/// Resolves a call argument value to the allocation it denotes, if the
/// abstract state tracks it. [`AbsValue::Ref`] arguments (e.g. the
/// `&mut self` receiver produced by `InstrKind::Ref`) are chased
/// through [`AbsState::resolve_place`].
#[must_use]
pub fn resolve_alloc(state: &AbsState, arg: ac_frontend::ValueId) -> Option<AllocRef> {
    let abs = state.values.get(&arg)?;
    alloc_ref_of(state, abs, 0)
}

/// [`resolve_alloc`] on an already-fetched [`AbsValue`], chasing
/// reference targets with a depth cap.
fn alloc_ref_of(state: &AbsState, abs: &AbsValue, depth: u32) -> Option<AllocRef> {
    const MAX_REF_CHASE: u32 = 8;
    if depth >= MAX_REF_CHASE {
        return None;
    }
    match abs {
        AbsValue::Aggregate(id) => Some(AllocRef::Direct(*id)),
        AbsValue::Member { alloc, .. } => Some(AllocRef::Member(*alloc)),
        AbsValue::Ref(key) => match state.resolve_place(key) {
            crate::state::PlaceTarget::Cell(k) => state
                .cell(&k)
                .and_then(|inner| alloc_ref_of(state, &inner, depth + 1)),
            crate::state::PlaceTarget::Member { alloc, .. } => Some(AllocRef::Member(alloc)),
            crate::state::PlaceTarget::Unknown => None,
        },
        _ => None,
    }
}

/// Element type carried by an allocation, when known.
#[must_use]
pub fn alloc_elem(info: &AllocInfo) -> Option<&Type> {
    match &info.kind {
        AllocKind::VecLike { elem }
        | AllocKind::Nested { elem }
        | AllocKind::ArrayLike { elem, .. } => elem.as_ref(),
    }
}

/// Applies a recognized container operation to the abstract state.
///
/// `args[0]` is the receiver for method calls; for [`ContainerOp::New`]
/// the result is a fresh allocation returned via the out-param.
///
/// Returns `Some(AbsValue)` when the op produces a value to bind
/// (only [`ContainerOp::New`] and `pop`'s `Option` — the `Option` is
/// modeled as `Unknown` since its payload type is opaque here).
#[allow(clippy::too_many_lines)] // op dispatch is clearest as one match
pub fn apply(
    state: &mut AbsState,
    call: &ContainerCall,
    args: &[ac_frontend::ValueId],
    library: Option<&ac_frontend::LibraryRef>,
) -> Option<AbsValue> {
    record_contract(state, call, library);
    match call.op {
        ContainerOp::New => {
            let elem = call.elem.clone();
            let id = state.fresh_alloc();
            let mut info = if is_nested_elem(elem.as_ref()) {
                AllocInfo::nested(elem, ScalarRange::point(0), SExpr::Const(0))
            } else {
                AllocInfo::vec_like(elem, ScalarRange::point(0), SExpr::Const(0))
            };
            // `with_capacity(n)`: capacity ≥ n is a *lower* bound only;
            // length stays 0. `Vec::new` has no args.
            if let Some(AbsValue::Scalar { range, .. }) =
                args.first().and_then(|v| state.values.get(v))
            {
                info.cap_lo = info.cap_lo.join(range);
                info.cap_lo.hi = None;
            }
            state.allocs.insert(id, info);
            state.alloc_multiplicity.insert(id, SExpr::Const(1));
            if !state.delta_stack.is_empty() {
                state.loop_created_allocs.insert(id);
            }
            Some(AbsValue::Aggregate(id))
        }
        ContainerOp::Push | ContainerOp::Insert => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            match target {
                // `g[u].push(x)` / `g[u].insert(.., x)`: one element appended
                // to one member → family sum +1 (§6.2.1).
                AllocRef::Member(id) => {
                    bump_member(state, id, &ScalarRange::point(1), &SExpr::Const(1));
                }
                AllocRef::Direct(id) => {
                    // Outer container length +1.
                    bump_len(state, id, &ScalarRange::point(1), &SExpr::Const(1));
                    // For a container-of-containers the pushed *element*
                    // is itself a container: `sum(len(g[i]))` grows by the
                    // pushed value's own length (§6.2.1 adjacency lists).
                    if is_nested(state, id) {
                        let value_arg = if call.op == ContainerOp::Push {
                            args.get(1)
                        } else {
                            args.get(2)
                        };
                        let (expr, range) = value_arg.map_or_else(
                            || (SExpr::unknown(), ScalarRange::between(Some(0), None)),
                            |v| pushed_len(state, *v),
                        );
                        bump_member(state, id, &range, &expr);
                    }
                }
            }
            if call.op == ContainerOp::Insert {
                state.may_abort = true; // index validity unproven
            }
            None
        }
        ContainerOp::Pop => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            match target {
                // Member emptiness is untracked → delta ∈ {-1, 0}.
                AllocRef::Member(id) => {
                    bump_member(
                        state,
                        id,
                        &ScalarRange::between(Some(-1), Some(0)),
                        &SExpr::unknown(),
                    );
                }
                AllocRef::Direct(id) => {
                    // new len ∈ [max(0, lo-1), hi]: upper bound preserved
                    // (§6.2.1: 削除のみなら旧上界は維持できる), lower may
                    // drop by at most 1. Exact −1 only when provably
                    // non-empty.
                    let provable = state
                        .allocs
                        .get(&id)
                        .is_some_and(|i| i.len.lo.is_some_and(|lo| lo >= 1));
                    if let Some(info) = state.allocs.get_mut(&id) {
                        let new_lo = info.len.lo.map(|lo| lo.saturating_sub(1).max(0));
                        info.len = ScalarRange::between(new_lo, info.len.hi);
                        info.len_expr = if provable {
                            SExpr::Sub(Box::new(info.len_expr.clone()), Box::new(SExpr::Const(1)))
                        } else {
                            SExpr::unknown()
                        };
                    }
                    state.record_len_delta(
                        id,
                        if provable {
                            SExpr::Const(-1)
                        } else {
                            SExpr::unknown()
                        },
                    );
                    if is_nested(state, id) {
                        // The removed member's length leaves the family sum.
                        shrink_member_unknown(state, id);
                    }
                    state.refresh_peak_bytes();
                }
            }
            // `Option<T>` result: payload type unknown here.
            Some(AbsValue::unknown())
        }
        ContainerOp::Clear => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            match target {
                AllocRef::Member(id) => {
                    // Clearing one member subtracts its (untracked) length.
                    shrink_member_unknown(state, id);
                }
                AllocRef::Direct(id) => {
                    let old_len_expr = state
                        .allocs
                        .get(&id)
                        .map_or_else(SExpr::unknown, |i| i.len_expr.clone());
                    if let Some(info) = state.allocs.get_mut(&id) {
                        info.len = ScalarRange::point(0);
                        info.len_expr = SExpr::Const(0);
                        // Capacity is retained by `clear`; keep cap_lo.
                        if matches!(info.kind, AllocKind::Nested { .. }) {
                            // All members dropped: family sum → 0, i.e.
                            // delta becomes `-member_base`.
                            let base = info.member_base.clone();
                            info.member_delta_expr =
                                SExpr::Sub(Box::new(SExpr::Const(0)), Box::new(base));
                            let br = info.member_base_range.clone();
                            info.member_delta =
                                ScalarRange::between(br.hi.map(|h| -h), br.lo.map(|l| -l));
                        }
                    }
                    state.record_len_delta(
                        id,
                        SExpr::Sub(Box::new(SExpr::Const(0)), Box::new(old_len_expr)),
                    );
                    state.refresh_peak_bytes();
                }
            }
            None
        }
        ContainerOp::SwapRemove | ContainerOp::Remove => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            state.may_abort = true; // panics on out-of-range index
            match target {
                AllocRef::Member(id) => {
                    bump_member(state, id, &ScalarRange::point(-1), &SExpr::Const(-1));
                }
                AllocRef::Direct(id) => {
                    // Definitely removes one element on non-panicking
                    // paths: len' = len - 1.
                    if let Some(info) = state.allocs.get_mut(&id) {
                        info.len = ScalarRange::between(
                            info.len.lo.map(|lo| lo.saturating_sub(1).max(0)),
                            info.len.hi.map(|hi| hi.saturating_sub(1)),
                        );
                        info.len_expr =
                            SExpr::Sub(Box::new(info.len_expr.clone()), Box::new(SExpr::Const(1)));
                    }
                    state.record_len_delta(id, SExpr::Const(-1));
                    if is_nested(state, id) {
                        shrink_member_unknown(state, id);
                    }
                    state.refresh_peak_bytes();
                }
            }
            // remove/swap_remove return the element — type unknown here.
            Some(AbsValue::unknown())
        }
        ContainerOp::Retain => {
            let Some(target) = args.first().and_then(|a| resolve_alloc(state, *a)) else {
                invalidate_all_relations(state);
                return None;
            };
            match target {
                AllocRef::Member(id) => shrink_member_unknown(state, id),
                AllocRef::Direct(id) => {
                    if let Some(info) = state.allocs.get_mut(&id) {
                        info.len = ScalarRange::between(Some(0), info.len.hi);
                        info.len_expr = SExpr::unknown();
                        if matches!(info.kind, AllocKind::Nested { .. }) {
                            shrink_member_fields(info);
                        }
                    }
                    state.record_len_delta(id, SExpr::unknown());
                    if is_nested(state, id) {
                        state.record_member_delta(id, SExpr::unknown());
                    }
                }
            }
            None
        }
        ContainerOp::Len => {
            // Non-mutating read: an unresolvable receiver yields an
            // unknown-but-nonnegative length — never invalidation.
            let unknown_len =
                || AbsValue::scalar(ScalarRange::between(Some(0), None), SExpr::unknown());
            let result = args
                .first()
                .and_then(|a| resolve_alloc(state, *a))
                .map_or_else(unknown_len, |target| match target {
                    AllocRef::Direct(id) => {
                        state.allocs.get(&id).map_or_else(unknown_len, |info| {
                            AbsValue::scalar(info.len.clone(), info.len_expr.clone())
                        })
                    }
                    // Member lengths are not tracked individually.
                    AllocRef::Member(_) => unknown_len(),
                });
            Some(result)
        }
        ContainerOp::Index => {
            // Bounds check may panic; index validity is unproven.
            state.may_abort = true;
            let result = match args.first().and_then(|a| resolve_alloc(state, *a)) {
                // `g[u]` on a container-of-containers yields a member
                // reference/value tracked through the parent's
                // member-sum delta.
                Some(AllocRef::Direct(id)) if is_nested(state, id) => {
                    let index_expr = args
                        .get(1)
                        .and_then(|v| state.values.get(v))
                        .and_then(|a| match a {
                            AbsValue::Scalar { expr, .. } => Some(expr.clone()),
                            _ => None,
                        })
                        .unwrap_or_else(SExpr::unknown);
                    AbsValue::Member {
                        alloc: id,
                        index: index_expr,
                    }
                }
                _ => AbsValue::unknown(),
            };
            Some(result)
        }
        ContainerOp::FromElem => {
            // `vec![elem; n]`: `args[0]` is the repeated element,
            // `args[1]` the count. Fresh container of length `n`.
            let elem = call.elem.clone();
            let (len_range, len_expr) = args.get(1).and_then(|v| state.values.get(v)).map_or_else(
                || (ScalarRange::between(Some(0), None), SExpr::unknown()),
                |a| match a {
                    AbsValue::Scalar { range, expr } => (range.clone(), expr.clone()),
                    _ => (ScalarRange::between(Some(0), None), SExpr::unknown()),
                },
            );
            let len_range = ScalarRange::between(len_range.lo.map(|l| l.max(0)), len_range.hi);
            let id = state.fresh_alloc();
            let mut info = if is_nested_elem(elem.as_ref()) {
                // Every member starts as a clone of `elem`: the initial
                // family sum is `n * len(elem)` (§6.2.1 member_base).
                let (base_expr, base_range) = args.first().map_or_else(
                    || (SExpr::unknown(), ScalarRange::between(Some(0), None)),
                    |v| pushed_len(state, *v),
                );
                let mut info = AllocInfo::nested(elem, len_range.clone(), len_expr.clone());
                info.member_base = SExpr::Mul(Box::new(len_expr.clone()), Box::new(base_expr));
                info.member_base_range = len_range.mul(&base_range);
                info
            } else {
                AllocInfo::vec_like(elem, len_range.clone(), len_expr.clone())
            };
            // Capacity is at least the length but may be larger.
            info.cap_lo = ScalarRange::between(len_range.lo, None);
            state.allocs.insert(id, info);
            state.alloc_multiplicity.insert(id, SExpr::Const(1));
            if !state.delta_stack.is_empty() {
                state.loop_created_allocs.insert(id);
            }
            Some(AbsValue::Aggregate(id))
        }
    }
}

/// Whether the element type is itself a Vec-like container (nested
/// tracking, §6.2.1 adjacency-list case).
fn is_nested_elem(elem: Option<&Type>) -> bool {
    let Some(Type::Adt { path, .. }) = elem else {
        return false;
    };
    path.contains("vec::Vec") || path.ends_with("::Vec") || path == "Vec"
}

/// Whether allocation `id` is a container-of-containers.
fn is_nested(state: &AbsState, id: AllocId) -> bool {
    state
        .allocs
        .get(&id)
        .is_some_and(|i| matches!(i.kind, AllocKind::Nested { .. }))
}

/// `len += delta_range`/`delta_expr` on a Direct container; raises the
/// capacity lower bound (capacity ≥ length always) without ever
/// lowering it.
fn bump_len(state: &mut AbsState, id: AllocId, delta_range: &ScalarRange, delta_expr: &SExpr) {
    let Some(info) = state.allocs.get_mut(&id) else {
        return;
    };
    info.len = info.len.add(delta_range);
    info.len_expr = SExpr::Add(
        Box::new(info.len_expr.clone()),
        Box::new(delta_expr.clone()),
    );
    if let Some(lo) = info.len.lo {
        let floor = lo.max(0);
        info.cap_lo.lo = Some(info.cap_lo.lo.map_or(floor, |l| l.max(floor)));
        info.cap_lo.hi = None;
    }
    state.record_len_delta(id, delta_expr.clone());
    state.refresh_peak_bytes();
}

/// `member_delta += delta` on the *parent* allocation `id` — used both
/// for pushes into `g` itself (new member's length) and for element
/// pushes/pops inside a member `g[u]` (±1).
fn bump_member(state: &mut AbsState, id: AllocId, delta_range: &ScalarRange, delta_expr: &SExpr) {
    let Some(info) = state.allocs.get_mut(&id) else {
        return;
    };
    info.member_delta = info.member_delta.add(delta_range);
    info.member_delta_expr = SExpr::Add(
        Box::new(info.member_delta_expr.clone()),
        Box::new(delta_expr.clone()),
    );
    state.record_member_delta(id, delta_expr.clone());
}

/// An unknown decrease of the member-family sum: `new_sum ∈ [0, old_sum]`
/// so the delta's upper bound is preserved while the lower bound drops
/// to `-member_base.hi` (§6.2.1 削除のみなら旧上界は維持できる).
fn shrink_member_fields(info: &mut AllocInfo) {
    info.member_delta.lo = info.member_base_range.hi.map(|h| -h);
    info.member_delta_expr = SExpr::unknown();
}

/// [`shrink_member_fields`] plus loop-delta recording.
fn shrink_member_unknown(state: &mut AbsState, id: AllocId) {
    if let Some(info) = state.allocs.get_mut(&id) {
        shrink_member_fields(info);
    }
    state.record_member_delta(id, SExpr::unknown());
}

/// Records the library contract evidence + assumption for `call`.
fn record_contract(
    state: &mut AbsState,
    call: &ContainerCall,
    library: Option<&ac_frontend::LibraryRef>,
) {
    let api_id = format!("{}::{}", call.path, op_name(call.op));
    let mut params = std::collections::BTreeMap::new();
    params.insert("api".to_owned(), call.path.clone());
    if let Some(lib) = library {
        params.insert(
            "library".to_owned(),
            format!("{}:{}", lib.name, lib.version),
        );
    }
    if call.deque {
        params.insert("container".to_owned(), "VecDeque".to_owned());
    }
    state.assume(Assumption {
        id: format!("library_contract:{api_id}"),
        tier: AssumptionTier::EnvironmentContract,
        predicate: AssumptionPredicate {
            kind: "library_contract".to_owned(),
            parameters: params,
        },
        state: AssumptionState::Unverified,
        depends_on: Vec::new(),
        residuals: vec![
            "capacity growth policy is not part of the std contract; byte-level bounds exclude capacity overhead".to_owned(),
            "member-sum tracking assumes no aliasing between distinct member accesses".to_owned(),
        ],
    });
    state.evidence.push(Evidence {
        kind: EvidenceKind::LibraryContract,
        summary: format!(
            "std container model {api_id} (delta rules per design §6.2.1); conditional on pinned contract"
        ),
        span: None,
    });
}

fn op_name(op: ContainerOp) -> &'static str {
    match op {
        ContainerOp::New => "new",
        ContainerOp::Push => "push",
        ContainerOp::Pop => "pop",
        ContainerOp::Clear => "clear",
        ContainerOp::SwapRemove => "swap_remove",
        ContainerOp::Remove => "remove",
        ContainerOp::Insert => "insert",
        ContainerOp::Retain => "retain",
        ContainerOp::Len => "len",
        ContainerOp::Index => "index",
        ContainerOp::FromElem => "from_elem",
    }
}

/// The length a pushed value contributes to a nested container's family
/// sum: an [`AbsValue::Aggregate`]'s tracked length, `Unknown` for a
/// [`AbsValue::Member`] (its individual length is not tracked), and 0
/// for scalars (not a container member).
fn pushed_len(state: &AbsState, value: ac_frontend::ValueId) -> (SExpr, ScalarRange) {
    match state.values.get(&value) {
        Some(AbsValue::Aggregate(id)) => state.allocs.get(id).map_or_else(
            || (SExpr::unknown(), ScalarRange::full()),
            |i| (i.len_expr.clone(), i.len.clone()),
        ),
        Some(AbsValue::Member { .. }) => (SExpr::unknown(), ScalarRange::between(Some(0), None)),
        _ => (SExpr::Const(0), ScalarRange::point(0)),
    }
}

/// Conservative invalidation when a recognized container op's receiver
/// cannot be resolved: every tracked relation is relaxed (§6.2.1
/// "対象・効果不明なら保守的に緩和").
fn invalidate_all_relations(state: &mut AbsState) {
    for info in state.allocs.values_mut() {
        info.invalidate_upper();
    }
    state
        .coverage_gaps
        .push("container op receiver unresolved; aggregate relations invalidated".to_owned());
}
