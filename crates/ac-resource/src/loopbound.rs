//! Loop analysis: guard detection, affine induction, and symbolic
//! single-pass execution (design doc §7.3, issue #200 "ループ回数上界").
//!
//! # Supported patterns (v1)
//!
//! 1. **Guard-loop**: `LoopKind::Loop` whose body begins (after leading
//!    φs) with `If { cond, then, else }` where exactly one arm starts
//!    with `break` targeting this loop — the canonical lowering of
//!    `while cond { … }`. The other arm is the loop body.
//! 2. **`LoopKind::While { cond }`** where `cond` is a header φ whose
//!    back-edge input is an integer comparison — the SSA-native while.
//!
//! For both, the guard must be an integer comparison `<, <=, >, >=`
//! between a header φ (the *induction variable*) and a loop-invariant
//! bound, with an affine back-edge update `i ← i ± s` where `s` is
//! provably signed. The trip count is then
//!
//! ```text
//! T = max(0, ceil((bound - init)/s))          for strict  </>
//! T = max(0, floor((bound - init)/s) + 1)     for <=/>=
//! ```
//!
//! emitted as [`SExpr`] (`NonNeg`/`DivFloor`) and bounded by interval
//! evaluation. Anything else — `loop {}` without a guard, non-affine
//! updates, unanalyzable conditions, unbounded trip counts — takes the
//! *unbounded* path: one symbolic body pass, `may_diverge`, aggregate
//! upper bounds invalidated, cost contribution `Unknown`.
//!
//! # Symbolic pass
//!
//! The body executes **once** with a fresh iteration variable `it{n}`.
//! Header φs are seeded: the induction φ gets `init + it*step`; other
//! phis get their entry value with ranges widened over the iteration
//! domain. Per-iteration aggregate deltas accumulate in
//! [`AbsState::delta_stack`]; at loop end each becomes
//! `Sum(it, 0, T-1, delta(it))` folded into the allocation's length /
//! member-sum expressions — this is what produces
//! `sum(len(g[i])) = 2M` for the §6.2.1 adjacency-list contract.
//!
//! Post-loop state = join(pre-loop, final-iteration state widened over
//! `it ∈ [0, T-1]`), covering zero-trip and early-exit paths. Memory
//! cells read while their skeleton is written by the body (a recurrence
//! the single pass cannot solve) are widened to their type range — see
//! [`AbsState::dirty_stack`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use ac_analysis::{Evidence, EvidenceKind};
use ac_frontend::span::SourceSpan;
use ac_frontend::{
    BinaryOp, Block, Function, Instr, InstrKind, Label, LoopKind, MatchArm, OpSemantics, PhiEdge,
    Type, UnaryOp, ValueId,
};

use crate::analyze::Analyzer;
use crate::domain::{AbsValue, AllocId, PlaceKey, PlaceProj};
use crate::exec::{
    Def, DefMaps, const_index, depends_on_writes, expr_of, header_phis, place_key_full,
    range_of_expr, scan_writes, skeleton_aliases,
};
use crate::range::ScalarRange;
use crate::sexpr::SExpr;
use crate::state::{AbsState, DeltaAccum, Flow, scalar_range_of};

/// Placeholder iteration variable used while building φ expressions in
/// [`analyze_trip`]; substituted with the real `it{n}` name (and its
/// range) once the body pass begins.
const IT_PLACEHOLDER: &str = "__it__";

/// A recognized loop guard: an integer comparison plus polarity.
#[derive(Clone, Copy)]
struct Guard {
    /// Comparison operator as written.
    op: BinaryOp,
    /// Left operand value.
    lhs: ValueId,
    /// Right operand value.
    rhs: ValueId,
    /// `true` when the loop *continues* while the comparison holds;
    /// `false` when it continues while the comparison is false
    /// (break-on-true guard).
    positive: bool,
}

/// A recognized loop guard site inside the loop body (or header).
enum GuardSite {
    /// SSA-φ affine guard (`LoopKind::While` cond or leading `If`).
    Phi(Guard),
    /// Cell-based comparison guard from the llbc lowering: the loop
    /// body opens with frame-cell traffic (`Read`/`Store`/`Ref`) and a
    /// `Match` (or `If`) whose scrutinee resolves — through the prefix
    /// stores — to an integer comparison between a memory cell and a
    /// loop-invariant bound.
    Cell(CellGuard),
    /// Iterator guard: the `Match` scrutinee resolves to a
    /// `core::iter::range::next` result; the `Option` discriminant
    /// selects break-on-`None`.
    Iter(IterGuard),
    /// Container-drain guard: the `Match` scrutinee resolves to a
    /// removing access (`Vec::pop`, `VecDeque::pop_front`, …) on the
    /// container itself (issue #395).
    Drain(IterGuard),
}

/// A cell-based guard: normalized comparison (`op`, `lhs`, `rhs` as
/// continue-while-true) plus the prefix stores visible at the guard.
struct CellGuard {
    /// Comparison operator, normalized so the loop continues while it
    /// holds (induction side not yet identified).
    op: BinaryOp,
    /// Left operand value id.
    lhs: ValueId,
    /// Right operand value id.
    rhs: ValueId,
    /// Prefix `PlaceKey → ValueId` stores (last-wins) in scope at the
    /// guard instruction — used to chase `Read`s back to producers.
    stores: HashMap<PlaceKey, ValueId>,
    /// Top-level index of the guard `Match`/`If` in `body.instrs`.
    index: usize,
    /// Which arms continue the loop (for the update-bypass check).
    arms: CellArms,
}

/// An iterator guard site.
struct IterGuard {
    /// `PlaceKey → ValueId` prefix stores at the guard.
    stores: HashMap<PlaceKey, ValueId>,
    /// Arguments of the guard's `next` call (`args[0]` is the `&mut`
    /// receiver chain value).
    next_args: Vec<ValueId>,
    /// Top-level index of the guard `Match` in `body.instrs`.
    index: usize,
}

/// How the induction variable is represented.
#[derive(Clone)]
enum Induction {
    /// Header φ seeded with `init + it*step`.
    Phi(ValueId),
    /// Memory cell seeded with `init + it*step` before the pass.
    Cell(PlaceKey),
    /// No symbolic induction (iterator-driven loop).
    Iter,
}

/// Result of trip-count analysis.
struct TripCount {
    /// Symbolic trip count `T` (≥ 0 via `NonNeg`).
    expr: SExpr,
    /// Interval bound on `T` (with a finite `hi`, enforced by caller).
    range: ScalarRange,
    /// The induction variable, when one exists.
    induction: Induction,
    /// `init + __it__*step` expression for the induction value.
    phi_expr: SExpr,
    /// Interval of the induction value over the iteration domain.
    phi_range: ScalarRange,
    /// Interval domain of the iteration variable (`[0, T-1]`).
    it_range: ScalarRange,
    /// Top-level index of the guard instruction inside the body —
    /// excluded from the early-exit scan (its `break` arm *is* the
    /// normal loop exit).
    guard_instr: Option<usize>,
    /// When set, per-iteration cost is an arm-summed may-cost whose
    /// lower bound is not claimed (guard `Match`/`If` arms all
    /// contribute their deltas).
    lower_suspect: bool,
}

/// Executes a `Loop` instruction.
#[allow(clippy::too_many_arguments)]
pub fn exec_loop(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    label: Option<Label>,
    kind: &LoopKind,
    body: &Block,
    state: &mut AbsState,
    loop_span: SourceSpan,
) {
    // Register `slen_{id}` vars for slice-`len` calls in the body so
    // trip-count ranges evaluate with a finite upper bound (the same
    // names [`crate::library::slice_len_value`] uses at exec time).
    register_slice_len_vars(state, function, body);
    let site = find_guard_site(*kind, label, body, defs, state);
    let site_found = site.is_some();
    let trip = site.and_then(|s| analyze_site(s, defs, state, function, body, label));
    if std::env::var_os("AC_DEBUG_UNBOUNDED").is_some() {
        eprintln!(
            "LOOP fn={} label={:?} site={} trip={}",
            function.name,
            label,
            site_found,
            trip.as_ref().map_or("none".to_string(), |t| format!(
                "expr={:?} hi={:?}",
                t.expr, t.range.hi
            ))
        );
    }

    match trip {
        Some(trip) if trip.range.hi.is_some() => {
            exec_bounded_loop(
                analyzer, function, defs, label, body, state, trip, loop_span,
            );
        }
        _ => {
            exec_unbounded_loop(analyzer, function, defs, label, body, state);
        }
    }
}

/// Registers `slen_{produced_id}` ranges for every slice-`len` call
/// in `block` (recursive) so [`SExpr::Var`] bounds evaluate finitely
/// during trip analysis. Idempotent — execution re-registers the same
/// name/range.
fn register_slice_len_vars(state: &mut AbsState, function: &Function, block: &Block) {
    fn scan(state: &mut AbsState, function: &Function, block: &Block) {
        for instr in &block.instrs {
            let (path, produces) = match &instr.kind {
                InstrKind::Opaque { op } => {
                    let Some(call) = &op.call else { continue };
                    let ac_frontend::CallTarget::External { path, .. } = &call.target else {
                        continue;
                    };
                    (path.as_str(), instr.produces)
                }
                InstrKind::Call { target, .. } => {
                    let Some(path) = crate::library::external_path(target) else {
                        continue;
                    };
                    (path, instr.produces)
                }
                _ => continue,
            };
            if !crate::library::is_slice_len_path(path) {
                continue;
            }
            let Some(id) = produces else { continue };
            let name = format!("slen_{}", id.0);
            if state.var_ranges.contains_key(&name) {
                continue;
            }
            let range = function.values.get(id.0 as usize).map_or_else(
                || ScalarRange::of_type(ac_frontend::IntTy::Usize),
                |v| scalar_range_of(&v.ty),
            );
            state.var_ranges.insert(name, range);
        }
        for instr in &block.instrs {
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    scan(state, function, then_block);
                    if let Some(b) = else_block {
                        scan(state, function, b);
                    }
                }
                InstrKind::Loop { body, .. } => scan(state, function, body),
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        scan(state, function, &arm.body);
                    }
                }
                _ => {}
            }
        }
    }
    scan(state, function, block);
}

/// Finds the loop guard site, if the body matches a supported pattern.
fn find_guard_site(
    kind: LoopKind,
    label: Option<Label>,
    body: &Block,
    defs: &Rc<DefMaps>,
    state: &AbsState,
) -> Option<GuardSite> {
    match kind {
        LoopKind::While { cond } => guard_from_cond_value(cond, defs).map(GuardSite::Phi),
        LoopKind::Loop => {
            // SSA-style leading `If`-break guard first (cheap path).
            if let Some(g) = break_if_guard(label, body, defs) {
                return Some(GuardSite::Phi(g.0));
            }
            lowered_guard(label, body, defs, state)
        }
    }
}

/// `LoopKind::While`: the condition value's def must be a comparison
/// (invariant — rejected later since no header φ is involved) or a
/// header φ whose back-edge input is a comparison.
fn guard_from_cond_value(cond: ValueId, defs: &Rc<DefMaps>) -> Option<Guard> {
    match defs.get(cond) {
        Some(Def::Binary {
            op,
            lhs,
            rhs,
            semantics,
        }) if is_ordering(*op) && is_int_semantics(semantics) => Some(Guard {
            op: *op,
            lhs: *lhs,
            rhs: *rhs,
            positive: true,
        }),
        Some(Def::Phi { inputs }) => {
            // Header-φ condition: the per-iteration guard is the
            // back-edge input's def.
            let back = inputs
                .iter()
                .find(|(_, e)| matches!(e, PhiEdge::LoopBackedge))?
                .0;
            cmp_guard(back, true, defs)
        }
        _ => None,
    }
}

/// `LoopKind::Loop`: find the leading `If` whose one arm starts with a
/// `break` to this loop. Pure guard-condition computations (the
/// comparison producing the `If` condition, casts, …) may sit between
/// the header φs and the guard `If`; the first non-pure instruction
/// must be that `If`. Returns the guard plus its top-level index.
fn break_if_guard(
    label: Option<Label>,
    body: &Block,
    defs: &Rc<DefMaps>,
) -> Option<(Guard, usize)> {
    for (idx, instr) in body.instrs.iter().enumerate() {
        match &instr.kind {
            InstrKind::Phi { .. }
            | InstrKind::Const { .. }
            | InstrKind::Unary { .. }
            | InstrKind::Binary { .. }
            | InstrKind::Cast { .. }
            | InstrKind::Project { .. } => {}
            _ => return guard_if_instr(instr, label, defs).map(|g| (g, idx)),
        }
    }
    None
}

/// Checks whether `instr` is `If { cond, then, else }` with a leading
/// break in exactly one arm.
fn guard_if_instr(instr: &Instr, label: Option<Label>, defs: &Rc<DefMaps>) -> Option<Guard> {
    let InstrKind::If {
        cond,
        then_block,
        else_block,
    } = &instr.kind
    else {
        return None;
    };
    let then_break = arm_starts_with_break(then_block, label);
    let else_break = else_block
        .as_ref()
        .is_some_and(|b| arm_starts_with_break(b, label));
    match (then_break, else_break) {
        (true, false) => cmp_guard(*cond, false, defs), // break on true → continue on false
        (false, true) => cmp_guard(*cond, true, defs),
        // Both arms break: degenerate — unbounded path.
        _ => None,
    }
}

/// Whether `block`'s first non-φ instruction is `break` targeting
/// `label` (`None` target = innermost = this loop).
fn arm_starts_with_break(block: &Block, label: Option<Label>) -> bool {
    for instr in &block.instrs {
        match &instr.kind {
            InstrKind::Phi { .. } => {}
            InstrKind::Break { target } => {
                return match (target, label) {
                    (None, _) => true, // innermost = this loop
                    (Some(t), Some(l)) => *t == l,
                    (Some(_), None) => false, // labeled break, anonymous loop
                };
            }
            _ => return false,
        }
    }
    false
}

/// Extracts a comparison guard from a condition value.
fn cmp_guard(cond: ValueId, positive: bool, defs: &Rc<DefMaps>) -> Option<Guard> {
    match defs.get(cond) {
        Some(Def::Binary {
            op,
            lhs,
            rhs,
            semantics,
        }) if is_ordering(*op) && is_int_semantics(semantics) => Some(Guard {
            op: *op,
            lhs: *lhs,
            rhs: *rhs,
            positive,
        }),
        _ => None,
    }
}

fn is_ordering(op: BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
    )
}

// ---------------------------------------------------------------------
// llbc-lowered guard recognition
// ---------------------------------------------------------------------

/// What a chased guard value ultimately produces.
enum GuardProducer {
    /// An integer ordering comparison.
    Cmp {
        /// Operator as written.
        op: BinaryOp,
        /// Left operand.
        lhs: ValueId,
        /// Right operand.
        rhs: ValueId,
    },
    /// A recognized iterator `next` call result.
    Next {
        /// The `next` call's arguments.
        args: Vec<ValueId>,
    },
    /// A recognized container-removing call result (`pop` family).
    Drain {
        /// The drain call's arguments.
        args: Vec<ValueId>,
    },
}

/// Scans the loop body's leading instructions for the llbc lowering
/// shape: frame-cell stores/reads (`Store`, `Read`, `Ref`, pure ops)
/// followed by a `Match` (or `If`) whose scrutinee resolves through
/// those stores to either an integer comparison (cell guard) or an
/// iterator `next` result (iter guard). Anything that could mutate
/// the compared cells opaquely before the guard rejects the site.
fn lowered_guard(
    label: Option<Label>,
    body: &Block,
    defs: &Rc<DefMaps>,
    state: &AbsState,
) -> Option<GuardSite> {
    let mut stores: HashMap<PlaceKey, ValueId> = HashMap::new();
    let mut nexts: Vec<(ValueId, Vec<ValueId>)> = Vec::new();
    let mut impure_prefix = false;
    for (idx, instr) in body.instrs.iter().enumerate() {
        match &instr.kind {
            InstrKind::Phi { .. }
            | InstrKind::Const { .. }
            | InstrKind::Unary { .. }
            | InstrKind::Binary { .. }
            | InstrKind::Cast { .. }
            | InstrKind::Aggregate { .. }
            | InstrKind::Project { .. }
            | InstrKind::Read { .. }
            | InstrKind::Ref { .. } => {}
            InstrKind::Store { place, value } => {
                stores.insert(place_key_full(state, defs, place), *value);
            }
            InstrKind::Opaque { op } => {
                if let Some(args) = iterator_next_args(op) {
                    if let Some(p) = instr.produces {
                        nexts.push((p, args.to_vec()));
                    } else {
                        impure_prefix = true;
                    }
                } else if !is_pure_modeled_opaque(op) {
                    impure_prefix = true;
                }
            }
            InstrKind::Call { .. } => impure_prefix = true,
            InstrKind::Match {
                scrutinee, arms, ..
            } => {
                return match_site(
                    label,
                    body,
                    defs,
                    state,
                    &stores,
                    &nexts,
                    impure_prefix,
                    idx,
                    *scrutinee,
                    arms,
                );
            }
            InstrKind::If {
                cond,
                then_block,
                else_block,
            } => {
                return if_site(
                    label,
                    defs,
                    state,
                    &stores,
                    &nexts,
                    impure_prefix,
                    idx,
                    *cond,
                    then_block,
                    else_block.as_ref(),
                );
            }
            // `Break`/`Continue`/`Return`/`Drop`/nested `Loop` before the
            // guard: not the recognized lowering.
            _ => return None,
        }
    }
    None
}

