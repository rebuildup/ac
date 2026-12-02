//! Abstract interpreter state: the mutable world-model threaded through
//! structured execution of one function body.
//!
//! # Contents
//!
//! - `values`: SSA `ValueId` → [`AbsValue`] for instruction results.
//! - `mem`: normalized [`PlaceKey`] → [`AbsValue`] for memory cells
//!   (the LLBC local frame and any place-rooted storage).
//! - `allocs`: tracked [`AllocId`] → [`AllocInfo`].
//! - Cost accumulators `steps`/`iters` as [`SExpr`] (may contain the
//!   current loop's iteration variable during symbolic passes).
//! - Flags: `may_diverge`, `may_abort`, `unknown_cost`,
//!   `unknown_effects`, plus the assumption/evidence/coverage collectors
//!   that become [`ac_analysis::BoundResult`] payloads.
//!
//! # Control flow
//!
//! [`Flow`] records non-local exits (`break`/`continue`/`return`/
//! `abort`) so structured blocks can stop at terminators and loop
//! analysis can observe early exits. Joins are may-analysis: whenever
//! paths disagree the wider value wins.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use ac_analysis::{Assumption, Evidence};
use ac_frontend::span::SourceSpan;
use ac_frontend::{FunctionId, Label, ValueId};

use crate::domain::{AbsValue, AllocId, AllocInfo, PlaceKey, PlaceProj};
use crate::range::ScalarRange;
use crate::sexpr::SExpr;

/// Sentinel [`PlaceKey`] root for reference-typed parameters: stands
/// for caller-side memory reachable through `&`/`&mut` arguments.
/// Distinct from every real `ValueId` and from the `u32::MAX`
/// dynamic-index sentinel [`PlaceKey::skeleton`] uses inside paths.
const REF_PARAM_ROOT: ValueId = ValueId(u32::MAX - 1);

/// Non-local control-flow signal inside structured execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// `break` — exits the loop named by the label (`None` = innermost).
    Break(Option<Label>),
    /// `continue` — next iteration of the loop named by the label.
    Continue(Option<Label>),
    /// `return` — exits the function.
    Return,
    /// `abort` — panic/abort divergence.
    Abort,
    /// An exit whose precise kind was joined away (mixed arm flows).
    /// Treated as "this path does not fall through".
    Exited,
}

/// The abstract state at one program point.
#[allow(clippy::struct_excessive_bools)] // may-flags are independent axes by design
#[derive(Debug, Clone)]
pub struct AbsState {
    /// SSA value → abstract value.
    pub values: HashMap<ValueId, AbsValue>,
    /// Memory cell → abstract value.
    pub mem: HashMap<PlaceKey, AbsValue>,
    /// Tracked allocations.
    pub allocs: HashMap<AllocId, AllocInfo>,
    /// Next allocation id.
    pub next_alloc: u32,
    /// Accumulated abstract-steps cost (instruction executions).
    pub steps: SExpr,
    /// Accumulated loop-iteration count.
    pub iters: SExpr,
    /// Whether some path may fail to terminate (unbounded/unknown loop,
    /// opaque unknown termination, recursion).
    pub may_diverge: bool,
    /// Whether some path may diverge abnormally (panic/abort reachable).
    pub may_abort: bool,
    /// Some cost could not be bounded (opaque cost, unanalyzed call).
    pub unknown_cost: bool,
    /// An instruction declared [`ac_frontend::Effect::Unknown`].
    pub unknown_effects: bool,
    /// Termination holds only under recorded assumptions.
    pub conditional_termination: bool,
    /// Assumptions this state's results depend on (dedup by id at
    /// report time).
    pub assumptions: Vec<Assumption>,
    /// Evidence entries collected along the way.
    pub evidence: Vec<Evidence>,
    /// Coverage gaps: scopes the analysis could not handle.
    pub coverage_gaps: Vec<String>,
    /// Set when a `Break`/`Continue`/`Return`/`Abort` ended the current
    /// block; subsequent instructions in the block are unreachable.
    pub flow: Option<Flow>,
    /// Stack of enclosing loop labels (innermost last); `None` entries
    /// are anonymous loops. Mirrors `ac-frontend`'s label scoping.
    pub labels: Vec<Option<Label>>,
    /// Value-id → symbolic range environment for parameters and other
    /// named inputs, used by interval evaluation of result exprs.
    pub var_ranges: BTreeMap<String, ScalarRange>,
    /// Variable name → instruction span that minted it (`sym{n}` /
    /// `it{n}`). Feeds spec-correlation measurement (#289 RA2-6b P1);
    /// names reissued for different quantities across joined branches
    /// are dropped as ambiguous.
    pub var_origins: BTreeMap<String, SourceSpan>,
    /// Variable name → indices of the function parameters its meaning
    /// derives from (`sym{n}`/`slen_{id}`/…). Recorded when a variable
    /// is minted for a value whose expression mentions `arg{i}`
    /// placeholders, so summary substitution can re-anchor the renamed
    /// variable to the actual argument's content origin instead of the
    /// call site when the callee is not itself a consume (#350 RA2-6b).
    pub var_arg_deps: BTreeMap<String, BTreeSet<usize>>,
    /// Span of the instruction currently dispatched by `exec_instr`;
    /// `fresh_sym_var`/`fresh_iter_var` stamp it as the variable's
    /// origin. `None` outside instruction execution (e.g. `AbsState::new`).
    pub current_span: Option<SourceSpan>,
    /// SSA value → parameter indices the value may derive from,
    /// recorded where the [`AbsValue`] cannot express the dependency
    /// itself (`Unknown` results, reference parameters, stored
    /// content). Consulted by [`Self::value_arg_deps`] alongside the
    /// expression-carried dependencies (#350).
    pub value_deps: HashMap<ValueId, BTreeSet<usize>>,
    /// Memory cell → parameter indices the stored content may derive
    /// from; mirrors [`Self::mem_origins`] for dependency tracking.
    pub mem_deps: HashMap<PlaceKey, BTreeSet<usize>>,
    /// SSA value → span of the instruction that introduced its
    /// (possibly symbolic) content: the producing instruction's own
    /// span, or — for `Read` results — the origin propagated from the
    /// stored cell. Lets `ensure_scalar_var` anchor minted `sym{n}`
    /// variables to the input-read call site rather than the first
    /// use that demanded a symbolic expr (#289 RA2-6b).
    pub value_origins: HashMap<ValueId, SourceSpan>,
    /// [`LibraryRef`] of the external call currently being dispatched
    /// by `exec_external_call`/`exec_opaque`. `library_contract_state`
    /// reads it to discharge third-party contracts whose version is
    /// pinned (e.g. via `Cargo.lock`). Transient dispatch state: only
    /// meaningful while a call is being processed; may hold a stale
    /// value between calls, which is harmless because every reader runs
    /// inside call dispatch that sets it first.
    pub call_library: Option<ac_frontend::LibraryRef>,
    /// Memory cell → origin span of the content last stored there.
    pub mem_origins: HashMap<PlaceKey, SourceSpan>,
    /// Place skeleton → may-set of content origins recorded for every
    /// bearing (non-constant) store to the skeleton, across the whole
    /// analysis. Unlike [`Self::mem_origins`] this set is never
    /// agree-or-dropped: it accumulates every store a cell may have
    /// observed, which is what recurrence-dirty cells need to recover
    /// an honest provenance join after the single-pass loop model
    /// widens them (#390).
    pub write_origins: HashMap<PlaceKey, BTreeSet<SourceSpan>>,
    /// Ids of SSA values whose `Phi` must not be recomputed (seeded
    /// loop-induction values during symbolic iteration passes).
    pub seeded: HashSet<ValueId>,
    /// Places written during the current loop body (for bound
    /// invariance checks); cleared per loop.
    pub written_places: HashSet<PlaceKey>,
    /// Set of allocation ids created inside the current loop body
    /// (post-loop they get `multiplicity = trip count`).
    pub loop_created_allocs: HashSet<AllocId>,
    /// Per-allocation "times created" multiplier for loop-created
    /// aggregates (default 1).
    pub alloc_multiplicity: HashMap<AllocId, SExpr>,
    /// Stack of per-loop-iteration aggregate-delta accumulators. The top
    /// entry collects the deltas applied by the innermost enclosing loop
    /// body; when a loop finishes, its total (summed over the trip count)
    /// is folded back into the parent entry. Container length and the
    /// nested-family member sum are *different quantities* (§6.2.1) and
    /// accumulate separately.
    pub delta_stack: Vec<DeltaAccum>,
    /// Stack parallel to `delta_stack`: the written-place skeletons of
    /// each enclosing loop body, used to detect recurrence reads.
    pub write_stack: Vec<HashSet<PlaceKey>>,
    /// Stack parallel to `delta_stack`: mem cells read while their
    /// skeleton is written by the corresponding loop body — a read-after-
    /// (any)-write recurrence the single symbolic pass cannot solve.
    pub dirty_stack: Vec<HashSet<PlaceKey>>,
    /// Stored value type per memory cell skeleton, recorded on `Store`
    /// so post-loop widening can restore the type range.
    pub mem_tys: HashMap<PlaceKey, ac_frontend::Type>,
    /// Counter for fresh symbolic iteration variables (`it{n}`).
    /// Shared across branch clones via `Rc<Cell>`: sibling branches
    /// must never mint the same name for different quantities —
    /// colliding names force `join` to drop their origins as
    /// ambiguous (#348).
    pub it_counter: Rc<Cell<u32>>,
    /// Counter for fresh symbolic input variables (`sym{n}`) such as
    /// slice lengths — registered in `var_ranges`. Shared with
    /// `it_counter` for the same reason.
    pub sym_counter: Rc<Cell<u32>>,
    /// Whether the function made a call to a (mutually) recursive or
    /// otherwise unanalyzable callee — reported on [`FnSummary`].
    pub saw_recursive_call: bool,
    /// Historical lower bound on peak live payload bytes, in bytes.
    /// Updated by [`AbsState::refresh_peak_bytes`]; only counts
    /// allocations that are tracked, unescaped, and not yet dropped —
    /// a *certain* live-bytes floor, hence a sound lower bound.
    pub peak_bytes_lower: i128,
    /// Set when modeled cost may exceed the minimum-path cost:
    /// conditional early exits (`return`/`break`/`continue` mixed with
    /// fallthrough) or possible non-termination mean the *summed*
    /// may-cost over-approximates what the cheapest execution pays.
    /// Upper bounds stay sound; the report layer drops lower bounds.
    pub cost_lower_suspect: bool,
    /// Per-expression node cap from the active [`crate::budget::AnalysisBudget`]
    /// (`usize::MAX` = uncapped, e.g. states built outside an [`crate::analyze::Analyzer`]).
    /// Set by `exec_function`; cloned with the state.
    pub expr_cap: usize,
    /// Set when any budget axis was exhausted: the interpreter stops
    /// executing further instructions and the state's results degrade
    /// to `Unknown` + coverage gaps (see [`AbsState::degrade`]).
    pub analysis_aborted: bool,
    /// Set once when an expression exceeded `expr_cap` — deduplicates
    /// the coverage-gap record.
    pub expr_cap_hit: bool,
}

