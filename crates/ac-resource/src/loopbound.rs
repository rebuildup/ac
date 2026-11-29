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

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use ac_analysis::{Evidence, EvidenceKind};
use ac_frontend::{
    BinaryOp, Block, Function, Instr, InstrKind, Label, LoopKind, OpSemantics, PhiEdge, ValueId,
};

use crate::analyze::Analyzer;
use crate::domain::{AbsValue, AllocId, PlaceKey};
use crate::exec::{
    Def, DefMaps, depends_on_writes, expr_of, header_phis, range_of_expr, scan_writes,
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

/// Result of trip-count analysis.
struct TripCount {
    /// Symbolic trip count `T` (≥ 0 via `NonNeg`).
    expr: SExpr,
    /// Interval bound on `T` (with a finite `hi`, enforced by caller).
    range: ScalarRange,
    /// Header φ value id of the induction variable.
    induction_phi: ValueId,
    /// `init + __it__*step` expression for the induction φ.
    phi_expr: SExpr,
    /// Interval of the induction φ over the iteration domain.
    phi_range: ScalarRange,
    /// Interval domain of the iteration variable (`[0, T-1]`).
    it_range: ScalarRange,
}

/// Executes a `Loop` instruction.
pub fn exec_loop(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    label: Option<Label>,
    kind: &LoopKind,
    body: &Block,
    state: &mut AbsState,
) {
    let guard = find_guard(*kind, label, body, defs);
    let trip = guard.and_then(|g| analyze_trip(g, defs, state, function, body));

    match trip {
        Some(trip) if trip.range.hi.is_some() => {
            exec_bounded_loop(analyzer, function, defs, label, body, state, trip);
        }
        _ => {
            exec_unbounded_loop(analyzer, function, defs, label, body, state);
        }
    }
}

/// Finds the loop guard, if the body matches a supported pattern.
fn find_guard(
    kind: LoopKind,
    label: Option<Label>,
    body: &Block,
    defs: &Rc<DefMaps>,
) -> Option<Guard> {
    match kind {
        LoopKind::While { cond } => guard_from_cond_value(cond, defs),
        LoopKind::Loop => guard_from_break_if(label, body, defs),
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
/// must be that `If`.
fn guard_from_break_if(label: Option<Label>, body: &Block, defs: &Rc<DefMaps>) -> Option<Guard> {
    for instr in &body.instrs {
        match &instr.kind {
            InstrKind::Phi { .. }
            | InstrKind::Const { .. }
            | InstrKind::Unary { .. }
            | InstrKind::Binary { .. }
            | InstrKind::Cast { .. }
            | InstrKind::Project { .. } => {}
            _ => return guard_if_instr(instr, label, defs),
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

/// Analyzes the guard into a [`TripCount`], or `None` when the loop is
/// not in the supported fragment.
#[allow(clippy::too_many_lines)] // guard/induction/trip stages read best inline
fn analyze_trip(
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
    let (init_value, step_value) = induction_update(phi, defs)?;
    let step_expr = expr_of(state, defs, step_value, 0);
    if step_expr.is_unknown()
        || !invariant_value(state, defs, step_value, &written, &phi_ids, unknown_writes)
    {
        return None;
    }
    let step_range = range_of_expr(state, &step_expr);
    let init_expr = expr_of(state, defs, init_value, 0);
    if init_expr.is_unknown() {
        return None;
    }

    // Normalize direction: for `<`/`<=` the step must be provably > 0;
    // for `>`/`>=` provably < 0 and we flip to the equivalent `<` form.
    let (diff_expr, s_abs_expr, strict) = match op {
        BinaryOp::Lt | BinaryOp::Le => {
            if !expr_positive(&step_expr, &step_range) {
                return None;
            }
            (
                SExpr::Sub(Box::new(bound_expr.clone()), Box::new(init_expr.clone())),
                step_expr.clone(),
                op == BinaryOp::Lt,
            )
        }
        BinaryOp::Gt | BinaryOp::Ge => {
            if !expr_negative(&step_expr, &step_range) {
                return None;
            }
            (
                SExpr::Sub(Box::new(init_expr.clone()), Box::new(bound_expr.clone())),
                negate_expr(&step_expr),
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

    // Iteration domain and induction-φ value range. `__it__` is the
    // placeholder; the real variable is substituted at body-pass time.
    let it_range = ScalarRange::between(Some(0), t_range.hi.and_then(|h| h.checked_sub(1)));
    let mut it_env = state.var_ranges.clone();
    it_env.insert(IT_PLACEHOLDER.to_owned(), it_range.clone());
    // phi(it) = init + it*step_signed; step sign follows `op` direction.
    let signed_step = match op {
        BinaryOp::Lt | BinaryOp::Le => step_expr.clone(),
        _ => negate_expr(&step_expr),
    };
    let phi_expr = SExpr::Add(
        Box::new(init_expr.clone()),
        Box::new(SExpr::Mul(
            Box::new(SExpr::var(IT_PLACEHOLDER)),
            Box::new(signed_step),
        )),
    );
    let phi_range = phi_expr.eval_interval(&it_env);

    Some(TripCount {
        expr: t_expr,
        range: t_range,
        induction_phi: phi,
        phi_expr,
        phi_range,
        it_range,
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

/// Extracts `(entry_value, step_value)` from the induction φ's
/// back-edge update `phi ← phi + s` / `phi ← phi - s`.
fn induction_update(phi: ValueId, defs: &Rc<DefMaps>) -> Option<(ValueId, ValueId)> {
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
                Some((entry, *rhs))
            } else if *rhs == phi {
                Some((entry, *lhs))
            } else {
                None
            }
        }
        BinaryOp::Sub if *lhs == phi => Some((entry, *rhs)),
        _ => None,
    }
}

/// Executes a bounded loop: symbolic single pass + trip-count totals.
#[allow(clippy::too_many_lines)] // pass → fold → widen stages are clearer inline
fn exec_bounded_loop(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    label: Option<Label>,
    body: &Block,
    state: &mut AbsState,
    mut trip: TripCount,
) {
    let pre = state.clone();
    // Reserve the real iteration variable on the live state, then
    // substitute it (and its range) for the placeholder.
    let it_var = state.fresh_iter_var();
    let subst = BTreeMap::from([(IT_PLACEHOLDER.to_owned(), SExpr::var(&it_var))]);
    trip.expr = trip.expr.subst(&subst);
    trip.phi_expr = trip.phi_expr.subst(&subst);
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
    state.iters = SExpr::Add(Box::new(state.iters.clone()), Box::new(trip.expr.clone()));

    // --- Symbolic body pass -----------------------------------------
    let mut written = HashSet::new();
    let mut unknown_writes = false;
    scan_writes(state, defs, body, &mut written, &mut unknown_writes);
    let _ = unknown_writes;
    state.write_stack.push(written.clone());
    state.dirty_stack.push(HashSet::new());
    state.delta_stack.push(DeltaAccum::default());

    // Seed header phis.
    let phis = header_phis(body);
    let it_range = trip.it_range.clone();
    let mut it_env = state.var_ranges.clone();
    it_env.insert(it_var.clone(), it_range.clone());
    for (id, inputs) in &phis {
        if *id == trip.induction_phi {
            state.values.insert(
                *id,
                AbsValue::scalar(trip.phi_range.clone(), trip.phi_expr.clone()),
            );
        } else {
            seed_other_phi(state, defs, *id, inputs, &it_env);
        }
        state.seeded.insert(*id);
    }

    let steps_before = state.steps.clone();
    let flow = crate::exec::exec_block(analyzer, function, defs, body, state);
    let steps_after = state.steps.clone();
    let per_iter_steps = SExpr::Sub(Box::new(steps_after), Box::new(steps_before)).simplify();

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
    let had_early_exit =
        matches!(flow, Some(Flow::Break(_) | Flow::Continue(_))) || body_has_loop_exit(body, label);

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
            let combined = SExpr::Add(Box::new(info.len_expr.clone()), Box::new(total)).simplify();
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
        // member sum: pre + Sum(it, 0, T-1, delta_member(it)).
        if let Some(d) = accum.member.get(&id) {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(d.clone()),
            }
            .simplify();
            let combined =
                SExpr::Add(Box::new(info.member_delta_expr.clone()), Box::new(total)).simplify();
            info.member_delta_expr = combined.clone();
            info.member_delta = combined.eval_interval(&state.var_ranges);
        }
        state.allocs.insert(id, info);
    }
    // Fold inner totals into the parent accumulator (this loop is one
    // iteration of any enclosing loop).
    if let Some(parent) = state.delta_stack.last_mut() {
        for (id, d) in &accum.len {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(d.clone()),
            }
            .simplify();
            parent
                .len
                .entry(*id)
                .and_modify(|e| *e = SExpr::Add(Box::new(e.clone()), Box::new(total.clone())))
                .or_insert(total);
        }
        for (id, d) in &accum.member {
            let total = SExpr::Sum {
                index: it_var.clone(),
                lo: Box::new(SExpr::Const(0)),
                hi: Box::new(sum_hi.clone()),
                body: Box::new(d.clone()),
            }
            .simplify();
            parent
                .member
                .entry(*id)
                .and_modify(|e| *e = SExpr::Add(Box::new(e.clone()), Box::new(total.clone())))
                .or_insert(total);
        }
    }
    state.refresh_peak_bytes();

    // --- Post-loop world ---------------------------------------------
    widen_post_state(
        state,
        &pre,
        &it_var,
        &it_env,
        &trip.expr,
        had_early_exit,
        &dirty_keys,
        function,
    );
    // steps: pre + Sum(it, 0, T-1, per_iter).
    let total_steps = SExpr::Sum {
        index: it_var.clone(),
        lo: Box::new(SExpr::Const(0)),
        hi: Box::new(sum_hi),
        body: Box::new(per_iter_steps),
    }
    .simplify();
    state.steps = SExpr::Add(Box::new(pre.steps.clone()), Box::new(total_steps));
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
    state.values.insert(phi, AbsValue::scalar(range, expr));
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
    state.steps = SExpr::Add(Box::new(state.steps.clone()), Box::new(SExpr::unknown()));
    state.iters = SExpr::Add(Box::new(state.iters.clone()), Box::new(SExpr::unknown()));
    // break/continue are consumed by the loop; return/abort propagate.
    match flow {
        Some(Flow::Return | Flow::Abort) => state.flow = flow,
        _ => state.flow = None,
    }
}

/// Post-loop widening for the bounded path: substitute `it → T-1` in
/// surviving exprs (clean exits only), widen iteration ranges, widen
/// recurrence-dirty memory cells, then join with the pre-state.
#[allow(clippy::too_many_arguments)]
fn widen_post_state(
    state: &mut AbsState,
    pre: &AbsState,
    it_var: &str,
    it_env: &BTreeMap<String, ScalarRange>,
    t_expr: &SExpr,
    had_early_exit: bool,
    dirty_keys: &HashSet<PlaceKey>,
    function: &Function,
) {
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
                expr.subst(&BTreeMap::from([(
                    it_var.to_owned(),
                    SExpr::Sub(Box::new(t_expr.clone()), Box::new(SExpr::Const(1))),
                )]))
            };
        } else if !unchanged {
            // Body-produced value not depending on `it`: it may still
            // vary across iterations through memory reads — widen the
            // range to the type bound and drop the expr.
            if let Some(vi) = function.values.get(vid.0 as usize) {
                let ty_range = scalar_range_of(&vi.ty);
                *range = range.join(&ty_range);
            }
            *expr = SExpr::unknown();
        }
    }
    state.values = new_values;

    // mem: written cells get the same treatment; dirty cells (read
    // while their skeleton is written → recurrence) widen to type range.
    let mut new_mem = state.mem.clone();
    for (key, abs) in &mut new_mem {
        let AbsValue::Scalar { range, expr } = abs else {
            continue;
        };
        let skel = key.skeleton();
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
                expr.subst(&BTreeMap::from([(
                    it_var.to_owned(),
                    SExpr::Sub(Box::new(t_expr.clone()), Box::new(SExpr::Const(1))),
                )]))
            };
        }
    }
    state.mem = new_mem;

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
