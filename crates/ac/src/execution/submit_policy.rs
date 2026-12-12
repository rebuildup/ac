//! Conditional-submission policy evaluation (issue #501;
//! `docs/requirements/local-first.md` §7, ADR-0021 D3).
//!
//! This module is the pure decision core of §7: it never touches the
//! network, the store, or the filesystem. Callers (the daemon's
//! `submit.evaluate` handler and the save watcher's armed-submit hook)
//! assemble [`GateInput`] from live state and act on [`GateVerdict`].
//!
//! Two intent kinds share the same condition evaluation but different
//! gates:
//!
//! - [`IntentKind::Explicit`] — a one-shot explicit submission intent
//!   (`ac submit`). Per §7.1 it is always evaluated as form (b); an
//!   unmet condition yields [`GateVerdict::NeedsOverride`] so the user
//!   confirms the exception exactly once. Only authentication loss and
//!   target/result hard stops block it.
//! - [`IntentKind::Armed`] — the continuous auto-submit arm. It
//!   requires an enabled [`ArmConfig`], an open [`ArmState`], a known
//!   contest window, authenticated session state, a fresh test
//!   generation, and remaining send budget. The standing
//!   [`SubmitPolicy`] applies here: `test_only` never sends,
//!   `conditional` requires the required-test condition, and
//!   `override` additionally requires the arm's explicit
//!   `allow_override` consent because no user is present to confirm
//!   the exception.
//!
//! The required-test-set rule (§7.2) forbids vacuous success: zero
//! comparable required cases is never "all passed", missing/unrun
//! cases and compile/timeout failures are not successes, and
//! execution-only checks (no expected output) never count as answer
//! comparisons — which is also what keeps interactive units honest
//! (§7.2/D4): a manual transcript ending is not a comparable pass.
//!
//! Resource-fit conditions reuse the #502 contract: [`FitRequirements`]
//! names the required [`ac_fit::FitCategory`] per resource and is
//! evaluated against the report's [`ac_fit::FitAssessment`]. Unset
//! requirements never block.

use ac_fit::{FitAssessment, FitRequirements};
use serde::{Deserialize, Serialize};

/// Standing submission policy form (§7.1). Resolved from
/// `submit.policy` in `problem.toml`/`project.toml`; the default is
/// [`Self::TestOnly`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmitPolicy {
    /// (a) Test only: automatic submission never sends.
    #[default]
    TestOnly,
    /// (b) Conditional: send when the required-test condition holds.
    Conditional,
    /// (c) Explicit override: send despite unmet test/resource
    /// conditions; only those conditions are waived.
    Override,
}

impl SubmitPolicy {
    /// Parses the config spelling; `None` for unknown values.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "test_only" => Some(Self::TestOnly),
            "conditional" => Some(Self::Conditional),
            "override" => Some(Self::Override),
            _ => None,
        }
    }

    /// Stable config spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TestOnly => "test_only",
            Self::Conditional => "conditional",
            Self::Override => "override",
        }
    }
}

/// Which cases form the required-test set (§7.2). `Comparable` (the
/// default) requires every case with expected output to pass;
/// `All` additionally requires every execution-only case to have run
/// without failure — it still cannot satisfy the comparable minimum,
/// so a run with zero comparable cases stays vacuous under both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequiredSetKind {
    /// All comparable (expected-output) cases must pass.
    #[default]
    Comparable,
    /// Comparable cases must pass and no other case may fail.
    All,
}

impl RequiredSetKind {
    /// Parses the config spelling; `None` for unknown values.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "comparable" => Some(Self::Comparable),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    /// Stable config spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comparable => "comparable",
            Self::All => "all",
        }
    }
}

/// Continuous auto-submit arm parameters resolved from settings
/// (§7.3: 対象・期間・停止・送信上限・再arm・重複禁止). An enabled arm
/// without `duration_secs` is invalid — the arm window must be
/// explicit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmConfig {
    /// Whether the unit opted into continuous auto-submit. Default
    /// off — saving alone never submits.
    #[serde(default)]
    pub enabled: bool,
    /// Arm window length in seconds from first evaluation; required
    /// when `enabled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    /// Total sends allowed inside one arm window. Default 1 — an arm
    /// is not a resend loop.
    #[serde(default = "default_max_sends")]
    pub max_sends: u32,
    /// Whether the arm may send when only test/resource conditions
    /// are unmet (standing form (c)). Hard stops — auth, target,
    /// deadline, unknown results — are never waived. Default off.
    #[serde(default)]
    pub allow_override: bool,
    /// Whether a closed arm may re-open on a new test generation.
    /// Default off: closing is sticky until configuration changes.
    #[serde(default)]
    pub rearm: bool,
}