/// Extracts the argument list when `op` embeds a recognized iterator
/// `next` or container-drain external call.
fn iterator_next_args(op: &ac_frontend::OpaqueOp) -> Option<&[ValueId]> {
    let call = op.call.as_ref()?;
    let ac_frontend::CallTarget::External { path, .. } = &call.target else {
        return None;
    };
    (is_iter_next_path(path) || crate::library::is_drain_next_path(path))
        .then_some(call.args.as_slice())
}

/// Whether `path` is any modeled iterator `next` (`Range`, slice,
/// `str`, collection, or adapter iterators) — see
/// [`crate::library::is_iter_next_path`].
fn is_iter_next_path(path: &str) -> bool {
    crate::library::is_iter_next_path(path)
}

/// Whether an `Opaque` op is a recognized pure O(1) call whose result
/// the guard chase can still interpret (`slice::len`, `into_iter`,
/// `*_with_overflow`, `classify`-`Pure` intrinsics). Anything else in
/// the guard prefix is impure and disqualifies the site.
fn is_pure_modeled_opaque(op: &ac_frontend::OpaqueOp) -> bool {
    let Some(call) = &op.call else {
        return false;
    };
    let ac_frontend::CallTarget::External { path, .. } = &call.target else {
        return false;
    };
    crate::library::is_slice_len_path(path)
        || crate::library::is_into_iter_path(path)
        || crate::library::classify(path) == Some(crate::library::SimpleCall::Pure)
}

/// Whether `path` is a `*_with_overflow` intrinsic.
fn is_with_overflow_path(path: &str) -> bool {
    path.starts_with("core::intrinsics::") && path.ends_with("_with_overflow")
}

/// The `Match`-guard site: exactly one arm must start with `break`,
/// and the scrutinee must chase to a comparison (cell guard) or a
/// `next` result (iter guard).
#[allow(clippy::too_many_arguments)]
fn match_site(
    label: Option<Label>,
    _body: &Block,
    defs: &Rc<DefMaps>,
    state: &AbsState,
    stores: &HashMap<PlaceKey, ValueId>,
    nexts: &[(ValueId, Vec<ValueId>)],
    impure_prefix: bool,
    index: usize,
    scrutinee: ValueId,
    arms: &[MatchArm],
) -> Option<GuardSite> {
    let break_arms: Vec<usize> = arms
        .iter()
        .enumerate()
        .filter(|(_, a)| arm_starts_with_break(&a.body, label))
        .map(|(i, _)| i)
        .collect();
    let [break_idx] = break_arms[..] else {
        return None;
    };
    let producer = chase_guard_value(state, defs, stores, scrutinee, 0)?;
    let is_drain = matches!(producer, GuardProducer::Drain { .. });
    match producer {
        GuardProducer::Cmp { op, lhs, rhs } => {
            if impure_prefix || !nexts.is_empty() {
                return None;
            }
            // Polarity: the break arm's pattern tells which scrutinee
            // value exits. `Const(Bool(false))` → break on false →
            // continue on true (positive); `Const(Bool(true))` → the
            // opposite. Anything else is not the bool-guard lowering.
            let positive = match break_pattern(&arms[break_idx]) {
                Some(ac_frontend::ConstValue::Bool(false)) => true,
                Some(ac_frontend::ConstValue::Bool(true)) => false,
                _ => return None,
            };
            let (op, lhs, rhs) = if positive {
                (op, lhs, rhs)
            } else {
                (negate_cmp(op), rhs, lhs)
            };
            // Continue arms: everything that neither breaks nor
            // diverges. An empty set means the loop can only exit —
            // not an affine while.
            let continue_arms: Vec<usize> = arms
                .iter()
                .enumerate()
                .filter(|(i, a)| *i != break_idx && !arm_diverges(&a.body))
                .map(|(i, _)| i)
                .collect();
            if continue_arms.is_empty() {
                return None;
            }
            Some(GuardSite::Cell(CellGuard {
                op,
                lhs,
                rhs,
                stores: stores.clone(),
                index,
                arms: CellArms::Match(continue_arms),
            }))
        }
        GuardProducer::Next { args } | GuardProducer::Drain { args } => {
            if impure_prefix {
                return None;
            }
            // The break arm must be the `None` discriminant
            // (`Const Isize(0)`): break-on-`None` → the loop iterates
            // while `next`/the drain yields `Some`. The `while let
            // Some(..)` lowering instead puts the discriminant arm
            // first and breaks on `Wildcard` (every non-`Some`
            // discriminant) — accepted for the same reason.
            let break_arm = &arms[break_idx];
            let none_break = matches!(
                break_pattern(break_arm),
                Some(ac_frontend::ConstValue::Int { value, .. })
                    if value.as_i128() == Some(0)
            );
            let wildcard_break = matches!(break_arm.pattern, ac_frontend::Pattern::Wildcard);
            if !none_break && !wildcard_break {
                return None;
            }
            // The chased `next` is necessarily one of the prefix
            // calls — the chase only reaches defs, and prefix `next`s
            // are the only iterator producers in scope.
            let _ = nexts;
            let guard = IterGuard {
                stores: stores.clone(),
                next_args: args,
                index,
            };
            Some(if is_drain {
                GuardSite::Drain(guard)
            } else {
                GuardSite::Iter(guard)
            })
        }
    }
}

/// The `If`-guard site: same comparison recognition as
/// [`guard_if_instr`], but operands may be `Read`s of prefix-stored
/// cells — resolved later by [`analyze_cell_trip`].
#[allow(clippy::too_many_arguments)]
fn if_site(
    label: Option<Label>,
    defs: &Rc<DefMaps>,
    state: &AbsState,
    stores: &HashMap<PlaceKey, ValueId>,
    nexts: &[(ValueId, Vec<ValueId>)],
    impure_prefix: bool,
    index: usize,
    cond: ValueId,
    then_block: &Block,
    else_block: Option<&Block>,
) -> Option<GuardSite> {
    let then_break = arm_starts_with_break(then_block, label);
    let else_break = else_block.is_some_and(|b| arm_starts_with_break(b, label));
    let positive = match (then_break, else_break) {
        (true, false) => false, // break on true → continue on false
        (false, true) => true,
        _ => return None,
    };
    if impure_prefix || !nexts.is_empty() {
        return None;
    }
    let producer = chase_guard_value(state, defs, stores, cond, 0)?;
    let GuardProducer::Cmp { op, lhs, rhs } = producer else {
        return None;
    };
    let (op, lhs, rhs) = if positive {
        (op, lhs, rhs)
    } else {
        (negate_cmp(op), rhs, lhs)
    };
    Some(GuardSite::Cell(CellGuard {
        op,
        lhs,
        rhs,
        stores: stores.clone(),
        index,
        // `positive` = continue-on-true → the `then` arm continues.
        arms: CellArms::If {
            continue_then: positive,
        },
    }))
}

/// The constant pattern of a match arm's pattern, if literal.
fn break_pattern(arm: &MatchArm) -> Option<ac_frontend::ConstValue> {
    match &arm.pattern {
        ac_frontend::Pattern::Const(c) => Some(c.clone()),
        _ => None,
    }
}

/// Chases a guard value through prefix stores to its producer:
/// `Read{cell}` → stored value → … until a non-`Read` def. Comparison
/// `Binary`s and iterator `next` opaques terminate the chase.
fn chase_guard_value(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &HashMap<PlaceKey, ValueId>,
    value: ValueId,
    depth: u32,
) -> Option<GuardProducer> {
    const MAX_CHASE: u32 = 32;
    if depth >= MAX_CHASE {
        return None;
    }
    match defs.get(value) {
        Some(Def::Read { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
                return None;
            }
            let src = stores.get(&key).copied()?;
            chase_guard_value(state, defs, stores, src, depth + 1)
        }
        Some(Def::Project { base, .. }) => {
            // Discriminant/payload projections of the `Option` still
            // derive from the `next` result.
            chase_guard_value(state, defs, stores, *base, depth + 1)
        }
        Some(Def::Binary {
            op,
            lhs,
            rhs,
            semantics,
        }) if is_ordering(*op) && is_int_semantics(semantics) => Some(GuardProducer::Cmp {
            op: *op,
            lhs: *lhs,
            rhs: *rhs,
        }),
        Some(Def::Opaque {
            call: Some((path, args)),
            ..
        }) if is_iter_next_path(path) => Some(GuardProducer::Next { args: args.clone() }),
        Some(Def::Opaque {
            call: Some((path, args)),
            ..
        }) if crate::library::is_drain_next_path(path) => {
            Some(GuardProducer::Drain { args: args.clone() })
        }
        _ => None,
    }
}

fn is_int_semantics(semantics: &OpSemantics) -> bool {
    matches!(semantics, OpSemantics::Int(_) | OpSemantics::Compare)
}

fn negate_cmp(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Ge,
        BinaryOp::Le => BinaryOp::Gt,
        BinaryOp::Gt => BinaryOp::Le,
        BinaryOp::Ge => BinaryOp::Lt,
        other => other,
    }
}

fn swap_cmp(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Gt,
        BinaryOp::Le => BinaryOp::Ge,
        BinaryOp::Gt => BinaryOp::Lt,
        BinaryOp::Ge => BinaryOp::Le,
        other => other,
    }
}

fn negate_expr(e: &SExpr) -> SExpr {
    SExpr::Sub(Box::new(SExpr::Const(0)), Box::new(e.clone()))
}

/// Dispatches on the recognized guard site.
fn analyze_site(
    site: GuardSite,
    defs: &Rc<DefMaps>,
    state: &mut AbsState,
    function: &Function,
    body: &Block,
    label: Option<Label>,
) -> Option<TripCount> {
    match site {
        GuardSite::Phi(g) => analyze_phi_trip(g, defs, state, function, body),
        GuardSite::Cell(g) => analyze_cell_trip(&g, defs, state, function, body, label),
        GuardSite::Iter(g) => analyze_iter_trip(&g, defs, state, function, body),
        GuardSite::Drain(g) => analyze_drain_trip(&g, defs, state, function, body),
    }
}

/// Analyzes an SSA-φ affine guard into a [`TripCount`].
fn analyze_phi_trip(
    guard: Guard,
    defs: &Rc<DefMaps>,
    state: &AbsState,
    _function: &Function,
    body: &Block,
) -> Option<TripCount> {
    if !is_ordering(guard.op) {
        return None;
    }
    // Negative polarity: `continue while !cmp` ≡ `continue while neg(cmp)`
    // with operands swapped.
    let (op, lhs, rhs) = if guard.positive {
        (guard.op, guard.lhs, guard.rhs)
    } else {
        (negate_cmp(guard.op), guard.rhs, guard.lhs)
    };

    // Header φs of THIS loop body.
    let phis = header_phis(body);
    let phi_ids: HashSet<ValueId> = phis.iter().map(|(id, _)| *id).collect();

    // Identify the induction side: one operand must be a header φ.
    let (phi, bound_val, flipped) = if phi_ids.contains(&lhs) {
        (lhs, rhs, false)
    } else if phi_ids.contains(&rhs) {
        (rhs, lhs, true)
    } else {
        return None;
    };
    // Normalize so the induction variable is on the left.
    let op = if flipped { swap_cmp(op) } else { op };

    // Written places / unknown writes of the body (for invariance).
    let mut written = HashSet::new();
    let mut unknown_writes = false;
    scan_writes(state, defs, body, &mut written, &mut unknown_writes);

    // Bound and step must be loop-invariant: no dependence on header φs,
    // written places, calls, or opaque ops — and, when the body contains
    // calls/opaque ops (which may write anywhere), no memory reads at all.
    if !invariant_value(state, defs, bound_val, &written, &phi_ids, unknown_writes) {
        return None;
    }
    let bound_expr = expr_of(state, defs, bound_val, 0);
    if bound_expr.is_unknown() {
        return None;
    }

    // Induction update from the φ's back-edge input: `phi ← phi ± s`.
    let (init_value, step_value, is_sub) = induction_update(phi, defs)?;
    let step_expr = expr_of(state, defs, step_value, 0);
    if step_expr.is_unknown()
        || !invariant_value(state, defs, step_value, &written, &phi_ids, unknown_writes)
    {
        return None;
    }
    // Signed per-iteration delta: `i - s` contributes `-s`.
    let step_delta = if is_sub {
        negate_expr(&step_expr)
    } else {
        step_expr
    };
    let init_expr = expr_of(state, defs, init_value, 0);
    if init_expr.is_unknown() {
        return None;
    }

    finish_trip(
        state,
        op,
        &bound_expr,
        &init_expr,
        step_delta,
        Induction::Phi(phi),
        None,
        false,
    )
}

/// Shared trip-count tail: given a normalized continue-comparison
/// (`op`, induction conceptually on the left), the bound/init exprs,
/// and the *signed* per-iteration delta `step_delta` (`i ← i + delta`),
/// builds the [`TripCount`]. `phi_expr` is always `init + it*delta`.
#[allow(clippy::too_many_arguments)]
fn finish_trip(
    state: &AbsState,
    op: BinaryOp,
    bound_expr: &SExpr,
    init_expr: &SExpr,
    step_delta: SExpr,
    induction: Induction,
    guard_instr: Option<usize>,
    lower_suspect: bool,
) -> Option<TripCount> {
    let step_range = range_of_expr(state, &step_delta);
    // Normalize direction: for `<`/`<=` the delta must be provably > 0;
    // for `>`/`>=` provably < 0 and we flip to the equivalent `<` form.
    let (diff_expr, s_abs_expr, strict) = match op {
        BinaryOp::Lt | BinaryOp::Le => {
            if !expr_positive(&step_delta, &step_range) {
                return None;
            }
            (
                SExpr::Sub(Box::new(bound_expr.clone()), Box::new(init_expr.clone())),
                step_delta.clone(),
                op == BinaryOp::Lt,
            )
        }
        BinaryOp::Gt | BinaryOp::Ge => {
            if !expr_negative(&step_delta, &step_range) {
                return None;
            }
            (
                SExpr::Sub(Box::new(init_expr.clone()), Box::new(bound_expr.clone())),
                negate_expr(&step_delta),
                op == BinaryOp::Gt,
            )
        }
        _ => return None,
    };

    // T = strict ? ceil(diff/s) : floor(diff/s)+1, clamped ≥ 0.
    // ceil(d/s) = floor((d + s - 1)/s) for s > 0.
    let t_inner = if strict {
        SExpr::DivFloor(
            Box::new(SExpr::Add(
                Box::new(diff_expr),
                Box::new(SExpr::Sub(
                    Box::new(s_abs_expr.clone()),
                    Box::new(SExpr::Const(1)),
                )),
            )),
            Box::new(s_abs_expr.clone()),
        )
    } else {
        SExpr::Add(
            Box::new(SExpr::DivFloor(
                Box::new(diff_expr),
                Box::new(s_abs_expr.clone()),
            )),
            Box::new(SExpr::Const(1)),
        )
    };
    let t_expr = SExpr::NonNeg(Box::new(t_inner)).simplify();
    let t_range = range_of_expr(state, &t_expr);

    // Iteration domain and induction-value range. `__it__` is the
    // placeholder; the real variable is substituted at body-pass time.
    let it_range = ScalarRange::between(Some(0), t_range.hi.and_then(|h| h.checked_sub(1)));
    let mut it_env = state.var_ranges.clone();
    it_env.insert(IT_PLACEHOLDER.to_owned(), it_range.clone());
    // ind(it) = init + it*delta (delta is already sign-correct).
    let phi_expr = SExpr::Add(
        Box::new(init_expr.clone()),
        Box::new(SExpr::Mul(
            Box::new(SExpr::var(IT_PLACEHOLDER)),
            Box::new(step_delta),
        )),
    );
    let phi_range = phi_expr.eval_interval(&it_env);

    Some(TripCount {
        expr: t_expr,
        range: t_range,
        induction,
        phi_expr,
        phi_range,
        it_range,
        guard_instr,
        lower_suspect,
    })
}

