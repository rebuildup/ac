//! Assumption profiles and dependent-conclusion invalidation (§2.4, M1′).
//!
//! An [`Assumption`] is a typed, local, verifiable predicate — never a
//! restatement of the cost conclusion it supports (circularity is rejected by
//! [`AssumptionLedger`]). Each assumption carries a tier, a lifecycle
//! [`AssumptionState`], and residual obligations; conclusions registered in the
//! same [`AssumptionLedger`] are invalidated when any transitively depended-on
//! assumption is refuted or rejected.
//!
//! Lifecycle (§2.4): `candidate → eligible | unverified → discharged |
//! refuted`; missing eligibility evidence yields `rejected`. Only
//! [`DischargeBasis::Proven`] or [`DischargeBasis::ContractPinned`] discharge
//! an assumption — a runner trial success is evidence, not a proof, and can
//! refute but never discharge.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Assumption tier (§2.4): environment/contract, input domain, or program
/// invariant. Tiers have different eligibility evidence requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssumptionTier {
    /// Tier 1: environment and contract facts (target pointer width, type
    /// widths, pinned library contracts). Requires recorded target/version/
    /// settings and contract matching; an unconfirmed contract is never
    /// treated as fixed.
    #[serde(rename = "environment_contract")]
    EnvContract,
    /// Tier 2: input-domain facts extracted from the problem statement.
    /// Requires original-text provenance and the extraction state.
    InputDomain,
    /// Tier 3: program invariants issued by a specific inference rule under
    /// that rule's eligibility conditions (e.g. BFS enqueue-once). Requires
    /// per-rule eligibility evidence and enumerated residual obligations.
    ProgramInvariant,
}

impl AssumptionTier {
    /// Evidence tags that must be present in an [`EligibilityContext`] for an
    /// assumption of this tier to become `eligible`.
    #[must_use]
    pub fn required_evidence(&self) -> &'static [&'static str] {
        match self {
            Self::EnvContract => &["environment_pinned", "contract_confirmed"],
            Self::InputDomain => &["problem_provenance", "extraction_verified"],
            Self::ProgramInvariant => &["rule_eligibility_evidence", "residuals_enumerated"],
        }
    }
}

/// Why an assumption failed its tier's eligibility requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IneligibilityReason {
    /// Tier 1: target/version/settings were not pinned.
    #[serde(rename = "environment_not_pinned")]
    EnvNotPinned,
    /// Tier 1: the relied-upon contract was not confirmed against a pinned
    /// version.
    ContractUnconfirmed,
    /// Tier 2: no original-text provenance was recorded.
    MissingProblemProvenance,
    /// Tier 2: the extraction state is unknown.
    ExtractionStateUnknown,
    /// Tier 3: the issuing rule's eligibility evidence is missing.
    MissingRuleEligibilityEvidence,
    /// Tier 3: residual obligations were not enumerated.
    ResidualObligationsUnrecorded,
}

const TAG_ENV_PINNED: &str = "environment_pinned";
const TAG_CONTRACT_CONFIRMED: &str = "contract_confirmed";
const TAG_PROBLEM_PROVENANCE: &str = "problem_provenance";
const TAG_EXTRACTION_VERIFIED: &str = "extraction_verified";
const TAG_RULE_EVIDENCE: &str = "rule_eligibility_evidence";
const TAG_RESIDUALS_ENUMERATED: &str = "residuals_enumerated";

fn reason_for_tag(tag: &str) -> IneligibilityReason {
    match tag {
        TAG_ENV_PINNED => IneligibilityReason::EnvNotPinned,
        TAG_CONTRACT_CONFIRMED => IneligibilityReason::ContractUnconfirmed,
        TAG_PROBLEM_PROVENANCE => IneligibilityReason::MissingProblemProvenance,
        TAG_EXTRACTION_VERIFIED => IneligibilityReason::ExtractionStateUnknown,
        TAG_RULE_EVIDENCE => IneligibilityReason::MissingRuleEligibilityEvidence,
        _ => IneligibilityReason::ResidualObligationsUnrecorded,
    }
}