impl AbsState {
    /// A fresh state for `function`: parameters become symbolic scalars
    /// `arg{i}` with their type's range.
    #[must_use]
    pub fn new(function: &ac_frontend::Function) -> Self {
        let mut state = Self {
            values: HashMap::new(),
            mem: HashMap::new(),
            allocs: HashMap::new(),
            next_alloc: 0,
            steps: SExpr::Const(0),
            iters: SExpr::Const(0),
            may_diverge: false,
            may_abort: false,
            unknown_cost: false,
            unknown_effects: false,
            conditional_termination: false,
            assumptions: Vec::new(),
            evidence: Vec::new(),
            coverage_gaps: Vec::new(),
            flow: None,
            labels: Vec::new(),
            var_ranges: BTreeMap::new(),
            var_origins: BTreeMap::new(),
            var_arg_deps: BTreeMap::new(),
            current_span: None,
            value_deps: HashMap::new(),
            mem_deps: HashMap::new(),
            value_origins: HashMap::new(),
            call_library: None,
            mem_origins: HashMap::new(),
            write_origins: HashMap::new(),
            seeded: HashSet::new(),
            written_places: HashSet::new(),
            loop_created_allocs: HashSet::new(),
            alloc_multiplicity: HashMap::new(),
            delta_stack: Vec::new(),
            write_stack: Vec::new(),
            dirty_stack: Vec::new(),
            mem_tys: HashMap::new(),
            it_counter: Rc::new(Cell::new(0)),
            sym_counter: Rc::new(Cell::new(0)),
            saw_recursive_call: false,
            peak_bytes_lower: 0,
            cost_lower_suspect: false,
            expr_cap: usize::MAX,
            analysis_aborted: false,
            expr_cap_hit: false,
        };
        for (index, param) in function.signature.params.iter().enumerate() {
            let name = format!("arg{index}");
            let ty = &function.values[param.value.0 as usize].ty;
            let range = scalar_range_of(ty);
            // Reference parameters model the *reference value* itself:
            // `AbsValue::Ref` to a shared sentinel root standing for
            // caller-side memory. The sentinel is disjoint from every
            // function-local frame root (a `&mut` argument can never
            // point into the callee's own frame), while all reference
            // params share it so may-alias reasoning between them
            // stays conservative. Modeling them as `Scalar` instead
            // made every `&mut self` receiver unresolvable, which
            // poisoned loop-alias checks (issue #217).
            let abs = if matches!(ty, ac_frontend::Type::Ref { .. }) {
                AbsValue::Ref(PlaceKey {
                    root: REF_PARAM_ROOT,
                    path: Vec::new(),
                })
            } else {
                AbsValue::scalar(range.clone(), SExpr::var(&name))
            };
            state.values.insert(param.value, abs);
            state.var_ranges.insert(name, range);
            // Every parameter derives from its own argument slot —
            // including `Ref` parameters whose shared sentinel place
            // cannot distinguish siblings (#350).
            state
                .value_deps
                .insert(param.value, BTreeSet::from([index]));
        }
        state
    }

    /// Fresh allocation id.
    pub fn fresh_alloc(&mut self) -> AllocId {
        let id = AllocId(self.next_alloc);
        self.next_alloc += 1;
        id
    }

    /// Records an assumption (deduplicated by id).
    pub fn assume(&mut self, assumption: Assumption) {
        if !self.assumptions.iter().any(|a| a.id == assumption.id) {
            self.assumptions.push(assumption);
        }
    }