/// Whether `value` is loop-invariant for trip-count purposes.
fn invariant_value(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    value: ValueId,
    written: &HashSet<PlaceKey>,
    loop_phis: &HashSet<ValueId>,
    unknown_writes: bool,
) -> bool {
    if unknown_writes && def_tree_has_read(defs, value, &mut HashSet::new()) {
        return false;
    }
    !depends_on_writes(state, defs, value, written, loop_phis, &mut HashSet::new())
}

/// Whether `value`'s definition tree contains any [`Def::Read`] —
/// relevant when the body has calls/opaque ops that may write anywhere.
fn def_tree_has_read(defs: &Rc<DefMaps>, value: ValueId, visiting: &mut HashSet<ValueId>) -> bool {
    if !visiting.insert(value) {
        return false;
    }
    let Some(def) = defs.get(value) else {
        visiting.remove(&value);
        return false;
    };
    let result = match def {
        Def::Read { .. } | Def::Ref { .. } => true,
        Def::Unary { operand, .. } | Def::Cast { operand, .. } => {
            def_tree_has_read(defs, *operand, visiting)
        }
        Def::Binary { lhs, rhs, .. } => {
            def_tree_has_read(defs, *lhs, visiting) || def_tree_has_read(defs, *rhs, visiting)
        }
        Def::Aggregate { fields, .. } => {
            fields.iter().any(|f| def_tree_has_read(defs, *f, visiting))
        }
        Def::Project { base, .. } => def_tree_has_read(defs, *base, visiting),
        Def::Phi { inputs } => inputs
            .iter()
            .any(|(v, _)| def_tree_has_read(defs, *v, visiting)),
        _ => false,
    };
    visiting.remove(&value);
    result
}

/// `expr` is provably positive: a positive constant or a range with
/// `lo > 0`.
fn expr_positive(expr: &SExpr, range: &ScalarRange) -> bool {
    if let Some(c) = expr.as_const() {
        return c > 0;
    }
    range.lo.is_some_and(|l| l > 0)
}

/// `expr` is provably negative.
fn expr_negative(expr: &SExpr, range: &ScalarRange) -> bool {
    if let Some(c) = expr.as_const() {
        return c < 0;
    }
    range.hi.is_some_and(|h| h < 0)
}

/// Extracts `(entry_value, step_value, is_sub)` from the induction φ's
/// back-edge update `phi ← phi + s` / `phi ← phi - s`.
fn induction_update(phi: ValueId, defs: &Rc<DefMaps>) -> Option<(ValueId, ValueId, bool)> {
    let Some(Def::Phi { inputs }) = defs.get(phi) else {
        return None;
    };
    let entry = inputs
        .iter()
        .find(|(_, e)| matches!(e, PhiEdge::LoopEntry))?
        .0;
    let back = inputs
        .iter()
        .find(|(_, e)| matches!(e, PhiEdge::LoopBackedge))?
        .0;
    let Some(Def::Binary { op, lhs, rhs, .. }) = defs.get(back) else {
        return None;
    };
    match op {
        BinaryOp::Add => {
            if *lhs == phi {
                Some((entry, *rhs, false))
            } else if *rhs == phi {
                Some((entry, *lhs, false))
            } else {
                None
            }
        }
        BinaryOp::Sub if *lhs == phi => Some((entry, *rhs, true)),
        _ => None,
    }
}

// ---------------------------------------------------------------------
// Cell-based (`while`) and iterator (`for`) trip analysis
// ---------------------------------------------------------------------

/// Which arms of a cell-guard `Match`/`If` continue the loop — the
/// bypass check scans exactly these.
enum CellArms {
    /// `Match` guard: indices into `arms` of non-break, non-diverging
    /// arms.
    Match(Vec<usize>),
    /// `If` guard: `true` → the `then` block continues, `false` → the
    /// `else` block.
    If { continue_then: bool },
}

/// What a guard operand resolves to.
#[derive(Clone, Debug)]
enum OperandOrigin {
    /// `Read` of a cell with no in-prefix producer — the cell's
    /// pre-loop/outer contents.
    Cell(PlaceKey),
    /// A computed value: expr plus the skeletons of cells it read
    /// (invariance checking).
    Expr {
        /// Symbolic expression.
        expr: SExpr,
        /// Skeletons of every cell read while building `expr`.
        sources: HashSet<PlaceKey>,
    },
}

/// Analyzes a cell-based comparison guard (llbc `while` lowering).
#[allow(clippy::too_many_lines)]
fn analyze_cell_trip(
    g: &CellGuard,
    defs: &Rc<DefMaps>,
    state: &AbsState,
    function: &Function,
    body: &Block,
    label: Option<Label>,
) -> Option<TripCount> {
    if !is_ordering(g.op) {
        return None;
    }
    let mut written = HashSet::new();
    let mut unknown_writes = false;
    scan_writes(state, defs, body, &mut written, &mut unknown_writes);
    let _ = unknown_writes; // covered by the arg-alias check below

    let lo = operand_origin(state, defs, &g.stores, g.lhs, 0)?;
    let ro = operand_origin(state, defs, &g.stores, g.rhs, 0)?;

    let hits_written = |key: &PlaceKey| {
        let skel = key.skeleton();
        written.iter().any(|w| skeleton_aliases(w, &skel))
    };
    // Exactly one operand must be a *written* cell — the induction
    // variable. The other is the bound.
    let (ind_key, bound, flipped) = match (&lo, &ro) {
        (OperandOrigin::Cell(c), OperandOrigin::Cell(b)) => {
            match (hits_written(c), hits_written(b)) {
                (true, false) => (c.clone(), ro.clone(), false),
                (false, true) => (b.clone(), lo.clone(), true),
                _ => return None,
            }
        }
        (OperandOrigin::Cell(c), _) if hits_written(c) => (c.clone(), ro.clone(), false),
        (_, OperandOrigin::Cell(c)) if hits_written(c) => (c.clone(), lo.clone(), true),
        _ => return None,
    };
    let op = if flipped { swap_cmp(g.op) } else { g.op };

    // Bound expr + its cell sources must be loop-invariant.
    let (bound_expr, bound_sources) = origin_expr_sources(state, &bound)?;
    if bound_expr.is_unknown() || sources_hit_written(&bound_sources, &written) {
        return None;
    }

    // The induction cell must be stored exactly once in the whole body
    // (outside nested loops), with no ambiguous reference writes.
    let mut ind_stores = Vec::new();
    let mut ind_bad = false;
    let mut seen = g.stores.clone();
    collect_stores(
        state,
        defs,
        body,
        &mut seen,
        &ind_key.skeleton(),
        &mut ind_stores,
        false,
        &mut ind_bad,
    );
    if ind_bad || ind_stores.len() != 1 || ind_stores[0].nested {
        // Exactly one update store, at the body's own level — a store
        // inside a nested loop runs a variable number of times per
        // outer iteration and cannot serve as the induction update.
        return None;
    }
    let store = &ind_stores[0];

    // The stored value must be `ind ← ind ± step` (through spills and
    // `*_with_overflow` tuples).
    let (step_delta, step_sources) =
        update_value(state, defs, &store.region, store.value, &ind_key, 0)?;
    if step_delta.is_unknown() || sources_hit_written(&step_sources, &written) {
        return None;
    }

    // No call/opaque in the body may write the induction or bound
    // cells through a mutable reference.
    let mut sensitive = bound_sources;
    sensitive.extend(step_sources);
    sensitive.insert(ind_key.skeleton());
    if body_calls_alias(state, defs, function, body, &sensitive) {
        return None;
    }

    // The update must execute on every path that reaches the back
    // edge: a `continue` (or fall-through) before the store would
    // skip the increment and the trip count would be unsound.
    if cell_bypass_exists(state, defs, body, g, &ind_key, label) {
        return None;
    }

    // Initial value: the cell's pre-loop scalar.
    let init_expr = match state.cell(&ind_key) {
        Some(AbsValue::Scalar { expr, .. }) if !expr.is_unknown() => expr,
        _ => return None,
    };

    finish_trip(
        state,
        op,
        &bound_expr,
        &init_expr,
        step_delta,
        Induction::Cell(ind_key),
        Some(g.index),
        true, // guard-Match arm costs are summed per iteration
    )
}

/// Analyzes an iterator-guard loop (`for i in a..b` lowering).
fn analyze_iter_trip(
    g: &IterGuard,
    defs: &Rc<DefMaps>,
    state: &AbsState,
    function: &Function,
    body: &Block,
) -> Option<TripCount> {
    let dbg = std::env::var_os("AC_DEBUG_UNBOUNDED").is_some();
    let Some(recv) = g.next_args.first().copied() else {
        if dbg {
            eprintln!("ITER_TRIP: no next_args");
        }
        return None;
    };
    let Some(iter_key) = referent_of_value(state, defs, &g.stores, recv, 0) else {
        if dbg {
            eprintln!("ITER_TRIP: referent_of_value failed recv={recv:?}");
        }
        return None;
    };
    let Some((current, end)) = iter_range_of(state, &iter_key) else {
        if dbg {
            eprintln!("ITER_TRIP: iter_range_of failed key={iter_key:?}");
        }
        return None;
    };
    if dbg {
        eprintln!("ITER_TRIP: current={current:?} end={end:?}");
    }

    // The iterator cell must not be overwritten by ordinary stores
    // (the `next` call's in-place advance is the modeled induction).
    let mut written = HashSet::new();
    let mut unknown_writes = false;
    scan_writes(state, defs, body, &mut written, &mut unknown_writes);
    let _ = unknown_writes;
    let iter_skel = iter_key.skeleton();
    if written.iter().any(|w| skeleton_aliases(w, &iter_skel)) {
        if dbg {
            eprintln!("ITER_TRIP: iter cell written");
        }
        return None;
    }

    // No call/opaque may write the iterator cell through `&mut`.
    let sensitive = HashSet::from([iter_skel.clone()]);
    if body_calls_alias(state, defs, function, body, &sensitive) {
        if dbg {
            eprintln!("ITER_TRIP: body calls may alias iter cell");
        }
        return None;
    }

    // `a..b` yields `max(0, b - a)` elements.
    let t_expr = SExpr::NonNeg(Box::new(SExpr::Sub(Box::new(end), Box::new(current)))).simplify();
    let t_range = range_of_expr(state, &t_expr);
    let it_range = ScalarRange::between(Some(0), t_range.hi.and_then(|h| h.checked_sub(1)));

    Some(TripCount {
        expr: t_expr,
        range: t_range,
        induction: Induction::Iter,
        phi_expr: SExpr::unknown(),
        phi_range: ScalarRange::full(),
        it_range,
        guard_instr: Some(g.index),
        lower_suspect: true, // guard-Match arm costs are summed
    })
}

/// Analyzes a container-drain guard (`while let Some(x) = q.pop_*()`).
///
/// Each iteration removes at least one element through the guard pop,
/// so the trip count is bounded by the container's length *at loop
/// entry* — but only while the body cannot put elements back. A body
/// that pushes/inserts into the same container (or hands `&mut` to
/// opaque code) can extend the run past the initial length, and no
/// static trip count exists; those loops take the unbounded path.
///
/// The bound prefers the tracked allocation's `len_ub_expr`/`len_expr`
/// (input-derived lengths stay correlated); untracked containers —
/// e.g. by-value parameters the aggregate domain does not seed — fall
/// back to a fresh symbolic `usize`, sound because any container length
/// is `≤ usize::MAX`.
fn analyze_drain_trip(
    g: &IterGuard,
    defs: &Rc<DefMaps>,
    state: &mut AbsState,
    function: &Function,
    body: &Block,
) -> Option<TripCount> {
    let dbg = std::env::var_os("AC_DEBUG_UNBOUNDED").is_some();
    let &recv = g.next_args.first()?;
    let Some(container_key) = referent_of_value(state, defs, &g.stores, recv, 0) else {
        if dbg {
            eprintln!("DRAIN_TRIP: referent_of_value failed recv={recv:?}");
        }
        return None;
    };

    // The container binding must not be overwritten or dropped in the
    // body (re-binding starts a fresh drain the entry length cannot
    // bound).
    let mut written = HashSet::new();
    let mut unknown_writes = false;
    scan_writes(state, defs, body, &mut written, &mut unknown_writes);
    let _ = unknown_writes;
    let container_skel = container_key.skeleton();
    if written.iter().any(|w| skeleton_aliases(w, &container_skel)) {
        if dbg {
            eprintln!("DRAIN_TRIP: container cell written");
        }
        return None;
    }

    // No call/opaque may pass `&mut` to the container cell: pushes,
    // inserts, and unknown callees can all re-add elements. The guard
    // pop itself is exempt — it is the modeled removal.
    let sensitive = HashSet::from([container_skel]);
    if body_calls_alias(state, defs, function, body, &sensitive) {
        if dbg {
            eprintln!("DRAIN_TRIP: body calls may alias container cell");
        }
        return None;
    }

    let len_expr = drain_len_ub_expr(state, &container_key)?;
    let t_expr = SExpr::NonNeg(Box::new(len_expr)).simplify();
    let t_range = range_of_expr(state, &t_expr);
    let it_range = ScalarRange::between(Some(0), t_range.hi.and_then(|h| h.checked_sub(1)));

    Some(TripCount {
        expr: t_expr,
        range: t_range,
        induction: Induction::Iter,
        phi_expr: SExpr::unknown(),
        phi_range: ScalarRange::full(),
        it_range,
        guard_instr: Some(g.index),
        lower_suspect: true, // guard-Match arm costs are summed
    })
}

/// The may-upper-bound length of the container held at `key`: the
/// tracked allocation's `len_ub_expr`/`len_expr` when evaluable, a
/// fresh variable over the tracked length interval when only the
/// interval survived, or a fresh `usize` variable for untracked
/// containers (any `Vec`/`VecDeque` length is `≤ usize::MAX`).
/// `None` when the tracked length has no finite upper bound.
fn drain_len_ub_expr(state: &mut AbsState, key: &PlaceKey) -> Option<SExpr> {
    let mut k = key.clone();
    for _ in 0..4 {
        match state.cell(&k) {
            Some(AbsValue::Aggregate(id)) => {
                let (len_expr, len_ub_expr, range) = {
                    let info = state.allocs.get(&id)?;
                    (
                        info.len_expr.clone(),
                        info.len_ub_expr.clone(),
                        info.len.clone(),
                    )
                };
                let evaluable = |e: &SExpr| {
                    !e.contains_unknown() && e.eval_interval(&state.var_ranges).hi.is_some()
                };
                if evaluable(&len_ub_expr) {
                    return Some(len_ub_expr);
                }
                if evaluable(&len_expr) {
                    return Some(len_expr);
                }
                range.hi?;
                let name = state.fresh_sym_var(range);
                // The fallback variable still derives from the tracked
                // length expressions — record their parameter deps so
                // summary substitution keeps real provenance.
                let deps: std::collections::BTreeSet<usize> = state
                    .expr_arg_deps(&len_ub_expr)
                    .into_iter()
                    .chain(state.expr_arg_deps(&len_expr))
                    .collect();
                if !deps.is_empty() {
                    state.var_arg_deps.insert(name.clone(), deps);
                }
                return Some(SExpr::var(name));
            }
            Some(AbsValue::Ref(t)) => match state.resolve_place(&t) {
                crate::state::PlaceTarget::Cell(nk) => k = nk,
                _ => return None,
            },
            _ => break,
        }
    }
    // Untracked container (e.g. a by-value parameter): the entry
    // length is an arbitrary `usize`.
    let range = ScalarRange::of_type(ac_frontend::IntTy::Usize);
    let name = state.fresh_sym_var(range);
    Some(SExpr::var(name))
}

/// `(expr, sources)` for an [`OperandOrigin`].
fn origin_expr_sources(
    state: &AbsState,
    origin: &OperandOrigin,
) -> Option<(SExpr, HashSet<PlaceKey>)> {
    match origin {
        OperandOrigin::Cell(key) => match state.cell(key) {
            Some(AbsValue::Scalar { expr, .. }) if !expr.is_unknown() => {
                let mut sources = HashSet::new();
                sources.insert(key.skeleton());
                Some((expr, sources))
            }
            _ => None,
        },
        OperandOrigin::Expr { expr, sources } => Some((expr.clone(), sources.clone())),
    }
}

