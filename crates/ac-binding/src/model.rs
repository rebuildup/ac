//! Trace and report model for semantic binding (design doc §6.1–6.3).
//!
//! The interpreter ([`crate::interpret`]) walks a [`ac_frontend::Program`]
//! and produces a [`Trace`] — a tree mirroring the program's structured
//! control flow whose leaves are input-consumption, bulk-read, output-write,
//! and opaque-IO events. [`crate::bind`] then matches the trace against a
//! [`ac_spec::ProblemSpec`] input protocol using a symbolic cursor.
//!
//! Why a tree and not a flat event list: consumption inside `if`/`match`
//! arms and loop bodies is *not* unconditionally sequential. Keeping the
//! structure lets the binder apply §6.3's conservative merge — alternative
//! paths keep alternative cursors instead of being collapsed into one
//! possibly-wrong sequence.

use std::collections::BTreeMap;

use ac_analysis::Assumption;
use ac_frontend::SourceSpan;
use serde::{Deserialize, Serialize};

use crate::prov::{EventId, Prov};

/// Affine form of an integer expression over input-event leaves:
/// `constant + Σ terms[event]`. [`Prov`] collapses scalar arithmetic, so
/// it cannot distinguish a trip of `n` from `n - 1`; this expression —
/// recovered from the producer DAG — lets [`crate::bind`] verify `Repeat`
/// trips against spec count expressions exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffineExpr {
    /// Constant term.
    pub constant: i128,
    /// Coefficient per [`EventId`] leaf (consume event index).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub terms: BTreeMap<EventId, i128>,
}

impl AffineExpr {
    /// `constant` with no variable terms.
    #[must_use]
    pub fn constant(value: i128) -> Self {
        Self {
            constant: value,
            terms: BTreeMap::new(),
        }
    }

    /// The single consume event this expression denotes, when it is a
    /// bare `1 * event` with no constant or extra terms.
    #[must_use]
    pub fn single_event(&self) -> Option<EventId> {
        if self.constant != 0 || self.terms.len() != 1 {
            return None;
        }
        let (event, coeff) = self.terms.iter().next()?;
        (*coeff == 1).then_some(*event)
    }
}

/// How a logical input token is delimited (design doc §6.2.0: 物理バイト取得と
/// 論理トークン消費の分離).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenEncoding {
    /// `split_whitespace` / `is_whitespace` delimited (Unicode whitespace).
    Whitespace,
    /// `split_ascii_whitespace` delimited (ASCII whitespace only).
    AsciiWhitespace,
    /// Delimited by a specific character (`split(',')`, `split('\n')`).
    /// The delimiter is recorded for evidence; matching against spec
    /// encodings is conservative.
    Char(char),
    /// A line's worth of content consumed as one unit (`BufRead::lines`,
    /// `read_line` payload).
    Line,
    /// A single byte (`Read::bytes` / `Bytes::next` without token assembly).
    Byte,
    /// Token boundary could not be determined (unrecognized splitter or
    /// reader). Still an input consumption — just not byte/token precise.
    Unknown,
}

/// What an input-consumption event consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConsumeKind {
    /// One logical token (whitespace/char/line-delimited unit).
    Token {
        /// Delimiter encoding.
        encoding: TokenEncoding,
    },
    /// One physical line including its terminator semantics.
    Line,
    /// One raw byte.
    Byte,
}

/// Where the consumed bytes physically came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConsumeOrigin {
    /// Directly from the stdin stream (streaming readers: `bytes()`,
    /// `read_line`, `lines`, token chains over `StdinLock`).
    StdinStream,
    /// From a buffer holding (a prefix of) the whole input
    /// (`read_to_string`/`read_to_end` bulk reads).
    WholeInputBuffer,
    /// From a per-line buffer produced by a [`ConsumeKind::Line`] event —
    /// e.g. `split_whitespace` over a `lines().next()` string. Carries the
    /// parent line event id.
    LineBuffer {
        /// The line-consumption event this buffer came from.
        line_event: EventId,
    },
    /// The producing reader/buffer could not be identified.
    Unknown,
}

