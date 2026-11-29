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
//! methods named exactly `new`, `with_capacity`, `push`, `pop`, `clear`,
//! `swap_remove`, `remove`, `insert`, `retain`.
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
        "push" => ContainerOp::Push,
        "pop" => ContainerOp::Pop,
        "clear" => ContainerOp::Clear,
        "swap_remove" => ContainerOp::SwapRemove,
        "remove" => ContainerOp::Remove,
        "insert" => ContainerOp::Insert,
        "retain" => ContainerOp::Retain,
        _ => return None,
    };
    Some(ContainerCall {
        op,
        path: path.to_owned(),
        elem: None,
        deque,
    })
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
/// abstract state tracks it.
#[must_use]
pub fn resolve_alloc(state: &AbsState, arg: ac_frontend::ValueId) -> Option<AllocRef> {
    match state.values.get(&arg) {
        Some(AbsValue::Aggregate(id)) => Some(AllocRef::Direct(*id)),
        Some(AbsValue::Member { alloc, .. }) => Some(AllocRef::Member(*alloc)),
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
