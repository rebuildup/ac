//! The serializable bound-result contract (design doc §2.2, §10, §12.3).
//!
//! [`BoundResult`] is the core schema of the public interface: every analyzer,
//! maximizer, and reporter in the line emits this shape. Guarantee kind,
//! probabilistic model, assumptions, termination, and coverage stay on
//! independent axes (see [`crate::axes`]); this module owns the payload —
//! subject, value, provenance, evidence, and unresolved parts.
//!
//! Numeric soundness is enforced structurally: a [`crate::Derivation`] that is
//! not sound can only populate [`BoundValue::estimate`], and
//! [`BoundResult::validate`] rejects any attempt to place a numeric claim in
//! the sound-bound fields. Empirical floating-point margins therefore cannot
//! be reported as sound upper bounds even by a buggy producer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::assumption::Assumption;
use crate::axes::{
    CostDomain, CostKind, Coverage, Derivation, OptimizationStatus, Termination, ValidationLevel,
};
use crate::quantity::NumericValue;

/// Schema version of [`BoundResult`]. Bump on any breaking shape change.
pub const BOUND_RESULT_SCHEMA_VERSION: &str = "ac-analysis.bound-result/1";

/// A bound over a resource cost of a declared subject.
///
/// The type carries every §2.2 axis as an independent field. Construct with
/// struct literal syntax, then call [`BoundResult::validate`] before
/// publishing; [`BoundResult::sound_upper_bound`] and
/// [`BoundResult::sound_lower_bound`] are the only sanctioned way to read the
/// numeric endpoints back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoundResult {
    /// Must equal [`BOUND_RESULT_SCHEMA_VERSION`].
    pub schema_version: String,
    /// What is being bounded: scope, optional source location, optional
    /// problem-spec reference.
    pub subject: BoundSubject,
    /// Cost-kind axis.
    pub cost_kind: CostKind,
    /// Numeric/symbolic payload.
    pub value: BoundValue,
    /// Guarantee-kind axis.
    pub derivation: Derivation,
    /// Probabilistic-domain axis.
    pub domain: CostDomain,
    /// Probability model; required iff `domain` is
    /// [`CostDomain::Expected`], forbidden otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability_model: Option<crate::axes::ProbabilityModel>,
    /// Termination axis.
    pub termination: Termination,
    /// Coverage axis.
    pub coverage: Coverage,
    /// Validation axis.
    pub validation: ValidationLevel,
    /// Optimization axis.
    pub optimization: OptimizationStatus,
    /// Which rule, models, and inputs produced this result.
    pub provenance: Provenance,
    /// Assumptions the result depends on, embedded as snapshots. Their ids
    /// resolve against an [`crate::AssumptionLedger`] for live state; any
    /// assumption not [`AssumptionState::Discharged`](crate::AssumptionState::Discharged)
    /// keeps the result conditional.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<Assumption>,
    /// Evidence entries backing the derivation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// Parts of the subject that remain unresolved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<UnresolvedItem>,
}