fn default_max_sends() -> u32 {
    1
}

impl Default for ArmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            duration_secs: None,
            max_sends: default_max_sends(),
            allow_override: false,
            rearm: false,
        }
    }
}

impl ArmConfig {
    /// Whether the arm is well-formed enough to evaluate. An enabled
    /// arm must declare its window and a positive send budget.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.enabled || (self.duration_secs.is_some_and(|secs| secs > 0) && self.max_sends > 0)
    }
}

/// Durable arm runtime persisted in `.ac/automation.json`. Created on
/// first armed evaluation; carries the send budget consumption, the
/// window deadline, the latest intent, and the auth latch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmState {
    /// Unix milliseconds when the arm window opened.
    #[serde(default)]
    pub armed_at_ms: i64,
    /// Unix milliseconds when the arm window closes.
    #[serde(default)]
    pub deadline_ms: i64,
    /// Sends already consumed inside this window.
    #[serde(default)]
    pub sends: u32,
    /// Test generation the arm last evaluated; rearm compares against
    /// it so stale generations cannot re-open a closed arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Source SHA-256 the last intent fixed, for audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Close reason once the arm stopped (`send_limit`,
    /// `deadline`, `policy`, …); `None` while open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    /// Latest submission intent tracked by this arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<IntentRecord>,
    /// Unix milliseconds when an auth-related stop latched the arm.
    /// While set, no automatic send runs — only a new explicit
    /// submission intent clears it (§7.3: 認証後の自動送信は行わない).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_latch_ms: Option<i64>,
}

/// One tracked submission intent inside an arm (§7.3 state names).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentRecord {
    /// Lifecycle state (see [`IntentState::as_str`]).
    pub state: String,
    /// Test generation the intent evaluated.
    pub generation: String,
    /// Fixed source SHA-256.
    pub sha256: String,
    /// Submission record id once `sending` began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    /// Stop/block detail for `blocked`/`rejected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Unix milliseconds of the last transition.
    pub updated_at_ms: i64,
}

/// Intent lifecycle states from §7.3. Serialized as `snake_case`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentState {
    /// Policy and target fixed, not yet evaluated.
    Draft,
    /// Bytes/hash/target/auth/terms/tests being cross-checked.
    Evaluating,
    /// Conditions met; a (b) intent may proceed to send.
    Eligible,
    /// Stopped with explicit reasons.
    Blocked,
    /// Single POST in flight.
    Sending,
    /// Officially accepted.
    Ack,
    /// Response ambiguous; reconcile before any resend.
    Unknown,
    /// Matching against official history.
    Reconciling,
    /// Official verdict or definitive non-acceptance reached.
    Terminal,
    /// Refused before POST (token, terms, target mismatch, …).
    Rejected,
}

impl IntentState {
    /// Stable state name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Evaluating => "evaluating",
            Self::Eligible => "eligible",
            Self::Blocked => "blocked",
            Self::Sending => "sending",
            Self::Ack => "ack",
            Self::Unknown => "unknown",
            Self::Reconciling => "reconciling",
            Self::Terminal => "terminal",
            Self::Rejected => "rejected",
        }
    }

    /// Parses a persisted state name; `None` for unknown values.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "draft" => Self::Draft,
            "evaluating" => Self::Evaluating,
            "eligible" => Self::Eligible,
            "blocked" => Self::Blocked,
            "sending" => Self::Sending,
            "ack" => Self::Ack,
            "unknown" => Self::Unknown,
            "reconciling" => Self::Reconciling,
            "terminal" => Self::Terminal,
            "rejected" => Self::Rejected,
            _ => return None,
        })
    }

    /// Whether an unresolved send outcome still owns the intent —
    /// automatic sends must reconcile, never resend (§7.3).
    #[must_use]
    pub fn outcome_unresolved(self) -> bool {
        matches!(self, Self::Unknown | Self::Reconciling)
    }
}