/// Static metadata for one consumption event (the leaf payload of
/// [`TraceNode::Consume`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventMeta {
    /// What was consumed.
    pub kind: ConsumeKind,
    /// Where the bytes came from.
    pub origin: ConsumeOrigin,
    /// Source span of the consuming call/instruction.
    pub span: SourceSpan,
    /// Span of the outermost inlined call instruction — the call site in
    /// the interpreted (root) function. `None` when the consumption was
    /// produced directly in that function's own body. Gives spec
    /// correlation a caller-side anchor matching ac-resource's
    /// `variable_spans` origins (#289 RA2-6b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_call_span: Option<SourceSpan>,
    /// Contract id that classified the consuming API (resolved def path or
    /// IR-level tag), for evidence.
    pub contract: String,
    /// For tokens split out of a line buffer, the parent event; otherwise
    /// `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_event: Option<EventId>,
    /// Assumptions the consumption classification rests on (e.g. unverified
    /// iterator predicates). Results depending on them are conditional.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<Assumption>,
}

/// How much of the input a bulk read obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BufferExtent {
    /// Read to end-of-input (`read_to_string`, `read_to_end`).
    WholeInput,
    /// Read a bounded/unknown prefix (partial reads, `take(n)`).
    Partial,
    /// Extent could not be determined.
    Unknown,
}

/// A node in the consumption trace — mirrors structured control flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceNode {
    /// One logical input consumption; details in the trace's event table.
    Consume {
        /// Index into [`Trace::events`].
        event: EventId,
    },
    /// A bulk physical read of input into a buffer
    /// (`read_to_string`/`read_to_end`/`read_line` into a `String`/`Vec`).
    /// Separated from logical token consumption per §6.2.0 — a bulk read is
    /// *not* N variable reads.
    BulkRead {
        /// Source span of the read call.
        span: SourceSpan,
        /// How much input the buffer holds.
        extent: BufferExtent,
        /// Provenance of the buffer value after the read.
        buffer_prov: Prov,
    },
    /// An output write to stdout (`print!`/`println!`/`write!`/`write_fmt`
    /// on stdout-bound writers).
    Write {
        /// Source span of the write call.
        span: SourceSpan,
        /// Provenance of the formatted arguments (what is being output).
        prov: Prov,
        /// Contract id of the output API.
        contract: String,
    },
    /// An operation that may perform input/output the contract table does
    /// not cover — unknown external call, dynamic call, opaque reader, or
    /// an inlined-function budget overflow. Per §6.2/§6.3 this is a local
    /// `Opaque`: known-part analysis continues, but ordering across this
    /// node is not guaranteed.
    Opaque {
        /// Source span.
        span: SourceSpan,
        /// Whether the op may consume stdin.
        may_read: bool,
        /// Whether the op may write stdout.
        may_write: bool,
        /// Producer description (resolved path or `llbc.*` tag).
        detail: String,
    },
    /// Ordered sequence of nodes.
    Seq {
        /// Child nodes in execution order.
        nodes: Vec<TraceNode>,
    },
    /// Alternative paths from `if`/`match`: each arm is one possible
    /// continuation. Arms are *alternatives*, not sequence — the binder
    /// must keep per-arm cursors (§6.3).
    Choice {
        /// Per-arm node lists, in source arm order.
        arms: Vec<Vec<TraceNode>>,
        /// Guard summary per arm, parallel to `arms`: the literal
        /// discriminant a `match` arm selects, a wildcard, or `Unknown`
        /// when the pattern is not statically classifiable. Lets the
        /// binder verify spec `Choice` arm correspondence (#307).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        guards: Vec<ArmGuard>,
    },
    /// A loop body interpreted once, symbolically. `trip` is the
    /// provenance of the iteration count when derivable (e.g. `0..n` range
    /// bounds); `Unknown` otherwise. Body events are per-iteration.
    Repeat {
        /// Unique id of this loop instance within the trace (for evidence
        /// and diagnostics).
        instance: u32,
        /// Source span of the loop instruction.
        span: SourceSpan,
        /// Provenance of the trip count (iteration count), when known.
        trip: Prov,
        /// Affine form of the trip count over input events, when the
        /// producer chain is affine-recoverable. Supplements `trip` for
        /// exact count verification (`n - 1` vs spec `N - 1`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trip_expr: Option<AffineExpr>,
        /// Body nodes for one iteration.
        body: Vec<TraceNode>,
    },
}

