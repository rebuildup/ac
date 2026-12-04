//! Structured abstract interpreter over [`ac_frontend::Block`] trees.
//!
//! # Execution model
//!
//! [`Executor::exec_block`] walks instructions in order, threading an
//! [`AbsState`]. Value-producing instructions write [`AbsValue`]s into
//! `state.values`; `Read`/`Store`/`Drop` operate on normalized
//! [`PlaceKey`] cells in `state.mem`; `If`/`Match` arms execute on cloned
//! states and join may-wise; `Loop` is handled by [`crate::loopbound`]
//! machinery (symbolic single-pass + trip-count summation).
//!
//! # Def-use index
//!
//! [`DefMaps`] is a per-function map `ValueId → Def` built by a single
//! recursive walk. It lets the interpreter (and the loop-bound analysis)
//! inspect how any value was produced without re-walking blocks: guard
//! comparisons, induction updates, and loop-invariance checks all query
//! it. [`Def`] is a *lightweight projection* of [`InstrKind`] — it keeps
//! operands and semantics, drops spans/effects.
//!
//! # Cost accounting
//!
//! Every executed instruction adds `1` to `state.steps`; every loop adds
//! its trip count to `state.iters`. Inside a symbolic loop pass the
//! per-iteration cost is `end.steps - start.steps` (an [`SExpr`] that may
//! contain the iteration variable); the loop driver multiplies it by the
//! trip count via [`SExpr::Sum`]. Calls to analyzable functions inline
//! their summary's cost expression (parameters substituted by argument
//! expressions); unanalyzable calls contribute `Unknown`.
//!
//! # Non-local exits
//!
//! [`Flow`] signals (`break`/`continue`/`return`/`abort`) stop block
//! execution early. `break`/`continue` carry their target [`Label`]; the
//! innermost enclosing [`crate::loopbound::exec_loop`] consumes matching
//! signals, others propagate outward.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use ac_frontend::{
    AggregateKind, BinaryOp, Block, CallTarget, CastSemantics, ConstValue, Function, FunctionId,
    Instr, InstrKind, MatchArm, OpSemantics, OverflowPolicy, Place, Projection, Type, UnaryOp,
    ValueId,
};

use crate::analyze::Analyzer;
use crate::domain::{AbsValue, AllocId, AllocInfo, AllocKind, PlaceKey, PlaceProj};
use crate::library;
use crate::range::ScalarRange;
use crate::sexpr::SExpr;
use crate::state::{AbsState, Flow};

/// A lightweight def-use projection of one value-producing instruction.
#[derive(Debug, Clone)]
pub enum Def {
    /// `Const` instruction.
    Const(ConstValue),
    /// `Unary` instruction.
    Unary {
        /// Operator.
        op: UnaryOp,
        /// Operand.
        operand: ValueId,
        /// Semantics.
        semantics: OpSemantics,
    },
    /// `Binary` instruction.
    Binary {
        /// Operator.
        op: BinaryOp,
        /// Left operand.
        lhs: ValueId,
        /// Right operand.
        rhs: ValueId,
        /// Semantics.
        semantics: OpSemantics,
    },
    /// `Cast` instruction.
    Cast {
        /// Operand.
        operand: ValueId,
        /// Target type.
        to: Type,
        /// Cast semantics.
        semantics: CastSemantics,
    },
    /// `Aggregate` construction.
    Aggregate {
        /// What is constructed.
        kind: AggregateKind,
        /// Element/field values.
        fields: Vec<ValueId>,
    },
    /// `Project` instruction.
    Project {
        /// Base value.
        base: ValueId,
        /// Projection step.
        projection: Projection,
    },
    /// `Read` instruction.
    Read {
        /// Place read.
        place: Place,
    },
    /// `Ref` instruction (address-of).
    Ref {
        /// Place whose address is taken.
        place: Place,
    },
    /// `Call` instruction.
    Call {
        /// Call target.
        target: CallTarget,
        /// Arguments.
        args: Vec<ValueId>,
    },
    /// `Phi` instruction.
    Phi {
        /// `(value, edge)` inputs.
        inputs: Vec<(ValueId, ac_frontend::PhiEdge)>,
    },
    /// `Opaque` instruction.
    Opaque {
        /// Producer operation id.
        operation: String,
        /// Resolved external call `(path, args)` when the opaque op
        /// embeds one — needed to recognize iterator `next` calls and
        /// `*_with_overflow` intrinsics syntactically.
        call: Option<(String, Vec<ValueId>)>,
    },
}

/// Per-function def-use index.
#[derive(Debug, Default)]
pub struct DefMaps {
    /// `ValueId` → producing instruction's [`Def`].
    pub defs: HashMap<ValueId, Def>,
}

impl DefMaps {
    /// Builds the index for `function`.
    #[must_use]
    pub fn build(function: &Function) -> Self {
        let mut maps = Self::default();
        collect_block(&function.body, &mut maps);
        maps
    }

    /// The [`Def`] producing `value`, if any.
    #[must_use]
    pub fn get(&self, value: ValueId) -> Option<&Def> {
        self.defs.get(&value)
    }
}

fn collect_block(block: &Block, maps: &mut DefMaps) {
    for instr in &block.instrs {
        if let Some(produces) = instr.produces {
            let def = match &instr.kind {
                InstrKind::Const { value } => Def::Const(value.clone()),
                InstrKind::Unary {
                    op,
                    operand,
                    semantics,
                } => Def::Unary {
                    op: *op,
                    operand: *operand,
                    semantics: semantics.clone(),
                },
                InstrKind::Binary {
                    op,
                    lhs,
                    rhs,
                    semantics,
                } => Def::Binary {
                    op: *op,
                    lhs: *lhs,
                    rhs: *rhs,
                    semantics: semantics.clone(),
                },
                InstrKind::Cast {
                    operand,
                    to,
                    semantics,
                } => Def::Cast {
                    operand: *operand,
                    to: to.clone(),
                    semantics: *semantics,
                },
                InstrKind::Aggregate { kind, fields } => Def::Aggregate {
                    kind: kind.clone(),
                    fields: fields.clone(),
                },
                InstrKind::Project { base, projection } => Def::Project {
                    base: *base,
                    projection: projection.clone(),
                },
                InstrKind::Read { place } => Def::Read {
                    place: place.clone(),
                },
                InstrKind::Ref { place } => Def::Ref {
                    place: place.clone(),
                },
                InstrKind::Call { target, args } => Def::Call {
                    target: target.clone(),
                    args: args.clone(),
                },
                InstrKind::Phi { inputs } => Def::Phi {
                    inputs: inputs.iter().map(|i| (i.value, i.edge)).collect(),
                },
                InstrKind::Opaque { op } => Def::Opaque {
                    operation: op.operation.clone(),
                    call: op.call.as_ref().and_then(|c| match &c.target {
                        CallTarget::External { path, .. } => Some((path.clone(), c.args.clone())),
                        _ => None,
                    }),
                },
                _ => continue,
            };
            maps.defs.insert(produces, def);
        }
        match &instr.kind {
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                collect_block(then_block, maps);
                if let Some(else_block) = else_block {
                    collect_block(else_block, maps);
                }
            }
            InstrKind::Loop { body, .. } => collect_block(body, maps),
            InstrKind::Match { arms, .. } => {
                for arm in arms {
                    collect_block(&arm.body, maps);
                }
            }
            _ => {}
        }
    }
}

/// Executes one function body to completion (or first non-local exit),
/// returning the final abstract state.
pub fn exec_function(analyzer: &mut Analyzer, fid: FunctionId) -> AbsState {
    let program = analyzer.program;
    let function = &program.functions[fid.0 as usize];
    let defs = analyzer.defs_of(fid);
    let mut state = AbsState::new(function);
    state.expr_cap = analyzer.budget.max_expr_nodes;
    exec_block(analyzer, function, &defs, &function.body, &mut state);
    state
}

/// Executes `block` instruction-by-instruction until completion or a
/// non-local [`Flow`]. Returns the flow signal (or `None` on fallthrough).
pub fn exec_block(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    block: &Block,
    state: &mut AbsState,
) -> Option<Flow> {
    for instr in &block.instrs {
        if state.flow.is_some() || state.analysis_aborted {
            break;
        }
        exec_instr(analyzer, function, defs, instr, state);
        // Cost: one abstract step per executed instruction. Move the
        // accumulator into the `Add` instead of deep-cloning it — the
        // resulting tree is identical but the update is O(1) (issue
        // #202: the clone made every instruction O(|steps|)). Skipped
        // once the budget aborted the state: `degrade` already set
        // `steps`/`iters` to `Unknown` and an `Add` here would
        // resurrect a precise-looking expr.
        if !state.analysis_aborted {
            let prev = std::mem::replace(&mut state.steps, SExpr::Const(0));
            state.steps = SExpr::Add(Box::new(prev), Box::new(SExpr::Const(1)));
        }
        // Budget: charge the instruction, then cap the produced value's
        // expression — the single choke point covering every
        // value-producing instruction kind.
        analyzer.charge_instr(state);
        analyzer.check_state_size(state);
        if let Some(id) = instr.produces {
            refine_produced_scalar(state, function, id);
            let cap = state.expr_cap;
            let mut hit = false;
            if let Some(abs) = state.values.get_mut(&id) {
                hit = crate::state::cap_abs_free(abs, cap);
            }
            if hit {
                state.mark_expr_cap_hit();
            }
        }
    }
    state.flow.take()
}

/// Upgrades an under-precise produced [`AbsValue`] to a fresh symbolic
/// variable when the declared value type is scalar (int/bool/char).
///
/// Producers that cannot name the value — opaque/external calls,
/// `unwrap`-family payloads, unanalyzable callees, reads of cells whose
/// content is `Unknown`, φ-joins of disagreeing exprs — yield either
/// [`AbsValue::Unknown`] or `Scalar { expr: Unknown }`. For a scalar
/// declared type that throws away the one thing trip-count recovery
/// needs: `for _ in 0..n` where `n` is input-derived (often through a
/// generic helper like `fn next<T>(&mut self) -> T`, whose lowered
/// return type is `Type::Opaque`) collapses to `IterRange { end:
/// Unknown }` and the loop is unanalyzable.
///
/// The repair gives the value a fresh `sym{n}` variable over its range
/// — the same treatment function parameters get in
/// [`AbsState::new`] — registered in `var_ranges` so interval
/// evaluation stays finite. This is sound: the variable ranges over the
/// whole (or already-established) domain, so every consumer still sees
/// a sound over-approximation; precision improves because expressions
/// keep a `Var` leaf instead of `Unknown` (issue #217).
///
/// Applied uniformly at the `exec_block` produce choke point so every
/// instruction kind benefits; values with a known expr or a
/// non-scalar declared type are untouched.
fn refine_produced_scalar(state: &mut AbsState, function: &Function, id: ValueId) {
    let Some(ty) = function.values.get(id.0 as usize).map(|v| v.ty.clone()) else {
        return;
    };
    if !matches!(ty, Type::Int(_) | Type::Bool | Type::Char) {
        return;
    }
    let ty_range = crate::state::scalar_range_of(&ty);
    let (range, needs_var) = match state.values.get(&id) {
        Some(AbsValue::Scalar { range, expr }) => {
            // Clamp to the declared type's range: joins/widening can
            // leave `full` behind, but a `usize`-typed value can never
            // exceed `usize::MAX` — intersecting is always sound and
            // keeps downstream trip-count ranges finite (issue #217).
            (range.meet(&ty_range), expr.is_unknown())
        }
        Some(AbsValue::Unknown) | None => (ty_range, true),
        _ => return,
    };
    if !needs_var {
        // Keep the tightened range even when the expr is known —
        // consumers read `.range` directly.
        if let Some(AbsValue::Scalar { range: old, .. }) = state.values.get(&id) {
            if *old != range {
                if let Some(AbsValue::Scalar { expr, .. }) = state.values.get(&id) {
                    let expr = expr.clone();
                    state.values.insert(id, AbsValue::scalar(range, expr));
                }
            }
        }
        return;
    }
    let name = state.fresh_sym_var(range.clone());
    // Record which parameters the abstracted value derives from so
    // summary substitution keeps real provenance — never an
    // all-arguments assumption (#350).
    let deps = state.value_arg_deps(id);
    if !deps.is_empty() {
        state.var_arg_deps.insert(name.clone(), deps);
    }
    // Anchor the variable to the instruction that introduced the
    // value's content (propagated through store/load — typically the
    // input-read call site) rather than the use that first demanded a
    // symbolic expr, so spec correlation can join it to the binding
    // event's `entry_call_span` (#289).
    if let Some(span) = state.value_origins.get(&id).copied() {
        state.var_origins.insert(name.clone(), span);
    }
    state
        .values
        .insert(id, AbsValue::scalar(range, SExpr::var(name)));
}