/// Whether any skeleton in `sources` may alias a written skeleton.
fn sources_hit_written(sources: &HashSet<PlaceKey>, written: &HashSet<PlaceKey>) -> bool {
    sources
        .iter()
        .any(|s| written.iter().any(|w| skeleton_aliases(w, s)))
}

/// Resolves a guard operand value to a cell or a computed expression,
/// chasing `Read`s through the prefix `stores` map.
fn operand_origin(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &HashMap<PlaceKey, ValueId>,
    value: ValueId,
    depth: u32,
) -> Option<OperandOrigin> {
    const MAX: u32 = 24;
    if depth >= MAX {
        return None;
    }
    match defs.get(value) {
        Some(Def::Read { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
                return match state.resolve_place(&key) {
                    crate::state::PlaceTarget::Cell(k) => Some(OperandOrigin::Cell(k)),
                    _ => None,
                };
            }
            if let Some(&src) = stores.get(&key) {
                return operand_origin(state, defs, stores, src, depth + 1);
            }
            // A field-projection into a prefix-stored cell observes part
            // of a stored aggregate — not a plain loop variable.
            if prefix_in_stores(stores, &key) {
                return None;
            }
            Some(OperandOrigin::Cell(key))
        }
        Some(
            Def::Ref { .. }
            | Def::Call { .. }
            | Def::Phi { .. }
            | Def::Aggregate { .. }
            | Def::Project { .. },
        ) => None,
        Some(Def::Opaque { .. }) => len_call_expr(state, defs, stores, value)
            .map(|(expr, sources)| OperandOrigin::Expr { expr, sources }),
        Some(_) => expr_sources(state, defs, stores, value, 0)
            .map(|(expr, sources)| OperandOrigin::Expr { expr, sources }),
        None => {
            let expr = expr_of(state, defs, value, 0);
            if expr.is_unknown() {
                None
            } else {
                Some(OperandOrigin::Expr {
                    expr,
                    sources: HashSet::new(),
                })
            }
        }
    }
}

/// Builds an [`SExpr`] plus the set of cell skeletons read, for the
/// arithmetic fragment (`Const`, `Neg`, `Add`/`Sub`/`Mul`, `Read`).
/// Anything else — casts, calls, aggregates, comparisons — is
/// rejected: a wrong expr here would be unsound.
fn expr_sources(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &HashMap<PlaceKey, ValueId>,
    value: ValueId,
    depth: u32,
) -> Option<(SExpr, HashSet<PlaceKey>)> {
    const MAX: u32 = 24;
    if depth >= MAX {
        return None;
    }
    match defs.get(value) {
        Some(Def::Const(_)) => Some((expr_of(state, defs, value, 0), HashSet::new())),
        Some(Def::Unary {
            op: UnaryOp::Neg,
            operand,
            ..
        }) => {
            let (e, sources) = expr_sources(state, defs, stores, *operand, depth + 1)?;
            Some((negate_expr(&e), sources))
        }
        Some(Def::Binary {
            op: BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul,
            lhs,
            rhs,
            ..
        }) => {
            let (le, mut sources) = expr_sources(state, defs, stores, *lhs, depth + 1)?;
            let (re, rhs_sources) = expr_sources(state, defs, stores, *rhs, depth + 1)?;
            sources.extend(rhs_sources);
            let e = match defs.get(value) {
                Some(Def::Binary { op, .. }) => match op {
                    BinaryOp::Add => SExpr::Add(Box::new(le), Box::new(re)),
                    BinaryOp::Sub => SExpr::Sub(Box::new(le), Box::new(re)),
                    _ => SExpr::Mul(Box::new(le), Box::new(re)),
                },
                _ => unreachable!(),
            };
            Some((e, sources))
        }
        Some(Def::Read { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
                return None;
            }
            if let Some(&src) = stores.get(&key) {
                return expr_sources(state, defs, stores, src, depth + 1);
            }
            if prefix_in_stores(stores, &key) {
                return None;
            }
            let mut sources = HashSet::new();
            sources.insert(key.skeleton());
            let expr = match state.cell(&key) {
                Some(AbsValue::Scalar { expr, .. }) => expr,
                _ => SExpr::unknown(),
            };
            Some((expr, sources))
        }
        Some(Def::Opaque { .. }) => len_call_expr(state, defs, stores, value),
        Some(
            Def::Unary { .. }
            | Def::Binary { .. }
            | Def::Cast { .. }
            | Def::Aggregate { .. }
            | Def::Project { .. }
            | Def::Phi { .. }
            | Def::Ref { .. }
            | Def::Call { .. },
        ) => None,
        None => {
            let expr = expr_of(state, defs, value, 0);
            if expr.is_unknown() {
                None
            } else {
                Some((expr, HashSet::new()))
            }
        }
    }
}

/// `xs.len()` as a symbolic expr `slen_{value}` — the same name
/// [`crate::library::slice_len_value`] produces at execution time —
/// plus the skeletons of cells whose rewrite could change the
/// result. `None` for unrecognized paths or unresolvable receivers:
/// a wrong invariance assumption here would be unsound.
fn len_call_expr(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &HashMap<PlaceKey, ValueId>,
    value: ValueId,
) -> Option<(SExpr, HashSet<PlaceKey>)> {
    let Some(Def::Opaque {
        call: Some((path, args)),
        ..
    }) = defs.get(value)
    else {
        return None;
    };
    if !crate::library::is_slice_len_path(path) {
        return None;
    }
    let mut sources = HashSet::new();
    if let Some(&recv) = args.first() {
        sources = len_receiver_sources(state, defs, stores, recv, 0)?;
    }
    Some((SExpr::var(format!("slen_{}", value.0)), sources))
}

/// Cell skeletons a slice-`len` receiver depends on: rewriting any of
/// them (reassigning the binding, re-slicing) can change the length.
/// Resolves `Read`/`Ref` chains through `stores`; the referent place
/// is cut at the first `Deref` — the length lives in the binding
/// cell, not in the pointee.
fn len_receiver_sources(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &HashMap<PlaceKey, ValueId>,
    value: ValueId,
    depth: u32,
) -> Option<HashSet<PlaceKey>> {
    const MAX: u32 = 24;
    if depth >= MAX {
        return None;
    }
    match defs.get(value) {
        Some(Def::Read { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            if let Some(&src) = stores.get(&key) {
                return len_receiver_sources(state, defs, stores, src, depth + 1);
            }
            if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
                return match state.resolve_place(&key) {
                    crate::state::PlaceTarget::Cell(k) => Some(HashSet::from([k.skeleton()])),
                    _ => None,
                };
            }
            Some(HashSet::from([key.skeleton()]))
        }
        Some(Def::Ref { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            let cut = key
                .path
                .iter()
                .position(|p| matches!(p, PlaceProj::Deref))
                .unwrap_or(key.path.len());
            let prefix = PlaceKey {
                root: key.root,
                path: key.path[..cut].to_vec(),
            };
            Some(HashSet::from([prefix.skeleton()]))
        }
        Some(Def::Cast { operand, .. }) => {
            len_receiver_sources(state, defs, stores, *operand, depth + 1)
        }
        Some(Def::Phi { inputs }) => {
            let mut sources = HashSet::new();
            for (v, _) in inputs {
                sources.extend(len_receiver_sources(state, defs, stores, *v, depth + 1)?);
            }
            Some(sources)
        }
        _ => None,
    }
}

/// Whether a proper prefix of `key`'s projection path is in `stores`
/// (i.e. the read observes part of a stored aggregate).
fn prefix_in_stores(stores: &HashMap<PlaceKey, ValueId>, key: &PlaceKey) -> bool {
    (1..key.path.len()).any(|cut| {
        stores.contains_key(&PlaceKey {
            root: key.root,
            path: key.path[..cut].to_vec(),
        })
    })
}

/// A store to the induction cell found by [`collect_stores`].
struct IndStore {
    /// Stores visible at the store point (prefix + arm-prefix).
    region: HashMap<PlaceKey, ValueId>,
    /// The stored value id.
    value: ValueId,
    /// The store sits inside a nested loop.
    nested: bool,
}

/// Collects every `Store` whose place may alias `ind_skel`, recording
/// the store-value and the region stores visible at that point.
/// `seen` is threaded through the block in execution order; branches
/// merge conservatively (a cell written on only one arm is dropped —
/// its content is then unknown to the chase).
#[allow(clippy::too_many_arguments)]
fn collect_stores(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    block: &Block,
    seen: &mut HashMap<PlaceKey, ValueId>,
    ind_skel: &PlaceKey,
    out: &mut Vec<IndStore>,
    nested: bool,
    bad: &mut bool,
) {
    for instr in &block.instrs {
        match &instr.kind {
            InstrKind::Store { place, value } => {
                let key = place_key_full(state, defs, place);
                if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
                    // A store through a reference: resolve statically.
                    match state.resolve_place(&key) {
                        crate::state::PlaceTarget::Cell(k)
                            if skeleton_aliases(&k.skeleton(), ind_skel) =>
                        {
                            *bad = true;
                        }
                        crate::state::PlaceTarget::Unknown => *bad = true,
                        _ => {}
                    }
                    // Do not key deref stores into `seen`.
                } else {
                    if skeleton_aliases(&key.skeleton(), ind_skel) {
                        out.push(IndStore {
                            region: seen.clone(),
                            value: *value,
                            nested,
                        });
                    }
                    seen.insert(key, *value);
                }
            }
            InstrKind::Drop { place } => {
                let key = place_key_full(state, defs, place);
                if skeleton_aliases(&key.skeleton(), ind_skel) {
                    *bad = true;
                }
                seen.remove(&key);
            }
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                let mut then_seen = seen.clone();
                collect_stores(
                    state,
                    defs,
                    then_block,
                    &mut then_seen,
                    ind_skel,
                    out,
                    nested,
                    bad,
                );
                let else_seen = else_block.as_ref().map(|b| {
                    let mut s = seen.clone();
                    collect_stores(state, defs, b, &mut s, ind_skel, out, nested, bad);
                    s
                });
                merge_seen(seen, &[then_seen], else_seen.as_ref());
            }
            InstrKind::Match { arms, .. } => {
                let mut arm_seens = Vec::with_capacity(arms.len());
                for arm in arms {
                    let mut s = seen.clone();
                    collect_stores(state, defs, &arm.body, &mut s, ind_skel, out, nested, bad);
                    arm_seens.push(s);
                }
                merge_seen(seen, &arm_seens, None);
            }
            InstrKind::Loop { body: inner, .. } => {
                let mut inner_seen = seen.clone();
                collect_stores(
                    state,
                    defs,
                    inner,
                    &mut inner_seen,
                    ind_skel,
                    out,
                    true,
                    bad,
                );
            }
            _ => {}
        }
    }
}

/// After a branch, drop from `seen` every key any arm may have
/// overwritten — the post-branch content is then unknown to the chase
/// (conservative: falls back to the pre-loop cell).
fn merge_seen(
    seen: &mut HashMap<PlaceKey, ValueId>,
    arm_seens: &[HashMap<PlaceKey, ValueId>],
    else_seen: Option<&HashMap<PlaceKey, ValueId>>,
) {
    let mut drop = HashSet::new();
    for arm in arm_seens.iter().chain(else_seen) {
        for (k, v) in arm {
            if seen.get(k) != Some(v) {
                drop.insert(k.clone());
            }
        }
    }
    for k in drop {
        seen.remove(&k);
    }
}

/// Analyzes a stored value as `ind ← ind ± step`, returning the signed
/// delta expr and the step's cell sources. Handles direct `Binary`
/// updates, spills through `Read`/`Store`, and
/// `core::intrinsics::*_with_overflow` tuples (`(value, flag)` — only
/// element `.0` is the wrapped result).
fn update_value(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    region: &HashMap<PlaceKey, ValueId>,
    value: ValueId,
    ind_key: &PlaceKey,
    depth: u32,
) -> Option<(SExpr, HashSet<PlaceKey>)> {
    const MAX: u32 = 24;
    if depth >= MAX {
        return None;
    }
    match defs.get(value) {
        Some(Def::Read { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
                return None;
            }
            if let Some(&src) = region.get(&key) {
                return update_value(state, defs, region, src, ind_key, depth + 1);
            }
            // `Read {tuple_cell.Field(0)}` of a stored `*_with_overflow`
            // result: element 0 is the wrapped value.
            if let Some((prefix, field)) = split_trailing_field(&key) {
                if let Some(&src) = region.get(&prefix) {
                    return with_overflow_update(
                        state,
                        defs,
                        region,
                        src,
                        field,
                        ind_key,
                        depth + 1,
                    );
                }
            }
            None
        }
        Some(Def::Binary {
            op: BinaryOp::Add,
            lhs,
            rhs,
            ..
        }) => try_update_operands(state, defs, region, *lhs, *rhs, false, ind_key, depth).or_else(
            || try_update_operands(state, defs, region, *rhs, *lhs, false, ind_key, depth),
        ),
        Some(Def::Binary {
            op: BinaryOp::Sub,
            lhs,
            rhs,
            ..
        }) => try_update_operands(state, defs, region, *lhs, *rhs, true, ind_key, depth),
        Some(Def::Opaque {
            call: Some((path, args)),
            ..
        }) if is_with_overflow_path(path) => {
            overflow_update_args(state, defs, region, path, args, ind_key, depth)
        }
        Some(Def::Cast { operand, .. }) => {
            update_value(state, defs, region, *operand, ind_key, depth + 1)
        }
        _ => None,
    }
}

/// `ind_v ← ind ± step_v`: `ind_v` must resolve to the induction cell,
/// `step_v` to an invariant expr. `negate` marks `i ← i - step`.
#[allow(clippy::too_many_arguments)]
fn try_update_operands(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    region: &HashMap<PlaceKey, ValueId>,
    ind_v: ValueId,
    step_v: ValueId,
    negate: bool,
    ind_key: &PlaceKey,
    depth: u32,
) -> Option<(SExpr, HashSet<PlaceKey>)> {
    let origin = operand_origin(state, defs, region, ind_v, depth)?;
    let OperandOrigin::Cell(k) = origin else {
        return None;
    };
    if !skeleton_aliases(&k.skeleton(), &ind_key.skeleton()) {
        return None;
    }
    let (expr, sources) = expr_sources(state, defs, region, step_v, 0)?;
    if expr.is_unknown() {
        return None;
    }
    let delta = if negate { negate_expr(&expr) } else { expr };
    Some((delta, sources))
}

/// `(wrapped, flag)` tuple element `field` of stored value `src` —
/// only element 0 carries the arithmetic result.
fn with_overflow_update(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    region: &HashMap<PlaceKey, ValueId>,
    src: ValueId,
    field: u32,
    ind_key: &PlaceKey,
    depth: u32,
) -> Option<(SExpr, HashSet<PlaceKey>)> {
    if field != 0 {
        return None;
    }
    let Some(Def::Opaque {
        call: Some((path, args)),
        ..
    }) = defs.get(src)
    else {
        return None;
    };
    if !is_with_overflow_path(path) {
        return None;
    }
    overflow_update_args(state, defs, region, path, args, ind_key, depth)
}

/// `add/sub_with_overflow(a, b)` as an induction update: one operand
/// must be the induction cell, the other the step.
fn overflow_update_args(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    region: &HashMap<PlaceKey, ValueId>,
    path: &str,
    args: &[ValueId],
    ind_key: &PlaceKey,
    depth: u32,
) -> Option<(SExpr, HashSet<PlaceKey>)> {
    let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
        return None;
    };
    if path.ends_with("add_with_overflow") {
        try_update_operands(state, defs, region, a, b, false, ind_key, depth)
            .or_else(|| try_update_operands(state, defs, region, b, a, false, ind_key, depth))
    } else if path.ends_with("sub_with_overflow") {
        try_update_operands(state, defs, region, a, b, true, ind_key, depth)
    } else {
        // `mul_with_overflow` is not affine in the step.
        None
    }
}

/// Splits a trailing `Field(i)` projection off a [`PlaceKey`].
fn split_trailing_field(key: &PlaceKey) -> Option<(PlaceKey, u32)> {
    let (last, prefix) = key.path.split_last()?;
    let PlaceProj::Field(i) = last else {
        return None;
    };
    Some((
        PlaceKey {
            root: key.root,
            path: prefix.to_vec(),
        },
        *i,
    ))
}

/// Outcome of a bypass scan over a straight-line/branched region.
#[derive(Default, Clone, Copy)]
struct BypassScan {
    /// An uncovered path reaches our loop's back edge.
    bypass: bool,
    /// An uncovered path reaches this block's end (continues to the
    /// caller — for the top-level continue arm that *is* the back
    /// edge).
    end_open: bool,
}