/// How a [`TraceNode::Choice`] arm is selected, when statically known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmGuard {
    /// The arm is taken exactly when the discriminant equals this value.
    Literal(i128),
    /// The arm is the catch-all (`_` / default arm).
    Wildcard,
    /// The guard could not be classified (non-literal pattern, `if`
    /// condition, or missing information).
    Unknown,
}

/// The full input/output trace of an analyzed entry function, plus the
/// event metadata table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    /// Root node (typically [`TraceNode::Seq`]).
    pub root: TraceNode,
    /// Event metadata indexed by [`EventId`].
    pub events: Vec<EventMeta>,
}

impl Trace {
    /// Iterate over every [`TraceNode`] in the tree (pre-order).
    pub fn nodes(&self) -> impl Iterator<Item = &TraceNode> {
        fn walk<'a>(node: &'a TraceNode, out: &mut Vec<&'a TraceNode>) {
            out.push(node);
            match node {
                TraceNode::Seq { nodes } => {
                    for n in nodes {
                        walk(n, out);
                    }
                }
                TraceNode::Choice { arms, .. } => {
                    for arm in arms {
                        for n in arm {
                            walk(n, out);
                        }
                    }
                }
                TraceNode::Repeat { body, .. } => {
                    for n in body {
                        walk(n, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out.into_iter()
    }

    /// All consumption events in pre-order.
    pub fn consumes(&self) -> impl Iterator<Item = (EventId, &EventMeta)> {
        self.nodes().filter_map(|node| match node {
            TraceNode::Consume { event } => self.events.get(*event as usize).map(|m| (*event, m)),
            _ => None,
        })
    }

    /// All output-write nodes in pre-order.
    pub fn writes(&self) -> impl Iterator<Item = &TraceNode> {
        self.nodes()
            .filter(|n| matches!(n, TraceNode::Write { .. }))
    }

    /// All opaque-IO nodes in pre-order.
    pub fn opaques(&self) -> impl Iterator<Item = &TraceNode> {
        self.nodes()
            .filter(|n| matches!(n, TraceNode::Opaque { .. }))
    }
}

/// Per-function reader/writer summary (design doc §6.2.0 reader summary):
/// which std API contracts the function body uses, aggregated over the
/// function's own interpretation (parameters start `Unknown`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FunctionSummary {
    /// Function display path.
    pub function: String,
    /// Contract ids of input-consuming APIs used, with hit counts.
    pub input_contracts: std::collections::BTreeMap<String, u64>,
    /// Contract ids of output APIs used, with hit counts.
    pub output_contracts: std::collections::BTreeMap<String, u64>,
    /// Number of opaque (uncontracted) IO operations.
    pub opaque_io: u64,
    /// Bulk reads performed (`read_to_string` etc.).
    pub bulk_reads: u64,
    /// Logical token consumptions (`ConsumeKind::Token`) — whitespace/
    /// char/line-delimited units extracted by iterators or index scanners.
    pub token_consumes: u64,
    /// Physical line consumptions (`ConsumeKind::Line`) — `read_line`,
    /// `BufRead::lines`, including line-boundary events whose content is
    /// bound by child token events.
    pub line_consumes: u64,
    /// Raw byte consumptions (`ConsumeKind::Byte`).
    pub byte_consumes: u64,
    /// Whether the function's analysis hit the inline/interpretation budget
    /// and degraded part of the body to [`TraceNode::Opaque`].
    pub budget_exhausted: bool,
}

/// Result of interpreting a whole [`ac_frontend::Program`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IoReport {
    /// Trace of the entry function (`Program::entry`, else the first
    /// function). `None` when the program has no functions.
    pub entry_trace: Option<Trace>,
    /// Per-function summaries for every lowered local function.
    pub summaries: Vec<FunctionSummary>,
    /// Global assumption registry entries issued during interpretation
    /// (deduplicated by id).
    pub assumptions: Vec<Assumption>,
}