/// Executes a single instruction.
#[allow(clippy::too_many_lines)] // one arm per InstrKind is the clearest form
pub fn exec_instr(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    instr: &Instr,
    state: &mut AbsState,
) {
    state.current_span = Some(instr.span);
    // Effect hygiene: unknown effects poison cost claims downstream.
    if instr.effects.has_unknown() {
        state.unknown_effects = true;
    }
    match &instr.kind {
        InstrKind::Const { value } => {
            let abs = const_value(value);
            if let Some(id) = instr.produces {
                state.values.insert(id, abs);
            }
        }
        InstrKind::Unary {
            op,
            operand,
            semantics,
        } => {
            let result = exec_unary(*op, *operand, semantics, state);
            if let Some(id) = instr.produces {
                state.values.insert(id, result);
                inherit_operand_origin(state, &[*operand], id);
            }
        }
        InstrKind::Binary {
            op,
            lhs,
            rhs,
            semantics,
        } => {
            let result = exec_binary(*op, *lhs, *rhs, semantics, state, defs, instr);
            if let Some(id) = instr.produces {
                state.values.insert(id, result);
                inherit_operand_origin(state, &[*lhs, *rhs], id);
            }
        }
        InstrKind::Cast {
            operand,
            to,
            semantics,
        } => {
            let result = exec_cast(*operand, to, *semantics, state);
            if let Some(id) = instr.produces {
                state.values.insert(id, result);
                inherit_operand_origin(state, &[*operand], id);
            }
        }
        InstrKind::Aggregate { kind, fields } => {
            let result = exec_aggregate(kind, fields, state, function);
            if let Some(id) = instr.produces {
                state.values.insert(id, result);
                inherit_operand_origin(state, fields, id);
            }
        }
        InstrKind::Project { base, projection } => {
            let result = exec_project(*base, projection, state);
            if let Some(id) = instr.produces {
                state.values.insert(id, result);
                inherit_operand_origin(state, &[*base], id);
            }
        }
        InstrKind::Ref { place } => {
            let key = place_key_full(state, defs, place);
            let abs = AbsValue::Ref(key.clone());
            if let Some(id) = instr.produces {
                state.values.insert(id, abs);
                // A reference denotes its referent's content: anchor
                // derived quantities to where that content originated
                // (#289).
                if let Some(span) = state.place_content_origin(&key) {
                    state.value_origins.insert(id, span);
                }
                let arg_deps = state.place_arg_deps(&key);
                state.record_value_deps(id, arg_deps);
            }
        }
        InstrKind::Read { place } => {
            let key = place_key_full(state, defs, place);
            // Recurrence detection: reading a place whose skeleton is
            // written by any enclosing loop body marks that loop level
            // dirty (the single symbolic pass cannot solve the
            // recurrence; the loop epilogue widens the cell). The
            // *resolved* cell is what is actually observed.
            let resolved = state.resolve_place(&key);
            let skel = match &resolved {
                crate::state::PlaceTarget::Cell(k) => k.skeleton(),
                _ => key.skeleton(),
            };
            for i in 0..state.write_stack.len() {
                if state.write_stack[i]
                    .iter()
                    .any(|w| skeleton_aliases(w, &skel))
                {
                    state.dirty_stack[i].insert(skel.clone());
                }
            }
            // The read result inherits the stored content's origin
            // (e.g. the input-read call site) so variables minted for
            // it anchor to where the content was introduced, not to
            // this load (#289).
            let origin = state.place_content_origin(&key);
            let arg_deps = state.place_arg_deps(&key);
            let value = match resolved {
                crate::state::PlaceTarget::Cell(k) => {
                    state.cell(&k).unwrap_or_else(AbsValue::unknown)
                }
                crate::state::PlaceTarget::Member { alloc, index } => {
                    AbsValue::Member { alloc, index }
                }
                crate::state::PlaceTarget::Unknown => AbsValue::unknown(),
            };
            if let Some(id) = instr.produces {
                state.values.insert(id, value);
                if let Some(span) = origin {
                    state.value_origins.insert(id, span);
                }
                state.record_value_deps(id, arg_deps);
            }
        }
        InstrKind::Store { place, value } => {
            exec_store(place, *value, state, defs, function);
        }
        InstrKind::Drop { place } => {
            exec_drop(place, state, defs);
        }
        InstrKind::Call { target, args } => {
            exec_call(analyzer, function, target, args, instr, state);
        }
        InstrKind::If {
            cond,
            then_block,
            else_block,
        } => {
            exec_if(
                analyzer,
                function,
                defs,
                *cond,
                then_block,
                else_block.as_ref(),
                state,
            );
        }
        InstrKind::Loop { label, kind, body } => {
            crate::loopbound::exec_loop(
                analyzer, function, defs, *label, kind, body, state, instr.span,
            );
        }
        InstrKind::Match { scrutinee, arms } => {
            exec_match(analyzer, function, defs, *scrutinee, arms, state);
        }
        InstrKind::Break { target } => {
            state.flow = Some(Flow::Break(*target));
        }
        InstrKind::Continue { target } => {
            state.flow = Some(Flow::Continue(*target));
        }
        InstrKind::Return { .. } => {
            state.flow = Some(Flow::Return);
        }
        InstrKind::Abort { .. } => {
            state.may_abort = true;
            state.flow = Some(Flow::Abort);
        }
        InstrKind::Phi { inputs } => {
            if let Some(id) = instr.produces {
                let result = exec_phi(id, inputs, state);
                state.values.insert(id, result);
                let arg_deps = inputs
                    .iter()
                    .flat_map(|i| state.value_arg_deps(i.value))
                    .collect();
                state.record_value_deps(id, arg_deps);
                // A φ merges values from distinct control-flow edges;
                // its provenance is the shared content origin of the
                // bearing inputs (constant inputs do not vote), under
                // the same unanimity rule as other operators (#390).
                let input_ids: Vec<ValueId> = inputs.iter().map(|i| i.value).collect();
                inherit_operand_origin(state, &input_ids, id);
            }
        }
        InstrKind::Opaque { op } => {
            exec_opaque(function, op, instr, state);
        }
    }
    // Default content origin: the producing instruction itself. `Read`
    // pre-seeds an inherited origin above, which `or_insert` preserves;
    // input-read calls therefore anchor minted variables to the read
    // site (#289).
    if let Some(id) = instr.produces {
        state.value_origins.entry(id).or_insert(instr.span);
        // Generic may-dependency propagation: the produced value may
        // derive from any operand's parameter dependencies. Union-only
        // — over-approximation is sound and only makes downstream
        // arg-dependency origin resolution more conservative (#350).
        let arg_deps = instr_operand_ids(&instr.kind)
            .iter()
            .flat_map(|&o| state.value_arg_deps(o))
            .collect();
        state.merge_value_deps(id, arg_deps);
    }
}