impl BoundResult {
    /// Checks the contract invariants (§2.2, §12.3). Returns every violation
    /// found; an empty `Ok` means the result may be published.
    ///
    /// Enforced invariants:
    ///
    /// - `schema_version` equals [`BOUND_RESULT_SCHEMA_VERSION`].
    /// - `Exact` requires `value.value`; `UpperBound` requires `value.upper`;
    ///   `LowerBound` requires `value.lower`; `Interval` requires both.
    /// - `Estimate` and `Empirical` require `value.estimate` and forbid every
    ///   sound-bound field — empirical margins can never pose as sound bounds.
    /// - `Unknown` forbids all numeric payload fields (symbolic text is still
    ///   allowed: a known shape with unknown magnitude is a legitimate
    ///   partial result).
    /// - `CostDomain::Expected` requires `probability_model`; any other domain
    ///   forbids it.
    ///
    /// # Errors
    ///
    /// Returns all violated invariants as [`ContractViolation`]s.
    pub fn validate(&self) -> Result<(), Vec<ContractViolation>> {
        let mut violations = Vec::new();

        if self.schema_version != BOUND_RESULT_SCHEMA_VERSION {
            violations.push(ContractViolation::SchemaVersionMismatch {
                expected: BOUND_RESULT_SCHEMA_VERSION,
                found: self.schema_version.clone(),
            });
        }

        let v = &self.value;
        let has_point = v.value.is_some();
        let has_lower = v.lower.is_some();
        let has_upper = v.upper.is_some();
        let has_estimate = v.estimate.is_some();

        match self.derivation {
            Derivation::Exact => {
                if !has_point {
                    violations.push(ContractViolation::MissingPointValue);
                }
                if has_lower || has_upper || has_estimate {
                    violations.push(ContractViolation::UnexpectedNumericField {
                        derivation: self.derivation,
                    });
                }
            }
            Derivation::UpperBound => {
                if !has_upper {
                    violations.push(ContractViolation::MissingUpperBound);
                }
                if has_point || has_lower || has_estimate {
                    violations.push(ContractViolation::UnexpectedNumericField {
                        derivation: self.derivation,
                    });
                }
            }
            Derivation::LowerBound => {
                if !has_lower {
                    violations.push(ContractViolation::MissingLowerBound);
                }
                if has_point || has_upper || has_estimate {
                    violations.push(ContractViolation::UnexpectedNumericField {
                        derivation: self.derivation,
                    });
                }
            }
            Derivation::Interval => {
                if !(has_lower && has_upper) {
                    violations.push(ContractViolation::MissingIntervalBounds);
                }
                if has_point || has_estimate {
                    violations.push(ContractViolation::UnexpectedNumericField {
                        derivation: self.derivation,
                    });
                }
            }
            Derivation::Estimate | Derivation::Empirical => {
                if !has_estimate {
                    violations.push(ContractViolation::MissingEstimate);
                }
                // The core guarantee: non-sound derivations can never carry a
                // numeric claim in the sound-bound fields.
                if has_point || has_lower || has_upper {
                    violations.push(ContractViolation::NonSoundDerivationCarriesBound {
                        derivation: self.derivation,
                    });
                }
            }
            Derivation::Unknown => {
                if has_point || has_lower || has_upper || has_estimate {
                    violations.push(ContractViolation::UnknownCarriesNumericClaim);
                }
            }
        }

        match (&self.domain, &self.probability_model) {
            (CostDomain::Expected, None) => {
                violations.push(ContractViolation::ExpectedRequiresProbabilityModel);
            }
            (CostDomain::Expected, Some(_)) | (_, None) => {}
            (_, Some(_)) => {
                violations.push(ContractViolation::ProbabilityModelRequiresExpectedDomain);
            }
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }

    /// The sound upper endpoint, if this result carries one. Returns `None`
    /// for `Estimate`, `Empirical`, and `Unknown` derivations — empirical
    /// margins are never sound bounds.
    #[must_use]
    pub fn sound_upper_bound(&self) -> Option<&NumericValue> {
        if !self.derivation.supports_upper() {
            return None;
        }
        match self.derivation {
            Derivation::Exact => self.value.value.as_ref(),
            _ => self.value.upper.as_ref(),
        }
    }

    /// The sound lower endpoint, if this result carries one.
    #[must_use]
    pub fn sound_lower_bound(&self) -> Option<&NumericValue> {
        if !self.derivation.supports_lower() {
            return None;
        }
        match self.derivation {
            Derivation::Exact => self.value.value.as_ref(),
            _ => self.value.lower.as_ref(),
        }
    }

    /// Whether the derivation supports any sound numeric claim.
    #[must_use]
    pub fn is_sound(&self) -> bool {
        self.derivation.is_sound()
    }

    /// Whether the result still depends on at least one assumption that is
    /// not discharged — i.e. it is a conditional result and must not be
    /// presented as unconditional (§2.4, §12.3).
    #[must_use]
    pub fn is_conditional(&self) -> bool {
        self.assumptions.iter().any(|a| {
            !matches!(
                a.state,
                crate::assumption::AssumptionState::Discharged { .. }
            )
        })
    }

    /// Ids of embedded assumptions that are not discharged.
    pub fn open_assumption_ids(&self) -> impl Iterator<Item = &str> {
        self.assumptions
            .iter()
            .filter(|a| {
                !matches!(
                    a.state,
                    crate::assumption::AssumptionState::Discharged { .. }
                )
            })
            .map(|a| a.id.as_str())
    }
}

/// What is being bounded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundSubject {
    /// Scope description, e.g. `"loop-region-1: normal completion only"`.
    pub scope: String,
    /// Optional source location of the bounded region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
    /// Optional reference to the Problem Spec the bound is computed against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<VersionedRef>,
}