    /// May-analysis join of the *world* (values/mem/allocs/flags) of two
    /// states. `steps`/`iters`/`flow` are deliberately NOT merged — the
    /// exec layer computes branch-cost joins (sum of non-negative
    /// deltas) and control-flow joins itself and assigns them after
    /// calling this. `labels` are identical on both sides by construction.
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        let mut out = self.clone();
        // Values: pointwise join; keys missing on one side keep the
        // present side's value joined with "unknown" is WRONG for SSA
        // (a value defined on one path only is still defined after the
        // join if the other path didn't define it — but uses of it are
        // dominated by its def, so keeping the defined side is the
        // standard may-join for partial maps).
        for (k, v) in &other.values {
            out.values
                .entry(*k)
                .and_modify(|e| *e = e.join(v))
                .or_insert_with(|| v.clone());
        }
        for (k, v) in &other.mem {
            out.mem
                .entry(k.clone())
                .and_modify(|e| *e = e.join(v))
                .or_insert_with(|| v.clone());
        }
        for (k, v) in &other.mem_tys {
            out.mem_tys.entry(k.clone()).or_insert_with(|| v.clone());
        }
        for (i, set) in other.dirty_stack.iter().enumerate() {
            if let Some(dst) = out.dirty_stack.get_mut(i) {
                dst.extend(set.iter().cloned());
            }
        }
        // Values present only in `self` stay — same reasoning.
        for (id, info) in &other.allocs {
            out.allocs
                .entry(*id)
                .and_modify(|e| join_alloc(e, info))
                .or_insert_with(|| info.clone());
        }
        // Flags: may-* accumulate; cost accumulators take the joined
        // (summed-delta) form via caller — here we conservatively take
        // element-wise expr join = Unknown when they differ, which the
        // exec layer replaces with the precise delta-sum.
        out.may_diverge |= other.may_diverge;
        out.may_abort |= other.may_abort;
        out.unknown_cost |= other.unknown_cost;
        out.unknown_effects |= other.unknown_effects;
        out.conditional_termination |= other.conditional_termination;
        out.saw_recursive_call |= other.saw_recursive_call;
        for a in &other.assumptions {
            out.assume(a.clone());
        }
        // Evidence entries are facts, not occurrence counts: identical
        // entries contributed by both joined worlds collapse to one.
        for ev in &other.evidence {
            if !out.evidence.contains(ev) {
                out.evidence.push(ev.clone());
            }
        }
        // Coverage gaps describe *scopes*, not occurrences: joining two
        // worlds that share a gap must not duplicate it (otherwise every
        // `if`/`match` inside an unanalyzable loop multiplies the count).
        for gap in &other.coverage_gaps {
            if !out.coverage_gaps.contains(gap) {
                out.coverage_gaps.push(gap.clone());
            }
        }
        // Contextual sets: union (may-analysis).
        out.seeded.extend(other.seeded.iter().copied());
        out.written_places
            .extend(other.written_places.iter().cloned());
        out.loop_created_allocs
            .extend(other.loop_created_allocs.iter().copied());
        for (id, e) in &other.alloc_multiplicity {
            out.alloc_multiplicity
                .entry(*id)
                .and_modify(|x| {
                    if *x != *e {
                        *x = SExpr::unknown();
                    }
                })
                .or_insert_with(|| e.clone());
        }
        out.next_alloc = self.next_alloc.max(other.next_alloc);
        out.analysis_aborted |= other.analysis_aborted;
        out.expr_cap_hit |= other.expr_cap_hit;
        // `var_ranges` entries denote *may*-values: sibling branches can
        // mint the same `sym{n}`/`it{n}` name for different quantities
        // (counters start equal), so a colliding key must hull-join its
        // range — overwriting with one side's range could narrow it
        // below the true bound (issue #241). Non-colliding entries are
        // branch-local facts and carry over unchanged.
        for (name, range) in &other.var_ranges {
            out.var_ranges
                .entry(name.clone())
                .and_modify(|e| *e = e.join(range))
                .or_insert_with(|| range.clone());
        }
        // `sym{n}`/`it{n}` counters are shared `Rc<Cell`s across branch
        // clones, so sibling states can never reissue a live name
        // (issue #241, #348). The max-merge below is only a safety net
        // for joins across independently-rooted states.
        for (counter, other_counter) in [
            (&self.sym_counter, &other.sym_counter),
            (&self.it_counter, &other.it_counter),
        ] {
            counter.set(counter.get().max(other_counter.get()));
        }
        // Origins follow the same collision rule: identical spans agree,
        // differing spans make the name ambiguous — drop it rather than
        // attribute the variable to one branch's instruction.
        for (name, span) in &other.var_origins {
            match out.var_origins.entry(name.clone()) {
                std::collections::btree_map::Entry::Occupied(e) => {
                    if *e.get() != *span {
                        e.remove();
                    }
                }
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(*span);
                }
            }
        }
        merge_dep_maps(&mut out, other);
        merge_delta_len_ub(&mut out, other);
        // Content origins follow the same agree-or-drop rule as
        // `var_origins`: a value/cell whose origin differs across
        // branches keeps no origin rather than a wrong one.
        merge_origins(&mut out.value_origins, &other.value_origins);
        merge_origins(&mut out.mem_origins, &other.mem_origins);
        merge_write_origins(&mut out.write_origins, &other.write_origins);
        out.peak_bytes_lower = self.peak_bytes_lower.max(other.peak_bytes_lower);
        out.cost_lower_suspect |= other.cost_lower_suspect;
        out
    }

    /// Resolves `key` through reference dereferences: each `Deref`
    /// projection looks up the prefix cell; an [`AbsValue::Ref`] stored
    /// there substitutes its target place and the chase continues.
    /// Bounded to a small depth — reference cycles cannot occur in
    /// well-formed Rust but the cap keeps pathological inputs cheap.
    #[must_use]
    pub fn resolve_place(&self, key: &PlaceKey) -> PlaceTarget {
        self.resolve_place_depth(key, 0)
    }

    fn resolve_place_depth(&self, key: &PlaceKey, depth: u32) -> PlaceTarget {
        const MAX_DEREF_CHASE: u32 = 8;
        if depth >= MAX_DEREF_CHASE {
            return PlaceTarget::Unknown;
        }
        let Some(d) = key
            .path
            .iter()
            .position(|p| matches!(p, crate::domain::PlaceProj::Deref))
        else {
            return PlaceTarget::Cell(key.clone());
        };
        let prefix = PlaceKey {
            root: key.root,
            path: key.path[..d].to_vec(),
        };
        let rest = &key.path[d + 1..];
        match self.cell(&prefix) {
            Some(AbsValue::Ref(target)) => {
                let mut path = target.path.clone();
                path.extend_from_slice(rest);
                self.resolve_place_depth(
                    &PlaceKey {
                        root: target.root,
                        path,
                    },
                    depth + 1,
                )
            }
            Some(AbsValue::Member { alloc, index }) if rest.is_empty() => {
                PlaceTarget::Member { alloc, index }
            }
            _ => PlaceTarget::Unknown,
        }
    }

    /// The content origin of the value `id` denotes: the span of the
    /// instruction that introduced its content, propagated through
    /// stores, loads, and references. Variables minted for quantities
    /// derived from `id` (lengths, remaining counts) anchor to this
    /// span rather than the use site, so they join to the same consume
    /// event as the originating read (#289).
    #[must_use]
    pub fn content_origin_of(&self, id: ValueId) -> Option<SourceSpan> {
        // A `Ref` value's own origin is the borrow instruction, not the
        // referent's content — resolve through it first.
        if let Some(AbsValue::Ref(place)) = self.values.get(&id) {
            if let Some(span) = self.place_content_origin(place) {
                return Some(span);
            }
        }
        self.value_origins.get(&id).copied()
    }

    /// Parameter indices the expression `expr` derives from: `arg{i}`
    /// placeholders contribute `i`; other variables contribute their
    /// recorded [`Self::var_arg_deps`] (resolved transitively at mint
    /// time, so a single lookup level suffices).
    #[must_use]
    pub fn expr_arg_deps(&self, expr: &crate::sexpr::SExpr) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        for name in expr.vars() {
            if let Some(index) = arg_placeholder_index(&name) {
                out.insert(index);
            } else if let Some(deps) = self.var_arg_deps.get(&name) {
                out.extend(deps.iter().copied());
            }
        }
        out
    }

    /// Parameter indices the value `id` derives from, inspecting every
    /// symbolic expression reachable in its [`AbsValue`].
    #[must_use]
    pub fn value_arg_deps(&self, id: ValueId) -> BTreeSet<usize> {
        let mut out = self
            .values
            .get(&id)
            .map_or_else(BTreeSet::new, |v| self.abs_value_arg_deps(v, 4));
        if let Some(deps) = self.value_deps.get(&id) {
            out.extend(deps.iter().copied());
        }
        out
    }

    fn abs_value_arg_deps(&self, value: &AbsValue, depth: usize) -> BTreeSet<usize> {
        if depth == 0 {
            return BTreeSet::new();
        }
        match value {
            AbsValue::Scalar { expr, .. } => self.expr_arg_deps(expr),
            AbsValue::IterRange { current, end } => self
                .expr_arg_deps(current)
                .into_iter()
                .chain(self.expr_arg_deps(end))
                .collect(),
            AbsValue::Tuple(elems) => elems
                .iter()
                .flat_map(|e| self.abs_value_arg_deps(e, depth - 1))
                .collect(),
            AbsValue::Member { alloc, index } => self
                .expr_arg_deps(index)
                .into_iter()
                .chain(self.alloc_arg_deps(*alloc))
                .collect(),
            AbsValue::Aggregate(alloc) => self.alloc_arg_deps(*alloc),
            AbsValue::Ref(place) => self.place_arg_deps_depth(place, depth - 1),
            AbsValue::Unknown => BTreeSet::new(),
        }
    }

    /// Parameter indices reachable through an allocation's tracked
    /// length/member exprs.
    fn alloc_arg_deps(&self, alloc: AllocId) -> BTreeSet<usize> {
        self.allocs.get(&alloc).map_or_else(BTreeSet::new, |info| {
            let mut out = info.arg_deps.clone();
            for e in [
                &info.len_expr,
                &info.len_ub_expr,
                &info.member_delta_expr,
                &info.member_base,
            ] {
                out.extend(self.expr_arg_deps(e));
            }
            out
        })
    }

    /// Parameter indices the content reachable at `key` may derive
    /// from — the dependency counterpart of
    /// [`Self::place_content_origin`]: resolves the place, then reads
    /// the recorded cell/root deps (#350).
    #[must_use]
    pub fn place_arg_deps(&self, key: &PlaceKey) -> BTreeSet<usize> {
        self.place_arg_deps_depth(key, 4)
    }

    fn place_arg_deps_depth(&self, key: &PlaceKey, depth: usize) -> BTreeSet<usize> {
        if depth == 0 {
            return BTreeSet::new();
        }
        let mut k = key.clone();
        loop {
            match self.resolve_place(&k) {
                PlaceTarget::Cell(c) if c.path.is_empty() => {
                    if let Some(deps) = self.value_deps.get(&c.root) {
                        return deps.clone();
                    }
                }
                PlaceTarget::Cell(c) => {
                    if let Some(deps) = self.mem_deps.get(&c) {
                        return deps.clone();
                    }
                    // Field projections inherit the longest recorded
                    // prefix, mirroring `place_content_origin`.
                    let mut cut = c.path.len();
                    while cut > 0 {
                        cut -= 1;
                        if !matches!(c.path[cut], crate::domain::PlaceProj::Field(_)) {
                            break;
                        }
                        let prefix = PlaceKey {
                            root: c.root,
                            path: c.path[..cut].to_vec(),
                        };
                        if let Some(deps) = self.mem_deps.get(&prefix) {
                            return deps.clone();
                        }
                    }
                    if let Some(v) = self.cell(&c) {
                        return self.abs_value_arg_deps(&v, depth - 1);
                    }
                }
                PlaceTarget::Member { alloc, .. } => {
                    return self.alloc_arg_deps(alloc);
                }
                PlaceTarget::Unknown => {}
            }
            // Unresolvable `Deref` tail: strip trailing derefs and
            // retry the prefix, mirroring `place_content_origin`.
            let before = k.path.len();
            while matches!(k.path.last(), Some(PlaceProj::Deref)) {
                k.path.pop();
            }
            if k.path.len() == before {
                return BTreeSet::new();
            }
        }
    }

    /// Union of the parameter dependencies of `args` — the may-answer
    /// for "the result may derive from any of these" (#350).
    #[must_use]
    pub fn args_arg_deps(&self, args: &[ValueId]) -> BTreeSet<usize> {
        args.iter().flat_map(|&a| self.value_arg_deps(a)).collect()
    }

    /// Unions `deps` into the recorded dependency set of SSA value `id`
    /// — the may-answer merge used by the generic operand-propagation
    /// pass (#350). Empty input is a no-op.
    pub fn merge_value_deps(&mut self, id: ValueId, deps: BTreeSet<usize>) {
        if deps.is_empty() {
            return;
        }
        self.value_deps.entry(id).or_default().extend(deps);
    }

    /// Records (or clears) the dependency set of SSA value `id`.
    pub fn record_value_deps(&mut self, id: ValueId, deps: BTreeSet<usize>) {
        if deps.is_empty() {
            self.value_deps.remove(&id);
        } else {
            self.value_deps.insert(id, deps);
        }
    }

    /// Records (or clears) the dependency set of memory cell `key`.
    pub fn record_mem_deps(&mut self, key: &PlaceKey, deps: BTreeSet<usize>) {
        if deps.is_empty() {
            self.mem_deps.remove(key);
        } else {
            self.mem_deps.insert(key.clone(), deps);
        }
    }

    /// Origin span recorded for the content reachable at `key`.
    ///
    /// Resolves the place first; when the target cannot be resolved
    /// (e.g. a `Deref` through an untracked cell), trailing `Deref`
    /// projections are stripped and the prefix cell's recorded origin
    /// is used — a deref of untracked content still denotes content
    /// stored at the prefix (#289).
    #[must_use]
    pub fn place_content_origin(&self, key: &PlaceKey) -> Option<SourceSpan> {
        let mut k = key.clone();
        loop {
            match self.resolve_place(&k) {
                PlaceTarget::Cell(c) if c.path.is_empty() => {
                    if let Some(span) = self.value_origins.get(&c.root) {
                        return Some(*span);
                    }
                }
                PlaceTarget::Cell(c) => {
                    if let Some(span) = self.mem_origins.get(&c) {
                        return Some(*span);
                    }
                    // `Field` projections into a stored aggregate denote
                    // part of the same stored content (e.g. the `.0`/`.1`
                    // payloads of a `*_with_overflow` tuple kept in a
                    // frame slot): inherit the longest recorded prefix
                    // origin (#289).
                    let mut cut = c.path.len();
                    while cut > 0 {
                        cut -= 1;
                        if !matches!(c.path[cut], crate::domain::PlaceProj::Field(_)) {
                            break;
                        }
                        let prefix = PlaceKey {
                            root: c.root,
                            path: c.path[..cut].to_vec(),
                        };
                        if let Some(span) = self.mem_origins.get(&prefix) {
                            return Some(*span);
                        }
                    }
                }
                _ => {}
            }
            let before = k.path.len();
            while matches!(k.path.last(), Some(crate::domain::PlaceProj::Deref)) {
                k.path.pop();
            }
            if k.path.len() == before {
                return None;
            }
        }
    }

    /// The abstract contents of a normalized [`PlaceKey`]: `mem` cells
    /// first, then — for projection-free roots — the SSA value itself
    /// (a place rooted at a bare `ValueId` denotes that value's
    /// storage). This is what lets reference chasing see `Ref` values
    /// produced by `InstrKind::Ref`, which live in `values`, not `mem`.
    #[must_use]
    pub fn cell(&self, key: &PlaceKey) -> Option<AbsValue> {
        if let Some(v) = self.mem.get(key) {
            return Some(v.clone());
        }
        if key.path.is_empty() {
            return self.values.get(&key.root).cloned();
        }
        // Tuple/struct projection: `mem[{root, [Field(i), ..rest]}]` may
        // hold an [`AbsValue::Tuple`] whose element `i` is the cell's
        // content (the llbc lowering stores `add_with_overflow` results
        // into a frame slot, then reads `.0`/`.1` through field
        // projections). Try progressively longer prefixes.
        for cut in (1..key.path.len()).rev() {
            let prefix = PlaceKey {
                root: key.root,
                path: key.path[..cut].to_vec(),
            };
            let Some(AbsValue::Tuple(elems)) = self.cell(&prefix) else {
                continue;
            };
            // Remaining path must be pure `Field` steps into tuples.
            let mut current = AbsValue::Tuple(elems);
            for proj in &key.path[cut..] {
                let PlaceProj::Field(i) = proj else {
                    return None;
                };
                let AbsValue::Tuple(inner) = current else {
                    return None;
                };
                current = inner.get(*i as usize).cloned().unwrap_or(AbsValue::Unknown);
            }
            return Some(current);
        }
        None
    }

    /// Fresh symbolic iteration variable name (`it{n}`).
    pub fn fresh_iter_var(&mut self) -> String {
        let n = self.it_counter.get();
        self.it_counter.set(n + 1);
        let name = format!("it{n}");
        self.record_var_origin(&name);
        name
    }

    /// Fresh symbolic input variable name (`sym{n}`) registered in
    /// `var_ranges` with `range` — for values that are symbolic but
    /// not iteration-indexed (e.g. a slice's length).
    pub fn fresh_sym_var(&mut self, range: ScalarRange) -> String {
        let n = self.sym_counter.get();
        self.sym_counter.set(n + 1);
        let name = format!("sym{n}");
        self.var_ranges.insert(name.clone(), range);
        self.record_var_origin(&name);
        name
    }

    /// Stamps `name`'s origin as the instruction span currently being
    /// executed, when one is known.
    fn record_var_origin(&mut self, name: &str) {
        if let Some(span) = self.current_span {
            if std::env::var_os("AC_DEBUG_VARORIGIN").is_some() {
                eprintln!("varorigin {name} <- {span:?}");
            }
            self.var_origins.insert(name.to_owned(), span);
        }
    }

    /// Builds the variable-renaming half of a [`FnSummary`]
    /// substitution env (#346). `sym{n}`/`it{n}`/`slen_{id}` names are
    /// minted per function — `sym`/`it` counters restart and `slen`
    /// ids recur at every call site — so verbatim substitution would
    /// collide callee variables with caller variables of the same
    /// name (or conflate two calls to the same callee). Each free
    /// variable is renamed to a fresh caller-side `sym{n}` minted
    /// through [`Self::fresh_sym_var`], which anchors its origin to
    /// `current_span` — the call instruction, the same span the
    /// binding layer records as `entry_call_span` for consumes
    /// inside the call's extent. `arg{i}` placeholders are skipped:
    /// they are substituted by the caller's argument exprs.
    ///
    /// When the summary records [`Self::var_arg_deps`] for a variable
    /// (#350), the renamed variable additionally (a) inherits the
    /// caller-space argument dependencies of the actual arguments so
    /// nested summaries keep propagating provenance, and (b) re-anchors
    /// its origin to the arguments' shared content origin when every
    /// dependency resolves to one span — covering callees that are not
    /// themselves consumes (e.g. `put`/`sort` over input-derived
    /// values). Ambiguous or unresolved dependencies keep the call-span
    /// origin.
    pub fn callee_var_env(
        &mut self,
        summary: &FnSummary,
        args: &[ValueId],
    ) -> BTreeMap<String, SExpr> {
        let mut env = BTreeMap::new();
        for name in summary.steps.vars().into_iter().chain(summary.iters.vars()) {
            if is_arg_placeholder(&name) {
                continue;
            }
            let range = summary
                .var_ranges
                .get(&name)
                .cloned()
                .unwrap_or_else(ScalarRange::full);
            let fresh = self.fresh_sym_var(range);
            // Only *recorded* parameter dependencies may propagate or
            // re-anchor: treating missing dependency information as
            // dependence on all actual arguments would let spec
            // correlation claim verification without evidence. A
            // variable without a recorded dep set keeps the call-span
            // origin — honest "unverified" provenance.
            if let Some(deps) = summary.var_arg_deps.get(&name) {
                let mut new_deps = BTreeSet::new();
                let mut arg_origin: Option<SourceSpan> = None;
                let mut deps_resolved = true;
                for &i in deps {
                    match args.get(i) {
                        Some(&arg) => {
                            new_deps.extend(self.value_arg_deps(arg));
                            match self.content_origin_of(arg) {
                                Some(span) => match arg_origin {
                                    None => arg_origin = Some(span),
                                    Some(prev) if prev == span => {}
                                    Some(_) => deps_resolved = false,
                                },
                                None => deps_resolved = false,
                            }
                        }
                        None => deps_resolved = false,
                    }
                }
                if !new_deps.is_empty() {
                    self.var_arg_deps.insert(fresh.clone(), new_deps);
                }
                if deps_resolved {
                    if let Some(span) = arg_origin {
                        if std::env::var_os("AC_DEBUG_ARGDEP").is_some() {
                            eprintln!("argdep {name} -> fresh {fresh} span {span:?}");
                        }
                        self.var_origins.insert(fresh.clone(), span);
                    }
                } else if std::env::var_os("AC_DEBUG_ARGDEP").is_some() {
                    eprintln!("argdep-skip {name} deps {deps:?}");
                }
            } else if std::env::var_os("AC_DEBUG_ARGDEP").is_some() {
                eprintln!("argdep-nodeps {name}");
            }
            env.insert(name, SExpr::var(fresh));
        }
        env
    }

    /// Records a container-length delta of `expr` for `alloc` in the
    /// innermost enclosing loop's accumulator (no-op outside loops).
    /// Also records the may-upper-bound contribution `NonNeg(expr)` in
    /// [`DeltaAccum::len_ub`] (#352): each call site fires at most once
    /// per iteration, so summing non-negative parts over-approximates
    /// the largest achievable per-iteration length gain on every path.
    pub fn record_len_delta(&mut self, alloc: AllocId, expr: SExpr) {
        let ub = SExpr::NonNeg(Box::new(expr.clone())).simplify();
        self.record_len_delta_ub(alloc, expr, ub);
    }

    /// [`Self::record_len_delta`] with an explicit may-upper-bound
    /// contribution (#352). Shrink-only operations (`pop`/`remove`/
    /// `clear`/`retain`) pass `SExpr::Const(0)`: they can decrease the
    /// length but never grow it, so their UB delta is exactly zero —
    /// an `Unknown`-signed delta would otherwise poison the bound.
    /// The contribution is filed under `current_span` so branch joins
    /// can union sites instead of summing whole-path totals; outside
    /// instruction context (no span) the UB channel is skipped.
    pub fn record_len_delta_ub(&mut self, alloc: AllocId, expr: SExpr, ub_expr: SExpr) {
        let mut exceeded = false;
        if let Some(top) = self.delta_stack.last_mut() {
            accumulate_delta(&mut top.len, alloc, expr, self.expr_cap, &mut exceeded);
            if let Some(site) = self.current_span {
                let slot = top
                    .len_ub
                    .entry(alloc)
                    .or_default()
                    .entry(site)
                    .and_modify(|e| {
                        if *e != ub_expr {
                            let old = std::mem::replace(e, SExpr::Const(0));
                            *e = SExpr::Add(Box::new(old), Box::new(ub_expr.clone()));
                        }
                    })
                    .or_insert(ub_expr);
                if slot.exceeds_nodes(self.expr_cap) {
                    *slot = SExpr::unknown();
                    exceeded = true;
                }
            }
        }
        if exceeded {
            self.mark_expr_cap_hit();
        }
    }

    /// Records a member-sum delta of `expr` for `alloc` (see
    /// [`DeltaAccum::member`]).
    pub fn record_member_delta(&mut self, alloc: AllocId, expr: SExpr) {
        let mut exceeded = false;
        if let Some(top) = self.delta_stack.last_mut() {
            accumulate_delta(&mut top.member, alloc, expr, self.expr_cap, &mut exceeded);
        }
        if exceeded {
            self.mark_expr_cap_hit();
        }
    }

    // -----------------------------------------------------------------
    // Budget enforcement (issue #202)
    // -----------------------------------------------------------------

    /// `values + mem + allocs` entry count — the state-size axis of the
    /// [`crate::budget::AnalysisBudget`].
    #[must_use]
    pub fn entries(&self) -> usize {
        self.values.len() + self.mem.len() + self.allocs.len()
    }

    /// Adds a modeled library-internal iteration count to `iters`.
    ///
    /// Consuming iterator adapters, length-proportional std calls, and
    /// payload teardown iterate *inside* external calls — they are not
    /// IR loop instructions, so [`loopbound`](crate::loopbound) never
    /// sees them. Without this charge `IterationCount` under-approximates
    /// to a vacuous `0` interval on programs whose only iteration is
    /// library-internal (issue #256). `expr` must over-approximate the
    /// hidden iteration count; `Unknown` propagates like every other
    /// accumulator (the report layer then drops the numeric claim).
    pub fn charge_iters(&mut self, expr: SExpr) {
        let prev = std::mem::replace(&mut self.iters, SExpr::Const(0));
        self.iters = self.cap_expr(SExpr::Add(Box::new(prev), Box::new(expr)).simplify());
    }

    /// Returns `expr` unchanged when within `expr_cap`, else records the
    /// degradation once and returns [`SExpr::Unknown`] — the lattice top,
    /// so every downstream interval/range evaluation stays sound (only
    /// precision is lost).
    #[must_use]
    pub fn cap_expr(&mut self, expr: SExpr) -> SExpr {
        // Once aborted, no further precise cost expr may be written —
        // post-loop reconstruction would otherwise resurrect a bound
        // that ignores the skipped instructions.
        if self.analysis_aborted {
            return SExpr::unknown();
        }
        if !expr.exceeds_nodes(self.expr_cap) {
            return expr;
        }
        self.mark_expr_cap_hit();
        SExpr::unknown()
    }

    /// Caps `expr` in place; returns `true` when it exceeded the cap.
    /// Borrow-friendly variant of [`AbsState::cap_expr`] for use inside
    /// `iter_mut` loops (the caller must invoke
    /// [`AbsState::mark_expr_cap_hit`] afterwards).
    #[must_use]
    pub fn cap_expr_slot(&self, slot: &mut SExpr) -> bool {
        if !slot.exceeds_nodes(self.expr_cap) {
            return false;
        }
        *slot = SExpr::unknown();
        true
    }

    /// Records that an expression hit the node cap (idempotent): one
    /// coverage gap explains all widenings.
    pub fn mark_expr_cap_hit(&mut self) {
        if self.expr_cap_hit {
            return;
        }
        self.expr_cap_hit = true;
        self.coverage_gaps.push(
            "symbolic expression exceeded the analysis node budget; widened to unknown".to_owned(),
        );
    }

    /// Budget exhaustion: stop executing and degrade every quantitative
    /// claim to `Unknown`. Cost/iteration accumulators become `Unknown`
    /// because unexecuted instructions would otherwise under-count them
    /// (an unsound *upper* bound); `may_diverge`/`unknown_cost` and a
    /// coverage gap record why. Flags propagate through joins, so once
    /// set the whole function summary degrades.
    pub fn degrade(&mut self, reason: &str) {
        if self.analysis_aborted {
            return;
        }
        self.analysis_aborted = true;
        self.unknown_cost = true;
        self.may_diverge = true;
        self.coverage_gaps.push(format!(
            "analysis budget exhausted ({reason}); remaining work skipped, results degraded to unknown"
        ));
        self.steps = SExpr::unknown();
        self.iters = SExpr::unknown();
        // Allocations observed before the abort reflect only a prefix
        // of the function — their upper bounds are not trustworthy.
        // Lower bounds stay sound (certain-live bytes only shrink).
        for info in self.allocs.values_mut() {
            info.invalidate_upper();
        }
        // Stored expressions may already be large; re-cap them so the
        // report layer never has to render an unbounded tree.
        self.sweep_expr_caps();
    }

    /// Applies the expr cap inside an [`AbsValue`]: scalar exprs,
    /// iterator-range bounds, member indices, and tuple elements
    /// (recursively). Returns `true` when anything was capped — the
    /// caller marks the hit via [`AbsState::mark_expr_cap_hit`].
    #[must_use]
    pub fn cap_abs_exprs(&self, abs: &mut AbsValue) -> bool {
        cap_abs_free(abs, self.expr_cap)
    }

    /// Backstop sweep: re-caps every expression stored in the state
    /// (values, memory cells, allocations, multiplicities, pending loop
    /// deltas, cost accumulators). Runs periodically from
    /// [`crate::analyze::Analyzer::charge_instr`] so expressions written
    /// outside the capped production sites cannot grow unboundedly
    /// between budget checks.
    pub fn sweep_expr_caps(&mut self) {
        let cap = self.expr_cap;
        let mut hit = false;
        for abs in self.values.values_mut() {
            hit |= cap_abs_free(abs, cap);
        }
        for abs in self.mem.values_mut() {
            hit |= cap_abs_free(abs, cap);
        }
        for info in self.allocs.values_mut() {
            hit |= cap_expr_free(&mut info.len_expr, cap);
            hit |= cap_expr_free(&mut info.member_delta_expr, cap);
            hit |= cap_expr_free(&mut info.member_base, cap);
        }
        for expr in self.alloc_multiplicity.values_mut() {
            hit |= cap_expr_free(expr, cap);
        }
        for accum in &mut self.delta_stack {
            for expr in accum.len.values_mut().chain(accum.member.values_mut()) {
                hit |= cap_expr_free(expr, cap);
            }
        }
        hit |= cap_expr_free(&mut self.steps, cap);
        hit |= cap_expr_free(&mut self.iters, cap);
        if hit {
            self.mark_expr_cap_hit();
        }
    }

    /// Recomputes [`AbsState::peak_bytes_lower`]: the maximum, over time,
    /// of certainly-live payload bytes. An allocation contributes
    /// `multiplicity_lo * len.lo * elem_size` only while it is tracked,
    /// unescaped, and not dropped; anything uncertain is excluded, which
    /// keeps the result a sound *lower* bound.
    pub fn refresh_peak_bytes(&mut self) {
        let mut peak = self.peak_bytes_lower;
        let mut updates: Vec<(AllocId, i128)> = Vec::new();
        for (id, info) in &self.allocs {
            if info.escaped || info.drop_seen {
                continue;
            }
            let Some(size) = info.elem_size else { continue };
            let Some(len_lo) = info.len.lo else { continue };
            if len_lo <= 0 {
                continue;
            }
            let mult_lo = self
                .alloc_multiplicity
                .get(id)
                .and_then(|e| e.eval_interval(&self.var_ranges).lo)
                .unwrap_or(1)
                .max(1);
            let bytes = u128::try_from(len_lo)
                .unwrap_or(u128::MAX)
                .saturating_mul(u128::from(size))
                .saturating_mul(u128::try_from(mult_lo).unwrap_or(u128::MAX));
            let bytes = i128::try_from(bytes).unwrap_or(i128::MAX);
            let current = info.peak_bytes.max(bytes);
            updates.push((*id, current));
            peak = peak.max(current);
        }
        for (id, value) in updates {
            if let Some(info) = self.allocs.get_mut(&id) {
                info.peak_bytes = info.peak_bytes.max(value);
            }
        }
        self.peak_bytes_lower = peak;
    }
}