/// SSA values an instruction reads directly — the operand set for the
/// generic dependency merge in [`exec_instr`] (#350). Place-bearing
/// kinds (`Ref`/`Read`/`Store`/`Drop`) resolve content dependencies
/// through [`AbsState::place_arg_deps`] at their own sites instead.
fn instr_operand_ids(kind: &InstrKind) -> Vec<ValueId> {
    match kind {
        InstrKind::Unary { operand, .. }
        | InstrKind::Cast { operand, .. }
        | InstrKind::Project { base: operand, .. } => vec![*operand],
        InstrKind::Binary { lhs, rhs, .. } => vec![*lhs, *rhs],
        InstrKind::Aggregate { fields, .. } => fields.clone(),
        InstrKind::Call { args, .. } => args.clone(),
        InstrKind::Opaque { op } => op.call.as_ref().map_or_else(Vec::new, |c| c.args.clone()),
        InstrKind::Match { scrutinee, .. }
        | InstrKind::If {
            cond: scrutinee, ..
        } => {
            vec![*scrutinee]
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------
// Scalar evaluation helpers
// ---------------------------------------------------------------------

/// The [`AbsValue`] of a `Const` instruction.
fn const_value(value: &ConstValue) -> AbsValue {
    match value {
        ConstValue::Int { ty, value } => {
            let v = value.as_i128();
            let range = match v {
                Some(v) => ScalarRange::point(v),
                None => ScalarRange::of_type(*ty),
            };
            AbsValue::scalar(range, v.map_or_else(SExpr::unknown, SExpr::Const))
        }
        ConstValue::Bool(b) => AbsValue::scalar(
            ScalarRange::point(i128::from(*b)),
            SExpr::Const(i128::from(*b)),
        ),
        ConstValue::Char(c) => {
            let v = i128::from(*c as u32);
            AbsValue::scalar(ScalarRange::point(v), SExpr::Const(v))
        }
        _ => AbsValue::unknown(),
    }
}

/// Reads the scalar `(range, expr)` of `value`, or `None` for
/// non-scalars/unknowns.
pub(crate) fn scalar_of(state: &AbsState, value: ValueId) -> Option<(ScalarRange, SExpr)> {
    match state.values.get(&value) {
        Some(AbsValue::Scalar { range, expr }) => Some((range.clone(), expr.clone())),
        _ => None,
    }
}

/// Resolves a constant integer `ValueId` (for place index normalization).
pub(crate) fn const_index(state: &AbsState, defs: &DefMaps, value: ValueId) -> Option<i128> {
    if let Some((range, _)) = scalar_of(state, value) {
        if let Some(v) = range.point_value() {
            return Some(v);
        }
    }
    match defs.get(value) {
        Some(Def::Const(ConstValue::Int { value, .. })) => value.as_i128(),
        Some(Def::Const(ConstValue::Bool(b))) => Some(i128::from(*b)),
        _ => None,
    }
}

/// Normalizes an IR [`Place`] to a [`PlaceKey`].
#[must_use]
pub fn place_key(state: &AbsState, place: &Place) -> PlaceKey {
    PlaceKey::of(place, &|v| const_index(state, &DefMaps::default(), v))
}

/// [`PlaceKey`] with index resolution against the live state/defs.
#[must_use]
pub fn place_key_full(state: &AbsState, defs: &DefMaps, place: &Place) -> PlaceKey {
    PlaceKey::of(place, &|v| const_index(state, defs, v))
}

// ---------------------------------------------------------------------
// Arithmetic
// ---------------------------------------------------------------------

/// Interval arithmetic helpers on `(range, expr)` operand pairs.
fn operands(
    state: &AbsState,
    lhs: ValueId,
    rhs: ValueId,
) -> (ScalarRange, ScalarRange, SExpr, SExpr) {
    let (lr, le) = scalar_of(state, lhs).unwrap_or_else(|| (ScalarRange::full(), SExpr::unknown()));
    let (rr, re) = scalar_of(state, rhs).unwrap_or_else(|| (ScalarRange::full(), SExpr::unknown()));
    (lr, rr, le, re)
}

/// Executes a `Unary` instruction.
fn exec_unary(
    op: UnaryOp,
    operand: ValueId,
    semantics: &OpSemantics,
    state: &mut AbsState,
) -> AbsValue {
    let Some((range, expr)) = scalar_of(state, operand) else {
        return AbsValue::unknown();
    };
    match semantics {
        OpSemantics::Int(int) => {
            let ty_range = ScalarRange::of_type(int.ty);
            match op {
                UnaryOp::Neg => {
                    let neg = neg_range(&range);
                    // `-MIN` overflows under panicking semantics.
                    if int.overflow == OverflowPolicy::Panicking
                        && ty_range.lo.is_some_and(|m| range.contains(m))
                    {
                        state.may_abort = true;
                    }
                    AbsValue::scalar(
                        neg.meet(&ty_range),
                        SExpr::Sub(Box::new(SExpr::Const(0)), Box::new(expr)),
                    )
                }
                UnaryOp::Not => AbsValue::scalar(ty_range, SExpr::unknown()),
            }
        }
        _ => AbsValue::unknown(),
    }
}

/// `-x` interval: negate and swap endpoints. `checked_neg` widens
/// `i128::MIN` to an unbounded endpoint — `saturating_neg` would clamp
/// it back to `i128::MIN`, a finite endpoint *below* the true bound
/// (issue #241).
fn neg_range(range: &ScalarRange) -> ScalarRange {
    ScalarRange::between(
        range.hi.and_then(i128::checked_neg),
        range.lo.and_then(i128::checked_neg),
    )
}

/// Executes a `Binary` instruction, returning the produced [`AbsValue`].
/// May set `state.may_abort` on reachable panics — takes `&mut` via the
/// caller-visible flags object.
fn exec_binary(
    op: BinaryOp,
    lhs: ValueId,
    rhs: ValueId,
    semantics: &OpSemantics,
    state: &mut AbsState,
    _defs: &Rc<DefMaps>,
    _instr: &Instr,
) -> AbsValue {
    match semantics {
        OpSemantics::Int(int) => exec_binary_int(op, lhs, rhs, *int, state),
        OpSemantics::Compare => exec_compare(op, lhs, rhs, state),
        _ => AbsValue::unknown(),
    }
}

/// Integer binary op with interval arithmetic, overflow/panic checks,
/// and symbolic expressions where exact.
#[allow(clippy::too_many_lines)] // per-op cases are clearer inline than a table
fn exec_binary_int(
    op: BinaryOp,
    lhs: ValueId,
    rhs: ValueId,
    int: ac_frontend::IntSemantics,
    state: &mut AbsState,
) -> AbsValue {
    let (lr, rr, le, re) = operands(state, lhs, rhs);
    let ty_range = ScalarRange::of_type(int.ty);
    let panicking = int.overflow == OverflowPolicy::Panicking;

    // Trap checks (independent of result precision).
    match op {
        BinaryOp::Div | BinaryOp::Rem => {
            if rr.contains(0) {
                state.may_abort = true; // division by zero
            }
            // INT_MIN / -1 overflow.
            if let Some(min) = ty_range.lo {
                if lr.contains(min) && rr.contains(-1) {
                    state.may_abort = true;
                }
            }
        }
        BinaryOp::Shl | BinaryOp::Shr => {
            let bits = i128::from(int.ty.bits());
            if (rr.hi.is_none_or(|hi| hi >= bits) || rr.lo.is_none_or(|lo| lo < 0)) && panicking {
                state.may_abort = true;
            }
        }
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul if panicking => {
            let raw = match op {
                BinaryOp::Add => lr.add(&rr),
                BinaryOp::Sub => lr.sub(&rr),
                _ => lr.mul(&rr),
            };
            // Overflow is reachable iff the mathematical result range
            // is not contained in the type range.
            if !range_within(&raw, &ty_range) {
                state.may_abort = true;
            }
        }
        _ => {}
    }

    // Result range + expr.
    let (range, expr) = match op {
        BinaryOp::Add => {
            let r = lr.add(&rr);
            let e = if le.is_unknown() || re.is_unknown() {
                SExpr::unknown()
            } else {
                SExpr::Add(Box::new(le), Box::new(re))
            };
            (r, e)
        }
        BinaryOp::Sub => {
            let r = lr.sub(&rr);
            let e = if le.is_unknown() || re.is_unknown() {
                SExpr::unknown()
            } else {
                SExpr::Sub(Box::new(le), Box::new(re))
            };
            (r, e)
        }
        BinaryOp::Mul => {
            let r = lr.mul(&rr);
            let e = if le.is_unknown() || re.is_unknown() {
                SExpr::unknown()
            } else {
                SExpr::Mul(Box::new(le), Box::new(re))
            };
            (r, e)
        }
        BinaryOp::Div => {
            // Rust `/` truncates toward zero. Interval division is only
            // precise when the denominator is strictly positive; the
            // general case (sign-changing or negative denominator) uses
            // the full type range. `floor` in SExpr agrees with trunc
            // division only for non-negative operands.
            let nonnegative =
                lr.is_nonnegative() && rr.is_nonnegative() && rr.lo.is_some_and(|l| l > 0);
            if nonnegative {
                (lr.div_floor_pos(&rr), div_expr(&le, &re))
            } else {
                // Truncating interval division: min/max over corners.
                let r = trunc_div_interval(&lr, &rr).unwrap_or_else(|| ty_range.clone());
                (r, SExpr::unknown())
            }
        }
        BinaryOp::Rem => {
            // |a % b| < |b|; bound by denominator magnitude.
            let bound = rr
                .hi
                .map(i128::abs)
                .into_iter()
                .chain(rr.lo.map(i128::abs))
                .max()
                .unwrap_or(i128::MAX);
            let r = if bound == i128::MAX {
                ty_range.clone()
            } else {
                ScalarRange::between(
                    Some(-bound.saturating_add(1)),
                    Some(bound.saturating_sub(1)),
                )
                .meet(&ty_range)
            };
            (r, SExpr::unknown())
        }
        BinaryOp::Shl => {
            if let Some(k) = rr.point_value() {
                // 2^k must fit i128 and k < bit width for a precise shift.
                if (0..i128::from(int.ty.bits()).min(127)).contains(&k) {
                    let shift = u32::try_from(k).expect("shift amount checked < 128");
                    let factor = 1i128 << shift;
                    let r = lr.mul(&ScalarRange::point(factor)).meet(&ty_range);
                    let e = if le.is_unknown() {
                        SExpr::unknown()
                    } else {
                        SExpr::Mul(Box::new(le), Box::new(SExpr::Const(factor)))
                    };
                    (r, e)
                } else {
                    (ty_range.clone(), SExpr::unknown())
                }
            } else {
                (ty_range.clone(), SExpr::unknown())
            }
        }
        BinaryOp::Shr => (ty_range.clone(), SExpr::unknown()),
        BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
            (ty_range.clone(), SExpr::unknown())
        }
        _ => unreachable!("compare ops handled by exec_compare"),
    };

    // Wrapping semantics: the mathematical result is reduced mod 2^bits;
    // the surviving value always lies in the type range.
    let range = if int.overflow == OverflowPolicy::Wrapping {
        ty_range.clone()
    } else {
        range.meet(&ty_range)
    };
    // For wrapping ops the symbolic expr (unwrapped math) is not the
    // stored value unless operands are constant — drop it unless the
    // range stayed exact (point ranges propagate through meet anyway).
    let expr = if int.overflow == OverflowPolicy::Wrapping && !range.is_point() {
        SExpr::unknown()
    } else {
        expr
    };
    AbsValue::scalar(range, expr)
}

/// `floor(a/b)` expr when both sides are known, else `Unknown`.
fn div_expr(a: &SExpr, b: &SExpr) -> SExpr {
    if a.is_unknown() || b.is_unknown() {
        SExpr::unknown()
    } else {
        SExpr::DivFloor(Box::new(a.clone()), Box::new(b.clone()))
    }
}

/// Truncating (toward-zero) interval division for sign-changing
/// denominators. Returns `None` when the denominator contains 0 (the
/// result is then only bounded by the type).
fn trunc_div_interval(a: &ScalarRange, b: &ScalarRange) -> Option<ScalarRange> {
    if b.contains(0) || b.lo.is_none() || b.hi.is_none() || a.lo.is_none() || a.hi.is_none() {
        return None;
    }
    let (alo, ahi, blo, bhi) = (a.lo?, a.hi?, b.lo?, b.hi?);
    let mut lo = i128::MAX;
    let mut hi = i128::MIN;
    for &x in &[alo, ahi] {
        for &y in &[blo, bhi] {
            // i128::MIN / -1 overflows — bail to the caller's fallback.
            if x == i128::MIN && y == -1 {
                return None;
            }
            let q = x / y;
            lo = lo.min(q);
            hi = hi.max(q);
        }
    }
    Some(ScalarRange::between(Some(lo), Some(hi)))
}

/// Whether every value of `r` lies inside `bound`.
fn range_within(r: &ScalarRange, bound: &ScalarRange) -> bool {
    if r.empty {
        return true;
    }
    let lo_ok = match (r.lo, bound.lo) {
        (Some(l), Some(bl)) => l >= bl,
        (None, Some(_)) => false,
        _ => true,
    };
    let hi_ok = match (r.hi, bound.hi) {
        (Some(h), Some(bh)) => h <= bh,
        (None, Some(_)) => false,
        _ => true,
    };
    lo_ok && hi_ok
}

/// Comparison ops → `bool` result with interval-based constant folding.
#[allow(clippy::similar_names)] // eval_lt/eval_le are a deliberate pair
fn exec_compare(op: BinaryOp, lhs: ValueId, rhs: ValueId, state: &AbsState) -> AbsValue {
    let (lr, rr, _, _) = operands(state, lhs, rhs);
    // Helper: strict `a < b` is certainly false when a.lo >= b.hi,
    // certainly true when a.hi < b.lo.
    let eval_lt = |a: &ScalarRange, b: &ScalarRange| -> Option<bool> {
        match (a.lo, b.hi) {
            (Some(al), Some(bh)) if al >= bh => return Some(false),
            _ => {}
        }
        match (a.hi, b.lo) {
            (Some(ah), Some(bl)) if ah < bl => Some(true),
            _ => None,
        }
    };
    let eval_le = |a: &ScalarRange, b: &ScalarRange| -> Option<bool> {
        match (a.lo, b.hi) {
            (Some(al), Some(bh)) if al > bh => return Some(false),
            _ => {}
        }
        match (a.hi, b.lo) {
            (Some(ah), Some(bl)) if ah <= bl => Some(true),
            _ => None,
        }
    };
    let truth = match op {
        BinaryOp::Lt => eval_lt(&lr, &rr),
        BinaryOp::Gt => eval_lt(&rr, &lr),
        BinaryOp::Le => eval_le(&lr, &rr),
        BinaryOp::Ge => eval_le(&rr, &lr),
        BinaryOp::Eq => {
            if let (Some(al), Some(ah), Some(bl), Some(bh)) = (lr.lo, lr.hi, rr.lo, rr.hi) {
                if ah < bl || bh < al {
                    Some(false)
                } else if lr.is_point() && rr.is_point() && lr == rr {
                    Some(true)
                } else {
                    None
                }
            } else {
                None
            }
        }
        BinaryOp::Ne => match exec_compare(BinaryOp::Eq, lhs, rhs, state) {
            AbsValue::Scalar {
                range:
                    ScalarRange {
                        lo: Some(0),
                        hi: Some(0),
                        empty: false,
                    },
                ..
            } => Some(true),
            AbsValue::Scalar {
                range:
                    ScalarRange {
                        lo: Some(1),
                        hi: Some(1),
                        empty: false,
                    },
                ..
            } => Some(false),
            _ => None,
        },
        _ => None,
    };
    match truth {
        Some(b) => AbsValue::scalar(
            ScalarRange::point(i128::from(b)),
            SExpr::Const(i128::from(b)),
        ),
        None => AbsValue::scalar(ScalarRange::between(Some(0), Some(1)), SExpr::unknown()),
    }
}

/// `Cast` instruction.
fn exec_cast(operand: ValueId, to: &Type, semantics: CastSemantics, state: &AbsState) -> AbsValue {
    let Some((range, expr)) = scalar_of(state, operand) else {
        return AbsValue::unknown();
    };
    match semantics {
        CastSemantics::IntToInt { .. } => {
            let Type::Int(target) = to else {
                return AbsValue::unknown();
            };
            let target_range = ScalarRange::of_type(*target);
            // If the operand range already fits the target type the cast
            // is the identity on values; otherwise truncation makes the
            // full target range possible.
            let fits = range
                .lo
                .is_none_or(|l| target_range.lo.is_none_or(|tl| l >= tl))
                && range
                    .hi
                    .is_none_or(|h| target_range.hi.is_none_or(|th| h <= th));
            if fits {
                AbsValue::scalar(range.meet(&target_range), expr)
            } else {
                AbsValue::scalar(target_range, SExpr::unknown())
            }
        }
        _ => AbsValue::unknown(),
    }
}

// ---------------------------------------------------------------------
// Aggregates, projections, memory
// ---------------------------------------------------------------------

/// `Aggregate` construction.
fn exec_aggregate(
    kind: &AggregateKind,
    fields: &[ValueId],
    state: &mut AbsState,
    function: &Function,
) -> AbsValue {
    match kind {
        AggregateKind::Array => {
            let id = state.fresh_alloc();
            // Uniform element type recovered from the value table.
            let elem = fields.first().and_then(|f| {
                let ty = &function.values[f.0 as usize].ty;
                fields
                    .iter()
                    .all(|g| function.values[g.0 as usize].ty == *ty)
                    .then(|| ty.clone())
            });
            let info = AllocInfo::array_like(elem, fields.len() as u64);
            state.allocs.insert(id, info);
            state.alloc_multiplicity.insert(id, SExpr::Const(1));
            if !state.delta_stack.is_empty() {
                state.loop_created_allocs.insert(id);
            }
            AbsValue::Aggregate(id)
        }
        AggregateKind::Adt { path, .. } => {
            if is_vec_path(path) {
                let elem = adt_elem_type(function, fields);
                let id = state.fresh_alloc();
                let nested = elem.as_ref().is_some_and(is_vec_type);
                let mut info = if nested {
                    AllocInfo::nested(elem.clone(), ScalarRange::point(0), SExpr::Const(0))
                } else {
                    AllocInfo::vec_like(elem.clone(), ScalarRange::point(0), SExpr::Const(0))
                };
                // Fields of a Vec literal are internal — length unknown.
                info.len = ScalarRange::between(Some(0), None);
                info.len_expr = SExpr::unknown();
                info.len_ub_expr = SExpr::unknown();
                // For nested literals the initial members' lengths form
                // the family-sum base.
                if nested {
                    let mut base = SExpr::Const(0);
                    let mut base_range = ScalarRange::point(0);
                    for f in fields {
                        if let Some(AbsValue::Aggregate(cid)) = state.values.get(f) {
                            if let Some(ci) = state.allocs.get(cid) {
                                base = SExpr::Add(Box::new(base), Box::new(ci.len_expr.clone()));
                                base_range = base_range.add(&ci.len);
                            }
                        }
                    }
                    info.member_base = base;
                    info.member_base_range = base_range;
                }
                state.allocs.insert(id, info);
                state.alloc_multiplicity.insert(id, SExpr::Const(1));
                if !state.delta_stack.is_empty() {
                    state.loop_created_allocs.insert(id);
                }
                AbsValue::Aggregate(id)
            } else if is_range_path(path) {
                // `core::ops::range::Range { start, end }` — model as a
                // two-element [`AbsValue::Tuple`] of scalars so
                // `into_iter`/`next` can recover the trip-count bounds.
                AbsValue::Tuple(
                    fields
                        .iter()
                        .map(|f| {
                            scalar_of(state, *f)
                                .map_or_else(AbsValue::unknown, |(r, e)| AbsValue::scalar(r, e))
                        })
                        .collect(),
                )
            } else {
                AbsValue::unknown()
            }
        }
        AggregateKind::Tuple => AbsValue::unknown(),
    }
}

/// Whether an aggregate path is a range struct (`core::ops::range::Range`
/// or `core::ops::range::RangeInclusive`) — both lower to a
/// `{ start, end, .. }` field pair modelled as an `AbsValue::Tuple`.
#[must_use]
fn is_range_path(path: &str) -> bool {
    path == "core::ops::range::Range"
        || path.ends_with("::RangeInclusive")
        || (path.ends_with("::Range") && path.contains("range"))
}

/// Best-effort element type of an Adt-typed aggregate literal: the
/// declared type of the first field, when every field shares it. For
/// `vec![v1, v2]` with `v_i: Vec<i32>` this yields `Vec<i32>` — which is
/// what lets `Vec<Vec<T>>` literals be recognized as [`AllocKind::Nested`].
fn adt_elem_type(function: &Function, fields: &[ValueId]) -> Option<Type> {
    let first = fields.first()?;
    let ty = function.values.get(first.0 as usize)?.ty.clone();
    fields
        .iter()
        .all(|f| {
            function
                .values
                .get(f.0 as usize)
                .is_some_and(|v| v.ty == ty)
        })
        .then_some(ty)
}

/// Element type of a container-typed call result: the single `Adt`
/// type argument of the produced value's declared type (`Vec<T>` → `T`).
fn produced_elem_ty(function: &Function, instr: &Instr) -> Option<Type> {
    let id = instr.produces?;
    match &function.values.get(id.0 as usize)?.ty {
        Type::Adt { args, .. } if args.len() == 1 => Some(args[0].clone()),
        _ => None,
    }
}

/// `Project` instruction.
fn exec_project(base: ValueId, projection: &Projection, state: &mut AbsState) -> AbsValue {
    let base_value = state
        .values
        .get(&base)
        .cloned()
        .unwrap_or_else(AbsValue::unknown);
    match (&base_value, projection) {
        (AbsValue::Aggregate(id), Projection::Index(index)) => {
            let info = state.allocs.get(id);
            let is_nested = info.is_some_and(|i| matches!(i.kind, AllocKind::Nested { .. }));
            if is_nested {
                let index_expr = state
                    .values
                    .get(index)
                    .and_then(|a| match a {
                        AbsValue::Scalar { expr, .. } => Some(expr.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(SExpr::unknown);
                AbsValue::Member {
                    alloc: *id,
                    index: index_expr,
                }
            } else {
                AbsValue::unknown()
            }
        }
        // `*r` where `r` is a tracked reference: resolve the target
        // place and read its current abstract value.
        (AbsValue::Ref(key), Projection::Deref) => match state.resolve_place(key) {
            crate::state::PlaceTarget::Cell(k) => state.cell(&k).unwrap_or_else(AbsValue::unknown),
            crate::state::PlaceTarget::Member { alloc, index } => AbsValue::Member { alloc, index },
            crate::state::PlaceTarget::Unknown => AbsValue::unknown(),
        },
        // Deeper member nesting, scalar derefs, and everything else are
        // not tracked.
        _ => AbsValue::unknown(),
    }
}

/// Whether an abstract value may carry content provenance: scalars
/// with non-constant exprs, `Unknown` payloads with a recorded origin,
/// and aggregates/references — the same rule `inherit_operand_origin`
/// applies to operands (#390).
fn bears_content_origin(abs: &AbsValue, has_recorded_origin: bool) -> bool {
    match abs {
        AbsValue::Scalar { expr, .. } => !matches!(expr, SExpr::Const(_)),
        AbsValue::Unknown => has_recorded_origin,
        _ => true,
    }
}

/// `Store` instruction.
fn exec_store(
    place: &Place,
    value: ValueId,
    state: &mut AbsState,
    defs: &Rc<DefMaps>,
    function: &Function,
) {
    let key = place_key_full(state, defs, place);
    let abs = state
        .values
        .get(&value)
        .cloned()
        .unwrap_or_else(AbsValue::unknown);
    // The stored content keeps the origin of the value being written
    // (e.g. an input-read call site), propagated through later loads.
    let value_origin = state.value_origins.get(&value).copied();
    let value_deps = state.value_arg_deps(value);
    // Chase `Deref` projections through tracked references so stores
    // like `*index_ref = v` or `**pp = v` land on the real cell.
    match state.resolve_place(&key) {
        crate::state::PlaceTarget::Cell(resolved) => {
            if let Some(info) = function.values.get(value.0 as usize) {
                state.mem_tys.insert(resolved.skeleton(), info.ty.clone());
            }
            // A store may overwrite an aggregate reference: the previously
            // held allocation is *not* marked dropped (move semantics are
            // ambiguous), matching the may-analysis discipline.
            if resolved
                .path
                .iter()
                .any(|p| matches!(p, PlaceProj::IndexValue(_)))
            {
                kill_dynamic_prefix(state, &resolved);
            }
            if let Some(span) = value_origin {
                if bears_content_origin(&abs, true) {
                    state
                        .write_origins
                        .entry(resolved.skeleton())
                        .or_default()
                        .insert(span);
                }
            }
            state.mem.insert(resolved.clone(), abs);
            match value_origin {
                Some(span) => {
                    state.mem_origins.insert(resolved.clone(), span);
                }
                None => {
                    state.mem_origins.remove(&resolved);
                }
            }
            state.record_mem_deps(&resolved, value_deps);
            state.written_places.insert(resolved.skeleton());
        }
        crate::state::PlaceTarget::Member { alloc, .. } => {
            // Storing through a member reference replaces that member's
            // contents; the member's own length is untracked, so the
            // family sum may change by an unknown amount.
            member_store_unknown(state, alloc);
            state.written_places.insert(key.skeleton());
        }
        crate::state::PlaceTarget::Unknown => {
            // Unresolvable reference target (e.g. a `&mut` parameter):
            // keep the historical behavior of keying the cell by the
            // unresolved place and record the gap — param-derived
            // references cannot alias containers created in this body.
            if let Some(info) = function.values.get(value.0 as usize) {
                state.mem_tys.insert(key.skeleton(), info.ty.clone());
            }
            if let Some(span) = value_origin {
                if bears_content_origin(&abs, true) {
                    state
                        .write_origins
                        .entry(key.skeleton())
                        .or_default()
                        .insert(span);
                }
            }
            state.mem.insert(key.clone(), abs);
            match value_origin {
                Some(span) => {
                    state.mem_origins.insert(key.clone(), span);
                }
                None => {
                    state.mem_origins.remove(&key);
                }
            }
            state.record_mem_deps(&key, value_deps);
            state.written_places.insert(key.skeleton());
            state
                .coverage_gaps
                .push("store through unresolvable reference target".to_owned());
        }
    }
    state.refresh_peak_bytes();
}

/// A store through a member reference may replace the member's whole
/// contents: the family sum `sum(len(g[i]))` delta becomes unknown in
/// both directions.
fn member_store_unknown(state: &mut AbsState, id: AllocId) {
    if let Some(info) = state.allocs.get_mut(&id) {
        if matches!(info.kind, AllocKind::Nested { .. }) {
            info.member_delta = ScalarRange::full();
            info.member_delta_expr = SExpr::unknown();
        }
    }
    state.record_member_delta(id, SExpr::unknown());
}

/// Removes mem cells that a dynamic-index store may have overwritten:
/// same root, and a path sharing the static prefix up to the first
/// dynamic projection.
fn kill_dynamic_prefix(state: &mut AbsState, key: &PlaceKey) {
    let cut = key
        .path
        .iter()
        .position(|p| matches!(p, PlaceProj::IndexValue(_)))
        .unwrap_or(key.path.len());
    let prefix: Vec<PlaceProj> = key.path[..cut].to_vec();
    state
        .mem
        .retain(|k, _| !(k.root == key.root && k.path.len() > cut && k.path[..cut] == prefix[..]));
    state
        .mem_origins
        .retain(|k, _| !(k.root == key.root && k.path.len() > cut && k.path[..cut] == prefix[..]));
}

/// Whether skeleton `w` (a written place) may alias skeleton `key`
/// (a read place): either is a dynamic-aware *prefix* of the other, so
/// a write to `f` also covers reads of `f.0`, and a write to `f.0`
/// covers reads of the whole `f` cell.
pub(crate) fn skeleton_aliases(w: &PlaceKey, key: &PlaceKey) -> bool {
    fn covers(a: &PlaceKey, b: &PlaceKey) -> bool {
        a.root == b.root
            && a.path.len() <= b.path.len()
            && a.path
                .iter()
                .zip(b.path.iter())
                .all(|(x, y)| matches!(x, PlaceProj::IndexValue(_)) || x == y)
    }
    covers(w, key) || covers(key, w)
}

/// `Drop` instruction.
fn exec_drop(place: &Place, state: &mut AbsState, defs: &Rc<DefMaps>) {
    let key = place_key_full(state, defs, place);
    if let Some(AbsValue::Aggregate(id)) = state.mem.remove(&key) {
        if let Some(info) = state.allocs.get_mut(&id) {
            info.drop_seen = true;
        }
        state.refresh_peak_bytes();
    }
    state.mem_origins.remove(&key);
    state.written_places.insert(key.skeleton());
}

// ---------------------------------------------------------------------
// Control flow
// ---------------------------------------------------------------------

/// `If` instruction: executes arms on cloned states and joins.
fn exec_if(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    cond: ValueId,
    then_block: &Block,
    else_block: Option<&Block>,
    state: &mut AbsState,
) {
    let cond_range = scalar_of(state, cond).map_or_else(ScalarRange::full, |(r, _)| r);
    let may_true = !matches!(cond_range.point_value(), Some(0));
    let may_false = !matches!(cond_range.point_value(), Some(1));

    // Cost join: branch costs are non-negative, so the may-cost of the
    // join is bounded by the SUM of both arm deltas (sound over-approx
    // of max; keeps expressions readable when one arm is empty).
    let before = state.clone();
    let mut then_state = state.clone();
    let mut else_state = state.clone();

    // `Option<Option<Flow>>`: the outer `None` marks an arm that was
    // not executed (condition range excluded it); the inner `None` is
    // a fallthrough. Keeping them distinct is what lets the join below
    // tell "arm fell through" apart from "arm never ran".
    let then_flow = if may_true {
        Some(exec_block(
            analyzer,
            function,
            defs,
            then_block,
            &mut then_state,
        ))
    } else {
        None
    };
    let else_flow = if may_false {
        Some(match else_block {
            Some(b) => exec_block(analyzer, function, defs, b, &mut else_state),
            None => None,
        })
    } else {
        None
    };

    // Refine operand ranges on each arm when the condition is a simple
    // comparison (best-effort path sensitivity).
    if may_true {
        refine_cond(state_or(&mut then_state), defs, cond, true);
    }
    if may_false {
        refine_cond(state_or(&mut else_state), defs, cond, false);
    }

    // Join worlds.
    let mut joined = then_state.join(&else_state);
    // Steps/iters: sum of non-negative deltas from the pre-state.
    let d_then = sub_expr(&then_state.steps, &before.steps);
    let d_else = sub_expr(&else_state.steps, &before.steps);
    joined.steps = SExpr::Add(
        Box::new(before.steps.clone()),
        Box::new(SExpr::Add(Box::new(d_then), Box::new(d_else))),
    );
    let e = std::mem::replace(&mut joined.steps, SExpr::unknown());
    joined.steps = joined.cap_expr(e);
    let i_then = sub_expr(&then_state.iters, &before.iters);
    let i_else = sub_expr(&else_state.iters, &before.iters);
    joined.iters = SExpr::Add(
        Box::new(before.iters.clone()),
        Box::new(SExpr::Add(Box::new(i_then), Box::new(i_else))),
    );
    let e = std::mem::replace(&mut joined.iters, SExpr::unknown());
    joined.iters = joined.cap_expr(e);
    // Flow join over *executed* arms only: a path continues iff some
    // executed arm fell through; otherwise all executed arms exited —
    // identical exits propagate, mixed exits become `Exited`.
    let mut fallthrough = false;
    let mut exits: Vec<Flow> = Vec::new();
    for arm in [then_flow, else_flow].into_iter().flatten() {
        match arm {
            Some(f) => exits.push(f),
            None => fallthrough = true,
        }
    }
    joined.flow = if fallthrough {
        // Work-skipping exits (`return`/`break`/`continue`) mixed with
        // fallthrough mean later instructions may not run on every
        // path — the summed may-cost can exceed the minimum-path cost.
        // `Abort` exits are exempt: a diverging arm contributes only
        // its own (bounded) delta to the may-cost.
        if exits.iter().any(|f| !matches!(f, Flow::Abort)) {
            joined.cost_lower_suspect = true;
        }
        None
    } else if exits.is_empty() {
        None
    } else if exits.iter().all(|f| *f == exits[0]) {
        // All executed arms exited identically: the summed arm deltas
        // still over-count the minimum path when both arms ran.
        if exits.len() > 1 {
            joined.cost_lower_suspect = true;
        }
        Some(exits[0])
    } else {
        joined.cost_lower_suspect = true;
        Some(Flow::Exited)
    };
    *state = joined;
}

fn state_or(state: &mut AbsState) -> &mut AbsState {
    state
}

/// `a - b` for cost accumulators. The `steps`/`iters` accumulators only
/// ever grow by wrapping `Add(prev, delta)`, so `a` typically *is* `b`
/// with extra `Add` layers on top — `b` sits at the bottom of the
/// left spine. Peeling those layers and re-summing the deltas yields
/// the exact difference in O(|a|) instead of `Sub(big, big)`, whose
/// duplicated trees made nested-branch cost joins exponential and
/// tripped the expression node budget on ordinary programs (issue
/// #217). Falls back to the plain `Sub` when `b` is not the leftmost
/// leaf — still exact, just larger.
pub(crate) fn sub_expr(a: &SExpr, b: &SExpr) -> SExpr {
    // Walk `a`'s left spine collecting right siblings. Because every
    // `Add(l, r)` node equals `l + r`, if some spine node is
    // structurally `b` then `a ≡ b + (sum of collected rights)`
    // *exactly* — the difference is the re-summed rights. `b` itself
    // is usually an `Add` chain, so equality is checked at every
    // level, not just at the bottom.
    let mut rights: Vec<SExpr> = Vec::new();
    let mut cur = a;
    loop {
        if cur == b {
            // `a = ((b + d1) + d2) + … + dn` ⇒ `a - b = d1 + … + dn`.
            // `rights` is `[dn, …, d1]`; fold it back in order.
            let mut acc: Option<SExpr> = None;
            for d in rights.iter().rev() {
                acc = Some(match acc {
                    None => d.clone(),
                    Some(x) => SExpr::Add(Box::new(x), Box::new(d.clone())),
                });
            }
            return acc.unwrap_or(SExpr::Const(0)).simplify();
        }
        match cur {
            SExpr::Add(l, r) => {
                rights.push((**r).clone());
                cur = l;
            }
            _ => break,
        }
    }
    SExpr::Sub(Box::new(a.clone()), Box::new(b.clone())).simplify()
}

/// Path-sensitive range refinement for `if cond`: narrows operand
/// ranges in `state` when `cond`'s def is an integer comparison.
/// Best-effort — only direct `values`/`mem` cells are touched.
fn refine_cond(state: &mut AbsState, defs: &Rc<DefMaps>, cond: ValueId, taken: bool) {
    let Some(Def::Binary {
        op,
        lhs,
        rhs,
        semantics,
    }) = defs.get(cond)
    else {
        return;
    };
    if !matches!(semantics, OpSemantics::Compare | OpSemantics::Int(_)) {
        return;
    }
    // Effective operator: `taken == false` negates the comparison.
    let eff = match (op, taken) {
        (BinaryOp::Lt, true) | (BinaryOp::Gt, false) => BinaryOp::Lt,
        (BinaryOp::Le, true) | (BinaryOp::Ge, false) => BinaryOp::Le,
        (BinaryOp::Gt, true) | (BinaryOp::Lt, false) => BinaryOp::Gt,
        (BinaryOp::Ge, true) | (BinaryOp::Le, false) => BinaryOp::Ge,
        _ => return,
    };
    // Normalize to `a < b` / `a <= b` form: for Gt/Ge swap operands.
    let (a, b, strict) = match eff {
        BinaryOp::Lt => (*lhs, *rhs, true),
        BinaryOp::Le => (*lhs, *rhs, false),
        BinaryOp::Gt => (*rhs, *lhs, true),
        BinaryOp::Ge => (*rhs, *lhs, false),
        _ => return,
    };
    // Precompute operand ranges (closures below cannot borrow `state`).
    let a_range = scalar_of(state, a).map(|(r, _)| r);
    let b_range = scalar_of(state, b).map(|(r, _)| r);
    // a < b  ⇒  a.hi ≤ b.hi - 1 (when b.hi finite) and b.lo ≥ a.lo + 1.
    // a <= b ⇒ a.hi ≤ b.hi and b.lo ≥ a.lo.
    let a_new_hi = match (strict, b_range.as_ref().and_then(|r| r.hi)) {
        (true, Some(bh)) => Some(bh - 1),
        (false, Some(bh)) => Some(bh),
        _ => None,
    };
    let b_new_lo = match (strict, a_range.as_ref().and_then(|r| r.lo)) {
        (true, Some(al)) => Some(al.saturating_add(1)),
        (false, Some(al)) => Some(al),
        _ => None,
    };
    refine_operand(state, defs, a, |r| match (a_new_hi, r.hi) {
        (Some(bound), Some(old)) if bound < old => ScalarRange::between(r.lo, Some(bound)),
        (Some(bound), None) => ScalarRange::between(r.lo, Some(bound)),
        _ => r.clone(),
    });
    refine_operand(state, defs, b, |r| match (b_new_lo, r.lo) {
        (Some(bound), Some(old)) if bound > old => ScalarRange::between(Some(bound), r.hi),
        (Some(bound), None) => ScalarRange::between(Some(bound), r.hi),
        _ => r.clone(),
    });
}

/// Applies `f` to the [`ScalarRange`] of `value`'s abstract value,
/// writing back into `values` and — when the value came from a `Read`
/// of a place — the corresponding `mem` cell too.
fn refine_operand(
    state: &mut AbsState,
    defs: &Rc<DefMaps>,
    value: ValueId,
    f: impl Fn(&ScalarRange) -> ScalarRange,
) {
    // Collect target cells first to satisfy the borrow checker.
    let mut targets: Vec<Option<PlaceKey>> = vec![None]; // None = values map
    if let Some(Def::Read { place }) = defs.get(value) {
        targets.push(Some(place_key_full(state, defs, place)));
    }
    for target in targets {
        match target {
            None => {
                if let Some(AbsValue::Scalar { range, expr }) = state.values.get(&value).cloned() {
                    let new_range = f(&range);
                    if new_range != range {
                        state
                            .values
                            .insert(value, AbsValue::scalar(new_range, expr));
                    }
                }
            }
            Some(key) => {
                if let Some(AbsValue::Scalar { range, expr }) = state.mem.get(&key).cloned() {
                    let new_range = f(&range);
                    if new_range != range {
                        state.mem.insert(key, AbsValue::scalar(new_range, expr));
                    }
                }
            }
        }
    }
}

/// `Match` instruction: may-analysis over arms. Arm applicability
/// (patterns/guards) is not proven, so every arm is a may-path and the
/// join covers all of them plus — conservatively — the possibility that
/// no arm matches (treated as an empty extra arm, i.e. the pre-state
/// itself is always a join candidate only when arms may be skipped;
/// since patterns are irrefutable-or-refutable unknown, we join all arm
/// end-states AND the pre-state to stay sound).
fn exec_match(
    analyzer: &mut Analyzer,
    function: &Function,
    defs: &Rc<DefMaps>,
    scrutinee: ValueId,
    arms: &[MatchArm],
    state: &mut AbsState,
) {
    let _ = scrutinee;
    if arms.is_empty() {
        return;
    }
    let before = state.clone();
    // Candidate end-states: each arm, plus the pre-state (a refutable
    // match may take no arm → but producers lower `match` to be
    // exhaustive; keeping `before` is the conservative choice).
    let mut candidates: Vec<AbsState> = vec![before.clone()];
    let mut arm_flows: Vec<Flow> = Vec::new();
    for arm in arms {
        let mut arm_state = before.clone();
        if let Some(flow) = exec_block(analyzer, function, defs, &arm.body, &mut arm_state) {
            arm_flows.push(flow);
        }
        candidates.push(arm_state);
    }
    let mut joined = candidates[0].clone();
    for cand in &candidates[1..] {
        joined = joined.join(cand);
    }
    // Cost: sum of all candidate deltas (non-negative over-approx of
    // the true may-cost).
    let mut steps = before.steps.clone();
    let mut iters = before.iters.clone();
    for cand in &candidates {
        steps = SExpr::Add(
            Box::new(steps),
            Box::new(sub_expr(&cand.steps, &before.steps)),
        );
        iters = SExpr::Add(
            Box::new(iters),
            Box::new(sub_expr(&cand.iters, &before.iters)),
        );
    }
    joined.steps = joined.cap_expr(steps.simplify());
    joined.iters = joined.cap_expr(iters.simplify());
    joined.flow = None;
    // The pre-state candidate always falls through, so any arm that
    // exits function-wide (`return`/mixed `Exited`) makes the summed
    // may-cost exceed the minimum path. `break`/`continue` are
    // loop-local (the enclosing loop driver decides via its own
    // early-exit scan) and `abort` arms are exempt — same rule as
    // `exec_if`: a diverging arm contributes only its own delta.
    if arm_flows
        .iter()
        .any(|f| matches!(f, Flow::Return | Flow::Exited))
    {
        joined.cost_lower_suspect = true;
    }
    *state = joined;
}

/// `Phi` instruction: computes the merged [`AbsValue`] for `produces`.
///
/// Seeded loop-header phis (marked in `state.seeded` by the loop
/// driver) keep their seeded value. Join-point phis merge all inputs
/// may-wise — the edge-sensitive choice requires CFG reconstruction
/// deferred to later work; the hull is always sound.
fn exec_phi(produces: ValueId, inputs: &[ac_frontend::PhiInput], state: &AbsState) -> AbsValue {
    if state.seeded.contains(&produces) {
        return state
            .values
            .get(&produces)
            .cloned()
            .unwrap_or_else(AbsValue::unknown);
    }
    let mut acc: Option<AbsValue> = None;
    for input in inputs {
        let v = state
            .values
            .get(&input.value)
            .cloned()
            .unwrap_or_else(AbsValue::unknown);
        acc = Some(match acc {
            None => v,
            Some(a) => a.join(&v),
        });
    }
    acc.unwrap_or_else(AbsValue::unknown)
}

/// `Call` instruction.
fn exec_call(
    analyzer: &mut Analyzer,
    function: &Function,
    target: &CallTarget,
    args: &[ValueId],
    instr: &Instr,
    state: &mut AbsState,
) {
    match target {
        CallTarget::Direct { function: callee } => {
            exec_direct_call(analyzer, function, *callee, args, instr, state);
        }
        CallTarget::External { path, library } => {
            exec_external_call(function, path, library.as_ref(), args, instr, state);
        }
        CallTarget::Dynamic => {
            // Indirect call: args may escape; cost/termination unknown.
            for &arg in args {
                escape_call_arg(state, function, arg);
            }
            state.unknown_cost = true;
            state.may_diverge = true; // cannot prove termination
            if let Some(id) = instr.produces {
                state.values.insert(id, AbsValue::unknown());
                let deps = state.args_arg_deps(args);
                state.record_value_deps(id, deps);
            }
        }
    }
}

/// Inlines an analyzable direct call: substitutes the callee summary's
/// cost expression (over `arg{i}`) with the actual argument expressions.
fn exec_direct_call(
    analyzer: &mut Analyzer,
    function: &Function,
    callee: FunctionId,
    args: &[ValueId],
    instr: &Instr,
    state: &mut AbsState,
) {
    // Arguments that are aggregates/references may escape into the
    // callee — mark them.
    for &arg in args {
        escape_call_arg(state, function, arg);
    }
    let Some(summary) = analyzer.summary_of(callee) else {
        // Recursive or unanalyzable callee: conservative.
        state.unknown_cost = true;
        state.may_diverge = true;
        state.saw_recursive_call = true;
        if let Some(id) = instr.produces {
            state.values.insert(id, AbsValue::unknown());
            let deps = state.args_arg_deps(args);
            state.record_value_deps(id, deps);
        }
        return;
    };
    // Cost: callee steps with arg{i} → caller arg exprs.
    let mut env = BTreeMap::new();
    for (i, &arg) in args.iter().enumerate() {
        let expr = state
            .values
            .get(&arg)
            .and_then(|a| match a {
                AbsValue::Scalar { expr, .. } => Some(expr.clone()),
                _ => None,
            })
            .unwrap_or_else(SExpr::unknown);
        env.insert(format!("arg{i}"), expr);
    }
    // Callee-scoped variables are renamed to fresh caller-side names
    // before substitution: `sym{n}`/`it{n}`/`slen_{id}` counters restart
    // per function, so verbatim names would collide with caller
    // variables or conflate repeated calls (#346). The fresh names
    // anchor their origin to this call instruction — the span the
    // binding layer reports as `entry_call_span`.
    for (name, expr) in state.callee_var_env(&summary, args) {
        env.insert(name, expr);
    }
    // `subst` can multiply expression size (summary expr × argument
    // exprs); `subst_within` refuses to build an over-cap tree, and the
    // result is capped again defensively.
    let cap = state.expr_cap;
    let callee_steps = summary.steps.subst_within(&env, cap).unwrap_or_else(|| {
        state.mark_expr_cap_hit();
        SExpr::unknown()
    });
    let prev = std::mem::replace(&mut state.steps, SExpr::Const(0));
    state.steps = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(callee_steps)));
    let callee_iters = summary.iters.subst_within(&env, cap).unwrap_or_else(|| {
        state.mark_expr_cap_hit();
        SExpr::unknown()
    });
    let prev = std::mem::replace(&mut state.iters, SExpr::Const(0));
    state.iters = state.cap_expr(SExpr::Add(Box::new(prev), Box::new(callee_iters)));
    if summary.unknown_cost {
        state.unknown_cost = true;
    }
    if summary.cost_lower_suspect {
        // The callee's modeled minimum is unreachable (conditional
        // exits, per-element maximum contract charges): the composed
        // minimum is unreachable too, so the caller's lower bounds
        // are suspect as well (issue #256).
        state.cost_lower_suspect = true;
    }
    if summary.termination == crate::state::Termination::MayDiverge {
        state.may_diverge = true;
        // Instructions after the call may never run on diverging
        // paths — the summed cost can exceed the minimum path.
        state.cost_lower_suspect = true;
    }
    if summary.termination == crate::state::Termination::Unknown {
        state.may_diverge = true;
        state.cost_lower_suspect = true;
    }
    for a in &summary.assumptions {
        state.assume(a.clone());
    }
    if let Some(id) = instr.produces {
        // Return value: scalars become unknown-precision args-result;
        // keep it simple — Unknown unless the callee returns a tracked
        // aggregate (not modeled).
        state.values.insert(id, AbsValue::unknown());
        let deps = state.args_arg_deps(args);
        state.record_value_deps(id, deps);
    }
}

/// Binds `instr.produces` to an unknown payload and records the
/// argument dependency set for arg-provenance tracking (#350).
fn bind_unknown_call_result(state: &mut AbsState, instr: &Instr, args: &[ValueId]) {
    if let Some(id) = instr.produces {
        state.values.insert(id, AbsValue::unknown());
        let deps = state.args_arg_deps(args);
        state.record_value_deps(id, deps);
    }
}

/// External call: classified simple calls (panic/unwrap family),
/// recognized std container ops (§6.2.1 delta models), then the
/// conservative fallback.
fn exec_external_call(
    function: &Function,
    path: &str,
    library: Option<&ac_frontend::LibraryRef>,
    args: &[ValueId],
    instr: &Instr,
    state: &mut AbsState,
) {
    // Publish the callee's library identity so contract discharge can
    // pin third-party versions (e.g. Cargo.lock-resolved crates).
    state.call_library = library.cloned();
    match library::classify(path) {
        Some(library::SimpleCall::Diverging) => {
            // Never returns: the path aborts. Cost/termination claims of
            // the call itself are irrelevant — record the abort.
            state.may_abort = true;
            state.flow = Some(Flow::Abort);
            if let Some(id) = instr.produces {
                state.values.insert(id, AbsValue::unknown());
            }
            return;
        }
        Some(library::SimpleCall::MayAbort) => {
            // `unwrap`/`expect`: O(1) library work, may panic. The
            // contract is recorded as an assumption like container ops.
            state.may_abort = true;
            library::record_simple_contract(state, path, library);
            bind_unknown_call_result(state, instr, args);
            inherit_receiver_origin(state, args, instr);
            return;
        }
        Some(library::SimpleCall::Pure) => {
            // `*_with_overflow` intrinsics: pure O(1), never traps;
            // the `(value, overflowed)` tuple payload is modeled.
            let result = with_overflow_value(state, function, path, args);
            if let Some(id) = instr.produces {
                state.values.insert(id, result);
                inherit_operand_origin(state, args, id);
            }
            return;
        }
        Some(library::SimpleCall::Cheap) => {
            // Pure O(1) std helper (`deref`, `String::new`, …): clean
            // cost/termination; payload is data-dependent.
            library::record_cheap_contract(state, path, library);
            let result = deref_value(state, path, args).unwrap_or_else(AbsValue::unknown);
            if let Some(id) = instr.produces {
                state.values.insert(id, result);
                inherit_projection_origin(state, path, args, id);
                if matches!(state.values.get(&id), Some(AbsValue::Unknown)) {
                    let deps = state.args_arg_deps(args);
                    state.record_value_deps(id, deps);
                }
            }
            return;
        }
        Some(library::SimpleCall::Environment) => {
            // std I/O + formatting: O(1) under the environment
            // contract (finite stdin, successful writes) — recorded
            // as an assumption, not silently claimed.
            library::record_env_contract(state, path, library);
            bind_unknown_call_result(state, instr, args);
            return;
        }
        None => {}
    }
    // Recognized std container ops get the §6.2.1 delta models.
    if let Some(container) = library::recognize(path) {
        // `Vec::new`/`with_capacity` carry no generic args in the path;
        // recover the element type from the produced value's declared
        // `Adt { args }` so `Vec<Vec<T>>` becomes `AllocKind::Nested`.
        let container = if container.elem.is_none() {
            let elem = produced_elem_ty(function, instr);
            library::ContainerCall { elem, ..container }
        } else {
            container
        };
        let result = library::apply(state, &container, args, library);
        if let Some(id) = instr.produces {
            state
                .values
                .insert(id, result.unwrap_or_else(AbsValue::unknown));
            inherit_container_origin(state, &container, args, id);
        }
        return;
    }
    // Iterator ops (`into_iter`/`range::next`) get O(1) models that
    // also feed trip-count recovery in `loopbound`.
    if let Some(result) = library::iter_apply(state, function, path, args, instr) {
        if let Some(id) = instr.produces {
            state.values.insert(id, result);
            // Iterator results derive from the receiver's content:
            // `next()` payloads, adapters, `into_iter`, and consuming
            // collectors (`collect_vec`) all anchor at the origin of
            // the iterated source rather than the call site (#356).
            // `inherit_iter_origin` then refines `IterRange` results
            // to the `end` expr's provenance when it is unambiguous.
            inherit_operand_origin(state, args, id);
            inherit_iter_origin(state, args, id);
        }
        return;
    }
    // Panicking container indexing (`HashMap`/`BTreeMap`/`Index`
    // shims): length-proportional charge plus `may_abort`.
    if library::index_apply(state, path, args) {
        bind_unknown_call_result(state, instr, args);
        return;
    }
    // Length-proportional std calls (`slice::sort`, `str::parse`,
    // `to_vec`, `to_string`) charge `per_element * usize_len` steps.
    if library::linear_apply(state, path, args) {
        bind_unknown_call_result(state, instr, args);
        // Position-returning searches derive from the searched
        // content: anchor the result at the receiver's origin so
        // variables minted for it join the input's consume event
        // rather than the call site (#360).
        if library::is_position_search_path(path) {
            inherit_receiver_origin(state, args, instr);
        }
        return;
    }
    // `Option`/`Result` callback combinators (`map`, `and_then`,
    // `is_some_and`, `unwrap_or_else`, …): O(1) plus a fixed
    // per-callback charge under the `library_contract` assumption.
    if library::callback_apply(state, path) {
        bind_unknown_call_result(state, instr, args);
        return;
    }
    // Residual external families: `mem::drop` glue, `Clone`/`Into`
    // payload moves, `str::repeat`, `Fn*` vtable shims (issue #217).
    if library::extended_apply(state, function, path, library, args, instr) {
        return;
    }
    for &arg in args {
        escape_call_arg(state, function, arg);
    }
    // External calls carry OpaqueCost::Unknown semantics: no finite
    // claim, termination unknown.
    state.unknown_cost = true;
    state.may_diverge = true;
    bind_unknown_call_result(state, instr, args);
}

/// `Deref(::Mut)::deref(_mut)` on a tracked `Ref` receiver: the
/// result aliases the same allocation (`Vec → [T]`, `String → str`,
/// `Box<T> → T`), so propagate the reference's place instead of
/// `Unknown`. `resolve_place` then chases reborrows like
/// `&mut *tmp` back to the container's `Aggregate`, keeping
/// length-proportional charges (`slice::sort`, `str::parse`, …)
/// expressed over the tracked `len_expr` (#289).
/// Whether `path` is a `Deref`/`DerefMut` shim whose result denotes the
/// referent's contents (a projection, not new content).
fn is_deref_path(path: &str) -> bool {
    path.ends_with("::deref")
        || path.ends_with("::deref_mut")
        || path.ends_with("::Deref::deref")
        || path.ends_with("::DerefMut::deref_mut")
}

fn deref_value(state: &AbsState, path: &str, args: &[ValueId]) -> Option<AbsValue> {
    if !is_deref_path(path) {
        return None;
    }
    let AbsValue::Ref(place) = args.first().and_then(|a| state.values.get(a))? else {
        return None;
    };
    // Only propagate through places that resolve to a tracked
    // container `Aggregate`: std `Deref` impls on those (`Vec →
    // [T]`, `String → str`, `VecDeque → [T]`) yield a view of the
    // *same* allocation, so the reference's place stays valid.
    // Custom `Deref` impls and unresolved places keep `Unknown`.
    match state.resolve_place(place) {
        crate::state::PlaceTarget::Cell(key)
            if matches!(state.cell(&key), Some(AbsValue::Aggregate(_))) =>
        {
            Some(AbsValue::Ref(place.clone()))
        }
        _ => None,
    }
}

/// A deref projection's produced value denotes the referent's
/// contents: inherit the receiver's content origin so variables minted
/// for derived quantities keep anchoring to the originating read
/// through `Deref` shim boundaries (#289).
fn inherit_projection_origin(
    state: &mut AbsState,
    path: &str,
    args: &[ValueId],
    produced: ValueId,
) {
    if !is_deref_path(path) {
        return;
    }
    if let Some(span) = args.first().and_then(|&a| state.content_origin_of(a)) {
        state.value_origins.insert(produced, span);
    }
}

/// Anchors a produced value at its receiver's (`args[0]`) content
/// origin (#360). Used where the result is data-dependent but derives
/// from the receiver — position searches, `split_at`/`unwrap`-family
/// projections — so variables minted for it join the input's consume
/// event rather than the call site. Other operands (indices,
/// predicates) are deliberately excluded: they carry their own
/// provenance and would only make the origin ambiguous.
fn inherit_receiver_origin(state: &mut AbsState, args: &[ValueId], instr: &Instr) {
    if let Some(id) = instr.produces {
        inherit_operand_origin(state, args.get(..1).unwrap_or(&[]), id);
    }
}

/// Arithmetic/cast/project results inherit the content origin of
/// their single content-bearing operand: `n - 1` stays anchored at
/// `n`'s read site rather than the arithmetic instruction, and a
/// projected tuple field keeps its parent's origin (#289). Operands
/// bearing no tracked content (pure constants, `Unknown`) are
/// ignored; multiple distinct origins are ambiguous and keep the
/// def-site span.
fn inherit_operand_origin(state: &mut AbsState, operands: &[ValueId], produced: ValueId) {
    let mut origin = None;
    for &op in operands {
        let Some(v) = state.values.get(&op) else {
            continue;
        };
        let bears = match v {
            AbsValue::Scalar { expr, .. } => !matches!(expr, SExpr::Const(_)),
            // `Unknown` payloads can still carry recorded provenance
            // (e.g. a `split_at` result tuple anchored at its
            // receiver's consume site) — they bear iff an origin was
            // actually recorded (#360).
            AbsValue::Unknown => state.value_origins.contains_key(&op),
            _ => true,
        };
        if !bears {
            continue;
        }
        let Some(span) = state.content_origin_of(op) else {
            continue;
        };
        match origin {
            Some(prev) if prev != span => return,
            _ => origin = Some(span),
        }
    }
    if let Some(span) = origin {
        state.value_origins.insert(produced, span);
    }
}

/// Iterator adapters (`iter`/`copied`/`powerset`/…) produce an
/// [`AbsValue::IterRange`] whose elements are the receiver's content:
/// propagate the receiver's content origin so chained adapters keep
/// anchoring at the originating read rather than the last adapter call
/// (#289).
fn inherit_iter_origin(state: &mut AbsState, args: &[ValueId], produced: ValueId) {
    let Some(AbsValue::IterRange { end, .. }) = state.values.get(&produced).cloned() else {
        return;
    };
    // The remaining count derives from `end`: when every variable in
    // the end expr carries the same recorded origin, anchor the
    // iterator there — `0..n` then joins `n`'s consume site rather
    // than the `into_iter` call, and yielded-element vars minted off
    // `next()` inherit it through the iterator cell (#354, #356).
    let mut end_origin = None;
    let mut ambiguous = false;
    for name in end.vars() {
        let Some(span) = state.var_origins.get(&name) else {
            ambiguous = true;
            break;
        };
        match end_origin {
            Some(prev) if prev != *span => {
                ambiguous = true;
                break;
            }
            _ => end_origin = Some(*span),
        }
    }
    let span = end_origin
        .filter(|_| !ambiguous)
        .or_else(|| args.first().and_then(|&a| state.content_origin_of(a)));
    if let Some(span) = span {
        state.value_origins.insert(produced, span);
    }
}

/// Container reads (`len`, `index`, `pop`, `remove`, `swap_remove`)
/// produce values whose content derives from the receiver's stored
/// content: propagate the receiver's content origin so quantities
/// minted for them join the originating consume event rather than the
/// query site — the container-op analogue of [`inherit_iter_origin`]
/// (#289, #354).
fn inherit_container_origin(
    state: &mut AbsState,
    container: &library::ContainerCall,
    args: &[ValueId],
    produced: ValueId,
) {
    if !matches!(
        container.op,
        library::ContainerOp::Len
            | library::ContainerOp::Index
            | library::ContainerOp::Pop
            | library::ContainerOp::SwapRemove
            | library::ContainerOp::Remove
            | library::ContainerOp::Entry
            | library::ContainerOp::EntryModify
            | library::ContainerOp::EntryInsert
    ) {
        return;
    }
    if let Some(span) = args.first().and_then(|&a| state.content_origin_of(a)) {
        state.value_origins.insert(produced, span);
    }
}

/// `core::intrinsics::{add,sub,mul}_with_overflow` → `(wrapped, flag)`
/// [`AbsValue::Tuple`]. The `.0` element's expr is the unwrapped
/// `a op b`: exact on every *continuing* execution — the lowered
/// overflow check (`if flag { panic }`) aborts before `.0` is
/// observed when wrapping actually occurs, so the expr is only ever
/// consumed on non-overflowing paths. The range stays inside the
/// operand type (wrapping can produce any in-type value).
fn with_overflow_value(
    state: &AbsState,
    function: &Function,
    path: &str,
    args: &[ValueId],
) -> AbsValue {
    let op = if path.ends_with("add_with_overflow") {
        BinaryOp::Add
    } else if path.ends_with("sub_with_overflow") {
        BinaryOp::Sub
    } else if path.ends_with("mul_with_overflow") {
        BinaryOp::Mul
    } else {
        return AbsValue::unknown();
    };
    let (Some(&lhs), Some(&rhs)) = (args.first(), args.get(1)) else {
        return AbsValue::unknown();
    };
    // Result type from the first operand (integer arithmetic is
    // same-typed in this IR).
    let ty_range = function
        .values
        .get(lhs.0 as usize)
        .and_then(|v| match &v.ty {
            Type::Int(t) => Some(ScalarRange::of_type(*t)),
            _ => None,
        })
        .unwrap_or_else(ScalarRange::full);
    let (lr, le) = scalar_of(state, lhs).unwrap_or_else(|| (ScalarRange::full(), SExpr::unknown()));
    let (rr, re) = scalar_of(state, rhs).unwrap_or_else(|| (ScalarRange::full(), SExpr::unknown()));
    let raw = match op {
        BinaryOp::Add => lr.add(&rr),
        BinaryOp::Sub => lr.sub(&rr),
        _ => lr.mul(&rr),
    };
    let expr = if le.is_unknown() || re.is_unknown() {
        SExpr::unknown()
    } else {
        match op {
            BinaryOp::Add => SExpr::Add(Box::new(le), Box::new(re)),
            BinaryOp::Sub => SExpr::Sub(Box::new(le), Box::new(re)),
            _ => SExpr::Mul(Box::new(le), Box::new(re)),
        }
    };
    // When operand ranges prove no overflow the precise interval
    // survives; otherwise wrapping admits the whole type range.
    let range = if range_within(&raw, &ty_range) {
        raw.meet(&ty_range)
    } else {
        ty_range.clone()
    };
    AbsValue::Tuple(vec![
        AbsValue::scalar(range, expr),
        AbsValue::scalar(ScalarRange::between(Some(0), Some(1)), SExpr::unknown()),
    ])
}

/// `Opaque` instruction: declared effects already recorded; cost and
/// termination follow the `OpaqueCost`/`OpaqueTermination` contract —
/// `Assumed` claims attach the named assumption, `Unknown` poisons.
///
/// When the opaque op embeds a resolved [`CallTarget::External`], the
/// same classification as [`exec_external_call`] applies first — real
/// producers (e.g. the llbc lowering) emit *all* external calls as
/// opaque ops, so without this routing `Vec::push` et al. would never
/// reach the §6.2.1 delta models.
#[allow(clippy::too_many_lines)] // one arm per SimpleCall/recognize/iter path
fn exec_opaque(
    function: &Function,
    op: &ac_frontend::OpaqueOp,
    instr: &Instr,
    state: &mut AbsState,
) {
    if let Some(call) = &op.call {
        if let CallTarget::External { path, library: lib } = &call.target {
            // Same library-identity publication as `exec_external_call`.
            state.call_library.clone_from(lib);
            match library::classify(path) {
                Some(library::SimpleCall::Diverging) => {
                    state.may_abort = true;
                    state.flow = Some(Flow::Abort);
                    if let Some(id) = instr.produces {
                        state.values.insert(id, AbsValue::unknown());
                        let deps = state.args_arg_deps(&call.args);
                        state.record_value_deps(id, deps);
                    }
                    return;
                }
                Some(library::SimpleCall::MayAbort) => {
                    state.may_abort = true;
                    library::record_simple_contract(state, path, lib.as_ref());
                    if let Some(id) = instr.produces {
                        state.values.insert(id, AbsValue::unknown());
                        let deps = state.args_arg_deps(&call.args);
                        state.record_value_deps(id, deps);
                    }
                    inherit_receiver_origin(state, &call.args, instr);
                    return;
                }
                Some(library::SimpleCall::Pure) => {
                    let result = with_overflow_value(state, function, path, &call.args);
                    if let Some(id) = instr.produces {
                        state.values.insert(id, result);
                        inherit_operand_origin(state, &call.args, id);
                    }
                    return;
                }
                Some(library::SimpleCall::Cheap) => {
                    library::record_cheap_contract(state, path, lib.as_ref());
                    let result =
                        deref_value(state, path, &call.args).unwrap_or_else(AbsValue::unknown);
                    if let Some(id) = instr.produces {
                        state.values.insert(id, result);
                        inherit_projection_origin(state, path, &call.args, id);
                        if matches!(state.values.get(&id), Some(AbsValue::Unknown)) {
                            let deps = state.args_arg_deps(&call.args);
                            state.record_value_deps(id, deps);
                        }
                    }
                    return;
                }
                Some(library::SimpleCall::Environment) => {
                    library::record_env_contract(state, path, lib.as_ref());
                    if let Some(id) = instr.produces {
                        state.values.insert(id, AbsValue::unknown());
                        let deps = state.args_arg_deps(&call.args);
                        state.record_value_deps(id, deps);
                    }
                    return;
                }
                None => {}
            }
            if let Some(container) = library::recognize(path) {
                let container = if container.elem.is_none() {
                    let elem = produced_elem_ty(function, instr);
                    library::ContainerCall { elem, ..container }
                } else {
                    container
                };
                let result = library::apply(state, &container, &call.args, lib.as_ref());
                if let Some(id) = instr.produces {
                    state
                        .values
                        .insert(id, result.unwrap_or_else(AbsValue::unknown));
                    inherit_container_origin(state, &container, &call.args, id);
                }
                return;
            }
            if let Some(result) = library::iter_apply(state, function, path, &call.args, instr) {
                if let Some(id) = instr.produces {
                    state.values.insert(id, result);
                    inherit_operand_origin(state, &call.args, id);
                    inherit_iter_origin(state, &call.args, id);
                }
                return;
            }
            if library::index_apply(state, path, &call.args) {
                if let Some(id) = instr.produces {
                    state.values.insert(id, AbsValue::unknown());
                    let deps = state.args_arg_deps(&call.args);
                    state.record_value_deps(id, deps);
                }
                return;
            }
            if library::linear_apply(state, path, &call.args) {
                if let Some(id) = instr.produces {
                    state.values.insert(id, AbsValue::unknown());
                    let deps = state.args_arg_deps(&call.args);
                    state.record_value_deps(id, deps);
                    if library::is_position_search_path(path) {
                        inherit_receiver_origin(state, &call.args, instr);
                    }
                }
                return;
            }
            if library::callback_apply(state, path) {
                if let Some(id) = instr.produces {
                    state.values.insert(id, AbsValue::unknown());
                    let deps = state.args_arg_deps(&call.args);
                    state.record_value_deps(id, deps);
                }
                return;
            }
            // Residual external families (issue #217).
            if library::extended_apply(state, function, path, lib.as_ref(), &call.args, instr) {
                return;
            }
        }
        for &arg in &call.args {
            escape_call_arg(state, function, arg);
        }
    }
    // `llbc.*` opaque ops without an embedded call: recognized pure
    // O(1) IR-level artifacts (e.g. `llbc.rvalue::ref`) get an honest
    // pinned-contract model instead of the Unknown fallback.
    if op.call.is_none() {
        if let Some(library::SimpleCall::Cheap) = library::classify_llbc_op(&op.operation) {
            library::record_llbc_contract(state, &op.operation);
            if let Some(id) = instr.produces {
                state.values.insert(id, AbsValue::unknown());
                let deps = op
                    .call
                    .as_ref()
                    .map_or_else(BTreeSet::new, |c| state.args_arg_deps(&c.args));
                state.record_value_deps(id, deps);
            }
            return;
        }
    }
    match &op.cost {
        ac_frontend::OpaqueCost::Unknown => {
            state.unknown_cost = true;
        }
        ac_frontend::OpaqueCost::Assumed { assumption } => {
            state.assume(ac_analysis::Assumption {
                id: assumption.clone(),
                tier: ac_analysis::AssumptionTier::EnvironmentContract,
                predicate: ac_analysis::AssumptionPredicate {
                    kind: "opaque_cost".to_owned(),
                    parameters: BTreeMap::default(),
                },
                state: ac_analysis::AssumptionState::Unverified,
                depends_on: Vec::new(),
                residuals: vec![format!("opaque op {} cost bound", op.operation)],
            });
        }
    }
    match &op.termination {
        ac_frontend::OpaqueTermination::Unknown => {
            state.may_diverge = true;
            state.cost_lower_suspect = true;
        }
        ac_frontend::OpaqueTermination::Assumed { assumption } => {
            state.conditional_termination = true;
            state.assume(ac_analysis::Assumption {
                id: assumption.clone(),
                tier: ac_analysis::AssumptionTier::EnvironmentContract,
                predicate: ac_analysis::AssumptionPredicate {
                    kind: "opaque_termination".to_owned(),
                    parameters: BTreeMap::default(),
                },
                state: ac_analysis::AssumptionState::Unverified,
                depends_on: Vec::new(),
                residuals: vec![format!("opaque op {} termination", op.operation)],
            });
        }
    }
    if let Some(id) = instr.produces {
        state.values.insert(id, AbsValue::unknown());
        let deps = op
            .call
            .as_ref()
            .map_or_else(BTreeSet::new, |c| state.args_arg_deps(&c.args));
        state.record_value_deps(id, deps);
    }
}

/// [`escape_value`] for a call argument, with one refinement (#360):
/// a *shared* borrow of a std collection cannot mutate the
/// collection's length — none of `Vec`/`VecDeque`/`BTreeSet`/
/// `BTreeMap`/`HashSet`/`HashMap`/`BinaryHeap`/`String` expose length
/// mutation through `&self` in the pinned std contract — so its
/// length upper bounds survive the call. `&mut` borrows, by-value
/// aggregates, and every other type keep the full escape semantics
/// (a shared ref to a user type may still reach `&mut` fields or
/// interior-mutability cells).
fn escape_call_arg(state: &mut AbsState, function: &Function, arg: ValueId) {
    if is_shared_collection_ref(state, function, arg) {
        return;
    }
    escape_value(state, arg);
}

/// Whether `arg` is a shared (`&`, not `&mut`) reference whose pointee
/// is a std collection ADT — the only types whose length tracking is
/// provably unaffected by shared-borrow escape.
fn is_shared_collection_ref(state: &AbsState, function: &Function, arg: ValueId) -> bool {
    let is_ref = matches!(state.values.get(&arg), Some(AbsValue::Ref(_)));
    if !is_ref {
        return false;
    }
    let Some(ty) = function.values.get(arg.0 as usize).map(|v| &v.ty) else {
        return false;
    };
    let Type::Ref {
        mutable: false,
        pointee,
    } = ty
    else {
        return false;
    };
    let Type::Adt { path, .. } = pointee.as_ref() else {
        return false;
    };
    let std_path =
        path.starts_with("alloc::") || path.starts_with("std::") || path.starts_with("hashbrown::");
    std_path
        && matches!(
            path.rsplit("::").next(),
            Some(
                "Vec"
                    | "VecDeque"
                    | "BTreeSet"
                    | "BTreeMap"
                    | "HashSet"
                    | "HashMap"
                    | "BinaryHeap"
                    | "String"
            )
        )
}

/// Marks a value as escaped: aggregates lose their upper bounds and
/// symbolic exprs (§6.2.1 escape propagation).
fn escape_value(state: &mut AbsState, value: ValueId) {
    match state.values.get(&value).cloned() {
        Some(AbsValue::Aggregate(id)) => {
            if let Some(info) = state.allocs.get_mut(&id) {
                info.escaped = true;
                info.invalidate_upper();
            }
        }
        Some(AbsValue::Member { alloc, .. }) => {
            if let Some(info) = state.allocs.get_mut(&alloc) {
                info.escaped = true;
                info.invalidate_upper();
            }
        }
        Some(AbsValue::Ref(key)) => escape_ref(state, &key, 0),
        Some(AbsValue::Tuple(elems)) => {
            for elem in &elems {
                escape_abs(state, elem, 0);
            }
        }
        _ => {}
    }
}

/// A reference escaping to unknown code lets that code mutate (or keep)
/// the target: chase the [`PlaceKey`] through `state.mem` and escape
/// whatever allocation/member it denotes. Bounded like
/// [`AbsState::resolve_place`].
fn escape_ref(state: &mut AbsState, key: &PlaceKey, depth: u32) {
    const MAX_DEREF_CHASE: u32 = 8;
    if depth >= MAX_DEREF_CHASE {
        return;
    }
    let Some(d) = key.path.iter().position(|p| matches!(p, PlaceProj::Deref)) else {
        // Reference to a plain cell: the cell's *contents* may escape
        // only if the reference itself is used to read them — a bare
        // `&cell` handed to unknown code exposes the cell's value.
        if let Some(inner) = state.cell(key) {
            escape_abs(state, &inner, depth);
        }
        return;
    };
    let prefix = PlaceKey {
        root: key.root,
        path: key.path[..d].to_vec(),
    };
    let rest = &key.path[d + 1..];
    let Some(stored) = state.cell(&prefix) else {
        return;
    };
    match stored {
        AbsValue::Ref(target) => {
            let mut path = target.path.clone();
            path.extend_from_slice(rest);
            escape_ref(
                state,
                &PlaceKey {
                    root: target.root,
                    path,
                },
                depth + 1,
            );
        }
        AbsValue::Aggregate(id) if rest.is_empty() => {
            if let Some(info) = state.allocs.get_mut(&id) {
                info.escaped = true;
                info.invalidate_upper();
            }
        }
        AbsValue::Member { alloc, .. } if rest.is_empty() => {
            // A member reference escaping lets unknown code mutate that
            // member: widen the parent family sum.
            member_store_unknown(state, alloc);
        }
        _ => {}
    }
}

/// [`escape_value`] on an already-resolved [`AbsValue`].
fn escape_abs(state: &mut AbsState, abs: &AbsValue, depth: u32) {
    match abs {
        AbsValue::Aggregate(id) => {
            if let Some(info) = state.allocs.get_mut(id) {
                info.escaped = true;
                info.invalidate_upper();
            }
        }
        AbsValue::Member { alloc, .. } => {
            if let Some(info) = state.allocs.get_mut(alloc) {
                info.escaped = true;
                info.invalidate_upper();
            }
        }
        AbsValue::Ref(key) => escape_ref(state, key, depth + 1),
        AbsValue::Tuple(elems) => {
            for elem in elems {
                escape_abs(state, elem, depth + 1);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------
// Loop-bound support (used by loopbound.rs)
// ---------------------------------------------------------------------

/// Symbolically evaluates `value`'s expression without executing its
/// producer: uses `state.values` when present, else reconstructs from
/// [`Def`] recursively (for values defined inside a not-yet-executed
/// loop body, e.g. the induction update).
pub fn expr_of(state: &AbsState, defs: &Rc<DefMaps>, value: ValueId, depth: u32) -> SExpr {
    if depth > 32 {
        return SExpr::unknown();
    }
    if let Some(AbsValue::Scalar { expr, .. }) = state.values.get(&value) {
        return expr.clone();
    }
    let Some(def) = defs.get(value) else {
        return SExpr::unknown();
    };
    match def {
        Def::Const(ConstValue::Int { value, .. }) => {
            value.as_i128().map_or_else(SExpr::unknown, SExpr::Const)
        }
        Def::Const(ConstValue::Bool(b)) => SExpr::Const(i128::from(*b)),
        Def::Unary {
            op: UnaryOp::Neg,
            operand,
            ..
        } => {
            let e = expr_of(state, defs, *operand, depth + 1);
            if e.is_unknown() {
                SExpr::unknown()
            } else {
                SExpr::Sub(Box::new(SExpr::Const(0)), Box::new(e))
            }
        }
        Def::Binary {
            op,
            lhs,
            rhs,
            semantics,
        } => {
            let le = expr_of(state, defs, *lhs, depth + 1);
            let re = expr_of(state, defs, *rhs, depth + 1);
            if le.is_unknown() || re.is_unknown() {
                return SExpr::unknown();
            }
            match (op, semantics) {
                (BinaryOp::Add, OpSemantics::Int(_)) => SExpr::Add(Box::new(le), Box::new(re)),
                (BinaryOp::Sub, OpSemantics::Int(_)) => SExpr::Sub(Box::new(le), Box::new(re)),
                (BinaryOp::Mul, OpSemantics::Int(_)) => SExpr::Mul(Box::new(le), Box::new(re)),
                (BinaryOp::Div, OpSemantics::Int(_)) => {
                    // Only floor==trunc for provably non-negative operands;
                    // conservatively require both sides' *exprs* to be
                    // sums of non-negative terms is undecidable here —
                    // emit DivFloor only when both are Const >= 0.
                    match (le.as_const(), re.as_const()) {
                        (Some(a), Some(b)) if a >= 0 && b > 0 => SExpr::Const(a / b),
                        _ => SExpr::unknown(),
                    }
                }
                _ => SExpr::unknown(),
            }
        }
        Def::Cast { operand, .. } => expr_of(state, defs, *operand, depth + 1),
        Def::Read { place } => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            // `cell` (not `mem.get`) so tuple-field projections like
            // `{frame, [Field(t), Field(0)]}` see `*_with_overflow`
            // payloads stored as [`AbsValue::Tuple`].
            state
                .cell(&key)
                .and_then(|a| match a {
                    AbsValue::Scalar { expr, .. } => Some(expr),
                    _ => None,
                })
                .unwrap_or_else(SExpr::unknown)
        }
        _ => SExpr::unknown(),
    }
}

/// Interval range of `value`'s expression under the state's variable
/// environment (used for guard/step/bound ranges).
#[must_use]
pub fn range_of_expr(state: &AbsState, expr: &SExpr) -> ScalarRange {
    expr.eval_interval(&state.var_ranges)
}

/// Whether `value`'s definition tree depends on anything the loop body
/// may write: [`Def::Read`]s of written places, calls, opaque ops, or
/// the loop's own header φs (listed in `loop_phis`). `written` contains
/// [`PlaceKey::skeleton`]s of places stored in the body.
pub fn depends_on_writes<S1, S2, S3>(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    value: ValueId,
    written: &HashSet<PlaceKey, S1>,
    loop_phis: &HashSet<ValueId, S2>,
    visiting: &mut HashSet<ValueId, S3>,
) -> bool
where
    S1: std::hash::BuildHasher,
    S2: std::hash::BuildHasher,
    S3: std::hash::BuildHasher,
{
    if !visiting.insert(value) {
        return false; // cycle → treat as not dependent (SSA is acyclic)
    }
    // SSA values already evaluated carry their expr; dependence is a
    // property of the *definition*, so check defs regardless.
    let Some(def) = defs.get(value) else {
        visiting.remove(&value);
        return false; // parameter or unknown → invariant
    };
    let result = match def {
        Def::Const(_) => false,
        Def::Unary { operand, .. } | Def::Cast { operand, .. } => {
            depends_on_writes(state, defs, *operand, written, loop_phis, visiting)
        }
        Def::Binary { lhs, rhs, .. } => {
            depends_on_writes(state, defs, *lhs, written, loop_phis, visiting)
                || depends_on_writes(state, defs, *rhs, written, loop_phis, visiting)
        }
        Def::Aggregate { fields, .. } => fields
            .iter()
            .any(|f| depends_on_writes(state, defs, *f, written, loop_phis, visiting)),
        Def::Project { base, .. } => {
            depends_on_writes(state, defs, *base, written, loop_phis, visiting)
        }
        Def::Read { place } | Def::Ref { place } => {
            let key = PlaceKey::of(place, &|v| const_index(state, defs, v));
            let skel = key.skeleton();
            written.iter().any(|w| skeleton_aliases(w, &skel))
        }
        Def::Call { .. } | Def::Opaque { .. } => true,
        Def::Phi { inputs } => {
            loop_phis.contains(&value)
                || inputs
                    .iter()
                    .any(|(v, _)| depends_on_writes(state, defs, *v, written, loop_phis, visiting))
        }
    };
    visiting.remove(&value);
    result
}

/// Collects the skeletons of all places stored anywhere in `block`
/// (recursive), plus whether the block contains calls/opaque ops that
/// could write unknown places.
pub fn scan_writes<S>(
    state: &AbsState,
    defs: &Rc<DefMaps>,
    block: &Block,
    written: &mut HashSet<PlaceKey, S>,
    unknown_writes: &mut bool,
) where
    S: std::hash::BuildHasher,
{
    for instr in &block.instrs {
        match &instr.kind {
            InstrKind::Store { place, .. } | InstrKind::Drop { place } => {
                written.insert(place_key_full(state, defs, place).skeleton());
            }
            InstrKind::Call { .. } | InstrKind::Opaque { .. } => {
                *unknown_writes = true;
            }
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                scan_writes(state, defs, then_block, written, unknown_writes);
                if let Some(b) = else_block {
                    scan_writes(state, defs, b, written, unknown_writes);
                }
            }
            InstrKind::Loop { body, .. } => scan_writes(state, defs, body, written, unknown_writes),
            InstrKind::Match { arms, .. } => {
                for arm in arms {
                    scan_writes(state, defs, &arm.body, written, unknown_writes);
                }
            }
            _ => {}
        }
    }
}

/// Leading φ-instructions of a loop body (the header merge block).
/// Returns `(phi_value_id, inputs)` pairs in order.
#[must_use]
pub fn header_phis(block: &Block) -> Vec<(ValueId, Vec<(ValueId, ac_frontend::PhiEdge)>)> {
    let mut out = Vec::new();
    for instr in &block.instrs {
        match &instr.kind {
            InstrKind::Phi { inputs } => {
                if let Some(id) = instr.produces {
                    out.push((id, inputs.iter().map(|i| (i.value, i.edge)).collect()));
                }
            }
            _ => break,
        }
    }
    out
}

/// Whether a [`Type`] is Vec-like (path check shared with library.rs).
#[must_use]
pub fn is_vec_type(ty: &Type) -> bool {
    let Type::Adt { path, .. } = ty else {
        return false;
    };
    path.contains("vec::Vec") || path.ends_with("::Vec") || path == "Vec"
}

/// Whether an aggregate path is Vec-like.
#[must_use]
pub fn is_vec_path(path: &str) -> bool {
    path.contains("vec::Vec") || path.ends_with("::Vec") || path == "Vec"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression for issue #241: negating a range that touches
    /// `i128::MIN` must widen the affected endpoint to unbounded —
    /// `saturating_neg` used to clamp `-(i128::MIN)` back to
    /// `i128::MIN`, emitting a finite range below the true bound.
    #[test]
    fn neg_range_widens_i128_min() {
        // point(i128::MIN): -MIN is unrepresentable -> full range.
        assert_eq!(
            neg_range(&ScalarRange::point(i128::MIN)),
            ScalarRange::full()
        );
        // [MIN, MAX] (the `i128` type range): -x for x != MIN spans
        // [MIN+1, MAX]; the MIN endpoint poisons to unbounded above.
        let r = neg_range(&ScalarRange::of_type(ac_frontend::IntTy::I128));
        assert_eq!(r.lo, Some(i128::MIN + 1));
        assert_eq!(r.hi, None, "upper endpoint must be unbounded, not clamped");
        // Ordinary ranges negate exactly.
        assert_eq!(
            neg_range(&ScalarRange::between(Some(-3), Some(5))),
            ScalarRange::between(Some(-5), Some(3))
        );
    }
}
