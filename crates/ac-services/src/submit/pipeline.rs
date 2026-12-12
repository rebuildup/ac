//! Submission pipeline orchestration (Issue #21).
//!
//! The pipeline persists an intent before any network send, fixes the exact
//! source bytes, resolves the live language option, sends through the
//! [`SubmissionGateway`] seam, tracks official results, and reconciles
//! `unknown` outcomes against `submissions/me` + `status/json` + submission
//! detail source hashes. It never resends automatically: a resend is a new
//! explicit intent created by the caller.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ProblemRef;
use crate::data::{self, now_unix_millis};
use crate::repos::SubmissionRecord;
use crate::store::Store;
use crate::submit::gateway::{
    GatewayError, OfficialSubmissionRow, PostOutcome, SubmissionGateway, SubmissionPost,
    TurnstileTokenSource,
};
use crate::submit::language::{self, LanguageError, ResolvedLanguage};
use crate::submit::reconcile::{self, MatchConfidence, MatchDecision, SourceEvidence, StatusClass};
use crate::submit::source::{PreparedSubmission, SubmissionTarget};
use crate::submit::state::SubmissionState;

/// Default reconciliation window around `attempted_at`.
pub const MATCH_WINDOW_MS: i64 = 10 * 60 * 1000;
/// How long an `unknown` outcome may stay unmatched before `not_accepted`.
pub const NOT_ACCEPTED_AFTER_MS: i64 = 15 * 60 * 1000;
/// Maximum `submissions/me` pages inspected during reconciliation.
pub const MAX_HISTORY_PAGES: u32 = 5;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Tunable reconciliation windows (tests can shrink them).
#[derive(Clone, Copy, Debug)]
pub struct ReconcileConfig {
    /// Symmetric window around `attempted_at` for metadata matching.
    pub match_window_ms: i64,
    /// Age after which a fully searched window becomes `not_accepted`.
    pub not_accepted_after_ms: i64,
    /// Maximum history pages fetched per reconcile/track call.
    pub max_history_pages: u32,
}

impl Default for ReconcileConfig {
    fn default() -> Self {
        Self {
            match_window_ms: MATCH_WINDOW_MS,
            not_accepted_after_ms: NOT_ACCEPTED_AFTER_MS,
            max_history_pages: MAX_HISTORY_PAGES,
        }
    }
}

/// Everything needed to create an intent: fixed bytes plus resolved language.
#[derive(Clone, Debug)]
pub struct SubmissionPlan {
    /// Validated target description.
    pub target: SubmissionTarget,
    /// Fixed payload bytes and fingerprint.
    pub prepared: PreparedSubmission,
    /// Language resolved against the live submit form.
    pub language: ResolvedLanguage,
    /// Turnstile sitekey when the live submit form challenges the POST
    /// (issue #494); `send` obtains a fresh token per attempt.
    pub turnstile_sitekey: Option<String>,
    /// Experiment this submission is built from (schema v7); `None` for
    /// plain algorithm submits.
    pub experiment_id: Option<String>,
    /// Candidate whose pinned source is being submitted (schema v7).
    pub candidate: Option<String>,
}

/// Outcome of one `send` call after the state machine has been updated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    /// Official site acknowledged the POST.
    Accepted,
    /// The site/transport proved non-acceptance; state returned to `intent`.
    Rejected {
        /// Reason recorded on the intent.
        reason: String,
    },
    /// Outcome ambiguous; state is `unknown` and reconciliation is required.
    Unknown {
        /// Reason recorded on the intent.
        reason: String,
    },
    /// The request provably never left the client; state returned to
    /// `intent` after the single allowed automatic retry.
    NotSent {
        /// Reason recorded on the intent.
        reason: String,
    },
}

/// Outcome of one `reconcile` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconcileOutcome {
    /// An official submission was matched.
    Matched {
        /// Official submission id.
        official_id: String,
        /// Match strength.
        confidence: MatchConfidence,
    },
    /// Reconciliation is still inconclusive; state remains `reconciling`.
    Pending,
    /// The window elapsed with no acceptable match; state is `not_accepted`.
    NotAccepted,
}