/// Evidence available when evaluating an assumption's eligibility.
///
/// A set of confirmed evidence tags; which tags a tier requires is defined by
/// [`AssumptionTier::required_evidence`]. Not itself serialized — it is an
/// evaluation input, not a contract artifact.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EligibilityContext {
    /// Confirmed evidence tags, e.g. `"environment_pinned"`.
    pub confirmed: BTreeSet<String>,
}

impl EligibilityContext {
    /// A context confirming every known evidence tag.
    #[must_use]
    pub fn all_confirmed() -> Self {
        Self {
            confirmed: [
                TAG_ENV_PINNED,
                TAG_CONTRACT_CONFIRMED,
                TAG_PROBLEM_PROVENANCE,
                TAG_EXTRACTION_VERIFIED,
                TAG_RULE_EVIDENCE,
                TAG_RESIDUALS_ENUMERATED,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        }
    }

    /// A context confirming nothing.
    #[must_use]
    pub fn none_confirmed() -> Self {
        Self::default()
    }

    /// Adds a confirmed evidence tag.
    pub fn confirm(&mut self, tag: &str) {
        self.confirmed.insert(tag.to_owned());
    }
}

/// How an assumption was discharged. Runner observations are deliberately
/// absent: trial success is not a proof (§2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DischargeBasis {
    /// Proven by a verified rule or proof.
    Proven,
    /// Fixed by the environment or a pinned contract.
    ContractPinned,
}

/// Lifecycle state of an assumption (§2.4).
///
/// `candidate → eligible | unverified → discharged | refuted`; an assumption
/// that fails eligibility becomes `rejected`. `refuted` and `rejected` are
/// invalidating: every conclusion that transitively depends on the
/// assumption is invalidated by [`AssumptionLedger`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AssumptionState {
    /// Registered but not yet evaluated.
    Candidate,
    /// Eligibility evidence confirmed; still unproven — results depending on
    /// it are conditional.
    Eligible,
    /// Recorded without (or pending) eligibility evaluation.
    Unverified,
    /// Verified and no longer a live obligation.
    Discharged {
        /// What discharged it.
        basis: DischargeBasis,
    },
    /// Refuted by a counterexample or static contradiction. Invalidates
    /// dependent conclusions.
    Refuted {
        /// Why it was refuted (e.g. the counterexample description).
        reason: String,
    },
    /// Failed its tier's eligibility requirements. Invalidates dependent
    /// conclusions — they were built on an ineligible assumption.
    Rejected {
        /// The unmet requirements.
        reasons: Vec<IneligibilityReason>,
    },
}

impl AssumptionState {
    /// Whether the assumption still leaves dependent conclusions conditional
    /// (candidate, eligible, or unverified — i.e. not settled).
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Candidate | Self::Eligible | Self::Unverified)
    }

    /// Whether the assumption invalidates dependent conclusions.
    #[must_use]
    pub fn invalidates(&self) -> bool {
        matches!(self, Self::Refuted { .. } | Self::Rejected { .. })
    }
}

/// A typed assumption predicate. `kind` names the predicate family
/// (e.g. `"reader_contract"`, `"no_overflow"`, `"enqueued_at_most_once"`);
/// parameter schemas are owned by the issuing rule/work unit, keeping this
/// crate independent of any specific analyzer (R9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssumptionPredicate {
    /// Predicate family identifier.
    pub kind: String,
    /// Predicate parameters as declared by the issuing rule.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
}

/// What an assumption or conclusion depends on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DependencyRef {
    /// Another assumption.
    Assumption(String),
    /// A registered conclusion (e.g. a bound result id).
    Conclusion(String),
}