/// Why a send intent stopped or was refused (§7.3 stop conditions and
/// §7.2 condition details). Serialized as `snake_case` for IPC and
/// `automation.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopCondition {
    /// Standing policy is `test_only`; automatic sends never run.
    PolicyTestOnly,
    /// No arm is enabled for this unit.
    Disarmed,
    /// Arm configuration is malformed (missing window/budget).
    ArmInvalid,
    /// Arm window deadline passed.
    DeadlinePassed,
    /// Arm send budget exhausted.
    SendLimitReached,
    /// Arm was closed by an earlier stop and has not re-armed.
    ArmClosed,
    /// Standing override policy without the arm's `allow_override`.
    OverrideNotAllowed,
    /// Source bytes changed since the evaluated generation.
    SourceChanged,
    /// Resolved target no longer matches the intent's problem/account.
    TargetMismatch,
    /// Required-test or resource condition not met.
    ConditionUnmet,
    /// No comparable required cases — vacuous success is forbidden.
    VacuousSuccess,
    /// Test evidence missing, unfinished, or failed to build.
    NoTestEvidence,
    /// Test run did not finish successfully (build/run failure).
    TestRunFailed,
    /// Required comparable cases exist but not all passed.
    CaseNotPassed,
    /// Configured resource-fit requirement unsatisfied.
    ResourceUnmet,
    /// Contest window/rules unknown — automatic sends stop (§7.3).
    TermsUnknown,
    /// Contest window already ended.
    ContestEnded,
    /// Session is unauthenticated.
    AuthLost,
    /// A previous send's outcome is still unresolved; reconcile first.
    ResultUnknown,
    /// Auth loss latched the arm; only a new explicit intent clears it.
    AuthLatched,
}

impl StopCondition {
    /// Human-readable explanation for reports and CLI output.
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::PolicyTestOnly => "submit policy is test_only: automatic submission is disabled",
            Self::Disarmed => "continuous auto-submit is not armed for this unit",
            Self::ArmInvalid => "submit arm is enabled but missing duration_secs or send budget",
            Self::DeadlinePassed => "the arm window deadline has passed",
            Self::SendLimitReached => "the arm send limit is exhausted",
            Self::ArmClosed => "the arm is closed; re-arm requires a configuration change",
            Self::OverrideNotAllowed => "override policy requires the arm's allow_override opt-in",
            Self::SourceChanged => "source bytes changed since the evaluated generation",
            Self::TargetMismatch => "the resolved submission target does not match the intent",
            Self::ConditionUnmet => "the required-test condition is not met",
            Self::VacuousSuccess => "no comparable required cases: vacuous success is not a pass",
            Self::NoTestEvidence => "no finished test run covers the current generation",
            Self::TestRunFailed => "the test run did not finish successfully",
            Self::CaseNotPassed => "not every required comparable case passed",
            Self::ResourceUnmet => "the configured resource-fit requirement is not satisfied",
            Self::TermsUnknown => "contest rules/deadline are unknown; automatic sends stop",
            Self::ContestEnded => "the contest window has ended",
            Self::AuthLost => "AtCoder authentication is not available",
            Self::ResultUnknown => {
                "a previous send outcome is unresolved; reconcile before any resend"
            }
            Self::AuthLatched => {
                "authentication loss latched the arm; a new explicit submit intent is required"
            }
        }
    }
}

/// Who the evaluated intent belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntentKind {
    /// One-shot explicit submission (`ac submit`); evaluated as form
    /// (b) regardless of the standing policy (§7.1).
    Explicit,
    /// Continuous auto-submit arm evaluation.
    Armed,
}

/// Per-case verdict evidence distilled from a finished `TestReport`.
/// The daemon maps report JSON onto this neutral shape so the policy
/// core stays independent of the testrun report types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseEvidence {
    /// Case name.
    pub name: String,
    /// Case kind (`sample`, `manual`, `generated`).
    pub kind: String,
    /// Observed verdict.
    pub verdict: CaseVerdict,
    /// Whether the case had expected output to compare against.
    /// `ExecutionPass`-only cases are not comparable.
    pub comparable: bool,
}

/// Neutral case verdict mirroring `LocalVerdict` without depending on
/// `ac-algorithm` serialization details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseVerdict {
    /// Output matched expected output.
    Pass,
    /// Ran to completion with no expected output.
    ExecutionPass,
    /// Output differed or a checker rejected it.
    Fail,
    /// Compile/runtime/harness failure prevented a verdict.
    Error,
}