/// The numeric/symbolic payload of a [`BoundResult`].
///
/// Field usage is constrained by [`BoundResult::validate`]: sound derivations
/// use `value`/`lower`/`upper`; non-sound derivations use `estimate` only.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoundValue {
    /// Symbolic cost expression and asymptotic summary (§10.1). Independent
    /// of the numeric fields; canonical expression syntax is owned by the
    /// cost-expression layer (RA1-2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbolic: Option<SymbolicBound>,
    /// Exact point value. Required iff `derivation == Exact`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<NumericValue>,
    /// Sound lower endpoint. Required for `LowerBound`/`Interval`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lower: Option<NumericValue>,
    /// Sound upper endpoint. Required for `UpperBound`/`Interval`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upper: Option<NumericValue>,
    /// Non-sound estimate payload. Required for `Estimate`/`Empirical`;
    /// the only numeric field those derivations may carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<NumericValue>,
    /// Feasible witness assignment from the maximizer (e.g. `{"N": "200000"}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective_witness: Option<BTreeMap<String, String>>,
    /// Opaque reference/description of an execution witness. Structured
    /// witness schemas belong to the runner contract (phase O); until then
    /// this is a producer-defined string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_witness: Option<String>,
}

/// Symbolic cost expression carried alongside numeric bounds (§10.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolicBound {
    /// Canonical expression text (e.g. `"N*(N-1)/2"`).
    pub expression: String,
    /// Asymptotic upper bound, e.g. `"O(N^2)"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asymptotic_upper: Option<String>,
    /// Tight asymptotic bound; only present when a matching lower bound is
    /// also proven (§2.2: Theta requires both sides).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asymptotic_tight: Option<String>,
    /// Domain the asymptotic claim holds on, e.g. `"N>=2; cap removed"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asymptotic_domain: Option<String>,
    /// Free variables of `expression`, sorted, when the producer tracks
    /// them. Lets consumers classify program-derived/opaque symbols
    /// (e.g. `sym{n}`/`it{n}`/`arg{i}`) without re-parsing the rendered
    /// text (issue #241). Empty = producer did not enumerate them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<String>,
    /// Origin instruction span per variable, keyed by variable name,
    /// as `"file:start_line:start_col-end_line:end_col"` (#289 RA2-6b
    /// P1). Lets consumers correlate program-derived symbols with
    /// spec-bound consumption events. Empty = producer did not track
    /// origins or the variable had no instruction context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variable_spans: BTreeMap<String, String>,
}

/// A versioned reference to a produced/consumed artifact: rule, model,
/// problem spec, program snapshot, or environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionedRef {
    /// Stable identifier (rule name, component name, spec id, ...).
    pub id: String,
    /// Version string of the identified artifact.
    pub version: String,
    /// Optional content digest (e.g. SHA-256 hex) pinning exact bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// Reference to a versioned library cost model (§7.4).
///
/// Bound to the resolved API id, library version, and model version — never
/// to a bare function-name string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryModelRef {
    /// Resolved API identifier (not a source-level name).
    pub api_id: String,
    /// Library the API belongs to, e.g. `"std"`.
    pub library: String,
    /// Library version the model was written against.
    pub library_version: String,
    /// Cost-model contract version.
    pub model_version: String,
    /// Execution settings the model assumes (opt-level, allocator, ...).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
}

/// Where a result came from: which rule, which models, which inputs (§10.1
/// "解析・モデル・入力の版").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// Inference/extraction rule that produced the result.
    pub rule: VersionedRef,
    /// Library cost model relied upon, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_model: Option<LibraryModelRef>,
    /// Problem Spec version/digest the result is computed against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<VersionedRef>,
    /// Program snapshot the result is computed against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<VersionedRef>,
    /// Analysis environment (frontend, toolchain, target) version.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "environment"
    )]
    pub env: Option<VersionedRef>,
}

/// One evidence entry backing a result (§10.1 `evidence`, §12.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// Evidence kind.
    pub kind: EvidenceKind,
    /// What this evidence establishes.
    pub summary: String,
    /// Optional source location the evidence refers to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
}

/// Evidence kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// An inference-rule application was checked.
    RuleApplication,
    /// An assumption's basis or verification record.
    Assumption,
    /// A library cost contract.
    LibraryContract,
    /// A fact extracted from the problem statement.
    ProblemSpecFact,
    /// A solver check over a constraint fragment.
    SolverCheck,
    /// A runner observation (counterexample search, measurement). Runner
    /// evidence can refute but never discharges an assumption (§2.4).
    RunnerObservation,
    /// A manual assertion recorded by a human reviewer.
    ManualAssertion,
}

/// A source location: 1-based line/column plus byte offsets when known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSpan {
    /// Path of the source file (repo-relative or absolute; producer-defined).
    pub path: String,
    /// Start position (inclusive).
    pub start: Position,
    /// End position (exclusive where the producer defines it so).
    pub end: Position,
}

/// A 1-based line/column position with optional byte offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
    /// Optional 0-based byte offset into the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

