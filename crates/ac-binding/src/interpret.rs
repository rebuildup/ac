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

use std::collections::{BTreeMap, HashMap, HashSet};

use ac_analysis::{Assumption, AssumptionPredicate, AssumptionState, AssumptionTier};
use ac_frontend::{
    BinaryOp, Block, CallTarget, ConstValue, FunctionId, Instr, InstrKind, Label, LoopKind,
    MatchArm, OpSemantics, PhiEdge, Place, Program, Projection, SourceSpan, Type, UnaryOp, ValueId,
};

use crate::bind::nodes_read_input;
use crate::contract::{self, ContractKind};
use crate::itersem::{self, DrainFx, IterSem};
use crate::model::{
    AffineExpr, ArmGuard, BufferExtent, ConsumeKind, ConsumeOrigin, EventMeta, FunctionSummary,
    IoReport, TokenEncoding, Trace, TraceNode,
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
    /// `(start, end)` provenances of the innermost `core::ops::range::Range`
    /// an iterator adapter chain is built on, propagated through
    /// count-preserving adapters (`iter.map`). Lets `iter.collect` recover
    /// the symbolic trip count for iterator chains whose per-element reads
    /// happen inside a closure shim (issue #300).
    iter_range: Option<(Prov, Prov)>,
    /// Affine form of the `iter_range` end value over input events, when
    /// recoverable. Carried alongside `iter_range` so `iter.collect` can
    /// verify trips like `n - 1` that [`Prov`] collapses away.
    iter_end_affine: Option<AffineExpr>,
    /// Affine form of the `iter_range` start value, paired with
    /// `iter_end_affine` so loop trips can recover `end - start`.
    iter_start_affine: Option<AffineExpr>,
    /// Affine form of this value over input events, for integer scalars.
    /// Propagates through stores/loads/aggregate fields exactly like the
    /// other extras, so local copies keep the expression.
    affine: Option<AffineExpr>,
    /// Per-field extras of an aggregate value, parallel to `aggs` —
    /// boxed because [`Extra`] is recursive through aggregates.
    field_extras: Option<Vec<Option<Box<Extra>>>>,
    /// Def-path of the closure ADT (`<parent>::Closure`) when this value
    /// is a closure aggregate — recorded at `Aggregate` creation and
    /// propagated through stores/loads/params like the other extras, so
    /// `Fn*::call*` receivers resolve their shim inside generic callees
    /// (issue #371).
    closure_def: Option<String>,
    /// Source span of the closure expression that produced
    /// [`Self::closure_def`]. Charon names every closure in one function
    /// `<parent>::Closure`, so same-named `call*` shims are
    /// disambiguated by which shim's instruction spans fall inside this
    /// span (#384).
    closure_span: Option<SourceSpan>,
    /// Iterator consumption semantics composed at adapter-constructor
    /// calls, so drain terminals (`collect`, `for_each`, `fold`, …) and
    /// `next` pulls interpret the chain compositionally instead of
    /// relying on collect-specific type checks (issue #382).
    iter_sem: Option<itersem::IterSem>,
}

/// Per-element trace of a closure shim, classified for [`IterSem`]
/// drain placement (#382).
#[derive(Debug)]
enum ShimFx {
    /// The shim performs no input reads, writes, or opaque IO.
    Pure,
    /// The shim's nodes may be embedded in a `Repeat` body.
    Embed(Vec<TraceNode>),
    /// The shim may read input through an uncontracted path — its
    /// per-element consumption cannot be placed.
    Unmodelable,
    /// No `<parent>::{call,call_mut,call_once}` shim exists.
    Missing,
}

/// Outcome of an iterator drain or pull.
enum DrainOutcome {
    /// Handled: `Some(node)` emits a trace node, `None` is pure.
    Handled(Option<TraceNode>),
    /// Not handled — keep the legacy contract path.
    Defer,
}

/// Result of resolving a drain's per-element effects (#384).
enum DrainResolve {
    /// Per-element trace nodes in pull order.
    Nodes(Vec<TraceNode>),
    /// Proven per-element effects that cannot be placed (inexact
    /// closure multiplicity) — honestly `Opaque`.
    Blocked,
    /// Effects the model cannot prove either way — defer to the
    /// legacy contract path rather than risk a wrong verdict.
    Unknown,
}

/// `Iterator` methods that may stop pulling before exhaustion
/// (`any`/`find`/`position`/…): consumption cannot be bounded, so only
/// purity is verifiable (#382).
const ITER_EARLY_LEAVES: &[&str] = &[
    "all",
    "any",
    "find",
    "find_map",
    "position",
    "rposition",
    "try_fold",
    "try_for_each",
    "try_reduce",
    "try_rfold",
    "try_collect",
    "cmp",
    "partial_cmp",
    "eq",
    "ne",
    "lt",
    "le",
    "gt",
    "ge",
    "advance_by",
    "nth",
    "next_chunk",
    "fold_while",
];

