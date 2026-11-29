//! Abstract interpretation of a [`ac_frontend::Program`] into a [`Trace`]
//! (design doc §6.1–6.3).
//!
//! # What is interpreted
//!
//! - **Sequential composition**: instructions are walked in order; stores
//!   and loads through the synthetic local-frame places propagate
//!   provenance, aliases, and aggregate fields.
//! - **Branching**: `if`/`match` arms are each interpreted from the same
//!   pre-state; the continuation state is the *join* of non-diverging arm
//!   end states, and the trace keeps a [`TraceNode::Choice`] so the binder
//!   can keep per-arm cursors (§6.3 — never narrow unsoundly). Arms that
//!   diverge (`break`/`continue`/`return`/`abort`) contribute their nodes
//!   but not their state to the fallthrough; the tail becomes conditional.
//! - **Loops**: the body is interpreted once symbolically as a
//!   [`TraceNode::Repeat`]. Loop-header φ inputs get a bounded fixpoint
//!   (pass with `Unknown`, one refinement pass, then widen) so back-edge
//!   provenance cannot be silently dropped.
//! - **Interprocedural**: `CallTarget::Direct` callees are inlined with a
//!   fresh value instance and parameter provenance/alias substitution.
//!   Recursion and depth/budget overflow degrade to
//!   [`TraceNode::Opaque`] — local opacity, known-part analysis continues.
//! - **Std API contracts**: external calls are classified through
//!   [`crate::contract`] on resolved def path + argument *types*. Unknown
//!   calls become [`TraceNode::Opaque`]; the binder treats ordering after
//!   them as conditional (a hidden reader may consume input).
//!
//! # Deliberate approximations (documented, conservative)
//!
//! - `llbc.rvalue::ref` discards its referent place during lowering, so
//!   `&T`/`&mut T` targets are recovered by a *most-recent compatible
//!   store* heuristic within the same function instance. Unique matches
//!   are `Certain`; ambiguous ones are `Probable` and attach an
//!   assumption. A wrong guess can only mis-attribute provenance — the
//!   consumption events themselves come from typed contract matches and
//!   are unaffected.
//! - Range loop trip counts are recovered from `into_iter` on a
//!   `core::ops::range::Range` aggregate whose span lies inside the loop
//!   span. `while` loops and undetected ranges get `Prov::Unknown` trip.
//! - `skip_while`/`take_while`/`map` closure predicates in the `bytes()`
//!   token chain are not verified; the token contract carries an explicit
//!   [`Assumption`] (`reader_token_boundary`) instead.
//! - Labeled `break 'a`/`continue 'a` are treated as targeting the
//!   innermost loop (LLBC lowering rarely emits them); `return` inside a
//!   loop correctly propagates.

use std::collections::{BTreeMap, HashMap};

use ac_analysis::{Assumption, AssumptionPredicate, AssumptionState, AssumptionTier};
use ac_frontend::{
    Block, CallTarget, FunctionId, Instr, InstrKind, LoopKind, Place, Program, Projection,
    SourceSpan, Type, ValueId,
};

use crate::contract::{self, ContractKind};
use crate::model::{
    BufferExtent, ConsumeKind, ConsumeOrigin, EventMeta, FunctionSummary, IoReport, TokenEncoding,
    Trace, TraceNode,
};
use crate::prov::{EventId, Prov};

/// Maximum inlined call depth before degrading to `Opaque`.
const MAX_INLINE_DEPTH: usize = 24;
/// Maximum interpreted instructions per function interpretation.
const MAX_INSTRUCTIONS: usize = 100_000;
/// Maximum `match` arms interpreted precisely.
const MAX_ARMS: usize = 8;
/// Assumption id for unverified token-boundary predicates.
const ASSUME_TOKEN_BOUNDARY: &str = "ac-binding/reader-token-boundary";
/// Assumption id for probable (non-unique) reference-target resolution.
const ASSUME_REF_TARGET: &str = "ac-binding/ref-target-probable";
/// Assumption id for index-scanner token consumes (guard structure
/// inferred, not verified).
const ASSUME_INDEX_SCANNER: &str = "ac-binding/index-scanner-guard";

/// Identity of an abstract place: function instance + root value +
/// projection path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct PlaceKey {
    inst: u32,
    root: u32,
    projections: Vec<Projection>,
}

impl PlaceKey {
    fn of(inst: u32, place: &Place) -> Self {
        Self {
            inst,
            root: place.root.0,
            projections: place.projections.clone(),
        }
    }
}

/// Side information attached to a value besides its [`Prov`].
#[derive(Debug, Clone, Default, PartialEq)]
struct Extra {
    /// Resolved referent place for `&T`/`&mut T` values produced by
    /// `llbc.rvalue::ref` (or propagated through stores/loads).
    alias: Option<PlaceKey>,
    /// Whether the alias resolution was unique (`true`) or a
    /// most-recent-match guess (`false`).
    alias_certain: bool,
    /// Field provenances for aggregate values, used for `Range` bounds and
    /// projection provenance.
    aggs: Option<Vec<Prov>>,
}

/// Snapshot of place state for branch/loop merges.
#[derive(Debug, Clone, Default)]
struct PlaceSnap {
    provs: HashMap<PlaceKey, Prov>,
    extras: HashMap<PlaceKey, Extra>,
}

/// Per-function-instance mutable analysis state.
#[derive(Debug, Clone, Default)]
struct FnState {
    /// Provenance per SSA value (ids are per-function; `inst` selects the
    /// state).
    values: HashMap<ValueId, Prov>,
    /// Value extras per SSA value.
    extras: HashMap<ValueId, Extra>,
    /// Content provenance per place.
    places: HashMap<PlaceKey, Prov>,
    /// Extras of the value last stored at each place.
    place_extras: HashMap<PlaceKey, Extra>,
    /// Store log for `rvalue::ref` target resolution:
    /// `(clock, place, stored value id)` in emission order.
    stores: Vec<(u64, PlaceKey, ValueId)>,
    /// Clock for store ordering.
    clock: u64,
    /// `into_iter` on `Range` aggregates: `(instance, span, start, end)`.
    range_iters: Vec<(u32, SourceSpan, Prov, Prov)>,
    /// Loop exit states at `break`/`continue`, keyed by loop instance.
    loop_exits: HashMap<u32, Vec<PlaceSnap>>,
    /// φ provenances forced by the loop fixpoint (`ValueId -> Prov`).
    forced_phi: HashMap<ValueId, Prov>,
    /// Whitespace predicate seen *inside a loop body* in this function
    /// instance — evidence for the index-scanner token contract
    /// (`while i < len && buf[i].is_ascii_whitespace()`). `None` until a
    /// contracted whitespace check is interpreted under an open loop.
    guard_encoding: Option<TokenEncoding>,
    /// Interpret budget consumed.
    budget: usize,
}

/// How a block walk ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Diverge {
    Break,
    Continue,
    Return,
    Abort,
    /// Arms diverged differently; the join does not fall through.
    Mixed,
}

/// Outcome of walking a [`Block`].
struct WalkOut {
    nodes: Vec<TraceNode>,
    diverge: Option<Diverge>,
}

/// The interpreter.
pub struct Interpreter<'a> {
    program: &'a Program,
    /// Per-instance states; index = instance id.
    states: Vec<FnState>,
    next_inst: u32,
    /// Active inline call stack (recursion guard).
    active: Vec<FunctionId>,
    depth: usize,
    /// Loop instance counter (for `Repeat.instance` ids).
    next_loop: u32,
    /// Stack of open loop instances (innermost last).
    open_loops: Vec<u32>,
    /// Event metadata table for the current interpretation.
    events: Vec<EventMeta>,
    /// Global assumptions, deduplicated by id.
    assumptions: Vec<Assumption>,
    /// Return provenance per instance.
    returns: HashMap<u32, Prov>,
    /// SSA value id of each instance's `return` operand — used to pick the
    /// *returned* value's extras (not an arbitrary map entry).
    return_vals: HashMap<u32, ValueId>,
    /// Per-function summaries.
    pub summaries: Vec<FunctionSummary>,
}

/// Public entry point: interpret `program`'s entry function into a trace,
/// then summarize every local function.
#[must_use]
pub fn interpret_program(program: &Program) -> IoReport {
    let mut it = Interpreter::new(program);
    let entry_trace = if program.functions.is_empty() {
        None
    } else {
        let entry = program.entry.unwrap_or(ac_frontend::FunctionId(0));
        Some(it.interpret_entry(entry))
    };
    it.summarize_all();
    IoReport {
        entry_trace,
        summaries: std::mem::take(&mut it.summaries),
        assumptions: it.assumptions,
    }
}