/// Test evidence for exactly one generation: the finished run's
/// identity, build outcome, per-case verdicts, and the #502 fit
/// assessment.
#[derive(Clone, Debug)]
pub struct TestEvidence {
    /// Test run id.
    pub run_id: String,
    /// Generation key the run satisfies.
    pub generation: String,
    /// Whether the build succeeded; `false` fails the whole evidence.
    pub build_ok: bool,
    /// Per-case evidence in run order.
    pub cases: Vec<CaseEvidence>,
    /// Measured/static fit assessment, when the report carried one.
    pub fit: Option<FitAssessment>,
}

/// Result of the required-test-set evaluation (§7.2).
#[derive(Clone, Debug, Default)]
pub struct ConditionEval {
    /// Whether the condition holds.
    pub eligible: bool,
    /// Comparable required cases in the fixed evaluation set.
    pub comparable_total: usize,
    /// Comparable required cases that passed.
    pub comparable_passed: usize,
    /// Names of required cases that did not pass.
    pub failed_cases: Vec<String>,
    /// Vacuous-success guard tripped (zero comparable cases).
    pub vacuous: bool,
    /// Stop conditions explaining an ineligible result.
    pub reasons: Vec<StopCondition>,
}

/// Evaluates the required-test condition against one generation's
/// evidence (§7.2). The comparable set is fixed at evaluation start:
/// missing or unrun cases are simply absent from `cases` and cannot
/// silently shrink the denominator — a case that never ran leaves the
/// set incomplete only when the run itself is absent/failed, which is
/// reported separately. Within a finished run, every comparable case
/// must be [`CaseVerdict::Pass`]; `ExecutionPass` never counts as an
/// answer comparison, so execution-only and interactive-manual units
/// stay vacuous-blocked.
#[must_use]
pub fn evaluate_condition(
    evidence: Option<&TestEvidence>,
    kind: RequiredSetKind,
    requirements: &FitRequirements,
) -> ConditionEval {
    let mut eval = ConditionEval::default();
    let Some(evidence) = evidence else {
        eval.reasons.push(StopCondition::NoTestEvidence);
        return eval;
    };
    if !evidence.build_ok {
        eval.reasons.push(StopCondition::TestRunFailed);
        return eval;
    }
    let comparable: Vec<&CaseEvidence> = evidence
        .cases
        .iter()
        .filter(|case| case.comparable)
        .collect();
    eval.comparable_total = comparable.len();
    eval.vacuous = comparable.is_empty();
    if eval.vacuous {
        eval.reasons.push(StopCondition::VacuousSuccess);
    }
    for case in &comparable {
        if case.verdict == CaseVerdict::Pass {
            eval.comparable_passed += 1;
        } else {
            eval.failed_cases.push(case.name.clone());
        }
    }
    if !eval.vacuous && eval.comparable_passed != eval.comparable_total {
        eval.reasons.push(StopCondition::CaseNotPassed);
    }
    if kind == RequiredSetKind::All {
        for case in evidence.cases.iter().filter(|case| !case.comparable) {
            if matches!(case.verdict, CaseVerdict::Fail | CaseVerdict::Error) {
                eval.failed_cases.push(case.name.clone());
                eval.reasons.push(StopCondition::CaseNotPassed);
            }
        }
    }
    if requirements.time.is_some() || requirements.memory.is_some() {
        match &evidence.fit {
            Some(fit) if fit.satisfied_by(requirements) => {}
            _ => eval.reasons.push(StopCondition::ResourceUnmet),
        }
    }
    eval.eligible = eval.reasons.is_empty();
    eval
}