/// Borrow-free [`SExpr`] cap for `iter_mut` sweeps and borrow-split
/// call sites: replaces an over-cap expr with `Unknown`, returning
/// whether it fired.
pub(crate) fn cap_expr_free(slot: &mut SExpr, cap: usize) -> bool {
    if !slot.exceeds_nodes(cap) {
        return false;
    }
    *slot = SExpr::unknown();
    true
}

/// Borrow-free [`AbsValue`] cap mirroring [`AbsState::cap_abs_exprs`].
pub(crate) fn cap_abs_free(abs: &mut AbsValue, cap: usize) -> bool {
    match abs {
        AbsValue::Scalar { expr, .. } => cap_expr_free(expr, cap),
        AbsValue::Member { index, .. } => cap_expr_free(index, cap),
        AbsValue::IterRange { current, end } => {
            cap_expr_free(current, cap) | cap_expr_free(end, cap)
        }
        AbsValue::Tuple(elems) => {
            let mut hit = false;
            for elem in elems {
                hit |= cap_abs_free(elem, cap);
            }
            hit
        }
        _ => false,
    }
}

/// Merges `other`'s content-origin map into `out`: identical spans
/// agree, differing spans drop the key as ambiguous — the same rule
/// `var_origins` applies to variable names.
fn merge_origins<K>(out: &mut HashMap<K, SourceSpan>, other: &HashMap<K, SourceSpan>)
where
    K: Eq + std::hash::Hash + Clone,
{
    for (key, span) in other {
        match out.entry(key.clone()) {
            std::collections::hash_map::Entry::Occupied(e) => {
                if *e.get() != *span {
                    e.remove();
                }
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(*span);
            }
        }
    }
}

