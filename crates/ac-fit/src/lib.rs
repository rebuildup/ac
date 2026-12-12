//! `ac-fit`: resource-fit categories and Rust type candidates
//! (issue #502; `docs/requirements/local-first.md` §4 ledger I-17/I-18/I-19
//! and §8 semantics; ADR-0021).
//!
//! This crate is the shared contract between the analysis/test surfaces
//! and the conditional-submission policy evaluator (#501). It is a pure
//! contract + derivation library: it consumes [`ac_analysis::BoundResult`]s
//! (static bounds with their orthogonal guarantee axes), measured run
//! observations, and declared resource limits, and produces per-resource
//! [`ResourceFit`] verdicts plus spec-driven [`TypeCandidates`]. It never
//! fabricates precision: there is no probability or percentage anywhere,
//! `unknown` stays `unknown`, an upper bound above the limit is never
//! asserted as an actual exceedance, and upper bounds of different units
//! (time vs. memory) are never compared directly.
//!
//! # Resource-fit verdicts
//!
//! Per resource (time / memory) the verdict distinguishes, per the
//! design-review acceptance of #502:
//!
//! - [`FitVerdict::FitsBound`] — a *sound* upper bound is at or below the
//!   limit (guarantee axis carried by the underlying `BoundResult`).
//! - [`FitVerdict::FitsMeasured`] — every recorded measured case stayed
//!   within the limit; the verdict never claims beyond the recorded case
//!   set, source hash, profile, and environment.
//! - [`FitVerdict::EstimatedFits`] / [`FitVerdict::EstimatedConcern`] —
//!   an explicit estimate model (named in the evidence) indicates fit or
//!   exceed/concern; never treated as proof.
//! - [`FitVerdict::GuaranteedExceeds`] — a *sound* lower bound proves the
//!   resource exceeds the limit.
//! - [`FitVerdict::MeasuredExceeds`] — a recorded measured case exceeded
//!   the limit.
//! - [`FitVerdict::InsufficientEvidence`] — none of the above; unknown
//!   is never presented as likely.
//!
//! Fit and non-fit evidence coexist: [`ResourceFit::evidence`] retains
//! every compared item, and [`FitRequirement::satisfied_by`] applies the
//! contradiction rule per evidence basis rather than collapsing to the
//! headline verdict. The headline [`ResourceFit::verdict`] is the
//! conservative worst-case classification (any exceed evidence outranks
//! any fit evidence; sound bound outranks measured outranks estimate).
//!
//! # Type candidates
//!
//! [`types::infer_type_candidates`] derives Rust type *suggestions* with
//! per-candidate rationale from the spec's value ranges, sign, length,
//! dimension/role hints. Candidates are suggestions only: they never
//! rewrite existing code, never claim overflow-freedom of intermediate
//! arithmetic, and mark `usize`/`isize` width as target-dependent.

#![forbid(unsafe_code)]

pub mod fit;
pub mod types;

pub use fit::{
    EvidenceBasis, EvidenceOutcome, FitAssessment, FitCategory, FitEvidence, FitLimit,
    FitRequirement, FitRequirements, FitVerdict, MeasuredObservation, ResourceFit, ResourceKind,
    assess_bounds, assess_measured, assess_resource,
};
pub use types::{RangeEvidence, TypeCandidates, TypeSuggestion, infer_type_candidates};