/// Everything the gate needs, assembled by the caller from live
/// state. `now_ms` is unix milliseconds.
// The flags are orthogonal live-state facts, not a state machine;
// grouping them would only obscure the gate's inputs.
#[allow(clippy::struct_excessive_bools)]
pub struct GateInput {
    /// Standing policy from settings.
    pub policy: SubmitPolicy,
    /// Who the intent belongs to.
    pub intent: IntentKind,
    /// Arm runtime state; required for [`IntentKind::Armed`].
    pub arm: Option<ArmState>,
    /// Arm parameters from settings; required for [`IntentKind::Armed`].
    pub arm_config: ArmConfig,
    /// Condition evaluation for the current generation's evidence.
    pub condition: ConditionEval,
    /// Whether the session is currently authenticated.
    pub auth_ok: bool,
    /// Whether auth loss previously latched this arm.
    pub auth_latched: bool,
    /// Contest timing classification at evaluation time.
    pub contest_ended: bool,
    /// Contest rules/window are known well enough to place `now`.
    pub terms_known: bool,
    /// Whether the evidence generation equals the current generation
    /// (fresh bytes + case set + profile). `false` with evidence
    /// present means the bytes changed since the run.
    pub evidence_current: bool,
    /// Whether a resolved test run exists at all for this problem.
    pub evidence_exists: bool,
    /// Whether the resolved submission target still matches the
    /// intent's official problem/account.
    pub target_matches: bool,
    /// Whether a previous armed send outcome is unresolved
    /// (`unknown`/`reconciling`); automatic sends must not proceed.
    pub result_unresolved: bool,
    /// Unix milliseconds of the evaluation.
    pub now_ms: i64,
    /// Caller already obtained the one exception confirmation
    /// (explicit intents only).
    pub override_confirmed: bool,
}

/// Gate outcome for one send intent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateVerdict {
    /// The intent may proceed to `plan → create_intent → send`.
    /// `override` records that unmet test/resource conditions were
    /// confirmed as an exception (§7.1(c)).
    Proceed { override_confirmed: bool },
    /// Evaluate as form (b) but conditions are unmet: show the
    /// reasons and ask for the single exception confirmation.
    NeedsOverride { reasons: Vec<StopCondition> },
    /// Hard stop: no confirmation can proceed (auth, target, deadline,
    /// unresolved result, disarmed/test-only policy, …).
    Blocked { reasons: Vec<StopCondition> },
}

/// Evaluates one send intent against §7's stop conditions. Pure: no
/// I/O, no clock beyond `now_ms`, no mutation.
#[must_use]
pub fn evaluate_gate(input: &GateInput) -> GateVerdict {
    let mut hard: Vec<StopCondition> = Vec::new();
    let mut soft: Vec<StopCondition> = Vec::new();

    match input.intent {
        IntentKind::Explicit => {
            // §7.1: an explicit submit is a one-shot form-(b) intent.
            // Only non-overridable stops block it; unmet test/resource
            // conditions become the single exception confirmation.
            if !input.auth_ok {
                hard.push(StopCondition::AuthLost);
            }
            if !input.target_matches {
                hard.push(StopCondition::TargetMismatch);
            }
            if input.result_unresolved {
                hard.push(StopCondition::ResultUnknown);
            }
            if input.contest_ended {
                hard.push(StopCondition::ContestEnded);
            }
            if !hard.is_empty() {
                return GateVerdict::Blocked { reasons: hard };
            }
            if input.condition.eligible {
                return GateVerdict::Proceed {
                    override_confirmed: false,
                };
            }
            soft.extend(input.condition.reasons.iter().copied());
            if input.override_confirmed {
                return GateVerdict::Proceed {
                    override_confirmed: true,
                };
            }
            GateVerdict::NeedsOverride { reasons: soft }
        }
        IntentKind::Armed => evaluate_armed_gate(input),
    }
}