impl<'a> Interpreter<'a> {
    fn new(program: &'a Program) -> Self {
        Self {
            program,
            states: Vec::new(),
            next_inst: 0,
            active: Vec::new(),
            depth: 0,
            next_loop: 0,
            open_loops: Vec::new(),
            events: Vec::new(),
            assumptions: Vec::new(),
            returns: HashMap::new(),
            return_vals: HashMap::new(),
            summaries: Vec::new(),
        }
    }

    fn new_instance(&mut self) -> u32 {
        let id = self.next_inst;
        self.next_inst += 1;
        self.states.push(FnState::default());
        id
    }

    /// Interpret the entry function; parameters (if any) start `Unknown`.
    fn interpret_entry(&mut self, entry: ac_frontend::FunctionId) -> Trace {
        let inst = self.new_instance();
        self.bind_params(inst, entry, &[]);
        let body = self.function(entry).body.clone();
        let out = self.walk_block(inst, entry, &body.instrs);
        Trace {
            root: seq_or_single(out.nodes),
            events: std::mem::take(&mut self.events),
        }
    }

    /// Bind callee parameters to caller argument provenances+extras.
    fn bind_params(&mut self, inst: u32, fid: ac_frontend::FunctionId, args: &[(Prov, Extra)]) {
        let params = self.function(fid).signature.params.clone();
        for (index, param) in params.iter().enumerate() {
            let (prov, extra) = args.get(index).cloned().unwrap_or_default();
            let prov = if prov == Prov::default() && index >= args.len() {
                Prov::Unknown
            } else {
                prov
            };
            let state = self.state_mut(inst);
            state.values.insert(param.value, prov);
            if extra != Extra::default() {
                state.extras.insert(param.value, extra);
            }
        }
    }

    /// Summarize every function by interpreting it standalone.
    fn summarize_all(&mut self) {
        let count = self.program.functions.len();
        for index in 0..count {
            let id = ac_frontend::FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
            let (name, nparams, body) = {
                let f = self.function(id);
                (f.name.clone(), f.signature.params.len(), f.body.clone())
            };

            let inst = self.new_instance();
            self.bind_params(inst, id, &vec![(Prov::Unknown, Extra::default()); nparams]);
            self.events.clear();
            let out = self.walk_block(inst, id, &body.instrs);
            let metas = std::mem::take(&mut self.events);
            let trace = Trace {
                root: seq_or_single(out.nodes),
                events: metas,
            };

            let mut summary = FunctionSummary {
                function: name,
                ..FunctionSummary::default()
            };
            for meta in &trace.events {
                *summary
                    .input_contracts
                    .entry(meta.contract.clone())
                    .or_default() += 1;
                match meta.kind {
                    ConsumeKind::Token { .. } => summary.token_consumes += 1,
                    ConsumeKind::Line => summary.line_consumes += 1,
                    ConsumeKind::Byte => summary.byte_consumes += 1,
                }
            }
            for node in trace.nodes() {
                match node {
                    TraceNode::Write { contract, .. } => {
                        *summary
                            .output_contracts
                            .entry(contract.clone())
                            .or_default() += 1;
                    }
                    TraceNode::BulkRead { .. } => summary.bulk_reads += 1,
                    TraceNode::Opaque { .. } => summary.opaque_io += 1,
                    _ => {}
                }
            }
            if self.state(inst).budget >= MAX_INSTRUCTIONS {
                summary.budget_exhausted = true;
            }
            self.summaries.push(summary);
        }
    }

    fn function(&self, id: ac_frontend::FunctionId) -> &ac_frontend::Function {
        &self.program.functions[id.0 as usize]
    }

    fn state(&self, inst: u32) -> &FnState {
        &self.states[inst as usize]
    }

    fn state_mut(&mut self, inst: u32) -> &mut FnState {
        &mut self.states[inst as usize]
    }

