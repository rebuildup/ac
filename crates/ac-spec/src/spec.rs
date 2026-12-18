//! Canonical Problem Spec DSL (issue #139, design doc §4).
//!
//! This is the product canonical form that deterministic extraction
//! (layers 1/2), manual authoring, and later AI-assisted extraction (layer
//! 3, never counted as deterministic success) all produce and consume.
//! It is a superset of the E4 spike fact model (`docs/spikes/
//! 125-e4-spec-extraction.md` §2.2): every E4 fact kind has a canonical
//! counterpart here, and every schema element and constraint carries
//! [`FactProvenance`] — original-text span, source/extractor versions,
//! extraction method, and verification state — which E4 lacked.
//!
//! # Mapping to design doc §4.1
//!
//! [`Schema`] mirrors the §4.1 grammar: `Scalar | Record | Repeat |
//! Choice | Sequence | Line | UntilEof | RepeatUntil | Unknown`.
//! [`Constraint`] mirrors `Compare | And | Or | Implies | ForAll |
//! GlobalPredicate | Unknown`, extended with [`Constraint::Domain`] for
//! explicit value sets (`t_i in {0,1}`) which §4 covers only implicitly.
//! Expressions are the typed [`Expr`] AST of [`crate::expr`], whose
//! canonical form makes statement-level spelling variants comparable.
//!
//! # Symbols
//!
//! [`Symbol`] ids are stable within a spec and independent of display
//! names: extraction assigns them deterministically from the canonical
//! variable path (e.g. `A[i]` inside repeat `i`), manual authors may
//! assign any unique id. Constraints and schema nodes refer to symbols
//! by id; [`crate::validate`] checks referential integrity.

use std::collections::BTreeMap;

use ac_analysis::{Assumption, SourceSpan, VersionedRef};
use serde::{Deserialize, Serialize};

use crate::expr::Expr;

/// Schema version of the serialized [`ProblemSpec`]. Bump on any
/// incompatible change; consumers must reject unknown versions.
pub const SPEC_SCHEMA_VERSION: &str = "ac-spec/1";

// ---------------------------------------------------------------------------
// Provenance
// ---------------------------------------------------------------------------

/// How a fact entered the spec (design doc §4.3 extraction order and
/// §4.4 provenance requirements).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionMethod {
    /// Structural markup extraction (layer 1: sections, `<pre>` blocks,
    /// limits). Deterministic.
    StructuralMarkup,
    /// Deterministic rule extraction over normalized text (layer 2).
    /// Deterministic — the only method that can produce
    /// [`VerificationState::Verified`].
    DeterministicRule,
    /// Hand-authored or hand-corrected DSL input.
    Manual,
    /// AI-assisted or otherwise unverified extraction (layer 3). Never
    /// counts as deterministic success and never yields
    /// [`VerificationState::Verified`].
    AssistedUnverified,
}

/// Verification state of a fact (issue #139; design doc §4.4).
///
/// `Verified` means the deterministic rule's syntactic correspondence to
/// the cited span was confirmed — it is *not* a claim of human review or
/// mathematical proof. Facts resting on heuristic interpretation carry
/// [`VerificationState::Assumed`] with an [`Assumption`] (tier
/// `InputDomain`) so downstream consumers can keep them conditional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum VerificationState {
    /// Deterministically confirmed against the cited span.
    Verified,
    /// Interpreted under an explicit, unproven assumption.
    Assumed {
        /// The assumption the fact rests on (ac-analysis contract,
        /// tier `InputDomain`).
        assumption: Assumption,
    },
}

impl VerificationState {
    /// Whether the fact may be used unconditionally.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified)
    }
}

/// Provenance of one spec element (design doc §4.4: 原文位置・版・
/// 抽出方法・検証状態).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactProvenance {
    /// Identity and version of the source statement (problem id,
    /// fetch date, content digest).
    pub source: VersionedRef,
    /// Original-text span the fact was read from. `None` only for
    /// [`ExtractionMethod::Manual`] entries or derived facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
    /// Rule that produced the fact: `id` is the stable rule name,
    /// `version` the extractor version.
    pub extractor: VersionedRef,
    /// Extraction method.
    pub method: ExtractionMethod,
    /// Verification state.
    pub verification: VerificationState,
}