/// Unions `other`'s write-origin may-sets into `out`: a cell written
/// on either branch may hold content from either origin, so every
/// bearing store origin survives the join (#390).
fn merge_write_origins(
    out: &mut HashMap<PlaceKey, BTreeSet<SourceSpan>>,
    other: &HashMap<PlaceKey, BTreeSet<SourceSpan>>,
) {
    for (key, spans) in other {
        out.entry(key.clone())
            .or_default()
            .extend(spans.iter().copied());
    }
}

/// Merges `other`'s per-iteration length upper-bound site maps into
/// `out`'s [`DeltaAccum::len_ub`] by *unioning* sites (#352). A site
/// recorded on the shared prefix carries an identical expr on both
/// sides and is kept once; arm-exclusive sites are inserted; a site
/// whose expr differs across arms (path-sensitive delta) is summed —
/// an over-approximation of the per-iteration maximum, which is what
/// an upper bound requires. The exact `len`/`member` accumulators
/// keep the historical keep-`self` merge.
fn merge_delta_len_ub(out: &mut AbsState, other: &AbsState) {
    for (level, other_accum) in other.delta_stack.iter().enumerate() {
        let Some(accum) = out.delta_stack.get_mut(level) else {
            break;
        };
        for (id, sites) in &other_accum.len_ub {
            let out_sites = accum.len_ub.entry(*id).or_default();
            for (site, expr) in sites {
                out_sites
                    .entry(*site)
                    .and_modify(|e| {
                        if *e != *expr {
                            let old = std::mem::replace(e, SExpr::Const(0));
                            *e = SExpr::Add(Box::new(old), Box::new(expr.clone()));
                        }
                    })
                    .or_insert_with(|| expr.clone());
            }
        }
    }
}

