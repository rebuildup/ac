//! Static resource analysis core contracts (issue #138, RA1-3).
//!
//! This crate defines the evidence-bearing bound-result type system that the
//! whole static-analysis line builds on: upper/lower bounds over resource
//! costs, carried together with the guarantee kind, probabilistic model,
//! assumptions, termination, and coverage as **orthogonal axes**
//! (design doc `docs/requirements/static-resource-analysis-design-v0.2.1.md`
//! §2.2–2.4, §10, §12.3; ADR-0009 D-7).
//!
//! Boundary (R9, ADR-0008 D-2): this is a pure contract library. It must not
//! depend on the OJ/session/CLI/TUI/database/AI crates, and it performs no
//! analysis itself — it defines the serializable schema that analyzers,
//! maximizers, and reporters exchange.
//!
//! # Orthogonal axes
//!
//! A [`BoundResult`] never collapses guarantee kind, probabilistic model,
//! assumptions, termination, or coverage into a single enum. Each is an
//! independent field, so e.g. a deterministic worst-case upper bound can be
//! conditional on verified-local assumptions, bounded-termination, and
//! partial-coverage at the same time.
//!
//! # Guarantee kinds and empirical margins
//!
//! [`Derivation::Empirical`] and [`Derivation::Estimate`] results carry their
//! number in [`BoundValue::estimate`], never in [`BoundValue::upper`]. An
//! empirical floating-point margin (f64 + outward epsilon, per spike E3) is
//! unproven and can never be queried as a sound bound —
//! [`BoundResult::sound_upper_bound`] returns `None` for it, and
//! [`BoundResult::validate`] rejects sound-bound fields on non-sound
//! derivations.
//!
//! # Assumption profiles
//!
//! [`Assumption`] records a typed predicate with a tier
//! ([`AssumptionTier`]: environment/contract, input domain, or program
//! invariant), a lifecycle [`AssumptionState`], and residual obligations.
//! [`AssumptionLedger`] enforces the §2.4 (M1′) rules: per-tier eligibility
//! evidence, lifecycle transitions, refutation, and invalidation of every
//! conclusion that transitively depends on a refuted or rejected assumption.

pub mod assumption;
pub mod axes;
pub mod quantity;
pub mod result;

pub use assumption::{
    Assumption, AssumptionLedger, AssumptionPredicate, AssumptionState, AssumptionTier,
    ConclusionStatus, DependencyRef, DischargeBasis, EligibilityContext, IneligibilityReason,
    LedgerError,
};
pub use axes::{
    CostDomain, CostKind, Coverage, CoverageScope, Derivation, OptimizationStatus,
    ProbabilityModel, Termination, ValidationLevel,
};
pub use quantity::{DecimalText, IntegerText, InvalidNumericLiteral, NumericValue};
pub use result::{
    BOUND_RESULT_SCHEMA_VERSION, BoundResult, BoundSubject, BoundValue, ContractViolation,
    Evidence, EvidenceKind, LibraryModelRef, Position, Provenance, SourceSpan, SymbolicBound,
    UnresolvedItem, UnresolvedKind, VersionedRef,
};