/// Whether every path through the loop's continue region executes the
/// induction store before reaching the back edge. Scans each continue
/// arm plus the body's tail after the guard instruction; a `continue`
/// to this loop (or a fall-through) ahead of the store means the
/// increment can be skipped → the trip count would be unsound.
fn cell_bypass_exists(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    body: &Block,
    g: &CellGuard,
    ind_key: &PlaceKey,
    label: Option<Label>,
) -> bool {
    let ind_skel = ind_key.skeleton();
    let tail = &body.instrs[g.index + 1..];
    let mut regions: Vec<&[Instr]> = Vec::new();
    match &g.arms {
        CellArms::Match(indices) => {
            let InstrKind::Match { arms, .. } = &body.instrs[g.index].kind else {
                return true;
            };
            for &i in indices {
                regions.push(&arms[i].body.instrs);
            }
        }
        CellArms::If { continue_then } => {
            let InstrKind::If {
                then_block,
                else_block,
                ..
            } = &body.instrs[g.index].kind
            else {
                return true;
            };
            if *continue_then {
                regions.push(&then_block.instrs);
            } else if let Some(b) = else_block {
                regions.push(&b.instrs);
            } else {
                // No else block: the continue path is the fall-through —
                // only the tail remains.
                regions.push(&[]);
            }
        }
    }
    for region in regions {
        let s = scan_bypass(state, defs, region, &ind_skel, label, true, 0);
        if s.bypass {
            return true;
        }
        if s.end_open {
            // Uncovered path continues into the body tail.
            let t = scan_bypass(state, defs, tail, &ind_skel, label, true, 0);
            if t.bypass || t.end_open {
                return true;
            }
        }
    }
    false
}

/// Scans `instrs` for a path reaching our loop's back edge without an
/// induction-cell store. `is_ours` tracks whether the innermost
/// enclosing loop at this level is *our* loop (a `continue`/`break`
/// with no label binds to it); recursing into a nested `Loop` clears
/// it. `end_open` reports uncovered paths reaching the block end.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn scan_bypass(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    instrs: &[Instr],
    ind_skel: &PlaceKey,
    our_label: Option<Label>,
    is_ours: bool,
    depth: u32,
) -> BypassScan {
    const MAX_DEPTH: u32 = 32;
    if depth >= MAX_DEPTH {
        return BypassScan {
            bypass: true,
            end_open: true,
        };
    }
    let mut out = BypassScan::default();
    // Whether an uncovered path is still live on the main sequence.
    let mut alive = true;
    for instr in instrs {
        if !alive {
            break;
        }
        match &instr.kind {
            InstrKind::Store { place, .. } => {
                if store_hits_ind(state, defs, place, ind_skel) {
                    alive = false; // this path is now covered
                }
            }
            InstrKind::Drop { .. }
            | InstrKind::Const { .. }
            | InstrKind::Unary { .. }
            | InstrKind::Binary { .. }
            | InstrKind::Cast { .. }
            | InstrKind::Aggregate { .. }
            | InstrKind::Project { .. }
            | InstrKind::Read { .. }
            | InstrKind::Ref { .. }
            | InstrKind::Phi { .. } => {}
            InstrKind::Opaque { op } => {
                if opaque_diverges(op) {
                    alive = false;
                }
            }
            InstrKind::Call { target, .. } => {
                if call_diverges(target) {
                    alive = false;
                }
            }
            // Break/return/abort leave the loop or the function — the
            // path cannot reach our back edge, so it is not a bypass.
            InstrKind::Break { .. } | InstrKind::Return { .. } | InstrKind::Abort { .. } => {
                alive = false;
            }
            InstrKind::Continue { target } => {
                if continue_is_backedge(*target, our_label, is_ours) {
                    out.bypass = true;
                }
                alive = false;
            }
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                let t = scan_bypass(
                    state,
                    defs,
                    &then_block.instrs,
                    ind_skel,
                    our_label,
                    is_ours,
                    depth + 1,
                );
                let e = else_block.as_ref().map_or(
                    BypassScan {
                        bypass: false,
                        end_open: true,
                    },
                    |b| {
                        scan_bypass(
                            state,
                            defs,
                            &b.instrs,
                            ind_skel,
                            our_label,
                            is_ours,
                            depth + 1,
                        )
                    },
                );
                out.bypass |= t.bypass || e.bypass;
                alive = t.end_open || e.end_open;
            }
            InstrKind::Match { arms, .. } => {
                let mut any_open = arms.is_empty();
                for arm in arms {
                    let s = scan_bypass(
                        state,
                        defs,
                        &arm.body.instrs,
                        ind_skel,
                        our_label,
                        is_ours,
                        depth + 1,
                    );
                    out.bypass |= s.bypass;
                    any_open |= s.end_open;
                }
                alive = any_open;
            }
            InstrKind::Loop {
                label: _inner,
                body: inner,
                ..
            } => {
                // A nested loop: `continue`/`break` without a label
                // bind to it, so `is_ours` becomes false; explicit
                // labels still reach our loop. The loop may itself
                // diverge — `may_diverge` covers cost; for the bypass
                // check we treat completion as continuing uncovered.
                let s = scan_bypass(
                    state,
                    defs,
                    &inner.instrs,
                    ind_skel,
                    our_label,
                    false,
                    depth + 1,
                );
                out.bypass |= s.bypass;
                // `alive` unchanged: after the inner loop the outer
                // path continues (still uncovered if it was).
            }
        }
    }
    if alive {
        out.end_open = true;
    }
    out
}

/// Whether `place`'s store may hit the induction skeleton.
fn store_hits_ind(
    state: &AbsState,
    defs: &DefMaps,
    place: &ac_frontend::Place,
    ind_skel: &PlaceKey,
) -> bool {
    let key = place_key_full(state, defs, place);
    if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
        return match state.resolve_place(&key) {
            crate::state::PlaceTarget::Cell(k) => skeleton_aliases(&k.skeleton(), ind_skel),
            _ => false, // unresolvable → cannot prove coverage → stays uncovered
        };
    }
    skeleton_aliases(&key.skeleton(), ind_skel)
}

/// Whether a `continue` targets our loop's back edge.
fn continue_is_backedge(target: Option<Label>, our: Option<Label>, is_ours: bool) -> bool {
    match target {
        None => is_ours,
        Some(l) => our == Some(l),
    }
}

/// Whether an opaque op is a statically diverging call.
fn opaque_diverges(op: &ac_frontend::OpaqueOp) -> bool {
    let Some(call) = &op.call else {
        return false;
    };
    let ac_frontend::CallTarget::External { path, .. } = &call.target else {
        return false;
    };
    crate::library::classify(path) == Some(crate::library::SimpleCall::Diverging)
}

/// Whether a `Call` target is a statically diverging external.
fn call_diverges(target: &ac_frontend::CallTarget) -> bool {
    match target {
        ac_frontend::CallTarget::External { path, .. } => {
            crate::library::classify(path) == Some(crate::library::SimpleCall::Diverging)
        }
        _ => false,
    }
}

/// Whether a match/if arm unconditionally diverges (last instruction
/// is `abort`/`return` or a diverging call) — used to exclude exit
/// arms from the continue-arm set.
fn arm_diverges(block: &Block) -> bool {
    for instr in block.instrs.iter().rev() {
        match &instr.kind {
            InstrKind::Phi { .. } => {}
            InstrKind::Abort { .. } | InstrKind::Return { .. } => return true,
            InstrKind::Opaque { op } => return opaque_diverges(op),
            InstrKind::Call { target, .. } => return call_diverges(target),
            _ => return false,
        }
    }
    false
}

/// Resolves a reference-typed value to the place it refers to,
/// chasing `Read`/`Ref` defs, prefix `stores`, and `Deref`
/// projections. Returns `None` when the target is not statically
/// known.
fn referent_of_value(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &HashMap<PlaceKey, ValueId>,
    value: ValueId,
    depth: u32,
) -> Option<PlaceKey> {
    const MAX: u32 = 24;
    if depth >= MAX {
        return None;
    }
    match defs.get(value) {
        Some(Def::Read { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            if let Some(&src) = stores.get(&key) {
                return referent_of_value(state, defs, stores, src, depth + 1);
            }
            // The read yields the cell's content: only a tracked `Ref`
            // continues the chase.
            match state.cell(&key) {
                Some(AbsValue::Ref(t)) => chase_place_key(state, defs, stores, t, depth + 1),
                _ => None,
            }
        }
        Some(Def::Ref { place }) => chase_place_key(
            state,
            defs,
            stores,
            PlaceKey::of(place, &|v| const_index(state, defs, v)),
            depth + 1,
        ),
        Some(Def::Cast { operand, .. }) => {
            referent_of_value(state, defs, stores, *operand, depth + 1)
        }
        Some(Def::Phi { inputs }) => {
            // May-analysis: every input must resolve to the *same*
            // place, otherwise the referent is ambiguous.
            let mut found: Option<PlaceKey> = None;
            for (v, _) in inputs {
                let k = referent_of_value(state, defs, stores, *v, depth + 1)?;
                match &found {
                    Some(f) if *f != k => return None,
                    Some(_) => {}
                    None => found = Some(k),
                }
            }
            found
        }
        _ => None,
    }
}

/// Resolves `Deref` projections in `key` through stored/known
/// references, returning the final cell [`PlaceKey`].
fn chase_place_key(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &HashMap<PlaceKey, ValueId>,
    key: PlaceKey,
    depth: u32,
) -> Option<PlaceKey> {
    const MAX: u32 = 12;
    if depth >= MAX {
        return None;
    }
    let Some(d) = key.path.iter().position(|p| matches!(p, PlaceProj::Deref)) else {
        return Some(key);
    };
    let prefix = PlaceKey {
        root: key.root,
        path: key.path[..d].to_vec(),
    };
    let rest = &key.path[d + 1..];
    let target = if let Some(&src) = stores.get(&prefix) {
        referent_of_value(state, defs, stores, src, depth + 1)?
    } else {
        match state.cell(&prefix) {
            Some(AbsValue::Ref(t)) => t,
            _ => return None,
        }
    };
    let mut path = target.path.clone();
    path.extend_from_slice(rest);
    chase_place_key(
        state,
        defs,
        stores,
        PlaceKey {
            root: target.root,
            path,
        },
        depth + 1,
    )
}

/// The `(current, end)` of an [`AbsValue::IterRange`] held at `key`,
/// chasing one level of reference indirection.
fn iter_range_of(state: &AbsState, key: &PlaceKey) -> Option<(SExpr, SExpr)> {
    let mut k = key.clone();
    for _ in 0..4 {
        match state.cell(&k) {
            Some(AbsValue::IterRange { current, end }) => return Some((current, end)),
            Some(AbsValue::Ref(t)) => match state.resolve_place(&t) {
                crate::state::PlaceTarget::Cell(nk) => k = nk,
                _ => return None,
            },
            _ => return None,
        }
    }
    None
}

/// Whether any `Call`/`Opaque` in `body` passes a mutable reference
/// that may alias a `sensitive` skeleton. Iterator/overflow intrinsics
/// are exempt — their effects are modeled (the iterator advance *is*
/// the induction; overflow args are integers).
///
/// Reference arguments are resolved through a store environment
/// threaded through the scan ([`AliasStores`]): temporaries written
/// inside the body resolve to their `Ref` producers, while cells
/// whose content is not a single known value (branch merges, nested
/// loops, drops) are *tainted* and make dependent resolutions
/// conservative.
fn body_calls_alias(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    function: &Function,
    body: &Block,
    sensitive: &HashSet<PlaceKey>,
) -> bool {
    let mut stores = AliasStores::default();
    let mut written = HashSet::new();
    alias_scan(
        state,
        defs,
        function,
        body,
        sensitive,
        &mut stores,
        &mut written,
        0,
    )
}

/// Store environment for [`body_calls_alias`]: `map` holds the last
/// `Store` per cell along the current path; `tainted` holds skeletons
/// of cells whose content is a join (branch merge, nested loop, drop)
/// rather than a single known value; `wild` records a store through
/// `Deref`, which may write any cell.
#[derive(Clone, Default)]
struct AliasStores {
    map: HashMap<PlaceKey, ValueId>,
    tainted: HashSet<PlaceKey>,
    wild: bool,
}

/// Maximum recursion depth for [`alias_scan`].
const ALIAS_MAX_DEPTH: u32 = 24;

/// Scans `block` for calls whose `&mut` arguments may alias
/// `sensitive`, threading `stores` in execution order. `written`
/// collects every cell key stored/dropped inside this scan (at any
/// depth) so an enclosing loop can taint them — their content varies
/// per iteration.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn alias_scan(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    function: &Function,
    block: &Block,
    sensitive: &HashSet<PlaceKey>,
    stores: &mut AliasStores,
    written: &mut HashSet<PlaceKey>,
    depth: u32,
) -> bool {
    if depth >= ALIAS_MAX_DEPTH || stores.wild {
        return true;
    }
    for instr in &block.instrs {
        match &instr.kind {
            InstrKind::Store { place, value } => {
                let key = place_key_full(state, defs, place);
                written.insert(key.clone());
                if key.path.iter().any(|p| matches!(p, PlaceProj::Deref)) {
                    // A store through a reference: resolve the deref
                    // chain to a concrete target when possible. Only an
                    // unresolvable referent wildcards every cell.
                    match chase_place_ctx(state, defs, stores, key.clone(), 0) {
                        RefOutcome::Place(target) => {
                            written.insert(target.clone());
                            if sensitive
                                .iter()
                                .any(|s| skeleton_aliases(s, &target.skeleton()))
                            {
                                return true;
                            }
                            stores.tainted.remove(&target.skeleton());
                            stores.map.insert(target, *value);
                        }
                        // Member-namespace writes cannot reach a cell.
                        RefOutcome::Member => {}
                        RefOutcome::Ambiguous => {
                            if std::env::var_os("AC_DEBUG_ALIAS").is_some() {
                                eprintln!("ALIAS_DEREF_STORE key={key:?}");
                            }
                            stores.wild = true;
                            return true;
                        }
                    }
                    continue;
                }
                stores.tainted.remove(&key.skeleton());
                stores.map.insert(key, *value);
            }
            InstrKind::Drop { place } => {
                let key = place_key_full(state, defs, place);
                written.insert(key.clone());
                stores.map.remove(&key);
                stores.tainted.insert(key.skeleton());
            }
            InstrKind::Call { target, args } => {
                if crate::library::external_path(target).is_some_and(is_modeled_external_path) {
                    continue;
                }
                if args_alias(state, defs, function, args, sensitive, stores) {
                    return true;
                }
            }
            InstrKind::Opaque { op } => {
                if let Some(call) = &op.call {
                    if let ac_frontend::CallTarget::External { path, .. } = &call.target {
                        if is_modeled_external_path(path) {
                            continue;
                        }
                    }
                    if args_alias(state, defs, function, &call.args, sensitive, stores) {
                        return true;
                    }
                }
            }
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                let pre_st = stores.clone();
                let mut then_st = pre_st.clone();
                let hit_then = alias_scan(
                    state,
                    defs,
                    function,
                    then_block,
                    sensitive,
                    &mut then_st,
                    written,
                    depth + 1,
                );
                // Without an `else` block the fallthrough keeps the
                // pre-branch state — it is a merge arm like any other.
                let else_st = else_block.as_ref().map(|b| {
                    let mut s = pre_st.clone();
                    let hit = alias_scan(
                        state,
                        defs,
                        function,
                        b,
                        sensitive,
                        &mut s,
                        written,
                        depth + 1,
                    );
                    (s, hit)
                });
                let arms: Vec<&AliasStores> = match &else_st {
                    Some((s, _)) => vec![&then_st, s],
                    None => vec![&then_st, &pre_st],
                };
                let mut merged = AliasStores::default();
                merge_many(&mut merged, &arms, &pre_st);
                *stores = merged;
                if hit_then || else_st.is_some_and(|(_, hit)| hit) {
                    return true;
                }
            }
            InstrKind::Match { arms, .. } => {
                let pre_st = stores.clone();
                let mut arm_states = Vec::with_capacity(arms.len());
                let mut hit = false;
                for arm in arms {
                    let mut s = pre_st.clone();
                    hit |= alias_scan(
                        state,
                        defs,
                        function,
                        &arm.body,
                        sensitive,
                        &mut s,
                        written,
                        depth + 1,
                    );
                    arm_states.push(s);
                }
                let arm_refs: Vec<&AliasStores> = arm_states.iter().collect();
                let mut merged = AliasStores::default();
                merge_many(&mut merged, &arm_refs, &pre_st);
                *stores = merged;
                if hit {
                    return true;
                }
            }
            InstrKind::Loop { body: inner, .. } => {
                // Cells written inside a nested loop have
                // iteration-varying content: their single stored
                // `ValueId` is not a sound post-loop referent, so they
                // are tainted rather than merged.
                let mut inner_st = stores.clone();
                let mut inner_written = HashSet::new();
                if alias_scan(
                    state,
                    defs,
                    function,
                    inner,
                    sensitive,
                    &mut inner_st,
                    &mut inner_written,
                    depth + 1,
                ) {
                    return true;
                }
                written.extend(inner_written.iter().cloned());
                for k in &inner_written {
                    stores.map.remove(k);
                    stores.tainted.insert(k.skeleton());
                }
                stores.tainted.extend(inner_st.tainted.iter().cloned());
            }
            _ => {}
        }
    }
    false
}