/// Adds `expr` into the per-allocation delta slot of a
/// [`DeltaAccum`] map (`slot += expr`, capped at `expr_cap` nodes —
/// overflow degrades the slot to `Unknown`, issue #202).
fn accumulate_delta(
    map: &mut HashMap<AllocId, SExpr>,
    alloc: AllocId,
    expr: SExpr,
    expr_cap: usize,
    exceeded: &mut bool,
) {
    let slot = map
        .entry(alloc)
        .and_modify(|e| {
            // Move the old expr into the `Add` instead of
            // deep-cloning it: identical tree, O(1) work.
            let old = std::mem::replace(e, SExpr::Const(0));
            *e = SExpr::Add(Box::new(old), Box::new(expr.clone()));
        })
        .or_insert(expr);
    if slot.exceeds_nodes(expr_cap) {
        *slot = SExpr::unknown();
        *exceeded = true;
    }
}

/// Merges `other`'s argument-dependency maps into `out` (#350):
/// `var_arg_deps` names follow the agree-or-drop rule (a name whose
/// deps differ across branches is ambiguous), while `value_deps` /
/// `mem_deps` are may-facts — a value deriving from `arg0` on one
/// branch and `arg1` on another may derive from both, so union is the
/// sound merge. Over-approximate deps only make the substitution-time
/// origin override *less* likely to fire, never wrong.
fn merge_dep_maps(out: &mut AbsState, other: &AbsState) {
    for (name, deps) in &other.var_arg_deps {
        match out.var_arg_deps.entry(name.clone()) {
            std::collections::btree_map::Entry::Occupied(e) => {
                if *e.get() != *deps {
                    e.remove();
                }
            }
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(deps.clone());
            }
        }
    }
    for (id, deps) in &other.value_deps {
        out.value_deps
            .entry(*id)
            .and_modify(|e| e.extend(deps.iter().copied()))
            .or_insert_with(|| deps.clone());
    }
    for (key, deps) in &other.mem_deps {
        out.mem_deps
            .entry(key.clone())
            .and_modify(|e| e.extend(deps.iter().copied()))
            .or_insert_with(|| deps.clone());
    }
}

fn join_alloc(a: &mut AllocInfo, b: &AllocInfo) {
    a.len = a.len.join(&b.len);
    if a.len_expr != b.len_expr {
        a.len_expr = SExpr::unknown();
    }
    // `len_ub_expr` is a may-upper-bound: the joined bound must cover
    // both arms, and since every tracked length expr is non-negative,
    // `a + b` over-approximates `max(a, b)` soundly (#352). Identical
    // exprs keep the tight form; an `Unknown` on either arm poisons
    // the sum to a clean top-level `Unknown` so readers can fall back
    // instead of embedding `unknown` inside a larger expr.
    if a.len_ub_expr != b.len_ub_expr {
        let sum = SExpr::Add(
            Box::new(a.len_ub_expr.clone()),
            Box::new(b.len_ub_expr.clone()),
        );
        a.len_ub_expr = if a.len_ub_expr.contains_unknown() || b.len_ub_expr.contains_unknown() {
            SExpr::unknown()
        } else {
            sum
        };
    }
    a.cap_lo = a.cap_lo.join(&b.cap_lo);
    a.escaped |= b.escaped;
    a.arg_deps.extend(b.arg_deps.iter().copied());
    a.member_delta = a.member_delta.join(&b.member_delta);
    if a.member_delta_expr != b.member_delta_expr {
        a.member_delta_expr = SExpr::unknown();
    }
    if a.member_base != b.member_base {
        a.member_base = SExpr::unknown();
    }
    if a.escaped {
        a.invalidate_upper();
    }
}

/// Scalar range for a [`ac_frontend::Type`]; non-integer types get the
/// full range (they are not size-relevant).
#[must_use]
pub fn scalar_range_of(ty: &ac_frontend::Type) -> ScalarRange {
    match ty {
        ac_frontend::Type::Int(int) => ScalarRange::of_type(*int),
        ac_frontend::Type::Bool => ScalarRange::between(Some(0), Some(1)),
        ac_frontend::Type::Char => ScalarRange::between(Some(0), Some(0x10_FFFF)),
        _ => ScalarRange::full(),
    }
}

/// What a [`PlaceKey`] denotes after chasing [`AbsValue::Ref`] targets
/// through `Deref` projections.
#[derive(Debug, Clone)]
pub enum PlaceTarget {
    /// A concrete memory cell (possibly reached through references).
    Cell(PlaceKey),
    /// A member of a [`crate::domain::AllocKind::Nested`] container —
    /// members have no `mem` cell; mutations apply to the parent's
    /// member-sum tracking.
    Member {
        /// Parent allocation.
        alloc: AllocId,
        /// Index expression carried by the member value.
        index: SExpr,
    },
    /// The target cannot be resolved (unknown reference contents,
    /// dereference of a non-reference, unbounded chase).
    Unknown,
}

/// Per-loop-iteration aggregate deltas collected during one symbolic
/// body pass (see [`AbsState::delta_stack`]).
#[derive(Debug, Clone, Default)]
pub struct DeltaAccum {
    /// Container-length deltas (`len += …`), keyed by allocation.
    pub len: HashMap<AllocId, SExpr>,
    /// May-upper-bound length deltas keyed by allocation then by the
    /// recording instruction's [`SourceSpan`] (#352). Each entry holds
    /// that site's `NonNeg(delta)` contribution; branch joins *union*
    /// the site maps so a site on a shared prefix counts once while
    /// arm-exclusive sites each contribute — an over-approximation of
    /// the true per-iteration maximum, which is what an upper bound
    /// requires. Unlike `len`, the exact accumulator keeps the
    /// historical keep-`self` merge.
    pub len_ub: HashMap<AllocId, BTreeMap<SourceSpan, SExpr>>,
    /// Member-family-sum deltas (`sum(len(g[i]))` changes), keyed by the
    /// *parent* allocation.
    pub member: HashMap<AllocId, SExpr>,
}