    // ------------------------------------------------------------------
    // Block walking
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_lines)]
    fn walk_block(&mut self, inst: u32, fid: ac_frontend::FunctionId, instrs: &[Instr]) -> WalkOut {
        let mut nodes = Vec::new();
        let mut i = 0;
        while i < instrs.len() {
            if self.state(inst).budget >= MAX_INSTRUCTIONS {
                nodes.push(TraceNode::Opaque {
                    span: instrs[i].span,
                    may_read: true,
                    may_write: true,
                    detail: "ac-binding: instruction budget exhausted".to_owned(),
                });
                return WalkOut {
                    nodes,
                    diverge: Some(Diverge::Mixed),
                };
            }
            self.state_mut(inst).budget += 1;
            let instr = &instrs[i];
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    let (arm_nodes, arm_divs, continuation) =
                        self.interpret_branches(inst, fid, &[then_block], else_block.as_ref());
                    if arm_nodes.iter().any(|a| !a.is_empty()) {
                        nodes.push(TraceNode::Choice { arms: arm_nodes });
                    }
                    match continuation {
                        Some(snap) => {
                            self.restore_places(inst, &snap);
                            if arm_divs.iter().any(std::option::Option::is_some) {
                                // Every surviving path fell through, so the
                                // tail runs unconditionally; diverging arms
                                // exited via return/abort/loop exits.
                                let rest = self.walk_block(inst, fid, &instrs[i + 1..]);
                                nodes.extend(rest.nodes);
                                return WalkOut {
                                    nodes,
                                    diverge: rest.diverge,
                                };
                            }
                        }
                        None => {
                            return WalkOut {
                                nodes,
                                diverge: Some(merge_divergence(&arm_divs)),
                            };
                        }
                    }
                }
                InstrKind::Match { arms, .. } => {
                    let blocks: Vec<&Block> = arms.iter().map(|a| &a.body).collect();
                    let (arm_nodes, arm_divs, continuation) =
                        self.interpret_branches(inst, fid, &blocks, None);
                    if arm_nodes.iter().any(|a| !a.is_empty()) {
                        nodes.push(TraceNode::Choice { arms: arm_nodes });
                    }
                    match continuation {
                        Some(snap) => {
                            self.restore_places(inst, &snap);
                            if arm_divs.iter().any(std::option::Option::is_some) {
                                // Every surviving path fell through, so the
                                // tail runs unconditionally; diverging arms
                                // exited via return/abort/loop exits.
                                let rest = self.walk_block(inst, fid, &instrs[i + 1..]);
                                nodes.extend(rest.nodes);
                                return WalkOut {
                                    nodes,
                                    diverge: rest.diverge,
                                };
                            }
                        }
                        None => {
                            return WalkOut {
                                nodes,
                                diverge: Some(merge_divergence(&arm_divs)),
                            };
                        }
                    }
                }
                InstrKind::Loop { kind, body, .. } => {
                    let out = self.walk_loop(inst, fid, *kind, body, instr.span);
                    nodes.extend(out.nodes);
                    if let Some(d) = out.diverge {
                        return WalkOut {
                            nodes,
                            diverge: Some(d),
                        };
                    }
                }
                InstrKind::Phi { inputs } => {
                    let produced = instr.produces;
                    let prov = if let Some(p) =
                        produced.and_then(|v| self.state(inst).forced_phi.get(&v).cloned())
                    {
                        p
                    } else {
                        inputs
                            .iter()
                            .map(|i| self.prov_of(inst, i.value))
                            .fold(Prov::Unknown, |acc, p| Prov::join(&acc, &p))
                    };
                    if let Some(p) = produced {
                        self.state_mut(inst).values.insert(p, prov);
                    }
                }
                InstrKind::Return { value } => {
                    let prov = value.map_or(Prov::Const, |v| self.prov_of(inst, v));
                    self.returns.insert(inst, prov);
                    if let Some(v) = value {
                        self.return_vals.insert(inst, *v);
                    }
                    return WalkOut {
                        nodes,
                        diverge: Some(Diverge::Return),
                    };
                }
                InstrKind::Break { .. } => {
                    self.record_loop_exit(inst, Diverge::Break);
                    return WalkOut {
                        nodes,
                        diverge: Some(Diverge::Break),
                    };
                }
                InstrKind::Continue { .. } => {
                    self.record_loop_exit(inst, Diverge::Continue);
                    return WalkOut {
                        nodes,
                        diverge: Some(Diverge::Continue),
                    };
                }
                InstrKind::Abort { .. } => {
                    return WalkOut {
                        nodes,
                        diverge: Some(Diverge::Abort),
                    };
                }
                _ => {
                    if let Some(node) = self.lower_simple(inst, fid, instr) {
                        nodes.push(node);
                    }
                }
            }
            i += 1;
        }
        WalkOut {
            nodes,
            diverge: None,
        }
    }

    /// Interpret branch bodies (`then` + optional `else`, or N match arms).
    /// `extra_else` supplies the implicit fallthrough for `if` without
    /// `else`. Returns per-arm nodes, per-arm divergence, and the merged
    /// continuation place snapshot.
    fn interpret_branches(
        &mut self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        arms: &[&Block],
        else_block: Option<&Block>,
    ) -> (Vec<Vec<TraceNode>>, Vec<Option<Diverge>>, Option<PlaceSnap>) {
        if arms.len() + usize::from(else_block.is_some()) > MAX_ARMS {
            // Too many arms: walk them for effects but emit a single opaque
            // arm and keep the pre-state (conservative: no precise merge).
            let pre_events = self.events.len();
            let pre = self.places_snapshot(inst);
            for arm in arms {
                let _ = self.walk_block(inst, fid, &arm.instrs);
            }
            if let Some(b) = else_block {
                let _ = self.walk_block(inst, fid, &b.instrs);
            }
            self.events.truncate(pre_events);
            self.restore_places(inst, &pre);
            return (
                vec![vec![TraceNode::Opaque {
                    span: self.function(fid).span,
                    may_read: true,
                    may_write: false,
                    detail: "ac-binding: branch arm budget exceeded".to_owned(),
                }]],
                vec![None],
                Some(pre),
            );
        }

        let pre = self.places_snapshot(inst);
        let mut arm_nodes = Vec::new();
        let mut arm_divs = Vec::new();
        let mut continuations: Vec<PlaceSnap> = Vec::new();

        for arm in arms {
            let out = self.walk_block(inst, fid, &arm.instrs);
            arm_nodes.push(out.nodes);
            arm_divs.push(out.diverge);
            if out.diverge.is_none() {
                continuations.push(self.places_snapshot(inst));
            }
            self.restore_places(inst, &pre);
        }
        if let Some(b) = else_block {
            let out = self.walk_block(inst, fid, &b.instrs);
            arm_nodes.push(out.nodes);
            arm_divs.push(out.diverge);
            if out.diverge.is_none() {
                continuations.push(self.places_snapshot(inst));
            }
            self.restore_places(inst, &pre);
        } else if arms.len() == 1 {
            // `if` without else: the false path falls through unchanged.
            continuations.push(pre.clone());
        }
        // For `match` there is no implicit else: non-exhaustive matches are
        // the producer's problem (LLBC switch is exhaustive).

        if continuations.is_empty() {
            return (arm_nodes, arm_divs, None);
        }
        let mut merged = continuations[0].clone();
        for other in &continuations[1..] {
            merged = join_snaps(&merged, other);
        }
        (arm_nodes, arm_divs, Some(merged))
    }

    // ------------------------------------------------------------------
    // Loops
    // ------------------------------------------------------------------

    fn walk_loop(
        &mut self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        kind: LoopKind,
        body: &Block,
        span: SourceSpan,
    ) -> WalkOut {
        let loop_inst = self.next_loop;
        self.next_loop += 1;
        self.open_loops.push(loop_inst);

        let trip = match kind {
            LoopKind::While { .. } => Prov::Unknown,
            LoopKind::Loop => self.detect_range_trip(inst, span),
        };

        let pre = self.places_snapshot(inst);
        let pre_events = self.events.len();
        let phi_ids = collect_loop_phis(body);
        let mut best_nodes: Vec<TraceNode> = Vec::new();
        let mut body_diverge: Option<Diverge> = None;

        for pass in 0..3 {
            self.restore_places(inst, &pre);
            self.events.truncate(pre_events);
            self.state_mut(inst).loop_exits.remove(&loop_inst);

            // Set forced phi provenances for this pass.
            for (phi_id, entry_inputs) in &phi_ids {
                let prov = if pass == 0 {
                    Prov::Unknown
                } else {
                    let mut acc = Prov::Unknown;
                    for input in entry_inputs {
                        acc = Prov::join(&acc, &self.prov_of(inst, *input));
                    }
                    for p in backedge_provs(self, inst, body, *phi_id) {
                        acc = Prov::join(&acc, &p);
                    }
                    acc
                };
                self.state_mut(inst)
                    .forced_phi
                    .insert(*phi_id, prov.clone());
                self.state_mut(inst).values.insert(*phi_id, prov);
            }

            let out = self.walk_block(inst, fid, &body.instrs);
            best_nodes = out.nodes;
            body_diverge = out.diverge;

            if phi_ids.is_empty() {
                break;
            }
            // Convergence check: recompute merged phi prov; stable if it
            // does not add information beyond what was forced.
            let mut stable = true;
            for (phi_id, entry_inputs) in &phi_ids {
                let mut acc = Prov::Unknown;
                for input in entry_inputs {
                    acc = Prov::join(&acc, &self.prov_of(inst, *input));
                }
                for p in backedge_provs(self, inst, body, *phi_id) {
                    acc = Prov::join(&acc, &p);
                }
                let used = self
                    .state(inst)
                    .forced_phi
                    .get(phi_id)
                    .cloned()
                    .unwrap_or(Prov::Unknown);
                if Prov::join(&acc, &used) != used {
                    stable = false;
                }
            }
            if stable || pass == 2 {
                break;
            }
            if pass == 1 {
                // Non-convergent: widen phis to Unknown for the final pass.
                for (phi_id, _) in &phi_ids {
                    self.state_mut(inst)
                        .forced_phi
                        .insert(*phi_id, Prov::Unknown);
                }
            }
        }

        // Merge loop-exit states (break/continue) and the body fallthrough
        // with the pre-loop state (zero-trip possibility).
        let mut end = pre.clone();
        if let Some(exits) = self.state(inst).loop_exits.get(&loop_inst) {
            for snap in exits {
                end = join_snaps(&end, snap);
            }
        }
        let post = self.places_snapshot(inst);
        end = join_snaps(&end, &post);
        self.restore_places(inst, &end);
        self.state_mut(inst).loop_exits.remove(&loop_inst);
        self.open_loops.pop();

        // Propagate divergence that escapes the function (return/abort);
        // break/continue/mixed are absorbed by the loop.
        let diverge = match body_diverge {
            Some(Diverge::Return | Diverge::Abort) => body_diverge,
            _ => None,
        };

        WalkOut {
            nodes: vec![TraceNode::Repeat {
                instance: loop_inst,
                span,
                trip,
                body: best_nodes,
            }],
            diverge,
        }
    }

    /// Detect `for x in a..b` trip provenance from `into_iter` on a `Range`
    /// aggregate whose span lies inside the loop's span.
    fn detect_range_trip(&self, inst: u32, loop_span: SourceSpan) -> Prov {
        let state = self.state(inst);
        let mut found: Option<&(u32, SourceSpan, Prov, Prov)> = None;
        for entry in &state.range_iters {
            let (_, span, _, _) = entry;
            if span.file == loop_span.file
                && (span.start.line, span.start.column)
                    >= (loop_span.start.line, loop_span.start.column)
                && (span.end.line, span.end.column) <= (loop_span.end.line, loop_span.end.column)
            {
                found = Some(entry);
            }
        }
        match found {
            Some((_, _, start, end)) => Prov::derived("sub", vec![end.clone(), start.clone()]),
            None => Prov::Unknown,
        }
    }

    fn record_loop_exit(&mut self, inst: u32, kind: Diverge) {
        let Some(&loop_inst) = self.open_loops.last() else {
            return;
        };
        let snap = self.places_snapshot(inst);
        self.state_mut(inst)
            .loop_exits
            .entry(loop_inst)
            .or_default()
            .push(snap);
        let _ = kind;
    }

    // ------------------------------------------------------------------
    // Simple instructions
    // ------------------------------------------------------------------

    fn lower_simple(
        &mut self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        instr: &Instr,
    ) -> Option<TraceNode> {
        match &instr.kind {
            InstrKind::Const { .. } => {
                self.set_prov(inst, instr, Prov::Const);
                None
            }
            InstrKind::Unary { op, operand, .. } => {
                let p = self.prov_of(inst, *operand);
                self.set_prov(inst, instr, Prov::derived(format!("unary:{op:?}"), vec![p]));
                None
            }
            InstrKind::Binary { op, lhs, rhs, .. } => {
                let pl = self.prov_of(inst, *lhs);
                let pr = self.prov_of(inst, *rhs);
                self.set_prov(
                    inst,
                    instr,
                    Prov::derived(format!("binary:{op:?}"), vec![pl, pr]),
                );
                None
            }
            InstrKind::Cast { operand, .. } => {
                let p = self.prov_of(inst, *operand);
                self.set_prov(inst, instr, Prov::derived("cast", vec![p]));
                None
            }
            InstrKind::Aggregate { kind, fields } => {
                let provs: Vec<Prov> = fields.iter().map(|f| self.prov_of(inst, *f)).collect();
                let op = match kind {
                    ac_frontend::AggregateKind::Adt { path, .. } => format!("agg:{path}"),
                    other => format!("agg:{other:?}"),
                };
                self.set_prov(inst, instr, Prov::derived(op, provs.clone()));
                if let Some(produced) = instr.produces {
                    self.state_mut(inst).extras.insert(
                        produced,
                        Extra {
                            aggs: Some(provs),
                            ..Extra::default()
                        },
                    );
                }
                None
            }
            InstrKind::Project { base, projection } => {
                let p = self.project_prov(inst, *base, projection);
                self.set_prov(inst, instr, p);
                None
            }
            InstrKind::Read { place } => {
                let key = self.resolve_place(&PlaceKey::of(inst, place));
                let prov = self.place_prov(&key);
                let extra = self
                    .state(key.inst)
                    .place_extras
                    .get(&key)
                    .cloned()
                    .unwrap_or_default();
                if let Some(produced) = instr.produces {
                    let state = self.state_mut(inst);
                    state.values.insert(produced, prov);
                    if extra != Extra::default() {
                        state.extras.insert(produced, extra);
                    }
                }
                None
            }
            InstrKind::Ref { place } => self.lower_ref(inst, instr, place),
            InstrKind::Store { place, value } => {
                let key = self.resolve_place(&PlaceKey::of(inst, place));
                let prov = self.prov_of(inst, *value);
                let extra = self
                    .state(inst)
                    .extras
                    .get(value)
                    .cloned()
                    .unwrap_or_default();
                self.record_store(key.clone(), prov, extra);
                let state = self.state_mut(inst);
                state.clock += 1;
                let clock = state.clock;
                state.stores.push((clock, key, *value));
                None
            }
            InstrKind::Call { target, args } => self.lower_call(inst, fid, instr, target, args),
            InstrKind::Opaque { op } => self.lower_opaque(inst, fid, instr, op),
            _ => None,
        }
    }

    fn set_prov(&mut self, inst: u32, instr: &Instr, prov: Prov) {
        if let Some(produced) = instr.produces {
            self.state_mut(inst).values.insert(produced, prov);
        }
    }

    fn prov_of(&self, inst: u32, value: ValueId) -> Prov {
        self.state(inst)
            .values
            .get(&value)
            .cloned()
            .unwrap_or(Prov::Unknown)
    }

    fn project_prov(&self, inst: u32, base: ValueId, projection: &Projection) -> Prov {
        let state = self.state(inst);
        let base_prov = state.values.get(&base).cloned().unwrap_or(Prov::Unknown);
        if let Some(aggs) = state.extras.get(&base).and_then(|e| e.aggs.as_ref()) {
            match projection {
                Projection::Field(i) => {
                    if let Some(p) = aggs.get(*i as usize) {
                        return p.clone();
                    }
                }
                Projection::Deref => return base_prov,
                Projection::Index(_) => {}
            }
        }
        Prov::derived("project", vec![base_prov])
    }

    // ------------------------------------------------------------------
    // Calls
    // ------------------------------------------------------------------

    fn lower_call(
        &mut self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        instr: &Instr,
        target: &CallTarget,
        args: &[ValueId],
    ) -> Option<TraceNode> {
        match target {
            CallTarget::Direct { function } => {
                let callee = *function;
                if self.active.contains(&callee) || self.depth >= MAX_INLINE_DEPTH {
                    return Some(Self::opaque_node(
                        instr.span,
                        true,
                        false,
                        format!(
                            "ac-binding: recursive/deep call {}",
                            self.function(callee).name
                        ),
                    ));
                }
                // Snapshot args, then inline.
                let arg_data: Vec<(Prov, Extra)> = args
                    .iter()
                    .map(|a| {
                        (
                            self.prov_of(inst, *a),
                            self.state(inst).extras.get(a).cloned().unwrap_or_default(),
                        )
                    })
                    .collect();
                let (params, body) = {
                    let f = self.function(callee);
                    (f.signature.params.clone(), f.body.clone())
                };
                let callee_inst = self.new_instance();
                for (index, param) in params.iter().enumerate() {
                    let (prov, extra) = arg_data.get(index).cloned().unwrap_or_default();
                    let state = self.state_mut(callee_inst);
                    state.values.insert(param.value, prov);
                    if extra != Extra::default() {
                        state.extras.insert(param.value, extra);
                    }
                }
                self.active.push(callee);
                self.depth += 1;
                let out = self.walk_block(callee_inst, callee, &body.instrs);
                self.depth -= 1;
                self.active.pop();

                let ret = self.returns.remove(&callee_inst).unwrap_or(Prov::Const);
                // Return-value extras: the extras of the *returned* SSA
                // value (aggregate field provenances, aliases), not an
                // arbitrary entry of the callee's extras map.
                let ret_extra = self
                    .return_vals
                    .remove(&callee_inst)
                    .and_then(|v| self.state(callee_inst).extras.get(&v).cloned())
                    .unwrap_or_default();
                let _ = fid;
                if let Some(p) = instr.produces {
                    let state = self.state_mut(inst);
                    state.values.insert(p, ret);
                    if ret_extra != Extra::default() {
                        state.extras.insert(p, ret_extra);
                    }
                }
                Some(seq_or_single(out.nodes))
            }
            CallTarget::External { path, library } => self.lower_external(
                inst,
                fid,
                instr,
                path,
                library.as_ref().map(|l| l.name.as_str()),
                args,
            ),
            CallTarget::Dynamic => {
                if let Some(p) = instr.produces {
                    self.state_mut(inst).values.insert(p, Prov::Unknown);
                }
                Some(Self::opaque_node(
                    instr.span,
                    true,
                    true,
                    "ac-binding: dynamic call".to_owned(),
                ))
            }
        }
    }

    /// External call: contract lookup, then apply semantics or `Opaque`.
    fn lower_external(
        &mut self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        instr: &Instr,
        path: &str,
        library: Option<&str>,
        args: &[ValueId],
    ) -> Option<TraceNode> {
        let arg_tys: Vec<Type> = {
            let f = self.function(fid);
            args.iter()
                .map(|a| {
                    f.values
                        .get(a.0 as usize)
                        .map_or(Type::Opaque("ac-binding: missing".to_owned()), |v| {
                            v.ty.clone()
                        })
                })
                .collect()
        };
        let m = contract::classify(path, library, &arg_tys);

        let Some(m) = m else {
            if let Some(p) = instr.produces {
                self.state_mut(inst).values.insert(p, Prov::Unknown);
            }
            return Some(Self::opaque_node(
                instr.span,
                true,
                true,
                format!("external:{path}"),
            ));
        };

        self.apply_contract(inst, fid, instr, &m, path, args, &arg_tys)
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    fn apply_contract(
        &mut self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        instr: &Instr,
        m: &contract::ContractMatch,
        path: &str,
        args: &[ValueId],
        arg_tys: &[Type],
    ) -> Option<TraceNode> {
        let _ = fid;
        let span = instr.span;
        let arg_provs: Vec<Prov> = args.iter().map(|a| self.prov_of(inst, *a)).collect();
        let derived = |op: &str| Prov::derived(op.to_owned(), arg_provs.clone());

        match m.contract {
            ContractKind::StdHandle => {
                // Distinguish stdin/stdout handles by contract id so lock
                // direction and iterator origins can be traced.
                let prov = Prov::Derived {
                    op: format!("handle:{}", m.id),
                    inputs: Vec::new(),
                };
                self.set_prov(inst, instr, prov);
                None
            }
            ContractKind::Pure => {
                self.set_prov(
                    inst,
                    instr,
                    if arg_provs.is_empty() {
                        Prov::Const
                    } else {
                        derived(&m.id)
                    },
                );
                // Index-scanner guard evidence: a whitespace predicate
                // evaluated *inside a loop body* is the structural marker
                // of cursor-based token scanning (`while i < len &&
                // buf[i].is_ascii_whitespace()`). Recorded per function
                // instance; `str::parse` over a buffer slice consults it.
                if !self.open_loops.is_empty() {
                    let encoding = match m.id.as_str() {
                        "num.is_ascii_whitespace" => Some(TokenEncoding::AsciiWhitespace),
                        "char.is_whitespace" => Some(TokenEncoding::Whitespace),
                        _ => None,
                    };
                    if let Some(encoding) = encoding {
                        let state = self.state_mut(inst);
                        if state.guard_encoding.is_none() {
                            state.guard_encoding = Some(encoding);
                        }
                    }
                }
                None
            }
            ContractKind::StreamLock
            | ContractKind::BufferedAdapter
            | ContractKind::Flush
            | ContractKind::FmtPlumbing
            | ContractKind::RangeNext
            | ContractKind::IterAdapter => {
                self.set_prov(inst, instr, derived(&m.id));
                None
            }
            ContractKind::Passthrough => {
                let p = args
                    .first()
                    .map_or(Prov::Unknown, |a| self.deref_prov(inst, *a));
                self.set_prov(inst, instr, p);
                // `String::deref`/`str::trim` yield a `&str` aliasing the
                // same buffer as the receiver: carry the resolved referent
                // alias so `&*s` places resolve through it.
                if matches!(m.id.as_str(), "string.deref" | "str.trim") {
                    if let (Some(&arg), Some(produced)) = (args.first(), instr.produces) {
                        let alias = self
                            .state(inst)
                            .extras
                            .get(&arg)
                            .and_then(|e| e.alias.clone())
                            .map(|k| self.resolve_place(&k));
                        if let Some(alias) = alias {
                            self.state_mut(inst).extras.insert(
                                produced,
                                Extra {
                                    alias: Some(alias),
                                    alias_certain: true,
                                    aggs: None,
                                },
                            );
                        }
                    }
                }
                None
            }
            ContractKind::Parse => self.apply_parse(inst, instr, m, args, span),
            ContractKind::BufferView => {
                // Index/slice access: the result is a *view* of the
                // container's content. Tag it `buffer_view` so the
                // index-scanner `parse` contract can distinguish "slice of
                // an input buffer" from the buffer itself.
                let view = args
                    .first()
                    .map_or(Prov::Unknown, |a| self.deref_prov(inst, *a));
                // `Prov::Derived` directly (not `Prov::derived`): the
                // single-input collapse would erase the `buffer_view` tag
                // the index-scanner `parse` contract keys on.
                self.set_prov(
                    inst,
                    instr,
                    Prov::Derived {
                        op: format!("buffer_view:{}", m.id),
                        inputs: vec![view],
                    },
                );
                None
            }
            ContractKind::BulkRead { .. } => Some(self.apply_bulk_read(inst, instr, m, args, span)),
            ContractKind::LinesIter
            | ContractKind::BytesIter
            | ContractKind::SplitIter
            | ContractKind::SliceIter => {
                // Record whether the iterator is backed by stdin so `next`
                // origin detection can distinguish stream vs buffer.
                let stdin_backed = arg_tys
                    .first()
                    .is_some_and(|t| contract::type_contains_pub(t, "Stdin"));
                let tag = if stdin_backed { ":stdin" } else { ":other" };
                // `split_whitespace`/`lines`/`chars` take `&str`: the
                // reference's own prov is Unknown, so dereference through
                // the alias to recover the underlying buffer provenance
                // (`Input{line_event}` / `InputBuffer`).
                let inputs: Vec<Prov> = args.iter().map(|a| self.deref_prov(inst, *a)).collect();
                self.set_prov(
                    inst,
                    instr,
                    Prov::Derived {
                        op: format!("{}:{}{}", m.id, path, tag),
                        inputs,
                    },
                );
                None
            }
            ContractKind::TokenNext | ContractKind::LineNext | ContractKind::ByteNext => {
                Some(self.apply_next(inst, instr, m, args, arg_tys))
            }
            ContractKind::IntoIter => self.apply_into_iter(inst, instr, args, arg_tys, &m.id, span),
            ContractKind::Collect => self.apply_collect(inst, instr, args, arg_tys, &m.id, span),
            ContractKind::PrintStdout => {
                let prov = arg_provs.first().cloned().unwrap_or(Prov::Const);
                self.set_prov(inst, instr, Prov::Const);
                Some(TraceNode::Write {
                    span,
                    prov,
                    contract: m.id.clone(),
                })
            }
            ContractKind::WriteStdout => {
                let stdout_bound = arg_tys
                    .first()
                    .is_some_and(|t| contract::type_contains_pub(t, "Stdout"));
                if !stdout_bound {
                    self.set_prov(inst, instr, Prov::Unknown);
                    return Some(Self::opaque_node(
                        span,
                        false,
                        true,
                        format!("write:{path}"),
                    ));
                }
                let prov = args
                    .iter()
                    .skip(1)
                    .map(|a| self.deref_prov(inst, *a))
                    .fold(Prov::Const, |acc, p| Prov::join(&acc, &p));
                self.set_prov(inst, instr, Prov::Const);
                Some(TraceNode::Write {
                    span,
                    prov,
                    contract: m.id.clone(),
                })
            }
        }
    }

    /// Record a store's provenance/extras at a resolved place, expanding
    /// aggregate field provenances into `place.Field(i)` entries so field
    /// reads (e.g. `scanner.input` inside an inlined method) resolve
    /// without a second lookup level.
    fn record_store(&mut self, key: PlaceKey, prov: Prov, extra: Extra) {
        let state = self.state_mut(key.inst);
        state.places.insert(key.clone(), prov);
        if let Some(fields) = &extra.aggs {
            for (i, field_prov) in fields.iter().enumerate() {
                let mut projections = key.projections.clone();
                projections.push(Projection::Field(u32::try_from(i).unwrap_or(u32::MAX)));
                state.places.insert(
                    PlaceKey {
                        inst: key.inst,
                        root: key.root,
                        projections,
                    },
                    field_prov.clone(),
                );
            }
        }
        if extra == Extra::default() {
            state.place_extras.remove(&key);
        } else {
            state.place_extras.insert(key, extra);
        }
    }

    /// Content provenance of an already-resolved place. When the exact
    /// place has no recorded provenance and it ends in `Deref`, falls back
    /// to the provenance stored at the referent's *reference* place:
    /// contract-produced references (`buffer_view`, `string.deref`) carry
    /// provenance describing their pointee.
    fn place_prov(&self, key: &PlaceKey) -> Prov {
        let state = self.state(key.inst);
        if let Some(p) = state.places.get(key) {
            return p.clone();
        }
        if matches!(key.projections.last(), Some(Projection::Deref)) {
            let base = PlaceKey {
                inst: key.inst,
                root: key.root,
                projections: key.projections[..key.projections.len() - 1].to_vec(),
            };
            if let Some(p) = self.state(base.inst).places.get(&base) {
                return p.clone();
            }
        }
        Prov::Unknown
    }

    /// Provenance of the *content* behind a possibly-reference argument.
    fn deref_prov(&self, inst: u32, value: ValueId) -> Prov {
        let alias = self
            .state(inst)
            .extras
            .get(&value)
            .and_then(|e| e.alias.clone());
        if let Some(alias) = alias {
            let resolved = self.resolve_place(&alias);
            let p = self.place_prov(&resolved);
            if p != Prov::Unknown {
                return p;
            }
        }
        self.state(inst)
            .values
            .get(&value)
            .cloned()
            .unwrap_or(Prov::Unknown)
    }

    // ------------------------------------------------------------------
    // Contract applications
    // ------------------------------------------------------------------

    /// `read_to_string`/`read_to_end`/`read_line` family.
    fn apply_bulk_read(
        &mut self,
        inst: u32,
        instr: &Instr,
        m: &contract::ContractMatch,
        args: &[ValueId],
        span: SourceSpan,
    ) -> TraceNode {
        let ContractKind::BulkRead { extent, line_unit } = m.contract else {
            unreachable!("apply_bulk_read contract")
        };
        let contract_id = &m.id;
        // Buffer argument is `args[1]` (`&mut String` / `&mut Vec<u8>`).
        if let Some(&buf) = args.get(1) {
            if let Some(place) = self
                .resolve_alias(inst, buf)
                .map(|k| self.resolve_place(&k))
            {
                if line_unit {
                    let event = self.push_event(EventMeta {
                        kind: ConsumeKind::Line,
                        origin: ConsumeOrigin::StdinStream,
                        span,
                        contract: contract_id.to_owned(),
                        source_event: None,
                        assumptions: Vec::new(),
                    });
                    let pinst = place.inst;
                    self.state_mut(pinst)
                        .places
                        .insert(place, Prov::input(event));
                } else {
                    let pinst = place.inst;
                    self.state_mut(pinst)
                        .places
                        .insert(place, Prov::InputBuffer { extent });
                }
            }
        }
        if let Some(p) = instr.produces {
            self.state_mut(inst)
                .values
                .insert(p, Prov::derived("bytes_read", vec![Prov::Const]));
        }
        if line_unit {
            // The buffer now holds one line; emit the consume node.
            TraceNode::Consume {
                event: self.last_event_id(),
            }
        } else {
            TraceNode::BulkRead {
                span,
                extent,
                buffer_prov: Prov::InputBuffer { extent },
            }
        }
    }

    fn last_event_id(&self) -> EventId {
        u32::try_from(self.events.len().saturating_sub(1)).unwrap_or(u32::MAX)
    }

    /// `str::parse`: converts a token `&str` to a typed value.
    ///
    /// Two input-derived cases:
    /// - Provenance is already a recorded consumption (`Input{event}`,
    ///   e.g. `SplitWhitespace::next` output): pass it through — the
    ///   consume was emitted by `next`.
    /// - Provenance is a `buffer_view` slice of an `InputBuffer` *and* the
    ///   function instance showed a loop-guarded whitespace predicate
    ///   (index-scanner shape): the parse is the token terminal — emit one
    ///   `Token` consume from the whole-input buffer, with an explicit
    ///   assumption that cursor monotonicity/bounds guards hold.
    fn apply_parse(
        &mut self,
        inst: u32,
        instr: &Instr,
        m: &contract::ContractMatch,
        args: &[ValueId],
        span: SourceSpan,
    ) -> Option<TraceNode> {
        let p = args
            .first()
            .map_or(Prov::Unknown, |a| self.deref_prov(inst, *a));
        if is_buffer_slice_prov(&p) {
            if let Some(encoding) = self.state(inst).guard_encoding {
                let assumption = self.assumption(
                    ASSUME_INDEX_SCANNER,
                    "index_scanner_guard",
                    "index-scanner token consume: cursor monotonic advance and bounds guard inferred from loop-guarded whitespace checks (not verified)",
                );
                let event = self.push_event(EventMeta {
                    kind: ConsumeKind::Token { encoding },
                    origin: ConsumeOrigin::WholeInputBuffer,
                    span,
                    contract: m.id.clone(),
                    source_event: None,
                    assumptions: vec![assumption],
                });
                if let Some(produced) = instr.produces {
                    self.state_mut(inst)
                        .values
                        .insert(produced, Prov::input(event));
                }
                return Some(TraceNode::Consume { event });
            }
        }
        let prov = match p {
            Prov::Input { event } => Prov::input(event),
            Prov::InputUnknown | Prov::InputBuffer { .. } => Prov::InputUnknown,
            Prov::Const => Prov::Const,
            other => Prov::derived("parse", vec![other]),
        };
        self.set_prov(inst, instr, prov);
        None
    }

    /// `next` on token/line/byte iterators.
    fn apply_next(
        &mut self,
        inst: u32,
        instr: &Instr,
        m: &contract::ContractMatch,
        args: &[ValueId],
        arg_tys: &[Type],
    ) -> TraceNode {
        let kind = match m.contract {
            ContractKind::TokenNext => {
                let enc = arg_tys
                    .first()
                    .and_then(|t| ref_pointee_adt(t))
                    .map_or(TokenEncoding::Unknown, contract::split_encoding);
                ConsumeKind::Token { encoding: enc }
            }
            ContractKind::LineNext => ConsumeKind::Line,
            ContractKind::ByteNext => ConsumeKind::Byte,
            _ => unreachable!("apply_next contract"),
        };

        let origin = args
            .first()
            .map_or(ConsumeOrigin::Unknown, |a| self.iter_origin(inst, *a));

        let mut assumptions = Vec::new();
        if matches!(m.contract, ContractKind::TokenNext)
            && matches!(origin, ConsumeOrigin::StdinStream)
        {
            assumptions.push(self.assumption(
                ASSUME_TOKEN_BOUNDARY,
                "reader_token_boundary",
                "stream token boundary assumed whitespace-delimiting (unverified predicates)",
            ));
        }

        let source_event = match origin {
            ConsumeOrigin::LineBuffer { line_event } => Some(line_event),
            _ => None,
        };
        let event = self.push_event(EventMeta {
            kind,
            origin,
            span: instr.span,
            contract: m.id.clone(),
            source_event,
            assumptions,
        });
        if let Some(p) = instr.produces {
            self.state_mut(inst).values.insert(p, Prov::input(event));
        }
        TraceNode::Consume { event }
    }

    /// Determine where an iterator's bytes come from via its provenance.
    fn iter_origin(&self, inst: u32, receiver: ValueId) -> ConsumeOrigin {
        let state = self.state(inst);
        let alias = state
            .extras
            .get(&receiver)
            .and_then(|e| e.alias.as_ref())
            .cloned();
        let prov = alias
            .map(|k| self.place_prov(&self.resolve_place(&k)))
            .filter(|p| *p != Prov::Unknown)
            .or_else(|| state.values.get(&receiver).cloned())
            .unwrap_or(Prov::Unknown);
        origin_of_iter_prov(&prov)
    }

    /// `into_iter`: detect `Range` → record bounds for trip detection.
    fn apply_into_iter(
        &mut self,
        inst: u32,
        instr: &Instr,
        args: &[ValueId],
        arg_tys: &[Type],
        contract_id: &str,
        span: SourceSpan,
    ) -> Option<TraceNode> {
        let mut extra = Extra::default();
        if let Some(&arg) = args.first() {
            let field_provs = {
                let state = self.state(inst);
                state
                    .extras
                    .get(&arg)
                    .and_then(|e| e.aggs.clone())
                    .or_else(|| {
                        state
                            .extras
                            .get(&arg)
                            .and_then(|e| e.alias.as_ref())
                            .map(|k| self.resolve_place(k))
                            .and_then(|k| {
                                self.state(k.inst)
                                    .place_extras
                                    .get(&k)
                                    .and_then(|e| e.aggs.clone())
                            })
                    })
            };
            let is_range = arg_tys
                .first()
                .is_some_and(|t| contract::type_contains_pub(t, "core::ops::range::Range"));
            if is_range {
                if let Some(fields) = field_provs {
                    if fields.len() == 2 {
                        extra.aggs = Some(fields.clone());
                        self.state_mut(inst).range_iters.push((
                            inst,
                            span,
                            fields[0].clone(),
                            fields[1].clone(),
                        ));
                    }
                }
            }
        }
        let arg_provs: Vec<Prov> = args.iter().map(|a| self.prov_of(inst, *a)).collect();
        let prov = Prov::Derived {
            op: contract_id.to_owned(),
            inputs: arg_provs,
        };
        if let Some(p) = instr.produces {
            let state = self.state_mut(inst);
            state.values.insert(p, prov);
            if extra != Extra::default() {
                state.extras.insert(p, extra);
            }
        }
        None
    }

    /// `Iterator::collect`: the bytes→token chain yields exactly one
    /// whitespace token; `Range`/`Vec` collects are pure; other
    /// input-capable terminals degrade to `Opaque`.
    fn apply_collect(
        &mut self,
        inst: u32,
        instr: &Instr,
        args: &[ValueId],
        arg_tys: &[Type],
        contract_id: &str,
        span: SourceSpan,
    ) -> Option<TraceNode> {
        let arg0_ty = arg_tys.first();
        if arg0_ty.is_some_and(contract::is_token_chain) {
            let assumption = self.assumption(
                ASSUME_TOKEN_BOUNDARY,
                "reader_token_boundary",
                "bytes() chain skip/take predicates assumed whitespace-delimiting",
            );
            let event = self.push_event(EventMeta {
                kind: ConsumeKind::Token {
                    encoding: TokenEncoding::Whitespace,
                },
                origin: ConsumeOrigin::StdinStream,
                span,
                contract: contract_id.to_owned(),
                source_event: None,
                assumptions: vec![assumption],
            });
            if let Some(p) = instr.produces {
                self.state_mut(inst).values.insert(p, Prov::input(event));
            }
            return Some(TraceNode::Consume { event });
        }
        if arg0_ty.is_some_and(|t| {
            contract::type_contains_pub(t, "core::ops::range::Range")
                || contract::type_contains_pub(t, "alloc::vec::Vec")
        }) {
            let provs: Vec<Prov> = args.iter().map(|a| self.prov_of(inst, *a)).collect();
            if let Some(p) = instr.produces {
                self.state_mut(inst).values.insert(
                    p,
                    Prov::Derived {
                        op: contract_id.to_owned(),
                        inputs: provs,
                    },
                );
            }
            return None;
        }
        // Input-buffer-backed collect (`slice::iter → map → collect` in
        // index scanners): pure materialization of bytes already read by
        // the bulk read — propagate provenance, emit no consumption (the
        // token terminal is `str::parse`).
        if let Some(&arg) = args.first() {
            let p = self.prov_of(inst, arg);
            if prov_contains_input_buffer(&p) {
                if let Some(produced) = instr.produces {
                    self.state_mut(inst)
                        .values
                        .insert(produced, Prov::derived(contract_id.to_owned(), vec![p]));
                }
                return None;
            }
        }
        // Unknown iterator terminal: may consume arbitrary remaining input.
        if let Some(p) = instr.produces {
            self.state_mut(inst).values.insert(p, Prov::Unknown);
        }
        Some(Self::opaque_node(
            span,
            true,
            false,
            format!("collect:{}", path_of(arg0_ty)),
        ))
    }

    // ------------------------------------------------------------------
    // Opaque instructions
    // ------------------------------------------------------------------

    fn lower_opaque(
        &mut self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        instr: &Instr,
        op: &ac_frontend::OpaqueOp,
    ) -> Option<TraceNode> {
        let operation = op.operation.as_str();
        if operation.starts_with("llbc.") {
            if let Some(call) = &op.call {
                if let CallTarget::External { path, library } = &call.target {
                    return self.lower_external(
                        inst,
                        fid,
                        instr,
                        path,
                        library.as_ref().map(|l| l.name.as_str()),
                        &call.args,
                    );
                }
                if let CallTarget::Dynamic = call.target {
                    if let Some(p) = instr.produces {
                        self.state_mut(inst).values.insert(p, Prov::Unknown);
                    }
                    return Some(Self::opaque_node(
                        instr.span,
                        true,
                        true,
                        "llbc.call::dynamic".to_owned(),
                    ));
                }
            }
            if operation == "llbc.rvalue::ref" {
                self.apply_ref_rvalue(inst, fid, instr);
                return None;
            }
            // All other `llbc.*` markers carry no IO semantics.
            if let Some(p) = instr.produces {
                self.state_mut(inst).values.insert(p, Prov::Unknown);
            }
            return None;
        }
        // Non-LLBC opaque: conservative.
        if let Some(p) = instr.produces {
            self.state_mut(inst).values.insert(p, Prov::Unknown);
        }
        // `OpaqueOp` carries no effect set; be conservative.
        let may_io = true;
        Some(Self::opaque_node(
            instr.span,
            may_io,
            may_io,
            operation.to_owned(),
        ))
    }

    /// `llbc.rvalue::ref`: recover the referent place by type+recency.
    fn apply_ref_rvalue(&mut self, inst: u32, fid: ac_frontend::FunctionId, instr: &Instr) {
        let Some(produced) = instr.produces else {
            return;
        };
        let ty = {
            let f = self.function(fid);
            f.values
                .get(produced.0 as usize)
                .map_or(Type::Opaque("ac-binding: ref".to_owned()), |v| v.ty.clone())
        };
        let (alias, certain) = self.resolve_ref_target(inst, fid, &ty);
        let extra = Extra {
            alias,
            alias_certain: certain,
            aggs: None,
        };
        let state = self.state_mut(inst);
        let has_alias = extra.alias.is_some();
        state.values.insert(produced, Prov::Unknown);
        state.extras.insert(produced, extra);
        if !certain && has_alias {
            self.assumption(
                ASSUME_REF_TARGET,
                "ref_target_probable",
                "reference target resolved by most-recent-store heuristic (ambiguous)",
            );
        }
    }

    // ------------------------------------------------------------------
    // Helpers
    // ------------------------------------------------------------------

    fn opaque_node(span: SourceSpan, may_read: bool, may_write: bool, detail: String) -> TraceNode {
        TraceNode::Opaque {
            span,
            may_read,
            may_write,
            detail,
        }
    }

    fn push_event(&mut self, meta: EventMeta) -> EventId {
        let id = u32::try_from(self.events.len()).unwrap_or(u32::MAX);
        self.events.push(meta);
        id
    }

    fn assumption(&mut self, id: &str, kind: &str, note: &str) -> Assumption {
        if let Some(existing) = self.assumptions.iter().find(|a| a.id == id) {
            return existing.clone();
        }
        let assumption = Assumption {
            id: id.to_owned(),
            tier: AssumptionTier::EnvironmentContract,
            predicate: AssumptionPredicate {
                kind: kind.to_owned(),
                parameters: BTreeMap::default(),
            },
            state: AssumptionState::Candidate,
            depends_on: Vec::new(),
            residuals: vec![note.to_owned()],
        };
        self.assumptions.push(assumption.clone());
        assumption
    }

    /// `&place`/`&mut place`: unlike the old `llbc.rvalue::ref` opaque
    /// (which guessed the referent by type+recency), the IR names the
    /// exact place — record it as a *certain* alias so `&mut buf`
    /// arguments resolve to the buffer's place for consume tracking.
    fn lower_ref(&mut self, inst: u32, instr: &Instr, place: &Place) -> Option<TraceNode> {
        if let Some(produced) = instr.produces {
            let key = self.resolve_place(&PlaceKey::of(inst, place));
            let state = self.state_mut(inst);
            state.values.insert(produced, Prov::Unknown);
            state.extras.insert(
                produced,
                Extra {
                    alias: Some(key),
                    alias_certain: true,
                    aggs: None,
                },
            );
        }
        None
    }

    /// Resolve the place an alias-carrying value refers to.
    fn resolve_alias(&self, inst: u32, value: ValueId) -> Option<PlaceKey> {
        self.state(inst)
            .extras
            .get(&value)
            .and_then(|e| e.alias.clone())
    }

    /// Chase `Deref` projections in a place key through stored reference
    /// aliases: `base.Deref.rest` denotes `(*base).rest`, and `base`'s
    /// stored extras name the referent place. Bounded like ac-resource's
    /// place resolution; unresolved keys are returned unchanged.
    fn resolve_place(&self, key: &PlaceKey) -> PlaceKey {
        let mut key = key.clone();
        for _ in 0..8 {
            let Some(pos) = key
                .projections
                .iter()
                .rposition(|p| matches!(p, Projection::Deref))
            else {
                break;
            };
            let base = PlaceKey {
                inst: key.inst,
                root: key.root,
                projections: key.projections[..pos].to_vec(),
            };
            let rest = key.projections[pos + 1..].to_vec();
            let Some(alias) = self
                .state(key.inst)
                .place_extras
                .get(&base)
                .and_then(|e| e.alias.clone())
            else {
                break;
            };
            let mut projections = alias.projections.clone();
            projections.extend(rest);
            key = PlaceKey {
                inst: alias.inst,
                root: alias.root,
                projections,
            };
        }
        key
    }

    /// Resolve the target place of a `Type::Ref` value: most recent store
    /// in the same instance whose value type is compatible with the
    /// pointee. Returns `(place, certain)`.
    fn resolve_ref_target(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        ty: &Type,
    ) -> (Option<PlaceKey>, bool) {
        let Some(pointee) = ref_pointee(ty) else {
            return (None, false);
        };
        let state = self.state(inst);
        let f = self.function(fid);
        let mut first: Option<PlaceKey> = None;
        let mut ambiguous = false;
        for (_, place, vid) in state.stores.iter().rev() {
            if place.inst != inst {
                continue;
            }
            let Some(stored_ty) = f.values.get(vid.0 as usize).map(|v| &v.ty) else {
                continue;
            };
            if place_value_matches(stored_ty, pointee) {
                if first.is_none() {
                    first = Some(place.clone());
                } else {
                    ambiguous = true;
                    break;
                }
            }
        }
        if first.is_none() && interesting_pointee(pointee) {
            // Generic-return calls (`collect::<String>()`, `lines()`,
            // adapters) leave `Opaque` value types, so the type-directed
            // match above cannot see them. Fall back to the most recent
            // store of a non-constant value — still `Probable`, and the
            // assumption is recorded by the caller.
            for (_, place, _) in state.stores.iter().rev() {
                if place.inst != inst {
                    continue;
                }
                let prov = state.places.get(place);
                if prov.is_some_and(|p| *p != Prov::Const && *p != Prov::Unknown) {
                    return (Some(place.clone()), false);
                }
            }
        }
        match first {
            Some(p) => (Some(p), !ambiguous),
            None => (None, false),
        }
    }

    fn places_snapshot(&self, inst: u32) -> PlaceSnap {
        let state = self.state(inst);
        PlaceSnap {
            provs: state.places.clone(),
            extras: state.place_extras.clone(),
        }
    }

    fn restore_places(&mut self, inst: u32, snap: &PlaceSnap) {
        let state = self.state_mut(inst);
        state.places.clone_from(&snap.provs);
        state.place_extras.clone_from(&snap.extras);
    }
}