impl FactProvenance {
    /// Provenance for a manually authored element.
    #[must_use]
    pub fn manual() -> Self {
        Self {
            source: VersionedRef {
                id: "manual".to_owned(),
                version: SPEC_SCHEMA_VERSION.to_owned(),
                digest: None,
            },
            span: None,
            extractor: VersionedRef {
                id: "ac-spec/manual".to_owned(),
                version: SPEC_SCHEMA_VERSION.to_owned(),
                digest: None,
            },
            method: ExtractionMethod::Manual,
            verification: VerificationState::Verified,
        }
    }
}

// ---------------------------------------------------------------------------
// Symbols and types
// ---------------------------------------------------------------------------

/// A stable symbol id within a spec.
pub type SymbolId = String;

/// The declared type of an input symbol.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SymbolType {
    /// Integer token.
    #[default]
    Int,
    /// String with optional length bound and alphabet description.
    String {
        /// Maximum length as an expression (e.g. `len(S, elem) <= 10` is a
        /// constraint; this field records declared length facts such as
        /// `|S| = N`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        len: Option<Expr>,
        /// Alphabet description as written (e.g. `"a-z"`, `"01"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alphabet: Option<String>,
    },
    /// Type not determined; kept so unknowns are explicit, not guessed.
    Unknown,
}

/// An input symbol: stable id plus display name and type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    /// Stable id, unique within the spec.
    pub id: SymbolId,
    /// Name as written in the statement (e.g. `A_i`, `query_i`).
    pub display: String,
    /// Declared type.
    #[serde(default)]
    pub ty: SymbolType,
    /// Where the declaration came from.
    #[serde(default)]
    pub provenance: Option<FactProvenance>,
}

// ---------------------------------------------------------------------------
// Schema (§4.1)
// ---------------------------------------------------------------------------

/// How tokens of a schema element are delimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    /// Integer token.
    Integer,
    /// Whitespace-separated tokens.
    Whitespace,
    /// A physical input line boundary is meaningful.
    Line,
    /// Free-form string token.
    String,
}

/// One arm of a [`Schema::Choice`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoiceArm {
    /// The discriminant value selecting this arm (leading input token).
    pub value: Expr,
    /// The arm's input body.
    pub body: Schema,
}

