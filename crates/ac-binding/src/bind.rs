//! Binding of a [`Trace`] against a [`ProblemSpec`] input schema
//! (design doc §6.2 binding, §6.3 conservative merge).
//!
//! # Cursor model
//!
//! Matching proceeds with a set of *symbolic cursors* — each cursor is a
//! stack of schema frames describing where in `spec.input` the next
//! consumption is expected. Every [`TraceNode`] is fed to *all* live
//! cursors and the resulting cursor set is the union of outcomes:
//!
//! - [`TraceNode::Seq`] feeds children in order.
//! - [`TraceNode::Choice`] feeds each arm to a clone of every cursor and
//!   unions the results — alternative paths keep alternative cursors
//!   (§6.3: never collapse to one possibly-wrong sequence). This applies
//!   recursively: a `Choice` nested inside a loop body or another arm is
//!   handled by the same cursor-set machinery.
//! - [`TraceNode::Repeat`] checks the symbolic trip provenance against the
//!   spec's `count` expression when the schema position is a
//!   [`Schema::Repeat`]/[`Schema::UntilEof`], then matches the body once.
//!   Loop-header cursors are *not* advanced past the repeat — repetition
//!   boundaries stay symbolic.
//! - [`TraceNode::Opaque`] does not move cursors but flags the report:
//!   bindings after an opaque-may-read are marked `conditional` because a
//!   hidden reader may have consumed input in between.
//! - [`TraceNode::BulkRead`] likewise does not advance the logical cursor
//!   — it consumes *bytes*; logical tokens come from later `Consume`
//!   events produced by split iterators over the buffer.
//! - A `ConsumeKind::Line` event that has child token events
//!   (`source_event == this event`, e.g. `lines().next()` followed by
//!   `split_whitespace`) is a *boundary only*: it does not advance the
//!   logical cursor — its content tokens do the binding.
//!
//! # Deliberate approximations
//!
//! - [`Schema::Choice`] discriminants are value-checked when the
//!   program-side `match` guards are statically classifiable (integer
//!   literals / wildcard); `if`-lowered choices and non-literal patterns
//!   stay [`MismatchKind::DiscriminantUnverified`]. Arm correspondence
//!   between trace arms and spec arms is kept as a cross-product
//!   (over-approximate, sound).
//! - [`Schema::Repeat`] bodies matched from *unrolled* flat consumes keep
//!   the repeat frame open; the cursor may also exit to following siblings
//!   — both continuations are kept, bounded by [`MAX_CURSORS`].
//! - [`Schema::RepeatUntil`] is approximated as `test_read` followed by a
//!   repeat-until-eof body; `stop_condition` is not evaluated.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use ac_analysis::{Assumption, Evidence, EvidenceKind, SourceSpan as AnalysisSpan};
use ac_frontend::SourceSpan;
use ac_spec::{Encoding, Expr, FactProvenance, ProblemSpec, Schema, SymbolId, VarRef};
use serde::{Deserialize, Serialize};

use crate::model::{AffineExpr, ArmGuard, ConsumeKind, TokenEncoding, Trace, TraceNode};
use crate::prov::{EventId, Prov};

/// Maximum live cursors; beyond this the excess are dropped and the
/// report is marked partial (never silently narrowed).
const MAX_CURSORS: usize = 16;
/// Maximum cursor stack depth.
const MAX_DEPTH: usize = 64;

// ---------------------------------------------------------------------------
// Report model
// ---------------------------------------------------------------------------

/// Overall result of binding a trace to a spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingStatus {
    /// Every consumption event bound to a spec symbol with no mismatches.
    Matched,
    /// Some events bound; gaps, mismatches, or conditional regions exist.
    Partial,
    /// The trace consumed input but nothing could be bound to the spec.
    Failed,
    /// Binding could not run (no trace, or spec input is [`Schema::Unknown`]).
    Unsupported,
}

/// One consumption event bound to a spec input symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbolBinding {
    /// Spec symbol id.
    pub symbol: SymbolId,
    /// Enclosing repeat index symbol ids, outermost first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub index: Vec<SymbolId>,
    /// The consumption event that produced the token.
    pub event: EventId,
    /// Token encoding of the consumption.
    pub encoding: TokenEncoding,
    /// IR span of the consuming call.
    pub ir_span: SourceSpan,
    /// Span of the call instruction in the interpreted (entry) function
    /// that led to this consumption — the caller-side anchor used for
    /// spec correlation against ac-resource `variable_spans` (#289).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_call_span: Option<SourceSpan>,
    /// Spec-side provenance of the symbol declaration, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_provenance: Option<FactProvenance>,
    /// `true` when the binding rests on unverified assumptions or follows
    /// an opaque region that may have consumed input.
    #[serde(default)]
    pub conditional: bool,
    /// Assumption ids the binding depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// A mismatch between trace consumption and spec expectation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mismatch {
    /// What kind of mismatch.
    pub kind: MismatchKind,
    /// Human-readable detail.
    pub detail: String,
    /// IR span involved, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ir_span: Option<SourceSpan>,
}

/// Mismatch classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MismatchKind {
    /// A consumption event had no spec expectation left (over-read).
    UnexpectedConsumption,
    /// Token encoding differs from the spec's declared encoding.
    EncodingMismatch,
    /// A spec `Repeat` count could not be verified against the program's
    /// symbolic trip provenance.
    TripUnverified,
    /// A spec `Choice` discriminant could not be value-checked.
    DiscriminantUnverified,
    /// Byte-level consumption has no spec-level representation.
    ByteConsume,
    /// Spec schema tail was never consumed (under-read).
    SpecTailUnconsumed,
}

/// How a `Repeat` trip check resolved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TripCheck {
    /// Loop instance id from the trace.
    pub instance: u32,
    /// Spec count expression key, when the schema position was a repeat.
    pub spec_count_key: Option<String>,
    /// Relation between program trip and spec count.
    pub relation: TripRelation,
    /// Detail.
    pub detail: String,
}

/// Trip-count verification result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TripRelation {
    /// Trip provenance resolves to the same symbol(s) as `count`.
    Exact,
    /// Trip is `Unknown` or structurally different — cannot verify.
    Unverified,
    /// Schema position was not a repeat at all.
    NotARepeat,
}

/// The binding report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BindingReport {
    /// Overall status.
    pub status: BindingStatus,
    /// Event → symbol bindings.
    pub bindings: Vec<SymbolBinding>,
    /// Mismatches found.
    pub mismatches: Vec<Mismatch>,
    /// Trip checks for `Repeat` nodes.
    pub trip_checks: Vec<TripCheck>,
    /// Number of distinct `Opaque{may_read}` regions encountered.
    pub opaque_reads: u64,
    /// Number of distinct output writes seen.
    pub writes: u64,
    /// Bulk reads seen.
    pub bulk_reads: u64,
    /// Evidence entries (rule applications + spec facts used).
    pub evidence: Vec<Evidence>,
    /// Assumptions the report depends on.
    pub assumptions: Vec<Assumption>,
    /// Entry call spans of *every* consume event in the trace —
    /// including choice discriminants and other reads no spec symbol
    /// binds. `bindings[*].entry_call_span` only covers spec-matched
    /// tokens; provenance correlation against ac-resource
    /// `variable_spans` needs the full set of input-read call sites.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry_call_spans: Vec<SourceSpan>,
    /// Free-form notes (cursor overflow, approximations).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl BindingReport {
    fn empty() -> Self {
        Self {
            status: BindingStatus::Unsupported,
            bindings: Vec::new(),
            mismatches: Vec::new(),
            trip_checks: Vec::new(),
            opaque_reads: 0,
            writes: 0,
            bulk_reads: 0,
            evidence: Vec::new(),
            assumptions: Vec::new(),
            entry_call_spans: Vec::new(),
            notes: Vec::new(),
        }
    }
}