/// Summary of one analyzed function, consumed by callers and by the
/// report layer.
#[derive(Debug, Clone)]
pub struct FnSummary {
    /// Function display name.
    pub name: String,
    /// [`ac_frontend::FunctionId`].
    pub id: FunctionId,
    /// Total abstract-step cost as a symbolic expr over `arg{i}` vars.
    pub steps: SExpr,
    /// Total loop-iteration count.
    pub iters: SExpr,
    /// Termination classification.
    pub termination: Termination,
    /// Cost could not be fully bounded.
    pub unknown_cost: bool,
    /// The modeled minimum cost is unreachable (conditional exits,
    /// per-element *maximum* contract charges, possible divergence
    /// paths): callers composing this summary must drop their own
    /// lower bounds too (issue #256).
    pub cost_lower_suspect: bool,
    /// Assumption snapshots the summary depends on.
    pub assumptions: Vec<Assumption>,
    /// Coverage gaps.
    pub coverage_gaps: Vec<String>,
    /// Whether the function is (mutually) recursive — calls to it are
    /// treated as opaque.
    pub recursive: bool,
    /// Ranges of the symbolic variables its `steps`/`iters` exprs
    /// carry, so callers renaming them keep the callee-side precision
    /// (#346).
    pub var_ranges: BTreeMap<String, ScalarRange>,
    /// Parameter indices each symbolic variable derives from, so
    /// callers can re-anchor renamed variables to the actual
    /// argument's content origin when the callee is not a consume
    /// (#350).
    pub var_arg_deps: BTreeMap<String, BTreeSet<usize>>,
}

/// Whether `name` is a summary argument placeholder (`arg{i}`) rather
/// than a variable minted inside the function body (#346).
fn is_arg_placeholder(name: &str) -> bool {
    arg_placeholder_index(name).is_some()
}

/// Index of an `arg{i}` placeholder name, when `name` has that shape.
fn arg_placeholder_index(name: &str) -> Option<usize> {
    name.strip_prefix("arg")?
        .parse()
        .ok()
        .filter(|_| name.len() > 3)
}

/// Termination classification mirroring [`ac_analysis::Termination`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Termination {
    /// All loops bounded, no unknown-termination opaque.
    Proven,
    /// Bounded only under recorded assumptions.
    Conditional,
    /// May diverge (unbounded loop or unknown opaque termination).
    MayDiverge,
    /// Could not be established.
    Unknown,
}

#[cfg(test)]
mod tests {
    use ac_frontend::function::{Block, Function, Signature};
    use ac_frontend::span::{FileId, Position, SourceSpan};
    use ac_frontend::types::Type;

    use super::*;