// ----------------------------------------------------------------------
// Free helpers
// ----------------------------------------------------------------------

fn seq_or_single(nodes: Vec<TraceNode>) -> TraceNode {
    match nodes.len() {
        1 => nodes.into_iter().next().expect("len 1"),
        _ => TraceNode::Seq { nodes },
    }
}

fn join_snaps(a: &PlaceSnap, b: &PlaceSnap) -> PlaceSnap {
    let mut provs = a.provs.clone();
    for (k, pb) in &b.provs {
        match provs.get(k) {
            Some(pa) => {
                provs.insert(k.clone(), Prov::join(pa, pb));
            }
            None => {
                provs.insert(k.clone(), pb.clone());
            }
        }
    }
    // Extras are definite facts: keep only where all snapshots agree.
    let mut extras = a.extras.clone();
    for (k, eb) in &b.extras {
        match extras.get(k) {
            Some(ea) if ea == eb => {}
            _ => {
                extras.remove(k);
            }
        }
    }
    for k in extras.keys() {
        if !b.extras.contains_key(k) {
            // Present in a but not b: on b's path the place holds whatever
            // it held before — keep only if b also has the key in provs
            // with same extra? Conservative: drop.
        }
    }
    // Extras survive only where both snapshots agree exactly.
    let agreed: Vec<PlaceKey> = extras
        .keys()
        .filter(|k| {
            b.extras
                .get(*k)
                .is_some_and(|eb| extras.get(*k) == Some(eb))
        })
        .cloned()
        .collect();
    extras.retain(|k, _| agreed.contains(k));
    PlaceSnap { provs, extras }
}