/// A local, verifiable assumption attached to analysis results (§2.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assumption {
    /// Stable identifier, unique within its ledger/report.
    pub id: String,
    /// Assumption tier.
    pub tier: AssumptionTier,
    /// The assumed predicate.
    pub predicate: AssumptionPredicate,
    /// Lifecycle state.
    pub state: AssumptionState,
    /// Other nodes this assumption relies on. Used for cycle rejection and
    /// transitive invalidation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<DependencyRef>,
    /// Residual obligations that remain even if the assumption holds
    /// (e.g. unproven aliasing for a Tier-3 invariant).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub residuals: Vec<String>,
}

impl Assumption {
    /// Checks the assumption's predicate against its tier's eligibility
    /// requirements (§2.4 M1′).
    ///
    /// # Errors
    ///
    /// Returns the list of unmet [`IneligibilityReason`]s; empty `Ok` means
    /// the assumption may transition to [`AssumptionState::Eligible`].
    pub fn check_eligibility(
        &self,
        context: &EligibilityContext,
    ) -> Result<(), Vec<IneligibilityReason>> {
        let missing: Vec<IneligibilityReason> = self
            .tier
            .required_evidence()
            .iter()
            .filter(|tag| !context.confirmed.contains(**tag))
            .map(|tag| reason_for_tag(tag))
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing)
        }
    }
}

/// Status of a registered conclusion with respect to its assumptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConclusionStatus {
    /// Not registered in the ledger.
    Unknown,
    /// Unconditional: every transitively depended-on assumption is discharged.
    Unconditional,
    /// Conditional: depends on assumptions that are still open.
    Conditional {
        /// Open (non-discharged, non-invalidating) assumption ids.
        open: Vec<String>,
    },
    /// Invalidated: transitively depends on a refuted or rejected
    /// assumption (or on an invalidated conclusion).
    Invalidated {
        /// Ids of the invalidating assumptions found.
        causes: Vec<String>,
    },
}

/// Ledger of assumptions and the conclusions that depend on them.
///
/// Enforces the §2.4 rules: eligibility-gated lifecycle transitions,
/// dependency-cycle rejection, and invalidation of dependent conclusions on
/// refutation/rejection.
#[derive(Debug, Default)]
pub struct AssumptionLedger {
    assumptions: BTreeMap<String, Assumption>,
    /// Conclusion id → ids of the assumptions it directly depends on.
    conclusions: BTreeMap<String, Vec<String>>,
}