/// Errors surfaced by the submission pipeline.
#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    /// Local I/O failure (source read, fingerprint).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Persistence failure.
    #[error("store error: {0}")]
    Store(#[from] data::Error),
    /// Network/gateway failure.
    #[error("gateway error: {0}")]
    Gateway(#[from] GatewayError),
    /// Language resolution failed.
    #[error("language resolution failed: {0}")]
    Language(#[from] LanguageError),
    /// Target validation failed before any network access.
    #[error("invalid submission target: {0}")]
    InvalidTarget(String),
    /// The source file changed after the intent pinned its fingerprint.
    #[error("source changed after intent: expected {expected_sha256}, found {actual_sha256}")]
    SourceChanged {
        /// Fingerprint pinned on the intent.
        expected_sha256: String,
        /// Fingerprint of the current file bytes.
        actual_sha256: String,
    },
    /// An in-flight intent already exists for the same bytes.
    #[error("duplicate in-flight submission exists: {existing_id}")]
    DuplicateInFlight {
        /// Existing intent id.
        existing_id: String,
    },
    /// The record is not in a state that permits the requested operation.
    #[error("submission {id} is in state {state}, expected {expected}")]
    InvalidState {
        /// Submission id.
        id: String,
        /// Observed state.
        state: String,
        /// Expected state description.
        expected: &'static str,
    },
    /// Submission record was not found.
    #[error("submission not found: {0}")]
    NotFound(String),
}

/// Submission pipeline bound to a store and a network gateway.
pub struct SubmissionPipeline<'a, G: SubmissionGateway + ?Sized> {
    store: &'a Store,
    gateway: &'a G,
    reconcile: ReconcileConfig,
    turnstile: Option<Arc<dyn TurnstileTokenSource>>,
}

impl<'a, G: SubmissionGateway + ?Sized> SubmissionPipeline<'a, G> {
    /// Creates a pipeline with default reconciliation windows.
    #[must_use]
    pub fn new(store: &'a Store, gateway: &'a G) -> Self {
        Self {
            store,
            gateway,
            reconcile: ReconcileConfig::default(),
            turnstile: None,
        }
    }

    /// Overrides reconciliation windows (mainly for tests).
    #[must_use]
    pub fn with_reconcile_config(mut self, config: ReconcileConfig) -> Self {
        self.reconcile = config;
        self
    }

    /// Supplies the browser-challenge token source used when the live
    /// submit form requires Turnstile (issue #494). Without it, a
    /// challenged submit is rejected before any POST is sent.
    #[must_use]
    pub fn with_turnstile_source(mut self, source: Arc<dyn TurnstileTokenSource>) -> Self {
        self.turnstile = Some(source);
        self
    }

    /// Validates the target, fixes the source bytes, fetches the submit
    /// form, and resolves the requested language. No intent is persisted
    /// and no POST is sent.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError`] on validation, I/O, gateway, or language
    /// resolution failure.
    pub fn plan(&self, target: SubmissionTarget) -> Result<SubmissionPlan, SubmitError> {
        target.validate().map_err(SubmitError::InvalidTarget)?;
        let prepared = PreparedSubmission::from_file(&target.source)?;
        let problem_ref = target
            .require_problem_ref()
            .map_err(SubmitError::InvalidTarget)?
            .clone();
        let form = self.gateway.submit_form(&problem_ref)?;
        let language = language::resolve_language(&form, &target.language)?;
        Ok(SubmissionPlan {
            target,
            prepared,
            language,
            turnstile_sitekey: form.turnstile_sitekey.clone(),
            experiment_id: None,
            candidate: None,
        })
    }

    /// Persists the submission intent before any network send.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError::DuplicateInFlight`] when an identical
    /// (contest, problem, source bytes) intent is still in flight, or
    /// [`SubmitError::Store`] on persistence failure.
    pub fn create_intent(&self, plan: &SubmissionPlan) -> Result<SubmissionRecord, SubmitError> {
        let duplicate = self.find_duplicate(&plan.target, plan.prepared.sha256())?;
        if let Some(existing) = duplicate {
            return Err(SubmitError::DuplicateInFlight {
                existing_id: existing.id,
            });
        }
        let problem_ref = plan
            .target
            .problem_ref()
            .ok_or(SubmitError::InvalidTarget(
                "submission plan requires an official problem attachment".to_owned(),
            ))?
            .clone();
        let record = SubmissionRecord {
            id: new_submission_id(),
            session_id: plan.target.session_id.clone(),
            unit_id: plan.target.unit_id.clone(),
            contest: Some(problem_ref.contest().to_owned()),
            problem: Some(problem_ref.task().to_owned()),
            account: plan.target.account.clone(),
            division: plan.target.division.clone(),
            language: plan.target.language.clone(),
            language_id: Some(plan.language.id.clone()),
            language_name: Some(plan.language.name.clone()),
            solution_ref: plan.target.solution_ref.clone(),
            source_path: Some(plan.prepared.source_path().to_string_lossy().into_owned()),
            source_sha256: plan.prepared.sha256().to_owned(),
            byte_length: i64::try_from(plan.prepared.byte_length()).unwrap_or(i64::MAX),
            state: SubmissionState::Intent.as_str().to_owned(),
            verdict: None,
            official_id: None,
            attempted_at: None,
            attempt_count: 0,
            last_error: None,
            match_confidence: None,
            experiment_id: plan.experiment_id.clone(),
            candidate: plan.candidate.clone(),
            created_at: 0,
            updated_at: 0,
        };
        self.store.submissions().insert(&record)?;
        let record = self
            .store
            .submissions()
            .get(&record.id)?
            .ok_or_else(|| SubmitError::NotFound(record.id.clone()))?;
        self.emit_state(&record.id, SubmissionState::Intent);
        Ok(record)
    }

    /// Sends an existing `intent` record exactly once per call.
    ///
    /// The source file is re-fingerprinted and must still match the intent;
    /// the submit form is fetched again for a fresh CSRF token and to
    /// confirm the resolved `data.LanguageId` is still offered. A single
    /// automatic retry is allowed only when the transport proves the request
    /// never left the client.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError`] on state, source, language, gateway, or
    /// persistence failure. Ambiguous POST outcomes are reported through
    /// [`SendOutcome::Unknown`], not as errors.
    pub fn send(&self, id: &str) -> Result<(SubmissionRecord, SendOutcome), SubmitError> {
        match self.send_attempt(id) {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                // Best-effort: leave the failure on the intent so the
                // record does not silently block identical resubmits
                // (issue #494). Only `intent` records are annotated —
                // a record that already advanced keeps its state.
                if let Ok(record) = self.load(id) {
                    if record.state == SubmissionState::Intent.as_str() {
                        let _ = self.store.submissions().note_error(
                            id,
                            SubmissionState::Intent.as_str(),
                            &err.to_string(),
                        );
                    }
                }
                Err(err)
            }
        }
    }

    fn send_attempt(&self, id: &str) -> Result<(SubmissionRecord, SendOutcome), SubmitError> {
        let record = self.load(id)?;
        Self::require_state(&record, SubmissionState::Intent, "intent")?;
        let source_path = record
            .source_path
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| SubmitError::InvalidTarget("source_path is required".to_owned()))?;
        let prepared = PreparedSubmission::from_file(&source_path)?;
        if prepared.sha256() != record.source_sha256
            || prepared.byte_length() != u64::try_from(record.byte_length).unwrap_or(u64::MAX)
        {
            return Err(SubmitError::SourceChanged {
                expected_sha256: record.source_sha256.clone(),
                actual_sha256: prepared.sha256().to_owned(),
            });
        }
        let problem_ref = problem_ref_from_record(&record)?;
        let form = self.gateway.submit_form(&problem_ref)?;
        let language_id = record
            .language_id
            .clone()
            .ok_or_else(|| SubmitError::InvalidTarget("language_id is required".to_owned()))?;
        let language =
            language::language_by_id(&form, &language_id, record.language_name.as_deref())?;
        let mut post = SubmissionPost {
            problem_ref,
            language_id: language.id,
            csrf_token: form.csrf_token,
            source: prepared.payload().to_vec(),
            turnstile_token: None,
        };
        let challenge_sitekey = form.turnstile_sitekey.clone();

        let mut auto_retried = false;
        loop {
            // A challenged form needs a fresh single-use Turnstile token
            // per POST attempt; obtain it before recording the attempt so
            // a browser-side failure leaves the intent untouched (#494).
            if let Some(sitekey) = challenge_sitekey.as_deref() {
                match self.challenge_token(sitekey) {
                    Ok(token) => post.turnstile_token = Some(token),
                    Err(reason) => {
                        return self.settle(
                            id,
                            SubmissionState::Intent,
                            SendOutcome::Rejected { reason },
                        );
                    }
                }
            }
            self.store.submissions().begin_send(id, now_unix_millis())?;
            let outcome = match self.gateway.post_submission(&post) {
                Ok(outcome) => outcome,
                Err(err) => PostOutcome::NotSent {
                    reason: err.to_string(),
                },
            };
            match outcome {
                PostOutcome::Accepted { .. } => {
                    self.store.submissions().record_result(
                        id,
                        SubmissionState::Accepted.as_str(),
                        None,
                        None,
                    )?;
                    self.emit_state(id, SubmissionState::Accepted);
                    return Ok((self.load(id)?, SendOutcome::Accepted));
                }
                PostOutcome::Rejected { reason } => {
                    return self.settle(
                        id,
                        SubmissionState::Intent,
                        SendOutcome::Rejected { reason },
                    );
                }
                PostOutcome::NotSent { reason } => {
                    let current = self.load(id)?;
                    if !auto_retried && current.attempt_count < 2 {
                        auto_retried = true;
                        continue;
                    }
                    return self.settle(
                        id,
                        SubmissionState::Intent,
                        SendOutcome::NotSent { reason },
                    );
                }
                PostOutcome::Unknown { reason } => {
                    return self.settle(
                        id,
                        SubmissionState::Unknown,
                        SendOutcome::Unknown { reason },
                    );
                }
            }
        }
    }

    /// Obtains a fresh Turnstile token for a challenged submit form.
    /// Without a configured source the submit is rejected before any
    /// POST leaves the client.
    fn challenge_token(&self, sitekey: &str) -> Result<String, String> {
        let source = self.turnstile.as_ref().ok_or_else(|| {
            "submit requires a browser challenge (Cloudflare Turnstile) but \
             no token source is configured"
                .to_owned()
        })?;
        source.turnstile_token(sitekey)
    }

    /// Records `reason` on the submission in `state` and returns the
    /// reloaded record with `outcome`.
    fn settle(
        &self,
        id: &str,
        state: SubmissionState,
        outcome: SendOutcome,
    ) -> Result<(SubmissionRecord, SendOutcome), SubmitError> {
        let reason = match &outcome {
            SendOutcome::Rejected { reason }
            | SendOutcome::Unknown { reason }
            | SendOutcome::NotSent { reason } => reason.clone(),
            SendOutcome::Accepted => String::new(),
        };
        self.store
            .submissions()
            .note_error(id, state.as_str(), &reason)?;
        self.emit_state(id, state);
        Ok((self.load(id)?, outcome))
    }

    /// Tracks an accepted/judging/matched submission until a final verdict.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError`] on state, gateway, or persistence failure.
    /// Non-final statuses simply return the updated record.
    pub fn track(&self, id: &str) -> Result<SubmissionRecord, SubmitError> {
        let mut record = self.load(id)?;
        let state =
            SubmissionState::parse(&record.state).ok_or_else(|| SubmitError::InvalidState {
                id: id.to_owned(),
                state: record.state.clone(),
                expected: "known submission state",
            })?;
        if !matches!(
            state,
            SubmissionState::Accepted | SubmissionState::Judging | SubmissionState::Matched
        ) {
            return Err(SubmitError::InvalidState {
                id: id.to_owned(),
                state: record.state.clone(),
                expected: "accepted, judging, or matched",
            });
        }
        let contest = record
            .contest
            .clone()
            .ok_or_else(|| SubmitError::InvalidTarget("contest is required".to_owned()))?;
        if record.official_id.is_none() {
            record = self.resolve_official_id(&record)?;
        }
        let Some(official_id) = record.official_id.clone() else {
            return Ok(record);
        };
        let snapshot = self
            .gateway
            .submission_status(&contest, std::slice::from_ref(&official_id))?;
        let Some(entry) = snapshot
            .entries
            .iter()
            .find(|entry| entry.submission_id == official_id)
        else {
            return Ok(record);
        };
        match reconcile::classify_status_html(&entry.html) {
            StatusClass::Final(verdict) => {
                self.store.submissions().record_result(
                    id,
                    SubmissionState::Final.as_str(),
                    Some(&verdict),
                    Some(&official_id),
                )?;
                self.emit_state(id, SubmissionState::Final);
            }
            StatusClass::Judging => {
                self.store.submissions().record_result(
                    id,
                    SubmissionState::Judging.as_str(),
                    record.verdict.as_deref(),
                    Some(&official_id),
                )?;
                self.emit_state(id, SubmissionState::Judging);
            }
            StatusClass::Unknown => {}
        }
        self.load(id)
    }

    /// Reconciles an `unknown` outcome against official history.
    ///
    /// Matching uses (problem, language, code size, time window) and is
    /// strengthened by comparing the submission-detail source SHA-256. Only
    /// after the configured window with no acceptable match does the record
    /// become `not_accepted`; ambiguous matches stay `reconciling`.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError`] on state, gateway, or persistence failure.
    pub fn reconcile(&self, id: &str) -> Result<ReconcileOutcome, SubmitError> {
        let record = self.load(id)?;
        let state =
            SubmissionState::parse(&record.state).ok_or_else(|| SubmitError::InvalidState {
                id: id.to_owned(),
                state: record.state.clone(),
                expected: "known submission state",
            })?;
        if !matches!(
            state,
            SubmissionState::Unknown | SubmissionState::Reconciling
        ) {
            return Err(SubmitError::InvalidState {
                id: id.to_owned(),
                state: record.state.clone(),
                expected: "unknown or reconciling",
            });
        }
        if state == SubmissionState::Unknown {
            self.store
                .submissions()
                .set_state(id, SubmissionState::Reconciling.as_str())?;
            self.emit_state(id, SubmissionState::Reconciling);
        }
        let contest = record
            .contest
            .clone()
            .ok_or_else(|| SubmitError::InvalidTarget("contest is required".to_owned()))?;
        let (rows, complete) = self.fetch_history_rows(&contest)?;
        let now = now_unix_millis();
        let candidates =
            reconcile::metadata_candidates(&record, &rows, now, self.reconcile.match_window_ms);
        let attempted = record.attempted_at.unwrap_or(record.created_at);
        let window_elapsed = now.saturating_sub(attempted) >= self.reconcile.not_accepted_after_ms;

        let expected_sha256 = record.source_sha256.clone();
        let decision = reconcile::choose_match(&record, candidates, |candidate| {
            self.source_evidence(&contest, candidate, &expected_sha256)
        });
        match decision {
            MatchDecision::Matched { row, confidence } => {
                self.store.submissions().record_result(
                    id,
                    SubmissionState::Matched.as_str(),
                    None,
                    Some(&row.submission_id),
                )?;
                self.store
                    .submissions()
                    .set_match_confidence(id, confidence.as_str())?;
                self.emit_state(id, SubmissionState::Matched);
                Ok(ReconcileOutcome::Matched {
                    official_id: row.submission_id,
                    confidence,
                })
            }
            MatchDecision::Ambiguous { candidates } => {
                self.store.submissions().note_error(
                    id,
                    SubmissionState::Reconciling.as_str(),
                    &format!("ambiguous official matches: {}", candidates.len()),
                )?;
                self.emit_state(id, SubmissionState::Reconciling);
                Ok(ReconcileOutcome::Pending)
            }
            MatchDecision::NoMatch => {
                if complete && window_elapsed {
                    self.store.submissions().record_result(
                        id,
                        SubmissionState::NotAccepted.as_str(),
                        None,
                        None,
                    )?;
                    self.emit_state(id, SubmissionState::NotAccepted);
                    Ok(ReconcileOutcome::NotAccepted)
                } else {
                    Ok(ReconcileOutcome::Pending)
                }
            }
        }
    }

    /// Recovers records left in `sending` by a crash/restart. A `sending`
    /// record is ambiguous by definition, so it becomes `unknown` and must
    /// be reconciled before any resend.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError::Store`] on persistence failure.
    pub fn recover_sending(&self) -> Result<usize, SubmitError> {
        let records = self
            .store
            .submissions()
            .list_by_states(&[SubmissionState::Sending.as_str()])?;
        for record in &records {
            self.store.submissions().note_error(
                &record.id,
                SubmissionState::Unknown.as_str(),
                "interrupted while sending",
            )?;
            self.emit_state(&record.id, SubmissionState::Unknown);
        }
        Ok(records.len())
    }

    /// Lists records that still need tracking or reconciliation.
    ///
    /// # Errors
    ///
    /// Returns [`SubmitError::Store`] on persistence failure.
    pub fn pending_records(&self) -> Result<Vec<SubmissionRecord>, SubmitError> {
        Ok(self.store.submissions().list_by_states(&[
            SubmissionState::Accepted.as_str(),
            SubmissionState::Judging.as_str(),
            SubmissionState::Matched.as_str(),
            SubmissionState::Unknown.as_str(),
            SubmissionState::Reconciling.as_str(),
        ])?)
    }

    fn load(&self, id: &str) -> Result<SubmissionRecord, SubmitError> {
        self.store
            .submissions()
            .get(id)?
            .ok_or_else(|| SubmitError::NotFound(id.to_owned()))
    }

    /// Appends a `submission.<state>` event for `id` after a committed
    /// transition (#504). Best-effort: event-log failures never fail the
    /// submission operation itself.
    fn emit_state(&self, id: &str, state: SubmissionState) {
        let Ok(Some(record)) = self.store.submissions().get(id) else {
            return;
        };
        let _ = self.store.events().append(
            format!("submission.{}", state.as_str()),
            serde_json::json!({
                "id": record.id,
                "session_id": record.session_id,
                "unit_id": record.unit_id,
                "contest": record.contest,
                "problem": record.problem,
                "state": record.state,
                "verdict": record.verdict,
                "official_id": record.official_id,
                "language": record.language,
            }),
        );
    }

    fn require_state(
        record: &SubmissionRecord,
        expected: SubmissionState,
        expected_desc: &'static str,
    ) -> Result<(), SubmitError> {
        if record.state == expected.as_str() {
            Ok(())
        } else {
            Err(SubmitError::InvalidState {
                id: record.id.clone(),
                state: record.state.clone(),
                expected: expected_desc,
            })
        }
    }

    fn find_duplicate(
        &self,
        target: &SubmissionTarget,
        sha256: &str,
    ) -> Result<Option<SubmissionRecord>, SubmitError> {
        let records = self
            .store
            .submissions()
            .list_by_states(SubmissionState::IN_FLIGHT)?;
        Ok(records.into_iter().find(|record| {
            // An `intent` record with a recorded error came back from a
            // proven non-accepting outcome (rejected / not-sent /
            // challenge failure) or a pre-send error: the official site
            // never acknowledged it, so it cannot have produced a
            // submission and must not block a retry of the same bytes
            // (issue #494). Fresh intents (`last_error` unset) still
            // block so concurrent creates cannot double-submit.
            let resolved_intent =
                record.state == SubmissionState::Intent.as_str() && record.last_error.is_some();
            !resolved_intent
                && target.problem_ref().is_some_and(|problem| {
                    record.contest.as_deref() == Some(problem.contest())
                        && record.problem.as_deref() == Some(problem.task())
                })
                && record.source_sha256 == sha256
                && account_compatible(record.account.as_deref(), target.account.as_deref())
        }))
    }

    fn fetch_history_rows(
        &self,
        contest: &str,
    ) -> Result<(Vec<OfficialSubmissionRow>, bool), SubmitError> {
        let mut rows = Vec::new();
        for page in 1..=self.reconcile.max_history_pages {
            match self.gateway.my_submissions(contest, page) {
                Ok(page_rows) => {
                    if page_rows.is_empty() {
                        return Ok((rows, true));
                    }
                    rows.extend(page_rows);
                }
                Err(err) => {
                    if rows.is_empty() {
                        return Err(err.into());
                    }
                    return Ok((rows, false));
                }
            }
        }
        Ok((rows, false))
    }

    fn resolve_official_id(
        &self,
        record: &SubmissionRecord,
    ) -> Result<SubmissionRecord, SubmitError> {
        let contest = record
            .contest
            .clone()
            .ok_or_else(|| SubmitError::InvalidTarget("contest is required".to_owned()))?;
        let (rows, _) = self.fetch_history_rows(&contest)?;
        let now = now_unix_millis();
        let candidates =
            reconcile::metadata_candidates(record, &rows, now, self.reconcile.match_window_ms);
        if candidates.len() == 1 {
            let official_id = candidates[0].submission_id.clone();
            self.store.submissions().record_result(
                &record.id,
                SubmissionState::Accepted.as_str(),
                record.verdict.as_deref(),
                Some(&official_id),
            )?;
            return self.load(&record.id);
        }
        Ok(record.clone())
    }

    fn source_evidence(
        &self,
        contest: &str,
        candidate: &OfficialSubmissionRow,
        expected_sha256: &str,
    ) -> SourceEvidence {
        match self
            .gateway
            .submission_source(contest, &candidate.submission_id)
        {
            Ok(bytes) => {
                let fingerprint = crate::files::fingerprint_bytes(&bytes);
                if fingerprint.sha256 == expected_sha256 {
                    SourceEvidence::Verified
                } else {
                    SourceEvidence::Rejected
                }
            }
            Err(_) => SourceEvidence::Unknown,
        }
    }
}