/// Something the analysis could not resolve (§10.1 `unresolved`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedItem {
    /// What kind of thing is unresolved.
    pub kind: UnresolvedKind,
    /// Producer-defined description.
    pub description: String,
}

/// Kind of unresolved analysis component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedKind {
    /// Part of the symbolic cost expression.
    CostComponent,
    /// A problem constraint that could not be interpreted.
    Constraint,
    /// Termination of some path.
    Termination,
    /// A scope excluded by coverage.
    Coverage,
    /// Problem↔program binding.
    Binding,
    /// Anything else.
    Other,
}

/// A violated [`BoundResult`] contract invariant.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContractViolation {
    /// `schema_version` does not match [`BOUND_RESULT_SCHEMA_VERSION`].
    #[error("schema_version {found:?} != {expected:?}")]
    SchemaVersionMismatch {
        /// The required version.
        expected: &'static str,
        /// The version found on the result.
        found: String,
    },
    /// `Exact` derivation without `value.value`.
    #[error("exact derivation requires a point value")]
    MissingPointValue,
    /// `UpperBound` derivation without `value.upper`.
    #[error("upper_bound derivation requires value.upper")]
    MissingUpperBound,
    /// `LowerBound` derivation without `value.lower`.
    #[error("lower_bound derivation requires value.lower")]
    MissingLowerBound,
    /// `Interval` derivation without both endpoints.
    #[error("interval derivation requires value.lower and value.upper")]
    MissingIntervalBounds,
    /// `Estimate`/`Empirical` derivation without `value.estimate`.
    #[error("estimate/empirical derivation requires value.estimate")]
    MissingEstimate,
    /// A sound derivation carries a field it must not use.
    #[error("{derivation:?} derivation carries a numeric field outside its contract")]
    UnexpectedNumericField {
        /// The offending derivation.
        derivation: Derivation,
    },
    /// A non-sound derivation places a numeric claim in a sound-bound field.
    #[error("{derivation:?} derivation cannot carry sound-bound fields (use value.estimate)")]
    NonSoundDerivationCarriesBound {
        /// The offending derivation.
        derivation: Derivation,
    },
    /// `Unknown` derivation carries any numeric claim.
    #[error("unknown derivation cannot carry numeric claims")]
    UnknownCarriesNumericClaim,
    /// `Expected` domain without a probability model.
    #[error("expected domain requires probability_model")]
    ExpectedRequiresProbabilityModel,
    /// Probability model on a non-`Expected` domain.
    #[error("probability_model requires expected domain")]
    ProbabilityModelRequiresExpectedDomain,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assumption::{AssumptionPredicate, AssumptionState, AssumptionTier};
    use crate::axes::ProbabilityModel;
    use crate::quantity::IntegerText;

    fn int(n: i128) -> NumericValue {
        NumericValue::Integer(IntegerText::from_i128(n))
    }

    fn base_result() -> BoundResult {
        BoundResult {
            schema_version: BOUND_RESULT_SCHEMA_VERSION.to_owned(),
            subject: BoundSubject {
                scope: "loop-region-1".to_owned(),
                span: None,
                problem: None,
            },
            cost_kind: CostKind::IterationCount,
            value: BoundValue::default(),
            derivation: Derivation::UpperBound,
            domain: CostDomain::WorstCase,
            probability_model: None,
            termination: Termination::ProvenTerminating,
            coverage: Coverage::Complete,
            validation: ValidationLevel::CheckedRules,
            optimization: OptimizationStatus::SafeUpperBound,
            provenance: Provenance {
                rule: VersionedRef {
                    id: "loop-sum".to_owned(),
                    version: "1".to_owned(),
                    digest: None,
                },
                library_model: None,
                problem: None,
                program: None,
                env: None,
            },
            assumptions: Vec::new(),
            evidence: Vec::new(),
            unresolved: Vec::new(),
        }
    }

    #[test]
    fn valid_upper_bound_round_trips() {
        let mut r = base_result();
        r.value.upper = Some(int(20_000));
        r.value.symbolic = Some(SymbolicBound {
            expression: "N*(N-1)/2".to_owned(),
            asymptotic_upper: Some("O(N^2)".to_owned()),
            asymptotic_tight: None,
            asymptotic_domain: Some("N>=2".to_owned()),
            variables: vec!["N".to_owned()],
            variable_spans: BTreeMap::new(),
        });
        assert!(r.validate().is_ok());
        assert_eq!(r.sound_upper_bound(), Some(&int(20_000)));
        assert_eq!(r.sound_lower_bound(), None);
        assert!(!r.is_conditional());

        let json = serde_json::to_string_pretty(&r).unwrap();
        let back: BoundResult = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn empirical_margin_is_never_a_sound_bound() {
        let mut r = base_result();
        r.derivation = Derivation::Empirical;
        // The E3-style f64 + outward-epsilon margin: reported as an estimate.
        r.value.estimate = NumericValue::from_f64(7.800_000_001e6);
        assert!(r.validate().is_ok());
        assert!(!r.is_sound());
        assert_eq!(r.sound_upper_bound(), None);
        assert_eq!(r.sound_lower_bound(), None);

        // Even if a buggy producer puts the number in `upper`, validation
        // rejects it: empirical results cannot pose as sound bounds.
        r.value.upper = Some(int(8_000_000));
        let violations = r.validate().unwrap_err();
        assert!(
            violations.contains(&ContractViolation::NonSoundDerivationCarriesBound {
                derivation: Derivation::Empirical,
            })
        );
        // And the query API still refuses to surface it.
        assert_eq!(r.sound_upper_bound(), None);
    }

    #[test]
    fn estimate_requires_estimate_field() {
        let mut r = base_result();
        r.derivation = Derivation::Estimate;
        r.cost_kind = CostKind::ElapsedMsEstimate;
        let violations = r.validate().unwrap_err();
        assert!(violations.contains(&ContractViolation::MissingEstimate));
    }

    #[test]
    fn interval_and_exact_shapes() {
        let mut r = base_result();
        r.derivation = Derivation::Interval;
        r.value.lower = Some(int(3));
        r.value.upper = Some(int(9));
        assert!(r.validate().is_ok());
        assert_eq!(r.sound_upper_bound(), Some(&int(9)));
        assert_eq!(r.sound_lower_bound(), Some(&int(3)));

        r.derivation = Derivation::Exact;
        r.value = BoundValue {
            value: Some(int(7)),
            ..BoundValue::default()
        };
        assert!(r.validate().is_ok());
        assert_eq!(r.sound_upper_bound(), Some(&int(7)));
        assert_eq!(r.sound_lower_bound(), Some(&int(7)));
    }

    #[test]
    fn unknown_carries_no_numeric_claim() {
        let mut r = base_result();
        r.derivation = Derivation::Unknown;
        assert!(r.validate().is_ok()); // symbolic allowed, numerics absent
        r.value.upper = Some(int(1));
        assert!(r.validate().is_err());
    }

    #[test]
    fn expected_domain_requires_probability_model() {
        let mut r = base_result();
        r.domain = CostDomain::Expected;
        r.derivation = Derivation::UpperBound;
        r.value.upper = Some(int(400));
        assert!(
            r.validate()
                .unwrap_err()
                .contains(&ContractViolation::ExpectedRequiresProbabilityModel)
        );

        r.probability_model = Some(ProbabilityModel {
            id: "hashmap-expected-cost".to_owned(),
            version: "1".to_owned(),
            parameters: BTreeMap::default(),
        });
        assert!(r.validate().is_ok());

        // A deterministic domain must not smuggle a probability model in.
        r.domain = CostDomain::WorstCase;
        assert!(
            r.validate()
                .unwrap_err()
                .contains(&ContractViolation::ProbabilityModelRequiresExpectedDomain)
        );
    }

    #[test]
    fn conditional_result_tracks_open_assumptions() {
        let mut r = base_result();
        r.value.upper = Some(int(100));
        r.assumptions.push(Assumption {
            id: "a1".to_owned(),
            tier: AssumptionTier::InputDomain,
            predicate: AssumptionPredicate {
                kind: "reader_contract".to_owned(),
                parameters: BTreeMap::from([("symbol".to_owned(), "N".to_owned())]),
            },
            state: AssumptionState::Eligible,
            depends_on: Vec::new(),
            residuals: Vec::new(),
        });
        assert!(r.is_conditional());
        assert_eq!(r.open_assumption_ids().collect::<Vec<_>>(), ["a1"]);

        r.assumptions[0].state = AssumptionState::Discharged {
            basis: crate::assumption::DischargeBasis::Proven,
        };
        assert!(!r.is_conditional());
    }

    #[test]
    fn schema_version_is_enforced() {
        let mut r = base_result();
        r.value.upper = Some(int(1));
        r.schema_version = "draft-0".to_owned();
        assert!(
            r.validate()
                .unwrap_err()
                .contains(&ContractViolation::SchemaVersionMismatch {
                    expected: BOUND_RESULT_SCHEMA_VERSION,
                    found: "draft-0".to_owned(),
                })
        );
    }
}