/// Dedup'd entry call spans of all consume events in `trace`, in
/// deterministic (span) order. The effective anchor mirrors
/// [`crate::model::EventMeta::entry_call_span`]: the outermost inlined
/// call site, or the consuming instruction's own span when the read
/// happened in the root function's body.
fn trace_entry_call_spans(trace: &Trace) -> Vec<SourceSpan> {
    trace
        .events
        .iter()
        .map(|meta| meta.entry_call_span.unwrap_or(meta.span))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

/// One frame of a symbolic cursor.
#[derive(Debug, Clone)]
enum Frame {
    /// Ordered items; `next` is the index of the pending item.
    Seq { items: Vec<Schema>, next: usize },
    /// `Schema::Repeat` body, kept open across consumes (repetition is
    /// symbolic; exit is an alternative continuation).
    Repeat {
        body: Box<Schema>,
        index: Option<SymbolId>,
    },
    /// `Schema::UntilEof` body — same as repeat but never exits early.
    UntilEof { body: Box<Schema> },
    /// `Schema::Line` body — a physical line boundary was consumed; inner
    /// items follow as ordinary expects.
    Line { body: Box<Schema> },
    /// `Schema::Choice` awaiting its discriminant consume.
    ChoiceArms { arms: Vec<ac_spec::ChoiceArm> },
    /// `Schema::Unknown` — absorbs any consumption.
    Wildcard { note: String },
}

/// A symbolic cursor: stack of frames, innermost last.
type Cursor = Vec<Frame>;

/// Index-symbol path accumulated while inside repeat frames.
fn index_path(cursor: &Cursor) -> Vec<SymbolId> {
    cursor
        .iter()
        .filter_map(|f| match f {
            Frame::Repeat { index, .. } => index.clone(),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Binding driver
// ---------------------------------------------------------------------------

/// Bind `trace` (from [`crate::interpret::interpret_program`]) against
/// `spec.input`. Pure function — no IO, no global state.
#[must_use]
pub fn bind_trace(
    trace: &Trace,
    spec: &ProblemSpec,
    program_files: &[ac_frontend::SourceFile],
) -> BindingReport {
    if matches!(spec.input, Schema::Unknown { .. }) {
        let mut report = BindingReport::empty();
        report.entry_call_spans = trace_entry_call_spans(trace);
        report
            .notes
            .push("spec input schema is Unknown; binding unsupported".to_owned());
        return report;
    }

    let mut ctx = BindCtx {
        spec,
        events: &trace.events,
        report: BindingReport::empty(),
        cursors: Vec::new(),
        conditional: false,
        event_bindings: BTreeMap::new(),
        line_parents: HashSet::new(),
        seen_writes: HashSet::new(),
        seen_opaques: HashSet::new(),
        seen_bulk: HashSet::new(),
        pending_choices: Vec::new(),
    };
    ctx.report.entry_call_spans = trace_entry_call_spans(trace);
    // Line events that have child token events are boundary-only.
    for meta in &trace.events {
        if let Some(parent) = meta.source_event {
            ctx.line_parents.insert(parent);
        }
    }

    let initial = vec![Frame::Seq {
        items: vec![spec.input.clone()],
        next: 0,
    }];
    ctx.cursors = feed_one(&mut ctx, initial, &trace.root);

    // Discriminant consumes never matched by a program `match` (or matched
    // by an `if`-lowered choice) stay unverified.
    flush_pending_choices(&mut ctx);

    // Collect leftover schema tails. A tail is a *committed* under-read
    // only when every live cursor still owes spec input outside an open
    // repetition — pending items reachable solely through speculative
    // alternatives (open `Repeat`/`UntilEof` interiors, early-exit branch
    // cursors) are coverage notes, not mismatches (design doc §6.2:
    // 入力を全部読まない正当な解答もあり得るため、違い自体を誤りと断定しない).
    let mut committed_tails: HashSet<String> = HashSet::new();
    let mut speculative_tails: HashSet<String> = HashSet::new();
    let mut all_committed_tailed = !ctx.cursors.is_empty();
    for cursor in &ctx.cursors {
        let (committed, speculative) = remaining_parts(cursor);
        if committed.is_empty() {
            all_committed_tailed = false;
        } else {
            committed_tails.insert(committed.join(", "));
        }
        if !speculative.is_empty() {
            speculative_tails.insert(speculative.join(", "));
        }
    }
    if all_committed_tailed {
        for desc in committed_tails {
            ctx.report.mismatches.push(Mismatch {
                kind: MismatchKind::SpecTailUnconsumed,
                detail: format!("spec tail unconsumed: {desc}"),
                ir_span: None,
            });
        }
    } else {
        for desc in committed_tails.into_iter().chain(speculative_tails) {
            ctx.report.notes.push(format!(
                "spec tail unconsumed on some interpretations only: {desc}"
            ));
        }
    }

    // Dedup bindings (the same event may bind through several live
    // cursors) — keep first occurrence (trace order is preserved because
    // bindings are appended in feed order).
    let mut seen = HashSet::new();
    ctx.report
        .bindings
        .retain(|b| seen.insert((b.symbol.clone(), b.event, b.index.clone())));
    // Sort stably by event id for readability, then dedup mismatches/trips.
    ctx.report
        .bindings
        .sort_by_key(|b| (b.event, b.symbol.clone()));
    ctx.report
        .mismatches
        .sort_by(|a, b| (a.kind as u8, &a.detail).cmp(&(b.kind as u8, &b.detail)));
    ctx.report.mismatches.dedup();
    ctx.report
        .trip_checks
        .sort_by_key(|t| (t.instance, t.spec_count_key.clone()));
    ctx.report.trip_checks.dedup();

    // Status.
    let consumed_any = !ctx.report.bindings.is_empty();
    let clean = ctx.report.mismatches.is_empty() && ctx.report.opaque_reads == 0;
    ctx.report.status = if !consumed_any {
        BindingStatus::Failed
    } else if clean {
        BindingStatus::Matched
    } else {
        BindingStatus::Partial
    };

    // Evidence: one rule-application per binding + spec fact.
    for b in &ctx.report.bindings {
        ctx.report.evidence.push(Evidence {
            kind: EvidenceKind::RuleApplication,
            summary: format!("input event {} bound to symbol {}", b.event, b.symbol),
            span: Some(ir_to_analysis_span(&b.ir_span, program_files)),
        });
    }
    ctx.report.evidence.push(Evidence {
        kind: EvidenceKind::ProblemSpecFact,
        summary: format!("spec input schema bound (status {:?})", ctx.report.status),
        span: None,
    });

    ctx.report.assumptions = collect_assumptions(&ctx.report.bindings, trace);
    ctx.report
}

/// Assumptions referenced by bound events' metadata.
fn collect_assumptions(bindings: &[SymbolBinding], trace: &Trace) -> Vec<Assumption> {
    let mut out: Vec<Assumption> = Vec::new();
    for b in bindings {
        if let Some(meta) = trace.events.get(b.event as usize) {
            for a in &meta.assumptions {
                if !out.iter().any(|x| x.id == a.id) {
                    out.push(a.clone());
                }
            }
        }
    }
    out
}

/// Mutable binding state.
struct BindCtx<'a> {
    spec: &'a ProblemSpec,
    /// Event metadata table of the trace being bound.
    events: &'a [crate::model::EventMeta],
    report: BindingReport,
    /// Live cursors.
    cursors: Vec<Cursor>,
    /// `true` once an opaque-may-read region has been passed in feed order:
    /// subsequent bindings are conditional (a hidden reader may have
    /// consumed input). Monotonic — trace order is the only order we have.
    conditional: bool,
    /// Event → bound symbol ids (for trip-count comparison).
    event_bindings: BTreeMap<EventId, Vec<SymbolId>>,
    /// Line-consume event ids that have child token events
    /// (`source_event`), i.e. boundary-only lines.
    line_parents: HashSet<EventId>,
    /// Dedup keys for writes / opaque regions / bulk reads so parallel
    /// cursors don't multiply counts.
    seen_writes: HashSet<String>,
    seen_opaques: HashSet<String>,
    seen_bulk: HashSet<String>,
    /// Spec `Choice` discriminant consumes awaiting the program-side
    /// `match` guards that select their arms (#307).
    pending_choices: Vec<PendingChoice>,
}

/// A spec `Choice` discriminant consume whose value check is deferred
/// until the program's `match` guards are known.
struct PendingChoice {
    /// The consume event that read the discriminant.
    event: EventId,
    /// Source span of the consume (for diagnostics).
    span: SourceSpan,
    /// Spec arm discriminant values, when every arm value is an integer
    /// literal (`None` → the choice can never verify).
    values: Option<Vec<i128>>,
}

// ---------------------------------------------------------------------------
// Trace feeding (cursor-set)
// ---------------------------------------------------------------------------

/// Feed `node` starting from `cursor`; returns all resulting cursors.
fn feed_one(ctx: &mut BindCtx<'_>, cursor: Cursor, node: &TraceNode) -> Vec<Cursor> {
    match node {
        TraceNode::Seq { nodes } => {
            let mut cursors = vec![cursor];
            for n in nodes {
                cursors = feed_many(ctx, cursors, n);
                if cursors.is_empty() {
                    break;
                }
            }
            cursors
        }
        TraceNode::Choice { arms, .. } => {
            let mut out = Vec::new();
            for arm in arms {
                let mut cursors = vec![cursor.clone()];
                for n in arm {
                    cursors = feed_many(ctx, cursors, n);
                    if cursors.is_empty() {
                        break;
                    }
                }
                out.extend(cursors);
            }
            dedup_cap(ctx, &mut out);
            out
        }
        TraceNode::Consume { event } => consume_event(ctx, cursor, *event),
        TraceNode::Repeat {
            instance,
            span,
            trip,
            trip_expr,
            body,
        } => repeat_into(
            ctx,
            cursor,
            *instance,
            *span,
            trip,
            trip_expr.as_ref(),
            body,
        ),
        TraceNode::BulkRead { span, extent, .. } => {
            let key = format!("{span:?}:{extent:?}");
            if ctx.seen_bulk.insert(key) {
                ctx.report.bulk_reads += 1;
            }
            ctx.report.notes.push(format!(
                "bulk read ({extent:?}) consumes bytes; logical cursor unchanged"
            ));
            vec![cursor]
        }
        TraceNode::Write { span, contract, .. } => {
            let key = format!("{span:?}:{contract}");
            if ctx.seen_writes.insert(key) {
                ctx.report.writes += 1;
            }
            vec![cursor]
        }
        TraceNode::Opaque {
            span,
            may_read,
            detail,
            ..
        } => {
            if *may_read {
                let key = format!("{span:?}:{detail}");
                if ctx.seen_opaques.insert(key) {
                    ctx.report.opaque_reads += 1;
                    if std::env::var_os("AC_DEBUG_OPAQUE").is_some() {
                        eprintln!("OPAQUE_READ {detail} @ {span:?}");
                    }
                }
                ctx.conditional = true;
            }
            vec![cursor]
        }
    }
}

/// Feed `node` to every cursor in `cursors`; union the outcomes.
fn feed_many(ctx: &mut BindCtx<'_>, cursors: Vec<Cursor>, node: &TraceNode) -> Vec<Cursor> {
    // A program-side `match` resolves the oldest pending spec discriminant
    // once per node feed (not per cursor).
    if let TraceNode::Choice { guards, .. } = node {
        resolve_pending_choice(ctx, guards);
    }
    let mut out = Vec::new();
    for cursor in cursors {
        out.extend(feed_one(ctx, cursor, node));
    }
    dedup_cap(ctx, &mut out);
    out
}

/// Dedup cursors and enforce [`MAX_CURSORS`].
fn dedup_cap(ctx: &mut BindCtx<'_>, cursors: &mut Vec<Cursor>) {
    let mut deduped: Vec<Cursor> = Vec::new();
    for c in cursors.drain(..) {
        if !deduped.iter().any(|e| cursor_eq(e, &c)) {
            deduped.push(c);
        }
    }
    if deduped.len() > MAX_CURSORS {
        deduped.truncate(MAX_CURSORS);
        ctx.report.notes.push(format!(
            "cursor set exceeded {MAX_CURSORS}; excess alternatives dropped (partial)"
        ));
    }
    *cursors = deduped;
}

/// Resolve the oldest pending spec discriminant against the guards of
/// the program `match` just fed (#307).
///
/// Verification is static arm correspondence: simulating the `match` in
/// guard order, every spec arm value must resolve to a *distinct*
/// program arm — a `Literal` equal to the value, or a `Wildcard`. An
/// `Unknown` guard (non-literal pattern, `if`-lowered comparison) may
/// capture the value first, so its presence makes resolution fail.
/// Distinctness matters: `match t { 5 => .., _ => .. }` covers spec
/// values {1, 2} only through the shared wildcard arm, which cannot
/// distinguish them — the spec arm bodies would be cross-matched
/// regardless of the discriminant. The `Choice` schema itself asserts
/// the discriminant domain is the arm set, so program literal arms
/// outside the spec set are unreachable on spec-conforming input.
fn resolve_pending_choice(ctx: &mut BindCtx<'_>, guards: &[ArmGuard]) {
    let Some(pending) = ctx.pending_choices.first() else {
        return;
    };
    let verified = pending
        .values
        .as_ref()
        .is_some_and(|values| verify_arm_correspondence(values, guards));
    let pending = ctx.pending_choices.remove(0);
    if !verified {
        push_discriminant_unverified(ctx, &pending);
    }
}

/// Flush discriminant consumes that no program `match` ever resolved.
fn flush_pending_choices(ctx: &mut BindCtx<'_>) {
    let pending = std::mem::take(&mut ctx.pending_choices);
    for p in &pending {
        push_discriminant_unverified(ctx, p);
    }
}

fn push_discriminant_unverified(ctx: &mut BindCtx<'_>, pending: &PendingChoice) {
    ctx.report.mismatches.push(Mismatch {
        kind: MismatchKind::DiscriminantUnverified,
        detail: format!(
            "choice discriminant consumed ({} arms) without value check",
            pending.values.as_ref().map_or(0, Vec::len)
        ),
        ir_span: Some(pending.span),
    });
}

/// Whether `guards` (in match order) select a distinct arm for every
/// spec discriminant value. See [`resolve_pending_choice`].
fn verify_arm_correspondence(values: &[i128], guards: &[ArmGuard]) -> bool {
    if values.is_empty() {
        return false;
    }
    let mut resolved = Vec::with_capacity(values.len());
    'values: for v in values {
        for (idx, g) in guards.iter().enumerate() {
            match g {
                ArmGuard::Literal(x) if x == v => {
                    resolved.push(idx);
                    continue 'values;
                }
                ArmGuard::Wildcard => {
                    resolved.push(idx);
                    continue 'values;
                }
                // An unknown-pattern arm may capture `v`; bail unless a
                // later literal/wildcard is unreachable anyway — the
                // conservative answer is failure.
                ArmGuard::Unknown => return false,
                ArmGuard::Literal(_) => {}
            }
        }
        // No arm can select `v`.
        return false;
    }
    // Every spec value must land on a different program arm; a shared
    // arm cannot distinguish the spec's discriminated bodies.
    let mut deduped = resolved.clone();
    deduped.sort_unstable();
    deduped.dedup();
    deduped.len() == resolved.len()
}

// ---------------------------------------------------------------------------
// Consume matching
// ---------------------------------------------------------------------------

/// Feed one `Consume` event to a cursor.
fn consume_event(ctx: &mut BindCtx<'_>, cursor: Cursor, event: EventId) -> Vec<Cursor> {
    let Some(meta) = ctx.events.get(event as usize).cloned() else {
        ctx.report.mismatches.push(Mismatch {
            kind: MismatchKind::UnexpectedConsumption,
            detail: format!("consume event {event} has no metadata"),
            ir_span: None,
        });
        return vec![cursor];
    };

    // Boundary-only line: a `lines().next()` whose content is consumed via
    // child token events (`source_event == this event`) does not advance
    // the logical cursor. It still "matches" a pending `Schema::Line`
    // wrapper if present.
    if matches!(meta.kind, ConsumeKind::Line) && ctx.line_parents.contains(&event) {
        let mut c = cursor;
        descend_line_boundary(ctx, &mut c, &meta);
        return vec![c];
    }

    let conditional = ctx.conditional || !meta.assumptions.is_empty();
    let mut out = Vec::new();
    consume_into(ctx, cursor.clone(), event, &meta, conditional, &mut out);
    if out.is_empty() {
        ctx.report.mismatches.push(Mismatch {
            kind: MismatchKind::UnexpectedConsumption,
            detail: format!(
                "consumption {:?} at {:?} had no spec expectation",
                meta.kind, meta.span
            ),
            ir_span: Some(meta.span),
        });
        // The cursor cannot account for this consumption: every trace
        // event is real input, so this interpretation is invalid. Drop
        // it instead of zombie-retrying at a stale position (which used
        // to leave phantom pending tails and misplace later binds).
        return Vec::new();
    }
    dedup_cap(ctx, &mut out);
    out
}

/// For a boundary-only line consume: if the pending schema node is
/// [`Schema::Line`], descend into its body; otherwise leave the cursor
/// unchanged (the child tokens will bind).
fn descend_line_boundary(
    ctx: &mut BindCtx<'_>,
    cursor: &mut Cursor,
    meta: &crate::model::EventMeta,
) {
    normalize_cursor(cursor);
    if let Some(Schema::Line { body, .. }) = pending_schema(cursor) {
        consume_pending(cursor);
        cursor.extend(frames_for_schema(&body, None));
        ctx.report
            .notes
            .push("line-boundary consumption matched Schema::Line; tokens bind inside".to_owned());
        let _ = meta;
    }
}

/// Try to consume `meta` (event `event`) starting at `cursor`; push
/// resulting cursors into `out`.
fn consume_into(
    ctx: &mut BindCtx<'_>,
    mut cursor: Cursor,
    event: EventId,
    meta: &crate::model::EventMeta,
    conditional: bool,
    out: &mut Vec<Cursor>,
) {
    if cursor.len() > MAX_DEPTH {
        return;
    }
    loop {
        let Some(frame) = cursor.last().cloned() else {
            // This continuation is exhausted: it simply produces no
            // outcome. A genuine over-read is reported once by
            // [`consume_event`] when *every* continuation of the cursor
            // fails — speculative branches (repeat-exit alternatives,
            // choice arms) must not each record a mismatch.
            return;
        };
        match frame {
            Frame::Seq { items, next } => {
                if next < items.len() {
                    let node = items[next].clone();
                    match consume_schema_node(ctx, &mut cursor, node, event, meta, conditional, out)
                    {
                        Control::Continue => continue,
                        Control::Done => return,
                    }
                }
                cursor.pop();
            }
            Frame::Repeat { body, index } => {
                // Two continuations: consume inside the body, or exit the
                // repeat to whatever follows.
                let mut exited = cursor.clone();
                exited.pop();
                consume_into(ctx, exited, event, meta, conditional, out);
                let mut inside = cursor.clone();
                inside.extend(frames_for_schema(&body, index.clone()));
                consume_into(ctx, inside, event, meta, conditional, out);
                return;
            }
            Frame::UntilEof { body } => {
                let mut inside = cursor.clone();
                inside.extend(frames_for_schema(&body, None));
                consume_into(ctx, inside, event, meta, conditional, out);
                return;
            }
            Frame::Line { body } => {
                if meta.kind == ConsumeKind::Line {
                    // The physical line was consumed; its content items
                    // are expected next. Replace the Line frame with
                    // the body frames.
                    cursor.pop();
                    cursor.extend(frames_for_schema(&body, None));
                    ctx.report
                        .notes
                        .push("line consume matched Schema::Line body".to_owned());
                    out.push(cursor);
                    return;
                }
                let mut inside = cursor.clone();
                inside.extend(frames_for_schema(&body, None));
                consume_into(ctx, inside, event, meta, conditional, out);
                return;
            }
            Frame::ChoiceArms { arms } => {
                // The consume is the discriminant: not bound to a symbol.
                // The value check is deferred — the program's `match`
                // guards arrive with the following `Choice` trace node
                // and decide whether arm correspondence verifies (#307).
                // Dedup by event: parallel cursors see the same consume.
                if !ctx.pending_choices.iter().any(|p| p.event == event) {
                    let values: Option<Vec<i128>> = arms.iter().map(|a| a.value.as_int()).collect();
                    ctx.pending_choices.push(PendingChoice {
                        event,
                        span: meta.span,
                        values,
                    });
                }
                cursor.pop();
                for arm in &arms {
                    let mut c = cursor.clone();
                    c.extend(frames_for_schema(&arm.body, None));
                    out.push(c);
                }
                return;
            }
            Frame::Wildcard { .. } => {
                cursor.pop();
                out.push(cursor);
                return;
            }
        }
    }
}

/// Result of trying to match one schema node against the pending consume.
enum Control {
    Continue,
    Done,
}

/// Try to satisfy `node` (the pending item of a Seq frame) with the
/// consume `meta`. On success pushes resulting cursors to `out` and
/// returns [`Control::Done`]; on "descend into composite" returns
/// [`Control::Continue`] after pushing the frame.
fn consume_schema_node(
    ctx: &mut BindCtx<'_>,
    cursor: &mut Cursor,
    node: Schema,
    event: EventId,
    meta: &crate::model::EventMeta,
    conditional: bool,
    out: &mut Vec<Cursor>,
) -> Control {
    advance_seq_item(cursor);

    match node {
        Schema::Scalar {
            symbol,
            encoding,
            provenance,
        } => {
            if meta.kind == ConsumeKind::Byte {
                ctx.report.mismatches.push(Mismatch {
                    kind: MismatchKind::ByteConsume,
                    detail: "byte consumption has no spec token representation".to_owned(),
                    ir_span: Some(meta.span),
                });
            } else {
                if let Some(note) = encoding_note(meta.kind, encoding) {
                    ctx.report.mismatches.push(Mismatch {
                        kind: MismatchKind::EncodingMismatch,
                        detail: format!("symbol {symbol}: {note}"),
                        ir_span: Some(meta.span),
                    });
                }
                let index = index_path(cursor);
                ctx.report.bindings.push(SymbolBinding {
                    symbol: symbol.clone(),
                    index: index.clone(),
                    event,
                    encoding: token_encoding_of(meta.kind),
                    ir_span: meta.span,
                    entry_call_span: meta.entry_call_span,
                    spec_provenance: provenance,
                    conditional,
                    assumptions: meta.assumptions.iter().map(|a| a.id.clone()).collect(),
                });
                ctx.event_bindings.entry(event).or_default().push(symbol);
            }
            out.push(cursor.clone());
            Control::Done
        }
        Schema::Record { fields, .. } | Schema::Sequence { items: fields, .. } => {
            cursor.push(Frame::Seq {
                items: fields,
                next: 0,
            });
            Control::Continue
        }
        Schema::Repeat {
            count: _,
            index,
            body,
            ..
        } => {
            cursor.push(Frame::Repeat { body, index });
            Control::Continue
        }
        Schema::Choice { arms, .. } => {
            cursor.push(Frame::ChoiceArms { arms });
            Control::Continue
        }
        Schema::Line { body, .. } => {
            if matches!(meta.kind, ConsumeKind::Line) {
                // Whole-line consume: the boundary is consumed; the body
                // items are expected from child token events (or bind the
                // whole line when the body is a single scalar).
                cursor.push(Frame::Line { body });
            } else {
                // Token inside a line: descend.
                cursor.extend(frames_for_schema(&body, None));
            }
            Control::Continue
        }
        Schema::UntilEof { body, .. } => {
            cursor.push(Frame::UntilEof { body });
            Control::Continue
        }
        Schema::RepeatUntil {
            test_read, body, ..
        } => {
            // Approximation: test_read then repeat-until-eof body.
            cursor.push(Frame::UntilEof { body });
            cursor.push(Frame::Seq {
                items: vec![test_read.as_ref().clone()],
                next: 0,
            });
            Control::Continue
        }
        Schema::Unknown { .. } => {
            cursor.push(Frame::Wildcard {
                note: "spec Unknown node".to_owned(),
            });
            Control::Continue
        }
    }
}

/// Advance the pending item of the top `Seq` frame.
fn advance_seq_item(cursor: &mut Cursor) {
    if let Some(Frame::Seq { next, .. }) = cursor.last_mut() {
        *next += 1;
    }
}

/// Map a [`Schema`] to its cursor frames (for repeat/choice bodies).
/// Most nodes need one frame; [`Schema::RepeatUntil`] expands to two
/// (test-read sequence over an until-eof body).
fn frames_for_schema(schema: &Schema, index: Option<SymbolId>) -> Vec<Frame> {
    match schema {
        Schema::Scalar { .. } => vec![Frame::Seq {
            items: vec![schema.clone()],
            next: 0,
        }],
        Schema::Record { fields, .. } | Schema::Sequence { items: fields, .. } => {
            vec![Frame::Seq {
                items: fields.clone(),
                next: 0,
            }]
        }
        Schema::Repeat {
            body, index: idx, ..
        } => vec![Frame::Repeat {
            body: body.clone(),
            index: idx.clone().or(index),
        }],
        Schema::Choice { arms, .. } => vec![Frame::ChoiceArms { arms: arms.clone() }],
        Schema::Line { body, .. } => vec![Frame::Line { body: body.clone() }],
        Schema::UntilEof { body, .. } => vec![Frame::UntilEof { body: body.clone() }],
        Schema::RepeatUntil {
            test_read, body, ..
        } => vec![
            Frame::UntilEof { body: body.clone() },
            Frame::Seq {
                items: vec![test_read.as_ref().clone()],
                next: 0,
            },
        ],
        Schema::Unknown { note, .. } => vec![Frame::Wildcard { note: note.clone() }],
    }
}

// ---------------------------------------------------------------------------
// Repeat matching
// ---------------------------------------------------------------------------

/// Feed an input-free `Repeat` body without touching the cursor.
///
/// The loop cannot be the spec's input repetition, so it must not claim
/// the pending `Repeat` position (a compute-only `for i in 0..n` ahead of
/// the real reader would otherwise steal the spec repeat and misplace
/// every later loop — measured on the RA2-5 corpus). The body is still
/// fed so `Opaque{may_read}` regions inside it keep marking later
/// bindings conditional and nested consuming loops are checked normally;
/// the cursor itself is left untouched and no trip mismatch is recorded —
/// there is no input trip to verify.
fn feed_input_free_repeat(
    ctx: &mut BindCtx<'_>,
    cursor: Cursor,
    body: &[TraceNode],
) -> Vec<Cursor> {
    let mut out = vec![cursor];
    for n in body {
        out = feed_many(ctx, out, n);
        if out.is_empty() {
            break;
        }
    }
    out
}

/// Match a `Repeat` trace node against one cursor; returns outcomes.
fn repeat_into(
    ctx: &mut BindCtx<'_>,
    mut cursor: Cursor,
    instance: u32,
    span: SourceSpan,
    trip: &Prov,
    trip_expr: Option<&AffineExpr>,
    body: &[TraceNode],
) -> Vec<Cursor> {
    normalize_cursor(&mut cursor);
    let Some(node) = pending_schema(&cursor) else {
        return vec![cursor];
    };
    if !nodes_read_input(body) {
        return feed_input_free_repeat(ctx, cursor, body);
    }
    match node {
        Schema::Repeat {
            count,
            index,
            body: spec_body,
            ..
        } => {
            let relation = check_trip(ctx, trip, trip_expr, &count);
            ctx.report.trip_checks.push(TripCheck {
                instance,
                spec_count_key: Some(count.key()),
                relation,
                detail: format!("repeat {instance} vs count {}", count.key()),
            });
            if relation == TripRelation::Unverified {
                ctx.report.mismatches.push(Mismatch {
                    kind: MismatchKind::TripUnverified,
                    detail: format!(
                        "repeat {instance}: trip {:?} not verified against count {}",
                        trip,
                        count.key()
                    ),
                    ir_span: Some(span),
                });
            }
            // Consume the schema Repeat position itself (symbolic
            // boundary, not a token), push the repeat frame, feed the
            // body once.
            consume_pending(&mut cursor);
            cursor.push(Frame::Repeat {
                body: spec_body,
                index,
            });
            let mut working = vec![cursor.clone()];
            for n in body {
                working = feed_many(ctx, working, n);
                if working.is_empty() {
                    break;
                }
            }
            // Close the repeat for the sequential continuation: pop our
            // Repeat frame (body descent is symmetric, so it is on top).
            let mut closed: Vec<Cursor> = working
                .into_iter()
                .map(|mut c| {
                    if matches!(c.last(), Some(Frame::Repeat { .. })) {
                        c.pop();
                    }
                    c
                })
                .collect();
            // Also keep the still-open variant: flat consumes that
            // continue the repetition pattern can still match the body.
            let mut open = vec![cursor.clone()];
            for n in body {
                open = feed_many(ctx, open, n);
                if open.is_empty() {
                    break;
                }
            }
            closed.extend(open);
            dedup_cap(ctx, &mut closed);
            closed
        }
        Schema::UntilEof {
            body: spec_body, ..
        } => {
            ctx.report.trip_checks.push(TripCheck {
                instance,
                spec_count_key: None,
                relation: TripRelation::Unverified,
                detail: format!("repeat {instance} vs UntilEof (assumed)"),
            });
            consume_pending(&mut cursor);
            cursor.push(Frame::UntilEof {
                body: spec_body.clone(),
            });
            let mut out = vec![cursor];
            for n in body {
                out = feed_many(ctx, out, n);
                if out.is_empty() {
                    break;
                }
            }
            out
        }
        _ => {
            if let Some(out) = try_unrolled_repeat(ctx, cursor.clone(), instance, trip_expr, body) {
                return out;
            }
            repeat_into_nonrepeat(ctx, cursor, instance, span, body)
        }
    }
}

/// Number of `Consume` events one iteration of `nodes` performs.
/// Returns `None` when the count is not statically determined: a nested
/// `Repeat` whose body reads input with a non-constant trip, or `Choice`
/// arms that disagree. Input-free nested control flow contributes `0`;
/// [`TraceNode::BulkRead`] consumes bytes, not logical tokens, and also
/// contributes `0`.
fn body_consume_count(nodes: &[TraceNode]) -> Option<usize> {
    let mut count = 0usize;
    for n in nodes {
        match n {
            TraceNode::Consume { .. } => count += 1,
            TraceNode::Seq { nodes } => count += body_consume_count(nodes)?,
            TraceNode::Repeat {
                trip_expr, body, ..
            } => {
                let inner = body_consume_count(body)?;
                if inner == 0 {
                    continue;
                }
                let expr = trip_expr.as_ref()?;
                if !expr.terms.is_empty() || expr.constant < 0 {
                    return None;
                }
                count += usize::try_from(expr.constant).ok()? * inner;
            }
            TraceNode::Choice { arms, .. } => {
                let mut arm_counts = arms.iter().map(|a| body_consume_count(a));
                let first = arm_counts.next()??;
                if arm_counts.any(|c| c != Some(first)) {
                    return None;
                }
                count += first;
            }
            _ => {}
        }
    }
    Some(count)
}

/// Count of consecutive [`Schema::Scalar`] items pending at the
/// cursor's innermost sequence position. `None` when the pending
/// position is not a flat sequence of scalars (repeat body, choice
/// discriminant, wildcard, exhausted cursor, ...).
fn pending_scalar_run(cursor: &Cursor) -> Option<usize> {
    for frame in cursor.iter().rev() {
        match frame {
            Frame::Seq { items, next } => {
                if *next >= items.len() {
                    continue;
                }
                let mut run = 0usize;
                for item in &items[*next..] {
                    if matches!(item, Schema::Scalar { .. }) {
                        run += 1;
                    } else {
                        break;
                    }
                }
                return (run > 0).then_some(run);
            }
            _ => return None,
        }
    }
    None
}

/// Match a trace `Repeat` against an *unrolled* spec position: a run of
/// consecutive [`Schema::Scalar`] items (e.g. `S_1 S_2 … S_5`) with no
/// `Repeat` node. When the interpreter recovered a constant trip and
/// `run == trip × consumes-per-iteration`, the trip verifies `Exact`
/// and the body is fed once per iteration so every spec symbol binds
/// to the loop's call-site events.
///
/// Returns `None` when the position is not an unrolled scalar run or
/// the trip is not a matching constant — the caller falls back to
/// [`repeat_into_nonrepeat`].
fn try_unrolled_repeat(
    ctx: &mut BindCtx<'_>,
    cursor: Cursor,
    instance: u32,
    trip_expr: Option<&AffineExpr>,
    body: &[TraceNode],
) -> Option<Vec<Cursor>> {
    let run = pending_scalar_run(&cursor)?;
    let per_iter = body_consume_count(body)?;
    if per_iter == 0 {
        return None;
    }
    let expr = trip_expr?;
    if !expr.terms.is_empty() {
        return None;
    }
    let trip = usize::try_from(expr.constant).ok()?;
    if trip == 0 || run != trip * per_iter {
        return None;
    }
    ctx.report.trip_checks.push(TripCheck {
        instance,
        spec_count_key: Some(format!("unrolled:{trip}")),
        relation: TripRelation::Exact,
        detail: format!(
            "repeat {instance} vs unrolled scalar run of {run} (trip {trip} × {per_iter})"
        ),
    });
    let mut out = vec![cursor];
    for _ in 0..trip {
        for n in body {
            out = feed_many(ctx, out, n);
            if out.is_empty() {
                return Some(out);
            }
        }
    }
    Some(out)
}

/// Handle a `Repeat` trace node whose pending spec position is not a
/// `Repeat`/`UntilEof`: feed the body against the continuation
/// (best-effort bindings) and record `trip_unverified` — but only when
/// the position is *committed*.
///
/// Inside an open `Repeat`/`UntilEof` frame the cursor is a speculative
/// continuation ("the repetition may still be open"), so a loop landing
/// there is not evidence of a real mismatch — the committed sibling
/// cursors report it if every path agrees. Input-free loops never reach
/// here; they return early via [`feed_input_free_repeat`].
fn repeat_into_nonrepeat(
    ctx: &mut BindCtx<'_>,
    cursor: Cursor,
    instance: u32,
    span: SourceSpan,
    body: &[TraceNode],
) -> Vec<Cursor> {
    if !cursor
        .iter()
        .any(|f| matches!(f, Frame::Repeat { .. } | Frame::UntilEof { .. }))
    {
        ctx.report.mismatches.push(Mismatch {
            kind: MismatchKind::TripUnverified,
            detail: format!("repeat {instance}: spec position is not a repeat"),
            ir_span: Some(span),
        });
    }
    let mut out = vec![cursor];
    for n in body {
        out = feed_many(ctx, out, n);
        if out.is_empty() {
            break;
        }
    }
    out
}

/// Descend through pending `Sequence`/`Record` wrappers so the innermost
/// *interesting* schema node is on top.
fn normalize_cursor(cursor: &mut Cursor) {
    loop {
        match pending_schema(cursor) {
            Some(Schema::Sequence { items, .. }) => {
                advance_pending_item(cursor);
                cursor.push(Frame::Seq { items, next: 0 });
            }
            Some(Schema::Record { fields, .. }) => {
                advance_pending_item(cursor);
                cursor.push(Frame::Seq {
                    items: fields,
                    next: 0,
                });
            }
            _ => break,
        }
    }
}

/// Advance the pending item of the innermost non-exhausted `Seq` frame.
fn advance_pending_item(cursor: &mut Cursor) {
    for frame in cursor.iter_mut().rev() {
        if let Frame::Seq { items, next } = frame {
            if *next < items.len() {
                *next += 1;
                return;
            }
        }
    }
}

/// The innermost pending [`Schema`] of a cursor, looking through Seq
/// frames' pending item. `None` when the cursor is exhausted or a
/// discriminant is pending.
fn pending_schema(cursor: &Cursor) -> Option<Schema> {
    for frame in cursor.iter().rev() {
        match frame {
            Frame::Seq { items, next } => {
                if *next < items.len() {
                    return Some(items[*next].clone());
                }
            }
            Frame::Repeat { body, .. } | Frame::UntilEof { body } | Frame::Line { body } => {
                return Some((**body).clone());
            }
            Frame::ChoiceArms { .. } => return None,
            Frame::Wildcard { .. } => {
                return Some(Schema::Unknown {
                    note: String::new(),
                    evidence: Vec::new(),
                    provenance: None,
                });
            }
        }
    }
    None
}

/// Consume the pending schema node without a trace event (the `Repeat`
/// trace node "consumes" the schema `Repeat` position — the repetition
/// boundary is symbolic, not a token).
fn consume_pending(cursor: &mut Cursor) {
    loop {
        match cursor.last_mut() {
            Some(Frame::Seq { items, next }) => {
                if *next < items.len() {
                    *next += 1;
                    return;
                }
                cursor.pop();
            }
            _ => return,
        }
    }
}

/// Whether `nodes` can consume logical input or bulk bytes — the subtree
/// contains a [`TraceNode::Consume`] or [`TraceNode::BulkRead`].
///
/// `Opaque{may_read}` is deliberately *not* counted: uncontracted calls
/// are conservatively may-read but produce no bindable token events, and
/// letting compute loops claim spec `Repeat` positions on that basis
/// misplaces the cursor (the RA2-5 corpus failure this guards against).
pub(crate) fn nodes_read_input(nodes: &[TraceNode]) -> bool {
    nodes.iter().any(|n| match n {
        TraceNode::Consume { .. } | TraceNode::BulkRead { .. } => true,
        TraceNode::Seq { nodes } => nodes_read_input(nodes),
        TraceNode::Choice { arms, .. } => arms.iter().any(|a| nodes_read_input(a)),
        TraceNode::Repeat { body, .. } => nodes_read_input(body),
        _ => false,
    })
}

/// Compare a `Repeat` trip provenance with a spec count expression.
fn check_trip(
    ctx: &mut BindCtx<'_>,
    trip: &Prov,
    trip_expr: Option<&AffineExpr>,
    count: &Expr,
) -> TripRelation {
    // When the interpreter recovered the trip's affine form, compare it
    // exactly: constants and per-event coefficients must match the spec
    // count's affine normal form.
    if let Some(expr) = trip_expr {
        return check_trip_affine(ctx, expr, count);
    }
    // Collect symbols the trip prov depends on via recorded bindings.
    let mut symbols: Vec<SymbolId> = Vec::new();
    for ev in trip.events() {
        if let Some(bound) = ctx.event_bindings.get(&ev) {
            for s in bound {
                if !symbols.contains(s) {
                    symbols.push(s.clone());
                }
            }
        }
    }
    // The trip provenance records *which input symbol(s)* a count derives
    // from — scalar arithmetic on a single input value collapses in the
    // [`Prov`] lattice, so only a count that reduces to exactly one
    // variable verifies. Affine normalization covers the extractor's
    // canonical spellings (`add(int:-1,int:1,var:N)` ≡ `N`, `N-1`, ...);
    // any nonzero constant offset or non-unit coefficient stays
    // `Unverified` because the trip side cannot distinguish `n` from
    // `n-1` or `2*n`.
    let Some((constant, vars)) = affine_count(count) else {
        return TripRelation::Unverified;
    };
    if constant != 0 || vars.len() != 1 || vars[0].1 != 1 {
        return TripRelation::Unverified;
    }
    let v = &vars[0].0;
    if symbols.len() == 1 {
        let sym = ctx.spec.symbols.iter().find(|s| s.id == symbols[0]);
        if let Some(sym) = sym {
            if v.display() == sym.display || v.base == sym.display {
                return TripRelation::Exact;
            }
        }
    }
    TripRelation::Unverified
}

/// Exact trip check using the interpreter-recovered [`AffineExpr`]: the
/// constant and every `(event → symbol)` coefficient must match the spec
/// count's affine normal form, bijectively.
fn check_trip_affine(ctx: &BindCtx<'_>, expr: &AffineExpr, count: &Expr) -> TripRelation {
    let Some((constant, vars)) = affine_count(count) else {
        return TripRelation::Unverified;
    };
    if constant != expr.constant || vars.len() != expr.terms.len() {
        return TripRelation::Unverified;
    }
    // Match each spec variable to a distinct program term whose consume
    // event is bound to a symbol with the same display identity.
    let mut used = vec![false; expr.terms.len()];
    'vars: for (v, coeff) in &vars {
        for (idx, (event, term_coeff)) in expr.terms.iter().enumerate() {
            if used[idx] || term_coeff != coeff {
                continue;
            }
            let Some(bound) = ctx.event_bindings.get(event) else {
                continue;
            };
            let matched = bound.iter().any(|sid| {
                ctx.spec
                    .symbols
                    .iter()
                    .any(|s| s.id == *sid && (v.display() == s.display || v.base == s.display))
            });
            if matched {
                used[idx] = true;
                continue 'vars;
            }
        }
        return TripRelation::Unverified;
    }
    if used.iter().all(|u| *u) {
        TripRelation::Exact
    } else {
        TripRelation::Unverified
    }
}

/// Affine normal form of a count expression: `(constant,
/// [(var, coefficient)])` over [`Expr::Var`] leaves with `i128`
/// coefficients. Returns `None` for non-affine shapes (products of
/// variables, powers, `min`/`max`, sums, non-exact division, ...).
fn affine_count(expr: &Expr) -> Option<(i128, Vec<(VarRef, i128)>)> {
    match expr {
        Expr::Int(_) => expr.as_int().map(|v| (v, Vec::new())),
        Expr::Var(v) => Some((0, vec![(v.clone(), 1)])),
        Expr::Neg(e) => affine_count(e).and_then(|(c, vars)| {
            let vars = vars
                .into_iter()
                .map(|(v, k)| Some((v, k.checked_neg()?)))
                .collect::<Option<Vec<_>>>()?;
            Some((c.checked_neg()?, vars))
        }),
        Expr::Add(xs) => {
            let mut acc = (0i128, Vec::<(VarRef, i128)>::new());
            for x in xs {
                let (c, vars) = affine_count(x)?;
                acc.0 = acc.0.checked_add(c)?;
                for (v, k) in vars {
                    match acc.1.iter_mut().find(|(u, _)| *u == v) {
                        Some((_, uk)) => *uk = uk.checked_add(k)?,
                        None => acc.1.push((v, k)),
                    }
                }
            }
            acc.1.retain(|(_, k)| *k != 0);
            Some(acc)
        }
        Expr::Mul(xs) => {
            // Affine only when at most one factor is non-constant; that
            // factor must itself be affine (constant multiple distributes).
            let mut scale = 1i128;
            let mut affine_factor: Option<(i128, Vec<(VarRef, i128)>)> = None;
            for x in xs {
                if let Some(v) = x.as_int() {
                    scale = scale.checked_mul(v)?;
                } else {
                    if affine_factor.is_some() {
                        return None;
                    }
                    affine_factor = Some(affine_count(x)?);
                }
            }
            match affine_factor {
                None => Some((scale, Vec::new())),
                Some((c, vars)) => {
                    let vars = vars
                        .into_iter()
                        .map(|(v, k)| Some((v, k.checked_mul(scale)?)))
                        .collect::<Option<Vec<_>>>()?;
                    Some((c.checked_mul(scale)?, vars))
                }
            }
        }
        Expr::Div { lhs, rhs } => {
            // Only exact division by a nonzero integer constant keeps the
            // count affine over `i128` coefficients.
            let d = rhs.as_int()?;
            if d == 0 {
                return None;
            }
            let (c, vars) = affine_count(lhs)?;
            if c % d != 0 {
                return None;
            }
            let vars = vars
                .into_iter()
                .map(|(v, k)| if k % d != 0 { None } else { Some((v, k / d)) })
                .collect::<Option<Vec<_>>>()?;
            Some((c / d, vars))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Cheap structural equality for cursor dedup (debug rendering — schemas
/// are small and this only needs to be consistent within one run).
fn cursor_eq(a: &Cursor, b: &Cursor) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| frame_key(x) == frame_key(y))
}

fn frame_key(f: &Frame) -> String {
    match f {
        Frame::Seq { items, next } => format!("seq:{next}:{}", schema_key(items)),
        Frame::Repeat { body, index } => {
            format!("rep:{index:?}:{}", schema_key(std::slice::from_ref(body)))
        }
        Frame::UntilEof { body } => format!("eof:{}", schema_key(std::slice::from_ref(body))),
        Frame::Line { body } => format!("line:{}", schema_key(std::slice::from_ref(body))),
        Frame::ChoiceArms { arms } => format!("choice:{}", arms.len()),
        Frame::Wildcard { note } => format!("wild:{note}"),
    }
}

fn schema_key(items: &[Schema]) -> String {
    items
        .iter()
        .map(schema_one_key)
        .collect::<Vec<_>>()
        .join("|")
}

fn schema_one_key(s: &Schema) -> String {
    match s {
        Schema::Scalar { symbol, .. } => format!("scalar:{symbol}"),
        Schema::Record { fields, .. } | Schema::Sequence { items: fields, .. } => {
            format!("seq{}", fields.len())
        }
        Schema::Repeat { count, .. } => format!("repeat:{}", count.key()),
        Schema::Choice { arms, .. } => format!("choice{}", arms.len()),
        Schema::Line { .. } => "line".to_owned(),
        Schema::UntilEof { .. } => "eof".to_owned(),
        Schema::RepeatUntil { .. } => "repeatuntil".to_owned(),
        Schema::Unknown { .. } => "unknown".to_owned(),
    }
}

/// Remaining unconsumed schema description for a cursor, split into
/// `(committed, speculative)` parts.
///
/// Frames are walked outermost→innermost. Once an open [`Frame::Repeat`]
/// or [`Frame::UntilEof`] is seen, every *inner* frame's pending items
/// are speculative: they are reachable only while the repetition is
/// still open (more iterations, or an early-exit branch cursor that
/// never closed it). Pending items in frames *outside* all open
/// repetitions — including `Seq` siblings that follow a repeat — are
/// committed: no live interpretation can reach them.
///
/// [`Frame::Line`] contributes nothing by itself: it is a boundary
/// wrapper whose body items are already reported by the inner `Seq`
/// frame, and the wrapper staying open after its body is consumed is
/// bookkeeping, not a pending expectation.
fn remaining_parts(cursor: &Cursor) -> (Vec<String>, Vec<String>) {
    let mut committed = Vec::new();
    let mut speculative = Vec::new();
    let mut inside_rep = false;
    for frame in cursor {
        match frame {
            Frame::Seq { items, next } => {
                let target = if inside_rep {
                    &mut speculative
                } else {
                    &mut committed
                };
                for item in items.iter().skip(*next) {
                    target.push(schema_one_key(item));
                }
            }
            Frame::Repeat { .. } | Frame::UntilEof { .. } => {
                inside_rep = true;
                speculative.push("open".to_owned());
            }
            Frame::ChoiceArms { arms } => {
                let target = if inside_rep {
                    &mut speculative
                } else {
                    &mut committed
                };
                target.push(format!("choice{}", arms.len()));
            }
            Frame::Line { .. } | Frame::Wildcard { .. } => {}
        }
    }
    (committed, speculative)
}

/// Encoding compatibility note between a consume kind and spec encoding.
fn encoding_note(kind: ConsumeKind, encoding: Encoding) -> Option<String> {
    match (kind, encoding) {
        (ConsumeKind::Token { encoding: te }, Encoding::Integer) => {
            if matches!(
                te,
                TokenEncoding::Whitespace | TokenEncoding::AsciiWhitespace
            ) {
                None
            } else {
                Some(format!("token encoding {te:?} vs spec Integer"))
            }
        }
        (ConsumeKind::Token { .. }, _) | (ConsumeKind::Line, Encoding::Line) => None,
        (ConsumeKind::Line, _) => Some("line consume vs non-line spec encoding".to_owned()),
        (ConsumeKind::Byte, _) => Some("byte consume vs spec token".to_owned()),
    }
}

fn token_encoding_of(kind: ConsumeKind) -> TokenEncoding {
    match kind {
        ConsumeKind::Token { encoding } => encoding,
        ConsumeKind::Line => TokenEncoding::Line,
        ConsumeKind::Byte => TokenEncoding::Byte,
    }
}

/// Convert an IR span to an analysis span using program file names.
fn ir_to_analysis_span(span: &SourceSpan, files: &[ac_frontend::SourceFile]) -> AnalysisSpan {
    let path = files
        .get(span.file.0 as usize)
        .map_or_else(|| format!("file:{}", span.file.0), |f| f.name.clone());
    AnalysisSpan {
        path,
        start: ac_analysis::Position {
            line: span.start.line,
            column: span.start.column,
            offset: None,
        },
        end: ac_analysis::Position {
            line: span.end.line,
            column: span.end.column,
            offset: None,
        },
    }
}