fn problem_ref_from_record(record: &SubmissionRecord) -> Result<ProblemRef, SubmitError> {
    let contest = record
        .contest
        .as_deref()
        .ok_or_else(|| SubmitError::InvalidTarget("contest is required".to_owned()))?;
    let problem = record
        .problem
        .as_deref()
        .ok_or_else(|| SubmitError::InvalidTarget("problem is required".to_owned()))?;
    ProblemRef::new(contest, problem).map_err(|err| {
        SubmitError::InvalidTarget(format!(
            "stored submission has invalid problem identity: {err}"
        ))
    })
}

fn account_compatible(existing: Option<&str>, requested: Option<&str>) -> bool {
    match (existing, requested) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn new_submission_id() -> String {
    let counter = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("sub-{}-{counter}", now_unix_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::SubmissionStatusSnapshot;
    use crate::submit::gateway::{LanguageOption, SubmissionGateway, SubmitForm};
    use crate::submit::source::SubmissionTarget;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct MockGateway {
        form: SubmitForm,
        posts: Mutex<VecDeque<PostOutcome>>,
        rows: Mutex<Vec<OfficialSubmissionRow>>,
        sources: Mutex<std::collections::HashMap<String, Vec<u8>>>,
        statuses: Mutex<std::collections::HashMap<String, serde_json::Value>>,
        post_count: AtomicU64,
    }

    impl MockGateway {
        fn new() -> Self {
            Self {
                form: SubmitForm {
                    csrf_token: "csrf".to_owned(),
                    tasks: vec!["abc351_a".to_owned()],
                    languages: vec![LanguageOption {
                        id: "2".to_owned(),
                        name: "Rust (1.70.0)".to_owned(),
                    }],
                    turnstile_sitekey: None,
                },
                posts: Mutex::new(VecDeque::new()),
                rows: Mutex::new(Vec::new()),
                sources: Mutex::new(std::collections::HashMap::new()),
                statuses: Mutex::new(std::collections::HashMap::new()),
                post_count: AtomicU64::new(0),
            }
        }
    }

    impl SubmissionGateway for MockGateway {
        fn submit_form(&self, _problem: &ProblemRef) -> Result<SubmitForm, GatewayError> {
            Ok(self.form.clone())
        }
        fn my_submissions(
            &self,
            _contest: &str,
            page: u32,
        ) -> Result<Vec<OfficialSubmissionRow>, GatewayError> {
            if page == 1 {
                Ok(self.rows.lock().expect("rows").clone())
            } else {
                Ok(Vec::new())
            }
        }
        fn submission_status(
            &self,
            _contest: &str,
            ids: &[String],
        ) -> Result<SubmissionStatusSnapshot, GatewayError> {
            let statuses = self.statuses.lock().expect("statuses");
            Ok(SubmissionStatusSnapshot {
                interval_ms: None,
                entries: ids
                    .iter()
                    .filter_map(|id| {
                        statuses
                            .get(id)
                            .map(|html| crate::submit::gateway::StatusEntry {
                                submission_id: id.clone(),
                                html: html.clone(),
                                score: None,
                            })
                    })
                    .collect(),
            })
        }
        fn submission_source(&self, _contest: &str, id: &str) -> Result<Vec<u8>, GatewayError> {
            self.sources
                .lock()
                .expect("sources")
                .get(id)
                .cloned()
                .ok_or_else(|| GatewayError::Unavailable("no source".to_owned()))
        }
        fn post_submission(&self, _post: &SubmissionPost) -> Result<PostOutcome, GatewayError> {
            self.post_count.fetch_add(1, Ordering::Relaxed);
            Ok(self
                .posts
                .lock()
                .expect("posts")
                .pop_front()
                .unwrap_or(PostOutcome::Unknown {
                    reason: "default".to_owned(),
                }))
        }
    }

    fn store() -> Store {
        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        store
    }

    fn target(dir: &tempfile::TempDir) -> SubmissionTarget {
        let path = dir.path().join("main.rs");
        std::fs::write(&path, b"fn main() {}\n").expect("write");
        SubmissionTarget {
            unit_id: Some("unit-test".to_owned()),
            session_id: None,
            official: Some(crate::OfficialAttachment::atcoder(
                ProblemRef::new("abc351", "abc351_a").expect("valid problem"),
            )),
            account: Some("user".to_owned()),
            division: None,
            language: "rust".to_owned(),
            source: path,
            solution_ref: None,
        }
    }

    #[test]
    fn local_only_target_cannot_plan() {
        let store = store();
        let dir = tempfile::tempdir().expect("dir");
        let gateway = MockGateway::new();
        let pipeline = SubmissionPipeline::new(&store, &gateway);
        let mut target = target(&dir);
        target.official = None;
        let err = pipeline.plan(target).expect_err("local unit must not plan");
        assert!(matches!(err, SubmitError::InvalidTarget(_)));
    }

    #[test]
    fn plan_create_send_accepted() {
        let store = store();
        let dir = tempfile::tempdir().expect("dir");
        let gateway = MockGateway::new();
        gateway
            .posts
            .lock()
            .expect("posts")
            .push_back(PostOutcome::Accepted {
                location: Some("/contests/abc351/submissions/me".to_owned()),
            });
        let pipeline = SubmissionPipeline::new(&store, &gateway);
        let plan = pipeline.plan(target(&dir)).expect("plan");
        let intent = pipeline.create_intent(&plan).expect("intent");
        assert_eq!(intent.state, "intent");
        assert_eq!(intent.language_id.as_deref(), Some("2"));
        let (record, outcome) = pipeline.send(&intent.id).expect("send");
        assert_eq!(outcome, SendOutcome::Accepted);
        assert_eq!(record.state, "accepted");
        assert_eq!(record.attempt_count, 1);
    }

    #[test]
    fn unknown_never_resends_and_reconciles_by_hash() {
        let store = store();
        let dir = tempfile::tempdir().expect("dir");
        let gateway = MockGateway::new();
        gateway
            .posts
            .lock()
            .expect("posts")
            .push_back(PostOutcome::Unknown {
                reason: "timeout".to_owned(),
            });
        let pipeline = SubmissionPipeline::new(&store, &gateway);
        let plan = pipeline.plan(target(&dir)).expect("plan");
        let intent = pipeline.create_intent(&plan).expect("intent");
        let (record, outcome) = pipeline.send(&intent.id).expect("send");
        assert!(matches!(outcome, SendOutcome::Unknown { .. }));
        assert_eq!(record.state, "unknown");

        let bytes = b"fn main() {}\n".to_vec();
        let attempted = reconcile::parse_atcoder_timestamp("2024-01-06 23:10:00+0900").expect("ts");
        store
            .db()
            .conn()
            .execute(
                "UPDATE submissions SET attempted_at = ?1 WHERE id = ?2",
                rusqlite::params![attempted, intent.id],
            )
            .expect("set attempted_at");
        gateway
            .rows
            .lock()
            .expect("rows")
            .push(OfficialSubmissionRow {
                submission_id: "123".to_owned(),
                submitted_at: "2024-01-06 23:10:05+0900".to_owned(),
                task: Some("abc351_a".to_owned()),
                language: "Rust".to_owned(),
                code_size: Some("13 Byte".to_owned()),
                status: "Judging".to_owned(),
            });
        gateway
            .sources
            .lock()
            .expect("sources")
            .insert("123".to_owned(), bytes);
        let outcome = pipeline.reconcile(&intent.id).expect("reconcile");
        assert_eq!(
            outcome,
            ReconcileOutcome::Matched {
                official_id: "123".to_owned(),
                confidence: MatchConfidence::Hash,
            }
        );
        let record = store
            .submissions()
            .get(&intent.id)
            .expect("get")
            .expect("present");
        assert_eq!(record.state, "matched");
        assert_eq!(record.official_id.as_deref(), Some("123"));
        assert_eq!(record.match_confidence.as_deref(), Some("hash"));
        assert_eq!(gateway.post_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn duplicate_in_flight_blocked() {
        let store = store();
        let dir = tempfile::tempdir().expect("dir");
        let gateway = MockGateway::new();
        let pipeline = SubmissionPipeline::new(&store, &gateway);
        let plan = pipeline.plan(target(&dir)).expect("plan");
        let intent = pipeline.create_intent(&plan).expect("intent");
        let err = pipeline.create_intent(&plan).expect_err("duplicate");
        assert!(matches!(err, SubmitError::DuplicateInFlight { .. }));
        assert_eq!(intent.state, "intent");
    }

    #[test]
    fn rejected_intent_does_not_block_retry() {
        let store = store();
        let dir = tempfile::tempdir().expect("dir");
        let gateway = MockGateway::new();
        gateway
            .posts
            .lock()
            .expect("posts")
            .push_back(PostOutcome::Rejected {
                reason: "turnstile mint timeout".to_owned(),
            });
        gateway
            .posts
            .lock()
            .expect("posts")
            .push_back(PostOutcome::Accepted {
                location: Some("/contests/abc351/submissions/me".to_owned()),
            });
        let pipeline = SubmissionPipeline::new(&store, &gateway);
        let plan = pipeline.plan(target(&dir)).expect("plan");
        let intent = pipeline.create_intent(&plan).expect("intent");
        let (record, outcome) = pipeline.send(&intent.id).expect("send");
        assert!(matches!(outcome, SendOutcome::Rejected { .. }));
        assert_eq!(record.state, "intent");
        // The site proved non-acceptance, so identical bytes may be
        // resubmitted as a fresh intent (issue #494).
        let retry = pipeline.create_intent(&plan).expect("retry intent");
        assert_ne!(retry.id, intent.id);
        let (record, outcome) = pipeline.send(&retry.id).expect("resend");
        assert_eq!(outcome, SendOutcome::Accepted);
        assert_eq!(record.state, "accepted");
    }
}