/// Intersect-style merge of `arms` (post-branch states) plus `pre`
/// (the pre-branch state, used to enumerate candidate keys) into
/// `out`. A key survives only when every arm maps it to the same
/// `ValueId`; keys an arm dropped or never had, and keys arms
/// disagree on, become tainted.
fn merge_many(out: &mut AliasStores, arms: &[&AliasStores], pre: &AliasStores) {
    let mut candidates: HashSet<PlaceKey> = pre.map.keys().cloned().collect();
    for arm in arms {
        candidates.extend(arm.map.keys().cloned());
    }
    let mut kept = HashMap::new();
    let mut tainted = HashSet::new();
    for k in candidates {
        let v = arms.first().and_then(|a| a.map.get(&k));
        if let Some(v) = v {
            if arms.iter().all(|a| a.map.get(&k) == Some(v)) {
                kept.insert(k, *v);
                continue;
            }
        }
        tainted.insert(k.skeleton());
    }
    // Union of arm taints persists; `wild` propagates.
    for arm in arms {
        tainted.extend(arm.tainted.iter().cloned());
    }
    out.map = kept;
    out.tainted = tainted;
    out.wild = arms.iter().any(|a| a.wild) || out.wild;
}

/// Whether any of `args` may be a mutable reference aliasing a
/// sensitive cell, resolving through `stores`.
fn args_alias(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    function: &Function,
    args: &[ValueId],
    sensitive: &HashSet<PlaceKey>,
    stores: &AliasStores,
) -> bool {
    args.iter()
        .any(|&a| arg_may_alias_ctx(state, defs, function, a, sensitive, stores))
}

/// Outcome of resolving a value to the place it refers to.
enum RefOutcome {
    /// Statically known place.
    Place(PlaceKey),
    /// Referent is a member of a nested-container alloc — tracked in
    /// the alloc/member namespace, disjoint from every [`PlaceKey`]
    /// cell.
    Member,
    /// Unknown or ambiguous — treated as may-alias.
    Ambiguous,
}

/// Context-aware variant of [`referent_of_value`]: consults `stores`
/// (intra-body writes) and treats tainted cells as ambiguous instead
/// of falling back to stale pre-loop contents.
fn referent_ctx(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &AliasStores,
    value: ValueId,
    depth: u32,
) -> RefOutcome {
    const MAX: u32 = 24;
    if depth >= MAX || stores.wild {
        return RefOutcome::Ambiguous;
    }
    match defs.get(value) {
        Some(Def::Read { place }) => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            if stores.tainted.contains(&key.skeleton()) {
                return RefOutcome::Ambiguous;
            }
            if let Some(&src) = stores.map.get(&key) {
                return referent_ctx(state, defs, stores, src, depth + 1);
            }
            match state.cell(&key) {
                Some(AbsValue::Ref(t)) => {
                    chase_place_ctx(state, defs, stores, t.clone(), depth + 1)
                }
                Some(AbsValue::Member { .. }) => RefOutcome::Member,
                _ => RefOutcome::Ambiguous,
            }
        }
        Some(Def::Ref { place }) => chase_place_ctx(
            state,
            defs,
            stores,
            PlaceKey::of(place, &|v| const_index(state, defs, v)),
            depth + 1,
        ),
        Some(Def::Cast { operand, .. }) => referent_ctx(state, defs, stores, *operand, depth + 1),
        Some(Def::Opaque { call, .. }) => {
            // Calls returning a reference into a heap allocation
            // (container element access, `Box` contents, lock guards,
            // map-entry `&mut V`) produce referents in the alloc
            // namespace — disjoint from every [`PlaceKey`] cell.
            let index_outcome = call.as_ref().and_then(|(path, cargs)| {
                if opaque_heap_ref_member(path) {
                    return Some(RefOutcome::Member);
                }
                opaque_index_referent(state, defs, stores, path, cargs, depth)
            });
            index_outcome.unwrap_or_else(|| match state.values.get(&value) {
                Some(AbsValue::Member { .. }) => RefOutcome::Member,
                _ => RefOutcome::Ambiguous,
            })
        }
        Some(Def::Phi { inputs }) => {
            let mut found: Option<PlaceKey> = None;
            let mut member_seen = false;
            for (v, _) in inputs {
                match referent_ctx(state, defs, stores, *v, depth + 1) {
                    RefOutcome::Place(k) => {
                        if let Some(f) = &found {
                            if *f != k {
                                return RefOutcome::Ambiguous;
                            }
                        } else {
                            found = Some(k);
                        }
                    }
                    RefOutcome::Member => member_seen = true,
                    RefOutcome::Ambiguous => return RefOutcome::Ambiguous,
                }
            }
            match (found, member_seen) {
                (Some(k), false) => RefOutcome::Place(k),
                (None, true) if !inputs.is_empty() => RefOutcome::Member,
                _ => RefOutcome::Ambiguous,
            }
        }
        _ => RefOutcome::Ambiguous,
    }
}

/// Resolved referent inside [`chase_place_ctx`]: either a concrete
/// [`PlaceKey`] or the alloc-namespace [`RefOutcome::Member`] marker.
enum ChaseTarget {
    /// Concrete place.
    Place(PlaceKey),
    /// Member of a nested-container alloc.
    Member,
}

/// [`chase_place_key`] variant consulting `stores`/`tainted`.
fn chase_place_ctx(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &AliasStores,
    key: PlaceKey,
    depth: u32,
) -> RefOutcome {
    const MAX: u32 = 12;
    if depth >= MAX {
        return RefOutcome::Ambiguous;
    }
    let Some(d) = key.path.iter().position(|p| matches!(p, PlaceProj::Deref)) else {
        return RefOutcome::Place(key);
    };
    let prefix = PlaceKey {
        root: key.root,
        path: key.path[..d].to_vec(),
    };
    if stores.tainted.contains(&prefix.skeleton()) {
        if std::env::var_os("AC_DEBUG_ALIAS").is_some() {
            eprintln!("CHASE_TAINTED prefix={prefix:?}");
        }
        return RefOutcome::Ambiguous;
    }
    let target = if let Some(&src) = stores.map.get(&prefix) {
        match referent_ctx(state, defs, stores, src, depth + 1) {
            RefOutcome::Place(k) => ChaseTarget::Place(k),
            RefOutcome::Member => ChaseTarget::Member,
            RefOutcome::Ambiguous => {
                if std::env::var_os("AC_DEBUG_ALIAS").is_some() {
                    eprintln!(
                        "CHASE_MAPAMB prefix={prefix:?} src={src:?} def={:?}",
                        defs.get(src)
                    );
                }
                return RefOutcome::Ambiguous;
            }
        }
    } else {
        match state.cell(&prefix) {
            Some(AbsValue::Ref(t)) => ChaseTarget::Place(t.clone()),
            Some(AbsValue::Member { .. }) => ChaseTarget::Member,
            other => {
                if std::env::var_os("AC_DEBUG_ALIAS").is_some() {
                    eprintln!(
                        "CHASTE_FAIL prefix={prefix:?} cell={:?}",
                        other.map(|v| std::mem::discriminant(&v))
                    );
                }
                return RefOutcome::Ambiguous;
            }
        }
    };
    let rest = &key.path[d + 1..];
    let ChaseTarget::Place(target) = target else {
        // Member + pure Field/Index projections stays inside the
        // alloc namespace; a further `Deref` would leave it untracked.
        return if rest.iter().any(|p| matches!(p, PlaceProj::Deref)) {
            RefOutcome::Ambiguous
        } else {
            RefOutcome::Member
        };
    };
    let mut path = target.path.clone();
    path.extend_from_slice(rest);
    chase_place_ctx(
        state,
        defs,
        stores,
        PlaceKey {
            root: target.root,
            path,
        },
        depth + 1,
    )
}

/// Whether an opaque external call's result refers into a heap
/// allocation — the alloc namespace, disjoint from every
/// [`PlaceKey`] cell. Restricted to std/alloc paths whose contract
/// guarantees heap residence; arbitrary `&mut`-returning functions
/// may legitimately return references into place cells and stay
/// ambiguous.
fn opaque_heap_ref_member(path: &str) -> bool {
    let Some((container, method)) = path.rsplit_once("::") else {
        return false;
    };
    // `Box` constructors/leaks: contents live in the heap alloc.
    if container.starts_with("alloc::boxed") && (method.starts_with("new") || method == "leak") {
        return true;
    }
    // NOTE: `Mutex`/`RwLock` guards are deliberately absent — they
    // store `T` inline, so `deref_mut` yields a reference into a
    // place cell, not the heap.
    // Map/set entry `or_*` producers return `&mut V`/`&mut T` into the
    // container's heap storage (`std::collections::*`,
    // `alloc::collections::*`).
    if matches!(
        method,
        "or_insert" | "or_insert_with" | "or_insert_with_key" | "or_default"
    ) && (container.starts_with("std::collections::")
        || container.starts_with("alloc::collections::"))
    {
        return true;
    }
    // `Vec::leak`/`String::leak` hand out `&'static mut` into the heap
    // buffer.
    if method == "leak"
        && (container.starts_with("alloc::vec") || container.starts_with("alloc::string"))
    {
        return true;
    }
    false
}

/// Referent of an opaque `index`/`index_mut`-family call result, or
/// `None` when `path` is not a recognized element-access path.
///
/// Heap-container indexing (`Vec`/`VecDeque`/map/set `index`,
/// `index_mut`) yields a reference into the container's allocation —
/// the alloc namespace, disjoint from every [`PlaceKey`] cell, so the
/// outcome is [`RefOutcome::Member`]. Slice/array/str indexing
/// (`core::slice::index*`, `core::array::index*`, `::index::` module
/// shims) resolves the receiver place and appends the index
/// projection, yielding a concrete element place when the receiver is
/// statically known.
fn opaque_index_referent(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    stores: &AliasStores,
    path: &str,
    args: &[ValueId],
    depth: u32,
) -> Option<RefOutcome> {
    const SLICE_LIKE: &[&str] = &["slice", "array", "str"];
    const HEAP_LIKE: &[&str] = &[
        "vec",
        "hash",
        "btree",
        "linked_list",
        "binary_heap",
        "string",
    ];
    let (container, method) = path.rsplit_once("::")?;
    if !matches!(method, "index" | "index_mut") {
        return None;
    }
    let slice_like = path.contains("::index::")
        || path.contains("::index_mut::")
        || SLICE_LIKE.iter().any(|m| container.contains(m));
    if slice_like {
        let (Some(&recv), Some(&idx)) = (args.first(), args.get(1)) else {
            return Some(RefOutcome::Ambiguous);
        };
        return Some(match referent_ctx(state, defs, stores, recv, depth + 1) {
            RefOutcome::Place(p) => {
                let proj = match const_index(state, defs, idx) {
                    Some(i) => PlaceProj::Index(i),
                    None => PlaceProj::IndexValue(idx),
                };
                let mut elem_path = p.path.clone();
                elem_path.push(proj);
                RefOutcome::Place(PlaceKey {
                    root: p.root,
                    path: elem_path,
                })
            }
            RefOutcome::Member | RefOutcome::Ambiguous => RefOutcome::Ambiguous,
        });
    }
    HEAP_LIKE
        .iter()
        .any(|m| container.contains(m))
        .then_some(RefOutcome::Member)
}

/// Whether `arg` may be a mutable reference aliasing a sensitive cell.
fn arg_may_alias_ctx(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    function: &Function,
    arg: ValueId,
    sensitive: &HashSet<PlaceKey>,
    stores: &AliasStores,
) -> bool {
    let Some(info) = function.values.get(arg.0 as usize) else {
        return true; // unknown declaration → conservative
    };
    if !ty_may_write(&info.ty) {
        return false;
    }
    match referent_ctx(state, defs, stores, arg, 0) {
        RefOutcome::Member => false,
        RefOutcome::Ambiguous => {
            if std::env::var_os("AC_DEBUG_ALIAS").is_some() {
                eprintln!(
                    "ALIAS_ARG_AMBIG arg={arg:?} def={:?} ty={:?}",
                    defs.get(arg),
                    info.ty
                );
            }
            true
        }
        RefOutcome::Place(place) => match state.resolve_place(&place) {
            crate::state::PlaceTarget::Cell(k) => {
                let hit = sensitive.iter().any(|s| skeleton_aliases(s, &k.skeleton()));
                if hit && std::env::var_os("AC_DEBUG_ALIAS").is_some() {
                    eprintln!("ALIAS_ARG_HIT arg={arg:?} place={place:?} cell={k:?}");
                }
                hit
            }
            crate::state::PlaceTarget::Member { .. } => false,
            crate::state::PlaceTarget::Unknown => true,
        },
    }
}

/// External paths whose call effects are already modeled and need no
/// alias check: iterator `into_iter`/`next` and `*_with_overflow`.
fn is_modeled_external_path(path: &str) -> bool {
    is_iter_next_path(path)
        || crate::library::is_drain_next_path(path)
        || crate::library::is_into_iter_path(path)
        || is_with_overflow_path(path)
}

/// Whether `ty` contains a mutable reference anywhere (a value of this
/// type can write through it).
fn ty_may_write(ty: &Type) -> bool {
    match ty {
        Type::Ref { mutable, .. } => *mutable,
        Type::Tuple(items) => items.iter().any(ty_may_write),
        Type::Adt { args, .. } => args.iter().any(ty_may_write),
        Type::Array { element, .. } => ty_may_write(element),
        _ => false,
    }
}