/// Input protocol schema (§4.1 `Schema`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Schema {
    /// A single symbol read as one [`Encoding`] unit.
    Scalar {
        /// The symbol read.
        symbol: SymbolId,
        /// Token encoding.
        encoding: Encoding,
        /// Provenance of the declaration.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// A fixed tuple/record read as one unit (e.g. `X_i Y_i` on a line).
    Record {
        /// Fields in order.
        fields: Vec<Schema>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// `count` repetitions of `body`, indexed by `index` when known.
    Repeat {
        /// Number of repetitions (expression over symbols).
        count: Expr,
        /// Loop index symbol id, when the statement names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<SymbolId>,
        /// Repeated body.
        body: Box<Schema>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// A discriminated union: the leading token selects an arm, e.g.
    /// query bodies `1 u d` / `2 l r`.
    Choice {
        /// Arms in statement order; `value` is the discriminant literal.
        arms: Vec<ChoiceArm>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Ordered sequence of items.
    Sequence {
        /// Items in order.
        items: Vec<Schema>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Items whose physical line boundaries matter.
    Line {
        /// Line body.
        body: Box<Schema>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Repetition until EOF.
    UntilEof {
        /// Repeated body.
        body: Box<Schema>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Repetition governed by a read-then-test protocol (e.g. query
    /// loops). `stop_condition`/`test_read` stay symbolic until a
    /// consumer needs them.
    RepeatUntil {
        /// What is read to test continuation.
        test_read: Box<Schema>,
        /// Stop condition expression, when expressible.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_condition: Option<Expr>,
        /// Repeated body.
        body: Box<Schema>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// A region the extractor could not interpret. Evidence spans point
    /// at the original text; the spec is explicit about the gap rather
    /// than guessing (conservative fallback contract).
    Unknown {
        /// What was seen but not understood.
        note: String,
        /// Source spans of the uninterpreted text.
        #[serde(default)]
        evidence: Vec<SourceSpan>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
}

// ---------------------------------------------------------------------------
// Constraints (§4.1)
// ---------------------------------------------------------------------------

/// Relational operator of a [`Constraint::Compare`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelOp {
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `==`
    Eq,
    /// `!=`
    Ne,
}

/// An inclusive/exclusive integer range used to bind a [`Constraint::ForAll`]
/// index, e.g. `1 <= i <= N`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexRange {
    /// Bound variable name (matches a [`Symbol`] display/index role).
    pub var: String,
    /// Lower bound expression.
    pub lo: Expr,
    /// Whether `lo` is exclusive.
    pub lo_exclusive: bool,
    /// Upper bound expression.
    pub hi: Expr,
    /// Whether `hi` is exclusive.
    pub hi_exclusive: bool,
}

/// A named global predicate kind (§4.1 `GlobalPredicate`).
///
/// `Custom` carries kinds observed in statements but not (yet) modeled —
/// they are preserved, not dropped (§4.1: 未対応の述語は保存する).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PredicateKind {
    /// The edge/vertex structure forms a tree.
    Tree,
    /// Graph is connected.
    Connected,
    /// All elements pairwise distinct.
    Distinct,
    /// Values form a permutation.
    Permutation,
    /// Monotone (sorted) sequence; `args` carries the direction text.
    Sorted {
        /// Direction as written (`"asc"`, `"desc"`, ...).
        order: String,
    },
    /// Pairwise coprime.
    Coprime,
    /// Simple (loopless, undirected) graph.
    SimpleGraph,
    /// No multiple edges.
    NoMultiEdges,
    /// No self loops.
    NoSelfLoops,
    /// Undirected edges.
    Undirected,
    /// Directed edges.
    Directed,
    /// Value is odd.
    Odd,
    /// Value is even.
    Even,
    /// Pairwise inequality between indexed families.
    PairwiseNe,
    /// At least/most a number of distinct values.
    MinDistinctValues {
        /// Required distinct count expression.
        count: Expr,
    },
    /// Solution is unique.
    UniqueSolution,
    /// Input arrives as a discriminated choice.
    ChoiceInput,
    /// A predicate kind the DSL does not model yet; `name` preserves the
    /// statement wording.
    Custom {
        /// Predicate name as normalized.
        name: String,
    },
}

/// A problem constraint (§4.1 `Constraint`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Constraint {
    /// `lhs op rhs` over canonical expressions.
    Compare {
        /// Left side.
        lhs: Expr,
        /// Operator.
        op: RelOp,
        /// Right side.
        rhs: Expr,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Conjunction.
    And {
        /// Conjuncts.
        items: Vec<Constraint>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Disjunction.
    Or {
        /// Disjuncts.
        items: Vec<Constraint>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// `antecedent => consequent`.
    Implies {
        /// Antecedent.
        antecedent: Box<Constraint>,
        /// Consequent.
        consequent: Box<Constraint>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Universal quantification over index binders, e.g.
    /// `forall i in [1,N]: 1 <= A_i <= 10^9`.
    ForAll {
        /// Index binders with their ranges.
        binders: Vec<IndexRange>,
        /// Quantified predicate.
        predicate: Box<Constraint>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// Explicit value domain, e.g. `t_i in {0, 1}`.
    Domain {
        /// The constrained symbol display name.
        symbol: String,
        /// Allowed values.
        values: Vec<Expr>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// A structural/global predicate over symbols (§4.1
    /// `GlobalPredicate`).
    GlobalPredicate {
        /// Predicate kind.
        predicate: PredicateKind,
        /// Target symbol display name(s) as written (`None`/empty when the
        /// statement does not name one — preserved, not guessed).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// Additional expression arguments.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<Expr>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
    /// A constraint region the extractor could not interpret.
    Unknown {
        /// What was seen but not understood.
        note: String,
        /// Source spans of the uninterpreted text.
        #[serde(default)]
        evidence: Vec<SourceSpan>,
        /// Provenance.
        #[serde(default)]
        provenance: Option<FactProvenance>,
    },
}

// ---------------------------------------------------------------------------
// Output, limits, document
// ---------------------------------------------------------------------------

/// One uninterpreted input line preserved verbatim (conservative
/// fallback contract: nothing is guessed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnparsedItem {
    /// Section the line came from (e.g. `制約`, `Constraints`).
    pub section: String,
    /// Original line text (markup-normalized form).
    pub text: String,
    /// Source span in the canonical statement text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
    /// Which extraction stage rejected it.
    pub stage: UnparsedStage,
    /// Why it was not interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Which stage left an [`UnparsedItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnparsedStage {
    /// Input-format (`<pre>`) line not understood.
    Format,
    /// Constraint-section line not understood.
    Constraint,
    /// Output-section content kept as evidence only.
    Output,
    /// User-authored TOML that could not be represented in the DSL.
    Manual,
}

/// Output format evidence. The DSL deliberately does not reconstruct the
/// answer's mathematical form (design doc §4.2); it records what the
/// statement declares so consumers can check compatibility.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct OutputSpec {
    /// Verbatim output-format lines with spans.
    #[serde(default)]
    pub lines: Vec<OutputLine>,
    /// Whether the output repeats per test case (when detected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_count: Option<Expr>,
}

/// One output-format evidence line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputLine {
    /// Verbatim line text.
    pub text: String,
    /// Source span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
}

/// Resource limits declared by the statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ResourceLimits {
    /// Time limit in milliseconds, when parsed unambiguously.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// Memory limit in bytes, when parsed unambiguously.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// Raw limit strings as written, always preserved.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub raw: BTreeMap<String, String>,
}

/// The canonical Problem Spec.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProblemSpec {
    /// Must equal [`SPEC_SCHEMA_VERSION`].
    pub schema_version: String,
    /// The problem this spec describes.
    pub problem: VersionedRef,
    /// Language section the spec was extracted from (`ja`, `en`, ...).
    pub language: String,
    /// Declared input symbols.
    #[serde(default)]
    pub symbols: Vec<Symbol>,
    /// Input protocol schema.
    pub input: Schema,
    /// Constraints over the symbols.
    #[serde(default)]
    pub constraints: Vec<Constraint>,
    /// Output format evidence.
    #[serde(default)]
    pub output: OutputSpec,
    /// Resource limits.
    #[serde(default)]
    pub limits: ResourceLimits,
    /// Lines the extractor could not interpret. Non-empty means the spec
    /// is partial — consumers must not present it as complete.
    #[serde(default)]
    pub unparsed: Vec<UnparsedItem>,
    /// Free-form extraction notes (e.g. missing sections).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl ProblemSpec {
    /// Whether every input line was interpreted (no `unparsed` entries).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.unparsed.is_empty()
    }

    /// Number of spec elements whose provenance is
    /// [`VerificationState::Assumed`]. Used by corpus metrics.
    #[must_use]
    pub fn assumed_count(&self) -> usize {
        fn prov_opt(p: Option<&FactProvenance>) -> usize {
            p.map_or(0, |p| usize::from(!p.verification.is_verified()))
        }
        let mut n = prov_opt(self.input.provenance().as_ref());
        for c in &self.constraints {
            n += c.assumed_count();
        }
        for s in &self.symbols {
            n += prov_opt(s.provenance.as_ref());
        }
        n
    }
}

impl Schema {
    /// Direct provenance of this node, if recorded.
    #[must_use]
    pub fn provenance(&self) -> Option<FactProvenance> {
        match self {
            Self::Scalar { provenance, .. }
            | Self::Record { provenance, .. }
            | Self::Repeat { provenance, .. }
            | Self::Choice { provenance, .. }
            | Self::Sequence { provenance, .. }
            | Self::Line { provenance, .. }
            | Self::UntilEof { provenance, .. }
            | Self::RepeatUntil { provenance, .. }
            | Self::Unknown { provenance, .. } => provenance.clone(),
        }
    }
}

impl Constraint {
    /// Direct provenance of this node, if recorded.
    #[must_use]
    pub fn provenance(&self) -> Option<FactProvenance> {
        match self {
            Self::Compare { provenance, .. }
            | Self::And { provenance, .. }
            | Self::Or { provenance, .. }
            | Self::Implies { provenance, .. }
            | Self::ForAll { provenance, .. }
            | Self::Domain { provenance, .. }
            | Self::GlobalPredicate { provenance, .. }
            | Self::Unknown { provenance, .. } => provenance.clone(),
        }
    }

    /// Count of `Assumed` provenance entries in this constraint tree.
    #[must_use]
    pub fn assumed_count(&self) -> usize {
        let own = usize::from(
            self.provenance()
                .is_some_and(|p| !p.verification.is_verified()),
        );
        match self {
            Self::And { items, .. } | Self::Or { items, .. } => {
                own + items.iter().map(Self::assumed_count).sum::<usize>()
            }
            Self::Implies {
                antecedent,
                consequent,
                ..
            } => own + antecedent.assumed_count() + consequent.assumed_count(),
            Self::ForAll { predicate, .. } => own + predicate.assumed_count(),
            _ => own,
        }
    }
}