fn merge_divergence(divs: &[Option<Diverge>]) -> Diverge {
    let present: Vec<Diverge> = divs.iter().flatten().copied().collect();
    if present.is_empty() {
        return Diverge::Mixed;
    }
    let first = present[0];
    if present.iter().all(|d| *d == first) {
        first
    } else {
        Diverge::Mixed
    }
}

/// `(phi ValueId, non-backedge input ValueIds)` for φ instructions inside
/// a loop body that have a `LoopBackedge` input.
fn collect_loop_phis(body: &Block) -> Vec<(ValueId, Vec<ValueId>)> {
    fn walk(block: &Block, out: &mut Vec<(ValueId, Vec<ValueId>)>) {
        for instr in &block.instrs {
            if let InstrKind::Phi { inputs } = &instr.kind {
                let has_back = inputs
                    .iter()
                    .any(|i| i.edge == ac_frontend::PhiEdge::LoopBackedge);
                if has_back {
                    if let Some(p) = instr.produces {
                        let entry_inputs: Vec<ValueId> = inputs
                            .iter()
                            .filter(|i| i.edge == ac_frontend::PhiEdge::LoopEntry)
                            .map(|i| i.value)
                            .collect();
                        out.push((p, entry_inputs));
                    }
                }
            }
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    walk(then_block, out);
                    if let Some(b) = else_block {
                        walk(b, out);
                    }
                }
                InstrKind::Loop { body, .. } => walk(body, out),
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        walk(&arm.body, out);
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(body, &mut out);
    out
}

/// Back-edge input [`ValueId`]s of a phi instruction.
fn backedge_inputs(body: &Block, phi: ValueId) -> Vec<ValueId> {
    fn find(block: &Block, phi: ValueId, out: &mut Vec<ValueId>) {
        for instr in &block.instrs {
            if instr.produces == Some(phi) {
                if let InstrKind::Phi { inputs } = &instr.kind {
                    for i in inputs {
                        if i.edge == ac_frontend::PhiEdge::LoopBackedge {
                            out.push(i.value);
                        }
                    }
                }
                return;
            }
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    find(then_block, phi, out);
                    if let Some(b) = else_block {
                        find(b, phi, out);
                    }
                }
                InstrKind::Loop { body, .. } => find(body, phi, out),
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        find(&arm.body, phi, out);
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    find(body, phi, &mut out);
    out
}

/// Provenances of a phi's back-edge inputs under the current state.
fn backedge_provs(it: &Interpreter<'_>, inst: u32, body: &Block, phi: ValueId) -> Vec<Prov> {
    backedge_inputs(body, phi)
        .iter()
        .map(|v| it.prov_of(inst, *v))
        .collect()
}

/// Pointee type of a `Type::Ref`.
fn ref_pointee(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Ref { pointee, .. } => Some(pointee),
        _ => None,
    }
}

/// ADT path of a `Type::Ref`'s pointee.
fn ref_pointee_adt(ty: &Type) -> Option<&str> {
    match ty {
        Type::Ref { pointee, .. } => match pointee.as_ref() {
            Type::Adt { path, .. } => Some(path.as_str()),
            _ => None,
        },
        _ => None,
    }
}

/// Pointee types worth a provenance fallback when the stored value's type
/// is `Opaque` (generic returns): strings, slices, and std iterator /
/// reader / writer ADTs.
fn interesting_pointee(pointee: &Type) -> bool {
    match pointee {
        Type::Str | Type::Slice { .. } => true,
        Type::Adt { path, .. } => [
            "String",
            "Lines",
            "Bytes",
            "Split",
            "Chars",
            "BufReader",
            "BufWriter",
            "StdinLock",
            "StdoutLock",
            "Range",
        ]
        .iter()
        .any(|n| path.contains(n)),
        _ => false,
    }
}

/// Whether a stored value's type can be the referent of a `&pointee` ref:
/// exact match, plus the `str`/slice fat-pointer case where the referent
/// place holds a `&str`/`&[T]` value.
fn place_value_matches(stored_ty: &Type, pointee: &Type) -> bool {
    if stored_ty == pointee {
        return true;
    }
    match (stored_ty, pointee) {
        (Type::Ref { pointee: inner, .. }, Type::Str) => inner.as_ref() == &Type::Str,
        (Type::Ref { pointee: inner, .. }, Type::Slice { .. }) => {
            matches!(inner.as_ref(), Type::Slice { .. })
        }
        _ => false,
    }
}

/// Whether `prov` transitively contains [`Prov::InputBuffer`].
fn prov_contains_input_buffer(prov: &Prov) -> bool {
    match prov {
        Prov::InputBuffer { .. } => true,
        Prov::Derived { inputs, .. } => inputs.iter().any(prov_contains_input_buffer),
        Prov::Choice { arms } => arms.iter().any(prov_contains_input_buffer),
        _ => false,
    }
}

/// Whether `prov` is (or contains) a `buffer_view` node whose inputs reach
/// [`Prov::InputBuffer`] — i.e. an index/slice view of bulk-read input,
/// the shape produced by index-based scanners.
fn is_buffer_slice_prov(prov: &Prov) -> bool {
    match prov {
        Prov::Derived { op, inputs } => {
            (op.starts_with("buffer_view") && inputs.iter().any(prov_contains_input_buffer))
                || inputs.iter().any(is_buffer_slice_prov)
        }
        Prov::Choice { arms } => arms.iter().any(is_buffer_slice_prov),
        _ => false,
    }
}

/// Derive consume origin from an iterator provenance chain.
fn origin_of_iter_prov(prov: &Prov) -> ConsumeOrigin {
    match prov {
        Prov::Input { event } => ConsumeOrigin::LineBuffer { line_event: *event },
        Prov::InputBuffer { extent } => origin_of_buffer(*extent),
        Prov::Derived { op, inputs } => {
            if op.contains("split") || op.contains("chars") {
                // Token iterator over a string buffer: inspect its source.
                match inputs.first() {
                    Some(Prov::Input { event }) => ConsumeOrigin::LineBuffer { line_event: *event },
                    Some(Prov::InputBuffer { extent }) => origin_of_buffer(*extent),
                    _ => ConsumeOrigin::Unknown,
                }
            } else if op.ends_with(":stdin") {
                ConsumeOrigin::StdinStream
            } else {
                ConsumeOrigin::Unknown
            }
        }
        _ => ConsumeOrigin::Unknown,
    }
}

fn origin_of_buffer(extent: BufferExtent) -> ConsumeOrigin {
    match extent {
        BufferExtent::WholeInput => ConsumeOrigin::WholeInputBuffer,
        _ => ConsumeOrigin::Unknown,
    }
}

fn path_of(ty: Option<&Type>) -> String {
    ty.and_then(|t| match t {
        Type::Adt { path, .. } => Some(path.clone()),
        _ => None,
    })
    .unwrap_or_else(|| "unknown".to_owned())
}