/// Armed-intent gate (§7.3): every hard stop is collected before the
/// condition gate so one evaluation reports all blockers. Split from
/// [`evaluate_gate`] to keep each branch readable.
fn evaluate_armed_gate(input: &GateInput) -> GateVerdict {
    let mut hard: Vec<StopCondition> = Vec::new();
    let mut soft: Vec<StopCondition> = Vec::new();

    // Policy gate first: test_only never sends, override needs
    // the arm's advance opt-in.
    match input.policy {
        SubmitPolicy::TestOnly => hard.push(StopCondition::PolicyTestOnly),
        SubmitPolicy::Override if !input.arm_config.allow_override => {
            hard.push(StopCondition::OverrideNotAllowed);
        }
        _ => {}
    }
    if !input.arm_config.enabled || !input.arm_config.is_valid() {
        hard.push(if input.arm_config.enabled {
            StopCondition::ArmInvalid
        } else {
            StopCondition::Disarmed
        });
    }
    let Some(arm) = &input.arm else {
        if hard.is_empty() {
            hard.push(StopCondition::Disarmed);
        }
        return GateVerdict::Blocked { reasons: hard };
    };
    if arm.closed.is_some() {
        hard.push(StopCondition::ArmClosed);
    }
    if input.now_ms >= arm.deadline_ms {
        hard.push(StopCondition::DeadlinePassed);
    }
    if arm.sends >= input.arm_config.max_sends {
        hard.push(StopCondition::SendLimitReached);
    }
    if input.auth_latched || arm.auth_latch_ms.is_some() {
        hard.push(StopCondition::AuthLatched);
    }
    if !input.auth_ok {
        hard.push(StopCondition::AuthLost);
    }
    if input.result_unresolved
        || arm.intent.as_ref().is_some_and(|intent| {
            IntentState::parse(&intent.state).is_some_and(IntentState::outcome_unresolved)
        })
    {
        hard.push(StopCondition::ResultUnknown);
    }
    if input.contest_ended {
        hard.push(StopCondition::ContestEnded);
    } else if !input.terms_known {
        hard.push(StopCondition::TermsUnknown);
    }
    if !input.target_matches {
        hard.push(StopCondition::TargetMismatch);
    }
    if input.evidence_exists && !input.evidence_current {
        hard.push(StopCondition::SourceChanged);
    }
    // Condition gate: `conditional` requires the full
    // required-set evaluation; `override` waives exactly the
    // test/resource conditions (already gated by
    // `allow_override` above) but never the hard stops.
    if input.policy == SubmitPolicy::Conditional {
        soft.extend(input.condition.reasons.iter().copied());
    }
    if !hard.is_empty() {
        return GateVerdict::Blocked { reasons: hard };
    }
    if input.policy == SubmitPolicy::Override {
        // allow_override was verified above; conditions are
        // waived by policy, hard stops already collected.
        return GateVerdict::Proceed {
            override_confirmed: !input.condition.eligible,
        };
    }
    if input.condition.eligible {
        return GateVerdict::Proceed {
            override_confirmed: false,
        };
    }
    // Unreachable in practice (conditional collects soft
    // reasons above and proceeds only when eligible), but
    // keep the conservative fallback explicit.
    GateVerdict::Blocked {
        reasons: soft
            .into_iter()
            .chain(std::iter::once(StopCondition::ConditionUnmet))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(verdicts: &[CaseVerdict], comparable: &[bool]) -> TestEvidence {
        TestEvidence {
            run_id: "run-1".to_owned(),
            generation: "gen-1".to_owned(),
            build_ok: true,
            cases: verdicts
                .iter()
                .enumerate()
                .map(|(i, verdict)| CaseEvidence {
                    name: format!("case-{i}"),
                    kind: "generated".to_owned(),
                    verdict: *verdict,
                    comparable: comparable.get(i).copied().unwrap_or(true),
                })
                .collect(),
            fit: None,
        }
    }

    #[test]
    fn all_comparable_pass_is_eligible() {
        let eval = evaluate_condition(
            Some(&evidence(
                &[
                    CaseVerdict::Pass,
                    CaseVerdict::Pass,
                    CaseVerdict::ExecutionPass,
                ],
                &[true, true, false],
            )),
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        assert!(eval.eligible, "{eval:?}");
        assert_eq!(eval.comparable_total, 2);
        assert!(!eval.vacuous);
    }

    #[test]
    fn vacuous_success_is_forbidden() {
        // Execution-only / interactive-manual runs have no comparable
        // cases: never "all passed" (§7.2, D4).
        let eval = evaluate_condition(
            Some(&evidence(
                &[CaseVerdict::ExecutionPass, CaseVerdict::ExecutionPass],
                &[false, false],
            )),
            RequiredSetKind::All,
            &FitRequirements::default(),
        );
        assert!(!eval.eligible);
        assert!(eval.vacuous);
        assert!(eval.reasons.contains(&StopCondition::VacuousSuccess));
        // Missing evidence is also not a pass.
        let eval = evaluate_condition(
            None,
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        assert!(!eval.eligible);
        assert!(eval.reasons.contains(&StopCondition::NoTestEvidence));
    }

    #[test]
    fn failures_and_errors_block() {
        for verdict in [CaseVerdict::Fail, CaseVerdict::Error] {
            let eval = evaluate_condition(
                Some(&evidence(&[CaseVerdict::Pass, verdict], &[true, true])),
                RequiredSetKind::Comparable,
                &FitRequirements::default(),
            );
            assert!(!eval.eligible, "{verdict:?}");
            assert!(eval.reasons.contains(&StopCondition::CaseNotPassed));
        }
        let mut failed_build = evidence(&[CaseVerdict::Pass], &[true]);
        failed_build.build_ok = false;
        let eval = evaluate_condition(
            Some(&failed_build),
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        assert!(!eval.eligible);
        assert!(eval.reasons.contains(&StopCondition::TestRunFailed));
    }

    #[test]
    fn required_all_flags_execution_failures() {
        let eval = evaluate_condition(
            Some(&evidence(
                &[CaseVerdict::Pass, CaseVerdict::Error],
                &[true, false],
            )),
            RequiredSetKind::All,
            &FitRequirements::default(),
        );
        assert!(!eval.eligible);
        assert!(eval.reasons.contains(&StopCondition::CaseNotPassed));
        // Under `comparable` the same run is eligible: execution-only
        // checks are not answer comparisons.
        let eval = evaluate_condition(
            Some(&evidence(
                &[CaseVerdict::Pass, CaseVerdict::Error],
                &[true, false],
            )),
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        assert!(eval.eligible, "{eval:?}");
    }

    fn gate_input(intent: IntentKind) -> GateInput {
        GateInput {
            policy: SubmitPolicy::Conditional,
            intent,
            arm: Some(ArmState {
                armed_at_ms: 0,
                deadline_ms: 10_000,
                sends: 0,
                generation: None,
                sha256: None,
                closed: None,
                intent: None,
                auth_latch_ms: None,
            }),
            arm_config: ArmConfig {
                enabled: true,
                duration_secs: Some(60),
                max_sends: 1,
                allow_override: false,
                rearm: false,
            },
            condition: ConditionEval {
                eligible: true,
                comparable_total: 1,
                comparable_passed: 1,
                failed_cases: Vec::new(),
                vacuous: false,
                reasons: Vec::new(),
            },
            auth_ok: true,
            auth_latched: false,
            contest_ended: false,
            terms_known: true,
            evidence_current: true,
            evidence_exists: true,
            target_matches: true,
            result_unresolved: false,
            now_ms: 1_000,
            override_confirmed: false,
        }
    }

    #[test]
    fn explicit_eligible_proceeds_without_override() {
        let verdict = evaluate_gate(&gate_input(IntentKind::Explicit));
        assert_eq!(
            verdict,
            GateVerdict::Proceed {
                override_confirmed: false
            }
        );
    }

    #[test]
    fn explicit_unmet_needs_single_override() {
        let mut input = gate_input(IntentKind::Explicit);
        input.condition = evaluate_condition(
            Some(&evidence(&[CaseVerdict::Fail], &[true])),
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        let verdict = evaluate_gate(&input);
        assert!(matches!(verdict, GateVerdict::NeedsOverride { .. }));
        input.override_confirmed = true;
        assert_eq!(
            evaluate_gate(&input),
            GateVerdict::Proceed {
                override_confirmed: true
            }
        );
    }

    #[test]
    fn armed_test_only_never_sends() {
        let mut input = gate_input(IntentKind::Armed);
        input.policy = SubmitPolicy::TestOnly;
        let verdict = evaluate_gate(&input);
        assert!(matches!(
            verdict,
            GateVerdict::Blocked { reasons } if reasons.contains(&StopCondition::PolicyTestOnly)
        ));
    }

    #[test]
    fn armed_stop_conditions_block() {
        for mutate in [
            (|i: &mut GateInput| i.auth_ok = false) as fn(&mut GateInput),
            |i| i.auth_latched = true,
            |i| i.contest_ended = true,
            |i| i.terms_known = false,
            |i| {
                i.evidence_current = false;
            },
            |i| i.target_matches = false,
            |i| i.result_unresolved = true,
            |i| i.now_ms = 20_000,
            |i| {
                i.arm.as_mut().expect("arm").sends = 1;
            },
            |i| {
                i.arm.as_mut().expect("arm").closed = Some("send_limit".to_owned());
            },
            |i| {
                i.arm.as_mut().expect("arm").intent = Some(IntentRecord {
                    state: "unknown".to_owned(),
                    generation: "gen-1".to_owned(),
                    sha256: "aa".to_owned(),
                    submission_id: Some("sub-1".to_owned()),
                    reason: None,
                    updated_at_ms: 0,
                });
            },
        ] {
            let mut input = gate_input(IntentKind::Armed);
            mutate(&mut input);
            let verdict = evaluate_gate(&input);
            assert!(
                matches!(verdict, GateVerdict::Blocked { .. }),
                "expected block, got {verdict:?}"
            );
        }
    }

    #[test]
    fn armed_unmet_condition_blocks_without_sending() {
        let mut input = gate_input(IntentKind::Armed);
        input.condition = evaluate_condition(
            Some(&evidence(&[CaseVerdict::Fail], &[true])),
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        let verdict = evaluate_gate(&input);
        assert!(matches!(verdict, GateVerdict::Blocked { .. }));
    }

    #[test]
    fn armed_override_requires_allow_override() {
        let mut input = gate_input(IntentKind::Armed);
        input.policy = SubmitPolicy::Override;
        input.condition = evaluate_condition(
            Some(&evidence(&[CaseVerdict::Fail], &[true])),
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        // Without the arm opt-in, override policy cannot send.
        assert!(matches!(evaluate_gate(&input), GateVerdict::Blocked { .. }));
        input.arm_config.allow_override = true;
        assert_eq!(
            evaluate_gate(&input),
            GateVerdict::Proceed {
                override_confirmed: true
            }
        );
        // Even with allow_override, hard stops still block.
        input.auth_ok = false;
        assert!(matches!(evaluate_gate(&input), GateVerdict::Blocked { .. }));
    }

    /// ADR-0005 invariant-4 contract (#501 acceptance): the revised
    /// clause — "テスト成功だけを根拠として推測した未承認送信は禁止
    /// する。利用者が事前に明示した方針を満たす場合に限り送信できる" —
    /// must stay recorded in the ADR, and the gate must enforce its
    /// two halves: no send inferred from test success alone, and no
    /// unconditional resend while an outcome is unresolved.
    #[test]
    fn adr0005_invariant4_contract() {
        let adr = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/adr/ADR-0005-correctness-invariants.md");
        let text = std::fs::read_to_string(&adr)
            .unwrap_or_else(|err| panic!("cannot read {}: {err}", adr.display()));
        assert!(
            text.contains("利用者が事前に明示した方針を満たす場合に限り送信できる"),
            "ADR-0005 invariant 4 must carry the ADR-0021 revised clause"
        );
        // No send inferred from test success alone: an armed intent
        // under `test_only` (the default) is blocked even when every
        // required case passed.
        let mut input = gate_input(IntentKind::Armed);
        input.policy = SubmitPolicy::TestOnly;
        assert!(matches!(
            evaluate_gate(&input),
            GateVerdict::Blocked { reasons }
                if reasons.contains(&StopCondition::PolicyTestOnly)
        ));
        // Unresolved outcomes never resend: `unknown`/`reconciling`
        // intents block every armed gate until reconciliation.
        for state in ["unknown", "reconciling"] {
            let mut input = gate_input(IntentKind::Armed);
            input.arm.as_mut().expect("arm").intent = Some(IntentRecord {
                state: state.to_owned(),
                generation: "gen-1".to_owned(),
                sha256: "aa".to_owned(),
                submission_id: Some("sub-1".to_owned()),
                reason: None,
                updated_at_ms: 0,
            });
            assert!(matches!(
                evaluate_gate(&input),
                GateVerdict::Blocked { reasons }
                    if reasons.contains(&StopCondition::ResultUnknown)
            ));
        }
        // And the standing policy itself permits a send only when the
        // pre-declared condition holds.
        let mut input = gate_input(IntentKind::Armed);
        input.condition = evaluate_condition(
            Some(&evidence(&[CaseVerdict::Fail], &[true])),
            RequiredSetKind::Comparable,
            &FitRequirements::default(),
        );
        assert!(matches!(evaluate_gate(&input), GateVerdict::Blocked { .. }));
    }

    #[test]
    fn intent_states_roundtrip() {
        for state in [
            IntentState::Draft,
            IntentState::Evaluating,
            IntentState::Eligible,
            IntentState::Blocked,
            IntentState::Sending,
            IntentState::Ack,
            IntentState::Unknown,
            IntentState::Reconciling,
            IntentState::Terminal,
            IntentState::Rejected,
        ] {
            assert_eq!(IntentState::parse(state.as_str()), Some(state));
        }
        assert!(IntentState::Unknown.outcome_unresolved());
        assert!(IntentState::Reconciling.outcome_unresolved());
        assert!(!IntentState::Ack.outcome_unresolved());
        assert!(!IntentState::Terminal.outcome_unresolved());
        assert!(!IntentState::Rejected.outcome_unresolved());
    }
}