    fn empty_function() -> Function {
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

    /// Regression for issue #241: sibling branches mint identical
    /// `sym{n}` names for different quantities. Joining must hull the
    /// colliding `var_ranges` entry — keeping only one side's range
    /// can narrow it below the true bound and produce an unsound
    /// (too small) numeric upper bound downstream.
    #[test]
    fn join_hulls_colliding_var_ranges() {
        let f = empty_function();
        let mut a = AbsState::new(&f);
        let mut b = AbsState::new(&f);
        // Both branches mint `sym0` first (counters start equal) but for
        // different ranges: `a` saw [0, 30], `b` saw [0, 20].
        a.fresh_sym_var(ScalarRange::between(Some(0), Some(30)));
        b.fresh_sym_var(ScalarRange::between(Some(0), Some(20)));
        // `b` mints a second, branch-local variable `sym1`.
        b.fresh_sym_var(ScalarRange::between(Some(0), Some(7)));

        let joined = a.join(&b);
        assert_eq!(
            joined.var_ranges.get("sym0"),
            Some(&ScalarRange::between(Some(0), Some(30))),
            "colliding sym range must be the hull of both branches"
        );
        assert_eq!(
            joined.var_ranges.get("sym1"),
            Some(&ScalarRange::between(Some(0), Some(7))),
            "branch-local entry carries over unchanged"
        );
        // The counter must advance past every issued name; otherwise a
        // later `fresh_sym_var` reissues `sym1` and overwrites the range
        // still referenced by `b`-side exprs.
        assert_eq!(joined.sym_counter.get(), 2);
        let fresh = joined_fresh_name(&joined);
        assert_eq!(fresh, "sym2");
    }

    /// #352: conditional inserts must keep a sound length upper bound.
    /// `len_ub` accumulators union per-site entries across branch joins —
    /// arm-exclusive sites each contribute while a shared-prefix site is
    /// counted once — while the exact `len` accumulator keeps the
    /// historical keep-`self` merge. Shrink-only deltas contribute
    /// `NonNeg(·) = 0` to the UB channel.
    #[test]
    fn join_unions_len_ub_sites_across_branches() {
        let f = empty_function();
        let mut a = AbsState::new(&f);
        let mut b = AbsState::new(&f);
        a.delta_stack.push(DeltaAccum::default());
        b.delta_stack.push(DeltaAccum::default());
        let id = AllocId(0);
        // Arm-exclusive sites.
        a.current_span = Some(test_span(10));
        a.record_len_delta(id, SExpr::Const(1));
        b.current_span = Some(test_span(20));
        b.record_len_delta(id, SExpr::Const(2));
        // A shrink-only delta on `b` adds a zero UB contribution.
        b.current_span = Some(test_span(30));
        b.record_len_delta(id, SExpr::Const(-1));
        // A shared-prefix site recorded identically on both sides must
        // count once, not twice.
        a.current_span = Some(test_span(40));
        a.record_len_delta(id, SExpr::Const(5));
        b.current_span = Some(test_span(40));
        b.record_len_delta(id, SExpr::Const(5));

        let joined = a.join(&b);
        let accum = &joined.delta_stack[0];
        let sites = accum.len_ub.get(&id).expect("len_ub entry");
        assert_eq!(sites.len(), 4, "three arm sites + one shared site");
        let ub = sites
            .values()
            .fold(SExpr::Const(0), |acc, e| {
                SExpr::Add(Box::new(acc), Box::new(e.clone()))
            })
            .simplify();
        assert_eq!(
            ub.eval_interval(&BTreeMap::new()).hi,
            Some(8),
            "UB delta unions sites: 1 + 2 + 0 + 5 (shared prefix once)"
        );
        // The exact channel keeps the left (then) side's delta only.
        let exact = accum.len.get(&id).expect("len entry");
        assert_eq!(exact.eval_interval(&BTreeMap::new()).hi, Some(6));
    }

    fn joined_fresh_name(state: &AbsState) -> String {
        let mut s = state.clone();
        // `fresh_sym_var` needs `&mut`; clone keeps the test focused on
        // the counter value the join produced.
        s.fresh_sym_var(ScalarRange::full())
    }

    fn test_span(line: u32) -> SourceSpan {
        SourceSpan::new(
            FileId(0),
            Position { line, column: 1 },
            Position { line, column: 9 },
        )
    }

    /// RA2-6b P1: minted variables record the executing instruction's
    /// span; a name reissued at a different span on a sibling branch
    /// becomes ambiguous and is dropped by the join.
    #[test]
    fn var_origins_record_and_join_drops_ambiguous() {
        let f = empty_function();
        let mut a = AbsState::new(&f);
        a.current_span = Some(test_span(10));
        let sym = a.fresh_sym_var(ScalarRange::full());
        let it = a.fresh_iter_var();
        assert_eq!(a.var_origins.get(&sym), Some(&test_span(10)));
        assert_eq!(a.var_origins.get(&it), Some(&test_span(10)));

        let mut b = AbsState::new(&f);
        b.current_span = Some(test_span(20));
        b.fresh_sym_var(ScalarRange::full()); // reissues `sym0`

        let joined = a.join(&b);
        assert!(
            !joined.var_origins.contains_key(&sym),
            "same name at different spans must be dropped as ambiguous"
        );
        assert_eq!(
            joined.var_origins.get(&it),
            Some(&test_span(10)),
            "branch-local origin carries over"
        );
    }

    /// RA2-6b P2: content origins agree-or-drop across the join, same
    /// rule as `var_origins`.
    #[test]
    fn value_and_mem_origins_join_drops_conflicts() {
        let f = empty_function();
        let vid = ac_frontend::ValueId(0);
        let cell = PlaceKey {
            root: vid,
            path: vec![crate::domain::PlaceProj::Field(0)],
        };
        let mut a = AbsState::new(&f);
        a.value_origins.insert(vid, test_span(10));
        a.mem_origins.insert(cell.clone(), test_span(10));

        let mut b = AbsState::new(&f);
        b.value_origins.insert(vid, test_span(20));
        b.mem_origins.insert(cell.clone(), test_span(10));

        let joined = a.join(&b);
        assert!(
            !joined.value_origins.contains_key(&vid),
            "conflicting value origins must be dropped"
        );
        assert_eq!(
            joined.mem_origins.get(&cell),
            Some(&test_span(10)),
            "agreeing mem origins survive the join"
        );
    }

    /// RA2-6c: write-origin may-sets *union* across the join — unlike
    /// `mem_origins` (agree-or-drop), a recurrence-dirty cell may hold
    /// content written on either branch, so every bearing store origin
    /// must survive for the post-loop resolution to detect agreement
    /// or ambiguity (#390).
    #[test]
    fn write_origins_union_across_join() {
        let f = empty_function();
        let cell = PlaceKey {
            root: ac_frontend::ValueId(0),
            path: vec![crate::domain::PlaceProj::Field(0)],
        };
        let mut a = AbsState::new(&f);
        a.write_origins
            .entry(cell.clone())
            .or_default()
            .insert(test_span(10));
        let mut b = AbsState::new(&f);
        b.write_origins
            .entry(cell.clone())
            .or_default()
            .insert(test_span(20));

        let joined = a.join(&b);
        let set = joined
            .write_origins
            .get(&cell)
            .expect("union keeps the skeleton entry");
        assert_eq!(set.len(), 2, "both branch write origins survive");
        assert!(set.contains(&test_span(10)) && set.contains(&test_span(20)));
    }

    /// RA2-6b: a `Deref` projection through an untracked cell still
    /// resolves to the prefix cell's recorded content origin.
    #[test]
    fn place_content_origin_strips_unresolvable_deref() {
        let f = empty_function();
        let vid = ac_frontend::ValueId(0);
        let cell = PlaceKey {
            root: vid,
            path: vec![crate::domain::PlaceProj::Field(0)],
        };
        let mut state = AbsState::new(&f);
        state.mem_origins.insert(cell.clone(), test_span(42));

        let direct = PlaceKey {
            root: vid,
            path: vec![crate::domain::PlaceProj::Field(0)],
        };
        assert_eq!(
            state.place_content_origin(&direct),
            Some(test_span(42)),
            "direct cell resolves to its mem origin"
        );

        let through_deref = PlaceKey {
            root: vid,
            path: vec![
                crate::domain::PlaceProj::Field(0),
                crate::domain::PlaceProj::Deref,
            ],
        };
        assert_eq!(
            state.place_content_origin(&through_deref),
            Some(test_span(42)),
            "deref through the untracked cell falls back to the prefix origin"
        );

        let unrelated = PlaceKey {
            root: ac_frontend::ValueId(7),
            path: vec![crate::domain::PlaceProj::Deref],
        };
        assert_eq!(state.place_content_origin(&unrelated), None);
    }

    /// RA2-6b: `Field` projections into a stored aggregate inherit the
    /// longest recorded prefix origin — the `.0`/`.1` payloads of a
    /// `*_with_overflow` tuple kept in a frame slot share the producing
    /// call's origin (#289).
    #[test]
    fn place_content_origin_inherits_field_prefix() {
        let f = empty_function();
        let vid = ac_frontend::ValueId(0);
        let tuple_cell = PlaceKey {
            root: vid,
            path: vec![crate::domain::PlaceProj::Field(0)],
        };
        let mut state = AbsState::new(&f);
        state.mem_origins.insert(tuple_cell, test_span(42));

        let payload = PlaceKey {
            root: vid,
            path: vec![
                crate::domain::PlaceProj::Field(0),
                crate::domain::PlaceProj::Field(1),
            ],
        };
        assert_eq!(
            state.place_content_origin(&payload),
            Some(test_span(42)),
            "field projection inherits the stored aggregate's origin"
        );

        let indexed = PlaceKey {
            root: vid,
            path: vec![
                crate::domain::PlaceProj::Field(0),
                crate::domain::PlaceProj::Index(3),
            ],
        };
        assert_eq!(
            state.place_content_origin(&indexed),
            None,
            "non-Field projections do not inherit the prefix origin"
        );
    }

    /// Sibling branch clones share the `sym`/`it` counters, so they
    /// can never mint the same name for different quantities — the
    /// collision that used to force `join` to drop origins (#348).
    #[test]
    fn branch_clones_mint_unique_var_names() {
        let f = empty_function();
        let state = AbsState::new(&f);
        let mut a = state.clone();
        let mut b = state.clone();
        let name_a = a.fresh_sym_var(ScalarRange::full());
        let name_b = b.fresh_sym_var(ScalarRange::full());
        assert_ne!(name_a, name_b, "sibling branches must not collide");
        let it_a = a.fresh_iter_var();
        let it_b = b.fresh_iter_var();
        assert_ne!(it_a, it_b);
    }

    /// RA2-6b: summary substitution renames callee variables to fresh
    /// caller-side names anchored at the call span; `arg{i}`
    /// placeholders are left for argument substitution (#346).
    #[test]
    fn callee_var_env_renames_and_anchors_at_call_span() {
        let f = empty_function();
        let mut state = AbsState::new(&f);
        state.current_span = Some(test_span(42));

        let mut summary = FnSummary {
            name: "callee".to_owned(),
            id: FunctionId(1),
            steps: SExpr::var("sym0"),
            iters: SExpr::Add(Box::new(SExpr::var("it0")), Box::new(SExpr::var("arg0"))),
            termination: Termination::Proven,
            unknown_cost: false,
            cost_lower_suspect: false,
            assumptions: vec![],
            coverage_gaps: vec![],
            recursive: false,
            var_ranges: BTreeMap::from([(
                "sym0".to_owned(),
                ScalarRange::between(Some(0), Some(30)),
            )]),
            var_arg_deps: BTreeMap::new(),
        };
        summary.steps = SExpr::Add(
            Box::new(summary.steps.clone()),
            Box::new(SExpr::var("slen_9")),
        );

        let env = state.callee_var_env(&summary, &[]);
        assert_eq!(env.len(), 3, "sym0/it0/slen_9 renamed, arg0 kept");
        assert!(!env.contains_key("arg0"));
        for (callee_name, expr) in &env {
            let SExpr::Var(fresh) = expr else {
                panic!("rename target must be a variable")
            };
            assert_ne!(fresh, callee_name);
            assert_eq!(
                state.var_origins.get(fresh),
                Some(&test_span(42)),
                "fresh name anchors to the call span"
            );
        }
        // The callee-side range transfers to the fresh name.
        let SExpr::Var(fresh_sym0) = &env["sym0"] else {
            panic!("rename target must be a variable")
        };
        assert_eq!(
            state.var_ranges.get(fresh_sym0),
            Some(&ScalarRange::between(Some(0), Some(30))),
            "fresh name keeps the callee-side range"
        );
        // Fresh names must not collide with caller-minted variables.
        let own = state.fresh_sym_var(ScalarRange::full());
        assert!(
            !env.values()
                .any(|e| matches!(e, SExpr::Var(n) if *n == own))
        );
    }

    /// RA2-6b (#350): a callee variable whose summary records
    /// `var_arg_deps` re-anchors to the actual argument's content
    /// origin when every dependency resolves to one span; unresolved
    /// or divergent dependencies keep the call-span origin.
    #[test]
    fn callee_var_env_arg_deps_reanchor_origin() {
        let f = empty_function();
        let mut state = AbsState::new(&f);
        state.current_span = Some(test_span(42));

        let arg = ValueId(7);
        state
            .values
            .insert(arg, AbsValue::scalar(ScalarRange::full(), SExpr::var("n")));
        state.value_origins.insert(arg, test_span(9));

        let mut summary = FnSummary {
            name: "callee".to_owned(),
            id: FunctionId(1),
            steps: SExpr::var("sym0"),
            iters: SExpr::Const(0),
            termination: Termination::Proven,
            unknown_cost: false,
            cost_lower_suspect: false,
            assumptions: vec![],
            coverage_gaps: vec![],
            recursive: false,
            var_ranges: BTreeMap::new(),
            var_arg_deps: BTreeMap::from([("sym0".to_owned(), BTreeSet::from([0]))]),
        };

        let env = state.callee_var_env(&summary, &[arg]);
        let SExpr::Var(fresh) = &env["sym0"] else {
            panic!("rename target must be a variable")
        };
        assert_eq!(
            state.var_origins.get(fresh),
            Some(&test_span(9)),
            "arg-derived variable re-anchors to the argument's origin"
        );

        // A second call whose argument has no recorded origin keeps
        // the call-span anchor.
        let untracked = ValueId(8);
        state.values.insert(
            untracked,
            AbsValue::scalar(ScalarRange::full(), SExpr::var("m")),
        );
        summary.steps = SExpr::var("sym1");
        summary
            .var_arg_deps
            .insert("sym1".to_owned(), BTreeSet::from([0]));
        let env = state.callee_var_env(&summary, &[untracked]);
        let SExpr::Var(fresh) = &env["sym1"] else {
            panic!("rename target must be a variable")
        };
        assert_eq!(
            state.var_origins.get(fresh),
            Some(&test_span(42)),
            "unresolved dependency keeps the call-span origin"
        );
    }

    /// Spec-correlation counterexample: a callee variable whose summary
    /// records *no* `var_arg_deps` entry must never be treated as
    /// depending on all actual arguments. Even when every argument
    /// shares one content origin, re-anchoring would claim verified
    /// provenance without evidence — the variable keeps the call-span
    /// origin and no dep set is fabricated for nested summaries.
    #[test]
    fn callee_var_env_unrecorded_deps_never_reanchor() {
        let f = empty_function();
        let mut state = AbsState::new(&f);
        state.current_span = Some(test_span(42));

        // Two arguments sharing a single content origin — the exact
        // shape the removed all-arguments fallback would have
        // re-anchored through.
        let shared = test_span(9);
        for (id, name) in [(ValueId(7), "a"), (ValueId(8), "b")] {
            state
                .values
                .insert(id, AbsValue::scalar(ScalarRange::full(), SExpr::var(name)));
            state.value_origins.insert(id, shared);
        }

        let summary = FnSummary {
            name: "callee".to_owned(),
            id: FunctionId(1),
            steps: SExpr::var("sym0"),
            iters: SExpr::Const(0),
            termination: Termination::Proven,
            unknown_cost: false,
            cost_lower_suspect: false,
            assumptions: vec![],
            coverage_gaps: vec![],
            recursive: false,
            var_ranges: BTreeMap::new(),
            var_arg_deps: BTreeMap::new(),
        };

        let env = state.callee_var_env(&summary, &[ValueId(7), ValueId(8)]);
        let SExpr::Var(fresh) = &env["sym0"] else {
            panic!("rename target must be a variable")
        };
        assert_eq!(
            state.var_origins.get(fresh),
            Some(&test_span(42)),
            "unrecorded deps keep the call-span origin, not the shared arg origin"
        );
        assert!(
            !state.var_arg_deps.contains_key(fresh),
            "no all-arguments dep set may be fabricated"
        );
    }
}