/// Executes a bounded loop: symbolic single pass + trip-count totals.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)] // pass → fold → widen stages are clearer inline
fn exec_bounded_loop(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    label: Option<Label>,
    body: &Block,
    state: &mut AbsState,
    mut trip: TripCount,
    loop_span: SourceSpan,
) {
    let cap = state.expr_cap;
    let pre = state.clone();
    // Reserve the real iteration variable on the live state, then
    // substitute it (and its range) for the placeholder. `subst_within`
    // refuses over-cap results before they are allocated (issue #202).
    let it_var = state.fresh_iter_var();
    // Anchor the iteration variable's origin to the shared recorded
    // origin of the trip expression's variables when they agree —
    // the loop bound's provenance (typically the input read) is the
    // honest origin for spec correlation rather than the loop head
    // (#390). Variables without a recorded origin do not vote.
    {
        let mut shared: Option<SourceSpan> = None;
        let mut disagree = false;
        for name in trip.expr.vars() {
            if name == IT_PLACEHOLDER {
                continue;
            }
            let Some(span) = state.var_origins.get(&name).copied() else {
                continue;
            };
            match shared {
                None => shared = Some(span),
                Some(prev) if prev == span => {}
                Some(_) => {
                    disagree = true;
                    break;
                }
            }
        }
        if !disagree {
            if let Some(span) = shared {
                if std::env::var_os("AC_DEBUG_ITORIGIN").is_some() {
                    eprintln!("itorigin {it_var} <- {span:?} expr={:?}", trip.expr);
                }
                state.var_origins.insert(it_var.clone(), span);
            }
        } else if std::env::var_os("AC_DEBUG_ITORIGIN").is_some() {
            eprintln!("itorigin-skip {it_var} expr={:?}", trip.expr);
        }
    }
    // The iteration variable ranges over the trip count — record the
    // trip expression's parameter deps so summary substitution keeps
    // real provenance for `it{n}` renames.
    let it_deps = state.expr_arg_deps(&trip.expr);
    if !it_deps.is_empty() {
        state.var_arg_deps.insert(it_var.clone(), it_deps);
    }
    let subst = BTreeMap::from([(IT_PLACEHOLDER.to_owned(), SExpr::var(&it_var))]);
    trip.expr = trip.expr.subst_within(&subst, cap).unwrap_or_else(|| {
        state.mark_expr_cap_hit();
        SExpr::unknown()
    });
    trip.phi_expr = trip.phi_expr.subst_within(&subst, cap).unwrap_or_else(|| {
        state.mark_expr_cap_hit();
        SExpr::unknown()
    });
    trip.phi_range = trip
        .phi_expr
        .eval_interval(&BTreeMap::from([(it_var.clone(), trip.it_range.clone())]));

    state.evidence.push(Evidence {
        kind: EvidenceKind::RuleApplication,
        summary: format!(
            "loop trip count T = {} (affine induction, integer-comparison guard)",
            trip.expr.render()
        ),
        span: None,
    });
    let prev = std::mem::replace(&mut state.iters, SExpr::Const(0));
    state.iters = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(trip.expr.clone())));

    // --- Symbolic body pass -----------------------------------------
    let mut written = HashSet::new();
    let mut unknown_writes = false;
    scan_writes(state, defs, body, &mut written, &mut unknown_writes);
    let _ = unknown_writes;
    state.write_stack.push(written.clone());
    state.dirty_stack.push(HashSet::new());
    state.delta_stack.push(DeltaAccum::default());

    // Seed the induction: header φ in `values`, memory cell in `mem`,
    // nothing for iterator-driven loops.
    let phis = header_phis(body);
    let it_range = trip.it_range.clone();
    let mut it_env = state.var_ranges.clone();
    it_env.insert(it_var.clone(), it_range.clone());
    let phi_ind = match &trip.induction {
        Induction::Phi(id) => Some(*id),
        _ => None,
    };
    // Propagate the iteration variable's anchored origin to the seeded
    // induction value/cell so loads inherit input provenance (#390).
    // The induction variable's domain derives from the trip bound, so
    // the `it{n}` origin is honest for it; a *known* phi expr that
    // mentions other variables keeps the conservative no-origin
    // behavior (unknown exprs carry no contradicting evidence).
    let it_origin = state.var_origins.get(&it_var).copied();
    let phi_vars = trip.phi_expr.vars();
    let induction_origin =
        it_origin.filter(|_| phi_vars.is_empty() || phi_vars.iter().all(|v| v == &it_var));
    for (id, inputs) in &phis {
        if Some(*id) == phi_ind {
            state.values.insert(
                *id,
                AbsValue::scalar(trip.phi_range.clone(), trip.phi_expr.clone()),
            );
            if let Some(span) = induction_origin {
                state.value_origins.insert(*id, span);
            }
        } else {
            seed_other_phi(state, defs, *id, inputs, &it_env);
        }
        state.seeded.insert(*id);
    }
    if let Induction::Cell(key) = &trip.induction {
        state.mem.insert(
            key.clone(),
            AbsValue::scalar(trip.phi_range.clone(), trip.phi_expr.clone()),
        );
        if let Some(span) = induction_origin {
            state.mem_origins.insert(key.clone(), span);
        }
    }
    if trip.lower_suspect {
        state.cost_lower_suspect = true;
    }

    let steps_before = state.steps.clone();
    let flow = crate::exec::exec_block(analyzer, function, defs, body, state);
    let steps_after = state.steps.clone();

    // Join header-φ provenance now that back-edge input values exist:
    // a φ seeded before the body pass could not see them, so its
    // recorded origin stayed at the φ instruction's own (declaration)
    // span. The honest origin is the shared content origin of the
    // bearing inputs — constant inputs do not vote — under the same
    // unanimity rule as `inherit_operand_origin` (#390). Disagreement
    // keeps the conservative instruction-span origin.
    for (id, inputs) in &phis {
        if Some(*id) == phi_ind {
            continue;
        }
        let mut origin = None;
        let mut disagree = false;
        for &(v, _) in inputs {
            let Some(abs) = state.values.get(&v) else {
                continue;
            };
            let bears = match abs {
                AbsValue::Scalar { expr, .. } => !matches!(expr, SExpr::Const(_)),
                AbsValue::Unknown => state.value_origins.contains_key(&v),
                _ => true,
            };
            if !bears {
                continue;
            }
            let Some(span) = state.content_origin_of(v) else {
                continue;
            };
            match origin {
                None => origin = Some(span),
                Some(prev) if prev == span => {}
                Some(_) => {
                    disagree = true;
                    break;
                }
            }
        }
        if !disagree {
            if let Some(span) = origin {
                state.value_origins.insert(*id, span);
            }
        }
    }
    let per_iter_steps = state.cap_expr(crate::exec::sub_expr(&steps_after, &steps_before));

    // Consume break/continue targeting this loop; propagate the rest.
    let consumed = match flow {
        Some(Flow::Break(t) | Flow::Continue(t)) => match (t, label) {
            (None, _) => true,
            (Some(a), Some(b)) => a == b,
            (Some(_), None) => false,
        },
        _ => false,
    };
    if !consumed {
        if let Some(f) = flow {
            state.flow = Some(f);
        }
    }
    // `continue` to this loop is the normal back edge, not an early
    // exit — except on the φ path where the historical model counted
    // it (kept for compatibility). For cell/iter loops the bypass
    // check already proved every back-edge path runs the update, so
    // only `break` (and labeled outer `continue`) count as early
    // exits; the guard instruction itself is excluded (its break arm
    // *is* the normal exit).
    let had_early_exit = match &trip.induction {
        Induction::Phi(_) => {
            matches!(flow, Some(Flow::Break(_) | Flow::Continue(_)))
                || body_has_loop_exit(body, label)
        }
        Induction::Cell(_) | Induction::Iter => {
            matches!(flow, Some(Flow::Break(_)))
                || body_has_early_exit(body, label, trip.guard_instr)
        }
    };

    // --- Fold per-iteration deltas into allocations -------------------
    let accum = state.delta_stack.pop().unwrap_or_default();
    let dirty_keys = state.dirty_stack.pop().unwrap_or_default();
    state.write_stack.pop();

    // Restore allocations to pre-loop state, then apply summed deltas.
    let work_allocs = std::mem::take(&mut state.allocs);
    state.allocs.clone_from(&pre.allocs);
    let sum_hi = SExpr::Sub(Box::new(trip.expr.clone()), Box::new(SExpr::Const(1)));

    // Collect alloc ids touched this pass.
    let mut touched: HashSet<AllocId> = HashSet::new();
    touched.extend(accum.len.keys().copied());
    touched.extend(accum.len_ub.keys().copied());
    touched.extend(accum.member.keys().copied());
    touched.extend(
        work_allocs
            .keys()
            .filter(|id| !pre.allocs.contains_key(*id))
            .copied(),
    );

    for id in touched {
        let Some(work_info) = work_allocs.get(&id) else {
            continue;
        };
        if !pre.allocs.contains_key(&id) {
            // Created inside the loop: one symbolic instance; the
            // multiplicity is the trip count.
            let mut info = work_info.clone();
            scrub_iter_exprs(&mut info, &it_var, &it_env);
            state.allocs.insert(id, info);
            state.alloc_multiplicity.insert(id, trip.expr.clone());
            continue;
        }
        let mut info = pre.allocs[&id].clone();
        // Escape/drop flags observed during the pass persist.
        info.escaped |= work_info.escaped;
        info.drop_seen |= work_info.drop_seen;
        info.peak_bytes = info.peak_bytes.max(work_info.peak_bytes);
        if info.escaped {
            info.invalidate_upper();
            state.allocs.insert(id, info);
            continue;
        }
        // len: pre + Sum(it, 0, T-1, delta_len(it)).
        if let Some(d) = accum.len.get(&id) {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(d.clone()),
            }
            .simplify();
            let combined = state
                .cap_expr(SExpr::Add(Box::new(info.len_expr.clone()), Box::new(total)).simplify());
            info.len_expr = combined.clone();
            info.len = combined
                .eval_interval(&state.var_ranges)
                .meet(&ScalarRange::between(Some(0), None));
            // Capacity lower bound follows length.
            if let Some(lo) = info.len.lo {
                info.cap_lo.lo = Some(info.cap_lo.lo.map_or(lo.max(0), |l| l.max(lo.max(0))));
                info.cap_lo.hi = None;
            }
        }
        // len_ub: pre_ub + Sum(it, 0, T-1, delta_ub(it)) — the may-upper
        // channel that stays sound across conditional inserts (#352).
        // Site entries are summed into the per-iteration body expr.
        if let Some(sites) = accum.len_ub.get(&id) {
            let body = len_ub_body_expr(sites);
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(body),
            }
            .simplify();
            info.len_ub_expr = state.cap_expr(
                SExpr::Add(Box::new(info.len_ub_expr.clone()), Box::new(total)).simplify(),
            );
        }
        // member sum: pre + Sum(it, 0, T-1, delta_member(it)).
        if let Some(d) = accum.member.get(&id) {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(d.clone()),
            }
            .simplify();
            let combined = state.cap_expr(
                SExpr::Add(Box::new(info.member_delta_expr.clone()), Box::new(total)).simplify(),
            );
            info.member_delta_expr = combined.clone();
            info.member_delta = combined.eval_interval(&state.var_ranges);
        }
        state.allocs.insert(id, info);
    }
    // Fold inner totals into the parent accumulator (this loop is one
    // iteration of any enclosing loop). Entries are capped in place —
    // same pattern as `AbsState::record_len_delta`.
    let mut exceeded = false;
    if let Some(parent) = state.delta_stack.last_mut() {
        for (id, d) in &accum.len {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(d.clone()),
            }
            .simplify();
            let slot = parent
                .len
                .entry(*id)
                .and_modify(|e| {
                    let old = std::mem::replace(e, SExpr::Const(0));
                    *e = SExpr::Add(Box::new(old), Box::new(total.clone()));
                })
                .or_insert(total);
            if slot.exceeds_nodes(state.expr_cap) {
                *slot = SExpr::unknown();
                exceeded = true;
            }
        }
        for (id, sites) in &accum.len_ub {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(len_ub_body_expr(sites)),
            }
            .simplify();
            // The whole inner loop is one site from the parent's view;
            // file the folded total under this loop's span (#352).
            let slot = parent
                .len_ub
                .entry(*id)
                .or_default()
                .entry(loop_span)
                .and_modify(|e| {
                    let old = std::mem::replace(e, SExpr::Const(0));
                    *e = SExpr::Add(Box::new(old), Box::new(total.clone()));
                })
                .or_insert(total);
            if slot.exceeds_nodes(state.expr_cap) {
                *slot = SExpr::unknown();
                exceeded = true;
            }
        }
        for (id, d) in &accum.member {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(d.clone()),
            }
            .simplify();
            let slot = parent
                .member
                .entry(*id)
                .and_modify(|e| {
                    let old = std::mem::replace(e, SExpr::Const(0));
                    *e = SExpr::Add(Box::new(old), Box::new(total.clone()));
                })
                .or_insert(total);
            if slot.exceeds_nodes(state.expr_cap) {
                *slot = SExpr::unknown();
                exceeded = true;
            }
        }
    }
    if exceeded {
        state.mark_expr_cap_hit();
    }
    state.refresh_peak_bytes();

    // --- Post-loop world ---------------------------------------------
    let ind_cell = match &trip.induction {
        Induction::Cell(key) => Some((key.clone(), trip.phi_expr.clone())),
        _ => None,
    };
    widen_post_state(
        state,
        &pre,
        &it_var,
        &it_env,
        &trip.expr,
        &trip.range,
        had_early_exit,
        &dirty_keys,
        &written,
        function,
        ind_cell.as_ref(),
    );
    // steps: pre + Sum(it, 0, T-1, per_iter).
    let total_steps = state.cap_expr(
        SExpr::Sum {
            index: it_var.clone(),
            lo: Box::new(SExpr::Const(0)),
            hi: Box::new(sum_hi),
            body: Box::new(per_iter_steps),
        }
        .simplify(),
    );
    let joined = SExpr::Add(Box::new(pre.steps.clone()), Box::new(total_steps));
    state.steps = state.cap_expr(joined);
}

/// Seeds a non-induction header φ: entry value with range widened over
/// the back-edge value's iteration range; expr kept only when the
/// back-edge expression equals the entry expression.
fn seed_other_phi(
    state: &mut AbsState,
    defs: &Rc<DefMaps>,
    phi: ValueId,
    inputs: &[(ValueId, PhiEdge)],
    it_env: &BTreeMap<String, ScalarRange>,
) {
    let entry = inputs
        .iter()
        .find(|(_, e)| matches!(e, PhiEdge::LoopEntry))
        .map(|(v, _)| *v);
    let back = inputs
        .iter()
        .find(|(_, e)| matches!(e, PhiEdge::LoopBackedge))
        .map(|(v, _)| *v);
    let Some(entry_v) = entry else { return };
    let entry_abs = state
        .values
        .get(&entry_v)
        .cloned()
        .unwrap_or_else(AbsValue::unknown);
    let AbsValue::Scalar {
        range: entry_range,
        expr: entry_expr,
    } = &entry_abs
    else {
        state.values.insert(phi, entry_abs);
        return;
    };
    let mut range = entry_range.clone();
    let mut expr = entry_expr.clone();
    if let Some(back_v) = back {
        let back_expr = expr_of(state, defs, back_v, 0);
        if back_expr.is_unknown() {
            expr = SExpr::unknown();
        } else {
            let back_range = back_expr.eval_interval(it_env);
            range = range.join(&back_range);
            if back_expr != *entry_expr {
                expr = SExpr::unknown();
            }
        }
    }
    let expr = state.cap_expr(expr);
    state.values.insert(phi, AbsValue::scalar(range, expr));
}

/// Sums a site-keyed `len_ub` map into the per-iteration body expr
/// (#352): every site may fire once per iteration, so the may-upper
/// bound on one iteration's length gain is the sum of all sites'
/// non-negative parts.
fn len_ub_body_expr(sites: &BTreeMap<SourceSpan, SExpr>) -> SExpr {
    sites
        .values()
        .fold(SExpr::Const(0), |acc, e| {
            SExpr::Add(Box::new(acc), Box::new(e.clone()))
        })
        .simplify()
}

/// Removes `it`-dependent exprs/ranges from an allocation created
/// inside the loop (per-instance values vary across iterations).
fn scrub_iter_exprs(
    info: &mut crate::domain::AllocInfo,
    it_var: &str,
    it_env: &BTreeMap<String, ScalarRange>,
) {
    for expr in [
        &mut info.len_expr,
        &mut info.len_ub_expr,
        &mut info.member_delta_expr,
        &mut info.member_base,
    ] {
        if expr.vars().contains(it_var) {
            *expr = SExpr::unknown();
        }
    }
    // Recompute ranges over the iteration domain when exprs survived.
    if !info.len_expr.is_unknown() {
        info.len = info.len_expr.eval_interval(it_env);
    }
    if !info.member_delta_expr.is_unknown() {
        info.member_delta = info.member_delta_expr.eval_interval(it_env);
    }
}

/// Executes the unbounded/unanalyzable loop path.
fn exec_unbounded_loop(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    label: Option<Label>,
    body: &Block,
    state: &mut AbsState,
) {
    state.may_diverge = true;
    state.unknown_cost = true;
    if std::env::var_os("AC_DEBUG_UNBOUNDED").is_some() {
        eprintln!("UNBOUNDED fn={} label={label:?}", function.name);
    }
    state.coverage_gaps.push(format!(
        "loop at {label:?} has no provable trip bound; one symbolic iteration analyzed, effects widened"
    ));

    let pre = state.clone();
    let mut written = HashSet::new();
    let mut unknown_writes = false;
    scan_writes(state, defs, body, &mut written, &mut unknown_writes);
    state.write_stack.push(written.clone());
    state.dirty_stack.push(HashSet::new());
    state.delta_stack.push(DeltaAccum::default());

    let flow = crate::exec::exec_block(analyzer, function, defs, body, state);

    let accum = state.delta_stack.pop().unwrap_or_default();
    let _dirty = state.dirty_stack.pop().unwrap_or_default();
    state.write_stack.pop();
    let _ = accum;

    // Allocations touched: apply the single observed delta, then
    // invalidate upper bounds (unbounded iterations may repeat it).
    let work_allocs = std::mem::take(&mut state.allocs);
    state.allocs.clone_from(&pre.allocs);
    let mut touched: HashSet<AllocId> = HashSet::new();
    touched.extend(
        work_allocs
            .keys()
            .filter(|id| !pre.allocs.contains_key(*id))
            .copied(),
    );
    for id in work_allocs.keys() {
        if pre.allocs.contains_key(id) {
            touched.insert(*id);
        }
    }
    for id in touched {
        if let Some(winfo) = work_allocs.get(&id) {
            let mut info = pre
                .allocs
                .get(&id)
                .cloned()
                .unwrap_or_else(|| winfo.clone());
            info.escaped |= winfo.escaped;
            info.drop_seen |= winfo.drop_seen;
            info.invalidate_upper();
            state.allocs.insert(id, info);
        }
    }

    // Post state: join pre with the (widened) symbolic end-state.
    widen_post_state_unbounded(state, &pre, &written, function);
    if !state.analysis_aborted {
        let prev = std::mem::replace(&mut state.steps, SExpr::Const(0));
        state.steps = SExpr::Add(Box::new(prev), Box::new(SExpr::unknown()));
        let prev = std::mem::replace(&mut state.iters, SExpr::Const(0));
        state.iters = SExpr::Add(Box::new(prev), Box::new(SExpr::unknown()));
    }
    // break/continue are consumed by the loop; return/abort propagate.
    match flow {
        Some(Flow::Return | Flow::Abort) => state.flow = flow,
        _ => state.flow = None,
    }
}