/// `Iterator` methods that drain the receiver to exhaustion (or consume
/// it completely for eager consumers): per-element effects can be
/// placed in a fixed-count `Repeat` when the chain's drain count is
/// known (#382).
const ITER_DRAIN_LEAVES: &[&str] = &[
    "for_each",
    "fold",
    "rfold",
    "reduce",
    "sum",
    "product",
    "max",
    "min",
    "max_by",
    "min_by",
    "max_by_key",
    "min_by_key",
    "last",
    "count",
    "unzip",
    "partition",
    "collect_vec",
    "join",
    "sorted",
    "sorted_unstable",
    "sorted_by",
    "sorted_by_key",
    "sorted_unstable_by",
    "next_tuple",
    "collect_tuple",
    "counts",
    "exactly_one",
    "at_most_one",
    "k_smallest",
    "k_largest",
    "format",
    "from_iter",
    "extend",
];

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
    /// `into_iter` on `Range` aggregates: `(instance, span, start, end,
    /// trip affine)` — the affine is `end - start` over input events
    /// when both bounds' forms are recoverable.
    range_iters: Vec<(u32, SourceSpan, Prov, Prov, Option<AffineExpr>)>,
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
    /// Call-site spans parallel to `active`; the first entry is the call
    /// instruction in the interpreted (root) function.
    call_spans: Vec<SourceSpan>,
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
            call_spans: Vec::new(),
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
        if std::env::var_os("AC_DEBUG_CLOSURE").is_some() {
            eprintln!("CLOSURE_PHASE entry inst={inst}");
        }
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
            if std::env::var_os("AC_DEBUG_CLOSURE").is_some() {
                eprintln!("CLOSURE_PHASE summary inst={inst} fn={name}");
            }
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
                        let guards = vec![ArmGuard::Unknown; arm_nodes.len()];
                        nodes.push(TraceNode::Choice {
                            arms: arm_nodes,
                            guards,
                        });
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
                        nodes.push(TraceNode::Choice {
                            arms: arm_nodes,
                            guards: arms.iter().map(|a| match_guard(&a.pattern)).collect(),
                        });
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
                InstrKind::Loop {
                    kind, body, label, ..
                } => {
                    let out = self.walk_loop(inst, fid, *kind, *label, body, instr.span);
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
        label: Option<Label>,
        body: &Block,
        span: SourceSpan,
    ) -> WalkOut {
        let loop_inst = self.next_loop;
        self.next_loop += 1;
        self.open_loops.push(loop_inst);

        let (trip, trip_expr) = self.detect_loop_trip(inst, fid, kind, label, body, span);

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
                trip_expr,
                body: best_nodes,
            }],
            diverge,
        }
    }

    /// Trip provenance for one loop. `LoopKind::While` carries its guard
    /// directly; `LoopKind::Loop` covers both `for` loops (range-trip
    /// detection) and the canonical `while` lowering — a body that opens
    /// (after leading φs) with a guard `If` where exactly one arm exits
    /// the loop. Recognizable affine guards (`i < n` ascending from 0 by
    /// +1, `i > 0` descending to 0 by -1) yield the bound's provenance;
    /// anything else stays [`Prov::Unknown`].
    /// Returns the trip [`Prov`] plus, when the range form is recognized,
    /// the recovered affine trip expression (`end - start` over input
    /// events) for exact spec-count verification.
    fn detect_loop_trip(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        kind: LoopKind,
        label: Option<Label>,
        body: &Block,
        span: SourceSpan,
    ) -> (Prov, Option<AffineExpr>) {
        match kind {
            LoopKind::While { cond } => (
                self.while_guard_trip(inst, fid, cond, true, label, body, None),
                None,
            ),
            LoopKind::Loop => {
                // SSA-style leading `If`-break guard first; an `Unknown`
                // result falls through — the same `If` may be the
                // cell-based lowering (cond is a `Read` of a bool cell).
                if let Some((cond, positive, guard)) = while_guard_site(body, label) {
                    let prov =
                        self.while_guard_trip(inst, fid, cond, positive, label, body, Some(guard));
                    if prov != Prov::Unknown {
                        return (prov, None);
                    }
                }
                if let Some(site) = self.cell_guard_site(inst, fid, label, body) {
                    let prov = self.cell_guard_trip(inst, fid, label, body, &site);
                    if prov != Prov::Unknown {
                        return (prov, None);
                    }
                }
                self.detect_range_trip(inst, span)
            }
        }
    }

    /// Derive an affine trip [`Prov`] from a while-style guard.
    ///
    /// `positive` is `true` when the loop continues while `cond` holds,
    /// `false` when it continues while `cond` is false (break-on-true
    /// lowering). Only two shapes produce a [`Prov`]:
    ///
    /// - `i < bound` with `i` a header φ stepping `+1` per iteration from
    ///   constant `0` → trip ≡ `bound`.
    /// - `i > 0` with `i` stepping `-1` → trip ≡ the φ's entry value.
    ///
    /// `<=`/`>=` guards and non-unit or non-constant steps stay
    /// [`Prov::Unknown`]: the trip differs from the bound by an offset the
    /// provenance lattice cannot express, so claiming it would be
    /// unsound. Loops with early `break`/`continue`/`return`/`abort`
    /// exits are likewise rejected — the actual trip can be smaller than
    /// the guard bound.
    #[allow(clippy::too_many_arguments)]
    fn while_guard_trip(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        cond: ValueId,
        positive: bool,
        label: Option<Label>,
        body: &Block,
        guard: Option<usize>,
    ) -> Prov {
        let func_body = &self.program.functions[fid.0 as usize].body;
        let Some(prod) = find_producer(func_body, cond) else {
            return Prov::Unknown;
        };
        let InstrKind::Binary { op, lhs, rhs, .. } = &prod.kind else {
            return Prov::Unknown;
        };
        if !matches!(
            op,
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
        ) {
            return Prov::Unknown;
        }
        // Continue-condition operator: negate when the loop continues on
        // `!cond` (break-on-true guard).
        let mut cont_op = *op;
        if !positive {
            cont_op = match cont_op {
                BinaryOp::Lt => BinaryOp::Ge,
                BinaryOp::Le => BinaryOp::Gt,
                BinaryOp::Gt => BinaryOp::Le,
                BinaryOp::Ge => BinaryOp::Lt,
                other => other,
            };
        }

        // Header φs are the leading Phi instructions of the body.
        let header_phis: Vec<(ValueId, &Instr)> = body
            .instrs
            .iter()
            .take_while(|i| matches!(i.kind, InstrKind::Phi { .. }))
            .filter_map(|i| i.produces.map(|p| (p, i)))
            .collect();

        // Identify the induction side: the operand produced by a header
        // φ. The other side is the bound and must be loop-invariant.
        let body_values = produced_values(body);
        let (counter, bound, op) = if header_phis.iter().any(|(p, _)| *p == *lhs) {
            (*lhs, *rhs, cont_op)
        } else if header_phis.iter().any(|(p, _)| *p == *rhs) {
            (*rhs, *lhs, swap_cmp(cont_op))
        } else {
            return Prov::Unknown;
        };
        if body_values.contains(&bound) {
            return Prov::Unknown;
        }
        let Some((_, phi_instr)) = header_phis.iter().find(|(p, _)| *p == counter) else {
            return Prov::Unknown;
        };
        let InstrKind::Phi { inputs } = &phi_instr.kind else {
            return Prov::Unknown;
        };
        let entries: Vec<ValueId> = inputs
            .iter()
            .filter(|i| i.edge == PhiEdge::LoopEntry)
            .map(|i| i.value)
            .collect();
        let backedges: Vec<ValueId> = inputs
            .iter()
            .filter(|i| i.edge == PhiEdge::LoopBackedge)
            .map(|i| i.value)
            .collect();
        let [entry] = entries.as_slice() else {
            return Prov::Unknown;
        };
        let [update] = backedges.as_slice() else {
            return Prov::Unknown;
        };

        // The back-edge update must be `counter ± 1` (unit step).
        let Some(step) = affine_unit_step(func_body, counter, *update) else {
            return Prov::Unknown;
        };

        // No exit that can shorten the trip: any `break`/`continue`
        // resolving to this loop, and any `return`/`abort`, at any depth.
        // The guard `If`'s own exit arm is the loop condition, not an
        // early exit.
        if has_trip_shortening_exit(body, label, guard, &[]) {
            return Prov::Unknown;
        }

        match (op, step) {
            // `while i < bound`, i: 0 → bound, +1 per step.
            (BinaryOp::Lt, 1) => {
                if !is_const_int(func_body, *entry, 0) {
                    return Prov::Unknown;
                }
                let bound_prov = self.prov_of(inst, bound);
                Prov::derived("sub", vec![bound_prov, Prov::Const])
            }
            // `while i > 0`, i descending by 1: trip ≡ entry value.
            (BinaryOp::Gt, -1) => {
                if !is_const_int(func_body, bound, 0) {
                    return Prov::Unknown;
                }
                let entry_prov = self.prov_of(inst, *entry);
                Prov::derived("sub", vec![entry_prov, Prov::Const])
            }
            _ => Prov::Unknown,
        }
    }

    // ------------------------------------------------------------------
    // Cell-based (llbc-lowered) while guards
    // ------------------------------------------------------------------
    //
    // `while cond { body }` lowers to `LoopKind::Loop` whose body opens
    // with frame-cell traffic (`Read`/`Store` of the guard temporaries)
    // and a `Match`/`If` whose one arm `break`s. The comparison operands
    // are themselves `Read`s of cells, resolved through the prefix
    // stores. Recognized only when the induction variable is a cell
    // stored exactly once per iteration as `cell ± 1`, the bound is
    // loop-invariant, and every path to the back edge passes the update
    // store — the same shape ac-resource's `loopbound` proves for cost
    // analysis, re-derived here for trip provenance.

    /// Scan the body prefix for the llbc guard lowering and return the
    /// recognized site, if any.
    fn cell_guard_site(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        label: Option<Label>,
        body: &Block,
    ) -> Option<CellGuardSite> {
        let mut stores: HashMap<PlaceKey, ValueId> = HashMap::new();
        for (index, instr) in body.instrs.iter().enumerate() {
            match &instr.kind {
                InstrKind::Phi { .. }
                | InstrKind::Const { .. }
                | InstrKind::Unary { .. }
                | InstrKind::Binary { .. }
                | InstrKind::Cast { .. }
                | InstrKind::Aggregate { .. }
                | InstrKind::Project { .. }
                | InstrKind::Read { .. }
                | InstrKind::Ref { .. }
                | InstrKind::Drop { .. } => {}
                InstrKind::Store { place, value } => {
                    let key = self.resolve_place(&PlaceKey::of(inst, place));
                    stores.insert(key, *value);
                }
                InstrKind::Match { scrutinee, arms } => {
                    return self
                        .match_guard_site(inst, fid, label, &stores, index, *scrutinee, arms);
                }
                InstrKind::If {
                    cond,
                    then_block,
                    else_block,
                } => {
                    return self.if_guard_site(
                        inst,
                        fid,
                        label,
                        &stores,
                        index,
                        *cond,
                        then_block,
                        else_block.as_ref(),
                    );
                }
                // Calls, opaque ops, jumps, nested loops before the
                // guard: not the recognized lowering.
                _ => return None,
            }
        }
        None
    }

    /// `Match` guard site: exactly one arm starts with `break`, the
    /// scrutinee chases to an ordering comparison, and the break arm's
    /// literal pattern fixes the polarity.
    #[allow(clippy::too_many_arguments)]
    fn match_guard_site(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        label: Option<Label>,
        stores: &HashMap<PlaceKey, ValueId>,
        index: usize,
        scrutinee: ValueId,
        arms: &[MatchArm],
    ) -> Option<CellGuardSite> {
        let mut break_idx = None;
        let mut continue_arms = Vec::new();
        for (i, arm) in arms.iter().enumerate() {
            if arm_starts_with_break(&arm.body, label) {
                if break_idx.is_some() {
                    return None;
                }
                break_idx = Some(i);
            } else {
                continue_arms.push(i);
            }
        }
        let break_idx = break_idx?;
        if continue_arms.is_empty() {
            return None;
        }
        // The break arm's pattern names the scrutinee value that exits:
        // `false` → break on false → continue on true (positive).
        let positive = match break_pattern(&arms[break_idx]) {
            Some(ConstValue::Bool(false)) => true,
            Some(ConstValue::Bool(true)) => false,
            _ => return None,
        };
        let func_body = &self.program.functions[fid.0 as usize].body;
        let (op, lhs, rhs) = self.chase_guard_cmp(inst, func_body, stores, scrutinee, 0)?;
        let op = if positive { op } else { negate_cmp(op) };
        Some(CellGuardSite {
            op,
            lhs,
            rhs,
            stores: stores.clone(),
            index,
            arms: CellGuardArms::Match(continue_arms),
        })
    }

    /// `If` guard site: one arm starts with `break`; the condition
    /// chases to an ordering comparison.
    #[allow(clippy::too_many_arguments)]
    fn if_guard_site(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        label: Option<Label>,
        stores: &HashMap<PlaceKey, ValueId>,
        index: usize,
        cond: ValueId,
        then_block: &Block,
        else_block: Option<&Block>,
    ) -> Option<CellGuardSite> {
        let then_break = arm_starts_with_break(then_block, label);
        let else_break = else_block.is_some_and(|b| arm_starts_with_break(b, label));
        let positive = match (then_break, else_break) {
            // Break on true → continue on false.
            (true, false) => false,
            // Break on false / missing else → continue on true.
            (false, true) => true,
            _ => return None,
        };
        let func_body = &self.program.functions[fid.0 as usize].body;
        let (op, lhs, rhs) = self.chase_guard_cmp(inst, func_body, stores, cond, 0)?;
        let op = if positive { op } else { negate_cmp(op) };
        Some(CellGuardSite {
            op,
            lhs,
            rhs,
            stores: stores.clone(),
            index,
            arms: CellGuardArms::If {
                continue_then: positive,
            },
        })
    }

    /// Chase a guard value through prefix stores to an integer ordering
    /// comparison (`Read` → stored value → …).
    fn chase_guard_cmp(
        &self,
        inst: u32,
        func_body: &Block,
        stores: &HashMap<PlaceKey, ValueId>,
        value: ValueId,
        depth: u32,
    ) -> Option<(BinaryOp, ValueId, ValueId)> {
        const MAX_CHASE: u32 = 32;
        if depth >= MAX_CHASE {
            return None;
        }
        let prod = find_producer(func_body, value)?;
        match &prod.kind {
            InstrKind::Read { place } => {
                let key = self.resolve_place(&PlaceKey::of(inst, place));
                if key
                    .projections
                    .iter()
                    .any(|p| matches!(p, Projection::Deref))
                {
                    return None;
                }
                let src = *stores.get(&key)?;
                self.chase_guard_cmp(inst, func_body, stores, src, depth + 1)
            }
            InstrKind::Project { base, .. } => {
                self.chase_guard_cmp(inst, func_body, stores, *base, depth + 1)
            }
            InstrKind::Binary {
                op,
                lhs,
                rhs,
                semantics,
            } if is_ordering(*op) && is_int_semantics(semantics) => Some((*op, *lhs, *rhs)),
            _ => None,
        }
    }

    /// Resolve a guard operand to either a memory cell or an SSA value
    /// that is safe to use for provenance (defined outside the loop
    /// body, or a constant).
    fn cell_operand_origin(
        &self,
        inst: u32,
        func_body: &Block,
        stores: &HashMap<PlaceKey, ValueId>,
        body_values: &HashSet<ValueId>,
        value: ValueId,
        depth: u32,
    ) -> Option<CellOperand> {
        const MAX_CHASE: u32 = 24;
        if depth >= MAX_CHASE {
            return None;
        }
        let prod = find_producer(func_body, value)?;
        match &prod.kind {
            InstrKind::Read { place } => {
                let key = self.resolve_place(&PlaceKey::of(inst, place));
                if key
                    .projections
                    .iter()
                    .any(|p| matches!(p, Projection::Deref))
                {
                    return None;
                }
                if let Some(&src) = stores.get(&key) {
                    return self.cell_operand_origin(
                        inst,
                        func_body,
                        stores,
                        body_values,
                        src,
                        depth + 1,
                    );
                }
                // A field-projection into a prefix-stored cell observes
                // part of a stored aggregate — not a plain variable.
                if prefix_in_stores(stores, &key) {
                    return None;
                }
                Some(CellOperand::Cell(key))
            }
            InstrKind::Project { base, .. } => {
                self.cell_operand_origin(inst, func_body, stores, body_values, *base, depth + 1)
            }
            _ => {
                // Body-defined values may depend on the induction
                // variable; only constants and pre-loop values qualify.
                if body_values.contains(&value) && !matches!(prod.kind, InstrKind::Const { .. }) {
                    return None;
                }
                Some(CellOperand::Value(value))
            }
        }
    }

    /// Trip provenance for a recognized cell-based guard.
    fn cell_guard_trip(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        label: Option<Label>,
        body: &Block,
        site: &CellGuardSite,
    ) -> Prov {
        let func_body = &self.program.functions[fid.0 as usize].body;
        let body_values = produced_values(body);

        let Some(lo) =
            self.cell_operand_origin(inst, func_body, &site.stores, &body_values, site.lhs, 0)
        else {
            return Prov::Unknown;
        };
        let Some(ro) =
            self.cell_operand_origin(inst, func_body, &site.stores, &body_values, site.rhs, 0)
        else {
            return Prov::Unknown;
        };

        // Cells written anywhere in the body (resolved through `Deref`).
        let mut written = HashSet::new();
        let mut bad_write = false;
        self.collect_written_stores(inst, body, &mut written, &mut bad_write);
        if bad_write {
            return Prov::Unknown;
        }
        let hits_written = |key: &PlaceKey| written.iter().any(|w| keys_alias(w, key));

        // Exactly one operand must be a *written* cell — the induction
        // variable. The other is the bound.
        let (ind_key, bound, flipped) = match (&lo, &ro) {
            (CellOperand::Cell(c), CellOperand::Cell(b)) => {
                match (hits_written(c), hits_written(b)) {
                    (true, false) => (c.clone(), ro.clone(), false),
                    (false, true) => (b.clone(), lo.clone(), true),
                    _ => return Prov::Unknown,
                }
            }
            (CellOperand::Cell(c), _) if hits_written(c) => (c.clone(), ro.clone(), false),
            (_, CellOperand::Cell(c)) if hits_written(c) => (c.clone(), lo.clone(), true),
            _ => return Prov::Unknown,
        };
        let op = if flipped { swap_cmp(site.op) } else { site.op };

        // The induction cell must be stored exactly once in the whole
        // body (a store inside a nested loop runs a variable number of
        // times per outer iteration).
        let mut ind_stores = Vec::new();
        let mut ind_bad = false;
        let mut seen = site.stores.clone();
        self.collect_ind_stores(
            inst,
            body,
            &mut seen,
            &ind_key,
            &mut ind_stores,
            false,
            &mut ind_bad,
        );
        let [(region, store_value, false)] = ind_stores.as_slice() else {
            return Prov::Unknown;
        };
        if ind_bad {
            return Prov::Unknown;
        }

        // The stored value must be `ind ← ind ± step` with a constant
        // step (through spills and `*_with_overflow` tuples).
        let Some(step) = self.update_step(inst, func_body, region, *store_value, &ind_key, 0)
        else {
            return Prov::Unknown;
        };

        // Every path to the back edge must pass the induction store.
        if self.cell_bypass_exists(inst, label, body, site, &ind_key) {
            return Prov::Unknown;
        }

        // No call may write the induction or bound cells through `&mut`.
        let mut sensitive = vec![ind_key.clone()];
        if let CellOperand::Cell(k) = &bound {
            sensitive.push(k.clone());
        }
        if self.body_calls_alias(inst, fid, func_body, body, &sensitive) {
            return Prov::Unknown;
        }

        // Initial value: the cell's most recent pre-loop store.
        let entry = self
            .state(inst)
            .stores
            .iter()
            .rev()
            .find(|(_, k, _)| *k == ind_key)
            .map(|(_, _, v)| *v);

        match (op, step) {
            // `while i < bound`, i: 0 → bound, +1 per step.
            (BinaryOp::Lt, 1) => {
                let Some(entry) = entry else {
                    return Prov::Unknown;
                };
                if const_int_value(func_body, entry) != Some(0) {
                    return Prov::Unknown;
                }
                let bound_prov = self.bound_prov(inst, func_body, &bound);
                Prov::derived("sub", vec![bound_prov, Prov::Const])
            }
            // `while i > 0`, i descending by 1: trip ≡ entry value.
            (BinaryOp::Gt, -1) => {
                if !self.operand_is_const_zero(inst, func_body, &bound) {
                    return Prov::Unknown;
                }
                let Some(entry) = entry else {
                    return Prov::Unknown;
                };
                let entry_prov = self.prov_of(inst, entry);
                Prov::derived("sub", vec![entry_prov, Prov::Const])
            }
            _ => Prov::Unknown,
        }
    }

    /// Provenance of a cell-guard bound operand.
    fn bound_prov(&self, inst: u32, func_body: &Block, bound: &CellOperand) -> Prov {
        match bound {
            CellOperand::Cell(key) => self.place_prov(key),
            CellOperand::Value(v) => {
                if matches!(
                    find_producer(func_body, *v).map(|i| &i.kind),
                    Some(InstrKind::Const { .. })
                ) {
                    Prov::Const
                } else {
                    self.prov_of(inst, *v)
                }
            }
        }
    }

    /// Whether a bound operand is the integer literal `0`.
    fn operand_is_const_zero(&self, inst: u32, func_body: &Block, bound: &CellOperand) -> bool {
        match bound {
            CellOperand::Value(v) => const_int_value(func_body, *v) == Some(0),
            CellOperand::Cell(key) => {
                self.state(inst)
                    .stores
                    .iter()
                    .rev()
                    .find(|(_, k, _)| *k == *key)
                    .and_then(|(_, _, v)| const_int_value(func_body, *v))
                    == Some(0)
            }
        }
    }

    /// Collect every `PlaceKey` stored anywhere in `body` (recursive).
    /// `bad_write` is set when a store through an unresolvable `Deref`
    /// makes coverage unprovable.
    fn collect_written_stores(
        &self,
        inst: u32,
        block: &Block,
        written: &mut HashSet<PlaceKey>,
        bad_write: &mut bool,
    ) {
        for instr in &block.instrs {
            match &instr.kind {
                InstrKind::Store { place, .. } => {
                    let key = self.resolve_place(&PlaceKey::of(inst, place));
                    if key
                        .projections
                        .iter()
                        .any(|p| matches!(p, Projection::Deref))
                    {
                        *bad_write = true;
                    } else {
                        written.insert(key);
                    }
                }
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    self.collect_written_stores(inst, then_block, written, bad_write);
                    if let Some(b) = else_block {
                        self.collect_written_stores(inst, b, written, bad_write);
                    }
                }
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        self.collect_written_stores(inst, &arm.body, written, bad_write);
                    }
                }
                InstrKind::Loop { body, .. } => {
                    self.collect_written_stores(inst, body, written, bad_write);
                }
                _ => {}
            }
        }
    }

    /// Collect stores to the induction key over `block`, tracking the
    /// visible store map (`seen`) for spill chasing. Mirrors
    /// ac-resource's `collect_stores`: branches merge conservatively by
    /// dropping keys any arm overwrote.
    #[allow(clippy::too_many_arguments)]
    fn collect_ind_stores(
        &self,
        inst: u32,
        block: &Block,
        seen: &mut HashMap<PlaceKey, ValueId>,
        ind_key: &PlaceKey,
        out: &mut Vec<(HashMap<PlaceKey, ValueId>, ValueId, bool)>,
        nested: bool,
        bad: &mut bool,
    ) {
        for instr in &block.instrs {
            match &instr.kind {
                InstrKind::Store { place, value } => {
                    let key = self.resolve_place(&PlaceKey::of(inst, place));
                    if key
                        .projections
                        .iter()
                        .any(|p| matches!(p, Projection::Deref))
                    {
                        if keys_alias(&key, ind_key) {
                            *bad = true;
                        }
                    } else {
                        if keys_alias(&key, ind_key) {
                            out.push((seen.clone(), *value, nested));
                        }
                        seen.insert(key, *value);
                    }
                }
                InstrKind::Drop { place } => {
                    let key = self.resolve_place(&PlaceKey::of(inst, place));
                    if keys_alias(&key, ind_key) {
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
                    self.collect_ind_stores(
                        inst,
                        then_block,
                        &mut then_seen,
                        ind_key,
                        out,
                        nested,
                        bad,
                    );
                    let mut else_seen = seen.clone();
                    if let Some(b) = else_block {
                        self.collect_ind_stores(inst, b, &mut else_seen, ind_key, out, nested, bad);
                    }
                    merge_seen_maps(seen, &[then_seen], Some(&else_seen));
                }
                InstrKind::Match { arms, .. } => {
                    let mut arm_seens = Vec::with_capacity(arms.len());
                    for arm in arms {
                        let mut s = seen.clone();
                        self.collect_ind_stores(inst, &arm.body, &mut s, ind_key, out, nested, bad);
                        arm_seens.push(s);
                    }
                    merge_seen_maps(seen, &arm_seens, None);
                }
                InstrKind::Loop { body: inner, .. } => {
                    let mut inner_seen = seen.clone();
                    self.collect_ind_stores(inst, inner, &mut inner_seen, ind_key, out, true, bad);
                }
                _ => {}
            }
        }
    }

    /// Analyze a stored value as `ind ← ind ± step`, returning the
    /// signed constant step. Handles direct `Binary` updates, spills
    /// through `Read`/`Store`, and `*_with_overflow` tuples (only
    /// element `.0` carries the wrapped result).
    fn update_step(
        &self,
        inst: u32,
        func_body: &Block,
        region: &HashMap<PlaceKey, ValueId>,
        value: ValueId,
        ind_key: &PlaceKey,
        depth: u32,
    ) -> Option<i128> {
        const MAX: u32 = 24;
        if depth >= MAX {
            return None;
        }
        let prod = find_producer(func_body, value)?;
        match &prod.kind {
            InstrKind::Read { place } => {
                let key = self.resolve_place(&PlaceKey::of(inst, place));
                if key
                    .projections
                    .iter()
                    .any(|p| matches!(p, Projection::Deref))
                {
                    return None;
                }
                if let Some(&src) = region.get(&key) {
                    return self.update_step(inst, func_body, region, src, ind_key, depth + 1);
                }
                // `Read {tuple_cell.Field(0)}` of a stored
                // `*_with_overflow` result.
                if let Some((prefix, field)) = split_trailing_field(&key) {
                    if field == 0 {
                        if let Some(&src) = region.get(&prefix) {
                            return self.with_overflow_step(
                                inst,
                                func_body,
                                region,
                                src,
                                ind_key,
                                depth + 1,
                            );
                        }
                    }
                }
                None
            }
            InstrKind::Binary {
                op: BinaryOp::Add,
                lhs,
                rhs,
                ..
            } => self
                .try_update_operands(inst, func_body, region, *lhs, *rhs, false, ind_key, depth)
                .or_else(|| {
                    self.try_update_operands(
                        inst, func_body, region, *rhs, *lhs, false, ind_key, depth,
                    )
                }),
            InstrKind::Binary {
                op: BinaryOp::Sub,
                lhs,
                rhs,
                ..
            } => {
                self.try_update_operands(inst, func_body, region, *lhs, *rhs, true, ind_key, depth)
            }
            InstrKind::Opaque { op } => {
                let call = op.call.as_ref()?;
                let CallTarget::External { path, .. } = &call.target else {
                    return None;
                };
                if !is_with_overflow_path(path) {
                    return None;
                }
                self.overflow_update_step(inst, func_body, region, path, &call.args, ind_key, depth)
            }
            InstrKind::Cast { operand, .. } => {
                self.update_step(inst, func_body, region, *operand, ind_key, depth + 1)
            }
            _ => None,
        }
    }

    /// `add/sub_with_overflow(a, b)` as an induction update.
    #[allow(clippy::too_many_arguments)]
    fn overflow_update_step(
        &self,
        inst: u32,
        func_body: &Block,
        region: &HashMap<PlaceKey, ValueId>,
        path: &str,
        args: &[ValueId],
        ind_key: &PlaceKey,
        depth: u32,
    ) -> Option<i128> {
        let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else {
            return None;
        };
        if path.ends_with("add_with_overflow") {
            self.try_update_operands(inst, func_body, region, a, b, false, ind_key, depth)
                .or_else(|| {
                    self.try_update_operands(inst, func_body, region, b, a, false, ind_key, depth)
                })
        } else if path.ends_with("sub_with_overflow") {
            self.try_update_operands(inst, func_body, region, a, b, true, ind_key, depth)
        } else {
            None
        }
    }

    /// `with_overflow` tuple element `.0` update.
    fn with_overflow_step(
        &self,
        inst: u32,
        func_body: &Block,
        region: &HashMap<PlaceKey, ValueId>,
        src: ValueId,
        ind_key: &PlaceKey,
        depth: u32,
    ) -> Option<i128> {
        let prod = find_producer(func_body, src)?;
        let InstrKind::Opaque { op } = &prod.kind else {
            return None;
        };
        let call = op.call.as_ref()?;
        let CallTarget::External { path, .. } = &call.target else {
            return None;
        };
        if !is_with_overflow_path(path) {
            return None;
        }
        self.overflow_update_step(inst, func_body, region, path, &call.args, ind_key, depth)
    }

    /// `ind_v ← ind ± step_v`: `ind_v` must resolve to the induction
    /// cell, `step_v` to a constant. `negate` marks `i ← i - step`.
    #[allow(clippy::too_many_arguments)]
    fn try_update_operands(
        &self,
        inst: u32,
        func_body: &Block,
        region: &HashMap<PlaceKey, ValueId>,
        ind_v: ValueId,
        step_v: ValueId,
        negate: bool,
        ind_key: &PlaceKey,
        depth: u32,
    ) -> Option<i128> {
        let origin = self.region_operand_origin(inst, func_body, region, ind_v, depth)?;
        let CellOperand::Cell(k) = origin else {
            return None;
        };
        if !keys_alias(&k, ind_key) {
            return None;
        }
        let step_vid = self.chase_region_value(inst, func_body, region, step_v, depth + 1)?;
        let step = const_int_value(func_body, step_vid)?;
        Some(if negate { -step } else { step })
    }

    /// Resolve a value through region stores to either a cell or the
    /// final non-`Read` producer.
    fn region_operand_origin(
        &self,
        inst: u32,
        func_body: &Block,
        region: &HashMap<PlaceKey, ValueId>,
        value: ValueId,
        depth: u32,
    ) -> Option<CellOperand> {
        const MAX: u32 = 24;
        if depth >= MAX {
            return None;
        }
        let prod = find_producer(func_body, value)?;
        match &prod.kind {
            InstrKind::Read { place } => {
                let key = self.resolve_place(&PlaceKey::of(inst, place));
                if key
                    .projections
                    .iter()
                    .any(|p| matches!(p, Projection::Deref))
                {
                    return None;
                }
                if let Some(&src) = region.get(&key) {
                    return self.region_operand_origin(inst, func_body, region, src, depth + 1);
                }
                Some(CellOperand::Cell(key))
            }
            InstrKind::Project { base, .. } => {
                self.region_operand_origin(inst, func_body, region, *base, depth + 1)
            }
            _ => Some(CellOperand::Value(value)),
        }
    }

    /// Chase a value through region stores to the final non-`Read`
    /// producer (spill resolution for constants).
    fn chase_region_value(
        &self,
        inst: u32,
        func_body: &Block,
        region: &HashMap<PlaceKey, ValueId>,
        value: ValueId,
        depth: u32,
    ) -> Option<ValueId> {
        const MAX: u32 = 24;
        if depth >= MAX {
            return None;
        }
        let prod = find_producer(func_body, value)?;
        if let InstrKind::Read { place } = &prod.kind {
            let key = self.resolve_place(&PlaceKey::of(inst, place));
            if let Some(&src) = region.get(&key) {
                return self.chase_region_value(inst, func_body, region, src, depth + 1);
            }
        }
        Some(value)
    }

    /// Whether every path through the loop's continue region executes
    /// the induction store before reaching the back edge.
    fn cell_bypass_exists(
        &self,
        inst: u32,
        label: Option<Label>,
        body: &Block,
        site: &CellGuardSite,
        ind_key: &PlaceKey,
    ) -> bool {
        let tail = &body.instrs[site.index + 1..];
        let mut regions: Vec<&[Instr]> = Vec::new();
        match &site.arms {
            CellGuardArms::Match(indices) => {
                let InstrKind::Match { arms, .. } = &body.instrs[site.index].kind else {
                    return true;
                };
                for &i in indices {
                    regions.push(&arms[i].body.instrs);
                }
            }
            CellGuardArms::If { continue_then } => {
                let InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } = &body.instrs[site.index].kind
                else {
                    return true;
                };
                if *continue_then {
                    regions.push(&then_block.instrs);
                } else if let Some(b) = else_block {
                    regions.push(&b.instrs);
                } else {
                    // No else: the continue path is the fall-through.
                    regions.push(&[]);
                }
            }
        }
        for region in regions {
            let s = self.scan_bypass(inst, region, ind_key, label, true, 0);
            if s.bypass {
                return true;
            }
            if s.end_open {
                // Uncovered path continues into the body tail.
                let t = self.scan_bypass(inst, tail, ind_key, label, true, 0);
                if t.bypass || t.end_open {
                    return true;
                }
            }
        }
        false
    }

    /// Scan `instrs` for a path reaching our loop's back edge without an
    /// induction-cell store. `is_ours` tracks whether the innermost
    /// enclosing loop is *our* loop; recursing into a nested `Loop`
    /// clears it. `end_open` reports uncovered paths reaching the block
    /// end.
    fn scan_bypass(
        &self,
        inst: u32,
        instrs: &[Instr],
        ind_key: &PlaceKey,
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
        let mut alive = true;
        for instr in instrs {
            if !alive {
                break;
            }
            match &instr.kind {
                InstrKind::Store { place, .. } => {
                    if self.store_hits_key(inst, place, ind_key) {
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
                | InstrKind::Phi { .. }
                | InstrKind::Call { .. }
                | InstrKind::Opaque { .. } => {}
                // Break/return/abort leave the loop or the function —
                // the path cannot reach our back edge.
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
                    let t = self.scan_bypass(
                        inst,
                        &then_block.instrs,
                        ind_key,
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
                            self.scan_bypass(
                                inst,
                                &b.instrs,
                                ind_key,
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
                        let s = self.scan_bypass(
                            inst,
                            &arm.body.instrs,
                            ind_key,
                            our_label,
                            is_ours,
                            depth + 1,
                        );
                        out.bypass |= s.bypass;
                        any_open |= s.end_open;
                    }
                    alive = any_open;
                }
                InstrKind::Loop { body: inner, .. } => {
                    // A nested loop: unlabeled jumps bind to it, so
                    // `is_ours` becomes false inside.
                    let s =
                        self.scan_bypass(inst, &inner.instrs, ind_key, our_label, false, depth + 1);
                    out.bypass |= s.bypass;
                    // `alive` unchanged: after the inner loop the outer
                    // path continues.
                }
            }
        }
        if alive {
            out.end_open = true;
        }
        out
    }

    /// Whether `place`'s store may hit the induction key.
    fn store_hits_key(&self, inst: u32, place: &Place, ind_key: &PlaceKey) -> bool {
        let key = self.resolve_place(&PlaceKey::of(inst, place));
        keys_alias(&key, ind_key)
    }

    /// Whether any call/opaque in `body` may write a sensitive cell
    /// through a `&mut`/`&` argument. Reference-typed arguments are
    /// chased through `Ref`/`Aggregate`/`Project` producers; anything
    /// unresolvable rejects the site.
    fn body_calls_alias(
        &self,
        inst: u32,
        fid: ac_frontend::FunctionId,
        func_body: &Block,
        block: &Block,
        sensitive: &[PlaceKey],
    ) -> bool {
        for instr in &block.instrs {
            let args: &[ValueId] = match &instr.kind {
                InstrKind::Call { args, .. } => args,
                InstrKind::Opaque { op } => op.call.as_ref().map_or(&[][..], |c| c.args.as_slice()),
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    if self.body_calls_alias(inst, fid, func_body, then_block, sensitive) {
                        return true;
                    }
                    if let Some(b) = else_block {
                        if self.body_calls_alias(inst, fid, func_body, b, sensitive) {
                            return true;
                        }
                    }
                    continue;
                }
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        if self.body_calls_alias(inst, fid, func_body, &arm.body, sensitive) {
                            return true;
                        }
                    }
                    continue;
                }
                InstrKind::Loop { body: inner, .. } => {
                    if self.body_calls_alias(inst, fid, func_body, inner, sensitive) {
                        return true;
                    }
                    continue;
                }
                _ => continue,
            };
            for &arg in args {
                if self.arg_may_alias(inst, func_body, fid, arg, sensitive, 0) {
                    return true;
                }
            }
        }
        false
    }

    /// Whether `value` (used as a call argument) may refer to a
    /// sensitive cell. Non-reference values cannot write memory.
    fn arg_may_alias(
        &self,
        inst: u32,
        func_body: &Block,
        fid: ac_frontend::FunctionId,
        value: ValueId,
        sensitive: &[PlaceKey],
        depth: u32,
    ) -> bool {
        const MAX: u32 = 24;
        if depth >= MAX {
            return true; // unresolvable → conservative
        }
        let ty = self
            .function(fid)
            .values
            .get(value.0 as usize)
            .map(|v| &v.ty);
        let is_ref = ty.is_some_and(|t| ref_pointee(t).is_some());
        let Some(prod) = find_producer(func_body, value) else {
            return is_ref; // unknown producer of ref type → conservative
        };
        match &prod.kind {
            InstrKind::Ref { place } => {
                let key = self.resolve_place(&PlaceKey::of(inst, place));
                if key
                    .projections
                    .iter()
                    .any(|p| matches!(p, Projection::Deref))
                {
                    return true;
                }
                sensitive.iter().any(|s| keys_alias(s, &key))
            }
            InstrKind::Aggregate { fields, .. } => fields
                .iter()
                .any(|f| self.arg_may_alias(inst, func_body, fid, *f, sensitive, depth + 1)),
            InstrKind::Project { base, .. } => {
                self.arg_may_alias(inst, func_body, fid, *base, sensitive, depth + 1)
            }
            InstrKind::Cast { operand, .. } => {
                self.arg_may_alias(inst, func_body, fid, *operand, sensitive, depth + 1)
            }
            _ => is_ref, // ref-typed value of unknown provenance → conservative
        }
    }

    /// Detect `for x in a..b` trip provenance from `into_iter` on a `Range`
    /// aggregate whose span lies inside the loop's span.
    fn detect_range_trip(&self, inst: u32, loop_span: SourceSpan) -> (Prov, Option<AffineExpr>) {
        let state = self.state(inst);
        let mut found: Option<&(u32, SourceSpan, Prov, Prov, Option<AffineExpr>)> = None;
        for entry in &state.range_iters {
            let (_, span, _, _, _) = entry;
            if span.file == loop_span.file
                && (span.start.line, span.start.column)
                    >= (loop_span.start.line, loop_span.start.column)
                && (span.end.line, span.end.column) <= (loop_span.end.line, loop_span.end.column)
            {
                found = Some(entry);
            }
        }
        match found {
            Some((_, _, start, end, affine)) => (
                Prov::derived("sub", vec![end.clone(), start.clone()]),
                affine.clone(),
            ),
            None => (Prov::Unknown, None),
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
            InstrKind::Const { value, .. } => {
                self.set_prov(inst, instr, Prov::Const);
                if let (Some(produced), ConstValue::Int { value, .. }) = (instr.produces, value) {
                    self.record_affine(inst, produced, value.as_i128().map(AffineExpr::constant));
                }
                None
            }
            InstrKind::Unary { op, operand, .. } => {
                let p = self.prov_of(inst, *operand);
                self.set_prov(inst, instr, Prov::derived(format!("unary:{op:?}"), vec![p]));
                if let Some(produced) = instr.produces {
                    let affine = self.unary_affine(inst, *op, *operand);
                    self.record_affine(inst, produced, affine);
                }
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
                if let Some(produced) = instr.produces {
                    let affine = self.binary_affine(inst, *op, *lhs, *rhs);
                    self.record_affine(inst, produced, affine);
                }
                None
            }
            InstrKind::Cast { operand, .. } => {
                let p = self.prov_of(inst, *operand);
                self.set_prov(inst, instr, Prov::derived("cast", vec![p]));
                if let Some(produced) = instr.produces {
                    self.record_affine(inst, produced, self.value_affine(inst, *operand));
                }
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
                    self.record_aggregate_extra(inst, produced, kind, fields, provs, instr.span);
                }
                None
            }
            InstrKind::Project { base, projection } => {
                let p = self.project_prov(inst, *base, projection);
                self.set_prov(inst, instr, p);
                if let (Some(produced), Projection::Field(i)) = (instr.produces, projection) {
                    self.propagate_field_extra(inst, *base, *i, produced);
                }
                None
            }
            InstrKind::Read { place } => {
                self.lower_read(inst, instr, place);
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
                self.record_store(&key, prov, extra);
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

    /// Affine form of a value: its recorded extra, or a single-event
    /// leaf when the provenance is a bare consume event.
    fn value_affine(&self, inst: u32, value: ValueId) -> Option<AffineExpr> {
        let state = self.state(inst);
        if let Some(a) = state.extras.get(&value).and_then(|e| e.affine.clone()) {
            return Some(a);
        }
        match state.values.get(&value) {
            Some(Prov::Input { event }) => Some(AffineExpr {
                constant: 0,
                terms: BTreeMap::from([(*event, 1)]),
            }),
            _ => None,
        }
    }

    /// Lower a `Read`: resolve the place, inherit its recorded
    /// provenance/extras onto the produced value.
    fn lower_read(&mut self, inst: u32, instr: &Instr, place: &Place) {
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
    }

    /// Record an aggregate's extras: per-field provenances, per-field
    /// extras (so `Project`/nested place reads recover `n - 1`-style
    /// affine forms), and — for `Range` literals — the bound pair plus
    /// the end value's affine form so adapter chains can recover the
    /// symbolic trip.
    fn record_aggregate_extra(
        &mut self,
        inst: u32,
        produced: ValueId,
        kind: &ac_frontend::AggregateKind,
        fields: &[ValueId],
        provs: Vec<Prov>,
        span: SourceSpan,
    ) {
        let iter_range = match kind {
            ac_frontend::AggregateKind::Adt { path, .. }
                if path == "core::ops::range::Range" && provs.len() >= 2 =>
            {
                Some((provs[0].clone(), provs[1].clone()))
            }
            _ => None,
        };
        let closure = match kind {
            ac_frontend::AggregateKind::Adt { path, .. } if path.ends_with("::Closure") => {
                Some((path.clone(), span))
            }
            _ => None,
        };
        let (closure_def, closure_span) =
            closure.map_or((None, None), |(def, span)| (Some(def), Some(span)));
        let field_extras = if fields.is_empty() {
            None
        } else {
            Some(
                fields
                    .iter()
                    .map(|f| self.state(inst).extras.get(f).cloned().map(Box::new))
                    .collect::<Vec<_>>(),
            )
        };
        let (iter_end_affine, iter_start_affine) = if iter_range.is_some() && fields.len() >= 2 {
            (
                self.value_affine(inst, fields[1]),
                self.value_affine(inst, fields[0]),
            )
        } else {
            (None, None)
        };
        self.state_mut(inst).extras.insert(
            produced,
            Extra {
                aggs: Some(provs),
                iter_range,
                iter_end_affine,
                iter_start_affine,
                field_extras,
                closure_def,
                closure_span,
                ..Extra::default()
            },
        );
    }

    /// Affine form of a unary op's result, when the operand's form is
    /// recoverable (`-x` only; `!x` is outside the affine fragment).
    fn unary_affine(&self, inst: u32, op: UnaryOp, operand: ValueId) -> Option<AffineExpr> {
        match op {
            UnaryOp::Neg => self
                .value_affine(inst, operand)
                .and_then(|e| affine_neg(&e)),
            UnaryOp::Not => None,
        }
    }

    /// Affine form of a binary op's result: `+`/`-` on any two recoverable
    /// operands, `*` only when one side is a pure constant.
    fn binary_affine(
        &self,
        inst: u32,
        op: BinaryOp,
        lhs: ValueId,
        rhs: ValueId,
    ) -> Option<AffineExpr> {
        let l = self.value_affine(inst, lhs);
        let r = self.value_affine(inst, rhs);
        match (l, r, op) {
            (Some(l), Some(r), BinaryOp::Add) => affine_add(&l, &r),
            (Some(l), Some(r), BinaryOp::Sub) => affine_sub(&l, &r),
            (Some(l), Some(r), BinaryOp::Mul) => {
                if l.terms.is_empty() {
                    affine_scale(&r, l.constant)
                } else if r.terms.is_empty() {
                    affine_scale(&l, r.constant)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Store a recovered affine form on a produced value's extras,
    /// preserving any other extra fields already recorded.
    fn record_affine(&mut self, inst: u32, produced: ValueId, affine: Option<AffineExpr>) {
        if let Some(a) = affine {
            self.state_mut(inst)
                .extras
                .entry(produced)
                .or_default()
                .affine = Some(a);
        }
    }

    /// Propagate a projected field's recorded extra to the produced
    /// value — captures inside closure shims and tuple arguments
    /// (`args.0`) keep their alias/affine/closure identity, not just the
    /// affine form (#371).
    fn propagate_field_extra(&mut self, inst: u32, base: ValueId, index: u32, produced: ValueId) {
        let field_extra = self
            .state(inst)
            .extras
            .get(&base)
            .and_then(|e| e.field_extras.as_ref())
            .and_then(|fs| fs.get(index as usize))
            .and_then(|fe| fe.as_ref().map(|b| b.as_ref().clone()));
        match field_extra {
            Some(fe) if fe != Extra::default() => {
                self.state_mut(inst).extras.insert(produced, fe);
            }
            _ => {
                let affine = self
                    .state(inst)
                    .extras
                    .get(&base)
                    .and_then(|e| e.field_extras.as_ref())
                    .and_then(|fs| fs.get(index as usize))
                    .and_then(|fe| fe.as_ref().and_then(|fe| fe.affine.clone()));
                self.record_affine(inst, produced, affine);
            }
        }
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
                if std::env::var_os("AC_DEBUG_CLOSURE").is_some() {
                    eprintln!(
                        "CLOSURE_INLINE {} -> {}",
                        self.function(fid).name,
                        self.function(*function).name
                    );
                }
                Some(self.inline_direct(inst, *function, instr, args))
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

    /// Inline a direct call: snapshot caller arg `(Prov, Extra)` pairs,
    /// bind them to the callee's params in a fresh instance, walk the
    /// body, and propagate the return provenance/extras. Shared by
    /// [`CallTarget::Direct`] and closure-shim dispatch (#371).
    fn inline_direct(
        &mut self,
        inst: u32,
        callee: ac_frontend::FunctionId,
        instr: &Instr,
        args: &[ValueId],
    ) -> TraceNode {
        if self.active.contains(&callee) || self.depth >= MAX_INLINE_DEPTH {
            return Self::opaque_node(
                instr.span,
                true,
                false,
                format!(
                    "ac-binding: recursive/deep call {}",
                    self.function(callee).name
                ),
            );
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
        let dbg_bind = std::env::var_os("AC_DEBUG_CLOSURE").is_some();
        for (index, param) in params.iter().enumerate() {
            let (prov, extra) = arg_data.get(index).cloned().unwrap_or_default();
            if dbg_bind {
                eprintln!(
                    "CLOSURE_BIND inst={callee_inst} {} param{index} def={:?} alias={}",
                    self.function(callee).name,
                    extra.closure_def,
                    extra.alias.is_some()
                );
            }
            let state = self.state_mut(callee_inst);
            state.values.insert(param.value, prov);
            if extra != Extra::default() {
                state.extras.insert(param.value, extra);
            }
        }
        self.active.push(callee);
        self.call_spans.push(instr.span);
        self.depth += 1;
        let out = self.walk_block(callee_inst, callee, &body.instrs);
        self.depth -= 1;
        self.active.pop();
        self.call_spans.pop();

        let ret = self.returns.remove(&callee_inst).unwrap_or(Prov::Const);
        // Return-value extras: the extras of the *returned* SSA
        // value (aggregate field provenances, aliases), not an
        // arbitrary entry of the callee's extras map.
        let ret_extra = self
            .return_vals
            .remove(&callee_inst)
            .and_then(|v| self.state(callee_inst).extras.get(&v).cloned())
            .unwrap_or_default();
        if let Some(p) = instr.produces {
            let state = self.state_mut(inst);
            state.values.insert(p, ret);
            if ret_extra != Extra::default() {
                state.extras.insert(p, ret_extra);
            }
        }
        seq_or_single(out.nodes)
    }

    /// `Fn`/`FnMut`/`FnOnce` trait-method suffix for `core::ops::function::*`
    /// call paths, `None` for anything else.
    fn closure_call_method(path: &str) -> Option<&'static str> {
        if !path.contains("ops::function::") {
            return None;
        }
        let mut segs = path.rsplit("::");
        let (method, trait_) = (segs.next()?, segs.next()?);
        match (trait_, method) {
            ("Fn", "call") => Some("call"),
            ("FnMut", "call_mut") => Some("call_mut"),
            ("FnOnce", "call_once") => Some("call_once"),
            _ => None,
        }
    }

    /// Devirtualize `Fn*::call*` receivers whose closure identity is
    /// known: resolve `<parent>::Closure` → the lowering-emitted
    /// `<parent>::{call,call_mut,call_once}` shim and inline it like a
    /// direct call, so the closure body's reads/writes bind at the call
    /// site even inside generic callees (#371). Returns `None` — keeping
    /// the opaque treatment — when the identity or shim is missing.
    fn try_closure_dispatch(
        &mut self,
        inst: u32,
        instr: &Instr,
        path: &str,
        args: &[ValueId],
    ) -> Option<TraceNode> {
        let method = Self::closure_call_method(path)?;
        let debug = std::env::var_os("AC_DEBUG_CLOSURE").is_some();
        let recv = *args.first()?;
        let mut extra = if let Some(e) = self.state(inst).extras.get(&recv) {
            e.clone()
        } else {
            if debug {
                eprintln!("CLOSURE_FAIL {path} recv={recv:?}: no value extra");
            }
            return None;
        };
        let mut closure: Option<itersem::ClosureRef> = None;
        for hop in 0..4 {
            if let Some(d) = extra.closure_def.clone() {
                closure = Some((d, extra.closure_span));
                break;
            }
            let Some(alias) = extra.alias.clone() else {
                break;
            };
            let key = self.resolve_place(&alias);
            if let Some(e) = self.state(key.inst).place_extras.get(&key) {
                extra = e.clone();
            } else {
                if debug {
                    eprintln!(
                        "CLOSURE_FAIL inst={inst} {path} recv={recv:?}: hop{hop} alias->{key:?} no place_extra"
                    );
                }
                return None;
            }
        }
        let Some((def, closure_span)) = closure else {
            if debug {
                eprintln!("CLOSURE_FAIL {path} recv={recv:?}: no closure_def after chase");
            }
            return None;
        };
        let parent = def.strip_suffix("::Closure")?;
        let name = format!("{parent}::{method}");
        let indices: Vec<usize> = self
            .program
            .functions
            .iter()
            .enumerate()
            .filter(|(_, f)| f.name == name)
            .map(|(i, _)| i)
            .collect();
        let index = if indices.len() > 1 {
            // Same-named shims under one parent: the closure
            // expression's span picks the matching body (#384); fall
            // back to first-match when it cannot disambiguate.
            self.disambiguate_shim(&indices, closure_span)
                .unwrap_or(indices[0])
        } else {
            *indices.first()?
        };
        let callee = ac_frontend::FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        Some(self.inline_direct(inst, callee, instr, args))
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
        // `Fn*::call*` receivers with a known closure identity inline the
        // lowering-emitted shim — devirtualization for generic callees
        // (#371). Unresolved receivers fall through to contracts/opaque.
        if let Some(node) = self.try_closure_dispatch(inst, instr, path, args) {
            return Some(node);
        }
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
        // Iterator semantics (#382): `next` pulls and drain terminals on
        // chains with a recoverable [`IterSem`] are interpreted
        // compositionally before the contract table decides.
        match self.try_iter_sem_call(inst, instr, path, args, &arg_tys) {
            DrainOutcome::Handled(node) => return node,
            DrainOutcome::Defer => {}
        }
        // Closure-taking combinators (`unwrap_or_else`, `map_or`,
        // `and_modify`, `then_with`, …) are pure when every closure
        // argument proves pure (#371).
        match self.try_pure_closure_terminal(inst, instr, path, args, &arg_tys) {
            DrainOutcome::Handled(node) => return node,
            DrainOutcome::Defer => {}
        }
        let m = contract::classify(path, library, &arg_tys);

        let Some(m) = m else {
            if std::env::var_os("AC_DEBUG_OPAQUE").is_some() {
                eprintln!(
                    "OPAQUE_EXT {} fn={} args={arg_tys:?} @ {:?}",
                    path,
                    self.function(fid).name,
                    instr.span
                );
            }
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
                self.compose_iter_sem(inst, instr, args, arg_tys, path);
                None
            }
            ContractKind::StreamLock
            | ContractKind::BufferedAdapter
            | ContractKind::Flush
            | ContractKind::FmtPlumbing
            | ContractKind::RangeNext
            | ContractKind::IterAdapter => {
                self.set_prov(inst, instr, derived(&m.id));
                // `iter.map` is count-preserving: carry the source
                // range's `(start, end)` provenances to the produced
                // adapter so `iter.collect` can recover the trip (#300).
                // `skip_while`/`take_while` are data-dependent and do
                // not propagate.
                if m.id == "iter.map" {
                    if let (Some(&arg), Some(produced)) = (args.first(), instr.produces) {
                        let (iter_range, iter_end_affine, iter_start_affine) = {
                            let e = self.state(inst).extras.get(&arg);
                            (
                                e.and_then(|e| e.iter_range.clone()),
                                e.and_then(|e| e.iter_end_affine.clone()),
                                e.and_then(|e| e.iter_start_affine.clone()),
                            )
                        };
                        if let Some(iter_range) = iter_range {
                            self.state_mut(inst)
                                .extras
                                .entry(produced)
                                .or_default()
                                .iter_range = Some(iter_range);
                            self.state_mut(inst)
                                .extras
                                .entry(produced)
                                .or_default()
                                .iter_end_affine = iter_end_affine;
                            self.state_mut(inst)
                                .extras
                                .entry(produced)
                                .or_default()
                                .iter_start_affine = iter_start_affine;
                        }
                    }
                }
                self.compose_iter_sem(inst, instr, args, arg_tys, path);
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
                                    iter_range: None,
                                    iter_end_affine: None,
                                    iter_start_affine: None,
                                    affine: None,
                                    field_extras: None,
                                    closure_def: None,
                                    closure_span: None,
                                    iter_sem: None,
                                },
                            );
                        }
                    }
                }
                None
            }
            ContractKind::CheckedArith => self.apply_checked_arith(inst, instr, m, args),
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
                self.attach_base_iter_sem(inst, instr, args, m);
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
    fn record_store(&mut self, key: &PlaceKey, prov: Prov, extra: Extra) {
        let state = self.state_mut(key.inst);
        state.places.insert(key.clone(), prov);
        // Mirror `aggs`/`field_extras` recursively: each nested field
        // place gets the field value's own prov/extra so `Field(i)
        // .Field(j)…` reads recover affine forms, aliases, and closure
        // identity at any aggregate depth (a one-level mirror loses
        // extras inside `Option<Struct>`-style nesting, #371).
        Self::mirror_field_state(
            state,
            key,
            extra.aggs.as_ref(),
            extra.field_extras.as_ref(),
            0,
        );
        if extra == Extra::default() {
            state.place_extras.remove(key);
        } else {
            state.place_extras.insert(key.clone(), extra);
        }
        if std::env::var_os("AC_DEBUG_CLOSURE").is_some()
            && matches!(key.projections.last(), Some(Projection::Field(3)))
        {
            eprintln!(
                "XS_WRITE inst={} def={:?} key={key:?}",
                key.inst,
                state
                    .place_extras
                    .get(key)
                    .and_then(|e| e.closure_def.clone())
            );
        }
    }

    /// Write per-field `places`/`place_extras` entries for `base`'s
    /// aggregate fields, recursing into nested aggregates. Depth-capped;
    /// aggregate nesting in practice stays far below the bound.
    fn mirror_field_state(
        state: &mut FnState,
        base: &PlaceKey,
        aggs: Option<&Vec<Prov>>,
        field_extras: Option<&Vec<Option<Box<Extra>>>>,
        depth: usize,
    ) {
        if depth >= 16 {
            return;
        }
        if let Some(fields) = aggs {
            for (i, field_prov) in fields.iter().enumerate() {
                state
                    .places
                    .insert(Self::field_key(base, i), field_prov.clone());
            }
        }
        let Some(fields) = field_extras else {
            return;
        };
        for (i, field_extra) in fields.iter().enumerate() {
            let Some(field_extra) = field_extra else {
                continue;
            };
            let fkey = Self::field_key(base, i);
            if *field_extra.as_ref() == Extra::default() {
                state.place_extras.remove(&fkey);
            } else {
                state
                    .place_extras
                    .insert(fkey.clone(), field_extra.as_ref().clone());
            }
            Self::mirror_field_state(
                state,
                &fkey,
                field_extra.aggs.as_ref(),
                field_extra.field_extras.as_ref(),
                depth + 1,
            );
        }
    }

    fn field_key(base: &PlaceKey, index: usize) -> PlaceKey {
        let mut projections = base.projections.clone();
        projections.push(Projection::Field(u32::try_from(index).unwrap_or(u32::MAX)));
        PlaceKey {
            inst: base.inst,
            root: base.root,
            projections,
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

    /// `core::intrinsics::{add,sub,mul}_with_overflow`: pure checked
    /// arithmetic returning `(T, bool)`. The result value's provenance
    /// derives from both operands; field `0` additionally carries the
    /// affine form so `n - 1`-style bounds survive the tuple round-trip
    /// through places.
    fn apply_checked_arith(
        &mut self,
        inst: u32,
        instr: &Instr,
        m: &contract::ContractMatch,
        args: &[ValueId],
    ) -> Option<TraceNode> {
        let operand_provs: Vec<Prov> = args
            .iter()
            .take(2)
            .map(|a| self.prov_of(inst, *a))
            .collect();
        let value_prov = Prov::derived(m.id.clone(), operand_provs);
        self.set_prov(inst, instr, value_prov.clone());
        let op = match m.id.as_str() {
            "intrinsic.add_with_overflow" => Some(BinaryOp::Add),
            "intrinsic.sub_with_overflow" => Some(BinaryOp::Sub),
            "intrinsic.mul_with_overflow" => Some(BinaryOp::Mul),
            _ => None,
        };
        let affine = op.and_then(|op| match (args.first(), args.get(1)) {
            (Some(&l), Some(&r)) => self.binary_affine(inst, op, l, r),
            _ => None,
        });
        if let Some(produced) = instr.produces {
            let field_extra = affine.map(|a| {
                Box::new(Extra {
                    affine: Some(a),
                    ..Extra::default()
                })
            });
            self.state_mut(inst).extras.insert(
                produced,
                Extra {
                    aggs: Some(vec![value_prov, Prov::Unknown]),
                    field_extras: Some(vec![field_extra, None]),
                    ..Extra::default()
                },
            );
        }
        None
    }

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
                        entry_call_span: Some(self.entry_call_span(span)),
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
                    entry_call_span: Some(self.entry_call_span(span)),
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
                // proconio `Readable::read` receivers are `&mut` source
                // handles, often behind a generic `S: Source<R>` parameter
                // whose ADT path the IR cannot recover; every proconio
                // source tokenizes on whitespace regardless.
                let enc = if m.id.starts_with("proconio.") {
                    TokenEncoding::Whitespace
                } else {
                    arg_tys
                        .first()
                        .and_then(|t| ref_pointee_adt(t))
                        .map_or(TokenEncoding::Unknown, contract::split_encoding)
                };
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
            entry_call_span: Some(self.entry_call_span(instr.span)),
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

    /// Whether `ty` denotes an already-materialized collection whose
    /// `into_iter` yields stored elements — arrays, slices, `str`,
    /// tuples, and std/container `Adt`s. Type-erased generics return
    /// `false` (#371).
    fn materialized_collection_ty(ty: &Type) -> bool {
        match ty {
            Type::Array { .. } | Type::Slice { .. } | Type::Str | Type::Tuple(_) => true,
            Type::Ref { pointee, .. } => Self::materialized_collection_ty(pointee),
            Type::Adt { path, .. } => {
                (path.starts_with("alloc::") || path.starts_with("std::"))
                    && path.split("::").any(|seg| {
                        matches!(
                            seg,
                            "Vec"
                                | "String"
                                | "LinkedList"
                                | "VecDeque"
                                | "BinaryHeap"
                                | "BTreeSet"
                                | "BTreeMap"
                                | "HashSet"
                                | "HashMap"
                        )
                    })
            }
            _ => false,
        }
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
            // `into_iter` on an iterator is the identity: carry the
            // composed consumption semantics through (#382).
            extra.iter_sem = self
                .state(inst)
                .extras
                .get(&arg)
                .and_then(|e| e.iter_sem.clone());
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
            // `into_iter` on an already-materialized collection yields
            // stored elements — pure data movement with a dynamic count
            // (#371). `Range` keeps its bound-provenance path instead.
            if extra.iter_sem.is_none()
                && !is_range
                && arg_tys
                    .first()
                    .is_some_and(Self::materialized_collection_ty)
            {
                extra.iter_sem = Some(IterSem::pure());
            }
            if is_range {
                if let Some(fields) = field_provs {
                    if fields.len() == 2 {
                        extra.aggs = Some(fields.clone());
                        extra.iter_range = Some((fields[0].clone(), fields[1].clone()));
                        let (iter_end_affine, iter_start_affine, trip_affine) = {
                            let e = self.state(inst).extras.get(&arg);
                            let end = e.and_then(|e| e.iter_end_affine.clone());
                            let start = e.and_then(|e| e.iter_start_affine.clone());
                            let trip = match (&end, &start) {
                                (Some(e), Some(s)) => affine_sub(e, s),
                                _ => None,
                            };
                            (end, start, trip)
                        };
                        extra.iter_end_affine = iter_end_affine;
                        extra.iter_start_affine = iter_start_affine;
                        self.state_mut(inst).range_iters.push((
                            inst,
                            span,
                            fields[0].clone(),
                            fields[1].clone(),
                            trip_affine,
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

    /// `Iterator::collect`: adapter chains over a tracked `Range` whose
    /// per-element closure reads input become a synthetic [`TraceNode::Repeat`]
    /// (#300); the bytes→token chain yields exactly one whitespace token;
    /// `Range`/`Vec` collects are pure; other input-capable terminals
    /// degrade to `Opaque`.
    fn apply_collect(
        &mut self,
        inst: u32,
        instr: &Instr,
        args: &[ValueId],
        arg_tys: &[Type],
        contract_id: &str,
        span: SourceSpan,
    ) -> Option<TraceNode> {
        if let Some(node) =
            self.adapter_collect_repeat(inst, instr, args, arg_tys, contract_id, span)
        {
            return Some(node);
        }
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
                entry_call_span: Some(self.entry_call_span(span)),
                contract: contract_id.to_owned(),
                source_event: None,
                assumptions: vec![assumption],
            });
            if let Some(p) = instr.produces {
                self.state_mut(inst).values.insert(p, Prov::input(event));
            }
            return Some(TraceNode::Consume { event });
        }
        // Compositional iterator semantics (#382): any chain with a
        // recoverable [`IterSem`] drains through the shared terminal
        // interpretation — `Repeat` for count-preserving consumptive
        // chains, pure for effect-free ones, `Opaque` otherwise.
        if let Some(&arg) = args.first() {
            if let Some(sem) = self.iter_sem_of(inst, arg, arg0_ty) {
                match self.iter_drain(&sem, contract_id, span, &[]) {
                    DrainOutcome::Handled(node) => {
                        let prov = if matches!(node, Some(TraceNode::Opaque { .. })) {
                            Prov::Unknown
                        } else {
                            Prov::derived(
                                contract_id.to_owned(),
                                args.iter().map(|a| self.prov_of(inst, *a)).collect(),
                            )
                        };
                        self.set_prov(inst, instr, prov);
                        return node;
                    }
                    DrainOutcome::Defer => {}
                }
            }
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

    /// `iter.collect` over `Map<Range, Closure>` where the closure shim
    /// reads input (issue #300): synthesize a [`TraceNode::Repeat`] whose
    /// trip is the range end provenance and whose body is the closure
    /// shim's per-element trace. The shim is the lowering-emitted
    /// `<closure-parent>::call_mut`/`::call_once` function — found by the
    /// closure ADT's def-path prefix, not by call-site name.
    ///
    /// Returns `None` for every other shape (nested adapters, non-Range
    /// sources, non-constant range start, missing/ambiguous shim, or a
    /// shim that reads no input) so the caller keeps the existing
    /// treatment — a pure `map`/`collect` must not gain a phantom repeat.
    fn adapter_collect_repeat(
        &mut self,
        inst: u32,
        instr: &Instr,
        args: &[ValueId],
        arg_tys: &[Type],
        contract_id: &str,
        span: SourceSpan,
    ) -> Option<TraceNode> {
        let (map_path, map_args) = adt_parts(arg_tys.first()?)?;
        if !map_path.contains("map::Map") {
            return None;
        }
        // The mapped source must be exactly `core::ops::range::Range`;
        // nested adapters or other iterators keep the existing path.
        if adt_parts(map_args.first()?).map(|(p, _)| p) != Some("core::ops::range::Range") {
            return None;
        }
        let closure_path = map_args
            .iter()
            .filter_map(|t| adt_parts(t).map(|(p, _)| p))
            .find(|p| p.ends_with("::Closure"))?;
        let extra = self.state(inst).extras.get(args.first()?)?;
        let (start, end) = extra.iter_range.clone()?;
        let end_affine = extra.iter_end_affine.clone();
        // `end` is the trip count only when the range starts at a
        // constant (typically `0`); `a..b` would need `b - a`, which the
        // provenance lattice cannot express — stay conservative.
        if start != Prov::Const {
            return None;
        }
        let parent = closure_path.strip_suffix("::Closure")?;
        let mut body = None;
        'candidates: for suffix in ["call_mut", "call_once"] {
            let name = format!("{parent}::{suffix}");
            for (index, f) in self.program.functions.iter().enumerate() {
                if f.name != name {
                    continue;
                }
                let mark = self.events.len();
                let Some(nodes) =
                    self.interpret_shim(FunctionId(u32::try_from(index).unwrap_or(u32::MAX)), span)
                else {
                    self.events.truncate(mark);
                    continue;
                };
                if nodes_read_input(&nodes) {
                    body = Some(nodes);
                    break 'candidates;
                }
                // Rejected candidate: drop its consume events so they do
                // not become orphan trace events.
                self.events.truncate(mark);
            }
        }
        let body = body?;
        let provs: Vec<Prov> = args.iter().map(|a| self.prov_of(inst, *a)).collect();
        self.set_prov(inst, instr, Prov::derived(contract_id.to_owned(), provs));
        let instance = self.next_loop;
        self.next_loop += 1;
        Some(TraceNode::Repeat {
            instance,
            span,
            trip: end,
            trip_expr: end_affine,
            body,
        })
    }

    /// Interpret `callee` once in a fresh instance with `Unknown`
    /// parameters — used to harvest a closure shim's per-element trace
    /// for [`Self::adapter_collect_repeat`]. Mirrors [`Self::lower_call`]'s
    /// recursion/depth guards.
    fn interpret_shim(
        &mut self,
        callee: FunctionId,
        call_span: SourceSpan,
    ) -> Option<Vec<TraceNode>> {
        if self.active.contains(&callee) || self.depth >= MAX_INLINE_DEPTH {
            return None;
        }
        let body = self.function(callee).body.clone();
        let inst = self.new_instance();
        self.bind_params(inst, callee, &[]);
        self.active.push(callee);
        self.call_spans.push(call_span);
        self.depth += 1;
        let out = self.walk_block(inst, callee, &body.instrs);
        self.depth -= 1;
        self.active.pop();
        self.call_spans.pop();
        Some(out.nodes)
    }

    // ------------------------------------------------------------------
    // Iterator consumption semantics (#382)
    // ------------------------------------------------------------------

    /// [`IterSem`] of the iterator `value` denotes: carried extras first
    /// (adapter constructors store the composed summary), then `Range`
    /// bound extras, then a type-directed reconstruction for values
    /// whose extras were lost (e.g. fields read inside inlined callees).
    fn iter_sem_of(&self, inst: u32, value: ValueId, ty: Option<&Type>) -> Option<IterSem> {
        let mut extra = self.state(inst).extras.get(&value).cloned();
        // Alias chase, bounded like `try_closure_dispatch`: `&mut it`
        // arguments denote the referent place's iterator.
        for _ in 0..4 {
            let Some(e) = &extra else { break };
            if e.iter_sem.is_some() || e.iter_range.is_some() {
                break;
            }
            let Some(alias) = e.alias.clone() else {
                break;
            };
            let key = self.resolve_place(&alias);
            extra = self.state(key.inst).place_extras.get(&key).cloned();
        }
        if let Some(e) = &extra {
            if let Some(sem) = &e.iter_sem {
                return Some(sem.clone());
            }
            if let Some((start, end)) = &e.iter_range {
                return Some(Self::range_iter_sem(e, start, end));
            }
        }
        ty.and_then(itersem::from_type)
    }

    /// Closure identity of `value` — `(def-path, expression span)` —
    /// from extras (with the same bounded alias chase as
    /// [`Self::iter_sem_of`]) or the value's type.
    fn closure_def_of(
        &self,
        inst: u32,
        value: ValueId,
        ty: Option<&Type>,
    ) -> Option<itersem::ClosureRef> {
        let mut extra = self.state(inst).extras.get(&value).cloned();
        for _ in 0..4 {
            if extra
                .as_ref()
                .is_some_and(|e| e.closure_def.is_some() || e.alias.is_none())
            {
                break;
            }
            let Some(alias) = extra.as_ref().and_then(|e| e.alias.clone()) else {
                break;
            };
            let key = self.resolve_place(&alias);
            extra = self.state(key.inst).place_extras.get(&key).cloned();
        }
        if let Some(e) = extra {
            if let Some(def) = e.closure_def {
                return Some((def, e.closure_span));
            }
        }
        let mut ty = ty?;
        for _ in 0..8 {
            match ty {
                Type::Ref { pointee, .. } => ty = pointee,
                Type::Adt { path, .. } if path.ends_with("::Closure") => {
                    return Some((path.clone(), None));
                }
                _ => return None,
            }
        }
        None
    }

    /// Counted [`IterSem`] for a `Range`-backed iterator: trip is the
    /// end provenance when the start is a constant (the `end - start`
    /// shape [`Self::adapter_collect_repeat`] relies on), otherwise a
    /// derived count; the affine form always uses `end - start`.
    fn range_iter_sem(extra: &Extra, start: &Prov, end: &Prov) -> IterSem {
        let trip = if *start == Prov::Const {
            end.clone()
        } else {
            Prov::derived("iter.count".to_owned(), vec![start.clone(), end.clone()])
        };
        let affine = match (&extra.iter_end_affine, &extra.iter_start_affine) {
            (Some(e), Some(s)) => affine_sub(e, s),
            _ => None,
        };
        IterSem::counted((trip, affine))
    }

    /// Compose and store [`IterSem`] on the value produced by a lazy
    /// adapter constructor (`map`, `filter`, `take`, …) or an
    /// `iter::{once,empty,repeat}` source. No-op for every other call.
    fn compose_iter_sem(
        &mut self,
        inst: u32,
        instr: &Instr,
        args: &[ValueId],
        arg_tys: &[Type],
        path: &str,
    ) {
        let Some(produced) = instr.produces else {
            return;
        };
        let sem = if contract::is_lazy_iter_ctor(path) {
            let recv = args
                .first()
                .and_then(|a| self.iter_sem_of(inst, *a, arg_tys.first()));
            let closure = args
                .get(1)
                .and_then(|a| self.closure_def_of(inst, *a, arg_tys.get(1)));
            recv.and_then(|s| {
                if path.starts_with(contract::ITERTOOLS_PREFIX) {
                    Some(s.unmodeled())
                } else {
                    let leaf = path.rsplit("::").next().unwrap_or(path);
                    s.adapt(leaf, closure.as_ref())
                }
            })
        } else {
            match path {
                "core::iter::sources::once::once" => Some(IterSem {
                    drain_count: Some((Prov::Const, Some(AffineExpr::constant(1)))),
                    ..IterSem::pure()
                }),
                "core::iter::sources::empty::empty" => Some(IterSem {
                    drain_count: Some((Prov::Const, Some(AffineExpr::constant(0)))),
                    ..IterSem::pure()
                }),
                "core::iter::sources::repeat::repeat" => Some(IterSem {
                    infinite: true,
                    ..IterSem::pure()
                }),
                _ => None,
            }
        };
        if let Some(sem) = sem {
            self.state_mut(inst)
                .extras
                .entry(produced)
                .or_default()
                .iter_sem = Some(sem);
        }
    }

    /// Store the base [`IterSem`] for iterator producers
    /// (`lines`/`bytes`/`split_*`/`slice::iter`): one input unit per
    /// pull for stream iterators, pure movement for slice views.
    fn attach_base_iter_sem(
        &mut self,
        inst: u32,
        instr: &Instr,
        args: &[ValueId],
        m: &contract::ContractMatch,
    ) {
        let Some(produced) = instr.produces else {
            return;
        };
        let origin = args.first().map_or(ConsumeOrigin::Unknown, |a| {
            origin_of_iter_prov(&self.deref_prov(inst, *a))
        });
        let sem = match m.contract {
            ContractKind::LinesIter => IterSem::consuming(ConsumeKind::Line, origin),
            ContractKind::BytesIter => IterSem::consuming(ConsumeKind::Byte, origin),
            ContractKind::SplitIter => {
                let encoding = match m.id.as_str() {
                    "str.split_whitespace" => TokenEncoding::Whitespace,
                    "str.split_ascii_whitespace" => TokenEncoding::AsciiWhitespace,
                    _ => TokenEncoding::Unknown,
                };
                IterSem::consuming(ConsumeKind::Token { encoding }, origin)
            }
            ContractKind::SliceIter => IterSem::pure(),
            _ => return,
        };
        self.state_mut(inst)
            .extras
            .entry(produced)
            .or_default()
            .iter_sem = Some(sem);
    }

    /// Whether `inner` lies inside `outer` (same file, inclusive start,
    /// exclusive end — [`SourceSpan`] convention).
    fn span_contains(outer: SourceSpan, inner: SourceSpan) -> bool {
        outer.file == inner.file && outer.start <= inner.start && inner.end <= outer.end
    }

    /// Number of a candidate shim's instruction spans contained in the
    /// closure expression's span — the disambiguation score for
    /// same-named `<parent>::call*` shims (#384).
    fn shim_span_score(&self, index: usize, span: SourceSpan) -> usize {
        let fid = FunctionId(u32::try_from(index).unwrap_or(u32::MAX));
        self.function(fid)
            .body
            .instrs
            .iter()
            .filter(|i| Self::span_contains(span, i.span))
            .count()
    }

    /// Narrow same-named shim candidates to the one whose body spans
    /// match the closure expression. Returns the single candidate index
    /// only when exactly one scores strictly highest with a nonzero
    /// score; `None` keeps the ambiguity-handling path.
    fn disambiguate_shim(&self, indices: &[usize], span: Option<SourceSpan>) -> Option<usize> {
        let span = span?;
        let mut best: Option<(usize, usize)> = None;
        let mut tied = false;
        for &index in indices {
            let score = self.shim_span_score(index, span);
            match best {
                Some((_, s)) if score == s => tied = true,
                Some((_, s)) if score > s => {
                    best = Some((index, score));
                    tied = false;
                }
                Some(_) => {}
                None => best = Some((index, score)),
            }
        }
        let (index, score) = best?;
        if score > 0 && !tied {
            Some(index)
        } else {
            None
        }
    }

    /// Per-element trace of a closure shim, classified for drain
    /// placement — see [`ShimFx`].
    /// Interpret the `<parent>::{call_mut,call_once,call}` shim for
    /// closure def-path `def` once and classify its trace. Mirrors
    /// [`Self::adapter_collect_repeat`]'s candidate search; rejected
    /// candidates drop their events so they do not orphan.
    ///
    /// Lowering can emit several same-named shims under one parent
    /// (`fn f() { a.filter(..).map(..) }` yields two `f::call_mut`s —
    /// the def-path alone cannot tell them apart). The closure
    /// expression's source span disambiguates when it identifies a
    /// unique shim; otherwise candidates that disagree on effects are
    /// genuinely ambiguous: the honest verdict is
    /// [`ShimFx::Unmodelable`], never a guess.
    fn closure_shim_effect(
        &mut self,
        def: &str,
        closure_span: Option<SourceSpan>,
        span: SourceSpan,
    ) -> ShimFx {
        let Some(parent) = def.strip_suffix("::Closure") else {
            return ShimFx::Missing;
        };
        for suffix in ["call_mut", "call_once", "call"] {
            let name = format!("{parent}::{suffix}");
            let indices: Vec<usize> = self
                .program
                .functions
                .iter()
                .enumerate()
                .filter(|(_, f)| f.name == name)
                .map(|(i, _)| i)
                .collect();
            if indices.is_empty() {
                continue;
            }
            let indices = if indices.len() > 1 {
                match self.disambiguate_shim(&indices, closure_span) {
                    Some(index) => vec![index],
                    None => indices,
                }
            } else {
                indices
            };
            let base_mark = self.events.len();
            let mut verdicts = Vec::with_capacity(indices.len());
            for index in indices {
                let Some(nodes) =
                    self.interpret_shim(FunctionId(u32::try_from(index).unwrap_or(u32::MAX)), span)
                else {
                    verdicts.push(ShimFx::Unmodelable);
                    continue;
                };
                let verdict = if nodes
                    .iter()
                    .any(|n| matches!(n, TraceNode::Opaque { may_read: true, .. }))
                {
                    ShimFx::Unmodelable
                } else if nodes_read_input(&nodes)
                    || nodes.iter().any(|n| {
                        matches!(
                            n,
                            TraceNode::Write { .. }
                                | TraceNode::Opaque { .. }
                                | TraceNode::Repeat { .. }
                        )
                    })
                {
                    ShimFx::Embed(nodes)
                } else {
                    ShimFx::Pure
                };
                verdicts.push(verdict);
            }
            if verdicts.iter().all(|v| matches!(v, ShimFx::Pure)) {
                self.events.truncate(base_mark);
                return ShimFx::Pure;
            }
            if verdicts.len() == 1 {
                let verdict = verdicts.pop().unwrap_or(ShimFx::Unmodelable);
                if !matches!(verdict, ShimFx::Embed(_)) {
                    self.events.truncate(base_mark);
                }
                return verdict;
            }
            // Multiple same-named shims with differing effects: the
            // def-path cannot identify which closure this value is.
            self.events.truncate(base_mark);
            return ShimFx::Unmodelable;
        }
        ShimFx::Missing
    }

    /// Resolve every [`DrainFx`] of `sem` into per-element trace nodes.
    fn resolve_drain_fx(&mut self, sem: &IterSem, span: SourceSpan) -> DrainResolve {
        let mut body = Vec::new();
        for fx in &sem.drain_fx {
            match fx {
                DrainFx::Consume { kind } => {
                    let mut assumptions = Vec::new();
                    if matches!(kind, ConsumeKind::Token { .. })
                        && matches!(sem.origin, ConsumeOrigin::StdinStream)
                    {
                        assumptions.push(self.assumption(
                            ASSUME_TOKEN_BOUNDARY,
                            "reader_token_boundary",
                            "iterator drain token boundary assumed whitespace-delimiting",
                        ));
                    }
                    let source_event = match sem.origin {
                        ConsumeOrigin::LineBuffer { line_event } => Some(line_event),
                        _ => None,
                    };
                    let event = self.push_event(EventMeta {
                        kind: *kind,
                        origin: sem.origin.clone(),
                        span,
                        entry_call_span: Some(self.entry_call_span(span)),
                        contract: "iter.drain".to_owned(),
                        source_event,
                        assumptions,
                    });
                    body.push(TraceNode::Consume { event });
                }
                DrainFx::Closure {
                    def,
                    exact,
                    span: closure_span,
                } => match self.closure_shim_effect(def, *closure_span, span) {
                    ShimFx::Missing | ShimFx::Unmodelable => return DrainResolve::Unknown,
                    ShimFx::Pure => {}
                    ShimFx::Embed(nodes) => {
                        // An inexact closure runs a data-dependent number
                        // of times per drain — its effects cannot be
                        // placed inside a fixed-count `Repeat`.
                        if !exact {
                            return DrainResolve::Blocked;
                        }
                        body.extend(nodes);
                    }
                },
                DrainFx::Opaque => return DrainResolve::Unknown,
            }
        }
        DrainResolve::Nodes(body)
    }

    /// `(may_read, may_write)` a body performs, for honest `Opaque`
    /// degradation.
    fn body_io_flags(nodes: &[TraceNode]) -> (bool, bool) {
        let mut read = false;
        let mut write = false;
        for n in nodes {
            match n {
                TraceNode::Consume { .. } | TraceNode::BulkRead { .. } => read = true,
                TraceNode::Write { .. } => write = true,
                TraceNode::Opaque {
                    may_read,
                    may_write,
                    ..
                } => {
                    read |= may_read;
                    write |= may_write;
                }
                TraceNode::Seq { nodes } => {
                    let (r, w) = Self::body_io_flags(nodes);
                    read |= r;
                    write |= w;
                }
                TraceNode::Choice { arms, .. } => {
                    for arm in arms {
                        let (r, w) = Self::body_io_flags(arm);
                        read |= r;
                        write |= w;
                    }
                }
                TraceNode::Repeat { body, .. } => {
                    let (r, w) = Self::body_io_flags(body);
                    read |= r;
                    write |= w;
                }
            }
        }
        (read, write)
    }

    /// Interpret a full drain of `sem` at a terminal call: pure chains
    /// produce no node, count-preserving consumptive chains synthesize a
    /// [`TraceNode::Repeat`], everything else degrades to `Opaque`.
    /// `term_closures` are the terminal's own per-yield closures
    /// (`fold`/`for_each`/`all`/… predicates), already resolved to def
    /// paths.
    fn iter_drain(
        &mut self,
        sem: &IterSem,
        op: &str,
        span: SourceSpan,
        term_closures: &[itersem::ClosureRef],
    ) -> DrainOutcome {
        if sem.unmodeled_inner || sem.infinite {
            return DrainOutcome::Defer;
        }
        // Unproven effects defer to the legacy contract path: a chain
        // the semantic model cannot resolve may still classify as
        // materialized-pure there (#384). Only *proven* effects that
        // cannot be placed degrade to `Opaque`.
        let mut body = match self.resolve_drain_fx(sem, span) {
            DrainResolve::Nodes(body) => body,
            DrainResolve::Blocked => {
                return DrainOutcome::Handled(Some(Self::drain_opaque(span, op, true, true)));
            }
            DrainResolve::Unknown => return DrainOutcome::Defer,
        };
        for (def, closure_span) in term_closures {
            match self.closure_shim_effect(def, *closure_span, span) {
                ShimFx::Missing | ShimFx::Unmodelable => return DrainOutcome::Defer,
                ShimFx::Pure => {}
                ShimFx::Embed(nodes) => {
                    // Terminal closures run once per *yield*; only a
                    // yield-exact, non-dependent chain places them in a
                    // fixed-count `Repeat` body.
                    if sem.yield_exact && !sem.drain_dependent {
                        body.extend(nodes);
                    } else {
                        return DrainOutcome::Handled(Some(Self::drain_opaque(
                            span, op, true, true,
                        )));
                    }
                }
            }
        }
        if body.is_empty() {
            return DrainOutcome::Handled(None);
        }
        if let Some((trip, trip_expr)) = &sem.drain_count {
            if !sem.drain_dependent {
                let instance = self.next_loop;
                self.next_loop += 1;
                return DrainOutcome::Handled(Some(TraceNode::Repeat {
                    instance,
                    span,
                    trip: trip.clone(),
                    trip_expr: trip_expr.clone(),
                    body,
                }));
            }
        }
        let (may_read, may_write) = Self::body_io_flags(&body);
        DrainOutcome::Handled(Some(Self::opaque_node(
            span,
            may_read,
            may_write,
            format!("iter.drain:{op}"),
        )))
    }

    /// `Opaque` node for iterator IO the model cannot place; flags are
    /// computed from the resolved body where one exists.
    fn drain_opaque(span: SourceSpan, op: &str, may_read: bool, may_write: bool) -> TraceNode {
        Self::opaque_node(span, may_read, may_write, format!("iter.drain:{op}"))
    }

    /// Interpret one `next` pull on `sem`: transparent chains emit the
    /// per-element effects once; non-transparent chains with effects
    /// degrade to `Opaque`; pure chains produce no node.
    fn iter_pull(&mut self, sem: &IterSem, span: SourceSpan) -> DrainOutcome {
        if sem.unmodeled_inner {
            return DrainOutcome::Defer;
        }
        let body = match self.resolve_drain_fx(sem, span) {
            DrainResolve::Nodes(body) => body,
            DrainResolve::Blocked => {
                return DrainOutcome::Handled(Some(Self::drain_opaque(span, "next", true, true)));
            }
            DrainResolve::Unknown => return DrainOutcome::Defer,
        };
        if body.is_empty() {
            return DrainOutcome::Handled(None);
        }
        if sem.pull_transparent && !sem.drain_dependent {
            return DrainOutcome::Handled(Some(seq_or_single(body)));
        }
        let (may_read, may_write) = Self::body_io_flags(&body);
        DrainOutcome::Handled(Some(Self::drain_opaque(span, "next", may_read, may_write)))
    }

    /// Terminal/pull interception for calls the contract table leaves
    /// unclassified: `next` pulls and drain terminals on iterators with
    /// a recoverable [`IterSem`]. [`DrainOutcome::Handled`] carries the
    /// trace node to emit (`None` = pure); [`DrainOutcome::Defer`]
    /// continues to [`contract::classify`].
    #[allow(clippy::too_many_lines)]
    fn try_iter_sem_call(
        &mut self,
        inst: u32,
        instr: &Instr,
        path: &str,
        args: &[ValueId],
        arg_tys: &[Type],
    ) -> DrainOutcome {
        let span = instr.span;
        let leaf = path.rsplit("::").next().unwrap_or(path);
        // `next` pulls on adapter chains (trait shim, concrete adapter
        // impls, itertools shim). Contract-row `next`s (`str::iter`,
        // `io::util`, `range`, container iters) keep their own paths.
        if leaf == "next"
            && (path.strip_prefix(contract::ITERATOR_TRAIT_PREFIX) == Some("next")
                || path.starts_with("core::iter::adapters::")
                || path.starts_with(contract::ITERTOOLS_PREFIX))
        {
            let Some(&recv) = args.first() else {
                return DrainOutcome::Defer;
            };
            let Some(sem) = self.iter_sem_of(inst, recv, arg_tys.first()) else {
                return DrainOutcome::Defer;
            };
            let arg_provs: Vec<Prov> = args.iter().map(|a| self.prov_of(inst, *a)).collect();
            return match self.iter_pull(&sem, span) {
                DrainOutcome::Handled(node) => {
                    if node.is_none() {
                        self.set_prov(
                            inst,
                            instr,
                            Prov::derived("iter.next".to_owned(), arg_provs),
                        );
                    } else if matches!(node, Some(TraceNode::Opaque { .. })) {
                        if let Some(p) = instr.produces {
                            self.state_mut(inst).values.insert(p, Prov::Unknown);
                        }
                    } else {
                        self.set_prov(
                            inst,
                            instr,
                            Prov::derived("iter.next".to_owned(), arg_provs),
                        );
                    }
                    DrainOutcome::Handled(node)
                }
                DrainOutcome::Defer => DrainOutcome::Defer,
            };
        }
        // Drain terminals: full-drain consumers synthesize a `Repeat`;
        // early-exit consumers can only verify purity.
        let recv_index = if leaf == "extend" && path.starts_with("alloc::vec::") {
            1
        } else if (leaf == "from_iter"
            && (path.starts_with("alloc::")
                || path.starts_with("std::")
                || path.starts_with("core::")))
            || path.starts_with(contract::ITERATOR_TRAIT_PREFIX)
            || path.starts_with(contract::ITERTOOLS_PREFIX)
            // Inherent drain shims lowering emits per adapter type
            // (`copied::fold`, `enumerate::fold`, `map::try_fold`, …) —
            // receiver is still `self` at arg0.
            || path.starts_with("core::iter::adapters::")
        {
            0
        } else {
            return DrainOutcome::Defer;
        };
        if contract::is_lazy_iter_ctor(path) {
            return DrainOutcome::Defer;
        }
        let early = ITER_EARLY_LEAVES.contains(&leaf);
        if !early && !ITER_DRAIN_LEAVES.contains(&leaf) {
            return DrainOutcome::Defer;
        }
        let Some(&recv) = args.get(recv_index) else {
            return DrainOutcome::Defer;
        };
        let Some(sem) = self.iter_sem_of(inst, recv, arg_tys.get(recv_index)) else {
            return DrainOutcome::Defer;
        };
        // Terminal closures: scan the non-receiver args for known closure
        // identities (`fold`'s `f` sits behind `init`, positions vary).
        let term_closures: Vec<itersem::ClosureRef> = args
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != recv_index)
            .filter_map(|(_, a)| self.closure_def_of(inst, *a, None))
            .collect();
        let arg_provs: Vec<Prov> = args.iter().map(|a| self.prov_of(inst, *a)).collect();
        let outcome = if early {
            // Early-exit consumers cannot bound consumption: pure chains
            // and pure predicates stay pure, proven effects are honestly
            // opaque, and unproven ones defer to the contract path (#384).
            let body = match self.resolve_drain_fx(&sem, span) {
                DrainResolve::Nodes(body) => body,
                DrainResolve::Blocked => {
                    return DrainOutcome::Handled(Some(Self::drain_opaque(span, leaf, true, true)));
                }
                DrainResolve::Unknown => return DrainOutcome::Defer,
            };
            for (def, closure_span) in &term_closures {
                match self.closure_shim_effect(def, *closure_span, span) {
                    ShimFx::Pure => {}
                    ShimFx::Embed(_) => {
                        return DrainOutcome::Handled(Some(Self::drain_opaque(
                            span, leaf, true, true,
                        )));
                    }
                    ShimFx::Missing | ShimFx::Unmodelable => return DrainOutcome::Defer,
                }
            }
            if body.is_empty() {
                DrainOutcome::Handled(None)
            } else {
                let (r, w) = Self::body_io_flags(&body);
                DrainOutcome::Handled(Some(Self::drain_opaque(span, leaf, r, w)))
            }
        } else {
            self.iter_drain(&sem, leaf, span, &term_closures)
        };
        match outcome {
            DrainOutcome::Handled(node) => {
                let prov = if matches!(node, Some(TraceNode::Opaque { .. })) {
                    Prov::Unknown
                } else {
                    Prov::derived(path.to_owned(), arg_provs)
                };
                self.set_prov(inst, instr, prov);
                DrainOutcome::Handled(node)
            }
            DrainOutcome::Defer => DrainOutcome::Defer,
        }
    }

    /// Combinators whose only possible input effect is the closure
    /// body: `Option`/`Result` adapters, `bool`/`Ordering` `then*`, and
    /// map `Entry::and_modify` (#371). The call itself performs no IO;
    /// purity of every resolvable closure argument makes the whole call
    /// pure. Anything unresolvable or effectful defers to the
    /// contract/opaque path.
    fn try_pure_closure_terminal(
        &mut self,
        inst: u32,
        instr: &Instr,
        path: &str,
        args: &[ValueId],
        arg_tys: &[Type],
    ) -> DrainOutcome {
        if !Self::is_pure_closure_terminal(path) {
            return DrainOutcome::Defer;
        }
        let mut defs = Vec::new();
        for (a, ty) in args.iter().zip(arg_tys.iter()) {
            // An argument that could itself be an unverifiable callable
            // (type-erased generic, `fn` item, closure whose identity was
            // lost) keeps the call opaque — only fully accounted calls
            // may go pure.
            let mut t = ty;
            while let Type::Ref { pointee, .. } = t {
                t = pointee;
            }
            let unaccounted = matches!(t, Type::Opaque(_) | Type::Function { .. })
                || matches!(t, Type::Adt { path, .. } if path.ends_with("::Closure"));
            match self.closure_def_of(inst, *a, Some(ty)) {
                Some(def) => defs.push(def),
                None if unaccounted => return DrainOutcome::Defer,
                None => {}
            }
        }
        if defs.is_empty() {
            return DrainOutcome::Defer;
        }
        for (def, closure_span) in &defs {
            if !matches!(
                self.closure_shim_effect(def, *closure_span, instr.span),
                ShimFx::Pure
            ) {
                return DrainOutcome::Defer;
            }
        }
        let arg_provs: Vec<Prov> = args.iter().map(|a| self.prov_of(inst, *a)).collect();
        self.set_prov(inst, instr, Prov::derived(path.to_owned(), arg_provs));
        DrainOutcome::Handled(None)
    }

    /// Path predicate for [`Self::try_pure_closure_terminal`].
    fn is_pure_closure_terminal(path: &str) -> bool {
        let leaf = path.rsplit("::").next().unwrap_or(path);
        if path.starts_with("core::option::") || path.starts_with("core::result::") {
            return matches!(
                leaf,
                "map"
                    | "map_err"
                    | "and_then"
                    | "map_or"
                    | "map_or_else"
                    | "inspect"
                    | "filter"
                    | "is_some_and"
                    | "is_none_or"
                    | "unwrap_or_else"
                    | "ok_or_else"
                    | "or_else"
            );
        }
        if path.starts_with("core::bool::") || path.starts_with("core::cmp::") {
            return matches!(leaf, "then" | "then_with");
        }
        // `Entry::and_modify` exists only on map entries (hash/btree,
        // alloc or std spelling).
        leaf == "and_modify" && path.contains("map")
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
            iter_range: None,
            iter_end_affine: None,
            iter_start_affine: None,
            affine: None,
            field_extras: None,
            closure_def: None,
            closure_span: None,
            iter_sem: None,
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
        if std::env::var_os("AC_DEBUG_ITER").is_some() && detail.starts_with("iter.") {
            eprintln!("ITER_OPAQUE {detail} r={may_read} w={may_write} @ {span:?}");
        }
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

    /// Span of the outermost inlined call instruction — the call site in
    /// the interpreted (root) function. When the consume sits in the root
    /// function's own body (e.g. a contract-classified `input!` expansion
    /// that is never inlined), the instruction's own span is the root-level
    /// call site and anchors provenance the same way.
    fn entry_call_span(&self, at: SourceSpan) -> SourceSpan {
        self.call_spans.first().copied().unwrap_or(at)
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
                    iter_range: None,
                    iter_end_affine: None,
                    iter_start_affine: None,
                    affine: None,
                    field_extras: None,
                    closure_def: None,
                    closure_span: None,
                    iter_sem: None,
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

/// The guard site of a canonical `while` lowering inside a
/// [`LoopKind::Loop`] body: after leading φ instructions, an `If` whose
/// one arm exits the loop. Returns `(cond value, continue-on-cond,
/// guard instruction index)`.
fn while_guard_site(body: &Block, label: Option<Label>) -> Option<(ValueId, bool, usize)> {
    let mut index = 0;
    while matches!(
        body.instrs.get(index).map(|i| &i.kind),
        Some(InstrKind::Phi { .. })
    ) {
        index += 1;
    }
    let instr = body.instrs.get(index)?;
    let InstrKind::If {
        cond,
        then_block,
        else_block,
        ..
    } = &instr.kind
    else {
        return None;
    };
    let then_exit = arm_starts_with_break(then_block, label);
    let else_exit = else_block
        .as_ref()
        .is_some_and(|b| arm_starts_with_break(b, label));
    match (then_exit, else_exit) {
        // `if cond { body } else { break }` — continue on `cond`.
        (false, true) => Some((*cond, true, index)),
        // `if cond { break } else { body }` / no else — continue on `!cond`.
        (true, false) => Some((*cond, false, index)),
        _ => None,
    }
}

/// A recognized cell-based guard site inside a [`LoopKind::Loop`] body.
struct CellGuardSite {
    /// Continue-condition comparison operator (already polarity-fixed).
    op: BinaryOp,
    /// Left operand value id.
    lhs: ValueId,
    /// Right operand value id.
    rhs: ValueId,
    /// Prefix `PlaceKey → ValueId` stores visible at the guard.
    stores: HashMap<PlaceKey, ValueId>,
    /// Top-level index of the guard `Match`/`If` in `body.instrs`.
    index: usize,
    /// Which regions continue the loop.
    arms: CellGuardArms,
}

/// The continue regions of a [`CellGuardSite`].
enum CellGuardArms {
    /// `Match` arm indices that neither break nor diverge.
    Match(Vec<usize>),
    /// `If` guard: whether the `then` arm is the continue arm.
    If { continue_then: bool },
}

/// A resolved guard operand: a memory cell, or an SSA value usable for
/// provenance (defined outside the loop body, or a constant).
#[derive(Clone)]
enum CellOperand {
    /// Memory cell (resolved [`PlaceKey`]).
    Cell(PlaceKey),
    /// SSA value.
    Value(ValueId),
}

/// Outcome of a bypass scan over a straight-line/branched region.
#[derive(Default, Clone, Copy)]
struct BypassScan {
    /// An uncovered path reaches our loop's back edge.
    bypass: bool,
    /// An uncovered path reaches this block's end.
    end_open: bool,
}

/// Whether `block`'s first non-φ instruction is `break` targeting
/// `label` (`None` target = innermost = this loop).
fn arm_starts_with_break(block: &Block, label: Option<Label>) -> bool {
    for instr in &block.instrs {
        match &instr.kind {
            InstrKind::Phi { .. } => {}
            InstrKind::Break { target } => {
                return match (target, label) {
                    (None, _) => true,
                    (Some(t), Some(l)) => *t == l,
                    (Some(_), None) => false,
                };
            }
            _ => return false,
        }
    }
    false
}

/// Classify a `match` arm's pattern into an [`ArmGuard`]: integer
/// literals and wildcards are statically known; everything else stays
/// `Unknown` (conservative — never guessed).
fn match_guard(pattern: &ac_frontend::Pattern) -> ArmGuard {
    match pattern {
        ac_frontend::Pattern::Wildcard => ArmGuard::Wildcard,
        ac_frontend::Pattern::Const(ac_frontend::ConstValue::Int { value, .. }) => {
            value.as_i128().map_or(ArmGuard::Unknown, ArmGuard::Literal)
        }
        _ => ArmGuard::Unknown,
    }
}

/// The constant pattern of a match arm's pattern, if literal.
fn break_pattern(arm: &MatchArm) -> Option<ConstValue> {
    match &arm.pattern {
        ac_frontend::Pattern::Const(c) => Some(c.clone()),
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

/// Negate a comparison operator (`!(a < b)` ≡ `a >= b`).
fn negate_cmp(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Ge,
        BinaryOp::Le => BinaryOp::Gt,
        BinaryOp::Gt => BinaryOp::Le,
        BinaryOp::Ge => BinaryOp::Lt,
        other => other,
    }
}

/// Whether two place keys may denote the same cell: same root and one
/// projection path a prefix of the other (a store to a whole local
/// covers reads of its fields and vice versa).
fn keys_alias(a: &PlaceKey, b: &PlaceKey) -> bool {
    if a.inst != b.inst || a.root != b.root {
        return false;
    }
    let (short, long) = if a.projections.len() <= b.projections.len() {
        (&a.projections, &b.projections)
    } else {
        (&b.projections, &a.projections)
    };
    long.iter().zip(short.iter()).all(|(l, s)| l == s)
}

/// Whether a proper prefix of `key`'s projection path is in `stores`
/// (i.e. the read observes part of a stored aggregate).
fn prefix_in_stores(stores: &HashMap<PlaceKey, ValueId>, key: &PlaceKey) -> bool {
    (1..key.projections.len()).any(|cut| {
        stores.contains_key(&PlaceKey {
            inst: key.inst,
            root: key.root,
            projections: key.projections[..cut].to_vec(),
        })
    })
}

/// Splits a trailing `Field(i)` projection off a [`PlaceKey`].
fn split_trailing_field(key: &PlaceKey) -> Option<(PlaceKey, u32)> {
    let (last, prefix) = key.projections.split_last()?;
    let Projection::Field(i) = last else {
        return None;
    };
    Some((
        PlaceKey {
            inst: key.inst,
            root: key.root,
            projections: prefix.to_vec(),
        },
        *i,
    ))
}

/// After a branch, drop from `seen` every key any arm may have
/// overwritten — the post-branch content is then unknown to the chase.
fn merge_seen_maps(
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

/// Whether a `continue` targets our loop's back edge.
fn continue_is_backedge(target: Option<Label>, our: Option<Label>, is_ours: bool) -> bool {
    match target {
        None => is_ours,
        Some(l) => our == Some(l),
    }
}

/// Whether `path` is a `*_with_overflow` intrinsic.
fn is_with_overflow_path(path: &str) -> bool {
    path.starts_with("core::intrinsics::") && path.ends_with("_with_overflow")
}

/// Swap comparison direction (`i < n` ≡ `n > i`).
fn swap_cmp(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Gt,
        BinaryOp::Gt => BinaryOp::Lt,
        BinaryOp::Le => BinaryOp::Ge,
        BinaryOp::Ge => BinaryOp::Le,
        other => other,
    }
}

/// All [`ValueId`]s produced by instructions inside `block` (recursive).
fn produced_values(block: &Block) -> HashSet<ValueId> {
    fn walk(block: &Block, out: &mut HashSet<ValueId>) {
        for instr in &block.instrs {
            if let Some(p) = instr.produces {
                out.insert(p);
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
    let mut out = HashSet::new();
    walk(block, &mut out);
    out
}

/// The signed step of `update = counter ± const`, when `update`'s
/// producer is an `Add`/`Sub` binary op with `counter` on the affine
/// side and an integer literal on the other. `Sub` with `counter` on
/// the right (`c - counter`) is not affine and returns `None`.
fn affine_unit_step(func_body: &Block, counter: ValueId, update: ValueId) -> Option<i128> {
    let prod = find_producer(func_body, update)?;
    let InstrKind::Binary { op, lhs, rhs, .. } = &prod.kind else {
        return None;
    };
    let const_of = |v: &ValueId| const_int_value(func_body, *v);
    match (*op, *lhs == counter, *rhs == counter) {
        (BinaryOp::Add, true, false) => const_of(rhs),
        (BinaryOp::Add, false, true) => const_of(lhs),
        (BinaryOp::Sub, true, false) => const_of(rhs).map(|c| -c),
        _ => None,
    }
}

/// Integer literal value produced by `value`, when it is an
/// [`InstrKind::Const`] `Int`.
fn const_int_value(func_body: &Block, value: ValueId) -> Option<i128> {
    match &find_producer(func_body, value)?.kind {
        InstrKind::Const {
            value: ConstValue::Int { value, .. },
        } => value.as_i128(),
        _ => None,
    }
}

/// Whether `value` is produced by the integer literal `expected`.
fn is_const_int(func_body: &Block, value: ValueId, expected: i128) -> bool {
    const_int_value(func_body, value) == Some(expected)
}

/// Whether `body` contains an exit that can shorten the loop's trip:
/// a `break`/`continue` resolving to this loop (or an outer loop beyond
/// it), or a `return`/`abort` at any depth.
///
/// `guard` is the index of the guard `If` instruction whose *exit* arm
/// is the loop condition itself — that arm is skipped, the body arm is
/// still scanned. `nested` is the stack of labels of loops nested inside
/// the scanned body (innermost last).
fn has_trip_shortening_exit(
    body: &Block,
    label: Option<Label>,
    guard: Option<usize>,
    nested: &[Option<Label>],
) -> bool {
    for (index, instr) in body.instrs.iter().enumerate() {
        if Some(index) == guard {
            // The guard `If`: scan only the non-exit arm — the exit arm's
            // leading `break` is the loop condition, not an early exit.
            if let InstrKind::If {
                then_block,
                else_block,
                ..
            } = &instr.kind
            {
                let then_exit = arm_starts_with_break(then_block, label);
                let else_exit = else_block
                    .as_ref()
                    .is_some_and(|b| arm_starts_with_break(b, label));
                let arm = if then_exit && !else_exit {
                    else_block.as_ref()
                } else {
                    Some(then_block)
                };
                if let Some(arm) = arm {
                    if has_trip_shortening_exit(arm, label, None, nested) {
                        return true;
                    }
                }
            }
            continue;
        }
        match &instr.kind {
            InstrKind::Return { .. } | InstrKind::Abort { .. } => return true,
            InstrKind::Break { target } | InstrKind::Continue { target } => {
                if jump_affects_trip(*target, label, nested) {
                    return true;
                }
            }
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                if has_trip_shortening_exit(then_block, label, None, nested)
                    || else_block
                        .as_ref()
                        .is_some_and(|b| has_trip_shortening_exit(b, label, None, nested))
                {
                    return true;
                }
            }
            InstrKind::Match { arms, .. } => {
                if arms
                    .iter()
                    .any(|a| has_trip_shortening_exit(&a.body, label, None, nested))
                {
                    return true;
                }
            }
            InstrKind::Loop {
                label: inner,
                body: inner_body,
                ..
            } => {
                let mut inner_nested = nested.to_vec();
                inner_nested.push(*inner);
                if has_trip_shortening_exit(inner_body, label, None, &inner_nested) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether a `break`/`continue` with `target` can shorten the trip of
/// the loop labelled `label`. `nested` is the label stack of loops
/// nested inside that loop (innermost last): an unlabeled jump targets
/// the innermost enclosing loop, a labeled one the matching label —
/// jumps resolving to a nested loop are harmless; jumps resolving to
/// this loop or beyond it end the trip early.
fn jump_affects_trip(
    target: Option<Label>,
    label: Option<Label>,
    nested: &[Option<Label>],
) -> bool {
    match target {
        // Unlabeled: innermost enclosing loop — ours only at top level.
        None => nested.is_empty(),
        // Labeled: ours directly, harmless inside a nested loop, and any
        // other label resolves to a loop outside ours (exits us too).
        Some(t) => label == Some(t) || !nested.contains(&Some(t)),
    }
}

/// `a + b` for [`AffineExpr`] with checked arithmetic; zero-coefficient
/// terms are dropped.
fn affine_add(a: &AffineExpr, b: &AffineExpr) -> Option<AffineExpr> {
    let mut terms = a.terms.clone();
    for (event, coeff) in &b.terms {
        let entry = terms.entry(*event).or_insert(0);
        *entry = entry.checked_add(*coeff)?;
    }
    terms.retain(|_, c| *c != 0);
    Some(AffineExpr {
        constant: a.constant.checked_add(b.constant)?,
        terms,
    })
}

/// `-expr` for [`AffineExpr`].
fn affine_neg(expr: &AffineExpr) -> Option<AffineExpr> {
    Some(AffineExpr {
        constant: expr.constant.checked_neg()?,
        terms: expr
            .terms
            .iter()
            .map(|(e, c)| Some((*e, c.checked_neg()?)))
            .collect::<Option<_>>()?,
    })
}

/// `a - b` for [`AffineExpr`].
fn affine_sub(a: &AffineExpr, b: &AffineExpr) -> Option<AffineExpr> {
    affine_add(
        a,
        &AffineExpr {
            constant: b.constant.checked_neg()?,
            terms: b
                .terms
                .iter()
                .map(|(e, c)| Some((*e, c.checked_neg()?)))
                .collect::<Option<_>>()?,
        },
    )
}

/// `expr * k` for a constant `k`.
fn affine_scale(expr: &AffineExpr, k: i128) -> Option<AffineExpr> {
    Some(AffineExpr {
        constant: expr.constant.checked_mul(k)?,
        terms: expr
            .terms
            .iter()
            .map(|(e, c)| Some((*e, c.checked_mul(k)?)))
            .collect::<Option<_>>()?,
    })
}

/// Find the instruction producing `value` anywhere in `block` (recursive).
fn find_producer(block: &Block, value: ValueId) -> Option<&Instr> {
    for instr in &block.instrs {
        if instr.produces == Some(value) {
            return Some(instr);
        }
        let found = match &instr.kind {
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => find_producer(then_block, value)
                .or_else(|| else_block.as_ref().and_then(|b| find_producer(b, value))),
            InstrKind::Loop { body, .. } => find_producer(body, value),
            InstrKind::Match { arms, .. } => {
                arms.iter().find_map(|a| find_producer(&a.body, value))
            }
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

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
    if std::env::var_os("AC_DEBUG_CLOSURE").is_some() {
        for k in extras.keys() {
            if !agreed.contains(k)
                && matches!(k.projections.last(), Some(Projection::Field(3)))
                && extras.get(k).is_some_and(|e| e.closure_def.is_some())
            {
                eprintln!("XS_JOIN_DROP key={k:?} def={:?}", extras[k].closure_def);
            }
        }
    }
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
            } else if op.ends_with(":stdin") || (op.starts_with("handle:") && op.contains("stdin"))
            {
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

/// `(def path, generic args)` of a [`Type::Adt`], if any.
fn adt_parts(ty: &Type) -> Option<(&str, &[Type])> {
    match ty {
        Type::Adt { path, args } => Some((path.as_str(), args.as_slice())),
        _ => None,
    }
}