/// A rejected ledger operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    /// An assumption id is already registered.
    #[error("duplicate assumption id {0:?}")]
    DuplicateAssumption(String),
    /// A referenced assumption does not exist.
    #[error("unknown assumption {0:?}")]
    UnknownAssumption(String),
    /// A lifecycle transition that §2.4 does not allow.
    #[error("invalid assumption state transition from {from:?} to {to:?}")]
    InvalidTransition {
        /// Current state.
        from: AssumptionState,
        /// Requested state.
        to: AssumptionState,
    },
    /// A conclusion id is already registered.
    #[error("duplicate conclusion id {0:?}")]
    DuplicateConclusion(String),
    /// Registering the node would create a dependency cycle.
    #[error("dependency cycle detected involving {0:?}")]
    CycleDetected(String),
    /// A conclusion depends on an assumption that is already invalidating.
    #[error("conclusion depends on invalidating assumption {assumption:?} in state {state:?}")]
    InvalidDependency {
        /// The invalidating assumption id.
        assumption: String,
        /// Its state.
        state: AssumptionState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum NodeKey {
    Assumption(String),
    Conclusion(String),
}

impl AssumptionLedger {
    /// An empty ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new assumption. It must start in
    /// [`AssumptionState::Candidate`]; dependency cycles are rejected.
    ///
    /// # Errors
    ///
    /// - [`LedgerError::DuplicateAssumption`] if the id exists.
    /// - [`LedgerError::InvalidTransition`] if the initial state is not
    ///   `Candidate`.
    /// - [`LedgerError::CycleDetected`] if `depends_on` closes a cycle.
    pub fn register_assumption(&mut self, assumption: Assumption) -> Result<(), LedgerError> {
        if self.assumptions.contains_key(&assumption.id) {
            return Err(LedgerError::DuplicateAssumption(assumption.id));
        }
        if assumption.state != AssumptionState::Candidate {
            return Err(LedgerError::InvalidTransition {
                from: assumption.state.clone(),
                to: AssumptionState::Candidate,
            });
        }
        let node = NodeKey::Assumption(assumption.id.clone());
        for dep in &assumption.depends_on {
            if self.reaches(&Self::node_key(dep), &node) {
                return Err(LedgerError::CycleDetected(assumption.id));
            }
        }
        // Self-dependency is a trivial cycle.
        if assumption
            .depends_on
            .iter()
            .any(|d| matches!(d, DependencyRef::Assumption(id) if *id == assumption.id))
        {
            return Err(LedgerError::CycleDetected(assumption.id));
        }
        self.assumptions.insert(assumption.id.clone(), assumption);
        Ok(())
    }

    /// Registers a conclusion depending on the given assumptions.
    ///
    /// # Errors
    ///
    /// - [`LedgerError::UnknownAssumption`] if a dependency is not registered.
    /// - [`LedgerError::InvalidDependency`] if a dependency already
    ///   invalidates (refuted/rejected).
    /// - [`LedgerError::CycleDetected`] if the dependency closes a cycle.
    pub fn register_conclusion(
        &mut self,
        conclusion_id: &str,
        assumption_ids: &[String],
    ) -> Result<(), LedgerError> {
        if self.conclusions.contains_key(conclusion_id) {
            return Err(LedgerError::DuplicateConclusion(conclusion_id.to_owned()));
        }
        for id in assumption_ids {
            let assumption = self
                .assumptions
                .get(id)
                .ok_or_else(|| LedgerError::UnknownAssumption(id.clone()))?;
            if assumption.state.invalidates() {
                return Err(LedgerError::InvalidDependency {
                    assumption: id.clone(),
                    state: assumption.state.clone(),
                });
            }
        }
        let node = NodeKey::Conclusion(conclusion_id.to_owned());
        for id in assumption_ids {
            if self.reaches(&NodeKey::Assumption(id.clone()), &node) {
                return Err(LedgerError::CycleDetected(conclusion_id.to_owned()));
            }
        }
        self.conclusions
            .insert(conclusion_id.to_owned(), assumption_ids.to_vec());
        Ok(())
    }

    /// Runs eligibility evaluation: `Candidate → Eligible` when all required
    /// evidence is confirmed, otherwise `Candidate → Rejected`.
    ///
    /// # Errors
    ///
    /// [`LedgerError::UnknownAssumption`] or [`LedgerError::InvalidTransition`]
    /// when the assumption is not in `Candidate` state.
    pub fn evaluate_eligibility(
        &mut self,
        id: &str,
        context: &EligibilityContext,
    ) -> Result<(), LedgerError> {
        let assumption = self
            .assumptions
            .get(id)
            .ok_or_else(|| LedgerError::UnknownAssumption(id.to_owned()))?;
        if assumption.state != AssumptionState::Candidate {
            return Err(LedgerError::InvalidTransition {
                from: assumption.state.clone(),
                to: AssumptionState::Eligible,
            });
        }
        let next = match assumption.check_eligibility(context) {
            Ok(()) => AssumptionState::Eligible,
            Err(reasons) => AssumptionState::Rejected { reasons },
        };
        if let Some(a) = self.assumptions.get_mut(id) {
            a.state = next;
        }
        Ok(())
    }

    /// Records an assumption as verified without full eligibility evaluation
    /// (`Candidate → Unverified`).
    ///
    /// # Errors
    ///
    /// [`LedgerError::UnknownAssumption`] or [`LedgerError::InvalidTransition`].
    pub fn mark_unverified(&mut self, id: &str) -> Result<(), LedgerError> {
        self.transition(id, AssumptionState::Unverified)
    }

    /// Discharges an assumption (`Eligible | Unverified → Discharged`).
    ///
    /// # Errors
    ///
    /// [`LedgerError::UnknownAssumption`] or [`LedgerError::InvalidTransition`].
    pub fn discharge(&mut self, id: &str, basis: DischargeBasis) -> Result<(), LedgerError> {
        self.transition(id, AssumptionState::Discharged { basis })
    }

    /// Refutes an assumption (`Candidate | Eligible | Unverified → Refuted`).
    /// Returns the ids of conclusions invalidated by this refutation
    /// (transitively).
    ///
    /// # Errors
    ///
    /// [`LedgerError::UnknownAssumption`] or [`LedgerError::InvalidTransition`].
    pub fn refute(&mut self, id: &str, reason: &str) -> Result<Vec<String>, LedgerError> {
        self.transition(
            id,
            AssumptionState::Refuted {
                reason: reason.to_owned(),
            },
        )?;
        Ok(self.invalidated_conclusions())
    }

    /// Reads an assumption's current state.
    #[must_use]
    pub fn assumption_state(&self, id: &str) -> Option<&AssumptionState> {
        self.assumptions.get(id).map(|a| &a.state)
    }

    /// Status of a registered conclusion.
    #[must_use]
    pub fn conclusion_status(&self, conclusion_id: &str) -> ConclusionStatus {
        let Some(deps) = self.conclusions.get(conclusion_id) else {
            return ConclusionStatus::Unknown;
        };
        let mut open = BTreeSet::new();
        let mut causes = BTreeSet::new();
        for dep in deps {
            self.collect_assumption_status(
                &NodeKey::Assumption(dep.clone()),
                &mut BTreeSet::new(),
                &mut open,
                &mut causes,
            );
        }
        if !causes.is_empty() {
            ConclusionStatus::Invalidated {
                causes: causes.into_iter().collect(),
            }
        } else if open.is_empty() {
            ConclusionStatus::Unconditional
        } else {
            ConclusionStatus::Conditional {
                open: open.into_iter().collect(),
            }
        }
    }

    /// Ids of all registered conclusions currently invalidated (transitively
    /// dependent on a refuted or rejected assumption).
    #[must_use]
    pub fn invalidated_conclusions(&self) -> Vec<String> {
        self.conclusions
            .keys()
            .filter(|id| {
                matches!(
                    self.conclusion_status(id),
                    ConclusionStatus::Invalidated { .. }
                )
            })
            .cloned()
            .collect()
    }

    fn transition(&mut self, id: &str, to: AssumptionState) -> Result<(), LedgerError> {
        let assumption = self
            .assumptions
            .get(id)
            .ok_or_else(|| LedgerError::UnknownAssumption(id.to_owned()))?;
        let from = assumption.state.clone();
        if !can_transition(&from, &to) {
            return Err(LedgerError::InvalidTransition { from, to });
        }
        if let Some(a) = self.assumptions.get_mut(id) {
            a.state = to;
        }
        Ok(())
    }

    /// Whether `from_node` can reach `to_node` following dependency edges
    /// (assumption → `depends_on`, conclusion → its assumptions).
    fn reaches(&self, from: &NodeKey, to: &NodeKey) -> bool {
        let mut visited = BTreeSet::new();
        let mut stack = vec![from.clone()];
        while let Some(node) = stack.pop() {
            if node == *to {
                return true;
            }
            if !visited.insert(node.clone()) {
                continue;
            }
            stack.extend(self.edges(&node));
        }
        false
    }

    fn edges(&self, node: &NodeKey) -> Vec<NodeKey> {
        match node {
            NodeKey::Assumption(id) => self
                .assumptions
                .get(id)
                .map(|a| a.depends_on.iter().map(Self::node_key).collect())
                .unwrap_or_default(),
            NodeKey::Conclusion(id) => self
                .conclusions
                .get(id)
                .map(|deps| {
                    deps.iter()
                        .map(|d| NodeKey::Assumption(d.clone()))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    fn node_key(dep: &DependencyRef) -> NodeKey {
        match dep {
            DependencyRef::Assumption(id) => NodeKey::Assumption(id.clone()),
            DependencyRef::Conclusion(id) => NodeKey::Conclusion(id.clone()),
        }
    }

    /// DFS from an assumption node, collecting open assumption ids and
    /// invalidating assumption ids reachable through the dependency graph.
    fn collect_assumption_status(
        &self,
        node: &NodeKey,
        visited: &mut BTreeSet<NodeKey>,
        open: &mut BTreeSet<String>,
        causes: &mut BTreeSet<String>,
    ) {
        if !visited.insert(node.clone()) {
            return;
        }
        match node {
            NodeKey::Assumption(id) => {
                let Some(a) = self.assumptions.get(id) else {
                    // Forward reference to an unregistered assumption: treat
                    // as an unresolved open obligation.
                    open.insert(id.clone());
                    return;
                };
                if a.state.invalidates() {
                    causes.insert(id.clone());
                } else if a.state.is_open() {
                    open.insert(id.clone());
                }
                // Discharged assumptions still propagate: their own
                // dependencies were obligations of the discharger, not of
                // this conclusion — but an assumption discharged *because*
                // of another open assumption would be a contract violation
                // upstream, so we do not recurse past discharged nodes.
                if !matches!(a.state, AssumptionState::Discharged { .. }) {
                    for dep in &a.depends_on {
                        self.collect_assumption_status(&Self::node_key(dep), visited, open, causes);
                    }
                }
            }
            NodeKey::Conclusion(id) => {
                if let Some(deps) = self.conclusions.get(id) {
                    for dep in deps {
                        self.collect_assumption_status(
                            &NodeKey::Assumption(dep.clone()),
                            visited,
                            open,
                            causes,
                        );
                    }
                }
            }
        }
    }
}

/// The §2.4 lifecycle: `candidate → eligible | unverified → discharged |
/// refuted`; eligibility failure yields `rejected` (only from `candidate`,
/// via [`AssumptionLedger::evaluate_eligibility`]). Terminal states accept no
/// outgoing transition.
///
/// `Candidate → Refuted` is allowed because a counterexample is evidence and
/// can arrive before eligibility is evaluated; `Candidate → Discharged` is
/// not, because discharge asserts verification which presumes the
/// eligibility assessment has run.
fn can_transition(from: &AssumptionState, to: &AssumptionState) -> bool {
    use AssumptionState as S;
    matches!(
        (from, to),
        (
            S::Candidate,
            S::Eligible | S::Unverified | S::Rejected { .. } | S::Refuted { .. }
        ) | (
            S::Eligible | S::Unverified,
            S::Discharged { .. } | S::Refuted { .. }
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assumption(id: &str, tier: AssumptionTier) -> Assumption {
        Assumption {
            id: id.to_owned(),
            tier,
            predicate: AssumptionPredicate {
                kind: "test_predicate".to_owned(),
                parameters: BTreeMap::new(),
            },
            state: AssumptionState::Candidate,
            depends_on: Vec::new(),
            residuals: Vec::new(),
        }
    }

    #[test]
    fn eligibility_is_per_tier() {
        let mut ledger = AssumptionLedger::new();
        ledger
            .register_assumption(assumption("t1", AssumptionTier::EnvContract))
            .unwrap();
        ledger
            .register_assumption(assumption("t2", AssumptionTier::InputDomain))
            .unwrap();
        ledger
            .register_assumption(assumption("t3", AssumptionTier::ProgramInvariant))
            .unwrap();

        // Nothing confirmed: all rejected with tier-appropriate reasons.
        ledger
            .evaluate_eligibility("t1", &EligibilityContext::none_confirmed())
            .unwrap();
        ledger
            .evaluate_eligibility("t2", &EligibilityContext::none_confirmed())
            .unwrap();
        ledger
            .evaluate_eligibility("t3", &EligibilityContext::none_confirmed())
            .unwrap();
        assert!(matches!(
            ledger.assumption_state("t1"),
            Some(AssumptionState::Rejected { reasons })
                if reasons.contains(&IneligibilityReason::ContractUnconfirmed)
        ));
        assert!(matches!(
            ledger.assumption_state("t2"),
            Some(AssumptionState::Rejected { reasons })
                if reasons.contains(&IneligibilityReason::MissingProblemProvenance)
        ));
        assert!(matches!(
            ledger.assumption_state("t3"),
            Some(AssumptionState::Rejected { reasons })
                if reasons.contains(&IneligibilityReason::MissingRuleEligibilityEvidence)
        ));

        // Full evidence: all eligible.
        let mut ledger = AssumptionLedger::new();
        for (id, tier) in [
            ("t1", AssumptionTier::EnvContract),
            ("t2", AssumptionTier::InputDomain),
            ("t3", AssumptionTier::ProgramInvariant),
        ] {
            ledger.register_assumption(assumption(id, tier)).unwrap();
            ledger
                .evaluate_eligibility(id, &EligibilityContext::all_confirmed())
                .unwrap();
            assert_eq!(
                ledger.assumption_state(id),
                Some(&AssumptionState::Eligible)
            );
        }
    }

    #[test]
    fn lifecycle_transitions_are_enforced() {
        let mut ledger = AssumptionLedger::new();
        ledger
            .register_assumption(assumption("a", AssumptionTier::InputDomain))
            .unwrap();

        // Discharge requires passing through eligible/unverified first.
        assert!(matches!(
            ledger.discharge("a", DischargeBasis::Proven),
            Err(LedgerError::InvalidTransition { .. })
        ));
        ledger.mark_unverified("a").unwrap();
        ledger
            .discharge("a", DischargeBasis::ContractPinned)
            .unwrap();
        assert!(matches!(
            ledger.assumption_state("a"),
            Some(AssumptionState::Discharged {
                basis: DischargeBasis::ContractPinned
            })
        ));

        // Terminal states reject further transitions.
        assert!(matches!(
            ledger.discharge("a", DischargeBasis::Proven),
            Err(LedgerError::InvalidTransition { .. })
        ));
        assert!(matches!(
            ledger.mark_unverified("a"),
            Err(LedgerError::InvalidTransition { .. })
        ));
    }

    #[test]
    fn refutation_invalidates_transitive_dependents() {
        let mut ledger = AssumptionLedger::new();
        // b depends on a; conclusion c1 depends on b; c2 depends on a.
        let mut a = assumption("a", AssumptionTier::ProgramInvariant);
        a.depends_on = vec![];
        let mut b = assumption("b", AssumptionTier::ProgramInvariant);
        b.depends_on = vec![DependencyRef::Assumption("a".to_owned())];
        ledger.register_assumption(a).unwrap();
        ledger.register_assumption(b).unwrap();
        ledger.register_conclusion("c1", &["b".to_owned()]).unwrap();
        ledger.register_conclusion("c2", &["a".to_owned()]).unwrap();

        // Before refutation both conclusions are conditional (open states).
        assert!(matches!(
            ledger.conclusion_status("c1"),
            ConclusionStatus::Conditional { .. }
        ));

        let invalidated = ledger.refute("a", "counterexample: input x=3").unwrap();
        assert!(invalidated.contains(&"c1".to_owned()));
        assert!(invalidated.contains(&"c2".to_owned()));
        assert!(matches!(
            ledger.conclusion_status("c1"),
            ConclusionStatus::Invalidated { ref causes } if causes == &["a".to_owned()]
        ));
        assert!(matches!(
            ledger.conclusion_status("c2"),
            ConclusionStatus::Invalidated { .. }
        ));
    }

    #[test]
    fn rejected_assumption_invalidates_dependents() {
        let mut ledger = AssumptionLedger::new();
        ledger
            .register_assumption(assumption("a", AssumptionTier::EnvContract))
            .unwrap();
        ledger.register_conclusion("c", &["a".to_owned()]).unwrap();
        ledger
            .evaluate_eligibility("a", &EligibilityContext::none_confirmed())
            .unwrap();
        assert!(matches!(
            ledger.assumption_state("a"),
            Some(AssumptionState::Rejected { .. })
        ));
        assert!(matches!(
            ledger.conclusion_status("c"),
            ConclusionStatus::Invalidated { .. }
        ));
    }

    #[test]
    fn discharged_assumptions_close_conditional_results() {
        let mut ledger = AssumptionLedger::new();
        ledger
            .register_assumption(assumption("a", AssumptionTier::InputDomain))
            .unwrap();
        ledger.register_conclusion("c", &["a".to_owned()]).unwrap();
        ledger
            .evaluate_eligibility(
                "a",
                &EligibilityContext {
                    confirmed: [
                        "problem_provenance".to_owned(),
                        "extraction_verified".to_owned(),
                    ]
                    .into_iter()
                    .collect(),
                },
            )
            .unwrap();
        assert!(matches!(
            ledger.conclusion_status("c"),
            ConclusionStatus::Conditional { .. }
        ));
        ledger.discharge("a", DischargeBasis::Proven).unwrap();
        assert_eq!(
            ledger.conclusion_status("c"),
            ConclusionStatus::Unconditional
        );
    }

    #[test]
    fn dependency_cycles_are_rejected() {
        let mut ledger = AssumptionLedger::new();

        // Assumption↔assumption cycle: e depends on f, f depends on e.
        let mut e = assumption("e", AssumptionTier::ProgramInvariant);
        e.depends_on = vec![DependencyRef::Assumption("f".to_owned())];
        ledger.register_assumption(e).unwrap();
        let mut f = assumption("f", AssumptionTier::ProgramInvariant);
        f.depends_on = vec![DependencyRef::Assumption("e".to_owned())];
        assert!(matches!(
            ledger.register_assumption(f),
            Err(LedgerError::CycleDetected(_))
        ));

        // Assumption↔conclusion cycle: x depends on conclusion cx, and cx
        // depends on x.
        let mut x = assumption("x", AssumptionTier::ProgramInvariant);
        x.depends_on = vec![DependencyRef::Conclusion("cx".to_owned())];
        ledger.register_assumption(x).unwrap();
        assert!(matches!(
            ledger.register_conclusion("cx", &["x".to_owned()]),
            Err(LedgerError::CycleDetected(_))
        ));
    }

    #[test]
    fn self_dependency_is_a_cycle() {
        let mut ledger = AssumptionLedger::new();
        let mut a = assumption("a", AssumptionTier::ProgramInvariant);
        a.depends_on = vec![DependencyRef::Assumption("a".to_owned())];
        assert!(matches!(
            ledger.register_assumption(a),
            Err(LedgerError::CycleDetected(_))
        ));
    }

    #[test]
    fn conclusion_cannot_depend_on_invalidating_assumption() {
        let mut ledger = AssumptionLedger::new();
        ledger
            .register_assumption(assumption("a", AssumptionTier::InputDomain))
            .unwrap();
        ledger.refute("a", "static contradiction").unwrap();
        assert!(matches!(
            ledger.register_conclusion("c", &["a".to_owned()]),
            Err(LedgerError::InvalidDependency { .. })
        ));
    }

    #[test]
    fn unknown_references_are_rejected() {
        let mut ledger = AssumptionLedger::new();
        assert!(matches!(
            ledger.register_conclusion("c", &["ghost".to_owned()]),
            Err(LedgerError::UnknownAssumption(_))
        ));
        assert!(matches!(
            ledger.discharge("ghost", DischargeBasis::Proven),
            Err(LedgerError::UnknownAssumption(_))
        ));
        assert_eq!(
            ledger.register_assumption(assumption("a", AssumptionTier::InputDomain)),
            Ok(())
        );
        assert!(matches!(
            ledger.register_assumption(assumption("a", AssumptionTier::InputDomain)),
            Err(LedgerError::DuplicateAssumption(_))
        ));
    }
}