/// Re-anchors memory cells written inside the loop after the
/// post-loop join: the agree-or-drop [`AbsState::mem_origins`] merge
/// cannot express "zero-trip value OR any back-edge value", so a
/// written cell kept the entry store's span even when every
/// non-constant write derived from an input read — whether the cell
/// was recurrence-dirty (read inside the loop) or write-only.
/// [`AbsState::write_origins`] records the may-set of bearing store
/// origins instead; a unique span is the honest shared provenance,
/// ambiguity keeps the cell unanchored (#390).
fn resolve_write_origins(
    state: &mut AbsState,
    written: &HashSet<PlaceKey>,
    exempt: Option<&PlaceKey>,
) {
    let keys: Vec<PlaceKey> = state
        .mem
        .keys()
        .filter(|k| written.contains(&k.skeleton()) && Some(&k.skeleton()) != exempt)
        .cloned()
        .collect();
    for key in keys {
        match state.write_origins.get(&key.skeleton()) {
            Some(set) if set.len() == 1 => {
                let span = *set.iter().next().expect("len checked");
                state.mem_origins.insert(key, span);
            }
            Some(_) => {
                state.mem_origins.remove(&key);
            }
            None => {}
        }
    }
}

/// Post-loop widening for the bounded path: substitute `it → T-1` in
/// surviving exprs (clean exits only), widen iteration ranges, widen
/// recurrence-dirty memory cells, then join with the pre-state.
///
/// `ind_cell` is the proven-affine induction cell `(key, phi_expr)`
/// for cell-based loops: its recurrence is *solved* (`init + T*delta`),
/// so it is exempt from dirty-widening and restored to the closed-form
/// post-loop value after the join.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn widen_post_state(
    state: &mut AbsState,
    pre: &AbsState,
    it_var: &str,
    it_env: &BTreeMap<String, ScalarRange>,
    t_expr: &SExpr,
    t_range: &ScalarRange,
    had_early_exit: bool,
    dirty_keys: &HashSet<PlaceKey>,
    written: &HashSet<PlaceKey>,
    function: &Function,
    ind_cell: Option<&(PlaceKey, SExpr)>,
) {
    // Post-exit substitutions are capped like every other expr slot;
    // an over-cap result degrades to `Unknown` (sound) rather than
    // allocating an unbounded tree (issue #202).
    let cap = state.expr_cap;
    let mut cap_hit = false;
    let post_env = BTreeMap::from([(
        it_var.to_owned(),
        SExpr::Sub(Box::new(t_expr.clone()), Box::new(SExpr::Const(1))),
    )]);
    // values: widen every value produced/changed during the pass.
    let mut new_values = state.values.clone();
    for (vid, abs) in &mut new_values {
        let AbsValue::Scalar { range, expr } = abs else {
            continue;
        };
        let unchanged = pre.values.get(vid)
            == Some(&AbsValue::Scalar {
                range: range.clone(),
                expr: expr.clone(),
            });
        if expr.vars().contains(it_var) {
            // Range over the whole iteration domain.
            *range = expr.eval_interval(it_env);
            // Expr: exact only for clean normal exits.
            *expr = if had_early_exit {
                SExpr::unknown()
            } else {
                expr.subst_within(&post_env, cap).unwrap_or_else(|| {
                    cap_hit = true;
                    SExpr::unknown()
                })
            };
        } else if !unchanged {
            // Body-produced value not depending on `it`: it may still
            // vary across iterations through memory reads — widen the
            // range to the type bound and drop the expr.
            if let Some(vi) = function.values.get(vid.0 as usize) {
                let declared = scalar_range_of(&vi.ty);
                *range = range.join(&declared);
            }
            *expr = SExpr::unknown();
        }
    }
    state.values = new_values;

    // mem: written cells get the same treatment; dirty cells (read
    // while their skeleton is written → recurrence) widen to type
    // range. The proven induction cell is exempt — its closed form is
    // restored after the join below.
    let mut new_mem = state.mem.clone();
    for (key, abs) in &mut new_mem {
        let AbsValue::Scalar { range, expr } = abs else {
            continue;
        };
        let skel = key.skeleton();
        if ind_cell.is_some_and(|(k, _)| k.skeleton() == skel) {
            continue;
        }
        if dirty_keys.contains(&skel) {
            if let Some(ty) = state.mem_tys.get(&skel).cloned() {
                *range = scalar_range_of(&ty).join(range);
            } else {
                *range = ScalarRange::full();
            }
            *expr = SExpr::unknown();
        } else if expr.vars().contains(it_var) {
            *range = expr.eval_interval(it_env);
            *expr = if had_early_exit {
                SExpr::unknown()
            } else {
                expr.subst_within(&post_env, cap).unwrap_or_else(|| {
                    cap_hit = true;
                    SExpr::unknown()
                })
            };
        }
    }
    state.mem = new_mem;
    if cap_hit {
        state.mark_expr_cap_hit();
    }

    // Join with pre-state for zero-trip / early-exit coverage. Cost
    // accumulators were already set by the caller; restore them (and
    // flow) across the join, which does not merge them.
    let steps = state.steps.clone();
    let iters = state.iters.clone();
    let flow = state.flow;
    // Allocation deltas folded above are already parametric in the trip
    // count `T`, whose range includes 0 — they subsume the zero-trip
    // world. The generic alloc join would collapse differing exprs to
    // `Unknown`, so the post-loop alloc view is restored verbatim.
    let post_allocs = state.allocs.clone();
    let joined = state.join(pre);
    *state = joined;
    state.allocs = post_allocs;
    state.steps = steps;
    state.iters = iters;
    state.flow = flow;
    resolve_write_origins(state, written, ind_cell.map(|(k, _)| k.skeleton()).as_ref());

    // Restore the induction cell to its closed-form post-loop value:
    // `init + T*delta` on clean exits; on early exits an unknown expr
    // whose range covers every reachable iteration count `k ∈ [0, T]`.
    if let Some((key, phi_expr)) = ind_cell {
        let mut cov_env = it_env.clone();
        cov_env.insert(it_var.to_owned(), ScalarRange::between(Some(0), t_range.hi));
        let (expr, range) = if had_early_exit {
            (SExpr::unknown(), phi_expr.eval_interval(&cov_env))
        } else if let Some(e) =
            phi_expr.subst_within(&BTreeMap::from([(it_var.to_owned(), t_expr.clone())]), cap)
        {
            let r = e.eval_interval(&state.var_ranges);
            (e, r)
        } else {
            state.mark_expr_cap_hit();
            (SExpr::unknown(), phi_expr.eval_interval(&cov_env))
        };
        state.mem.insert(key.clone(), AbsValue::scalar(range, expr));
    }
}

/// Post-loop widening for the unbounded path.
fn widen_post_state_unbounded(
    state: &mut AbsState,
    pre: &AbsState,
    written: &HashSet<PlaceKey>,
    function: &Function,
) {
    // Widen all written mem cells and body-produced values.
    let mut new_mem = state.mem.clone();
    for (key, abs) in &mut new_mem {
        if written.contains(&key.skeleton()) {
            if let AbsValue::Scalar { range, .. } = abs {
                let ty = state.mem_tys.get(&key.skeleton()).cloned();
                *range = ty.map_or_else(ScalarRange::full, |t| scalar_range_of(&t));
            }
            *abs = AbsValue::unknown();
        }
    }
    state.mem = new_mem;
    let mut new_values = state.values.clone();
    for (vid, abs) in &mut new_values {
        if !pre.values.contains_key(vid) {
            if let AbsValue::Scalar { range, .. } = abs {
                *range = function
                    .values
                    .get(vid.0 as usize)
                    .map_or_else(ScalarRange::full, |vi| scalar_range_of(&vi.ty));
            }
            *abs = AbsValue::unknown();
        }
    }
    state.values = new_values;
    let steps = state.steps.clone();
    let iters = state.iters.clone();
    let flow = state.flow;
    let joined = state.join(pre);
    *state = joined;
    state.steps = steps;
    state.iters = iters;
    state.flow = flow;
    resolve_write_origins(state, written, None);
}

/// Whether the body contains a `break` targeting this loop, or a
/// `continue` targeting an *outer* loop (both end this loop early).
/// `continue` to this loop is the normal back edge and does not count;
/// `skip_index` excludes the guard instruction itself (its break arm
/// is the normal loop exit). Used for cell/iterator-bounded loops,
/// where the update-bypass check already proved back-edge paths run
/// the induction update.
fn body_has_early_exit(body: &Block, label: Option<Label>, skip_index: Option<usize>) -> bool {
    fn scan(
        block: &Block,
        label: Option<Label>,
        skip: Option<usize>,
        top: bool,
        is_ours: bool,
        found: &mut bool,
    ) {
        // `label` is only used by the continue scan; breaks are
        // over-approximated (any labeled break may leave this loop).
        for (i, instr) in block.instrs.iter().enumerate() {
            if top && skip == Some(i) {
                continue;
            }
            match &instr.kind {
                InstrKind::Break { target } => {
                    // Unlabeled break binds to the innermost loop —
                    // ours only at our own level. A labeled break may
                    // target an inner loop's label (over-counted
                    // conservatively) or leave this loop.
                    let hit = match target {
                        None => is_ours,
                        Some(_) => true,
                    };
                    if hit {
                        *found = true;
                    }
                }
                InstrKind::Continue { target } => {
                    // Only continues that leave THIS loop count: a
                    // labeled continue to an outer label, or (for an
                    // unlabeled loop) any labeled continue.
                    let leaves = match (target, label) {
                        (None, _) => false, // our own back edge
                        (Some(t), Some(l)) => *t != l,
                        (Some(_), None) => true,
                    };
                    if leaves {
                        *found = true;
                    }
                }
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    scan(then_block, label, None, false, is_ours, found);
                    if let Some(b) = else_block {
                        scan(b, label, None, false, is_ours, found);
                    }
                }
                InstrKind::Loop { body: inner, .. } => {
                    scan(inner, label, None, false, false, found);
                }
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        scan(&arm.body, label, None, false, is_ours, found);
                    }
                }
                _ => {}
            }
        }
    }
    let mut found = false;
    scan(body, label, skip_index, true, true, &mut found);
    found
}

/// Whether the body contains a `break`/`continue` targeting this loop
/// (early exits make the "final iteration" expr unsound).
fn body_has_loop_exit(body: &Block, label: Option<Label>) -> bool {
    fn scan(block: &Block, label: Option<Label>, found: &mut bool) {
        for instr in &block.instrs {
            match &instr.kind {
                InstrKind::Break { target } | InstrKind::Continue { target } => {
                    let hit = match (target, label) {
                        (None, _) => true,
                        (Some(a), Some(b)) => *a == b,
                        (Some(_), None) => false,
                    };
                    if hit {
                        *found = true;
                    }
                }
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    scan(then_block, label, found);
                    if let Some(b) = else_block {
                        scan(b, label, found);
                    }
                }
                InstrKind::Loop { body: inner, .. } => {
                    // Inner-loop exits target the inner loop; a labeled
                    // break to an outer label still counts.
                    scan(inner, label, found);
                }
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        scan(&arm.body, label, found);
                    }
                }
                _ => {}
            }
        }
    }
    let mut found = false;
    scan(body, label, &mut found);
    found
}

#[cfg(test)]
mod tests {
    use ac_frontend::function::Signature;
    use ac_frontend::span::{FileId, Position};
    use ac_frontend::types::Type;

    use super::*;

    fn test_function() -> Function {
        Function {
            name: "test::f".to_owned(),
            library: None,
            signature: Signature {
                params: Vec::new(),
                return_ty: Type::Unit,
            },
            values: Vec::new(),
            body: Block::new(),
            span: SourceSpan::new(
                FileId(0),
                Position { line: 1, column: 1 },
                Position { line: 1, column: 1 },
            ),
        }
    }

    fn test_span(line: u32) -> SourceSpan {
        SourceSpan::new(
            FileId(0),
            Position { line, column: 1 },
            Position { line, column: 9 },
        )
    }

    fn cell() -> PlaceKey {
        PlaceKey {
            root: ValueId(0),
            path: Vec::new(),
        }
    }

    fn state_with_cell(f: &Function) -> AbsState {
        let mut state = AbsState::new(f);
        state.mem.insert(
            cell(),
            AbsValue::scalar(ScalarRange::full(), SExpr::Const(0)),
        );
        state
    }

    /// A cell written inside the loop but never read there (not
    /// recurrence-dirty) still keeps a stale entry-store origin under
    /// the agree-or-drop join; the bearing-store may-set re-anchors it
    /// to the shared input provenance (#390).
    #[test]
    fn write_only_cell_reanchors_to_unique_bearing_origin() {
        let f = test_function();
        let mut state = state_with_cell(&f);
        state.mem_origins.insert(cell(), test_span(1)); // stale entry-store span
        state
            .write_origins
            .entry(cell())
            .or_default()
            .insert(test_span(42)); // the loop's only bearing store

        let written = HashSet::from([cell()]);
        resolve_write_origins(&mut state, &written, None);

        assert_eq!(
            state.mem_origins.get(&cell()),
            Some(&test_span(42)),
            "unique bearing origin must replace the stale entry span"
        );
    }

    /// Two different bearing origins across the loop's stores mean the
    /// post-loop content may derive from either — the cell must stay
    /// unanchored rather than pick one (#390).
    #[test]
    fn ambiguous_write_origins_unanchor() {
        let f = test_function();
        let mut state = state_with_cell(&f);
        state.mem_origins.insert(cell(), test_span(1));
        state
            .write_origins
            .entry(cell())
            .or_default()
            .insert(test_span(42));
        state
            .write_origins
            .get_mut(&cell())
            .expect("entry exists")
            .insert(test_span(43));

        let written = HashSet::from([cell()]);
        resolve_write_origins(&mut state, &written, None);

        assert!(
            !state.mem_origins.contains_key(&cell()),
            "ambiguous bearing origins must drop the origin"
        );
    }

    /// Cells the loop does not write are untouched, the induction
    /// cell is exempt, and a written cell with no bearing stores keeps
    /// the join result (its content is constant — no provenance to
    /// contradict).
    #[test]
    fn resolve_write_origins_scope_and_empty_set() {
        let f = test_function();
        let mut state = state_with_cell(&f);
        let other = PlaceKey {
            root: ValueId(1),
            path: Vec::new(),
        };
        state.mem.insert(
            other.clone(),
            AbsValue::scalar(ScalarRange::full(), SExpr::Const(0)),
        );
        state.mem_origins.insert(cell(), test_span(7));
        state.mem_origins.insert(other.clone(), test_span(8));
        state
            .write_origins
            .entry(cell())
            .or_default()
            .insert(test_span(42));

        // `cell` is written AND exempt → skipped; `other` unwritten →
        // skipped; a third written cell has no bearing stores → keeps
        // its join-result origin.
        let third = PlaceKey {
            root: ValueId(2),
            path: Vec::new(),
        };
        state.mem.insert(
            third.clone(),
            AbsValue::scalar(ScalarRange::full(), SExpr::Const(0)),
        );
        state.mem_origins.insert(third.clone(), test_span(9));

        let written = HashSet::from([cell(), third.clone()]);
        resolve_write_origins(&mut state, &written, Some(&cell()));

        assert_eq!(state.mem_origins.get(&cell()), Some(&test_span(7)));
        assert_eq!(state.mem_origins.get(&other), Some(&test_span(8)));
        assert_eq!(state.mem_origins.get(&third), Some(&test_span(9)));
    }
}
